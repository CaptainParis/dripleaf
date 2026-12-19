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
//!
//! Scripts run in a sandbox with a memory limit and a per-call instruction
//! budget; see [`LuaPlugin`] and [`LuaLimits`].

use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use azalea::{
    BlockPos, Client, Event, Vec3, WalkDirection,
    account::Account,
    pathfinder::{PathfinderClientExt, goals::BlockPosGoal},
};
use bevy_ecs::component::Component;
use mlua::{
    Function, HookTriggers, Lua, LuaOptions, StdLib, Table, Value, VmState, chunk::ChunkMode,
};
use tracing::warn;

type BotSlot = Arc<Mutex<Option<Client>>>;

/// How many VM instructions pass between two checks of the budget.
const HOOK_INTERVAL: u32 = 10_000;

/// Resource limits for a script VM. Every limit is enforced per VM.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LuaLimits {
    /// Maximum bytes the Lua state may allocate. `0` means unlimited.
    pub memory_bytes: usize,
    /// Maximum VM instructions one script load or one handler call may run
    /// (checked every 10 000 instructions, so it is approximate). `0` means
    /// unlimited. A script that exceeds it gets a Lua error.
    pub instructions_per_call: u64,
}

impl Default for LuaLimits {
    /// 64 MiB of memory and 50 million instructions per call.
    fn default() -> Self {
        Self {
            memory_bytes: 64 * 1024 * 1024,
            instructions_per_call: 50_000_000,
        }
    }
}

/// ClientBuilder state holding one sandboxed Lua state and its `bot` handle.
///
/// `LuaPlugin::default()` is inert and creates no Lua state; this keeps
/// per-bot default construction (such as `SwarmBuilder`'s) cheap. Handlers
/// only run for plugins built with [`LuaPlugin::new`] or
/// [`LuaPlugin::from_script`].
///
/// # Sandbox
///
/// mlua's `Lua::sandbox` exists only for Luau, and `StdLib::UTF8` /
/// `StdLib::BASE` do not exist for LuaJIT (the base library is always
/// opened). So the VM is built by hand: only the `table`, `string`, `math`
/// and `bit` libraries are opened, then the unsafe base-library functions
/// are removed (`dofile`, `loadfile`, `load`, `loadstring`, `require`,
/// `module`, `string.dump`, and the `package`, `io`, `os`, `debug`, `ffi`
/// and `jit` tables). Scripts therefore cannot load bytecode or other
/// files; the script source itself is loaded in text mode only.
/// `collectgarbage` is restricted to `"count"` and `"collect"`, and
/// `newproxy` is removed (it is the one way to a `__gc` finalizer, which
/// runs with hooks off). A memory limit and an instruction budget bound each
/// call (see [`LuaLimits`]); a script cannot catch the error that ends a
/// call over its budget (`pcall`, `xpcall` and `coroutine.resume` pass it
/// on).
///
/// The budget counts VM instructions, so it does not bound the time spent
/// inside one library call: a `string.find` with a pathological pattern on
/// a long string still runs to its end. Do not run scripts that you would
/// not trust with the bot's thread for that long.
#[derive(Clone, Component, Default)]
pub struct LuaPlugin {
    inner: Option<Arc<Inner>>,
}

/// The instructions that the running call may still use.
#[derive(Default)]
struct Budget {
    /// Drained by the hook.
    left: AtomicU64,
    /// Set by the hook when the call ran out, until the next call.
    exhausted: AtomicBool,
}

impl Budget {
    const EXHAUSTED: &str = "script exceeded its instruction budget";

    fn error() -> mlua::Error {
        mlua::Error::RuntimeError(Self::EXHAUSTED.into())
    }
}

struct Inner {
    lua: Lua,
    bot: BotSlot,
    budget: Arc<Budget>,
    /// Held for the length of a handler call. Handlers of one bot can run on
    /// several threads at once; each needs the `bot` slot and the budget for
    /// the whole of its call.
    call: Mutex<()>,
    limits: LuaLimits,
    on_spawn: Option<Function>,
    on_tick: Option<Function>,
    on_chat: Option<Function>,
    on_death: Option<Function>,
}

/// Clears the bot slot when dropped, even if the call unwinds.
struct BotGuard<'a>(&'a BotSlot);

impl<'a> BotGuard<'a> {
    fn set(slot: &'a BotSlot, bot: Client) -> Self {
        *lock_bot(slot) = Some(bot);
        Self(slot)
    }
}

