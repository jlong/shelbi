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
| `ms-machine-scope` | Landed (below) |
| `ms-switcher-ui` | Landed (below) |
| `ms-machine-screens` | Landed (below) |
| `ms-new-tab-machines` | Landed (below) |
| `ms-command` | Landed (below) |
| `ms-qa` | Landed (below) |
| `double-tap-cmd` | Follow-up, straight to `main` (below) |

## `double-tap-cmd`: ⌘⌘ opens the menu

On macOS, ⌘ pressed and let go twice with nothing else in between opens the
switcher's menu, the keyboard in it, and closes it again. It does what ⇧⌘M
does, through the same `toggle_machine_menu`, and only while the switcher
shows. Linux and Windows have no such tap: the app's modifiers are Ctrl+Shift
there, and Super is the window manager's.

- **The state machine** (`command_taps.rs`, plain data): a tap is at most
  250 ms, the gap between two at most 300 ms, and the second counts as ⌘ comes
  up, so ⌘ then ⌘C copies. Another key or modifier, Caps Lock, a click, a drag,
  a scroll, or the window losing the keyboard cancels it. Either ⌘ key counts:
  gpui doesn't tell them apart.
- **The window's events** (`app_command_taps.rs`): modifiers at the window's
  root, which covers the tab bar and the dialogs; the mouse in the capture
  phase; keys through `intercept_keystrokes`. A `capture_key_down` isn't
  enough: a key binding that runs (⌘C in a text field) keeps its key from
  every key handler, and ⌘C ⌘V would look like two bare taps.
- **Presses gpui doesn't report.** gpui's macOS window drops a modifier change
  equal to the last one that window saw, and doesn't forget it when the window
  goes to the back. After ⌘Tab away and a click back, the next ⌘ press isn't
  reported, only its release. The state machine expects that, so the first ⌘⌘
  after coming back works. The length of that one unreported press is unknown,
  so a long hold there counts as a tap.
- **With nothing focused** (some Settings controls clear the focus) gpui tells
  no element about modifiers, only the interceptors, and only as ⌘ comes up.
  ⌘⌘ works there from those releases, without the limit on how long the first
  tap is held.
- **The open menu keeps the keyboard** over a split pane, a shell tab and the
  New tab. They took it back on the next frame, however the menu was opened, so
  a key such as Ctrl+C went to the terminal behind it.
- **An overlay or a dialog with the keyboard** keeps it: the palette, the modal
  dialogs, the Machines form and a shortcut being recorded.
- **Listed** as `⌘⌘` in Settings ▸ Keybindings' app shortcuts and the
  `keys.yaml` stub, on macOS (`keys::ShortcutKeys::DoubleCommand`).
- **Type to Siri** can use the same double press. Shelbi doesn't look for it or
  override it. Someone who uses it can pick another shortcut for Siri in System
  Settings.

Not checked by hand: the real key events in a running app, both ⌘ keys and
⌘Tab included. The tests simulate them.

## `ms-qa`: the failure catalog end to end, and the real host

The last pass. Every row of the plan's failure catalog (section 9) has a
passing test. The real `devbox` was reached through the app's own ssh
connector. Open question 10 is decided. The pass found three bugs, fixed
here.

### The catalog, row by row

| # | Failure | Test(s) |
|---|---|---|
| 1 | Unreachable on first connect | `machine_screen_tests::an_unreachable_machine_turns_red_and_drops_to_recent_when_left`, `a_failed_switcher_pick_offers_try_again_and_it_connects` (new), `real_host_tests::real_host_unreachable_is_red_with_the_ssh_reason` (real ssh, ignored) |
| 2 | Sign-in refused | `machine_screen_tests::a_refused_sign_in_is_red_until_sign_in_is_pressed` |
| 3 | Needs a key | `machine_screen_tests::a_host_needing_a_key_says_so_and_offers_change_host` |
| 4 | Host key untrusted | `machine_screen_tests::an_untrusted_host_key_is_never_accepted` |
| 5 | No Shelbi | `launch::ssh::classify_relay_exit_127_as_no_shelbi`, `machine_screen_tests::a_host_without_shelbi_shows_install` |
| 6 | Other version | `machine_screen_tests::a_machine_on_another_version_offers_terminal_view_per_project` |
| 7 | Host upgraded while connected | `machine_tests::a_changed_host_shows_reopen_in_every_window_on_it` |
| 8 | Far daemon stopped | `machine_tests::a_stopped_far_daemon_is_red_and_starts_only_on_click`, `real_host_tests::real_host_from_the_switcher` (devbox, real ssh) |
| 9 | Link drops while connected | `machine_tests::a_dropped_link_is_yellow_then_red_after_the_grace`, `launch::machines` unit of the same name |
| 10 | Link drops mid-switch | `window_machine_tests::a_link_lost_during_a_switch_lands_reconnecting` |
| 11 | Switch while connecting | `window_machine_tests::a_switch_away_while_connecting_is_not_undone_by_the_connect` |
| 12 | Two windows, one host | `machine_tests::two_windows_switching_to_one_host_share_one_connect` |
| 13 | Far project removed | `machine_scope_tests::a_removed_far_project_closes_its_tab_or_says_so` |
| 14 | Sleep and wake | `machine_tests::a_clock_jump_probes_every_held_link`, `launch::machines` unit of the same name |
| 15 | Quit and relaunch | `window_machine_tests::quit_and_relaunch_restores_a_window_onto_its_remote` |
| 16 | Relaunch, unreachable | `window_machine_tests::a_restored_window_on_an_unreachable_remote_keeps_its_tabs` |
| 17 | Old mixed save | `window_state::split_by_machine_keeps_every_tab`, `a_mixed_save_restores_as_one_machine_with_the_rest_away` (unit and window) |
| 18 | Disconnect | `machine_tests::disconnect_moves_every_window_home_and_hides_the_switcher` (new), `disconnect_lets_the_machine_go_in_every_window` |
| 19 | Drag onto another machine's window | `machine_scope_tests::a_tab_never_drops_into_a_window_on_another_machine` |
| 20 | Local project quit while away | `machine_scope_tests::a_quit_project_leaves_away_sets_too` |
| 21 | Notice for an away window | `machine_scope_tests::a_notice_brings_its_window_back_to_its_machine` |
| 22 | Local shell while on a remote | `shell_tab_tests::a_shell_tab_keeps_running_while_the_window_is_on_a_remote` |
| 23 | Two aliases for one box | `launch::machines::two_aliases_are_two_machines` (unit; the integration is the same code path as two hosts, row 12's fixture) |
| 24 | Old recents file, TUI reading `machines` | `launch::recent::recent_machines_derive_from_old_sessions`, `the_tui_loads_a_file_with_machines` |
| 25 | Remove a recent with sessions | `launch::recent::forget_machine_drops_its_sessions` |

Row 18 was the only row without its named test. The new one holds two
machines: Disconnect moves only the windows on devbox home (their devbox
sets kept), the app lets go of every clone of devbox's link (the relay
ends), the switcher stays while mac2 is held, and it hides in every window
once mac2 goes too.

