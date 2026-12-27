//! The window's half of the panes' headers ([`crate::panes::header`]): what
//! each header is told about its pane, a press on one, and the ⋮ menu they
//! share.

use gpui::{Context, KeyDownEvent, Window};
use shelbi_app::panes::{PaneCommand, PaneContent, PaneModel};

use super::*;
#[cfg(test)]
use crate::panes::header::PaneMenu;
use crate::panes::header::{MenuKey, PaneFrame, PaneSpot};

impl ShelbiWindow {
    /// What the main pane's header is told. `None` where the main area is no
    /// pane (Settings).
    pub(crate) fn main_pane_frame(&self, surfaces: &Surfaces, cx: &mut Context<Self>) -> Option<PaneFrame> {
        let spot = PaneSpot { at: self.pane_home()?, id: None };
        let line = surfaces.header_line(card::MAIN, self.main_has_pane_focus());
        let model = self.pane_model().map(|model| PaneModel { focused_is_session: false, ..model });
        Some(PaneFrame::new(spot, line, model, &self.pane_menu, cx.entity().downgrade()))
    }

    /// A press on the header of the pane at `spot`: the pane takes the
    /// focus. What the press was on in the header has had it already.
    pub(crate) fn pane_header_pressed(&mut self, spot: &PaneSpot, window: &mut Window, cx: &mut Context<Self>) {
        if !self.pane_home_shown(&spot.at) {
            return;
        }
        match &spot.id {
            Some(id) => self.pane_clicked(&spot.at, id, window, cx),
            None => {
                self.commit_rename(window, cx);
                self.pane_main_pressed(&spot.at, cx);
                // Once the press is through: a view that focuses itself on
                // one, or a field in the header, has the keyboard by then.
                cx.defer_in(window, |this, window, cx| this.give_main_pane_keys(window, cx));
            }
        }
    }

    /// Give the main pane's view the keyboard unless something in it has it.
    fn give_main_pane_keys(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The document's, not the tree's in the leading column.
        if self.column.target() == Occupant::Docs {
            self.client.focus_main();
            self.focus_main_content(window, cx);
            return;
        }
        let elsewhere = window.focused(cx).is_none_or(|f| f == self.focus_handle)
            || self.focus_in_column(window, cx)
            || self.shown_panes().is_some_and(|set| set.pane_has_keys(window, cx));
        if self.overlay.is_some() || self.modal_open() || !elsewhere {
            return;
        }
        self.client.focus_main();
        if self.focus_main_content(window, cx) != Some(true) {
            self.focus_main_view(window, cx);
        }
        cx.notify();
    }

    /// Give the keyboard to what the main pane shows, where its panel in the
    /// leading column may have it. Whether it took it; `None` for a page
    /// without a panel.
    pub(crate) fn focus_main_content(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<bool> {
        if matches!(self.route, Route::Review) {
            return self.review.clone().map(|r| r.update(cx, |r, cx| r.focus_content(window, cx)));
        }
        match self.column.target() {
            Occupant::Workspace => self.workspace.clone().map(|w| w.update(cx, |w, cx| w.focus_content(window, cx))),
            Occupant::Docs => self.docs.clone().map(|docs| {
                self.docs_column_over = None;
                docs.update(cx, |docs, cx| docs.focus_content(window, cx));
                true
            }),
            _ => None,
        }
    }

    // ----- the ⋮ menu --------------------------------------------------------

    /// Open the ⋮ menu of the pane at `spot`, which takes the focus first.
    /// `keyboard`: a key opened it, so its first row is lit.
    pub(crate) fn open_pane_menu(&mut self, spot: PaneSpot, keyboard: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay.is_some() || self.modal_open() || !self.pane_home_shown(&spot.at) {
            return;
        }
        if self.focused_spot().as_ref() != Some(&spot) || self.client.focus() != Focus::Main {
            self.pane_header_pressed(&spot, window, cx);
        }
        self.pane_menu.open(spot, keyboard);
        cx.notify();
    }

    pub(crate) fn close_pane_menu(&mut self, cx: &mut Context<Self>) {
        self.pane_menu.close();
        cx.notify();
    }

    /// The pane menu's key: open the focused pane's ⋮ menu, or close it.
    /// Whether there is a pane for it.
    pub(crate) fn toggle_pane_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.pane_menu.is_open() {
            self.close_pane_menu(cx);
            return true;
        }
        let Some(spot) = self.focused_spot() else {
            return false;
        };
        self.open_pane_menu(spot, true, window, cx);
        true
    }

    /// The shown page's focused pane.
    fn focused_spot(&self) -> Option<PaneSpot> {
        let at = self.pane_home()?;
        let id = self.shown_panes().and_then(|set| {
            let id = set.layout.focused();
            (!matches!(set.layout.pane(id), Some(PaneContent::Main))).then(|| id.clone())
        });
        Some(PaneSpot { at, id })
    }

    /// Run `cmd` on the pane at `spot`: it takes the focus, and the command
    /// is the focused pane's.
    pub(crate) fn run_pane_command_at(&mut self, spot: &PaneSpot, cmd: PaneCommand, window: &mut Window, cx: &mut Context<Self>) {
        if !self.pane_home_shown(&spot.at) {
            return;
        }
        if let Some(set) = self.shown_panes_mut() {
            let id = spot.id.clone().or_else(|| set.layout.main_pane().cloned());
            match id.filter(|id| set.layout.pane(id).is_some()) {
                Some(id) => set.layout.focus_pane(&id),
                None => return,
            };
        }
        self.client.focus_main();
        self.run_pane_command(cmd, window, cx);
    }

    /// A key while a ⋮ menu is open, ahead of whatever has the keyboard.
    /// Whether the menu took it: a chord closes it and goes on.
    pub(crate) fn pane_menu_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let m = &event.keystroke.modifiers;
        if m.platform || m.control || m.alt {
            let own = chord_from_keystroke(&event.keystroke).is_some_and(|c| crate::keys::is_pane_menu(&c));
            self.close_pane_menu(cx);
            return own;
        }
        match self.pane_menu.key(&event.keystroke.key, m.shift) {
            MenuKey::Taken => {}
            MenuKey::Close => self.pane_menu.close(),
            MenuKey::Choose(run) => {
                self.pane_menu.close();
                window.defer(cx, move |window, cx| run(window, cx));
            }
        }
        cx.notify();
        true
    }

    /// Open the focused pane's ⋮ menu as a click does (the visual check).
    #[cfg(feature = "visual-check")]
    pub(crate) fn offscreen_open_pane_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(spot) = self.focused_spot() {
            self.open_pane_menu(spot, false, window, cx);
        }
    }

    /// The ⋮ menu's state (tests).
    #[cfg(test)]
    pub(crate) fn pane_menu(&self) -> &PaneMenu {
        &self.pane_menu
    }
}
