//! Everything else follows the window's machine (`ms-machine-scope`, plan
//! `Plans/desktop-machine-switcher.md` section 6): the open-set reconcile
//! and a quit reach the sets a window keeps for the machines it's away from,
//! Close Others stays on the window's machine, a notice goes to a window on
//! its project's machine, a tab never drops into a window on another
//! machine, a torn-off tab's window is on its machine, a far project removed
//! from its host takes its tab with it, and New Window opens on the asking
//! window's machine. Catalog rows (section 9) 13, 19, 20 and 21.
//!
//! The local projects are the window tests' catalog fixture
//! ([`super::window_tests`]); the far ones are [`FarHost`]'s, reached as the
//! app reaches a real host ([`super::remote_tests::reach`]).

use std::cell::RefCell;

use gpui::{point, px, TestAppContext};
use shelbi_app::launch::machines::MachineId;
use shelbi_app::launch::remote::RemoteError;

use super::machine_tests::{away_tabs, far_key, open_far_in, reg, FAR};
use super::remote_tests::reach;
use super::window_tests::{
    bounds_in, click_in, draw, frame, move_to, open_at, over, press_and_start, read, release_at, right_click_in,
    shown, tabs_of, taken, tearoff_fixture, update, windows, Fixture,
};
use super::*;
use crate::remote_fixture::{FarHost, HOST, PROJECT, USER};

fn devbox() -> MachineId {
    MachineId::Host(HOST.into())
}

fn machine_of(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> MachineId {
    read(cx, h, |w, _| w.machine.clone())
}

/// Window `h`'s set waiting for `machine` (empty when it has none).
fn away_on(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, machine: MachineId) -> Vec<String> {
    read(cx, h, |w, _| w.away.get(&machine).map(|s| s.tabs.order().to_vec()).unwrap_or_default())
}

/// The window opened `n`th (from 0).
fn window_at(cx: &mut TestAppContext, n: usize) -> WindowHandle<ShelbiWindow> {
    cx.update(|cx| cx.global::<Shell>().windows[n].handle)
}

/// No project has a tab in two windows, counting the sets a window keeps
/// for machines it's away from.
fn assert_no_tab_twice(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let mut seen = BTreeSet::new();
        for entry in &cx.global::<Shell>().windows {
            let w = entry.handle.read(cx).unwrap();
            let parked = w.away.values().flat_map(|set| set.tabs.projects());
            for id in w.tabs.projects().into_iter().chain(parked) {
                assert!(seen.insert(id.clone()), "{id} has a tab in two windows");
            }
        }
    });
}

/// Window `a` on this Mac with `tabs`, then on devbox (the far project
/// opened there): this Mac's set waits in its away set.
fn away_on_far(cx: &mut TestAppContext, tag: &str, tabs: &[&str]) -> (Fixture, FarHost, WindowHandle<ShelbiWindow>) {
    let f = tearoff_fixture(cx, tabs);
    let far = FarHost::new(tag);
    reach(cx, &far);
    let a = open_at(cx, &f, tabs[0], 0, frame(0.0, 0.0), tabs);
    open_far_in(cx, &far, a);
    assert_eq!(machine_of(cx, a), devbox());
    (f, far, a)
}

/// Read devbox's listing again, as a reconnect or a switch does, and let
/// it land.
fn refresh(cx: &mut TestAppContext) {
    let machines = super::machine_tests::machines(cx);
    cx.update(|cx| machines.update(cx, |r, cx| r.refresh_listing(HOST, cx)));
    cx.run_until_parked();
}

// --- sync_tabs, after_quit_project: the away sets count ------------------

