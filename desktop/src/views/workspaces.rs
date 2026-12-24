//! Settings ▸ Workspaces (`docs:Plans/desktop-settings-redesign.md`,
//! "Workspaces (project)"): the project's workspace pool and the machines
//! that host it, as configuration. The runtime Machines view
//! (`views::machines`) stays the place to watch them work; this page is
//! where they're declared.
//!
//! On the Settings scaffold ([`settings_ui::page`]): the project's name as
//! the eyebrow (with its host for a remote project), the save indicator and
//! the ⋯ menu (Open the file the pool lives in) on its line; the title, New
//! workspace beside it. Then two sections,
//! each a [`settings_ui::table`]:
//!
//! - **Workspaces**: the workspace (its worktree, middle-truncated, under
//!   it), its machine (Local or SSH under it), its tags as pills (a
//!   machine's inherited ones outlined, "From {machine}"), its slot. A row
//!   opens the Edit dialog, as its pencil does; its ⋮ holds Remove
//!   workspace… (confirmed in a dialog). Loading shows skeleton rows, an
//!   empty pool the empty state, a config that can't be read a callout with
//!   Retry.
//! - **Machines**: the machine (its SSH host under it), its root project
//!   directory, how many workspaces it runs, and its status as a dot and a
//!   label (SSH's reason under Unreachable). A row opens Configure, as its
//!   pencil does.
//!
//! The config is read off the UI thread (its project source's
//! `workspaces_config`), and read again each time the page is shown and
//! when the window comes back to the front after Open sent the user to
//! their editor. Each remote's reachability comes from a
//! [`ReachabilityProber`] on its own thread, so a down host reads
//! Unreachable (with SSH's reason) without hiding its configuration or
//! holding up the page.
//!
//! The buttons, rows and menu items ask for a form ([`WorkspacesEvent::Open`]
//! with an [`Intent`]). The window opens the workspace dialogs for the
//! workspace intents (`super::workspace_dialog`); Add machine and a
//! machine's row open the machine form (`super::machine_form`). A reread
//! that finds the pool changed tells the window ([`WorkspacesEvent::Changed`])
//! so its sidebar refreshes too. A dialog that saved shows "Saved" in the
//! header for 2s.
//!
//! Keys: New workspace takes Return or Space; the tables take the keyboard
//! as the table component does (↑↓, Return opens, ⇧F10 opens a row's ⋮,
//! ⌘⌫ asks to remove). Esc hands the keys to the page itself.
//! When a dialog closes, focus returns to the row it was asked for from
//! ([`WorkspacesPage::restore_focus`]), the renamed row after a rename, the
//! next row after a removal, or New workspace.

use std::cell::Cell as StdCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    canvas, deferred, div, prelude::*, px, AnyElement, ClickEvent, Context, Entity, EventEmitter, FocusHandle,
    FontFeatures, KeyDownEvent, MouseDownEvent, Role, ScrollHandle, SharedString, Subscription, Task, Window,
};
use shelbi_app::reachability::{ReachabilityProber, REACHABILITY_BACKOFF_MAX, REACHABILITY_CADENCE};
use shelbi_app::settings::general::SaveStatus;
use shelbi_app::settings::tailscale::POINTER;
use shelbi_app::settings::workspace_form::Outcome;
use shelbi_app::settings::workspaces::{
    kind_label, Intent, Load, MachineRow, MachineStatus, PoolIndex, WorkspaceRow, WorkspacesState,
};
use shelbi_app::source::{ProjectHandle, ProjectLink, ProjectSource};

use super::settings_ui::table::{
    self, action_label, column_widths, pill, Body, Cell, Column, Empty, Failure, Name, Pill, Row, RowAction,
    Table, TableEvent, TableState, NONE, PILLS_GAP, PILL_PAD_X, STATUS_DOT,
};
use super::settings_ui::{self as ui, CalloutTone, SaveIndicator, PAGE_MAX_W};
use crate::assets::icons;
use crate::elements::middle_truncate::{self, middle_truncate};
use crate::elements::placed::placed;
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography, UI_FAMILY};
use crate::theme::Theme;

