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


## ZenithProxy comparison

One account is the unit. Dripleaf runs every account in one process; ZenithProxy runs one process per account, so its numbers are summed over its processes. Memory is resident memory (RSS) of the processes from `/proc`, CPU is user plus system time. Each cell shows both repeats (`run 1 / run 2`). Every run is in a network namespace that has only loopback.

- ZenithProxy 3.8.2 (java.1.21.4 and linux.1.21.4 builds); JVM build on openjdk version "21.0.12.1" 2026-08-18 with the flags of its launcher (`-Xmx300M`, G1); native build with `-Xmx225M`
- Dripleaf: the bench binary on the dripleaf tree (`265ad13f`); the proxy row adds Dripleaf's passthrough proxy (`dripleaf-proxy`) with an attach listener per account

### Steady state, 1 account

| measure | Dripleaf bot | Dripleaf bot + passthrough proxy | ZenithProxy (JVM) | ZenithProxy (native) |
|---|---|---|---|---|
| RSS at the end of idle, MiB | 39.7 / 39.9 | 41.3 / 41.0 | 292.9 / 290.5 | 180.3 / 183.1 |
| RSS, highest while moving, MiB | 99.8 / 91.2 | 112.0 / 99.2 | 327.8 / 313.0 | 190.5 / 179.2 |
| RSS 30 s after moving, MiB | 99.6 / 91.4 | 112.1 / 99.4 | 304.6 / 297.8 | 179.7 / 175.7 |
| RSS after the reconnect loop, MiB | 113.1 / 112.0 | 114.7 / 107.7 | 326.1 / 348.1 | 180.1 / 186.0 |
| JVM heap after the last GC, after moving, MiB | - / - | - / - | 88.0 / 89.0 | - / - |
| CPU idle, ms per account per s | 64.67 / 46.83 | 50.00 / 46.33 | 41.33 / 42.67 | 22.83 / 22.50 |
| CPU moving, ms per account per s | 50.90 / 46.07 | 59.15 / 55.65 | 65.39 / 63.06 | 25.74 / 26.49 |
| CPU after moving, ms per account per s | 45.00 / 59.67 | 54.67 / 50.00 | 32.67 / 29.67 | 21.00 / 22.00 |
| CPU in the reconnect loop, ms per account per s | 61.55 / 52.49 | 59.66 / 56.26 | 52.80 / 56.38 | 15.42 / 15.74 |
| reconnect cycles done | 100 / 100 | 100 / 100 | 100 / 100 | 100 / 100 |
| rejoin time, median, s (kick to all listed again) | 1.2 / 1.2 | 1.2 / 1.2 | 2.6 / 2.6 | 2.5 / 2.6 |
| threads (all processes) | 67 / 67 | 70 / 70 | 60 / 63 | 17 / 17 |
| processes | 1 / 1 | 1 / 1 | 1 / 1 | 1 / 1 |
| finished all phases | yes / yes | yes / yes | yes / yes | yes / yes |

### Steady state, 5 accounts

| measure | Dripleaf bot | Dripleaf bot + passthrough proxy | ZenithProxy (JVM) | ZenithProxy (native) |
|---|---|---|---|---|
| RSS at the end of idle, MiB | 46.1 / 45.4 | 101.1 / 101.3 | 1513.2 / 1525.4 | 919.1 / 921.9 |
| RSS, highest while moving, MiB | 203.6 / 189.2 | 261.9 / 315.9 | 1582.6 / 1591.4 | 922.7 / 924.4 |
| RSS 30 s after moving, MiB | 203.4 / 189.2 | 258.7 / 315.6 | 1532.4 / 1518.4 | 882.3 / 879.2 |
| RSS after the reconnect loop, MiB | 227.3 / 242.1 | 237.0 / 321.4 | 1633.1 / 1609.3 | 897.6 / 909.7 |
| RSS 30 s after moving, per account, MiB | 40.7 / 37.8 | 51.7 / 63.1 | 306.5 / 303.7 | 176.5 / 175.8 |
| JVM heap after the last GC, after moving, MiB | - / - | - / - | 445.0 / 439.0 | - / - |
| CPU idle, ms per account per s | 10.33 / 9.70 | 79.40 / 32.43 | 38.57 / 38.67 | 22.37 / 21.90 |
| CPU moving, ms per account per s | 19.56 / 14.96 | 85.86 / 38.96 | 64.72 / 65.94 | 24.88 / 24.47 |
| CPU after moving, ms per account per s | 24.00 / 10.80 | 54.13 / 32.67 | 30.47 / 30.87 | 20.87 / 21.07 |
| CPU in the reconnect loop, ms per account per s | 26.69 / 18.77 | 81.44 / 46.09 | 67.19 / 59.71 | 15.80 / 14.84 |
| reconnect cycles done | 30 / 30 | 30 / 30 | 30 / 30 | 30 / 30 |
| rejoin time, median, s (kick to all listed again) | 1.2 / 1.2 | 1.3 / 1.2 | 3.0 / 3.0 | 2.9 / 3.0 |
| threads (all processes) | 67 / 67 | 74 / 74 | 311 / 309 | 85 / 85 |
| processes | 1 / 1 | 1 / 1 | 5 / 5 | 5 / 5 |
| finished all phases | yes / yes | yes / yes | yes / yes | yes / yes |

