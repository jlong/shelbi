//! The launch window (`launch-desktop`, Figma "Startup · Projects and
//! remote sessions" 2539:10949 and "Startup · No projects yet" 2544:10318):
//! what the app opens when it starts with no daemon running
//! ([`shelbi_app::launch::route`]), and what File ▸ Show Launch Screen
//! brings up. The same view is a New tab's content (`new-tab-launch`): the
//! tab bar's `+` opens one in a project window ([`LaunchView::in_tab`]), and
//! what is picked there lands in that tab rather than in a window of its own
//! ([`Deps`] says where each choice goes).
//!
//! A 900 × 620 window, traffic lights over its left panel: "Welcome to
//! Shelbi", the line under it, Add project and Connect to remote. The right
//! panel (`ms-new-tab-machines`, `Plans/desktop-machine-switcher.md` 5.2)
//! lists the projects on the view's machine ([`Place::machine`]: "Projects
//! on mac1" from [`LaunchModel`], most recently opened first; "Projects on
//! devbox" from the app's machine registry's listing), then "Remote
//! machines" ([`machine_rows`]): one row per recent machine by recency, This
//! Mac first on a remote window's New tab, the view's own machine never
//! listed, with "Machines you connect to show here." when there's none. With
//! nothing at all to list (this Mac, no project, no machine), "No projects
//! yet", where Add project is the Primary button.
//!
//! - A machine row (its dot, name, `user@host` and what is known, and its
//!   status word or Connect) picks the machine on a click anywhere on it, or
//!   Return ([`Deps::machine`]): a New tab's window moves there (connecting
//!   it first when it isn't up); the launch window opens or raises a window
//!   on it. ⌥-click, or Open in New Window in its context menu, opens a new
//!   window on it instead. The context menu also has Disconnect (held) or
//!   Remove from Recents (not held).
//!
//! - Under those, "On your tailnet" (`tn-picker-desktop`,
//!   `Plans/tailnet-machines.md` section 5): the tailnet's machines not listed
//!   yet, five and then Show all. A row is a machine row: picking one connects
//!   to it. They are read when the view opens and while it is up. With none,
//!   which is everyone without Tailscale, there's no heading either, and they
//!   never replace "No projects yet".
//!
//! - A project opens through [`launch::open_project`]: off the UI thread, the
//!   app's bootstrap starts the daemon ([`LaunchDaemon`]), the project is
//!   stamped as opened, and its window opens; the launch window closes as
//!   soon as any project window opens ([`project_window_opened`]). The row
//!   shows a spinner meanwhile, and a failure shows under the lists.
//! - Add project opens the Add Project wizard; the project it creates opens
//!   in a window of its own (and this one closes).
//! - Connect to remote opens the Connect to Remote Session dialog over this
//!   window ([`ConnectDialog`]); a recent session's Connect reconnects to it
//!   ([`launch::connect_remote`]), moving it to the top.
//! - Open Shell (`desktop-open-shell`), on a New tab on this Mac only
//!   ([`LaunchView::offers_shell`]: never the launch window, the "No
//!   projects yet" first run or a remote's New tab), turns the tab into a
//!   login shell: the view tells its window ([`OpenShell`]), which opens it.
//!
//! Keys: ↑ / ↓ move through the rows (the pointer over a row selects it too;
//! the first starts selected, as the frame draws it), Return opens the
//! selected row (Add project when there are none), ⌘W closes the window
//! (the last one quits the app, as any window's).

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    deferred, div, prelude::*, px, AnyElement, App, ClickEvent, Context, Div, Entity, EventEmitter, FocusHandle,
    Focusable, Global, KeyDownEvent, MouseButton, MouseDownEvent, Role, SharedString, Stateful, Subscription, Task, Window,
    WindowHandle,
};
use shelbi_app::add_project_wizard::Origin;
use shelbi_app::launch::machine_rows::{
    self, MachineFacts, MachineList, MachineRow, RowMenuItem, Trailing, CONNECT_LABEL, MACHINES_EMPTY,
    MACHINES_HEADING, SHOW_ALL_LABEL, TAILNET_HEADING, TAILNET_SHOWN,
};
use shelbi_app::launch::machines::{Dot, MachineId, MachineStatus};
use shelbi_app::launch::remote::RemoteError;
use shelbi_app::launch::shell;
use shelbi_app::launch::{
    self, LaunchAction, LaunchModel, LaunchState, RecentRemotes, RemoteSession, ADD_PROJECT_LABEL,
    TailnetPeer, CONNECT_REMOTE_LABEL, EMPTY_BODY, EMPTY_TITLE, WELCOME_INTRO, WELCOME_TITLE,
};
use shelbi_app::source::ProjectKey;
use shelbi_state::keymap::{Key as Code, KeyChord, Mods};
use shelbi_state::tailnet::Offline;

