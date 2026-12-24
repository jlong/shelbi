//! Settings ▸ Navigation (`nav-items-settings`): which views the sidebar's
//! project nav lists, and in what order, over the shared
//! [`NavigationForm`](shelbi_app::settings::navigation::NavigationForm) the
//! TUI's page draws too, on the Settings scaffold (`settings_ui`).
//!
//! ```text
//!  My project                                                    ✓ Saved   ⋯
//!  Navigation
//!
//!  ┌──────────────────────────────────────────────────────────────────────────┐
//!  │ ═  Orchestrator                                                  [■■ on] │
//!  │ ═  Issues                                                        [■■ on] │
//!  │ ═  Documentation                                                 [■■ on] │
//!  │ ═  Changelog                                                     [■■ on] │
//!  │ ═  Jobs & Reminders                                              [off  ] │
//!  └──────────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! Every view has a row, shown or hidden, in the nav's order. A row's
//! handle (two lines, `BARS_2`) drags it, as a reorderable table's does
//! (`settings_ui::table`): the row follows the pointer as a ghost, the
//! accent line shows where it lands, and the drop saves at once, as a
//! switch does. A focused handle moves its row with ⌥↑ / ⌥↓, the workflow
//! Builder's keys. A failed move snaps back and says why, as a failed
//! switch does.
//!
//! The project's config is read off the UI thread through the window's
//! source (`workflow_config`, which carries `nav:`), and read again each
//! time the page is shown. Flipping a switch saves at once through the
//! window's config store (the project's daemon, here or on the far machine);
//! the header's save indicator says Saving… and Saved, and a failed write is
//! a callout under the header. A save that lands tells the window
//! ([`NavigationEvent::Saved`]), which puts the new nav on its sidebar.

use gpui::{
    div, prelude::*, px, AnyElement, App, ClickEvent, Context, CursorStyle, DragMoveEvent, Entity, EventEmitter, FocusHandle,
    KeyDownEvent, Role, ScrollHandle, SharedString, Window,
};
use shelbi_app::settings::navigation::{self as navpage, view_label, NavigationForm, SaveStatus};
use shelbi_app::settings::tracker::UNREADABLE;
use shelbi_app::source::ProjectHandle;
use shelbi_core::NavView;
use shelbi_state::workflow_config::WorkflowConfig;

use super::properties::FileMenu;
use super::settings_nav::SettingsPage;
use super::settings_ui::table::{RowGhost, DROP_LINE, HANDLE_W};
use super::settings_ui::{self as ui, CalloutTone, SaveIndicator};
use super::workflow_builder::focus_ring;
use crate::assets::{heroicon, icons};
use crate::elements::controls;
use crate::theme::style::{self, ButtonKind, ButtonSize};
use crate::theme::Theme;

/// What the page tells the settings view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavigationEvent {
    /// A save landed: the sidebar's nav lists these views now.
    Saved(Vec<NavView>),
}

/// The handle's square (the 16pt icon centered in it).
const HANDLE: f32 = 24.0;

/// A row being dragged by its handle.
#[derive(Debug, Clone)]
pub struct NavDrag {
    view: NavView,
    label: SharedString,
}

/// A change the page saved (a failed write's Retry makes it again).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    /// A switch turned a view on or off.
    Set(NavView, bool),
    /// A view moved to this row.
    Move(NavView, usize),
}

/// The Navigation page.
pub struct NavigationPage {
    /// The page's scroll.
    scroll: ScrollHandle,
    form: NavigationForm,
    handle: ProjectHandle,
    save: Entity<SaveIndicator>,
    menu: FileMenu,
    /// The project's display name (the eyebrow), once read.
    project_label: Option<String>,
    /// The last change (a failed write's Retry makes it again).
    last_change: Option<Change>,
    /// Each view's handle's focus, by its place in [`NavView::ALL`] (the
    /// focus follows the view as it moves).
    handles: Vec<FocusHandle>,
    /// While a row is dragged: it, and the gap it would land in (0 is
    /// above the first row, the row count under the last).
    drop: Option<(NavView, usize)>,
    /// Re-read the config on the next draw (the page was shown again).
    reload: bool,
}

impl EventEmitter<NavigationEvent> for NavigationPage {}

