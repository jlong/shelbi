//! The app's one registry of remote machines (`ms-registry`): every window on
//! a host shares one connection, one watch and one state, whatever window
//! asked. Catalog rows (`Plans/desktop-machine-switcher.md` section 9) 7, 8,
//! 9, 12, 14 and 18 (with the switcher hiding, `ms-qa`), plus the one-watch pin.
//!
//! The far hosts are [`FarHost`]s, reached as the app reaches a real host
//! (its connector decides, over its in-process link); [`FarHost::drop_link`]
//! takes one off the network. The registry's watch runs on gpui's test
//! clock (each look [`REMOTE_WATCH`] apart) and reads time from a
//! [`ManualClock`] the test moves alongside it, so the grace and a wake from
//! sleep are exact.

use std::sync::Arc;
use std::time::Duration;

use gpui::TestAppContext;
use shelbi_app::launch::machines::{Dot, MachineError, MachineId, MachineStatus, ManualClock, RECONNECT_GRACE};
use shelbi_app::launch::RecentRemotes;

use super::remote_tests::reach;
use super::window_tests::{bounds_in, draw, frame, open_at, read, shown, tabs_of, tearoff_fixture, update, vcx, Fixture};
use super::*;
use crate::machine_registry::{registry, MachineRegistry, REMOTE_WATCH};
use crate::remote_fixture::{FarHost, HOST, PROJECT, USER};

/// The far project's tab id.
pub(super) const FAR: &str = "devbox:far";

pub(super) fn far_key() -> ProjectKey {
    ProjectKey::remote(HOST, PROJECT)
}

/// The app's registry.
pub(super) fn machines(cx: &mut TestAppContext) -> Entity<MachineRegistry> {
    cx.update(registry)
}

/// Read the registry.
pub(super) fn reg<R>(cx: &mut TestAppContext, f: impl FnOnce(&MachineRegistry) -> R) -> R {
    let machines = machines(cx);
    cx.update(|cx| f(machines.read(cx)))
}

/// The registry watches its machines from here on, reading time from a
/// manual clock the test moves (before any window holds a host, so the
/// watch's first look is on that clock).
pub(super) fn watch_with_clock(cx: &mut TestAppContext) -> Arc<ManualClock> {
    let clock = Arc::new(ManualClock::new());
    let machines = machines(cx);
    let set = clock.clone();
    cx.update(|cx| {
        machines.update(cx, |r, cx| {
            r.set_clock(set);
            r.set_watching(true, cx);
        })
    });
    clock
}

/// Time passes while awake: the manual clock and gpui's both move by
/// [`REMOTE_WATCH`], `n` times (one look of each watch each time), letting
/// the far relay's threads answer.
pub(super) fn tick(cx: &mut TestAppContext, clock: &ManualClock, n: usize) {
    for _ in 0..n {
        clock.advance(REMOTE_WATCH);
        cx.executor().advance_clock(REMOTE_WATCH);
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
        cx.run_until_parked();
    }
}

/// The app reaches every one of `fars` (by host) as it reaches a real host.
fn reach_all(cx: &mut TestAppContext, fars: &[&FarHost]) {
    reach(cx, fars[0]);
    let links: Vec<(String, Arc<HostLink>)> = fars.iter().map(|f| (f.host.clone(), f.link.clone())).collect();
    cx.update(|cx| {
        cx.set_global(crate::views::remote_session::HostLinks(Arc::new(move |host: &str| {
            links
                .iter()
                .find(|(h, _)| h == host)
                .map(|(_, link)| link.clone())
                .expect("a host the test reaches")
        })));
    });
}

/// `far`'s project opened natively into window `into`, as a pick there does
/// once the host's listing decided.
pub(super) fn open_far_in(cx: &mut TestAppContext, far: &FarHost, into: WindowHandle<ShelbiWindow>) {
    let remote = RemoteWindow::new(far.session(), far.listing(), far.link.clone(), far.remote.clone());
    cx.update(|cx| open_remote_in(remote, Some(into.into()), cx));
    cx.run_until_parked();
    draw(cx, into);
    draw(cx, into);
}

