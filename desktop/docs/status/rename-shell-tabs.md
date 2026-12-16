# rename-shell-tabs: rename a shell tab or a project in place

## What landed

```
 ● Shelbi │ >_ [dev server|] │ +      double click: the name is a field, all selected

 ● Shelbi │ >_ dev server │ +
            ┌───────────────┐
            │ Rename Tab    │         right-click
            └───────────────┘
```

- **Shell tabs**: a double click on the tab, or Rename Tab in its context menu
  (its only row).
- **Projects**: a double click on the tab or on the project's name in the
  sidebar's header, or Rename Project in the menu a right-click on either
  opens. The name is edited where it was clicked.
- Return, a click elsewhere and the window going inactive save. Esc, an empty
  name and the same name change nothing. Picking another tab (⌘1 to ⌘9) saves
  first.
- A rename moves neither the dark background nor the keyboard. While its field
  is open the region that had the focus (the nav, the main area or a split's
  pane) stays on the canvas, and Return or Esc gives the keyboard back to what
  had it. A click elsewhere takes both.
- While a name is edited its tab takes no click or drag (a drag in the field
  selects text), and plain keys stay in the field.

## Where it lives

- `src/app_rename.rs`: the window's state and saves. `src/views/name_field.rs`:
  the field both places draw.
- A shell's name is `ShellTab`'s label, saved in `WindowState::shell_tabs`.
  Nothing a shell prints (a terminal title) changes a tab's label.
- A project's name is `name:` in its config, written by
  `shelbi_app::settings::properties::rename` through the project's
  `ProjectHandle`: the same hash-checked, comment-keeping save as Settings ▸
  Project, sent to the daemon that owns the project, here or on its machine.
  Its ID, folder and branches don't change. For an in-repo project that file is
  in the repository, so the rename shows up in `git status`, as one made in
  Settings does.
- The new name shows at once (`name_saves`, held over feed reads until the
  save lands), then in every window. A failed save puts the old name back and
  says why in a toast.
- The field's focus is no region's: `app_surface.rs`'s `region_keys` answers
  `Keys::Elsewhere` while it has it, as for a menu. `NameEdit::before` is what
  had the keyboard (a menu's Rename takes it from `TabMenu::focus_before`,
  since the menu took it first).
- The save comes back to its window by its typed handle. gpui's `update_in`
  picks the window that last drew the entity, which is another one when that
  window's tab menu has read this one.

## Checks

`app_rename_tests.rs`, `app_shell_tab_tests.rs`, and the shared save's tests in
`settings/properties.rs`. The focus and the background are
`a_rename_moves_no_background_and_gives_the_keyboard_back` (the nav and a split
tab's panes) and `renaming_the_tab_leaves_the_tree_dark_and_focused` (the docs'
tree). `SHELBI_VISUAL_ONLY=rename` renders `rename-{shell,project}-{tab,menu}`,
`rename-header` and `rename-header-nav`.
