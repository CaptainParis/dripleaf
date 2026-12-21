//! One bot's attach settings as the proxy uses them, and the startup checks
//! on the listen address. [`crate::AttachPlugin`] builds this.

use std::net::{IpAddr, SocketAddr};

use serde::Deserialize;

use crate::allow::AllowList;

/// Default compression threshold toward the client.
pub const DEFAULT_COMPRESSION_THRESHOLD: u32 = 256;
/// Default clients attached at once per process.
pub const DEFAULT_MAX_ATTACHED: usize = 2;
/// Spectators at once per bot.
pub const DEFAULT_MAX_SPECTATORS: usize = 4;
/// Bytes unsent toward a spectator (its queue and the frames waiting for
/// it) before it is dropped.
pub const DEFAULT_SPECTATOR_QUEUE: usize = 4 << 20;

/// How the client logs in to the listener.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ClientAuth {
    /// Encryption and the session server's `hasJoined`, as a vanilla
    /// online-mode server does.
    #[default]
    Online,
    /// No encryption; the offline UUID of the name. Loopback binds only.
    Offline,
}

/// The view distance refresh on attach (it makes the server resend the
/// bot's surroundings so the client gets complete chunk data), or none
/// (`Off`: no settings traffic at all, the replay works from what the bot
/// kept).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum RefreshMode {
    #[default]
    On,
    Off,
}

/// The refresh's defaults: its low view distance, the minimum interval
/// between a bot's refreshes (seconds) and its refreshes per 10 minutes.
pub const DEFAULT_REFRESH_VIEW_DISTANCE: u8 = 2;
pub const DEFAULT_REFRESH_MIN_INTERVAL_S: u64 = 60;
pub const DEFAULT_REFRESH_MAX_PER_10MIN: u32 = 3;

/// Why attach settings are refused. `Display` is the operator-facing text.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum AttachConfigError {
    /// A public bind without `allow_public_bind`.
    PublicBind { bind: SocketAddr },
    /// Offline client auth on a bind that isn't loopback.
    OfflineNotLoopback { bind: SocketAddr },
    /// The refresh's view distance is under 2.
    RefreshViewDistanceTooLow { view_distance: u8 },
    /// The refresh's view distance isn't under the bot's own.
    RefreshViewDistanceNotUnderBot { view_distance: u8, bot: u8 },
    /// The `hasJoined` URL doesn't parse.
    HasJoinedUrlInvalid { url: String, error: String },
    /// Plain http to a host that isn't loopback.
    HasJoinedUrlInsecure { url: String },
    /// A scheme other than https (or http to loopback).
    HasJoinedUrlScheme { url: String, scheme: String },
}

impl std::fmt::Display for AttachConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PublicBind { bind } => write!(
                f,
                "attach bind {bind} is not loopback or private (set allow_public_bind to bind it anyway)"
            ),
            Self::OfflineNotLoopback { bind } => {
                write!(
                    f,
                    "attach client_auth offline needs a loopback bind, not {bind}"
                )
            }
            Self::RefreshViewDistanceTooLow { view_distance } => write!(
                f,
                "attach refresh view distance {view_distance} must be at least 2"
            ),
            Self::RefreshViewDistanceNotUnderBot { view_distance, bot } => write!(
                f,
                "attach refresh view distance {view_distance} must be at least 2 and under the bot's view distance {bot}"
            ),
            Self::HasJoinedUrlInvalid { url, error } => {
                write!(f, "hasJoined URL {url:?}: {error}")
            }
            Self::HasJoinedUrlInsecure { url } => write!(
                f,
                "hasJoined URL {url:?} must be https (plain http only to a loopback host)"
            ),
            Self::HasJoinedUrlScheme { url, scheme } => {
                write!(f, "hasJoined URL {url:?}: scheme {scheme} is not https")
            }
        }
    }
}

impl std::error::Error for AttachConfigError {}

/// One bot's attach settings.
#[derive(Clone, Debug)]
pub struct AttachConfig {
    /// The listen address.
    pub bind: SocketAddr,
    pub client_auth: ClientAuth,
    /// Who may attach. Empty: nobody.
    pub allow: AllowList,
    /// Who may only spectate (clients on `allow` may spectate too, while
    /// someone else controls). Empty: nobody.
    pub spectator_allow: AllowList,
    /// Spectators at once.
    pub max_spectators: usize,
    /// Bytes unsent toward a spectator before it is dropped.
    pub spectator_queue_cap: usize,
    /// Toward the client; `None`: no compression.
    pub compression_threshold: Option<u32>,
    /// Bind outside loopback and private ranges (off by default).
    pub allow_public_bind: bool,
    pub refresh: RefreshMode,
    pub refresh_view_distance: u8,
    /// Seconds.
    pub refresh_min_interval: u64,
    pub refresh_max_per_10min: u32,
}

