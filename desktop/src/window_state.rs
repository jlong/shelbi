//! What the desktop app's windows remember, in three parts:
//!
//! - [`WindowState`]: one window's frame, sidebar (width, collapse) and task
//!   pane width.
//! - [`WindowSession`]: the app's window slots, in
//!   `~/.shelbi/desktop-windows.json`. Each slot keeps its window's
//!   [`WindowState`] and the project it last showed, and whether it was open
//!   when the app last ran, so a launch reopens the windows that were open,
//!   each on its project and frame ([`launch_plan`]). Frames belong to the
//!   slot, not the project: a window keeps its frame across project switches.
//! - [`ProjectViewState`]: where a project was left (view, sidebar selection
//!   and scroll, open review, board filter), in
//!   `~/.shelbi/projects/<name>/desktop-view.json` (a remote project's in
//!   `~/.shelbi/remote/<host>/<name>/`, on this machine), so switching back to
//!   a project (in any window) lands where it was.
//!
//! Slots and view state are keyed by [`ProjectKey`], so a remote project named
//! like a local one never shares either. A local key is stored as the bare
//! project name, so session files written before keys read unchanged.
//!
//! Before window slots, the frame was saved per project in
//! `projects/<name>/desktop-window.json` ([`LEGACY_FILE_NAME`]); the first
//! launch without a session file migrates that one to a single window on the
//! launch project.
//!
//! The files are the desktop app's to write. Only the slots' tabs are read by
//! another program: `shelbi remote list`, for this machine's tab order
//! ([`shelbi_app::launch::desktop_windows`]). A missing or unreadable file is the
//! default state, never an error: a window must always open. The session file
//! is read a piece at a time (`crate::window_state_read`), so a tab that
//! doesn't read costs no other tab or window.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
pub use shelbi_app::launch::desktop_windows::{SavedMachineTabs, SESSION_FILE_NAME};
use shelbi_app::launch::route::LaunchRoute;
use shelbi_app::nav::{DEFAULT_SIDEBAR_WIDTH, LEGACY_DOCS_VIEW};
use shelbi_app::panes::store::bad_path;
use shelbi_app::panes::PaneId;
use shelbi_app::View;
use shelbi_app::source::ProjectKey;

use crate::views::pane_width::DEFAULT_W;

/// The pre-slot per-project window file, read only to migrate it.
pub const LEGACY_FILE_NAME: &str = "desktop-window.json";
/// A project's view state, under its state directory.
pub const VIEW_FILE_NAME: &str = "desktop-view.json";

/// A window's frame on screen, in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Frame {
    /// This frame placed inside `area` (a display's visible area): exactly
    /// itself when it fits there, a frame filling the whole area included;
    /// otherwise shrunk to fit and moved just far enough to be on it, so a
    /// frame saved on a display that's gone (or at a resolution that no
    /// longer holds it) still opens on screen.
    pub fn fit_within(self, area: Frame) -> Frame {
        let sane = |v: f32| v.is_finite() && v > 0.0;
        if !(sane(area.width) && sane(area.height) && area.x.is_finite() && area.y.is_finite()) {
            return self;
        }
        let width = self.width.min(area.width);
        let height = self.height.min(area.height);
        Frame {
            x: self.x.clamp(area.x, area.x + area.width - width),
            y: self.y.clamp(area.y, area.y + area.height - height),
            width,
            height,
        }
    }
}

/// The display a window's frame was saved on. A frame is relative to its
/// display (gpui reports and places window bounds from the top-left of the
/// window's own screen), so a frame means nothing without it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplayRef {
    /// The display's UUID (`CGDisplayCreateUUIDFromDisplayID`): the same
    /// across reboots and reconnects. `None` when it couldn't be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
    /// The display's `CGDirectDisplayID`, which can change across reboots and
    /// reconnects (and be reused by another display): matched only when no
    /// UUID was saved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
}

impl DisplayRef {
    /// Whether this is the attached display with `uuid` and `id`: by UUID
    /// when one was saved (a saved display that's gone never matches another
    /// that took its id), else by id.
    pub fn matches(&self, uuid: Option<&str>, id: u64) -> bool {
        match &self.uuid {
            Some(saved) => uuid == Some(saved.as_str()),
            None => self.id == Some(id),
        }
    }
}

/// What a window remembers of itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowState {
    /// The window's last frame, relative to [`Self::display`]; `None` until
    /// the window has been moved or sized, so a first open centers a
    /// default-sized window.
    pub frame: Option<Frame>,
    /// The display the frame is on. `None` (a file from before displays were
    /// saved, or a display that couldn't be read) is the primary display.
    pub display: Option<DisplayRef>,
    /// The user's chosen sidebar width, in the shared nav model's column units
    /// (see `crate::views::sidebar::COLUMN_PX`). Saved as chosen, so a window
    /// too narrow to honor it shrinks the sidebar for display only.
    pub sidebar_width: u16,
    /// Whether the sidebar is collapsed.
    pub sidebar_collapsed: bool,
    /// The user's chosen task pane width, in points. Saved as chosen, so a
    /// window too narrow to honor it narrows the pane for display only.
    pub task_pane_width: f32,
    /// The window's project tabs on the machine it is on, in order
    /// (`crate::project_tabs`): kept across restarts. A project here is saved
    /// as its bare name (all a file from before remote tabs holds), one on
    /// another machine as `{"host": .., "name": ..}`, so a restart reopens it
    /// on its host. Empty in a file from before tabs. A file from before
    /// machines (`mixed-host-tabs`) may mix machines here:
    /// [`split_by_machine`] sorts it out on load.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tabs: Vec<ProjectKey>,
    /// The machine the window is on (`ms-window-machine`): `None` is this
    /// Mac, `Some(host)` a remote one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// The tab sets of the machines the window isn't on, each with the tab
    /// selected there (`crate::machine_tabs`). A list, not a map, so no host
    /// name collides with a key standing for this Mac. An older build drops
    /// it on its next save and keeps [`Self::tabs`]: a valid one-machine
    /// window.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub away: Vec<SavedMachineTabs>,
    /// The window's shell tabs (`sp-desktop-restore`): each one's place
    /// among the tabs, its panes' layout and where each pane's shell was.
    /// Their sessions (`/pane/<id>`) outlive ⌘Q, so a relaunch brings each
    /// tab back and its panes reattach; after a reboot or a full quit
    /// (`restore-session`) each gone shell starts afresh in its directory.
    /// An older build ignores it (and never saved a shell tab).
    ///
    /// These are this Mac's: every one's [`SavedShellTab::set`] is `None`. A
    /// build from before remote shells put a shell opened in a window on a
    /// remote here too, naming that set, though it ran on this Mac:
    /// [`Self::upgraded`].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shell_tabs: Vec<SavedShellTab>,
    /// The shell tabs on other machines (`remote-shells`), each naming its
    /// machine ([`SavedShellTab::set`]). Apart from this Mac's, so an older
    /// build, which would open them here, leaves them alone (and drops them
    /// on its next save).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub far_shell_tabs: Vec<SavedShellTab>,
}

/// One shell tab, as a window saves it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedShellTab {
    /// Its place among its set's tabs.
    pub index: usize,
    /// What its tab says (`zsh`, `zsh · alpha`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// Whether the user gave it that label ([`Self::is_named`]). A file from
    /// before this was kept doesn't say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub named: Option<bool>,
    /// The machine whose tab set it is in, where its sessions run: `None`
    /// is this Mac.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set: Option<String>,
    pub layout: shelbi_app::panes::SavedLayout,
    /// Where each of its panes' programs was when last asked (the session's
    /// live `cwd`: the shell's OSC 7, else its foreground process's), by
    /// pane: where a pane whose session is gone starts its fresh shell
    /// (`restore-session`). A pane never asked, or a file from before, has
    /// none and starts in its layout's directory.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cwds: BTreeMap<PaneId, PathBuf>,
    /// It was the selected tab: the window comes back showing it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub selected: bool,
    /// The panes that are another machine's own, open in its app
    /// (`crate::app`'s `remote_match`). None in a tab opened from here.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub there: BTreeSet<PaneId>,
}

