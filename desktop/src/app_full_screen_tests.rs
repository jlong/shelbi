//! macOS full screen has no traffic lights: every title bar drops the room it
//! keeps for them, and takes it back with them (`sidebar::full_screen`).
//! Linux and Windows draw the same bar either way, which the same tests check
//! there.

use gpui::{point, px, Bounds, Pixels, Size, TestAppContext};

use super::smoke::Harness;
use super::tabs_tests::{bounds, drag_tab, drawn, open, release};
use super::window_tests::{
    bounds_in, draw, frame, frame_of, move_to, open_at, over, press_and_start, release_at, tabs_of, tearoff_fixture, vcx,
};
use super::*;
use crate::keys::MAC;
use crate::platform::full_screen::toggle;

const SCREEN: Size<Pixels> = Size { width: px(1710.0), height: px(1073.0) };

fn viewport(h: &mut Harness) -> Size<Pixels> {
    h.cx.update(|window, _| window.viewport_size())
}

fn order(h: &Harness) -> Vec<String> {
    h.window.read_with(&h.cx, |w, _| w.tabs.order().to_vec())
}

/// Where the sidebar's rows start, as it draws them.
fn rows_left(h: &mut Harness) -> Pixels {
    bounds(h, "sidebar-nav-Orchestrator").left()
}

#[gpui::test]
fn in_full_screen_the_first_tab_lines_up_with_the_sidebars_rows(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta"], &[]);
    let windowed = viewport(&mut h);
    let parts = ["tab-pill-alpha", "tab-pill-beta", "tab-plus", "tab-bar-drag-lead", "tab-bar-drag-top"];
    let before: Vec<Bounds<Pixels>> = parts.iter().map(|p| bounds(&mut h, p)).collect();
    assert_eq!(before[0].left(), px(tab_bar::LEAD_X + tab_bar::SLOT_PAD));

    toggle(&mut h.cx, SCREEN);
    let pill = bounds(&mut h, "tab-pill-alpha");
    if !MAC {
        assert_eq!(pill, before[0], "the same bar in full screen");
        return;
    }
    assert_eq!(pill.left(), rows_left(&mut h));
    assert_eq!(pill.size, before[0].size);
    // The bar's window-moving room goes up to the tab's slot, and over the
    // tabs from there, as before.
    let (lead, top) = (bounds(&mut h, "tab-bar-drag-lead"), bounds(&mut h, "tab-bar-drag-top"));
    let slot = bounds(&mut h, "tab-alpha");
    assert_eq!((lead.left(), lead.right(), top.left()), (px(0.0), slot.left(), slot.left()));
    crate::elements::window_controls::test_log::assert_clear(&mut h.cx, &["tab-alpha", "tab-beta", "tab-plus"]);

    // And back: as it was, clear of the lights.
    toggle(&mut h.cx, windowed);
    let after: Vec<Bounds<Pixels>> = parts.iter().map(|p| bounds(&mut h, p)).collect();
    assert_eq!(after, before);
    assert!(after[0].left() > px(sidebar::TRAFFIC_LIGHTS_RIGHT));
}

#[gpui::test]
fn with_the_sidebar_hidden_its_toggle_lines_up_there_instead(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta"], &[]);
    let windowed = viewport(&mut h);
    let rows = rows_left(&mut h);
    h.click_selector("sidebar-toggle");
    assert!(!drawn(&mut h, "sidebar"));
    let before = bounds(&mut h, "tab-bar-sidebar");
    assert_eq!(before.left(), px(tab_bar::LEAD_X));

    toggle(&mut h.cx, SCREEN);
    let button = bounds(&mut h, "tab-bar-sidebar");
    assert_eq!(button.left(), if MAC { rows } else { before.left() });
    assert_eq!(bounds(&mut h, "tab-pill-alpha").left(), button.right() + px(8.0), "the tabs after it, as ever");

    // Shown again while in full screen, the tab takes its place.
    h.click_selector("tab-bar-sidebar");
    let pill = bounds(&mut h, "tab-pill-alpha").left();
    assert_eq!(pill, if MAC { rows } else { px(tab_bar::LEAD_X + tab_bar::SLOT_PAD) });

    h.click_selector("sidebar-toggle");
    toggle(&mut h.cx, windowed);
    assert_eq!(bounds(&mut h, "tab-bar-sidebar"), before);
}

