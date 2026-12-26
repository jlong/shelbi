//! A window is on one machine (`ms-window-machine`): its tabs are that
//! machine's, a pick of a project on another machine moves the window there
//! (its tabs here wait in its away set), and coming back finds them as they
//! were. No window ever shows two machines' tabs. Catalog rows
//! (`Plans/desktop-machine-switcher.md` section 9) 10, 11, 15, 16, the
//! window's half of 17 and the round trips; row 22 is a shell tab's
//! (`app_shell_tab_tests`).
//!
//! The local projects are the window tests' catalog fixture
//! ([`super::window_tests`]); the far ones are [`FarHost`]'s, reached as the
//! app reaches a real host ([`super::remote_tests::reach`]: its connector
//! decides, over its in-process link). Windows are inert.

use std::time::Duration;

use gpui::{point, px, TestAppContext};
use shelbi_app::launch::machines::{MachineId, MachineStatus};

use super::machine_tests::{away_tabs, far_key, open_far_in, reg, restored_on, status_of, tick, watch_with_clock, FAR};
use super::remote_tests::reach;
use super::window_tests::{
    draw, frame, open_at, read, shown, tabs_of, tearoff_fixture, update, vcx, windows, Fixture,
};
use super::*;
use crate::remote_fixture::{FarHost, HOST, PROJECT, USER};

fn devbox() -> MachineId {
    MachineId::Host(HOST.into())
}

/// A window on alpha (the local fixture), moved to the far project's
/// machine by opening it there.
fn on_far(cx: &mut TestAppContext, tag: &str) -> (Fixture, FarHost, WindowHandle<ShelbiWindow>) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new(tag);
    reach(cx, &far);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    open_far_in(cx, &far, a);
    (f, far, a)
}

