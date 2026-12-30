# desktop-idle-cpu: a quiet window stops drawing every refresh

## What was wrong

On Dec 28, 0.18.0 measured 15-18% of a core in a quiet window, and the user
saw the main thread near 100%. The cause is the looping animations. gpui's
repeating `with_animation` calls `window.request_animation_frame()` each
time it renders. That call is `on_next_frame` plus `cx.notify` of the
current view, so while a loop is on screen its window draws on every vsync
of the display link: 60 or 120 times a second, or about 30 in a window
that isn't key (gpui's `inactive_frame_interval`). No view in the app is
`.cached()`, so each of those draws renders, lays out, paints and presents
the whole window, terminal and sidebar included. At idle a present follows
every draw and never happens without one, so presents equal draws.

Three loops did this:

- the project dot's breath (`views/project_menu.rs`, tabs and the `+`
  menu), shown for as long as an agent works in a project, so for hours;
- spinners (`elements/spinner.rs`);
- the indeterminate progress bar (`elements/progress_bar.rs`).

Every other frame request in the app is a one-shot transition (pills,
slides, folds, morphs) that stops when it ends. An occluded window draws
nothing at all: the display link stops, which includes a locked screen.

The earlier one-session bench (0.27% CPU, zero terminal frames) didn't
see this because its project had no work in progress, so no dot breathed.

## What landed

- **`elements::looping`** replaces gpui's repeating animation for all
  three. It asks for its next frame on a timer, not the next vsync: the
  pulse at 15 fps (`PULSE_FPS`), spinners and the bar at 30, and at most
  `INACTIVE_FPS` (10) in a window that isn't key. Every loop in a window
  shares that window's one pending tick, so ten breathing dots cost what
  one does, and one phase clock, so they breathe in step. The tick redraws
  the window rather than the view that scheduled it, so the other loops
  keep going when that view has closed (a dialog with a spinner). Under
  Reduce Motion a loop holds at its start (as gpui held a repeating
  animation) and asks for nothing.
- **`frame_trace`**: every frame request in the app goes through
  `frame_trace::request(window, source)`, and every loop records its
  ticks. `RUST_LOG=shelbi_desktop::frame=trace` logs one
  `shelbi_desktop::frame` event per window draw and one
  `shelbi_desktop::frame::source` event per request, naming its source
  (`project-pulse`, `spinner`, `progress-bar`, `nav-pill`, ...).
- **`scripts/idle-cpu.sh`** counts window draws and frame requests by
  source next to CPU and terminal frames, and has scenarios: a working
  project (`IDLE_WORKING=1`, a card in progress for a dev workspace, so the
  dot breathes), several windows (`IDLE_WINDOWS=N`), a backgrounded window
  (`IDLE_BACKGROUND=1`, Finder activated after settling), visible agent
  output (`IDLE_OUTPUT=S`, the orchestrator prints the date every S
  seconds), the same output while another view is shown (`IDLE_VIEW=tasks`),
  and a main-thread `sample` (`IDLE_SAMPLE=1`). It now starts the
  sandbox's own daemon and marks the project onboarded first: since the
  launch screen landed, the app showed the launch window when no daemon
  ran, so the script never attached.

## Decisions

- A custom element rather than gpui's `Animation::with_max_fps`, which
  gives each animation its own timer: several dots drift out of phase and
  their draws stop coalescing.
- The pulse keeps breathing, slower, in a background window rather than
  holding still, because a still green dot reads as loaded and idle.
- Views are not cached. A loop's frame still redraws the whole window;
  this change makes those frames rare. Caching (the terminal pane in
  `session_view.rs` first) is the next lever if the per-draw cost still
  matters.
- Hidden output: gpui's `App::notify` only invalidates windows that read
  the entity in their last render, so a session that isn't shown doesn't
  redraw the window. `IDLE_OUTPUT=1 IDLE_VIEW=tasks` checks it.

## Verified

- Tests (`elements::looping`): the phase wraps each period; an unfocused
  window's interval is the inactive cap; three loops at 15 fps in a key
  window render the view 26 to 31 times in 2 s with no gpui frame
  requests, 17 to 21 times when it isn't key, and none under Reduce
  Motion. With two views in one window, a loop keeps drawing after the
  view that scheduled the pending tick is removed. The existing pulse,
  spinner and progress tests pass.
- `cargo clippy --all-targets -- -D warnings` and the release build.

## Not yet verified

The before and after runs on a real window. mac2's screen was locked for
the whole task, so every window was occluded and drew nothing: a run
measured two draws in total. The orchestrator asked that it not be
unlocked or woken by an agent. The machine was also loaded at the start
(load near 800 from another project's soak runs), so CPU percentages
then would not have been reliable either.

When the screen is unlocked, run each scenario on a build from before this
change and one from after, back to back. Draws are counted only by a build
with `frame_trace`, so the before build is this branch with the three
`looping` calls put back to `with_animation(Animation::new(..).repeat())`:

```
DESKTOP_BIN=<build> IDLE_WORKING=1 scripts/idle-cpu.sh 20 20
```

Read the window draws per second and the requests by source first, then
CPU with `uptime` and the top processes beside it. Expected: a working
project's quiet, focused window goes from about one draw per vsync to
about 15 a second, and under 1% CPU after settling. That criterion is not
yet verified.

The live 0.18.0 app, sampled read-only with the screen locked (so drawing
nothing), used 5-13% of a core at that moment and 1.4% averaged over its
two-day life. That is background threads (`open` and `stat` show at the
top of its stacks), not frames. The build is stripped, so the sample
can't name the callers.
