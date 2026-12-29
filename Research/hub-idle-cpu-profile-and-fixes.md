# Hub idle CPU: profile and fixes

Profiling the Shelbi hub's sustained idle CPU, independent of any client, and what the `jlong/hub-idle-cpu` branch changes. On Dec 28 the live hub averaged 17 to 21% of a core while idle; its main thread sat in `accept`, its background samples included subprocess launches, and process snapshots showed `ssh` children.

## Method

Every run used a fresh isolated root (`SHELBI_ROOT` in the scratchpad, `env -i`, its own sockets and pid file). The live hub was never involved.

- **Binary:** a release build. "Before" is the 0.18.0 release; "after" is this branch built with `cargo build --release`.
- **Projects:** created with `shelbi init -y` in throwaway git repos, then given extra workspaces (four local ones per local project; two on a remote machine per remote project) and opened.
- **Remote machines, faked:** a `PATH` shim for `ssh` (through a login-shell shim, since the hub overlays its login environment).
  - A reachable remote runs the command locally under a scratch "remote" home, with the hub's binary installed there as the remote `shelbi`.
  - A down remote goes to a blackholed address (`10.255.255.1`), so each `ssh` waits out its connect timeout.
  - A flaky one is blackholed until a flag file appears.
- **Launches:** a `DYLD_INSERT_LIBRARIES` interposer on `posix_spawn`/`posix_spawnp`/`execve` logged every subprocess the hub started, with the starting thread's name. The `ssh` shim logged each remote command.
- **CPU:** the hub's own CPU time from `ps`, over a 120 second window after a 30 to 60 second warmup.
- **Caveat:** the machine was heavily loaded during the runs (load average 300 to 1000), so CPU percentages are noisy. Launch counts are exact.
- `sample` of an idle hub showed the `shelbi-poller-<workspace>` threads in `posix_spawn`, `wait4` and `recvfrom`. The interposer showed what they were starting.

## What an idle hub was doing

Launches per minute by the hub, 0.18.0:

| Scenario | CPU | Launches/min | Mostly |
|---|---|---|---|
| A: 1 local project, 4 workspaces | 1.5% | 166 | `cat` 164, `git` 2 |
| B: 4 local projects | 4.6% | 584 | `cat` 576, `git` 8 |
| C: 1 project, 2 workspaces on a reachable remote | 1.0% | 123.5 | `ssh` 81 (`ssh cat` 80), `cat` 40 |
| F: 3 such projects on one remote | 2.6% | 353.5 | `ssh` 221 (`ssh cat` 220), `cat` 126 |
| D: 1 project on a down remote | 0.9% | 64.5 | `cat` 42, `ssh` 20 (relay starts 4.5, each waiting 5s) |
| E: 3 projects on a down remote | 2.3% | 184.5 | `cat` 125, `ssh` 53 |

The largest recurring sources, in order:

1. **Marker reads fork a process each.** Every workspace poll loop (every 5 seconds) checks four marker files: ready and transition, each at its current `.shelbi/` path and its legacy `.claude/` path. Each check ran `cat` through `shelbi_ssh::run`, even for a local workspace. That's 48 launches a minute per local workspace, with a `PATH` walk each. This alone was 98% of the launches in the local scenarios.
2. **Remote marker reads are one `ssh` each.** Same four files, each its own `ssh ... cat`, every tick, per remote workspace. They reuse the ControlMaster connection, so each is cheap for the network but still a process launch.
3. **A down machine that Tailscale doesn't know about has no backoff.** Every workspace loop in every project started its own relay (an `ssh` that waits out the 5 second connect timeout) and its own marker reads, each tick. Nothing was shared between projects.
4. **`git remote` twice per project every 30 seconds.** `git_host::origin_url` runs two `git` processes, and the CI poll asks every 30 seconds.

Everything else (Tailscale status every 20 seconds, board refresh, docs watcher, session health) was a launch or two a minute or less.

## Changes

