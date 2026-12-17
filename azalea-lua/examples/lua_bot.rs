//! A bot scripted in Lua. Usage:
//! `cargo run --example lua_bot -- [script.lua] [address] [username]`

use azalea::prelude::*;
use azalea_lua::LuaPlugin;

#[tokio::main]
async fn main() -> AppExit {
    let mut args = std::env::args().skip(1);
    let script = args
        .next()
        .unwrap_or_else(|| "azalea-lua/examples/bot.lua".into());
    let address = args.next().unwrap_or_else(|| "localhost".into());
    let username = args.next().unwrap_or_else(|| "bot".into());

    ClientBuilder::new()
        .set_handler(LuaPlugin::handle)
        .set_state(LuaPlugin::new(script).expect("load lua script"))
        .start(Account::offline(&username), address)
        .await
}
