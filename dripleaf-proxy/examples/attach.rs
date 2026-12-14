//! One bot with the attach proxy listening on `127.0.0.1:25600`.
//!
//! Start an offline-mode 1.21.4 server, then run
//!
//! ```sh
//! cargo run -p dripleaf-proxy --example attach -- localhost:25565 YourName
//! ```
//!
//! The bot joins as `bot`. Once it has spawned, add `127.0.0.1:25600` in a
//! vanilla 1.21.4 client logged in (offline) as `YourName` and join it: you
//! play as the bot. Disconnect and the bot carries on.

use std::sync::{Arc, OnceLock};

use azalea::prelude::*;
use dripleaf_proxy::{
    acceptor::{Acceptor, Listener},
    config::{AttachConfig, ClientAuth},
    plugin::ProxyPlugin,
    port::{AttachPort, BotStatus, Joinable, Registry},
};

const ACCOUNT: &str = "bot";

/// The handler is a plain `fn`, so it reaches the port through a static.
static PORT: OnceLock<Arc<AttachPort>> = OnceLock::new();

#[tokio::main]
async fn main() -> AppExit {
    let mut args = std::env::args().skip(1);
    let server = args.next().unwrap_or_else(|| "localhost".to_owned());
    let player = args.next().expect("usage: attach <server> <player name>");

    // The allow list: the offline UUID of the one player who may attach.
    let allow = std::env::temp_dir().join("dripleaf-attach-allow.txt");
    let uuid = azalea_crypto::offline::generate_uuid(&player);
    std::fs::write(&allow, format!("{uuid}\n")).expect("write the allow list");

    let cfg = AttachConfig {
        client_auth: ClientAuth::Offline,
        allow: Some(allow),
        ..AttachConfig::default()
    };
    // At most one attached client in this process; no memory margin check.
    let registry = Registry::new(1, || true);
    let port = registry.port(ACCOUNT);
    PORT.set(port.clone()).ok();

    // The acceptor runs on a thread of its own. Offline logins never call
    // `hasJoined`; with `ClientAuth::Online` pass Mojang's
    // `https://sessionserver.mojang.com/session/minecraft/hasJoined`.
    let listener = Listener::new(
        port.clone(),
        cfg.clone(),
        cfg.bind_addr(0),
        "http://127.0.0.1:9/unused".to_owned(),
    );
    let _acceptor = Acceptor::start(vec![listener]).expect("bind the attach listener");
    println!("attach listener on {}", cfg.bind_addr(0));

    ClientBuilder::new()
        .add_plugins(ProxyPlugin::new(port, cfg))
        .set_handler(handle)
        .start(Account::offline(ACCOUNT), server.as_str())
        .await
}

#[derive(Clone, Component, Default)]
struct State;

/// Tell the port when the bot can take a player. In a larger program the
/// code that manages the bot sessions does this.
async fn handle(bot: Client, event: Event, _state: State) {
    let Some(port) = PORT.get() else { return };
    match event {
        Event::Spawn => port.set_status(BotStatus {
            state: "Play".into(),
            joinable: Joinable::Session,
            profile: bot.profile().ok(),
            ..BotStatus::new(ACCOUNT)
        }),
        Event::Disconnect(_) => port.set_status(BotStatus::new(ACCOUNT)),
        _ => {}
    }
}
