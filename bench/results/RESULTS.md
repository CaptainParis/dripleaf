# Benchmark results

Three builds, same bench code, same seed and scenario. Every server cell shows each repeat, in order (`run 1 / run 2`). Only the bot process is measured, not the server.

- upstream 0.11 (1.21.4): azalea `7098375e`, Minecraft 1.21.4
- upstream fork point (26.2): azalea `0d38e0dc`, Minecraft 26.2
- Dripleaf (1.21.4): `265ad13f`, Minecraft 1.21.4

## Machine

- cpu: AMD Ryzen 9 9950X 16-Core Processor
- cores: 32
- mem: 60.4 GiB
- os: Arch Linux
- kernel: 7.2.8
- rustc for upstream-1.21.4: rustc 1.85.0-nightly (9e136a30a 2024-12-19)
- rustc for upstream-26.2: rustc 1.102.0-nightly (65ce8611f 2026-11-18)
- rustc for dripleaf: rustc 1.102.0-nightly (65ce8611f 2026-11-18)
- server java: 1.21.4 on openjdk version "21.0.12.1" 2026-08-18; 26.2 on openjdk version "27.0.1.1" 2026-11-17

## Server run, 20 bots

Memory in MiB for the whole bot process. Live heap is what the counting allocator says is allocated and not freed. CPU is user plus system time of the bot process.

| measure | upstream 0.11 (1.21.4) | upstream fork point (26.2) | Dripleaf (1.21.4) |
|---|---|---|---|
| time until all bots joined (s) | 4.8 / 4.7 | 4.2 / 4.8 | 4.3 / 4.4 |
| idle: live heap (MiB) | 13.1 / 13.1 | 16.2 / 16.0 | 19.9 / 20.2 |
| idle: RSS (MiB) | 122.2 / 132.8 | 50.9 / 52.0 | 57.6 / 57.9 |
| idle: CPU (ms per bot per second) | 2.19 / 1.92 | 4.02 / 5.81 | 3.97 / 4.03 |
| moving: live heap at end (MiB) | 156.8 / 157.0 | 154.8 / 155.0 | 220.6 / 221.3 |
| moving: live heap peak (MiB) | 180.0 / 216.5 | 165.9 / 165.4 | 246.1 / 249.1 |
| moving: RSS at end (MiB) | 898.4 / 918.2 | 543.5 / 593.4 | 519.3 / 510.1 |
| moving: RSS peak (MiB) | 903.2 / 922.4 | 551.6 / 593.4 | 519.3 / 510.1 |
| moving: CPU (ms per bot per second) | 15.57 / 15.92 | 9.73 / 11.75 | 9.31 / 10.37 |
| moving: chunk packets received | 125787 / 125299 | 121866 / 118447 | 125246 / 123377 |
| moving: chunks alive in the shared world at end | 5534 / 5534 | 5534 / 5534 | 5534 / 5534 |
| moving: entries in the shared chunk map at end | 10900 / 10900 | 10900 / 10812 | 5534 / 5534 |
| 30 s after moving: live heap (MiB) | 157.0 / 157.2 | 155.0 / 155.3 | 220.9 / 221.3 |
| 30 s after moving: RSS (MiB) | 898.6 / 918.5 | 542.8 / 593.4 | 519.3 / 510.0 |
| reconnect: cycles done | 100 / 100 | 100 / 100 | 100 / 100 |
| reconnect: live heap kept per bot per reconnect (KiB) | 62.7 / 42.8 | 5.1 / 7.6 | 0.4 / 0.8 |
| reconnect: joins seen by the server after the first | 5611 / 5708 | 2000 / 2000 | 2000 / 2000 |
| server disconnected a bot for a bad packet, whole run (times) | 3639 / 3742 | 0 / 0 | 0 / 0 |
| reconnect: live heap kept per bot per actual rejoin (KiB) | 22.4 / 15.0 | 5.1 / 7.6 | 0.4 / 0.8 |
| reconnect: live heap after last cycle (MiB) | 189.9 / 192.2 | 53.9 / 53.8 | 63.6 / 70.0 |
| reconnect: RSS growth per cycle, all bots (KiB) | -3629.9 / -921.0 | -2094.8 / -131.4 | -211.7 / -35.8 |
| reconnect: RSS after last cycle (MiB) | 662.7 / 753.0 | 355.9 / 475.5 | 477.7 / 490.6 |
| reconnect: seconds per cycle | 11.9 / 12.0 | 3.6 / 3.7 | 3.4 / 3.5 |
| reconnect: Event::Disconnect events per 100 bench kicks (server kicks for bad packets add more) | 114.8 / 132.8 | 90.1 / 100.0 | 75.2 / 90.1 |
| reconnect: CPU (ms per bot per second) | 34.14 / 35.80 | 7.87 / 8.94 | 8.07 / 9.39 |
| threads at end | 66 / 66 | 67 / 67 | 67 / 67 |

