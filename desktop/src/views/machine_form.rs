//! The Add machine and Configure {name} dialogs
//! (`docs:Plans/desktop-settings-redesign.md`, "Workspaces (project)"),
//! opened from Settings ▸ Workspaces' Add machine and a machine's row.
//! [`machine_form_state`](super::machine_form_state) holds the draft, what
//! each key does and what the connection check shows; this view paints it
//! and does the toolkit's part.
//!
//! The Settings form dialog ([`settings_ui::form_dialog`]), over the
//! window's scrim (the window draws it, [`render_layer`], centered over the
//! main area): the title and what the form is about; Name; for an SSH
//! machine its SSH host (in the code face); Project directory (this Mac's
//! with Choose…, the native folder chooser, inside the field); Tags; for an
//! SSH machine the connection check panel; Cancel and Add machine / Save
//! changes.
//!
//! The blocking work is the [`Engine`]'s, off the UI thread: a save runs the
//! shared machine service (`pool_admin::add_machine` / `update_machine`), a
//! readiness request runs the readiness service. Their answers land through
//! a weak handle, so a form cancelled (or a project switched away from) in
//! the meantime takes nothing; a save already running still finishes for the
//! project it was started for. A test swaps in its own engine, so nothing
//! touches a real Shelbi home or the hub.
//!
//! [`Engine::real`]'s readiness service is `shelbi_orchestrator::machine_readiness`
//! (`dt-machine-readiness-setup`): Test connection checks SSH, the Shelbi CLI,
//! Git and the project directory over the user's own `ssh`, bounded and off
//! the UI thread; Set Up, Install Shelbi and Update Shelbi run the
//! shared remote CLI setup (the one `shelbi machine setup` runs) and check
//! again, stage by stage in the panel; only those buttons start one. A check still running when
//! the form closes, or when its host or directory is edited, is killed; an
//! install runs to its end (it's its own operation, not part of the draft).
//!
//! A machine's verified binary is recorded (`machine_state`, for dispatch and
//! the machines views) only for a machine the project has: when a save
//! commits a draft whose check verified it, or when a check verifies a
//! configured machine's own saved host. A check of an unsaved draft records
//! nothing.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    div, prelude::*, px, AnyElement, App, ClickEvent, Context, Div, Entity, EventEmitter, FocusHandle, Focusable,
    Global, Pixels, Role, SharedString, Stateful, Subscription, Window,
};
use gpui_kit::component::input::{InputEvent, InputState};
pub use shelbi_app::settings::machine_check::CheckStop;
use shelbi_app::settings::machine_check::{CheckFn, Record, RecordFn};
use shelbi_orchestrator::machine_readiness;
use shelbi_orchestrator::pool_admin::{self, MachineChange, PoolError};

use super::machine_form_state::{
    Action, Check, Field, Focus, Landed, MachineForm, ReadinessRequest, SaveRequest, Tone,
};
use super::settings_ui::{self as ui, DialogFocus};
use super::workspace_dialog::text_field;
use shelbi_app::launch::setup::COPY_DETAILS_LABEL;
use super::tailnet_menu::{self, TailnetEvent, TailnetMenu};
use shelbi_app::launch::tailnet_picker::PickerKey;
use shelbi_app::launch::TailnetPeer;
use shelbi_app::settings::machine_form::TAGS_HELP;
use crate::assets::{heroicon, icons};
use crate::elements::spinner;
use crate::keys::chord_from_keystroke;
use super::host_setup;
use crate::platform::launch::PeersFn;
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

/// How often the form's clock runs (it looks at a machine waiting to restart
/// Shelbi now and then).
const TICK: std::time::Duration = std::time::Duration::from_secs(1);

/// The connection check's status icon.
const CHECK_ICON: f32 = 16.0;

/// [`Engine::save`]'s signature: the project, the save.
pub type SaveFn = dyn Fn(&str, &SaveRequest) -> Result<MachineChange, PoolError> + Send + Sync;
/// [`Engine::readiness`]'s signature: the request, and a flag that trips
/// when no one will read the answer (a check should stop).
pub type ReadinessFn = CheckFn;

