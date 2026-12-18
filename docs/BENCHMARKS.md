# Benchmarks

Dripleaf `4be52f39` (1.21.4), azalea main `0fdf1fc7` (26.4), ZenithProxy 3.8.3 (1.21.4). Local vanilla server, 2 runs per cell (`run 1 / run 2`). Suite: [`bench/`](../bench).

## Dripleaf vs azalea main

20 bots, one process:

| | Dripleaf | azalea main |
|---|---|---|
| Idle: live heap (MiB) | 15.9 / 15.8 | 17.1 / 17.2 |
| Idle: RSS (MiB) | 52.7 / 49.9 | 57.7 / 56.9 |
| Idle: CPU (ms/bot/s) | 1.32 / 1.24 | 3.51 / 3.46 |
| Moving: live heap, peak (MiB) | 159.8 / 159.3 | 190.6 / 188.6 |
| Moving: RSS, peak (MiB) | 193.6 / 192.5 | 688.0 / 667.6 |
| Moving: CPU (ms/bot/s) | 6.29 / 6.07 | 9.39 / 9.17 |
| Threads | 44 | 67 |

1 bot:

| | Dripleaf | azalea main |
|---|---|---|
| Idle: live heap (MiB) | 10.7 / 10.7 | 12.8 / 12.6 |
| Idle: RSS (MiB) | 35.2 / 35.0 | 41.3 / 42.0 |
| Idle: CPU (ms/s) | 9.50 / 9.67 | 46.00 / 43.67 |
| Moving: RSS, peak (MiB) | 42.8 / 43.3 | 99.4 / 93.0 |
| Moving: CPU (ms/s) | 13.75 / 14.16 | 51.23 / 50.90 |

Per extra bot, moving: RSS 7.6 vs 30–31 MiB, CPU 5.7–5.9 vs 7.0–7.2 ms/s.

Client tick, 200 ticks (same bench code): 5.9 ms vs 21.0 ms.

## Dripleaf vs ZenithProxy

ZenithProxy runs one process per account; its numbers are summed.

| | Dripleaf | Dripleaf + proxy | ZenithProxy (JVM) | ZenithProxy (native) |
|---|---|---|---|---|
| 1 account, idle: RSS (MiB) | 35.1 / 35.1 | 36.9 / 37.0 | 295.8 / 296.3 | 201.5 / 205.4 |
| 1 account, idle: CPU (ms/s) | 10.3 / 9.3 | 10.0 / 10.0 | 34.5 / 34.5 | 22.3 / 22.3 |
| 1 account, moving: CPU (ms/s) | 15.2 / 14.3 | 15.1 / 14.4 | 57.2 / 55.2 | 24.7 / 24.7 |
| 5 accounts, moving: RSS peak (MiB) | 86.8 / 90.0 | 129.9 / 123.3 | 1508.6 / 1544.3 | 998.5 / 1000.8 |
| 5 accounts, moving: CPU (ms/account/s) | 7.4 / 7.2 | 11.0 / 11.3 | 62.2 / 60.1 | 24.1 / 24.2 |
| Per extra account: RSS (MiB) | 10.5 / 11.3 | 20.6 / 19.5 | 293.6 / 298.6 | 195.8 / 195.4 |
| Threads, 5 accounts | 44 | 51 | 309 / 303 | 85 |

[Pearl puller](https://github.com/CaptainParis/pearl-puller), idle: Dripleaf 40 MiB RSS, 7 ms/s CPU. ZenithProxy + PearlPlus: 301 MiB, 29 ms/s.
