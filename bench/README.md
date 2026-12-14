# dripleaf-bench

Compares Dripleaf with azalea main and ZenithProxy. Results: [docs/BENCHMARKS.md](../docs/BENCHMARKS.md).

| Row | Version | Minecraft |
|---|---|---|
| Dripleaf | this repository, `HEAD` | 1.21.4 |
| azalea main | `0fdf1fc7` | 26.4 |
| ZenithProxy | 3.8.3, JVM and native | 1.21.4 |

## Scenario

N offline bots on a local vanilla server (seed `20241203`, view distance 7). Measures the bot process: RSS, live heap (counting allocator), CPU.

1. Idle: 60 s.
2. Moving: 24 teleports of 512 blocks, 5 s apart, then 30 s idle.
3. Reconnect: 100 kicks (N = 20 only).

N = 20 and N = 1, two runs each. ZenithProxy: 1 and 5 accounts, loopback-only network.

## Run

Needs Linux, `rustup`, Python 3, Java 21 and Java 25+, `unshare` and `ip` for the `zenith` step.

```sh
./run.sh                       # all steps
./run.sh build server summary  # some steps
RESUME=1 ./run.sh zenith       # keep finished runs
```

Steps: `trees jars build micro worlds server zenith summary`. Settings: environment variables at the top of `run.sh`. Output: `work/results/RESULTS.md`, raw JSON in `work/results/raw`.

Against your own server (offline mode, RCON):

```sh
cd builds/dripleaf && cargo build --release
target/release/dripleaf-bench --server 127.0.0.1:25565 --rcon 127.0.0.1:25575 \
  --rcon-password bench --n 20 --out result.json
```

## Layout

- `src/`: bench binary, library adapter, proxy, scripted attach client
- `benches/shared.rs`: micro benches with the same code in both builds
- `builds/`: one manifest per build
- `scripts/`: RCON and server control, Criterion runner, ZenithProxy driver, summary
- `zenith/`: ZenithProxy config templates
