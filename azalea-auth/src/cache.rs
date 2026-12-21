//! Cache auth information

use std::{
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::{
    fs::{self, File},
    io::{AsyncReadExt, AsyncWriteExt},
    sync::Mutex,
};
use tracing::{debug, warn};
use uuid::Uuid;

/// Seconds before its expiry that a value already counts as expired, so a
/// token isn't used just as it runs out.
pub const EXPIRY_MARGIN_SECS: u64 = 60;

/// The longest validity taken from a service's `expires_in`: a year, far
/// more than any of the tokens here last.
pub const MAX_EXPIRES_IN_SECS: u64 = 365 * 24 * 60 * 60;

/// Seconds since the UNIX epoch now, or 0 if the clock is set before it.
pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub(crate) fn now_utc() -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp(unix_now() as i64, 0).unwrap_or_default()
}

/// Held while changing a cache file, so bots in one process don't undo each
/// other's changes. [`lock_file`] does the same across processes.
static WRITE_LOCK: Mutex<()> = Mutex::const_new(());

/// An OS advisory lock on `<cache>.lock`, released when dropped. It makes
/// the read-modify-write of the cache file exclusive between processes too:
/// without it one could drop a refresh token another just rotated.
struct FileLock {
    #[cfg(unix)]
    _file: std::fs::File,
}

