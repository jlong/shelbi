# shell-app-titles: a shell is titled by the program in front of it

## What landed

```
 ● Shelbi │  Vim │ +            the tab: the focused pane's program
┌──────────────────┬──────────────────┐
│  Vim         ⋮  │  Git         ⋮  │   each pane: its own
```

| | Pane header | Shell tab |
| --- | --- | --- |
| At the prompt | terminal icon, Shell | terminal icon, `zsh` or `zsh · alpha` |
| A program in the table (`vim`) | its mark, Vim | the same |
| One with no mark (`ls`, `MyTool`) | terminal icon, its own name | the same |
| A tab the user named | as above | the program's mark, the user's name |
| The focused pane is an editor, runner or agent | as before | terminal icon, that pane's name |

The window's title follows the shell tab it shows, and VoiceOver's name for a
shell pane says the program. Project tabs, and the headers of panes that don't
run a shell, are as they were.

## How it works

- **The session finds it** (`shelbi-session`'s `foreground.rs`), on the machine
  the shell runs on: `tcgetpgrp` on the PTY master, the lookup the live `cwd`
  uses, then the group leader's `argv[0]` and executable. A pipeline whose
  leader is gone (`ls | less`) is named by the oldest process left in its group.
- **It is pushed**: capability `event-foreground`, ext frame `0x8f`, on attach
  and on every change, and again after a client that fell behind is caught up.
  It passes through the relay unchanged. A session from before it sends nothing,
  and its shell keeps the normal title.
- The session looks every 100 ms, and only while a client that wants to know
  is attached. A program is reported at the second look in a row that sees it,
  so a prompt's own `git status` never flashes; the shell being back is
  reported at the first. A command gone within 100 to 200 ms isn't shown. Only
  that thread looks: reading another process can block, and nothing waits for it.
- **The name and the mark** come from one table, `shelbi_app::panes::program`:
  by the name a program was run as, then by its executable's (`vi`, where that
  is Vim), either without its version (`python3.12`). A program not in it shows
  its own name as it is spelled.
- **The marks** are glyphs of the bundled Symbols Nerd Font Mono v3.4.0. Their
  outlines are cut from the bundled file and served as SVGs
  (`elements/pane_icon.rs`), each centered on its own ink. They can't be drawn as
  text: gpui loads no font without an `m`, and a font of symbols has none, so
  naming the family draws `?` boxes. The terminal can use it only as a fallback.
- Whether the user named a shell tab is now saved with it
  (`SavedShellTab::named`). A file from before doesn't say: a label that isn't a
  shell's name is taken as theirs.

## Limits

- A script is named by its interpreter when that is what its process is: `npm`
  is Node.js.
- A program that replaces the shell (`exec vim`) is the session's own process,
  so the shell's title stays.
- A program `ssh` runs on the other side shows as `ssh`.
- Windows has no foreground process group in a ConPTY: the normal titles stay.

## Checks

`foreground.rs` and `procinfo.rs` (naming and the two looks), `protocol_e2e.rs`
(a real shell, a pipeline, a late client, an old client), `relay_e2e.rs` (through
the relay), `program.rs` (the table), `pane_icon.rs` (each glyph against the
bundled font, and its drawing), and `app_shell_tab_tests.rs` (header, tab, focus, renames,
relaunch). By eye: `SHELBI_VISUAL_ONLY=shell-program` with `--visual-figma`, and
`program-marks.png` from `SHELBI_VISUAL_ONLY=tab-icons` with `--visual-views`.
