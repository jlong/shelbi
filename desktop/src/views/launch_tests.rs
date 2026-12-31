//! The launch window and the Connect to Remote Session dialog over it: both
//! states, the keys, opening a project (the daemon started first, through a
//! fake), Add project, the machine rows (`ms-new-tab-machines`: by recency,
//! a click anywhere on one, ⌥-click, its context menu, the empty line), and
//! the dialog's two screens with their inline errors. Every test sets its own [`LaunchServices`] (the
//! foundation's `FakeRemote`, a throwaway recent list) and [`TestDeps`], so
//! nothing starts a daemon, runs `ssh` or touches the real Shelbi home.

use std::cell::RefCell;
use std::path::PathBuf;

use chrono::{TimeZone, Utc};
use gpui::{TestAppContext, VisualTestContext};
use shelbi_app::launch::connect::Stage;
use shelbi_app::launch::setup::{DaemonRefresh, FakeInstaller};
use shelbi_app::launch::{FakeDaemon, FakeRemote, LocalProject, RemoteError};

use super::*;
use crate::links::staged_approval;
use crate::views::connect_remote::{test_links, test_services};
use crate::views::remote_session::{Decided, HostLinks};

pub(crate) fn project(slug: &str) -> LocalProject {
    LocalProject {
        slug: slug.into(),
        label: slug.into(),
        path: format!("/Users/jlong/Workspaces/{slug}"),
        display_path: format!("~/Workspaces/{slug}"),
    }
}

pub(crate) fn session(project: &str) -> RemoteSession {
    RemoteSession {
        host: "devbox".into(),
        user: "jlong".into(),
        project: project.into(),
        label: None,
        path: format!("~/Workspaces/{project}"),
    }
}

