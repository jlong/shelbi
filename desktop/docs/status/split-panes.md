# split-panes: tmux-style split panes in the desktop app and the TUI

The plan is `Plans/split-panes.md` in the project docs (`shelbi docs read
"Plans/split-panes.md"`). Each subtask squash-merges into
`jlong/split-panes`; this file records what each one landed, the calls it
made, and what was verified. Nothing a user sees changes until `sp-tui-split`
(TUI) and `sp-desktop-panes` (desktop).

## sp-session-cwd: the session reports its live directory

Plan section 4.6. A split starts in the focused pane's directory, so a
session has to say where its program is now, not only where it was spawned.

### What landed

- **Protocol** (`shelbi-proto`): capability `cwd`, ext frames `0x8c` `Cwd`
  (request, empty) and `0x8d` `CwdData { path, source }`. `source` is
  `osc7`, `process` or `spawn`; a source this client doesn't know decodes as
  `Unknown`, so a newer session's answer still reads. No protocol version
  bump: it is additive, like every other capability.
- **Session** (`shelbi-session`): `cwd.rs` answers in the plan's order:
  1. The last OSC 7 (`file://host/path` or kitty's `kitty-shell-cwd://`) whose
     host is empty, `localhost`, or this machine (`gethostname`, compared
     case-insensitively and by first label, so `mbp` matches `mbp.local`).
     The path is percent-decoded. The responder's existing `vt` scan notes it
     (`Responder::take_reported_dir`); nothing is written back.
  2. The foreground process group's cwd: `tcgetpgrp` on the PTY master, then
     `proc_pidinfo(PROC_PIDVNODEPATHINFO)` on macOS or `/proc/<pid>/cwd` on
     Linux (`procinfo::{foreground_pgrp, process_cwd}`).
  3. The spawn cwd.
  `InfoData.cwd` and `meta.json` still carry the spawn cwd.
- **Client** (`shelbi-client`): `Connection::cwd() -> Option<PathBuf>`
  (`None` from a session without the capability, sending it nothing),
  `cwd_data()` for the answer with its source, and `dir()`, which falls back
  to the spawn cwd `info` reports. A caller without a connection uses
  `meta.json`. The relay needs no change: it carries session frames as bytes.

### Decisions

- **An OSC 7 counts only while its program is in front.** The session notes
  the foreground group when it reads the OSC 7. If another group holds the
  terminal when asked (vim after `:cd`, a nested shell that emits none, a
  subshell job), rule 2 answers instead, because the OSC 7 says nothing about
  where that program went. The plan's order is otherwise unchanged; when
  either group is unknown the OSC 7 stands.
- **An OSC 7 naming a directory that doesn't exist here is skipped**, as a
  second guard against a far host with this machine's short name.
- **The session's own child is asked before the spawn cwd** when the
  foreground leader is gone or unreadable (the leader of a pipeline can exit
  before the rest of it).

### Verified

- Real-PTY tests in `crates/shelbi-client/tests/protocol_e2e.rs`, each in its
  own `SHELBI_HOME`, with an `env -i` interactive `/bin/sh` so no rc file
  emits an OSC 7:
  - `cwd_follows_cd_in_a_shell_without_osc7`: spawn dir, then `cd /tmp`, then
    a subshell job in another directory leading the foreground group, then
    back to `/tmp` after Ctrl+C. `info` still reports the spawn dir.
  - `cwd_prefers_a_local_osc7`: the shell is in `/tmp` but prints an OSC 7
    for another directory, with an empty host and then with this machine's
    name; the OSC 7 wins.
  - `osc7_from_another_host_is_ignored` (failure catalog row 13): an OSC 7
    from `far-away.invalid` naming a directory that exists here is ignored;
    the shell's `/tmp` answers.
  - `an_old_session_without_cwd_falls_back_to_its_spawn_dir` (row 12): a
    mock session announcing every capability but `cwd` is never sent a `cwd`
    frame, `cwd()` is `None`, and `dir()` gives the spawn dir from `info`.
- Unit tests: OSC 7 parsing and the host check (`cwd.rs`), the resolution
  order with fake lookups, the responder noting a split and ST-terminated
  OSC 7, our own process's cwd, and the frame round trips.
- Root `cargo clippy --workspace --all-targets -- -D warnings`; `cargo test`
  for `shelbi-proto`, `shelbi-session`, `shelbi-client`; the new e2e tests
  six runs in a row on macOS. `desktop/` build, clippy and tests (it builds
  these crates).
