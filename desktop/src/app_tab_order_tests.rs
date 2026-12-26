//! The order of a window's tabs on another machine (`remote-tab-order`): the
//! user's own arrangement of them, else the order that machine's own app has
//! them in, worked out as the window arrives and never while it is there. The
//! rules themselves are `crate::tab_order`'s and `crate::machine_tabs`'
//! tests; how a machine reads its own order is
//! `shelbi_app::launch::desktop_windows`'.

use gpui::{point, px, TestAppContext};
use shelbi_app::launch::machines::MachineStatus;

use super::machine_tests::{away_tabs, far_key, machines, reg, status_of, tick, watch_with_clock, FAR};
use super::remote_tests::reach;
use super::window_tests::{
    bounds_in, draw, frame, move_to, open_at, press_and_start, read, release_at, tabs_of, tearoff_fixture, update, vcx,
    windows, Fixture,
};
use super::*;
use crate::project_tabs::shell_tab_id;
use crate::remote_fixture::{FarHost, HOST, PROJECT, USER};

type Win = WindowHandle<ShelbiWindow>;

/// devbox's projects, as it lists them.
const LISTED: [&str; 4] = [PROJECT, "docs", "ops", "web"];

fn devbox() -> MachineId {
    MachineId::Host(HOST.into())
}

/// devbox with [`LISTED`] open there, not connected yet, and a window on
/// alpha here.
fn setup(cx: &mut TestAppContext, tag: &str) -> (Fixture, FarHost, Win) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new(tag);
    far.remote.add_host(HOST, USER, &LISTED.map(|name| (name, "~/Workspaces/far")));
    for name in LISTED {
        far.remote.set_far_open(HOST, name, true);
    }
    reach(cx, &far);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    (f, far, a)
}

/// devbox's tabs for `names`.
fn far(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| format!("{HOST}:{n}")).collect()
}

/// devbox picked in window `h`'s machine switcher.
fn connect(cx: &mut TestAppContext, h: Win) {
    update(cx, h, |w, window, cx| w.pick_from_switcher(devbox(), window, cx));
    draw(cx, h);
}

/// Disconnect devbox: every window there goes home.
fn disconnect(cx: &mut TestAppContext) {
    let machines = machines(cx);
    cx.update(|cx| machines.update(cx, |r, cx| r.disconnect(HOST, cx)));
    cx.run_until_parked();
}

/// Drag `tab` onto the left half of `before`'s, in window `h`.
fn drag_before(cx: &mut TestAppContext, h: Win, tab: &'static str, before: &'static str) {
    press_and_start(cx, h, tab);
    let over = bounds_in(cx, h, before).unwrap();
    let to = point(over.left() + px(4.0), over.center().y);
    move_to(cx, h, to);
    release_at(cx, h, to);
    draw(cx, h);
}

/// The window `slot` restores at launch, connecting devbox.
fn restore(cx: &mut TestAppContext, f: &Fixture, slot: usize, state: WindowState) -> Win {
    let handle = cx
        .update(|cx| open_window_on(&far_key(), None, slot, state, None, cx))
        .expect("the window opens");
    let deps = f.deps.clone();
    update(cx, handle, |w, _, _| {
        w.chat_deps = Some(deps.sessions.clone());
        w.workspace_deps = Some(deps);
    });
    draw(cx, handle);
    handle
}

/// A window's state left on devbox with `tabs`, as any build saves it.
fn saved(tabs: &[&str]) -> WindowState {
    WindowState {
        tabs: tabs.iter().map(|n| ProjectKey::remote(HOST, *n)).collect(),
        machine: Some(HOST.into()),
        ..WindowState::default()
    }
}

#[gpui::test]
fn a_first_connect_shows_the_machines_own_order(cx: &mut TestAppContext) {
    let (_f, host, a) = setup(cx, "to-first");
    host.remote.set_far_tab_order(HOST, &["web", PROJECT, "shut", "ops"]);
    connect(cx, a);
    // docs, open with no tab there, is last.
    assert_eq!(tabs_of(cx, a), far(&["web", PROJECT, "ops", "docs"]));
    assert!(read(cx, a, |w, _| w.shows("devbox:web")), "the first is selected");
}

#[gpui::test]
fn a_shelbi_that_sends_no_order_connects_as_before(cx: &mut TestAppContext) {
    let (f, _host, a) = setup(cx, "to-none");
    connect(cx, a);
    assert_eq!(tabs_of(cx, a), far(&LISTED), "as listed");
    // A set saved here keeps its order too.
    disconnect(cx);
    let b = restore(cx, &f, 1, saved(&["web", PROJECT]));
    assert_eq!(tabs_of(cx, b), far(&["web", PROJECT]));
}

