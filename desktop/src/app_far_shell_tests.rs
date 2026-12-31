//! Shells on another machine (`remote-shells`): in a window on a remote,
//! every shell opens there, in a tab that looks and works as this Mac's do.
//!
//! The remote is [`FarHost`]'s, over its in-process relay: a shell's session
//! is a real one there (running `cat`), so a dropped link, a reattach and an
//! end are the real thing. This Mac's shells are the pane fakes
//! ([`super::pane_tests::FakePanes`]): one started in a remote window would
//! show there. `crates/shelbi-cli/tests/relay_panes.rs` runs the same path
//! through the real `shelbi relay`.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;

use gpui::{Modifiers, TestAppContext};
use shelbi_app::command::CommandRegistry;
use shelbi_app::launch::machines::{MachineId, MachineStatus, RECONNECT_GRACE};
use shelbi_app::panes::remote::FarPlace;
use shelbi_app::launch::{RemoteShell, RemoteTab};
use shelbi_app::panes::{Layout, LaunchKind, PaneCommand, PaneContent, PaneId, PaneLaunch};

use super::machine_tests::{far_key, machines, open_far_in, reg, status_of, tick, watch_with_clock, FAR};
use super::new_tab_tests::{click, launch_deps};
use super::pane_tests::{FakePanes, State as PaneState};
use super::remote_tests::reach;
use super::rename_tests::{double_click, editing, keys, label};
use super::window_tests::{bounds_in, draw, frame, open_at, read, tabs_of, tearoff_fixture, update, vcx, windows, Fixture};
use super::*;
use crate::panes::PaneHome;
use crate::machine_registry::REMOTE_WATCH;
use crate::panes::far_ends::FarEnd;
use crate::panes::TestPanes;
use crate::project_tabs::is_shell_tab;
use crate::remote_fixture::{FarHost, FarPanes, FAR_CHECKOUT, FAR_HOME, HOST};
use crate::views::overlay::OverlayEvent;
use crate::views::session_view::SessionPhase;
use crate::window_state::{launch_plan, WindowSession};

type Win = WindowHandle<ShelbiWindow>;

struct Rig {
    f: Fixture,
    far: FarHost,
    /// This Mac's panes: nothing a remote window does starts one.
    here: Arc<PaneState>,
}

impl Rig {
    fn panes(&self) -> Arc<FarPanes> {
        self.far.panes.clone().expect("far panes")
    }

    /// Where shells were asked for there, in order.
    fn placed(&self) -> Vec<(String, FarPlace)> {
        self.panes().placed.lock().unwrap().clone()
    }

    fn nothing_here(&self) {
        assert!(self.here.linked().is_empty(), "no shell opened on this Mac: {:?}", self.here.linked());
    }
}

/// A window on alpha, moved to devbox by opening its project there. `tag`
/// is short: the far sessions' socket paths hold it.
fn setup(cx: &mut TestAppContext, tag: &str) -> (Rig, Win) {
    let f = tearoff_fixture(cx, &["alpha"]);
    // The far panes are real sessions: their threads wake the window's tasks.
    cx.executor().allow_parking();
    launch_deps(cx);
    let far = FarHost::new(tag);
    reach(cx, &far);
    let here = Arc::new(PaneState::default());
    cx.update(|cx| cx.set_global(TestPanes(Arc::new(FakePanes(here.clone())))));
    let h = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    vcx(cx, h).simulate_resize(gpui::size(px(1600.0), px(1000.0)));
    open_far_in(cx, &far, h);
    (Rig { f, far, here }, h)
}

