//! The agent details editor (`dt-agent-details`, redesigned in
//! `settings-redesign` c12 after `Plans/desktop-settings-redesign.md`,
//! "Agent editor"): one agent, full window, without the sidebar. Settings ▸
//! Agents opens it (a row's click, its edit button, an agent just created);
//! the window hides the settings sidebar while it shows, as it does for the
//! workflow editor, whose titlebar pieces this reuses.
//!
//! **The titlebar row** (52 tall): room for the traffic lights, Back, the
//! agent's name with its badge (Default for a shipped agent as shipped,
//! Customized once edited, none for the user's own, as on the Agents page),
//! then Discard changes (only with unsaved edits), Save changes (disabled
//! while there are none) and a ⋮ menu: Edit YAML, Open instructions.md,
//! Duplicate, Reset to default and, after a rule, Delete agent.
//!
//! **The page** (scrolling, at most 1040 wide and centered): Name and
//! Description; then two columns. Left: Instructions (`instructions.md` in
//! a monospace text area, its footnote linking back to the shared
//! instructions) and Skills (the Settings table: each skill's name over its
//! description, Open SKILL.md and Remove on hover; Add skill opens a form
//! dialog: a name, a description and the SKILL.md body typed in, or an
//! existing skill folder or `.md` file chosen with Import). Right, 360 wide:
//! Runner (a card of inline rows, each a Select: Runner, Model, Effort,
//! Permissions, each with its "default" choice first) and Assignments (the
//! Settings table: one row per workflow status the agent runs on, opening
//! that workflow's editor). The note on when changes apply closes it.
//!
//! Every field edits a draft ([`AgentEditorState`]) through
//! `shelbi_state::agents_config`; nothing is written until Save. Selects
//! apply when picked, text fields as typed (Name at Save, since a rename
//! moves the agent's directory). A change the model refuses shows its
//! message under the field it concerns; a failed save, open or job shows as
//! a callout over the page. Discard reverts; Back, Esc, Edit YAML,
//! Duplicate, an assignment row and the footnotes' links ask to save or
//! discard unsaved edits first (Cancel, Don't save, Save). Delete agent asks
//! to confirm in the shared confirm dialog.
//!
//! **Edit YAML** opens the agent's `agent.yaml` in the user's editor; when
//! the window comes back to the front, the files are read again into a
//! clean draft (a draft edited meanwhile is kept, and its save is refused
//! should it overwrite the hand edit).

use std::sync::Arc;

use gpui::{
    div, prelude::*, px, AnyElement, App, ClickEvent, Context, Div, Entity, EventEmitter, Focusable,
    PathPromptOptions, ScrollHandle, SharedString, Stateful, Subscription, Window,
};
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState, Textarea, TextareaState};
use shelbi_app::harness_picker::CUSTOM_MODEL;
use shelbi_app::source::{ProjectHandle, ProjectSource};
use shelbi_core::RunnerKind;
use shelbi_state::agents_config::{AgentsConfig, Assignment};

use super::agent_editor_state::{
    delete_title, leave_title, run_delete, run_duplicate, run_save, AgentEditorState, AgentFile, Change, Choice, Field,
    Leave, SaveJob, SaveOutcome, APPLY_NOTE, ASSIGNMENTS_HELPER, DELETE_MESSAGE, DESCRIPTION_PLACEHOLDER, IMPORT_HELP,
    INSTRUCTIONS_HELPER, LEAVE_MESSAGE, NOT_ASSIGNED, NOT_ASSIGNED_HINT, PROJECT_DEFAULT, PROJECT_SETTINGS,
    RUNNER_DEFAULT, SHARED_LINK, SHARED_NOTE, SKILLS_EMPTY, SKILLS_EMPTY_HELP, SKILL_DESCRIPTION_PLACEHOLDER,
};
use super::agents_state::runner_label;
use super::harness_picker::{watch_runner_models, CustomModel};
use super::settings_ui::table::{self, action_label, Body, Cell, Column, Empty, Name, Pill, Row, RowAction, TableEvent, TableState};
use super::settings_ui::{
    self as ui, callout, card, confirm_dialog, footnote, form_dialog, form_field, row_inline, row_stacked, scrim, section,
    CalloutTone, Skeleton, CONFIRM_W,
};
use super::sidebar;
use super::workflow_editor::{discard_link, dropdown, menu_item, menu_rule, toolbar_button, MENU_W};
use crate::assets::{heroicon, icons};
use crate::elements::select::{Select, SelectEvent, SelectGroup, SelectOption, SelectWidth};
use crate::elements::terminal::metrics::PRIMARY_FAMILY;
use crate::elements::{controls, window_drag};
use crate::theme::card;
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography, UI_FAMILY};
use crate::theme::Theme;

/// The page's widest, centered in the window (it stops stretching on wide
/// windows), and the right column's width.
const PAGE_MAX_W: f32 = 1040.0;
const SIDE_W: f32 = 360.0;
/// Between the columns, and between sections (the scaffold's).
const COLUMN_GAP: f32 = ui::SECTION_GAP;
/// The Name field's width, and the gap to Description.
const NAME_W: f32 = 240.0;
const FIELD_GAP: f32 = 24.0;
/// A field's label to its control.
const LABEL_GAP: f32 = 8.0;
/// The instructions' text area.
const INSTRUCTIONS_H: f32 = 410.0;
/// The Add skill form's SKILL.md body.
const SKILL_BODY_H: f32 = 160.0;
/// A Runner row's Select (label left, at the right column's width).
const PICKER_W: f32 = 180.0;
/// A Runner Select's menu, at least (model names run long).
const PICKER_MENU_W: f32 = 240.0;
/// The Skills head's title to its count.
const COUNT_GAP: f32 = 8.0;
/// A text area's own inset (about 9 across, 4 down) makes up the rest of
/// the field's 16.
const AREA_PAD: f32 = 16.0;
/// An assignment row's status glyph and chevron, and their gaps.
const GLYPH: f32 = 16.0;
const GLYPH_GAP: f32 = 8.0;
/// The leave prompt's padding (the confirm dialog's).
const CONFIRM_PAD: f32 = 24.0;
/// The table ids: their debug selectors are `agent-skill-row-<name>`,
/// `agent-skill-open-<name>`, `agent-assignment-row-<workflow>-<status>`, ...
const SKILLS_TABLE: &str = "agent-skill";
const ASSIGNMENTS_TABLE: &str = "agent-assignment";

/// What the editor tells the settings view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentEditorEvent {
    /// Back to Settings ▸ Agents.
    Close,
    /// Open workflow `.0` in the workflow editor.
    OpenWorkflow(String),
    /// Settings ▸ Workflows.
    ShowWorkflows,
}

/// The menu that's open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Menu {
    More,
    Runner,
    Model,
    Effort,
    Permissions,
}

/// The Runner card's Selects, in their order.
const PICKERS: [Menu; 4] = [Menu::Runner, Menu::Model, Menu::Effort, Menu::Permissions];

impl Menu {
    /// A picker's slot in [`AgentEditor::pickers`] (More has none).
    fn slot(self) -> Option<usize> {
        PICKERS.iter().position(|m| *m == self)
    }

    /// A picker's Select id: its parts are `{id}-button`, `{id}-menu`,
    /// `{id}-option-{ix}`.
    fn id(self) -> &'static str {
        match self {
            Menu::Runner => "agent-runner",
            Menu::Model => "agent-model",
            Menu::Effort => "agent-effort",
            Menu::Permissions => "agent-permissions",
            Menu::More => "agent-editor-menu",
        }
    }
}

/// What a Runner Select shows, as last pushed to it.
#[derive(Debug, Clone, PartialEq)]
struct PickerSpec {
    labels: Vec<String>,
    /// Custom model… after the options (Model's).
    custom: bool,
    selected: Option<usize>,
    /// The trigger's text when no option is current.
    value: Option<String>,
    enabled: bool,
    tooltip: Option<String>,
}