#[gpui::test]
fn a_project_tabbed_in_a_window_away_on_a_remote_gets_no_second_tab(cx: &mut TestAppContext) {
    let (f, _far, a) = away_on_far(cx, "ms-sync", &["alpha", "beta"]);
    assert_eq!(away_on(cx, a, MachineId::Local), ["alpha", "beta"]);
    // Another window on this Mac follows the open set (alpha and beta are
    // open), but window a holds their tabs for when it's back.
    let b = open_at(cx, &f, "gamma", 1, frame(1000.0, 0.0), &["gamma"]);
    update(cx, b, |w, _, cx| w.sync_tabs(cx));
    assert_eq!(tabs_of(cx, b), ["gamma"]);
    assert_no_tab_twice(cx);

    // Back home, window a finds them as they were, and b still has none.
    update(cx, a, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    assert_eq!(tabs_of(cx, a), ["alpha", "beta"]);
    update(cx, b, |w, _, cx| w.sync_tabs(cx));
    assert_eq!(tabs_of(cx, b), ["gamma"]);
    assert_no_tab_twice(cx);
}

#[gpui::test]
fn a_quit_project_leaves_away_sets_too(cx: &mut TestAppContext) {
    // Catalog row 20.
    let (f, _far, a) = away_on_far(cx, "ms-quit", &["alpha", "beta"]);
    let b = open_at(cx, &f, "gamma", 1, frame(1000.0, 0.0), &["gamma"]);
    // alpha quits from window b (its Close Project landing): window a, away
    // on devbox, loses its tab in this Mac's set.
    update(cx, b, |w, window, cx| {
        w.project_quit_landed(ProjectKey::local("alpha"), "Alpha".into(), Ok(()), window, cx)
    });
    assert_eq!(away_on(cx, a, MachineId::Local), ["beta"]);
    assert_eq!(tabs_of(cx, a), [FAR], "devbox's set is untouched");
    assert!(read(cx, a, |w, _| w.shows_key(&far_key())), "and still shown");
    // The saved state has it too.
    let saved = read(cx, a, |w, _| w.window_state.away.clone());
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].tabs, [ProjectKey::local("beta")]);

    // beta quits too: this Mac's set is a New tab, which coming back lands
    // on (the open set, now empty, adds nothing).
    update(cx, b, |w, window, cx| {
        w.project_quit_landed(ProjectKey::local("beta"), "Beta".into(), Ok(()), window, cx)
    });
    assert_eq!(away_on(cx, a, MachineId::Local), [NEW_TAB]);
    update(cx, a, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    assert_eq!(tabs_of(cx, a), [NEW_TAB]);
    assert!(read(cx, a, |w, _| w.on_new_tab()));
    assert_no_tab_twice(cx);
}

