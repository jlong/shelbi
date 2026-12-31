# Desktop machine switcher

## Summary

One desktop window can move between this Mac and the remote machines Shelbi is connected to. A **machine switcher** at the far left of the tab bar (right after the traffic lights) names the window's machine and opens a menu of machines: this Mac, then connected and recent remotes. Picking one moves the window there: its tabs become that machine's projects, and switching back restores the tabs it had. The switcher shows only while a remote is in use; otherwise the tab bar is exactly as today. The New tab lists recent remote **machines** on its right side.

The user asked for this to be really robust, so most of this plan is the audit of today's remote-window code and a decision for each edge case, made before anyone writes code.

Designs: Figma `pu3hxHgWoCDPCzJ4u6zTQK`, nodes `2952:13153` (switcher closed, Dark), `2952:33504` (switcher open, Dark) and `2952:26308` (the switcher component sheet, Light: rest and open states and the three-dot popover). Renders are in `~/.shelbi/projects/shelbi/scratch/machine-switcher/`.

## User decisions (2026-12-11, settled)

Recorded verbatim from the task. What a remote's tabs are has changed since: they are what is open on it, each time it is connected (2.3, `remote-opens-what-is-open`, 2026-12-30).

- **Tabs per machine.** When a window switches to a remote, its tabs become **that remote's own projects**: the set last open on that machine in this window, or else what the remote lists as its projects. Switching back to the local machine restores the local tabs. Each machine keeps its own tab set per window.
- **Per window.** Each window picks its machine on its own. One window can be on devbox while another is on mac1.
- **Switcher list = connected + recent.** Connected remotes get a green dot and recent ones that aren't connected get a hollow dot. Picking a hollow one connects it, then switches. The switcher appears once any remote is connected (in any window? decide and justify) and hides again when none are.

