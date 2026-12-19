//! Tell Mojang you're joining a multiplayer server.

use std::sync::LazyLock;

use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::json;
use thiserror::Error;
use tracing::debug;
use uuid::Uuid;

use crate::{
    game_profile::{GameProfile, SerializableGameProfile},
    http::{self, snippet},
};

#[derive(Debug, Error)]
pub enum ClientSessionServerError {
    #[error("Error sending HTTP request to sessionserver: {0}")]
    HttpError(#[from] reqwest::Error),
    #[error("Multiplayer is not enabled for this account")]
    MultiplayerDisabled,
    #[error("This account has been banned from multiplayer")]
    Banned,
    #[error("The authentication servers are currently not reachable")]
    AuthServersUnreachable,
    #[error("Invalid or expired session")]
    InvalidSession,
    #[error("Unknown sessionserver error: {0}")]
    Unknown(String),
    #[error("Forbidden operation (expired session?)")]
    ForbiddenOperation,
    #[error("RateLimiter disallowed request")]
    RateLimited,
    #[error("Unexpected response from sessionserver (status code {status_code}): {body}")]
    UnexpectedResponse { status_code: u16, body: String },
}

#[derive(Debug, Error)]
pub enum ServerSessionServerError {
    #[error("Error sending HTTP request to sessionserver: {0}")]
    HttpError(#[from] reqwest::Error),
    #[error("Invalid or expired session")]
    InvalidSession,
    #[error("Unexpected response from sessionserver (status code {status_code}): {body}")]
    UnexpectedResponse { status_code: u16, body: String },
    #[error("Unknown sessionserver error: {0}")]
    Unknown(String),
}

/// The JSON body of a sessionserver 403.
#[derive(Deserialize)]
pub struct ForbiddenError {
    /// The exception's name, for example `InvalidCredentialsException`.
    pub error: String,
    /// The request path. Not every answer has it.
    #[serde(default)]
    pub path: String,
}

/// Mojang's `error` name in the body of a 403, if the body is the usual JSON.
///
/// A 403 can also come from something in front of the sessionserver (a CDN
/// or a proxy) with a body of its own, which is `None`.
fn forbidden_error(body: &str) -> Option<String> {
    serde_json::from_str::<ForbiddenError>(body)
        .ok()
        .map(|f| f.error)
}

pub struct SessionServerJoinOpts<'a> {
    pub access_token: &'a str,
    /// Given to us by the
    pub public_key: &'a [u8],
    pub private_key: &'a [u8],
    pub uuid: &'a Uuid,
    /// This is given to us by the server, but it's typically an empty string.
    pub server_id: &'a str,

    pub proxy: Option<reqwest::Proxy>,
}

/// Tell Mojang's servers that you are going to join a multiplayer server,
/// which is required to join online-mode servers.
pub async fn join(opts: SessionServerJoinOpts<'_>) -> Result<(), ClientSessionServerError> {
    let client = if let Some(proxy) = opts.proxy {
        // reusing the client is too complicated if we're using proxies, so
        // don't bother
        http::client_builder().proxy(proxy).build()?
    } else {
        // no_proxy so we don't check reqwest's proxy env variables (because
        // azalea doesn't handle them when connecting to servers
        // anyways)
        static REQWEST_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
            http::client_builder()
                .no_proxy()
                .build()
                // the same failure (no TLS backend) panics in
                // `reqwest::Client::new` too
                .expect("the sessionserver HTTP client should build")
        });

        REQWEST_CLIENT.clone()
    };

    let server_hash = azalea_crypto::hex_digest(&azalea_crypto::digest_data(
        opts.server_id.as_bytes(),
        opts.public_key,
        opts.private_key,
    ));

    join_with_server_id_hash(&client, opts.access_token, opts.uuid, &server_hash).await
}