impl Drop for BotGuard<'_> {
    fn drop(&mut self) {
        lock_bot(self.0).take();
    }
}

impl Inner {
    /// Give the next call a full instruction budget.
    fn arm(&self) {
        let n = match self.limits.instructions_per_call {
            0 => u64::MAX,
            n => n,
        };
        self.budget.left.store(n, Ordering::Relaxed);
        self.budget.exhausted.store(false, Ordering::Relaxed);
    }
}

/// `pcall`, `xpcall` and `coroutine.resume` that pass the error of a call
/// that ran out of budget on to their caller. With the plain ones, a script
/// that calls in a loop (`while true do pcall(step) end`) would catch that
/// error every time and never end.
///
/// `xpcall` calls its handler after the error was caught. The VM's own calls
/// it where the error was raised, and for the error of the budget that is
/// inside the hook, where no hook runs: a handler that loops could not be
/// stopped. (Without the `debug` library a handler has no stack to look at,
/// so it sees no difference.)
///
/// The chunk takes the function that tells whether the budget ran out. Its
/// functions use upvalues only, so the environment that a script gives them
/// (`setfenv`) changes nothing.
const GUARDED_CALLS: &str = r#"
local exhausted, message = ...
local pcall, resume, error = pcall, coroutine.resume, error
local function pass(ok, ...)
    if not ok and exhausted() then
        error(message, 0)
    end
    return ok, ...
end
local function handled(handler, ok, ...)
    if ok then
        return ok, ...
    end
    if exhausted() then
        error(message, 0)
    end
    -- an error of the handler is the error that the call returns
    local _, result = pass(pcall(handler, ...))
    return false, result
end
function _G.pcall(f, ...)
    return pass(pcall(f, ...))
end
function _G.xpcall(f, handler, ...)
    return handled(handler, pcall(f, ...))
end
function coroutine.resume(co, ...)
    return pass(resume(co, ...))
end
"#;

/// Open only the safe libraries, strip the escape hatches and install the
/// memory limit and instruction hook.
fn sandboxed_lua(limits: LuaLimits, budget: &Arc<Budget>) -> mlua::Result<Lua> {
    // Not `StdLib::JIT`: opening that library is what turns the JIT compiler
    // on, and compiled traces do not check hooks, so a hot loop would run
    // past its budget.
    let lua = Lua::new_with(
        StdLib::TABLE | StdLib::STRING | StdLib::MATH | StdLib::BIT,
        LuaOptions::default(),
    )?;
    let globals = lua.globals();
    let collect = globals.get::<Function>("collectgarbage")?;
    for name in [
        "dofile",
        "loadfile",
        "load",
        "loadstring",
        "require",
        "module",
        "package",
        "io",
        "os",
        "debug",
        "ffi",
        "jit",
        // userdata with a metatable: its `__gc` runs with hooks off
        "newproxy",
    ] {
        globals.set(name, Value::Nil)?;
    }
    globals.get::<Table>("string")?.set("dump", Value::Nil)?;
    globals.set(
        "collectgarbage",
        lua.create_function(move |_, opt: Option<String>| match opt.as_deref() {
            None | Some("collect") => collect.call::<Value>("collect"),
            Some("count") => collect.call::<Value>("count"),
            Some(other) => Err(mlua::Error::RuntimeError(format!(
                "collectgarbage option not allowed: {other}"
            ))),
        })?,
    )?;

    let exhausted = {
        let budget = budget.clone();
        lua.create_function(move |_, ()| Ok(budget.exhausted.load(Ordering::Relaxed)))?
    };
    lua.load(GUARDED_CALLS)
        .set_name("guarded calls")
        .call::<()>((exhausted, Budget::EXHAUSTED))?;

    if limits.memory_bytes != 0 {
        lua.set_memory_limit(limits.memory_bytes)?;
    }
    // A global hook so coroutines created by the script are covered too.
    let budget = budget.clone();
    lua.set_global_hook(
        HookTriggers::new().every_nth_instruction(HOOK_INTERVAL),
        move |_, _| {
            let left = budget.left.load(Ordering::Relaxed);
            if left < u64::from(HOOK_INTERVAL) {
                // and again at every later check, until the call has ended
                budget.exhausted.store(true, Ordering::Relaxed);
                return Err(Budget::error());
            }
            budget
                .left
                .store(left - u64::from(HOOK_INTERVAL), Ordering::Relaxed);
            Ok(VmState::Continue)
        },
    )?;
    Ok(lua)
}