impl SavedShellTab {
    /// The user gave it its label. Where the file doesn't say, one that isn't
    /// how a shell's tab names itself (`zsh`, `zsh · alpha`) is theirs.
    pub fn is_named(&self) -> bool {
        self.named.unwrap_or_else(|| {
            const SHELLS: [&str; 16] = [
                "", "Shell", "zsh", "bash", "sh", "fish", "nu", "dash", "ksh", "tcsh", "csh", "elvish", "xonsh", "pwsh",
                "powershell", "cmd",
            ];
            let shell = self.label.split(" · ").next().unwrap_or_default();
            !SHELLS.contains(&shell.strip_suffix(".exe").unwrap_or(shell))
        })
    }
}

/// `state` with every tab on its machine's set, the window on `machine`
/// (`None`: this Mac): that machine's tabs are [`WindowState::tabs`], every
/// other machine's are in [`WindowState::away`] (each set in the order its
/// tabs were saved, its selected tab kept, else its first). Nothing is lost:
/// a tab is dropped only when it repeats one already placed.
///
/// What a window from before machines (`mixed-host-tabs`), whose `tabs`
/// mix machines, loads as: on the machine of the project it showed, the
/// rest away. Idempotent on a state already split.
pub fn split_by_machine(mut state: WindowState, machine: Option<&str>) -> WindowState {
    let tabs = std::mem::take(&mut state.tabs);
    let away = std::mem::take(&mut state.away);
    // Each machine's tabs and selection, in the order a machine first
    // appears: the current tabs, then the away sets.
    let mut sets: Vec<SavedMachineTabs> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut place = |sets: &mut Vec<SavedMachineTabs>, key: ProjectKey| {
        if !seen.insert(key.clone()) {
            return;
        }
        let host = key.host().map(str::to_string);
        match sets.iter_mut().find(|s| s.host == host) {
            Some(set) => set.tabs.push(key),
            None => sets.push(SavedMachineTabs {
                host,
                tabs: vec![key],
                selected: None,
            }),
        }
    };
    for key in tabs {
        place(&mut sets, key);
    }
    for set in &away {
        for key in &set.tabs {
            place(&mut sets, key.clone());
        }
    }
    for saved in &away {
        if let Some(set) = sets.iter_mut().find(|s| s.host == saved.host) {
            if set.selected.is_none() {
                set.selected = saved.selected.clone().filter(|k| set.tabs.contains(k));
            }
        }
    }
    let machine = machine.map(str::to_string);
    let here = sets.iter().position(|s| s.host == machine).map(|at| sets.remove(at));
    WindowState {
        tabs: here.map(|s| s.tabs).unwrap_or_default(),
        away: sets
            .into_iter()
            .map(|mut s| {
                s.selected = s.selected.or_else(|| s.tabs.first().cloned());
                s
            })
            .collect(),
        machine,
        ..state
    }
}

impl Default for WindowState {
    fn default() -> Self {
        WindowState {
            frame: None,
            display: None,
            sidebar_width: DEFAULT_SIDEBAR_WIDTH,
            sidebar_collapsed: false,
            task_pane_width: DEFAULT_W,
            tabs: Vec::new(),
            machine: None,
            away: Vec::new(),
            shell_tabs: Vec::new(),
            far_shell_tabs: Vec::new(),
        }
    }
}

impl WindowState {
    /// Every shell tab, this Mac's first.
    pub fn all_shell_tabs(&self) -> impl Iterator<Item = &SavedShellTab> {
        self.shell_tabs.iter().chain(&self.far_shell_tabs)
    }

    /// Keep `tabs` as the window's shell tabs. Whether that changed any.
    pub fn set_shell_tabs(&mut self, tabs: Vec<SavedShellTab>) -> bool {
        let (far, here): (Vec<_>, Vec<_>) = tabs.into_iter().partition(|t| t.set.is_some());
        if self.shell_tabs == here && self.far_shell_tabs == far {
            return false;
        }
        self.shell_tabs = here;
        self.far_shell_tabs = far;
        true
    }

    /// A state saved before remote shells, whose shells all ran on this Mac
    /// whichever machine's tabs they sat among: they go with this Mac's. A
    /// window left on one of those comes back on this Mac, showing it.
    fn upgraded(mut self) -> WindowState {
        let mut left_on = false;
        for tab in &mut self.shell_tabs {
            if tab.set.is_some() {
                left_on |= tab.selected && tab.set == self.machine;
                tab.set = None;
            }
        }
        if left_on {
            self = split_by_machine(self, None);
        }
        self
    }

    /// The pre-slot state file for `project`.
    pub fn legacy_path(project: &str) -> Option<PathBuf> {
        shelbi_state::project_dir(project)
            .ok()
            .map(|dir| dir.join(LEGACY_FILE_NAME))
    }

    /// `project`'s pre-slot window state (what the migration reads), falling
    /// back to the default.
    pub fn load_legacy(project: &str) -> WindowState {
        Self::legacy_path(project)
            .map(|p| load_json(&p))
            .unwrap_or_default()
    }

    /// Load from `path`, falling back to the default for a missing or
    /// malformed file.
    #[cfg(test)]
    pub fn load_from(path: &Path) -> WindowState {
        load_json(path)
    }

    /// Write to `path` atomically.
    #[cfg(test)]
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        write_json(path, self)
    }
}

/// One window slot: its window's state, the project it last showed, and
/// whether the window was open.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Slot {
    /// The project the window last showed (`None`: the empty-state chooser).
    pub project: Option<ProjectKey>,
    /// The window was open when the app last ran (a closed slot keeps its
    /// frame for the next window that takes it).
    pub open: bool,
    #[serde(flatten)]
    pub state: WindowState,
}

/// The app's window slots.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowSession {
    pub slots: Vec<Slot>,
}

impl WindowSession {
    /// The session file, or `None` with no Shelbi home.
    pub fn path() -> Option<PathBuf> {
        shelbi_state::shelbi_home()
            .ok()
            .map(|home| home.join(SESSION_FILE_NAME))
    }

    /// The saved session; `None` when there is no file yet (the first launch
    /// after the upgrade, which migrates).
    pub fn load() -> Option<WindowSession> {
        Self::load_from(&Self::path()?)
    }

    /// [`Self::load`] from the file at `path`. What doesn't read is left out
    /// alone (`crate::window_state_read`), and the file as it was is kept
    /// beside it as `desktop-windows.json.bad`.
    pub(crate) fn load_from(path: &Path) -> Option<WindowSession> {
        let bytes = std::fs::read(path).ok()?;
        let (session, problems) = crate::window_state_read::read(&bytes);
        if !problems.is_empty() {
            // Before the next save writes what is left of it.
            let kept = bad_path(path);
            if let Err(error) = std::fs::write(&kept, &bytes) {
                tracing::warn!(%error, "couldn't keep a copy of the window slots at {}", kept.display());
            }
            tracing::warn!("{} didn't all read (kept as {}): {}", path.display(), kept.display(), problems.join("; "));
        }
        Some(session)
    }

    /// Save it. Blocking disk IO: call it off the UI thread.
    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::path().ok_or_else(|| std::io::Error::other("no Shelbi home"))?;
        write_json(&path, self)
    }

    /// The lowest slot no open window holds, among `taken`.
    pub fn free_slot(taken: &[usize]) -> usize {
        (0..).find(|s| !taken.contains(s)).unwrap_or(0)
    }

    /// Record `slot` (growing the list to hold it).
    pub fn set(&mut self, slot: usize, entry: Slot) {
        if self.slots.len() <= slot {
            self.slots.resize(slot + 1, Slot::default());
        }
        self.slots[slot] = entry;
    }

    /// Mark `slot` closed (its window was closed while others stayed open).
    pub fn close(&mut self, slot: usize) {
        if let Some(s) = self.slots.get_mut(slot) {
            s.open = false;
        }
    }
}

/// A window to open at launch.
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchWindow {
    pub slot: usize,
    /// The project it opens on; `None` opens it on no project, for its
    /// saved shell tab to show (a window left on a shell tab).
    pub project: Option<ProjectKey>,
    pub state: WindowState,
    /// It brings back a window that was open when the app last ran, so its
    /// projects open again with it (`crate::app::open_launch_windows`).
    /// `false`: a window a launch opens with nothing to bring back.
    pub restored: bool,
}

