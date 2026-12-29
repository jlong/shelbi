//! The card slides to the region the keyboard went to (`pane-focus-slide`),
//! and is on its region at once when what the window shows changed instead.
//!
//! The windows are the pane tests' ones, on a clock run by hand. What a frame
//! shows is read off what it painted, at points all over the window.

use std::cell::Cell;
use std::time::Instant;

use gpui::{Hsla, Point, WindowAppearance};
use shelbi_app::panes::Direction;
use shelbi_app::theme::resolve::ClientTheme;
use shelbi_app::theme::ThemePreference;

use super::super::window_tests::{click_in, draw_only, move_to};
use super::*;
use crate::theme::card::{self, EDGE, RADIUS, TOP};

/// A frame at 60Hz.
const FRAME: Duration = Duration::from_millis(16);

struct Rig<'a> {
    cx: &'a mut TestAppContext,
    _f: Fixture,
    h: WindowHandle<ShelbiWindow>,
    state: Arc<State>,
    now: Rc<Cell<Instant>>,
}

/// A change of focus, and what it is called or goes to.
type Move = (&'static str, fn(&mut Rig));

impl<'a> Rig<'a> {
    /// A window with one pane, the main area focused.
    fn open(cx: &'a mut TestAppContext) -> Rig<'a> {
        // Some pages read on threads of their own.
        cx.executor().allow_parking();
        let (f, h, state) = setup(cx);
        let now = Rc::new(Cell::new(Instant::now()));
        let clock = now.clone();
        update(cx, h, move |w, window, cx| {
            w.clock = Rc::new(move || clock.get());
            w.reduce_motion = Rc::new(|| false);
            w.tap = None;
            w.focus_main(window, cx);
        });
        let mut rig = Rig { cx, _f: f, h, state, now };
        rig.land();
        rig
    }

    /// The same with a shell beside the main pane, focused.
    fn split(cx: &'a mut TestAppContext) -> (Rig<'a>, &'static str) {
        let mut rig = Rig::open(cx);
        let shell = shell_pane(rig.cx, rig.h);
        rig.land();
        (rig, leak(format!("pane-{shell}")))
    }

    fn draw(&mut self) {
        draw(self.cx, self.h);
    }

    /// Draw the next frame.
    fn frame(&mut self) {
        self.now.set(self.now.get() + FRAME);
        self.draw();
    }

    fn frames(&mut self, n: u32) {
        (0..n).for_each(|_| self.frame());
    }

    /// Draw until everything has settled.
    fn land(&mut self) {
        self.frames(60);
        assert!(!self.sliding(), "landed");
    }

    fn sliding(&mut self) -> bool {
        read(self.cx, self.h, |w, _| w.card_slides())
    }

    /// The card in the frame last drawn.
    fn card(&mut self) -> Bounds<Pixels> {
        update(self.cx, self.h, |_, window, cx| card::bounds(window, cx)).expect("a card")
    }

    /// `selector`'s place in the frame last drawn.
    fn at(&mut self, selector: &'static str) -> Bounds<Pixels> {
        vcx(self.cx, self.h).debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is drawn"))
    }

    fn focus(&mut self, nav: bool) {
        update(self.cx, self.h, |w, window, cx| if nav { w.focus_sidebar(window, cx) } else { w.focus_main(window, cx) });
        self.draw();
    }

    fn command(&mut self, cmd: PaneCommand) {
        update(self.cx, self.h, |w, window, cx| w.run_pane_command(cmd, window, cx));
        self.draw();
    }

    fn show(&mut self, view: View) {
        update(self.cx, self.h, |w, window, cx| w.perform(HostCall::ShowView(view), window, cx));
        self.draw();
    }

    /// The card slides now, from `from`, and lands on `to`; each edge stays
    /// between the two on the way, but for the slide's small overshoot.
    #[track_caller]
    fn slides(&mut self, from: Bounds<Pixels>, to: &'static str, why: &str) {
        assert!(self.sliding(), "{why}: it slides");
        assert_near(self.card(), from, &format!("{why}: from where it was"));
        let mut frames = 0;
        let mut between = 0;
        while self.sliding() {
            self.frame();
            frames += 1;
            assert!(frames < 60, "{why}: it lands");
            let (card, to) = (self.card(), self.at(to));
            for (edge, a, b) in [
                (card.left(), from.left(), to.left()),
                (card.right(), from.right(), to.right()),
                (card.top(), from.top(), to.top()),
                (card.bottom(), from.bottom(), to.bottom()),
            ] {
                assert!(edge >= a.min(b) - px(3.6) && edge <= a.max(b) + px(3.6), "{why}: {card:?}");
            }
            between += usize::from(!near(card, from) && !near(card, to));
        }
        let to = self.at(to);
        assert_eq!(self.card(), to, "{why}: exactly there");
        assert!(between >= 5, "{why}: {between} frames on the way");
    }

    /// The card is on `on` in this frame and stays on it.
    #[track_caller]
    fn is_on(&mut self, on: &'static str, why: &str) {
        for _ in 0..3 {
            assert!(!self.sliding(), "{why}: no slide");
            let at = self.at(on);
            assert_eq!(self.card(), at, "{why}");
            self.frame();
        }
    }
}

fn near(a: Bounds<Pixels>, b: Bounds<Pixels>) -> bool {
    let off = |a: Pixels, b: Pixels| (a - b).abs() > px(1.0);
    !off(a.left(), b.left()) && !off(a.right(), b.right()) && !off(a.top(), b.top()) && !off(a.bottom(), b.bottom())
}

#[track_caller]
fn assert_near(got: Bounds<Pixels>, want: Bounds<Pixels>, why: &str) {
    assert!(near(got, want), "{got:?} vs {want:?}: {why}");
}

// ----- it slides ----------------------------------------------------------------

#[gpui::test]
fn the_card_slides_between_panes_by_click_and_by_key(cx: &mut TestAppContext) {
    let (mut r, shell) = Rig::split(cx);
    let id = focused(r.cx, r.h);
    let (left, right) = (r.at("pane-main"), r.at(shell));
    assert_eq!(r.card(), right);
    let resizes = r.state.resizes();

    // A click in the main pane.
    vcx(r.cx, r.h).simulate_click(left.center(), Modifiers::none());
    r.draw();
    assert_eq!(focused(r.cx, r.h), main_id(r.cx, r.h), "the focus doesn't wait for it");
    r.slides(right, "pane-main", "a click");

    // The chord, back. The shell has the keyboard while the card is still
    // on the main pane.
    vcx(r.cx, r.h).simulate_keystrokes(&pane_spec(PaneCommand::Focus(Direction::Right)));
    r.draw();
    assert_near(r.card(), left, "at its start");
    assert!(pane_has_keys(r.cx, r.h, &id));
    let typed = *r.state.inputs.lock().unwrap();
    vcx(r.cx, r.h).simulate_keystrokes("x");
    assert_eq!(*r.state.inputs.lock().unwrap(), typed + 1, "typing goes to it");
    r.slides(left, shell, "a chord");

    // A click on the terminal, over the cover an unfocused one has.
    r.command(PaneCommand::Focus(Direction::Left));
    r.land();
    vcx(r.cx, r.h).simulate_click(right.center(), Modifiers::none());
    r.draw();
    assert!(pane_has_keys(r.cx, r.h, &id));
    r.slides(left, shell, "a click on a terminal");

    assert_eq!((r.at("pane-main"), r.at(shell)), (left, right), "no pane moved");
    r.cx.executor().advance_clock(Duration::from_secs(1));
    r.cx.run_until_parked();
    assert_eq!(r.state.resizes(), resizes, "no terminal was resized");
}

#[gpui::test]
fn it_slides_between_the_sidebar_and_the_main_area_on_every_page(cx: &mut TestAppContext) {
    let mut r = Rig::open(cx);
    let pages = [
        View::Session("orch".into()),
        View::Issues,
        View::Activity,
        View::Machines,
        View::Jobs,
        View::Changelog,
    ];
    for page in pages {
        r.show(page.clone());
        r.land();
        let why = format!("{page:?}");
        r.focus(false);
        r.land();
        let (nav, main) = (r.at("leading-column"), r.at("main-area"));
        assert_eq!(r.card(), main, "{why}");
        r.focus(true);
        r.slides(main, "leading-column", &why);
        r.focus(false);
        r.slides(nav, "main-area", &why);
    }
}

/// The card's own time, half of what a tab's pill or the sidebar's chip takes
/// over the same way (`the_pill_takes_longer_to_a_farther_tab`,
/// `the_nav_chip_takes_longer_to_a_farther_row`).
#[gpui::test]
fn it_arrives_in_half_the_time_of_other_slides(cx: &mut TestAppContext) {
    let (mut r, shell) = Rig::split(cx);
    let moves: [Move; 3] = [
        ("pane-main", |r| r.command(PaneCommand::Focus(Direction::Left))),
        ("leading-column", |r| r.focus(true)),
        (shell, |r| {
            update(r.cx, r.h, |w, window, cx| {
                w.focus_main(window, cx);
                w.run_pane_command(PaneCommand::Focus(Direction::Right), window, cx);
            });
            r.draw();
        }),
    ];
    for (to, go) in moves {
        let (from, start, region) = (r.card(), r.now.get(), r.at(to));
        go(&mut r);
        assert!(r.sliding(), "{to}");
        // The edge with the farthest to go says when it is there.
        let left = (region.left() - from.left()).abs() > (region.right() - from.right()).abs();
        let edge = |b: Bounds<Pixels>| if left { b.left() } else { b.right() };
        let ahead = edge(region) > edge(from);
        loop {
            let at = edge(r.card());
            if if ahead { at >= edge(region) } else { at <= edge(region) } {
                break;
            }
            r.now.set(r.now.get() + Duration::from_millis(2));
            r.draw();
        }
        let took = r.now.get() - start;
        let others = crate::theme::motion::arrival(from, region);
        println!("{to}: {}ms, others {}ms", took.as_millis(), others.as_millis());
        assert!(took.abs_diff(others / 2) <= Duration::from_millis(3), "{to}: {took:?}, others {others:?}");
        assert!(took <= Duration::from_millis(242), "{to}: {took:?}");
        r.land();
    }
}

/// The regions' colors and a terminal's go by where the card is in the same
/// frame, at whatever pace it moves.
#[gpui::test]
fn colors_keep_in_step_with_the_card(cx: &mut TestAppContext) {
    let (mut r, shell) = Rig::split(cx);
    let key = {
        let id = focused(r.cx, r.h);
        read(r.cx, r.h, move |w, _| w.shown_panes().expect("a split").region(&id))
    };
    let regions = [("pane-main", gpui::SharedString::from(card::MAIN)), (shell, key)].map(|(s, key)| (r.at(s), key));
    let surfaces = |r: &mut Rig| {
        let now = r.now.get();
        read(r.cx, r.h, move |w, _| w.drawn_surfaces(now))
    };
    let app = *surfaces(&mut r).app();
    let resting = *surfaces(&mut r).between_panes();
    assert!(app.terminal != resting.terminal, "a terminal's colors differ on the card");
    r.command(PaneCommand::Focus(Direction::Left));
    let mut changes = [0, 0];
    let mut last = [None, None];
    while r.sliding() {
        let (card, drawn) = (r.card(), surfaces(&mut r));
        for (ix, (region, key)) in regions.iter().enumerate() {
            let under = region.intersect(&card).size;
            let covered = (under.width.max(px(0.0)) / region.size.width) * (under.height.max(px(0.0)) / region.size.height);
            let theme = drawn.pane(key, ix == 0);
            let want = crate::theme::motion::mix(resting.canvas, app.canvas, covered);
            assert!(painted::same(theme.canvas, want), "{key}, {covered:.2} covered: {:?}, not {want:?}", theme.canvas);
            // Clear of the very middle, where a rounding decides.
            if (covered - 0.5).abs() > 0.01 {
                let on = theme.terminal == app.terminal;
                assert!(on || theme.terminal == resting.terminal);
                assert_eq!(on, covered > 0.5, "{key}: a terminal's change half way, {covered:.2} covered");
                changes[ix] += usize::from(last[ix].is_some_and(|was| was != on));
                last[ix] = Some(on);
            }
        }
        r.now.set(r.now.get() + Duration::from_millis(4));
        r.draw();
    }
    assert_eq!(changes, [1, 1], "once each");
    let drawn = surfaces(&mut r);
    assert!(drawn.pane(card::MAIN, true) == app && drawn.pane(&regions[1].1, false) == resting, "landed with it");
}

#[gpui::test]
fn from_the_sidebar_it_passes_under_the_pane_in_between(cx: &mut TestAppContext) {
    let (mut r, shell) = Rig::split(cx);
    let right = r.at(shell);
    r.focus(true);
    r.slides(right, "leading-column", "to the sidebar");
    let nav = r.at("leading-column");
    r.focus(false);
    r.slides(nav, shell, "and back");
}

#[gpui::test]
fn a_change_halfway_turns_the_card_from_where_it_is(cx: &mut TestAppContext) {
    let (mut r, shell) = Rig::split(cx);
    let (left, right) = (r.at("pane-main"), r.at(shell));
    r.command(PaneCommand::Focus(Direction::Left));
    r.frames(7);
    let mid = r.card();
    assert!(!near(mid, left) && !near(mid, right), "{mid:?}");
    r.command(PaneCommand::Focus(Direction::Right));
    assert_near(r.card(), mid, "no jump");
    r.frames(6);
    assert!(r.card().left() > mid.left(), "on its way back");
    // And off to a third region.
    let mid = r.card();
    r.focus(true);
    assert_near(r.card(), mid, "no jump");
    r.land();
    assert_eq!(r.card(), r.at("leading-column"));
}

#[gpui::test]
fn a_slow_frame_holds_the_card_up_instead_of_skipping_it(cx: &mut TestAppContext) {
    let (mut r, shell) = Rig::split(cx);
    let (left, right) = (r.at("pane-main"), r.at(shell));
    r.command(PaneCommand::Focus(Direction::Left));
    r.now.set(r.now.get() + Duration::from_millis(400));
    r.draw();
    let card = r.card();
    assert!(card.left() > left.left() + px(20.0) && card.left() <= right.left(), "{card:?}");
    r.land();
}

/// A new pane grows out of the one it split, and a closed one gives the card
/// back; zooming puts it where the pane is.
#[gpui::test]
fn opening_and_closing_a_pane_slides_the_card_and_zooming_does_not(cx: &mut TestAppContext) {
    let mut r = Rig::open(cx);
    let main = r.at("main-area");
    r.command(PaneCommand::SplitRight);
    let new = leak(format!("pane-choosing-{}", focused(r.cx, r.h)));
    r.slides(main, new, "a new pane");
    update(r.cx, r.h, |w, window, cx| w.apply_overlay_event(OverlayEvent::LoadPane(LaunchKind::Shell), window, cx));
    r.land();
    let shell = leak(format!("pane-{}", focused(r.cx, r.h)));

    r.command(PaneCommand::Zoom);
    r.is_on(shell, "zoomed");
    assert_eq!(r.card(), main);
    r.command(PaneCommand::Zoom);
    r.is_on(shell, "unzoomed");

    let right = r.at(shell);
    r.command(PaneCommand::Close);
    assert_eq!(layout(r.cx, r.h).len(), 1);
    r.slides(right, "main-area", "a closed pane");
}

// ----- it doesn't ---------------------------------------------------------------

#[gpui::test]
fn the_first_frame_has_the_card_in_place(cx: &mut TestAppContext) {
    let f = fixture(cx);
    let h = open(cx, &f, "alpha", 0);
    draw_only(cx, h);
    let (card, main, nav) = {
        let mut v = vcx(cx, h);
        let at = |v: &mut gpui::VisualTestContext, s| v.debug_bounds(s).expect("drawn");
        let (main, nav) = (at(&mut v, "main-area"), at(&mut v, "leading-column"));
        (v.update(|window, cx| card::bounds(window, cx)).expect("a card"), main, nav)
    };
    assert!(card == main || card == nav, "{card:?}");
    assert!(!read(cx, h, |w, _| w.card_slides()));
}

#[gpui::test]
fn another_page_or_tab_has_the_card_in_place(cx: &mut TestAppContext) {
    let mut r = Rig::open(cx);
    // From the sidebar to a page's main area, by a click on its row.
    for (row, view) in [("sidebar-nav-Issues", View::Issues), ("sidebar-nav-Activity", View::Activity)] {
        r.focus(true);
        r.land();
        update(r.cx, r.h, |w, window, cx| w.activate_target(SidebarTarget::View(view.clone()), window, cx));
        r.draw();
        assert!(!read(r.cx, r.h, |w, _| w.nav_is_dark()), "{row}: the page has the keyboard");
        r.is_on("main-area", row);
    }
    // To a split page, whose focused pane is another region again.
    let shell = shell_pane(r.cx, r.h);
    r.land();
    r.show(View::Machines);
    r.is_on("main-area", "a page with one pane");
    r.show(View::Activity);
    let on = if focused(r.cx, r.h) == shell { leak(format!("pane-{shell}")) } else { "pane-main" };
    r.is_on(on, "a split page");
    // Another tab, the sidebar focused in this one.
    r.focus(true);
    r.land();
    update(r.cx, r.h, |w, window, cx| w.switch_to("beta", window, cx));
    r.draw();
    let on = if read(r.cx, r.h, |w, _| w.nav_is_dark()) { "leading-column" } else { "main-area" };
    r.is_on(on, "another tab");
}

/// Mid-slide, each of these puts the card on its region, and it stays on it
/// while the region moves.
#[gpui::test]
fn it_stays_on_its_region_while_that_is_resized(cx: &mut TestAppContext) {
    let (mut r, shell) = Rig::split(cx);
    // The window.
    r.command(PaneCommand::Focus(Direction::Left));
    r.frames(3);
    assert!(r.sliding());
    for width in [1500.0, 1400.0, 1450.0] {
        vcx(r.cx, r.h).simulate_resize(size(px(width), px(900.0)));
        // The panes are laid out in the split area as last measured.
        r.draw();
        r.draw();
        assert!(!r.sliding(), "the window at {width}");
        assert_eq!(r.card(), r.at("pane-main"), "the window at {width}");
    }
    // A divider, then the sidebar's edge.
    for (grab, on, nav) in [("pane-grab-0", shell, false), ("sidebar-resize", "leading-column", true)] {
        r.focus(false);
        r.command(PaneCommand::Focus(Direction::Left));
        r.land();
        match nav {
            true => r.focus(true),
            false => r.command(PaneCommand::Focus(Direction::Right)),
        }
        r.frames(3);
        assert!(r.sliding(), "{grab}");
        let start = r.at(grab).center();
        vcx(r.cx, r.h).simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        for dx in [10.0, 25.0, 40.0] {
            move_to(r.cx, r.h, start + point(px(dx), px(0.0)));
            assert!(!r.sliding(), "{grab}");
            assert_eq!(r.card(), r.at(on), "{grab} at {dx}");
        }
        release_at(r.cx, r.h, start + point(px(40.0), px(0.0)));
        r.draw();
        r.is_on(on, grab);
    }
}

#[gpui::test]
fn hiding_and_showing_the_sidebar_has_the_card_in_place(cx: &mut TestAppContext) {
    let mut r = Rig::open(cx);
    r.focus(true);
    r.land();
    // Its keyboard goes to the main area with it.
    update(r.cx, r.h, |w, _, cx| w.toggle_sidebar(cx));
    r.draw();
    for _ in 0..40 {
        assert!(!r.sliding(), "hiding");
        let on = if read(r.cx, r.h, |w, _| w.nav_is_dark()) { "leading-column" } else { "main-area" };
        assert_eq!(r.card(), r.at(on), "hiding");
        r.frame();
    }
    assert_eq!(r.card(), r.at("main-area"));
    // The sidebar's chord shows it and gives it the keyboard.
    update(r.cx, r.h, |w, window, cx| {
        w.toggle_sidebar(cx);
        w.focus_sidebar(window, cx);
    });
    r.draw();
    for _ in 0..40 {
        assert!(!r.sliding(), "showing");
        assert_eq!(r.card(), r.at("leading-column"), "showing");
        r.frame();
    }
}

#[gpui::test]
fn what_floats_over_the_regions_moves_nothing(cx: &mut TestAppContext) {
    let (mut r, shell) = Rig::split(cx);
    update(r.cx, r.h, |w, window, cx| w.open_palette(window, cx));
    r.is_on(shell, "the palette");
    keys(r.cx, r.h, "escape");
    r.is_on(shell, "the palette closed");
    click_in(r.cx, r.h, shell);
    r.is_on(shell, "a click where the keyboard is");
}

#[gpui::test]
fn reduce_motion_puts_the_card_there_at_once(cx: &mut TestAppContext) {
    let (mut r, shell) = Rig::split(cx);
    let still = |r: &mut Rig, on: bool| update(r.cx, r.h, move |w, _, _| w.reduce_motion = Rc::new(move || on));
    still(&mut r, true);
    r.command(PaneCommand::Focus(Direction::Left));
    r.is_on("pane-main", "to a pane");
    r.focus(true);
    r.is_on("leading-column", "to the sidebar");
    // Turned on mid-slide, it lands.
    still(&mut r, false);
    r.focus(false);
    r.command(PaneCommand::Focus(Direction::Right));
    r.frames(3);
    assert!(r.sliding());
    still(&mut r, true);
    r.draw();
    r.is_on(shell, "turned on on the way");
}

// ----- what each frame shows ------------------------------------------------------

/// Whether the rounded `card` is at `at`; `None` within a point of its edge.
fn on_card(card: Bounds<Pixels>, at: Point<Pixels>) -> Option<bool> {
    let r = RADIUS;
    let half = (card.size.width.as_f32() / 2.0, card.size.height.as_f32() / 2.0);
    let from = at - card.center();
    let (x, y) = (from.x.as_f32().abs() - half.0 + r, from.y.as_f32().abs() - half.1 + r);
    let past = x.max(0.0).hypot(y.max(0.0)) + x.max(y).min(0.0) - r;
    (past.abs() > 1.0).then_some(past < 0.0)
}

/// Every frame of a slide shows one card, whole and rounded, on one
/// background: at every point that is bare in the frames before and after it,
/// the regions' corners among them, the screen has the canvas where the card
/// is and the window's background elsewhere. On glass that is one coat.
#[gpui::test]
fn every_frame_shows_one_whole_card_and_nothing_else_changing(cx: &mut TestAppContext) {
    let (mut r, shell) = Rig::split(cx);
    let latte = shelbi_app::theme::ThemeChoice::parse("catppuccin-latte").unwrap();
    let light = ClientTheme::roadster(ThemePreference::Light);
    let light = light.with_slot(shelbi_app::theme::Appearance::Light, latte);
    let dark = ClientTheme::roadster(ThemePreference::Dark);
    let themes = [
        Theme::resolve_in(None, dark, 50, WindowAppearance::Dark),
        Theme::resolve_in(None, light, 50, WindowAppearance::Light),
        Theme::resolve_in(None, dark, 0, WindowAppearance::Dark).with_opacity(0.7),
    ];
    let moves: [Move; 4] = [
        ("to the main pane", |r| r.command(PaneCommand::Focus(Direction::Left))),
        ("to the sidebar", |r| r.focus(true)),
        ("to the shell", |r| {
            update(r.cx, r.h, |w, window, cx| {
                w.focus_main(window, cx);
                w.run_pane_command(PaneCommand::Focus(Direction::Right), window, cx);
            });
            r.draw();
        }),
        ("back to the sidebar", |r| r.focus(true)),
    ];
    for theme in themes {
        let glass = theme.translucent();
        r.cx.update(|cx| crate::theme::install(theme, cx));
        r.command(PaneCommand::Focus(Direction::Right));
        r.land();
        let regions = ["leading-column", "pane-main", shell].map(|s| r.at(s));
        let mut points: Vec<Point<Pixels>> = Vec::new();
        for x in 0..64 {
            points.extend((0..40).map(|y| point(px(3.0 + 25.0 * x as f32), px(2.0 + 25.0 * y as f32))));
        }
        for b in regions {
            for i in [1.0, 6.0, 14.0] {
                let i = px(i);
                points.push(b.origin + point(i, i));
                points.push(b.top_right() + point(-i, i));
                points.push(b.bottom_left() + point(i, -i));
                points.push(b.bottom_right() + point(-i, -i));
            }
        }
        // What the screen has at each point: every coat on glass, the last
        // opaque one and whatever is over it else.
        let shown = |r: &mut Rig, points: &[Point<Pixels>]| -> Vec<Vec<Hsla>> {
            update(r.cx, r.h, |_, window, _| {
                let coats = points.iter().map(|at| painted::coats(window, *at));
                coats
                    .map(|c| {
                        let from = if glass { 0 } else { c.iter().rposition(|c| c.a >= 1.0).unwrap_or(0) };
                        c[from..].to_vec()
                    })
                    .collect()
            })
        };
        let bare = |coats: &[Hsla], card: Option<bool>| {
            card.is_some_and(|on| coats.len() == 1 && painted::same(coats[0], if on { theme.canvas } else { theme.sidebar }))
        };
        for (what, go) in moves {
            // The points with nothing on them before and after.
            let rest = |r: &mut Rig, points: &mut Vec<Point<Pixels>>| {
                let (card, coats) = (r.card(), shown(r, points));
                let mut at = 0;
                points.retain(|p| {
                    at += 1;
                    bare(&coats[at - 1], on_card(card, *p))
                });
            };
            let mut open = points.clone();
            rest(&mut r, &mut open);
            go(&mut r);
            let mut frames = Vec::new();
            while r.sliding() {
                let card = r.card();
                frames.push((card, shown(&mut r, &open)));
                r.frame();
            }
            let all = open.clone();
            rest(&mut r, &mut open);
            assert!(open.len() > 700, "{what}: {} points to go by", open.len());
            assert!(frames.len() > 8, "{what}: {} frames", frames.len());
            for (ix, (card, coats)) in frames.iter().enumerate() {
                assert!(card.top() >= px(56.0 - TOP), "{what}, frame {ix}: under the title bar: {card:?}");
                assert!(card.left() > px(0.0) && card.right() < px(1600.0) && card.bottom() < px(1000.0), "{what}, frame {ix}: {card:?}");
                assert!(card.left() >= px(EDGE - 3.6), "{what}, frame {ix}: {card:?}");
                for (at, coats) in all.iter().zip(coats).filter(|(at, _)| open.contains(at)) {
                    let on = on_card(*card, *at);
                    assert!(
                        on.is_none() || bare(coats, on),
                        "{what}, opacity {}, {:?}, frame {ix}: at {at:?} on the card: {on:?}, card {card:?}: {coats:?}",
                        theme.opacity(),
                        theme.appearance,
                    );
                }
            }
        }
    }
}

/// The themes the header line is looked at in: dark, light and imported ones,
/// opaque and on glass.
fn line_themes() -> Vec<Theme> {
    use shelbi_app::theme::{Appearance, ThemeChoice};
    let imported = |id| ThemeChoice::parse(id).expect("a palette");
    let dark = ClientTheme::roadster(ThemePreference::Dark);
    let light = ClientTheme::roadster(ThemePreference::Light);
    let settings = [
        (dark, WindowAppearance::Dark),
        (light, WindowAppearance::Light),
        (dark.with_slot(Appearance::Dark, imported("tokyo-night")), WindowAppearance::Dark),
        (light.with_slot(Appearance::Light, imported("catppuccin-latte")), WindowAppearance::Light),
    ];
    let opaque = settings.map(|(setting, window)| Theme::resolve_in(None, setting, 0, window));
    opaque.into_iter().flat_map(|t| [t, t.with_opacity(0.7)]).collect()
}

/// Look at the lines of `headers` in the frame last drawn: where the card is,
/// a line is painted on it in the color of the background; anywhere else there
/// is only the background, as there is beside it. How many points were on the
/// card, and how many weren't.
#[track_caller]
fn lines_are_only_on_the_card(r: &mut Rig, theme: &Theme, headers: &[&'static str], what: &str) -> [usize; 2] {
    let card = r.card();
    let mut seen = [0, 0];
    for name in headers {
        let bar = r.at(name);
        let y = bar.bottom() - px(0.5);
        // All along it, and close by the card's edges.
        let along = (0..=(bar.size.width.as_f32() / 8.0) as usize).map(|i| bar.left() + px(8.0 * i as f32 + 0.5));
        let edges = [card.left(), card.right()].into_iter().flat_map(|x| [-14.0, -3.0, 3.0, 14.0].map(|d| x + px(d)));
        for x in along.chain(edges).filter(|x| *x > bar.left() && *x < bar.right()) {
            let at = point(x, y);
            let Some(on) = on_card(card, at) else {
                continue;
            };
            let coats = update(r.cx, r.h, |_, window, _| painted::coats(window, at));
            let what = format!("{what}, {name} at {at:?}, on the card: {on}, card {card:?}: {coats:?}");
            let surface = if on { theme.canvas } else { theme.sidebar };
            if theme.translucent() {
                // One coat of the glass, and on the card the line's over it.
                assert!(painted::same(coats[0], surface), "{what}");
                assert_eq!(coats.len(), 1 + usize::from(on), "{what}");
                assert!(!on || painted::same(coats[1], theme.header_line()), "{what}");
            } else {
                let last = *coats.last().expect("painted");
                assert!(last.a >= 1.0 && painted::same(last, theme.sidebar), "{what}");
                assert!(coats.iter().all(|c| c.a >= 1.0), "nothing half there: {what}");
            }
            seen[usize::from(!on)] += 1;
        }
    }
    seen
}

/// The line under a header is only where the card is, in every frame of a
/// slide: there is none left where the card was, and none waiting where it is
/// going.
#[gpui::test]
fn a_headers_line_is_only_on_the_card(cx: &mut TestAppContext) {
    let mut r = Rig::open(cx);
    for (split, there, back) in [
        (PaneCommand::SplitRight, Direction::Left, Direction::Right),
        (PaneCommand::SplitDown, Direction::Up, Direction::Down),
    ] {
        let pane = split_with(r.cx, r.h, split, LaunchKind::Shell);
        let headers = ["pane-header-main", leak(format!("pane-header-pane-{pane}"))];
        r.land();
        for theme in line_themes() {
            r.cx.update(|cx| crate::theme::install(theme, cx));
            r.draw();
            for to in [there, back] {
                let what = format!("{:?} at {}, {to:?}", theme.choice, theme.opacity());
                lines_are_only_on_the_card(&mut r, &theme, &headers, &format!("{what}, before"));
                r.command(PaneCommand::Focus(to));
                let mut both = 0;
                while r.sliding() {
                    let [on, off] = lines_are_only_on_the_card(&mut r, &theme, &headers, &what);
                    both += usize::from(on > 0 && off > 0);
                    r.frame();
                }
                assert!(both >= 5, "{what}: {both} frames with some of a line on the card and some off it");
                let [on, off] = lines_are_only_on_the_card(&mut r, &theme, &headers, &format!("{what}, after"));
                assert!(on > 0 && off > 0, "{what}: at rest the line is under one header");
            }
        }
        r.command(PaneCommand::Close);
        r.land();
    }
}

/// With Reduce Motion the line is under the other header in the next frame,
/// all of it, with the card.
#[gpui::test]
fn with_reduce_motion_the_line_goes_at_once(cx: &mut TestAppContext) {
    let (mut r, shell) = Rig::split(cx);
    let id = shell.strip_prefix("pane-").expect("a pane's region");
    let headers = ["pane-header-main", leak(format!("pane-header-pane-{id}"))];
    update(r.cx, r.h, |w, _, _| w.reduce_motion = Rc::new(|| true));
    for theme in line_themes() {
        r.cx.update(|cx| crate::theme::install(theme, cx));
        r.draw();
        for (to, region, [lined, bare]) in [
            (Direction::Left, "pane-main", headers),
            (Direction::Right, shell, [headers[1], headers[0]]),
        ] {
            r.command(PaneCommand::Focus(to));
            assert!(!r.sliding());
            assert_eq!(r.card(), r.at(region));
            let what = format!("{:?} at {}, {to:?}", theme.choice, theme.opacity());
            let [on, off] = lines_are_only_on_the_card(&mut r, &theme, &[lined], &what);
            assert!(on > 0 && off == 0, "{what}: all along it");
            let [on, off] = lines_are_only_on_the_card(&mut r, &theme, &[bare], &what);
            assert!(on == 0 && off > 0, "{what}: none left");
        }
    }
}

// ----- the selected row's chip ------------------------------------------------------

/// The chip in the frame last drawn at `x` along `row`, near its top (clear
/// of its label): the last coat there, which on glass is the chip's tint.
fn chip_at(r: &mut Rig, row: Bounds<Pixels>, x: Pixels) -> Hsla {
    let at = point(x, row.top() + px(3.0));
    update(r.cx, r.h, move |_, window, _| painted::coats(window, at)).last().copied().expect("painted")
}

/// The selected row's chip is the color of the surface it doesn't sit on, so
/// it changes with the card: each part of it as the card's edge reaches it,
/// the focused nav's chip where the card is and the resting nav's elsewhere,
/// in every frame of a slide either way and of one turned back half way. It
/// never passes through the color of what is under it.
#[gpui::test]
fn the_selected_rows_chip_is_cut_where_the_cards_edge_is(cx: &mut TestAppContext) {
    let mut r = Rig::open(cx);
    r.show(View::Issues);
    r.land();
    let latte = shelbi_app::theme::ThemeChoice::parse("catppuccin-latte").unwrap();
    let light = ClientTheme::roadster(ThemePreference::Light).with_slot(shelbi_app::theme::Appearance::Light, latte);
    let dark = ClientTheme::roadster(ThemePreference::Dark);
    let themes = [
        ("dark", Theme::resolve_in(None, dark, 50, WindowAppearance::Dark)),
        ("light", Theme::resolve_in(None, ClientTheme::roadster(ThemePreference::Light), 0, WindowAppearance::Light)),
        ("latte", Theme::resolve_in(None, light, 50, WindowAppearance::Light)),
        ("glass", Theme::resolve_in(None, dark, 0, WindowAppearance::Dark).with_opacity(0.7)),
    ];
    for (name, theme) in themes {
        r.cx.update(|cx| crate::theme::install(theme, cx));
        r.focus(false);
        r.land();
        let now = r.now.get();
        let app = *read(r.cx, r.h, move |w, _| w.drawn_surfaces(now)).app();
        let (resting, focused) = (app.nav_selected, app.placed(crate::theme::Place::NavFocused).nav_selected);
        assert!(!painted::same(resting, focused), "{name}: the chip trades colors");
        let row = r.at("sidebar-nav-Issues");
        // Clear of the pill's round ends.
        let xs = [0.15, 0.3, 0.5, 0.7, 0.85].map(|f| row.left() + row.size.width * f);
        let moves: [Move; 3] = [
            ("to the sidebar", |r| r.focus(true)),
            ("away", |r| r.focus(false)),
            ("to the sidebar, turned back half way", |r| {
                r.focus(true);
                r.frames(4);
                r.focus(false);
            }),
        ];
        for (why, go) in moves {
            go(&mut r);
            let (mut frames, mut cut) = (0, 0);
            while r.sliding() {
                let card = r.card();
                let mut sides = (false, false);
                for x in xs {
                    // Within a point of the edge a pixel decides.
                    if (x - card.left()).abs() < px(1.0) || (x - card.right()).abs() < px(1.0) {
                        continue;
                    }
                    let on = card.left() < x && x < card.right();
                    let (got, want) = (chip_at(&mut r, row, x), if on { focused } else { resting });
                    assert!(painted::same(got, want), "{name}, {why}, frame {frames}: at {x:?}, card {card:?}: {got:?}, not {want:?}");
                    if on { sides.1 = true } else { sides.0 = true }
                }
                cut += usize::from(sides.0 && sides.1);
                r.frame();
                frames += 1;
                assert!(frames < 60, "{name}, {why}: it lands");
            }
            assert!(cut >= 3, "{name}, {why}: the edge crosses the chip ({cut} frames)");
            let rest = if read(r.cx, r.h, |w, _| w.nav_is_dark()) { focused } else { resting };
            for x in xs {
                assert!(painted::same(chip_at(&mut r, row, x), rest), "{name}, {why}: landed at {x:?}");
            }
        }
    }
}

/// With Reduce Motion the chip changes at once, with the card.
#[gpui::test]
fn reduce_motion_changes_the_chip_with_the_card(cx: &mut TestAppContext) {
    let mut r = Rig::open(cx);
    r.show(View::Issues);
    r.land();
    update(r.cx, r.h, |w, _, _| w.reduce_motion = Rc::new(|| true));
    let now = r.now.get();
        let app = *read(r.cx, r.h, move |w, _| w.drawn_surfaces(now)).app();
    let (resting, focused) = (app.nav_selected, app.placed(crate::theme::Place::NavFocused).nav_selected);
    let row = r.at("sidebar-nav-Issues");
    for (nav, want) in [(true, focused), (false, resting), (true, focused)] {
        r.focus(nav);
        assert!(!r.sliding());
        let on = if nav { "leading-column" } else { "main-area" };
        assert_eq!(r.card(), r.at(on));
        assert!(painted::same(chip_at(&mut r, row, row.center().x), want), "nav {nav}");
    }
}