fn devbox() -> MachineId {
    MachineId::Host(HOST.into())
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

/// Step the clock and let the relay's threads answer until `done` holds.
fn settle(cx: &mut TestAppContext, what: &str, mut done: impl FnMut(&mut TestAppContext) -> bool) {
    for _ in 0..1000 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

fn shell_tabs(cx: &mut TestAppContext, h: Win) -> Vec<String> {
    tabs_of(cx, h).into_iter().filter(|t| is_shell_tab(t)).collect()
}

/// Where tab `id`'s panes are: a shell tab's own, or the shown page's of a
/// project tab.
fn home(w: &ShelbiWindow, id: &str) -> PaneHome {
    match is_shell_tab(id) {
        true => PaneHome::shell(id),
        false => w.pane_home().filter(|at| at.tab == id).expect("the project shows"),
    }
}

/// The first card one of tab `id`'s panes shows, saying how it ended.
fn card(cx: &mut TestAppContext, h: Win, id: &str) -> Option<String> {
    read(cx, h, |w, _| w.panes.get(&home(w, id))?.sessions.values().find_map(|s| s.ended.as_ref().map(|e| e.how.clone())))
}

/// The phase of each of tab `id`'s panes, in pane order. A pane that shows a
/// card (its session never started, or refused the attach) fails the test
/// here, with what the card says: it doesn't try again by itself, so nothing
/// a test waits for would come.
fn phases(cx: &mut TestAppContext, h: Win, id: &str) -> Vec<SessionPhase> {
    if let Some(how) = card(cx, h, id) {
        panic!("a far shell gave up: {how}");
    }
    read(cx, h, |w, cx| {
        w.panes
            .get(&home(w, id))
            .map(|set| {
                let ids: Vec<PaneId> = set.layout().panes().map(|(id, _)| id.clone()).collect();
                ids.iter().filter_map(|id| set.sessions.get(id)).map(|s| s.view.read(cx).phase()).collect()
            })
            .unwrap_or_default()
    })
}

/// Wait until tab `id` has `n` panes, each attached. A pane attaches at the
/// size it is drawn at, so the window draws as it would on screen.
fn live(cx: &mut TestAppContext, h: Win, id: &str, n: usize) {
    settle(cx, "the far shell", |cx| {
        draw(cx, h);
        phases(cx, h, id) == vec![SessionPhase::Live; n]
    });
}

/// Run the registry's command `id` as the palette does.
fn run_id(cx: &mut TestAppContext, h: Win, id: &str) {
    let kind = CommandKind::from_id(id).unwrap_or_else(|| panic!("{id} resolves"));
    update(cx, h, |w, window, cx| {
        w.tap = None;
        w.run(kind, window, cx)
    });
    draw(cx, h);
}

fn shell_commands(cx: &mut TestAppContext, h: Win) -> Vec<(String, String)> {
    let model = read(cx, h, |w, _| w.command_model());
    CommandRegistry::new()
        .commands(&model)
        .into_iter()
        .filter(|c| matches!(c.kind(), CommandKind::OpenShell { .. }))
        .map(|c| (c.id().to_string(), c.to_entry().subtitle.unwrap_or_default()))
        .collect()
}

fn toast(cx: &mut TestAppContext, h: Win) -> Option<String> {
    read(cx, h, |w, cx| w.toast_showing(cx).map(|t| t.text.to_string()))
}

/// A shell in home there, open and attached: its tab.
fn open_one(cx: &mut TestAppContext, h: Win) -> String {
    let before = shell_tabs(cx, h);
    run_id(cx, h, "action:open-shell");
    let id = shell_tabs(cx, h).into_iter().find(|t| !before.contains(t)).expect("a shell's tab, at once");
    live(cx, h, &id, 1);
    id
}

/// Split the shown tab with `cmd` and load a Shell: the new pane.
fn split(cx: &mut TestAppContext, h: Win, cmd: PaneCommand) -> PaneId {
    let before = read(cx, h, |w, _| w.shown_panes().map_or(1, |s| s.layout().len()));
    vcx(cx, h).simulate_keystrokes(&crate::keys::test_keys::pane_spec(cmd));
    settle(cx, "the split", |cx| {
        draw(cx, h);
        read(cx, h, |w, _| w.shown_panes().is_some_and(|s| s.layout().len() == before + 1))
    });
    let id = read(cx, h, |w, _| w.shown_panes().unwrap().layout().focused().clone());
    update(cx, h, |w, window, cx| w.apply_overlay_event(OverlayEvent::LoadPane(LaunchKind::Shell), window, cx));
    id
}

/// What the window's slot is saved as now.
fn slot(cx: &mut TestAppContext, h: Win) -> window_state::Slot {
    update(cx, h, |w, _, cx| {
        w.flush_pane_saves(cx);
        w.record_slot(cx);
    });
    cx.update(|cx| cx.global::<Shell>().session.slots[0].clone())
}

/// ⌘Q's last window: it closes, and the app's hold on devbox goes.
fn quit(cx: &mut TestAppContext, h: Win) {
    update(cx, h, |w, window, cx| {
        w.quit_panes(cx);
        window.remove_window();
    });
    let machines = machines(cx);
    cx.update(|cx| machines.update(cx, |r, cx| r.disconnect(HOST, cx)));
    cx.run_until_parked();
}

/// The next launch, from `slot` as the app reads it.
fn relaunch(cx: &mut TestAppContext, rig: &Rig, slot: window_state::Slot) -> Win {
    relaunch_from(cx, rig, serde_json::to_value(WindowSession { slots: vec![slot] }).unwrap())
}

/// The next launch, from the window file as `saved`.
fn relaunch_from(cx: &mut TestAppContext, rig: &Rig, saved: serde_json::Value) -> Win {
    let (session, _) = crate::window_state_read::read(&serde_json::to_vec(&saved).unwrap());
    let mut plan = launch_plan(Some(&session), None, None, &|_| true, &|_| WindowState::default());
    assert_eq!(plan.len(), 1);
    let w = plan.remove(0);
    let deps = rig.f.deps.clone();
    cx.update(|cx| {
        let h = match &w.project {
            Some(key) => open_window_on(key, None, w.slot, w.state, None, cx),
            None => open_window_as(Opening::Blank, w.slot, w.state, None, cx),
        }
        .expect("the window opens");
        h.update(cx, |w, _, _| {
            w.chat_deps = Some(deps.sessions.clone());
            w.workspace_deps = Some(deps);
        })
        .unwrap();
        h
    })
}

// ----- opening ------------------------------------------------------------------------------------

#[gpui::test]
fn open_shell_on_a_remotes_new_tab_opens_there(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "fa");
    update(cx, h, |w, window, cx| w.open_new_tab(window, cx));
    draw(cx, h);
    click(cx, h, "launch-open-shell");
    let [id] = shell_tabs(cx, h).try_into().expect("one shell's tab");
    assert_eq!(tabs_of(cx, h), [FAR, id.as_str()], "in the New tab's place");
    assert!(read(cx, h, |w, _| w.on_shell_tab() && w.shows(&id)));
    live(cx, h, &id, 1);

    assert_eq!(rig.placed(), [(String::new(), FarPlace::Home)]);
    assert_eq!(rig.panes().dirs(), [PathBuf::from(FAR_HOME)], "the far user's home folder");
    assert!(rig.panes().names()[0].starts_with("/pane/"), "{:?}", rig.panes().names());
    rig.nothing_here();
    // Its tab is a shell's, saying the far shell's name.
    let tab = read(cx, h, |w, cx| w.tab_props(cx).into_iter().find(|t| t.name == id).unwrap());
    assert_eq!((tab.label.as_ref(), tab.shell, tab.selected), ("bash", true, true));
    assert!(bounds_in(cx, h, leak(format!("tab-shell-{id}"))).is_some(), "the terminal mark");
    assert!(bounds_in(cx, h, "shell-tab").is_some());
    let focused = update(cx, h, |w, window, cx| w.focused_pane_target(cx).is_some_and(|f| f.is_focused(window)));
    assert!(focused, "with the keyboard");
    // Its files are the far machine's: a drop goes there, a path opens there.
    let far_files = read(cx, h, |w, _| match &w.panes[&PaneHome::shell(&id)].machine {
        crate::panes::set::PaneMachine::Remote(far) => far.files.key().host().map(str::to_string),
        crate::panes::set::PaneMachine::Local => None,
    });
    assert_eq!(far_files.as_deref(), Some(HOST));
}

#[gpui::test]
fn the_palettes_open_shell_commands_open_on_the_windows_machine(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "fb");
    // A workspace whose worktree is on devbox is selected.
    update(cx, h, |w, _, cx| {
        let mut ws = w.model.workspaces.first().cloned().unwrap_or_default();
        ws.name = "alpha".into();
        ws.is_remote = false;
        w.model.workspaces = vec![ws];
        w.client.set_view(View::Session("alpha".into()));
        cx.notify();
    });
    let listed = shell_commands(cx, h);
    let ids: Vec<&str> = listed.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(ids, ["action:open-shell", "action:open-shell-project", "action:open-shell-workspace:alpha"]);
    assert!(listed.iter().all(|(_, says)| says.ends_with("on devbox")), "{listed:?}");
    // One on a third machine has none, as on this Mac.
    update(cx, h, |w, _, _| w.model.workspaces[0].is_remote = true);
    assert_eq!(shell_commands(cx, h).len(), 2);
    update(cx, h, |w, _, _| w.model.workspaces[0].is_remote = false);

    for id in ids {
        run_id(cx, h, id);
        let tab = shell_tabs(cx, h).pop().unwrap();
        live(cx, h, &tab, 1);
        // Back on the project for the next one.
        update(cx, h, |w, window, cx| w.switch_to(FAR, window, cx));
    }
    assert_eq!(
        rig.placed(),
        [
            (String::new(), FarPlace::Home),
            ("far".to_string(), FarPlace::Project),
            ("far".to_string(), FarPlace::Workspace { name: "alpha".into() }),
        ]
    );
    let worktree = format!("{FAR_CHECKOUT}/.shelbi/wt/alpha");
    assert_eq!(rig.panes().dirs(), [FAR_HOME, FAR_CHECKOUT, &worktree].map(PathBuf::from));
    let labels: Vec<String> = shell_tabs(cx, h).iter().map(|id| label(cx, h, id)).collect();
    assert_eq!(labels, ["bash", "bash · Far", "bash · alpha"]);
    rig.nothing_here();
}

