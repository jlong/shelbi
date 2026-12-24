//! The Workspace view (`dt-workspace-view`): a dev workspace's agent session
//! (`<project>/ws/<name>`) in the terminal element, with the user's own shell
//! beside it on demand, and the workspace panel in the sidebar's column
//! (`dt-workspace-sidebar`).
//!
//! It follows the TUI's workspace interface (`crates/shelbi-tui/src/shell/workspace.rs`,
//! `workspace_panel.rs`) and its idle-workspace open (`rt-tui-idle-workspace-open`):
//!
//! - **The panel** takes the navigation sidebar's column while the workspace
//!   works a task, as the review panel does: the view renders as the panel, at
//!   whatever width the window's column gives it, and the window puts
//!   [`WorkspaceView::render_main`] (the terminals) in the main area beside
//!   it, with the sidebar's titlebar and footer around the panel. It is the
//!   Navigation component's State=Workspace (`dt-figma-task-panels`, the
//!   pieces in [`super::task_panel`]): the back button and the task's
//!   column (IN PROGRESS); the title and the description clamped to five
//!   lines, More opening the task detail over the screen (the window
//!   draws it, `dt-more-opens-detail`); the worktree with Open (reveal it in
//!   Finder); then the views, numbered ⌃1 to ⌃N: the agent, View Diff, Edit
//!   in <editor>, and the Shell toggle. Its rows, selection and keys are the
//!   shared [`WorkspacePanelState`] (the TUI's panel navigates by the same
//!   functions).
//! - **An idle workspace** (no task) leaves the navigation sidebar where it
//!   is (Figma "Workspace idle", 2174:851): the main area shows its page, a
//!   toolbar with the state and name, where it lives and a Shell button, a
//!   divider, then the agent pane (the idle placeholder until a dispatch
//!   starts a session). When a task arrives the panel pushes in; when it
//!   ends the panel leaves (its reduced, task-less rows show while it goes).
//! - **The agent.** Selecting a workspace attaches its agent session. An idle
//!   workspace (no session) shows the TUI's idle placeholder and re-attaches
//!   as soon as the sidebar row changes (a dispatch started a session), as the
//!   TUI retries the shown workspace on a change. Nothing is launched by
//!   selecting it: the daemon dispatches agents.
//! - **The view switch**: the agent, View Diff, Edit in <editor>. Diff and
//!   editor are the daemon's `<project>/ws/<name>/{diff,editor}` content
//!   sessions, ensured through `WorkspaceSessionOp::Ensure` and only attached
//!   here; Close (the × on the active one) ends them, and `q` (the TUI's
//!   Close) ends them and goes back. They run on the workspace's machine,
//!   local or remote, as in the TUI.
//! - **Shelbi's own diff.** With `diff_tool: builtin` (the default), View Diff
//!   is a [`DiffView`] of the workspace's live changes in the left pane, not a
//!   daemon session, on any machine. It re-reads while it's up and rests while
//!   it isn't.
//! - **The user shell.** The Shell row opens a second terminal beside the
//!   agent, split with a draggable divider ([`super::workspace_layout`]),
//!   attached to the workspace's user shell (`<project>/ws/<name>/shell`, a
//!   login shell in the worktree on the workspace's machine) that the daemon
//!   starts (`WorkspaceSessionOp::EnsureShell`). Toggling it off, leaving the
//!   view, or exiting the shell closes it.
//! - **Remote workspaces** have full parity: every session (agent, diff,
//!   editor, shell) runs on that machine and attaches through its relay
//!   (`shelbi_orchestrator::session_connect`), the panel names the machine,
//!   and a dropped SSH connection reconnects ([`super::session_view`]). The
//!   worktree row copies the remote `host:path` rather than revealing it.
//! - **Back** (the back button, Esc) asks the window to return to the view
//!   the workspace was opened over, leaving its sessions as they are.
//! - **Restart states** are the shared session view's (the Chat view's).
//! - **Drop to paste.** Files dropped on either terminal paste their paths.
//!
//! While the window's column push runs, the window holds the agent pane's
//! attach ([`WorkspaceView::hold_content`], `dt-instant-panel-push`): the
//! panel draws at once, and the session's connect, replay and first layout
//! land after the push has settled.

use shelbi_app::source::ProjectHandle;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui::{
    div, prelude::*, px, AnyElement, AnyWindowHandle, Bounds, ClipboardItem, Context, Entity,
    EventEmitter, FocusHandle, Focusable, Pixels, SharedString, Subscription, Window,
};
use shelbi_app::diff::{DiffTarget, TargetKind};
use shelbi_app::session::{SessionRef, WorkspaceContentRelauncher};
use shelbi_app::toast::Toast;
use shelbi_app::view::{WorkspaceBadge, WorkspaceDetailsInfo, WorkspaceHeader, WorkspaceRow};
use shelbi_app::workspace_panel::{WorkspacePanelState, WsEffect, WsPanelShape, WsRow};
use shelbi_app::{ReviewRole, WorkspaceSessionOp};
use shelbi_core::{Column, StatusCategory};

use super::diff_view::{DiffDeps, DiffView, DiffViewEvent, FilePlace};
use super::session_view::{OnDeath, SessionDeps, SessionView, SessionViewEvent, MAIN_AREA_SURFACE};
use super::sidebar;
use super::task_panel;
use super::workspace_layout::{render_split, ShellSplit};
use crate::assets::{heroicon, icons, Icon};
use crate::keys::chord_from_keystroke;
use crate::refresh::SessionSink;
use crate::theme::motion::{self, SharedTrack, SlideTrack};
use crate::theme::style::{self, IconButtonSize, Type, Typography, ROW_RADIUS};
use crate::theme::Theme;

/// Which content the left pane shows: the panel's view switch (the TUI's
/// `WsView`).
pub use shelbi_app::workspace_panel::WsSwitch as ContentView;

/// Where keyboard focus sits inside the view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WsFocus {
    Panel,
    Content,
}

/// The blocking work the view hands the background executor: reading a
/// workspace's details, asking the daemon for its sessions, revealing its
/// folder. Injectable so the view is tested without a daemon.
pub trait WorkspaceOps: Send + Sync {
    /// The workspace's task, branch and worktree.
    fn details(&self, project: &str, workspace: &str) -> Result<WorkspaceDetailsInfo, String>;
    /// Ask the daemon to start or stop one of the workspace's sessions.
    fn session_op(&self, project: &str, workspace: &str, op: WorkspaceSessionOp) -> Result<(), String>;
    /// Show `path` in Finder.
    fn reveal(&self, path: &str) -> Result<(), String>;
    /// Open the workspace's worktree (the editor) or its diff in the app the
    /// settings chose for `role`. Hands back the status line.
    fn open_in_app(&self, _project: &str, _workspace: &str, _role: ReviewRole) -> Result<String, String> {
        Err("apps can't be opened here".into())
    }
    /// Open `url` (the task's pull request) in the browser.
    fn open_url(&self, _url: &str) -> Result<(), String> {
        Err("links can't be opened here".into())
    }
}

/// The real thing: the details read through the window's project source,
/// the daemon's session ops through its link, and `open`. Answers for the
/// window's project only (the `project` its methods are handed).
pub struct LiveOps {
    project: ProjectHandle,
}

impl WorkspaceOps for LiveOps {
    fn details(&self, project: &str, workspace: &str) -> Result<WorkspaceDetailsInfo, String> {
        debug_assert_eq!(project, self.project.name());
        let d = self.project.source.workspace_details(workspace)?;
        let pr = d.task.as_ref().and_then(|t| shelbi_app::board::task_pr(&t.task));
        Ok(WorkspaceDetailsInfo {
            task: d.task.as_ref().map(|t| (t.task.id.clone(), t.task.title.clone())),
            body: d.task.map(|t| t.body).unwrap_or_default(),
            branch: d.branch,
            worktree: d.worktree,
            remote_address: d.remote_address,
            editor_name: d.editor_name,
            apps: d.apps,
            pr,
        })
    }

    fn open_url(&self, url: &str) -> Result<(), String> {
        super::review::run_open(url)
    }

    fn open_in_app(&self, project: &str, workspace: &str, role: ReviewRole) -> Result<String, String> {
        if let Some(host) = self.project.key().host() {
            return Err(shelbi_app::remote_window::local_open_unavailable(host));
        }
        shelbi_orchestrator::workspace_session::open_in_app(project, workspace, role.into()).map_err(|e| e.to_string())
    }

    fn session_op(&self, project: &str, workspace: &str, op: WorkspaceSessionOp) -> Result<(), String> {
        debug_assert_eq!(project, self.project.name());
        self.project
            .link
            .workspace_session(workspace, op, &mut |_, _| {})
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn reveal(&self, path: &str) -> Result<(), String> {
        if let Some(host) = self.project.key().host() {
            return Err(shelbi_app::remote_window::local_open_unavailable(host));
        }
        super::review::run_open(path)
    }
}

/// What the view needs from the outside world.
#[derive(Clone)]
pub struct WorkspaceDeps {
    pub ops: Arc<dyn WorkspaceOps>,
    /// Builds the deps of each of the view's two session panes.
    pub sessions: Rc<dyn Fn() -> SessionDeps>,
    /// Opens Shelbi's own diff view.
    pub diff: DiffDeps,
}

impl WorkspaceDeps {
    /// The real daemon and sessions for `project`: agents re-open through the
    /// daemon's relaunch markers, content sessions and the shell are
    /// re-ensured.
    pub fn live(project: &ProjectHandle) -> Self {
        let handle = project.clone();
        Self {
            ops: Arc::new(LiveOps {
                project: project.clone(),
            }),
            sessions: Rc::new(move || {
                SessionDeps::live_with(
                    &handle.link,
                    Arc::new(WorkspaceContentRelauncher {
                        project: handle.name().to_string(),
                        link: Some(handle.link.clone()),
                    }),
                )
            }),
            diff: DiffDeps::live(project),
        }
    }
}

/// What the view tells its window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceEvent {
    /// One of its terminals took keyboard focus: the window's focus model
    /// moves to the main area.
    Focused,
    /// Back (the back button, Esc, or `q` after closing the content): return
    /// to the view the workspace was opened over.
    Back,
    /// More: open this task's detail over the screen.
    OpenTask(String),
    /// Put this toast up over the main area (`Launching Zed…`), or take the
    /// one showing down (`None`: a terminal editor takes the main area).
    Toast(Option<Toast>),
    /// The header row's Toggle sidebar.
    ToggleSidebar,
}

