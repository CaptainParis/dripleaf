# dripleaf-bench

Benchmarks that compare three builds of the bot library:

| build | what it is | Minecraft |
|---|---|---|
| `upstream-1.21.4` | azalea `v0.11.0+mc1.21.4`, the last upstream release for 1.21.4 | 1.21.4 |
| `upstream-26.2` | azalea at commit `0d38e0dc`, the commit Dripleaf forked from | 26.2 |
| `dripleaf` | Dripleaf: the fork point moved back to 1.21.4, plus its fixes | 1.21.4 |

The same bench code runs against all three. The only per-build code is a
small adapter (`src/adapter_0_11.rs` for azalea 0.11, `src/adapter_0_16.rs`
for the two newer trees), because the API changed between 0.11 and 0.16.

## What is measured

### Server run

The bench binary connects N offline-mode bots to a local vanilla server
(1.21.4 or 26.2, from Mojang) and measures its own process, not the server:

- resident memory (RSS, from `/proc/self/status`)
- live heap bytes, from a counting global allocator in the bench binary
- CPU time (user plus system, from `/proc/self/stat`)

It runs these phases, one after the other:

1. **idle**: all bots joined, standing still, 60 seconds.
2. **moving**: every 5 seconds the server teleports each bot (RCON `/tp`) to
   a new spot 512 blocks from the last one, 24 times. Each bot gets a
   different spot and never sees a spot twice, so chunks keep loading and
   unloading. Then 30 more seconds standing still, to see what is kept.
3. **reconnect**: the server kicks every bot, they rejoin, 100 times. A cycle
   ends when the server lists all N bots again (RCON `list`), plus 2 seconds.
   The live heap after each cycle is fitted to a line (cycles 11 to 100); the
   slope divided by N is the memory kept per bot per reconnect. Each build
   rejoins the way its own API documents: 0.11 calls `Swarm::add_with_opts` on
   `SwarmEvent::Disconnect`; 0.16 uses its built-in `reconnect_after`. Both wait
   1 second.

It runs once with N = 20 and once with N = 1 (no reconnect loop), so the cost
of one more bot can be split from the fixed cost. Every run is done twice
(`REPS`), on a fresh copy of the same world.

Server setup, the same for both versions: seed `20241203`, view distance 7,
simulation distance 7, creative mode (so the bots don't take damage when they
land), peaceful, spawn protection off, no mob spawning, no day and weather
cycle. The chunks around every spot are generated before any run, so the
server only loads them from disk during the bench.

### Micro benches

Two kinds:

- `benches/shared.rs` in this crate: the same code for every build (a few
  lines differ per API). One simulated client ticked 200 times, and decoding
  chunk sections from the same 1.21.4 bytes (not on 26.2, whose format
  differs).
- Each tree's own Criterion benches (physics, pathfinder, chunks, crypto, and
  on the newer trees also packet reading and block states), run in that tree
  with its own toolchain and profile. These files differ between trees, and
  the results page says which; where they differ the numbers are not the same
  work.

## How to run

You need Linux, git, `rustup`, `curl`, Python 3, Java 21 (for the 1.21.4
server) and Java 25 or newer (for the 26.2 server), and about 3 GB of free
memory for the servers.

```sh
./run.sh
```

That does everything: checks out the three revisions as git worktrees under
`work/trees`, downloads the two server jars (checked by SHA-1), builds, runs
the micro benches, generates the worlds, runs the server bench, and writes
`work/results/RESULTS.md` with the raw JSON next to it in `work/results/raw`.

You can run single steps: `./run.sh build server summary`. Steps are
`trees jars build micro worlds server summary`.

Settings are environment variables; see the top of `run.sh`. The common ones:
`WORK` (where everything goes), `REPO` (a clone that has all three revisions;
missing upstream revisions are fetched from GitHub), `REPS`, `N`,
`RECONNECTS`, `JAVA_1214`, `JAVA_262`.

The bench binary also runs by itself against any server you start:

```sh
cd builds/dripleaf && cargo build --release
target/release/dripleaf-bench --server 127.0.0.1:25565 --rcon 127.0.0.1:25575 \
  --rcon-password bench --n 20 --out result.json
```

The server needs RCON on and offline mode. Never point it at a public server.

## How long it takes

Measured on a 32-thread desktop that was also doing other work:

- building the three bench binaries: a few minutes per build the first time
- micro benches: about 40 minutes (part of it compiling each tree's benches)
- world generation: about 8 minutes for both versions
- server runs: about 1 hour 50 minutes for three builds and two repeats.
  A 20-bot run takes about 10 minutes (the 0.11 one about 24 minutes, because
  its bots get disconnected and rejoin several times per cycle, see the
  results), a 1-bot run about 4 minutes.

`RESUME=1 ./run.sh server` keeps server runs that already finished, so an
interrupted run can go on where it stopped.

## Notes on reading the numbers

- 1.21.4 and 26.2 are different games: the server sends different packets,
  different registries and a different amount of data. Comparing
  `upstream-26.2` with the 1.21.4 builds mixes library changes with game
  changes.
- Many differences between `upstream-1.21.4` and `dripleaf` come from upstream
  work between v0.11.0 and the fork point (a new ECS version, new chunk
  storage, and so on), not from Dripleaf. Compare `upstream-26.2` with
  `dripleaf` to see Dripleaf's own changes, keeping the version difference
  in mind.
- `upstream-1.21.4` builds with a 2024 nightly compiler (current nightly
  can't build its dependencies); the other two use a 2026 nightly.
- The bench binary uses each tree's default features. Both 0.16 builds run
  Bevy's multi-threaded executor; the 0.11 build does not.

## Layout

- `src/main.rs`: the scenario, sampling and JSON output (same for all builds)
- `src/adapter_0_11.rs`, `src/adapter_0_16.rs`: the per-API code
- `benches/shared.rs`: the micro benches that are the same in every build
- `builds/<build>/Cargo.toml`: one manifest per build; each points at
  `trees/<build>` and turns on the right adapter
- `scripts/mc.py`: RCON, server start checks, world generation
- `scripts/micro.sh`: runs a tree's Criterion benches
- `scripts/summarize.py`: writes `RESULTS.md`
- `patches/upstream-1.21.4-manifest.patch`: the v0.11.0 tag asks for version
  0.10.0 of a few of its own crates and doesn't build as tagged; this only
  fixes those version strings
