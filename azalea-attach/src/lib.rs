//! Attach a vanilla Minecraft 1.21.4 client to a running Azalea bot's
//! session, take control of the bot, and detach again. The server never
//! sees a reconnect: the client connects to a listener inside the bot's
//! process, the proxy replays the bot's state to it, hands the bot's
//! actuators over, and passes traffic both ways until the client detaches.
//!
//! Add an [`AttachPlugin`] to the bot's app, keep its [`AttachHandle`] for
//! detach and status, and read [`AttachEvent`]s in the app. See the README
//! for the safety defaults.
//!
//! The other modules are the proxy's internals, public for this crate's
//! tests and fuzz targets; they are not a stable API.

mod api;

pub use action_limits::Limits;
pub use allow::AllowList;
pub use api::{
    AttachEvent, AttachHandle, AttachLimits, AttachPlugin, BotAttach, MOJANG_HAS_JOINED,
    ProcessLimits, RefreshSettings, WAITING_TTL, process_limits,
};
pub use config::{AttachConfigError, ClientAuth, RefreshMode};
pub use obf::{CoordObf, ObfError};
pub use plugin::Controller;
pub use port::{AppCommand, AttachInfo, AttachPhase, DetachReason, SpectatorInfo};

#[doc(hidden)]
pub mod acceptor;
#[doc(hidden)]
pub mod action_limits;
#[doc(hidden)]
pub mod allow;
#[doc(hidden)]
pub mod auth;
#[doc(hidden)]
pub mod chat_history;
#[doc(hidden)]
pub mod codec;
#[doc(hidden)]
pub mod config;
#[doc(hidden)]
pub mod degraded;
#[doc(hidden)]
pub mod encode;
#[doc(hidden)]
pub mod ids;
#[doc(hidden)]
pub mod ledger;
#[doc(hidden)]
pub mod limits;
#[doc(hidden)]
pub mod link;
#[doc(hidden)]
pub mod obf;
#[doc(hidden)]
pub mod plugin;
#[doc(hidden)]
pub mod port;
#[doc(hidden)]
pub mod refresh;
#[doc(hidden)]
pub mod shadow;
#[doc(hidden)]
pub mod spawn;
#[doc(hidden)]
pub mod spectator;
#[doc(hidden)]
pub mod store;
#[cfg(test)]
mod testutil;
