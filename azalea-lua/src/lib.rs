//! Script an Azalea bot in Lua.
//!
//! One [`LuaPlugin`] owns one mlua state. It is the `ClientBuilder` state,
//! and [`LuaPlugin::handle`] is the handler:
//!
//! ```no_run
//! # use azalea::prelude::*;
//! # #[tokio::main]
//! # async fn main() {
//! ClientBuilder::new()
//!     .set_handler(azalea_lua::LuaPlugin::handle)
//!     .set_state(azalea_lua::LuaPlugin::new("bot.lua").expect("load lua script"))
//!     .start(Account::offline("bot"), "localhost")
//!     .await;
//! # }
//! ```
//!
//! The script may define `on_spawn()`, `on_tick()`,
//! `on_chat(sender, message)` and `on_death()`. Missing handlers are
//! skipped. Inside handlers, the global `bot` table wraps the client.

use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use azalea::{
    BlockPos, Client, Event, Vec3, WalkDirection,
    pathfinder::{PathfinderClientExt, goals::BlockPosGoal},
};
use bevy_ecs::component::Component;
use mlua::{Function, Lua, Table};
use tracing::warn;

type BotSlot = Arc<Mutex<Option<Client>>>;

/// ClientBuilder state holding one Lua state and its `bot` handle.
#[derive(Clone, Component)]
pub struct LuaPlugin {
    inner: Arc<Inner>,
}

struct Inner {
    _lua: Lua,
    bot: BotSlot,
    on_spawn: Option<Function>,
    on_tick: Option<Function>,
    on_chat: Option<Function>,
    on_death: Option<Function>,
}

impl Default for LuaPlugin {
    fn default() -> Self {
        Self::from_script("").expect("empty script")
    }
}

impl LuaPlugin {
    /// Load a script from a file.
    pub fn new(path: impl AsRef<Path>) -> mlua::Result<Self> {
        let source = std::fs::read_to_string(path.as_ref()).map_err(mlua::Error::external)?;
        Self::from_script(&source)
    }

    /// Load a script from a string.
    pub fn from_script(source: &str) -> mlua::Result<Self> {
        let lua = Lua::new();
        let bot: BotSlot = Arc::new(Mutex::new(None));
        lua.globals().set("bot", make_bot_table(&lua, &bot)?)?;
        lua.load(source).set_name("script").exec()?;
        Ok(Self {
            inner: Arc::new(Inner {
                on_spawn: handler(&lua, "on_spawn")?,
                on_tick: handler(&lua, "on_tick")?,
                on_chat: handler(&lua, "on_chat")?,
                on_death: handler(&lua, "on_death")?,
                _lua: lua,
                bot,
            }),
        })
    }

    /// ClientBuilder handler. Pass as `.set_handler(LuaPlugin::handle)`
    /// together with `.set_state(LuaPlugin::new(path).expect("load lua
    /// script"))`.
    #[allow(clippy::unused_async)]
    pub async fn handle(bot: Client, event: Event, state: LuaPlugin) {
        let inner = &state.inner;
        let (name, func) = match &event {
            Event::Spawn => ("on_spawn", inner.on_spawn.as_ref()),
            Event::Tick => ("on_tick", inner.on_tick.as_ref()),
            Event::Chat(_) => ("on_chat", inner.on_chat.as_ref()),
            Event::Death(_) => ("on_death", inner.on_death.as_ref()),
            _ => return,
        };
        let Some(func) = func else { return };

        *lock_bot(&inner.bot) = Some(bot);

        let result = match &event {
            Event::Chat(msg) => {
                let (sender, content) = msg.split_sender_and_content();
                func.call::<()>((sender, content))
            }
            _ => func.call::<()>(()),
        };
        lock_bot(&inner.bot).take();
        if let Err(e) = result {
            warn!("azalea-lua: handler {name} failed: {e}");
        }
    }
}

fn handler(lua: &Lua, name: &str) -> mlua::Result<Option<Function>> {
    lua.globals().get::<Option<Function>>(name)
}

fn lock_bot(slot: &BotSlot) -> std::sync::MutexGuard<'_, Option<Client>> {
    slot.lock().unwrap_or_else(|p| p.into_inner())
}

fn with_bot<T>(slot: &BotSlot, f: impl FnOnce(&Client) -> mlua::Result<T>) -> mlua::Result<T> {
    let bot = lock_bot(slot)
        .clone()
        .ok_or_else(|| mlua::Error::RuntimeError("bot is not connected yet".into()))?;
    f(&bot)
}

fn bot_fn<A, R, F>(lua: &Lua, t: &Table, slot: &BotSlot, name: &str, f: F) -> mlua::Result<()>
where
    A: mlua::FromLuaMulti,
    R: mlua::IntoLuaMulti,
    F: Fn(&Client, A) -> mlua::Result<R> + Send + 'static,
{
    let s = slot.clone();
    t.set(
        name,
        lua.create_function(move |_, arg: A| with_bot(&s, |b| f(b, arg)))?,
    )
}