use super::connect_remote::{ConnectDialog, ConnectEvent};
use super::remote_session::RemotePick;
use super::tailnet_menu::watch_peers;
use crate::app::CloseWindow;
use crate::assets::{heroicon, icons};
use crate::elements::placed::placed;
use crate::elements::spinner;
use crate::elements::window_controls;
use crate::keys::chord_from_keystroke;
use crate::machine_registry::MachineRegistry;
use crate::platform::launch::{services, tailnet_peers, Booted, BootstrapDaemon, LaunchServices};
use crate::theme::card;
use crate::theme::style::{self, ButtonContent, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::{self, Theme};

/// The window's size (the frames').
pub const SIZE: (f32, f32) = (900.0, 620.0);
/// The window's title (the title bar hides it; the Window menu shows it).
pub const TITLE: &str = "Shelbi";
/// The left panel's width and the column its words and buttons sit in.
const LEFT_W: f32 = 320.0;
const LEFT_INNER_W: f32 = 256.0;
/// Both panels' inset; the right one starts lower, under the title bar.
const INSET: f32 = 32.0;
const RIGHT_TOP: f32 = 56.0;
/// A card's corners.
const CARD_RADIUS: f32 = 12.0;
/// The empty state's title (Desktop/Heading in this frame: 18 / 28
/// semibold) and its line's width.
const EMPTY_TITLE_SIZE: f32 = 18.0;
const EMPTY_BODY_W: f32 = 360.0;
/// A machine's dot: the switcher's 16pt glyph, centered in a slot as wide
/// as a project row's folder, so the machine and project titles line up.
const DOT_GLYPH: f32 = 16.0;

/// The daemon start behind opening a project, and the bootstrap run it
/// leaves for the windows to share.
pub trait LaunchDaemon: launch::DaemonStarter {
    fn take(&self) -> Option<Booted> {
        None
    }
}

impl LaunchDaemon for BootstrapDaemon {
    fn take(&self) -> Option<Booted> {
        BootstrapDaemon::take(self)
    }
}

impl LaunchDaemon for launch::SharedDaemon {}

#[cfg(test)]
impl LaunchDaemon for launch::FakeDaemon {}

/// Reads the launch screen's rows (blocking: run off the UI thread).
pub type LoadFn = dyn Fn(&RecentRemotes) -> LaunchModel + Send + Sync;
/// The daemon start for one open.
pub type DaemonFn = dyn Fn(&mut App) -> Arc<dyn LaunchDaemon>;
/// Opens the project's window.
pub type OpenFn = dyn Fn(&str, &mut App);
/// Runs Add project.
pub type AddFn = dyn Fn(&mut App);
/// Opens a remote session connected to (and remembered).
pub type RemoteFn = dyn Fn(RemotePick, &mut App);
/// Opens a project on the view's remote machine (a remote New tab's row).
pub type FarFn = dyn Fn(ProjectKey, &mut App);
/// Goes to a machine picked under "Remote machines".
pub type MachineFn = dyn Fn(MachinePick, &mut App);

/// A machine picked on a machine row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachinePick {
    pub machine: MachineId,
    /// A new window on it (⌥-click, Open in New Window) rather than this
    /// window moving there (a New tab), or the window already on it coming
    /// up (the launch window).
    pub new_window: bool,
}

/// What the view runs; a test swaps in its own (a canned model, a fake
/// daemon, recorders for where it went).
#[derive(Clone)]
pub struct Deps {
    pub load: Arc<LoadFn>,
    pub daemon: Rc<DaemonFn>,
    pub open: Rc<OpenFn>,
    pub add: Rc<AddFn>,
    pub remote: Rc<RemoteFn>,
    pub far: Rc<FarFn>,
    pub machine: Rc<MachineFn>,
}

impl Deps {
    /// The real machine.
    pub fn real() -> Self {
        Deps {
            load: Arc::new(|recents| {
                LaunchModel::load(recents).unwrap_or_else(|e| {
                    tracing::warn!(error = %e, "couldn't list the projects");
                    LaunchModel {
                        remotes: recents.load(),
                        machines: recents.machines(),
                        ..LaunchModel::default()
                    }
                })
            }),
            daemon: Rc::new(|cx| match crate::app::running_cli(cx) {
                // A window has bootstrapped: the CLI's launcher is installed.
                Some(_) => Arc::new(launch::SharedDaemon),
                None => Arc::new(BootstrapDaemon::new(crate::app::client_id(cx))),
            }),
            open: Rc::new(crate::app::open_project_window),
            add: Rc::new(|cx| super::add_project::show(Origin::Workspace, None, cx)),
            remote: Rc::new(crate::views::remote_session::open_pick),
            far: Rc::new(|key, cx| {
                crate::app::open_machine_window(MachineId::from_host(key.host()), Some(key), false, cx);
            }),
            machine: Rc::new(|pick, cx| {
                crate::app::open_machine_window(pick.machine, None, pick.new_window, cx);
            }),
        }
    }
}

/// Where a launch view is: the machine it lists the projects of (a New tab's
/// window's; the launch window's is this Mac), and the projects (by name) the
/// window left open on each other machine, for the machine rows' lines.
#[derive(Debug, Clone)]
pub struct Place {
    pub machine: MachineId,
    pub away: BTreeMap<MachineId, Vec<String>>,
}

impl Default for Place {
    /// This Mac, nothing left open elsewhere (the launch window's).
    fn default() -> Self {
        Place {
            machine: MachineId::Local,
            away: BTreeMap::new(),
        }
    }
}

/// What draws a launch view: the launch window, or a project window's New
/// tab, under the tab bar. The window's own chrome (its menu bar, its
/// translucency, ⌘W closing it, the title bar over the lists) is the launch
/// window's alone; a tab leaves those to the window it is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Host {
    Window,
    Tab,
}

/// Open Shell was picked on a New tab: its window opens a login shell in the
/// tab's place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenShell;

/// The open launch window, so asking again brings it up.
#[derive(Default)]
struct OpenLaunch(Option<WindowHandle<LaunchView>>);

impl Global for OpenLaunch {}

/// A test's [`Deps`] for every launch window it opens.
#[cfg(test)]
pub struct TestDeps(pub Deps);

#[cfg(test)]
impl Global for TestDeps {}

/// The [`Deps`] a launch view runs on: a test's, else the real machine's.
pub fn deps(cx: &App) -> Deps {
    #[cfg(test)]
    if let Some(d) = cx.try_global::<TestDeps>() {
        return d.0.clone();
    }
    let _ = cx;
    Deps::real()
}

/// The open launch window, if any.
pub fn open_window(cx: &App) -> Option<WindowHandle<LaunchView>> {
    cx.try_global::<OpenLaunch>().and_then(|o| o.0)
}