### What the pass found and fixed

| Found | Fix |
|---|---|
| A recent machine picked in the switcher whose first connect failed was red with only **Switch to This Mac**: no Try Again. The window had no tab to retry for, `can_connect` required a held link, and Try Again only probed a held link, so it did nothing with none. Plan 3.1 promises Try Again. | The no-tab machine screen always offers Try Again, and Try Again (and Try Now) run the window's `connect_machine`: a held link is probed now, a recent or never-connected machine connects. "Not connected" (a window on a machine nothing is connecting) gets Try Again too, so a window on a machine always has a way to reach it besides going home. Tests `a_failed_switcher_pick_offers_try_again_and_it_connects`, `not_connected_offers_try_again`; `a_remote_with_no_listing_yet_shows_its_machine_screen_until_it_lands` now expects the button. |
| On the real devbox, which has no projects yet, a switcher pick failed with "devbox has no Shelbi project named ." (an empty name). A machine pick names no project, and `SshRemote::connect` checked the empty name against the listing. `FakeRemote` never checked projects at all, so no test could see it. | `SshRemote::connect` treats an empty project as the machine itself and checks only its daemon (documented on `RemoteConnector::connect`). `FakeRemote::connect` now checks a listed host's project the way the real one does. Unit test `connecting_to_a_machine_with_no_projects_checks_only_its_daemon`. |
| Catalog row 18 had no test of its own (see above). | Added. |

### Decisions

- **Open question 10: the sidebar's `user@host` badge is gone.** It
  repeated the switcher's machine name with a dot of its own that followed
  the daemon link (green or yellow) while the switcher's follows the
  registry (green, yellow or red), so the two could disagree. The switcher
  shows whenever a window is on a remote (plan 3.4), so the badge never told
  the user anything the switcher didn't. The far user, the one thing only
  the badge showed, is now in the switcher's tooltip: `jlong@devbox
  (connected)` (`machine_switcher::tooltip_text`, `SwitcherProps.address`),
  and the window title keeps `jlong@devbox · api`.
- **The real-host check is a test file, not a manual walk.**
  `app_real_host_tests.rs` runs the app's own `SshRemote` and
  `HostLink::shared` through the registry and a real `ShelbiWindow`, picked
  from the switcher as a click picks. Both tests are `#[ignore]`d (they reach
  the network) and only read the far host: neither starts nor stops a far
  daemon. Run them with `TMPDIR=/tmp` (the test home's `ssh/r-%C` must fit
  the 104-byte socket path; the default `/var/folders/…` doesn't). The
  app's own path, `~/.shelbi/ssh/r-%C`, is about 75 bytes.
- **Try Again's label stays on "Not connected"** rather than adding a
  Connect label: the screen's one connect button is Try Again everywhere
  else, and its behaviour (connect, or probe a held link) is the same.

### The real-host check

`devbox` had Shelbi 0.13.3, which this build can only open in the terminal
view. With the user's go-ahead, `shelbi machine setup devbox` installed
0.17.0, which speaks this branch's native protocols (the listing's `open`
is additive, `REMOTE_PROTOCOL` 1, relay unchanged since v0.17.0). devbox
has no Shelbi projects of its own and its daemon isn't running.

