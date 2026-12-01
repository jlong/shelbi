//! The New workspace and Edit {name} dialogs, and the removal confirmation
//! (`docs:Plans/desktop-settings-redesign.md`, "Workspaces (project)").
//!
//! Settings ▸ Workspaces asks for them ([`Intent`]); the window holds the
//! open one over everything, on the scrim, centered over the main area. The
//! form is the Settings form dialog ([`settings_ui::form_dialog`]): its
//! title and line; Name; Machine (the Select's look); Tags (the workspace's
//! own, the machine's inherited ones said in the helper); Worktree, the
//! derived path, read-only but selectable and copyable; Slot, empty for
//! Automatic; then Remove workspace at the far left (Edit only) and Cancel
//! and the default action at the right. The removal's confirmation is the
//! Settings confirm dialog ([`settings_ui::confirm_dialog`]).
//!
//! [`WorkspaceForm`] holds the draft and decides everything; this view
//! paints it, keeps the text fields and the keyboard in step with it, and
//! runs its jobs through the shared service ([`PoolService`], the
//! `pool_admin` operations) on the background executor. While one runs, the
//! default action shows a spinner in it and nothing can send another or
//! close the dialog; the result closes it ([`WorkspaceDialogEvent::Closed`]
//! with the outcome) or shows beside the field it concerns, the values kept.
//!
//! Keys, taken ahead of the text fields: Tab / ⇧Tab move through the
//! dialog's controls and never leave it; Return is the default action (on
//! Cancel or Remove workspace, that button); Space presses the focused
//! button or opens the Machine picker, whose ↑ / ↓ and Return pick a
//! machine; Esc closes the picker, else the dialog (discarding the draft).
//! The focus ring shows once the keyboard is used.

use std::path::PathBuf;

use gpui::{
    deferred, div, prelude::*, px, AnyElement, App, ClickEvent, Context, Div, Entity, EventEmitter, FocusHandle,
    Focusable, Global, MouseDownEvent, Role, SharedString, Stateful, Subscription, Window,
};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use shelbi_state::keymap::{Key as Code, KeyChord, Mods};

use shelbi_app::settings::workspace_form::{
    Action, ConfirmFocus, Focus, Job, Key, MachineChoice, Outcome, PoolService, RemoveConfirm, WorkspaceForm,
    SLOT_HELP, TAGS_HELP,
};
use super::workspaces::WorkspacesPage;
use shelbi_app::settings::workspaces::{Intent, WorkspacesState};
use super::settings_ui::{self as ui, DialogFocus};
use crate::assets::{heroicon, icons};
use crate::elements::controls;
use crate::elements::placed::{placed, MenuScroll};
use crate::keys::chord_from_keystroke;
use crate::theme::motion::fill_layer;
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

/// The service the dialogs run their jobs through: the live one unless a
/// test (or the visual harness) sets its own.
#[derive(Clone)]
pub struct DialogService(pub PoolService);

impl Global for DialogService {}

/// What the dialog tells the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceDialogEvent {
    /// Close it. `done`: what the job did (then the pool is read again);
    /// `None`: cancelled, the draft discarded.
    Closed { done: Option<Outcome> },
}

/// What the dialog shows.
pub enum Body {
    Form(Box<WorkspaceForm>),
    /// The row menu's Remove workspace…, on its own.
    Remove(RemoveConfirm),
}

/// The open dialog.
pub struct WorkspaceDialog {
    body: Body,
    /// The dialog's own focus: the buttons and the picker paint their ring
    /// from it.
    focus: FocusHandle,
    name_input: Entity<InputState>,
    tags_input: Entity<InputState>,
    location_input: Entity<InputState>,
    slot_input: Entity<InputState>,
    /// The keyboard has moved focus: rings show from then on.
    keyboard: bool,
    /// How far from the window's left edge the main area starts: the panel
    /// centers over it.
    inset: f32,
    service: PoolService,
    /// The job out, if any (a test waits on it).
    running: bool,
    /// The Machine picker's button, measured so its menu opens against it,
    /// and the menu's scroll, following the keyboard.
    machine_anchor: style::Anchor,
    machine_scroll: MenuScroll,
    _subscriptions: Vec<Subscription>,
}

