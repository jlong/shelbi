//! Who asks a window for frames (`desktop-idle-cpu`).
//!
//! gpui draws a window when something invalidated it: a `cx.notify()` (new
//! data, terminal output), or a frame request (`Window::request_animation_frame`,
//! which every running animation makes on each frame it renders). Nothing in
//! this app caches a view, so either way the whole window renders, lays out
//! and paints again. A quiet window must therefore request no frames at all,
//! and a looping animation is the one thing that can keep it drawing forever
//! (a working project's dot would, so macOS animates it: `elements::breathing`).
//!
//! Every frame request in the app goes through [`request`], and every looping
//! animation (`crate::elements::looping`) records its frames with
//! [`loop_frame`], so each names its source. With
//! `RUST_LOG=shelbi_desktop::frame=trace` the log gets one
//! `shelbi_desktop::frame` "draw" event per window draw and one
//! `shelbi_desktop::frame::source` event per frame request, naming it:
//! `desktop/scripts/idle-cpu.sh` counts both. Disabled (the default), each
//! is one static level check.

use gpui::Window;

/// Record one window draw (the root view rendering).
pub fn draw(window: &Window) {
    tracing::trace!(target: "shelbi_desktop::frame", window = window.window_handle().window_id().as_u64(), "draw");
}

/// Ask for the next frame on behalf of `source`.
pub fn request(window: &Window, source: &'static str) {
    requested(source);
    window.request_animation_frame();
}

/// Record that a looping animation (`crate::elements::looping`) drew and
/// wants another frame: it asks with a timer of its own, not
/// [`request`].
pub fn loop_frame(source: &'static str) {
    requested(source);
}

fn requested(source: &'static str) {
    tracing::trace!(target: "shelbi_desktop::frame::source", source, "frame request");
}