/// Open the launch window, or bring the open one up.
pub fn show(cx: &mut App) -> Option<WindowHandle<LaunchView>> {
    if let Some(open) = open_window(cx) {
        if open.update(cx, |_, window, _| window.activate_window()).is_ok() {
            return Some(open);
        }
    }
    let deps = deps(cx);
    let opened = cx.open_window(super::about::options(TITLE, SIZE, false, cx), move |window, cx| {
        cx.new(|cx| LaunchView::new(deps, window, cx))
    });
    match opened {
        Ok(handle) => {
            cx.set_global(OpenLaunch(Some(handle)));
            cx.activate(true);
            Some(handle)
        }
        Err(e) => {
            tracing::error!(error = %e, "could not open the launch window");
            None
        }
    }
}

/// Connect to Remote Session… with no project window to open it over (the
/// launch window frontmost, or no window at all): the launch window comes
/// up with the dialog over it.
pub fn connect_remote(cx: &mut App) {
    if let Some(handle) = show(cx) {
        let _ = handle.update(cx, |this, window, cx| this.open_connect(window, cx));
    }
}

/// A project window opened: the launch window has done its job and closes.
pub fn project_window_opened(cx: &mut App) {
    let Some(handle) = open_window(cx) else {
        return;
    };
    cx.set_global(OpenLaunch(None));
    // After this update: the project window is in the app's list by then,
    // so closing this one never reads as the last window closing.
    cx.defer(move |cx| {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    });
}

/// The registry's input while the launch window is frontmost: no project,
/// so only what needs none, the Connect dialog and this screen among them.
pub fn command_model() -> shelbi_app::command::CommandModel {
    shelbi_app::command::CommandModel {
        launch_screen: true,
        remote_connect: true,
        ..Default::default()
    }
}

/// A row on the launch screen or in the Connect dialog (Figma's Horizontal
/// Card, 2565:13541): the folder, the title over the line under it, and
/// `trailing` (a session's Connect, a spinner) at the right. `selected`
/// paints the hovered card's fill.
pub fn card(
    id: impl Into<SharedString>,
    title: String,
    subtitle: String,
    selected: bool,
    trailing: Option<AnyElement>,
    theme: &Theme,
) -> Stateful<Div> {
    let folder = heroicon(icons::FOLDER_LARGE).text_color(theme.icon).into_any_element();
    card_led(id, folder, title, subtitle, selected, trailing, theme)
}

/// [`card`] with `lead` in the folder's place (a machine's dot).
pub fn card_led(
    id: impl Into<SharedString>,
    lead: AnyElement,
    title: String,
    subtitle: String,
    selected: bool,
    trailing: Option<AnyElement>,
    theme: &Theme,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    let selector = id.clone();
    div()
        .id(id)
        .debug_selector(move || selector.to_string())
        .role(Role::ListItem)
        .aria_label(title.clone())
        .aria_selected(selected)
        .flex()
        .items_center()
        .gap(px(12.0))
        .w_full()
        .p(px(12.0))
        .rounded(px(CARD_RADIUS))
        .when(selected, |d| d.bg(theme.background))
        .child(lead)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .type_style(Type::BaseSemibold)
                        .text_color(theme.text_loud)
                        .truncate()
                        .child(title),
                )
                .child(
                    div()
                        .type_style(Type::Small)
                        .text_color(theme.muted)
                        .truncate()
                        .child(subtitle),
                ),
        )
        .children(trailing)
}

/// A machine's status dot: a 16pt glyph (the switcher's) in a slot as wide
/// as a card's folder, a disc for green, yellow and red, a gray ring for a
/// machine that isn't held. Red is `theme.error` until the switcher's `icon_red` token lands
/// (`ms-switcher-ui`).
pub fn machine_dot(id: impl Into<SharedString>, dot: Dot, theme: &Theme) -> Stateful<Div> {
    let (icon, color) = match dot {
        Dot::Green => (icons::CIRCLE_SOLID_MENU, theme.icon_green),
        Dot::Yellow => (icons::CIRCLE_SOLID_MENU, theme.icon_yellow),
        Dot::Red => (icons::CIRCLE_SOLID_MENU, theme.error),
        Dot::Hollow => (icons::CIRCLE_MENU, theme.gray),
    };
    let id: SharedString = id.into();
    let selector = id.clone();
    div()
        .id(id)
        .debug_selector(move || selector.to_string())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(crate::assets::ICON_SIZE_LARGE)
        .child(heroicon(icon).size(px(DOT_GLYPH)).text_color(color))
}

/// One row the keyboard moves through, in order: the projects on the view's
/// machine, then the machines, then the tailnet's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    /// A project on this Mac (a local view).
    Local(launch::LocalProject),
    /// A project on the view's remote machine, from its listing.
    Far { key: ProjectKey, label: String, path: String },
    Machine(MachineRow),
    /// The rest of the tailnet's machines.
    ShowAll,
}

/// What the app's registry and the window know about the machines.
struct Facts<'a> {
    registry: Option<&'a MachineRegistry>,
    away: &'a BTreeMap<MachineId, Vec<String>>,
}

impl MachineFacts for Facts<'_> {
    fn status(&self, host: &str) -> MachineStatus {
        self.registry.map_or(MachineStatus::Recent, |r| r.status(host))
    }

    fn held(&self) -> Vec<String> {
        self.registry.map(|r| r.held()).unwrap_or_default()
    }

    fn user(&self, host: &str) -> Option<String> {
        Some(self.registry?.remote(host)?.session.user.clone())
    }

    fn offline(&self, host: &str) -> Option<Offline> {
        self.registry?.offline(host)
    }

    fn open_here(&self, machine: &MachineId) -> Vec<String> {
        self.away.get(machine).cloned().unwrap_or_default()
    }
}

/// A machine row's context menu, open.
struct RowMenu {
    row: MachineRow,
    /// Where it opened (the pointer).
    anchor: style::Anchor,
}

