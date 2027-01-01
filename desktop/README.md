# Shelbi desktop

The native desktop client for Shelbi, on macOS, on Linux (Omarchy and
other Wayland desktops) and on Windows, built with [gpui](https://www.gpui.rs/).
It is a sibling of the TUI (`crates/shelbi-tui`) at feature parity: both
render over `shelbi-app` (navigation, the command registry, view models,
background refresh) and talk to the same daemon and sessions. The plan is
"Desktop App (gpui)" (`Plans/desktop-app-gpui.md` in the Shelbi ContextStore).

Status: feature parity with the TUI. Every command in the shared registry
runs in both clients (`docs/parity.md` records the walk), every view renders
natively, and no not-implemented path is left. On launch the app finds the
`shelbi` CLI (installing it on a Mac that has none), starts the daemon, and
checks versions. The windows that were open when it last ran come back with
their projects and shells, after Quit Shelbi or a restart too; with none to
bring back and no daemon running it opens the launch window (the projects on
this Mac, the recent remote sessions, Add project and Connect to remote). A window shows one
project at a time, with a tab across its top for each open project (⌘1 to
⌘9 pick them, the `+` tab opens another, a tab's `×` closes its project),
and switches projects in place (File ▸ New Window, ⌘⇧N, opens another),
with the sidebar (its rows on ⌃1 to ⌃9), the Orchestrator chat, the Issues board and task
detail, Activity, Machines, the Workspace view (an agent, local or
remote, and a shell in a pane beside it), and the Review view; the command palette and the
overlays (error log, load for review, reject, Zen intro); the Add Project
wizard (what a first launch with no project opens, after its tools and CLI
checks); the startup requirements check (git, gh, a coding agent, brew),
which shows only when a tool that's needed is missing (git and gh are, once
an opened project uses them);
native
menus and system notifications. `scripts/bundle.sh` packages it as a signed,
notarized `Shelbi.app`, shipped as the `shelbi-desktop` Homebrew cask; on
Linux it ships as the `shelbi-desktop-bin` AUR package. Each
piece's story is in its status doc (`docs/README.md` lists them).

## Install

- **macOS:** `brew install --cask shelbi-desktop` (it pulls in the `shelbi`
  formula), or the release's `Shelbi-<version>-arm64.zip`.
- **Linux (Arch, Omarchy), x86_64:** `yay -S shelbi-desktop-bin`. It depends
  on `shelbi-bin` of the same version, so the CLI comes with it. Shelbi then
  shows up in Walker and the Omarchy menu. Upgrade both with
  `yay -Syu shelbi-desktop-bin shelbi-bin`. `packaging/aur/README.md` at the
  repository root has the packages and how to build them by hand.

On Linux the app finds the CLI on the login shell's `PATH` first, so a
`shelbi` earlier on it (`~/bin`, `~/.cargo/bin`) wins over the package's
`/usr/bin/shelbi`. Settings ▸ General shows the one in use; set
`desktop.cli_path` in `~/.shelbi/config.yaml` to pin another.

## The CLI on macOS

The app is a client of the `shelbi` CLI. The cask depends on the formula,
so a Homebrew install has it. Without it (the app's zip on its own, a
removed formula), the first launch installs it: "Let's get Shelbi ready"
checks for the CLI and, when none is found, downloads the prebuilt CLI from
the GitHub release **matching the app's version** (`shelbi_Darwin_arm64.tar.gz`,
checked against that release's `checksums.txt`), installs `shelbi` and
`shelbi-sim` (which runs simulators) in `~/bin` and the system plugin under
`~/share/shelbi/plugins/`, starts the daemon through it, and only then shows
Ready and opens the Add Project wizard. No Homebrew, administrator rights, or Rust toolchain are needed, and
nothing is built from source. A CLI that is found but the wrong version, or a
`desktop.cli_path` that points nowhere, is reported, never installed over. A
failed install (offline, an unwritable folder, a checksum mismatch) leaves
whatever was there and offers Try Again. `SHELBI_DESKTOP_CLI_DOWNLOAD_URL`
points the download at another directory holding the archive and
`checksums.txt` (any URL curl takes, `file://` included), for testing.

The app runs its children with the CLI's folder on their `PATH`, so an
install in `~/bin` works at once; it never edits shell startup files. If your
shell's `PATH` lacks `~/bin`, Settings ▸ General says so under Shelbi CLI;
to run `shelbi` in a terminal, add `export PATH="$HOME/bin:$PATH"` to
`~/.zshrc` (or your shell's startup file).

## The diff view

With `diff_tool: builtin` (the default), View Diff in a review or a workspace is
Shelbi's own view (`src/views/diff_view/`, over `shelbi_app::diff`), not a pane
running an external tool. A workspace's follows the worktree live. Its keys are
Skim's, rebindable under `diff:` in `keys.yaml`, and `?` lists them as bound.
While it has the keyboard its `Ctrl-p` is the file palette (Ctrl+Space and ⌘K
still open the window's palette), `Ctrl-g` opens the file at the line in your
editor, and Esc with nothing to let go of goes back to the panel. Clicking the
file list gives it the keyboard: `j` / `k` step through files and `Space` marks
one viewed. `docs/parity.md` has the decisions and known gaps.

## Settings

The app reads `~/.shelbi/config.yaml` (shared with the CLI and the TUI). The
settings view (⌘,) edits the `desktop:` block, and terminal settings apply to
open terminals at once. Its own sidebar stands in the app sidebar's place
while it is open, with three pages: General (theme, the CLI, notifications,
⌘1), Keybindings (`keys.yaml`, ⌘2) and Terminal (font, size, ANSI
colors with a live preview, the Option key, when the scrollbar shows, ⌘3). Back or Esc returns to
the view it was opened over. Keybindings lists every binding by context:
click a chord to rebind it (Esc cancels, Backspace removes it), and the
change is written to `keys.yaml` with its comments kept and applies to the
window at once.

```yaml
editor: code --wait                  # edit:* commands, "Open in editor", Cmd+click; then $EDITOR, then vim
desktop:
  theme: roadster                    # roadster, omarchy, or a palette id (tokyo-night, ...); unset: omarchy on Omarchy, else roadster
  appearance: auto                   # Roadster's mode: auto (follows the system), dark, light; the TUI has its own tui.theme / tui.appearance
  cli_path: ~/src/shelbi/target/debug/shelbi   # skip discovery (login PATH, Homebrew, ~/.cargo/bin, ~/bin) and the install
  terminal_font_family: Source Code Pro   # the default; bundled with the app
  terminal_font_size: 14             # points, 6 to 72 (Settings and ⌘+ / ⌘− step within 8 to 32)
  option_as_meta: false              # true, left, or right (Ghostty's shape)
  terminal_scrollbar: auto           # auto (System Settings' "Show scroll bars"), scrolling, or always
  terminal_colors:                   # only the ANSI colors you changed; the rest follow the theme
    red:
      regular: "#E04F52"             # ANSI 1
      bold: "#E69589"                # ANSI 9, the bright red
  window_opacity: 100                # percent, 30 to 100; below 100 the desktop shows through
  window_blur: 0                     # blur radius in points, 0 to 50, for what shows through
  contrast: 0                        # percent, 0 to 100; darker surfaces and brighter text (the reverse in light)
  app_icon: command-grille           # or retro: the Dock icon while running, and About's (the TUI's too)
  notifications:                     # every kind is on unless switched off
    workspace_blocked: true          # an agent waits for input or a permission
    review_ready: true               # a task reaches the review column
    orchestrator_waiting: true       # the orchestrator waits for an answer
```

| Key | Default | What it does |
|---|---|---|
| `theme` | `auto` | Color theme. `auto` follows the system appearance live (the TUI reads `auto` as dark). |
| `editor` | `$EDITOR`, then `vim` | The editor for `edit:*` commands, a task's "Open in editor", and Cmd+click on a path. A terminal editor opens in Terminal.app; a GUI editor directly. |
| `desktop.cli_path` | discovered | The `shelbi` the app runs. A leading `~/` is expanded. Settings ▸ General's Shelbi CLI field is read-only: it shows this override, or with none the `shelbi` the app found at launch (never written here). Browse sets the override and Reset removes it; either takes effect on the next launch. |
| `desktop.terminal_font_family` | Source Code Pro | Terminal font. Settings picks it from the bundled faces and the installed monospaced families; one that isn't installed falls back to Source Code Pro. |
| `desktop.terminal_font_size` | 14 | Terminal font size in points (6 to 72; Settings' stepper and ⌘+ / ⌘− step it by 1 within 8 to 32), on 18pt rows at the default. ⌘+ / ⌘− / ⌘0 write it too. |
| `desktop.option_as_meta` | `false` | Whether Option is Meta in terminals: `true`, `left`, or `right`. |
| `desktop.terminal_scrollbar` | `auto` | When the terminals' scrollbar shows. `auto` follows System Settings ▸ Appearance ▸ "Show scroll bars" (live, as it changes); `scrolling` shows it only while scrolling, for a second after, and with the pointer at the pane's right edge, fading in and out like macOS's overlay scroll bars; `always` shows it whenever there is scrollback. Settings ▸ Terminal's Show scrollbar (Automatic, When scrolling, Always) writes it and applies it to every terminal at once; `auto` isn't written. Any other value reads as `auto`. |
| `desktop.terminal_colors.<color>.regular` / `.bold` | the theme's | Terminal ANSI colors as `#rrggbb`, for `black`, `red`, `green`, `yellow`, `blue`, `magenta`, `cyan` and `white` (regular is ANSI 0 to 7, bold the bright 8 to 15). Settings writes only the colors that differ from the theme's (dark: the Sensible palette; light: its own set), applies them to open terminals at once, and Reset removes them all. A value that isn't a color is ignored. |
| `desktop.window_opacity` | 100 | How opaque the windows' backgrounds are, in percent (30 to 100; lower values clamp to 30, and a fraction like `0.85` reads as 85). Only the surfaces (the main area, the sidebar, terminal backgrounds) go see-through: text, icons, borders, controls, cell colors and overlays stay opaque. Settings ▸ Appearance's Window transparency slider writes it and applies it to every window as it moves. Reduce Transparency (System Settings ▸ Accessibility ▸ Display) keeps the windows opaque. |
| `desktop.window_blur` | 0 | How much a translucent window blurs what shows through it: the window server's background blur radius in points (0 to 50), as Ghostty's `background-blur`. No effect at 100% opacity. Settings ▸ Appearance's Background blur slider. |
| `desktop.contrast` | 0 | How far apart the UI's surfaces and their text sit, in percent (0 to 100; higher values clamp to 100, and a fraction like `0.5` reads as 50). Raising it darkens the backgrounds and brightens text, icons and borders in the dark theme, and lightens the backgrounds and darkens text, icons and borders in the light one; accent and status colors keep their hue. Terminal colors don't change. Settings ▸ Appearance's Contrast slider writes it (0 isn't written) and applies it to every window as it moves. See `docs/theme.md`, "Contrast". |
| `desktop.app_icon` | `command-grille` | The app's icon: `command-grille` (the bundle's own, layered) or `retro`. The running app shows it in the Dock from launch and the moment Settings ▸ Appearance's App icon tiles (each named in its tooltip) pick it (the pick is written, either one); About shows it, and so does the TUI's About. Finder, and the Dock before launch, show the bundle's Command Grille whatever it says. Any other value reads as unset. |
| `desktop.notifications.*` | all on | Which system notifications are posted (only from the bundled app; an unbundled `cargo run` has no bundle id). |
| `keys.yaml` | built in | Key bindings, shared with the TUI; the menus show them as key equivalents. Settings ▸ Keybindings edits it. |

Window state (frame, sidebar width, sidebar collapsed) is saved per window
slot in `~/.shelbi/desktop-windows.json`, with the project each window last
showed and whether it was open: a launch reopens the windows that were open.
Each frame is saved with the display it's on (by the display's UUID, which
survives reboots and reconnects), and a window reopens on that display while
it's attached, else on the primary display. It reopens at exactly its saved
frame when that fits the display's visible area (a window filling the screen
included, even under Stage Manager); a frame that no longer fits is shrunk
and moved onto it.
Another machine's tabs are what is open in that machine's own app, projects and
shells, in its order, each time this app connects to it. After that they are the
window's own until the next connect (`src/app_remote_match.rs`).
Where each project was left (view, sidebar selection and scroll, open review,
board filter) is in `~/.shelbi/projects/<project>/desktop-view.json`, so a
switch back lands there. (The old per-project `desktop-window.json` is read
once, by the first launch after the change.) Environment:
`SHELBI_PROJECT` (or a project argument) picks the first window's project, `RUST_LOG` the log level (default
`warn`), `SHELBI_DESKTOP_UPDATE_CHECK=0` turns the update check off, and
`SHELBI_DESKTOP_UPDATE_URL` points it at a fixture (see Update notice). Help ▸ Send
Feedback… (and the sidebar footer's megaphone) opens Contact Us, which
posts to the 32pixels.co feedback endpoint; it remembers the name and email
you gave in `~/.shelbi/feedback.json`, and
`SHELBI_FEEDBACK_URL` posts it somewhere else instead, for testing.

## Build and run

macOS on Apple silicon (macOS 15 or later), Linux under Wayland, or Windows
10 (1803) or later.

```sh
cd desktop
cargo run              # the most recently launched project
cargo run -- <project> # or a named one ($SHELBI_PROJECT works too)
```

`rust-toolchain.toml` pins the toolchain, so rustup installs it on first use.
Set `RUST_LOG` (default `warn`) to see more of the log on stderr (on
Windows, in `~\.shelbi\logs\desktop.log`).

### On Linux

The same commands build and run it on Linux under Wayland (the
`desktop-linux` port; `docs/gpui.md` has the backend notes). What differs
from the Mac sits behind `src/platform/os/` (`linux.rs`):

- The `shelbi` CLI comes from the `shelbi-bin` package, which
  `shelbi-desktop-bin` depends on: the app never downloads one. Discovery
  searches the login shell's `PATH`, then `~/.local/bin`, `/usr/bin`,
  `/usr/local/bin`, `~/.cargo/bin` and `~/bin`. A launcher (Walker) that
  starts the app without `SHELL` gets the user's shell from `/etc/passwd`,
  so the login-shell capture still runs. A missing CLI names `yay -S
  shelbi-bin`; the update notice names `yay -Syu shelbi-desktop-bin
  shelbi-bin`.
- Links, files and folders open with `xdg-open`; a terminal editor runs in
  the default terminal through `xdg-terminal-exec` (else `$TERMINAL -e`).
- Settings' Browse… is the XDG Desktop Portal's file chooser, starting in
  `/usr/bin`; Download Image… starts in the XDG download folder.
- Notifications go to the freedesktop notification daemon (mako on
  Omarchy) under the app name Shelbi; the clipboard is Wayland's.
- Reduce Motion and the terminals' overlay scroll bars follow the desktop's
  `enable-animations` and `overlay-scrolling` (the settings portal, else
  GTK's `settings.ini`).
- Relaunch re-runs the executable `/proc/self/exe` names, so an upgraded
  package's new binary starts.
- Windows report the Wayland app id `dev.shelbi.Desktop`, for Hyprland's
  window rules, the desktop entry and the hicolor icons
  (`packaging/linux/`). A translucent window is blurred by Hyprland's own
  `decoration:blur` (so Settings has no blur slider), and is opaque when the
  desktop asks for high contrast or the session isn't Wayland. The app icon
  picked in Settings goes into `~/.local/share/icons/hicolor`.
- File ▸ New Window is Ctrl+Shift+N. Dragging a tab off its bar opens it in
  a new window, which Hyprland tiles; a tab moves into another window with
  its tab menu's Move to Window (Wayland gives a drag no way to find another
  window).
- The Editor and Diff tool pickers list desktop apps (VS Code, Zed, Sublime,
  the JetBrains IDEs, Meld, Sublime Merge...) by their desktop entries, with
  their icons from the icon theme.
- On Omarchy, with `desktop.theme: omarchy` (the default there), the colors
  come from the active Omarchy theme, and the terminal font (whatever the
  theme) from Omarchy's monospace font, both followed live (`src/theme/omarchy.rs`; `docs/theme.md` has the mapping).
- Confirmations (Close Project, Close All Other Projects, Quit Shelbi) are
  the app's own dialog (`src/views/prompt.rs`), since Linux has no native
  alert: Return takes the first button, Esc Cancel.
- The tab bar starts at the window's edge (no traffic lights to make room
  for), and the copy says "this computer" where the Mac says "this Mac".