/// "Remote has an older Shelbi": one clear sentence, and nothing opens.
#[gpui::test]
fn a_shell_that_cant_open_says_why_and_leaves_no_tab(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "fc");
    run_id(cx, h, "action:open-shell-workspace:gone");
    settle(cx, "the refusal", |cx| toast(cx, h).is_some());
    assert_eq!(toast(cx, h).unwrap(), "Couldn't open a shell on devbox: There's no workspace named gone.");
    assert_eq!(tabs_of(cx, h), [FAR]);

    rig.panes().placeless.store(true, Ordering::SeqCst);
    update(cx, h, |w, _, cx| w.show_toast(None, cx));
    update(cx, h, |w, window, cx| w.open_new_tab(window, cx));
    draw(cx, h);
    click(cx, h, "launch-open-shell");
    settle(cx, "the older Shelbi's answer", |cx| toast(cx, h).is_some());
    assert_eq!(toast(cx, h).unwrap(), "Shelbi on devbox is too old to open shells: update it there.");
    assert_eq!(tabs_of(cx, h), [FAR, NEW_TAB], "the New tab has its place back");
    assert!(read(cx, h, |w, _| w.on_new_tab() && w.shells.is_empty()));
    assert!(rig.panes().names().is_empty());
    rig.nothing_here();
}

/// The folder a local shell opens in is found off the UI thread: a window
/// that moved to a remote meanwhile keeps the shell with this Mac's tabs.
#[gpui::test]
fn a_local_shell_found_after_the_window_left_waits_with_this_macs_tabs(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "fd");
    let spec = shelbi_app::launch::shell::ShellSpec::login();
    update(cx, h, |w, window, cx| w.open_shell_tab(spec, ShellTabAt::End, window, cx));
    assert_eq!(tabs_of(cx, h), [FAR]);
    assert!(read(cx, h, |w, _| w.shows(FAR)));
    assert_eq!(rig.here.linked().len(), 1);
    assert!(rig.panes().names().is_empty());
    update(cx, h, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    assert_eq!(shell_tabs(cx, h).len(), 1);
}

// ----- as a local one -----------------------------------------------------------------------------

#[gpui::test]
fn a_far_shell_tab_renames_reorders_exits_and_closes_like_a_local_one(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "fe");
    let first = open_one(cx, h);
    let second = open_one(cx, h);
    double_click(cx, h, leak(format!("tab-{first}")));
    assert_eq!(editing(cx, h), Some("bash".into()));
    keys(cx, h, "d e v enter");
    assert_eq!(label(cx, h, &first), "dev");

    // A drag never takes it, here or to another window.
    update(cx, h, |w, window, cx| w.sidebar_event(SidebarEvent::DragTab(first.clone()), window, cx));
    assert!(read(cx, h, |w, _| !w.tab_reorder.ghost_alive()));
    let from = h.window_id();
    cx.update(|cx| tab_tearoff_host::move_tab_to(first.clone(), from, None, cx));
    cx.run_until_parked();
    assert_eq!(tabs_of(cx, h), [FAR, first.as_str(), second.as_str()]);
    assert_eq!(windows(cx).len(), 1);

    // ⌘W ends the shown one there.
    update(cx, h, |w, window, cx| w.switch_to(&second, window, cx));
    draw(cx, h);
    vcx(cx, h).dispatch_action(CloseWindow);
    settle(cx, "the end", |_| rig.panes().running().len() == 1);
    assert_eq!(tabs_of(cx, h), [FAR, first.as_str()]);
    assert_eq!(toast(cx, h), None, "nothing to say");

    // The other one's shell exits (here `cat`, at the end of its input),
    // well after it started: its tab goes by itself.
    update(cx, h, |w, _, cx| {
        for s in w.panes.get_mut(&PaneHome::shell(&first)).unwrap().sessions.values_mut() {
            s.started = cx.background_executor().now() - Duration::from_secs(10);
        }
    });
    update(cx, h, |w, window, cx| w.switch_to(&first, window, cx));
    draw(cx, h);
    if cfg!(windows) {
        click(cx, h, leak(format!("tab-{first}")));
        vcx(cx, h).dispatch_action(CloseWindow);
    } else {
        vcx(cx, h).simulate_keystrokes("ctrl-d");
    }
    settle(cx, "the tab going with its shell", |cx| shell_tabs(cx, h).is_empty());
    assert_eq!(tabs_of(cx, h), [FAR]);
    assert!(rig.panes().running().is_empty());
}

#[gpui::test]
fn a_far_shell_tab_splits_there_in_the_focused_panes_folder(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "ff");
    let id = open_one(cx, h);
    split(cx, h, PaneCommand::SplitRight);
    live(cx, h, &id, 2);
    split(cx, h, PaneCommand::SplitDown);
    live(cx, h, &id, 3);
    let names = rig.panes().names();
    assert_eq!(names.len(), 3);
    assert!(names.iter().all(|n| n.starts_with("/pane/")), "{names:?}");
    // `cat` runs in the temp folder whatever it was asked: that is where
    // the focused pane says it is, on Windows too (its session answers with
    // the folder it was spawned in). Canonical, since the temp folder may be
    // a symlink or a short name (`RUNNER~1`).
    let at = std::env::temp_dir().canonicalize().unwrap();
    for dir in &rig.panes().dirs()[1..] {
        assert_eq!(dir.canonicalize().unwrap(), at);
    }
    rig.nothing_here();
    // Closing the last pane closes the tab, each ended there.
    for left in [2, 1, 0] {
        vcx(cx, h).dispatch_action(CloseWindow);
        settle(cx, "a pane's end", |_| rig.panes().running().len() == left);
    }
    assert_eq!(tabs_of(cx, h), [FAR]);
}

/// What each of the shown tab's `panes` shows.
#[cfg(unix)]
fn screens<const N: usize>(cx: &mut TestAppContext, h: Win, panes: [&PaneId; N]) -> [String; N] {
    read(cx, h, |w, cx| {
        let sessions = &w.shown_panes().unwrap().sessions;
        panes.map(|id| {
            let text = sessions[id].view.read(cx).pane().map(|t| t.read(cx).terminal_text());
            text.unwrap_or_default().trim().to_string()
        })
    })
}

