# Perf regression check baseline

The baseline behind `scripts/perf/check.sh` and its `budgets.json` (task `performance-regression-check`). It records what the check measured on the reference machine, before and after the fixes in `hub-idle-cpu` (#3113) and `desktop-idle-cpu` (#3143), and what is still unmeasured. How to run the check: `scripts/perf/README.md` in the repo.

## Reference machine

mac2: Mac14,2 (Apple M2), 8 cores, 16 GB, macOS 26.4 (25E246), on AC power. It was heavily loaded for most of these runs (load average 4 to 220: other workspaces' builds and soak runs), so the CPU figures below are upper bounds. Process-start, draw and relay counts barely move with load.

## Hub, no client (Dec 30)

`hub-idle.sh`, sandboxed daemon, one run per scenario, 20 s warmup and 30 to 40 s measured. "Before" is the installed 0.18.0 build. "After" is `main` at b08827c9 built with `cargo build --release`. Starts are counted by the `spawnlog` interposer: successful top-level `posix_spawn`/`posix_spawnp` and `fork`.

| Scenario | Starts/min before | after | Relay starts/min before | after | Hub CPU after |
|---|---|---|---|---|---|
| local-1: 1 project, 4 local workspaces | 192 (`cat` 190, `git` 2) | 0 | - | - | 0.25 to 0.30% |
| local-4: 4 such projects | 774 (`cat` 766, `git` 8) | 0 | - | - | 0.63% |
| down-1: 2 workspaces on a remote that never answers | 26 | 6 | 20 | 3 | 0.17% |
| down-3: 3 such projects | 61 to 68 | 3 to 6 | 44 to 46 | 2 to 3 | 0.43% |

- `check.sh --only hub` on the 0.18.0 build: **REGRESSION**, with every process-start budget failed. Its CPU budgets passed: the old hub's forks cost little CPU on an M2, so the counts are what catch this class.
- On b08827c9: **PASS**.
- `check.sh --self-test --only hub --before-hub <0.18.0>`: the reproduced regression fails its budget (193 starts/min against 3).
- Hub memory: 10 to 17 MiB, flat over each window.
- Re-run on Dec 31 at 0c9eb9c7 (`main` with #3176, load 4 to 6): **PASS**.
  - local-1: 0 starts, 0.30% CPU;
  - local-4: 0 starts, 1.00%;
  - down-1: 6 starts/min, 0.27%;
  - down-3: 2 relay starts/min, 6 starts/min, 0.57%.
- The self-test, run against the v0.18.0 release downloaded from GitHub, **passed**: 193.7 starts/min against a budget of 3.
  - Don't use `~/bin/shelbi` as the "before" build. It was replaced on Dec 30 by a `main` build that also reports 0.18.0 and has the fix. The self-test said so ("a reproduced regression wasn't caught", 0 starts).

## Desktop, real window

**Current budgets** come from `desktop-working-cpu`'s runs (#3176; `idle-cpu.sh 12 20`, unlocked Mac, Dec 31, load 2 to 5, one run each). With #3176, the system animates a working dot and the window draws nothing.

| Scenario | App CPU | Draws/s | Budget (CPU, draws) |
|---|---|---|---|
| quiet | 0.50% | 0 | 1%, 1/s |
| working | 0.60% | 0 | 1%, 1/s |
| 2 windows, working | 0.50% | 0 | 1.5%, 2/s |
| hidden output (Issues board shown) | 0.90% | 0 | 1.5%, 2/s |

**History**, the regressions the draw budgets catch:

| Scenario | Before desktop-idle-cpu | Before desktop-working-cpu | Now |
|---|---|---|---|
| working: draws/s | 59.7 | 12.0 | 0 |
| working: CPU | 21.3% | 4.3 to 6.7% | 0.6% |
| 2 windows: draws/s | 84.2 | 20.6 | 0 |

- The Dec 29 figures are from `desktop-idle-cpu`'s runs (load 7 to 35). The Dec 31 figures are from `desktop-working-cpu`'s runs.
- `check.sh --self-test --only desktop` brings each regression back in a `bench` build:
  - `SHELBI_BENCH_REGRESS=vsync-loop`: no layers, a per-vsync loop;
  - `SHELBI_BENCH_REGRESS=no-layers`: gpui draws each breath.
  - Each must fail the working draw budget (1/s).
- The working CPU budget (1%) is the one to tighten next.

## Active (Dec 30)

`--bench-term`, one run:

- **Churn**, 60 detach/attach cycles of the real session view over two quiet sessions:
  - attach until fed: p50 1.6 ms, max 3.6 ms;
  - app resident memory 86.3 -> 86.3 MiB and 93.8 -> 93.8 MiB on two runs;
  - the two sessions 38.8 -> 39.2 and 38.8 -> 39.4 MiB.
  - The memory budgets (20 MiB app, 4 MiB sessions) are provisional until there are more runs.
- **Stream, many and switch**: the window was covered or the screen locked on every run today, so they weren't measured then (see the full run below). The budgets come from `dt-terminal-perf-multiclient`'s runs: palette p50 10 to 17 ms and worst 18; switch p50 21 ms and worst 23; hidden frames 0.

## Full run on a second Mac (Jan 1)

The first complete run of the desktop and active suites through `check.sh`, on an unlocked and idle Mac16,12 (Apple M4), 10 cores, 32 GB, macOS 26.6.2, on AC power. The build is 0c9eb9c7, `--quick` (one run each), load 2.5 to 3.9. The budgets are still the ones set on mac2.

| Scenario | Metric | Value | Budget |
|---|---|---|---|
| quiet | app CPU | 0.67% | 1% |
| quiet | hub CPU | 0.20% | 1% |
| quiet | app process starts | 0/min | 2/min |
| working | app CPU | 0.60% | 1% |
| 2 windows, working | app CPU | 0.47% | 1.5% |
| hidden output | app CPU | 0.93% | 1.5% |
| all four | draws | 0/s | 1 to 2/s |
| stream, Claude session | palette, one sample | 23.2 ms | p50 40 ms, max 120 ms |
| many (6 streaming) | hidden frames | 0/s | 1/s |
| many (6 streaming) | switch p50 / max | 14.4 / 26.6 ms | 60 / 200 ms |
| churn, 60 cycles | failures | 0 | 0 |
| churn, 60 cycles | app / sessions memory growth | 0.1 / 0.6 MiB | 20 / 4 MiB |

- `check.sh --only desktop` scenarios: all **PASS**. `check.sh --only active`: **PASS**, run separately a few minutes later.
- `check.sh --self-test --only desktop`: **passed**. `vsync-loop` drew 60.4 times a second and `no-layers` 12.1, against a budget of 1.
- A `bench` build finds its recorded session by the path it was built in. Copied to another Mac, the active suite comes back INCOMPLETE ("No such file or directory"). Build it on the Mac that runs it.

## Not yet verified

- The default three runs of each scenario. The full run above was `--quick`, one run each, so the provisional budgets stay as they are until there are more.
- A remote that comes back (reconnect latency). The fake remote can only fail; a reachable fake needs a far `shelbi` under a scratch home, as the hub-idle-cpu profile did. The controlled failure case (`down-1`, `down-3`) covers the backoff class.
