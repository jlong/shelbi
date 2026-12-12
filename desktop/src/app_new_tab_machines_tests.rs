//! The New tab and the launch window list machines (`ms-new-tab-machines`,
//! `Plans/desktop-machine-switcher.md` 5.1 and 5.2): a remote window's New
//! tab lists that machine's projects and This Mac first; a pick on a
//! machine row moves the window there (connecting a recent machine first,
//! and keeping the window there, red, when it can't be reached); ⌥ and Open
//! in New Window open another window on it; the launch window opens or
//! raises a window on the machine picked; Open Shell is this Mac's only.
//!
//! The far host is [`FarHost`]'s, reached as the app reaches a real one
//! ([`super::remote_tests::reach`]); the recent machines are a throwaway
//! file. Windows are inert.

use std::path::PathBuf;

use chrono::{TimeZone, Utc};
use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext};
use shelbi_app::launch::machine_rows::Trailing;
use shelbi_app::launch::machines::{Dot, MachineError, MachineId, MachineStatus};
use shelbi_app::launch::{LaunchModel, RecentRemotes};

use super::machine_tests::{far_key, open_far_in, reg, status_of, FAR};
use super::new_tab_tests::launch_deps;
use super::remote_tests::reach;
use super::window_tests::{draw, frame, open_at, read, shown, tabs_of, tearoff_fixture, update, vcx, Fixture};
use super::*;
use crate::remote_fixture::{FarHost, HOST};
use crate::views::launch::tests::project;
use crate::views::launch::{Deps, LaunchView, Row, TestDeps};

fn devbox() -> MachineId {
    MachineId::Host(HOST.into())
}

/// The recent list, a throwaway file, as the app's services read it (the
/// far host's connector kept).
struct Recents {
    path: PathBuf,
    recents: RecentRemotes,
}

