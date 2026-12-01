//! Settings ▸ Workflows (`docs:Plans/desktop-settings-redesign.md`,
//! "Workflows (project)"): the project's workflows and its status catalog,
//! edited in place.
//!
//! On the Settings scaffold ([`settings_ui::page`]): the project's name as
//! the eyebrow (with its host for a remote project), the save indicator and
//! the ⋯ menu (Open statuses.yaml) on its line; the title with New workflow
//! beside it, and the one-line description. Then three sections:
//!
//! - **Workflows** (the page's title is its title): the workflows as a
//!   [`settings_ui::table`]. Workflow (its name, a Default badge and its
//!   description), Statuses and Transitions, each sortable (a view: nothing
//!   is written). A row opens the workflow's editor, as its pencil does; its
//!   ⋮ holds Edit YAML, Duplicate, Set as default, then Delete workflow
//!   after a rule, confirmed in the shared confirm dialog
//!   (`workflows::confirmation()`'s copy). A file that can't be read shows
//!   its error as the secondary line, and a ⋮ with Edit YAML only.
//! - **Statuses**: Edit YAML and New status as the section's actions, then
//!   the catalog as a table whose order is the user's data (no sortable
//!   headings; rows reorder by their drag handle). Name (the status's glyph
//!   and a quiet field: plain text at rest, the field on hover or focus,
//!   renamed on Return or blur), ID, Category (a quiet Select with each
//!   category's glyph, still a working control when the table wraps under
//!   640) and Used in (the workflows, as pills). Delete (the trash, on
//!   hover) is dimmed with the reason as its tooltip for a status a
//!   workflow uses.
//! - **Categories**: the six categories' legend, two columns of glyph, name
//!   and meaning.
//!
//! Every change goes through `shelbi_state::workflow_config` and saves as
//! it is made ([`WorkflowsState`]): a name on Return or when its field loses
//! focus, a category when picked, an order when a row is dropped. The
//! header's indicator says Saving… and then Saved. Errors are callouts: the
//! page's (a read, Edit YAML) under the header, a status's in its section,
//! a workflow's as its row's secondary line, a new row's under its field.
//!
//! New workflow and Duplicate type the name into the table's draft row at
//! its top; so does New status (a new status starts in Backlog: its
//! category is set on its row once made). A new workflow opens in its
//! editor once created.
//!
//! Edit YAML (and Open statuses.yaml) open their file in the user's editor;
//! when the window comes back to the front after one, the files are read
//! again to show the hand edit.
//!
//! A catalog Linear manages (`managed_by: linear`,
//! `WorkflowsState::read_only`) is read-only here except for each status's
//! category: a callout says where to change it, the section offers Sync now
//! (the tracker service's status sync, then a reload) in place of Edit YAML
//! and New status, and the rows have no drag handle, name field or delete.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    deferred, div, point, prelude::*, px, AnyElement, App, ClickEvent, Context, Div, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, KeyDownEvent, MouseDownEvent, Role, ScrollHandle, SharedString, Stateful, Subscription,
    Window,
};
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use shelbi_app::settings::general::SaveStatus;
use shelbi_app::source::{ProjectHandle, ProjectSource};
use shelbi_core::StatusCategory;
use shelbi_state::workflow_config::{StatusSummary, WorkflowConfig, WorkflowSummary};

use super::settings_ui::table::{
    action_label, Body, Cell, Column, Draft as TableDraft, Failure, Name, Pill, Row, RowAction, Table, TableEvent,
    TableState,
};
use super::settings_ui::{self as ui, CalloutTone, DialogFocus, SaveIndicator};
use super::workflows_state::{
    category_help, category_label, commit, prepare_statuses_yaml, prepare_workflow_yaml, Committed, Draft, Edit,
    Target, WorkflowsState, CATEGORIES, STATUSES_HELP, SYNCING, SYNC_NOW, WORKFLOWS_HELP,
};
use crate::assets::{heroicon, icons, Icon};
use crate::elements::controls;
use crate::elements::placed::placed;
use crate::elements::select::{Leading, Search, Select, SelectEvent, SelectGroup, SelectOption, SelectWidth};
use crate::theme::motion::fill_layer;
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

/// The tables' names: their debug selectors are `workflow-row-task`,
/// `workflow-edit-task`, `workflow-more-task`, `status-row-todo`,
/// `status-delete-todo`, `status-handle-todo`, `status-draft`.
const WORKFLOW_TABLE: &str = "workflow";
const STATUS_TABLE: &str = "status";
/// The workflows table's count columns (the workflow takes the rest).
const COUNT_W: f32 = 96.0;
/// The statuses table's columns: the ID, the Category Select and Used in;
/// the name takes the rest (at least the table's 200 at 800 wide).
const ID_W: f32 = 120.0;
const CATEGORY_W: f32 = 160.0;
const USED_IN_W: f32 = 120.0;
/// A status's glyph to its name.
const GLYPH_GAP: f32 = 8.0;
/// The quiet name field: the field's height, inset and corners (the
/// field treatment's), so the text doesn't move when it shows.
const FIELD_H: f32 = 32.0;
const FIELD_PAD_X: f32 = 8.0;
const FIELD_RADIUS: f32 = 6.0;
/// The Categories legend: its two columns' gap, an entry's rows' gap, the
/// category's name column.
const LEGEND_COLUMN_GAP: f32 = 24.0;
const LEGEND_ROW_GAP: f32 = 12.0;
const LEGEND_NAME_W: f32 = 72.0;
/// The ⋮ and ⋯ menus (the table's `MENU_W`, items 28 tall in `Small`) and
/// their gap under their button.
const MENU_W: f32 = 200.0;
const PAGE_MENU_GAP: f32 = 4.0;

/// The draft rows' placeholders.
const WORKFLOW_NAME: &str = "Workflow name";
const STATUS_NAME: &str = "Status name";
/// The Categories section's title.
const CATEGORIES_TITLE: &str = "Categories";
/// The managed catalog's file, named in the ⋯ menu.
const STATUSES_FILE: &str = "statuses.yaml";

/// What the page tells the settings view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowsEvent {
    /// Open workflow `name`'s editor.
    Edit(String),
}

/// The menu that's open.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Menu {
    /// The header's ⋯.
    Page,
    /// A workflow's ⋮ menu.
    Workflow(String),
}

/// A status's controls: its name field (none for a managed catalog) and its
/// Category Select.
struct StatusControls {
    name: Option<(Entity<InputState>, Subscription)>,
    category: Entity<Select>,
    _picked: Subscription,
}