### Cost of one more account

(value at 5 accounts - value at 1) / 4, per repeat.

| one more account | Dripleaf bot | Dripleaf bot + passthrough proxy | ZenithProxy (JVM) | ZenithProxy (native) |
|---|---|---|---|---|
| RSS 30 s after moving, MiB | 25.9 / 24.5 | 36.7 / 54.1 | 306.9 / 305.1 | 175.7 / 175.9 |
| RSS, highest while moving, MiB | 25.9 / 24.5 | 37.5 / 54.2 | 313.7 / 319.6 | 183.1 / 186.3 |
| CPU moving, ms per s | 11.73 / 7.18 | 92.54 / 34.78 | 64.55 / 66.66 | 24.66 / 23.96 |

### Passthrough handover (attach)

A scripted 1.21.4 client joins the proxy while the account stands in the world, waits until no new chunk came for 2 s, stays 5 s, and leaves; then 10 s of watching. Times are from the start of the TCP connect. Medians over the cycles of each repeat. The first column is the same client joining the server itself, as a reference for what vanilla sends.

| measure | no proxy (client joins the server) | Dripleaf bot + passthrough proxy | ZenithProxy (JVM) | ZenithProxy (native) |
|---|---|---|---|---|
| cycles without an error (of 10/10) | 10 / 10 | 10 / 10 | 10 / 10 | 10 / 10 |
| connect to in play (game login packet), ms, median | 41 / 38 | 67 / 61 | 4 / 5 | 2 / 3 |
| connect to own position, ms, median | 42 / 39 | 69 / 63 | 48 / 51 | 45 / 48 |
| connect to first chunk, ms, median | 88 / 83 | 69 / 63 | 48 / 51 | 45 / 48 |
| connect to last chunk of the view, ms, median | 325 / 321 | 168 / 164 | 57 / 59 | 53 / 56 |
| the same, first cycle only, ms | 5870 / 5486 | 2646 / 2067 | 137 / 175 | 65 / 67 |
| the same, cycles 2 and later, median, ms | 319 / 315 | 167 / 164 | 56 / 59 | 53 / 56 |
| chunks received, median | 265 / 265 | 265 / 265 | 265 / 265 | 265 / 265 |
| of them in the 15 x 15 square around the player, median | 221 / 221 | 221 / 221 | 221 / 221 | 221 / 221 |
| chunks received twice, total | 0 / 0 | 0 / 0 | 0 / 0 | 0 / 0 |
| KiB received up to the view loaded, median | 1391.1 / 1392.1 | 1452.8 / 1455.1 | 1389.0 / 1387.0 | 1402.1 / 1399.9 |
| KiB received in login and configuration, median | 13.9 / 13.9 | 22.4 / 22.4 | 22.5 / 22.4 | 22.5 / 22.5 |
| position matches the server's (cycles) | - / - | 10 / 10 | 10 / 10 | 10 / 10 |
| inventory slots match (cycles) | - / - | 10 / 10 | 10 / 10 | 10 / 10 |
| account still online 10 s after the client left (cycles) | - / - | 10 / 10 | 10 / 10 | 10 / 10 |
| cycles with a "world refresh skipped" notice | 0 / 0 | 7 / 7 | 0 / 0 | 0 / 0 |
| proxy CPU while attached, s per cycle, median | 0.00 / 0.00 | 0.29 / 0.33 | 0.33 / 0.37 | 0.21 / 0.23 |
| proxy CPU in the 10 s after, s per cycle, median | 0.00 / 0.00 | 0.36 / 0.37 | 0.28 / 0.33 | 0.22 / 0.23 |
| proxy RSS before the first attach, MiB | - / - | 40.6 / 41.7 | 412.9 / 425.9 | 180.9 / 179.7 |
| proxy RSS, highest while attached, MiB | - / - | 57.6 / 58.5 | 430.2 / 449.4 | 227.9 / 223.6 |
| proxy RSS after the last detach, MiB | - / - | 56.7 / 57.5 | 366.0 / 375.7 | 227.7 / 223.4 |
| proxy RSS growth over all cycles, MiB | - / - | 16.1 / 15.8 | -46.9 / -50.2 | 46.8 / 43.7 |