/// `tabs`, the project tabs of `host`'s set, without the projects that no
/// longer exist. `shells` are the shell tabs saved with that machine's: each
/// one's place counts the project tabs before it, so it moves up by the ones
/// gone from there and stays between the same tabs.
fn leave_out_gone(
    host: Option<&str>,
    tabs: &mut Vec<ProjectKey>,
    shells: &mut [SavedShellTab],
    exists: &dyn Fn(&ProjectKey) -> bool,
) {
    let here = |s: &SavedShellTab| s.set.as_deref() == host;
    let taken: Vec<usize> = shells.iter().filter(|s| here(s)).map(|s| s.index).collect();
    let places = (0..).filter(|place| !taken.contains(place));
    let gone: Vec<usize> = tabs.iter().zip(places).filter(|(p, _)| !exists(p)).map(|(_, place)| place).collect();
    tabs.retain(|p| exists(p));
    for shell in shells.iter_mut().filter(|s| here(s)) {
        shell.index -= gone.iter().filter(|place| **place < shell.index).count();
    }
}

/// `state`, already split by machine, without the tabs of projects that no
/// longer exist ([`leave_out_gone`]).
fn without_gone(mut state: WindowState, exists: &dyn Fn(&ProjectKey) -> bool) -> WindowState {
    let WindowState { tabs, machine, away, shell_tabs, far_shell_tabs, .. } = &mut state;
    let mut clean = |host: Option<&str>, tabs: &mut Vec<ProjectKey>| {
        let shells = if host.is_none() { &mut *shell_tabs } else { &mut *far_shell_tabs };
        leave_out_gone(host, tabs, shells, exists);
    };
    clean(machine.as_deref(), tabs);
    for set in away {
        clean(set.host.as_deref(), &mut set.tabs);
        set.selected = set.selected.take().filter(|p| set.tabs.contains(p)).or_else(|| set.tabs.first().cloned());
    }
    state
}

/// What open slot `slot` reopens on: its project while it still exists;
/// else (it was left on a shell tab, the New tab, or a project since
/// removed) its selected shell tab, then its first project tab that exists,
/// then any shell tab it has. `None`: nothing of it is left to show.
fn reopens_on(slot: &Slot, exists: &dyn Fn(&ProjectKey) -> bool) -> Option<Option<ProjectKey>> {
    if let Some(project) = slot.project.as_ref().filter(|p| exists(p)) {
        return Some(Some(project.clone()));
    }
    if slot.state.all_shell_tabs().any(|s| s.selected && s.set == slot.state.machine) {
        return Some(None);
    }
    let tabs = slot.state.tabs.iter().chain(slot.state.away.iter().flat_map(|set| set.tabs.iter()));
    if let Some(project) = tabs.into_iter().find(|p| exists(p)) {
        return Some(Some(project.clone()));
    }
    slot.state.all_shell_tabs().next().map(|_| None)
}

/// The windows a launch opens:
///
/// - With a session, every slot that was open, each on its project and
///   state ([`reopens_on`]: a window left on a shell tab comes back too), on
///   that project's machine (a window saved mixing machines splits:
///   [`split_by_machine`]). A project named on the command line (`named`, on
///   this machine) takes the first window unless one already shows it.
/// - Without one (the first launch after the upgrade), one window on `named`
///   or else `fallback` (the launch project), with that project's pre-slot
///   frame (`legacy`).
/// - With no open slot left, one window on `named` or `fallback`, in slot 0.
///
/// A tab whose project no longer `exists` is left out of a window that comes
/// back ([`without_gone`]).
///
/// Empty only when there is no project at all.
pub fn launch_plan(
    session: Option<&WindowSession>,
    named: Option<&str>,
    fallback: Option<&str>,
    exists: &dyn Fn(&ProjectKey) -> bool,
    legacy: &dyn Fn(&str) -> WindowState,
) -> Vec<LaunchWindow> {
    let named = named.map(ProjectKey::local);
    let session = session.cloned().map(|mut session| {
        for slot in &mut session.slots {
            slot.state = std::mem::take(&mut slot.state).upgraded();
        }
        session
    });
    let Some(session) = session else {
        return named
            .map(|n| n.name)
            .or(fallback.map(str::to_string))
            .map(|project| LaunchWindow {
                slot: 0,
                state: legacy(&project),
                project: Some(ProjectKey::local(project)),
                restored: false,
            })
            .into_iter()
            .collect();
    };
    let mut windows: Vec<LaunchWindow> = session
        .slots
        .iter()
        .enumerate()
        .filter(|(_, s)| s.open)
        .filter_map(|(slot, s)| {
            let project = reopens_on(s, exists)?;
            // No project: the window stays on the machine it was on.
            let machine = match &project {
                Some(p) => p.host(),
                None => s.state.machine.as_deref(),
            };
            Some(LaunchWindow {
                slot,
                state: without_gone(split_by_machine(s.state.clone(), machine), exists),
                project,
                restored: true,
            })
        })
        .collect();
    let shows_named = named.as_ref().is_some_and(|n| windows.iter().any(|w| w.project.as_ref() == Some(n)));
    match (windows.first_mut(), named) {
        (Some(first), Some(named)) if !shows_named => {
            first.state = split_by_machine(std::mem::take(&mut first.state), None);
            first.project = Some(named);
        }
        (Some(_), _) => {}
        (None, named) => {
            if let Some(project) = named.or(fallback.map(ProjectKey::local)) {
                // Slot 0's frame and tabs; not the shell tabs of a window
                // that was closed (their sessions ended with it).
                let state = session.slots.first().map(|s| {
                    let mut state = s.state.clone();
                    if !s.open {
                        state.shell_tabs.clear();
                        state.far_shell_tabs.clear();
                    }
                    state
                });
                windows.push(LaunchWindow {
                    slot: 0,
                    project: Some(project),
                    state: state.unwrap_or_default(),
                    restored: false,
                });
            }
        }
    }
    windows
}

/// The windows a launch opens with Restore previous session on launch off
/// (`desktop.restore_session: false`): one window on `named`, else
/// `fallback` (the launch project), in slot 0 with a default state (no
/// saved frame, tabs or shell tabs). Nothing saved is read or changed.
/// Empty only when there is no project at all.
pub fn fresh_plan(named: Option<&str>, fallback: Option<&str>) -> Vec<LaunchWindow> {
    named
        .or(fallback)
        .map(|project| LaunchWindow {
            slot: 0,
            project: Some(ProjectKey::local(project)),
            state: WindowState::default(),
            restored: false,
        })
        .into_iter()
        .collect()
}

/// What a launch starts on.
#[derive(Debug, Clone, PartialEq)]
pub enum LaunchStart {
    /// These windows. With no daemon running, their bootstrap starts it.
    Windows(Vec<LaunchWindow>),
    /// The launch window (`crate::views::launch`).
    LaunchScreen,
    /// No project yet: the first launch's setup (`crate::views::prereqs`).
    FirstLaunch,
}

/// What a launch with `plan` starts on (`restore-session`):
///
/// - Windows that were open when the app last ran come back, with a daemon
///   running or not (Quit Shelbi, a reboot and `shelbi daemon stop` all leave
///   none).
/// - With nothing to bring back, or Restore previous session on launch off,
///   it goes by `daemon`: the launch window when none is running
///   (`shelbi_app::launch::route`), else one window on the launch project.
/// - With the setting off, a project `named` on the command line opens either
///   way: it was asked for.
///
/// `daemon` is asked only when it decides.
pub fn launch_start(
    plan: Vec<LaunchWindow>,
    restore: bool,
    named: bool,
    daemon: impl FnOnce() -> LaunchRoute,
) -> LaunchStart {
    let restores = restore && plan.iter().any(|w| w.restored);
    let asked_for = !restore && named && !plan.is_empty();
    if restores || asked_for {
        return LaunchStart::Windows(plan);
    }
    match daemon() {
        LaunchRoute::LaunchScreen => LaunchStart::LaunchScreen,
        _ if plan.is_empty() => LaunchStart::FirstLaunch,
        _ => LaunchStart::Windows(plan),
    }
}