/// The Workflows page.
pub struct WorkflowsPage {
    state: WorkflowsState,
    /// The window's project, read through its source.
    source: Arc<dyn ProjectSource>,
    /// The window's project, saved through it (wherever it lives).
    handle: ProjectHandle,
    workflows: Entity<TableState>,
    statuses: Entity<TableState>,
    save: Entity<SaveIndicator>,
    /// Each status's name field and Category Select, by id.
    controls: HashMap<String, StatusControls>,
    /// The draft row's name field (a workflow's or a status's).
    draft_input: Entity<InputState>,
    menu: Option<Menu>,
    /// Where the open menu's button last painted.
    menu_anchor: style::Anchor,
    /// The workflow whose Delete is being confirmed, the dialog's focus,
    /// and the button the keyboard is on.
    confirm: Option<String>,
    dialog_focus: FocusHandle,
    dialog_button: DialogFocus,
    /// Re-read the files on the next draw (the page was shown again).
    reload: bool,
    /// Re-read the files when the window is next active (an Edit YAML
    /// sent the user to their editor).
    reload_on_return: bool,
    /// The page's scroll, where the Statuses section last painted, and
    /// whether to bring it to the top once it has (the editor's Manage
    /// project statuses).
    scroll: ScrollHandle,
    statuses_anchor: style::Anchor,
    scroll_to_statuses: bool,
    /// Sync now's status sync (this machine's, or the far daemon's).
    sync: Arc<dyn Fn() -> shelbi_app::tracker_connect::StatusSync + Send + Sync>,
    _subscriptions: Vec<Subscription>,
}