pub async fn join_with_server_id_hash(
    client: &reqwest::Client,
    access_token: &str,
    uuid: &Uuid,
    server_hash: &str,
) -> Result<(), ClientSessionServerError> {
    join_with_server_id_hash_at(
        client,
        crate::endpoints::SESSION_JOIN_URL,
        access_token,
        uuid,
        server_hash,
    )
    .await
}

/// [`join_with_server_id_hash`] against another join endpoint (see
/// [`crate::endpoints::AuthEndpoints`]).
pub async fn join_with_server_id_hash_at(
    client: &reqwest::Client,
    url: &str,
    access_token: &str,
    uuid: &Uuid,
    server_hash: &str,
) -> Result<(), ClientSessionServerError> {
    let mut encode_buffer = Uuid::encode_buffer();
    let undashed_uuid = uuid.simple().encode_lower(&mut encode_buffer);

    let data = json!({
        "accessToken": access_token,
        "selectedProfile": undashed_uuid,
        "serverId": server_hash
    });
    let res = http::send(client.post(url).json(&data)).await?;

    match res.status() {
        StatusCode::NO_CONTENT => Ok(()),
        StatusCode::FORBIDDEN => {
            let body = res.text().await?;
            Err(match forbidden_error(&body).as_deref() {
                Some("InsufficientPrivilegesException") => {
                    ClientSessionServerError::MultiplayerDisabled
                }
                Some("UserBannedException") => ClientSessionServerError::Banned,
                Some("AuthenticationUnavailableException") => {
                    ClientSessionServerError::AuthServersUnreachable
                }
                Some("InvalidCredentialsException") => ClientSessionServerError::InvalidSession,
                Some("ForbiddenOperationException") => ClientSessionServerError::ForbiddenOperation,
                Some(error) => ClientSessionServerError::Unknown(error.to_owned()),
                // not Mojang's JSON: keep the status rather than report a
                // JSON error
                None => ClientSessionServerError::UnexpectedResponse {
                    status_code: StatusCode::FORBIDDEN.as_u16(),
                    body: snippet(&body),
                },
            })
        }
        StatusCode::TOO_MANY_REQUESTS => Err(ClientSessionServerError::RateLimited),
        status_code => {
            // log the headers
            debug!("Error headers: {:#?}", res.headers());
            let body = res.text().await?;
            Err(ClientSessionServerError::UnexpectedResponse {
                status_code: status_code.as_u16(),
                body: snippet(&body),
            })
        }
    }
}

/// Ask Mojang's servers if the player joining is authenticated.
/// Included in the reply is the player's skin and cape.
/// The IP field is optional and equivalent to enabling
/// 'prevent-proxy-connections' in server.properties
pub async fn serverside_auth(
    username: &str,
    public_key: &[u8],
    private_key: &[u8; 16],
    ip: Option<&str>,
) -> Result<GameProfile, ServerSessionServerError> {
    let hash = azalea_crypto::hex_digest(&azalea_crypto::digest_data(
        "".as_bytes(),
        public_key,
        private_key,
    ));

    let url = reqwest::Url::parse_with_params(
        crate::endpoints::SESSION_HAS_JOINED_URL,
        if let Some(ip) = ip {
            vec![("username", username), ("serverId", &hash), ("ip", ip)]
        } else {
            vec![("username", username), ("serverId", &hash)]
        },
    )
    .expect("URL should always be valid");

    has_joined(&http::default_client(), url).await
}

