//! Settings ▸ Orchestrator (`awareness-setting`, redesigned in
//! `settings-redesign-c08`): how events reach the project's orchestrator,
//! over the shared
//! [`OrchestratorForm`](shelbi_app::settings::orchestrator::OrchestratorForm)
//! the TUI's page draws too, on the Settings scaffold (`settings_ui`).
//!
//! ```text
//!  My project                                                    ✓ Saved   ⋯
//!  Orchestrator
//!
//!  Event delivery
//!  How the orchestrator learns that something happened.
//!  ┌──────────────────────────────────────────────────────────────────────────┐
//!  │ ( ) Heartbeat                                                            │
//!  │     Checks in on a timer.                                                │
//!  └──────────────────────────────────────────────────────────────────────────┘
//!  ┌──────────────────────────────────────────────────────────────────────────┐
//!  │ (●) Awareness                                                            │
//!  │     The default. Wakes only for board changes, reminders, finished jobs  │
//!  │     and overdue tasks.                                                   │
//!  └──────────────────────────────────────────────────────────────────────────┘
//!  Takes effect when the orchestrator restarts.          [Restart orchestrator]
//! ```
//!
//! The project's config is read off the UI thread through the window's
//! source (`workflow_config`, which carries `orchestrator.awareness:`), and
//! read again each time the page is shown. Picking an option saves it at
//! once through the window's config store (the project's daemon, here or on
//! the far machine); the header's save indicator says Saving… and Saved, and
//! a failed write is a callout under the header. Restart orchestrator asks
//! the project's daemon to hand off and replace the orchestrator session,
//! workers left running: the button says Restarting… while it runs,
//! "Orchestrator restarted." takes the footnote's place for 3s, and a
//! failure is a callout.

use std::sync::Arc;
use std::time::Duration;

use gpui::{div, prelude::*, px, AnyElement, ClickEvent, Context, Entity, FocusHandle, Role, ScrollHandle, Task, Window};
use shelbi_app::settings::orchestrator::{
    self as orch, mode_label, OrchestratorForm, RestartStatus, SaveStatus, APPLIES_NOTE,
    EVENT_DELIVERY_HELP, EVENT_DELIVERY_LABEL, MODES, RESTARTED, RESTARTING_LABEL, RESTART_FAILED, RESTART_LABEL,
};
use shelbi_app::settings::tracker::UNREADABLE;
use shelbi_app::source::ProjectHandle;
use shelbi_core::AwarenessMode;
use shelbi_state::workflow_config::WorkflowConfig;

use super::properties::FileMenu;
use super::settings_nav::SettingsPage;
use super::settings_ui::{self as ui, CalloutTone, SaveIndicator};
use crate::elements::option_list::{option_list, OptionItem};
use crate::elements::spinner;
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

/// How long "Orchestrator restarted." holds the footnote's place.
pub const RESTARTED_FOR: Duration = Duration::from_secs(3);
/// The spinner in the Restart button while it runs.
const BUTTON_SPINNER: f32 = 12.0;

/// Restarts a project's orchestrator (blocking; run off the UI thread):
/// [`orch::restart`] through the window's link, a recorder under test.
pub type Restarter = Arc<dyn Fn(&ProjectHandle) -> Result<(), String> + Send + Sync>;

/// The Orchestrator page.
pub struct OrchestratorPage {
    /// The page's scroll.
    scroll: ScrollHandle,
    form: OrchestratorForm,
    handle: ProjectHandle,
    restarter: Restarter,
    save: Entity<SaveIndicator>,
    menu: FileMenu,
    /// The option list's keyboard focus (↑ / ↓ move the pick).
    modes_focus: FocusHandle,
    /// "Orchestrator restarted." is showing in the footnote's place.
    restarted: bool,
    restarted_timer: Option<Task<()>>,
    /// The project's display name (the eyebrow), once read.
    project_label: Option<String>,
    /// The last mode picked (a failed write's Retry picks it again).
    last_pick: Option<AwarenessMode>,
    /// Re-read the config on the next draw (the page was shown again).
    reload: bool,
}

/// A mode's option card's selector (its radio dot is `{selector}-dot`).
pub fn mode_selector(mode: AwarenessMode) -> &'static str {
    match mode {
        AwarenessMode::Heartbeat => "orchestrator-mode-heartbeat",
        AwarenessMode::Awareness => "orchestrator-mode-awareness",
    }
}