impl WorkflowsPage {
    pub fn new(handle: &ProjectHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let project = handle.name();
        let draft_input = cx.new(|cx| InputState::new(window, cx));
        let workflows = cx.new(|cx| TableState::new(WORKFLOW_TABLE, cx));
        let statuses = cx.new(|cx| TableState::new(STATUS_TABLE, cx));
        let subscriptions = vec![
            cx.subscribe_in(&draft_input, window, |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.submit_draft(window, cx)
                }
            }),
            cx.observe(&workflows, |_, _, cx| cx.notify()),
            cx.observe(&statuses, |_, _, cx| cx.notify()),
            cx.subscribe_in(&workflows, window, |this, _, event: &TableEvent, window, cx| {
                this.workflow_event(event, window, cx)
            }),
            cx.subscribe_in(&statuses, window, |this, _, event: &TableEvent, window, cx| {
                this.status_event(event, window, cx)
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() && std::mem::take(&mut this.reload_on_return) {
                    this.load(window, cx);
                }
            }),
        ];
        let mut page = WorkflowsPage {
            state: WorkflowsState::new(project),
            source: handle.source.clone(),
            handle: handle.clone(),
            workflows,
            statuses,
            save: cx.new(SaveIndicator::new),
            controls: HashMap::new(),
            draft_input,
            menu: None,
            menu_anchor: Default::default(),
            confirm: None,
            dialog_focus: cx.focus_handle(),
            dialog_button: DialogFocus::Confirm,
            reload: false,
            reload_on_return: false,
            scroll: ScrollHandle::new(),
            statuses_anchor: Default::default(),
            scroll_to_statuses: false,
            sync: super::tracker_section::tracker_service(handle).sync_statuses,
            _subscriptions: subscriptions,
        };
        // A test's page never reads the real `~/.shelbi`.
        if !cfg!(test) {
            page.load(window, cx);
        }
        page
    }

    /// Read the project's workflow config off the UI thread (again, to pick
    /// up hand edits) and show it.
    pub fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.source.clone();
        let read = cx.background_executor().spawn(async move { source.workflow_config() });
        cx.spawn_in(window, async move |this, cx| {
            let config = read.await;
            this.update_in(cx, |this, window, cx| {
                if this.state.saving() {
                    // A save in flight lands its own fresh model.
                    return;
                }
                this.state.loaded(config);
                this.sync_controls(None, window, cx);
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
    pub fn state(&self) -> &WorkflowsState {
        &self.state
    }

    /// Swap Sync now's sync (a test's, or the visual check's).
    #[cfg(any(test, feature = "visual-check"))]
    pub fn set_sync(&mut self, sync: Arc<dyn Fn() -> shelbi_app::tracker_connect::StatusSync + Send + Sync>) {
        self.sync = sync;
    }

    /// Sync now: read the tracker's statuses into the catalog, then the
    /// files again.
    pub fn sync_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.state.begin_sync() {
            return;
        }
        let sync = self.sync.clone();
        let task = cx.background_executor().spawn(async move { sync() });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                this.state.synced(result);
                if !cfg!(test) {
                    this.load(window, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Wait for the Statuses section's next paint.
    pub fn forget_statuses_bounds(&mut self) {
        self.statuses_anchor.set(None);
    }

    /// Scroll the Statuses section to the top once it has drawn (the
    /// workflow editor's Manage project statuses).
    pub fn scroll_to_statuses(&mut self, cx: &mut Context<Self>) {
        self.scroll_to_statuses = true;
        cx.notify();
    }

    /// Status `id`'s name field.
    #[cfg(test)]
    pub fn name_field(&self, id: &str) -> Option<Entity<InputState>> {
        self.controls.get(id).and_then(|c| c.name.as_ref()).map(|(input, _)| input.clone())
    }

    /// The draft row's name field.
    #[cfg(test)]
    pub fn draft_input(&self) -> Entity<InputState> {
        self.draft_input.clone()
    }

    /// Drop status `dragged` on status `onto`'s row.
    #[cfg(test)]
    pub fn drop_on(&mut self, dragged: &str, onto: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.drop_status(dragged, onto, window, cx);
    }

    /// Open workflow `name`'s ⋮ menu (`--visual-figma`).
    #[cfg(feature = "visual-check")]
    pub fn offscreen_open_menu(&mut self, name: &str, cx: &mut Context<Self>) {
        self.menu = Some(Menu::Workflow(name.to_string()));
        cx.notify();
    }

    /// Open the header's ⋯ menu (`--visual-figma`).
    #[cfg(feature = "visual-check")]
    pub fn offscreen_open_page_menu(&mut self, cx: &mut Context<Self>) {
        self.menu = Some(Menu::Page);
        cx.notify();
    }

    /// Ask to delete workflow `name` (`--visual-figma`).
    #[cfg(feature = "visual-check")]
    pub fn offscreen_confirm_delete(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_delete(name, window, cx);
    }

    /// Open the draft row: a new workflow, or a new status
    /// (`--visual-figma`).
    #[cfg(feature = "visual-check")]
    pub fn offscreen_draft(&mut self, status: bool, window: &mut Window, cx: &mut Context<Self>) {
        let draft = if status {
            Draft::Status { category: StatusCategory::Backlog }
        } else {
            Draft::Workflow { from: None }
        };
        self.open_draft(draft, String::new(), window, cx);
    }

    /// Give each status its controls: a name field showing its name (none
    /// for a managed catalog) and a Category Select on its category; new
    /// ones for new statuses, the name put back in any field that isn't
    /// being typed in (or in `reset`'s, whose edit was refused).
    fn sync_controls(&mut self, reset: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let managed = self.state.read_only().is_some();
        let statuses = self.state.statuses();
        self.controls.retain(|id, _| statuses.iter().any(|s| &s.id == id));
        for status in statuses {
            let id = status.id.clone();
            if !self.controls.contains_key(&id) {
                let category = cx.new(|cx| category_select(&id, cx));
                let picked = {
                    let id = id.clone();
                    cx.subscribe_in(&category, window, move |this, _, event: &SelectEvent, window, cx| {
                        if let SelectEvent::Picked(ix) = event {
                            if let Some(&c) = CATEGORIES.get(*ix) {
                                this.request(Edit::SetCategory { id: id.clone(), category: c }, window, cx);
                            }
                        }
                    })
                };
                self.controls.insert(id.clone(), StatusControls { name: None, category, _picked: picked });
            }
            let at = CATEGORIES.iter().position(|c| *c == status.category);
            let controls = self.controls.get_mut(&id).expect("just made");
            controls.category.update(cx, |s, cx| s.set_selected(at, cx));
            if managed {
                // A tracker's statuses are renamed there: no name fields.
                controls.name = None;
                continue;
            }
            match &controls.name {
                None => {
                    let input = cx.new(|cx| InputState::new(window, cx).default_value(status.name.clone()));
                    let sub = {
                        let id = id.clone();
                        cx.subscribe_in(&input, window, move |this, _, event: &InputEvent, window, cx| {
                            if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                                this.rename(&id, window, cx);
                            }
                        })
                    };
                    controls.name = Some((input, sub));
                }
                Some((input, _)) => {
                    let input = input.clone();
                    let typing = input.read(cx).focus_handle(cx).is_focused(window);
                    let forced = reset == Some(id.as_str());
                    if (forced || !typing) && input.read(cx).value() != status.name.as_str() {
                        input.update(cx, |s, cx| s.set_value(status.name.clone(), window, cx));
                    }
                }
            }
        }
    }

    /// The header's indicator follows the saves.
    fn follow_save(&mut self, status: SaveStatus, cx: &mut Context<Self>) {
        self.save.update(cx, |s, cx| s.follow(&status, cx));
    }

    /// Make `edit` and save it (after the save in flight, if any).
    fn request(&mut self, edit: Edit, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        if let Some(job) = self.state.request(edit) {
            self.follow_save(SaveStatus::Saving, cx);
            self.start(job, window, cx);
        }
        cx.notify();
    }

    /// Save one edit off the UI thread; when it lands, start the next.
    fn start(&mut self, (config, edit): (WorkflowConfig, Edit), window: &mut Window, cx: &mut Context<Self>) {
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
        let created = match (&done.edit, &done.error) {
            (Edit::CreateWorkflow { name }, None) => Some(name.clone()),
            _ => None,
        };
        let refused = match (&done.edit, &done.error) {
            (Edit::RenameStatus { id, .. }, Some(_)) => Some(id.clone()),
            _ => None,
        };
        let failed = done.error.clone();
        let next = self.state.committed(done);
        self.sync_controls(refused.as_deref(), window, cx);
        match next {
            Some(job) => self.start(job, window, cx),
            None => self.follow_save(
                match failed {
                    Some(e) => SaveStatus::Failed(e),
                    None => SaveStatus::Saved,
                },
                cx,
            ),
        }
        if let Some(name) = created {
            cx.emit(WorkflowsEvent::Edit(name));
        }
        cx.notify();
    }

    /// A name field was left (or Return pressed in it): save a changed name.
    fn rename(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some((input, _)) = self.controls.get(id).and_then(|c| c.name.as_ref()) else {
            return;
        };
        let typed = input.read(cx).value().trim().to_string();
        let current = self.state.statuses().into_iter().find(|s| s.id == id).map(|s| s.name);
        if current.as_deref().is_some_and(|name| name != typed) {
            self.request(Edit::RenameStatus { id: id.to_string(), name: typed }, window, cx);
        }
    }

    /// Open the draft row: `draft`, its field holding `text`, focused.
    fn open_draft(&mut self, draft: Draft, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.state.draft = Some(draft);
        self.menu = None;
        self.draft_input.update(cx, |s, cx| s.set_value(text, window, cx));
        let focus = self.draft_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    fn close_draft(&mut self, cx: &mut Context<Self>) {
        self.state.draft = None;
        self.state.clear_error(&Target::NewWorkflow);
        self.state.clear_error(&Target::NewStatus);
        cx.notify();
    }

    /// Return in the draft row: create it.
    fn submit_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.draft_input.read(cx).value().trim().to_string();
        let edit = match self.state.draft.clone() {
            None => return,
            Some(_) if name.is_empty() => return,
            Some(Draft::Workflow { from: None }) => Edit::CreateWorkflow { name },
            Some(Draft::Workflow { from: Some(from) }) => Edit::DuplicateWorkflow { from, name },
            Some(Draft::Status { category }) => Edit::AddStatus { name, category },
        };
        self.request(edit, window, cx);
    }

    fn drop_status(&mut self, dragged: &str, onto: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(edit) = self.state.drop_status(dragged, onto) {
            self.request(edit, window, cx);
        }
    }

    /// Delete status `id`, unless a workflow uses it (its button is dimmed,
    /// and ⌘⌫ says why).
    fn delete_status(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        match self.state.delete_status_blocked(id) {
            Some(why) => {
                self.state.set_error(Target::Status(id.to_string()), why);
                cx.notify();
            }
            None => self.request(Edit::DeleteStatus { id: id.to_string() }, window, cx),
        }
    }

    /// What the workflows table reports.
    fn workflow_event(&mut self, event: &TableEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            TableEvent::Open(row) | TableEvent::Action { row, action: "edit" } => {
                self.menu = None;
                cx.emit(WorkflowsEvent::Edit(row.to_string()));
            }
            TableEvent::Action { row, action: "more" } | TableEvent::Menu(row) => {
                self.toggle_menu(Menu::Workflow(row.to_string()), cx)
            }
            TableEvent::Delete(row) => self.ask_delete(row, window, cx),
            TableEvent::Retry => self.retry(window, cx),
            _ => {}
        }
    }

    /// What the statuses table reports.
    fn status_event(&mut self, event: &TableEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            TableEvent::Action { row, action: "delete" } | TableEvent::Delete(row) => {
                self.delete_status(row.as_ref(), window, cx)
            }
            TableEvent::Reordered { dragged, onto } => {
                self.drop_status(dragged.as_ref(), onto.as_ref(), window, cx)
            }
            TableEvent::Retry => self.retry(window, cx),
            _ => {}
        }
    }

    fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.clear_error(&Target::Page);
        self.load(window, cx);
        cx.notify();
    }

    /// Ask to delete workflow `name`: the confirm dialog, unless it can't be
    /// deleted (the default, the only one), when its row says why.
    fn ask_delete(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        if let Some(why) = self.state.delete_workflow_blocked(name) {
            self.state.set_error(Target::Workflow(name.to_string()), why);
            cx.notify();
            return;
        }
        self.confirm = Some(name.to_string());
        self.dialog_button = DialogFocus::Confirm;
        window.focus(&self.dialog_focus, cx);
        cx.notify();
    }

    fn cancel_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm = None;
        self.workflows.update(cx, |t, cx| t.focus(window, cx));
        cx.notify();
    }

    fn run_confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(name) = self.confirm.take() {
            self.workflows.update(cx, |t, cx| t.focus(window, cx));
            self.request(Edit::DeleteWorkflow { name }, window, cx);
        }
    }

    /// The confirm dialog's keys: Esc cancels, Return presses the button
    /// the keyboard is on, Tab (or ← →) moves between the two.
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

    /// Open a far file in an editor session on the far machine (a remote
    /// window's Edit YAML); an error shows at `target`. The files are read
    /// again when the window comes back to the front.
    fn open_far(&mut self, file: shelbi_app::far::FarFile, label: String, target: Target, cx: &mut Context<Self>) {
        self.reload_on_return = true;
        super::far_editor::open_from(&self.handle.link, file, label, cx, move |this: &mut Self, e, cx| {
            this.state.set_error(target, e);
            cx.notify();
        });
    }

    fn toggle_menu(&mut self, menu: Menu, cx: &mut Context<Self>) {
        self.menu = if self.menu.as_ref() == Some(&menu) { None } else { Some(menu) };
        cx.notify();
    }

    /// Open `statuses.yaml` in the user's editor (writing the shipped
    /// catalog first, should the project have none yet): the Statuses
    /// section's Edit YAML and the ⋯ menu's Open statuses.yaml.
    fn edit_yaml(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let Some(path) = self.state.config().map(|c| c.statuses_path().to_path_buf()) else {
            return;
        };
        if self.handle.link.is_remote() {
            // The far daemon writes the shipped catalog first, there.
            self.open_far(shelbi_app::far::FarFile::Statuses, STATUSES_FILE.into(), Target::Page, cx);
            return;
        }
        let project = self.state.project().to_string();
        let prepare = move |path: &Path| prepare_statuses_yaml(&project, path);
        self.open_yaml(path, Target::Page, prepare, window, cx);
        cx.notify();
    }

    /// Open workflow `name`'s file in the user's editor (its ⋮ menu's Edit
    /// YAML), one that can't be read too: that's how it gets fixed.
    fn edit_workflow_yaml(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let Some(path) = self.state.config().map(|c| c.workflow_path(name)) else {
            return;
        };
        let stem = name.to_string();
        let prepare = move |path: &Path| prepare_workflow_yaml(&stem, path);
        self.open_yaml(path, Target::Workflow(name.to_string()), prepare, window, cx);
        cx.notify();
    }

    /// Open `path` in the user's editor off the UI thread, once `prepare`
    /// has it ready; an error shows at `target`. The files are read again
    /// when the window comes back to the front.
    fn open_yaml(
        &mut self,
        path: PathBuf,
        target: Target,
        prepare: impl FnOnce(&Path) -> Result<(), String> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.handle.link.is_remote() {
            let file = shelbi_app::far::FarFile::path(path.to_string_lossy());
            let label = super::far_editor::label_of(&path.to_string_lossy());
            self.open_far(file, label, target, cx);
            return;
        }
        self.reload_on_return = true;
        let open = cx.background_executor().spawn(async move {
            prepare(&path)?;
            let file = path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            super::external_edit::open_file(&path).map_err(|e| format!("Couldn't open {file}: {e}"))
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
    }

    /// Scroll the Statuses section to the top of the page once it has
    /// painted.
    fn bring_statuses_into_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(section) = self.statuses_anchor.get() else {
            // Not drawn yet: try again on the next frame.
            cx.on_next_frame(window, |_, _, cx| cx.notify());
            return;
        };
        self.scroll_to_statuses = false;
        let top = self.scroll.bounds().top() + px(ui::PAGE_PAD_TOP);
        let offset = self.scroll.offset();
        let max = self.scroll.max_offset().y;
        let y = (offset.y - (section.top() - top)).min(px(0.0)).max(-max);
        self.scroll.set_offset(point(offset.x, y));
        cx.notify();
    }
}