#[gpui::test]
fn a_far_project_quit_leaves_the_set_waiting_for_its_machine(cx: &mut TestAppContext) {
    let (_f, _far, a) = away_on_far(cx, "ms-quit-far", &["alpha"]);
    update(cx, a, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    assert_eq!(away_tabs(cx, a, HOST), [FAR]);
    // The far project quit elsewhere (another window's Close Project).
    update(cx, a, |w, window, cx| w.after_quit_project(far_key(), window, cx));
    assert_eq!(away_tabs(cx, a, HOST), [NEW_TAB]);
    assert_eq!(tabs_of(cx, a), ["alpha"]);
    // Going back finds devbox's New tab, not a first visit.
    update(cx, a, |w, window, cx| w.switch_machine(devbox(), window, cx));
    assert_eq!(tabs_of(cx, a), [NEW_TAB]);
    assert!(read(cx, a, |w, _| w.on_new_tab()));
    assert_eq!(machine_of(cx, a), devbox());
}

// --- Close Others ---------------------------------------------------------

#[gpui::test]
fn close_others_leaves_other_machines_sets(cx: &mut TestAppContext) {
    let (_f, far, a) = away_on_far(cx, "ms-others", &["alpha", "beta", "gamma"]);
    update(cx, a, |w, window, cx| w.switch_to("alpha", window, cx));
    assert_eq!(machine_of(cx, a), MachineId::Local);
    assert_eq!(away_tabs(cx, a, HOST), [FAR]);
    let quits = Rc::new(RefCell::new(Vec::<String>::new()));
    update(cx, a, |w, _, _| {
        let quits = quits.clone();
        w.quit_stub = Some(Rc::new(move |name: &str| {
            quits.borrow_mut().push(name.to_string());
            Box::pin(async { Ok(()) })
        }));
    });
    update(cx, a, |w, window, cx| w.confirm_close_other_projects("alpha".into(), window, cx));
    let (title, detail) = cx.pending_prompt().expect("it asks");
    assert_eq!(title, "Close 2 other projects?", "this Mac's two, not devbox's");
    assert!(!detail.contains(PROJECT), "{detail}");
    cx.simulate_prompt_answer("Close Projects");
    cx.run_until_parked();
    assert_eq!(*quits.borrow(), ["beta", "gamma"]);
    assert!(far.asked.lock().unwrap().quits.is_empty(), "nothing quit on devbox");
    assert_eq!(away_tabs(cx, a, HOST), [FAR], "devbox's set waits as it was");
    assert_eq!(shown(cx, a), "alpha");
    // Back on devbox, its project is there to show.
    update(cx, a, |w, window, cx| w.switch_machine(devbox(), window, cx));
    assert!(read(cx, a, |w, _| w.shows_key(&far_key())));
}

// --- notices --------------------------------------------------------------

#[gpui::test]
fn a_notice_brings_its_window_back_to_its_machine(cx: &mut TestAppContext) {
    // Catalog row 21: beta's tab waits in window a's set for this Mac while
    // a is on devbox; window b, on this Mac, has no tab for it.
    let (f, _far, a) = away_on_far(cx, "ms-notice", &["alpha", "beta"]);
    let b = open_at(cx, &f, "gamma", 1, frame(1000.0, 0.0), &["gamma"]);
    taken(cx, a);
    taken(cx, b);
    cx.update(|cx| open_notice_tag("shelbi/beta/orch", cx));
    cx.run_until_parked();
    assert_eq!(machine_of(cx, a), MachineId::Local, "a came back to this Mac");
    assert_eq!(shown(cx, a), "beta");
    assert_eq!(tabs_of(cx, a), ["alpha", "beta"]);
    assert_eq!(away_tabs(cx, a, HOST), [FAR]);
    assert!(taken(cx, a).contains(&HostCall::ShowView(View::Session("orch".into()))));
    assert_eq!(tabs_of(cx, b), ["gamma"], "the window on this Mac without the tab is left alone");
    assert_eq!(shown(cx, b), "gamma");
    assert_eq!(windows(cx).len(), 2);
    assert_no_tab_twice(cx);
}

#[gpui::test]
fn a_notice_goes_to_a_window_on_its_machine_before_moving_one(cx: &mut TestAppContext) {
    // Window a on devbox (no set for this Mac), window b on this Mac: a
    // notice for gamma goes to b, which gives it a tab; a stays on devbox.
    let (f, _far, a) = away_on_far(cx, "ms-notice-local", &["alpha"]);
    update(cx, a, |w, _, _| {
        w.away.remove(&MachineId::Local);
    });
    let b = open_at(cx, &f, "beta", 1, frame(1000.0, 0.0), &["beta"]);
    update(cx, a, |_, window, _| window.activate_window());
    cx.update(|cx| open_notice_tag("shelbi/gamma/orch", cx));
    cx.run_until_parked();
    assert_eq!(windows(cx).len(), 2);
    assert_eq!(machine_of(cx, a), devbox(), "the frontmost window, on devbox, stays there");
    assert!(read(cx, a, |w, _| w.shows_key(&far_key())));
    assert_eq!(shown(cx, b), "gamma");
    assert!(tabs_of(cx, b).contains(&"gamma".to_string()));
    assert_no_tab_twice(cx);
}

#[gpui::test]
fn a_remote_notice_goes_to_a_window_on_its_machine(cx: &mut TestAppContext) {
    let (f, far, a) = away_on_far(cx, "ms-notice-far", &["alpha"]);
    let b = open_at(cx, &f, "gamma", 1, frame(1000.0, 0.0), &["gamma"]);
    // Shown in window a: a comes up as it is.
    taken(cx, a);
    cx.update(|cx| open_notice_tag(&format!("shelbi/{FAR}/orch"), cx));
    cx.run_until_parked();
    assert!(read(cx, a, |w, _| w.shows_key(&far_key())));
    assert!(taken(cx, a).contains(&HostCall::ShowView(View::Session("orch".into()))));
    assert_eq!(machine_of(cx, b), MachineId::Local);

    // Window a goes home, its devbox set waiting: the notice takes it back.
    update(cx, a, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    cx.update(|cx| open_notice_tag(&format!("shelbi/{FAR}/orch"), cx));
    cx.run_until_parked();
    assert_eq!(machine_of(cx, a), devbox());
    assert!(read(cx, a, |w, _| w.shows_key(&far_key())));
    assert_eq!(machine_of(cx, b), MachineId::Local, "b, on this Mac, never moves");

    // No window has its tab anywhere: a new window on devbox, over the
    // registry's link (no new connection).
    update(cx, a, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    update(cx, a, |w, _, _| {
        w.away.remove(&devbox());
    });
    let connects = reg(cx, |r| r.connects(HOST));
    let opens = far.link.opens();
    cx.update(|cx| open_notice_tag(&format!("shelbi/{FAR}/orch"), cx));
    cx.run_until_parked();
    assert_eq!(windows(cx).len(), 3);
    let c = window_at(cx, 2);
    draw(cx, c);
    assert_eq!(machine_of(cx, c), devbox());
    assert!(read(cx, c, |w, _| w.shows_key(&far_key()) && w.is_remote()));
    assert!(read(cx, c, |w, _| w
        .hosts
        .get(HOST)
        .and_then(|h| h.remote.as_ref())
        .is_some_and(|r| Arc::ptr_eq(&r.link, &far.link))));
    assert_eq!(reg(cx, |r| r.connects(HOST)), connects, "no registry connect");
    assert_eq!(far.link.opens(), opens, "no new channel");
    assert_eq!((machine_of(cx, a), machine_of(cx, b)), (MachineId::Local, MachineId::Local));
    assert_no_tab_twice(cx);
}

// --- drag, Move to Window, tear-off ---------------------------------------

#[gpui::test]
fn a_tab_never_drops_into_a_window_on_another_machine(cx: &mut TestAppContext) {
    // Catalog row 19: devbox's tab dragged over a window on this Mac.
    let (f, _far, a) = away_on_far(cx, "ms-drag", &["alpha"]);
    let b = open_at(cx, &f, "gamma", 1, frame(1000.0, 0.0), &["gamma"]);
    draw(cx, a);
    let gamma = bounds_in(cx, b, "tab-gamma").unwrap();
    press_and_start(cx, a, "tab-devbox:far");
    let to = point(px(1000.0) + gamma.left() + px(10.0), gamma.center().y);
    move_to(cx, a, to);
    draw(cx, b);
    // Over b's bar (not torn off), but b opens no gap: gamma stays put.
    assert_eq!(over(cx), Some(Some(b.window_id())));
    assert!(!read(cx, b, |w, _| w.tab_reorder.hosting()), "no gap");
    assert_eq!(bounds_in(cx, b, "tab-gamma").unwrap().left(), gamma.left(), "gamma doesn't step aside");
    assert_eq!(cx.update(|cx| crate::views::tab_tearoff::session(cx).and_then(|s| s.gap)), None);

    // Dropped there: nothing moves.
    release_at(cx, a, to);
    draw(cx, a);
    draw(cx, b);
    assert_eq!(tabs_of(cx, a), [FAR]);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key())));
    assert_eq!(tabs_of(cx, b), ["gamma"]);
    assert_eq!(shown(cx, b), "gamma");
    assert!(!read(cx, b, |w, _| w.tab_reorder.hosting()));
    assert_eq!(windows(cx).len(), 2);
}