/// The page's machines as the picker lists them.
fn machine_choices(state: &WorkspacesState) -> Vec<MachineChoice> {
    state
        .index()
        .map(|i| i.machines.iter().map(|m| MachineChoice::from_row(m, state.status(m))).collect())
        .unwrap_or_default()
}

impl Body {
    /// What `intent` asks for, over the page's last read. `None` for a
    /// machine intent, before the page has read the pool, or for a workspace
    /// no longer declared.
    pub fn for_intent(intent: &Intent, page: &Entity<WorkspacesPage>, cx: &App) -> Option<Body> {
        let (project, source, machines) = {
            let state = page.read(cx).state();
            let source = state.index()?.source.clone()?.0;
            (state.project().to_string(), source, machine_choices(state))
        };
        // A far project's machines are the far hub's: this Mac's home means
        // nothing there.
        let home = if page.read(cx).is_remote() {
            None
        } else {
            std::env::var_os("HOME").map(PathBuf::from)
        };
        Some(match intent {
            Intent::NewWorkspace => Body::Form(Box::new(WorkspaceForm::new_workspace(&project, source, machines, home))),
            Intent::EditWorkspace(name) => {
                Body::Form(Box::new(WorkspaceForm::edit_workspace(&project, source, machines, home, name)?))
            }
            Intent::RemoveWorkspace(name) => {
                Body::Remove(RemoveConfirm::new(&project, &source, name, home.as_deref())?)
            }
            Intent::AddMachine | Intent::ConfigureMachine(_) => return None,
        })
    }
}

impl WorkspaceDialog {
    /// The dialog showing `body` (from [`Body::for_intent`]) over `page`.
    /// `far` is a remote window's link: the project's workspaces change on
    /// the far hub, through it.
    pub fn new(
        body: Body,
        page: Entity<WorkspacesPage>,
        far: Option<shelbi_app::source::ProjectLink>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let service = match &far {
            Some(link) => shelbi_app::far::pool_service(link),
            None => cx
                .try_global::<DialogService>()
                .map(|s| s.0.clone())
                .unwrap_or_else(shelbi_orchestrator::pool_admin::workspace_service),
        };
        let focus = cx.focus_handle();
        let input = |text: &str, window: &mut Window, cx: &mut Context<Self>| {
            let text = text.to_string();
            cx.new(|cx| InputState::new(window, cx).default_value(text))
        };
        let (name, tags, slot, location) = match &body {
            Body::Form(f) => (f.name().to_string(), f.tags().to_string(), f.slot().to_string(), f.location()),
            Body::Remove(_) => Default::default(),
        };
        let name_input = input(&name, window, cx);
        let tags_input = input(&tags, window, cx);
        let slot_input = input(&slot, window, cx);
        let location_input = input(&location, window, cx);
        let this_window = window.window_handle();
        let me = cx.weak_entity();
        let mut subscriptions = vec![
            // A reread of the pool (a machine added meanwhile, a probe's
            // answer): the picker follows.
            cx.observe(&page, |this, page, cx| {
                if let Body::Form(form) = &mut this.body {
                    let state = page.read(cx).state();
                    if let Some(source) = state.index().and_then(|i| i.source.clone()) {
                        form.set_pool(source.0, machine_choices(state));
                    }
                }
                cx.notify();
            }),
            // Ahead of the text fields' own bindings: Tab, Return and Esc
            // are the dialog's everywhere in it.
            cx.intercept_keystrokes(move |event, window, cx| {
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
            }),
        ];
        for (input, focus) in [
            (&name_input, Focus::Name),
            (&tags_input, Focus::Tags),
            (&location_input, Focus::Location),
            (&slot_input, Focus::Slot),
        ] {
            subscriptions.push(cx.subscribe_in(input, window, move |this, input, event: &InputEvent, window, cx| {
                let Body::Form(form) = &mut this.body else {
                    return;
                };
                match event {
                    InputEvent::Change => {
                        let text = input.read(cx).value().to_string();
                        match focus {
                            Focus::Name => form.set_name(&text),
                            Focus::Tags => form.set_tags(&text),
                            Focus::Slot => form.set_slot(&text),
                            _ => {}
                        }
                        this.show_location(window, cx);
                        cx.notify();
                    }
                    InputEvent::Focus => {
                        if form.confirm().is_none() {
                            form.set_focus(focus);
                        }
                        cx.notify();
                    }
                    _ => {}
                }
            }));
        }
        let mut dialog = WorkspaceDialog {
            body,
            focus,
            name_input,
            tags_input,
            location_input,
            slot_input,
            keyboard: false,
            inset: 0.0,
            service,
            running: false,
            machine_anchor: Default::default(),
            machine_scroll: Default::default(),
            _subscriptions: subscriptions,
        };
        dialog.sync_focus(window, cx);
        // The suggested name selected, so typing replaces it.
        if matches!(&dialog.body, Body::Form(f) if f.is_new()) {
            dialog.name_input.update(cx, |s, cx| s.select_all(window, cx));
        }
        dialog
    }

