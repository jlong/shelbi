# Machine switcher (`machine-switcher`)

One desktop window moves between this Mac and the remote machines Shelbi is
connected to. The plan, with the audit, every decision and the failure
catalog, is `Plans/desktop-machine-switcher.md` in the project docs
(`shelbi docs read "Plans/desktop-machine-switcher.md"`). The work lands on
`jlong/machine-switcher`, one squash-merged commit per subtask:

| Subtask | State |
|---|---|
| `ms-model` | Landed (below) |
| `ms-listing-open` | Landed (below) |
| `ms-registry` | Landed (below) |
| `ms-window-machine` | Landed (below) |
| `ms-machine-scope` | |
| `ms-switcher-ui` | |
| `ms-machine-screens` | |
| `ms-new-tab-machines` | |
| `ms-command` | |
| `ms-qa` | |

## `ms-window-machine`: a window is on one machine

A window now shows one machine's tabs. Picking a project on another machine
moves the window there; its tabs here wait, and come back as they were. The
`devbox ·` tab marker is gone, since every tab is on the window's machine.
There is no switcher yet (`ms-switcher-ui`).

### What landed

- **`ProjectTabs` carries its machine** (`project_tabs.rs`): `on(machine,
  order)`, `empty_on`, `machine()`, `belongs(id)`, `is_one_machine()`.
  `insert`, `insert_at` and `replace` refuse a project tab from another
  machine, and only this Mac's set follows the open set. `machine_of(id)`
  gives a tab id's machine (`None` for the New tab and shell tabs, which
  belong anywhere). The mixed-tab retention clause is gone.
- **`machine_tabs.rs`** (new): `MachineTabs { tabs, selected }`, the
  `Away` map (`MachineId` to set), `first_visit` (plan 2.3 step 3: the
  listing's open projects minus those tabbed in another window on that
  machine, else the listed projects up to 8, else the New tab), and the
  saved shape (`to_saved` / `from_saved`).
- **`ShelbiWindow.machine` and `away`** (`app.rs`).
  `switch_machine(to)` / `switch_machine_then(to, key)` does this:
  - closes the tab menu, and an overlay or the panes (it remembers the
    view state first);
  - parks the current set with its selection;
  - loads the target's away set, else its first-visit set;
  - selects the picked key, else the saved selection, else the first tab.
    A remote with no tab shows its machine screen; this Mac with none shows
    the chooser.

  It connects nothing: it adopts the registry's held `RemoteWindow`, and a
  tab whose host isn't held goes through the pending flow.
  `registry_changed` fills a remote's first-visit set once the registry
  has its listing.
- **Every way in switches the machine.** `switch_to_key` on a key from
  another machine calls `switch_machine_then` first. That covers tab
  clicks, notices, the palette, the New tab and Connect dialog picks
  (`open_remote_in` with a window), and restore. `open_remote_in` with no
  window (the launch window, a recent session) goes to the frontmost window
  on that machine, else opens a window of its own. It never takes over a
  window on another machine.
- **The invariant**: `tabs_changed` asserts (`debug_assert!`) that the set
  is one machine's and the window's. Both tab moves between windows
  (`move_tab` for a drag, `move_tab_to` for Move to Window) refuse a window
  on another machine, so the tab stays where it was.
- **Saved state** (`window_state.rs`): `WindowState.machine:
  Option<String>` and `away: Vec<SavedMachineTabs { host, tabs, selected
  }>`, both left out of the file when empty. `split_by_machine(state,
  machine)` is the #2325 migration, and is idempotent:
  - the current machine is the selected project's host;
  - its tabs stay in `tabs`, and each other machine's tabs go to `away` in
    saved order, with nothing dropped and repeats removed;
  - an away set's saved `selected` is kept while it is still among its
    tabs.

  `launch_plan` and `build_on` apply it, so every restored window opens
  split.
- **Restore onto the remote** (plan 2.5): a window saved on devbox reopens
  on devbox through the pending flow. The machine screen says Connecting,
  then Can't reach with Try Again. This Mac's tabs wait in `away`.