/// A window restored onto `key`'s tab (beside alpha's) in `slot`: its host
/// opens through the registry, as at launch.
pub(super) fn restored_on(cx: &mut TestAppContext, f: &Fixture, key: &ProjectKey, slot: usize) -> WindowHandle<ShelbiWindow> {
    let state = WindowState {
        frame: Some(frame(slot as f32 * 1000.0, 0.0)),
        tabs: vec![ProjectKey::local("alpha"), key.clone()],
        ..WindowState::default()
    };
    let handle = cx
        .update(|cx| open_window_on(key, None, slot, state, None, cx))
        .expect("the window opens");
    let deps = f.deps.clone();
    // No parking: a connect it started is still in the air.
    cx.update(|cx| {
        handle
            .update(cx, |w, _, _| {
                w.chat_deps = Some(deps.sessions.clone());
                w.workspace_deps = Some(deps);
            })
            .unwrap()
    });
    handle
}

/// A second window on the far project (a pick would bring the first one up:
/// it has the tab), restored there as at launch: its host is the registry's
/// already.
fn second_window_on_far(cx: &mut TestAppContext, f: &Fixture) -> WindowHandle<ShelbiWindow> {
    let b = restored_on(cx, f, &far_key(), 1);
    cx.run_until_parked();
    draw(cx, b);
    draw(cx, b);
    assert!(read(cx, b, |w, _| w.shows_key(&far_key()) && w.is_remote()));
    b
}

/// Window `h`'s tabs parked for `host` (empty when it has none there).
pub(super) fn away_tabs(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, host: &str) -> Vec<String> {
    let machine = MachineId::Host(host.to_string());
    read(cx, h, |w, _| w.away.get(&machine).map(|s| s.tabs.order().to_vec()).unwrap_or_default())
}

/// The status of `far`'s machine.
pub(super) fn status_of(cx: &mut TestAppContext, far: &FarHost) -> MachineStatus {
    let host = far.host.clone();
    reg(cx, |r| r.status(&host))
}

fn dot_of(cx: &mut TestAppContext, far: &FarHost) -> Dot {
    let id = MachineId::Host(far.host.clone());
    reg(cx, |r| r.dot(&id))
}

#[gpui::test]
fn one_watch_per_machine_across_windows(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("ms-one-watch");
    reach(cx, &far);
    let clock = watch_with_clock(cx);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    open_far_in(cx, &far, a);
    let b = second_window_on_far(cx, &f);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key())));
    assert!(read(cx, b, |w, _| w.shows_key(&far_key())));

    // Two windows on the host, one watch: the app's registry's.
    assert!(cx.update(|cx| crate::machine_registry::try_registry(cx).is_some()));
    assert_eq!(reg(cx, |r| r.watches()), 1);
    assert!(reg(cx, |r| r.is_watched(HOST)));
    assert_eq!(status_of(cx, &far), MachineStatus::Connected);

    // Each look probes the link once, not once per window.
    let before = reg(cx, |r| r.probes(HOST));
    tick(cx, &clock, 3);
    assert_eq!(reg(cx, |r| r.probes(HOST)), before + 3, "one probe per look");

    // A window letting its last tab on the host go doesn't end the watch (or
    // the hold): the host stays connected for the app.
    update(cx, b, |w, window, cx| {
        w.tabs.remove(FAR);
        w.tabs_changed(cx);
        w.switch_to("alpha", window, cx);
    });
    cx.run_until_parked();
    assert!(read(cx, b, |w, _| !w.hosts.contains_key(HOST)));
    assert!(reg(cx, |r| r.is_watched(HOST) && r.remote(HOST).is_some()));
    assert_eq!(reg(cx, |r| r.watches()), 1);
}

