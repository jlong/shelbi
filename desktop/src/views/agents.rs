//! Settings ▸ Agents (`docs:Plans/desktop-settings-redesign.md`, "Agents
//! (project)"): the project's agents and the instructions they share, on
//! the Settings scaffold.
//!
//! ```text
//!  My project                                                    ✓ Saved
//!  Agents                                                     [+ New agent]
//!  Roles, instructions and skills for this project's agents.
//!
//!  ┌──────────────────────────────────────────────────────────────────────┐
//!  │ Agent ↓                     Runner        Statuses             Skills│
//!  │ Orchestrator  Customized    Claude Code   ◌ Backlog  ○ To do  +1   0 │
//!  │ Coordinates the board…      Recommended                              │
//!  └──────────────────────────────────────────────────────────────────────┘
//!  Assign agents to statuses in Workflows.
//!
//!  Shared instructions                                [✎ Edit instructions]
//!  Included before every agent's own instructions.
//!  ┌──────────────────────────────────────────────────────────────────────┐
//!  │ the first 8 lines of the preamble, fading at the bottom              │
//!  └──────────────────────────────────────────────────────────────────────┘
//!  Changes apply to new agent sessions.
//! ```
//!
//! The agents are the Settings table ([`table`]): the name with its
//! Customized badge over its description, the preferred runner over
//! Recommended (when it is the recommended one), the workflow statuses
//! assigned to it (each with the workflows assigning it as a tooltip), and
//! its skill count. Agent, Runner and Skills sort (a view: nothing is
//! written); the default order is the model's, shipped agents first. A row
//! click, or its edit button, opens the agent ([`AgentsEvent::Edit`]); its
//! ⋮ menu offers Edit YAML, Duplicate, Reset to default and Delete agent,
//! the last two disabled with the reason as a tooltip where the model
//! refuses them, and both asking first in the confirm dialog. An agent
//! whose files can't be read shows its error under its name and offers
//! Edit YAML only.
//!
//! Every change goes through `shelbi_state::agents_config` and saves as it
//! is made ([`AgentsState`]); the header's save indicator follows the
//! writes. New agent and Duplicate type the name into the table's draft row
//! (at its top); a new agent opens once created.
//!
//! Edit instructions opens the shared instructions in a text area in place
//! of the preview, with Cancel and Save as the section's action. Edit YAML
//! opens the agent's `agent.yaml` in the user's editor; when the window
//! comes back to the front after one, the files are read again to show the
//! hand edit, as they are each time the page is shown.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    deferred, div, prelude::*, px, AnyElement, App, ClickEvent, Context, Div, Entity, EventEmitter, Focusable,
    FocusHandle, Font, FontFeatures, FontStyle, FontWeight, Hsla, KeyDownEvent, SharedString, Stateful, Subscription,
    Window,
};
use gpui_kit::component::input::{Escape, InputEvent, InputState, Textarea, TextareaState};
use shelbi_app::settings::general::SaveStatus;
use shelbi_app::source::{ProjectHandle, ProjectSource};
use shelbi_state::agents_config::{AgentSummary, AgentsConfig, Provenance};

use super::agents_state::{
    commit, in_workflows, preview, runner_label, status_chips, unreadable_message, AgentsState, Committed, Confirm,
    Edit, StatusChip, Target, AGENTS_HELPER, CUSTOMIZED, DROPPED_COMMENTS, NO_SHARED, NO_SHARED_HINT, PREVIEW_LINES,
    READ_FAILED, RECOMMENDED, SHARED_FOOTNOTE, SHARED_HELPER, SHARED_TITLE, UNSET_RUNNER,
};
use super::settings_ui::table::{
    self, action_label, Body, Cell, Column, Draft, Failure, Name, Pill, Row, RowAction, TableEvent, TableState,
    GLYPHS_GAP, PILL_PAD_X,
};
use super::settings_ui::{
    self as ui, callout, card, confirm_dialog, empty_state, footnote, scrim, section, CalloutTone, DialogFocus,
    SaveIndicator,
};
use crate::assets::icons;
use crate::elements::placed::placed;
use crate::elements::terminal::metrics::PRIMARY_FAMILY;
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography, UI_FAMILY};
use crate::theme::Theme;