/// A Runner Select: the component, what each option does (`None`: Custom
/// model…), and what it was last shown.
struct Picker {
    select: Entity<Select>,
    actions: Vec<Option<Change>>,
    shown: Option<PickerSpec>,
}

/// What `menu`'s Select should show for `state`, and what each of its
/// options does. `custom_open` keeps "Custom model…" selected while the
/// custom model input is open.
fn picker_spec(state: &AgentEditorState, menu: Menu, custom_open: bool) -> (PickerSpec, Vec<Option<Change>>) {
    let agent = state.agent();
    let blocked = state.options_blocked();
    let (choices, fallback, custom, blocked, tooltip): (Vec<Choice>, String, bool, Option<String>, Option<&str>) =
        match menu {
            Menu::Runner => (
                state.runner_choices(),
                agent.preferred_runner().map_or(PROJECT_DEFAULT, runner_label).to_string(),
                false,
                None,
                Some("Preferred runner"),
            ),
            Menu::Model => (state.model_choices(), state.model().unwrap_or(RUNNER_DEFAULT).to_string(), true, blocked, None),
            Menu::Effort => (state.effort_choices(), RUNNER_DEFAULT.to_string(), false, blocked, Some("Reasoning effort")),
            Menu::Permissions | Menu::More => (state.permission_choices(), PROJECT_SETTINGS.to_string(), false, None, None),
        };
    let selected = if custom && custom_open {
        Some(choices.len())
    } else {
        choices.iter().position(|c| c.current)
    };
    let mut actions: Vec<Option<Change>> = choices.iter().map(|c| Some(c.change.clone())).collect();
    if custom {
        actions.push(None);
    }
    let spec = PickerSpec {
        labels: choices.into_iter().map(|c| c.label).collect(),
        custom,
        selected,
        value: selected.is_none().then_some(fallback),
        enabled: blocked.is_none(),
        tooltip: blocked.or(tooltip.map(str::to_string)),
    };
    (spec, actions)
}

/// The Add skill form's fields.
struct SkillForm {
    name: Entity<InputState>,
    description: Entity<InputState>,
    body: Entity<TextareaState>,
}