    /// The form, when this is one.
    #[cfg(test)]
    pub fn form(&self) -> Option<&WorkspaceForm> {
        match &self.body {
            Body::Form(f) => Some(f),
            Body::Remove(_) => None,
        }
    }

    /// The confirmation shown: the form's, or the dialog's own.
    #[cfg(test)]
    pub fn confirm(&self) -> Option<&RemoveConfirm> {
        match &self.body {
            Body::Form(f) => f.confirm(),
            Body::Remove(c) => Some(c),
        }
    }

    /// Open the Machine picker (`--visual-figma`).
    #[cfg(feature = "visual-check")]
    pub fn offscreen_open_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.click(Focus::Machine, window, cx);
    }

    /// Whether a job is out.
    #[cfg(test)]
    pub fn running(&self) -> bool {
        self.running
    }

    /// The text fields (tests type into them as the user would).
    #[cfg(test)]
    pub fn input(&self, focus: Focus) -> Entity<InputState> {
        match focus {
            Focus::Tags => self.tags_input.clone(),
            Focus::Location => self.location_input.clone(),
            Focus::Slot => self.slot_input.clone(),
            _ => self.name_input.clone(),
        }
    }

    /// Where the main area starts, for centering.
    pub fn set_inset(&mut self, inset: f32) {
        self.inset = inset;
    }

    /// Close without saving (the window's ⌘W), unless a job is out.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        if !self.running {
            cx.emit(WorkspaceDialogEvent::Closed { done: None });
        }
    }

    /// A key the dialog takes: Tab and ⇧Tab, Return and Esc anywhere;
    /// Space and ↑ / ↓ off the text fields (or with the picker open).
    /// `false` lets it through.
    pub(crate) fn key(&mut self, chord: KeyChord, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let bare = chord.mods == Mods::NONE;
        let (in_text, menu) = match &self.body {
            Body::Form(f) => (f.confirm().is_none() && f.focus().is_text(), f.menu().is_some()),
            Body::Remove(_) => (false, false),
        };
        let key = match chord.code {
            Code::Tab if bare => Key::Tab,
            Code::Tab | Code::BackTab if chord.mods == Mods::SHIFT || chord.code == Code::BackTab => Key::BackTab,
            Code::Enter if bare => Key::Enter,
            Code::Esc if bare => Key::Esc,
            Code::Char(' ') if bare && (!in_text || menu) => Key::Space,
            Code::Up if bare && (!in_text || menu) => Key::Up,
            Code::Down if bare && (!in_text || menu) => Key::Down,
            _ => return false,
        };
        if matches!(key, Key::Tab | Key::BackTab | Key::Up | Key::Down | Key::Space) {
            self.keyboard = true;
        }
        let action = match &mut self.body {
            Body::Form(f) => f.key(key),
            Body::Remove(c) => c.key(key),
        };
        self.act(action, window, cx);
        true
    }

    /// A click on `focus`.
    fn click(&mut self, focus: Focus, window: &mut Window, cx: &mut Context<Self>) {
        let action = match &mut self.body {
            Body::Form(f) => f.activate(focus),
            Body::Remove(_) => Action::Stay,
        };
        self.act(action, window, cx);
    }

    /// A click on one of the confirmation's buttons.
    fn click_confirm(&mut self, focus: ConfirmFocus, window: &mut Window, cx: &mut Context<Self>) {
        let confirm = match &mut self.body {
            Body::Form(f) => f.confirm_mut(),
            Body::Remove(c) => Some(c),
        };
        let Some(confirm) = confirm else {
            return;
        };
        confirm.set_focus(focus);
        let action = match focus {
            ConfirmFocus::Cancel => confirm.cancel(),
            ConfirmFocus::Remove => confirm.remove(),
        };
        // The form's confirmation cancels back onto the form.
        let action = match (&mut self.body, action) {
            (Body::Form(f), Action::Close) => {
                f.dismiss_confirm();
                Action::Stay
            }
            (_, action) => action,
        };
        self.act(action, window, cx);
    }

    /// Pick machine `name` in the picker.
    fn pick(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Body::Form(f) = &mut self.body {
            f.pick_machine(name);
        }
        self.show_location(window, cx);
        self.act(Action::Stay, window, cx);
    }

    fn act(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            Action::Stay => {}
            Action::Run(job) => self.run(job, window, cx),
            Action::Close => {
                cx.emit(WorkspaceDialogEvent::Closed { done: None });
                return;
            }
            Action::Done(outcome) => {
                cx.emit(WorkspaceDialogEvent::Closed { done: Some(outcome) });
                return;
            }
        }
        self.show_location(window, cx);
        self.sync_focus(window, cx);
        cx.notify();
    }

    /// Run `job` off the UI thread; its result comes back to the form. The
    /// job names its project, so a dialog dropped meanwhile (a project
    /// switch) changes nothing but that project.
    fn run(&mut self, job: Job, window: &mut Window, cx: &mut Context<Self>) {
        self.running = true;
        let service = self.service.clone();
        let work = cx.background_executor().spawn(async move { service.run(&job) });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            this.update_in(cx, |this, window, cx| {
                this.running = false;
                let action = match &mut this.body {
                    Body::Form(f) => f.finished(result),
                    Body::Remove(c) => c.finished(result),
                };
                this.act(action, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Put the derived location in its read-only field.
    fn show_location(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Body::Form(form) = &self.body else {
            return;
        };
        let location = form.location();
        if self.location_input.read(cx).value() != location.as_str() {
            self.location_input.update(cx, |s, cx| s.set_value(location, window, cx));
        }
    }

    /// Give the keyboard to the focused control: a text field's input, else
    /// the dialog (which paints the ring on a button or the picker).
    fn sync_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = match &self.body {
            Body::Form(f) if f.confirm().is_none() => match f.focus() {
                Focus::Name => self.name_input.read(cx).focus_handle(cx),
                Focus::Tags => self.tags_input.read(cx).focus_handle(cx),
                Focus::Location => self.location_input.read(cx).focus_handle(cx),
                Focus::Slot => self.slot_input.read(cx).focus_handle(cx),
                _ => self.focus.clone(),
            },
            _ => self.focus.clone(),
        };
        if !handle.is_focused(window) {
            window.focus(&handle, cx);
        }
    }

    /// Whether `focus`'s ring shows.
    fn ring(&self, focus: Focus, window: &Window) -> bool {
        self.keyboard
            && self.focus.is_focused(window)
            && matches!(&self.body, Body::Form(f) if f.confirm().is_none() && f.focus() == focus)
    }
}

impl EventEmitter<WorkspaceDialogEvent> for WorkspaceDialog {}

/// A settings text field over `input`: the field treatment (the `toolbar`
/// tint in a 1px edge, the focus ring while it has the keys, the `error`
/// edge while `invalid`), `placeholder` while empty. `mono` sets the value
/// in the code face (hosts, paths); a `readonly` one's text is selectable
/// and copyable but not editable, and reads `muted`. Both Settings dialogs
/// use it.
#[allow(clippy::too_many_arguments)]
pub(super) fn text_field(
    input: &Entity<InputState>,
    selector: impl Into<SharedString>,
    placeholder: Option<SharedString>,
    invalid: bool,
    readonly: bool,
    mono: bool,
    window: &Window,
    cx: &App,
) -> Div {
    let theme = cx.global::<Theme>().opaque();
    let focused = input.read(cx).focus_handle(cx).is_focused(window);
    let empty = input.read(cx).value().is_empty();
    let field = Input::new(input)
        .appearance(false)
        .readonly(readonly)
        .h_full()
        .px_0()
        .type_style(Type::Base)
        .text_color(if readonly { theme.muted } else { theme.form_text });
    let field = if mono { controls::mono(field) } else { field };
    let content = div()
        .relative()
        .flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .items_center()
        .child(field)
        .when_some(placeholder.filter(|_| empty), |d, text| {
            d.child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .type_style(Type::Base)
                    .text_color(theme.form_hint)
                    .when(mono, controls::mono)
                    .child(text),
            )
        });
    let selector: SharedString = selector.into();
    let frame = if invalid {
        controls::invalid_field(content, focused, &theme)
    } else {
        controls::field(content, focused, &theme)
    };
    frame.debug_selector(move || selector.to_string()).w_full().min_w_0()
}

/// Where the scrim centers a dialog: over the main area, `inset` from the
/// window's left edge, with the scrim's 40 of room on every side.
fn dialog_scrim(id: &'static str, inset: f32, theme: &Theme) -> Stateful<Div> {
    ui::scrim(id, theme).pl(px(inset + SCRIM_ROOM))
}

/// The scrim's room around a dialog (`settings_ui::scrim`'s padding).
const SCRIM_ROOM: f32 = 40.0;

/// The Machine picker's trigger and menu: the Select's look (32 tall, the
/// Default button's fill, `CHEVRON_UP_DOWN`; a raised menu of 28pt rows,
/// the current one checked), driven by the form's own keys.
const PICKER_H: f32 = 32.0;
const PICKER_ROW_ICON: f32 = 16.0;
const PICKER_MENU_RADIUS: f32 = 8.0;
const PICKER_MENU_MAX_H: f32 = 420.0;
const PICKER_MENU_GAP: f32 = 4.0;

impl WorkspaceDialog {
    /// The keyboard's footer button, for its ring.
    fn footer_focus(&self, form: &WorkspaceForm, window: &Window) -> Option<DialogFocus> {
        let keys = self.keyboard && self.focus.is_focused(window) && form.confirm().is_none();
        match form.focus() {
            Focus::Cancel if keys => Some(DialogFocus::Cancel),
            Focus::Submit if keys => Some(DialogFocus::Confirm),
            _ => None,
        }
    }

    fn render_form(&self, form: &WorkspaceForm, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let errors = form.errors();
        let name = ui::form_field("workspace-dialog-name", "Name", theme)
            .control(text_field(&self.name_input, "workspace-dialog-name-input", None, errors.name.is_some(), false, false, window, cx))
            .error(errors.name.clone());
        let machine = ui::form_field("workspace-dialog-machine", "Machine", theme)
            .control(self.render_picker(form, errors.machine.is_some(), theme, window, cx))
            .error(errors.machine.clone());
        let mut tags_help = TAGS_HELP.to_string();
        if let Some(note) = form.inherited_note() {
            tags_help = format!("{tags_help} {note}");
        }
        let tags = ui::form_field("workspace-dialog-tags", "Tags", theme)
            .helper(tags_help)
            .control(text_field(
                &self.tags_input,
                "workspace-dialog-tags-input",
                Some("None".into()),
                errors.tags.is_some(),
                false,
                false,
                window,
                cx,
            ))
            .error(errors.tags.clone());
        // Read-only, but selectable and copyable; the whole path as its
        // tooltip.
        let location = ui::form_field("workspace-dialog-location", "Worktree", theme)
            .helper(form.location_help())
            .control(
                div()
                    .id("workspace-dialog-location-field")
                    .w_full()
                    .tooltip(style::tooltip(form.location()))
                    .child(text_field(&self.location_input, "workspace-dialog-location-input", None, false, true, true, window, cx)),
            );
        let slot = ui::form_field("workspace-dialog-slot", "Slot", theme)
            .helper(SLOT_HELP)
            .control(text_field(
                &self.slot_input,
                "workspace-dialog-slot-input",
                Some(form.slot_placeholder().into()),
                errors.slot.is_some(),
                false,
                false,
                window,
                cx,
            ))
            .error(errors.slot.clone());
        let busy = form.busy();
        let remove = (!form.is_new()).then(|| {
            let focused = self.ring(Focus::Remove, window);
            let b = if busy {
                style::disabled_button("workspace-dialog-remove", "Remove workspace", ButtonKind::Danger, ButtonSize::Base, theme)
            } else {
                style::button("workspace-dialog-remove", "Remove workspace", ButtonKind::Danger, ButtonSize::Base, focused, theme)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.click(Focus::Remove, window, cx)))
            };
            b.role(Role::Button).aria_label("Remove workspace")
        });
        let submit = form.submit_label();
        let me = cx.weak_entity();
        let me2 = me.clone();
        let mut dialog = ui::form_dialog("workspace-dialog", form.title(), submit, theme)
            .description(form.description())
            .child(name)
            .child(machine)
            .child(tags)
            .child(location)
            .child(slot)
            .error(errors.general.clone())
            .focus(self.footer_focus(form, window))
            .busy(busy.then_some(submit))
            .confirm_disabled((!busy && !form.can_submit()).then_some("No changes to save."))
            .on_cancel(move |_, window, cx| {
                me.update(cx, |this, cx| this.click(Focus::Cancel, window, cx)).ok();
            })
            .on_confirm(move |_, window, cx| {
                me2.update(cx, |this, cx| this.click(Focus::Submit, window, cx)).ok();
            });
        if let Some(remove) = remove {
            dialog = dialog.destructive(remove);
        }
        div()
            .id("workspace-dialog-frame")
            .role(Role::Dialog)
            .aria_label(SharedString::from(form.title()))
            .flex()
            .flex_col()
            .max_h_full()
            .child(dialog)
            // The confirm's spinner, to a test: a job is out.
            .when(busy, |d| d.child(div().absolute().size_0().debug_selector(|| "workspace-dialog-spinner".into())))
            .into_any_element()
    }

    /// The Machine picker: the Select's trigger (the machine, or "Choose a
    /// machine", and the up-down chevron), the machines floating under it
    /// while open.
    fn render_picker(&self, form: &WorkspaceForm, invalid: bool, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> Div {
        let open = form.menu();
        let id: SharedString = "workspace-dialog-machine-button".into();
        let active = self.ring(Focus::Machine, window) || open.is_some();
        let empty = form.machine().is_empty();
        let label = if empty { "Choose a machine".to_string() } else { form.machine().to_string() };
        let trigger = div()
            .id(id.clone())
            .debug_selector(|| "workspace-dialog-machine-button".into())
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .w_full()
            .h(px(PICKER_H))
            .pl(px(12.0))
            .pr(px(8.0))
            .rounded(px(6.0))
            .type_style(Type::Base)
            .text_color(theme.form_text)
            .role(Role::ComboBox)
            .aria_label(format!("Machine: {label}"))
            .aria_expanded(open.is_some())
            .when_some(form.machine_choice(), |b, m| b.aria_description(m.detail()));
        let trigger = fill_layer(trigger, id, px(6.0), [theme.background, theme.background_hover, theme.background_active])
            .cursor_pointer()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(empty, |d| d.text_color(theme.form_hint))
                    .child(label),
            )
            .child(heroicon(icons::CHEVRON_UP_DOWN).size(px(PICKER_ROW_ICON)).text_color(theme.icon))
            .child(style::anchor_probe(&self.machine_anchor))
            .when(invalid, |d| {
                d.child(div().absolute().top_0().left_0().size_full().rounded(px(6.0)).border_1().border_color(theme.error))
            })
            .when(active, |d| d.children(style::focus_bands(6.0, theme)))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.click(Focus::Machine, window, cx)));
        self.machine_scroll.follow(open);
        let menu = open.map(|highlight| {
            let items: Vec<AnyElement> = form
                .machines()
                .iter()
                .enumerate()
                .map(|(i, m)| {
                    let name = m.name.clone();
                    let id = SharedString::from(format!("workspace-dialog-machine-{}", m.name));
                    let selected = m.name == form.machine();
                    style::select_row(id, i == highlight, theme)
                        .role(Role::ListBoxOption)
                        .aria_label(format!("{}, {}", m.name, m.detail()))
                        .aria_selected(selected)
                        .child(div().flex_1().min_w_0().truncate().child(m.name.clone()))
                        .child(
                            div()
                                .flex_none()
                                .max_w(px(180.0))
                                .truncate()
                                .text_color(match m.status {
                                    shelbi_app::settings::workspaces::MachineStatus::Unreachable(_) => theme.error,
                                    _ => theme.muted,
                                })
                                .child(m.detail()),
                        )
                        .child(div().flex_none().size(px(PICKER_ROW_ICON)).when(selected, |d| {
                            d.child(heroicon(icons::CHECK_MENU).size(px(PICKER_ROW_ICON)).text_color(theme.accent))
                        }))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.pick(&name, window, cx);
                        }))
                        .into_any_element()
                })
                .collect();
            let mut shadow = style::menu_shadow();
            shadow.push(gpui::BoxShadow {
                color: theme.ring,
                offset: gpui::point(px(0.0), px(0.0)),
                blur_radius: px(0.0),
                spread_radius: px(1.0),
                inset: false,
            });
            let list = div()
                .id("workspace-dialog-machines")
                .debug_selector(|| "workspace-dialog-machines".into())
                .role(Role::ListBox)
                .aria_label("Machines")
                .flex()
                .flex_col()
                .p(px(4.0))
                .max_h(px(PICKER_MENU_MAX_H))
                .bg(theme.raised)
                .rounded(px(PICKER_MENU_RADIUS))
                .shadow(shadow)
                .type_style(Type::Small)
                .text_color(theme.foreground)
                .overflow_y_scroll()
                .track_scroll(self.machine_scroll.handle())
                .occlude()
                .children(items);
            // A press outside the list, the picker included, closes it.
            let list = placed(&self.machine_anchor, list)
                .gap(PICKER_MENU_GAP)
                .match_width()
                .on_dismiss(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    if let Body::Form(f) = &mut this.body {
                        f.close_menu();
                    }
                    cx.notify();
                }));
            deferred(list).with_priority(2)
        });
        div().relative().w_full().child(trigger).children(menu)
    }

    /// The removal's confirmation: what removal does, then when Shelbi
    /// won't do it, and Remove workspace (never the default).
    fn render_confirm(&self, confirm: &RemoveConfirm, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let busy = confirm.busy();
        let keys = self.keyboard && self.focus.is_focused(window);
        let focus = keys.then(|| match confirm.focus() {
            ConfirmFocus::Cancel => DialogFocus::Cancel,
            ConfirmFocus::Remove => DialogFocus::Confirm,
        });
        let me = cx.weak_entity();
        let me2 = me.clone();
        let [what, when] = confirm.paragraphs();
        let dialog = ui::confirm_dialog("workspace-remove", confirm.title(), format!("{what}\n\n{when}"), "Remove workspace", theme)
            .error(confirm.error().map(str::to_string))
            .focus(focus)
            .busy(busy.then_some("Remove workspace"))
            .on_cancel(move |_, window, cx| {
                me.update(cx, |this, cx| this.click_confirm(ConfirmFocus::Cancel, window, cx)).ok();
            })
            .on_confirm(move |_, window, cx| {
                me2.update(cx, |this, cx| this.click_confirm(ConfirmFocus::Remove, window, cx)).ok();
            });
        div()
            .id("workspace-remove-prompt")
            .debug_selector(|| "workspace-remove-prompt".into())
            .role(Role::AlertDialog)
            .aria_label(SharedString::from(confirm.title()))
            .child(dialog)
            .into_any_element()
    }
}

impl Render for WorkspaceDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A dialog: opaque over a translucent window, its fields too.
        let theme = cx.global::<Theme>().opaque();
        let root = div()
            .id("workspace-dialog-layer")
            .track_focus(&self.focus)
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .font_family("Geist")
            .type_style(Type::Base);
        let inset = self.inset;
        match &self.body {
            Body::Remove(confirm) => {
                let confirm = confirm.clone();
                let panel = self.render_confirm(&confirm, &theme, window, cx);
                root.child(dialog_scrim("workspace-dialog-scrim", inset, &theme).child(panel))
            }
            Body::Form(form) => {
                let form = (**form).clone();
                let panel = self.render_form(&form, &theme, window, cx);
                let confirm = form
                    .confirm()
                    .map(|c| dialog_scrim("workspace-remove-scrim", inset, &theme).child(self.render_confirm(c, &theme, window, cx)));
                root.child(dialog_scrim("workspace-dialog-scrim", inset, &theme).child(panel)).children(confirm)
            }
        }
    }
}
