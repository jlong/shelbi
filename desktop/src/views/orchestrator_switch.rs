//! Switch provider (`orchestrator-provider-switch`, every agent session
//! since `agent-provider-switcher`): the button at the left of a session's
//! header (the Orchestrator view, a working workspace, a review:
//! [`agent_header`]) names what that session runs on (`Claude Code · Opus`);
//! a click on it, or for the orchestrator the palette's Switch Orchestrator
//! Provider, opens the panel under it, over the view:
//!
//! ```text
//!  Claude Code · Opus ⌃⌄                                       ⋮
//!   ┌ Switch provider for alpha (Developer) ───────────────────┐
//!   │ Harness   [ Codex  OpenAI                            ▾ ] │
//!   │ Model     [ GPT-5                                    ▾ ] │
//!   │ Apply to  (•) This session   ( ) Developer default       │
//!   │ Codex reads this conversation (without tool output) and  │
//!   │ continues the issue. Other sessions keep running.        │
//!   │ ◌ Starting Codex…                                         │
//!   │                           [ Cancel ]  [ Switch & reload ] │
//!   └──────────────────────────────────────────────────────────┘
//! ```
//!
//! [`SwitchState`] (shared with the TUI's dialog, in
//! `shelbi_app::orchestrator_switch`) holds the choice, the phase and the
//! words; this view paints its model with the onboarding's Harness and
//! Model pickers (`harness_picker`) and runs the switch through
//! [`SwitchRunner`] on the background executor, folding the daemon's phase
//! lines in as they come. A switch that landed closes the panel and the
//! window flashes it ([`SwitchEvent::Switched`]); the chat reattaches to
//! the new session by itself. A failure stays up with the daemon's message
//! (it put the previous runner back), Keep <previous> and Try again.
//!
//! Opening the panel asks the project's daemon about the live session
//! ([`SwitchAsker`]): the body says whether the new provider reads its
//! conversation or it writes a handoff. One that can do neither, being out of
//! usage, gets a warning callout, and the button reads Switch without handoff; a
//! running switch offers that button too while it waits for a turn or a handoff.
//!
//! One panel per session: the window builds one for the orchestrator and
//! one for the worker session it shows, never reusing another project's or
//! another workspace's ([`SwitchPanel::target`]).
//!
//! Keys while it's open: Esc closes an open menu, else the panel (not while
//! a switch runs); Return presses Switch & reload (never the running
//! switch's Switch without handoff: a second Return mustn't drop it).

use std::sync::Arc;

use gpui::{
    div, prelude::*, px, App, ClickEvent, Context, Div, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent, Role,
    SharedString, Toggled, Window,
};
use shelbi_app::orchestrator_switch::{
    self as model, Press, SwitchAsk, SwitchJob, SwitchReply, SwitchState, Target, HARNESS_LABEL, MODEL_LABEL,
    SCOPE_LABEL,
};
use shelbi_app::source::{ProjectHandle, ProjectKey, ProjectLink};
use shelbi_app::view::OrchestratorSwitchModel;
use shelbi_core::RunnerKind;
use shelbi_proto::control::SwitchScope;

pub use super::harness_picker::Menu;
use super::harness_picker::{self as pickers, watch_runner_models, CustomModel, Fields, Handlers, Host};
use super::settings_ui::{callout, CalloutTone};
use super::workflow_editor::error_line;
use crate::assets::{icons, PaneIcon};
use crate::elements::{option_list, spinner};
use crate::panes::header::{self, PaneHeader};
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

/// The panel's width, inset and corners (New task's dialog's).
pub const PANEL_W: f32 = 520.0;
const PADDING: f32 = 32.0;
const RADIUS: f32 = 12.0;
/// Where the panel opens: in line with the header's button, 4px under it.
const PANEL_LEFT: f32 = 8.0;
const PANEL_TOP: f32 = 44.0;

/// Runs a switch through the window's link, handing each phase line the
/// daemon reports to its progress, blocking: [`model::run`], or a test's.
pub type SwitchRunner = Arc<dyn Fn(&ProjectLink, &SwitchJob, &mut dyn FnMut(&str)) -> Result<(), String> + Send + Sync>;

/// The [`SwitchRunner`] the panel switches through, as a gpui global when a
/// test sets one; otherwise the live one.
#[derive(Clone)]
pub struct SwitchRunnerGlobal(pub SwitchRunner);

impl gpui::Global for SwitchRunnerGlobal {}