fn block_pos(x: f64, y: f64, z: f64) -> BlockPos {
    BlockPos::from(Vec3::new(x, y, z))
}

fn make_bot_table(lua: &Lua, slot: &BotSlot) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    bot_fn(lua, &t, slot, "chat", |b, msg: String| {
        b.chat(msg);
        Ok(())
    })?;
    bot_fn(lua, &t, slot, "position", |b, ()| {
        b.position()
            .map(|p| (p.x, p.y, p.z))
            .map_err(mlua::Error::external)
    })?;
    bot_fn(lua, &t, slot, "look", |b, (yaw, pitch): (f64, f64)| {
        b.set_direction(yaw as f32, pitch as f32)
            .map_err(mlua::Error::external)
    })?;
    bot_fn(lua, &t, slot, "jump", |b, ()| {
        b.jump();
        Ok(())
    })?;
    bot_fn(lua, &t, slot, "walk", |b, dir: String| {
        b.walk(parse_dir(&dir)?);
        Ok(())
    })?;
    bot_fn(lua, &t, slot, "stop", |b, ()| {
        b.walk(WalkDirection::None);
        b.stop_pathfinding();
        Ok(())
    })?;
    bot_fn(lua, &t, slot, "goto", |b, (x, y, z): (f64, f64, f64)| {
        b.start_goto(BlockPosGoal(block_pos(x, y, z)));
        Ok(())
    })?;
    bot_fn(lua, &t, slot, "block", |b, (x, y, z): (f64, f64, f64)| {
        let world = b.world().map_err(mlua::Error::external)?;
        let state = world.read().get_block_state(block_pos(x, y, z));
        Ok(state.map(|st| st.to_trait().id()))
    })?;
    bot_fn(lua, &t, slot, "health", |b, ()| {
        b.health().map_err(mlua::Error::external)
    })?;
    bot_fn(lua, &t, slot, "food", |b, ()| {
        b.hunger().map(|h| h.food).map_err(mlua::Error::external)
    })?;
    bot_fn(lua, &t, slot, "username", |b, ()| Ok(b.username()))?;
    Ok(t)
}

fn parse_dir(dir: &str) -> mlua::Result<WalkDirection> {
    Ok(match dir {
        "forward" => WalkDirection::Forward,
        "back" => WalkDirection::Backward,
        "left" => WalkDirection::Left,
        "right" => WalkDirection::Right,
        "forward_left" => WalkDirection::ForwardLeft,
        "forward_right" => WalkDirection::ForwardRight,
        "backward_left" => WalkDirection::BackwardLeft,
        "backward_right" => WalkDirection::BackwardRight,
        "none" => WalkDirection::None,
        other => {
            return Err(mlua::Error::RuntimeError(format!(
                "unknown walk direction: {other}"
            )));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handler_lookup_present_absent_and_non_function() {
        let plugin =
            LuaPlugin::from_script("counter = 0\nfunction on_tick() counter = counter + 1 end\n")
                .unwrap();
        assert!(plugin.inner.on_tick.is_some());
        assert!(plugin.inner.on_chat.is_none());
        assert!(plugin.inner.on_spawn.is_none());
        assert!(plugin.inner.on_death.is_none());

        plugin
            .inner
            .on_tick
            .as_ref()
            .unwrap()
            .call::<()>(())
            .unwrap();
        let counter: i32 = plugin.inner._lua.globals().get("counter").unwrap();
        assert_eq!(counter, 1);

        assert!(LuaPlugin::from_script("on_tick = 5\n").is_err());
        assert!(LuaPlugin::from_script("function on_tick( error('boom') end\n").is_err());
        assert!(LuaPlugin::new("no-such-script.lua").is_err());
    }

    #[test]
    fn walk_direction_parse() {
        assert_eq!(parse_dir("forward").unwrap(), WalkDirection::Forward);
        assert_eq!(parse_dir("back").unwrap(), WalkDirection::Backward);
        assert_eq!(parse_dir("left").unwrap(), WalkDirection::Left);
        assert_eq!(parse_dir("right").unwrap(), WalkDirection::Right);
        assert_eq!(
            parse_dir("forward_left").unwrap(),
            WalkDirection::ForwardLeft
        );
        assert_eq!(
            parse_dir("forward_right").unwrap(),
            WalkDirection::ForwardRight
        );
        assert_eq!(
            parse_dir("backward_left").unwrap(),
            WalkDirection::BackwardLeft
        );
        assert_eq!(
            parse_dir("backward_right").unwrap(),
            WalkDirection::BackwardRight
        );
        assert_eq!(parse_dir("none").unwrap(), WalkDirection::None);
        assert!(parse_dir("backward").is_err());
        assert!(parse_dir("").is_err());
        assert!(parse_dir("sideways").is_err());
    }

    #[test]
    fn block_pos_floors_negative_fraction() {
        assert_eq!(block_pos(-0.5, 64.9, -1.5), BlockPos::new(-1, 64, -2));
    }
}
