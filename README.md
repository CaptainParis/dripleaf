# Dripleaf

Fork of [Azalea](https://github.com/azalea-rs/azalea) for Minecraft Java 1.21.4. Same API, crates keep `azalea-*` names. API docs: [azalea.rs](https://azalea.rs).

- Base: Azalea `0d38e0dc` (tag `fork-base`), protocol backported to 1.21.4.
- Changes and API differences: [docs/CHANGES.md](docs/CHANGES.md).

## Install

```toml
[dependencies]
azalea = { git = "https://github.com/CaptainParis/dripleaf" }

[patch.crates-io]
simdnbt = { git = "https://github.com/CaptainParis/dripleaf" }
```

Both entries are required. Nightly toolchain from `rust-toolchain.toml`. Examples: [`azalea/examples`](azalea/examples).

## Benchmarks

20 bots, one process, vs azalea main:

| | Dripleaf | azalea main |
|---|---|---|
| Idle: live heap (MiB) | 15.9 | 17.1 |
| Moving: live heap, peak (MiB) | 160 | 190 |
| Moving: RSS, peak (MiB) | 194 | 688 |
| Idle: CPU (ms/bot/s) | 1.3 | 3.5 |
| Moving: CPU (ms/bot/s) | 6.2 | 9.3 |

vs [ZenithProxy](https://github.com/rfresh2/ZenithProxy) 3.8.3:

| | Dripleaf | ZenithProxy (JVM) | ZenithProxy (native) |
|---|---|---|---|
| Idle, 1 account: RSS (MiB) | 35 | 296 | 203 |
| Per extra account: RSS (MiB) | 11 | 296 | 196 |
| Moving, 5 accounts: CPU (ms/account/s) | 7.3 | 61 | 24 |

[Pearl puller](https://github.com/CaptainParis/pearl-puller), idle: 40 MiB RSS, 7 ms/s CPU. ZenithProxy with PearlPlus: 301 MiB, 29 ms/s.

## Crates

The [`azalea-attach`](azalea-attach) crate lets a vanilla 1.21.4 client take over a running bot through the bot's own connection; the server sees no reconnect. The client is checked with Mojang's session server and must be on the bot's allow list. The bot takes back control when the client leaves. See [`azalea-attach/examples/attach.rs`](azalea-attach/examples/attach.rs).

The [`azalea-lua`](azalea-lua) crate runs a bot's logic in Lua, see [`azalea-lua/examples/lua_bot.rs`](azalea-lua/examples/lua_bot.rs).

## Known issues

- A handover can miss data near the bot (block entity contents, item frames, paintings, equipment). World refreshes are rate-limited; the player is told.
- Memory grows slowly with dimension changes; a reconnect frees it.
- Writes straight to `Section::states` do not bump the section version — use the setters.

## License

MIT ([LICENSE.md](LICENSE.md)). Built on Azalea by mat and contributors. `vendor/simdnbt` is a modified [simdnbt](https://github.com/azalea-rs/simdnbt) 0.10.0, MIT.