/// The table's id: its debug selectors are `agent-row-<name>`,
/// `agent-edit-<name>`, `agent-more-<name>`, `agent-draft`, ...
const TABLE: &str = "agent";
/// The table's fixed columns (the name takes the rest): the runner, the
/// workflow statuses and the skill count.
const RUNNER_W: f32 = 132.0;
const STATUSES_W: f32 = 228.0;
const SKILLS_W: f32 = 48.0;
/// A status glyph to its name.
const GLYPH_LABEL_GAP: f32 = 4.0;
/// The shared instructions' text area's height.
const EDITOR_H: f32 = 360.0;
/// The preview and the text area: the field treatment's corners and inset.
const FIELD_RADIUS: f32 = 6.0;
const FIELD_PAD: f32 = 16.0;
/// Between the preview's blocks.
const BLOCK_GAP: f32 = 12.0;
/// The faded last lines of a preview that runs on: the next-to-last, then
/// the last.
const FADE: [f32; 2] = [0.6, 0.25];
/// The row ⋮ menu: 200 wide, 4 inside, 8 corners, 4 under its button.
const MENU_W: f32 = 200.0;
const MENU_PAD: f32 = 4.0;
const MENU_RADIUS: f32 = 8.0;
const MENU_GAP: f32 = 4.0;
/// Between the section's Cancel and Save.
const BUTTON_GAP: f32 = 8.0;

/// What the page tells the settings view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentsEvent {
    /// Open agent `name`'s details.
    Edit(String),
    /// Show the Workflows page (the footnote's link).
    ShowWorkflows,
}

/// The Agents page.
pub struct AgentsPage {
    state: AgentsState,
    /// The window's project, read through its source.
    source: Arc<dyn ProjectSource>,
    /// The window's project, saved through it (wherever it lives).
    handle: ProjectHandle,
    /// The agents table's sort, keyboard row and width, for the visit.
    table: Entity<TableState>,
    /// The header's "Saving…" / "Saved".
    save: Entity<SaveIndicator>,
    /// What the last write did, for the save indicator.
    save_status: SaveStatus,
    /// The draft row's name field.
    draft_input: Entity<InputState>,
    /// The shared instructions' text area, while they're being edited.
    shared_input: Option<Entity<TextareaState>>,
    /// The project's display name (the eyebrow), once read; its key's
    /// name until then.
    project_label: Option<String>,
    /// The agent whose ⋮ menu is open.
    menu: Option<String>,
    /// Where the open menu's button last painted.
    menu_anchor: style::Anchor,
    /// The confirm dialog's keys (Esc, Return, Tab), while it's up.
    dialog_focus: FocusHandle,
    /// The confirm dialog's button the keyboard is on.
    dialog_button: DialogFocus,
    /// Re-read the files on the next draw (the page was shown again).
    reload: bool,
    /// Re-read the files when the window is next active (an Edit YAML sent
    /// the user to their editor).
    reload_on_return: bool,
    _subscriptions: Vec<Subscription>,
}