#[gpui::test]
fn two_windows_switching_to_one_host_share_one_connect(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("ms-one-connect");
    reach(cx, &far);
    let opens = far.link.opens();
    // Both windows come up on the far tab at once (a launch restoring them):
    // the second ask joins the first's connect.
    let a = restored_on(cx, &f, &far_key(), 0);
    let b = restored_on(cx, &f, &far_key(), 1);
    assert_eq!(reg(cx, |r| r.connects(HOST)), 1, "one connect in the air");
    assert_eq!(status_of(cx, &far), MachineStatus::Connecting);
    cx.run_until_parked();

    assert_eq!(reg(cx, |r| r.connects(HOST)), 1, "one connect for both windows");
    assert_eq!(far.link.opens(), opens, "one link: no second channel opened");
    assert_eq!(status_of(cx, &far), MachineStatus::Connected);
    for w in [a, b] {
        assert!(read(cx, w, |w, _| w.shows_key(&far_key()) && w.is_remote()), "both windows land");
        assert!(read(cx, w, |w, _| w.hosts.get(HOST).and_then(|h| h.remote.as_ref()).is_some_and(|r| Arc::ptr_eq(&r.link, &far.link))));
    }
    // The registry holds the same link the windows do.
    assert!(reg(cx, |r| r.remote(HOST).is_some_and(|r| Arc::ptr_eq(&r.link, &far.link))));
}

