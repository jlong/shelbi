//! A window's tabs on another machine (`remote-opens-what-is-open`): what is
//! open there, in that machine's order, each time it is connected and at no
//! other time. The shells among them, over real sessions, are
//! `app_far_shell_tests`'; what a listing says is open is
//! `crate::machine_tabs`'; how a machine reads its own is
//! `shelbi_app::launch::desktop_windows`'.

use gpui::{point, px, TestAppContext};
use shelbi_app::launch::machines::MachineStatus;
use shelbi_app::launch::RemoteTab;

use super::machine_tests::{away_tabs, far_key, machines, reg, status_of, tick, watch_with_clock, FAR};
use super::remote_tests::reach;
use super::window_tests::{
    bounds_in, draw, frame, move_to, open_at, press_and_start, read, release_at, tabs_of, tearoff_fixture, update, vcx,
    windows, Fixture,
};
use super::*;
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

/// devbox's own app has tabs for `names` (each open there), in order, with
/// `selected` selected.
fn open_there(far: &FarHost, names: &[&str], selected: &str) {
    let tab = |name: &str| RemoteTab::Project(name.into());
    let tabs: Vec<_> = names.iter().map(|n| tab(n)).collect();
    far.remote.set_far_tabs(HOST, &[], &tabs, Some(tab(selected)));
}

#[gpui::test]
fn a_connect_shows_the_projects_open_there_in_its_order(cx: &mut TestAppContext) {
    let (_f, host, a) = setup(cx, "to-first");
    open_there(&host, &["web", PROJECT, "ops"], PROJECT);
    connect(cx, a);
    assert_eq!(tabs_of(cx, a), far(&["web", PROJECT, "ops"]), "docs isn't open there");
    assert!(read(cx, a, |w, _| w.shows(FAR)), "the one selected there is selected");
    assert!(bounds_in(cx, a, "tab-sliding-pill").is_none(), "its pill with it, not sliding after");
}

#[gpui::test]
fn a_machine_with_nothing_open_shows_the_new_tab(cx: &mut TestAppContext) {
    let (f, host, a) = setup(cx, "to-shut");
    host.remote.set_far_tabs(HOST, &[], &[], None);
    connect(cx, a);
    assert_eq!(tabs_of(cx, a), [NEW_TAB]);
    assert!(read(cx, a, |w, _| w.on_new_tab() && w.machine() == &devbox()));

    // Tabs saved from when there was more open there.
    disconnect(cx);
    let b = restore(cx, &f, 1, saved(&["web", PROJECT]));
    assert_eq!(tabs_of(cx, b), [NEW_TAB]);
}

/// An older Shelbi: the projects it says are open, in its order if it gives
/// one, and never one that isn't.
#[gpui::test]
fn an_older_shelbi_there_shows_its_open_projects(cx: &mut TestAppContext) {
    let (_f, host, a) = setup(cx, "to-none");
    connect(cx, a);
    assert_eq!(tabs_of(cx, a), far(&LISTED), "no order: as listed");
    disconnect(cx);
    host.remote.set_far_tab_order(HOST, &["web", PROJECT, "shut", "ops"]);
    host.remote.set_far_selected(HOST, "ops");
    connect(cx, a);
    assert_eq!(tabs_of(cx, a), far(&["web", PROJECT, "ops", "docs"]), "open with no tab there: last");
    assert!(read(cx, a, |w, _| w.shows("devbox:ops")));
    disconnect(cx);
    for name in LISTED {
        host.remote.set_far_open(HOST, name, false);
    }
    connect(cx, a);
    assert_eq!(tabs_of(cx, a), [NEW_TAB]);
}

