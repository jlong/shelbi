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
  left where it is by a load, which gives the clients a notice to show, and by
  a save, which errors.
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

## sp-pane-sessions: pane sessions, spawn, launch and quit

Plan sections 2.2, 2.6 and 4.2 to 4.5. Nothing a user sees changes yet: no
client splits a tab until `sp-tui-split` and `sp-desktop-panes`.

### What landed

- **Spawn and identity.**
  - `SpawnSpec.env` / `RunArgs.env` (`Vec<(String, String)>`) reach the
    child on top of the scrubbed login environment, applied last. They
    travel as `--env KEY=VALUE` on `__session` and on `shelbi session new`.
    A key that is empty or holds `=` is refused before spawning.
  - `SpawnSpec.pane` / `Meta.pane: Option<PaneMeta { kind, dir }>`
    (`serde(default)`, left out when `None`), passed as `--pane-kind` and
    `--pane-dir`. `kind` is the token `LaunchKind::token()` gives: `shell`,
    `editor`, `runner:<kind or name>`, `agent:<name>`.
  - `SessionRef::Pane(PaneId)`, whose `discovery_name` is
    `pane_session_name(project, id)`: `<project>/pane/<id>`, or
    `/pane/<id>` with an empty project (a shell tab). There are also
    `parse_pane_session`, `is_pane_session` and `is_shell_tab_session`.
