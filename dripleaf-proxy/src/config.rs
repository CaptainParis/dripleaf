//! Attach configuration and the bind checks.

use std::{
    net::{IpAddr, SocketAddr},
    path::PathBuf,
};

use serde::Deserialize;

/// The first listen port: account `i` (its index in the accounts list)
/// listens on `127.0.0.1:<BASE_PORT + i>` unless `bind` says otherwise.
pub const BASE_PORT: u16 = 25600;
/// Default compression threshold toward the client.
pub const DEFAULT_COMPRESSION_THRESHOLD: u32 = 256;
/// Default clients attached at once per process.
pub const DEFAULT_MAX_ATTACHED: usize = 2;

/// How the client logs in to the proxy.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ClientAuth {
    /// Encryption and the sessionserver's `hasJoined` (production).
    #[default]
    Online,
    /// No encryption; the offline UUID of the name. Loopback binds only.
    Offline,
}

/// `attach.refresh`: the view distance refresh on attach, or none (`off`:
/// no settings traffic at all; the degraded replay).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum RefreshMode {
    #[default]
    On,
    Off,
}

/// Refresh defaults: the view distance of the low write (L, the low view
/// distance the bot announces at the start of a refresh), the minimum
/// interval between a bot's refreshes (seconds) and its refreshes per 10
/// minutes.
pub const DEFAULT_REFRESH_VIEW_DISTANCE: u8 = 2;
pub const DEFAULT_REFRESH_MIN_INTERVAL_S: u64 = 60;
pub const DEFAULT_REFRESH_MAX_PER_10MIN: u32 = 3;

/// One account's attach settings (the `attach` block of the account's
/// settings, for example in the bot's accounts file).
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AttachConfig {
    #[serde(default = "yes")]
    pub enabled: bool,
    /// `None`: `127.0.0.1:<BASE_PORT + account index>`.
    #[serde(default)]
    pub bind: Option<SocketAddr>,
    #[serde(default)]
    pub client_auth: ClientAuth,
    /// The allow list: one UUID per line (`#` comments, blank lines).
    /// Without one, nobody is allowed.
    #[serde(default)]
    pub allow: Option<PathBuf>,
    #[serde(default = "default_threshold")]
    /// Compression threshold toward the client; `None` (`null`): off, cheaper
    /// for a client on the same machine.
    pub compression_threshold: Option<u32>,
    /// Bind outside loopback and private ranges (off by default).
    #[serde(default)]
    pub allow_public_bind: bool,
    /// `attach.refresh`, `attach.refresh_view_distance`,
    /// `attach.refresh_min_interval` (seconds) and
    /// `attach.refresh_max_per_10min`.
    #[serde(default)]
    pub refresh: RefreshMode,
    #[serde(default = "default_refresh_view_distance")]
    pub refresh_view_distance: u8,
    #[serde(default = "default_refresh_min_interval")]
    pub refresh_min_interval: u64,
    #[serde(default = "default_refresh_max_per_10min")]
    pub refresh_max_per_10min: u32,
}

fn default_refresh_view_distance() -> u8 {
    DEFAULT_REFRESH_VIEW_DISTANCE
}
fn default_refresh_min_interval() -> u64 {
    DEFAULT_REFRESH_MIN_INTERVAL_S
}
fn default_refresh_max_per_10min() -> u32 {
    DEFAULT_REFRESH_MAX_PER_10MIN
}

fn yes() -> bool {
    true
}
fn default_threshold() -> Option<u32> {
    Some(DEFAULT_COMPRESSION_THRESHOLD)
}

impl Default for AttachConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            bind: None,
            client_auth: ClientAuth::Online,
            allow: None,
            compression_threshold: Some(DEFAULT_COMPRESSION_THRESHOLD),
            allow_public_bind: false,
            refresh: RefreshMode::On,
            refresh_view_distance: DEFAULT_REFRESH_VIEW_DISTANCE,
            refresh_min_interval: DEFAULT_REFRESH_MIN_INTERVAL_S,
            refresh_max_per_10min: DEFAULT_REFRESH_MAX_PER_10MIN,
        }
    }
}