/// The blocking work the form runs off the UI thread. A gpui global, so a
/// test can set its own; otherwise [`Engine::real`].
#[derive(Clone)]
pub struct Engine {
    /// Validate and persist the draft through the shared machine service.
    pub save: Arc<SaveFn>,
    /// The readiness service: run a Test connection, Test again or setup
    /// request for the draft. Never writes the project's config.
    pub readiness: Arc<ReadinessFn>,
    /// Record a verified machine's binary (hub state, not project config).
    pub record: Arc<RecordFn>,
}

impl Global for Engine {}

impl Engine {
    /// The shared machine service, the readiness check and remote CLI setup,
    /// and the machine record store.
    #[cfg_attr(test, allow(dead_code))]
    pub fn real() -> Self {
        Engine {
            save: Arc::new(|project, request| match request {
                SaveRequest::Add(fields) => pool_admin::add_machine(project, fields),
                SaveRequest::Update(update) => pool_admin::update_machine(project, update),
            }),
            readiness: {
                let live = machine_readiness::service();
                live.check
            },
            record: Arc::new(|record: &Record| {
                if let Err(e) = machine_readiness::record_verified(record) {
                    tracing::warn!(machine = %record.machine, host = %record.host, error = %e, "couldn't record the verified machine");
                }
            }),
        }
    }

    /// A remote window's: the far hub saves and checks the project's
    /// machines, over the window's link (`shelbi_app::far`).
    pub fn far(link: &shelbi_app::source::ProjectLink) -> Self {
        let machines = shelbi_app::far::machine_service(link);
        let readiness = shelbi_app::far::readiness_service(link);
        Engine {
            save: Arc::new(move |project, request| machines.run(project, request)),
            readiness: readiness.check,
            record: readiness.record,
        }
    }

    /// The engine a form opened now uses: the global, else the real one (a
    /// test's default never reaches the hub or a real home).
    pub fn current(cx: &App) -> Self {
        if let Some(engine) = cx.try_global::<Engine>() {
            return engine.clone();
        }
        #[cfg(test)]
        return tests::quiet_engine();
        #[cfg(not(test))]
        Engine::real()
    }
}

/// What the form tells its owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MachineFormEvent {
    /// Cancel or Esc: the draft is gone, nothing was written.
    Cancelled,
    /// The machine was saved.
    Saved(MachineChange),
}

/// An Add machine or Configure machine dialog.
pub struct MachineFormView {
    state: MachineForm,
    name: Entity<InputState>,
    host: Entity<InputState>,
    work_dir: Entity<InputState>,
    tags: Entity<InputState>,
    /// The dialog's own focus, holding the keys while a button has them.
    focus: FocusHandle,
    /// Whether the keyboard has moved focus (the buttons' focus ring shows).
    keyboard: bool,
    engine: Engine,
    /// The check in flight: stopped when the form closes or the draft moves
    /// off it.
    stop: CheckStop,
    /// An SSH machine's form looks whether a busy one is idle yet.
    clock: gpui::Task<()>,
    /// The Tailnet button and menu in the SSH host field, on Add machine.
    tailnet: Option<Entity<TailnetMenu>>,
    _subscriptions: Vec<Subscription>,
}

impl Drop for MachineFormView {
    fn drop(&mut self) {
        self.stop.close();
    }
}

