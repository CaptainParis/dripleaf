//! An attach proxy for Dripleaf bots.
//!
//! A vanilla Minecraft 1.21.4 client connects to a listener inside the bot's
//! process and takes over the bot's live session: the player sees the bot's
//! world and plays as the bot's account. When the player disconnects, the bot
//! takes control back and carries on. The server sees one connection the
//! whole time, the bot's own.
//!
//! # How it works
//!
//! - The [`acceptor`] runs one thread for the process with one listener per
//!   bot. It answers status pings, checks the protocol version, logs the client
//!   in and hands the authenticated link to the bot's [`port::AttachPort`].
//! - [`plugin::ProxyPlugin`] runs in the bot's app. It keeps a shadow of the
//!   server state Azalea does not model, replays the world to the new client
//!   (login data, chunks, entities, tab list, own player, HUD), and then hands
//!   control over: from then on frames pass through between the client and the
//!   server. A reply ledger (see [`ledger`]) makes sure each teleport, ping and
//!   chunk batch from the server gets exactly one reply, whether the bot or the
//!   player is in control.
//! - On attach the bot can ask the server to resend the world around it (see
//!   [`refresh`]), so the replay has block entities and full entity state that
//!   a bot does not store otherwise.
//!
//! # Turning it on
//!
//! 1. Make a [`port::Registry`] for the process and take one port per bot with
//!    [`port::Registry::port`].
//! 2. Add [`plugin::ProxyPlugin`] (built from the port and an
//!    [`config::AttachConfig`]) to the bot's app.
//! 3. Start an [`acceptor::Acceptor`] with one [`acceptor::Listener`] per bot.
//!    By default bot `i` listens on `127.0.0.1:` [`config::BASE_PORT`] `+ i`.
//! 4. Keep the port's [`port::BotStatus`] current: set it joinable with the
//!    bot's profile once the bot is in play, and back when it disconnects.
//!
//! `examples/attach.rs` does all of this for one bot against an offline-mode
//! server.
//!
//! # Authentication
//!
//! - [`config::ClientAuth::Online`] (the default): the usual encryption
//!   handshake, then the proxy calls the session server's `hasJoined` itself.
//!   The UUID Mojang returns decides admission.
//! - [`config::ClientAuth::Offline`]: no encryption, and the UUID is the
//!   offline UUID of the name. Only allowed on a loopback bind.
//!
//! Either way the UUID must be on the bot's allow list (one UUID per line,
//! see [`allow`]). Without a list nobody is admitted. A claimed UUID that is
//! not on the list is refused before encryption, without a Mojang call. The
//! list is read again on every attempt, so a removal takes effect at once.
//!
//! Unauthenticated clients are rate limited per listener and per IP (see
//! [`limits`]). Five refused logins from one non-loopback IP within ten
//! minutes ban it for 15 minutes; loopback is never banned. Three verified
//! accounts off the list within an hour raise an alert.
//!
//! # Limits
//!
//! - Protocol 769 (Minecraft 1.21.4) only. Transfers are refused.
//! - One player per bot, and [`config::ProcessAttachConfig::max_attached`]
//!   players per process (2 by default).
//! - Binds outside loopback and private ranges are refused unless
//!   `allow_public_bind` is set.
//! - The replay is only as complete as the bot's view of the world. Without a
//!   refresh, or where the server does not resend, block entity data and entity
//!   details can be missing (see [`degraded`]); the player is told in chat.
//! - Chat from the player is limited to one message per 500 ms (bursts of 5),
//!   and the client's packet and byte rates are capped.
//! - A detach can also be requested from outside the process (see [`control`]).

pub mod acceptor;
pub mod allow;
pub mod auth;
pub mod codec;
pub mod config;
pub mod control;
pub mod degraded;
pub mod encode;
pub mod http_clients;
pub mod ids;
pub mod ledger;
pub mod limits;
pub mod link;
pub mod plugin;
pub mod port;
pub mod refresh;
pub mod shadow;
pub mod spawn;
pub mod store;
#[cfg(test)]
mod testutil;