/// Ctrl+H, J, K and L (`shell-tab-focus-keys`) in a far shell tab, as in one
/// here: the shell's in one pane, the focus's between two side by side. `cat`
/// runs in each, so the terminal shows what reached it (`^H`, once).
#[cfg(unix)]
#[gpui::test]
fn the_focus_keys_move_between_a_far_shell_tabs_panes(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "fx");
    let id = open_one(cx, h);
    let first = read(cx, h, |w, _| w.shown_panes().unwrap().layout().focused().clone());
    // The letter after them shows that each arrived before it was looked at.
    keys(cx, h, "ctrl-h ctrl-l ctrl-k x");
    settle(cx, "the shell's keys", |cx| {
        draw(cx, h);
        screens(cx, h, [&first])[0].contains('x')
    });
    assert_eq!(screens(cx, h, [&first]), ["^H^L^Kx"], "once each");

    let second = split(cx, h, PaneCommand::SplitRight);
    live(cx, h, &id, 2);
    let focused = |cx: &mut TestAppContext| {
        update(cx, h, |w, window, cx| {
            let set = w.shown_panes().unwrap();
            let at = set.layout().focused().clone();
            assert!(set.sessions[&at].view.read(cx).contains_focus(window, cx), "{at} has the keyboard");
            at
        })
    };
    assert_eq!(focused(cx), second);
    if !crate::keys::MAC {
        // A terminal keeps every plain Ctrl key; Ctrl+Shift+H steps left.
        keys(cx, h, "ctrl-shift-h");
        assert_eq!(focused(cx), first);
        return;
    }
    keys(cx, h, "ctrl-l");
    assert_eq!(focused(cx), second, "the right edge");
    keys(cx, h, "ctrl-h");
    assert_eq!(focused(cx), first);
    keys(cx, h, "ctrl-h");
    assert_eq!(focused(cx), first, "the left edge");
    keys(cx, h, "y");
    keys(cx, h, "ctrl-l");
    assert_eq!(focused(cx), second);
    keys(cx, h, "z");
    let mut on = [String::new(), String::new()];
    for _ in 0..200 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        draw(cx, h);
        on = screens(cx, h, [&first, &second]);
        if on[0].contains('y') && on[1].contains('z') {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(on, ["^H^L^Kxy", "z"], "no focus key reached a shell");
    rig.nothing_here();
}

/// A split of a remote project tab: the main pane's folder is the project's
/// there, or the shown workspace's worktree there.
#[gpui::test]
fn a_remote_projects_split_starts_in_the_folder_the_main_pane_shows(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "fg");
    let tab = FAR.to_string();
    split(cx, h, PaneCommand::SplitRight);
    live(cx, h, &tab, 1);
    assert_eq!(rig.panes().dirs(), [PathBuf::from(FAR_CHECKOUT)]);

    // On workspace alpha.
    let first = read(cx, h, |w, _| w.client.view().clone());
    update(cx, h, |w, window, cx| {
        w.client.set_view(View::Session("alpha".into()));
        w.focus_main_view(window, cx);
        cx.notify();
    });
    draw(cx, h);
    assert!(read(cx, h, |w, _| w.shown_panes().is_none()), "a page of its own, there too");
    split(cx, h, PaneCommand::SplitDown);
    live(cx, h, &tab, 1);
    assert_eq!(rig.panes().dirs()[1], PathBuf::from(format!("{FAR_CHECKOUT}/.shelbi/wt/alpha")));

    // Back on the first page: its pane, attached again to the same session.
    let names = rig.panes().names();
    update(cx, h, |w, _, cx| {
        w.client.set_view(first);
        cx.notify();
    });
    live(cx, h, &tab, 1);
    assert_eq!(rig.panes().names(), names, "none started again");
    assert_eq!(rig.panes().running(), names, "and both run on");
    rig.nothing_here();
}

// ----- the connection -----------------------------------------------------------------------------

#[gpui::test]
fn a_dropped_connection_keeps_the_shells_and_attaches_again(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "fh");
    let id = open_one(cx, h);
    split(cx, h, PaneCommand::SplitRight);
    live(cx, h, &id, 2);
    let names = rig.panes().names();

    rig.far.cut_link();
    settle(cx, "the drop", |cx| phases(cx, h, &id).iter().all(|p| *p != SessionPhase::Live));
    assert_eq!(phases(cx, h, &id).len(), 2, "still its panes, reconnecting");
    assert_eq!(card(cx, h, &id), None, "no ended card");
    assert_eq!(rig.panes().running(), names, "they run on there");
    rig.far.restore_link();
    live(cx, h, &id, 2);
    assert_eq!(rig.panes().names(), names, "the same sessions: none started again");
}

#[gpui::test]
fn switching_to_this_mac_parks_the_remotes_shells_and_brings_them_back(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "fi");
    let there = open_one(cx, h);
    update(cx, h, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    draw(cx, h);
    assert!(shell_tabs(cx, h).is_empty(), "devbox's shell isn't among this Mac's tabs");
    assert_eq!(phases(cx, h, &there), [SessionPhase::Live], "still attached");

    // One here too: each keeps to its machine, and to its own pane ids.
    run_id(cx, h, "action:open-shell");
    let here = shell_tabs(cx, h).pop().unwrap();
    assert_eq!(rig.here.linked().len(), 1);
    assert_eq!(rig.panes().names().len(), 1);
    let mine = rig.here.linked()[0].0.to_string();
    assert_ne!(rig.panes().names()[0], format!("/pane/{mine}"));
    draw(cx, h);
    double_click(cx, h, leak(format!("tab-{here}")));
    keys(cx, h, "h e r e enter");
    assert_eq!(label(cx, h, &here), "here");
    assert_eq!(read(cx, h, |w, _| w.shells[&there].label().to_string()), "bash");
    vcx(cx, h).dispatch_action(CloseWindow);
    cx.run_until_parked();
    assert_eq!((rig.here.ended().len(), rig.panes().running().len()), (1, 1), "only this Mac's ended");

    update(cx, h, |w, window, cx| w.switch_machine(devbox(), window, cx));
    draw(cx, h);
    assert_eq!(tabs_of(cx, h), [FAR, there.as_str()]);
    assert!(read(cx, h, |w, _| w.shows(&there)), "back on the shell it was left on");
    assert_eq!(phases(cx, h, &there), [SessionPhase::Live]);
    assert_eq!(rig.panes().names().len(), 1, "the same session");
}