/// The launch screen: the launch window's root view, or a New tab's content
/// ([`Host`]).
pub struct LaunchView {
    host: Host,
    /// The machine it lists the projects of, and what the window left on
    /// the others.
    place: Place,
    /// This Mac's short host name ("Projects on mac1", This Mac's row).
    local_name: String,
    model: LaunchModel,
    /// The tailnet's machines, as last read.
    peers: Vec<TailnetPeer>,
    /// Show all was picked.
    all_peers: bool,
    _reading_peers: Task<()>,
    /// The keyboard's row ([`Self::rows`]).
    selected: usize,
    /// The row being opened or reconnected.
    busy: Option<usize>,
    error: Option<String>,
    dialog: Option<(Entity<ConnectDialog>, Subscription)>,
    /// Bumped per load: a load's late answer never replaces a newer one.
    load: u64,
    /// A machine row's context menu, while open.
    menu: Option<RowMenu>,
    /// The app's machines: their status, listings and hold, observed.
    registry: Entity<MachineRegistry>,
    /// Held while it lists machines: what Tailscale says about them is kept
    /// up to date ([`MachineRegistry::show_machines`]).
    _shows_machines: Option<Rc<()>>,
    focus: FocusHandle,
    services: LaunchServices,
    deps: Deps,
    _subscriptions: Vec<Subscription>,
}

impl LaunchView {
    /// The launch window's view (on this Mac).
    pub fn new(deps: Deps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::hosted(Host::Window, Place::default(), deps, window, cx)
    }

    /// A New tab's, on its window's machine (`place`): the window it is in
    /// keeps its own theme and menus.
    pub fn in_tab(deps: Deps, place: Place, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::hosted(Host::Tab, place, deps, window, cx)
    }

    fn hosted(host: Host, place: Place, deps: Deps, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let registry = crate::machine_registry::registry(cx);
        // A machine's dot, word and line follow it; a remote's projects
        // come with its listing.
        let mut subscriptions = vec![cx.observe(&registry, |_, _, cx| cx.notify())];
        if host == Host::Window {
            theme::window::apply_to(window, cx);
            subscriptions.push(theme::follow_system(window, cx));
            // Frontmost, the menu bar is this window's: no project, the
            // Connect dialog's item live.
            subscriptions.push(cx.observe_window_activation(window, |_, window, cx| {
                if window.is_window_active() {
                    install_menus(cx);
                }
            }));
            install_menus(cx);
        }
        let mut this = LaunchView {
            host,
            place,
            local_name: launch::machines::local_name(),
            model: LaunchModel::default(),
            peers: Vec::new(),
            all_peers: false,
            _reading_peers: watch_peers(tailnet_peers(cx), Self::set_peers, cx),
            selected: 0,
            busy: None,
            error: None,
            dialog: None,
            load: 0,
            menu: None,
            registry,
            _shows_machines: None,
            focus,
            services: services(cx),
            deps,
            _subscriptions: subscriptions,
        };
        this.reload(cx);
        this
    }

    /// Take the keyboard (the New tab coming up).
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    #[cfg(test)]
    pub fn host(&self) -> Host {
        self.host
    }

    #[cfg(test)]
    pub fn model(&self) -> &LaunchModel {
        &self.model
    }

    #[cfg(test)]
    pub fn selected(&self) -> usize {
        self.selected
    }

    #[cfg(test)]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// The machine it lists the projects of.
    #[cfg(test)]
    pub fn machine(&self) -> &MachineId {
        &self.place.machine
    }

    /// Whether a machine row's context menu is open.
    #[cfg(test)]
    pub fn menu_open(&self) -> bool {
        self.menu.is_some()
    }

    /// Whether the left column offers Open Shell: on a New tab, with
    /// something to list on this Mac ([`shell::offers_shell`]) or on any
    /// remote, whose shell opens there.
    pub fn offers_shell(&self, cx: &App) -> bool {
        let tab = self.host == Host::Tab;
        match &self.place.machine {
            MachineId::Local => shell::offers_shell(tab, self.state(cx)),
            MachineId::Host(_) => tab,
        }
    }

    /// The machine's name as its heading says it ("mac1", "devbox").
    fn machine_name(&self) -> String {
        match &self.place.machine {
            MachineId::Local => self.local_name.clone(),
            MachineId::Host(host) => shelbi_app::remote_window::bare_host(host).to_string(),
        }
    }

    /// The project rows: this Mac's registered projects, or the remote
    /// machine's from its listing (none until the registry has one).
    fn project_rows(&self, cx: &App) -> Vec<Row> {
        match &self.place.machine {
            MachineId::Local => self.model.projects.iter().cloned().map(Row::Local).collect(),
            MachineId::Host(host) => {
                let registry = self.registry.read(cx);
                let Some(remote) = registry.remote(host) else {
                    return Vec::new();
                };
                remote
                    .listing
                    .projects
                    .iter()
                    .map(|p| Row::Far {
                        key: ProjectKey::remote(host, &p.name),
                        label: p.label.clone().unwrap_or_else(|| p.name.clone()),
                        path: p.path.clone(),
                    })
                    .collect()
            }
        }
    }

    /// The machine rows ([`machine_rows`]).
    pub fn machine_rows(&self, cx: &App) -> Vec<MachineRow> {
        let facts = Facts {
            registry: Some(self.registry.read(cx)),
            away: &self.place.away,
        };
        MachineList {
            on: &self.place.machine,
            local_name: &self.local_name,
            recent: &self.model.machines,
            sessions: &self.model.remotes,
            now: chrono::Utc::now(),
        }
        .rows(&facts)
    }

    /// Every row the keyboard moves through: the projects, the machines, then
    /// the tailnet's other machines, the first few until Show all.
    pub fn rows(&self, cx: &App) -> Vec<Row> {
        let mut rows = self.project_rows(cx);
        let machines = self.machine_rows(cx);
        if rows.is_empty() && machines.is_empty() {
            // A first run: "No projects yet" stays up.
            return rows;
        }
        let mut tailnet = machine_rows::tailnet_rows(&self.peers, &self.place.machine, &machines, chrono::Utc::now());
        let has_more = !self.all_peers && tailnet.len() > TAILNET_SHOWN;
        if has_more {
            tailnet.truncate(TAILNET_SHOWN);
        }
        rows.extend(machines.into_iter().chain(tailnet).map(Row::Machine));
        rows.extend(has_more.then_some(Row::ShowAll));
        rows
    }

