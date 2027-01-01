# Performance regression check (macOS)

One command runs Shelbi's idle and active performance scenarios in
sandboxes, compares them with the budgets in `budgets.json`, and gives a
verdict:

```sh
scripts/perf/check.sh            # release check: 3 runs per scenario, about 30 min
scripts/perf/check.sh --quick    # smoke test: 1 run, shorter windows, about 8 min
scripts/perf/check.sh --only hub # one suite (hub, desktop or active); repeatable
```

It builds `shelbi` (release) and `shelbi-desktop` (release, `bench`
feature) first. Pass `--no-build` to use the binaries already there, or set
`SHELBI_BIN` and `DESKTOP_BIN`. Results go to `target/perf/<time>/`:
`results.jsonl` (one line per run), `machine.json`, the suite logs, and
`summary.md` / `summary.json`.

Run it on an idle machine with the screen unlocked, and leave it alone
while it runs. Each desktop run brings the app's window to the front, and
the bench opens its window above every other (without focus). A window on
a locked screen, or on a display that is asleep, lays out and draws
nothing. The Chat view doesn't even attach. `check.sh` warns when the
screen is locked at the start. The runs that need a window then come back
INCOMPLETE, never PASS.

## Isolation

Nothing touches `~/.shelbi`, the live hub, or a real project. Every
scenario makes a fresh root under `/tmp` with synthetic git repos and
project YAMLs. It starts its own daemon with `SHELBI_ROOT` set to that root
and the hub's socket variables (`SHELBI_HUB_SOCK`, `SHELBI_HUB_ADDR`,
`SHELBI_CONTROL_SOCK`, ...) unset. At teardown it signals only pids from
its own files and processes whose environment carries its own
`SHELBI_ROOT`. The hub suite also replaces the daemon's login-shell
capture with a shim that hands back the sandbox's environment, so your rc
files and your real `ssh`, `gh` and `tailscale` are never run.

## What runs

Settled idle and active work are separate suites. The idle numbers are
taken after a warmup, with nothing happening.

**hub** (`hub-idle.sh`): the sandboxed daemon with no client, 30 s warmup
then 60 s measured.

| Scenario | Setup |
|---|---|
| `local-1` | 1 project, 4 local workspaces, a quiet orchestrator |
| `local-4` | 4 such projects |
| `down-1` | 1 project, 2 workspaces on a remote that never answers (the controlled failure case) |
| `down-3` | 3 such projects on the same remote |

The remote is faked with an `ssh` shim on the daemon's `PATH`. It waits
5 s and fails like a host that drops every packet, and logs every call.
Reported: the daemon's CPU, child-process starts per minute (by program
and by thread), `ssh` starts and relay starts per minute, and memory at
the start and end of the window.

**desktop** (`desktop/scripts/idle-cpu.sh`): the real app on a sandboxed
project whose orchestrator is `sleep`, 20 s settle then 20 s measured.

| Scenario | Setup |
|---|---|
| `quiet` | 1 window, Chat attached to a quiet session (the one-session budget) |
| `working` | the same with an agent at work, so the project dot breathes |
| `windows-2` | 2 windows on 2 working projects |
| `hidden-output` | the orchestrator prints every second while the Issues board is shown |

Reported, for the app and the sandbox daemon separately: CPU, child-process
starts and memory. Also window draws per second (gpui presents once per
draw and never without one, so draws are presents), frame requests per
second by source (`frame_trace`), and terminal frames.

**active** (the terminal bench, `--bench-term`):

- one Claude Code capture streamed through a real session, with the palette
  opened every 400 ms (input latency while busy);
- `many`: six sessions streaming hidden (frames and CPU) and the time to
  switch to each one until it paints (switch latency);
- `churn`: the session view detached and attached 60 times, with the app's
  and the sessions' memory before and after.

## Verdicts

Each budget is judged on its scenario's runs:

- **PASS**: within budget.
- **FAIL**: a measured regression. A count (process starts, draws, frame
  requests) fails when its median is over budget: counts barely move with
  load. A noise-sensitive metric (CPU, latency, memory) fails only when it
  is over budget on every run and the load average was below
  `load_ceiling_per_core` x cores.
- **NOISY**: over budget, but the machine was too loaded to tell, or it was
  over on some runs only. Rerun.
- **INCOMPLETE**: not measured. The scenario didn't run, the screen was
  locked or no app window was half on screen (`idle-cpu.sh`'s visible
  check), a bench window painted nothing, or the spawn interposer didn't
  load.

Exit codes: 0 PASS, 1 REGRESSION (any FAIL), 3 INCONCLUSIVE (no FAIL, but
NOISY or INCOMPLETE), 2 usage or build error. Only exit 0 is a pass.

## Self-test: the check catches the regressions it was built for

```sh
scripts/perf/check.sh --self-test --before-hub <the v0.18.0 release's shelbi>
```

This runs the two regressions on purpose. Every budget marked `selftest` in
`budgets.json` must then FAIL:

- `hub-idle-cpu`: the hub forked a `cat` for each marker file on every poll
  tick, and kept restarting relays to a down host with no backoff. The
  `--before-hub` build runs `local-1`; the v0.18.0 release starts about 190
  processes a minute against a budget of 3. Take it from the release
  itself, not from a local install: a build from `main` also reports
  0.18.0 and has the fix.

  ```sh
  gh release download v0.18.0 -p shelbi_Darwin_arm64.tar.gz -p checksums.txt
  shasum -a 256 -c --ignore-missing checksums.txt && tar -xzf shelbi_Darwin_arm64.tar.gz
  scripts/perf/check.sh --self-test --only hub --before-hub ./shelbi
  ```

  A self-test that says "a reproduced regression wasn't caught" with 0
  starts usually means the "before" build already had the fix.
- `desktop-idle-cpu` and `desktop-working-cpu`: a working project's
  breathing dot drew the whole window, first on every vsync, then 15 times
  a second. Now the system animates it and the window draws nothing. A
  `bench` build brings each back with `SHELBI_BENCH_REGRESS`
  (`elements/looping.rs`; the feature never ships):
  - `vsync-loop`: about 60 draws a second;
  - `no-layers`: about 12 a second.

  The self-test runs `working` once with each, and each must fail its
  budget of 1 draw a second. This part needs the screen unlocked.

## Child-process starts

`spawnlog.c` is a small `DYLD_INSERT_LIBRARIES` interposer. The check
compiles it into its output folder and loads it into the sandboxed daemon
and app. It logs each successful top-level `posix_spawn`/`posix_spawnp`
and each `fork`, with the starting pid and thread name. A failed PATH
lookup isn't counted, and neither are libc's own retries. It works with a
locally built or ad-hoc-signed binary. A hardened-runtime build ignores
the variable, and the run then says the starts weren't counted rather
than reporting zero.

## Budgets and the reference machine

`budgets.json` holds each budget, why it is set where it is (with the
measurement behind it), and which ones are still provisional. Each budget
is one number. When a fix lands, tighten it in place and keep the old
value's measurement in `why`. Measured runs are recorded in the project docs
(`Research/perf-regression-check-baseline.md`). The reference machine is
an Apple M2 Mac (8 cores, 16 GB, macOS 26.4) on AC power. On a different
machine, compare with your own baseline from the same commit before you
trust a CPU or latency verdict. Counts carry over between machines.