- **`PaneConnector`** (`shelbi-app/src/session/pane.rs`):
  - `attach_or_spawn(name, PaneSpawn, exe, size)` looks the name up and
    attaches to its live session, or spawns one.
  - `attach_only(name)` never spawns.
  - `end()` sends SIGHUP to the session found by name, and to the one this
    connector spawned (in case `meta.json` isn't written yet).
  - `probe_pane(root, name)` is the attach-only look for a restore. It
    returns `Live`, `Exiting`, or `Gone(PaneEnded { exit, last_lines,
    kill_reason, pane, found })`, with `exited_cleanly()` and
    `ended_by_quit()`.
  - `ShownSessions` keeps one session in one pane per client (row 25,
    connector half).
  - `DiscoveredSession::lock_held()` is new in `shelbi-client`.
  - `ShellConnector` is now a `PaneConnector` with the `shell` noun and no
    env or pane meta. Its names (`/shell/<pid>-<n>`) and behaviour are
    unchanged.
- **`panes::launch`** (`shelbi-app/src/panes/launch.rs`):
  - `resolve(env, pane, launch)` returns a `ResolvedLaunch { spawn:
    PaneSpawn, files }` or a `LaunchRefused`.
  - `LaunchEnv::live(project)` gathers the facts: shell, home, `editor:`,
    `$EDITOR`, the login PATH, the project config and its checkout, and
    agents through `AgentSource`.
  - Helpers for the load menu: `editor_plan` (with `detail()` for the
    row), `existing_dir`, `runner_spec`, `agent_runner`,
    `runner_availability`, `agent_availability`, `pane_agents`, and
    `describe` (the ended card's "Shell in ~/src/api").
  - `PANE_ADDENDUM` is composed in code, so no config-upgrade sniffer is
    needed.
- **`tools.rs`**: `KnownCli.opens_directory` and
  `editor_opens_directory(command)`.
- **Quit**: `quit::quit_signal(name)` sends SIGHUP for a workspace's user
  shell, a split pane (`is_pane_session`) and a desktop shell tab
  (`/shell/…`), and the default SIGTERM for everything else.
- **`shelbi session ls`** has a `KIND` column (`pane:<kind>`, or `-`). The
  site's CLI page documents it and `--env`.

### Decisions

- **Spawn at most once per connector.** After its session ends, a connector
  reports the end and doesn't respawn, even with a `PaneSpawn`. A relaunch
  is a fresh connector under the same name (plan 2.5: nothing relaunches by
  itself).
- **A session found by name is never spawned over.** If its socket refuses
  or isn't bound yet, the connect returns `Starting`. Only a session this
  connector just spawned gets the 5s bind wait inside `connect`. Beyond
  that, the client's `retry_connect` does the riding out (row 9).
- **An exiting session is waited for** (`EXIT_WAIT`, 2s) before a spawn
  takes the name. Past the wait the connect returns `Starting("… still
  exiting")`, which `retry_connect` retries (row 10).
- **Every non-shell launch runs through `/bin/sh -c <line>`**, like a
  dispatched worker's line. This keeps the quoting in a configured editor
  command working, and OpenCode's leading `OPENCODE_CONFIG_CONTENT=`. The
  deleted-directory notice wraps any argv as `sh -c 'printf …; exec "$@"'`.
- **Agent instructions**: Claude gets `--append-system-prompt <composed +
  addendum>`. Other runners use their prompt injection: a positional
  argument, a `--prompt`-style flag, or a file for aider (written to
  `<project>/panes/<pane id>.md` through `ResolvedLaunch::files`). A stdin
  or paste runner has no launch-time route a pane's terminal leaves free,
  so it starts without them and its first line says so.
- **Agent launches apply the resolved model and effort, not the permission
  mode or the no-edit posture.** That is what the plan lists, and the user
  is at the pane. Runner panes use the project's runner command and flags
  as configured.
- **Kakoune doesn't get `.`**, unlike the plan's list: `kak .` is an error.
  `vi` keeps it, as the plan says.
- **Deleted directory**: "nearest existing ancestor" stops short of `/`.
  Otherwise the checkout and `$HOME` fallbacks could never apply.
- **Remote panes**: `SessionRef::Pane::to_target()` is
  `SessionTarget::Unknown` until `sp-relay-panes` adds `SessionTarget::Pane`,
  so a far side refuses rather than attaching elsewhere. The relaunchers and
  the TUI's supervision log treat panes as nobody's to restart.
- **New dependency edge**: `shelbi-app` now depends on `shelbi-agent`
  (`serde_json` plus `shelbi-core`, both already in the tree), for the
  runner adapters dispatch uses. Each lockfile gains one line and no
  crates.
- **The `--env` / `--pane-*` arguments need a current `__session`.** A
  launcher that spawns an older installed `shelbi` with them fails to start
  that session. Shell tabs pass neither, so they keep working against any
  binary.

### Verified

- Unit (`cargo test -p shelbi-app`), `panes::launch`:
  - row 11 `a_split_from_a_deleted_directory_opens_in_its_nearest_parent`
  - row 14 `no_editor_setting_runs_vim_and_says_so`
  - row 15 `an_editor_app_falls_back_in_the_load_menu`
  - row 16 resolve half: `a_missing_editor_offers_a_shell_instead`
  - row 17 unit half: `a_runner_not_on_path_is_dimmed_in_the_load_menu`
  - row 18 unit half: `an_agent_whose_runner_is_missing_is_dimmed`
  - `an_agent_pane_gets_its_instructions_and_the_addendum`
  - the shell launch, the aider and stdin routes, and `describe`.
- Unit, `session::pane`: row 25 connector half
  (`a_session_is_shown_in_one_pane_at_most`), the probe's exit record and
  last lines, attach-only never spawning, and an ended connector.
- `cargo test -p shelbi-session`: `pane_env_reaches_the_child` (real PTY,
  in process), plus the arg round trips.
- `cargo test -p shelbi-orchestrator quit::`: row 7, quit half
  (`quit_project_ends_pane_sessions_with_sighup`, with the signal per name).
- Real binary, `crates/shelbi-cli/tests/pane_sessions.rs`, each test in its
  own `/tmp` `SHELBI_HOME` with no hub socket inherited:
  - The acceptance test,
    `a_pane_session_is_found_by_name_and_ended_by_quit_project_with_sighup`.
    A pane is spawned through `PaneConnector`, listed by a second process
    (`shelbi session ls`, `live`, `pane:shell`), and attached by name. Then
    `quit_project_with(BackendSessions)` ends it, and its program records
    `HUP`, not `TERM`. Afterwards the probe reads it as ended by the quit.
  - Row 9: `a_wedged_pane_session_is_never_duplicated`.
  - Row 10: `relaunch_waits_for_the_old_session_to_exit`.
  - Row 4: `pane_sessions_stay_attached_across_a_daemon_restart`. The
    sandbox daemon idles out and is started again, and the same
    connection still echoes.
- Root `cargo clippy --workspace --all-targets -- -D warnings`.
- `cargo check --workspace --all-targets`.
- `cargo +1.88 check --workspace --all-targets --locked`.
- `cargo test` for `shelbi-session`, `shelbi-client`, `shelbi-app`,
  `shelbi-state`, `shelbi-orchestrator`, `shelbi` and `shelbi-tui`. One
  test fails on any Mac, whatever the change: `daemon_root_isolation`'s
  `a_signalled_session_records_the_signal_and_its_sender`. macOS's
  `/bin/sh` hands off to `/bin/bash`, so the sender is recorded as
  `/bin/bash`. `control_socket` and one `shelbi-state` launcher test timed
  out under a load average of 673, and passed when re-run.
- `desktop/`: `cargo build`, `cargo clippy --all-targets -- -D warnings`
  and `cargo test` (1684 passed).

## sp-relay-panes: panes on a remote machine

Plan section 7.1. A pane in a remote tab runs on that tab's machine,
resolved there with the far config. Nothing a user sees changes yet: the
desktop's remote panes arrive with `sp-desktop-restore`.

### What landed

- **Relay protocol v3** (`shelbi-proto/src/relay.rs`, module notes
  "Panes (v3)"). `RELAY_PROTOCOL_VERSION` is 3 and `RELAY_PANES_VERSION`
  is new. No frame is added:
  - `RelayService::Pane { project }`: request/response, framed like
    `query`.
  - `SessionTarget::Pane { id }` on the `session` service.
  - `RelayService::min_version()` says which relay version a service
    needs.
- **Client** (`shelbi-client`):
  - `RelayChannel::open_service` refuses a pane service or pane target
    on a relay older than v3 with `ClientError::RelayPanesUnsupported`.
    The relay is sent nothing.
  - `RelayServices.pane: Option<PaneHandler>` serves the far side, on a
    per-stream worker, as `query` does. The request loop is now shared
    (`serve_requests`).
  - `RelayChannel::open_pane(project)` opens a pane stream.
- **Wire and far side** (`shelbi-app/src/panes/remote.rs`):
  - `PaneRequest::{Ensure { id, launch, cols, rows }, Probe { id }, Menu}`,
    answered by `PaneReply::{Ensured, Refused(LaunchRefused), Starting,
    Probed(FarProbe), Menu(MenuFacts), Failed}`. An unknown op decodes and
    gets `Failed`.
  - `FarPanes::live()` (this binary, the home's sessions,
    `LaunchEnv::live`) answers them. Ensure leaves a live session alone.
    Otherwise it runs `resolve`, writes the launch's files, and calls
    `PaneConnector::ensure()`.
  - `PaneConnector::ensure()` is new. It spawns without attaching, and
    returns once the session is found by name with its socket accepting.
  - `shelbi relay` injects `FarPanes::live().handler()`.
- **Load-menu facts** (`shelbi-app/src/panes/facts.rs`): `menu_facts(env)
  -> MenuFacts { has_project, editor, runners, agents }`, each row with an
  `Availability`.
  - Runners: the CLIs in picker order, then the project's generic
    runners.
  - Agents: the orchestrator is left out; each row carries its runner's
    label.
  - The far `Menu` returns these, and a local menu reads the same function
    over `LaunchEnv::live`.
  - `AgentSource::names()` is new, with a default of none. `ProjectAgents`
    reads `list_agents`.
- **Near side** (`shelbi-app/src/session/remote.rs`):
  - `ensure_pane_over`, `probe_pane_over`, `pane_menu_over`,
    `attach_pane_over` (the session service's pane target, with a replay)
    and `end_pane_over` (a hangup sent over the session stream).
  - `RemotePaneError::{Unsupported, Refused, Starting, Unreachable,
    Failed}`, with `into_connect_failure()`.
  - `RemotePaneConnector::{attach_or_spawn, attach_only}` is a
    `Connector` that rides a `RemoteSessionConnector` for its channel, so
    it reconnects as the window's other panes do. It also has `menu`,
    `probe` and `end`.
- **`SessionRef::Pane` ⇄ `SessionTarget::Pane`.** A far id that doesn't
  parse as a `PaneId` is refused ("unknown session target"). The relay's
  `session_connect::open_transport` takes the local path for it: a pane is
  always on the relay's own machine.
- `LaunchRefused`, `Availability` and `PaneEnded` are now
  `Serialize`/`Deserialize`, because they ride the wire.

### Decisions

- **Bumped the relay protocol to v3**, rather than relying on a v2 relay's
  `OpenError`. With the bump, the client refuses from the hello alone with a
  typed reason (row 31), and never asks a relay something it would refuse.
  The native remote window already needs equal relay versions
  (`window_decision`), so a v2/v3 pair opens in the terminal view as
  before.
- **A relay that answers `OpenError` to the `pane` service is treated as
  unsupported too** (a v3 relay built without it). The message is the
  plan's: "Shelbi on devbox is older and can't open panes".
- **Added a `Probe` request** beside the plan's `Ensure` and `Menu`. A
  remote pane needs the same ended card as a local one (exit record,
  last lines, quit reason), and only the far side can read its
  `exit.json`. Ending a far pane needs no request: the hangup rides the
  session stream as `kill`.
- **The menu facts live in `panes/facts.rs`**, not in the palette. They
  are the facts behind the rows (labels, details, availability), so
  `sp-palette-menus` builds rows from them for both local and far menus.
- **A remote pane asks for its spawn at most once per connector**, even
  when the first Ensure found a live session. After a link drop it
  reattaches and never respawns (row 30's "no respawn"). A relaunch is a
  fresh connector, as locally.
- **Ensure resolves only when it must spawn.** A live session is left
  alone even if its program has since been uninstalled there.
- **The desktop's `FarHost` fixture serves no `pane` service yet.** A far
  spawn needs a real `shelbi` binary, and the fixture runs in the desktop
  test binary. `sp-desktop-restore` wires it in.

### Verified

- The acceptance test, `crates/shelbi-cli/tests/relay_panes.rs`,
  `a_far_pane_spawns_on_the_far_machine_with_far_config`, uses two
  isolated `/tmp` roots. It runs a real `shelbi relay` with
  `SHELBI_HOME=<far>` and no hub sockets, piped to a `RelayChannel`. The
  near root has another `editor:` and no project. The test checks that:
  - the far menu shows the far editor (`Far-edit`) and the far project's
    agents, without the orchestrator;
  - Ensure spawns an Editor pane, then reports a second Ensure as not
    spawned;
  - `ListSessions` shows it alive in the far checkout, running the far
    editor, with its `meta.json` under the far root and nothing in the
    near root;
  - an attach through `SessionTarget::Pane` replays its output at the
    spawn size (`FAR-EDITOR in <far work> for demo`);
  - the probe reads `Live`;
  - `end_pane_over` makes the program record `HUP`, after which the probe
    reads `Gone` and an attach-only finds nothing;
  - a far refusal comes back typed ("The orchestrator can't run in a
    pane.").
- Row 31, `crates/shelbi-app/tests/relay_panes.rs`,
  `a_far_shelbi_without_panes_refuses_the_split`:
  - A fake v2 relay refuses Ensure, Menu, Probe and the attach with "Shelbi
    on devbox is older and can't open panes". It records no `OpenService`,
    and the channel stays up.
  - A v3 relay without the service refuses the same way.
- Unit tests: the wire shapes and an unknown or garbled request
  (`panes::remote`), the menu facts (`panes::facts`),
  `session_connect::a_pane_target_with_a_bad_id_is_refused`, and the proto's
  `panes_need_a_v3_relay_and_nothing_else_does` with the pinned service and
  target shapes.
- `cargo test` for `shelbi-proto`, `shelbi-client` and `shelbi-app` (all
  pass). From `shelbi-orchestrator`: the `session_connect` unit tests and
  the `remote_sessions` and `remote_source` suites. From `shelbi`:
  `relay_panes`, `pane_sessions` and `remote_session_e2e`.
- Root `cargo clippy --workspace --all-targets -- -D warnings`. The
  lockfile is unchanged.
- `desktop/`: `cargo build`, `cargo clippy --all-targets -- -D warnings`
  and `cargo test` (1684 passed).

## sp-palette-menus: palette submenus and the load menu

Plan sections 4.1 and 9. The palette can show a menu in place of the
commands, with submenus, and `panes::menu::load_menu` builds the load menu a
split opens. Both clients draw it and walk it by keys and mouse. Nothing opens
it yet: the pane hosts (`sp-tui-split`, `sp-desktop-panes`) do.

### What landed

- **Shared menu** (`shelbi-app/src/overlay/palette_menu.rs`): `Menu` (title,
  context, rows, `on_cancel`), `MenuRow` (label, detail, `disabled` reason,
  `MenuTarget::Action(MenuAction)` or `Submenu(Menu)`), and `MenuStack`, the
  open levels with a query and selection each. `MenuView` is what the
  clients draw: crumbs, context, query, filtered rows, selection, a notice
  and footer hints (`HintKey`, spelled by each client).
- **Palette** (`overlay/palette.rs`): `Palette::open_menu`, `for_menu`,
  `menu_view`, `menu_depth`, `cancel` (a click outside), `click_menu_row`,
  `hover_menu_row`, `click_crumb`, and `PaletteStep::Pick(MenuAction)`. While
  a menu is open it has the keys, and `searching()` and `shows_projects()`
  are false, so the commands' search and Projects column step aside. With no
  menu open nothing changes: every existing palette test passes unchanged.
- **Keys**: ↑/↓ move; Return picks; → or Tab open a submenu; ← or Backspace
  on an empty query go back; typing filters this level only (fuzzy on the
  label, best first); Esc goes back one level, and at the top runs
  `on_cancel` (the load menu's Shell). A click outside, or the palette's own
  chord, runs `on_cancel` from any depth. Picking a dimmed row shows its
  reason in the footer's place until the next key, and the menu stays.
- **Load menu** (`shelbi-app/src/panes/menu.rs`): `load_menu(facts, dir,
  home)` turns `sp-relay-panes`' `MenuFacts` (read locally by `menu_facts`,
  or answered by a far relay) into "New pane · ~/dir": Shell (zsh), Editor
  (Neovim / Vim (default) / Vim (Zed opens in its own window)), Runner ›,
  Agent › (shipped agents first). Local and remote tabs build the same rows.
  `MenuFacts` gained an optional `shell` (the Shell row's detail), skipped
  when absent, so an older far Shelbi still answers.
- **TUI** (`shelbi-tui/src/overlay/palette_menu.rs`): the breadcrumb and the
  directory in the panel's top border (a click on a crumb goes back), "Type
  to filter" in the query line, rows at the commands' bleed pitch with the
  detail and `›` at the right and a dimmed row muted, and the hints
  (`enter open · → submenu · esc shell`) or the reason, wrapped, in yellow.
  The panel grows to fit the reason.
- **Desktop** (`desktop/src/views/palette.rs`, `views/overlay/mod.rs`): the
  same panel at 520pt, the query line, the breadcrumb under it where the
  filter row goes (earlier crumbs in the link color, clickable; the
  directory muted at the right), 32pt rows with the detail and a chevron, a
  dimmed row's name muted, and the footer's hints or the reason in
  `theme.warning`. The backdrop and ⌘K run the menu's cancel.

### Decisions

- **No Figma frame for the submenu yet** (9.3 item 2). John's answer (q-001):
  build it from the Command palette frames (2171:628 / 2236:24244) and the
  9.1 wireframes. **It awaits a Figma pass.**
- **A pick closes the palette in both clients, for now.** `app.rs` is off
  limits while the machine-switcher batch reshapes it, and the TUI's shell
  has no pane host to hand a pick to either. So each client maps
  `PaletteStep::Pick` to its overlay's Close (`palette_event` in both).
  `sp-tui-split` and `sp-desktop-panes` add an overlay event that carries the
  `MenuAction` to the pane host. Nothing opens a menu until then.
- **Esc and the palette chord are one binding** (`PaletteAction::Close`), so
  both go back a level in a submenu. A click outside (and on the desktop,
  ⌘K, matched before the keymap) dismisses the whole menu into its cancel.
- **The Editor row is never dimmed**: a missing editor is the pane's to
  report, offering a shell (catalog row 16).
- **A dimmed row's reason quotes the prerequisites screen's install command**
  where Shelbi has one (Claude Code, Codex, OpenCode), else names the CLI.
- **The Agent menu orders the shipped agents** (developer, review, qa,
  security, adversarial) **before the project's own**, which keep
  `list_agents`' alphabetical order. The ordering is the menu's, not the
  facts'.
- **One set of facts.** This branch first gathered its own `LoadMenuFacts`;
  `sp-relay-panes` landed `MenuFacts` for the wire meanwhile, so on rebase
  the menu was rebuilt on it and `LoadMenuFacts` dropped.
- **The desktop menu panel is 520pt**, narrower than the commands' 788pt,
  as the 9.1 wireframe draws it.

### Verified

- Shared (`shelbi-app`): `overlay::palette::menu_tests` (catalog row 19's app
  layer: `esc_in_the_load_menu_opens_a_shell`,
  `esc_in_a_submenu_goes_back_one_level`; plus the breadcrumb and hints,
  dimmed rows, the mouse, arrows and Tab) and `panes::menu::tests`
  (`the_load_menu_names_the_resolved_editor`,
  `typing_filters_within_a_submenu`, the runner and agent menus, a
  projectless tab, the agent order, install reasons, and facts from a far
  Shelbi without `shell`).
- TUI: `overlay::palette_menu::tests` (row 19's TUI layer, the drawing, the
  notice wrapping, the mouse and crumbs, filtering). All 50 TUI palette
  tests pass.
- Desktop: `views::overlay` unit tests (row 19's desktop layer) and render
  tests in the overlay fixture (`the_load_menu_draws_its_breadcrumb_rows_and_hints`,
  `the_mouse_walks_the_load_menu`, `the_backdrop_runs_the_menus_cancel`).
- Captures in `~/.shelbi/projects/shelbi/scratch/split-panes/sp-palette-menus/`:
  `palette-menu{,-runner,-agent,-notice,-filter}-{dark,light}.png` from
  `SHELBI_VISUAL_ONLY=palette-menu --visual-figma` (a new scene that draws
  the overlay layer over the canvas, since no window opens a menu yet), and
  the TUI's `tui-before-palette.txt` and `tui-after-*.txt` text renders.
- Root `cargo clippy --workspace --all-targets -- -D warnings`; `cargo test`
  for `shelbi-app`, `shelbi-tui` and `shelbi-palette` (all pass). `desktop/`
  `cargo build`, `cargo clippy --all-targets -- -D warnings` and `cargo test`
  (1689 pass), all again after the rebase onto `sp-relay-panes`. `cargo
  check --features visual-check` builds the new scene; under that feature
  clippy reports `views/settings.rs`' unused `navigation`, which predates
  this branch. Neither `Cargo.lock` moved. One root run timed out
  `diff_fixture::the_large_diff_opens_in_under_a_second` at a load average
  near 440; it passes alone.

## sp-tui-split: splits in the TUI

Plan sections 3.2, 4, 5 and 9 for the TUI. The area right of the sidebar is
a `shelbi_app::panes::Layout`: the main pane shows what the TUI always showed
there, and each other pane runs its own `<project>/pane/<id>` session. A
split opens the palette on the load menu, and the pick starts the pane's
session in the focused pane's directory.

### What landed

- **Keys** (`shelbi-state/src/keymap`): `Action::Pane(PaneAction)` with the
  19 actions and the 3.2 TUI defaults (Alt+\ / Alt+-, Alt+w, Alt+h/j/k/l,
  Alt+o / Alt+Shift+O, Alt+Shift+arrows, Alt+Shift+H/J/K/L, Alt+m, Alt+=), a
  `pane` mode and a **Panes** context, so Settings ▸ Keybindings, `shelbi
  config list-actions` and `dump-keybindings` list them and `keys.yaml`
  rebinds them. The loader reports a view's binding on a pane chord (and a
  pane binding on a global chord) as dead, since the pane keys are consulted
  first.
- **Pane host** (`shelbi-tui/src/shell/panes.rs`): `PaneHost` in
  `ShellState` holds the layout, one `SessionManager` per session pane
  (without the main view's supervision), the size last reported to each, the
  last frame's `PaneLayout`, `ShownSessions`, the load menu's facts (read off
  the UI thread once, on the first split) and the mouse capture. Its
  sessions come from a `PaneEnv`: `LivePaneEnv` resolves the launch
  (`panes::launch::resolve`, `write_files`) on the connect worker and
  attaches or spawns with `PaneConnector`; tests use a fake that runs chosen
  programs in real session hosts.
- **One layout pass** (`ShellLayout::with_panes`): the frame's pane rects,
  dividers and band come from the same size as the sidebar and main rects,
  laid out again inside `term.draw` when the frame's size differs (the
  16e5f102 rule). `ShellLayout::apply` reports each pane's size to its
  session; the main pane's managers hear only while it shows.
- **Drawing**: dividers with junction glyphs (`├┤┬┴┼`), the focused pane's
  edges in `divider_active` while the split area has the keyboard, an
  unfocused pane's edges flashing yellow on a bell, the `Choosing`
  placeholder, "Starting …", the ended card (what ran, how it ended, its
  last lines, `[ Relaunch ]  [ Close Pane ]`), "Can't start …", a pane's own
  search prompt on its bottom row, and a band on the split area's last row
  while zoomed (`[Z 3]`) or squeezed (`[squeezed 4] Window too small for 4
  panes`). The status line gains ` · N panes` while split, and an overlay
  dims the whole split area.
- **Input**: pane keys work from anywhere outside Settings. A focused session
  pane takes the keys the main session did (copy, scrollback, `/` search,
  `n`/`N`, Shift+PageUp, everything else encoded to the program), pastes and
  focus events. Focus moves send focus-out and focus-in and `claim_size` to
  the pane that gains it. Mouse: a press on a divider drags it, a
  double-click equalizes that split, a press in an unfocused pane focuses it
  without reaching the program, a selection stays in its pane (clamped at
  its edges), and the wheel scrolls the pane under the pointer. A click on
  a card's buttons relaunches or closes; a click or Return on a `Choosing`
  pane reopens its menu.
- **Exits**: a shell or editor that exits with status 0 after 2s closes its
  pane (row 1); any other exit, or any exit within 2s, keeps the ended card
  (rows 2 and 3), and Return or the button relaunches under the same name.
- **Close**: Alt+w on the main pane is refused with `CloseRefused::Main`'s
  text (row 27). An editor, runner or agent, or a shell on the alternate
  screen, asks first: the status line says what runs, and a second Alt+w
  within 3s closes (row 26). Closing ends the session (SIGHUP) off the UI
  thread.
- **Projects**: switching project keeps the old project's layout in memory
  and detaches its panes (their sessions keep running); switching back
  reattaches each by name.
- **Output pump**: each pane applies at most 256 events a tick, and all of
  them share a 12ms budget, starting from a different pane each tick (row
  32). The main session's pump is unchanged.
- **Overlay**: `OverlayEvent::LoadPane(LaunchKind)` replaces the
  `sp-palette-menus` stopgap that mapped a pick to Close. Closing the menu
  any other way leaves the pane `Choosing`.

### Decisions

- **"A shell with a foreground job" is a shell on the alternate screen.**
  The session protocol can't name a pane's foreground process yet, so row 26
  asks first for a shell running a full-screen program (vim, less, top) and
  closes a shell at its prompt at once. A shell running a plain foreground
  job (a build) closes without asking. A session capability for the
  foreground process group would close that gap.
- **Ctrl+H from a session pane focuses the pane on its left, and only
  from the leftmost pane the sidebar**, keeping the pane's focus in the
  layout so Ctrl+L returns to the same pane (`ctrl-hjkl-panes`, below). From
  a pane while a review or workspace is open, Ctrl+H reaches the main pane
  (its content) before the panel in the left column.
- **A focusing click in the main pane reaches the main view, except over a
  session terminal**, where (as in a session pane) it only focuses.
- **The main pane's split directory** is the open workspace's or review's
  worktree, else the project's checkout from the load menu's facts, else the
  TUI's working directory. A session pane's is its live cwd, else its spawn
  directory.
- **While the main pane is hidden** (zoomed away or squeezed), its view still
  renders into the whole split area and the shown pane draws over it, so no
  view ever gets a zero-size rect; its sessions keep their last size.
- **Persistence is `sp-tui-restore`'s.** Quitting the TUI detaches the
  panes, whose sessions keep running; until that task lands nothing
  reattaches them after a restart.
- **Kanban's old `alt-h` override test** now uses `alt-y`: Alt+h is Focus
  Pane Left, and the loader rightly reports a board binding on it as dead.

### Verified

- TUI (`shell/tests/panes.rs`, real session hosts under a throwaway
  `SHELBI_HOME`): the round trip by keys and by mouse;
  `one_pane_draws_exactly_as_before` (every cell's symbol and style against
  `tests/snapshots/one_pane.txt`, cut from the commit before this branch);
  rows 1 `exiting_a_shell_closes_its_pane`, 2
  `a_failed_pane_keeps_its_last_lines_and_offers_relaunch`, 3
  `an_agent_that_exits_at_once_keeps_its_pane_with_the_reason`, 19/20
  `a_pane_left_choosing_offers_its_menu_again`, 21
  `splitting_past_the_minimum_size_is_refused` and
  `the_seventeenth_pane_is_refused`, 22
  `a_window_too_small_for_its_layout_shows_the_focused_pane_only`, 25
  `a_session_is_shown_in_one_pane_at_most`, 26
  `closing_a_busy_pane_asks_first`, 27 `the_main_pane_is_never_closed`, 32
  `sixteen_busy_panes_keep_the_ui_responsive`; plus
  `selection_never_leaves_its_pane`, `search_runs_in_the_focused_pane` and
  `a_paste_reaches_the_focused_pane`. Row 23:
  `resizing_every_frame_with_four_panes_never_panics` in `tests/resize.rs`.
- Keymap: `a_view_binding_on_a_pane_chord_is_reported_dead`,
  `the_pane_defaults_are_the_plans_alt_chords`; `shelbi-app`'s keybindings
  page test lists the Panes group.
- Captures in `~/.shelbi/projects/shelbi/scratch/split-panes/sp-tui-split/`:
  `before-one-pane.txt` (the commit before), and `after-*.{txt,ansi}` (one
  pane, the load menu, a `Choosing` pane, three panes with an ended card,
  zoomed, squeezed) from the ignored `capture_panes` test.
- Root `cargo clippy --workspace --all-targets -- -D warnings` and `cargo
  check --workspace --locked` (the root `Cargo.lock` didn't move). `cargo
  test` for `shelbi-tui` (1344), `shelbi-state`, `shelbi-app` and the CLI's
  config tests. `desktop/` `cargo build`, `cargo clippy --all-targets -- -D
  warnings` and `cargo test` (1689 pass): the desktop's Keybindings page
  lists the new Panes context like every other.
- `scripts/ci/check-test-home.sh`: the run left the throwaway `.shelbi` alone.
  The new dead-chord warning caught two fixtures binding a pane chord
  (`remote_source.rs`'s `kanban.nav_up: alt-k` and kanban's `alt-h`
  override), both moved to `alt-y`. Four failures predate this branch or
  come from the machine:
  - `project_paths::scan` flags `shelbi-cli/tests/relay_panes.rs` (from
    `sp-relay-panes`).
  - `daemon_root_isolation`'s signal sender resolves as `/bin/bash`.
  - Two `shelbi-docs` trash tests: Finder timed out answering an AppleEvent.

## sp-tui-restore: the TUI's layouts persist and reattach

Plan sections 2.4, 2.5, 2.6 and 3.4 for the TUI. A project's split panes
come back after the TUI quits and reopens, or switches project and back:
each pane whose session still runs reattaches by name, and the others say
how they ended and offer Relaunch.

### What landed

- **Saving** (`shelbi-tui/src/shell/panes.rs`): `PaneHost` keeps the
  project's layout in the `tui` section of its `panes.json`
  (`ProjectKey::local(p).state_dir()`), through `shelbi_app::panes::store`.
  Each poll compares the layout with what it last saw; a change is written
  500ms after the last one (`SaveDebounce`), and a pending one is written at
  once on exit (after the run loop, before a quit or re-exec runs) and
  before a project switch. An unchanged layout is never written, so a
  project that was never split gets no file.
- **Restoring**: `PaneHost::open` reads the layout at startup (`run_with`)
  and on a project switch, which replaces the in-memory stash
  `sp-tui-split` kept. One thread then looks for each session pane's
  session (`PaneEnv::probe`, `probe_pane` on the real machine), waiting out
  one still exiting for up to `EXIT_WAIT` and a little. Meanwhile the pane
  shows "Starting …". The answers (plan 2.5):
  - live: attach only (`PaneConnector::attach_only`), with replay;
  - gone, a shell that exited 0 with no kill reason: the pane closes;
  - gone otherwise: the ended card, with `PaneEnded::how()` ("ended when the
    project was quit", "exited with status 3", "killed by signal 9", "not
    found") and `final.txt`'s last lines;
  - the look failed, or the last session never let go: a card saying it
    can't attach, with Relaunch.
  Nothing relaunches by itself.
- **Relaunch All**: when a quit ended two or more of the panes still showing
  cards, the split area keeps a band row (laid out in the one layout pass,
  like the zoom band): "3 panes ended when the project was quit. [ Relaunch
  All ]", followed by the zoom marker and the status line. A click on the
  button, or `a` on one of those cards (its hint says so), relaunches each
  under its own name.
- **`PaneEnded::how()`** in `shelbi-app` (shared): the card's second line,
  for the desktop's restore to use too.
- **tmux** (`caps.rs`, plan 3.4): inside tmux, `tmux list-keys -T root`
  runs once after the first frame, off the UI thread, with a 1s deadline.
  `tmux_root_keys` parses its lines (`-T root`, `-n`, `-r`, `-N`; tmux's key
  names, `\` escapes and quotes; uppercase letters as Shift), and
  `hidden_pane_chords` compares them with the pane chords in effect
  (rebindings included). Any taken chord gets one notice: "⚠ Your tmux takes
  Alt+H and Alt+L. Rebind Shelbi's pane keys in Settings ▸ Keybindings, or
  use the palette" (the first four named, then "and N more"). Notices now
  queue, so this one shows after the keyboard-protocol notice, never over
  it.

### Decisions

- **A clean exit while nobody watched closes only a Shell pane**, as the
  plan's restore table (2.5) and row 8 say. Open question 13 also closes an
  Editor on a clean exit while it's watched; a restored Editor that exited 0
  keeps its card instead, so a pane never disappears without anyone having
  seen it go.
- **Relaunch All counts the panes a quit ended**, the ones its sentence
  names, and shows from two of them. One such pane has its own Relaunch.
- **Relaunch All's key is `a` on one of its cards.** The band is a row in
  the split area, so the keyboard gets to it through a card. There is no
  palette command: registry commands are `sp-commands`' (both clients).
- **The layout file is the truth on a project switch.** The leaving
  project's layout is written, and the target's is read back, rather than
  kept in memory, so a switch and a reopen take the same path.
- **A layout save that fails is tried once per change** (logged), so a
  `panes.json` from a newer Shelbi, which the store refuses to overwrite,
  doesn't cost a write attempt every tick.
- **The tmux notice uses the TUI's chord display** (`format_chord` with the
  display style), so on Linux it reads "Alt+H", matching Settings ▸
  Keybindings, rather than the plan's "Alt+h".

### Verified

- TUI (`shell/tests/panes.rs`, real session hosts under a throwaway
  `SHELBI_HOME`; the fake attach-only link finds sessions by name with
  `probe_pane`, and the rig opens the layout as startup does):
  - row 5 `a_restored_layout_reattaches_every_live_pane` (the acceptance:
    four session panes, a resize, focus moved and zoomed; the debounced save
    lands by itself; quit and reopen gives the same saved layout, every pane
    live with its screen replayed, nothing spawned, nothing ended, and typing
    still reaches the program);
  - row 6 `a_pane_whose_session_is_gone_offers_relaunch` (killed while
    closed: its card, the other attaches, Return relaunches under the same
    name);
  - row 7 `reopening_after_quit_project_offers_relaunch_all` (a recorded
    `quit` and a hangup, as `quit.rs` does: three cards and the band; a
    click on the button brings all three back), and
    `relaunch_all_from_a_card_by_its_key`;
  - row 8 `a_pane_that_exited_while_hidden_closes_or_says_so` (switched to
    another project and back: the clean shell closed, the failed one's card
    says "exited with status 3");
  - row 24 `a_corrupt_layout_file_falls_back_to_one_pane` (one pane, the
    file kept as `panes.json.bad`, the next save good);
  - `a_choosing_pane_comes_back_choosing`;
  - row 29 `a_tmux_that_takes_pane_keys_says_so_once`, and in `caps.rs`
    `tmux_root_bindings_that_hide_pane_keys_are_reported` and
    `tmux_key_names_read_as_chords`.
- `shelbi-app`: `an_ended_pane_says_how_it_ended`.
- Captures in `~/.shelbi/projects/shelbi/scratch/split-panes/sp-tui-restore/`
  from the ignored `capture_restore` test: `before-quit`,
  `after-quit-unsplit`, `after-reopen-one-gone` and
  `after-reopen-quit-relaunch-all` (`.txt` and `.ansi`).
- Root `cargo clippy --workspace --all-targets -- -D warnings` and `cargo
  check --workspace --locked` (the root `Cargo.lock` didn't move), on the
  rebased base. `cargo test -p shelbi-app` (1456) and `-p shelbi-tui`
  (1352 of 1354 in the full run). The two failures,
  `pty_input_tests::a_copy_chord_with_a_selection_is_not_forwarded_to_the_agent`
  and `settings_keys_never_reach_the_agent_and_back_returns_to_the_live_session`,
  timed out attaching an observer while two other builds were running.
  Both pass when run alone (all 9 `pty_input_tests`). `desktop/` `cargo
  build`, `cargo clippy --all-targets -- -D warnings` and `cargo test`
  (1689 pass), since `shelbi-app` gained `PaneEnded::how()`.

## sp-desktop-panes: splits in the desktop app

Plan sections 2, 3.2, 5, 6 and 9 for the desktop. A project tab's main area
is a `shelbi_app::panes::Layout`: the main pane shows what the tab always
showed there (the chat, the board, a workspace, a review, docs, settings),
and each other pane runs its own `<project>/pane/<id>` session in a
`SessionView`. A split opens the palette's load menu, and the pick starts
the pane's session in the split's directory.

### What landed

- **`desktop/src/panes/`**: `PaneSet` (one tab's layout, its session panes'
  views and how each ended, the load menu's facts, the split area's last
  bounds and the minimum pane size, the divider drag, a pending Close's
  confirm, the pane the open menu is for), the `PaneEnv` seam (facts, the
  workspace's worktree, a pane's link) with `LivePaneEnv` (resolves the
  launch on the connect worker and attaches or spawns with `PaneConnector`,
  as the TUI's `LaunchLink`) and `TestPanes` for tests and the visual
  check, and `render` (below).
- **Ownership** (`app.rs`, `app_panes.rs`): `ShelbiWindow::panes` keeps a
  `PaneSet` per tab id from the tab's first split for as long as the tab is
  open. `teardown_project` detaches the shown tab's session panes (their
  sessions keep running) and `finish_switch` attaches them again, the pane
  it left focused focused. A tab that closes lets its set go.
- **Rendering** (`panes/render.rs`): the split area is measured by a canvas
  while the tab is split or a split is on its way (a split waits a frame
  for it; a tab that never split draws its view bare), and solved with the shared solver in points, so what is drawn
  and what a split or resize allows stay in step. Panes and dividers are
  placed absolutely: a 1pt `divider` line in its 5pt grab area (the icon
  color while dragged). A tab of one pane returns the main view unchanged.
  Session panes in a split are inset 8 × 6 (16 × 12 with one pane, as
  today).
- **Focus indicator**: the focused pane is on `canvas`, every other pane
  and the nav on `sidebar`; with the nav focused, every pane is on `sidebar`
  (`focus-background`, which replaced the `pane_inactive_scrim` tint this
  shipped with; see `theme.md`, "The focused region"). A press on an
  unfocused session pane focuses it and stops there, so the program never
  sees it; the wheel still scrolls it. A press in the main pane goes on to
  its view.
- **Zoom chip** "Zoomed · N panes" in the zoomed pane's header, left of its
  ⋮ (`pane-headers`; it was at the pane's top right); a click un-zooms. **Squeezed
  band** "Window too small for N panes" under the focused pane, a Yellow
  `notice_band` like the main area's. **Bell**: an unfocused pane's edge
  flashes in `pane_bell` (new token: the theme's yellow, checked at the
  non-text ratio) for 300ms. **Choosing** placeholder "Open a shell, editor,
  runner or agent · ↵"; a click or Return reopens the menu (row 20).
  **Ended card**: what ran, how it ended, its last screen lines, Relaunch
  and Close Pane.
- **Keys** (`keys.rs`): `PANE_CHORDS` with the 3.2 macOS and Linux columns
  and `pane_chord`. The window runs them
  in its bubble phase and takes them from a focused terminal
  (`takes_from_terminal`), so a focused text editor claims its own first.
  ⌘W closes the focused pane first (`close_window`): a shell at its prompt,
  a card or a choosing pane at once; an editor, runner, agent or a shell on
  the alternate screen asks with a toast and closes on a second ⌘W within
  3s (row 26). ⌘W on the main pane keeps the window's meaning, and closing
  the main pane is refused with `CloseRefused::Main`'s text (row 27).
- **Doc editor**: its ⌘-arrow arms match exact modifiers, and an arrow
  that is a pane chord (⌥⌘, ⌃⌘, ⇧⌥⌘; Linux's Ctrl+Alt and friends) goes
  on to the window. ⌘[ and ⌘] stay the editor's.
- **Focus routing**: `chat_focused` and `focus_main_view` ask the shown
  tab's `PaneSet` (a session pane's terminal, else the main pane's view as
  before). Closing the palette returns to the pane that last had focus; a
  pick in the sidebar, a review or Settings focuses the main pane; a tab
  switch keeps its pane's focus. `keep_pane_keys` puts the keyboard back on
  the focused pane when nothing else holds it, as `keep_shell_keys` does
  for a shell tab.
- **Split directory**: the focused session pane's live directory (a new
  `SessionIo::cwd` request answered by the session's writer thread, which
  owns the connection), else where it started; the main pane's workspace
  worktree (a workspace view, or the slot a review is loaded on); else the
  project's checkout; else home. Read off the UI thread with the facts.
- **Sessions**: `OnDeath::Pane` and `SessionViewEvent::{PaneEnded, Bell}`
  (`session_view.rs`); `TerminalPane::last_lines`, `on_alt_screen` and
  `PaneEvent::Bell`. A shell or editor that exits 0 after 2s closes its pane
  (row 1); anything else keeps the card (rows 2 and 3). One session in one
  pane at most (row 25).
- **Resize hold**: a divider drag ORs into the window's `ResizeHold`, so the
  layout follows the mouse live and each terminal takes its new size once
  on release (row 23). A double-click equalizes that split.
- **Overlay**: `OverlayEvent::LoadPane(LaunchKind)` replaces the
  `sp-palette-menus` stopgap; any other close leaves the pane choosing.

### Decisions

- **No Figma frames yet** for the chip, band, divider and card
  (plan 9.3 items 1 and 4). Per the reply to q-001 they are built from the
  9.1 wireframes and existing tokens, and every new value is a token
  (`pane_bell`) or an existing style, so the Figma
  pass only changes numbers. **Awaiting Figma**: the
  divider (1pt `divider` in a 5pt grab), the squeezed band (Yellow `notice_band`), the bell
  edge (1pt `pane_bell`), the choosing placeholder and the ended card.
- **Shell tabs aren't splittable here**: the plan has them move to
  `/pane/<id>` sessions in `sp-desktop-restore`, which splits them.
- **Remote tabs refuse a split** with a toast for now;
  `sp-desktop-restore` wires `RemotePaneConnector`.
- **Persistence** (`panes.json`), quit and Relaunch All are
  `sp-desktop-restore`'s; registry commands and menu items are
  `sp-commands'`. A tab that closes lets its panes' views go but not their
  sessions, which `sp-desktop-restore` brings back.
- **"A shell with a foreground job"** (row 26) means the alternate screen,
  as the TUI decided.
- The ended card shows the pane's last screen lines (the TUI's rule) and the
  session's exit reason, for agents too.

### Verified

- `desktop/`: `cargo build`, `cargo clippy --all-targets -- -D warnings`
  and `cargo test` pass (1820 tests). The window's pane tests are in
  `app_pane_tests.rs`, over a fake `PaneEnv` whose sessions are in-process
  terminals: catalog rows 1, 2, 3, 20, 21, 22, 23, 25, 26 and 27, plus
  `cmd_w_closes_the_focused_pane_first`,
  `the_doc_editor_keeps_its_bracket_chords` and
  `focus_returns_to_the_last_focused_pane_after_the_palette`.
- Visual check (`SHELBI_VISUAL_ONLY=panes`, both themes): a tab that never
  split and one split then closed back to one pane give byte-identical PNGs,
  and both are byte-identical to the base commit's orchestrator frame.
  Captures for the Figma pass (`before/` at the base commit, `after/` with
  the split scenes: load menu, choosing, two, three, zoomed) are under
  `~/.shelbi/projects/shelbi/scratch/split-panes/sp-desktop-panes/`.
- No root crate changed, so the root suite was not rerun and the root
  `Cargo.lock` is untouched.

## sp-desktop-restore: the desktop's layouts persist and reattach

Plan `Plans/split-panes.md` 2.4 to 2.6, 7.1 and section 11's
`sp-desktop-restore`. Builds on `sp-desktop-panes` (the window's
`PaneSet`s), `sp-tui-restore` (the same rules, in the TUI) and
`sp-relay-panes` (`RemotePaneConnector`).

### What landed

- **Project tabs** keep their layout in the `desktop` section of the
  project's `panes.json` (`panes/store.rs`, over `shelbi_app::panes::store`):
  under `~/.shelbi/remote/<host>/<p>/` for a remote one. It is read the
  first time the tab shows in a window (launch, a tab switch, a tear-off
  into it); a layout of more than one pane makes the tab's set, and a tab
  that never split still has none. Saved 500ms after the last change
  (`SaveDebounce`, polled from render with one timer), as the tab hides,
  leaves the window or the window changes machine, and on quit.
- **Restore** (`app_pane_restore.rs`): each session pane's name is looked
  up off the UI thread (`store::look_for_session`, waiting out an exiting
  session up to `EXIT_WAIT`), then `store::outcome` decides: a live session
  attaches with replay and nothing may spawn under the name (`spawn: false`,
  `PaneConnector::attach_only`); a Shell that exited cleanly closes; anything
  else keeps its ended card ("ended when the project was quit", "exited
  with status 1", ...). The pane says "Reattaching…" while it looks.
- **Can't attach** (row 9's desktop half): a look that failed, or an attach
  that failed after its retries (`SessionViewEvent::PaneFailed`, new, for
  `OnDeath::Pane`), shows "Can't attach to this pane's session" with **Try
  Again** (the same link: a restored pane still only attaches), Relaunch and
  Close Pane. A failed attach looks under the name first, so a pane that
  exited while its tab was hidden closes or shows how it ended instead
  (row 8).
- **Relaunch All**: a band over the split area when two or more panes were
  ended by a quit ("2 panes ended when the project was quit."), relaunching
  each under its own name.
- **Shell tabs are tabs of panes** (`views/shell_tab.rs` is now just the
  tab's label): a `PaneSet` with `TabKind::Shell`, no main pane, each pane a
  `/pane/<id>` session. They split like project tabs (the pane chords and
  ⌘W reach them); a lone pane draws at the main area's insets, a split at
  the tighter ones. Their panes stay attached while another tab shows (an
  exit behind another tab still closes it). The last pane closing closes
  the tab; closing the tab ends its panes.
- **⌘Q keeps every pane running**: `on_app_quit` no longer ends shell
  sessions; it writes every layout and the window's slot. Shell tabs are
  saved in `WindowState::shell_tabs` (`SavedShellTab { index, label, set,
  layout }`) and come back at their place, in their machine's tab set,
  reattached (row 34). Closing a window while others stay open ends its
  shell tabs' panes (that slot is never reopened); the last window closing
  is the app quitting, and keeps them.
- **Remote tabs** (`panes/remote.rs`): `RemotePanes` rides the tab's
  `RemoteSessionConnector`. The far load menu's facts come over the relay's
  `pane` service; a pane spawns there (`attach_or_spawn`) or only attaches
  (`attach_only`) and connects through the `session` service. Its connector
  names its machine, so a dropped link is a reconnect, never a death or a
  respawn (row 30). A far Shelbi without the service refuses the split:
  "Couldn't split: Shelbi on devbox is older and can't open panes" (row 31).
- **Tear-off and Move to Window** write the tab's layout and let the source
  window's views go (their sessions run on); the target reads it like any
  first show (row 33). A machine switch parks the sets with their tab sets
  (they detach) and reattaches them on the way back.
- `remote_fixture.rs`: `FarHost` serves a fake far `pane` service whose
  ensure runs a real in-process session host (`cat`, `shelbi-session` as a
  dev-dependency, already in the lockfile), ended when the fixture drops;
  `FarHost::older` has none; `FarHost::cut_link` breaks the open streams as
  a dropped connection does.

### Decisions

- **No Figma frames yet** for the Reattaching placeholder, the can't-attach
  card or the Relaunch All band (plan 9.3 item 3). Per the reply to q-001
  on `sp-desktop-panes` they are built from the 9.1 wireframes and existing
  tokens: the band is a Yellow `notice_band` with a Primary Small button,
  the can't-attach card is the ended card with Try Again first (Primary)
  and Relaunch Secondary. **Awaiting Figma.**
- **An unfocused pane's card takes the click**: it has no program to keep a
  click from, so its buttons work at once (a press still focuses it). The
  scrim over a live terminal is unchanged.
- **A clean exit while nobody watched closes only a Shell** (as the TUI):
  an Editor that exited unseen keeps its card, so a pane never disappears
  without having been seen to go. A live clean exit still closes Shell and
  Editor panes (open question 13).
- **`SavedShellTab` carries its label and machine** beyond the plan's
  `{ index, layout }`: the label is what the tab said (its folder), and
  `set` puts a tab that waited with another machine's tabs back there.
- **Shell tabs still never move between windows** (open question 11).
- **A failed look counts the machine as up**: a remote probe that can't
  reach the host attaches and waits for the link, as the tab's other
  sessions do, rather than showing a card.
- The band on a shell tab reads "ended when Shelbi quit" (a quit there is
  Shelbi's, not a project's).

### Verified

- `desktop/`: `cargo build`, `cargo clippy --all-targets -- -D warnings`
  and `cargo test` pass (1837 tests). `cargo clippy --features
  visual-check` still fails only on the base's own `settings.rs` and
  `visual_views.rs` lints (not CI-checked, untouched here).
- Catalog rows, desktop halves (`app_pane_tests.rs`, over the fake
  `PaneEnv` with layouts in a test folder; rows 30 and 31 over `FarHost`):
  5 `a_restored_layout_reattaches_every_live_pane`, 6
  `a_pane_whose_session_is_gone_offers_relaunch` (with the can't-attach
  card and Try Again), 7 `reopening_after_quit_project_offers_relaunch_all`,
  8 `a_pane_that_exited_while_hidden_closes_or_says_so`, 24
  `a_corrupt_layout_file_falls_back_to_one_pane`, 30
  `remote_panes_reconnect_with_their_machine` (a real far session through
  the relay: spawned once, Reconnecting on a cut link, reattached on its
  return and after a relaunch), 31
  `a_far_shelbi_without_panes_refuses_the_split`, 33
  `a_torn_off_tab_keeps_its_panes`, and 34
  `a_shell_tab_comes_back_after_quit` (`app_shell_tab_tests.rs`). Also
  `a_pane_that_wont_take_the_attach_says_it_cant`,
  `one_pane_ended_by_a_quit_has_no_band`,
  `an_unsplit_tab_reads_its_layout_once_and_stays_one_pane`,
  `a_machine_switch_parks_the_panes_and_brings_them_back`,
  `a_shell_tab_splits_and_its_last_pane_closes_it`,
  `closing_a_window_ends_its_shell_tabs_unless_its_the_last`, the
  `panes::store` unit tests and the `WindowState` round trip with a shell
  tab. The earlier shell-tab tests run unchanged in intent on the pane
  fakes.
- Visual check (`SHELBI_VISUAL_ONLY=panes`, both themes, 0 checks failed;
  one pane is still byte-identical to a tab that never split). Captures
  under `~/.shelbi/projects/shelbi/scratch/split-panes/sp-desktop-restore/`:
  `before/` is the base commit's panes set (`sp-desktop-panes`' after),
  `after/` adds `panes-reattaching`, `panes-restore-quit`,
  `panes-cant-attach`, `shell-tab` and `shell-tab-split`.
- No root crate changed; the root `Cargo.lock` is untouched (the desktop
  lock only records `shelbi-session` as a dev-dependency).

## sp-commands: pane commands in the registry, palette, menus and parity

Plan sections 3.1 and 3.3. Every pane command is a registry command now, so
the palette lists it in both clients and the desktop's Window ▸ Panes
submenu holds it, beside the keys `sp-tui-split` and `sp-desktop-panes`
bound.

### What landed

- **`shelbi_app::panes::PaneCommand`** (`panes/command.rs`): Split Right,
  Split Down, Close Pane, Focus (four directions), Focus Next / Previous,
  Resize and Swap (four directions each), Zoom, Equalize: plan 3.1's 19,
  each with its id (`pane:split-right`, `pane:focus-left` ...), its title
  (Zoom Pane reads Unzoom Pane while zoomed), its palette line, and its
  gating from `PaneModel` (`listed`): a split while another pane fits, Close
  Pane while a session pane has focus, the rest with two panes or more.
  Resize and swap wait for a query. `From` both ways with the TUI's keymap
  `PaneAction`.
- **Registry**: `CommandKind::Pane(PaneCommand)` and `Effect::Pane`, listed
  from `CommandModel::panes`; `from_id` parses every `pane:` id. A remote
  window runs them (`command_unavailable` is `None`: its panes run on its
  machine through the relay).
- **`Layout::arrange`** (`panes/layout.rs`): the focus, resize, swap, zoom
  and equalize half of a command, which both clients' hosts had matched on
  their own. It hands a split and Close Pane back as `Arranged::Split` /
  `Arranged::Close` (the load menu and the session to end are the
  client's), and says when focus moved (`Arranged::Focused`).
- **TUI** (`shell/mod.rs`): `Effect::Pane` runs `run_pane_command`, the same
  path as the pane keys (which now convert their `PaneAction` to a
  `PaneCommand`); `PaneHost::arrange` is the shared one at 2 cells a step.
  The palette's model carries the split area's `pane_model()` (none over
  Settings, where the pane keys don't reach either), and each pane row shows
  its key from the `pane` keymap (Alt+\, Alt+h ...).
- **Desktop**: `keys::PaneChord` is gone; `PANE_CHORDS` names the shared
  `PaneCommand`. `CommandHost::pane` and `HostCall::Pane` run
  `run_pane_command`, which the chords run too, over the shared arrange at
  5% a step. `ShelbiWindow::pane_model` fills the registry: the shown tab's
  layout, one main pane for a project tab that never split, `None` for the
  New tab, the chooser and a remote tab whose machine isn't up.
  `sends_to_daemon` is false (a pane's session is the client's or the far
  relay's).
- **Window ▸ Panes** (`menus/tree.rs`, `Placement::Window`): after Minimize
  and Zoom, a Panes submenu of fixed slots in plan 3.3's order (Split Right,
  Split Down, Close Pane, Zoom Pane, Equalize Panes, then the focus, resize
  and swap groups between separators), each labeled with its chord on this
  platform; gray where the registry doesn't list it.
- **Parity**: command walk rows and a Pane keys platform note in
  `desktop/docs/parity.md`. No new `shelbi_app::view` field.

### Decisions

- **A split isn't listed at the 16-pane cap** (`can_split` false): "listed
  only when it applies", and the Window ▸ Panes items go gray there. The
  keys still say why when pressed.
- **Close Pane is labeled ⌘W** in Window ▸ Panes, as File ▸ Close Window is:
  ⌘W closes the focused pane first (`close_window`), so both labels are
  true. The label's binding is in the menus' inert context and never fires.
- **The desktop palette shows no pane chords**: its rows draw no key column
  at all. The menu items carry them. The TUI's palette does draw keys, so
  its pane rows show theirs.
- **The TUI lists no pane command over Settings**, matching its keys, which
  Settings holds.
- The plan's `split_right_reaches_both_clients_pane_hosts` is in the shared
  scenarios (a reference host over `Layout::arrange`); each client also has
  a real-host test through its own UI:
  `split_right_from_the_palette_reaches_the_pane_host` (TUI) and
  `split_right_from_the_menu_and_palette_reaches_the_pane_host` (desktop).

### Verified

- `shelbi-app`: `command_scenarios.rs` (`split_right_reaches_both_clients_pane_hosts`,
  `pane_commands_are_listed_only_when_they_apply`, the fixture listing all
  19), `panes::command` unit tests (ids round-trip, every keymap action is
  a command), `arrange_runs_every_pane_command_but_the_hosts_own`, and the
  registry's round-trip tests with a split model.
- TUI: `every_registry_command_runs_from_the_palette` over a two-pane split
  (every `pane:` id walked), `split_right_from_the_palette_reaches_the_pane_host`,
  and the existing pane key tests on the shared arrange.
- Desktop: both smoke tests (60 commands, 19 of them pane commands, through
  the palette and through their Window ▸ Panes items), the menu tree's
  `window_panes_holds_every_pane_command_with_its_chord`, `commands.rs`'s
  dispatch tables, and `split_right_from_the_menu_and_palette_reaches_the_pane_host`.

## sp-qa: docs, the catalog end to end, a real check

Plan section 11's last subtask: every failure-catalog row run, real walks,
VoiceOver labels, this file, and the site's page on panes. What the walks
found was fixed here.

### What landed

- **The exit rule is shared** (`shelbi_app::panes::exit`): `ExitRule`
  (`QUICK_EXIT`, 2s, which a TUI test shortens) and
  `closes_when_found_ended`. Both clients carried their own copy of open
  question 13's rule (a clean Shell or Editor exit after 2s closes; a Runner
  or Agent keeps its card; on restore only a clean Shell closes), and the
  catalog's row 1 names a shared-model test that didn't exist. The TUI's
  `PaneHost::poll` and `restored`, and the desktop's `pane_ended` and
  `panes::store::outcome`, now ask it. No behaviour changed.
- **VoiceOver labels**: `panes::launch::spoken` says a pane by what it runs,
  where, and its state ("Shell, ~/src/api, focused", "developer agent,
  ~/src/api, ended", "Project view, zoomed", "New pane, choose what to
  run"). The desktop's split renderer gives each pane's frame
  `Role::Group` and that label. A tab of one pane is its main view,
  untouched, as before. The TUI has no accessibility tree; its terminal
  speaks for it.
- **Fix: the tmux notice was cut by the sidebar's divider.** The walk below
  showed "Your tmux takes ⌥H and ⌥▏": the one-time notices span the top
  row, and the divider line is painted last on purpose, so column 27 of
  every notice (this one and the keyboard-protocol one) was the divider.
  The notice is now drawn right after the divider, still under the
  acknowledgements, the toast and overlays.
  `the_tmux_notice_reads_whole_across_the_sidebar` fails without the fix
  with exactly the walk's text. Captures: `tmux-notice-before.txt` and
  `tmux-notice-after.txt` under
  `~/.shelbi/projects/shelbi/scratch/split-panes/sp-qa/`.
- **The Linux pane chords** are checked against what the desktop reserves:
  `pane_chords_are_distinct_and_free` now also asserts, on the platform it
  runs on, that no pane chord is `menus::tree::reserved_by` (on Linux:
  every Super chord, the fixed app chords, `LINUX_RESERVED`) or a dialog's
  submit. On a Mac it checks the macOS column; desktop-linux-ci checks the
  Linux one.
- **A real-machine test** of the far pane path, ignored by default:
  `a_real_far_pane_reconnects_without_a_respawn`
  (`crates/shelbi-cli/tests/relay_panes.rs`). It runs `ssh <host> shelbi
  relay` into an isolated far root and drives the same calls the
  desktop's remote tabs use. The devbox walk below is its run.
- **Site**: `site/content/docs/concepts/panes.mdx` ("Split panes", after
  the diff view): splitting and the load menu, the keys table (desktop
  macOS and Linux, TUI), the mouse, zoom and small windows, what a pane
  does when its program ends, quitting and reopening (Relaunch, Relaunch
  All, can't attach, `panes.json.bad`), remote tabs, the TUI inside tmux,
  and screen readers.

### The failure catalog

Every row has its named test, and every one passed on this branch. Root
crates under a throwaway home with the hub's sockets unset (`cargo test -p
shelbi-app`, `-p shelbi-tui -- panes resize caps palette_menu`, `-p shelbi
--test pane_sessions`, `-p shelbi-orchestrator quit::`, `-p shelbi-client
--test protocol_e2e`); the desktop halves in the desktop's `cargo test`.

| # | Test (where) |
|---|---|
| 1 | `a_shell_pane_that_exits_cleanly_closes` (app, `panes/exit.rs`, new here); `exiting_a_shell_closes_its_pane` (TUI, desktop) |
| 2 | `a_failed_pane_keeps_its_last_lines_and_offers_relaunch` (TUI, desktop); `a_failed_or_killed_pane_keeps_its_card` (app, new) |
| 3 | `an_agent_that_exits_at_once_keeps_its_pane_with_the_reason` (TUI, desktop); `a_runner_or_agent_keeps_its_card_on_every_exit` (app, new) |
| 4 | `pane_sessions_stay_attached_across_a_daemon_restart` (`shelbi-cli/tests/pane_sessions.rs`) |
| 5 | `a_restored_layout_reattaches_every_live_pane` (TUI, desktop) |
| 6 | `a_pane_whose_session_is_gone_offers_relaunch` (TUI, desktop) |
| 7 | `quit_project_ends_pane_sessions_with_sighup` (`quit.rs`); `reopening_after_quit_project_offers_relaunch_all` (TUI, desktop) |
| 8 | `a_pane_that_exited_while_hidden_closes_or_says_so` (TUI, desktop); `only_a_shell_found_ended_cleanly_closes_on_restore` (app, new) |
| 9 | `a_wedged_pane_session_is_never_duplicated` (`pane_sessions.rs`) |
| 10 | `relaunch_waits_for_the_old_session_to_exit` (`pane_sessions.rs`) |
| 11 | `a_split_from_a_deleted_directory_opens_in_its_nearest_parent` (`panes/launch_tests.rs`) |
| 12 | `an_old_session_without_cwd_falls_back_to_its_spawn_dir` (`shelbi-client/tests/protocol_e2e.rs`) |
| 13 | `osc7_from_another_host_is_ignored` (`protocol_e2e.rs`) |
| 14 | `no_editor_setting_runs_vim_and_says_so` (`launch_tests.rs`) |
| 15 | `an_editor_app_falls_back_in_the_load_menu` (`launch_tests.rs`) |
| 16 | `a_missing_editor_offers_a_shell_instead` (`launch_tests.rs`) |
| 17 | `a_runner_not_on_path_is_dimmed_in_the_load_menu` (`launch_tests.rs`) |
| 18 | `an_agent_whose_runner_is_missing_is_dimmed` (`launch_tests.rs`) |
| 19 | `esc_in_the_load_menu_opens_a_shell`, `esc_in_a_submenu_goes_back_one_level` (app palette, TUI, desktop) |
| 20 | `a_pane_left_choosing_offers_its_menu_again` (TUI, desktop) |
| 21 | `splitting_past_the_minimum_size_is_refused`, `the_seventeenth_pane_is_refused` (app `layout.rs`, TUI, desktop) |
| 22 | `a_window_too_small_for_its_layout_shows_the_focused_pane_only` (app `solve.rs`, TUI, desktop) |
| 23 | `solve_never_overlaps_or_overflows` (app), `resizing_every_frame_with_four_panes_never_panics` (TUI `resize.rs`), `dragging_a_divider_holds_pty_resizes_until_release` (desktop) |
| 24 | `a_corrupt_layout_file_falls_back_to_one_pane` (app `store.rs`, TUI, desktop) |
| 25 | `a_session_is_shown_in_one_pane_at_most` (app `session/pane.rs`, TUI, desktop) |
| 26 | `closing_a_busy_pane_asks_first` (TUI, desktop) |
| 27 | `the_main_pane_is_never_closed` (app `layout.rs`, TUI, desktop) |
| 28 | `pane_ids_never_reuse_a_live_name` (app `panes/mod.rs`) |
| 29 | `tmux_root_bindings_that_hide_pane_keys_are_reported` (TUI `caps.rs`); `a_tmux_that_takes_pane_keys_says_so_once`, `the_tmux_notice_reads_whole_across_the_sidebar` (new) (TUI) |
| 30 | `remote_panes_reconnect_with_their_machine` (desktop, `FarHost`); `a_real_far_pane_reconnects_without_a_respawn` (ignored, real host, new) |
| 31 | `a_far_shelbi_without_panes_refuses_the_split` (`shelbi-app/tests/relay_panes.rs`, desktop) |
| 32 | `sixteen_busy_panes_keep_the_ui_responsive` (TUI) |
| 33 | `a_torn_off_tab_keeps_its_panes` (desktop) |
| 34 | `a_shell_tab_comes_back_after_quit` (desktop `app_shell_tab_tests.rs`) |

### The walks

**The TUI on macOS, nested in tmux** (2026-12-12). A sandbox: its own
`SHELBI_ROOT` under `/tmp`, the hub's socket variables unset, project `pa`
(`shelbi init -y`), a fake `claude` that prints a line and waits, and a
private tmux server (`tmux -L`, 3.8, `escape-time 10`, `extended-keys on`)
whose root table binds `M-h` and `M-l` to `select-pane`, as many configs
do. Keys went in with `send-keys`; the root-table check went in with
`send-keys -K` from an attached client, since plain `send-keys` skips tmux's
key tables. Captures are in `tui-walk/` under the scratch folder above.

1. Launch inside tmux: "⚠ Your tmux takes ⌥H and ⌥L. Rebind Shelbi's pane
   keys in Settings ▸ Keybindings, or use the palette". The text was cut by
   the divider (fixed above).
2. Alt+\ opened the load menu, "New pane · /private/tmp/spqa-tui/work/pa":
   Shell (zsh), Editor (Vim (default)), Runner ›, Agent › (the five shipped
   agents on Claude Code). → opened Agent ›, Esc went back one level, Esc
   again opened a Shell (row 19).
3. In that shell `cd /tmp`; Alt+- split it, Esc gave a shell, and `pwd`
   said `/private/tmp`: the split followed the live directory. Alt+- again
   and Down, Return gave the Editor, vim on the directory. Four panes: the
   main pane | a column of three (`1-four-panes-before-detach.txt`).
   `panes.json` held that tree, focus on the editor.
4. Detach (the palette's **Detach**), then `shelbi` again: every pane back
   in place, each shell's history and vim's netrw listing replayed, nothing
   spawned (`2-reattached-after-reopen.txt`; row 5).
5. **Quit Project**: the orchestrator's handoff timed out (the fake never
   answers), then "stopped 4 sessions". Each pane's session recorded
   `kill-reason quit`. Reopening showed three cards, "Shell in …, ended
   when the project was quit", with their last lines, and the band "3 panes
   ended when the project was quit. [ Relaunch All ]"
   (`3-after-quit-project-relaunch-all.txt`; row 7). `a` on a card brought
   all three back under their own names (`4-after-relaunch-all.txt`).
6. `:q` in vim closed the editor's pane after more than 2s (row 1), focus
   back on the pane used before it.
7. Alt+o, Alt+j moved focus as expected. Through tmux's key tables
   (`send-keys -K`), Alt+h never reached Shelbi (tmux took it, as the
   notice said) while Alt+o did.
8. The attached client was 80×23: the TUI showed the focused pane alone
   with "[squeezed 3] Window too small for 3 panes" (row 22,
   `5-squeezed-80x23.txt`).
9. The sandbox's own **Quit Shelbi** stopped its 3 sessions and its daemon
   (pid from its pid file, checked to run the sandbox binary and hold only
   sandbox files). Nothing of it was left running; the folder is deleted.

**A remote tab's panes on devbox** (Ubuntu, x86_64). devbox has the
released 0.17.0, which has no `pane` service, and too little disk to build
there, so this branch's `shelbi` was cross-built on the Mac
(`x86_64-unknown-linux-gnu`, linked with `zig cc` against glibc 2.31) and
copied to `~/.shelbi-spqa/bin` on devbox, with a project `spqa` in that
root. As John set out (q-002): only that root, its own sockets, the hub's
socket variables unset, the hub's devbox relays and workspaces untouched,
no `pkill`. No daemon was needed: the relay spawns the pane sessions
itself. `a_real_far_pane_reconnects_without_a_respawn` against it:

- linked over ssh in 0.2s; the far load menu came from devbox's config
  (Vim; agent `far-dev`; Claude Code and Codex installed, OpenCode, Grok,
  Antigravity and Pi dimmed as missing);
- a Shell pane spawned in the far checkout; `cd sub` there, and the
  session's live directory said `~/.shelbi-spqa/work/sub`; a second pane
  split from it started there;
- the ssh link was dropped with both panes open: a new link found both
  live, `ensure` spawned nothing, and an attach-only reattach replayed the
  first pane's screen (2.6s from the start);
- both ended with a hangup and the far probe read them gone.

Then nothing under `~/.shelbi-spqa` was running, and the folder was deleted
(2026-12-12).

**Not walked by hand here** (manual checks for John, below):

- **The desktop app on macOS, by hand.** A worker pane can't drive the
  screen, and a desktop remote tab finds the far `shelbi` through devbox's
  login-shell `PATH`, which the hub's own devbox relays also use, so it
  wasn't pointed at the isolated build. The desktop's halves of the same
  flows run in its tests over real in-process sessions (rows 5 to 8, 30,
  33 and 34).
- **Omarchy.** No Omarchy machine is reachable from a worker (devbox is
  Ubuntu without Hyprland). John's call (q-001): the Linux chords are
  covered by tests and desktop-linux-ci, and the hands-on walk is his.
- **VoiceOver.** The labels are tested as text (`spoken`); the gpui test
  window has no accessibility tree (`ms-qa`), so what VoiceOver reads
  needs a person.

### Manual checks for John

- [ ] macOS desktop: split a project tab into four panes (⌘\, ⇧⌘\, the
      load menu's Shell, Editor, Runner ›, Agent ›), resize by dragging a
      divider, zoom (⇧⌘↵), ⌘Q and relaunch: every pane reattaches.
- [ ] macOS desktop: Quit Project, reopen: cards and **Relaunch All**.
- [ ] macOS desktop: a split remote tab on devbox once devbox has a Shelbi
      with the pane service; drop Wi-Fi briefly: Reconnecting, then back.
- [ ] VoiceOver (⌘F5) in a split tab: each pane reads "Shell, ~/…,
      focused" and so on as focus moves.
- [ ] Omarchy: the Linux chords (Ctrl+Shift+\, Ctrl+Shift+Alt+\,
      Ctrl+Alt+arrows, Ctrl+Shift+]/[, Ctrl+Shift+Alt+arrows,
      Alt+Shift+arrows, Ctrl+Alt+Enter, Ctrl+Alt+=, Ctrl+Shift+W) in a
      split tab, with a terminal focused and with the chat focused; none is
      taken by Hyprland.

### Verified

- Root: `cargo clippy --workspace --all-targets -- -D warnings`, `cargo
  check --workspace --locked` (the root `Cargo.lock` didn't move), and the
  catalog's crates as listed above: `shelbi-app` 1519 passed, `shelbi-tui`
  panes, resize, caps and palette menu 56, `pane_sessions` 4,
  `shelbi-orchestrator` `quit::` 17, `protocol_e2e` 18.
- `desktop/`: `cargo build`, `cargo clippy --all-targets -- -D warnings`
  and `cargo test` (1839 passed).
- desktop-linux-ci, dispatched on `jlong/sp-qa`. Its first run
  (49047977767) passed the Linux pane chords but failed three tests from the
  earlier desktop subtasks that had never run on Linux, each a test's
  macOS assumption: Window ▸ Panes at index 3 (Linux has no Minimize),
  "⌘← is the line's start" (Ctrl+← is a word move on Linux; the test uses
  Home there), and the pane palette helper's Ctrl+Space (a focused
  terminal keeps it on Linux; it uses the app's ⌘K / Ctrl+Shift+K now).
  The second run (49049570609) passed: 1834 tests.
- `cd site && npm run lint && npm run build`: `/docs/concepts/panes` built.

### Decisions

- **The exit rule moved into `shelbi-app`** rather than only adding a
  test for the clients' copies: CLAUDE.md asks that toolkit-free logic
  found in one client move into `shelbi-app`, and the plan's row 1 test is
  an app test.
- **`spoken` reads the pane's spawn directory**, not its live one: the
  live one is a session round trip, and a label is built every frame. The
  main pane is "Project view" (its own view labels what is in it).
- **The far walk is a test, not a GUI session**, for the reason above. It
  uses exactly the calls `RemotePanes` makes, over a real ssh link.
- No disagreement with the plan's earlier sections was found.

## sp-paths-fix: the pane tests build project paths through shelbi-state

The umbrella PR's arch-ci failed one guard,
`shelbi-state`'s `project_paths::scan::no_new_callsite_hand_builds_a_per_project_shelbi_path`,
on two test call sites that wrote `.join("projects")` by hand.

### What landed

- `crates/shelbi-tui/src/shell/tests/panes.rs`: the fake env's
  `layout_path` returns `store::path_for(&ProjectKey::local(project))`, the
  same helper the TUI's real `PaneEnv` uses, so the test reads and writes
  the file production does. The rig's `layout_file()` asks the env for it
  rather than building `projects/proj/panes.json` itself.
- `crates/shelbi-cli/tests/relay_panes.rs`: the far root's project
  directory and its `demo.yaml` / `demo/` fixtures go through
  `shelbi_state::projects_dir_in(&root)`. That test hands its root to a
  child `shelbi` rather than setting `SHELBI_HOME` in-process, which is the
  case `projects_dir_in` exists for.

### Decisions

- No allowlist entry: both sites route through the helpers. The two
  `.join("projects/…")` siblings the guard's pattern doesn't match (the
  rig's `layout_file()` and the relay fixture's `demo.yaml` / `demo`) moved
  too, so neither file hand-builds the layout.
- `store::path_for` resolves `SHELBI_HOME` at call time. The rig sets it to
  its own throwaway home and holds the env lock for its whole life, so the
  path is the rig's home, as before.

## ctrl-hjkl-panes

Ctrl+H, J, K and L move focus between panes in both apps, the sidebar the
leftmost place. The decision is shared, `shelbi_app::panes::focus_keys::step`:

- **Ctrl+H**: the pane on the left (`Layout::neighbour`, the most recently
  focused when several touch), else the sidebar's column. **Ctrl+L**: the
  pane on the right, else focus stays; from the column, the pane that last
  had focus. The TUI's redraw on Ctrl+L is unchanged.
- **Ctrl+J / Ctrl+K** (new global actions `focus_below` / `focus_above`) are
  taken only while the focused pane has a pane above or below it, then even
  at the end of the stack. Otherwise, and from the sidebar, they go on to
  what has focus. On the desktop a text field (the `Input`, `DocEditor`,
  `DocFind` and `DocLinkPrompt` key contexts) keeps them.
- **Review and workspace**: moving into the main pane gives its content the
  keys; when nothing there is live, Ctrl+L carries on to the pane beside it.
  The desktop review and workspace views gained `focus_content` (Tab from
  the panel uses it too), so desktop Ctrl+L now leaves the panel for the
  content as the TUI's did.
- **Documentation** (`docs-ctrl-l`): its column is Search, the tree and a name
  being edited, by who has the keyboard, not by the pane the layout has
  focused. A click in the column over a focused shell leaves the shell the
  pane Ctrl+L goes to, and what closes over the window gives the keyboard back
  to the column (`ShelbiWindow::docs_column_over`).
- **keys.yaml**: the two new defaults *yield*. A chord `keys.yaml` binds to
  another action, in any mode, is dropped from them unless `keys.yaml` names
  them too, so an existing file loads with no new collision or shadow.
- **Linux desktop**: a terminal keeps every plain Ctrl key, so over a
  terminal these four are the program's there; Ctrl+Shift+H stands in for
  Ctrl+H and now steps left through the panes first.
- **Raw-mode terminals send Ctrl+J as LF** (crossterm reads it as Ctrl+J,
  Enter is CR), so the Keybindings page no longer says Ctrl+J arrives as
  Enter. Backspace (and a legacy terminal's Ctrl+H) never moves focus.

## shell-tab-focus-keys

Ctrl+H, J, K and L in a shell tab, which has no sidebar. The window used to
stop at the pane chords there, so the four keys always reached the shell.

- **The rule is still `focus_keys::step`'s**, which reads it off the layout
  (`TabKind::Shell`): Ctrl+H and Ctrl+L are Shelbi's only while the focused
  pane has a pane to its left or right (`beside`, as `stacked` is for Ctrl+J
  and Ctrl+K), then even at the edge. Otherwise the key is the shell's.
- **Only the focus actions open up.** `on_key_down` runs them for a shell tab
  and then stops: Zen, Switch Provider and the sidebar's keys stay off.
- **Linux**: Ctrl+Shift+H steps left through a shell tab's panes, and is the
  shell's where nothing is beside the pane.
- The TUI has no tab without a project, so nothing changed there.

## workspace-shell-pane

Shell on a workspace's page (the idle page's button, the panel's row, its key)
opens a login shell in the worktree in a pane on the right, in place of the
Workspace view's own agent-and-shell split. `ShelbiWindow::open_workspace_shell`
(`app_panes.rs`) is the one path, and the split itself is Split Right's
(`split`, `finish_split`, `run_waiting_split`), with the shell loaded instead
of the load menu opened.

- **What the pane is.** `LaunchKind::WorkspaceShell { workspace, machine }`,
  saved in `panes.json` as `workspace_shell`. The kind is how Shell knows its
  own pane, and `machine` is set only when the workspace isn't on the tab's
  machine. A shell the user split off by hand is not it.
- **Shell again** focuses it. One that ended, or can't be attached to, starts
  afresh in the same pane.
- **Where it runs.** `WorkspacePlace::of` reads the project's config; a remote
  tab asks its machine. There is no default: a workspace that can't be placed
  is a toast ("Couldn't open a shell: …") and no pane.

| Tab | Workspace on | The shell |
|---|---|---|
| This Mac | this Mac | spawned here, as any pane |
| This Mac | another machine | started over SSH with `shelbi session new` and attached through that machine's relay (`shelbi_orchestrator::machine_panes::MachinePane`) |
| A remote | that remote | started by its relay's `pane` service, as any far pane |
| A remote | another machine of that project | `PaneRequest::On { machine, … }` to the remote, which does the second row; attached through its `session` service (`SessionTarget::MachinePane`) |

- **A machine out of reach**: the pane says "Reconnecting to …" with the reason
  and starts its shell when the machine answers. A remote Shelbi too old for
  `On` is refused with "Shelbi on devbox is too old to open a shell on gpu-box:
  update it on devbox."
- **Closed out of reach**: `FarEnd::on` names the machine, and the end is owed
  as other far ends are. This Mac's own are listed under an empty host and
  tried every round without a connected machine (`FarEnd::from_here`).
- **A split from a shell on another machine** starts on the tab's machine in
  the project's folder: its own folder isn't there.
- **Too many panes, or no room**: Split Right's messages; the focus stays.
- **Files** dropped on a shell two machines away are copied there through the
  tab's machine (`remote-drop-access`).

Tests: `app_workspace_shell_tests.rs` (every row of the task, over fakes and,
for the last two rows, over real relays), `a_workspaces_shell_pane_runs_on_its_own_machine`
(`crates/shelbi-orchestrator/tests/remote_sessions.rs`), and the model's in
`shelbi_app::panes`. Pictures: `panes-workspace-idle` and
`panes-workspace-shell` (`SHELBI_VISUAL_ONLY=panes`).

## pane-header-drag

A pane is rearranged by dragging its header over another pane, in a page or a
shell tab, on this machine or another.

| Over another pane's | Dropping |
|---|---|
| Left, right, top or bottom quarter | puts the pane on that side, taking half |
| Middle | swaps the two |
| Its own place, or outside the panes | changes nothing |

- **The layout decides.** `Layout::land(id, onto, Place, area, metrics)` does
  the move and `Layout::landing(id, x, y, area, metrics)`
  (`shelbi_app::panes::landing`) says where a pointer asks for, by trying it.
  What is lit is what a drop does: a side without room, or where the pane
  already is, is neither. Beside a pane, the moved one leaves its place as a
  closed one does (its split collapses) and takes half of the target's; a swap
  leaves the shares with the places. It takes the focus. The main pane moves
  too, and still isn't closed.
- **Between two panes** the nearer one is offered, so the light doesn't go out
  over a gap. In a corner the nearer edge wins.
- **What starts one** (`desktop/src/panes/drag.rs`, `app_pane_drag.rs`): a
  press on the header's empty area, icon, name or a note, then 5pt of travel.
  A control never does. `PaneHeader::left`, `right` and `middle` are for
  controls and `left_note` and `right_note` for text, so a view says which it
  adds. An agent's name is a button and starts one too; letting go of it after
  a drag is no click. gpui's own drags start after 2pt, so this isn't one.
- **While it lasts** the layout stays as it was. The pane is at 40%, a chip
  with its icon and name follows the pointer, and the place it would take is
  the accent at 20%, going from place to place on the app's slide (at once
  under Reduce Motion). A layer over the window keeps the mouse and the wheel
  from every program, and `ResizeHold` keeps the terminals' sizes; each is told
  its new one once, after the drop.
- **What cancels it**: Esc (ahead of key bindings, so in a text field too), the
  window losing focus, another tab or page, a dialog or the palette, the split
  area changing size, a zoom, the pane closing or its program ending, and a
  release the window never heard.
- One pane showing (alone, zoomed, or squeezed) doesn't drag. Panes stay in
  their page. The keyboard has Swap Pane, and the TUI is as it was.

Tests: `app_pane_drag_tests.rs`, `a_shell_tabs_panes_are_dragged_by_their_headers`,
`remote_panes_reconnect_with_their_machine`,
`dragging_the_name_moves_the_pane_and_opens_nothing`, and the model's in
`shelbi_app::panes::{layout, landing}`. Pictures: `drag-*`
(`SHELBI_VISUAL_ONLY=pane-drag`).
