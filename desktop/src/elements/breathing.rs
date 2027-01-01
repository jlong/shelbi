//! A disc breathing for as long as an agent works: a working project's dot
//! (`desktop-working-cpu`).
//!
//! Every frame gpui draws renders, lays out and paints the whole window, so
//! even at 15 a second one small dot cost 7% of a core, for hours. On macOS
//! the system can move it instead: once a dot has been still for [`STILL`],
//! a CoreAnimation layer breathing in step with it takes its place
//! (`crate::platform::breath_layer`), gpui stops painting it, and the window
//! draws nothing until something else changes.
//!
//! That layer is over everything gpui draws, so it is only for a dot with
//! nothing on top. After each draw, [`frame`] looks at every dot drawn, and
//! gpui takes back one that:
//!
//! - moved, or changed color or size, or whose window was resized (it is
//!   painted by gpui in that very draw);
//! - is under anything that blocks the pointer: a dialog, a menu, the
//!   palette. A tooltip blocks nothing, so it says where it is ([`cover`]);
//! - is in a window where something is being dragged.
//!
//! While one draws the dot and the other has yet to stop, both are on screen
//! for a frame, so a dot is handed over at the end of a breath in or out, where
//! two of it look like one ([`turning`]).
//!
//! A picture can be [`behind`](Breathing::behind) a dot, showing as much as the
//! dot doesn't (the piece of a project's icon its dot takes the place of). It
//! breathes with the dot, against it, whoever draws the two.
//!
//! One that wasn't drawn is gone at once. gpui's dots are [`looping`]'s:
//! same tick, clock and pace. So are all of them on Linux and Windows, in
//! tests and in offscreen renders ([`use_layers`] wasn't called). Under
//! Reduce Motion a dot holds at its peak, drawn by gpui.
//!
//! [`looping`]: crate::elements::looping

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    canvas, div, img, point, prelude::*, AnyElement, App, Bounds, Element, ElementId, GlobalElementId, Hitbox,
    HitboxBehavior, Hsla, InspectorElementId, IntoElement, LayoutId, Pixels, RenderImage, Size, Window, WindowId,
};
use shelbi_app::theme::{project_pulse_alpha, PROJECT_PULSE_PERIOD};

use crate::elements::looping;
use crate::platform::breath_layer::{self, Breath, Disc, Picture};

/// How often a dot draws: a slow fade (one breath in 1.14s) reads as smooth
/// at this rate.
pub const FPS: f32 = 15.0;
/// How long a dot is where it is, with nothing over it, before the system
/// animates it: longer than any slide's pause, so a dot isn't handed over
/// halfway through one.
const STILL: Duration = Duration::from_millis(400);
/// The opacities a layer's breath goes through.
const STEPS: usize = 32;

/// A dot's opacity `t` (0..1) of the way through its breath. It starts at
/// the peak, so the frame held under Reduce Motion is the brightest.
pub fn alpha(t: f32) -> f32 {
    project_pulse_alpha(t + 0.5)
}

/// `element`, whose drawing is a disc of `radius` in its middle, breathing:
/// `tint` gives it the color of the moment, `color` faded.
pub fn breathing<E: IntoElement + 'static>(
    element: E,
    id: impl Into<ElementId>,
    radius: Pixels,
    color: Hsla,
    tint: impl Fn(E, Hsla) -> E + 'static,
) -> Breathing<E> {
    Breathing { id: id.into(), element: Some(element), radius, color, tint: Box::new(tint), behind: None }
}

/// A picture behind a dot, as opaque as the dot is not.
pub struct Behind {
    pub image: Arc<RenderImage>,
    /// Where it is, from the top left of the dot's element.
    pub bounds: Bounds<Pixels>,
    /// How far from the dot's middle there is anything in it.
    pub reach: Pixels,
}