/// The workspaces table's columns: the machine, the tags and the slot; the
/// workspace takes the rest (at least the table's 200).
const MACHINE_W: f32 = 140.0;
const TAGS_W: f32 = 200.0;
const SLOT_W: f32 = 56.0;
/// The machines table's columns: the directory, the workspace count and
/// the status; the machine takes the rest.
const DIRECTORY_W: f32 = 200.0;
const COUNT_W: f32 = 88.0;
const STATUS_W: f32 = 112.0;
/// A status dot to its label (the table's `Status` cell).
const STATUS_GAP: f32 = 8.0;
/// The ⋮ and ⋯ menus' width and their gap under their button (the table's
/// `MENU_W`, items 28 tall in `Small`).
const MENU_W: f32 = 200.0;
const MENU_GAP: f32 = 4.0;
/// How often the page takes the prober's latest results.
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// The tables' names: their debug selectors are `workspace-row-alpha`,
/// `workspace-edit-alpha`, `machine-row-hub`, `machine-configure-hub`.
const WORKSPACE_TABLE: &str = "workspace";
const MACHINE_TABLE: &str = "machine";

/// The Workspaces section's footnote.
const WORKSPACES_FOOTNOTE: &str = "Tags let workflows route tasks to the right workspace.";
/// The Machines section's description.
const MACHINES_DESCRIPTION: &str = "Remote machines connect over SSH with your SSH config.";
/// What a config that can't be read says, over its error.
const READ_FAILED: &str = "Couldn’t read this project’s workspaces.";

/// What the page tells the settings view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspacesEvent {
    /// Open the form `intent` asks for.
    Open(Intent),
    /// A reread found the pool changed: what the window shows from the
    /// config (its sidebar's workspaces) should follow.
    Changed,
    /// Esc in the rows: the keys go to the page itself.
    Leave,
    /// Show Settings ▸ General, where Tailscale's settings are.
    ShowGeneral,
}

/// The control a dialog was asked for from, for focus to return to.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Origin {
    New,
    /// A workspace's row (its click, its pencil, its ⋮ menu).
    Row(String),
}

/// The page's menus.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Menu {
    /// The header's ⋯.
    Page,
    /// Workspace `name`'s ⋮.
    Row(String),
}