/// Where a project was left, so switching back lands there.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectViewState {
    /// The main area's view as its `view:<id>` suffix (`orch`, `tasks`, a
    /// workspace's name). `None`: the default, the orchestrator chat. A
    /// review shown over a view keeps that view here and the task in
    /// [`Self::review`].
    pub view: Option<String>,
    /// Keys were on the sidebar (else the main area).
    pub sidebar_focused: bool,
    /// The selected sidebar row, by what it opens (`view:tasks`,
    /// `workspace:alpha`, `review:T-1`, `machine:hub`), so it survives rows
    /// coming and going.
    pub selected: Option<String>,
    /// The sidebar's scroll offset (gpui's: zero or negative).
    pub scroll_y: f32,
    /// The review that was open.
    pub review: Option<String>,
    /// The view the shown workspace was opened over (its panel's Back).
    pub workspace_return: Option<String>,
    /// The board's workflow filter (its workspace filter is saved by the
    /// board itself, shared with the TUI).
    pub workflow_filter: Option<String>,
    /// The sidebar sections collapsed (`ready`, `queued`, `workspaces`).
    pub collapsed_sections: Vec<String>,
    /// The Documentation tree's open folders (docs-relative paths). Read
    /// from `wiki_expanded` too, its name in a file saved before
    /// Documentation was called that.
    #[serde(alias = "wiki_expanded")]
    pub docs_expanded: Vec<String>,
    /// The Documentation's open document (`wiki_doc` in an older file).
    #[serde(alias = "wiki_doc")]
    pub docs_document: Option<String>,
    /// Which part of the Documentation had the keyboard last.
    pub docs_keys: DocsKeys,
    /// Which part of its column did, Search or the tree.
    pub docs_column_keys: DocsKeys,
}

/// The parts of the Documentation that take the keyboard.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocsKeys {
    Search,
    #[default]
    Tree,
    Document,
}

impl ProjectViewState {
    /// Where `project`'s is kept: under its state directory on this machine
    /// ([`ProjectKey::state_dir`]).
    pub fn path(project: &ProjectKey) -> Option<PathBuf> {
        project.state_dir().ok().map(|dir| dir.join(VIEW_FILE_NAME))
    }

    /// `project`'s saved view state, or the default.
    pub fn load(project: &ProjectKey) -> ProjectViewState {
        Self::path(project).map(|p| load_json::<ProjectViewState>(&p)).unwrap_or_default().upgraded()
    }

    /// A state saved before Documentation was called that names its view
    /// `wiki` (`view:wiki` as a row): read as `docs`, so the window lands
    /// back on it.
    fn upgraded(mut self) -> ProjectViewState {
        let view = |v: &mut Option<String>| {
            if v.as_deref() == Some(LEGACY_DOCS_VIEW) {
                *v = Some(View::Docs.as_view_id());
            }
        };
        view(&mut self.view);
        view(&mut self.workspace_return);
        if self.selected.as_deref() == Some(&format!("view:{LEGACY_DOCS_VIEW}")) {
            self.selected = Some(format!("view:{}", View::Docs.as_view_id()));
        }
        self
    }

    /// Save it for `project`. Blocking disk IO: call it off the UI thread.
    pub fn save(&self, project: &ProjectKey) -> std::io::Result<()> {
        let path = Self::path(project)
            .ok_or_else(|| std::io::Error::other(format!("no state directory for `{project}`")))?;
        write_json(&path, self)
    }
}

