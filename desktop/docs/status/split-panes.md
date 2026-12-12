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

## sp-layout: the shared layout model

`crates/shelbi-app/src/panes/`, toolkit-free, used by neither client yet.

- `mod.rs`: `PaneId` (8 characters of lowercase base32, random, validated on
  parse and on deserialize), `PaneContent` (`Main`, `Choosing { dir }`,
  `Session(PaneLaunch)`), `PaneLaunch`, `LaunchKind` (`Shell`, `Editor`,
  `Runner(RunnerKey)`, `Agent(name)`), `RunnerKey` (`Cli(RunnerKind)` or
  `Generic(name)`), `PaneModel`, and `MAX_PANES` = 16.
- `layout.rs`: `Node` / `Child` (n-ary, weighted), `Layout` and every
  operation of the plan's 2.1: `split`, `close`, `focus` (geometric, most
  recent neighbour first), `focus_next` / `focus_previous`, `focus_pane`
  (click), `resize` (by a length or a share of the split), `drag`,
  `equalize`, `equalize_split` (double-click on a divider), `swap`, `zoom`,
  `load`. `check()` is asserted (debug builds) after every operation.
- `solve.rs`: `Layout::solve(area, metrics)` over the `Unit` trait, for
  `f32` points and `u16` cells. Children share a split by weight, a child
  under its minimum is held at it and the rest share again, and cells are
  rounded by largest remainder, so panes and dividers tile the area exactly.
  A layout too big for the area is squeezed to the focused pane. Dividers
  carry a `DividerPath` (split plus the child they follow), their rect and
  a grab rect. `Metrics::cells()` and `Metrics::points(min_session)` hold
  the plan's 2.3 sizes.
- `store.rs`: `SavedLayout` / `SavedPane` (`{ "kind": "shell", "dir": … }`),
  `PanesFile` (version plus raw per-client sections), `load` / `save` of
  `<state_dir>/panes.json` (`path_for(ProjectKey)`), and `SaveDebounce`
  (the 500ms write delay plus the flush on quit).
- `CommandModel.panes: Option<PaneModel>`, `None` everywhere for now.

### Decisions

- **`split` takes the new pane's directory** (`start_in`), since a
  `Choosing` pane holds the directory its launch starts in and only the
  client knows the focused pane's live cwd. `split_avoiding` also takes a
  `taken` predicate, so a client that knows live `<p>/pane/*` sessions never
  reuses one's id (catalog 28).
- **The split's size check is "the layout after the split fits"**: it splits
  a copy and solves it at the area, refusing when that copy would be
  squeezed. That is the plan's "either half under its minimum" for the usual
  case; when a sibling has room to spare, the solver takes it from the
  sibling instead of refusing.
- **The focus and swap moves reason over weights alone** (the unit square,
  no dividers or minimums), so they work the same while zoomed, squeezed or
  before the first frame has an area.
- **`resize` un-zooms**, as tmux's does; it moves only the two weights
  beside the divider, so the other children keep theirs.
- **`Layout` carries a `TabKind`** (project or shell), so `check()` can
  hold the main-pane invariant, and a saved layout restores only as the
  kind it was.
- **A bad file is moved to `panes.json.bad`; a bad section is copied there**,
  so the other client's section stays in use. A file from a newer version is
  set aside on load and is never overwritten by a save (the save errors).
  Saves keep the other client's section as raw JSON, byte for byte.
- **The property test uses a seeded SplitMix64 generator** rather than a new
  crate, so neither lockfile changes.
- Not handled: two clients saving the same file at the same instant can
  lose one write (read, modify, rename). Each rewrites on its next change.

### Verified

- `cargo test -p shelbi-app`: the catalog rows 21 (unit:
  `splitting_past_the_minimum_size_is_refused`,
  `the_seventeenth_pane_is_refused`), 22 (solver half:
  `a_window_too_small_for_its_layout_shows_the_focused_pane_only`), 23
  (`solve_never_overlaps_or_overflows`, 400 random layouts × 15 areas, 0×0
  included, exact tiling in cells), 24
  (`a_corrupt_layout_file_falls_back_to_one_pane`), 28
  (`pane_ids_never_reuse_a_live_name`), and the named operation tests.
- Root clippy (`-D warnings`), `cargo check --workspace --locked` with the
  lockfile unchanged, and the desktop build, clippy and tests (the
  `CommandModel` field touches `desktop/src/menus/tree.rs`'s fixture).