    /// The tailnet's machines were read.
    fn set_peers(&mut self, peers: Vec<TailnetPeer>, cx: &mut Context<Self>) {
        if self.peers != peers {
            self.peers = peers;
            self.selected = self.selected.min(self.rows(cx).len().saturating_sub(1));
            cx.notify();
        }
    }

    /// Which right panel shows: the empty state only on this Mac with no
    /// project and no machine (a remote's always lists This Mac).
    pub fn state(&self, cx: &App) -> LaunchState {
        if self.rows(cx).is_empty() {
            LaunchState::NoProjects
        } else {
            LaunchState::Projects
        }
    }

    /// The open Connect dialog.
    pub fn dialog(&self) -> Option<Entity<ConnectDialog>> {
        self.dialog.as_ref().map(|(d, _)| d.clone())
    }

    /// Read the rows off the UI thread.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.load += 1;
        let load = self.load;
        let (read, recents) = (self.deps.load.clone(), self.services.recents.clone());
        let work = cx.background_executor().spawn(async move { read(&recents) });
        cx.spawn(async move |this, cx| {
            let model = work.await;
            let _ = this.update(cx, |this, cx| {
                if load == this.load {
                    this.model = model;
                    match this.model.machines.is_empty() {
                        true => this._shows_machines = None,
                        false if this._shows_machines.is_some() => {}
                        false => this._shows_machines = Some(this.registry.update(cx, |r, cx| r.show_machines(cx))),
                    }
                    this.selected = this.selected.min(this.rows(cx).len().saturating_sub(1));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Open the Connect to Remote Session dialog over the window (once).
    pub fn open_connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_connect_with(None, window, cx);
    }

    /// [`Self::open_connect`], on a host that failed and why.
    fn open_connect_with(&mut self, failed: Option<(String, RemoteError)>, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        let dialog = cx.new(|cx| match failed {
            Some((host, error)) => ConnectDialog::with_host(&host, Some(&error), window, cx),
            None => ConnectDialog::new(window, cx),
        });
        let sub = cx.subscribe_in(&dialog, window, |this, _, event: &ConnectEvent, window, cx| match event {
            ConnectEvent::Closed(pick) => {
                this.dialog = None;
                this.focus.focus(window, cx);
                if let Some(pick) = pick {
                    this.connected(pick.clone(), cx);
                }
                cx.notify();
            }
        });
        self.dialog = Some((dialog, sub));
        cx.notify();
    }

    /// Pick a row, a button or a key: what it does.
    pub fn perform(&mut self, action: LaunchAction, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        match action {
            LaunchAction::OpenProject(slug) => self.open_project(slug, cx),
            LaunchAction::AddProject => {
                let add = self.deps.add.clone();
                // After this update, so the wizard's first frame isn't nested
                // in ours.
                cx.defer(move |cx| add(cx));
            }
            LaunchAction::ConnectToRemote => self.open_connect(window, cx),
            LaunchAction::Reconnect(session) => self.reconnect(session, window, cx),
            LaunchAction::OpenShell => {
                if self.offers_shell(cx) {
                    cx.emit(OpenShell);
                }
            }
        }
    }

    /// Pick row `row`: open its project (on this Mac through
    /// [`Self::perform`], on the remote straight to the window: its daemon
    /// is the far one's), or go to its machine.
    pub fn pick(&mut self, row: Row, new_window: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.menu = None;
        match row {
            Row::Local(project) => self.perform(LaunchAction::OpenProject(project.slug), window, cx),
            Row::Far { key, .. } => {
                let far = self.deps.far.clone();
                cx.defer(move |cx| far(key, cx));
            }
            Row::Machine(machine) => self.pick_machine(machine.id, new_window, cx),
            // The keyboard stays put, on the first of the rest.
            Row::ShowAll => {
                self.all_peers = true;
                cx.notify();
            }
        }
    }

    /// Go to `machine` ([`Deps::machine`]): after this update, so the window
    /// that moves (and drops this view) isn't mid-update.
    fn pick_machine(&mut self, machine: MachineId, new_window: bool, cx: &mut Context<Self>) {
        tracing::info!(?machine, new_window, "a machine picked on the launch screen");
        let go = self.deps.machine.clone();
        cx.defer(move |cx| go(MachinePick { machine, new_window }, cx));
    }

    /// A context menu item on `row`.
    pub fn choose_menu(&mut self, row: &MachineRow, item: RowMenuItem, cx: &mut Context<Self>) {
        self.menu = None;
        match (item, &row.id) {
            (RowMenuItem::OpenInNewWindow, id) => self.pick_machine(id.clone(), true, cx),
            (RowMenuItem::Disconnect, MachineId::Host(host)) => {
                let host = host.clone();
                self.registry.update(cx, |r, cx| r.disconnect(&host, cx));
            }
            (RowMenuItem::RemoveFromRecents, MachineId::Host(host)) => self.forget_machine(host.clone(), cx),
            // This Mac offers neither.
            (RowMenuItem::Disconnect | RowMenuItem::RemoveFromRecents, MachineId::Local) => {}
        }
        cx.notify();
    }

    /// Remove from Recents: the machine and its sessions go from the recent
    /// list (off the UI thread), and the list is read again. A machine held
    /// meanwhile is still listed (the registry has it).
    fn forget_machine(&mut self, host: String, cx: &mut Context<Self>) {
        let recents = self.services.recents.clone();
        let work = cx.background_executor().spawn(async move { recents.forget_machine(&host) });
        cx.spawn(async move |this, cx| {
            if let Err(error) = work.await {
                tracing::warn!(%error, "couldn't remove the machine from the recent list");
            }
            let _ = this.update(cx, |this, cx| this.reload(cx));
        })
        .detach();
    }

    /// Open a machine row's context menu at `at`.
    fn open_menu(&mut self, row: MachineRow, at: gpui::Point<gpui::Pixels>, cx: &mut Context<Self>) {
        let anchor = style::Anchor::default();
        anchor.set(Some(gpui::Bounds::new(at, gpui::Size::default())));
        self.menu = Some(RowMenu { row, anchor });
        cx.notify();
    }

    /// The row a project is on.
    fn row_of(&self, action: &LaunchAction, cx: &App) -> Option<usize> {
        let LaunchAction::OpenProject(slug) = action else {
            return None;
        };
        self.rows(cx)
            .iter()
            .position(|r| matches!(r, Row::Local(p) if &p.slug == slug))
    }

    /// Start the daemon and open `slug` (off the UI thread), then its window.
    fn open_project(&mut self, slug: String, cx: &mut Context<Self>) {
        self.busy = self.row_of(&LaunchAction::OpenProject(slug.clone()), cx);
        self.error = None;
        let daemon = (self.deps.daemon)(cx);
        let starter = daemon.clone();
        let work = cx
            .background_executor()
            .spawn(async move { launch::open_project(slug, starter.as_ref()) });
        cx.spawn(async move |this, cx| {
            let outcome = work.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                match outcome {
                    Ok(launch::LaunchOutcome::OpenProject(slug)) => {
                        if let Some((ready, events)) = daemon.take() {
                            crate::app::share_ready(ready, cx);
                            listen(events, cx);
                        }
                        (this.deps.open.clone())(&slug, cx);
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!(error = %e, "couldn't open the project");
                        this.error = Some(e.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Reconnect to a recent remote session (off the UI thread).
    fn reconnect(&mut self, session: RemoteSession, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = None;
        self.error = None;
        let LaunchServices { remote, recents } = self.services.clone();
        let host = session.host.clone();
        let work = cx
            .background_executor()
            .spawn(async move { launch::connect_remote(session, remote.as_ref(), &recents) });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = None;
                match outcome {
                    Ok(session) => this.connected(RemotePick::Session(session), cx),
                    // It needs Shelbi installed or updated: the dialog says so
                    // and offers it.
                    Err(launch::LaunchError::Remote(e)) if e.setup().is_some() => {
                        this.open_connect_with(Some((host, e)), window, cx)
                    }
                    Err(e) => this.error = Some(e.said()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Connected to `pick` (remembered): its window opens
    /// ([`crate::views::remote_session`], or the New tab's [`Deps::remote`]),
    /// and the list re-reads, so it is on top.
    fn connected(&mut self, pick: RemotePick, cx: &mut Context<Self>) {
        let session = pick.session();
        tracing::info!(host = %session.host, project = %session.project, "connected to a remote session");
        (self.deps.remote.clone())(pick, cx);
        self.reload(cx);
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        if let Some(chord) = chord_from_keystroke(&event.keystroke) {
            if self.key(chord, window, cx) {
                cx.stop_propagation();
            }
        }
    }

    /// A key the window takes.
    pub(crate) fn key(&mut self, chord: KeyChord, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if chord.mods != Mods::NONE {
            return false;
        }
        if self.menu.is_some() {
            // The context menu is the pointer's; Esc closes it.
            if chord.code != Code::Esc {
                return false;
            }
            self.menu = None;
            cx.notify();
            return true;
        }
        let rows = self.rows(cx);
        let count = rows.len();
        match chord.code {
            Code::Up if count > 0 => self.selected = self.selected.saturating_sub(1),
            Code::Down if count > 0 => self.selected = (self.selected + 1).min(count - 1),
            Code::Enter => match rows.into_iter().nth(self.selected) {
                Some(row) => self.pick(row, false, window, cx),
                None => self.perform(LaunchAction::AddProject, window, cx),
            },
            _ => return false,
        }
        cx.notify();
        true
    }

    fn select(&mut self, row: usize, cx: &mut Context<Self>) {
        if self.selected != row {
            self.selected = row;
            cx.notify();
        }
    }

    fn render_welcome(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let empty = self.state(cx) == LaunchState::NoProjects;
        let add_kind = if empty { ButtonKind::Primary } else { ButtonKind::Secondary };
        let add = style::content_button(
            "launch-add-project",
            ButtonContent::label(ADD_PROJECT_LABEL).left(icons::PLUS),
            add_kind,
            ButtonSize::Base,
            false,
            theme,
        )
        .w_full()
        .role(Role::Button)
        .aria_label(ADD_PROJECT_LABEL)
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.perform(LaunchAction::AddProject, window, cx)));
        let connect = style::content_button(
            "launch-connect-remote",
            ButtonContent::label(CONNECT_REMOTE_LABEL).left(icons::SERVER_STACK),
            ButtonKind::Secondary,
            ButtonSize::Base,
            false,
            theme,
        )
        .w_full()
        .role(Role::Button)
        .aria_label(CONNECT_REMOTE_LABEL)
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
            this.perform(LaunchAction::ConnectToRemote, window, cx)
        }));
        let shell_label = shell::open_shell_label(self.place.machine.host());
        let open_shell = self.offers_shell(cx).then(|| {
            style::content_button(
                "launch-open-shell",
                ButtonContent::label(shell_label.clone()).left(icons::COMMAND_LINE),
                ButtonKind::Secondary,
                ButtonSize::Base,
                false,
                theme,
            )
            .w_full()
            .role(Role::Button)
            .aria_label(shell_label)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.perform(LaunchAction::OpenShell, window, cx)
            }))
        });
        div()
            .debug_selector(|| "launch-welcome".into())
            .flex()
            .flex_col()
            .flex_none()
            .justify_center()
            .gap(px(24.0))
            .w(px(LEFT_W))
            .h_full()
            .p(px(INSET))
            // A window of its own has two panels; in a New tab it lies on the
            // window's background, beside the card.
            .when(self.host == Host::Window, |d| d.bg(theme.sidebar))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .w(px(LEFT_INNER_W))
                    .child(
                        div()
                            .debug_selector(|| "launch-title".into())
                            .type_style(Type::Title)
                            .text_color(theme.text_loud)
                            .child(WELCOME_TITLE),
                    )
                    .child(
                        div()
                            .type_style(Type::Base)
                            .text_color(theme.muted)
                            .child(WELCOME_INTRO),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .w(px(LEFT_INNER_W))
                    .child(add)
                    .child(connect)
                    .children(open_shell),
            )
    }

    fn render_lists(&self, theme: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let section = |id: &'static str, heading: String, rows: Vec<Stateful<Div>>, empty: Option<String>| {
            div()
                .debug_selector(move || id.into())
                .flex()
                .flex_col()
                .gap(px(8.0))
                .w_full()
                .child(
                    div()
                        .debug_selector(move || format!("{id}-heading"))
                        .type_style(Type::BaseSemibold)
                        .text_color(theme.text_loud)
                        .child(heading.clone()),
                )
                .child(
                    div()
                        .id(id)
                        .role(Role::List)
                        .aria_label(heading)
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .w_full()
                        .children(rows),
                )
                .children(empty.map(|line| {
                    div()
                        .debug_selector(move || format!("{id}-empty"))
                        .type_style(Type::Small)
                        .text_color(theme.muted)
                        .child(line)
                }))
        };
        let spinner_at = |row: usize| {
            (self.busy == Some(row)).then(|| {
                spinner::spinner_sized(format!("launch-row-{row}-spinner"), theme.icon, 16.0).into_any_element()
            })
        };
        let hover = |row: usize| {
            cx.listener(move |this: &mut Self, hovered: &bool, _, cx| {
                if *hovered {
                    this.select(row, cx);
                }
            })
        };
        let rows = self.rows(cx);
        let mut projects: Vec<Stateful<Div>> = Vec::new();
        let mut machines: Vec<Stateful<Div>> = Vec::new();
        let mut tailnet: Vec<Stateful<Div>> = Vec::new();
        let registry = self.registry.read(cx);
        for (row, item) in rows.iter().enumerate() {
            let picked = item.clone();
            let click = cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.pick(picked.clone(), event.modifiers().alt, window, cx)
            });
            match item {
                Row::Local(p) => projects.push(
                    card(format!("launch-project-{row}"), p.label.clone(), p.display_path.clone(), row == self.selected, spinner_at(row), theme)
                        .cursor_pointer()
                        .on_hover(hover(row))
                        .on_click(click),
                ),
                Row::Far { label, path, .. } => projects.push(
                    card(format!("launch-project-{row}"), label.clone(), path.clone(), row == self.selected, None, theme)
                        .cursor_pointer()
                        .on_hover(hover(row))
                        .on_click(click),
                ),
                Row::ShowAll => tailnet.push(
                    div()
                        .id("launch-tailnet-all")
                        .debug_selector(|| "launch-tailnet-all".into())
                        .role(Role::Button)
                        .aria_label(SHOW_ALL_LABEL)
                        .p(px(12.0))
                        .rounded(px(CARD_RADIUS))
                        .when(row == self.selected, |d| d.bg(theme.background))
                        .type_style(Type::SmallMedium)
                        .text_color(theme.foreground)
                        .cursor_pointer()
                        .on_hover(hover(row))
                        .on_click(click)
                        .child(SHOW_ALL_LABEL),
                ),
                Row::Machine(m) => {
                    let (list, kind) = match m.from_tailnet {
                        true => (&mut tailnet, "tailnet"),
                        false => (&mut machines, "machine"),
                    };
                    let i = list.len();
                    let status = match &m.id {
                        MachineId::Local => MachineStatus::Connected,
                        MachineId::Host(host) => registry.status(host),
                    };
                    let id = match m.id {
                        MachineId::Local => "launch-machine-local".to_string(),
                        MachineId::Host(_) => format!("launch-{kind}-{i}"),
                    };
                    let trailing = match m.trailing {
                        // The whole row connects: the button is where the eye
                        // goes, and a click on it is the row's.
                        Trailing::Connect => style::button(
                            format!("{id}-connect"),
                            CONNECT_LABEL,
                            ButtonKind::Secondary,
                            ButtonSize::Small,
                            false,
                            theme,
                        )
                        .role(Role::Button)
                        .aria_label(format!("{CONNECT_LABEL} {}", m.title))
                        .into_any_element(),
                        Trailing::Word(word) => div()
                            .debug_selector({
                                let id = id.clone();
                                move || format!("{id}-status")
                            })
                            .flex_none()
                            .type_style(Type::Small)
                            .text_color(theme.muted)
                            .child(word)
                            .into_any_element(),
                    };
                    let lead = machine_dot(format!("{id}-dot"), m.dot, theme).into_any_element();
                    let spoken = m.spoken(&status, chrono::Utc::now());
                    let menu_row = m.clone();
                    list.push(
                        card_led(id, lead, m.title.clone(), m.subtitle.clone(), row == self.selected, Some(trailing), theme)
                            .aria_label(spoken)
                            .cursor_pointer()
                            .on_hover(hover(row))
                            .on_click(click)
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.open_menu(menu_row.clone(), ev.position, cx);
                                }),
                            ),
                    );
                }
            }
        }
        let projects_section = match &self.place.machine {
            // This Mac with none leaves the section out, as ever.
            MachineId::Local if projects.is_empty() => None,
            MachineId::Local => Some(section("launch-projects", machine_rows::projects_heading(&self.machine_name()), projects, None)),
            MachineId::Host(_) => {
                let empty = projects.is_empty().then(|| machine_rows::no_projects_on(&self.machine_name()));
                Some(section("launch-projects", machine_rows::projects_heading(&self.machine_name()), projects, empty))
            }
        };
        let machines_empty = machines.is_empty().then(|| MACHINES_EMPTY.to_string());
        let machines_section = section("launch-machines", MACHINES_HEADING.to_string(), machines, machines_empty);
        let tailnet_section =
            (!tailnet.is_empty()).then(|| section("launch-tailnet", TAILNET_HEADING.to_string(), tailnet, None));
        // Under the launch window's title bar it starts lower; under the tab
        // bar, at the panel's inset.
        let top = match self.host {
            Host::Window => RIGHT_TOP,
            Host::Tab => INSET,
        };
        let inner = div()
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(24.0))
            .min_h_full()
            .pt(px(top))
            .pb(px(INSET))
            .px(px(INSET))
            .children(projects_section)
            .child(machines_section)
            .children(tailnet_section)
            .children(self.error.as_ref().map(|e| {
                div()
                    .debug_selector(|| "launch-error".into())
                    .type_style(Type::Small)
                    .text_color(theme.error)
                    .child(e.clone())
            }));
        div()
            .id("launch-lists")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .child(inner)
    }

    /// A machine row's context menu at the pointer, over everything.
    fn render_menu(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.menu.as_ref()?;
        let items: Vec<Stateful<Div>> = menu
            .row
            .menu()
            .into_iter()
            .map(|item| {
                let row = menu.row.clone();
                style::menu_item(format!("launch-machine-menu-{}", item.slug()), false, theme)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.choose_menu(&row, item, cx)))
                    .child(div().flex_1().min_w_0().truncate().child(item.label()))
            })
            .collect();
        let body = style::menu_panel("launch-machine-menu", style::MENU_WIDTH, theme).children(items);
        let placed = placed(&menu.anchor, body)
            .gap(super::tab_bar::CONTEXT_GAP)
            .on_dismiss(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.menu = None;
                cx.notify();
            }));
        Some(deferred(placed).with_priority(1).into_any_element())
    }

    fn render_empty(&self, theme: &Theme) -> Div {
        div()
            .debug_selector(|| "launch-empty".into())
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_center()
            .justify_center()
            .gap(px(16.0))
            .pt(px(INSET))
            .pb(px(INSET))
            .px(px(INSET))
            .child(heroicon(icons::FOLDER_LARGE_THIN).text_color(theme.icon))
            .child(
                div()
                    .type_style(Type::Heading)
                    .text_size(px(EMPTY_TITLE_SIZE))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.text_loud)
                    .child(EMPTY_TITLE),
            )
            .child(
                div()
                    .w(px(EMPTY_BODY_W))
                    .type_style(Type::Base)
                    .text_color(theme.muted)
                    .text_center()
                    .child(EMPTY_BODY),
            )
            .children(self.error.as_ref().map(|e| {
                div()
                    .debug_selector(|| "launch-error".into())
                    .type_style(Type::Small)
                    .text_color(theme.error)
                    .child(e.clone())
            }))
    }
}

