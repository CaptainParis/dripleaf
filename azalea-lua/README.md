# azalea-lua

Script an Azalea bot in Lua (LuaJIT via mlua). One `LuaPlugin` per bot; it is the
`ClientBuilder` state, and `LuaPlugin::handle` is the handler. See [`examples/lua_bot.rs`](examples/lua_bot.rs).

Run the example (offline bot on a local server):

```sh
cargo run --example lua_bot -- azalea-lua/examples/bot.lua localhost bot
```

Script handlers (all optional): `on_spawn()`, `on_tick()`, `on_chat(sender, message)`, `on_death()`.
Global `bot` table: `chat(msg)`, `position() -> x, y, z`, `look(yaw, pitch)`, `jump()`,
`walk(dir)` (`"forward"`, `"back"`, `"left"`, `"right"`, `"forward_left"`, `"forward_right"`,
`"backward"`, `"backward_left"`, `"backward_right"`, `"none"`), `stop()`,
`goto(x, y, z)` (alias `go_to`, since `goto` is a keyword in newer Lua), `block(x, y, z) -> name|nil`, `health()`, `food()`, `username()`. Handler
errors are logged and do not crash the bot.

Scripts are sandboxed: only `base`, `table`, `string`, `math` and `bit` are available, with no
`os`, `io`, `require`, `ffi`, `debug`, `load*` or `dofile`. A memory limit (64 MiB) and an
instruction budget per call (50M) stop runaway scripts; change them with `LuaLimits` and
`LuaPlugin::new_with_limits`. The error that ends a call over its budget can't be caught with
`pcall`. `LuaPlugin::default()` is inert and creates no Lua state.

For a swarm give each account its own state with `add_account_with_state(account, LuaPlugin::new(path)?)`; clones share one Lua state.