fn machine_of(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> MachineId {
    read(cx, h, |w, _| w.machine.clone())
}

/// Every window's tabs are one machine's, the machine the window is on.
fn assert_one_machine_everywhere(cx: &mut TestAppContext) {
    cx.update(|cx| {
        for entry in &cx.global::<Shell>().windows {
            let w = entry.handle.read(cx).unwrap();
            assert!(w.tabs.is_one_machine(), "{:?}", w.tabs.order());
            assert_eq!(w.tabs.machine(), &w.machine);
            for id in w.tabs.order() {
                if let Some(m) = crate::project_tabs::machine_of(id) {
                    assert_eq!(m, w.machine, "{id} in a window on {:?}", w.machine);
                }
            }
        }
    });
}

/// Step the far relay's threads until `done` holds.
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

#[gpui::test]
fn a_remote_session_picked_on_the_new_tab_moves_the_window_to_its_machine(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("wm-plus");
    reach(cx, &far);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    update(cx, a, |w, window, cx| w.open_new_tab(window, cx));
    assert_eq!(tabs_of(cx, a), ["alpha", NEW_TAB]);

    // + → Connect to a remote session → the far project: the window moves
    // to devbox, the New tab used up by the pick.
    cx.update(|cx| {
        let weak = a.update(cx, |_, _, cx| cx.weak_entity()).unwrap();
        new_tab_chose(NewTabChoice::Remote(Box::new(RemotePick::Session(far.session()))), a.into(), weak, cx);
    });
    cx.run_until_parked();
    assert_eq!(machine_of(cx, a), devbox());
    assert_eq!(tabs_of(cx, a), [FAR], "only devbox's tabs");
    assert_eq!(away_tabs(cx, a, HOST), Vec::<String>::new());
    assert_eq!(
        read(cx, a, |w, _| w.away.get(&MachineId::Local).map(|s| s.tabs.order().to_vec())),
        Some(vec!["alpha".to_string()]),
        "this Mac's tabs wait, the New tab gone"
    );
    assert_eq!(windows(cx).len(), 1, "no new window");
    assert!(read(cx, a, |w, _| w.shows_key(&far_key()) && w.is_remote()));
    assert_eq!(read(cx, a, |w, _| w.window_title()), format!("{USER}@{HOST} · {PROJECT}"));

    // The tab no longer names its host: the window is on it.
    draw(cx, a);
    assert!(vcx(cx, a).debug_bounds("tab-host-devbox:far").is_none());
    let props = read(cx, a, |w, cx| w.tab_props(cx));
    assert_eq!(props.iter().map(|t| t.label.to_string()).collect::<Vec<_>>(), [PROJECT]);
    assert_one_machine_everywhere(cx);
}

#[gpui::test]
fn the_launch_window_opens_a_remote_project_in_a_window_on_its_machine(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("wm-launch");
    reach(cx, &far);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    // As the launch window (or a recent remote session) opens it: the only
    // window is on this Mac, so it gets a window of its own.
    cx.update(|cx| crate::views::remote_session::open_remote_session(far.session(), cx));
    cx.run_until_parked();
    assert_eq!(windows(cx).len(), 2);
    assert_eq!(tabs_of(cx, a), ["alpha"], "the window on this Mac is untouched");
    assert_eq!(machine_of(cx, a), MachineId::Local);
    let b = cx.update(|cx| cx.global::<Shell>().windows[1].handle);
    assert_eq!(machine_of(cx, b), devbox());
    assert_eq!(tabs_of(cx, b), [FAR]);

    // Opening it again goes to that window rather than a third.
    cx.update(|cx| crate::views::remote_session::open_remote_session(far.session(), cx));
    cx.run_until_parked();
    assert_eq!(windows(cx).len(), 2);
    assert_eq!(tabs_of(cx, b), [FAR]);
    assert_one_machine_everywhere(cx);
}

#[gpui::test]
fn a_local_project_opened_in_a_window_on_a_remote_brings_it_home(cx: &mut TestAppContext) {
    let (_f, _far, a) = on_far(cx, "wm-home");
    // A notice, the palette or ⌘-click on this Mac's alpha.
    update(cx, a, |w, window, cx| w.switch_to("alpha", window, cx));
    draw(cx, a);
    draw(cx, a);
    assert_eq!(machine_of(cx, a), MachineId::Local);
    assert_eq!(tabs_of(cx, a), ["alpha"]);
    assert_eq!(away_tabs(cx, a, HOST), [FAR]);
    assert!(read(cx, a, |w, _| w.shows_key(&ProjectKey::local("alpha")) && !w.is_remote()));
    assert_eq!(read(cx, a, |w, _| w.window_title()), "Alpha");
    assert_one_machine_everywhere(cx);
}

#[gpui::test]
fn switch_machine_does_no_ssh(cx: &mut TestAppContext) {
    let (_f, far, a) = on_far(cx, "wm-no-ssh");
    let connected = far.remote.connected().len();
    let opens = far.link.opens();
    let connects = reg(cx, |r| r.connects(HOST));
    for _ in 0..3 {
        update(cx, a, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
        draw(cx, a);
        update(cx, a, |w, window, cx| w.switch_machine(devbox(), window, cx));
        draw(cx, a);
    }
    cx.run_until_parked();
    assert!(read(cx, a, |w, _| w.shows_key(&far_key()) && w.is_remote()));
    assert_eq!(far.remote.connected().len(), connected, "no ssh connect");
    assert_eq!(far.link.opens(), opens, "no new channel");
    assert_eq!(reg(cx, |r| r.connects(HOST)), connects, "no registry connect");
}

#[gpui::test]
fn local_sessions_survive_a_round_trip_to_a_remote(cx: &mut TestAppContext) {
    let (f, _far, a) = on_far(cx, "wm-round");
    update(cx, a, |w, window, cx| w.switch_to("alpha", window, cx));
    // Alpha left on its workspace, its row selected.
    update(cx, a, |w, _, _| {
        w.adopt_view_state(ProjectViewState {
            view: Some("alpha-1".into()),
            selected: Some("workspace:alpha-1".into()),
            ..Default::default()
        })
    });
    draw(cx, a);
    draw(cx, a);
    let live = |f: &Fixture| f.sessions.live().iter().filter(|n| n.contains("alpha")).count();
    assert_eq!(live(&f), 1, "alpha's agent is attached: {:?}", f.sessions.live());
    let row = read(cx, a, |w, cx| w.selected(cx));

    // Away to devbox: alpha's panes close; its sessions run on (nothing ends
    // them), only the attach goes.
    update(cx, a, |w, window, cx| w.switch_machine(devbox(), window, cx));
    draw(cx, a);
    draw(cx, a);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key())));
    assert_eq!(live(&f), 0, "detached, not ended");

    // Back: alpha as it was left, its agent attached again.
    update(cx, a, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    cx.run_until_parked();
    draw(cx, a);
    draw(cx, a);
    assert_eq!(shown(cx, a), "alpha");
    read(cx, a, |w, cx| {
        assert_eq!(w.client.view(), &View::Session("alpha-1".into()));
        assert_eq!(w.selected(cx), row);
    });
    assert_eq!(live(&f), 1, "attached again: {:?}", f.sessions.live());
    assert_eq!(tabs_of(cx, a), ["alpha"]);
    assert_eq!(away_tabs(cx, a, HOST), [FAR]);
}