/// A throwaway Shelbi home with `projects` registered, set as `SHELBI_HOME`
/// while the guard lives (the shared registration check reads it).
pub(crate) struct Home {
    dir: PathBuf,
    prev: Option<std::ffi::OsString>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl Home {
    pub(crate) fn new(tag: &str, projects: &[&str]) -> Home {
        let lock = crate::test_env::lock();
        let dir = std::env::temp_dir().join(format!("shb-launch-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let prev = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", &dir);
        let registry = shelbi_state::projects_dir().unwrap();
        std::fs::create_dir_all(&registry).unwrap();
        for p in projects {
            let repo = dir.join("repos").join(p);
            std::fs::create_dir_all(&repo).unwrap();
            let yaml = format!(
                "name: {p}\nrepo: {r}\nmachines:\n  - {{ name: hub, kind: local, work_dir: {r} }}\norchestrator: {{ runner: claude }}\nagent_runners:\n  claude: {{ command: claude, flags: [] }}\nworkspaces: []\n",
                r = repo.display()
            );
            std::fs::write(registry.join(format!("{p}.yaml")), yaml).unwrap();
        }
        Home { dir, prev, _lock: lock }
    }

    fn recents(&self) -> RecentRemotes {
        RecentRemotes::at(self.dir.join(launch::RECENT_REMOTES_FILE))
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => std::env::set_var("SHELBI_HOME", v),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct Rig {
    cx: VisualTestContext,
    view: Entity<LaunchView>,
    daemon: Arc<FakeDaemon>,
    opened: Rc<RefCell<Vec<String>>>,
    added: Rc<RefCell<usize>>,
    /// The machines picked, in order.
    picks: Rc<RefCell<Vec<MachinePick>>>,
    /// What the dialog connected to, in order.
    connected: Rc<RefCell<Vec<RemotePick>>>,
}

/// Recorders for a view's machine picks and far opens.
pub(crate) fn recorders() -> (Rc<FarFn>, Rc<MachineFn>, Rc<RefCell<Vec<MachinePick>>>) {
    let picks = Rc::new(RefCell::new(Vec::new()));
    let far: Rc<FarFn> = Rc::new(|key, _| panic!("no far project on this Mac's screen: {key:?}"));
    let machine: Rc<MachineFn> = Rc::new({
        let picks = picks.clone();
        move |pick, _| picks.borrow_mut().push(pick)
    });
    (far, machine, picks)
}

/// A launch window over `model` (the recent sessions come from `recents`,
/// as the real load reads them), the dialog and reconnects run against
/// `remote`.
fn rig(cx: &mut TestAppContext, projects: Vec<LocalProject>, remote: impl Into<Arc<FakeRemote>>, recents: RecentRemotes, daemon: FakeDaemon) -> Rig {
    super::super::about::tests::init(cx);
    let daemon = Arc::new(daemon);
    let opened = Rc::new(RefCell::new(Vec::new()));
    let added = Rc::new(RefCell::new(0));
    let connected = Rc::new(RefCell::new(Vec::new()));
    let (far, machine, picks) = recorders();
    let deps = Deps {
        load: Arc::new(move |recents| LaunchModel {
            projects: projects.clone(),
            remotes: recents.load(),
            machines: recents.machines(),
        }),
        daemon: Rc::new({
            let daemon = daemon.clone();
            move |_| daemon.clone()
        }),
        open: Rc::new({
            let opened = opened.clone();
            move |slug, _| opened.borrow_mut().push(slug.to_string())
        }),
        add: Rc::new({
            let added = added.clone();
            move |_| *added.borrow_mut() += 1
        }),
        remote: Rc::new({
            let connected = connected.clone();
            move |pick, _| connected.borrow_mut().push(pick)
        }),
        far,
        machine,
    };
    cx.update(|cx| {
        cx.set_global(test_services(remote, recents));
        cx.set_global(test_links());
        cx.set_global(TestDeps(deps));
    });
    let handle = cx.update(|cx| show(cx).expect("the launch window opens"));
    let mut vcx = VisualTestContext::from_window(handle.into(), cx);
    vcx.run_until_parked();
    let view = handle.root(&mut vcx).unwrap();
    Rig {
        cx: vcx,
        view,
        daemon,
        opened,
        added,
        picks,
        connected,
    }
}

impl Rig {
    fn read<R>(&mut self, f: impl FnOnce(&LaunchView) -> R) -> R {
        self.view.read_with(&self.cx, |v, _| f(v))
    }

    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
    }

    fn click(&mut self, selector: &'static str) {
        self.click_with(selector, gpui::Modifiers::none());
    }

    fn click_with(&mut self, selector: &'static str, mods: gpui::Modifiers) {
        let bounds = self
            .cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} isn't drawn"));
        self.cx.simulate_click(bounds.center(), mods);
        self.cx.run_until_parked();
    }

    fn right_click(&mut self, selector: &'static str) {
        let at = self
            .cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} isn't drawn"))
            .center();
        self.cx.simulate_mouse_down(at, gpui::MouseButton::Right, gpui::Modifiers::none());
        self.cx.simulate_mouse_up(at, gpui::MouseButton::Right, gpui::Modifiers::none());
        self.cx.run_until_parked();
    }

    fn machines(&mut self) -> Vec<MachineRow> {
        let view = self.view.clone();
        self.cx.update(|_, cx| view.read(cx).machine_rows(cx))
    }

    fn picks(&self) -> Vec<MachinePick> {
        self.picks.borrow().clone()
    }

    fn drawn(&mut self, selector: &'static str) -> bool {
        self.cx.run_until_parked();
        self.cx.debug_bounds(selector).is_some()
    }

    fn dialog(&mut self) -> Entity<ConnectDialog> {
        self.read(|v| v.dialog()).expect("the Connect dialog is open")
    }

    /// Connect to remote, with `host` in the field.
    fn ask_for(&mut self, host: &str) {
        self.click("launch-connect-remote");
        self.type_host(host);
    }

    /// What the dialog says, and its primary button.
    fn says(&mut self) -> (Option<String>, &'static str) {
        let dialog = self.dialog();
        dialog.read_with(&self.cx, |d, _| (d.flow().error().map(str::to_string), d.flow().primary_label()))
    }

    /// The projects connected to, each with why it opens in its terminal view
    /// (`None`: the machine's full window).
    fn connected(&self) -> Vec<(String, Option<String>)> {
        let one = |pick: &RemotePick| {
            let RemotePick::Connected { session, decided } = pick else {
                panic!("the dialog connects before it hands over");
            };
            let why = match decided {
                Decided::Native { link, .. } => {
                    assert!(link.is_up());
                    None
                }
                Decided::Terminal { notice } => Some(notice.clone().unwrap_or_default()),
            };
            (session.project.clone(), why)
        };
        self.connected.borrow().iter().map(one).collect()
    }

    fn closed(&mut self) -> bool {
        self.read(|v| v.dialog().is_none())
    }

    /// Connect was pressed, and nothing it started has run yet.
    fn press(&mut self) {
        let dialog = self.dialog();
        dialog.update_in(&mut self.cx, |d, window, cx| d.press_primary(window, cx));
        assert_eq!(self.says(), (None, "Connecting…"));
    }

    fn step(&mut self) -> Stage {
        let dialog = self.dialog();
        dialog.read_with(&self.cx, |d, _| d.flow().stage())
    }

    fn type_host(&mut self, host: &str) {
        let dialog = self.dialog();
        dialog.update_in(&mut self.cx, |d, window, cx| d.type_host(host, window, cx));
        self.cx.run_until_parked();
    }
}

fn remembered(recents: &RecentRemotes, project: &str) {
    recents
        .remember(session(project), Utc.with_ymd_and_hms(2026, 10, 1, 9, 0, 0).unwrap())
        .unwrap();
}

/// `host` remembered as a machine connected to on day `day` of December.
fn machine_at(recents: &RecentRemotes, host: &str, day: u32) {
    recents
        .remember_machine(host, Utc.with_ymd_and_hms(2026, 12, day, 9, 0, 0).unwrap())
        .unwrap();
}

fn host(h: &str) -> MachineId {
    MachineId::Host(h.into())
}

#[gpui::test]
fn the_projects_state_lists_both_sections_with_the_first_row_selected(cx: &mut TestAppContext) {
    let home = Home::new("lists", &[]);
    let recents = home.recents();
    remembered(&recents, "shelbi");
    let mut r = rig(cx, vec![project("shelbi"), project("web")], FakeRemote::new(), recents, FakeDaemon::new());
    assert_eq!(r.cx.update(|_, cx| r.view.read(cx).state(cx)), LaunchState::Projects);
    assert!(r.drawn("launch-projects"));
    assert!(r.drawn("launch-machines"));
    assert!(r.drawn("launch-machine-0-connect"), "the session's machine, not connected");
    assert!(!r.drawn("launch-remotes"), "the sessions are machines now");
    assert!(!r.drawn("launch-empty"));
    assert_eq!(r.read(|v| v.selected()), 0, "the first row starts selected, as the frame draws it");
    let heading = format!("Projects on {}", launch::machines::local_name());
    assert_eq!(
        r.cx.update(|_, cx| r.view.read(cx).rows(cx).len()),
        3,
        "{heading}: shelbi, web; then devbox"
    );

    // ↓ walks from the projects into the machines and stops there.
    r.keys("down down down");
    assert_eq!(r.read(|v| v.selected()), 2);
    r.keys("up");
    assert_eq!(r.read(|v| v.selected()), 1);
}

#[gpui::test]
fn the_new_tab_lists_machines_by_recency(cx: &mut TestAppContext) {
    let home = Home::new("by-recency", &[]);
    let recents = home.recents();
    // Connected on the 2nd, the 11th and the 5th; a session's host counts.
    machine_at(&recents, "mac2", 2);
    machine_at(&recents, "win1", 11);
    recents
        .remember(session("shelbi"), Utc.with_ymd_and_hms(2026, 12, 5, 9, 0, 0).unwrap())
        .unwrap();
    let (mut vcx, view, _) = tab_rig_with(cx, vec![project("web")], recents);
    let rows = vcx.update(|_, cx| view.read(cx).machine_rows(cx));
    let ids: Vec<_> = rows.iter().map(|m| m.id.clone()).collect();
    assert_eq!(ids, [host("win1"), host("devbox"), host("mac2")], "newest first");
    assert!(rows.iter().all(|m| m.dot == Dot::Hollow && m.trailing == Trailing::Connect));
    assert_eq!(rows[1].subtitle.split(" · ").next(), Some("jlong@devbox"), "its session's user");
    for selector in ["launch-machine-0", "launch-machine-1", "launch-machine-2", "launch-machine-2-dot"] {
        assert!(vcx.debug_bounds(selector).is_some(), "{selector}");
    }
    assert!(vcx.debug_bounds("launch-machine-local").is_none(), "This Mac's window lists no This Mac");
    // Top to bottom as listed.
    let y = |vcx: &mut VisualTestContext, s: &'static str| vcx.debug_bounds(s).unwrap().origin.y;
    assert!(y(&mut vcx, "launch-machine-0") < y(&mut vcx, "launch-machine-1"));
    assert!(y(&mut vcx, "launch-machine-1") < y(&mut vcx, "launch-machine-2"));
    assert!(y(&mut vcx, "launch-projects") < y(&mut vcx, "launch-machine-0"), "under the projects");
}

#[gpui::test]
fn no_machine_yet_says_where_they_show(cx: &mut TestAppContext) {
    let _home = Home::new("no-machines", &[]);
    let mut r = rig(cx, vec![project("web")], FakeRemote::new(), RecentRemotes::none(), FakeDaemon::new());
    assert!(r.drawn("launch-machines"), "the heading stays");
    assert!(r.drawn("launch-machines-empty"));
    assert!(r.machines().is_empty());
    assert!(!r.drawn("launch-machine-0"));
}

#[gpui::test]
fn a_machine_row_picks_its_machine_anywhere_on_it(cx: &mut TestAppContext) {
    let home = Home::new("machine-pick", &[]);
    let recents = home.recents();
    machine_at(&recents, "win1", 11);
    let mut r = rig(cx, Vec::new(), FakeRemote::new(), recents, FakeDaemon::new());
    assert_eq!(r.cx.update(|_, cx| r.view.read(cx).state(cx)), LaunchState::Projects, "a machine is something to list");
    let pick = |new_window| MachinePick { machine: host("win1"), new_window };

    // The row, its Connect button, Return on it: each picks the machine.
    r.click("launch-machine-0");
    r.click("launch-machine-0-connect");
    r.keys("enter");
    assert_eq!(r.picks(), [pick(false), pick(false), pick(false)]);
    // ⌥-click: a new window on it.
    r.click_with("launch-machine-0", gpui::Modifiers::alt());
    assert_eq!(r.picks().last(), Some(&pick(true)));
    assert_eq!(r.daemon.starts(), 0, "a machine starts no local daemon");
}

#[gpui::test]
fn a_machine_rows_context_menu_opens_a_window_or_forgets_it(cx: &mut TestAppContext) {
    let home = Home::new("machine-menu", &[]);
    let recents = home.recents();
    machine_at(&recents, "win1", 11);
    remembered(&recents, "shelbi");
    let mut r = rig(cx, vec![project("web")], FakeRemote::new(), recents.clone(), FakeDaemon::new());
    let ids = |r: &mut Rig| r.machines().into_iter().map(|m| m.id).collect::<Vec<_>>();
    assert_eq!(ids(&mut r), [host("win1"), host("devbox")]);

    r.right_click("launch-machine-1");
    assert!(r.read(|v| v.menu_open()));
    assert!(r.drawn("launch-machine-menu-new-window"));
    assert!(r.drawn("launch-machine-menu-remove"), "not held: Remove from Recents");
    assert!(!r.drawn("launch-machine-menu-disconnect"));
    assert!(r.picks().is_empty(), "a right-click picks nothing");
    r.keys("escape");
    assert!(!r.read(|v| v.menu_open()));

    r.right_click("launch-machine-0");
    r.click("launch-machine-menu-new-window");
    assert_eq!(r.picks(), [MachinePick { machine: host("win1"), new_window: true }]);
    assert!(!r.read(|v| v.menu_open()));

    // Remove from Recents: devbox and its session go, and stay gone.
    r.right_click("launch-machine-1");
    r.click("launch-machine-menu-remove");
    assert_eq!(ids(&mut r), [host("win1")]);
    assert!(recents.load().is_empty(), "its session went with it");
    assert_eq!(recents.machines().len(), 1);
}

#[gpui::test]
fn no_projects_shows_the_empty_state_and_return_adds_one(cx: &mut TestAppContext) {
    let _home = Home::new("empty", &[]);
    let mut r = rig(cx, Vec::new(), FakeRemote::new(), RecentRemotes::none(), FakeDaemon::new());
    assert_eq!(r.cx.update(|_, cx| r.view.read(cx).state(cx)), LaunchState::NoProjects);
    assert!(r.drawn("launch-empty"));
    assert!(!r.drawn("launch-projects"));
    r.keys("enter");
    assert_eq!(*r.added.borrow(), 1, "Return is Add project, the Primary button here");
    r.click("launch-add-project");
    assert_eq!(*r.added.borrow(), 2);
    assert_eq!(r.daemon.starts(), 0);
}

#[gpui::test]
fn opening_a_project_starts_the_daemon_then_opens_its_window(cx: &mut TestAppContext) {
    let _home = Home::new("open", &["shelbi", "web"]);
    let mut r = rig(cx, vec![project("shelbi"), project("web")], FakeRemote::new(), RecentRemotes::none(), FakeDaemon::new());
    r.keys("down enter");
    assert_eq!(r.daemon.starts(), 1);
    assert_eq!(*r.opened.borrow(), ["web"]);
    assert_eq!(r.read(|v| v.error().map(str::to_string)), None);

    r.click("launch-project-0");
    assert_eq!(r.daemon.starts(), 2);
    assert_eq!(*r.opened.borrow(), ["web", "shelbi"]);
}

#[gpui::test]
fn a_daemon_that_wont_start_opens_nothing_and_says_why(cx: &mut TestAppContext) {
    let _home = Home::new("open-fail", &["shelbi"]);
    let daemon = FakeDaemon::failing("the daemon exited during startup");
    let mut r = rig(cx, vec![project("shelbi")], FakeRemote::new(), RecentRemotes::none(), daemon);
    r.keys("enter");
    assert!(r.opened.borrow().is_empty());
    assert_eq!(
        r.read(|v| v.error().map(str::to_string)).as_deref(),
        Some("Shelbi couldn't start: the daemon exited during startup")
    );
    assert!(r.drawn("launch-error"));
}

#[gpui::test]
fn a_project_gone_since_the_list_was_read_starts_no_daemon(cx: &mut TestAppContext) {
    let _home = Home::new("gone", &[]);
    let mut r = rig(cx, vec![project("gone")], FakeRemote::new(), RecentRemotes::none(), FakeDaemon::new());
    r.keys("enter");
    assert_eq!(r.daemon.starts(), 0);
    assert_eq!(
        r.read(|v| v.error().map(str::to_string)).as_deref(),
        Some("There's no project named gone on this machine.")
    );
    assert!(r.opened.borrow().is_empty());
}

/// build-server with two projects.
fn build_server() -> FakeRemote {
    let projects = [("shelbi", "~/Workspaces/shelbi"), ("ContextStore", "~/Workspaces/ContextStore")];
    FakeRemote::new().with_host("build-server", "jlong", &projects)
}

#[gpui::test]
fn one_press_connects_to_the_machine_and_remembers_it(cx: &mut TestAppContext) {
    let home = Home::new("dialog", &[]);
    let recents = home.recents();
    let remote = Arc::new(build_server());
    let mut r = rig(cx, vec![project("shelbi")], remote.clone(), recents.clone(), FakeDaemon::new());
    r.ask_for("build-server");
    assert!(r.drawn("connect-dialog") && r.drawn("connect-host-hint"));
    assert_eq!(r.says(), (None, "Connect"));
    r.keys("enter");
    assert!(r.closed(), "one Return");
    assert_eq!(r.connected(), [("shelbi".to_string(), None)], "the first of its projects is selected");
    assert_eq!(remote.listings("build-server"), 1, "asked once");
    assert_eq!(recents.load()[0].session.project, "shelbi");
    assert_eq!(r.read(|v| v.model().remotes.len()), 1, "the launch window lists it");

    // The one selected there, by mouse.
    remote.set_far_open("build-server", "ContextStore", true);
    remote.set_far_selected("build-server", "ContextStore");
    r.ask_for("build-server");
    r.click("connect-connect");
    assert!(r.closed());
    assert_eq!(r.connected()[1], ("ContextStore".to_string(), None));
}

#[gpui::test]
fn a_stopped_remote_daemon_starts_only_on_start_shelbi_then_it_connects(cx: &mut TestAppContext) {
    let home = Home::new("stopped", &[]);
    let recents = home.recents();
    let remote = FakeRemote::new()
        .with_host("devbox", "jlong", &[("shelbi", "~/Workspaces/shelbi")])
        .with_stopped_daemon("devbox");
    let mut r = rig(cx, Vec::new(), remote, recents.clone(), FakeDaemon::new());
    r.ask_for("devbox");
    r.keys("enter");
    assert_eq!(r.says(), (Some("Shelbi isn't running on devbox.".into()), "Start Shelbi"));
    assert_eq!(r.step(), Stage::Host);
    assert!(recents.load().is_empty(), "not connected, so not remembered");
    assert!(r.connected().is_empty());

    // The fake refuses to connect until it's started.
    r.keys("enter");
    assert!(r.closed(), "started, so it went on by itself");
    assert_eq!(recents.load()[0].session.project, "shelbi");
    assert_eq!(r.connected(), [("shelbi".to_string(), None)]);
}

#[gpui::test]
fn what_went_wrong_shows_under_the_host_until_an_edit(cx: &mut TestAppContext) {
    let _home = Home::new("dialog-errors", &[]);
    let refused = RemoteError::AuthFailed { host: "shut".into(), reason: "Permission denied".into(), asked: true };
    let remote = FakeRemote::new()
        .with_failing_host("down", RemoteError::NoShelbi { host: "down".into() })
        .with_failing_host("shut", refused)
        .with_host("empty", "jlong", &[]);
    let mut r = rig(cx, Vec::new(), remote, RecentRemotes::none(), FakeDaemon::new());
    r.click("launch-connect-remote");
    for (host, says, button) in [
        ("-bad", "", "Connect"),
        ("nowhere", "Couldn't connect to nowhere", "Connect"),
        ("shut", "Couldn't sign in to shut", "Connect"),
        ("down", "Shelbi isn't installed on down.", "Install Shelbi"),
        ("empty", "There are no Shelbi sessions on empty.", "Connect"),
    ] {
        r.type_host(host);
        assert!(!r.drawn("connect-error"), "editing the host clears the error");
        r.click("connect-connect");
        assert_eq!(r.step(), Stage::Host);
        assert!(r.drawn("connect-error"));
        let (error, label) = r.says();
        assert!(error.as_deref().unwrap().starts_with(says), "{host}: {error:?}");
        assert_eq!(label, button, "{host}");
    }
    assert!(r.connected().is_empty());
}

#[gpui::test]
fn a_sign_in_waiting_for_tailscale_goes_on_once_its_approved(cx: &mut TestAppContext) {
    let _home = Home::new("dialog-approval", &[]);
    let link = "https://login.tailscale.com/a/1";
    let waits = RemoteError::NeedsApproval { host: "devbox".into(), link: staged_approval(link) };
    let remote = Arc::new(FakeRemote::new().with_failing_host("devbox", waits));
    let mut r = rig(cx, Vec::new(), remote.clone(), RecentRemotes::none(), FakeDaemon::new());
    r.ask_for("devbox");
    r.keys("enter");
    let (error, label) = r.says();
    assert!(error.unwrap().contains(link));
    assert_eq!(label, "Open Link");
    r.click("connect-connect");
    assert_eq!(cx.opened_url().as_deref(), Some(link));
    let look = |r: &mut Rig| {
        r.cx.executor().advance_clock(std::time::Duration::from_secs(3));
        r.cx.run_until_parked();
    };
    look(&mut r);
    assert_eq!(r.says().1, "Open Link", "not approved yet");

    remote.add_host("devbox", "jlong", &[("shelbi", "~/Workspaces/shelbi")]);
    look(&mut r);
    assert!(r.closed());
    assert_eq!(r.connected(), [("shelbi".to_string(), None)]);

    // Another host typed meanwhile: nothing goes on by itself.
    remote.set_failing("devbox", RemoteError::NeedsApproval { host: "devbox".into(), link: staged_approval(link) });
    r.ask_for("devbox");
    r.keys("enter");
    r.type_host("mac2");
    remote.add_host("devbox", "jlong", &[("shelbi", "~/Workspaces/shelbi")]);
    look(&mut r);
    assert_eq!(r.says(), (None, "Connect"));
    assert_eq!(r.connected().len(), 1);
}

#[gpui::test]
fn open_link_opens_nothing_but_tailscales_page(cx: &mut TestAppContext) {
    let _home = Home::new("dialog-approval-link", &[]);
    let waits = RemoteError::NeedsApproval { host: "devbox".into(), link: staged_approval("https://example.com/a/1") };
    let remote = Arc::new(FakeRemote::new().with_failing_host("devbox", waits));
    let mut r = rig(cx, Vec::new(), remote, RecentRemotes::none(), FakeDaemon::new());
    r.ask_for("devbox");
    r.keys("enter");
    r.click("connect-connect");
    assert_eq!(cx.opened_url(), None);
}

#[gpui::test]
fn cancel_stops_it_at_any_point_and_nothing_opens_later(cx: &mut TestAppContext) {
    let home = Home::new("dialog-cancel", &[]);
    let recents = home.recents();
    let mut r = rig(cx, Vec::new(), build_server(), recents.clone(), FakeDaemon::new());
    let status = |r: &mut Rig| {
        r.cx.update(|_, cx| crate::machine_registry::registry(cx).read(cx).status("build-server"))
    };
    let nothing_came_of_it = |r: &mut Rig| {
        r.cx.run_until_parked();
        assert!(r.closed() && r.connected().is_empty());
        assert_eq!(status(r), MachineStatus::Recent, "and it isn't held");
        assert!(recents.load().is_empty());
    };

    // While the host is asked for its projects.
    r.ask_for("build-server");
    r.press();
    r.cx.update(|window, cx| window.dispatch_keystroke(gpui::Keystroke::parse("x").unwrap(), cx));
    let typed = r.dialog().read_with(&r.cx, |d, cx| d.host_text(cx));
    assert_eq!(typed, "build-server", "the host stays what it is");
    r.keys("escape");
    nothing_came_of_it(&mut r);

    // While the connection is made, and as it lands.
    for (until, by_button) in [(MachineStatus::Connecting, false), (MachineStatus::Connecting, true), (MachineStatus::Connected, false)] {
        r.ask_for("build-server");
        r.press();
        while status(&mut r) != until {
            assert!(r.cx.executor().tick(), "it never got to {until:?}");
        }
        let dialog = r.dialog();
        assert_eq!(r.says(), (None, "Connecting…"));
        match by_button {
            // In one go: `click` lets the connection finish between the press
            // and the release.
            true => {
                let at = r.cx.debug_bounds("connect-cancel").expect("Cancel is drawn").center();
                r.cx.update(|window, cx| {
                    let down = gpui::MouseDownEvent { position: at, click_count: 1, ..Default::default() };
                    let up = gpui::MouseUpEvent { position: at, click_count: 1, ..Default::default() };
                    window.dispatch_event(gpui::PlatformInput::MouseDown(down), cx);
                    window.dispatch_event(gpui::PlatformInput::MouseUp(up), cx);
                });
            }
            false => dialog.update_in(&mut r.cx, |d, window, cx| d.escape(window, cx)),
        }
        drop(dialog);
        nothing_came_of_it(&mut r);
    }
}

#[gpui::test]
fn a_host_on_another_version_opens_one_project_which_is_picked_only_among_several(cx: &mut TestAppContext) {
    let home = Home::new("dialog-older", &[]);
    let remote = build_server()
        .with_host("one", "jlong", &[("api", "~/api")])
        .with_far_version("build-server", "0.0.1", None)
        .with_far_version("one", "0.0.1", None);
    let mut r = rig(cx, Vec::new(), remote, home.recents(), FakeDaemon::new());
    r.ask_for("one");
    r.keys("enter");
    assert!(r.closed(), "the only one: nothing to pick");
    let (project, why) = r.connected().remove(0);
    assert_eq!(project, "api");
    assert!(why.unwrap().contains("terminal view"));

    r.ask_for("build-server");
    r.keys("enter");
    assert_eq!(r.step(), Stage::Choose);
    assert!(r.drawn("connect-one-at-a-time") && r.drawn("connect-connected") && r.drawn("connect-session-1-connect"));
    r.click("connect-change-host");
    assert_eq!(r.step(), Stage::Host);
    r.keys("enter");
    r.keys("down enter");
    assert!(r.closed());
    let (project, why) = r.connected().remove(1);
    assert_eq!(project, "ContextStore");
    assert!(why.unwrap().contains("0.0.1"));
    assert_eq!(home.recents().load()[0].session.project, "ContextStore");
}

/// The listing came, but the link can't be made: its terminal view still opens
/// when that would work, and what the user can deal with shows here.
#[gpui::test]
fn a_link_that_wont_open_leaves_the_terminal_view(cx: &mut TestAppContext) {
    let _home = Home::new("dialog-link", &[]);
    let mut r = rig(cx, Vec::new(), build_server(), RecentRemotes::none(), FakeDaemon::new());
    let fails = |r: &mut Rig, error: RemoteError| {
        let links = HostLinks(Arc::new(move |host: &str| {
            let error = error.clone();
            Arc::new(launch::HostLink::new(host, move |_| Err(error.clone())))
        }));
        r.cx.update(|_, cx| cx.set_global(links));
    };
    let host = || "build-server".to_string();
    fails(&mut r, RemoteError::HostKey { host: host() });
    r.ask_for("build-server");
    r.keys("enter");
    assert_eq!(r.says(), (Some(RemoteError::HostKey { host: host() }.to_string()), "Connect"));

    fails(&mut r, RemoteError::AuthFailed { host: host(), reason: "Permission denied".into(), asked: false });
    r.keys("enter");
    assert_eq!(r.step(), Stage::Choose, "several projects, and it opens one");
    r.keys("enter");
    let (project, why) = r.connected().remove(0);
    assert_eq!(project, "shelbi");
    assert!(why.unwrap().contains("terminal view"));
}

fn install_with(cx: &mut TestAppContext, installer: FakeInstaller) -> Arc<FakeInstaller> {
    let installer = Arc::new(installer);
    let set = installer.clone();
    cx.update(|cx| cx.set_global(crate::platform::launch::HostInstall(set)));
    installer
}

#[gpui::test]
fn a_typed_host_without_shelbi_installs_it_on_the_click_then_connects(cx: &mut TestAppContext) {
    let _home = Home::new("dialog-install", &[]);
    let remote = FakeRemote::new().with_failing_host("devbox", RemoteError::NoShelbi { host: "devbox".into() });
    let remote = Arc::new(remote);
    let dropped = "The connection dropped. Try again, it’s safe to repeat.";
    let far = remote.clone();
    let tries = std::sync::atomic::AtomicUsize::new(0);
    let installer = install_with(
        cx,
        FakeInstaller::default().fails(dropped).installs(DaemonRefresh::Current).on_call(move |_| {
            if tries.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1 {
                far.add_host("devbox", "jlong", &[("shelbi", "~/Workspaces/shelbi")]);
            }
        }),
    );
    let mut r = rig(cx, Vec::new(), remote, RecentRemotes::none(), FakeDaemon::new());
    r.click("launch-connect-remote");
    r.type_host("devbox");
    r.click("connect-connect");
    let label = |r: &mut Rig| r.dialog().read_with(&r.cx, |d, _| d.flow().primary_label());
    assert_eq!(label(&mut r), "Install Shelbi");
    assert!(installer.calls().is_empty(), "nothing installs without the click");

    r.click("connect-connect");
    assert_eq!(installer.calls(), ["install devbox"]);
    assert_eq!(r.step(), Stage::Setup, "a failure keeps the checklist");
    assert!(r.drawn("host-setup-message"));
    let flow = r.dialog().read_with(&r.cx, |d, _| d.setup_flow()).unwrap();
    assert_eq!(flow.message().as_deref(), Some(dropped));

    r.click("host-setup-retry");
    assert_eq!(installer.calls().len(), 2);
    assert!(r.closed(), "installed, so it went on by itself");
    assert_eq!(r.connected(), [("shelbi".to_string(), None)]);
}

#[gpui::test]
fn esc_cancels_an_install_then_goes_back_to_the_host(cx: &mut TestAppContext) {
    let _home = Home::new("dialog-install-esc", &[]);
    let remote = FakeRemote::new().with_failing_host("devbox", RemoteError::NoShelbi { host: "devbox".into() });
    let remote = Arc::new(remote);
    install_with(cx, FakeInstaller::default().installs(DaemonRefresh::Current));
    let mut r = rig(cx, Vec::new(), remote.clone(), RecentRemotes::none(), FakeDaemon::new());
    r.click("launch-connect-remote");
    r.type_host("devbox");
    r.click("connect-connect");
    let searched = remote.listings("devbox");
    let dialog = r.dialog();
    // Pressed and cancelled before the install's work runs.
    r.cx.update(|window, cx| {
        dialog.update(cx, |d, cx| {
            d.press_primary(window, cx);
            assert!(d.setup_flow().unwrap().running());
            d.escape(window, cx);
        })
    });
    r.cx.run_until_parked();
    let flow = dialog.read_with(&r.cx, |d, _| d.setup_flow()).unwrap();
    assert!(flow.message().unwrap().starts_with("Stopped."), "{flow:?}");
    assert_eq!(remote.listings("devbox"), searched, "its late answer searches nothing");
    r.keys("escape");
    assert_eq!(r.step(), Stage::Host);
    r.keys("escape");
    assert!(r.read(|v| v.dialog().is_none()));
}

#[gpui::test]
fn cmd_w_cancels_the_dialog_before_it_closes_the_window(cx: &mut TestAppContext) {
    let _home = Home::new("dialog-back", &[]);
    let mut r = rig(cx, Vec::new(), FakeRemote::new(), RecentRemotes::none(), FakeDaemon::new());
    r.click("launch-connect-remote");
    r.cx.dispatch_action(CloseWindow);
    r.cx.run_until_parked();
    assert!(r.closed());
    assert!(r.cx.update(|_, cx| open_window(cx).is_some()), "the window stays");
}

#[gpui::test]
fn the_launch_window_closes_once_a_project_window_opens(cx: &mut TestAppContext) {
    let _home = Home::new("closes", &[]);
    let _r = rig(cx, Vec::new(), FakeRemote::new(), RecentRemotes::none(), FakeDaemon::new());
    let before = cx.update(|cx| cx.windows().len());
    cx.update(project_window_opened);
    cx.run_until_parked();
    let after = cx.update(|cx| (cx.windows().len(), open_window(cx).is_some()));
    assert_eq!(after, (before - 1, false));
}

#[gpui::test]
fn its_menu_bar_offers_connect_with_no_project(cx: &mut TestAppContext) {
    let keymaps = shelbi_state::keymap::validate_keymaps_yaml("", None).0;
    let tree = crate::menus::tree::build(&command_model(), &keymaps, Default::default());
    let connect = tree
        .items()
        .into_iter()
        .find(|i| i.title == "Connect to Remote Session…")
        .expect("Shelbi ▸ Connect to Remote Session…");
    assert!(connect.enabled);
    let _ = cx;
}

/// A New tab's launch screen over `projects`, in a window of its own (the
/// window it sits in doesn't matter here), with whether it asked for a shell.
fn tab_rig(cx: &mut TestAppContext, projects: Vec<LocalProject>) -> (VisualTestContext, Entity<LaunchView>, Rc<RefCell<usize>>) {
    tab_rig_with(cx, projects, RecentRemotes::none())
}

/// [`tab_rig`], its recent list `recents`.
fn tab_rig_with(
    cx: &mut TestAppContext,
    projects: Vec<LocalProject>,
    recents: RecentRemotes,
) -> (VisualTestContext, Entity<LaunchView>, Rc<RefCell<usize>>) {
    let r = rig(cx, projects, FakeRemote::new(), recents, FakeDaemon::new());
    drop(r);
    let shells = Rc::new(RefCell::new(0));
    let handle = cx
        .update(|cx| {
            cx.open_window(Default::default(), |window, cx| {
                let deps = deps(cx);
                cx.new(|cx| LaunchView::in_tab(deps, Place::default(), window, cx))
            })
        })
        .unwrap();
    let mut vcx = VisualTestContext::from_window(handle.into(), cx);
    let view = handle.root(&mut vcx).unwrap();
    let asked = shells.clone();
    vcx.update(|_, cx| {
        cx.subscribe(&view, move |_, _: &OpenShell, _| *asked.borrow_mut() += 1).detach();
    });
    vcx.run_until_parked();
    (vcx, view, shells)
}

#[gpui::test]
fn the_launch_window_never_offers_a_shell(cx: &mut TestAppContext) {
    let _home = Home::new("no-shell", &[]);
    let mut r = rig(cx, vec![project("web")], FakeRemote::new(), RecentRemotes::none(), FakeDaemon::new());
    assert_eq!(r.read(|v| v.host()), Host::Window);
    assert_eq!(r.cx.update(|_, cx| r.view.read(cx).state(cx)), LaunchState::Projects);
    assert!(r.drawn("launch-connect-remote"));
    assert!(!r.drawn("launch-open-shell"));
    assert!(!r.cx.update(|_, cx| r.view.read(cx).offers_shell(cx)));
}

#[gpui::test]
fn the_first_runs_launch_window_offers_no_shell(cx: &mut TestAppContext) {
    let _home = Home::new("no-shell-empty", &[]);
    let mut r = rig(cx, Vec::new(), FakeRemote::new(), RecentRemotes::none(), FakeDaemon::new());
    assert_eq!(r.cx.update(|_, cx| r.view.read(cx).state(cx)), LaunchState::NoProjects);
    assert!(r.drawn("launch-add-project"));
    assert!(!r.drawn("launch-open-shell"));
}

#[gpui::test]
fn a_new_tab_offers_a_shell_under_connect_to_remote(cx: &mut TestAppContext) {
    let _home = Home::new("tab-shell", &[]);
    let (mut vcx, view, asked) = tab_rig(cx, vec![project("web")]);
    assert!(vcx.update(|_, cx| view.read(cx).offers_shell(cx)));
    let connect = vcx.debug_bounds("launch-connect-remote").expect("Connect to remote is drawn");
    let shell = vcx.debug_bounds("launch-open-shell").expect("Open Shell is drawn");
    assert!(shell.origin.y > connect.origin.y, "below Connect to remote");
    assert_eq!(shell.size.width, connect.size.width, "as wide as the other buttons");
    vcx.simulate_click(shell.center(), gpui::Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(*asked.borrow(), 1, "the tab's window opens it");
}

#[gpui::test]
fn a_first_run_new_tab_offers_no_shell(cx: &mut TestAppContext) {
    let _home = Home::new("tab-no-shell", &[]);
    let (mut vcx, view, asked) = tab_rig(cx, Vec::new());
    assert_eq!(vcx.update(|_, cx| view.read(cx).state(cx)), LaunchState::NoProjects);
    assert!(vcx.debug_bounds("launch-open-shell").is_none());
    // Nor does the action run behind its back.
    view.update_in(&mut vcx, |v, window, cx| v.perform(LaunchAction::OpenShell, window, cx));
    vcx.run_until_parked();
    assert_eq!(*asked.borrow(), 0);
}

#[gpui::test]
fn an_offline_recent_machine_says_since_when(cx: &mut TestAppContext) {
    let home = Home::new("offline-row", &[]);
    let recents = home.recents();
    recents
        .remember(session("shelbi"), Utc.with_ymd_and_hms(2026, 12, 5, 9, 0, 0).unwrap())
        .unwrap();
    let (mut vcx, view, _) = tab_rig_with(cx, vec![project("web")], recents);
    let row = |vcx: &mut VisualTestContext| vcx.update(|_, cx| view.read(cx).machine_rows(cx).remove(0));
    assert!(!row(&mut vcx).subtitle.contains("offline"), "as ever without Tailscale");
    vcx.update(|_, cx| {
        let file = crate::machine_registry::staged_tailnet(&[("devbox", 2)], &[], Utc::now());
        crate::machine_registry::registry(cx).update(cx, |r, cx| r.stage_tailnet(Some(file), cx));
    });
    let offline = row(&mut vcx);
    assert_eq!(offline.subtitle, "jlong@devbox · offline · last seen 2h ago");
    assert_eq!((offline.dot, offline.trailing), (Dot::Hollow, Trailing::Connect), "it can still be tried");
    assert!(vcx.debug_bounds("launch-machine-0-connect").is_some());
}

// ---- The tailnet (`tn-picker-desktop`) -------------------------------------

/// A machine on the tailnet, online, that SSH knows as `host`.
pub(crate) fn peer(name: &str, host: &str) -> TailnetPeer {
    TailnetPeer {
        name: name.into(),
        os: "linux".into(),
        host: host.into(),
        state: shelbi_state::tailnet::PeerState::Online,
        ..Default::default()
    }
}

/// What every picker offers from here on.
pub(crate) fn stage_peers(cx: &mut TestAppContext, peers: Vec<TailnetPeer>) {
    cx.update(|cx| cx.set_global(crate::platform::launch::StagedPeers(Arc::new(move || peers.clone()))));
}

#[gpui::test]
fn the_tailnets_other_machines_come_after_the_machines(cx: &mut TestAppContext) {
    let home = Home::new("tailnet", &[]);
    let recents = home.recents();
    machine_at(&recents, "mac2", 3);
    let offline = TailnetPeer {
        state: shelbi_state::tailnet::PeerState::Offline,
        last_seen: Some(Utc::now() - chrono::TimeDelta::hours(2)),
        ..peer("ohmacky", "ohmacky")
    };
    stage_peers(cx, vec![peer("devbox", "jlong@devbox"), peer("mac2", "mac2"), offline]);
    let mut r = rig(cx, vec![project("web")], FakeRemote::new(), recents, FakeDaemon::new());
    assert!(r.drawn("launch-tailnet-heading"));
    assert!(r.drawn("launch-tailnet-1") && !r.drawn("launch-tailnet-2"), "mac2 is listed above");
    assert!(!r.drawn("launch-tailnet-all"));
    let view = r.view.clone();
    let rows = r.cx.update(|_, cx| view.read(cx).rows(cx));
    let Row::Machine(last) = rows.last().unwrap() else { panic!("{rows:?}") };
    assert_eq!((last.title.as_str(), last.subtitle.as_str()), ("ohmacky", "Linux · offline · last seen 2h ago"));

    r.click("launch-tailnet-0-connect");
    r.click_with("launch-tailnet-1", gpui::Modifiers { alt: true, ..Default::default() });
    r.right_click("launch-tailnet-0");
    assert!(r.drawn("launch-machine-menu-new-window") && !r.drawn("launch-machine-menu-remove"));
    r.keys("escape");
    // web, mac2, devbox.
    r.keys("up up up down down enter");
    let devbox = MachinePick { machine: host("jlong@devbox"), new_window: false };
    assert_eq!(r.picks(), [devbox.clone(), MachinePick { machine: host("ohmacky"), new_window: true }, devbox]);
}

#[gpui::test]
fn five_of_the_tailnets_machines_show_until_all_are_asked_for(cx: &mut TestAppContext) {
    let _home = Home::new("tailnet-all", &[]);
    stage_peers(cx, ["a", "b", "c", "d", "e", "f", "g"].map(|n| peer(n, n)).to_vec());
    let (mut vcx, view, _) = tab_rig(cx, vec![project("web")]);
    assert!(vcx.debug_bounds("launch-tailnet-4").is_some() && vcx.debug_bounds("launch-tailnet-5").is_none());
    assert!(vcx.debug_bounds("launch-tailnet-all").is_some());
    vcx.update(|window, cx| view.read(cx).focus.clone().focus(window, cx));
    vcx.simulate_keystrokes("down down down down down down enter");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("launch-tailnet-6").is_some() && vcx.debug_bounds("launch-tailnet-all").is_none());
    let on = vcx.update(|_, cx| view.read(cx).rows(cx)[view.read(cx).selected].clone());
    assert!(matches!(on, Row::Machine(m) if m.title == "f"), "the keyboard is on the first of the rest");
}

#[gpui::test]
fn without_tailnet_machines_the_screen_says_nothing_about_them(cx: &mut TestAppContext) {
    let _home = Home::new("no-tailnet", &[]);
    let mut r = rig(cx, vec![project("web")], FakeRemote::new(), RecentRemotes::none(), FakeDaemon::new());
    assert!(r.drawn("launch-machines-empty") && !r.drawn("launch-tailnet"));
    r.click("launch-connect-remote");
    assert!(!r.drawn("tailnet-button"));
    // Tab does what it did.
    let dialog = r.dialog();
    let took = dialog.update_in(&mut r.cx, |d, window, cx| d.key(KeyChord::parse("tab").unwrap(), window, cx));
    assert!(!took);
}

#[gpui::test]
fn a_first_run_still_says_no_projects_yet(cx: &mut TestAppContext) {
    let _home = Home::new("tailnet-first-run", &[]);
    stage_peers(cx, vec![peer("devbox", "devbox")]);
    let mut r = rig(cx, Vec::new(), FakeRemote::new(), RecentRemotes::none(), FakeDaemon::new());
    assert!(r.drawn("launch-empty") && !r.drawn("launch-tailnet"));
    r.click("launch-connect-remote");
    assert!(r.drawn("tailnet-button"), "the dialog offers it");
}

#[gpui::test]
fn the_dialog_fills_the_host_from_the_tailnet(cx: &mut TestAppContext) {
    let _home = Home::new("tailnet-dialog", &[]);
    stage_peers(cx, vec![peer("devbox", "jlong@devbox"), peer("mac2", "mac2"), peer("pi", "100.64.0.9")]);
    let mut r = rig(cx, vec![project("web")], FakeRemote::new(), RecentRemotes::none(), FakeDaemon::new());
    r.click("launch-connect-remote");
    let typed = |r: &mut Rig| {
        let dialog = r.dialog();
        dialog.read_with(&r.cx, |d, cx| (d.host_text(cx), d.flow().host().to_string()))
    };

    // By mouse, and a press outside closes it.
    r.click("tailnet-button");
    assert!(r.drawn("tailnet-menu"));
    r.click("tailnet-button");
    assert!(!r.drawn("tailnet-menu"), "a second click closes it");
    r.click("tailnet-button");
    r.click("tailnet-peer-0");
    assert_eq!(typed(&mut r), ("jlong@devbox".to_string(), "jlong@devbox".to_string()));
    assert!(!r.drawn("tailnet-menu"));
    assert_eq!(r.step(), Stage::Host);
    assert!(!r.drawn("connect-error"), "nothing is searched until asked");

    // By keyboard: Tab reaches it, ↓ opens it, and Esc closes only the menu.
    r.keys("tab down down escape");
    assert!(r.drawn("connect-dialog") && !r.drawn("tailnet-menu"));
    assert_eq!(typed(&mut r).0, "jlong@devbox");
    r.keys("space down down down enter");
    assert_eq!(typed(&mut r).0, "100.64.0.9");
    // The keyboard is back in the field.
    r.keys("backspace");
    assert_eq!(typed(&mut r), ("100.64.0.".to_string(), "100.64.0.".to_string()));
    r.keys("escape");
    assert!(!r.drawn("connect-dialog"));
}

#[gpui::test]
fn a_later_reading_updates_what_is_offered(cx: &mut TestAppContext) {
    let _home = Home::new("tailnet-later", &[]);
    let now: Arc<std::sync::Mutex<Vec<TailnetPeer>>> = Arc::default();
    let read = now.clone();
    cx.update(|cx| cx.set_global(crate::platform::launch::StagedPeers(Arc::new(move || read.lock().unwrap().clone()))));
    let mut r = rig(cx, vec![project("web")], FakeRemote::new(), RecentRemotes::none(), FakeDaemon::new());
    r.click("launch-connect-remote");
    assert!(!r.drawn("tailnet-button") && !r.drawn("launch-tailnet"));
    let pass = |r: &mut Rig, time| {
        r.cx.executor().advance_clock(time);
        r.cx.run_until_parked();
    };
    *now.lock().unwrap() = vec![peer("devbox", "devbox")];
    pass(&mut r, shelbi_state::tailnet::IDLE_POLL);
    assert!(r.drawn("tailnet-button") && r.drawn("launch-tailnet"));
    r.keys("tab space");
    assert!(r.drawn("tailnet-menu"));
    now.lock().unwrap().clear();
    pass(&mut r, shelbi_state::tailnet::POLL);
    assert!(!r.drawn("tailnet-button") && !r.drawn("tailnet-menu") && !r.drawn("launch-tailnet"));
    r.keys("x");
    let dialog = r.dialog();
    assert_eq!(dialog.read_with(&r.cx, |d, cx| d.host_text(cx)), "x", "the button's keyboard went to the field");
}