| status | upstream 0.11 (1.21.4) | upstream fork point (26.2) | Dripleaf (1.21.4) |
|---|---|---|---|
| finished all phases | yes / yes | yes / yes | yes / yes |

## Server run, 1 bot

| measure | upstream 0.11 (1.21.4) | upstream fork point (26.2) | Dripleaf (1.21.4) |
|---|---|---|---|
| time until all bots joined (s) | 0.3 / 0.3 | 2.1 / 2.8 | 0.5 / 0.3 |
| idle: live heap (MiB) | 9.8 / 9.8 | 10.8 / 11.0 | 14.0 / 14.0 |
| idle: RSS (MiB) | 34.0 / 33.2 | 35.1 / 35.5 | 39.0 / 39.2 |
| idle: CPU (ms per bot per second) | 11.67 / 13.83 | 52.83 / 63.67 | 51.67 / 52.67 |
| moving: live heap at end (MiB) | 17.7 / 17.7 | 18.4 / 18.4 | 24.1 / 24.1 |
| moving: live heap peak (MiB) | 27.7 / 27.6 | 23.0 / 24.3 | 30.2 / 31.3 |
| moving: RSS at end (MiB) | 207.8 / 200.6 | 75.8 / 87.6 | 87.2 / 93.6 |
| moving: RSS peak (MiB) | 207.8 / 200.6 | 76.3 / 87.6 | 87.3 / 96.9 |
| moving: CPU (ms per bot per second) | 22.58 / 25.08 | 57.98 / 71.22 | 56.23 / 56.98 |
| moving: chunk packets received | 6360 / 6360 | 6360 / 6360 | 6360 / 6360 |
| moving: chunks alive in the shared world at end | 493 / 493 | 493 / 493 | 493 / 493 |
| moving: entries in the shared chunk map at end | 6625 / 6625 | 6625 / 6625 | 493 / 493 |
| 30 s after moving: live heap (MiB) | 17.8 / 17.8 | 18.5 / 18.5 | 24.2 / 24.2 |
| 30 s after moving: RSS (MiB) | 208.0 / 200.8 | 75.6 / 87.7 | 87.2 / 93.6 |
| server disconnected a bot for a bad packet, whole run (times) | 0 / 0 | 0 / 0 | 0 / 0 |
| threads at end | 66 / 66 | 67 / 67 | 67 / 67 |

| status | upstream 0.11 (1.21.4) | upstream fork point (26.2) | Dripleaf (1.21.4) |
|---|---|---|---|
| finished all phases | yes / yes | yes / yes | yes / yes |

## Cost of one more bot

Per bot = (value at 20 bots - value at 1 bot) / 19, per repeat. Base = what is left at zero bots (the 1-bot value minus one bot).

| measure | upstream 0.11 (1.21.4) | upstream fork point (26.2) | Dripleaf (1.21.4) |
|---|---|---|---|
| per bot: idle live heap (MiB) | 0.2 / 0.2 | 0.3 / 0.3 | 0.3 / 0.3 |
| base: idle live heap (MiB) | 9.6 / 9.7 | 10.6 / 10.7 | 13.7 / 13.6 |
| per bot: idle RSS (MiB) | 4.6 / 5.2 | 0.8 / 0.9 | 1.0 / 1.0 |
| base: idle RSS (MiB) | 29.4 / 28.0 | 34.2 / 34.7 | 38.1 / 38.3 |
| per bot: moving live heap at end (MiB) | 7.3 / 7.3 | 7.2 / 7.2 | 10.3 / 10.4 |
| base: moving live heap at end (MiB) | 10.4 / 10.4 | 11.2 / 11.2 | 13.8 / 13.7 |
| per bot: moving live heap peak (MiB) | 8.0 / 9.9 | 7.5 / 7.4 | 11.4 / 11.5 |
| base: moving live heap peak (MiB) | 19.7 / 17.6 | 15.4 / 16.8 | 18.9 / 19.9 |
| per bot: moving RSS at end (MiB) | 36.4 / 37.8 | 24.6 / 26.6 | 22.7 / 21.9 |
| base: moving RSS at end (MiB) | 171.4 / 162.8 | 51.1 / 61.0 | 64.5 / 71.7 |
| per bot: after moving live heap (MiB) | 7.3 / 7.3 | 7.2 / 7.2 | 10.4 / 10.4 |
| base: after moving live heap (MiB) | 10.5 / 10.5 | 11.3 / 11.3 | 13.9 / 13.8 |
| per bot: idle CPU (ms of CPU per second) | 1.69 / 1.29 | 1.46 / 2.76 | 1.46 / 1.47 |
| base: idle CPU (ms of CPU per second) | 9.97 / 12.54 | 51.38 / 60.90 | 50.21 / 51.19 |
| per bot: moving CPU (ms of CPU per second) | 15.35 / 15.59 | 7.21 / 8.68 | 6.95 / 8.08 |
| base: moving CPU (ms of CPU per second) | 7.23 / 9.49 | 50.79 / 62.57 | 49.30 / 48.92 |