- **The machine screen, first version** (`views/bootstrap.rs`):
  `MachineScreen::{Connecting, Unreachable}` and `render_machine_screen`
  replace `render_remote_opening` / `render_remote_unopened`. Its
  selectors are `machine-screen`, `machine-screen-action` (Try Again) and
  `machine-screen-local` (Switch to This Mac, always shown).
  `render_remote_changed` stays until `ms-machine-screens`.
- **Disconnect moves the windows on that machine home** (plan 3.3,
  `host_released`), keeping their sets there in `away`. Switching back
  connects again. `show_pending_as` is gone: Disconnect no longer leaves a
  pending tab.
- **The tab marker is removed**: `tab_bar::Tab.host`, `tab_title` and the
  `tab-host-*` child are gone.

### Decisions

- **The invariant is structural.** A set knows its machine and refuses
  foreign project ids, so code that tries to mix machines fails before the
  assertion ever runs.
- **A pick from the New tab that moves the window uses up the New tab.**
  The parked set's selection becomes the New tab's neighbor.
- **On a remote, an empty set is a New tab, not the chooser**
  (`show_chooser`). Quitting the last devbox project leaves the window on
  devbox with a New tab.
- **A remote with no tab and no listing shows the machine screen alone,
  with no Try Again.** A connect needs a project (`RemoteConnector::connect`
  takes a session), so a machine-level connect from a hollow pick is left to
  `ms-switcher-ui`. Switch to This Mac works there.
- **Shell tabs belong to no machine.** They park with the set they were in,
  stay attached, and come back with it.
- **Away sets aren't reconciled** with this Mac's open set while parked.
  The reconcile runs when the window comes home (`sync_tabs`).
  `ms-machine-scope` owns the rest.
- **Known edge:** a window showing a remote's machine screen with no tab
  saves `project: None`. A relaunch then doesn't restore it, and the next
  window opens on this Mac.
- **The plan's earlier sections win**: section 2.1's "The launch window
  opens or raises a window on that machine" decides `open_remote_in` with
  no window. A launch-window pick no longer goes into the frontmost window
  of any machine.

### Verified

- `desktop/src/app_window_machine_tests.rs` (rewritten from
  `app_mixed_tabs_tests.rs`, 19 tests):
  - Catalog rows 10 (`a_link_lost_during_a_switch_lands_reconnecting`), 11
    (`a_switch_away_while_connecting_is_not_undone_by_the_connect`), 15
    (`quit_and_relaunch_restores_a_window_onto_its_remote`), 16
    (`a_restored_window_on_an_unreachable_remote_keeps_its_tabs`) and 17
    (`a_mixed_save_restores_as_one_machine_with_the_rest_away`).
  - The round trips: `switch_machine_does_no_ssh` (no new ssh connect, link
    channel or registry connect), `local_sessions_survive_a_round_trip_to_a_remote`
    and `the_selected_tab_is_kept_per_machine`.
  - First visits: `a_first_visit_leaves_out_what_another_window_has_there`
    and `a_remote_with_no_listing_yet_shows_its_machine_screen_until_it_lands`.
  - Every way in: the New tab, the launch window, a local project from a
    remote window, Move to Window across machines (refused) and within one,
    a closed last remote tab, a reject landing after a machine change, and
    the image menu.
  - Each test checks `assert_one_machine_everywhere`.
- Row 22: `a_shell_tab_keeps_running_while_the_window_is_on_a_remote`
  (`app_shell_tab_tests.rs`).
- Unit tests:
  - `window_state`: `split_by_machine_keeps_every_tab` (row 17),
    `a_mixed_save_restores_as_one_machine_with_the_rest_away`,
    `a_saved_away_selection_survives_the_split_and_a_repeat_is_dropped` and
    `a_saved_machine_and_away_sets_round_trip_in_the_session_file`.
  - `machine_tabs`: `first_visit_takes_the_far_open_projects`, the
    up-to-8 fallback, the New tab fallback,
    `the_selected_tab_is_kept_per_machine` and the saved round trip.
  - `project_tabs`: `a_set_holds_one_machines_projects_only`,
    `a_tab_names_its_machine` and `only_this_macs_set_follows_the_open_set`.
