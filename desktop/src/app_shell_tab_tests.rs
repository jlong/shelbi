//! A shell tab (`desktop-open-shell`): the New tab's Open Shell turns the tab
//! into a login shell, its tab marked with the terminal icon where a
//! project's has its dot. Its session stays attached while another tab
//! shows, its exit closes the tab, and so does ⌘W or its `×` (ending the
//! session). It is never saved, has no context menu and never drags.
//!
//! The palette's Open shell commands (`desktop-palette-open-shell`) open one
//! in a new tab after the others: in the home folder, the project's root,
//! or the selected workspace's worktree, listed only where that folder is
//! on this machine.
//!
//! Windows are the window tests' inert ones; the shell is a fake session
//! ([`TestShells`]) and where it opens a fake config ([`TestShellPlaces`]),
//! so nothing spawns a process or reaches the Shelbi home.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use futures::channel::mpsc::{unbounded, UnboundedSender};
use gpui::{Modifiers, TestAppContext};
use shelbi_app::session::{ConnectFailure, RetryPolicy, SessionRef};
use shelbi_client::SessionEvent;
use shelbi_term::Size;

use super::new_tab_tests::{click, launch_deps, with_new_tab};
use super::window_tests::{bounds_in, draw, fixture, open, read, shown, tabs_of, update, vcx, windows, Fixture};
use super::*;
use crate::elements::terminal::session::{Connected, SessionIo};
use crate::project_tabs::is_shell_tab;
use crate::views::session_view::{SessionConnector, SessionPhase};
use crate::views::shell_tab::{ShellDeps, TestShellPlaces, TestShells};
use shelbi_app::command::CommandRegistry;
use shelbi_app::launch::shell::{ShellPlace, ShellSpec};

struct NoIo;

impl SessionIo for NoIo {
    fn input(&self, _: Vec<u8>) {}
    fn paste(&self, _: String, _: bool) {}
    fn resize(&self, _: Size) {}
}

/// The shells' sessions: each connect's stream (to push an exit through),
/// and how many were ended.
#[derive(Default)]
struct FakeShells {
    streams: Mutex<Vec<UnboundedSender<SessionEvent>>>,
    ended: AtomicUsize,
    /// What each shell opened runs, in order.
    specs: Mutex<Vec<ShellSpec>>,
    /// Each place looked up, with the project it was looked up in.
    places: Mutex<Vec<(Option<String>, ShellPlace)>>,
}

impl FakeShells {
    fn lock_places(&self) -> std::sync::MutexGuard<'_, Vec<(Option<String>, ShellPlace)>> {
        self.places.lock().unwrap()
    }

    fn last_spec(&self) -> ShellSpec {
        self.specs.lock().unwrap().last().cloned().expect("a shell opened")
    }

    fn connects(&self) -> usize {
        self.streams.lock().unwrap().len()
    }

    fn ended(&self) -> usize {
        self.ended.load(Ordering::SeqCst)
    }

    /// The last shell exits (`exit` typed in it).
    fn exit(&self) {
        let exited = shelbi_proto::Exited {
            code: Some(0),
            signal: None,
            reason: None,
        };
        let streams = self.streams.lock().unwrap();
        streams.last().unwrap().unbounded_send(SessionEvent::Exited(exited)).unwrap();
    }
}

struct FakeShell(Arc<FakeShells>);

impl SessionConnector for FakeShell {
    fn connect(&self, _: &str, _: &SessionRef, _: RetryPolicy) -> Result<Connected, ConnectFailure> {
        let (tx, rx) = unbounded();
        self.0.streams.lock().unwrap().push(tx);
        Ok(Connected {
            link: Box::new(NoIo),
            events: rx,
            size: Size::new(80, 24),
            name: "/shell/test".into(),
            cwd: None,
        })
    }
}