/// Asks the project's daemon about the session through the window's link,
/// blocking: [`model::ask`], or a test's.
pub type SwitchAsker = Arc<dyn Fn(&ProjectLink, &SwitchAsk) -> SwitchReply + Send + Sync>;

/// The [`SwitchAsker`] a test sets, as [`SwitchRunnerGlobal`].
#[derive(Clone)]
pub struct SwitchAskerGlobal(pub SwitchAsker);

impl gpui::Global for SwitchAskerGlobal {}

/// What the panel tells the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchEvent {
    /// Closed without switching: the keyboard goes back to the chat.
    Closed,
    /// The switch landed: the line the window flashes.
    Switched(String),
}

/// What a session runs on, for its header, and while open the panel.
pub struct SwitchPanel {
    handle: ProjectHandle,
    state: SwitchState,
    focus: FocusHandle,
    menu: Option<Menu>,
    menu_anchor: style::Anchor,
    custom_model: Option<CustomModel>,
    watching_models: Option<RunnerKind>,
    runner: SwitchRunner,
    asker: SwitchAsker,
}

impl EventEmitter<SwitchEvent> for SwitchPanel {}

impl Focusable for SwitchPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl SwitchPanel {
    /// The panel for the project `handle` reaches; what it names is read off
    /// the UI thread.
    pub fn new(handle: ProjectHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::for_target(handle, Target::Orchestrator, window, cx)
    }

    /// The panel for `target`'s session in the project `handle` reaches.
    pub fn for_target(handle: ProjectHandle, target: Target, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let runner = cx.try_global::<SwitchRunnerGlobal>().map(|g| g.0.clone()).unwrap_or_else(live_runner);
        let asker = cx.try_global::<SwitchAskerGlobal>().map(|g| g.0.clone()).unwrap_or_else(live_asker);
        let panel = SwitchPanel {
            state: SwitchState::for_target(&handle.link.key().name, target),
            handle,
            focus: cx.focus_handle(),
            menu: None,
            menu_anchor: Default::default(),
            custom_model: None,
            watching_models: None,
            runner,
            asker,
        };
        panel.read(window, cx);
        panel
    }

