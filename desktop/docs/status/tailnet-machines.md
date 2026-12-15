# Tailnet machines

Status, picker, setup and Tailscale SSH for machines on a tailnet. The plan is
`docs:Plans/tailnet-machines.md` (revision 2). Each `tn-*` subtask adds its
section here: what landed, its decisions, and what was verified.

| Subtask | What | State |
|---|---|---|
| `tn-relay-reason` | An unreachable machine says why, with or without Tailscale | Landed on `main` on its own |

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