fn setup(cx: &mut TestAppContext) -> (Fixture, Arc<FakeShells>) {
    let f = fixture(cx);
    launch_deps(cx);
    let shells = Arc::new(FakeShells::default());
    let fake = shells.clone();
    let places = shells.clone();
    cx.update(|cx| {
        // The project's checkout is /repo/<project>; a workspace named
        // `far` is on another machine.
        cx.set_global(TestShellPlaces(Arc::new(move |project, place| {
            places.lock_places().push((project.map(str::to_string), place.clone()));
            let login = ShellSpec::from_env(Some("/bin/zsh".into()), Some("/Users/me".into()));
            let root = format!("/repo/{}", project.ok_or("no project")?);
            match place {
                ShellPlace::Home => Ok(login),
                ShellPlace::Project => Ok(login.in_dir(root.into(), "Alpha")),
                ShellPlace::Workspace(ws) if ws == "far" => Err("far's worktree is on devbox".into()),
                ShellPlace::Workspace(ws) => Ok(login.in_dir(format!("{root}/.shelbi/wt/{ws}").into(), ws.clone())),
            }
        })));
        cx.set_global(TestShells(Rc::new(move |spec| {
            let ender = fake.clone();
            fake.specs.lock().unwrap().push(spec.clone());
            ShellDeps {
                label: ShellSpec {
                    shell: "/bin/zsh".into(),
                    ..spec.clone()
                }
                .label(),
                target: SessionRef::Workspace("zsh".into()),
                connector: Arc::new(FakeShell(fake.clone())),
                end: Arc::new(move || {
                    ender.ended.fetch_add(1, Ordering::SeqCst);
                }),
                end_in_background: false,
            }
        })))
    });
    (f, shells)
}

/// alpha, beta, then a shell opened from the New tab after them.
fn with_shell(cx: &mut TestAppContext, f: &Fixture) -> (WindowHandle<ShelbiWindow>, String) {
    let h = with_new_tab(cx, f);
    click(cx, h, "launch-open-shell");
    let id = tabs_of(cx, h).into_iter().find(|t| is_shell_tab(t)).expect("a shell's tab");
    (h, id)
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn drawn(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, selector: String) -> bool {
    bounds_in(cx, h, leak(selector)).is_some()
}

fn phase(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, id: &str) -> SessionPhase {
    read(cx, h, |w, cx| w.shells[id].0.view().read(cx).phase())
}

#[gpui::test]
fn open_shell_turns_the_new_tab_into_a_shell(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    assert_eq!(tabs_of(cx, h), ["alpha", "beta", id.as_str()], "in the New tab's place");
    assert_eq!(shells.last_spec(), ShellSpec::login(), "the login shell, in $HOME");
    assert!(shells.lock_places().is_empty(), "no project read for it");
    assert!(read(cx, h, |w, _| w.on_shell_tab() && w.shows(&id) && !w.on_new_tab()));
    assert_eq!(phase(cx, h, &id), SessionPhase::Live, "its terminal is attached");
    assert_eq!(shells.connects(), 1);
    assert!(bounds_in(cx, h, "shell-tab").is_some(), "the terminal fills the window");
    assert!(bounds_in(cx, h, "tab-plus").is_some(), "and a fresh `+` is back");

    // Its tab: the shell's name, the terminal mark in a dot's place.
    let tab = read(cx, h, |w, cx| w.tab_props(cx).into_iter().find(|t| t.name == id).unwrap());
    assert_eq!((tab.label.as_ref(), tab.shell, tab.selected, tab.working), ("zsh", true, true, false));
    assert!(drawn(cx, h, format!("tab-shell-{id}")));
    assert!(!drawn(cx, h, format!("tab-dot-{id}")));
    // The project tabs are as they were.
    assert!(drawn(cx, h, "tab-dot-alpha".into()) && drawn(cx, h, "tab-dot-beta".into()));
    assert!(!drawn(cx, h, "tab-shell-alpha".into()));
    assert!(read(cx, h, |w, cx| w.tab_props(cx).iter().filter(|t| t.shell).count() == 1));

    // Never saved with the window.
    let saved = read(cx, h, |w, _| w.window_state.tabs.clone());
    assert_eq!(saved, [ProjectKey::local("alpha"), ProjectKey::local("beta")]);
}

#[gpui::test]
fn the_shell_keeps_running_while_another_tab_shows(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    update(cx, h, |w, window, cx| w.switch_to("alpha", window, cx));
    draw(cx, h);
    assert_eq!(shown(cx, h), "alpha");
    assert!(read(cx, h, |w, _| !w.on_shell_tab() && !w.shows(&id)));
    assert!(bounds_in(cx, h, "shell-tab").is_none());
    assert_eq!(phase(cx, h, &id), SessionPhase::Live, "still attached");

    // A click on its tab brings the same shell back, no second session.
    click(cx, h, leak(format!("tab-{id}")));
    assert!(read(cx, h, |w, _| w.on_shell_tab() && w.shows(&id)));
    assert!(bounds_in(cx, h, "shell-tab").is_some());
    assert_eq!((shells.connects(), shells.ended()), (1, 0));
}

#[gpui::test]
fn exiting_the_shell_closes_its_tab(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    shells.exit();
    cx.run_until_parked();
    draw(cx, h);
    assert_eq!(tabs_of(cx, h), ["alpha", "beta"]);
    assert!(read(cx, h, |w, _| !w.on_shell_tab() && !w.shells.contains_key(&id)));
    assert_eq!(shown(cx, h), "beta", "its neighbor shows");
    assert_eq!(windows(cx).len(), 1);
}

#[gpui::test]
fn a_shell_exiting_behind_another_tab_closes_it_too(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, _) = with_shell(cx, &f);
    update(cx, h, |w, window, cx| w.switch_to("alpha", window, cx));
    shells.exit();
    cx.run_until_parked();
    assert_eq!(tabs_of(cx, h), ["alpha", "beta"]);
    assert_eq!(shown(cx, h), "alpha", "the tab shown stays");
}

