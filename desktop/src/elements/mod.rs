//! Custom gpui elements.
//!
//! The terminal element is the core of the app: it paints the cell grid
//! from `shelbi-term` (background runs, shaped monospace text, cursor,
//! selection, search highlights), driven by emulator damage, and sends
//! input through `shelbi-term`'s shared encoder. Started by
//! **`dt-spike-terminal`** (which also settles the gpui channel), completed
//! by **`dt-terminal-complete`** (scrollback, selection, search, clipboard,
//! IME, links, fonts, mouse forwarding, accessibility text), and tuned by
//! **`dt-terminal-perf-multiclient`**.
//!
//! Licensing: Zed's `terminal` / `terminal_view` crates are GPL-3.0 and
//! Shelbi is MIT, so their code can't be copied or depended on.
//! `gpui-terminal` (MIT/Apache-2.0) is the permissive reference.
//!
//! [`exact_text`] is a one-line label at its shaped width, unrounded, for
//! rows that must land on Figma's positions (the sidebar's hotkeys).
//! [`clamped_text`] wraps and clamps with the real shaper, its last line
//! filled to the ellipsis (the task panels' description).
//! [`rotated_text`] is a line turned 90° clockwise, traced from its glyph
//! outlines (the board's collapsed column label).
//!
//! [`controls`] holds the Figma form components (segmented control,
//! labeled control, textbox, picker, checkbox) every form composes, and the
//! Settings redesign's controls (the field treatment, the switch row, the
//! number, path and color fields, keycaps). [`select`] is the Select every
//! pick-from-a-list uses, [`option_list`] the radio cards, and
//! [`middle_truncate`] a path cut in the middle to fit, and
//! [`fitted_label`] a sidebar row's right label in its longest form that
//! fits beside the name. [`fading_text`] is a line that fades out before
//! what is drawn over its end (a tab's name under its ⌘N).
//!
//! [`pane_icon`] is what a pane's header and a shell's tab lead with: a
//! Heroicon, or the mark of the program in front of a shell.
//!
//! [`clocked_animation`] is gpui's one-shot animation on the executor's clock,
//! for a motion a test has to stop at an exact point. [`looping`] is a
//! repeating one that draws its window only a few times a second (every
//! looping animation uses it: gpui's redraws the window at the display's
//! refresh rate). [`breathing`] is a working project's dot, which macOS
//! animates itself, with no window draws.
//!
//! [`spinner`] is the Figma Spinner: the progress ring a running step shows.
//! [`progress_bar`] is a thin bar, filled to a fraction or sliding while
//! the amount isn't known.
//!
//! [`placed`] places every dropdown and menu against its control: below or
//! flipped above, capped to the window and scrolling, shifted inside it.
//!
//! [`window_drag`] marks the empty parts of the window's titlebar row that
//! move the window (the window owns its titlebar drag, so tabs can drag).
//!
//! [`window_controls`] draws the minimize, maximize and close buttons on
//! Windows, over the top right corner of every window.

pub mod breathing;
pub mod clamped_text;
pub mod clocked_animation;
pub mod controls;
pub mod edge_drag;
pub mod exact_text;
pub mod fading_text;
pub mod fitted_label;
pub mod looping;
pub mod middle_truncate;
pub mod option_list;
pub mod pane_icon;
pub mod placed;
pub mod progress_bar;
pub mod rotated_text;
pub mod select;
pub mod spinner;
pub mod terminal;
pub mod window_controls;
pub mod window_drag;