#[gpui::test]
fn the_selected_tab_is_kept_per_machine(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha", "beta"]);
    let far = FarHost::new("wm-selected");
    reach(cx, &far);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha", "beta"]);
    update(cx, a, |w, window, cx| w.switch_to("beta", window, cx));
    open_far_in(cx, &far, a);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key())));

    update(cx, a, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    assert_eq!(shown(cx, a), "beta", "back on the tab it was on here");
    assert_eq!(tabs_of(cx, a), ["alpha", "beta"]);
    update(cx, a, |w, window, cx| w.switch_machine(devbox(), window, cx));
    assert!(read(cx, a, |w, _| w.shows_key(&far_key())));
}

#[gpui::test]
fn a_first_visit_leaves_out_what_another_window_has_there(cx: &mut TestAppContext) {
    let (f, far, a) = on_far(cx, "wm-first");
    far.remote.set_far_open(HOST, PROJECT, true);
    let b = open_at(cx, &f, "gamma", 1, frame(1000.0, 0.0), &["gamma"]);
    update(cx, b, |w, window, cx| w.switch_machine(devbox(), window, cx));
    draw(cx, b);
    // Window a has the far project: b's first visit has nothing left, so
    // it gets a New tab on devbox, never the far tab twice.
    assert_eq!(machine_of(cx, b), devbox());
    assert_eq!(tabs_of(cx, b), [NEW_TAB]);
    assert!(read(cx, b, |w, _| w.on_new_tab()));
    assert_eq!(tabs_of(cx, a), [FAR]);
    assert_one_machine_everywhere(cx);
}

#[gpui::test]
fn a_tab_moved_to_a_window_on_another_machine_stays_put(cx: &mut TestAppContext) {
    let (f, far, a) = on_far(cx, "wm-move");
    let b = open_at(cx, &f, "gamma", 1, frame(1000.0, 0.0), &["gamma"]);
    let (from, to) = (a.window_id(), b.window_id());
    cx.update(|cx| tab_tearoff_host::move_tab_to(FAR.into(), from, Some(to), cx));
    cx.run_until_parked();
    assert_eq!(tabs_of(cx, b), ["gamma"], "a window on this Mac takes no devbox tab");
    assert_eq!(tabs_of(cx, a), [FAR]);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key()) && w.is_remote()));
    assert!(far.link.is_up());
    assert_one_machine_everywhere(cx);
}