#[gpui::test]
fn command_w_or_its_x_closes_the_shell(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    // ⌘W on it: the tab goes and its session ends; the window stays.
    vcx(cx, h).dispatch_action(CloseWindow);
    cx.run_until_parked();
    assert_eq!(tabs_of(cx, h), ["alpha", "beta"]);
    assert_eq!(shells.ended(), 1);
    assert_eq!(windows(cx).len(), 1);
    assert_eq!(shown(cx, h), "beta");
    let _ = id;

    // Its `×`, hovered: nothing to confirm.
    update(cx, h, |w, window, cx| w.open_new_tab(window, cx));
    draw(cx, h);
    click(cx, h, "launch-open-shell");
    let id = tabs_of(cx, h).into_iter().find(|t| is_shell_tab(t)).unwrap();
    let tab = bounds_in(cx, h, leak(format!("tab-{id}"))).unwrap();
    vcx(cx, h).simulate_mouse_move(tab.center(), None, Modifiers::none());
    draw(cx, h);
    assert!(!drawn(cx, h, format!("tab-shell-{id}")), "hovered, its mark is the `×`");
    click(cx, h, leak(format!("tab-close-{id}")));
    assert!(!cx.has_pending_prompt());
    assert_eq!(tabs_of(cx, h), ["alpha", "beta"]);
    assert_eq!(shells.ended(), 2);
}

#[gpui::test]
fn the_only_tab_closing_leaves_the_chooser(cx: &mut TestAppContext) {
    let (f, _) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    update(cx, h, |w, window, cx| {
        w.tabs = ProjectTabs::new([id.clone()]);
        w.tabs_changed(cx);
        w.close_window(window, cx);
    });
    draw(cx, h);
    assert!(read(cx, h, |w, _| w.chooser && w.shell.is_none() && w.tabs.order().is_empty()));
    assert!(bounds_in(cx, h, "chooser").is_some());
}

#[gpui::test]
fn a_shell_tab_has_no_menu_and_never_drags(cx: &mut TestAppContext) {
    let (f, _) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    update(cx, h, |w, window, cx| w.sidebar_event(SidebarEvent::OpenTabMenu(id.clone()), window, cx));
    assert!(read(cx, h, |w, _| !w.tab_menu.is_open()));
    update(cx, h, |w, window, cx| w.sidebar_event(SidebarEvent::DragTab(id.clone()), window, cx));
    assert!(read(cx, h, |w, _| !w.tab_reorder.ghost_alive()));
    assert_eq!(tabs_of(cx, h), ["alpha", "beta", id.as_str()]);
}

