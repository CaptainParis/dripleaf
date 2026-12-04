## Notes

The Dripleaf numbers, including the ZenithProxy comparison, are from commit `265ad13f`.
They do not include later changes such as compressed light, freeing old chunks after a far
move, and the entity system changes. The notes below describe that version.

### What is compared

- `upstream 0.11 (1.21.4)` and `Dripleaf (1.21.4)` play the same game against the same
  server, world and scenario. But Dripleaf is built on the fork point, about 650 upstream
  commits after v0.11.0 (Bevy 0.15 to 0.20, new chunk storage, upstream leak fixes,
  built-in auto-reconnect). Most of the gap between these columns is upstream work.
- `upstream fork point (26.2)` is the code Dripleaf started from, so compare Dripleaf with
  it. It plays 26.2, so the server sends other packets and registries; differences of a
  few percent may come from that.
- 1.21.4 and 26.2 do not generate exactly the same terrain from the same seed. The bots got
  about the same number of chunk packets (26.2 up to about 6 % fewer).

### Findings

- **Chunk map entries.** Upstream keeps a chunk map entry for every chunk any bot saw, most
  pointing to freed chunks: after moving, 20 bots had 5,534 live chunks and 10,900 entries;
  one bot had 493 and 6,625. Dripleaf's entries equal its live chunks.
- **Dripleaf used more live heap while moving:** about 10.4 vs 7.2 MiB per bot, 221 vs
  155 MiB for 20 bots. This version kept non-uniform light sections uncompressed (2 KiB
  each); upstream drops light. RSS was still about the same as upstream 26.2.
- **Reconnects.** Heap kept per bot per reconnect: Dripleaf 0.4 to 0.8 KiB, upstream 26.2
  5.1 to 7.6 KiB, upstream 0.11 43 to 63 KiB per bench cycle.
- **0.11 sends a bad packet after a rejoin.** With 0.11's documented reconnect
  (`Swarm::add_with_opts` after `SwarmEvent::Disconnect`), the server dropped a rejoined bot
  3,639 and 3,742 times with "Packet play/serverbound/minecraft:bundle_item_selected was
  larger than I expected, found 22 bytes extra". So 100 cycles became about 5,600 joins,
  about 12 s per cycle instead of 3.5 s. The size fits a configuration-state brand packet
  sent in the play state (not checked further). The "per actual rejoin" row divides by the
  joins the server saw. It never happens on the first join or with the other builds.
- **Library events are not a reliable join signal.** 0.11 sends no `Event::Login` after a
  rejoin. All builds miss some `Event::Disconnect` events on a kick (75 to 100 per 100 for
  the newer two), and the fork point missed some login events. So the bench asks the server
  (RCON `list`) and only reports the event counts.
- **Idle CPU.** The 0.16 builds use about 50 ms/s at idle whatever the bot count ("base" in
  the per-bot table); 0.11 uses 10 to 13 ms. Per bot, moving CPU is about half of 0.11's.
  Dripleaf and the fork point are within run-to-run spread.
- **RSS vs live heap.** The bench uses glibc malloc. 0.11 had 157 MiB live and about
  900 MiB RSS after moving; the gap is memory the allocator keeps. RSS depends on the
  allocator; live heap does not.
- **Simulated tick.** One tick of the simulation app (one idle player) takes about 5 µs in
  0.11 and 135 to 180 µs in both 0.16 builds. This is an upstream change; the cause was not
  investigated. Dripleaf and the fork point are within noise of each other.
- **Section decode.** Paletted sections decode 3 to 7 times faster in Dripleaf than in 0.11;
  the 15-bit global palette is about 7 % slower.

### Run-to-run spread

Most memory numbers agree within 1 %. Larger spreads: upstream 26.2 RSS after moving (544
and 593 MiB), upstream 26.2 idle CPU (4.0 and 5.8 ms per bot per second), and the reconnect
slopes. The machine was shared: server runs never overlapped, but other builds and tests
may have run at the same time.

### Setup differences

- Compiler: upstream 0.11 needs nightly-2024-12-20 (rustc 1.85); the others use
  nightly-2026-11-19 (rustc 1.102).
- Each build uses its default features. Both 0.16 builds run Bevy's multi-threaded executor;
  0.11 does not. Log level is the default (info, to stderr) in all.
- The v0.11.0 tag does not build as tagged; `patches/upstream-1.21.4-manifest.patch` fixes
  only the sibling crate version strings.
- Server: vanilla jars; 1.21.4 on Java 21, 26.2 on Java 27.
- Micro benches: Criterion 0.5 in the 0.11 tree, 0.8 in the others. Tree benches use each
  tree's Cargo profile; shared benches use the bench crate's profile.

