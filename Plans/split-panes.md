# Split panes

## Summary

A tab can be split into panes, the way tmux, iTerm, Ghostty and Zellij split a window: **Split Right** puts a new pane beside the focused one, **Split Down** puts it below. Both apps get it in the same batch, over one shared layout model in `shelbi-app`: the desktop app (gpui) and the terminal TUI (ratatui).

Every new pane is its own daemon session. After a split, the command palette opens a **load menu** for the new pane: **Shell**, **Editor**, **Runner ›** (the coding CLIs) and **Agent ›** (the project's Shelbi agents). Whatever is picked starts in the focused pane's current directory. Panes can be focused, resized, swapped, zoomed and equalized from the palette, from keys, and with the mouse. Every page's layout is saved. After Shelbi quits and reopens (or the hub restarts), each pane reattaches to its session if it is still running. A pane whose session is gone says so and offers **Relaunch**.

A project tab's existing content (the orchestrator chat, the board, a workspace, a review, docs, settings) stays where it is. It becomes one special pane in the tree, the **main pane**, so navigation keeps working. Splits add terminal panes beside it, on the page they were opened on: each item of the sidebar has a layout of its own (2.1).

This plan is the audit, the model, the decision for each edge case, and the subtasks. Nothing in it is built yet.

## User decisions (2026-12-12, settled)

From the task, plus one change John made after dispatch:

- **Surface: both apps in this batch.** The desktop app and the TUI share one split model and run the same commands.
- **The load menu has two top-level submenus, Runner and Agent** (John, after dispatch; this replaces the task's "both kinds, grouped" Agent submenu). The menu is: **Shell**, **Editor**, **Runner ›** (the coding CLIs Shelbi knows: Claude Code, Codex, OpenCode, Grok, Antigravity, Pi, and any generic runner the project configures) and **Agent ›** (the project's Shelbi agents: developer, review, qa and custom agents, launched with their instructions). They are separate choices, not two sections of one submenu.
- **Persistence: restore live sessions.** Every pane is a daemon session, as a tab is today. After quitting and reopening Shelbi, or after a hub restart, a tab's split layout and pane sizes come back and each pane reattaches to its running session. A pane whose session is gone says so and offers to relaunch it. It never just disappears.
- **Splits belong to the page, not the tab** (2026-12-24). A split opened in the Orchestrator shows only there; Issues, Changelog, each workspace and each review have their own layout. This replaced the "one layout per tab" rule. 2.1, 2.4 and 7.2 say how it works. Issue: `splits-per-page`.

## 1. Audit: how tabs, sessions and panes work today

### 1.1 Sessions (`crates/shelbi-session`, `shelbi-client`, `shelbi-proto`)

- **Identity.** A session is one detached `shelbi __session` process: one PTY and one headless emulator. It lives in `~/.shelbi/sessions/<16-hex id>/`, which holds `sock`, `lock`, `meta.json`, `exit.json`, `final.txt` and `raw.log` (`shelbi-session/src/layout.rs:1-85`). The id is a hash of name, pid and time (`layout.rs:111-127`), so the readable name is only in `meta.json`.
  - There is no registry. `shelbi_client::list` scans the directory (`discovery.rs:249-274`), and `choose_session` picks the newest live session with a name (`discovery.rs:406-449`).
  - Today's name schemes: `<p>/orch`, `<p>/ws/<ws>`, `<p>/review/<slot>/<role>`, `<p>/ws/<ws>/{editor,diff,shell}` (`shelbi-app/src/session/mod.rs:178-187`), `<p>/job/<id>` (`shelbi-state/src/awareness.rs:513`), and `/shell/<client-pid>-<n>` for desktop shell tabs (`shelbi-app/src/launch/shell.rs:208`).
- **Meta** (`meta.rs:13-40`) holds `{id, name, argv, cwd, task, launched_at, protocol_version, pid}`. `cwd` is the directory the session was spawned in. Nothing tracks the live directory: there is no OSC 7 handling (vte 0.15 doesn't dispatch it) and no lookup of the child's cwd. The child pid is known inside the session (`session.rs:513-519`) but never exposed.
- **Spawn.** `SpawnSpec { name, cwd, cols, rows, task, raw_output_log, child_argv }` (`spawn.rs:40-57`) has **no env field**. The launcher's env is cleared, and the child gets the scrubbed login env plus `TERM`/`TERM_PROGRAM` (`spawn.rs:118-127`, `session.rs:498-503`). A per-pane variable can only get in through argv today (`sh -lc "export …; exec …"`).
  - Desktop shell tabs spawn **directly from the client** (`ShellConnector`, `launch/shell.rs:214-324`), with no daemon. Workspace editor, diff and shell sessions are ensured **through the hub** (`WorkspaceSessionOp::EnsureShell`, `shelbi-proto/src/control.rs:378-394`, `workspace_session.rs:306-348`).
- **Lifetime.** Sessions are `setsid`-detached and outlive both their clients and the hub daemon (`daemon/lifecycle.rs:224-228`). When the child exits, the session writes `final.txt` (screen plus 1000 lines), `exit.json` and `Exited{code,signal}`, then **exits**. There is no lingering "exited" session to reattach to (`session.rs:569-603`). Dead directories are pruned every 60s, keeping the newest two per name (`poller.rs:5254-5287`).
- **Quit.** Quit Project ends every local session named `<p>` or `<p>/…` (`quit.rs:124`). Quit Shelbi ends every local session. Both skip job sessions (`quit.rs:419-421`). The signal is SIGTERM to the process group, except SIGHUP for `is_user_shell_session` (`quit.rs:681-695`). Interactive shells ignore SIGTERM, so a `/shell/…` session probably survives Quit Shelbi (inferred, not tested; fixed in `sp-pane-sessions`).
- **Resize.** Each client sends its own size. The PTY follows the client that last typed or claimed (`Sizing`, `session.rs:152-167, 287-314`), and other viewers clip or letterbox. There is a 20ms debounce in the session (`session.rs:57`) and 60ms on the desktop (`elements/terminal/mod.rs:131`). Known gap: `forget_client` doesn't re-target to a remaining viewer (Research ▸ sessions-panes, "PTY size arbitration").
- **Multiple clients per session** already work: output is broadcast, input is serialized (`transport.rs:227-340`).
- **Events**: title, bell, resized, resync, exited (`emulator.rs:39-94`, `session.rs:766-772`). Additive protocol features are capability strings plus ext frames (`capability.rs:47-92`; ext types `0x80..0x8b`, next free `0x8c`). No `PROTOCOL_VERSION` bump is needed. The control protocol is `CONTROL_PROTOCOL_VERSION = 13` and must match exactly (`control.rs:99`).
- **Remote.** One `ssh <host> shelbi relay` per machine. `ListSessions` plus `Open{short_id}` bridge raw session frames, and the `session` service takes a closed `SessionTarget` enum (`relay.rs:172-252`). An unknown kind decodes as `Unknown` and gets an `OpenError`.

### 1.2 The desktop app (`desktop/`)

- **A tab is one project, one shell, or the New tab** (`project_tabs.rs:49-94`). `ShelbiWindow` holds **one project's views at a time** as single `Option<Entity>` fields: `chat`, `workspace`, `review`, `issues`, `docs` (`app.rs:1509-1798`).
  - A tab switch runs `remember_view_state` and `teardown_project` (`app.rs:3189-3291, 3564`). Teardown `hide()`s the chat, workspace and review views (each detaches its session) and drops them. Only `shells: HashMap<tab id, ShellTab>` survives a switch (`app.rs:1562`).
- **The main area** is `render_main` (`app.rs:7991-8151`), picked from `Route` and `client.view()` (`shelbi-app/src/nav.rs:26`). Notice bands, the floating task pane (`detail_over`) and the toast draw over it. On a shell tab, the shell's `SessionView` fills everything under the tab bar (`app.rs:8777-8789`).
- **Up to three terminals already show at once**: the workspace view's content plus its user shell, in a two-pane horizontal split (`views/workspace.rs:248, 261, 1403`; `workspace_layout.rs`), plus the floating task pane's session.
- **`SessionView`** (`views/session_view.rs`, 2341 lines) is the reusable terminal. It has one `Slot` machine (Empty, Connecting, Live, Idle, Failed, AwaitingRestart, GaveUp, Reconnecting), its own connector, its own size from its own bounds (`elements/terminal/element.rs:152-199`), and its own find bar, selection and copy. It draws a hollow cursor when unfocused. `hide()` detaches (`:586`). Insets are 16/12 (`:1009-1019`).
- **Focus and key routing is hard-coded to known session holders.** `chat_focused` (`app.rs:5580-5597`) lists chat, workspace, review, the task pane session and the shown shell. `takes_from_terminal` (`app.rs:8207-8224`) is the list of chords the window takes from a focused terminal. `focus_main_view` (`:5844`) and `keep_shell_keys` (`:3388`) pick the view to refocus. The workspace view can't remember that its shell had focus (`WsFocus`, `workspace.rs:100, 487-499`).
- **Dividers.** `workspace_layout.rs` (`Split{ratio}`, `DIVIDER_W` 5, `MIN_PANE_W` 240, `render_split`) handles two horizontal panes only. `pane_split.rs` handles a vertical split. `floating_pane.rs` has `resize_probe` (window-wide pointer tracking). `ResizeHold` (`elements/terminal/mod.rs:137-164`) holds PTY resizes while a layout moves.
- **Persistence.** `desktop-windows.json` stores `WindowState { frame, display, sidebar…, task_pane_width, tabs: Vec<ProjectKey> }` per slot, and `desktop-view.json` stores per-project `ProjectViewState` (`window_state.rs:106-346`). Neither has a version field. `load()` is `from_slice(..).unwrap_or_default()` (`:211`), so **one bad field resets every window**. Shell tabs are never saved (`project_tabs.rs:39-43`), and ⌘Q ends them with SIGHUP (`app.rs:1886-1899`).
- **Tear-off** moves the tab id, `ProjectViewState` and the host link. The target window rebuilds its views and reattaches by session name (`app_tab_tearoff.rs`). Shell tabs never move.
- **Theme.** `focus_ring`, `focus_glow`, `divider`, `divider_strong` and the `focus_shadow` / `focus_bands` styles exist (`theme/palette.rs:395-415`, `style.rs:1177-1441`). There is no token for an inactive or focused pane.
- **Commands.** `dispatch_command` (`commands.rs:105-209`) and `sends_to_daemon` are exhaustive. `run` → `HostCall` → `perform` (`app.rs:4187-4235`). There is no notion of a focused pane: commands act on window state. `app_smoke.rs:283` hard-asserts 40 registry commands (41 after `ms-command`).

### 1.3 The TUI (`crates/shelbi-tui`)

- **No tabs.** The screen is the left column (sidebar, review or workspace panel, docs tree, or settings sidebar), a one-cell divider, and **one main rect**. `ShellLayout { full, banner, area, sidebar, main, content }` is built from one size read per frame (`shell/mod.rs:7797-7849`, the #2738 fix). If `frame.area()` differs inside the draw closure, the layout is redone and then applied (`:7444-7449, 7702`).
- **`MainView { Session, Native(View), Review(String), Workspace(String) }`** (`mod.rs:1062-1070`) is exclusive. At most one `TerminalPane` paints per frame. The review and workspace interfaces own a second `SessionManager` each (`review.rs:114`, `workspace.rs:82`).
- **One slot per `SessionManager`** (`shell/session.rs:56-123`): `show`, `poll`, `pump_output`, `resize`, `claim_size`. Per-session passes are hard-wired to `self.sessions` or the review and workspace content: the pump loop (`mod.rs:767-801`), paste (`:3131`), focus events (`:7184`), copy, and the search prompt (one `search_input`, `:1628`).
- **Size**: `ShellLayout::apply` resizes every manager to the one main rect, guarded by one `reported_main: Option<Size>` (`mod.rs:1626, 7828-7844`).
- **Focus** is `Focus { Sidebar, Main }` (`nav.rs:98`). Review and workspace add Panel/Content (`review.rs:64`). Ctrl+H and Ctrl+L mean left and right.
- **Keys** (`handle_key`, `mod.rs:3314-3375`): the palette opener (Ctrl+P, plus Ctrl+Space hard-wired), Ctrl+H, Ctrl+L, Alt+S, copy, and the scrollback keys are taken. Everything else goes to the session. There is **no prefix or leader key**. `KeyChord.leader` exists only for the diff view's two-key bindings.
  - **Every Alt chord except Alt+Z and Alt+S is unbound** and passes through to the program today (`actions.rs:461-606`).
  - `chord_from_event` doesn't normalize shifted punctuation (`keymap.rs:20-60`; `loader.rs:132-150`), so `alt-|` is unreliable. Ctrl+H arrives as Backspace without the kitty protocol.
- **Nesting.** `$TMUX` and `$STY` are detected (`caps.rs:40-102`), but only for the `extended-keys` notice. A tmux prefix never reaches Shelbi.
- **Mouse** (`mod.rs:6790-7182`): a left-down focuses main. Coordinates are relative to `main_rect`. Selection uses `shelbi-term`'s gesture rules. Events outside `main_rect` are dropped.
- **The palette** (`shelbi-app/src/overlay/palette.rs:96-125`) has a Commands column, a Projects column and a filter. **It has no submenu or second-step mechanism.** Follow-ups are separate overlays (`overlays.rs:85-143`).
- **Open Shell** is a desktop command. The TUI's arm only prints a status line (`mod.rs:5255`).

### 1.4 What a split needs that doesn't exist

| Needed | Missing today | Where it gets built |
|---|---|---|
| A layout tree per tab | Nothing: one main area per tab or screen | `shelbi_app::panes` (`sp-layout`) |
| A session per pane, found again after a restart | Stable names exist only for daemon-owned roles; shell tabs use pid names | `<p>/pane/<id>`, `SessionRef::Pane` (`sp-pane-sessions`) |
| A per-pane env (`SHELBI_PANE`, agent env) | `SpawnSpec` has no env | `SpawnSpec.env` (`sp-pane-sessions`) |
| The focused pane's live directory | Only the spawn cwd is known | Session `cwd` capability (`sp-session-cwd`) |
| A palette submenu | No second step in the palette | Palette menus (`sp-palette-menus`) |
| N terminals in one tab, owned across tab switches | Single `Option<Entity>` views torn down per switch (desktop); one manager per role (TUI) | `PaneSet` (desktop), `PaneHost` (TUI) |
| Focus, keys, paste and search that follow the focused pane | Hard-coded holder lists; binary focus | Both UI subtasks |
| A divider tree with both directions | Two-pane horizontal `render_split` | `sp-desktop-panes` (recursive), `sp-tui-split` |
| Restorable layout state | Shell tabs never saved; window state resets on a bad field | `panes.json` per project (`sp-layout` types, UI restore subtasks) |
| Remote panes | `SessionTarget` is closed; no far-side spawn for a client | Relay `pane` service (`sp-relay-panes`) |

## 2. Model

### 2.1 The layout tree (`crates/shelbi-app/src/panes/`, toolkit-free)

```rust
pub struct PaneId(String);              // 8 chars of lowercase base32, random; unique among live names

pub enum Axis { Row, Column }           // Row: side by side (Split Right). Column: stacked (Split Down)

pub enum Node {
    Leaf(PaneId),
    Split { axis: Axis, children: Vec<Child> },   // n-ary, as tmux and iTerm: a same-axis split adds a sibling
}
pub struct Child { node: Node, weight: f32 }       // weights > 0; a share of the parent's length

pub struct Layout {
    root: Node,
    panes: BTreeMap<PaneId, Pane>,
    focused: PaneId,
    zoomed: Option<PaneId>,
    recent: Vec<PaneId>,                 // most recently focused first: where focus goes when a pane closes
}

pub struct Pane { content: PaneContent }
pub enum PaneContent {
    Main,                                // the page's own view (chat, board, workspace, review, docs)
    Choosing { dir: PathBuf },           // split, load menu not yet answered
    Session(PaneLaunch),
}
pub struct PaneLaunch { kind: LaunchKind, dir: PathBuf }
pub enum LaunchKind { Shell, Editor, Runner(RunnerKey), Agent(String) }
```

- **Invariants**, checked by `Layout::check()` in tests and `debug_assert!`ed after every operation:
  - The tree is normalized: no split with one child, and no split whose child has the same axis (that child is flattened into the parent).
  - Every leaf is in `panes`, and every pane is a leaf.
  - A **project tab has exactly one `Main` pane**. A **shell tab has none**.
  - `focused` and `zoomed` are leaves. Panes are capped at `MAX_PANES` = 16 per layout: per page of a project tab, or per shell tab.
- **A project tab has a layout per page** (`shelbi_app::panes::Page`, `splits-per-page`): the Orchestrator, Issues, Documentation, Changelog, Activity, Machines, Jobs and Reminders have one each, every workspace has its own, and so does every review or result issue. A shell tab has one layout. **Settings has none**: it shows no splits and can't be split.
  - Moving around inside a page (another document, an open issue, a changelog entry) keeps its layout.
  - A page's layout has one pane until its first split. Pane ids are unique across a tab's pages, since the session's name is made from them (2.2).
  - The pane commands, Close (⌘W), zoom, Relaunch All and the limit of 16 act on the shown page's layout.
- **The main pane can't be closed.** The other panes can, and closing the last of them puts the tab back to today's single main area. To give a terminal the whole tab, zoom it.
- **Operations** (pure, each returns an outcome the UI renders; all unit-tested):
  - `split(dir: SplitDir, area, metrics) -> Result<PaneId, SplitRefused>`. Right is a `Row`, Down is a `Column`. The new pane goes after the focused one, splitting the focused pane's share in half. It starts as `Choosing` and takes focus.
    - The split is refused when either half would fall below the minimum size (2.3), or at `MAX_PANES`.
  - `close(id) -> Closed { focus: PaneId }`: siblings share the space by weight, and focus goes to the most recent pane still open.
  - `focus(Direction)`: the geometric neighbor whose edge touches the focused pane, preferring the most recently focused when several touch (tmux's rule). `focus_next()` / `focus_previous()` go in reading order.
  - `resize(Direction, Step)`: moves the nearest ancestor divider on that axis, toward the direction. The step is 2 cells in the TUI and 5% of the parent on the desktop. It clamps at the minimums.
  - `swap(Direction)`: exchanges the focused pane with its neighbor, contents and focus included. Weights stay with the positions.
  - `land(id, onto, Place, area, metrics)`: moves any pane beside another (`Place::Beside(Direction)`) or swaps the two (`Place::Swap`), the main pane included. Beside, it leaves its place as a closed pane does and takes half of the other's share. It keeps its id, content and session and takes the focus. It is refused, changing nothing, when every pane would be where it is or one would fall under its minimum. `landing(id, x, y, area, metrics)` says which of these a pointer over the panes asks for, and offers only what `land` would do (`pane-header-drag`).
  - `zoom()`: toggles `zoomed` on the focused pane. Any split or close un-zooms first. Focus moves keep the zoom on the newly focused pane, as tmux does with `-Z`.
  - `equalize()`: sets every weight to 1, recursively.
  - `drag(divider, pos)`: the mouse version of `resize`. `load(id, PaneLaunch)` turns a `Choosing` pane into a session pane.
- **The solver**, `solve(area, metrics) -> Solved { panes: Vec<(PaneId, Rect)>, dividers: Vec<Divider>, squeezed: bool }`:
  - It is generic over the unit. The desktop solves in points. The TUI solves in whole cells, using largest-remainder rounding so the rects tile the area exactly, with 1-cell dividers.
  - A zoomed layout solves to the zoomed pane only.
  - `Divider { path, axis, rect, grab }` is what both UIs hit-test and drag.

### 2.2 How panes map to daemon sessions

- **One session per session pane, named `<project>/pane/<id>`** in a project tab, and **`/pane/<id>`** in a desktop shell tab (no project, like `/shell/…` today).
  - The `pane` segment keeps these names out of `<p>/ws/` slot enumeration (`session_process_backend.rs:410-441`) and out of the orphan reaper.
  - A project prefix makes them the project's sessions: the watchdog counts them, and Quit Project ends them.
  - The name is stable, so any client can find the session again by name after a restart.
- **`SessionRef::Pane(PaneId)`**, with `discovery_name` giving `<p>/pane/<id>`. On the relay it is `SessionTarget::Pane { id }`.
- **Spawn is attach-or-spawn by name** (`PaneConnector`, generalized from `ShellConnector`):
  - Local panes are spawned **directly by the client**, as shell tabs are today. That needs no daemon and no control-protocol bump, and works in a projectless shell tab.
  - Ids are random per split, so two clients never ensure the same name. The check-then-spawn race the research found for workspace shells doesn't arise.
  - Remote panes are spawned **on the far machine by its relay** (`sp-relay-panes`).
- **`SpawnSpec.env: Vec<(String, String)>`** (new, passed as `--env K=V` to `__session` and to `shelbi session new`). It is applied after the login env is scrubbed. Every pane gets `SHELBI_PANE=<id>`, and `SHELBI_PROJECT=<p>` when it has a project. Agent panes get more (section 4.5).
- **`Meta.pane: Option<PaneMeta { kind, dir }>`** (`serde(default)`) records what the pane launched, so a relaunch and `shelbi session ls` can name it.
- **A session appears in at most one pane per client.** Two panes on one session would fight over its size (1.1). Asking for a session that is already shown (a future "attach running pane") focuses the pane that has it.

### 2.3 Sizes and minimums

| | Desktop | TUI |
|---|---|---|
| Divider | 1pt line in a 5pt grab area (`DIVIDER_W`) | 1 cell (`│` `─`, with `┼`, `├` and similar at junctions) |
| Session pane minimum | 20 columns × 5 rows of the current font, plus insets | 20 × 4 cells |
| Main pane minimum | 360 × 200pt (the board and chat stay usable) | 40 × 8 cells |
| Pane insets | 8 / 6pt in a split tab (16 / 12 with one pane, as today) | none |

### 2.4 Persistence: `panes.json`

- **One file per project, `<ProjectKey::state_dir()>/panes.json`**: under `~/.shelbi/projects/<p>/` for a local project and `~/.shelbi/remote/<host>/<p>/` for a remote one (`shelbi-app/src/source.rs:127`). Each client has its own section:

  ```json
  { "version": 1,
    "desktop": { "root": …, "panes": { "k3v9q2xa": { "kind": "shell", "dir": "/Users/j/src/api" }, … },
                 "focused": "k3v9q2xa", "zoomed": null },
    "desktop_pages": { "issues": { "root": … }, "workspace:alpha": { … }, "review:fix-login": { … } },
    "tui": { … }, "tui_pages": { … } }
  ```

- **Its own file, not `desktop-view.json`**, because a bad field in the window files resets every window (1.2). A bad `panes.json` falls back to one pane for that project and nothing else.
  - It has a `version`, and the writer is atomic (temp file plus rename).
  - Writes are debounced 500ms after a layout change, plus one write on quit.
- **A layout per page, per client** (`splits-per-page`). The Orchestrator's stays in the client's old section (`desktop`, `tui`), and every other page's is in `desktop_pages` or `tui_pages` by the page's key. So a file from before pages opens with its one layout on the Orchestrator, and an older Shelbi reading a new file sees the Orchestrator's layout and leaves the rest alone. A page back to one pane is dropped from the file.
- **One set of layouts per client per project.** A project is in one tab at a time in the desktop app (a project tabbed in one window isn't added to another, `project_tabs.rs:265-289`). The TUI shows one project at a time. So a project key is enough.
  - Tear-off and Move to Window need nothing extra: the target window reads the same section and reattaches by stable name.
- **Desktop shell tabs** are not projects. They are saved in `desktop-windows.json` as `WindowState.shell_tabs: Vec<SavedShellTab { index: usize, layout: SavedLayout }>` (`serde(default)`, so older builds ignore it).
  - **Behaviour change: shell tabs now come back after ⌘Q**, because their sessions are panes. A shell tab is a tab whose layout has no main pane.
  - **Shell tabs on another machine** (`remote-shells`, 2026-12-23) are in `WindowState.far_shell_tabs`, each naming its machine. They are apart so an older build, which would open them on this Mac, ignores them; it drops them on its next save.
- **Migration**: none is needed. A project with no `panes.json` is a tree of one main pane, which is today. A shell tab from an older build was never saved, so there is nothing to carry. Its old `/shell/<pid>-<n>` session ends at that build's quit as it always did.
- **What isn't saved**: `Choosing` panes are saved as `Choosing` and show the load menu again when restored. Scrollback lives in the session, and replays on attach.

### 2.5 Restore

When a project tab first shows in a window (at launch, on tear-off), every page's layout is read and each of its session panes is looked for, so work on the whole tab covers them all. Only the shown page's panes attach. The others attach when their page shows. Each session pane runs the attach-or-spawn **attach half only**:

| Session state | Pane shows |
|---|---|
| Live | Attaches with replay, exactly as a shell tab does today |
| Gone, last `exit.json` code 0, and the pane is a Shell | Closes quietly: the shell was exited while no client was watching (`exit`, Ctrl+D) |
| Gone, any other exit or no record | **Ended card**: what it was (`Shell in ~/src/api`, `Claude Code in ~/src/api`, `developer agent`), how it ended (`exited 1`, `ended when the project was quit`, `not found`), the last lines from `final.txt` if any, and **Relaunch**, **Close Pane** |
| Several gone at once (after Quit Project or Quit Shelbi) | The same cards, plus one band over the tab: "3 panes ended when the project was quit. **Relaunch All**" |
| Still connecting after `retry_connect`'s 15s | "Can't attach to this pane's session" with **Try Again**, **Relaunch**, **Close Pane** |

**Relaunch** re-resolves the launch now (the current editor setting, the agent's current runner) in the pane's saved `dir`, and spawns under the **same name**. Nothing relaunches by itself: a crash-looping agent shouldn't loop.
**Exception, a shell tab's shells (`restore-session`, 2026-12-18).** A desktop shell tab's Shell pane whose session is gone, however it ended (a reboot, Quit Shelbi), starts a fresh shell under the same name instead of showing a card, so the tab comes back as it was left. It starts in the directory its shell was last in: the window asks each shell-tab pane's session for its live `cwd` (section 4.6) every 5s and once at quit, and saves it per pane with the tab (`WindowState::shell_tabs[].cwds`). When that directory is gone it falls back to the pane's saved `dir`, then to home. A shell tab on another machine does the same there (`remote-shells`): it waits for its machine, then the far side picks the folder. While the machine can't be reached nothing is assumed gone, and nothing starts here instead. A live session still only reattaches, and a session that won't attach keeps its can't-attach card. Editors, runners and agents in a shell tab, and every pane of a project tab, keep the rules above: a shell tab has nothing else to show, so its cards would only stand between the user and a shell, while an agent that relaunched by itself could loop.
A desktop setting turns all of this off: Settings ▸ General ▸ Startup ▸ **Restore previous session on launch** (`desktop.restore_session`, on by default). When it is off, a launch opens one window on the launch project and neither restores nor writes the window session, and quitting ends that run's shell tabs, since nothing would reattach them (`restore-session`, 2026-12-18).

### 2.6 What quitting does to panes

| Action | Pane sessions |
|---|---|
| Going to another page or tab | Keep running: the panes detach, and attach again when their page shows |
| Desktop ⌘Q, Detach, closing the TUI, `shelbi detach` | Keep running (**change**: ⌘Q used to SIGHUP shell tabs) |
| Hub daemon restart | Keep running and stay attached (clients talk to session sockets directly; remote panes ride the relay's reconnect) |
| Close Pane | That session ends (SIGHUP to its process group) |
| Closing a shell tab | Its panes' sessions end (as today) |
| Closing a pane or shell tab whose machine can't be reached (`remote-shells`) | The session runs on there, a toast says so, and Shelbi ends it the next time it connects to that machine (`desktop-far-ends.json`) |
| Quit Project (the tab's ×, File ▸ Close Project) | Ended with the project's other sessions; **SIGHUP** for pane sessions (`is_pane_session` joins `is_user_shell_session` in `quit.rs:681-695`; the `/shell/` gap is fixed too). The layout stays; reopening shows the cards and Relaunch All |
| Quit Shelbi | Same, for every project; projectless `/pane/…` sessions too |

## 3. Commands and keys

### 3.1 Commands

One registry variant, `CommandKind::Pane(PaneCommand)`, maps to one `Effect::Pane(PaneCommand)`. Each client's exhaustive match has one arm that hands the command to its pane host, and the host calls the shared `Layout` operation. That way the per-client surface is small, and the semantics live once in `shelbi-app`. `PaneCommand` itself is matched exhaustively in `shelbi-app`, with no wildcard.

| Command (palette title) | Registry id | Listed when |
|---|---|---|
| Split Right | `pane:split-right` | the tab can split (a project tab or shell tab; not the New tab, the chooser or a machine screen) |
| Split Down | `pane:split-down` | same |
| Close Pane | `pane:close` | the focused pane is a session pane |
| Focus Pane Left / Right / Up / Down | `pane:focus-{left,right,up,down}` | the tab has two or more panes |
| Focus Next Pane / Previous Pane | `pane:focus-{next,previous}` | same |
| Resize Pane Left / Right / Up / Down | `pane:resize-{…}` | same; `hidden_until_query` |
| Swap Pane Left / Right / Up / Down | `pane:swap-{…}` | same; `hidden_until_query` |
| Zoom Pane (Unzoom Pane when zoomed) | `pane:zoom` | same |
| Equalize Panes | `pane:equalize` | same |

`CommandModel` gains `panes: Option<PaneModel { can_split, count, focused_is_session, zoomed }>`. `None` means the client shows something unsplittable. The palette's dynamic row "Open in Pane…" is left out on purpose: Close Pane plus a split covers it (open question 12).

### 3.2 Default keys

Checked against: `FIXED_SHORTCUTS` and `RESERVED` (`menus/tree.rs:201-289`), `NAV_VIEW_CHORDS` and `nav_chord` (`keys.rs:379-492`), the doc editor's chords (`views/doc_editor/mod.rs:457-692, 1699-1703`), `keys.yaml` defaults (`shelbi-state/src/keymap/actions.rs:461-606`), the machine switcher's ⇧⌘M (`ms-command`), the Linux mapping (⌘ → Ctrl+Shift, `keys.rs:59-67`) and `LINUX_RESERVED`.

| Command | Desktop, macOS | Desktop, Linux | TUI |
|---|---|---|---|
| Split Right | ⌘\ | Ctrl+Shift+\ | Alt+\ |
| Split Down | ⇧⌘\ | Ctrl+Shift+Alt+\ | Alt+- |
| Close Pane | ⌘W while the tab is split and a session pane has focus | Ctrl+Shift+W, same rule | Alt+w |
| Focus Pane ← ↓ ↑ → | ⌥⌘← ⌥⌘↓ ⌥⌘↑ ⌥⌘→ | Ctrl+Alt+arrows | Alt+h / Alt+j / Alt+k / Alt+l |
| Focus Next / Previous Pane | ⌘] / ⌘[ | Ctrl+Shift+] / Ctrl+Shift+[ | Alt+o / Alt+Shift+O |
| Resize Pane ← ↓ ↑ → | ⌃⌘ arrows | Ctrl+Shift+Alt+arrows | Alt+Shift+arrows |
| Swap Pane ← ↓ ↑ → | ⇧⌥⌘ arrows | Alt+Shift+arrows | Alt+Shift+H / J / K / L |
| Zoom Pane | ⇧⌘↵ | Ctrl+Alt+↵ | Alt+m |
| Equalize Panes | ⌃⌘= | Ctrl+Alt+= | Alt+= |

**Why these, and what each was checked against:**

- **⌘D and ⇧⌘D**, iTerm's and Ghostty's split keys, are not the default: **⌘D is Documentation** (`NAV_VIEW_CHORDS`, one of the ⌘O/⌘I/⌘L/⌘D set the window takes even from a terminal). ⌘\ is VS Code's Split Editor, and is free. Shift picks the other direction, as in iTerm. Open question 1 asks whether to move Documentation and take ⌘D instead.
- **⌘W is overloaded on purpose.** It already closes the innermost thing first: the New tab, or a shell tab, before the window (`close_window`, `app.rs:3834-3854`). A split tab with a session pane focused closes that pane first. With the main pane focused, ⌘W keeps today's meaning. iTerm and Ghostty users expect ⌘W to close a split.
- **⌥⌘ arrows, ⌘[ ⌘], ⌃⌘ arrows, ⇧⌘↵ and ⌃⌘=** are iTerm's and Ghostty's own bindings, and all are free in the app.
  - ⌃⌘ arrows aren't macOS's: only ⌃ arrows are, for Spaces and Mission Control.
  - The doc editor owns ⌘[ and ⌘] (indent and outdent) and ⌘-arrows while it has focus, and keeps them. The pane chords are handled in the window's bubble phase, so a focused text editor claims them first, and in the capture phase only when a terminal has focus (`takes_from_terminal`).
  - The doc editor's ⌘-arrow arms don't check ⌥ or ⌃ today, so they would eat ⌥⌘←. `sp-desktop-panes` makes them match exact modifiers.
- **Linux can't use the ⌘ → Ctrl+Shift rule for shifted pairs.** ⌘\ and ⇧⌘\ would both become Ctrl+Shift+\, and ⇧⌘↵ would hit `is_submit`. So pane chords carry an **explicit Linux column**, which avoids `LINUX_RESERVED` and every Super chord (Hyprland's). Ctrl+Alt+arrows is Ghostty's Linux `goto_split`.
- **TUI: Alt chords, never a prefix.** Every Alt chord except Alt+Z and Alt+S is unbound today. Zellij uses this same scheme. All are unshifted or letter-shifted, since shifted punctuation isn't normalized (1.3).
  - **Alt+h/j/k/l, not Alt+arrows, for focus.** On macOS, Option+←/→ is how most people move by word in a shell, and the terminal sends it as Alt+arrows.
  - **Alt+Z stays Zen** (`zen_toggle`), so zoom is Alt+m.
  - **Alt+[ isn't usable**: it is ESC [, the CSI introducer.
  - **The cost**: each of these Alt chords no longer reaches the program in a TUI pane: readline's M-\, M--, M-=, M-o, M-w and M-m, and emacs's M-w and M-m. Settings ▸ Keybindings and `shelbi config keybindings` list them under a new **Panes** group, and every one can be rebound.
- **The desktop doesn't use the TUI's Alt chords.** Option+letter types characters on a Mac.

**Where they are defined.**
- **TUI**: a new `pane` context in the keymap: `PaneAction` in `actions.rs`, `Action::all`, `default_chords`, `key_name`, both description tables, and `CONTEXTS`. It is consulted globally, after the palette opener and before the session gets the key. `keys.yml` overrides apply as for every other action.
  - The defaults ship in the binary, not in a copied project file, so no config-upgrade sniffer is needed. A user's `keys.yml` that already binds one of these chords is reported by the loader's existing collision check.
- **Desktop**: app chords in a `PANE_CHORDS` table in `keys.rs`, next to `NAV_VIEW_CHORDS`, with mac and Linux columns. They are added to `takes_from_terminal`, and shown on menu items (section 3.3).
  - Making the desktop's pane chords rebindable through `keys.yaml` is a follow-up, the same as the nav chords today (open question 9).
**Ctrl+H, J, K and L also move between panes** (`ctrl-hjkl-panes`, asked for by John on 2026-12-16), in both apps, with the sidebar as the leftmost place. They sit beside the pane chords above, which keep working.

| Key | Action (`keys.yaml`, global) | Moves to |
|---|---|---|
| Ctrl+H | `focus_sidebar` | The pane on the left. With none, the sidebar (or a review's or workspace's panel). |
| Ctrl+L | `focus_main` | The pane on the right. With none, focus stays. From the sidebar, the pane that last had focus. The TUI still redraws. |
| Ctrl+J | `focus_below` (new) | The pane below. |
| Ctrl+K | `focus_above` (new) | The pane above. |

- **Ctrl+J and Ctrl+K are taken only while the focused pane has a pane above or below it**, and then even at the end of the stack (an extra Ctrl+J in the bottom pane never runs a shell's half-typed command). Otherwise they reach the program: Ctrl+J is a new line in Claude Code and Enter in a shell, Ctrl+K kills to the end of the line. From the sidebar they do what they did before. A desktop text field keeps them.
- **Review and workspace**: Ctrl+H walks the split panes, then the main pane's content, then the panel. Ctrl+L walks back.
- The decision is shared: `shelbi_app::panes::focus_keys::step`, over `Layout::neighbour` (the same neighbor as Focus Pane Left/Down/Up/Right, the most recently focused when several touch; a zoomed pane moves as the Alt and arrow chords do).
- **Existing `keys.yaml` files**: the two new defaults yield. A `ctrl-j` or `ctrl-k` the file binds to another action, in any mode, keeps its meaning, with no new collision or shadow warning.
- **Linux desktop**: a terminal keeps every plain Ctrl key, these four included. Ctrl+Shift+H, the stand-in for Ctrl+H, now steps left through the panes first.
- A raw-mode terminal sends Ctrl+J as LF, which crossterm reads as Ctrl+J (Enter is CR), so Ctrl+J works without the kitty protocol. Backspace, a legacy terminal's Ctrl+H, never moves focus.

### 3.3 Menus (desktop)

A **Window ▸ Panes** submenu holds Split Right, Split Down, Close Pane, Zoom Pane, Equalize Panes, then a separator, then the focus, resize and swap groups. Window is where iTerm and Ghostty users look, and today it holds only Minimize, Zoom and the window list; the machine switcher puts Switch Machine… in View, so the two don't meet. Each row's shortcut is its chord, and `place()` and `command_unavailable` get arms for it.

### 3.4 The TUI inside the user's own tmux

- **Shelbi never uses a prefix key**, so it can't clash with tmux's prefix (Ctrl+B, or Ctrl+A in many configs). The prefix and its table never reach Shelbi.
- **The real risk is tmux's root table.** Popular configs bind M-arrows, M-h/j/k/l or M-\ to `select-pane` or `split-window` with no prefix, and tmux takes those before Shelbi sees them.
  - At startup with `Nesting::Tmux`, the TUI runs `tmux list-keys -T root` once (off the UI thread, with a 1s deadline). It compares the output with the pane context's chords.
  - When some are taken, a one-time notice (the same mechanism as `KEYBOARD_NOTICE_TMUX`) says: "Your tmux takes Alt+h and Alt+l. Rebind Shelbi's pane keys in Settings ▸ Keybindings, or use the palette."
- **Alt chords through tmux** need `escape-time` low (tmux 3.5's default is 10ms) or `extended-keys on`. The existing notice already covers `extended-keys`.
- The palette always works, whatever tmux takes.

## 4. The load menu

### 4.1 The flow

1. **Split** (key, palette, menu, or the mouse on a pane's context menu). The new pane appears at once, as a `Choosing` pane: an empty pane with a dimmed placeholder, "Open a shell, editor, runner or agent". It takes focus.
2. **The palette opens on the load menu** for that pane. The title reads "New pane · `~/src/api`", naming the directory it will start in:

   ```
   Shell                          zsh
   Editor                         Neovim
   Runner                         ›
   Agent                          ›
   ```

3. **Return or a click** picks a row. A row with `›` opens its submenu, as do → or Tab. In a submenu, ← or Backspace on an empty query goes back one level. Typing filters the current level.
4. **The pane loads** what was picked, in the directory from 4.2, and keeps focus.

**Esc at the top level loads a Shell.** A click outside the palette does the same. Esc in a submenu goes back one level.

- Why a Shell and not closing the pane: the commonest reason to split is a shell, and ⌘\ then Esc should be as fast as tmux's prefix `%`. A split made by mistake is one Close Pane away (⌘W / Alt+w).
- A `Choosing` pane whose menu was dismissed some other way (a tab switch, or the window losing focus) stays `Choosing`. Its placeholder offers the menu again: Return or a click on the pane reopens it. The same happens when it is restored from `panes.json`.

**The palette submenu mechanism is new and shared** (`sp-palette-menus`): `Palette::open_menu(Menu { title, rows, on_cancel })`, with a stack for submenus. Each `Row` has a label, a detail, a `submenu` or `action`, and a `disabled: Option<reason>`. The breadcrumb is drawn in the filter row ("New pane › Runner"). Both clients render it with their existing palette pieces.

### 4.2 Which directory

`PaneLaunch.dir` is the focused pane's directory at the moment of the split:

| Focused pane | Directory |
|---|---|
| A session pane | Its **live cwd**: what the session reports (section 4.6), else its spawn `dir` |
| The main pane, on a workspace view | The workspace's worktree |
| The main pane, on a review | The review slot's worktree |
| The main pane, anywhere else in a project (chat, board, docs, settings…) | The project's repo checkout (`work_dir`) |
| A shell tab's only pane | Its live cwd |

For a remote tab, every one of these is a path on the far machine, and the pane spawns there (section 7.1).

**A directory that no longer exists**: the nearest existing ancestor, then the project's checkout, then `$HOME`. The pane's first line says so: `shelbi: ~/src/api/build was deleted; starting in ~/src/api`. This is a pure function (`panes::launch::existing_dir`), unit-tested.

### 4.3 Shell

- **Shell** runs the user's login shell, as a shell tab does: `$SHELL -l`, falling back to `/bin/zsh` or `/bin/bash` (`ShellSpec::login`).
- **Env**: the scrubbed login env (as every session gets), plus `SHELBI_PANE` and `SHELBI_PROJECT`. No `SHELBI_MANAGED_CONTEXT`: this is the user's own shell, so the main-branch commit guard doesn't apply, as in a plain terminal.
- **Exit**: `exit` or Ctrl+D closes the pane, as tmux does (code 0). A non-zero exit leaves the ended card (2.5) with the shell's last lines, so a broken `.zshrc` isn't a pane that blinks away.

### 4.4 Editor

- **What runs**: `shelbi_state::resolve_editor()`, the command a pane already uses for "Edit in …": `config.yaml`'s `editor:` when it is a command, then `$EDITOR`, then `vim`. The row's detail is the resolved name (`resolved_editor_name`): "Neovim", "Helix".
- **No editor set**: the row still works, and reads "Editor · Vim (default)". Its subtitle says "Set yours in Settings ▸ General". Nothing extra is asked.
- **`editor:` is an app** (`{ app: /Applications/Zed.app }`): an app can't run in a pane. Following `resolve_editor`'s existing rule, the pane runs `$EDITOR` or vim. The row says so ("Editor · Vim (Zed opens in its own window)") so the choice isn't a surprise. Opening the app on the directory is the existing "Edit in Zed" action, and isn't duplicated here.
- **Argument**: the directory as `.` for editors known to open a directory (nvim, vim, vi, `emacs -nw`, hx, kak: a new `opens_directory` flag on `tools.rs`'s `EDITOR_CLIS`). No argument for the rest (nano, micro, unknown commands), which start empty in the directory.
- **Missing binary**: before spawning, the editor's program is looked up on the login env's `PATH` (the prereqs lookup, `shelbi_app::prereqs`). If it isn't there, the pane shows "`hx` isn't installed (from Settings ▸ General)" with **Open Shell Here** and **Settings…**, instead of a session that exits with 127.
- **Exit**: as for a shell. Quitting the editor closes the pane, and a failure shows the card.

### 4.5 Runner › and Agent ›

**Runner ›** lists the coding CLIs Shelbi can drive:

- **The rows**: `runner_options()` (`agents_config.rs:307-324`): Claude Code, Codex, OpenCode, Grok, Antigravity, Pi. Generic runners the project defines (aider, for example) come after, under their command name.
- **What runs**: the CLI itself, interactively, in the pane's directory. It is the runner's command and flags as the project configures that runner kind (`Project::default_runner_spec`, or the kind's `default_command`).
  - None of Shelbi's own task flags are added: no permission mode, no prompt, no orchestrator plugin. Picking Runner ▸ Claude Code is the same as typing `claude` in a shell pane, minus the typing.
  - OpenCode keeps its own launch (`opencode_launch_command`).
- **Env**: as a shell, plus nothing. It is the user's own CLI, so there is no commit guard.
- **Not installed** (its binary isn't on the login `PATH`): the row is dimmed with "not installed" as its detail. Return on it says how to install it (the prereq copy for that runner) and keeps the menu open.

**Agent ›** lists the project's Shelbi agents:

- **The rows**: `list_agents(project)` (`agent_workspaces.rs:825-852`): developer, review, qa, security and others, then custom agents, each with its runner as the detail ("developer · Claude Code"). **The orchestrator is left out**: a second orchestrator in a pane would answer to nobody. A projectless shell tab shows Agent › dimmed ("open a project tab to use its agents").
- **What runs**: the agent's resolved launch (`resolve_agent_launch`, `agent_manifest.rs:391`: the project's `agents.<name>.runner`, else its `agent.yaml` `preferred_runner`, else Claude) with its model and effort.
  - Its instructions are `compose_agent_prompt(project, agent)` (`_shared/preamble.md` plus its `instructions.md`), followed by a short **pane addendum**:

    > You were opened in a pane by the user, not dispatched on a task. There is no task id, ready marker or handoff. Take requests from the user in this session.

  - Delivery is the runner's system-prompt route where it has one: Claude's `--append-system-prompt`, as the orchestrator launch does (`shelbi-orchestrator/src/lib.rs:1285-1299`). Otherwise it is the runner's prompt injection (`default_prompt_injection`), as the opening message.
  - The addendum is composed in code at launch, not copied into projects, so no config-upgrade sniffer is needed.
- **Env**: `SHELBI_PANE`, `SHELBI_PROJECT`, `SHELBI_AGENT=<name>` and `SHELBI_MANAGED_CONTEXT=1`. An agent following Shelbi's instructions is held to the same main-branch commit guard as a dispatched worker.
  - No `SHELBI_WORKSPACE` and no task id. Hooks aren't wired: there is no message relay to it, and it doesn't appear on the board.
- **Its runner not installed**: the row is dimmed, as for Runner ›.
- **An agent that exits at once** (within 2 seconds of starting, whatever the code): the pane keeps the ended card with `final.txt`'s last lines. A bad flag or a missing login shows its error instead of a pane that vanishes. There is no restart loop.

### 4.6 Live directory (`sp-session-cwd`)

The session answers a new **`cwd` request**: capability `cwd`, ext frames `0x8c` (request) and `0x8d` (reply), `Connection::cwd() -> Option<PathBuf>`. It goes through the relay unchanged, because it is part of the session stream. The answer, in order:

1. **The last OSC 7** the program printed (`file://host/path`), if its host is this machine (or empty). Many shells and prompts emit it, and it is the freshest answer. OSC 7 from inside an `ssh` session names the other host, so it is ignored. The session's `vt` tokenizer already yields `Token::Osc` (`responder.rs:165`), so this is a small hook there, not an emulator change.
2. **The foreground process group's cwd**: `tcgetpgrp` on the PTY master, then that leader's cwd. That is `proc_pidinfo(PROC_PIDVNODEPATHINFO)` on macOS and `/proc/<pid>/cwd` on Linux. This is tmux's `pane_current_path` rule. It follows `cd` in any shell, and the directory of `vim` running in a subdirectory.
3. **The spawn `cwd`** from `meta.json`, which is also the answer from a session too old to have the capability.

The same foreground lookup also names the program in front of a shell (`shell-app-titles`, desktop only). The session pushes it (capability `event-foreground`, ext frame `0x8f`) on attach and on each change, resolved on the machine the shell runs on. A shell pane's header shows the program's name and icon, and a shell tab shows its focused pane's, unless the user named the tab. With no program in front, or when the session can't tell (Windows, an older Shelbi there), both show the shell as before. The details are in `desktop/docs/status/shell-app-titles.md`.

## 5. Mouse and focus

- **Click to focus.** A left-click in a pane focuses it, and is also delivered to the pane as today. The click that moves focus goes to the program only if the pane was already focused (iTerm's default), so a click to focus doesn't move vim's cursor.
- **Drag a divider to resize.** The cursor changes over the grab area (desktop `ResizeLeftRight` / `ResizeUpDown`; TUI: the divider cell).
  - Desktop: dragging holds PTY resizes (`ResizeHold`) until the button is released, so N sessions don't each reflow per pixel. The layout itself redraws live.
  - TUI: the divider follows the mouse cell by cell, and each pane's session gets its size once the drag ends.
  - A double-click on a divider equalizes that split's children.
- **Drag a pane by its header to move it** (desktop only, `pane-header-drag`). Over another pane's left, right, top or bottom quarter it goes on that side; over its middle the two swap; over its own place, outside the panes, or where there is no room, nothing is offered and a drop changes nothing.
  - It starts after 5pt of travel from the header's empty area, icon or name, never from a control, so a click still focuses the pane and works the buttons.
  - While it lasts the pane is dimmed, a chip with its icon and name follows the pointer, and the place it would take is lit in the accent, moving from place to place on the app's slide. The layout itself changes on the drop, and each session gets its new size once.
  - Esc cancels it, as do the window losing focus, another tab or page, a dialog, a resized or zoomed split, and the pane or its program ending.
  - A pane stays in its tab and page. One pane showing, alone or zoomed, doesn't drag. The TUI and the keyboard keep Swap Pane.
- **The focused-pane indicator.**
  - **Desktop**: the pane with the focus is on the dark `canvas` background, and every other pane and the nav are on the lighter `sidebar` one. While the nav has the focus, it is the one on `canvas` and no pane is (`focus-background`, from John on 2026-12-15; it replaced the `pane_inactive_scrim` tint this shipped with). The focused pane's cursor is solid while the others are hollow. There is no ring: a ring around every terminal is noisy. With one pane, the main area follows the same rule. The details are in `desktop/docs/theme.md`, "The focused region".
  - **TUI**: the divider segments that border the focused pane are drawn in the accent color, as tmux's `pane-active-border-style` does. Only the focused pane shows its cursor (today's rule, `mod.rs:7541`).
  - **Zoomed**: the desktop shows a small "Zoomed · 3 panes" chip at the pane's top right. The TUI shows `[Z 3]` in the status band.
- **Input follows focus.** Keys, paste, IME and focus-in/out events go to the focused pane. Focusing a session pane sends `claim_size`, so the PTY takes this view's size even if another client was typing.
  - TUI: today only the main `sessions` claims, and only on terminal `FocusGained`. The pane host claims on every pane focus change.
- **Selection stays in its pane.** A drag that starts in a pane selects in that pane, clamped at its edges, even when the pointer crosses a divider. Desktop uses window-wide pointer tracking (`resize_probe`'s pattern). TUI: the gesture keeps its pane and clamps.
- **Scrollback, find and copy are per pane.**
  - ⌘F / Ctrl+Shift+F (desktop) and Shift+PgUp then `/` (TUI) open find in the focused pane. The TUI's prompt draws on that pane's bottom row, and `search_input` moves into the pane.
  - Copy (⌘C / Ctrl+Shift+C) copies the focused pane's selection.
  - Each pane keeps its own scrollback position. Switching focus doesn't scroll anything.
- **The sidebar and the main pane.**
  - TUI: Ctrl+H focuses the sidebar, and Ctrl+L returns to the pane that last had focus, which isn't always the main pane.
  - Desktop: `focus_main_view` returns to the focused pane the same way.
  - Picking something in the sidebar (a workspace, a view) shows it in the main pane and focuses the main pane.
- **The desktop's hard-coded focus lists go**: `chat_focused`, `focus_main_view`, `keep_shell_keys` and `takes_from_terminal` ask the tab's `PaneSet` ("is a terminal focused, and which") instead of naming views. The main pane's own views stay in that answer, so the chat, workspace and review keep working. `WsFocus`'s shell gap (1.2) is unchanged; it is the workspace view's own.

## 6. Sizing

- **Each pane's session gets its own size**, from its own rect: the desktop computes it per element (`metrics.grid_size(bounds.size)`), and the TUI uses the solver's cell rect. Different sessions never fight. One session is in one pane per client (2.2).
- **TUI**: `reported_main` becomes `reported: HashMap<PaneId, Size>`. Each pane's manager is resized only when its own rect changes. The size is computed in the one layout pass before `term.draw` (the #2738 rule): the same `ShellLayout` that lays out the sidebar now carries `panes: Vec<(PaneId, Rect)>` and the divider rects. The in-closure re-layout on a size mismatch covers the panes too.
- **Minimums** are in 2.3. A split that would leave either half under its minimum is refused, with "No room to split: make the window bigger or close a pane" in the status line (TUI) or a toast (desktop).
- **When the window is too small for the layout** (it shrinks after the split):
  1. The solver first takes space from panes above their minimum, in proportion to their weights.
  2. If every pane is at its minimum and the layout still doesn't fit, the layout is **squeezed**: it shows only the focused pane, as if zoomed, with a band reading "Window too small for 4 panes" (desktop) or `[squeezed 4]` (TUI).
  3. The layout returns by itself when the window grows back. The weights are never changed by a squeeze, so the user's sizes survive a temporary small window.
  - Clipping panes to unusable slivers, or crashing, are what the rule is there to avoid. The TUI resize panic fixed in #2738 was a rect outside the buffer.
- **Resize storms** (a window drag, a tiling WM relayout, a terminal font change):
  - The layout is solved once per frame.
  - The desktop debounces PTY sizes 60ms per pane and holds them during divider drags.
  - The TUI sends a pane's size only when its rect changed since the last report.
  - The session debounces 20ms.
  - The solver never produces an empty, overlapping or out-of-bounds rect for any area, including 0×0 (property-tested).

## 7. Interaction with existing features

### 7.1 The machine switcher ([`Plans/desktop-machine-switcher.md`](desktop-machine-switcher.md), in flight on `jlong/machine-switcher`)

- **Panes in a remote tab live on that machine.** The desktop spawns them through the relay's new `pane` service (`sp-relay-panes`), which runs on the far machine. It resolves the launch there, with the far config: the far `editor:`, the far project's agents and runners, the far `PATH`. Then it spawns `<p>/pane/<id>` locally on the far side. Attach is `SessionTarget::Pane` through the existing `session` service. Live cwd rides the session stream. The load menu's rows (agents, runners and what's installed) come from the same service's `Menu` request.
- **Shell tabs are on their window's machine too** (`remote-shells`, 2026-12-23). A shell tab opened in a window on a remote runs there, and so do its splits. A split from the main pane while it shows a workspace starts in that workspace's worktree there (it used to start in the project's checkout). After Disconnect and a new connection, panes attach over the new link.
- **No pane on a different machine from its tab, but one** (`workspace-shell-pane`, 2026-12-25): the shell a workspace's Shell opens runs on the workspace's machine, which may be another of the project's. Its launch names the machine, and it is started and reached as that workspace's agent is, through the tab's machine. For every other pane the rule holds. Recommended, and the switcher plan's invariant says why: a window is on one machine, and every tab in its bar is on the machine the switcher names. A pane from another machine would put two machines' sessions in one tab, with two links to keep up and two failure modes in one view. To reach another machine from a pane, run `ssh` in a shell pane.
- **A machine switch** parks the window's tab set (`switch_machine`). Each project tab's `PaneSet` goes with it: its session views hide and detach, and the sessions keep running on their machine. Switching back reattaches them.
  - A `PaneSet` is keyed by tab id and page, and tab ids already carry the host (`devbox:web`), so the local and remote sets can't collide.
- **A remote link drops**: the panes show `Reconnecting`, as every remote `SessionView` does today (`ReconnectController`). When the machine turns red, they keep their last screen under the machine screen. When the link returns, they reattach with replay.
- **An older far Shelbi** without the `pane` service is refused with a reason, "Shelbi on devbox is older and can't open panes". In practice the native remote window already needs the exact same version (`remote_window::choose`), so this is a guard, not a path anyone normally hits.
- **The TUI** has no machines: a remote project is the far TUI over `ssh -t`. Its panes are local to the far TUI, saved in the far `panes.json`.

### 7.2 Other features

- **Orchestrator, workspace and review in a project tab**: these are what the main pane shows. Navigating, however it is done (the sidebar, ⌘O/⌘I, the palette, a notice, closing a review), goes to that page's layout (2.1): the page left detaches its panes, their sessions running on, and the page shown attaches its own.
  - **Focus**: a page comes back to the pane that last had the keyboard there. A row picked in the sidebar gives it to the main pane, and so does going to the page that already shows.
  - **A split still choosing** stays on its page. Navigating with the load menu open leaves that pane choosing, and its placeholder offers the menu again.
  - **A handler from a page that no longer shows** (a late pick, an exit, a divider drag) acts on that page or does nothing.
  - **When a page goes away** (its issue left review, its workspace was removed), its panes are asked what they are doing. What has ended goes. A shell at its prompt closes. Anything else, a pane nobody can ask included, moves to the Orchestrator's layout (or the first page with room, when that holds 16), and a toast says so. A sidebar that couldn't be read never counts as a page gone. The TUI and the desktop share the rules (`shelbi_app::panes::pages`).
  - In the TUI a result issue's card is drawn over the page it was opened from, so it has no layout of its own there.
  - The review route still takes the leading column for its panel. The workspace view has no split of its own any more: its Shell opens a pane of the page (open question 6).
  - In the TUI, a review or workspace interface still takes the left column and the main pane. Bare Tab in its content still returns to its panel, but only while that main pane is focused.
- **The floating task pane** (`detail_over`), **notice bands** and **toasts** draw over the whole split area, not over one pane, so they don't jump when focus moves. The TUI's status band spans the bottom of the split area.
- **Notifications**: pane sessions don't feed the window's notices. Their `SessionSink` is `None` and their `view_name` is `pane-<id>`, as shell tabs are. A **bell** in an unfocused pane flashes that pane's border once (desktop: `pane_bell` tint for 300ms; TUI: its border cells in the warning color for one tick). It never makes a notice: a busy shell would spam them.
- **Tab drag and tear-off**: a project tab's layout lives in `panes.json` under its project key, so the target window reads every page's and reattaches by name. The source window's `PaneSet`s detach.
  - **Shell tabs still don't move between windows** in this batch. They could now (their sessions have stable names), but that is its own small feature (open question 11).
- **The TUI sidebar** is unchanged and sits left of the split area. Settings, the Docs tree and the review and workspace panels take the left column as today. The split area is everything to the right of it.
- **Zen mode, the palette, Settings and the error log** are window-level overlays and are unaffected. A palette command acts on the focused pane where that matters. Switch Provider (Alt+S) still targets the shown worker session in the main pane, and doesn't apply to a pane running an agent: that pane's runner is chosen at launch.
- **Font zoom** (⌘+ / ⌘−) applies to every pane in the window, as today.
- **`shelbi session ls`** shows pane sessions with their kind (from `Meta.pane`).

## 8. Failure catalog

Test homes:
- `crates/shelbi-app/src/panes/` unit and property tests (`layout.rs`, `solve.rs`, `launch.rs`, `store.rs`).
- `crates/shelbi-session` tests (real PTYs, in-process).
- `crates/shelbi-orchestrator/src/quit.rs` tests.
- TUI: `crates/shelbi-tui/src/shell/tests/panes.rs` (new) and `resize.rs`.
- Desktop: `desktop/src/app_pane_tests.rs` (new), with a `FakePanes` connector beside `remote_fixture.rs`.

Every test that spawns a session uses its own `SHELBI_HOME`.

| # | Failure | Expected behaviour | Test |
|---|---|---|---|
| 1 | A shell pane's shell exits cleanly (`exit`) | The pane closes; focus goes to the most recent pane | `a_shell_pane_that_exits_cleanly_closes` (app), `exiting_a_shell_closes_its_pane` (TUI, desktop) |
| 2 | A pane's program exits non-zero or is killed | Ended card with the last lines and Relaunch / Close Pane | `a_failed_pane_keeps_its_last_lines_and_offers_relaunch` (TUI, desktop) |
| 3 | An agent or runner exits within 2s | Card with `final.txt`'s lines; no restart | `an_agent_that_exits_at_once_keeps_its_pane_with_the_reason` |
| 4 | Hub daemon restarts | Local panes stay attached; nothing reconnects | `pane_sessions_stay_attached_across_a_daemon_restart` (session integration, isolated root) |
| 5 | Quit Shelbi and reopen, sessions alive (desktop ⌘Q / TUI exit) | Layout, sizes, focus and zoom come back; every pane reattaches with replay | `a_restored_layout_reattaches_every_live_pane` (TUI, desktop) |
| 6 | Reopen, a pane's session is gone | That pane shows the card; the others attach | `a_pane_whose_session_is_gone_offers_relaunch` |
| 7 | Quit Project, then reopen | Pane shells got SIGHUP (not SIGTERM); cards plus one Relaunch All band | `quit_project_ends_pane_sessions_with_sighup` (quit.rs), `reopening_after_quit_project_offers_relaunch_all` |
| 8 | A pane exited while its tab was hidden | On show: a clean shell exit closes it; anything else shows the card | `a_pane_that_exited_while_hidden_closes_or_says_so` |
| 9 | Reattach fails (socket refuses, session wedged) | `retry_connect` for 15s, then "Can't attach" with Try Again / Relaunch / Close; never a second live session under the name while one holds its lock | `a_wedged_pane_session_is_never_duplicated` |
| 10 | Relaunch while an old session under the name is still exiting | Waits for the old lock to drop (≤ 2s), then spawns; `choose_session` never picks the exiting one | `relaunch_waits_for_the_old_session_to_exit` |
| 11 | The split's directory was deleted | Nearest existing ancestor, else project, else home; the first line says so | `a_split_from_a_deleted_directory_opens_in_its_nearest_parent` (unit) |
| 12 | Live cwd unknown (old session without `cwd`, lookup fails) | Spawn `dir` | `an_old_session_without_cwd_falls_back_to_its_spawn_dir` |
| 13 | OSC 7 from an ssh'd host | Ignored; foreground process cwd used | `osc7_from_another_host_is_ignored` (session) |
| 14 | No editor set | Runs vim; row says "(default)" | `no_editor_setting_runs_vim_and_says_so` (unit) |
| 15 | Editor is an app | Runs `$EDITOR`/vim; row names both | `an_editor_app_falls_back_in_the_load_menu` (unit) |
| 16 | Editor binary missing | No spawn; pane offers Open Shell Here / Settings… | `a_missing_editor_offers_a_shell_instead` |
| 17 | Runner CLI missing | Row dimmed "not installed"; Return explains, menu stays | `a_runner_not_on_path_is_dimmed_in_the_load_menu` |
| 18 | An agent's runner missing | Agent row dimmed with the runner named | `an_agent_whose_runner_is_missing_is_dimmed` |
| 19 | Esc in the load menu; Esc in a submenu | Top level: Shell. Submenu: back one level | `esc_in_the_load_menu_opens_a_shell`, `esc_in_a_submenu_goes_back_one_level` (app palette + both clients) |
| 20 | Menu dismissed by a tab switch; restored `Choosing` pane | Placeholder; Return or click reopens the menu | `a_pane_left_choosing_offers_its_menu_again` |
| 21 | Split below the minimum size; past 16 panes | Refused with a reason; layout unchanged | `splitting_past_the_minimum_size_is_refused`, `the_seventeenth_pane_is_refused` (unit + both clients) |
| 22 | Window shrinks below the layout's minimum | Squeezed to the focused pane with its band; weights unchanged; back when it grows | `a_window_too_small_for_its_layout_shows_the_focused_pane_only` |
| 23 | Resize storm | One layout per frame, no panic, no out-of-bounds rect, PTY sizes debounced | `solve_never_overlaps_or_overflows` (property test over random trees and areas, 0×0 included), `resizing_every_frame_with_four_panes_never_panics` (TUI `resize.rs`), `dragging_a_divider_holds_pty_resizes_until_release` (desktop) |
| 24 | Corrupt or future-version `panes.json` | That project opens with one pane; nothing else resets; the bad file is kept as `panes.json.bad` | `a_corrupt_layout_file_falls_back_to_one_pane` (store) |
| 25 | The same session asked for in two panes | Focuses the pane that has it | `a_session_is_shown_in_one_pane_at_most` |
| 26 | Close Pane on an agent, runner or editor, or a shell with a foreground job | Asks first; a shell at its prompt closes at once | `closing_a_busy_pane_asks_first` |
| 27 | Close on the main pane | Refused ("The project view stays; zoom a pane to hide it"); ⌘W keeps its window meaning | `the_main_pane_is_never_closed` |
| 28 | Pane ids | Never reuse a live name; collisions re-roll | `pane_ids_never_reuse_a_live_name` (unit) |
| 29 | The user's tmux takes a pane chord | One-time notice naming the chords | `tmux_root_bindings_that_hide_pane_keys_are_reported` (parses `list-keys` output) |
| 30 | Remote link drops with panes open | Panes Reconnecting, then reattach on return; no respawn | `remote_panes_reconnect_with_their_machine` (desktop, `FarHost`) |
| 31 | Far Shelbi without the pane service | Split refused with the reason | `a_far_shelbi_without_panes_refuses_the_split` |
| 32 | Many panes streaming output at once (16 × `yes`) | UI stays responsive; TUI pump bounded per pane per tick | `sixteen_busy_panes_keep_the_ui_responsive` (TUI bench-style test with a frame-time bound) |
| 33 | Tab torn off with panes | Target window shows the same layout, all reattached; source detached | `a_torn_off_tab_keeps_its_panes` (desktop) |
| 34 | Shell tab restored after ⌘Q | Tab and its panes come back attached | `a_shell_tab_comes_back_after_quit` (desktop) |
| 35 | Another page shows, then the first again | The split isn't on the other page; it comes back with its sizes, focus and zoom, the same sessions | `a_split_shows_on_its_own_page_only`, `every_page_keeps_its_own_layout` (TUI, desktop) |
| 36 | A page goes away with panes on it | A shell at its prompt ends; a busy pane moves to the Orchestrator, with a toast | `a_gone_page_ends_its_idle_shell_and_moves_the_busy_one` (TUI), `a_closed_reviews_idle_shell_ends_and_its_busy_one_moves` (desktop) |
| 37 | The sidebar's read failed, or hasn't happened | No page counts as gone | `a_sidebar_that_failed_to_load_ends_no_page` (desktop) |

## 9. Design references

There is no Figma for panes yet. These wireframes are the spec until it exists, built from today's frames: the tab bar (`2952:13153`) and the palette.

### 9.1 Desktop

A split project tab. The main pane on the left shows the orchestrator chat. A shell is split right, and an agent is split down below it. The focused pane is the shell, on `canvas`. The main pane, the other session pane and the nav are on `sidebar` (shaded here for the session pane only):

```
 ● ● ●  │ ● shelbi │ ● api │ zsh │ +                                         
┌────────────┬───────────────────────────────┬──────────────────────────────┐
│ Shelbi     │ Orchestrator                  │ ~/src/shelbi $ cargo test    │
│            │                               │    Compiling shelbi-app …    │
│ Issues     │ > split the panes plan        │ test panes::split … ok       │
│ Docs       │                               │ ~/src/shelbi $ █             │
│ Activity   │ I'll draft it in Plans/…      │                              │
│            │                               ├──────────────────────────────┤
│ Workspaces │                               │░ developer · Claude Code    ░│
│  alpha  ●  │                               │░ > what changed in session…░│
│  bravo     │                               │░                            ░│
│            │ ┃ message the orchestrator    │░ ▯                          ░│
└────────────┴───────────────────────────────┴──────────────────────────────┘
               main pane (unchanged)          │ 1pt divider, 5pt grab area
                                              ░ = on `sidebar`  ▯ = hollow cursor
```

A pane that is waiting for the load menu, with the palette open over the window:

```
┌────────────┬────────────────────────┬──────────────────────────────────┐
│ …sidebar…  │ …main pane…            │                                  │
│            │      ┌─────────────────────────────────────┐               │
│            │      │ New pane · ~/src/shelbi             │               │
│            │      │ ─────────────────────────────────── │               │
│            │      │ ▸ Shell                        zsh  │               │
│            │      │   Editor                    Neovim  │               │
│            │      │   Runner                         ›  │               │
│            │      │   Agent                          ›  │               │
│            │      │ ─────────────────────────────────── │               │
│            │      │ ↵ open   → submenu   esc shell      │               │
│            │      └─────────────────────────────────────┘               │
│            │                        │   Open a shell, editor, runner    │
│            │                        │   or agent  ·  ↵                  │
└────────────┴────────────────────────┴──────────────────────────────────┘
```

The Runner and Agent submenus, each its own level, with the breadcrumb in the filter row:

```
┌─────────────────────────────────────┐   ┌──────────────────────────────────────┐
│ New pane › Runner      ~/src/shelbi │   │ New pane › Agent       ~/src/shelbi  │
│ ─────────────────────────────────── │   │ ──────────────────────────────────── │
│ ▸ Claude Code                       │   │ ▸ developer            Claude Code   │
│   Codex                             │   │   review               Claude Code   │
│   OpenCode                          │   │   qa                   Codex         │
│   Grok              not installed   │   │   security             Claude Code   │
│   Antigravity       not installed   │   │   docs-writer          OpenCode      │
│   Pi                                │   │   adversarial   Grok not installed   │
│   aider                             │   │                                      │
│ ─────────────────────────────────── │   │ ──────────────────────────────────── │
│ ↵ open   ← back   esc back          │   │ ↵ open   ← back   esc back           │
└─────────────────────────────────────┘   └──────────────────────────────────────┘
```

An ended pane after Quit Project and a reopen:

```
┌──────────────────────────────────────────────────────────────────────────┐
│ 3 panes ended when the project was quit.                  [Relaunch All] │
├───────────────────────────────┬──────────────────────────────────────────┤
│ …main pane…                   │        Shell in ~/src/shelbi             │
│                               │        ended when the project was quit   │
│                               │                                          │
│                               │        [Relaunch]   [Close Pane]         │
└───────────────────────────────┴──────────────────────────────────────────┘
```

A zoomed pane: the chip sits at the pane's top right, "Zoomed · 3 panes", and ⇧⌘↵ restores the layout.

### 9.2 TUI

```
┌ Shelbi ──────────┐ Orchestrator               │ ~/src/shelbi $ cargo test      
│ ▸ Orchestrator   │                            │    Compiling shelbi-app …      
│   Issues         │ > split the panes plan     │ test panes::split … ok         
│   Docs           │                            │ ~/src/shelbi $ █               
│                  │ I'll draft it in Plans/…   ┝━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
│ Workspaces       │                            │ developer · Claude Code        
│   alpha ●        │                            │ > what changed in session…     
│   bravo          │                            │                                
└──────────────────┘                            │                                
 alpha working · 3 panes                                         ctrl+p palette  
```

The focused pane is the top-right shell. Its border segments (the `│` beside it and the `━` under it) are in the accent color, and the other dividers are dim. The status band spans the bottom of the split area and gains `· 3 panes`, `[Z 3]` when zoomed, and `[squeezed 4]` when squeezed.

The load menu, in the TUI palette, using the same rows as the desktop:

```
┌ New pane · ~/src/shelbi ─────────────────┐
│ > _                                      │
│ ▸ Shell                             zsh  │
│   Editor                         Neovim  │
│   Runner                              ›  │
│   Agent                               ›  │
│ enter open · → submenu · esc shell       │
└──────────────────────────────────────────┘
```

A `Choosing` pane's placeholder: `Open a shell, editor, runner or agent · enter`, centered and dim.

### 9.3 Figma needed from John before the UI subtasks start

1. **The split tab, Light and Dark.** The divider weight and color, the pane insets in a split, and how unfocused panes recede. Needed before `sp-desktop-panes`. **Settled for the unfocused look (2026-12-15):** no scrim; the focused region is on `canvas` and every other one on `sidebar`, the nav included (section 5). The two are at least 3.5 apart in CIE L* in every theme, which moved Light's `sidebar` from `#f9f9fc` to `#f3f4f8`. Figma's frames still draw the old Light value.
2. **The palette submenu.** The breadcrumb, `›` rows, dimmed rows with a reason, and the footer hints. Needed before `sp-palette-menus`'s desktop half.
3. **The `Choosing` placeholder, the ended card, the "can't attach" card, and the Relaunch All band.** Needed before `sp-desktop-restore`.
4. **The zoomed chip and the squeezed band.** Needed before `sp-desktop-panes`; it can follow the rest if needed.

The TUI needs no Figma. Its look follows tmux's conventions and the wireframes above.

## 10. Open questions (each with a recommendation)

1. **Split keys on the desktop: ⌘\ / ⇧⌘\, or iTerm's ⌘D / ⇧⌘D?** ⌘D is Documentation today. *Recommend ⌘\ / ⇧⌘\ for now.* It keeps the ⌘O/⌘I/⌘L/⌘D view set intact, and ⌘\ is familiar from VS Code. If John wants iTerm muscle memory, move Documentation to ⌥⌘D and take ⌘D / ⇧⌘D. That is a one-line change in each table, and no config upgrade is needed: desktop nav chords are code.
2. **Esc in the load menu.** *Recommend: a Shell* (4.1). It makes a split as quick as in tmux, and Close Pane undoes a mistaken split.
3. **One layout shared by the TUI and the desktop?** *Recommend no.* Keep one layout per client, in one `panes.json` with a section each. The two have different sizes and would fight over every pane's PTY size. The shared file and format keep a later "open the desktop's panes in the TUI" cheap.
4. **Panes on a different machine from their tab.** *Recommend no* (7.1). Run `ssh` in a shell pane.
5. **Shell tabs survive ⌘Q.** This changes today's behaviour, where ⌘Q ends them. *Recommend yes.* It is what "restore live sessions" means for a tab with no project, and a shell tab is a layout of panes after this.
6. **The workspace view's own content-plus-shell split.** *Recommend: keep it as is,* inside the main pane. Folding it into the pane tree (its shell becoming a pane) is a later cleanup, once panes have shipped and settled. *Done (`workspace-shell-pane`, 2026-12-25): John asked for it. Shell opens a pane on the right in the worktree, Shell again goes to it, and the old split is gone from the desktop.*
7. **Pane sessions no layout knows about** (`panes.json` deleted, or the TUI's layout lost). *Recommend*: in v1 they are bounded by Quit Project and Quit Shelbi, which end them. A follow-up adds "Attach Running Pane…" to the load menu, listing the project's live `<p>/pane/*` sessions that aren't in this client's layout.
8. **Agent panes and the commit guard.** *Recommend:* `SHELBI_MANAGED_CONTEXT=1` for Agent panes only, with no hooks or messaging. Shell, Editor and Runner panes are the user's own, like a plain terminal.
9. **Rebinding the desktop's pane chords.** *Recommend: fixed in v1,* like the nav chords, and shown in menus. A follow-up moves the desktop's app chords into `keys.yaml` contexts, all at once.
10. **Pane cap.** *Recommend 16 per tab* (since `splits-per-page`, 16 per page). Before that, the minimum sizes refuse splits on most screens anyway. The cap protects the TUI's pump loop and the connection count.
11. **Shell tabs moving between windows.** *Recommend later.* It is now possible (their sessions have stable names), but it is a separate change to `insert_at` and `DragTab`, and it touches the machine-switcher's drag rules.
12. **"Open in Pane…"** (replace a session pane's program). *Recommend not in v1.* Close Pane and a split do it, with one more keystroke.
13. **Exit rules.** *Recommend:* a clean exit (code 0) closes Shell and Editor panes. Any failure, and any exit within 2s, keeps the ended card. A Runner or Agent pane keeps its card on every exit, so the user sees how the conversation ended.
14. **Close Pane confirmation.** *Recommend:* ask for Editor, Runner and Agent panes, and for a shell with a foreground job (foreground pgid ≠ the shell's pid, from the same lookup as 4.6). Close a shell at its prompt at once.
15. **TUI focus keys: Alt+h/j/k/l or Alt+arrows.** *Recommend Alt+h/j/k/l*, leaving Option+arrows for word motion in shells. Users who prefer arrows rebind them in `keys.yml`.

## 11. Subtask breakdown

Eleven subtasks. **The shared model and the session layer come first** and don't touch `desktop/` (`sp-layout`, `sp-session-cwd`, `sp-pane-sessions`, `sp-relay-panes`, `sp-palette-menus`'s shared half). Next comes the TUI. The desktop UI comes last, after the machine-switcher batch has merged. Each subtask is sized for about one to two days of agent work, and each merges on its own without breaking anything: nothing a user sees changes until `sp-tui-split` (TUI) and `sp-desktop-panes` (desktop).

### sp-layout: the shared layout model

- **Scope**: `shelbi_app::panes`: `PaneId`, `Axis`, `Node`, `Layout`, `PaneContent`, `PaneLaunch`, `LaunchKind`. Every operation in 2.1, the invariants and `check()`, and the solver in points and in cells (largest remainder, dividers, squeeze). `SavedLayout`, and the `panes.json` store (version, per-client section, atomic write, `.bad` fallback). `PaneModel` for `CommandModel` (the field only; no registry entries yet).
- **Files**: `crates/shelbi-app/src/panes/{mod,layout,solve,store}.rs` (new), `crates/shelbi-app/src/lib.rs`.
- **Depends on**: none.
- **Acceptance**: invariants hold after every operation; the solver tiles exactly in cells; `cargo test -p shelbi-app`, clippy, and `cargo check --workspace --locked` with an unchanged lockfile. If a property-test crate is added, the MSRV check from the agent instructions applies, and `desktop/Cargo.lock` must stay put.
- **Tests**: catalog rows 21 (unit), 22 (solver half), 23 `solve_never_overlaps_or_overflows`, 24, 28; plus `split_right_then_down_nests_a_column_in_a_row`, `a_same_axis_split_adds_a_sibling`, `close_hands_space_to_siblings_by_weight`, `focus_left_prefers_the_most_recent_neighbor`, `zoom_survives_focus_moves`, `equalize_sets_every_weight_to_one`, `saved_layouts_round_trip`.

### sp-session-cwd: the session reports its live directory

- **Scope**: capability `cwd`, ext frames `0x8c`/`0x8d`, `Connection::cwd()`. The session side: OSC 7 capture in the `vt` hook (host check), the foreground process group's cwd (`tcgetpgrp`, then `proc_pidinfo` on macOS or `/proc` on Linux), then the spawn cwd. `InfoData.cwd` stays the spawn cwd, for compatibility.
- **Files**: `crates/shelbi-session/src/{session.rs,responder.rs or the vt hook,procinfo.rs,ext.rs,transport.rs}`, `crates/shelbi-proto/src/{capability.rs,ext.rs}`, `crates/shelbi-client/src/connect.rs`.
- **Depends on**: none (parallel with `sp-layout`).
- **Acceptance**: a real-PTY test sees `cd /tmp` reflected with and without OSC 7; old sessions (no capability) answer `None` and the caller falls back.
- **Tests**: rows 12, 13; `cwd_follows_cd_in_a_shell_without_osc7`, `cwd_prefers_a_local_osc7`.

### sp-pane-sessions: pane sessions, spawn, launch and quit

- **Scope**:
  - Spawn and identity: `SpawnSpec.env` and `--env` (on `__session` and `shelbi session new`), `Meta.pane`, `SessionRef::Pane` and its `discovery_name`, `is_pane_session`.
  - `PaneConnector`: attach-or-spawn by name, the attach-only probe with the exit record for restore, end with SIGHUP. It generalizes `ShellConnector`, which becomes a use of it.
  - `panes::launch::resolve`: Shell, Editor (`opens_directory`), Runner, and Agent (`resolve_agent_launch`, `compose_agent_prompt`, the pane addendum, env), plus `existing_dir` and the installed checks.
  - Quit: `quit.rs` SIGHUP for pane and `/shell/` sessions.
  - `shelbi session ls` shows the pane kind.
- **Files**: `crates/shelbi-session/src/{spawn.rs,meta.rs,main/args}`, `crates/shelbi-client/src/spawn.rs`, `crates/shelbi-app/src/session/mod.rs`, `crates/shelbi-app/src/launch/shell.rs`, `crates/shelbi-app/src/panes/launch.rs` (new), `crates/shelbi-state/src/tools.rs`, `crates/shelbi-orchestrator/src/quit.rs`, `crates/shelbi-cli/src/commands/session_cli.rs`.
- **Depends on**: `sp-layout` (the launch types).
- **Acceptance**: a pane session spawned, found by name from a second process, and ended by Quit Project with SIGHUP (isolated root); the desktop's shell tabs still work through the generalized connector, with the desktop's `cargo test` passing; there is no control-protocol bump.
- **Tests**: rows 4, 7 (quit half), 9, 10, 11, 14, 15, 16 (resolve half), 17 and 18 (unit halves), 25 (connector half); `pane_env_reaches_the_child`, `an_agent_pane_gets_its_instructions_and_the_addendum`.

### sp-relay-panes: panes on a remote machine

- **Scope**: `SessionTarget::Pane { id }` on the relay's `session` service. A new `pane` relay service: `Ensure(PaneLaunch, size)` resolves and spawns on the far side with `sp-pane-sessions`' code; `Menu` returns the far load-menu rows (agents, runners, installed, the editor name); `Cwd` is not needed, since it rides the session. `RemotePaneConnector` is in `shelbi-app/src/session/remote.rs`. A far side without the service gives a typed refusal.
- **Files**: `crates/shelbi-proto/src/relay.rs`, `crates/shelbi-client/src/relay.rs`, `crates/shelbi-cli/src/commands/relay*.rs`, `crates/shelbi-orchestrator/src/session_connect.rs`, `crates/shelbi-app/src/session/remote.rs`.
- **Depends on**: `sp-pane-sessions`.
- **Acceptance**: a relay test (two isolated roots) spawns, lists and attaches a far pane and reads its menu; the relay version notes are updated.
- **Tests**: row 31; `a_far_pane_spawns_on_the_far_machine_with_far_config`.

### sp-palette-menus: palette submenus and the load menu

- **Scope**:
  - Shared: `Palette::open_menu`, the menu stack, breadcrumb, disabled rows with reasons, `on_cancel`, and filtering per level.
  - `panes::load_menu(ctx) -> Menu`: Shell, Editor with the resolved name, Runner ›, Agent ›; dimmed rows; Esc → Shell.
  - Rendering in the TUI palette (`overlay/palette.rs` in the TUI) and the desktop palette view (`desktop/src/views/palette.rs`).
- **Files**: `crates/shelbi-app/src/overlay/palette.rs`, `crates/shelbi-app/src/panes/menu.rs` (new), `crates/shelbi-palette/src/lib.rs` (if `Entry` needs a submenu flag), the TUI palette renderer, `desktop/src/views/palette.rs`.
- **Depends on**: `sp-pane-sessions` (rows come from `resolve` and the installed checks). The desktop half needs Figma 9.3 item 2.
  - The desktop file `views/palette.rs` isn't on the machine-switcher batch's list (`ms-command` adds palette rows through `CommandModel`, not the view), so this can land before the batch merges. If `ms-command` turns out to edit the view, land after it.
- **Acceptance**: both palettes walk the menu by keys and mouse; the existing palette tests pass unchanged when no menu is open.
- **Tests**: row 19 (all three layers); `the_load_menu_names_the_resolved_editor`, `typing_filters_within_a_submenu`.

### sp-tui-split: splits in the TUI

- **Scope**:
  - `PaneHost` in `ShellState`: the layout, one `SessionManager` per session pane, and `reported` sizes. The main pane keeps today's `sessions`, review and workspace managers.
  - Rendering: `ShellLayout` carries the pane rects and dividers in its one layout pass (the #2738 rule); borders with accent edges for the focused pane; the status-band markers.
  - Keys: the `pane` keymap context (all 3.2 TUI defaults), Settings ▸ Keybindings' Panes group, `shelbi config keybindings` and `list-actions`.
  - Focus, paste, focus events, `claim_size` per pane, copy and search per pane.
  - Mouse: click to focus, divider drag, selection clamped to its pane.
  - Zoom, equalize, swap, resize and squeeze; the split → load menu flow; the `Choosing` placeholder.
- **Files**: `crates/shelbi-tui/src/shell/mod.rs` (layout, key, mouse and pump paths), `crates/shelbi-tui/src/shell/panes.rs` (new: host and render), `crates/shelbi-tui/src/shell/session.rs`, `crates/shelbi-tui/src/shell/terminal_view.rs`, `crates/shelbi-tui/src/shell/settings/keybindings*`, `crates/shelbi-state/src/keymap/{actions.rs,contexts.rs}`, `crates/shelbi-tui/src/shell/tests/{panes.rs,resize.rs}`.
- **Depends on**: `sp-layout`, `sp-pane-sessions`, `sp-palette-menus`.
  - It doesn't touch `desktop/`, so it doesn't wait for the machine-switcher batch. `ms-command` adds one TUI `dispatch_effect` arm in `shell/mod.rs`, which is a small rebase at most.
- **Acceptance**:
  - A split, load, focus, resize and close round trip by keys and by mouse in a test terminal.
  - One pane renders identically to today (snapshot).
  - No layout pass outside the 16e5f102 pattern.
  - Root suite, clippy, and `scripts/ci/check-test-home.sh`.
- **Tests**: rows 1, 2, 3, 20, 21, 22, 23 (`resizing_every_frame_with_four_panes_never_panics`), 25, 26, 27, 32 (TUI halves); `one_pane_draws_exactly_as_before`, `selection_never_leaves_its_pane`, `search_runs_in_the_focused_pane`.

### sp-tui-restore: the TUI's layouts persist and reattach

- **Scope**: the `tui` section of `panes.json`, saved per project (debounced, and on exit); restore on open and project switch; ended cards, Relaunch, Relaunch All; the exit-while-detached rules; the tmux root-table check and notice (3.4).
- **Files**: `crates/shelbi-tui/src/shell/panes.rs`, `crates/shelbi-tui/src/shell/mod.rs` (startup and project switch), `crates/shelbi-tui/src/shell/caps.rs` (tmux check), `crates/shelbi-tui/src/shell/tests/panes.rs`.
- **Depends on**: `sp-tui-split`.
- **Acceptance**: quit and reopen the TUI in an isolated root with four panes; all reattach; a killed one offers Relaunch.
- **Tests**: rows 5, 6, 7 (reopen half), 8, 24 (client half), 29 (TUI halves).

### sp-desktop-panes: splits in the desktop app

- **Scope**:
  - `PaneSet` per tab, keyed by tab id, owned by `ShelbiWindow` across tab switches. It holds a `SessionView` per session pane, which hides and detaches when its tab hides.
  - A recursive split renderer that generalizes `workspace_layout::render_split` to the tree, with `ResizeHold` during drags.
  - Insets in a split, the inactive scrim token (since replaced by the focused region's background, section 5), the zoom chip, and the squeezed band.
  - Focus routing: `chat_focused`, `focus_main_view`, `keep_shell_keys` and `takes_from_terminal` ask the `PaneSet`.
  - `PANE_CHORDS` (macOS and Linux columns) and ⌘W's pane-first rule. The doc editor's ⌘-arrow arms get exact modifiers.
  - The split → load menu flow and the `Choosing` placeholder. Bell flash. Click-to-focus without delivering the click.
  - Visual check scenes (one pane unchanged; two, three and zoomed, Light and Dark).
- **Files**: `desktop/src/panes/{mod,set,render}.rs` (new), `desktop/src/app.rs` (ownership, render call, focus and key routing, `close_window`), `desktop/src/keys.rs`, `desktop/src/views/session_view.rs` (insets, scrim), `desktop/src/views/doc_editor/mod.rs` (modifier checks), `desktop/src/theme/{palette.rs,contrast.rs}`, `desktop/src/visual_*.rs`, `desktop/src/app_pane_tests.rs` (new).
- **Depends on**: `sp-layout`, `sp-pane-sessions`, `sp-palette-menus`, Figma 9.3 items 1 and 4. **It waits for the machine-switcher batch to merge to `main`**: at least `ms-window-machine` (it reshapes `ShelbiWindow`, `teardown_project` and `switch_to_key`, which `PaneSet` hooks into) and `ms-machine-scope` (`app.rs`, `tab_bar.rs`, and tear-off, which `PaneSet` must follow). The batch is stacked on `jlong/machine-switcher`, so in practice this means after that branch merges.
- **Acceptance**:
  - One-pane tabs are pixel-identical to today (visual check).
  - Every chord in 3.2 works with a terminal and with the chat focused.
  - The doc editor keeps ⌘[ and ⌘].
  - The desktop's `cargo build`, `clippy --all-targets -D warnings` and `cargo test`.
- **Tests**: rows 1, 2, 3, 20, 21, 22, 23 (`dragging_a_divider_holds_pty_resizes_until_release`), 25, 26, 27 (desktop halves); `cmd_w_closes_the_focused_pane_first`, `the_doc_editor_keeps_its_bracket_chords`, `focus_returns_to_the_last_focused_pane_after_the_palette`.

### sp-desktop-restore: the desktop's layouts persist, reattach, and go remote

- **Scope**:
  - The `desktop` section of `panes.json` for project tabs, and `WindowState.shell_tabs` for shell tabs. Shell tabs move to `/pane/<id>` sessions and survive ⌘Q (the `app.rs` quit path stops ending them).
  - Restore on launch and tab show; ended and can't-attach cards; Relaunch All; tear-off carries the layout.
  - Remote tabs use `RemotePaneConnector` and the far menu.
  - Machine switch parks and reattaches `PaneSet`s.
- **Files**: `desktop/src/panes/{set,store}.rs`, `desktop/src/window_state.rs`, `desktop/src/views/shell_tab.rs`, `desktop/src/app.rs` (restore and quit paths), `desktop/src/app_tab_tearoff.rs`, `desktop/src/remote_fixture.rs`, `desktop/src/app_pane_tests.rs`.
- **Depends on**: `sp-desktop-panes`, `sp-relay-panes`, Figma 9.3 item 3, and the machine-switcher batch merged (`window_state.rs` and tear-off are `ms-window-machine`'s and `ms-machine-scope`'s).
- **Acceptance**: quit and relaunch with a split project tab, a split shell tab and a split remote tab: everything returns attached; a remote link drop reconnects the panes.
- **Tests**: rows 5, 6, 7, 8, 24, 30, 31, 33, 34 (desktop halves).

### sp-commands: pane commands in the registry, palette, menus and parity

- **Scope**:
  - `CommandKind::Pane(PaneCommand)` and `Effect::Pane`, every entry in 3.1 with its gating from `PaneModel`, and `from_id` for every id.
  - Scenarios in `command_scenarios.rs`; both clients' arms routing to their pane hosts (no wildcard, no stubs); `sends_to_daemon`, `place()` and `command_unavailable` arms.
  - The Window ▸ Panes submenu; smoke tests' counts and fixtures with two or more panes so every entry is listed.
  - `desktop/docs/parity.md`: command walk rows, and a row per new public `shelbi_app::view` field if any.
- **Files**: `crates/shelbi-app/src/{command.rs,command_model.rs,exec.rs,remote_window.rs}`, `crates/shelbi-app/tests/command_scenarios.rs`, `desktop/src/{commands.rs,app.rs,app_smoke.rs}`, `desktop/src/menus/tree.rs`, `crates/shelbi-tui/src/shell/mod.rs`, `desktop/docs/parity.md`.
- **Depends on**: `sp-tui-split` and `sp-desktop-panes` (both hosts exist, so no "not implemented" arm is ever needed), and **`ms-command`** (both edit `command.rs`, the smoke counts, `menus/tree.rs` and the TUI arm list; run this after it).
- **Acceptance**: `every_registry_command_runs_from_the_palette` (TUI), `app_smoke.rs` (palette and menu), `parity_doc.rs`, root and desktop suites, clippy, and `cargo check --workspace --locked`.
- **Tests**: `split_right_reaches_both_clients_pane_hosts`, `pane_commands_are_listed_only_when_they_apply` (scenarios), plus the smoke tests.

### sp-qa: docs, the catalog end to end, a real check

- **Scope**:
  - Run every catalog row.
  - A real walk on macOS: four panes, a split remote tab on `devbox`, quit and relaunch, Quit Project and Relaunch All, a tmux-nested TUI with a root-table binding.
  - A Linux walk on Omarchy with the Linux chords.
  - VoiceOver labels for panes ("Shell, ~/src/api, focused").
  - Write `desktop/docs/status/split-panes.md` and link it from `desktop/docs/README.md`.
  - Add a site docs page on panes (`site/`, no em dashes), with the keys table, the load menu and restore.
- **Files**: tests and docs; fixes wherever the walk finds them.
- **Depends on**: everything above.
- **Acceptance**: every catalog row has a passing test; the walks are recorded in the status doc; `cd site && npm run lint && npm run build`.

### Order and file overlap

```
sp-layout ──┬──► sp-pane-sessions ──┬──► sp-relay-panes ─────────────────────────────────┐
            │                       └──► sp-palette-menus ──┬──► sp-tui-split ──► sp-tui-restore ─────┐
sp-session-cwd ──────────(used by sp-pane-sessions' resolve, no hard order)               │           │
                                                            └──► sp-desktop-panes ──► sp-desktop-restore ─┤
machine-switcher batch merged to main ─────────────────────────────┘ (gates both desktop subtasks)   │
ms-command ──────────────────────────────────────────────────────────► sp-commands (after both UIs) ──┴──► sp-qa
```

- **Can start now**, from `origin/main`, with no overlap with the machine-switcher batch: `sp-layout`, `sp-session-cwd` (in parallel), then `sp-pane-sessions`, `sp-relay-panes` and `sp-palette-menus`. These touch `shelbi-session`, `shelbi-proto`, `shelbi-client`, `shelbi-app/src/panes/`, `shelbi-app/src/session/`, `quit.rs` and the relay.
  - `ms-model` and `ms-listing-open` touched `shelbi-app/src/launch/{ssh,link,recent}.rs`. `sp-pane-sessions` touches only `launch/shell.rs` there.
- **The TUI track** (`sp-tui-split`, `sp-tui-restore`) can run while the machine-switcher batch is still in flight. Its only shared file is the TUI's `shell/mod.rs`, where `ms-command` adds one arm.
- **The desktop track must wait for the machine-switcher batch to merge.** `sp-desktop-panes` and `sp-desktop-restore` edit `desktop/src/app.rs` (`ShelbiWindow`, `teardown_project`, `switch_to_key`, `close_window`, focus routing, quit), `window_state.rs` and `app_tab_tearoff.rs`. Those are the files `ms-window-machine`, `ms-machine-scope`, `ms-switcher-ui` and `ms-machine-screens` are reshaping now, and the batch is stacked on `jlong/machine-switcher`.
  - Cutting from `main` before that merges would mean redoing the `PaneSet` hooks against a different `ShelbiWindow`.
  - The two desktop subtasks also run one after the other, not in parallel: both edit `app.rs` and `panes/set.rs`.
- **`sp-commands` runs alone** after both UIs and after `ms-command`. It edits the command registry, both clients' exhaustive matches, both smoke tests and `menus/tree.rs`.
- **Parallel with care**: `sp-relay-panes` and `sp-palette-menus` (different crates). `sp-tui-split` and `sp-relay-panes` (none shared).