impl OrchestratorPage {
    pub fn new(handle: &ProjectHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut page = OrchestratorPage {
            scroll: ScrollHandle::new(),
            form: OrchestratorForm::default(),
            handle: handle.clone(),
            restarter: Arc::new(|handle: &ProjectHandle| orch::restart(handle.name(), Some(&handle.link))),
            save: cx.new(SaveIndicator::new),
            menu: FileMenu::default(),
            modes_focus: cx.focus_handle().tab_stop(true),
            restarted: false,
            restarted_timer: None,
            project_label: None,
            last_pick: None,
            reload: false,
        };
        // A test's page never reads the real `~/.shelbi`.
        if !cfg!(test) {
            page.load(window, cx);
        }
        page
    }

    /// Read the project's config off the UI thread and show its mode.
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
    /// forget the last visit's save and restart outcomes. A test's page
    /// reads no disk unless told to.
    pub fn reload_when_drawn(&mut self) {
        self.form.clear_status();
        self.menu.clear_error();
        self.restarted = false;
        self.restarted_timer = None;
        self.reload = !cfg!(test);
    }

    #[cfg(test)]
    pub fn form(&self) -> &OrchestratorForm {
        &self.form
    }

    /// Restart through `restarter` instead (a test's recorder).
    #[cfg(test)]
    pub fn set_restarter(&mut self, restarter: Restarter) {
        self.restarter = restarter;
    }

    /// Whether the header's ⋯ menu is open.
    #[cfg(test)]
    pub fn menu_open(&self) -> bool {
        self.menu.is_open()
    }

    /// Whether "Orchestrator restarted." shows.
    #[cfg(test)]
    pub fn restarted_shown(&self) -> bool {
        self.restarted
    }

    /// Hold the page mid-restart, or after a failed one (a visual state).
    #[cfg(feature = "visual-check")]
    pub(crate) fn offscreen_restart(&mut self, result: Option<Result<(), String>>, cx: &mut Context<Self>) {
        self.form.begin_restart();
        if let Some(result) = result {
            self.form.restart_result(result);
        }
        cx.notify();
    }

    /// The save indicator follows the form's status.
    fn sync_save(&mut self, cx: &mut Context<Self>) {
        let status = self.form.status().clone();
        self.save.update(cx, |s, cx| s.follow(&status, cx));
    }