/// Install the launch window's menu bar.
fn install_menus(cx: &mut App) {
    let keymaps = shelbi_state::keymap::validate_keymaps_yaml("", None).0;
    let tree = crate::menus::tree::build(&command_model(), &keymaps, Default::default());
    crate::menus::install(tree, cx);
}

/// Keep listening to a bootstrap run the launch window finished: the
/// daemon's relaunch and detach pushes reach the app, as the first launch's
/// setup window's do.
fn listen(events: async_channel::Receiver<crate::platform::BootstrapEvent>, cx: &mut App) {
    use crate::platform::BootstrapEvent;
    cx.spawn(async move |cx| {
        while let Ok(event) = events.recv().await {
            match event {
                BootstrapEvent::State(_) => {}
                BootstrapEvent::Reloading(_) | BootstrapEvent::Reconnected => {
                    cx.update(|cx| cx.refresh_windows());
                }
                BootstrapEvent::RelaunchRequired(notice) => {
                    tracing::info!(reason = %notice.reason, "relaunch required");
                    cx.update(|cx| cx.refresh_windows());
                }
                BootstrapEvent::Detach(reason) => {
                    tracing::info!(%reason, "detached by the daemon");
                    cx.update(|cx| cx.quit());
                }
            }
        }
    })
    .detach();
}

