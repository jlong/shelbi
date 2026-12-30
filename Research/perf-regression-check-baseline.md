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

## Desktop, real window (Dec 29)

From the `desktop-idle-cpu` task's own runs (`idle-cpu.sh`, 20 s settle, 20 s measured, load 7 to 35). "Before" is that branch with the looping animations put back to gpui's repeating `with_animation`.

| Scenario | Draws/s before | after | App CPU before | after |
|---|---|---|---|---|
| quiet | - | 0 | - | 1.05% (load 29) |
| working (the dot breathes) | 59.7 | 12.0 | 21.3% | 6.7% |
| 2 windows, working | 84.2 | 39.5 | 38.7% | 19.6% |
| working, window in the background | 23.2 | 8.6 | 13.6% | 3.8% |
| hidden output (Issues board shown) | 0 | 0 | 1.59% | 1.59% |

The desktop budgets are set from these runs. The `working` draw budget is 20/s: the fix measures 12 and the regression 60.

## Active (Dec 30)

`--bench-term`, one run:

- **Churn**, 60 detach/attach cycles of the real session view over two quiet sessions:
  - attach until fed: p50 1.6 ms, max 3.6 ms;
  - app resident memory 86.3 -> 86.3 MiB and 93.8 -> 93.8 MiB on two runs;
  - the two sessions 38.8 -> 39.2 and 38.8 -> 39.4 MiB.
  - The memory budgets (20 MiB app, 4 MiB sessions) are provisional until there are more runs.
- **Stream, many and switch**: the window was covered or the screen locked on every run today, so they are not measured yet. The budgets come from `dt-terminal-perf-multiclient`'s runs: palette p50 10 to 17 ms and worst 18; switch p50 21 ms and worst 23; hidden frames 0.

## Not yet verified

- The desktop and active suites through `check.sh`, and `--self-test` on the desktop (`SHELBI_BENCH_REGRESS=vsync-loop`). mac2's screen was locked through most of the task, and on a locked screen the Chat view never attaches (it attaches once its window lays out). `check.sh` reports those runs as INCOMPLETE with that reason. With the screen unlocked, run:

  ```
  scripts/perf/check.sh --only desktop --only active
  scripts/perf/check.sh --self-test --only desktop
  ```

  Then record the medians here and tighten the provisional budgets.
- `app_spawns_per_min` for the quiet app: interposed, but not measured on a visible window.
- A remote that comes back (reconnect latency). The fake remote can only fail; a reachable fake needs a far `shelbi` under a scratch home, as the hub-idle-cpu profile did. The controlled failure case (`down-1`, `down-3`) covers the backoff class.