impl AttachConfig {
    /// The address this account listens on.
    pub fn bind_addr(&self, account_index: usize) -> SocketAddr {
        self.bind.unwrap_or_else(|| {
            let port = u16::try_from(account_index)
                .ok()
                .and_then(|i| BASE_PORT.checked_add(i))
                .unwrap_or(0);
            SocketAddr::from(([127, 0, 0, 1], port))
        })
    }

    /// The startup checks: an error refuses to start the process.
    pub fn check(&self, account: &str, account_index: usize) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        let addr = self.bind_addr(account_index);
        // an explicit port 0 asks the OS for one (tests); a default past
        // the last port is an error
        if self.bind.is_none() && addr.port() == 0 {
            return Err(format!("{account}: attach port out of range"));
        }
        let ip = addr.ip();
        if !self.allow_public_bind && !private(ip) {
            return Err(format!(
                "{account}: attach.bind {addr} is not loopback or private (set \
                 attach.allow_public_bind to bind it anyway)"
            ));
        }
        if self.client_auth == ClientAuth::Offline && !ip.is_loopback() {
            return Err(format!(
                "{account}: attach.client_auth offline needs a loopback bind, not {addr}"
            ));
        }
        Ok(())
    }
}

impl AttachConfig {
    /// The refresh's view distance against the bot's: at least 2 (servers
    /// clamp lower values to 2, so the low phase's count rule and the restore
    /// check would judge by a square the bot never holds) and under the bot's
    /// own `view_distance` (else every refresh is `minimal`). An error
    /// refuses to start the process. Not looked at with `attach.refresh =
    /// off` or attach disabled.
    pub fn check_refresh(&self, account: &str, view_distance: u8) -> Result<(), String> {
        if !self.enabled || self.refresh == RefreshMode::Off {
            return Ok(());
        }
        let v = self.refresh_view_distance;
        if v < 2 || v >= view_distance {
            return Err(format!(
                "{account}: attach.refresh_view_distance {v} must be at least 2 and under the bot's view distance {view_distance}"
            ));
        }
        Ok(())
    }
}

/// Loopback, RFC 1918, 100.64/10 (CGNAT, Tailscale) or `fd00::/8`.
pub fn private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback() || v4.is_private() || (o[0] == 100 && (o[1] & 0xc0) == 64)
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || (v6.segments()[0] & 0xff00) == 0xfd00
                || v6
                    .to_ipv4_mapped()
                    .is_some_and(|v4| private(IpAddr::V4(v4)))
        }
    }
}

/// Process-wide attach settings.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProcessAttachConfig {
    #[serde(default = "default_max_attached")]
    pub max_attached: usize,
    /// `attach.sign_store_bytes`: sign-type block entity bytes kept over the
    /// process.
    #[serde(default = "default_sign_store_bytes")]
    pub sign_store_bytes: usize,
    /// `attach.shared_store_bytes` and `_entries`: the per-process login-data
    /// store's bounds.
    #[serde(default = "default_shared_store_bytes")]
    pub shared_store_bytes: usize,
    #[serde(default = "default_shared_store_entries")]
    pub shared_store_entries: usize,
}

/// The default bounds of the login-data store.
pub const DEFAULT_SHARED_STORE_BYTES: usize = 8 << 20;
pub const DEFAULT_SHARED_STORE_ENTRIES: usize = 4096;

fn default_max_attached() -> usize {
    DEFAULT_MAX_ATTACHED
}
fn default_sign_store_bytes() -> usize {
    azalea::world::chunk::block_entities::SIGN_STORE_BYTES
}
fn default_shared_store_bytes() -> usize {
    DEFAULT_SHARED_STORE_BYTES
}
fn default_shared_store_entries() -> usize {
    DEFAULT_SHARED_STORE_ENTRIES
}

impl Default for ProcessAttachConfig {
    fn default() -> Self {
        Self {
            max_attached: DEFAULT_MAX_ATTACHED,
            sign_store_bytes: default_sign_store_bytes(),
            shared_store_bytes: DEFAULT_SHARED_STORE_BYTES,
            shared_store_entries: DEFAULT_SHARED_STORE_ENTRIES,
        }
    }
}