- Settings ▸ Terminal's font picker lists the installed monospaced families
  from fontconfig (`fc-list`). It has no Option key setting: Alt is always
  Meta.

#### Keys, clipboard and drops on Linux

Every app chord is **Ctrl+Shift+key** in every view, as in Alacritty,
Ghostty and Kitty: where the Mac has ⌘, Linux has Ctrl+Shift
(`crate::keys::platform_chord`). A terminal pane keeps every plain Ctrl key
(Ctrl+C, Ctrl+L, Ctrl+W, Ctrl+P, Ctrl+Space reach the program), and Super
stays with Hyprland: no app chord holds Super. The table is fixed in code
(`src/keys.rs`, `src/menus/tree.rs`, `src/elements/terminal/keys.rs`);
Settings ▸ Keybindings lists it read-only under App, and the `keys.yaml`
stub the app writes lists it as comments. Making it rebindable in
`keys.yaml` is a follow-up.

| | macOS | Linux |
|---|---|---|
| Command palette | ⌘K | Ctrl+Shift+K |
| Settings | ⌘, | Ctrl+Shift+, |
| New window | ⇧⌘N | Ctrl+Shift+N |
| Close window | ⌘W | Ctrl+Shift+W |
| Quit (agents keep running) | ⌘Q | Ctrl+Shift+Q |
| Sidebar | ⌃⌘S | Ctrl+Shift+S |
| Focus the pane on the left, else the sidebar, from a terminal | `keys.yaml`'s ⌃H | Ctrl+Shift+H |
| Orchestrator, Issues, Changelog | ⌘O ⌘I ⌘L | Ctrl+Shift+O, I, L |
| Project tabs | ⌘1 to ⌘9 | Ctrl+Shift+1 to 9 |
| Sidebar rows | ⌃1 to ⌃9 | Alt+1 to Alt+9 |
| Copy, paste, cut, select all | ⌘C ⌘V ⌘X ⌘A | Ctrl+Shift+C, V, X, A |
| Find in a terminal | ⌘F | Ctrl+Shift+F |
| Terminal font bigger, smaller, actual size | ⌘+ ⌘- ⌘0 | Ctrl+Shift+= - 0 |
| Delete the open issue | ⌘⌫ | Ctrl+Shift+Backspace |
| Submit a dialog | ⌘↵ | Ctrl+↵ (or Ctrl+Shift+↵) |

