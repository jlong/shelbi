# desktop-new-tab-window-shortcuts: ⌘T for a New tab, ⌘N for a new window

## What landed

⌘T opens a New tab and ⌘N opens a new window on one, the browser chords. The
tab bar's `+` was the only way to a New tab before, and File ▸ New Window was
⌘⇧N and opened on the current project.

```
⌘T                                   ⌘N
┌───────────────────────────────┐    ┌──────────────────────┐
│ alpha │ beta │ × New tab │    │    │ × New tab │          │
├───────────────────────────────┤    ├──────────────────────┤
│        launch screen          │    │    launch screen     │
└───────────────────────────────┘    └──────────────────────┘
```

- **New Tab** (`AppCommand::NewTab`, `menu:new-tab`): a client action, not
  a registry command, since the TUI has no tabs. File ▸ New Tab, ⌘T
  (`keys::new_tab_chord`; Ctrl+Shift+T on Linux, where it is in the
  palette's client entries too). It runs `ShelbiWindow::new_tab`, the same
  `open_new_tab` the `+` runs: a window has one New tab, so ⌘T on a window
  that has one selects it. Not over the chooser with no tab bar, which lists
  the projects already (Switch Project…'s rule).
- **New Window** (`CommandKind::NewWindow`, `action:new-window`): ⌘N
  (`keys::new_window_chord`; Ctrl+Shift+N on Linux, as before). It opens
  `app::open_new_tab_window`: an `Opening::Blank` window (`new_blank`, which
  takes `Shell`'s shared `Ready`, so no second bootstrap) cascaded off the
  frontmost window (`cascade_off_frontmost`), then its New tab. So it works
  from any window: one on a project here or on another machine (the registry
  no longer refuses it in a remote window), one on its New tab, the chooser
  (`multi_window` stays on there).
- **Over a terminal**: the window takes both chords in `on_key_down` before
  anything else, and `takes_from_terminal` hands them up from a focused
  terminal. ⌘⇧N is no longer the window's.
- **A pick on the new window's New tab** is `new_tab_chose`, as on any New
  tab: a project opens in its place; one with a tab in another window comes
  up there and the New tab goes, and its window with it, being its only tab.
- **The docs tree** gave up ⌘N (New Document is its button and its context
  menu, which no longer show a chord for it); ⇧⌘N is still New Folder. On
  Linux the tree's New Folder chord is Ctrl+Shift+N, New Window's: the tree
  takes it while it has the keys, as before.

## Tests

- `app_new_tab_tests`: `command_t_adds_the_new_tab_and_selects_it` (the
  chord, again, and File ▸ New Tab), `command_t_over_a_focused_terminal_...`,
  `command_n_opens_a_window_on_a_new_tab_from_any_window` (cascade, from a
  window on its New tab, more than once, File ▸ New Window, both picks).
- `keys`: `cmd_n_is_new_window_and_cmd_t_is_new_tab`, the Linux chords;
  `menus::tree`: the File menu's first items and their shortcuts on both
  platforms; `views::docs`: ⌘N makes no document, ⇧⌘N a folder.