#[gpui::test]
fn a_window_as_large_as_the_screen_keeps_the_room(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha"], &[]);
    let before = bounds(&mut h, "tab-pill-alpha");
    // Zoomed: the size alone says nothing.
    h.cx.simulate_resize(SCREEN);
    assert_eq!(bounds(&mut h, "tab-pill-alpha"), before);
}

#[gpui::test]
fn tabs_reorder_in_full_screen(cx: &mut TestAppContext) {
    let mut h = open(cx, &["alpha", "beta", "gamma"], &[]);
    toggle(&mut h.cx, SCREEN);
    // Past the middle of beta: after it. With the lights' room still counted
    // it would be short of it.
    let beta = bounds(&mut h, "tab-beta");
    let to = point(beta.center().x + px(4.0), beta.center().y);
    drag_tab(&mut h, "tab-alpha", to);
    release(&mut h, to);
    assert_eq!(order(&h), ["beta", "alpha", "gamma"]);
    let first = bounds(&mut h, "tab-pill-beta").left();
    assert_eq!(first, if MAC { rows_left(&mut h) } else { px(tab_bar::LEAD_X + tab_bar::SLOT_PAD) });
}

#[gpui::test]
fn a_tab_torn_off_in_full_screen_lands_under_the_pointer(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha", "beta"]);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha", "beta"]);
    // At its own size: AppKit says what a full screen window's was before,
    // which the new one gets, and a test window doesn't.
    toggle(&mut vcx(cx, a), gpui::size(px(900.0), px(700.0)));
    let beta = bounds_in(cx, a, "tab-beta").unwrap();
    let grab = press_and_start(cx, a, "tab-beta") - beta.origin;
    let away = point(px(600.0), px(52.0 + 260.0));
    move_to(cx, a, away);
    assert_eq!(over(cx), Some(None), "torn off");
    release_at(cx, a, away);

    // The new window isn't in full screen: its tab is past its lights, and
    // that is what goes under the pointer.
    let b = cx.update(|cx| cx.global::<Shell>().windows[1].handle);
    assert_eq!((tabs_of(cx, a), tabs_of(cx, b)), (vec!["alpha".to_string()], vec!["beta".to_string()]));
    let tab = bounds_in(cx, b, "tab-beta").unwrap();
    assert_eq!(tab.left(), px(tab_bar::LEAD_X));
    let at = frame_of(cx, b);
    assert_eq!(point(px(at.x), px(at.y)) + tab.origin + grab, away + point(px(0.0), tab.top()));
}

#[gpui::test]
fn a_full_screen_windows_only_tab_torn_off_leaves_the_window_alone(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    toggle(&mut vcx(cx, a), SCREEN);
    crate::platform::screen::test_log::take();
    press_and_start(cx, a, "tab-alpha");
    let away = point(px(700.0), px(600.0));
    move_to(cx, a, away);
    release_at(cx, a, away);
    assert_eq!(tabs_of(cx, a), ["alpha"]);
    let moves = crate::platform::screen::test_log::take();
    assert_eq!(moves.is_empty(), MAC, "a full screen window has nowhere to go: {moves:?}");
}

#[gpui::test]
fn a_tab_is_never_dropped_into_a_window_nobody_can_see(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha", "beta", "gamma"]);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha", "beta"]);
    let b = open_at(cx, &f, "gamma", 1, frame(1000.0, 0.0), &["gamma"]);
    draw(cx, b);
    let to = point(px(1400.0), px(20.0));
    press_and_start(cx, a, "tab-beta");
    move_to(cx, a, to);
    assert_eq!(over(cx), Some(Some(b.window_id())), "a window on screen takes it");
    // The same window on another Space (its own full screen, say).
    vcx(cx, b).simulate_visibility_change(gpui::WindowVisibility::Hidden);
    move_to(cx, a, to + point(px(1.0), px(0.0)));
    assert_eq!(over(cx), Some(None), "torn off");
    release_at(cx, a, to);
    assert_eq!(tabs_of(cx, b), ["gamma"]);
}