#[gpui::test]
fn a_remote_tab_dragged_to_another_window_on_its_machine_stays_connected(cx: &mut TestAppContext) {
    let (f, far, a) = on_far(cx, "wm-drag");
    let b = open_at(cx, &f, "gamma", 1, frame(1000.0, 0.0), &["gamma"]);
    update(cx, b, |w, window, cx| w.switch_machine(devbox(), window, cx));
    draw(cx, b);
    let (from, to) = (a.window_id(), b.window_id());
    cx.update(|cx| tab_tearoff_host::move_tab_to(FAR.into(), from, Some(to), cx));
    cx.run_until_parked();
    draw(cx, b);
    assert!(tabs_of(cx, b).contains(&FAR.to_string()));
    assert!(read(cx, b, |w, _| w.shows_key(&far_key()) && w.is_remote()), "over its host's link");
    assert!(read(cx, b, |w, _| w
        .hosts
        .get(HOST)
        .and_then(|h| h.remote.as_ref())
        .is_some_and(|r| Arc::ptr_eq(&r.link, &far.link))));
    // Its last tab gone, the first window closed.
    assert_eq!(windows(cx).len(), 1);
    assert!(cx.update(|cx| a.read(cx).is_err()));
    assert!(far.link.is_up());
    assert_one_machine_everywhere(cx);
}

#[gpui::test]
fn a_local_and_a_remote_project_of_one_name_are_two_machines_tabs(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("wm-same");
    reach(cx, &far);
    // A project here named like the far one.
    let a = open_at(cx, &f, PROJECT, 0, frame(0.0, 0.0), &[PROJECT]);
    open_far_in(cx, &far, a);
    assert_eq!(tabs_of(cx, a), [FAR]);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key())));
    update(cx, a, |w, window, cx| w.switch_to(PROJECT, window, cx));
    assert!(read(cx, a, |w, _| w.shows_key(&ProjectKey::local(PROJECT)) && !w.is_remote()));
    // This Mac's tabs (its open set's too), none of them devbox's.
    assert!(tabs_of(cx, a).contains(&PROJECT.to_string()));
    assert!(!tabs_of(cx, a).contains(&FAR.to_string()));
    // Opening the far project again finds its own tab, over there.
    open_far_in(cx, &far, a);
    assert_eq!(tabs_of(cx, a), [FAR]);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key())));
}

#[gpui::test]
fn closing_the_last_remote_tab_leaves_a_new_tab_on_that_machine(cx: &mut TestAppContext) {
    let (_f, far, a) = on_far(cx, "wm-close");
    update(cx, a, |w, window, cx| w.confirm_close_project(FAR.into(), window, cx));
    cx.simulate_prompt_answer("Close Project");
    settle(cx, "the far daemon to quit the project", |_| !far.asked.lock().unwrap().quits.is_empty());
    settle(cx, "the window to move on", |cx| read(cx, a, |w, _| w.on_new_tab()));
    assert_eq!(far.asked.lock().unwrap().quits, [PROJECT], "quit on its own machine");
    assert_eq!(machine_of(cx, a), devbox(), "still on devbox");
    assert_eq!(tabs_of(cx, a), [NEW_TAB]);
    // This Mac's tabs still wait.
    update(cx, a, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    assert_eq!(tabs_of(cx, a), ["alpha"]);
}

#[gpui::test]
fn a_mixed_save_restores_as_one_machine_with_the_rest_away(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha", "beta"]);
    let far = FarHost::new("wm-mixed");
    reach(cx, &far);
    // A window saved by a build that mixed machines in one window.
    let state = WindowState {
        tabs: vec![ProjectKey::local("alpha"), far_key(), ProjectKey::local("beta")],
        ..WindowState::default()
    };
    let a = cx
        .update(|cx| open_window_on(&far_key(), None, 0, state, None, cx))
        .expect("the window opens");
    let deps = f.deps.clone();
    update(cx, a, |w, _, _| {
        w.chat_deps = Some(deps.sessions.clone());
        w.workspace_deps = Some(deps);
    });
    cx.run_until_parked();
    draw(cx, a);
    assert_eq!(machine_of(cx, a), devbox());
    assert_eq!(tabs_of(cx, a), [FAR]);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key()) && w.is_remote()));
    let saved = read(cx, a, |w, _| w.window_state.clone());
    assert_eq!(saved.machine.as_deref(), Some(HOST));
    assert_eq!(saved.tabs, [far_key()]);
    assert_eq!(saved.away.len(), 1);
    assert_eq!(saved.away[0].tabs, [ProjectKey::local("alpha"), ProjectKey::local("beta")]);

    update(cx, a, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    assert_eq!(tabs_of(cx, a), ["alpha", "beta"], "every tab kept, in order");
    assert_one_machine_everywhere(cx);
}