#[gpui::test]
fn the_existing_drag_between_windows_still_works_on_one_machine(cx: &mut TestAppContext) {
    // Two windows on this Mac: the gap opens and the drop lands, as before.
    let f = tearoff_fixture(cx, &["alpha", "beta", "gamma"]);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha", "beta"]);
    let b = open_at(cx, &f, "gamma", 1, frame(1000.0, 0.0), &["gamma"]);
    let gamma = bounds_in(cx, b, "tab-gamma").unwrap();
    press_and_start(cx, a, "tab-beta");
    let to = point(px(1000.0) + gamma.left() + px(10.0), gamma.center().y);
    move_to(cx, a, to);
    assert!(read(cx, b, |w, _| w.tab_reorder.hosting()));
    release_at(cx, a, to);
    draw(cx, b);
    assert_eq!(tabs_of(cx, b), ["beta", "gamma"]);
    assert_eq!(tabs_of(cx, a), ["alpha"]);
}

#[gpui::test]
fn move_to_window_lists_only_windows_on_the_tabs_machine(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha", "beta", "gamma"]);
    let far = FarHost::new("ms-move");
    reach(cx, &far);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha", "beta"]);
    // Window b on devbox, window c on this Mac.
    let b = open_at(cx, &f, "gamma", 1, frame(1000.0, 0.0), &["gamma"]);
    open_far_in(cx, &far, b);
    assert_eq!(machine_of(cx, b), devbox());
    let c = open_at(cx, &f, "gamma", 2, frame(2000.0, 0.0), &["gamma"]);
    assert_eq!(machine_of(cx, a), MachineId::Local);

    right_click_in(cx, a, "tab-beta");
    click_in(cx, a, "tab-context-move");
    assert!(bounds_in(cx, a, "tab-move-0").is_some(), "window c");
    assert!(bounds_in(cx, a, "tab-move-1").is_some(), "New Window");
    assert!(bounds_in(cx, a, "tab-move-2").is_none(), "no row for the window on devbox");
    click_in(cx, a, "tab-move-0");
    assert_eq!(tabs_of(cx, c), ["gamma", "beta"]);
    assert_eq!(tabs_of(cx, b), [FAR], "the devbox window took nothing");
    assert_eq!(tabs_of(cx, a), ["alpha"]);

    // From the devbox window, this Mac's windows aren't listed: only New
    // Window would be, and with one tab not even that.
    update(cx, b, |w, window, cx| {
        assert!(w.move_targets(window, cx).is_empty());
    });
}

