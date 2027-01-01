//! A looping animation that draws its window only as often as it needs to
//! (`desktop-idle-cpu`).
//!
//! gpui's repeating `with_animation` asks for the very next frame every time
//! it renders, so while one is on screen its window draws at the display's
//! refresh rate (60 or 120 times a second), and every one of those draws
//! renders, lays out, paints and presents the whole window. A breathing
//! project dot (shown for as long as an agent works, so for hours) kept a
//! quiet window at 15-18% of a core that way.
//!
//! A [`looping`] element instead asks for its next frame after a timer, at
//! most `fps` times a second, and at most [`INACTIVE_FPS`] in a window that
//! isn't the key window. Every loop in a window shares that window's one
//! pending tick, so ten breathing dots cost what one does, and they share
//! one clock, so they breathe in step. Under Reduce Motion it holds still at
//! its start (as gpui holds a repeating animation) and asks for nothing.
//!
//! The clock is [`gpui::BackgroundExecutor::now`]: real in the app, the test
//! clock under test (as `clocked_animation` uses).

use std::cell::RefCell;
use std::collections::HashMap;
use std::panic::Location;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, IntoElement, LayoutId, Pixels,
    Window, WindowId,
};

/// The most a looping animation draws per second in a window that isn't
/// focused, whatever it asks for.
pub const INACTIVE_FPS: f32 = 10.0;

thread_local! {
    /// The loops' shared clock: when the first one drew.
    static EPOCH: RefCell<Option<Instant>> = const { RefCell::new(None) };
    /// Each window's pending tick: when it will draw the loops again.
    static TICKS: RefCell<HashMap<WindowId, Instant>> = RefCell::new(HashMap::new());
}

/// `element` animated by `animator` over and over, `period` per cycle: it
/// gets the element and how far through the cycle (0 to 1) this frame is.
/// It draws at most `fps` times a second. `source` names it in the frame
/// trace (`crate::frame_trace`).
pub fn looping<E: IntoElement + 'static>(
    element: E,
    id: impl Into<ElementId>,
    source: &'static str,
    period: Duration,
    fps: f32,
    animator: impl Fn(E, f32) -> E + 'static,
) -> Looping<E> {
    Looping { id: id.into(), element: Some(element), animator: Box::new(animator), source, period, fps }
}

/// The element [`looping`] returns.
pub struct Looping<E> {
    id: ElementId,
    element: Option<E>,
    animator: Box<dyn Fn(E, f32) -> E>,
    source: &'static str,
    period: Duration,
    fps: f32,
}

impl<E: IntoElement + 'static> IntoElement for Looping<E> {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl<E: IntoElement + 'static> Element for Looping<E> {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, AnyElement) {
        let t = if cx.reduce_motion() {
            0.0
        } else {
            tick(self.fps, self.source, window, cx);
            now(self.period, cx)
        };
        let element = self.element.take().expect("layout runs once per frame");
        let mut element = (self.animator)(element, t).into_any_element();
        (element.request_layout(window, cx), element)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        element: &mut AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) {
        element.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        element: &mut AnyElement,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        element.paint(window, cx);
    }
}

/// How long the loops' shared clock has run at `now`. The first to ask
/// starts it.
pub(super) fn elapsed(now: Instant) -> Duration {
    now.saturating_duration_since(EPOCH.with(|e| *e.borrow_mut().get_or_insert(now)))
}

/// How far through a `period`-long cycle every loop is now (0 to 1).
pub(super) fn now(period: Duration, cx: &App) -> f32 {
    phase(elapsed(cx.background_executor().now()), period)
}

/// Draw the window again when a loop asking for `fps` is due, for `source`.
pub(super) fn tick(fps: f32, source: &'static str, window: &mut Window, cx: &mut App) {
    let now = cx.background_executor().now();
    schedule_tick(window, cx, now, interval(fps, window.is_window_active()), source);
}

/// How often a loop asking for `fps` draws, in a window that is (or isn't)
/// `active`.
pub(super) fn pace(fps: f32, active: bool) -> f32 {
    if active {
        fps
    } else {
        fps.min(INACTIVE_FPS)
    }
}

/// How long such a loop waits between frames.
fn interval(fps: f32, active: bool) -> Duration {
    Duration::from_secs_f32(1.0 / pace(fps, active).max(1.0))
}