/// The Workspace view for one project window. It shows one workspace at a
/// time; selecting another retargets it.
pub struct WorkspaceView {
    /// The view switches, measured for the current one's sliding chip.
    switch_track: SharedTrack,
    project: String,
    ops: Arc<dyn WorkspaceOps>,
    /// The workspace shown (kept while hidden, so showing it again re-attaches).
    workspace: Option<String>,
    shown: bool,
    /// Its sidebar row: the live state and current task.
    row: Option<WorkspaceRow>,
    details: Option<WorkspaceDetailsInfo>,
    details_pending: bool,
    /// The panel's rows, selection and active view switch entry.
    panel: WorkspacePanelState,
    focus: WsFocus,
    /// The left pane: the agent, or its diff or editor.
    content: Entity<SessionView>,
    /// Shelbi's own diff, once View Diff was shown on this task. It keeps its
    /// place while the agent is up, its reads resting.
    diff: Option<(Entity<DiffView>, Subscription)>,
    diff_deps: DiffDeps,
    /// The keyboard moves to the left pane at the next frame: a view switch
    /// swapped what it's in.
    refocus: bool,
    /// A click asked for the content (the workspace's sidebar row, a panel
    /// view): the next frame hands it the keys
    /// ([`Self::land_wanted_content`]), unless they've left the view since.
    content_wanted: bool,
    /// The user shell beside it.
    shell: Entity<SessionView>,
    shell_open: bool,
    /// The daemon is starting the shell (the pane shows "Starting a shell…").
    shell_starting: bool,
    /// The agent | shell split, and its divider's drag.
    split: ShellSplit,
    /// A failure or note at the foot of the panel (the TUI panel's status
    /// line).
    status_line: Option<String>,
    /// Bumped whenever the shown workspace changes; a background result for
    /// an older one is dropped.
    generation: u64,
    /// The window's push is running: the left pane waits to attach.
    hold: bool,
    /// The attach that waited for the push.
    held: Option<SessionRef>,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<WorkspaceEvent> for WorkspaceView {}

impl WorkspaceView {
    pub fn new(
        project: &str,
        window: AnyWindowHandle,
        deps: WorkspaceDeps,
        sink: Option<SessionSink>,
        cx: &mut Context<Self>,
    ) -> Self {
        let make = deps.sessions.clone();
        // Both panes sit on the orchestrator's surface: the main area shows
        // one terminal background whichever view is in it.
        let content = cx.new(|cx| {
            let mut v = SessionView::new(
                project,
                SessionRef::Workspace(String::new()),
                "",
                window,
                make(),
                sink.clone(),
                cx,
            );
            v.set_surface(MAIN_AREA_SURFACE);
            v
        });
        let shell = cx.new(|cx| {
            let mut v = SessionView::new(project, SessionRef::workspace_shell(""), "", window, make(), None, cx);
            v.set_on_death(OnDeath::Close);
            v.set_surface(MAIN_AREA_SURFACE);
            v
        });
        let subscriptions = vec![
            cx.subscribe(&content, |this, _, ev: &SessionViewEvent, cx| {
                if *ev == SessionViewEvent::Focused {
                    this.focus = WsFocus::Content;
                    cx.emit(WorkspaceEvent::Focused);
                }
            }),
            cx.subscribe(&shell, |this, _, ev: &SessionViewEvent, cx| match ev {
                SessionViewEvent::Focused => {
                    this.focus = WsFocus::Content;
                    cx.emit(WorkspaceEvent::Focused);
                }
                // The user exited the shell: close the split.
                SessionViewEvent::Ended => {
                    this.shell_open = false;
                    this.shell_starting = false;
                    cx.notify();
                }
                // Only a split pane's view reports these (`OnDeath::Pane`), and a
                // bell isn't the shell's to show.
                SessionViewEvent::PaneEnded(_) | SessionViewEvent::PaneFailed(_) | SessionViewEvent::Bell => {}
            }),
        ];
        Self {
            project: project.to_string(),
            ops: deps.ops,
            workspace: None,
            switch_track: SlideTrack::shared(),
            shown: false,
            row: None,
            details: None,
            details_pending: false,
            panel: WorkspacePanelState::new(&WsPanelShape::for_workspace(false, false, true)),
            focus: WsFocus::Panel,
            content,
            diff: None,
            diff_deps: deps.diff,
            refocus: false,
            content_wanted: false,
            shell,
            shell_open: false,
            shell_starting: false,
            split: ShellSplit::default(),
            status_line: None,
            generation: 0,
            hold: false,
            held: None,
            focus_handle: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    /// The workspace shown (or last shown).
    pub fn workspace(&self) -> Option<&str> {
        self.workspace.as_deref()
    }

    pub fn is_shown(&self) -> bool {
        self.shown
    }

    /// Show `workspace`, whose sidebar row is `row`. Selecting the one already
    /// shown re-selects its pane (re-opening a dead one, as in the TUI).
    pub fn show(&mut self, workspace: &str, row: Option<WorkspaceRow>, cx: &mut Context<Self>) {
        if self.workspace.as_deref() != Some(workspace) {
            self.close_panes(cx);
            self.diff = None;
            self.generation += 1;
            self.workspace = Some(workspace.to_string());
            self.details = None;
            self.details_pending = false;
            self.status_line = None;
            self.row = None;
            self.panel = WorkspacePanelState::new(&WsPanelShape::for_workspace(false, false, true));
            self.focus = WsFocus::Panel;
        }
        self.panel.set_active(ContentView::Agent);
        self.shown = true;
        self.set_row(row, cx);
        let target = self.agent_target();
        self.attach(target, cx);
        cx.notify();
    }

    /// Hold the left pane's attach until [`Self::release_content`] (the
    /// window, while its push runs), or stop holding (attaching what waited).
    pub fn hold_content(&mut self, hold: bool, cx: &mut Context<Self>) {
        if hold {
            self.hold = true;
        } else {
            self.release_content(cx);
        }
    }

    /// The push has settled: attach the pane that waited for it.
    pub fn release_content(&mut self, cx: &mut Context<Self>) {
        self.hold = false;
        if let Some(target) = self.held.take() {
            if self.shown {
                self.attach(target, cx);
            }
        }
    }

    /// An attach is waiting for the push to settle.
    pub fn is_holding(&self) -> bool {
        self.hold
    }

    /// Point the left pane at `target`, or keep it for after the push.
    fn attach(&mut self, target: SessionRef, cx: &mut Context<Self>) {
        if self.hold {
            self.held = Some(target);
            return;
        }
        self.content.update(cx, |c, cx| c.show_target(target, cx));
    }

    /// Hide the view: detach the panes and close the user shell.
    pub fn hide(&mut self, cx: &mut Context<Self>) {
        if !self.shown {
            return;
        }
        self.shown = false;
        self.split.dragging = false;
        self.held = None;
        self.content_wanted = false;
        self.close_panes(cx);
        cx.notify();
    }

    /// The sidebar refreshed: track the row's live state, re-attach an idle
    /// agent when its row changed, and re-read the details when the task did.
    pub fn update_row(&mut self, row: Option<WorkspaceRow>, cx: &mut Context<Self>) {
        if !self.shown || row == self.row {
            return;
        }
        let changed = self.row.is_some();
        self.set_row(row, cx);
        if changed {
            self.content.update(cx, |c, cx| {
                c.retry_if_idle(cx);
            });
        }
        cx.notify();
    }

    /// The palette chord the idle placeholder names.
    pub fn set_palette_chord(&mut self, chord: &str, cx: &mut Context<Self>) {
        self.content.update(cx, |c, _| c.set_palette_chord(chord));
    }

    /// The project is being quit: the exits that follow are not restarted.
    pub fn note_deliberate_close(&mut self, cx: &mut Context<Self>) {
        self.content.update(cx, |c, _| c.note_deliberate_close());
    }

    /// The deliberate teardown didn't happen after all.
    pub fn clear_deliberate_close(&mut self, cx: &mut Context<Self>) {
        self.content.update(cx, |c, _| c.clear_deliberate_close());
    }

    /// Whether a workspace whose sidebar row is `row` shows the panel in
    /// the sidebar's column: only while it works a task. An idle one keeps
    /// the sidebar and shows its page in the main area.
    pub fn wants_panel(row: Option<&WorkspaceRow>) -> bool {
        row.is_some_and(|r| r.current_task.is_some())
    }

    /// Whether the shown workspace has the panel (see [`Self::wants_panel`]).
    pub fn has_panel(&self) -> bool {
        Self::wants_panel(self.row.as_ref())
    }

    /// Where keyboard focus goes when the view takes it: the agent pane once
    /// the user moved there, else the panel (as the review's). Without the
    /// panel (an idle workspace's page) it is the agent pane, as the chat's.
    pub fn focus_target(&self, cx: &gpui::App) -> FocusHandle {
        if !self.has_panel() {
            return self.content.read(cx).focus_target(cx);
        }
        if let (Some(diff), WsFocus::Content) = (self.diff_on_show(), self.focus) {
            return diff.read(cx).focus_handle(cx);
        }
        if self.focus == WsFocus::Content && self.content.read(cx).pane().is_some() {
            self.content.read(cx).focus_target(cx)
        } else {
            self.focus_handle.clone()
        }
    }

    /// Where the keyboard goes when the diff went off screen holding it (a view
    /// chord, a click on another view): the view that's up now, which takes it
    /// from its own handle once its pane attaches. Left on a handle that isn't
    /// drawn, no key would reach anything, the window's chords included.
    fn focus_off_hidden_diff(&self, window: &Window, cx: &gpui::App) -> Option<FocusHandle> {
        let (diff, _) = self.diff.as_ref().filter(|(d, _)| d.read(cx).contains_focus(window))?;
        if self.diff_on_show().is_some_and(|shown| shown == diff) {
            return None;
        }
        Some(match self.focus {
            WsFocus::Content => self.content.read(cx).focus_target(cx),
            WsFocus::Panel => self.focus_handle.clone(),
        })
    }

    /// Give the panel keyboard focus (the sidebar chord while the panel holds
    /// the sidebar's column).
    pub fn focus_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus = WsFocus::Panel;
        self.content_wanted = false;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Give the content the keyboard (Tab from the panel, and the window's
    /// Ctrl+L): the diff on show, else the agent's terminal once it is live.
    /// False when there's nothing live to take it, and the panel keeps it.
    pub fn focus_content(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let target = match self.diff_on_show() {
            Some(diff) => diff.read(cx).focus_handle(cx),
            None if self.content.read(cx).pane().is_some() => self.content.read(cx).focus_target(cx),
            None => return false,
        };
        self.focus = WsFocus::Content;
        self.content_wanted = false;
        window.focus(&target, cx);
        cx.notify();
        true
    }

    /// Whether the panel has the keyboard (it stands in the sidebar's
    /// column, so the window's Ctrl+L leaves it for the panes).
    pub fn panel_focused(&self, window: &Window) -> bool {
        self.has_panel() && self.focus_handle.is_focused(window)
    }

    /// Whether the content's terminal has the keys, for the window's tests.
    #[cfg(test)]
    pub(crate) fn content_has_keys(&self, window: &Window, cx: &gpui::App) -> bool {
        self.content
            .read(cx)
            .pane()
            .is_some_and(|p| p.read(cx).focus_handle(cx).is_focused(window))
    }

    /// A click opened this workspace (its sidebar row) or one of its views:
    /// the content takes the keys, its terminal once the pane attaches. The
    /// keyboard's Enter leaves them on the panel. Lands at the next frame;
    /// without the panel (an idle workspace) the agent pane has them already.
    pub fn want_content(&mut self, cx: &mut Context<Self>) {
        if self.has_panel() {
            self.content_wanted = true;
            cx.notify();
        }
    }

    /// Hand the keys to the content a click asked for, unless they've left the
    /// view (a dialog, a field, the palette took them). The terminal takes
    /// them when its pane is the shown view's; otherwise its session view
    /// does, which hands them on when the pane attaches.
    fn land_wanted_content(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.content_wanted) {
            return;
        }
        if !self.shown || !self.contains_focus(window, cx) {
            return;
        }
        let target = match self.diff_on_show() {
            Some(diff) => diff.read(cx).focus_handle(cx),
            None => {
                let content = self.content.read(cx);
                let shown = self.view_target(self.panel.active());
                match content.pane() {
                    Some(pane) if &shown == content.target() => pane.read(cx).focus_handle(cx),
                    _ => Focusable::focus_handle(content, cx),
                }
            }
        };
        self.focus = WsFocus::Content;
        window.focus(&target, cx);
        cx.emit(WorkspaceEvent::Focused);
    }

    /// The session `view` shows in the left pane (an external diff's too).
    fn view_target(&self, view: ContentView) -> SessionRef {
        match view.role() {
            None => self.agent_target(),
            Some(role) => SessionRef::WorkspaceContent {
                workspace: self.workspace.clone().unwrap_or_default(),
                role: role.as_str().to_string(),
            },
        }
    }

    /// Whether keyboard focus is in the view: its panel or one of its
    /// terminals.
    pub fn contains_focus(&self, window: &Window, cx: &gpui::App) -> bool {
        self.focus_handle.is_focused(window)
            || self.content.read(cx).contains_focus(window, cx)
            || self.shell.read(cx).contains_focus(window, cx)
            || self.diff_with_focus(window, cx).is_some()
    }

    /// The built-in diff, while it's what the left pane shows.
    pub fn diff_on_show(&self) -> Option<&Entity<DiffView>> {
        (self.panel.active() == ContentView::Diff).then_some(self.diff.as_ref()).flatten().map(|(view, _)| view)
    }

    /// The built-in diff, while it has the keyboard.
    pub fn diff_with_focus(&self, window: &Window, cx: &gpui::App) -> Option<&Entity<DiffView>> {
        self.diff_on_show().filter(|d| d.read(cx).contains_focus(window))
    }

    /// The panel's navigation state.
    #[cfg(any(test, feature = "visual-check"))]
    pub fn panel(&self) -> &WorkspacePanelState {
        &self.panel
    }

    /// The header as shown now.
    pub fn header(&self) -> Option<WorkspaceHeader> {
        let row = self.row.clone().or_else(|| {
            self.workspace.as_ref().map(|name| WorkspaceRow {
                name: name.clone(),
                machine: String::new(),
                is_remote: false,
                current_task: None,
                agent: None,
                badge: WorkspaceBadge::Loading,
                pause_reason: None,
                pause_detail: None,
                waiting_on: None,
            })
        })?;
        Some(WorkspaceHeader::build(&row, self.details.as_ref()))
    }

    /// Whether the workspace is working a task (the panel shows the task,
    /// the view switch and the shell only then).
    fn has_task(&self) -> bool {
        self.row.as_ref().is_some_and(|r| r.current_task.is_some())
    }

    fn agent_target(&self) -> SessionRef {
        SessionRef::Workspace(self.workspace.clone().unwrap_or_default())
    }

    fn set_row(&mut self, row: Option<WorkspaceRow>, cx: &mut Context<Self>) {
        let remote = row.as_ref().filter(|r| r.is_remote).map(|r| r.machine.clone());
        self.content.update(cx, |c, _| c.set_remote_machine(remote.clone()));
        self.shell.update(cx, |c, _| c.set_remote_machine(remote));
        let stale = match &row {
            Some(r) => WorkspaceHeader::needs_details(r, self.details.as_ref()),
            None => self.details.is_none(),
        };
        self.row = row;
        self.sync_panel();
        if stale {
            self.request_details(cx);
        }
    }

    /// The details, when they describe what the row shows now (its task, or
    /// the idle worktree).
    fn current_details(&self) -> Option<&WorkspaceDetailsInfo> {
        let details = self.details.as_ref()?;
        let row = self.row.as_ref()?;
        let resolved = details.task.as_ref().map(|(id, _)| id.as_str());
        (row.current_task.as_deref() == resolved).then_some(details)
    }

    /// The panel's rows for what the workspace is doing now.
    fn panel_shape(&self) -> WsPanelShape {
        let has_body = self.current_details().is_some_and(|d| !d.body.trim().is_empty());
        let apps = self.details.as_ref().map(|d| d.apps).unwrap_or_default();
        let pr = self.task_pr().is_some_and(|pr| pr.url.is_some());
        WsPanelShape::for_workspace(self.has_task(), has_body, true)
            .with_branch_and_pr(self.branch().is_some(), pr)
            .with_apps(apps)
    }

    /// The branch the panel's branch row shows: the task's, else the
    /// worktree's. Only with a task (an idle workspace's reduced panel has no
    /// task rows).
    fn branch(&self) -> Option<&str> {
        if !self.has_task() {
            return None;
        }
        self.current_details()
            .and_then(|d| shelbi_app::task_rows::branch_label(d.branch.as_deref()))
    }

    /// The task's pull request, for the panel's PR row.
    fn task_pr(&self) -> Option<&shelbi_core::IssuePr> {
        self.current_details().and_then(|d| d.pr.as_ref())
    }

    fn sync_panel(&mut self) {
        let shape = self.panel_shape();
        self.panel.sync(&shape);
    }

    /// `editor:` or `diff_tool:` was saved: read the details again, for the
    /// Edit in … name and which of Edit / View Diff open in an app.
    pub fn tools_changed(&mut self, cx: &mut Context<Self>) {
        if self.details.is_some() {
            self.request_details(cx);
        }
    }

    /// Read the workspace's details off the UI thread (one read at a time; a
    /// row change while one is in flight is caught by the next refresh).
    fn request_details(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        if self.details_pending {
            return;
        }
        self.details_pending = true;
        let ops = self.ops.clone();
        let project = self.project.clone();
        let generation = self.generation;
        let read = cx
            .background_executor()
            .spawn(async move { ops.details(&project, &workspace) });
        cx.spawn(async move |this, cx| {
            let result = read.await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.details_pending = false;
                match result {
                    Ok(details) => this.details = Some(details),
                    Err(e) => tracing::warn!(error = %e, "couldn't read the workspace's details"),
                }
                this.sync_panel();
                this.sync_diff(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Run a daemon op for the shown workspace off the UI thread, then `done`
    /// with its result (dropped if the view has moved to another workspace).
    fn session_op(
        &mut self,
        op: WorkspaceSessionOp,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, Result<(), String>, &mut Context<Self>) + 'static,
    ) {
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        let ops = self.ops.clone();
        let project = self.project.clone();
        let generation = self.generation;
        let work = cx
            .background_executor()
            .spawn(async move { ops.session_op(&project, &workspace, op) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            this.update(cx, |this, cx| {
                if this.generation == generation {
                    done(this, result, cx);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    // --- the panel ---------------------------------------------------------

    /// Carry out a panel effect.
    fn apply(&mut self, effect: WsEffect, window: &mut Window, cx: &mut Context<Self>) {
        match effect {
            WsEffect::None => {}
            WsEffect::Back => cx.emit(WorkspaceEvent::Back),
            WsEffect::Close => {
                self.close_content(cx);
                cx.emit(WorkspaceEvent::Back);
            }
            WsEffect::RevealFolder => self.reveal_folder(cx),
            WsEffect::CopyBranch => {
                if let Some(branch) = self.branch().map(str::to_string) {
                    cx.write_to_clipboard(ClipboardItem::new_string(branch.clone()));
                    cx.emit(WorkspaceEvent::Toast(Some(shelbi_app::task_rows::copied_branch(&branch))));
                }
            }
            WsEffect::OpenPr => self.open_pr(cx),
            WsEffect::ShowAgent => self.select_view(ContentView::Agent, cx),
            WsEffect::ShowDiff => {
                // Shelbi's own diff is driven from the keyboard: asking for it
                // hands it the keys, with Esc to come back.
                if self.builtin_diff() {
                    self.focus = WsFocus::Content;
                    cx.emit(WorkspaceEvent::Focused);
                }
                self.select_view(ContentView::Diff, cx);
            }
            WsEffect::ShowEditor => {
                // A terminal editor: never under a toast.
                cx.emit(WorkspaceEvent::Toast(None));
                self.select_view(ContentView::Editor, cx);
            }
            WsEffect::OpenApp(role) => self.open_in_app(role, cx),
            // More opens the task's detail over the screen.
            WsEffect::ShowDescription => {
                if let Some(task) = self.row.as_ref().and_then(|r| r.current_task.clone()) {
                    cx.emit(WorkspaceEvent::OpenTask(task));
                }
            }
            WsEffect::ToggleShell => self.toggle_shell(window, cx),
        }
    }

    /// A click on a panel row.
    fn click(&mut self, row: WsRow, window: &mut Window, cx: &mut Context<Self>) {
        self.focus = WsFocus::Panel;
        self.content_wanted = false;
        window.focus(&self.focus_handle, cx);
        let effect = self.panel.click(row);
        // A view picked with the mouse is ready for the keyboard.
        let view = matches!(effect, WsEffect::ShowAgent | WsEffect::ShowDiff | WsEffect::ShowEditor);
        self.apply(effect, window, cx);
        if view {
            self.want_content(cx);
        }
        cx.notify();
    }

    /// ⌃N (the window's chord while the panel holds the column): the
    /// panel's N-th view, as its hints number them. Focus stays where it is.
    pub fn view_shortcut(&mut self, n: u8, window: &mut Window, cx: &mut Context<Self>) {
        let row = (n as usize)
            .checked_sub(1)
            .and_then(|i| self.panel.rows().iter().copied().filter(|r| is_view_row(*r)).nth(i));
        if let Some(row) = row {
            let effect = self.panel.click(row);
            self.apply(effect, window, cx);
            cx.notify();
        }
    }

    /// A key while the panel has focus.
    fn panel_key(&mut self, event: &gpui::KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chord) = chord_from_keystroke(&event.keystroke) else {
            return;
        };
        // Tab moves to the agent's terminal once it is live (the TUI's).
        if chord.code == shelbi_state::keymap::Key::Tab && chord.mods.is_empty() {
            self.focus_content(window, cx);
            cx.stop_propagation();
            return;
        }
        let before = self.panel.selected();
        let effect = self.panel.handle_key(chord);
        if effect == WsEffect::None && before == self.panel.selected() {
            // Not the panel's key: let the window have it.
            return;
        }
        cx.stop_propagation();
        self.apply(effect, window, cx);
        cx.notify();
    }

    // --- the view switch (the TUI panel's Agent / View Diff / Edit) --------

    /// Show the agent, its diff, or its editor in the left pane. Diff and
    /// editor are ensured through the daemon first; a failure falls back to
    /// the agent with the error on the status line, as the TUI does.
    pub fn select_view(&mut self, view: ContentView, cx: &mut Context<Self>) {
        self.status_line = None;
        if view == ContentView::Diff && self.builtin_diff() {
            self.panel.set_active(view);
            self.show_builtin_diff(cx);
            return;
        }
        if let Some((diff, _)) = &self.diff {
            diff.update(cx, |d, _| d.set_visible(false));
        }
        let Some(role) = view.role() else {
            self.show_agent(cx);
            return;
        };
        self.panel.set_active(view);
        cx.notify();
        self.session_op(WorkspaceSessionOp::Ensure { role }, cx, move |this, result, cx| {
            let workspace = this.workspace.clone().unwrap_or_default();
            match result {
                Ok(()) if this.panel.active() == view && this.shown => {
                    let target = SessionRef::WorkspaceContent {
                        workspace,
                        role: role.as_str().to_string(),
                    };
                    this.attach(target, cx);
                }
                Ok(()) => {}
                Err(e) => {
                    this.status_line = Some(format!("couldn't open view: {e}"));
                    this.show_agent(cx);
                }
            }
        });
    }

    /// Whether View Diff is Shelbi's own, as the settings read last.
    fn builtin_diff(&self) -> bool {
        self.details.as_ref().is_some_and(|d| d.apps.builtin_diff)
    }

    /// Show the built-in diff in the left pane, opening it the first time.
    /// The pane behind it detaches; the sessions stay with the daemon.
    fn show_builtin_diff(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        self.content.update(cx, |c, cx| c.hide(cx));
        self.held = None;
        let task = self.row.as_ref().and_then(|r| r.current_task.clone());
        let stale = self.diff.as_ref().is_some_and(|(d, _)| d.read(cx).target().task != task);
        if stale {
            self.diff = None;
        }
        if self.diff.is_none() {
            let target = DiffTarget {
                project: self.project.clone(),
                workspace,
                kind: TargetKind::Workspace,
                task,
            };
            let place = self.file_place();
            let deps = self.diff_deps.clone();
            let view = cx.new(|cx| DiffView::new(target, place, &deps, cx));
            let events = cx.subscribe(&view, |this, _, ev: &DiffViewEvent, cx| match ev {
                DiffViewEvent::Focused => {
                    this.focus = WsFocus::Content;
                    cx.emit(WorkspaceEvent::Focused);
                }
                DiffViewEvent::ReleaseFocus => {
                    this.focus = WsFocus::Panel;
                    this.content_wanted = false;
                    this.refocus = true;
                    cx.notify();
                }
                // A workspace's `gY` goes to its agent: only a review rejects.
                DiffViewEvent::Reject(_) => {}
            });
            self.diff = Some((view, events));
        }
        let focus = self.focus;
        if let Some((diff, _)) = &self.diff {
            diff.update(cx, |d, cx| {
                d.set_visible(true);
                if focus == WsFocus::Content {
                    d.request_focus(cx);
                }
            });
        }
        cx.notify();
    }

    /// Where this workspace's files can be opened from.
    fn file_place(&self) -> FilePlace {
        let details = self.details.as_ref();
        if let Some(why) = &self.diff_deps.far {
            return FilePlace::Elsewhere(why.clone());
        }
        match details.and_then(|d| d.remote_address.as_ref()) {
            Some(address) => FilePlace::Elsewhere(format!("The file is on {address}: there's no worktree here to open.")),
            None => FilePlace::Local(details.map(|d| d.worktree.clone()).unwrap_or_default()),
        }
    }

    /// The details changed: View Diff may mean something else now, or be about
    /// another task.
    fn sync_diff(&mut self, cx: &mut Context<Self>) {
        let task = self.row.as_ref().and_then(|r| r.current_task.clone());
        let stale = self.diff.as_ref().is_some_and(|(d, _)| d.read(cx).target().task != task);
        let wrong_kind = self.diff.is_some() && !self.builtin_diff();
        let was_on_show = self.diff_on_show().is_some();
        if stale || wrong_kind {
            self.diff = None;
        }
        if self.panel.active() == ContentView::Diff && (stale || wrong_kind || (self.builtin_diff() && !was_on_show)) {
            self.select_view(ContentView::Diff, cx);
        }
    }

    /// Show the agent in the left pane (leaving the status line alone).
    fn show_agent(&mut self, cx: &mut Context<Self>) {
        self.panel.set_active(ContentView::Agent);
        let target = self.agent_target();
        self.attach(target, cx);
        cx.notify();
    }

    /// End the diff and editor sessions and show the agent (the × on the
    /// active entry; `q` also goes back, as the TUI panel's Close).
    pub fn close_content(&mut self, cx: &mut Context<Self>) {
        self.select_view(ContentView::Agent, cx);
        self.diff = None;
        self.session_op(WorkspaceSessionOp::Close, cx, |this, result, _| {
            if let Err(e) = result {
                this.status_line = Some(format!("couldn't close the views: {e}"));
            }
        });
    }

    // --- the user shell ----------------------------------------------------

    /// Open or close the user shell beside the agent.
    pub fn toggle_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shell_open {
            self.close_shell(cx);
            let target = self.focus_target(cx);
            window.focus(&target, cx);
        } else {
            self.open_shell(cx);
        }
        cx.notify();
    }

    /// The panel row the keys are on (the window's tests).
    #[cfg(test)]
    pub fn panel_selected_row(&self) -> Option<WsRow> {
        self.panel.selected_row()
    }

    #[cfg(any(test, feature = "visual-check"))]
    pub fn shell_open(&self) -> bool {
        self.shell_open
    }

    /// What the agent pane says instead of a terminal (the offscreen check).
    #[cfg(feature = "visual-check")]
    pub fn content_notice(&self, cx: &gpui::App) -> Option<String> {
        self.content.read(cx).notice()
    }

    fn open_shell(&mut self, cx: &mut Context<Self>) {
        if self.workspace.is_none() {
            return;
        }
        self.shell_open = true;
        self.shell_starting = true;
        self.status_line = None;
        self.session_op(WorkspaceSessionOp::EnsureShell, cx, |this, result, cx| {
            if !this.shell_open {
                return;
            }
            this.shell_starting = false;
            match result {
                Ok(()) => {
                    let target = SessionRef::workspace_shell(this.workspace.as_deref().unwrap_or_default());
                    this.shell.update(cx, |s, cx| s.show_target(target, cx));
                }
                Err(e) => {
                    this.shell_open = false;
                    this.status_line = Some(format!("couldn't open a shell: {e}"));
                }
            }
        });
    }

    fn close_shell(&mut self, cx: &mut Context<Self>) {
        if !self.shell_open {
            return;
        }
        self.shell_open = false;
        self.shell_starting = false;
        self.shell.update(cx, |s, cx| s.hide(cx));
        self.session_op(WorkspaceSessionOp::CloseShell, cx, |_, result, _| {
            if let Err(e) = result {
                tracing::warn!(error = %e, "couldn't close the user shell");
            }
        });
    }

    /// Detach both panes and close the shell (leaving the view or the
    /// workspace).
    fn close_panes(&mut self, cx: &mut Context<Self>) {
        self.close_shell(cx);
        self.content.update(cx, |c, cx| c.hide(cx));
        if let Some((diff, _)) = &self.diff {
            diff.update(cx, |d, _| d.set_visible(false));
        }
    }

    // --- the panel's other affordances ---------------------------------------

    /// The task's title and description as the board reads them now (the
    /// detail opened over the screen edited them): the panel shows them
    /// when they're its task's.
    pub fn refresh_task_text(&mut self, task: &str, title: &str, body: &str, cx: &mut Context<Self>) {
        let Some(details) = self.details.as_mut() else {
            return;
        };
        let Some((id, shown_title)) = details.task.as_mut() else {
            return;
        };
        if id != task || (shown_title == title && details.body == body) {
            return;
        }
        *shown_title = title.to_string();
        details.body = body.to_string();
        self.sync_panel();
        cx.notify();
    }

    /// Put the keyboard's selection on `row`, the panel focused, and return
    /// the row it was on (the offscreen visual check: Back's focus ring).
    #[cfg(feature = "visual-check")]
    pub fn select_row_for_check(&mut self, row: WsRow, cx: &mut Context<Self>) -> Option<WsRow> {
        let was = self.panel.selected_row();
        self.focus = WsFocus::Panel;
        for _ in 0..self.panel.rows().len() {
            if self.panel.selected_row() == Some(row) {
                break;
            }
            self.panel.nav(-1);
        }
        cx.notify();
        was
    }

    /// Open the worktree or its diff in the app chosen for `role`, off the
    /// UI thread. The view stays as it is; a failure lands on the status line.
    fn open_in_app(&mut self, role: ReviewRole, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        self.status_line = None;
        // The editor app takes a moment to show: a toast says it's coming,
        // and its failure replaces it.
        let editor = (role == ReviewRole::Editor)
            .then(|| self.details.as_ref().map(|d| d.editor_name.clone()).unwrap_or_default());
        if let Some(name) = &editor {
            cx.emit(WorkspaceEvent::Toast(Some(Toast::launching_editor(name))));
        }
        let ops = self.ops.clone();
        let project = self.project.clone();
        let work = cx
            .background_executor()
            .spawn(async move { ops.open_in_app(&project, &workspace, role) });
        cx.spawn(async move |this, cx| {
            if let Err(e) = work.await {
                this.update(cx, |this, cx| {
                    match &editor {
                        Some(name) => cx.emit(WorkspaceEvent::Toast(Some(Toast::editor_launch_failed(name, &e)))),
                        None => this.status_line = Some(format!("couldn't open the app: {e}")),
                    }
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Open the task's pull request in the browser, off the UI thread.
    fn open_pr(&mut self, cx: &mut Context<Self>) {
        let Some(url) = self.task_pr().and_then(|pr| pr.url.clone()) else {
            return;
        };
        let ops = self.ops.clone();
        let work = cx.background_executor().spawn(async move { ops.open_url(&url) });
        cx.spawn(async move |this, cx| {
            if let Err(e) = work.await {
                this.update(cx, |this, cx| {
                    this.status_line = Some(format!("couldn't open the pull request: {e}"));
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    fn reveal_folder(&mut self, cx: &mut Context<Self>) {
        // A remote worktree has no folder here to show: copy its
        // `host:path` instead, for an `ssh` / `scp` / editor's remote open.
        if let Some(address) = self.details.as_ref().and_then(|d| d.remote_address.clone()) {
            cx.write_to_clipboard(ClipboardItem::new_string(address.clone()));
            self.status_line = Some(format!("Copied {address}"));
            cx.notify();
            return;
        }
        let Some(path) = self.details.as_ref().map(|d| d.worktree.clone()).filter(|p| !p.is_empty())
        else {
            self.status_line = Some("no workspace worktree to reveal".into());
            cx.notify();
            return;
        };
        let ops = self.ops.clone();
        let work = cx.background_executor().spawn(async move { ops.reveal(&path) });
        cx.spawn(async move |this, cx| {
            if let Err(e) = work.await {
                this.update(cx, |this, cx| {
                    this.status_line = Some(format!("couldn't reveal the folder: {e}"));
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    // --- rendering ---------------------------------------------------------

    fn render_panel(&self, chip: Option<Bounds<Pixels>>, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div()
            .id("workspace-panel")
            .debug_selector(|| "workspace-panel".into())
            .track_focus(&self.focus_handle)
            .key_context("WorkspacePanel")
            .on_key_down(cx.listener(Self::panel_key))
            .flex()
            .flex_col()
            .size_full()
            .overflow_y_scroll()
            .type_style(Type::Base)
            .text_color(theme.foreground);
        let Some(header) = self.header() else {
            return root;
        };
        let details = self.current_details();
        let editor_name = details
            .map(|d| d.editor_name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Editor".into());
        let agent_name = header.agent.clone().unwrap_or_else(|| "Agent".into());
        let panel = &self.panel;
        let focused = self.focus == WsFocus::Panel;
        let selected = |row: WsRow| focused && panel.selected_row() == Some(row);
        let listen = |row: WsRow| cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, window, cx| this.click(row, window, cx));

        // The back button and the task's status (its column: In Progress).
        let back = task_panel::back_button("ws-back", selected(WsRow::Back), theme).on_click(listen(WsRow::Back));
        let status_label = Column::in_progress().default_status_name().to_string();
        let status = task_panel::status_row(
            back,
            header.task_id.is_some().then_some((StatusCategory::Active, status_label.as_str())),
            // The Workspace frame (2220:18764) hides Search: the toggle alone.
            None,
            sidebar::toggle_button("ws-toggle", None, theme)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(WorkspaceEvent::ToggleSidebar))),
            theme,
        );

        // The issue summary: the title, five lines of description, More.
        let summary = header.task_id.clone().map(|id| {
            let preview = details
                .map(|d| shelbi_app::review::description_text(&d.body))
                .unwrap_or_default();
            let more = panel.rows().contains(&WsRow::More).then(|| {
                task_panel::more_link("ws-more", selected(WsRow::More), theme)
                    .on_click(listen(WsRow::More))
            });
            let title = header.title.clone().filter(|t| !t.is_empty()).unwrap_or(id);
            task_panel::summary(
                ("workspace-title", "workspace-description"),
                title,
                preview,
                more,
                theme,
            )
        });

        // The worktree, with Open (a local one, revealed in Finder) or Copy
        // (a remote one's `host:path`); a remote one names its machine in the
        // path's tooltip.
        let worktree = self.details.as_ref().map(|d| d.worktree.clone()).filter(|w| !w.is_empty());
        let remote_address = self.details.as_ref().and_then(|d| d.remote_address.clone());
        let folder = worktree.map(|path| {
            let open = panel.rows().contains(&WsRow::Folder).then(|| {
                match &remote_address {
                    Some(address) => task_panel::copy_button("ws-folder", address, theme),
                    None => task_panel::open_button("ws-folder", theme),
                }
                .on_click(listen(WsRow::Folder))
            });
            let row = task_panel::worktree_row("workspace-worktree", &path, open, selected(WsRow::Folder), theme);
            let tip = if header.is_remote {
                format!("{path} on {}", header.machine)
            } else {
                path
            };
            div()
                .id("workspace-worktree-tip")
                .flex_none()
                .tooltip(style::tooltip(tip))
                .child(row)
                .into_any_element()
        });
        // The branch (a click copies it) and the pull request (a click opens
        // it), under the worktree.
        let branch = self.branch().map(|branch| {
            task_panel::branch_row("workspace-branch", branch, selected(WsRow::Branch), theme)
                .on_click(listen(WsRow::Branch))
                .into_any_element()
        });
        let pr = self.task_pr().map(|pr| {
            let row = task_panel::pr_row("workspace-pr", pr, selected(WsRow::Pr), theme);
            if pr.url.is_some() { row.on_click(listen(WsRow::Pr)) } else { row }.into_any_element()
        });
        let info: Vec<AnyElement> = folder.into_iter().chain(branch).chain(pr).collect();
        let info = (!info.is_empty()).then(|| task_panel::info_rows(info));

        // The views: the agent, its diff and editor, then the shell, ⌃1…⌃N.
        let active = panel.active();
        let mut shortcut = 0u8;
        let mut next = || {
            shortcut += 1;
            (shortcut <= 9).then_some(shortcut)
        };
        let mut views = Vec::new();
        for row in panel.rows().iter().copied() {
            match row {
                WsRow::Switch(item) => {
                    let (id, icon) = switch_id_icon(item);
                    let on = active == item;
                    let painted = style::row_state_rounded(
                        div().id(id).debug_selector(move || id.into()),
                        id,
                        on,
                        selected(row) && chip.is_none(),
                        chip.is_none(),
                        px(ROW_RADIUS),
                        theme,
                    )
                    .child(motion::probe(&self.switch_track, id));
                    let close = (on && item != ContentView::Agent).then(|| {
                        style::icon_button("ws-close-content", icons::X_MARK, IconButtonSize::Small, false, theme)
                            .tooltip(style::tooltip("Close"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.close_content(cx);
                            }))
                    });
                    let n = next();
                    views.push(
                        task_panel::view_row(painted, icon, item.label(&agent_name, &editor_name), n, None, on, theme)
                            .children(close)
                            .on_click(listen(row))
                            .into_any_element(),
                    );
                }
                WsRow::Shell => {
                    let open = self.shell_open;
                    let painted = style::row_state_rounded(
                        div().id("ws-shell-toggle").debug_selector(|| "ws-shell-toggle".into()),
                        "ws-shell-toggle",
                        false,
                        selected(row),
                        true,
                        px(ROW_RADIUS),
                        theme,
                    )
                    // Open, the toggle holds the overlay fill and a loud label.
                    .when(open, |d| d.bg(theme.background).text_color(theme.text_loud))
                    .tooltip(style::tooltip(if open { "Close the shell" } else { "Open a shell in the worktree" }));
                    let starting = self.shell_starting.then(|| {
                        div()
                            .debug_selector(|| "ws-shell-state".into())
                            .flex_none()
                            .px(px(4.0))
                            .type_style(Type::XSmall)
                            .text_color(theme.muted)
                            .child("starting…")
                            .into_any_element()
                    });
                    let n = next();
                    views.push(
                        task_panel::view_row(painted, icons::COMMAND_LINE, "Shell", n, starting, false, theme)
                            .on_click(listen(row))
                            .into_any_element(),
                    );
                }
                _ => {}
            }
        }
        let views = (!views.is_empty()).then(|| {
            task_panel::views_block()
                .child(motion::origin_probe(&self.switch_track))
                .children(chip.map(|b| {
                    style::sliding_nav_chip(b, theme)
                }))
                .children(views)
        });

        root.child(status)
            .children(summary)
            .children(info)
            .children(views)
            .when_some(self.status_line.clone(), |d, line| {
                d.child(task_panel::note("workspace-status", line, theme.warning))
            })
    }

    fn render_panes(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let shell = self.shell_open.then(|| {
            if self.shell_starting {
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .text_color(theme.muted)
                    .child("Starting a shell…")
                    .into_any_element()
            } else {
                self.shell.clone().into_any_element()
            }
        });
        let left = match self.diff_on_show() {
            Some(diff) => diff.clone().into_any_element(),
            None => self.content.clone().into_any_element(),
        };
        render_split("ws", &self.split, |this: &mut Self| &mut this.split, left, shell, theme, cx)
    }
}

/// Whether `row` is one of the views (numbered ⌃1…⌃N): the view switch and
/// the shell.
fn is_view_row(row: WsRow) -> bool {
    matches!(row, WsRow::Switch(_) | WsRow::Shell)
}

/// A view switch entry's element id and icon (the agent is the sidebar's
/// chat bubble, as its Orchestrator row).
fn switch_id_icon(item: ContentView) -> (&'static str, Icon) {
    match item {
        ContentView::Agent => ("ws-switch-agent", icons::CHAT_BUBBLE_OVAL_LEFT_ELLIPSIS),
        ContentView::Diff => ("ws-switch-diff", icons::ARROWS_RIGHT_LEFT),
        ContentView::Editor => ("ws-switch-editor", icons::PENCIL_SQUARE),
    }
}

impl Focusable for WorkspaceView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl WorkspaceView {
    /// An idle workspace's toolbar (Figma 2174:996): the state and the name,
    /// the Shell button at the trailing edge, then where it lives (`machine
    /// · worktree`) in X-Small muted.
    fn render_toolbar(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let header = self.header()?;
        let dec = header.state_decoration();
        let mut machine = header.machine.clone();
        if header.is_remote {
            machine.push_str(" (remote)");
        }
        let worktree = self.details.as_ref().map(|d| home_relative(&d.worktree)).filter(|w| !w.is_empty());
        let place = match worktree {
            Some(path) if machine.is_empty() => path,
            Some(path) => format!("{machine} · {path}"),
            None => header.location_line(),
        };
        let open = self.shell_open;
        // The frame's Shell: 8 across, 4 down, 8 between a 14pt icon and the
        // X-Small label (24pt tall).
        let shell = style::button_base("ws-shell-button", style::ButtonKind::Ghost, style::ButtonSize::XSmall, false, theme)
            .gap_2()
            .when(open, |d| d.bg(theme.background))
            .type_style(Type::XSmall)
            .text_color(if open { theme.text_loud } else { theme.muted })
            .tooltip(style::tooltip(if open { "Close the shell" } else { "Open a shell in the worktree" }))
            .on_click(cx.listener(|this, _, window, cx| this.toggle_shell(window, cx)))
            .child(heroicon(icons::COMMAND_LINE_SMALL).text_color(if open { theme.text_loud } else { theme.muted }))
            .child("Shell");
        Some(
            div()
                .debug_selector(|| "workspace-toolbar".into())
                .flex()
                .flex_col()
                .flex_none()
                .gap_1()
                .px_4()
                .py_2()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .h(px(28.0))
                        .min_w_0()
                        .type_style(Type::Base)
                        .child(
                            div()
                                .debug_selector(|| "workspace-state".into())
                                .flex_none()
                                .text_color(theme.muted)
                                .child(format!("{} {}", dec.glyph, header.state.label().to_lowercase())),
                        )
                        .child(
                            div()
                                .debug_selector(|| "workspace-name".into())
                                .min_w_0()
                                .truncate()
                                .type_style(Type::BaseMedium)
                                .text_color(theme.text_loud)
                                .child(header.name.clone()),
                        )
                        .child(div().flex_1())
                        .child(shell),
                )
                .child(
                    div()
                        .debug_selector(|| "workspace-place".into())
                        .min_w_0()
                        .truncate()
                        .type_style(Type::XSmall)
                        .text_color(theme.muted)
                        .child(place),
                )
                .when_some(self.status_line.clone(), |d, line| {
                    d.child(
                        div()
                            .debug_selector(|| "workspace-status".into())
                            .type_style(Type::XSmall)
                            .text_color(theme.warning)
                            .child(line),
                    )
                }),
        )
    }

    /// The main area: the agent (or its diff or editor) and the user shell
    /// when open, under a divider (the
    /// Workspace frames' 1px rule at the top, 2167:653). Without the panel,
    /// the idle page's toolbar heads it.
    pub fn render_main(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(cx);
        let toolbar = if self.has_panel() { None } else { self.render_toolbar(&theme, cx) };
        div()
            .id("workspace-view")
            .debug_selector(|| "workspace-view".into())
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .size_full()
            .bg(theme.nested(theme.canvas))
            // The rule is the toolbar's: with none, the panes start at the
            // card's top edge.
            .children(toolbar.map(|bar| div().flex_none().border_b_1().border_color(theme.divider).child(bar)))
            // Waiting for the push to settle: an empty canvas, not the
            // pane's "no session" notice.
            .children((self.held.is_none()).then(|| self.render_panes(&theme, cx)))
            .into_any_element()
    }
}

/// `path` with the home directory written `~`, as the idle toolbar shows a
/// worktree.
fn home_relative(path: &str) -> String {
    // Not `$HOME` alone: Windows doesn't set it, and its paths separate with `\`.
    let home = shelbi_core::home_dir().map(|h| h.to_string_lossy().into_owned()).unwrap_or_default();
    let separator = |rest: &str| rest.starts_with('/') || (cfg!(windows) && rest.starts_with('\\'));
    match path.strip_prefix(home.as_str()) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || separator(rest)) => format!("~{rest}"),
        _ => path.to_string(),
    }
}

/// The view itself renders as the panel; the window sizes and places it.
impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(target) = self.focus_off_hidden_diff(window, cx) {
            window.focus(&target, cx);
        }
        if std::mem::take(&mut self.refocus) {
            let target = self.focus_target(cx);
            window.focus(&target, cx);
        }
        self.land_wanted_content(window, cx);
        let theme = Theme::of(cx);
        // The current view switch's chip slides when the main area changes.
        let chip = {
            let key = self.header().map(|_| match self.panel.active() {
                ContentView::Agent => "ws-switch-agent",
                ContentView::Diff => "ws-switch-diff",
                ContentView::Editor => "ws-switch-editor",
            });
            let mut track = self.switch_track.borrow_mut();
            track.select(key.map(SharedString::from), Instant::now(), || cx.reduce_motion());
            let chip = track.frame(Instant::now());
            if chip.is_some() {
                window.request_animation_frame();
            }
            chip
        };
        self.render_panel(chip, &theme, cx)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use futures::channel::mpsc::{unbounded, UnboundedSender};
    use gpui::{MouseButton, TestAppContext, VisualTestContext, WindowAppearance};
    use shelbi_app::session::{
        self as app_session, ConnectFailure, IdleInfo, ReconnectPolicy, Relauncher, RetryPolicy,
    };
    use shelbi_app::theme::ThemePreference;
    use shelbi_app::ReviewRole;
    use shelbi_client::SessionEvent;
    use shelbi_term::Size;

    use crate::elements::terminal::session::{Connected, SessionIo};
    use crate::views::session_view::{SessionConnector, SessionPhase};

    struct NullIo;
    impl SessionIo for NullIo {
        fn input(&self, _bytes: Vec<u8>) {}
        fn paste(&self, _text: String, _bracketed: bool) {}
        fn resize(&self, _size: Size) {}
    }

    /// Sessions by name: a name in `idle` (until removed) or `unreachable`
    /// answers that way, anything else attaches.
    #[derive(Default)]
    pub(crate) struct FakeSessions {
        idle: Mutex<Vec<String>>,
        unreachable: Mutex<Vec<String>>,
        /// Every attach: the session name and its event sender.
        attaches: Mutex<Vec<(String, UnboundedSender<SessionEvent>)>>,
    }

    impl FakeSessions {
        pub(crate) fn attached(&self) -> Vec<String> {
            self.attaches.lock().unwrap().iter().map(|(n, _)| n.clone()).collect()
        }

        /// The attaches still connected (their pane hasn't dropped them).
        pub(crate) fn live(&self) -> Vec<String> {
            self.attaches
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, tx)| !tx.is_closed())
                .map(|(n, _)| n.clone())
                .collect()
        }

        /// The newest attach of `name`.
        fn stream(&self, name: &str) -> UnboundedSender<SessionEvent> {
            let attaches = self.attaches.lock().unwrap();
            attaches.iter().rev().find(|(n, _)| n == name).unwrap().1.clone()
        }

        /// Drop every stream of `name`: their connections close with no exit.
        fn drop_streams(&self, name: &str) {
            self.attaches.lock().unwrap().retain(|(n, _)| n != name);
        }
    }

    impl SessionConnector for FakeSessions {
        fn connect(
            &self,
            project: &str,
            target: &SessionRef,
            _retry: RetryPolicy,
        ) -> Result<Connected, ConnectFailure> {
            let name = app_session::discovery_name(project, target);
            if self.unreachable.lock().unwrap().contains(&name) {
                return Err(ConnectFailure::Unreachable("`gpu` is unreachable".into()));
            }
            if self.idle.lock().unwrap().contains(&name) {
                return Err(ConnectFailure::Idle(IdleInfo {
                    name: target.workspace().unwrap_or_default().to_string(),
                    machine: "hub".into(),
                    branch: Some("main".into()),
                }));
            }
            let (tx, rx) = unbounded();
            self.attaches.lock().unwrap().push((name.clone(), tx));
            Ok(Connected {
                link: Box::new(NullIo),
                events: rx,
                size: Size::new(80, 24),
                name,
                cwd: None,
            })
        }
    }

    impl Relauncher for FakeSessions {
        fn relaunch(&self, _target: &SessionRef, _reopen: bool) -> Result<(), String> {
            Ok(())
        }
    }

    #[derive(Default)]
    pub(crate) struct FakeOps {
        details: Mutex<Option<WorkspaceDetailsInfo>>,
        ops: Mutex<Vec<WorkspaceSessionOp>>,
        fail_ops: Mutex<bool>,
        revealed: Mutex<Vec<String>>,
        opened_apps: Mutex<Vec<ReviewRole>>,
        opened_urls: Mutex<Vec<String>>,
    }

    impl WorkspaceOps for FakeOps {
        fn details(&self, _project: &str, _workspace: &str) -> Result<WorkspaceDetailsInfo, String> {
            self.details.lock().unwrap().clone().ok_or_else(|| "no details".to_string())
        }
        fn session_op(&self, _project: &str, _workspace: &str, op: WorkspaceSessionOp) -> Result<(), String> {
            self.ops.lock().unwrap().push(op);
            if *self.fail_ops.lock().unwrap() {
                Err("the daemon said no".into())
            } else {
                Ok(())
            }
        }
        fn reveal(&self, path: &str) -> Result<(), String> {
            self.revealed.lock().unwrap().push(path.to_string());
            Ok(())
        }
        fn open_url(&self, url: &str) -> Result<(), String> {
            self.opened_urls.lock().unwrap().push(url.to_string());
            Ok(())
        }
        fn open_in_app(&self, _project: &str, _workspace: &str, role: ReviewRole) -> Result<String, String> {
            self.opened_apps.lock().unwrap().push(role);
            if *self.fail_ops.lock().unwrap() {
                Err("Zed isn't installed".into())
            } else {
                Ok("Opened the worktree in Zed".into())
            }
        }
    }

    /// The window's layout in small: the panel in a sidebar-width column and
    /// the main area beside it.
    struct Host {
        view: Entity<WorkspaceView>,
    }

    impl Render for Host {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let main = self.view.update(cx, |v, cx| v.render_main(cx));
            div()
                .flex()
                .flex_row()
                .size_full()
                .child(div().flex_none().w(px(280.0)).h_full().child(self.view.clone()))
                .child(div().flex().flex_1().min_w_0().h_full().child(main))
        }
    }

    struct Harness {
        view: Entity<WorkspaceView>,
        events: Rc<std::cell::RefCell<Vec<WorkspaceEvent>>>,
        cx: VisualTestContext,
        sessions: Arc<FakeSessions>,
        ops: Arc<FakeOps>,
        now: Rc<Cell<Instant>>,
    }

    impl Harness {
        fn update<R>(&mut self, f: impl FnOnce(&mut WorkspaceView, &mut Context<WorkspaceView>) -> R) -> R {
            let r = self.view.update(&mut self.cx, f);
            self.cx.run_until_parked();
            r
        }

        fn content_phase(&mut self) -> SessionPhase {
            self.cx.update(|_, cx| {
                let content = self.view.read(cx).content.clone();
                content.read(cx).phase()
            })
        }

        fn shell_phase(&mut self) -> SessionPhase {
            self.cx.update(|_, cx| {
                let shell = self.view.read(cx).shell.clone();
                shell.read(cx).phase()
            })
        }

        fn ops(&self) -> Vec<WorkspaceSessionOp> {
            self.ops.ops.lock().unwrap().clone()
        }

        fn draw(&mut self) {
            self.cx.update(|window, cx| window.draw(cx).clear(cx));
            self.cx.run_until_parked();
        }

        fn click(&mut self, selector: &'static str) {
            self.draw();
            let at = self
                .cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{selector} is drawn"))
                .center();
            self.cx.simulate_click(at, gpui::Modifiers::none());
            self.cx.run_until_parked();
        }

        fn key(&mut self, keystroke: &str) {
            self.cx.simulate_keystrokes(keystroke);
            self.cx.run_until_parked();
        }

        fn focus_panel(&mut self) {
            self.draw();
            self.cx.update(|window, cx| self.view.update(cx, |v, cx| v.focus_panel(window, cx)));
            self.cx.run_until_parked();
        }

        fn events(&self) -> Vec<WorkspaceEvent> {
            self.events.borrow().clone()
        }

        fn active(&self) -> ContentView {
            self.view.read_with(&self.cx, |v, _| v.panel.active())
        }

        fn advance(&mut self, by: Duration) {
            self.now.set(self.now.get() + by);
            self.cx.executor().advance_clock(by);
            self.cx.run_until_parked();
        }
    }

    /// Deps over fake sessions (every attach succeeds) and fake daemon ops
    /// that answer with [`details_for_t1`], for the window's tests.
    pub(crate) fn fake_deps() -> (WorkspaceDeps, Arc<FakeSessions>, Arc<FakeOps>) {
        let sessions = Arc::new(FakeSessions::default());
        let ops = Arc::new(FakeOps::default());
        *ops.details.lock().unwrap() = Some(details_for_t1());
        let s = sessions.clone();
        let deps = WorkspaceDeps {
            ops: ops.clone(),
            sessions: Rc::new(move || SessionDeps {
                connector: s.clone(),
                relauncher: s.clone(),
                retry: RetryPolicy::default(),
                reconnect: ReconnectPolicy::default(),
                clock: Rc::new(Instant::now),
            }),
            diff: DiffDeps::canned(crate::views::diff_view::canned::SAMPLE_PATCH, Arc::default()),
        };
        (deps, sessions, ops)
    }

    pub(crate) fn row(name: &str, task: Option<&str>, badge: WorkspaceBadge, remote: bool) -> WorkspaceRow {
        WorkspaceRow {
            name: name.into(),
            machine: if remote { "gpu" } else { "hub" }.into(),
            is_remote: remote,
            current_task: task.map(str::to_string),
            agent: task.map(|_| "developer".to_string()),
            badge,
            pause_reason: None,
            pause_detail: None,
            waiting_on: None,
        }
    }

    fn working() -> WorkspaceRow {
        row("alpha", Some("t-1"), WorkspaceBadge::Working, false)
    }

    fn details_for_t1() -> WorkspaceDetailsInfo {
        WorkspaceDetailsInfo {
            remote_address: None,
            task: Some(("t-1".into(), "Cold-start cache".into())),
            body: "## Summary\n\nWarm the cache.".into(),
            branch: Some("jlong/t-1".into()),
            worktree: "/w/alpha".into(),
            editor_name: "Vim".into(),
            apps: Default::default(),
            pr: None,
        }
    }

    fn open(cx: &mut TestAppContext) -> Harness {
        cx.update(|cx| {
            cx.set_global(Theme::resolve(ThemePreference::Dark, WindowAppearance::Dark));
            gpui_kit::init(cx);
        });
        let sessions = Arc::new(FakeSessions::default());
        let ops = Arc::new(FakeOps::default());
        *ops.details.lock().unwrap() = Some(details_for_t1());
        let now = Rc::new(Cell::new(Instant::now()));
        let deps = {
            let sessions = sessions.clone();
            let now = now.clone();
            WorkspaceDeps {
                ops: ops.clone(),
                sessions: Rc::new(move || {
                    let now = now.clone();
                    SessionDeps {
                        connector: sessions.clone(),
                        relauncher: sessions.clone(),
                        retry: RetryPolicy::default(),
                        reconnect: ReconnectPolicy {
                            first_backoff: Duration::from_secs(1),
                            max_backoff: Duration::from_secs(4),
                        },
                        clock: Rc::new(move || now.get()),
                    }
                }),
                diff: DiffDeps::canned(crate::views::diff_view::canned::SAMPLE_PATCH, Arc::default()),
            }
        };
        let deps = Cell::new(Some(deps));
        let events = Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = events.clone();
        let window = cx.update(|cx| {
            cx.open_window(Default::default(), |window, cx| {
                let handle = window.window_handle();
                let view = cx.new(|cx| WorkspaceView::new("demo", handle, deps.take().unwrap(), None, cx));
                cx.subscribe(&view, move |_, ev: &WorkspaceEvent, _| sink.borrow_mut().push(ev.clone()))
                    .detach();
                cx.new(|_| Host { view })
            })
            .unwrap()
        });
        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let host = window.root(&mut vcx).unwrap();
        let view = host.read_with(&vcx, |h, _| h.view.clone());
        vcx.run_until_parked();
        Harness {
            view,
            events,
            cx: vcx,
            sessions,
            ops,
            now,
        }
    }

    #[gpui::test]
    fn a_working_workspace_shows_its_agent_live_beside_its_panel(cx: &mut TestAppContext) {
        let mut h = open(cx);
        h.update(|v, cx| v.show("alpha", Some(working()), cx));
        assert_eq!(h.content_phase(), SessionPhase::Live);
        assert_eq!(h.sessions.attached(), vec!["demo/ws/alpha"]);
        assert!(h.ops().is_empty(), "attaching the agent asks the daemon for nothing");

        let header = h.view.read_with(&h.cx, |v, _| v.header()).unwrap();
        assert_eq!(header.task_line().as_deref(), Some("t-1  Cold-start cache"));
        assert_eq!(header.location_line(), "hub · jlong/t-1");
        assert_eq!(header.state.label(), "Working");

        h.draw();
        // State=Workspace (2787:33099): back and the status, the summary, the
        // worktree with Open and the branch under it, the views.
        for selector in [
            "workspace-panel",
            "ws-back",
            "task-panel-status",
            "workspace-title",
            "workspace-description",
            "ws-more",
            "workspace-worktree",
            "ws-folder",
            "workspace-branch",
            "ws-switch-agent",
            "ws-switch-diff",
            "ws-switch-editor",
            "ws-shell-toggle",
        ] {
            assert!(h.cx.debug_bounds(selector).is_some(), "{selector} is drawn");
        }
        // The component draws no workspace name, role, issue id or machine,
        // and no PR row for a task without one.
        for selector in [
            "workspace-name",
            "workspace-role",
            "workspace-task-id",
            "workspace-machine",
            "workspace-pr",
        ] {
            assert!(h.cx.debug_bounds(selector).is_none(), "{selector} is not drawn");
        }
        assert!(h.cx.debug_bounds("ws-close-content").is_none(), "the agent has no ×");
        // The back button is the component's 28pt square, the views its 34pt
        // nav items.
        let back = h.cx.debug_bounds("ws-back").unwrap();
        assert_eq!((back.size.width, back.size.height), (px(28.0), px(28.0)));
        let diff = h.cx.debug_bounds("ws-switch-diff").unwrap();
        assert_eq!(diff.size.height, px(34.0));
        // The frame's insets (2220:18764): the back button 16pt in and the
        // views 12pt, each view's icon 8pt and its hotkey 12pt inside it.
        let column = h.cx.debug_bounds("workspace-panel").unwrap();
        assert_eq!((back.left() - column.left(), diff.left() - column.left()), (px(16.0), px(12.0)));
        assert_eq!(column.right() - diff.right(), px(12.0));
        let icon = h.cx.debug_bounds("nav-item-icon-View Diff").unwrap();
        let hotkey = h.cx.debug_bounds("nav-item-end-View Diff").unwrap();
        assert_eq!((icon.left() - diff.left(), diff.right() - hotkey.right()), (px(8.0), px(12.0)));
        assert!(h.cx.debug_bounds("workspace-header").is_none(), "no header row");

        // The terminal fills the main area: with no toolbar there is no rule.
        let main = h.cx.debug_bounds("workspace-view").unwrap();
        let panes = h.cx.debug_bounds("ws-panes").unwrap();
        assert_eq!((panes.origin.y, panes.size.height), (main.origin.y, main.size.height));

        // The panel sits in its column, the panes beside it.
        let panel = h.cx.debug_bounds("workspace-panel").unwrap();
        assert!(panel.right() <= panes.origin.x);

        // The full title wraps rather than truncating, under the status.
        let state = h.cx.debug_bounds("task-panel-status").unwrap();
        let title = h.cx.debug_bounds("workspace-title").unwrap();
        assert!(title.origin.y > state.origin.y);
        // The worktree, then the branch, stacked under the summary and above
        // the views.
        let description = h.cx.debug_bounds("workspace-description").unwrap();
        let worktree = h.cx.debug_bounds("workspace-worktree").unwrap();
        let branch = h.cx.debug_bounds("workspace-branch").unwrap();
        let agent = h.cx.debug_bounds("ws-switch-agent").unwrap();
        assert!(description.bottom() <= worktree.top());
        assert!(worktree.bottom() <= branch.top());
        assert!(branch.bottom() <= agent.top());
        assert_eq!(branch.left(), worktree.left(), "one column of rows");
        let row = h.view.read_with(&h.cx, |v, _| v.panel.rows().to_vec());
        assert_eq!(
            row,
            [
                WsRow::Back,
                WsRow::More,
                WsRow::Folder,
                WsRow::Branch,
                WsRow::Switch(ContentView::Agent),
                WsRow::Switch(ContentView::Diff),
                WsRow::Switch(ContentView::Editor),
                WsRow::Shell,
            ]
        );
    }

    #[gpui::test]
    fn a_task_with_a_pr_shows_its_row_under_the_branch(cx: &mut TestAppContext) {
        use shelbi_core::{IssuePr, PrCi};
        let url = "https://github.com/o/r/pull/1234";
        let mut h = open(cx);
        *h.ops.details.lock().unwrap() = Some(WorkspaceDetailsInfo {
            pr: Some(IssuePr {
                ci: Some(PrCi::Pending),
                ..IssuePr::new(1234, Some(url.into()))
            }),
            ..details_for_t1()
        });
        h.update(|v, cx| v.show("alpha", Some(working()), cx));
        h.draw();
        let worktree = h.cx.debug_bounds("workspace-worktree").unwrap();
        let branch = h.cx.debug_bounds("workspace-branch").unwrap();
        let pr = h.cx.debug_bounds("workspace-pr").unwrap();
        let agent = h.cx.debug_bounds("ws-switch-agent").unwrap();
        assert!(worktree.bottom() <= branch.top() && branch.bottom() <= pr.top() && pr.bottom() <= agent.top());
        assert!(h.cx.debug_bounds("pr-ci-dot").is_some(), "the CI's dot");
        let rows = h.view.read_with(&h.cx, |v, _| v.panel.rows().to_vec());
        assert_eq!(&rows[2..5], [WsRow::Folder, WsRow::Branch, WsRow::Pr]);

        // A click opens the PR; so does Enter on it.
        h.click("workspace-pr");
        assert_eq!(h.ops.opened_urls.lock().unwrap().as_slice(), [url.to_string()]);
        h.focus_panel();
        h.key("j");
        h.key("k");
        assert_eq!(h.view.read_with(&h.cx, |v, _| v.panel.selected_row()), Some(WsRow::Pr), "back up from the agent");
        h.key("enter");
        assert_eq!(h.ops.opened_urls.lock().unwrap().len(), 2);

        // The branch row copies the branch, with a toast saying so.
        h.events.borrow_mut().clear();
        h.click("workspace-branch");
        assert_eq!(h.cx.read_from_clipboard().and_then(|c| c.text()).as_deref(), Some("jlong/t-1"));
        assert_eq!(
            h.events(),
            vec![WorkspaceEvent::Toast(Some(shelbi_app::task_rows::copied_branch("jlong/t-1")))]
        );
        assert!(h.ops().is_empty(), "neither asks the daemon for anything");
    }

    #[gpui::test]
    fn the_description_clamps_to_five_lines_and_more_opens_the_detail(cx: &mut TestAppContext) {
        let mut h = open(cx);
        *h.ops.details.lock().unwrap() = Some(WorkspaceDetailsInfo {
            body: "Build a native desktop client for Shelbi. ".repeat(20),
            ..details_for_t1()
        });
        h.update(|v, cx| v.show("alpha", Some(working()), cx));
        h.draw();
        let clamped = h.cx.debug_bounds("workspace-description").unwrap();
        assert_eq!(clamped.size.height, px(18.0 * 5.0), "five 18pt lines");
        // More asks the window for the task's detail; the preview stays
        // clamped and the link stays More.
        h.click("ws-more");
        assert_eq!(h.events(), vec![WorkspaceEvent::OpenTask("t-1".into())]);
        h.draw();
        assert_eq!(h.cx.debug_bounds("workspace-description").unwrap().size.height, px(90.0));
        h.click("ws-more");
        assert_eq!(h.events().len(), 2, "More opens it every time, it doesn't toggle");
    }

    #[gpui::test]
    fn the_board_s_text_refreshes_the_summary(cx: &mut TestAppContext) {
        let mut h = open(cx);
        h.update(|v, cx| v.show("alpha", Some(working()), cx));
        h.update(|v, cx| v.refresh_task_text("t-1", "Warm-start cache", "Edited in the detail.", cx));
        let header = h.view.read_with(&h.cx, |v, _| v.header()).unwrap();
        assert_eq!(header.title.as_deref(), Some("Warm-start cache"));
        assert_eq!(
            h.view.read_with(&h.cx, |v, _| v.details.as_ref().map(|d| d.body.clone())),
            Some("Edited in the detail.".into())
        );
        // Another task's text leaves it alone.
        h.update(|v, cx| v.refresh_task_text("t-2", "Other", "Other body", cx));
        let header = h.view.read_with(&h.cx, |v, _| v.header()).unwrap();
        assert_eq!(header.title.as_deref(), Some("Warm-start cache"));
    }

    #[gpui::test]
    fn view_shortcuts_pick_the_numbered_views(cx: &mut TestAppContext) {
        let mut h = open(cx);
        h.update(|v, cx| v.show("alpha", Some(working()), cx));
        let shortcut = |h: &mut Harness, n: u8| {
            h.cx.update(|window, cx| h.view.update(cx, |v, cx| v.view_shortcut(n, window, cx)));
            h.cx.run_until_parked();
        };
        shortcut(&mut h, 2);
        assert_eq!(h.active(), ContentView::Diff, "⌃2 is View Diff");
        shortcut(&mut h, 3);
        assert_eq!(h.active(), ContentView::Editor, "⌃3 is Edit in Vim");
        shortcut(&mut h, 4);
        assert!(h.view.read_with(&h.cx, |v, _| v.shell_open()), "⌃4 toggles the shell");
        shortcut(&mut h, 1);
        assert_eq!(h.active(), ContentView::Agent, "⌃1 is the agent");
        shortcut(&mut h, 5);
        assert_eq!(h.active(), ContentView::Agent, "no fifth view");
        // Only the Vim pane's "no toast over me".
        assert_eq!(h.events(), vec![WorkspaceEvent::Toast(None)]);
    }

    #[gpui::test]
    fn a_long_title_wraps_in_the_panel(cx: &mut TestAppContext) {
        let mut h = open(cx);
        *h.ops.details.lock().unwrap() = Some(WorkspaceDetailsInfo {
            task: Some((
                "t-1".into(),
                "Desktop: a terminal pane sometimes can't scroll to the live bottom after a resize".into(),
            )),
            ..details_for_t1()
        });
        h.update(|v, cx| v.show("alpha", Some(working()), cx));
        h.draw();
        let title = h.cx.debug_bounds("workspace-title").unwrap();
        assert!(
            title.size.height > px(18.0 * 1.5),
            "the title takes more than one 18pt line: {title:?}"
        );
        assert!(title.size.width <= px(280.0));
    }

    #[gpui::test]
    fn the_header_follows_the_sidebar_row(cx: &mut TestAppContext) {
        let mut h = open(cx);
        h.update(|v, cx| v.show("alpha", Some(working()), cx));
        h.update(|v, cx| {
            v.update_row(Some(row("alpha", Some("t-1"), WorkspaceBadge::AwaitingPermission, false)), cx)
        });
        let header = h.view.read_with(&h.cx, |v, _| v.header()).unwrap();
        assert_eq!(header.state.label(), "Needs permission");
        assert_eq!(header.task_line().as_deref(), Some("t-1  Cold-start cache"));
        assert_eq!(h.sessions.attached().len(), 1, "a live agent is left alone");
    }

    #[gpui::test]
    fn an_idle_workspace_waits_for_a_session_and_launches_nothing(cx: &mut TestAppContext) {
        let mut h = open(cx);
        h.sessions.idle.lock().unwrap().push("demo/ws/alpha".into());
        *h.ops.details.lock().unwrap() = Some(WorkspaceDetailsInfo {
            branch: Some("main".into()),
            worktree: "/w/alpha".into(),
            ..WorkspaceDetailsInfo::default()
        });
        h.update(|v, cx| v.show("alpha", Some(row("alpha", None, WorkspaceBadge::Idle, false)), cx));
        assert_eq!(h.content_phase(), SessionPhase::Idle);
        assert!(h.ops().is_empty(), "selecting an idle workspace launches nothing");
        let header = h.view.read_with(&h.cx, |v, _| v.header()).unwrap();
        assert_eq!(header.task_line(), None);
        assert_eq!(header.location_line(), "hub · main");
        h.draw();
        // The reduced panel: back and where it lives.
        for selector in ["ws-back", "workspace-worktree", "ws-folder"] {
            assert!(h.cx.debug_bounds(selector).is_some(), "{selector} is drawn");
        }
        for selector in [
            "task-panel-status",
            "workspace-title",
            "ws-more",
            "ws-switch-agent",
            "ws-switch-diff",
            "ws-shell-toggle",
        ] {
            assert!(h.cx.debug_bounds(selector).is_none(), "{selector} is not drawn while idle");
        }
        let rows = h.view.read_with(&h.cx, |v, _| v.panel.rows().to_vec());
        assert_eq!(rows, [WsRow::Back, WsRow::Folder]);
        // The main area shows the idle placeholder.
        assert!(h.cx.debug_bounds("ws-panes").is_some());

        // An unrelated refresh (same row) doesn't retry.
        h.update(|v, cx| v.update_row(Some(row("alpha", None, WorkspaceBadge::Idle, false)), cx));
        assert!(h.sessions.attached().is_empty());

        // A dispatch started the agent: the row changes and the view attaches.
        h.sessions.idle.lock().unwrap().clear();
        h.update(|v, cx| v.update_row(Some(working()), cx));
        assert_eq!(h.content_phase(), SessionPhase::Live);
        assert_eq!(h.sessions.attached(), vec!["demo/ws/alpha"]);
        // And the panel grows the task, the switch and the shell.
        h.draw();
        assert!(h.cx.debug_bounds("ws-switch-agent").is_some());
        assert!(h.cx.debug_bounds("ws-shell-toggle").is_some());
    }

    #[gpui::test]
    fn an_idle_workspace_shows_its_page_without_the_panel(cx: &mut TestAppContext) {
        let mut h = open(cx);
        h.sessions.idle.lock().unwrap().push("demo/ws/alpha".into());
        *h.ops.details.lock().unwrap() = Some(WorkspaceDetailsInfo {
            branch: Some("main".into()),
            worktree: "/w/alpha".into(),
            ..WorkspaceDetailsInfo::default()
        });
        h.update(|v, cx| v.show("alpha", Some(row("alpha", None, WorkspaceBadge::Idle, false)), cx));
        assert!(!h.view.read_with(&h.cx, |v, _| v.has_panel()), "no task, no panel");
        h.draw();
        // The page (Figma 2174:851): the toolbar, a rule, the placeholder.
        let main = h.cx.debug_bounds("workspace-view").unwrap();
        let toolbar = h.cx.debug_bounds("workspace-toolbar").expect("the toolbar is drawn");
        let panes = h.cx.debug_bounds("ws-panes").unwrap();
        assert_eq!(toolbar.origin.y, main.origin.y);
        assert_eq!(toolbar.size.height, px(64.0), "8 + 28 + 4 + 16 + 8, as drawn");
        assert_eq!(panes.origin.y, toolbar.bottom() + px(1.0), "under the 1px rule");
        assert!(h.cx.debug_bounds("workspace-place").is_some());
        // Focus goes to the agent pane's view, as the chat's does.
        let target = h.view.read_with(&h.cx, |v, cx| v.focus_target(cx));
        let content = h.view.read_with(&h.cx, |v, cx| v.content.read(cx).focus_target(cx));
        assert_eq!(target, content);

        // The Shell button opens the user shell beside the placeholder.
        h.click("ws-shell-button");
        h.cx.run_until_parked();
        assert_eq!(h.ops(), vec![WorkspaceSessionOp::EnsureShell]);
        assert_eq!(h.shell_phase(), SessionPhase::Live);
        h.click("ws-shell-button");
        h.cx.run_until_parked();
        assert_eq!(h.ops(), vec![WorkspaceSessionOp::EnsureShell, WorkspaceSessionOp::CloseShell]);

        // A dispatch gives it a task: the panel, and no toolbar.
        h.sessions.idle.lock().unwrap().clear();
        h.update(|v, cx| v.update_row(Some(working()), cx));
        assert!(h.view.read_with(&h.cx, |v, _| v.has_panel()));
        h.draw();
        assert!(h.cx.debug_bounds("workspace-toolbar").is_none());
    }

    #[test]
    fn the_idle_toolbar_writes_home_as_a_tilde() {
        let home = shelbi_core::home_dir().unwrap().to_string_lossy().into_owned();
        assert_eq!(home_relative(&format!("{home}/Workspaces/wt/charlie")), "~/Workspaces/wt/charlie");
        #[cfg(windows)]
        assert_eq!(home_relative(&format!(r"{home}\Workspaces\wt")), r"~\Workspaces\wt");
        assert_eq!(home_relative("/srv/wt/charlie"), "/srv/wt/charlie");
        assert_eq!(home_relative(&format!("{home}x/wt")), format!("{home}x/wt"), "only the whole directory");
    }

    #[gpui::test]
    fn the_user_shell_opens_beside_the_agent_resizes_and_closes_with_the_view(
        cx: &mut TestAppContext,
    ) {
        let mut h = open(cx);
        h.update(|v, cx| v.show("alpha", Some(working()), cx));
        h.cx.update(|window, cx| h.view.update(cx, |v, cx| v.toggle_shell(window, cx)));
        h.cx.run_until_parked();
        assert_eq!(h.ops(), vec![WorkspaceSessionOp::EnsureShell]);
        assert_eq!(h.shell_phase(), SessionPhase::Live);
        assert_eq!(h.sessions.attached(), vec!["demo/ws/alpha", "demo/ws/alpha/shell"]);
        assert_eq!(h.content_phase(), SessionPhase::Live, "the agent stays attached");

        // Both panes are laid out side by side, split by the divider.
        h.draw();
        h.draw();
        let shell = h.cx.debug_bounds("ws-shell-pane").expect("the shell pane is drawn");
        let divider = h.cx.debug_bounds("ws-split-divider").expect("the divider is drawn");
        assert!(divider.origin.x < shell.origin.x);
        let before = h.view.read_with(&h.cx, |v, _| v.split.split.ratio());

        // Drag the divider left.
        let start = divider.center();
        let to = gpui::point(start.x - px(120.0), start.y);
        h.cx.simulate_mouse_down(start, MouseButton::Left, gpui::Modifiers::none());
        h.cx.simulate_mouse_move(to, Some(MouseButton::Left), gpui::Modifiers::none());
        h.cx.simulate_mouse_up(to, MouseButton::Left, gpui::Modifiers::none());
        h.draw();
        let after = h.view.read_with(&h.cx, |v, _| v.split.split.ratio());
        assert!(after < before, "the drag moved the split ({before} -> {after})");
        assert!(!h.view.read_with(&h.cx, |v, _| v.split.dragging));
        let moved = h.cx.debug_bounds("ws-split-divider").unwrap();
        assert!(moved.origin.x < divider.origin.x, "the divider follows the drag");

        // Leaving the view closes the shell.
        h.update(|v, cx| v.hide(cx));
        assert_eq!(h.ops(), vec![WorkspaceSessionOp::EnsureShell, WorkspaceSessionOp::CloseShell]);
        assert_eq!(h.shell_phase(), SessionPhase::Empty);
        assert!(!h.view.read_with(&h.cx, |v, _| v.shell_open()));
        assert_eq!(h.content_phase(), SessionPhase::Empty, "the agent detaches too");
    }

    #[gpui::test]
    fn the_agent_and_shell_sit_on_the_orchestrators_surface(cx: &mut TestAppContext) {
        // The orchestrator's chat paints `MAIN_AREA_SURFACE` (its own test
        // pins that); a workspace's terminals paint the same, so the main
        // area's background doesn't change between the two views.
        let mut h = open(cx);
        h.update(|v, cx| v.show("alpha", Some(working()), cx));
        h.cx.update(|window, cx| h.view.update(cx, |v, cx| v.toggle_shell(window, cx)));
        h.cx.run_until_parked();
        assert_eq!(h.shell_phase(), SessionPhase::Live);
        let surfaces = h.cx.update(|_, cx| {
            let v = h.view.read(cx);
            [&v.content, &v.shell].map(|pane| {
                let view = pane.read(cx);
                (view.surface(), view.pane().map(|p| p.read(cx).surface()))
            })
        });
        assert_eq!(
            surfaces,
            [(MAIN_AREA_SURFACE, Some(MAIN_AREA_SURFACE)); 2],
            "the agent's and the shell's views and live panes"
        );

        // The insets around the grid are the grid's color: the main area's
        // canvas, as around the orchestrator's.
        let theme = h.cx.update(|_, cx| Theme::of(cx));
        assert_eq!(theme.terminal_surface(MAIN_AREA_SURFACE), theme.canvas);
    }

    #[gpui::test]
    fn exiting_the_shell_closes_the_split(cx: &mut TestAppContext) {
        let mut h = open(cx);
        h.update(|v, cx| v.show("alpha", Some(working()), cx));
        h.cx.update(|window, cx| h.view.update(cx, |v, cx| v.toggle_shell(window, cx)));
        h.cx.run_until_parked();
        h.sessions
            .stream("demo/ws/alpha/shell")
            .unbounded_send(SessionEvent::Exited(shelbi_proto::Exited {
                code: Some(0),
                signal: None,
                reason: None,
            }))
            .unwrap();
        h.cx.run_until_parked();
        assert!(!h.view.read_with(&h.cx, |v, _| v.shell_open()));
        assert_eq!(h.shell_phase(), SessionPhase::Empty);
        assert_eq!(h.sessions.attached().len(), 2, "the shell isn't restarted");

        // Toggling it again starts a fresh one.
        h.cx.update(|window, cx| h.view.update(cx, |v, cx| v.toggle_shell(window, cx)));
        h.cx.run_until_parked();
        assert_eq!(h.shell_phase(), SessionPhase::Live);
    }

    #[gpui::test]
    fn a_shell_the_daemon_refuses_reports_why(cx: &mut TestAppContext) {
        let mut h = open(cx);
        *h.ops.fail_ops.lock().unwrap() = true;
        h.update(|v, cx| v.show("alpha", Some(working()), cx));
        h.cx.update(|window, cx| h.view.update(cx, |v, cx| v.toggle_shell(window, cx)));
        h.cx.run_until_parked();
        assert!(!h.view.read_with(&h.cx, |v, _| v.shell_open()));
        assert_eq!(
            h.view.read_with(&h.cx, |v, _| v.status_line.clone()).as_deref(),
            Some("couldn't open a shell: the daemon said no")
        );
    }

    /// `open`, its details saying View Diff is Shelbi's own.
    fn open_builtin(cx: &mut TestAppContext) -> Harness {
        let h = open(cx);
        h.ops.details.lock().unwrap().as_mut().unwrap().apps.builtin_diff = true;
        h
    }

    fn diff_up(h: &Harness) -> bool {
        h.view.read_with(&h.cx, |v, _| v.diff_on_show().is_some())
    }

    #[gpui::test]
    fn the_builtin_diff_replaces_the_pane_with_no_session(cx: &mut TestAppContext) {
        let mut h = open_builtin(cx);
        h.update(|v, cx| v.show("alpha", Some(row("alpha", Some("t-1"), WorkspaceBadge::Working, false)), cx));
        h.draw();
        let attached = h.sessions.attached().len();
        h.click("ws-switch-diff");
        h.draw();
        assert_eq!(h.active(), ContentView::Diff);
        assert!(diff_up(&h));
        assert!(h.cx.debug_bounds("diff-view").is_some(), "drawn in the left pane");
        assert!(h.ops().is_empty(), "nothing asked of the daemon");
        assert_eq!(h.sessions.attached().len(), attached, "no diff session");
        let target = h.view.read_with(&h.cx, |v, cx| v.diff_on_show().unwrap().read(cx).target().clone());
        assert_eq!(target.kind, shelbi_app::diff::TargetKind::Workspace);
        assert_eq!(target.workspace, "alpha");
        assert_eq!(target.task.as_deref(), Some("t-1"));
        // It takes the keys, and Esc hands them to the panel.
        h.draw();
        let in_diff = h.cx.update(|window, cx| h.view.read(cx).diff_with_focus(window, cx).is_some());
        assert!(in_diff, "asking for it hands it the keyboard");
        h.key("escape");
        h.draw();
        let in_panel = h.cx.update(|window, cx| h.view.read(cx).focus_handle(cx).is_focused(window));
        assert!(in_panel);
        // Back to the agent: its pane attaches again, and the diff keeps its place.
        h.click("ws-switch-agent");
        h.draw();
        assert_eq!(h.active(), ContentView::Agent);
        assert!(h.cx.debug_bounds("diff-view").is_none());
        assert!(h.sessions.attached().len() > attached);
        assert!(h.view.read_with(&h.cx, |v, _| v.diff.is_some()));
    }

    #[gpui::test]
    fn a_view_chord_off_the_diff_takes_the_keyboard_with_it(cx: &mut TestAppContext) {
        let mut h = open_builtin(cx);
        h.update(|v, cx| v.show("alpha", Some(row("alpha", Some("t-1"), WorkspaceBadge::Working, false)), cx));
        h.draw();
        h.click("ws-switch-diff");
        h.draw();
        let chord = |h: &mut Harness, n: u8| {
            h.cx.update(|window, cx| h.view.update(cx, |v, cx| v.view_shortcut(n, window, cx)));
            h.cx.run_until_parked();
            h.draw();
        };
        chord(&mut h, 1);
        assert_eq!(h.active(), ContentView::Agent);
        let in_agent = h.cx.update(|window, cx| h.view.read(cx).content.read(cx).contains_focus(window, cx));
        assert!(in_agent, "the keyboard follows to the agent's pane");
        chord(&mut h, 2);
        h.draw();
        let in_diff = h.cx.update(|window, cx| h.view.read(cx).diff_with_focus(window, cx).is_some());
        assert!(in_diff, "and back to the diff");
    }

    #[gpui::test]
    fn a_new_task_gets_a_new_diff(cx: &mut TestAppContext) {
        let mut h = open_builtin(cx);
        h.update(|v, cx| v.show("alpha", Some(row("alpha", Some("t-1"), WorkspaceBadge::Working, false)), cx));
        h.draw();
        h.click("ws-switch-diff");
        h.draw();
        let first = h.view.read_with(&h.cx, |v, _| v.diff_on_show().unwrap().entity_id());
        let mut details = h.ops.details.lock().unwrap().clone().unwrap();
        details.task = Some(("t-2".into(), "Next".into()));
        *h.ops.details.lock().unwrap() = Some(details);
        h.update(|v, cx| v.update_row(Some(row("alpha", Some("t-2"), WorkspaceBadge::Working, false)), cx));
        h.draw();
        let (second, task) = h.view.read_with(&h.cx, |v, cx| {
            let d = v.diff_on_show().expect("still showing a diff");
            (d.entity_id(), d.read(cx).target().task.clone())
        });
        assert_ne!(first, second);
        assert_eq!(task.as_deref(), Some("t-2"));
    }

    #[gpui::test]
    fn an_external_tool_keeps_its_session(cx: &mut TestAppContext) {
        let mut h = open(cx);
        h.update(|v, cx| v.show("alpha", Some(row("alpha", Some("t-1"), WorkspaceBadge::Working, false)), cx));
        h.draw();
        h.click("ws-switch-diff");
        h.draw();
        assert!(!diff_up(&h));
        assert_eq!(h.ops(), [WorkspaceSessionOp::Ensure { role: ReviewRole::Diff }]);
    }

    #[gpui::test]
    fn the_diff_switch_ensures_then_attaches_and_close_returns_to_the_agent(cx: &mut TestAppContext) {
        let mut h = open(cx);
        h.update(|v, cx| v.show("alpha", Some(working()), cx));
        h.update(|v, cx| v.select_view(ContentView::Diff, cx));
        assert_eq!(h.ops(), vec![WorkspaceSessionOp::Ensure { role: ReviewRole::Diff }]);
        assert_eq!(h.sessions.attached(), vec!["demo/ws/alpha", "demo/ws/alpha/diff"]);
        assert_eq!(h.content_phase(), SessionPhase::Live);

        h.draw();
        assert!(h.cx.debug_bounds("ws-close-content").is_some(), "the active diff has a ×");
        h.click("ws-close-content");
        assert_eq!(h.active(), ContentView::Agent);
        assert!(h.events().is_empty(), "the × stays in the workspace");
        assert_eq!(h.ops().last(), Some(&WorkspaceSessionOp::Close));
        assert_eq!(h.sessions.attached().last().map(String::as_str), Some("demo/ws/alpha"));
    }

    #[gpui::test]
    fn an_app_editor_opens_in_the_app_and_the_agent_stays(cx: &mut TestAppContext) {
        let mut h = open(cx);
        let mut details = details_for_t1();
        details.editor_name = "Zed".into();
        details.apps = shelbi_state::AppTools { editor: true, diff: false, ..Default::default() };
        *h.ops.details.lock().unwrap() = Some(details);
        h.update(|v, cx| v.show("alpha", Some(working()), cx));
        h.click("ws-switch-editor");
        assert_eq!(*h.ops.opened_apps.lock().unwrap(), vec![ReviewRole::Editor]);
        assert_eq!(h.active(), ContentView::Agent, "no editor pane: the agent stays");
        assert!(h.ops().is_empty(), "the daemon spawns no editor session");
        assert_eq!(h.sessions.attached(), vec!["demo/ws/alpha"]);
        // A toast says the app is on its way, named as the nav names it.
        let toasts = |h: &Harness| -> Vec<Option<Toast>> {
            h.events()
                .into_iter()
                .filter_map(|e| match e {
                    WorkspaceEvent::Toast(t) => Some(t),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(toasts(&h), vec![Some(Toast::launching_editor("Zed"))]);
        assert_eq!(h.view.read_with(&h.cx, |v, _| v.status_line.clone()), None);

        // The diff is still a pane.
        h.click("ws-switch-diff");
        assert_eq!(h.active(), ContentView::Diff);

        // A launch that fails replaces the toast with one saying why.
        *h.ops.fail_ops.lock().unwrap() = true;
        h.events.borrow_mut().clear();
        h.click("ws-switch-editor");
        assert_eq!(
            toasts(&h),
            vec![
                Some(Toast::launching_editor("Zed")),
                Some(Toast::editor_launch_failed("Zed", "Zed isn't installed")),
            ]
        );
        assert_eq!(h.view.read_with(&h.cx, |v, _| v.status_line.clone()), None);
    }

    #[gpui::test]
    fn a_pane_editor_takes_the_toast_down(cx: &mut TestAppContext) {
        let mut h = open(cx);
        h.update(|v, cx| v.show("alpha", Some(working()), cx));
        h.click("ws-switch-editor");
        assert_eq!(h.active(), ContentView::Editor, "Vim is a pane");
        assert!(
            h.events().contains(&WorkspaceEvent::Toast(None)),
            "a terminal editor never sits under a toast: {:?}",
            h.events()
        );
        assert!(
            !h.events().iter().any(|e| matches!(e, WorkspaceEvent::Toast(Some(_)))),
            "and it puts none up"
        );
    }

    #[gpui::test]
    fn a_tool_saved_in_settings_reaches_the_open_panel(cx: &mut TestAppContext) {
        let mut h = open(cx);
        h.update(|v, cx| v.show("alpha", Some(working()), cx));
        // Settings saved Zed (an app) as the editor.
        let mut details = details_for_t1();
        details.editor_name = "Zed".into();
        details.apps = shelbi_state::AppTools { editor: true, diff: false, ..Default::default() };
        *h.ops.details.lock().unwrap() = Some(details);
        h.update(|v, cx| v.tools_changed(cx));
        assert_eq!(
            h.view.read_with(&h.cx, |v, _| v.details.as_ref().map(|d| d.editor_name.clone())).as_deref(),
            Some("Zed")
        );
        h.click("ws-switch-editor");
        assert_eq!(*h.ops.opened_apps.lock().unwrap(), vec![ReviewRole::Editor], "Edit opens the app now");
        assert_eq!(h.active(), ContentView::Agent);
    }

    #[gpui::test]
    fn a_view_the_daemon_refuses_falls_back_to_the_agent(cx: &mut TestAppContext) {
        let mut h = open(cx);
        h.update(|v, cx| v.show("alpha", Some(working()), cx));
        *h.ops.fail_ops.lock().unwrap() = true;
        h.update(|v, cx| v.select_view(ContentView::Editor, cx));
        assert_eq!(h.active(), ContentView::Agent);
        assert_eq!(
            h.view.read_with(&h.cx, |v, _| v.status_line.clone()).as_deref(),
            Some("couldn't open view: the daemon said no")
        );
        assert_eq!(h.content_phase(), SessionPhase::Live);
    }

    #[gpui::test]
    fn switching_workspaces_closes_the_shell_and_retargets(cx: &mut TestAppContext) {
        let mut h = open(cx);
        h.update(|v, cx| v.show("alpha", Some(working()), cx));
        h.cx.update(|window, cx| h.view.update(cx, |v, cx| v.toggle_shell(window, cx)));
        h.cx.run_until_parked();
        h.update(|v, cx| v.show("bravo", Some(row("bravo", None, WorkspaceBadge::Idle, false)), cx));
        assert_eq!(h.ops().last(), Some(&WorkspaceSessionOp::CloseShell));
        assert!(!h.view.read_with(&h.cx, |v, _| v.shell_open()));
        assert_eq!(h.sessions.attached().last().map(String::as_str), Some("demo/ws/bravo"));
        let header = h.view.read_with(&h.cx, |v, _| v.header()).unwrap();
        assert_eq!(header.name, "bravo");
        assert_eq!(header.task_line(), None, "alpha's task never labels bravo");
    }

    #[gpui::test]
    fn a_remote_workspace_names_its_machine_and_recovers_from_an_ssh_drop(cx: &mut TestAppContext) {
        let mut h = open(cx);
        *h.ops.details.lock().unwrap() = Some(WorkspaceDetailsInfo {
            remote_address: Some("gpu:/w/alpha".into()),
            ..details_for_t1()
        });
        let remote = row("alpha", Some("t-1"), WorkspaceBadge::Working, true);
        h.update(|v, cx| v.show("alpha", Some(remote), cx));
        assert_eq!(h.content_phase(), SessionPhase::Live);
        let header = h.view.read_with(&h.cx, |v, _| v.header()).unwrap();
        assert_eq!(header.location_line(), "gpu (remote) · jlong/t-1");
        h.draw();
        // Full parity with a hub workspace: every view, the shell, and the
        // worktree row.
        for id in ["ws-switch-agent", "ws-switch-diff", "ws-switch-editor", "ws-shell-toggle", "ws-folder"] {
            assert!(h.cx.debug_bounds(id).is_some(), "{id} off the hub too");
        }

        // The diff and editor run there (ensured by the daemon on the
        // workspace's machine) and attach like a hub workspace's.
        h.update(|v, cx| v.select_view(ContentView::Diff, cx));
        assert_eq!(h.ops().last(), Some(&WorkspaceSessionOp::Ensure { role: ReviewRole::Diff }));
        assert_eq!(h.sessions.attached().last().map(String::as_str), Some("demo/ws/alpha/diff"));
        h.update(|v, cx| v.select_view(ContentView::Agent, cx));

        // Finder can't show a remote folder: the row copies `host:path`.
        h.click("ws-folder");
        assert!(h.ops.revealed.lock().unwrap().is_empty(), "nothing revealed locally");
        let clip = h.cx.read_from_clipboard().and_then(|c| c.text());
        assert_eq!(clip.as_deref(), Some("gpu:/w/alpha"));

        // The SSH connection under the relay dies: the stream ends, the
        // machine is unreachable for a while, then answers again.
        h.sessions.unreachable.lock().unwrap().push("demo/ws/alpha".into());
        h.sessions.drop_streams("demo/ws/alpha");
        h.cx.run_until_parked();
        assert_eq!(h.content_phase(), SessionPhase::Reconnecting(2));
        h.sessions.unreachable.lock().unwrap().clear();
        h.advance(Duration::from_secs(1));
        assert_eq!(h.content_phase(), SessionPhase::Live, "recovered on its own");
        assert_eq!(
            h.sessions.attached().last().map(String::as_str),
            Some("demo/ws/alpha"),
            "the agent, reattached in place"
        );
    }

    #[gpui::test]
    fn panel_keys_navigate_switch_and_go_back(cx: &mut TestAppContext) {
        let mut h = open(cx);
        h.update(|v, cx| v.show("alpha", Some(working()), cx));
        h.focus_panel();
        assert_eq!(
            h.view.read_with(&h.cx, |v, _| v.panel.selected_row()),
            Some(WsRow::Switch(ContentView::Agent)),
            "the agent is selected first"
        );
        h.key("down");
        h.key("enter");
        assert_eq!(h.active(), ContentView::Diff);
        assert_eq!(h.ops(), vec![WorkspaceSessionOp::Ensure { role: ReviewRole::Diff }]);
        assert_eq!(h.sessions.attached().last().map(String::as_str), Some("demo/ws/alpha/diff"));

        // Down twice more to the shell, and toggle it.
        h.key("j");
        h.key("j");
        h.key("space");
        assert!(h.view.read_with(&h.cx, |v, _| v.shell_open()));
        assert_eq!(h.ops().last(), Some(&WorkspaceSessionOp::EnsureShell));

        // `m` opens the task's detail.
        h.key("m");
        assert_eq!(h.events(), vec![WorkspaceEvent::OpenTask("t-1".into())]);

        // So does Enter on the More row, up past the branch and the worktree.
        for _ in 0..6 {
            h.key("k");
        }
        assert_eq!(h.view.read_with(&h.cx, |v, _| v.panel.selected_row()), Some(WsRow::More));
        h.key("enter");
        assert_eq!(
            h.events(),
            vec![WorkspaceEvent::OpenTask("t-1".into()), WorkspaceEvent::OpenTask("t-1".into())]
        );

        // Esc goes back.
        h.key("escape");
        assert_eq!(h.events().last(), Some(&WorkspaceEvent::Back));
    }

    #[gpui::test]
    fn tab_moves_to_the_agent_and_the_sidebar_chord_comes_back(cx: &mut TestAppContext) {
        let mut h = open(cx);
        h.update(|v, cx| v.show("alpha", Some(working()), cx));
        h.focus_panel();
        h.key("tab");
        let in_terminal = h.cx.update(|window, cx| {
            let v = h.view.read(cx);
            v.content.read(cx).contains_focus(window, cx)
        });
        assert!(in_terminal, "Tab hands the keys to the agent");
        assert_eq!(h.view.read_with(&h.cx, |v, _| v.focus), WsFocus::Content);
        h.focus_panel();
        assert_eq!(h.view.read_with(&h.cx, |v, _| v.focus), WsFocus::Panel);
    }

    #[gpui::test]
    fn q_closes_the_content_and_goes_back(cx: &mut TestAppContext) {
        let mut h = open(cx);
        h.update(|v, cx| v.show("alpha", Some(working()), cx));
        h.update(|v, cx| v.select_view(ContentView::Editor, cx));
        h.focus_panel();
        h.key("q");
        assert_eq!(h.ops().last(), Some(&WorkspaceSessionOp::Close));
        assert_eq!(h.active(), ContentView::Agent);
        assert_eq!(h.events(), vec![WorkspaceEvent::Back]);
    }

    #[gpui::test]
    fn panel_rows_click_like_the_header_buttons_did(cx: &mut TestAppContext) {
        let mut h = open(cx);
        h.update(|v, cx| v.show("alpha", Some(working()), cx));

        // The worktree reveals in Finder.
        h.click("ws-folder");
        assert_eq!(*h.ops.revealed.lock().unwrap(), vec!["/w/alpha".to_string()]);

        // More opens the task's detail (the window draws it).
        h.click("ws-more");
        assert_eq!(h.events(), vec![WorkspaceEvent::OpenTask("t-1".into())]);

        // The editor switch, then the agent.
        h.click("ws-switch-editor");
        assert_eq!(h.active(), ContentView::Editor);
        assert_eq!(h.sessions.attached().last().map(String::as_str), Some("demo/ws/alpha/editor"));
        h.click("ws-switch-agent");
        assert_eq!(h.active(), ContentView::Agent);
        assert_eq!(h.sessions.attached().last().map(String::as_str), Some("demo/ws/alpha"));

        // The shell toggles on and off.
        h.click("ws-shell-toggle");
        assert!(h.view.read_with(&h.cx, |v, _| v.shell_open()));
        h.draw();
        assert!(h.cx.debug_bounds("ws-shell-pane").is_some());
        h.click("ws-shell-toggle");
        assert!(!h.view.read_with(&h.cx, |v, _| v.shell_open()));
        assert_eq!(h.ops().last(), Some(&WorkspaceSessionOp::CloseShell));

        // Back.
        h.click("ws-back");
        let events = h.events();
        // A view clicked hands its content the keys (`nav-click-focuses-content`).
        assert!(events.contains(&WorkspaceEvent::Focused), "{events:?}");
        // The Vim pane takes any toast down.
        assert!(events.contains(&WorkspaceEvent::Toast(None)), "{events:?}");
        let rest: Vec<_> = events
            .into_iter()
            .filter(|e| !matches!(e, WorkspaceEvent::Focused | WorkspaceEvent::Toast(None)))
            .collect();
        assert_eq!(rest, vec![WorkspaceEvent::OpenTask("t-1".into()), WorkspaceEvent::Back]);
    }

    #[gpui::test]
    fn the_editor_row_names_the_resolved_editor(cx: &mut TestAppContext) {
        let mut h = open(cx);
        h.update(|v, cx| v.show("alpha", Some(working()), cx));
        let (agent, editor) = h.view.read_with(&h.cx, |v, _| {
            let header = v.header().unwrap();
            let editor = v.current_details().map(|d| d.editor_name.clone()).unwrap();
            (header.agent.unwrap(), editor)
        });
        assert_eq!(ContentView::Agent.label(&agent, &editor), "Developer");
        assert_eq!(ContentView::Editor.label(&agent, &editor), "Edit in Vim");
    }
}