impl MachineFormView {
    pub fn new(state: MachineForm, engine: Engine, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = |field: Field, placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            let text = state.text(field).to_string();
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(text))
        };
        let name = input(Field::Name, "Machine name", window, cx);
        let host = input(Field::Host, "Hostname or SSH alias", window, cx);
        let work_dir = input(Field::WorkDir, "Path on the machine", window, cx);
        let tags = input(Field::Tags, "Comma-separated", window, cx);
        let mut subscriptions = Vec::new();
        for (entity, field) in [
            (&name, Field::Name),
            (&host, Field::Host),
            (&work_dir, Field::WorkDir),
            (&tags, Field::Tags),
        ] {
            subscriptions.push(cx.subscribe_in(entity, window, move |this, input, event: &InputEvent, _, cx| {
                match event {
                    InputEvent::Change => {
                        let text = input.read(cx).value().to_string();
                        this.state.set(field, &text);
                        this.stop_stale_check();
                        this.state.settle_focus();
                        cx.notify();
                    }
                    InputEvent::Focus => {
                        this.state.set_focus(Focus::Field(field));
                        cx.notify();
                    }
                    _ => {}
                }
            }));
        }
        // Ahead of the fields' own bindings (Return and Esc are theirs
        // otherwise), while the keyboard is in the dialog: a palette opened
        // over it keeps its keys.
        let this_window = window.window_handle();
        let me = cx.weak_entity();
        subscriptions.push(cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != this_window {
                return;
            }
            let Some(chord) = chord_from_keystroke(&event.keystroke) else {
                return;
            };
            let taken = me.update(cx, |this, cx| this.key(chord, window, cx)).unwrap_or(false);
            if taken {
                cx.stop_propagation();
            }
        }));
        let mut view = MachineFormView {
            state,
            name,
            host,
            work_dir,
            tags,
            focus: cx.focus_handle(),
            keyboard: false,
            engine,
            stop: CheckStop::default(),
            clock: gpui::Task::ready(()),
            tailnet: None,
            _subscriptions: subscriptions,
        };
        view.sync_focus(window, cx);
        if view.state.remote() {
            view.clock = cx.spawn_in(window, async move |this, cx| loop {
                cx.background_executor().timer(TICK).await;
                let on = this.update_in(cx, |this, window, cx| {
                    if let Some(look) = this.state.poll(std::time::Instant::now()) {
                        this.check(look, window, cx);
                    }
                });
                if on.is_err() {
                    return;
                }
            });
        }
        view
    }

    /// Offer the tailnet's machines (`peers`) in the SSH host field, while
    /// there are any.
    pub fn offer_tailnet(&mut self, peers: Arc<PeersFn>, window: &mut Window, cx: &mut Context<Self>) {
        let menu = cx.new(|cx| TailnetMenu::new(peers, cx));
        self._subscriptions.push(cx.observe_in(&menu, window, |this, menu, window, cx| {
            let had_focus = this.state.focus() == Focus::Tailnet;
            this.state.show_tailnet(menu.read(cx).picker().is_offered());
            if had_focus && this.state.focus() != Focus::Tailnet {
                this.sync_focus(window, cx);
            }
            cx.notify();
        }));
        self._subscriptions.push(cx.subscribe_in(&menu, window, |this, _, event: &TailnetEvent, window, cx| {
            this.keyboard = false;
            match event {
                TailnetEvent::Clicked => this.state.set_focus(Focus::Field(Field::Host)),
                TailnetEvent::Picked(peer) => this.pick_peer(peer, window, cx),
            }
            this.sync_focus(window, cx);
            cx.notify();
        }));
        self.tailnet = Some(menu);
    }

    /// Fill the draft from a picked machine.
    fn pick_peer(&mut self, peer: &TailnetPeer, window: &mut Window, cx: &mut Context<Self>) {
        self.state.pick_peer(peer);
        for field in [Field::Name, Field::Host] {
            let text = self.state.text(field).to_string();
            self.input(field).clone().update(cx, |input, cx| {
                if input.value() != text.as_str() {
                    input.set_value(text, window, cx);
                }
            });
        }
        self.stop_stale_check();
        self.sync_focus(window, cx);
        cx.notify();
    }

    /// The Tailnet button and menu (`--visual-figma`).
    #[cfg(feature = "visual-check")]
    pub fn tailnet(&self) -> Option<&Entity<TailnetMenu>> {
        self.tailnet.as_ref()
    }

    /// The form's state.
    #[cfg(test)]
    pub fn state(&self) -> &MachineForm {
        &self.state
    }

    /// Press a button as a click would.
    #[cfg(test)]
    pub fn press_button(&mut self, focus: Focus, window: &mut Window, cx: &mut Context<Self>) {
        self.click(focus, window, cx);
    }

    /// The running check's stop flag.
    #[cfg(test)]
    pub fn running_flag(&self) -> Option<Arc<std::sync::atomic::AtomicBool>> {
        self.stop.running_flag()
    }

    /// What the owner trips when the form closes.
    pub fn stopper(&self) -> CheckStop {
        self.stop.clone()
    }

    /// Field `field`'s input.
    pub fn input(&self, field: Field) -> &Entity<InputState> {
        match field {
            Field::Name => &self.name,
            Field::Host => &self.host,
            Field::WorkDir => &self.work_dir,
            Field::Tags => &self.tags,
        }
    }

    /// Type `text` into `field` (`--visual-figma`).
    #[cfg(feature = "visual-check")]
    pub fn type_into(&mut self, field: Field, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input(field).clone().update(cx, |s, cx| s.set_value(text.to_string(), window, cx));
        self.state.set(field, text);
        cx.notify();
    }

    /// Land a readiness outcome as the service would (`--visual-figma`);
    /// `None` leaves `intent` running.
    #[cfg(feature = "visual-check")]
    pub fn offscreen_check(
        &mut self,
        intent: super::machine_form_state::ReadinessIntent,
        outcome: Option<super::machine_form_state::CheckOutcome>,
        cx: &mut Context<Self>,
    ) {
        if let Some(request) = self.state.begin_check(intent) {
            if let Some(outcome) = outcome {
                let _ = self.state.finish_check(request.run, outcome);
            }
        }
        cx.notify();
    }

    /// Whether the keyboard is anywhere in the dialog.
    fn has_keys(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
            || [&self.name, &self.host, &self.work_dir, &self.tags]
                .iter()
                .any(|i| i.read(cx).focus_handle(cx).is_focused(window))
    }

    fn key(&mut self, chord: shelbi_state::keymap::KeyChord, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.has_keys(window, cx) {
            return false;
        }
        // An open menu's keys are its own: Esc closes it and not the form.
        let menu_key = self.tailnet.clone().and_then(|menu| menu.update(cx, |menu, cx| menu.key(chord, cx)));
        if let Some(key) = menu_key {
            if let PickerKey::Picked(peer) = key {
                self.pick_peer(&peer, window, cx);
            }
            return true;
        }
        let Some(action) = self.state.key(chord) else {
            return false;
        };
        if matches!(action, Action::Stay) {
            self.keyboard = true;
        }
        self.act(action, window, cx);
        true
    }

    /// A click on a button.
    fn click(&mut self, focus: Focus, window: &mut Window, cx: &mut Context<Self>) {
        self.keyboard = false;
        let action = self.state.press(focus);
        self.act(action, window, cx);
    }

    fn act(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            Action::Stay => {}
            Action::Cancel => {
                self.stop.close();
                cx.emit(MachineFormEvent::Cancelled);
                return;
            }
            Action::Save(run, request) => self.save(run, request, window, cx),
            Action::Browse => self.browse(window, cx),
            Action::Tailnet => {
                if let Some(menu) = &self.tailnet {
                    menu.update(cx, |menu, cx| menu.toggle(cx));
                }
            }
            Action::Check(request) => self.check(request, window, cx),
            Action::StopSetup => self.stop.cancel(),
            Action::Copy(text) => cx.write_to_clipboard(gpui::ClipboardItem::new_string(text)),
        }
        self.state.settle_focus();
        self.sync_focus(window, cx);
        cx.notify();
    }

    /// Give the keyboard to the state's focus: a field's input, else the
    /// dialog's own handle (which paints the ring on a button).
    fn sync_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = match self.state.focus() {
            Focus::Field(field) => self.input(field).read(cx).focus_handle(cx),
            _ => self.focus.clone(),
        };
        if !handle.is_focused(window) {
            window.focus(&handle, cx);
        }
    }

    /// Stop the check in flight if the draft has moved off it (an edit to
    /// its host or directory dropped it).
    fn stop_stale_check(&mut self) {
        self.stop.stop_unless(self.state.running());
    }

    /// Write `record`, off the UI thread.
    fn record(&self, record: Record, cx: &mut Context<Self>) {
        let write = self.engine.record.clone();
        cx.background_executor().spawn(async move { write(&record) }).detach();
    }

    fn save(&mut self, run: u64, request: SaveRequest, window: &mut Window, cx: &mut Context<Self>) {
        let save = self.engine.save.clone();
        let project = self.state.project().to_string();
        // What the check verified for the draft being saved: recorded once
        // the save commits it, for the host it commits.
        let verified = self.state.save_verified();
        let task = cx.background_executor().spawn(async move { save(&project, &request) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                if let Some(change) = this.state.finish_save(run, result) {
                    if let Some(record) = verified.and_then(|v| v.record(&change)) {
                        this.record(record, cx);
                    }
                    cx.emit(MachineFormEvent::Saved(change));
                    return;
                }
                this.sync_focus(window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn check(&mut self, request: ReadinessRequest, window: &mut Window, cx: &mut Context<Self>) {
        let readiness = self.engine.readiness.clone();
        let run = request.run;
        let cancel = self.stop.start(&request);
        let record_request = request.clone();
        let stopped = cancel.clone();
        let task = cx.background_executor().spawn(async move { readiness(&request, cancel) });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = task.await;
            this.update_in(cx, |this, window, cx| {
                this.stop.finish(run);
                // A check or install that verified a machine the project
                // already has, at its saved host, is recorded now (even if
                // the form closed or moved on meanwhile: it's still true of
                // that machine); a draft's waits for a save.
                // A stopped check's answer counts for nothing.
                if !stopped.load(std::sync::atomic::Ordering::Acquire) {
                    if let Some(record) = record_request.record(&outcome) {
                        this.record(record, cx);
                    }
                }
                if this.stop.closed() {
                    return;
                }
                // Set Up goes on to the install its check found was needed.
                // A connection that failed is shown, and then asked about.
                if let Landed::Next(next) | Landed::Explain(next) = this.state.finish_check(run, outcome) {
                    this.check(next, window, cx);
                }
                this.state.settle_focus();
                this.sync_focus(window, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Choose…: the native folder chooser, for this Mac's directory. A
    /// cancel keeps the directory there was.
    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let picked = match paths.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            this.update_in(cx, |this, window, cx| this.folder_picked(picked.as_deref(), window, cx))
                .ok();
        })
        .detach();
    }

    /// The folder chooser closed with `path` (`None`: cancelled).
    pub fn folder_picked(&mut self, path: Option<&Path>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = path {
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let text = shelbi_app::settings::workspaces::tilde(path, home.as_deref());
            self.work_dir.update(cx, |s, cx| s.set_value(text.clone(), window, cx));
            self.state.set(Field::WorkDir, &text);
            self.state.set_focus(Focus::Field(Field::WorkDir));
            self.sync_focus(window, cx);
        }
        cx.notify();
    }
}

impl EventEmitter<MachineFormEvent> for MachineFormView {}

impl Focusable for MachineFormView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// The scrim over the whole window with `form` centered over the main area,
/// `main_left` from the window's left edge: the window's top layer while a
/// form is open. A press on the scrim does nothing (Cancel and Esc
/// dismiss); none reaches the window under it.
pub fn render_layer(form: Entity<MachineFormView>, main_left: Pixels, theme: &Theme) -> AnyElement {
    ui::scrim("machine-form-layer", theme)
        .pl(main_left + px(SCRIM_ROOM))
        .font_family("Geist")
        .type_style(Type::Base)
        .child(form)
        .into_any_element()
}

/// The scrim's room around a dialog (`settings_ui::scrim`'s padding).
const SCRIM_ROOM: f32 = 40.0;

impl MachineFormView {
    /// Field `field`'s text field: the field treatment, in the code face
    /// for the host and the directory.
    fn field(&self, field: Field, selector: &'static str, window: &Window, cx: &App) -> Div {
        let mono = matches!(field, Field::Host | Field::WorkDir);
        text_field(self.input(field), selector, None, self.state.field_error(field).is_some(), false, mono, window, cx)
    }

    /// The SSH host field, with the Tailnet button inside its right edge and
    /// its menu under it while there are machines to offer.
    fn host_field(&self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> Div {
        let field = self.field(Field::Host, "machine-host-input", window, cx);
        let Some(menu) = self.tailnet.clone().filter(|menu| menu.read(cx).picker().is_offered()) else {
            return field;
        };
        let ring = self.keyboard && self.state.focus() == Focus::Tailnet;
        menu.update(cx, |menu, cx| {
            let button = menu.button(ring, theme, cx);
            let field = field
                .pr(px(2.0 + tailnet_menu::BUTTON_W))
                .child(div().absolute().top(px(1.0)).right(px(1.0)).child(button));
            menu.under(field, theme, cx)
        })
    }

    fn button(&self, id: &'static str, label: &'static str, focus: Focus, kind: ButtonKind, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = &cx.global::<Theme>().opaque();
        let focused = self.keyboard && self.state.focus() == focus;
        style::button(id, label, kind, ButtonSize::Small, focused, theme)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.click(focus, window, cx)))
    }

    /// The keyboard's footer button, for its ring.
    fn footer_focus(&self) -> Option<DialogFocus> {
        match self.state.focus() {
            Focus::Cancel if self.keyboard => Some(DialogFocus::Cancel),
            Focus::Submit if self.keyboard => Some(DialogFocus::Confirm),
            _ => None,
        }
    }

    /// The connection check panel: what's known for the draft's host and
    /// directory, stage by stage once a check or a setup has run, and its
    /// buttons, in a card's frame.
    fn render_check(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.global::<Theme>().opaque();
        let panel = self.state.panel();
        let warning = |color| {
            heroicon(icons::EXCLAMATION_TRIANGLE)
                .size(px(CHECK_ICON))
                .text_color(color)
                .into_any_element()
        };
        let icon: AnyElement = match panel.tone {
            Tone::Idle => heroicon(icons::SIGNAL_SLASH)
                .size(px(CHECK_ICON))
                .text_color(theme.icon)
                .into_any_element(),
            Tone::Busy => spinner::spinner_sized("machine-check-spinner", theme.muted, CHECK_ICON).into_any_element(),
            Tone::Success => heroicon(icons::CHECK)
                .size(px(CHECK_ICON))
                .text_color(theme.success)
                .into_any_element(),
            Tone::Warning => warning(theme.warning),
            Tone::Error => warning(theme.error),
        };
        let (title, detail) = (panel.title, panel.detail);
        let checking = matches!(self.state.check(), Check::Checking { .. });
        let test_label = self.state.test_label();
        let test = if checking {
            style::disabled_button("machine-test", test_label, ButtonKind::Secondary, ButtonSize::Small, &theme)
                .into_any_element()
        } else {
            self.button("machine-test", test_label, Focus::Test, ButtonKind::Secondary, cx)
                .into_any_element()
        };
        let setup = self.state.setup_button().map(|b| {
            // Cancel isn't what the form is for.
            let kind = if self.state.setting_up() { ButtonKind::Secondary } else { ButtonKind::Primary };
            if b.enabled {
                self.button("machine-setup", b.label, Focus::Setup, kind, cx)
            } else {
                style::disabled_button("machine-setup", b.label, kind, ButtonSize::Small, &theme)
            }
        });
        let copy = self.state.details().is_some().then(|| {
            self.button("machine-copy-details", COPY_DETAILS_LABEL, Focus::Copy, ButtonKind::Secondary, cx)
        });
        // Before anything ran the panel says what a check looks at.
        let stages = (*self.state.check() != Check::NotChecked).then(|| {
            div()
                .debug_selector(|| "machine-stages".into())
                .flex()
                .flex_col()
                .gap(px(4.0))
                .w_full()
                .type_style(Type::Small)
                .children(self.state.stages().into_iter().enumerate().map(|(ix, stage)| {
                    let line = div()
                        .flex()
                        .gap(px(8.0))
                        .child(div().flex_none().w(px(STAGE_W)).text_color(theme.muted).child(stage.kind.label()))
                        .child(div().flex_1().min_w_0().child(stage.result));
                    host_setup::row(format!("machine-stage-{ix}"), stage.state, line, &theme)
                }))
        });
        let note = self.state.setup_note().map(|note| {
            div()
                .debug_selector(|| "machine-setup-note".into())
                .type_style(Type::Small)
                .text_color(theme.muted)
                .child(note)
        });
        let summary = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.0))
            .w_full()
            // The 16pt icon on the title's 18pt line.
            .child(
                div()
                    .flex()
                    .flex_none()
                    .self_start()
                    .items_center()
                    .justify_center()
                    .size(px(CHECK_ICON))
                    .mt(px(1.0))
                    .child(icon),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.0))
                    .type_style(Type::Small)
                    .child(
                        div()
                            .debug_selector(|| "machine-check-title".into())
                            .text_color(theme.text_loud)
                            .child(title),
                    )
                    .child(
                        div()
                            .debug_selector(|| "machine-check-detail".into())
                            .text_color(theme.muted)
                            .child(detail),
                    ),
            );
        let buttons = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(8.0))
            .w_full()
            // In the Tab order.
            .child(test)
            .children(setup)
            .children(copy);
        div()
            .debug_selector(|| "machine-check".into())
            .flex()
            .flex_col()
            .gap(px(12.0))
            .w_full()
            .py(px(12.0))
            .px(px(16.0))
            .rounded(px(ui::CARD_RADIUS))
            .border_1()
            .border_color(theme.divider)
            .child(summary)
            .children(stages)
            .children(note)
            .child(buttons)
    }
}