#[gpui::test]
fn disconnecting_a_machine_keeps_its_shell_tabs_for_the_next_connect(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "fj");
    let id = open_one(cx, h);
    let names = rig.panes().names();
    let machines = machines(cx);
    cx.update(|cx| machines.update(cx, |r, cx| r.disconnect(HOST, cx)));
    cx.run_until_parked();
    assert!(read(cx, h, |w, _| w.machine.is_local()), "the window comes home");
    assert!(phases(cx, h, &id).is_empty(), "nothing here holds the link or reconnects it");
    assert_eq!(rig.panes().running(), names, "it runs on there");

    update(cx, h, |w, window, cx| w.switch_machine(devbox(), window, cx));
    live(cx, h, &id, 1);
    assert_eq!(tabs_of(cx, h), [FAR, id.as_str()]);
    assert_eq!(rig.panes().names(), names);
}

/// "Last project tab closes and only shells are left": the machine stays
/// connected, also with the window on this Mac.
#[gpui::test]
fn a_machine_with_only_a_shell_tab_stays_connected(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "fk");
    let clock = watch_with_clock(cx);
    let id = open_one(cx, h);
    update(cx, h, |w, window, cx| {
        w.switch_to(FAR, window, cx);
        w.after_quit_project(far_key(), window, cx);
    });
    assert_eq!(tabs_of(cx, h), [id.as_str()]);
    let in_use = |cx: &mut TestAppContext| cx.update(|cx| hosts_in_use(cx).contains(HOST));
    assert!(in_use(cx));
    update(cx, h, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    cx.update(crate::machine_registry::sweep);
    tick(cx, &clock, 3);
    assert!(in_use(cx), "a parked shell still needs it");
    assert_eq!(status_of(cx, &rig.far), MachineStatus::Connected);
    assert_eq!(phases(cx, h, &id), [SessionPhase::Live]);
}

/// A far machine past its grace: a shell tab shows its machine screen over
/// its panes, as a project tab does, and the panes are there when it's back.
#[gpui::test]
fn a_shell_tab_shows_its_machines_screen_when_it_cant_be_reached(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    cx.executor().allow_parking();
    let far = FarHost::new("fl");
    reach(cx, &far);
    let clock = watch_with_clock(cx);
    let h = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    open_far_in(cx, &far, h);
    let id = open_one(cx, h);
    assert_eq!(read(cx, h, |w, cx| w.machine_screen(cx)), None);
    far.cut_link();
    let looks = RECONNECT_GRACE.as_secs() / REMOTE_WATCH.as_secs();
    tick(cx, &clock, looks as usize + 3);
    draw(cx, h);
    let screen = read(cx, h, |w, cx| w.machine_screen(cx)).expect("its machine screen");
    assert_eq!(screen.kind, boot_view::MachineScreenKind::Unreachable);
    assert!(bounds_in(cx, h, "machine-screen").is_some() && bounds_in(cx, h, "shell-tab").is_none());
    far.restore_link();
    update(cx, h, |w, window, cx| {
        w.machine_click(boot_view::MachineClick::Action(boot_view::MachineAction::TryNow), window, cx)
    });
    settle(cx, "the machine back", |cx| {
        tick(cx, &clock, 1);
        status_of(cx, &far) == MachineStatus::Connected
    });
    live(cx, h, &id, 1);
    assert!(bounds_in(cx, h, "shell-tab").is_some());
    assert_eq!(far.panes.as_ref().unwrap().names().len(), 1);
}

/// The far Shelbi was replaced while the link was down: Reopen, and each
/// shell is attached again over the new connection.
#[gpui::test]
fn reopen_brings_a_changed_machines_shells_back(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "fu");
    let clock = watch_with_clock(cx);
    let id = open_one(cx, h);
    let names = rig.panes().names();
    let native = Some(shelbi_app::launch::NativeCapability::current());
    rig.far.remote.set_far_version(HOST, "0.0.2", native);
    rig.far.cut_link();
    rig.far.restore_link();
    settle(cx, "the change", |cx| {
        tick(cx, &clock, 1);
        matches!(status_of(cx, &rig.far), MachineStatus::Error(_))
    });
    draw(cx, h);
    let screen = read(cx, h, |w, cx| w.machine_screen(cx)).expect("the machine screen");
    assert_eq!(screen.action, Some(boot_view::MachineAction::Reopen));
    // It's the same Shelbi as this one again.
    let native = shelbi_app::launch::NativeCapability::current();
    rig.far.remote.set_far_version(HOST, env!("CARGO_PKG_VERSION"), Some(native));
    click(cx, h, "machine-screen-action");
    // Its pane gave up on the changed Shelbi, and says so until it's let go.
    settle(cx, "the pane let go", |cx| card(cx, h, &id).is_none());
    live(cx, h, &id, 1);
    assert_eq!(status_of(cx, &rig.far), MachineStatus::Connected);
    assert!(read(cx, h, |w, _| w.shows(&id)));
    assert_eq!(rig.panes().names(), names, "the same session");
}

// ----- closing ------------------------------------------------------------------------------------

/// "Closing a remote shell tab" with the machine out of reach: the user is
/// told, and the sessions end as soon as Shelbi has it again.
#[gpui::test]
fn closing_a_shell_out_of_reach_ends_it_on_the_next_connect(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "fm");
    let id = open_one(cx, h);
    split(cx, h, PaneCommand::SplitRight);
    live(cx, h, &id, 2);
    let names = rig.panes().names();
    rig.far.cut_link();
    settle(cx, "the drop", |cx| phases(cx, h, &id).iter().all(|p| *p != SessionPhase::Live));

    update(cx, h, |w, window, cx| w.close_shell_tab(&id, window, cx));
    assert_eq!(tabs_of(cx, h), [FAR], "the tab goes");
    let said = toast(cx, h).expect("the user knows");
    assert_eq!(said, "Can't reach devbox. What you closed keeps running there until Shelbi reconnects.");
    assert_eq!(rig.panes().running(), names);
    let owed = read(cx, h, |w, _| w.far_ends.owed());
    assert_eq!(owed.len(), 2, "{owed:?}");

    rig.far.restore_link();
    let machines = machines(cx);
    settle(cx, "the sessions ending", |cx| {
        cx.update(|cx| {
            machines.update(cx, |r, cx| {
                r.probe_now(HOST, cx);
                cx.notify();
            })
        });
        rig.panes().running().is_empty()
    });
    settle(cx, "the list", |cx| read(cx, h, |w, _| w.far_ends.owed().is_empty()));
}

#[gpui::test]
fn closing_a_window_ends_its_far_shells_too(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "fn");
    cx.update(|cx| cx.on_window_closed(|cx, id| window_closed(id, cx)).detach());
    let live_one = open_one(cx, h);
    let other = open_at(cx, &rig.f, "alpha", 1, frame(1000.0, 0.0), &["alpha"]);
    assert_eq!(phases(cx, h, &live_one), [SessionPhase::Live]);
    update(cx, h, |_, window, _| window.remove_window());
    settle(cx, "the shell's end", |_| rig.panes().running().is_empty());
    assert!(toast(cx, other).is_none());
}