- `disconnect_lets_the_machine_go_in_every_window` (`app_machine_tests.rs`)
  now checks the window's half of row 18: every window on devbox goes home,
  and switching back reconnects.

## `ms-listing-open`: the listing says which far projects are open

### What landed

- `RemoteProject.open: bool` (`crates/shelbi-app/src/launch/ssh.rs`):
  whether the project is recorded open on its machine. `#[serde(default)]`,
  so a listing from a host that predates it reads every project closed.
- `RemoteListing::local()` fills it from `shelbi_state::list_open_projects()`,
  the open set the desktop Catalog (`ProjectLiveness::read`) and the daemon
  follow. `shelbi remote list --json` prints it for every project.
- `FakeRemote::set_far_open(host, project, open)`
  (`crates/shelbi-app/src/launch/remote.rs`), so later subtasks' tests can
  give a fake host an open set (the first-visit tab set of plan section 4
  starts from it).

### Decisions

- **No `REMOTE_PROTOCOL` bump.** The field is additive: an older client
  ignores it (no `deny_unknown_fields`), and a native window needs an exact
  version match anyway.
- **Always written, `false` included** (no `skip_serializing_if`), so a
  listing that has the field says so for every project. A reader can't tell
  "old host" from "nothing open" by the field alone; plan section 4's
  fallback (the listed projects up to 8 when none is open) covers both.
- **The open set fails soft.** An unreadable open set lists every project
  closed rather than failing `shelbi remote list`, as the clients' own read
  of it does. A failure to list the projects still fails the listing.
- `shelbi remote list` builds its output in `list(json)` so the CLI test reads
  exactly what the command prints.

### Verified

