# Bombadil for Shelbi

*Research spike, 2026-12-12. Bombadil v0.8.1 (Antithesis, MIT), tried against the TUI and the site from a disposable sandbox. Requested by John. The harness and specs are in [Bombadil PoC harness and specs](bombadil-for-shelbi-poc.md).*

## Recommendation

**Trial it on the TUI as a scheduled, non-blocking job. Don't gate PRs on it yet. Skip the desktop app. The site is optional and low value.**

The trial paid off: a starter spec and about ten minutes of fuzzing turned up three real TUI bugs the existing suites never hit, two of them crashes. The terminal driver is still marked experimental. Its timing model can produce exits that aren't Shelbi's fault, and replays are best effort. So treat it as a bug finder whose findings someone confirms by hand, not as a pass/fail gate.

## What it found

All three were found or triggered by Bombadil, then confirmed outside it (in tmux, or in a plain PTY harness). Each is a follow-up issue below.

1. **Panic on rapid resizes (release builds too).** `index outside of buffer: the area is Rect { width: 80, height: 24 } but index is (1, 37)`, from `panel::draw_square_button` via `sidebar::render_footer_button`. `shell::draw_frame` computes its layout from `term.size()`, read twice (width, then height), but `term.draw()` autoresizes on its own. A resize in between leaves stale rects painting into a smaller buffer. Reproduced in a private tmux server with back-to-back `resize-window`: it crashed after 233 and after 725 resizes (exit 101). Dragging a window edge sends exactly this kind of burst.
2. **A tab in session output crashes debug builds and garbles release builds.** The vendored `alacritty_terminal` `put_tab` stores a literal `'\t'` in the cell where a tab starts, and `shell/terminal_view.rs` copies `cell.c` into the ratatui buffer unfiltered. ratatui's `debug_assert!` then panics on flush (`control character passed to cell_width without filtering`). In release builds the raw tab goes to the real terminal and shifts the rest of the row until the next repaint. The trigger was a stub agent whose tty echoed a typed Tab. After that, **simply opening the TUI** on that project crashed every time (reproduced 3/3 by Bombadil and once by hand), because the daemon kept the session's screen. Any agent or shell printing a tab (`git status`, tables) can do this.
3. **One unanswered cursor query quits the TUI (exit 1).** Every resize, Ctrl+L and focus-regain sets `full_redraw`, and `draw_frame` then calls `term.clear()?`. ratatui's `clear()` asks for the cursor position (`CSI 6n`) and waits up to 2 s, and the error propagates out of `run_main` as `Error: launching shelbi … The cursor position could not be read within a normal duration`. A fullscreen clear doesn't need the cursor position. Real terminals usually answer in time, so this mostly bites terminals that answer slowly or not at all (high-latency SSH, some embedded terminals, test harnesses), and Bombadil itself (see Reproducibility).

## Which surfaces it can drive

| Surface | Driver | Fit | Evidence |
|---|---|---|---|
| TUI (`shelbi`, ratatui/crossterm) | terminal (experimental) | Good | 3 runs plus targeted specs; the 3 bugs above |
| Site (`site/`, Next.js) | browser | Works, low yield | Two 2-minute runs against a local `next start`; no real bugs |
| Desktop (`desktop/`, gpui) | none | No | gpui renders natively (Metal); there's no DOM and no Chrome DevTools Protocol, so neither driver attaches. Its embedded session panes are the same sessions the TUI shows, so TUI runs already cover that path. |

### The terminal driver in practice