## Notes on the ZenithProxy comparison

### Rows

- **Dripleaf bot**: the bench binary, all accounts in one process and one app.
- **Dripleaf bot + passthrough proxy**: the same binary with `dripleaf-proxy` (an attach
  listener per account, nobody attached). The proxy needs one app per account, so the
  difference to the plain row at 5 accounts includes the cost of the extra apps. The
  proxy's own cost at 5 accounts was not measured.
- **ZenithProxy (JVM)** and **(native)**: release 3.8.2 for 1.21.4, one process per
  account, configured as a plain local proxy (`bench/zenith/`). JVM: Java 21, `-Xmx300M`,
  G1, periodic GC and native heap trimming every 30 s. Native: `-Xmx225M`, serial GC.
  Both as their launchers start them.
- The proxy rows used an earlier build of `dripleaf-proxy` than the one in this repo.

### Memory

- **Compare RSS** (`VmRSS` from `/proc`, summed over Zenith's processes).
- **The JVM heap is only part of the JVM's RSS:** 86 to 95 MiB of heap after GC but 290
  to 350 MiB RSS per process (committed heap, metaspace, class data including ViaVersion
  mappings, JIT code, thread stacks, GC structures).
- **The native build** starts at about 180 MiB and stays flat, about 176 MiB per account.
- **Dripleaf shares one process** across accounts, so one more account costs 25 MiB, or 37
  to 54 MiB with the proxy. One more Zenith account costs about 306 MiB (JVM) or 176 MiB
  (native).
- The two proxy runs at 5 accounts differ a lot (259 vs 316 MiB after moving, 79 vs 32 ms
  CPU per account per second idle); other rows agree within a few percent. Not
  investigated; five apps share one compute pool on a shared machine.

### CPU

- A Dripleaf app costs about 45 to 50 ms/s at idle with 1 or 20 bots, so about 10 ms per
  account with 5 in one app. The proxy row (one app per account) used 79 / 32 ms. Zenith
  used about 40 (JVM) and 22 (native) ms per account per second at idle.
- Zenith simulates less: with no player it keeps the account standing, answers the server
  and caches packets. Dripleaf runs Azalea's full client simulation. Zenith modules that
  act on their own (anti-AFK, auto-eat, auto-totem, auto-respawn, visual range, ...) were
  off.
- Rejoin after a kick: about 1.2 s for Dripleaf (waits 1 s), 2.5 to 3.0 s for Zenith
  (waits 1 s plus a random 0 to 1 s).

### Attach (handover)

- Every proxy gave the client the same world as a direct join: 265 chunks, no duplicates,
  the exact position, and both inventory slots. The account stayed online after every
  leave.
- **ZenithProxy is fastest:** the full view in 53 to 59 ms (cycles 2 and later). It replays
  its packet cache. The JVM build's first attach takes 137 to 175 ms (JIT warm-up).
- **Dripleaf's proxy** takes about 165 ms when it builds the view from the bot's world, and
  2.1 to 2.6 s with a **world refresh** (it lowers the bot's view distance to 2 and back,
  so the server resends the outer chunks with block entities). A refresh runs at most once
  a minute and 3 times in 10 minutes; with cycles about 18 s apart, cycles 1, 5 and 9
  refreshed. Without a refresh the client is told that some data near the bot is missing
  (some block entity data, item frames, paintings, entity equipment and metadata); about
  286 chunks per attach went out without it. The bench checks do not cover this data.
- Bytes are about the same for all (1.36 to 1.42 MiB). Both proxies send about 22 KiB in
  login and configuration; the vanilla server sends 14 KiB.
- Memory over 10 attaches: Dripleaf's proxy went from 41 to 57 MiB (first attach about
  7 MiB, each refresh about 4 MiB). Zenith native grew about 45 MiB (180 to 228). The JVM
  build moved between 315 and 450 MiB.
- CPU per attach: 0.2 to 0.4 s for all.
- The scripted client answers like a vanilla client (keep-alives, teleports, chunk batches,
  "player loaded", a position every second) and asks for view distance 12. It does not
  render or simulate, so a real client's loading time comes on top.

### Setup

- Every run was in a network namespace with only loopback. Four outbound connection
  attempts before each run all failed (`*.netcheck` files).
- Zenith's `config.json` turns off Discord, the database, plugins, auto-update, queue
  checks, the connection test, the server icon fetch, LAN broadcast, spectators and the
  modules above. It accepts offline clients on 127.0.0.1 and sends chunks as the server
  sent them.
- The kick text is the same for every row. A cycle ends when RCON `list` shows every
  account again.
- The step took 290 minutes of wall time, about 160 in runs; the rest was waiting for
  other jobs on the shared machine.