- **Text fields** follow GTK's keys as well: plain Ctrl+C, V, X, A, Z (and
  Ctrl+Shift+Z or Ctrl+Y to redo), Ctrl+B / I / E / K for formatting in the
  issue editor, Ctrl+←/→ and Ctrl+Backspace by word, Ctrl+Home/End to the
  ends. Ctrl+Shift+C, V, X, A work in them too, so the chord is the same as
  in a terminal.
- `keys.yaml`'s plain Ctrl chords (Ctrl+H and Ctrl+L focus, Ctrl+P and
  Ctrl+Space for the palette) work everywhere but a focused terminal, which
  keeps them; the Ctrl+Shift chords above stand in for them there.
- Alt is always Meta in a terminal (`option_as_meta` is macOS's).
  Ctrl+click opens a link (⌘-click on the Mac).
- Linux has no global menu bar. Every client action from the Mac's menus
  (Close Window, Copy, Bigger, Toggle Sidebar, Documentation ...) is in the
  command palette, beside the registry's commands, which it lists already.
  Hide, Hide Others, Show All, Minimize and Services are left out: those are
  Hyprland's.
- **Clipboard.** Ctrl+Shift+C / V copy and paste the Wayland clipboard. A
  finished selection is the primary selection too, and a middle click in a
  terminal pastes it. A clipboard holding an image and no text (a
  screenshot) pastes into a terminal as a file: the image is written under
  `$XDG_CACHE_HOME/shelbi-desktop/drops` and its path is pasted, as a
  dropped file's is (the Mac does the same, under its Caches folder).
- **Drops.** A file or image dragged from a file manager or a screenshot
  tool (a `text/uri-list` of `file://` URIs) pastes its paths into the
  terminal under the pointer. A drag that carries only image data or a web
  URL (an image out of a browser) is refused inside gpui's Wayland backend
  before the app sees it (`docs/gpui.md`); save it first, or copy it and
  paste.
- **Omarchy's Super+C / Super+V** send plain Ctrl+C / Ctrl+V to a window
  that isn't tagged a terminal, and Ctrl+C in a terminal pane interrupts
  its agent. Shelbi copies and pastes with Ctrl+Shift+C / V on Linux, so
  it needs to be tagged a terminal for them to send those instead.
  `scripts/install/desktop.sh` adds the rule to `~/.config/hypr/hyprland.lua`
  on Omarchy (once, after backing the file up) and reloads Hyprland. With
  another install (the AUR package), add it yourself to any file Hyprland
  loads; the window's class is `dev.shelbi.Desktop`:

  ```lua
  o.window("dev\\.shelbi\\.Desktop", { tag = "+terminal" })
  ```

`.github/workflows/desktop-linux-ci.yml` builds, lints and tests `desktop/`
on Linux for every pull request that touches it or the shared crates.

### On Windows

The same commands build and run it on Windows 10 version 1803 or later
(the MSVC toolchain, as the root README says for the CLI), for local
projects; SSH remotes from a Windows hub aren't supported yet, as in the
CLI. There are no Windows packages yet: build both from source. What
differs sits behind `src/platform/os/windows.rs` and a few
`#[cfg(windows)]` siblings of the Linux modules:

- The CLI is `shelbi.exe`, found on `PATH` (Windows has no login shell, so
  the app's own environment is the user's), then in
  `%USERPROFILE%\.cargo\bin` and `~\bin`. The app never downloads one: a
  missing or old CLI names `cargo install --locked --git
  https://github.com/jlong/shelbi shelbi` (`--force` to upgrade).
- Links, files and folders open through the shell's associations
  (`ShellExecuteW`); a file type with none (YAML, usually) opens in
  Notepad. A terminal editor runs through Git for Windows' `sh.exe` in a
  new console window, which closes when the editor exits.
- Settings' Browse… is the common Open dialog, starting in `C:\Program
  Files` and listing programs. The tool pickers show no app icons yet.
- Reduce Motion follows Settings ▸ Accessibility ▸ Visual effects ▸
  Animation effects; a contrast theme makes every window opaque. A
  translucent window is gpui's DWM transparency, with no blur slider (gpui
  has no radius to set on Windows); the terminals' scroll bars are classic,
  not overlay.
- Notifications carry the AppUserModelID `dev.shelbi.Desktop`. The taskbar
  icon is the executable's, and an unpackaged build has none, so Settings'
  app icon isn't applied yet.
- Settings ▸ Terminal's font picker lists the system's monospaced families
  (read by fontdb); drops and pasted images land in
  `%LOCALAPPDATA%\shelbi-desktop\drops`.
- Keys are Linux's: every app chord is Ctrl+Shift+key (the table above),
  with no menu bar; the confirmations are the app's own dialog.
- The app draws its own minimize, maximize and close buttons over the right
  end of the top row (`src/elements/window_controls.rs`), since the
  transparent title bar takes the system's away. They and the empty parts of
  the row are marked for the system's hit test, so Windows itself moves,
  snaps, maximizes and closes the window. Every top row keeps
  `WINDOW_CONTROLS_W` clear for them.
- The app is a GUI program, so it opens no console window and doesn't close
  with the terminal it was started from. It has no console for its children
  to share either, and Windows would open a window for each console program
  it starts (`git`, `shelbi`, `sh`), so the app and every crate it links
  start them with `shelbi_core::platform::command`, never `Command::new`
  (`src/source_gate.rs` checks). `scripts/check-windows-subsystem.sh`
  checks the built program, in CI and in the installer.
- The log, panics included, goes to `~\.shelbi\logs\desktop.log` instead of
  stderr; `2> file` still redirects it. `--version`, `--print-version` and
  usage errors print to the terminal the app was started from. PowerShell
  and cmd don't wait for a GUI program, so their prompt may come first;
  piped output arrives as usual.

`.github/workflows/desktop-windows-ci.yml` builds, lints and tests
`desktop/` on Windows for every pull request that touches it or the shared
crates.

## Its own workspace

`desktop/` is a **separate Cargo workspace**: it has its own `Cargo.lock` and
`rust-toolchain.toml`, and the root `Cargo.toml` lists it under `exclude`.
No root `--workspace` command sees this crate, and gpui's dependency tree can
never move the root lockfile or the CLI's Rust 1.88 floor. It depends on the
shared crates by path (`../crates/...`).

The package version is a literal (a version can't be inherited across
workspaces). Keep it equal to the root `[workspace.package] version`;
`scripts/release/check-version.sh` fails the release when they differ.

## Rules

- **gpui types stay in this crate.** `shelbi-app` and `shelbi-state` must
  never depend on gpui; `crates/shelbi-app/tests/no_ui_deps.rs` enforces it.
  If a shared crate needs something for the desktop, add a toolkit-free API
  there and adapt it here.
- **Every gpui version choice lives in `Cargo.toml` and `docs/gpui.md`**, so
  switching gpui channels is one commit.
- **Exhaustive command dispatch.** `src/commands.rs` matches every
  `shelbi_app::CommandKind` and `View` variant with no wildcard arm, so a new
  upstream variant fails to compile here until the desktop handles it (the
  TUI's effect match is wildcard-free too). Never add a `_ =>` arm, and never
  bring back a not-implemented path: a command lands in both clients at once.
- **Icons are [Heroicons](https://heroicons.com/)** (MIT, v2.2.0), vendored
  under `assets/icons/heroicons/` and served by `src/assets.rs`. Every icon
  is the outline drawing (`24/outline`) rendered at 20×20, the mini size:
  draw one with `assets::heroicon(icons::X)`; no view calls `svg()` or sizes
  an icon itself (a test guards it). Add an icon by copying its SVG from
  `optimized/24/outline/` at that tag, then adding a row to the `heroicons!`
  list in `src/assets.rs`. Don't use gpui-kit's bundled icon catalog in
  Shelbi's own UI.
- **Views read a project through its source.** A window owns a
  `shelbi_app::source::ProjectHandle`: the `ProjectKey` it shows (a name and
  where it lives), the `ProjectSource` every view asks for its reads, and the
  `ProjectLink` for mutations, session ops, subscriptions and the session
  connector. No view, feed or window code calls a `shelbi_state` or
  `shelbi_orchestrator` reader for the project directly, so a window for a
  project on another machine can draw the same views; `src/source_gate.rs`
  fails the tests on one that does. What stays the viewer's own (the user
  config, window state, recent remotes, updates, feedback, bootstrap) is read
  here as before. For a project on another machine the source is
  `source::remote::RemoteSource` (each read a round trip to the far
  `shelbi relay`) and the link `ProjectLink::remote`; its feed polls more
  slowly (`FeedTiming::remote`) and has no local orchestrator-title probe.
  Nothing opens such a window yet.
- **Colors come from `src/theme.rs`**, the shared tokens of
  `shelbi_app::theme` (one named set, dark and light, also used by the TUI)
  as gpui colors. Views read them with `cx.global::<Theme>()`. No color
  literals in views; a missing color is a new token in `shelbi_app::theme`.

## Parity with the TUI

Both clients run the same commands over the same models; the plan's
"Keeping parity honest" is four checks, all part of `cargo test`:

| Check | Where | Runs in |
|---|---|---|
| Exhaustive matches, no wildcard arm | `src/commands.rs` (`dispatch_command`, `sends_to_daemon`, `dispatch_view`), `src/menus/tree.rs` (`place`); the TUI's `dispatch_effect` in `crates/shelbi-tui/src/shell/mod.rs` | the compiler |
| Headless scenario tests, one per command: the `Effect` and the model change | `crates/shelbi-app/tests/command_scenarios.rs` | root `cargo test` |
| Smoke test per front end: every registry command through its real UI path | desktop: `src/app_smoke.rs` (palette Enter and the menu item, gpui test context); TUI: `every_registry_command_runs_from_the_palette` in `crates/shelbi-tui/src/shell/mod.rs` (`TestBackend`) | each workspace's `cargo test` |
| View-model field checklist | `docs/parity.md`, guarded by `crates/shelbi-app/tests/parity_doc.rs` | root `cargo test` |

Adding a command means: a `CommandKind` variant and its effect in
`shelbi-app`, a scenario in `command_scenarios.rs` (the file won't compile
without one), and an arm in both clients (neither will either). Adding a
view-model field means a row in `docs/parity.md` naming where each client
shows it. Platform differences are allowed where the platform differs (drag
and drop, native menus, system notifications are desktop-only); the commands
under them are shared. `docs/parity.md` lists the ones that exist.

## Architecture map

```
desktop/
  Cargo.toml           the workspace + the shelbi-desktop package; gpui pins
  Cargo.lock           this workspace's own lockfile (committed)
  rust-toolchain.toml  the exact Rust version
  build.rs             embeds macos/Info.plist so `cargo run` is "Shelbi" in the menu bar
  macos/Info.plist     the unbundled binary's name (no CFBundleIdentifier: see the file)
  macos/Shelbi.app.plist  the .app bundle's Info.plist (bundle.sh fills in the version)
  scripts/bundle.sh    build, bundle, sign, notarize, staple, zip, sha256 (see Packaging)
  scripts/linux-archive.sh  the Linux release archive the AUR package installs from (see Packaging)
  packaging/linux/     the desktop entry and hicolor icons a Linux package installs
  scripts/app-icon.sh  compile the layered app icon and regenerate every picture cut from the icons (Xcode 26)
  assets/icon/         the app icons: Command Grille's layered source and compile, Retro's master, their renditions (see its README)
  assets/icons/        vendored Heroicons + their LICENSE
  assets/fonts/        Geist (UI), Source Code Pro (terminal) and Geist Mono (terminal fallback), OFL; Symbols Nerd Font Mono (terminal icons, and the marks of the programs shell panes and tabs name); with licenses
  docs/gpui.md         the gpui channel: what is pinned, why, breakage log, build numbers
  docs/README.md       the status index: every subtask's status doc
  docs/parity.md       the TUI parity record: view-model fields, the command walk
  docs/status/         one <task-id>.md per subtask
  src/main.rs          gpui App, the app-wide globals, the launch window
  src/menus/           the menu bar: tree.rs builds it as data from the CommandModel + keymaps
                       (pure, tested); mod.rs converts it to gpui menus and owns their actions
  src/notify.rs        system notifications: transitions to notices, when to post or suppress (pure)
  src/app.rs           a window's root view: sidebar | main area, routing through
                       ClientState; the open windows and their slots (Shell); switching
                       a window's project in place
  src/app_smoke.rs     the smoke test: every registry command via the palette and the menus
  src/app_window_tests.rs  the window model: switch in place, A→B→A, New Window, notices, quit, launch
  src/keys.rs          gpui keystrokes to shelbi_state::keymap KeyChords (so keys.yaml applies)
  src/refresh.rs       the refresh pipeline: a project's feed (its source's sidebar read,
                       its link's change subscription, polling fallback) and the
                       control-socket watcher
  src/feeds.rs         one feed per project (by ProjectKey), shared by the windows that show it
  src/projects.rs      the project catalog (+ skeleton prefetch) and opening a project
  src/window_state.rs  window slots (frame, sidebar), the launch plan, per-project view state, by ProjectKey
  src/source_gate.rs   the test that keeps views reading through the window's ProjectSource
  src/commands.rs      exhaustive dispatch over CommandKind and View
  src/theme.rs         shelbi_app::theme tokens as gpui colors; theme: setting, live system appearance
  src/assets.rs        the asset source (Heroicons, then gpui-kit's assets)
  src/platform/        bootstrap: login env, CLI discovery, the CLI install (install.rs), daemon start,
                       version check, relaunch; --print-version (print_version.rs), the daily release check (update.rs);
                       os/ is the per-OS interface (macos.rs, linux.rs): install dirs, package commands, openers
  src/views/           bootstrap screens, sidebar, chat, issues, activity, machines, workspace, review, palette
  src/elements/        custom elements, chiefly the terminal (elements/terminal/)
  src/drops/           image and file-promise drops onto a terminal (AppKit hooks on gpui's window)
  src/spike.rs         `--spike <session>`: one terminal element on one session
  src/visual_check.rs  `--visual-check <dir>` (feature `visual-check`): offscreen render + input checks
  src/visual_fixtures.rs `--visual-figma-fixtures <root>` (feature `visual-check`): the Figma fixture project, any OS
  src/bench/           `--bench-term` (feature `bench`): the terminal performance bench and its helpers
  src/bench_push.rs    `--bench-push` (feature `visual-check`): frame timing of the column push
  src/bench_slide.rs   `--bench-slide` (feature `visual-check`): frame timing of the focus card's slide between two busy terminals
  src/bench_docs.rs    `--bench-docs` (feature `visual-check`): frame timing of the document editor on short and long documents
```

Which subtask fills what:

| Module | Subtask |
|---|---|
| `elements/` terminal element, gpui channel decision | `dt-spike-terminal`, `dt-terminal-complete`, then `dt-terminal-perf-multiclient` |
| `theme.rs` light theme, shared token names | `dt-theme-tokens` |
| `platform/` | `dt-platform-bootstrap` |
| `views/` sidebar, project switching, refresh pipeline, settings | `dt-shell-sidebar` |
| `views/` chat | `dt-chat-view` |
| `views/` issues board and task detail | `dt-issues-board`, `dt-board-dnd` |
| `views/` activity and machines | `dt-activity-machines` |
| `views/` palette and overlays | `dt-palette-overlays` |
| `views/` workspace | `dt-workspace-view` |
| `views/` review | `dt-review-view` |
| native menus, notifications | `dt-menus-notifications` |
| startup requirements check (`views/prereqs.rs` over `shelbi_app::prereqs`) | `prereq-check` |
| first-launch CLI install (`platform/install.rs`) and its screens (`views/cli_setup.rs`) | `dt-wizard-cli-setup` |
| bundle, signing, cask, update notice (`platform/update.rs`, `views/update.rs`) | `dt-packaging` |
| smoke tests (`app_smoke.rs`), `docs/parity.md`, docs | `dt-parity-audit` |

## The terminal element

`src/elements/terminal/` is every session the app shows (the chat, a
workspace's agent, a review's editor and diff). What it does, with the
TUI's rules where the TUI has the feature (the shared code is
`shelbi-term`):

| | |
|---|---|
| Scroll | The wheel, Shift+wheel (always Shelbi's), Shift+PageUp/PageDown/Home/End, and the scrollbar. New output doesn't move a scrolled-up view; "N lines below" jumps back. On the alternate screen (`less`, `man`) the wheel sends arrow keys. The scrollbar is an overlay against the pane's right edge (over the text's padding, never over the text): hidden at rest, it fades in while the terminal scrolls or the pointer is at the edge and out a second later, unless `terminal_scrollbar` (or the system's "Show scroll bars: Always") keeps it shown. Reduce Motion makes the fades instant. |
| Select | Drag (cells), double-click (a word), triple-click (a line), Alt+drag (a block). Shift keeps a gesture Shelbi's while a program reports the mouse. Dragging past the top or bottom edge scrolls. A finished selection is copied; Cmd+C copies too. Works on both screens; it follows its text as output scrolls and goes away when that text changes. |
| Paste | Cmd+V, bracketed when the program asked. |
| Find | Cmd+F: search as you type (smart case), Enter / Shift+Enter (or Cmd+G / Cmd+Shift+G) for older / newer matches, Escape to close. |
| Links | Hold Cmd to underline a URL or a `path[:line[:col]]` under the pointer; Cmd+click opens a URL in the browser and a file in your editor at that line (the `editor` setting, then `$EDITOR`, then `vim`; terminal editors open in Terminal.app). Relative paths resolve against the session's working directory. |
| Keys | The TUI's encoder (kitty protocol, DECCKM). Option types characters and dead keys unless `option_as_meta` says otherwise; Option with Enter, arrows, Backspace, or Delete is always Meta. IME composition draws at the cursor. |
| Mouse | Clicks, drags (`?1002`), and motion (`?1003`) reach a program that asks for them, SGR or X10 encoded. Alt hands a drag to a reporting program. |
| Fonts | `terminal_font_family` / `terminal_font_size`, live. View ▸ Bigger (⌘+ or ⌘=), Smaller (⌘−) and Actual Size (⌘0) step every terminal's size by a point within 8 to 32 and save it to `terminal_font_size` (Actual Size clears it); the chords never reach the program in the pane. Source Code Pro (the default, 14 on 18), Geist Mono and Symbols Nerd Font Mono are bundled; a glyph the font lacks falls back to Source Code Pro, then Geist Mono, then the Nerd symbols, then Menlo, then the system (CJK, emoji). |

### Accessibility

Scope for this release: **every part of the app is keyboard-operable** (the
sidebar, the palette, every overlay, the board's cards and dialogs, the
Review and Workspace panels, the menus with their key equivalents), and **the
terminal is readable by VoiceOver**. The native views other than the
terminal (sidebar rows, board cards, panels) don't publish AccessKit nodes
of their own yet, so VoiceOver reads the menu bar and the terminal but not
those; that is the next accessibility step.

The terminal publishes its screen through gpui's AccessKit integration while
an assistive technology (VoiceOver) is running:

- **Supported:** the pane is a focusable `Terminal` node named after the
  session; its children are the visible rows as text runs (wide characters
  once, trailing blanks trimmed), and the cursor is the node's text
  selection, so VoiceOver reads the screen, navigates it by line, word, and
  character, and reports the cursor position. The tree follows scrolling
  and output on the next frame.
- **Not supported yet:** scrollback beyond the visible rows (scroll to bring
  history on screen first), announcing new output as it arrives (no live
  region, which would make a busy agent unusable to listen to), text
  attributes (color, bold), and the selection or search matches as
  accessible state. The find bar, the scrollbar, and the "lines below"
  button are mouse/keyboard controls without accessible actions of their
  own. AccessKit costs nothing while no assistive technology is connected.

### By hand

```sh
cd desktop
shelbi session new --name spike/sh -- zsh -l     # or `-- claude`
cargo run -- --spike spike/sh                    # one window, one terminal element
RUST_LOG=shelbi_desktop=debug cargo run -- --spike spike/sh   # + frame stats every 2s while painting
# The offscreen modes are macOS-only (gpui's VisualTestAppContext); see docs/gpui.md.
cargo run --features visual-check -- --visual-check /tmp/vc   # offscreen: frames + input checks, no screen needed
cargo run --features visual-check -- --visual-workspace /tmp/vw   # offscreen: the Workspace view's states, fake sessions
```

### Pixel QA against the Figma mockups

The redesign's target is John's Figma file; its 1x frame exports (and the
frame list, tokens and decisions) live in
`~/.shelbi/projects/shelbi/design-refs/desktop-figma/`. Two tools compare the
app against them:

```sh
cd desktop
cargo run --features visual-check -- --visual-figma /tmp/vf   # 20 frames: 10 screens x 2 themes
scripts/figma-diff.sh /tmp/vf                                 # diff each against its reference
```

`--visual-figma <dir>` renders every mockup screen through the real window
shell (`ShelbiWindow`) at 1440x1024, offscreen, with no screen, daemon or user
state: a sandboxed `SHELBI_HOME` under `/tmp` (hub and control socket variables
unset), fake sessions and a fake daemon. The fixtures carry the mockups' own
content: "My project", the sidebar's reviews and workspaces, the board's
cards and counts, the Activity events (the clock pinned to 2026-10-17 15:00
local, so relative times and day groups read as drawn), the Machines rows
(the `gpu` SSH box answers reachable without a probe), and the terminal
transcripts with their SGR colors (redrawn at the pane's size, so footers sit
on the last rows). Frames are named as the references are,
`<screen>-<theme>.png` for orchestrator, issues, issue-detail, activity,
review, workspace, workspace-idle, machines, settings-general,
settings-keybindings, settings-terminal and command-palette;
`SHELBI_VISUAL_THEME=dark|light` renders one theme. The hidden window draws
at the main display's backing scale; a 2x frame is downsampled, so the saved
frames are always 1x and line up with the references pixel for pixel. For
close inspection pass `--2x` (`--visual-figma /tmp/vf2 --2x`): each window
then opens on the first Retina display (visible there while it renders, above
other windows, without taking focus) and the native 2880x2048 frame is kept.
With no Retina display attached (a closed laptop on external monitors) it says
so and the frames come at 1x. Export the Figma frames at 2x from Figma's
export panel into a directory to pass as the diff's ref-dir (the Figma MCP's
`get_screenshot` stops at a frame's own 1x size).

The run never starts a daemon (every on-demand start in the process is
refused) and leaves nothing running: however it ends (done, a failed check, a
panic, Ctrl-C), it stops any daemon its sandbox's own `shelbi.pid` records and
removes the sandbox (`src/visual_sandbox.rs`; `--visual-views` shares it). It
prints `sandbox: <dir>` per theme; `scripts/visual-leak-check.sh -- <args>`
runs it and fails if a process still carries that `SHELBI_HOME` afterwards
(`--interrupt <secs>` sends Ctrl-C's SIGINT, `--panic-at <screen>` panics
mid-run).

`scripts/figma-diff.sh <render-dir> [ref-dir]` (ImageMagick 7; ref-dir
defaults to the folder above) writes `<screen>-<theme>-side.png` (reference
left, render right), `-heat.png` (the per-pixel difference, red to yellow,
over the dimmed reference) and `-overlay.png` (50/50 blend) into
`<render-dir>/diff/`, and prints a table, also saved as `diff/report.txt`: the
share of pixels differing by more than `FUZZ`% (default 10) and the bounding
boxes of the largest regions of differing pixels (merged across `GROW` px,
default 6). The references' rounded window corners sit on Figma's canvas and
are masked out (`CORNER`, default 28 px). A render of another size is scaled to
the reference's first. A region as large as the frame means the background
itself differs.

The real window, once (`dt-figma-qa-final`):

```sh
scripts/bundle.sh                                     # Shelbi.app (ad-hoc signed without the Developer ID)
scripts/figma-window-walk.sh --offscreen /tmp/vf      # ~3 min; needs an unlocked screen
```

`scripts/figma-window-walk.sh` launches the bundled app in a real 1440x1024
window over the same mockup content (`--visual-figma-fixtures <root>` writes
it into a sandboxed Shelbi root under `/tmp`; hub and control socket
variables unset; `claude` and `codex` are a fake agent there), walks every
screen in Auto, then Dark, then Light (switched live with Settings' theme
segments), captures each window with `screencapture -l`, checks the font
picker and ⌘= / ⌘0 against the saved settings, and diffs the captures against
the references (and against `--visual-figma`'s frames with `--offscreen`).
It needs Screen Recording and Accessibility for the terminal, and it takes
the keyboard and pointer for a few minutes. Output and options: the script's
header.

### Performance and concurrent clients

`dt-terminal-perf-multiclient` (numbers in `docs/status/dt-terminal-perf-multiclient.md`):

```sh
scripts/bench-term.sh                  # the bench: a real window, sandboxed sessions, ~2 min
scripts/bench-term.sh --input yes --source direct --skip-many   # one case
scripts/multiclient-check.sh           # app + TUI + shelbi attach on one session, typing in turn
scripts/idle-cpu.sh                    # the full app's idle CPU with one attached session
```

The column push (`dt-instant-panel-push`, numbers in
`docs/status/dt-instant-panel-push.md`): input to the first moving frame, and
each frame's time through the push, opening and leaving a review and a
workspace over fake daemons:

```sh
cargo run --release --features visual-check -- --bench-push              # a real window, the display's frames
cargo run --release --features visual-check -- --bench-push --offscreen  # no display needed (a locked screen)
```

The document editor (`long-docs-slow`): a frame with nothing changed, a scroll
step, and a keystroke at the top, the middle and the end, in documents of about
100, 1,800 and 5,000 lines with tables, code and images. Each row has the
frame's time, the editor's layout, prepaint and paint, and how many texts were
shaped and rows painted:

```sh
cargo run --release --features visual-check -- --bench-docs                # the three sizes, macOS
cargo run --release --features visual-check -- --bench-docs --lines 20000  # another size
```

These run in a sandboxed Shelbi root under `/tmp` with the hub's socket
variables unset. `multiclient-check.sh` and `idle-cpu.sh` drive the
`shelbi` CLI in `$SHELBI_BIN` (default `PATH`), which must speak this
branch's control protocol for the full app (`target/debug/shelbi` from the
repository root does). The bench and the concurrent-client check open
windows without taking focus; `idle-cpu.sh` runs the real app, which does.

Never point `--spike` at a real workspace's session: the window reports
its size on attach (which the session follows while no other client is
active) and typing makes it the active client, so the agent's PTY would be
resized to the spike window.

## Packaging

`scripts/bundle.sh` builds the distributable app: a release build for
`aarch64-apple-darwin`, assembled into `target/bundle/Shelbi.app` (bundle id
`dev.shelbi.desktop`, the version from `Cargo.toml`, the icon from
`assets/icon/`), signed, notarized, stapled, then zipped as
`target/bundle/Shelbi-<version>-arm64.zip` with a `.sha256` beside it. It
bundles no CLI: the app is a client of the `shelbi` formula, and the Homebrew
cask (`shelbi-desktop`) depends on it. The zip alone works too: its first
launch installs the CLI from the same release (see above).

```sh
desktop/scripts/bundle.sh              # build + bundle (+ sign/notarize when it can)
desktop/scripts/bundle.sh --no-build   # re-bundle the last release build
open desktop/target/bundle/Shelbi.app
desktop/target/bundle/Shelbi.app/Contents/MacOS/Shelbi --print-version
```

Each step runs only when its credentials are present, and the script ends by
saying which build it produced (`SIGNED + NOTARIZED + STAPLED`, `SIGNED, NOT
NOTARIZED`, or `UNSIGNED`):

- **Signing** uses `SIGN_IDENTITY`, by default `Developer ID Application:
  32pixels, LLC (6L5M94R7K7)`, when that identity is in your keychain. It signs
  inside-out (any nested code, then the bundle; never `--deep`) with
  `--options runtime --timestamp`. Without the identity the app is ad-hoc
  signed: it runs on your Mac, nowhere else.
- **Notarization** runs `notarytool submit --wait`, then `stapler staple` and
  `spctl --assess`, when the app is Developer ID signed and you provide either
  `NOTARY_PROFILE` (a `xcrun notarytool store-credentials` keychain profile) or
  an App Store Connect API key: `NOTARY_KEY_ID`, `NOTARY_ISSUER_ID`, and the
  `.p8` as a path in `NOTARY_KEY_PATH` (or base64 in `NOTARY_KEY_P8`, which is
  what CI passes). For example:

  ```sh
  NOTARY_KEY_PATH=~/private_keys/AuthKey_<id>.p8 NOTARY_KEY_ID=<id> \
    NOTARY_ISSUER_ID="$(cat ~/.appstoreconnect/issuer_id.txt)" \
    desktop/scripts/bundle.sh
  ```

  Credentials that are set but wrong fail the script rather than quietly
  producing an un-notarized build.

The bundle's icon is Command Grille, a layered Icon Composer icon:
`assets/icon/Shelbi.icon` (four SVG layers exported from Figma), compiled by
`scripts/app-icon.sh` (Xcode 26's actool) into `assets/icon/compiled/`
(`Assets.car`, the layered icon macOS 26 draws with live glass and the
flattened renditions macOS 15 uses, and a fallback `Shelbi.icns`), which is
committed. `bundle.sh` only copies the compiled files, so it needs no Xcode
26, and refuses to bundle when the source changed since its compile. The
running app wears the icon `desktop.app_icon` chooses (Settings ▸ Appearance ▸
App icon: Command Grille or Retro) in the Dock. `assets/icon/README.md` has
the sources, the Figma links and the steps to change either icon.

The release workflow (`.github/workflows/release.yml`, job `desktop-release`)
runs the same script on every tag, with the certificate imported from
secrets into a temporary keychain, and publishes the notarized zip to the
GitHub release and the `shelbi-desktop` cask in `jlong/homebrew-shelbi`. The
secret names and the flow are in `docs/release.md` and
`docs/release/homebrew-tap.md` at the repository root.

### On Linux

`scripts/linux-archive.sh` builds the release binary on x86_64 Linux and
archives it with the desktop entry and the hicolor icons
(`packaging/linux/`) as `target/dist/shelbi-desktop_Linux_x86_64.tar.gz`,
plus a `.sha256`. It runs the binary's `--print-version` as a smoke check.

```sh
desktop/scripts/linux-archive.sh                 # cargo build --release --locked, then archive
desktop/scripts/linux-archive.sh --binary PATH   # archive a binary you built
```

The release workflow's `desktop-linux-release` job runs it on Ubuntu 24.04
and attaches the archive to the GitHub release. `aur-publish` then renders
the `shelbi-bin` and `shelbi-desktop-bin` AUR packages from
`packaging/aur/` at the repository root, builds and installs both in an Arch
container, and pushes them to the AUR. `shelbi-desktop-bin` depends on
`shelbi-bin` of its own version, so `yay -S shelbi-desktop-bin` installs the
CLI too, and the app appears in Walker and the Omarchy menu.
`packaging/aur/README.md` has the packages and how to build them by hand.

### Update notice

Once a day, off the UI thread, the app asks the GitHub releases API for the
latest Shelbi release (`src/platform/update.rs`). When it is newer than the
app, every project window shows a bar with the command that upgrades it,
`brew upgrade --cask shelbi-desktop` on macOS and
`yay -Syu shelbi-desktop-bin shelbi-bin` on Linux; otherwise it shows
nothing. There is no
in-app updater. The last answer is cached in `~/.shelbi/desktop-update-check.json`,
so a relaunch inside the day shows the same notice without asking again.

To see the notice without waiting for a release, point the check at a
fixture (this bypasses the cache in both directions):

```sh
echo '{"tag_name":"v99.0.0","draft":false,"prerelease":false}' > /tmp/release.json
SHELBI_DESKTOP_UPDATE_URL=file:///tmp/release.json cargo run
```

`SHELBI_DESKTOP_UPDATE_CHECK=0` turns the check off.

## Verifying a change

Every subtask runs these before handing off:

```sh
# Always, from desktop/:
cd desktop
cargo build
cargo clippy --all-targets -- -D warnings
cargo test
```

When the change touches a shared crate under `crates/`, also run the root
workspace checks from the repository root, and confirm the root `Cargo.lock`
is unchanged:

```sh
cargo check --workspace --locked
cargo build --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo +1.88 check --workspace --all-targets --locked   # the CLI's MSRV
```

The desktop `cargo test` includes the smoke test (`app::smoke`); the root
`cargo test --workspace` includes the scenario tests, the TUI smoke test, and
the `docs/parity.md` guard. A failing parity check is a real gap: fix the
client (or the table), never the check.

CI: `.github/workflows/desktop-ci.yml` runs the three desktop commands on a
`macos-14` (arm64) runner. It is manual only (`workflow_dispatch`, input
`ref`); run it from the Actions tab against your branch.

## Status docs

`docs/README.md` indexes every subtask's status doc. Each subtask writes
`docs/status/<task-id>.md` and keeps it current as it lands. Include:

- **What landed:** the user-visible behavior, and which `commands.rs` arms
  it made real.
- **What's left:** known gaps, deferred items, follow-ups.
- **Decisions:** calls made along the way and why.
- **Verification:** the commands run and their results, plus anything checked
  by hand in the running app.

The umbrella's own record is `docs/status/desktop-app.md`; the Linux port's
is `docs/status/desktop-linux.md`, and its parity walk on Omarchy is
`docs/status/dl-parity.md`.