impl Render for MachineFormView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A dialog: opaque over a translucent window, its fields too.
        let theme = cx.global::<Theme>().opaque();
        let remote = self.state.remote();
        let name = ui::form_field("machine-name", "Name", &theme)
            .control(self.field(Field::Name, "machine-name-input", window, cx))
            .error(self.state.field_error(Field::Name).map(str::to_string));
        let host = remote.then(|| {
            ui::form_field("machine-host", "SSH host", &theme)
                .helper("Uses your SSH config and keys.")
                .control(self.host_field(&theme, window, cx))
                .error(self.state.field_error(Field::Host).map(str::to_string))
        });
        let work_dir_field = self.field(Field::WorkDir, "machine-work-dir-input", window, cx);
        // This Mac's directory: Choose… (the folder chooser) inside the
        // field's right edge.
        let work_dir_control = if remote {
            work_dir_field.into_any_element()
        } else {
            let browse = self.button("machine-browse", "Choose…", Focus::Browse, ButtonKind::Secondary, cx);
            div()
                .relative()
                .w_full()
                .child(work_dir_field.pr(px(2.0 + BROWSE_W)))
                .child(div().absolute().top(px(2.0)).right(px(2.0)).child(browse))
                .into_any_element()
        };
        let work_dir = ui::form_field("machine-work-dir", "Project directory", &theme)
            .control(work_dir_control)
            .error(self.state.field_error(Field::WorkDir).map(str::to_string));
        let tags = ui::form_field("machine-tags", "Tags", &theme)
            .helper(TAGS_HELP)
            .control(self.field(Field::Tags, "machine-tags-input", window, cx))
            .error(self.state.field_error(Field::Tags).map(str::to_string));
        let label = self.state.submit_label();
        let saving = self.state.saving();
        let me = cx.weak_entity();
        let me2 = me.clone();
        let dialog = ui::form_dialog("machine-form", self.state.title(), label, &theme)
            .description(self.state.description())
            .child(name)
            .children(host)
            .child(work_dir)
            .child(tags)
            .when(remote, |d| d.child(self.render_check(cx)))
            .error(self.state.error().map(str::to_string))
            .focus(self.footer_focus())
            .busy(saving.then_some(label))
            .on_cancel(move |_, window, cx| {
                me.update(cx, |this, cx| this.click(Focus::Cancel, window, cx)).ok();
            })
            .on_confirm(move |_, window, cx| {
                me2.update(cx, |this, cx| this.click(Focus::Submit, window, cx)).ok();
            });
        div()
            .id("machine-form-root")
            .track_focus(&self.focus)
            .role(Role::Dialog)
            .aria_label(SharedString::from(self.state.title()))
            .flex()
            .flex_col()
            .flex_none()
            .max_h_full()
            .child(dialog)
    }
}