/// The palette's Open shell commands listed for `h` as it is now.
fn shell_commands(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> Vec<String> {
    let model = read(cx, h, |w, _| w.command_model());
    CommandRegistry::new()
        .commands(&model)
        .into_iter()
        .filter(|c| matches!(c.kind(), CommandKind::OpenShell { .. }))
        .map(|c| c.id().to_string())
        .collect()
}

/// Run the registry's command `id` as the palette does: the real dispatch,
/// not the inert window's tap.
fn run_id(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, id: &str) {
    let kind = CommandKind::from_id(id).unwrap_or_else(|| panic!("{id} resolves"));
    update(cx, h, |w, window, cx| {
        w.tap = None;
        w.run(kind, window, cx)
    });
    draw(cx, h);
}

/// Select workspace `name` as a click on its row does: the main area shows
/// it (no pane attaches in an inert window).
fn select_workspace(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, name: &str) {
    update(cx, h, |w, _, cx| {
        w.client.set_view(View::Session(name.into()));
        cx.notify();
    });
}

fn shell_tab(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> String {
    tabs_of(cx, h).into_iter().rfind(|t| is_shell_tab(t)).expect("a shell's tab")
}

#[gpui::test]
fn the_palettes_open_shell_opens_one_in_home_after_the_tabs(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let h = open(cx, &f, "alpha", 0);
    update(cx, h, |w, window, cx| w.switch_to("beta", window, cx));
    run_id(cx, h, "action:open-shell");
    let id = shell_tab(cx, h);
    assert_eq!(tabs_of(cx, h), ["alpha", "beta", id.as_str()], "a tab of its own, replacing none");
    assert!(read(cx, h, |w, _| w.on_shell_tab() && w.shows(&id)));
    assert_eq!(phase(cx, h, &id), SessionPhase::Live);
    assert_eq!(shells.last_spec(), ShellSpec::login(), "the login shell, in $HOME");
    assert!(shells.lock_places().is_empty(), "no project read for it");
    let tab = read(cx, h, |w, cx| w.tab_props(cx).into_iter().find(|t| t.name == id).unwrap());
    assert_eq!(tab.label.as_ref(), "zsh");

    // From the New tab too: the New tab stays, the shell goes before it.
    click(cx, h, "tab-plus");
    run_id(cx, h, "action:open-shell");
    let second = shell_tab(cx, h);
    assert_ne!(second, id);
    assert_eq!(tabs_of(cx, h), ["alpha", "beta", id.as_str(), second.as_str(), NEW_TAB]);
    assert!(read(cx, h, |w, _| w.shows(&second) && !w.on_new_tab()));
    assert_eq!(shells.connects(), 2);
}

#[gpui::test]
fn open_shell_in_the_project_or_workspace_opens_in_its_folder(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let h = open(cx, &f, "alpha", 0);
    run_id(cx, h, "action:open-shell-project");
    let id = shell_tab(cx, h);
    assert_eq!(tabs_of(cx, h), ["alpha", id.as_str()]);
    assert_eq!(shells.lock_places().last().cloned(), Some((Some("alpha".into()), ShellPlace::Project)));
    assert_eq!(shells.last_spec().cwd, std::path::PathBuf::from("/repo/alpha"));
    let label = read(cx, h, |w, cx| w.tab_props(cx).into_iter().find(|t| t.name == id).unwrap().label);
    assert_eq!(label.as_ref(), "zsh · Alpha", "it says where on its tab");

    // The selected workspace's worktree.
    update(cx, h, |w, window, cx| w.switch_to("alpha", window, cx));
    select_workspace(cx, h, "alpha-1");
    assert_eq!(read(cx, h, |w, _| w.command_model().shell_workspace), Some("alpha-1".into()));
    run_id(cx, h, "action:open-shell-workspace:alpha-1");
    let ws = shell_tab(cx, h);
    assert_eq!(tabs_of(cx, h), ["alpha", id.as_str(), ws.as_str()]);
    assert_eq!(
        shells.lock_places().last().cloned(),
        Some((Some("alpha".into()), ShellPlace::Workspace("alpha-1".into())))
    );
    assert_eq!(shells.last_spec().cwd, std::path::PathBuf::from("/repo/alpha/.shelbi/wt/alpha-1"));
    assert!(read(cx, h, |w, _| w.shows(&ws)));
}

#[gpui::test]
fn a_shell_place_that_cant_be_found_opens_nothing(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let h = open(cx, &f, "alpha", 0);
    run_id(cx, h, "action:open-shell-workspace:far");
    assert_eq!(tabs_of(cx, h), ["alpha"]);
    assert_eq!(shown(cx, h), "alpha");
    assert_eq!(shells.connects(), 0);
    let toast = read(cx, h, |w, _| w.toast.current(Instant::now()).map(|t| t.text.clone()));
    assert!(toast.is_some_and(|t| t.contains("devbox")), "says why");
}

#[gpui::test]
fn the_project_and_workspace_shells_are_listed_only_where_they_are(cx: &mut TestAppContext) {
    let (f, _) = setup(cx);
    let h = open(cx, &f, "alpha", 0);
    // A project tab, no workspace selected.
    update(cx, h, |w, _, _| w.client.set_view(View::Issues));
    assert_eq!(shell_commands(cx, h), ["action:open-shell", "action:open-shell-project"]);

    // A workspace on this machine selected.
    select_workspace(cx, h, "alpha-1");
    assert_eq!(
        shell_commands(cx, h),
        ["action:open-shell", "action:open-shell-project", "action:open-shell-workspace:alpha-1"]
    );
    // The same workspace on another machine: the shell runs here, so none.
    update(cx, h, |w, _, _| w.model.workspaces.iter_mut().for_each(|r| r.is_remote = true));
    assert_eq!(shell_commands(cx, h), ["action:open-shell", "action:open-shell-project"]);

    // The New tab and a shell's tab are no project: only the home folder's.
    click(cx, h, "tab-plus");
    assert_eq!(shell_commands(cx, h), ["action:open-shell"]);
    click(cx, h, "launch-open-shell");
    assert!(read(cx, h, |w, _| w.on_shell_tab()));
    assert_eq!(shell_commands(cx, h), ["action:open-shell"]);
}

/// Catalog row 22 (`ms-window-machine`): a shell tab is this Mac's, but
/// the window moving to a remote doesn't end it: it waits with this Mac's
/// tabs, attached, and is there on the way back.
#[gpui::test]
fn a_shell_tab_keeps_running_while_the_window_is_on_a_remote(cx: &mut TestAppContext) {
    let (f, shells) = setup(cx);
    let (h, id) = with_shell(cx, &f);
    let far = crate::remote_fixture::FarHost::new("wm-shell");
    super::remote_tests::reach(cx, &far);
    super::machine_tests::open_far_in(cx, &far, h);
    assert!(read(cx, h, |w, _| w.shows_key(&super::machine_tests::far_key()) && w.is_remote()));
    assert!(!tabs_of(cx, h).contains(&id), "not among devbox's tabs");
    assert_eq!(shells.ended(), 0, "never ended");
    assert_eq!(phase(cx, h, &id), SessionPhase::Live, "still attached");

    update(cx, h, |w, window, cx| w.switch_machine(shelbi_app::launch::machines::MachineId::Local, window, cx));
    draw(cx, h);
    assert_eq!(tabs_of(cx, h), ["alpha", "beta", id.as_str()]);
    assert!(read(cx, h, |w, _| w.on_shell_tab() && w.shows(&id)), "back on the shell, where it was left");
    assert_eq!(phase(cx, h, &id), SessionPhase::Live);
    assert_eq!(shells.connects(), 1, "the same session, never reconnected");
}