impl EventEmitter<OpenShell> for LaunchView {}

impl Focusable for LaunchView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for LaunchView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        let right = match self.state(cx) {
            // Each column paints its own surface: one coat of the glass each
            // while the window is translucent.
            LaunchState::Projects => self.render_lists(&theme, cx).into_any_element(),
            LaunchState::NoProjects => self.render_empty(&theme).into_any_element(),
        };
        let right = div()
            .debug_selector(|| "launch-main".into())
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .map(|d| match self.host {
                Host::Window => d.bg(theme.canvas),
                Host::Tab => d.ml(px(card::GAP)).child(card::here()),
            })
            .child(right);
        // ⌘W cancels the dialog first, then closes the launch window; in a
        // tab, with no dialog, it is the window's (it closes the tab).
        let close_here = self.host == Host::Window || self.dialog.is_some();
        let content = div()
            .id("launch")
            .debug_selector(|| "launch".into())
            .track_focus(&self.focus)
            .when(close_here, |d| {
                d.on_action(cx.listener(|this, _: &CloseWindow, window, cx| match this.dialog() {
                    Some(dialog) => dialog.update(cx, |d, cx| d.dismiss(cx)),
                    None => window.remove_window(),
                }))
            })
            .on_key_down(cx.listener(Self::key_down))
            .relative()
            .flex()
            .size_full()
            .when(self.host == Host::Window, |d| d.bg(theme.nested(theme.canvas)))
            .text_color(theme.foreground)
            .font_family(style::UI_FAMILY)
            .child(self.render_welcome(&theme, cx))
            .child(right)
            .children(self.render_menu(&theme, cx))
            .children(self.dialog());
        match self.host {
            Host::Window => window_controls::over(content, window_controls::Buttons::Close, &theme, window),
            // In a New tab, the window around it has them.
            Host::Tab => content.into_any_element(),
        }
    }
}

#[cfg(test)]
#[path = "launch_tests.rs"]
pub(crate) mod tests;