#[gpui::test]
fn a_torn_off_remote_tab_reuses_the_registry_link(cx: &mut TestAppContext) {
    let (_f, far, a) = away_on_far(cx, "ms-tear", &["alpha"]);
    // A New tab beside it, so window a stays when the tab leaves.
    update(cx, a, |w, window, cx| w.open_new_tab(window, cx));
    update(cx, a, |w, window, cx| w.switch_to(FAR, window, cx));
    assert_eq!(tabs_of(cx, a), [FAR, NEW_TAB]);
    let connects = reg(cx, |r| r.connects(HOST));
    let opens = far.link.opens();
    let ssh = far.remote.connected().len();

    // Move to Window ▸ New Window, as a drop torn off a bar does without a
    // point.
    let from = a.window_id();
    cx.update(|cx| tab_tearoff_host::move_tab_to(FAR.into(), from, None, cx));
    cx.run_until_parked();
    assert_eq!(windows(cx).len(), 2);
    let b = window_at(cx, 1);
    draw(cx, b);
    assert_eq!(machine_of(cx, b), devbox(), "the new window is on the tab's machine");
    assert_eq!(tabs_of(cx, b), [FAR]);
    assert!(read(cx, b, |w, _| w.shows_key(&far_key()) && w.is_remote()));
    assert!(read(cx, b, |w, _| w
        .hosts
        .get(HOST)
        .and_then(|h| h.remote.as_ref())
        .is_some_and(|r| Arc::ptr_eq(&r.link, &far.link))));
    assert_eq!(reg(cx, |r| r.connects(HOST)), connects, "no registry connect");
    assert_eq!(far.link.opens(), opens, "no new channel");
    assert_eq!(far.remote.connected().len(), ssh, "no ssh connect");
    // It saves as a window on devbox.
    assert_eq!(read(cx, b, |w, _| w.window_state.machine.clone()), Some(HOST.to_string()));
    // Window a kept devbox's New tab, and this Mac's set.
    assert_eq!(machine_of(cx, a), devbox());
    assert_eq!(tabs_of(cx, a), [NEW_TAB]);
    assert_eq!(away_on(cx, a, MachineId::Local), ["alpha"]);
    assert_no_tab_twice(cx);
}

