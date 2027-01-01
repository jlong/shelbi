//! The machine switcher (`ms-switcher-ui`, plan section 7): the button at
//! the tab bar's left and its menu. It shows in every window while the app
//! holds a remote (plan 3.4) and is gone otherwise, leaving the bar as it
//! was; its menu lists This Mac, then the remotes by recency; every pick
//! works from the keys; a hollow pick connects and switches, a red one
//! switches and tries again (plan 3.2).
//!
//! The far hosts are [`FarHost`]s, reached as the app reaches a real host;
//! the recent machines are a real `recent-remotes.json` in a temp dir.

use chrono::{TimeZone, Utc};
use gpui::{px, Modifiers, MouseButton, Pixels, TestAppContext};
use shelbi_app::launch::machines::{Dot, MachineId, MachineStatus};
use shelbi_app::launch::remote::RemoteError;
use shelbi_app::launch::RecentRemotes;

use super::machine_tests::{far_key, machines, open_far_in, reg, status_of, tick, watch_with_clock};
use super::remote_tests::reach;
use super::window_tests::{bounds_in, draw, frame, open_at, read, tearoff_fixture, update, vcx, Fixture};
use super::*;
use crate::remote_fixture::{FarHost, HOST};
use crate::views::machine_switcher::{MenuItem, RowAction};

fn devbox() -> MachineId {
    MachineId::Host(HOST.into())
}

/// A recents file in a temp dir, with `machines` remembered (newest
/// first: each a minute older than the one before), set as the app's.
struct Recents {
    file: std::path::PathBuf,
}

impl Drop for Recents {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.file);
    }
}