/// How far through a `period`-long cycle a loop is, `elapsed` since the
/// shared clock started: 0 to 1, 0 again at each cycle's end.
fn phase(elapsed: Duration, period: Duration) -> f32 {
    if period.is_zero() {
        return 0.0;
    }
    let into = elapsed.as_nanos() % period.as_nanos();
    (into as f64 / period.as_nanos() as f64) as f32
}

/// Draw this window's loops again `after` from `now`, unless a tick that
/// soon is already on its way: one timer per window, however many loops it
/// shows. The tick redraws the window, not the view that scheduled it: that
/// view may have left by then (a dialog with a spinner closed), and the
/// window's other loops scheduled nothing because they count on this tick.
fn schedule_tick(window: &mut Window, cx: &mut App, now: Instant, after: Duration, source: &'static str) {
    crate::frame_trace::loop_frame(source);
    #[cfg(feature = "bench")]
    if regress("vsync-loop") {
        // The regression `desktop-idle-cpu` fixed, on purpose: the next
        // vsync, as gpui's repeating animation asked.
        window.request_animation_frame();
        return;
    }
    let id = window.window_handle().window_id();
    let due = now + after;
    let pending = TICKS.with(|t| t.borrow().get(&id).copied());
    if pending.is_some_and(|at| at <= due && at > now) {
        return;
    }
    TICKS.with(|t| t.borrow_mut().insert(id, due));
    window
        .spawn(cx, async move |cx| {
            cx.background_executor().timer(after).await;
            TICKS.with(|t| {
                let mut ticks = t.borrow_mut();
                if ticks.get(&id) == Some(&due) {
                    ticks.remove(&id);
                }
            });
            cx.update(|window, _| window.refresh()).ok();
        })
        .detach();
}