/// Disconnected, changed there, connected again: what is open there now. A
/// drag here is the window's until then.
#[gpui::test]
fn each_connect_shows_what_is_open_there_now(cx: &mut TestAppContext) {
    let (_f, host, a) = setup(cx, "to-again");
    open_there(&host, &["docs", PROJECT, "web"], "docs");
    connect(cx, a);
    drag_before(cx, a, "tab-devbox:web", "tab-devbox:docs");
    assert_eq!(tabs_of(cx, a), far(&["web", "docs", PROJECT]));
    // Away and back while it stays connected: as it was left.
    open_there(&host, &["ops", "web", PROJECT], "ops");
    update(cx, a, |w, window, cx| w.switch_to(FAR, window, cx));
    update(cx, a, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    connect(cx, a);
    assert_eq!(tabs_of(cx, a), far(&["web", "docs", PROJECT]));
    assert!(read(cx, a, |w, _| w.shows(FAR)));

    disconnect(cx);
    assert_eq!(read(cx, a, |w, _| w.machine().clone()), MachineId::Local);
    connect(cx, a);
    assert_eq!(tabs_of(cx, a), far(&["ops", "web", PROJECT]));
    assert!(read(cx, a, |w, _| w.shows("devbox:ops")));
}

/// The saved tabs show at once, and are what is open there once it connects.
#[gpui::test]
fn a_restart_on_a_machine_ends_with_what_is_open_there(cx: &mut TestAppContext) {
    let (f, host, a) = setup(cx, "to-old");
    open_there(&host, &["web", "ops", PROJECT], "ops");
    let b = cx
        .update(|cx| open_window_on(&far_key(), None, 1, saved(&["docs", PROJECT, "ops"]), None, cx))
        .unwrap();
    cx.update(|cx| {
        b.update(cx, |w, _, _| {
            assert_eq!(w.tabs.order(), far(&["docs", PROJECT, "ops"]), "as saved until it connects");
            w.chat_deps = Some(f.deps.sessions.clone());
            w.workspace_deps = Some(f.deps.clone());
        })
        .unwrap()
    });
    cx.run_until_parked();
    assert_eq!(tabs_of(cx, b), far(&["web", "ops", PROJECT]));
    assert!(read(cx, b, |w, _| w.shows("devbox:ops")), "the one selected there");
    assert_eq!(
        read(cx, b, |w, _| w.window_state.tabs.clone()),
        ["web", "ops", PROJECT].map(|n| ProjectKey::remote(HOST, n)),
        "and is saved so"
    );

    // One waiting in a window that is elsewhere, from an earlier run.
    cx.update(|cx| b.update(cx, |_, window, _| window.remove_window()).unwrap());
    cx.run_until_parked();
    update(cx, a, |w, _, _| {
        let tabs = ProjectTabs::on(devbox(), far(&["docs", "web"]));
        machine_tabs::park(&mut w.away, MachineTabs::new(tabs, Some("devbox:docs".into())));
    });
    connect(cx, a);
    assert_eq!(tabs_of(cx, a), far(&["web", "ops", PROJECT]));
}

/// What the user does while the saved tabs wait for the machine stands.
#[gpui::test]
fn a_tab_picked_while_it_connects_stays_selected(cx: &mut TestAppContext) {
    let (f, host, _a) = setup(cx, "to-pick");
    open_there(&host, &["web", "ops", PROJECT], "ops");
    let waiting = |cx: &mut TestAppContext, slot: usize, pick: &str| {
        let b = cx.update(|cx| open_window_on(&far_key(), None, slot, saved(&["web", PROJECT]), None, cx)).unwrap();
        cx.update(|cx| {
            b.update(cx, |w, window, cx| {
                w.chat_deps = Some(f.deps.sessions.clone());
                w.workspace_deps = Some(f.deps.clone());
                w.switch_to(pick, window, cx);
            })
            .unwrap()
        });
        cx.run_until_parked();
        b
    };
    let b = waiting(cx, 1, "devbox:web");
    assert_eq!(tabs_of(cx, b), far(&["web", "ops", PROJECT]));
    assert!(read(cx, b, |w, _| w.shows("devbox:web")));
    cx.update(|cx| b.update(cx, |_, window, _| window.remove_window()).unwrap());
    cx.run_until_parked();
    disconnect(cx);
    // One that isn't open there, asked for by name.
    let c = waiting(cx, 1, "devbox:docs");
    assert_eq!(tabs_of(cx, c), far(&["web", "ops", PROJECT, "docs"]));
    assert!(read(cx, c, |w, _| w.shows("devbox:docs")));
}

/// The listing is read, and the link made, off the UI thread: the window is
/// on the machine's screen, and answers, meanwhile.
#[gpui::test]
fn the_connect_is_off_the_ui_thread(cx: &mut TestAppContext) {
    let (_f, host, a) = setup(cx, "to-off");
    let before = host.remote.listings(HOST);
    cx.update(|cx| {
        a.update(cx, |w, window, cx| w.pick_from_switcher(devbox(), window, cx)).unwrap();
        assert_eq!(host.remote.listings(HOST), before, "nothing read on this thread");
        assert!(a.read(cx).unwrap().awaiting_machine());
    });
    assert_eq!(status_of(cx, &host), MachineStatus::Connecting);
    cx.run_until_parked();
    assert_eq!(tabs_of(cx, a), far(&LISTED));
}

#[gpui::test]
fn the_new_tab_and_a_new_window_order_them_the_same(cx: &mut TestAppContext) {
    let (_f, host, a) = setup(cx, "to-ways");
    host.remote.set_far_tab_order(HOST, &["web", "ops", "docs", PROJECT]);
    // The New tab's machine row.
    update(cx, a, |w, window, cx| w.open_new_tab(window, cx));
    update(cx, a, |w, window, cx| w.pick_machine(devbox(), window, cx));
    assert_eq!(tabs_of(cx, a), far(&["web", "ops", "docs", PROJECT]));
    disconnect(cx);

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
    open_there(&host, &["web", PROJECT, "ops", "docs"], "ops");
    let decided = Decided::Native { listing: Box::new(host.remote.listing(HOST).unwrap()), link: host.link.clone() };
    cx.update(|cx| open_pick(RemotePick::Connected { session: host.session(), decided }, cx));
    cx.run_until_parked();
    assert_eq!(windows(cx).len(), 2);
    let b = cx.update(|cx| cx.global::<Shell>().windows[1].handle);
    assert_eq!(tabs_of(cx, b), far(&["web", PROJECT, "ops", "docs"]));
    assert!(read(cx, b, |w, _| w.shows("devbox:ops")), "the one selected there");
    assert_eq!(tabs_of(cx, a), ["alpha"]);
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

    // Away and back, still connected.
    update(cx, a, |w, window, cx| w.switch_machine(MachineId::Local, window, cx));
    assert_eq!(away_tabs(cx, a, HOST), there);
    update(cx, a, |w, window, cx| w.switch_machine(devbox(), window, cx));
    assert_eq!(tabs_of(cx, a), there);
}

#[gpui::test]
fn two_windows_on_a_machine_share_no_tab(cx: &mut TestAppContext) {
    let (f, host, a) = setup(cx, "to-two");
    open_there(&host, &["docs", PROJECT, "ops", "web"], "docs");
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
    assert_eq!(read(cx, b, |w, _| w.tabs.projects()), far(&["web", "ops"]));

    // Connected again: one opened there since is in the first that comes
    // back, and what is still open there is in one window only.
    disconnect(cx);
    open_there(&host, &["web", "docs", "ops"], "web");
    connect(cx, a);
    connect(cx, b);
    assert_eq!(tabs_of(cx, a), far(&["web", "docs", "ops"]));
    assert_eq!(tabs_of(cx, b), [NEW_TAB]);
    assert_eq!(windows(cx).len(), 2);
}

/// A tab torn off onto its own window takes nothing with it, and one dragged
/// between them stays where it was dropped.
#[gpui::test]
fn a_torn_off_tab_is_alone_in_its_window(cx: &mut TestAppContext) {
    let (_f, _host, a) = setup(cx, "to-torn");
    connect(cx, a);
    let from = a.window_id();
    cx.update(|cx| tab_tearoff_host::move_tab_to("devbox:web".into(), from, None, cx));
    cx.run_until_parked();
    let b = cx.update(|cx| cx.global::<Shell>().windows[1].handle);
    assert_eq!(tabs_of(cx, b), ["devbox:web"]);
    assert_eq!(tabs_of(cx, a), far(&[PROJECT, "docs", "ops"]));
}

/// The arrangement an earlier Shelbi kept is left alone, and says nothing.
#[gpui::test]
fn an_old_arrangement_is_neither_read_nor_removed(cx: &mut TestAppContext) {
    let (_f, host, a) = setup(cx, "to-file");
    let file = host.home().join("desktop-tab-order.json");
    let was = r#"{"devbox":["web","ops","docs","far"]}"#;
    std::fs::write(&file, was).unwrap();
    cx.update(|cx| cx.global_mut::<Shell>().persist = true);
    connect(cx, a);
    assert_eq!(tabs_of(cx, a), far(&LISTED));
    drag_before(cx, a, "tab-devbox:web", "tab-devbox:far");
    cx.run_until_parked();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), was);
}
