//! Handle Minecraft (Xbox) authentication.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use thiserror::Error;
use tokio::time::sleep;
use tracing::{error, trace};
use uuid::Uuid;

use crate::cache::{self, CachedAccount, ExpiringValue};

#[derive(Default)]
pub struct AuthOpts<'a> {
    /// Whether we should check if the user actually owns the game.
    ///
    /// This will fail if the user has Xbox Game Pass. Note that this isn't
    /// really necessary, since getting the user profile will check this
    /// anyways.
    pub check_ownership: bool,
    /// The directory to store the cache in.
    ///
    /// If this is `None`, azalea-auth will not keep its own cache.
    pub cache_file: Option<PathBuf>,
    /// An override for the Microsoft Client ID to authenticate with.
    ///
    /// The default client ID is for Nintendo Switch, but you can replace this
    /// if you'd like authentication to have your own branding.
    ///
    /// For more information about this, see <https://minecraft.wiki/w/Microsoft_authentication#Microsoft_OAuth2_flow>.
    pub client_id: Option<&'a str>,
    /// An override for the OAuth2 scope to authenticate with.
    pub scope: Option<&'a str>,
    /// Get a new Minecraft token even if the cached one hasn't expired (for
    /// when a server rejected it). The cached Microsoft token is still used.
    pub force_refresh: bool,
}