## Micro benches, same code in every build

`benches/shared.rs` in this crate: the same code in every build, with the same Cargo profile. Mean time per iteration with its 95 % interval.

- `physics (200 ticks)`: azalea's own simulation app (`SimulationSet`) with one player standing on a stone floor, ticked 200 times (each tick runs the app's Update and GameTick schedules). The player doesn't move, so this is mostly the cost of a client tick in the ECS, not movement math.
- `section_read/*`: decode one chunk section from the same bytes in the 1.21.4 format. Not run on 26.2, which reads sections differently.

| bench | upstream 0.11 (1.21.4) | upstream fork point (26.2) | Dripleaf (1.21.4) |
|---|---|---|---|
| physics (200 ticks) | 1.04 ms (1.04 ms to 1.05 ms) | 36.38 ms (34.96 ms to 37.83 ms) | 27.31 ms (26.61 ms to 28.05 ms) |
| section_read/global, 15 bits | 4.16 µs (4.13 µs to 4.20 µs) | n/a | 4.44 µs (4.40 µs to 4.49 µs) |
| section_read/hashmap, 6 bits, 40 entries | 3.56 µs (3.53 µs to 3.60 µs) | n/a | 937.8 ns (930.8 ns to 945.7 ns) |
| section_read/linear, 4 bits, 5 entries | 3.75 µs (3.66 µs to 3.84 µs) | n/a | 531.7 ns (527.6 ns to 536.0 ns) |
| section_read/single value | 167.7 ns (166.7 ns to 168.7 ns) | n/a | 56.4 ns (56.1 ns to 56.8 ns) |


## Micro benches, each tree's own

Mean time per iteration (Criterion). Each column is that tree's own copy of the bench, built with that tree's own Cargo profile and toolchain (upstream-1.21.4: `nightly-2024-12-20`, upstream-26.2: `nightly-2026-11-19`, dripleaf: `nightly-2026-11-19`). Lower is better. A dash means the bench is not in that tree.

| bench | upstream 0.11 (1.21.4) | upstream fork point (26.2) | Dripleaf (1.21.4) |
|---|---|---|---|
| &dyn BlockTrait from BlockState | - | 365.1 ns | 343.2 ns |
| BitStorage::set | 1.2 ns | - | - |
| BitStorage::set (1 bit per entry) | - | 4.86 µs | 4.94 µs |
| BitStorage::set (2 bits per entry) | - | 5.31 µs | 4.39 µs |
| BitStorage::set (3 bits per entry) | - | 4.90 µs | 4.44 µs |
| Box<dyn BlockTrait> from BlockState | - | 21.36 µs | 19.74 µs |
| Chunk::set | 13.76 µs | 11.40 µs | 12.81 µs |
| ChunkStorage::get_block_state | - | 68.76 µs | 70.80 µs |
| Decrypt 64kb | 819.16 µs | 962.70 µs | 979.34 µs |
| Encrypt 64kb | 822.05 µs | 964.07 µs | 960.56 µs |
| Section::read (global, 15 bits) | - | - | 5.03 µs |
| Section::read (hashmap, 6 bits, 40 entries) | - | - | 947.4 ns |
| Section::read (linear, 4 bits, 5 entries) | - | - | 528.4 ns |
| Section::read (single value) | - | - | 54.6 ns |
| c_add_entity | - | - | 36.9 ns |
| c_waypoint | - | 79.5 ns | - |
| inflate_chunk_fresh | - | - | 4.45 µs |
| inflate_chunk_reused | - | - | 4.14 µs |
| inflate_small_fresh | - | - | 932.3 ns |
| inflate_small_reused | - | - | 630.2 ns |
| is_collision_shape_full | - | 265.4 ns | 254.7 ns |
| is_liquid lava | - | 1.5 ns | 1.6 ns |
| is_liquid stone | - | 1.3 ns | 1.3 ns |
| is_liquid water | - | 1.3 ns | 1.3 ns |
| is_liquid waterlogged slab | - | 1.4 ns | 1.4 ns |
| physics | 112.42 µs | 31.19 ms | 34.26 ms |
| slow/mining | 1.97 s | 775.46 ms | 619.72 ms |
| weighted_node_le eq | - | 1.1 ns | 1.0 ns |
| weighted_node_le f_score | - | 0.7 ns | 0.8 ns |
| weighted_node_le g_score | - | 1.2 ns | 1.1 ns |