/// Restore Previous Session off: quitting ends the shells there, as it does
/// this Mac's; one out of reach is left on the list for the next run.
#[gpui::test]
fn quitting_with_restore_off_ends_the_far_shells(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "fo");
    open_one(cx, h);
    update(cx, h, |w, _, cx| w.quit_panes(cx));
    assert_eq!(rig.panes().running().len(), 1, "restore on: it keeps running");
    cx.update(|cx| cx.global_mut::<Shell>().fresh = true);
    update(cx, h, |w, _, cx| w.quit_panes(cx));
    settle(cx, "the end", |_| rig.panes().running().is_empty());

    let id = open_one(cx, h);
    rig.far.cut_link();
    settle(cx, "the drop", |cx| phases(cx, h, &id).iter().all(|p| *p != SessionPhase::Live));
    update(cx, h, |w, _, cx| w.quit_panes(cx));
    let running = rig.panes().running();
    let owed: Vec<FarEnd> = read(cx, h, |w, _| w.far_ends.owed());
    assert_eq!(owed.len(), 1);
    assert_eq!(running, [format!("/pane/{}", owed[0].id)]);
}

// ----- quitting and coming back -------------------------------------------------------------------

#[gpui::test]
fn far_shell_tabs_come_back_on_their_machine_and_attach(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "fp");
    let id = open_one(cx, h);
    split(cx, h, PaneCommand::SplitRight);
    live(cx, h, &id, 2);
    let names = rig.panes().names();
    let saved = slot(cx, h);
    assert!(saved.state.shell_tabs.is_empty(), "none an older build would open on this Mac");
    assert_eq!(saved.state.far_shell_tabs[0].set.as_deref(), Some(HOST));
    quit(cx, h);
    assert_eq!(rig.panes().running(), names, "they keep running");

    // The window was left on it: it comes back on devbox, showing it.
    let h = relaunch(cx, &rig, saved);
    settle(cx, "the restored shells", |cx| {
        draw(cx, h);
        let tabs = shell_tabs(cx, h);
        tabs.len() == 1 && phases(cx, h, &tabs[0]) == [SessionPhase::Live, SessionPhase::Live]
    });
    draw(cx, h);
    let [back] = shell_tabs(cx, h).try_into().unwrap();
    assert_eq!(tabs_of(cx, h), [FAR, back.as_str()]);
    assert!(read(cx, h, |w, _| w.machine == devbox() && w.shows(&back)));
    assert_eq!(label(cx, h, &back), "bash");
    assert_eq!(rig.panes().names(), names, "attached, none started again");
    rig.nothing_here();
}

/// A tab that doesn't read there: its shell is found where it runs.
#[gpui::test]
fn the_far_shells_of_a_tab_that_doesnt_read_are_attached_to_again(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "fz");
    open_one(cx, h);
    let names = rig.panes().names();
    let mut saved = serde_json::to_value(WindowSession { slots: vec![slot(cx, h)] }).unwrap();
    quit(cx, h);
    let layout = &mut saved["slots"][0]["far_shell_tabs"][0]["layout"];
    let pane = layout["focused"].as_str().unwrap().to_string();
    layout["panes"][pane] = serde_json::json!({ "kind": "hologram" });

    let h = relaunch_from(cx, &rig, saved);
    settle(cx, "the shell", |cx| {
        draw(cx, h);
        let tabs = shell_tabs(cx, h);
        tabs.len() == 1 && phases(cx, h, &tabs[0]) == [SessionPhase::Live]
    });
    assert!(read(cx, h, |w, _| w.machine == devbox()));
    assert_eq!(rig.panes().names(), names, "attached, none started again");
    rig.nothing_here();
}

/// Its machine restarted, or it was closed there: nothing starts in its
/// place, and the tab goes.
#[gpui::test]
fn a_far_shell_whose_session_is_gone_is_left_out(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "fq");
    open_one(cx, h);
    let kept = open_one(cx, h);
    split(cx, h, PaneCommand::SplitRight);
    live(cx, h, &kept, 2);
    let names = rig.panes().names();
    let saved = slot(cx, h);
    quit(cx, h);
    rig.panes().kill(&names[0]);
    rig.panes().kill(&names[1]);
    settle(cx, "the sessions' end", |_| rig.panes().running().len() == 1);

    let h = relaunch(cx, &rig, saved);
    settle(cx, "what still runs", |cx| {
        draw(cx, h);
        let tabs = shell_tabs(cx, h);
        tabs.len() == 1 && phases(cx, h, &tabs[0]) == [SessionPhase::Live]
    });
    assert_eq!(rig.panes().names(), names, "none started");
    assert_eq!(rig.panes().running(), names[2..]);
    assert_eq!(rig.placed().len(), 2, "no folder asked for");
    rig.nothing_here();
}

// ----- the shells open there ----------------------------------------------------------------------

/// A shell tab of the app on devbox, `label`led, with a pane for each of its
/// `n` sessions; and a client of each, as that app is.
fn theirs(rig: &Rig, label: &str, n: usize) -> (RemoteShell, Vec<shelbi_client::Connection>) {
    let pane = || {
        let dir = PathBuf::from(FAR_HOME);
        Layout::shell_tab(PaneContent::Session(PaneLaunch { kind: LaunchKind::Shell, dir }))
    };
    let layout = (1..n).fold(pane(), |layout, _| layout.beside(pane()).unwrap()).save();
    let ids: Vec<PaneId> = layout.sessions().cloned().collect();
    let clients = ids.iter().map(|id| rig.panes().open_there(id, 90)).collect();
    let shell = RemoteShell { session: ids[0].clone(), label: label.into(), named: Some(false), layout };
    (shell, clients)
}

fn project_tab(name: &str) -> RemoteTab {
    RemoteTab::Project(name.into())
}

fn shell_tab(shell: &RemoteShell) -> RemoteTab {
    RemoteTab::Shell(shell.session.clone())
}

/// A window on alpha, and devbox with ten projects, not connected yet.
fn not_connected(cx: &mut TestAppContext, tag: &str) -> (Rig, Win) {
    let (rig, h) = setup(cx, tag);
    let names = ["a1", "a2", "a3", "a4", "a5", "a6", "a7", "a8", "a9", "far"];
    rig.far.remote.add_host(HOST, crate::remote_fixture::USER, &names.map(|n| (n, "~/Workspaces/far")));
    disconnect(cx);
    (rig, h)
}

fn disconnect(cx: &mut TestAppContext) {
    let machines = machines(cx);
    cx.update(|cx| machines.update(cx, |r, cx| r.disconnect(HOST, cx)));
    cx.run_until_parked();
}

