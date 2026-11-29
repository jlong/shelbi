//! A shell tab (`desktop-open-shell`): the New tab's Open Shell turns the tab
//! into a login shell, its tab marked with the terminal icon where a
//! project's has its dot. Its session stays attached while another tab
//! shows, its exit closes the tab, and so does ⌘W or its `×` (ending the
//! session). It is never saved, has no context menu and never drags.
//!
//! Windows are the window tests' inert ones; the shell is a fake session
//! ([`TestShells`]), so nothing spawns a process or reaches the Shelbi home.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use futures::channel::mpsc::{unbounded, UnboundedSender};
use gpui::{Modifiers, TestAppContext};
use shelbi_app::session::{ConnectFailure, RetryPolicy, SessionRef};
use shelbi_client::SessionEvent;
use shelbi_term::Size;

use super::new_tab_tests::{click, launch_deps, with_new_tab};
use super::window_tests::{bounds_in, draw, fixture, read, shown, tabs_of, update, vcx, windows, Fixture};
use super::*;
use crate::elements::terminal::session::{Connected, SessionIo};
use crate::project_tabs::is_shell_tab;
use crate::views::session_view::{SessionConnector, SessionPhase};
use crate::views::shell_tab::{ShellDeps, TestShells};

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
}

impl FakeShells {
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
    cx.update(|cx| {
        cx.set_global(TestShells(Rc::new(move || {
            let ender = fake.clone();
            ShellDeps {
                label: "zsh".into(),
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