/// Row 15: a window on a remote at quit comes back on it.
#[gpui::test]
fn quit_and_relaunch_restores_a_window_onto_its_remote(cx: &mut TestAppContext) {
    let (f, far, a) = on_far(cx, "wm-relaunch");
    let slot = cx.update(|cx| cx.global::<Shell>().session.slots[0].clone());
    assert_eq!(slot.project, Some(far_key()));
    assert_eq!(slot.state.machine.as_deref(), Some(HOST));
    assert_eq!(slot.state.tabs, [far_key()]);
    assert_eq!(slot.state.away.len(), 1);
    assert_eq!(slot.state.away[0].tabs, [ProjectKey::local("alpha")]);

    // Quit: the window goes, and so does the app's hold on devbox.
    cx.update(|cx| a.update(cx, |_, window, _| window.remove_window()).unwrap());
    cx.run_until_parked();
    let machines = super::machine_tests::machines(cx);
    cx.update(|cx| machines.update(cx, |r, cx| r.disconnect(HOST, cx)));
    cx.run_until_parked();
    let connects = reg(cx, |r| r.connects(HOST));

    // Relaunch: the saved slot reopens onto devbox, connecting once.
    let project = slot.project.clone().unwrap();
    let b = cx
        .update(|cx| open_window_on(&project, None, 0, slot.state.clone(), None, cx))
        .expect("the window opens");
    let deps = f.deps.clone();
    update(cx, b, |w, _, _| {
        w.chat_deps = Some(deps.sessions.clone());
        w.workspace_deps = Some(deps);
    });
    cx.run_until_parked();
    draw(cx, b);
    assert_eq!(machine_of(cx, b), devbox());
    assert_eq!(tabs_of(cx, b), [FAR]);
    assert!(read(cx, b, |w, _| w.shows_key(&far_key()) && w.is_remote()));
    assert_eq!(reg(cx, |r| r.connects(HOST)), connects + 1);
    assert_eq!(status_of(cx, &far), MachineStatus::Connected);
    // This Mac's tabs wait, and come back on a switch.
    update(cx, b, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    assert_eq!(tabs_of(cx, b), ["alpha"]);
}

/// Row 16: an unreachable remote at relaunch keeps the window's tabs, says
/// why on the machine screen (Try Again, Switch to This Mac), and loses
/// nothing from the saved state.
#[gpui::test]
fn a_restored_window_on_an_unreachable_remote_keeps_its_tabs(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    // Nothing reaches the host.
    let a = restored_on(cx, &f, &far_key(), 0);
    cx.run_until_parked();
    draw(cx, a);
    assert_eq!(machine_of(cx, a), devbox());
    assert_eq!(tabs_of(cx, a), [FAR]);
    assert!(read(cx, a, |w, _| w.on_pending_tab() && w.shows(FAR)));
    let screen = read(cx, a, |w, cx| w.machine_screen(cx));
    let screen = screen.expect("the machine screen");
    assert_eq!((screen.kind, screen.host.as_str()), (boot_view::MachineScreenKind::Unreachable, HOST));
    assert_eq!(screen.action, Some(boot_view::MachineAction::TryAgain));
    let mut v = vcx(cx, a);
    assert!(v.debug_bounds("machine-screen").is_some());
    assert!(v.debug_bounds("machine-screen-action").is_some(), "Try Again");
    assert!(v.debug_bounds("machine-screen-local").is_some(), "Switch to This Mac");
    // Saved as it was: a later launch tries again.
    let slot = cx.update(|cx| cx.global::<Shell>().session.slots[0].clone());
    assert_eq!(slot.project, Some(far_key()));
    assert_eq!(slot.state.tabs, [far_key()]);
    assert_eq!(slot.state.away[0].tabs, [ProjectKey::local("alpha")]);

    // Switch to This Mac: alpha, and the devbox tab still waits.
    let at = vcx(cx, a).debug_bounds("machine-screen-local").unwrap().center();
    vcx(cx, a).simulate_click(at, gpui::Modifiers::none());
    cx.run_until_parked();
    draw(cx, a);
    assert_eq!(machine_of(cx, a), MachineId::Local);
    assert_eq!(shown(cx, a), "alpha");
    assert_eq!(away_tabs(cx, a, HOST), [FAR]);

    // The host answers now: back on devbox, the tab opens.
    let far = FarHost::new("wm-unreachable");
    reach(cx, &far);
    update(cx, a, |w, window, cx| w.switch_machine(devbox(), window, cx));
    cx.run_until_parked();
    assert!(read(cx, a, |w, _| w.shows_key(&far_key()) && w.is_remote()));
}

/// Row 10: the link drops just as the window switches to its machine: the
/// window lands on the tab, the machine reads Reconnecting (not an error),
/// and comes back when the host answers.
#[gpui::test]
fn a_link_lost_during_a_switch_lands_reconnecting(cx: &mut TestAppContext) {
    let (_f, far, a) = on_far(cx, "wm-lost");
    let clock = watch_with_clock(cx);
    update(cx, a, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    draw(cx, a);

    far.drop_link();
    update(cx, a, |w, window, cx| w.switch_machine(devbox(), window, cx));
    tick(cx, &clock, 1);
    draw(cx, a);
    assert_eq!(machine_of(cx, a), devbox());
    assert_eq!(tabs_of(cx, a), [FAR]);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key()) && w.is_remote()), "on its tab, the link held");
    assert_eq!(status_of(cx, &far), MachineStatus::Reconnecting);

    far.restore_link();
    tick(cx, &clock, 11);
    assert_eq!(status_of(cx, &far), MachineStatus::Connected);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key()) && w.is_remote()));
}