Bench sources compared between trees:

- physics (`azalea/benches/physics.rs`): source differs: {upstream-1.21.4} | {upstream-26.2, dripleaf}
- pathfinder (`azalea/benches/pathfinder.rs`): source differs: {upstream-1.21.4} | {upstream-26.2, dripleaf}
- chunks (`azalea-world/benches/chunks.rs`): source differs: {upstream-1.21.4} | {upstream-26.2} | {dripleaf}
- crypto (`azalea-crypto/benches/my_benchmark.rs`): source differs: {upstream-1.21.4} | {upstream-26.2, dripleaf}
- protocol read (`azalea-protocol/benches/read.rs`): source differs: {upstream-26.2} | {dripleaf}; missing in upstream-1.21.4
- block (`azalea-block/benches/block.rs`): same source in all present trees; missing in upstream-1.21.4
- checks (`azalea/benches/checks.rs`): same source in all present trees; missing in upstream-1.21.4


## Failures and errors seen

- upstream-1.21.4, 20 bots, run 1: the server disconnected a bot 3639 times: bad packet from the bot: Packet play/serverbound/minecraft:bundle_item_selected (ahu) was larger than I expected, found 22 bytes extra whilst reading packet serverbo
- upstream-1.21.4, 20 bots, run 2: the server disconnected a bot 3742 times: bad packet from the bot: Packet play/serverbound/minecraft:bundle_item_selected (ahu) was larger than I expected, found 22 bytes extra whilst reading packet serverbo

## Notes

### What is compared with what

- `upstream 0.11 (1.21.4)` and `Dripleaf (1.21.4)` play the same game version against
  the same server jar, world and scenario. But Dripleaf is built on the fork point,
  which is about 650 upstream commits after v0.11.0 (a newer Bevy, 0.15 to 0.20, a
  reworked chunk storage, upstream leak fixes, built-in auto-reconnect and more).
  So most of the gap between these two columns is upstream work, not Dripleaf.
- `upstream fork point (26.2)` is the code Dripleaf started from, so it is the
  column to compare Dripleaf with. It plays a different game version (26.2 against
  a 26.2 server), so the server sends other packets and other registries.
  Differences of a few percent between these two columns may come from the game
  version and not from either library.
- The worlds have the same seed and generator settings, but 1.21.4 and 26.2 do
  not generate exactly the same terrain. The bots received about the same number
  of chunk packets in both (26.2 up to about 6 % fewer).

### Findings worth knowing

- **Chunk map entries.** Upstream (both versions) keeps an entry in the shared
  chunk map for every chunk any bot ever saw. Most of them point to chunks that
  are already freed: after moving, 20 bots had 5,534 live chunks and 10,900
  entries, and one bot had 493 live chunks and 6,625 entries. The count keeps
  growing with the distance travelled. Dripleaf removes the dead entries
  (5,534 and 493, the same as the live chunks).
- **Dripleaf uses more live heap while moving, not less.** About 10.4 MiB per bot
  against 7.2 MiB upstream, and about 221 MiB against 155 MiB for 20 bots.
  Dripleaf keeps each chunk's light data as the server sends it (up to 2 KiB per
  light section); upstream drops light data. That is the likely reason. Its
  resident memory (RSS) is still about the same as upstream 26.2 and much lower
  than 0.11, because RSS is mostly allocator behavior (see below).