impl LuaPlugin {
    /// Load a script from a file with the default [`LuaLimits`].
    pub fn new(path: impl AsRef<Path>) -> mlua::Result<Self> {
        Self::new_with_limits(path, LuaLimits::default())
    }

    /// Load a script from a file with explicit limits.
    pub fn new_with_limits(path: impl AsRef<Path>, limits: LuaLimits) -> mlua::Result<Self> {
        let source = std::fs::read_to_string(path.as_ref()).map_err(mlua::Error::external)?;
        Self::from_script_with_limits(&source, limits)
    }

    /// Load a script from a string with the default [`LuaLimits`].
    pub fn from_script(source: &str) -> mlua::Result<Self> {
        Self::from_script_with_limits(source, LuaLimits::default())
    }

    /// Load a script from a string with explicit limits.
    pub fn from_script_with_limits(source: &str, limits: LuaLimits) -> mlua::Result<Self> {
        let budget = Arc::new(Budget::default());
        // no budget yet: the hook is installed before the first `arm`
        budget.left.store(u64::MAX, Ordering::Relaxed);
        let lua = sandboxed_lua(limits, &budget)?;
        let bot: BotSlot = Arc::new(Mutex::new(None));
        lua.globals().set("bot", make_bot_table(&lua, &bot)?)?;
        let inner = Inner {
            on_spawn: None,
            on_tick: None,
            on_chat: None,
            on_death: None,
            lua,
            bot,
            budget,
            call: Mutex::new(()),
            limits,
        };
        inner.arm();
        // Text only: a leading bytecode signature must not be accepted.
        inner
            .lua
            .load(source)
            .set_name("script")
            .set_mode(ChunkMode::Text)
            .exec()?;
        inner.arm();
        let inner = Inner {
            on_spawn: handler(&inner.lua, "on_spawn")?,
            on_tick: handler(&inner.lua, "on_tick")?,
            on_chat: handler(&inner.lua, "on_chat")?,
            on_death: handler(&inner.lua, "on_death")?,
            ..inner
        };
        Ok(Self {
            inner: Some(Arc::new(inner)),
        })
    }