/// Read `path` as JSON, the default for a missing or malformed file.
pub(crate) fn load_json<T: Default + serde::de::DeserializeOwned>(path: &Path) -> T {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Write `value` to `path` atomically (a temp file renamed over the target),
/// so a crash mid-write never leaves a torn file. One write at a time: two
/// windows saving at once never share a temp file.
pub(crate) fn write_json<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = WRITING.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let bytes = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "shelbi-desktop-window-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn round_trips_through_the_file() {
        let path = temp_dir("rt").join("demo").join(LEGACY_FILE_NAME);
        let state = WindowState {
            frame: Some(Frame {
                x: 40.0,
                y: 60.0,
                width: 1280.0,
                height: 820.0,
            }),
            display: Some(DisplayRef {
                uuid: Some("37D8832A-2D66-02CA-B9F7-8F30A301B230".into()),
                id: Some(2),
            }),
            sidebar_width: 33,
            sidebar_collapsed: true,
            task_pane_width: 812.0,
            tabs: vec![ProjectKey::local("web"), ProjectKey::local("api")],
            machine: None,
            away: vec![SavedMachineTabs {
                host: Some("devbox".into()),
                tabs: vec![ProjectKey::remote("devbox", "api")],
                selected: Some(ProjectKey::remote("devbox", "api")),
            }],
            shell_tabs: vec![SavedShellTab {
                index: 1,
                label: "zsh · api".into(),
                named: Some(false),
                set: None,
                layout: shelbi_app::panes::Layout::shell_tab(shelbi_app::panes::PaneContent::Session(
                    shelbi_app::panes::PaneLaunch {
                        kind: shelbi_app::panes::LaunchKind::Shell,
                        dir: "/src/api".into(),
                    },
                ))
                .save(),
                cwds: BTreeMap::new(),
                selected: false,
                there: BTreeSet::new(),
            }],
            far_shell_tabs: vec![SavedShellTab {
                set: Some("devbox".into()),
                ..shell_tab(1, false)
            }],
        };
        state.save_to(&path).unwrap();
        assert_eq!(WindowState::load_from(&path), state);
        // A local tab is its bare name, a remote one names its host.
        let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["tabs"], serde_json::json!(["web", "api"]));
        assert_eq!(
            saved["away"],
            serde_json::json!([{
                "host": "devbox",
                "tabs": [{"host": "devbox", "name": "api"}],
                "selected": {"host": "devbox", "name": "api"},
            }])
        );
        assert!(saved.get("machine").is_none(), "this Mac is the default");
        // No temp file is left behind.
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn tabs_saved_before_remote_tabs_load_as_this_machines() {
        let path = temp_dir("oldtabs").join(LEGACY_FILE_NAME);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, br#"{"sidebar_width": 30, "tabs": ["web", "api"]}"#).unwrap();
        let state = WindowState::load_from(&path);
        assert_eq!(state.tabs, [ProjectKey::local("web"), ProjectKey::local("api")]);
        assert_eq!(state.sidebar_width, 30);
    }

    #[test]
    fn missing_or_malformed_files_are_the_default() {
        let dir = temp_dir("bad");
        assert_eq!(
            WindowState::load_from(&dir.join("absent.json")),
            WindowState::default()
        );
        let bad = dir.join(LEGACY_FILE_NAME);
        std::fs::write(&bad, b"{ not json").unwrap();
        assert_eq!(WindowState::load_from(&bad), WindowState::default());
        // A partial file (an older build's) keeps what it has.
        std::fs::write(&bad, br#"{"sidebar_width": 30}"#).unwrap();
        let partial = WindowState::load_from(&bad);
        assert_eq!(partial.sidebar_width, 30);
        assert_eq!(partial.frame, None);
        assert!(!partial.sidebar_collapsed);
        assert_eq!(partial.task_pane_width, DEFAULT_W, "a file from before the pane resized");
    }

    fn frame(x: f32, y: f32, width: f32, height: f32) -> Frame {
        Frame { x, y, width, height }
    }

    #[test]
    fn a_frame_that_fits_the_visible_area_is_kept_exactly() {
        // A 1710x1112pt laptop display under a 39pt menu bar.
        let area = frame(0.0, 39.0, 1710.0, 1073.0);
        // Filling the whole visible area (AppKit reports the left edge as -0.0).
        let full = frame(-0.0, 39.0, 1710.0, 1073.0);
        assert_eq!(full.fit_within(area), full);
        let small = frame(200.0, 150.0, 1200.0, 800.0);
        assert_eq!(small.fit_within(area), small);
        // Touching the bottom-right corner.
        let corner = frame(710.0, 112.0, 1000.0, 1000.0);
        assert_eq!(corner.fit_within(area), corner);
        // And it survives the file the way it's saved.
        let json = serde_json::to_string(&full).unwrap();
        assert_eq!(json, r#"{"x":-0.0,"y":39.0,"width":1710.0,"height":1073.0}"#);
        let back: Frame = serde_json::from_str(&json).unwrap();
        assert_eq!(back.fit_within(area), full);
    }

    #[test]
    fn a_frame_that_no_longer_fits_is_pulled_onto_the_visible_area() {
        let area = frame(0.0, 39.0, 1710.0, 1073.0);
        // Saved on a display to the right that's gone: moved on, size kept.
        assert_eq!(
            frame(2000.0, 300.0, 900.0, 700.0).fit_within(area),
            frame(810.0, 300.0, 900.0, 700.0)
        );
        // Above and left of it.
        assert_eq!(
            frame(-500.0, -200.0, 900.0, 700.0).fit_within(area),
            frame(0.0, 39.0, 900.0, 700.0)
        );
        // Saved on a bigger display: shrunk to the area.
        assert_eq!(
            frame(-0.0, 25.0, 2560.0, 1400.0).fit_within(area),
            frame(0.0, 39.0, 1710.0, 1073.0)
        );
        // Half off the bottom: moved up, size kept.
        assert_eq!(
            frame(100.0, 800.0, 1000.0, 600.0).fit_within(area),
            frame(100.0, 512.0, 1000.0, 600.0)
        );
        // A degenerate area (no display read) leaves the frame alone.
        let any = frame(5000.0, 5000.0, 900.0, 700.0);
        assert_eq!(any.fit_within(frame(0.0, 0.0, 0.0, 0.0)), any);
    }

    fn state(x: f32) -> WindowState {
        WindowState {
            frame: Some(Frame {
                x,
                y: 10.0,
                width: 900.0,
                height: 700.0,
            }),
            display: None,
            sidebar_width: 30,
            sidebar_collapsed: false,
            task_pane_width: DEFAULT_W,
            tabs: Vec::new(),
            machine: None,
            away: Vec::new(),
            shell_tabs: Vec::new(),
            far_shell_tabs: Vec::new(),
        }
    }

    fn slot(project: &str, open: bool, x: f32) -> Slot {
        Slot {
            project: Some(ProjectKey::local(project)),
            open,
            state: state(x),
        }
    }

    fn all_exist(_: &ProjectKey) -> bool {
        true
    }

    #[test]
    fn the_first_launch_after_the_upgrade_migrates_to_one_window() {
        // No session file: one window on the launch project, with the frame
        // its old per-project file saved.
        let legacy = |p: &str| if p == "web" { state(40.0) } else { WindowState::default() };
        let plan = launch_plan(None, None, Some("web"), &all_exist, &legacy);
        assert_eq!(
            plan,
            [LaunchWindow {
                slot: 0,
                project: Some(ProjectKey::local("web")),
                state: state(40.0),
                restored: false,
            }]
        );
        // A project named on the command line wins over the launch project.
        let plan = launch_plan(None, Some("api"), Some("web"), &all_exist, &legacy);
        assert_eq!(plan[0].project, Some(ProjectKey::local("api")));
        assert_eq!(plan[0].state, WindowState::default());
        // No project at all: nothing to open.
        assert!(launch_plan(None, None, None, &all_exist, &legacy).is_empty());
    }

    #[test]
    fn a_launch_restores_the_open_windows_each_on_its_project() {
        let session = WindowSession {
            slots: vec![
                slot("web", true, 10.0),
                // Closed while others stayed open: not restored.
                slot("api", false, 20.0),
                slot("docs", true, 30.0),
                // Its project was removed since.
                slot("gone", true, 40.0),
            ],
        };
        let exists = |p: &ProjectKey| p.name != "gone";
        let never = |_: &str| -> WindowState { panic!("a session never reads the legacy file") };
        let plan = launch_plan(Some(&session), None, Some("api"), &exists, &never);
        assert_eq!(
            plan,
            [
                LaunchWindow {
                    slot: 0,
                    project: Some(ProjectKey::local("web")),
                    state: state(10.0),
                    restored: true,
                },
                LaunchWindow {
                    slot: 2,
                    project: Some(ProjectKey::local("docs")),
                    state: state(30.0),
                    restored: true,
                },
            ]
        );
        // A named project takes the first window unless one shows it.
        let plan = launch_plan(Some(&session), Some("api"), None, &exists, &never);
        assert_eq!(plan[0].project, Some(ProjectKey::local("api")));
        assert_eq!(plan[0].state, state(10.0), "the window keeps its slot's frame");
        let plan = launch_plan(Some(&session), Some("docs"), None, &exists, &never);
        assert_eq!(plan[0].project, Some(ProjectKey::local("web")));
        // Nothing left open: one window, in slot 0's frame.
        let closed = WindowSession {
            slots: vec![slot("web", false, 10.0)],
        };
        let plan = launch_plan(Some(&closed), None, Some("api"), &exists, &never);
        assert_eq!(
            plan,
            [LaunchWindow {
                slot: 0,
                project: Some(ProjectKey::local("api")),
                state: state(10.0),
                restored: false,
            }]
        );
    }

    fn shell_tab(index: usize, selected: bool) -> SavedShellTab {
        let layout = shelbi_app::panes::Layout::shell_tab(shelbi_app::panes::PaneContent::Session(
            shelbi_app::panes::PaneLaunch {
                kind: shelbi_app::panes::LaunchKind::Shell,
                dir: "/Users/me".into(),
            },
        ));
        let pane = layout.focused().clone();
        SavedShellTab {
            index,
            label: "zsh".into(),
            named: Some(false),
            set: None,
            layout: layout.save(),
            cwds: BTreeMap::from([(pane, PathBuf::from("/Users/me/Workspaces/shelbi"))]),
            selected,
            there: BTreeSet::new(),
        }
    }

    #[test]
    fn a_shell_tabs_pane_directories_and_selection_round_trip() {
        let path = temp_dir("shell-cwd").join(SESSION_FILE_NAME);
        let mut state = state(10.0);
        state.tabs = vec![ProjectKey::local("web")];
        state.shell_tabs = vec![shell_tab(1, true), shell_tab(2, false)];
        let session = WindowSession {
            slots: vec![Slot {
                project: None,
                open: true,
                state,
            }],
        };
        write_json(&path, &session).unwrap();
        let loaded: WindowSession = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(loaded, session);
        let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let tabs = &saved["slots"][0]["shell_tabs"];
        assert_eq!(tabs[0]["selected"], true);
        assert!(tabs[1].get("selected").is_none(), "only the selected tab says so");
        let pane = loaded.slots[0].state.shell_tabs[0].layout.focused.to_string();
        assert_eq!(tabs[0]["cwds"][&pane], "/Users/me/Workspaces/shelbi", "by pane id");
    }

    #[test]
    fn a_shell_tab_saved_before_pane_directories_still_loads() {
        // As `sp-desktop-restore` saved it: no `cwds`, no `selected`.
        let layout = shell_tab(0, false).layout;
        let json = serde_json::json!({"slots": [{"project": "web", "open": true, "tabs": ["web"],
            "shell_tabs": [{"index": 1, "label": "zsh", "layout": layout}]}]});
        let session: WindowSession = serde_json::from_value(json).unwrap();
        let tab = &session.slots[0].state.shell_tabs[0];
        assert!(tab.cwds.is_empty());
        assert!(!tab.selected);
        assert_eq!(tab.layout, layout);
    }

    #[test]
    fn a_window_left_on_a_shell_tab_or_the_new_tab_comes_back() {
        let exists = |p: &ProjectKey| p.name != "gone";
        let never = |_: &str| -> WindowState { panic!("a session never reads the legacy file") };
        let with = |project: Option<&str>, tabs: &[&str], shells: Vec<SavedShellTab>| Slot {
            project: project.map(ProjectKey::local),
            open: true,
            state: WindowState {
                tabs: tabs.iter().map(|t| ProjectKey::local(*t)).collect(),
                shell_tabs: shells,
                ..state(10.0)
            },
        };
        let session = WindowSession {
            slots: vec![
                // Left on its shell tab: opens on no project, to show it.
                with(None, &["web"], vec![shell_tab(1, true)]),
                // Left on the New tab: opens on its first project tab.
                with(None, &["gone", "api"], Vec::new()),
                // Its project removed since, but a shell tab left: that.
                with(Some("gone"), &["gone"], vec![shell_tab(1, false)]),
                // Nothing left of it at all.
                with(Some("gone"), &["gone"], Vec::new()),
            ],
        };
        let plan = launch_plan(Some(&session), None, Some("web"), &exists, &never);
        let opened: Vec<(usize, Option<ProjectKey>)> = plan.iter().map(|w| (w.slot, w.project.clone())).collect();
        assert_eq!(opened, [(0, None), (1, Some(ProjectKey::local("api"))), (2, None)]);
        assert_eq!(plan[0].state.shell_tabs.len(), 1, "its shell tabs come with it");
        assert_eq!(plan[0].state.tabs, [ProjectKey::local("web")]);
        assert_eq!(launch_start(plan.clone(), true, false, unasked), LaunchStart::Windows(plan));
        // A project named on the command line still takes the first window.
        let plan = launch_plan(Some(&session), Some("web"), None, &exists, &never);
        assert_eq!(plan[0].project, Some(ProjectKey::local("web")));
    }

    /// Before remote shells, a shell opened in a window on a remote ran on
    /// this Mac, saved among this Mac's with the remote's name as its set. It
    /// comes back on this Mac, and a window left on it comes back here.
    #[test]
    fn a_shell_saved_in_a_remotes_tabs_before_remote_shells_is_this_macs() {
        let never = |_: &str| -> WindowState { panic!("a session never reads the legacy file") };
        let json = |selected: bool| {
            let (here, there) = (shell_tab(1, false), shell_tab(1, selected));
            let there = SavedShellTab { set: Some("devbox".into()), label: "mine".into(), ..there };
            serde_json::json!({"slots": [{
                "project": if selected { None } else { Some(ProjectKey::remote("devbox", "api")) },
                "open": true, "machine": "devbox",
                "tabs": [{"host": "devbox", "name": "api"}],
                "away": [{"tabs": ["web"], "selected": "web"}],
                "shell_tabs": [here, there],
            }]})
        };
        // Left on the remote's project: both shells wait with this Mac's.
        let session: WindowSession = serde_json::from_value(json(false)).unwrap();
        let plan = launch_plan(Some(&session), None, None, &all_exist, &never);
        assert_eq!(plan[0].project, Some(ProjectKey::remote("devbox", "api")));
        let state = &plan[0].state;
        assert_eq!(state.machine.as_deref(), Some("devbox"));
        assert_eq!(state.shell_tabs.len(), 2);
        assert!(state.shell_tabs.iter().all(|t| t.set.is_none()));
        assert_eq!(state.shell_tabs[1].label, "mine");
        assert!(state.far_shell_tabs.is_empty(), "none becomes a shell on devbox");
        // Left on that shell: the window is on this Mac, on it.
        let session: WindowSession = serde_json::from_value(json(true)).unwrap();
        let plan = launch_plan(Some(&session), None, None, &all_exist, &never);
        assert_eq!((plan[0].project.clone(), plan[0].state.machine.clone()), (None, None));
        assert_eq!(plan[0].state.tabs, [ProjectKey::local("web")]);
        assert_eq!(plan[0].state.away[0].tabs, [ProjectKey::remote("devbox", "api")]);
        assert!(plan[0].state.shell_tabs[1].selected);
    }

    /// The other machines' shell tabs are apart from this Mac's, so a build
    /// from before them opens none of them here.
    #[test]
    fn a_shell_tabs_label_from_before_it_said_whose_is_told_by_its_words() {
        let named = |label: &str, named| SavedShellTab { label: label.into(), named, ..shell_tab(0, false) }.is_named();
        for automatic in ["zsh", "zsh · alpha", "Shell", "", "powershell.exe"] {
            assert!(!named(automatic, None), "{automatic}");
        }
        for given in ["dev 1", "servers · alpha"] {
            assert!(named(given, None), "{given}");
        }
        assert!(named("zsh", Some(true)));
        assert!(!named("xyzsh", Some(false)));
        let old = serde_json::to_value(SavedShellTab { named: None, ..shell_tab(0, false) }).unwrap();
        assert!(old.get("named").is_none(), "{old}");
        assert_eq!(serde_json::from_value::<SavedShellTab>(old).unwrap().named, None);
    }

    #[test]
    fn a_remotes_shell_tabs_are_saved_where_an_older_build_ignores_them() {
        let far = SavedShellTab { set: Some("devbox".into()), ..shell_tab(1, true) };
        let mut state = state(10.0);
        state.machine = Some("devbox".into());
        assert!(state.set_shell_tabs(vec![shell_tab(1, false), far.clone()]));
        let same = state.all_shell_tabs().cloned().collect();
        assert!(!state.set_shell_tabs(same), "no change");
        assert_eq!((state.shell_tabs.len(), state.far_shell_tabs.clone()), (1, vec![far]));
        let session = WindowSession {
            slots: vec![Slot { project: None, open: true, state }],
        };
        let saved = serde_json::to_value(&session).unwrap();
        assert!(saved["slots"][0]["shell_tabs"][0].get("set").is_none());
        assert_eq!(saved["slots"][0]["far_shell_tabs"][0]["set"], "devbox");

        // A window left on it comes back on its machine, on no project.
        let never = |_: &str| -> WindowState { panic!("a session never reads the legacy file") };
        let plan = launch_plan(Some(&session), None, None, &all_exist, &never);
        assert_eq!((plan[0].project.clone(), plan[0].state.machine.as_deref()), (None, Some("devbox")));
        // One that was closed doesn't bring its shells back.
        let mut closed = session;
        closed.slots[0].open = false;
        let plan = launch_plan(Some(&closed), None, Some("web"), &all_exist, &never);
        assert_eq!(plan[0].state.all_shell_tabs().count(), 0);
    }

    #[test]
    fn with_restore_off_a_launch_opens_one_fresh_window_on_the_launch_project() {
        let plan = fresh_plan(None, Some("web"));
        assert_eq!(
            plan,
            [LaunchWindow {
                slot: 0,
                project: Some(ProjectKey::local("web")),
                state: WindowState::default(),
                restored: false,
            }]
        );
        assert_eq!(fresh_plan(Some("api"), Some("web"))[0].project, Some(ProjectKey::local("api")));
        assert!(fresh_plan(None, None).is_empty());
    }

    /// A launch that needn't know whether a daemon runs.
    fn unasked() -> LaunchRoute {
        panic!("asked for the daemon")
    }

    fn stopped() -> LaunchRoute {
        LaunchRoute::LaunchScreen
    }

    fn running() -> LaunchRoute {
        LaunchRoute::Usual
    }

    #[test]
    fn a_launch_restores_windows_only_when_some_were_left_open() {
        let exists = |p: &ProjectKey| p.name != "gone";
        let legacy = |_: &str| WindowState::default();
        let plan_of = |session: Option<&WindowSession>| launch_plan(session, None, Some("web"), &exists, &legacy);
        // The first launch after the upgrade, every window closed, and one
        // whose only project is gone: nothing to bring back, so the launch
        // window, or with a daemon running, the launch project's.
        let closed = WindowSession {
            slots: vec![slot("web", false, 10.0)],
        };
        let gone = WindowSession {
            slots: vec![slot("gone", true, 10.0)],
        };
        for session in [None, Some(&closed), Some(&gone)] {
            let plan = plan_of(session);
            assert_eq!(launch_start(plan.clone(), true, false, stopped), LaunchStart::LaunchScreen);
            assert_eq!(launch_start(plan.clone(), true, false, running), LaunchStart::Windows(plan));
        }
        assert_eq!(launch_start(Vec::new(), true, false, running), LaunchStart::FirstLaunch);
        // A window left open: it comes back, daemon or not.
        let open = WindowSession {
            slots: vec![slot("web", true, 10.0)],
        };
        let plan = plan_of(Some(&open));
        assert_eq!(launch_start(plan.clone(), true, false, unasked), LaunchStart::Windows(plan));
        // Restore off: by the daemon, unless a project was asked for.
        let fresh = fresh_plan(None, Some("web"));
        assert_eq!(launch_start(fresh.clone(), false, false, stopped), LaunchStart::LaunchScreen);
        assert_eq!(launch_start(fresh.clone(), false, false, running), LaunchStart::Windows(fresh));
        let named = fresh_plan(Some("api"), Some("web"));
        assert_eq!(launch_start(named.clone(), false, true, unasked), LaunchStart::Windows(named));
    }

    /// Projects removed since leave the window without them, and each shell
    /// tab between the same tabs as before: on this Mac's set, shown or
    /// waiting.
    #[test]
    fn a_removed_projects_tab_is_left_out_and_the_shells_keep_their_places() {
        let never = |_: &str| -> WindowState { panic!("a session never reads the legacy file") };
        let exists = |p: &ProjectKey| !p.is_local() || !p.name.starts_with("gone");
        let locals = |names: &[&str]| names.iter().map(|n| ProjectKey::local(*n)).collect::<Vec<_>>();
        // gone1, web, a shell, gone2, api, a shell, docs.
        let mut left = slot("web", true, 10.0);
        left.state.tabs = locals(&["gone1", "web", "gone2", "api", "docs"]);
        left.state.shell_tabs = vec![shell_tab(2, false), shell_tab(5, false)];
        let session = WindowSession { slots: vec![left.clone()] };
        let plan = launch_plan(Some(&session), None, None, &exists, &never);
        assert_eq!(plan[0].state.tabs, locals(&["web", "api", "docs"]));
        let places: Vec<usize> = plan[0].state.shell_tabs.iter().map(|s| s.index).collect();
        assert_eq!(places, [1, 3], "web, shell, api, shell, docs");

        // The same set waiting while the window is on another machine.
        let far = ProjectKey::remote("devbox", "gone-there");
        left.project = Some(far.clone());
        left.state.machine = Some("devbox".into());
        left.state.away = vec![SavedMachineTabs {
            host: None,
            tabs: std::mem::replace(&mut left.state.tabs, vec![far.clone()]),
            selected: Some(ProjectKey::local("gone2")),
        }];
        let session = WindowSession { slots: vec![left] };
        let plan = launch_plan(Some(&session), None, None, &exists, &never);
        assert_eq!(plan[0].project, Some(far.clone()));
        assert_eq!(plan[0].state.tabs, [far], "another machine's project is for its host to say");
        assert_eq!(plan[0].state.away[0].tabs, locals(&["web", "api", "docs"]));
        assert_eq!(plan[0].state.away[0].selected, Some(ProjectKey::local("web")));
        let places: Vec<usize> = plan[0].state.shell_tabs.iter().map(|s| s.index).collect();
        assert_eq!(places, [1, 3]);
    }

    #[test]
    fn a_closed_windows_fallback_keeps_its_frame_and_none_of_its_shells() {
        let exists = |_: &ProjectKey| true;
        let legacy = |_: &str| WindowState::default();
        // The fallback window over a closed slot 0 keeps its frame and tabs,
        // never the shells that ended with it.
        let mut closed_shells = slot("web", false, 10.0);
        closed_shells.state.shell_tabs = vec![shell_tab(1, true)];
        let session = WindowSession {
            slots: vec![closed_shells],
        };
        let plan = launch_plan(Some(&session), None, Some("web"), &exists, &legacy);
        assert!(plan[0].state.shell_tabs.is_empty());
        assert_eq!(plan[0].state.frame, state(10.0).frame);
    }

    #[test]
    fn slots_are_reused_lowest_first_and_round_trip() {
        assert_eq!(WindowSession::free_slot(&[]), 0);
        assert_eq!(WindowSession::free_slot(&[0, 1, 3]), 2);
        let mut session = WindowSession::default();
        session.set(2, slot("web", true, 10.0));
        assert_eq!(session.slots.len(), 3);
        assert_eq!(session.slots[0], Slot::default());
        session.close(2);
        assert!(!session.slots[2].open);
        assert_eq!(session.slots[2].state, state(10.0), "a closed slot keeps its frame");
        let path = temp_dir("session").join(SESSION_FILE_NAME);
        write_json(&path, &session).unwrap();
        assert_eq!(load_json::<WindowSession>(&path), session);
    }

    /// The file as this app writes it, read by what `shelbi remote list`
    /// tells other machines with.
    #[test]
    fn the_saved_slots_say_this_machines_tabs() {
        use shelbi_app::launch::desktop_windows::own_tabs_in;
        let local = |names: &[&str]| names.iter().map(|n| ProjectKey::local(*n)).collect::<Vec<_>>();
        let mut session = WindowSession::default();
        let open = |state: WindowState| Slot { project: Some(ProjectKey::remote("devbox", "far")), open: true, state };
        // Away on devbox, its tabs here waiting, a shell among devbox's.
        let state = WindowState {
            tabs: vec![ProjectKey::remote("devbox", "far")],
            away: vec![SavedMachineTabs { host: None, tabs: local(&["web", "api"]), selected: Some(ProjectKey::local("api")) }],
            machine: Some("devbox".into()),
            far_shell_tabs: vec![SavedShellTab { set: Some("devbox".into()), ..shell_tab(1, false) }],
            ..WindowState::default()
        };
        session.set(0, open(state));
        session.set(1, open(WindowState { tabs: local(&["old"]), ..WindowState::default() }));
        session.close(1);
        let state = WindowState { tabs: local(&["docs", "web"]), shell_tabs: vec![shell_tab(0, true)], ..WindowState::default() };
        session.set(2, open(state));
        let path = temp_dir("order").join(SESSION_FILE_NAME);
        write_json(&path, &session).unwrap();
        let tabs = own_tabs_in(&path);
        assert_eq!(tabs.order.unwrap(), ["web", "api", "docs"]);
        assert_eq!(tabs.selected.as_deref(), Some("api"));
    }

    #[test]
    fn view_state_round_trips_and_defaults() {
        let dir = temp_dir("view");
        let path = dir.join(VIEW_FILE_NAME);
        assert_eq!(load_json::<ProjectViewState>(&path), ProjectViewState::default());
        let view = ProjectViewState {
            view: Some("alpha-1".into()),
            sidebar_focused: true,
            selected: Some("workspace:alpha-1".into()),
            scroll_y: -48.0,
            review: Some("T-9".into()),
            workspace_return: Some("tasks".into()),
            workflow_filter: Some("task".into()),
            collapsed_sections: vec!["queued".into()],
            docs_expanded: vec!["Plans".into(), "Plans/Archive".into()],
            docs_document: Some("Plans/a.md".into()),
            docs_keys: DocsKeys::Document,
            docs_column_keys: DocsKeys::Search,
        };
        write_json(&path, &view).unwrap();
        assert_eq!(load_json::<ProjectViewState>(&path), view);
    }

    #[test]
    fn a_view_state_saved_before_the_docs_rename_reads_as_docs() {
        let dir = temp_dir("view-legacy");
        let path = dir.join(VIEW_FILE_NAME);
        std::fs::write(
            &path,
            r#"{"view":"wiki","selected":"view:wiki","workspace_return":"wiki","wiki_expanded":["Plans"],"wiki_doc":"Plans/a.md"}"#,
        )
        .unwrap();
        let view = load_json::<ProjectViewState>(&path).upgraded();
        assert_eq!(view.view.as_deref(), Some("docs"));
        assert_eq!(view.selected.as_deref(), Some("view:docs"));
        assert_eq!(view.workspace_return.as_deref(), Some("docs"));
        assert_eq!(view.docs_expanded, ["Plans"]);
        assert_eq!(view.docs_document.as_deref(), Some("Plans/a.md"));
        // And it's saved under the new names.
        let json = serde_json::to_string(&view).unwrap();
        assert!(!json.contains("wiki"), "{json}");
    }

    #[test]
    fn default_width_is_the_shared_nav_default() {
        assert_eq!(WindowState::default().sidebar_width, DEFAULT_SIDEBAR_WIDTH);
        assert_eq!(WindowState::default().task_pane_width, 640.0);
    }

    #[test]
    fn slots_key_projects_and_read_a_bare_name_as_a_local_one() {
        // A session file from before keys: the bare name is a local project.
        let old = r#"{"slots":[{"project":"web","open":true}]}"#;
        let session: WindowSession = serde_json::from_str(old).unwrap();
        assert_eq!(session.slots[0].project, Some(ProjectKey::local("web")));
        // A local key writes back the same bare name.
        let json = serde_json::to_value(&session).unwrap();
        assert_eq!(json["slots"][0]["project"], "web");
        // A remote one keeps its host, and is another project than the
        // local one of the same name.
        let mut remote = session.clone();
        remote.slots[0].project = Some(ProjectKey::remote("devbox", "web"));
        let back: WindowSession = serde_json::from_str(&serde_json::to_string(&remote).unwrap()).unwrap();
        assert_eq!(back, remote);
        assert_ne!(back.slots[0].project, session.slots[0].project);
        // A slot whose project `exists` turns down isn't restored.
        let local_only = |p: &ProjectKey| p.is_local();
        let never = |_: &str| -> WindowState { panic!("a session never reads the legacy file") };
        assert!(launch_plan(Some(&remote), None, None, &local_only, &never).is_empty());
    }

    fn local(name: &str) -> ProjectKey {
        ProjectKey::local(name)
    }

    fn far(host: &str, name: &str) -> ProjectKey {
        ProjectKey::remote(host, name)
    }

    #[test]
    fn split_by_machine_keeps_every_tab() {
        // A `mixed-host-tabs` window: local and two remotes' tabs together.
        let mixed = WindowState {
            tabs: vec![local("web"), far("devbox", "api"), local("docs"), far("mac2", "x"), far("devbox", "ops")],
            ..WindowState::default()
        };
        // On devbox (the project it showed was there).
        let split = split_by_machine(mixed.clone(), Some("devbox"));
        assert_eq!(split.machine.as_deref(), Some("devbox"));
        assert_eq!(split.tabs, [far("devbox", "api"), far("devbox", "ops")]);
        assert_eq!(
            split.away,
            [
                SavedMachineTabs {
                    host: None,
                    tabs: vec![local("web"), local("docs")],
                    selected: Some(local("web")),
                },
                SavedMachineTabs {
                    host: Some("mac2".into()),
                    tabs: vec![far("mac2", "x")],
                    selected: Some(far("mac2", "x")),
                },
            ],
            "each other machine's tabs away, in saved order, its first selected"
        );
        let count = |s: &WindowState| s.tabs.len() + s.away.iter().map(|a| a.tabs.len()).sum::<usize>();
        assert_eq!(count(&split), mixed.tabs.len(), "no tab lost");
        // Idempotent, and back onto this Mac it swaps, keeping selections.
        assert_eq!(split_by_machine(split.clone(), Some("devbox")), split);
        let home = split_by_machine(split, None);
        assert_eq!(home.tabs, [local("web"), local("docs")]);
        assert_eq!(home.machine, None);
        assert_eq!(home.away[0].host.as_deref(), Some("devbox"));
        assert_eq!(home.away[0].tabs, [far("devbox", "api"), far("devbox", "ops")]);
        assert_eq!(count(&home), mixed.tabs.len());
        // A machine with no tab yet: no current tab, every set away.
        let elsewhere = split_by_machine(mixed.clone(), Some("studio"));
        assert!(elsewhere.tabs.is_empty());
        assert_eq!(count(&elsewhere), mixed.tabs.len());
    }

    #[test]
    fn a_saved_away_selection_survives_the_split_and_a_repeat_is_dropped() {
        let state = WindowState {
            tabs: vec![local("web"), far("devbox", "api")],
            machine: None,
            away: vec![SavedMachineTabs {
                host: Some("devbox".into()),
                tabs: vec![far("devbox", "ops"), far("devbox", "api")],
                selected: Some(far("devbox", "ops")),
            }],
            ..WindowState::default()
        };
        let split = split_by_machine(state, None);
        assert_eq!(split.tabs, [local("web")]);
        assert_eq!(split.away.len(), 1);
        assert_eq!(split.away[0].tabs, [far("devbox", "api"), far("devbox", "ops")]);
        assert_eq!(split.away[0].selected, Some(far("devbox", "ops")));
    }

    #[test]
    fn a_mixed_save_restores_as_one_machine_with_the_rest_away() {
        // As `mixed-host-tabs` saved it: no `machine`, `tabs` mixing.
        let json = br#"{"slots": [{"project": {"host": "devbox", "name": "api"}, "open": true,
            "tabs": ["web", {"host": "devbox", "name": "api"}, "docs"]},
            {"project": "web", "open": true, "tabs": ["web", {"host": "devbox", "name": "ops"}]}]}"#;
        let session: WindowSession = serde_json::from_slice(json).unwrap();
        let plan = launch_plan(Some(&session), None, None, &all_exist, &|_| WindowState::default());
        assert_eq!(plan.len(), 2);
        // On the machine of the project it showed.
        assert_eq!(plan[0].state.machine.as_deref(), Some("devbox"));
        assert_eq!(plan[0].state.tabs, [far("devbox", "api")]);
        assert_eq!(plan[0].state.away[0].tabs, [local("web"), local("docs")]);
        assert_eq!(plan[1].state.machine, None);
        assert_eq!(plan[1].state.tabs, [local("web")]);
        assert_eq!(plan[1].state.away[0].tabs, [far("devbox", "ops")]);
        // A project named on the command line takes the first window, on
        // this Mac.
        let plan = launch_plan(Some(&session), Some("docs"), None, &all_exist, &|_| WindowState::default());
        assert_eq!(plan[0].project, Some(local("docs")));
        assert_eq!(plan[0].state.machine, None);
        assert_eq!(plan[0].state.tabs, [local("web"), local("docs")]);
        assert_eq!(plan[0].state.away[0].tabs, [far("devbox", "api")]);
    }

    #[test]
    fn a_saved_machine_and_away_sets_round_trip_in_the_session_file() {
        let mut session = WindowSession::default();
        let state = WindowState {
            tabs: vec![far("devbox", "api")],
            machine: Some("devbox".into()),
            away: vec![SavedMachineTabs {
                host: None,
                tabs: vec![local("web")],
                selected: Some(local("web")),
            }],
            ..WindowState::default()
        };
        session.set(
            0,
            Slot {
                project: Some(far("devbox", "api")),
                open: true,
                state: state.clone(),
            },
        );
        let json = serde_json::to_string(&session).unwrap();
        let back: WindowSession = serde_json::from_str(&json).unwrap();
        assert_eq!(back.slots[0].state, state);
        // An older build's file (no `machine`, no `away`) reads as this Mac.
        let old: WindowSession = serde_json::from_slice(br#"{"slots": [{"project": "web", "open": true, "tabs": ["web"]}]}"#).unwrap();
        assert_eq!(old.slots[0].state.machine, None);
        assert!(old.slots[0].state.away.is_empty());
    }

    #[test]
    fn a_saved_display_matches_by_uuid_else_by_id() {
        let uuid = "37D8832A-2D66-02CA-B9F7-8F30A301B230";
        let saved = DisplayRef {
            uuid: Some(uuid.into()),
            id: Some(2),
        };
        assert!(saved.matches(Some(uuid), 2));
        // The same display under a new id (after a reboot or reconnect).
        assert!(saved.matches(Some(uuid), 7));
        // Another display that took its id: not it.
        assert!(!saved.matches(Some("0F6A2B1C-0000-0000-0000-000000000001"), 2));
        assert!(!saved.matches(None, 2));
        // No UUID was read when it was saved: the id is all there is.
        let by_id = DisplayRef { uuid: None, id: Some(2) };
        assert!(by_id.matches(Some(uuid), 2));
        assert!(!by_id.matches(Some(uuid), 3));
        assert!(!DisplayRef::default().matches(Some(uuid), 2));
    }

    #[test]
    fn a_session_from_before_displays_reads_as_the_primary() {
        // Written before displays were saved: no display, which opens on the
        // primary display.
        let old = r#"{"slots":[{"project":"web","open":true,
            "frame":{"x":40.0,"y":60.0,"width":1280.0,"height":820.0},
            "sidebar_width":30}]}"#;
        let session: WindowSession = serde_json::from_str(old).unwrap();
        let state = &session.slots[0].state;
        assert_eq!(state.display, None);
        assert_eq!(state.frame.map(|f| f.width), Some(1280.0));
        assert_eq!(state.sidebar_width, 30);
        // A display is saved beside the frame and reads back.
        let mut session = session;
        session.slots[0].state.display = Some(DisplayRef {
            uuid: Some("37D8832A-2D66-02CA-B9F7-8F30A301B230".into()),
            id: Some(2),
        });
        let json = serde_json::to_value(&session).unwrap();
        assert_eq!(json["slots"][0]["display"]["uuid"], "37D8832A-2D66-02CA-B9F7-8F30A301B230");
        assert_eq!(json["slots"][0]["display"]["id"], 2);
        let back: WindowSession = serde_json::from_value(json).unwrap();
        assert_eq!(back, session);
    }
}