impl AgentsPage {
    pub fn new(handle: &ProjectHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let project = handle.name();
        let draft_input = cx.new(|cx| InputState::new(window, cx));
        let table = cx.new(|cx| TableState::new(TABLE, cx));
        let save = cx.new(SaveIndicator::new);
        let subscriptions = vec![
            cx.subscribe_in(&draft_input, window, |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.submit_draft(window, cx);
                }
            }),
            cx.subscribe_in(&table, window, |this, _, event: &TableEvent, window, cx| {
                this.table_event(event, window, cx)
            }),
            cx.observe(&table, |_, _, cx| cx.notify()),
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() && std::mem::take(&mut this.reload_on_return) {
                    this.load(window, cx);
                }
            }),
        ];
        let mut page = AgentsPage {
            state: AgentsState::new(project),
            source: handle.source.clone(),
            handle: handle.clone(),
            table,
            save,
            save_status: SaveStatus::Idle,
            draft_input,
            shared_input: None,
            project_label: None,
            menu: None,
            menu_anchor: Default::default(),
            dialog_focus: cx.focus_handle(),
            dialog_button: DialogFocus::Confirm,
            reload: false,
            reload_on_return: false,
            _subscriptions: subscriptions,
        };
        // A test's page never reads the real `~/.shelbi`.
        if !cfg!(test) {
            page.load(window, cx);
        }
        page
    }

    /// Read the project's agents off the UI thread (again, to pick up hand
    /// edits) and show them.
    pub fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.source.clone();
        let read = cx.background_executor().spawn(async move {
            let label = source.config_skeleton().map(|m| m.project_label);
            (source.agents_config(), label)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (config, label) = read.await;
            this.update(cx, |this, cx| {
                if label.is_some() {
                    this.project_label = label;
                }
                if this.state.saving() {
                    // A save in flight lands its own fresh model.
                    return;
                }
                this.state.loaded(config);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Re-read the files when next drawn, to pick up hand edits (the page
    /// was shown again). A test's page reads no disk unless told to.
    pub fn reload_when_drawn(&mut self) {
        self.reload = !cfg!(test);
    }

    /// The page's state.
    pub fn state(&self) -> &AgentsState {
        &self.state
    }

    /// The draft row's name field.
    #[cfg(test)]
    pub fn draft_input(&self) -> Entity<InputState> {
        self.draft_input.clone()
    }

    /// The shared instructions' text area, while it shows.
    #[cfg(test)]
    pub fn shared_input(&self) -> Option<Entity<TextareaState>> {
        self.shared_input.clone()
    }

    /// Open agent `name`'s ⋮ menu (`--visual-figma`).
    #[cfg(feature = "visual-check")]
    pub fn offscreen_open_menu(&mut self, name: &str, cx: &mut Context<Self>) {
        self.menu = Some(name.to_string());
        cx.notify();
    }

    /// Ask to confirm `confirm` (`--visual-figma`).
    #[cfg(feature = "visual-check")]
    pub fn offscreen_ask(&mut self, confirm: Confirm, window: &mut Window, cx: &mut Context<Self>) {
        self.ask(confirm, window, cx);
    }

    /// Open the shared instructions' editor (`--visual-figma`).
    #[cfg(feature = "visual-check")]
    pub fn offscreen_edit_shared(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.edit_shared(window, cx);
    }

    /// Open the draft row (`--visual-figma`): a new agent, or a duplicate
    /// of `from`.
    #[cfg(feature = "visual-check")]
    pub fn offscreen_draft(&mut self, from: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let text = from.map(|f| self.state.duplicate_name(f)).unwrap_or_default();
        self.open_draft(from.map(str::to_string), text, window, cx);
    }

    /// Show the save indicator's "Saved" (`--visual-figma`).
    #[cfg(feature = "visual-check")]
    pub fn offscreen_saved(&mut self, cx: &mut Context<Self>) {
        self.set_save_status(SaveStatus::Saving, cx);
        self.set_save_status(SaveStatus::Saved, cx);
    }

    fn set_save_status(&mut self, status: SaveStatus, cx: &mut Context<Self>) {
        self.save.update(cx, |s, cx| s.follow(&status, cx));
        self.save_status = status;
    }

    /// Make `edit` and save it (after the save in flight, if any).
    fn request(&mut self, edit: Edit, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        if let Some(job) = self.state.request(edit) {
            self.start(job, window, cx);
        }
        cx.notify();
    }

    /// Save one edit off the UI thread; when it lands, start the next.
    fn start(&mut self, (config, edit): (AgentsConfig, Edit), window: &mut Window, cx: &mut Context<Self>) {
        self.set_save_status(SaveStatus::Saving, cx);
        let store = self.handle.clone();
        let save = cx
            .background_executor()
            .spawn(async move { commit(&store, &config, edit) });
        cx.spawn_in(window, async move |this, cx| {
            let done = save.await;
            this.update_in(cx, |this, window, cx| this.committed(done, window, cx)).ok();
        })
        .detach();
    }

    fn committed(&mut self, done: Committed, window: &mut Window, cx: &mut Context<Self>) {
        let created = done.created().map(str::to_string);
        let failed = done.error.clone();
        let next = self.state.committed(done);
        if !self.state.editing_shared {
            self.shared_input = None;
        }
        match next {
            Some(job) => self.start(job, window, cx),
            None => self.set_save_status(failed.map_or(SaveStatus::Saved, SaveStatus::Failed), cx),
        }
        if let Some(name) = created {
            cx.emit(AgentsEvent::Edit(name));
        }
        cx.notify();
    }

    /// What the user did in the table.
    fn table_event(&mut self, event: &TableEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            TableEvent::Open(name) | TableEvent::Action { row: name, action: "edit" } => {
                self.menu = None;
                cx.emit(AgentsEvent::Edit(name.to_string()));
            }
            TableEvent::Action { row, action: "more" } => self.toggle_menu(row, cx),
            TableEvent::Menu(row) => {
                self.menu = Some(row.to_string());
                cx.notify();
            }
            TableEvent::Delete(row) => self.ask(Confirm::Delete(row.to_string()), window, cx),
            TableEvent::Retry => self.load(window, cx),
            TableEvent::Action { .. }
            | TableEvent::Sorted(_)
            | TableEvent::Reordered { .. }
            | TableEvent::EmptyAction
            | TableEvent::Escape => {}
        }
    }

    /// Open the draft row, its field holding `text`, focused: a new agent,
    /// or (`from`) a duplicate of one.
    fn open_draft(&mut self, from: Option<String>, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.state.draft = Some(from);
        self.state.confirm = None;
        self.state.clear_error(&Target::NewAgent);
        self.menu = None;
        self.draft_input.update(cx, |s, cx| s.set_value(text, window, cx));
        let focus = self.draft_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    fn close_draft(&mut self, cx: &mut Context<Self>) {
        self.state.draft = None;
        self.state.clear_error(&Target::NewAgent);
        cx.notify();
    }

    /// Return in the draft row: create it.
    fn submit_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.draft_input.read(cx).value().trim().to_string();
        let edit = match self.state.draft.clone() {
            None => return,
            Some(_) if name.is_empty() => return,
            Some(None) => Edit::CreateAgent { name },
            Some(Some(from)) => Edit::DuplicateAgent { from, name },
        };
        self.request(edit, window, cx);
    }

    fn toggle_menu(&mut self, name: &str, cx: &mut Context<Self>) {
        self.menu = if self.menu.as_deref() == Some(name) { None } else { Some(name.to_string()) };
        cx.notify();
    }

    /// Reset or Delete was chosen: ask to confirm it in the dialog (unless
    /// the model refuses it).
    fn ask(&mut self, confirm: Confirm, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.state.ask(confirm);
        if self.state.confirm.is_some() {
            self.dialog_button = DialogFocus::Confirm;
            window.focus(&self.dialog_focus, cx);
        }
        cx.notify();
    }

    fn cancel_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.confirm = None;
        self.table.update(cx, |t, cx| t.focus(window, cx));
        cx.notify();
    }

    fn run_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(confirm) = self.state.confirm.clone() {
            self.request(confirm.edit(), window, cx);
        }
    }

    /// The confirm dialog's keys: Esc cancels, Return presses the button
    /// the keyboard is on, Tab moves between the two.
    fn dialog_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => self.cancel_confirm(window, cx),
            "enter" => match self.dialog_button {
                DialogFocus::Confirm => self.run_confirm(window, cx),
                DialogFocus::Cancel => self.cancel_confirm(window, cx),
            },
            "tab" | "left" | "right" => {
                self.dialog_button = match self.dialog_button {
                    DialogFocus::Confirm => DialogFocus::Cancel,
                    DialogFocus::Cancel => DialogFocus::Confirm,
                };
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Open the shared instructions in the text area, focused.
    fn edit_shared(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.config().is_none() {
            return;
        }
        let text = self.state.shared_instructions().to_string();
        let input = cx.new(|cx| TextareaState::new(window, cx).default_value(text));
        input.update(cx, |s, cx| s.focus(window, cx));
        self.shared_input = Some(input);
        self.state.editing_shared = true;
        cx.notify();
    }

    /// Save the text area's text as the shared instructions.
    fn save_shared(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = &self.shared_input else {
            return;
        };
        let text = input.read(cx).value().to_string();
        self.request(Edit::SetSharedInstructions { text }, window, cx);
    }

    fn cancel_shared(&mut self, cx: &mut Context<Self>) {
        self.shared_input = None;
        self.state.editing_shared = false;
        self.state.clear_error(&Target::Shared);
        cx.notify();
    }

    /// Open agent `name`'s `agent.yaml` in the user's editor (its ⋮ menu's
    /// Edit YAML), one that can't be read too: that's how it gets fixed.
    /// `dir` is the agent's directory.
    fn edit_yaml(&mut self, name: &str, dir: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.reload_on_return = true;
        let target = Target::Agent(name.to_string());
        if self.handle.link.is_remote() {
            // The file is on the far machine: an editor session there.
            let path = dir.join("agent.yaml").to_string_lossy().into_owned();
            let file = shelbi_app::far::FarFile::path(path);
            super::far_editor::open_from(&self.handle.link, file, "agent.yaml".into(), cx, move |this: &mut Self, e, cx| {
                this.state.set_error(target, e);
                cx.notify();
            });
            cx.notify();
            return;
        }
        let open = cx.background_executor().spawn(async move {
            let path = dir.join("agent.yaml");
            if !path.exists() {
                return Err("Couldn't find agent.yaml.".to_string());
            }
            super::external_edit::open_file(&path).map_err(|e| format!("Couldn't open agent.yaml: {e}"))
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = open.await;
            this.update(cx, |this, cx| {
                if let Err(e) = result {
                    this.state.set_error(target, e);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }
}

impl EventEmitter<AgentsEvent> for AgentsPage {}

/// The agents table's columns: Agent, Runner and Skills sort.
fn columns() -> Vec<Column> {
    vec![
        Column::name("agent", "Agent").sortable(),
        Column::fixed("runner", "Runner", RUNNER_W).sortable(),
        Column::fixed("statuses", "Statuses", STATUSES_W),
        Column::fixed("skills", "Skills", SKILLS_W).right().sortable(),
    ]
}

impl AgentsPage {
    /// The agents table: loading until the first read lands, its failure
    /// with Retry if that read failed, else the rows (the draft row on
    /// top).
    fn render_table(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let table = table::Table::new(&self.table, columns());
        let table = match (self.state.config(), self.state.read_failure()) {
            (None, Some(detail)) => table.body(Body::Failed(Failure {
                message: READ_FAILED.into(),
                detail: detail.to_string().into(),
            })),
            (None, None) => table.body(Body::Loading),
            (Some(config), _) => {
                let mut rows: Vec<Row> = self
                    .state
                    .agents()
                    .into_iter()
                    .map(|a| self.agent_row(a, theme, window))
                    .collect();
                rows.extend(config.unreadable().iter().map(|u| self.unreadable_row(&u.name, &u.error)));
                let draft = self.state.draft.as_ref().map(|_| Draft {
                    input: self.draft_input.clone(),
                    placeholder: "Agent name".into(),
                    error: self.state.error_at(&Target::NewAgent).map(|e| SharedString::from(e.to_string())),
                });
                table.rows(rows).draft(draft)
            }
        };
        // Esc in the draft row's field closes it.
        div()
            .w_full()
            .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                if this.state.draft.is_some() {
                    this.close_draft(cx);
                    cx.stop_propagation();
                }
            }))
            .child(table)
            .into_any_element()
    }

    /// Agent `a`'s row: the name (Customized when edited) over its
    /// description, the runner, the statuses, the skills; Edit and ⋮.
    fn agent_row(&self, a: AgentSummary, theme: &Theme, window: &Window) -> Row {
        let name = a.name.clone();
        let mut cell = Name::new(name.clone());
        if a.provenance == Provenance::Customized {
            cell = cell.badge(CUSTOMIZED);
        }
        if let Some(d) = a.description.clone().filter(|d| !d.trim().is_empty()) {
            cell = cell.secondary(d);
        }
        let runner = a.preferred_runner.map_or(UNSET_RUNNER, runner_label);
        let runner = if a.runner_recommended { Cell::text_over(runner, RECOMMENDED) } else { Cell::text(runner) };
        let chips = status_chips(&a);
        let statuses = if chips.is_empty() {
            Cell::Empty
        } else {
            let text = chips.iter().map(|c| c.name.clone()).collect::<Vec<_>>().join(", ");
            Cell::Element { element: status_glyphs(&name, chips, theme, window), text: text.into() }
        };
        Row::new(name.clone(), vec![Cell::Name(cell), runner, statuses, Cell::Number(a.skills as i64)])
            .actions(vec![
                RowAction::new("edit", icons::PENCIL_BUTTON, "Edit agent", action_label("Edit", &name)),
                self.more_action(&name),
            ])
            .deletes(true)
            .menu(true)
    }

    /// An agent whose files can't be read: its name over its error, and ⋮
    /// (Edit YAML only). Clicking it opens nothing.
    fn unreadable_row(&self, name: &str, error: &str) -> Row {
        Row::new(
            name.to_string(),
            vec![Cell::Name(Name::new(name.to_string()).error(unreadable_message(error))), Cell::Empty, Cell::Empty, Cell::Empty],
        )
        .inert()
        .actions(vec![self.more_action(name)])
        .menu(true)
    }

    /// Agent `name`'s ⋮ button, held (and anchoring its menu) while open.
    fn more_action(&self, name: &str) -> RowAction {
        let more = RowAction::new("more", icons::ELLIPSIS_VERTICAL_BUTTON, "More", action_label("More for", name));
        if self.menu.as_deref() == Some(name) {
            more.open(true).anchor(&self.menu_anchor)
        } else {
            more
        }
    }

    /// The open ⋮ menu, under its button: Edit YAML, Duplicate, Reset to
    /// default, then Delete agent after a rule (an unreadable agent: Edit
    /// YAML only). Closed by a press outside it.
    fn render_menu(&self, name: &str, theme: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let config = self.state.config()?;
        let unreadable = config.unreadable().iter().find(|u| u.name == name);
        let dir = match unreadable {
            Some(u) => u.path.clone(),
            None if config.agent(name).is_some() => config.agent_dir(name),
            None => return None,
        };
        let opaque = theme.opaque();
        let item = |id: String, label: &'static str| style::select_row(id, false, &opaque).child(label);
        let edit_yaml = {
            let name = name.to_string();
            item(format!("agent-edit-yaml-{name}"), "Edit YAML").on_click(cx.listener(
                move |this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.edit_yaml(&name, dir.clone(), window, cx);
                },
            ))
        };
        let mut panel = div()
            .id("agent-menu")
            .debug_selector(|| "agent-menu".into())
            .flex()
            .flex_col()
            .w(px(MENU_W))
            .p(px(MENU_PAD))
            .bg(opaque.raised)
            .rounded(px(MENU_RADIUS))
            .shadow(menu_shadow(&opaque))
            .type_style(Type::Small)
            .text_color(opaque.foreground)
            .occlude()
            .child(edit_yaml);
        if unreadable.is_none() {
            let duplicate = {
                let name = name.to_string();
                item(format!("agent-duplicate-{name}"), "Duplicate").on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        let suggested = this.state.duplicate_name(&name);
                        this.open_draft(Some(name.clone()), suggested, window, cx);
                    },
                ))
            };
            let guarded = |id: String, label: &'static str, why: Option<String>, danger: bool, confirm: Confirm| {
                let row = match &why {
                    Some(why) => blocked_item(id, label, why.clone(), &opaque),
                    None => item(id, label).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.ask(confirm.clone(), window, cx);
                    })),
                };
                if danger { row.text_color(opaque.error) } else { row }
            };
            let reset = guarded(
                format!("agent-reset-{name}"),
                "Reset to default",
                self.state.reset_blocked(name),
                false,
                Confirm::Reset(name.to_string()),
            );
            let delete = guarded(
                format!("agent-delete-{name}"),
                "Delete agent",
                self.state.delete_blocked(name),
                true,
                Confirm::Delete(name.to_string()),
            );
            panel = panel
                .child(duplicate)
                .child(reset)
                .child(div().flex_none().my(px(MENU_PAD)).mx(px(-MENU_PAD)).h(px(1.0)).bg(opaque.divider))
                .child(delete);
        }
        let menu = placed(&self.menu_anchor, panel)
            .gap(MENU_GAP)
            .align_right()
            .on_dismiss(cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| {
                this.menu = None;
                cx.notify();
            }));
        Some(deferred(menu).with_priority(1))
    }

    /// The confirm dialog over the page, for the Reset or Delete waiting.
    fn render_confirm(&self, confirm: &Confirm, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let dialog = confirm_dialog("agent-confirm", confirm.title(), confirm.body(), confirm.label(), theme)
            .focus(Some(self.dialog_button))
            .on_cancel(cx.listener(|this, _: &ClickEvent, window, cx| this.cancel_confirm(window, cx)))
            .on_confirm(cx.listener(|this, _: &ClickEvent, window, cx| this.run_confirm(window, cx)));
        scrim("agent-confirm-scrim", theme)
            .track_focus(&self.dialog_focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| this.dialog_key(event, window, cx)))
            .child(dialog)
    }

    /// The Agents table's section: the table, and the footnote linking to
    /// Workflows. Its title is the page's.
    fn render_agents(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let workflows = div()
            .id("agents-workflows-link")
            .debug_selector(|| "agents-workflows-link".into())
            .cursor_pointer()
            .text_color(theme.link)
            .hover(|s| s.underline())
            .child("Workflows")
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(AgentsEvent::ShowWorkflows)));
        let note = footnote("Assign agents to statuses in\u{a0}", theme)
            .flex()
            .flex_row()
            .flex_wrap()
            .child(workflows)
            .child(".");
        section("settings-agents-table", theme)
            .child(self.render_table(theme, window, cx))
            .footnote_element(note)
    }

    /// The Shared instructions section: the preview (or, empty, the empty
    /// state), or the text area while editing with Cancel and Save as the
    /// section's action.
    fn render_shared(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let editing = self.shared_input.clone().filter(|_| self.state.editing_shared);
        let empty = self.state.config().is_some() && self.state.shared_instructions().trim().is_empty();
        let edit_button = |theme: &Theme| {
            style::small_icon_button("agents-edit-instructions", icons::PENCIL, "Edit instructions", ButtonKind::Secondary, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.edit_shared(window, cx)))
        };
        let action: Option<AnyElement> = if editing.is_some() {
            let save = if self.state.saving() {
                style::disabled_button("agents-shared-save", "Save", ButtonKind::Primary, ButtonSize::Small, theme)
            } else {
                style::button("agents-shared-save", "Save", ButtonKind::Primary, ButtonSize::Small, false, theme)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.save_shared(window, cx)))
            };
            Some(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(BUTTON_GAP))
                    .child(
                        style::button("agents-shared-cancel", "Cancel", ButtonKind::Ghost, ButtonSize::Small, false, theme)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel_shared(cx))),
                    )
                    .child(save)
                    .into_any_element(),
            )
        } else if empty {
            // The empty state carries Edit instructions.
            None
        } else {
            Some(edit_button(theme).into_any_element())
        };
        let body = match editing {
            Some(input) => render_shared_editor(input, theme, window, cx).into_any_element(),
            None if empty => card("agents-shared-empty-card", theme)
                .child(empty_state(
                    "agents-shared-empty",
                    icons::DOCUMENT_TEXT,
                    NO_SHARED,
                    NO_SHARED_HINT,
                    Some(edit_button(theme).into_any_element()),
                    theme,
                ))
                .into_any_element(),
            None => render_preview(self.state.shared_instructions(), theme).into_any_element(),
        };
        let error = self.state.error_at(&Target::Shared).map(|e| {
            callout("agents-shared-error", CalloutTone::Error, "Couldn’t save the shared instructions.", theme)
                .detail(e.to_string())
        });
        let mut section = section("settings-agents-shared", theme)
            .title(SHARED_TITLE)
            .description(SHARED_HELPER)
            .child(body)
            .children(error)
            .footnote(SHARED_FOOTNOTE);
        if let Some(action) = action {
            section = section.action(action);
        }
        section
    }

    /// The callouts under the header: a failed re-read (with Retry), an
    /// action on an agent that failed, the comments a save dropped.
    fn callouts(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = Vec::new();
        if let (Some(_), Some(detail)) = (self.state.config(), self.state.read_failure()) {
            let retry = style::button("agents-retry", "Retry", ButtonKind::Secondary, ButtonSize::Small, false, theme)
                .flex_none()
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.load(window, cx)));
            out.push(
                callout("agents-error", CalloutTone::Error, READ_FAILED, theme)
                    .detail(detail.to_string())
                    .action(retry)
                    .into_any_element(),
            );
        }
        let agent_error = self.state.config().and_then(|c| {
            let names = c.summaries().into_iter().map(|a| a.name).chain(c.unreadable().iter().map(|u| u.name.clone()));
            names
                .into_iter()
                .find_map(|n| self.state.error_at(&Target::Agent(n.clone())).map(|e| (n, e.to_string())))
        });
        if let Some((name, e)) = agent_error {
            out.push(callout(format!("agent-error-{name}"), CalloutTone::Error, e, theme).into_any_element());
        }
        let dropped = self.state.dropped_comments();
        if !dropped.is_empty() {
            out.push(
                callout("agents-notice", CalloutTone::Warning, DROPPED_COMMENTS, theme)
                    .detail(dropped.join("\n"))
                    .into_any_element(),
            );
        }
        out
    }
}