/// Row 11: the user leaves a remote that is still connecting: the connect
/// lands in the background and never pulls the window back; going back
/// later uses it, with no second connect.
#[gpui::test]
fn a_switch_away_while_connecting_is_not_undone_by_the_connect(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("wm-away");
    reach(cx, &far);
    let a = restored_on(cx, &f, &far_key(), 0);
    assert_eq!(status_of(cx, &far), MachineStatus::Connecting);
    assert_eq!(machine_of(cx, a), devbox());
    cx.update(|cx| a.update(cx, |w, window, cx| w.switch_machine(MachineId::Local, window, cx)).unwrap());
    cx.run_until_parked();
    draw(cx, a);

    assert_eq!(status_of(cx, &far), MachineStatus::Connected);
    assert_eq!(machine_of(cx, a), MachineId::Local, "the window stayed where the user went");
    assert_eq!(shown(cx, a), "alpha");
    assert_eq!(away_tabs(cx, a, HOST), [FAR]);

    let connects = reg(cx, |r| r.connects(HOST));
    update(cx, a, |w, window, cx| w.switch_machine(devbox(), window, cx));
    cx.run_until_parked();
    assert!(read(cx, a, |w, _| w.shows_key(&far_key()) && w.is_remote()));
    assert_eq!(reg(cx, |r| r.connects(HOST)), connects, "the held link, no second connect");
}

