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