## Failures and errors seen

- upstream-1.21.4, 20 bots, run 1: the server disconnected a bot 3639 times: bad packet from the bot: Packet play/serverbound/minecraft:bundle_item_selected (ahu) was larger than I expected, found 22 bytes extra whilst reading packet serverbo
- upstream-1.21.4, 20 bots, run 2: the server disconnected a bot 3742 times: bad packet from the bot: Packet play/serverbound/minecraft:bundle_item_selected (ahu) was larger than I expected, found 22 bytes extra whilst reading packet serverbo

## Notes

The Dripleaf results, including the ZenithProxy comparison, are older. They were
measured with the engine at commit `265ad13f` and do not include later changes,
such as compressed light, freeing old chunks after a far move, and the entity
system changes. The text below describes the measured version.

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
- **Dripleaf used more live heap while moving, not less.** About 10.4 MiB per bot
  against 7.2 MiB upstream, and about 221 MiB against 155 MiB for 20 bots.
  The measured version kept light sections that were not all 0 or all 15
  uncompressed (2 KiB each); upstream drops light data. That is the likely
  reason. Light is now compressed, but these results do not include that.
  Dripleaf's resident memory (RSS) was still about the same as upstream 26.2 and
  much lower than 0.11, because RSS is mostly allocator behavior (see below).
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

## Notes on the ZenithProxy comparison

### What the rows are

- **Dripleaf bot**: the server bench binary (dripleaf build), every account in
  one process and one app.
- **Dripleaf bot + passthrough proxy**: the same binary with Dripleaf's
  passthrough proxy (`dripleaf-proxy`): an attach listener per account and the
  proxy's plugin on every bot. The proxy keeps one plugin per app, so here
  every account runs in an app of its own (one Bevy world and schedule loop
  each), all in one process. With nobody attached the proxy itself does little
  (see the 1-account table). The plain row runs every account in one app, so the
  difference between the two rows at 5 accounts includes the cost of the extra
  apps. At 5 accounts, the proxy's own cost was not measured separately. The
  bench binary tells the proxy when its bot is in play, the way a host process
  does; nothing else of a host runs.
- **ZenithProxy (JVM)** and **(native)**: release 3.8.2 for 1.21.4, one
  process per account, configured as a plain local proxy (`bench/zenith/`).
  The JVM build ran on Java 21 with the flags of Zenith's own launcher
  (`-Xmx300M`, G1, periodic GC and native heap trimming every 30 s); the
  native build with `-Xmx225M` and its built-in serial GC, as its launcher
  starts it.
- The published proxy rows were built from the `dripleaf-proxy` source before
  it was added to this repository. That source differs from the crate here only
  in names, comments and an extra counter, so the numbers should hold for it.
  It was built on the same engine revision as the Dripleaf rows, with the
  bench crates' release profile.

### Reading the memory numbers

- **RSS is the number to compare.** It is what the processes hold in memory,
  for every row the same way (`VmRSS` from `/proc`, summed over Zenith's
  processes).
- **The JVM heap is only part of the JVM's RSS.** The JVM build held 86 to 95
  MiB of heap after GC (about 440 MiB for 5 processes) but 290 to 350 MiB RSS
  per process. The rest is the committed heap above the live data, metaspace
  and class data (Zenith loads ViaVersion with its mappings for every
  protocol version, among other things), JIT-compiled code, thread stacks and
  GC structures. A smaller `-Xmx` would cut some of it.
- **The native build** has no JIT and keeps its class data in the image, so
  it starts at about 180 MiB and stays flat. It still costs about 176 MiB per
  account, because every account is a process with its own heap, image and
  caches.
- **Dripleaf's numbers are glibc malloc's.** The plain bot's RSS after moving
  is mostly chunk data the allocator keeps after frees (see the notes above on
  RSS and live heap). For 5 accounts, Dripleaf shares one process (code,
  registries, runtime threads), so one more account costs 25 MiB, or 37 to 54
  MiB with the proxy and one app per account. ZenithProxy has no such sharing: one more
  account costs about 306 MiB (JVM) or 176 MiB (native).
- The two repeats of the proxy row at 5 accounts differ a lot (259 against
  316 MiB after moving, 79 against 32 ms CPU per account per second idle).
  The other rows agree within a few percent. This was not looked into further.
  Five apps on Bevy's multi-threaded executor share one compute pool, and the
  machine was shared, which may explain it.

### Reading the CPU numbers

