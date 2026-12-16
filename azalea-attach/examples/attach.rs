//! One bot with an attach listener on `127.0.0.1:25600`.
//!
//! ```sh
//! cargo run -p azalea-attach --example attach -- localhost:25565 YourName
//! ```
//!
//! The bot joins an offline-mode 1.21.4 server as `bot`. Join `127.0.0.1:25600`
//! from a vanilla client logged in offline as `YourName` to play as the bot.

use azalea::prelude::*;
use azalea_attach::{AttachPlugin, ClientAuth};

#[tokio::main]
async fn main() -> AppExit {
    let mut args = std::env::args().skip(1);
    let server = args.next().unwrap_or_else(|| "localhost".to_owned());
    let player = args.next().expect("usage: attach <server> <player name>");

    let attach = AttachPlugin::new("127.0.0.1:25600".parse().unwrap())
        .client_auth(ClientAuth::Offline)
        .allow([azalea_crypto::offline::generate_uuid(&player)]);

    ClientBuilder::new()
        .add_plugins(attach)
        .start(Account::offline("bot"), server.as_str())
        .await
}
