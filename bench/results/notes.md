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