/// The Workspaces page.
pub struct WorkspacesPage {
    /// The page's scroll.
    scroll: ScrollHandle,
    state: WorkspacesState,
    /// The window's project, read through its source.
    source: Arc<dyn ProjectSource>,
    /// The project's display name for the eyebrow, as the settings sidebar
    /// shows it (`None` until read: the ID stands in).
    project_label: Option<String>,
    /// Its link (a remote project's file opens through it).
    link: ProjectLink,
    workspaces: Entity<TableState>,
    machines: Entity<TableState>,
    save: Entity<SaveIndicator>,
    /// The open menu, and where its button last painted.
    menu: Option<Menu>,
    menu_anchor: style::Anchor,
    /// New workspace's focus.
    new_focus: FocusHandle,
    /// What asked for the open dialog.
    origin: Option<Origin>,
    /// Re-read the config on the next draw (the page was shown again).
    reload: bool,
    /// Re-read it when the window is next active (Open sent the user to
    /// their editor).
    reload_on_return: bool,
    /// The workspaces table's width as last painted (its worktree paths are
    /// cut to the name column's room).
    table_w: Rc<StdCell<f32>>,
    /// Whether this computer uses Tailscale.
    tailscale: bool,
    /// The remotes' prober, once the project has one; never under test.
    prober: Option<ReachabilityProber>,
    _poll: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl WorkspacesPage {
    /// Whether the project lives on another machine.
    pub fn is_remote(&self) -> bool {
        !self.source.key().is_local()
    }

    pub fn new(handle: &ProjectHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let workspaces = cx.new(|cx| TableState::new(WORKSPACE_TABLE, cx));
        let machines = cx.new(|cx| TableState::new(MACHINE_TABLE, cx));
        let save = cx.new(SaveIndicator::new);
        let subscriptions = vec![
            cx.observe(&workspaces, |_, _, cx| cx.notify()),
            cx.observe(&machines, |_, _, cx| cx.notify()),
            cx.subscribe_in(&workspaces, window, |this, _, event: &TableEvent, window, cx| {
                this.workspace_event(event, window, cx)
            }),
            cx.subscribe_in(&machines, window, |this, _, event: &TableEvent, _, cx| this.machine_event(event, cx)),
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() && std::mem::take(&mut this.reload_on_return) {
                    this.load(window, cx);
                }
            }),
        ];
        let mut page = WorkspacesPage {
            scroll: ScrollHandle::new(),
            state: WorkspacesState::new(handle.name()),
            source: handle.source.clone(),
            project_label: None,
            link: handle.link.clone(),
            workspaces,
            machines,
            save,
            menu: None,
            menu_anchor: Default::default(),
            new_focus: cx.focus_handle().tab_stop(true),
            origin: None,
            reload: false,
            reload_on_return: false,
            table_w: Rc::new(StdCell::new(PAGE_MAX_W)),
            tailscale: false,
            prober: None,
            _poll: None,
            _subscriptions: subscriptions,
        };
        // A test's page never reads the real `~/.shelbi`.
        if !cfg!(test) {
            page.load(window, cx);
        }
        page
    }

    /// Read the project's pool off the UI thread (again, to pick up an
    /// edit) and show it.
    pub fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.state.project().to_string();
        let source = self.source.clone();
        let read = cx.background_executor().spawn(async move {
            let label = source.config_skeleton().map(|m| m.project_label);
            (source.workspaces_config(), label)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (index, label) = read.await;
            this.update(cx, |this, cx| {
                if label.is_some() {
                    this.project_label = label;
                }
                this.loaded(&project, index, cx)
            })
            .ok();
        })
        .detach();
    }

    /// A read landed.
    fn loaded(&mut self, project: &str, index: Result<PoolIndex, String>, cx: &mut Context<Self>) {
        if self.state.loaded(project, index) {
            cx.emit(WorkspacesEvent::Changed);
        }
        self.follow_targets(cx);
        cx.notify();
    }

    /// Whether this computer uses Tailscale: the machines' section then says
    /// where its settings are, for a project here. Another computer's
    /// project follows that computer's own settings.
    pub fn set_tailscale(&mut self, in_use: bool, cx: &mut Context<Self>) {
        if self.tailscale != in_use {
            self.tailscale = in_use;
            cx.notify();
        }
    }

    /// The page's scroll, which the window's scrolling keys move.
    pub fn scroll(&self) -> &ScrollHandle {
        &self.scroll
    }

    /// Re-read the config when next drawn (the page was shown again). A
    /// test's page reads no disk unless told to.
    pub fn reload_when_drawn(&mut self) {
        self.reload = !cfg!(test);
    }

    /// The page's state.
    pub fn state(&self) -> &WorkspacesState {
        &self.state
    }

    /// The page's state: a test folds probe results into it, and a form
    /// that can't open says why on it.
    pub fn state_mut(&mut self) -> &mut WorkspacesState {
        &mut self.state
    }

    /// A dialog saved the pool: the header says Saved for 2s.
    pub fn note_saved(&mut self, cx: &mut Context<Self>) {
        self.save.update(cx, |s, cx| {
            s.follow(&SaveStatus::Saving, cx);
            s.follow(&SaveStatus::Saved, cx);
        });
    }

    /// Open workspace `name`'s ⋮ menu (`--visual-figma`).
    #[cfg(feature = "visual-check")]
    pub fn offscreen_open_menu(&mut self, name: &str, cx: &mut Context<Self>) {
        self.menu = Some(Menu::Row(name.to_string()));
        cx.notify();
    }

    /// Open the header's ⋯ menu (`--visual-figma`).
    #[cfg(feature = "visual-check")]
    pub fn offscreen_open_page_menu(&mut self, cx: &mut Context<Self>) {
        self.menu = Some(Menu::Page);
        cx.notify();
    }

    /// Show "Saved" in the header (`--visual-figma`).
    #[cfg(feature = "visual-check")]
    pub fn offscreen_saved(&mut self, cx: &mut Context<Self>) {
        self.note_saved(cx);
    }

    /// Probe the project's remotes: start the prober for the first one, and
    /// hand it the current set (a no-op when unchanged).
    fn follow_targets(&mut self, cx: &mut Context<Self>) {
        let targets = self.state.probe_targets();
        if self.prober.is_none() {
            if targets.is_empty() || cfg!(test) {
                return;
            }
            let source = self.source.clone();
            self.prober = Some(ReachabilityProber::spawn(
                REACHABILITY_CADENCE,
                REACHABILITY_BACKOFF_MAX,
                move |_key: &str, host: &str| super::machines::probe(source.as_ref(), host),
            ));
            self._poll = Some(cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                if this.update(cx, |page, cx| page.take_probes(cx)).is_err() {
                    break;
                }
            }));
        }
        if let Some(prober) = &self.prober {
            prober.set_targets(targets);
        }
    }

    /// Fold the prober's latest results in (its poll timer's tick; the
    /// offscreen harness, whose timers don't run, calls it by hand).
    pub(crate) fn take_probes(&mut self, cx: &mut Context<Self>) {
        if let Some(prober) = &self.prober {
            if self.state.set_reachability(prober.snapshot()) {
                cx.notify();
            }
        }
    }

    /// Ask for the form `intent` names, from `origin`.
    fn open(&mut self, intent: Intent, origin: Origin, cx: &mut Context<Self>) {
        self.menu = None;
        self.origin = Some(origin);
        cx.emit(WorkspacesEvent::Open(intent));
        cx.notify();
    }

    /// What the workspaces table reports.
    fn workspace_event(&mut self, event: &TableEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            TableEvent::Open(row) => {
                let name = row.to_string();
                self.open(Intent::EditWorkspace(name.clone()), Origin::Row(name), cx);
            }
            TableEvent::Action { row, action: "edit" } => {
                let name = row.to_string();
                self.open(Intent::EditWorkspace(name.clone()), Origin::Row(name), cx);
            }
            TableEvent::Action { row, action: "more" } | TableEvent::Menu(row) => self.toggle_menu(Menu::Row(row.to_string()), cx),
            TableEvent::Delete(row) => {
                let name = row.to_string();
                self.open(Intent::RemoveWorkspace(name.clone()), Origin::Row(name), cx);
            }
            TableEvent::EmptyAction => self.open(Intent::NewWorkspace, Origin::New, cx),
            TableEvent::Retry => self.retry(window, cx),
            TableEvent::Escape => self.leave(cx),
            _ => {}
        }
    }

    /// What the machines table reports.
    fn machine_event(&mut self, event: &TableEvent, cx: &mut Context<Self>) {
        match event {
            TableEvent::Open(row) | TableEvent::Action { row, action: "configure" } => {
                self.open(Intent::ConfigureMachine(row.to_string()), Origin::New, cx)
            }
            TableEvent::Escape => self.leave(cx),
            _ => {}
        }
    }

    /// A dialog closed (`done`: what it did): give the keyboard back to the
    /// row (or button) that asked for it. After a rename that's the renamed
    /// row; after a removal, the next row (else the previous one, else New
    /// workspace). A change shows "Saved" in the header.
    pub fn restore_focus(&mut self, done: Option<&Outcome>, window: &mut Window, cx: &mut Context<Self>) {
        let origin = self.origin.take();
        let rows: Vec<String> = self
            .state
            .index()
            .map(|i| i.workspaces.iter().map(|w| w.name.clone()).collect())
            .unwrap_or_default();
        let row = match (done, origin) {
            (Some(Outcome::Removed(removed)), _) => {
                let at = rows.iter().position(|n| *n == removed.name);
                at.and_then(|at| rows.get(at + 1).or(at.checked_sub(1).and_then(|p| rows.get(p)))).cloned()
            }
            (_, Some(Origin::Row(name))) => Some(done.and_then(Outcome::workspace).map(str::to_string).unwrap_or(name)),
            (_, Some(Origin::New) | None) => None,
        };
        match row {
            Some(name) => self.workspaces.update(cx, |t, cx| {
                t.select(Some(name.into()), cx);
                t.focus(window, cx);
            }),
            None => window.focus(&self.new_focus, cx),
        }
        if done.is_some() {
            self.note_saved(cx);
        }
        if let Some(warnings) = done.map(Outcome::warnings).filter(|w| !w.is_empty()) {
            self.state.set_notice(Some(warnings.join(" ")));
        }
        cx.notify();
    }

    /// What holds the keyboard on the page (a test asks where focus went):
    /// `new`, or `row <name>` / `machine <name>` for a table's row.
    #[cfg(test)]
    pub fn focused(&self, window: &Window, cx: &gpui::App) -> Option<String> {
        if self.new_focus.is_focused(window) {
            return Some("new".into());
        }
        for (table, prefix) in [(&self.workspaces, "row"), (&self.machines, "machine")] {
            let t = table.read(cx);
            if t.focus_handle().is_focused(window) {
                return t.selected().map(|row| format!("{prefix} {row}"));
            }
        }
        None
    }

    fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.retry();
        self.load(window, cx);
        cx.notify();
    }

    fn toggle_menu(&mut self, menu: Menu, cx: &mut Context<Self>) {
        self.menu = if self.menu.as_ref() == Some(&menu) { None } else { Some(menu) };
        cx.notify();
    }

    /// Esc: the control gives up the keys, to the page.
    fn leave(&mut self, cx: &mut Context<Self>) {
        self.menu = None;
        cx.emit(WorkspacesEvent::Leave);
        cx.notify();
    }

    /// The file the pool is declared in, once read.
    fn pool_file(&self) -> Option<PathBuf> {
        self.state.index().and_then(|i| i.file.clone())
    }

    /// Open the pool's file in the user's editor (the ⋯ menu): this Mac's
    /// editor for a local project, the far hub's for a remote one. The
    /// page reads it again when the window comes back to the front.
    fn open_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let Some(path) = self.pool_file() else {
            return;
        };
        self.reload_on_return = true;
        let file = file_label(&path);
        if self.link.is_remote() {
            let far = shelbi_app::far::FarFile::path(path.to_string_lossy());
            super::far_editor::open_from(&self.link, far, file, cx, |this: &mut Self, e, cx| {
                this.state.set_error(e);
                cx.notify();
            });
            cx.notify();
            return;
        }
        let open = cx.background_executor().spawn(async move {
            super::external_edit::open_file(&path).map_err(|e| format!("Couldn’t open {file}: {e}"))
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Err(e) = open.await {
                this.update(cx, |this, cx| {
                    this.state.set_error(e);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
        cx.notify();
    }
}

impl EventEmitter<WorkspacesEvent> for WorkspacesPage {}

/// A file's name ("my-project.yaml", "local.yaml").
fn file_label(path: &Path) -> String {
    path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Return or Space, unmodified: a focused button's press.
fn is_press(e: &KeyDownEvent) -> bool {
    let k = &e.keystroke;
    !k.modifiers.modified() && matches!(k.key.as_str(), "enter" | "space")
}

/// `text` shaped in `ty`, for fitting a cell, as the table measures it
/// (one line).
fn text_width(text: &str, ty: Type, window: &Window) -> f32 {
    table::text_width(text, ty, UI_FAMILY, window)
}

/// The workspaces table's columns.
fn workspace_columns() -> Vec<Column> {
    vec![
        Column::name("workspace", "Workspace").sortable(),
        Column::fixed("machine", "Machine", MACHINE_W).sortable(),
        Column::fixed("tags", "Tags", TAGS_W),
        Column::fixed("slot", "Slot", SLOT_W).right().sortable(),
    ]
}

/// The machines table's columns.
fn machine_columns() -> Vec<Column> {
    vec![
        Column::name("machine", "Machine").sortable(),
        Column::fixed("directory", "Directory", DIRECTORY_W),
        Column::fixed("workspaces", "Workspaces", COUNT_W).right().sortable(),
        Column::fixed("status", "Status", STATUS_W).sortable(),
    ]
}

/// A workspace's tags as pills: its own neutral, a machine's inherited ones
/// outlined with "From {machine}" as their tooltip; as many as fit
/// [`TAGS_W`], then a `+N` pill listing the rest. No tags read "None".
fn tags_cell(w: &WorkspaceRow, window: &Window, theme: &Theme) -> Cell {
    let name = &w.name;
    let text = w.tags.iter().map(|t| t.name.clone()).collect::<Vec<_>>().join(", ");
    let selector = format!("workspace-tags-{name}");
    let cell = div()
        .debug_selector(move || selector)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(PILLS_GAP))
        .min_w_0()
        .overflow_hidden();
    if w.tags.is_empty() {
        let element = cell.child(div().type_style(Type::Base).text_color(theme.muted).child(NONE)).into_any_element();
        return Cell::Element { element, text: NONE.into() };
    }
    let pill_w = |label: &str| text_width(label, Type::XSmallMedium, window) + 2.0 * PILL_PAD_X;
    let widths: Vec<f32> = w.tags.iter().map(|t| pill_w(&t.name)).collect();
    let fit = shelbi_app::settings::table::fit_count(&widths, PILLS_GAP, TAGS_W, |n| pill_w(&format!("+{n}")));
    let rest: Vec<String> = w.tags[fit..].iter().map(|t| t.name.clone()).collect();
    let pills = w.tags[..fit].iter().map(|t| {
        let id = SharedString::from(format!("workspace-tag-{name}-{}", t.name));
        let selector = id.clone();
        let p = pill(&Pill::neutral(t.name.clone()), theme);
        let tag = div().id(id).debug_selector(move || selector.to_string()).flex_none();
        if t.inherited {
            // Outlined: the edge in place of the fill, the label where a
            // filled pill's sits.
            tag.child(p.bg(theme.background.opacity(0.0)).border_1().border_color(theme.divider).px(px(PILL_PAD_X - 1.0)))
                .tooltip(style::tooltip(format!("From {}", w.machine)))
        } else {
            tag.child(p)
        }
    });
    let more = (!rest.is_empty()).then(|| {
        let id = SharedString::from(format!("workspace-tags-more-{name}"));
        div()
            .id(id)
            .flex_none()
            .child(pill(&Pill::neutral(format!("+{}", rest.len())), theme))
            .tooltip(style::tooltip(rest.join(", ")))
    });
    Cell::Element { element: cell.children(pills).children(more).into_any_element(), text: text.into() }
}

/// A workspace's slot, right-aligned in tabular figures, its tooltip
/// saying whether it's set or automatic.
fn slot_cell(w: &WorkspaceRow, theme: &Theme) -> Cell {
    let id = SharedString::from(format!("workspace-slot-{}", w.name));
    let selector = id.clone();
    let help = if w.slot_explicit { "Set for this workspace" } else { "Automatic" };
    let element = div()
        .id(id)
        .debug_selector(move || selector.to_string())
        .type_style(Type::Base)
        .font_features(FontFeatures(Arc::new(vec![("tnum".into(), 1)])))
        .text_color(theme.foreground)
        .tooltip(style::tooltip(help))
        .child(w.slot.to_string())
        .into_any_element();
    Cell::Element { element, text: format!("{:010}", w.slot).into() }
}

/// A machine's root project directory, cut in its middle to the column,
/// the whole path as its tooltip.
fn directory_cell(m: &MachineRow, theme: &Theme) -> Cell {
    let id = SharedString::from(format!("machine-dir-{}", m.name));
    let selector = id.clone();
    let element = div()
        .id(id)
        .debug_selector(move || selector.to_string())
        .w_full()
        .min_w_0()
        .type_style(Type::Small)
        .text_color(theme.foreground)
        .tooltip(style::tooltip(m.work_dir.clone()))
        .child(middle_truncate(m.work_dir.clone()))
        .into_any_element();
    Cell::Element { element, text: m.work_dir.clone().into() }
}

/// A machine's status: its dot and label (the tooltip saying what the
/// status does and doesn't mean), and SSH's reason under Unreachable.
fn status_cell(m: &MachineRow, status: &MachineStatus, theme: &Theme) -> Cell {
    let name = &m.name;
    // The table's `Status` tones: ok, checking, failed.
    let dot = match status {
        MachineStatus::Local | MachineStatus::Reachable => theme.icon_green,
        MachineStatus::Checking => theme.warning,
        MachineStatus::Unreachable(_) | MachineStatus::Offline(_) => theme.error,
    };
    let id = SharedString::from(format!("machine-status-{name}"));
    let selector = id.clone();
    let label = div()
        .id(id)
        .debug_selector(move || selector.to_string())
        .flex()
        .flex_row()
        .items_center()
        .gap(px(STATUS_GAP))
        .min_w_0()
        .tooltip(style::tooltip(status.help()))
        .child(div().flex_none().size(px(STATUS_DOT)).rounded_full().bg(dot))
        .child(div().min_w_0().truncate().type_style(Type::Small).text_color(theme.foreground).child(status.label()));
    // Under it: SSH's own error, or when an offline machine was last seen.
    let under = match status {
        MachineStatus::Unreachable(e) => Some((format!("machine-error-{name}"), theme.error, e.clone())),
        status => status
            .offline_detail(chrono::Utc::now())
            .map(|detail| (format!("machine-last-seen-{name}"), theme.muted, detail)),
    };
    let reason = under.map(|(id, color, text)| {
        let id = SharedString::from(id);
        let selector = id.clone();
        div()
            .id(id)
            .debug_selector(move || selector.to_string())
            .min_w_0()
            .truncate()
            .type_style(Type::Small)
            .text_color(color)
            .tooltip(style::tooltip(text.clone()))
            .child(text)
    });
    let element = div().flex().flex_col().min_w_0().child(label).children(reason).into_any_element();
    Cell::Element { element, text: status.label().into() }
}

impl WorkspacesPage {
    /// The workspace table's rows, in config order.
    fn workspace_rows(&self, index: &PoolIndex, window: &Window, theme: &Theme) -> Vec<Row> {
        // The worktree is cut in its middle to the name column's room.
        let columns = workspace_columns();
        let refs: Vec<&Column> = columns.iter().collect();
        let name_w = column_widths(&refs, self.table_w.get(), false, true).first().copied().unwrap_or(0.0);
        let open = match &self.menu {
            Some(Menu::Row(name)) => Some(name.as_str()),
            _ => None,
        };
        index
            .workspaces
            .iter()
            .map(|w| {
                let path = middle_truncate::fit(&w.path, name_w, |s| text_width(s, Type::Small, window));
                let menu_open = open == Some(w.name.as_str());
                let more = RowAction::new("more", icons::ELLIPSIS_VERTICAL_BUTTON, "More", action_label("More actions for", &w.name))
                    .open(menu_open);
                let more = if menu_open { more.anchor(&self.menu_anchor) } else { more };
                Row::new(
                    w.name.clone(),
                    vec![
                        Cell::Name(Name::new(w.name.clone()).secondary(path)),
                        Cell::text_over(w.machine.clone(), kind_label(w.machine_kind)),
                        tags_cell(w, window, theme),
                        slot_cell(w, theme),
                    ],
                )
                .actions(vec![
                    RowAction::new("edit", icons::PENCIL_BUTTON, "Edit workspace", action_label("Edit", &w.name)),
                    more,
                ])
                .deletes(true)
                .menu(true)
            })
            .collect()
    }

    /// The machine table's rows, in config order.
    fn machine_rows(&self, index: &PoolIndex, theme: &Theme) -> Vec<Row> {
        index
            .machines
            .iter()
            .map(|m| {
                let name = match &m.host {
                    Some(host) => Name::new(m.name.clone()).secondary(host.clone()),
                    None => Name::new(m.name.clone()),
                };
                let status = self.state.status(m);
                Row::new(
                    m.name.clone(),
                    vec![
                        Cell::Name(name),
                        directory_cell(m, theme),
                        Cell::Number(m.workspaces as i64),
                        status_cell(m, &status, theme),
                    ],
                )
                .actions(vec![RowAction::new(
                    "configure",
                    icons::PENCIL_BUTTON,
                    "Configure machine",
                    action_label("Configure", &m.name),
                )])
            })
            .collect()
    }

    fn render_workspaces(&mut self, theme: &Theme, window: &Window) -> AnyElement {
        let body = match self.state.load() {
            Load::Loading => Body::Loading,
            Load::Failed(e) => Body::Failed(Failure { message: READ_FAILED.into(), detail: e.clone().into() }),
            Load::Loaded(index) if index.workspaces.is_empty() => Body::Empty(Empty {
                icon: icons::FOLDER,
                title: "No workspaces yet".into(),
                hint: "Workspaces give each agent its own worktree.".into(),
                action: Some((icons::PLUS, "New workspace".into())),
            }),
            Load::Loaded(_) => Body::Rows,
        };
        let rows = self.state.index().map(|i| self.workspace_rows(i, window, theme)).unwrap_or_default();
        let loading = matches!(body, Body::Loading);
        let table = Table::new(&self.workspaces, workspace_columns()).rows(rows).body(body);
        // The table's width, for cutting the worktree paths to its name
        // column.
        let probe = {
            let width = self.table_w.clone();
            canvas(
                move |bounds, _, _| f32::from(bounds.size.width),
                move |_, w, window, cx| {
                    if (width.replace(w) - w).abs() > 0.5 {
                        window.defer(cx, |window, _| window.refresh());
                    }
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        };
        let frame = div()
            .relative()
            .w_full()
            .child(probe)
            .child(table)
            .when(loading, |d| d.child(div().absolute().size_0().debug_selector(|| "workspaces-loading".into())));
        ui::section("workspaces-section", theme)
            .child(frame)
            .footnote(WORKSPACES_FOOTNOTE)
            .into_any_element()
    }

    fn render_machines(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let add = style::small_icon_button("machines-add", icons::PLUS, "Add machine", ButtonKind::Secondary, false, theme)
            .role(Role::Button)
            .aria_label("Add machine")
            .on_click(cx.listener(|this, _, _, cx| this.open(Intent::AddMachine, Origin::New, cx)));
        let (rows, body) = match self.state.index() {
            Some(index) => (self.machine_rows(index, theme), Body::Rows),
            None => (Vec::new(), Body::Loading),
        };
        let section = ui::section("machines-heading", theme)
            .title("Machines")
            .description(MACHINES_DESCRIPTION)
            .action(add)
            .child(Table::new(&self.machines, machine_columns()).rows(rows).body(body));
        if !self.tailscale || self.is_remote() {
            return section.into_any_element();
        }
        let pointer = div()
            .id("machines-tailscale-link")
            .debug_selector(|| "machines-tailscale-link".into())
            .role(Role::Link)
            .aria_label(POINTER)
            .type_style(Type::Small)
            .text_color(theme.link)
            .cursor_pointer()
            .hover(|s| s.underline())
            .child(POINTER)
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(WorkspacesEvent::ShowGeneral)));
        section.footnote_element(div().flex().flex_row().child(pointer)).into_any_element()
    }

    /// The open menu: a workspace's ⋮ (Remove workspace…) or the header's ⋯
    /// (Open the pool's file).
    fn render_menu(&self, menu: &Menu, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let opaque = theme.opaque();
        let (id, item): (&'static str, AnyElement) = match menu {
            Menu::Row(name) => {
                let name = name.clone();
                let item = style::select_row(SharedString::from(format!("workspace-menu-remove-{name}")), false, &opaque)
                    .role(Role::MenuItem)
                    .aria_label("Remove workspace…")
                    .text_color(opaque.error)
                    .child("Remove workspace…")
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.open(Intent::RemoveWorkspace(name.clone()), Origin::Row(name.clone()), cx);
                    }))
                    .into_any_element();
                ("workspace-menu", item)
            }
            Menu::Page => {
                let label = format!("Open {}", self.pool_file().as_deref().map(file_label).unwrap_or_default());
                let item = style::select_row("workspaces-menu-open", false, &opaque)
                    .role(Role::MenuItem)
                    .aria_label(label.clone())
                    .child(label)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_file(window, cx);
                    }))
                    .into_any_element();
                ("workspaces-menu", item)
            }
        };
        let panel = style::popover(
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
        .child(item);
        // A press outside the menu, its button included, closes it.
        let menu = placed(&self.menu_anchor, panel)
            .gap(MENU_GAP)
            .align_right()
            .on_dismiss(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.menu = None;
                cx.notify();
            }));
        deferred(menu).with_priority(1).into_any_element()
    }

    /// The callouts under the header: a reread that failed (its rows stay),
    /// another error (a vanished machine, a file that wouldn't open), and
    /// what a dialog's change warned about.
    fn callouts(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = Vec::new();
        if let Some(e) = self.state.error() {
            let callout = match self.state.reread_error() {
                Some(detail) => {
                    let retry = style::button("workspaces-error-retry", "Retry", ButtonKind::Secondary, ButtonSize::Small, false, theme)
                        .on_click(cx.listener(|this, _, window, cx| this.retry(window, cx)));
                    ui::callout("workspaces-error", CalloutTone::Error, READ_FAILED, theme)
                        .detail(detail.to_string())
                        .action(retry)
                }
                None => ui::callout("workspaces-error", CalloutTone::Error, e.to_string(), theme),
            };
            out.push(callout.into_any_element());
        }
        if let Some(n) = self.state.notice() {
            out.push(ui::callout("workspaces-notice", CalloutTone::Warning, n.to_string(), theme).into_any_element());
        }
        out
    }
}

