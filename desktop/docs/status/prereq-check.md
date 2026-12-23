# prereq-check: the startup requirements check

## The change

Shelbi depends on command-line tools it doesn't ship: `git`, `gh`, a coding
agent (`claude` or `codex`, either one) and, on macOS, `brew`. A missing one
used to surface much later, as a failed workspace, PR or agent launch. Now
every launch of either client checks them first and, when one is missing,
says so with the exact command to install it.

One shared model, `shelbi_app::prereqs`, holds the tools, the copy, the row
order, the checks and the skip confirmation's list; the desktop
(`views/prereqs.rs`) and the TUI (`shelbi_tui::prereqs`) only render it.

```
 ● ● ●
                  A few tools are missing
   Open the Terminal app, run the commands below, then check again.
 ┌──────────────────────────────────────────────────────────┐ ▐
 │ ✓ Git                              2.39.5 · /usr/bin/git │ ▐
 └──────────────────────────────────────────────────────────┘ ▐
 ┌──────────────────────────────────────────────────────────┐
 │ ✕ GitHub CLI                                             │
 │   Not found on your PATH. Install it with Homebrew, then │
 │   check again.                                           │
 │   ┌────────────────────────────────────────────┬────────┐│
 │   │ brew install gh                            │ ⧉ Copy ││
 │   └────────────────────────────────────────────┴────────┘│
 │   Already installed somewhere else?  [Browse…]           │
 ░░░░░░░░░░░░░░░░░░ fade to background ░░░░░░░░░░░░░░░░░░░░
                                 [Skip for now] [Check again]
```

## What's required

| Tool | Required |
|---|---|
| Coding agent | always |
| Git | when an opened project uses it (anything but `git.host: none`); always on Windows, where Git for Windows provides the shell |
| GitHub CLI | when an opened project's code or issues are on GitHub |
| POSIX shell | always (Windows only) |
| Homebrew | while the agent, or a GitHub CLI a project needs, is missing: it installs them |

`prereqs::Needs` is what the opened projects use. A missing tool that isn't
required has a hollow circle and "Optional", says who would need it, and never
holds anything up: it isn't counted in the heading or listed in the skip
confirmation. A required one names the project: “web” is on GitHub.

Setting up a project asks too, on the Folder step: "Initialize Git here"
without Git says how to install it, or to go on without Git, and a folder that
already is a repository can't be added until Git is there (its branch and
remote couldn't be read).

Without the Command Line Tools, a Mac's `/usr/bin/git` only opens Apple's
installer dialog. `shelbi_core::platform::git_is_stub` keeps looking at a
folder from setting it off.

## Where a tool is looked for

A binary the user located (`config.yaml`'s `tools:` block) first, then the
login shell's `PATH` (`$SHELL -l -i -c env`, the capture the daemon and the
desktop's bootstrap already use), then the process's own. A Finder-launched
app's `PATH` lacks `/opt/homebrew/bin` and `~/.local/bin`; its login shell's
doesn't. On macOS `/usr/bin/git` only counts once Apple's Command Line Tools
are installed (`xcode-select -p`), and is never run before that: the stub
opens the installer's dialog.

A found row shows `<version> · <path>` (`<bin> --version`'s first
version-looking token, the home folder as `~`), or the path alone when
`--version` fails.

## When it shows

- **Desktop, first launch** (no window to restore): the wizard window opens
  on "Checking your tools", rows completing one by one with the Spinner on
  the one in flight. All found: it becomes the CLI setup by itself (no
  stop). Something missing: the Missing screen; Continue (once Check again
  or Locate finds everything) or Skip anyway goes on to the CLI setup.
- **Desktop, every other launch**: the windows open as usual, and the tools
  are checked off the UI thread, existence only (nothing is run). Only a
  missing tool opens the requirements window, in front; Continue or Skip
  anyway closes it. A launch with everything installed is not slowed.
- **TUI** (`shelbi` with no subcommand, in a terminal): a check of the
  terminal's own `PATH`, existence only, before anything else. All found:
  nothing is drawn. Otherwise the full-screen requirements step runs the
  full check (the login `PATH` too) and goes on by itself if that finds
  everything; Esc leaves `shelbi`.

- **Opening a project** (either client, a switch included): the same quiet
  check with what that project uses. The desktop has one requirements window; a
  second project that needs more adds to it. The TUI shows the screen over the
  shell, where Esc closes it.

Skipping (or closing the window) lasts until the next start, so opening another
project doesn't ask for the same tool again.

## Rows

Git, GitHub CLI, Coding agent, Homebrew; with Git or Homebrew missing,
dependency order instead (Git, Homebrew, GitHub CLI, Coding agent: Homebrew
needs the Command Line Tools and installs the rest). Missing optional tools go
last. Linux has no Homebrew
row, shows "install with your package manager" for Git, GitHub's install
guide for `gh`, and `npm install -g` for the agents.

## Where to run the commands

The line under the heading says it once, so no row repeats it
(`prereqs::missing_body`, by client and platform):

| Client | macOS | Linux |
|---|---|---|
| Desktop | Open the Terminal app, run the commands below, then check again. | Install them from a terminal as shown below, then check again. |
| TUI | Run the commands below in another terminal, then check again. | Install them from another terminal as shown below, then check again. |

Only the Mac app names the Terminal app; the TUI's user is in a terminal
Shelbi is using, and a Linux desktop's terminal has no one name. Linux reads
"as shown below" because its Git row names a package manager and its GitHub
CLI row a guide, not a command. One missing tool reads "it" and "the
command".

## Locate

Every missing row's **Browse…** (desktop: a Default-style button, the path
field with its own Browse…, a native open panel; TUI: `b`, a path field,
Return) checks the path: an executable file whose
`--version` succeeds. A good one shows "<bin> version X" in green, counts as
found, and is saved to `config.yaml`:

```yaml
tools:
  gh: /Users/me/.local/bin/gh
```

The located binaries' directories also join the end of every login
environment Shelbi builds (`shelbi_core::login_env::set_path_extension`,
installed from both binaries' `main`): the daemon's own environment, every
session's, tool detection's. So `git`, `gh`, `claude` and `codex` run by
name resolve to the located binary.

## Not done

- A tool located while the daemon runs reaches new sessions at once, but the
  daemon's own process environment (applied once at its start) only after
  the daemon restarts.
- The TUI process's own `git`/`gh` calls use the terminal's `PATH`, not the
  extension; a terminal launch has the tools there anyway (the check passed
  on that `PATH`, or the user located a tool the terminal can't see, in
  which case those in-process calls still miss it).
- A located binary whose file name isn't the tool's (`gh-2.62`) is counted
  by the check, but name-based spawns won't find it through `PATH`.

## Verify

- `cargo test -p shelbi-app prereqs`, `cargo test -p shelbi-tui prereqs`,
  `cargo test -p shelbi-state tool_paths`, and from `desktop/`,
  `cargo test prereqs`.
- `SHELBI_VISUAL_ONLY=prereqs shelbi-desktop --visual-figma <dir>` renders
  the ten frames (`prereq-checking`, `-missing`, `-fresh-mac`, `-locate`,
  `-ready`, `-skip`, `-no-agent`, `-optional`, `-no-git`, `-no-gh`) in both themes.
- TUI by hand, in a sandbox: `env -i HOME=$HOME TERM=xterm-256color
  SHELL=/bin/sh PATH=/usr/bin:/bin SHELBI_HOME=<tmp> shelbi`.