- `ssh.rs`: `a_listing_says_which_projects_are_open_and_round_trips` (written
  for open and closed, round-trips, an older client's shape still parses) and
  `a_listing_without_open_reads_every_project_closed` (an old host's listing,
  and a bare project object, read `open: false`).
- `remote.rs` (shelbi-app): `the_fake_listing_marks_the_projects_set_open`.
- `shelbi-cli` `commands::remote`: `the_json_listing_says_which_projects_are_open`
  registers `api` and `web` under a throwaway `SHELBI_HOME`, opens `api`
  (and an unregistered `ghost`), and checks the `--json` output lists `api`
  open, `web` closed and no `ghost`; closing `api` shows on the next listing.
- Root: `cargo clippy -p shelbi-app -p shelbi --all-targets -- -D warnings`,
  `cargo test -p shelbi-app`, `cargo check --workspace --locked`. Desktop:
  `cargo build`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.

## `ms-registry`: one app-wide registry per machine

The app keeps one registry of remote machines; windows read it. What the user
sees doesn't change yet (windows still mix tabs; no switcher).

### What landed

- **`desktop/src/machine_registry.rs`** (new): `MachineRegistry`, a gpui
  entity set as the `Machines` global (`registry(cx)` makes it on first use;
  `main` installs the live one with its wake hook). Per host it keeps a
  `MachineLife` (ms-model's state machine), the hold (`RemoteWindow`: session,
  listing, the strong `Arc<HostLink>`, the connector), the panes' connectors
  (weak), the one flight in the air (a connect or a probe), its waiters, and
  the one watch task.
  - **Single-flight connect** (`connect(session, waiter)`): the listing
    decides and the link opens off the UI thread (`remote_session::reach_with`
    over the `HostLinks` seam); a second ask joins the one in flight, and a
    connect asked during a probe starts when the probe lands. Every waiter
    gets the result (`None` if the machine was let go meanwhile). A connect
    that gets through holds the machine, starts its watch and calls
    `remember_machine` (off-thread). Both entry points use it: a window's
    pending tab (`open_host`, so restore and Reopen) and
    `open_remote_session_in` (New tab, Connect dialog, launch window).
  - **One watch per machine** (moved from `ShelbiWindow::watch_host` /
    `host_kept` / `host_changed`): every `REMOTE_WATCH` (3s) a look notices a
    wake, lets the grace run out (`tick`) and probes when due. A probe is
    `RemoteWindow::probe` (today's `keep_up` with the whole error); a link
    found down turns the machine yellow at once (`lost`). A pane's refused
    reconnect (far daemon stopped) is read from the registered pane
    connectors. A link back up emits `MachineEvent::Reconnected`, and the
    window showing that host refreshes, as before.
  - **The bar and the changed screen** (moved from `HostTabs`) are read from
    the status: `bar(host)` is Start Shelbi for `Error(DaemonStopped)` and
    Sign In for `Error(SignIn { asked: true })`; `changed(host)` is the
    notice of `Error(Changed)`. `RemoteBar` moved here (re-exported in
    `app`). `HostTabs` keeps only `remote` and `opening`.
  - **Start Shelbi and Sign In** are registry actions (`start_daemon`,
    `sign_in`); the window that clicked still flashes the result or shows a
    banner for an error the registry doesn't show itself.
  - **Disconnect** (`disconnect(host)`, no UI yet): releases the life (stale
    attempts go stale), drops the hold, the watch and the panes, tells
    waiters `None`, and emits `MachineEvent::Released`. Each window drops its
    hold on the link; a window showing the host closes its panes and shows
    the tab's opening screen with "Shelbi disconnected from devbox" and Try
    Again (`show_pending_as(.., open: false)`).
  - **Never-connected machines are let go** once no window has a tab on them
    (`sweep`, deferred after a window's hosts change, and after a first
    connect fails), unless their first connect is still in the air.
  - **Wake**: the watch's `WakeWatch` (clock jump, every platform) and, on
    macOS, `NSWorkspaceDidWakeNotification` (`platform/wake.rs`) call
    `woke()`, which probes every held link at once with a fresh grace.
- **`app.rs`**: windows hold `registry` and observe it (redraw) and
  subscribe to its events; `adopt_host` / `become_remote` hand the host to
  the registry (`adopt`, which keeps a held machine's state when the link is
  the same one); `remote_bar(cx)` / `remote_changed(cx)` read it.
- **`remote_session.rs`**: `Reached` (Native, NotNative, Failed with the
  `RemoteError`) and `reach_with`, so the registry's state knows why a
  connect failed; `decide_with` is now `reach_with(..).decided()` (tests).
- **`remote_fixture.rs`**: `FarHost::on(tag, host, project)` and
  `far.another(tag, host, project)` (a second host sharing the temp home and
  connector); each link reopens a fresh in-process relay, and
  `drop_link` / `restore_link` take the host off the network and back.
  `FakeRemote::add_host` and `set_stopped` (shelbi-app, test-support) work on
  a fake already in use.

### Decisions

- **A connected machine stays held when its last tab closes** (plan 1.8 and
  2.2), so the ssh relay now lives until quit: Disconnect has no UI until
  `ms-switcher-ui` / `ms-command`. Before, the link closed with the last tab.
- **A stopped far daemon and a refused sign-in keep being probed every 3s**,
  as before the registry: the probe never starts the daemon (the check is
  `reconnect_check`) and never asks (a refused sign-in is answered from the
  link's memory), so the bar still goes when it's fixed elsewhere. Other
  errors that need the user (host key, no Shelbi, not native, changed) are
  not probed; ms-model's back-off applies to the ones that retry on their
  own (3s doubling to 30s, instead of today's flat 3s).
- **One probe or connect at a time per machine.** A far action landing while
  a probe is in the air sets a recheck (probe again after it lands) rather
  than racing it, and still emits `Reconnected` on success.
- **The registry's held session names the project last adopted**: its
  reconnect check asks the host for that project, as the window's watch did
  for its shown project.
- **On Disconnect, a window showing the host keeps its project handle** (and
  so its Arc on the link) until it moves to another tab; the registry and
  every other window let go. `ms-window-machine` moves such windows home.
- **Watching is off in tests** unless a test turns it on
  (`set_watching`), as test windows never watched before; tests drive the
  grace with a `ManualClock` (`set_clock`).
- **Catalog row 18's name** (`disconnect_moves_every_window_home_and_hides_the_switcher`)
  belongs to the window half; the registry half here is
  `disconnect_lets_the_machine_go_in_every_window`.

### Verified

- New tests (`desktop/src/app_machine_tests.rs`, 12):
  `one_watch_per_machine_across_windows`,
  `two_windows_switching_to_one_host_share_one_connect` (row 12),
  `a_changed_host_shows_reopen_in_every_window_on_it` (row 7),
  `a_stopped_far_daemon_is_red_and_starts_only_on_click` (row 8),
  `a_dropped_link_is_yellow_then_red_after_the_grace` (row 9),
  `a_clock_jump_probes_every_held_link` (row 14, clock jump and the wake
  notice), `disconnect_lets_the_machine_go_in_every_window` (row 18, registry
  half), `a_connect_landing_after_disconnect_holds_nothing`,
  `a_machine_that_never_connected_is_let_go_with_its_last_tab`,
  `a_first_connect_left_mid_flight_still_lands_green_and_never_pulls_the_window_back`
  (row 11's registry half), `a_connected_machine_stays_held_with_no_tab_on_it`,
  `a_successful_connect_remembers_the_machine`. Plus
  `a_fake_in_use_takes_a_second_host_and_stops_and_starts_its_daemon`
  (shelbi-app).
- Existing suites unchanged except the per-window bar reads (`remote_bar(cx)`,
  `remote_changed(cx)`, `set_remote_bar` taking the error):
  `app_remote_tests.rs` (19), `app_mixed_tabs_tests.rs` (10),
  `app_notice_tests.rs`, `app_new_tab_tests.rs`, `app_connect_tests.rs`,
  `remote_session` tests.
- Desktop `cargo build`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test`; root `cargo clippy -p shelbi-app --all-targets -- -D
  warnings`, `cargo test -p shelbi-app`, `cargo check --workspace --locked`
  (lockfile unchanged).
- No UI change, so no captures.

## `ms-model`: machine status model, recent machines, error classification

Toolkit-free groundwork in `shelbi-app`; nothing visible changes yet.

### What landed

- **`shelbi_app::launch::machines`** (new, `crates/shelbi-app/src/launch/machines.rs`):
  - `MachineId` (`Local` | `Host(String)`, the host keyed exactly as
    `HostLink::shared` keys it), `MachineId::from_host` / `host()` for the
    saved `Option<String>`.
  - `MachineStatus` (`Recent`, `Connecting`, `Connected`, `Reconnecting`,
    `Error(MachineError)`), `MachineError` (plan 2.2), `Dot` (green, yellow,
    red, hollow) and `LOCAL_DOT` (green, always). `MachineStatus::spoken()`
    for accessibility labels ("reconnecting", "can't connect").
  - `MachineError::from_remote`: every `RemoteError` variant mapped by an
    exhaustive match (no wildcard); `MachineError::from_decision` for a
    listing whose decision is a fallback; `needs_user()` says which errors
    wait for their button. The module docs carry the full mapping table.
  - `MachineLife`: the pure per-machine state machine the registry
    (`ms-registry`) will drive, every call taking `now`. Single-flight
    `begin_connect` (returns an `Attempt`, or `None` to join the one in
    flight); `connected` / `failed` / `not_native` / `lost`; the 60s
    `RECONNECT_GRACE` (`tick`, `turns_red_at`); retry back-off 3s doubling to
    30s (`retry_delay`); `retries_on_its_own`; `woke`; `release`.
  - `WakeWatch`: a wake from sleep is the wall clock moving more than 10s
    further (or less far) than the monotonic clock between two ticks.
    `Clock` / `SystemClock`, and `ManualClock` under `test-support` (its
    `sleep` moves only the wall clock).
  - `local_name()` / `short_host_name()` (This Mac's short host name) and
    `MachineNames` (bare host, or full `user@host` when two listed hosts
    share a bare name).
- **Recent machines** (`launch/recent.rs`): `recent-remotes.json` gains a
  `machines` list beside `sessions`. `RecentRemotes::machines()` (union of
  that list and the sessions' hosts, newest first, one per host string,
  capped at `MAX_RECENT_MACHINES` = 8 apart from the sessions' cap),
  `remember_machine`, `forget_machine` (drops the machine and every session
  on it). Saving sessions keeps the machines and back: the file is read and
  written whole.
- **Relay exit 127 is `NoShelbi`** (`launch/ssh.rs` `classify_relay_failure`,
  used by `launch/link.rs`): the relay script's "Shelbi isn't installed"
  exit used to surface as `Unreachable`. 127 is the far shell's (ssh's own
  failures exit 255); with the status lost to a signal, the script's stderr
  line still says it. `NO_SHELBI_EXIT` names the code in both scripts.

### Decisions

- **The full `RemoteError` stays with the status** (`MachineLife::cause`)
  instead of growing `MachineError` variants: the machine screens need ssh's
  reason and the sign-in line, and the plan's `MachineError` shape is kept.
- **Which errors wait for the user** (red at once, no retry on its own, a
  wake doesn't probe): `SignIn { asked: true }`, `HostKey`, `NoShelbi`,
  `NotNative`, `Changed`, `DaemonStopped`. The others (`Unreachable`,
  `SignIn { asked: false }`, `Failed`) are a link coming and going: yellow
  within the grace, then red with their own error while still retrying.
  This is stricter than today's `RemoteWindow::refusal`, which also retried
  `HostKey` and `NoShelbi` silently: a changed host key is shown at once, and
  neither heals without the user.
- **A first connect** (not up since this hold began) is red at once with no
  retry loop (catalog row 1). After a `release` (Disconnect), the next
  connect is a first connect again.
- **Grace runs on the monotonic clock**, so time asleep doesn't count
  against it. A wake gives a machine that was retrying on its own a fresh
  grace and back-off (the network after a wake is a new one), so a machine
  red before the sleep is yellow again while the probe runs.
- **Stale results are dropped**: an `Attempt` from before a `release` changes
  nothing (`connected` returns `false`, and the caller drops the link it
  got), so a connect landing after a Disconnect never holds the machine
  again. Plan row 11 (switching away while connecting) is the registry's
  call: if it releases the never-connected machine, the late connect is
  dropped; if it keeps it held, the connect turns it green.
- **`InvalidHost` maps to `Failed`** with its message: the plan's
  `MachineError` has no variant for it, and a stored host can't normally be
  invalid.
- **This Mac's name is the first label** of the host name (`hostname -s`),
  which covers the plan's "`.local` dropped" and also shortens
  `mac1.example.com`; an IP address is kept whole.
- **Disambiguation compares bare names case-insensitively** (host names are)
  and only against the hosts listed together; a remote whose bare name
  equals This Mac's isn't renamed (the menu's headers tell them apart).
- **An older build that saves the recents file drops `machines`** (its
  struct only knows `sessions`). Machines with sessions come back from them;
  one with no session (a native connect) is lost on such a downgrade.

### Verified

- `cargo test -p shelbi-app` (new: 22 in `launch::machines`, 9 in
  `launch::recent`, 2 in `launch::ssh`, 1 in `launch::link`), `cargo clippy
  -p shelbi-app --all-targets -- -D warnings`, `cargo check --workspace
  --locked` with `Cargo.lock` unchanged.
- Desktop (`desktop/`): `cargo build`, `cargo clippy --all-targets -- -D
  warnings`, `cargo test`.
- Catalog rows covered here: 5 (`classify_relay_exit_127_as_no_shelbi`,
  `a_relay_on_a_host_without_shelbi_is_no_shelbi`), 9 and 14 in the state
  machine (`a_dropped_link_is_yellow_then_red_after_the_grace`,
  `a_clock_jump_probes_every_held_link`), 23 (`two_aliases_are_two_machines`,
  `two_aliases_for_one_box_are_two_recent_machines`), 24
  (`recent_machines_derive_from_old_sessions`,
  `the_tui_loads_a_file_with_machines`), 25
  (`forget_machine_drops_its_sessions`).