/// The agent details editor.
pub struct AgentEditor {
    /// The window's project, read through its source.
    source: Arc<dyn ProjectSource>,
    /// The window's project, saved through it (wherever it lives).
    handle: ProjectHandle,
    /// `None` until the agents have loaded.
    state: Option<AgentEditorState>,
    load_error: Option<String>,
    name: Entity<InputState>,
    description: Entity<InputState>,
    instructions: Entity<TextareaState>,
    skill_form: Option<SkillForm>,
    /// The Runner card's Selects: Runner, Model, Effort, Permissions.
    pickers: [Picker; 4],
    /// The Skills and Assignments tables' sort and keyboard row.
    skills_table: Entity<TableState>,
    assignments_table: Entity<TableState>,
    /// Loading's skeleton, held back 150ms.
    skeleton: Entity<Skeleton>,
    /// The ⋮ menu, while it's open (a picker's is its Select's).
    menu: Option<Menu>,
    /// Where the open menu's button last painted (its own click toggles it).
    menu_anchor: style::Anchor,
    scroll: ScrollHandle,
    /// Read the files again when the window is next active (Edit YAML sent
    /// the user to their editor).
    reload_on_return: bool,
    /// Model ▸ Custom model…: the name being typed (Return sets it, Esc
    /// puts the picker back), and its subscription.
    custom_model: Option<CustomModel>,
    /// Waiting off the UI thread for OpenCode's model list, to redraw the
    /// pickers when it answers.
    watching_models: Option<RunnerKind>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<AgentEditorEvent> for AgentEditor {}

impl AgentEditor {
    /// Edit agent `name` of `project`, from `config` when the caller has it
    /// loaded (else it is read off the UI thread; a test's editor reads no
    /// disk).
    pub fn new(
        handle: &ProjectHandle,
        name: &str,
        config: Option<AgentsConfig>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name_input = cx.new(|cx| InputState::new(window, cx));
        let description = cx.new(|cx| InputState::new(window, cx));
        let instructions = cx.new(|cx| TextareaState::new(window, cx));
        let pickers = PICKERS.map(|menu| Picker {
            select: cx.new(|cx| {
                let mut s = Select::new(menu.id(), cx);
                s.set_width(SelectWidth::Fixed(PICKER_W), cx);
                s.set_menu_width(PICKER_MENU_W, cx);
                s
            }),
            actions: Vec::new(),
            shown: None,
        });
        let skills_table = cx.new(|cx| TableState::new(SKILLS_TABLE, cx));
        let assignments_table = cx.new(|cx| TableState::new(ASSIGNMENTS_TABLE, cx));
        let mut subscriptions = vec![
            cx.subscribe_in(&name_input, window, |this, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = input.read(cx).value().to_string();
                    if let Some(state) = this.state.as_mut() {
                        state.type_name(&text);
                    }
                    cx.notify();
                }
            }),
            cx.subscribe_in(&description, window, |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.typed(cx);
                }
            }),
            cx.subscribe_in(&instructions, window, |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.typed(cx);
                }
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() && std::mem::take(&mut this.reload_on_return) {
                    this.read_again(window, cx);
                }
            }),
            cx.subscribe_in(&skills_table, window, |this, _, event: &TableEvent, window, cx| {
                this.skills_event(event, window, cx)
            }),
            cx.subscribe_in(&assignments_table, window, |this, _, event: &TableEvent, window, cx| {
                if let TableEvent::Open(id) = event {
                    this.open_assignment(id, window, cx);
                }
            }),
        ];
        for (menu, picker) in PICKERS.into_iter().zip(&pickers) {
            subscriptions.push(cx.subscribe_in(&picker.select, window, move |this, _, event: &SelectEvent, window, cx| {
                match *event {
                    SelectEvent::Picked(ix) => this.picked(menu, ix, window, cx),
                    // A Select opening closes the ⋮ menu.
                    SelectEvent::OpenChanged(true) => {
                        this.menu = None;
                        cx.notify();
                    }
                    SelectEvent::OpenChanged(false) => {}
                }
            }));
        }
        let mut editor = AgentEditor {
            source: handle.source.clone(),
            handle: handle.clone(),
            state: None,
            load_error: None,
            name: name_input,
            description,
            instructions,
            skill_form: None,
            pickers,
            skills_table,
            assignments_table,
            skeleton: cx.new(Skeleton::new),
            menu: None,
            menu_anchor: Default::default(),
            scroll: ScrollHandle::new(),
            reload_on_return: false,
            custom_model: None,
            watching_models: None,
            _subscriptions: subscriptions,
        };
        match config {
            Some(config) if config.agent(name).is_some() => editor.show(AgentEditorState::new(config, name), window, cx),
            Some(_) => editor.load_error = Some(format!("There is no agent named {name}.")),
            None if cfg!(test) => editor.load_error = Some("The agents haven’t loaded.".into()),
            None => editor.load(name.to_string(), window, cx),
        }
        editor
    }

    /// Read the agents off the UI thread and edit `name`.
    fn load(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.source.clone();
        let read = cx.background_executor().spawn(async move { source.agents_config() });
        cx.spawn_in(window, async move |this, cx| {
            let config = read.await;
            this.update_in(cx, |this, window, cx| {
                match config {
                    Ok(config) if config.agent(&name).is_some() => {
                        this.show(AgentEditorState::new(config, &name), window, cx)
                    }
                    Ok(_) => this.load_error = Some(format!("There is no agent named {name}.")),
                    Err(e) => this.load_error = Some(format!("Couldn’t read the agents: {e}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Edit `state` from here on: every field shows it.
    fn show(&mut self, state: AgentEditorState, window: &mut Window, cx: &mut Context<Self>) {
        self.state = Some(state);
        self.menu = None;
        self.skill_form = None;
        self.custom_model = None;
        self.sync(true, window, cx);
    }

    /// Put the draft's values in the fields: all of them (`force`), or
    /// those not being typed in.
    fn sync(&mut self, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let a = state.agent();
        let fields = [
            (self.name.clone(), state.typed_name().to_string()),
            (self.description.clone(), a.description().unwrap_or_default().to_string()),
        ];
        for (input, value) in fields {
            let typing = input.read(cx).focus_handle(cx).is_focused(window);
            if (force || !typing) && input.read(cx).value() != value.as_str() {
                input.update(cx, |s, cx| s.set_value(value, window, cx));
            }
        }
        let text = a.instructions().to_string();
        let typing = self.instructions.read(cx).focus_handle(cx).is_focused(window);
        if (force || !typing) && self.instructions.read(cx).value() != text.as_str() {
            self.instructions.update(cx, |s, cx| s.set_value(text, window, cx));
        }
    }

    /// What the text fields hold, as changes (Save applies those that
    /// differ from the draft).
    fn texts(&self, cx: &App) -> Vec<Change> {
        let mut out = vec![
            Change::Description(self.description.read(cx).value().to_string()),
            Change::Instructions(self.instructions.read(cx).value().to_string()),
        ];
        if let Some(custom) = &self.custom_model {
            out.push(Change::Model(custom.value(cx)));
        }
        out
    }

    /// Whether the open Custom model field holds a model different from the draft.
    fn custom_model_dirty(&self, cx: &App) -> bool {
        let (Some(custom), Some(state)) = (&self.custom_model, self.state.as_ref()) else {
            return false;
        };
        state.differs(&Change::Model(custom.value(cx)))
    }

    /// A text field changed: make each text change that differs from the
    /// draft (none does when the view itself filled the field).
    fn typed(&mut self, cx: &mut Context<Self>) {
        let texts = self.texts(cx);
        let Some(state) = self.state.as_mut() else {
            return;
        };
        for change in texts {
            if state.differs(&change) {
                state.change(change);
            }
        }
        cx.notify();
    }

    /// Make `change` (a picker's, a button's). Returns whether it was made.
    fn change(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.menu = None;
        let reset = change == Change::Reset;
        if matches!(change, Change::Reset | Change::PreferredRunner(_) | Change::Model(_)) {
            self.custom_model = None;
        }
        let made = self.state.as_mut().is_some_and(|s| s.change(change));
        if reset && made {
            self.sync(true, window, cx);
        }
        cx.notify();
        made
    }

    fn toggle_menu(&mut self, menu: Menu, cx: &mut Context<Self>) {
        self.menu = if self.menu == Some(menu) { None } else { Some(menu) };
        cx.notify();
    }

    /// Option `ix` of `menu`'s Select was picked: its change, or Custom
    /// model….
    fn picked(&mut self, menu: Menu, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(slot) = menu.slot() else {
            return;
        };
        match self.pickers[slot].actions.get(ix).cloned() {
            Some(Some(change)) => {
                self.change(change, window, cx);
            }
            Some(None) => self.open_custom_model(window, cx),
            None => {}
        }
    }

    /// Show the draft in the Runner Selects: each is told only what
    /// changed since it was last shown (a Select redraws when told).
    fn sync_pickers(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let custom_open = self.custom_model.is_some();
        for (menu, picker) in PICKERS.into_iter().zip(self.pickers.iter_mut()) {
            let (spec, actions) = picker_spec(state, menu, menu == Menu::Model && custom_open);
            picker.actions = actions;
            if picker.shown.as_ref() == Some(&spec) {
                continue;
            }
            let shown = spec.clone();
            picker.select.update(cx, |s, cx| {
                let options = spec.labels.into_iter().map(SelectOption::new).collect();
                let mut groups = vec![SelectGroup::new(options)];
                if spec.custom {
                    groups.push(SelectGroup::new(vec![SelectOption::new(CUSTOM_MODEL)]).rule_before().pinned());
                }
                s.set_groups(groups, cx);
                s.set_selected(spec.selected, cx);
                s.set_value(spec.value.map(SelectOption::new), cx);
                s.set_enabled(spec.enabled, cx);
                s.set_tooltip(spec.tooltip.map(SharedString::from), cx);
            });
            picker.shown = Some(shown);
        }
    }

    /// Close whichever Runner Select is open. Returns whether one was.
    fn dismiss_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(open) = self.pickers.iter().find(|p| p.select.read(cx).is_open()) else {
            return false;
        };
        open.select.clone().update(cx, |s, cx| s.dismiss(window, cx));
        true
    }

    /// A Skills table event: a row (or its pencil) opens the skill's
    /// SKILL.md, its trash (or ⌘⌫) removes it from the draft, the empty
    /// state's action adds one.
    fn skills_event(&mut self, event: &TableEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            TableEvent::Open(name) | TableEvent::Action { row: name, action: "open" } => {
                self.leave(Leave::Open(AgentFile::Skill(name.to_string())), Some(window), cx)
            }
            TableEvent::Action { row: name, action: "remove" } | TableEvent::Delete(name) => {
                self.change(Change::RemoveSkill(name.to_string()), window, cx);
            }
            TableEvent::EmptyAction => self.open_skill_form(window, cx),
            TableEvent::Action { .. }
            | TableEvent::Menu(_)
            | TableEvent::Sorted(_)
            | TableEvent::Reordered { .. }
            | TableEvent::Retry
            | TableEvent::Escape => {}
        }
    }

    /// An assignment row: open its workflow (asking first about unsaved
    /// edits).
    fn open_assignment(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(a) = self.state.as_ref().and_then(|s| s.assignments().into_iter().find(|a| assignment_id(a) == id))
        else {
            return;
        };
        self.leave(Leave::Workflow { name: a.workflow.clone(), status: Some(a.status.clone()) }, Some(window), cx);
    }

    /// Model ▸ Custom model…: a field under the picker, focused, holding
    /// the model set now.
    pub fn open_custom_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        if let Some(custom) = &self.custom_model {
            custom.input().update(cx, |s, cx| s.focus(window, cx));
            cx.notify();
            return;
        }
        let current = self.state.as_ref().and_then(|s| s.model()).map(str::to_string);
        self.custom_model = Some(CustomModel::open(
            current.as_deref(),
            |this: &mut Self, model, window, cx| {
                this.custom_model = None;
                this.change(Change::Model(model), window, cx);
            },
            window,
            cx,
        ));
        cx.notify();
    }

    /// The Custom model field, while it's open.
    #[cfg(test)]
    pub fn custom_model_field(&self) -> Option<Entity<InputState>> {
        self.custom_model.as_ref().map(|c| c.input().clone())
    }

    // -----------------------------------------------------------------------
    // Skills

    /// Add skill: the form under the header, its name focused.
    fn open_skill_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        if self.skill_form.is_none() {
            let name = cx.new(|cx| InputState::new(window, cx));
            let description = cx.new(|cx| InputState::new(window, cx));
            let body = cx.new(|cx| TextareaState::new(window, cx));
            name.update(cx, |s, cx| s.focus(window, cx));
            self.skill_form = Some(SkillForm { name, description, body });
        }
        cx.notify();
    }

    fn close_skill_form(&mut self, cx: &mut Context<Self>) {
        self.skill_form = None;
        if let Some(state) = self.state.as_mut() {
            state.clear_error_at(&Field::NewSkill);
        }
        cx.notify();
    }

    /// The form's Add: the skill goes into the draft and the form closes,
    /// or the model's refusal shows in it.
    fn add_skill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.skill_form else {
            return;
        };
        let change = Change::AddSkill {
            name: form.name.read(cx).value().to_string(),
            description: form.description.read(cx).value().to_string(),
            body: form.body.read(cx).value().to_string(),
        };
        if self.change(change, window, cx) {
            self.skill_form = None;
        }
    }

    /// The form's Import: choose a skill folder (or a `.md` file) and copy
    /// it into the draft.
    fn import_skill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: false,
            prompt: Some("Import".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                if this.change(Change::ImportSkill(path), window, cx) {
                    this.skill_form = None;
                }
            })
            .ok();
        })
        .detach();
    }

    // -----------------------------------------------------------------------
    // Save, Discard, leaving

    /// Save changes.
    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let texts = self.texts(cx);
        let job = self.state.as_mut().and_then(|s| s.begin_save(texts));
        self.run_save(job, window, cx);
    }

    fn run_save(&mut self, job: Option<SaveJob>, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let Some(job) = job else {
            cx.notify();
            return;
        };
        self.custom_model = None;
        let store = self.handle.clone();
        let save = cx.background_executor().spawn(async move { run_save(job, &store) });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = save.await;
            this.update_in(cx, |this, window, cx| this.saved(outcome, window, cx)).ok();
        })
        .detach();
        cx.notify();
    }

    fn saved(&mut self, outcome: SaveOutcome, window: &mut Window, cx: &mut Context<Self>) {
        let ok = outcome.is_ok();
        let then = self.state.as_mut().and_then(|s| s.saved(outcome));
        if ok {
            self.sync(true, window, cx);
        }
        if let Some(then) = then {
            self.go(then, window, cx);
        }
        cx.notify();
    }

    /// Discard changes: the draft goes back to the files (read again when
    /// they changed under the last save).
    pub fn discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.skill_form = None;
        self.custom_model = None;
        let reload = self.state.as_mut().is_some_and(AgentEditorState::discard);
        self.sync(true, window, cx);
        if reload && !cfg!(test) {
            self.read_again(window, cx);
        }
        cx.notify();
    }

    /// Read the files again into the draft, unless it holds edits (or a
    /// save is running) by the time they're read. Closes when the agent is
    /// gone from them.
    fn read_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.source.clone();
        let read = cx.background_executor().spawn(async move { source.agents_config() });
        cx.spawn_in(window, async move |this, cx| {
            let config = read.await;
            this.update_in(cx, |this, window, cx| {
                let Some(state) = this.state.as_mut() else {
                    return;
                };
                if state.is_dirty() || state.busy() {
                    return;
                }
                match config {
                    Ok(config) => {
                        if state.reloaded(config) {
                            this.sync(true, window, cx);
                        } else {
                            cx.emit(AgentEditorEvent::Close);
                        }
                    }
                    Err(e) => this.load_error = Some(format!("Couldn’t read the agents: {e}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Open one of the agent's files (as saved: `agent.yaml`,
    /// `instructions.md`, a skill's `SKILL.md`) in the user's editor; the
    /// draft is read again when the window comes back to the front.
    fn edit_file(&mut self, file: AgentFile, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let path = state.file(&file);
        let label = file.label();
        self.reload_on_return = true;
        if self.handle.link.is_remote() {
            // The file is on the far machine: an editor session there.
            let file = shelbi_app::far::FarFile::path(path.to_string_lossy());
            super::far_editor::open_from(&self.handle.link, file, label.to_string(), cx, |this: &mut Self, e, cx| {
                if let Some(state) = this.state.as_mut() {
                    state.open_failed(e);
                    cx.notify();
                }
            });
            return;
        }
        let open = cx.background_executor().spawn(async move {
            if !path.exists() {
                return Err(format!("Couldn’t find {label}."));
            }
            super::external_edit::open_file(&path).map_err(|e| format!("Couldn’t open {label}: {e}"))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = open.await;
            this.update(cx, |this, cx| {
                if let (Err(e), Some(state)) = (result, this.state.as_mut()) {
                    state.open_failed(e);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Back (or Esc): close, asking first about unsaved edits. Esc with a
    /// dialog up, a menu or the Add skill form open closes that instead.
    pub fn back(&mut self, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            cx.notify();
            return;
        }
        if let Some(state) = self.state.as_mut() {
            if state.prompt().is_some() {
                state.cancel_prompt();
                cx.notify();
                return;
            }
            if state.confirming_delete() {
                state.cancel_delete();
                cx.notify();
                return;
            }
        }
        if self.skill_form.is_some() {
            self.close_skill_form(cx);
            return;
        }
        self.leave(Leave::Back, None, cx);
    }

    /// Leave for `then`, or put the prompt up first.
    fn leave(&mut self, then: Leave, window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.menu = None;
        if let Some(custom) = &self.custom_model {
            let change = Change::Model(custom.value(cx));
            if let Some(state) = self.state.as_mut() {
                if state.differs(&change) {
                    state.change(change);
                }
            }
        }
        let go = match self.state.as_mut() {
            Some(state) => state.leave(then),
            None => Some(then),
        };
        match (go, window) {
            (Some(then), Some(window)) => self.go(then, window, cx),
            (Some(Leave::Back | Leave::SharedInstructions), None) => cx.emit(AgentEditorEvent::Close),
            _ => {}
        }
        cx.notify();
    }

    fn go(&mut self, then: Leave, window: &mut Window, cx: &mut Context<Self>) {
        match then {
            Leave::Back | Leave::SharedInstructions => cx.emit(AgentEditorEvent::Close),
            Leave::Workflow { name, .. } => cx.emit(AgentEditorEvent::OpenWorkflow(name)),
            Leave::Workflows => cx.emit(AgentEditorEvent::ShowWorkflows),
            Leave::Duplicate => self.duplicate(window, cx),
            Leave::Open(file) => self.edit_file(file, window, cx),
        }
    }

    /// Copy the agent as saved and edit the copy.
    fn duplicate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.state.as_mut() else {
            return;
        };
        let (name, copy) = (state.name().to_string(), state.duplicate_name());
        let Some(base) = state.begin_job() else {
            return;
        };
        let job = cx.background_executor().spawn({
            let copy = copy.clone();
            let store = self.handle.clone();
            async move { run_duplicate(base, &name, &copy, &store) }
        });
        cx.spawn_in(window, async move |this, cx| {
            let done = job.await;
            this.update_in(cx, |this, window, cx| {
                match done {
                    Ok(config) => this.show(AgentEditorState::new(config, &copy), window, cx),
                    Err(e) => {
                        if let Some(state) = this.state.as_mut() {
                            state.job_failed(e);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The confirm's Delete: delete the agent (as saved) and close.
    fn delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let Some(state) = self.state.as_mut() else {
            return;
        };
        if state.delete_blocked().is_some() {
            return;
        }
        let name = state.name().to_string();
        let Some(base) = state.begin_job() else {
            return;
        };
        let store = self.handle.clone();
        let job = cx.background_executor().spawn(async move { run_delete(base, &name, &store) });
        cx.spawn_in(window, async move |this, cx| {
            let done = job.await;
            this.update(cx, |this, cx| {
                match done {
                    Ok(()) => cx.emit(AgentEditorEvent::Close),
                    Err(e) => {
                        if let Some(state) = this.state.as_mut() {
                            state.job_failed(e);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }
}

#[cfg(any(test, feature = "visual-check"))]
impl AgentEditor {
    /// Make `change` as its control would.
    pub fn make(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        self.change(change, window, cx);
    }

    pub fn state(&self) -> Option<&AgentEditorState> {
        self.state.as_ref()
    }
}

#[cfg(feature = "visual-check")]
impl AgentEditor {
    /// Open `menu` (the offscreen renders' menus).
    pub fn offscreen_open_menu(&mut self, menu: Menu, window: &mut Window, cx: &mut Context<Self>) {
        match menu.slot() {
            Some(slot) => {
                self.sync_pickers(cx);
                let select = self.pickers[slot].select.clone();
                select.update(cx, |s, cx| s.open(window, cx));
            }
            None => self.menu = Some(menu),
        }
        cx.notify();
    }

    /// Open the Add skill form, filled in.
    pub fn offscreen_add_skill(&mut self, name: &str, description: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open_skill_form(window, cx);
        if let Some(form) = &self.skill_form {
            form.name.update(cx, |s, cx| s.set_value(name.to_string(), window, cx));
            form.description.update(cx, |s, cx| s.set_value(description.to_string(), window, cx));
        }
    }

    /// Focus the Instructions box (as a click into it does).
    pub fn offscreen_focus_instructions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.instructions.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    /// Ask to confirm Delete (as its menu item does).
    pub fn offscreen_ask_delete(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = self.state.as_mut() {
            state.ask_delete();
        }
        cx.notify();
    }
}

#[cfg(test)]
impl AgentEditor {
    pub fn name_field(&self) -> Entity<InputState> {
        self.name.clone()
    }

    pub fn description_field(&self) -> Entity<InputState> {
        self.description.clone()
    }

    pub fn instructions_field(&self) -> Entity<TextareaState> {
        self.instructions.clone()
    }

    /// The Add skill form's name, description and body, while it's open.
    pub fn skill_fields(&self) -> Option<(Entity<InputState>, Entity<InputState>, Entity<TextareaState>)> {
        self.skill_form.as_ref().map(|f| (f.name.clone(), f.description.clone(), f.body.clone()))
    }

    /// The debug selector of `menu`'s option whose choice key is `key`
    /// ("generic", "opus", "default"; "custom" is Custom model…).
    pub fn option_selector(&self, menu: Menu, key: &str) -> String {
        let state = self.state.as_ref().expect("loaded");
        let choices = match menu {
            Menu::Runner => state.runner_choices(),
            Menu::Model => state.model_choices(),
            Menu::Effort => state.effort_choices(),
            Menu::Permissions | Menu::More => state.permission_choices(),
        };
        let ix = if key == "custom" {
            choices.len()
        } else {
            choices.iter().position(|c| c.key == key).unwrap_or_else(|| panic!("{key} is one of {menu:?}'s choices"))
        };
        format!("{}-option-{ix}", menu.id())
    }

    /// The label currently selected in `menu`'s Select trigger.
    pub fn picker_selected_label(&self, menu: Menu) -> Option<String> {
        let slot = menu.slot()?;
        let spec = self.pickers[slot].shown.as_ref()?;
        match spec.selected {
            Some(ix) if spec.custom && ix == spec.labels.len() => Some(CUSTOM_MODEL.to_string()),
            Some(ix) => spec.labels.get(ix).cloned(),
            None => spec.value.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Rendering helpers

/// An assignment row's id in the Assignments table.
fn assignment_id(a: &Assignment) -> String {
    format!("{}-{}", a.workflow, a.status)
}

/// A page field's label over its control (`BaseMedium`, `text_loud`, 8
/// above the control), and its error under it.
fn labeled(label: &'static str, control: impl IntoElement, error: Option<(String, &str)>, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(LABEL_GAP))
        .child(div().type_style(Type::BaseMedium).text_color(theme.text_loud).child(label))
        .child(control)
        .children(error.map(|(selector, e)| error_line(selector, e, theme)))
}

/// A field's error line: the 16pt triangle and the message, `Small`,
/// `error`.
fn error_line(selector: impl Into<SharedString>, text: &str, theme: &Theme) -> Div {
    let selector: SharedString = selector.into();
    div()
        .debug_selector(move || selector.to_string())
        .flex()
        .flex_row()
        .items_start()
        .gap(px(ui::ERROR_ICON_GAP))
        .type_style(Type::Small)
        .text_color(theme.error)
        .child(
            // The 16pt icon centered on the first 18pt line.
            div()
                .flex_none()
                .py(px(1.0))
                .child(heroicon(icons::EXCLAMATION_TRIANGLE).size(px(ui::ERROR_ICON)).text_color(theme.error)),
        )
        .child(div().flex_1().min_w_0().child(text.to_string()))
}

/// A link in a footnote: the `link` color, underlined on hover.
fn link(id: &'static str, text: &'static str, theme: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.into())
        .flex_none()
        .cursor_pointer()
        .text_color(theme.link)
        .hover(|s| s.underline())
        .child(text)
}

/// A single-line text field over `input` in the field treatment (the
/// `toolbar` tint in a 1px edge, the focus ring while it has the keys, the
/// `error` edge while `invalid`), `placeholder` while empty. A `readonly`
/// one's text can be selected and copied but not changed, and reads
/// `muted`. `theme` is the surface's (a dialog's opaque one).
#[allow(clippy::too_many_arguments)]
fn text_field(
    input: &Entity<InputState>,
    selector: &'static str,
    placeholder: Option<&'static str>,
    invalid: bool,
    readonly: bool,
    theme: &Theme,
    window: &Window,
    cx: &App,
) -> Div {
    let focused = input.read(cx).focus_handle(cx).is_focused(window);
    let empty = input.read(cx).value().is_empty();
    let content = div()
        .relative()
        .flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .items_center()
        .child(
            Input::new(input)
                .appearance(false)
                .readonly(readonly)
                .h_full()
                .px_0()
                .type_style(Type::Base)
                .text_color(if readonly { theme.muted } else { theme.form_text }),
        )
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
                    .child(text),
            )
        });
    let frame = if invalid {
        controls::invalid_field(content, focused, theme)
    } else {
        controls::field(content, focused, theme)
    };
    frame.debug_selector(move || selector.into()).w_full().min_w_0()
}

/// A monospace text area over `input` in the field treatment, `height`
/// tall, in the terminal face at 13 / 18. `theme` is the surface's.
fn markdown_field(
    input: &Entity<TextareaState>,
    selector: &'static str,
    height: f32,
    theme: &Theme,
    window: &Window,
    cx: &App,
) -> Div {
    let focused = input.read(cx).focus_handle(cx).is_focused(window);
    let well = div()
        .flex()
        // The text area's own inset (about 9 across, 4 down) makes up the
        // rest of the field's 16.
        .px(px(AREA_PAD - 9.0))
        .py(px(AREA_PAD - 4.0))
        .font_family(PRIMARY_FAMILY)
        .text_color(theme.form_text)
        // On the text area itself: the component's own 1.25rem line would
        // set 20pt lines, and its glyph measure follows its own font.
        .child(
            div().flex().flex_1().min_w_0().child(
                Textarea::new(input)
                    .appearance(false)
                    .h_full()
                    .font_family(PRIMARY_FAMILY)
                    .text_size(px(13.0))
                    .line_height(px(18.0)),
            ),
        );
    controls::field_area(well, focused, theme)
        .debug_selector(move || selector.into())
        .flex_none()
        .w_full()
        .h(px(height))
}

/// A monospace text area (`Desktop/Terminal`) in the text box's edge and
/// well, `height` tall (onboarding's instructions; the editor itself uses
/// the field treatment, [`markdown_field`]).
pub(super) fn markdown_area(
    input: &Entity<TextareaState>,
    selector: &'static str,
    height: f32,
    window: &Window,
    cx: &App,
) -> Div {
    let theme = Theme::of(cx);
    let focused = input.read(cx).focus_handle(cx).is_focused(window);
    // The controls' frame, not a hand-made one: in a translucent window the
    // `textbox` well is a tint, and an edge drawn as a fill under it shows
    // through the whole box (the focus ring's blue, the border's gray).
    // `edged` draws a real 1px border there instead.
    controls::textarea_frame(
        div()
            .flex()
            // The text area's own inset (about 9pt across, 8pt down)
            // makes up the rest of the frame's 16pt.
            .px(px(7.0))
            .py(px(8.0))
            .type_style(Type::Base)
            .font_family(PRIMARY_FAMILY)
            .text_color(theme.form_text)
            // The component's own 1.25rem line would set 20pt lines.
            .child(
                Textarea::new(input)
                    .appearance(false)
                    .h_full()
                    .font_family(PRIMARY_FAMILY)
                    .text_size(px(14.0))
                    .line_height(px(18.0)),
            ),
        focused,
        &theme,
    )
    .debug_selector(move || selector.into())
    .flex_none()
    .w_full()
    .h(px(height))
}

impl Render for AgentEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        let runner = self.state.as_ref().map(|s| s.runner());
        watch_runner_models(runner, |this: &mut Self| &mut this.watching_models, self, cx);
        self.sync_pickers(cx);
        let body = match self.state.as_ref() {
            None => self.render_loading(&theme).into_any_element(),
            Some(_) => self.render_page(&theme, window, cx).into_any_element(),
        };
        let dialog = match self.state.as_ref() {
            Some(s) if s.prompt().is_some() => Some(self.render_prompt(&theme, cx)),
            Some(s) if s.confirming_delete() => Some(self.render_confirm_delete(&theme, cx)),
            _ => self.skill_form.as_ref().map(|f| self.render_skill_form(f, &theme, window, cx)),
        };
        div()
            .id("agent-editor")
            .debug_selector(|| "agent-editor".into())
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .type_style(Type::Base)
            .text_color(theme.foreground)
            // Esc anywhere in the editor, a field's included, goes Back
            // (an open Select closes first).
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                if this.dismiss_picker(window, cx) || this.custom_model.take().is_some() {
                    cx.notify();
                } else {
                    this.back(cx);
                }
                cx.stop_propagation();
            }))
            .child(self.render_titlebar(&theme, window, cx))
            .child(card::under_title_bar().child(body))
            // Under the dialogs, which cover the whole window.
            .child(card::corners(&theme))
            .children(dialog)
    }
}

impl AgentEditor {
    /// Before the agents have been read: the skeleton (after 150ms); a read
    /// that failed says so in a callout.
    fn render_loading(&self, theme: &Theme) -> impl IntoElement {
        let content = match &self.load_error {
            Some(e) => callout("agent-editor-load-error", CalloutTone::Error, e.clone(), theme).into_any_element(),
            None => self.skeleton.clone().into_any_element(),
        };
        self.column().child(content)
    }

    /// The page's centered column, padded as Settings' pages are (40
    /// above and either side, 80 below).
    fn column(&self) -> Div {
        div()
            .flex()
            .flex_col()
            .w_full()
            .max_w(px(PAGE_MAX_W + 2.0 * ui::PAGE_PAD_X))
            .mx_auto()
            .px(px(ui::PAGE_PAD_X))
            .pt(px(ui::PAGE_PAD_TOP))
            .pb(px(ui::PAGE_PAD_BOTTOM))
    }

    /// The titlebar row: the traffic lights' room, Back, the name and its
    /// badge; Discard, Save and ⋮.
    fn render_titlebar(&self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> Div {
        let lead = sidebar::beside_traffic_lights(window);
        let state = self.state.as_ref();
        let name = state.map(|s| s.name().to_string()).unwrap_or_default();
        let dirty = state.is_some_and(AgentEditorState::is_dirty) || self.custom_model_dirty(cx);
        let busy = state.is_some_and(AgentEditorState::busy);
        let badge = state.and_then(AgentEditorState::badge).map(|label| {
            div()
                .debug_selector(move || format!("agent-editor-badge-{}", label.to_lowercase()))
                .flex_none()
                .child(table::pill(&Pill::neutral(label), theme))
        });
        let back = toolbar_button("agent-editor-back", icons::ARROW_LEFT, theme)
            .tooltip(style::tooltip("Back to Agents"))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.leave(Leave::Back, Some(window), cx)));
        let discard = dirty.then(|| {
            discard_link("agent-editor-discard", theme)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.discard(window, cx)))
        });
        let save = if dirty && !busy {
            style::button("agent-editor-save", "Save changes", ButtonKind::Primary, ButtonSize::Small, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.save(window, cx)))
        } else {
            style::disabled_button(
                "agent-editor-save",
                if busy { "Saving…" } else { "Save changes" },
                ButtonKind::Primary,
                ButtonSize::Small,
                theme,
            )
        };
        let more = dropdown(
            self.menu == Some(Menu::More),
            &self.menu_anchor,
            "agent-editor-menu",
            toolbar_button("agent-editor-more", icons::ELLIPSIS_VERTICAL, theme),
            |cx| self.more_items(cx),
            MENU_W,
            true,
            |this: &mut Self, cx| this.toggle_menu(Menu::More, cx),
            |this: &mut Self, _| this.menu = None,
            cx,
        );
        div()
            .debug_selector(|| "agent-editor-titlebar".into())
            .relative()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(8.0))
            .pl(px(lead))
            .pr(px(12.0 + sidebar::WINDOW_CONTROLS_W))
            .h(px(sidebar::TITLEBAR_H))
            .pt(px(sidebar::TITLEBAR_TOP))
            // The row's empty space moves the window (it owns its titlebar
            // drag): the traffic lights' room, out of the row's flow, and
            // the rest of each side past its buttons.
            .child(
                window_drag::region("agent-editor-drag-lead")
                    .debug_selector(|| "agent-editor-drag-lead".into())
                    .absolute()
                    .top_0()
                    .left_0()
                    .w(px(lead))
                    .h_full(),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(8.0))
                    .child(back)
                    .child(
                        div()
                            .debug_selector(|| "agent-editor-title".into())
                            .flex_none()
                            .type_style(Type::BaseSemibold)
                            .text_color(theme.text_loud)
                            .child(name),
                    )
                    .children(badge)
                    .child(
                        window_drag::region("agent-editor-drag-left")
                            .debug_selector(|| "agent-editor-drag-left".into())
                            .flex_1()
                            .h(px(sidebar::TITLEBAR_ROW_H)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        window_drag::region("agent-editor-drag-right")
                            .debug_selector(|| "agent-editor-drag-right".into())
                            .flex_1()
                            .h(px(sidebar::TITLEBAR_ROW_H)),
                    )
                    .children(discard)
                    .child(save)
                    // The frame's Ellipsis Button: 30pt across, the 32pt
                    // button flush left in it.
                    .child(div().flex_none().w(px(30.0)).child(more)),
            )
    }

    /// The ⋮ menu: Edit YAML, Open instructions.md, Duplicate, Reset to
    /// default, then Delete agent after a rule (the last two at 40%, with
    /// the reason, where the model refuses them).
    fn more_items(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = Theme::of(cx);
        let Some(state) = self.state.as_ref() else {
            return Vec::new();
        };
        let inert = |row: Stateful<Div>, why: Option<String>| match why {
            Some(why) => row
                .opacity(ui::DISABLED_OPACITY)
                .cursor_default()
                .tooltip(style::tooltip(why))
                .on_click(|_, _, cx: &mut App| cx.stop_propagation()),
            None => row,
        };
        let edit_yaml = menu_item("agent-editor-edit-yaml", "Edit YAML", false, &theme).on_click(cx.listener(
            |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.leave(Leave::Open(AgentFile::Manifest), Some(window), cx)
            },
        ));
        let open_instructions = menu_item("agent-editor-edit-instructions", "Open instructions.md", false, &theme)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.leave(Leave::Open(AgentFile::Instructions), Some(window), cx)
            }));
        let duplicate = menu_item("agent-editor-duplicate", "Duplicate", false, &theme).on_click(cx.listener(
            |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.leave(Leave::Duplicate, Some(window), cx)
            },
        ));
        let reset_blocked = state.reset_blocked();
        let reset = menu_item("agent-editor-reset", "Reset to default", false, &theme);
        let reset = if reset_blocked.is_some() {
            inert(reset, reset_blocked)
        } else {
            reset.on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.change(Change::Reset, window, cx);
            }))
        };
        let delete_blocked = state.delete_blocked();
        let delete = menu_item("agent-editor-delete", "Delete agent", false, &theme).text_color(theme.error);
        let delete = if delete_blocked.is_some() {
            inert(delete, delete_blocked)
        } else {
            delete.on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.menu = None;
                if let Some(state) = this.state.as_mut() {
                    state.ask_delete();
                }
                cx.notify();
            }))
        };
        vec![
            edit_yaml.into_any_element(),
            open_instructions.into_any_element(),
            duplicate.into_any_element(),
            reset.into_any_element(),
            menu_rule(&theme).into_any_element(),
            delete.into_any_element(),
        ]
    }

    /// The page, scrolling under the titlebar: the callouts (a failed
    /// save, open or job; a notice from the last save), Name and
    /// Description, the two columns, and the note on when changes apply.
    fn render_page(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.as_ref().expect("the page draws a loaded agent");
        let error = state
            .error_at(&Field::Save)
            .map(|e| callout("agent-editor-error", CalloutTone::Error, e.to_string(), theme).into_any_element());
        let notice = state
            .notice()
            .map(|n| callout("agent-editor-notice", CalloutTone::Warning, n.to_string(), theme).into_any_element());
        let callouts: Vec<AnyElement> = error.into_iter().chain(notice).collect();
        div()
            .id("agent-details")
            .debug_selector(|| "agent-details".into())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(
                self.column()
                    .debug_selector(|| "agent-details-column".into())
                    .gap(px(ui::SECTION_GAP))
                    .when(!callouts.is_empty(), |d| {
                        d.child(div().flex().flex_col().gap(px(ui::CALLOUT_GAP)).children(callouts))
                    })
                    .child(self.render_identity(theme, window, cx))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_start()
                            .gap(px(COLUMN_GAP))
                            .w_full()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(ui::SECTION_GAP))
                                    .child(self.render_instructions(theme, window, cx))
                                    .child(self.render_skills(theme, cx)),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "agent-details-side".into())
                                    .flex()
                                    .flex_col()
                                    .flex_none()
                                    .w(px(SIDE_W))
                                    .gap(px(ui::SECTION_GAP))
                                    .child(self.render_runner(theme, window, cx))
                                    .child(self.render_assignments(theme, cx)),
                            ),
                    )
                    .child(footnote(APPLY_NOTE, theme).debug_selector(|| "agent-editor-footer".into())),
            )
    }

    /// Name and Description.
    fn render_identity(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let state = self.state.as_ref().expect("loaded");
        let name_error = state.error_at(&Field::Name);
        // A name that can't change (a shipped agent, one workflows name) is
        // read-only and says why.
        let name = match state.rename_blocked() {
            Some(why) => div()
                .id("agent-name-locked")
                .tooltip(style::tooltip(why))
                .child(text_field(&self.name, "agent-name", None, false, true, theme, window, cx))
                .into_any_element(),
            None => {
                text_field(&self.name, "agent-name", None, name_error.is_some(), false, theme, window, cx).into_any_element()
            }
        };
        let description = text_field(
            &self.description,
            "agent-description",
            Some(DESCRIPTION_PLACEHOLDER),
            state.error_at(&Field::Description).is_some(),
            false,
            theme,
            window,
            cx,
        );
        div()
            .flex()
            .flex_row()
            .items_start()
            .gap(px(FIELD_GAP))
            .w_full()
            .child(
                labeled("Name", name, name_error.map(|e| ("agent-name-error".to_string(), e)), theme)
                    .w(px(NAME_W))
                    .flex_none(),
            )
            .child(
                labeled(
                    "Description",
                    description,
                    state.error_at(&Field::Description).map(|e| ("agent-description-error".to_string(), e)),
                    theme,
                )
                .flex_1()
                .min_w_0(),
            )
    }

    /// Instructions: the title with its Markdown tag, the description, the
    /// text area and the footnote linking to the shared instructions.
    fn render_instructions(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.as_ref().expect("loaded");
        let shared = link("agent-shared-instructions-link", SHARED_LINK, theme).on_click(cx.listener(
            |this, _: &ClickEvent, window, cx| this.leave(Leave::SharedInstructions, Some(window), cx),
        ));
        let note = footnote("", theme).flex().flex_row().flex_wrap().child(shared).child(SHARED_NOTE);
        section("agent-instructions-section", theme)
            .title("Instructions")
            .description(INSTRUCTIONS_HELPER)
            .action(div().type_style(Type::Small).text_color(theme.muted).child("Markdown"))
            .child(markdown_field(&self.instructions, "agent-instructions", INSTRUCTIONS_H, theme, window, cx))
            .children(state.error_at(&Field::Instructions).map(|e| error_line("agent-instructions-error", e, theme)))
            .footnote_element(note)
    }

    /// Skills: the head (the count, Add skill) over the table, or its empty
    /// state.
    fn render_skills(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let state = self.state.as_ref().expect("loaded");
        let skills = state.skills();
        let add = style::small_icon_button("agent-add-skill", icons::PLUS, "Add skill", ButtonKind::Secondary, false, theme)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_skill_form(window, cx)));
        // The section's head, with the count after its title.
        let head = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(COUNT_GAP))
            .w_full()
            .child(div().type_style(Type::BaseSemibold).text_color(theme.text_loud).child("Skills"))
            .child(
                div()
                    .debug_selector(|| "agent-skills-count".into())
                    .flex_none()
                    .type_style(Type::Small)
                    .text_color(theme.muted)
                    .child(skills.len().to_string()),
            )
            .child(div().flex_1())
            .child(add);
        let table = table::Table::new(&self.skills_table, vec![Column::name("skill", "Skill").sortable()]);
        let table = if skills.is_empty() {
            table.body(Body::Empty(Empty {
                icon: icons::DOCUMENT_TEXT,
                title: SKILLS_EMPTY.into(),
                hint: SKILLS_EMPTY_HELP.into(),
                action: Some((icons::PLUS, "Add skill".into())),
            }))
        } else {
            table.rows(
                skills
                    .into_iter()
                    .map(|skill| {
                        let name = skill.name.clone();
                        let mut cell = Name::new(name.clone());
                        if let Some(d) = skill.description.clone().filter(|d| !d.trim().is_empty()) {
                            cell = cell.secondary(d);
                        }
                        if let Some(e) = state.error_at(&Field::Skill(name.clone())) {
                            cell = cell.error(e.to_string());
                        }
                        Row::new(name.clone(), vec![Cell::Name(cell)])
                            .actions(vec![
                                RowAction::new("open", icons::PENCIL_BUTTON, "Open SKILL.md", action_label("Open SKILL.md for", &name)),
                                RowAction::new("remove", icons::TRASH_BUTTON, "Remove skill", action_label("Remove", &name)),
                            ])
                            .deletes(true)
                    })
                    .collect(),
            )
        };
        div()
            .debug_selector(|| "agent-skills".into())
            .flex()
            .flex_col()
            .gap(px(ui::SECTION_HEAD_GAP))
            .w_full()
            .child(head)
            .child(table)
    }

    /// The Add skill form dialog: a name and a description over the
    /// SKILL.md body; Import (an existing skill) on the left, Cancel and Add
    /// skill on the right.
    fn render_skill_form(&self, form: &SkillForm, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let state = self.state.as_ref().expect("loaded");
        let opaque = theme.opaque();
        let import = style::button("agent-skill-import", "Import…", ButtonKind::Ghost, ButtonSize::Base, false, &opaque)
            .tooltip(style::tooltip(IMPORT_HELP))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.import_skill(window, cx)));
        let dialog = form_dialog("agent-skill-form", "Add skill", "Add skill", theme)
            .destructive(import)
            .error(state.error_at(&Field::NewSkill))
            .on_cancel(cx.listener(|this, _: &ClickEvent, _, cx| this.close_skill_form(cx)))
            .on_confirm(cx.listener(|this, _: &ClickEvent, window, cx| this.add_skill(window, cx)))
            .child(form_field("agent-skill-name-field", "Name", theme).control(text_field(
                &form.name,
                "agent-skill-name",
                Some("release-notes"),
                false,
                false,
                &opaque,
                window,
                cx,
            )))
            .child(form_field("agent-skill-description-field", "Description", theme).control(text_field(
                &form.description,
                "agent-skill-description",
                Some(SKILL_DESCRIPTION_PLACEHOLDER),
                false,
                false,
                &opaque,
                window,
                cx,
            )))
            .child(
                form_field("agent-skill-body-field", "Instructions", theme)
                    .control(markdown_field(&form.body, "agent-skill-body", SKILL_BODY_H, &opaque, window, cx)),
            );
        scrim("agent-skill-scrim", theme).child(dialog).into_any_element()
    }

    /// Runner: a card of inline rows, one Select each (Effort only where
    /// the runner reports efforts), the footnote on what applies, whether a
    /// no-edit agent's posture holds on the runner and, for OpenCode, what
    /// Shelbi adds.
    fn render_runner(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.as_ref().expect("loaded");
        let picker = |menu: Menu| {
            let select = self.pickers[menu.slot().expect("a picker")].select.clone();
            let id = menu.id();
            div().debug_selector(move || id.into()).child(select)
        };
        let row = |menu: Menu, label: &'static str, field: Field| {
            row_inline(format!("{}-row", menu.id()), label, theme)
                .control(picker(menu))
                .error(state.error_at(&field))
        };
        // Model ▸ Custom model…: the name typed under the Select, the row
        // stacked while it's open.
        let model = match &self.custom_model {
            Some(custom) => row_stacked("agent-model-row", "Model", theme)
                .control(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(LABEL_GAP))
                        .w_full()
                        .child(picker(Menu::Model))
                        .child(custom.render("agent-custom-model", window, cx)),
                )
                .error(state.error_at(&Field::Model)),
            None => row(Menu::Model, "Model", Field::Model),
        };
        let rows = card("agent-runner-card", theme)
            .child(row(Menu::Runner, "Runner", Field::Runner))
            .child(model)
            // OpenCode offers only the efforts its model reports: none, no
            // row.
            .when(state.effort_shown(), |c| c.child(row(Menu::Effort, "Effort", Field::Effort)))
            .child(row(Menu::Permissions, "Permissions", Field::Permissions));
        // That a no-edit agent can still edit on this runner; what Shelbi
        // adds to an OpenCode agent, and its allow-all default.
        let disclosure = state.runner_disclosure();
        let notes = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(footnote(state.runner_footnote(), theme).debug_selector(|| "agent-runner-note".into()))
            .when(!disclosure.is_empty(), |d| {
                d.child(
                    div()
                        .debug_selector(|| "agent-runner-disclosure".into())
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .children(disclosure.into_iter().enumerate().map(|(i, line)| {
                            footnote(line, theme).debug_selector(move || format!("agent-runner-disclosure-{i}"))
                        })),
                )
            });
        section("agent-runner-section", theme).title("Runner").child(rows).footnote_element(notes)
    }

    /// Assignments: the table of the workflow statuses that run the agent
    /// (each row opens its workflow's editor), or its empty state; the
    /// footnote links to Workflows.
    fn render_assignments(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.as_ref().expect("loaded");
        let assignments = state.assignments();
        let table = table::Table::new(&self.assignments_table, vec![Column::name("assignment", "Workflow / status")]);
        let table = if assignments.is_empty() {
            table.body(Body::Empty(Empty {
                icon: icons::QUEUE_LIST,
                title: NOT_ASSIGNED.into(),
                hint: NOT_ASSIGNED_HINT.into(),
                action: None,
            }))
        } else {
            table.rows(
                assignments
                    .iter()
                    .map(|a| {
                        let text = format!("{} / {}", a.workflow, a.status_name);
                        let tooltip = format!("Open the {} workflow", a.workflow);
                        let element = div()
                            .id(SharedString::from(format!("agent-assignment-{}", assignment_id(a))))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(GLYPH_GAP))
                            .w_full()
                            .tooltip(style::tooltip(tooltip))
                            .children(a.category.map(|c| style::status_icon_large(c, theme).flex_none().size(px(GLYPH))))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .type_style(Type::Base)
                                    .text_color(theme.foreground)
                                    .child(text.clone()),
                            )
                            .child(heroicon(icons::CHEVRON_RIGHT).flex_none().size(px(GLYPH)).text_color(theme.icon))
                            .into_any_element();
                        Row::new(assignment_id(a), vec![Cell::Element { element, text: text.into() }])
                    })
                    .collect(),
            )
        };
        let workflows = link("agent-workflows-link", "Workflows", theme)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.leave(Leave::Workflows, Some(window), cx)));
        let note = footnote("Manage in\u{a0}", theme).flex().flex_row().flex_wrap().child(workflows).child(".");
        section("agent-assignments-section", theme)
            .title("Assignments")
            .description(ASSIGNMENTS_HELPER)
            .child(table)
            .footnote_element(note)
    }

    /// The leave prompt: Don't save on the left; Cancel and Save on the
    /// right. The confirm dialog's shape (400 wide, a `BaseSemibold` title
    /// over a `Base` body), with a third button.
    fn render_prompt(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let name = self.state.as_ref().map(|s| s.name().to_string()).unwrap_or_default();
        let opaque = theme.opaque();
        let cancel = style::button("agent-leave-cancel", "Cancel", ButtonKind::Ghost, ButtonSize::Base, false, &opaque)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                if let Some(state) = this.state.as_mut() {
                    state.cancel_prompt();
                }
                cx.notify();
            }));
        let discard = style::button("agent-leave-discard", "Don’t save", ButtonKind::Secondary, ButtonSize::Base, false, &opaque)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                let then = this.state.as_mut().and_then(AgentEditorState::discard_and_leave);
                this.skill_form = None;
                this.custom_model = None;
                this.sync(true, window, cx);
                if let Some(then) = then {
                    this.go(then, window, cx);
                }
                cx.notify();
            }));
        let save = style::button("agent-leave-save", "Save", ButtonKind::Primary, ButtonSize::Base, false, &opaque)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                let texts = this.texts(cx);
                let job = this.state.as_mut().and_then(|s| s.save_and_leave(texts));
                this.run_save(job, window, cx);
            }));
        let dialog = style::dialog(
            div()
                .id("agent-leave")
                .debug_selector(|| "agent-leave".into())
                .flex()
                .flex_col()
                .w(px(CONFIRM_W))
                .max_w_full()
                .p(px(CONFIRM_PAD))
                .font_family(UI_FAMILY)
                .type_style(Type::Base)
                .occlude(),
            &opaque,
        )
        .child(
            div()
                .debug_selector(|| "agent-leave-title".into())
                .type_style(Type::BaseSemibold)
                .text_color(opaque.text_loud)
                .child(leave_title(&name)),
        )
        .child(
            div()
                .debug_selector(|| "agent-leave-body".into())
                .mt(px(8.0))
                .type_style(Type::Base)
                .text_color(opaque.foreground)
                .child(LEAVE_MESSAGE),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .mt(px(24.0))
                .child(discard)
                .child(div().flex_1())
                .child(cancel)
                .child(save),
        );
        scrim("agent-leave-prompt", theme).child(dialog).into_any_element()
    }

    /// Delete's confirm: what's lost, Cancel and Delete agent.
    fn render_confirm_delete(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let state = self.state.as_ref();
        let name = state.map(|s| s.name().to_string()).unwrap_or_default();
        let busy = state.is_some_and(AgentEditorState::busy);
        let dialog = confirm_dialog("agent-delete", delete_title(&name), DELETE_MESSAGE, "Delete agent", theme)
            .busy(busy.then_some("Deleting…"))
            .on_cancel(cx.listener(|this, _: &ClickEvent, _, cx| {
                if let Some(state) = this.state.as_mut() {
                    state.cancel_delete();
                }
                cx.notify();
            }))
            .on_confirm(cx.listener(|this, _: &ClickEvent, window, cx| this.delete(window, cx)));
        scrim("agent-delete-prompt", theme).child(dialog).into_any_element()
    }
}