Addendum (from the user after dispatch, folded in below): the component sheet `2952:26308` adds a **red** dot (error, can't connect) beside green and hollow, and a rest state (no background) and a pressed/open state (gray pill). Light and Dark must both work.

## 1. Audit: where the code is today

### 1.1 The brief's starting invariant is out of date

The brief says "a window's tabs are one machine's projects, so a remote project opens its own window". That was true until **#2325 "one window mixes local and remote project tabs" (717cbc77, 2026-11-17)**. Since then:

- A tab id is a `ProjectKey` string (`web`, `devbox:web`): `desktop/src/project_tabs.rs` `tab_id` (L72) / `tab_key` (L79, split at the last `:`), `has_host` (L149).
- `ShelbiWindow.hosts: BTreeMap<String, HostTabs>` (`desktop/src/app.rs:1518`) holds per-host state for **every** host the window has a tab on: `HostTabs { remote: Option<RemoteWindow>, bar: Option<RemoteBar>, changed, opening: HostOpening, _watch }` (app.rs:1491-1508).
- The selected tab's host drives the title, the foot bar and the changed screen (`shown_host` app.rs:1922, `remote()` :1935).
- A remote session picked on the New tab or the Connect dialog opens **as a tab in that window** (`new_tab_chose` app.rs:556, `open_remote_in` app.rs:612). The launch window adds a remote project to the frontmost window. Only with no window at all does `open_remote_window_alone` (app.rs:674) open a window of its own.
- A remote tab shows a muted `devbox ·` before its label (`tab_bar.rs:804-812`, selector `tab-host-<id>`).

**So this feature reverses #2325's mixing**, not the older one-window-per-remote rule: a window is on one machine at a time again, but it keeps a tab set per machine and can switch. That is what decision 1 asks for. Most of #2325's plumbing is reused (per-host state, pending tabs, `ProjectKey` tab ids, routing through `open_remote_in`). Behaviour that changes is listed in 1.8.

### 1.2 Connections (`crates/shelbi-app/src/launch/link.rs`, `remote.rs`, `remote_window.rs`)

- **One `HostLink` per host string, app-wide**: `HostLink::shared(host)` (link.rs:281-294) keeps a process-global `HashMap<String, Weak<HostLink>>`. The desktop reaches it through the `HostLinks` global (`views/remote_session.rs:53-77`, also the test seam). The link lives while some `Arc` holds it; today only windows' `HostTabs.remote` do, so **a host's connection ends when the last tab on it closes** (`forget_idle_hosts`, app.rs:1982). Dropping the last `Arc` kills the `ssh … shelbi relay` child (`link.rs:220-224, 401-404`).
- **`HostLink` has no state enum and no subscription.** Effective states: down (`current == None`), up (`live()` Some), failed-cooling (`opening = Some(err)` under `REOPEN_PAUSE` 1s), sign-in refused (`AuthFailed{asked:true}`, held until `allow_sign_in`). "Daemon stopped" and "no longer native" are not link states; they come back from the caller's `check` closure.
- **Every window polls every host it has tabs on**: `watch_host` (app.rs:2014) loops every `REMOTE_WATCH` = 3s (app.rs:1472) through `RemoteWindow::keep_up` (app.rs:1400) and `host_kept` (:2048). Two windows on devbox run two watches over one link, and keep separate `bar`/`changed` state that can disagree for up to 3s.
- **Errors** (`RemoteError`, `launch/remote.rs:90-131`): `InvalidHost`, `Unreachable{host,reason}`, `AuthFailed{host,reason,asked}`, `HostKey`, `NoShelbi`, `VersionMismatch{local,remote}`, `DaemonStopped`, `NoLongerNative{message}`, `Failed(String)`. `RemoteWindow::refusal` (app.rs:1412) keeps only `DaemonStopped`, `NoLongerNative` and a refused sign-in; everything else means "keep trying, silently".
- **Bug found**: a relay that finds no Shelbi exits 127 with "Shelbi isn't installed…", which matches no marker in `classify_ssh_failure` (`ssh.rs:728-749`) and surfaces as `Unreachable` (`link.rs:150-153`), not `NoShelbi`. Fixed in `ms-model`.
- **Timings**: relay ping 10s, unreachable after 30s silent (`shelbi-client/src/relay.rs:74,78`); ssh `ConnectTimeout=10`, `ServerAliveInterval=15`, `ServerAliveCountMax=4`, `ControlMaster=auto`, `ControlPersist=600` (`ssh.rs:69-83`); hello `STEP_DEADLINE` 25s (`link.rs:125`); pane reconnect 500ms doubling to 8s (`session/reconnect.rs:30-37`).
- **The decision** (`ssh.rs:264-341`, `remote_window::choose` :81, `reconnect_check` :108): native only when the far version equals this build exactly and `NativeCapability{relay,control,query}` matches; otherwise the terminal window. A host that changes later refuses with `NoLongerNative` and the tab shows "Shelbi on devbox changed" with Reopen (`bootstrap::render_remote_changed`).
- **No sleep/wake handling** anywhere in `desktop/`; recovery is the 3s poll plus the refresh loop's reconnect wake (`refresh.rs:342-347`).
- **Hosts are keyed by the string the user typed** (`validate_host`, remote.rs:141-152). No `ssh -G`, no canonical name. `devbox`, `jlong@devbox` and a second alias for the same box are three hosts, three links, three relays (they share one ControlMaster underneath, because `r-%C` hashes the resolved target).

### 1.3 Recents (`crates/shelbi-app/src/launch/recent.rs`)

- `RecentRemotes` stores **one entry per host+user+project** (`RecentRemote { session: RemoteSession, last_connected }`, :23-27) in `<SHELBI_HOME>/recent-remotes.json` as `{"sessions":[…]}`, newest first, deduped by `same_session`, capped at `MAX_RECENT_REMOTES = 8` (:19). Atomic writes (:111-124).
- Only writer: `launch::connect_remote` (`crates/shelbi-app/src/launch.rs:315-324`), from the Connect dialog, a launch-screen Reconnect, the TUI launch screen and `shelbi remote`. **A native open, a restore and a reopen never record a recent.**
- `forget()` (:103) exists; nothing calls it outside its tests. There's no UI to remove a recent.
- With the 8-session cap, one busy host with 8 projects pushes every other machine off the list.

### 1.4 Tabs, windows and restore

- `ProjectTabs { order: Vec<String> }` (project_tabs.rs:94). `NEW_TAB = "/new-tab"` always last; shell tabs `"/shell/…"`; `keys()` (saved) leaves both out. Selection isn't in `ProjectTabs`: it's `ShelbiWindow.project`/`project_handle` plus the `chooser`, `new_tab`, `shell`, `pending` flags.
- `reconcile_holding(open, current, held, elsewhere)` (project_tabs.rs:265-289) follows **this Mac's** open set; remote tabs are never dropped by it. `elsewhere` is every other window's `order` (app.rs:5923-5943), so a project tabbed in another window isn't added here.
- `WindowState` (window_state.rs:106-132): frame, display, sidebar, pane width, `tabs: Vec<ProjectKey>` (local = bare string, remote = `{"host","name"}`). `Slot { project: Option<ProjectKey>, open, state }` (:181), all in `~/.shelbi/desktop-windows.json`. No versions; compatibility is `serde(default)` plus fix-ups. Per-project view state is `desktop-view.json` under `ProjectKey::state_dir()` (`~/.shelbi/remote/<host>/<name>/` for remote ones).
- Restore (`main.rs:462-477`, `app::open_launch_windows` app.rs:285): remote slots always restore; a remote selected tab opens `Opening::Blank` then `switch_to_key` → `show_pending` (app.rs:2257) → `open_host` (:2297, `decide_with` off-thread) → `host_decided` (:2328): native adopts the host; anything else is `HostOpening::Failed(line)` with Try Again (`bootstrap::render_remote_unopened`). Unselected restored remote tabs are just labels until picked.
- `teardown_project` (app.rs:3564) closes overlays and dialogs, hides the chat and workspace (their sessions detach; the daemon's keep running). `close_remote_panes` (app.rs:2094) is a guarded call to it. This is the switch teardown the machine switch reuses.
- **Shell tabs** (`views/shell_tab.rs`) are local login shells; each `ShellTab` stays attached while its tab exists, shown or not, so the shell keeps running in the background.

### 1.5 The tab bar (`desktop/src/views/tab_bar.rs`)

- Root `#tab-bar`, 52pt (`TAB_BAR_H`). Left to right: `tab-bar-drag-lead` (`LEAD_X` = lights + 17 = 96 on macOS, 17 on Linux), the sidebar toggle (only while the sidebar is hidden), then the strip (`flex_1 min_w_0`): a measured `strip_origin` probe (`layout.first_x`), a 1pt leading rule, tab + rule per tab, the `+` slot (53), `tab-bar-drag-end`.
- Tabs shrink (`min_w_0`, labels truncate), no scrolling or overflow menu; `TAB_MAX_W` 240.
- Tokens: label `Type::BaseMedium` + `foreground`; selected tab `canvas`; rules `divider`; host marker `muted`. **No pressed state anywhere in the bar.**
- Popover pieces to reuse: `TabMenu` state + `render_tab_menu_layer` (L991, `placed(anchor, body)` in `deferred(..).with_priority(1)`, `menu_phase` slide/fade with `motion::MENU_IN`), `theme::style::Anchor`, `views/project_menu.rs` rows (`heading`, `dot`, `divider`, `add_row`).
- Several tests hard-code the first tab's left edge as `LEAD_X + 1.0` (`app_tabs_tests.rs:75,130,736-738`, `app_column_tests.rs:1185-1247`). A switcher before the strip moves it; the tests must read `first_x` instead.

### 1.6 The New tab and the launch screen (`desktop/src/views/launch.rs`)

- `LaunchView` with `Host::{Window, Tab}` (L151); `in_tab` (L323) is built by `open_new_tab` (app.rs:3322) with `new_tab_deps` (app.rs:3542). Left: welcome, Add project, Connect to remote, Open Shell (tab only). Right (`render_lists`, L655-776): **Projects on this Mac**, then **Recent remote sessions** (one card per host+project, subtitle `user@host:path`, trailing Connect).
- Data is `LaunchModel { projects, remotes }` (`crates/shelbi-app/src/launch.rs:97-160`): `shelbi_state::list_projects()` plus `RecentRemotes::load()`. The TUI launch screen reads the same model.
- A recent row's Connect runs `connect_remote` then `deps.remote(session)` → `new_tab_chose(NewTabChoice::Remote)` → `open_remote_session_in` → native `open_remote_in(.., into)` or the terminal window.
- Connect dialog (`views/connect_remote.rs`): only `ConnectDialog::new` (empty host); `type_host` is test-only; `ConnectFlow.error` has no setter. Prefilling a host and an error needs new API.

### 1.7 Everything else that is host-aware today

- **Palette and File ▸ Open Project**: already scoped to the selected tab's machine (`refresh_palette_inputs` app.rs:2727, `read_remote` :1186, `RemoteWindow::project_ids` :1353). `CommandModel.open_others` spans all tabs across hosts (app.rs:2648).
- **Close Others** (`confirm_close_other_projects` app.rs:6365) closes every other tab whatever its host, each through its `QuitFar` route (app.rs:1031).
- **Close Project**: `after_quit_project` (app.rs:3864) is broadcast to every window by `project_quit_landed` (:6503).
- **Notifications** (`desktop/src/notify.rs`): tag `shelbi/<project>/…` where a remote project is `host:name`; one tracker per window for the shown project only. Click routing `open_notice_tag` (app.rs:457-487): a window showing it, else a window with the tab, else nothing for a remote key, else the frontmost window for a local one.
- **⌘1–9**: `select_tab(n)` (app.rs:6042) over `tabs.nth(n)` (all tabs, New and shell tabs included).
- **Drag and tear-off** (`app_tab_tearoff.rs`): the receiver `adopt_host`s the giver's `RemoteWindow` (same link); tear-off opens a window on the tab's host; Move to Window lists every window.
- **Menus** (`desktop/src/menus/tree.rs`): Window menu is Minimize/Zoom plus AppKit's window list; Shelbi ▸ Connect to Remote Session… (:626); `place()` (:508) and `command_unavailable` (`remote_window.rs:211`) are exhaustive over `CommandKind`.
- **Sidebar** `RemoteBadge { address: user@host, connected }` (app.rs:8529).
- **TUI**: no window, tab or host concept; a remote project is the far TUI over `ssh -t` (`shelbi-tui/src/shell/remote_session.rs`).
- **Tests to start from**: `app_remote_tests.rs` (19 tests), `app_mixed_tabs_tests.rs` (10), `app_new_tab_tests.rs` (19), `app_connect_tests.rs` (2). `remote_fixture.rs` `FarHost` is one fixed host (`HOST="devbox"`, `PROJECT="far"`); the switcher needs two or more.

### 1.8 Behaviour that changes

| Today | After |
|---|---|
| A remote project picked on the New tab, the Connect dialog or the launch window opens as a **tab beside local ones** in that window (#2325). | It **moves the window to that machine** (its tab set there, plus the picked project selected). The launch window opens or raises a window on that machine. |
| A window mixes local and remote tabs; saved state lists them together. | A window is on one machine; its other machines' tab sets are saved but hidden. Old mixed saves split by machine on load (section 2.4). |
| A remote tab shows `devbox ·` before its label. | The marker goes: every tab in the bar is on the machine the switcher names. The drag ghost loses it too. |
| A host's link closes when its last tab closes. | A connected machine's link is held app-wide until the user disconnects it or quits (section 3). |
| Each window watches each host it has tabs on (3s), with its own bar and changed state. | One watch per machine, app-wide; every window on the machine shows the same state. |
| New tab right panel: Projects on this Mac, Recent remote sessions (host+project). | Projects on *the window's machine*, then **Remote machines** (one row per machine). |
| Close Others closes every other tab in the window, any host. | Only the current machine's tabs. |
| Drag a tab into any window's bar. | Only into a window on the same machine. |
| A remote notification with no tab anywhere does nothing. | It switches a window that has the tab saved, or opens a window on that machine. |
| No way to remove a recent remote. | Remove from Recents on a machine row (switcher, New tab). |

## 2. Model

### 2.1 Machine identity

- `MachineId` (new, `crates/shelbi-app/src/launch/machines.rs`): `Local` or `Host(String)`, where the string is the ssh destination exactly as the link uses it today (`HostLink::shared` key). Keying stays the raw string: changing link keying is out of scope and risky.
- **Display name**: `Local` shows this Mac's short host name (`gethostname`, trailing `.local` dropped), as Figma's `mac1`. A host shows `remote_window::bare_host` (no `user@`): `devbox`. When two recent hosts have the same bare name (`jlong@devbox`, `root@devbox`), both show their full `user@host`. VoiceOver labels: "This Mac, mac1", "devbox, connected".

### 2.2 App-wide machine registry (one per app)

A gpui `Entity<MachineRegistry>` set as a global at startup (`desktop/src/machine_registry.rs`, new), over a toolkit-free core in `shelbi_app::launch::machines`. Windows `cx.observe` it.

Per remote machine it keeps:

```rust
struct MachineEntry {
    id: MachineId,                    // Host(..)
    held: bool,                       // the user connected it and hasn't disconnected
    ever_connected: bool,             // reached Connected at least once this run
    status: MachineStatus,            // below
    status_since: Instant,
    link: Option<Arc<HostLink>>,      // the strong hold while held
    listing: Option<RemoteListing>,   // last good listing (projects, user, version)
    connector: Arc<dyn RemoteConnector>,
    _watch: Option<Task<()>>,         // the one link watch for this machine
}

enum MachineStatus {
    Recent,                           // not held: hollow
    Connecting,                       // first connect in flight: yellow
    Connected,                        // link up, native: green
    Reconnecting,                     // was up, link down, retrying, < RECONNECT_GRACE: yellow
    Error(MachineError),              // red
}

enum MachineError {
    Unreachable { retrying: bool },   // link down past the grace, or a first connect that failed
    SignIn { asked: bool },           // AuthFailed
    HostKey,
    NoShelbi,
    NotNative { notice: String },     // VersionMismatch, or the decision's Fallback (other version/protocols)
    Changed { notice: String },       // NoLongerNative after it was native
    DaemonStopped,
    Failed(String),
}
```

- **The registry owns the strong `Arc<HostLink>` while a machine is held**, so a window switching away doesn't drop the connection and the switcher keeps showing it. Windows still clone `RemoteWindow` (same `Arc`) for their handles.
- **One watch per machine**: `watch_host`/`host_kept`/`host_changed` move from `ShelbiWindow` into the registry, same 3s cadence, same `reconnect_check` (never starts the far daemon). `start_far_daemon` and `sign_in_to_far_host` become registry actions. `HostTabs.bar`/`changed` move to the registry, so every window on the machine shows the same thing at the same time. `HostTabs` keeps only `remote` and `opening`.
- **Single-flight connect**: `connect(id)` while `Connecting` joins the one in flight. Both windows that asked get the result.
- **Listing refresh**: on connect, on every reconnect (the check already reads one), on switching a window to the machine, and on opening a New tab on it. Never periodic.
- **Held** starts on any user connect (switcher, New tab, Connect dialog, restore) and ends on Disconnect or quit. One exception: an entry that never reached Connected stops being held as soon as no window is on it, so a mistyped or off machine doesn't keep the switcher up. It drops back to `Recent` (hollow).
- **Grace**: `RECONNECT_GRACE = 60s`. A held, connected machine whose link drops is yellow for up to 60s, then red ("Can't reach devbox. Still trying."), with retries backing off from 3s to 30s. The grace keeps a short Wi-Fi drop or a wake from sleep from flashing red.
- **Wake**: the watch loop notes a wall-clock jump of more than 10s between ticks (works on macOS and Linux with no OS hook) and, on macOS, `NSWorkspaceDidWakeNotification` too; either probes every held link at once instead of waiting for the 30s relay silence.

### 2.3 Per-window machine and tab sets

New fields on `ShelbiWindow` (model in `desktop/src/machine_tabs.rs`, toolkit-free and unit-tested):

```rust
machine: MachineId,                              // the window's machine
away: BTreeMap<MachineId, MachineTabs>,          // the sets of machines it isn't on
struct MachineTabs { tabs: ProjectTabs, selected: Option<String /* tab id */> }
```

- **`self.tabs` stays the current machine's set.** The tab bar, drag, the tab menu and ⌘1–9 keep working on it unchanged, so they're scoped to the machine for free.
- **Invariant**: every project tab in `self.tabs` is on `self.machine` (`tab_key(id).host()` matches). Shell tabs and the New tab belong to the machine they were opened on. A `debug_assert!` in `tabs_changed` checks it, and `ProjectTabs::insert` refuses a key from another machine.
- `hosts` keeps its type, but holds at most the current machine's entry. `forget_idle_hosts` already drops the rest once `self.tabs` has no tab on them. Collapsing it to an `Option` is a later cleanup, not part of this plan.
- **Switch** (`ShelbiWindow::switch_machine(to)`), in order:
  1. Close the switcher popover, the tab menu and any overlay; `remember_view_state`; `teardown_project` (the panes detach; local and far daemon sessions keep running).
  2. Park the current set: `away[from] = MachineTabs { tabs: take(self.tabs), selected }`. Shell tabs ride along: their `ShellTab`s stay attached in `self.shells`, so a local shell keeps running while the window is on devbox.
  3. Load the target set: `away.remove(to)`. The first time on a remote since it was connected, it is matched to **what is open there** (below). For `Local`, the local reconcile as today.
  4. Select the tab selected there after a match, else the saved selected tab, else the first. That's `switch_to_key`, which needs the host's `RemoteWindow`: the window adopts it from the registry. If the machine is still connecting or in error, the window goes to its **machine screen** (section 4.3) and the tabs are drawn but not opened.
  5. Title, `record_slot`, `sync_menus`, focus the main area (as a tab switch does).
- **Selected tab per machine** is `MachineTabs.selected`, restored on switch back.
- **What is open there** (`remote-opens-what-is-open`). Each time a remote is connected, a window's tabs on it become the projects and shells open in that machine's own app, in its order, with its selected tab selected. With nothing open there, that is a New tab. It happens once per connect: connecting, connecting again after a Disconnect, and restarting the app on a remote, where the saved tabs show until the machine is up. A switch away and back while it stays connected, a listing read again, and a link that dropped and came back move nothing.
  - **Shells** attach to the sessions already running there, splits included. None is started. One whose session has ended is left out. The listing has each shell's session, label and layout, and one order for projects and shells (`RemoteListing.shells`, `open_tabs`, `open_selected`).
  - **Shells opened from here** aren't in that machine's app. They come after its tabs, in the order they had here, while their sessions run. One closed here doesn't come back.
  - **Order.** The remote's. Dragging moves a tab until the next connect and isn't saved. An old `desktop-tab-order.json` is left alone and not read.
  - **Several windows there**: each window's tabs in turn. **Several windows here**: a tab another window has on that machine isn't added to this one.
  - **While it connects**, a tab the user moves to stays selected if it is still open there, and a project they open stays.
  - **An older Shelbi there** gives its open projects, in its order when it has one, and no shells. A project that isn't open never gets a tab.

### 2.4 Saved state and migration

`WindowState` gains, both `serde(default)`:

```rust
machine: Option<String>,          // None = this Mac, Some(host)
away: Vec<SavedMachineTabs>,      // { host: Option<String>, tabs: Vec<ProjectKey>, selected: Option<ProjectKey> }
```

- `tabs` keeps meaning "the current machine's tabs", so an older build reading the file sees a valid one-machine window (it drops `away` on its next save, which is acceptable for a downgrade).
- A list, not a map, so no host string (even one named `local`) collides with a reserved key.
- **Migration of a #2325 mixed window**: a file with no `machine` field whose `tabs` mix machines is split on load: the current machine is the machine of `Slot.project` (the selected tab), else this Mac; that machine's tabs stay in `tabs`; each other machine's tabs go to `away` in their saved order. `selected` for an away set is its first tab. Pure function `window_state::split_by_machine`, unit-tested with today's saved shapes.
- New tabs are never saved. Shell tabs are, each machine's with its panes, and which of them are that machine's own (`far_shell_tabs`, `there`).

### 2.5 Restore when the remote can't be reached

**Decision: restore the window onto its remote, in the connecting state, and never fall back to local by itself.** The window opens with that machine's saved tabs in the bar, the switcher showing the machine with a yellow dot, and the main area showing "Connecting to devbox…". If the connect fails, the dot turns red and the machine screen shows why, with its action and a secondary **Switch to This Mac**.

Why: the window keeps the tabs the user left, nothing moves while it can't be reached, and local is one click away. This is #2325's pending-tab behaviour (an unreachable host never holds up the window) applied to a whole machine. Falling back to local with a notice would put the window's local set in front while its remote set waits, invisibly, for a connection nothing is retrying.

At launch the registry connects each machine some restored window is on, once (single-flight), off the UI thread. Machines that were held but no window was on them are **not** reconnected; they show as hollow recents. So relaunch makes ssh connections only to machines a window needs.

### 2.6 Recent machines

**Decision: extend `recent-remotes.json` with a machine list; derive it from sessions when absent.** No new file.

```json
{ "sessions": [ … as today … ],
  "machines": [ { "host": "devbox", "last_connected": "2026-12-11T…Z" } ] }
```

- `RecentRemotes::machines()` returns the union of `machines` and the hosts of `sessions`, newest `last_connected` first, deduped by host string, capped at **8 machines** (separately from the 8 sessions). An old file (no `machines`) yields the hosts of its sessions, so there's no migration step. Older builds and the TUI ignore the new key: `RecentRemotesFile` doesn't deny unknown fields (verify in `ms-model`, and add a test).
- `remember_machine(host, now)` is called on **every** successful machine connect: switcher, New tab, Connect dialog, restore. Today a native open never records anything.
- `forget_machine(host)` removes the machine and all its sessions (else it reappears from them). It backs **Remove from Recents**, offered only when the machine isn't held.
- **Ordering in the switcher and the New tab**: by recency, never by status, so rows don't jump while a menu is open.
- **Aliases for one box**: shown as separate rows for now (they're separate links today). Dedupe through `ssh -G` (resolved user, hostname, port) is open question 8.

## 3. Connection lifecycle and the dot

### 3.1 States and the dot

| Machine state | Dot | Switcher label | What a window on it shows |
|---|---|---|---|
| This Mac | green, always | `mac1` | Today's window. Local daemon trouble is bootstrap's screen, as today. |
| Recent (not held) | hollow gray ring | (only in the menu) | n/a: picking it connects |
| Connecting (first connect) | yellow | `devbox` | Machine screen "Connecting to devbox…" with elapsed seconds and **Switch to This Mac**. Its saved tabs show in the bar. |
| Connected | green | `devbox` | The selected tab's project, natively |
| Reconnecting (< 60s) | yellow | `devbox` | The project as last drawn. Panes show their own reconnect notice; reads pause. No modal. |
| Error: Unreachable, still retrying (≥ 60s) | red | `devbox` | Machine screen "Can't reach devbox", Shelbi is still trying, **Try Now** |
| Error: Unreachable, first connect failed | red | `devbox` | Machine screen with the ssh reason, **Try Again** |
| Error: SignIn | red | `devbox` | Machine screen + **Sign In** (`allow_sign_in`). Today's foot bar becomes this screen. |
| Error: HostKey | red | `devbox` | "devbox's host key isn't trusted", with how to check it (`ssh devbox` in a terminal) + **Try Again**. Shelbi never accepts a key itself. |
| Error: NoShelbi | red | `devbox` | "Shelbi isn't installed on devbox" + Install instructions link + **Try Again** |
| Error: NotNative | red | `devbox` | The version line ("Shelbi on devbox is 0.12.1 and this Mac has 0.13.0") + the host's projects, each **Open in Terminal View** |
| Error: Changed | red | `devbox` | "Shelbi on devbox changed" (today's screen) + **Reopen**, which decides again and lands on NotNative or Connected |
| Error: DaemonStopped | red | `devbox` | "Shelbi isn't running on devbox" + **Start Shelbi** (only on that click, as today) |
| Error: Failed | red | `devbox` | The message + **Try Again** |

- Yellow is the existing `icon_yellow` token (the sidebar's reconnecting host dot uses yellow already). It's static, no pulse.
- Red is a new `icon_red` token from Figma `icon/red` (`#f21478` Light); its Dark value is read from the Dark mode of the same variable, and both pairings are checked in `theme/contrast.rs`.
- Every machine screen also offers **Switch to This Mac** and keeps the tab bar, so the user can always leave.

### 3.2 Clicks on a machine (switcher row or New tab row)

| Row | A click… |
|---|---|
| The window's machine (✓) | closes the menu |
| This Mac | switches the window to local |
| green | switches |
| yellow | switches; the window shows the state above |
| **red** | **switches the window to the machine and retries now**; the machine screen shows the error and its action while the retry runs and replaces it when it lands. The error belongs to the machine, and the screen has the one fitting action and keeps the tabs. The Connect dialog only opens (prefilled with the host and the error) for HostKey, NoShelbi and Failed, from the screen's **Change Host…** secondary button, because only there might the user want a different address. |
| hollow | connects and switches at once: the window goes to "Connecting to devbox…" immediately (so the latency is visible and the user can leave), then to the tabs or the error |
| Connect to remote | the existing Connect dialog in this window; on success the window switches to that machine with the picked project's tab selected |

### 3.3 Disconnect

- **Disconnect** (row context menu in the switcher and the New tab, and the palette's "Disconnect from devbox") lets go of the machine: every window on it switches to this Mac (keeping its devbox set in `away`; the next connect matches it to what is open there, 2.3), the registry drops its `Arc`, the relay ends, the dot turns hollow. Far agents and sessions keep running. No confirmation is asked, since nothing is lost.
- Quitting the app is an implicit disconnect of everything (links drop with the process; `ControlPersist=600` keeps the ssh master around for up to 10 minutes, as today).

### 3.4 When the switcher shows

**Decision: app-wide.** The switcher shows in **every** window while the registry holds at least one remote (Connecting, Connected, Reconnecting or Error) **or** any window is on a remote. It hides in every window when neither is true.

Why app-wide: a connection is app-wide (one `HostLink` per host, held by the registry), so a window on mac1 must be able to jump to the devbox another window connected without reconnecting. A per-window rule would make the tab bar's left edge differ between windows of one app for no reason the user can see. Hiding only when nothing remote is held keeps the user's rule ("hides again when none are").

- The switcher never hides while its menu is open (the hide waits for the menu to close).
- Appearing or hiding shifts the tabs right or left by the switcher's width. It slides with the tab-bar motion tokens; under Reduce Motion it jumps.

## 4. Switching

### 4.1 Teardown and rebuild

`switch_machine` (2.3) reuses the project-switch teardown (`teardown_project` via `remember_view_state`), exactly what a tab switch does today. Nothing is torn down that a tab switch keeps. The target machine's views are built lazily as on a tab switch (chat first). Async completions that land after the window moved check `self.machine` (and `shows_key`), never an epoch counter, as `dt-remote-notice-bogus-project` established.

### 4.2 What survives a round trip

- **Local project terminals**: the panes detach and the local daemon's sessions keep running; on switch back the chat and workspace reattach. Test: `local_sessions_survive_a_round_trip_to_a_remote`.
- **Local shell tabs**: kept attached in `self.shells` while away; the shell keeps running, and its exit while away closes its tab in the away set. Test: `a_shell_tab_keeps_running_while_the_window_is_on_a_remote`.
- **Far sessions**: likewise detach and keep running on the far daemon.
- **The New tab**: belongs to its machine's set in memory (never saved), and comes back on switch back.

### 4.3 The machine screen

One renderer, `bootstrap::render_machine_screen(machine, status, tab)`, in place of the shell area while the window's machine isn't Connected (and on the selected tab of a Connected machine whose project is gone; see 6.6). It replaces `render_remote_opening`, `render_remote_unopened` and `render_remote_changed`, and the `RemoteBar` foot bar becomes the Stopped and Sign In variants of it. Selector `machine-screen`, plus `machine-screen-action`, `machine-screen-local`, `machine-screen-change-host`.

```
 ● ● ●  [● devbox ⌃⌄] │ ● Shelbi │ ● api │ +
 ─────────────────────────────────────────────────────────────
                    ⚠  Can't reach devbox
        Shelbi lost its connection to devbox 2 minutes ago
        and is still trying. Check that it's on and answers
        over SSH.

              [ ↻ Try Now ]   [ Switch to This Mac ]
```

### 4.4 Latency targets

- **Switch to a Connected machine, or to this Mac**: the tab bar, the switcher and the skeleton sidebar paint on the next frame, with no blocking work on the UI thread (the registry and `away` are in memory; the listing is cached). The board and chat then load as on a tab switch. Pinned by a test asserting `switch_machine` does no ssh (FakeRemote's `connected()` count unchanged) and paints the target's tabs in the same update.
- **Switch to a hollow machine**: "Connecting to devbox…" on the next frame with an elapsed counter from 3s; worst case red after ssh `ConnectTimeout` 10s plus the 25s step deadline. Switch to This Mac works throughout.

## 5. The New tab

### 5.1 Decision: the New tab is the window's machine

- **Left list**: "Projects on mac1" or "Projects on devbox": the window's machine's projects (local: `list_projects()`; remote: the registry's listing). Picking one opens it as a tab here (`switch_to_key`).
- **Right list**: "Remote machines": one row per recent machine (2.6), the window's current remote excluded, with **This Mac** first when the window is on a remote.
- **Picking a local project from a remote window's New tab**: the remote New tab doesn't list local projects. Picking **This Mac** switches the window to local, and the local New tab is one ⌘T away. A ⌥-click or the row's context menu **Open in New Window** opens a new window on that machine instead. This keeps one meaning for a pick ("this window goes there").
- **Connect to remote** (left column) behaves as the switcher's (3.2).
- **Open Shell** opens on the window's machine (`remote-shells`, 2026-12-23): on a remote it reads "Open Shell (on devbox)", and the palette's three Open shell commands open there too (open question 6).
- The launch window (`Host::Window`, no project window yet) shows the same "Remote machines" list; picking one opens or raises a window on that machine.
- New Window (⌘N) from a remote window opens a window **on the same machine** on its New tab. ⌘T adds the New tab to the current machine's set.

### 5.2 Wireframe (no Figma yet; built from "Startup · Projects and remote sessions" 2539:10949)

Same 900×620 frame, left column 320 wide, right panel 580 with 32 insets, the same `card` rows (60 tall, 4 apart), section headings in `muted`.

On this Mac:

```
┌──────────────────────────┬─────────────────────────────────────────────────────┐
│                          │                                                     │
│                          │  Projects on mac1                                   │
│   Welcome to Shelbi      │  ┌───────────────────────────────────────────────┐  │
│   Open a project on this │  │ ▢  Shelbi                                     │  │
│   Mac or connect to …    │  │    ~/Workspaces/shelbi                        │  │
│                          │  └───────────────────────────────────────────────┘  │
│   [ + Add Project…     ] │  ┌───────────────────────────────────────────────┐  │
│   [ ⇄ Connect…         ] │  │ ▢  ContextStore                               │  │
│   [ >_ Open Shell      ] │  │    ~/Workspaces/contextstore                  │  │
│                          │  └───────────────────────────────────────────────┘  │
│                          │                                                     │
│                          │  Remote machines                                    │
│                          │  ┌───────────────────────────────────────────────┐  │
│                          │  │ ●  devbox                          Connected  │  │
│                          │  │    jlong@devbox · Shelbi, api                 │  │
│                          │  └───────────────────────────────────────────────┘  │
│                          │  ┌───────────────────────────────────────────────┐  │
│                          │  │ ●  mac2                       Can't connect   │  │
│                          │  │    jlong@mac2 · Shelbi isn't running there    │  │
│                          │  └───────────────────────────────────────────────┘  │
│                          │  ┌───────────────────────────────────────────────┐  │
│                          │  │ ○  win1                          [ Connect ]  │  │
│                          │  │    jlong@win1 · last used 3 days ago          │  │
│                          │  └───────────────────────────────────────────────┘  │
└──────────────────────────┴─────────────────────────────────────────────────────┘
```

- A machine row: the dot (16 in a 20 slot, same tokens as the switcher), the display name as title, and a subtitle with the far user and host, then the projects last open there in this window (from `away`), else "last used <relative time>", else the error's short line. Trailing: the status word in `muted` for held machines (Connected, Connecting…, Reconnecting…, Can't connect), a **Connect** button for hollow ones. The whole row clicks (today only the button does) and Return picks the selected row.
- Row context menu: Open in New Window, Disconnect (held), Remove from Recents (not held).
- Empty: with no recent machines the section is just the heading and one line, "Machines you connect to show here.", under it.

On devbox (a remote window's New tab): the left column's Open Shell reads "Open Shell (on devbox)"; the right panel reads

```
│  Projects on devbox                                 │
│  [ ▢ Shelbi        ~/Workspaces/shelbi          ]   │
│  [ ▢ api           ~/src/api                    ]   │
│                                                     │
│  Remote machines                                    │
│  [ ●  This Mac · mac1               Switch      ]   │
│  [ ●  mac2                          Connected   ]   │
│  [ ○  win1                          [Connect]   ]   │
```

Selectors: `launch-machines`, `launch-machine-<i>`, `launch-machine-<i>-dot`, `launch-machine-<i>-connect`, `launch-machine-local`.

## 6. Everything scoped by machine

### 6.1 Palette, project switcher, File ▸ Open Project
Already scoped to the shown machine (1.7); after this change that's the window's machine. Added: a **Machines** group in the palette with "Switch to <machine>" for each machine but the current one, "Connect to Remote Session…" and "Disconnect from <machine>" for held ones. The empty-state chooser (`switcher_rows`) lists the window's machine's projects.

### 6.2 Menus
- View ▸ **Switch Machine…** (opens the switcher; ⇧⌘M on macOS, Ctrl+Shift+M on Linux; see open question 7). It's in the menu only while the switcher shows.
- View ▸ Open in Terminal View: unchanged (needs a remote).
- File ▸ Close All Other Projects: the current machine's tabs only.
- Shelbi ▸ Connect to Remote Session…: unchanged, now switches the window (3.2).
- AppKit's window list: titles already name the remote (`jlong@devbox · api`).

### 6.3 Notifications
Tags keep `host:name`. One tracker per window for its shown project, as today. A click routes (`open_notice_tag`):
1. a window on that machine showing it;
2. else a window on that machine with the tab: switch that tab;
3. else a window with the tab in an `away` set: **switch that window to the machine**, then the tab;
4. else, for a local key, the frontmost window on this Mac (switching the frontmost window to local when none is on it). For a remote key, a new window on that machine with that tab, connecting if needed.
A window is never switched off its machine for a notice about another unless it holds that project's tab in its `away` set.

### 6.4 Tabs: ⌘1–9, Close Project, Close Others, reconcile
- ⌘1–9 index the current machine's tabs (unchanged code: `self.tabs`). The switcher isn't a tab and has no number.
- Close Project quits through the tab's machine (unchanged `QuitFar`). `after_quit_project` also removes the key from every window's `away` sets. A machine's set that ends up empty selects a New tab on that machine.
- Close Others: `self.tabs` only.
- `sync_tabs` `elsewhere`: every other window's `self.tabs` **and** its `away` sets, so a project tabbed in a window that's away on devbox isn't added to another local window and then duplicated on switch back.

### 6.5 Drag, tear-off, Move to Window
- **Decision: refuse the drop into a window on another machine.** The other bar opens no gap (`TabReorder::host` declines when the dragged tab's machine isn't that window's), and a drop there does nothing: the tab stays where it was. A drop outside every bar still tears off into a new window on the tab's machine. Why not switch the target? Switching a window the user is only dragging over would hide all its tabs mid-gesture.
- Move to Window lists only windows on the tab's machine, plus New Window.
- A torn-off remote tab's new window is on that machine; it adopts the registry's link (no new connection).

### 6.6 A remote project removed while its tab is open
On each listing refresh, tabs whose project isn't in the listing: an unselected one is dropped with a flash ("api is no longer on devbox"); the selected one shows the machine screen's **Project gone** variant ("api was removed from devbox") with Close Tab, which moves to the neighbor. A listing that fails to load drops nothing.

### 6.7 Keybinding overlays, title, sidebar
- The far project's keymap overlay loads per project on switch (`load_keymaps`, unchanged).
- The window title is unchanged (`jlong@devbox · api`; pending: `devbox · api`).
- The sidebar's `RemoteBadge` (user@host with dot) stays for now (it's the only place the far user shows); QA decides (open question 10).

## 7. Switcher UI spec

### 7.1 Placement (from 2952:13153)
In `tab_bar.rs` `render`, between the sidebar toggle and the strip (L740-741), so the measured `first_x` keeps the drag and tear-off math right. The slot starts at `LEAD_X` (17pt after the last traffic light on macOS, 17 from the edge on Linux), is `flex_none`, vertically centered in the 52pt bar, and is followed by 8pt plus the strip's existing 1pt leading rule (Figma: a 98pt slot for a 90pt switcher, the rule at 192). The drag-lead region stays left of it so the window still drags from there. Tests that hard-code `LEAD_X + 1.0` move to `first_x`.

### 7.2 The button (from 2952:26308)
- 28 tall, padding 4, gap 4, radius 6 (`theme` radius token 6). Contents: the status dot (16 glyph in a 20 slot), the machine name in `Type::BaseMedium` (Geist Medium 14/18) `foreground`, `chevron-up-down` (Heroicons outline, bundled, 20) in `icon`.
- **Rest**: no fill. **Hover**: `background_hover` (the tab `×`'s hover fill). **Pressed and open**: Figma `surface/depth-20` (`#acb4cf33` Light). Map it to the existing token with that value if there is one, else add `surface_depth_20`. **Keyboard focus**: the app's focus ring.
- Name: at most 160pt, then an ellipsis; the full name is in the tooltip and the accessibility label.

### 7.3 The popover (from 2952:26308 / 33504)
- Anchored 4pt under the button, left edges aligned (`placed(anchor, body)` in `deferred(..).with_priority(1)`, the `TabMenu` layer). Width 236, growing to fit a long name up to 320 (then rows truncate). Fill `canvas`, 1pt border `input_border` (Figma `stroke/dark`, `#acb4cf80` Light), radius 12, vertical padding 8. The slide-and-fade in uses `motion::MENU_IN`, and no motion under Reduce Motion.
- Header rows ("Local", "Remote machines"): padding 4/16, `Type::BaseMedium` in `muted`.
- Machine rows: 36 tall, padding 0/16, gap 8; the dot slot 20 (glyph 16); the name in `Type::BaseRegular` `foreground`, flexing and truncating; the window's machine has a trailing `check` 16 in `icon`. Hover and keyboard highlight: the menu row highlight the tab menu uses.
- Dividers: 1pt `divider`, 8 padding around.
- "Connect to remote": `plus` 20 in `icon` + label, same row metrics.
- Dots: Connected `icon_green` disc (`circle-solid`); Connecting and Reconnecting `icon_yellow` disc; Error `icon_red` disc; Recent `gray` ring (`circle`). Local is always green.
- Rows are capped by the store (8 remotes), so the menu never scrolls.
- Light and Dark: every token above is a theme token with both modes; the Figma sheet is Light, 2952:33504 is Dark. Both get a visual check scene (`ms-switcher-ui`).

Wireframes:

Closed, on this Mac (rest):
```
 ● ● ●   ● mac1 ⌃⌄  │ ● Shelbi │ ● ChartMe │ ● ContextStore │ ● Website │ +
```
Closed, pressed or open (gray pill):
```
 ● ● ●  (● mac1 ⌃⌄) │ ● Shelbi │ …
```
Open:
```
 ● ● ●  (● mac1 ⌃⌄) │ ● Shelbi │ ● ChartMe │ …
        ┌──────────────────────────────┐
        │ Local                        │
        │  ●  mac1                  ✓  │
        │ ──────────────────────────── │
        │ Remote machines              │
        │  ●  mac2          (green)    │
        │  ●  devbox        (red)      │
        │  ●  build1        (yellow)   │
        │  ○  win1          (hollow)   │
        │ ──────────────────────────── │
        │  +  Connect to remote        │
        └──────────────────────────────┘
```
On devbox while it reconnects:
```
 ● ● ●   ● devbox ⌃⌄  │ ● Shelbi │ ● api │ +          (● = yellow)
```
The dot in each state:
```
  ●  green   Connected (and This Mac, always)
  ●  yellow  Connecting, or Reconnecting under 60s
  ●  red     Error: can't reach past 60s, sign-in, host key, no Shelbi,
             other version, changed, daemon stopped, failed
  ○  hollow  Recent, not connected (menu and New tab only; the button never shows it)
```

### 7.4 Keyboard and VoiceOver
- Open: click, ⇧⌘M (Switch Machine…), or Space/Return on the focused button. The button is in the tab bar's focus order before the first tab.
- In the menu: ↑/↓ move the highlight over machine rows and Connect to remote (headers and dividers skipped, wrapping); Return picks; Esc closes and gives focus back to where it was; typing a letter jumps to the next machine starting with it. A click outside closes it.
- Accessibility: the button's label is "Machine: devbox, reconnecting. Switch machine". Rows read "devbox, can't connect", "mac1, this Mac, current". gpui's accessibility on the pinned version is thin; whatever role and label API `elements/` already uses for the tab bar applies, and gaps go on `desktop/docs/parity.md` Known gaps.

### 7.5 Linux, narrow windows, long names
- Linux (`desktop/docs/gpui.md`, Linux and Wayland): no traffic lights, `LEAD_X` 17; Ctrl+Shift+M; the popover is an in-window deferred layer (no `PopUp` window), so Wayland needs nothing special. Checked in `ms-qa` on the Omarchy setup the parity walk uses.
- Narrow windows with many tabs: the switcher is `flex_none` and never shrinks below dot + 3 characters + chevron; tabs shrink as today. Below 480pt wide the name drops to the dot and chevron (the tooltip still names it).
- Long names: ellipsis at 160pt in the button and at the popover's width in rows.

## 8. The TUI

Unaffected. It has no windows, tabs or host model; a remote project there is the far TUI over `ssh -t`. Changes that reach it:

- `CommandKind::SwitchMachine` (`ms-command`) needs a TUI `dispatch_effect` arm: a status line "The terminal client runs on one machine; connect to another with `shelbi remote`." (as `NewWindow` and `OpenShell` are stubbed, `shell/mod.rs:5239/5253`). The registry lists it only when the model says machines are switchable (desktop-only field), so the TUI palette never shows it.
- `recent-remotes.json` gains `machines`; the TUI's `LaunchModel` reads `sessions` as today. A test pins that a file with `machines` still loads in the TUI path.
- `desktop/docs/parity.md`: a Platform differences bullet "Machine switcher: desktop only; the TUI is one machine per terminal", a command walk row for Switch Machine…, and a fix to the stale Windows bullet (L212, "a remote window's notice opens only in that window"). If `CommandModel` gains a public field in `shelbi_app::view`, `parity_doc.rs` requires its row.

## 9. Failure catalog

Test files: `desktop/src/app_machine_tests.rs` (new), `crates/shelbi-app/src/launch/machines.rs` unit tests, `remote_fixture.rs` extended to N hosts (`FarHost::on(host, project)`), and `FakeRemote` knobs (`with_failing_host`, `with_stopped_daemon`, `set_far_version`).

| # | Failure | Expected behaviour | Test |
|---|---|---|---|
| 1 | Host unreachable on first connect (hollow pick) | Window switches to "Connecting to devbox…", then red, machine screen with the ssh reason, Try Again and Switch to This Mac. No retry loop. When the window leaves, the machine drops back to hollow. | `an_unreachable_machine_turns_red_and_drops_to_recent_when_left` |
| 2 | Auth refused (askpass cancelled, `asked`) | Red, Sign In; nothing asks again until Sign In. | `a_refused_sign_in_is_red_until_sign_in_is_pressed` |
| 3 | Auth refused, no key (`!asked`) | Red, line says a key is needed, Try Again + Change Host…. | `a_host_needing_a_key_says_so_and_offers_change_host` |
| 4 | Host key untrusted | Red, explains `ssh devbox` to check the key; never accepts it. | `an_untrusted_host_key_is_never_accepted` |
| 5 | Shelbi missing on the host (incl. relay exit 127) | Red, NoShelbi with install link. | `classify_relay_exit_127_as_no_shelbi` (unit), `a_host_without_shelbi_shows_install` |
| 6 | Wrong version at connect | Red, NotNative with the version line and Open in Terminal View per project; tabs kept. | `a_machine_on_another_version_offers_terminal_view_per_project` |
| 7 | Host upgraded while connected (`NoLongerNative`) | Every window on it closes its panes and shows Changed + Reopen at once (one watch). | `a_changed_host_shows_reopen_in_every_window_on_it` |
| 8 | Far daemon stopped | Red, Start Shelbi; started only on the click; then green and the tab reloads. | `a_stopped_far_daemon_is_red_and_starts_only_on_click` |
| 9 | Link drops while connected | Yellow under 60s, panes reconnect, board reloads on return; red after 60s while still retrying. | `a_dropped_link_is_yellow_then_red_after_the_grace` |
| 10 | Link drops mid-switch | The window still lands on the machine and shows the reconnecting state; no rollback to local. | `a_link_lost_during_a_switch_lands_reconnecting` |
| 11 | Switch while still connecting | The latest pick wins at once; the connect finishes in the background and turns the machine green, but never pulls the window back. | `a_switch_away_while_connecting_is_not_undone_by_the_connect` |
| 12 | Two windows switch to one host at once | One connect (FakeRemote `connected()` == 1), one link, both windows land. | `two_windows_switching_to_one_host_share_one_connect` |
| 13 | Remote project removed while its tab is open | Unselected tab dropped with a flash; selected shows Project gone + Close Tab. Failed listing drops nothing. | `a_removed_far_project_closes_its_tab_or_says_so` |
| 14 | Laptop sleeps and wakes | On the clock jump (or `didWake`) every held link is probed at once; yellow, not red, if back within 60s. | `a_clock_jump_probes_every_held_link` (registry unit, injected clock) |
| 15 | Quit the app with windows on remotes | Each window saves its machine and `away` sets; far projects aren't quit; links close; relaunch restores onto the remote, connecting. | `quit_and_relaunch_restores_a_window_onto_its_remote` |
| 16 | Relaunch, remote unreachable | Window opens on the remote, yellow then red, saved tabs in the bar, Switch to This Mac works; local tabs intact in `away`. | `a_restored_window_on_an_unreachable_remote_keeps_its_tabs` |
| 17 | Old #2325 mixed save | Split by machine; current = selected tab's machine; no tab lost. | `window_state::split_by_machine_keeps_every_tab` (unit), `a_mixed_save_restores_as_one_machine_with_the_rest_away` |
| 18 | Disconnect with windows on the machine | Those windows switch to This Mac; devbox sets kept; relay ends; dot hollow; switcher hides if nothing else is held. | `disconnect_moves_every_window_home_and_hides_the_switcher` |
| 19 | Tab dragged onto a window on another machine | No gap, no drop; tab stays. | `a_tab_never_drops_into_a_window_on_another_machine` |
| 20 | Local project quit while a window is away | Its tab goes from every window's local set, away or not. | `a_quit_project_leaves_away_sets_too` |
| 21 | Notice for a project whose window is away on another machine | That window switches to the machine and the tab. | `a_notice_brings_its_window_back_to_its_machine` |
| 22 | Local shell running while the window is on a remote | Keeps running; its exit closes its tab in the away set. | `a_shell_tab_keeps_running_while_the_window_is_on_a_remote` |
| 23 | Two aliases for one box | Two rows and two links (documented); nothing crashes or mixes tabs. | `two_aliases_are_two_machines` |
| 24 | Recents file from an older build, or with `machines` read by the TUI | Loads; machines derived from sessions; TUI ignores `machines`. | `recent_machines_derive_from_old_sessions`, `the_tui_loads_a_file_with_machines` |
| 25 | Remove a recent that has sessions | Gone from switcher and New tab and doesn't come back from its sessions. | `forget_machine_drops_its_sessions` |

Real-host check against `devbox` in `ms-qa`: connect from the switcher, switch back and forth with a local orchestrator chat open (its output continues), stop the far daemon (red, Start Shelbi), drop Wi-Fi 30s (yellow then green) and 90s (red then green), sleep the laptop 5 minutes, quit and relaunch with a window on devbox.

## 10. Breakdown

Ten subtasks. The foundation (`ms-model`, `ms-listing-open`, then `ms-registry`, then `ms-window-machine`) comes first; the UI pieces run after it, partly in parallel; `ms-qa` is last. Each is sized for about 1–2 days of agent work.

### ms-model: machine status model, recent machines, error classification
- **Scope**: `shelbi_app::launch::machines` (new): `MachineId`, `MachineStatus`, `MachineError`, `Dot`, `RemoteError` → status mapping, grace logic over an injected clock, display names and disambiguation, local short host name. `RecentRemotes`: `machines` section, `machines()`, `remember_machine`, `forget_machine`, 8-machine cap. Fix relay exit 127 → `NoShelbi`.
- **Files**: `crates/shelbi-app/src/launch/machines.rs` (new), `launch/recent.rs`, `launch/link.rs`, `launch/ssh.rs` (classification only), `crates/shelbi-app/src/launch.rs` (mod).
- **Depends on**: none.
- **Acceptance**: every `RemoteError` variant maps to a documented status and dot (exhaustive match, no wildcard); old `recent-remotes.json` loads unchanged and yields its hosts; root `cargo test -p shelbi-app` and clippy pass; `cargo check --workspace --locked` unchanged lockfile.
- **Tests**: unit tests for rows 5, 14 (grace and clock jump in the pure state machine), 23, 24, 25 of the catalog; display-name disambiguation.

### ms-listing-open: the listing says which far projects are open
- **Scope**: additive `RemoteProject.open: bool` (`serde(default)`), filled by `shelbi remote list --json` from the same open set the local Catalog uses; `RemoteListing::local` fills it too. No `REMOTE_PROTOCOL` bump (additive, and native needs an exact version anyway).
- **Files**: `crates/shelbi-app/src/launch/ssh.rs` (`RemoteProject`, `RemoteListing::local`), `crates/shelbi-cli/src/commands/remote.rs`.
- **Depends on**: none (parallel with `ms-model`; both touch `ssh.rs`, different items: merge order doesn't matter, rebase care).
- **Acceptance**: listing JSON includes `open`; an old listing without it parses with `false`.
- **Tests**: round-trip and old-shape parse in `ssh.rs`; a CLI test listing one open and one closed project.

### ms-registry: one app-wide registry per machine
- **Scope**: `MachineRegistry` entity and global; owns held links, single-flight connect, the one watch per machine (moved from `ShelbiWindow::watch_host`/`host_kept`/`host_changed`), the bar/changed state (moved from `HostTabs`), Start Shelbi and Sign In as registry actions, wake probe (clock jump; `didWake` on macOS behind `cfg`), Disconnect, `remember_machine` on every successful connect. Windows observe it. `FarHost` grows to N hosts. Behaviour visible to the user doesn't change yet (windows still mix tabs); existing remote tests keep passing.
- **Files**: `desktop/src/machine_registry.rs` (new), `desktop/src/app.rs` (watch/bar/changed/start/sign-in code moves out; `HostTabs` shrinks), `desktop/src/views/remote_session.rs` (`HostLinks` seam feeds the registry), `desktop/src/remote_fixture.rs`, `desktop/src/main.rs` (global), `desktop/src/platform/` (wake hook).
- **Depends on**: `ms-model`.
- **Acceptance**: two windows on one host run one watch (pinned); every existing test in `app_remote_tests.rs` and `app_mixed_tabs_tests.rs` passes unchanged except where it asserted per-window bars; desktop `cargo build`, `clippy --all-targets -D warnings`, `cargo test`.
- **Tests**: catalog rows 7, 8, 9, 12, 14 (integration), 18 (registry half); `one_watch_per_machine_across_windows`.

### ms-window-machine: a window is on one machine, with a tab set per machine
- **Scope**: `ShelbiWindow.machine` + `away`; `switch_machine`; first-visit sets; the invariant and its assertion; `open_remote_in`, `new_tab_chose(Remote)`, the Connect dialog's and the launch window's picks switch the window's machine instead of adding a mixed tab; `WindowState.machine/away`, `split_by_machine` migration, restore onto the remote (2.5); a first version of the machine screen covering Connecting, Unreachable and Switch to This Mac (generalizing `render_remote_opening`/`unopened`); remove the `devbox ·` tab marker.
- **Files**: `desktop/src/machine_tabs.rs` (new), `desktop/src/app.rs`, `desktop/src/window_state.rs`, `desktop/src/project_tabs.rs`, `desktop/src/main.rs`, `desktop/src/views/bootstrap.rs`, `desktop/src/views/tab_bar.rs` (marker only), `desktop/src/app_mixed_tabs_tests.rs` (rewritten as machine tests), `app_new_tab_tests.rs`, `app_remote_tests.rs` where they assert mixing.
- **Depends on**: `ms-registry`, `ms-listing-open`.
- **Acceptance**: no window ever shows tabs of two machines (assertion + test); a mixed save restores split; local sessions and shell tabs survive a round trip; `switch_machine` does no ssh.
- **Tests**: rows 10, 11, 15, 16, 17, 22; `local_sessions_survive_a_round_trip_to_a_remote`; `the_selected_tab_is_kept_per_machine`; `first_visit_takes_the_far_open_projects`.

### ms-machine-scope: everything else follows the machine
- **Scope**: `sync_tabs` `elsewhere` over `away` sets; `after_quit_project` over `away`; Close Others to `self.tabs`; notice routing (6.3); drag refuse and Move to Window filter (6.5); tear-off on the tab's machine; removed far project handling (6.6); New Window on the same machine.
- **Files**: `desktop/src/app.rs` (`sync_tabs`, `after_quit_project`, `confirm_close_other_projects`, `open_notice_tag`, `open_new_window`), `desktop/src/app_tab_tearoff.rs`, `desktop/src/views/tab_bar.rs` (`TabReorder::host` check).
- **Depends on**: `ms-window-machine`.
- **Acceptance**: catalog rows 13, 19, 20, 21 pass; the existing tear-off and drag tests pass for same-machine windows.
- **Tests**: those rows, plus `close_others_leaves_other_machines_sets`, `new_window_opens_on_the_same_machine`, `a_torn_off_remote_tab_reuses_the_registry_link`.

### ms-switcher-ui: the switcher and its menu
- **Scope**: `views/machine_switcher.rs` (button, popover, rows, context menu with Disconnect/Remove from Recents/Open in New Window); placement in `tab_bar.rs` before the strip; app-wide visibility rule (3.4) with slide/Reduce Motion; `icon_red` and `surface_depth_20` tokens (Light and Dark, contrast-checked); keyboard (↑/↓/Return/Esc/type-ahead), focus order, tooltip, accessibility labels; narrow-window behaviour; tests that hard-code `LEAD_X + 1.0` move to `first_x`; visual check scenes for rest, open, and each dot, in Light and Dark, compared against 2952:26308 and 2952:33504 (`--visual-figma`, run in the background: it takes over 10 minutes).
- **Files**: `desktop/src/views/machine_switcher.rs` (new), `desktop/src/views/tab_bar.rs`, `desktop/src/views/sidebar.rs` (`SidebarEvent` variants), `desktop/src/theme/palette.rs`, `desktop/src/theme/contrast.rs`, `desktop/src/app.rs` (event arms, render call), `desktop/src/visual_figma.rs`/`visual_views.rs`, `app_tabs_tests.rs`, `app_column_tests.rs`.
- **Depends on**: `ms-window-machine` (switch API) and `ms-registry` (status).
- **Acceptance**: with no remote held the tab bar is pixel-identical to today (visual check); the switcher shows in every window once one is held and hides when none is; every interaction in 7.4 works from the keyboard; Light and Dark match Figma.
- **Tests**: `the_tab_bar_is_unchanged_with_no_remote`, `the_switcher_shows_in_every_window_once_a_remote_is_held`, `the_switcher_menu_lists_local_then_remotes_by_recency`, `keyboard_drives_the_switcher_menu`, `a_hollow_pick_connects_then_switches`, `a_red_pick_switches_and_retries`, `the_switcher_waits_for_its_menu_to_close_before_hiding`.

### ms-machine-screens: every error state has its screen and action
- **Scope**: `render_machine_screen` for every status in 3.1 (replacing the `RemoteBar` foot bar for Stopped and Sign In, and the Changed screen); NotNative project list with Open in Terminal View; host-key and no-Shelbi copy; Change Host… opens the Connect dialog prefilled with the host and the error (`ConnectDialog::with_host(host, error)`, a public `ConnectFlow::set_error`).
- **Files**: `desktop/src/views/bootstrap.rs`, `desktop/src/views/connect_remote.rs`, `crates/shelbi-app/src/launch/connect.rs`, `desktop/src/app.rs` (render branch, actions).
- **Depends on**: `ms-registry`, `ms-window-machine`. Parallel with `ms-switcher-ui` and `ms-machine-scope` (all three touch `app.rs` in different functions: expect small rebases; land in the order they finish).
- **Acceptance**: catalog rows 1–6 and 8 show their screen and action; every screen has Switch to This Mac; copy follows the docs' no-em-dash rule.
- **Tests**: rows 1, 2, 3, 4, 5, 6, 8 (UI half); `change_host_prefills_the_connect_dialog_with_the_error`.

### ms-new-tab-machines: the New tab and launch window list machines
- **Scope**: `LaunchView` right panel per 5.2 for `Host::Tab` and `Host::Window`; "Projects on <machine>" from the registry listing on a remote; This Mac row; whole-row click; context menu; `NewTabChoice::Machine`; Open Shell hidden on a remote; launch window picks open or raise a window on the machine.
- **Files**: `desktop/src/views/launch.rs`, `desktop/src/views/launch_tests.rs`, `desktop/src/app.rs` (`new_tab_chose`, `new_tab_deps`), `crates/shelbi-app/src/launch.rs` (`LaunchModel` gains machines; TUI path unchanged).
- **Depends on**: `ms-model`, `ms-window-machine`. Parallel with `ms-switcher-ui` (different files except small `app.rs` hunks).
- **Acceptance**: the wireframes in 5.2, both machines; empty state; a hollow row connects and switches; the TUI launch screen is unchanged.
- **Tests**: `the_new_tab_lists_machines_by_recency`, `a_remote_new_tab_lists_that_machines_projects`, `picking_this_mac_on_a_remote_new_tab_switches_home`, `the_launch_window_opens_a_window_on_a_picked_machine`, `open_shell_is_hidden_on_a_remote`, plus row 24's TUI half.

### ms-command: Switch Machine… in the registry, menus, palette and keys
- **Scope**: `CommandKind::SwitchMachine` (opens the switcher) with its `Effect`, scenario, both clients' arms (TUI status line), `command_unavailable` arm, `place()` (View menu), `HostCall`, palette Machines group (Switch to / Disconnect entries as dynamic rows), ⇧⌘M / Ctrl+Shift+M default, listed only when machines are switchable (a desktop-set model field); smoke count 40 → 41; `parity.md` rows and the stale Windows bullet fix.
- **Files**: `crates/shelbi-app/src/command.rs`, `command_model.rs`, `exec.rs`, `remote_window.rs`, `crates/shelbi-app/tests/command_scenarios.rs`, `desktop/src/commands.rs`, `desktop/src/menus/tree.rs`, `desktop/src/app.rs` (`HostCall`, `perform`), `desktop/src/app_smoke.rs`, `crates/shelbi-tui/src/shell/mod.rs`, `desktop/docs/parity.md`, `crates/shelbi-state/src/keymap/` if the chord is a keymap default.
- **Depends on**: `ms-switcher-ui`.
- **Acceptance**: both smoke tests pass; `parity_doc.rs` passes; the TUI never lists the command; root and desktop suites, clippy, and `cargo check --workspace --locked`.
- **Tests**: scenario `switch_machine_opens_the_switcher_only_on_the_desktop`; `the_palette_switches_and_disconnects_machines`.

### ms-qa: polish, the failure catalog end to end, real host
- **Scope**: run the whole catalog; the real `devbox` check (section 9); Light/Dark visual pass; Linux build and a walk on Omarchy (switcher, keyboard, popover); Reduce Motion; VoiceOver pass; decide open question 10; write `desktop/docs/status/machine-switcher.md` and link it from `desktop/docs/README.md`; update the parity walk.
- **Files**: tests and docs; fixes wherever the pass finds them.
- **Depends on**: all of the above.
- **Acceptance**: every catalog row has a passing test; the real-host checklist done and recorded in the status doc; no new Known gaps without a reason.

### Order and file overlap

```
ms-model ─┬─────────────► ms-registry ──► ms-window-machine ─┬─► ms-machine-scope ──┐
ms-listing-open ─────────────────────────────┘               ├─► ms-switcher-ui ─► ms-command ─┤
                                                             ├─► ms-machine-screens ─────────┼─► ms-qa
                                                             └─► ms-new-tab-machines ────────┘
```

- **Can't run at the same time**: `ms-registry` and `ms-window-machine` (both rework `HostTabs` and the host functions in `app.rs`); `ms-window-machine` and anything after it (it reshapes `ShelbiWindow`).
- **Parallel with care** (all touch `desktop/src/app.rs`, in different functions): `ms-machine-scope`, `ms-switcher-ui`, `ms-machine-screens`, `ms-new-tab-machines`. `ms-switcher-ui` and `ms-machine-scope` both touch `tab_bar.rs` (the strip versus `TabReorder::host`); `ms-machine-screens` and `ms-window-machine` both touch `bootstrap.rs` (sequential already).
- **`ms-model` and `ms-listing-open`** both touch `launch/ssh.rs` (classification versus `RemoteProject`): parallel, small rebase.
- `ms-command` touches the shared command registry and the TUI: run it alone after `ms-switcher-ui`.

## 11. Open questions (each with a recommendation)

1. **Mixed tabs go away.** #2325 lets one window hold local and remote tabs together; decision 1 replaces that with a tab set per machine. *Recommend: yes, as decided. Nothing is lost: an old mixed window restores split by machine.*
2. **Switcher visibility is app-wide** (3.4). *Recommend: app-wide, as justified above.*
3. **This Mac's dot.** *Recommend: always green; local daemon trouble keeps bootstrap's own screens.*
4. **Disconnect affordance.** The Figma menu has none. *Recommend: a row context menu plus the palette, no visible button, so the menu stays as drawn.*
5. **The launch window drops per-project "Recent remote sessions"** for machine rows. *Recommend: yes, for one model in both places; the TUI launch screen keeps sessions.*
6. **Open Shell on a remote.** *Decided and built (`remote-shells`, 2026-12-23): in a window on a remote, every shell opens on that remote.* For a shell on this Mac, switch the window to this Mac. The far side finds the folder and the login shell from its own config, over the relay's `pane` service (`Place`). Shell tabs belong to their machine's tab set, are saved apart from this Mac's (`WindowState::far_shell_tabs`), and keep that machine connected while one is open. Closing one while its machine can't be reached says it's still running there, and ends it on the next connect. Record: `desktop/docs/status/remote-shells.md`.
7. **The chord.** *Recommend: ⇧⌘M (Ctrl+Shift+M on Linux), free in today's bindings.*
8. **Two aliases for one box.** *Recommend: show them as two machines for now; a follow-up dedupes recents by `ssh -G` (resolved user, host, port) without touching link keying.*
9. **The red threshold for a dropped link.** *Recommend: 60s of yellow, then red while still retrying.*
10. **The sidebar's `user@host` badge** duplicates the switcher. *Recommend: keep it through `ms-qa` (it's the only place the far user shows), then decide.*
11. **Designs still missing**: the New tab's machines panel, the machine screens, the yellow dot, and the Dark popover with red. *Recommend: build from the wireframes and tokens here; ask the designer to confirm the New tab panel and machine screens before `ms-new-tab-machines` and `ms-machine-screens` start, since those two are the most visible.*
