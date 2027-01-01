//! The root view of a Shelbi window: the sidebar | main area split.
//!
//! A window shows one project at a time and switches projects in place
//! (`dt-switch-project-in-window`): the project tabs across its top
//! (`project-tabs`), the palette, the File menu and a
//! notification click all retarget the current window rather than opening
//! another. File ▸ New Window (⌘⇧N) opens a second window, which
//! switches on its own; two windows may show the same project and share its
//! feed ([`crate::feeds`]). [`Shell`] keeps the open windows and their slots.
//!
//! A window owns its project's `shelbi_app::nav::ClientState`, the source of
//! truth for what the main area shows, where keyboard focus sits and the
//! sidebar width (the sidebar's selected row is derived from what the main
//! area shows, `dt-back-syncs-sidebar`); its sidebar model, fed by the project's
//! shared [`ProjectFeed`](crate::refresh::ProjectFeed); and its persisted
//! [`WindowState`] (per window slot, so a window keeps its frame across
//! switches).
//!
//! A switch tears the window's project-bound views down (chat, board,
//! activity, machines, review and workspace panels, their sessions, the feed
//! subscription), saving where the outgoing project was left
//! ([`ProjectViewState`]), and paints the target's prefetched sidebar skeleton
//! on the next frame with its own saved view state. The heavy part (building
//! the main area's view and attaching its sessions) waits for that frame to be
//! drawn ([`SwitchHold`]), the way a panel's content waits for its push
//! (`dt-instant-panel-push`). Quitting the project a window shows switches it
//! to another open project, or to the empty-state chooser.
//!
//! The tab bar's `+` opens a New tab (`new-tab-launch`): no project, the
//! launch screen in place of the sidebar and the main area
//! ([`crate::views::launch::LaunchView::in_tab`]). What is picked there
//! becomes that tab ([`new_tab_chose`]): a project opens in its place, one
//! already open elsewhere comes up there instead and the New tab goes.
//!
//! The app's first window runs bootstrap (`crate::platform`: the login
//! environment, finding the CLI, starting the daemon, the version check) and
//! shows its progress and failure screens until it is `Ready`; the `Ready`
//! result is kept in [`Shell`], so every later window (File ▸ New Window)
//! skips straight to the shell. The shell's first frame paints the target project's
//! chrome from memory (its prefetched config skeleton, else the bare skeleton)
//! and never waits on disk, git, SSH or the daemon: the feed's first snapshot
//! replaces it, and bringing up the project's orchestrator runs on the
//! background executor through the CLI bootstrap found.
//!
//! The Orchestrator nav row (the view the window opens on) routes the main
//! area to the Chat view ([`ChatView`], `dt-chat-view`): the orchestrator's
//! session in a full-height terminal, attached while shown and detached while
//! another view is. While its terminal holds focus, the window takes the
//! global chords (the focus moves and the palette chords, Ctrl+Space and
//! Cmd+K included) in the capture phase, so they never reach the session.
//!
//! A workspace row routes the main area to the Workspace view
//! ([`WorkspaceView`], `dt-workspace-view`): its agent's terminal, full
//! height, with the user's shell beside it on demand. Its panel (status,
//! task, branch, worktree, machine, the view switch and the Shell toggle)
//! takes the sidebar's column with the same push as a review's
//! (`dt-workspace-sidebar`) while the workspace works a task; its Back
//! returns to the view the workspace was opened over. An idle workspace (no
//! task) pushes nothing: the sidebar stays and the main area shows its idle
//! page (`dt-figma-terminal-screens`). Going from a workspace to a review, or back, passes through
//! the sidebar. Like the chat, its terminals give the window the global
//! chords.
//!
//! A review row (or the palette's `review:<id>`) opens the Review view
//! ([`ReviewView`], `dt-review-view`): the native review panel takes the
//! sidebar's column (`dt-review-replaces-sidebar`, as in the TUI) and the
//! main area shows the review agent's chat, or its diff or editor. Going in
//! and coming back out push between the two in that column
//! ([`column_swap`]: a slide and fade, a crossfade under Reduce Motion). A
//! queued review asks which free slot to load it onto first; the daemon
//! loads it, and its `ReviewOpened` opens the view. Leaving the review
//! returns to the view the main area showed before it, with the sidebar as
//! it was (scroll, collapsed) and keys on it, its selection on that view's
//! row.
//!
//! The Issues nav row routes the main area to the native board
//! ([`IssuesView`], `dt-issues-board`), built for the window's project the
//! first time it is shown, and rebuilt for the new project after a switch.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use futures::StreamExt;
use gpui::{
    actions, div, prelude::*, px, AnyWindowHandle, App, Bounds, Context, CursorStyle, Entity,
    FocusHandle, Global, KeyDownEvent, MouseButton, MouseDownEvent, PromptLevel, ScrollHandle,
    SharedString, Subscription, Task, TitlebarOptions, Window, WindowBounds, WindowHandle,
    WindowId, WindowOptions,
};
use shelbi_app::add_project_wizard::Origin;
use shelbi_app::command::{EditItem, ProjectItem};
use shelbi_app::nav::{ClientState, Focus, View};
use shelbi_app::overlay::error_log::Viewer;
use shelbi_app::changelog::ChangelogEntryView;
use shelbi_app::overlay::palette::ProjectEntry as PaletteProject;
use shelbi_app::overlay::palette_search::{issue_docs, IssueDoc, PaletteSearch, SearchCorpus};
use shelbi_app::panes::Page;
use shelbi_app::review::{Decision, LoadStep, ReviewDecisions, ReviewInfo, ReviewLoader};
use shelbi_app::state_write::StateWrite;
use shelbi_app::view::{SidebarModel, SidebarTarget};
use shelbi_app::{CommandKind, CommandRegistry, EditTarget, Mutation};
use shelbi_proto::control::DetachSelector;
use shelbi_state::DesktopNotifications;

use crate::platform::version::APP_VERSION;
use crate::platform::control::{self, LinkState};
use crate::platform::{
    relaunch, Bootstrap, BootstrapEvent, BootstrapState, Failure, Ready, SystemPlatform,
};
use crate::project_tabs::{is_project_tab, is_shell_tab, tab_id, tab_key, ProjectTabs, NEW_TAB};
use crate::views::launch::{LaunchView, OpenShell};
use crate::views::shell_tab::ShellTab;
use shelbi_app::launch::shell::{ShellPlace, ShellSpec};
use crate::views::bootstrap::{self as boot_view, ScreenAction};
use crate::views::machine_switcher;
use crate::views::name_field::NamePlace;
use crate::views::tab_bar::{self, TabBarProps};
use crate::views::chat::{ChatDeps, ChatEvent, ChatView};
use crate::views::orchestrator_switch::{agent_header, SwitchEvent, SwitchPanel};
use shelbi_app::orchestrator_switch::Target as SwitchTarget;
use crate::views::onboarding::{OnboardingEvent, OnboardingView};
#[cfg(test)]
use shelbi_app::view::OnboardingStep;
use crate::views::update::{self as update_view, UpdateState};
use crate::views::workspace_dialog::{Body as DialogBody, WorkspaceDialog, WorkspaceDialogEvent};
use crate::views::connect_remote::{ConnectDialog, ConnectEvent};
use crate::views::remote_session::RemotePick;
use crate::views::feedback::{FeedbackDialog, FeedbackEvent};
use crate::views::sim_setup::{SimSetupDialog, SimSetupEvent};
use crate::views::new_task::{NewTaskDialog, NewTaskEvent};
use shelbi_app::settings::workspaces::Intent;
use shelbi_state::keymap::{
    GlobalAction, Key, Keymaps, SidebarAction,
};

use crate::assets::{heroicon, icons};
use crate::commands::{self, CommandHost};
use crate::feeds::{FeedHub, FeedSubscription};
use shelbi_app::launch::link::sign_in_refused;
use shelbi_app::launch::remote::{RemoteConnector, RemoteError, RemoteSession};
use shelbi_app::launch::{HostLink, RemoteListing, RemoteTab};
use shelbi_app::session::remote::RemoteSessionConnector;
use shelbi_app::source::{ProjectHandle, ProjectKey, ProjectSource};
use crate::elements::edge_drag;
use crate::elements::terminal::{ResizeHold, TerminalSettings};
use crate::elements::window_controls;
use crate::keys::{
    chord_from_keystroke, font_zoom, is_new_tab, is_new_window, nav_chord, overlay_chord, paste_chords, NavChord,
};
use crate::machine_registry::{MachineEvent, MachineRegistry};
use crate::machine_tabs::{self, Away, MachineTabs};
use shelbi_app::launch::machines::{Dot, MachineId, MachineStatus};
use crate::menus;
use crate::notify;
use crate::panes::header::PaneHeader;
use crate::projects::{self, Catalog, ProjectEntry};
use crate::refresh::{ControlWatcher, DaemonLink, FeedEvent, SessionNoticeKind};
use crate::theme::card::{self, BandShape, Rounded};
use crate::theme::motion::{self, SharedTrack, SlideTrack};
use crate::theme::style;
use crate::theme::surface::{self, Surfaces};
use crate::theme::{self, Hue, Theme};
use crate::views::activity::{ActivityEvent, ActivityView};
use crate::views::activity_reader::ActivityReader;
use crate::views::column_swap::{self, ColumnSwap, Layer, Motion, Occupant};
use crate::views::sidebar_reveal::{self, SidebarReveal};
use crate::views::issues::{IssuesEvent, IssuesView};
use crate::views::pane_session::MainShows;
use crate::views::session_view::{SessionDeps, SessionView, SessionViewEvent};
use crate::views::jobs_reminders::{JobsRemindersEvent, JobsRemindersView, Segment};
use crate::views::machines::{MachinesEvent, MachinesView};
use crate::views::changelog::{ChangelogEvent, ChangelogView};
use crate::views::docs::{DocsEvent, DocsView};
use crate::views::diff_view::DiffKeys;
use crate::views::result_review::{ResultEvent, ResultReviewView};
use crate::views::review::{ReviewDeps, ReviewEvent, ReviewOps, ReviewView};
use crate::views::overlay::{self, ActiveOverlay, OverlayEvent, OverlayHost};
use crate::views::workspace::{WorkspaceDeps, WorkspaceEvent, WorkspaceView};
use crate::views::settings::{SettingsEvent, SettingsView};
use crate::views::settings_nav::{self, PageLook, PageSet, SettingsNav, SettingsPage};
use crate::views::sidebar::{self, SidebarEvent, SidebarHost, SidebarProps};
use crate::window_state::{self, DisplayRef, DocsKeys, Frame, LaunchWindow, ProjectViewState, WindowSession, WindowState};
use crate::theme::style::{Type, Typography};

actions!(
    shelbi_window,
    [
        /// Show or hide the sidebar (⌃⌘S, the macOS "Show Sidebar" shortcut).
        ToggleSidebar,
        /// Open the settings view (⌘,).
        OpenSettings,
        /// Close this window (⌘W). Its project keeps running.
        CloseWindow,
    ]
);

const DEFAULT_WIDTH: f32 = 1200.0;
const DEFAULT_HEIGHT: f32 = 800.0;
/// Shown while the project's orchestrator comes up.
const STARTUP_STATUS: &str = "Starting the orchestrator…";
/// The client's quit as the Linux palette lists it, apart from the
/// registry's Quit Shelbi, which ends every session.
const CLIENT_QUIT_LABEL: &str = "Quit (agents keep running)";
/// How far a new window sits off the one it was opened from.
const CASCADE: f32 = 28.0;
/// How wide the grab room along the task pane's left edge is.
pub(crate) const RESIZE_GRAB: f32 = 5.0;
/// The title of a window with no project (the empty-state chooser).
const CHOOSER_TITLE: &str = "Shelbi";
/// How often an open palette takes the search hits that landed.
const PALETTE_POLL: std::time::Duration = std::time::Duration::from_millis(30);

/// App-wide shell state: the open windows (each in its slot), the
/// attached-client id, the control-socket watcher feeds register with,
/// bootstrap's result once a window has reached it, and the window slots
/// ([`WindowSession`]) a launch restores.
#[derive(Default)]
pub struct Shell {
    windows: Vec<OpenWindow>,
    pub client_id: String,
    pub control: Option<ControlWatcher>,
    ready: Option<Ready>,
    session: WindowSession,
    /// Bumped per session change; a save writes only the newest.
    session_generation: u64,
    /// The newest of them on disk.
    session_saved: launch_host::SavedGeneration,
    /// What the next launch brings back is settled: the app is quitting, and
    /// neither the tabs nor the slots follow what closes on the way
    /// ([`launch_host::settle_session`]).
    settled: bool,
    /// The slots closed with other windows still open, and when: a logout
    /// closes them one by one ([`launch_host::last_window_closed`]).
    just_closed: Vec<(usize, Instant)>,
    /// Whether the session and view states are saved to disk (the app's
    /// shell; a test's default one saves nothing).
    persist: bool,
    /// Whether this launch neither restores nor keeps the window session:
    /// Settings ▸ General ▸ Restore previous session on launch off, read at
    /// launch (`restore-session`). Then the window slots are never written,
    /// so what was saved stays as it was, and quitting ends the shell tabs
    /// nothing will bring back. (Stored as its inverse so a default `Shell`
    /// restores.)
    fresh: bool,
    /// What ends each window's shell-tab panes, for a window closed while
    /// others stay open (its slot isn't reopened, so its shell tabs never
    /// come back): `sp-desktop-restore`.
    shell_ends: HashMap<WindowId, Vec<crate::panes::EndSession>>,
    /// Test seam: windows open inert (no bootstrap, feed or disk reads).
    #[cfg(test)]
    inert_windows: bool,
}

/// An open window and the slot its frame is saved in.
#[derive(Debug, Clone, Copy)]
struct OpenWindow {
    handle: WindowHandle<ShelbiWindow>,
    slot: usize,
}

impl Global for Shell {}

impl Shell {
    /// This launch with Restore previous session on launch `restore`.
    pub fn restoring(mut self, restore: bool) -> Self {
        self.fresh = !restore;
        self
    }

    pub fn new(client_id: String, control: Option<ControlWatcher>, session: WindowSession) -> Self {
        Shell {
            windows: Vec::new(),
            client_id,
            control,
            ready: None,
            session,
            session_generation: 0,
            session_saved: Default::default(),
            settled: false,
            just_closed: Vec::new(),
            persist: true,
            fresh: false,
            shell_ends: HashMap::new(),
            #[cfg(test)]
            inert_windows: false,
        }
    }
}

/// The app's attached-client id (a fresh one before the shell exists).
pub fn client_id(cx: &App) -> String {
    cx.try_global::<Shell>()
        .map(|s| s.client_id.clone())
        .unwrap_or_else(shelbi_client::fresh_client_id)
}

/// Bootstrap reached Shelbi outside a project window (the first launch's
/// setup): windows opened from now on reuse it instead of bootstrapping.
pub fn share_ready(ready: Ready, cx: &mut App) {
    shelbi_orchestrator::simulators::also_beside(&ready.cli.path);
    if cx.has_global::<Shell>() {
        cx.global_mut::<Shell>().ready = Some(ready);
    }
}

/// The CLI the app runs, once bootstrap found it, and whether a terminal
/// finds it by name (`Ready::on_login_path`).
pub fn running_cli(cx: &App) -> Option<(std::path::PathBuf, bool)> {
    let ready = cx.try_global::<Shell>()?.ready.as_ref()?;
    Some((ready.cli.path.clone(), ready.on_login_path))
}

/// The `shelbi` discovery finds with no `desktop.cli_path`, as bootstrap
/// found it at launch (`Ready::automatic`): `None` before bootstrap is
/// ready, or when nothing was found.
pub fn automatic_cli(cx: &App) -> Option<std::path::PathBuf> {
    cx.try_global::<Shell>()?.ready.as_ref()?.automatic.clone()
}

/// The shared bootstrap result, once one is (tests).
#[cfg(test)]
pub fn shared_ready(cx: &App) -> Option<Ready> {
    cx.try_global::<Shell>().and_then(|s| s.ready.clone())
}

/// Open the windows a launch restores (`window_state::launch_plan`). One that
/// comes back opens its tabs' projects again (`app_launch.rs`).
pub fn open_launch_windows(plan: Vec<LaunchWindow>, cx: &mut App) {
    for w in plan {
        let opened = match &w.project {
            // A window left on another machine's project opens at once, its
            // host opening in that tab (`mixed-host-tabs`).
            Some(project) => open_window_on(project, None, w.slot, w.state, None, cx),
            // One left on a shell tab opens on no project; its shell tabs
            // come back and the one it showed is selected again
            // (`restore-session`).
            None => open_window_as(Opening::Blank, w.slot, w.state, None, cx),
        };
        if let Some(handle) = opened.filter(|_| w.restored) {
            let _ = handle.update(cx, |w, _, cx| w.restore_projects(cx));
        }
    }
}

/// The open Shelbi windows, in the order they opened.
fn shelbi_windows(cx: &App) -> Vec<WindowHandle<ShelbiWindow>> {
    cx.try_global::<Shell>()
        .map(|s| s.windows.iter().map(|w| w.handle).collect())
        .unwrap_or_default()
}

/// The catalog's liveness moved (a project opened, closed, or started or
/// stopped working: [`Catalog::watch_changes`]): bring every window's tabs in
/// line and repaint them, so each dot shows it.
pub fn liveness_changed(cx: &mut App) {
    for handle in shelbi_windows(cx) {
        let _ = handle.update(cx, |w, _, cx| {
            w.sync_tabs(cx);
            cx.notify();
        });
    }
}

/// Bring every window's tabs in line with the catalog's open set.
fn sync_every_windows_tabs(cx: &mut App) {
    for handle in shelbi_windows(cx) {
        let _ = handle.update(cx, |w, _, cx| w.sync_tabs(cx));
    }
}

/// The frontmost Shelbi window: the key one, else the top of the platform's
/// window stack, else the first opened.
fn frontmost(cx: &App) -> Option<WindowHandle<ShelbiWindow>> {
    frontmost_of(shelbi_windows(cx), cx)
}

fn frontmost_of(ours: Vec<WindowHandle<ShelbiWindow>>, cx: &App) -> Option<WindowHandle<ShelbiWindow>> {
    let find = |any: AnyWindowHandle| {
        ours.iter()
            .find(|h| h.window_id() == any.window_id())
            .copied()
    };
    cx.active_window()
        .and_then(find)
        .or_else(|| cx.window_stack()?.into_iter().find_map(find))
        .or_else(|| ours.first().copied())
}

/// The windows showing `project` on this machine, in the order they opened.
/// `me`, the window asking (mid-update, so it can't be read), counts as
/// showing it.
fn windows_showing(project: &str, me: Option<WindowId>, cx: &App) -> Vec<WindowHandle<ShelbiWindow>> {
    windows_showing_key(&ProjectKey::local(project), me, cx)
}

/// The windows showing `key` (a project here or on another machine), in the
/// order they opened; `me` counts as showing it.
fn windows_showing_key(key: &ProjectKey, me: Option<WindowId>, cx: &App) -> Vec<WindowHandle<ShelbiWindow>> {
    shelbi_windows(cx)
        .into_iter()
        .filter(|h| Some(h.window_id()) == me || h.read(cx).is_ok_and(|w| w.shows_key(key)))
        .collect()
}

/// The tabs other windows than `me` have on `machine`: theirs when they
/// are on it, and their set parked for it when they're away (two windows
/// don't share a tab).
fn tabbed_on(machine: &MachineId, me: Option<WindowId>, cx: &App) -> Vec<String> {
    shelbi_windows(cx)
        .into_iter()
        .filter(|h| Some(h.window_id()) != me)
        .filter_map(|h| h.read(cx).ok())
        .flat_map(|w| {
            let tabs = if &w.machine == machine {
                w.tabs.order().to_vec()
            } else {
                w.away.get(machine).map(|set| set.tabs.order().to_vec()).unwrap_or_default()
            };
            tabs
        })
        .collect()
}

/// The frontmost window on `machine`, if any.
fn window_on(machine: &MachineId, cx: &App) -> Option<WindowHandle<ShelbiWindow>> {
    let on: Vec<_> = shelbi_windows(cx)
        .into_iter()
        .filter(|h| h.read(cx).is_ok_and(|w| &w.machine == machine))
        .collect();
    frontmost_of(on, cx)
}

/// The window holding a tab for `key`'s project, if any (the first opened).
fn window_with_tab(key: &ProjectKey, cx: &App) -> Option<WindowHandle<ShelbiWindow>> {
    let id = tab_id(key);
    shelbi_windows(cx)
        .into_iter()
        .find(|h| h.read(cx).is_ok_and(|w| w.tabs.contains(&id)))
}

/// Another window on `project`, cascaded off the frontmost one
/// ([`cascade_off_frontmost`]). `None` when the window couldn't open
/// (logged).
pub fn open_new_window(project: &str, cx: &mut App) -> Option<WindowHandle<ShelbiWindow>> {
    let (slot, state, bounds) = cascade_off_frontmost(cx);
    open_window(project, slot, state, bounds, cx)
}

/// File ▸ New Window (⌘N): another window whose only tab is a New tab on the
/// launch screen, on `machine` (the window it was asked from: plan 5.1, a
/// remote window's New Window is on that remote), cascaded off the
/// frontmost one ([`cascade_off_frontmost`]), whatever that one shows. A
/// pick there lands as one on any New tab does ([`new_tab_chose`]). It opens
/// on the app's [`Ready`] that [`Shell`] keeps, as every later window does:
/// no second bootstrap. `None` when the window couldn't open (logged).
pub fn open_new_tab_window(machine: &MachineId, cx: &mut App) -> Option<WindowHandle<ShelbiWindow>> {
    let (slot, mut state, bounds) = cascade_off_frontmost(cx);
    state.machine = machine.host().map(str::to_string);
    let handle = open_window_as(Opening::Blank, slot, state, bounds, cx)?;
    let _ = handle.update(cx, |w, window, cx| {
        w.open_new_tab(window, cx);
        window.activate_window();
    });
    Some(handle)
}

/// This Mac's name in the machine switcher (its short host name, read
/// once).
fn this_mac() -> &'static str {
    THIS_MAC.get_or_init(shelbi_app::launch::machines::local_name)
}

/// This Mac's name, once read ([`this_mac`]). A visual check sets it first
/// (`mac1`, as the mockups name it).
pub(crate) static THIS_MAC: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Where a new window opens: the lowest free slot, and a frame cascaded off
/// the frontmost window (on its display, taking its sidebar width and
/// collapse). No frame when no window is open (the slot's saved one, else
/// centered).
fn cascade_off_frontmost(cx: &mut App) -> (usize, WindowState, Option<Bounds<gpui::Pixels>>) {
    let mut state = WindowState::default();
    let mut cascade = None;
    if let Some(from) = frontmost(cx) {
        let _ = from.update(cx, |w, window, cx| {
            state.sidebar_width = w.window_state.sidebar_width;
            state.sidebar_collapsed = w.window_state.sidebar_collapsed;
            state.task_pane_width = w.window_state.task_pane_width;
            cascade = Some(window.window_bounds().get_bounds());
            state.display = window_display(window, cx);
        });
    }
    let taken: Vec<usize> = cx
        .try_global::<Shell>()
        .map(|s| s.windows.iter().map(|w| w.slot).collect())
        .unwrap_or_default();
    let slot = WindowSession::free_slot(&taken);
    let bounds = cascade.map(|mut b| {
        b.origin.x += px(CASCADE);
        b.origin.y += px(CASCADE);
        b
    });
    (slot, state, bounds)
}

/// A project picked on the launch window: the window already showing it
/// comes up, else a new window opens on it.
pub fn open_project_window(slug: &str, cx: &mut App) {
    if let Some(handle) = windows_showing(slug, None, cx).first().copied() {
        let _ = handle.update(cx, |_, window, _| window.activate_window());
        crate::views::launch::project_window_opened(cx);
        return;
    }
    if open_new_window(slug, cx).is_some() {
        cx.activate(true);
    }
}

/// The Add Project wizard created `slug` and the user pressed Okay (the
/// wizard has re-read the catalog first): it opens on its Orchestrator. A
/// window already showing it (an earlier Okay got that far) comes up, else
/// the window the wizard was opened from switches to it, else (the first
/// launch, or that window has since closed) a new window opens on it. Where
/// a project with this id was left before doesn't come back. An error leaves
/// everything as it was, for the wizard to show and try again.
pub fn open_added_project(slug: &str, from: Option<WindowHandle<ShelbiWindow>>, cx: &mut App) -> Result<(), String> {
    let catalog = cx.try_global::<Catalog>().cloned();
    if let Some(catalog) = &catalog {
        if !catalog.lists(slug) {
            return Err(format!("Shelbi can’t find the project “{slug}” yet."));
        }
        catalog.forget_view(&ProjectKey::local(slug));
    }
    let shown = windows_showing(slug, None, cx).into_iter().next();
    for handle in shown.into_iter().chain(from) {
        if handle.update(cx, |w, window, cx| w.project_added(slug, window, cx)).is_ok() {
            return Ok(());
        }
    }
    let handle = open_new_window(slug, cx).ok_or_else(|| format!("Shelbi couldn’t open a window for “{slug}”."))?;
    handle
        .update(cx, |w, window, cx| w.project_added(slug, window, cx))
        .map_err(|e| e.to_string())
}

/// A clicked notification (`ms-machine-scope`, plan 6.3). A remote
/// project's notices name it as `host:project`, a tab id; it goes, in turn:
///
/// 1. to a window showing its project, which comes up as it is and opens
///    the item;
/// 2. else to a window on its machine with its tab, which switches to it;
/// 3. else to a window with its tab waiting in its away set: that window
///    switches to the project's machine, then to the tab;
/// 4. else, for a project here, to the frontmost window on this Mac (the
///    frontmost window of all switching home when none is on it); for one
///    on another machine, to a new window on that machine (over the
///    registry's held link, else connecting). A window on that machine
///    without the tab is left as it is.
pub fn open_notice_tag(tag: &str, cx: &mut App) {
    let Some((id, target)) = notify::parse_tag(tag) else {
        return;
    };
    let Some(handle) = notice_window(&id, cx) else {
        return;
    };
    let key = tab_key(&id);
    let _ = handle.update(cx, |this, window, cx| {
        window.activate_window();
        this.ask_for(&key, cx);
        // Shown already, or its tab opening (a new window on a host still
        // connecting): nothing to switch.
        if !this.shows(&id) {
            this.switch_to_key(&key, window, cx);
        }
        this.open_notice(target, window, cx);
    });
}

/// The window a notice for project `id` (a tab id) goes to, opening one when
/// no window fits ([`open_notice_tag`]'s order). `None` when none could open.
fn notice_window(id: &str, cx: &mut App) -> Option<WindowHandle<ShelbiWindow>> {
    let key = tab_key(id);
    let machine = MachineId::from_host(key.host());
    let on_it = |h: &WindowHandle<ShelbiWindow>, cx: &App, f: &dyn Fn(&ShelbiWindow) -> bool| {
        h.read(cx).is_ok_and(|w| w.machine == machine && f(w))
    };
    let windows = shelbi_windows(cx);
    if let Some(showing) = windows.iter().find(|h| on_it(h, cx, &|w| w.shows_id(id))) {
        return Some(*showing);
    }
    if let Some(tabbed) = windows.iter().find(|h| on_it(h, cx, &|w| w.tabs.contains(id))) {
        return Some(*tabbed);
    }
    let parked = windows
        .iter()
        .find(|h| h.read(cx).is_ok_and(|w| w.away.get(&machine).is_some_and(|set| set.tabs.contains(id))));
    if let Some(parked) = parked {
        return Some(*parked);
    }
    if machine.is_local() {
        if let Some(front) = window_on(&machine, cx).or_else(|| frontmost(cx)) {
            return Some(front);
        }
    }
    let (slot, state, bounds) = cascade_off_frontmost(cx);
    let host = key
        .host()
        .and_then(|host| crate::machine_registry::try_registry(cx)?.remote(host).cloned());
    open_window_on(&key, host, slot, state, bounds, cx)
}

/// Open a window on `key`'s project in `slot` ([`open_window`]'s placement).
/// One on another machine opens over its `host` when the caller has it open;
/// else the window opens at once, its host opening in the project's tab.
fn open_window_on(
    key: &ProjectKey,
    host: Option<RemoteWindow>,
    slot: usize,
    state: WindowState,
    bounds: Option<Bounds<gpui::Pixels>>,
    cx: &mut App,
) -> Option<WindowHandle<ShelbiWindow>> {
    match (key.host(), host) {
        (None, _) => open_window(&key.name, slot, state, bounds, cx),
        (Some(_), Some(mut remote)) => {
            let handle = remote.handle_for(&key.name);
            open_window_with(handle, Some(remote), slot, state, bounds, cx)
        }
        (Some(_), None) => {
            let handle = open_window_as(Opening::Blank, slot, state, bounds, cx)?;
            let key = key.clone();
            let _ = handle.update(cx, |w, window, cx| w.switch_to_key(&key, window, cx));
            Some(handle)
        }
    }
}

/// Open a window on `project` in `slot`: at `bounds` when given (a cascade),
/// else at the slot's saved frame, else centered; on the state's display when
/// it's attached, else the primary one.
fn open_window(
    project: &str,
    slot: usize,
    state: WindowState,
    bounds: Option<Bounds<gpui::Pixels>>,
    cx: &mut App,
) -> Option<WindowHandle<ShelbiWindow>> {
    open_window_with(shelbi_orchestrator::source::local_handle(project), None, slot, state, bounds, cx)
}

/// What a window opens on: a project (on this machine, or with a remote,
/// another's), or nothing yet (a New tab's window).
enum Opening {
    Project(Box<(ProjectHandle, Option<RemoteWindow>)>),
    Blank,
}

/// What was picked on a New tab's launch screen.
enum NewTabChoice {
    /// A project on the window's machine (this Mac's, or its remote's from
    /// the listing).
    Project(ProjectKey),
    /// A machine the Connect dialog connected to, or a recent remote session.
    Remote(Box<RemotePick>),
    /// A machine row (`ms-new-tab-machines`).
    Machine(crate::views::launch::MachinePick),
}

/// A pick on window `me`'s New tab (`weak`, its [`ShelbiWindow`]) lands
/// there (`new-tab-launch`):
///
/// - a project with a tab in this window: that tab is selected and the New
///   tab goes;
/// - one with a tab in another window: that window comes up on it, and the
///   New tab goes (the window too, when it was its only tab);
/// - any other: it opens in the New tab's place ([`ShelbiWindow::switch_to`]).
///
/// A remote session moves the window to its machine (`ms-window-machine`),
/// once its host's listing decides it opens natively
/// ([`crate::views::remote_session::open_pick_in`]); one that
/// can't opens its terminal window, and the New tab goes. "Has a tab" is per
/// project key: a local `api` and `devbox:api` are two projects.
///
/// A machine row moves the window to that machine
/// ([`ShelbiWindow::pick_machine`]), the New tab used up by the pick; with
/// ⌥ (or Open in New Window) a new window opens on it instead and the New
/// tab stays ([`open_machine_window`]).
fn new_tab_chose(choice: NewTabChoice, me: AnyWindowHandle, weak: gpui::WeakEntity<ShelbiWindow>, cx: &mut App) {
    let key = match choice {
        NewTabChoice::Remote(pick) => {
            crate::views::remote_session::open_pick_in(*pick, Some(me), cx);
            return;
        }
        NewTabChoice::Machine(pick) => {
            if pick.new_window {
                open_machine_window(pick.machine, None, true, cx);
                return;
            }
            let _ = me.update(cx, |_, window, cx| {
                weak.update(cx, |w, cx| w.pick_machine(pick.machine, window, cx)).ok();
            });
            return;
        }
        NewTabChoice::Project(key) => key,
    };
    let id = tab_id(&key);
    let Ok(here) = weak.read_with(cx, |w, _| w.tabs.contains(&id)) else {
        return;
    };
    let elsewhere = shelbi_windows(cx)
        .into_iter()
        .filter(|h| h.window_id() != me.window_id())
        .find(|h| h.read(cx).is_ok_and(|w| w.tabs.contains(&id)));
    if let (false, Some(other)) = (here, elsewhere) {
        let _ = other.update(cx, |w, window, cx| {
            window.activate_window();
            w.switch_to_key(&key, window, cx);
        });
        leave_new_tab(me, cx);
        return;
    }
    let _ = me.update(cx, |_, window, cx| {
        weak.update(cx, |w, cx| {
            if here && w.tabs.remove(NEW_TAB) {
                w.tabs_changed(cx);
            }
            w.switch_to_key(&key, window, cx);
        })
        .ok();
    });
}

/// What was picked on window `me`'s New tab came up elsewhere (another
/// window, the terminal window): the New tab goes, and the window with it
/// when it was its only tab. Nothing when it isn't on its New tab.
pub(crate) fn leave_new_tab(me: AnyWindowHandle, cx: &mut App) {
    let Some(handle) = me.downcast::<ShelbiWindow>() else {
        return;
    };
    let _ = handle.update(cx, |w, window, cx| {
        if w.on_new_tab() {
            w.close_new_tab(true, window, cx);
        }
    });
}

/// The hosts any window has a tab on (or shows, or is opening): the machine
/// registry lets go of a machine that never connected once it's in none.
pub(crate) fn hosts_in_use(cx: &App) -> BTreeSet<String> {
    shelbi_windows(cx)
        .into_iter()
        .filter_map(|h| h.read(cx).ok())
        // A window on a machine with no tab yet (a machine row picked, its
        // connect in flight or failed) is on it all the same: it stays
        // held (red, with why) until the window leaves.
        .flat_map(|w| {
            // Its shells there too, the window on that machine or not.
            let shells = w.shells.values().filter_map(|tab| tab.machine().host());
            w.hosts_here().chain(w.machine.host()).chain(shells).map(str::to_string).collect::<Vec<_>>()
        })
        .collect()
}

/// How many shells and other panes the app's windows have open on the machine
/// `host` is. Not while one of them is being updated, which hides its own.
pub(crate) fn shells_on(host: &str, cx: &App) -> usize {
    use crate::panes::set::PaneMachine;
    use shelbi_state::tailnet::ssh::is_same_machine;
    let env = crate::panes::env(cx);
    // A pane may run on another machine than its tab: a workspace's shell.
    let its_own = |set: &crate::panes::PaneSet, session: &crate::panes::set::PaneSession| {
        let machine = session.launch.kind.machine()?;
        env.machine_host(&set.project, machine)
    };
    let is_there = |set: &crate::panes::PaneSet, session: &crate::panes::set::PaneSession| match &set.machine {
        PaneMachine::Local => its_own(set, session).is_some_and(|there| is_same_machine(&there, host)),
        PaneMachine::Remote(far) => is_same_machine(&far.host, host),
    };
    shelbi_windows(cx)
        .into_iter()
        .filter_map(|h| h.read(cx).ok())
        .map(|w| {
            let sessions = w.panes.values().flat_map(|set| set.sessions.values().map(move |s| (set, s)));
            sessions.filter(|(set, s)| s.ended.is_none() && is_there(set, s)).count()
        })
        .sum()
}

/// A machine picked where no window of the app's moves (the launch window's
/// machine row, a remote project there, a row's Open in New Window): the
/// frontmost window already on `machine` comes up (on `then`'s tab, when
/// given), unless `new_window` asks for another; else a new window opens on
/// it, connecting it first when it isn't up ([`ShelbiWindow::pick_machine`]),
/// showing its machine screen meanwhile. This Mac's new window opens on a New
/// tab. The launch window closes once a window opens or comes up. `None` when
/// no window could open (logged).
pub(crate) fn open_machine_window(
    machine: MachineId,
    then: Option<ProjectKey>,
    new_window: bool,
    cx: &mut App,
) -> Option<WindowHandle<ShelbiWindow>> {
    let existing = (!new_window).then(|| window_on(&machine, cx)).flatten();
    let handle = match existing {
        Some(handle) => {
            let _ = handle.update(cx, |w, window, cx| {
                window.activate_window();
                if let Some(key) = &then {
                    w.switch_to_key(key, window, cx);
                }
            });
            handle
        }
        None if machine.is_local() && then.is_none() => open_new_tab_window(&MachineId::Local, cx)?,
        None => {
            let (slot, state, bounds) = cascade_off_frontmost(cx);
            let handle = open_window_as(Opening::Blank, slot, state, bounds, cx)?;
            let _ = handle.update(cx, |w, window, cx| {
                w.pick_machine(machine, window, cx);
                if let Some(key) = &then {
                    w.switch_to_key(key, window, cx);
                }
                window.activate_window();
            });
            handle
        }
    };
    cx.activate(true);
    crate::views::launch::project_window_opened(cx);
    Some(handle)
}

/// What a tab of `host` says once the host was let go (Disconnect), with
/// Try Again.
fn released_line(host: &str) -> String {
    format!(
        "Shelbi disconnected from {}. Try again to connect.",
        shelbi_app::remote_window::bare_host(host)
    )
}

/// Open a remote project (`remote`'s session) natively, as a tab on its
/// machine (`ms-window-machine`): a window with its tab already comes up on
/// it; else window `into` (where it was picked: the New tab, the Connect
/// dialog) moves to the project's machine and selects its tab there; else
/// (the launch window) the frontmost window already on that machine takes
/// it; with none, a window of its own opens on it. A New tab in `into` it
/// was picked on goes when another window takes it. `None` when no window
/// could open (logged).
pub(crate) fn open_remote_in(
    remote: RemoteWindow,
    into: Option<AnyWindowHandle>,
    cx: &mut App,
) -> Option<WindowHandle<ShelbiWindow>> {
    let key = remote.key();
    if let Some(handle) = window_with_tab(&key, cx) {
        let picked_here = into.is_some_and(|i| i.window_id() == handle.window_id());
        let _ = handle.update(cx, |w, window, cx| {
            window.activate_window();
            if picked_here && w.on_new_tab() && w.tabs.remove(NEW_TAB) {
                w.tabs_changed(cx);
            }
            w.open_remote_tab(remote, window, cx);
        });
        if let Some(into) = into.filter(|_| !picked_here) {
            leave_new_tab(into, cx);
        }
        crate::views::launch::project_window_opened(cx);
        return Some(handle);
    }
    let machine = MachineId::from_host(key.host());
    let target = into
        .and_then(|i| shelbi_windows(cx).into_iter().find(|h| h.window_id() == i.window_id()))
        .or_else(|| window_on(&machine, cx));
    let Some(handle) = target else {
        return open_remote_window_alone(remote, cx);
    };
    let opened = handle.update(cx, |w, window, cx| {
        window.activate_window();
        w.open_remote_tab(remote, window, cx);
    });
    opened.ok()?;
    cx.activate(true);
    crate::views::launch::project_window_opened(cx);
    Some(handle)
}

/// Open the machine `remote` is on, with what is open there (the Connect
/// dialog): the window already on it comes up and matches it again; else
/// window `into` moves there; else a window of its own opens on it. `None`
/// when no window could open (logged).
pub(crate) fn open_machine_in(
    remote: RemoteWindow,
    into: Option<AnyWindowHandle>,
    cx: &mut App,
) -> Option<WindowHandle<ShelbiWindow>> {
    let machine = MachineId::from_host(Some(remote.host()));
    let into_window = into.and_then(|i| shelbi_windows(cx).into_iter().find(|h| h.window_id() == i.window_id()));
    let on_it = into_window
        .filter(|h| h.read(cx).is_ok_and(|w| w.machine == machine))
        .or_else(|| window_on(&machine, cx));
    if let Some(into) = into.filter(|i| on_it.is_some_and(|h| h.window_id() != i.window_id())) {
        leave_new_tab(into, cx);
    }
    let Some(handle) = on_it.or(into_window) else {
        let registry = crate::machine_registry::registry(cx);
        registry.update(cx, |r, cx| r.adopt(&remote, cx));
        return open_machine_window(machine, None, true, cx);
    };
    let opened = handle.update(cx, |w, window, cx| {
        window.activate_window();
        w.open_machine_here(remote, window, cx);
    });
    opened.ok()?;
    cx.activate(true);
    crate::views::launch::project_window_opened(cx);
    Some(handle)
}

/// The project a connect to a machine with `listing` checks its link with:
/// the one selected there, else the first open. `None` with none open.
pub(crate) fn project_to_land_on(listing: &RemoteListing) -> Option<String> {
    let (open, selected) = machine_tabs::open_there(listing);
    selected.into_iter().chain(open).find_map(|tab| match tab {
        RemoteTab::Project(name) => Some(name),
        RemoteTab::Shell(_) => None,
    })
}

/// What an `edit:*` target opens, named for a far editor window's title.
fn edit_target_label(target: &EditTarget) -> String {
    match target {
        EditTarget::Project => "project settings".to_string(),
        EditTarget::Agent(agent) => format!("{agent}/instructions.md"),
        EditTarget::ZenMode => "zenmode.md".to_string(),
        EditTarget::Workflows => "workflows".to_string(),
        EditTarget::ChangelogTemplate => "changelog-template.md".to_string(),
    }
}

/// Open `remote`'s project on another machine natively (remote-window; a
/// host that shares what a window needs), over the host's relay link: a tab in the
/// frontmost window on its machine, or a window of its own when there is
/// none ([`open_remote_in`]). A window with its tab already comes up on it.
/// `None` when no window could open (logged).
#[cfg(test)]
pub fn open_remote_window(remote: RemoteWindow, cx: &mut App) -> Option<WindowHandle<ShelbiWindow>> {
    open_remote_in(remote, None, cx)
}

/// A window of its own for `remote`'s machine, its project selected (none is
/// on that machine).
fn open_remote_window_alone(mut remote: RemoteWindow, cx: &mut App) -> Option<WindowHandle<ShelbiWindow>> {
    let taken: Vec<usize> = cx
        .try_global::<Shell>()
        .map(|s| s.windows.iter().map(|w| w.slot).collect())
        .unwrap_or_default();
    let slot = WindowSession::free_slot(&taken);
    let mut state = WindowState::default();
    if let Some(from) = frontmost(cx) {
        let _ = from.update(cx, |w, _, _| {
            state.sidebar_width = w.window_state.sidebar_width;
            state.sidebar_collapsed = w.window_state.sidebar_collapsed;
            state.task_pane_width = w.window_state.task_pane_width;
        });
    }
    let project = remote.session.project.clone();
    let handle = remote.handle_for(&project);
    let machine = remote.clone();
    let opened = open_window_with(handle, Some(remote), slot, state, None, cx)?;
    let _ = opened.update(cx, |w, window, cx| {
        w.match_again(machine.host());
        w.open_remote_tab(machine, window, cx);
    });
    cx.activate(true);
    Some(opened)
}

/// [`open_window`] over a project handle, local or (with `remote`) on
/// another machine.
fn open_window_with(
    handle: ProjectHandle,
    remote: Option<RemoteWindow>,
    slot: usize,
    state: WindowState,
    bounds: Option<Bounds<gpui::Pixels>>,
    cx: &mut App,
) -> Option<WindowHandle<ShelbiWindow>> {
    open_window_as(Opening::Project(Box::new((handle, remote))), slot, state, bounds, cx)
}

/// [`open_window_with`] for any [`Opening`].
fn open_window_as(
    opening: Opening,
    slot: usize,
    state: WindowState,
    bounds: Option<Bounds<gpui::Pixels>>,
    cx: &mut App,
) -> Option<WindowHandle<ShelbiWindow>> {
    let key = match &opening {
        Opening::Project(p) => p.0.key().clone(),
        Opening::Blank => ProjectKey::local(""),
    };
    let project = key.name.clone();
    let blank = matches!(opening, Opening::Blank);
    let project = project.as_str();
    let (bounds, display_id) = placement(&state, bounds, cx);
    if !cx.has_global::<Shell>() {
        cx.set_global(Shell::default());
    }
    #[cfg(test)]
    let inert = cx.global::<Shell>().inert_windows;
    #[cfg(test)]
    let inert_key = key.clone();
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            // gpui places the bounds relative to this display (the primary
            // when it's `None` or not found).
            display_id,
            titlebar: Some(TitlebarOptions {
                title: Some(if blank { tab_bar::NEW_TAB_LABEL.to_string() } else { project.to_string() }.into()),
                // The sidebar runs under a transparent title bar, the usual
                // shape for a macOS sidebar app.
                appears_transparent: true,
                traffic_light_position: Some(sidebar::traffic_light_position()),
            }),
            // The window moves itself from its titlebar row's empty space
            // (`elements::window_drag`), so AppKit doesn't take a press on a
            // tab as a window drag before the tab's own drag starts.
            app_owns_titlebar_drag: true,
            app_id: Some(crate::platform::os::APP_ID.into()),
            ..Default::default()
        },
        move |window, cx| {
            cx.new(|cx| {
                #[cfg(test)]
                if inert {
                    let mut w = ShelbiWindow::inert_on(&inert_key, slot, state, window, cx);
                    match opening {
                        Opening::Project(p) => {
                            if let (handle, Some(remote)) = *p {
                                w.become_remote(handle, remote, window, cx);
                            }
                        }
                        Opening::Blank => w.chooser = true,
                    }
                    return w;
                }
                match opening {
                    Opening::Project(p) => {
                        let (handle, remote) = *p;
                        ShelbiWindow::new(handle, remote, slot, state, window, cx)
                    }
                    Opening::Blank => ShelbiWindow::new_blank(slot, state, window, cx),
                }
            })
        },
    );
    match opened {
        Ok(handle) => {
            let _ = handle.update(cx, |_, window, _| hold_size(window, bounds));
            cx.global_mut::<Shell>().windows.push(OpenWindow { handle, slot });
            let _ = handle.update(cx, |w, _, cx| w.record_slot(cx));
            // A project is open: the launch window, if up, is done.
            if !blank {
                crate::views::launch::project_window_opened(cx);
            }
            Some(handle)
        }
        Err(e) => {
            tracing::error!(project, error = %e, "could not open a window");
            None
        }
    }
}

/// Give a just-opened window the size it was asked for, when the platform
/// opened it at another.
///
/// macOS Stage Manager squeezes a window into the stage beside its strip as
/// the window first orders front (on a 1710pt-wide display: x from 215, at
/// most 1495 wide). gpui moves the window back to the asked-for origin
/// afterwards, but not to the asked-for size, so a window saved filling the
/// screen reopened about 1495 wide, and the bounds observer then saved that.
/// A resize once the window is on screen is honored.
fn hold_size(window: &mut Window, bounds: Bounds<gpui::Pixels>) {
    let got = window.window_bounds().get_bounds().size;
    if got == bounds.size {
        return;
    }
    // gpui sizes the content; take off whatever frame the window draws
    // around it (none under the transparent title bar).
    let content = window.viewport_size();
    window.resize(gpui::size(
        bounds.size.width - (got.width - content.width),
        bounds.size.height - (got.height - content.height),
    ));
}

/// Where a window opens: the bounds (`bounds` when given, a cascade; else
/// the state's saved frame; else a default-sized window centered) and the
/// display they're relative to. That's the state's saved display when it's
/// still attached, else the primary one. The bounds are kept on that
/// display's visible area: a frame that fits there is kept exactly, so a
/// frame saved on a display that's gone opens fitted onto the primary.
fn placement(
    state: &WindowState,
    bounds: Option<Bounds<gpui::Pixels>>,
    cx: &App,
) -> (Bounds<gpui::Pixels>, Option<gpui::DisplayId>) {
    let display = state
        .display
        .as_ref()
        .and_then(|saved| find_display(saved, cx))
        .or_else(|| cx.primary_display());
    let display_id = display.as_ref().map(|d| d.id());
    let bounds = bounds.unwrap_or_else(|| match state.frame {
        Some(f) if f.width >= 400.0 && f.height >= 300.0 => frame_bounds(f),
        _ => {
            let mut b = Bounds::centered(display_id, gpui::size(px(DEFAULT_WIDTH), px(DEFAULT_HEIGHT)), cx);
            // Cascade a new window off the ones already open, so it doesn't
            // land exactly on top of them.
            let offset = px(CASCADE * cx.windows().len() as f32);
            b.origin.x += offset;
            b.origin.y += offset;
            b
        }
    });
    let bounds = match &display {
        Some(display) => {
            let area = bounds_frame(display.visible_bounds());
            frame_bounds(bounds_frame(bounds).fit_within(area))
        }
        None => bounds,
    };
    (bounds, display_id)
}

/// The attached display `saved` names, if it's still attached.
fn find_display(saved: &DisplayRef, cx: &App) -> Option<Rc<dyn gpui::PlatformDisplay>> {
    cx.displays().into_iter().find(|d| {
        let uuid = d.uuid().ok().map(|u| u.to_string());
        saved.matches(uuid.as_deref(), d.id().into())
    })
}

/// `display` as saved beside a frame.
fn display_ref(display: &dyn gpui::PlatformDisplay) -> DisplayRef {
    DisplayRef {
        uuid: display.uuid().ok().map(|u| u.to_string()),
        id: Some(display.id().into()),
    }
}

/// The display `window` is on, as saved beside its frame (which gpui
/// reports relative to that display).
fn window_display(window: &Window, cx: &App) -> Option<DisplayRef> {
    window.display(cx).map(|d| display_ref(&*d))
}

/// gpui bounds as a saved [`Frame`].
fn bounds_frame(b: Bounds<gpui::Pixels>) -> Frame {
    Frame {
        x: b.origin.x.as_f32(),
        y: b.origin.y.as_f32(),
        width: b.size.width.as_f32(),
        height: b.size.height.as_f32(),
    }
}

/// A saved [`Frame`] as gpui bounds.
fn frame_bounds(f: Frame) -> Bounds<gpui::Pixels> {
    Bounds {
        origin: gpui::point(px(f.x), px(f.y)),
        size: gpui::size(px(f.width), px(f.height)),
    }
}

/// A window closed (`on_window_closed`): forget it. With others still open,
/// its slot isn't reopened at the next launch; the last window closing quits
/// the app with its slot still open, so the next launch brings it back (with
/// the ones that closed along with it: [`launch_host::last_window_closed`]).
pub fn window_closed(id: WindowId, cx: &mut App) {
    theme::window::forget(id);
    places::forget_window(id, cx);
    if !cx.has_global::<Shell>() {
        return;
    }
    let shell = cx.global_mut::<Shell>();
    let Some(at) = shell.windows.iter().position(|w| w.handle.window_id() == id) else {
        return;
    };
    let closed = shell.windows.remove(at);
    let ends = shell.shell_ends.remove(&id).unwrap_or_default();
    let last = shell.windows.is_empty();
    if shell.settled {
        // Quitting: it comes back with the rest.
        return;
    }
    if last {
        launch_host::last_window_closed(cx);
    } else {
        launch_host::window_closed_before_others(closed.slot, cx);
        save_session(cx);
        // Its shell tabs won't come back: their panes' sessions end. (The
        // last window closing quits the app, which keeps them.)
        if !ends.is_empty() {
            let work = cx.background_executor().spawn(async move {
                // Every one, whatever the others said.
                let mut left = None;
                for end in ends {
                    if let Err(line) = end() {
                        left = Some(line);
                    }
                }
                left
            });
            cx.spawn(async move |cx| {
                let left = work.await;
                cx.update(|cx| {
                    // What still runs on a machine out of reach: another
                    // window says so.
                    let (Some(line), Some(window)) = (left, frontmost(cx)) else {
                        return;
                    };
                    let _ = window.update(cx, |w, _, cx| {
                        w.settle_far_ends(cx);
                        w.show_toast(Some(shelbi_app::toast::Toast::info(line)), cx);
                    });
                })
            })
            .detach();
        }
    }
}

/// Save the window slots off the UI thread. Only the newest of overlapping
/// saves writes.
fn save_session(cx: &mut App) {
    if !saves_session(cx) {
        return;
    }
    cx.global_mut::<Shell>().session_generation += 1;
    let Some(slots) = launch_host::SlotsWrite::of(cx) else {
        return;
    };
    cx.background_executor().spawn(async move { slots.write() }).detach();
}

/// Whether the app saves its window and view state (see [`Shell::persist`]).
pub(crate) fn persists(cx: &App) -> bool {
    cx.try_global::<Shell>().is_some_and(|s| s.persist)
}

/// Whether this launch restores the window session ([`Shell::fresh`]).
pub(crate) fn restores_session(cx: &App) -> bool {
    cx.try_global::<Shell>().is_none_or(|s| !s.fresh)
}

/// Whether the window slots are written: the app saves, and this launch
/// restores the session ([`Shell::fresh`]).
fn saves_session(cx: &App) -> bool {
    persists(cx) && restores_session(cx)
}

/// Where the window is in reaching Shelbi.
enum Boot {
    /// Bootstrap is running; the state is one of the in-flight ones.
    InFlight(BootstrapState),
    Failed(Failure),
    Ready(Box<Ready>),
}

/// What the main area shows besides the routed [`View`].
enum Route {
    /// The `ClientState`'s view.
    View,
    /// The settings view (transient: not remembered as a view).
    Settings(Entity<SettingsView>),
    /// The Review view (transient too: the `ClientState`'s view stays the
    /// one the review was opened over, so leaving it returns there).
    Review,
    /// A result issue's review: its result card in the main area, the
    /// sidebar staying (transient, as a review).
    Result,
}

/// A command dispatch asked the window for, collected first and then carried
/// out with the window and its context in hand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostCall {
    ShowView(View),
    IssueCommand(CommandKind),
    SwitchProject(String),
    NewWindow,
    SwitchMachine,
    ListSimulators,
    Print,
    Pane(shelbi_app::panes::PaneCommand),
    OpenNewTab,
    Detach,
    DetachOthers,
    QuitProject,
    CloseOtherProjects,
    QuitShelbi,
    ToggleZen,
    OpenErrorLog,
    OpenSettings,
    ChangeTheme,
    SendFeedback,
    NewIssue,
    ConnectTracker,
    SwitchOrchestrator,
    SwitchSession(String),
    OpenAbout,
    OpenAcknowledgements,
    OpenAddProject,
    ConnectRemote,
    ShowLaunchScreen,
    OpenTerminalView,
    OpenShell(ShellPlace),
    LoadReview(String),
    ApproveReview(String),
    AskRejectReason(String),
    RejectReview(String, String),
    OpenEditor(EditTarget),
    OpenIssue(String),
    OpenChangelogEntry(String),
    OpenDoc(String),
}

/// Where a new shell's tab goes ([`ShelbiWindow::open_shell_tab`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShellTabAt {
    /// In the New tab's place: its Open Shell (a fresh `+` is after it).
    NewTab,
    /// After the other tabs: the palette's Open shell, which replaces none.
    End,
}

/// How a confirmed Close Project reaches the daemon that quits it: a remote
/// project's host link (its far machine's daemon, over a control stream
/// opened for that project), else this machine's control socket.
#[derive(Clone)]
struct QuitRoute {
    far: QuitFar,
    control: Option<crate::platform::control::ControlHandle>,
}

/// A quit on its way: [`QuitRoute::quit`] off the UI thread.
type QuitFuture = futures::future::LocalBoxFuture<'static, Result<(), String>>;

/// [`ShelbiWindow::quit_stub`]'s shape: the quit of the project named.
#[cfg(test)]
pub(crate) type QuitStub = Rc<dyn Fn(&str) -> QuitFuture>;

/// Where a project to close lives, for [`QuitRoute`].
#[derive(Clone)]
enum QuitFar {
    /// This machine.
    Here,
    /// Another machine, over its host's link.
    Link(shelbi_app::source::ProjectLink),
    /// Another machine whose host isn't open here: nothing stops from here,
    /// the tab just closes.
    Unopened,
}

impl QuitRoute {
    /// Quit `project`. Blocking.
    fn quit(&self, project: &str) -> Result<(), String> {
        match &self.far {
            QuitFar::Here => {}
            QuitFar::Link(link) => {
                if let Some(quit) = link.quit_far_sibling(project) {
                    return quit;
                }
            }
            QuitFar::Unopened => return Ok(()),
        }
        self.control
            .as_ref()
            .ok_or_else(|| "Couldn't reach the daemon.".to_string())?
            .connect()
            .map_err(|e| e.to_string())?
            .quit_project(project)
            .map_err(|e| e.to_string())
    }
}

impl CommandHost for Vec<HostCall> {
    fn show_view(&mut self, view: &View) {
        self.push(HostCall::ShowView(view.clone()));
    }
    fn issue_command(&mut self, kind: &CommandKind) {
        self.push(HostCall::IssueCommand(kind.clone()));
    }
    fn switch_project(&mut self, project: &str) {
        self.push(HostCall::SwitchProject(project.to_string()));
    }
    fn open_project_switcher(&mut self) {
        self.push(HostCall::OpenNewTab);
    }
    fn new_window(&mut self) {
        self.push(HostCall::NewWindow);
    }
    fn list_simulators(&mut self) {
        self.push(HostCall::ListSimulators);
    }
    fn print(&mut self) {
        self.push(HostCall::Print);
    }
    fn switch_machine(&mut self) {
        self.push(HostCall::SwitchMachine);
    }
    fn pane(&mut self, command: shelbi_app::panes::PaneCommand) {
        self.push(HostCall::Pane(command));
    }
    fn detach(&mut self) {
        self.push(HostCall::Detach);
    }
    fn detach_other_clients(&mut self) {
        self.push(HostCall::DetachOthers);
    }
    fn quit_project(&mut self) {
        self.push(HostCall::QuitProject);
    }
    fn close_other_projects(&mut self) {
        self.push(HostCall::CloseOtherProjects);
    }
    fn quit_shelbi(&mut self) {
        self.push(HostCall::QuitShelbi);
    }
    fn toggle_zen(&mut self) {
        self.push(HostCall::ToggleZen);
    }
    fn open_error_log(&mut self) {
        self.push(HostCall::OpenErrorLog);
    }
    fn open_settings(&mut self) {
        self.push(HostCall::OpenSettings);
    }
    fn change_theme(&mut self) {
        self.push(HostCall::ChangeTheme);
    }
    fn send_feedback(&mut self) {
        self.push(HostCall::SendFeedback);
    }
    fn new_issue(&mut self) {
        self.push(HostCall::NewIssue);
    }
    fn connect_tracker(&mut self) {
        self.push(HostCall::ConnectTracker);
    }
    fn switch_orchestrator(&mut self) {
        self.push(HostCall::SwitchOrchestrator);
    }
    fn switch_session(&mut self, workspace: &str) {
        self.push(HostCall::SwitchSession(workspace.to_string()));
    }
    fn open_about(&mut self) {
        self.push(HostCall::OpenAbout);
    }
    fn open_acknowledgements(&mut self) {
        self.push(HostCall::OpenAcknowledgements);
    }
    fn open_add_project(&mut self) {
        self.push(HostCall::OpenAddProject);
    }
    fn connect_remote(&mut self) {
        self.push(HostCall::ConnectRemote);
    }
    fn show_launch_screen(&mut self) {
        self.push(HostCall::ShowLaunchScreen);
    }
    fn open_terminal_view(&mut self) {
        self.push(HostCall::OpenTerminalView);
    }
    fn open_shell(&mut self, place: &ShellPlace) {
        self.push(HostCall::OpenShell(place.clone()));
    }
    fn load_review(&mut self, task_id: &str) {
        self.push(HostCall::LoadReview(task_id.to_string()));
    }
    fn approve_review(&mut self, id: &str) {
        self.push(HostCall::ApproveReview(id.to_string()));
    }
    fn ask_reject_reason(&mut self, id: &str) {
        self.push(HostCall::AskRejectReason(id.to_string()));
    }
    fn reject_review(&mut self, id: &str, reason: &str) {
        self.push(HostCall::RejectReview(id.to_string(), reason.to_string()));
    }
    fn open_editor(&mut self, target: &EditTarget) {
        self.push(HostCall::OpenEditor(target.clone()));
    }
    fn open_issue(&mut self, id: &str) {
        self.push(HostCall::OpenIssue(id.to_string()));
    }
    fn open_changelog_entry(&mut self, id: &str) {
        self.push(HostCall::OpenChangelogEntry(id.to_string()));
    }
    fn open_doc(&mut self, path: &str) {
        self.push(HostCall::OpenDoc(path.to_string()));
    }
}

/// What the palette's entries are built from besides the sidebar model: reads
/// of other projects, the edit targets on disk, and whether another client is
/// attached. Kept from the last read so the palette opens at once; re-read
/// (off the UI thread) each time it opens.
#[derive(Debug, Clone, Default)]
pub struct PaletteInputs {
    pub other_projects: Vec<ProjectItem>,
    pub edit_targets: Vec<EditItem>,
    pub projects: Vec<PaletteProject>,
    pub others_attached: bool,
}

impl PaletteInputs {
    /// A remote project's: its host's `projects` (tab id, label) from its
    /// listing, `project` the shown one's tab id, and the edit targets
    /// through the source. Blocking.
    fn read_remote(project: &str, source: &dyn ProjectSource, projects: Vec<(String, String)>) -> Self {
        PaletteInputs {
            other_projects: projects
                .iter()
                .filter(|(name, _)| name != project)
                .map(|(name, label)| ProjectItem {
                    slug: name.clone(),
                    label: label.clone(),
                })
                .collect(),
            edit_targets: source.edit_targets(),
            projects: shelbi_app::command_model::projects_column_from(
                project,
                projects,
                &shelbi_app::command_model::ProjectLiveness::default(),
            ),
            others_attached: false,
        }
    }

    /// Read them (blocking: small local files, the project's edit targets
    /// through its source, and one control-socket call).
    fn read(
        project: &str,
        source: &dyn ProjectSource,
        control: Option<crate::platform::control::ControlHandle>,
        client_id: &str,
    ) -> Self {
        let summaries = shelbi_state::list_projects().unwrap_or_default();
        let liveness = shelbi_app::command_model::ProjectLiveness::read(Some(project));
        let others_attached = control
            .and_then(|c| c.connect().ok())
            .and_then(|mut c| c.list_clients().ok())
            .is_some_and(|clients| clients.iter().any(|c| c.client_id != client_id));
        PaletteInputs {
            other_projects: summaries
                .iter()
                .filter(|p| p.name != project)
                .map(|p| ProjectItem {
                    slug: p.name.clone(),
                    label: p.display_label().to_string(),
                })
                .collect(),
            edit_targets: source.edit_targets(),
            projects: shelbi_app::command_model::projects_column_from(
                project,
                summaries
                    .iter()
                    .map(|p| (p.name.clone(), p.display_label().to_string()))
                    .collect(),
                &liveness,
            ),
            others_attached,
        }
    }
}

/// A window switching projects waits for one frame before it builds the main
/// area's view and attaches its sessions: the frame shows the target's
/// sidebar (its prefetched skeleton, with its saved selection) at once.
#[derive(Debug, Clone, PartialEq)]
struct SwitchHold {
    /// A frame has rendered since the switch.
    rendered: bool,
    /// The review the project was left with open.
    review: Option<String>,
}

/// What the main area shows, as the sidebar's selection follows it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Shown {
    View(View),
    Review(Option<String>),
    Settings,
}

/// A row the keys or a click put the selection on. It holds only while the
/// main area shows what it showed then (`over`): any change to the main area
/// hands the selection back to the row for what it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Cursor {
    row: SidebarTarget,
    over: Shown,
}

/// The sidebar scroll a switch restores once the row it was left on exists
/// (the skeleton may not have it yet; the feed's first snapshot will).
#[derive(Debug, Clone, PartialEq)]
struct PendingRows {
    selected: Option<String>,
    scroll_y: f32,
}

/// What a native remote window keeps about its host (remote-window P6):
/// the session it opened (host, the far user, the project it shows now), the
/// host's listing (its projects, for the switcher), the host's one shared
/// relay link, and the connector reconnects check the host with (never
/// starting its daemon).
#[derive(Clone)]
pub struct RemoteWindow {
    pub session: RemoteSession,
    pub listing: RemoteListing,
    pub link: Arc<HostLink>,
    pub remote: Arc<dyn RemoteConnector>,
    /// The shown project's pane connector, which remembers the far daemon
    /// being found stopped (`refusal`).
    sessions: Option<Arc<RemoteSessionConnector>>,
}

impl RemoteWindow {
    pub fn new(
        session: RemoteSession,
        listing: RemoteListing,
        link: Arc<HostLink>,
        remote: Arc<dyn RemoteConnector>,
    ) -> RemoteWindow {
        RemoteWindow {
            session,
            listing,
            link,
            remote,
            sessions: None,
        }
    }

    /// The handle for `project` on the host: reads, commands and panes over
    /// the host's link. The window now shows `project`.
    fn handle_for(&mut self, project: &str) -> ProjectHandle {
        let (handle, sessions) = shelbi_app::remote_window::remote_handle(
            &self.session,
            project,
            self.link.clone(),
            self.remote.clone(),
        );
        self.session.project = project.to_string();
        self.session.label = self.label_of(project);
        self.sessions = Some(sessions);
        handle
    }

    /// [`Self::handle_for`], for a test outside the window.
    #[cfg(test)]
    pub(crate) fn handle_for_test(&mut self, project: &str) -> ProjectHandle {
        self.handle_for(project)
    }

    /// The key of the project the session names (the one it opened, or the
    /// one last shown).
    pub fn key(&self) -> ProjectKey {
        ProjectKey::remote(self.session.host.clone(), self.session.project.clone())
    }

    /// The host this is.
    pub fn host(&self) -> &str {
        &self.session.host
    }

    /// A link for `project` on the host, without making it the shown one
    /// (closing a tab that isn't selected quits through it).
    pub(crate) fn link_for(&self, project: &str) -> shelbi_app::source::ProjectLink {
        self.other_handle(project).link
    }

    /// The handle for `project` on the host, without making it the shown one
    /// (renaming a tab that isn't selected saves through it).
    fn other_handle(&self, project: &str) -> ProjectHandle {
        shelbi_app::remote_window::remote_handle(&self.session, project, self.link.clone(), self.remote.clone()).0
    }

    /// The host's projects as tabs name them (`host:name`), with their
    /// labels: what the palette and the switcher list on its tab.
    fn project_ids(&self) -> Vec<(String, String)> {
        self.projects()
            .into_iter()
            .map(|(name, label)| (tab_id(&ProjectKey::remote(self.session.host.clone(), name)), label))
            .collect()
    }

    /// The session for a project of the host's opened without one (a
    /// restored or dragged-in tab): `stub` (host and project) filled in from
    /// the host's `listing` (who Shelbi runs as there, the project's display
    /// name and folder).
    pub(crate) fn session_from(stub: RemoteSession, listing: &RemoteListing) -> RemoteSession {
        let project = listing.projects.iter().find(|p| p.name == stub.project);
        RemoteSession {
            user: listing.user.clone(),
            label: project.and_then(|p| p.label.clone()),
            path: project.map(|p| p.path.clone()).unwrap_or_default(),
            ..stub
        }
    }

    /// The host's projects (name, label), as its listing names them.
    fn projects(&self) -> Vec<(String, String)> {
        self.listing
            .projects
            .iter()
            .map(|p| (p.name.clone(), p.label.clone().unwrap_or_else(|| p.name.clone())))
            .collect()
    }

    /// `project`'s display name in the listing, when it has one.
    fn label_of(&self, project: &str) -> Option<String> {
        self.listing
            .projects
            .iter()
            .find(|p| p.name == project)
            .and_then(|p| p.label.clone())
    }

    /// Bring the host's link back up when it is down (blocking: `ssh`). The
    /// panes reconnect on their own; a window showing none (the board, say)
    /// still needs its reads and change stream back, so the window asks
    /// here too. The check runs first
    /// ([`shelbi_app::remote_window::reconnect_check`]), so a stopped far
    /// daemon is reported, never started, and a host that no longer shares
    /// what a window needs is refused rather than talked to: `Err` carries either refusal,
    /// `Ok(true)` that the link was down and is up again.
    #[cfg(test)]
    fn keep_up(link: &HostLink, remote: &dyn RemoteConnector, session: &RemoteSession) -> Result<bool, Option<RemoteError>> {
        Self::probe(link, remote, session).map_err(Self::refusal)
    }

    /// [`Self::keep_up`] with the whole failure (the machine registry's
    /// watch, which turns a dropped link yellow, then red): `Ok(false)` the
    /// link is up, `Ok(true)` it was down and is up again.
    pub(crate) fn probe(link: &HostLink, remote: &dyn RemoteConnector, session: &RemoteSession) -> Result<bool, RemoteError> {
        if link.is_up() {
            return Ok(false);
        }
        link.connect(&|| shelbi_app::remote_window::reconnect_check(remote, session, link))
            .map(|_| true)
    }

    /// `error` when it is one the window answers (Start for a stopped far
    /// daemon, Reopen for a host that changed, Sign In for a sign-in the user
    /// refused), else `None` (the host is only unreachable for now: keep
    /// trying).
    pub(crate) fn refusal(error: RemoteError) -> Option<RemoteError> {
        match error {
            error @ (RemoteError::DaemonStopped { .. } | RemoteError::NoLongerNative { .. }) => Some(error),
            error if sign_in_refused(&error) => Some(error),
            _ => None,
        }
    }

    /// The shown project's pane connector (the registry's watch reads what
    /// its reconnects were refused).
    pub(crate) fn sessions(&self) -> Option<&Arc<RemoteSessionConnector>> {
        self.sessions.as_ref()
    }

    /// The host's connection without a window's pane connector: what the
    /// machine registry holds.
    pub(crate) fn bare(&self) -> RemoteWindow {
        RemoteWindow {
            sessions: None,
            ..self.clone()
        }
    }
}

/// Where a host the window has tabs on is with being opened.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum HostOpening {
    /// Open, or not asked for yet.
    #[default]
    Idle,
    /// Its listing and link are on their way (a tab picked before its host
    /// was open here: one restored at launch, or dragged in).
    Opening,
    /// It couldn't be opened: the line its tabs show, with Try Again.
    Failed(SharedString),
}

/// One other machine this window has tabs on (`mixed-host-tabs`): its
/// connection once open, and where it is with opening. Every tab on the host
/// shares it (and its one link), whichever is selected; it goes when the
/// host's last tab does. What the host's tabs show about it (its bar, a
/// change) is the app's machine registry's, the same in every window
/// ([`crate::machine_registry`]), which also holds the link while the host
/// is connected and runs its one watch.
#[derive(Default)]
struct HostTabs {
    /// The host's session, listing and link, once open.
    remote: Option<RemoteWindow>,
    opening: HostOpening,
}

/// Where a project's Documentation was left: its open folders and document,
/// which part had the keyboard, and which part of its column did.
#[derive(Default)]
struct DocsLeft {
    expanded: Vec<String>,
    document: Option<String>,
    keys: DocsKeys,
    column_keys: DocsKeys,
}

/// A Shelbi window's root view.
pub struct ShelbiWindow {
    /// The project the window shows (meaningless while [`Self::chooser`]).
    project: String,
    /// What the window owns for that project: its key, the source every
    /// view reads it through, and the link for everything else
    /// (`shelbi_app::source`). Replaced with [`Self::project`] on a switch.
    project_handle: ProjectHandle,
    /// The machine the window is on (`ms-window-machine`): every project tab
    /// in [`Self::tabs`] is this machine's.
    machine: MachineId,
    /// The tab sets of the machines the window isn't on, each with the tab
    /// selected there: switching back restores it ([`Self::switch_machine`]).
    away: Away,
    /// The connect ([`MachineRegistry::visit`]) each machine's tabs here were
    /// last matched to what is open there at (`app_remote_match.rs`).
    matched: HashMap<String, u64>,
    /// A project asked for by name on a machine still to be matched: it gets
    /// a tab, selected, whether or not it's open there.
    asked: Option<ProjectKey>,
    /// The tabs, and the selected one, as the window began waiting for its
    /// machine: what changed since is the user's doing.
    waited_on: Option<MachineTabs>,
    /// The window's machine's host, by host, while it is a remote one: its
    /// connection and where it is with opening. At most one entry (a host
    /// goes once no tab is on it: [`Self::forget_idle_hosts`]).
    hosts: BTreeMap<String, HostTabs>,
    /// The selected tab is another machine's project whose host isn't open
    /// here yet (restored at launch, dragged in): the window shows no
    /// project ([`Self::chooser`] is set), only that tab's opening or why it
    /// couldn't open.
    pending: Option<ProjectKey>,
    /// The pending tab's project is no longer on its machine (its listing
    /// dropped it, `ms-machine-scope`, plan 6.6): the tab shows the machine
    /// screen's Project gone, with Close Tab. Only while it is still
    /// [`Self::pending`] ([`Self::gone_tab`]).
    gone: Option<ProjectKey>,
    /// The app's machine registry: the hosts' links, watches and state
    /// ([`crate::machine_registry`]), observed (a redraw) and followed (a
    /// link back up, a host let go).
    registry: Entity<MachineRegistry>,
    _registry: [Subscription; 2],
    /// The machine screen's one-second redraw while it counts a slow
    /// connect's seconds.
    machine_tick: Option<gpui::Task<()>>,
    /// How often a host's link coming back refreshed the shown tab.
    #[cfg(test)]
    reconnect_refreshes: usize,
    /// The window slot its frame is saved in.
    slot: usize,
    /// No project is shown: the empty-state chooser (the last open project
    /// was quit). Its keyboard row.
    chooser: bool,
    chooser_highlight: usize,
    /// This window's handle, once it has one (notices check it).
    handle: Option<AnyWindowHandle>,
    boot: Boot,
    /// Drains bootstrap's channel into this view; replaced on retry.
    _bootstrap: Option<Task<()>>,
    /// Re-resolves the theme when the system appearance changes.
    _appearance: Subscription,
    /// Re-reads Reduce Motion each time the window comes forward.
    _motion: Subscription,
    client: ClientState,
    model: SidebarModel,
    link: Option<DaemonLink>,
    collapsed: bool,
    /// The sidebar's hide and show, following `collapsed` on a toggle
    /// (`dt-sidebar-toggle-animation`); any other change to `collapsed`
    /// lands at once.
    reveal: SidebarReveal,
    /// The gap beside the column while the mouse holds it: how far right of
    /// its middle it was pressed, in points.
    sidebar_drag: Option<f32>,
    /// The New tab's launch screen, while the New tab is selected (the
    /// window shows no project then: [`Self::chooser`] is set too).
    new_tab: Option<Entity<LaunchView>>,
    /// The New tab's Open Shell, followed (`desktop-open-shell`).
    _new_tab_shell: Option<Subscription>,
    /// The shell tab selected (`desktop-open-shell`), by tab id: its
    /// terminal shows, no project ([`Self::chooser`] is set too).
    shell: Option<String>,
    /// What the window is titled for its shell tab, and which that is.
    shell_title: Option<(String, String)>,
    /// The window's shell tabs, by tab id: what each one's tab says. Their
    /// panes are in [`Self::panes`], attached while the tab is open.
    shells: HashMap<String, ShellTab>,
    /// The panes this Mac closed on machines it couldn't reach, still to be
    /// ended there (the app's one list).
    far_ends: crate::panes::far_ends::FarEnds,
    /// The split panes: each page's of a project tab, from its first split
    /// (or its saved layout) for as long as the tab is open, shown or not
    /// (`splits-per-page`); a shell tab's always (`sp-desktop-restore`).
    panes: HashMap<crate::panes::PaneHome, crate::panes::PaneSet>,
    /// The panes that are attached: those of the page last synced
    /// (`app_pane_pages.rs`).
    panes_at: Option<crate::panes::PaneHome>,
    /// The issue whose review or result card the main area shows, while its
    /// route is one.
    issue_shown: Option<String>,
    /// The page last picked in the sidebar, until it shows (a review may
    /// have to load): its main pane then takes the keyboard.
    picked: Option<shelbi_app::panes::Page>,
    /// The sidebar was read since the shown project's feed started. Until
    /// then the model is what the app remembered of it, which is no reason
    /// to call a page gone.
    sidebar_read: bool,
    /// Which region has the dark background (`app_surface.rs`).
    surface: surface_host::SurfaceState,
    /// The project tabs whose saved layout this window has read.
    panes_checked: HashSet<String>,
    /// When the window wakes to write a pane layout whose save is pending.
    pane_save_wake: Option<std::time::Instant>,
    /// The shell tabs' saved state has been read back into tabs (or there
    /// was none): until then the window saves the state it was opened with,
    /// so a save before they are rebuilt can't drop them.
    shells_restored: bool,
    /// Asks the shell tabs' panes where they are, now and then
    /// (`restore-session`): running while the window has had a shell tab.
    cwd_watch: Option<gpui::Task<()>>,
    /// A tab's context menu (a right-click on it).
    tab_menu: tab_bar::TabMenu,
    /// The panes' ⋮ menu (`app_pane_menu.rs`).
    pane_menu: crate::panes::header::PaneMenu,
    /// The pane held by its header (`app_pane_drag.rs`).
    pane_drag: crate::panes::drag::HeldPane,
    /// The tab's or project's name being edited in place.
    rename: Option<rename_host::NameEdit>,
    /// The projects' new names on their way to their configs, by tab id.
    name_saves: HashMap<String, rename_host::NameSave>,
    /// The machine switcher at the bar's left and its menu
    /// (`ms-switcher-ui`).
    switcher: machine_switcher::MachineSwitcher,
    /// The switcher button's keyboard focus.
    switcher_focus: FocusHandle,
    /// Whether the app wanted the switcher in this window's bar as of the
    /// last frame ([`Self::switcher_wanted`]): what lists Switch Machine…
    /// and the palette's machine rows ([`Self::command_model`], which has
    /// no `cx`). A change resyncs the menus.
    switcher_shown: bool,
    /// ⌘ tapped twice on its own, which opens the switcher's menu
    /// (`app_command_taps`).
    command_taps: command_taps::Taps,
    /// A Changelog image's context menu (a right-click on it, in the column
    /// or the lightbox).
    pub(crate) image_menu: Option<crate::views::image_menu::ImageMenu>,
    /// The save panel its Download opens (injectable for tests).
    pub(crate) save_panel: crate::views::image_menu::SavePanel,
    /// The `+` turning into the New tab and back (`new-tab-plus-morph`).
    plus_morph: tab_bar::PlusMorph,
    /// A tab being dragged to a new place, and the gap it is over.
    tab_reorder: tab_bar::TabReorder,
    /// The selected tab's pill sliding between the tabs. The window's own,
    /// not a project's as `nav_track` is: a switch is when it runs.
    tab_track: SharedTrack,
    /// The tabs changed in a way the pill doesn't slide across (one came from
    /// or went to another window, or they are another machine's now): the
    /// next frame puts it on its tab.
    place_tab_pill: bool,
    /// Where the strip started as of the last frame: the tabs moved when it
    /// changes, and the pill with them.
    tab_strip_x: f32,
    /// The window's scale, which the tabs' icons are drawn for.
    icon_scale: f32,
    /// The project tabs of the window's machine, in order (saved in
    /// [`Self::window_state`]).
    tabs: ProjectTabs,
    /// The tab under the pointer: its dot is an `×`.
    hovered_tab: Option<String>,
    /// The tabs (by id) whose project is quitting from this window: a close
    /// confirmed, its quit not back yet. Each shows a spinner for its `×`
    /// and can't be closed again.
    closing_tabs: HashSet<String>,
    /// The tabs (by id) whose project this window is bringing up, or failed
    /// to ([`Self::open_project`]): not on the open set yet, or never, but
    /// the user opened them here, so they stay when the window switches away
    /// ([`ProjectTabs::reconcile_holding`]). Switching back retries, and a
    /// failure shows its error there. One goes once it comes up (the open
    /// set keeps it from then) or its tab closes.
    held_tabs: HashSet<String>,
    /// The tabs (by id) a launch brought back whose projects it hasn't
    /// started opening yet (`app_launch.rs`).
    unopened: Vec<String>,
    /// The tabs (by id) whose project is on its way up from here, each with
    /// which opening that is ([`Self::openings`]).
    opening: HashMap<String, u64>,
    /// How many projects this window has started opening.
    openings: u64,
    /// Why each tab's (by id) project didn't open, until it is tried again.
    open_failures: HashMap<String, String>,
    /// Test seam: how bringing a project up goes, in place of the CLI.
    #[cfg(test)]
    bring_up_stub: Option<launch_host::BringUpStub>,
    /// Test seam: what a confirmed close's quit does in place of asking the
    /// daemon ([`Self::quit_future`]), by project name; and what Quit
    /// Shelbi's does, with none (`""`).
    #[cfg(test)]
    quit_stub: Option<QuitStub>,
    /// ⌘ is held: the tabs show their ⌘N.
    command_held: bool,
    /// When the open overlay opened, for its slide-and-fade in.
    overlay_opened: Option<Instant>,
    /// The sidebar's rows, measured for the selection chip's slide.
    nav_track: SharedTrack,
    /// Where the keys or a click moved the selection, until the main area
    /// changes ([`Self::selected`]).
    cursor: Option<Cursor>,
    /// The sidebar sections the user has collapsed (saved per project with
    /// the rest of where it was left).
    collapsed_sections: BTreeSet<sidebar::Section>,
    /// The sections and machine groups folding open or closed after a
    /// click on their header.
    folds: sidebar::SidebarFolds,
    route: Route,
    /// The settings sidebar's page and keyboard row (the page outlives a
    /// visit: Settings reopens on it), and its rows measured for the
    /// selection chip's slide.
    settings_nav: SettingsNav,
    settings_track: SharedTrack,
    /// Settings was opened over the Review view: leaving it reopens the
    /// review.
    settings_over_review: bool,
    /// Settings was opened with no project shown, over this tab (`Some(None)`:
    /// the empty chooser): see [`Self::settings_alone`].
    settings_over_tab: Option<Option<String>>,
    /// The Issues board for this window's project, created the first time it
    /// is shown.
    issues: Option<Entity<IssuesView>>,
    /// The task detail is open over the main area, which shows this (the
    /// Review or Workspace panel's More, `dt-more-opens-detail`): the board
    /// draws it as a layer there until it closes or the main area moves on.
    detail_over: Option<Shown>,
    /// The workflow filter the project was left with, for its board.
    pending_workflow_filter: Option<String>,
    /// The orchestrator chat, created the first time it is shown.
    chat: Option<Entity<ChatView>>,
    /// What the Orchestrator runs on, for its header, and its Switch panel,
    /// built with the chat.
    orch_switch: Option<Entity<SwitchPanel>>,
    /// The same for the worker session the main
    /// area shows (a working workspace's agent, a review's Review agent):
    /// one per project and workspace, never another session's.
    worker_switch: Option<Entity<SwitchPanel>>,
    /// What the main area showed at the last frame, as the palette's and
    /// the View menu's Switch Provider read it (they are built without a
    /// context to read the shown review from): the worker session, and
    /// whether the Orchestrator view shows.
    shown_switch: ShownSwitch,
    /// What Print prints now (`app_print`): kept each frame, for the
    /// command model, which has no `cx` to read the views with.
    print_target: Option<shelbi_app::print::PrintTarget>,
    /// What showed when the open overlay took the keys (`app_print`): what
    /// prints while it's up, and what its Print prints.
    print_under: shelbi_app::print::Shown,
    /// A command picked with an overlay up is running, the overlay just
    /// closed: a Print prints [`Self::print_under`].
    ran_from_overlay: bool,
    /// A print dialog is open (or its page is being built): a second waits.
    printing: bool,
    /// The Orchestrator view's onboarding (`orch-onboarding`), in place of
    /// the chat while the project's orchestrator isn't set up: wanted once
    /// opening the project finds it isn't ([`Self::open_project`]), built
    /// the next time the chat would show, dropped when its Launch
    /// Orchestrator lands or the project switches.
    onboarding: Option<Entity<OnboardingView>>,
    onboarding_wanted: bool,
    /// Whether a project shows the onboarding
    /// (`shelbi_app::onboarding::needs_onboarding`; never in a test window
    /// unless the test says so).
    needs_onboarding: fn(&str) -> bool,
    /// Asks for a tool the opened project uses and isn't installed
    /// (`prereqs::check_for_project`; never in a test window, which would
    /// look at the machine it runs on).
    check_tools: fn(&str, &mut App),
    /// The Activity feed and the Machines view, likewise created on first show.
    activity: Option<Entity<ActivityView>>,
    /// The Activity feed's reader, started when the project opens so its
    /// first read is waiting when the feed is first shown; the view takes
    /// it then (`dt-activity-perf`). Only a live window (`Self::new`)
    /// starts one.
    activity_reader: Option<ActivityReader>,
    prefetch_activity: bool,
    machines: Option<Entity<MachinesView>>,
    /// The Jobs and Reminders screen (palette-only; Reminders is found by
    /// typing), created the first time either segment is shown.
    jobs_reminders: Option<Entity<JobsRemindersView>>,
    /// The panel of the job whose pill was clicked, over its pane
    /// (`app_job_panel.rs`).
    job_over: Option<job_panel::JobOver>,
    /// The Changelog page, created the first time it is shown.
    changelog: Option<Entity<ChangelogView>>,
    /// The Documentation (its tree in the leading column, its document in the main
    /// area), created the first time it is shown.
    docs: Option<Entity<DocsView>>,
    /// The view the Documentation was opened over: its ‹ returns there.
    docs_return: Option<View>,
    /// Where the project's Documentation was left, for the Documentation
    /// built next.
    docs_saved: DocsLeft,
    /// The Documentation's column has the keyboard, over this pane: the one
    /// the layout has focused, where Ctrl+L goes. What closes over the
    /// window gives the keyboard back to the column while it still is.
    docs_column_over: Option<shelbi_app::panes::PaneId>,
    /// The open overlay (palette or dialog), mirrored in `client.overlay()`.
    overlay: Option<ActiveOverlay>,
    palette_inputs: PaletteInputs,
    /// Takes the open palette's issue and Changelog search hits as they
    /// land; ends when the palette closes.
    _palette_poll: Option<Task<()>>,
    /// Bumped on each transient status, so a flash only clears its own.
    flash_generation: u64,
    /// The Workspace view, created the first time a workspace is shown.
    workspace: Option<Entity<WorkspaceView>>,
    /// The view the shown workspace was opened over: its panel's Back
    /// returns there (the default view when it was the first one shown).
    workspace_return: Option<View>,
    /// The Review view, created the first time a review is opened.
    review: Option<Entity<ReviewView>>,
    /// The result card, created the first time a result issue's review is
    /// opened.
    result_review: Option<Entity<ResultReviewView>>,
    /// The leading column's occupant (the sidebar, or the review or
    /// workspace panel in its place) and the push between them.
    column: ColumnSwap,
    /// The push was still running as of the last frame.
    column_moving: bool,
    /// The column's width while a panel (a review's or a workspace's) holds
    /// it with the sidebar collapsed, once the user drags it (else the
    /// default width).
    collapsed_panel_cols: Option<u16>,
    /// The sidebar's scroll, kept while a panel stands in for it.
    sidebar_scroll: ScrollHandle,
    /// The column transition's clock and the system's Reduce Motion setting
    /// (injectable for tests).
    clock: Rc<dyn Fn() -> Instant>,
    reduce_motion: Rc<dyn Fn() -> bool>,
    /// Opening a review: resolve, ask for a slot, load, open.
    review_loader: ReviewLoader,
    /// A review a switch reopened (the project was left with it open): if
    /// it no longer opens, it backs out quietly, with no prompt or banner.
    quiet_review: Option<String>,
    /// The switch's first frame is still to come or to finish.
    switch_hold: Option<SwitchHold>,
    /// A tab switch is showing the tab's view: its panes keep the focus
    /// they had, where a pick in the sidebar would focus the main pane.
    switch_showing: bool,
    /// The view being shown is one the window goes back to
    /// ([`Self::show_again`]), not one just picked.
    showing_again: bool,
    pending_rows: Option<PendingRows>,
    /// Test seam: the blocking review work (resolve, load, the content
    /// sessions) in place of the live one over [`Self::project_handle`]
    /// ([`Self::review_ops`]).
    review_ops: Option<Arc<dyn ReviewOps>>,
    /// The review decisions on their way through the daemon, and the failures
    /// waiting to be seen: the window leaves a review the moment it's decided.
    decisions: ReviewDecisions,
    /// What a review decision does in place of asking the daemon.
    #[cfg(test)]
    review_mutation: Option<ReviewMutation>,
    /// What marking a landed reject's comments sent does in place of
    /// writing them.
    #[cfg(test)]
    mark_sent: Option<MarkSent>,
    /// The "Not implemented yet" (or failure) banner.
    banner: Option<SharedString>,
    /// The [`Self::missing_line`] the user dismissed. Another one shows.
    missing_dismissed: Option<SharedString>,
    /// A transient status note (the orchestrator coming up, a failure).
    status: Option<SharedString>,
    /// The floating toast over the main area (`Launching Zed…`), which the
    /// Workspace and Review views put up. Painted only; it takes itself
    /// down after its lifetime ([`Self::show_toast`]).
    toast: shelbi_app::toast::ToastSlot,
    focus_handle: FocusHandle,
    keymaps: Keymaps,
    palette_chord: String,
    /// The window is the key window of the frontmost app: the menu bar shows
    /// its commands, and its notices are suppressed for what it shows.
    active: bool,
    /// Turns this project's refreshes into system notifications.
    notifier: notify::Tracker,
    /// The user's notification switches (`desktop.notifications`).
    notify_prefs: DesktopNotifications,
    window_state: WindowState,
    /// Bumped on every state change worth saving; a debounced save only
    /// writes if no newer change followed it.
    save_generation: u64,
    _feed: Option<FeedSubscription>,
    _feed_task: Option<Task<()>>,
    /// The window's own subscriptions (bounds, activation, quit).
    _subscriptions: Vec<Subscription>,
    /// The project-bound views' subscriptions, dropped with them on a switch.
    _view_subscriptions: Vec<Subscription>,
    /// The workflows a test's window was asked to open the editor of.
    #[cfg(test)]
    edited_workflows: Vec<String>,
    /// The agents a test's window was asked to open the details of.
    #[cfg(test)]
    edited_agents: Vec<String>,
    /// The forms Settings ▸ Workspaces asked for, in order.
    #[cfg(test)]
    pool_forms: Vec<Intent>,
    /// The New / Edit workspace dialog or a removal's confirmation, over the
    /// whole window while Settings shows.
    pool_dialog: Option<(Entity<WorkspaceDialog>, Subscription)>,
    /// Contact Us, over the whole window, with the focus to hand back when
    /// it closes. It belongs to no project, so a switch keeps it.
    feedback: Option<(Entity<FeedbackDialog>, Subscription, Option<FocusHandle>)>,
    /// Set Up Simulators, over the whole window, with the focus to hand back
    /// when it closes. It is this computer's, so a project switch keeps it.
    sim_setup: Option<(Entity<SimSetupDialog>, Subscription, Option<FocusHandle>)>,
    /// A simulator picked while simulators weren't set up: it opens once
    /// Set Up Simulators saves (`app_sim_panes.rs`).
    pub(crate) sim_waiting_setup: Option<sim_panes_host::WaitingSim>,
    /// Simulators…' Open in Pane, for the split it asked for.
    pub(crate) sim_waiting_split: Option<sim_panes_host::SimSplit>,
    /// A simulator pill's menu (a right-click on it, `app_sim_pills.rs`).
    pub(crate) sim_pill_menu: Option<crate::views::sim_pill_menu::SimPillMenu>,
    /// New task, over the whole window, with the focus to hand back when it
    /// closes.
    new_task: Option<(Entity<NewTaskDialog>, Subscription, Option<FocusHandle>)>,
    /// Connect to Remote Session, over the whole window, with the focus to
    /// hand back when it closes. Like Contact Us, a switch keeps it.
    connect: Option<(Entity<ConnectDialog>, Subscription, Option<FocusHandle>)>,
    /// How often a pool change asked the feed for a refresh.
    #[cfg(test)]
    pool_refreshes: usize,
    /// The shell has been drawn at least once (gpui has a frame to answer
    /// action-availability questions from).
    drawn_once: bool,
    /// Test seam: when set, [`Self::run`] records the host calls a command
    /// dispatches here instead of performing them, and the palette's inputs
    /// stay the ones the test set (no disk read).
    #[cfg(any(test, feature = "visual-check"))]
    tap: Option<std::rc::Rc<std::cell::RefCell<Vec<HostCall>>>>,
    /// Test seam: the Review view's deps (fake sessions and daemon ops).
    #[cfg(any(test, feature = "visual-check"))]
    review_deps: Option<ReviewDeps>,
    /// Test seam: the Workspace view's deps, likewise.
    #[cfg(any(test, feature = "visual-check"))]
    workspace_deps: Option<WorkspaceDeps>,
    /// Test seam: builds the chat's deps (each chat a switch builds).
    #[cfg(any(test, feature = "visual-check"))]
    chat_deps: Option<Rc<dyn Fn() -> ChatDeps>>,
    /// `--bench-push`'s frame probe: each frame's render start, paint end
    /// and column position.
    #[cfg(feature = "visual-check")]
    probe: Option<Rc<std::cell::RefCell<crate::bench_push::Probe>>>,
}

impl ShelbiWindow {
    pub fn new(
        handle: ProjectHandle,
        remote: Option<RemoteWindow>,
        slot: usize,
        window_state: WindowState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let shared_ready = cx.try_global::<Shell>().and_then(|s| s.ready.clone());
        let mut this = Self::build_on(&handle.key().clone(), window_state, window, cx);
        if let Some(remote) = remote {
            this.become_remote(handle, remote, window, cx);
        }
        this.slot = slot;
        // Where the project was left (a small local read: a new window may
        // open before the catalog has prefetched it).
        let saved = if persists(cx) {
            ProjectViewState::load(this.project_handle.key())
        } else {
            ProjectViewState::default()
        };
        this.adopt_view_state(saved);
        // The feed and keymaps only read local state: start them now, so the
        // shell has data the moment bootstrap is done.
        this.start_feed(window, cx);
        this.load_keymaps(cx);
        this.prefetch_activity = true;
        this.prefetch_activity();
        match shared_ready {
            Some(ready) => this.on_ready(ready, cx),
            None => this.start_bootstrap(cx),
        }
        this.observe_window(window, cx);
        this.load_notify_prefs(cx);
        window.set_window_title(&this.window_title());
        this
    }

    /// A window with no project yet: one holding only a New tab (torn off
    /// its window). [`Self::open_new_tab`] brings its launch screen up.
    fn new_blank(slot: usize, window_state: WindowState, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let shared_ready = cx.try_global::<Shell>().and_then(|s| s.ready.clone());
        let mut this = Self::build("", window_state, window, cx);
        this.slot = slot;
        // No project: nothing opens on ready.
        this.chooser = true;
        this.load_keymaps(cx);
        match shared_ready {
            Some(ready) => this.on_ready(ready, cx),
            None => this.start_bootstrap(cx),
        }
        this.observe_window(window, cx);
        this.load_notify_prefs(cx);
        this
    }

    /// Follow the window: its frame and display (saved), its activation,
    /// and the app quitting.
    fn observe_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.observe_places(window, cx);
        let this = self;
        // The frame is relative to the window's display, so the two are saved
        // together. gpui reads a window's bounds from its current screen but
        // updates the window's display only on AppKit's screen-change
        // notification, so a move onto another display can report the new
        // bounds with the old display: the display change records both again.
        this._subscriptions.push(cx.observe_window_bounds(window, |this, window, cx| {
            this.record_frame(window, cx);
        }));
        this._subscriptions.push(cx.observe_window_display(window, |this, window, cx| {
            this.record_frame(window, cx);
        }));
        // What had the keyboard went away, or let it go: the next frame gives
        // it back to its region (`sync_surfaces`).
        this._subscriptions.push(cx.on_focus_lost(window, |_, _, cx| cx.notify()));
        this._subscriptions.push(cx.observe_window_activation(window, |this, window, cx| {
            this.active = window.is_window_active();
            if this.active {
                this.on_activated(cx);
            } else if this.command_held {
                // ⌘-Tab away: the release goes to another app.
                this.command_held = false;
                cx.notify();
            }
        }));
        // Quitting (⌘Q, Detach) closes no window one by one: save where this
        // one's project was left now.
        this._subscriptions.push(cx.on_app_quit(|this, cx| {
            if let Some((project, state)) = this.view_state_to_save(cx) {
                if let Err(e) = state.save(&project) {
                    tracing::warn!(error = %e, "could not save the project's view state");
                }
            }
            // The panes as the app goes (`quit_panes`): kept for the next
            // launch, or with Restore off, the shell tabs ended.
            this.quit_panes(cx);
            this.record_slot(cx);
            // Every window's quit writes them: the newest stay.
            let slots = launch_host::SlotsWrite::of(cx);
            cx.background_executor().spawn(async move {
                if let Some(slots) = slots {
                    slots.write();
                }
            })
        }));
    }

    /// Make this freshly built window's project `remote`'s, on the host:
    /// read and attached over the host's link. Before anything reads or
    /// attaches. The first frame paints the listing's name for the project.
    /// The app's machine registry holds the host too (its one watch).
    fn become_remote(&mut self, handle: ProjectHandle, remote: RemoteWindow, window: &mut Window, cx: &mut Context<Self>) {
        debug_assert_eq!(handle.name(), self.project);
        if let Some(label) = remote.label_of(&self.project) {
            self.model.project_label = label;
        }
        self.notifier = notify::Tracker::new(&handle.key().to_string());
        self.project_handle = handle;
        self.registry.update(cx, |r, cx| r.adopt(&remote, cx));
        let host = remote.host().to_string();
        self.hosts.entry(host).or_default().remote = Some(remote);
        window.set_window_title(&self.window_title());
    }

    /// The host the selected tab's project is on, `None` for one here (or
    /// no project).
    fn shown_host(&self) -> Option<&str> {
        if self.chooser {
            return None;
        }
        self.project_handle.key().host()
    }

    /// The selected tab's host, as the window keeps it.
    fn shown_host_tabs(&self) -> Option<&HostTabs> {
        self.hosts.get(self.shown_host()?)
    }

    /// The selected tab's host connection, when its project is on another
    /// machine whose host is open.
    fn remote(&self) -> Option<&RemoteWindow> {
        self.shown_host_tabs()?.remote.as_ref()
    }

    /// What the shown remote project's machine and this one have in common.
    fn agreement(&self) -> Option<Arc<shelbi_app::launch::window::WindowAgreement>> {
        use shelbi_app::source::remote::RelayLink;
        self.remote()?.link.agreement()
    }

    /// What the shown remote project's window opened without, and the machine
    /// to update for it: a line along the foot until it's dismissed.
    fn missing_line(&self) -> Option<SharedString> {
        let line = self.agreement()?.notice()?;
        (self.missing_dismissed.as_deref() != Some(&*line)).then(|| line.into())
    }

    /// `host`'s connection, when it is open here.
    fn host_remote(&self, host: &str) -> Option<&RemoteWindow> {
        self.hosts.get(host)?.remote.as_ref()
    }

    /// The hosts this window has tabs on (or shows, or is opening).
    fn hosts_here(&self) -> impl Iterator<Item = &str> {
        self.hosts.keys().map(String::as_str)
    }

    /// Take `remote`'s host in (`mixed-host-tabs`): a host this window
    /// hadn't opened gets it; one already open over the same link keeps it,
    /// and takes the newer listing. The app's machine registry holds it too
    /// (its one link watch, whichever windows have tabs on it).
    pub(crate) fn adopt_host(&mut self, remote: RemoteWindow, cx: &mut Context<Self>) {
        let host = remote.host().to_string();
        self.registry.update(cx, |r, cx| r.adopt(&remote, cx));
        let entry = self.hosts.entry(host).or_default();
        match &mut entry.remote {
            Some(open) if Arc::ptr_eq(&open.link, &remote.link) => {
                open.listing = remote.listing;
                open.session.user = remote.session.user;
            }
            _ => entry.remote = Some(remote),
        }
        entry.opening = HostOpening::Idle;
        cx.notify();
    }

    /// A remote project opened here (picked on the New tab, Connect, the
    /// launch window, a host opened again): the window moves to its machine
    /// ([`Self::switch_machine`]) and its tab is selected there, in the New
    /// tab's place when that is selected on that machine.
    pub(crate) fn open_remote_tab(&mut self, remote: RemoteWindow, window: &mut Window, cx: &mut Context<Self>) {
        let key = remote.key();
        // The app's registry holds the host (the newer listing, the same
        // link): a switch to its machine adopts it from there, connecting
        // nothing.
        self.registry.update(cx, |r, cx| r.adopt(&remote, cx));
        if self.machine.host() == key.host() {
            self.adopt_host(remote, cx);
            self.ask_for(&key, cx);
            if self.match_tabs(window, cx) {
                return;
            }
        }
        self.switch_to_key(&key, window, cx);
    }

    /// The Connect dialog connected to `remote`'s machine from this window:
    /// it moves there, if it isn't there yet, and shows what is open there.
    fn open_machine_here(&mut self, remote: RemoteWindow, window: &mut Window, cx: &mut Context<Self>) {
        let machine = MachineId::from_host(Some(remote.host()));
        self.match_again(remote.host());
        self.registry.update(cx, |r, cx| r.adopt(&remote, cx));
        if self.machine == machine {
            self.adopt_host(remote, cx);
            self.match_tabs(window, cx);
            return;
        }
        let used_new_tab = self.on_new_tab();
        self.switch_machine_with(machine, None, used_new_tab, window, cx);
    }

    // --- the window's machine (`ms-window-machine`) ------------------------

    /// The machine the window is on.
    pub(crate) fn machine(&self) -> &MachineId {
        &self.machine
    }

    /// The selected tab's id: a project's (shown, or its host still
    /// opening), the New tab's or a shell's; `None` on the empty chooser or
    /// a machine screen with no tab.
    fn selected_tab(&self) -> Option<String> {
        if !self.chooser {
            return Some(self.shown_id());
        }
        if self.new_tab.is_some() {
            return Some(NEW_TAB.to_string());
        }
        if let Some(shell) = &self.shell {
            return Some(shell.clone());
        }
        self.pending.as_ref().map(tab_id)
    }

    /// Move the window to machine `to` (`ms-window-machine`, plan 2.3): the
    /// shown project is left as a tab switch leaves it (its view state
    /// saved, its views torn down; their sessions detach and keep running on
    /// their daemon), this machine's tab set is parked with its selected tab,
    /// and `to`'s set comes back with the tab selected there. The first time
    /// since a remote was connected, its tabs are what is open there
    /// ([`Self::match_remote`]). A local shell tab parked with this Mac's set keeps
    /// running.
    ///
    /// Connects nothing: a remote held by the app's registry is adopted from
    /// it (the same link). One that isn't connected shows its selected tab's
    /// machine screen while it connects (a pending tab), or with no tab yet,
    /// the machine screen alone until its listing comes.
    pub(crate) fn switch_machine(&mut self, to: MachineId, window: &mut Window, cx: &mut Context<Self>) {
        self.switch_machine_then(to, None, window, cx);
    }

    /// [`Self::switch_machine`], then select `then`'s tab (a project on
    /// `to`) instead of the one left selected there. A pick from the New tab
    /// that moves the window takes the New tab's place: it goes from the set
    /// left, whose selection falls to its neighbor.
    fn switch_machine_then(&mut self, to: MachineId, then: Option<ProjectKey>, window: &mut Window, cx: &mut Context<Self>) {
        let used_new_tab = then.is_some() && self.on_new_tab();
        self.switch_machine_with(to, then, used_new_tab, window, cx);
    }

    /// A machine picked on the window's New tab (`ms-new-tab-machines`): the
    /// window moves there ([`Self::switch_machine`]) and the New tab, used
    /// up by the pick, stays behind in no set. A remote the app's registry
    /// doesn't have up is connected first (a recent machine; a red one,
    /// tried again now; one connecting already is joined): the window shows
    /// its machine screen at once, then its tabs, or why it couldn't, with
    /// Switch to This Mac throughout.
    pub(crate) fn pick_machine(&mut self, to: MachineId, window: &mut Window, cx: &mut Context<Self>) {
        if to == self.machine {
            return;
        }
        if let Some(host) = to.host() {
            self.connect_machine(host, cx);
        }
        let used_new_tab = self.on_new_tab();
        self.switch_machine_with(to, None, used_new_tab, window, cx);
    }

    /// Ask the app's registry to connect `host` unless it's up or on its
    /// way: a recent machine, or a red one (tried again now). The window
    /// learns how it went from the registry (observed): its listing lands
    /// it on its tabs ([`Self::registry_changed`]), a failure shows on its
    /// machine screen.
    fn connect_machine(&mut self, host: &str, cx: &mut Context<Self>) {
        match self.registry.read(cx).status(host) {
            MachineStatus::Connected | MachineStatus::Connecting | MachineStatus::Reconnecting => {}
            MachineStatus::Recent => self
                .registry
                .update(cx, |r, cx| r.connect_machine(host, Box::new(|_, _| {}), cx)),
            MachineStatus::Error(_) => self.registry.update(cx, |r, cx| r.retry(host, cx)),
        }
    }

    /// [`Self::switch_machine_then`]; `used_new_tab`: the pick was made on
    /// the selected New tab, which goes from the set left (its selection
    /// falling to its neighbor).
    fn switch_machine_with(
        &mut self,
        to: MachineId,
        then: Option<ProjectKey>,
        used_new_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if to == self.machine {
            if let Some(key) = then {
                self.switch_to_key(&key, window, cx);
            }
            return;
        }
        let from = self.machine.clone();
        self.tab_menu.close((self.clock)());
        self.switcher.close((self.clock)());
        let mut selected = self.selected_tab();
        if used_new_tab {
            selected = self.tabs.neighbor(NEW_TAB).map(str::to_string);
            self.tabs.remove(NEW_TAB);
        }
        if self.chooser {
            // No project's views to tear down; an overlay over the New tab
            // or a shell goes with it.
            self.overlay = None;
            self.overlay_opened = None;
            self.client.close_overlay();
        } else {
            self.remember_view_state(cx);
            self.teardown_project(window, cx);
        }
        self.chooser = true;
        self.new_tab = None;
        self._new_tab_shell = None;
        self.shell = None;
        self.pending = None;
        if !matches!(self.route, Route::View) {
            self.set_route(Route::View);
        }
        let parked = std::mem::replace(&mut self.tabs, ProjectTabs::empty_on(to.clone()));
        self.place_tab_pill = true;
        machine_tabs::park(&mut self.away, MachineTabs::new(parked, selected));
        self.machine = to.clone();
        // The machine this window leaves may be one whose first connect
        // failed while it was on it: let go now if no window is on it.
        if from.host().is_some() {
            cx.defer(crate::machine_registry::sweep);
        }
        // The switcher is app-wide (plan 3.4): the other windows repaint.
        cx.defer(|cx| {
            for handle in shelbi_windows(cx) {
                let _ = handle.update(cx, |_, _, cx| cx.notify());
            }
        });
        let mut selected = None;
        if let Some(set) = self.away.remove(&to) {
            selected = set.selection().map(str::to_string);
            self.tabs = set.tabs;
        }
        self.waited_on = None;
        self.asked = None;
        if let Some(key) = &then {
            self.ask_for(key, cx);
        }
        let matched = self.match_remote(selected.clone(), window, cx);
        if let Some(key) = &then {
            self.tabs.insert(&tab_id(key));
        }
        self.model = SidebarModel::skeleton("");
        self.palette_inputs = PaletteInputs::default();
        self.tabs_changed(cx);
        if to.is_local() {
            self.sync_tabs(cx);
        }
        tracing::info!(?from, ?to, "the window switched machine");
        self.note_place(window.is_window_active(), cx);
        if !from.is_local() {
            // A machine that never connected is let go once no window is on
            // it (hollow again), whether or not the window had a tab there.
            cx.defer(crate::machine_registry::sweep);
        }
        let target = then
            .map(|key| tab_id(&key))
            .or(matched)
            .or(selected)
            .or_else(|| self.tabs.order().first().cloned());
        match target {
            Some(id) => self.switch_to(&id, window, cx),
            None if to.is_local() => self.show_chooser(window, cx),
            None => self.show_machine_screen(window, cx),
        }
        self.note_waiting(cx);
        // Its projects may have come or gone since the window was last here
        // (plan 2.2: a switch refreshes the listing; a host not held yet
        // reads one as it connects).
        if let Some(host) = to.host() {
            self.registry.update(cx, |r, cx| r.refresh_listing(host, cx));
        }
    }

    /// Take project tab `id` out of the set its machine has waiting here
    /// while the window is on another (its project was quit). A set left with
    /// no tab holds a New tab, selected, so coming back to that machine lands
    /// on it (plan 6.4). Whether a set changed.
    fn drop_from_away(&mut self, id: &str) -> bool {
        let Some(set) = crate::project_tabs::machine_of(id).and_then(|m| self.away.get_mut(&m)) else {
            return false;
        };
        if !set.tabs.remove(id) {
            return false;
        }
        if set.tabs.is_empty() {
            set.tabs.insert(NEW_TAB);
            set.selected = Some(NEW_TAB.to_string());
        }
        true
    }

    /// The window is on a remote machine with no tab yet, waiting for its
    /// listing (its machine screen shows): no project, New tab, shell or
    /// pending tab.
    fn awaiting_machine(&self) -> bool {
        self.chooser
            && !self.machine.is_local()
            && self.new_tab.is_none()
            && self.pending.is_none()
            && self.shell.is_none()
    }

    /// Show the remote machine the window is on with no tab selected: its
    /// machine screen, until the registry has its listing
    /// ([`Self::registry_changed`] then lands on what is open there).
    fn show_machine_screen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.chooser {
            self.remember_view_state(cx);
            self.teardown_project(window, cx);
        }
        self.chooser = true;
        self.new_tab = None;
        self.pending = None;
        self.shell = None;
        self.forget_idle_hosts(cx);
        self.model = SidebarModel::skeleton("");
        self.palette_inputs = PaletteInputs::default();
        let host = self.machine.host().unwrap_or_default();
        window.set_window_title(shelbi_app::remote_window::bare_host(host));
        self.record_slot(cx);
        self.sync_menus(cx);
        cx.notify();
    }

    /// The app's registry changed (a redraw), and a window whose remote
    /// machine was connected takes the tabs open there
    /// ([`Self::match_remote`]).
    ///
    /// The shells on other machines follow it as well: those whose machine
    /// came up open, those whose machine was let go wait, and what was closed
    /// while a machine was away ends there (`app_far_shells.rs`).
    fn registry_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.check_far_links(window, cx);
        self.match_tabs(window, cx);
        self.wake_far_shells(window, cx);
        self.settle_far_ends(cx);
        cx.notify();
    }

    /// The window's machine screen's Switch to This Mac.
    fn switch_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.switch_machine(MachineId::Local, window, cx);
    }

    // --- the machine switcher (`ms-switcher-ui`) ----------------------------

    /// Whether the app wants the switcher in this window's bar (plan 3.4):
    /// the registry holds a remote (connecting, connected, reconnecting or
    /// red), or any window is on one. App-wide: every window observes the
    /// registry, and a window changing machine repaints the others.
    fn switcher_wanted(&self, cx: &App) -> bool {
        !self.machine.is_local()
            || !self.registry.read(cx).held().is_empty()
            || shelbi_windows(cx)
                .into_iter()
                .filter_map(|h| h.read(cx).ok())
                .any(|w| !w.machine.is_local())
    }

    /// Record whether the switcher is wanted ([`Self::switcher_shown`]); on
    /// a change, rebuild the menus after this frame, so View ▸ Switch
    /// Machine… comes and goes with the switcher.
    fn note_switcher_shown(&mut self, wants: bool, cx: &mut Context<Self>) {
        if self.switcher_shown == wants {
            return;
        }
        self.switcher_shown = wants;
        let this = cx.entity().downgrade();
        cx.defer(move |cx| {
            this.update(cx, |w, cx| w.sync_menus(cx)).ok();
        });
    }

    /// The machines the switcher's menu lists now ([`machine_switcher::rows`]).
    fn machine_rows(&self, cx: &App) -> Vec<machine_switcher::MachineRow> {
        let recents = crate::platform::launch::services(cx).recents.machines();
        let held = self.registry.read(cx).held();
        machine_switcher::rows(&self.machine, this_mac(), &held, &recents)
    }

    /// The switcher as this frame draws it.
    fn switcher_props<'a>(
        &'a self,
        phase: f32,
        menu_phase: Option<f32>,
        focused: bool,
        window_width: f32,
        cx: &App,
    ) -> machine_switcher::SwitcherProps<'a> {
        let registry = self.registry.read(cx);
        let status_of = |id: &MachineId| match id {
            MachineId::Local => MachineStatus::Connected,
            MachineId::Host(host) => registry.status(host),
        };
        let name = self
            .switcher
            .rows()
            .iter()
            .find(|r| r.id == self.machine)
            .map(|r| r.name.clone())
            .unwrap_or_else(|| match &self.machine {
                MachineId::Local => this_mac().to_string(),
                MachineId::Host(host) => shelbi_app::remote_window::bare_host(host).to_string(),
            });
        let status = status_of(&self.machine);
        // The button never shows a hollow ring: a remote the window is on
        // and nothing is connecting yet is on its way (yellow).
        let dot = match registry.dot(&self.machine) {
            Dot::Hollow => Dot::Yellow,
            dot => dot,
        };
        let now = registry.wall();
        let offline_of = |id: &MachineId| id.host().and_then(|host| registry.offline(host));
        let menu = menu_phase.map(|phase| machine_switcher::MenuProps {
            rows: self
                .switcher
                .rows()
                .iter()
                .map(|row| {
                    let (status, offline) = (status_of(&row.id), offline_of(&row.id));
                    machine_switcher::RowLook {
                        dot: registry.dot(&row.id),
                        said: machine_switcher::spoken(&row.id, &status, offline, now),
                        offline: status.offline_or(offline).map(|o| machine_switcher::offline_tooltip(o, now)),
                        row,
                    }
                })
                .collect(),
            highlight: self.switcher.highlight(),
            phase,
            open: self.switcher.is_open(),
            row_menu: self.switcher.row_menu_machine().map(|machine| {
                let held = machine.host().is_some_and(|h| registry.is_held(h));
                (
                    machine.clone(),
                    machine_switcher::row_actions(machine, held),
                    self.switcher.row_menu_action(),
                )
            }),
            row_menu_anchor: self.switcher.row_menu_anchor.clone(),
        });
        // Who and where, once the far listing named its user.
        let address = self
            .remote()
            .filter(|r| self.machine.host() == Some(r.session.host.as_str()) && !r.session.user.is_empty())
            .map(|r| format!("{}@{}", r.session.user, shelbi_app::remote_window::bare_host(&r.session.host)));
        machine_switcher::SwitcherProps {
            switcher: &self.switcher,
            focus: &self.switcher_focus,
            said: machine_switcher::spoken(&self.machine, &status, None, now),
            name,
            address,
            dot,
            phase,
            narrow: window_width < machine_switcher::NARROW_W,
            focused,
            menu,
        }
    }

    /// Open the switcher's menu on the machines as they are now; `keyboard`
    /// lights the window's machine. The menu takes the keys: the window's
    /// own focus, as the tab menu's (the bar is beside the element whose
    /// capture handler reads them, not in it), given back to the button or
    /// wherever it was when the menu closes without a pick.
    fn open_machine_menu(&mut self, keyboard: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.switcher.is_open() {
            return;
        }
        self.tab_menu.close((self.clock)());
        let rows = self.machine_rows(cx);
        self.switcher.focus_before = window.focused(cx);
        self.switcher.open(rows, keyboard, (self.clock)());
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// Close the switcher's menu; `give_back` returns focus to where it was
    /// (Esc, a press outside): a pick moves it with the window instead.
    fn close_machine_menu(&mut self, give_back: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.switcher.is_open() {
            return;
        }
        self.switcher.close((self.clock)());
        let before = self.switcher.focus_before.take();
        if give_back {
            self.give_keys_back(before, window, cx);
        }
        cx.notify();
    }

    /// ⇧⌘M (Ctrl+Shift+M on Linux) or ⌘⌘: run Switch Machine…, or close its
    /// menu again (focus back where it was) while it's open.
    fn toggle_machine_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.switcher.is_open() {
            self.close_machine_menu(true, window, cx);
        } else {
            self.run(CommandKind::SwitchMachine, window, cx);
        }
    }

    /// Whether an overlay or a dialog has the keyboard, so ⌘⌘ does nothing.
    fn keys_are_a_dialogs(&self, cx: &App) -> bool {
        self.overlay.is_some()
            || self.modal_open()
            || self.ssh_dialog(cx).is_some()
            || matches!(&self.route, Route::Settings(view) if view.read(cx).holds_keys(cx))
    }

    /// The switcher's keys while its menu is open: ↑/↓ (Tab too), Return,
    /// Esc, a letter's type-ahead, and the row menu's own while it shows.
    /// `true` when the key was the menu's.
    fn switcher_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let key = event.keystroke.key.as_str();
        let mods = &event.keystroke.modifiers;
        if mods.platform || mods.control || mods.alt {
            return false;
        }
        if self.switcher.row_menu_open() {
            match key {
                "up" => self.switcher.step_row_menu(-1),
                "down" | "tab" => self.switcher.step_row_menu(1),
                "escape" | "left" => self.switcher.close_row_menu(),
                "enter" => {
                    if let (Some(machine), Some(action)) =
                        (self.switcher.row_menu_machine().cloned(), self.switcher.row_menu_action())
                    {
                        self.machine_row_action(machine, action, window, cx);
                    }
                }
                _ => {}
            }
            return true;
        }
        match key {
            "up" => self.switcher.step(-1),
            "tab" if mods.shift => self.switcher.step(-1),
            "down" | "tab" => self.switcher.step(1),
            "escape" => self.close_machine_menu(true, window, cx),
            "enter" | "space" => match self.switcher.highlight() {
                Some(machine_switcher::MenuItem::Connect) => {
                    self.sidebar_event(SidebarEvent::ConnectFromSwitcher, window, cx)
                }
                Some(item) => {
                    if let Some(machine) = self.switcher.row(item).map(|r| r.id.clone()) {
                        self.pick_from_switcher(machine, window, cx);
                    }
                }
                None => {}
            },
            // The row menu from the keys (the context-menu key's stand-in).
            "right" => {
                if let Some(machine) = self.switcher.highlight().and_then(|i| self.switcher.row(i)).map(|r| r.id.clone()) {
                    self.switcher.row_menu_anchor.set(self.switcher.anchor.get());
                    self.open_machine_row_menu(machine, true, cx);
                }
            }
            _ => {
                let mut chars = key.chars();
                if let (Some(ch), None) = (chars.next(), chars.next()) {
                    if ch.is_alphanumeric() {
                        self.switcher.type_ahead(ch);
                    }
                }
            }
        }
        true
    }

    /// A machine picked in the switcher (plan 3.2): the window's own closes
    /// the menu; This Mac and a connected or connecting machine switch at
    /// once; a red one switches and tries again now; a hollow one (a recent
    /// machine not connected) connects and switches at once, so the window
    /// says "Connecting to devbox…" while it does and can leave.
    /// The New tab, if the window shows one, stays in the set left (the
    /// pick wasn't made on it, as [`Self::pick_machine`]'s is).
    pub(crate) fn pick_from_switcher(&mut self, machine: MachineId, window: &mut Window, cx: &mut Context<Self>) {
        let same = machine == self.machine;
        self.close_machine_menu(same, window, cx);
        if same {
            return;
        }
        if let Some(host) = machine.host() {
            tracing::info!(host, status = ?self.registry.read(cx).status(host), "a machine picked in the switcher");
            self.connect_machine(host, cx);
        }
        self.switch_machine(machine, window, cx);
    }

    /// Open `machine`'s row menu (its anchor already set).
    fn open_machine_row_menu(&mut self, machine: MachineId, keyboard: bool, cx: &mut Context<Self>) {
        if !self.switcher.is_open() {
            return;
        }
        let held = machine.host().is_some_and(|h| self.registry.read(cx).is_held(h));
        let actions = machine_switcher::row_actions(&machine, held);
        self.switcher.open_row_menu(machine, actions, keyboard);
        cx.notify();
    }

    /// One of a machine row's actions (plan 3.3, 2.6, 5.1).
    fn machine_row_action(
        &mut self,
        machine: MachineId,
        action: machine_switcher::RowAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use machine_switcher::RowAction;
        tracing::info!(?machine, ?action, "a machine row's action");
        match action {
            RowAction::OpenInNewWindow => {
                self.close_machine_menu(false, window, cx);
                cx.defer(move |cx| {
                    open_machine_window(machine, None, true, cx);
                });
            }
            RowAction::Disconnect => {
                self.close_machine_menu(true, window, cx);
                if let Some(host) = machine.host().map(str::to_string) {
                    self.registry.update(cx, |r, cx| r.disconnect(&host, cx));
                }
            }
            RowAction::RemoveFromRecents => {
                let Some(host) = machine.host().map(str::to_string) else {
                    return;
                };
                if self.registry.read(cx).is_held(&host) {
                    // Only a machine that isn't held can be forgotten.
                    self.switcher.close_row_menu();
                    return;
                }
                if let Err(error) = crate::platform::launch::services(cx).recents.forget_machine(&host) {
                    tracing::warn!(host, %error, "couldn't forget a recent machine");
                    self.flash(format!("Couldn't remove {} from Recents.", shelbi_app::remote_window::bare_host(&host)), cx);
                }
                // The menu stays, without the row.
                let rows = self.machine_rows(cx);
                self.switcher.close_row_menu();
                self.switcher.open(rows, false, (self.clock)());
            }
        }
        cx.notify();
    }

    /// Hosts no tab is on any more (and the selected project isn't on) go
    /// from the window. A connected host stays held by the app's registry
    /// (until Disconnect); one that never connected is let go there once no
    /// window has a tab on it ([`crate::machine_registry::sweep`]).
    fn forget_idle_hosts(&mut self, cx: &mut Context<Self>) {
        let shown = self.shown_host().map(str::to_string);
        let pending = self.pending.as_ref().and_then(|k| k.host()).map(str::to_string);
        let tabs = &self.tabs;
        let before = self.hosts.len();
        self.hosts
            .retain(|host, _| tabs.has_host(host) || shown.as_deref() == Some(host) || pending.as_deref() == Some(host));
        if self.hosts.len() != before {
            cx.defer(crate::machine_registry::sweep);
        }
    }

    /// The window's title: the project's name, and for one on another
    /// machine who and where first (`jlong@devbox · Shelbi`).
    fn window_title(&self) -> String {
        if let Some(key) = self.pending.as_ref().filter(|_| self.chooser) {
            let host = shelbi_app::remote_window::bare_host(key.host().unwrap_or_default());
            return format!("{host} · {}", key.name);
        }
        match self.remote() {
            Some(r) => shelbi_app::remote_window::window_title(&r.session.user, &r.session.host, &self.model.project_label),
            None => self.model.project_label.clone(),
        }
    }

    /// Whether the selected tab's project is on another machine.
    #[cfg(test)]
    pub fn is_remote(&self) -> bool {
        self.remote().is_some()
    }

    /// What the machine registry said beyond a redraw: a link back up
    /// refreshes the selected tab when it's on that host; a host let go is
    /// let go here too.
    fn machine_event(&mut self, event: &MachineEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            MachineEvent::Reconnected(host) => {
                if self.shown_host() == Some(host.as_str()) {
                    self.request_refresh();
                    #[cfg(test)]
                    {
                        self.reconnect_refreshes += 1;
                    }
                }
            }
            MachineEvent::Released(host) => self.host_released(host, window, cx),
            MachineEvent::Listed(host) => self.listing_refreshed(host, window, cx),
            // Its tab waiting on the host opens it (the registry is already
            // connecting: this joins).
            MachineEvent::CameBack(host) | MachineEvent::SetUp(host) => {
                if self.pending.as_ref().is_some_and(|key| key.host() == Some(host.as_str())) {
                    self.retry_pending(window, cx);
                }
            }
        }
    }

    /// A fresh listing of `host` came in (`ms-machine-scope`, plan 6.6). In
    /// a window on that machine, a tab whose project it no longer lists goes:
    /// one not selected is dropped, a flash saying so; the selected one
    /// shows the machine screen's Project gone, with Close Tab. A gone tab
    /// whose project is listed again opens again. The window's own copy of
    /// the host takes the listing (the palette lists its projects from it).
    /// A listing that failed to load never gets here: it drops nothing.
    fn listing_refreshed(&mut self, host: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.machine.host() != Some(host) {
            return;
        }
        let Some(listing) = self.registry.read(cx).remote(host).map(|r| r.listing.clone()) else {
            return;
        };
        if let Some(open) = self.hosts.get_mut(host).and_then(|h| h.remote.as_mut()) {
            open.listing = listing.clone();
        }
        let listed = |id: &str| listing.projects.iter().any(|p| p.name == tab_key(id).name);
        if let Some(back) = self.gone_tab().filter(|key| listed(&tab_id(key))).cloned() {
            tracing::info!(host, project = %back.name, "a gone project is listed again: its tab opens");
            self.gone = None;
            self.pending = None;
            self.switch_to_key(&back, window, cx);
        }
        let selected = self.selected_tab();
        let mut dropped = Vec::new();
        for id in self.tabs.projects() {
            if listed(&id) {
                continue;
            }
            if selected.as_deref() == Some(id.as_str()) {
                if self.gone_tab().is_none() {
                    self.show_gone(tab_key(&id), window, cx);
                }
            } else if self.tabs.remove(&id) {
                dropped.push(tab_key(&id).name);
            }
        }
        if dropped.is_empty() {
            return;
        }
        tracing::info!(host, ?dropped, "projects no longer on the machine: their tabs went");
        self.tabs_changed(cx);
        let host = shelbi_app::remote_window::bare_host(host);
        let line = match dropped.as_slice() {
            [one] => format!("{one} is no longer on {host}."),
            [rest @ .., last] => format!("{} and {last} are no longer on {host}.", rest.join(", ")),
            [] => unreachable!(),
        };
        self.flash(line, cx);
    }

    /// The pending tab whose project is gone from its machine, while it is
    /// selected ([`Self::gone`]).
    fn gone_tab(&self) -> Option<&ProjectKey> {
        self.gone.as_ref().filter(|key| self.on_pending_tab() && self.pending.as_ref() == Some(*key))
    }

    /// The selected tab's project `key` is gone from its machine: its panes
    /// close (nothing is left to attach), and the tab shows Project gone.
    fn show_gone(&mut self, key: ProjectKey, window: &mut Window, cx: &mut Context<Self>) {
        self.tab_menu.close((self.clock)());
        if !self.chooser {
            self.teardown_project(window, cx);
        }
        self.chooser = true;
        self.new_tab = None;
        self.shell = None;
        if !matches!(self.route, Route::View) {
            self.set_route(Route::View);
        }
        self.model = SidebarModel::skeleton("");
        self.palette_inputs = PaletteInputs::default();
        window.set_window_title(&format!(
            "{} · {}",
            shelbi_app::remote_window::bare_host(key.host().unwrap_or_default()),
            key.name
        ));
        self.pending = Some(key.clone());
        self.gone = Some(key);
        self.record_slot(cx);
        self.sync_menus(cx);
        cx.notify();
    }

    /// Close Tab on the Project gone screen: the tab goes (there is nothing
    /// to quit) and the window moves to its neighbor, else a New tab on the
    /// machine.
    fn close_gone_tab(&mut self, key: &ProjectKey, window: &mut Window, cx: &mut Context<Self>) {
        let id = tab_id(key);
        let neighbor = self.tabs.neighbor(&id).map(str::to_string);
        self.gone = None;
        self.pending = None;
        if self.tabs.remove(&id) {
            self.tabs_changed(cx);
        }
        match neighbor {
            Some(next) => self.switch_to(&next, window, cx),
            None => self.open_new_tab(window, cx),
        }
    }

    /// `host` was let go (Disconnect): the window drops its hold on the
    /// host's link, and a window on that machine moves to this Mac
    /// (`ms-window-machine`, plan 3.3): its panes close (their far sessions
    /// keep running) and its tabs there wait in its away set, so going back
    /// connects again and restores them.
    fn host_released(&mut self, host: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(entry) = self.hosts.get_mut(host) {
            entry.remote = None;
            entry.opening = HostOpening::Failed(released_line(host).into());
        }
        if self.machine.host() == Some(host) {
            self.switch_machine(MachineId::Local, window, cx);
        }
        self.check_far_links(window, cx);
        cx.notify();
    }

    /// `host` no longer opens natively (it was upgraded, or this Mac was,
    /// while the window was away): every window's tabs of it show `line` with
    /// Reopen in place of the shell, the selected ones' panes closing on the
    /// next frame ([`Self::close_remote_panes`]). The registry's watch finds
    /// it on its own; a test says so here.
    #[cfg(test)]
    fn host_changed(&mut self, host: &str, line: String, cx: &mut Context<Self>) {
        let error = RemoteError::NoLongerNative {
            message: line,
            host: host.to_string(),
        };
        self.registry.update(cx, |r, cx| r.fail_now(host, error, cx));
    }

    /// Close the selected tab's panes (their sessions detach; the far
    /// agents keep running) and its views, its host having changed.
    /// Idempotent.
    fn close_remote_panes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.chat.is_some()
            || self.workspace.is_some()
            || self.review.is_some()
            || self.issues.is_some()
            || self.activity.is_some()
            || self.machines.is_some()
            || self.jobs_reminders.is_some()
            || self.changelog.is_some()
            || self.docs.is_some();
        if open {
            self.teardown_project(window, cx);
        }
    }

    /// Reopen (the selected tab's, its host having changed): the window lets
    /// its hold on the host go and opens it again, deciding afresh
    /// ([`Self::open_host`]): the same Shelbi again shows the tab natively;
    /// any other says why in the tab, and the terminal window stays a Try
    /// Again away.
    fn reopen_remote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.shown_host().map(str::to_string) else {
            return;
        };
        let key = self.project_handle.key().clone();
        self.close_remote_panes(window, cx);
        if let Some(entry) = self.hosts.get_mut(&host) {
            *entry = HostTabs::default();
        }
        self.show_pending(key, window, cx);
    }

    /// View ▸ Open in Terminal View: the selected remote project in the far
    /// machine's TUI, in a terminal window of its own beside this one (both
    /// attach to the same far sessions). A project here has it gray (the
    /// registry lists it only for a remote one); its terminal view is
    /// `shelbi` in a terminal.
    fn open_terminal_view(&mut self, cx: &mut Context<Self>) {
        let Some(remote) = self.remote() else {
            let line = format!(
                "{} is on {}: run shelbi in a terminal for its terminal view.",
                self.model.project_label,
                shelbi_app::settings::workspaces::LOCAL_PHRASE,
            );
            self.flash(line, cx);
            return;
        };
        let (session, connector) = (remote.session.clone(), remote.remote.clone());
        // Its own window, after this update (as New Window).
        cx.defer(move |cx| crate::views::remote_session::open_terminal_view(session, connector, cx));
    }

    /// Start Shelbi: start Shelbi on `host` (only ever on the user's say-so,
    /// the machine screen's button), then bring it up. The registry runs
    /// it, so every window on the host sees it land. A first connect that
    /// found it stopped (nothing held yet) connects again once it starts.
    fn start_far_daemon(&mut self, host: String, window: &mut Window, cx: &mut Context<Self>) {
        let held = self.registry.read(cx).remote(&host).is_some();
        let Some(work) = self.registry.update(cx, |r, cx| r.start_daemon(&host, cx)) else {
            return;
        };
        let name = shelbi_app::remote_window::bare_host(&host).to_string();
        self.flash(format!("Starting Shelbi on {name}…"), cx);
        if held {
            self.after_far_action(work, format!("Started Shelbi on {name}."), cx);
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            this.update_in(cx, |this, window, cx| match result {
                // Still on that host's tab: connect it now.
                Ok(()) if this.pending.as_ref().and_then(|k| k.host()) == Some(host.as_str()) => {
                    this.retry_pending(window, cx)
                }
                Ok(()) if this.waiting_shell_host() == Some(host.as_str()) => this.connect_machine(&host, cx),
                Ok(()) => this.flash(format!("Started Shelbi on {name}."), cx),
                Err(error) => {
                    this.banner = Some(error.to_string().into());
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Sign In: the user wants `host` again after refusing a sign-in, so the
    /// link may ask once more. A held machine's link is brought up again; a
    /// first connect that was refused connects again (which may ask).
    fn sign_in_to_far_host(&mut self, host: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(work) = self.registry.update(cx, |r, cx| r.sign_in(&host, cx)) else {
            if self.waiting_shell_host() == Some(host.as_str()) {
                self.connect_machine(&host, cx);
            } else {
                self.retry_pending(window, cx);
            }
            return;
        };
        let name = shelbi_app::remote_window::bare_host(&host).to_string();
        self.flash(format!("Signing in to {name}…"), cx);
        self.after_far_action(work, format!("Signed in to {name}."), cx);
    }

    /// A far action this window asked for has finished: say `done`, or what
    /// stands in its way. The registry shows what it answers itself (the
    /// machine screen) in every window on the host; anything else is this
    /// window's banner.
    fn after_far_action(&mut self, work: gpui::Task<Result<(), RemoteError>>, done: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let result = work.await;
            this.update(cx, |this, cx| match result {
                Ok(()) => this.flash(done, cx),
                Err(error) if RemoteWindow::refusal(error.clone()).is_some() => {}
                Err(error) => {
                    this.banner = Some(error.to_string().into());
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// A click on the window's machine screen.
    fn machine_click(&mut self, click: boot_view::MachineClick, window: &mut Window, cx: &mut Context<Self>) {
        use boot_view::{MachineAction, MachineClick};
        let Some(host) = self.machine.host().map(str::to_string) else {
            return;
        };
        let pending = self.on_pending_tab();
        match click {
            MachineClick::Home => self.switch_home(window, cx),
            MachineClick::ChangeHost => {
                let error = self.registry.read(cx).cause(&host).cloned();
                self.open_connect_with(Some((host, error)), window, cx);
            }
            MachineClick::TerminalView(session) => {
                let connector = crate::platform::launch::services(cx).remote;
                cx.defer(move |cx| crate::views::remote_session::open_terminal_view(session, connector, cx));
            }
            MachineClick::Install => cx.open_url(boot_view::INSTALL_URL),
            MachineClick::OpenLink(link) => crate::links::open_approval(&link, cx),
            MachineClick::Setup(press) => {
                if let Some(text) = self.registry.update(cx, |r, _| r.press_setup(&host, press)) {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                }
            }
            MachineClick::Action(action) => match action {
                MachineAction::CloseTab => {
                    if let Some(key) = self.gone_tab().cloned() {
                        self.close_gone_tab(&key, window, cx);
                    }
                }
                MachineAction::StartShelbi => self.start_far_daemon(host, window, cx),
                MachineAction::SignIn => self.sign_in_to_far_host(host, window, cx),
                MachineAction::InstallShelbi | MachineAction::UpdateShelbi => {
                    self.registry.update(cx, |r, cx| r.begin_setup(&host, cx))
                }
                MachineAction::TryAgain | MachineAction::Reopen if pending => self.retry_pending(window, cx),
                // An offline machine this tab was never connected to: the tab
                // waits on the connect.
                MachineAction::TryNow if pending && self.registry.read(cx).remote(&host).is_none() => {
                    self.retry_pending(window, cx)
                }
                MachineAction::Reopen if self.on_shell_tab() => self.reopen_far_shells(&host, window, cx),
                MachineAction::Reopen => self.reopen_remote(window, cx),
                // A held link is probed now; a machine that never got
                // through (nothing held to probe) connects again.
                MachineAction::TryAgain | MachineAction::TryNow => self.connect_machine(&host, cx),
            },
        }
        cx.notify();
    }

    /// Make the window's machine fail with `error` now (a test's), as the
    /// registry's watch would find it: every window on the host shows it.
    #[cfg(test)]
    fn set_machine_error(&mut self, error: RemoteError, cx: &mut Context<Self>) {
        if let Some(host) = self.machine.host().map(str::to_string) {
            self.registry.update(cx, |r, cx| r.fail_now(&host, error, cx));
        }
        cx.notify();
    }

    /// The line the selected tab shows for its changed host, if any.
    fn remote_changed(&self, cx: &App) -> Option<SharedString> {
        self.registry.read(cx).changed(self.shown_host()?)
    }

    /// Show `key`'s tab, its host not open here yet (a tab restored at
    /// launch, dragged in, or reopened): the window shows no project, only
    /// the tab's opening (and then why it couldn't, with Try Again), while
    /// the host opens off the UI thread ([`Self::open_host`]). It never holds
    /// up the window or its other tabs: a click on one switches as ever.
    ///
    /// The tab is the window's machine's machine screen meanwhile
    /// ([`Self::machine_screen`]): Connecting, then why it couldn't with
    /// Try Again, and Switch to This Mac throughout.
    fn show_pending(&mut self, key: ProjectKey, window: &mut Window, cx: &mut Context<Self>) {
        self.tab_menu.close((self.clock)());
        let id = tab_id(&key);
        if self.on_new_tab() && !self.tabs.contains(&id) && self.tabs.replace(NEW_TAB, &id) {
            self.tabs_changed(cx);
        }
        self.new_tab = None;
        self.shell = None;
        if !self.chooser {
            self.remember_view_state(cx);
            self.teardown_project(window, cx);
        }
        self.chooser = true;
        if !matches!(self.route, Route::View) {
            self.set_route(Route::View);
        }
        if self.tabs.insert(&id) {
            self.tabs_changed(cx);
        }
        // Opening it again: whatever it was gone from, it isn't now.
        self.gone = None;
        self.pending = Some(key.clone());
        self.forget_idle_hosts(cx);
        self.model = SidebarModel::skeleton("");
        self.palette_inputs = PaletteInputs::default();
        window.set_window_title(&self.window_title());
        self.open_host(&key, window, cx);
        self.record_slot(cx);
        self.sync_menus(cx);
        cx.notify();
    }

    /// The selected tab is `pending`'s (a project whose host isn't open).
    pub fn on_pending_tab(&self) -> bool {
        self.chooser && self.pending.is_some()
    }

    /// Open `key`'s host, unless it is open here or on its way: the app's
    /// machine registry connects (off the UI thread, one connect per host
    /// whichever windows ask; it's never started here). The same Shelbi
    /// joins the window's hosts, and a tab still waiting on it is shown; any
    /// other leaves the line saying why on the host's tabs.
    fn open_host(&mut self, key: &ProjectKey, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = key.host().map(str::to_string) else {
            return;
        };
        let entry = self.hosts.entry(host.clone()).or_default();
        if entry.remote.is_some() || entry.opening == HostOpening::Opening {
            return;
        }
        entry.opening = HostOpening::Opening;
        let stub = RemoteSession {
            host,
            user: String::new(),
            project: key.name.clone(),
            label: None,
            path: String::new(),
        };
        let me = window.window_handle();
        let weak = cx.entity().downgrade();
        let asked = stub.clone();
        self.registry.update(cx, |r, cx| {
            r.connect(
                asked,
                Box::new(move |reached, cx| {
                    let _ = me.update(cx, |_, window, cx| {
                        weak.update(cx, |this, cx| this.host_decided(stub, reached, window, cx))
                    });
                }),
                cx,
            )
        });
    }

    /// [`Self::open_host`] came back with `reached` for `stub`'s host
    /// (`None`: the host was let go meanwhile).
    fn host_decided(
        &mut self,
        stub: RemoteSession,
        reached: Option<crate::views::remote_session::Reached>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::views::remote_session::Decided;
        let host = stub.host.clone();
        // Its tabs all went meanwhile: nothing to show it in.
        let Some(entry) = self.hosts.get_mut(&host) else {
            return;
        };
        let Some(reached) = reached else {
            entry.opening = HostOpening::Failed(released_line(&host).into());
            cx.notify();
            return;
        };
        match reached.decided() {
            Decided::Native { listing, link } => {
                let connector = crate::platform::launch::services(cx).remote;
                let session = RemoteWindow::session_from(stub, &listing);
                self.adopt_host(RemoteWindow::new(session, *listing, link, connector), cx);
                if self.machine.host() == Some(host.as_str()) && self.match_tabs(window, cx) {
                    return;
                }
                if let Some(key) = self.pending.clone().filter(|k| k.host() == Some(host.as_str()) && self.chooser) {
                    self.switch_to_key(&key, window, cx);
                }
            }
            Decided::Terminal { notice } => {
                let line = notice.unwrap_or_else(|| {
                    format!(
                        "Shelbi couldn’t reach {}. Check that it is on and answers over SSH, then try again.",
                        shelbi_app::remote_window::bare_host(&host)
                    )
                });
                tracing::info!(host, line, "a remote tab's host didn't open");
                entry.opening = HostOpening::Failed(line.into());
                cx.notify();
            }
        }
    }

    /// What the machine screen says, while it shows (plan section 4.3): the
    /// window is on a remote machine that isn't up for it. That is its
    /// selected tab's host opening or couldn't ([`Self::on_pending_tab`]),
    /// a shell tab waiting for it, no tab yet ([`Self::awaiting_machine`]),
    /// or the shown project's or shell's machine in an error (a stopped
    /// daemon, a refused sign-in, a changed host, a link down past the
    /// grace...). A New tab shows itself instead.
    fn machine_screen(&self, cx: &App) -> Option<boot_view::MachineScreen> {
        use boot_view::{MachineFacts, MachineScreen};
        let full = self.machine.host()?;
        if let Some(key) = self.gone_tab() {
            return Some(MachineScreen::of(&MachineFacts {
                host: key.host().unwrap_or(full),
                gone: Some(&key.name),
                ..MachineFacts::default()
            }));
        }
        if self.new_tab.is_some() {
            return None;
        }
        let registry = self.registry.read(cx);
        let status = registry.status(full);
        let opening = self.hosts.get(full).map(|h| h.opening.clone());
        let pending = self.pending.as_ref().filter(|k| self.chooser && k.host() == Some(full));
        let line;
        let mut facts = MachineFacts {
            host: full,
            status: Some(&status),
            cause: registry.cause(full),
            busy: registry.busy(full),
            connecting_for: registry.connecting_for(full),
            down_for: registry.down_for(full),
            listing: registry.not_native_listing(full),
            tailnet: registry.unreachable(full),
            diagnosis: registry.diagnosis(full),
            now: registry.wall(),
            setup: registry.setup(full),
            ..MachineFacts::default()
        };
        if let Some(key) = pending {
            facts.project = Some(key.name.as_str());
            facts.can_connect = true;
            facts.busy |= opening == Some(HostOpening::Opening);
            if let Some(HostOpening::Failed(failed)) = &opening {
                line = failed.to_string();
                facts.line = Some(&line);
                // The window's own line (let go, say) unless the machine has
                // an error of its own.
                if !matches!(status, MachineStatus::Error(_)) {
                    facts.status = None;
                }
            }
        } else if self.awaiting_machine() || self.waiting_shell_host().is_some() {
            // A machine can always be connected by its host alone (Try
            // Again runs `connect_machine`), held or not: a switcher pick
            // whose first connect failed has no tab to retry for.
            facts.can_connect = true;
            line = format!("Shelbi isn’t connected to {}.", shelbi_app::remote_window::bare_host(full));
            facts.line = Some(&line);
        } else if self.on_shell_tab() || (!self.chooser && self.shown_host() == Some(full)) {
            if !matches!(status, MachineStatus::Error(_)) {
                return None;
            }
            facts.can_connect = registry.remote(full).is_some();
        } else {
            return None;
        }
        Some(MachineScreen::of(&facts))
    }

    /// Try Again, on a tab whose host couldn't open.
    fn retry_pending(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(key) = self.pending.clone().filter(|_| self.chooser) else {
            return;
        };
        if let Some(entry) = key.host().and_then(|h| self.hosts.get_mut(h)) {
            entry.opening = HostOpening::Idle;
        }
        self.open_host(&key, window, cx);
        cx.notify();
    }

    /// A window that reaches nothing (a test's): the shell over the
    /// catalog's skeleton, commands and the palette's inputs recorded by a
    /// tap, no feed, bootstrap or disk. `key`'s project is here, or on another machine for
    /// [`Self::become_remote`].
    #[cfg(test)]
    pub(crate) fn inert_on(
        key: &ProjectKey,
        slot: usize,
        window_state: WindowState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut w = Self::build_on(key, window_state, window, cx);
        w.slot = slot;
        w.boot = Boot::Ready(Box::new(inert_ready()));
        w.tap = Some(Default::default());
        // A native view with no entity yet: nothing attaches or reads.
        w.client.set_view(View::Machines);
        window.set_window_title(&w.model.project_label);
        w.observe_places(window, cx);
        w
    }

    /// The window's state with nothing started: no feed, no bootstrap, the
    /// built-in keymaps. [`Self::new`] starts the live pieces on top; the
    /// smoke test drives a window built here.
    fn build(
        project: &str,
        window_state: WindowState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::build_on(&ProjectKey::local(project), window_state, window, cx)
    }

    /// [`Self::build`] on `key`'s project (its tab is `key`'s; a remote
    /// one's host is the caller's to give it, [`Self::become_remote`]).
    fn build_on(
        key: &ProjectKey,
        window_state: WindowState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let project = key.name.as_str();
        let mut client = ClientState::new(project);
        client.set_sidebar_width(window_state.sidebar_width);
        // The window is on its project's machine (with none, the one it was
        // saved on), every saved tab in its machine's set: that machine's
        // here, the others away (`ms-window-machine`).
        let machine = if project.is_empty() {
            MachineId::from_host(window_state.machine.as_deref())
        } else {
            MachineId::from_host(key.host())
        };
        let mut window_state = window_state::split_by_machine(window_state, machine.host());
        // The saved tab order, and this window's project in it.
        let mut tabs = ProjectTabs::from_keys(machine.clone(), &window_state.tabs);
        if !project.is_empty() {
            tabs.insert(&tab_id(key));
        }
        let away = machine_tabs::from_saved(&window_state.away, &machine);
        let registry = crate::machine_registry::registry(cx);
        // One opened on a machine that is up already (a torn-off tab, New
        // Window) keeps what it was opened with.
        let held = machine.host().and_then(|host| Some((host.to_string(), registry.read(cx).visit(host)?)));
        window_state.tabs = tabs.keys();
        window_state.away = machine_tabs::to_saved(&away);
        // Its shell tabs come back once the window is up, their panes
        // reattaching (`sp-desktop-restore`).
        // The state keeps them meanwhile: a slot saved before then still
        // has them (`restore-session`).
        let saved_shells: Vec<_> = window_state.all_shell_tabs().cloned().collect();
        if !saved_shells.is_empty() {
            let saved = saved_shells.clone();
            cx.defer_in(window, move |this, window, cx| this.restore_shell_tabs(saved, window, cx));
        }
        // What it opens on is shown by then: that isn't the user moving.
        cx.defer_in(window, |this, _, cx| this.note_waiting(cx));
        // Land on the orchestrator chat, focused, as the TUI does.
        client.set_view(View::Session("orch".into()));
        client.focus_main();

        let model = cx
            .try_global::<Catalog>()
            .map(|c| c.first_frame_sidebar(key))
            .unwrap_or_else(|| SidebarModel::skeleton(project));
        // The built-in keymaps until the user's `keys.yaml` is read (below).
        let keymaps = shelbi_state::keymap::validate_keymaps_yaml("", None).0;
        // The review panel's Search names the chord (an open window's own
        // keymaps, once read, win over the built-in ones).
        if !cx.has_global::<sidebar::PaletteChord>() {
            cx.set_global(sidebar::PaletteChord(palette_chord(&keymaps).into()));
        }
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        // The window's translucency, before its first frame.
        theme::window::apply_to(window, cx);

        ShelbiWindow {
            project: project.to_string(),
            project_handle: shelbi_orchestrator::source::local_handle(project),
            machine,
            away,
            matched: held.into_iter().collect(),
            asked: None,
            waited_on: None,
            hosts: BTreeMap::new(),
            pending: None,
            gone: None,
            _registry: [
                cx.observe_in(&registry, window, |this, _, window, cx| this.registry_changed(window, cx)),
                cx.subscribe_in(&registry, window, |this, _, event, window, cx| {
                    this.machine_event(event, window, cx)
                }),
            ],
            registry,
            machine_tick: None,
            #[cfg(test)]
            reconnect_refreshes: 0,
            slot: 0,
            chooser: false,
            chooser_highlight: 0,
            handle: Some(window.window_handle()),
            boot: Boot::InFlight(BootstrapState::ResolvingEnv),
            _bootstrap: None,
            _appearance: theme::follow_system(window, cx),
            // The accessibility settings are read when a window comes to
            // the front (System Settings is in front while they change).
            _motion: cx.observe_window_activation(window, |_, _, cx| {
                theme::motion::sync_reduce_motion(cx);
                theme::window::sync_reduce_transparency(cx);
                crate::elements::terminal::scrollbar::SystemScrollbars::sync(cx);
            }),
            palette_chord: palette_chord(&keymaps),
            client,
            model,
            link: None,
            collapsed: window_state.sidebar_collapsed,
            reveal: SidebarReveal::new(!window_state.sidebar_collapsed),
            sidebar_drag: None,
            new_tab: None,
            _new_tab_shell: None,
            shell: None,
            shell_title: None,
            shells: HashMap::new(),
            far_ends: crate::panes::far_ends::of(cx),
            panes: HashMap::new(),
            panes_at: None,
            issue_shown: None,
            picked: None,
            sidebar_read: false,
            surface: Default::default(),
            panes_checked: HashSet::new(),
            pane_save_wake: None,
            shells_restored: saved_shells.is_empty(),
            cwd_watch: None,
            tab_menu: tab_bar::TabMenu::default(),
            pane_menu: Default::default(),
            pane_drag: Default::default(),
            rename: None,
            name_saves: HashMap::new(),
            switcher: machine_switcher::MachineSwitcher::new(),
            switcher_focus: cx.focus_handle().tab_stop(true),
            switcher_shown: false,
            command_taps: Default::default(),
            image_menu: None,
            save_panel: crate::views::image_menu::system_save_panel(),
            plus_morph: tab_bar::PlusMorph::default(),
            tab_reorder: tab_bar::TabReorder::default(),
            tab_track: SlideTrack::shared(),
            place_tab_pill: false,
            tab_strip_x: 0.0,
            icon_scale: 1.0,
            tabs,
            hovered_tab: None,
            closing_tabs: HashSet::new(),
            held_tabs: HashSet::new(),
            unopened: Vec::new(),
            opening: HashMap::new(),
            openings: 0,
            open_failures: HashMap::new(),
            #[cfg(test)]
            bring_up_stub: None,
            #[cfg(test)]
            quit_stub: None,
            command_held: false,
            overlay_opened: None,
            nav_track: SlideTrack::shared(),
            cursor: None,
            collapsed_sections: BTreeSet::new(),
            folds: Default::default(),
            route: Route::View,
            settings_nav: SettingsNav::default(),
            settings_track: SlideTrack::shared(),
            settings_over_review: false,
            settings_over_tab: None,
            issues: None,
            detail_over: None,
            pending_workflow_filter: None,
            chat: None,
            orch_switch: None,
            worker_switch: None,
            shown_switch: ShownSwitch::default(),
            print_target: None,
            print_under: shelbi_app::print::Shown::Nothing,
            ran_from_overlay: false,
            printing: false,
            onboarding: None,
            onboarding_wanted: false,
            needs_onboarding: if cfg!(any(test, feature = "visual-check")) {
                |_| false
            } else {
                shelbi_app::onboarding::needs_onboarding
            },
            check_tools: if cfg!(any(test, feature = "visual-check")) {
                |_, _| {}
            } else {
                crate::views::prereqs::check_for_project
            },
            activity: None,
            activity_reader: None,
            prefetch_activity: false,
            machines: None,
            jobs_reminders: None,
            job_over: None,
            changelog: None,
            docs: None,
            docs_return: None,
            docs_saved: Default::default(),
            docs_column_over: None,
            overlay: None,
            palette_inputs: PaletteInputs::default(),
            _palette_poll: None,
            flash_generation: 0,
            workspace: None,
            workspace_return: None,
            review: None,
            result_review: None,
            column: ColumnSwap::new(),
            column_moving: false,
            collapsed_panel_cols: None,
            sidebar_scroll: ScrollHandle::new(),
            clock: Rc::new(Instant::now),
            reduce_motion: Rc::new(crate::platform::motion::reduce_motion),
            review_loader: ReviewLoader::default(),
            quiet_review: None,
            switch_hold: None,
            switch_showing: false,
            showing_again: false,
            pending_rows: None,
            review_ops: None,
            decisions: ReviewDecisions::default(),
            #[cfg(test)]
            review_mutation: None,
            #[cfg(test)]
            mark_sent: None,
            banner: None,
            missing_dismissed: None,
            toast: Default::default(),
            status: None,
            focus_handle,
            keymaps,
            active: false,
            notifier: notify::Tracker::new(project),
            notify_prefs: DesktopNotifications::default(),
            window_state,
            save_generation: 0,
            _feed: None,
            _feed_task: None,
            _subscriptions: Vec::new(),
            _view_subscriptions: Vec::new(),
            #[cfg(test)]
            edited_workflows: Vec::new(),
            #[cfg(test)]
            edited_agents: Vec::new(),
            #[cfg(test)]
            pool_forms: Vec::new(),
            pool_dialog: None,
            feedback: None,
            sim_setup: None,
            sim_waiting_setup: None,
            sim_waiting_split: None,
            sim_pill_menu: None,
            new_task: None,
            connect: None,
            #[cfg(test)]
            pool_refreshes: 0,
            drawn_once: false,
            #[cfg(any(test, feature = "visual-check"))]
            tap: None,
            #[cfg(any(test, feature = "visual-check"))]
            review_deps: None,
            #[cfg(any(test, feature = "visual-check"))]
            workspace_deps: None,
            #[cfg(any(test, feature = "visual-check"))]
            chat_deps: None,
            #[cfg(feature = "visual-check")]
            probe: None,
        }
    }

    /// The window came to the front: the menu bar is now its, and the
    /// settings it reads (`keys.yaml` included) may have changed while it was
    /// behind.
    fn on_activated(&mut self, cx: &mut Context<Self>) {
        // Projects opened or quit elsewhere meanwhile gain or lose tabs.
        self.refresh_catalog(cx);
        self.sync_menus(cx);
        self.load_keymaps(cx);
        self.load_notify_prefs(cx);
        self.refresh_palette_inputs(cx);
        self.settle_far_ends(cx);
    }

    /// Rebuild the menu bar from this window's state, when it is the active
    /// window. Cheap when nothing changed (`menus::install` compares).
    fn sync_menus(&mut self, cx: &mut Context<Self>) {
        if !self.active {
            return;
        }
        let tree = menus::tree::build(
            &self.command_model(),
            &self.keymaps,
            self.window_facts(),
        );
        menus::install(tree, cx);
    }

    /// What the menus read off the window besides the command model.
    pub(crate) fn window_facts(&self) -> menus::tree::WindowFacts {
        menus::tree::WindowFacts {
            sidebar_collapsed: self.collapsed,
            orchestrator_shown: self.shown_switch.orchestrator && !self.chooser,
        }
    }

    /// The registry's input for this window: the live sidebar model plus the
    /// last [`PaletteInputs`].
    fn command_model(&self) -> shelbi_app::command::CommandModel {
        let inputs = &self.palette_inputs;
        let mut model = shelbi_app::command_model::command_model_from(
            &self.project,
            &self.model,
            inputs.others_attached,
            inputs.other_projects.clone(),
            inputs.edit_targets.clone(),
        );
        // This client opens windows: File ▸ New Window and the palette's,
        // each on a New tab, so from the chooser too.
        model.multi_window = true;
        // It has the launch screen and the Connect to Remote Session dialog.
        model.launch_screen = true;
        model.remote_connect = true;
        // A remote project lists what it can't run yet, disabled with why.
        model.remote_host = self.remote().map(|r| r.session.host.clone());
        model.remote_agreement = self.agreement();
        // It draws shell tabs: the palette's Open shell, in the selected
        // workspace's worktree when that is on this machine.
        model.shell_tabs = true;
        // Every shell opens on the window's machine.
        model.shell_host = self.machine.host().map(str::to_string);
        model.shell_workspace = self.shell_workspace().map(str::to_string);
        // The worker session shown: its own Switch Provider.
        model.switch_session = self.shown_switch.worker.clone();
        // Switch Machine…, while the machine switcher shows (plan 3.4).
        model.switch_machine = self.switcher_shown;
        // Print…, while something printable has the focus (`app_print`).
        model.print = self.print_target();
        model.print_shortcut = self.print_shortcut();
        // The shown tab's panes: what the pane commands are listed by.
        model.panes = self.pane_model();
        // The other tabs: what Close All Other Projects closes.
        let projects = self.tabs.projects();
        let shown = self.shown_id();
        model.open_others = shelbi_app::close_others::others(&projects, &shown)
            .into_iter()
            .map(|slug| ProjectItem {
                label: inputs
                    .other_projects
                    .iter()
                    .find(|p| p.slug == slug)
                    .map(|p| p.label.clone())
                    .unwrap_or_else(|| self.host_label(slug).unwrap_or_else(|| slug.to_string())),
                slug: slug.to_string(),
            })
            .collect();
        if self.chooser {
            // No project: only what needs none (switch, add, a new window,
            // detach, quit Shelbi).
            model.project = None;
            model.print = None;
            model.views.clear();
            model.workspaces.clear();
            model.reviews.clear();
            model.edit_targets.clear();
            model.open_others.clear();
            model.shell_workspace = None;
            model.switch_session = None;
        }
        model
    }

    /// The workspace Open shell in current workspace opens in: the one the
    /// sidebar has selected (the keys' row, else the one the main area
    /// shows), when its worktree is on the window's machine (in a remote
    /// window's sidebar, [`is_remote`](shelbi_app::view::WorkspaceRow::is_remote)
    /// is as that machine sees it).
    fn shell_workspace(&self) -> Option<&str> {
        if self.chooser || !matches!(self.route, Route::View) {
            return None;
        }
        let shown = Shown::View(self.client.view().clone());
        let name = match self.cursor.as_ref().filter(|c| c.over == shown) {
            Some(cursor) => match &cursor.row {
                SidebarTarget::Workspace(name) => name.as_str(),
                _ => return None,
            },
            None => workspace_name(self.client.view())?,
        };
        self.model
            .workspaces
            .iter()
            .any(|w| w.name == name && !w.is_remote)
            .then_some(name)
    }

    /// Read the notification switches off the UI thread.
    fn load_notify_prefs(&mut self, cx: &mut Context<Self>) {
        let read = cx
            .background_executor()
            .spawn(async { shelbi_state::load_user_config() });
        cx.spawn(async move |this, cx| {
            if let Ok(cfg) = read.await {
                this.update(cx, |this, _| this.notify_prefs = cfg.desktop.notifications)
                    .ok();
            }
        })
        .detach();
    }

    /// `editor:` or `diff_tool:` was saved in Settings: the Workspace and
    /// Review panels' Edit in … and View Diff follow it.
    fn tools_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(workspace) = self.workspace.clone() {
            workspace.update(cx, |v, cx| v.tools_changed(cx));
        }
        if let Some(review) = self.review.clone() {
            review.update(cx, |v, cx| v.tools_changed(cx));
        }
    }

    /// Re-read the palette's (and the menus') inputs off the UI thread: other
    /// projects, edit targets, whether another client is attached.
    fn refresh_palette_inputs(&mut self, cx: &mut Context<Self>) {
        #[cfg(any(test, feature = "visual-check"))]
        if self.tap.is_some() {
            return;
        }
        // The shown tab's id: a project here is its name.
        let project = self.shown_id();
        let source = self.project_handle.source.clone();
        let control = self.ready().map(|r| r.control.clone());
        let client_id = cx
            .try_global::<Shell>()
            .map(|s| s.client_id.clone())
            .unwrap_or_default();
        let reading = self.project_handle.key().clone();
        let remote = self.remote().map(RemoteWindow::project_ids);
        let read = cx.background_executor().spawn(async move {
            match remote {
                // Only the far host's projects, from its listing (by tab id,
                // so a pick switches to the far one); no local daemon is
                // asked who else is attached.
                Some(projects) => PaletteInputs::read_remote(&project, source.as_ref(), projects),
                None => PaletteInputs::read(&project, source.as_ref(), control, &client_id),
            }
        });
        cx.spawn(async move |this, cx| {
            let inputs = read.await;
            this.update(cx, |this, cx| {
                if !this.shows_key(&reading) {
                    return;
                }
                this.palette_inputs = inputs;
                let entries = this.palette_entries(cx);
                let projects = this.palette_inputs.projects.clone();
                if let Some(ActiveOverlay::Palette { palette, .. }) = &mut this.overlay {
                    palette.set_entries(entries);
                    palette.set_projects(projects);
                }
                this.sync_menus(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Post (or clear) the notifications a refresh produced.
    fn apply_notices(&mut self, changes: notify::Changes, cx: &mut Context<Self>) {
        for tag in changes.cleared {
            cx.dismiss_system_notification(&tag);
        }
        // Two windows on one project see the same changes: the first one
        // showing it posts, so a notice never comes twice.
        if changes.notices.is_empty() || !self.posts_notices(cx) {
            return;
        }
        let screen = notify::Screen {
            frontmost: self.active,
            showing: self.showing(),
        };
        let now = std::time::Instant::now();
        for notice in changes.notices {
            let tag = notice.tag();
            let decision = notify::decide(
                &notice,
                &self.notify_prefs,
                &screen,
                self.notifier.last_posted(&tag),
                now,
            );
            tracing::debug!(%tag, ?decision, "notification");
            if decision == notify::Decision::Post {
                cx.show_system_notification(gpui::SystemNotification {
                    tag: tag.clone().into(),
                    title: notice.title.into(),
                    body: notice.body.into(),
                    actions: Vec::new(),
                });
                self.notifier.record_posted(tag, now);
            }
        }
    }

    /// Whether this window posts its project's notices: it is the first open
    /// window showing the project.
    fn posts_notices(&self, cx: &App) -> bool {
        let Some(me) = self.handle.map(|h| h.window_id()) else {
            return true;
        };
        windows_showing_key(self.project_handle.key(), Some(me), cx)
            .first()
            .is_none_or(|first| first.window_id() == me)
    }

    /// What the main area shows, as notices see it.
    fn showing(&self) -> notify::Showing {
        if !matches!(self.route, Route::View) {
            return notify::Showing::Other;
        }
        match self.client.view() {
            view if is_chat(view) => notify::Showing::Orchestrator,
            View::Session(name) => notify::Showing::Workspace(name.clone()),
            View::Issues => notify::Showing::Board,
            View::Changelog | View::Docs | View::Activity | View::Machines | View::Jobs | View::Reminders => {
                notify::Showing::Other
            }
        }
    }

    /// Open what a clicked notification is about.
    pub fn open_notice(&mut self, target: notify::Target, window: &mut Window, cx: &mut Context<Self>) {
        // The notice says where to go: a switch it came with restores nothing.
        self.switch_hold = None;
        self.pending_rows = None;
        match target {
            notify::Target::Workspace(workspace) => {
                self.client.focus_main();
                self.run(CommandKind::FocusWorkspace { workspace }, window, cx);
            }
            notify::Target::Review(id) => self.open_task(&id, window, cx),
            notify::Target::Orchestrator => {
                self.run(CommandKind::ShowView(View::Session("orch".into())), window, cx)
            }
        }
    }

    /// Subscribe to the project's feed (shared with any other window on the
    /// project) and pump its events into this view.
    fn start_feed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_read = false;
        let hub = FeedHub::global(cx);
        let (feed, mut events) = hub.subscribe(&self.project_handle, cx);
        self._feed = Some(feed);
        self._feed_task = Some(cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = events.next().await {
                if this
                    .update_in(cx, |this, window, cx| this.apply_feed(event, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    /// Fold a feed event into the window, repainting (and re-deriving the
    /// menus) only when it changed something: the feed re-reads the project
    /// on a timer (every 5 s while the daemon pushes, 750 ms while polling)
    /// and most reads find nothing new, so an idle window must not repaint
    /// for them (`dt-terminal-perf-multiclient`). The notifier diffs against
    /// its last model, so an identical snapshot has nothing to tell it.
    fn apply_feed(&mut self, mut event: FeedEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Renamed here and not saved yet: the read is behind.
        if let FeedEvent::Snapshot(snapshot) = &mut event {
            if let (Some(model), Some(name)) = (&mut snapshot.sidebar, self.unsaved_name(&self.shown_id())) {
                model.project_label = name.to_string();
            }
        }
        let read = matches!(&event, FeedEvent::Snapshot(snapshot) if snapshot.sidebar.is_some());
        let first_read = read && !std::mem::replace(&mut self.sidebar_read, true);
        let changed = match event {
            FeedEvent::Snapshot(snapshot) => match snapshot.sidebar {
                Some(model) if model != self.model => {
                    let changes = self.notifier.observe_sidebar(&model);
                    let relabeled = model.project_label != self.model.project_label;
                    self.model = model;
                    if relabeled {
                        window.set_window_title(&self.window_title());
                    }
                    self.apply_notices(changes, cx);
                    self.apply_pending_rows();
                    // An open palette follows the live state, query kept.
                    let entries = self.palette_entries(cx);
                    if let Some(ActiveOverlay::Palette { palette, .. }) = &mut self.overlay {
                        palette.set_entries(entries);
                    }
                    self.update_workspace_row(cx);
                    self.update_review_row(window, cx);
                    self.update_result_card(window, cx);
                    self.update_task_rows(cx);
                    self.update_chat_supervisor_status(cx);
                    true
                }
                _ => false,
            },
            FeedEvent::Layout(event) => {
                self.apply_layout(event, window, cx);
                true
            }
            FeedEvent::Link(link) => self.link.replace(link) != Some(link),
            FeedEvent::Session(notice) => match notice.kind {
                // The chat and workspace views draw their own sessions' titles;
                // the window only turns the orchestrator's into notifications.
                SessionNoticeKind::Title(title) => {
                    if notice.session == "orch" {
                        let changes = self
                            .notifier
                            .observe_orchestrator(&title, &self.model.project_label);
                        self.apply_notices(changes, cx);
                    }
                    false
                }
                SessionNoticeKind::Exited => false,
            },
        };
        if changed {
            self.sync_menus(cx);
            cx.notify();
        }
        if read && (changed || first_read) {
            self.sweep_gone_pages(window, cx);
        }
    }

    /// Read the user's merged keymaps (`keys.yaml`) off the UI thread.
    fn load_keymaps(&mut self, cx: &mut Context<Self>) {
        let source = self.project_handle.source.clone();
        let reading = self.project_handle.key().clone();
        let read = cx.background_executor().spawn(async move { source.project_keymap().0 });
        cx.spawn(async move |this, cx| {
            let keymaps = read.await;
            this.update(cx, |this, cx| {
                if this.shows_key(&reading) {
                    this.adopt_keymaps(keymaps, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Take `keymaps` for the window's keys, its hints and the menu bar.
    fn adopt_keymaps(&mut self, keymaps: Keymaps, cx: &mut Context<Self>) {
        self.palette_chord = palette_chord(&keymaps);
        cx.set_global(sidebar::PaletteChord(self.palette_chord.clone().into()));
        cx.set_global(DiffKeys(Rc::new(keymaps.diff.clone())));
        self.pane_menu.switch_chord = keymaps.global.first_chord_for(GlobalAction::SwitchProvider).copied();
        self.keymaps = keymaps;
        if let Some(ws) = self.workspace.clone() {
            let chord = self.palette_chord.clone();
            ws.update(cx, |ws, cx| ws.set_palette_chord(&chord, cx));
        }
        self.sync_menus(cx);
        cx.notify();
    }

    /// Run bootstrap (again) and feed its events into this view.
    fn start_bootstrap(&mut self, cx: &mut Context<Self>) {
        self.boot = Boot::InFlight(BootstrapState::ResolvingEnv);
        let client_id = cx
            .try_global::<Shell>()
            .map(|s| s.client_id.clone())
            .unwrap_or_else(shelbi_client::fresh_client_id);
        let events =
            Bootstrap::spawn_as(SystemPlatform::default(), APP_VERSION.to_string(), client_id);
        self._bootstrap = Some(cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                if this.update(cx, |this, cx| this.apply_boot(event, cx)).is_err() {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn apply_boot(&mut self, event: BootstrapEvent, cx: &mut Context<Self>) {
        match event {
            BootstrapEvent::State(BootstrapState::Ready(ready)) => {
                tracing::info!(
                    cli = %ready.cli.path.display(),
                    cli_version = ?ready.cli_version,
                    daemon = ready.control.daemon_version(),
                    "bootstrap ready"
                );
                // `shelbi-sim` comes with that `shelbi`, not with the app.
                shelbi_orchestrator::simulators::also_beside(&ready.cli.path);
                // Later windows (project switches) reuse it and skip bootstrap.
                if cx.has_global::<Shell>() {
                    cx.global_mut::<Shell>().ready = Some(ready.clone());
                }
                self.on_ready(ready, cx);
            }
            BootstrapEvent::State(BootstrapState::Failed(failure)) => {
                tracing::warn!(?failure, "bootstrap failed");
                self.boot = Boot::Failed(failure);
            }
            BootstrapEvent::State(state) => self.boot = Boot::InFlight(state),
            // Every window reads the shared handle's link state: repaint
            // them all so each shows (or drops) the reloading or relaunch bar.
            BootstrapEvent::Reloading(status) => {
                tracing::info!(reason = %status.reason, error = ?status.last_error, "hub reloading");
                cx.refresh_windows();
            }
            BootstrapEvent::Reconnected => {
                tracing::info!("hub back after reload");
                cx.refresh_windows();
            }
            BootstrapEvent::RelaunchRequired(notice) => {
                tracing::info!(kind = ?notice.kind, reason = %notice.reason, "relaunch required");
                cx.refresh_windows();
            }
            // Leave, keeping every session and agent running.
            BootstrapEvent::Detach(reason) => {
                tracing::info!(%reason, "detached by the daemon");
                cx.quit();
            }
        }
        cx.notify();
    }

    /// Bootstrap reached Shelbi: show the shell and open the project.
    fn on_ready(&mut self, ready: Ready, cx: &mut Context<Self>) {
        self.boot = Boot::Ready(Box::new(ready));
        self.open_project(cx);
        self.open_unopened(cx);
        self.refresh_palette_inputs(cx);
    }

    fn ready(&self) -> Option<&Ready> {
        match &self.boot {
            Boot::Ready(ready) => Some(ready),
            Boot::InFlight(_) | Boot::Failed(_) => None,
        }
    }

    /// Why commands that reach the daemon are held right now: a relaunch is
    /// required, or the hub is reloading. `None` when they go through.
    fn daemon_paused(&self) -> Option<&'static str> {
        match self.ready()?.control.link() {
            LinkState::Connected => None,
            LinkState::Reloading(_) => Some(control::RELOADING_PAUSED),
            LinkState::RelaunchRequired(notice) => Some(control::paused_message(&notice)),
        }
    }

    fn screen_action(&mut self, action: ScreenAction, cx: &mut Context<Self>) {
        match action {
            ScreenAction::Retry => self.start_bootstrap(cx),
            // After this update, which every window's save needs over.
            ScreenAction::Relaunch => {
                let this = cx.entity().downgrade();
                cx.defer(move |cx| {
                    // The new app reads what this one had open as it starts,
                    // before this one is gone: it is all on disk first.
                    launch_host::settle_session(cx);
                    let Err(e) = relaunch::relaunch() else {
                        cx.quit();
                        return;
                    };
                    tracing::error!("relaunch failed: {e}");
                    launch_host::unsettle_session(cx);
                    let _ = this.update(cx, |this, cx| {
                        this.banner = Some(format!("Couldn't relaunch Shelbi: {e}. Quit and open it again.").into());
                        cx.notify();
                    });
                });
            }
        }
    }

    /// Bring the shown project up ([`Self::bring_up`]), saying so meanwhile.
    fn open_project(&mut self, cx: &mut Context<Self>) {
        // A remote project is the far Shelbi's to run: its orchestrator is
        // never brought up from here (and the far daemon never started).
        if !self.project_handle.key().is_local() || self.chooser {
            return;
        }
        if self.ready().is_none() {
            return;
        }
        let project = self.project.clone();
        (self.check_tools)(&project, cx);
        self.status = Some(STARTUP_STATUS.into());
        self.bring_up(&project, cx);
    }

    /// [`Self::bring_up`] of `opening` came back: `Ok(true)`
    /// up, `Ok(false)` held open for its onboarding, `Err` why it failed.
    ///
    /// Up (either way) it is recorded open, so every window gets its tab and
    /// this one stops holding it, shown or not: a window switched away while
    /// it came up keeps its tab by the open set. Failed, its tab stays held
    /// and says why while it shows, with Try Again (switching back retries
    /// too).
    fn project_opened(&mut self, opening: &str, result: Result<bool, String>, cx: &mut Context<Self>) {
        let id = tab_id(&ProjectKey::local(opening));
        match &result {
            Ok(_) => {
                if let Some(catalog) = cx.try_global::<Catalog>() {
                    catalog.note_open(opening, true);
                }
                self.held_tabs.remove(&id);
                self.refresh_catalog(cx);
            }
            Err(why) => {
                tracing::warn!(project = opening, %why, "a project didn't open");
                self.open_failures.insert(id, why.clone());
            }
        }
        // The window switched away meanwhile: the rest is not its news.
        if !self.shows(opening) {
            return;
        }
        self.status = None;
        if result == Ok(false) {
            self.onboarding_wanted = true;
            cx.notify();
            return;
        }
        // The orchestrator is up now: re-attach a chat that isn't live, even
        // mid-connect (that attach may have started before the session
        // existed and give up on it), as the TUI does after its startup.
        if let Some(chat) = &self.chat {
            chat.update(cx, |chat, cx| chat.reconnect(cx));
        }
        cx.notify();
    }

    // --- switching projects ------------------------------------------------

    /// The review work: the test seam's, else the live one over the
    /// window's project source and link.
    fn review_ops(&self) -> Arc<dyn ReviewOps> {
        self.review_ops
            .clone()
            .unwrap_or_else(|| Arc::new(crate::views::review::LiveOps::new(self.project_handle.clone())))
    }

    /// Whether the selected tab is tab `id`'s: its project (not the
    /// chooser), a remote one still opening ([`Self::on_pending_tab`]), or for
    /// [`NEW_TAB`] the New tab. A tab id names the machine too ([`tab_id`]):
    /// `api` and `devbox:api` are two projects. Whether the window shows a
    /// project's content is [`Self::shows_key`]'s.
    pub fn shows(&self, id: &str) -> bool {
        if id == NEW_TAB {
            return self.on_new_tab();
        }
        if is_shell_tab(id) {
            return self.on_shell_tab() && self.shell.as_deref() == Some(id);
        }
        if self.on_pending_tab() {
            return self.pending.as_ref().is_some_and(|k| tab_id(k) == id);
        }
        !self.chooser && self.shown_id() == id
    }

    /// The selected project's tab id (meaningless while [`Self::chooser`]).
    fn shown_id(&self) -> String {
        tab_id(self.project_handle.key())
    }

    /// The New tab is selected: the launch screen shows, no project.
    pub fn on_new_tab(&self) -> bool {
        self.chooser && self.new_tab.is_some()
    }

    /// A shell's tab is selected (`desktop-open-shell`): its terminal
    /// shows, no project.
    pub fn on_shell_tab(&self) -> bool {
        self.chooser && self.shell.is_some()
    }

    /// The selected tab shows no project but is a tab all the same (the New
    /// tab, a remote tab still opening, a shell's): unlike the empty
    /// chooser, the tab bar shows over it.
    fn on_projectless_tab(&self) -> bool {
        self.chooser
            && (self.new_tab.is_some() || self.pending.is_some() || self.shell.is_some() || self.awaiting_machine())
    }

    /// Whether the window shows `key`: that project, on that machine.
    pub fn shows_key(&self, key: &ProjectKey) -> bool {
        !self.chooser && self.project_handle.key() == key
    }

    /// Whether the window shows the project `id` names (a notice tag's:
    /// the name here, `host:name` for another machine's).
    pub fn shows_id(&self, id: &str) -> bool {
        !self.chooser && self.project_handle.key().to_string() == id
    }

    /// Switch this window to tab `id`'s project ([`Self::switch_to_key`]):
    /// a bare name is a project here, `host:name` one on another machine,
    /// and [`NEW_TAB`] the New tab ([`Self::open_new_tab`]).
    pub fn switch_to(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if id == NEW_TAB {
            self.open_new_tab(window, cx);
            return;
        }
        if is_shell_tab(id) {
            self.show_shell(id, window, cx);
            return;
        }
        self.switch_to_key(&tab_key(id), window, cx);
    }

    /// Switch this window to `key`'s project in place. The outgoing project's
    /// view state is saved and its views torn down (their sessions detach;
    /// the daemon's stay); the target's prefetched sidebar paints on the next
    /// frame with its own saved selection, and its main view is built (and
    /// attached) once that frame is drawn. The window keeps its frame, size
    /// and sidebar width. Another window already showing it doesn't matter:
    /// two windows may show one project.
    ///
    /// A window is on one machine (`ms-window-machine`): a project on
    /// another machine moves the window there first
    /// ([`Self::switch_machine`]). A remote project is read and attached over
    /// its host's link, which every tab on that host shares. One whose host
    /// isn't open yet shows its tab while the host opens
    /// ([`Self::show_pending`]).
    ///
    /// From the New tab, a project without a tab here takes the New tab's
    /// place (a pick on its launch screen, the wizard's new project, the
    /// palette); one with a tab leaves the New tab where it is (a click on
    /// that tab).
    pub fn switch_to_key(&mut self, key: &ProjectKey, window: &mut Window, cx: &mut Context<Self>) {
        if key.is_local() && key.name == NEW_TAB {
            self.open_new_tab(window, cx);
            return;
        }
        if key.is_local() && is_shell_tab(&key.name) {
            self.show_shell(&key.name, window, cx);
            return;
        }
        self.tab_menu.close((self.clock)());
        if self.shows_key(key) {
            return;
        }
        // A project on another machine moves the window there first: that
        // machine's set comes back, and this tab is selected in it.
        let machine = MachineId::from_host(key.host());
        if machine != self.machine {
            self.switch_machine_then(machine, Some(key.clone()), window, cx);
            return;
        }
        if let Some(host) = key.host().filter(|host| self.host_remote(host).is_none()) {
            // The app's registry holds it (another window opened it, or this
            // one before it went away): the same link, no connect.
            match self.registry.read(cx).remote(host).cloned() {
                Some(remote) => self.adopt_host(remote, cx),
                None => {
                    self.show_pending(key.clone(), window, cx);
                    return;
                }
            }
        }
        let id = tab_id(key);
        let project = key.name.as_str();
        if self.on_new_tab() && !self.tabs.contains(&id) && self.tabs.replace(NEW_TAB, &id) {
            self.tabs_changed(cx);
        }
        self.new_tab = None;
        self.pending = None;
        self.shell = None;
        // Switched with Settings open (a tab, the palette): it reopens on the
        // same page, for the new project.
        let settings = matches!(self.route, Route::Settings(_)).then(|| self.settings_nav.page());
        self.remember_view_state(cx);
        self.teardown_project(window, cx);
        self.chooser = false;
        self.project = project.to_string();
        // Its tab, at the end when it has none (saved with the slot below).
        if self.tabs.insert(&id) {
            self.window_state.tabs = self.tabs.keys();
        }
        // Here, or over its host's link.
        self.project_handle = match key.host().and_then(|h| self.hosts.get_mut(h)?.remote.as_mut()) {
            Some(remote) => {
                let handle = remote.handle_for(project);
                // Its panes' refusals (a stopped far daemon) reach the
                // host's one watch.
                if let Some(sessions) = remote.sessions().cloned() {
                    let host = remote.host().to_string();
                    self.registry.update(cx, |r, _| r.add_panes(&host, &sessions));
                }
                handle
            }
            None => shelbi_orchestrator::source::local_handle(project),
        };
        // A host left with no tab (its last one moved or closed while shown)
        // goes now that nothing shows it.
        self.forget_idle_hosts(cx);
        self.client.switch_project(project);
        self.model = cx
            .try_global::<Catalog>()
            .map(|c| c.first_frame_sidebar(self.project_handle.key()))
            .unwrap_or_else(|| SidebarModel::skeleton(project));
        if let Some(label) = self.remote().and_then(|r| r.label_of(project)) {
            self.model.project_label = label;
        }
        self.notifier = notify::Tracker::new(&self.project_handle.key().to_string());
        self.palette_inputs = PaletteInputs::default();
        window.set_window_title(&self.window_title());
        let saved = cx
            .try_global::<Catalog>()
            .map(|c| c.view_state(self.project_handle.key()))
            .unwrap_or_default();
        self.adopt_view_state(saved);
        self.start_feed(window, cx);
        self.prefetch_activity();
        if !self.offline() {
            self.load_keymaps(cx);
            self.open_project(cx);
            self.refresh_palette_inputs(cx);
        }
        self.record_slot(cx);
        self.sync_menus(cx);
        if let Some(page) = settings {
            self.open_settings(Some(page), window, cx);
        }
        cx.notify();
    }

    /// Show no project: the empty-state chooser (the project the window
    /// showed was quit and no other is open). The window stays open.
    ///
    /// On a remote machine there is no chooser: a set that ends up empty
    /// selects a New tab on that machine.
    fn show_chooser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.machine.is_local() {
            self.open_new_tab(window, cx);
            return;
        }
        if self.chooser && !self.on_projectless_tab() {
            return;
        }
        if !self.chooser {
            self.remember_view_state(cx);
            self.teardown_project(window, cx);
        }
        self.new_tab = None;
        self.pending = None;
        self.shell = None;
        self.chooser = true;
        self.forget_idle_hosts(cx);
        self.chooser_highlight = 0;
        self.model = SidebarModel::skeleton("");
        self.palette_inputs = PaletteInputs::default();
        window.set_window_title(CHOOSER_TITLE);
        // The list to choose from, re-read off the UI thread.
        self.refresh_catalog(cx);
        self.record_slot(cx);
        self.sync_menus(cx);
        cx.notify();
    }

    /// Select the window's New tab, the `+` turning into it when it has none
    /// (the `+`, Switch Project…): the project shown goes as a switch takes
    /// it, and the launch screen shows in its place with the keyboard.
    pub(crate) fn open_new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tab_menu.close((self.clock)());
        if self.tabs.insert(NEW_TAB) {
            self.plus_morph.animate(true, (self.clock)());
            self.tabs_changed(cx);
        }
        if let Some(launch) = self.new_tab.clone().filter(|_| self.chooser) {
            // ⌘T and the `+` mean the launch screen, Settings over it or not.
            self.leave_settings(window, cx);
            launch.update(cx, |l, cx| l.focus(window, cx));
            return;
        }
        if !self.chooser {
            self.remember_view_state(cx);
            self.teardown_project(window, cx);
        }
        self.chooser = true;
        self.pending = None;
        self.shell = None;
        self.forget_idle_hosts(cx);
        // Settings or a review open over the project don't come back with
        // the next one.
        if !matches!(self.route, Route::View) {
            self.set_route(Route::View);
        }
        self.model = SidebarModel::skeleton("");
        self.palette_inputs = PaletteInputs::default();
        let deps = self.new_tab_deps(window, cx);
        let place = self.new_tab_place();
        let launch = cx.new(|cx| LaunchView::in_tab(deps, place, window, cx));
        // A remote's projects may have come or gone (plan 2.2: opening a
        // New tab on it reads its listing again; the view follows the
        // registry).
        if let Some(host) = self.machine.host() {
            self.registry.update(cx, |r, cx| r.refresh_listing(host, cx));
        }
        self._new_tab_shell = Some(cx.subscribe_in(&launch, window, |this, _, _: &OpenShell, window, cx| {
            this.open_shell(window, cx)
        }));
        self.new_tab = Some(launch);
        window.set_window_title(tab_bar::NEW_TAB_LABEL);
        self.record_slot(cx);
        self.sync_menus(cx);
        cx.notify();
    }

    /// File ▸ New Tab (⌘T), Switch Project… with no project named: the
    /// window's New tab ([`Self::open_new_tab`]). Not over the chooser with
    /// no tab bar (a window opened on no project), which lists the projects
    /// already.
    fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.chooser || self.on_projectless_tab() {
            self.open_new_tab(window, cx);
        }
    }

    /// The New tab shows with nothing over it: the keyboard is its launch
    /// screen's. Opening it gives it the keys ([`Self::open_new_tab`]), but a
    /// path that lands them back on the window (Switch Project… from the
    /// palette, whose close hands them to the view it opened over) would
    /// leave ↑/↓, Return and Esc dead until a click. The palette, the tab
    /// menu or a dialog open over it keep them where they are.
    fn keep_new_tab_keys(&self, launch: &Entity<LaunchView>, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay.is_some() || self.tab_menu.is_open() || self.switcher.is_open() || self.modal_open() {
            return;
        }
        let on_window = window.focused(cx).is_none_or(|f| f == self.focus_handle);
        if on_window {
            launch.update(cx, |l, cx| l.focus(window, cx));
        }
    }

    /// Close the New tab (its `×`, ⌘W on it): nothing to confirm, nothing
    /// stops, and its `×` turns back into the `+`. Selected, the window moves
    /// to its neighbor tab, else to the chooser; `or_close` closes the window
    /// instead then (what was picked came up in another window, so the `+`
    /// just comes back).
    fn close_new_tab(&mut self, or_close: bool, window: &mut Window, cx: &mut Context<Self>) {
        let neighbor = self.tabs.neighbor(NEW_TAB).map(str::to_string);
        if self.tabs.remove(NEW_TAB) {
            if !or_close {
                self.plus_morph.animate(false, (self.clock)());
            }
            self.tabs_changed(cx);
        }
        if !self.on_new_tab() {
            return;
        }
        match neighbor {
            Some(next) => self.switch_to(&next, window, cx),
            None if or_close => window.remove_window(),
            None => self.show_chooser(window, cx),
        }
    }

    /// Open Shell on the New tab (`desktop-open-shell`): a login shell takes
    /// the New tab's place (a fresh `+` is just there after it), selected,
    /// with the keyboard. It opens on the window's machine
    /// ([`Self::open_far_shell`] on a remote).
    pub(crate) fn open_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(host) = self.machine.host().map(str::to_string) {
            return self.open_far_shell(&host, String::new(), ShellPlace::Home, ShellTabAt::NewTab, window, cx);
        }
        self.open_shell_tab(ShellSpec::login(), ShellTabAt::NewTab, window, cx)
    }

    /// The palette's Open shell commands (`desktop-palette-open-shell`): a
    /// login shell at `place` in a new tab of its own, after the others,
    /// selected. The project's root and a workspace's worktree are read
    /// from its config off the UI thread first; a place that can't be found
    /// (the config changed meanwhile) says why in a toast and opens nothing.
    /// In a window on a remote, the place is that machine's, and so is the
    /// shell ([`Self::open_far_shell`]).
    fn open_shell_at(&mut self, place: ShellPlace, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(host) = self.machine.host().map(str::to_string) {
            let project = match place {
                ShellPlace::Home => String::new(),
                _ if self.chooser => return,
                _ => self.project_handle.key().name.clone(),
            };
            return self.open_far_shell(&host, project, place, ShellTabAt::End, window, cx);
        }
        if place == ShellPlace::Home {
            return self.open_shell_tab(ShellSpec::login(), ShellTabAt::End, window, cx);
        }
        // The registry offers these only on a project.
        let project = (!self.chooser).then(|| self.project.clone());
        let spec_at = crate::views::shell_tab::spec_at(cx);
        let found = cx
            .background_executor()
            .spawn(async move { spec_at(project.as_deref(), &place) });
        cx.spawn_in(window, async move |this, cx| {
            let found = found.await;
            this.update_in(cx, |this, window, cx| match found {
                Ok(spec) => this.open_shell_tab(spec, ShellTabAt::End, window, cx),
                Err(why) => this.show_toast(
                    Some(shelbi_app::toast::Toast::error(format!("Couldn't open a shell there: {why}"))),
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }

    /// Open `spec`'s shell, on this Mac, in a tab `at` the New tab's place or
    /// after the others, and show it. A window that moved to another machine
    /// while the shell's folder was found has it among this Mac's tabs, for
    /// when it comes back.
    fn open_shell_tab(&mut self, spec: ShellSpec, at: ShellTabAt, window: &mut Window, cx: &mut Context<Self>) {
        let id = crate::views::shell_tab::next_id();
        if !self.machine.is_local() {
            self.parked_tabs(&MachineId::Local).insert(&id);
            self.add_shell_tab(&id, &spec, window, cx);
            return;
        }
        let changed = match at {
            ShellTabAt::NewTab => self.tabs.replace(NEW_TAB, &id),
            ShellTabAt::End => self.tabs.insert(&id),
        };
        if changed {
            self.tabs_changed(cx);
        }
        // Its first pane, a Shell in the spec's folder (`/pane/<id>`).
        self.add_shell_tab(&id, &spec, window, cx);
        self.show_shell(&id, window, cx);
    }

    /// Select shell tab `id`: the project shown goes as a switch takes it,
    /// and the shell's terminal shows in its place with the keyboard. Its
    /// session stays attached whichever tab shows.
    fn show_shell(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.tab_menu.close((self.clock)());
        if !self.shells.contains_key(id) {
            return;
        }
        if !self.chooser {
            self.remember_view_state(cx);
            self.teardown_project(window, cx);
        }
        self.chooser = true;
        self.new_tab = None;
        self.pending = None;
        self.shell = Some(id.to_string());
        self.forget_idle_hosts(cx);
        if !matches!(self.route, Route::View) {
            self.set_route(Route::View);
        }
        self.model = SidebarModel::skeleton("");
        self.palette_inputs = PaletteInputs::default();
        // The keyboard goes to its focused pane.
        self.client.focus_main();
        self.focus_main_view(window, cx);
        self.title_shell_tab(window, cx);
        // A remote's that waits for its machine: connected now unless it is
        // on its way (its machine screen shows meanwhile).
        if let Some(host) = self.waiting_shell_host().map(str::to_string) {
            self.connect_machine(&host, cx);
            self.wake_far_shells(window, cx);
        }
        self.record_slot(cx);
        self.sync_menus(cx);
        cx.notify();
    }

    /// Close shell tab `id` (its `×`, ⌘W on it, its shell exiting): nothing
    /// to confirm, and its session ends. Selected, the window moves to its
    /// neighbor tab, else to the chooser.
    fn close_shell_tab(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.tab_menu.close((self.clock)());
        let neighbor = self.tabs.neighbor(id).map(str::to_string);
        let shown = self.shows(id);
        if self.tabs.remove(id) {
            self.tabs_changed(cx);
        }
        // A shell parked with another machine's set (it ran on while the
        // window was away) leaves that set.
        for set in self.away.values_mut() {
            set.tabs.remove(id);
        }
        // Its panes' sessions end as it goes.
        self.end_shell_tab_panes(id, window, cx);
        if !shown {
            return;
        }
        match neighbor {
            Some(next) => self.switch_to(&next, window, cx),
            None => self.show_chooser(window, cx),
        }
    }

    /// Where the New tab is: the window's machine (its projects listed), and
    /// the projects the window left open on each other machine (their rows'
    /// lines), by name in tab order.
    fn new_tab_place(&self) -> crate::views::launch::Place {
        let away = self
            .away
            .iter()
            .map(|(machine, set)| {
                let names = set
                    .tabs
                    .order()
                    .iter()
                    .filter(|id| crate::project_tabs::machine_of(id).is_some())
                    .map(|id| tab_key(id).name)
                    .collect();
                (machine.clone(), names)
            })
            .collect();
        crate::views::launch::Place {
            machine: self.machine.clone(),
            away,
        }
    }

    /// Where the New tab's picks go: back to this window
    /// ([`new_tab_chose`]), and Add project's wizard opened from it.
    fn new_tab_deps(&self, window: &mut Window, cx: &mut Context<Self>) -> crate::views::launch::Deps {
        let mut deps = crate::views::launch::deps(cx);
        let me = window.window_handle();
        let weak = cx.weak_entity();
        let opened = weak.clone();
        deps.open = Rc::new(move |slug, cx| {
            let (key, weak) = (ProjectKey::local(slug), opened.clone());
            // After the launch view's update, which this window's drops.
            cx.defer(move |cx| new_tab_chose(NewTabChoice::Project(key), me, weak, cx));
        });
        let far = weak.clone();
        deps.far = Rc::new(move |key, cx| {
            let weak = far.clone();
            cx.defer(move |cx| new_tab_chose(NewTabChoice::Project(key), me, weak, cx));
        });
        let machine = weak.clone();
        deps.machine = Rc::new(move |pick, cx| {
            let weak = machine.clone();
            cx.defer(move |cx| new_tab_chose(NewTabChoice::Machine(pick), me, weak, cx));
        });
        deps.remote = Rc::new(move |pick, cx| {
            let weak = weak.clone();
            cx.defer(move |cx| new_tab_chose(NewTabChoice::Remote(Box::new(pick)), me, weak, cx));
        });
        let from = me.downcast::<ShelbiWindow>();
        deps.add = Rc::new(move |cx| crate::views::add_project::show(Origin::Workspace, from, cx));
        deps
    }

    /// Drop everything bound to the shown project: its overlay and dialogs,
    /// its views and their sessions and subscriptions, the review flow, the
    /// panel in the column, the feed subscription, its notes.
    fn teardown_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The shown page's split panes detach (their sessions keep running);
        // every page's stay the tab's, for when it shows again.
        self.hide_page(cx);
        // Whatever the review flow still has running opens nothing.
        if let Some(task) = self.review_loader.pending().map(str::to_string) {
            self.review_loader.cancel(&task);
        }
        self.review_loader = ReviewLoader::default();
        // A workspace dialog's draft is the old project's: it goes unsaved
        // (a job it already sent finishes against that project).
        self.pool_dialog = None;
        // So does the rest: New task would create in the project it opened
        // over, and none of them keeps the keyboard or a view to give it back
        // to once the views below go. A create already sent still lands there.
        self.new_task = None;
        self.connect = None;
        self.feedback = None;
        self.overlay = None;
        self.overlay_opened = None;
        self.client.close_overlay();
        // A Changelog image's menu names the old project's image: it closes.
        // (A download already asked for still saves where it was told.)
        self.image_menu = None;
        self.sim_pill_menu = None;
        // Settings opened over the old project's review returns to nothing.
        self.settings_over_review = false;
        // Detach the sessions now (the daemon's stay), then drop the views.
        if let Some(chat) = self.chat.take() {
            chat.update(cx, |chat, cx| chat.hide(cx));
        }
        // The chip and Switch orchestrator panel act on the project they
        // were built for: the next project's chat builds its own. (A switch
        // still running finishes against the old project's link.)
        self.orch_switch = None;
        self.worker_switch = None;
        self.onboarding = None;
        self.onboarding_wanted = false;
        if let Some(ws) = self.workspace.take() {
            ws.update(cx, |ws, cx| ws.hide(cx));
        }
        if let Some(review) = self.review.take() {
            review.update(cx, |r, cx| r.hide(cx));
        }
        // The native views' background reads stop without a join, so a slow
        // read in flight never holds the switch up.
        if let Some(issues) = self.issues.take() {
            issues.update(cx, |v, _| v.stop_workers());
        }
        self.detail_over = None;
        if let Some(activity) = self.activity.take() {
            activity.update(cx, |v, _| v.stop_workers());
        }
        // Dropping it stops it, without waiting on a read in flight.
        self.activity_reader = None;
        if let Some(machines) = self.machines.take() {
            machines.update(cx, |v, _| v.stop_workers());
        }
        self.drop_job_panel(cx);
        if let Some(jobs_reminders) = self.jobs_reminders.take() {
            jobs_reminders.update(cx, |v, cx| v.stop_workers(cx));
        }
        if let Some(changelog) = self.changelog.take() {
            changelog.update(cx, |v, _| v.stop_workers());
        }
        if let Some(docs) = self.docs.take() {
            docs.update(cx, |w, _| w.hide());
        }
        self.docs_return = None;
        self.docs_saved = Default::default();
        self._view_subscriptions.clear();
        self.set_route(Route::View);
        self.workspace_return = None;
        self.column = ColumnSwap::new();
        self.column_moving = false;
        self.collapsed_panel_cols = None;
        self.sidebar_scroll = ScrollHandle::new();
        self.nav_track = SlideTrack::shared();
        self.folds.clear();
        self.cursor = None;
        self.switch_hold = None;
        self.pending_rows = None;
        self.pending_workflow_filter = None;
        self.quiet_review = None;
        self.decisions.clear();
        self.banner = None;
        self.status = None;
        self.flash_generation += 1;
        self._feed_task = None;
        self._feed = None;
        self.link = None;
        self.focus_handle.focus(window, cx);
    }

    /// Where the shown project is left: its view, focus, sidebar selection
    /// and scroll, open review and board filter. `None` for the chooser.
    fn view_state_to_save(&self, cx: &App) -> Option<(ProjectKey, ProjectViewState)> {
        if self.chooser {
            return None;
        }
        let state = ProjectViewState {
            view: Some(self.client.view().as_view_id()),
            sidebar_focused: self.client.focus() == Focus::Sidebar,
            selected: self.selected(cx).map(|t| row_key(&t)),
            scroll_y: self.sidebar_scroll.offset().y.as_f32(),
            review: self.shown_review(cx),
            workspace_return: self.workspace_return.as_ref().map(View::as_view_id),
            workflow_filter: self
                .issues
                .as_ref()
                .map(|i| i.read(cx).workflow_filter())
                .unwrap_or_else(|| self.pending_workflow_filter.clone()),
            collapsed_sections: self.collapsed_sections.iter().map(|s| s.key().to_string()).collect(),
            docs_expanded: match &self.docs {
                Some(w) => w.read(cx).expanded(),
                None => self.docs_saved.expanded.clone(),
            },
            docs_document: match &self.docs {
                Some(w) => w.read(cx).open_path().map(str::to_string),
                None => self.docs_saved.document.clone(),
            },
            docs_keys: match &self.docs {
                Some(w) => w.read(cx).keys(),
                None => self.docs_saved.keys,
            },
            docs_column_keys: match &self.docs {
                Some(w) => w.read(cx).column_keys(),
                None => self.docs_saved.column_keys,
            },
        };
        Some((self.project_handle.key().clone(), state))
    }

    /// Remember where the shown project is left: in the catalog at once (a
    /// switch back reads it from memory) and on disk off the UI thread.
    fn remember_view_state(&mut self, cx: &mut Context<Self>) {
        let Some((project, state)) = self.view_state_to_save(cx) else {
            return;
        };
        if let Some(catalog) = cx.try_global::<Catalog>() {
            catalog.remember_view(&project, state.clone());
        }
        if self.offline() || !persists(cx) {
            return;
        }
        cx.background_executor()
            .spawn(async move {
                if let Err(e) = state.save(&project) {
                    tracing::warn!(error = %e, "could not save the project's view state");
                }
            })
            .detach();
    }

    /// Take on where a project was left: its view and focus, the panel's
    /// Back, the sidebar position (once its rows exist), the board filter.
    /// The main view itself is built after the next frame ([`SwitchHold`]).
    fn adopt_view_state(&mut self, saved: ProjectViewState) {
        let view = saved
            .view
            .as_deref()
            .map(View::from_view_id)
            .unwrap_or_else(|| View::Session("orch".into()));
        self.client.set_view(view);
        if saved.sidebar_focused && !self.collapsed {
            self.client.focus_sidebar();
        } else {
            self.client.focus_main();
        }
        self.workspace_return = saved.workspace_return.as_deref().map(View::from_view_id);
        self.docs_saved = DocsLeft {
            expanded: saved.docs_expanded,
            document: saved.docs_document,
            keys: saved.docs_keys,
            column_keys: saved.docs_column_keys,
        };
        self.pending_workflow_filter = saved.workflow_filter;
        self.collapsed_sections = saved
            .collapsed_sections
            .iter()
            .filter_map(|key| sidebar::Section::from_key(key))
            .collect();
        // Restored, not toggled: drawn as left, with no fold.
        self.folds.clear();
        self.pending_rows = Some(PendingRows {
            selected: saved.selected,
            scroll_y: saved.scroll_y,
        });
        self.apply_pending_rows();
        self.switch_hold = Some(SwitchHold {
            rendered: false,
            review: saved.review,
        });
    }

    /// Scroll the sidebar back where the project was left once the row it
    /// was left on is there: on the skeleton already, or when a snapshot
    /// brings it. A row that is gone once the board has loaded is let go.
    /// The selection itself is the restored view's row ([`Self::selected`]).
    fn apply_pending_rows(&mut self) {
        let Some(pending) = self.pending_rows.clone() else {
            return;
        };
        let listed = pending.selected.as_deref().is_some_and(|key| {
            self.sidebar_entries()
                .iter()
                .filter_map(|e| e.row.target())
                .any(|t| row_key(&t) == key)
        });
        if !listed && pending.selected.is_some() && self.model.board_loading {
            return;
        }
        self.sidebar_scroll
            .set_offset(gpui::point(px(0.0), px(pending.scroll_y)));
        self.pending_rows = None;
    }

    /// The switch's frame is drawn: build the main area's view and attach its
    /// sessions, and reopen the review the project was left with.
    fn finish_switch(&mut self, hold: SwitchHold, window: &mut Window, cx: &mut Context<Self>) {
        let mut view = self.client.view().clone();
        // A workspace the project no longer declares (its rows are known, and
        // it isn't among them) gives way to the chat.
        if let Some(name) = workspace_name(&view) {
            if !self.model.workspaces.is_empty() && self.workspace_row(name).is_none() {
                view = View::Session("orch".into());
                self.workspace_return = None;
            }
        }
        let sidebar_focused = self.client.focus() == Focus::Sidebar;
        if workspace_name(&view).is_some_and(|name| WorkspaceView::wants_panel(self.workspace_row(name).as_ref())) {
            // The workspace panel is where it was: no push to it.
            self.column.show(Occupant::Workspace, Motion::Fade, (self.clock)());
            self.column.finish();
        }
        // Settings, reopened by a switch from its project section, stays in
        // front: the view is built behind it, for Back.
        let settings = matches!(self.route, Route::Settings(_)).then(|| std::mem::replace(&mut self.route, Route::View));
        // Its page's panes attach again, the one it left focused focused.
        self.sync_page(window, cx);
        self.switch_showing = true;
        self.perform(HostCall::ShowView(view), window, cx);
        self.switch_showing = false;
        if let Some(route) = settings {
            self.set_route(route);
            self.focus_main_view(window, cx);
            cx.notify();
            return;
        }
        if let Some(task) = hold.review {
            self.quiet_review = Some(task.clone());
            self.load_review(task, window, cx);
        }
        if sidebar_focused && !self.panel_in_column() {
            self.client.focus_sidebar();
            if !self.renaming() {
                self.focus_handle.focus(window, cx);
            }
        }
        cx.notify();
    }

    /// Remember the window's frame and the display it's relative to, and
    /// save them.
    fn record_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.window_state.frame = Some(bounds_frame(window.window_bounds().get_bounds()));
        self.window_state.display = window_display(window, cx);
        self.schedule_save(cx);
    }

    /// Record this window's slot (its project and frame) and save the slots.
    fn record_slot(&mut self, cx: &mut Context<Self>) {
        // Quitting: the slot stays as it was before anything closed.
        if launch_host::settled(cx) {
            return;
        }
        // A remote tab still opening is the project the window is on.
        let project = if self.on_pending_tab() {
            self.pending.clone()
        } else {
            (!self.chooser).then(|| self.project_handle.key().clone())
        };
        // The shell tabs as they are now, the selected one marked.
        self.keep_shell_tabs();
        let entry = window_state::Slot {
            project,
            open: true,
            state: self.window_state.clone(),
        };
        if cx.has_global::<Shell>() {
            cx.global_mut::<Shell>().session.set(self.slot, entry);
        }
        save_session(cx);
    }

    /// Close this window (⌘W), saving where its project was left. The save
    /// is written here, not off the thread: closing the last window quits the
    /// app, which wouldn't wait for it.
    ///
    /// On the New tab, or a shell's, ⌘W closes that tab instead; in a split
    /// tab, the focused pane unless it is the main pane.
    fn close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.on_new_tab() {
            self.close_new_tab(false, window, cx);
            return;
        }
        // Over a shell, Settings goes first: closing the shell under it would
        // end one that isn't on screen, busy or not.
        if self.settings_alone() && self.on_shell_tab() {
            self.leave_settings(window, cx);
            return;
        }
        // A split tab's focused session pane closes ahead of the window (a
        // shell tab's last pane closes its tab).
        if self.close_focused_pane(window, cx) {
            return;
        }
        if let Some(shell) = self.shell.clone().filter(|_| self.chooser) {
            self.close_shell_tab(&shell, window, cx);
            return;
        }
        if let Some((project, state)) = self.view_state_to_save(cx) {
            if let Some(catalog) = cx.try_global::<Catalog>() {
                catalog.remember_view(&project, state.clone());
            }
            if !self.offline() && persists(cx) {
                if let Err(e) = state.save(&project) {
                    tracing::warn!(error = %e, "could not save the project's view state");
                }
            }
        }
        window.remove_window();
    }

    /// `quit` was quit: its tab goes, and a window still showing it moves to
    /// its neighbor tab (the right one, else the left), else another open
    /// project, else the chooser. A window the user already moved off it
    /// stays where they chose (checked by the project, not by a count of
    /// switches: one that came back to `quit` still has to leave). A remote
    /// window looks no further than its tabs: this machine's open projects
    /// aren't its host's, and its listing doesn't say which of those are
    /// open.
    pub(crate) fn after_quit_project(&mut self, quit: ProjectKey, window: &mut Window, cx: &mut Context<Self>) {
        // A tab names its project's machine too (`devbox:api` isn't `api`).
        let id = tab_id(&quit);
        let neighbor = self.tabs.neighbor(&id).map(str::to_string);
        let pending = self.on_pending_tab() && self.pending.as_ref() == Some(&quit);
        // Its machine's set waiting while the window is on another loses it
        // too (`ms-machine-scope`).
        let parked = self.drop_from_away(&id);
        if self.tabs.remove(&id) || parked {
            self.tabs_changed(cx);
        }
        if !self.shows_key(&quit) && !pending {
            return;
        }
        if neighbor.is_some() {
            self.leave_quit_project(neighbor, window, cx);
            return;
        }
        // Only this machine's open set is read; nothing opens a project on
        // another machine for the window by itself.
        let none_to_read = self.offline() || !quit.is_local();
        let name = quit.name.clone();
        let next = cx.background_executor().spawn(async move {
            if none_to_read {
                return None;
            }
            shelbi_state::list_open_projects()
                .unwrap_or_default()
                .into_iter()
                .find(|p| *p != name)
        });
        cx.spawn_in(window, async move |this, cx| {
            let next = next.await;
            this.update_in(cx, |this, window, cx| {
                if this.shows_key(&quit) || (this.on_pending_tab() && this.pending.as_ref() == Some(&quit)) {
                    // Back on it meanwhile: its tab goes again, and a tab
                    // opened since takes over.
                    if this.tabs.remove(&tab_id(&quit)) {
                        this.tabs_changed(cx);
                    }
                    let next = this.tabs.order().first().cloned().or(next);
                    this.leave_quit_project(next, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Move off a quit project: to `next`, else the chooser.
    fn leave_quit_project(&mut self, next: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        match next {
            Some(project) => self.switch_to(&project, window, cx),
            None => self.show_chooser(window, cx),
        }
    }

    /// Test seam: in a test window (the tap), nothing reaches disk, the CLI
    /// or the daemon.
    fn offline(&self) -> bool {
        #[cfg(any(test, feature = "visual-check"))]
        let offline = self.tap.is_some();
        #[cfg(not(any(test, feature = "visual-check")))]
        let offline = false;
        offline
    }

    /// The sidebar's rows as it draws them (the order and collapse the
    /// keyboard walks).
    fn sidebar_entries(&self) -> Vec<sidebar::Entry> {
        sidebar::layout(&self.model, &self.collapsed_sections)
    }

    fn selectable_count(&self) -> usize {
        self.sidebar_entries().iter().filter(|e| e.row.is_selectable()).count()
    }

    /// Route the main area. Whatever it shows next has its row selected:
    /// the keys' or a click's row is let go.
    fn set_route(&mut self, route: Route) {
        self.route = route;
        self.cursor = None;
        // A workspace dialog belongs to the settings view it was opened from.
        self.pool_dialog = None;
    }

    /// What the main area shows.
    fn shown(&self, cx: &App) -> Shown {
        match &self.route {
            Route::View => Shown::View(self.client.view().clone()),
            Route::Review => Shown::Review(self.review.as_ref().and_then(|r| r.read(cx).task_id().map(str::to_string))),
            // The review row is selected as for any review.
            Route::Result => Shown::Review(self.shown_result(cx)),
            Route::Settings(_) => Shown::Settings,
        }
    }

    /// The sidebar's selected row: the row for what the main area shows (the
    /// Orchestrator's for the chat, a workspace's for its page), unless the
    /// keys or a click have moved it since the main area last changed. None
    /// when what it shows has no row drawn (Machines, Settings, a collapsed
    /// section's row), so no stale row stays selected.
    fn selected(&self, cx: &App) -> Option<SidebarTarget> {
        let shown = self.shown(cx);
        let targets: Vec<SidebarTarget> = self.sidebar_entries().iter().filter_map(|e| e.row.target()).collect();
        if let Some(cursor) = self.cursor.as_ref().filter(|c| c.over == shown && targets.contains(&c.row)) {
            return Some(cursor.row.clone());
        }
        targets.into_iter().find(|t| match (&shown, t) {
            (Shown::View(view), SidebarTarget::View(row)) => view == row,
            (Shown::View(View::Session(name)), SidebarTarget::Workspace(row)) => name == row,
            (Shown::Review(Some(task)), SidebarTarget::Review(row)) => task == row,
            _ => false,
        })
    }

    /// [`Self::selected`] as a selectable-row ordinal.
    fn selected_ordinal(&self, cx: &App) -> Option<usize> {
        let selected = self.selected(cx)?;
        self.sidebar_entries()
            .iter()
            .filter_map(|e| e.row.target())
            .position(|t| t == selected)
    }

    /// Move the selection to `row` without opening it (the keys, a click
    /// before it opens).
    fn select_row(&mut self, row: SidebarTarget, cx: &App) {
        let over = self.shown(cx);
        self.cursor = Some(Cursor { row, over });
    }

    /// Move the selection one selectable row up or down. With nothing
    /// selected, Down starts at the top and Up at the bottom.
    fn step_selection(&mut self, down: bool, cx: &App) {
        let count = self.selectable_count();
        if count == 0 {
            return;
        }
        let ordinal = match (self.selected_ordinal(cx), down) {
            (Some(i), true) => (i + 1).min(count - 1),
            (Some(i), false) => i.saturating_sub(1),
            (None, true) => 0,
            (None, false) => count - 1,
        };
        if let Some(row) = self.target_at(ordinal) {
            self.select_row(row, cx);
        }
    }

    fn target_at(&self, ordinal: usize) -> Option<SidebarTarget> {
        self.sidebar_entries()
            .iter()
            .filter_map(|e| e.row.target())
            .nth(ordinal)
    }

    /// Collapse or expand a sidebar section, folding it closed or open, and
    /// remember it for the project. The selection stays on its row while
    /// that row is drawn (selection follows rows, not ordinals); the keys
    /// skip a section's rows from the moment it starts closing.
    fn toggle_section(&mut self, section: sidebar::Section, cx: &mut Context<Self>) {
        let collapsed = !self.collapsed_sections.remove(&section);
        if collapsed {
            self.collapsed_sections.insert(section);
        }
        self.folds.toggle(
            sidebar::Body::Section(section),
            collapsed,
            (self.clock)(),
            (self.reduce_motion)(),
        );
        self.remember_view_state(cx);
        cx.notify();
    }

    /// A window chord (⌘O ⌘I ⌘L ⌘D, ⌃1 to ⌃9, ⌘1 to ⌘9): open what it names,
    /// selecting its row (or tab) as a click would.
    fn nav_chord(&mut self, chord: NavChord, window: &mut Window, cx: &mut Context<Self>) {
        // ⌘1 to ⌘9 select the tabs, Settings open or not.
        if let NavChord::Tab(n) = chord {
            self.select_tab(usize::from(n), window, cx);
            return;
        }
        // While a task panel holds the column, ⌃1 to ⌃N are its views (the
        // hints it draws), not the hidden sidebar's rows.
        if let NavChord::Row(n) = chord {
            match self.column.target() {
                Occupant::Review => {
                    if let Some(review) = self.review.clone() {
                        review.update(cx, |r, cx| r.view_shortcut(n, window, cx));
                    }
                    return;
                }
                Occupant::Workspace => {
                    if let Some(ws) = self.workspace.clone() {
                        ws.update(cx, |w, cx| w.view_shortcut(n, cx));
                    }
                    return;
                }
                // The settings sidebar's rows are its pages, numbered ⌃1
                // to ⌃9 in order (the frame's badges).
                Occupant::Settings => {
                    if let Some(page) = SettingsPage::for_shortcut(n) {
                        self.show_settings_page(page, cx);
                    }
                    return;
                }
                // The Documentation's tree has no numbered rows.
                Occupant::Docs => return,
                Occupant::Sidebar => {}
            }
        }
        let target = match chord {
            // A view Settings ▸ Navigation hides keeps no chord: the palette
            // opens it.
            NavChord::View(view) => self.model.nav_shows(&view).then_some(SidebarTarget::View(view)),
            NavChord::Row(n) => sidebar::layout(&self.model, &BTreeSet::new())
                .into_iter()
                .find(|e| e.shortcut == Some(n))
                .and_then(|e| e.row.target()),
            NavChord::Tab(_) => None,
        };
        // A collapsed section still answers its chords; the row just isn't
        // there to select.
        if let Some(target) = target {
            self.activate_target(target, window, cx);
        }
    }

    /// Open the selected sidebar row.
    fn activate_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.selected(cx) else {
            return;
        };
        self.activate_target(target, window, cx);
    }

    /// Open what a sidebar row opens, selecting it: what it opens takes the
    /// selection from there (a review still loading keeps it on its row).
    fn activate_target(&mut self, target: SidebarTarget, window: &mut Window, cx: &mut Context<Self>) {
        if let SidebarTarget::Workspace(workspace) = &target {
            if self.refuse_unreachable_open(workspace, cx) {
                return;
            }
        }
        self.select_row(target.clone(), cx);
        self.picked = match &target {
            SidebarTarget::View(view) => Some(Page::of(view)),
            SidebarTarget::Workspace(name) => Some(Page::Workspace(name.clone())),
            SidebarTarget::Review(id) => Some(Page::Review(id.clone())),
            SidebarTarget::Machine(_) => None,
        };
        match target {
            SidebarTarget::View(view) => self.run(CommandKind::ShowView(view), window, cx),
            SidebarTarget::Workspace(workspace) => {
                self.client.focus_main();
                self.run(CommandKind::FocusWorkspace { workspace }, window, cx)
            }
            SidebarTarget::Review(task_id) => {
                self.client.focus_main();
                self.run(CommandKind::LoadReview { task_id }, window, cx)
            }
            SidebarTarget::Machine(name) => self.toggle_machine(name, cx),
        }
    }

    /// While the daemon is unreachable a workspace can't be opened (its
    /// session is the daemon's): say so in a toast, rather than open nothing.
    /// Whether it refused.
    fn refuse_unreachable_open(&mut self, workspace: &str, cx: &mut Context<Self>) -> bool {
        if self.link != Some(DaemonLink::Polling) {
            return false;
        }
        let note = shelbi_app::daemon_link::unreachable_open_note(workspace);
        self.show_toast(Some(shelbi_app::toast::Toast::error(note)), cx);
        true
    }

    /// A click opened a workspace or review row: what it opened hands the
    /// keys past its panel to its content (the keys' Enter leaves them on the
    /// panel, to move through it). The view lands them at its next frame,
    /// once a review still loading has resolved, unless they've moved on.
    fn want_content(&mut self, cx: &mut Context<Self>) {
        match self.route {
            Route::Review => {
                if let Some(review) = self.review.clone() {
                    review.update(cx, |r, cx| r.want_content(cx));
                }
            }
            Route::View if workspace_name(self.client.view()).is_some() => {
                if let Some(ws) = self.workspace.clone() {
                    ws.update(cx, |w, cx| w.want_content(cx));
                }
            }
            _ => {}
        }
    }

    /// Collapse or expand a machine group: at once in the model, persisted
    /// off the UI thread (to `state.json`, shared with the TUI).
    fn toggle_machine(&mut self, name: String, cx: &mut Context<Self>) {
        let collapsed = !self.model.collapsed_machines.remove(&name);
        if collapsed {
            self.model.collapsed_machines.insert(name.clone());
        }
        self.folds.toggle(
            sidebar::Body::Machine(name.clone()),
            collapsed,
            (self.clock)(),
            (self.reduce_motion)(),
        );
        if self.offline() {
            cx.notify();
            return;
        }
        let write = cx.background_executor().spawn(async move {
            shelbi_state::toggle_sidebar_machine_collapsed(&name).map_err(|e| e.to_string())
        });
        cx.spawn(async move |this, cx| {
            if let Err(e) = write.await {
                this.update(cx, |this, cx| {
                    this.banner = Some(format!("Couldn't save the collapse: {e}").into());
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
        cx.notify();
    }

    /// Run a registry command. While a relaunch is required (the CLI was
    /// upgraded under the app) or the hub is reloading, commands that reach
    /// the daemon are refused.
    fn run(&mut self, kind: CommandKind, window: &mut Window, cx: &mut Context<Self>) {
        // What a remote window can't run yet: refused with the reason the
        // menus and the palette show it with (never dispatched).
        if let Some(reason) = self.unavailable(&kind) {
            self.banner = Some(reason.into());
            cx.notify();
            return;
        }
        // The palette's workspace entries, like the sidebar's rows.
        if let CommandKind::FocusWorkspace { workspace } = &kind {
            if self.refuse_unreachable_open(workspace, cx) {
                return;
            }
        }
        #[cfg(any(test, feature = "visual-check"))]
        if let Some(tap) = &self.tap {
            commands::dispatch_command(&kind, &mut *tap.borrow_mut());
            return;
        }
        if let Some(paused) = self.daemon_paused().filter(|_| commands::sends_to_daemon(&kind)) {
            self.banner = Some(paused.into());
            cx.notify();
            return;
        }
        // Until bootstrap is ready no daemon launcher is installed, and
        // `shelbi_state::ensure_daemon_running` refuses to fall back to
        // `current_exe()` (this app, not the CLI; see `main`), so the command
        // would only fail. Hold daemon-bound commands until then.
        if self.ready().is_none() && commands::sends_to_daemon(&kind) {
            self.banner = Some("Still connecting to Shelbi: try again in a moment.".into());
            cx.notify();
            return;
        }
        let mut calls: Vec<HostCall> = Vec::new();
        commands::dispatch_command(&kind, &mut calls);
        for call in calls {
            self.perform(call, window, cx);
        }
        cx.notify();
    }

    /// Run `kind`, picked with an overlay up that has just closed. Closing
    /// it may have moved the keys (off an issue floating over a workspace),
    /// so what was listed is what a Print prints.
    fn run_from_overlay(&mut self, kind: CommandKind, window: &mut Window, cx: &mut Context<Self>) {
        self.ran_from_overlay = true;
        self.run(kind, window, cx);
        self.ran_from_overlay = false;
    }

    /// Why `kind` can't run in this window (a remote window's reasons,
    /// `shelbi_app::remote_window::command_unavailable`), or `None`.
    pub(crate) fn unavailable(&self, kind: &CommandKind) -> Option<String> {
        let host = self.remote()?.session.host.as_str();
        shelbi_app::remote_window::command_unavailable(kind, host, self.agreement().as_deref())
    }

    fn perform(&mut self, call: HostCall, window: &mut Window, cx: &mut Context<Self>) {
        match call {
            HostCall::ShowView(view) => {
                // Opening a workspace from another view remembers that view
                // for the panel's Back; moving between workspaces (or back to
                // the one a review was opened over) keeps it.
                if workspace_name(&view).is_none() {
                    self.workspace_return = None;
                } else if workspace_name(self.client.view()).is_none() {
                    self.workspace_return = Some(self.client.view().clone());
                }
                // Likewise the Documentation's ‹; moving off it stops its reads.
                let on_docs = matches!(self.client.view(), View::Docs) && matches!(self.route, Route::View);
                if matches!(view, View::Docs) {
                    if !on_docs {
                        self.docs_return = Some(self.client.view().clone()).filter(|v| !matches!(v, View::Docs));
                    }
                } else if let Some(docs) = &self.docs {
                    docs.update(cx, |w, _| w.hide());
                }
                // The selection is the shown view's row again, even where
                // the keys had moved it off the view already shown.
                self.set_route(Route::View);
                let chat = is_chat(&view);
                match view {
                    View::Issues => {
                        self.ensure_issues(window, cx);
                    }
                    View::Changelog => {
                        self.ensure_changelog(window, cx);
                        crate::far_files::recheck(self.project_handle.link.key(), cx);
                    }
                    View::Docs => {
                        let docs = self.ensure_docs(window, cx);
                        docs.update(cx, |w, cx| w.show(window, cx));
                    }
                    View::Activity => {
                        self.ensure_activity(window, cx);
                    }
                    View::Machines => {
                        self.ensure_machines(window, cx);
                    }
                    View::Jobs => {
                        self.ensure_jobs_reminders(Segment::Jobs, window, cx);
                    }
                    View::Reminders => {
                        self.ensure_jobs_reminders(Segment::Reminders, window, cx);
                    }
                    View::Session(_) => {}
                }
                self.client.set_view(view);
                self.client.focus_main();
                self.banner = None;
                if chat {
                    // Selecting it again while it is failed or given up
                    // re-opens it (a relaunch with a fresh budget).
                    let chat = self.ensure_chat(window, cx);
                    chat.update(cx, |chat, cx| chat.show(cx));
                }
                if let Some(name) = workspace_name(self.client.view()).map(str::to_string) {
                    // Selecting it again re-selects its pane (re-opening a
                    // dead one), as the chat does.
                    let row = self.workspace_row(&name);
                    let ws = self.ensure_workspace(window, cx);
                    // Its pane attaches once the push has settled. An idle
                    // workspace has no panel to push: its page shows at once.
                    let hold =
                        WorkspaceView::wants_panel(row.as_ref()) && self.push_ahead(Occupant::Workspace);
                    ws.update(cx, |ws, cx| {
                        ws.hold_content(hold, cx);
                        ws.show(&name, row, cx)
                    });
                }
                self.sync_chat(window, cx);
                // A page keeps the pane that had the keyboard there; what
                // the sidebar picked shows in the main pane, which takes it.
                if self.switch_showing {
                    self.sync_page(window, cx);
                } else {
                    self.arrive(window, cx);
                }
                self.focus_main_view(window, cx);
                // Opening the Documentation (or ⌘D on it) starts in its
                // Search; going back to it leaves the keyboard where it was.
                let picked =
                    !self.switch_showing && !self.showing_again && !self.renaming() && self.main_has_pane_focus();
                if picked && matches!(self.client.view(), View::Docs) {
                    if let Some(docs) = self.docs.clone() {
                        docs.update(cx, |w, cx| w.focus_search(window, cx));
                    }
                }
            }
            HostCall::IssueCommand(kind) => {
                let issues = self.ensure_issues(window, cx);
                issues.update(cx, |v, cx| v.run_issue_command(&kind, window, cx));
            }
            // In place: this window becomes the target's.
            HostCall::SwitchProject(project) => self.switch_to(&project, window, cx),
            // A window on a New tab on this window's machine, whatever this
            // one shows (a project, a New tab, the chooser). After this
            // update, so the new window's first frame isn't nested in ours.
            HostCall::NewWindow => {
                let machine = self.machine.clone();
                cx.defer(move |cx| {
                    open_new_tab_window(&machine, cx);
                })
            }
            // View ▸ Switch Machine… (⇧⌘M): the switcher's menu, lit on the
            // window's machine as Space on the button lights it. Listed only
            // while the switcher shows; a stale pick (it hid meanwhile)
            // does nothing.
            HostCall::SwitchMachine => {
                if self.switcher_wanted(cx) {
                    self.open_machine_menu(true, window, cx);
                }
            }
            HostCall::ListSimulators => self.list_simulators(window, cx),
            HostCall::Print => self.print(app_print::PrintFrom::Focused, window, cx),
            // Window ▸ Panes and the palette's pane rows: the shown tab's
            // panes, as the pane chords run them.
            HostCall::Pane(command) => self.run_pane_command(command, window, cx),
            // Switch Project… with no project named: the New tab's launch
            // screen lists them (the chooser already does).
            HostCall::OpenNewTab => self.new_tab(window, cx),
            // Leave, keeping every session and agent running.
            HostCall::Detach => cx.quit(),
            HostCall::DetachOthers => self.detach_others(cx),
            HostCall::QuitProject => self.confirm_quit_project(window, cx),
            HostCall::CloseOtherProjects => {
                let keep = self.shown_id();
                self.confirm_close_other_projects(keep, window, cx);
            }
            HostCall::QuitShelbi => self.confirm_quit_shelbi(window, cx),
            HostCall::ToggleZen => self.toggle_zen(window, cx),
            HostCall::OpenErrorLog => self.open_error_log(window, cx),
            HostCall::OpenSettings => self.open_settings(None, window, cx),
            HostCall::ChangeTheme => self.change_theme(window, cx),
            HostCall::SendFeedback => self.open_feedback(window, cx),
            HostCall::NewIssue => self.open_new_task(window, cx),
            HostCall::ConnectTracker => self.open_tracker_connect(window, cx),
            HostCall::SwitchOrchestrator => self.open_orchestrator_switch(window, cx),
            HostCall::SwitchSession(workspace) => self.open_worker_session_switch(&workspace, window, cx),
            // After this update, so the window's first frame isn't nested in
            // ours (as New Window).
            HostCall::OpenAbout => cx.defer(crate::views::about::show_about),
            HostCall::OpenAcknowledgements => cx.defer(crate::views::about::show_bundled_software),
            HostCall::OpenAddProject => self.open_add_project(window, cx),
            HostCall::OpenIssue(id) => self.open_task(&id, window, cx),
            HostCall::OpenChangelogEntry(id) => self.open_changelog_entry(id, window, cx),
            HostCall::OpenDoc(path) => self.open_doc(path, window, cx),
            HostCall::ConnectRemote => self.open_connect(window, cx),
            // Its own window, after this update (as New Window).
            HostCall::ShowLaunchScreen => cx.defer(|cx| {
                crate::views::launch::show(cx);
            }),
            HostCall::OpenTerminalView => self.open_terminal_view(cx),
            HostCall::OpenShell(place) => self.open_shell_at(place, window, cx),
            HostCall::LoadReview(task_id) => self.load_review(task_id, window, cx),
            HostCall::ApproveReview(id) => {
                let m = Mutation::ApproveReview {
                    project: self.project.clone(),
                    id: id.clone(),
                };
                self.run_review_mutation(id, m, Decision::Approve, window, cx);
            }
            HostCall::AskRejectReason(id) => {
                if self.refuse_second_decision(&id, cx) {
                    return;
                }
                self.ask_reject_reason(id, window, cx);
            }
            HostCall::RejectReview(id, reason) => self.reject(id, reason, window, cx),
            HostCall::OpenEditor(target) => self.open_editor(target, cx),
        }
    }

    /// `edit:*`: open the target's file (the workflows directory for
    /// `edit:workflows`) in the user's editor, the path the TUI opens
    /// (`edit_target_path`). The lookup and the launch run off the UI thread;
    /// a terminal editor opens in Terminal.app, a GUI editor directly.
    ///
    /// A remote window's files are on the far machine: the far daemon opens
    /// the target in an editor session there, shown in a window of its own
    /// (`views::far_editor`).
    fn open_editor(&mut self, target: EditTarget, cx: &mut Context<Self>) {
        if self.project_handle.link.is_remote() {
            let label = edit_target_label(&target);
            crate::views::far_editor::open_from(
                &self.project_handle.link,
                shelbi_app::far::FarFile::Target(target),
                label,
                cx,
                |this: &mut Self, e, cx| {
                    this.banner = Some(e.into());
                    cx.notify();
                },
            );
            return;
        }
        let project = self.project.clone();
        self.open_in_editor(move || shelbi_app::command_model::edit_target_path(&project, &target), cx);
    }

    /// Open workflow `name`'s editor (Settings ▸ Workflows' edit button, a
    /// row's click, a workflow just created): it takes the whole window,
    /// the settings sidebar hidden, until it closes back onto the page.
    fn edit_workflow(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(test)]
        self.edited_workflows.push(name.clone());
        self.focus_before_editor(window, cx);
        if let Route::Settings(view) = &self.route {
            view.update(cx, |v, cx| v.open_editor(&name, window, cx));
        }
        cx.notify();
    }

    /// Open agent `name`'s details (Settings ▸ Agents' edit button, a row's
    /// click, an agent just created): like the workflow editor, it takes
    /// the whole window until it closes back onto the page.
    fn edit_agent(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(test)]
        self.edited_agents.push(name.clone());
        self.focus_before_editor(window, cx);
        if let Route::Settings(view) = &self.route {
            view.update(cx, |v, cx| v.open_agent_editor(&name, window, cx));
        }
        cx.notify();
    }

    /// Open the form Settings ▸ Workspaces asks for: New workspace, a
    /// workspace's edit button, row or menu item, and Remove workspace… open
    /// a workspace dialog over the window; Add machine and Configure go to
    /// the settings view, which opens its machine form. One dialog at a time.
    fn open_pool_form(&mut self, intent: Intent, window: &mut Window, cx: &mut Context<Self>) {
        // A remote project's workspaces and machines change on the far hub:
        // the forms' services send their requests there.
        #[cfg(test)]
        self.pool_forms.push(intent.clone());
        let Route::Settings(view) = &self.route else {
            return;
        };
        let view = view.clone();
        if self.dialog_open(cx) {
            return;
        }
        let page = view.read(cx).workspaces();
        let dialog = match intent {
            // A dialog that can't open (the pool not read yet, a workspace
            // gone) leaves the page as it was.
            Intent::NewWorkspace | Intent::EditWorkspace(_) | Intent::RemoveWorkspace(_) => {
                DialogBody::for_intent(&intent, &page, cx)
                    .map(|body| {
                        let far = self.project_handle.link.is_remote().then(|| self.project_handle.link.clone());
                        cx.new(|cx| WorkspaceDialog::new(body, page, far, window, cx))
                    })
            }
            Intent::AddMachine | Intent::ConfigureMachine(_) => {
                view.update(cx, |v, cx| v.open_pool_form(&intent, window, cx));
                None
            }
        };
        if let Some(dialog) = dialog {
            let sub = cx.subscribe_in(&dialog, window, |this, _, event: &WorkspaceDialogEvent, window, cx| match event {
                WorkspaceDialogEvent::Closed { done } => this.close_pool_dialog(done.clone(), window, cx),
            });
            self.pool_dialog = Some((dialog, sub));
        }
        cx.notify();
    }

    /// The workspace dialog closed: drop it, read the pool again after a
    /// change, and give the keyboard back to the button that opened it.
    fn close_pool_dialog(
        &mut self,
        done: Option<shelbi_app::settings::workspace_form::Outcome>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pool_dialog = None;
        if let Route::Settings(view) = &self.route {
            view.update(cx, |v, cx| v.pool_dialog_closed(done.as_ref(), window, cx));
        }
        cx.notify();
    }

    /// Open the dialog `intent` asks for, its Machine picker open when
    /// `picker` (`--visual-figma`).
    #[cfg(feature = "visual-check")]
    pub(crate) fn offscreen_open_pool_form(&mut self, intent: Intent, picker: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.open_pool_form(intent, window, cx);
        if picker {
            if let Some((dialog, _)) = &self.pool_dialog {
                dialog.update(cx, |d, cx| d.offscreen_open_picker(window, cx));
            }
        }
    }

    /// The open workspace dialog (tests).
    #[cfg(test)]
    pub(crate) fn pool_dialog(&self) -> Option<Entity<WorkspaceDialog>> {
        self.pool_dialog.as_ref().map(|(d, _)| d.clone())
    }

    /// Open Contact Us (the sidebar footer's megaphone, Help ▸ Send
    /// Feedback…) over the window, closing an overlay first. It waits while
    /// another dialog is up, and opens once.
    pub(crate) fn open_feedback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open(cx) {
            return;
        }
        if self.overlay.is_some() {
            self.close_overlay(window, cx);
        }
        let restore = window.focused(cx);
        let dialog = cx.new(|cx| FeedbackDialog::new(window, cx));
        let sub = cx.subscribe_in(&dialog, window, |this, _, event: &FeedbackEvent, window, cx| match event {
            FeedbackEvent::Closed => this.close_feedback(window, cx),
        });
        self.feedback = Some((dialog, sub, restore));
        cx.notify();
    }

    /// Open Set Up Simulators over the window (Settings ▸ General ▸
    /// Simulators' Set Up Simulators…, and the first time a simulator is opened
    /// or started: whatever does that opens this instead while
    /// `simulators: limit:` is unset), closing an overlay first. It waits while another dialog is
    /// up, and opens once.
    pub(crate) fn open_sim_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open(cx) {
            return;
        }
        if self.overlay.is_some() {
            self.close_overlay(window, cx);
        }
        let restore = window.focused(cx);
        let dialog = cx.new(|cx| SimSetupDialog::new(window, cx));
        let sub = cx.subscribe_in(&dialog, window, |this, _, event: &SimSetupEvent, window, cx| match event {
            SimSetupEvent::Closed(saved) => {
                if let Some((_, _, restore)) = this.sim_setup.take() {
                    this.give_keys_back(restore, window, cx);
                }
                if saved.is_some() {
                    if let Route::Settings(view) = &this.route {
                        view.update(cx, |v, cx| v.look_for_sims(cx));
                    }
                }
                // What was picked before setup carries on, or is let go.
                let waiting = this.sim_waiting_setup.take();
                if let Some(waiting) = waiting.filter(|_| saved.is_some()) {
                    this.sim_setup_done(waiting, window, cx);
                }
                cx.notify();
            }
        });
        self.sim_setup = Some((dialog, sub, restore));
        cx.notify();
    }

    /// The open Set Up Simulators (tests).
    #[cfg(test)]
    pub(crate) fn sim_setup_dialog(&self) -> Option<Entity<SimSetupDialog>> {
        self.sim_setup.as_ref().map(|(d, _, _)| d.clone())
    }

    /// Open New task (the board's New issue and `n`, File ▸ New Issue…, the
    /// palette's New Issue) over the window, closing an overlay first. Its
    /// pickers list the board's workflows (read from disk when the board
    /// hasn't loaded). It waits while another dialog is up, and opens once.
    pub(crate) fn open_new_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog_open(cx) || self.chooser {
            return;
        }
        if self.overlay.is_some() {
            self.close_overlay(window, cx);
        }
        let loaded = self
            .issues
            .as_ref()
            .map(|issues| issues.read(cx).new_task_workflows())
            .filter(|(workflows, _)| !workflows.is_empty());
        // Unloaded board: ask the window's source (this machine's disk, or
        // the host over its relay), as the board's own read does.
        let (workflows, default_workflow) = loaded.unwrap_or_else(|| match self.project_handle.source.workflow_config() {
            Ok(config) => (config.workflows().cloned().collect(), config.default_workflow().to_string()),
            Err(_) => (Vec::new(), shelbi_core::DEFAULT_WORKFLOW_NAME.to_string()),
        });
        // The board rules come with the board's read; an unloaded board
        // has none yet, and the create still checks them on the tracker.
        let rules = self.issues.as_ref().and_then(|issues| issues.read(cx).new_task_rules());
        let restore = window.focused(cx);
        let link = self.project_handle.link.clone();
        let dialog = cx.new(|cx| {
            let mut dialog = NewTaskDialog::new(link, &workflows, &default_workflow, window, cx);
            dialog.set_rules(rules);
            dialog
        });
        let sub = cx.subscribe_in(&dialog, window, |this, _, event: &NewTaskEvent, window, cx| {
            if let Some((_, _, restore)) = this.new_task.take() {
                this.give_keys_back(restore, window, cx);
            }
            if let NewTaskEvent::Created(message) = event {
                // The board reads again now (the daemon's change note would
                // wake it too), and the window says what happened.
                if let Some(issues) = &this.issues {
                    issues.update(cx, |view, cx| view.reload(cx));
                }
                this.flash(message.clone(), cx);
            }
            cx.notify();
        });
        self.new_task = Some((dialog, sub, restore));
        cx.notify();
    }

    /// The open New task dialog (tests).
    #[cfg(test)]
    pub(crate) fn new_task(&self) -> Option<Entity<NewTaskDialog>> {
        self.new_task.as_ref().map(|(d, _, _)| d.clone())
    }

    /// The open New task dialog (`--visual-figma`).
    #[cfg(feature = "visual-check")]
    pub(crate) fn offscreen_new_task(&self) -> Option<Entity<NewTaskDialog>> {
        self.new_task.as_ref().map(|(d, _, _)| d.clone())
    }

    /// Open Connect to Remote Session (Shelbi ▸ Connect to Remote Session…,
    /// the palette) over the window, closing an overlay first. It waits
    /// while another dialog is up, and opens once.
    pub(crate) fn open_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_connect_with(None, window, cx);
    }

    /// [`Self::open_connect`], its field prefilled with a host and the line
    /// under it with that host's error (a machine screen's Change Host…).
    fn open_connect_with(
        &mut self,
        prefill: Option<(String, Option<RemoteError>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog_open(cx) {
            return;
        }
        if self.overlay.is_some() {
            self.close_overlay(window, cx);
        }
        let restore = window.focused(cx);
        let dialog = cx.new(|cx| match prefill {
            Some((host, error)) => ConnectDialog::with_host(&host, error.as_ref(), window, cx),
            None => ConnectDialog::new(window, cx),
        });
        let sub = cx.subscribe_in(&dialog, window, |this, _, event: &ConnectEvent, window, cx| match event {
            ConnectEvent::Closed(pick) => {
                if let Some((_, _, restore)) = this.connect.take() {
                    this.give_keys_back(restore, window, cx);
                }
                if let Some(pick) = pick {
                    this.flash(format!("Connected to {}.", pick.session().host), cx);
                    // This window moves there, after this update.
                    let (pick, me) = (pick.clone(), window.window_handle());
                    cx.defer(move |cx| crate::views::remote_session::open_pick_in(pick, Some(me), cx));
                }
                cx.notify();
            }
        });
        self.connect = Some((dialog, sub, restore));
        cx.notify();
    }

    /// ⌘W over Contact Us or Connect to Remote Session: cancel it.
    fn dismiss_dialog(&self, cx: &mut Context<Self>) {
        if let Some((d, _, _)) = &self.feedback {
            d.update(cx, |d, cx| d.dismiss(cx));
        } else if let Some((d, _, _)) = &self.sim_setup {
            d.update(cx, |d, cx| d.dismiss(cx));
        } else if let Some((d, _, _)) = &self.new_task {
            d.update(cx, |d, cx| d.dismiss(cx));
        } else if let Some((d, _, _)) = &self.connect {
            d.update(cx, |d, cx| d.dismiss(cx));
        }
    }

    /// [`Self::modal_open`], or one of Settings' own dialogs is up (a
    /// machine's form, Tailscale SSH at a machine).
    fn dialog_open(&self, cx: &App) -> bool {
        let in_settings = match &self.route {
            Route::Settings(view) => view.read(cx).machine_form().is_some() || self.ssh_dialog(cx).is_some(),
            _ => false,
        };
        in_settings || self.modal_open()
    }

    /// Settings ▸ General's dialog for Tailscale SSH at a machine.
    pub(crate) fn ssh_dialog(&self, cx: &App) -> Option<Entity<crate::views::ssh_dialog::SshDialogView>> {
        match &self.route {
            Route::Settings(view) => view.read(cx).ssh_dialog(),
            _ => None,
        }
    }

    /// A modal dialog is up over the window (Contact Us, Connect to Remote
    /// Session, a workspace dialog).
    fn modal_open(&self) -> bool {
        self.feedback.is_some()
            || self.sim_setup.is_some()
            || self.new_task.is_some()
            || self.connect.is_some()
            || self.pool_dialog.is_some()
    }

    /// The open Connect dialog (tests).
    #[cfg(test)]
    pub(crate) fn connect_dialog(&self) -> Option<Entity<ConnectDialog>> {
        self.connect.as_ref().map(|(d, _, _)| d.clone())
    }

    /// Contact Us closed: drop it and give the keyboard back to where it was.
    fn close_feedback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((_, _, restore)) = self.feedback.take() {
            self.give_keys_back(restore, window, cx);
        }
        cx.notify();
    }

    /// The open Contact Us dialog (`--visual-figma`).
    #[cfg(feature = "visual-check")]
    pub(crate) fn offscreen_feedback(&self) -> Option<Entity<FeedbackDialog>> {
        self.feedback.as_ref().map(|(d, _, _)| d.clone())
    }

    /// The open Contact Us dialog (tests).
    #[cfg(test)]
    pub(crate) fn feedback(&self) -> Option<Entity<FeedbackDialog>> {
        self.feedback.as_ref().map(|(d, _, _)| d.clone())
    }

    /// The project's workspaces or machines changed on disk: read the feed
    /// now, so the sidebar's workspace tree (and the workspace shown, if it
    /// went) follow without waiting out its timer.
    fn pool_changed(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.pool_refreshes += 1;
        }
        if let Some(feed) = &self._feed {
            feed.request();
        }
        cx.notify();
    }

    /// Settings ▸ Navigation saved `views`: the sidebar lists them now, not
    /// at the feed's next read (which reads the same file), and the palette
    /// and the Go menu's chords follow.
    fn nav_changed(&mut self, views: &[shelbi_core::NavView], cx: &mut Context<Self>) {
        self.model.nav = shelbi_app::view::nav_items(views);
        let entries = self.palette_entries(cx);
        if let Some(ActiveOverlay::Palette { palette, .. }) = &mut self.overlay {
            palette.set_entries(entries);
        }
        if let Some(feed) = &self._feed {
            feed.request();
        }
        self.sync_menus(cx);
        cx.notify();
    }

    /// Whether the workflow editor (or the agent editor) holds the window.
    fn editing_workflow(&self, cx: &App) -> bool {
        matches!(&self.route, Route::Settings(view) if view.read(cx).editing())
    }

    /// Open the file `find` locates in the user's editor and say so. The
    /// lookup and the launch run off the UI thread; a terminal editor opens
    /// in Terminal.app, a GUI editor directly.
    fn open_in_editor(&mut self, find: impl FnOnce() -> Option<std::path::PathBuf> + Send + 'static, cx: &mut Context<Self>) {
        let launch = cx.background_executor().spawn(async move {
            let path = find()
                .filter(|p| p.exists())
                .ok_or_else(|| "Couldn't find that file to edit.".to_string())?;
            let editor = crate::views::external_edit::open_file(&path)?;
            Ok::<_, String>(format!(
                "Opened {} in {editor}.",
                path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            ))
        });
        cx.spawn(async move |this, cx| {
            let result = launch.await;
            this.update(cx, |this, cx| match result {
                Ok(message) => this.flash(message, cx),
                Err(e) => {
                    this.banner = Some(e.into());
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The board for the window's project, created on first use. Its
    /// commands come back through [`Self::run`], so they take the same
    /// relaunch / bootstrap gates as the sidebar's.
    fn ensure_issues(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<IssuesView> {
        if let Some(issues) = &self.issues {
            return issues.clone();
        }
        let project = self.project_handle.clone();
        let issues = cx.new(|cx| IssuesView::new(&project, cx));
        // The task pane's live session: attach only, through the same
        // sessions the Workspace view reaches.
        let handle = window.window_handle();
        let sink = self._feed.as_ref().map(|f| f.session_sink());
        let deps = SessionDeps::live(&project);
        #[cfg(any(test, feature = "visual-check"))]
        let deps = self.workspace_deps.as_ref().map(|d| (d.sessions)()).unwrap_or(deps);
        issues.update(cx, |v, cx| v.host_sessions(handle, deps, sink, cx));
        let pane_width = self.window_state.task_pane_width;
        issues.update(cx, |v, cx| v.set_pane_width(pane_width, cx));
        let sub = cx.subscribe_in(&issues, window, |this, _, ev: &IssuesEvent, window, cx| match ev {
            IssuesEvent::Command(kind) => this.run(kind.clone(), window, cx),
            // A click in the pane's terminal moves the window's focus model
            // to the main area, so the sidebar stops taking keys.
            IssuesEvent::Focused => {
                this.client.focus_main();
                cx.notify();
            }
            // A drag of the task pane's edge ended: the window keeps the
            // width, like the sidebar's.
            IssuesEvent::PaneWidth(width) => this.pane_width_chosen(*width, cx),
            IssuesEvent::OpenSettings(page) => this.open_settings(Some(*page), window, cx),
            IssuesEvent::Print(id) => this.print(app_print::PrintFrom::Issue(id.clone()), window, cx),
        });
        self._view_subscriptions.push(sub);
        let sub = cx.observe_in(&issues, window, |this, _, window, cx| this.sync_detail_over(window, cx));
        self._view_subscriptions.push(sub);
        if let Some(filter) = self.pending_workflow_filter.take() {
            issues.update(cx, |v, cx| v.restore_workflow_filter(Some(filter), cx));
        }
        self.issues = Some(issues.clone());
        self.update_task_rows(cx);
        issues
    }

    /// Hand the board the sidebar's workspace and review rows: which agent
    /// works the task its pane shows.
    fn update_task_rows(&mut self, cx: &mut Context<Self>) {
        if let Some(issues) = self.issues.clone() {
            let (workspaces, reviews) = (self.model.workspaces.clone(), self.model.reviews.clone());
            issues.update(cx, |v, cx| v.set_task_rows(workspaces, reviews, cx));
        }
    }

    /// Tell the board whether the window shows it (or its pane floating
    /// over another screen), and what that screen shows: a hidden pane
    /// detaches its session, and a pane over a screen already showing it
    /// leaves it out.
    fn sync_issues_shown(&mut self, cx: &mut Context<Self>) {
        let Some(issues) = self.issues.clone() else {
            return;
        };
        let ready = matches!(self.boot, Boot::Ready(_)) && !self.chooser;
        let board = ready && matches!(self.route, Route::View) && matches!(self.client.view(), View::Issues);
        // A pane closed over another screen keeps its session while it
        // slides out.
        let floating = ready && (issues.read(cx).is_floating() || issues.read(cx).closing_over());
        let mut main_shows = MainShows::default();
        if floating {
            main_shows.workspace = self
                .workspace
                .as_ref()
                .filter(|w| w.read(cx).is_shown())
                .and_then(|w| w.read(cx).workspace().map(str::to_string));
            main_shows.review_task = self
                .review
                .as_ref()
                .filter(|r| matches!(self.route, Route::Review) && r.read(cx).is_shown())
                .and_then(|r| r.read(cx).task_id().map(str::to_string));
        }
        issues.update(cx, |v, cx| v.set_shown(board || floating, main_shows, cx));
    }

    /// The orchestrator chat for the window's project, created on first use.
    fn ensure_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<ChatView> {
        if let Some(chat) = &self.chat {
            return chat.clone();
        }
        let project = self.project.clone();
        let handle = window.window_handle();
        let sink = self._feed.as_ref().map(|f| f.session_sink());
        let deps = ChatDeps::live(&self.project_handle);
        #[cfg(any(test, feature = "visual-check"))]
        let deps = self.chat_deps.as_ref().map(|make| make()).unwrap_or(deps);
        let chat = cx.new(|cx| ChatView::orchestrator(&project, handle, deps, sink, cx));
        let sub = cx.subscribe(&chat, |this, _, ev: &ChatEvent, cx| match ev {
            // A click in the terminal moves the window's focus model to the
            // main area, so the sidebar stops taking keys.
            ChatEvent::Focused => {
                this.client.focus_main();
                cx.notify();
            }
            // Only a close-on-exit pane (the user shell) ends; the chat
            // restarts instead. A split pane's end, bell and program are its
            // own.
            ChatEvent::Ended
            | ChatEvent::PaneEnded(_)
            | ChatEvent::PaneFailed(_)
            | ChatEvent::Bell
            | ChatEvent::Program => {}
        });
        self._view_subscriptions.push(sub);
        self.chat = Some(chat.clone());
        self.update_chat_supervisor_status(cx);
        self.ensure_orchestrator_switch(window, cx);
        chat
    }

    /// The Orchestrator view's Switch panel, built with the
    /// chat.
    fn ensure_orchestrator_switch(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<SwitchPanel> {
        // Only the shown project's: a panel built for another (a project the
        // window showed before) is never reused.
        if let Some(panel) = &self.orch_switch {
            if panel.read(cx).project() == self.project_handle.key() {
                return panel.clone();
            }
        }
        let handle = self.project_handle.clone();
        let panel = cx.new(|cx| SwitchPanel::new(handle, window, cx));
        let sub = cx.subscribe_in(&panel, window, |this, _, event: &SwitchEvent, window, cx| {
            if let SwitchEvent::Switched(line) = event {
                this.flash(line.clone(), cx);
            }
            // The keyboard goes back to the chat (the relaunched session's,
            // once it reattaches).
            if let Some(chat) = this.chat.clone() {
                let handle = gpui::Focusable::focus_handle(chat.read(cx), cx);
                window.focus(&handle, cx);
            }
            cx.notify();
        });
        self._view_subscriptions.push(sub);
        self.orch_switch = Some(panel.clone());
        panel
    }

    /// Switch Orchestrator Provider (the palette's; the header button opens it too):
    /// the Orchestrator view, the panel open over it. It waits while a
    /// dialog is up.
    pub(crate) fn open_orchestrator_switch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open() {
            return;
        }
        if self.overlay.is_some() {
            self.close_overlay(window, cx);
        }
        if !is_chat(self.client.view()) || !matches!(self.route, Route::View) {
            self.run(CommandKind::ShowView(View::Session("orch".into())), window, cx);
        }
        self.ensure_chat(window, cx);
        let panel = self.ensure_orchestrator_switch(window, cx);
        panel.update(cx, |p, cx| p.open(window, cx));
        cx.notify();
    }

    /// The worker session the main area shows, as a switch names it: a
    /// working workspace's agent on its issue, or the Review agent of the
    /// review shown. `None` when the main area shows no worker session.
    fn shown_worker_session(&self, cx: &App) -> Option<SwitchTarget> {
        match &self.route {
            Route::View if matches!(self.client.view(), View::Session(_)) && !is_chat(self.client.view()) => {
                let name = self.workspace.as_ref()?.read(cx).workspace()?.to_string();
                let row = self.workspace_row(&name)?;
                Some(SwitchTarget::Workspace {
                    workspace: name,
                    agent: row.agent.unwrap_or_else(|| "developer".into()),
                    task: row.current_task?,
                })
            }
            Route::Review => {
                let task = self.shown_review(cx)?;
                let workspace = self.review_row(&task)?.workspace?;
                Some(SwitchTarget::Workspace { workspace, agent: shelbi_state::REVIEW_AGENT.into(), task })
            }
            _ => None,
        }
    }

    /// What the main area shows now, as Switch Provider reads it.
    fn shown_switch_now(&self, cx: &App) -> ShownSwitch {
        ShownSwitch {
            worker: self.shown_worker_session(cx).and_then(|target| match target {
                SwitchTarget::Orchestrator => None,
                SwitchTarget::Workspace { workspace, agent, .. } => {
                    Some(shelbi_app::command::SessionSwitchItem { workspace, agent })
                }
            }),
            orchestrator: matches!(self.route, Route::View) && is_chat(self.client.view()),
        }
    }

    /// Keep the shown worker session's switch panel: built for its project
    /// and workspace (a panel built for another is dropped, never reused),
    /// following the issue and agent the workspace's row names. The
    /// palette's and the View menu's Switch Provider follow the session
    /// shown (the menus rebuilt when it changes).
    fn sync_worker_switch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.shown_switch_now(cx);
        if shown != self.shown_switch {
            self.shown_switch = shown;
            cx.defer_in(window, |this, _, cx| this.sync_menus(cx));
        }
        let Some(target) = self.shown_worker_session(cx) else {
            return;
        };
        if let Some(panel) = self.worker_switch.clone() {
            let same = {
                let p = panel.read(cx);
                p.project() == self.project_handle.key() && p.target().workspace() == target.workspace()
            };
            if same {
                panel.update(cx, |p, cx| p.set_target(target, window, cx));
                return;
            }
        }
        let handle = self.project_handle.clone();
        let panel = cx.new(|cx| SwitchPanel::for_target(handle, target, window, cx));
        let sub = cx.subscribe_in(&panel, window, |this, _, event: &SwitchEvent, _window, cx| {
            if let SwitchEvent::Switched(line) = event {
                this.flash(line.clone(), cx);
            }
            cx.notify();
        });
        self._view_subscriptions.push(sub);
        self.worker_switch = Some(panel);
    }

    /// The palette's Switch Provider · <workspace> (<Agent>) and View ▸
    /// Switch Provider…: the panel of the worker session `workspace` shows,
    /// as its header opens it. Listed only while that session shows; if the
    /// main area moved on since, it says so rather than switch another. It
    /// waits while a dialog is up.
    pub(crate) fn open_worker_session_switch(&mut self, workspace: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open() {
            return;
        }
        if self.overlay.is_some() {
            self.close_overlay(window, cx);
        }
        self.sync_worker_switch(window, cx);
        match self.worker_switch_shown(cx).filter(|p| p.read(cx).target().workspace() == Some(workspace)) {
            Some(panel) => panel.update(cx, |p, cx| p.open(window, cx)),
            None => self.flash(format!("{workspace}'s session isn't shown"), cx),
        }
        cx.notify();
    }

    /// The `switch_provider` key (Alt+S by default): the Switch panel of the
    /// session the main area shows, a worker's or the orchestrator's, as its
    /// header opens it. Whether one showed.
    fn open_shown_session_switch(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.chooser || self.modal_open() {
            return false;
        }
        let shown = self.shown_switch_now(cx);
        if let Some(worker) = shown.worker {
            self.open_worker_session_switch(&worker.workspace, window, cx);
            return true;
        }
        if shown.orchestrator {
            self.open_orchestrator_switch(window, cx);
            return true;
        }
        false
    }

    /// The shown worker session's switch panel (tests).
    #[cfg(test)]
    pub(crate) fn worker_switch(&self) -> Option<Entity<SwitchPanel>> {
        self.worker_switch.clone()
    }

    /// The Orchestrator view's switch panel (tests, `--visual-figma`).
    #[cfg(any(test, feature = "visual-check"))]
    pub(crate) fn orchestrator_switch(&self) -> Option<Entity<SwitchPanel>> {
        self.orch_switch.clone()
    }

    /// Hand the chat the supervisor's orchestrator failure, which its
    /// placeholder names while the orchestrator is down.
    fn update_chat_supervisor_status(&mut self, cx: &mut Context<Self>) {
        if let Some(chat) = self.chat.clone() {
            let status = self.model.orchestrator_status.clone();
            chat.update(cx, |chat, cx| chat.set_supervisor_status(status, cx));
        }
    }

    /// The Workspace view for the window's project, created on first use.
    fn ensure_workspace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<WorkspaceView> {
        if let Some(ws) = &self.workspace {
            return ws.clone();
        }
        let project = self.project.clone();
        let handle = window.window_handle();
        let sink = self._feed.as_ref().map(|f| f.session_sink());
        let chord = self.palette_chord.clone();
        let deps = WorkspaceDeps::live(&self.project_handle);
        #[cfg(any(test, feature = "visual-check"))]
        let deps = self.workspace_deps.clone().unwrap_or(deps);
        let ws = cx.new(|cx| {
            let mut ws = WorkspaceView::new(&project, handle, deps, sink, cx);
            ws.set_palette_chord(&chord, cx);
            ws
        });
        let sub = cx.subscribe_in(&ws, window, |this, _, ev: &WorkspaceEvent, window, cx| match ev {
            WorkspaceEvent::Focused => {
                this.client.focus_main();
                cx.notify();
            }
            WorkspaceEvent::Back => this.leave_workspace(window, cx),
            WorkspaceEvent::OpenTask(id) => this.open_task_over(id, window, cx),
            WorkspaceEvent::OpenShell => this.open_workspace_shell(window, cx),
            WorkspaceEvent::Toast(toast) => this.show_toast(toast.clone(), cx),
            WorkspaceEvent::ToggleSidebar => this.toggle_sidebar(cx),
        });
        self._view_subscriptions.push(sub);
        self.workspace = Some(ws.clone());
        ws
    }

    /// Put `toast` up over the main area, replacing the one showing, and
    /// take it down once its lifetime is over (a newer toast keeps its own
    /// timer). `None` takes the one showing down now.
    fn show_toast(&mut self, toast: Option<shelbi_app::toast::Toast>, cx: &mut Context<Self>) {
        let Some(toast) = toast else {
            if self.toast.dismiss() {
                cx.notify();
            }
            return;
        };
        let lifetime = toast.lifetime;
        let generation = self.toast.show(toast, cx.background_executor().now());
        cx.notify();
        let timer = cx.background_executor().timer(lifetime);
        cx.spawn(async move |this, cx| {
            timer.await;
            this.update(cx, |this, cx| {
                if this.toast.dismiss_generation(generation) {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The Review view for the window's project, created on first use.
    fn ensure_review(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<ReviewView> {
        if let Some(review) = &self.review {
            return review.clone();
        }
        let project = self.project.clone();
        let handle = window.window_handle();
        let sink = self._feed.as_ref().map(|f| f.session_sink());
        let deps = ReviewDeps {
            ops: self.review_ops(),
            ..ReviewDeps::live(&self.project_handle)
        };
        #[cfg(any(test, feature = "visual-check"))]
        let deps = self.review_deps.take().unwrap_or(deps);
        let review = cx.new(|cx| ReviewView::new(&project, handle, deps, sink, cx));
        let sub = cx.subscribe_in(&review, window, |this, _, ev: &ReviewEvent, window, cx| match ev {
            ReviewEvent::Focused => {
                this.client.focus_main();
                cx.notify();
            }
            // Approve, or Reject (which asks for the reason): the registry's
            // commands, through the same gates as the palette's.
            ReviewEvent::Command(kind) => this.run(kind.clone(), window, cx),
            ReviewEvent::RejectWith { id, reason } => {
                if !this.refuse_second_decision(id, cx) {
                    let wrap = crate::views::overlay::review_reject::wrap(cx);
                    let mut overlay = ActiveOverlay::reject_reason(id.clone(), Some(wrap));
                    overlay.fill_reject_reason(id, reason);
                    this.open_overlay(overlay, window, cx);
                }
            }
            ReviewEvent::Back | ReviewEvent::Closed => this.leave_review(window, cx),
            ReviewEvent::OpenTask(id) => this.open_task_over(id, window, cx),
            ReviewEvent::Toast(toast) => this.show_toast(toast.clone(), cx),
            ReviewEvent::ToggleSidebar => this.toggle_sidebar(cx),
            ReviewEvent::OpenSearch => this.open_palette(window, cx),
        });
        self._view_subscriptions.push(sub);
        self.review = Some(review.clone());
        review
    }

    /// The sidebar's row for review task `task`.
    fn review_row(&self, task: &str) -> Option<shelbi_app::view::ReviewRow> {
        self.model.reviews.iter().find(|r| r.task_id == task).cloned()
    }

    /// The review the main area shows, when it shows one.
    fn shown_review(&self, cx: &App) -> Option<String> {
        if !matches!(self.route, Route::Review) {
            return None;
        }
        let review = self.review.as_ref()?.read(cx);
        review.is_shown().then(|| review.task_id().map(str::to_string)).flatten()
    }

    /// The result issue whose card the main area shows.
    fn shown_result(&self, cx: &App) -> Option<String> {
        if !matches!(self.route, Route::Result) {
            return None;
        }
        Some(self.result_review.as_ref()?.read(cx).task_id().to_string())
    }

    /// Open a result issue's review: its card in the main area, with no
    /// review workspace, the sidebar staying where it is. A decision already
    /// running on it holds the card's buttons; one refused shows on its
    /// status line.
    fn open_result(&mut self, info: shelbi_app::review::result::ResultInfo, window: &mut Window, cx: &mut Context<Self>) {
        self.quiet_review = None;
        self.status = None;
        self.banner = None;
        let task = info.task_id.clone();
        let card = match self.result_review.clone() {
            Some(card) => {
                card.update(cx, |c, cx| c.show(info, cx));
                card
            }
            None => {
                let card = cx.new(|cx| ResultReviewView::new(info, cx));
                let sub = cx.subscribe_in(&card, window, |this, _, ev: &ResultEvent, window, cx| {
                    this.on_result_event(ev.clone(), window, cx)
                });
                self._view_subscriptions.push(sub);
                self.result_review = Some(card.clone());
                card
            }
        };
        let running = self.decisions.running(&task).is_some();
        let failure = self.decisions.take_failure(&task);
        card.update(cx, |c, cx| c.set_decision(running, failure, cx));
        self.issue_shown = Some(task);
        self.set_route(Route::Result);
        self.client.focus_main();
        self.sync_chat(window, cx);
        self.arrive(window, cx);
        self.focus_main_view(window, cx);
        cx.notify();
    }

    /// What the result card asked for.
    fn on_result_event(&mut self, ev: ResultEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            ResultEvent::Back => self.leave_result(window, cx),
            // Accept, or Send Back (which asks for the reason): the
            // registry's commands, through the same gates as the palette's.
            ResultEvent::Command(kind) => self.run(kind, window, cx),
            ResultEvent::OpenWorkspace(name) => self.perform(HostCall::ShowView(View::Session(name)), window, cx),
            // Off the UI thread; a remote window's folder is on its machine,
            // which the opener says.
            ResultEvent::OpenFolder(path) => {
                let ops = self.review_ops();
                let work = cx.background_executor().spawn(async move { ops.reveal(&path) });
                cx.spawn(async move |this, cx| {
                    if let Err(why) = work.await {
                        this.update(cx, |this, cx| {
                            let why = format!("Couldn't open the folder: {why}");
                            this.show_toast(Some(shelbi_app::toast::Toast::error(why)), cx);
                        })
                        .ok();
                    }
                })
                .detach();
            }
            ResultEvent::OpenUrl(url) => cx.open_url(&url),
            ResultEvent::OpenDoc(path) => self.open_doc(path, window, cx),
            ResultEvent::Copy(text) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                self.show_toast(Some(shelbi_app::toast::Toast::info("Copied.")), cx);
            }
            ResultEvent::OpenTask(id) => self.open_task_over(&id, window, cx),
        }
    }

    /// Leave the result card for the view it was opened over (the client's
    /// view never changed), the keys back on the sidebar.
    fn leave_result(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.route, Route::Result) {
            return;
        }
        if let Some(task) = self.shown_result(cx) {
            self.review_loader.cancel(&task);
        }
        self.set_route(Route::View);
        if self.collapsed {
            self.focus_main_view(window, cx);
        }
        self.keys_after_leaving(window, cx);
        cx.notify();
    }

    /// The board changed under the shown result card: a new round shows;
    /// the issue having left review (decided elsewhere) closes it.
    fn update_result_card(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = self.shown_result(cx) else {
            return;
        };
        let gone = self.review_row(&task).is_none() && !self.model.board_loading && self.model.config_error.is_none();
        if gone {
            if let Some(decision) = self.decisions.landed(&task) {
                self.flash(decision.done(&task), cx);
            } else {
                self.flash(format!("Review {task} closed."), cx);
            }
            self.leave_result(window, cx);
        }
    }

    /// Open the review `info` describes in the main area. The review the
    /// main area already shows (its placeholder, put up the moment it was
    /// asked for) is filled in where it stands: the push it started runs on.
    fn open_review(&mut self, info: ReviewInfo, window: &mut Window, cx: &mut Context<Self>) {
        self.quiet_review = None;
        let row = self.review_row(&info.task_id);
        if self.shown_review(cx).as_deref() == Some(info.task_id.as_str()) {
            let task = info.task_id.clone();
            if let Some(review) = self.review.clone() {
                review.update(cx, |r, cx| r.show(info, row, cx));
            }
            self.sync_review_decision(&task, cx);
            cx.notify();
            return;
        }
        self.status = None;
        self.banner = None;
        let review = self.ensure_review(window, cx);
        let hold = self.push_ahead(Occupant::Review);
        let task = info.task_id.clone();
        self.issue_shown = Some(task.clone());
        self.set_route(Route::Review);
        review.update(cx, |r, cx| {
            r.hold_content(hold, cx);
            r.show(info, row, cx)
        });
        self.sync_review_decision(&task, cx);
        self.client.focus_main();
        self.sync_chat(window, cx);
        self.arrive(window, cx);
        self.focus_main_view(window, cx);
        cx.notify();
    }

    /// Put review `task` up at once, before the load flow has resolved it
    /// (`dt-instant-panel-push`): the panel takes the column with what the
    /// sidebar row knows and placeholders for the rest, so the push starts on
    /// the next frame. The resolve fills it in ([`Self::open_review`]); a
    /// failure, or a slot prompt dismissed, takes it back out
    /// ([`Self::abandon_pending_review`]).
    fn open_review_pending(&mut self, task: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.status = None;
        self.banner = None;
        let row = self.review_row(task);
        let review = self.ensure_review(window, cx);
        let hold = self.push_ahead(Occupant::Review);
        self.issue_shown = Some(task.to_string());
        self.set_route(Route::Review);
        review.update(cx, |r, cx| {
            r.hold_content(hold, cx);
            r.show_pending(task, row, cx)
        });
        self.client.focus_main();
        self.sync_chat(window, cx);
        self.arrive(window, cx);
        self.focus_main_view(window, cx);
        cx.notify();
    }

    /// The review put up before it resolved won't open after all (the load
    /// failed, or the slot prompt was dismissed): the push reverses from
    /// wherever it stands, back to the view it was opened over.
    fn abandon_pending_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pending = matches!(self.route, Route::Review)
            && self.review.as_ref().is_some_and(|r| r.read(cx).is_pending());
        if pending {
            self.leave_review(window, cx);
        }
    }

    /// Whether showing `panel` runs the column's push (it isn't there yet, or
    /// is still on its way): its content then waits for the push to settle.
    fn push_ahead(&self, panel: Occupant) -> bool {
        self.column.target() != panel || self.column_moving
    }

    /// The push has settled: the panel in the column attaches the content
    /// that waited for it.
    fn release_settled(&mut self, cx: &mut Context<Self>) {
        match self.column.target() {
            Occupant::Review => {
                if let Some(review) = self.review.clone().filter(|r| r.read(cx).is_holding()) {
                    review.update(cx, |r, cx| r.release_content(cx));
                }
            }
            Occupant::Workspace => {
                if let Some(ws) = self.workspace.clone().filter(|w| w.read(cx).is_holding()) {
                    ws.update(cx, |w, cx| w.release_content(cx));
                }
            }
            Occupant::Settings | Occupant::Docs => {}
            Occupant::Sidebar => {
                // A chat that waited for the pop: one more frame attaches it.
                let chat_waits = self.chat_wanted() && self.chat.as_ref().is_none_or(|c| !c.read(cx).is_shown());
                if chat_waits {
                    cx.notify();
                }
            }
        }
    }

    /// Leave the review for the view it was opened over: the sidebar comes
    /// back into its column (the push's reverse) and takes the keys again, on
    /// its selected row, as the TUI's back button does. Back leaves the
    /// review loaded; a close or a decision has ended it already. A
    /// collapsed sidebar stays collapsed, so keys go to the main area.
    fn leave_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.route, Route::Review) {
            return;
        }
        // Left before it opened: whatever the load flow still has running for
        // it opens nothing.
        if let Some(task) = self.review.as_ref().and_then(|r| r.read(cx).task_id().map(str::to_string)) {
            self.review_loader.cancel(&task);
        }
        let view = self.review_return_view(cx);
        if !self.tapped_return(&view, window, cx) {
            self.show_again(view, window, cx);
        }
        self.keys_after_leaving(window, cx);
        cx.notify();
    }

    /// The view leaving the review returns to: the one it was opened over,
    /// with a review that has ended going through
    /// [`shelbi_app::review::ended_review_return`]. Back leaves the review
    /// shown and returns as it came.
    fn review_return_view(&self, cx: &App) -> View {
        let view = self.client.view().clone();
        let Some(review) = self.review.as_ref().map(|r| r.read(cx)).filter(|r| !r.is_shown()) else {
            return view;
        };
        let slot = review.info().map(|info| info.slot);
        shelbi_app::review::ended_review_return(view, slot.as_deref(), &self.model.workspaces)
    }

    /// Leave the workspace for the view it was opened over: the sidebar comes
    /// back into its column (the push's reverse) and takes the keys again, on
    /// its selected row, as leaving a review does. Showing the other view
    /// detaches the workspace's panes, as moving off a workspace always has;
    /// the daemon's sessions stay.
    fn leave_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.route, Route::View) || workspace_name(self.client.view()).is_none() {
            return;
        }
        let view = self.workspace_return.take().unwrap_or_else(View::default_for_project);
        if !self.tapped_return(&view, window, cx) {
            self.show_again(view, window, cx);
        }
        self.keys_after_leaving(window, cx);
        cx.notify();
    }

    /// Leave the Documentation for the view it was opened over (its ‹, Esc in the
    /// tree): the sidebar comes back into its column (the push's reverse)
    /// and takes the keys again, as leaving a workspace does.
    fn leave_docs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.route, Route::View) || !matches!(self.client.view(), View::Docs) {
            return;
        }
        let view = self.docs_return.take().unwrap_or_else(View::default_for_project);
        if !self.tapped_return(&view, window, cx) {
            self.show_again(view, window, cx);
        }
        self.keys_after_leaving(window, cx);
        cx.notify();
    }

    /// Show `view` as the one the window goes back to: what had the keyboard
    /// in it has it again.
    fn show_again(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        self.showing_again = true;
        self.perform(HostCall::ShowView(view), window, cx);
        self.showing_again = false;
    }

    /// Where the keyboard lands when a panel or a page is left for the view
    /// under it: the sidebar coming back into its column, on that view's row.
    /// The Documentation has its tree there instead, and takes the keyboard
    /// back where it was.
    fn keys_after_leaving(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.client.view(), View::Docs) {
            self.client.focus_main();
            self.focus_main_view(window, cx);
        } else if !self.collapsed {
            self.client.focus_sidebar();
            self.focus_handle.focus(window, cx);
        }
    }

    /// Under the test tap, leaving a review records the view it returns to
    /// instead of building it (building one reads the project's state) and
    /// only leaves the route. Returns whether it did.
    fn tapped_return(&mut self, view: &View, window: &mut Window, cx: &mut Context<Self>) -> bool {
        #[cfg(any(test, feature = "visual-check"))]
        if let Some(tap) = &self.tap {
            tap.borrow_mut().push(HostCall::ShowView(view.clone()));
            self.set_route(Route::View);
            if workspace_name(self.client.view()).is_some() || matches!(self.client.view(), View::Docs) {
                // Leaving a workspace (or the Documentation): the main area (and so
                // the column) moves off it, though the view itself is only
                // recorded.
                self.client.set_view(view.clone());
            }
            self.sync_chat(window, cx);
            return true;
        }
        let _ = (view, window, cx);
        false
    }

    /// Point the leading column at what the route wants (the review panel
    /// while a review is open, the workspace panel while a workspace working
    /// a task is shown, else the sidebar), starting the push when that
    /// changes: a slide, or a crossfade under Reduce Motion.
    fn sync_column(&mut self, now: Instant, cx: &App) {
        let workspace_shown = matches!(self.route, Route::View)
            && workspace_name(self.client.view()).is_some()
            && self.workspace.as_ref().is_some_and(|w| w.read(cx).has_panel());
        let docs_shown =
            matches!(self.route, Route::View) && matches!(self.client.view(), View::Docs) && self.docs.is_some();
        let want = if matches!(self.route, Route::Settings(_)) {
            Occupant::Settings
        } else if matches!(self.route, Route::Review) && self.review.is_some() {
            Occupant::Review
        } else if docs_shown {
            Occupant::Docs
        } else if workspace_shown {
            Occupant::Workspace
        } else {
            Occupant::Sidebar
        };
        if want != self.column.target() {
            let motion = if (self.reduce_motion)() { Motion::Fade } else { Motion::Slide };
            self.column.show(want, motion, now);
            if self.chooser {
                // No app sidebar shows for it to push.
                self.column.finish();
            }
        }
    }

    /// Whether a panel (the review's or the workspace's) stands in the
    /// sidebar's column (or is on its way in).
    fn panel_in_column(&self) -> bool {
        self.column.target() != Occupant::Sidebar
    }

    /// Hand the review its refreshed sidebar row (the live server state), and
    /// drop a review whose task has left the review column: its close event
    /// may have been missed while the daemon was unreachable (the TUI's
    /// close-reconcile, `rt-tui-review`).
    fn update_review_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(review) = self.review.clone() else {
            return;
        };
        let Some(task) = review.read(cx).task_id().map(str::to_string) else {
            return;
        };
        let row = self.review_row(&task);
        let gone = row.is_none() && !self.model.board_loading && self.model.config_error.is_none();
        review.update(cx, |r, cx| r.update_row(row, cx));
        if gone && self.shown_review(cx).as_deref() == Some(task.as_str()) {
            self.review_left(&task, window, cx);
        }
    }

    /// The shown review's task has left the review column. A decision running
    /// on it (the review was opened again while it ran) has landed, whether or
    /// not the daemon's reply is in yet; otherwise the task left elsewhere.
    fn review_left(&mut self, task: &str, window: &mut Window, cx: &mut Context<Self>) {
        match self.decisions.landed(task) {
            Some(decision) => self.land_decision(task, decision, window, cx),
            None => self.review_ended(task, window, cx),
        }
    }

    /// Decision `decision` on review `task` went through: end the review and,
    /// if the main area shows it (opened again while the decision ran), return
    /// to the view it was opened over. [`ReviewDecisions::landed`] has made
    /// sure this runs once: the reply can follow the board in saying so.
    fn land_decision(&mut self, task: &str, decision: Decision, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.shown_review(cx).as_deref() == Some(task);
        match self.review.clone().filter(|r| r.read(cx).task_id() == Some(task)) {
            Some(review) => review.update(cx, |r, cx| r.finish(cx)),
            // The view has moved on to another review meanwhile.
            None => close_review_sessions(self.review_ops(), self.project.clone(), task.to_string(), cx),
        }
        self.flash(decision.done(task), cx);
        if shown {
            self.leave_review(window, cx);
        }
    }

    /// The daemon refused decision `decision` on review `task`: its panel says
    /// so if it's open again, otherwise a notice does, offering to reopen it.
    fn decision_refused(&mut self, task: &str, decision: Decision, error: &str, cx: &mut Context<Self>) {
        let recorded = self.decisions.failed(task, error).is_some();
        if !recorded {
            // Not this project's any more, or the board had it landing.
            self.status = None;
            self.banner = Some(decision.failed_on(task, error).into());
        }
        if self.shown_review(cx).as_deref() == Some(task) {
            self.sync_review_decision(task, cx);
        } else if let Some(review) = self.review.clone().filter(|r| r.read(cx).task_id() == Some(task)) {
            review.update(cx, |r, cx| r.set_merging(false, cx));
        }
    }

    /// Bring the panel of open review `task` in line with its decision: the
    /// merge gate while one runs, and the failure one left, which moves from
    /// the notice to the panel's status line.
    fn sync_review_decision(&mut self, task: &str, cx: &mut Context<Self>) {
        let merging = self.decisions.running(task).is_some();
        let failure = self.decisions.take_failure(task);
        if let Some(review) = self.review.clone().filter(|r| r.read(cx).task_id() == Some(task)) {
            review.update(cx, |r, cx| {
                r.set_merging(merging, cx);
                if failure.is_some() {
                    r.set_status(failure, cx);
                }
            });
        }
    }

    /// Whether a decision is already running on review `task`, in which case
    /// it takes no other: say so.
    fn refuse_second_decision(&mut self, task: &str, cx: &mut Context<Self>) -> bool {
        let running = self.decisions.running(task).is_some();
        if running {
            self.flash(format!("{task} already has a decision running."), cx);
        }
        running
    }

    /// The shown review's task left review elsewhere (merged on GitHub, moved
    /// by another client): stop showing it.
    fn review_ended(&mut self, task: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(review) = self.review.clone() {
            review.update(cx, |r, cx| r.hide(cx));
        }
        self.flash(format!("Review {task} closed."), cx);
        self.leave_review(window, cx);
    }

    /// A layout event from the daemon: a slot this client loaded is serving
    /// (open it), or the shown review's slot was freed (close it).
    fn apply_layout(&mut self, event: shelbi_state::LayoutEvent, window: &mut Window, cx: &mut Context<Self>) {
        use shelbi_state::LayoutEvent;
        match event {
            LayoutEvent::ReviewOpened { task, .. } => {
                let step = self.review_loader.review_opened(&task);
                self.run_load_step(step, window, cx);
            }
            LayoutEvent::ReviewClosed { task, .. } => {
                if self.shown_review(cx).as_deref() == Some(task.as_str()) {
                    self.review_left(&task, window, cx);
                }
            }
            // The content pane reconnects on its own; the chat likewise.
            LayoutEvent::ReviewAgentRecovered { .. } | LayoutEvent::OrchestratorRestarted => {}
        }
    }

    /// The sidebar's row for workspace `name`.
    fn workspace_row(&self, name: &str) -> Option<shelbi_app::view::WorkspaceRow> {
        self.model.workspaces.iter().find(|w| w.name == name).cloned()
    }

    /// Hand the shown workspace its refreshed sidebar row (its live state, and
    /// the change that re-attaches an idle one).
    fn update_workspace_row(&mut self, cx: &mut Context<Self>) {
        let Some(ws) = self.workspace.clone() else {
            return;
        };
        let Some(name) = ws.read(cx).workspace().map(str::to_string) else {
            return;
        };
        let row = self.workspace_row(&name);
        ws.update(cx, |ws, cx| ws.update_row(row, cx));
    }

    /// Whether the main area should show the chat right now.
    fn chat_wanted(&self) -> bool {
        matches!(self.boot, Boot::Ready(_))
            && !self.chooser
            // A switch builds (and attaches) it after its first frame.
            && self.switch_hold.is_none()
            && matches!(self.route, Route::View)
            && is_chat(self.client.view())
            && self.onboarding.is_none()
    }

    /// The onboarding for the window's project, built on first use.
    fn ensure_onboarding(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<OnboardingView> {
        if let Some(view) = &self.onboarding {
            return view.clone();
        }
        let project = self.project.clone();
        let view = cx.new(|cx| OnboardingView::new(&project, window, cx));
        let sub = cx.subscribe_in(&view, window, |this, _, ev: &OnboardingEvent, window, cx| match ev {
            // Saved and marked: bring the orchestrator up through the usual
            // open (it launches now) and show its chat.
            OnboardingEvent::Launched => {
                this.onboarding = None;
                this.onboarding_wanted = false;
                this.open_project(cx);
                this.sync_chat(window, cx);
                this.focus_main_view(window, cx);
                cx.notify();
            }
        });
        self._view_subscriptions.push(sub);
        self.onboarding = Some(view.clone());
        // It takes the chat's place, keyboard included.
        if self.client.focus() == Focus::Main && is_chat(self.client.view()) && matches!(self.route, Route::View) {
            window.focus(&gpui::Focusable::focus_handle(view.read(cx), cx), cx);
        }
        view
    }

    /// Attach the chat when the main area shows it and detach it when it
    /// doesn't. Idempotent: it never re-shows a chat that is already shown,
    /// so a failed or given-up chat waits for the user to re-select it.
    fn sync_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The onboarding stands in for the chat until its Launch
        // Orchestrator: no chat attaches meanwhile.
        if self.onboarding_wanted && self.onboarding.is_none() {
            self.ensure_onboarding(window, cx);
        }
        let wanted = self.chat_wanted();
        if wanted {
            let chat = self.ensure_chat(window, cx);
            // Coming back from a panel: the chat attaches once the column's
            // pop has settled (the shell's next frame re-syncs it), not in
            // its frames.
            if !chat.read(cx).is_shown() && !self.push_ahead(Occupant::Sidebar) {
                chat.update(cx, |chat, cx| chat.show(cx));
                if self.client.focus() == Focus::Main {
                    let target = chat.read(cx).focus_target(cx);
                    window.focus(&target, cx);
                }
            }
        } else if let Some(chat) = &self.chat {
            if chat.read(cx).is_shown() {
                chat.update(cx, |chat, cx| chat.hide(cx));
            }
        }
        // The Workspace view is shown by `ShowView` (it needs the row); here
        // it is only ever hidden, when the main area moves on.
        let workspace_wanted = matches!(self.boot, Boot::Ready(_))
            && matches!(self.route, Route::View)
            && workspace_name(self.client.view()).is_some();
        if !workspace_wanted {
            if let Some(ws) = &self.workspace {
                if ws.read(cx).is_shown() {
                    ws.update(cx, |ws, cx| ws.hide(cx));
                }
            }
        }
        // The board's pane attaches its session only while it is on screen.
        self.sync_issues_shown(cx);
        // The Review view is shown by `open_review`; likewise only hidden
        // here. Hiding detaches its content; the daemon's sessions stay.
        if !matches!(self.route, Route::Review) {
            if let Some(review) = &self.review {
                if review.read(cx).is_shown() {
                    review.update(cx, |r, cx| r.hide(cx));
                }
            }
        }
    }

    /// Whether a main-area terminal (the chat's, or the Workspace view's
    /// agent or shell) holds keyboard focus.
    fn chat_focused(&self, window: &Window, cx: &App) -> bool {
        self.chat
            .as_ref()
            .is_some_and(|chat| chat.read(cx).contains_focus(window, cx))
            || self
                .workspace
                .as_ref()
                .is_some_and(|ws| ws.read(cx).is_shown() && ws.read(cx).contains_focus(window, cx))
            || self
                .review
                .as_ref()
                .is_some_and(|r| r.read(cx).is_shown() && r.read(cx).contains_focus(window, cx))
            || self
                .issues
                .as_ref()
                .is_some_and(|v| v.read(cx).session_focused(window, cx))
            || self.shown_panes().is_some_and(|set| set.terminal_focused(window, cx))
    }

    /// Start the Activity feed's reader for the window's project, so its
    /// first read is done before the feed is first shown.
    fn prefetch_activity(&mut self) {
        if self.prefetch_activity && !self.chooser && self.activity.is_none() {
            self.activity_reader = Some(ActivityReader::spawn(self.project_handle.source.clone()));
        }
    }

    /// Start the Activity reader as a live window does on open
    /// (`--bench-activity`).
    #[cfg(feature = "visual-check")]
    pub fn bench_prefetch_activity(&mut self) {
        self.prefetch_activity = true;
        self.prefetch_activity();
    }

    /// The Activity feed for the window's project, created on first use.
    /// A task row opens the task's detail on the board; a workspace row's
    /// `FocusWorkspace` goes through [`Self::run`] like the sidebar's.
    fn ensure_activity(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ActivityView> {
        if let Some(activity) = &self.activity {
            return activity.clone();
        }
        let project = self.project_handle.clone();
        let activity = match self.activity_reader.take() {
            Some(reader) => cx.new(|cx| ActivityView::with_reader(&project, reader, cx)),
            None => cx.new(|cx| ActivityView::new(&project, cx)),
        };
        let sub = cx.subscribe_in(&activity, window, |this, _, ev: &ActivityEvent, window, cx| {
            match ev {
                ActivityEvent::OpenTask(id) => this.open_task(id, window, cx),
                ActivityEvent::Command(kind) => this.run(kind.clone(), window, cx),
            }
        });
        self._view_subscriptions.push(sub);
        self.activity = Some(activity.clone());
        activity
    }

    /// The Machines view for the window's project, created on first use.
    fn ensure_machines(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<MachinesView> {
        if let Some(machines) = &self.machines {
            return machines.clone();
        }
        let project = self.project_handle.clone();
        let machines = cx.new(|cx| MachinesView::new(&project, cx));
        let sub = cx.subscribe_in(&machines, window, |this, _, ev: &MachinesEvent, window, cx| {
            let MachinesEvent::Command(kind) = ev;
            this.run(kind.clone(), window, cx);
        });
        self._view_subscriptions.push(sub);
        self.machines = Some(machines.clone());
        machines
    }

    /// The Jobs and Reminders screen for the window's project, created on
    /// first use, showing `segment`. It only reads (and cancels through the
    /// window's source); its sheets share the task pane's width, and a click
    /// on its control shows the other segment's view.
    fn ensure_jobs_reminders(
        &mut self,
        segment: Segment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<JobsRemindersView> {
        if let Some(screen) = &self.jobs_reminders {
            screen.update(cx, |v, cx| v.set_segment(segment, cx));
            return screen.clone();
        }
        let project = self.project_handle.clone();
        let screen = cx.new(|cx| JobsRemindersView::new(&project, segment, cx));
        let pane_width = self.window_state.task_pane_width;
        screen.update(cx, |v, cx| v.set_pane_width(pane_width, cx));
        let sub = cx.subscribe_in(&screen, window, |this, _, ev: &JobsRemindersEvent, window, cx| match ev {
            JobsRemindersEvent::PaneWidth(width) => this.pane_width_chosen(*width, cx),
            // As the palette's entry would: the window's view moves too.
            JobsRemindersEvent::Selected(view) => this.run(CommandKind::ShowView(view.clone()), window, cx),
        });
        self._view_subscriptions.push(sub);
        self.jobs_reminders = Some(screen.clone());
        screen
    }

    /// A drag of a floating pane's edge (the task pane, a job's panel, a
    /// reminder's sheet) ended on `width`: the window keeps it, like the sidebar's,
    /// and every pane it shows takes it.
    fn pane_width_chosen(&mut self, width: f32, cx: &mut Context<Self>) {
        self.window_state.task_pane_width = width;
        if let Some(issues) = &self.issues {
            issues.update(cx, |v, cx| v.set_pane_width(width, cx));
        }
        if let Some(jobs_reminders) = &self.jobs_reminders {
            jobs_reminders.update(cx, |v, cx| v.set_pane_width(width, cx));
        }
        self.set_job_panel_width(width, cx);
        self.schedule_save(cx);
    }

    /// The Changelog page for the window's project, created on first use.
    /// An issue chip opens the issue's detail on the board.
    fn ensure_changelog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ChangelogView> {
        if let Some(changelog) = &self.changelog {
            return changelog.clone();
        }
        let project = self.project_handle.clone();
        let (clock, reduce_motion) = (self.clock.clone(), self.reduce_motion.clone());
        let changelog = cx.new(|cx| {
            let mut changelog = ChangelogView::new(&project, cx);
            // Its strip eases on the window's clock, as the sidebar's.
            changelog.set_motion(clock, reduce_motion);
            changelog
        });
        let sub = cx.subscribe_in(&changelog, window, |this, _, ev: &ChangelogEvent, window, cx| match ev {
            ChangelogEvent::OpenIssue(id) => this.open_task(id, window, cx),
            ChangelogEvent::OpenImage(image) => this.open_lightbox(image.clone(), window, cx),
            ChangelogEvent::ImageMenu { source, at } => this.show_image_menu(source.clone(), *at, cx),
            ChangelogEvent::PrintFile { name, source } => {
                let from = app_print::PrintFrom::File { name: name.clone(), source: source.clone() };
                this.print(from, window, cx)
            }
        });
        self._view_subscriptions.push(sub);
        self.changelog = Some(changelog.clone());
        changelog
    }

    /// The Documentation, built the first time it is shown, where the project's was
    /// left (its open folders and document).
    fn ensure_docs(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<DocsView> {
        if let Some(docs) = &self.docs {
            return docs.clone();
        }
        let project = self.project_handle.clone();
        let DocsLeft { expanded, document, keys, column_keys } = std::mem::take(&mut self.docs_saved);
        let (clock, reduce_motion) = (self.clock.clone(), self.reduce_motion.clone());
        let docs = cx.new(|cx| {
            let mut docs = DocsView::new(&project, expanded, document, window, cx);
            // Its chip and folds run on the window's clock, as the sidebar's.
            docs.set_motion(clock, reduce_motion);
            docs.set_keys(keys, column_keys);
            docs
        });
        let sub = cx.subscribe_in(&docs, window, |this, _, ev: &DocsEvent, window, cx| match ev {
            DocsEvent::Back => this.leave_docs(window, cx),
            DocsEvent::Collapse => this.toggle_sidebar(cx),
            DocsEvent::Remember => this.remember_view_state(cx),
            DocsEvent::ToContent => {
                this.focus_main_pane();
                this.client.focus_main();
                this.docs_column_over = None;
                cx.notify();
            }
            DocsEvent::Print => this.print(app_print::PrintFrom::Docs, window, cx),
        });
        self._view_subscriptions.push(sub);
        self.docs = Some(docs.clone());
        docs
    }

    /// Show the Changelog with entry `id` in view (the palette's Changelog
    /// result).
    fn open_changelog_entry(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.run(CommandKind::ShowView(View::Changelog), window, cx);
        let changelog = self.ensure_changelog(window, cx);
        changelog.update(cx, |v, cx| v.reveal(&id, window, cx));
    }

    /// Show the Documentation with document `path` open (its row selected, its
    /// folders opened): the palette's docs result, a `docs:` link.
    fn open_doc(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let docs = self.ensure_docs(window, cx);
        let renaming = self.renaming();
        docs.update(cx, |w, cx| {
            w.open_at(&path, window, cx);
            // The keyboard goes to its row, not to Search: it's found.
            if !renaming {
                w.focus_tree(window, cx);
            }
        });
        self.show_again(View::Docs, window, cx);
    }

    /// Show task `id`'s detail: route to the board and open it there.
    fn open_task(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.run(CommandKind::ShowView(View::Issues), window, cx);
        let issues = self.ensure_issues(window, cx);
        issues.update(cx, |v, cx| v.open_task(id, cx));
    }

    /// Show task `id`'s detail over the main area, which stays as it is
    /// under it (the Review and Workspace panels' More). Closing it hands
    /// the keys back to the main area ([`Self::sync_detail_over`]).
    fn open_task_over(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.shown(cx);
        if matches!(shown, Shown::Settings | Shown::View(View::Issues)) {
            return self.open_task(id, window, cx);
        }
        let issues = self.ensure_issues(window, cx);
        issues.update(cx, |v, cx| v.open_task_over(id, cx));
        // One floating pane at a time.
        self.drop_job_panel(cx);
        self.detail_over = Some(shown);
        cx.notify();
    }

    /// The board changed while its detail is up over the main area: the
    /// panel under it shows the task's title and description as the board
    /// reads them (an edit made in the detail), and once the detail closes
    /// the keys go back to what the main area shows.
    fn sync_detail_over(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.detail_over.is_none() {
            return;
        }
        let Some(issues) = self.issues.clone() else {
            self.detail_over = None;
            return;
        };
        let text = issues.update(cx, |v, _| v.detail_text());
        if let Some((task, title, body)) = text {
            if let Some(review) = self.review.clone().filter(|_| matches!(self.route, Route::Review)) {
                review.update(cx, |r, cx| r.refresh_task_text(&task, &title, &body, cx));
            } else if let Some(ws) = self.workspace.clone() {
                ws.update(cx, |w, cx| w.refresh_task_text(&task, &title, &body, cx));
            }
        }
        if issues.read(cx).overlay_open() {
            return;
        }
        self.detail_over = None;
        issues.update(cx, |v, cx| v.land(false, cx));
        self.focus_main_view(window, cx);
        cx.notify();
    }

    /// The main area moved on from what the detail opened over (a sidebar
    /// row, a command): the detail goes with it, or onto the board when the
    /// board is what shows now.
    fn settle_detail_over(&mut self, cx: &mut Context<Self>) {
        let Some(over) = self.detail_over.clone() else {
            return;
        };
        let shown = self.shown(cx);
        if shown == over {
            return;
        }
        self.detail_over = None;
        if let Some(issues) = self.issues.clone() {
            let onto_board = shown == Shown::View(View::Issues);
            issues.update(cx, |v, cx| v.land(!onto_board, cx));
        }
    }

    /// Hand keyboard focus to what the main area shows: a native view, the
    /// chat or the Workspace view takes it (their own keys), anything else
    /// leaves it on the window.
    ///
    /// In a split tab it is the focused pane's: a session pane's terminal,
    /// or the main pane's view as above.
    fn focus_main_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A name's field keeps the keyboard while a view lands behind it (a
        // double click on an unselected tab switches to it first).
        if self.renaming() {
            return;
        }
        if let Some(target) = self.focused_pane_target(cx) {
            match self.docs.clone().filter(|_| self.docs_column_kept()) {
                Some(docs) => docs.update(cx, |w, cx| w.take_keys(window, cx)),
                None => window.focus(&target, cx),
            }
            return;
        }
        if matches!(self.route, Route::Review) {
            match &self.review {
                Some(review) => {
                    let target = review.read(cx).focus_target(cx);
                    window.focus(&target, cx);
                }
                None => self.focus_handle.focus(window, cx),
            }
            return;
        }
        if matches!(self.route, Route::Result) {
            match &self.result_review {
                Some(card) => window.focus(&gpui::Focusable::focus_handle(card.read(cx), cx), cx),
                None => self.focus_handle.focus(window, cx),
            }
            return;
        }
        if matches!(self.route, Route::Settings(_)) {
            self.focus_settings_side(window, cx);
            return;
        }
        if !matches!(self.route, Route::View) {
            self.focus_handle.focus(window, cx);
            return;
        }
        match self.client.view() {
            View::Issues if self.issues.is_some() => {
                if let Some(issues) = &self.issues {
                    issues.update(cx, |v, _| v.request_focus());
                }
            }
            View::Activity if self.activity.is_some() => {
                if let Some(activity) = &self.activity {
                    activity.update(cx, |v, _| v.request_focus());
                }
            }
            View::Machines if self.machines.is_some() => {
                if let Some(machines) = &self.machines {
                    machines.update(cx, |v, _| v.request_focus());
                }
            }
            View::Jobs | View::Reminders if self.jobs_reminders.is_some() => {
                if let Some(jobs_reminders) = &self.jobs_reminders {
                    jobs_reminders.update(cx, |v, cx| v.request_focus(cx));
                }
            }
            View::Changelog if self.changelog.is_some() => {
                if let Some(changelog) = &self.changelog {
                    changelog.update(cx, |v, _| v.request_focus());
                }
            }
            // Whichever part had them: its Search, tree or document.
            View::Docs if self.docs.is_some() => {
                if let Some(docs) = self.docs.clone() {
                    docs.update(cx, |w, cx| w.take_keys(window, cx));
                }
            }
            view if is_chat(view) && self.onboarding.is_some() => {
                if let Some(onboarding) = &self.onboarding {
                    window.focus(&gpui::Focusable::focus_handle(onboarding.read(cx), cx), cx);
                }
            }
            view if is_chat(view) && self.chat.is_some() => {
                if let Some(chat) = &self.chat {
                    let target = chat.read(cx).focus_target(cx);
                    window.focus(&target, cx);
                }
            }
            view if workspace_name(view).is_some() && self.workspace.is_some() => {
                if let Some(ws) = &self.workspace {
                    let target = ws.read(cx).focus_target(cx);
                    window.focus(&target, cx);
                }
            }
            _ => self.focus_handle.focus(window, cx),
        }
    }

    // --- project tabs --------------------------------------------------------

    /// The open set the tabs follow: this machine's, from the catalog,
    /// `None` before it has been read. Another machine's tabs aren't in it
    /// and never go by it (its host's listing doesn't say which projects are
    /// open there).
    fn open_set(&self, cx: &App) -> Option<Vec<String>> {
        cx.try_global::<Catalog>().and_then(|c| c.open_projects())
    }

    /// Bring the tabs in line with the open set ([`ProjectTabs::reconcile`]).
    ///
    /// Not while the app quits, as every project closes under it. And with
    /// nothing open at all no tab goes: that is Shelbi quit from elsewhere
    /// (`shelbi quit --all`, the TUI), which the next launch brings back too.
    fn sync_tabs(&mut self, cx: &mut Context<Self>) {
        if launch_host::settled(cx) {
            return;
        }
        let open = self.open_set(cx).filter(|open| !open.is_empty());
        let current = if self.on_pending_tab() {
            self.pending.as_ref().map(tab_id)
        } else {
            (!self.chooser).then(|| self.shown_id())
        };
        // The other windows' tabs on this machine: a project one of them has
        // a tab for (one torn off into its own window, or a project opened
        // there) gets none here. That counts a window away on another
        // machine, whose set here waits (`ms-machine-scope`): a tab added
        // here would be a second one when it comes back.
        let me = self.handle.map(|h| h.window_id());
        let elsewhere = tabbed_on(&self.machine, me, cx);
        let held: Vec<String> = self.held_tabs.iter().cloned().collect();
        if self.tabs.reconcile_holding(open.as_deref(), current.as_deref(), &held, &elsewhere) {
            self.tabs_changed(cx);
        }
    }

    /// The tabs changed: save their order with the window's state, and let
    /// a host go once none of them is on it.
    fn tabs_changed(&mut self, cx: &mut Context<Self>) {
        // A window shows one machine's tabs (`ms-window-machine`).
        debug_assert!(
            self.tabs.machine() == &self.machine && self.tabs.is_one_machine(),
            "a window on {:?} shows a tab of another machine: {:?}",
            self.machine,
            self.tabs.order()
        );
        self.window_state.tabs = self.tabs.keys();
        self.window_state.machine = self.machine.host().map(str::to_string);
        self.window_state.away = machine_tabs::to_saved(&self.away);
        // The shell tabs' places moved with them.
        self.keep_shell_tabs();
        self.forget_idle_hosts(cx);
        if self.hovered_tab.as_ref().is_some_and(|h| !self.tabs.contains(h)) {
            self.hovered_tab = None;
        }
        let tabs = &self.tabs;
        self.closing_tabs.retain(|id| tabs.contains(id));
        self.forget_closed_projects();
        self.schedule_save(cx);
        cx.notify();
    }

    /// Re-read the catalog off the UI thread, then bring the tabs in line
    /// and repaint. Nothing in a test window.
    fn refresh_catalog(&mut self, cx: &mut Context<Self>) {
        if self.offline() {
            return;
        }
        let Some(catalog) = cx.try_global::<Catalog>().cloned() else {
            return;
        };
        let (tx, rx) = futures::channel::oneshot::channel();
        catalog.refresh(move || {
            let _ = tx.send(());
        });
        cx.spawn(async move |this, cx| {
            if rx.await.is_ok() {
                this.update(cx, |this, cx| {
                    this.sync_tabs(cx);
                    cx.notify();
                    // The catalog is the app's: every other window follows it too.
                    cx.defer(sync_every_windows_tabs);
                })
                .ok();
            }
        })
        .detach();
    }

    /// Tab `id`'s label: the shown project's from its model, another's from
    /// its host's listing or the catalog, else its project id.
    fn project_label(&self, id: &str, cx: &App) -> String {
        if !self.chooser && self.shown_id() == id {
            return self.model.project_label.clone();
        }
        if let Some(name) = self.unsaved_name(id) {
            return name.to_string();
        }
        let key = tab_key(id);
        match key.host() {
            Some(_) => self.host_label(id).unwrap_or(key.name),
            None => cx.try_global::<Catalog>().and_then(|c| c.label_of(id)).unwrap_or(key.name),
        }
    }

    /// A remote tab `id`'s label from its host's listing, once the host is
    /// open here.
    fn host_label(&self, id: &str) -> Option<String> {
        let key = tab_key(id);
        self.host_remote(key.host()?)?.label_of(&key.name)
    }

    /// What tab `id` says: "New tab", a shell's name, or a project's.
    fn tab_label(&self, id: &str, cx: &App) -> String {
        if id == NEW_TAB {
            tab_bar::NEW_TAB_LABEL.to_string()
        } else if let Some(shell) = self.shells.get(id) {
            self.shell_face(id, shell, cx).0
        } else {
            self.project_label(id, cx)
        }
    }

    /// What shell tab `id` says, and the mark of the program it leads with
    /// (`None`: the terminal's): the focused pane's, as its header has them.
    /// With its shell at the prompt, or no pane yet, the tab's own name. A
    /// name the user gave the tab stays, whatever runs in it.
    fn shell_face(&self, id: &str, tab: &ShellTab, cx: &App) -> (String, Option<char>) {
        let own = || tab.label().to_string();
        let Some(set) = self.panes.get(&crate::panes::PaneHome::shell(id)) else {
            return (own(), None);
        };
        let focused = set.layout.focused();
        let program = set.program(focused, cx);
        let glyph = program.as_ref().and_then(|p| p.glyph);
        let name = match (program, set.layout.pane(focused)) {
            _ if tab.is_named() => own(),
            (Some(program), _) => program.name,
            (None, Some(shelbi_app::panes::PaneContent::Session(launch))) if !launch.kind.is_shell() => {
                crate::panes::render::session_name(&launch.kind)
            }
            _ => own(),
        };
        (name, glyph)
    }

    /// Title the window after its shell tab, when that shows and says
    /// something new.
    fn title_shell_tab(&mut self, window: &mut Window, cx: &App) {
        let shown = self.shell.clone().filter(|_| self.on_shell_tab());
        let title = shown.map(|id| (self.tab_label(&id, cx), id));
        if title != self.shell_title {
            if let Some((label, _)) = &title {
                window.set_window_title(label);
            }
            self.shell_title = title;
        }
    }

    /// Have the open projects' icons read, at this window's scale.
    fn want_icons(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.icon_scale = window.scale_factor();
        if self.offline() {
            return;
        }
        let projects = self.tabs.projects().iter().map(|id| tab_key(id)).collect();
        crate::project_icons::want(window.window_handle().window_id(), projects, self.icon_scale, cx);
    }

    /// The tabs as the bar draws them (all on the window's machine).
    fn tab_props(&self, cx: &App) -> Vec<tab_bar::Tab> {
        self.tabs
            .order()
            .iter()
            .map(|id| {
                let key = tab_key(id);
                tab_bar::Tab {
                    name: id.clone(),
                    label: self.tab_label(id, cx).into(),
                    selected: self.shows(id),
                    closing: self.closing_tabs.contains(id),
                    working: key.is_local()
                        && crate::project_tabs::is_project_tab(id)
                        && cx.try_global::<Catalog>().is_some_and(|c| c.is_working(id)),
                    icon: crate::project_icons::icon(
                        &key,
                        Theme::of(cx).is_dark(),
                        crate::project_icons::TAB_SIDE,
                        self.icon_scale,
                        cx,
                    ),
                    shell: is_shell_tab(id),
                    program: self.shells.get(id).and_then(|tab| self.shell_face(id, tab, cx).1),
                }
            })
            .collect()
    }

    /// Where the selected tab's pill is in the strip at `now` while it slides
    /// there; `None` while the tab draws it itself: at rest, and at once when
    /// told to `place` it or the tabs moved under it.
    fn slide_tab_pill(&mut self, place: bool, now: Instant) -> Option<gpui::Bounds<gpui::Pixels>> {
        let strip_x = self.tab_reorder.layout.borrow().first_x;
        let shifted = std::mem::replace(&mut self.tab_strip_x, strip_x) != strip_x;
        let place = std::mem::take(&mut self.place_tab_pill) || place || shifted;
        let selected = self.tabs.order().iter().find(|id| self.shows(id)).map(SharedString::from);
        let mut track = self.tab_track.borrow_mut();
        if let Some(id) = &selected {
            // A tab just opened is where the `+` was, or the New tab it took
            // the place of.
            track.expect(id, NEW_TAB);
        }
        track.select(selected, now, || place);
        let tabs = &self.tabs;
        track.retain(|id| id == NEW_TAB || tabs.contains(id));
        if place {
            track.land();
        }
        track.pace(now);
        track.frame(now)
    }

    /// Select the `n`th tab (⌘1 to ⌘9), as a click on it does.
    fn select_tab(&mut self, n: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(project) = self.tabs.nth(n).filter(|p| !self.shows(p)).map(str::to_string) {
            self.select_tab_named(project, window, cx);
        }
    }

    /// Window ▸ Show Next Tab and Show Previous Tab (⇧⌘] and ⇧⌘[, or
    /// `keys.yaml`'s `next_tab` / `previous_tab`): the tab after or before
    /// the selected one in the bar's order, project and shell tabs alike,
    /// wrapping at the ends, as ⌘1 to ⌘9 would pick it. Nothing with one
    /// tab, or with none selected.
    fn step_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        // An open dialog, the palette or a name being typed keeps the
        // window where it is (a menu's key equivalent lands here too).
        if self.overlay.is_some() || self.modal_open() || self.ssh_dialog(cx).is_some() || self.renaming() {
            return;
        }
        let Some(current) = self.tabs.order().iter().find(|id| self.shows(id)) else {
            return;
        };
        if let Some(next) = self.tabs.step(current, forward).map(str::to_string) {
            self.select_tab_named(next, window, cx);
        }
    }

    /// A tab picked (a click, ⌘1 to ⌘9): a project's switches through the
    /// registry; the New tab and a shell's are the window's own.
    fn select_tab_named(&mut self, project: String, window: &mut Window, cx: &mut Context<Self>) {
        // ⌘1 to ⌘9 from a name's field: the name saves, and the tab picked
        // takes the keyboard.
        self.commit_rename(window, cx);
        if project == NEW_TAB {
            self.open_new_tab(window, cx);
        } else if is_shell_tab(&project) {
            self.show_shell(&project, window, cx);
        } else {
            self.run(CommandKind::SwitchProject { project }, window, cx);
        }
    }

    /// The tab chords' badges show while the app modifier is held (⌘, or
    /// Ctrl+Shift on Linux).
    fn modifiers_changed(&mut self, modifiers: gpui::Modifiers, cx: &mut Context<Self>) {
        self.place_modifiers(&modifiers, cx);
        let held = crate::keys::is_app(&modifiers);
        if held != self.command_held {
            self.command_held = held;
            cx.notify();
        }
    }

    /// The projects the switcher lists: the selected tab's machine's, by
    /// tab id (the catalog's, empty until it has loaded, for one here).
    fn switcher_projects(&self, cx: &App) -> Vec<ProjectEntry> {
        if let Some(remote) = self.remote() {
            return remote
                .project_ids()
                .into_iter()
                .map(|(name, label)| ProjectEntry { name, label })
                .collect();
        }
        cx.try_global::<Catalog>().map(|c| c.projects()).unwrap_or_default()
    }

    /// [`Self::switcher_projects`] as the switcher and the chooser draw
    /// them: in the same order, each with its dot (the chooser has no
    /// current project).
    fn switcher_rows(&self, cx: &App) -> Vec<shelbi_app::overlay::palette::ProjectEntry> {
        let shown = self.shown_id();
        let current = if self.chooser { "" } else { shown.as_str() };
        if let Some(remote) = self.remote() {
            return shelbi_app::command_model::project_rows(
                current,
                remote.project_ids(),
                &shelbi_app::command_model::ProjectLiveness::default(),
            );
        }
        cx.try_global::<Catalog>().map(|c| c.rows(current)).unwrap_or_default()
    }

    /// A key while a tab's context menu is open: ↑↓ (and Tab) move its
    /// keyboard row over the rows it can run, Enter runs it, Esc closes.
    /// `false` for any other key.
    fn tab_menu_key(&mut self, code: Key, window: &mut Window, cx: &mut Context<Self>) -> bool {
        use tab_bar::TabMenuRow;
        let others = self.tabs.projects().len() > 1;
        let targets = self.move_targets(window, cx);
        let movable = !targets.is_empty();
        let shell = self.tab_menu.project().is_some_and(is_shell_tab);
        let renamable = self.tab_menu.project().is_some_and(|id| self.can_rename(id));
        let enabled = |row: TabMenuRow| TabMenuRow::listed(shell).contains(&row) && match row {
            TabMenuRow::CloseProject => true,
            TabMenuRow::Rename => renamable,
            TabMenuRow::CloseOthers => others,
            TabMenuRow::MoveToWindow => movable,
        };
        if self.tab_menu.submenu_open() {
            match code {
                Key::Up | Key::BackTab => self.tab_menu.step_submenu(-1, targets.len()),
                Key::Down | Key::Tab => self.tab_menu.step_submenu(1, targets.len()),
                Key::Left | Key::Esc => self.tab_menu.close_submenu(),
                Key::Enter => {
                    let project = self.tab_menu.project().map(str::to_string);
                    let target = self.tab_menu.sub_highlight().and_then(|ix| targets.get(ix));
                    if let (Some(project), Some(target)) = (project, target) {
                        self.sidebar_event(SidebarEvent::MoveTab(project, target.window), window, cx);
                    }
                }
                _ => return false,
            }
            return true;
        }
        match code {
            Key::Up | Key::BackTab => self.tab_menu.step(-1, enabled),
            Key::Down | Key::Tab => self.tab_menu.step(1, enabled),
            Key::Esc => self.tab_menu.close((self.clock)()),
            Key::Right if self.tab_menu.highlight() == Some(TabMenuRow::MoveToWindow) && movable => {
                self.tab_menu.open_submenu(Some(0))
            }
            Key::Enter => {
                let (Some(project), Some(row)) = (self.tab_menu.project().map(str::to_string), self.tab_menu.highlight())
                else {
                    return true;
                };
                let event = match row {
                    TabMenuRow::CloseProject => SidebarEvent::CloseTab(project),
                    TabMenuRow::CloseOthers => SidebarEvent::CloseOtherTabs(project),
                    TabMenuRow::Rename => SidebarEvent::RenameTab(project, self.tab_menu.place),
                    TabMenuRow::MoveToWindow => {
                        if movable {
                            self.tab_menu.open_submenu(Some(0));
                        }
                        return true;
                    }
                };
                self.sidebar_event(event, window, cx);
            }
            _ => return false,
        }
        true
    }

    /// Where the tab menu's Move to Window can take its tab: every other
    /// Shelbi window on this window's machine (by its title: a window shows
    /// one machine's tabs, `ms-machine-scope`), then a new window while the
    /// tab isn't this window's only one.
    fn move_targets(&self, window: &Window, cx: &App) -> Vec<tab_bar::MoveTarget> {
        let me = window.window_handle().window_id();
        let (windows, titles): (Vec<_>, Vec<String>) = shelbi_windows(cx)
            .into_iter()
            .filter(|h| h.window_id() != me)
            .filter_map(|h| {
                let w = h.read(cx).ok()?;
                (w.machine == self.machine).then(|| (h.window_id(), w.window_title()))
            })
            .unzip();
        let mut targets: Vec<tab_bar::MoveTarget> = windows
            .into_iter()
            .zip(tab_bar::distinct_labels(titles))
            .map(|(window, label)| tab_bar::MoveTarget { window: Some(window), label: label.into() })
            .collect();
        if self.tabs.projects().len() > 1 {
            targets.push(tab_bar::MoveTarget::new_window());
        }
        targets
    }

    /// A key on the chooser: ↑↓ (and Tab) move its row, Enter opens it (the
    /// last row is Add Project). `false` for any other key.
    fn chooser_key(&mut self, code: Key, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let projects = self.switcher_projects(cx);
        let count = projects.len() + 1;
        match code {
            Key::Up | Key::BackTab => {
                self.chooser_highlight = (self.chooser_highlight + count - 1) % count
            }
            Key::Down | Key::Tab => self.chooser_highlight = (self.chooser_highlight + 1) % count,
            Key::Enter => match projects.get(self.chooser_highlight) {
                Some(p) => {
                    let project = p.name.clone();
                    self.run(CommandKind::SwitchProject { project }, window, cx)
                }
                None => self.run(CommandKind::AddProject, window, cx),
            },
            _ => return false,
        }
        true
    }

    /// The empty-state chooser: no project is open in this window. Every
    /// project (the catalog's), and Add Project.
    fn render_chooser(&self, top_row: bool, theme: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let projects = self.switcher_rows(cx);
        let add_ix = projects.len();
        let rows = projects.iter().enumerate().map(|(ix, p)| {
            let name = p.slug.clone();
            style::menu_row(format!("chooser-{}", p.slug), ix == self.chooser_highlight, theme)
                .child(crate::views::project_menu::dot(
                    SharedString::from(format!("chooser-dot-{}", p.slug)),
                    p.indicator,
                    theme,
                ))
                .child(p.label.clone())
                .on_click(cx.listener(move |this, _, window, cx| {
                    let project = name.clone();
                    this.run(CommandKind::SwitchProject { project }, window, cx)
                }))
        });
        let add = style::menu_row("chooser-add", add_ix == self.chooser_highlight, theme)
            .child(heroicon(icons::PLUS).text_color(theme.icon))
            .child("Add Project…")
            .on_click(cx.listener(|this, _, window, cx| this.run(CommandKind::AddProject, window, cx)));
        // With no tab bar the window's top strip, beside the traffic lights
        // and across to Windows' own buttons, moves the window (it owns its
        // titlebar drag).
        let drag = top_row.then(|| {
            crate::elements::window_drag::region("chooser-drag")
                .debug_selector(|| "chooser-drag".into())
                .flex_none()
                // Out of the regions' margins, to the window's edges.
                .mt(px(-card::TOP))
                .mb(px(card::TOP))
                .ml(px(-card::EDGE))
                .mr(px(sidebar::WINDOW_CONTROLS_W - card::EDGE))
                .h(px(sidebar::TITLEBAR_H))
        });
        div()
            .id("chooser")
            .debug_selector(|| "chooser".into())
            .flex()
            .flex_col()
            .size_full()
            .children(drag)
            .child(div().relative().flex_1().min_h_0().child(card::here()).child(
                div()
                    .id("chooser-scroll")
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .size_full()
                    .p_8()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .w(px(360.0))
                            .max_w_full()
                            .child(style::heading("No project open", theme))
                            .child(
                                div()
                                    .text_color(theme.muted)
                                    .child("Choose a project for this window."),
                            )
                            .child(div().flex().flex_col().gap_1().children(rows).child(add)),
                    ),
            ))
            .into_any_element()
    }

    fn detach_others(&mut self, cx: &mut Context<Self>) {
        let client_id = cx
            .try_global::<Shell>()
            .map(|s| s.client_id.clone())
            .unwrap_or_default();
        let reason = format!("Detached by the desktop app on {}.", shelbi_client::hostname());
        let control = self.ready().map(|r| r.control.clone());
        let work = cx.background_executor().spawn(async move {
            let mut client = control
                .ok_or("Couldn't reach the daemon to detach other windows.")?
                .connect()
                .map_err(|e| format!("Couldn't reach the daemon: {e}"))?;
            client
                .detach_clients(DetachSelector::AllExcept { client_id }, &reason)
                .map_err(|e| format!("Couldn't detach other windows: {e}"))
        });
        cx.spawn(async move |this, cx| {
            let message = match work.await {
                Ok(0) => "No other windows are attached.".to_string(),
                Ok(n) => format!("Detached {n} other window{}.", if n == 1 { "" } else { "s" }),
                Err(e) => e.to_string(),
            };
            this.update(cx, |this, cx| {
                this.banner = Some(message.into());
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Quit Project (the palette, the menus): close the shown project.
    fn confirm_quit_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project = if self.on_pending_tab() {
            self.pending.as_ref().map(tab_id).unwrap_or_default()
        } else {
            self.shown_id()
        };
        self.confirm_close_project(project, window, cx);
    }

    /// Close `project` (its tab's `×`, its context menu, File ▸ Close
    /// Project…, Quit Project), once the user confirms: its agents stop, its
    /// tab goes from every window, and a window that showed it moves to its
    /// neighbor tab. A remote project's tab is shown before it closes, as a
    /// remote window always has; one whose host isn't open here has nothing
    /// to stop from here, and its tab just closes.
    ///
    /// `project` is a tab id ([`tab_id`]): the quit goes to its machine's
    /// daemon (this one's, or the far host's over its link).
    fn confirm_close_project(&mut self, project: String, window: &mut Window, cx: &mut Context<Self>) {
        // Already quitting: its spinner says so, and one quit is enough.
        if self.closing_tabs.contains(&project) {
            return;
        }
        let quit_key = self.tab_key(&project);
        if let Some(host) = quit_key.host() {
            if self.host_remote(host).is_none() {
                self.after_quit_project(quit_key, window, cx);
                return;
            }
            if !self.shows(&project) {
                self.switch_to(&project, window, cx);
            }
        }
        let label = self.project_label(&project, cx);
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Close {label}?"),
            Some("This stops the project's agents and closes its tab. Other projects keep running."),
            &["Close Project", "Cancel"],
            cx,
        );
        let route = self.quit_route(&quit_key);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            // The orchestrator is about to be stopped on purpose: its exit is
            // not a crash to restart. The prompt named `project`, and that's
            // what quits; a window a notice switched off it meanwhile holds
            // another project's views, which aren't closing. A close that
            // started meanwhile (Close Others) has it already.
            let Ok(Some(quit)) = this.update(cx, |this, cx| {
                if this.closing_tabs.contains(&project) {
                    return None;
                }
                if this.shows_key(&quit_key) {
                    this.mark_deliberate_close(true, cx);
                }
                this.mark_closing(&project, &route, cx);
                Some(this.quit_future(route, &quit_key.name, cx))
            }) else {
                return;
            };
            let quit = quit.await;
            this.update_in(cx, |this, window, cx| this.project_quit_landed(quit_key, label, quit, window, cx))
                .ok();
        })
        .detach();
    }

    /// Close every project this window has a tab for but `keep` (a tab's
    /// context menu, File ▸ Close All Other Projects…, the palette's), after
    /// one confirmation naming them all: `keep`'s tab is selected, then each
    /// of the others quits through Close Project's path, one after another,
    /// its tab going from every window. Nothing to close (one tab) does
    /// nothing.
    fn confirm_close_other_projects(&mut self, keep: String, window: &mut Window, cx: &mut Context<Self>) {
        let projects = self.tabs.projects();
        // A tab already quitting is on its way out without another quit.
        let closing: Vec<String> = shelbi_app::close_others::others(&projects, &keep)
            .into_iter()
            .filter(|p| !self.closing_tabs.contains(*p))
            .map(str::to_string)
            .collect();
        if closing.is_empty() {
            return;
        }
        let labels: Vec<String> = closing.iter().map(|p| self.project_label(p, cx)).collect();
        let copy = shelbi_app::close_others::confirmation(&self.project_label(&keep, cx), &labels);
        let answer = window.prompt(
            PromptLevel::Warning,
            &copy.title,
            Some(&copy.detail),
            &[copy.confirm.as_str(), "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            // The kept tab first, so none of the closing projects is on
            // screen while it quits. Every tab to close shows it's closing
            // from now, as each waits its turn (one a close started
            // meanwhile is already on its way, and is left to it).
            let Ok(closing) = this.update_in(cx, |this, window, cx| {
                if !this.shows(&keep) && this.tabs.contains(&keep) {
                    this.switch_to(&keep, window, cx);
                }
                let closing: Vec<(String, String)> = closing
                    .into_iter()
                    .zip(labels)
                    .filter(|(p, _)| !this.closing_tabs.contains(p))
                    .collect();
                this.closing_tabs.extend(closing.iter().map(|(p, _)| p.clone()));
                cx.notify();
                closing
            }) else {
                return;
            };
            for (project, label) in closing {
                // Each through its own machine's daemon (a tab on a host
                // that isn't open just closes).
                let Ok((key, quit)) = this.update(cx, |this, cx| {
                    let key = this.tab_key(&project);
                    let route = this.quit_route(&key);
                    let quit = this.quit_future(route, &key.name, cx);
                    (key, quit)
                }) else {
                    return;
                };
                let quit = quit.await;
                if this
                    .update_in(cx, |this, window, cx| this.project_quit_landed(key, label, quit, window, cx))
                    .is_err()
                {
                    return;
                }
            }
        })
        .detach();
    }

    /// Tab `id`'s project is quitting through `route`: its tab shows it
    /// until the quit lands ([`Self::project_quit_landed`]). One whose host
    /// isn't open here has nothing to wait for: it just closes.
    fn mark_closing(&mut self, id: &str, route: &QuitRoute, cx: &mut Context<Self>) {
        if !matches!(route.far, QuitFar::Unopened) && self.closing_tabs.insert(id.to_string()) {
            cx.notify();
        }
    }

    /// The quit of `name` through `route`, run off the UI thread (blocking
    /// on the daemon's handoff and shutdown); a test's stub in its place.
    fn quit_future(&self, route: QuitRoute, name: &str, cx: &App) -> QuitFuture {
        use futures::FutureExt;
        #[cfg(test)]
        if let Some(stub) = &self.quit_stub {
            return stub(name);
        }
        let name = name.to_string();
        cx.background_executor().spawn(async move { route.quit(&name) }).boxed_local()
    }

    /// The key tab `id` names ([`tab_key`]).
    fn tab_key(&self, id: &str) -> ProjectKey {
        tab_key(id)
    }

    /// How a confirmed close reaches the daemon that quits `key`'s project,
    /// read now (it's used off the UI thread): its host's link for one on
    /// another machine (none when the host isn't open here: nothing to stop
    /// from here), this machine's control socket for one here.
    fn quit_route(&self, key: &ProjectKey) -> QuitRoute {
        let far = match key.host() {
            None => QuitFar::Here,
            Some(host) if self.shows_key(key) => match self.host_remote(host) {
                Some(_) => QuitFar::Link(self.project_handle.link.clone()),
                None => QuitFar::Unopened,
            },
            Some(host) => match self.host_remote(host) {
                Some(remote) => QuitFar::Link(remote.link_for(&key.name)),
                None => QuitFar::Unopened,
            },
        };
        QuitRoute {
            far,
            control: self.ready().map(|r| r.control.clone()),
        }
    }

    /// A confirmed close came back. Quit: every window loses its tab, and
    /// one that showed it moves on (this one included), staying open.
    /// Refused: the banner says so, naming the project (the window may show
    /// another one by now).
    fn project_quit_landed(
        &mut self,
        quit_key: ProjectKey,
        label: String,
        quit: Result<(), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Quit or refused, it isn't closing any more: its tab goes, or is
        // back as it was.
        if self.closing_tabs.remove(&tab_id(&quit_key)) {
            cx.notify();
        }
        match quit {
            Ok(()) => {
                if quit_key.is_local() {
                    if let Some(catalog) = cx.try_global::<Catalog>() {
                        catalog.note_open(&quit_key.name, false);
                    }
                }
                let me = window.window_handle().window_id();
                for other in shelbi_windows(cx) {
                    if other.window_id() != me {
                        let quit = quit_key.clone();
                        cx.defer(move |cx| {
                            let _ = other.update(cx, |w, window, cx| w.after_quit_project(quit, window, cx));
                        });
                    }
                }
                self.after_quit_project(quit_key, window, cx);
                self.refresh_catalog(cx);
            }
            Err(e) => {
                if self.shows_key(&quit_key) {
                    self.mark_deliberate_close(false, cx);
                }
                self.banner = Some(format!("Couldn't close {label}: {e}").into());
                cx.notify();
            }
        }
    }

    /// The shown project's sessions are about to end on purpose (`on`), or
    /// won't after all: their exit is, or is again, a crash to restart.
    fn mark_deliberate_close(&mut self, on: bool, cx: &mut Context<Self>) {
        if let Some(chat) = &self.chat {
            chat.update(cx, |chat, _| {
                if on {
                    chat.note_deliberate_close()
                } else {
                    chat.clear_deliberate_close()
                }
            });
        }
        if let Some(ws) = &self.workspace {
            ws.update(cx, |ws, cx| {
                if on {
                    ws.note_deliberate_close(cx)
                } else {
                    ws.clear_deliberate_close(cx)
                }
            });
        }
        if let Some(review) = &self.review {
            review.update(cx, |r, cx| {
                if on {
                    r.note_deliberate_close(cx)
                } else {
                    r.clear_deliberate_close(cx)
                }
            });
        }
        if let Some(issues) = &self.issues {
            issues.update(cx, |v, cx| v.note_deliberate_close(on, cx));
        }
    }

    fn confirm_quit_shelbi(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            PromptLevel::Critical,
            "Quit Shelbi?",
            Some("This stops every agent in every project and shuts the daemon down."),
            &["Quit Shelbi", "Cancel"],
            cx,
        );
        // Not tied to this window: closed meanwhile, the app still quits.
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            // What the next launch brings back, before every project closes
            // and every shell ends.
            cx.update(launch_host::settle_session);
            let Ok(quit) = this.update(cx, |this, cx| this.quit_shelbi_future(cx)) else {
                cx.update(launch_host::unsettle_session);
                return;
            };
            let quit = quit.await;
            cx.update(|cx| {
                let Err(e) = quit else {
                    cx.quit();
                    return;
                };
                launch_host::unsettle_session(cx);
                let _ = this.update(cx, |this, cx| {
                    this.banner = Some(format!("Couldn't quit Shelbi: {e}").into());
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// The daemon's Quit Shelbi, run off the UI thread; a test's stub in its
    /// place.
    fn quit_shelbi_future(&self, cx: &App) -> QuitFuture {
        use futures::FutureExt;
        #[cfg(test)]
        if let Some(stub) = &self.quit_stub {
            return stub("");
        }
        let control = self.ready().map(|r| r.control.clone());
        let quit = move || {
            let control = control.ok_or_else(|| "Couldn't reach the daemon.".to_string())?;
            control.connect().map_err(|e| e.to_string())?.quit_shelbi().map_err(|e| e.to_string())
        };
        cx.background_executor().spawn(async move { quit() }).boxed_local()
    }

    /// Whether Settings shows with no project: over the New tab, a shell's
    /// tab, a machine's screen or the empty chooser, with this computer's own
    /// pages only. It goes with the tab it was opened over.
    fn settings_alone(&self) -> bool {
        self.chooser
            && matches!(self.route, Route::Settings(_))
            && self.settings_over_tab.as_ref().is_some_and(|tab| *tab == self.selected_tab())
    }

    /// Open Settings on `page`, or on the page last used. Its sidebar takes
    /// the column (the push the task panels use) and the keys. With no
    /// project shown it has this computer's own pages ([`Self::settings_alone`]).
    fn open_settings(&mut self, page: Option<SettingsPage>, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_nav.offer(if self.chooser { PageSet::GLOBAL } else { PageSet::ALL });
        self.settings_nav.open(page);
        let page = self.settings_nav.page();
        let over_tab = self.chooser.then(|| self.selected_tab());
        match &self.route {
            Route::Settings(view) if self.settings_over_tab == over_tab => view.update(cx, |v, cx| v.show_page(page, cx)),
            route => {
                self.settings_over_review = matches!(route, Route::Review) && self.review.is_some();
                self.settings_over_tab = over_tab;
                // The handle still names the project the window last showed.
                let project = match self.chooser {
                    true => shelbi_orchestrator::source::local_handle(""),
                    false => self.project_handle.clone(),
                };
                let view = cx.new(|cx| {
                    let mut view = SettingsView::new(&project, window, cx);
                    view.show_page(page, cx);
                    view
                });
                // A saved switch applies to this window's next notice at once,
                // and a rebind to its keys and menus.
                let sub = cx.subscribe_in(&view, window, |this, _, event: &SettingsEvent, window, cx| match event {
                    SettingsEvent::Saved => this.load_notify_prefs(cx),
                    SettingsEvent::KeysSaved(keymaps) => this.adopt_keymaps((**keymaps).clone(), cx),
                    SettingsEvent::Leave => this.focus_settings_page(window, cx),
                    SettingsEvent::EditWorkflow(name) => this.edit_workflow(name.clone(), window, cx),
                    SettingsEvent::EditAgent(name) => this.edit_agent(name.clone(), window, cx),
                    SettingsEvent::ShowPage(page) => this.show_settings_page(*page, cx),
                    SettingsEvent::OpenPoolForm(intent) => this.open_pool_form(intent.clone(), window, cx),
                    SettingsEvent::PoolChanged => this.pool_changed(cx),
                    SettingsEvent::NavChanged(views) => this.nav_changed(views, cx),
                    SettingsEvent::ToolsChanged => this.tools_changed(cx),
                    SettingsEvent::OpenSimSetup => this.open_sim_setup(window, cx),
                    SettingsEvent::EditorClosed => {
                        // The settings sidebar comes back on the page the
                        // editor closed onto (the agent editor's links go
                        // to Workflows).
                        if let Route::Settings(view) = &this.route {
                            let page = view.read(cx).page();
                            this.settings_nav.show(page);
                        }
                        this.focus_after_editor(window, cx);
                    }
                });
                self._view_subscriptions.push(sub);
                self.set_route(Route::Settings(view));
            }
        }
        self.sync_chat(window, cx);
        self.banner = None;
        self.client.focus_main();
        // Its sidebar has the keys first, however it was opened.
        self.light_settings_sidebar();
        if self.chooser {
            // Not to the shell or the launch screen it was opened over.
            self.focus_handle.focus(window, cx);
        } else {
            self.sync_page(window, cx);
            self.focus_main_view(window, cx);
        }
        cx.notify();
    }

    /// Change Theme…: Settings ▸ Appearance, scrolled to the top where the
    /// theme galleries are, with the galleries taking the keys (the cursor
    /// on the painted mode's theme, so an arrow previews the next one).
    fn change_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(Some(SettingsPage::Appearance), window, cx);
        if let Route::Settings(view) = &self.route {
            view.update(cx, |v, cx| v.focus_theme_gallery(window, cx));
        }
    }

    /// Show a Settings page (its row, ⌘N, Enter on its row). Not while the
    /// workflow editor holds the window: it has no sidebar to pick from.
    fn show_settings_page(&mut self, page: SettingsPage, cx: &mut Context<Self>) {
        if self.editing_workflow(cx) {
            return;
        }
        if !self.settings_nav.show(page) {
            // A project's page, with no project shown.
            return;
        }
        if let Route::Settings(view) = &self.route {
            view.update(cx, |v, cx| v.show_page(page, cx));
        }
        cx.notify();
    }

    /// A key for the settings sidebar (the window holds focus, the page
    /// doesn't): Esc leaves Settings, ↑ / ↓ (and the sidebar's other
    /// bindings) move the selection, Enter opens it. Returns whether it was
    /// one.
    fn settings_key(&mut self, chord: shelbi_state::keymap::KeyChord, window: &mut Window, cx: &mut Context<Self>) -> bool {
        // The workflow editor: Esc is its Back; it has no sidebar keys.
        if let Route::Settings(view) = &self.route {
            if view.read(cx).editing() {
                if chord.code == Key::Esc && chord.mods.is_empty() {
                    view.update(cx, |v, cx| v.editor_back(cx));
                    return true;
                }
                return false;
            }
        }
        if chord.code == Key::Esc && chord.mods.is_empty() {
            self.leave_settings(window, cx);
            return true;
        }
        if self.collapsed {
            return false;
        }
        match (self.keymaps.sidebar.dispatch(chord), chord.code) {
            (Some(SidebarAction::NavUp), _) | (_, Key::BackTab) => self.settings_nav.step(false),
            (Some(SidebarAction::NavDown), _) | (_, Key::Tab) => self.settings_nav.step(true),
            (Some(SidebarAction::Activate), _) => {
                if self.settings_nav.activate() {
                    let page = self.settings_nav.page();
                    self.show_settings_page(page, cx);
                }
            }
            _ => return false,
        }
        true
    }

    /// Leave Settings for what it was opened over (the back button, Esc):
    /// the app sidebar comes back into its column (the push's reverse),
    /// selecting that view's row, and takes the keys again, as leaving a
    /// review does. Opened over a review, the review reopens.
    fn leave_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.route, Route::Settings(_)) {
            return;
        }
        if self.settings_alone() {
            // What it was opened over shows again, with the keyboard.
            self.settings_over_tab = None;
            self.set_route(Route::View);
            match &self.new_tab {
                Some(launch) => launch.update(cx, |l, cx| l.focus(window, cx)),
                None if self.on_shell_tab() => self.focus_main_view(window, cx),
                None => self.focus_handle.focus(window, cx),
            }
            cx.notify();
            return;
        }
        let over_review = std::mem::take(&mut self.settings_over_review);
        if let Some(info) = self.review.as_ref().and_then(|r| r.read(cx).info()).filter(|_| over_review) {
            self.open_review(info, window, cx);
            return;
        }
        let view = self.client.view().clone();
        if !self.tapped_return(&view, window, cx) {
            self.show_again(view, window, cx);
        }
        self.keys_after_leaving(window, cx);
        cx.notify();
    }

    /// A divider drag asked for `width` columns: the user's sidebar width,
    /// and the column's while a panel holds it with the sidebar collapsed.
    fn drag_column(&mut self, width: u16, cx: &mut Context<Self>) {
        let mut changed = false;
        if self.collapsed && self.panel_in_column() && self.collapsed_panel_cols != Some(width) {
            self.collapsed_panel_cols = Some(width);
            changed = true;
        }
        if width != self.client.sidebar_width() {
            self.client.set_sidebar_width(width);
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    /// Follows a drag of the gap beside the column.
    fn sidebar_edge(&self, cx: &Context<Self>) -> impl IntoElement {
        edge_drag::follow(
            "sidebar-edge",
            self.sidebar_drag.is_some().then_some(CursorStyle::ResizeLeftRight),
            |this: &mut Self| this.sidebar_drag.is_some(),
            |this, to, window, cx| {
                if let Some(grab) = this.sidebar_drag {
                    let window_width = window.viewport_size().width.as_f32();
                    this.drag_column(sidebar::drag_width_cols(to.x.as_f32() - grab, window_width), cx);
                }
            },
            |this, cx| {
                this.sidebar_drag = None;
                this.window_state.sidebar_width = this.client.sidebar_width();
                this.schedule_save(cx);
                cx.notify();
            },
            cx,
        )
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.collapsed = !self.collapsed;
        self.reveal.set(!self.collapsed, (self.clock)(), (self.reduce_motion)());
        if self.collapsed {
            self.client.focus_main();
        }
        self.window_state.sidebar_collapsed = self.collapsed;
        self.schedule_save(cx);
        self.sync_menus(cx);
        cx.notify();
    }

    /// Save the window's slot off the UI thread, debounced so a window drag
    /// (a bounds change per frame) writes once when it settles.
    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self.save_generation += 1;
        let generation = self.save_generation;
        let timer = cx
            .background_executor()
            .timer(std::time::Duration::from_millis(400));
        cx.spawn(async move |this, cx| {
            timer.await;
            this.update(cx, |this, cx| {
                if this.save_generation == generation {
                    this.record_slot(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    // --- overlays ----------------------------------------------------------

    /// Show `overlay`. Keys go to it until it closes; the routed view and the
    /// focus to return to are left as they were.
    fn open_overlay(&mut self, overlay: ActiveOverlay, window: &mut Window, cx: &mut Context<Self>) {
        self.client.open_overlay(overlay.nav());
        if self.overlay.is_none() {
            self.overlay_opened = Some((self.clock)());
            self.note_job_panel_keys(window, cx);
        }
        self.overlay = Some(overlay);
        self.tab_menu.close((self.clock)());
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    /// Show a Changelog image in the lightbox. The click came from the
    /// Changelog, so that is where the keys go back to when it closes (and
    /// the page keeps its scroll: the overlay draws over it).
    pub(crate) fn open_lightbox(
        &mut self,
        image: crate::views::overlay::lightbox::Lightbox,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlay.is_some() {
            return;
        }
        self.client.focus_main();
        self.open_overlay(ActiveOverlay::Lightbox(image), window, cx);
    }

    /// A right-click on a Changelog image at `at`: its menu there (over the
    /// lightbox, when that is where the image was).
    pub(crate) fn show_image_menu(
        &mut self,
        source: shelbi_app::changelog::ImageSource,
        at: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.image_menu = Some(crate::views::image_menu::ImageMenu::new(source, at));
        cx.notify();
    }

    /// Close the image menu, if it's open; whether it was.
    fn close_image_menu(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.image_menu.take().is_some();
        if open {
            cx.notify();
        }
        open
    }

    /// The image menu's Download Image…: close it, ask the save panel where
    /// (`~/Downloads`, the image's name filled in), and write the image's
    /// bytes there off the UI thread. Cancel does nothing; a failure is the
    /// window's toast.
    fn download_image(&mut self, cx: &mut Context<Self>) {
        use crate::views::image_menu;
        let Some(menu) = self.image_menu.take() else {
            return;
        };
        cx.notify();
        if image_menu::refusal(&menu.source).is_some() {
            return;
        }
        let name = image_menu::file_name(&menu.source);
        let chosen = (self.save_panel)(&image_menu::downloads_dir(), &name, cx);
        let http = cx.http_client();
        let source = menu.source;
        cx.spawn(async move |this, cx| {
            let result = match chosen.await {
                Ok(None) => return,
                Ok(Some(dest)) => {
                    let saved = dest.file_name().map_or_else(|| name.clone(), |n| n.to_string_lossy().into_owned());
                    cx.background_spawn(image_menu::save(source, dest, http))
                        .await
                        .map_err(|e| format!("Couldn\u{2019}t save {saved}: {e}"))
                }
                Err(e) => Err(format!("Couldn\u{2019}t save {name}: {e}")),
            };
            if let Err(message) = result {
                tracing::warn!(error = %message, "image download failed");
                let _ = this.update(cx, |this, cx| {
                    this.show_toast(Some(shelbi_app::toast::Toast::error(message)), cx)
                });
            }
        })
        .detach();
    }

    /// Close the overlay and hand keys back to where focus was.
    fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let closed = self.overlay.take();
        self.client.close_overlay();
        match self.client.focus() {
            Focus::Main if self.give_job_panel_keys(cx) => {}
            Focus::Main => self.focus_main_view(window, cx),
            Focus::Sidebar => self.focus_handle.focus(window, cx),
        }
        // The slot prompt (or its busy / no-slot report) closed without a
        // slot chosen (choosing one takes the overlay first): the review
        // waiting behind it doesn't open.
        if matches!(closed, Some(ActiveOverlay::ReviewConfirm { .. })) {
            self.abandon_pending_review(window, cx);
        }
        cx.notify();
    }

    /// The palette's entries for the current state: the registry over the
    /// live sidebar model and the last [`PaletteInputs`], in the desktop's
    /// copy and order.
    pub(crate) fn palette_entries(&self, cx: &App) -> Vec<shelbi_palette::Entry> {
        let model = self.command_model();
        let mut registry = CommandRegistry::new().entries(&model);
        // The machines, beside Switch Machine… while the switcher shows
        // (plan 6.1): Switch to each, Disconnect from each held one.
        if model.switch_machine {
            registry.extend(self.machine_palette_entries(cx));
        }
        let mut entries = crate::views::palette::present(registry);
        // A remote window's refused commands keep their reason as the line
        // under them, over the frame's copy.
        for entry in &mut entries {
            if let Some(reason) = CommandKind::from_id(&entry.id).and_then(|kind| model.unavailable(&kind)) {
                entry.subtitle = Some(reason);
                entry.shortcut = None;
            }
        }
        // No menu bar on Linux: its client actions (Close Window, Copy, the
        // font zoom, Documentation ...) are the palette's too, so every menu
        // item runs from here. The registry's are listed already.
        if !crate::keys::MAC {
            entries.extend(self.client_palette_entries(&model));
        }
        entries
    }

    /// The palette's machine rows ([`shelbi_app::launch::machine_palette`]):
    /// the switcher's machines, each with its status.
    fn machine_palette_entries(&self, cx: &App) -> Vec<shelbi_palette::Entry> {
        use shelbi_app::launch::machine_palette::{entries, PaletteMachine};
        let registry = self.registry.read(cx);
        let machines: Vec<PaletteMachine> = self
            .machine_rows(cx)
            .into_iter()
            .map(|row| PaletteMachine {
                status: match row.id.host() {
                    Some(host) => registry.status(host),
                    None => MachineStatus::Connected,
                },
                offline: row.id.host().and_then(|host| registry.offline(host)),
                id: row.id,
                name: row.name,
                current: row.current,
            })
            .collect();
        entries(&machines, registry.wall())
    }

    /// Run one of the palette's machine rows: Switch to goes as a pick in
    /// the switcher does (a recent machine connects first, a red one is
    /// tried again); Disconnect as the row menu's does (every window on it
    /// goes home).
    fn run_machine_command(
        &mut self,
        command: shelbi_app::launch::machine_palette::MachineCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use shelbi_app::launch::machine_palette::MachineCommand;
        tracing::info!(?command, "a machine command from the palette");
        match command {
            MachineCommand::SwitchTo(machine) => self.pick_from_switcher(machine, window, cx),
            MachineCommand::Disconnect(host) => self.registry.update(cx, |r, cx| r.disconnect(&host, cx)),
        }
        cx.notify();
    }

    /// The menu tree's client actions as palette entries
    /// ([`menus::tree::client_entries`]), found as the query names them.
    fn client_palette_entries(&self, model: &shelbi_app::command::CommandModel) -> Vec<shelbi_palette::Entry> {
        let tree = menus::tree::build(
            model,
            &self.keymaps,
            self.window_facts(),
        );
        menus::tree::client_entries(&tree)
            .into_iter()
            .map(|e| shelbi_palette::Entry {
                id: e.command.id().to_string(),
                // The menu's "Quit Shelbi" is the client's quit; beside the
                // registry's Quit Shelbi (which stops everything) the palette
                // names what it leaves running.
                label: match e.command {
                    menus::tree::AppCommand::QuitClient => CLIENT_QUIT_LABEL.to_string(),
                    _ => e.title,
                },
                kind: shelbi_palette::EntryKind::Action,
                subtitle: None,
                shortcut: e.shortcut,
                decoration: None,
                hidden_until_query: true,
            })
            .collect()
    }

    /// Run a menu client action the palette listed. The Edit actions go to
    /// the focused element (a terminal pane takes them), as the menu's items
    /// do; the rest run as the menu runs them.
    fn run_client_entry(&mut self, command: menus::tree::AppCommand, window: &mut Window, cx: &mut Context<Self>) {
        use menus::tree::{AppCommand, MenuAction};
        let action: Option<Box<dyn gpui::Action>> = match command {
            AppCommand::Cut => Some(Box::new(menus::Cut)),
            AppCommand::Copy => Some(Box::new(menus::Copy)),
            AppCommand::Paste => Some(Box::new(menus::Paste)),
            AppCommand::SelectAll => Some(Box::new(menus::SelectAll)),
            AppCommand::QuitClient => Some(Box::new(menus::Quit)),
            _ => None,
        };
        match action {
            Some(action) => window.dispatch_action(action, cx),
            None => self.menu_invoke(
                &menus::MenuInvoke {
                    target: MenuAction::App(command),
                    generation: 0,
                },
                window,
                cx,
            ),
        }
    }

    fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let entries = self.palette_entries(cx);
        let projects = self.palette_inputs.projects.clone();
        // Typing searches the board and the Changelog too: what this window
        // has read, and (for a page it hasn't opened yet) the board index
        // and the changelog read off the UI thread.
        let (issues, changelog) = self.palette_corpus_held(cx);
        let complete = issues.is_some() && changelog.is_some();
        let corpus = SearchCorpus::new(issues.unwrap_or_default(), changelog.unwrap_or_default())
            .with_docs(self.palette_docs(cx));
        let search = self.palette_search(corpus);
        self.open_overlay(ActiveOverlay::palette(entries, projects, search), window, cx);
        // Re-read the inputs off the UI thread; the open palette picks them up.
        self.refresh_palette_inputs(cx);
        if !complete {
            self.read_palette_corpus(cx);
        }
        self.poll_palette_search(cx);
    }

    /// How the palette searches the project's docs: its hub, through the
    /// window's link (the far hub for a remote tab), asked once per query
    /// on the search's thread. A test's or the visual check's asks their
    /// fake hub ([`crate::views::docs::DocsPorts`]), else nothing: a real
    /// ask would start a daemon.
    fn palette_docs(&self, cx: &App) -> Option<shelbi_app::overlay::palette_search::DocsSearch> {
        use shelbi_app::overlay::palette_search::DocsSearch;
        #[cfg(any(test, feature = "visual-check"))]
        if let Some(ports) = cx.try_global::<crate::views::docs::DocsPorts>() {
            return Some(DocsSearch::over(ports.ask.clone()));
        }
        let _ = cx;
        if cfg!(test) {
            return None;
        }
        let link = self.project_handle.link.clone();
        Some(DocsSearch::over(Arc::new(move |req| shelbi_app::docs::ask(&link, req))))
    }

    /// Where the palette's searches run: their own thread (a test window
    /// searches inline, so what it draws doesn't wait on a thread).
    fn palette_search(&self, corpus: SearchCorpus) -> PaletteSearch {
        #[cfg(any(test, feature = "visual-check"))]
        if self.tap.is_some() {
            return PaletteSearch::inline(corpus);
        }
        PaletteSearch::background(corpus, None)
    }

    /// The issues and Changelog entries this window holds, each `None`
    /// until its page has read them.
    fn palette_corpus_held(&self, cx: &App) -> (Option<Vec<IssueDoc>>, Option<Vec<ChangelogEntryView>>) {
        let issues = self.issues.as_ref().and_then(|v| {
            let board = v.read(cx).board_input();
            (!board.loading).then(|| issue_docs(&board.tasks(), &board.project_statuses, board.rules()))
        });
        let changelog = self.changelog.as_ref().and_then(|v| v.read(cx).entries());
        (issues, changelog)
    }

    /// Read the palette's corpus off the UI thread (the board index and the
    /// changelog, never GitHub) and hand the open palette whatever part this
    /// window still doesn't hold.
    fn read_palette_corpus(&mut self, cx: &mut Context<Self>) {
        #[cfg(any(test, feature = "visual-check"))]
        if self.tap.is_some() {
            return;
        }
        let source = self.project_handle.source.clone();
        let reading = self.project_handle.key().clone();
        let read = cx.background_executor().spawn(async move {
            let changelog = source.changelog(None).map(|c| c.entries).unwrap_or_default();
            shelbi_app::overlay::palette_search::corpus_from_reads(source.open_board(), changelog)
        });
        cx.spawn(async move |this, cx| {
            let read = read.await;
            this.update(cx, |this, cx| {
                if !this.shows_key(&reading) {
                    return;
                }
                let (issues, changelog) = this.palette_corpus_held(cx);
                let corpus = SearchCorpus::new(
                    issues.unwrap_or_else(|| read.issues.to_vec()),
                    changelog.unwrap_or_else(|| read.changelog.to_vec()),
                )
                .with_docs(this.palette_docs(cx));
                if let Some(ActiveOverlay::Palette { palette, .. }) = &mut this.overlay {
                    palette.set_corpus(corpus);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Take the open palette's search hits as they land (the search runs on
    /// its own thread), redrawing when they change; stops once the palette
    /// closes.
    fn poll_palette_search(&mut self, cx: &mut Context<Self>) {
        self._palette_poll = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(PALETTE_POLL).await;
            let open = this.update(cx, |this, cx| match &mut this.overlay {
                Some(ActiveOverlay::Palette { palette, .. }) => {
                    if palette.poll_search() {
                        cx.notify();
                    }
                    true
                }
                _ => false,
            });
            if !matches!(open, Ok(true)) {
                break;
            }
        }));
    }

    /// A key while an overlay is open: it takes every key except the app's
    /// own Cmd shortcuts (close the window, quit), plus Cmd+V to paste into
    /// its text and Cmd+C to copy the error log. On Linux those are the
    /// Ctrl+Shift chords, and plain Ctrl+V / Ctrl+C (a text field's) paste
    /// and copy too.
    fn overlay_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &crate::keys::normalized(&event.keystroke);
        let m = &keystroke.modifiers;
        let cmd = if crate::keys::MAC {
            m.platform && !m.control
        } else {
            crate::keys::is_app(m)
        };
        // Linux's text-field Ctrl+V / Ctrl+C.
        let ctrl = !crate::keys::MAC && m.control && !m.shift && !m.alt && !m.platform;
        if (cmd || ctrl) && keystroke.key == "v" {
            self.overlay_paste(window, cx);
            cx.stop_propagation();
            return;
        }
        if (cmd || ctrl) && keystroke.key == "c" {
            self.overlay_copy(cx);
            cx.stop_propagation();
            return;
        }
        // The app's other chords (⌘W, ⌘Q, ⌘,) stay live; ⌘K is the palette
        // chord, which toggles it closed.
        if cmd && keystroke.key != "k" {
            return;
        }
        cx.stop_propagation();
        let Some(chord) = overlay_chord(keystroke) else {
            // A key with no chord still dismisses the "no slots" report.
            if let Some(ActiveOverlay::ReviewConfirm { task_id, dialog }) = &self.overlay {
                let event = overlay::confirm_event(task_id, dialog.dismiss_if_empty());
                self.apply_overlay_event(event, window, cx);
            }
            return;
        };
        let Some(o) = self.overlay.as_mut() else {
            return;
        };
        let event = o.handle_key(chord, &self.keymaps);
        self.apply_overlay_event(event, window, cx);
        cx.notify();
    }

    /// Act on what the open overlay resolved to.
    fn apply_overlay_event(&mut self, event: OverlayEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            OverlayEvent::Stay => {}
            OverlayEvent::Close => self.close_overlay(window, cx),
            OverlayEvent::FocusSidebar => {
                self.client.focus_sidebar();
                self.close_overlay(window, cx);
            }
            OverlayEvent::RunEntry(entry) => {
                // Close first: the command may open another overlay.
                self.close_overlay(window, cx);
                if let Some(command) = menus::tree::AppCommand::from_id(&entry.id) {
                    self.run_client_entry(command, window, cx);
                    return;
                }
                if let Some(command) = shelbi_app::launch::machine_palette::MachineCommand::from_id(&entry.id) {
                    self.run_machine_command(command, window, cx);
                    return;
                }
                match CommandKind::from_id(&entry.id) {
                    Some(kind) => self.run_from_overlay(kind, window, cx),
                    None => self.banner = Some(format!("Unknown command: {}", entry.id).into()),
                }
            }
            OverlayEvent::LoadReview { task_id, slot } => {
                // A slot was chosen: the review behind the prompt stays up
                // while it loads.
                self.overlay = None;
                self.close_overlay(window, cx);
                let step = self.review_loader.slot_chosen(&task_id, &slot);
                self.run_load_step(step, window, cx);
            }
            OverlayEvent::StopBump { task_id } => {
                self.overlay = None;
                self.close_overlay(window, cx);
                self.stop_bump(&task_id, cx);
            }
            OverlayEvent::PickAgain { task_id } => {
                // Dismiss the failure, then ask for a slot again, past the
                // bump check (the sidebar still shows the failure until its
                // next read).
                self.overlay = None;
                self.close_overlay(window, cx);
                self.stop_bump(&task_id, cx);
                let step = self.review_loader.open(&task_id);
                self.open_review_pending(&task_id, window, cx);
                self.run_load_step(step, window, cx);
            }
            OverlayEvent::Rejected { task_id, reason } => {
                self.close_overlay(window, cx);
                self.reject(task_id, reason, window, cx);
            }
            OverlayEvent::ZenResult {
                project,
                confirmed,
                dont_show_again,
            } => {
                self.close_overlay(window, cx);
                self.run_zen(project, Some((confirmed, dont_show_again)), cx);
            }
            OverlayEvent::ClearErrors { project } => {
                if let Some(ActiveOverlay::ErrorLog {
                    viewer: Some(viewer),
                    ..
                }) = &mut self.overlay
                {
                    viewer.clear();
                }
                // The project's daemon empties it: this machine's, or the far
                // host's for a remote window.
                let link = self.project_handle.link.clone();
                let clear = cx.background_executor().spawn(async move {
                    shelbi_app::state_write::write(&project, Some(&link), StateWrite::ClearErrors)
                });
                cx.spawn(async move |this, cx| {
                    let result = clear.await;
                    this.update(cx, |this, cx| {
                        if let Err(e) = result {
                            this.banner = Some(format!("Couldn't clear the error log: {e}").into());
                        }
                        this.request_refresh();
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
            OverlayEvent::Copy(text) => {
                overlay::error_log::copy(text, cx);
                self.flash("Copied the error log.", cx);
            }
            OverlayEvent::LoadPane(kind) => self.load_pane(kind, window, cx),
            OverlayEvent::OpenSimulator(choice) => self.open_simulator(choice, window, cx),
            OverlayEvent::StopSimulator(id) => self.stop_simulator(id, window, cx),
            OverlayEvent::SimTextSize { id, size } => self.sim_text_size(&id, size, window, cx),
        }
        cx.notify();
    }

    /// Ask the feed for a fresh sidebar (the Zen band, the unread count).
    fn request_refresh(&self) {
        if let Some(feed) = &self._feed {
            feed.request();
        }
    }

    /// Show `message` as the status note for a few seconds.
    fn flash(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.flash_generation += 1;
        let generation = self.flash_generation;
        self.status = Some(message.into());
        let timer = cx.background_executor().timer(std::time::Duration::from_secs(4));
        cx.spawn(async move |this, cx| {
            timer.await;
            this.update(cx, |this, cx| {
                if this.flash_generation == generation {
                    this.status = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// `ToggleZen`: through the first-run intro on a first off-to-on toggle
    /// (both checks read small files off the UI thread: the project's Zen
    /// state through the window's source, the viewer's intro flag locally).
    fn toggle_zen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = self.project_handle.source.clone();
        let key = self.project_handle.key().clone();
        let check = cx
            .background_executor()
            .spawn(async move { shelbi_app::zen::intro_due(source.zen_state().ok()) });
        cx.spawn_in(window, async move |this, cx| {
            let intro = check.await;
            this.update_in(cx, |this, window, cx| {
                // The toggle was for the project it read: a switch meanwhile
                // doesn't carry it over to the next.
                if !this.shows_key(&key) {
                    return;
                }
                let project = this.project.clone();
                if intro {
                    this.open_overlay(ActiveOverlay::zen_intro(project), window, cx);
                } else {
                    this.run_zen(project, None, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Toggle Zen (or apply the intro's answer) off the UI thread, through
    /// the project's daemon (the far host's, for a remote window), then
    /// refresh the sidebar so its Zen band (or, on a failure, the error
    /// badge) follows. Success flashes nothing: the band is the indicator.
    fn run_zen(&mut self, project: String, intro: Option<(bool, bool)>, cx: &mut Context<Self>) {
        let link = self.project_handle.link.clone();
        let key = self.project_handle.key().clone();
        let work = cx.background_executor().spawn(async move {
            let link = Some(&link);
            let result = match intro {
                Some((confirmed, dont_show_again)) => {
                    shelbi_app::zen::apply_intro(&project, link, confirmed, dont_show_again)
                }
                None => shelbi_app::zen::toggle(&project, link),
            };
            shelbi_app::zen::report(&project, link, result)
        });
        cx.spawn(async move |this, cx| {
            let message = work.await;
            this.update(cx, |this, cx| {
                // Its project's error log keeps a failure; the status note is
                // about the project on screen.
                if let Some(message) = message.filter(|_| this.shows_key(&key)) {
                    this.flash(message, cx);
                }
                this.request_refresh();
            })
            .ok();
        })
        .detach();
    }

    /// `OpenErrorLog`: open it at once, read and mark the log read off the
    /// UI thread (the sidebar's unread button clears on the next refresh).
    fn open_error_log(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.project.clone();
        self.open_overlay(ActiveOverlay::error_log(project.clone()), window, cx);
        // The read marks are the project's state: its daemon (the far host's,
        // for a remote window) marks them.
        let read = cx.background_executor().spawn({
            let project = project.clone();
            let handle = self.project_handle.clone();
            async move {
                let rows = handle.source.errors().unwrap_or_default();
                let _ = shelbi_app::state_write::write(&project, Some(&handle.link), StateWrite::MarkErrorsRead);
                rows
            }
        });
        cx.spawn(async move |this, cx| {
            let rows = read.await;
            this.update(cx, |this, cx| {
                if let Some(ActiveOverlay::ErrorLog { project: p, viewer, .. }) = &mut this.overlay {
                    if *p == project {
                        *viewer = Some(Viewer::new(rows));
                    }
                }
                this.request_refresh();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// `ConnectTracker`: the Connect to Issue Tracker window for this
    /// window's project (or its open one to the front), on this machine or
    /// through the far link.
    fn open_tracker_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let from = window.window_handle().downcast::<ShelbiWindow>();
        let handle = self.project_handle.clone();
        // After this update, so the flow's first frame isn't nested in ours.
        cx.defer(move |cx| crate::views::tracker_connect::show(handle, from, cx));
    }

    /// The tracker flow wrote a connection: the board reads again, so its
    /// header, menu and cards follow it, and with `watch` it watches for the
    /// import (its first read of the new tracker), which the flow's
    /// Importing step and the board's toast follow. The board is made if
    /// this window hasn't shown it yet, so the import is read either way.
    /// `view_board` (the flow's View board) also brings this window up on
    /// the board.
    pub(crate) fn tracker_connected(
        &mut self,
        view_board: bool,
        watch: Option<Entity<shelbi_app::tracker_connect::ImportWatch>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let issues = match (&self.issues, &watch) {
            (Some(issues), _) => Some(issues.clone()),
            (None, Some(_)) => Some(self.ensure_issues(window, cx)),
            (None, None) => None,
        };
        if let Some(issues) = issues {
            issues.update(cx, |view, cx| {
                if let Some(watch) = watch {
                    view.watch_import(watch, cx);
                }
                view.reload(cx);
            });
        }
        if view_board {
            window.activate_window();
            self.run(CommandKind::ShowView(View::Issues), window, cx);
        }
        cx.notify();
    }

    /// `AddProject`: the Add Project wizard's window (or the open one to
    /// the front). This window is where a created project opens.
    fn open_add_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let from = window.window_handle().downcast::<ShelbiWindow>();
        // After this update, so the wizard's first frame isn't nested in ours.
        cx.defer(move |cx| crate::views::add_project::show(Origin::Workspace, from, cx));
    }

    /// A project the Add Project wizard created: this window comes up on its
    /// Orchestrator. Settings or a review open over the old project don't
    /// follow the switch, and nothing saved for the id is restored (the
    /// caller has cleared the catalog's copy). Already showing it (a window
    /// just opened on it, or an earlier Okay), it lands on the Orchestrator
    /// all the same.
    pub(crate) fn project_added(&mut self, slug: &str, window: &mut Window, cx: &mut Context<Self>) {
        window.activate_window();
        self.flash(format!("Created project {slug}."), cx);
        self.settings_over_review = false;
        if !matches!(self.route, Route::View) {
            self.set_route(Route::View);
        }
        if self.shows(slug) {
            self.adopt_view_state(ProjectViewState::default());
            cx.notify();
        } else {
            self.switch_to(slug, window, cx);
        }
    }

    /// `LoadReview`: open a review task. Already shown, it just takes focus;
    /// otherwise the load flow ([`ReviewLoader`]) resolves it off the UI
    /// thread and opens it, or asks which free slot to load it onto.
    fn load_review(&mut self, task_id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.shown_review(cx).as_deref() == Some(task_id.as_str()) {
            self.arrive(window, cx);
            self.focus_main_view(window, cx);
            return;
        }
        // A queued issue waiting on a bump (or whose bump failed): say so, and
        // offer to stop it (or pick again), rather than asking for a slot.
        if let Some(note) = self.model.bump_for(&task_id) {
            let dialog = shelbi_app::review::bump_dialog(note);
            self.open_overlay(ActiveOverlay::review_bump(task_id, dialog), window, cx);
            return;
        }
        if self.shown_result(cx).as_deref() == Some(task_id.as_str()) {
            self.arrive(window, cx);
            self.focus_main_view(window, cx);
            return;
        }
        let step = self.review_loader.open(&task_id);
        // A result issue opens its card in the main area, the sidebar
        // staying: no review panel to push in while it resolves.
        if self.review_row(&task_id).is_none_or(|r| r.result.is_none()) {
            self.open_review_pending(&task_id, window, cx);
        }
        self.run_load_step(step, window, cx);
    }

    /// Stop `task`'s pending bump (or dismiss its failure) on the hub, off the
    /// UI thread; changes nothing else. The row's note drops at once.
    fn stop_bump(&mut self, task: &str, cx: &mut Context<Self>) {
        let Some(note) = self.model.bump_for(task).cloned() else {
            return;
        };
        self.model.review_bumps.retain(|b| b.task_id != task);
        let (ops, project, t) = (self.review_ops(), self.project.clone(), task.to_string());
        let workspace = note.workspace.clone();
        let cancel = cx.background_executor().spawn(async move {
            ops.session_op(&project, &t, shelbi_app::ReviewSessionOp::CancelBump { workspace })
        });
        cx.spawn(async move |this, cx| {
            if let Err(e) = cancel.await {
                this.update(cx, |this, cx| {
                    this.show_toast(Some(shelbi_app::toast::Toast::error(format!("Couldn't stop waiting: {e}"))), cx)
                })
                .ok();
            }
        })
        .detach();
        if note.is_waiting() {
            self.show_toast(Some(shelbi_app::toast::Toast::info(format!("Stopped waiting for {}.", note.workspace))), cx);
        }
        cx.notify();
    }

    /// Carry out one step of the review load flow; the blocking ones run on
    /// the background executor and feed their result back into the flow.
    fn run_load_step(&mut self, step: LoadStep, window: &mut Window, cx: &mut Context<Self>) {
        match step {
            LoadStep::None => {}
            LoadStep::Resolve(task) => {
                let (ops, project, t) = (self.review_ops(), self.project.clone(), task.clone());
                let resolve = cx.background_executor().spawn(async move { ops.resolve(&project, &t) });
                cx.spawn_in(window, async move |this, cx| {
                    let result = resolve.await;
                    this.update_in(cx, |this, window, cx| {
                        let step = this.review_loader.resolved(&task, result);
                        this.run_load_step(step, window, cx);
                    })
                    .ok();
                })
                .detach();
            }
            LoadStep::Open(info) => self.open_review(*info, window, cx),
            LoadStep::OpenResult(info) => self.open_result(*info, window, cx),
            // A review a switch reopened that would need a prompt (it left
            // its slot meanwhile): back out quietly instead.
            LoadStep::AskSlot { task, .. } | LoadStep::NoSlots { task, .. }
                if self.quiet_review.as_deref() == Some(task.as_str()) =>
            {
                self.quiet_review = None;
                self.review_loader.cancel(&task);
                self.abandon_pending_review(window, cx);
            }
            // Every review slot: a free one loads, an occupied one bumps
            // (`bump-queued-review`).
            LoadStep::AskSlot { task, title, slots } => {
                self.open_overlay(ActiveOverlay::review_confirm(task, title, slots), window, cx);
            }
            // The overlay's "No review workspace is configured." report.
            LoadStep::NoSlots { task, title } => {
                self.open_overlay(ActiveOverlay::review_confirm(task, title, Vec::new()), window, cx)
            }
            LoadStep::Bump { task, title, slot } => {
                self.status = Some(format!("Bumping {task} onto {slot}…").into());
                let (ops, project) = (self.review_ops(), self.project.clone());
                let (t, workspace) = (task.clone(), slot.clone());
                let bump = cx.background_executor().spawn(async move { ops.bump(&project, &t, &workspace) });
                cx.spawn_in(window, async move |this, cx| {
                    let result = bump.await;
                    this.update_in(cx, |this, window, cx| {
                        let loaded = matches!(result, Ok(shelbi_app::review::Bumped::Loaded));
                        let step = this.review_loader.bumped(&task, &title, &slot, result);
                        this.status = (loaded && this.review_loader.pending() == Some(task.as_str()))
                            .then(|| format!("Loaded {task}; opening the review…").into());
                        this.run_load_step(step, window, cx);
                        this.request_refresh();
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
            // The slot's agent is mid-turn: the hub swaps once it's idle. Back
            // out of the pending review (the swap never steals the view) and
            // say so; the sidebar row's spinner carries it from here.
            LoadStep::Waiting { message, .. } => {
                self.status = None;
                self.abandon_pending_review(window, cx);
                self.show_toast(Some(shelbi_app::toast::Toast::info(message)), cx);
            }
            LoadStep::Load { task, slot } => {
                self.status = Some(format!("Loading {task} onto {slot}…").into());
                let (ops, project) = (self.review_ops(), self.project.clone());
                let (t, workspace) = (task.clone(), slot.clone());
                let load = cx.background_executor().spawn(async move {
                    ops.session_op(&project, &t, shelbi_app::ReviewSessionOp::Load { workspace })
                });
                cx.spawn_in(window, async move |this, cx| {
                    let result = load.await;
                    this.update_in(cx, |this, window, cx| {
                        let ok = result.is_ok();
                        let step = this.review_loader.loaded(&task, result);
                        // Loaded: the daemon's `ReviewOpened` opens the view,
                        // unless it already has.
                        this.status = (ok && this.review_loader.pending() == Some(task.as_str()))
                            .then(|| format!("Loaded {task}; opening the review…").into());
                        this.run_load_step(step, window, cx);
                        this.request_refresh();
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
            LoadStep::Failed(message) => {
                self.status = None;
                // Back out first: returning to the view clears the banner.
                self.abandon_pending_review(window, cx);
                // A review a switch reopened that's gone says nothing.
                if self.quiet_review.take().is_none() {
                    self.banner = Some(message.into());
                }
            }
        }
        cx.notify();
    }

    /// Open the reject prompt on `id`. It opens at once, and starts from the
    /// comments still unsent on the task when the read comes back (over a relay
    /// for a project on another machine, so not on this thread). If the read
    /// fails it just stays empty: comments mustn't stand in the way of a reject.
    fn ask_reject_reason(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let wrap = crate::views::overlay::review_reject::wrap(cx);
        self.open_overlay(ActiveOverlay::reject_reason(id.clone(), Some(wrap)), window, cx);
        let (project, link) = (self.project.clone(), self.project_handle.link.clone());
        let task = id.clone();
        let read = cx.background_executor().spawn(async move {
            shelbi_app::diff::comment_access(&project, &task, Some(&link)).reject_reason()
        });
        cx.spawn(async move |this, cx| {
            let reason = read.await;
            this.update(cx, |this, cx| match reason {
                Ok(Some(reason)) => {
                    if let Some(overlay) = this.overlay.as_mut() {
                        overlay.fill_reject_reason(&id, &reason);
                        cx.notify();
                    }
                }
                Ok(None) => {}
                Err(e) => tracing::warn!(error = %e, "couldn't read the review's comments"),
            })
            .ok();
        })
        .detach();
    }

    /// A reject landed: the comments its reason carried have been sent. They
    /// are marked in `project` over `link`, the project the reject was made
    /// in and its link: never the tab shown when it lands, which may be
    /// another project's, on another machine.
    fn mark_reject_sent(
        &self,
        link: shelbi_app::source::ProjectLink,
        project: String,
        task: String,
        reason: String,
        cx: &mut Context<Self>,
    ) {
        if !shelbi_app::diff::comments::reason_carries_threads(&reason) {
            return;
        }
        #[cfg(test)]
        if let Some(seam) = &self.mark_sent {
            return seam(&link, &project, &task, &reason);
        }
        cx.background_executor()
            .spawn(async move {
                let access = shelbi_app::diff::comment_access(&project, &task, Some(&link));
                if let Err(e) = access.mark_sent_in(&reason) {
                    tracing::warn!(error = %e, "couldn't mark the rejected comments sent");
                }
            })
            .detach();
    }

    fn reject(&mut self, id: String, reason: String, window: &mut Window, cx: &mut Context<Self>) {
        let m = Mutation::RejectReview {
            project: self.project.clone(),
            id: id.clone(),
            reason,
        };
        self.run_review_mutation(id, m, Decision::Reject, window, cx);
    }

    /// Send a review decision to the daemon off the UI thread. The daemon runs
    /// it (the gated merge for an approve), so it completes even if this app
    /// quits mid-merge. A review being decided on leaves the main area at once
    /// for the view it was opened over: nothing is left to do on it. The
    /// sessions stay until the decision lands, so a refused one can reopen where
    /// it was. Meanwhile [`Self::decisions`] carries the news: a notice over
    /// the main area and a note on the review's row.
    fn run_review_mutation(
        &mut self,
        id: String,
        m: Mutation,
        decision: Decision,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuse_second_decision(&id, cx) {
            return;
        }
        self.decisions.begin(&id, decision);
        if self.shown_result(cx).as_deref() == Some(id.as_str()) {
            self.leave_result(window, cx);
        }
        if self.shown_review(cx).as_deref() == Some(id.as_str()) {
            if let Some(review) = self.review.clone() {
                review.update(cx, |r, cx| r.hide(cx));
            }
            self.leave_review(window, cx);
        }
        let ProjectHandle { source, link } = self.project_handle.clone();
        let (ops, project) = (self.review_ops(), self.project.clone());
        let deciding = self.project_handle.key().clone();
        // A reject's reason, and the link it goes over: once it lands, the
        // comments the reason carried are marked sent there, whichever tab
        // the window shows by then.
        let rejected = match &m {
            Mutation::RejectReview { reason, .. } => Some((link.clone(), reason.clone())),
            _ => None,
        };
        let id_for_state = id.clone();
        #[cfg(test)]
        let seam = self.review_mutation.clone();
        let work = cx.background_executor().spawn(async move {
            #[cfg(test)]
            if let Some(seam) = seam {
                return seam(&m);
            }
            // The issue as its store has it now: the daemon refuses the
            // mutation if another client moved it meanwhile.
            link.mutate(&m, source.issue_state(&id_for_state), &mut |_, _| {})
                .map(|_| ())
                .map_err(|e| e.to_string())
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            this.update_in(cx, |this, window, cx| {
                match result {
                    // The window switched projects meanwhile: only the sessions
                    // are left to see to.
                    Ok(()) => {
                        if let Some((link, reason)) = rejected {
                            this.mark_reject_sent(link, project.clone(), id.clone(), reason, cx);
                        }
                        if *this.project_handle.key() != deciding {
                            // The window switched projects meanwhile: only the
                            // sessions are left to see to.
                            close_review_sessions(ops, project, id, cx);
                        } else if let Some(decision) = this.decisions.landed(&id) {
                            this.land_decision(&id, decision, window, cx);
                        }
                    }
                    Err(e) => this.decision_refused(&id, decision, &e, cx),
                }
                this.request_refresh();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // --- keyboard ----------------------------------------------------------

    /// The capture phase, ahead of the focused view: while the chat's terminal
    /// holds focus, the global chords are the window's, never the session's
    /// (the terminal would otherwise encode Ctrl+H as a backspace), as the TUI
    /// intercepts them before forwarding a key to a session.
    fn on_capture_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // ⌘` and ⇧⌘`: back through the windows and machines (`places`),
        // ahead of every view, a focused terminal or an open menu included.
        if self.place_key(event, cx) {
            cx.stop_propagation();
            return;
        }
        // Esc ends a tab drag where it began, wherever the keyboard is.
        if event.keystroke.key == "escape" && self.cancel_tab_drag(window, cx) {
            cx.stop_propagation();
            return;
        }
        // The machine switcher's menu takes the keys while it's open, ahead of
        // a terminal, the New tab's list or the chooser.
        if self.switcher.is_open() && self.switcher_key(event, window, cx) {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // An open ⋮ menu's keys, ahead of its pane's: the pane keeps the
        // focus under it.
        if self.pane_menu.is_open() && self.pane_menu_key(event, window, cx) {
            cx.stop_propagation();
            return;
        }
        // Esc closes the image menu, and nothing else (the lightbox under it
        // stays, the Changelog keeps its search).
        if event.keystroke.key == "escape" && self.close_image_menu(cx) {
            cx.stop_propagation();
            return;
        }
        if event.keystroke.key == "escape" && self.close_sim_pill_menu(cx) {
            cx.stop_propagation();
            return;
        }
        if !self.chat_focused(window, cx) {
            return;
        }
        let Some(chord) = chord_from_keystroke(&event.keystroke) else {
            return;
        };
        // The diff's keys win while it has the keyboard (its `Ctrl-p` over the
        // palette chord); Ctrl+Space and ⌘K still reach the window.
        if self.diff_wants(chord, window, cx) {
            return;
        }
        if takes_from_terminal(&self.keymaps, chord) || self.takes_vertical_focus(chord, window, cx) {
            self.on_key_down(event, window, cx);
        }
    }

    /// Whether the built-in diff has the keyboard and wants this key.
    fn diff_wants(&self, chord: shelbi_state::keymap::KeyChord, window: &Window, cx: &App) -> bool {
        let review = self.review.as_ref().filter(|r| r.read(cx).is_shown());
        let workspace = self.workspace.as_ref().filter(|w| w.read(cx).is_shown());
        review
            .and_then(|r| r.read(cx).diff_with_focus(window, cx))
            .or_else(|| workspace.and_then(|w| w.read(cx).diff_with_focus(window, cx)))
            .is_some_and(|diff| diff.read(cx).wants_key(chord, cx))
    }

    /// The direction `chord` moves the focus in: `keys.yaml`'s focus keys
    /// (Ctrl+H, J, K and L by default) and Linux's Ctrl+Shift+H.
    fn focus_direction(&self, chord: shelbi_state::keymap::KeyChord) -> Option<shelbi_app::panes::Direction> {
        if crate::keys::focus_sidebar_chord() == Some(chord) {
            return Some(shelbi_app::panes::Direction::Left);
        }
        self.keymaps.global.dispatch(chord).and_then(shelbi_app::panes::focus_keys::direction)
    }

    /// Carry out a focus key, Ctrl+H, J, K or L (`focus_keys::step`): to the
    /// pane that way, else Ctrl+H to the sidebar's column and Ctrl+L from it
    /// back to the pane last focused. Moving into the main pane while a
    /// review or workspace is open lands on its content. False when the key
    /// isn't Shelbi's here (Ctrl+J or Ctrl+K without stacked panes, from the
    /// sidebar, or in a text field; in a shell tab, which has no sidebar,
    /// Ctrl+H or Ctrl+L with no pane beside), so it goes on as any other key.
    pub(crate) fn focus_key(
        &mut self,
        dir: shelbi_app::panes::Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use shelbi_app::panes::focus_keys::{self, FocusStep};
        use shelbi_app::panes::Direction;
        let vertical = matches!(dir, Direction::Up | Direction::Down);
        // Settings steps between its sidebar and its page, as it did.
        if matches!(self.route, Route::Settings(_)) {
            match dir {
                Direction::Left => self.focus_sidebar(window, cx),
                Direction::Right => self.focus_main(window, cx),
                Direction::Up | Direction::Down => return false,
            }
            return true;
        }
        // A text field's Ctrl+J and Ctrl+K are its own (Ctrl+K deletes to the
        // end of the line).
        if vertical && text_has_keys(window) {
            return false;
        }
        let in_column = self.focus_in_column(window, cx);
        let step = match self.shown_panes() {
            Some(set) => focus_keys::step(&set.layout, in_column, dir),
            None => focus_keys::step(&shelbi_app::panes::Layout::project(), in_column, dir),
        };
        match step {
            FocusStep::Pass => return false,
            // At the right edge Ctrl+L still hands the keys back to what has
            // focus, as it always did (a view that lost them gets them back).
            FocusStep::Stay if dir == Direction::Right => self.focus_main(window, cx),
            FocusStep::Stay => {}
            FocusStep::Column => {
                // A review's or workspace's panel belongs to the main pane.
                if matches!(self.route, Route::Review) || self.column.target() == Occupant::Workspace {
                    if let Some(set) = self.shown_panes_mut() {
                        if let Some(main) = set.layout.main_pane().cloned() {
                            set.layout.focus_pane(&main);
                        }
                    }
                }
                self.focus_sidebar(window, cx);
            }
            FocusStep::Pane(id) => self.focus_pane_by_key(&id, dir, window, cx),
        }
        true
    }

    /// Whether the keyboard is in the sidebar's column: the sidebar, or the
    /// Documentation's column (its Search, tree or a name being edited), or
    /// the review's or workspace's panel standing in it (with the main pane
    /// focused in the layout: a split pane's keys are that pane's).
    fn focus_in_column(&self, window: &Window, cx: &App) -> bool {
        if self.client.focus() == Focus::Sidebar {
            return true;
        }
        // Its Search and its tree have the keyboard themselves, so whichever
        // pane the layout has focused says nothing: a click in the column
        // leaves that as it was.
        if self.column.target() == Occupant::Docs {
            return !self.collapsed && self.docs.as_ref().is_some_and(|d| d.read(cx).column_has_keys(window, cx));
        }
        if !self.shown_panes().is_none_or(|set| set.main_focused()) {
            return false;
        }
        if matches!(self.route, Route::Review) {
            return self.review.as_ref().is_some_and(|r| r.read(cx).panel_focused(window));
        }
        match self.column.target() {
            Occupant::Workspace => self.workspace.as_ref().is_some_and(|w| w.read(cx).panel_focused(window)),
            _ => false,
        }
    }

    /// Note, once a frame, whether the Documentation's column has the
    /// keyboard ([`Self::docs_column_over`]). What floats over the regions
    /// has it for a while and changes nothing.
    fn note_docs_column(&mut self, window: &Window, cx: &App) {
        if self.column.target() != Occupant::Docs || self.keys_in_use(window, cx) {
            return;
        }
        let over = self.shown_panes().map(|set| set.layout.focused().clone());
        self.docs_column_over = over.filter(|_| self.focus_in_column(window, cx));
    }

    /// Whether the Documentation's column had the keyboard last, over the
    /// pane still focused in the layout.
    fn docs_column_kept(&self) -> bool {
        self.column.target() == Occupant::Docs
            && !self.collapsed
            && self.docs_column_over.is_some()
            && self.docs_column_over.as_ref() == self.shown_panes().map(|set| set.layout.focused())
    }

    /// A focus key's move to pane `id`: a neighbor, or from the sidebar's
    /// column the pane last focused. The main pane of a review or workspace
    /// hands the keys to its content; when nothing there is live yet, a move
    /// right goes on to the pane beside it.
    fn focus_pane_by_key(
        &mut self,
        id: &shelbi_app::panes::PaneId,
        dir: shelbi_app::panes::Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_rename(window, cx);
        let mut main = true;
        if let Some(set) = self.shown_panes_mut() {
            set.close_confirm = None;
            set.layout.focus_pane(id);
            main = set.layout.main_pane() == Some(id);
        }
        self.docs_column_over = None;
        self.client.focus_main();
        if main {
            let content = self.focus_main_content(window, cx);
            if content == Some(false) && dir == shelbi_app::panes::Direction::Right {
                if let Some(set) = self.shown_panes_mut() {
                    if let Some(next) = set.layout.neighbour(dir) {
                        set.layout.focus_pane(&next);
                    }
                }
            }
        }
        self.focus_main_view(window, cx);
        cx.notify();
    }

    /// Whether Ctrl+J or Ctrl+K (`chord`) is Shelbi's from a focused
    /// terminal: only between stacked panes (`focus_keys`). On Linux a
    /// terminal keeps every plain Ctrl key, these two included.
    fn takes_vertical_focus(&self, chord: shelbi_state::keymap::KeyChord, window: &Window, cx: &App) -> bool {
        use shelbi_app::panes::focus_keys::{self, FocusStep};
        if !crate::keys::MAC && chord.mods == shelbi_state::keymap::Mods::CONTROL {
            return false;
        }
        let Some(dir) = self.keymaps.global.dispatch(chord).and_then(focus_keys::direction) else {
            return false;
        };
        if !matches!(dir, shelbi_app::panes::Direction::Up | shelbi_app::panes::Direction::Down)
            || matches!(self.route, Route::Settings(_))
        {
            return false;
        }
        let Some(set) = self.shown_panes() else {
            return false;
        };
        focus_keys::step(&set.layout, self.focus_in_column(window, cx), dir) != FocusStep::Pass
    }

    /// Move keyboard focus to the sidebar (the `focus_sidebar` chord).
    fn focus_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.route, Route::Review) {
            // The review panel holds the sidebar's column: it takes the keys
            // (the main area's, in the window's focus model).
            if let Some(review) = self.review.clone() {
                self.client.focus_main();
                review.update(cx, |r, cx| r.focus_panel(window, cx));
            }
        } else if self.column.target() == Occupant::Workspace {
            // Likewise the workspace panel.
            if let Some(ws) = self.workspace.clone() {
                self.client.focus_main();
                ws.update(cx, |w, cx| w.focus_panel(window, cx));
            }
        } else if self.column.target() == Occupant::Docs && !self.collapsed {
            // And the Documentation's Search or tree. The pane focused last
            // stays the layout's, for Ctrl+L.
            if let Some(docs) = self.docs.clone() {
                self.client.focus_main();
                docs.update(cx, |docs, cx| docs.focus_column(window, cx));
            }
        } else if !self.collapsed {
            self.client.focus_sidebar();
            if self.column.target() == Occupant::Settings {
                self.light_settings_sidebar();
            }
            // Take keys back from a main view that holds focus.
            self.focus_handle.focus(window, cx);
        }
        cx.notify();
    }

    /// Move keyboard focus to the main area (the `focus_main` chord).
    fn focus_main(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_rename(window, cx);
        self.client.focus_main();
        self.docs_column_over = None;
        match self.settings_page(cx) {
            // The page, whichever side had the keys.
            Some(view) => view.update(cx, |v, cx| v.focus_control(window, cx)),
            // The Documentation's content, not its Search or tree.
            None if self.column.target() == Occupant::Docs && self.main_has_pane_focus() => {
                self.focus_main_content(window, cx);
            }
            None => self.focus_main_view(window, cx),
        }
        cx.notify();
    }

    // --- menus -------------------------------------------------------------

    /// A menu item: a registry command runs exactly as the palette runs it.
    fn menu_invoke(&mut self, invoke: &menus::MenuInvoke, window: &mut Window, cx: &mut Context<Self>) {
        use menus::tree::{AppCommand, MenuAction};
        // Contact Us and Connect to Remote Session are modal like a
        // workspace dialog: ⌘W cancels them, the rest wait (their own menu
        // items included: they're already open).
        if self.feedback.is_some() || self.sim_setup.is_some() || self.new_task.is_some() || self.connect.is_some() {
            match &invoke.target {
                MenuAction::App(AppCommand::CloseWindow) => self.dismiss_dialog(cx),
                MenuAction::App(AppCommand::Minimize) => window.minimize_window(),
                MenuAction::App(AppCommand::Zoom) => window.zoom_window(),
                // About and Acknowledgements are their own windows: they open
                // over a modal too; every other registry command waits.
                MenuAction::Command(id) => {
                    menus::run_windowless_command(id, cx);
                }
                MenuAction::App(AppCommand::Settings | AppCommand::CommandPalette) => {}
                MenuAction::App(other) => {
                    menus::run_app_command(*other, cx);
                }
            }
            return;
        }
        // A workspace dialog is modal: ⌘W closes it (discarding its draft);
        // the menus' commands wait until it's gone.
        if let Some((dialog, _)) = &self.pool_dialog {
            match &invoke.target {
                MenuAction::App(AppCommand::CloseWindow) => dialog.update(cx, |d, cx| d.dismiss(cx)),
                MenuAction::App(AppCommand::Minimize) => window.minimize_window(),
                MenuAction::App(AppCommand::Zoom) => window.zoom_window(),
                // About and Acknowledgements are their own windows: they open
                // over a modal too; every other registry command waits.
                MenuAction::Command(id) => {
                    menus::run_windowless_command(id, cx);
                }
                MenuAction::App(AppCommand::Settings | AppCommand::CommandPalette) => {}
                MenuAction::App(other) => {
                    menus::run_app_command(*other, cx);
                }
            }
            return;
        }
        match &invoke.target {
            MenuAction::Command(id) => {
                // The palette closes before running its entry; so does a menu
                // pick made with an overlay up.
                let over = self.overlay.is_some();
                if over {
                    self.close_overlay(window, cx);
                }
                match CommandKind::from_id(id) {
                    Some(kind) if over => self.run_from_overlay(kind, window, cx),
                    Some(kind) => self.run(kind, window, cx),
                    None => self.banner = Some(format!("Unknown command: {id}").into()),
                }
            }
            MenuAction::App(command) => match command {
                AppCommand::Settings => self.open_settings(None, window, cx),
                AppCommand::NewTab => self.new_tab(window, cx),
                AppCommand::CloseWindow => self.close_window(window, cx),
                AppCommand::Minimize => window.minimize_window(),
                AppCommand::Zoom => window.zoom_window(),
                AppCommand::ToggleSidebar => self.toggle_sidebar(cx),
                AppCommand::CommandPalette => {
                    if self.overlay.is_none() {
                        self.open_palette(window, cx);
                    }
                }
                AppCommand::FocusSidebar => self.focus_sidebar(window, cx),
                AppCommand::FocusMain => self.focus_main(window, cx),
                AppCommand::NextTab => self.step_tab(true, window, cx),
                AppCommand::PreviousTab => self.step_tab(false, window, cx),
                other => {
                    menus::run_app_command(*other, cx);
                }
            },
        }
        cx.notify();
    }

    /// Edit ▸ Paste with an overlay up: type the clipboard into its text.
    fn overlay_paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let multiline = self.overlay.as_ref().is_some_and(ActiveOverlay::takes_newlines);
        if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
            for chord in paste_chords(&text, multiline) {
                if let Some(o) = self.overlay.as_mut() {
                    let event = o.handle_key(chord, &self.keymaps);
                    if event != OverlayEvent::Stay {
                        self.apply_overlay_event(event, window, cx);
                        break;
                    }
                }
            }
        }
        cx.notify();
    }

    /// Edit ▸ Copy with an overlay up: the error log's text, when it shows.
    fn overlay_copy(&mut self, cx: &mut Context<Self>) {
        if let Some(ActiveOverlay::ErrorLog {
            viewer: Some(viewer),
            ..
        }) = &self.overlay
        {
            overlay::error_log::copy(viewer.text(), cx);
            self.flash("Copied the error log.", cx);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let chord = chord_from_keystroke(&event.keystroke);
        tracing::trace!(keystroke = ?event.keystroke, ?chord, focus = ?self.client.focus(), "key down");
        // The terminal font zoom (⌘+ ⌘− ⌘0) is app-wide and no overlay or
        // view binds the chords, so it applies wherever focus is.
        if let Some(step) = chord.as_ref().and_then(font_zoom) {
            TerminalSettings::zoom(step, cx);
            cx.stop_propagation();
            return;
        }
        if self.overlay.is_some() {
            self.overlay_key(event, window, cx);
            return;
        }
        // A workspace dialog is modal: it takes its keys ahead of everything
        // (`WorkspaceDialog::key`), and nothing behind it gets any.
        if self.modal_open() || self.ssh_dialog(cx).is_some() {
            return;
        }
        // A name's field keeps the keyboard from the tab steps: the name
        // being typed stays on its tab. Taken here, so a menu's key
        // equivalent doesn't step either.
        if self.renaming() && chord.is_some_and(|c| crate::keys::tab_step(&self.keymaps, &c).is_some()) {
            cx.stop_propagation();
            return;
        }
        // A name's field takes what's typed in it; only the app's own chords
        // (⌘ ones) go on.
        if self.renaming() && !crate::keys::is_app(&event.keystroke.modifiers) {
            return;
        }
        let Some(chord) = chord else {
            return;
        };
        // File ▸ New Window and New Tab, ahead of a focused terminal or the
        // chooser.
        if is_new_window(&chord) {
            self.run(CommandKind::NewWindow, window, cx);
            cx.stop_propagation();
            return;
        }
        if is_new_tab(&chord) {
            self.new_tab(window, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // View ▸ Switch Machine… (⇧⌘M, Ctrl+Shift+M on Linux), while the
        // switcher shows: it opens the menu, and closes it again (focus back
        // where it was) while open. Without the switcher the key goes on.
        if crate::keys::is_switch_machine(&chord) && self.switcher_shown {
            self.toggle_machine_menu(window, cx);
            cx.stop_propagation();
            return;
        }
        // The New tab's launch screen took its own keys (↑↓, Return) before
        // they got here; the window's chords still work over it, and over a
        // remote tab still opening.
        let settings_alone = self.settings_alone();
        if self.chooser && !self.on_projectless_tab() && !settings_alone {
            if self.chooser_key(chord.code, window, cx) {
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        // The window's own chords, from anywhere in it.
        if let Some(nav) = window_chord(&self.keymaps, &chord) {
            self.nav_chord(nav, window, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        // The tab steps (⇧⌘] and ⇧⌘[ by default), like ⌘1 to ⌘9.
        if let Some(forward) = crate::keys::tab_step(&self.keymaps, &chord) {
            self.step_tab(forward, window, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if crate::keys::opens_palette(&self.keymaps, &chord) {
            self.open_palette(window, cx);
            cx.stop_propagation();
            return;
        }
        // File ▸ Print… (⌘P by default), while something printable has the
        // focus; otherwise the key goes on (a terminal never has it: it
        // prints nothing, so its keys stay its own).
        if self.print_key(&chord, window, cx) {
            cx.stop_propagation();
            return;
        }
        if self.tab_menu.is_open() && self.tab_menu_key(chord.code, window, cx) {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if settings_alone {
            // Ctrl+H and Ctrl+L (Linux's Ctrl+Shift+H too), as below.
            if self.focus_direction(chord).is_some_and(|dir| self.focus_key(dir, window, cx)) || self.settings_side_key(chord, window, cx) {
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        if self.chooser && !self.on_shell_tab() {
            return;
        }
        // The focused pane's ⋮ menu.
        if crate::keys::is_pane_menu(&chord) && self.toggle_pane_menu(window, cx) {
            cx.stop_propagation();
            return;
        }
        // The pane chords (⌘\ to split, ⌥⌘ arrows to move ...), from a
        // terminal too (the capture phase hands them here). A focused text
        // editor claims its own first (the doc editor's ⌘[ and ⌘]). A shell
        // tab splits too.
        if let Some(cmd) = crate::keys::pane_chord(&chord) {
            self.run_pane_command(cmd, window, cx);
            cx.stop_propagation();
            return;
        }
        // Of the rest a shell tab has the focus keys, between its panes: the
        // others are a project's. One that isn't Shelbi's there (nothing on
        // that axis) goes on to the shell.
        if self.chooser {
            if self.panes_show(cx) && self.focus_direction(chord).is_some_and(|dir| self.focus_key(dir, window, cx)) {
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        // Linux's Ctrl+Shift+H, which a terminal never keeps: Ctrl+H's
        // stand-in there, the pane on the left first.
        if crate::keys::focus_sidebar_chord() == Some(chord) {
            self.focus_key(shelbi_app::panes::Direction::Left, window, cx);
            cx.stop_propagation();
            return;
        }
        match self.keymaps.global.dispatch(chord) {
            // Ctrl+H, J, K and L (`focus_keys`): between the panes, the
            // sidebar the leftmost place. Ctrl+J and Ctrl+K go on as any
            // other key where they aren't Shelbi's.
            Some(
                action @ (GlobalAction::FocusSidebar
                | GlobalAction::FocusMain
                | GlobalAction::FocusBelow
                | GlobalAction::FocusAbove),
            ) => {
                let dir = shelbi_app::panes::focus_keys::direction(action).expect("a focus key");
                if self.focus_key(dir, window, cx) {
                    // Ctrl+L's redraw half: the TUI clears and repaints its
                    // terminal; here a fresh frame is all it takes.
                    if action == GlobalAction::FocusMain {
                        window.refresh();
                    }
                    cx.stop_propagation();
                    return;
                }
            }
            Some(GlobalAction::ZenToggle) => {
                self.run(CommandKind::ToggleZen, window, cx);
                cx.stop_propagation();
                return;
            }
            // Where no session shows (the board, Settings) the key goes on
            // as any other.
            Some(GlobalAction::SwitchProvider) => {
                if self.open_shown_session_switch(window, cx) {
                    cx.stop_propagation();
                    return;
                }
            }
            // Ctrl+C quits the TUI; here it's the terminal's (⌘Q quits). The
            // tab steps were taken above (`keys::tab_step`).
            Some(
                GlobalAction::Quit | GlobalAction::OpenPalette | GlobalAction::NextTab | GlobalAction::PreviousTab,
            )
            | None => {}
            // Taken above while something printable has the focus
            // (`print_key`); elsewhere the key goes on.
            Some(GlobalAction::Print) => {}
        }
        if matches!(self.route, Route::Settings(_)) {
            // The settings sidebar's keys, or the page's while it or a
            // control on it has the focus (a typed `j` is a field's).
            if self.settings_side_key(chord, window, cx) {
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        if self.client.focus() != Focus::Sidebar || self.collapsed || self.panel_in_column() {
            // The main area's views take their own keys once they land; the
            // sidebar takes none while a panel stands in for it.
            return;
        }
        match (self.keymaps.sidebar.dispatch(chord), chord.code) {
            (Some(SidebarAction::NavUp), _) | (_, Key::BackTab) => self.step_selection(false, cx),
            (Some(SidebarAction::NavDown), _) | (_, Key::Tab) => self.step_selection(true, cx),
            (Some(SidebarAction::Activate), _) => self.activate_selection(window, cx),
            (Some(SidebarAction::Refresh), _) => {
                if let Some(feed) = &self._feed {
                    feed.request();
                }
            }
            // The sidebar's `,`, the TUI's Settings key; ⌘, works anywhere.
            (Some(SidebarAction::OpenSettings), _) => self.open_settings(None, window, cx),
            // `q` / Ctrl+C close the TUI; a window closes with ⌘W instead.
            (Some(SidebarAction::Quit), _) | (None, _) => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    // --- rendering ---------------------------------------------------------

    /// The main area, under the tab bar beside the column.
    /// The worker switch panel, when it is the shown session's.
    fn worker_switch_shown(&self, cx: &App) -> Option<Entity<SwitchPanel>> {
        let target = self.shown_worker_session(cx)?;
        self.worker_switch
            .clone()
            .filter(|p| p.read(cx).target().workspace() == target.workspace() && p.read(cx).project() == self.project_handle.key())
    }

    /// The main area, on `theme`: its surface as the focus leaves it. A
    /// split tab's other panes are each on their own of `surfaces`.
    fn render_main(&self, theme: &Theme, surfaces: &Surfaces, cx: &mut Context<Self>) -> impl IntoElement {
        // The board's detail over the main area, or the one just closed
        // there sliding back out (unless the board itself shows now).
        let board_shown = matches!(self.route, Route::View) && matches!(self.client.view(), View::Issues);
        let detail_over = self.issues.clone().filter(|issues| {
            let v = issues.read(cx);
            (self.detail_over.is_some() && v.is_floating()) || (!board_shown && v.closing_over())
        });
        let body = match &self.route {
            // An editor in the page's place works from the window's focus.
            Route::Settings(view) if view.read(cx).editing() => div().size_full().child(view.clone()).into_any_element(),
            Route::Settings(view) => div()
                .id("settings-page")
                .relative()
                .size_full()
                // The page's own focus covers it: a press on it that no
                // control takes gives it the keys.
                .track_focus(&gpui::Focusable::focus_handle(view.read(cx), cx))
                .child(view.clone())
                // What hides the page under it from the mouse (the search
                // pinned to its top, the form bar, a disabled control) is
                // the page too.
                .child(div().absolute().inset_0().on_any_mouse_down(cx.listener(|_, _, window, cx| {
                    cx.defer_in(window, |this, window, cx| this.pressed_settings_page(window, cx));
                })))
                .into_any_element(),
            Route::Result => div()
                .flex()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .children(self.result_review.clone())
                .into_any_element(),
            Route::Review => div()
                .relative()
                .flex()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .children(self.review.clone().map(|r| {
                    let switch = self.worker_switch_shown(cx);
                    r.update(cx, |r, cx| r.render_main(switch.as_ref(), cx))
                }))
                .children(self.worker_switch_shown(cx))
                .into_any_element(),
            // Every view draws natively; a view whose entity isn't built yet
            // (the first frame after routing) draws its header alone.
            Route::View => {
                let view = self.client.view();
                let content = match view {
                    View::Issues => self.issues.clone().map(|v| v.into_any_element()),
                    View::Changelog => self.changelog.clone().map(|v| v.into_any_element()),
                    View::Docs => self.docs.clone().map(|w| w.update(cx, |w, cx| w.render_main(cx))),
                    View::Activity => self.activity.clone().map(|v| v.into_any_element()),
                    View::Machines => self.machines.clone().map(|v| v.into_any_element()),
                    View::Jobs | View::Reminders => self.jobs_reminders.clone().map(|v| v.into_any_element()),
                    View::Session(_) if is_chat(view) => match &self.onboarding {
                        Some(onboarding) => Some(
                            PaneHeader::page(view)
                                .over(onboarding.clone(), theme, cx)
                                .into_any_element(),
                        ),
                        // Its header names the provider; the panel that
                        // switches it opens over the session.
                        None => self.chat.clone().map(|v| {
                            agent_header(self.orch_switch.as_ref(), sidebar::nav_name(view), theme, cx)
                                .over(v, theme, cx)
                                .children(self.orch_switch.clone())
                                .into_any_element()
                        }),
                    },
                    // A working workspace: its agent's provider in its
                    // header, the panel over the panes while open.
                    View::Session(_) => self.workspace.clone().map(|w| {
                        div()
                            .relative()
                            .flex()
                            .flex_1()
                            .min_h_0()
                            .min_w_0()
                            .child({
                                let switch = self.worker_switch_shown(cx);
                                w.update(cx, |w, cx| w.render_main(switch.as_ref(), cx))
                            })
                            .children(self.worker_switch_shown(cx))
                            .into_any_element()
                    }),
                };
                let content = content.unwrap_or_else(|| PaneHeader::page(view).over(div(), theme, cx).into_any_element());
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(content)
                    .into_any_element()
            }
        };
        let body = self.over_job_pills(body, theme, cx);
        // A split tab lays the main pane's view out among its others; a tab
        // of one pane is the view as it always was.
        let body = match self.shown_panes() {
            Some(set) => match self.pane_home() {
                Some(at) => crate::panes::render::render(
                    set,
                    &at,
                    body,
                    &self.model,
                    surfaces,
                    &self.pane_menu,
                    // Over a split pane, not the main one: that is in `body`.
                    &|id| self.job_panel_over(Some(id)),
                    &self.surface.track,
                    self.lifted_pane().as_ref(),
                    cx.background_executor().now(),
                    cx,
                ),
                None => body,
            },
            None => body,
        };
        // The notices along the foot, under the screen: the session lost,
        // a newer release, the status, the banner and the review decisions.
        // A band is tinted by what it says, and shaped by where it is: in
        // the card, or under a split tab's panes.
        let laid_out = self.panes_lay_out();
        let update = cx.try_global::<UpdateState>().and_then(|u| u.visible().cloned());
        let decisions = self.decisions.notices();
        let missing = self.missing_line();
        let count = [self.model.session_lost.is_some(), update.is_some(), self.status.is_some(), self.open_failure().is_some(), missing.is_some(), self.banner.is_some()]
            .into_iter()
            .filter(|shown| *shown)
            .count()
            + decisions.len();
        let shape = |ix: usize| match (laid_out, ix + 1 == count) {
            (true, _) => BandShape::Lone,
            (false, true) => BandShape::Foot,
            (false, false) => BandShape::Plain,
        };
        let notice = |text: SharedString, hue: Hue, ix: usize| {
            style::notice_band(theme.opaque().hue(hue).1, theme)
                .band(shape(ix))
                .child(div().min_w_0().child(text))
        };
        let mut bands: Vec<gpui::AnyElement> = Vec::with_capacity(count);
        if let Some(lost) = self.model.session_lost.clone() {
            bands.push(notice(lost.into(), Hue::Red, bands.len()).into_any_element());
        }
        // A newer release (platform::update).
        if let Some(update) = update {
            bands.push(update_view::render_update_bar(&update, shape(bands.len()), theme, |_, cx| {
                cx.global_mut::<UpdateState>().dismissed = true;
                cx.refresh_windows();
            }));
        }
        if let Some(status) = self.status.clone() {
            bands.push(notice(status, Hue::Neutral, bands.len()).into_any_element());
        }
        // The shown project didn't open: why, and another try.
        if let Some(why) = self.open_failure() {
            let line = format!("{} didn’t open: {why}", self.model.project_label);
            let retry = style::xsmall_button("open-again", "Try Again", theme)
                .debug_selector(|| "open-again".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.open_project(cx);
                    cx.notify();
                }));
            bands.push(
                notice(line.into(), Hue::Yellow, bands.len())
                    .debug_selector(|| "open-failed".into())
                    .child(div().flex_none().ml_4().child(style::band_button(retry, theme)))
                    .into_any_element(),
            );
        }
        // What a window on a machine with another Shelbi opened without.
        if let Some(line) = missing {
            let dismissed = line.clone();
            bands.push(
                notice(line, Hue::Neutral, bands.len())
                    .debug_selector(|| "missing-features".into())
                    .child(style::band_icon_button("dismiss-missing-features", icons::X_MARK, theme).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.missing_dismissed = Some(dismissed.clone());
                            cx.notify();
                        }),
                    ))
                    .into_any_element(),
            );
        }
        if let Some(message) = self.banner.clone() {
            bands.push(
                notice(message, Hue::Yellow, bands.len())
                    .debug_selector(|| "banner".into())
                    .child(style::band_icon_button("dismiss-banner", icons::X_MARK, theme).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.banner = None;
                            cx.notify();
                        },
                    )))
                    .into_any_element(),
            );
        }
        // The review decisions on their way, and the ones refused: a
        // refused review reopens from here, loaded on its slot as it was.
        for n in decisions.iter() {
            let ix = bands.len();
            let task = n.task.clone();
            let selector = format!("decision-notice-{task}");
            let Some(error) = &n.failure else {
                bands.push(
                    notice(n.decision.working(&task).into(), Hue::Neutral, ix)
                        .debug_selector(move || selector)
                        .into_any_element(),
                );
                continue;
            };
            let line = n.decision.failed_on(&task, error);
            let reopen = {
                let task = task.clone();
                style::xsmall_button(format!("reopen-review-{task}"), "Reopen", theme).on_click(cx.listener(
                    move |this, _, window, cx| this.perform(HostCall::LoadReview(task.clone()), window, cx),
                ))
            };
            let dismiss = style::band_icon_button(format!("dismiss-decision-{task}"), icons::X_MARK, theme).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.decisions.dismiss(&task);
                    cx.notify();
                }),
            );
            bands.push(
                notice(line.into(), Hue::Yellow, ix)
                    .debug_selector(move || selector)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_none()
                            .items_center()
                            .gap_2()
                            .ml_4()
                            .child(style::band_button(reopen, theme))
                            .child(dismiss),
                    )
                    .into_any_element(),
            );
        }
        // The main area is the window's card while it has the keyboard and
        // one pane (a split tab's panes each say for themselves, and a
        // full-window editor has a titlebar over its card).
        let is_card = !laid_out && !self.editing_workflow(cx) && surfaces.pane_is_card(true);
        div()
            .debug_selector(|| "main-area".into())
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            // A flex item defaults to its content's width; the board's columns
            // must scroll inside the main area, not widen it.
            .min_w_0()
            .overflow_hidden()
            .h_full()
            .when(laid_out, |main| main.gap(px(card::GAP)))
            .when(!laid_out && !self.editing_workflow(cx), |main| main.child(motion::probe(&self.surface.track, card::MAIN)))
            .when(is_card, |main| main.child(card::here()))
            .child(body)
            .children(bands)
            // The task detail over the Review or Workspace screen: the board
            // draws it, sized to the main area as it is over the board.
            .when_some(detail_over, |main, issues| main.child(issues))
            // The toast floats over all of it, painted only.
            .when_some(self.toast_showing(cx), |main, toast| {
                main.child(crate::views::toast::render(&toast, theme))
            })
    }

    /// The toast to paint now, if one is up. Its timer takes it down; the
    /// lifetime check covers a frame drawn before that lands. Both are on the
    /// executor's clock, so a slow machine can't take a test's toast down.
    fn toast_showing(&self, cx: &App) -> Option<shelbi_app::toast::Toast> {
        self.toast.current(cx.background_executor().now()).cloned()
    }
}

/// Whether `view` is the orchestrator chat.
/// What the main area showed at the last frame, for Switch Provider
/// ([`ShelbiWindow::shown_switch`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ShownSwitch {
    /// The worker session shown (a workspace's agent, a review's).
    worker: Option<shelbi_app::command::SessionSwitchItem>,
    /// The Orchestrator view shows.
    orchestrator: bool,
}

fn is_chat(view: &View) -> bool {
    matches!(view, View::Session(name) if name == "orch")
}

/// The workspace `view` shows, when it is a workspace's session.
fn workspace_name(view: &View) -> Option<&str> {
    match view {
        View::Session(name) if name != "orch" => Some(name),
        _ => None,
    }
}

/// A sidebar row by what it opens (`view:tasks`, `workspace:alpha`,
/// `review:T-1`, `machine:hub`): how a project's saved selection names it.
fn row_key(target: &SidebarTarget) -> String {
    match target {
        SidebarTarget::View(view) => format!("view:{}", view.as_view_id()),
        SidebarTarget::Workspace(name) => format!("workspace:{name}"),
        SidebarTarget::Review(task) => format!("review:{task}"),
        SidebarTarget::Machine(name) => format!("machine:{name}"),
    }
}

/// Whether the window takes `chord` away from a focused terminal: the focus
/// moves (Ctrl+H / Ctrl+L by default), the Zen toggle (Option+Z), every
/// palette chord (the configured one plus the reserved Ctrl+Space and Cmd+K),
/// New Window (⌘⇧N), the terminal font zoom (⌘+ ⌘− ⌘0), and the window's
/// chords (⌘O ⌘I ⌘L ⌘D, ⌘1 to ⌘9 for the tabs, ⌃1 to ⌃9 for the sidebar's
/// rows). Everything else is the session's.
///
/// On Linux a terminal keeps every plain Ctrl chord (Ctrl+H, Ctrl+L, Ctrl+P,
/// Ctrl+Space are the program's there): `keys.yaml`'s Ctrl chords work
/// everywhere else, and the window's Ctrl+Shift chords stand in for them
/// over a terminal (Ctrl+Shift+H to the sidebar, Ctrl+Shift+K for the
/// palette). The app chords are Ctrl+Shift (Ctrl+Shift+N, Ctrl+Shift+1 ...)
/// and the rows Alt+1 to Alt+9.
///
/// Ctrl+J and Ctrl+K aren't here: they are taken only between stacked panes
/// ([`ShelbiWindow::takes_vertical_focus`]).
fn takes_from_terminal(keymaps: &Keymaps, chord: shelbi_state::keymap::KeyChord) -> bool {
    // The tab steps. Linux's Ctrl+PageDown and Ctrl+Tab are no program's
    // Ctrl key but terminal emulators' own tab keys, so a terminal gives
    // them up too; a Ctrl+letter bound to a step stays the terminal's.
    let tab_step = crate::keys::tab_step(keymaps, &chord).is_some();
    if tab_step && !matches!(chord.code, shelbi_state::keymap::Key::Char(_)) {
        return true;
    }
    if !crate::keys::MAC && chord.mods == shelbi_state::keymap::Mods::CONTROL {
        return false;
    }
    crate::keys::focus_sidebar_chord() == Some(chord) || matches!(
        keymaps.global.dispatch(chord),
        Some(
            GlobalAction::FocusSidebar
                | GlobalAction::FocusMain
                | GlobalAction::ZenToggle
                | GlobalAction::SwitchProvider
        )
    ) || crate::keys::opens_palette(keymaps, &chord)
        || is_new_window(&chord)
        || is_new_tab(&chord)
        || font_zoom(&chord).is_some()
        || window_chord(keymaps, &chord).is_some()
        || tab_step
        || crate::keys::pane_chord(&chord).is_some()
        || crate::keys::is_pane_menu(&chord)
}

/// Whether a text field has the keyboard: a gpui-kit input or a document
/// editor (its find and link fields too), by the key contexts on the focus's
/// path.
fn text_has_keys(window: &Window) -> bool {
    const TEXT: [&str; 4] = ["Input", "DocEditor", "DocFind", "DocLinkPrompt"];
    window.context_stack().iter().any(|c| TEXT.iter().any(|name| c.contains(name)))
}

/// [`nav_chord`], except that a row chord (⌃1 to ⌃9) a user's `keys.yaml`
/// binds in the global or sidebar keys stays theirs.
fn window_chord(keymaps: &Keymaps, chord: &shelbi_state::keymap::KeyChord) -> Option<NavChord> {
    nav_chord(chord).filter(|nav| {
        !matches!(nav, NavChord::Row(_))
            || (keymaps.global.dispatch(*chord).is_none() && keymaps.sidebar.dispatch(*chord).is_none())
    })
}

/// The palette-open chord as the header rows' Search names it (`⌘K` by default):
/// the [`crate::views::palette::hint_chord`].
fn palette_chord(keymaps: &Keymaps) -> String {
    crate::views::palette::hint_chord(keymaps)
}

impl OverlayHost for ShelbiWindow {
    fn overlay_mut(&mut self) -> Option<&mut ActiveOverlay> {
        self.overlay.as_mut()
    }

    fn overlay_event(&mut self, event: OverlayEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_overlay_event(event, window, cx);
    }

    fn open_image_menu(
        &mut self,
        source: shelbi_app::changelog::ImageSource,
        at: gpui::Point<gpui::Pixels>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_image_menu(source, at, cx);
    }
}

/// A window test's stand-in for the daemon's answer to a review decision.
#[cfg(test)]
type ReviewMutation = Arc<dyn Fn(&Mutation) -> Result<(), String> + Send + Sync>;

/// A window test's stand-in for marking a landed reject's comments sent: the
/// link, project, task and reason it would mark them with.
#[cfg(test)]
type MarkSent = Arc<dyn Fn(&shelbi_app::source::ProjectLink, &str, &str, &str)>;

/// Ask the daemon to end review `task`'s content sessions, off the UI thread.
fn close_review_sessions(ops: Arc<dyn ReviewOps>, project: String, task: String, cx: &mut App) {
    cx.background_executor()
        .spawn(async move {
            if let Err(e) = ops.session_op(&project, &task, shelbi_app::ReviewSessionOp::Close) {
                tracing::warn!(task = %task, error = %e, "couldn't close the review's sessions");
            }
        })
        .detach();
}

impl SidebarHost for ShelbiWindow {
    fn sidebar_event(&mut self, event: SidebarEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            // A click (the keys' Enter is `activate_selection`).
            SidebarEvent::Activate(ordinal) => {
                if let Some(target) = self.target_at(ordinal) {
                    let task_panel = matches!(target, SidebarTarget::Workspace(_) | SidebarTarget::Review(_));
                    self.activate_target(target, window, cx);
                    if task_panel {
                        self.want_content(cx);
                    }
                }
            }
            SidebarEvent::OpenSearch => self.open_palette(window, cx),
            SidebarEvent::NewTab => self.open_new_tab(window, cx),
            SidebarEvent::SwitchTo(project) => self.select_tab_named(project, window, cx),
            SidebarEvent::CloseTab(project) => {
                self.tab_menu.close((self.clock)());
                if project == NEW_TAB {
                    self.close_new_tab(false, window, cx)
                } else if is_shell_tab(&project) {
                    self.close_shell_tab(&project, window, cx)
                } else {
                    self.confirm_close_project(project, window, cx)
                }
            }
            SidebarEvent::OpenTabMenu(project, place) => {
                self.commit_rename(window, cx);
                self.tab_menu.open(&project, (self.clock)());
                self.tab_menu.focus_before = window.focused(cx);
                self.tab_menu.place = place;
                // Esc reaches the window's keys.
                self.focus_handle.focus(window, cx);
            }
            SidebarEvent::RenameTab(id, place) => {
                // The first click of a double click has selected it already;
                // a menu's Rename leaves the window where it is.
                if place == NamePlace::Tab && !self.tab_menu.is_open() && !self.shows(&id) {
                    self.select_tab_named(id.clone(), window, cx);
                }
                self.begin_rename(&id, place, window, cx)
            }
            SidebarEvent::CancelRename => self.cancel_rename(window, cx),
            SidebarEvent::CloseTabMenu => self.tab_menu.close((self.clock)()),
            SidebarEvent::OpenTabSubmenu => {
                if self.tab_menu.is_open() && !self.move_targets(window, cx).is_empty() {
                    self.tab_menu.open_submenu(None);
                }
            }
            SidebarEvent::CloseTabSubmenu => self.tab_menu.close_submenu(),
            SidebarEvent::MoveTab(project, to) => {
                self.tab_menu.close((self.clock)());
                let me = window.window_handle().window_id();
                cx.defer(move |cx| tab_tearoff_host::move_tab_to(project, me, to, cx));
            }
            SidebarEvent::CloseOtherTabs(project) => {
                self.tab_menu.close((self.clock)());
                if self.tabs.projects().len() > 1 {
                    self.confirm_close_other_projects(project, window, cx)
                }
            }
            SidebarEvent::HoverTab(project, hovered) => {
                if hovered {
                    self.hovered_tab = Some(project);
                } else if self.hovered_tab.as_deref() == Some(project.as_str()) {
                    self.hovered_tab = None;
                }
                cx.notify();
            }
            // A shell's tab doesn't drag: it lives in this window.
            SidebarEvent::DragTab(project) if is_shell_tab(&project) => {}
            SidebarEvent::DragTab(project) => self.tab_drag_started(project, window, cx),
            SidebarEvent::DragTabMoved => self.tab_drag_moved(window, cx),
            SidebarEvent::DropTab => self.tab_drag_dropped(window, cx),
            SidebarEvent::ToggleMachineMenu => {
                if self.switcher.is_open() {
                    self.close_machine_menu(true, window, cx);
                } else {
                    self.open_machine_menu(false, window, cx);
                }
            }
            SidebarEvent::OpenMachineMenuKeys => self.open_machine_menu(true, window, cx),
            SidebarEvent::CloseMachineMenu => self.close_machine_menu(true, window, cx),
            SidebarEvent::LightMachineItem(item) => {
                if !self.switcher.row_menu_open() {
                    self.switcher.light(item);
                }
            }
            SidebarEvent::PickMachine(machine) => self.pick_from_switcher(machine, window, cx),
            SidebarEvent::ConnectFromSwitcher => {
                self.close_machine_menu(false, window, cx);
                self.open_connect(window, cx);
            }
            SidebarEvent::OpenMachineRowMenu(machine) => self.open_machine_row_menu(machine, false, cx),
            SidebarEvent::CloseMachineRowMenu => self.switcher.close_row_menu(),
            SidebarEvent::MachineRowAction(machine, action) => self.machine_row_action(machine, action, window, cx),
            SidebarEvent::ToggleSection(section) => self.toggle_section(section, cx),
            SidebarEvent::ToggleZen => self.run(CommandKind::ToggleZen, window, cx),
            SidebarEvent::OpenErrors => self.run(CommandKind::OpenErrorLog, window, cx),
            SidebarEvent::OpenSettings => self.open_settings(None, window, cx),
            SidebarEvent::SendFeedback => self.run(CommandKind::SendFeedback, window, cx),
            SidebarEvent::Collapse => self.toggle_sidebar(cx),
            SidebarEvent::LeaveSettings => self.leave_settings(window, cx),
            SidebarEvent::ShowSettingsPage(page) => self.show_settings_page(page, cx),
        }
        cx.notify();
    }
}

impl Render for ShelbiWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::frame_trace::draw(window);
        crate::elements::breathing::frame(window, cx);
        let theme = Theme::of(cx);
        let weak = cx.entity().downgrade();
        let content = match &self.boot {
            Boot::Ready(_) => self.render_shell(&theme, window, cx),
            Boot::InFlight(state) => boot_view::render_progress(state, &theme),
            Boot::Failed(failure) => boot_view::render_failure(
                &boot_view::failure_screen(failure),
                &theme,
                move |action, _, cx| {
                    let _ = weak.update(cx, |this, cx| this.screen_action(action, cx));
                },
            ),
        };
        // Every view that shows has rendered by the time this lays out: a
        // Changelog that hasn't was left, and its videos stop.
        let left = self.changelog.clone().filter(|c| c.read(cx).plays_video(cx)).map(|changelog| {
            changelog.update(cx, |c, _| c.before_draw());
            gpui::canvas(move |_, _, cx| changelog.update(cx, |c, cx| c.after_draw(cx)), |_, _, _, _| {})
                .absolute()
                .size_0()
        });
        let content = div().relative().size_full().child(content).children(left);
        window_controls::over(content.into_any_element(), window_controls::Buttons::All, &theme, window)
    }
}

impl ShelbiWindow {
    fn render_shell(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        #[cfg(feature = "visual-check")]
        let render_start = Instant::now();
        let theme = *theme;
        self.title_shell_tab(window, cx);
        // The selected tab's host changed: its views stay closed (only
        // Reopen shows), so nothing below builds or attaches one.
        let host_changed = !self.chooser && self.remote_changed(cx).is_some();
        // The chat attaches the first time the shell paints with it routed
        // (bootstrap has no window to hand it); later changes go through
        // `perform`. Idempotent.
        if !host_changed {
            self.sync_chat(window, cx);
        }
        self.settle_detail_over(cx);
        self.settle_job_panel(window, cx);
        if self.rename.is_some() && !self.renaming() {
            let this = cx.entity().downgrade();
            window.defer(cx, move |window, cx| {
                this.update(cx, |this, cx| this.drop_orphan_rename(window, cx)).ok();
            });
        }
        // A shell tab whose shell exited under something in use closes once
        // that is done with.
        if !self.waiting_shell_tabs(window, cx).is_empty() {
            cx.defer_in(window, |this, window, cx| this.close_waiting_shell_tabs(window, cx));
        }
        // A switch (or a new window): this frame paints the project's
        // sidebar; the next builds its main view and attaches its sessions.
        if let Some(hold) = self.switch_hold.as_mut().filter(|_| !host_changed) {
            if hold.rendered {
                let hold = self.switch_hold.take().expect("held");
                cx.defer_in(window, move |this, window, cx| this.finish_switch(hold, window, cx));
            } else {
                hold.rendered = true;
                crate::frame_trace::request(window, "project-switch");
            }
        }
        let window_width = window.viewport_size().width.as_f32();
        let now = (self.clock)();
        let reduce_motion = (self.reduce_motion)();
        let tab_menu_phase = self.tab_menu.phase(now, reduce_motion);
        if self.tab_menu.animating(now, reduce_motion) {
            crate::frame_trace::request(window, "tab-menu");
        }
        let has_new_tab = self.tabs.contains(NEW_TAB);
        let plus_phase = self.plus_morph.phase(has_new_tab, now, reduce_motion);
        if self.plus_morph.animating(has_new_tab, now, reduce_motion) {
            crate::frame_trace::request(window, "plus-morph");
        }
        // The sidebar's sections and machine groups folding open or closed.
        self.folds.settle(now);
        if self.folds.animating(now) {
            crate::frame_trace::request(window, "sidebar-folds");
        }
        self.pane_menu.follow();
        self.follow_pane_drag();
        // The leading column: the sidebar, or a review's or workspace's panel
        // in its place, both while the push between them runs (clipped to
        // the column).
        self.sync_column(now, cx);
        self.column.pace(now);
        let frame = self.column.frame(now);
        self.column_moving = frame.animating;
        // The nav selection chip: slide it to the selected row when the
        // selection moves (keys, clicks, route changes alike) while the
        // sidebar is in its column or leaving it; a sidebar coming back (or
        // hidden) has it placed on its row directly.
        let selection = self.selected_ordinal(cx);
        let chip = {
            let mut track = self.nav_track.borrow_mut();
            let key = selection.and_then(|ordinal| sidebar::selected_key(&self.sidebar_entries(), ordinal));
            let reduce = self.reduce_motion.clone();
            let sidebar_target = self.column.target() == Occupant::Sidebar;
            let place = self.collapsed || sidebar_target == frame.animating;
            track.select(key, now, move || place || reduce());
            let chip = track.frame(now);
            if chip.is_some() {
                crate::frame_trace::request(window, "nav-pill");
            }
            chip
        };
        // The settings sidebar's chip, likewise: placed while its column
        // moves, sliding between its rows at rest.
        let settings_chip = matches!(self.route, Route::Settings(_)).then(|| {
            let mut track = self.settings_track.borrow_mut();
            let key = SharedString::from(self.settings_nav.selected().selector());
            let reduce = self.reduce_motion.clone();
            let place = frame.animating;
            track.select(Some(key), now, move || place || reduce());
            let chip = track.frame(now);
            if chip.is_some() {
                crate::frame_trace::request(window, "nav-pill");
            }
            chip
        });
        if !frame.animating {
            self.release_settled(cx);
        }
        #[cfg(feature = "visual-check")]
        let probe = self.probe.clone().map(|probe| {
            probe.borrow_mut().begin(render_start, self.column.position(now), frame.animating);
            gpui::canvas(|_, _, _| {}, move |_, _, _, _| probe.borrow_mut().end(Instant::now()))
                .absolute()
                .size_0()
        });
        #[cfg(not(feature = "visual-check"))]
        let probe: Option<gpui::Empty> = None;
        if frame.animating {
            crate::frame_trace::request(window, "column-slide");
        } else if self.column.target() == Occupant::Sidebar {
            self.collapsed_panel_cols = None;
        }
        // The sidebar's hide or show: the column at its width for this frame,
        // whatever it holds laid out at its full width and slid left (clipped,
        // never reflowed), the main area following its edge. The window's
        // terminals hold their resizes until it settles.
        if self.reveal.shown() == self.collapsed {
            // `collapsed` changed other than by a toggle: no motion.
            self.reveal = SidebarReveal::new(!self.collapsed);
        }
        self.reveal.pace(now);
        let reveal = self.reveal.frame(now);
        if reveal.animating {
            crate::frame_trace::request(window, "sidebar-reveal");
        }
        // A pane divider's drag holds them too, and a pane's, until it's let
        // go.
        let held = reveal.animating || self.panes_dragging() || self.lifted_pane().is_some();
        ResizeHold::set(window.window_handle().window_id(), held, cx);
        let column_px = |collapsed: bool| {
            column_swap::column(&frame, collapsed, self.client.sidebar_width(), self.collapsed_panel_cols)
                .map(|c| sidebar::width_px(c.width_cols, window_width))
        };
        let placement = column_px(false).and_then(|shown_px| {
            sidebar_reveal::place(shown_px, column_px(true), reveal.position, self.reveal.shown())
        });
        let column_shown = placement.is_some();
        let shown_id = self.shown_id();
        // The region with the focus is on the canvas, every other on the
        // sidebar: each is drawn with its own theme.
        let nav_shown = column_shown && (!self.chooser || self.settings_alone()) && !self.editing_workflow(cx);
        // A split made now is part of this frame, its new pane's focus with it.
        if self.panes_show(cx) {
            self.run_waiting_split(window, cx);
        }
        let surfaces = self.sync_surfaces(nav_shown, window, cx);
        let regions_moving = frame.animating || reveal.animating || self.sidebar_drag.is_some() || self.panes_dragging();
        let (surfaces, card_at) = self.slide_card(surfaces, nav_shown, regions_moving || reduce_motion, now, window, cx);
        if card_at.is_some() {
            crate::frame_trace::request(window, "card-slide");
        }
        let card_track = self.surface.track.clone();
        let column = placement.map(|place| surface::on(&surfaces.nav(), cx, |theme, cx| {
            let width = place.content;
            let layer = |selector: &'static str, l: Layer| {
                div()
                    .id(selector)
                    .debug_selector(move || selector.into())
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(l.offset * width))
                    .w(px(width))
                    .opacity(l.opacity)
            };
            let sidebar = frame.sidebar.filter(|_| reveal.position > 0.0).map(|l| {
                layer("column-sidebar", l).child(sidebar::render(
                    SidebarProps {
                        model: &self.model,
                        project: &shown_id,
                        rename: self
                            .rename_at(NamePlace::Header)
                            .filter(|(id, _)| *id == shown_id)
                            .map(|(_, input)| input),
                        tab_menu_anchor: &self.tab_menu.anchor,
                        decisions: &self.decisions,
                        collapsed: &self.collapsed_sections,
                        folds: &self.folds,
                        now,
                        selection,
                        link: self.link,
                        width,
                        scroll: self.sidebar_scroll.clone(),
                        track: self.nav_track.clone(),
                        chip,
                        palette_chord: &self.palette_chord,
                    },
                    theme,
                    cx,
                ))
            });
            // A task panel keeps the sidebar's footer under it.
            let review = frame.review.zip(self.review.clone()).map(|(l, review)| {
                layer("column-review", l).child(sidebar::render_panel_column(
                    review,
                    &self.model,
                    self.link,
                    theme,
                    cx,
                ))
            });
            let workspace = frame.workspace.zip(self.workspace.clone()).map(|(l, ws)| {
                layer("column-workspace", l).child(sidebar::render_panel_column(
                    ws,
                    &self.model,
                    self.link,
                    theme,
                    cx,
                ))
            });
            // The settings sidebar is a sidebar: it hides with the app's.
            let settings = frame.settings.filter(|_| reveal.position > 0.0).map(|l| {
                let layer = layer("column-settings", l).on_any_mouse_down(cx.listener(|this, _, window, cx| {
                    // Its rows, or anywhere else on it.
                    this.light_settings_sidebar();
                    this.focus_handle.focus(window, cx);
                }));
                layer.child(settings_nav::render(
                    self.settings_nav,
                    settings_chip.flatten(),
                    &self.settings_track,
                    (!self.chooser).then(|| self.model.project_label.clone().into()),
                    &self.palette_chord,
                    theme,
                    cx,
                ))
            });
            // The Documentation's tree is a sidebar too: it hides with the app's.
            // Its chip is placed, not slid, while the column moves (as the
            // sidebar's is): pushed in or out, or hidden or shown.
            if let Some(docs) = &self.docs {
                let placing = frame.animating || reveal.animating || self.column.target() != Occupant::Docs;
                docs.update(cx, |v, _| v.set_placing(placing));
            }
            let docs = frame
                .docs
                .filter(|_| reveal.position > 0.0)
                .zip(self.docs.clone())
                .map(|(l, docs)| layer("column-docs", l).child(docs));
            div()
                .id("leading-room")
                .debug_selector(|| "leading-room".into())
                .relative()
                .flex_none()
                // From the window's edge to the main area: what it holds
                // slides out past the edge, the gap closing with it.
                .w(px(place.main_left()))
                .h_full()
                .overflow_hidden()
                .child(
                    div()
                        .debug_selector(|| "leading-column".into())
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(card::EDGE + place.offset))
                        // The region's width; what it holds is laid out at
                        // the width it is headed for.
                        .w(px(place.visible - place.offset))
                        .overflow_hidden()
                        .child(motion::probe(&card_track, card::NAV))
                        .when(surfaces.nav_is_card(), |d| d.child(card::here()))
                        .children(sidebar)
                        .children(review)
                        .children(workspace)
                        .children(settings)
                        .children(docs),
                )
        }));
        let main_theme = surfaces.pane(card::MAIN, self.main_has_pane_focus());
        let handle = column_shown.then(|| {
            // The gap beside the column: nothing is drawn in it, all of it
            // resizes whichever panel the column shows, and a drag lights a
            // line in the middle of it.
            div().relative().w_0().h_full().flex_none().child(
                div()
                    .id("sidebar-resize")
                    .debug_selector(|| "sidebar-resize".into())
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(-card::GAP))
                    .w(px(card::GAP))
                    .flex()
                    .justify_center()
                    .cursor(CursorStyle::ResizeLeftRight)
                    .when(self.sidebar_drag.is_some(), |d| {
                        d.child(
                            div()
                                .debug_selector(|| "sidebar-resize-lit".into())
                                .w(px(card::DRAG_LINE))
                                .h_full()
                                .rounded_full()
                                .bg(theme.icon),
                        )
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            // Where the gap is once the column is at its
                            // width, which it may still be sliding to.
                            let middle = placement.map_or(0.0, |place| sidebar::gap_middle(place.content));
                            this.sidebar_drag = Some(ev.position.x.as_f32() - middle);
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    ),
            )
        });

        // The workflow editor takes the whole window: no column and no tab
        // bar, its own titlebar row beside the traffic lights.
        let editing_workflow = self.editing_workflow(cx);
        let leading = column.zip(handle).filter(|_| !editing_workflow);
        // The tab bar, over the column and the main area alike, put whether
        // the sidebar shows or not. The chooser (no project) has none; the
        // New tab (no project either) has it.
        // A tab drag's slide: only while the drag lasts (a drop off the bar
        // never reaches the bar to end it, and the ghost's life tells a tab
        // drag from any other), then the settle after it.
        // Another window's tab over this bar opens its gap too
        // (`tab-tearoff`).
        // Every frame the bar follows the app's drag session (a move that
        // missed this window, or a drag gpui ended unheard, can't leave a gap
        // open here).
        let me = window.window_handle().window_id();
        self.tab_reorder.follow(&self.tabs, crate::views::tab_tearoff::role(me, cx));
        let tab_drag_active =
            (cx.has_active_drag() && self.tab_reorder.ghost_alive()) || self.tab_reorder.hosting();
        let tab_slide = self.tab_reorder.frame(&self.tabs, tab_drag_active, now, reduce_motion);
        if tab_slide.animating {
            crate::frame_trace::request(window, "tab-reorder");
        }
        // Where the bar is, for a tab dragged from another window: its paint
        // says, and a frame without it says none.
        self.tab_reorder.layout.borrow_mut().bar = None;
        let move_targets = if self.tab_menu.project().is_some() && tab_menu_phase.is_some() {
            self.move_targets(window, cx)
        } else {
            Vec::new()
        };
        let switcher_phase = {
            let wants = self.switcher_wanted(cx);
            self.note_switcher_shown(wants, cx);
            self.switcher.slide(wants, now, reduce_motion)
        };
        if self.switcher.sliding(now, reduce_motion) || self.switcher.animating(now, reduce_motion) {
            crate::frame_trace::request(window, "machine-switcher");
        }
        let switcher_menu_phase = self.switcher.phase(now, reduce_motion);
        let switcher_focused = self.switcher_focus.is_focused(window);
        // The empty chooser on this Mac has no bar, except while the switcher
        // is in it: a window sent home with no tab here can still go back.
        let bar_shown =
            !editing_workflow && (!self.chooser || self.on_projectless_tab() || self.settings_alone() || switcher_phase > 0.0);
        // The selected tab's pill slides to the tab picked, unless the tabs
        // are moving themselves: then it is just on its tab.
        let tabs_moving = !bar_shown
            || tab_drag_active
            || tab_slide.animating
            || reveal.animating
            || self.switcher.sliding(now, reduce_motion);
        let tab_chip = self.slide_tab_pill(tabs_moving || reduce_motion, now);
        if tab_chip.is_some() {
            crate::frame_trace::request(window, "tab-pill");
        }
        self.want_icons(window, cx);
        let tab_bar = bar_shown.then(|| {
            let tabs = self.tab_props(cx);
            let switcher = (switcher_phase > 0.0).then(|| {
                self.switcher_props(switcher_phase, switcher_menu_phase, switcher_focused, window_width, cx)
            });
            tab_bar::render(
                TabBarProps {
                    full_screen: sidebar::full_screen(window),
                    tabs: &tabs,
                    hovered: self.hovered_tab.as_deref(),
                    rename: self.rename_at(NamePlace::Tab),
                    command_held: self.command_held,
                    sidebar_shown: !self.collapsed,
                    reveal: reveal.position,
                    tab_menu: self.tab_menu.project().zip(tab_menu_phase).map(|(project, phase)| {
                        tab_bar::TabMenuProps {
                            project,
                            shell: is_shell_tab(project),
                            place: self.tab_menu.place,
                            can_rename: self.can_rename(project),
                            can_close_others: self.tabs.projects().len() > 1,
                            targets: &move_targets,
                            submenu: self.tab_menu.submenu_open(),
                            sub_highlight: self.tab_menu.sub_highlight(),
                            highlight: self.tab_menu.highlight(),
                            phase,
                            open: self.tab_menu.is_open(),
                        }
                    }),
                    tab_menu_anchor: &self.tab_menu.anchor,
                    slide: &tab_slide,
                    layout: &self.tab_reorder.layout,
                    plus_phase,
                    track: &self.tab_track,
                    chip: tab_chip,
                    switcher,
                },
                &theme,
                cx,
            )
        });

        let shell = div()
            .id("shelbi-window")
            .key_context("ShelbiWindow")
            .track_focus(&self.focus_handle)
            .capture_key_down(cx.listener(Self::on_capture_key_down))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
            // A `docs:` link clicked in a task body (or a document).
            .on_action(cx.listener(|this, link: &crate::links::OpenDocLink, window, cx| {
                this.run(CommandKind::OpenDoc { path: link.path.clone() }, window, cx)
            }))
            // One that led out of the docs: opened nowhere, said so.
            .on_action(cx.listener(|this, link: &crate::links::RefusedDocLink, _, cx| {
                this.show_toast(Some(shelbi_app::toast::Toast::link_outside_docs(&link.url)), cx)
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| this.open_settings(None, window, cx)))
            .on_action(cx.listener(|this, _: &CloseWindow, window, cx| this.close_window(window, cx)))
            .on_modifiers_changed(cx.listener(|this, e: &gpui::ModifiersChangedEvent, _, cx| {
                this.modifiers_changed(e.modifiers, cx)
            }))
            .when(self.settings_page(cx).is_some(), |d| {
                d.on_any_mouse_down(cx.listener(|this, _, window, cx| this.pressed_beside_settings(window, cx)))
            })
            .flex()
            .flex_row()
            .w_full()
            .font_family("Geist")
            .type_style(Type::Base)
            // The regions' place in the window; the backdrop under them
            // paints it (the left edge's below, once what shows is known).
            // A full-window editor places its own.
            .when(!editing_workflow, |d| d.pt(px(card::TOP)).pr(px(card::EDGE)).pb(px(card::EDGE)));
        // Pane layouts whose save is due are written.
        self.poll_pane_saves(cx);
        // What prints, on every screen: a New tab prints nothing.
        self.sync_print(window, cx);
        // What the window shows, after the column if that is drawn beside it.
        let (leading, main) = if self.settings_alone() {
            // Settings with no project, in place of what it was opened over.
            let main = surface::on(&main_theme, cx, |theme, cx| self.render_main(theme, &surfaces, cx));
            (leading, main.into_any_element())
        } else if let Some(launch) = self.new_tab.clone().filter(|_| self.chooser) {
            self.keep_new_tab_keys(&launch, window, cx);
            // The New tab: the launch screen fills the window under the bar,
            // in place of the sidebar and the main area alike.
            let main = div()
                .debug_selector(|| "new-tab".into())
                .relative()
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(launch);
            (None, main.into_any_element())
        } else if let Some(tab) = self
            .shell
            .clone()
            .map(|id| crate::panes::PaneHome::shell(&id))
            .filter(|at| self.chooser && self.panes.contains_key(at) && self.machine_screen(cx).is_none())
        {
            // A shell's tab: its panes fill the window under the bar.
            self.sync_pane_insets(cx);
            self.keep_pane_keys(window, cx);
            let panes = self
                .panes
                .get(&tab)
                .map(|set| {
                    let now = cx.background_executor().now();
                    crate::panes::render::render(set, &tab, div().into_any_element(), &self.model, &surfaces, &self.pane_menu, &|_| None, &card_track, self.lifted_pane().as_ref(), now, cx)
                });
            let laid_out = self.panes.get(&tab).is_some_and(|set| set.lays_out());
            let main = div()
                .debug_selector(|| "shell-tab".into())
                .relative()
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                // Its panes say which of them is the card.
                .when(!laid_out, |d| d.child(card::here()))
                .children(panes);
            (None, main.into_any_element())
        } else if let Some(screen) = self.machine_screen(cx) {
            // The window's remote machine isn't up for it (its selected
            // tab's host opening or couldn't, no tab yet, or the shown
            // project's machine in an error): its machine screen, under the
            // bar (the other tabs stay a click away). A changed host's panes
            // close; any other's wait under it for the machine to come back.
            if screen.kind == boot_view::MachineScreenKind::Changed {
                cx.defer_in(window, |this, window, cx| this.close_remote_panes(window, cx));
            }
            if screen.kind == boot_view::MachineScreenKind::Connecting && self.machine_tick.is_none() {
                // Count a slow connect's seconds.
                self.machine_tick = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                    this.update(cx, |this, cx| {
                        this.machine_tick = None;
                        cx.notify();
                    })
                    .ok();
                }));
            }
            let weak = cx.entity().downgrade();
            let screen = boot_view::render_machine_screen(&screen, &theme, move |click, window, cx| {
                let _ = weak.update(cx, |this, cx| this.machine_click(click, window, cx));
            });
            let main = div()
                .debug_selector(|| "remote-tab".into())
                .relative()
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(card::here())
                .child(screen);
            (None, main.into_any_element())
        } else if self.chooser {
            (None, self.render_chooser(tab_bar.is_none(), &theme, cx))
        } else {
            self.sync_worker_switch(window, cx);
            self.prune_panes(cx);
            self.sync_page(window, cx);
            if !self.panes_checked.contains(&self.shown_id()) {
                cx.defer_in(window, |this, window, cx| this.restore_shown_panes(window, cx));
            }
            self.sync_pane_insets(cx);
            self.keep_pane_keys(window, cx);
            self.keep_docs_keys(window, cx);
            let main = match self.main_pane_frame(&surfaces, cx) {
                Some(pane) => surface::on_pane(&main_theme, pane, cx, |theme, cx| self.render_main(theme, &surfaces, cx)),
                None => surface::on(&main_theme, cx, |theme, cx| self.render_main(theme, &surfaces, cx)),
            };
            (leading, main.into_any_element())
        };
        // Where the main area starts: a machine dialog centers over it.
        let main_left = placement.filter(|_| leading.is_some()).map_or(card::EDGE, |p| p.main_left());
        // The column brings the window's left margin with it. Without one
        // (hidden, or a tab that has none) the main area keeps it.
        let shell = shell.when(leading.is_none() && !editing_workflow, |d| d.pl(px(card::EDGE)));
        let (column, handle) = leading.unzip();
        let shell = shell.children(column).children(handle).child(main);

        // Settings ▸ Workspaces' machine dialog, over the whole window (under
        // an overlay opened on top of it).
        let machine_form = match &self.route {
            Route::Settings(view) => view
                .read(cx)
                .machine_form()
                .map(|form| crate::views::machine_form::render_layer(form, px(main_left), &theme)),
            _ => None,
        };

        // Settings ▸ General's dialog for Tailscale SSH at a machine.
        let ssh_dialog = self
            .ssh_dialog(cx)
            .map(|dialog| crate::views::ssh_dialog::render_layer(dialog, px(main_left), &theme));

        // The workspace dialog, over the whole window, its panel centered over
        // the main area.
        let pool_dialog = self.pool_dialog.as_ref().map(|(dialog, _)| {
            let inset = main_left;
            dialog.update(cx, |d, _| d.set_inset(inset));
            dialog.clone()
        });
        // Contact Us, over the whole window.
        let feedback = self.feedback.as_ref().map(|(dialog, _, _)| dialog.clone());
        // Set Up Simulators, over the whole window.
        let sim_setup = self.sim_setup.as_ref().map(|(dialog, _, _)| dialog.clone());
        // New task, over the whole window.
        let new_task = self.new_task.as_ref().map(|(dialog, _, _)| dialog.clone());
        // Connect to Remote Session, over the whole window.
        let connect = self.connect.as_ref().map(|(dialog, _, _)| dialog.clone());
        let link = self.ready().map(|r| r.control.link());
        let relaunch = match &link {
            Some(LinkState::RelaunchRequired(notice)) => Some(notice.clone()),
            _ => None,
        };
        let reloading = match link {
            Some(LinkState::Reloading(status)) => Some(status),
            _ => None,
        };
        let weak = cx.entity().downgrade();
        let image_menu = self.image_menu.as_ref().map(|menu| {
            crate::views::image_menu::render(
                menu,
                &theme,
                cx.listener(|this, _: &gpui::ClickEvent, _, cx| this.download_image(cx)),
                cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| {
                    this.close_image_menu(cx);
                }),
            )
        });
        let sim_pill_menu = self.sim_pill_menu.as_ref().map(|menu| {
            crate::views::sim_pill_menu::render(
                menu,
                &theme,
                {
                    let weak = weak.clone();
                    move |action, window, cx| {
                        let _ = weak.update(cx, |this, cx| this.sim_pill_menu_pick(action, window, cx));
                    }
                },
                cx.listener(|this, _: &gpui::MouseDownEvent, _, cx| {
                    this.close_sim_pill_menu(cx);
                }),
            )
        });
        let layer = self.overlay.as_ref().map(|o| {
            let entering = if reduce_motion {
                None
            } else {
                let (length, ease) = o.entrance();
                self.overlay_opened.and_then(|at| {
                    let t = now.saturating_duration_since(at).as_secs_f32() / length.as_secs_f32();
                    (t < 1.0).then(|| ease(t))
                })
            };
            if entering.is_some() {
                crate::frame_trace::request(window, "overlay-entrance");
            }
            overlay::render_layer(o, window.viewport_size(), entering, &self.keymaps, &theme, window, cx)
        });
        // Edit ▸ Cut / Copy / Paste / Select All: a focused terminal handles
        // them itself; an open overlay takes paste (and the error log's copy)
        // here; a focused gpui-kit text input gets them forwarded as its own
        // actions. Registered only when there is a target, so the menu items
        // are gray when there isn't.
        let overlay_open = self.overlay.is_some();
        // gpui answers this from the last drawn frame, and asserts (debug
        // builds) that there is one: a window that opens already bootstrapped
        // (a second project's, or the smoke test's) has none on its first.
        let input_focused = !overlay_open
            && self.drawn_once
            && window.is_action_available(&gpui_kit::base::input::Paste, cx);
        self.drawn_once = true;
        div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .capture_key_up(cx.listener(Self::command_taps_key_up))
            .on_modifiers_changed(cx.listener(Self::command_taps_modifiers))
            .children(self.command_taps_mouse())
            .on_action(cx.listener(Self::menu_invoke))
            .on_action(cx.listener(|_, _: &menus::Minimize, window, _| window.minimize_window()))
            .on_action(cx.listener(|_, _: &menus::Zoom, window, _| window.zoom_window()))
            .when(overlay_open, |d| {
                d.on_action(cx.listener(|this, _: &menus::Paste, window, cx| {
                    this.overlay_paste(window, cx)
                }))
                .on_action(cx.listener(|this, _: &menus::Copy, _, cx| this.overlay_copy(cx)))
            })
            .when(input_focused, |d| {
                use gpui_kit::base::input as kit;
                d.on_action(cx.listener(|_, _: &menus::Cut, window, cx| {
                    window.dispatch_action(Box::new(kit::Cut), cx)
                }))
                .on_action(cx.listener(|_, _: &menus::Copy, window, cx| {
                    window.dispatch_action(Box::new(kit::Copy), cx)
                }))
                .on_action(cx.listener(|_, _: &menus::Paste, window, cx| {
                    window.dispatch_action(Box::new(kit::Paste), cx)
                }))
                .on_action(cx.listener(|_, _: &menus::SelectAll, window, cx| {
                    window.dispatch_action(Box::new(kit::SelectAll), cx)
                }))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(card::sliding_backdrop(&theme, &card_track, card_at))
                    .child(motion::origin_probe(&card_track))
                    .children(tab_bar)
                    .child(shell.flex_1().min_h_0())
                    // The relaunch bar along the foot of the window,
                    // under the sidebar and the main area: the tabs stay the top row.
                    .when_some(relaunch, |col, notice| {
                        col.child(boot_view::render_relaunch_bar(&notice, &theme, move |_, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.screen_action(ScreenAction::Relaunch, cx)
                            });
                        }))
                    })
                    // In its place while the hub reloads: no button, it goes
                    // when the hub is back.
                    .when_some(reloading, |col, status| {
                        col.child(boot_view::render_reloading_bar(&status, &theme))
                    })
                    // An editor's own, under the dialogs it draws.
                    .when(!editing_workflow, |d| d.child(card::region_corners(&theme, &card_track, card_at.is_some()))),
            )
            .children(machine_form)
            .children(ssh_dialog)
            .children(pool_dialog)
            .children(feedback)
            .children(sim_setup)
            .children(new_task)
            .children(connect)
            .children(layer)
            .children(image_menu)
            .children(sim_pill_menu)
            .children(probe)
            .children(self.render_pane_drag(reduce_motion, &theme, window))
            .child(self.sidebar_edge(cx))
            .child(self.pane_divider_edge(cx))
            .child(self.pane_drag_mouse(cx))
            .into_any_element()
    }
}

/// A bootstrap result that points nowhere: the shell renders, and nothing
/// can reach a real CLI or daemon (the tap stops commands before they would).
#[cfg(any(test, feature = "visual-check"))]
pub(crate) fn inert_ready() -> Ready {
    use crate::platform::control::ControlHandle;
    use crate::platform::discovery::{Candidate, CliSource};
    Ready {
        cli: Candidate {
            path: "/nonexistent/shelbi".into(),
            source: CliSource::Setting,
        },
        automatic: None,
        cli_version: None,
        env: Arc::new(Default::default()),
        on_login_path: true,
        control: ControlHandle::new(
            "/nonexistent/control.sock".into(),
            APP_VERSION.into(),
            APP_VERSION.into(),
        ),
    }
}

/// The board, the Activity feed and the Machines view, each once shown.
#[cfg(feature = "visual-check")]
pub(crate) type NativeViews = (
    Option<Entity<IssuesView>>,
    Option<Entity<ActivityView>>,
    Option<Entity<MachinesView>>,
);

/// `--visual-review`'s window: the real shell over a fixture sidebar, with
/// nothing live (no feed, bootstrap or daemon; commands and the view a review
/// returns to are only recorded), reviews over `deps`, and the column
/// transition on `clock`.
#[cfg(feature = "visual-check")]
impl ShelbiWindow {
    pub(crate) fn offscreen(
        project: &str,
        model: SidebarModel,
        deps: ReviewDeps,
        clock: Rc<dyn Fn() -> Instant>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut w = Self::build(project, WindowState::default(), window, cx);
        w.boot = Boot::Ready(Box::new(inert_ready()));
        w.model = model;
        w.tap = Some(Default::default());
        w.review_ops = Some(deps.ops.clone());
        w.review_deps = Some(deps);
        w.clock = clock;
        w.reduce_motion = Rc::new(|| false);
        // A native view with no entity yet: nothing attaches or reads.
        w.client.set_view(View::Machines);
        w
    }

    pub(crate) fn offscreen_open_review(&mut self, info: ReviewInfo, window: &mut Window, cx: &mut Context<Self>) {
        self.open_review(info, window, cx);
    }

    pub(crate) fn offscreen_open_result(
        &mut self,
        info: shelbi_app::review::result::ResultInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_result(info, window, cx);
    }

    /// The sidebar's review rows, as a board refresh would leave them.
    pub(crate) fn offscreen_set_reviews(&mut self, reviews: Vec<shelbi_app::view::ReviewRow>, cx: &mut Context<Self>) {
        self.model.reviews = reviews;
        cx.notify();
    }

    /// The shown result card's heading.
    pub(crate) fn offscreen_result_heading(&self, cx: &App) -> Option<String> {
        self.shown_result(cx)?;
        Some(self.result_review.as_ref()?.read(cx).review().heading())
    }

    /// Click `control` on the shown result card; whether it now asks first.
    pub(crate) fn offscreen_result_click(&mut self, control: shelbi_app::review::result::ResultControl, cx: &mut Context<Self>) -> bool {
        let Some(card) = self.result_review.clone() else {
            return false;
        };
        card.update(cx, |c, cx| {
            c.click(control, cx);
            c.review().is_confirming()
        })
    }

    /// Open `overlay` (the palette when `None`) over the shell.
    pub(crate) fn offscreen_open_overlay(
        &mut self,
        overlay: Option<ActiveOverlay>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match overlay {
            Some(overlay) => self.open_overlay(overlay, window, cx),
            None => self.open_palette(window, cx),
        }
    }

    /// Stand in for the palette's Projects column read (an offscreen window
    /// doesn't read its inputs).
    pub(crate) fn offscreen_palette_projects(&mut self, projects: Vec<PaletteProject>) {
        self.palette_inputs.projects = projects;
    }

    /// Stand in for the board and Changelog reads the open palette searches.
    pub(crate) fn offscreen_palette_corpus(&mut self, corpus: SearchCorpus) {
        if let Some(ActiveOverlay::Palette { palette, .. }) = &mut self.overlay {
            palette.set_corpus(corpus);
        }
    }

    pub(crate) fn offscreen_close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlay(window, cx);
    }

    /// Open the New tab (the `+` tab's), its launch screen over the deps
    /// installed.
    pub(crate) fn offscreen_new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_tabs(cx);
        self.open_new_tab(window, cx);
        cx.notify();
    }

    /// Show project `id`'s tab as a click on it does (`state-tab-slide-*`).
    pub(crate) fn offscreen_switch_to(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.switch_to(id, window, cx);
        cx.notify();
    }

    /// Close the New tab as its `×` does (`state-plus-morph-close-*`).
    pub(crate) fn offscreen_close_new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_new_tab(false, window, cx);
        cx.notify();
    }

    /// The shown tab's focused shell runs `name` (the `shell-program` scenes).
    pub(crate) fn offscreen_run_in_focused_pane(&mut self, name: &str, cx: &mut Context<Self>) {
        let set = self.shown_panes().expect("a tab of panes");
        set.sessions[set.layout.focused()].view.clone().update(cx, |v, cx| v.stage_program(name, cx));
    }

    /// A remote's shell tab as it is once open (the `remote-shell` scenes):
    /// on the window's machine, its panes the scene's own (nothing reaches a
    /// host).
    pub(crate) fn offscreen_far_shell(&mut self, label: &str, dir: &str, window: &mut Window, cx: &mut Context<Self>) {
        let id = crate::views::shell_tab::next_id();
        let mut tab = ShellTab::waiting(
            self.machine.clone(),
            crate::views::shell_tab::Waiting::Open {
                project: String::new(),
                place: ShellPlace::Home,
                from_new_tab: true,
                asking: true,
            },
        );
        tab.opened(label.to_string());
        self.shells.insert(id.clone(), tab);
        self.tabs.replace(NEW_TAB, &id);
        let launch = shelbi_app::panes::PaneLaunch {
            kind: shelbi_app::panes::LaunchKind::Shell,
            dir: dir.into(),
        };
        self.start_shell_tab(&id, crate::panes::set::PaneMachine::Local, launch, window, cx);
        self.show_shell(&id, window, cx);
    }

    /// Bring the tabs in line with the catalog as installed (no refresh
    /// from disk): a tab per open project. The `state-tabbar-working`
    /// visual state uses it.
    pub(crate) fn offscreen_sync_tabs(&mut self, cx: &mut Context<Self>) {
        self.sync_tabs(cx);
        cx.notify();
    }

    /// Show tab `id` closing, as a confirmed close does while its project
    /// quits (`state-tabbar-closing`).
    pub(crate) fn offscreen_mark_closing(&mut self, id: &str, cx: &mut Context<Self>) {
        self.closing_tabs.insert(id.to_string());
        cx.notify();
    }

    /// Move the sidebar's selection to the `ordinal`-th selectable row.
    pub(crate) fn offscreen_select(&mut self, ordinal: usize, cx: &mut Context<Self>) {
        if let Some(row) = self.target_at(ordinal) {
            self.select_row(row, cx);
        }
        cx.notify();
    }

    /// Collapse or expand a sidebar section, as a click on its header does.
    pub(crate) fn offscreen_toggle_section(&mut self, section: sidebar::Section, cx: &mut Context<Self>) {
        self.toggle_section(section, cx);
    }

    /// The sidebar `cols` columns wide, as a divider drag would leave it.
    pub(crate) fn offscreen_sidebar_width(&mut self, cols: u16, cx: &mut Context<Self>) {
        self.drag_column(cols, cx);
    }

    /// Hide or show the sidebar, as its Toggle sidebar button does.
    pub(crate) fn offscreen_toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.toggle_sidebar(cx);
    }

    /// Ask for review `task` before anything resolves it: its placeholder.
    pub(crate) fn offscreen_open_pending(&mut self, task: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open_review_pending(task, window, cx);
    }

    /// The Workspace view, if one was opened.
    pub(crate) fn offscreen_workspace(&self) -> Option<Entity<WorkspaceView>> {
        self.workspace.clone()
    }

    pub(crate) fn offscreen_review(&self) -> Option<Entity<ReviewView>> {
        self.review.clone()
    }

    /// What the leading column draws now.
    pub(crate) fn offscreen_column(&mut self) -> column_swap::Frame {
        self.column.frame((self.clock)())
    }

    /// Where the sidebar's hide or show stands now.
    pub(crate) fn offscreen_reveal(&mut self) -> sidebar_reveal::RevealFrame {
        self.reveal.frame((self.clock)())
    }

    /// `--bench-push`'s window: [`Self::offscreen`]'s, on the real clock,
    /// with workspaces over `workspace` and every frame reported to `probe`.
    pub(crate) fn bench(
        project: &str,
        model: SidebarModel,
        review: ReviewDeps,
        workspace: WorkspaceDeps,
        probe: Rc<std::cell::RefCell<crate::bench_push::Probe>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut w = Self::offscreen(project, model, review, Rc::new(Instant::now), window, cx);
        w.workspace_deps = Some(workspace);
        w.probe = Some(probe);
        w
    }

    /// `--bench-board`'s window: [`Self::offscreen`]'s, with workspaces
    /// over `workspace`.
    pub(crate) fn bench_workspace_deps(&mut self, workspace: WorkspaceDeps) {
        self.workspace_deps = Some(workspace);
    }

    /// `--visual-figma`'s window: [`Self::offscreen`]'s, with workspaces
    /// over `workspace` and the orchestrator chat over `chat`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn figma(
        project: &str,
        model: SidebarModel,
        review: ReviewDeps,
        workspace: WorkspaceDeps,
        chat: Rc<dyn Fn() -> ChatDeps>,
        clock: Rc<dyn Fn() -> Instant>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut w = Self::offscreen(project, model, review, clock, window, cx);
        w.workspace_deps = Some(workspace);
        w.chat_deps = Some(chat);
        w
    }

    /// The shown tab's id (the split panes' scenes).
    pub(crate) fn offscreen_shown_id(&self) -> String {
        self.shown_id()
    }

    /// The selected tab's id, a shell's included.
    pub(crate) fn offscreen_selected_tab(&self) -> String {
        self.tabs.order().iter().find(|id| self.shows(id)).cloned().unwrap_or_default()
    }

    /// Put tab `id`'s context menu where a right-click on its name would.
    pub(crate) fn offscreen_anchor_tab_menu(&mut self, id: &str) {
        let layout = self.tab_reorder.layout.borrow();
        let before: f32 = self.tabs.order().iter().take_while(|t| *t != id).map(|t| layout.width(t)).sum();
        let at = gpui::point(px(layout.first_x + before + layout.width(id) * 0.5), px(tab_bar::TAB_BAR_H * 0.5));
        self.tab_menu.anchor.set(Some(gpui::Bounds::new(at, gpui::Size::default())));
    }

    /// Give the nav the keyboard, as its chord does.
    pub(crate) fn offscreen_focus_nav(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_sidebar(window, cx);
    }

    /// Give the focus back to the main area.
    pub(crate) fn offscreen_focus_main(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_main(window, cx);
    }

    /// The shown set's session panes, in layout order, as a restore left
    /// them (the restore scenes): each `Some` card replaces the pane's
    /// terminal; `restoring` panes are still being looked for.
    pub(crate) fn offscreen_restored_panes(
        &mut self,
        cards: Vec<Option<crate::panes::set::Ended>>,
        restoring: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(set) = self.shown_panes_mut() else {
            return;
        };
        let ids: Vec<_> = set
            .layout()
            .leaves()
            .into_iter()
            .filter(|id| set.sessions.contains_key(id))
            .collect();
        for (id, card) in ids.iter().zip(cards) {
            let Some(card) = card else {
                continue;
            };
            let session = set.sessions.get_mut(id).unwrap();
            session.view.update(cx, |v, cx| v.hide(cx));
            session.ended = Some(card);
        }
        for id in ids.iter().rev().take(restoring) {
            if let Some(session) = set.sessions.remove(id) {
                session.view.update(cx, |v, cx| v.hide(cx));
            }
            set.restoring.insert(id.clone());
        }
        cx.notify();
    }

    /// Report the shown tab's pane terminals' debounced resizes now (gpui
    /// timers don't fire offscreen), so a frame shows each at its size.
    pub(crate) fn offscreen_flush_pane_resizes(&self, cx: &mut App) {
        let panes: Vec<_> = self
            .shown_panes()
            .map(|set| set.sessions.values().filter_map(|s| s.view.read(cx).pane().cloned()).collect())
            .unwrap_or_default();
        for pane in panes {
            pane.update(cx, |p, _| p.offscreen_flush_resize());
        }
    }

    /// Move the sidebar's selection to the row that opens `target`, as a
    /// click on it would (a no-op when no row does).
    pub(crate) fn offscreen_select_target(&mut self, target: &SidebarTarget, cx: &mut Context<Self>) {
        let entries = self.sidebar_entries();
        if let Some(ordinal) = entries.iter().filter_map(|e| e.row.target()).position(|t| t == *target) {
            self.offscreen_select(ordinal, cx);
        }
    }

    /// Whether the task detail is up over the main area (the panels' More).
    pub(crate) fn offscreen_detail_over(&self, cx: &App) -> bool {
        self.detail_over.is_some() && self.issues.as_ref().is_some_and(|v| v.read(cx).is_floating())
    }

    /// The Orchestrator view's onboarding, as opening a project that
    /// needs it shows it.
    #[cfg(feature = "visual-check")]
    pub(crate) fn offscreen_onboarding(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<OnboardingView> {
        self.onboarding_wanted = true;
        self.status = None;
        self.sync_chat(window, cx);
        self.ensure_onboarding(window, cx)
    }

    pub(crate) fn offscreen_open_settings(&mut self, page: SettingsPage, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(Some(page), window, cx);
    }

    /// Ctrl+L on Settings: its page has the keyboard.
    #[cfg(feature = "visual-check")]
    pub(crate) fn offscreen_focus_settings_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_main(window, cx);
    }

    /// Open workflow `name` in the editor (Settings ▸ Workflows open).
    pub(crate) fn offscreen_edit_workflow(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.edit_workflow(name.to_string(), window, cx);
    }

    #[cfg(feature = "visual-check")]
    pub(crate) fn offscreen_edit_agent(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.edit_agent(name.to_string(), window, cx);
    }

    /// The settings view, while it is shown.
    pub(crate) fn offscreen_settings(&self) -> Option<Entity<SettingsView>> {
        match &self.route {
            Route::Settings(view) => Some(view.clone()),
            _ => None,
        }
    }

    /// Show task `id`'s detail on the board.
    pub(crate) fn offscreen_open_task(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open_task(id, window, cx);
    }

    /// The orchestrator chat's terminal, once attached.
    pub(crate) fn offscreen_chat_pane(&self, cx: &App) -> Option<Entity<crate::elements::terminal::TerminalPane>> {
        self.chat.as_ref()?.read(cx).pane().cloned()
    }

    /// The Changelog page, once shown.
    pub(crate) fn offscreen_changelog(&self) -> Option<Entity<ChangelogView>> {
        self.changelog.clone()
    }

    /// The native views shown so far.
    pub(crate) fn offscreen_views(&self) -> NativeViews {
        (self.issues.clone(), self.activity.clone(), self.machines.clone())
    }

    /// Carry out `call` as a command dispatch would.
    pub(crate) fn bench_perform(&mut self, call: HostCall, window: &mut Window, cx: &mut Context<Self>) {
        self.perform(call, window, cx);
    }

    /// Whether the focus card is on its way.
    pub(crate) fn bench_card_slides(&self) -> bool {
        self.surface.track.borrow().is_sliding()
    }

    /// The open panel's Back.
    pub(crate) fn bench_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.route, Route::Review) {
            self.leave_review(window, cx);
        } else if matches!(self.route, Route::Result) {
            self.leave_result(window, cx);
        } else {
            self.leave_workspace(window, cx);
        }
    }
}

#[path = "app_tab_tearoff.rs"]
mod tab_tearoff_host;

#[path = "app_rename.rs"]
mod rename_host;

#[path = "app_panes.rs"]
mod panes_host;

#[path = "app_sim_panes.rs"]
pub(crate) mod sim_panes_host;

#[path = "app_far_shells.rs"]
mod far_shells;

#[path = "app_remote_match.rs"]
mod remote_match;

#[path = "app_surface.rs"]
pub(crate) mod surface_host;

#[path = "app_pane_menu.rs"]
mod pane_menu_host;

#[path = "app_job_panel.rs"]
mod job_panel;

#[path = "app_job_pills.rs"]
pub(crate) mod job_pills;

#[path = "app_sim_pills.rs"]
mod sim_pills_host;

#[path = "app_pane_drag.rs"]
mod pane_drag_host;

#[path = "app_pane_restore.rs"]
mod panes_restore;

#[path = "app_pane_pages.rs"]
mod panes_pages;

#[path = "app_print.rs"]
pub(crate) mod app_print;

#[cfg(test)]
#[path = "app_pane_tests.rs"]
mod pane_tests;

#[cfg(test)]
#[path = "app_smoke.rs"]
mod smoke;

#[cfg(test)]
#[path = "app_column_tests.rs"]
mod column_tests;

#[cfg(test)]
#[path = "app_result_tests.rs"]
mod result_tests;

#[cfg(test)]
#[path = "app_design_tests.rs"]
mod design_tests;

#[cfg(test)]
#[path = "app_window_tests.rs"]
mod window_tests;

#[cfg(test)]
#[path = "app_sidebar_tests.rs"]
mod sidebar_tests;

#[cfg(test)]
#[path = "app_settings_tests.rs"]
mod settings_tests;

#[cfg(test)]
#[path = "app_docs_tests.rs"]
mod docs_tests;

#[cfg(test)]
#[path = "app_rename_tests.rs"]
mod rename_tests;

#[cfg(test)]
#[path = "app_feedback_tests.rs"]
mod feedback_tests;

#[cfg(test)]
#[path = "app_sim_setup_tests.rs"]
mod sim_setup_tests;

#[cfg(test)]
#[path = "app_new_task_tests.rs"]
mod new_task_tests;

#[cfg(test)]
#[path = "app_orchestrator_switch_tests.rs"]
mod orchestrator_switch_tests;

#[cfg(test)]
#[path = "app_connect_tests.rs"]
mod connect_tests;

#[cfg(test)]
#[path = "app_fold_tests.rs"]
mod fold_tests;

#[cfg(test)]
#[path = "app_remote_tests.rs"]
mod remote_tests;

#[cfg(test)]
#[path = "app_far_files_tests.rs"]
mod far_files_tests;

#[cfg(test)]
#[path = "app_onboarding_tests.rs"]
mod onboarding_tests;

#[cfg(test)]
#[path = "app_nav_focus_tests.rs"]
mod nav_focus_tests;

#[cfg(test)]
#[path = "app_toast_tests.rs"]
mod toast_tests;

#[cfg(test)]
#[path = "app_tracker_connect_tests.rs"]
mod tracker_connect_tests;

#[cfg(test)]
#[path = "app_notice_tests.rs"]
mod notice_tests;

#[cfg(test)]
#[path = "app_tabs_tests.rs"]
mod tabs_tests;

#[cfg(test)]
#[path = "app_full_screen_tests.rs"]
mod full_screen_tests;

#[cfg(test)]
#[path = "app_tab_slide_tests.rs"]
mod tab_slide_tests;

#[cfg(test)]
#[path = "app_new_tab_tests.rs"]
mod new_tab_tests;

#[cfg(test)]
#[path = "app_tailscale_tests.rs"]
mod tailscale_tests;

#[cfg(test)]
#[path = "app_tailscale_ssh_tests.rs"]
mod tailscale_ssh_tests;

#[cfg(test)]
#[path = "app_shell_tab_tests.rs"]
mod shell_tab_tests;

#[cfg(test)]
#[path = "app_far_shell_tests.rs"]
mod far_shell_tests;

#[cfg(test)]
#[path = "app_window_machine_tests.rs"]
mod window_machine_tests;
#[cfg(test)]
#[path = "app_switcher_tests.rs"]
mod switcher_tests;
#[path = "app_launch.rs"]
pub(crate) mod launch_host;
#[cfg(test)]
#[path = "app_launch_tests.rs"]
mod launch_tests;
#[path = "app_places.rs"]
pub(crate) mod places;
#[path = "app_command_taps.rs"]
mod command_taps;
#[cfg(test)]
#[path = "app_command_taps_tests.rs"]
mod command_taps_tests;
#[cfg(test)]
#[path = "app_places_tests.rs"]
mod places_tests;
#[cfg(test)]
#[path = "app_machine_tests.rs"]
mod machine_tests;
#[cfg(test)]
#[path = "app_remote_match_tests.rs"]
mod remote_match_tests;
#[cfg(test)]
#[path = "app_machine_scope_tests.rs"]
mod machine_scope_tests;
#[cfg(test)]
#[path = "app_machine_screen_tests.rs"]
mod machine_screen_tests;
#[cfg(test)]
#[path = "app_project_icon_tests.rs"]
mod project_icon_tests;
#[cfg(test)]
#[path = "app_window_gap_tests.rs"]
mod window_gap_tests;
#[cfg(test)]
#[path = "app_new_tab_machines_tests.rs"]
mod new_tab_machines_tests;
#[cfg(test)]
#[path = "app_real_host_tests.rs"]
mod real_host_tests;

#[cfg(test)]
#[path = "app_real_host_shell_tests.rs"]
mod real_host_shell_tests;

#[cfg(test)]
#[path = "app_lightbox_tests.rs"]
mod lightbox_tests;

#[cfg(test)]
#[path = "app_image_menu_tests.rs"]
mod image_menu_tests;

/// The Jobs and Reminders screen's pieces, for tests and the visual check.
#[cfg(any(test, feature = "visual-check"))]
impl ShelbiWindow {
    /// The Documentation, once shown.
    #[cfg(feature = "visual-check")]
    pub(crate) fn offscreen_docs(&self) -> Option<Entity<DocsView>> {
        self.docs.clone()
    }

    /// The Jobs and Reminders screen, once shown.
    #[cfg(test)]
    pub(crate) fn offscreen_jobs_reminders(&self) -> Option<Entity<JobsRemindersView>> {
        self.jobs_reminders.clone()
    }

    /// The Jobs segment of the Jobs and Reminders screen, once shown.
    pub(crate) fn offscreen_jobs(&self, cx: &gpui::App) -> Option<Entity<crate::views::jobs::JobsView>> {
        self.jobs_reminders.as_ref()?.read(cx).jobs()
    }

    /// The Reminders segment of the Jobs and Reminders screen, once shown.
    pub(crate) fn offscreen_reminders(&self, cx: &gpui::App) -> Option<Entity<crate::views::reminders::RemindersView>> {
        self.jobs_reminders.as_ref()?.read(cx).reminders()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calls(kind: CommandKind) -> Vec<HostCall> {
        let mut calls = Vec::new();
        commands::dispatch_command(&kind, &mut calls);
        calls
    }

    #[test]
    fn the_issues_row_routes_to_the_board_not_a_stub() {
        assert_eq!(
            calls(CommandKind::ShowView(View::Issues)),
            [HostCall::ShowView(View::Issues)]
        );
    }

    #[test]
    fn the_orchestrator_row_routes_to_the_chat() {
        assert_eq!(
            calls(CommandKind::ShowView(View::Session("orch".into()))),
            [HostCall::ShowView(View::Session("orch".into()))]
        );
        assert!(is_chat(&View::Session("orch".into())));
        assert!(!is_chat(&View::Session("alpha".into())));
        assert!(!is_chat(&View::Issues));
    }

    #[test]
    fn a_workspace_row_routes_to_the_workspace_view() {
        // Selecting a workspace (its row, or the palette's `workspace:<name>`)
        // shows its session view, which the window draws as the Workspace view.
        assert_eq!(
            calls(CommandKind::FocusWorkspace {
                workspace: "alpha".into()
            }),
            [HostCall::ShowView(View::Session("alpha".into()))]
        );
        assert_eq!(workspace_name(&View::Session("alpha".into())), Some("alpha"));
        assert_eq!(workspace_name(&View::Session("orch".into())), None);
        assert_eq!(workspace_name(&View::Issues), None);
    }

    #[test]
    fn a_focused_terminal_keeps_every_key_but_the_global_chords() {
        let keymaps = shelbi_state::keymap::validate_keymaps_yaml("", None).0;
        let chord = |spec: &str| {
            let ks = gpui::Keystroke::parse(&crate::keys::test_keys::app_spec(spec)).unwrap();
            chord_from_keystroke(&ks).unwrap()
        };
        // The palette chord (⌘K, Ctrl+Shift+K), the Zen toggle.
        // So are New Tab and New Window (⌘T ⌘N, Ctrl+Shift+T Ctrl+Shift+N).
        for spec in ["cmd-k", "alt-z", "cmd-t", "cmd-n"] {
            assert!(takes_from_terminal(&keymaps, chord(spec)), "{spec}");
        }
        if crate::keys::MAC {
            // ⌘⇧N was New Window's; a terminal program may have it now.
            assert!(!takes_from_terminal(&keymaps, chord("cmd-shift-n")));
        }
        // Ctrl+H back to the sidebar, Ctrl+L to the main area, the palette:
        // the window's on macOS. On Linux the terminal keeps every plain
        // Ctrl key, and Ctrl+Shift+H stands in for Ctrl+H.
        for spec in ["ctrl-h", "ctrl-l", "ctrl-space", "ctrl-p"] {
            assert_eq!(takes_from_terminal(&keymaps, chord(spec)), crate::keys::MAC, "{spec}");
        }
        if !crate::keys::MAC {
            assert!(takes_from_terminal(&keymaps, chord("ctrl-shift-h")));
        }
        // Typing, Backspace (never mistaken for Ctrl+H), Shift+Enter, other
        // control keys reach the session.
        for spec in ["h", "backspace", "shift-enter", "enter", "ctrl-c", "ctrl-a", "alt-b", "ctrl-w", "ctrl-v"] {
            assert!(!takes_from_terminal(&keymaps, chord(spec)), "{spec}");
        }
        // The tab steps, every way the platform reports them: ⇧⌘] and ⇧⌘[
        // on macOS; Ctrl+PageDown / PageUp and Ctrl+Tab / Ctrl+Shift+Tab
        // elsewhere, plain Ctrl or not (terminal emulators' own tab keys).
        let steps: &[&str] = if crate::keys::MAC {
            &["cmd-shift-]", "cmd-}", "cmd-shift-}", "cmd-shift-[", "cmd-{"]
        } else {
            &["ctrl-pagedown", "ctrl-pageup", "ctrl-tab", "ctrl-shift-tab"]
        };
        for spec in steps {
            let ks = gpui::Keystroke::parse(spec).unwrap();
            assert!(takes_from_terminal(&keymaps, chord_from_keystroke(&ks).unwrap()), "{spec}");
        }
        // A plain Ctrl+letter a user binds to a step stays the terminal's on
        // Linux, as every Ctrl key there does.
        let yaml = "defaults:\n  global:\n    next_tab: ctrl-y\n";
        let custom = shelbi_state::keymap::validate_keymaps_yaml(yaml, None).0;
        let ctrl_y = chord_from_keystroke(&gpui::Keystroke::parse("ctrl-y").unwrap()).unwrap();
        assert_eq!(takes_from_terminal(&custom, ctrl_y), crate::keys::MAC);
    }

    #[test]
    fn the_review_panels_decisions_run_through_the_registry_and_the_daemon() {
        // The Review view emits these for Approve and Reject.
        assert_eq!(
            calls(CommandKind::ApproveReview { id: "t1".into() }),
            [HostCall::ApproveReview("t1".into())]
        );
        assert_eq!(
            calls(CommandKind::RejectReview {
                id: "t1".into(),
                reason: String::new()
            }),
            [HostCall::AskRejectReason("t1".into())],
            "Reject asks for the reason first"
        );
        assert_eq!(
            calls(CommandKind::RejectReview {
                id: "t1".into(),
                reason: "flaky test".into()
            }),
            [HostCall::RejectReview("t1".into(), "flaky test".into())]
        );
        // All three reach the daemon, so they wait for bootstrap and are
        // refused while a relaunch is pending.
        for kind in [
            CommandKind::ApproveReview { id: "t1".into() },
            CommandKind::RejectReview {
                id: "t1".into(),
                reason: String::new(),
            },
            CommandKind::LoadReview { task_id: "t1".into() },
        ] {
            assert!(commands::sends_to_daemon(&kind), "{kind:?}");
        }
        // A review row opens the review flow.
        assert_eq!(
            calls(CommandKind::LoadReview { task_id: "t1".into() }),
            [HostCall::LoadReview("t1".into())]
        );
    }

    #[test]
    fn board_mutations_reach_the_board() {
        for kind in [
            CommandKind::MoveIssue {
                id: "t1".into(),
                to_status: "done".into(),
            },
            CommandKind::StartIssue { id: "t1".into() },
            CommandKind::EditIssue { id: "t1".into() },
            CommandKind::SetIssueWorkflow {
                id: "t1".into(),
                workflow: "subtask".into(),
            },
            CommandKind::DeleteIssue { id: "t1".into() },
        ] {
            assert_eq!(calls(kind.clone()), [HostCall::IssueCommand(kind)]);
        }
    }
}