fn connect(cx: &mut TestAppContext, h: Win) {
    update(cx, h, |w, window, cx| w.pick_from_switcher(devbox(), window, cx));
    draw(cx, h);
}

fn labels(cx: &mut TestAppContext, h: Win) -> Vec<String> {
    read(cx, h, |w, _| {
        let label = |id: &String| w.shells.get(id).map_or(id.clone(), |tab| tab.label().to_string());
        w.tabs.order().iter().map(label).collect()
    })
}

#[gpui::test]
fn a_connect_shows_the_three_projects_and_two_shells_open_there(cx: &mut TestAppContext) {
    let (rig, h) = not_connected(cx, "ga");
    let (one, one_there) = theirs(&rig, "zsh", 1);
    let (two, two_there) = theirs(&rig, "logs", 2);
    let tabs = [project_tab("a7"), shell_tab(&one), project_tab("far"), shell_tab(&two), project_tab("a2")];
    rig.far.remote.set_far_tabs(HOST, &[one, two.clone()], &tabs, Some(shell_tab(&two)));
    let names = rig.panes().names();
    connect(cx, h);
    assert_eq!(labels(cx, h), ["devbox:a7", "zsh", "devbox:far", "logs", "devbox:a2"]);
    let [first, second] = shell_tabs(cx, h).try_into().unwrap();
    assert!(read(cx, h, |w, _| w.shows(&second)), "the tab selected there");
    live(cx, h, &second, 2);
    assert_eq!(rig.panes().names(), names, "attached: no session started");
    rig.nothing_here();

    // The tab behind has attached as well, or waits to be drawn: either way
    // its session is the size its own user has it.
    assert_eq!(one_there[0].info().unwrap().cols, 90, "{first}");

    // One session: typed here it shows there, and the other way round.
    let pane = read(cx, h, |w, _| w.shown_panes().unwrap().layout().focused().clone());
    let ids: Vec<PaneId> = two.layout.sessions().cloned().collect();
    let there = &two_there[ids.iter().position(|id| *id == pane).unwrap()];
    keys(cx, h, "h e r e");
    settle(cx, "what was typed here", |cx| {
        draw(cx, h);
        there.snapshot(None).unwrap().text.contains("here")
    });
    there.input(b"there").unwrap();
    settle(cx, "what was typed there", |cx| {
        draw(cx, h);
        read(cx, h, |w, cx| {
            let view = &w.shown_panes().unwrap().sessions[&pane].view;
            view.read(cx).pane().is_some_and(|t| t.read(cx).terminal_text().contains("herethere"))
        })
    });
}

/// Disconnected, changed there, connected again. A shell opened from here
/// runs on there but isn't in its app: it comes after the rest while it runs,
/// and not once it was closed here.
#[gpui::test]
fn the_next_connect_shows_the_shells_open_there_then(cx: &mut TestAppContext) {
    let (rig, h) = not_connected(cx, "gb");
    let (one, _one) = theirs(&rig, "one", 1);
    let (two, _two) = theirs(&rig, "two", 1);
    let set = |shells: &[&RemoteShell], tabs: &[RemoteTab]| {
        let shells: Vec<RemoteShell> = shells.iter().map(|s| (*s).clone()).collect();
        rig.far.remote.set_far_tabs(HOST, &shells, tabs, tabs.first().cloned());
    };
    set(&[&one, &two], &[shell_tab(&one), project_tab("far"), shell_tab(&two)]);
    connect(cx, h);
    assert_eq!(labels(cx, h), ["one", "devbox:far", "two"]);
    let first = shell_tabs(cx, h)[0].clone();
    live(cx, h, &first, 1);
    let mine = open_one(cx, h);
    let closed = open_one(cx, h);
    let names = rig.panes().names();
    disconnect(cx);
    update(cx, h, |w, window, cx| w.close_shell_tab(&closed, window, cx));
    assert_eq!(rig.panes().running().len(), 4, "it ends when devbox is back");

    // two was closed there, one is last now, and a5 is open.
    rig.panes().kill(&names[1]);
    set(&[&one], &[project_tab("a5"), project_tab("far"), shell_tab(&one)]);
    connect(cx, h);
    assert_eq!(labels(cx, h), ["devbox:a5", "devbox:far", "one", "bash"]);
    assert_eq!(shell_tabs(cx, h), [first.clone(), mine.clone()], "each in the tab it had");
    assert!(read(cx, h, |w, _| w.shows("devbox:a5")));
    for id in [&first, &mine] {
        update(cx, h, |w, window, cx| w.switch_to(id, window, cx));
        live(cx, h, id, 1);
    }
    settle(cx, "the closed one's end", |_| rig.panes().running().len() == 2);
    assert_eq!(rig.panes().names(), names, "none started again");

    // The machine drops theirs: it goes from here, and still runs.
    disconnect(cx);
    set(&[], &[project_tab("far")]);
    connect(cx, h);
    assert_eq!(tabs_of(cx, h), ["devbox:far", mine.as_str()]);
    assert_eq!(rig.panes().running().len(), 2, "leaving a tab out ends nothing");
}

/// Closed here while devbox is away, and still in its app: it doesn't come
/// back before its end reaches it.
#[gpui::test]
fn a_shell_of_theirs_closed_here_doesnt_come_back(cx: &mut TestAppContext) {
    let (rig, h) = not_connected(cx, "gc");
    let (one, _one) = theirs(&rig, "one", 1);
    let tabs = [project_tab("far"), shell_tab(&one)];
    rig.far.remote.set_far_tabs(HOST, std::slice::from_ref(&one), &tabs, None);
    connect(cx, h);
    let id = shell_tabs(cx, h).pop().unwrap();
    disconnect(cx);
    update(cx, h, |w, window, cx| w.close_shell_tab(&id, window, cx));
    connect(cx, h);
    assert_eq!(tabs_of(cx, h), ["devbox:far"]);
    settle(cx, "its end", |_| rig.panes().running().is_empty());
}

