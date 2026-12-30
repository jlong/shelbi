//! Restarting the app (`restart-reopens-tabs`): however it went away, and
//! with the daemon stopped, the next launch goes straight to the windows that
//! were open, each with its project tabs and shell tabs in their places and
//! the same one selected, and opens every project again.
//!
//! Each test has a Shelbi home of its own, with no daemon in it: the window
//! slots, the projects and their open records are real files there. A run of
//! the app is a [`TestAppContext`]; the next one starts from the disk alone,
//! through what `main` decides (`crate::read_launch_start`). What bringing a
//! project up does, and what the daemon does as Shelbi quits, are stand-ins
//! that write the same open records.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt;
use gpui::TestAppContext;
use shelbi_app::launch::shell::ShellSpec;
use shelbi_app::panes::{PaneId, TabKind};
use shelbi_app::session::PaneEnded;

use super::shell_tab_tests::{setup, FakeShells};
use super::window_tests::{bounds_in, draw, read, tabs_of, update};
use super::*;
use crate::panes::store::Found;
use crate::window_state::{LaunchStart, Slot, SESSION_FILE_NAME};

type Win = WindowHandle<ShelbiWindow>;

const PROJECTS: [&str; 3] = ["alpha", "beta", "gamma"];

/// A throwaway Shelbi home with [`PROJECTS`] registered and open, under the
/// env lock.
struct Home {
    dir: PathBuf,
    prev: Option<std::ffi::OsString>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl Home {
    fn new(tag: &str) -> Home {
        let _lock = crate::test_env::lock();
        let dir = std::env::temp_dir().join(format!("shb-relaunch-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let home = Home { dir: dir.clone(), prev: std::env::var_os("SHELBI_HOME"), _lock };
        std::env::set_var("SHELBI_HOME", &dir);
        std::fs::create_dir_all(dir.join("projects")).unwrap();
        for name in PROJECTS {
            std::fs::write(home.config(name), format!("name: {name}\nrepo: {}\n", dir.display())).unwrap();
            shelbi_state::set_project_open(name, true).unwrap();
        }
        home
    }

    fn config(&self, project: &str) -> PathBuf {
        self.dir.join("projects").join(format!("{project}.yaml"))
    }

    /// The window slots on disk.
    fn saved(&self) -> WindowSession {
        WindowSession::load_from(&self.dir.join(SESSION_FILE_NAME)).expect("the slots are saved")
    }

    /// The shell tabs' panes on disk.
    fn shells(&self) -> Vec<PaneId> {
        let saved = self.saved();
        let tabs = saved.slots.iter().filter(|s| s.open).flat_map(|s| &s.state.shell_tabs);
        tabs.flat_map(|tab| tab.layout.clone().restore(TabKind::Shell).unwrap().leaves()).collect()
    }

    /// What `main` starts on, read from the disk and the daemon's socket.
    fn start(&self) -> LaunchStart {
        crate::read_launch_start(crate::restores_session(), None).1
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

/// A run of the app.
struct Run {
    shells: Arc<FakeShells>,
    /// The projects brought up, in order.
    opened: Arc<Mutex<Vec<String>>>,
    /// Those that can't be, and why.
    broken: Arc<Mutex<HashMap<String, String>>>,
}

impl Run {
    /// The app as `main` sets it up, on `session`, with no window yet.
    fn new(cx: &mut TestAppContext, session: WindowSession) -> Run {
        let (_, shells) = setup(cx);
        cx.update(|cx| {
            cx.set_global(Shell {
                inert_windows: true,
                persist: true,
                session,
                ..Shell::default()
            });
            let catalog = Catalog::default();
            catalog.reload();
            cx.set_global(catalog);
            cx.on_window_closed(|cx, id| window_closed(id, cx)).detach();
        });
        Run {
            shells,
            opened: Default::default(),
            broken: Default::default(),
        }
    }

    /// The next launch of the app: its windows are up and its bootstrap is
    /// still to start the daemon.
    fn launch(cx: &mut TestAppContext, home: &Home) -> (Run, Vec<Win>) {
        let LaunchStart::Windows(plan) = home.start() else {
            panic!("it shows the launch window: {:?}", home.start());
        };
        let run = Run::new(cx, home.saved());
        // Its shells ended with the daemon or the machine.
        let shells = home.shells();
        for id in &shells {
            run.shells.panes.finds(id, Ok(Found::Gone(PaneEnded::default())));
        }
        cx.update(|cx| open_launch_windows(plan, cx));
        let windows = windows(cx);
        for h in &windows {
            run.adopt(cx, *h);
            draw(cx, *h);
            draw(cx, *h);
        }
        // The catalog's first read lands (nothing may be open), long before
        // the daemon is up.
        cx.update(liveness_changed);
        cx.run_until_parked();
        for id in &shells {
            assert_eq!(run.shells.panes.spawned(id), [true], "each shell starts again, once");
        }
        (run, windows)
    }

    /// A window on `tabs` (`$` a shell's), the one at `selected` selected.
    fn window(&self, cx: &mut TestAppContext, slot: usize, tabs: &[&str], selected: usize) -> Win {
        let projects: Vec<&str> = tabs.iter().copied().filter(|t| *t != "$").collect();
        let state = WindowState {
            tabs: projects.iter().map(|p| ProjectKey::local(*p)).collect(),
            ..WindowState::default()
        };
        let h = cx.update(|cx| open_window(projects[0], slot, state, None, cx)).expect("a window");
        self.adopt(cx, h);
        for (at, _) in tabs.iter().enumerate().filter(|(_, t)| **t == "$") {
            update(cx, h, |w, window, cx| {
                w.open_shell_tab(ShellSpec::login(), ShellTabAt::End, window, cx);
                let id = w.shell.clone().expect("the shell shows");
                w.tabs.move_to(&id, at);
                w.tabs_changed(cx);
            });
        }
        let id = tabs_of(cx, h)[selected].clone();
        update(cx, h, |w, window, cx| {
            w.switch_to(&id, window, cx);
            w.record_slot(cx);
        });
        draw(cx, h);
        h
    }

    /// Give a test's window what it needs from this run: what bringing a
    /// project up does, and saving as it quits.
    fn adopt(&self, cx: &mut TestAppContext, h: Win) {
        let (opened, broken) = (self.opened.clone(), self.broken.clone());
        update(cx, h, |w, window, cx| {
            w.observe_window(window, cx);
            w.bring_up_stub = Some(Arc::new(move |project| {
                opened.lock().unwrap().push(project.to_string());
                if let Some(why) = broken.lock().unwrap().get(project) {
                    return Err(why.clone());
                }
                shelbi_state::set_project_open(project, true).unwrap();
                Ok(true)
            }));
        });
    }

    /// Every window's bootstrap has started the daemon and reached it. After
    /// each project that comes up, the windows follow the open set.
    fn ready(&self, cx: &mut TestAppContext, windows: &[Win]) {
        for h in windows {
            update(cx, *h, |w, _, cx| w.on_ready(inert_ready(), cx));
            cx.update(liveness_changed);
            cx.run_until_parked();
        }
    }

    fn opened(&self) -> Vec<String> {
        let mut opened = self.opened.lock().unwrap().clone();
        opened.sort();
        opened
    }
}

fn windows(cx: &mut TestAppContext) -> Vec<Win> {
    cx.update(|cx| shelbi_windows(cx))
}

/// `h`'s tabs (`$` a shell's), and which is selected.
fn strip(cx: &mut TestAppContext, h: Win) -> (Vec<String>, usize) {
    let tabs = tabs_of(cx, h);
    let selected = read(cx, h, |w, _| tabs.iter().position(|t| w.shows(t))).expect("a selected tab");
    let names = tabs.into_iter().map(|t| if is_shell_tab(&t) { "$".into() } else { t }).collect();
    (names, selected)
}

fn is(tabs: &[&str], selected: usize) -> (Vec<String>, usize) {
    (tabs.iter().map(|t| t.to_string()).collect(), selected)
}

/// Let the debounced saves run.
fn settle(cx: &mut TestAppContext) {
    cx.executor().advance_clock(Duration::from_secs(3));
    cx.run_until_parked();
}

/// The catalog reads the open records again, as after a change the daemon
/// reports.
fn reread(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.global::<Catalog>().clone().reload_liveness();
        liveness_changed(cx);
    });
    settle(cx);
}

/// The two windows most tests leave: one on a project with a shell between
/// its tabs, one on a shell.
fn two_windows(cx: &mut TestAppContext, run: &Run) -> [Win; 2] {
    [
        run.window(cx, 0, &["alpha", "$", "beta"], 2),
        run.window(cx, 1, &["$", "gamma", "$"], 0),
    ]
}

fn assert_two_windows_back(cx: &mut TestAppContext, home: &Home) {
    let (run, back) = Run::launch(cx, home);
    let look = |cx: &mut TestAppContext| back.iter().map(|h| strip(cx, *h)).collect::<Vec<_>>();
    let as_left = [is(&["alpha", "$", "beta"], 2), is(&["$", "gamma", "$"], 0)];
    assert_eq!(look(cx), as_left, "before the daemon is up");
    assert!(run.opened().is_empty(), "nothing opens before there is a daemon");

    run.ready(cx, &back);
    assert_eq!(run.opened(), PROJECTS, "each is opened again, once");
    assert_eq!(shelbi_state::list_open_projects().unwrap(), PROJECTS);
    reread(cx);
    assert_eq!(look(cx), as_left, "once every project is open");
    let held = |cx: &mut TestAppContext, h: Win| read(cx, h, |w, _| w.held_tabs.len() + w.opening.len() + w.unopened.len());
    assert_eq!([held(cx, back[0]), held(cx, back[1])], [0, 0], "the open set has them from here");
    let names = |s: &Slot| s.state.tabs.iter().map(|p| p.name.clone()).collect::<Vec<_>>();
    let saved = home.saved();
    assert_eq!(names(&saved.slots[0]), ["alpha", "beta"]);
    assert_eq!(names(&saved.slots[1]), ["gamma"]);
}

/// Answer Quit Shelbi's question in `h` with its button. Its daemon closes
/// every project and ends every shell at once, then answers `answer` when the
/// test sends it.
fn quit_shelbi(cx: &mut TestAppContext, run: &Run, h: Win) -> futures::channel::oneshot::Sender<Result<(), String>> {
    // Past the time a shell's exit is taken for a failed start.
    settle(cx);
    let (answer, answered) = futures::channel::oneshot::channel();
    let answered = RefCell::new(Some(answered));
    update(cx, h, |w, window, cx| {
        w.quit_stub = Some(Rc::new(move |name| {
            assert_eq!(name, "", "Shelbi, not one project");
            for project in shelbi_state::list_open_projects().unwrap() {
                shelbi_state::set_project_open(&project, false).unwrap();
            }
            let answered = answered.take().expect("asked once");
            async move { answered.await.unwrap() }.boxed_local()
        }));
        w.confirm_quit_shelbi(window, cx);
    });
    cx.simulate_prompt_answer("Quit Shelbi");
    cx.run_until_parked();
    assert!(shelbi_state::list_open_projects().unwrap().is_empty(), "the daemon closed them");
    // Every shell ends (as cleanly as some do on a hangup), and the app hears
    // of it all while the daemon is still at it.
    for (pane, _) in run.shells.panes.linked() {
        run.shells.panes.exit(&pane, Some(0), None);
    }
    settle(cx);
    reread(cx);
    answer
}

// ----- each way out -------------------------------------------------------------------------------

#[gpui::test]
fn quit_shelbi_then_open_the_app(cx: &mut TestAppContext, next: &mut TestAppContext) {
    let home = Home::new("quit");
    let run = Run::new(cx, WindowSession::default());
    let [a, b] = two_windows(cx, &run);
    let answer = quit_shelbi(cx, &run, a);
    assert_eq!(strip(cx, a), is(&["alpha", "$", "beta"], 2), "nothing goes while it quits");
    assert_eq!(strip(cx, b), is(&["$", "gamma", "$"], 0));
    answer.send(Ok(())).unwrap();
    cx.run_until_parked();
    cx.quit();
    assert_two_windows_back(next, &home);
}

/// ⌘Q leaves the daemon and every project running; `shelbi daemon stop`, or
/// the machine restarting, leaves them recorded open.
#[gpui::test]
fn quit_the_app_then_the_daemon_stops(cx: &mut TestAppContext, next: &mut TestAppContext) {
    let home = Home::new("stop");
    let run = Run::new(cx, WindowSession::default());
    two_windows(cx, &run);
    cx.quit();
    assert_two_windows_back(next, &home);
}

/// A power cut, or a logout that ends the app with a signal: what was saved
/// as the user went along is what comes back.
#[gpui::test]
fn the_app_dies_without_quitting(cx: &mut TestAppContext, next: &mut TestAppContext) {
    let home = Home::new("dies");
    let run = Run::new(cx, WindowSession::default());
    two_windows(cx, &run);
    settle(cx);
    assert_two_windows_back(next, &home);
}

/// A logout that closes the app's windows one by one: every one of them comes
/// back, where one the user closed earlier doesn't.
#[gpui::test]
fn a_logout_closes_the_windows_one_by_one(cx: &mut TestAppContext, next: &mut TestAppContext) {
    let home = Home::new("logout");
    let run = Run::new(cx, WindowSession::default());
    let [a, b] = two_windows(cx, &run);
    let earlier = run.window(cx, 2, &["beta"], 0);
    update(cx, earlier, |_, window, _| window.remove_window());
    settle(cx);
    for h in [a, b] {
        update(cx, h, |_, window, _| window.remove_window());
    }
    let open: Vec<bool> = home.saved().slots.iter().map(|s| s.open).collect();
    assert_eq!(open, [true, true, false]);
    assert_two_windows_back(next, &home);
}

/// Relaunch Shelbi, after an update: the new app starts before this one is
/// gone, so everything is on disk first, a change just made too.
#[gpui::test]
fn relaunching_the_app_saves_before_the_new_one_starts(cx: &mut TestAppContext, next: &mut TestAppContext) {
    let home = Home::new("relaunch");
    let run = Run::new(cx, WindowSession::default());
    let [a, _] = two_windows(cx, &run);
    settle(cx);
    update(cx, a, |w, _, cx| {
        w.tabs.move_to("beta", 0);
        w.tabs_changed(cx);
    });
    cx.update(launch_host::settle_session);
    // (No wait: the new app reads now.)
    let (_, back) = Run::launch(next, &home);
    assert_eq!(strip(next, back[0]), is(&["beta", "alpha", "$"], 0));
}

/// Shelbi quit from a terminal or the TUI, under the open app: its tabs
/// stay, for this run and the next.
#[gpui::test]
fn shelbi_quit_from_elsewhere_drops_no_tab(cx: &mut TestAppContext, next: &mut TestAppContext) {
    let home = Home::new("elsewhere");
    let run = Run::new(cx, WindowSession::default());
    let [a, _] = two_windows(cx, &run);
    for project in PROJECTS {
        shelbi_state::set_project_open(project, false).unwrap();
    }
    reread(cx);
    assert_eq!(strip(cx, a), is(&["alpha", "$", "beta"], 2));
    cx.quit();
    assert_two_windows_back(next, &home);
}

/// Quit Shelbi that fails: the windows follow what is open again.
#[gpui::test]
fn a_quit_that_fails_lets_the_tabs_follow_again(cx: &mut TestAppContext) {
    let home = Home::new("refused");
    let run = Run::new(cx, WindowSession::default());
    let a = run.window(cx, 0, &["alpha", "beta", "gamma"], 0);
    let answer = quit_shelbi(cx, &run, a);
    shelbi_state::set_project_open("alpha", true).unwrap();
    shelbi_state::set_project_open("beta", true).unwrap();
    answer.send(Err("the daemon went away".into())).unwrap();
    cx.run_until_parked();
    reread(cx);
    assert_eq!(strip(cx, a), is(&["alpha", "beta"], 0));
    assert_eq!(home.saved().slots[0].state.tabs.len(), 2, "and it is saved again");
    let banner = read(cx, a, |w, _| w.banner.clone()).expect("a banner");
    assert!(banner.contains("the daemon went away"), "{banner}");
}

// ----- what the launch opens ----------------------------------------------------------------------

/// Nothing to bring back, or the setting off: the launch window.
#[gpui::test]
fn nothing_to_restore_or_the_setting_off_shows_the_launch_window(cx: &mut TestAppContext) {
    let home = Home::new("nothing");
    assert_eq!(home.start(), LaunchStart::LaunchScreen, "a first launch");

    let run = Run::new(cx, WindowSession::default());
    two_windows(cx, &run);
    settle(cx);
    assert!(matches!(home.start(), LaunchStart::Windows(plan) if plan.len() == 2));
    let config = home.dir.join("config.yaml");
    std::fs::write(&config, "desktop:\n  restore_session: false\n").unwrap();
    assert_eq!(home.start(), LaunchStart::LaunchScreen, "the setting off");
    std::fs::remove_file(&config).unwrap();

    let mut closed = home.saved();
    closed.slots.iter_mut().for_each(|s| s.open = false);
    closed.save().unwrap();
    assert_eq!(home.start(), LaunchStart::LaunchScreen, "every window closed");
}

/// One that can't open keeps its tab, says why and offers Try Again; the
/// others open.
#[gpui::test]
fn one_project_that_cant_open_stops_no_other(cx: &mut TestAppContext, next: &mut TestAppContext) {
    let home = Home::new("broken");
    let run = Run::new(cx, WindowSession::default());
    let a = run.window(cx, 0, &["alpha", "beta", "$", "gamma"], 0);
    quit_shelbi(cx, &run, a).send(Ok(())).unwrap();
    cx.run_until_parked();
    cx.quit();
    // Its config no longer reads: it is still registered, so its tab is back.
    std::fs::write(home.config("beta"), "name: [\n").unwrap();

    let cx = next;
    let (run, back) = Run::launch(cx, &home);
    let h = back[0];
    let why = "couldn't bring up the orchestrator: can't read beta.yaml";
    run.broken.lock().unwrap().insert("beta".into(), why.into());
    run.ready(cx, &back);
    reread(cx);
    assert_eq!(shelbi_state::list_open_projects().unwrap(), ["alpha", "gamma"], "the others opened");
    assert_eq!(strip(cx, h), is(&["alpha", "beta", "$", "gamma"], 0), "and it keeps its tab");
    assert!(bounds_in(cx, h, "open-failed").is_none(), "alpha opened");

    // On its tab: why, and Try Again.
    update(cx, h, |w, window, cx| w.switch_to("beta", window, cx));
    assert_eq!(read(cx, h, |w, _| w.open_failure().map(str::to_string)).as_deref(), Some(why));
    assert!(bounds_in(cx, h, "open-failed").is_some());
    std::fs::write(home.config("beta"), format!("name: beta\nrepo: {}\n", home.dir.display())).unwrap();
    run.broken.lock().unwrap().clear();
    let again = bounds_in(cx, h, "open-again").expect("Try Again").center();
    super::window_tests::vcx(cx, h).simulate_click(again, gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(bounds_in(cx, h, "open-failed").is_none());
    reread(cx);
    assert_eq!(shelbi_state::list_open_projects().unwrap(), PROJECTS);
    assert_eq!(strip(cx, h), is(&["alpha", "beta", "$", "gamma"], 1));
}

/// A project removed since has no tab, and the shell after it is still
/// between the same two.
#[gpui::test]
fn a_project_that_no_longer_exists_is_left_out(cx: &mut TestAppContext, next: &mut TestAppContext) {
    let home = Home::new("gone");
    let run = Run::new(cx, WindowSession::default());
    run.window(cx, 0, &["alpha", "beta", "$", "gamma"], 3);
    cx.quit();
    std::fs::remove_file(home.config("alpha")).unwrap();
    let (run, back) = Run::launch(next, &home);
    run.ready(next, &back);
    reread(next);
    assert_eq!(strip(next, back[0]), is(&["beta", "$", "gamma"], 2));
    assert_eq!(run.opened(), ["beta", "gamma"]);
}

/// A window that was on another machine comes back on it, connecting; this
/// Mac's tabs, waiting in it, are opened again too.
#[gpui::test]
fn a_window_on_another_machine_comes_back_on_it(cx: &mut TestAppContext) {
    let home = Home::new("far");
    for project in PROJECTS {
        shelbi_state::set_project_open(project, false).unwrap();
    }
    let far = ProjectKey::remote("devbox", "web");
    let state = WindowState {
        tabs: vec![far.clone()],
        machine: Some("devbox".into()),
        away: vec![shelbi_app::launch::desktop_windows::SavedMachineTabs {
            host: None,
            tabs: vec![ProjectKey::local("beta"), ProjectKey::local("alpha")],
            selected: Some(ProjectKey::local("alpha")),
        }],
        ..WindowState::default()
    };
    let slot = Slot { project: Some(far.clone()), open: true, state };
    WindowSession { slots: vec![slot] }.save().unwrap();

    let (run, back) = Run::launch(cx, &home);
    let h = back[0];
    assert_eq!(strip(cx, h), is(&["devbox:web"], 0));
    assert!(read(cx, h, |w, _| w.on_pending_tab()), "its host is still to connect");
    run.ready(cx, &back);
    reread(cx);
    assert_eq!(run.opened(), ["alpha", "beta"]);
    update(cx, h, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    assert_eq!(strip(cx, h), is(&["beta", "alpha"], 1));
}