/// The 200-wide row menu's drop: the menu shadow and a 1px `ring` (the
/// Select's popover's).
fn menu_shadow(theme: &Theme) -> Vec<gpui::BoxShadow> {
    let mut shadow = style::menu_shadow();
    shadow.push(gpui::BoxShadow {
        color: theme.ring,
        offset: gpui::point(px(0.0), px(0.0)),
        blur_radius: px(0.0),
        spread_radius: px(1.0),
        inset: false,
    });
    shadow
}

/// A menu item that can't be chosen: at 40%, its reason as a tooltip.
fn blocked_item(id: String, label: &'static str, why: String, theme: &Theme) -> Stateful<Div> {
    let selector = id.clone();
    div()
        .id(SharedString::from(id))
        .debug_selector(move || selector)
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .h(px(28.0))
        .px(px(8.0))
        .rounded(px(6.0))
        .opacity(ui::DISABLED_OPACITY)
        .text_color(theme.foreground)
        .child(label)
        .tooltip(style::tooltip(why))
        .on_click(|_, _, cx: &mut App| cx.stop_propagation())
}

/// `text`'s width in `Small` (fitting the statuses to their column).
fn small_width(text: &str, window: &Window) -> f32 {
    let ty = Type::Small;
    let run = gpui::TextRun {
        len: text.len(),
        font: Font {
            family: UI_FAMILY.into(),
            features: FontFeatures::default(),
            fallbacks: None,
            weight: ty.weight(),
            style: FontStyle::Normal,
        },
        color: Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window.text_system().shape_line(SharedString::from(text.to_string()), px(ty.size()), &[run], None);
    f32::from(line.width)
}

/// The Statuses cell: the table's status glyphs (the board's 16pt glyph and
/// the status's name, 12 apart, a `+N` pill past the column listing the
/// rest), each with the workflows that assign it as a tooltip.
fn status_glyphs(agent: &str, chips: Vec<StatusChip>, theme: &Theme, window: &Window) -> AnyElement {
    let item_w = |name: &str| 16.0 + GLYPH_LABEL_GAP + small_width(name, window);
    let pill_w = |n: usize| small_width(&format!("+{n}"), window) + 2.0 * PILL_PAD_X;
    let widths: Vec<f32> = chips.iter().map(|c| item_w(&c.name)).collect();
    let fit = shelbi_app::settings::table::fit_count(&widths, GLYPHS_GAP, STATUSES_W, pill_w);
    let rest: Vec<String> = chips[fit..].iter().map(|c| c.name.clone()).collect();
    let overflow = (!rest.is_empty()).then(|| {
        let id = format!("agent-status-{agent}-more");
        let selector = id.clone();
        div()
            .id(SharedString::from(id))
            .debug_selector(move || selector)
            .child(table::pill(&Pill::neutral(format!("+{}", rest.len())), theme))
            .tooltip(style::tooltip(rest.join(", ")))
    });
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(GLYPHS_GAP))
        .min_w_0()
        .overflow_hidden()
        .children(chips.into_iter().take(fit).map(|chip| {
            let id = SharedString::from(format!("agent-status-{agent}-{}", chip.id));
            let selector = id.clone();
            div()
                .id(id)
                .debug_selector(move || selector.to_string())
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .gap(px(GLYPH_LABEL_GAP))
                .children(chip.category.map(|c| style::status_icon(c, theme)))
                .child(
                    div()
                        .type_style(Type::Small)
                        .text_color(theme.foreground)
                        .whitespace_nowrap()
                        .child(chip.name.clone()),
                )
                .tooltip(style::tooltip(in_workflows(&chip.workflows)))
        }))
        .children(overflow)
        .into_any_element()
}