#[gpui::test]
fn the_new_tab_and_a_new_window_order_them_the_same(cx: &mut TestAppContext) {
    let (_f, host, a) = setup(cx, "to-ways");
    host.remote.set_far_tab_order(HOST, &["web", "ops", "docs", PROJECT]);
    // The New tab's machine row.
    update(cx, a, |w, window, cx| w.open_new_tab(window, cx));
    update(cx, a, |w, window, cx| w.pick_machine(devbox(), window, cx));
    assert_eq!(tabs_of(cx, a), far(&["web", "ops", "docs", PROJECT]));
    update(cx, a, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    cx.update(|cx| a.update(cx, |w, _, _| w.away.clear()).unwrap());

    // A recent session, on one project: that one selected, in its place.
    cx.update(|cx| crate::views::remote_session::open_remote_session_in(host.session(), Some(a.into()), cx));
    cx.run_until_parked();
    assert_eq!(tabs_of(cx, a), far(&["web", "ops", "docs", PROJECT]));
    assert!(read(cx, a, |w, _| w.shows(FAR)));
}

/// The Connect dialog over window `h`: devbox typed, and one Return.
fn connect_by_dialog(cx: &mut TestAppContext, h: Win) {
    update(cx, h, |w, window, cx| w.open_connect(window, cx));
    let dialog = read(cx, h, |w, _| w.connect_dialog()).expect("the dialog is open");
    update(cx, h, |_, window, cx| dialog.update(cx, |d, cx| d.type_host(HOST, window, cx)));
    vcx(cx, h).simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(read(cx, h, |w, _| w.connect_dialog().is_none()), "connected, so closed");
    draw(cx, h);
}

#[gpui::test]
fn the_connect_dialog_opens_every_project_on_the_one_selected_there(cx: &mut TestAppContext) {
    let (f, host, a) = setup(cx, "to-dialog");
    host.remote.set_far_tab_order(HOST, &["web", "ops", "docs", PROJECT]);
    host.remote.set_far_selected(HOST, "docs");
    connect_by_dialog(cx, a);
    assert_eq!(tabs_of(cx, a), far(&["web", "ops", "docs", PROJECT]));
    assert!(read(cx, a, |w, _| w.shows("devbox:docs")));
    assert_eq!(reg(cx, |r| r.connects(HOST)), 1, "the window connected nothing more");
    assert_eq!(windows(cx).len(), 1);

    // From a window here, while that one is there: it comes up.
    update(cx, a, |w, window, cx| w.switch_to("devbox:web", window, cx));
    let b = open_at(cx, &f, "gamma", 1, frame(1000.0, 0.0), &["gamma"]);
    connect_by_dialog(cx, b);
    assert!(read(cx, a, |w, _| w.shows("devbox:docs")));
    assert_eq!(tabs_of(cx, b), ["gamma"]);
}

/// The launch window's: there's no window to move, so one opens there.
#[gpui::test]
fn a_window_of_its_own_has_every_project_too(cx: &mut TestAppContext) {
    use crate::views::remote_session::{open_pick, Decided, RemotePick};
    use shelbi_app::launch::RemoteConnector;
    let (_f, host, a) = setup(cx, "to-alone");
    host.remote.set_far_tab_order(HOST, &["web", PROJECT, "ops", "docs"]);
    let decided = Decided::Native { listing: host.remote.listing(HOST).unwrap(), link: host.link.clone() };
    cx.update(|cx| open_pick(RemotePick::Connected { session: host.session(), decided }, cx));
    cx.run_until_parked();
    assert_eq!(windows(cx).len(), 2);
    let b = cx.update(|cx| cx.global::<Shell>().windows[1].handle);
    assert_eq!(tabs_of(cx, b), far(&["web", PROJECT, "ops", "docs"]));
    assert!(read(cx, b, |w, _| w.shows(FAR)));
    assert_eq!(tabs_of(cx, a), ["alpha"]);
}

/// A drag's order outlives the disconnect, the window and the app.
#[gpui::test]
fn a_dragged_order_comes_back(cx: &mut TestAppContext) {
    let (f, host, a) = setup(cx, "to-drag");
    host.remote.set_far_tab_order(HOST, &["docs", PROJECT, "ops", "web"]);
    connect(cx, a);
    drag_before(cx, a, "tab-devbox:web", "tab-devbox:docs");
    let mine = far(&["web", "docs", PROJECT, "ops"]);
    assert_eq!(tabs_of(cx, a), mine);

    // Connected again, whatever the machine's own order is by now.
    disconnect(cx);
    assert_eq!(read(cx, a, |w, _| w.machine().clone()), MachineId::Local);
    host.remote.set_far_tab_order(HOST, &["ops", "web", PROJECT, "docs"]);
    connect(cx, a);
    assert_eq!(tabs_of(cx, a), mine);

    // In a new window, after that one closed. docs is closed there now, and
    // new is new.
    host.remote.add_host(HOST, USER, &[PROJECT, "docs", "new", "ops", "web"].map(|n| (n, "~/far")));
    host.remote.set_far_open(HOST, "docs", false);
    host.remote.set_far_open(HOST, "new", true);
    let b = open_at(cx, &f, "gamma", 1, frame(1000.0, 0.0), &["gamma"]);
    cx.update(|cx| a.update(cx, |_, window, _| window.remove_window()).unwrap());
    cx.run_until_parked();
    disconnect(cx);
    connect(cx, b);
    assert_eq!(tabs_of(cx, b), far(&["web", PROJECT, "ops", "new"]));

    // After a quit: only what's on disk is left. docs, open again, is back in
    // its place.
    cx.update(|cx| b.update(cx, |_, window, _| window.remove_window()).unwrap());
    cx.run_until_parked();
    disconnect(cx);
    cx.update(|cx| {
        cx.global::<Shell>().arrangements.save().unwrap();
        cx.global_mut::<Shell>().arrangements = Arrangements::load();
    });
    host.remote.set_far_open(HOST, "docs", true);
    let c = open_at(cx, &f, "gamma", 0, frame(0.0, 0.0), &["gamma"]);
    connect(cx, c);
    assert_eq!(tabs_of(cx, c), far(&["web", "docs", PROJECT, "ops", "new"]));
    // And a window restored there with the order it was saved in.
    disconnect(cx);
    let d = restore(cx, &f, 2, saved(&["ops", PROJECT, "web"]));
    assert_eq!(tabs_of(cx, d), far(&["web", PROJECT, "ops"]));
}

/// The app writes the arrangement as it's made.
#[gpui::test]
fn a_drag_is_saved(cx: &mut TestAppContext) {
    let (_f, host, a) = setup(cx, "to-saved");
    connect(cx, a);
    cx.update(|cx| cx.global_mut::<Shell>().persist = true);
    let file = host.home().join(crate::tab_order::ARRANGEMENTS_FILE_NAME);
    assert!(!file.exists());
    drag_before(cx, a, "tab-devbox:web", "tab-devbox:far");
    cx.run_until_parked();
    assert_eq!(Arrangements::load_from(&file).of(HOST), ["web", PROJECT, "docs", "ops"]);
}

/// Tabs saved before the order was sent, restored at launch or waiting away.
#[gpui::test]
fn an_order_saved_before_takes_the_machines_on_the_next_connect(cx: &mut TestAppContext) {
    let (f, host, a) = setup(cx, "to-old");
    host.remote.set_far_tab_order(HOST, &["web", "ops", "docs", PROJECT]);
    let shell = shell_tab_id(900);
    // Left on far, a shell second among its tabs.
    let b = cx
        .update(|cx| open_window_on(&far_key(), None, 1, saved(&["docs", PROJECT, "ops"]), None, cx))
        .unwrap();
    cx.update(|cx| {
        b.update(cx, |w, _, _| {
            assert_eq!(w.tabs.order(), far(&["docs", PROJECT, "ops"]), "as saved until it connects");
            w.chat_deps = Some(f.deps.sessions.clone());
            w.workspace_deps = Some(f.deps.clone());
            w.tabs.insert_shell_at(&shell, 1);
        })
        .unwrap()
    });
    cx.run_until_parked();
    let mut want = far(&["ops", "docs", PROJECT]);
    want.insert(1, shell.clone());
    assert_eq!(tabs_of(cx, b), want, "the shell still second, no tab added or dropped");
    assert!(read(cx, b, |w, _| w.shows(FAR)), "the selected tab stays selected");
    assert!(bounds_in(cx, b, "tab-sliding-pill").is_none(), "its pill with it, not sliding after");
    assert_eq!(
        read(cx, b, |w, _| w.window_state.tabs.clone()),
        ["ops", "docs", PROJECT].map(|n| ProjectKey::remote(HOST, n)),
        "and is saved so"
    );

    // One waiting in a window that is elsewhere.
    update(cx, a, |w, _, _| {
        let tabs = ProjectTabs::on(devbox(), far(&["docs", "web"]));
        machine_tabs::park(&mut w.away, MachineTabs::new(tabs, Some("devbox:docs".into())));
    });
    connect(cx, a);
    assert_eq!(tabs_of(cx, a), far(&["web", "docs"]));
    assert!(read(cx, a, |w, _| w.shows("devbox:docs")));
}

#[gpui::test]
fn no_tab_moves_while_the_window_is_there(cx: &mut TestAppContext) {
    let (_f, host, a) = setup(cx, "to-still");
    host.remote.set_far_tab_order(HOST, &["docs", PROJECT, "ops", "web"]);
    let clock = watch_with_clock(cx);
    connect(cx, a);
    let there = tabs_of(cx, a);
    assert_eq!(there, far(&["docs", PROJECT, "ops", "web"]));

    // Rearranged on devbox, and its listing read again.
    host.remote.set_far_tab_order(HOST, &["web", "ops", PROJECT, "docs"]);
    let machines = machines(cx);
    cx.update(|cx| machines.update(cx, |r, cx| r.refresh_listing(HOST, cx)));
    cx.run_until_parked();
    assert_eq!(
        reg(cx, |r| r.remote(HOST).unwrap().listing.tab_order.clone().unwrap()),
        ["web", "ops", PROJECT, "docs"]
    );
    assert_eq!(tabs_of(cx, a), there);

    // The link lost and back.
    host.drop_link();
    tick(cx, &clock, 1);
    assert_eq!(status_of(cx, &host), MachineStatus::Reconnecting);
    host.restore_link();
    tick(cx, &clock, 11);
    assert_eq!(status_of(cx, &host), MachineStatus::Connected);
    assert_eq!(tabs_of(cx, a), there);

    // Away and back: that's an arrival.
    update(cx, a, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    assert_eq!(away_tabs(cx, a, HOST), there);
    update(cx, a, |w, window, cx| w.switch_machine(devbox(), window, cx));
    assert_eq!(tabs_of(cx, a), far(&["web", "ops", PROJECT, "docs"]));
}

#[gpui::test]
fn two_windows_share_one_arrangement_and_no_tab(cx: &mut TestAppContext) {
    let (f, host, a) = setup(cx, "to-two");
    host.remote.set_far_tab_order(HOST, &["docs", PROJECT, "ops", "web"]);
    connect(cx, a);
    let b = open_at(cx, &f, "gamma", 1, frame(1000.0, 0.0), &["gamma"]);
    connect(cx, b);
    assert_eq!(tabs_of(cx, b), [NEW_TAB], "every tab is in the first window");
    for id in ["devbox:web", "devbox:ops"] {
        let (from, to) = (a.window_id(), b.window_id());
        cx.update(|cx| tab_tearoff_host::move_tab_to(id.into(), from, Some(to), cx));
        cx.run_until_parked();
    }
    assert_eq!(tabs_of(cx, a), far(&["docs", PROJECT]));
    let bs = |cx: &mut TestAppContext| read(cx, b, |w, _| w.tabs.projects());
    assert_eq!(bs(cx), far(&["web", "ops"]), "not dragged: no arrangement");
    assert!(cx.update(|cx| arrangement_of(HOST, cx).is_empty()));

    drag_before(cx, a, "tab-devbox:far", "tab-devbox:docs");
    assert_eq!(tabs_of(cx, a), far(&[PROJECT, "docs"]));
    assert_eq!(bs(cx), far(&["web", "ops"]), "the other window's stay put");
    // Theirs keep the machine's order after it.
    assert_eq!(cx.update(|cx| arrangement_of(HOST, cx).to_vec()), [PROJECT, "docs", "ops", "web"]);

    // A tab dropped in another window's bar is arranged there too.
    let ops = bounds_in(cx, b, "tab-devbox:ops").unwrap();
    press_and_start(cx, a, "tab-devbox:docs");
    let to = point(px(1000.0) + ops.left() + px(4.0), ops.center().y);
    move_to(cx, a, to);
    release_at(cx, a, to);
    draw(cx, b);
    assert_eq!(bs(cx), far(&["web", "docs", "ops"]));
    assert_eq!(cx.update(|cx| arrangement_of(HOST, cx).to_vec()), [PROJECT, "web", "docs", "ops"]);
    assert_eq!(windows(cx).len(), 2);
}

/// This Mac's tabs are the window's own, dragged or not.
#[gpui::test]
fn this_macs_tabs_are_not_arranged(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha", "beta"]);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha", "beta"]);
    drag_before(cx, a, "tab-beta", "tab-alpha");
    assert_eq!(tabs_of(cx, a), ["beta", "alpha"]);
    assert_eq!(cx.update(|cx| cx.global::<Shell>().arrangements.clone()), Arrangements::default());
}