/// A remote the window switches to with no tab there and no listing yet:
/// its machine screen says Connecting, and the first-visit set lands once
/// the registry has the host.
#[gpui::test]
fn a_remote_with_no_listing_yet_shows_its_machine_screen_until_it_lands(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("wm-listing");
    reach(cx, &far);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    update(cx, a, |w, window, cx| w.switch_machine(devbox(), window, cx));
    draw(cx, a);
    assert_eq!(machine_of(cx, a), devbox());
    assert!(tabs_of(cx, a).is_empty());
    assert!(read(cx, a, |w, _| w.awaiting_machine()));
    assert!(vcx(cx, a).debug_bounds("machine-screen").is_some());
    // Nothing asked yet, but the screen can connect it (`ms-qa`: a window
    // on a machine is never left with only the way home).
    assert!(vcx(cx, a).debug_bounds("machine-screen-action").is_some(), "Try Again connects it");
    assert_eq!(read(cx, a, |w, _| w.window_state.tabs.clone()), Vec::<ProjectKey>::new());

    // The host is held now (another window connected it): the set lands.
    let remote = RemoteWindow::new(far.session(), far.listing(), far.link.clone(), far.remote.clone());
    let machines = super::machine_tests::machines(cx);
    cx.update(|cx| machines.update(cx, |r, cx| r.adopt(&remote, cx)));
    cx.run_until_parked();
    draw(cx, a);
    assert_eq!(tabs_of(cx, a), [FAR]);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key()) && w.is_remote()));

    // Switch to This Mac from the machine screen works too.
    update(cx, a, |w, window, cx| w.switch_home(window, cx));
    assert_eq!(shown(cx, a), "alpha");
}

/// What a landed reject marked sent: the link's project, the project and
/// task it named, and the reason.
type Marked = Arc<std::sync::Mutex<Vec<(ProjectKey, String, String, String)>>>;

/// A reject made on one machine's tab that lands after the window moved to
/// another marks its comments sent where it was made: over the far
/// project's link, in the far project (`tab-change-stale-project-state`).
#[gpui::test]
fn a_reject_landing_after_a_machine_change_marks_its_comments_sent_over_its_own_link(cx: &mut TestAppContext) {
    let (_f, _far, a) = on_far(cx, "wm-reject");
    let marked: Marked = Arc::default();
    let seen = marked.clone();
    let (_, _, ops) = crate::views::review::tests::fake_deps();
    update(cx, a, |w, _, _| {
        w.review_ops = Some(ops);
        w.review_mutation = Some(Arc::new(|_| Ok(())));
        w.mark_sent = Some(Arc::new(move |link, project, task, reason| {
            seen.lock().unwrap().push((link.key().clone(), project.into(), task.into(), reason.into()))
        }));
    });
    let reason = "flaky\n\n[thread 1] src/lib.rs:3: this leaks";
    update(cx, a, |w, window, cx| {
        w.perform(HostCall::RejectReview("t-1".into(), reason.into()), window, cx);
        w.switch_to("alpha", window, cx);
    });
    assert!(read(cx, a, |w, _| w.shows_key(&ProjectKey::local("alpha"))));
    assert_eq!(
        *marked.lock().unwrap(),
        [(far_key(), PROJECT.to_string(), "t-1".to_string(), reason.to_string())],
        "the far project's comments, over its own link"
    );

    marked.lock().unwrap().clear();
    update(cx, a, |w, window, cx| w.perform(HostCall::RejectReview("t-2".into(), reason.into()), window, cx));
    assert_eq!(
        *marked.lock().unwrap(),
        [(ProjectKey::local("alpha"), "alpha".to_string(), "t-2".to_string(), reason.to_string())]
    );
}

/// A Changelog image's menu belongs to the tab it opened on: a machine
/// change closes it, so Download Image… can't act on the old project's.
#[gpui::test]
fn a_machine_change_closes_the_image_menu(cx: &mut TestAppContext) {
    let (_f, _far, a) = on_far(cx, "wm-image-menu");
    let source = shelbi_app::changelog::ImageSource::File("/nonexistent/far-shot.png".into());
    update(cx, a, |w, _, cx| w.show_image_menu(source.clone(), point(px(300.0), px(240.0)), cx));
    draw(cx, a);
    assert!(vcx(cx, a).debug_bounds(crate::views::image_menu::MENU).is_some(), "open on the far tab");

    update(cx, a, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    draw(cx, a);
    draw(cx, a);
    assert!(read(cx, a, |w, _| w.image_menu.is_none()), "closed with the far tab");
    assert!(vcx(cx, a).debug_bounds(crate::views::image_menu::MENU).is_none());
}