- A Dripleaf app costs about 45 to 50 ms of CPU per second at idle, whether it
  holds 1 bot or 20 (the server-run notes above). With 5 accounts in one app
  that is about 10 ms per account; the proxy row has one app per
  account and used 79 / 32 ms per account per second idle. How much of this
  comes from the extra apps was not measured. Zenith's JVM build used about 40 ms per account per second
  idle, the native build about 22.
- Zenith simulates less: with no player attached it keeps the account
  standing, answers the server, and caches what the server sends. Dripleaf
  runs Azalea's full client simulation (physics and the game tick at 20 tps,
  the world model, inventory, entities). Neither does anything else in this
  bench; every Zenith module that acts on its own (anti-AFK, auto-eat,
  auto-totem, auto-respawn, visual range, and so on) was turned off.
- Rejoin after a kick: about 1.2 s for Dripleaf (its reconnect waits 1 s) and
  2.5 to 3.0 s for Zenith (its auto-reconnect waits `delaySeconds` = 1 plus a
  random 0 to 1 s, then logs in again).

### The attach (handover) bench

- Every proxy gave the client the same world as a direct join: 265 chunks
  (the server sends view distance 7 plus a border ring; 221 of them are in the
  15 x 15 square), no chunk twice, the account's position exactly, and the two
  inventory slots filled by RCON. After the client left, the account stayed
  on the server every time with every proxy.
- **ZenithProxy hands over fastest** (all of the view within 53 to 59 ms of
  the connect, cycles 2 and later). It replays its packet cache as it is, and
  sends the game login almost at once (2 to 5 ms). The first attach of the
  JVM build is slower (137 to 175 ms), as code is compiled the first time.
- **Dripleaf's proxy** took about 165 ms to the last chunk when it builds the
  view from the bot's world model alone, and 2.1 to 2.6 s when it first runs
  a **world refresh**. In a refresh it lowers the bot's view distance to 2
  and back, so the server sends the outer chunks again with their block
  entities. A refresh runs at most once a minute and 3 times in 10 minutes. In
  this bench the cycles are about 18 s apart, so cycles 1, 5 and 9 refreshed
  and the other 7 did not. Without a refresh the client is told that some data
  near the bot is missing (some block entity data, such as campfire and
  decorated pot contents, banner patterns and head skins; item frames,
  paintings, entity equipment and metadata). The
  proxy's counters show about 286 chunks per such attach sent from the cache
  without that data. The bench's checks (chunks, position, inventory) don't
  look at block entities or entity details, so they don't show this
  difference. Zenith keeps the server's packets, so it has that data.
- Bytes are about the same for all (1.36 to 1.42 MiB to the loaded view). Both
  proxies send about 22 KiB in login and configuration against 14 KiB from the
  vanilla server, which leaves out data that is in the client's built-in pack.
- Memory over 10 attaches: Dripleaf's proxy went from 41 to 57 MiB. The first
  attach adds about 7 MiB and each refresh about 4 MiB; the attaches without
  a refresh add almost nothing. Zenith native grew about 45 MiB over the 10
  attaches (180 to 228 MiB). The JVM build moved between 315 and 450 MiB as
  its heap grew and shrank.
- CPU per attach was similar: 0.2 to 0.4 s of process CPU while attached,
  including the account's own work in that time.
- The scripted client answers like a vanilla client (keep-alives, teleports,
  chunk batches at 64 chunks per tick, "player loaded", a position every
  second). It asks for view distance 12, a vanilla client's default; the
  server's is 7. It is not a real game client: it does not render or
  simulate, so a real client's own loading time comes on top.

### Setup notes

- Every run of the step ran in a network namespace with only loopback. The
  check before each run tried four outbound connections. All of them failed
  with "network unreachable" (the `*.netcheck` files). Inside, ViaVersion in
  Zenith tried an update check and logged that it could not connect.
- Zenith's `config.json` turns off what would reach outside or act on its
  own: Discord, the database, plugins, auto-update (`launch_config.json`),
  queue status checks, the connection test, the server icon fetch,
  LAN broadcast and spectators, plus the modules listed above. It lets
  offline clients in (`verifyUsers` false, whitelist off), bound to
  127.0.0.1. It also turns off its skylight rewrite, so chunks go out as the
  server sent them.
- The kick text is the same for every row. Dripleaf's bots and Zenith both
  reconnect on their own; a cycle ends when RCON `list` shows every account
  again.
- The machine was shared. Server runs took turns with other jobs through a
  lock, so no two server runs overlapped, but builds and tests of other work
  ran at the same time. The step took 290 minutes of wall time, about 160 of
  them in runs and the rest waiting for the lock.