    /// Read the project's agents again (opening, after a switch).
    fn read(&self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.handle.source.clone();
        let read = cx.background_executor().spawn(async move { model::load(&*source) });
        cx.spawn_in(window, async move |this, cx| {
            let config = read.await;
            this.update(cx, |this, cx| {
                this.state.loaded(config);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Look at the live session: is it out of usage?
    fn check(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(question) = self.state.check() {
            self.ask(question, window, cx);
        }
    }

    fn ask(&self, question: SwitchAsk, window: &mut Window, cx: &mut Context<Self>) {
        let asker = self.asker.clone();
        let link = self.handle.link.clone();
        let asked = question.clone();
        let reply = cx.background_executor().spawn(async move { asker(&link, &asked) });
        cx.spawn_in(window, async move |this, cx| {
            let reply = reply.await;
            this.update(cx, |this, cx| {
                this.state.answered(&question, reply);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The project this panel reads and switches.
    pub fn project(&self) -> &ProjectKey {
        self.handle.key()
    }

    /// The session this panel switches.
    pub fn target(&self) -> &Target {
        self.state.target()
    }

    /// The shown session moved on (its workspace took another issue or
    /// agent): a closed panel follows it, reading what it runs on again.
    pub fn set_target(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        if &target == self.state.target() {
            return;
        }
        self.state.set_target(target);
        self.read(window, cx);
        cx.notify();
    }

    /// What the session's terminal, once attached, turned out to run.
    pub fn set_attached(&mut self, runner: Option<RunnerKind>, cx: &mut Context<Self>) {
        if self.state.set_attached(runner) {
            cx.notify();
        }
    }

    #[cfg(any(test, feature = "visual-check"))]
    pub fn state(&self) -> &SwitchState {
        &self.state
    }

    /// Ask through the [`SwitchAskerGlobal`] set since this panel was built.
    #[cfg(test)]
    pub fn use_asker_of(&mut self, cx: &App) {
        self.asker = cx.global::<SwitchAskerGlobal>().0.clone();
    }

    /// Hold a switch mid-run (the test runner finishes at once;
    /// `--visual-figma` draws it).
    #[cfg(any(test, feature = "visual-check"))]
    pub fn state_mut(&mut self) -> &mut SwitchState {
        &mut self.state
    }

    /// Whether the open panel, or a field in it, has the keyboard.
    pub fn has_keys(&self, window: &Window, cx: &App) -> bool {
        self.state.is_open() && self.focus.contains_focused(window, cx)
    }

    /// Open the panel (the header's button, the palette), the keyboard on it.
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.state.is_open() {
            self.menu = None;
            self.custom_model = None;
            self.state.open();
            self.read(window, cx);
            self.check(window, cx);
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Cancel / Keep / Esc: close, unless a switch is running.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.state.busy() {
            return;
        }
        self.menu = None;
        self.custom_model = None;
        self.state.close();
        cx.emit(SwitchEvent::Closed);
        cx.notify();
    }

    pub fn select_runner(&mut self, kind: RunnerKind, cx: &mut Context<Self>) {
        self.menu = None;
        self.custom_model = None;
        self.state.select_runner(kind);
        cx.notify();
    }

    pub fn select_model(&mut self, model: Option<String>, cx: &mut Context<Self>) {
        self.menu = None;
        self.custom_model = None;
        self.state.select_model(model.as_deref());
        cx.notify();
    }

    fn open_custom_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        if let Some(custom) = &self.custom_model {
            custom.input().update(cx, |s, cx| s.focus(window, cx));
            cx.notify();
            return;
        }
        let current = self.state.model_choice().map(str::to_string);
        self.custom_model = Some(CustomModel::open(
            current.as_deref(),
            |this: &mut Self, model, window, cx| {
                this.select_model(model, cx);
                window.focus(&this.focus, cx);
            },
            window,
            cx,
        ));
        cx.notify();
    }

    pub fn select_scope(&mut self, scope: SwitchScope, cx: &mut Context<Self>) {
        self.menu = None;
        self.state.select_scope(scope);
        cx.notify();
    }

    fn toggle_menu(&mut self, menu: Menu, cx: &mut Context<Self>) {
        self.menu = if self.menu == Some(menu) { None } else { Some(menu) };
        cx.notify();
    }

    /// The primary button. Switch & reload / Switch without handoff / Try
    /// again: run the switch off the UI thread, its phases folded in as the
    /// daemon reports them. While one waits: ask it to go on.
    pub fn switch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        if let Some(custom) = self.custom_model.take() {
            self.state.select_model(custom.value(cx).as_deref());
        }
        let job = match self.state.press() {
            Some(Press::Switch(job)) => job,
            Some(Press::Ask(question)) => {
                self.ask(question, window, cx);
                cx.notify();
                return;
            }
            None => {
                cx.notify();
                return;
            }
        };
        let (tx, rx) = async_channel::unbounded::<String>();
        let runner = self.runner.clone();
        let link = self.handle.link.clone();
        let work = cx.background_executor().spawn(async move {
            runner(&link, &job, &mut |line| {
                let _ = tx.send_blocking(line.to_string());
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(line) = rx.recv().await {
                if this.update(cx, |this, cx| {
                    this.state.progress(&line);
                    cx.notify();
                })
                .is_err()
                {
                    return;
                }
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            this.update_in(cx, |this, window, cx| this.finished(result, window, cx)).ok();
        })
        .detach();
        cx.notify();
    }

    fn finished(&mut self, result: Result<(), String>, window: &mut Window, cx: &mut Context<Self>) {
        let ok = result.is_ok();
        if let Err(e) = &result {
            tracing::warn!("provider switch failed: {e}");
        }
        let line = self.state.switched_line();
        self.state.finished(result);
        // Read what runs now: the new choice, or the previous one put back.
        self.read(window, cx);
        self.check(window, cx);
        if ok {
            cx.emit(SwitchEvent::Switched(line));
        }
        cx.notify();
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.state.is_open() {
            return;
        }
        match ev.keystroke.key.as_str() {
            "escape" if self.custom_model.take().is_some() => {}
            "escape" if self.menu.take().is_some() => {}
            "escape" => self.close(cx),
            "enter" if self.state.busy() => {}
            "enter" if self.custom_model.is_none() && self.menu.is_none() => self.switch(window, cx),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Drawing

    fn render_panel(
        &self,
        m: &OrchestratorSwitchModel,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let fields = pickers::fields(
            Fields {
                host: Host::Switch,
                harness_label: HARNESS_LABEL,
                model_label: MODEL_LABEL,
                help: "",
                harnesses: &m.harnesses,
                models: &m.models,
                model_choice: m.model_label.clone(),
                loading: m.loading,
                enabled: !m.loading && !m.busy,
                model_enabled: m.model_enabled,
                model_note: m.model_note.clone(),
                width: PANEL_W - 2.0 * PADDING,
                ring: (false, false),
                custom: self.custom_model.as_ref(),
            },
            self.menu,
            &self.menu_anchor,
            Handlers {
                select_runner: |this: &mut Self, kind, cx| this.select_runner(kind, cx),
                select_model: |this: &mut Self, model, cx| this.select_model(model, cx),
                custom_model: |this: &mut Self, window, cx| this.open_custom_model(window, cx),
                toggle: |this: &mut Self, menu, cx| this.toggle_menu(menu, cx),
                close: |this: &mut Self, _| this.menu = None,
            },
            theme,
            window,
            cx,
        );
        let cancel = if m.busy {
            style::disabled_button("orch-switch-cancel", m.cancel_label.clone(), ButtonKind::Secondary, ButtonSize::Large, theme)
        } else {
            style::button("orch-switch-cancel", m.cancel_label.clone(), ButtonKind::Secondary, ButtonSize::Large, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close(cx)))
        }
        .role(Role::Button)
        .aria_label(SharedString::from(m.cancel_label.clone()));
        // A running switch's button only ends a wait, and shows no spinner of
        // its own: the progress line carries it.
        let switch = if !m.can_switch {
            style::disabled_button("orch-switch-go", m.switch_label.clone(), ButtonKind::Primary, ButtonSize::Large, theme)
        } else {
            style::button("orch-switch-go", m.switch_label.clone(), ButtonKind::Primary, ButtonSize::Large, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.switch(window, cx)))
        }
        .role(Role::Button)
        .aria_label(SharedString::from(m.switch_label.clone()))
        .aria_keyshortcuts("Enter");
        div()
            .id("orch-switch-panel")
            .debug_selector(|| "orch-switch-panel".into())
            .role(Role::Dialog)
            .aria_label(SharedString::from(m.title.clone()))
            .flex()
            .flex_col()
            .gap(px(20.0))
            .w(px(PANEL_W))
            // A short pane scrolls it.
            .flex_none()
            .p(px(PADDING))
            .rounded(px(RADIUS))
            .border_1()
            .border_color(theme.divider)
            .bg(theme.canvas)
            .text_color(theme.form_text)
            .occlude()
            .child(
                div()
                    .debug_selector(|| "orch-switch-title".into())
                    .type_style(Type::Title)
                    .text_color(theme.text_loud)
                    .child(m.title.clone()),
            )
            .child(fields)
            .child(self.render_scopes(m, theme, cx))
            .children(m.warning.clone().map(|warning| callout("orch-switch-warning", CalloutTone::Warning, warning, theme)))
            .child(div().debug_selector(|| "orch-switch-body".into()).text_color(theme.foreground).child(m.body.clone()))
            .children(m.progress.clone().map(|p| {
                div()
                    .debug_selector(|| "orch-switch-progress".into())
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .text_color(theme.text_loud)
                    .child(
                        div()
                            .debug_selector(|| "orch-switch-progress-spinner".into())
                            .child(spinner::spinner_sized("orch-switch-progress-spinner", theme.text_loud, 14.0)),
                    )
                    .child(p)
            }))
            .children(m.error.as_deref().map(|e| error_line("orch-switch-error".into(), e, theme).type_style(Type::Small)))
            .child(div().flex_none().h(px(1.0)).w_full().bg(theme.divider))
            .child(div().flex().flex_row().justify_end().gap(px(12.0)).w_full().child(cancel).child(switch))
    }
}

impl SwitchPanel {
    /// Apply to: (•) This session  ( ) <Agent> default, and why the default
    /// can't take the choice when the project pins the agent.
    fn render_scopes(&self, m: &OrchestratorSwitchModel, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let enabled = m.scope_enabled;
        let options = m.scopes.iter().map(|option| {
            let scope = option.scope;
            let id = SharedString::from(format!("orch-switch-scope-{}", scope.token()));
            let dot = SharedString::from(format!("{id}-dot"));
            div()
                .id(id.clone())
                .debug_selector(move || id.to_string())
                .role(Role::RadioButton)
                .aria_label(SharedString::from(option.label.clone()))
                .aria_selected(option.selected)
                .aria_toggled(if option.selected { Toggled::True } else { Toggled::False })
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .when(enabled, |d| d.cursor_pointer())
                .when(!enabled, |d| d.opacity(0.5))
                .child(option_list::radio(option.selected, dot, theme))
                .child(div().text_color(theme.form_text).child(option.label.clone()))
                .when(enabled, |d| {
                    d.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.select_scope(scope, cx)))
                })
        });
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .id("orch-switch-scopes")
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(20.0))
                    .role(Role::RadioGroup)
                    .aria_label(SCOPE_LABEL)
                    .child(div().type_style(Type::BaseMedium).text_color(theme.text_loud).child(SCOPE_LABEL))
                    .children(options),
            )
            .children(m.scope_note.clone().map(|note| {
                div()
                    .debug_selector(|| "orch-switch-scope-note".into())
                    .type_style(Type::Small)
                    .text_color(theme.muted)
                    .child(note)
            }))
    }
}

impl Render for SwitchPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A dialog: opaque over a translucent window.
        let theme = Theme::of(cx).opaque();
        let m = self.state.model();
        // An open panel waits for a live-catalog runner's model list
        // (OpenCode, Grok, Antigravity, Pi) and redraws when it settles.
        let runner = m.open.then(|| self.state.runner());
        watch_runner_models(runner, |this: &mut Self| &mut this.watching_models, self, cx);
        let panel = m.open.then(|| self.render_panel(&m, &theme, window, cx));
        div()
            .id("orch-switch")
            .track_focus(&self.focus)
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .font_family("Geist")
            .type_style(Type::Base)
            .on_key_down(cx.listener(Self::on_key))
            .children(panel.map(|panel| {
                div()
                    .id("orch-switch-scrim")
                    .debug_selector(|| "orch-switch-scrim".into())
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .pt(px(PANEL_TOP))
                    .pl(px(PANEL_LEFT))
                    .overflow_y_scroll()
                    .bg(theme.scrim)
                    .occlude()
                    .child(panel)
            }))
    }
}

/// The header of a pane running an agent: a button with the mark and the name
/// of what it runs on, which opens `panel`, and Switch Provider… in its ⋮ menu.
/// Where nothing can switch it, or what it runs on isn't read yet, `name` as a
/// plain heading.
pub fn agent_header(panel: Option<&Entity<SwitchPanel>>, name: impl Into<SharedString>, theme: &Theme, cx: &App) -> PaneHeader {
    let icon = PaneIcon::agent(panel.and_then(|p| p.read(cx).state.session_runner()));
    let Some((panel, chip)) = panel.and_then(|p| Some((p.clone(), p.read(cx).state.chip()?))) else {
        return PaneHeader::new(icon, name);
    };
    let chip = SharedString::from(chip);
    let label = SharedString::from(format!("{}: {chip}", model::OPEN_LABEL));
    let opens = panel.clone();
    let button = name_button(icon, chip.clone(), theme)
        .aria_label(label)
        .on_click(move |_: &ClickEvent, window, cx| opens.update(cx, |p, cx| p.open(window, cx)));
    PaneHeader::button(icon, chip, button).switches_provider(move |window, cx| panel.update(cx, |p, cx| p.open(window, cx)), cx)
}

/// The header's button: the Ghost Button at Small, `icon`, `name` in Base
/// medium, then the up-down chevron. The icon and the name are where every
/// header has them (16 in, 8 apart). A narrow pane shortens the name.
fn name_button(icon: PaneIcon, name: impl Into<SharedString>, theme: &Theme) -> gpui::Stateful<Div> {
    let button = style::button_base("agent-provider", ButtonKind::Ghost, ButtonSize::Small, false, theme);
    header::gives_way_first(button)
        .role(Role::Button)
        .tooltip(style::tooltip(model::OPEN_LABEL))
        .pl(px(8.0))
        .gap(px(6.0))
        .type_style(Type::BaseMedium)
        .child(icon.draw(theme).mr(px(2.0)).debug_selector(move || format!("agent-provider-icon-{}", icon.name())))
        .child(div().debug_selector(|| "agent-provider-name".into()).min_w_0().truncate().child(name.into()))
        .child(style::right_icon_slot(icons::CHEVRON_UP_DOWN, ButtonSize::Base, theme.icon))
}

/// The live runner, or in a test that set none, one that never reaches a
/// daemon.
fn live_runner() -> SwitchRunner {
    if cfg!(test) {
        return Arc::new(|_, _, _| Err("no switch runner in this test".into()));
    }
    Arc::new(|link, job, progress| model::run(job, Some(link), progress))
}

/// The live asker, or in a test that set none, one that can't tell.
fn live_asker() -> SwitchAsker {
    if cfg!(test) {
        return Arc::new(|_, _| SwitchReply::Failed("no switch asker in this test".into()));
    }
    Arc::new(|link, question| model::ask(question, Some(link)))
}