- **Local markers are read in-process** (`std::fs::read`), not with `cat`.
- **Remote markers: one look per tick.** One `ssh` runs a small `sh` loop that prints which of the four marker paths exist. `cat` then runs only for those. A path the look didn't cover, or a look that failed for a reason other than SSH, falls back to the old per-file read, so a marker is never missed.
- **The look asks the relay first.** If the machine's relay couldn't connect or sign in, the look and the reads are skipped for that tick.
- **Relay starts are single-flight and back off, process-wide.** One start at a time per machine, shared by every workspace loop of every project. A failed start waits 5 seconds, doubling to 30, before the next background start, and every caller in between gets that failure at once.
  - A relay whose `ssh` started but died before its first hello counts as a failure too. That is what a machine that doesn't answer looks like.
  - The history clears only once a relay says hello.
- **Poll loops skip a tick while SSH can't connect.** Every read they'd make would wait out the same timeout.
- **Fast paths end the wait at once:**
  - Tailscale seeing the machine come back (`machine_watch::look` returns `Back`).
  - A person starting a task on the machine (`try_host`).
  - A person opening one of its workspaces (`sign_in_for_user`).
- **`origin_url` is cached per checkout.** The answer is reused until `.git/config` or the user's global git config changes (by mtime, size and inode), with a 10 minute bound for anything an `[include]` hides.

## After

Same scenarios, this branch:

| Scenario | CPU before | CPU after | Launches/min before | after | Mostly, after |
|---|---|---|---|---|---|
| A: 1 local project | 1.5% | 0.5% | 166 | 0 | nothing |
| B: 4 local projects | 4.6% | 1.7% | 584 | 8 | `git` 8 |
| C: 1 project on a reachable remote | 1.0% | 0.6% | 123.5 | 25 | `ssh` 22 (marker looks 21) |
| F: 3 projects on a reachable remote | 2.6% | 1.3% | 353.5 | 71 | `ssh` 64 (marker looks 63) |
| D: 1 project on a down remote | 0.9% | 0.4% | 64.5 | 9 | relay starts 1.5 |
| E: 3 projects on a down remote | 2.3% | 0.9% | 184.5 | 13 | relay starts 1.5 |

- **Idle projects no longer duplicate the expensive probes.** In E, three projects on one down machine make the same 1.5 relay starts a minute as one project does in D.
- **What remains on a reachable remote** is one marker look per remote workspace per tick: the floor without a push signal from the far side.
- **The `git` launches in rows B to F** (2 per project per minute) come from the harness, not the hub. The logging shim for `git` failed when the hub ran it, and a checkout git can't read is never cached, so the CI poll read it again each time. Row A was re-run with a plain wrapper for `git`: one `git remote` during warmup, then none in the window. Without the shim, every row would lose its `git` count.

## Latency

- **Ready and transition markers:** local ones are seen on the same tick as before, and faster, with no fork. Remote ones are seen on the same tick as before. The look only skips a `cat` for a file it saw absent that same tick.
- **A down machine that comes back:**
  - With Tailscale's signal, it is retried at once.
  - Without it, at most the current wait (30 seconds) plus a tick. In the recovery run, the flaky host's relay was up and its markers read 28 seconds after it began answering.
  - A person opening a workspace or starting a task there retries immediately.
- **Unchanged:**
  - Issue and workspace change events (the hub socket), pane supervision of local workspaces, and job completion events. None of these go through the code above.
  - Poll intervals.
- **An `origin` change by `git remote`** is seen on the next call (it rewrites `.git/config`).

## Not changed, and possible next steps

- **Remote markers could be pushed instead of polled:** the far hub could watch its own worktrees and report through the relay's `changes` subscription. This would remove the last per-tick `ssh`. It's a bigger change and needs a relay protocol bump.
- **Local markers could use a file watcher** instead of a read per tick. They now cost a few syscalls each, so it isn't worth it for CPU.
- **The hub's remaining idle CPU** in the local scenarios is its threads waking on their timers. With launches gone, no single source stood out in `sample`.