/// The stages' names, in a column.
const STAGE_W: f32 = 112.0;

/// Choose…'s room inside the directory field (a Small button).
const BROWSE_W: f32 = 76.0;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;

    use super::super::machine_form_state::{samples, CheckOutcome};
    use shelbi_core::{Machine, Project, WorkspaceSpec};
    use shelbi_orchestrator::pool_admin::{HookWiring, PoolOps, SessionState, WorktreeState};

    /// A [`PoolOps`] with nothing live: no daemon to check, no tasks, no
    /// sessions; worktrees are whatever `worktree` says.
    pub(crate) struct QuietOps {
        pub active: Option<(String, String)>,
        pub worktree: WorktreeState,
    }

    impl Default for QuietOps {
        fn default() -> Self {
            QuietOps {
                active: None,
                worktree: WorktreeState::Missing,
            }
        }
    }

    impl PoolOps for QuietOps {
        fn check_version(&self) -> Result<(), String> {
            Ok(())
        }
        fn active_task(&self, _: &Project, workspace: &str) -> Result<Option<String>, String> {
            Ok(self.active.as_ref().filter(|(w, _)| w == workspace).map(|(_, t)| t.clone()))
        }
        fn open_assignments(&self, _: &Project, _: &str) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }
        fn session(&self, _: &Project, _: &WorkspaceSpec) -> SessionState {
            SessionState::Dead
        }
        fn worktree(&self, _: &Machine, _: &WorkspaceSpec) -> WorktreeState {
            self.worktree.clone()
        }
        fn materialize(&self, _: &Project, _: &Machine, _: &WorkspaceSpec) -> Result<(), String> {
            Ok(())
        }
        fn wire_hooks(&self, _: &Project, _: &Machine, _: &WorkspaceSpec) -> Result<HookWiring, String> {
            Ok(HookWiring::Wired)
        }
        fn move_worktree(&self, _: &Project, _: &Machine, _: &WorkspaceSpec, _: &WorkspaceSpec) -> Result<(), String> {
            Ok(())
        }
        fn remove_worktree(&self, _: &Project, _: &Machine, _: &WorkspaceSpec) -> Result<(), String> {
            Ok(())
        }
        fn kill_session(&self, _: &Project, _: &WorkspaceSpec) -> Result<(), String> {
            Ok(())
        }
    }

    /// The shared machine service over `ops`, against the test's home.
    pub(crate) fn save_with(ops: QuietOps) -> Arc<SaveFn> {
        Arc::new(move |project, request| match request {
            SaveRequest::Add(fields) => pool_admin::add_machine_with(&ops, project, fields),
            SaveRequest::Update(update) => pool_admin::update_machine_with(&ops, project, update),
        })
    }

    /// The readiness requests made, answering each with `outcome`.
    pub(crate) fn recording_readiness(
        outcome: CheckOutcome,
    ) -> (Arc<ReadinessFn>, Arc<Mutex<Vec<ReadinessRequest>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let f: Arc<ReadinessFn> = Arc::new(move |request: &ReadinessRequest, _| {
            log.lock().unwrap().push(request.clone());
            outcome.clone()
        });
        (f, seen)
    }

    /// The records written: `(machine, host, verified)`.
    pub(crate) type Records = Arc<Mutex<Vec<(String, String, bool)>>>;

    /// A record store that remembers what it was asked to write. Only a
    /// verified binary is ever handed over, so each is `true`.
    pub(crate) fn recording_records() -> (Arc<RecordFn>, Records) {
        let seen: Records = Arc::default();
        let log = seen.clone();
        let f: Arc<RecordFn> = Arc::new(move |r: &Record| {
            log.lock().unwrap().push((r.machine.clone(), r.host.clone(), !r.cli.path.is_empty()));
        });
        (f, seen)
    }

    /// A test's default engine: the real service over [`QuietOps`], a
    /// readiness check that finds the CLI missing, and records kept in memory.
    pub(crate) fn quiet_engine() -> Engine {
        Engine {
            save: save_with(QuietOps::default()),
            readiness: recording_readiness(CheckOutcome::Checked(samples::needs_cli())).0,
            record: recording_records().0,
        }
    }
}