#[gpui::test]
fn a_successful_connect_remembers_the_machine(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("ms-remember");
    reach(cx, &far);
    let file = std::env::temp_dir().join(format!("ms-recents-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&file);
    let recents = RecentRemotes::at(&file);
    let remote = far.remote.clone();
    cx.update(|cx| {
        cx.set_global(crate::platform::launch::LaunchServices {
            remote,
            recents,
        })
    });
    // A restore is a connect too (today's native opens never recorded one).
    let a = restored_on(cx, &f, &far_key(), 0);
    cx.run_until_parked();
    assert!(read(cx, a, |w, _| w.shows_key(&far_key())));
    let hosts: Vec<String> = RecentRemotes::at(&file).machines().into_iter().map(|m| m.host).collect();
    assert_eq!(hosts, [HOST]);
    let _ = std::fs::remove_file(&file);
}

#[gpui::test]
fn a_changed_host_shows_reopen_in_every_window_on_it(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("ms-changed");
    reach(cx, &far);
    let clock = watch_with_clock(cx);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    open_far_in(cx, &far, a);
    let b = second_window_on_far(cx, &f);

    // The far Shelbi is upgraded while the link is down: the watch's own
    // reconnect check refuses it.
    far.remote
        .set_far_version(HOST, "0.0.2", Some(shelbi_app::launch::NativeCapability::current()));
    far.drop_link();
    far.restore_link();
    tick(cx, &clock, 1);
    let MachineStatus::Error(MachineError::Changed { notice }) = status_of(cx, &far) else {
        panic!("expected the host to read changed, got {:?}", status_of(cx, &far));
    };
    assert!(notice.contains("is now 0.0.2"), "{notice}");
    assert_eq!(dot_of(cx, &far), Dot::Red);

    // Every window on it shows Reopen in place of the shell, at once, and
    // closes its panes.
    for w in [a, b] {
        draw(cx, w);
        draw(cx, w);
        assert_eq!(read(cx, w, |w, cx| w.remote_changed(cx)).as_deref(), Some(notice.as_str()));
        let screen = read(cx, w, |w, cx| w.machine_screen(cx)).expect("the machine screen");
        assert_eq!(screen.kind, boot_view::MachineScreenKind::Changed);
        assert_eq!(screen.action, Some(boot_view::MachineAction::Reopen));
        assert!(screen.body.contains(&notice));
        assert!(vcx(cx, w).debug_bounds("machine-screen-action").is_some());
        assert!(vcx(cx, w).debug_bounds("machine-screen-local").is_some());
        assert!(read(cx, w, |w, _| w.chat.is_none() && w.workspace.is_none()), "the panes are closed");
        assert!(vcx(cx, w).debug_bounds("tab-devbox:far").is_some(), "the tabs stay");
    }

    // Nothing more is sent to it: the watch stops probing until Reopen.
    let probes = reg(cx, |r| r.probes(HOST));
    tick(cx, &clock, 3);
    assert_eq!(reg(cx, |r| r.probes(HOST)), probes);
}

#[gpui::test]
fn a_stopped_far_daemon_is_red_and_starts_only_on_click(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("ms-stopped");
    reach(cx, &far);
    let clock = watch_with_clock(cx);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    open_far_in(cx, &far, a);
    let b = second_window_on_far(cx, &f);

    // The far daemon stops, and the link drops with it: the watch's check
    // finds it stopped. Red at once (only the user can fix it), with Start
    // Shelbi, in every window on the host.
    far.remote.set_stopped(HOST, true);
    far.drop_link();
    far.restore_link();
    tick(cx, &clock, 1);
    assert_eq!(status_of(cx, &far), MachineStatus::Error(MachineError::DaemonStopped));
    assert_eq!(dot_of(cx, &far), Dot::Red);
    assert!(reg(cx, |r| matches!(r.cause(HOST), Some(RemoteError::DaemonStopped { .. }))));
    for w in [a, b] {
        let screen = read(cx, w, |w, cx| w.machine_screen(cx)).expect("the machine screen");
        assert_eq!(screen.kind, boot_view::MachineScreenKind::Stopped);
        assert_eq!(screen.action, Some(boot_view::MachineAction::StartShelbi));
        draw(cx, w);
        assert!(vcx(cx, w).debug_bounds("machine-screen-action").is_some(), "Start Shelbi");
        assert!(vcx(cx, w).debug_bounds("machine-screen-local").is_some());
        assert!(vcx(cx, w).debug_bounds("tab-devbox:far").is_some(), "the tabs stay");
    }

    // It's never started on its own, however long the watch looks.
    tick(cx, &clock, 10);
    assert!(far.remote.started().is_empty(), "started only on the click");
    assert_eq!(status_of(cx, &far), MachineStatus::Error(MachineError::DaemonStopped));

    // Start Shelbi, from one window: started there, green, the bar gone in
    // both, and the window showing the host reads it again.
    let refreshes = read(cx, a, |w, _| w.reconnect_refreshes);
    update(cx, a, |w, window, cx| {
        w.machine_click(boot_view::MachineClick::Action(boot_view::MachineAction::StartShelbi), window, cx)
    });
    cx.run_until_parked();
    assert_eq!(far.remote.started(), [HOST]);
    assert_eq!(status_of(cx, &far), MachineStatus::Connected);
    assert_eq!(dot_of(cx, &far), Dot::Green);
    for w in [a, b] {
        assert!(read(cx, w, |w, cx| w.machine_screen(cx)).is_none(), "the project is back");
    }
    assert!(read(cx, a, |w, _| w.reconnect_refreshes) > refreshes, "the tab reloads");
    assert!(far.link.is_up());
}

#[gpui::test]
fn a_dropped_link_is_yellow_then_red_after_the_grace(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("ms-dropped");
    reach(cx, &far);
    let clock = watch_with_clock(cx);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    open_far_in(cx, &far, a);
    assert_eq!(dot_of(cx, &far), Dot::Green);

    // The link drops: yellow, retrying, for the grace.
    far.drop_link();
    tick(cx, &clock, 1);
    assert_eq!(status_of(cx, &far), MachineStatus::Reconnecting);
    assert_eq!(dot_of(cx, &far), Dot::Yellow);
    let looks = (RECONNECT_GRACE.as_secs() / REMOTE_WATCH.as_secs()) as usize;
    tick(cx, &clock, looks - 2);
    assert_eq!(dot_of(cx, &far), Dot::Yellow, "still within the grace");
    // Retries back off rather than probing every look.
    assert!(reg(cx, |r| r.probes(HOST)) < looks, "{} probes", reg(cx, |r| r.probes(HOST)));

    // Past the grace: red, and still trying.
    tick(cx, &clock, 3);
    assert_eq!(
        status_of(cx, &far),
        MachineStatus::Error(MachineError::Unreachable { retrying: true })
    );
    assert_eq!(dot_of(cx, &far), Dot::Red);

    // The host answers again: the next retry brings it back, green, and
    // the window showing it reads it again.
    let refreshes = read(cx, a, |w, _| w.reconnect_refreshes);
    far.restore_link();
    tick(cx, &clock, 11);
    assert_eq!(status_of(cx, &far), MachineStatus::Connected);
    assert!(far.link.is_up());
    assert!(read(cx, a, |w, _| w.reconnect_refreshes) > refreshes, "the board reloads on return");
}

#[gpui::test]
fn a_clock_jump_probes_every_held_link(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("ms-wake");
    let far2 = far.another("ms-wake-2", "mac2", "api");
    reach_all(cx, &[&far, &far2]);
    let clock = watch_with_clock(cx);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    open_far_in(cx, &far, a);
    let b = open_at(cx, &f, "gamma", 1, frame(1000.0, 0.0), &["gamma"]);
    open_far_in(cx, &far2, b);
    assert_eq!(reg(cx, |r| r.held()), ["devbox", "mac2"]);

    // Both links drop with the lid, and the laptop sleeps five minutes:
    // only the wall clock moves.
    far.drop_link();
    far2.drop_link();
    let before = (reg(cx, |r| r.probes("devbox")), reg(cx, |r| r.probes("mac2")));
    clock.sleep(Duration::from_secs(300));
    // The first look after the wake sees the jump and probes every held
    // link at once: one probe each, yellow (a fresh grace), not red.
    cx.executor().advance_clock(REMOTE_WATCH);
    cx.run_until_parked();
    assert_eq!(reg(cx, |r| r.probes("devbox")), before.0 + 1);
    assert_eq!(reg(cx, |r| r.probes("mac2")), before.1 + 1);
    assert_eq!(dot_of(cx, &far), Dot::Yellow);
    assert_eq!(dot_of(cx, &far2), Dot::Yellow);

    // macOS's wake notice does the same, at once, even while a retry is
    // backing off.
    let before = (reg(cx, |r| r.probes("devbox")), reg(cx, |r| r.probes("mac2")));
    far.restore_link();
    far2.restore_link();
    let machines = machines(cx);
    cx.update(|cx| machines.update(cx, |r, cx| r.woke(cx)));
    cx.run_until_parked();
    assert_eq!(reg(cx, |r| r.probes("devbox")), before.0 + 1);
    assert_eq!(reg(cx, |r| r.probes("mac2")), before.1 + 1);
    // Back within the grace: green, never red.
    assert_eq!(dot_of(cx, &far), Dot::Green);
    assert_eq!(dot_of(cx, &far2), Dot::Green);
    tick(cx, &clock, 1);
    assert_eq!(dot_of(cx, &far), Dot::Green);
}

#[gpui::test]
fn disconnect_lets_the_machine_go_in_every_window(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("ms-disconnect");
    reach(cx, &far);
    let clock = watch_with_clock(cx);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    open_far_in(cx, &far, a);
    let b = second_window_on_far(cx, &f);
    // b is back on its local tab; its far tab stays.
    update(cx, b, |w, window, cx| w.switch_to("alpha", window, cx));
    assert!(reg(cx, |r| r.is_held(HOST)));

    let machines = machines(cx);
    cx.update(|cx| machines.update(cx, |r, cx| r.disconnect(HOST, cx)));
    cx.run_until_parked();

    // The registry lets go: hollow, no hold, no watch.
    assert_eq!(status_of(cx, &far), MachineStatus::Recent);
    assert_eq!(dot_of(cx, &far), Dot::Hollow);
    assert!(reg(cx, |r| r.remote(HOST).is_none() && !r.is_watched(HOST) && r.held().is_empty()));
    let probes = reg(cx, |r| r.probes(HOST));
    tick(cx, &clock, 3);
    cx.update(|cx| machines.update(cx, |r, cx| r.probe_now(HOST, cx)));
    cx.run_until_parked();
    assert_eq!(reg(cx, |r| r.probes(HOST)), probes, "nothing watches it, or probes it");

    // Every window drops its hold on the link. The one on it moves to this
    // Mac (`ms-window-machine`), its panes closed; its devbox tabs wait in
    // its away set. The one already home stays where it was.
    for w in [a, b] {
        assert!(read(cx, w, |w, _| !w.hosts.contains_key(HOST) && w.machine.is_local()));
        assert_eq!(tabs_of(cx, w), ["alpha"]);
        assert_eq!(away_tabs(cx, w, HOST), [FAR], "kept for a reconnect");
        assert_eq!(shown(cx, w), "alpha");
    }
    draw(cx, a);
    assert!(read(cx, a, |w, _| !w.is_remote()));

    // Back on devbox, it connects again: held, green, the tab back.
    update(cx, a, |w, window, cx| w.switch_machine(MachineId::Host(HOST.into()), window, cx));
    cx.run_until_parked();
    assert_eq!(status_of(cx, &far), MachineStatus::Connected);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key()) && w.is_remote()));
    assert_eq!(tabs_of(cx, a), [FAR]);
}

