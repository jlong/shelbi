# desktop-working-cpu: a working project's dot draws no windows

## What was wrong

`desktop-idle-cpu` took the breathing dot from every vsync to 15 draws a
second, and each draw still renders, lays out and paints the whole window
(about 5 ms). One small dot kept a window at about 7% of a core for as long
as an agent worked. No lower frame rate that still looks alive gets that
under 1%, and neither does caching views: a tick would still lay out the
root, replay the scene and present it.

## What landed

- **The system animates the dot (macOS).** `elements::breathing` is the
  dot's element (`views/project_menu.rs`: a tab's dot, the small one on a
  project's icon, the chooser's). Once a dot has been still for 400 ms, a
  CoreAnimation layer with the same disc, color and breath
  (`platform::breath_layer`) goes over it, in step with the loops' shared
  clock. The window draws once more, without the dot, and then not at all.
  It waits for the end of a breath in or out, so the frame that has both
  looks like one ([`icon-dot-ring`](icon-dot-ring.md)).
- **gpui takes it back** when a layer would be wrong, since a layer is over
  everything gpui draws. After each draw, `breathing::frame` checks every dot:
  - a dot that moved, changed color or size, or whose window was resized is
    painted by gpui in that same draw;
  - a dot under anything that blocks the pointer (a dialog, a menu, the
    palette) is found with `Hitbox::is_hovered_at`, so a new dialog needs no
    code here as long as it calls `occlude()`;
  - a tooltip blocks nothing, so it reports its place
    (`breathing::cover`). Anything else that is drawn over the tabs and lets
    the pointer through must do the same;
  - a dragged tab's empty slot reports itself the same way, since a layer
    doesn't see that the tab around it is drawn at opacity 0;
  - gpui also has every dot while anything is dragged, and one that is partly
    scrolled away.
- **The same everywhere else.** Linux, Windows, tests and offscreen renders
  draw the dot with the shared tick, as before (`use_layers` is called only
  by the app's own start). Under Reduce Motion gpui draws it, still, at its
  peak. A layer is drawn at most 15 times a second, 10 in a window that isn't
  focused.
- **Color.** gpui's Metal layer names no color space, and macOS shows such
  pixels as sRGB, so the layer's color is sRGB too. The screen's own space
  looks like the obvious choice and is wrong: on a P3 display it gave a
  greener dot.
- **The feed thread sleeps** (`refresh.rs`). Each window's feed looked at its
  channels every 25 ms, 40 times a second. Its change and layout streams now
  wake it, and it looks at the daemon link every 250 ms. With a read in
  flight or the daemon away it keeps the old pace.
- **`scripts/idle-cpu.sh`** also prints the machine's load, the window
  server's CPU (so work moved there shows), the draws of each window, and how
  much of the windows showed. A covered window, or one on another Space, draws
  nothing and looks cheap. The background scenario used to activate Finder,
  which could switch Spaces; it now opens a small window of its own.

## Decisions

- Coverage is checked after a draw, so when a dialog opens the dot's layer is
  over it for one frame, while its scrim is still fading in. gpui has no
  public way to ask during the draw. (The layer used to go at once, and the
  dot was missing for that frame; `icon-dot-ring` keeps it until gpui has
  painted the dot.)
- Spinners and progress bars stay gpui's: they are on screen for seconds, not
  hours.

## Measured

`scripts/idle-cpu.sh 12 20`, release builds, on an unlocked Mac on
2026-12-31, each window on screen at the start and end of its run. Before is main at `766ff62e`;
after is this change on top of it. CPU is a share of one core; the load is
the machine's.

| Scenario | Before | After | Window draws a second | Load, before / after | Window server, before / after |
|---|---|---|---|---|---|
| One window, agent working | 4.34% | **0.60%** | 12.0 → 0 | 4.0 / 3.0 | 38% / 39% |
| Two windows, agents working | 7.13% | **0.50%** | 20.6 → 0 | 2.3 / 1.9 | 29% / 13% |
| Unfocused window, agent working | 3.59% | **0.55%** | 8.6 → 0 | 2.4 / 5.0 | 17% / 11% |
| Nothing happening | 0.65% | 0.50% | 0 → 0 | 3.8 / 2.9 | 14% / 7% |
| Output visible, a line a second | 1.00% | 0.95% | 1.0 → 1.0 | 3.7 / 3.9 | 22% / 10% |
| Output hidden, a line a second | 0.90% | 0.90% | 0 → 0 | 3.7 / 3.9 | 11% / 7% |

- One run each. `ps` counts CPU in 10 ms steps, so over 20 s a difference
  under about 0.1% means nothing. A working agent now costs a window about as
  much as nothing happening does.
- The window server's CPU covers every app on the Mac and swings with them.
  It shows no work moved there, not a saving.
- With two windows, the back one was mostly covered (10% showed). It still
  drew before the change: 8.6 times a second, beside 12.0 for the focused one.
  An older build once drew 39.5 a second with two windows. Main no longer
  does, and what caused it wasn't found.
- What's left with nothing drawn (0.5%) wasn't profiled. With the screen
  locked it falls to 0.05%, so it isn't the app's background threads.
- The dot's color and place were compared in window pictures against the
  build before: at its brightest both are 119 193 96, in the same box of
  pixels.