impl Recents {
    fn new(cx: &mut TestAppContext, far: &FarHost, tag: &str) -> Recents {
        let path = std::env::temp_dir().join(format!("ntm-{tag}-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let recents = RecentRemotes::at(&path);
        let remote = far.remote.clone();
        let set = recents.clone();
        cx.update(|cx| {
            cx.set_global(crate::platform::launch::LaunchServices { remote, recents: set });
        });
        Recents { path, recents }
    }

    /// `host` connected to on day `day` of December.
    fn machine(&self, host: &str, day: u32) {
        self.recents
            .remember_machine(host, Utc.with_ymd_and_hms(2026, 12, day, 9, 0, 0).unwrap())
            .unwrap();
    }
}

impl Drop for Recents {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// A window on alpha (this Mac) with the far host reachable, and the
/// launch screen's canned rows.
fn setup(cx: &mut TestAppContext, tag: &str) -> (Fixture, FarHost, Recents, WindowHandle<ShelbiWindow>) {
    let f = tearoff_fixture(cx, &["alpha"]);
    launch_deps(cx);
    let far = FarHost::new(tag);
    reach(cx, &far);
    let recents = Recents::new(cx, &far, tag);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    (f, far, recents, a)
}

/// Open `h`'s New tab and draw it: its launch screen.
fn new_tab(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> Entity<LaunchView> {
    update(cx, h, |w, window, cx| w.open_new_tab(window, cx));
    draw(cx, h);
    draw(cx, h);
    read(cx, h, |w, _| w.new_tab.clone()).expect("the New tab's launch screen")
}

fn rows(cx: &mut TestAppContext, view: &Entity<LaunchView>) -> Vec<Row> {
    cx.update(|cx| view.read(cx).rows(cx))
}

fn click(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, selector: &'static str, mods: Modifiers) {
    draw(cx, h);
    let at = vcx(cx, h).debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is drawn")).center();
    vcx(cx, h).simulate_click(at, mods);
    cx.run_until_parked();
    if cx.update(|cx| h.read(cx).is_ok()) {
        draw(cx, h);
        draw(cx, h);
    }
}

fn drawn(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, selector: &'static str) -> bool {
    draw(cx, h);
    vcx(cx, h).debug_bounds(selector).is_some()
}

fn machine_of(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> MachineId {
    read(cx, h, |w, _| w.machine.clone())
}

fn shelbi_windows_now(cx: &mut TestAppContext) -> Vec<WindowHandle<ShelbiWindow>> {
    cx.update(|cx| cx.global::<Shell>().windows.iter().map(|w| w.handle).collect())
}

#[gpui::test]
fn a_remote_new_tab_lists_that_machines_projects(cx: &mut TestAppContext) {
    let (_f, far, recents, a) = setup(cx, "ntm-far-list");
    recents.machine("win1", 3);
    open_far_in(cx, &far, a);
    assert_eq!(machine_of(cx, a), devbox());
    let view = new_tab(cx, a);
    assert_eq!(cx.update(|cx| view.read(cx).machine().clone()), devbox(), "the window's machine");

    // Projects on devbox (from its listing), then This Mac and win1; devbox
    // itself isn't a machine row.
    let got = rows(cx, &view);
    assert_eq!(got.len(), 3, "{got:?}");
    assert!(matches!(&got[0], Row::Far { key, .. } if key == &far_key()), "{:?}", got[0]);
    let ids: Vec<MachineId> = got[1..]
        .iter()
        .map(|r| match r {
            Row::Machine(m) => m.id.clone(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(ids, [MachineId::Local, MachineId::Host("win1".into())]);
    let Row::Machine(this_mac) = &got[1] else { unreachable!() };
    assert_eq!(this_mac.subtitle, "alpha", "what the window left on this Mac");
    assert_eq!((this_mac.dot, this_mac.trailing), (Dot::Green, Trailing::Word("Switch")));
    assert!(drawn(cx, a, "launch-projects-heading"));
    assert!(drawn(cx, a, "launch-machine-local"));
    assert!(drawn(cx, a, "launch-machine-1-connect"), "win1, not held");

    // A far project picked there opens as its tab, the New tab used up.
    click(cx, a, "launch-project-0", Modifiers::none());
    assert_eq!(tabs_of(cx, a), [FAR]);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key()) && !w.on_new_tab()));
}

#[gpui::test]
fn a_remote_new_tab_with_no_project_says_so(cx: &mut TestAppContext) {
    let (_f, far, _recents, a) = setup(cx, "ntm-far-none");
    open_far_in(cx, &far, a);
    // The far side lists nothing any more: opening the New tab reads its
    // listing again.
    let listings = reg(cx, |r| r.listings(HOST));
    far.remote.add_host(HOST, crate::remote_fixture::USER, &[]);
    let view = new_tab(cx, a);
    assert_eq!(reg(cx, |r| r.listings(HOST)), listings + 1, "read again on opening");
    assert!(rows(cx, &view).iter().all(|r| matches!(r, Row::Machine(_))), "no far project left");
    assert!(drawn(cx, a, "launch-projects-empty"), "No projects on devbox yet.");
    assert!(!drawn(cx, a, "launch-empty"), "This Mac is still listed: never the first-run screen");
}

#[gpui::test]
fn open_shell_is_hidden_on_a_remote(cx: &mut TestAppContext) {
    let (_f, far, _recents, a) = setup(cx, "ntm-shell");
    let here = new_tab(cx, a);
    assert!(cx.update(|cx| here.read(cx).offers_shell(cx)), "this Mac's New tab offers it");
    assert!(drawn(cx, a, "launch-open-shell"));

    open_far_in(cx, &far, a);
    let there = new_tab(cx, a);
    assert!(!cx.update(|cx| there.read(cx).offers_shell(cx)));
    assert!(drawn(cx, a, "launch-connect-remote"));
    assert!(!drawn(cx, a, "launch-open-shell"));
    // Nor does the action run behind its back.
    let shells = read(cx, a, |w, _| w.shells.len());
    cx.update(|cx| {
        a.update(cx, |_, window, cx| {
            there.update(cx, |v, cx| v.perform(shelbi_app::launch::LaunchAction::OpenShell, window, cx))
        })
        .unwrap()
    });
    cx.run_until_parked();
    assert_eq!(read(cx, a, |w, _| w.shells.len()), shells);
    assert!(read(cx, a, |w, _| w.on_new_tab()));
}

#[gpui::test]
fn picking_this_mac_on_a_remote_new_tab_switches_home(cx: &mut TestAppContext) {
    let (_f, far, _recents, a) = setup(cx, "ntm-home");
    open_far_in(cx, &far, a);
    new_tab(cx, a);
    assert_eq!(tabs_of(cx, a), [FAR, NEW_TAB]);
    let connects = reg(cx, |r| r.connects(HOST));

    click(cx, a, "launch-machine-local", Modifiers::none());
    assert_eq!(machine_of(cx, a), MachineId::Local);
    assert_eq!(shown(cx, a), "alpha", "the tab it was on here");
    assert!(tabs_of(cx, a).contains(&"alpha".to_string()));
    assert!(!tabs_of(cx, a).contains(&NEW_TAB.to_string()));
    assert_eq!(
        read(cx, a, |w, _| w.away.get(&devbox()).map(|s| s.tabs.order().to_vec())),
        Some(vec![FAR.to_string()]),
        "devbox's set waits without the New tab the pick used up"
    );
    assert_eq!(status_of(cx, &far), MachineStatus::Connected, "still held");
    assert_eq!(reg(cx, |r| r.connects(HOST)), connects, "going home connects nothing");
}

#[gpui::test]
fn a_hollow_machine_row_connects_and_switches(cx: &mut TestAppContext) {
    let (_f, far, recents, a) = setup(cx, "ntm-hollow");
    recents.machine(HOST, 10);
    let view = new_tab(cx, a);
    let got = rows(cx, &view);
    let Some(Row::Machine(row)) = got.last() else { panic!("{got:?}") };
    assert_eq!((row.id.clone(), row.dot, row.trailing), (devbox(), Dot::Hollow, Trailing::Connect));
    assert_eq!(status_of(cx, &far), MachineStatus::Recent);

    click(cx, a, "launch-machine-0", Modifiers::none());
    // One connect; the window is on devbox with its first-visit set.
    assert_eq!(reg(cx, |r| r.connects(HOST)), 1);
    assert_eq!(status_of(cx, &far), MachineStatus::Connected);
    assert_eq!(machine_of(cx, a), devbox());
    assert_eq!(tabs_of(cx, a), [FAR]);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key()) && w.is_remote()));
    assert_eq!(
        read(cx, a, |w, _| w.away.get(&MachineId::Local).map(|s| s.tabs.order().to_vec())),
        Some(vec!["alpha".to_string()]),
        "this Mac's tabs wait, the New tab used up"
    );
    assert_eq!(recents.recents.machines()[0].host, HOST, "remembered again, newest");
}

#[gpui::test]
fn a_machine_that_cant_be_reached_keeps_the_window_on_it_red(cx: &mut TestAppContext) {
    let (_f, _far, recents, a) = setup(cx, "ntm-red");
    recents.machine("nowhere", 10);
    new_tab(cx, a);
    click(cx, a, "launch-machine-0", Modifiers::none());
    let nowhere = MachineId::Host("nowhere".into());
    // It failed, and stays held (red, with why) while the window is on it:
    // no sweep lets it go and pulls the window home.
    assert_eq!(machine_of(cx, a), nowhere);
    let status = reg(cx, |r| r.status("nowhere"));
    assert!(
        matches!(status, MachineStatus::Error(MachineError::Unreachable { retrying: false })),
        "{status:?}"
    );
    assert!(drawn(cx, a, "machine-screen"));
    assert!(drawn(cx, a, "machine-screen-local"), "Switch to This Mac");

    // Picked again from a New tab on this Mac, it retries now.
    click(cx, a, "machine-screen-local", Modifiers::none());
    assert_eq!(machine_of(cx, a), MachineId::Local);
    assert_eq!(reg(cx, |r| r.status("nowhere")), MachineStatus::Recent, "left, so let go");
    new_tab(cx, a);
    click(cx, a, "launch-machine-0", Modifiers::none());
    assert_eq!(reg(cx, |r| r.connects("nowhere")), 2);
    assert_eq!(machine_of(cx, a), nowhere);
}

#[gpui::test]
fn disconnect_on_a_machine_row_lets_it_go(cx: &mut TestAppContext) {
    let (f, far, recents, a) = setup(cx, "ntm-disconnect");
    recents.machine(HOST, 10);
    // Window b is on devbox; a stays on this Mac with a New tab.
    let b = open_at(cx, &f, "beta", 1, frame(1000.0, 0.0), &["alpha", "beta"]);
    open_far_in(cx, &far, b);
    assert_eq!(machine_of(cx, b), devbox());
    new_tab(cx, a);
    assert!(drawn(cx, a, "launch-machine-0-status"), "held: its word, not Connect");

    let at = vcx(cx, a).debug_bounds("launch-machine-0").unwrap().center();
    let mut v: VisualTestContext = vcx(cx, a);
    v.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    v.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    assert!(drawn(cx, a, "launch-machine-menu-disconnect"));
    assert!(!drawn(cx, a, "launch-machine-menu-remove"), "held: no Remove from Recents");
    click(cx, a, "launch-machine-menu-disconnect", Modifiers::none());

    assert_eq!(status_of(cx, &far), MachineStatus::Recent);
    assert_eq!(machine_of(cx, b), MachineId::Local, "the window on it went home");
    assert!(read(cx, a, |w, _| w.on_new_tab()), "this window stays where it was");
    assert!(drawn(cx, a, "launch-machine-0-connect"), "hollow now");
}

#[gpui::test]
fn option_click_opens_another_window_on_the_machine(cx: &mut TestAppContext) {
    let (_f, far, recents, a) = setup(cx, "ntm-option");
    recents.machine(HOST, 10);
    new_tab(cx, a);
    click(cx, a, "launch-machine-0", Modifiers::alt());
    let all = shelbi_windows_now(cx);
    assert_eq!(all.len(), 2);
    let b = all[1];
    assert_eq!(machine_of(cx, b), devbox());
    assert_eq!(tabs_of(cx, b), [FAR]);
    assert_eq!(machine_of(cx, a), MachineId::Local, "this window stays");
    assert!(read(cx, a, |w, _| w.on_new_tab()), "and keeps its New tab");
    assert_eq!(status_of(cx, &far), MachineStatus::Connected);
}

#[gpui::test]
fn the_launch_window_opens_a_window_on_a_picked_machine(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("ntm-launch");
    reach(cx, &far);
    let recents = Recents::new(cx, &far, "ntm-launch");
    recents.machine(HOST, 10);
    // The launch window as the app runs it, on a canned project list.
    cx.update(|cx| {
        cx.set_global(TestDeps(Deps {
            load: std::sync::Arc::new(|recents| LaunchModel {
                projects: vec![project("alpha")],
                remotes: recents.load(),
                machines: recents.machines(),
            }),
            ..Deps::real()
        }))
    });
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    let launch = cx.update(crate::views::launch::show).expect("the launch window");
    let mut lv = VisualTestContext::from_window(launch.into(), cx);
    lv.run_until_parked();
    let at = lv.debug_bounds("launch-machine-0").expect("devbox's row").center();
    lv.simulate_click(at, Modifiers::none());
    cx.run_until_parked();

    // No window was on devbox: one opens there, the window on this Mac
    // untouched, the launch window done.
    let all = shelbi_windows_now(cx);
    assert_eq!(all.len(), 2);
    let b = all[1];
    draw(cx, b);
    assert_eq!(machine_of(cx, b), devbox());
    assert_eq!(tabs_of(cx, b), [FAR]);
    assert!(read(cx, b, |w, _| w.shows_key(&far_key())));
    assert_eq!((machine_of(cx, a), tabs_of(cx, a)), (MachineId::Local, vec!["alpha".to_string()]));
    assert!(cx.update(|cx| crate::views::launch::open_window(cx).is_none()), "the launch window closed");

    // Picked again: that window comes up, no third.
    let raised = cx.update(|cx| open_machine_window(devbox(), None, false, cx));
    cx.run_until_parked();
    assert_eq!(raised.map(|h| h.window_id()), Some(b.window_id()));
    assert_eq!(shelbi_windows_now(cx).len(), 2);
    assert_eq!(reg(cx, |r| r.connects(HOST)), 1, "one connect");
}