/// Catalog row 18 end to end, with a second machine held: Disconnect moves
/// only the windows on the machine home (their sets kept), lets its link
/// go (the relay ends: nothing in the app holds it), and the switcher stays
/// while another machine is held, then hides in every window once none is.
#[gpui::test]
fn disconnect_moves_every_window_home_and_hides_the_switcher(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("ms-row18");
    let far2 = far.another("ms-row18-2", "mac2", "api");
    reach_all(cx, &[&far, &far2]);
    // What the test itself holds of each link: the app holds the rest.
    let idle = (Arc::strong_count(&far.link), Arc::strong_count(&far2.link));
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    open_far_in(cx, &far, a);
    let b = open_at(cx, &f, "alpha", 1, frame(1000.0, 0.0), &["alpha"]);
    open_far_in(cx, &far2, b);
    let c = open_at(cx, &f, "alpha", 2, frame(2000.0, 0.0), &["alpha"]);
    assert_eq!(reg(cx, |r| r.held()), ["devbox", "mac2"]);
    assert!(Arc::strong_count(&far.link) > idle.0, "the app holds devbox's link");
    for w in [a, b, c] {
        assert!(bounds_in(cx, w, "machine-switcher").is_some());
    }

    // Let devbox go.
    let machines = machines(cx);
    cx.update(|cx| machines.update(cx, |r, cx| r.disconnect(HOST, cx)));
    cx.run_until_parked();
    for w in [a, b, c] {
        draw(cx, w);
    }
    // a comes home with its devbox set kept; b stays on mac2; c untouched.
    assert!(read(cx, a, |w, _| w.machine.is_local() && !w.is_remote()));
    assert_eq!(tabs_of(cx, a), ["alpha"]);
    assert_eq!(away_tabs(cx, a, HOST), [FAR]);
    assert!(read(cx, b, |w, _| w.machine == MachineId::Host("mac2".into()) && w.is_remote()));
    assert!(read(cx, c, |w, _| w.machine.is_local()));
    // devbox: hollow, its relay ended (the app holds no clone of its link).
    assert_eq!(dot_of(cx, &far), Dot::Hollow);
    assert_eq!(Arc::strong_count(&far.link), idle.0, "nothing in the app holds devbox's link");
    // mac2 is still held, so every window keeps the switcher.
    assert_eq!(reg(cx, |r| r.held()), ["mac2"]);
    for w in [a, b, c] {
        assert!(bounds_in(cx, w, "machine-switcher").is_some(), "mac2 is still held");
    }

    // Let mac2 go too: b comes home and the switcher hides everywhere.
    cx.update(|cx| machines.update(cx, |r, cx| r.disconnect("mac2", cx)));
    cx.run_until_parked();
    assert!(read(cx, b, |w, _| w.machine.is_local()));
    assert_eq!(away_tabs(cx, b, "mac2"), ["mac2:api"]);
    assert_eq!(Arc::strong_count(&far2.link), idle.1);
    assert!(reg(cx, |r| r.held().is_empty()));
    for w in [a, b, c] {
        assert!(bounds_in(cx, w, "machine-switcher").is_none(), "nothing is held");
        assert_eq!(shown(cx, w), "alpha");
    }
}