#[derive(Debug, Error)]
pub enum AuthError {
    #[error(
        "The Minecraft API is indicating that you don't own the game. \
        If you're using Xbox Game Pass, set `check_ownership` to false in the auth options."
    )]
    DoesNotOwnGame,
    #[error("Error getting Microsoft auth token: {0}")]
    GetMicrosoftAuthToken(#[from] GetMicrosoftAuthTokenError),
    #[error("Error refreshing Microsoft auth token: {0}")]
    RefreshMicrosoftAuthToken(#[from] RefreshMicrosoftAuthTokenError),
    #[error("Error getting Xbox Live auth token: {0}")]
    GetXboxLiveAuthToken(#[from] MinecraftXstsAuthError),
    #[error("Error getting Minecraft profile: {0}")]
    GetMinecraftProfile(#[from] GetProfileError),
    #[error("Error checking ownership: {0}")]
    CheckOwnership(#[from] CheckOwnershipError),
    #[error("Error getting Minecraft auth token: {0}")]
    GetMinecraftAuthToken(#[from] MinecraftAuthError),
    #[error("Error authenticating with Xbox Live: {0}")]
    GetXboxLiveAuth(#[from] XboxLiveAuthError),
    #[error("Error signing in to Xbox (launcher sign-in): {0}")]
    Sisu(#[from] crate::sisu::SisuError),
}

/// Authenticate with Microsoft. If the data isn't cached, the user will be
/// asked to go to log into Microsoft in a web page.
///
/// The cache key is an arbitrary string that's used to identify the account in
/// the future. The account email is often used for this.
///
/// If you want to use your own code to cache or show the auth code to the user
/// in a different way, use [`get_ms_link_code`], [`get_ms_auth_token`],
/// [`get_minecraft_token`] and [`get_profile`] instead.
pub async fn auth(cache_key: &str, opts: AuthOpts<'_>) -> Result<AuthResult, AuthError> {
    let cached_account = if let Some(cache_file) = &opts.cache_file {
        cache::get_account_in_cache(cache_file, cache_key).await
    } else {
        None
    };

    if let Some(account) = &cached_account
        && !opts.force_refresh
        && !account.mca.is_expired()
    {
        // the minecraft auth data is cached and not expired, so we can just
        // use that instead of doing auth all over again :)

        Ok(AuthResult {
            access_token: account.mca.data.access_token.clone(),
            profile: account.profile.clone(),
        })
    } else {
        // a new sign-in uses the asked client ID; a cached one keeps the ID
        // it was made with (caches from before this field are Switch ones)
        let fresh_id = opts.client_id.unwrap_or(CLIENT_ID);
        let scope = opts.scope.unwrap_or(SCOPE);

        static HTTP_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(reqwest::Client::new);
        let client = HTTP_CLIENT.clone();
        let (mut msa, mut client_id, rest) = if let Some(account) = cached_account {
            // a cache without the field predates it: it was made with the
            // caller's own client ID, or Switch when that's the launcher one
            // (which old caches never used)
            let old = match opts.client_id {
                Some(id) if id != crate::sisu::JAVA_CLIENT_ID => id,
                _ => CLIENT_ID,
            };
            let id = account.client_id.unwrap_or_else(|| old.to_owned());
            (
                account.msa,
                id,
                Some((account.xbl, account.mca, account.profile)),
            )
        } else {
            let msa =
                interactive_get_ms_auth_token(&client, cache_key, Some(fresh_id), Some(scope))
                    .await?;
            keep_sign_in(opts.cache_file.as_deref(), cache_key, fresh_id, &msa).await;
            (msa, fresh_id.to_owned(), None)
        };
        if msa.is_expired() {
            trace!("refreshing Microsoft auth token");
            match refresh_ms_auth_token(
                &client,
                &msa.data.refresh_token,
                Some(&client_id),
                Some(scope),
            )
            .await
            {
                Ok(new_msa) => {
                    msa = new_msa;
                    // keep the new refresh token now, even if a later step
                    // fails (the old one may not work any more)
                    if let (Some(cache_file), Some((xbl, mca, profile))) = (&opts.cache_file, rest)
                    {
                        let mut mca = mca;
                        mca.expires_at = 0;
                        let account = CachedAccount {
                            cache_key: cache_key.to_owned(),
                            client_id: Some(client_id.clone()),
                            msa: msa.clone(),
                            xbl,
                            mca,
                            profile,
                        };
                        if let Err(e) =
                            cache::set_account_in_cache(cache_file, cache_key, account).await
                        {
                            error!("{}", e);
                        }
                    }
                }
                Err(e) if e.needs_new_sign_in() => {
                    // Microsoft turned the refresh down for good, ask the
                    // user to auth again
                    error!("Error refreshing Microsoft auth token: {}", e);
                    msa = interactive_get_ms_auth_token(
                        &client,
                        cache_key,
                        Some(fresh_id),
                        Some(scope),
                    )
                    .await?;
                    keep_sign_in(opts.cache_file.as_deref(), cache_key, fresh_id, &msa).await;
                    client_id = fresh_id.to_owned();
                }
                // anything else (network, server trouble, rate limits) may
                // pass: let the caller try again later rather than ask for a
                // sign-in nobody may see
                Err(e) => return Err(e.into()),
            }
        }

        let msa_token = &msa.data.access_token;

        let res = if client_id == crate::sisu::JAVA_CLIENT_ID {
            get_minecraft_token_launcher(&client, msa_token, &client_id).await?
        } else {
            get_minecraft_token(&client, msa_token).await?
        };

        if opts.check_ownership {
            let has_game = check_ownership(&client, &res.minecraft_access_token).await?;
            if !has_game {
                return Err(AuthError::DoesNotOwnGame);
            }
        }

        let profile: ProfileResponse = get_profile(&client, &res.minecraft_access_token).await?;

        if let Some(cache_file) = opts.cache_file
            && let Err(e) = cache::set_account_in_cache(
                &cache_file,
                cache_key,
                CachedAccount {
                    cache_key: cache_key.to_owned(),
                    client_id: Some(client_id),
                    mca: res.mca,
                    msa,
                    xbl: res.xbl,
                    profile: profile.clone(),
                },
            )
            .await
        {
            error!("{}", e);
        }

        Ok(AuthResult {
            access_token: res.minecraft_access_token,
            profile,
        })
    }
}

/// Cache a new Microsoft sign-in before the Xbox and Minecraft steps, so a
/// later failure there (like Minecraft's per-address 429) is retried with
/// this token instead of asking the user to sign in again.
async fn keep_sign_in(
    cache_file: Option<&Path>,
    cache_key: &str,
    client_id: &str,
    msa: &ExpiringValue<AccessTokenResponse>,
) {
    let Some(cache_file) = cache_file else {
        return;
    };
    let account = CachedAccount {
        cache_key: cache_key.to_owned(),
        client_id: Some(client_id.to_owned()),
        msa: msa.clone(),
        xbl: ExpiringValue {
            expires_at: 0,
            data: XboxLiveAuth {
                token: String::new(),
                user_hash: String::new(),
            },
        },
        mca: ExpiringValue {
            expires_at: 0,
            data: MinecraftAuthResponse {
                username: String::new(),
                roles: Vec::new(),
                access_token: String::new(),
                token_type: String::new(),
                expires_in: 0,
            },
        },
        profile: ProfileResponse {
            id: Uuid::nil(),
            name: String::new(),
            skins: Vec::new(),
            capes: Vec::new(),
        },
    };
    if let Err(e) = cache::set_account_in_cache(cache_file, cache_key, account).await {
        error!("{}", e);
    }
}

/// Authenticate with Minecraft when we already have a Microsoft auth token.
///
/// Usually you don't need this since [`auth`] will call it for you, but it's
/// useful if you want more control over what it does.
///
/// If you don't have a Microsoft auth token, you can get it from
/// [`get_ms_link_code`] and then [`get_ms_auth_token`].
///
/// If you got the MSA token from your own app (as opposed to the default
/// Nintendo Switch one), you may have to prepend "d=" to the token.
pub async fn get_minecraft_token(
    client: &reqwest::Client,
    msa: &str,
) -> Result<MinecraftTokenResponse, AuthError> {
    let xbl_auth = auth_with_xbox_live(client, msa).await?;

    let xsts_token = obtain_xsts_for_minecraft(client, &xbl_auth.data.token).await?;

    // Minecraft auth
    let mca = auth_with_minecraft(client, &xbl_auth.data.user_hash, &xsts_token).await?;

    let minecraft_access_token: String = mca.data.access_token.clone();

    Ok(MinecraftTokenResponse {
        mca,
        xbl: xbl_auth,
        minecraft_access_token,
    })
}

/// Like [`get_minecraft_token`], for a Microsoft token from the Minecraft
/// launcher's title client ID ([`crate::sisu::JAVA_CLIENT_ID`]): the Xbox
/// step is the signed device token + SISU sign-in the launcher does.
pub async fn get_minecraft_token_launcher(
    client: &reqwest::Client,
    msa: &str,
    client_id: &str,
) -> Result<MinecraftTokenResponse, AuthError> {
    let xsts = crate::sisu::xsts_for_minecraft(client, msa, client_id).await?;
    let mca = auth_with_minecraft(client, &xsts.user_hash, &xsts.token).await?;
    let minecraft_access_token = mca.data.access_token.clone();
    let xbl = ExpiringValue {
        expires_at: mca.expires_at,
        data: XboxLiveAuth {
            token: xsts.token,
            user_hash: xsts.user_hash,
        },
    };
    Ok(MinecraftTokenResponse {
        mca,
        xbl,
        minecraft_access_token,
    })
}

#[derive(Debug)]
pub struct MinecraftTokenResponse {
    pub mca: ExpiringValue<MinecraftAuthResponse>,
    pub xbl: ExpiringValue<XboxLiveAuth>,
    pub minecraft_access_token: String,
}

#[derive(Debug)]
pub struct AuthResult {
    pub access_token: String,
    pub profile: ProfileResponse,
}

#[derive(Debug, Deserialize)]
pub struct DeviceCodeResponse {
    pub user_code: String,
    pub device_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AccessTokenResponse {
    pub token_type: String,
    pub expires_in: u64,
    pub scope: String,
    pub access_token: String,
    pub refresh_token: String,
    pub user_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct XboxLiveAuthResponse {
    pub issue_instant: String,
    pub not_after: String,
    pub token: String,
    pub display_claims: HashMap<String, Vec<HashMap<String, String>>>,
}

/// Just the important data
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct XboxLiveAuth {
    pub token: String,
    pub user_hash: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MinecraftAuthResponse {
    pub username: String,
    pub roles: Vec<String>,
    pub access_token: String,
    pub token_type: String,
    pub expires_in: u64,
}

#[derive(Debug, Deserialize)]
pub struct GameOwnershipResponse {
    pub items: Vec<GameOwnershipItem>,
    pub signature: String,
    #[serde(rename = "keyId")]
    pub key_id: String,
}

#[derive(Debug, Deserialize)]
pub struct GameOwnershipItem {
    pub name: String,
    pub signature: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ProfileResponse {
    pub id: Uuid,
    pub name: String,
    pub skins: Vec<serde_json::Value>,
    pub capes: Vec<serde_json::Value>,
}

// nintendo switch (so it works for accounts that are under 18 years old)
const CLIENT_ID: &str = "00000000441cc96b";
const SCOPE: &str = "service::user.auth.xboxlive.com::MBI_SSL";

#[derive(Debug, Error)]
pub enum GetMicrosoftAuthTokenError {
    #[error("Http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("Authentication timed out")]
    Timeout,
    #[error("The sign-in was declined")]
    Denied,
    #[error("The sign-in code expired before it was used")]
    Expired,
    #[error("Microsoft refused the sign-in: {0}")]
    Rejected(String),
}

/// What a device-code poll answer means.
#[derive(Debug)]
enum PollReply {
    Token(AccessTokenResponse),
    /// Not signed in yet: keep waiting.
    Pending,
    /// Polling too fast: wait 5 s longer between polls.
    SlowDown,
    Denied,
    Expired,
    /// An OAuth error that won't go away.
    Rejected(String),
    /// Not an OAuth answer (e.g. a server error page): try again.
    Unknown(String),
}

/// The OAuth `error` code in an error answer, if it is one.
fn oauth_error(body: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct OAuthError {
        error: String,
    }
    serde_json::from_str::<OAuthError>(body)
        .ok()
        .map(|e| e.error)
}

fn classify_poll_reply(success: bool, body: &str) -> PollReply {
    if success && let Ok(token) = serde_json::from_str::<AccessTokenResponse>(body) {
        return PollReply::Token(token);
    }
    match oauth_error(body).as_deref() {
        Some("authorization_pending") => PollReply::Pending,
        Some("slow_down") => PollReply::SlowDown,
        Some("access_denied" | "authorization_declined") => PollReply::Denied,
        Some("expired_token" | "bad_verification_code") => PollReply::Expired,
        Some(_) => PollReply::Rejected(crate::sisu::snippet(body)),
        None => PollReply::Unknown(crate::sisu::snippet(body)),
    }
}

/// Network errors in a row that end a device-code sign-in.
const MAX_POLL_ERRORS: u32 = 5;

/// Get the Microsoft link code that's shown to the user for logging into
/// Microsoft.
///
/// You should call [`get_ms_auth_token`] right after showing the user the
/// [`verification_uri`](DeviceCodeResponse::verification_uri) and
/// [`user_code`](DeviceCodeResponse::user_code).
///
/// If showing the link code in the terminal is acceptable, then you can just
/// use [`interactive_get_ms_auth_token`] instead.
///
/// ```
/// # async fn example(client: &reqwest::Client) -> Result<(), Box<dyn std::error::Error>> {
/// let res = azalea_auth::get_ms_link_code(&client, None, None).await?;
/// println!(
///     "Go to {} and enter the code {}",
///     res.verification_uri, res.user_code
/// );
/// let msa = azalea_auth::get_ms_auth_token(client, res, None).await?;
/// let minecraft = azalea_auth::get_minecraft_token(client, &msa.data.access_token).await?;
/// let profile = azalea_auth::get_profile(&client, &minecraft.minecraft_access_token).await?;
/// # Ok(())
/// # }
/// ```
pub async fn get_ms_link_code(
    client: &reqwest::Client,
    client_id: Option<&str>,
    scope: Option<&str>,
) -> Result<DeviceCodeResponse, GetMicrosoftAuthTokenError> {
    let client_id = if let Some(c) = client_id {
        c
    } else {
        CLIENT_ID
    };

    let scope = if let Some(c) = scope { c } else { SCOPE };

    Ok(client
        .post("https://login.live.com/oauth20_connect.srf")
        .form(&[
            ("scope", scope),
            ("client_id", client_id),
            ("response_type", "device_code"),
        ])
        .send()
        .await?
        .json::<DeviceCodeResponse>()
        .await?)
}

/// Wait until the user logged into Microsoft with the given code.
///
/// You get the device code response needed for this function from
/// [`get_ms_link_code`].
///
/// You should pass the response from this to [`get_minecraft_token`].
pub async fn get_ms_auth_token(
    client: &reqwest::Client,
    res: DeviceCodeResponse,
    client_id: Option<&str>,
) -> Result<ExpiringValue<AccessTokenResponse>, GetMicrosoftAuthTokenError> {
    let client_id = if let Some(c) = client_id {
        c
    } else {
        CLIENT_ID
    };

    let login_expires_at = Instant::now() + Duration::from_secs(res.expires_in);
    let mut interval = res.interval;
    let mut errors = 0;

    while Instant::now() < login_expires_at {
        sleep(Duration::from_secs(interval)).await;

        trace!("Polling to check if user has logged in...");
        let reply = async {
            let reply = client
                .post(format!(
                    "https://login.live.com/oauth20_token.srf?client_id={client_id}"
                ))
                .form(&[
                    ("client_id", client_id),
                    ("device_code", &res.device_code),
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ])
                .send()
                .await?;
            let success = reply.status().is_success();
            Ok::<_, reqwest::Error>((success, reply.text().await?))
        }
        .await;
        let reply = match reply {
            Ok((success, body)) => classify_poll_reply(success, &body),
            Err(e) => {
                errors += 1;
                if errors >= MAX_POLL_ERRORS {
                    return Err(e.into());
                }
                error!("Error checking the sign-in (trying again): {e}");
                continue;
            }
        };
        match reply {
            PollReply::Token(access_token_response) => {
                let expires_at =
                    SystemTime::now() + Duration::from_secs(access_token_response.expires_in);
                return Ok(ExpiringValue {
                    data: access_token_response,
                    expires_at: expires_at
                        .duration_since(UNIX_EPOCH)
                        .expect("Time went backwards")
                        .as_secs(),
                });
            }
            PollReply::Pending => errors = 0,
            PollReply::SlowDown => {
                errors = 0;
                interval += 5;
            }
            PollReply::Denied => return Err(GetMicrosoftAuthTokenError::Denied),
            PollReply::Expired => return Err(GetMicrosoftAuthTokenError::Expired),
            PollReply::Rejected(body) => return Err(GetMicrosoftAuthTokenError::Rejected(body)),
            PollReply::Unknown(body) => {
                errors += 1;
                if errors >= MAX_POLL_ERRORS {
                    return Err(GetMicrosoftAuthTokenError::Rejected(body));
                }
                error!("Unexpected answer checking the sign-in (trying again): {body}");
            }
        }
    }

    Err(GetMicrosoftAuthTokenError::Timeout)
}

/// Asks the user to go to a webpage and log in with Microsoft.
///
/// If you need to access the code, then use [`get_ms_link_code`] and then
/// [`get_ms_auth_token`] instead.
pub async fn interactive_get_ms_auth_token(
    client: &reqwest::Client,
    cache_key: &str,
    client_id: Option<&str>,
    scope: Option<&str>,
) -> Result<ExpiringValue<AccessTokenResponse>, GetMicrosoftAuthTokenError> {
    let res = get_ms_link_code(client, client_id, scope).await?;
    let verification_uri = &res.verification_uri;
    let user_code = &res.user_code;
    println!(
        "Go to \x1b[1m{verification_uri}?otc={user_code}\x1b[m and log in for \x1b[1m{cache_key}\x1b[m",
    );

    get_ms_auth_token(client, res, client_id).await
}

#[derive(Debug, Error)]
pub enum RefreshMicrosoftAuthTokenError {
    #[error("Http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("Error parsing JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// Microsoft answered with an OAuth error.
    #[error("Microsoft answered HTTP {status} ({error}): {body}")]
    OAuth {
        status: u16,
        error: String,
        body: String,
    },
}

impl RefreshMicrosoftAuthTokenError {
    /// Whether Microsoft turned the refresh down for good (a 400 OAuth error:
    /// the token expired or was revoked, or the client or scope is wrong), so
    /// only a new sign-in helps. Other errors (network, 5xx, 429, a 400
    /// `temporarily_unavailable` or `slow_down`) may pass.
    pub fn needs_new_sign_in(&self) -> bool {
        matches!(
            self,
            Self::OAuth { status: 400, error, .. }
                if error != "temporarily_unavailable" && error != "slow_down"
        )
    }
}

pub async fn refresh_ms_auth_token(
    client: &reqwest::Client,
    refresh_token: &str,
    client_id: Option<&str>,
    scope: Option<&str>,
) -> Result<ExpiringValue<AccessTokenResponse>, RefreshMicrosoftAuthTokenError> {
    let client_id = client_id.unwrap_or(CLIENT_ID);
    let scope = scope.unwrap_or(SCOPE);

    let res = client
        .post("https://login.live.com/oauth20_token.srf")
        .form(&[
            ("scope", scope),
            ("client_id", client_id),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ])
        .send()
        .await?;
    let status = res.status();
    let access_token_response_text = res.text().await?;
    if !status.is_success()
        && let Some(error) = oauth_error(&access_token_response_text)
    {
        return Err(RefreshMicrosoftAuthTokenError::OAuth {
            status: status.as_u16(),
            error,
            body: crate::sisu::snippet(&access_token_response_text),
        });
    }
    let access_token_response: AccessTokenResponse =
        serde_json::from_str(&access_token_response_text)?;

    let expires_at = SystemTime::now() + Duration::from_secs(access_token_response.expires_in);
    Ok(ExpiringValue {
        data: access_token_response,
        expires_at: expires_at
            .duration_since(UNIX_EPOCH)
            .expect("Time went backwards")
            .as_secs(),
    })
}

#[derive(Debug, Error)]
pub enum XboxLiveAuthError {
    #[error("Http error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("Invalid expiry date: {0}")]
    InvalidExpiryDate(String),
    #[error("unexpected answer from Xbox Live: {0}")]
    Decode(String),
}

async fn auth_with_xbox_live(
    client: &reqwest::Client,
    access_token: &str,
) -> Result<ExpiringValue<XboxLiveAuth>, XboxLiveAuthError> {
    let auth_json = json!({
        "Properties": {
            "AuthMethod": "RPS",
            "SiteName": "user.auth.xboxlive.com",
            // this value should have "d=" prepended if you're using your own app (as opposed to
            // the default nintendo switch one)
            "RpsTicket": access_token
        },
        "RelyingParty": "http://auth.xboxlive.com",
        "TokenType": "JWT"
    });
    let payload = auth_json.to_string();
    let res = client
        .post("https://user.auth.xboxlive.com/user/authenticate")
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("x-xbl-contract-version", "1")
        // .header("Cache-Control", "no-store, must-revalidate, no-cache")
        // .header("Signature", base64::encode(signature))
        .body(payload)
        .send()
        .await?
        .json::<XboxLiveAuthResponse>()
        .await?;

    // not_after looks like 2020-12-21T19:52:08.4463796Z
    let expires_at = DateTime::parse_from_rfc3339(&res.not_after)
        .map_err(|e| XboxLiveAuthError::InvalidExpiryDate(format!("{}: {e}", res.not_after)))?
        .with_timezone(&Utc)
        .timestamp() as u64;
    let user_hash = res
        .display_claims
        .get("xui")
        .and_then(|x| x.first())
        .and_then(|x| x.get("uhs"))
        .cloned()
        .ok_or_else(|| {
            XboxLiveAuthError::Decode("no xui[0].uhs claim in Xbox Live response".into())
        })?;
    Ok(ExpiringValue {
        data: XboxLiveAuth {
            token: res.token,
            user_hash,
        },
        expires_at,
    })
}

#[derive(Debug, Error)]
pub enum MinecraftXstsAuthError {
    #[error("Http error: {0}")]
    Http(#[from] reqwest::Error),
}

async fn obtain_xsts_for_minecraft(
    client: &reqwest::Client,
    xbl_auth_token: &str,
) -> Result<String, MinecraftXstsAuthError> {
    let res = client
        .post("https://xsts.auth.xboxlive.com/xsts/authorize")
        .header("Accept", "application/json")
        .json(&json!({
            "Properties": {
                "SandboxId": "RETAIL",
                "UserTokens": [xbl_auth_token.to_owned()]
            },
            "RelyingParty": "rp://api.minecraftservices.com/",
            "TokenType": "JWT"
        }))
        .send()
        .await?
        .json::<XboxLiveAuthResponse>()
        .await?;

    Ok(res.token)
}

#[derive(Debug, Error)]
pub enum MinecraftAuthError {
    #[error("Http error: {0}")]
    Http(#[from] reqwest::Error),
    /// Minecraft said no: its status and the start of its answer.
    #[error("Minecraft answered HTTP {status}: {body}")]
    Status { status: u16, body: String },
    #[error("unexpected answer from Minecraft: {0}")]
    Decode(String),
}

async fn auth_with_minecraft(
    client: &reqwest::Client,
    user_hash: &str,
    xsts_token: &str,
) -> Result<ExpiringValue<MinecraftAuthResponse>, MinecraftAuthError> {
    // Minecraft limits these per address: on "too many" wait what it asks
    // (at most 2 minutes) and try once more
    let mut tries = 0;
    let res = loop {
        let res = login_with_xbox(client, user_hash, xsts_token).await?;
        tries += 1;
        if res.status().as_u16() != 429 || tries > 1 {
            break res;
        }
        let wait = res
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(60);
        if wait > 120 {
            break res;
        }
        println!("Minecraft says too many sign-ins; waiting {wait} s, then trying once more");
        sleep(Duration::from_secs(wait)).await;
    };
    let status = res.status();
    let text = res.text().await?;
    if !status.is_success() {
        return Err(MinecraftAuthError::Status {
            status: status.as_u16(),
            body: crate::sisu::snippet(&text),
        });
    }
    let res: MinecraftAuthResponse =
        serde_json::from_str(&text).map_err(|e| MinecraftAuthError::Decode(e.to_string()))?;

    let expires_at = SystemTime::now() + Duration::from_secs(res.expires_in);
    Ok(ExpiringValue {
        data: res,
        // to seconds since epoch
        expires_at: expires_at.duration_since(UNIX_EPOCH).unwrap().as_secs(),
    })
}

async fn login_with_xbox(
    client: &reqwest::Client,
    user_hash: &str,
    xsts_token: &str,
) -> Result<reqwest::Response, reqwest::Error> {
    client
        .post("https://api.minecraftservices.com/authentication/login_with_xbox")
        .header("Accept", "application/json")
        .json(&json!({
            "identityToken": format!("XBL3.0 x={user_hash};{xsts_token}")
        }))
        .send()
        .await
}

#[derive(Debug, Error)]
pub enum CheckOwnershipError {
    #[error("Http error: {0}")]
    Http(#[from] reqwest::Error),
}

pub async fn check_ownership(
    client: &reqwest::Client,
    minecraft_access_token: &str,
) -> Result<bool, CheckOwnershipError> {
    let res = client
        .get("https://api.minecraftservices.com/entitlements/mcstore")
        .header("Authorization", format!("Bearer {minecraft_access_token}"))
        .send()
        .await?
        .json::<GameOwnershipResponse>()
        .await?;
    trace!("{:?}", res);

    // vanilla checks here to make sure the signatures are right, but it's not
    // actually required so we just don't

    Ok(!res.items.is_empty())
}

#[derive(Debug, Error)]
pub enum GetProfileError {
    #[error("Http error: {0}")]
    Http(#[from] reqwest::Error),
}

pub async fn get_profile(
    client: &reqwest::Client,
    minecraft_access_token: &str,
) -> Result<ProfileResponse, GetProfileError> {
    let res = client
        .get("https://api.minecraftservices.com/minecraft/profile")
        .header("Authorization", format!("Bearer {minecraft_access_token}"))
        .send()
        .await?
        .json::<ProfileResponse>()
        .await?;
    trace!("{:?}", res);

    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oauth(status: u16, error: &str) -> RefreshMicrosoftAuthTokenError {
        RefreshMicrosoftAuthTokenError::OAuth {
            status,
            error: error.to_owned(),
            body: String::new(),
        }
    }

    #[test]
    fn only_a_rejected_refresh_token_asks_to_sign_in() {
        for e in [
            "invalid_grant",
            "interaction_required",
            "invalid_client",
            "unauthorized_client",
            "invalid_scope",
            "consent_required",
            "invalid_request",
        ] {
            assert!(oauth(400, e).needs_new_sign_in(), "{e}");
        }
        assert!(!oauth(400, "temporarily_unavailable").needs_new_sign_in());
        assert!(!oauth(400, "slow_down").needs_new_sign_in());
        assert!(!oauth(429, "invalid_grant").needs_new_sign_in());
        assert!(!oauth(500, "invalid_grant").needs_new_sign_in());
        assert!(!oauth(503, "temporarily_unavailable").needs_new_sign_in());
        let json = serde_json::from_str::<AccessTokenResponse>("<html>").unwrap_err();
        assert!(!RefreshMicrosoftAuthTokenError::Json(json).needs_new_sign_in());
    }

    #[test]
    fn oauth_error_reads_the_code() {
        let body = r#"{"error":"invalid_grant","error_description":"The token has expired."}"#;
        assert_eq!(oauth_error(body).as_deref(), Some("invalid_grant"));
        assert_eq!(oauth_error("<html>502</html>"), None);
        assert_eq!(oauth_error(r#"{"access_token":"x"}"#), None);
    }

    #[test]
    fn poll_replies() {
        let err = |e: &str| format!(r#"{{"error":"{e}","error_description":"d"}}"#);
        let token = r#"{"token_type":"bearer","expires_in":3600,"scope":"s",
            "access_token":"a","refresh_token":"r","user_id":"u"}"#;
        assert!(matches!(
            classify_poll_reply(true, token),
            PollReply::Token(_)
        ));
        assert!(matches!(
            classify_poll_reply(false, &err("authorization_pending")),
            PollReply::Pending
        ));
        assert!(matches!(
            classify_poll_reply(false, &err("slow_down")),
            PollReply::SlowDown
        ));
        assert!(matches!(
            classify_poll_reply(false, &err("access_denied")),
            PollReply::Denied
        ));
        assert!(matches!(
            classify_poll_reply(false, &err("expired_token")),
            PollReply::Expired
        ));
        assert!(matches!(
            classify_poll_reply(false, &err("invalid_client")),
            PollReply::Rejected(_)
        ));
        assert!(matches!(
            classify_poll_reply(false, "<html>502</html>"),
            PollReply::Unknown(_)
        ));
        // a token-shaped body on an error status isn't taken
        assert!(matches!(
            classify_poll_reply(false, token),
            PollReply::Unknown(_)
        ));
    }

    /// A new sign-in is cached on its own, so the next try skips it and
    /// only redoes the Minecraft steps.
    #[tokio::test]
    async fn a_new_sign_in_is_cached_before_the_minecraft_steps() {
        let dir =
            std::env::temp_dir().join(format!("azalea-auth-test-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("cache.json");
        let msa = ExpiringValue {
            expires_at: u64::MAX,
            data: AccessTokenResponse {
                token_type: "bearer".into(),
                expires_in: 86400,
                scope: SCOPE.into(),
                access_token: "at".into(),
                refresh_token: "rt".into(),
                user_id: String::new(),
            },
        };
        keep_sign_in(Some(&file), "alice", crate::sisu::JAVA_CLIENT_ID, &msa).await;

        let cached = cache::get_account_in_cache(&file, "alice").await.unwrap();
        assert_eq!(
            cached.client_id.as_deref(),
            Some(crate::sisu::JAVA_CLIENT_ID)
        );
        assert_eq!(cached.msa.data.refresh_token, "rt");
        assert!(!cached.msa.is_expired());
        assert!(cached.mca.is_expired());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