impl Default for AttachConfig {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([127, 0, 0, 1], 0)),
            client_auth: ClientAuth::Online,
            allow: AllowList::default(),
            spectator_allow: AllowList::default(),
            max_spectators: DEFAULT_MAX_SPECTATORS,
            spectator_queue_cap: DEFAULT_SPECTATOR_QUEUE,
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
    /// The startup checks: an error refuses to start.
    pub fn check(&self) -> Result<(), AttachConfigError> {
        let addr = self.bind;
        let ip = addr.ip();
        if !self.allow_public_bind && !private(ip) {
            return Err(AttachConfigError::PublicBind { bind: addr });
        }
        if self.client_auth == ClientAuth::Offline && !ip.is_loopback() {
            return Err(AttachConfigError::OfflineNotLoopback { bind: addr });
        }
        if self.refresh == RefreshMode::On && self.refresh_view_distance < 2 {
            // servers clamp lower values to 2, so the refresh's count rule
            // and its restore check would judge by a square the bot never
            // holds
            return Err(AttachConfigError::RefreshViewDistanceTooLow {
                view_distance: self.refresh_view_distance,
            });
        }
        Ok(())
    }

    /// The refresh's view distance against the bot's own: under it (else
    /// every refresh is `minimal`). Not looked at with the refresh off.
    pub fn check_refresh(&self, view_distance: u8) -> Result<(), AttachConfigError> {
        if self.refresh == RefreshMode::Off {
            return Ok(());
        }
        let v = self.refresh_view_distance;
        if v < 2 || v >= view_distance {
            return Err(AttachConfigError::RefreshViewDistanceNotUnderBot {
                view_distance: v,
                bot: view_distance,
            });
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

/// The login-data store's default bounds.
pub const DEFAULT_SHARED_STORE_BYTES: usize = 8 << 20;
pub const DEFAULT_SHARED_STORE_ENTRIES: usize = 4096;

/// Set the engine's process-wide sign store cap. A lowered cap applies only
/// to later stores.
pub fn apply_engine_caps(sign_store_bytes: usize) {
    azalea::world::chunk::block_entities::set_sign_store_cap(sign_store_bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_bind(bind: &str) -> AttachConfig {
        AttachConfig {
            bind: bind.parse().unwrap(),
            ..Default::default()
        }
    }

    /// The refresh's view distance at least 2 and under the bot's own; with
    /// the refresh off it isn't looked at.
    #[test]
    fn the_refresh_view_distance_is_checked() {
        let with = |v: u8| AttachConfig {
            refresh_view_distance: v,
            ..AttachConfig::default()
        };
        assert!(with(2).check_refresh(7).is_ok());
        assert!(with(6).check_refresh(7).is_ok());
        for bad in [0, 1, 7, 9] {
            let e = with(bad).check_refresh(7).unwrap_err();
            assert!(
                e.to_string().starts_with("attach refresh view distance"),
                "{e}"
            );
        }
        assert!(with(1).check().is_err());
        let off = AttachConfig {
            refresh: RefreshMode::Off,
            ..with(0)
        };
        assert!(off.check_refresh(7).is_ok());
        assert!(off.check().is_ok());
    }

    #[test]
    fn default_bind_is_loopback() {
        let c = AttachConfig::default();
        assert!(c.bind.ip().is_loopback());
        assert!(c.check().is_ok());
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
        let c = with_bind("0.0.0.0:25565");
        assert!(
            c.check()
                .unwrap_err()
                .to_string()
                .contains("not loopback or private")
        );
        let c = AttachConfig {
            allow_public_bind: true,
            ..c
        };
        assert!(c.check().is_ok());
    }

    #[test]
    fn offline_needs_loopback() {
        let c = AttachConfig {
            client_auth: ClientAuth::Offline,
            ..with_bind("192.168.1.5:25565")
        };
        assert!(
            c.check()
                .unwrap_err()
                .to_string()
                .contains("offline needs a loopback")
        );
        // even with public binds allowed
        let c = AttachConfig {
            allow_public_bind: true,
            ..c
        };
        assert!(
            c.check()
                .unwrap_err()
                .to_string()
                .contains("offline needs a loopback")
        );
        let c = AttachConfig {
            client_auth: ClientAuth::Offline,
            ..with_bind("127.0.0.1:25565")
        };
        assert!(c.check().is_ok());
    }

    #[test]
    fn client_auth_and_refresh_parse_from_config_text() {
        let a: ClientAuth = serde_json::from_value(serde_json::json!("offline")).unwrap();
        assert_eq!(a, ClientAuth::Offline);
        let r: RefreshMode = serde_json::from_value(serde_json::json!("off")).unwrap();
        assert_eq!(r, RefreshMode::Off);
        assert!(serde_json::from_value::<ClientAuth>(serde_json::json!("none")).is_err());
    }
}