#[gpui::test]
fn a_connect_landing_after_disconnect_holds_nothing(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("ms-stale");
    reach(cx, &far);
    let a = restored_on(cx, &f, &far_key(), 0);
    assert_eq!(status_of(cx, &far), MachineStatus::Connecting);
    // Disconnect while the connect is in the air.
    let machines = machines(cx);
    cx.update(|cx| machines.update(cx, |r, cx| r.disconnect(HOST, cx)));
    cx.run_until_parked();

    assert_eq!(status_of(cx, &far), MachineStatus::Recent, "the late connect never holds it again");
    assert!(reg(cx, |r| r.remote(HOST).is_none()));
    // The window went home with the Disconnect; the late connect never
    // pulls it back.
    assert!(read(cx, a, |w, _| w.machine.is_local() && !w.is_remote()));
    assert_eq!(shown(cx, a), "alpha");
    assert_eq!(away_tabs(cx, a, HOST), [FAR]);
}

#[gpui::test]
fn a_machine_that_never_connected_is_let_go_with_its_last_tab(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    // The host can't be reached: nothing reaches it.
    let a = restored_on(cx, &f, &far_key(), 0);
    cx.run_until_parked();
    let status = reg(cx, |r| r.status(HOST));
    assert!(
        matches!(status, MachineStatus::Error(MachineError::Unreachable { retrying: false })),
        "{status:?}"
    );
    draw(cx, a);
    assert!(vcx(cx, a).debug_bounds("machine-screen-action").is_some());

    // Its tab goes: no window is on it, so it's no longer held (hollow).
    update(cx, a, |w, window, cx| {
        w.tabs.remove(FAR);
        w.tabs_changed(cx);
        w.switch_to("alpha", window, cx);
    });
    cx.run_until_parked();
    assert_eq!(reg(cx, |r| r.status(HOST)), MachineStatus::Recent);
    assert!(reg(cx, |r| r.held().is_empty()));
}

