# tab-shortcut-overlay: a tab's ⌘N lies over its name

## What landed

Holding ⌘ no longer changes a tab's width. Each tab's shortcut is drawn over
the end of its name, and the name fades out before it. Nothing in the title
bar moves on the press or the release.

```text
⌘ up     ( ● Shelbi )( ● Website )( ● Twirl Dress-Up Studio )
⌘ held   ( ● She░ ⌘1 )( ● Web░ ⌘2 )( ● Twirl Dress-Up S░ ⌘3 )
```

- **The shortcut** (`hotkey_badge` in `views/tab_bar.rs`) is out of the pill's
  layout, 8pt from its right edge. It has no fill and takes no press: a click,
  a right-click, a drag and the hover under it are the tab's. It never starts
  over the dot, however short the name.
- **The fade** (`elements/fading_text.rs`) is of the text itself, not a
  gradient over it, so it looks right on a selected, hovered or bare tab, in
  every theme and on the glass. gpui has no gradient for text: the line is
  painted once per point of the 16pt fade, each time clipped to that slice and
  fainter. The slices meet on whole device pixels.
- **A name cut short** shows no "…" while ⌘ is held. The name laid out at rest
  stays, unseen, and keeps the tab's width; the whole name is drawn over it
  and fades where the shortcut starts. "Closing…" does the same.
- **The New tab** follows the same rule, so the `+` slot no longer widens for
  its shortcut.
- **On Windows and Linux** the hint is the digit alone (`3`, not
  `Ctrl+Shift+3`). Spelled out it is wider than most names, and would cover
  them; the two keys it leaves out are the ones being held.

## Checking it

- Tests: `holding_command_moves_nothing_in_the_tab_bar`,
  `a_tabs_shortcut_is_over_the_end_of_its_name`,
  `a_shortcut_over_a_tab_takes_no_clicks` (`app_tabs_tests.rs`), the machine
  switcher's place in `the_switcher_shows_in_every_window_once_a_remote_is_held`,
  and the slices in `elements/fading_text.rs`.
- Renders: `SHELBI_VISUAL_ONLY=tab-hotkeys cargo run --features visual-check --
  --visual-views <dir>` draws the bar with ⌘ up and held, opaque, on the glass
  and squeezed, and checks that no tab moved.