/// A view's row's selector (its switch is `{selector}-switch`).
pub fn view_selector(view: NavView) -> &'static str {
    match view {
        NavView::Orchestrator => "navigation-orchestrator",
        NavView::Issues => "navigation-issues",
        NavView::JobsReminders => "navigation-jobs",
        NavView::Docs => "navigation-docs",
        NavView::Changelog => "navigation-changelog",
    }
}

impl NavigationPage {
    pub fn new(handle: &ProjectHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut page = NavigationPage {
            scroll: ScrollHandle::new(),
            form: NavigationForm::default(),
            handle: handle.clone(),
            save: cx.new(SaveIndicator::new),
            menu: FileMenu::default(),
            project_label: None,
            last_change: None,
            handles: NavView::ALL.iter().map(|_| cx.focus_handle().tab_stop(true)).collect(),
            drop: None,
            reload: false,
        };
        // A test's page never reads the real `~/.shelbi`.
        if !cfg!(test) {
            page.load(window, cx);
        }
        page
    }

    /// Read the project's config off the UI thread and show its nav.
    pub fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.handle.source.clone();
        let read = cx.background_executor().spawn(async move { source.workflow_config() });
        cx.spawn_in(window, async move |this, cx| {
            let config = read.await;
            this.update(cx, |this, cx| this.loaded(config, cx)).ok();
        })
        .detach();
    }

    /// The config was read (a test or a visual frame hands it in).
    pub fn loaded(&mut self, config: Result<WorkflowConfig, String>, cx: &mut Context<Self>) {
        if let Ok(c) = &config {
            self.menu.set_file(c.project_path());
            self.project_label = c.properties().label.clone();
        }
        self.form.load(config);
        cx.notify();
    }

    /// The page's scroll, which the window's scrolling keys move.
    pub fn scroll(&self) -> &ScrollHandle {
        &self.scroll
    }

    /// Re-read the config when next drawn (the page was shown again), and
    /// forget the last visit's save outcome. A test's page reads no disk
    /// unless told to.
    pub fn reload_when_drawn(&mut self) {
        self.form.clear_status();
        self.menu.clear_error();
        self.reload = !cfg!(test);
    }

    #[cfg(test)]
    pub fn form(&self) -> &NavigationForm {
        &self.form
    }

    /// The save indicator follows the form's status.
    fn sync_save(&mut self, cx: &mut Context<Self>) {
        let status = self.form.status().clone();
        self.save.update(cx, |s, cx| s.follow(&status, cx));
    }

    /// `view`'s handle's focus.
    pub fn handle(&self, view: NavView) -> &FocusHandle {
        let i = NavView::ALL.iter().position(|v| *v == view).unwrap_or(0);
        &self.handles[i]
    }

    /// Turn `view` on or off and save it off the UI thread.
    pub fn set(&mut self, view: NavView, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        let config = self.form.set(view, on);
        self.commit(config, Change::Set(view, on), window, cx);
    }

    /// Move `view` to row `to` and save it off the UI thread.
    pub fn move_to(&mut self, view: NavView, to: usize, window: &mut Window, cx: &mut Context<Self>) {
        let config = self.form.move_to(view, to);
        self.commit(config, Change::Move(view, to), window, cx);
    }

    /// Move `view` one row up or down (⌥↑ / ⌥↓ on its handle).
    fn step(&mut self, view: NavView, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(from) = self.form.rows().iter().position(|v| *v == view) else { return };
        let to = if down { from + 1 } else { from.saturating_sub(1) };
        if to != from && to < self.form.rows().len() {
            self.move_to(view, to, window, cx);
        }
    }

    /// A key on `view`'s focused handle: ⌥↑ / ⌥↓ move its row.
    fn handle_key(&mut self, view: NavView, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        if !k.modifiers.alt || k.modifiers.platform || k.modifiers.control || k.modifiers.shift {
            return;
        }
        let down = match k.key.as_str() {
            "up" => false,
            "down" => true,
            _ => return,
        };
        cx.stop_propagation();
        self.step(view, down, window, cx);
    }

    /// A dragged `view` is over the gap `slot`: the drop line moves there.
    fn drag_over(&mut self, view: NavView, slot: usize, window: &mut Window, cx: &mut Context<Self>) {
        // The open hand closes while the row is carried.
        if cx.active_drag_cursor_style() != Some(CursorStyle::ClosedHand) {
            cx.set_active_drag_cursor_style(CursorStyle::ClosedHand, window);
        }
        if self.drop != Some((view, slot)) {
            self.drop = Some((view, slot));
            cx.notify();
        }
    }

    /// The gap a drag would land `view` in, when landing there moves it.
    fn drop_gap(&self, cx: &App) -> Option<usize> {
        let (view, slot) = self.drop.filter(|_| cx.has_active_drag())?;
        let from = self.form.rows().iter().position(|v| *v == view)?;
        (slot != from && slot != from + 1).then_some(slot)
    }

    /// `view` was dropped on the list: it lands in the gap the line shows.
    fn drop_dragged(&mut self, view: NavView, window: &mut Window, cx: &mut Context<Self>) {
        let Some((dragged, slot)) = self.drop.take() else { return };
        if dragged != view {
            return;
        }
        let Some(from) = self.form.rows().iter().position(|v| *v == view) else { return };
        // The gap counts the dragged row itself: a gap under it is one row
        // higher once it's lifted out.
        let to = if slot > from { slot - 1 } else { slot };
        cx.notify();
        if to != from {
            self.move_to(view, to, window, cx);
        }
    }

    /// Save `config` (`None`: the form refused the change) off the UI
    /// thread.
    fn commit(&mut self, config: Option<WorkflowConfig>, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        let Some(config) = config else {
            return;
        };
        self.last_change = Some(change);
        self.sync_save(cx);
        cx.notify();
        let store = self.handle.clone();
        let save = cx.background_executor().spawn(async move { navpage::save(&store, &config) });
        cx.spawn_in(window, async move |this, cx| {
            let done: Result<WorkflowConfig, String> = save.await;
            this.update(cx, |this, cx| {
                let views = done.as_ref().ok().map(WorkflowConfig::nav);
                this.form.saved_result(done);
                this.sync_save(cx);
                if let Some(views) = views {
                    cx.emit(NavigationEvent::Saved(views));
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Retry a failed write: read the file again (a write refused as stale
    /// needs its new hash), then make the change again.
    fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(change) = self.last_change else { return };
        let source = self.handle.source.clone();
        let read = cx.background_executor().spawn(async move { source.workflow_config() });
        cx.spawn_in(window, async move |this, cx| {
            let config = read.await;
            this.update_in(cx, |this, window, cx| {
                this.loaded(config, cx);
                match change {
                    Change::Set(view, on) => this.set(view, on, window, cx),
                    Change::Move(view, to) => this.move_to(view, to, window, cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// The eyebrow: the project's name (its ID until the YAML reads), with
    /// its host for a remote project.
    fn eyebrow(&self) -> String {
        let key = self.handle.key();
        ui::eyebrow(self.project_label.as_deref().unwrap_or(&key.name), key.host())
    }

    /// The callouts under the header: the YAML didn't read, the last write
    /// failed, the YAML didn't open.
    fn callouts(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = Vec::new();
        let file = self.menu.file_name();
        if let Some(e) = self.form.unreadable() {
            let retry = style::button("navigation-retry-read", "Retry", ButtonKind::Secondary, ButtonSize::Small, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.load(window, cx)));
            let message = file.as_ref().map_or_else(|| UNREADABLE.to_string(), |f| format!("Couldn't read {f}."));
            out.push(
                ui::callout("navigation-unreadable", CalloutTone::Error, message, theme)
                    .detail(e.to_string())
                    .action(retry)
                    .into_any_element(),
            );
        }
        if let SaveStatus::Failed(e) = self.form.status() {
            // A failed write puts the switch (or the order) back on the
            // file's; Retry makes the change again.
            let retry = style::button("navigation-retry-save", "Retry", ButtonKind::Secondary, ButtonSize::Small, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.retry(window, cx)));
            let message = match &file {
                Some(f) => format!("Couldn't save {f}."),
                None => "Couldn't save the project's settings.".to_string(),
            };
            out.push(
                ui::callout("navigation-save-error", CalloutTone::Error, message, theme)
                    .detail(e.clone())
                    .action(retry)
                    .into_any_element(),
            );
        }
        out.extend(self.menu.callout("navigation", theme));
        out
    }

    /// The views' card: a row per view in the nav's order, its handle on
    /// the left and its switch on the right.
    fn views(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // No flip or move until the file reads; a change being saved shows
        // at once but takes no other.
        let disabled = !self.form.has_config();
        let rows = self.form.rows();
        let last = rows.len().saturating_sub(1);
        let gap = self.drop_gap(cx);
        let mut card = ui::card("navigation-views", theme);
        for (i, view) in rows.into_iter().enumerate() {
            let on = self.form.is_on(view);
            let id = view_selector(view);
            let label: SharedString = view_label(view).into();
            let switch = div()
                .id(SharedString::from(format!("{id}-switch")))
                .debug_selector(move || format!("{id}-switch"))
                .role(Role::Switch)
                .aria_label(label.clone())
                .aria_toggled(if on { gpui::Toggled::True } else { gpui::Toggled::False })
                .when(!disabled, |d| {
                    d.cursor_pointer().on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.set(view, !on, window, cx)
                    }))
                })
                .child(controls::switch(format!("{id}-switch"), on, theme));
            let row = ui::row_inline(id, label.clone(), theme)
                .leading(self.render_handle(view, label, disabled, theme, window, cx))
                .control(switch)
                .disabled(disabled);
            let line = |top: bool| {
                div()
                    .debug_selector(move || format!("{id}-drop-line"))
                    .absolute()
                    .left_0()
                    .right_0()
                    .h(px(DROP_LINE))
                    .bg(theme.accent)
                    .when(top, |d| d.top_0())
                    .when(!top, |d| d.bottom_0())
            };
            let slot = div()
                .id(SharedString::from(format!("{id}-slot")))
                .relative()
                .w_full()
                .child(row)
                .when(gap == Some(i), |d| d.child(line(true)))
                .when(i == last && gap == Some(i + 1), |d| d.child(line(false)));
            let slot = if disabled {
                slot
            } else {
                slot.on_drag_move(cx.listener(move |this, e: &DragMoveEvent<NavDrag>, window, cx| {
                    let at = e.event.position;
                    if !e.bounds.contains(&at) {
                        return;
                    }
                    // The upper half lands above the row, the lower below.
                    let gap = if at.y < e.bounds.center().y { i } else { i + 1 };
                    let view = e.drag(cx).view;
                    this.drag_over(view, gap, window, cx);
                }))
                .on_drop(cx.listener(move |this, drag: &NavDrag, window, cx| this.drop_dragged(drag.view, window, cx)))
            };
            card = card.child(slot);
        }
        ui::section("navigation-section", theme).child(card).into_any_element()
    }

    /// `view`'s drag handle: two lines in the icon color, a grab cursor, a
    /// focus ring when focused (⌥↑ / ⌥↓ move the row).
    fn render_handle(
        &self,
        view: NavView,
        label: SharedString,
        disabled: bool,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = view_selector(view);
        let focus = self.handle(view);
        // The ring stays off while a row is dragged (pressing the handle
        // focuses it).
        let focused = focus.is_focused(window) && !cx.has_active_drag();
        div()
            .id(SharedString::from(format!("{id}-handle")))
            .debug_selector(move || format!("{id}-handle"))
            .role(Role::Button)
            .aria_label(SharedString::from(format!("Move {label}")))
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(HANDLE))
            .when(!disabled, |d| {
                d.track_focus(focus)
                    .cursor_grab()
                    .on_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| this.handle_key(view, e, window, cx)))
                    .on_drag(NavDrag { view, label }, |drag: &NavDrag, _, _, cx: &mut App| {
                        let label = drag.label.clone();
                        cx.new(|_| RowGhost(label))
                    })
            })
            .child(heroicon(icons::BARS_2).size(px(HANDLE_W)).text_color(theme.icon))
            .when(focused, |d| d.children(focus_ring(HANDLE, 4.0, theme)))
            .into_any_element()
    }
}

impl Render for NavigationPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        if std::mem::take(&mut self.reload) {
            self.load(window, cx);
        }
        let mut page = ui::page("settings-navigation", self.eyebrow(), SettingsPage::Navigation.label(), &theme)
            .track_scroll(&self.scroll)
            .save_indicator(self.save.clone());
        if let Some(menu) = self.menu.render(
            "settings-navigation",
            "settings-navigation-menu-panel",
            &self.handle.link,
            &theme,
            cx,
            |p: &mut Self| &mut p.menu,
        ) {
            page = page.menu(menu);
        }
        for c in self.callouts(&theme, cx) {
            page = page.callout(c);
        }
        // A drag that ended off the list leaves no line behind.
        if !cx.has_active_drag() {
            self.drop = None;
        }
        page.child(self.views(&theme, window, cx))
    }
}