/// The field treatment (Settings' text fields, text areas and preview
/// wells): the `toolbar` tint, a 1px `input_border` edge (the focus ring's
/// color while focused), 6 corners.
fn field(theme: &Theme, focused: bool) -> Div {
    div()
        .relative()
        .w_full()
        .rounded(px(FIELD_RADIUS))
        .border_1()
        .border_color(if focused { theme.focus_ring } else { theme.input_border })
        .bg(theme.toolbar)
}

/// The shared instructions in a text area, in the preview's place: 360
/// tall, in the terminal face.
fn render_shared_editor(
    input: Entity<TextareaState>,
    theme: &Theme,
    window: &mut Window,
    cx: &mut Context<AgentsPage>,
) -> Div {
    let focused = input.read(cx).focus_handle(cx).is_focused(window);
    field(theme, focused)
        .debug_selector(|| "agents-shared-editor".into())
        .flex()
        .h(px(EDITOR_H))
        // The text area's own inset (about 9 across, 4 down) makes up the
        // rest of the preview's 16.
        .px(px(FIELD_PAD - 9.0))
        .py(px(FIELD_PAD - 4.0))
        .font_family(PRIMARY_FAMILY)
        .text_color(theme.form_text)
        // On the text area itself: the component's own 1.25rem line would
        // set 20pt lines, and its glyph measure follows its own font.
        .child(
            div().flex().flex_1().min_w_0().child(
                Textarea::new(&input)
                    .appearance(false)
                    .h_full()
                    .font_family(PRIMARY_FAMILY)
                    .text_size(px(13.0))
                    .line_height(px(18.0)),
            ),
        )
        .when(focused, |d| d.children(style::focus_bands_past(FIELD_RADIUS, 1.0, theme)))
}