#[gpui::test]
fn a_connected_machine_stays_held_with_no_tab_on_it(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("ms-stays");
    reach(cx, &far);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    open_far_in(cx, &far, a);
    update(cx, a, |w, window, cx| {
        w.tabs.remove(FAR);
        w.tabs_changed(cx);
        w.switch_to("alpha", window, cx);
    });
    cx.run_until_parked();
    assert!(read(cx, a, |w, _| w.hosts.is_empty()), "the window let it go");
    // Held until Disconnect: the switcher keeps offering it, connected.
    assert_eq!(status_of(cx, &far), MachineStatus::Connected);
    assert!(reg(cx, |r| r.remote(HOST).is_some_and(|r| r.session.user == USER)));
}

#[gpui::test]
fn a_first_connect_left_mid_flight_still_lands_green_and_never_pulls_the_window_back(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("ms-left");
    reach(cx, &far);
    let a = restored_on(cx, &f, &far_key(), 0);
    assert_eq!(status_of(cx, &far), MachineStatus::Connecting);
    // The user leaves before it lands: its tab goes, the window is on alpha.
    cx.update(|cx| {
        a.update(cx, |w, window, cx| {
            w.tabs.remove(FAR);
            w.tabs_changed(cx);
            w.switch_to("alpha", window, cx);
        })
        .unwrap()
    });
    cx.run_until_parked();

    // The connect finished in the background: green, held for the app...
    assert_eq!(status_of(cx, &far), MachineStatus::Connected);
    assert!(reg(cx, |r| r.remote(HOST).is_some()));
    // ...and the window stayed where the user went.
    assert_eq!(shown(cx, a), "alpha");
    assert_eq!(tabs_of(cx, a), ["alpha"]);
}
