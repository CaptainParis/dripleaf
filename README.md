# Dripleaf

Dripleaf is a fork of [Azalea](https://github.com/azalea-rs/azalea), the Rust library for
Minecraft bots and clients. It changes two things:

- It speaks **Minecraft Java 1.21.4** (protocol 769), and only that version.
- It fixes many bugs and adds limits, so a bot can run for a long time and survive bad
  input from a server.

The API is Azalea's. The crates keep their `azalea-*` names, so most Azalea code and
examples work unchanged. To learn the API, read
[Azalea's documentation](https://azalea.rs). The [Differences from Azalea](#differences-from-azalea)
section below lists what is not the same.

## Where it comes from

Dripleaf starts from Azalea's `main` branch at commit `0d38e0dc` (Azalea 0.16.0, Minecraft
26.2). That commit has the tag `fork-base` in this repository, so
`git log fork-base..` shows every Dripleaf change.

Upstream Azalea already has an old release for 1.21.4 (0.11). Dripleaf is not that release.
It is current Azalea, with Bevy 0.20 and the newer physics, with the protocol layer moved
back to 1.21.4:

- The game data (blocks, shapes, registries, entity metadata, default item components,
  language) is generated from the 1.21.4 game files.
- Each packet was checked field by field against vanilla 1.21.4. Of 259 packets, 32 had a
  different wire format and were changed. 25 packets exist only in newer versions and were
  removed. 3 were added back.
- Movement and inventory rules that changed after 1.21.4 follow 1.21.4 again.

How the backport was checked:

- Login, configuration and play ran against a local Paper 1.21.4 server for 5 minutes with
  0 decode errors.
- Packets from a real vanilla 1.21.4 client session were decoded and encoded again:
  67 clientbound and 28 serverbound packet types, all byte for byte the same.
- Movement matches a recorded vanilla 1.21.4 client within 3.4e-8 blocks while walking,
  and within 7.3e-9 blocks on soul sand and cobwebs. The tools that recorded the vanilla
  trace are not in this repository.

## Using it

Dripleaf is not on crates.io. Add it as a git dependency:

```toml
[dependencies]
azalea = { git = "https://github.com/CaptainParis/dripleaf" }

[patch.crates-io]
simdnbt = { git = "https://github.com/CaptainParis/dripleaf" }
```

To pin a version, add the same `rev = "<commit>"` to both lines. They must point at the
same commit.

You need both parts:

- Dripleaf ships its own copy of `simdnbt` in `vendor/simdnbt`, with fixes. Cargo applies a
  `[patch]` only from your own project, so you must repeat it. Without it you get the
  crates.io version, which stops at 511 levels of NBT nesting instead of vanilla's 512,
  and whose compound iterator reads one element too far.
- Your project must build with nightly Rust. Dripleaf is tested with `nightly-2026-11-19`.
  Put the same channel in your own `rust-toolchain.toml`.

A bot looks the same as in Azalea. See the [examples](azalea/examples).

## What is fixed and improved

The main changes are below, grouped by area. [Upstream bugs fixed](#upstream-bugs-fixed)
lists each bug on its own.

### Memory

- **Leaks fixed.**
  - Enchantment effects are now freed when the registries are dropped. Before, every
    reconnect leaked about 5.6 KB. Now it is 9 to 20 bytes.
  - `ItemStack::with_component` now drops the component it replaces. This fix comes from
    [upstream PR #403](https://github.com/azalea-rs/azalea/pull/403), which was not merged.
- **Maps that grew forever now shrink.**
  - The shared chunk map removes its entry when a chunk is unloaded. Before, it kept an
    entry for every chunk it had ever seen.
  - The entity indexes drop entities that left, and the empty sets they leave.
  - The `Worlds` map forgets worlds that no client holds.
- **Far moves free the old chunks.** Before, the chunks around the old position stayed in
  memory until new chunks replaced them.
- **Stored light is compressed.** Light sections that are not all 0 or all 15 are kept as
  LZ4 blocks, or raw if LZ4 isn't smaller. They read back as the bytes the server sent.
- **Limits per client.**
  - A client stores only the chunks in its chunk ring: the square of chunks within view
    distance + 3 of the player, as the vanilla client does. Chunks outside it are refused.
  - A client keeps at most 4096 entities by default (`ResourceBounds::entity_cap`). Past
    that, the farthest entities that are not players are dropped.
  - A client stores at most 256 cookies of at most 5 KiB each.
  - Each refused chunk or dropped entity is counted in `decode_errors()` (`ChunkCap`,
    `EntityCap`).
  - In one `Update`, a client stops taking frames after 16384 frames, or once it has taken
    at least 4 MiB. The last frame can go over that. The rest waits for the next `Update`.
- **The network read buffer** gives back the bytes it has read, even when reads end in the
  middle of a frame. Before, such a connection kept every byte it had received.

### Bad packets

- **Vanilla's limits.** Strings, lists, VarInts, NBT depth (512) and NBT size (2 MiB)
  have the same limits as vanilla. A packet over a limit is an error, not a huge
  allocation. Vanilla has no size limit for chat NBT. Dripleaf applies the same 2 MiB limit
  there.
- **Each packet has a 64 MiB memory budget.** Many tiny wire elements can no longer
  become hundreds of MiB.
- **Compressed frames** inflate to at most their declared size, which is at most 8 MiB.
  A zip bomb stops there.
- **A bad packet does not kill the bot.** What happens depends on the packet:
  - A broken frame closes the connection.
  - Most other bad packets are dropped and counted.
  - A bad inventory packet makes the client ask the server for a fresh copy.
  - A bad chunk is treated as not loaded.
  - The bytes of every bad packet are in `BadPacketEvent`.
- **Panics.** Every `unwrap`, `expect`, `panic!`, assert, index, slice and integer division
  in the crates that read network data was reviewed. These are protocol, buf, core, chat,
  world, entity, inventory, physics, the client plugins and `simdnbt`. Each was turned into
  an error, removed, or marked with a `// network-safe:` reason. A test fails if a new one
  appears without a reason. Arithmetic overflow was reviewed by hand; the test does not
  check it.
- **Fuzzing.** 17 new fuzz targets, next to the 10 from upstream.
- **Counters.** `azalea_protocol::decode_errors()` counts every decode error by kind.

### Chat

- **Some chat messages could hang a bot.** A chain of translate components parsed itself
  2^depth times, so one packet could hang the client. It is now linear. Five other slow
  (quadratic) paths in chat parsing and display are now linear too.
- **A text with many repeated arguments could become huge.** A translation that repeats
  `%1$s` used to expand to millions of characters. Each argument now renders once, and one
  render has a budget.
- **Signed chat works as in vanilla 1.21.4.** This covers last-seen messages,
  acknowledgements and signed command arguments, such as `/msg`. In a test against an
  online-mode Paper 1.21.4 server, a bot sent 7200 signed messages and was never kicked.
- **Signing keys are renewed** 6 hours before they expire.
- **The chat session is sent once, after login.** Before, it was sent too early and then
  again with the same key. The server ignores a repeated key, so signed messages failed.

### Physics

Movement was compared with a recorded vanilla 1.21.4 client, tick by tick. These changes
came from that comparison:

- Firework rockets boost the player while gliding with an elytra. Before, they did nothing.
- Soul sand slows the player. Cobwebs hold the player.
- The block under the player is found the way vanilla finds it. This matters at block edges
  and on slabs.
- Bubble columns push the same way every time. Before, the push was random.
- Attribute modifiers apply in vanilla's order. A NaN value is cleaned up as vanilla does.

Other physics fixes:

- A huge or NaN velocity can no longer stall the physics. A move is at most 32 blocks a
  tick. Before, one step with a huge velocity took 27 ms, and a NaN velocity while sneaking
  never ended.
- Walking backward works. Before, every backward direction was lost.

### Network and timing

- **`Update` runs 60 times a second, as the docs say.** Before, a timing bug made it run
  about 113 to 115 times a second. In an instruction-count test, an idle bot ran 36 to 39 %
  fewer instructions after the fix.
- **Each connection has its own reader and writer task.** They do decryption,
  decompression, compression and encryption, so this work leaves the main thread.
- **Entity systems do less repeated work.** Two systems skip entities whose relevant
  data did not change, and two others look up each world and chunk less often.
- **Compressed frames reuse one decoder per thread** instead of creating a new one for
  each frame.
- **Background tasks have a time limit,** and each one knows which client started it. The
  limits are 30 s to connect and 60 s for the session-server join, certificates, each write, and each
  pathfinder search.

### World

- **Light data is stored per chunk** and is freed with its chunk.
- **Block entities** are stored only if the client has the `ReplayStorage` component, or
  `KeepSignBlockEntities` for signs only. They are off by default.
- **Each chunk section has a version number** that changes on every block write, so your
  code can tell which sections changed.
- **`World::snapshot`** copies the blocks near a point.
- **Leaving the End works.** The client now answers the credits screen. Before, a client
  could not leave the End the first time.
- **Chunks sent just before a dimension change stay with the old world.** Before, they
  could land in the new one.
- **Section decoding is faster.** Single-value and small-palette sections decode 3 to 7
  times faster than in 0.11. The 15-bit global palette is about 7 % slower. See the
  benchmarks below.

### New API

- `azalea_physics::predict::step` runs one player tick as a plain function. It gives the
  same result as the client's own tick, bit for bit.
- `GamePacketHooks` lets you see each game packet before the client handles it.
- Metrics: `AppResources` (chunk, entity and light memory per client), `FrameTimeHook`
  (the time of each frame), and `decode_errors()`.
- Hooks for a proxy that hands a running session to a vanilla client: a frame tap,
  forwarded writes, switchable automatic replies, a frozen player and stored state.
  Each one is off unless you add its component to the client. Without them, a client
  behaves as before. [`dripleaf-proxy`](#passthrough-proxy) is a proxy built on them.

### Upstream bugs fixed

These bugs were in upstream Azalea at the fork point (number 18 is in simdnbt). All are
fixed in Dripleaf.

<details>
<summary>43 bugs</summary>

1. Enchantment effects were never freed: about 5.6 KB leaked per reconnect.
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
30. A huge velocity made a physics step take 27 ms, and a NaN move while sneaking never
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

</details>

## Passthrough proxy

The `dripleaf-proxy` crate lets a vanilla 1.21.4 client take over a running bot:

- The bot's process listens on a port (by default on 127.0.0.1). When you join it, the proxy sends the bot's
  world to your client and hands you control of the same server connection.
- You play as the bot's account, and the server never sees a reconnect.
- When you leave, the bot takes control back and carries on.
- A joining player is checked with Mojang's session server, or by name on an offline
  listener that accepts only loopback connections. The player must also be on the bot's
  allow list.
- Connections that have not logged in yet are limited per listener and per address. An
  address that is not loopback is banned from that listener for 15 minutes after 5
  refused logins to it within 10 minutes.

To use it, take a port from a `Registry`, add `ProxyPlugin` to the bot, start an
`Acceptor`, and mark the bot joinable once it is in play, and not joinable when it
disconnects. See
[`dripleaf-proxy/examples/attach.rs`](dripleaf-proxy/examples/attach.rs) for a short
setup, and the crate docs for the details.

## Benchmarks

The bench suite is in [`bench/`](bench). It builds the same bot program against three
versions:

- **Upstream 0.11**, which plays Minecraft 1.21.4.
- **The upstream fork point** (`0d38e0dc`), which plays Minecraft 26.2. Dripleaf started
  from this code.
- **Dripleaf**, which plays Minecraft 1.21.4.

Each version played against a local vanilla server of its own game version. The world seed
and the scenario were the same. Each run was done twice. The cells below show both runs
(run 1 / run 2).

**The Dripleaf results here are older.** They were measured with the engine at commit
`265ad13f`. The proxy results used that engine and the `dripleaf-proxy` source from before
it was added to this repository. These results do not include later changes, such as
compressed light, freeing old chunks after a far move, and the entity system changes.

These are 20 bots in one process:

| | Upstream 0.11 (1.21.4) | Fork point (26.2) | Dripleaf (1.21.4) |
|---|---|---|---|
| Idle: live heap (MiB) | 13.1 / 13.1 | 16.2 / 16.0 | 19.9 / 20.2 |
| Idle: resident memory (MiB) | 122.2 / 132.8 | 50.9 / 52.0 | 57.6 / 57.9 |
| Moving: live heap (MiB) | 156.8 / 157.0 | 154.8 / 155.0 | 220.6 / 221.3 |
| Moving: resident memory (MiB) | 898.4 / 918.2 | 543.5 / 593.4 | 519.3 / 510.1 |
| Idle: CPU (ms per bot per second) | 2.19 / 1.92 | 4.02 / 5.81 | 3.97 / 4.03 |
| Moving: CPU (ms per bot per second) | 15.6 / 15.9 | 9.7 / 11.8 | 9.3 / 10.4 |
| Moving: entries in the chunk map for 5534 loaded chunks | 10900 / 10900 | 10900 / 10812 | 5534 / 5534 |
| Reconnect: heap kept per bot per cycle (KiB) | 62.7 / 42.8 | 5.1 / 7.6 | 0.4 / 0.8 |
| Reconnect: seconds per cycle | 11.9 / 12.0 | 3.6 / 3.7 | 3.4 / 3.5 |

Reading one 1.21.4 chunk section (Criterion, same code in both):

| Palette | Upstream 0.11 | Dripleaf |
|---|---|---|
| One block state for the whole section | 167.7 ns | 56.4 ns |
| Linear, 4 bits | 3.75 µs | 0.53 µs |
| Hash map, 6 bits | 3.56 µs | 0.94 µs |
| Global, 15 bits | 4.16 µs | 4.44 µs |

The fork point reads sections in the 26.2 format, so it is not in this table.

How to read these numbers:

- **The fork point is the fair comparison.** About 650 upstream commits lie between 0.11
  and the fork point. Most of the gap between 0.11 and Dripleaf comes from that upstream
  work, not from Dripleaf. The fork point plays a different game version, though, so small
  differences between it and Dripleaf can come from the game version.
- **Dripleaf used more live heap while moving:** about 221 MiB against 155 MiB. The likely
  reason is that Dripleaf keeps the light data of each chunk, and upstream throws it away.
  Light was not compressed yet in these runs. Resident memory was about the same as the
  fork point's.
- **0.16 uses more CPU at idle than 0.11.** At idle, both 0.16 builds have a fixed cost of
  about 50 ms of CPU per second, plus about 1.5 ms per bot. 0.11 has a fixed cost of 10 to
  13 ms and a similar cost per bot. One simulated tick costs about
  5 µs in 0.11 and 135 to 180 µs in both 0.16 builds. This comes from upstream changes, and
  the cause was not looked into.
- **Upstream's chunk map keeps growing** as bots travel. Dripleaf's map holds only the
  loaded chunks.
- **The 0.11 reconnect numbers are inflated by a bug.** After a rejoin, 0.11 sends a packet
  the server rejects, and the server drops the bot again. So 100 cycles became about 5600
  joins. Per actual rejoin, 0.11 kept 22.4 / 15.0 KiB. Dripleaf and the fork point had no
  such drops.
- **The builds differ in more than the library.** 0.11 was built with an older nightly
  (rustc 1.85) and runs Bevy's single-threaded executor. The two newer builds use rustc
  1.102 and the multi-threaded executor. All builds use glibc malloc. Resident memory
  depends a lot on the allocator. Live heap does not.
- **Results vary between runs.** Live heap while moving agrees within 0.5 % between runs,
  and idle heap within 2 %. Resident memory, CPU and the reconnect numbers vary more, up to
  2 times for the small reconnect values. The machine was shared with other work during the
  runs.

### Against ZenithProxy

[ZenithProxy](https://github.com/rfresh2/ZenithProxy) is a Java proxy that keeps a
Minecraft account online and lets a player take it over. Its 1.21.4 build (3.8.2) was run
both on the JVM and as its native Linux build. Each build ran with the flags of its own
launcher (`-Xmx300M` on the JVM, `-Xmx225M` native); a smaller heap would lower the
JVM build's RSS. It was compared with a plain Dripleaf bot,
and with a Dripleaf bot running the passthrough proxy. Everything ran against a local
vanilla 1.21.4 server, with no network access other than loopback.

Dripleaf runs all accounts in one process. ZenithProxy runs one process per account, so
its numbers are summed over its processes. Memory is resident memory (RSS), because the
JVM's heap is only part of what its process uses. Each cell shows both runs.

The two Dripleaf columns use different layouts. The plain bots share one Bevy app, but
with the proxy each bot has its own app. So with 5 accounts, and in the "each extra
account" row, the difference between the columns is not the cost of the proxy alone.

| | Dripleaf bot | Dripleaf + proxy | ZenithProxy (JVM) | ZenithProxy (native) |
|---|---|---|---|---|
| 1 account, idle: RSS (MiB) | 39.7 / 39.9 | 41.3 / 41.0 | 292.9 / 290.5 | 180.3 / 183.1 |
| 1 account, after moving: RSS (MiB) | 99.6 / 91.4 | 112.1 / 99.4 | 304.6 / 297.8 | 179.7 / 175.7 |
| 1 account, moving: CPU (ms per second) | 50.9 / 46.1 | 59.2 / 55.7 | 65.4 / 63.1 | 25.7 / 26.5 |
| 5 accounts, after moving: RSS (MiB) | 203.4 / 189.2 | 258.7 / 315.6 | 1532.4 / 1518.4 | 882.3 / 879.2 |
| Each extra account: RSS (MiB) | 25.9 / 24.5 | 36.7 / 54.1 | 306.9 / 305.1 | 175.7 / 175.9 |
| 5 accounts, moving: CPU (ms per account per second) | 19.6 / 15.0 | 85.9 / 39.0 | 64.7 / 65.9 | 24.9 / 24.5 |
| Rejoin after a kick, median (s) | 1.2 / 1.2 | 1.2 / 1.2 | 2.6 / 2.6 | 2.5 / 2.6 |

Dripleaf's reconnect waits 1 s. ZenithProxy's waits 1 s plus a random 0 to 1 s.

A scripted client then joined each proxy 10 times while the account stood in the world:

| | Dripleaf proxy | ZenithProxy (JVM) | ZenithProxy (native) |
|---|---|---|---|
| Connect to the last chunk of the view, median (ms) | 168 / 164 | 57 / 59 | 53 / 56 |
| The same, first join only (ms) | 2646 / 2067 | 137 / 175 | 65 / 67 |
| Chunks received (a direct join to the server gets 265) | 265 / 265 | 265 / 265 | 265 / 265 |
| Position and inventory right, account still online after leaving | 10 of 10 | 10 of 10 | 10 of 10 |
| Proxy RSS before the first join, then after the last (MiB) | 41 to 57 / 42 to 58 | 413 to 366 / 426 to 376 | 181 to 228 / 180 to 223 |

How to read these numbers:

- **Dripleaf uses much less memory per account.** One extra account costs about 25 MiB
  for a plain bot and 37 to 54 MiB with the proxy, against about 176 MiB for native
  ZenithProxy and 306 MiB on the JVM.
- **Native ZenithProxy uses the least CPU for one account.** With 5 accounts, a plain
  Dripleaf bot uses less CPU per account than any ZenithProxy build while idle and
  moving. After moving, the runs split (24 and 11 against 21 for native). In the
  reconnect loop, native ZenithProxy uses less (about 15 against 19 to 27 ms per account
  per second).
- **With 5 accounts, Dripleaf + proxy uses more CPU per account** than native
  ZenithProxy in both runs, and more than the JVM build in one run. The proxy runs one plugin
  per Bevy app, so each bot gets its own app. How much of the extra CPU comes from the
  extra apps was not measured. Its two runs also differ a lot (39 against
  86 ms per account per second while moving). The cause was not looked into.
- **ZenithProxy hands over faster.** It replays the packets it kept from the server, and
  the view is loaded in about 55 ms. Dripleaf's proxy builds the view from the bot's
  world in about 165 ms.
- **A Dripleaf handover with a world refresh is slow.** The proxy lowers the bot's view
  distance and raises it again, so the server sends the outer chunks again with their
  block entities. This takes 2 to 2.6 s. By default it runs at most once a minute and 3
  times in 10 minutes. In this bench, joins 1, 5 and 9 refreshed, and the other 7 came
  too soon. The first direct join to the server was slow too (5.5 to 5.9 s), so part of the
  first join's time may be the server's.
- **Dripleaf's handover can miss some data.** Some block entity data (such as campfire and
  decorated pot contents, banner patterns and head skins), item frames, paintings, and
  entity equipment and metadata near the bot can be missing
  without a refresh. The chunks closest to the bot are never resent, so some of their
  data can be missing even after a refresh. The checks above don't look at that data, so
  they don't show the gap. ZenithProxy replays the server's packets, so it has it.

The full results, with 1-bot runs, per-bot costs and the raw data, are in
[`bench/results/RESULTS.md`](bench/results/RESULTS.md). To run the suite yourself, see
[`bench/README.md`](bench/README.md).

## Differences from Azalea

Code written for upstream Azalea may need changes:

- **Only Minecraft 1.21.4.** Packets that exist only in newer versions are gone, for
  example dialogs, waypoints and `ServerboundAttack`. Item checksums (`HashedStack`) are
  gone, because 1.21.4 sends full item stacks in container clicks.
- **The simdnbt patch and the nightly compiler.** See [Using it](#using-it).
- **Multi-threading is opt-in for `azalea-client`.** Bevy's multi-threaded executor is on
  through the `multi_threaded` feature of the `azalea` crate, which is a default feature.
  If you use `azalea-client` alone, each app runs its systems on its own thread.
- **Some signatures changed.**
  - `distance_squared_to` and `horizontal_distance_squared_to` return `f64` for every
    vector type.
  - Integer vector maths wraps like Java's `int`.
  - `min` and `max` on vectors now work per axis. Before, they used x for every axis.
  - `ChunkStorageTrait` has a new required method, `block_writes()`.
  - `Section` is built with `Section::new`, and no longer derives `Clone`, `Default` or
    `PartialEq`.
  - Movement code moved from `azalea-client` to `azalea_physics::player`. The system names
    are the same.
- **Some behaviour changed.**
  - `Update` runs 60 times a second, not about 113 to 115.
  - Some bad packets close the connection, and others are dropped or repaired (see
    [Bad packets](#bad-packets)).
  - Clicks made during an inventory refresh are cancelled (`ClickCancelledByResync`), not
    replayed.
  - Signed chat waits 1.5 s after a new chat session or a signed command. Paper checks chat
    and commands on different threads, and a message sent too early fails. A held message
    waits at most 10 s. At most 64 are held, and the oldest are dropped past that. A client
    in configuration drops a message held past 10 s. Held messages are dropped when the
    connection closes.
  - Chunks outside the chunk ring and entities past 4096 per client are dropped.
  - Chat NBT is limited to 2 MiB, which is stricter than vanilla.
  - A pathfinder search stops after 60 s.
  - `update_old_position` and `update_fluid_on_eyes` no longer mark `Physics` and
    `FluidOnEyes` as changed when their values stay the same. Do not use
    `Changed<Physics>` or `Changed<FluidOnEyes>` to run code every tick. This also
    affects code written for earlier revisions of Dripleaf.
  - One `Update` may leave frames for the next one (see [Memory](#memory)).

If you used Dripleaf at commit `8f5bec0a` or earlier, these things changed too:

- **Light:** `ChunkLight` no longer has the fields `sky` and `block`. Use its methods, such
  as `kind`, `bytes` and `sections_with_bytes`. `LightSection::Data` no longer holds the
  bytes, and `LightSection::bytes()` is gone.
- **New public fields and variants.** Code that builds these structs or matches every
  variant must change:
  - `ClientView` has `gated`.
  - `AppResources` has `light_bytes_unique`.
  - `RemoveOnDisconnectBundle` has `secure_chat` and `command_tree`.
  - `DecodeErrorKind` has `LightPackFallback` and `LightUnpackFailure`. `DecodeErrorCounts`
    has a field for each.
- **`handle_send_chat_kind_event` has new parameters.** It takes a query for
  `GameplayGate`, and with the `online-mode` feature also one for `RawConnection`.
- **A disconnect removes `SecureChatState` and `CommandTree` from the client.** Before,
  they stayed.

## Known issues

- **A handover can miss some data.** By default the passthrough proxy refreshes the
  world at most once a minute and 3 times in 10 minutes (`attach.refresh_min_interval` in
  seconds, `attach.refresh_max_per_10min`). A player who joins outside these limits, or when the server
  does not resend, can miss some block entity data (such as campfire and decorated pot
  contents, banner patterns and head skins), item frames,
  paintings, and entity equipment and metadata near the bot. The chunks closest to the
  bot are never resent, so some of their data can be missing even after a refresh. The
  player is told that some data is missing.
- **Live memory grows with dimension changes.** It grows by about 0.1 MB in steps, at
  roughly doubling counts of dimension changes: about 1.2 MB over 300 portal trips. It
  looks like Bevy keeping table capacity, but it is not proven to stop. A reconnect frees
  it.
- **On servers that move clients between a waiting server and a main server,** a client
  held more memory after each move. The cause is not known.
- **The reader and writer tasks** add about 1.4 MB of resident memory per process, and
  0.3 MB per client.
- **Some time limits are long.** A stuck connection can take up to 70 s to close by itself.
- **Physics not done yet:** honey, sweet berry bushes, powder snow, and the Weaving effect.
- **Block writes made straight to `Section::states`** are not counted, so the section
  version misses them. Use the setter methods.
- **`Event::Login`** fires once per connection, not again after the server sends the client
  back to configuration. This is upstream behaviour.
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
