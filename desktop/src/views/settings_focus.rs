//! The keyboard on a Settings page (`settings-focus-surface`). The page has
//! a focus of its own, over everything on it: a press anywhere on the page
//! that no control takes gives it the keys, and it keeps them when a control
//! gives them up. The settings sidebar has none: the keys are its own while
//! they are on the window ([`crate::app`]'s `app_surface.rs`, which lights
//! whichever side has them).
//!
//! With the page itself focused ↑ ↓, Page Up, Page Down, Home and End scroll
//! it and Tab goes to its first control. From a control, Tab goes on to the
//! next one and Esc back to the page, unless the control uses the key.

use gpui::{px, App, Context, FocusHandle, Focusable, ScrollHandle, WeakFocusHandle, Window};
use shelbi_state::keymap::{Key, KeyChord};

use super::{SettingsPage, SettingsView};

/// How far ↑ and ↓ scroll, as the Changelog's.
const LINE_STEP: f32 = 40.0;
/// How much of the page a Page Up or Page Down keeps in view.
const PAGE_OVERLAP: f32 = 48.0;
/// More controls than a page has: Tab's search for the next one ends.
const MAX_TAB_STOPS: usize = 500;

/// Where the keyboard is, and was, on the pages.
pub(super) struct PageFocus {
    /// The page's own focus.
    page: FocusHandle,
    /// The page the last frame drew.
    drawn: Option<SettingsPage>,
    /// The control that last had the keys on each page.
    controls: Vec<(SettingsPage, WeakFocusHandle)>,
    /// Whether the page had the keys itself, rather than a control on it,
    /// when it last had them.
    itself: bool,
}

impl PageFocus {
    pub(super) fn new(cx: &mut App) -> Self {
        PageFocus { page: cx.focus_handle(), drawn: None, controls: Vec::new(), itself: true }
    }

    /// `page` is being drawn.
    pub(super) fn drawing(&mut self, page: SettingsPage) {
        self.drawn = Some(page);
    }
}

impl Focusable for SettingsView {
    /// The page's own focus.
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.page.clone()
    }
}

impl SettingsView {
    /// Whether the page, or a control on it, has the keyboard.
    pub fn page_has_keys(&self, window: &Window, cx: &App) -> bool {
        self.focus.page.is_focused(window) || self.focus.page.contains_focused(window, cx)
    }

    /// Note where on the page the keyboard is (once a frame, while it is
    /// there), for [`Self::focus_control`] and [`Self::refocus`].
    pub fn note_focus(&mut self, window: &Window, cx: &App) {
        let Some((page, focused)) = self.focus.drawn.zip(window.focused(cx)) else { return };
        if focused == self.focus.page {
            self.focus.itself = true;
        } else if self.focus.page.contains(&focused, window) {
            self.focus.itself = false;
            self.focus.controls.retain(|(p, _)| *p != page);
            self.focus.controls.push((page, focused.downgrade()));
        }
    }

    /// Give the page itself the keyboard.
    pub fn focus_page(&mut self, window: &mut Window, cx: &mut App) {
        self.focus.itself = true;
        window.focus(&self.focus.page, cx);
    }

    /// Give the keyboard to the control that last had it on this page, if it
    /// is still there, else to the page (Ctrl+L).
    pub fn focus_control(&mut self, window: &mut Window, cx: &mut App) {
        let control = self
            .focus
            .controls
            .iter()
            .find(|(page, _)| *page == self.page)
            .and_then(|(_, handle)| handle.upgrade())
            .filter(|handle| self.focus.page.contains(handle, window));
        match control {
            Some(control) => window.focus(&control, cx),
            None => self.focus_page(window, cx),
        }
    }

    /// Give the keyboard back to what had it here last, the page or a
    /// control on it (the palette closed).
    pub fn refocus(&mut self, window: &mut Window, cx: &mut App) {
        if self.focus.itself {
            self.focus_page(window, cx);
        } else {
            self.focus_control(window, cx);
        }
    }

    /// A key no control on the page used, while the page has the keyboard.
    /// Whether it was the page's. Esc on the page itself isn't: it leaves
    /// Settings.
    pub fn page_key(&mut self, chord: KeyChord, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let itself = self.focus.page.is_focused(window);
        match chord.code {
            Key::BackTab => self.step_control(false, window, cx),
            _ if !chord.mods.is_empty() => return false,
            Key::Tab => self.step_control(true, window, cx),
            Key::Esc if !itself => self.focus_page(window, cx),
            key if itself => return self.scroll_key(key, cx),
            _ => return false,
        }
        true
    }

    /// Move to the next (or previous) control on the page, round its ends.
    /// A page with none to go to keeps the keyboard where it is.
    fn step_control(&mut self, forward: bool, window: &mut Window, cx: &mut App) {
        let Some(before) = window.focused(cx) else { return };
        for _ in 0..MAX_TAB_STOPS {
            if forward {
                window.focus_next(cx);
            } else {
                window.focus_prev(cx);
            }
            let Some(now) = window.focused(cx) else { break };
            if now == before {
                break;
            }
            if now != self.focus.page && self.focus.page.contains(&now, window) {
                return;
            }
        }
        window.focus(&before, cx);
    }

    /// Scroll the page for `key`. Whether it is a scrolling key.
    fn scroll_key(&mut self, key: Key, cx: &mut Context<Self>) -> bool {
        let scroll = self.page_scroll(cx);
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
        // Each page is a view of its own, drawn again with this one.
        cx.notify();
        true
    }

    /// The shown page's scroll.
    pub(crate) fn page_scroll(&self, cx: &App) -> ScrollHandle {
        match self.page {
            SettingsPage::General | SettingsPage::Appearance => self.scroll.clone(),
            SettingsPage::Terminal => self.terminal.scroll().clone(),
            SettingsPage::Keybindings => self.keybindings.read(cx).scroll().clone(),
            SettingsPage::Properties => self.properties.read(cx).scroll().clone(),
            SettingsPage::Navigation => self.navigation.read(cx).scroll().clone(),
            SettingsPage::Orchestrator => self.orchestrator.read(cx).scroll().clone(),
            SettingsPage::Agents => self.agents.read(cx).scroll().clone(),
            SettingsPage::Issues => self.issues.read(cx).scroll(cx),
            SettingsPage::Docs => self.docs.read(cx).scroll().clone(),
            SettingsPage::Changelog => self.changelog.read(cx).scroll().clone(),
            SettingsPage::Workflows => self.workflows.read(cx).scroll().clone(),
            SettingsPage::Workspaces => self.workspaces.read(cx).scroll().clone(),
        }
    }
}
