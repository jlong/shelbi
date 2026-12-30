//! A simulator pill's menu: a right-click on the pill opens it at the
//! pointer, over everything. Its rows are the shared model's
//! ([`shelbi_app::panes::sim_pills::menu`]): Open, Take Screenshot and Stop,
//! one the simulator can't do now dimmed with why on hover.
//!
//! It follows the image menu (`views::image_menu`): anchored at the pointer,
//! drawn `deferred`, a press outside it closes it and goes no further, Esc
//! closes it. The window owns it (`ShelbiWindow::sim_pill_menu`) and runs
//! what is picked (`app_sim_pills.rs`).

use gpui::{deferred, div, prelude::*, AnyElement, App, ClickEvent, MouseDownEvent, SharedString, Window};
use shelbi_app::panes::sim_pills::{self, MenuAction};
use shelbi_app::panes::PaneId;
use shelbi_app::view::RunningSim;

use crate::elements::placed::placed;
use crate::theme::style::{self, Anchor};
use crate::theme::Theme;

/// The room between the pointer and the menu (the image menu's).
const CONTEXT_GAP: f32 = 2.0;
/// The menu's debug selector. A row's is `sim-pill-menu-<open|screenshot|stop>`.
pub const MENU: &str = "sim-pill-menu";

/// An open pill menu: the simulator it is for, the pane its pill is under,
/// and where it was asked for.
pub struct SimPillMenu {
    pub sim: RunningSim,
    /// The pane the pill is under (`None`: a page's main pane, not split).
    pub pane: Option<PaneId>,
    pub anchor: Anchor,
}

impl SimPillMenu {
    pub fn new(sim: RunningSim, pane: Option<PaneId>, at: gpui::Point<gpui::Pixels>) -> Self {
        let anchor = Anchor::default();
        anchor.set(Some(gpui::Bounds::new(at, gpui::Size::default())));
        SimPillMenu { sim, pane, anchor }
    }
}

/// A row's selector.
pub fn row_selector(action: MenuAction) -> String {
    format!("{MENU}-{}", action.key())
}

/// The menu at its anchor, over everything (`deferred`). `pick` runs on a
/// click on a row that can be done; `dismiss` on a press anywhere outside the
/// menu, which goes no further.
pub fn render(
    menu: &SimPillMenu,
    theme: &Theme,
    pick: impl Fn(MenuAction, &mut Window, &mut App) + 'static,
    dismiss: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let pick = std::rc::Rc::new(pick);
    let rows = sim_pills::menu(&menu.sim).into_iter().map(|row| {
        let id = row_selector(row.action);
        let item = match row.disabled {
            Some(why) => style::disabled_menu_item(id, theme).tooltip(style::tooltip(why)),
            None => {
                let pick = pick.clone();
                let action = row.action;
                style::menu_item(id, false, theme).on_click(move |_: &ClickEvent, window, cx| pick(action, window, cx))
            }
        };
        item.child(div().flex_1().min_w_0().truncate().child(SharedString::from(row.action.label())))
    });
    let body = style::menu_panel(MENU, style::MENU_WIDTH, theme).children(rows);
    let placed = placed(&menu.anchor, body).gap(CONTEXT_GAP).on_dismiss(dismiss);
    deferred(placed).with_priority(2).into_any_element()
}