impl EventEmitter<WorkflowsEvent> for WorkflowsPage {}

/// Status `id`'s Category Select: quiet in its row (`status-row-<id>`),
/// each category with its glyph. Its debug selectors are
/// `status-category-<id>-button`, `-menu` and `-option-<n>`.
fn category_select(id: &str, cx: &mut Context<Select>) -> Select {
    let mut s = Select::new(format!("status-category-{id}"), cx);
    let options = CATEGORIES
        .iter()
        .map(|&c| SelectOption::new(category_label(c)).leading(category_glyph(c)))
        .collect();
    s.set_groups(vec![SelectGroup::new(options)], cx);
    s.set_quiet(Some(format!("{STATUS_TABLE}-row-{id}").into()), cx);
    s.set_width(SelectWidth::Fixed(CATEGORY_W), cx);
    s.set_search(Search::Never, "", cx);
    s
}

/// A category's glyph, as a Select option's leading element.
fn category_glyph(category: StatusCategory) -> Leading {
    Leading::Custom(Rc::new(move |theme: &Theme| style::status_icon(category, theme).into_any_element()))
}

/// The workflows table's columns: each sorts.
fn workflow_columns() -> Vec<Column> {
    vec![
        Column::name("workflow", "Workflow").sortable(),
        Column::fixed("statuses", "Statuses", COUNT_W).right().sortable(),
        Column::fixed("transitions", "Transitions", COUNT_W).right().sortable(),
    ]
}