| Step (plan section 9) | Result |
|---|---|
| Connect from the switcher | Done over real ssh (`real_host_from_the_switcher`, `SHELBI_REAL_HOST=devbox SHELBI_REAL_HOST_EXPECT=daemon-stopped`): the window went to devbox at once, then red "Shelbi isn't running on devbox" with Start Shelbi, and it was still stopped five seconds later (nothing starts it but the click). Before the fix above this read "devbox has no Shelbi project named .". Switch to This Mac brought the window home on alpha. An unresolvable host (`real_host_unreachable_is_red_with_the_ssh_reason`) was red with ssh's own "Could not resolve hostname" and Try Again, connected once, and went back to hollow when left. |
| Stop the far daemon (red, Start Shelbi) | The stopped state above, on the real host. Pressing Start Shelbi wasn't done: see below. |
| Switch back and forth with a local orchestrator chat open; quit and relaunch with a window on devbox | Not done on the real host. A native connect needs a project and a running far daemon on devbox. devbox's real `~/.shelbi` also holds the sessions of the hub's devbox workspaces, so a daemon there could reap them. The isolated root this needs (a temporary `shelbi` on devbox's login PATH pointing at `~/.shelbi-msqa`) was held back for the user's approval. `real_host_from_the_switcher` with `SHELBI_REAL_HOST_EXPECT=connected` runs this check (connect, home and back with no second connect, Disconnect) once such a host is up. In-process: `local_sessions_survive_a_round_trip_to_a_remote`, `quit_and_relaunch_restores_a_window_onto_its_remote`. |
| Drop Wi-Fi 30s (yellow then green) and 90s (red then green); sleep the laptop 5 minutes | **Manual.** They would stall every agent on the hub. In-process: rows 9 and 14 (`a_dropped_link_is_yellow_then_red_after_the_grace`, `a_clock_jump_probes_every_held_link`). |

No process was left on devbox: the check started no daemon there, and
its ssh masters closed with the test homes.

### Linux, Reduce Motion, VoiceOver

- **Linux.** No Omarchy host is reachable from this worker. `desktop-linux-ci`
  (Ubuntu 24.04: build, `clippy --all-targets -D warnings`, `cargo test`) was
  dispatched on `jlong/ms-qa` and passed (run 49012515067). The parity
  walk's Omarchy column for Switch Machine… stays "Not walked": the
  switcher, its keys (Ctrl+Shift+M) and the in-window popover are a
  **manual check** on Omarchy.
- **Reduce Motion.** Covered by tests: the switcher jumps in and out
  (`machine_switcher::the_switcher_slides_and_waits_for_its_menu`,
  `the_switcher_waits_for_its_menu_to_close_before_hiding`), and the menu
  fades only without it (`MachineSwitcher::phase`).
- **VoiceOver.** The labels are set (`role` and `aria_label` on the button,
  rows and Connect to remote) and pinned by
  `the_labels_say_the_machine_and_its_state`. gpui-pre 0.3.9 does hand
  them to AccessKit (`accesskit` is its dependency, and
  `Window::debug_a11y_tree_json` dumps the tree). A test can't read that
  tree, though: gpui's test window doesn't implement `a11y_init`, so the
  tree is never activated there (tried in this pass). A walk with VoiceOver
  on the running app is a **manual check**.

### Verified

- Desktop: `cargo build`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test` (1790 pass, 3 ignored: the two real-host tests and one from before).
- Root: `cargo test -p shelbi-app`, `cargo clippy -p shelbi-app -p
  shelbi-tui --all-targets -- -D warnings`, `cargo check --workspace
  --locked`. Neither lockfile moved.
- Real host: both `real_host_tests` against devbox and an unresolvable
  host, as above.
- Visual (`--visual-views`, Dark and `-light`), saved under
  `~/.shelbi/projects/shelbi/scratch/machine-switcher/ms-qa/after/`:
  every machine screen and switcher scene in both themes. Against the
  captures `ms-machine-screens` and `ms-switcher-ui` saved, every frame is
  pixel-identical except `machine-screen-connecting` and
  `machine-screen-unreachable` (under 1% of pixels, and none at a 10% fuzz:
  glyph antialiasing). `machine-screen-project-gone` (from
  `ms-machine-scope`) has no earlier capture and was checked by eye. The
  removed sidebar badge was only drawn in a real remote window, which these
  scenes don't build: its absence is asserted in
  `the_remote_window_names_its_host_and_switches_among_its_projects`.

## `ms-command`: Switch Machine… in the registry, menus, palette and keys

The switcher opens from the keyboard and the menus too: View ▸ Switch
Machine…, ⇧⌘M (Ctrl+Shift+M on Linux) and the palette, which also lists
Switch to <machine> and Disconnect from <machine>. All of it is there only
while the switcher shows, so a Mac with no remote is as it was.

### What landed

- **The registry** (`crates/shelbi-app/src/command.rs`):
  `CommandKind::SwitchMachine` (`action:switch-machine`, "Switch Machine…",
  hidden until a query) with `Effect::SwitchMachine`, listed only while
  `CommandModel::switch_machine` is set. No project needed (a window on a
  machine still connecting has none). `remote_window::command_unavailable`
  lets it run in a window on a remote: it is the way home.
- **The TUI** (`shell/mod.rs` `dispatch_effect`): its model never sets the
  field, so it never lists the command; the arm says the terminal client
  runs on one machine and names `shelbi remote connect`.
- **The palette's machine rows**
  (`crates/shelbi-app/src/launch/machine_palette.rs`, toolkit-free):
  `machine:switch-local`, `machine:switch:<host>` for every machine the
  switcher lists but the window's own, then `machine:disconnect:<host>` for
  each held remote, each with its dot (`entry_dot`) and a line saying where
  it is ("Not connected: connect and switch", "Can't connect: switch and try
  again"). The desktop adds them beside the registry's entries while the
  switcher shows and runs them ahead of the registry's ids: Switch to is
  `pick_from_switcher` (a recent machine connects first, a red one is tried
  again), Disconnect is the row menu's.
- **The desktop** (`app.rs`): `HostCall::SwitchMachine` opens the
  switcher's menu with the window's machine lit (`open_machine_menu(true)`);
  `switcher_shown`, noted each frame from `switcher_wanted`, sets the model
  field (`command_model` has no `cx`) and resyncs the menus when it flips.
  View ▸ Switch Machine… (`menus/tree.rs`, `Placement::View`) is in the
  menu only while the switcher shows. The chord is the window's
  (`keys::switch_machine_chord`): it opens the menu, closes it again while
  open, and goes on to the focused view while the switcher is hidden. It is
  listed in Settings ▸ Keybindings' app shortcuts and the `keys.yaml` stub.
- `desktop/docs/parity.md`: the command walk's row, a Platform differences
  bullet, and the Windows bullet's notice routing brought up to
  `ms-machine-scope`'s.

### Decisions

- **Switch to and Disconnect are palette rows, not registry commands.**
  They come and go with the app's machines, which only the desktop has;
  making them `CommandKind`s would need a menu item per machine (both smoke
  tests require one for every listed command) and TUI arms for commands it
  never lists. The menu bar reaches them through the switcher (View ▸ Switch
  Machine…). This keeps the plan's smoke count, 40 → 41. Their ids carry the
  `machine:` prefix, no registry prefix, and a host named `local` can't
  collide with This Mac's (`machine:switch-local` is no host suffix).
- **The chord is the window's, not a `keys.yaml` default.** A new
  `GlobalAction` would change a shipped default (and need a config-upgrade
  sniffer) for a desktop-only command. ⇧⌘M is free on macOS; on Linux
  Ctrl+Shift+M is free because Minimize (⌘M) isn't offered there.
- **Gated on the switcher showing** (plan 3.4, app-wide), not on any remote
  being known: with only recents the switcher is hidden, and so are the
  command, its menu item and the rows. The New tab still lists recents.
- **A dot row's smaller drawing centers in the palette's icon slot**
  (`views/palette.rs` `render_row`), so its name lines up with the rows
  around it; rows with a full-size icon are drawn as before.

### Verified

- Scenario `switch_machine_opens_the_switcher_only_on_the_desktop`
  (`crates/shelbi-app/tests/command_scenarios.rs`), the full-fixture id list
  in `every_command_kind_has_a_scenario`, and the registry unit test
  `switch_machine_is_offered_only_while_machines_are_switchable`. The TUI
  path (`command_model_from`) never sets the field.
- `launch/machine_palette.rs` unit tests: ids round-trip and never parse as
  registry ids (a host named `local` included); every machine but the
  window's own is a Switch to, held ones a Disconnect, each with its dot and
  line.
- `app_switcher_tests.rs` `the_palette_switches_and_disconnects_machines`:
  with no remote nothing is listed and ⇧⌘M goes on; with devbox held the
  palette lists the command and the rows (not the window's own machine,
  no Disconnect for a recent), View ▸ Switch Machine… is live, Switch
  Machine… and ⇧⌘M open the menu (⇧⌘M again closes it), Switch to devbox
  moves the window with no new connect, Switch to This Mac brings it back,
  and Disconnect from a window on devbox sends it home, devbox hollow, the
  switcher, command, rows and menu item gone.
- `menus::tree` `view_switch_machine_is_there_only_while_the_switcher_shows`
  and the View titles list (⇧⌘M on the item); `commands::tests` (dispatch,
  and it runs while a relaunch is pending); `views::palette`
  `machine_rows_draw_their_dot_in_its_color`.
- Both smoke tests at 41 (the harness holds a staged remote); the TUI's
  `every_registry_command_runs_from_the_palette`.
- Desktop: `cargo build`, `cargo clippy --all-targets -- -D warnings`, and
  `cargo test` (1785 pass, 1 ignored). Root: `cargo test -p shelbi-app`,
  clippy on `shelbi-app` and `shelbi-tui`, `cargo check --workspace
  --locked`; neither lockfile moved.
- Visual check (`SHELBI_VISUAL_ONLY=sidebar --visual-figma`), saved under
  `~/.shelbi/projects/shelbi/scratch/machine-switcher/ms-command/after/`:
  `state-switcher-palette-{dark,light}` (query `switch`: Switch Machine…,
  then each machine with its dot, devbox red, win1 hollow) and
  `state-switcher-palette-disconnect-{dark,light}`. Of the 66 frames
  `ms-switcher-ui` also saved, 52 are pixel-identical; the 14 that differ are
  the New tab and the red machine screen, changed by `ms-new-tab-machines`
  and `ms-machine-screens` (checked side by side), not by this change. The
  menu bar item is native and isn't in the offscreen frames.

## `ms-switcher-ui`: the switcher and its menu

The tab bar has a machine switcher at its left, before the tabs, while the
app holds a remote. It names the window's machine with its status dot; its
menu lists This Mac, then the remote machines by recency, then Connect to
remote. With no remote held the bar is as it was.

### What landed

- **`views/machine_switcher.rs`** (new):
  - `rows(current, local, held, recents)`: This Mac first, then held
    machines the recents store doesn't have yet (the newest), then the
    window's own machine if it's in neither, then the recents in the store's
    order (plan 2.6: never by status, so rows don't jump). Two users on one
    box keep `user@host`; one user's is the bare host (`MachineNames`).
  - `MachineSwitcher`, the toolkit-free state: open/close with the
    `MENU_IN` fade, the highlight (`step` wraps over the machines and
    Connect to remote, `type_ahead` jumps to the next machine starting with
    a letter), a row's context menu, and the slide in and out
    (`slide(wants, now, reduce_motion)`, `TAB_MORPH`, jumping under Reduce
    Motion; it stays while its menu shows).
  - The drawing: the button (`machine-switcher`, plan 7.2: 28pt, a 16pt dot
    in a 20pt slot, the name at most 160pt, `chevron-up-down`; no fill at
    rest, `background_hover` hovered, `surface_depth_20` pressed or open; the
    app's focus ring), the menu (`machine-menu`, plan 7.3: 236pt growing to
    320, `canvas`, `input_border`, radius 12, headers, 36pt rows, a check on
    the window's machine, Connect to remote with a plus) and a row's context
    menu (`machine-row-menu`).
  - Accessibility: the button is `Role::Button` labelled "Machine: devbox,
    reconnecting. Switch machine"; rows read "devbox, can't connect" and
    "mac1, this Mac, current". The tooltip is "devbox (reconnecting)".
- **`tab_bar.rs`**: `TabBarProps.switcher`, drawn between the sidebar
  toggle and the strip, so the strip's origin probe (`first_x`) moves with
  it. Its menu is a `deferred` layer at priority 1 (the row menu at 2), as
  the tab menu's.
- **`app.rs`**:
  - Visibility (plan 3.4): the registry holds a remote, or any window is on
    one. Windows observe the registry; a window changing machine repaints
    the others. The empty chooser on this Mac draws the bar while the
    switcher is in it, so a window sent home with no tab here can still go
    back.
  - `pick_from_switcher` (plan 3.2): the window's own machine closes the
    menu; This Mac, green and yellow switch; red switches and retries now
    (`MachineRegistry::retry`); hollow connects and switches at once, so
    the window says "Connecting to devbox…" and can leave. It shares the
    window's `connect_machine` with the New tab's `pick_machine`
    (`ms-new-tab-machines`), but leaves a New tab in the set it leaves.
  - The row menu: Open in New Window (`open_machine_window` with a new
    window, as the New tab's: it connects a hollow machine and retries a
    red one),
    Disconnect (held machines) and Remove from Recents (the others; the menu
    stays, without the row). This Mac's offers only Open in New Window.
  - Keys while the menu is open, in the window's capture phase (ahead of a
    terminal or the New tab's list): ↑/↓ and Tab/⇧Tab, Return or Space
    picks, Esc closes and gives focus back, a letter jumps; → opens the lit
    row's menu, where ↑/↓, Return, ← and Esc work. The menu holds the
    window's focus while open, as the tab menu does: the bar is beside the
    element whose handler reads keys, not inside it.
  - `hosts_in_use` counts each window's machine, so a machine whose first
    connect failed stays red while a window is on it. A window leaving a
    remote sweeps, so it goes back to a recent once no window is on it.
- **`machine_registry.rs`**: `connect_machine(host)` connects a machine
  with no project named. `reach_machine` (`remote_session.rs`) reads the
  listing and checks the link with its first open project, else its first
  listed, else no project (a host with none yet, as the New tab's connect
  did with its stub session, which this replaces). `retry(host)` probes a
  held machine now, or connects it again. The window's `connect_machine`
  (from `ms-new-tab-machines`) now goes through these two. A
  visual-check-only `stage(host, dot)` holds a machine with no link for the
  `--visual-figma` scenes.
- **Theme**: `icon_red` (Figma `icon/red`: `#ff66ab` Dark, `#f21478`
  Light; Omarchy's red) and `surface_depth_20` (Figma `surface/depth-20`,
  `#acb4cf33` in both modes; Omarchy's `neutral.rest`). The switcher's
  name and red dot on the bar at rest and pressed, and the red dot on the
  menu, are in the contrast pass. One shortfall is a documented exception
  (dark, red on the pressed pill, 2.74: Figma's values, and the label says
  it too).

### Decisions

- **`surface_depth_20` is a new fill role, against plan 7.2's "map it to
  the existing token with that value".** The only token with
  `#acb4cf33` in both modes is `divider_strong`, a stroke. The contrast
  setting strengthens strokes (alpha doubled), so the pill would darken
  under the machine's name as the setting rises:
  `no_pairing_loses_contrast_as_the_setting_rises` failed with it (Dark,
  foreground on the pressed pill, 5.380 to 5.340 at 5%). Section 10's entry
  names the new token too. (`palette.rs` also notes `background` as
  `surface/depth-20` at 18% / 12%: an older value of the variable.)
- **Only `icon_red`'s pairings join the Omarchy contrast pass.** Pairing
  the green and yellow dots with the bar would move every Omarchy theme's
  dots and foreground. Those dots are the app's own tokens, checked where
  the rest of the app draws them.
- **A hollow pick needs a machine-level connect**, since a connect took a
  project. `reach_machine` picks the session. Rebased onto
  `ms-new-tab-machines`, which had its own `pick_machine`,
  `open_machine_window` and a stub-session connect: there is one of each
  now, and the switcher uses them.
- **The button never shows a hollow ring** (plan 7.3): a window on a
  remote nothing is connecting yet shows yellow.
- **→ opens a row's menu from the keys.** The plan names no key for it;
  macOS has no context-menu key, and → reads as "more about this row".
- **The menu's dividers are `style::menu_divider`** (`divider_strong`, as
  the tab menu's), which is Figma's `theme.divider` value; the plan's
  `divider` is a lighter token.

### Verified

- `desktop/src/app_switcher_tests.rs` (12 tests):
  - `the_tab_bar_is_unchanged_with_no_remote`: recents alone bring no
    switcher; the first tab's rule is at `LEAD_X + 1`, in two windows and
    with the sidebar hidden.
  - `the_switcher_shows_in_every_window_once_a_remote_is_held`: both
    windows, the button at `LEAD_X`, the strip 8pt past it, each naming its
    own window's machine, both gone after Disconnect.
  - `the_switcher_menu_lists_local_then_remotes_by_recency`: the order, a
    red row keeping its place, the dots, the check, the menu 4pt under the
    button and 236 wide, 36pt rows, a press outside closing it.
  - `keyboard_drives_the_switcher_menu`: the focus ring, Return and Space,
    ↑/↓ wrapping, type-ahead, Esc, the row menu from the keys (Disconnect),
    picking a machine and This Mac, and Connect to remote.
  - `a_hollow_pick_connects_then_switches` and
    `a_hollow_pick_that_fails_is_red_while_the_window_is_on_it` (back to a
    recent once left).
  - `a_red_pick_switches_and_retries`: one probe on the pick, none on the
    window's own machine, green once the daemon is back.
  - `the_switcher_waits_for_its_menu_to_close_before_hiding` and
    `the_switcher_slides_in_and_out_with_motion`.
  - `a_rows_menu_removes_a_recent_and_opens_a_new_window` (the store is
    rewritten; Disconnect offered only for a held machine; new windows on
    This Mac and on devbox).
  - `a_narrow_window_drops_the_name_and_a_long_one_truncates`.
- Unit tests in `machine_switcher.rs` (10): the row order, a held machine
  not yet remembered, the window's machine always listed, two users on one
  box, the keys' wrapping, type-ahead, each row's actions, the slide
  waiting for the menu, the labels, each dot's drawing.
- The tests that hard-coded `LEAD_X + 1.0` read `first_x`
  (`app_tabs_tests.rs`, `app_column_tests.rs`) and also check it's still
  `LEAD_X + 1` with no remote.
- `theme::` tests: the contrast exceptions, the theme doc's rows, the
  Omarchy golden (only the `icon_red` lines are new).
- Visual checks, saved under
  `~/.shelbi/projects/shelbi/scratch/machine-switcher/ms-switcher-ui/`:
  - **No remote, pixel-identical**: `SHELBI_VISUAL_ONLY=sidebar
    --visual-figma` from the base commit (`before/`) and from this branch
    (`after/`). All 54 frames the base draws (every sidebar and tab-bar
    state, Light and Dark) are identical, 0 pixels apart
    (`magick compare -metric AE`).
  - **The real shell** (`after/state-switcher-*`, same run): at rest on
    `mac1` with mac2 and devbox held (2952:13153), the menu open (2952:33504
    in Dark), the menu with devbox red (2952:26308 in Light), and the window
    on devbox for each dot. The registry holds each machine as staged
    (`MachineRegistry::stage`, visual-check only), with no listing. So the
    dot scenes show the button over an empty New tab, not the machine
    screen, which the tests cover.
  - **`--visual-views`** (`views/*/switcher-*`): the real tab bar over a
    plain body, Dark and `-light`: rest, open, open with devbox red, each
    dot, the focus ring, a 440pt window (dot and chevron only) and
    `switcher-none` (no remote).

## `ms-new-tab-machines`: the New tab and launch window list machines

The right panel of the New tab and the launch window now lists the
projects on the view's machine, then "Remote machines": one row per recent
machine, by recency. Picking a row goes to that machine. The per-project
"Recent remote sessions" list is gone from the desktop (plan question 5);
the TUI launch screen still lists sessions and is unchanged.

### What landed

- **`shelbi_app::launch::machine_rows`** (new, toolkit-free): `MachineList`
  builds `MachineRow`s from the recent machines, the recent sessions (for a
  far user) and a `MachineFacts` the client implements (registry status,
  held hosts, far user, the window's away sets). Rows run This Mac first on
  a remote window, then recent machines newest first, then any held machine
  the recent list lacks. The window's own machine is never listed. Each row
  has its dot, its name (`MachineNames`), a line (`user@host`, then why it's
  red, else the projects the window left there, else "last used 3 days
  ago"), and a trailing status word (Connected, Connecting…, Reconnecting…,
  Can't connect, This Mac's Switch) or a Connect button for a hollow one.
  `MachineRow::menu()` gives the context menu: Open in New Window, then
  Disconnect (held) or Remove from Recents (not held). Also
  `projects_heading`, `no_projects_on`, `short_line` (every
  `MachineError`, no wildcard) and `last_used`.
- **`LaunchModel.machines`**: `LaunchModel::load` fills it from
  `RecentRemotes::machines()`. The TUI's `row_count`, `action_at` and
  `state` leave it out.
- **`LaunchView`** (`views/launch.rs`):
  - It carries a `Place { machine, away }`: the launch window is on this
    Mac, and a New tab is on its window's machine (`ShelbiWindow::new_tab_place`).
  - It observes the registry, so dots, words and a remote's projects
    follow it.
  - `rows()`: "Projects on mac1" (registered projects), or "Projects on
    devbox" (the registry's listing, with "No projects on devbox yet."
    when empty), then the machine rows.
  - A click anywhere on a row picks it, and so does Return. ⌥-click opens
    a new window instead. Right-click opens the row's context menu (Esc or
    a click outside closes it).
  - The empty state shows only on this Mac with no project and no machine.
  - Open Shell is hidden on a remote's New tab, and the action is refused
    there too.
  - The shared `card` gained `card_led` (a lead element in the folder's
    place) and `machine_dot` (its slot as wide as the folder, so machine and
    project titles line up).
  - Selectors: `launch-machines` (`-heading`, `-empty`),
    `launch-machine-<i>`, `-dot`, `-connect`, `-status`,
    `launch-machine-local`, `launch-machine-menu-{new-window,disconnect,remove}`,
    `launch-projects-heading`, `launch-projects-empty`.
