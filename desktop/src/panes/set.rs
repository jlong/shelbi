//! One tab's panes ([`PaneSet`]): its layout, its session panes' views and
//! how each ended, and what the mouse is doing to its dividers.
//!
//! The window owns one per tab (by tab id) for as long as the tab is open,
//! shown or not. The gpui half (creating views, subscribing to them, moving
//! keyboard focus) is the window's (`app_panes.rs`); this is the state it
//! keeps and the questions it answers without a context.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use gpui::{App, Bounds, Entity, FocusHandle, Pixels, Subscription, Window};
use shelbi_app::panes::{self, Axis, DividerPath, Layout, Metrics, PaneContent, PaneId, PaneLaunch, Size, MAX_PANES};
use shelbi_app::session::ShownSessions;

use super::PaneFacts;
use crate::views::session_view::SessionView;

/// One tab's panes. See the module docs.
pub struct PaneSet {
    /// The project the panes' sessions are named after.
    pub(crate) project: String,
    pub(crate) layout: Layout,
    /// Each session pane's runtime.
    pub(crate) sessions: HashMap<PaneId, PaneSession>,
    /// Each pane still choosing: its placeholder's keyboard focus.
    pub(crate) choosing: HashMap<PaneId, FocusHandle>,
    /// One session in one pane at most (catalog row 25).
    pub(crate) shown: ShownSessions,
    /// The load menu's facts, read once off the UI thread.
    pub(crate) facts: Option<PaneFacts>,
    /// Where the split area was laid out last frame, in window coordinates.
    pub(crate) area: Option<Bounds<Pixels>>,
    /// The sizes the layout is solved with: the main pane's minimum and a
    /// session pane's (20 × 5 cells of the current font, plus its insets).
    pub(crate) metrics: Metrics<f32>,
    /// The terminal cell's size at the last layout, in points.
    pub(crate) cell: (f32, f32),
    /// A divider being dragged.
    pub(crate) drag: Option<DividerDrag>,
    /// The last press on a divider, for a double-click.
    pub(crate) divider_press: Option<(DividerPath, Instant)>,
    /// A Close Pane that asked first: the pane, and when it asked.
    pub(crate) close_confirm: Option<(PaneId, Instant)>,
    /// The pane the open load menu is for.
    pub(crate) menu_for: Option<PaneId>,
    /// A split waiting for its directory (and the first time, the facts).
    pub(crate) splitting: bool,
    /// A split whose directory is known, waiting for the split area to be
    /// measured.
    pub(crate) split_waiting: Option<(shelbi_app::panes::SplitDir, PathBuf)>,
    /// Whether the tab shows: its session panes are attached.
    pub(crate) visible: bool,
}

/// A session pane's runtime.
pub struct PaneSession {
    pub(crate) view: Entity<SessionView>,
    pub(crate) launch: PaneLaunch,
    /// When its program started (a quick exit keeps the card).
    pub(crate) started: Instant,
    /// Its program ended and the pane stays: the ended card.
    pub(crate) ended: Option<Ended>,
    /// The ended card's keyboard focus (Return relaunches).
    pub(crate) card_focus: FocusHandle,
    /// Its bell rang while it wasn't focused: its edge flashes until then.
    pub(crate) bell_until: Option<Instant>,
    /// How its session ends when the pane closes.
    pub(crate) end: Arc<dyn Fn() + Send + Sync>,
    pub(crate) end_in_background: bool,
    pub(crate) _events: Subscription,
}

impl PaneSession {
    /// End the session (Close Pane): off the UI thread for the real one.
    pub(crate) fn end_session(&self) {
        let end = self.end.clone();
        if self.end_in_background {
            std::thread::spawn(move || end());
        } else {
            end();
        }
    }
}

/// An ended card's facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    /// How it ended: "exited with status 1".
    pub how: String,
    /// Its last lines on screen.
    pub lines: Vec<String>,
}

/// A divider the mouse holds.
#[derive(Debug, Clone, PartialEq)]
pub struct DividerDrag {
    pub path: DividerPath,
    pub axis: Axis,
}

impl PaneSet {
    /// A project tab's panes: the main pane alone, as every tab was before
    /// panes existed.
    pub fn new(project: &str) -> Self {
        PaneSet {
            project: project.to_string(),
            layout: Layout::project(),
            sessions: HashMap::new(),
            choosing: HashMap::new(),
            shown: ShownSessions::default(),
            facts: None,
            area: None,
            metrics: Metrics::points(Size::new(200.0, 100.0)),
            cell: (0.0, 0.0),
            drag: None,
            divider_press: None,
            close_confirm: None,
            menu_for: None,
            splitting: false,
            split_waiting: None,
            visible: true,
        }
    }

    #[cfg(any(test, feature = "visual-check"))]
    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// Whether the tab has more than its main pane.
    pub fn is_split(&self) -> bool {
        self.layout.len() > 1
    }

    /// Whether another pane fits under [`MAX_PANES`].
    pub fn can_split(&self) -> bool {
        self.layout.len() < MAX_PANES
    }

    /// The split area at the origin, in points: what the layout is solved
    /// in. `None` before the first frame laid it out.
    pub fn area_rect(&self) -> Option<panes::Rect<f32>> {
        let a = self.area?;
        Some(panes::Rect::new(0.0, 0.0, a.size.width.as_f32(), a.size.height.as_f32()))
    }

    /// The focused pane, when it is a session pane.
    pub fn focused_session(&self) -> Option<(&PaneId, &PaneSession)> {
        let id = self.layout.focused();
        self.sessions.get(id).map(|s| (id, s))
    }

    /// Whether the focused pane is the main pane.
    pub fn main_focused(&self) -> bool {
        self.layout.focused_content().is_main()
    }

    /// The keyboard target of pane `id`: its terminal (or its view, until
    /// it attaches), or a choosing pane's placeholder. `None` for the main
    /// pane, whose view the window focuses. An ended card has a focus of
    /// its own, its view being off screen.
    pub fn focus_target(&self, id: &PaneId, cx: &App) -> Option<FocusHandle> {
        if let Some(handle) = self.choosing.get(id) {
            return Some(handle.clone());
        }
        let session = self.sessions.get(id)?;
        if session.ended.is_some() {
            return Some(session.card_focus.clone());
        }
        Some(session.view.read(cx).focus_target(cx))
    }

    /// Whether one of the panes' terminals holds keyboard focus (the window
    /// takes its chords from it in the capture phase).
    pub fn terminal_focused(&self, window: &Window, cx: &App) -> bool {
        self.sessions
            .values()
            .any(|s| s.ended.is_none() && s.view.read(cx).contains_focus(window, cx))
    }

    /// The directory a pane started in, for a split from it when its
    /// session can't say where it is now.
    pub fn start_dir(&self, id: &PaneId) -> Option<PathBuf> {
        self.layout.pane(id).and_then(PaneContent::dir).cloned()
    }

    /// The panes' session names, for the session one pane at most shows.
    pub fn session_name(&self, id: &PaneId) -> String {
        shelbi_app::session::pane_session_name(&self.project, id)
    }

    /// Whether the split area is being measured: the tab is split, or a
    /// split is on its way.
    pub fn measures(&self) -> bool {
        self.is_split() || self.splitting || self.split_waiting.is_some()
    }

    /// Whether the tab's layout has a divider being dragged.
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }
}