/// The statuses table's columns: none sorts (the order is the catalog's).
/// The Category Select stays a Select when the table wraps.
fn status_columns() -> Vec<Column> {
    vec![
        Column::name("name", "Name"),
        Column::fixed("id", "ID", ID_W),
        Column::fixed("category", "Category", CATEGORY_W).wraps_as_control(),
        Column::fixed("used", "Used in", USED_IN_W),
    ]
}

/// `message` as a callout's two lines: its first clause as a sentence, the
/// rest as its detail ("Couldn't open task.yaml: no such file" reads
/// "Couldn't open task.yaml." over "no such file").
fn split_message(message: &str) -> (String, Option<String>) {
    match message.split_once(": ") {
        Some((head, tail)) if !tail.trim().is_empty() => {
            (format!("{}.", head.trim_end_matches('.')), Some(tail.to_string()))
        }
        _ => (message.to_string(), None),
    }
}

/// The quiet name field (`Quiet variant`): plain text at rest, the field's
/// fill and edge while the pointer is on its row, the field with its ring
/// while focused.
fn quiet_field(input: &Entity<InputState>, focused: bool, row: SharedString, theme: &Theme) -> Div {
    let text = Input::new(input)
        .appearance(false)
        .h_full()
        .px_0()
        .type_style(Type::Base)
        .text_color(theme.form_text);
    if focused {
        return controls::field(div().flex_1().min_w_0().h_full().child(text), true, theme).w_full();
    }
    let hover = *theme;
    div()
        .relative()
        .flex()
        .flex_row()
        .items_center()
        .w_full()
        .h(px(FIELD_H))
        .px(px(FIELD_PAD_X + 1.0))
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .rounded(px(FIELD_RADIUS))
                .border_1()
                .border_color(theme.input_border.opacity(0.0))
                .group_hover(row, move |s| s.bg(hover.toolbar).border_color(hover.input_border)),
        )
        .child(div().flex_1().min_w_0().h_full().child(text))
}

impl WorkflowsPage {
    /// The workflows table: loading until the first read lands, its failure
    /// with Retry if that read failed, else the rows (the draft row on top).
    fn render_workflows(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let table = Table::new(&self.workflows, workflow_columns());
        let table = match (self.state.config(), self.state.error_at(&Target::Page)) {
            (None, Some(e)) => {
                let (message, detail) = split_message(e);
                table.body(Body::Failed(Failure { message: message.into(), detail: detail.unwrap_or_default().into() }))
            }
            (None, None) => table.body(Body::Loading),
            (Some(config), _) => {
                let mut rows: Vec<Row> = self.state.workflows().into_iter().map(|w| self.workflow_row(w)).collect();
                rows.extend(config.unreadable().iter().map(|u| self.unreadable_row(&u.name, &u.error)));
                let draft = matches!(self.state.draft, Some(Draft::Workflow { .. })).then(|| TableDraft {
                    input: self.draft_input.clone(),
                    placeholder: WORKFLOW_NAME.into(),
                    error: self.state.error_at(&Target::NewWorkflow).map(|e| SharedString::from(e.to_string())),
                });
                table.rows(rows).draft(draft)
            }
        };
        ui::section("workflows-section", theme)
            .child(self.escape_closes_draft(table, cx))
            .into_any_element()
    }

