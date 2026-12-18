# Dripleaf

Fork of [Azalea](https://github.com/azalea-rs/azalea) for Minecraft Java 1.21.4. Same API, crates keep `azalea-*` names. API docs: [azalea.rs](https://azalea.rs).

The API is Azalea's and the crates keep their `azalea-*` names, so read [Azalea's documentation](https://azalea.rs). What changed is in [docs/CHANGES.md](docs/CHANGES.md).

## Install

```toml
[dependencies]
azalea = { git = "https://github.com/CaptainParis/dripleaf" }

[patch.crates-io]
simdnbt = { git = "https://github.com/CaptainParis/dripleaf" }
```

Both lines are required: Dripleaf ships a fixed `simdnbt` in `vendor/simdnbt`, and the `[patch]` only applies from your own project. Pin a version by adding the same `rev` to both lines. Use the nightly channel from `rust-toolchain.toml`.

Bots look the same as in Azalea; see the [examples](azalea/examples).

## Differences from Azalea

- 1.21.4 only. Newer-version packets and `HashedStack` are gone.
- Systems run on one thread by default; the `multi_threaded` feature turns on Bevy's executor.
- `Update` runs once per game tick. Do not use `Changed<Physics>` or `Changed<FluidOnEyes>` for per-tick logic.
- Bad input is dropped or closes the connection: oversized strings, lists, VarInts and NBT, chunks outside the chunk ring, more than 4096 entities per client.
- Signature changes: `Section::new`, `ChunkStorageTrait::block_writes()`, `f64` distances, per-axis `min`/`max`.

Full list: [docs/CHANGES.md](docs/CHANGES.md#differences-from-azalea).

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

The [`azalea-lua`](azalea-lua) crate runs a bot's logic in Lua. See [`azalea-lua/examples/lua_bot.rs`](azalea-lua/examples/lua_bot.rs).

## Known issues

- A handover can miss data near the bot (block entity contents, item frames, paintings, equipment). World refreshes are rate-limited; the player is told.
- Memory grows slowly with dimension changes; a reconnect frees it.
- Writes straight to `Section::states` do not bump the section version. Use the setters.

## License

```sh
cargo test --workspace
```

The bench suite needs Minecraft server jars and Java and is not part of `cargo test`: see [`bench/README.md`](bench/README.md).

## Credit and license

Built on [Azalea](https://github.com/azalea-rs/azalea) by mat and the Azalea contributors; almost all of the code is theirs. Report Dripleaf bugs in this repository.

MIT licensed, see [LICENSE.md](LICENSE.md). `vendor/simdnbt` is a modified copy of [simdnbt](https://github.com/azalea-rs/simdnbt) 0.10.0, also MIT ([vendor/simdnbt/LICENSE](vendor/simdnbt/LICENSE)).
