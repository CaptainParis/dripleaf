# Dripleaf

Dripleaf is a fork of [Azalea](https://github.com/azalea-rs/azalea), the Rust library for
Minecraft bots and clients. It differs in two ways:

- It speaks **Minecraft Java 1.21.4** (protocol 769) only.
- It fixes many bugs and adds limits, so a bot can run for a long time and survive bad
  input from a server.

The API is Azalea's, and the crates keep their `azalea-*` names. Most Azalea code and
examples work unchanged. For the API, read [Azalea's documentation](https://azalea.rs).
[Differences from Azalea](#differences-from-azalea) lists what changed.

## Base

Dripleaf starts from Azalea `main` at commit `0d38e0dc` (Azalea 0.16.0, Minecraft 26.2),
tagged `fork-base`. `git log fork-base..` shows every Dripleaf change.

It is not Azalea's old 1.21.4 release (0.11). It is current Azalea (Bevy 0.20, newer
physics) with the protocol layer moved back to 1.21.4:

- Game data (blocks, shapes, registries, entity metadata, default item components,
  language) is generated from the 1.21.4 game files.
- Each packet was checked field by field against vanilla 1.21.4. Of 259 packets, 32 were
  changed, 25 that exist only in newer versions were removed, and 3 were added back.
- Movement and inventory rules that changed after 1.21.4 follow 1.21.4 again.

The backport was tested against a local Paper 1.21.4 server, and against packet and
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
- Build with nightly Rust. Dripleaf is tested with `nightly-2026-11-19`; put the same
  channel in your `rust-toolchain.toml`.

A bot looks the same as in Azalea. See the [examples](azalea/examples).

## Changes

[Upstream bugs fixed](#upstream-bugs-fixed) lists each bug on its own.

### Memory

- **Leaks fixed.** Enchantment effects are freed when the registries drop.
  `ItemStack::with_component` drops the component it replaces (from
  [upstream PR #403](https://github.com/azalea-rs/azalea/pull/403), not merged upstream).
- **Maps shrink.** The shared chunk map removes unloaded chunks. Entity indexes drop
  entities that left and empty sets. `Worlds` forgets worlds no client holds.
- **Far moves free the old chunks** at once.
- **Smaller chunk sections.** A paletted container that holds one value keeps it inline
  (16 bytes, not 104), and `BitStorage` takes 40 bytes, not 64. A section takes 48 bytes,
  not 224.
- **Less per bot.** The secure chat state allocates nothing until chat arrives (it was
  about 38 KiB per login). Inventory boxes its menus (104 bytes, not 3,064; from upstream).
- **Light is compressed.** Light sections that are not all 0 or all 15 are stored as LZ4,
  or raw if LZ4 is not smaller. They read back as the bytes the server sent.
- **Limits per client:**
  - Only chunks within view distance + 3 of the player are stored (the vanilla chunk ring).
  - At most 4096 entities (`ResourceBounds::entity_cap`). Past that, the farthest
    non-player entities are dropped.
  - At most 256 cookies of at most 5 KiB each.
  - Refused chunks and dropped entities are counted in `decode_errors()` (`ChunkCap`,
    `EntityCap`).
  - One `Update` takes at most 16384 frames or about 4 MiB (the last frame may go over).
    The rest waits for the next `Update`.
- **The network read buffer** frees bytes it has read, even when reads end mid-frame.

### Bad packets

- **Vanilla's limits** for strings, lists, VarInts, NBT depth (512) and NBT size (2 MiB).
  Over a limit is an error, not a huge allocation. Chat NBT also has the 2 MiB limit
  (vanilla has none).
- **Each packet has a 64 MiB memory budget.**
- **Compressed frames** inflate to at most their declared size, at most 8 MiB.
- **A bad packet does not kill the bot:**
  - A broken frame closes the connection.
  - Most other bad packets are dropped and counted.
  - A bad inventory packet makes the client ask the server for a fresh copy.
  - A bad chunk is treated as not loaded.
  - `BadPacketEvent` carries the bytes of every bad packet.
- **No panics on network data.** In the crates that read network data (protocol, buf, core,
  chat, world, entity, inventory, physics, the client plugins and `simdnbt`), every
  `unwrap`, `expect`, `panic!`, assert, index, slice and integer division was turned into an
  error, removed, or marked `// network-safe: <reason>`. A test fails on a new one without a
  reason. Arithmetic overflow was reviewed by hand only.
- **Fuzzing:** 17 new fuzz targets, plus the 10 from upstream.
- **Counters:** `azalea_protocol::decode_errors()` counts decode errors by kind.

### Chat

- **No exponential or quadratic parsing.** A chain of translate components no longer
  parses 2^depth times. Five other quadratic paths are linear.
- **Bounded rendering.** Each translation argument renders once, and one render has a
  budget, so repeated `%1$s` can't expand to millions of characters.
- **Signed chat follows vanilla 1.21.4:** last-seen messages, acknowledgements and signed
  command arguments (such as `/msg`).
- **Signing keys are renewed** 6 hours before they expire.
- **The chat session is sent once, after login.**

### Physics

Movement was compared tick by tick with a recorded vanilla 1.21.4 client. Fixes:

- Firework rockets boost an elytra glide.
- Soul sand slows the player. Cobwebs hold the player.
- The block under the player is found as vanilla does (matters at edges and on slabs).
- Bubble columns push the same way every time.
- Attribute modifiers apply in vanilla's order. NaN values are cleaned up as vanilla does.
- A move is at most 32 blocks a tick, so a huge or NaN velocity can't stall physics.
- Walking backward works.

### Network and timing

- **`Update` runs 60 times a second**, as documented (it ran about 113 to 115).
- **Each connection has its own reader and writer task** for decryption, decompression,
  compression and encryption, off the main thread.
- **Entity systems skip unchanged entities** and look up worlds and chunks less often.
- **One zlib decoder per thread**, not one per frame.
- **Background tasks have time limits:** 30 s to connect; 60 s for the session-server join,
  certificates, each write and each pathfinder search. Each task knows its client.

### World

- **Light is stored per chunk** and freed with it.
- **Block entities** are stored only with the `ReplayStorage` component, or
  `KeepSignBlockEntities` for signs only. Both are off by default.
- **Each chunk section has a version** that changes on every block write.
- **`World::snapshot`** copies the blocks near a point.
- **Leaving the End works.** The client answers the credits screen.
- **Chunks sent just before a dimension change** stay with the old world.
- **Faster section decoding** for single-value and small-palette sections (see
  [Benchmarks](#benchmarks)).

### New API

- `azalea_physics::predict::step` runs one player tick as a plain function. Its result is
  bit-identical to the client's own tick.
- `GamePacketHooks` sees each game packet before the client handles it.
- Metrics: `AppResources` (chunk, entity and light memory per client), `FrameTimeHook`
  (time per frame), `decode_errors()`.
- Hooks for handing a running session to a vanilla client: frame tap, forwarded writes,
  switchable automatic replies, frozen player, stored state. Each is off unless you add
  its component. [`dripleaf-proxy`](#passthrough-proxy) uses them.

### Upstream bugs fixed

Bugs in upstream Azalea at the fork point (18 is in simdnbt), all fixed in Dripleaf.

<details>
<summary>44 bugs</summary>

1. Enchantment effects were never freed (about 5.6 KB per reconnect).
2. `ItemStack::with_component` leaked the component it replaced.
3. The shared chunk map kept an entry for every chunk it had ever seen.
4. Entity indexes kept empty sets, and kept entities of unloaded worlds.
5. `Update` ran about 113 to 115 times a second instead of 60.
6. Chat certificates were copied every frame (12 allocations per frame).
7. A client could not leave the End the first time.
8. Chunks and block updates sent just before a dimension change landed in the new world.
9. The server-side `hasJoined` URL could not be changed.
10. The read buffer kept every byte when reads ended in the middle of a frame.
11. Each compressed frame created a new zlib decoder.
12. A negative compression threshold turned compression on instead of off.
13. Cookies had no limit on count or size.
14. A translation that repeats `%N$s` could expand to millions of characters, and `%0$s`
    panicked in debug builds.
15. A chain of translate components was parsed 2^depth times. Five more chat paths were
    quadratic.
16. A VarInt longer than 5 bytes was accepted, and its rest was read as the next field.
17. Styled number formats failed to decode.
18. simdnbt stopped at 511 levels of NBT instead of 512, and its compound iterator read one
    element too far.
19. A registry entry that failed to parse shifted the id of every entry after it.
20. A global palette with few bits did not read back the same (found by fuzzing).
21. Translate arguments that are lists of numbers did not read back (found by fuzzing).
22. Positions near the edge of `i32` overflowed, and `i32::MIN % -1` panicked (found by
    fuzzing).
23. Enchantment level clamping panicked with inverted or NaN bounds.
24. `jump_from_ground` panicked when the entity's world was not loaded.
25. `min` and `max` on vectors used x for every axis.
26. Every backward walk direction was lost.
27. Bubble column pushes were random.
28. Firework rockets did nothing while gliding.
29. The block under the player was read at the wrong height, so slabs and block edges
    were wrong.
30. A huge velocity made a physics step very slow, and a NaN move while sneaking never
    ended.
31. Attribute modifiers applied in random order, and NaN values were not cleaned up.
32. A potion effect with the largest amplifier overflowed.
33. Writing a player info update with `update_hat` panicked.
34. A chunk position with a negative x encoded as another chunk.
35. Maps in packets (recipes, advancements, stats, item components) were encoded in random
    order.
36. Swap clicks copied the item instead of moving it.
37. The chat session was sent too early and then again with the same key, so signed
    messages failed.
38. A failed session-server join waited for the server's timeout instead of closing.
39. A teleport was not accepted when the player had no position yet.
40. An entity added by `AddEntity` faced yaw 0 and pitch 0 until it moved.
41. `start_client` and the swarm panicked with "Entity not yet spawned" when a connection
    was reset at once.
42. After a far move, the chunks around the old position stayed in memory until new chunks
    took their slots.
43. A section's block count treated cave air and void air as blocks. It could also wrap,
    or panic in debug builds.
44. `EntityIdIndex::insert` left stale entries when an id or an entity was reused, so a
    lookup of the old entity answered with the new one's id (fixed upstream after the fork
    point).

</details>

## Passthrough proxy

The `dripleaf-proxy` crate lets a vanilla 1.21.4 client take over a running bot:

- The bot's process listens on a port (127.0.0.1 by default). When you join, the proxy
  sends you the bot's world and hands you the same server connection.
- You play as the bot's account. The server sees no reconnect.
- When you leave, the bot takes control back.
- A joining player is checked with Mojang's session server, or by name on an offline
  listener that accepts only loopback. The player must be on the bot's allow list.
- Connections that have not logged in are limited per listener and per address. A
  non-loopback address with 5 refused logins in 10 minutes is banned from that listener
  for 15 minutes.

To use it: take a port from a `Registry`, add `ProxyPlugin` to the bot, start an
`Acceptor`, and mark the bot joinable once it is in play and not joinable when it
disconnects. See [`dripleaf-proxy/examples/attach.rs`](dripleaf-proxy/examples/attach.rs)
and the crate docs.

## Benchmarks

The suite is in [`bench/`](bench). It builds the same bot program against:

- **Upstream 0.11** (Minecraft 1.21.4).
- **The fork point** `0d38e0dc` (Minecraft 26.2).
- **Dripleaf** (Minecraft 1.21.4).

Each played a local vanilla server of its own version, with the same seed and scenario.
Each run was done twice; cells show `run 1 / run 2`.

The Dripleaf numbers are from commit `265ad13f`. They do not include later changes such as
compressed light, freeing old chunks after a far move, and the entity system changes. See
[Live heap after the smaller sections](#live-heap-after-the-smaller-sections) for a newer
comparison.

20 bots in one process:

| | Upstream 0.11 (1.21.4) | Fork point (26.2) | Dripleaf (1.21.4) |
|---|---|---|---|
| Idle: live heap (MiB) | 13.1 / 13.1 | 16.2 / 16.0 | 19.9 / 20.2 |
| Idle: resident memory (MiB) | 122.2 / 132.8 | 50.9 / 52.0 | 57.6 / 57.9 |
| Moving: live heap (MiB) | 156.8 / 157.0 | 154.8 / 155.0 | 220.6 / 221.3 |
| Moving: resident memory (MiB) | 898.4 / 918.2 | 543.5 / 593.4 | 519.3 / 510.1 |
| Idle: CPU (ms per bot per second) | 2.19 / 1.92 | 4.02 / 5.81 | 3.97 / 4.03 |
| Moving: CPU (ms per bot per second) | 15.6 / 15.9 | 9.7 / 11.8 | 9.3 / 10.4 |
| Moving: chunk map entries for 5534 loaded chunks | 10900 / 10900 | 10900 / 10812 | 5534 / 5534 |
| Reconnect: heap kept per bot per cycle (KiB) | 62.7 / 42.8 | 5.1 / 7.6 | 0.4 / 0.8 |
| Reconnect: seconds per cycle | 11.9 / 12.0 | 3.6 / 3.7 | 3.4 / 3.5 |

Reading one 1.21.4 chunk section (Criterion, same code in both; the fork point reads the
26.2 format, so it is not here):

| Palette | Upstream 0.11 | Dripleaf |
|---|---|---|
| One block state for the whole section | 167.7 ns | 56.4 ns |
| Linear, 4 bits | 3.75 µs | 0.53 µs |
| Hash map, 6 bits | 3.56 µs | 0.94 µs |
| Global, 15 bits | 4.16 µs | 4.44 µs |

Notes:

- **Compare Dripleaf with the fork point.** About 650 upstream commits lie between 0.11 and
  the fork point, so most of the gap to 0.11 is upstream work. The fork point plays a
  different game version, so small differences may come from that.
- **Dripleaf used more live heap while moving** (221 vs 155 MiB), likely because it kept
  uncompressed light data; upstream drops it. Resident memory matched the fork point.
- **0.16 uses more idle CPU than 0.11:** about 50 ms/s fixed plus 1.5 ms per bot, against
  10 to 13 ms fixed for 0.11. This comes from upstream; the cause was not investigated.
- **0.11's reconnect numbers are inflated.** After a rejoin, 0.11 sends a packet the server
  rejects, so 100 cycles became about 5600 joins. Per real rejoin, 0.11 kept 22.4 /
  15.0 KiB.
- **Builds differ beyond the library.** 0.11 uses rustc 1.85 and Bevy's single-threaded
  executor; the others use rustc 1.102 and the multi-threaded executor. All use glibc
  malloc, which drives resident memory; live heap does not depend on it.
- **Run-to-run spread:** live heap within 2 %. Resident memory, CPU and reconnect numbers
  vary more (up to 2x for small reconnect values). The machine was shared.

### Live heap after the smaller sections

A later run with the same bench and scenario compared Dripleaf before and after the smaller
sections, chat state and inventory, 5 runs each, run in turn on one machine (2026-12-06).
The fork point column comes from 5 runs of the same bench on 2026-11-28, against a 26.2
server. Cells show the median and the range, in MiB of live heap.

| | Fork point (26.2) | Dripleaf before | Dripleaf after |
|---|---|---|---|
| Idle, 1 bot | 10.89 (10.74-10.92) | 11.71 (11.64-11.83) | 10.93 (10.90-11.06) |
| Idle, 20 bots | 16.40 (15.82-16.43) | 17.44 (17.32-17.55) | 15.70 (15.54-15.99) |
| End of moving, 20 bots | 155.06 (154.86-155.35) | 157.90 (157.61-158.12) | 141.04 (140.65-141.28) |
| Peak while moving, 20 bots | 165.82 (163.87-167.09) | 162.34 (160.28-163.58) | 144.56 (143.63-145.89) |

Dripleaf now uses less live heap than the fork point with 20 bots, idle and moving. With
one idle bot the two are even; most of that heap is the fixed cost of the app, not the
bot. CPU time while idle and moving did not change beyond the spread between runs.

### Against ZenithProxy

[ZenithProxy](https://github.com/rfresh2/ZenithProxy) 3.8.2 (1.21.4) is a Java proxy that
keeps an account online and lets a player take it over. It ran on the JVM (`-Xmx300M`) and
as its native build (`-Xmx225M`), each with its own launcher's flags. It was compared with
a plain Dripleaf bot and a Dripleaf bot with the passthrough proxy, against a local vanilla
1.21.4 server with loopback-only networking.

Dripleaf runs all accounts in one process. ZenithProxy runs one process per account, so
its numbers are summed. Memory is RSS. With the proxy, each Dripleaf bot has its own Bevy
app; plain bots share one. So at 5 accounts the column difference is not the proxy alone.
The proxy rows used an earlier build of `dripleaf-proxy` than the one in this repo.

| | Dripleaf bot | Dripleaf + proxy | ZenithProxy (JVM) | ZenithProxy (native) |
|---|---|---|---|---|
| 1 account, idle: RSS (MiB) | 39.7 / 39.9 | 41.3 / 41.0 | 292.9 / 290.5 | 180.3 / 183.1 |
| 1 account, after moving: RSS (MiB) | 99.6 / 91.4 | 112.1 / 99.4 | 304.6 / 297.8 | 179.7 / 175.7 |
| 1 account, moving: CPU (ms per second) | 50.9 / 46.1 | 59.2 / 55.7 | 65.4 / 63.1 | 25.7 / 26.5 |
| 5 accounts, after moving: RSS (MiB) | 203.4 / 189.2 | 258.7 / 315.6 | 1532.4 / 1518.4 | 882.3 / 879.2 |
| Each extra account: RSS (MiB) | 25.9 / 24.5 | 36.7 / 54.1 | 306.9 / 305.1 | 175.7 / 175.9 |
| 5 accounts, moving: CPU (ms per account per second) | 19.6 / 15.0 | 85.9 / 39.0 | 64.7 / 65.9 | 24.9 / 24.5 |
| Rejoin after a kick, median (s) | 1.2 / 1.2 | 1.2 / 1.2 | 2.6 / 2.6 | 2.5 / 2.6 |

Dripleaf's reconnect waits 1 s; ZenithProxy's waits 1 s plus a random 0 to 1 s.

A scripted client joined each proxy 10 times while the account stood in the world:

| | Dripleaf proxy | ZenithProxy (JVM) | ZenithProxy (native) |
|---|---|---|---|
| Connect to the last chunk of the view, median (ms) | 168 / 164 | 57 / 59 | 53 / 56 |
| The same, first join only (ms) | 2646 / 2067 | 137 / 175 | 65 / 67 |
| Chunks received (a direct join gets 265) | 265 / 265 | 265 / 265 | 265 / 265 |
| Position and inventory right, account online after leaving | 10 of 10 | 10 of 10 | 10 of 10 |
| Proxy RSS before the first join, then after the last (MiB) | 41 to 57 / 42 to 58 | 413 to 366 / 426 to 376 | 181 to 228 / 180 to 223 |

Notes:

- **Memory per account:** about 25 MiB for a plain Dripleaf bot, 37 to 54 MiB with the
  proxy, 176 MiB for native ZenithProxy, 306 MiB on the JVM.
- **CPU:** native ZenithProxy uses the least for one account. At 5 accounts, Dripleaf +
  proxy uses more than native ZenithProxy, and its two runs differ a lot (39 vs 86 ms per
  account per second). The share due to one app per bot was not measured.
- **Handover speed:** ZenithProxy replays the server packets it kept (about 55 ms).
  Dripleaf builds the view from the bot's world (about 165 ms). A Dripleaf handover with a
  world refresh takes 2 to 2.6 s; in this bench joins 1, 5 and 9 refreshed.
- **Handover gaps:** without a refresh, Dripleaf can miss some data near the bot (see
  [Known issues](#known-issues)). The checks above do not cover that data. ZenithProxy has
  it.

Full results, raw data and how to rerun: [`bench/results/RESULTS.md`](bench/results/RESULTS.md),
[`bench/README.md`](bench/README.md).

## Differences from Azalea

Code written for upstream Azalea may need changes:

- **Only Minecraft 1.21.4.** Packets that exist only in newer versions are gone (for
  example dialogs, waypoints, `ServerboundAttack`). Item checksums (`HashedStack`) are gone;
  1.21.4 sends full item stacks in container clicks.
- **The simdnbt patch and nightly Rust.** See [Using it](#using-it).
- **Multi-threading is opt-in for `azalea-client`.** The `azalea` crate's default
  `multi_threaded` feature turns on Bevy's multi-threaded executor. With `azalea-client`
  alone, each app runs its systems on one thread.
- **Signatures:**
  - `distance_squared_to` and `horizontal_distance_squared_to` return `f64` for every
    vector type.
  - Integer vector maths wraps like Java's `int`.
  - `min` and `max` on vectors work per axis.
  - `ChunkStorageTrait` has a new required method, `block_writes()`.
  - `Section` is built with `Section::new` and no longer derives `Clone`, `Default` or
    `PartialEq`.
  - Movement code moved from `azalea-client` to `azalea_physics::player`; system names are
    the same.
- **Behaviour:**
  - `Update` runs 60 times a second.
  - Bad packets close the connection, or are dropped or repaired (see
    [Bad packets](#bad-packets)).
  - Clicks made during an inventory refresh are cancelled (`ClickCancelledByResync`), not
    replayed.
  - Signed chat waits 1.5 s after a new chat session or a signed command, because Paper
    checks chat and commands on different threads. A message is held at most 10 s; at most
    64 are held (oldest dropped). Held messages are dropped when the connection closes,
    and in configuration after 10 s.
  - Chunks outside the chunk ring and entities past 4096 per client are dropped.
  - Chat NBT is limited to 2 MiB.
  - A pathfinder search stops after 60 s.
  - `update_old_position` and `update_fluid_on_eyes` mark `Physics` and `FluidOnEyes`
    changed only when the value changes. Don't use `Changed<Physics>` or
    `Changed<FluidOnEyes>` to run code every tick.
  - One `Update` may leave frames for the next (see [Memory](#memory)).

Changes since Dripleaf `8f5bec0a`:

- `ChunkLight` no longer has the fields `sky` and `block`; use its methods (`kind`,
  `bytes`, `sections_with_bytes`). `LightSection::Data` no longer holds bytes, and
  `LightSection::bytes()` is gone.
- New public fields and variants:
  - `ClientView::gated`
  - `AppResources::light_bytes_unique`
  - `RemoveOnDisconnectBundle::secure_chat` and `command_tree`
  - `DecodeErrorKind::LightPackFallback` and `LightUnpackFailure`, with matching
    `DecodeErrorCounts` fields
- `handle_send_chat_kind_event` takes a query for `GameplayGate`, and with `online-mode`
  one for `RawConnection`.
- A disconnect removes `SecureChatState` and `CommandTree` from the client.

## Known issues

- **A handover can miss some data.** The proxy refreshes the world at most once a minute
  and 3 times in 10 minutes (`attach.refresh_min_interval` in seconds,
  `attach.refresh_max_per_10min`). Outside these limits, or when the server does not
  resend, the player can miss some block entity data (campfire and decorated pot contents,
  banner patterns, head skins), item frames, paintings, and entity equipment and metadata
  near the bot. The nearest chunks are never resent, so some data can be missing even
  after a refresh. The player is told.
- **Live memory grows slowly with dimension changes** (about 1.2 MB over 300 portal trips).
  A reconnect frees it.
- **On servers that move clients between a waiting server and a main server,** memory grew
  after each move. The cause is unknown.
- **The reader and writer tasks** add some resident memory per process and per client.
- **A stuck connection** can take up to 70 s to close by itself.
- **Physics not done:** honey, sweet berry bushes, powder snow, the Weaving effect.
- **Writes straight to `Section::states`** do not change the section version. Use the
  setters.
- **`Event::Login`** fires once per connection, not again after the server sends the client
  back to configuration (upstream behaviour).
- **The memory numbers above** were measured with no mobs, no other players and almost no
  block entities nearby.

## Running the tests

```sh
cargo test --workspace
```

Some tests use a counting allocator, so each runs as its own test binary. The bench suite
needs Minecraft server jars and Java, so it is not part of `cargo test`. See
[`bench/README.md`](bench/README.md).

## Credit and licence

Dripleaf is built on [Azalea](https://github.com/azalea-rs/azalea), by mat and the Azalea
contributors. Almost all of the code is theirs. Report Dripleaf bugs in this repository's
issues, not to the Azalea project.

Azalea is MIT licensed, Copyright (c) 2022 mat. Dripleaf keeps that licence and notice in
[LICENSE.md](LICENSE.md).

`vendor/simdnbt` is a modified copy of [simdnbt](https://github.com/azalea-rs/simdnbt)
0.10.0, also MIT licensed (see [vendor/simdnbt/LICENSE](vendor/simdnbt/LICENSE)).