/// The profile in the answer to the `hasJoined` request for `url`.
async fn has_joined(
    client: &reqwest::Client,
    url: reqwest::Url,
) -> Result<GameProfile, ServerSessionServerError> {
    let res = http::send(client.get(url)).await?;

    match res.status() {
        StatusCode::OK => {}
        StatusCode::NO_CONTENT => {
            return Err(ServerSessionServerError::InvalidSession);
        }
        StatusCode::FORBIDDEN => {
            let body = res.text().await?;
            return Err(match forbidden_error(&body) {
                Some(error) => ServerSessionServerError::Unknown(error),
                None => ServerSessionServerError::UnexpectedResponse {
                    status_code: StatusCode::FORBIDDEN.as_u16(),
                    body: snippet(&body),
                },
            });
        }
        status_code => {
            // log the headers
            debug!("Error headers: {:#?}", res.headers());
            let body = res.text().await?;
            return Err(ServerSessionServerError::UnexpectedResponse {
                status_code: status_code.as_u16(),
                body: snippet(&body),
            });
        }
    };

    Ok(res.json::<SerializableGameProfile>().await?.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::test_server;

    async fn join_answered(status: u16, body: &'static str) -> ClientSessionServerError {
        let base = test_server::serve(status, "", body).await;
        join_with_server_id_hash_at(&test_server::client(), &base, "token", &Uuid::nil(), "hash")
            .await
            .unwrap_err()
    }

    #[tokio::test]
    async fn join_succeeds_on_204() {
        let base = test_server::serve(204, "", "").await;
        join_with_server_id_hash_at(&test_server::client(), &base, "token", &Uuid::nil(), "hash")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn join_reads_mojangs_403() {
        let e = join_answered(
            403,
            r#"{"error":"InvalidCredentialsException","path":"/session/minecraft/join"}"#,
        )
        .await;
        assert!(matches!(e, ClientSessionServerError::InvalidSession), "{e}");
        // `path` isn't needed
        let e = join_answered(403, r#"{"error":"UserBannedException"}"#).await;
        assert!(matches!(e, ClientSessionServerError::Banned), "{e}");
        let e = join_answered(403, r#"{"error":"SomethingNew","errorMessage":"m"}"#).await;
        assert!(
            matches!(&e, ClientSessionServerError::Unknown(n) if n == "SomethingNew"),
            "{e}"
        );
    }

    #[tokio::test]
    async fn join_keeps_the_status_of_a_403_that_is_not_json() {
        for body in ["<html>Access denied</html>", "", r#"{"message":"blocked"}"#] {
            let e = join_answered(403, body).await;
            assert!(
                matches!(
                    e,
                    ClientSessionServerError::UnexpectedResponse {
                        status_code: 403,
                        ..
                    }
                ),
                "{e}"
            );
        }
    }

    #[tokio::test]
    async fn join_reports_other_statuses() {
        let e = join_answered(429, "").await;
        assert!(matches!(e, ClientSessionServerError::RateLimited), "{e}");
        let e = join_answered(503, "down").await;
        assert!(
            matches!(
                &e,
                ClientSessionServerError::UnexpectedResponse { status_code: 503, body }
                    if body == "down"
            ),
            "{e}"
        );
    }

    async fn has_joined_answered(
        status: u16,
        body: &'static str,
    ) -> Result<GameProfile, ServerSessionServerError> {
        let base = test_server::serve(status, "", body).await;
        let url = reqwest::Url::parse(&base).unwrap();
        has_joined(&test_server::client(), url).await
    }

    #[tokio::test]
    async fn has_joined_reads_the_profile_and_the_errors() {
        let profile = has_joined_answered(
            200,
            r#"{"id":"f1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6","name":"Notch","properties":[]}"#,
        )
        .await
        .unwrap();
        assert_eq!(profile.name, "Notch");

        let e = has_joined_answered(204, "").await.unwrap_err();
        assert!(matches!(e, ServerSessionServerError::InvalidSession), "{e}");
        let e = has_joined_answered(403, r#"{"error":"Nope"}"#)
            .await
            .unwrap_err();
        assert!(
            matches!(&e, ServerSessionServerError::Unknown(n) if n == "Nope"),
            "{e}"
        );
        let e = has_joined_answered(403, "<html>").await.unwrap_err();
        assert!(
            matches!(
                e,
                ServerSessionServerError::UnexpectedResponse {
                    status_code: 403,
                    ..
                }
            ),
            "{e}"
        );
    }
}