- **How it works.** It spawns the command in its own PTY (`TERM=xterm-256color`, the caller's cwd and environment), parses output with libghostty-vt, and samples a state once output is quiet for `--quiescence-timeout-ms` (5 ms by default). Specs see the grid text and styles, the cursor, and the exit status.
- **Actions.**
  - `TypeText`, `Resize`, `Click`, `ScrollUp` and `ScrollDown`, plus no custom actions and no extras properties.
  - `Click` is a left press and release only (SGR 1006).
  - `ScrollUp`/`ScrollDown` scroll the emulator's own viewport and send nothing to the program, so they're useless for an alt-screen TUI.
  - Shelbi handles wheel, motion, drags and right-clicks (over 100 mouse match sites). We drive those by typing raw SGR sequences through `TypeText` with a `Regexp` generator (for example `\x1b\[<64;([1-9]|[1-9][0-9]);([1-9]|[1-9][0-9])M` for the wheel). That works well.
- **Keys** are typed bytes, so every legacy binding is reachable (Ctrl+P `\x10`, Esc, arrows, Shift+Tab `\x1b[Z`, Alt+Z `\x1bz`). Kitty-protocol-only chords aren't. Ctrl+H is `0x08`, which crossterm reads as Backspace.
- **Throughput.** 25 to 100 states/s, depending on how much the screen changes. About 1,400 states in the first 60-second run.
- **Known gap.** `state.scrollback` is always empty (bombadil#475), so a panic message that scrolls away can't be matched. An exit-status property catches that case anyway.

### The site

The browser driver ran headless against `next start` on localhost (never shelbi.dev). The run stays on its origin. The defaults (uncaught exceptions, promise rejections, console errors, HTTP 4xx/5xx) found nothing. Two custom properties (`hasTitle`, `oneH1`) fired on the raw-Markdown `.md` routes, which serve `text/markdown`. That was a spec mistake, and scoping them to `text/html` fixed it. `noHorizontalOverflow` held at random viewports from 320 to 1600 px wide. Coverage was thin: the second run reached only 8 distinct URLs in 2 minutes. The site is static and already covered by lint and build, so the cost-to-value ratio is poor.

## Setup and isolation

Random input must never reach the live hub, a real project, a real agent, the network or the user's desktop. A run needs all of the following, and the trial showed why each one matters.

- **Its own root and home.** `SHELBI_ROOT=<sandbox>/root` and `HOME=<sandbox>/home`, with a scratch git repo registered via `shelbi init -y --runner claude` and a few seeded issues. The TUI starts a sandbox daemon on demand: its `hub.sock`, `control.sock` and `shelbi.pid` all land in the sandbox root.
- **A scrubbed environment.** Run under `env -u SHELBI_HUB_SOCK -u SHELBI_CONTROL_SOCK -i` plus an explicit allowlist. A worker pane also exports `SHELBI_PROJECT`, `SHELBI_SESSION`, `SHELBI_WORKSPACE`, `SHELBI_AGENT` and `SHELBI_MANAGED_CONTEXT`, and the shell has `TMUX`, `SSH_AUTH_SOCK` and tokens. All must go. Run Bombadil itself in the scrubbed env, because the program inherits Bombadil's environment.
- **A fake login shell.** This was the biggest surprise. Shelbi learns its child environment by running `$SHELL -l -i -c env` (`shelbi_core::login_env`), and launches the orchestrator as `$SHELL -lc "… exec claude …"`. With the real `SHELL` and `HOME`, that sources the real `~/.zprofile`/`~/.zshrc` and puts the real `claude`, `gh` and so on first on PATH, **bypassing the stub**. The harness sets `SHELL` to a two-line script that drops `-l`/`-i` and runs `/bin/sh`.
- **Stubs on PATH.**
  - `claude`: answers `--version`, then sleeps.
  - Fail-and-log stubs: `gh`, `ssh`, `scp`, `curl`, `security`, `osascript`, `open`, `xdg-open`, `pbcopy`, `pbpaste` and `launchctl`. Each logs its call to the sandbox and fails.
  - `brew`, so the macOS prereq gate passes.
  - `EDITOR`, `VISUAL` and `BROWSER` set to `true`.
  - Why: `p` in the card popover opens a PR in the browser, Ctrl+G in the diff opens an editor, and copy goes to `pbcopy`. The poller also called `gh pr list` once during the trial, which the stub caught. Nothing else was called.
- **Teardown by recorded pid, never by name.** Stop the daemon pid from `<root>/shelbi.pid` and the session pids from `<root>/sessions/*/meta.json`, each only after checking that the process's environment names this sandbox's `SHELBI_ROOT`. Afterwards no sandbox process was left, and the live `~/.shelbi` had no trace of the project.
- **A fresh sandbox per run.** The daemon and its sessions outlive the TUI process, so a run starts from whatever the last run left behind. The shrinker made this obvious by cutting a 209-action trace to 0 actions. For reproducible results, each run (or each fuzz worker) needs its own sandbox directory. That also makes parallel runs safe: separate roots mean separate sockets, pid files and sessions. Keep the sandbox path short, since Unix socket paths are limited to 104 bytes on macOS.
- **Onboarding.** A fresh project opens on "Choose the provider and model". The fuzzer gets past it at random, but a starter fixture should finish onboarding up front so runs start on the dashboard.

## Starter properties and actions (TUI)

The full spec is in the PoC doc. The properties that earned their keep:

- `neverExits`: the generators never send a quit key (`q`, Ctrl+C, Ctrl+Z), so any exit is a bug. This caught all three bugs.
- `noPanicText`: no `panicked at` or `stack backtrace:` on screen.
- `noReplacementChars`: a Bombadil default. Never fired.
- `repaintsAfterAnything`: the screen is never blank for more than 2 s. Never fired.
- `redrawsForNewSize`: after a resize, the bottom row has content within 2 s. Never fired, and no false positives.

Worth adding next, in rough order of value:

- **Kanban matches the workflow.** Column headers on the Issues view equal `workflows/statuses.yaml`, read from a JSON fixture imported into the spec, since specs can't read files at run time.
- **Overlays close.** After Esc while the palette or a popover is open, it's gone within 1 s. This needs a stable on-screen marker for "palette open". A tiny test-only hook that writes view state to the screen title (`OSC 2`) would make several properties robust instead of scraping glyphs.
- **Board vs store.** Specs can't read the issue store, so check this outside Bombadil. After a run, diff `shelbi issue list` against the last Kanban screen in the trace (`bombadil trace --json --screen`), and run a validation pass over the sandbox root to check that no file under it is corrupt.
- **Busy indicators clear.** Every `⠋ starting daemon…`-style spinner is gone within N seconds.

Actions:
- One weighted generator: Shelbi's keymap (minus the quit keys) at 12, short ASCII words at 3, mouse (Click plus SGR wheel, motion, drag and right-click via `Regexp`) at 4, and resizes at 1.
- The default `typeBasicInput` is a poor fit: it's mostly Unicode noise that falls through to the agent pane.
- Weight resizes low or run them as a separate campaign. At about 1 in 20 actions they trip bug 3 within seconds and end the run.

## Reproducibility

- **Replays the actions, not the timing.** `--reproduce` replays the recorded actions in order. It reproduced the tab crash 3/3, which is deterministic once the bad cell is on screen. It did **not** reproduce the cursor-query exit: the replay finished without diverging and without the exit, because that bug depends on timing.
- **Why Bombadil trips bug 3.** Bombadil answers terminal queries (`CSI 6n`, device attributes) only while it drains output after an action. If the program asks between drains, the answer waits for the next action. So Bombadil can make bug 3 look more frequent than it is on a real terminal. Confirm such findings in tmux or a real terminal before filing.
- **Shrink.** `shrink` works and is fast (12 s here). It reported that 0 actions reproduce, which was true but only because state persisted in the sandbox. With a fresh sandbox per attempt it would shrink properly. Wiring that up needs a wrapper that rebuilds the sandbox per run, because Bombadil has no setup hook.
- **Expect nondeterminism.** Shelbi's daemon polling, heartbeats and background refreshes make replays nondeterministic for anything timing-related. Plan on confirming findings by hand.

## CI

Bombadil publishes Linux x86_64 and aarch64 binaries and a GitHub Action (`antithesishq/bombadil-action`). The existing `smoke` job in `app-ci.yml` already builds `shelbi` on `ubuntu-latest` and runs `scripts/ci/tui-smoke.sh` with the same kind of stub agent and throwaway `SHELBI_HOME`. So a Bombadil job adds no macOS runners. A reasonable shape:

- A nightly (or main-only) workflow, `continue-on-error`, never a required check.
- `bombadil terminal fuzz --parallelism 4 --time-limit-run 60s --time-limit-fuzz 10m`, with a wrapper that builds a fresh sandbox per run (root, home, repo, stubs, onboarding done).
- Upload the trace files as artifacts. On a violation, open or update one tracking issue rather than failing a PR.
- Budget: about 15 minutes per night including the build, which the rust-cache makes mostly incremental.
- Linux has no `ps -E`, so the teardown reads `/proc/<pid>/environ` instead. Or skip teardown, since the runner is thrown away.

## Value vs the existing suites

- **What the current suites do.** The TUI is tested with `TestBackend` snapshots at fixed sizes, a command-registry smoke test that runs every command through the palette, and the tmux/Screen nesting smoke.
- **What they can't do.** None of them resize mid-frame, feed real emulator output (tabs, control bytes) into the render path, or run a debug build long enough under odd input. That's exactly where all three bugs live. Property-based UI fuzzing finds a different class of bug (races, unfiltered input, terminal-protocol assumptions), so it complements those suites rather than replacing any of them.
- **Maintenance.** The generic properties (`neverExits`, `noPanicText`, the repaint ones) are near zero. Keymap generators need a touch when default keys change; generating them from `keymap/actions.rs` would remove even that. Screen-scraping properties (palette open, Kanban columns) break whenever the visuals change, and that is the main maintenance risk. A small test-only state readout (OSC title or a status cell) would contain it.
- **Driver risk.** The terminal driver is experimental, with frequent releases (0.7.8 to 0.8.1 in two months) and an open scrollback bug. Pin the version.

## Follow-up issues

1. **Fix: TUI panics when the terminal resizes between layout and draw.** Compute the layout from `frame.area()` inside `term.draw`, or clip every rect to it, and read `term.size()` once. Add a `TestBackend` test that resizes between layout and draw.
2. **Fix: tab characters from a session crash debug builds and garble release builds.** In `terminal_view.rs`, map control characters (at least `'\t'`) to a space before `set_char`. Add a test that feeds `a\tb` through the session view.
3. **Fix: a failed cursor-position query during a redraw quits the TUI.** Replace `term.clear()?` in `draw_frame` with a clear that doesn't query the cursor (fullscreen viewport), or at least don't propagate the error.
4. **Trial: nightly Bombadil fuzz of the TUI on Linux.** Use the harness in the PoC doc, a fresh sandbox per run, and traces as artifacts. Non-blocking.
5. **Optional: test-only view-state readout for the TUI** (an OSC title or similar), so specs can assert on focus, overlays and the current view without scraping glyphs.