    /// Pick `mode` and save it off the UI thread.
    fn choose(&mut self, mode: AwarenessMode, window: &mut Window, cx: &mut Context<Self>) {
        let Some(config) = self.form.choose(mode) else {
            return;
        };
        self.last_pick = Some(mode);
        self.sync_save(cx);
        cx.notify();
        let store = self.handle.clone();
        let save = cx.background_executor().spawn(async move { orch::save(&store, &config) });
        cx.spawn_in(window, async move |this, cx| {
            let done: Result<WorkflowConfig, String> = save.await;
            this.update(cx, |this, cx| {
                this.form.saved_result(done);
                this.sync_save(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Retry a failed write: read the file again (a write refused as stale
    /// needs its new hash), then pick what was picked.
    fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mode) = self.last_pick else { return };
        let source = self.handle.source.clone();
        let read = cx.background_executor().spawn(async move { source.workflow_config() });
        cx.spawn_in(window, async move |this, cx| {
            let config = read.await;
            this.update_in(cx, |this, window, cx| {
                this.loaded(config, cx);
                this.choose(mode, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Restart the orchestrator off the UI thread.
    fn restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.form.begin_restart() {
            return;
        }
        self.restarted = false;
        self.restarted_timer = None;
        cx.notify();
        let handle = self.handle.clone();
        let restarter = self.restarter.clone();
        let run = cx.background_executor().spawn(async move { restarter(&handle) });
        cx.spawn_in(window, async move |this, cx| {
            let done = run.await;
            this.update(cx, |this, cx| {
                let ok = done.is_ok();
                this.form.restart_result(done);
                if ok {
                    this.restarted = true;
                    this.restarted_timer = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(RESTARTED_FOR).await;
                        let _ = this.update(cx, |this, cx| {
                            this.restarted = false;
                            this.restarted_timer = None;
                            cx.notify();
                        });
                    }));
                }
                cx.notify();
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
    /// failed, the restart failed, the YAML didn't open.
    fn callouts(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = Vec::new();
        let file = self.menu.file_name();
        if let Some(e) = self.form.unreadable() {
            let retry = style::button("orchestrator-retry-read", "Retry", ButtonKind::Secondary, ButtonSize::Small, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.load(window, cx)));
            let message = file.as_ref().map_or_else(|| UNREADABLE.to_string(), |f| format!("Couldn't read {f}."));
            out.push(
                ui::callout("orchestrator-unreadable", CalloutTone::Error, message, theme)
                    .detail(e.to_string())
                    .action(retry)
                    .into_any_element(),
            );
        }
        if let SaveStatus::Failed(e) = self.form.status() {
            // A failed write puts the option back on the file's; Retry picks
            // it again.
            let retry = style::button("orchestrator-retry-save", "Retry", ButtonKind::Secondary, ButtonSize::Small, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.retry(window, cx)));
            let message = match &file {
                Some(f) => format!("Couldn't save {f}."),
                None => "Couldn't save the project's settings.".to_string(),
            };
            out.push(
                ui::callout("orchestrator-save-error", CalloutTone::Error, message, theme)
                    .detail(e.clone())
                    .action(retry)
                    .into_any_element(),
            );
        }
        if let RestartStatus::Failed(e) = self.form.restart_status() {
            out.push(
                ui::callout("orchestrator-restart-error", CalloutTone::Error, RESTART_FAILED, theme)
                    .detail(shelbi_app::settings::workspace_form::sentence(e))
                    .into_any_element(),
            );
        }
        out.extend(self.menu.callout("orchestrator", theme));
        out
    }

    /// Event delivery: the option list, then the footnote row (the note on
    /// the left, Restart orchestrator on the right, on its line).
    fn event_delivery(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let current = self.form.mode();
        let options = MODES
            .iter()
            .map(|mode| OptionItem::new(mode_label(*mode)).description(self.form.description(*mode)).id(mode_selector(*mode)))
            .collect();
        let selected = MODES.iter().position(|m| *m == current).unwrap_or(0);
        let this = cx.entity().downgrade();
        let list = option_list("orchestrator-modes", options, selected, theme)
            .focus(&self.modes_focus)
            // No pick until the file reads; a pick being saved keeps the
            // list's look (the pick shows at once) but takes no other.
            .disabled(!self.form.has_config())
            .on_select(move |ix, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    if let Some(mode) = MODES.get(ix).copied() {
                        this.choose(mode, window, cx);
                    }
                });
            });
        let list = div()
            .id("orchestrator-event-delivery-group")
            .role(Role::RadioGroup)
            .aria_label(EVENT_DELIVERY_LABEL)
            .child(list);

        let restarting = self.form.restarting();
        let restart = if restarting {
            let color = style::button_colors(ButtonKind::Secondary, theme).text;
            let spin = spinner::spinner_sized("orchestrator-restart-spinner", color, BUTTON_SPINNER);
            style::pending_button("orchestrator-restart", RESTARTING_LABEL, spin, ButtonKind::Secondary, ButtonSize::Small, theme)
        } else {
            style::button("orchestrator-restart", RESTART_LABEL, ButtonKind::Secondary, ButtonSize::Small, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.restart(window, cx)))
        }
        .role(Role::Button)
        .aria_label(RESTART_LABEL);
        let note = if self.restarted {
            div().debug_selector(|| "orchestrator-restart-status".into()).child(RESTARTED)
        } else {
            div().debug_selector(|| "orchestrator-applies".into()).child(APPLIES_NOTE)
        };
        let footnote = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(16.0))
            .w_full()
            .child(note.flex_1().min_w_0().type_style(Type::Small).text_color(theme.muted))
            .child(div().flex_none().child(restart));
        ui::section("orchestrator-event-delivery", theme)
            .title(EVENT_DELIVERY_LABEL)
            .description(EVENT_DELIVERY_HELP)
            .child(list)
            .footnote_element(footnote)
            .into_any_element()
    }
}

impl Render for OrchestratorPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        if std::mem::take(&mut self.reload) {
            self.load(window, cx);
        }
        let mut page = ui::page("settings-orchestrator", self.eyebrow(), SettingsPage::Orchestrator.label(), &theme)
            .track_scroll(&self.scroll)
            .save_indicator(self.save.clone());
        if let Some(menu) = self.menu.render(
            "settings-orchestrator",
            "settings-orchestrator-menu-panel",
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
        page.child(self.event_delivery(&theme, cx))
    }
}
