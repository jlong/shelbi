# Tailnet machines

Status, picker, setup and Tailscale SSH for machines on a tailnet. The plan is
`docs:Plans/tailnet-machines.md` (revision 2). Each `tn-*` subtask adds its
section here: what landed, its decisions, and what was verified.

| Subtask | What | State |
|---|---|---|
| `tn-relay-reason` | An unreachable machine says why, with or without Tailscale | Landed on `main` on its own (#2791) |
| `tn-probe` | Find, run and read Tailscale's status | Landed |

## tn-relay-reason

The hub threw away its relay's stderr, so every outage read ``relay to
`devbox` is unreachable``. Now the relay's last line is the reason.

### What landed

- **`crates/shelbi-ssh/src/failure.rs`.** `StderrTail` keeps the last 4 KB of a
  child's stderr. `classify_failure(code, stderr)` is the pure sort from the
  plan's section 9, step 1: `FailedPart::Ssh`, `SignIn` or `Shelbi`, plus the
  exit code and the last line. `tn-ping` reuses it. `last_line` makes that line
  fit a table cell: no `ssh: connect to host … port …:`, color codes or final
  period, at most 200 characters.
- **The hub's relay** (`remote_session.rs`) keeps its child's stderr and exit
  code. `Liveness::Unreachable`, and so `shelbi workspace list`, reads ``relay
  to `devbox`: Connection refused``. Opening a remote workspace, and errors
  from sending to one, carry the same line.
- **The Machines views** (both clients, and Settings ▸ Workspaces) show the
  same kind of line from their own probe. The TUI's 40 characters used to end
  at "ssh: connect to host devbox port 22: Co…".
- **The desktop's own link** (`launch/link.rs`) keeps its stderr with
  `StderrTail` too. Its messages didn't change.

### Decisions

- **Silence still reads as it did:** ``relay to `devbox` is unreachable``. The
  same goes for a relay that was working and went quiet while its `ssh` still
  runs: whatever it printed earlier isn't why.
- **"SSH to devbox works, but Shelbi's connection to it didn't start: …"** is
  shown when opening a remote workspace, and only when the far side's own exit
  code came back, which proves SSH worked. A blank 255 or a `mux_client` error
  counts as Shelbi's failure (`FailedPart::Shelbi`) but makes no claim about
  SSH. The plan's plain `ssh <host> true`, which settles it, is `tn-ping`'s.
- **The sort is not `classify_mux_failure`.** That one asks whether a fresh
  connection is worth a try, so it also takes "Connection closed by remote
  host" and a broken pipe. Here those are SSH's.
- **The Machines views still probe with `ssh <host> true`.** A machine where
  SSH works but the relay doesn't start reads as reachable there, as before.
  `shelbi workspace list` is where that failure shows.
- **A broken pipe on the channel counts as a dead relay.** An `ssh` that exits
  at once can be written to before its output is seen to end. It used to read
  as "relay to … failed: io error: Broken pipe", with no reconnect.

### Verified

- Failure catalog rows 34 (`a_relay_failure_never_blames_ssh`) and 35
  (`a_broken_master_is_shelbis_failure`), and the relay path through a local
  stand-in: refused, timed out, exit 127, silent, a flood of output, a stderr
  held open by a leftover ControlMaster.
- By hand, in a sandbox root, the installed 0.17.0 against this build: `shelbi
  workspace list` with a real `ssh` to a name that doesn't resolve and a fake
  `ssh` for the rest, and the TUI's Machines view. The captures are in
  `~/.shelbi/projects/shelbi/scratch/tailnet-machines/tn-relay-reason/`.

## tn-probe: find, run and read Tailscale's status

Plan section 1, and the file in section 3. Nothing calls it yet, so nothing a
user sees changes. `tn-map` and `tn-daemon` build on it.

### The launch gate

Run on mac2 (standalone app, 1.106.4). The table is in plan section 1. Reading
the status with the app quit **turns the VPN connection back on**, so Shelbi
first connects to the app's local port and runs the CLI only when it answers.
With that check the VPN stayed off for the whole run. The App Store build is
untested and reads as no Tailscale. The Linux row wasn't run live.

### What landed

- **`shelbi_state::tailnet`**: `tailnet.json` (type, lock, atomic writes,
  freshness), `TailnetReader` (parses only a changed file), `read`,
  `refresh_if_due` (a poller), `refresh_if_older_than` (a picker, or a wake with
  zero), and `Refresh::wait` for how long to sleep next.
  - `tailnet/cli.rs` finds the CLI, checks that running it is harmless, and runs
    it: stdin closed, killed with its process group at 5 seconds or 16 MB.
  - `tailnet/status.rs` reads the JSON field by field. A missing or retyped
    field is absent, never an error.
- **Config**: the `tailscale:` block (`TailscaleConfig`: `enabled`, `ssh`,
  `tag`, each written only when it isn't the default) and `tools.tailscale`.
- **Test guard**: a test binary, and a debug `shelbi` whose home is in the temp
  directory (one a test spawned), finds only a `tools.tailscale` inside its own
  home. The runner refuses anything else.
- **Fixtures** in `crates/shelbi-state/tests/fixtures/tailnet/`. Its README says
  which were captured and which were written by hand.

### Decisions

- **`LastSeen` is settled before it's published.** At first Tailscale
  rounds it to the nearest 10 minutes, so it can be up to 5 in the future. `last_seen` is never later than
  the first check that found the machine offline.
- **Two locks.** The run holds `tailnet-refresh.lock`, and `tailnet.lock` is held
  only for a write, so a stamp never waits 5 seconds for `tailscale`.
- **Peers carry `tailscale` and `last_seen`** instead of `online`, which can't
  say unknown.
- **`Refresh::NotFound` and `Off` leave nothing behind**, not even a lock file.
- **An unreadable `config.yaml` counts as off**, since it might say off.
- **`tools.tailscale`'s directory stays off the `PATH`.** It can be the Mac
  app's own, where running `tailscale` would start the app.

### Verified

- Failure catalog rows 1, 2, 7, 8, 15, 16, 17 and 36, under the plan's test names
  where they apply at this level. `no_tailscale_changes_nothing` covers the file
  and the runner here; each surface adds its own.
- `two_processes_refreshing_together_run_it_once` starts three more processes.
- The guard's port check was run on mac2 as a shell script with the same steps.
  The Rust version is tested against a fake app bundle and a local port.

### Left for later

- Capture a real `needs_login`, and `stopped` with peers, from a throwaway
  `tailscaled`. Both fixtures are written by hand for now.
- The gate for the App Store build and for Linux (`tn-qa`).