fn recents(cx: &mut TestAppContext, far: &FarHost, tag: &str, machines: &[&str]) -> Recents {
    let file = std::env::temp_dir().join(format!("ms-switcher-{tag}-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&file);
    let store = RecentRemotes::at(&file);
    for (ix, host) in machines.iter().enumerate().rev() {
        let at = Utc.with_ymd_and_hms(2026, 12, 12, 9, 50 - ix as u32, 0).unwrap();
        store.remember_machine(host, at).unwrap();
    }
    let remote = far.remote.clone();
    cx.update(|cx| {
        cx.set_global(crate::platform::launch::LaunchServices {
            remote,
            recents: RecentRemotes::at(&file),
        })
    });
    Recents { file }
}

/// A local window on alpha, with the far host reachable (not connected).
fn local(cx: &mut TestAppContext, tag: &str) -> (Fixture, FarHost, WindowHandle<ShelbiWindow>) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new(tag);
    reach(cx, &far);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    (f, far, a)
}

fn drawn(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, selector: &'static str) -> bool {
    bounds_in(cx, h, selector).is_some()
}

fn first_x(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> f32 {
    draw(cx, h);
    read(cx, h, |w, _| w.tab_reorder.layout.borrow().first_x)
}

fn click(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, selector: &'static str) {
    let at = bounds_in(cx, h, selector).unwrap_or_else(|| panic!("{selector} is drawn")).center();
    vcx(cx, h).simulate_click(at, Modifiers::none());
    cx.run_until_parked();
    draw(cx, h);
}

fn right_click(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, selector: &'static str) {
    let at = bounds_in(cx, h, selector).unwrap_or_else(|| panic!("{selector} is drawn")).center();
    let mut v = vcx(cx, h);
    v.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    v.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    draw(cx, h);
}

fn keys(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, keys: &str) {
    vcx(cx, h).simulate_keystrokes(keys);
    cx.run_until_parked();
    draw(cx, h);
}

fn machine_of(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> MachineId {
    read(cx, h, |w, _| w.machine.clone())
}

fn menu_open(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> bool {
    read(cx, h, |w, _| w.switcher.is_open())
}

fn menu_names(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> Vec<String> {
    read(cx, h, |w, _| w.switcher.rows().iter().map(|r| r.name.clone()).collect())
}

fn highlight(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> Option<MenuItem> {
    read(cx, h, |w, _| w.switcher.highlight())
}

/// The registry holds `far` (connected), as a window on it would leave it,
/// without moving any window there.
fn hold(cx: &mut TestAppContext, far: &FarHost) {
    let remote = RemoteWindow::new(far.session(), far.listing(), far.link.clone(), far.remote.clone());
    let registry = machines(cx);
    cx.update(|cx| registry.update(cx, |r, cx| r.adopt(&remote, cx)));
    cx.run_until_parked();
}

#[gpui::test]
fn the_tab_bar_is_unchanged_with_no_remote(cx: &mut TestAppContext) {
    let (f, far, a) = local(cx, "sw-unchanged");
    let _recents = recents(cx, &far, "unchanged", &[HOST, "win1"]);
    // Recent machines alone (none held) don't bring it.
    draw(cx, a);
    assert!(!drawn(cx, a, "machine-switcher"));
    assert!(!drawn(cx, a, "machine-switcher-slot"));
    assert_eq!(first_x(cx, a), tab_bar::LEAD_X, "the first tab right past the lead");
    let alpha = bounds_in(cx, a, "tab-alpha").unwrap();
    assert_eq!(alpha.left(), px(tab_bar::LEAD_X));
    let lead = bounds_in(cx, a, "tab-bar-drag-lead").unwrap();
    assert_eq!((lead.left(), lead.right()), (px(0.0), px(tab_bar::LEAD_X)));
    // A second window, and the sidebar hidden: still nothing.
    let b = open_at(cx, &f, "alpha", 1, frame(1000.0, 0.0), &["alpha"]);
    assert!(!drawn(cx, b, "machine-switcher"));
    update(cx, a, |w, _, cx| w.toggle_sidebar(cx));
    assert!(!drawn(cx, a, "machine-switcher"));
    assert_eq!(first_x(cx, a), tab_bar::LEAD_X + tab_bar::TOGGLE_ROOM);
}

#[gpui::test]
fn the_switcher_shows_in_every_window_once_a_remote_is_held(cx: &mut TestAppContext) {
    let (f, far, a) = local(cx, "sw-every-window");
    let b = open_at(cx, &f, "alpha", 1, frame(1000.0, 0.0), &["alpha"]);
    let before = first_x(cx, b);
    // Window a goes to devbox: the registry holds it, so both windows have
    // the switcher, b on This Mac and a on devbox.
    open_far_in(cx, &far, a);
    draw(cx, b);
    for w in [a, b] {
        assert!(drawn(cx, w, "machine-switcher"), "every window");
    }
    let button = bounds_in(cx, b, "machine-switcher").unwrap();
    assert_eq!(button.left(), px(tab_bar::LEAD_X), "right after the lead");
    assert_eq!(button.size.height, px(28.0));
    assert_eq!(button.center().y, px(crate::views::sidebar::TITLEBAR_CENTER_Y), "centered on the tabs");
    assert_eq!(
        first_x(cx, b),
        button.right().as_f32() + crate::views::machine_switcher::TRAIL,
        "the tabs step right by its slot"
    );
    assert!(first_x(cx, b) > before);
    let alpha = bounds_in(cx, b, "tab-alpha").unwrap();
    assert_eq!(alpha.left().as_f32(), first_x(cx, b), "the strip measures where it is");
    // Holding ⌘ shows the tabs' shortcuts, and moves neither.
    update(cx, b, |w, _, cx| {
        w.command_held = true;
        cx.notify();
    });
    draw(cx, b);
    assert!(drawn(cx, b, "tab-hotkey-alpha"));
    assert_eq!(bounds_in(cx, b, "machine-switcher"), Some(button));
    assert_eq!(bounds_in(cx, b, "tab-alpha"), Some(alpha));
    // Each names its own window's machine.
    let name_a = read(cx, a, |w, cx| w.switcher_props(1.0, None, false, 900.0, cx).name);
    let name_b = read(cx, b, |w, cx| w.switcher_props(1.0, None, false, 900.0, cx).name);
    assert_eq!(name_a, "devbox");
    assert_eq!(name_b, this_mac());

    // Disconnect: a comes home, nothing is held, both hide.
    let registry = machines(cx);
    cx.update(|cx| registry.update(cx, |r, cx| r.disconnect(HOST, cx)));
    cx.run_until_parked();
    for w in [a, b] {
        draw(cx, w);
        assert!(!drawn(cx, w, "machine-switcher"), "gone again");
        assert_eq!(first_x(cx, w), tab_bar::LEAD_X);
    }
    assert_eq!(machine_of(cx, a), MachineId::Local);
}

/// In macOS full screen there are no traffic lights to start after: the
/// switcher is in line with the sidebar's rows, and so is the first tab while
/// there is none.
#[gpui::test]
fn in_full_screen_the_switcher_lines_up_with_the_sidebars_rows(cx: &mut TestAppContext) {
    let (_f, far, a) = local(cx, "sw-full-screen");
    hold(cx, &far);
    draw(cx, a);
    let windowed = vcx(cx, a).update(|window, _| window.viewport_size());
    let before = bounds_in(cx, a, "machine-switcher").unwrap();
    crate::platform::full_screen::toggle(&mut vcx(cx, a), gpui::size(px(1710.0), px(1073.0)));
    let button = bounds_in(cx, a, "machine-switcher").unwrap();
    let rows = bounds_in(cx, a, "sidebar-nav-Orchestrator").unwrap().left();
    let full = crate::keys::MAC;
    assert_eq!(button.left(), if full { rows } else { before.left() });
    assert_eq!(first_x(cx, a), button.right().as_f32() + crate::views::machine_switcher::TRAIL);

    let registry = machines(cx);
    cx.update(|cx| registry.update(cx, |r, cx| r.disconnect(HOST, cx)));
    cx.run_until_parked();
    let pill = bounds_in(cx, a, "tab-pill-alpha").unwrap().left();
    assert_eq!(pill, if full { rows } else { px(tab_bar::LEAD_X + tab_bar::SLOT_PAD) });

    hold(cx, &far);
    crate::platform::full_screen::toggle(&mut vcx(cx, a), windowed);
    assert_eq!(bounds_in(cx, a, "machine-switcher"), Some(before));
}

#[gpui::test]
fn the_switcher_menu_lists_local_then_remotes_by_recency(cx: &mut TestAppContext) {
    let (_f, far, a) = local(cx, "sw-menu");
    let _recents = recents(cx, &far, "menu", &["mac2", HOST, "win1"]);
    hold(cx, &far);
    // devbox red (its far daemon stopped): still in its recency place.
    let registry = machines(cx);
    cx.update(|cx| registry.update(cx, |r, cx| r.fail_now(HOST, RemoteError::DaemonStopped { host: HOST.into() }, cx)));
    click(cx, a, "machine-switcher");
    assert!(menu_open(cx, a));
    assert!(drawn(cx, a, "machine-menu"));
    assert_eq!(menu_names(cx, a), [this_mac(), "mac2", "devbox", "win1"]);
    assert_eq!(highlight(cx, a), None, "a click lights nothing");
    // Headers, the window's check, Connect to remote.
    for s in ["machine-menu-local", "machine-menu-remotes", "machine-row-0-check", "machine-menu-connect"] {
        assert!(drawn(cx, a, s), "{s}");
    }
    assert!(!drawn(cx, a, "machine-row-2-check"));
    // The dots: This Mac green, devbox red, the recents hollow.
    let dots = read(cx, a, |w, cx| {
        let p = w.switcher_props(1.0, Some(1.0), false, 900.0, cx);
        p.menu.unwrap().rows.iter().map(|r| r.dot).collect::<Vec<_>>()
    });
    use shelbi_app::launch::machines::Dot;
    assert_eq!(dots, [Dot::Green, Dot::Hollow, Dot::Red, Dot::Hollow]);
    // The menu hangs 4pt under the button, left edges aligned, 236 wide.
    let button = bounds_in(cx, a, "machine-switcher").unwrap();
    let menu = bounds_in(cx, a, "machine-menu").unwrap();
    assert_eq!(menu.left(), button.left());
    assert_eq!(menu.top(), button.bottom() + px(4.0));
    assert_eq!(menu.size.width, px(crate::views::machine_switcher::MENU_W));
    let row = bounds_in(cx, a, "machine-row-1").unwrap();
    assert_eq!(row.size.height, px(crate::views::machine_switcher::ROW_H));
    // A press outside closes it.
    let outside = bounds_in(cx, a, "tab-bar-drag-end").unwrap().center();
    vcx(cx, a).simulate_click(outside, Modifiers::none());
    cx.run_until_parked();
    assert!(!menu_open(cx, a));
}

#[gpui::test]
fn keyboard_drives_the_switcher_menu(cx: &mut TestAppContext) {
    let (_f, far, a) = local(cx, "sw-keys");
    let _recents = recents(cx, &far, "keys", &[HOST, "dev2", "win1"]);
    hold(cx, &far);
    draw(cx, a);
    // Focus the button (it's a tab stop before the tabs), then Return opens
    // the menu with the window's machine lit.
    update(cx, a, |w, window, cx| w.switcher_focus.focus(window, cx));
    draw(cx, a);
    assert!(drawn(cx, a, "machine-switcher-focus"), "the focus ring");
    keys(cx, a, "enter");
    assert!(menu_open(cx, a));
    assert_eq!(highlight(cx, a), Some(MenuItem::Machine(0)));
    // ↓/↑ over the rows and Connect, wrapping.
    keys(cx, a, "down");
    assert_eq!(highlight(cx, a), Some(MenuItem::Machine(1)));
    keys(cx, a, "up up");
    assert_eq!(highlight(cx, a), Some(MenuItem::Connect), "wraps past the top to Connect to remote");
    keys(cx, a, "down");
    assert_eq!(highlight(cx, a), Some(MenuItem::Machine(0)));
    // Type-ahead.
    keys(cx, a, "d");
    assert_eq!(highlight(cx, a), Some(MenuItem::Machine(1)), "devbox");
    keys(cx, a, "d");
    assert_eq!(highlight(cx, a), Some(MenuItem::Machine(2)), "then dev2");
    keys(cx, a, "w");
    assert_eq!(highlight(cx, a), Some(MenuItem::Machine(3)), "win1");
    // Esc closes it, and the keys are back where they were.
    keys(cx, a, "escape");
    assert!(!menu_open(cx, a));
    assert!(read(cx, a, |w, _| w.switcher.focus_before.is_none()));
    // Space opens it again; → opens the lit row's menu, ↓ and Return run
    // its action (Disconnect, devbox being held), ← or Esc would close it.
    update(cx, a, |w, window, cx| w.switcher_focus.focus(window, cx));
    keys(cx, a, "space");
    assert!(menu_open(cx, a));
    keys(cx, a, "d right");
    assert!(read(cx, a, |w, _| w.switcher.row_menu_open()));
    assert!(drawn(cx, a, "machine-row-menu"));
    keys(cx, a, "left");
    assert!(!read(cx, a, |w, _| w.switcher.row_menu_open()));
    keys(cx, a, "right down");
    assert_eq!(read(cx, a, |w, _| w.switcher.row_menu_action()), Some(RowAction::Disconnect));
    keys(cx, a, "enter");
    assert!(!menu_open(cx, a));
    assert_eq!(status_of(cx, &far), MachineStatus::Recent, "disconnected from the keys");
    // Return picks: on a held devbox, the window goes there.
    hold(cx, &far);
    update(cx, a, |w, window, cx| w.switcher_focus.focus(window, cx));
    keys(cx, a, "enter d enter");
    assert!(!menu_open(cx, a));
    assert_eq!(machine_of(cx, a), devbox());
    // And back home from the keys.
    update(cx, a, |w, window, cx| w.switcher_focus.focus(window, cx));
    keys(cx, a, "enter");
    assert_eq!(highlight(cx, a), Some(MenuItem::Machine(1)), "devbox lit: the window's machine");
    keys(cx, a, "up enter");
    assert_eq!(machine_of(cx, a), MachineId::Local);
    // Connect to remote from the keys opens the Connect dialog.
    update(cx, a, |w, window, cx| w.switcher_focus.focus(window, cx));
    keys(cx, a, "enter up enter");
    assert!(!menu_open(cx, a));
    assert!(read(cx, a, |w, _| w.connect.is_some()), "the Connect dialog");
}

#[gpui::test]
fn a_hollow_pick_connects_then_switches(cx: &mut TestAppContext) {
    let (_f, far, a) = local(cx, "sw-hollow");
    let _recents = recents(cx, &far, "hollow", &[HOST]);
    // Something else is held, so the switcher is up (devbox itself is only
    // a recent: hollow).
    let other = far.another("sw-hollow-2", "mac2", "web");
    hold(cx, &other);
    assert_eq!(status_of(cx, &far), MachineStatus::Recent);
    let connects = reg(cx, |r| r.connects(HOST));
    click(cx, a, "machine-switcher");
    // mac2 first: held and not yet remembered, it's the newest.
    assert_eq!(menu_names(cx, a), [this_mac(), "mac2", "devbox"]);
    // The pick moves the window at once (its machine screen says it's
    // connecting) while the connect runs.
    cx.update(|cx| {
        a.update(cx, |w, window, cx| w.sidebar_event(SidebarEvent::PickMachine(devbox()), window, cx))
            .unwrap()
    });
    assert_eq!(machine_of(cx, a), devbox(), "switched on the pick");
    assert_eq!(status_of(cx, &far), MachineStatus::Connecting);
    assert_eq!(reg(cx, |r| r.connects(HOST)), connects + 1, "one machine connect");
    cx.run_until_parked();
    draw(cx, a);
    assert_eq!(status_of(cx, &far), MachineStatus::Connected);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key())), "lands on the far project");
    assert!(!menu_open(cx, a));
    let name = read(cx, a, |w, cx| w.switcher_props(1.0, None, false, 900.0, cx).name);
    assert_eq!(name, "devbox");
}

#[gpui::test]
fn a_hollow_pick_that_fails_is_red_while_the_window_is_on_it(cx: &mut TestAppContext) {
    let (_f, far, a) = local(cx, "sw-hollow-red");
    let _recents = recents(cx, &far, "hollow-red", &[HOST]);
    let other = far.another("sw-hollow-red-2", "mac2", "web");
    hold(cx, &other);
    // devbox can't be reached.
    far.drop_link();
    update(cx, a, |w, window, cx| w.pick_from_switcher(devbox(), window, cx));
    draw(cx, a);
    assert_eq!(machine_of(cx, a), devbox());
    let status = status_of(cx, &far);
    assert!(matches!(status, MachineStatus::Error(_)), "red while the window is on it: {status:?} on {:?}", machine_of(cx, a));
    assert!(drawn(cx, a, "machine-screen"));
    // Home again: a machine that never connected drops back to a recent.
    update(cx, a, |w, window, cx| w.pick_from_switcher(MachineId::Local, window, cx));
    cx.run_until_parked();
    assert_eq!(status_of(cx, &far), MachineStatus::Recent, "hollow once left");
}

#[gpui::test]
fn a_red_pick_switches_and_retries(cx: &mut TestAppContext) {
    let (f, far, a) = local(cx, "sw-red");
    let clock = watch_with_clock(cx);
    // Window b is on devbox; its daemon stops and the link drops with it:
    // the watch finds it stopped, red.
    let b = open_at(cx, &f, "alpha", 1, frame(1000.0, 0.0), &["alpha"]);
    open_far_in(cx, &far, b);
    far.remote.set_stopped(HOST, true);
    far.drop_link();
    far.restore_link();
    tick(cx, &clock, 1);
    assert!(matches!(status_of(cx, &far), MachineStatus::Error(_)));
    // Window a picks it: it switches there and tries again at once.
    click(cx, a, "machine-switcher");
    let row = read(cx, a, |w, _| w.switcher.rows().iter().position(|r| r.id == devbox()));
    assert_eq!(row, Some(1));
    let probes = reg(cx, |r| r.probes(HOST));
    // Still stopped: red again, both windows on it, the menu closed.
    click(cx, a, "machine-row-1");
    assert_eq!(machine_of(cx, a), devbox(), "switched");
    assert!(!menu_open(cx, a));
    assert_eq!(reg(cx, |r| r.probes(HOST)), probes + 1, "tried again at once");
    assert!(matches!(status_of(cx, &far), MachineStatus::Error(_)));
    // Started again outside the app: a pick from b (already on it) changes
    // nothing; a's next pick of it tries again and it's green.
    far.remote.set_stopped(HOST, false);
    update(cx, b, |w, window, cx| w.pick_from_switcher(devbox(), window, cx));
    assert_eq!(reg(cx, |r| r.probes(HOST)), probes + 1, "the window's own machine: no retry");
    update(cx, a, |w, window, cx| w.pick_from_switcher(MachineId::Local, window, cx));
    update(cx, a, |w, window, cx| w.pick_from_switcher(devbox(), window, cx));
    cx.run_until_parked();
    assert_eq!(status_of(cx, &far), MachineStatus::Connected, "green");
    assert_eq!(machine_of(cx, a), devbox());
}

#[gpui::test]
fn the_switcher_waits_for_its_menu_to_close_before_hiding(cx: &mut TestAppContext) {
    let (_f, far, a) = local(cx, "sw-wait");
    hold(cx, &far);
    click(cx, a, "machine-switcher");
    assert!(menu_open(cx, a));
    // devbox let go elsewhere (nothing is held now): the switcher stays
    // while its menu is open.
    let registry = machines(cx);
    cx.update(|cx| registry.update(cx, |r, cx| r.disconnect(HOST, cx)));
    cx.run_until_parked();
    draw(cx, a);
    assert!(drawn(cx, a, "machine-switcher"), "kept under its open menu");
    assert!(drawn(cx, a, "machine-menu"));
    // Closed: it goes (Reduce Motion: at once), the tabs back at the lead.
    keys(cx, a, "escape");
    draw(cx, a);
    assert!(!drawn(cx, a, "machine-switcher"));
    assert_eq!(first_x(cx, a), tab_bar::LEAD_X);
}

#[gpui::test]
fn the_switcher_slides_in_and_out_with_motion(cx: &mut TestAppContext) {
    use std::cell::Cell;
    use std::time::Instant;
    let (_f, far, a) = local(cx, "sw-slide");
    let now = Rc::new(Cell::new(Instant::now()));
    let clock = now.clone();
    update(cx, a, move |w, _, _| {
        w.reduce_motion = Rc::new(|| false);
        w.clock = Rc::new(move || clock.get());
    });
    draw(cx, a);
    let at_rest = first_x(cx, a);
    hold(cx, &far);
    draw(cx, a);
    assert_eq!(first_x(cx, a), at_rest, "the slide starts where the tabs are");
    now.set(now.get() + crate::theme::motion::TAB_MORPH / 4);
    draw(cx, a);
    let mid = first_x(cx, a);
    assert!(mid > at_rest, "on its way in: {mid}");
    now.set(now.get() + crate::theme::motion::TAB_MORPH);
    draw(cx, a);
    draw(cx, a);
    let full = first_x(cx, a);
    assert!(full > mid, "{full} > {mid}");
    let button = bounds_in(cx, a, "machine-switcher").unwrap();
    assert_eq!(full, button.right().as_f32() + crate::views::machine_switcher::TRAIL, "all the way in");
    // And out the same way once nothing is held.
    let registry = machines(cx);
    cx.update(|cx| registry.update(cx, |r, cx| r.disconnect(HOST, cx)));
    cx.run_until_parked();
    draw(cx, a);
    now.set(now.get() + crate::theme::motion::TAB_MORPH / 4);
    draw(cx, a);
    let leaving = first_x(cx, a);
    assert!(leaving > at_rest && leaving < full, "on its way out: {leaving}");
    now.set(now.get() + crate::theme::motion::TAB_MORPH);
    draw(cx, a);
    assert_eq!(first_x(cx, a), at_rest);
    assert!(!drawn(cx, a, "machine-switcher"));
}

#[gpui::test]
fn a_rows_menu_removes_a_recent_and_opens_a_new_window(cx: &mut TestAppContext) {
    let (_f, far, a) = local(cx, "sw-row-menu");
    let file = recents(cx, &far, "row-menu", &[HOST, "win1"]);
    let other = far.another("sw-row-menu-2", "mac2", "web");
    hold(cx, &other);
    click(cx, a, "machine-switcher");
    assert_eq!(menu_names(cx, a), [this_mac(), "mac2", "devbox", "win1"]);
    // win1 isn't held: Remove from Recents, and it's gone for good.
    right_click(cx, a, "machine-row-3");
    assert!(drawn(cx, a, "machine-row-menu"));
    assert!(drawn(cx, a, "machine-row-menu-forget"));
    assert!(!drawn(cx, a, "machine-row-menu-disconnect"));
    click(cx, a, "machine-row-menu-forget");
    assert!(menu_open(cx, a), "the menu stays, without the row");
    assert_eq!(menu_names(cx, a), [this_mac(), "mac2", "devbox"]);
    let hosts: Vec<String> = RecentRemotes::at(&file.file).machines().into_iter().map(|m| m.host).collect();
    assert_eq!(hosts, [HOST]);
    // mac2 is held: Disconnect is offered, not Remove.
    right_click(cx, a, "machine-row-1");
    assert!(drawn(cx, a, "machine-row-menu-disconnect"));
    assert!(!drawn(cx, a, "machine-row-menu-forget"));
    // Open in New Window on This Mac: a second window, on This Mac.
    update(cx, a, |w, _, _| w.switcher.close_row_menu());
    let count = cx.update(|cx| cx.global::<Shell>().windows.len());
    update(cx, a, |w, window, cx| {
        w.machine_row_action(MachineId::Local, RowAction::OpenInNewWindow, window, cx)
    });
    cx.run_until_parked();
    let windows = cx.update(|cx| cx.global::<Shell>().windows.iter().map(|w| w.handle).collect::<Vec<_>>());
    assert_eq!(windows.len(), count + 1);
    assert_eq!(machine_of(cx, *windows.last().unwrap()), MachineId::Local);
    assert!(!menu_open(cx, a));
    // And on devbox: a window there, connecting it.
    update(cx, a, |w, window, cx| w.machine_row_action(devbox(), RowAction::OpenInNewWindow, window, cx));
    cx.run_until_parked();
    let last = cx.update(|cx| cx.global::<Shell>().windows.last().unwrap().handle);
    assert_eq!(machine_of(cx, last), devbox());
    assert_eq!(status_of(cx, &far), MachineStatus::Connected);
}

#[gpui::test]
fn a_narrow_window_drops_the_name_and_a_long_one_truncates(cx: &mut TestAppContext) {
    let (_f, far, a) = local(cx, "sw-narrow");
    hold(cx, &far);
    draw(cx, a);
    assert!(drawn(cx, a, "machine-switcher-name"));
    let name: Pixels = bounds_in(cx, a, "machine-switcher-name").unwrap().size.width;
    assert!(name <= px(crate::views::machine_switcher::NAME_MAX_W));
    let narrow = read(cx, a, |w, cx| w.switcher_props(1.0, None, false, 400.0, cx).narrow);
    assert!(narrow, "below 480pt the name goes");
    let wide = read(cx, a, |w, cx| w.switcher_props(1.0, None, false, 900.0, cx).narrow);
    assert!(!wide);
}

/// The palette's entry ids as the window lists them now.
fn palette_ids(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> Vec<String> {
    draw(cx, h);
    read(cx, h, |w, cx| w.palette_entries(cx).into_iter().map(|e| e.id).collect())
}

/// Run the palette entry `id` as its Enter does.
fn run_palette(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, id: &str) {
    let entry = read(cx, h, |w, cx| w.palette_entries(cx).into_iter().find(|e| e.id == id))
        .unwrap_or_else(|| panic!("the palette lists {id}"));
    update(cx, h, |w, window, cx| w.apply_overlay_event(OverlayEvent::RunEntry(entry), window, cx));
    cx.run_until_parked();
    draw(cx, h);
}

/// View ▸ Switch Machine…, when the menu bar has it: whether it's enabled.
fn switch_machine_item(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> Option<bool> {
    draw(cx, h);
    read(cx, h, |w, _| {
        let tree = menus::tree::build(&w.command_model(), &w.keymaps, w.window_facts());
        let id = shelbi_app::command::SWITCH_MACHINE.to_string();
        tree.items()
            .into_iter()
            .find(|i| i.action == menus::tree::MenuAction::Command(id.clone()))
            .map(|i| i.enabled)
    })
}

/// ⇧⌘M (Ctrl+Shift+M on Linux).
const SWITCH_MACHINE_KEYS: &str = if crate::keys::MAC { "cmd-shift-m" } else { "ctrl-shift-m" };

#[gpui::test]
fn the_palette_switches_and_disconnects_machines(cx: &mut TestAppContext) {
    let (_f, far, a) = local(cx, "sw-palette");
    let _recents = recents(cx, &far, "palette", &[HOST, "win1"]);
    // Commands run for real here (a test window only records them).
    update(cx, a, |w, window, cx| {
        w.tap = None;
        w.focus_handle.focus(window, cx);
    });

    // No remote held: no switcher, so neither Switch Machine… nor a machine
    // row, in the palette or the View menu, and ⇧⌘M goes on by.
    let ids = palette_ids(cx, a);
    assert!(!ids.iter().any(|id| id == "action:switch-machine" || id.starts_with("machine:")), "{ids:?}");
    assert_eq!(switch_machine_item(cx, a), None, "not in the View menu");
    keys(cx, a, SWITCH_MACHINE_KEYS);
    assert!(!menu_open(cx, a));

    // devbox held: Switch Machine…, Switch to each machine but this window's
    // own, and Disconnect from the held one.
    hold(cx, &far);
    let ids = palette_ids(cx, a);
    for id in ["action:switch-machine", "machine:switch:devbox", "machine:switch:win1", "machine:disconnect:devbox"] {
        assert!(ids.iter().any(|i| i == id), "{id} in {ids:?}");
    }
    for id in ["machine:switch-local", "machine:disconnect:win1"] {
        assert!(!ids.iter().any(|i| i == id), "{id} not in {ids:?}");
    }
    assert_eq!(switch_machine_item(cx, a), Some(true), "View ▸ Switch Machine…");
    let win1 = read(cx, a, |w, cx| w.palette_entries(cx).into_iter().find(|e| e.id == "machine:switch:win1"))
        .unwrap();
    assert_eq!(win1.subtitle.as_deref(), Some("Not connected: connect and switch"));

    // Switch Machine… opens the switcher's menu, This Mac lit; Esc closes it.
    run_palette(cx, a, "action:switch-machine");
    assert!(menu_open(cx, a));
    assert_eq!(highlight(cx, a), Some(MenuItem::Machine(0)));
    keys(cx, a, "escape");
    assert!(!menu_open(cx, a));
    // ⇧⌘M opens it, and closes it again.
    keys(cx, a, SWITCH_MACHINE_KEYS);
    assert!(menu_open(cx, a), "⇧⌘M opens the menu");
    keys(cx, a, SWITCH_MACHINE_KEYS);
    assert!(!menu_open(cx, a), "⇧⌘M closes it");

    // Switch to devbox: the window goes there, on its project, connecting
    // nothing new (it's held).
    let connects = reg(cx, |r| r.connects(HOST));
    run_palette(cx, a, "machine:switch:devbox");
    assert_eq!(machine_of(cx, a), devbox());
    assert!(read(cx, a, |w, _| w.shows_key(&far_key())), "lands on the far project");
    assert_eq!(reg(cx, |r| r.connects(HOST)), connects, "no new connect");
    // On devbox: Switch to This Mac, not to devbox; Switch Machine… still
    // runs (it's the way home).
    let ids = palette_ids(cx, a);
    assert!(ids.iter().any(|i| i == "machine:switch-local"), "{ids:?}");
    assert!(!ids.iter().any(|i| i == "machine:switch:devbox"), "{ids:?}");
    run_palette(cx, a, "action:switch-machine");
    assert!(menu_open(cx, a));
    keys(cx, a, "escape");
    run_palette(cx, a, "machine:switch-local");
    assert_eq!(machine_of(cx, a), MachineId::Local);

    // Disconnect from devbox, from a window on it: it goes home, devbox is
    // let go (hollow), the switcher hides and the commands go with it.
    run_palette(cx, a, "machine:switch:devbox");
    assert_eq!(machine_of(cx, a), devbox());
    run_palette(cx, a, "machine:disconnect:devbox");
    assert_eq!(machine_of(cx, a), MachineId::Local, "the window went home");
    assert_eq!(status_of(cx, &far), MachineStatus::Recent);
    assert!(!drawn(cx, a, "machine-switcher"));
    let ids = palette_ids(cx, a);
    assert!(!ids.iter().any(|id| id == "action:switch-machine" || id.starts_with("machine:")), "{ids:?}");
    assert_eq!(switch_machine_item(cx, a), None);
}

#[gpui::test]
fn an_offline_machine_says_so_held_or_not(cx: &mut TestAppContext) {
    let (_f, far, a) = local(cx, "sw-offline");
    let _recents = recents(cx, &far, "offline", &["mac2", HOST, "win1"]);
    hold(cx, &far);
    click(cx, a, "machine-switcher");
    let words = ["machine-row-1-offline", "machine-row-2-offline", "machine-row-3-offline"];
    assert!(words.iter().all(|w| !drawn(cx, a, w)), "without Tailscale no row has a word");

    // Tailscale says devbox and win1 are offline. devbox's link is up.
    let registry = machines(cx);
    let says = |cx: &mut TestAppContext, offline: &[(&str, i64)]| {
        cx.update(|cx| {
            registry.update(cx, |r, cx| {
                let file = crate::machine_registry::staged_tailnet(offline, &["mac2"], r.wall());
                r.stage_tailnet(Some(file), cx);
            })
        });
        draw(cx, a);
    };
    let said = |cx: &mut TestAppContext| -> Vec<(String, Option<String>)> {
        read(cx, a, |w, cx| {
            let menu = w.switcher_props(1.0, Some(1.0), false, 900.0, cx).menu.unwrap();
            menu.rows.into_iter().skip(1).map(|r| (r.said, r.offline)).collect()
        })
    };
    says(cx, &[(HOST, 2), ("win1", 72)]);
    assert_eq!(words.map(|w| drawn(cx, a, w)), [false, false, true]);
    assert_eq!(
        said(cx),
        [
            ("not connected".to_string(), None),
            ("connected".to_string(), None),
            ("offline, last seen 3d ago".to_string(), Some("Last seen 3d ago on Tailscale".to_string())),
        ]
    );

    // The link goes: devbox is red, with the word.
    cx.update(|cx| registry.update(cx, |r, cx| r.stage(HOST, Dot::Red, cx)));
    draw(cx, a);
    assert_eq!(words.map(|w| drawn(cx, a, w)), [false, true, true]);
    assert_eq!(said(cx)[1].0, "offline, last seen 2h ago");
    assert_eq!(
        reg(cx, |r| [r.dot(&devbox()), r.dot(&MachineId::Host("win1".into()))]),
        [Dot::Red, Dot::Hollow],
        "each dot means what it did"
    );
}

#[gpui::test]
fn the_selected_tabs_pill_stays_on_its_tab_as_the_switcher_moves_them(cx: &mut TestAppContext) {
    use std::cell::Cell;
    use std::time::{Duration, Instant};
    let (_f, far, a) = local(cx, "sw-pill");
    let now = Rc::new(Cell::new(Instant::now()));
    let clock = now.clone();
    update(cx, a, move |w, _, _| {
        w.reduce_motion = Rc::new(|| false);
        w.clock = Rc::new(move || clock.get());
    });
    let frames = |cx: &mut TestAppContext, n: u32| {
        for _ in 0..n {
            now.set(now.get() + Duration::from_millis(16));
            draw(cx, a);
        }
    };
    draw(cx, a);
    update(cx, a, |w, window, cx| w.switch_to("beta", window, cx));
    frames(cx, 2);
    assert!(drawn(cx, a, "tab-sliding-pill"), "a switch slides it");
    // The switcher comes in before the tabs.
    hold(cx, &far);
    draw(cx, a);
    assert!(!drawn(cx, a, "tab-sliding-pill"), "on its tab, which the switcher moves");
    frames(cx, 60);
    // Another machine's tabs are other tabs: nothing slides between them.
    cx.update(|cx| {
        a.update(cx, |w, window, cx| w.sidebar_event(SidebarEvent::PickMachine(devbox()), window, cx))
            .unwrap()
    });
    assert_eq!(machine_of(cx, a), devbox());
    assert!(!drawn(cx, a, "tab-sliding-pill"));
    assert!(read(cx, a, |w, _| w.shows_key(&far_key())));
}
