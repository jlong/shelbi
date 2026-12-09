//! Settings ▸ Navigation (`nav-items-settings`): which views the sidebar's
//! project nav lists, over the shared
//! [`NavigationForm`](shelbi_app::settings::navigation::NavigationForm) the
//! TUI's page draws too, on the Settings scaffold (`settings_ui`).
//!
//! ```text
//!  My project                                                    ✓ Saved   ⋯
//!  Navigation
//!  Choose which views show in the sidebar. Hidden views stay in the
//!  command palette.
//!  ┌──────────────────────────────────────────────────────────────────────────┐
//!  │ Orchestrator                                                     [■■ on] │
//!  │ Issues                                                           [■■ on] │
//!  │ Jobs & Reminders                                                 [off  ] │
//!  │ Documentation (Wiki)                                             [off  ] │
//!  │ Changelog                                                        [■■ on] │
//!  └──────────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! The project's config is read off the UI thread through the window's
//! source (`workflow_config`, which carries `nav:`), and read again each
//! time the page is shown. Flipping a switch saves at once through the
//! window's config store (the project's daemon, here or on the far machine);
//! the header's save indicator says Saving… and Saved, and a failed write is
//! a callout under the header. A save that lands tells the window
//! ([`NavigationEvent::Saved`]), which puts the new nav on its sidebar.

use gpui::{div, prelude::*, AnyElement, ClickEvent, Context, Entity, EventEmitter, Role, SharedString, Window};
use shelbi_app::settings::navigation::{self as navpage, view_label, NavigationForm, SaveStatus, HELP, VIEWS};
use shelbi_app::settings::tracker::UNREADABLE;
use shelbi_app::source::ProjectHandle;
use shelbi_core::NavView;
use shelbi_state::workflow_config::WorkflowConfig;

use super::properties::FileMenu;
use super::settings_nav::SettingsPage;
use super::settings_ui::{self as ui, CalloutTone, SaveIndicator};
use crate::elements::controls;
use crate::theme::style::{self, ButtonKind, ButtonSize};
use crate::theme::Theme;

/// What the page tells the settings view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavigationEvent {
    /// A save landed: the sidebar's nav lists these views now.
    Saved(Vec<NavView>),
}

/// The Navigation page.
pub struct NavigationPage {
    form: NavigationForm,
    handle: ProjectHandle,
    save: Entity<SaveIndicator>,
    menu: FileMenu,
    /// The project's display name (the eyebrow), once read.
    project_label: Option<String>,
    /// The last flip (a failed write's Retry makes it again).
    last_flip: Option<(NavView, bool)>,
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
            form: NavigationForm::default(),
            handle: handle.clone(),
            save: cx.new(SaveIndicator::new),
            menu: FileMenu::default(),
            project_label: None,
            last_flip: None,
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

    /// Turn `view` on or off and save it off the UI thread.
    pub fn set(&mut self, view: NavView, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(config) = self.form.set(view, on) else {
            return;
        };
        self.last_flip = Some((view, on));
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
    /// needs its new hash), then flip what was flipped.
    fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((view, on)) = self.last_flip else { return };
        let source = self.handle.source.clone();
        let read = cx.background_executor().spawn(async move { source.workflow_config() });
        cx.spawn_in(window, async move |this, cx| {
            let config = read.await;
            this.update_in(cx, |this, window, cx| {
                this.loaded(config, cx);
                this.set(view, on, window, cx);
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
            // A failed write puts the switch back on the file's; Retry
            // flips it again.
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

    /// The views' card: a row per view, its switch on the right.
    fn views(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        // No flip until the file reads; a flip being saved shows at once
        // but takes no other.
        let disabled = !self.form.has_config();
        let mut card = ui::card("navigation-views", theme);
        for view in VIEWS {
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
                .child(controls::switch(on, theme));
            card = card.child(ui::row_inline(id, label, theme).control(switch).disabled(disabled));
        }
        ui::section("navigation-section", theme).child(card).into_any_element()
    }
}

impl Render for NavigationPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        if std::mem::take(&mut self.reload) {
            self.load(window, cx);
        }
        let mut page = ui::page("settings-navigation", self.eyebrow(), SettingsPage::Navigation.label(), &theme)
            .description(HELP)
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
        page.child(self.views(&theme, cx))
    }
}
