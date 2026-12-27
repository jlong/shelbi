//! The keys that scroll a page which has the keyboard itself, rather than a
//! control on it: ↑ ↓ a line, Page Up and Page Down a screen, Home and End
//! to its ends. Settings' pages and the Documentation's content pane.

use gpui::{px, ScrollHandle};
use shelbi_state::keymap::Key;

/// How far ↑ and ↓ scroll, as the Changelog's.
const LINE_STEP: f32 = 40.0;
/// How much of the page a Page Up or Page Down keeps in view.
const PAGE_OVERLAP: f32 = 48.0;

/// Scroll `scroll` for `key`. Whether it is a scrolling key.
pub fn scroll(scroll: &ScrollHandle, key: Key) -> bool {
    let max = scroll.max_offset().y;
    let screen = (scroll.bounds().size.height - px(PAGE_OVERLAP)).max(px(LINE_STEP));
    let at = -scroll.offset().y;
    let to = match key {
        Key::Up => at - px(LINE_STEP),
        Key::Down => at + px(LINE_STEP),
        Key::PageUp => at - screen,
        Key::PageDown => at + screen,
        Key::Home => px(0.0),
        Key::End => max,
        _ => return false,
    };
    scroll.set_offset(gpui::point(scroll.offset().x, -to.clamp(px(0.0), max)));
    true
}
