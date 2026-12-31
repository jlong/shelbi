# remote-shells: shells on the window's machine

In a window on a remote, every shell opens on that remote. For a shell on this
Mac, the window switches to this Mac.

## What landed

- **Open Shell** on a remote's New tab, reading `Open Shell (on mac2)`, and the
  palette's three Open shell commands. Each opens the far user's own login
  shell: in their home, the project's folder there, or the workspace's worktree
  there.
- A remote shell tab is a shell tab: the same label, icon, rename, close, exit,
  keys, splits and restore. Like a local one it is never dragged, here or to
  another window.
- Splits of a remote tab start in the focused pane's folder. A split from the
  main pane while it shows a workspace starts in that workspace's worktree; it
  used to start in the project's checkout.

## Decisions

- **The far side says where.** The relay's `pane` service answers a new `Place`
  request (home, project, workspace, or the first of some folders that exists)
  with the folder and the tab's label, from its own config and `$SHELL`. The
  request is additive, so the relay protocol keeps its version. A Shelbi without
  it is told apart by its answer: "Shelbi on X is too old to open shells: update
  it there.", and no tab is left.
- **A tab opens at once and waits.** `ShellTab` holds its machine and, until that
  machine is up, what it waits for (`Waiting::Open` or `Waiting::Restore`). It
  has no panes meanwhile, and the window's machine screen shows. A new shell that
  fails for any other reason closes its tab with one toast; one opened from the
  New tab gives it its place back.
- **Panes belong to a link.** Disconnect lets a host's link go, and the next
  connect has another. Shell tabs go back to waiting; a project tab's hidden
  panes are released (they come back from `panes.json`). Before, panes kept the
  old link.
- **Closing out of reach.** A far session that can't be ended is written to
  `desktop-far-ends.json` under this Mac's Shelbi home, a toast says it's still
  running, and it ends on the next connect, in this run or a later one.
  Restoring a tab takes its panes off that list.
- **Quitting with Restore Previous Session off** writes the far sessions down
  first, then waits at most a second for them to end.
- **Saved state.** Remote shell tabs are in a new `far_shell_tabs`;
  `shell_tabs` keeps this Mac's only. An older build ignores the new field, so it
  never opens a remote's shell here, but it drops the field on its next save.
  Earlier builds saved a shell opened in a remote window with that machine's
  name, though it ran here: it loads as this Mac's.
- **A restored pane whose machine drops while it's looked for** is looked for
  again, not attached: a gone shell's pane closes, so guessing would be wrong.
- **A gone session is left out** (`remote-opens-what-is-open`): nothing starts in
  its place. It used to start a fresh shell in the same folder.
- **The remote's own shells** are listed and attached to as well. Closing such a
  tab ends its session there, as for any remote shell. Closing the window, or
  quitting with Restore Previous Session off, ends only the shells opened from
  this app.

## Where it lives

- `src/app_far_shells.rs`: opening, waking, restoring, letting go and ending.
- `src/panes/far_ends.rs`: the list of what is left to end.
- `src/panes/remote.rs`: a far tab's panes, their folders and files.
- `crates/shelbi-app/src/panes/remote.rs`: `Place`, and the far side's answer.

## Checks

`app_far_shell_tests.rs` has a test per case in the issue, over the in-process
relay with real sessions. `crates/shelbi-cli/tests/relay_panes.rs` runs the same
path through a real `shelbi relay` in CI. `app_real_host_shell_tests.rs`
(ignored) runs the whole window over the app's own ssh connector: it was run
here against a sandboxed far Shelbi behind a stand-in `ssh`, not against another
computer. `SHELBI_VISUAL_ONLY=remote-shell` renders `remote-shell-new-tab`,
`remote-shell-tab` and `remote-shell-split`.