#[cfg(unix)]
async fn lock_file(cache_file: &Path) -> Result<FileLock, CacheError> {
    use std::os::unix::{fs::OpenOptionsExt as _, io::AsRawFd as _};

    if let Some(parent) = missing_parent_dir(cache_file) {
        fs::create_dir_all(parent)
            .await
            .map_err(CacheError::MkDir)?;
    }
    let path = with_suffix(cache_file, ".lock");
    tokio::task::spawn_blocking(move || {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?;
        loop {
            // SAFETY: the fd is open for as long as `file` is
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
                return Ok(FileLock { _file: file });
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
    })
    .await
    .map_err(|e| CacheError::Write(io::Error::other(e)))?
    .map_err(CacheError::Write)
}

#[cfg(not(unix))]
async fn lock_file(_cache_file: &Path) -> Result<FileLock, CacheError> {
    Ok(FileLock {})
}

/// Copies of cache files that didn't parse kept at most: `<file>.bad`, then
/// `<file>.bad.1` and so on.
const MAX_BAD_COPIES: usize = 5;

fn with_suffix(file: &Path, suffix: &str) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

/// A temp file name next to `file` that no other write (in this process or
/// another) uses.
fn temp_path(file: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    with_suffix(file, &format!(".tmp{}-{n}", std::process::id()))
}

#[derive(Debug, Error)]
pub enum CacheError {
    #[error("Failed to read cache file: {0}")]
    Read(io::Error),
    #[error("Failed to write cache file: {0}")]
    Write(io::Error),
    #[error("Failed to create cache file directory: {0}")]
    MkDir(io::Error),
    #[error("Failed to parse cache file: {0}")]
    Parse(serde_json::Error),
}

#[derive(Debug, Deserialize, Serialize)]
pub struct CachedAccount {
    #[serde(alias = "email")]
    pub cache_key: String,
    /// The Microsoft client ID the token was made for (refreshes must use
    /// it). Missing in caches from before it was kept: those are Switch ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// Microsoft auth
    pub msa: ExpiringValue<crate::auth::AccessTokenResponse>,
    /// Xbox Live auth
    pub xbl: ExpiringValue<crate::auth::XboxLiveAuth>,
    /// Minecraft auth
    pub mca: ExpiringValue<crate::auth::MinecraftAuthResponse>,
    /// The user's Minecraft profile (i.e. username, UUID, skin)
    pub profile: crate::auth::ProfileResponse,
    /// The chat signing certificates, kept so a restart doesn't ask Mojang
    /// for them again. Missing in older caches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certs: Option<crate::certs::CachedCertificates>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ExpiringValue<T> {
    /// Seconds since the UNIX epoch
    pub expires_at: u64,
    pub data: T,
}

impl<T> ExpiringValue<T> {
    /// `data` that expires `expires_in` seconds from now.
    ///
    /// `expires_in` is what the service answered, so it is capped at
    /// [`MAX_EXPIRES_IN_SECS`]: a huge number can't overflow the clock or
    /// make a token that never expires.
    pub fn expiring_in(data: T, expires_in: u64) -> Self {
        Self {
            expires_at: unix_now().saturating_add(expires_in.min(MAX_EXPIRES_IN_SECS)),
            data,
        }
    }

    pub fn is_expired(&self) -> bool {
        self.expires_at < unix_now().saturating_add(EXPIRY_MARGIN_SECS)
    }

    /// Return the data if it's not expired, otherwise return `None`
    pub fn get(&self) -> Option<&T> {
        if self.is_expired() {
            None
        } else {
            Some(&self.data)
        }
    }
}

impl<T: Clone> Clone for ExpiringValue<T> {
    fn clone(&self) -> Self {
        Self {
            expires_at: self.expires_at,
            data: self.data.clone(),
        }
    }
}

async fn get_entire_cache(cache_file: &Path) -> Result<Vec<CachedAccount>, CacheError> {
    let mut cache: Vec<CachedAccount> = Vec::new();
    if cache_file.exists() {
        let mut cache_file = File::open(cache_file).await.map_err(CacheError::Read)?;
        // read the file into a string
        let mut contents = String::new();
        cache_file
            .read_to_string(&mut contents)
            .await
            .map_err(CacheError::Read)?;
        cache = serde_json::from_str(&contents).map_err(CacheError::Parse)?;
    }
    Ok(cache)
}
/// The cache for changing it: a file that doesn't parse is copied to the
/// first free one of `<file>.bad`, `<file>.bad.1`, ... (at most
/// [`MAX_BAD_COPIES`]) and counts as empty.
async fn get_cache_for_write(cache_file: &Path) -> Result<Vec<CachedAccount>, CacheError> {
    match get_entire_cache(cache_file).await {
        Err(CacheError::Parse(e)) => {
            let free = (0..MAX_BAD_COPIES)
                .map(|i| match i {
                    0 => with_suffix(cache_file, ".bad"),
                    i => with_suffix(cache_file, &format!(".bad.{i}")),
                })
                .find(|bad| !bad.exists());
            if let Some(bad) = free {
                fs::copy(cache_file, &bad)
                    .await
                    .map_err(CacheError::Write)?;
                warn!(
                    "Cache file {} doesn't parse ({e}), kept a copy at {} and starting a new one",
                    cache_file.display(),
                    bad.display()
                );
            } else {
                warn!(
                    "Cache file {} doesn't parse ({e}), starting a new one \
                    ({MAX_BAD_COPIES} bad copies kept already)",
                    cache_file.display()
                );
            }
            Ok(Vec::new())
        }
        r => r,
    }
}

/// The directory `file` is in, when its path names one: `None` for a bare
/// file name (it is in the current directory) and for the root.
fn named_parent_dir(file: &Path) -> Option<&Path> {
    file.parent().filter(|p| !p.as_os_str().is_empty())
}

/// The directory to make before `file` can be written, if its path names one.
fn missing_parent_dir(file: &Path) -> Option<&Path> {
    named_parent_dir(file).filter(|p| !p.exists())
}

/// Writes the cache to a new file next to it (only the owner may read it)
/// and renames that over it, so a crash never leaves it half written.
async fn set_entire_cache(cache_file: &Path, cache: Vec<CachedAccount>) -> Result<(), CacheError> {
    // a bare file name has an empty parent (the current directory), and the
    // root has none: there is nothing to make for either
    if !cache_file.exists()
        && let Some(parent) = missing_parent_dir(cache_file)
    {
        debug!(
            "Making cache file parent directory at {}",
            parent.to_string_lossy()
        );
        fs::create_dir_all(parent)
            .await
            .map_err(CacheError::MkDir)?;
    }
    let cache = serde_json::to_string_pretty(&cache).map_err(CacheError::Parse)?;

    let tmp = &temp_path(cache_file);
    // a leftover would keep its old mode
    let _ = fs::remove_file(tmp).await;
    let result = async {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        opts.mode(0o600);
        let mut file = opts.open(tmp).await?;
        file.write_all(cache.as_bytes()).await?;
        file.sync_all().await?;
        drop(file);
        fs::rename(tmp, cache_file).await?;
        // make the rename itself last
        #[cfg(unix)]
        if let Ok(dir) = File::open(named_parent_dir(cache_file).unwrap_or(Path::new("."))).await {
            let _ = dir.sync_all().await;
        }
        Ok(())
    }
    .await;
    if result.is_err() {
        let _ = fs::remove_file(tmp).await;
    }
    result.map_err(CacheError::Write)
}

/// Gets cached data for the given cache key.
///
/// As a convention, the cache key is usually the email of the account.
pub async fn get_account_in_cache(cache_file: &Path, cache_key: &str) -> Option<CachedAccount> {
    let cache = get_entire_cache(cache_file).await.unwrap_or_else(|e| {
        warn!("{e} ({})", cache_file.display());
        Vec::new()
    });
    cache
        .into_iter()
        .find(|account| account.cache_key == cache_key)
}

/// Keeps `account` as the one for `cache_key`.
///
/// An `account` without `certs` keeps the chat signing certificates the file
/// has now for the same profile (they are read under the lock, not taken from
/// before a slow sign-in). Certificates of another profile, or of a profile
/// not known yet (a nil ID), are dropped: they are bound to the profile.
pub async fn set_account_in_cache(
    cache_file: &Path,
    cache_key: &str,
    mut account: CachedAccount,
) -> Result<(), CacheError> {
    let _lock = WRITE_LOCK.lock().await;
    let _file_lock = lock_file(cache_file).await?;
    let mut cache = get_cache_for_write(cache_file).await?;
    if account.certs.is_none() && !account.profile.id.is_nil() {
        account.certs = cache
            .iter_mut()
            .find(|a| a.cache_key == cache_key && a.profile.id == account.profile.id)
            .and_then(|a| a.certs.take());
    }
    cache.retain(|account| account.cache_key != cache_key);
    cache.push(account);
    set_entire_cache(cache_file, cache).await
}

/// Whether [`crate::auth`] has to ask Microsoft or Mojang for this account:
/// it isn't cached, or its Minecraft token has run out.
pub async fn needs_sign_in(cache_file: &Path, cache_key: &str) -> bool {
    get_account_in_cache(cache_file, cache_key)
        .await
        .is_none_or(|a| a.mca.is_expired())
}

/// The cached chat signing certificates of the account that are still good
/// (see [`crate::certs::Certificates::from_cached`]), if the account is the
/// profile `profile_id`: the certificates are bound to it.
pub async fn get_certs_in_cache(
    cache_file: &Path,
    cache_key: &str,
    profile_id: Uuid,
) -> Option<crate::certs::Certificates> {
    let account = get_account_in_cache(cache_file, cache_key).await?;
    if account.profile.id != profile_id {
        return None;
    }
    crate::certs::Certificates::from_cached(&account.certs?, now_utc())
}

/// Keep `certs` on the cached account, if there is one and it is the profile
/// `profile_id` (the certificates don't need a sign-in of their own). A cache
/// file that doesn't parse is an error and is left alone.
pub async fn set_certs_in_cache(
    cache_file: &Path,
    cache_key: &str,
    profile_id: Uuid,
    certs: &crate::certs::Certificates,
) -> Result<(), CacheError> {
    let cached = certs
        .to_cached()
        .map_err(|e| CacheError::Write(io::Error::new(io::ErrorKind::InvalidData, e)))?;
    let _lock = WRITE_LOCK.lock().await;
    let _file_lock = lock_file(cache_file).await?;
    let mut cache = get_entire_cache(cache_file).await?;
    let Some(account) = cache
        .iter_mut()
        .find(|a| a.cache_key == cache_key && a.profile.id == profile_id)
    else {
        return Ok(());
    };
    account.certs = Some(cached);
    set_entire_cache(cache_file, cache).await
}

pub async fn remove_account_in_cache(cache_file: &Path, cache_key: &str) -> Result<(), CacheError> {
    let _lock = WRITE_LOCK.lock().await;
    let _file_lock = lock_file(cache_file).await?;
    let mut cache = get_cache_for_write(cache_file).await?;
    cache.retain(|account| account.cache_key != cache_key);
    set_entire_cache(cache_file, cache).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A placeholder from ZenithProxy's refresh key: must parse, keep client
    /// ID, be expired.
    #[test]
    fn setup_placeholder_parses_expired() {
        let text = r#"[{"cache_key": "CloudyV3", "client_id": "00000000402b5328",
          "msa": {"expires_at": 0, "data": {"token_type": "bearer", "expires_in": 0,
            "scope": "service::user.auth.xboxlive.com::MBI_SSL", "access_token": "",
            "refresh_token": "M.R3_x", "user_id": ""}},
          "xbl": {"expires_at": 0, "data": {"token": "", "user_hash": ""}},
          "mca": {"expires_at": 0, "data": {"username": "", "roles": [], "access_token": "",
            "token_type": "Bearer", "expires_in": 0}},
          "profile": {"id": "00000000-0000-0000-0000-000000000000", "name": "",
            "skins": [], "capes": []}}]"#;
        let v: Vec<CachedAccount> = serde_json::from_str(text).unwrap();
        assert_eq!(v[0].client_id.as_deref(), Some("00000000402b5328"));
        assert_eq!(v[0].msa.data.refresh_token, "M.R3_x");
        assert!(v[0].msa.is_expired() && v[0].mca.is_expired());
    }

    /// Caches from before `client_id` was kept still parse (as Switch ones).
    #[test]
    fn old_cache_without_client_id_parses() {
        let text = r#"[{"email": "a", "msa": {"expires_at": 1, "data": {"token_type": "b",
            "expires_in": 0, "scope": "s", "access_token": "", "refresh_token": "r",
            "user_id": ""}}, "xbl": {"expires_at": 1, "data": {"token": "", "user_hash": ""}},
          "mca": {"expires_at": 1, "data": {"username": "", "roles": [], "access_token": "",
            "token_type": "", "expires_in": 0}},
          "profile": {"id": "00000000-0000-0000-0000-000000000000", "name": "n",
            "skins": [], "capes": []}}]"#;
        let v: Vec<CachedAccount> = serde_json::from_str(text).unwrap();
        assert!(v[0].client_id.is_none());
        assert!(v[0].certs.is_none());
    }

    fn now() -> u64 {
        unix_now()
    }

    #[test]
    fn expiring_in_caps_what_the_service_says() {
        let v = ExpiringValue::expiring_in((), 3600);
        assert!((now() + 3590..=now() + 3600).contains(&v.expires_at));
        assert!(!v.is_expired());
        // no overflow, and no token that never expires
        for huge in [u64::MAX, u64::MAX - 1, MAX_EXPIRES_IN_SECS + 1] {
            let v = ExpiringValue::expiring_in((), huge);
            assert!(v.expires_at <= now() + MAX_EXPIRES_IN_SECS);
        }
        assert!(ExpiringValue::expiring_in((), 0).is_expired());
        // an expiry at the end of time doesn't overflow the margin either
        let never = ExpiringValue {
            expires_at: u64::MAX,
            data: (),
        };
        assert!(!never.is_expired());
    }

    #[test]
    fn parent_dir_of_a_bare_file_name_is_not_made() {
        assert_eq!(named_parent_dir(Path::new("cache.json")), None);
        assert_eq!(named_parent_dir(Path::new("/")), None);
        assert_eq!(
            named_parent_dir(Path::new("a/cache.json")),
            Some(Path::new("a"))
        );
        assert_eq!(missing_parent_dir(Path::new("cache.json")), None);
        let missing = temp_dir("parent").join("cache.json");
        assert_eq!(missing_parent_dir(&missing), missing.parent());
    }

    /// A cache file given as a bare name is written to the current directory:
    /// its empty parent isn't a directory to make.
    #[tokio::test]
    async fn bare_file_name_is_written_to_the_current_dir() {
        let name = format!("azalea-auth-test-bare-{}.json", std::process::id());
        let file = Path::new(&name);
        let _ = std::fs::remove_file(file);
        set_account_in_cache(file, "a", account("a")).await.unwrap();
        assert!(get_account_in_cache(file, "a").await.is_some());
        std::fs::remove_file(file).unwrap();
        std::fs::remove_file(format!("{name}.lock")).unwrap();
    }

    #[test]
    fn expires_a_minute_early() {
        let at = |expires_at| ExpiringValue {
            expires_at,
            data: (),
        };
        assert!(at(now() + 30).is_expired());
        assert!(at(now() + 30).get().is_none());
        assert!(!at(now() + 120).is_expired());
    }

    fn account(key: &str) -> CachedAccount {
        account_for(key, Uuid::nil())
    }

    fn account_for(key: &str, id: Uuid) -> CachedAccount {
        let text = format!(
            r#"{{"cache_key": "{key}", "msa": {{"expires_at": 1, "data": {{"token_type": "b",
            "expires_in": 0, "scope": "s", "access_token": "", "refresh_token": "r",
            "user_id": ""}}}}, "xbl": {{"expires_at": 1, "data": {{"token": "", "user_hash": ""}}}},
          "mca": {{"expires_at": 1, "data": {{"username": "", "roles": [], "access_token": "",
            "token_type": "", "expires_in": 0}}}},
          "profile": {{"id": "{id}", "name": "n",
            "skins": [], "capes": []}}}}"#
        );
        serde_json::from_str(&text).unwrap()
    }

    const ID_A: Uuid = Uuid::from_u128(1);
    const ID_B: Uuid = Uuid::from_u128(2);

    #[tokio::test]
    async fn certificates_are_kept_with_the_account_and_survive_a_new_sign_in() {
        use crate::certs::tests::certs;
        let dir = temp_dir("certs");
        let file = dir.join("cache.json");
        let c = certs(48, 24);
        // no account yet: nothing is made up
        set_certs_in_cache(&file, "a", ID_A, &c).await.unwrap();
        assert!(get_certs_in_cache(&file, "a", ID_A).await.is_none());
        set_account_in_cache(&file, "a", account_for("a", ID_A))
            .await
            .unwrap();
        assert!(get_certs_in_cache(&file, "a", ID_A).await.is_none());
        set_certs_in_cache(&file, "a", ID_A, &c).await.unwrap();
        let back = get_certs_in_cache(&file, "a", ID_A).await.unwrap();
        assert_eq!(back.public_key_der, c.public_key_der);
        assert!(get_certs_in_cache(&file, "b", ID_A).await.is_none());
        // certificates are bound to the profile
        assert!(get_certs_in_cache(&file, "a", ID_B).await.is_none());
        assert!(needs_sign_in(&file, "a").await, "its token is long expired");
        assert!(needs_sign_in(&file, "b").await);
        // a new sign-in of the same profile keeps what the file has now
        let mut fresh = account_for("a", ID_A);
        fresh.mca.expires_at = unix_now() + 3600;
        set_account_in_cache(&file, "a", fresh).await.unwrap();
        assert!(!needs_sign_in(&file, "a").await);
        assert!(get_certs_in_cache(&file, "a", ID_A).await.is_some());
        // another profile (or one not known yet) gets none of them
        set_account_in_cache(&file, "a", account_for("a", ID_B))
            .await
            .unwrap();
        assert!(get_certs_in_cache(&file, "a", ID_A).await.is_none());
        assert!(get_certs_in_cache(&file, "a", ID_B).await.is_none());
        set_certs_in_cache(&file, "a", ID_B, &c).await.unwrap();
        set_account_in_cache(&file, "a", account("a"))
            .await
            .unwrap();
        assert!(
            get_account_in_cache(&file, "a")
                .await
                .unwrap()
                .certs
                .is_none()
        );
        // setting for a profile the cache doesn't have changes nothing
        set_account_in_cache(&file, "a", account_for("a", ID_A))
            .await
            .unwrap();
        set_certs_in_cache(&file, "a", ID_B, &c).await.unwrap();
        assert!(
            get_account_in_cache(&file, "a")
                .await
                .unwrap()
                .certs
                .is_none()
        );
        // expired ones are not handed out
        let old = certs(-1, -2);
        set_certs_in_cache(&file, "a", ID_A, &old).await.unwrap();
        assert!(get_certs_in_cache(&file, "a", ID_A).await.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A sign-in that read the certificates before its slow requests must
    /// not undo ones kept meanwhile.
    #[tokio::test]
    async fn new_account_keeps_certs_written_meanwhile() {
        use crate::certs::tests::certs;
        let dir = temp_dir("meanwhile");
        let file = dir.join("cache.json");
        set_account_in_cache(&file, "a", account_for("a", ID_A))
            .await
            .unwrap();
        // the account is built (with no certs) before the certs arrive
        let stale = account_for("a", ID_A);
        set_certs_in_cache(&file, "a", ID_A, &certs(48, 24))
            .await
            .unwrap();
        set_account_in_cache(&file, "a", stale).await.unwrap();
        assert!(get_certs_in_cache(&file, "a", ID_A).await.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn setting_certs_in_a_bad_cache_is_an_error_and_makes_no_copy() {
        use crate::certs::tests::certs;
        let dir = temp_dir("certs-bad");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("cache.json");
        std::fs::write(&file, "{ not json").unwrap();
        let r = set_certs_in_cache(&file, "a", ID_A, &certs(48, 24)).await;
        assert!(matches!(r, Err(CacheError::Parse(_))));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{ not json");
        assert!(!dir.join("cache.json.bad").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Another process (here another open file) can't take the lock while a
    /// write holds it.
    #[cfg(unix)]
    #[tokio::test]
    async fn file_lock_excludes_other_holders() {
        use std::os::unix::io::AsRawFd as _;
        let dir = temp_dir("flock");
        let file = dir.join("cache.json");
        let guard = lock_file(&file).await.unwrap();
        let other = std::fs::File::open(dir.join("cache.json.lock")).unwrap();
        let try_lock = |f: &std::fs::File| unsafe {
            libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0
        };
        assert!(!try_lock(&other));
        drop(guard);
        assert!(try_lock(&other));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("azalea-auth-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[tokio::test]
    async fn write_is_atomic_and_private() {
        let dir = temp_dir("write");
        let file = dir.join("sub").join("cache.json");
        set_account_in_cache(&file, "a", account("a"))
            .await
            .unwrap();
        set_account_in_cache(&file, "b", account("b"))
            .await
            .unwrap();
        assert_eq!(get_entire_cache(&file).await.unwrap().len(), 2);
        assert!(get_account_in_cache(&file, "b").await.is_some());
        // no temp file left behind
        let mut names: Vec<_> = std::fs::read_dir(file.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, ["cache.json", "cache.json.lock"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        remove_account_in_cache(&file, "a").await.unwrap();
        assert_eq!(get_entire_cache(&file).await.unwrap().len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn bad_cache_is_kept_once() {
        let dir = temp_dir("bad");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("cache.json");
        let bad = dir.join("cache.json.bad");
        std::fs::write(&file, "{ not json").unwrap();
        assert!(get_account_in_cache(&file, "a").await.is_none());
        set_account_in_cache(&file, "a", account("a"))
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&bad).unwrap(), "{ not json");
        assert_eq!(get_entire_cache(&file).await.unwrap().len(), 1);
        // a second bad file goes to the next copy, the first is kept
        std::fs::write(&file, "second").unwrap();
        set_account_in_cache(&file, "a", account("a"))
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&bad).unwrap(), "{ not json");
        let bad1 = dir.join("cache.json.bad.1");
        assert_eq!(std::fs::read_to_string(&bad1).unwrap(), "second");
        // at most MAX_BAD_COPIES
        for i in 0..MAX_BAD_COPIES + 2 {
            std::fs::write(&file, format!("bad {i}")).unwrap();
            set_account_in_cache(&file, "a", account("a"))
                .await
                .unwrap();
        }
        let copies = std::fs::read_dir(&dir).unwrap().count() - 2;
        assert_eq!(copies, MAX_BAD_COPIES);
        assert_eq!(get_entire_cache(&file).await.unwrap().len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn temp_names_are_unique() {
        let file = Path::new("/x/cache.json");
        let a = temp_path(file);
        let b = temp_path(file);
        assert_ne!(a, b);
        assert_eq!(a.parent(), file.parent());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_writes_keep_every_account() {
        let dir = temp_dir("concurrent");
        let file = dir.join("cache.json");
        let tasks: Vec<_> = (0..16)
            .map(|i| {
                let file = file.clone();
                tokio::spawn(async move {
                    let key = format!("bot{i}");
                    set_account_in_cache(&file, &key, account(&key)).await
                })
            })
            .collect();
        for t in tasks {
            t.await.unwrap().unwrap();
        }
        let cache = get_entire_cache(&file).await.unwrap();
        assert_eq!(cache.len(), 16);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