/// A regression a `bench` build was asked to bring back on purpose, so
/// `scripts/perf/check.sh --self-test` can show that its budgets catch it
/// (`SHELBI_BENCH_REGRESS`, comma-separated). Never in a shipped build: the
/// `bench` feature is off by default.
///
/// - `vsync-loop`: what `desktop-idle-cpu` fixed. A loop asks for the next
///   vsync, as gpui's repeating animation did, and the dots are gpui's
///   (it implies `no-layers`).
/// - `no-layers`: what `desktop-working-cpu` fixed. The system doesn't
///   animate the dots, so gpui draws the window for each breath.
#[cfg(feature = "bench")]
pub(crate) fn regress(what: &str) -> bool {
    static ON: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let on = ON.get_or_init(|| {
        std::env::var("SHELBI_BENCH_REGRESS")
            .unwrap_or_default()
            .split(',')
            .map(|w| w.trim().to_string())
            .filter(|w| !w.is_empty())
            .collect()
    });
    on.iter().any(|w| w == what || (what == "no-layers" && w == "vsync-loop"))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::{div, prelude::*, Context, Entity, TestAppContext};

    use super::*;

    /// Three loops at 15 fps in one window, counting the window's renders.
    struct Loops {
        renders: Rc<Cell<usize>>,
    }

    impl Render for Loops {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            div().children((0..3).map(|i| {
                looping(div().size_4(), ("loop", i as u32), "test", Duration::from_secs(1), 15.0, |d, t| d.opacity(t))
            }))
        }
    }

    /// Open [`Loops`] (the key window when `active`), then let `secs` of
    /// test time go by in 5 ms steps. The window's renders in that time, and
    /// the next-frame requests it was left with (gpui's per-refresh
    /// animation frames).
    fn run(cx: &mut TestAppContext, active: bool, reduce_motion: bool, secs: u64) -> (usize, usize) {
        cx.update(|cx| cx.set_reduce_motion(reduce_motion));
        let renders = Rc::new(Cell::new(0));
        let r = renders.clone();
        let window = cx.add_window(move |_, _| Loops { renders: r });
        if active {
            window.update(cx, |_, window, _| window.activate_window()).unwrap();
        }
        cx.run_until_parked();
        assert_eq!(window.update(cx, |_, window, _| window.is_window_active()).unwrap(), active);
        let first = renders.get();
        for _ in 0..secs * 200 {
            cx.executor().advance_clock(Duration::from_millis(5));
            cx.run_until_parked();
        }
        let asked = window.update(cx, |_, window, cx| window.simulate_next_frame(cx)).unwrap();
        (renders.get() - first, asked)
    }

    #[gpui::test]
    fn loops_draw_their_window_a_few_times_a_second_together(cx: &mut TestAppContext) {
        let (renders, asked) = run(cx, true, false, 2);
        // Three loops share one tick: 15 a second, not 45, and never the
        // display's refresh rate.
        assert!((26..=31).contains(&renders), "about 30 renders in 2 s, got {renders}");
        assert_eq!(asked, 0, "no per-refresh frame requests");
    }

    #[gpui::test]
    fn loops_in_a_window_that_isnt_focused_draw_less_often(cx: &mut TestAppContext) {
        let (renders, asked) = run(cx, false, false, 2);
        assert!((17..=21).contains(&renders), "about 20 renders in 2 s, got {renders}");
        assert_eq!(asked, 0, "no per-refresh frame requests");
    }

    #[gpui::test]
    fn loops_hold_still_under_reduce_motion(cx: &mut TestAppContext) {
        assert_eq!(run(cx, true, true, 2), (0, 0), "no renders and no frame requests");
    }

    /// One loop at 15 fps in a view of its own, counting its renders.
    struct OneLoop {
        renders: Rc<Cell<usize>>,
    }

    impl Render for OneLoop {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders.set(self.renders.get() + 1);
            looping(div().size_4(), "loop", "test", Duration::from_secs(1), 15.0, |d, t| d.opacity(t))
        }
    }

    /// A window with a dialog over its page, each a view with a loop. The
    /// dialog draws first, so it's the one that schedules the tick.
    struct PageAndDialog {
        dialog: Option<Entity<OneLoop>>,
        page: Entity<OneLoop>,
    }

    impl Render for PageAndDialog {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().children(self.dialog.clone()).child(self.page.clone())
        }
    }

    #[gpui::test]
    fn a_loop_keeps_drawing_after_the_view_that_scheduled_the_tick_is_gone(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(false));
        let renders = Rc::new(Cell::new(0));
        let r = renders.clone();
        let window = cx.add_window(move |_, cx| PageAndDialog {
            dialog: Some(cx.new(|_| OneLoop { renders: Rc::default() })),
            page: cx.new(|_| OneLoop { renders: r }),
        });
        window.update(cx, |_, window, _| window.activate_window()).unwrap();
        cx.run_until_parked();
        let id = window.window_id();
        let pending = || TICKS.with(|t| t.borrow().get(&id).copied());

        // The dialog closes while its tick is on its way: the page draws
        // without it, and leaves the next frame to that tick.
        let tick = pending().expect("a tick is pending");
        window
            .update(cx, |root, _, cx| {
                root.dialog = None;
                cx.notify();
            })
            .unwrap();
        cx.run_until_parked();
        assert_eq!(pending(), Some(tick), "the page's loop counts on the dialog's tick");

        let first = renders.get();
        for _ in 0..200 {
            cx.executor().advance_clock(Duration::from_millis(5));
            cx.run_until_parked();
        }
        let renders = renders.get() - first;
        assert!((13..=16).contains(&renders), "about 15 renders in 1 s, got {renders}");
    }

    #[test]
    fn the_phase_runs_through_each_cycle_and_starts_again() {
        let p = Duration::from_millis(1000);
        assert_eq!(phase(Duration::ZERO, p), 0.0);
        assert_eq!(phase(Duration::from_millis(250), p), 0.25);
        assert_eq!(phase(Duration::from_millis(1000), p), 0.0);
        assert_eq!(phase(Duration::from_millis(2750), p), 0.75);
        assert_eq!(phase(Duration::from_secs(5), Duration::ZERO), 0.0);
    }

    #[test]
    fn an_inactive_window_draws_its_loops_less_often() {
        assert_eq!(interval(30.0, true), Duration::from_secs_f32(1.0 / 30.0));
        assert_eq!(interval(30.0, false), Duration::from_secs_f32(1.0 / INACTIVE_FPS));
        // A loop already slower than that keeps its own pace.
        assert_eq!(interval(5.0, false), Duration::from_secs_f32(1.0 / 5.0));
    }
}