/// The shared instructions' preview: the first lines in the field
/// treatment, 12 between blocks, headings loud; when they run on, the last
/// two lines fade out.
fn render_preview(markdown: &str, theme: &Theme) -> Div {
    let (blocks, cut) = preview(markdown, PREVIEW_LINES);
    let total: usize = blocks.iter().map(|b| b.lines.len()).sum();
    let mut index = 0;
    field(theme, false)
        .debug_selector(|| "agents-shared-preview".into())
        .flex()
        .flex_col()
        .gap(px(BLOCK_GAP))
        .p(px(FIELD_PAD))
        .type_style(Type::Base)
        .text_color(theme.form_text)
        .children(blocks.into_iter().map(|b| {
            let lines: Vec<Div> = b
                .lines
                .into_iter()
                .map(|l| {
                    let from_end = total - index;
                    index += 1;
                    let line = div().child(l);
                    match from_end {
                        2 if cut => line.opacity(FADE[0]),
                        1 if cut => line.opacity(FADE[1]),
                        _ => line,
                    }
                })
                .collect();
            div()
                .flex()
                .flex_col()
                .when(b.heading, |d| d.font_weight(FontWeight::SEMIBOLD).text_color(theme.text_loud))
                .children(lines)
        }))
}

impl Render for AgentsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        if std::mem::take(&mut self.reload) {
            self.load(window, cx);
        }
        let key = self.handle.key();
        let eyebrow = ui::eyebrow(self.project_label.as_deref().unwrap_or(&key.name), key.host());
        let new_agent = style::small_icon_button("agents-new", icons::PLUS, "New agent", ButtonKind::Secondary, false, &theme)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_draft(None, String::new(), window, cx)));
        let mut page = ui::page("settings-agents", eyebrow, "Agents", &theme)
            .description(AGENTS_HELPER)
            .action(new_agent)
            .save_indicator(self.save.clone());
        for c in self.callouts(&theme, cx) {
            page = page.callout(c);
        }
        let page = page
            .child(self.render_agents(&theme, window, cx))
            .child(self.render_shared(&theme, window, cx));
        let menu = self.menu.clone().and_then(|name| self.render_menu(&name, &theme, cx));
        let confirm = self.state.confirm.clone().map(|c| self.render_confirm(&c, &theme, cx));
        div()
            .relative()
            .size_full()
            .child(page)
            .children(menu)
            .children(confirm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_sorts_by_agent_runner_and_skills_only() {
        let sortable: Vec<&str> = columns().iter().filter(|c| c.sortable).map(|c| c.heading).collect();
        assert_eq!(sortable, ["Agent", "Runner", "Skills"]);
        let headings: Vec<&str> = columns().iter().map(|c| c.heading).collect();
        assert_eq!(headings, ["Agent", "Runner", "Statuses", "Skills"]);
    }
}