impl Render for WorkspacesPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        if std::mem::take(&mut self.reload) {
            self.load(window, cx);
        }
        let new_focused = self.new_focus.is_focused(window);
        let new_workspace =
            style::small_icon_button("workspaces-new", icons::PLUS, "New workspace", ButtonKind::Secondary, new_focused, &theme)
                .role(Role::Button)
                .aria_label("New workspace")
                .track_focus(&self.new_focus)
                .on_key_down(cx.listener(|this, e: &KeyDownEvent, _, cx| {
                    let k = &e.keystroke;
                    if !k.modifiers.modified() && k.key == "escape" {
                        cx.stop_propagation();
                        this.leave(cx);
                    } else if is_press(e) {
                        cx.stop_propagation();
                        this.open(Intent::NewWorkspace, Origin::New, cx);
                    }
                }))
                .on_click(cx.listener(|this, _, _, cx| this.open(Intent::NewWorkspace, Origin::New, cx)));
        let page_menu_open = self.menu == Some(Menu::Page);
        let menu_button = self.pool_file().map(|_| {
            ui::menu_button("workspaces-menu-button", page_menu_open, &theme)
                .when(page_menu_open, |d| d.child(style::anchor_probe(&self.menu_anchor)))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_menu(Menu::Page, cx)))
        });
        let host = self.source.key().host().map(str::to_string);
        let eyebrow = ui::eyebrow(self.project_label.as_deref().unwrap_or(self.state.project()), host.as_deref());
        let menu = self.menu.clone().map(|m| self.render_menu(&m, &theme, cx));
        let workspaces = self.render_workspaces(&theme, window);
        // The machines go with the config: a file that can't be read has
        // none to show (its callout says why).
        let machines = (!matches!(self.state.load(), Load::Failed(_))).then(|| self.render_machines(&theme, cx));
        let callouts = self.callouts(&theme, cx);
        let mut page = ui::page("settings-workspaces", eyebrow, "Workspaces", &theme)
            .track_scroll(&self.scroll)
            .action(new_workspace)
            .save_indicator(self.save.clone());
        if let Some(button) = menu_button {
            page = page.menu(button);
        }
        for callout in callouts {
            page = page.callout(callout);
        }
        div()
            .size_full()
            .debug_selector(|| "workspaces-heading".into())
            .child(page.child(workspaces).children(machines))
            .children(menu)
    }
}