    /// `table` with Esc in its draft row's field closing the row.
    fn escape_closes_draft(&self, table: Table, cx: &mut Context<Self>) -> Div {
        div()
            .w_full()
            .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                if this.state.draft.is_some() {
                    this.close_draft(cx);
                    cx.stop_propagation();
                }
            }))
            .child(table)
    }

    /// Workflow `w`'s row: its name (Default badge) over its description (or
    /// its error), its counts; Edit and ⋮.
    fn workflow_row(&self, w: WorkflowSummary) -> Row {
        let name = w.name.clone();
        let mut cell = Name::new(name.clone());
        if w.is_default {
            cell = cell.badge("Default");
        }
        cell = match (self.state.error_at(&Target::Workflow(name.clone())), &w.description) {
            (Some(e), _) => cell.error(e.to_string()),
            (None, Some(d)) if !d.trim().is_empty() => cell.secondary(d.clone()),
            _ => cell,
        };
        Row::new(
            name.clone(),
            vec![Cell::Name(cell), Cell::Number(w.statuses as i64), Cell::Number(w.transitions as i64)],
        )
        .actions(vec![
            RowAction::new("edit", icons::PENCIL_BUTTON, "Edit workflow", action_label("Edit", &name)),
            self.more_action(&name),
        ])
        .deletes(true)
        .menu(true)
    }

    /// A workflow file that can't be read: its name over its error, and ⋮
    /// (Edit YAML only). Clicking it opens nothing.
    fn unreadable_row(&self, name: &str, error: &str) -> Row {
        let message = self
            .state
            .error_at(&Target::Workflow(name.to_string()))
            .map(str::to_string)
            .unwrap_or_else(|| format!("Can’t be edited here: {error}"));
        Row::new(name.to_string(), vec![Cell::Name(Name::new(name.to_string()).error(message)), Cell::Empty, Cell::Empty])
            .inert()
            .actions(vec![self.more_action(name)])
            .menu(true)
    }

    /// Workflow `name`'s ⋮ button, held (and anchoring its menu) while open.
    fn more_action(&self, name: &str) -> RowAction {
        let more = RowAction::new("more", icons::ELLIPSIS_VERTICAL_BUTTON, "More", action_label("More for", name));
        if self.menu == Some(Menu::Workflow(name.to_string())) {
            more.open(true).anchor(&self.menu_anchor)
        } else {
            more
        }
    }

    /// The Statuses section: Edit YAML and New status (or, managed, the
    /// callout and Sync now), the sync's and the rows' callouts, the table.
    fn render_statuses(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let managed = self.state.read_only().is_some();
        let action = if managed {
            let sync = if self.state.syncing() {
                style::disabled_content_button(
                    "statuses-sync",
                    style::ButtonContent::label(SYNCING).left(icons::ARROW_PATH),
                    ButtonKind::Secondary,
                    ButtonSize::Small,
                    theme,
                )
            } else {
                header_button("statuses-sync", icons::ARROW_PATH, SYNC_NOW, theme)
                    .on_click(cx.listener(|this, _, window, cx| this.sync_now(window, cx)))
            };
            sync.into_any_element()
        } else {
            let edit_yaml = header_button("statuses-edit-yaml", icons::DOCUMENT_TEXT, "Edit YAML", theme)
                .on_click(cx.listener(|this, _, window, cx| this.edit_yaml(window, cx)));
            let new_status = header_button("statuses-new", icons::PLUS, "New status", theme).on_click(cx.listener(
                |this, _, window, cx| {
                    this.open_draft(Draft::Status { category: StatusCategory::Backlog }, String::new(), window, cx)
                },
            ));
            div()
                .flex()
                .flex_row()
                .gap(px(8.0))
                .child(edit_yaml)
                .child(new_status)
                .into_any_element()
        };

        let mut notes: Vec<AnyElement> = Vec::new();
        if let Some((title, detail)) = self.state.banner_parts() {
            notes.push(
                ui::callout("statuses-managed", CalloutTone::Warning, title, theme)
                    .detail(detail)
                    .into_any_element(),
            );
        }
        if let Some(note) = self.state.sync_note() {
            let (tone, text) = match note {
                Ok(line) => (CalloutTone::Success, line),
                Err(why) => (CalloutTone::Error, why),
            };
            let (title, detail) = split_message(text);
            let mut c = ui::callout("statuses-sync-note", tone, title, theme);
            if let Some(d) = detail {
                c = c.detail(d);
            }
            notes.push(c.into_any_element());
        }
        let ids: Vec<String> = self.state.statuses().into_iter().map(|s| s.id).collect();
        for (target, e) in self.state.errors() {
            if let Target::Status(id) = target {
                if ids.contains(id) {
                    notes.push(ui::callout(format!("status-error-{id}"), CalloutTone::Error, e.clone(), theme).into_any_element());
                }
            }
        }

        let table = Table::new(&self.statuses, status_columns()).reorder(!managed);
        let table = match (self.state.config(), self.state.error_at(&Target::Page)) {
            (None, Some(e)) => {
                let (message, detail) = split_message(e);
                table.body(Body::Failed(Failure { message: message.into(), detail: detail.unwrap_or_default().into() }))
            }
            (None, None) => table.body(Body::Loading),
            (Some(_), _) => {
                let rows = self
                    .state
                    .statuses()
                    .into_iter()
                    .map(|s| self.status_row(s, theme, window, cx))
                    .collect();
                let draft = matches!(self.state.draft, Some(Draft::Status { .. })).then(|| TableDraft {
                    input: self.draft_input.clone(),
                    placeholder: STATUS_NAME.into(),
                    error: self.state.error_at(&Target::NewStatus).map(|e| SharedString::from(e.to_string())),
                });
                table.rows(rows).draft(draft)
            }
        };
        let content = div()
            .flex()
            .flex_col()
            .gap(px(ui::SECTION_HEAD_GAP))
            .children(notes)
            .child(self.escape_closes_draft(table, cx).debug_selector(|| "statuses-table".into()));
        div()
            .relative()
            .w_full()
            .child(style::anchor_probe(&self.statuses_anchor))
            .child(
                ui::section("statuses-section", theme)
                    .title("Statuses")
                    .description(STATUSES_HELP)
                    .action(action)
                    .child(content),
            )
            .into_any_element()
    }

    /// Status `s`'s row: its glyph and name (a quiet field, or text for a
    /// managed catalog), ID, Category Select and the workflows using it;
    /// Delete (dimmed, with why, when it can't be).
    fn status_row(&self, s: StatusSummary, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Row {
        let id = s.id.clone();
        let row_group = SharedString::from(format!("{STATUS_TABLE}-row-{id}"));
        let controls = self.controls.get(&id);
        let name_selector = format!("status-name-{id}");
        let name: AnyElement = match controls.and_then(|c| c.name.as_ref()) {
            Some((input, _)) => {
                let focused = input.read(cx).focus_handle(cx).is_focused(window);
                quiet_field(input, focused, row_group.clone(), theme)
                    .debug_selector(move || name_selector)
                    .into_any_element()
            }
            None => div()
                .debug_selector(move || name_selector)
                .flex_1()
                .min_w_0()
                .truncate()
                .type_style(Type::Base)
                .text_color(theme.foreground)
                .child(s.name.clone())
                .into_any_element(),
        };
        let name_cell = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(GLYPH_GAP))
            .w_full()
            .min_w_0()
            .child(div().flex_none().child(style::status_icon(s.category, theme)))
            .child(div().flex_1().min_w_0().child(name))
            .into_any_element();
        let category = match controls {
            Some(c) => {
                let selector = format!("status-category-{id}");
                div()
                    .debug_selector(move || selector)
                    .flex_none()
                    .child(c.category.clone())
                    .into_any_element()
            }
            None => div().into_any_element(),
        };
        let used_in = if s.used_in.is_empty() {
            Cell::Empty
        } else {
            Cell::Pills(s.used_in.iter().map(|w| Pill::neutral(w.clone())).collect())
        };
        let row = Row::new(
            id.clone(),
            vec![
                Cell::Element { element: name_cell, text: s.name.clone().into() },
                Cell::Mono(id.clone().into()),
                Cell::Element { element: category, text: category_label(s.category).into() },
                used_in,
            ],
        )
        .inert();
        if self.state.read_only().is_some() {
            return row;
        }
        let blocked = self.state.delete_status_blocked(&id);
        let delete = RowAction::new("delete", icons::TRASH_BUTTON, "Delete status", action_label("Delete", &s.name));
        let delete = match &blocked {
            Some(why) => delete.disabled(why.clone()),
            None => delete,
        };
        row.actions(vec![delete]).deletes(blocked.is_none())
    }

    /// The Categories legend: two columns of a category's glyph, name and
    /// what it means.
    fn render_categories(&self, theme: &Theme) -> AnyElement {
        let column = |cats: &[StatusCategory]| {
            div().flex().flex_col().flex_1().min_w_0().gap(px(LEGEND_ROW_GAP)).children(cats.iter().map(|&c| {
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(GLYPH_GAP))
                    .type_style(Type::Small)
                    .child(div().flex_none().pt(px(1.0)).child(style::status_icon(c, theme)))
                    .child(
                        div()
                            .flex_none()
                            .w(px(LEGEND_NAME_W))
                            .type_style(Type::SmallMedium)
                            .text_color(theme.text_loud)
                            .child(category_label(c)),
                    )
                    .child(div().flex_1().min_w_0().text_color(theme.muted).child(category_help(c)))
            }))
        };
        ui::section("status-categories", theme)
            .title(CATEGORIES_TITLE)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(LEGEND_COLUMN_GAP))
                    .child(column(&CATEGORIES[..3]))
                    .child(column(&CATEGORIES[3..])),
            )
            .into_any_element()
    }

    /// The open menu: a workflow's ⋮ (Edit YAML, Duplicate, Set as default,
    /// then Delete workflow after a rule; an unreadable file's has Edit
    /// YAML only) or the header's ⋯ (Open statuses.yaml). Closed by a press
    /// outside it, its button included.
    fn render_menu(&self, menu: &Menu, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let opaque = theme.opaque();
        let panel = |id: &'static str| {
            style::popover(
                div()
                    .id(id)
                    .debug_selector(move || id.into())
                    .role(Role::Menu)
                    .flex()
                    .flex_col()
                    .p(px(4.0))
                    .w(px(MENU_W))
                    .occlude(),
                &opaque,
            )
        };
        let item = |id: String, label: &'static str| {
            style::select_row(SharedString::from(id), false, &opaque)
                .role(Role::MenuItem)
                .aria_label(label)
                .child(label)
        };
        let blocked = |id: String, label: &'static str, why: String| {
            item(id, label)
                .opacity(ui::DISABLED_OPACITY)
                .cursor_default()
                .tooltip(style::tooltip(why))
                .on_click(|_, _, cx: &mut App| cx.stop_propagation())
        };
        let panel = match menu {
            Menu::Page => panel("workflows-menu").child(
                style::select_row("workflows-menu-open", false, &opaque)
                    .role(Role::MenuItem)
                    .child(format!("Open {STATUSES_FILE}"))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.edit_yaml(window, cx);
                    })),
            ),
            Menu::Workflow(name) => {
                let config = self.state.config()?;
                let readable = config.workflow(name).is_some();
                if !readable && !config.unreadable().iter().any(|u| &u.name == name) {
                    return None;
                }
                let edit_yaml = {
                    let name = name.clone();
                    item(format!("workflow-edit-yaml-{name}"), "Edit YAML").on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.edit_workflow_yaml(&name, window, cx);
                        },
                    ))
                };
                let mut panel = panel("workflow-menu").child(edit_yaml);
                if readable {
                    let duplicate = {
                        let name = name.clone();
                        item(format!("workflow-duplicate-{name}"), "Duplicate").on_click(cx.listener(
                            move |this, _: &ClickEvent, window, cx| {
                                cx.stop_propagation();
                                let suggested = this.state.duplicate_name(&name);
                                this.open_draft(Draft::Workflow { from: Some(name.clone()) }, suggested, window, cx);
                            },
                        ))
                    };
                    let is_default = config.default_workflow() == name;
                    let default = if is_default {
                        blocked(format!("workflow-set-default-{name}"), "Set as default", "Already the default".into())
                    } else {
                        let name = name.clone();
                        item(format!("workflow-set-default-{name}"), "Set as default").on_click(cx.listener(
                            move |this, _: &ClickEvent, window, cx| {
                                cx.stop_propagation();
                                this.request(Edit::SetDefault { name: name.clone() }, window, cx);
                            },
                        ))
                    };
                    let delete = match self.state.delete_workflow_blocked(name) {
                        Some(why) => blocked(format!("workflow-delete-{name}"), "Delete workflow", why),
                        None => {
                            let name = name.clone();
                            item(format!("workflow-delete-{name}"), "Delete workflow").on_click(cx.listener(
                                move |this, _: &ClickEvent, window, cx| {
                                    cx.stop_propagation();
                                    this.ask_delete(&name, window, cx);
                                },
                            ))
                        }
                    }
                    .text_color(opaque.error);
                    panel = panel
                        .child(duplicate)
                        .child(default)
                        .child(div().flex_none().my(px(4.0)).mx(px(-4.0)).h(px(1.0)).bg(opaque.divider))
                        .child(delete);
                }
                panel
            }
        };
        let placed = placed(&self.menu_anchor, panel)
            .gap(PAGE_MENU_GAP)
            .align_right()
            .on_dismiss(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.menu = None;
                cx.notify();
            }));
        Some(deferred(placed).with_priority(1).into_any_element())
    }

    /// The confirm dialog over the page, for the workflow being deleted:
    /// `workflows::confirmation()`'s question as its title and body.
    fn render_confirm(&self, name: &str, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let (title, body) = self
            .state
            .confirmation_parts(&Edit::DeleteWorkflow { name: name.to_string() })
            .unwrap_or_default();
        let dialog = ui::confirm_dialog("workflow-confirm", title, body, "Delete workflow", theme)
            .focus(Some(self.dialog_button))
            .on_cancel(cx.listener(|this, _: &ClickEvent, window, cx| this.cancel_confirm(window, cx)))
            .on_confirm(cx.listener(|this, _: &ClickEvent, window, cx| this.run_confirm(window, cx)));
        ui::scrim("workflow-confirm-scrim", theme)
            .track_focus(&self.dialog_focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| this.dialog_key(event, window, cx)))
            .child(dialog)
            .into_any_element()
    }

    /// The callouts under the header: an error that isn't a row's (a reread
    /// that failed, with Retry; an Edit YAML that couldn't open), and what
    /// the last save dropped.
    fn callouts(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = Vec::new();
        // Before the first read lands, the tables show its failure.
        if let Some(e) = self.state.error_at(&Target::Page).filter(|_| self.state.config().is_some()) {
            let (title, detail) = split_message(e);
            let mut callout = ui::callout("workflows-error", CalloutTone::Error, title, theme);
            if let Some(d) = detail {
                callout = callout.detail(d);
            }
            if e.starts_with("Couldn't read") {
                let retry = style::button("workflows-error-retry", "Retry", ButtonKind::Secondary, ButtonSize::Small, false, theme)
                    .on_click(cx.listener(|this, _, window, cx| this.retry(window, cx)));
                callout = callout.action(retry);
            }
            out.push(callout.into_any_element());
        }
        if let Some(n) = self.state.notice() {
            let (title, detail) = split_message(n);
            let mut callout = ui::callout("workflows-notice", CalloutTone::Warning, title, theme);
            if let Some(d) = detail {
                callout = callout.detail(d);
            }
            out.push(callout.into_any_element());
        }
        out
    }
}