#[gpui::test]
fn a_tab_torn_off_with_its_host_unopened_still_takes_the_registry_link(cx: &mut TestAppContext) {
    // Window a holds the far tab but hasn't devbox open itself (the host
    // entry let go): the registry's held link goes with the tab.
    let (_f, far, a) = away_on_far(cx, "ms-tear-held", &["alpha"]);
    update(cx, a, |w, window, cx| w.open_new_tab(window, cx));
    let held = read(cx, a, |w, cx| w.host_of_tab(FAR, cx).map(|r| r.link.clone()));
    assert!(held.is_some_and(|l| Arc::ptr_eq(&l, &far.link)));
    update(cx, a, |w, _, _| {
        w.hosts.remove(HOST);
    });
    let from_registry = read(cx, a, |w, cx| w.host_of_tab(FAR, cx).map(|r| r.link.clone()));
    assert!(from_registry.is_some_and(|l| Arc::ptr_eq(&l, &far.link)), "the registry's hold");
    assert!(read(cx, a, |w, cx| w.host_of_tab("alpha", cx).is_none()), "a project here has none");
}

// --- a far project removed while its tab is open --------------------------

#[gpui::test]
fn a_removed_far_project_closes_its_tab_or_says_so(cx: &mut TestAppContext) {
    // Catalog row 13. devbox lists far and api; window a has both tabs.
    let (_f, far, a) = away_on_far(cx, "ms-gone", &["alpha"]);
    let both = [(PROJECT, "~/Workspaces/far"), ("api", "~/api")];
    far.remote.add_host(HOST, USER, &both);
    update(cx, a, |w, _, cx| {
        w.tabs.insert("devbox:api");
        w.tabs_changed(cx);
    });
    refresh(cx);
    assert_eq!(tabs_of(cx, a), [FAR, "devbox:api"], "both listed: nothing goes");

    // A listing that fails to load drops nothing.
    let down = RemoteError::Unreachable { host: HOST.into(), reason: "timed out".into() };
    far.remote.set_failing(HOST, down);
    let before = reg(cx, |r| r.listings(HOST));
    refresh(cx);
    assert_eq!(reg(cx, |r| r.listings(HOST)), before + 1, "it was read");
    assert_eq!(tabs_of(cx, a), [FAR, "devbox:api"]);
    assert_eq!(read(cx, a, |w, _| w.status.clone()), None);

    // api is gone from devbox: its tab (not selected) goes, a flash says so.
    far.remote.add_host(HOST, USER, &both[..1]);
    refresh(cx);
    assert_eq!(tabs_of(cx, a), [FAR]);
    assert_eq!(
        read(cx, a, |w, _| w.status.clone()).map(|s| s.to_string()),
        Some("api is no longer on devbox.".into())
    );
    assert!(read(cx, a, |w, _| w.shows_key(&far_key())), "the shown one stays");
    // The window's own copy of the host lists what the host does now.
    assert_eq!(
        read(cx, a, |w, _| w.remote().map(|r| r.listing.projects.len())),
        Some(1)
    );

    // The selected far project is gone too: its tab stays, showing
    // Project gone with Close Tab, its panes closed.
    far.remote.add_host(HOST, USER, &[]);
    refresh(cx);
    draw(cx, a);
    assert_eq!(tabs_of(cx, a), [FAR]);
    let screen = read(cx, a, |w, cx| w.machine_screen(cx)).expect("the machine screen");
    assert_eq!((screen.kind, screen.host.as_str()), (boot_view::MachineScreenKind::ProjectGone, HOST));
    assert_eq!(screen.title, format!("{PROJECT} was removed from {HOST}"));
    assert_eq!(screen.action, Some(boot_view::MachineAction::CloseTab));
    assert!(read(cx, a, |w, _| w.shows(FAR) && w.chat.is_none() && w.workspace.is_none()));
    assert!(bounds_in(cx, a, "machine-screen-action").is_some(), "Close Tab");
    assert!(bounds_in(cx, a, "machine-screen-local").is_some(), "Switch to This Mac");
    assert_eq!(read(cx, a, |w, _| w.window_title()), format!("{HOST} · {PROJECT}"));
    // Another refresh doesn't change it (and opens nothing).
    refresh(cx);
    assert!(read(cx, a, |w, _| w.gone_tab().is_some()));

    // Listed again: it opens again.
    far.remote.add_host(HOST, USER, &both[..1]);
    refresh(cx);
    draw(cx, a);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key()) && w.gone_tab().is_none()));

    // Gone again, and Close Tab: the tab goes and devbox's set is a New tab
    // (the window stays on devbox).
    far.remote.add_host(HOST, USER, &[]);
    refresh(cx);
    draw(cx, a);
    click_in(cx, a, "machine-screen-action");
    assert_eq!(tabs_of(cx, a), [NEW_TAB]);
    assert!(read(cx, a, |w, _| w.on_new_tab() && w.gone_tab().is_none()));
    assert_eq!(machine_of(cx, a), devbox());
    assert!(far.asked.lock().unwrap().quits.is_empty(), "nothing to quit");
}