/// A restart: the saved shells show at once, then match, attached to the
/// sessions they were.
#[gpui::test]
fn a_restart_attaches_to_the_shells_open_there(cx: &mut TestAppContext) {
    let (rig, h) = not_connected(cx, "gd");
    let (one, _one) = theirs(&rig, "one", 1);
    let (two, _two) = theirs(&rig, "two", 1);
    let order = [shell_tab(&one), project_tab("far")];
    rig.far.remote.set_far_tabs(HOST, std::slice::from_ref(&one), &order, Some(shell_tab(&one)));
    connect(cx, h);
    let id = shell_tabs(cx, h).pop().unwrap();
    live(cx, h, &id, 1);
    split(cx, h, PaneCommand::SplitRight);
    live(cx, h, &id, 2);
    let names = rig.panes().names();
    let saved = slot(cx, h);
    assert_eq!(saved.state.far_shell_tabs[0].there.len(), 1, "which are devbox's own");
    quit(cx, h);

    let order = [project_tab("a3"), shell_tab(&two), shell_tab(&one)];
    rig.far.remote.set_far_tabs(HOST, &[one, two], &order, Some(order[2].clone()));
    let h = relaunch(cx, &rig, saved);
    assert_eq!(read(cx, h, |w, _| w.tabs.order().len()), 2, "as saved until it connects");
    settle(cx, "devbox", |cx| labels(cx, h) == ["devbox:a3", "two", "one"]);
    let back = shell_tabs(cx, h).pop().unwrap();
    assert!(read(cx, h, |w, _| w.shows(&back)));
    live(cx, h, &back, 2);
    assert_eq!(rig.panes().names(), names, "with the pane split from here, none started again");
}

/// Two windows on devbox: a shell of its app is in one of them.
#[gpui::test]
fn a_second_window_there_has_none_of_the_firsts_shells(cx: &mut TestAppContext) {
    let (rig, h) = not_connected(cx, "ge");
    let (one, _one) = theirs(&rig, "one", 1);
    let tabs = [project_tab("far"), shell_tab(&one)];
    rig.far.remote.set_far_tabs(HOST, &[one], &tabs, None);
    connect(cx, h);
    let b = open_at(cx, &rig.f, "alpha", 1, frame(1000.0, 0.0), &["alpha"]);
    connect(cx, b);
    assert_eq!(tabs_of(cx, b), [NEW_TAB]);
    assert_eq!(shell_tabs(cx, h).len(), 1);
}

/// Closing the window, or quitting with nothing to restore, ends the shells
/// opened from here and none that devbox's own app has open.
#[gpui::test]
fn a_window_that_goes_leaves_the_shells_open_there(cx: &mut TestAppContext) {
    let (rig, h) = not_connected(cx, "gf");
    cx.update(|cx| cx.on_window_closed(|cx, id| window_closed(id, cx)).detach());
    let (one, _one) = theirs(&rig, "one", 1);
    let tabs = [shell_tab(&one), project_tab("far")];
    rig.far.remote.set_far_tabs(HOST, &[one], &tabs, Some(tabs[0].clone()));
    connect(cx, h);
    let id = shell_tabs(cx, h).pop().unwrap();
    live(cx, h, &id, 1);
    let theirs = rig.panes().names();
    open_one(cx, h);
    cx.update(|cx| cx.global_mut::<Shell>().fresh = true);
    update(cx, h, |w, _, cx| w.quit_panes(cx));
    settle(cx, "the end of the one opened here", |_| rig.panes().running() == theirs);
    cx.update(|cx| cx.global_mut::<Shell>().fresh = false);

    open_at(cx, &rig.f, "alpha", 1, frame(1000.0, 0.0), &["alpha"]);
    open_one(cx, h);
    update(cx, h, |_, window, _| window.remove_window());
    settle(cx, "the end of the other", |_| rig.panes().running() == theirs);
}

/// "Remote unreachable at launch": the tab stays, on the machine screen;
/// nothing opens here in its place; Try Again brings it back.
#[gpui::test]
fn far_shell_tabs_wait_for_a_machine_that_cant_be_reached_at_launch(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "fr");
    let id = open_one(cx, h);
    let names = rig.panes().names();
    let saved = slot(cx, h);
    quit(cx, h);
    let _ = id;
    // A host nothing reaches.
    let fine = cx.update(|cx| cx.global::<crate::platform::launch::LaunchServices>().remote.clone());
    let set_remote = |cx: &mut TestAppContext, remote: Arc<dyn RemoteConnector>| {
        cx.update(|cx| {
            cx.set_global(crate::platform::launch::LaunchServices {
                remote,
                recents: shelbi_app::launch::RecentRemotes::none(),
            })
        })
    };
    set_remote(cx, Arc::new(shelbi_app::launch::FakeRemote::new()));
    rig.far.drop_link();
    let h = relaunch(cx, &rig, saved.clone());
    settle(cx, "the failure", |cx| matches!(status_of(cx, &rig.far), MachineStatus::Error(_)));
    draw(cx, h);
    let [back] = shell_tabs(cx, h).try_into().unwrap();
    assert!(read(cx, h, |w, _| w.shows(&back)));
    let screen = read(cx, h, |w, cx| w.machine_screen(cx)).expect("the machine screen");
    assert_eq!(screen.action, Some(boot_view::MachineAction::TryAgain));
    assert!(bounds_in(cx, h, "machine-screen").is_some());
    rig.nothing_here();
    // Saved as it was, for a later launch.
    let kept = slot(cx, h);
    assert_eq!(kept.state.far_shell_tabs, saved.state.far_shell_tabs);

    set_remote(cx, fine);
    rig.far.restore_link();
    click(cx, h, "machine-screen-action");
    live(cx, h, &back, 1);
    assert_eq!(rig.panes().names(), names, "attached to the shell it was");
    assert_eq!(reg(cx, |r| r.status(HOST)), MachineStatus::Connected);
}

/// Closing a tab that still waits: its saved sessions end when Shelbi has
/// the machine again.
#[gpui::test]
fn closing_a_waiting_shell_tab_ends_its_sessions_later(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "fs");
    let id = open_one(cx, h);
    let machines = machines(cx);
    cx.update(|cx| machines.update(cx, |r, cx| r.disconnect(HOST, cx)));
    cx.run_until_parked();
    update(cx, h, |w, window, cx| w.close_shell_tab(&id, window, cx));
    assert!(toast(cx, h).is_some_and(|t| t.starts_with("Can't reach devbox")));
    assert_eq!(rig.panes().running().len(), 1);
    update(cx, h, |w, window, cx| w.switch_machine(devbox(), window, cx));
    settle(cx, "the shell's end", |_| rig.panes().running().is_empty());
    assert!(shell_tabs(cx, h).is_empty());
}

#[gpui::test]
fn the_tab_context_menu_and_x_work_on_a_far_shell(cx: &mut TestAppContext) {
    let (rig, h) = setup(cx, "ft");
    let id = open_one(cx, h);
    let tab = bounds_in(cx, h, leak(format!("tab-{id}"))).unwrap();
    vcx(cx, h).simulate_mouse_move(tab.center(), None, Modifiers::none());
    draw(cx, h);
    click(cx, h, leak(format!("tab-close-{id}")));
    assert!(!cx.has_pending_prompt());
    settle(cx, "the end", |_| rig.panes().running().is_empty());
    assert_eq!(tabs_of(cx, h), [FAR]);
}