    /// ClientBuilder handler. Pass as `.set_handler(LuaPlugin::handle)`
    /// together with `.set_state(LuaPlugin::new(path).expect("load lua
    /// script"))`.
    #[allow(clippy::unused_async)]
    pub async fn handle(bot: Client, event: Event, state: LuaPlugin) {
        let Some(inner) = &state.inner else { return };
        let (name, func) = match &event {
            Event::Spawn => ("on_spawn", inner.on_spawn.as_ref()),
            Event::Tick => ("on_tick", inner.on_tick.as_ref()),
            Event::Chat(_) => ("on_chat", inner.on_chat.as_ref()),
            Event::Death(_) => ("on_death", inner.on_death.as_ref()),
            _ => return,
        };
        let Some(func) = func else { return };

        let _call = inner.call.lock().unwrap_or_else(|p| p.into_inner());
        let _guard = BotGuard::set(&inner.bot, bot);
        inner.arm();
        let result = match &event {
            Event::Chat(msg) => {
                let (sender, content) = msg.split_sender_and_content();
                func.call::<()>((sender, content))
            }
            _ => func.call::<()>(()),
        };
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

/// Reject NaN and infinite numbers coming from a script.
fn finite(values: &[f64]) -> mlua::Result<()> {
    if values.iter().all(|v| v.is_finite()) {
        Ok(())
    } else {
        Err(mlua::Error::RuntimeError(
            "number must be finite (not NaN or infinite)".into(),
        ))
    }
}

/// Narrow Lua `f64` look angles to `f32` and reject any `NaN` or overflow to
/// infinity.
fn parse_look(yaw: f64, pitch: f64) -> mlua::Result<(f32, f32)> {
    let (yaw, pitch) = (yaw as f32, pitch as f32);
    finite(&[f64::from(yaw), f64::from(pitch)])?;
    Ok((yaw, pitch))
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
        let (yaw, pitch) = parse_look(yaw, pitch)?;
        b.set_direction(yaw, pitch).map_err(mlua::Error::external)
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
    // `goto` is a keyword in Lua 5.2+, so `go_to` is the alias that is easy to
    // call; both are registered.
    for name in ["goto", "go_to"] {
        bot_fn(lua, &t, slot, name, |b, (x, y, z): (f64, f64, f64)| {
            finite(&[x, y, z])?;
            b.start_goto(BlockPosGoal(block_pos(x, y, z)));
            Ok(())
        })?;
    }
    bot_fn(lua, &t, slot, "block", |b, (x, y, z): (f64, f64, f64)| {
        finite(&[x, y, z])?;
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
    bot_fn(lua, &t, slot, "username", |b, ()| {
        b.component::<Account>()
            .map(|a| a.username().to_owned())
            .map_err(mlua::Error::external)
    })?;
    Ok(t)
}

fn parse_dir(dir: &str) -> mlua::Result<WalkDirection> {
    Ok(match dir {
        "forward" => WalkDirection::Forward,
        "back" | "backward" => WalkDirection::Backward,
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

    fn inner(plugin: &LuaPlugin) -> &Inner {
        plugin.inner.as_deref().expect("plugin has a VM")
    }

    /// Run `body` in a fresh sandboxed VM and return its result.
    fn eval<T: mlua::FromLuaMulti>(body: &str) -> mlua::Result<T> {
        let plugin = LuaPlugin::from_script("")?;
        inner(&plugin).arm();
        inner(&plugin).lua.load(body).eval()
    }

    #[test]
    fn handler_lookup_present_absent_and_non_function() {
        let plugin =
            LuaPlugin::from_script("counter = 0\nfunction on_tick() counter = counter + 1 end\n")
                .unwrap();
        let i = inner(&plugin);
        assert!(i.on_tick.is_some());
        assert!(i.on_chat.is_none());
        assert!(i.on_spawn.is_none());
        assert!(i.on_death.is_none());

        i.on_tick.as_ref().unwrap().call::<()>(()).unwrap();
        let counter: i32 = i.lua.globals().get("counter").unwrap();
        assert_eq!(counter, 1);

        assert!(LuaPlugin::from_script("on_tick = 5\n").is_err());
        assert!(LuaPlugin::from_script("function on_tick( error('boom') end\n").is_err());
        assert!(LuaPlugin::new("no-such-script.lua").is_err());
    }

    #[test]
    fn default_creates_no_vm() {
        let plugin = LuaPlugin::default();
        assert!(plugin.inner.is_none());
        assert!(plugin.clone().inner.is_none());
    }

    #[test]
    fn sandbox_hides_dangerous_globals() {
        for name in [
            "os",
            "io",
            "require",
            "package",
            "module",
            "ffi",
            "jit",
            "debug",
            "dofile",
            "loadfile",
            "load",
            "loadstring",
            "newproxy",
        ] {
            let nil: bool = eval(&format!("return {name} == nil")).unwrap();
            assert!(nil, "{name} must not be reachable");
        }
        let nil: bool = eval("return string.dump == nil").unwrap();
        assert!(nil);
        // Reaching it through _G or the environment finds nothing either.
        let nil: bool = eval("return _G.os == nil and getfenv(0).io == nil").unwrap();
        assert!(nil);
        assert!(eval::<()>("os.execute('true')").is_err());
        assert!(eval::<()>("local f = require('ffi')").is_err());
    }

    #[test]
    fn sandbox_keeps_safe_libraries() {
        let v: i64 =
            eval("return math.floor(2.5) + #table.concat({'a','b'}) + bit.band(7, 3)").unwrap();
        assert_eq!(v, 2 + 2 + 3);
        let s: String = eval("return string.rep('ab', 2):upper()").unwrap();
        assert_eq!(s, "ABAB");
    }

    #[test]
    fn bytecode_cannot_be_loaded() {
        // A source starting with the LuaJIT bytecode signature is rejected,
        // not executed as bytecode.
        assert!(LuaPlugin::from_script("\x1bLJ\x02\x00garbage").is_err());
        // No loader is reachable from a script either.
        assert!(eval::<()>("return loadstring('return 1')()").is_err());
    }

    #[test]
    fn collectgarbage_is_restricted() {
        let n: f64 = eval("return collectgarbage('count')").unwrap();
        assert!(n > 0.0);
        assert!(eval::<()>("collectgarbage('stop')").is_err());
    }

    #[test]
    fn infinite_loop_is_interrupted() {
        let limits = LuaLimits {
            instructions_per_call: 1_000_000,
            ..LuaLimits::default()
        };
        let err = LuaPlugin::from_script_with_limits("while true do end", limits).err();
        assert!(
            err.is_some_and(|e| e.to_string().contains("instruction budget")),
            "the hook, not something else, stopped the loop"
        );
        // Hot numeric loops are what the JIT compiles into traces.
        assert!(
            LuaPlugin::from_script_with_limits("local x = 0 while true do x = x + 1 end", limits)
                .is_err()
        );
        // Coroutines created by the script are covered too.
        assert!(
            LuaPlugin::from_script_with_limits(
                "coroutine.wrap(function() while true do end end)()",
                limits
            )
            .is_err()
        );
    }

    /// Compiled traces do not check hooks. The JIT compiler is off in the
    /// sandbox, so a loop that it would compile (and that ends by itself, so
    /// that this test fails instead of hanging if it ever is compiled) is
    /// counted to its last instruction.
    #[test]
    fn a_hot_loop_is_counted() {
        let limits = LuaLimits {
            instructions_per_call: 1_000_000,
            ..LuaLimits::default()
        };
        let hot_loop = "local x = 0 for i = 1, 5e6 do x = x + i end";
        let err = LuaPlugin::from_script_with_limits(hot_loop, limits).err();
        assert!(
            err.is_some_and(|e| e.to_string().contains("instruction budget")),
            "the loop ran past its budget"
        );
        // and under its budget it runs
        let short_loop = "local x = 0 for i = 1, 1e4 do x = x + i end";
        assert!(LuaPlugin::from_script_with_limits(short_loop, limits).is_ok());
    }

    /// A script that calls in a loop used to catch the error of the budget
    /// with every `pcall` and go on forever.
    #[test]
    fn the_end_of_the_budget_cannot_be_caught() {
        let limits = LuaLimits {
            instructions_per_call: 1_000_000,
            ..LuaLimits::default()
        };
        for script in [
            "while true do pcall(function() while true do end end) end",
            "while true do xpcall(function() while true do end end, function(e) return e end) end",
            "while true do
                coroutine.resume(coroutine.create(function() while true do end end))
            end",
            // caught at several depths
            "local function deep(n)
                pcall(deep, n + 1)
                while true do end
            end
            while true do pcall(deep, 1) end",
            // a handler that loops as well
            "while true do
                xpcall(function() while true do end end, function() while true do end end)
            end",
            // with another environment for the guards
            "setfenv(pcall, {})
            while true do pcall(function() while true do end end) end",
        ] {
            let err = LuaPlugin::from_script_with_limits(script, limits).err();
            assert!(
                err.is_some_and(|e| e.to_string().contains("instruction budget")),
                "{script}"
            );
        }
    }

    /// The guarded calls are the plain ones for every other error, values
    /// and yields included.
    #[test]
    fn guarded_calls_behave_like_the_plain_ones() {
        let (ok, a, b): (bool, i32, i32) =
            eval("return pcall(function(x, y) return x + 1, y + 1 end, 1, 2)").unwrap();
        assert_eq!((ok, a, b), (true, 2, 3));
        let (ok, message): (bool, String) = eval("return pcall(error, 'boom', 0)").unwrap();
        assert_eq!((ok, message.as_str()), (false, "boom"));
        let (ok, message): (bool, String) =
            eval("return xpcall(function() error('boom', 0) end, function(e) return e .. '!' end)")
                .unwrap();
        assert_eq!((ok, message.as_str()), (false, "boom!"));
        let (ok, a, b): (bool, i32, i32) =
            eval("return xpcall(function(x) return x, x + 1 end, error, 1)").unwrap();
        assert_eq!((ok, a, b), (true, 1, 2));
        let (ok, message): (bool, String) = eval(
            "return xpcall(function() error('boom', 0) end, function() error('worse', 0) end)",
        )
        .unwrap();
        assert_eq!((ok, message.as_str()), (false, "worse"));
        let (ok, value): (bool, i32) =
            eval("return coroutine.resume(coroutine.create(function(x) return x * 2 end), 21)")
                .unwrap();
        assert_eq!((ok, value), (true, 42));
        let (ok, message): (bool, String) =
            eval("return coroutine.resume(coroutine.create(function() error('boom', 0) end))")
                .unwrap();
        assert_eq!((ok, message.as_str()), (false, "boom"));
        // a yield from inside a protected call
        let total: i32 = eval(
            "local co = coroutine.wrap(function()
                local ok, got = pcall(function() return coroutine.yield(1) + 1 end)
                coroutine.yield(got)
            end)
            return co() + co(10)",
        )
        .unwrap();
        assert_eq!(total, 1 + 11);
    }

    #[test]
    fn handler_loop_is_interrupted_and_budget_rearms() {
        let limits = LuaLimits {
            instructions_per_call: 1_000_000,
            ..LuaLimits::default()
        };
        let plugin = LuaPlugin::from_script_with_limits(
            "n = 0\nfunction on_tick() n = n + 1 if n == 1 then while true do end end end",
            limits,
        )
        .unwrap();
        let i = inner(&plugin);
        let f = i.on_tick.as_ref().unwrap();
        i.arm();
        assert!(f.call::<()>(()).is_err());
        i.arm();
        f.call::<()>(()).unwrap();

        // the hook is still there after it ended a call: every call of a
        // handler that always loops is ended
        let plugin =
            LuaPlugin::from_script_with_limits("function on_tick() while true do end end", limits)
                .unwrap();
        let i = inner(&plugin);
        let f = i.on_tick.as_ref().unwrap();
        for _ in 0..3 {
            i.arm();
            let err = f.call::<()>(()).unwrap_err();
            assert!(err.to_string().contains("instruction budget"), "{err}");
        }
    }

    #[test]
    fn memory_limit_is_enforced() {
        let limits = LuaLimits {
            memory_bytes: 8 * 1024 * 1024,
            ..LuaLimits::default()
        };
        let err = LuaPlugin::from_script_with_limits(
            "local t = {} for i = 1, 1e9 do t[i] = ('x'):rep(1000) .. i end",
            limits,
        )
        .err();
        assert!(matches!(err, Some(mlua::Error::MemoryError(_))), "{err:?}");
        let err = LuaPlugin::from_script_with_limits("local s = ('x'):rep(1e9)", limits);
        assert!(err.is_err());
        // A small script still fits.
        assert!(LuaPlugin::from_script_with_limits("x = ('x'):rep(1000)", limits).is_ok());
    }

    #[test]
    fn bot_slot_is_cleared_when_a_call_unwinds() {
        let slot: BotSlot = Arc::new(Mutex::new(None));
        // Only the drop behaviour matters; a real `Client` is not needed to
        // observe that the guard runs on unwind.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = BotGuard(&slot);
            panic!("handler unwound");
        }));
        assert!(result.is_err());
        assert!(lock_bot(&slot).is_none());
    }

    #[test]
    fn non_finite_numbers_are_rejected() {
        assert!(finite(&[1.0, -2.5, 0.0]).is_ok());
        assert!(finite(&[f64::NAN]).is_err());
        assert!(finite(&[1.0, f64::INFINITY]).is_err());
        assert!(finite(&[f64::NEG_INFINITY]).is_err());
        assert!(parse_look(1e40, 0.0).is_err());
        assert!(parse_look(0.0, -1e40).is_err());
        assert_eq!(parse_look(90.0, -45.0).unwrap(), (90.0, -45.0));
    }

    #[test]
    fn bot_table_has_go_to_and_goto() {
        let plugin = LuaPlugin::from_script("").unwrap();
        let ok: bool = inner(&plugin)
            .lua
            .load("return type(bot.go_to) == 'function' and type(bot['goto']) == 'function'")
            .eval()
            .unwrap();
        assert!(ok);
        // Without a connected bot, calls fail with a Lua error, not a panic.
        assert!(
            inner(&plugin)
                .lua
                .load("bot.go_to(0/0, 0, 0)")
                .exec()
                .is_err()
        );
        assert!(inner(&plugin).lua.load("bot.username()").exec().is_err());
    }

    #[test]
    fn walk_direction_parse() {
        assert_eq!(parse_dir("forward").unwrap(), WalkDirection::Forward);
        assert_eq!(parse_dir("back").unwrap(), WalkDirection::Backward);
        assert_eq!(parse_dir("backward").unwrap(), WalkDirection::Backward);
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
        assert!(parse_dir("").is_err());
        assert!(parse_dir("sideways").is_err());
    }

    #[test]
    fn block_pos_floors_negative_fraction() {
        assert_eq!(block_pos(-0.5, 64.9, -1.5), BlockPos::new(-1, 64, -2));
    }
}