impl Render for WorkflowsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *cx.global::<Theme>();
        if std::mem::take(&mut self.reload) {
            self.load(window, cx);
        }
        if self.scroll_to_statuses {
            self.bring_statuses_into_view(window, cx);
        }
        let new_workflow = header_button("workflows-new", icons::PLUS, "New workflow", &theme).on_click(cx.listener(
            |this, _, window, cx| this.open_draft(Draft::Workflow { from: None }, String::new(), window, cx),
        ));
        let page_menu_open = self.menu == Some(Menu::Page);
        let menu_button = self.state.config().map(|_| {
            ui::menu_button("workflows-menu-button", page_menu_open, &theme)
                .when(page_menu_open, |d| d.child(style::anchor_probe(&self.menu_anchor)))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_menu(Menu::Page, cx)))
        });
        let host = self.source.key().host().map(str::to_string);
        let eyebrow = ui::eyebrow(self.state.project(), host.as_deref());
        let menu = self.menu.clone().and_then(|m| self.render_menu(&m, &theme, cx));
        let confirm = self.confirm.clone().map(|name| self.render_confirm(&name, &theme, cx));
        let callouts = self.callouts(&theme, cx);
        let workflows = self.render_workflows(&theme, cx);
        let statuses = self.render_statuses(&theme, window, cx);
        let categories = self.render_categories(&theme);
        let mut page = ui::page("settings-workflows", eyebrow, "Workflows", &theme)
            .description(WORKFLOWS_HELP)
            .action(new_workflow)
            .save_indicator(self.save.clone())
            .track_scroll(&self.scroll);
        if let Some(button) = menu_button {
            page = page.menu(button);
        }
        for callout in callouts {
            page = page.callout(callout);
        }
        div()
            .relative()
            .size_full()
            .child(page.child(workflows).child(statuses).child(categories))
            .children(menu)
            .children(confirm)
    }
}

