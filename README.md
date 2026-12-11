# Dripleaf

Dripleaf is a fork of [Azalea](https://github.com/azalea-rs/azalea), the Rust library for
Minecraft bots and clients. It differs in two ways:

- It speaks Minecraft Java 1.21.4 (protocol 769) only.
- It fixes many bugs and adds limits, so a bot can run for a long time and survive bad
  input from a server.

The API is Azalea's and the crates keep their `azalea-*` names. Most Azalea code and
examples work unchanged. For the API, read [Azalea's documentation](https://azalea.rs).
[Differences from Azalea](#differences-from-azalea) lists what changed.


## Base

Dripleaf starts from Azalea `main` at commit `0d38e0dc` (Azalea 0.16.0, Minecraft 26.2),
tagged `fork-base`. `git log fork-base..` shows every Dripleaf change.

This is current Azalea (Bevy 0.20, newer physics) with the protocol layer moved back to
1.21.4, not Azalea's old 1.21.4 release (0.11):

- Game data (blocks, shapes, registries, entity metadata, default item components,
  language) is generated from the 1.21.4 game files.
- Each packet was checked field by field against vanilla 1.21.4. Of 259 packets, 32 were
  changed, 25 that exist only in newer versions were removed, and 3 were added back.
- Movement and inventory rules that changed after 1.21.4 follow 1.21.4 again.

The backport was tested against a local Paper 1.21.4 server and against packet and
movement captures of a vanilla 1.21.4 client. The captures and capture tools are not in this
repo.


## Using it

Dripleaf is not on crates.io. Add it as a git dependency:

```toml
[dependencies]
azalea = { git = "https://github.com/CaptainParis/dripleaf" }

[patch.crates-io]
simdnbt = { git = "https://github.com/CaptainParis/dripleaf" }
```

To pin a version, add the same `rev = "<commit>"` to both lines.

You need both lines and a nightly compiler:

- Dripleaf ships a fixed copy of `simdnbt` in `vendor/simdnbt`. Cargo applies `[patch]`
  only from your own project, so you must repeat it. The crates.io version stops at 511
  levels of NBT nesting instead of 512, and its compound iterator reads one element too far.
- Dripleaf is tested with `nightly-2026-11-19`. Put the same channel in your
  `rust-toolchain.toml`.

A bot looks the same as in Azalea. See the [examples](azalea/examples).

## Changes

Full detail is in [docs/CHANGES.md](docs/CHANGES.md), including the list of
[44 upstream bugs fixed](docs/CHANGES.md#upstream-bugs-fixed).

- Memory: leaks fixed, maps shrink, smaller chunk sections, compressed light, limits per
  client (chunks, 4096 entities, cookies, frames per `Update`).
- Bad packets: vanilla's limits on strings, lists, VarInts and NBT, a 64 MiB budget per
  packet, no panics on network data, 17 new fuzz targets.
- Chat: no exponential or quadratic parsing, bounded rendering, signed chat as in vanilla
  1.21.4.
- Physics: movement checked tick by tick against a vanilla 1.21.4 client.
- `Update` runs once per game tick (20 a second), just before `GameTick`, or up to 60 a
  second while woken (`FrameWake`). Each connection has its own reader and writer task.
- New API: `azalea_physics::predict::step`, `GamePacketHooks`, `AppResources`,
  `FrameTimeHook`, `decode_errors()`.

## Differences from Azalea

Code written for upstream Azalea may need changes. The main ones:

- Only Minecraft 1.21.4 works. Packets that exist only in newer versions are gone, and so
  are item checksums (`HashedStack`).
- You need the simdnbt patch and nightly Rust. See [Using it](#using-it).
- Each app runs its systems on one thread. The `azalea` crate's `multi_threaded`
  feature (off by default) turns on Bevy's multi-threaded executor.
- Bad packets, chunks outside the chunk ring, entities past 4096 per client, and chat NBT
  over 2 MiB are dropped or close the connection.
- Don't use `Changed<Physics>` or `Changed<FluidOnEyes>` to run code every tick.
- Several signatures changed (`Section::new`, `ChunkStorageTrait::block_writes()`, `f64`
  distances, per-axis `min` and `max`).

[docs/CHANGES.md](docs/CHANGES.md#differences-from-azalea) has the full list.

## Benchmarks

The suite is in [`bench/`](bench). Full results, with the 20-bot comparison against
upstream 0.11 and the fork point, are in [docs/BENCHMARKS.md](docs/BENCHMARKS.md). Against
the fork point, Dripleaf uses less live heap with 20 bots (141 vs 155 MiB at the end of
moving) and about the same CPU.

[ZenithProxy](https://github.com/rfresh2/ZenithProxy) 3.8.2 (1.21.4) is a Java proxy that
keeps an account online and lets a player take it over. Against a local vanilla 1.21.4
server (2026-12-11, one run per cell; pearl memory and CPU from 3 runs, pull time from one
run after the latency fix):

| | Dripleaf bot | Dripleaf + proxy | ZenithProxy (JVM) | ZenithProxy (native) |
|---|---|---|---|---|
| 1 account, idle: RSS (MiB) | 35.4 | 37.1 | 317.7 | 184.1 |
| Each extra account: RSS (MiB) | 10.2 | 20.0 | 296.5 | 179.7 |
| Rejoin after a kick, median (s) | 1.3 | 1.2 | 2.6 | 2.6 |
| Pearl puller, idle: RSS (MiB) | 40 | - | 301 (with PearlPlus) | - |
| Pearl puller, idle: CPU (ms per second) | 7 | - | 29 (with PearlPlus) | - |
| Pearl pull, whisper to teleport, median (s), bot in reach / 6 blocks away | 0.095 / 0.80 | - | 0.05 / 0.59 | - |

A handover is slower on Dripleaf: about 120 ms to the last chunk, against about 55 ms for
ZenithProxy, and 2 s on the first join, when it refreshes the world. ZenithProxy pulls a
pearl faster. See [docs/BENCHMARKS.md](docs/BENCHMARKS.md#2026-12-11) for method, CPU and the
rest.

## Passthrough proxy

The `dripleaf-proxy` crate lets a vanilla 1.21.4 client take over a running bot:

- The bot's process listens on a port (127.0.0.1 by default). When you join, the proxy
  sends you the bot's world and hands you the same server connection.
- You play as the bot's account. The server sees no reconnect.
- When you leave, the bot takes control back.
- A joining player is checked with Mojang's session server, or by name on an offline
  listener that accepts only loopback. The player must be on the bot's allow list.
- Connections that have not logged in are limited per listener and per address. A
  non-loopback address with 5 refused logins in 10 minutes (not on the allow list, or not
  authenticated) is banned from that listener for 15 minutes.
- After a complete world refresh, the proxy keeps the replay data for 90 s after you
  leave, so joining again within that time needs no refresh.
- While a player is attached, the bot's app runs 60 frames a second; otherwise once per
  game tick.
- `compression_threshold` can be `null` (no compression, for a client on the same
  machine). The link uses a fast deflate level.
- The bot keeps serving players after it reconnects to the server.

To use it: take a port from a `Registry`, add `ProxyPlugin` to the bot, start an
`Acceptor`, and mark the bot joinable once it is in play and not joinable when it
disconnects. See [`dripleaf-proxy/examples/attach.rs`](dripleaf-proxy/examples/attach.rs)
and the crate docs.

## Known issues

- A handover can miss some data. The proxy refreshes the world at most once a minute and 3
  times in 10 minutes (`attach.refresh_min_interval` in seconds,
  `attach.refresh_max_per_10min`). Outside these limits, or when the server does not
  resend, the player can miss some block entity data (campfire and decorated pot contents,
  banner patterns, head skins), item frames, paintings, and entity equipment and metadata
  near the bot. The nearest chunks are never resent, so some data can be missing even
  after a refresh. The player is told.
- Live memory grows slowly with dimension changes (about 1.2 MB over 300 portal trips). A
  reconnect frees it.
- On servers that move clients between a waiting server and a main server, memory grew
  after each move. The cause is unknown.
- The reader and writer tasks add some resident memory per process and per client.
- A stuck connection can take up to 70 s to close by itself.
- Physics not done: honey, sweet berry bushes, powder snow, the Weaving effect.
- Writes straight to `Section::states` do not change the section version. Use the setters.
- `Event::Login` fires once per connection, not again after the server sends the client
  back to configuration (upstream behavior).
- The memory numbers in the benchmarks were measured with no mobs, no other players and almost no
  block entities nearby.

## Running the tests

```sh
cargo test --workspace
```

Some tests use a counting allocator, so each runs as its own test binary. The bench suite
needs Minecraft server jars and Java, so it is not part of `cargo test`. See
[`bench/README.md`](bench/README.md).

## Credit and license

Dripleaf is built on [Azalea](https://github.com/azalea-rs/azalea), by mat and the Azalea
contributors. Almost all of the code is theirs. Report Dripleaf bugs in this repository's
issues, not to the Azalea project.

Azalea is MIT licensed, Copyright (c) 2022 mat. Dripleaf keeps that license and notice in
[LICENSE.md](LICENSE.md).

`vendor/simdnbt` is a modified copy of [simdnbt](https://github.com/azalea-rs/simdnbt)
0.10.0, also MIT licensed (see [vendor/simdnbt/LICENSE](vendor/simdnbt/LICENSE)).
