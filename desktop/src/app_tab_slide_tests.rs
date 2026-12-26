//! The selected tab's pill slides to the tab picked (`tab-selection-slide`),
//! as the sidebar's selection does, and is on its tab at once whenever the
//! tabs themselves move.
//!
//! The windows are `app_window_tests`'s, which switch for real, on a clock
//! run by hand.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{point, px, Bounds, Pixels, TestAppContext, WindowHandle};

use super::new_tab_tests::{click, launch_deps};
use super::window_tests::{
    bounds_in, draw, fixture, frame, move_to, open_at, press_and_start, release_at, shown, tabs_of, tearoff_fixture, update,
    Fixture,
};
use super::*;

/// A frame at 60Hz.
const FRAME: Duration = Duration::from_millis(16);
const PILL: &str = "tab-sliding-pill";

/// One window on `project` with `tabs`, its clock (and Reduce Motion) by hand.
struct Bar<'a> {
    cx: &'a mut TestAppContext,
    h: WindowHandle<ShelbiWindow>,
    now: Rc<Cell<Instant>>,
}

impl<'a> Bar<'a> {
    fn open(cx: &'a mut TestAppContext, project: &str, tabs: &[&str]) -> Bar<'a> {
        let f = fixture(cx);
        launch_deps(cx);
        Bar::on(cx, &f, project, tabs)
    }

    fn on(cx: &'a mut TestAppContext, f: &Fixture, project: &str, tabs: &[&str]) -> Bar<'a> {
        let h = open_at(cx, f, project, 0, frame(0.0, 0.0), tabs);
        let now = Rc::new(Cell::new(Instant::now()));
        let clock = now.clone();
        // One tab much wider than the others.
        cx.update(|cx| cx.global::<Catalog>().set_label("beta", "The Beta Project"));
        update(cx, h, move |w, _, _| {
            w.clock = Rc::new(move || clock.get());
            w.reduce_motion = Rc::new(|| false);
        });
        draw(cx, h);
        Bar { cx, h, now }
    }

    fn switch(&mut self, id: &str) {
        update(self.cx, self.h, |w, window, cx| w.switch_to(id, window, cx));
    }

    fn bounds(&mut self, selector: &'static str) -> Bounds<Pixels> {
        bounds_in(self.cx, self.h, selector).unwrap_or_else(|| panic!("{selector} is drawn"))
    }

    /// The pill, while it slides.
    fn pill(&mut self) -> Option<Bounds<Pixels>> {
        bounds_in(self.cx, self.h, PILL)
    }

    /// Draw `n` frames.
    fn frames(&mut self, n: u32) {
        for _ in 0..n {
            self.now.set(self.now.get() + FRAME);
            draw(self.cx, self.h);
        }
    }

    /// Draw until the pill has landed, within a second.
    fn land(&mut self) {
        self.frames(60);
        assert!(self.pill().is_none(), "landed: the tab draws it itself");
    }
}

#[track_caller]
fn assert_near(got: Bounds<Pixels>, want: Bounds<Pixels>, why: &str) {
    let off = |a: Pixels, b: Pixels| (a - b).abs() > px(1.0);
    assert!(
        !off(got.left(), want.left()) && !off(got.right(), want.right()) && !off(got.top(), want.top()) && !off(got.bottom(), want.bottom()),
        "{got:?} vs {want:?}: {why}"
    );
}

#[gpui::test]
fn the_pill_slides_to_the_tab_picked_and_takes_its_width(cx: &mut TestAppContext) {
    let mut b = Bar::open(cx, "alpha", &["alpha", "beta", "gamma"]);
    assert!(b.pill().is_none(), "at rest the tab draws its own");
    let (alpha, beta) = (b.bounds("tab-pill-alpha"), b.bounds("tab-pill-beta"));
    assert!(beta.size.width > alpha.size.width + px(20.0), "tabs of different widths");
    b.switch("beta");
    assert_eq!(shown(b.cx, b.h), "beta", "the switch doesn't wait for it");
    let start = b.pill().expect("the pill slides");
    assert_near(start, alpha, "from the old tab");
    b.frames(4);
    let mid = b.pill().expect("part-way");
    assert!(mid.left() > alpha.left() && mid.left() < beta.left(), "{mid:?}");
    assert!(mid.size.width > alpha.size.width && mid.size.width < beta.size.width, "{mid:?}");
    assert_eq!((mid.top(), mid.size.height), (alpha.top(), alpha.size.height), "level with the tabs");
    assert_eq!(b.bounds("tab-pill-beta"), beta, "no tab moves");
    b.land();
    assert_eq!(b.bounds("tab-pill-beta"), beta);
}

#[gpui::test]
fn the_pill_takes_longer_to_a_farther_tab(cx: &mut TestAppContext) {
    let mut b = Bar::open(cx, "alpha", &["alpha", "beta", "gamma"]);
    // How long it takes to reach `tab`, and how far that is.
    let mut slide = |id: &str, tab: &'static str| {
        let (from, end) = (b.now.get(), b.bounds(tab));
        let to = end.left();
        b.switch(id);
        let start = b.pill().expect("slides");
        let distance = (to - start.left()).as_f32();
        while b.pill().is_some_and(|pill| pill.left() < to) {
            b.now.set(b.now.get() + Duration::from_millis(4));
            draw(b.cx, b.h);
        }
        let took = b.now.get() - from;
        b.land();
        b.switch("alpha");
        b.land();
        println!("{id}: {distance:.0}pt in {}ms", took.as_millis());
        // The usual pace, not the card's.
        let usual = crate::theme::motion::arrival(start, end);
        assert!(took.abs_diff(usual) <= Duration::from_millis(6), "{id}: {took:?}, not {usual:?}");
        (distance, took)
    };
    let (near, soon) = slide("beta", "tab-pill-beta");
    let (far, late) = slide("gamma", "tab-pill-gamma");
    assert!(far > near + 50.0, "{far} vs {near}");
    assert!(late > soon + Duration::from_millis(15), "{late:?} for {far}pt, {soon:?} for {near}pt");
    assert!(late < Duration::from_millis(400), "{late:?}");
}

#[gpui::test]
fn a_switch_mid_slide_turns_the_pill_from_where_it_is(cx: &mut TestAppContext) {
    let mut b = Bar::open(cx, "alpha", &["alpha", "beta", "gamma"]);
    let alpha = b.bounds("tab-pill-alpha");
    b.switch("gamma");
    draw(b.cx, b.h);
    b.frames(4);
    let mid = b.pill().expect("on its way to gamma");
    b.switch("alpha");
    let turned = b.pill().expect("still sliding");
    assert_near(turned, mid, "no jump");
    // It keeps its speed, so it may carry on a little first.
    b.frames(8);
    let back = b.pill().expect("on its way back");
    assert!(back.left() < mid.left() && back.left() > alpha.left() - px(8.0), "{back:?}");
    b.land();
}

#[gpui::test]
fn closing_the_selected_tab_slides_the_pill_to_the_next(cx: &mut TestAppContext) {
    let mut b = Bar::open(cx, "beta", &["alpha", "beta", "gamma"]);
    let beta = b.bounds("tab-pill-beta");
    // Its right neighbor, which moves into its place: the pill shrinks to it.
    let close = |b: &mut Bar, id: &str| {
        update(b.cx, b.h, |w, window, cx| w.after_quit_project(ProjectKey::local(id), window, cx));
    };
    close(&mut b, "beta");
    let start = b.pill().expect("slides from the closed tab");
    assert_near(start, beta, "from where the closed tab was");
    b.land();
    let gamma = b.bounds("tab-pill-gamma");
    assert_eq!(gamma.left(), beta.left(), "gamma closed the gap");
    // The last tab: its left one.
    close(&mut b, "gamma");
    assert_near(b.pill().expect("slides left"), gamma, "from gamma's place");
    b.frames(4);
    let (mid, alpha) = (b.pill().expect("part-way"), b.bounds("tab-pill-alpha"));
    assert!(mid.left() < gamma.left() && mid.left() > alpha.left(), "{mid:?}");
    b.land();
}

#[gpui::test]
fn the_pill_lands_on_the_new_tab_and_leaves_it(cx: &mut TestAppContext) {
    let mut b = Bar::open(cx, "alpha", &["alpha", "beta"]);
    let alpha = b.bounds("tab-pill-alpha");
    click(b.cx, b.h, "tab-plus");
    assert_near(b.pill().expect("slides to the New tab"), alpha, "from alpha");
    // The slot widens under it, and it lands without a jump.
    let mut last = alpha;
    loop {
        b.frames(1);
        let Some(pill) = b.pill() else { break };
        last = pill;
    }
    let new_tab = b.bounds("tab-pill-new-tab");
    assert_near(last, new_tab, "the last of the slide is the tab's own place");
    b.land();
    let new_tab = b.bounds("tab-pill-new-tab");

    click(b.cx, b.h, "tab-close-new-tab");
    assert_eq!(shown(b.cx, b.h), "beta");
    assert_near(b.pill().expect("slides off it"), new_tab, "from the New tab");
    b.land();

    // A project opened from the New tab takes its place, the pill with it.
    click(b.cx, b.h, "tab-plus");
    b.land();
    let new_tab = b.bounds("tab-pill-new-tab");
    b.switch("gamma");
    assert_eq!(tabs_of(b.cx, b.h), ["alpha", "beta", "gamma"]);
    let start = b.pill().expect("slides to a tab that wasn't there");
    assert_near(start, new_tab, "from the New tab");
    b.land();
}

#[gpui::test]
fn a_project_with_no_tab_yet_is_slid_to(cx: &mut TestAppContext) {
    let mut b = Bar::open(cx, "alpha", &["alpha", "beta"]);
    let alpha = b.bounds("tab-pill-alpha");
    b.switch("gamma");
    assert_near(b.pill().expect("slides"), alpha, "from alpha");
    b.frames(4);
    let (mid, gamma) = (b.pill().expect("part-way"), b.bounds("tab-pill-gamma"));
    assert!(mid.left() > alpha.left() && mid.left() < gamma.left(), "{mid:?}");
    b.land();
}

#[gpui::test]
fn a_slow_frame_holds_the_slide_up_instead_of_skipping_it(cx: &mut TestAppContext) {
    let mut b = Bar::open(cx, "alpha", &["alpha", "beta", "gamma"]);
    b.switch("gamma");
    draw(b.cx, b.h);
    // The new project's main area took this long to build.
    b.now.set(b.now.get() + Duration::from_millis(400));
    let (pill, gamma) = (b.pill().expect("still to play"), b.bounds("tab-pill-gamma"));
    assert!(pill.left() < gamma.left() - px(20.0), "{pill:?}");
    b.land();
}

#[gpui::test]
fn reduce_motion_puts_the_pill_on_the_tab_at_once(cx: &mut TestAppContext) {
    let mut b = Bar::open(cx, "alpha", &["alpha", "beta"]);
    update(b.cx, b.h, |w, _, _| w.reduce_motion = Rc::new(|| true));
    b.switch("beta");
    assert!(b.pill().is_none());
    click(b.cx, b.h, "tab-plus");
    assert!(b.pill().is_none(), "nor to the New tab");
    // Turned on mid-slide, it lands.
    update(b.cx, b.h, |w, _, _| w.reduce_motion = Rc::new(|| false));
    b.switch("alpha");
    assert!(b.pill().is_some());
    update(b.cx, b.h, |w, _, _| w.reduce_motion = Rc::new(|| true));
    assert!(b.pill().is_none());
}

#[gpui::test]
fn the_sidebar_moving_the_tabs_lands_the_pill(cx: &mut TestAppContext) {
    let mut b = Bar::open(cx, "alpha", &["alpha", "beta", "gamma"]);
    // Mid-slide.
    b.switch("gamma");
    draw(b.cx, b.h);
    b.frames(2);
    assert!(b.pill().is_some());
    update(b.cx, b.h, |w, _, cx| w.toggle_sidebar(cx));
    assert!(b.pill().is_none(), "on its tab, which is moving");
    // A switch while they move.
    b.frames(3);
    b.switch("alpha");
    assert!(b.pill().is_none());
    b.frames(60);
    // At rest where the toggle put them, it slides again.
    let alpha = b.bounds("tab-pill-alpha");
    b.switch("beta");
    assert_near(b.pill().expect("slides"), alpha, "from where alpha is now");
    // Anything else that moves the strip lands it too.
    update(b.cx, b.h, |w, _, _| w.tab_reorder.layout.borrow_mut().first_x += 12.0);
    assert!(b.pill().is_none());
}

#[gpui::test]
fn a_tab_drag_lands_the_pill(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha", "beta", "gamma"]);
    let mut b = Bar::on(cx, &f, "alpha", &["alpha", "beta", "gamma"]);
    b.switch("gamma");
    draw(b.cx, b.h);
    b.frames(2);
    assert!(b.pill().is_some());
    // The selected tab, dragged before alpha while its pill is on its way.
    press_and_start(b.cx, b.h, "tab-gamma");
    assert!(b.pill().is_none(), "the ghost has it");
    let first = b.bounds("tab-alpha");
    let to = point(first.left() + px(6.0), first.center().y);
    move_to(b.cx, b.h, to);
    b.frames(20);
    release_at(b.cx, b.h, to);
    assert_eq!(tabs_of(b.cx, b.h), ["gamma", "alpha", "beta"]);
    assert!(b.pill().is_none(), "it settles with its tab");
    b.frames(60);
    assert!(b.pill().is_none());
}

#[gpui::test]
fn a_tab_moved_between_windows_never_slides_the_pill(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha", "beta", "gamma"]);
    let other = open_at(cx, &f, "gamma", 1, frame(1000.0, 0.0), &["gamma"]);
    let mut b = Bar::on(cx, &f, "alpha", &["alpha", "beta"]);
    let clock = b.now.clone();
    update(b.cx, other, move |w, _, _| {
        w.clock = Rc::new(move || clock.get());
        w.reduce_motion = Rc::new(|| false);
    });
    draw(b.cx, other);
    let (from, to) = (b.h.window_id(), other.window_id());
    b.cx.update(|cx| super::tab_tearoff_host::move_tab_to("alpha".into(), from, Some(to), cx));
    b.cx.run_until_parked();
    assert_eq!((shown(b.cx, b.h), shown(b.cx, other)), ("beta".into(), "alpha".into()));
    assert!(b.pill().is_none(), "on the tab left behind");
    assert!(bounds_in(b.cx, other, PILL).is_none(), "on the tab that came");
}