#[gpui::test]
fn a_switch_to_a_machine_reads_its_listing_again(cx: &mut TestAppContext) {
    // The far project went while the window was on this Mac: coming back
    // reads devbox's listing, and the tab shows Project gone.
    let (_f, far, a) = away_on_far(cx, "ms-gone-switch", &["alpha"]);
    update(cx, a, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    let before = reg(cx, |r| r.listings(HOST));
    far.remote.add_host(HOST, USER, &[]);
    update(cx, a, |w, window, cx| w.switch_machine(devbox(), window, cx));
    cx.run_until_parked();
    assert_eq!(reg(cx, |r| r.listings(HOST)), before + 1);
    assert!(read(cx, a, |w, _| w.gone_tab() == Some(&far_key())));
    // A window on this Mac never reacts to devbox's listing.
    update(cx, a, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    refresh(cx);
    assert_eq!(tabs_of(cx, a), ["alpha"]);
    assert_eq!(away_tabs(cx, a, HOST), [FAR], "devbox's set is judged when the window is there");
}

// --- New Window -----------------------------------------------------------

#[gpui::test]
fn new_window_opens_on_the_same_machine(cx: &mut TestAppContext) {
    let (_f, far, a) = away_on_far(cx, "ms-new-window", &["alpha"]);
    super::new_tab_tests::launch_deps(cx);
    let connects = reg(cx, |r| r.connects(HOST));
    update(cx, a, |w, window, cx| w.perform(HostCall::NewWindow, window, cx));
    assert_eq!(windows(cx).len(), 2);
    let b = window_at(cx, 1);
    draw(cx, b);
    assert_eq!(machine_of(cx, b), devbox(), "on devbox, as the window it came from");
    assert_eq!(tabs_of(cx, b), [NEW_TAB]);
    assert!(read(cx, b, |w, _| w.on_new_tab()));
    assert!(read(cx, b, |w, _| w.away.is_empty()), "no set for this Mac yet");
    assert_eq!(read(cx, b, |w, _| w.window_state.machine.clone()), Some(HOST.to_string()));
    assert_eq!(reg(cx, |r| r.connects(HOST)), connects, "no connect");
    assert!(far.link.is_up());

    // From a window on this Mac: a window on this Mac.
    update(cx, a, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    update(cx, a, |w, window, cx| w.perform(HostCall::NewWindow, window, cx));
    assert_eq!(windows(cx).len(), 3);
    let c = window_at(cx, 2);
    assert_eq!(machine_of(cx, c), MachineId::Local);
    assert!(read(cx, c, |w, _| w.on_new_tab()));
}