- **Reconnects.** Bytes kept per bot per reconnect: Dripleaf 0.4 to 0.8 KiB,
  upstream 26.2 5.1 to 7.6 KiB, upstream 0.11 43 to 63 KiB per bench cycle.
- **0.11 sends a bad packet after a rejoin.** With 0.11's documented reconnect
  (`Swarm::add_with_opts` after `SwarmEvent::Disconnect`), the vanilla 1.21.4
  server dropped a rejoined bot 3,639 and 3,742 times in the two runs with
  "Packet play/serverbound/minecraft:bundle_item_selected was larger than I
  expected, found 22 bytes extra". The bot then reconnects again, so 100 bench
  cycles became about 5,600 joins and each cycle took about 12 s instead of
  3.5 s. The size fits a configuration-state brand packet (`minecraft:brand`,
  `vanilla`, 24 bytes; the play packet with that id reads 2) sent after the
  connection is already in the play state, but this was not checked further.
  The row "per actual rejoin" divides by the joins the server saw.
  It never happens on the first join, and never with the other two builds.
- **Library events are not a reliable join signal.** 0.11 sends no
  `Event::Login` after a rejoin (it reuses the entity, and the event fires when
  the entity id component is first added). All three builds miss some
  `Event::Disconnect` events on a server kick (75 to 100 per 100 kicks for the
  newer two). The upstream fork point also missed the game login packet event
  for some rejoined bots. So the bench asks the server (RCON `list`) when
  everyone is back, and only reports the library's event counts.
- **CPU at idle.** The 0.16 builds use about 50 ms of CPU per second at idle no
  matter how many bots there are (see "base" in the per-bot table); 0.11 uses
  about 10 to 13 ms. Per bot, CPU while moving is about half of 0.11's in both
  0.16 builds. Dripleaf and the upstream fork point are within the run-to-run
  spread of each other.
- **RSS and live heap.** The bench uses the system allocator (glibc malloc).
  0.11 had 157 MiB live and about 900 MiB resident after moving; the gap is
  memory the allocator keeps after frees. RSS depends a lot on the allocator and
  its settings; live heap does not.

- **Simulated tick.** In the shared micro bench, one tick of azalea's
  simulation app (Update and GameTick schedules, one player standing still)
  takes about 5 µs in 0.11 and 135 to 180 µs in the two 0.16 builds. This is
  upstream's change between the versions. Dripleaf and the fork point are
  about the same: Dripleaf was faster in this bench (27 against 36 ms for 200
  ticks) and slower in the tree's own, nearly identical physics bench (34
  against 31 ms), so the gap between them is within the noise. Why 0.16 ticks
  cost more was not looked into.
- **Section decode.** Decoding the same 1.21.4 chunk section is 3 to 7 times
  faster in Dripleaf than in 0.11 for paletted sections, and about 7 % slower
  for the 15-bit global palette.

### Run-to-run spread

Every server cell shows both repeats. Most memory numbers agree within 1 %. The
bigger spreads: upstream 26.2 RSS (544 and 593 MiB after moving), upstream 26.2
idle CPU (4.0 and 5.8 ms per bot per second), and the reconnect slopes (0.11: 63
and 43 KiB; 26.2: 5.1 and 7.6 KiB; Dripleaf: 0.4 and 0.8 KiB). The machine was
shared with other work; another job's server runs took turns with these runs
through a lock, so no two server runs overlapped, but other builds and tests
may have run at the same time.

### Setup differences that are not the library

- Compiler: upstream 0.11 needs an older nightly (rustc 1.85, nightly-2024-12-20);
  its dependencies don't build on current nightly. The other two use
  nightly-2026-11-19 (rustc 1.102).
- Each build uses its tree's default features. Both 0.16 builds run Bevy's
  multi-threaded executor (upstream turns it on always, Dripleaf through
  `azalea`'s default `multi_threaded` feature); the 0.11 build does not. The
  bench binary keeps
  the default log level (info, to stderr), the same in every build.
- The v0.11.0 tag doesn't build as tagged: a few of its crates ask for version
  0.10.0 of sibling crates. The bench applies a patch that only changes those
  version strings (`patches/upstream-1.21.4-manifest.patch`).
- Server: vanilla jars from Mojang; 1.21.4 runs on Java 21, 26.2 on Java 27.
  Only the bot process is measured.
- Micro benches: Criterion 0.5 in the 0.11 tree, 0.8 in the others. The trees'
  own benches use each tree's own Cargo profile; the shared benches use the
  bench crate's profile for all three.