- **`Deps`** gained `far` (open a project on the view's remote) and
  `machine` (`MachinePick { machine, new_window }`).
- **`app.rs`**:
  - `NewTabChoice::Project` takes a `ProjectKey`, and
    `NewTabChoice::Machine(MachinePick)` is new.
  - `ShelbiWindow::pick_machine(to)` connects a remote the registry
    doesn't have up (`connect_machine`: a recent machine, or a red one,
    tried again now; connected, connecting or reconnecting ones are left
    alone). It then switches the window there, and the New tab the pick
    was made on goes (`switch_machine_with(.., used_new_tab)`).
  - `open_machine_window(machine, then, new_window)` is the launch
    window's pick, a far project there, and Open in New Window. Without
    `new_window`, the frontmost window already on the machine comes up.
    Otherwise a new window opens: a blank one that picks the machine, or
    for this Mac one on a New tab. The launch window then closes.
- **Leaving a machine that never connected lets it go.**
  - `hosts_in_use` counts each window's machine, so a window on a red
    machine with no tab keeps it held. Before, the post-failure sweep let
    it go and the `Released` event pulled the window home.
  - `switch_machine_with` sweeps when a window leaves a remote, so the
    machine turns hollow again (catalog row 1's "drops back to hollow").

### Decisions

- **A red row's line says why it's red** ("Shelbi isn't running there"),
  ahead of the projects left there or the last-used time. 5.2 lists the
  three as alternatives, and the wireframe shows the error for the red row.
- **A held machine missing from the recent list is still listed** (after
  the recent ones), so a failed recents write or an adopted host never
  hides a connected machine.
- **A machine pick from the New tab uses the New tab up**, like a project
  pick that moves the window. Coming back to the machine left finds its
  tabs without it.
- **The Connect button is drawn, but the row takes the click.** The whole
  row connects, so the button has no handler of its own and a click on it
  is the row's.
- **The connect for a machine pick uses a stub session** (host only), as
  the pending-tab flow's `open_host` already does. The window learns the
  result from the registry it observes, not from a waiter.
- **Red is `theme.error` for now**: `icon_red` arrives with
  `ms-switcher-ui`. `machine_dot` is the one place to switch it.
- **Opening a remote's New tab reads its listing again** (plan 2.2), through
  `ms-machine-scope`'s `MachineRegistry::refresh_listing`. The view shows
  the registry's listing meanwhile and follows it when the read lands.

### Verified

- Root: `cargo test -p shelbi-app -p shelbi-tui`, `cargo clippy -p
  shelbi-app -p shelbi-tui --all-targets -- -D warnings`, `cargo check
  --workspace --locked` (lockfile unchanged). New unit tests in
  `launch::machine_rows` (8) and `the_tui_rows_leave_the_machines_out`
  (catalog row 24, the TUI's half).
- Desktop: `cargo build`, `cargo clippy --all-targets -- -D warnings`,
  `cargo test`. New tests:
  - `views/launch_tests.rs`: `the_new_tab_lists_machines_by_recency`,
    `no_machine_yet_says_where_they_show`,
    `a_machine_row_picks_its_machine_anywhere_on_it`,
    `a_machine_rows_context_menu_opens_a_window_or_forgets_it`.
  - `app_new_tab_machines_tests.rs`:
    `a_remote_new_tab_lists_that_machines_projects`,
    `a_remote_new_tab_with_no_project_says_so`,
    `open_shell_is_hidden_on_a_remote`,
    `picking_this_mac_on_a_remote_new_tab_switches_home`,
    `a_hollow_machine_row_connects_and_switches`,
    `a_machine_that_cant_be_reached_keeps_the_window_on_it_red`,
    `disconnect_on_a_machine_row_lets_it_go`,
    `option_click_opens_another_window_on_the_machine`,
    `the_launch_window_opens_a_window_on_a_picked_machine`.
- Captures (`SHELBI_VISUAL_ONLY=launch`, before and after, Light and Dark)
  are in `~/.shelbi/projects/shelbi/scratch/machine-switcher/ms-new-tab-machines/`.

## `ms-machine-screens`: every error state has its screen and action

A window on a remote machine that isn't up for it shows that machine's
state in place of its shell, under the tab bar, with the one button that
fits it and always Switch to This Mac. The foot bar (Start Shelbi, Sign
In) and the separate changed-host screen are gone: they are two of these
screens now.

### What landed

- **One model, one renderer** (`views/bootstrap.rs`). `MachineScreen::of`
  builds the screen from `MachineFacts`: the registry's status, cause,
  busy flag, connect and down times and NotNative listing, plus the
  window's waiting tab and its own line. It is pure and unit-tested.
  `render_machine_screen` draws it, and its clicks come back as
  `MachineClick` (`Action`, `Home`, `ChangeHost`, `TerminalView(session)`,
  `Install`). Each state of plan 3.1 has a `MachineScreenKind`:

  | Kind | Title | Button | Also |
  |---|---|---|---|
  | Connecting | Connecting to devbox… | none | the waiting tab; "N seconds so far." from 3s |
  | Reconnecting | Reconnecting to devbox… | none | only with no project drawn (one drawn stays as last drawn) |
  | Unreachable (first connect) | Can’t reach devbox | Try Again | ssh's reason |
  | Unreachable (retrying, past the grace) | Can’t reach devbox | Try Now | "lost its connection 2 minutes ago and is still trying" |
  | SignIn (asked) | Sign in to devbox | Sign In | the `ssh-copy-id` hint |
  | NeedsKey (not asked) | devbox needs an SSH key | Try Again | Change Host… |
  | HostKey | devbox’s host key isn’t trusted | Try Again | `ssh devbox` with Copy; Change Host… |
  | NoShelbi | Shelbi isn’t installed on devbox | Try Again | Install Instructions (shelbi.dev/install); Change Host… |
  | NotNative | devbox opens in its terminal view | Try Again | version line; each project with Open in Terminal View |
  | Changed | Shelbi on devbox changed | Reopen | the panes close |
  | Stopped | Shelbi isn’t running on devbox | Start Shelbi | started only on the click |
  | Failed | Can’t connect to devbox | Try Again | Change Host… |
  | NotConnected | Not connected to devbox | Try Again | the window's line (let go) |
  | ProjectGone | api was removed from devbox | Close Tab | `ms-machine-scope`'s screen (plan 6.6), folded in |

  The selectors are `machine-screen`, `machine-screen-action`,
  `machine-screen-local`, `machine-screen-change-host`,
  `machine-screen-install` and `machine-screen-terminal-<n>`. While the
  button's connect, probe or start runs, it waits, disabled with a spinner
  ("Trying…", "Signing In…", "Starting Shelbi…"). The error stays up until
  the retry lands.
- **When it shows** (`ShelbiWindow::machine_screen`): the window is on a
  remote, and the selected tab isn't a New tab or a shell tab, and one of
  these holds:
  - its pending tab is opening or couldn't;
  - it has no tab yet;
  - the shown project's machine is red (any `MachineStatus::Error`).

  A red machine's panes stay attached under the screen and come back when
  it does. Only Changed closes them, as before.
- **Actions** (`machine_click`):
  - Try Again on a pending tab connects again (`retry_pending`); on a held
    machine it, like Try Now, probes now (`probe_now`).
  - Sign In on a held machine is the registry's `sign_in`. On a first
    connect it connects again, and that connect may ask.
  - Start Shelbi on a held machine is the registry's `start_daemon`. On a
    first connect that found the daemon stopped (nothing held yet),
    `start_daemon` now only starts it (through the connector), and the
    window connects again once it's up.
  - Reopen decides again.
  - Open in Terminal View opens that project's far TUI beside the window
    (`remote_session::open_terminal_view`). The window and its tabs stay.
- **Change Host…** opens the Connect dialog over the window with the host
  in the field and its error under it: `ConnectDialog::with_host(host,
  error)`, from `ConnectFlow::with_host` and the now-public
  `ConnectFlow::set_error` (`shelbi-app`). Editing the field clears the
  line, as for any refusal.
- **Registry reads** (`machine_registry.rs`): `busy`, `connecting_for`,
  `down_for` (from the new `MachineLife::down_since`), and
  `not_native_listing`. `Reached::NotNative` now carries the listing it
  read, and the registry keeps it while the machine is NotNative.
  `RemoteBar`, `bar()`, the window's `remote_bar*`, `test_bar` and
  `render_remote_changed` are gone. Tests set a machine error with
  `set_machine_error`.
- `FakeRemote::fail_host(host, error)` (test-support): a fake already in
  use refuses a host until `add_host` lists it again.

### Decisions

- **NotNative offers Try Again too.** The plan lists only Open in Terminal
  View per project. Without Try Again, a host updated to the same version
  can only be retried by leaving and coming back (until `ms-switcher-ui`'s
  red-pick retry lands). The terminal view per project is still the
  screen's point.
- **Change Host… shows for HostKey, NoShelbi, Failed and NeedsKey**
  (`SignIn { asked: false }`). That is plan 3.2's list plus row 3's. It
  does not show for Unreachable, which row 1 gives only Try Again and
  Switch to This Mac.
- **A red machine covers the shown project** (plan 3.1: "What a window on
  it shows" is the machine screen for every red state). This includes
  Start Shelbi and Sign In, which used to be a bar under the still-drawn
  project. Reconnecting (yellow) still draws the project as it was.
- **Try Again shows only where there's something to connect**: a waiting
  tab, or a held machine to probe. A window on a remote with no tab and
  nothing held (`awaiting_machine`) keeps `ms-window-machine`'s screen
  with no Try Again. The switcher's red pick (`ms-switcher-ui`) is that
  connect.
- **NoShelbi links to `https://shelbi.dev/install`** rather than showing a
  command, since the far host's OS isn't known.
- **The connecting count** redraws once a second through a one-shot timer
  (`machine_tick`) while the Connecting screen shows. Its time is the
  registry's clock, so tests drive it.
- Copy uses curly apostrophes like the screen before it, and no em dashes
  (`the_copy_has_no_em_dash`).

### Verified

- `desktop/src/app_machine_screen_tests.rs` (new, 10):
  - row 1: `an_unreachable_machine_turns_red_and_drops_to_recent_when_left`
    (connecting, red with ssh's reason, no retry loop, the busy Try
    Again, and hollow once the window leaves);
  - row 2: `a_refused_sign_in_is_red_until_sign_in_is_pressed`;
  - row 3: `a_host_needing_a_key_says_so_and_offers_change_host`;
  - row 4: `an_untrusted_host_key_is_never_accepted` (no connect and no
    channel, even on Try Again);
  - row 5: `a_host_without_shelbi_shows_install`;
  - row 6: `a_machine_on_another_version_offers_terminal_view_per_project`;
  - row 8, first connect: `a_first_connect_to_a_stopped_daemon_starts_it_only_on_click`;
  - `a_link_down_past_the_grace_covers_the_project_with_try_now`;
  - `change_host_prefills_the_connect_dialog_with_the_error`;
  - `every_machine_screen_has_switch_to_this_mac`.
- Row 8 held: `a_stopped_far_daemon_is_red_and_starts_only_on_click` now
  checks the screen in both windows. Row 7:
  `a_changed_host_shows_reopen_in_every_window_on_it` checks the Changed
  screen.
- `app_remote_tests`: the changed host's Reopen lands on the NotNative
  screen with its project's Open in Terminal View, and the refused
  sign-in shows the Sign In screen and clears on Sign In.
  `app_notice_tests` keeps the relaunch bar only.
- Unit tests:
  - `views::bootstrap::tests::machine_screens` (9): every error's kind
    and action, no em dash, Try Again only with a connect, busy, the
    seconds count from 3s, "how long ago", the host key command, the
    NotNative version line and projects, and a machine let go.
  - `ConnectFlow::with_host` (`with_host_prefills_the_field_and_the_error_until_an_edit`).
  - `MachineLife::down_since` (in `a_dropped_link_is_yellow_then_red_after_the_grace`).
  - `FakeRemote::fail_host`.
- Visual: `--visual-views` renders `machine-screen-<state>.png` for every
  state, Dark and Light. Before and after captures are in
  `~/.shelbi/projects/shelbi/scratch/machine-switcher/ms-machine-screens/`.

## `ms-machine-scope`: everything else follows the machine

What a window does beyond its own tab bar now goes by its machine: the
open-set reconcile, a quit, Close Others, notices, dragging and tearing off
tabs, Move to Window and New Window. A far project removed from its host
takes its tab with it.

### What landed

- **`sync_tabs`** (`app.rs`): a project tabbed in another window on this
  machine gets no tab here, and that now counts a window away on another
  machine whose set for this one holds it (`tabbed_on`). Without it, a
  second window took the away window's tabs and they were doubled on its
  way back.
- **`after_quit_project`** also takes the quit project out of the set
  waiting for its machine (`drop_from_away`). A set left with no tab holds
  a New tab, selected, so coming back lands there (plan 6.4) instead of on
  a first visit.
- **Close Others** already closed `self.tabs` only, the window's machine:
  now pinned by a test.
- **Notices** (`open_notice_tag` / `notice_window`, plan 6.3), in turn: a
  window on the project's machine showing it; else one on that machine with
  its tab; else a window with its tab waiting in an away set, which switches
  to the machine; else, for a project here, the frontmost window on this Mac
  (the frontmost window of all going home when none is on it); for a remote
  one, a new window on that machine (over the registry's held link, else
  connecting). A window on that machine without the tab is left as it is.
  Before, a remote notice no window had a tab for did nothing.
- **Drag**: `TabReorder::host` opens no gap for a tab of another machine
  (`ProjectTabs::belongs`), and the drag session's gap over such a bar is
  `None`. The drop there was already refused (`move_tab`), so the tab stays
  where it was. A drop outside every bar still tears off.
- **Move to Window** lists only windows on the window's machine, plus New
  Window.
- **Tear-off**: the new window is on the tab's machine
  (`WindowState.machine`, also for one opening its host itself), and
  `host_of_tab` falls back to the registry's held `RemoteWindow` when the
  source has none open, so a torn-off remote tab never connects again.
- **New Window (⌘N)** opens on the asking window's machine
  (`open_new_tab_window(machine)`), on a New tab, connecting nothing.
- **A far project removed while its tab is open** (plan 6.6):
  - `MachineRegistry::refresh_listing(host)` reads the held host's listing
    off the UI thread (one read at a time per host) and, when it loads,
    replaces the held listing and emits `MachineEvent::Listed(host)`. A
    failed read logs and changes nothing. A successful connect emits
    `Listed` too.
  - Refreshes run on a reconnect (a probe that brought the link back), on
    a window switching to the machine, and from a connect (plan 2.2's list,
    less the New tab's, which is `ms-new-tab-machines`').
  - A window on that machine (`listing_refreshed`) drops each unselected
    tab whose project is no longer listed, with one flash ("api is no
    longer on devbox."). The selected one shows the machine screen's new
    **Project gone** (`MachineScreenKind::ProjectGone` since `ms-machine-screens`, "api was removed from
    devbox", Close Tab and Switch to This Mac), its panes closed. Close Tab
    moves to the neighbor, else a New tab on the machine; nothing is quit.
    A gone project listed again opens again. The window's own copy of the
    host takes the new listing (the palette lists from it).
- **`FakeRemote::set_failing`** (shelbi-app, test-support): a host in use
  stops answering until `add_host` gives it projects again.

### Decisions

- **Notice routing follows plan 6.3's numbered steps literally.** Its
  closing line ("a window is never switched off its machine for a notice
  about another unless it holds that project's tab in its away set")
  disagrees with step 4 ("switching the frontmost window to local when none
  is on it"). Step 4 names the case, and `ms-window-machine` already
  implemented it (`a_local_notice_brings_a_remote_window_home`), so it
  wins: with no window on this Mac, a local notice brings the frontmost
  window home. Its devbox set waits in its away set. A remote notice never
  moves a window: it opens a new one on its machine.
- **Project gone is the pending tab state with a marker** (`gone`,
  checked by `gone_tab()` against `pending`), not a new selection kind:
  the tab bar, `selected_tab`, `shows` and saving treat it as the
  selected tab with no project shown. `show_pending` clears the marker.
- **Only the current machine's set is judged** on a listing refresh.
  Away sets are judged when the window comes back (the switch reads the
  listing again).
- **A listing refresh only follows a fresh read** (connect, reconnect,
  switch, an explicit refresh), never a listing a window adopted from
  another (a dragged tab's), which may be older than the tabs.
- **The Project gone screen's action is Close Tab** with `x-mark`,
  Secondary, on the same `machine-screen-action` selector the other
  variants use; `render_machine_screen`'s first callback is now the
  screen's action (`on_action`), which the window routes
  (`machine_screen_action`: Close Tab on a gone tab, else Try Again).
- **A tab of no machine** (a shell's) tears off onto the source window's
  machine.

### Verified

- `desktop/src/app_machine_scope_tests.rs` (15 tests):
  - Catalog row 13 (`a_removed_far_project_closes_its_tab_or_says_so`:
    a failed listing drops nothing, an unselected tab goes with a flash,
    the selected one shows Project gone, comes back when listed again, and
    Close Tab leaves a New tab) and
    `a_switch_to_a_machine_reads_its_listing_again`.
  - Row 19 (`a_tab_never_drops_into_a_window_on_another_machine`, real
    pointer drag: no gap, gamma doesn't move, the drop changes nothing) and
    `the_existing_drag_between_windows_still_works_on_one_machine`.
  - Row 20 (`a_quit_project_leaves_away_sets_too`) and
    `a_far_project_quit_leaves_the_set_waiting_for_its_machine`.
  - Row 21 (`a_notice_brings_its_window_back_to_its_machine`),
    `a_notice_goes_to_a_window_on_its_machine_before_moving_one` and
    `a_remote_notice_goes_to_a_window_on_its_machine` (shown, away,
    and nowhere: a new window over the held link, no connect).
    `app_remote_tests.rs`' `a_clicked_notice_opens_in_its_remote_window_and_keeps_the_project`
    now expects a far project no window has a tab for to open a window of
    its own on devbox (it did nothing before).
  - `close_others_leaves_other_machines_sets`,
    `new_window_opens_on_the_same_machine`,
    `a_torn_off_remote_tab_reuses_the_registry_link`,
    `a_tab_torn_off_with_its_host_unopened_still_takes_the_registry_link`,
    `move_to_window_lists_only_windows_on_the_tabs_machine` and
    `a_project_tabbed_in_a_window_away_on_a_remote_gets_no_second_tab`.
  - The reconcile, quit, notice and tear-off tests also check that no
    project has a tab in two windows (away sets counted). Reverting the
    `sync_tabs`, quit and drag fixes fails four of the tests.
- `views/tab_drag.rs`: `a_bar_on_another_machine_opens_no_gap_and_takes_no_drop`.
- shelbi-app `launch::remote`: the fake's `set_failing` in
  `a_fake_in_use_takes_a_second_host_and_stops_and_starts_its_daemon`.
- The existing tear-off, drag, Move to Window and notice tests
  (`app_window_tests.rs`) pass unchanged.
- Captures: `machine-screen-project-gone-{dark,light}.png` in
  `~/.shelbi/projects/shelbi/scratch/machine-switcher/ms-machine-scope/`
  (a new screen: there is no before).

## `remote-opens-what-is-open`: a remote's tabs are what is open there

Each time the app connects to a machine, a window's tabs on it become the
projects and shells open in that machine's own app, in its order, with its
selected tab selected. It replaces the first-visit set, its eight-project
fallback and the arrangement saved from dragging.

### What landed

- **The listing** (`RemoteListing`) gains `shells` (session, label, layout),
  `open_tabs` (one order for projects and shells) and `open_selected`. All are
  optional and read leniently, so either side can be older. The far side reads
  them from its `desktop-windows.json` (`launch/desktop_windows.rs`), each
  window's tabs in turn, and leaves out a shell with no session running.
- **Which connect** (`MachineRegistry::visit`): a number that changes each time a
  machine is taken hold of. The same link again, or a link that dropped and came
  back, keeps it.
- **The match** (`src/app_remote_match.rs`, `match_remote`): once per window and
  connect, as the machine comes up under the window or the window arrives on it.
  `machine_tabs::open_there` says what is open. A window opened on a machine that
  is already up (a torn-off tab, New Window) keeps what it opened with.
- **Shell tabs know whose panes they have** (`ShellTab::there`, saved as `there`
  in `far_shell_tabs`).
- `tab_order.rs`, `ProjectTabs::arrange` and the saved arrangements are gone. An
  old `desktop-tab-order.json` is neither read nor removed.

### Decisions

- **Shells opened from here come back** after the machine's own tabs, in the
  order they had here, while their sessions run. The other sessions on that
  machine aren't listed.
- **A tab left out ends nothing.** Its panes let go, and its session runs on.
- **What the user does while it connects stands**: a tab they moved to stays
  selected if it is still there, and a project they opened stays.
- **The Connect dialog on a machine a window is on** matches that window again.
- **A split made here in one of the machine's own tabs** stays in it at the next
  match, to the right of what is there.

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
  `Away` map (`MachineId` to set), `first_visit` (replaced by
  `remote-opens-what-is-open`, above; plan 2.3 step 3 then: the listing's open projects minus those tabbed in another window on that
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
    `open_remote_session_in` (New tab, launch window; the Connect dialog has
    connected already, and opens through `open_pick_in`).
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