impl ProcessAttachConfig {
    /// Set the client's process-wide caps (the sign store; the tab-session
    /// interner keeps its fixed caps). Called by the host at startup, before
    /// the first connect: a lowered sign cap applies only to later stores.
    pub fn apply_engine_caps(&self) {
        azalea::world::chunk::block_entities::set_sign_store_cap(self.sign_store_bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_bind(bind: &str) -> AttachConfig {
        AttachConfig {
            bind: Some(bind.parse().unwrap()),
            ..Default::default()
        }
    }

    /// L's view distance is at least 2 (the server clamps
    /// lower values to 2, so the count rule and the restore check would
    /// judge by the wrong square) and under the bot's own (else every
    /// refresh is minimal); with the refresh off it isn't looked at.
    #[test]
    fn the_refresh_view_distance_is_checked() {
        let with = |v: u8| AttachConfig {
            refresh_view_distance: v,
            ..AttachConfig::default()
        };
        assert!(with(2).check_refresh("a", 7).is_ok());
        assert!(with(6).check_refresh("a", 7).is_ok());
        for bad in [0, 1, 7, 9] {
            let e = with(bad).check_refresh("a", 7).unwrap_err();
            assert!(e.starts_with("a: attach.refresh_view_distance"), "{e}");
        }
        let off = AttachConfig {
            refresh: RefreshMode::Off,
            ..with(0)
        };
        assert!(off.check_refresh("a", 7).is_ok());
    }

    #[test]
    fn default_bind_is_loopback_per_account() {
        let c = AttachConfig::default();
        assert_eq!(c.bind_addr(0), "127.0.0.1:25600".parse().unwrap());
        assert_eq!(c.bind_addr(7), "127.0.0.1:25607".parse().unwrap());
        assert!(c.check("a", 7).is_ok());
    }

    #[test]
    fn private_ranges() {
        for ok in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.1",
            "192.168.1.1",
            "100.64.0.1",
            "100.127.255.254",
            "::1",
            "fd12::1",
        ] {
            assert!(private(ok.parse().unwrap()), "{ok}");
        }
        for no in [
            "0.0.0.0",
            "8.8.8.8",
            "100.128.0.1",
            "172.32.0.1",
            "fe80::1",
            "::",
        ] {
            assert!(!private(no.parse().unwrap()), "{no}");
        }
    }

    #[test]
    fn public_bind_needs_the_flag() {
        let c = with_bind("0.0.0.0:25600");
        assert!(
            c.check("a", 0)
                .unwrap_err()
                .contains("not loopback or private")
        );
        let c = AttachConfig {
            allow_public_bind: true,
            ..c
        };
        assert!(c.check("a", 0).is_ok());
    }

    #[test]
    fn offline_needs_loopback() {
        let c = AttachConfig {
            client_auth: ClientAuth::Offline,
            ..with_bind("192.168.1.5:25600")
        };
        assert!(
            c.check("a", 0)
                .unwrap_err()
                .contains("offline needs a loopback")
        );
        let c = AttachConfig {
            client_auth: ClientAuth::Offline,
            ..with_bind("127.0.0.1:25600")
        };
        assert!(c.check("a", 0).is_ok());
        // disabled: nothing is checked
        let c = AttachConfig {
            enabled: false,
            client_auth: ClientAuth::Offline,
            ..with_bind("8.8.8.8:1")
        };
        assert!(c.check("a", 0).is_ok());
    }

    #[test]
    fn parses_from_the_accounts_file() {
        let c: AttachConfig = serde_json::from_value(serde_json::json!({
            "bind": "127.0.0.1:30000", "client_auth": "offline", "allow": "/x/allow"
        }))
        .unwrap();
        assert!(c.enabled);
        assert_eq!(c.client_auth, ClientAuth::Offline);
        assert_eq!(c.compression_threshold, Some(256));
        assert!(serde_json::from_value::<AttachConfig>(serde_json::json!({"bnd": 1})).is_err());
    }
}