// ---- The page's old table kit ----------------------------------------------
//
// Settings ▸ Workflows, Agents and Workspaces moved to the Settings table
// (`settings_ui::table`); the redesign's cleanup chunk (c16) deletes these
// once nothing uses them.

/// The page's titles: `Desktop/Heading`, 18 / 28 semibold.
#[allow(dead_code)]
const TITLE_SIZE: f32 = 18.0;
/// A row's 24pt icon buttons (edit, ⋮, delete).
#[allow(dead_code)]
pub(super) const ROW_BUTTON: f32 = 24.0;
/// A menu's gap under its button.
#[allow(dead_code)]
pub(super) const MENU_GAP: f32 = 6.0;

/// A section's header (`Header`, 2301:5824): the title and its buttons, the
/// helper under them.
#[allow(dead_code)]
pub(super) fn section_header(title: &'static str, help: &'static str, buttons: Vec<AnyElement>, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .type_style(Type::Heading)
                        .text_size(px(TITLE_SIZE))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text_loud)
                        .child(title),
                )
                .children(buttons),
        )
        .child(div().type_style(Type::Small).text_color(theme.form_hint).child(help))
}

/// A bordered table (`Workflow index`, `Table`): its column headings, a
/// rule, then its rows. The Settings frames' edge is the form controls'
/// (`input_border`); the rule under the headings is the stronger divider.
#[allow(dead_code)]
pub(super) fn table(headings: Div, rows: Vec<AnyElement>, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .w_full()
        .rounded(px(6.0))
        .border_1()
        .border_color(theme.input_border)
        .child(headings.type_style(Type::SmallMedium).text_color(theme.form_hint))
        .child(div().h(px(1.0)).bg(theme.divider_strong))
        .children(rows)
}

/// The least a [`name_and_columns`] row's name takes beside its columns.
#[allow(dead_code)]
pub(crate) const NAME_BASIS: f32 = 200.0;

/// A table row (or its headings) whose name takes what its fixed columns
/// leave (Settings ▸ Agents, ▸ Workspaces): `name` grows from
/// [`NAME_BASIS`], and `columns` sit together at its right. A table too
/// narrow for both (a window tiled at half a screen) wraps the columns onto
/// a line of their own under the name, where a column that can shrink
/// (`min_w_0`) gives way before the group runs past the edge. The headings,
/// laid out the same way, wrap at the same width, so they stay over their
/// columns.
#[allow(dead_code)]
pub(super) fn name_and_columns<E: Styled + ParentElement>(
    row: E,
    name: Div,
    columns: impl IntoIterator<Item = AnyElement>,
) -> E {
    row.flex()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_x(px(24.0))
        .gap_y(px(12.0))
        .child(name.flex_grow_1().flex_basis(px(NAME_BASIS)).min_w_0())
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(24.0))
                .min_w_0()
                .children(columns),
        )
}

/// A header's button: the Button component at Small with a left icon.
pub(super) fn header_button(id: &'static str, icon: Icon, label: &'static str, theme: &Theme) -> Stateful<Div> {
    style::small_icon_button(id, icon, label, ButtonKind::Secondary, false, theme)
}

/// A row's 24pt icon button (`Delete status`): `icon` (18pt) on the
/// overlay fill, 6pt corners; `inert` dims it and drops the pointer.
#[allow(dead_code)]
pub(super) fn row_button(id: impl Into<SharedString>, icon: Icon, inert: bool, theme: &Theme) -> Stateful<Div> {
    let id: SharedString = id.into();
    let selector = id.clone();
    let d = div()
        .id(id.clone())
        .debug_selector(move || selector.to_string())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(ROW_BUTTON))
        .rounded(px(6.0));
    if inert {
        d.bg(theme.background)
            .opacity(0.4)
            .child(heroicon(icon).text_color(theme.icon))
    } else {
        fill_layer(
            d.cursor_pointer(),
            id,
            px(6.0),
            [theme.background, theme.background_hover, theme.background_active],
        )
        .child(heroicon(icon).text_color(theme.icon))
    }
}

/// An error line under the row it's about.
#[allow(dead_code)]
pub(super) fn row_error(selector: String, text: &str, theme: &Theme) -> Div {
    div()
        .debug_selector(move || selector.clone())
        .px(px(12.0))
        .pb(px(10.0))
        .type_style(Type::XSmall)
        .text_color(theme.error)
        .child(text.to_string())
}

/// A popup menu's panel (the caller places it against its button with
/// [`placed`], which scrolls it when capped).
#[allow(dead_code)]
pub(super) fn popup(id: &'static str, theme: &Theme) -> Stateful<Div> {
    style::popover(
        div()
            .id(id)
            .debug_selector(move || id.into())
            .flex()
            .flex_col()
            .p_1()
            .w(px(MENU_W))
            .overflow_y_scroll()
            .occlude(),
        theme,
    )
}