/// The element [`breathing`] returns.
pub struct Breathing<E> {
    id: ElementId,
    element: Option<E>,
    radius: Pixels,
    color: Hsla,
    tint: Box<dyn Fn(E, Hsla) -> E>,
    behind: Option<Behind>,
}

impl<E> Breathing<E> {
    /// With `picture` behind the dot, fading in as the dot fades out.
    pub fn behind(self, picture: Behind) -> Self {
        Breathing { behind: Some(picture), ..self }
    }
}

/// An invisible element filling its parent (which needs `.relative()`) that
/// says something is drawn over the dots there. For what lets the pointer
/// through; the rest is found by its hitbox.
pub fn cover() -> impl IntoElement {
    canvas(
        |_, _, _| {},
        |bounds, _, window, _| {
            let id = window.window_handle().window_id();
            DOTS.with(|dots| {
                if let Some(dots) = dots.borrow_mut().get_mut(&id) {
                    dots.covers.push(bounds);
                }
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Let the system animate the dots. The app says so before its first window;
/// an offscreen render doesn't, as it would miss them.
pub fn use_layers() {
    #[cfg(feature = "bench")]
    if super::looping::regress("no-layers") {
        return;
    }
    LAYERS.with(|l| l.set(true));
}

thread_local! {
    static LAYERS: Cell<bool> = const { Cell::new(false) };
    static DOTS: RefCell<HashMap<WindowId, Dots>> = RefCell::new(HashMap::new());
}

/// One window's dots.
#[derive(Default)]
struct Dots {
    /// The ones in the frame being drawn, or just drawn.
    drawn: Vec<Drawn>,
    /// What said it was over them in that frame ([`cover`]).
    covers: Vec<Bounds<Pixels>>,
    /// The ones gpui paints: since when each has been still and uncovered.
    still: HashMap<GlobalElementId, (Spot, Instant)>,
    /// The ones the system animates.
    layers: HashMap<GlobalElementId, Layered>,
}

/// Where a dot is, and all else its layer was made for.
#[derive(Clone, Debug, PartialEq)]
struct Spot {
    disc: Disc,
    behind: Option<Picture>,
    viewport: Size<Pixels>,
    scale: f32,
}

struct Drawn {
    id: GlobalElementId,
    spot: Spot,
    hitbox: Hitbox,
    /// How far from its middle it and what's behind it go.
    reach: Pixels,
    /// Some of it is cut off (scrolled out of view).
    cut: bool,
    /// gpui painted it.
    painted: bool,
}

struct Layered {
    spot: Spot,
    layer: Layer,
    fps: f32,
    /// It goes once gpui has painted the dot again.
    leaving: bool,
}

/// The window is about to draw: called by its root view, once for each draw.
/// Once it has, its dots are looked at anew.
pub fn frame(window: &mut Window, cx: &mut App) {
    if !LAYERS.with(Cell::get) {
        return;
    }
    #[cfg(test)]
    tests::Fakes::count_frame();
    let id = window.window_handle().window_id();
    let new = DOTS.with(|dots| !dots.borrow().contains_key(&id));
    if new {
        // Forget the windows that closed.
        let open: Vec<_> = cx.windows().iter().map(|w| w.window_id()).collect();
        DOTS.with(|dots| dots.borrow_mut().retain(|id, _| open.contains(id)));
    }
    DOTS.with(|dots| {
        let mut dots = dots.borrow_mut();
        let dots = dots.entry(id).or_default();
        dots.drawn.clear();
        dots.covers.clear();
    });
    window.defer(cx, settle);
}

/// The window has drawn: hand each dot that is still and in the open to the
/// system, and take back the ones that no longer are.
fn settle(window: &mut Window, cx: &mut App) {
    let id = window.window_handle().window_id();
    let now = cx.background_executor().now();
    let dragging = cx.has_active_drag();
    let still_motion = cx.reduce_motion();
    let fps = looping::pace(FPS, window.is_window_active());
    let redraw = DOTS.with(|dots| {
        let mut dots = dots.borrow_mut();
        let Some(Dots { drawn, covers, still, layers }) = dots.get_mut(&id) else {
            return false;
        };
        layers.retain(|id, _| drawn.iter().any(|d| d.id == *id));
        still.retain(|id, _| drawn.iter().any(|d| d.id == *id));
        let mut redraw = false;
        for dot in drawn.iter() {
            let open = !dragging && !still_motion && !dot.cut && !covered(dot, covers, window);
            if dot.painted {
                layers.remove(&dot.id);
            }
            match layers.get_mut(&dot.id) {
                Some(shown) if open => {
                    if shown.fps != fps {
                        shown.fps = fps;
                        shown.layer.set_fps(fps);
                    }
                }
                Some(shown) => {
                    shown.leaving = true;
                    still.remove(&dot.id);
                    redraw = true;
                }
                None if !open => {
                    still.remove(&dot.id);
                }
                None => {
                    let since = match still.get(&dot.id) {
                        Some((spot, since)) if *spot == dot.spot => *since,
                        _ => {
                            still.insert(dot.id.clone(), (dot.spot.clone(), now));
                            now
                        }
                    };
                    let into = looping::elapsed(now);
                    if now.saturating_duration_since(since) < STILL || !turning(into, fps) {
                        continue;
                    }
                    let alphas: Vec<f32> = (0..=STEPS).map(|i| alpha(i as f32 / STEPS as f32)).collect();
                    let breath = Breath { period: PROJECT_PULSE_PERIOD, into, alphas: &alphas, fps };
                    if let Some(layer) = Layer::show(window, &dot.spot.disc, dot.spot.behind.as_ref(), &breath) {
                        layers.insert(dot.id.clone(), Layered { spot: dot.spot.clone(), layer, fps, leaving: false });
                        still.remove(&dot.id);
                        redraw = true;
                    }
                }
            }
        }
        redraw
    });
    if redraw {
        // Once, with the dot left out of gpui's drawing, or back in it.
        crate::frame_trace::loop_frame("project-pulse-handover");
        window.refresh();
    }
}

/// Whether a breath `into` its run is as near its fullest or its faintest as
/// one drawn `fps` times a second gets. The dot is then opaque or gone, and
/// what's behind it the other way round, so drawn twice they look the same.
fn turning(into: Duration, fps: f32) -> bool {
    let halves = into.as_secs_f32() / (PROJECT_PULSE_PERIOD.as_secs_f32() / 2.0);
    let away = (halves - halves.round()).abs() * PROJECT_PULSE_PERIOD.as_secs_f32() / 2.0;
    // Half a draw to either side, and some for one that's late.
    away <= 0.6 / fps
}

/// Whether anything is drawn over `dot`: at its middle or its edges, what's
/// behind it included.
fn covered(dot: &Drawn, covers: &[Bounds<Pixels>], window: &Window) -> bool {
    let center = dot.spot.disc.center;
    let around = Bounds::centered_at(center, gpui::size(dot.reach * 2.0, dot.reach * 2.0));
    let around = around.intersect(&dot.hitbox.bounds);
    if covers.iter().any(|c| c.intersects(&around)) {
        return true;
    }
    let inside = around.inset(dot.reach * 0.1);
    let (left, right, top, bottom) = (inside.left(), inside.right(), inside.top(), inside.bottom());
    [(center.x, center.y), (left, center.y), (right, center.y), (center.x, top), (center.x, bottom)]
        .into_iter()
        .any(|(x, y)| !dot.hitbox.is_hovered_at(point(x, y), window))
}

impl<E: IntoElement + 'static> IntoElement for Breathing<E> {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl<E: IntoElement + 'static> Element for Breathing<E> {
    type RequestLayoutState = AnyElement;
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, AnyElement) {
        let t = if cx.reduce_motion() { 0.0 } else { looping::now(PROJECT_PULSE_PERIOD, cx) };
        let element = self.element.take().expect("layout runs once per frame");
        let alpha = alpha(t);
        let element = (self.tint)(element, self.color.opacity(alpha));
        let mut element = match &self.behind {
            None => element.into_any_element(),
            Some(Behind { image, bounds, .. }) => {
                let Bounds { origin, size } = *bounds;
                let picture = img(image.clone()).absolute().left(origin.x).top(origin.y).w(size.width).h(size.height);
                div().relative().child(picture.opacity(1.0 - alpha)).child(element).into_any_element()
            }
        };
        (element.request_layout(window, cx), element)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        element: &mut AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) -> Hitbox {
        element.prepaint(window, cx);
        let around = self.behind.as_ref().map_or(bounds, |b| bounds.union(&(b.bounds + bounds.origin)));
        // Lets the pointer through; what doesn't, and is over it, shows here.
        window.insert_hitbox(around, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        element: &mut AnyElement,
        hitbox: &mut Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        let disc = Disc { center: bounds.center(), radius: self.radius, color: self.color };
        // The pixels gpui draws it on.
        let snapped = |b: Bounds<Pixels>| {
            let snap = |p| window.pixel_snap_point(p);
            Bounds::from_corners(snap(b.origin), snap(b.bottom_right()))
        };
        let behind = self
            .behind
            .as_ref()
            .map(|b| Picture { image: b.image.clone(), bounds: snapped(b.bounds + bounds.origin) });
        let reach = self.behind.as_ref().map_or(self.radius, |b| b.reach.max(self.radius));
        let spot = Spot { disc, behind, viewport: window.viewport_size(), scale: window.scale_factor() };
        let still_motion = cx.reduce_motion();
        let window_id = window.window_handle().window_id();
        let mask = window.content_mask().bounds;
        let painted = DOTS.with(|dots| {
            let mut dots = dots.borrow_mut();
            let (Some(dots), Some(id)) = (dots.get_mut(&window_id), id) else {
                return true;
            };
            let painted = still_motion || dots.layers.get(id).is_none_or(|shown| shown.leaving || shown.spot != spot);
            dots.drawn.push(Drawn {
                id: id.clone(),
                spot,
                hitbox: hitbox.clone(),
                reach,
                cut: mask.intersect(&hitbox.bounds) != hitbox.bounds,
                painted,
            });
            painted
        });
        if !painted {
            return;
        }
        element.paint(window, cx);
        if !still_motion {
            looping::tick(FPS, "project-pulse", window, cx);
        }
    }
}

/// A layer on the window, or a test's stand-in for one.
enum Layer {
    System(breath_layer::BreathLayer),
    #[cfg(test)]
    Fake(tests::FakeLayer),
}

impl Layer {
    fn show(window: &Window, disc: &Disc, behind: Option<&Picture>, breath: &Breath) -> Option<Self> {
        #[cfg(test)]
        if let Some(layer) = tests::FakeLayer::show(disc, behind, breath) {
            return Some(Layer::Fake(layer));
        }
        breath_layer::show(window, disc, behind, breath).map(Layer::System)
    }

    fn set_fps(&self, fps: f32) {
        match self {
            Layer::System(layer) => layer.set_fps(fps),
            #[cfg(test)]
            Layer::Fake(layer) => layer.set_fps(fps),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::rc::Rc;

    use gpui::{div, px, Context, TestAppContext, WindowHandle};

    use super::*;
    use crate::elements::looping::INACTIVE_FPS;

    /// What the stand-in layers did: a test turns them on with [`Fakes::on`].
    #[derive(Default)]
    pub(crate) struct Fakes {
        /// On a window now, by the disc each shows.
        pub(crate) shown: RefCell<Vec<(u64, Disc, f32)>>,
        /// The picture each has behind its disc.
        pub(crate) behind: RefCell<Vec<(u64, Option<Picture>)>>,
        /// How far into its breath each was when it was put there.
        into: RefCell<Vec<Duration>>,
        next: Cell<u64>,
        /// How often windows have drawn.
        pub(crate) frames: Cell<usize>,
    }

    thread_local! {
        static FAKES: RefCell<Option<Rc<Fakes>>> = const { RefCell::new(None) };
    }

    impl Fakes {
        /// Let "the system" animate this test's dots.
        pub(crate) fn on() -> Rc<Self> {
            let fakes = Rc::new(Fakes::default());
            FAKES.with(|f| *f.borrow_mut() = Some(fakes.clone()));
            use_layers();
            fakes
        }

        pub(super) fn count_frame() {
            FAKES.with(|f| f.borrow().iter().for_each(|f| f.frames.set(f.frames.get() + 1)));
        }

        pub(crate) fn count(&self) -> usize {
            self.shown.borrow().len()
        }
    }

    pub(super) struct FakeLayer {
        id: u64,
        fakes: Rc<Fakes>,
    }

    impl FakeLayer {
        pub(super) fn show(disc: &Disc, behind: Option<&Picture>, breath: &Breath) -> Option<Self> {
            let fakes = FAKES.with(|f| f.borrow().clone())?;
            let id = fakes.next.replace(fakes.next.get() + 1);
            fakes.shown.borrow_mut().push((id, *disc, breath.fps));
            fakes.behind.borrow_mut().push((id, behind.cloned()));
            fakes.into.borrow_mut().push(breath.into);
            Some(FakeLayer { id, fakes })
        }

        pub(super) fn set_fps(&self, fps: f32) {
            self.fakes.shown.borrow_mut().iter_mut().filter(|(id, ..)| *id == self.id).for_each(|s| s.2 = fps);
        }
    }

    impl Drop for FakeLayer {
        fn drop(&mut self) {
            self.fakes.shown.borrow_mut().retain(|(id, ..)| *id != self.id);
            self.fakes.behind.borrow_mut().retain(|(id, _)| *id != self.id);
        }
    }

    /// Longer than a still dot ever stays gpui's: [`STILL`], then the end of a
    /// breath in or out.
    const SETTLED: u64 = 1100;

    const GREEN: Hsla = Hsla { h: 0.33, s: 1.0, l: 0.5, a: 1.0 };

    /// A window with a dot, `left` in, and maybe something over it.
    struct Page {
        renders: Rc<Cell<usize>>,
        /// The opacity gpui painted the dot with in its last frame, if it did.
        painted: Rc<Cell<Option<f32>>>,
        left: f32,
        color: Hsla,
        dot: bool,
        behind: Option<Arc<RenderImage>>,
        over: Over,
    }

    /// A picture of 20pt on a side.
    fn picture() -> Arc<RenderImage> {
        Arc::new(RenderImage::new([image::Frame::new(image::RgbaImage::new(20, 20))]))
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Over {
        Nothing,
        /// Blocks the pointer, as a dialog does.
        Dialog,
        /// Blocks nothing, and says where it is.
        Tooltip,
        /// Blocks nothing and is beside the dot.
        TooltipBeside,
        /// Blocks nothing and is over the edge of what's behind the dot alone.
        TooltipOnPicture,
    }

    impl Render for Page {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            frame(window, cx);
            self.renders.set(self.renders.get() + 1);
            self.painted.set(None);
            let painted = self.painted.clone();
            let over = |left: f32| div().absolute().top_0().left(px(left)).size(px(100.0));
            div()
                .relative()
                .size_full()
                .when(self.dot, |d| {
                    let mut dot = breathing(div().size(px(16.0)), "dot", px(5.0), self.color, move |d, color| {
                        let painted = painted.clone();
                        d.child(canvas(|_, _, _| {}, move |_, _, _, _| painted.set(Some(color.a))).size_full())
                    });
                    if let Some(image) = &self.behind {
                        dot = dot.behind(Behind {
                            image: image.clone(),
                            bounds: Bounds::new(point(px(-6.0), px(-6.0)), gpui::size(px(20.0), px(20.0))),
                            reach: px(7.0),
                        });
                    }
                    d.child(div().absolute().top(px(10.0)).left(px(self.left)).child(dot))
                })
                .map(|d| match self.over {
                    Over::Nothing => d,
                    Over::Dialog => d.child(over(0.0).occlude()),
                    Over::Tooltip => d.child(over(0.0).child(cover())),
                    Over::TooltipBeside => d.child(over(200.0).child(cover())),
                    // The dot ends at 23, what's behind it at 24.
                    Over::TooltipOnPicture => d.child(over(23.5).child(cover())),
                })
        }
    }

    struct Rig<'a> {
        cx: &'a mut TestAppContext,
        window: WindowHandle<Page>,
        renders: Rc<Cell<usize>>,
        painted: Rc<Cell<Option<f32>>>,
        fakes: Rc<Fakes>,
    }

    impl<'a> Rig<'a> {
        fn open(cx: &'a mut TestAppContext) -> Self {
            cx.update(|cx| cx.set_reduce_motion(false));
            let fakes = Fakes::on();
            let (renders, painted) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(None)));
            let (r, p) = (renders.clone(), painted.clone());
            let window = cx.add_window(move |_, _| Page {
                renders: r,
                painted: p,
                left: 10.0,
                color: GREEN,
                dot: true,
                behind: None,
                over: Over::Nothing,
            });
            window.update(cx, |_, window, _| window.activate_window()).unwrap();
            cx.run_until_parked();
            Rig { cx, window, renders, painted, fakes }
        }

        /// Let `ms` go by; the window's draws in that time.
        fn wait(&mut self, ms: u64) -> usize {
            let first = self.renders.get();
            for _ in 0..ms / 5 {
                self.cx.executor().advance_clock(Duration::from_millis(5));
                self.cx.run_until_parked();
            }
            self.renders.get() - first
        }

        fn change(&mut self, change: impl FnOnce(&mut Page)) {
            self.window
                .update(self.cx, |page, _, cx| {
                    change(page);
                    cx.notify();
                })
                .unwrap();
            self.cx.run_until_parked();
        }

        /// A page whose dot the system has.
        fn handed_over(cx: &'a mut TestAppContext) -> Self {
            let mut rig = Self::open(cx);
            rig.wait(SETTLED);
            assert_eq!(rig.fakes.count(), 1, "the system has the dot");
            assert_eq!(rig.painted.get(), None, "and gpui doesn't paint it");
            rig
        }
    }

    #[gpui::test]
    fn a_still_dot_is_the_systems_and_draws_nothing(cx: &mut TestAppContext) {
        let mut rig = Rig::open(cx);
        assert_eq!(rig.fakes.count(), 0, "gpui's until it has been still");
        assert!(rig.painted.get().is_some());
        assert!((3..=6).contains(&rig.wait(300)), "15 a second meanwhile");

        rig.wait(SETTLED);
        let (_, disc, fps) = rig.fakes.shown.borrow()[0];
        assert_eq!((disc.center, disc.radius), (point(px(18.0), px(18.0)), px(5.0)), "right where it was");
        assert_eq!((disc.color, fps), (GREEN, FPS));
        assert_eq!(rig.painted.get(), None);
        assert_eq!(rig.wait(10_000), 0, "no draws in 10 s");
    }

    #[gpui::test]
    fn the_system_goes_on_where_the_breath_was(cx: &mut TestAppContext) {
        let rig = Rig::handed_over(cx);
        let epoch = rig.fakes.into.borrow()[0];
        // The clock the loops share, not the moment the layer was made.
        assert!((STILL..Duration::from_millis(SETTLED)).contains(&epoch), "{epoch:?}");
    }

    /// Both are on screen for a frame: gpui's last one and the first with the
    /// layer. With `a` of each, that is `1 - (1 - a)²` of a dot.
    #[gpui::test]
    fn a_dot_is_handed_over_when_two_of_it_look_like_one(cx: &mut TestAppContext) {
        let mut rig = Rig::handed_over(cx);
        for step in 0..12 {
            rig.change(|p| p.left = 20.0 + step as f32);
            rig.wait(SETTLED + 37 * step);
            assert_eq!(rig.fakes.count(), 1);
            let into = *rig.fakes.into.borrow().last().unwrap();
            let a = alpha((into.as_secs_f32() / PROJECT_PULSE_PERIOD.as_secs_f32()).fract());
            assert!(a * (1.0 - a) < 0.02, "handed over at {a}");
        }
        for fps in [FPS, INACTIVE_FPS] {
            let interval = 1.0 / fps;
            let hit = |start: f32| {
                let draws = (PROJECT_PULSE_PERIOD.as_secs_f32() / 2.0 / interval).ceil() as usize + 1;
                (0..draws).any(|n| turning(Duration::from_secs_f32(start + n as f32 * interval), fps))
            };
            assert!((0..100).all(|start| hit(start as f32 * 0.011)), "whenever the draws at {fps} fall");
        }
    }

    #[gpui::test]
    fn what_is_behind_a_dot_goes_to_the_system_and_back_with_it(cx: &mut TestAppContext) {
        let mut rig = Rig::open(cx);
        let (one, other) = (picture(), picture());
        rig.change(|p| p.behind = Some(one.clone()));
        rig.wait(SETTLED);
        let shown = |rig: &Rig| rig.fakes.behind.borrow().first().and_then(|(_, b)| b.clone());
        let at = Bounds::new(point(px(4.0), px(4.0)), gpui::size(px(20.0), px(20.0)));
        assert_eq!(shown(&rig), Some(Picture { image: one, bounds: at }), "right where gpui had it");
        assert_eq!((rig.fakes.count(), rig.painted.get()), (1, None));
        assert_eq!(rig.wait(10_000), 0, "no draws in 10 s");

        // Another picture in its place is gpui's in that very frame.
        rig.change(|p| p.behind = Some(other.clone()));
        assert_eq!(rig.fakes.count(), 0);
        assert!(rig.painted.get().is_some());
        rig.wait(SETTLED);
        assert_eq!(shown(&rig).map(|b| b.image), Some(other));

        rig.change(|p| p.over = Over::TooltipOnPicture);
        assert_eq!(rig.fakes.count(), 0, "its edge is covered, the dot isn't");
        assert!(rig.painted.get().is_some());
    }

    /// A dot taken back is never missing: its layer stays until gpui has
    /// painted it.
    #[gpui::test]
    fn a_layer_stays_until_gpui_has_painted_its_dot(cx: &mut TestAppContext) {
        let rig = Rig::handed_over(cx);
        let (fakes, painted) = (rig.fakes.clone(), rig.painted.clone());
        rig.cx
            .update_window(rig.window.into(), |page, window, cx| {
                page.downcast::<Page>().unwrap().update(cx, |page, _| page.over = Over::Dialog);
                window.draw(cx).clear(cx);
                settle(window, cx);
                assert_eq!((fakes.count(), painted.get()), (1, None), "the frame that covers it");
                window.draw(cx).clear(cx);
                assert!(painted.get().is_some(), "the next has it from gpui");
                settle(window, cx);
                assert_eq!(fakes.count(), 0);
            })
            .unwrap();
    }

    #[gpui::test]
    fn a_dot_that_moves_or_changes_is_gpuis_in_that_very_frame(cx: &mut TestAppContext) {
        let mut rig = Rig::handed_over(cx);
        for change in [(|p| p.left = 40.0) as fn(&mut Page), |p| p.color = Hsla { h: 0.5, ..GREEN }] {
            rig.change(change);
            assert!(rig.painted.get().is_some(), "painted at once");
            assert_eq!(rig.fakes.count(), 0, "its old layer gone with it");
            rig.wait(SETTLED);
            assert_eq!((rig.fakes.count(), rig.painted.get()), (1, None), "the system's again, still");
            assert_eq!(rig.wait(1000), 0);
        }
        assert_eq!(rig.fakes.shown.borrow()[0].1.center.x, px(48.0), "where it moved to");
    }

    #[gpui::test]
    fn gpui_draws_a_dot_with_anything_over_it(cx: &mut TestAppContext) {
        let mut rig = Rig::handed_over(cx);
        for over in [Over::Dialog, Over::Tooltip] {
            rig.change(|p| p.over = over);
            assert_eq!(rig.fakes.count(), 0, "a layer would be over it");
            assert!(rig.painted.get().is_some(), "so gpui paints it, under it");
            let draws = rig.wait(1000);
            assert!((13..=16).contains(&draws), "breathing: {draws} draws in 1 s");
            assert_eq!(rig.fakes.count(), 0, "for as long as it's there");
            rig.change(|p| p.over = Over::Nothing);
            rig.wait(SETTLED);
            assert_eq!((rig.fakes.count(), rig.painted.get()), (1, None));
        }
        rig.change(|p| p.over = Over::TooltipBeside);
        assert_eq!((rig.fakes.count(), rig.painted.get()), (1, None), "beside it is no matter");
    }

    #[gpui::test]
    fn a_dot_that_goes_takes_its_layer_along(cx: &mut TestAppContext) {
        let mut rig = Rig::handed_over(cx);
        rig.change(|p| p.dot = false);
        assert_eq!(rig.fakes.count(), 0);
        assert_eq!(rig.wait(1000), 0, "and nothing goes on drawing");
    }

    #[gpui::test]
    fn an_unfocused_window_keeps_its_slower_pace(cx: &mut TestAppContext) {
        let mut rig = Rig::handed_over(cx);
        let other = rig.cx.add_window(|_, _| gpui::Empty);
        other.update(rig.cx, |_, window, _| window.activate_window()).unwrap();
        rig.change(|_| ());
        assert!(!rig.window.update(rig.cx, |_, window, _| window.is_window_active()).unwrap());
        assert_eq!(rig.fakes.count(), 1, "still the system's");
        assert_eq!(rig.fakes.shown.borrow()[0].2, INACTIVE_FPS);
        assert_eq!(rig.wait(1000), 0);
    }

    #[gpui::test]
    fn reduce_motion_holds_the_dot_at_its_peak(cx: &mut TestAppContext) {
        let mut rig = Rig::handed_over(cx);
        rig.cx.update(|cx| cx.set_reduce_motion(true));
        rig.cx.run_until_parked();
        assert_eq!((rig.fakes.count(), rig.painted.get()), (0, Some(1.0)), "gpui's, fully opaque");
        assert_eq!(rig.wait(1000), 0);
        rig.cx.update(|cx| cx.set_reduce_motion(false));
        rig.wait(SETTLED);
        assert_eq!(rig.fakes.count(), 1);
    }

    /// With no layers (Linux, Windows, an offscreen render) gpui draws it.
    #[gpui::test]
    fn without_layers_gpui_breathes_the_dot(cx: &mut TestAppContext) {
        let mut rig = Rig::open(cx);
        FAKES.with(|f| *f.borrow_mut() = None);
        rig.wait(1000);
        let draws = rig.wait(1000);
        assert!((13..=16).contains(&draws), "{draws} draws in 1 s");
        assert!(rig.painted.get().is_some());
    }

    #[test]
    fn a_breath_starts_and_ends_at_its_peak_and_fades_right_out() {
        assert_eq!((alpha(0.0), alpha(0.5), alpha(1.0)), (1.0, 0.0, 1.0));
        assert!(alpha(0.25) > 0.0 && alpha(0.25) < 1.0);
    }
}
