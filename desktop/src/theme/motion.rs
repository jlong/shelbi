//! Taskpage's motion, in gpui: its easing curve, the springs its selections
//! slide on, the sliding selection itself, and the color fades its controls
//! hover with.
//!
//! - Menus, popovers and the palette open with Taskpage's slide-and-fade:
//!   8px of travel and opacity on `cubic-bezier(0.16, 1, 0.3, 1)`
//!   ([`ease_out_expo`]), 200ms for a menu ([`MENU_IN`]), 400ms for the
//!   palette ([`DIALOG_IN`]). The tab bar's `+` turns into the New tab on the
//!   same curve over 240ms ([`TAB_MORPH`]).
//! - The selected row's chip slides to a newly selected row on a spring with
//!   a slight overshoot, tracked by a [`SlideTrack`]. The selected project
//!   tab's pill slides between the tabs the same way. The farther it goes,
//!   the longer it takes, as a thing pushed by a steady force does
//!   ([`slide_time`], [`slide_spring`]). Nothing below travels, so it keeps
//!   one time. The window's card ([`super::card`]) slides so between its
//!   regions when the keyboard moves, in half the time: its regions are big
//!   and far apart ([`SlideTrack::shared_taking`]).
//! - Clickable things fade their fill on hover and press ([`fill_layer`])
//!   instead of switching it, over about 200ms (Taskpage's
//!   `transition-colors`).
//! - A switch's knob slides across and its track crossfades between its
//!   off and on fills when it changes, never on first paint
//!   ([`SWITCH_SPRING`], about 185ms).
//!
//! Reduce Motion (System Settings ▸ Accessibility ▸ Display) makes every one
//! of them instant: [`sync_reduce_motion`] hands the system setting to gpui,
//! whose animations then render their end state, and a [`SlideTrack`] is told
//! when it retargets.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    canvas, div, prelude::*, px, AnimationExt, App, Bounds, Corners, DispatchPhase, Div, HitboxBehavior, Hsla,
    MouseExitEvent, MouseMoveEvent, Pixels, Point, Rgba, SharedString, SpringAnimation, SpringConfig,
    SpringState, Stateful, Window, WindowId,
};

/// A menu's slide-and-fade in (the switcher, a dropdown): Taskpage's
/// `slide-up-and-fade` at the menu's pace.
pub const MENU_IN: Duration = Duration::from_millis(200);
/// The palette's slide-and-fade in (Taskpage's 400ms).
pub const DIALOG_IN: Duration = Duration::from_millis(400);
/// The tab bar's `+` turning into the New tab and back (its `+` rotating to
/// an `×`, its label sliding out): a menu's pace, a touch longer for the
/// tab's travel.
pub const TAB_MORPH: Duration = Duration::from_millis(240);
/// How far a menu or dialog travels as it fades in.
pub const SLIDE_PX: f32 = 8.0;
/// A Changelog image growing from its place in the column into the
/// lightbox ([`ease_out_smooth`]), the scrim fading in with it.
pub const LIGHTBOX_GROW: Duration = Duration::from_millis(380);

/// The damping ratio of a slide's spring: framer-motion's `bounce: 0.25`,
/// which passes its target by 3% of the way there. A slide long enough for
/// that to be more than [`SLIDE_OVERSHOOT`] is damped harder.
const SLIDE_DAMPING: f32 = 0.75;
/// The hardest a slide's spring is damped. Past this it creeps the last few
/// points instead of arriving.
const SLIDE_DAMPING_MAX: f32 = 0.95;
/// The most points a slide passes its target by, at any distance.
const SLIDE_OVERSHOOT: f32 = 3.5;
/// The quickest a slide arrives in seconds, however near its target. The
/// next row of the sidebar is about here.
const SLIDE_MIN: f32 = 0.166;
/// The longest a slide takes to arrive in seconds, from about 1400pt on: far
/// enough to see it travel, short of waiting for it.
const SLIDE_MAX: f32 = 0.48;
/// The most of a slide's time one frame plays where the slide is paced
/// ([`SlideTrack::pace`]): a frame and a half at 60Hz, so frames on time
/// never hold one up. It is the same for a quicker track, whose frames are no
/// closer together.
const SLIDE_STEP: Duration = Duration::from_millis(25);
/// Between two frames this far apart nobody was watching (the window was
/// hidden): the slide is over, not held up.
const SLIDE_UNSEEN: Duration = Duration::from_secs(1);
/// A hover or press fade: critically damped (no overshoot), settled in about
/// 200ms.
pub const FADE_SPRING: SpringConfig = SpringConfig::new(900.0, 60.0, 1.0);
/// A switch's knob sliding across and its track's color crossfading, as a
/// macOS switch does: critically damped at 36 rad/s, so it settles within
/// 1% of its travel in about 185ms. A toggle mid-way retargets from where
/// the knob is, keeping its velocity.
pub const SWITCH_SPRING: SpringConfig = SpringConfig::new(1296.0, 72.0, 1.0);
/// How close a switch's spring (0 off, 1 on) comes before it rests: a
/// hundredth of the knob's travel, well under a pixel.
pub const SWITCH_EPSILON: f32 = 0.01;
/// A slide settles once it is within half a pixel of its row.
const SETTLE_PX: f32 = 0.5;

/// Taskpage's `cubic-bezier(0.16, 1, 0.3, 1)`: fast out, a long soft
/// landing.
pub fn ease_out_expo(t: f32) -> f32 {
    cubic_bezier(0.16, 1.0, 0.3, 1.0, t)
}

/// `cubic-bezier(0.32, 0.72, 0, 1)`: a quick start that glides to a stop
/// with no snap at either end, for a thing that grows or travels across the
/// window (the lightbox's image).
pub fn ease_out_smooth(t: f32) -> f32 {
    cubic_bezier(0.32, 0.72, 0.0, 1.0, t)
}

/// [`ease_out_expo`] played backwards in time: an animation on it retraces,
/// frame for frame, the way one on `ease_out_expo` came (a pane sliding back
/// out the way it slid in).
pub fn ease_out_expo_reversed(t: f32) -> f32 {
    1.0 - ease_out_expo(1.0 - t)
}

/// A CSS `cubic-bezier(x1, y1, x2, y2)` at time `t` (0..=1): solve the curve's
/// x for `t` (Newton, then bisection), and return its y there.
pub fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let bez = |a: f32, b: f32, s: f32| {
        let u = 1.0 - s;
        3.0 * u * u * s * a + 3.0 * u * s * s * b + s * s * s
    };
    let d_bez = |a: f32, b: f32, s: f32| {
        let u = 1.0 - s;
        3.0 * u * u * a + 6.0 * u * s * (b - a) + 3.0 * s * s * (1.0 - b)
    };
    let mut s = t;
    for _ in 0..8 {
        let err = bez(x1, x2, s) - t;
        if err.abs() < 1e-5 {
            return bez(y1, y2, s);
        }
        let d = d_bez(x1, x2, s);
        if d.abs() < 1e-6 {
            break;
        }
        s = (s - err / d).clamp(0.0, 1.0);
    }
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    s = t;
    for _ in 0..32 {
        let x = bez(x1, x2, s);
        if (x - t).abs() < 1e-5 {
            break;
        }
        if x < t {
            lo = s;
        } else {
            hi = s;
        }
        s = (lo + hi) / 2.0;
    }
    bez(y1, y2, s)
}

/// Hand the system's Reduce Motion setting to gpui, so its own animations
/// (the hover fades, the palette's pulse) render their end state. Cheap
/// enough to call on every window activation.
pub fn sync_reduce_motion(cx: &mut App) {
    cx.set_reduce_motion(crate::platform::motion::reduce_motion());
}

/// The rows a selection chip can slide between, measured as they paint, and
/// the chip's motion between them.
///
/// The chip is drawn inline under its row while it rests (so it scrolls and
/// clips with the row, exactly), and as a floating layer under the rows
/// while it slides: [`SlideTrack::select`] starts a slide when the selection
/// moves to another measured row, and [`SlideTrack::frame`] gives the
/// floating chip's bounds each frame until it settles. Rows report their
/// bounds through [`probe`], the layer its origin through [`origin_probe`].
#[derive(Debug)]
pub struct SlideTrack {
    /// How much of [`slide_time`] its slides take: 1, but where they are
    /// quicker ([`Self::shared_taking`]).
    share: f32,
    /// Each row's bounds in window coordinates, from the last frame it
    /// painted in.
    measured: HashMap<SharedString, Bounds<Pixels>>,
    /// The floating layer's origin, in window coordinates.
    origin: Option<Point<Pixels>>,
    target: Option<SharedString>,
    motion: Option<Slide>,
}

/// A slide under way: the state of x, y, width and height when it last
/// retargeted, and the one spring that moves all four.
#[derive(Debug, Clone, Copy)]
struct Slide {
    start: Instant,
    /// When [`SlideTrack::pace`] last saw a frame of it.
    paced_at: Instant,
    from: [SpringState; 4],
    spring: SpringConfig,
    /// A frame has shown it away from `from`: its spring is settled on.
    moved: bool,
}

pub type SharedTrack = Rc<RefCell<SlideTrack>>;

impl Default for SlideTrack {
    fn default() -> Self {
        Self {
            share: 1.0,
            measured: HashMap::new(),
            origin: None,
            target: None,
            motion: None,
        }
    }
}

impl SlideTrack {
    pub fn shared() -> SharedTrack {
        Rc::new(RefCell::new(Self::default()))
    }

    /// A track whose slides take `share` of the time others do at every
    /// distance: the same motion, played faster.
    pub fn shared_taking(share: f32) -> SharedTrack {
        Rc::new(RefCell::new(Self { share, ..Self::default() }))
    }

    /// Point the chip at `key` (`None`: no row is selected). When it moves
    /// from one measured row to another, the chip slides from where it is
    /// (mid-slide included, keeping its velocity, in the time the distance
    /// left takes); otherwise, and under `reduce_motion` (asked only on a
    /// change), it jumps.
    pub fn select(&mut self, key: Option<SharedString>, now: Instant, reduce_motion: impl FnOnce() -> bool) {
        if key == self.target {
            return;
        }
        let from = self
            .motion
            .and_then(|m| self.target.as_ref().and_then(|t| self.measured.get(t)).map(|to| state_at(m, rect(*to), now)))
            .or_else(|| {
                let old = self.target.as_ref().and_then(|t| self.measured.get(t))?;
                Some(rect(*old).map(|position| SpringState {
                    position,
                    velocity: 0.0,
                }))
            });
        let to = key.as_ref().and_then(|k| self.measured.get(k)).map(|to| rect(*to));
        self.motion = match (from, to) {
            (Some(from), Some(to)) if !reduce_motion() => Some(Slide {
                start: now,
                paced_at: now,
                from,
                spring: slide_spring(from, to, self.share),
                moved: false,
            }),
            _ => None,
        };
        self.target = key;
    }

    /// The floating chip's bounds now, relative to the layer, while a slide
    /// runs; `None` once it has settled (the row draws its own chip again).
    pub fn frame(&mut self, now: Instant) -> Option<Bounds<Pixels>> {
        let mut motion = self.motion?;
        let to = self.target.as_ref().and_then(|t| self.measured.get(t)).copied();
        let (Some(to), Some(origin)) = (to, self.origin) else {
            self.motion = None;
            return None;
        };
        let target = rect(to);
        // Until it moves, its row may still turn out to be elsewhere (one
        // not painted yet ([`Self::expect`]), or closing the gap a closed
        // tab left): the distance is the one to where it is by then. No
        // spring has moved it yet, so changing it can't show.
        if !motion.moved {
            motion.spring = slide_spring(motion.from, target, self.share);
            motion.moved = now > motion.start;
            self.motion = Some(motion);
        }
        let state = state_at(motion, target, now);
        let settled = state
            .iter()
            .zip(target)
            .all(|(s, t)| motion.spring.is_settled(*s, t, SETTLE_PX));
        // Its first frame is always drawn: a row standing in for one not yet
        // painted ([`Self::expect`]) may be the one it starts on.
        if settled && now > motion.start {
            self.motion = None;
            return None;
        }
        let [x, y, w, h] = state.map(|s| s.position);
        Some(Bounds::new(
            gpui::point(px(x) - origin.x, px(y) - origin.y),
            gpui::size(px(w.max(0.0)), px(h.max(0.0))),
        ))
    }

    /// End a slide under way: the selected row draws its own chip at once.
    pub fn land(&mut self) {
        self.motion = None;
    }

    /// A frame is being drawn at `now`: hold a slide to [`SLIDE_STEP`] of its
    /// time since the last one, so it plays through a frame that took long to
    /// build (the first of a new project's) instead of skipping past it. Call
    /// it before [`Self::frame`].
    pub fn pace(&mut self, now: Instant) {
        if let Some(m) = self.motion.as_mut() {
            let gap = now.saturating_duration_since(m.paced_at);
            if gap < SLIDE_UNSEEN {
                m.start += gap.saturating_sub(SLIDE_STEP);
            }
            m.paced_at = now;
        }
    }

    /// `key`'s row is about to paint for the first time, where `like`'s was:
    /// it can be slid to already, and says where it is itself once painted.
    pub fn expect(&mut self, key: &SharedString, like: &str) {
        if !self.measured.contains_key(key) {
            if let Some(bounds) = self.measured.get(like).copied() {
                self.measured.insert(key.clone(), bounds);
            }
        }
    }

    /// `key`'s row is at `bounds` of the window: for a layer with no rows of
    /// its own to measure, drawn from the window's corner.
    pub fn put(&mut self, key: &SharedString, bounds: Bounds<Pixels>) {
        self.origin = Some(Point::default());
        self.measured.insert(key.clone(), bounds);
    }

    /// Where each row is, as last painted.
    pub fn rows(&self) -> impl Iterator<Item = (&SharedString, Bounds<Pixels>)> {
        self.measured.iter().map(|(key, bounds)| (key, *bounds))
    }

    /// The row selected.
    pub fn selected(&self) -> Option<&SharedString> {
        self.target.as_ref()
    }

    /// Forget the rows `keep` doesn't, gone from the layer.
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.measured.retain(|key, _| keep(key));
    }

    #[cfg(any(test, feature = "visual-check"))]
    pub fn is_sliding(&self) -> bool {
        self.motion.is_some()
    }

    fn measure(&mut self, key: SharedString, bounds: Bounds<Pixels>) {
        self.measured.insert(key, bounds);
    }
}

fn rect(b: Bounds<Pixels>) -> [f32; 4] {
    [
        b.origin.x.as_f32(),
        b.origin.y.as_f32(),
        b.size.width.as_f32(),
        b.size.height.as_f32(),
    ]
}

fn state_at(m: Slide, target: [f32; 4], now: Instant) -> [SpringState; 4] {
    let dt = now.saturating_duration_since(m.start).as_secs_f32();
    let mut out = m.from;
    for (s, t) in out.iter_mut().zip(target) {
        *s = m.spring.step(*s, t, dt);
    }
    out
}

/// How long a slide of `distance` points takes to arrive, in seconds. A
/// thing pushed by a steady force takes time in proportion to the square
/// root of the distance; this adds a start, so that a near one is as quick
/// as it needs to be without a far one being slow. 40pt take 170ms, 120pt
/// 215ms, 300pt 280ms, 600pt 350ms and 1200pt 455ms.
fn slide_time(distance: f32) -> f32 {
    (0.105 + 0.0101 * distance.sqrt()).clamp(SLIDE_MIN, SLIDE_MAX)
}

/// How long a slide from `from` to `to` takes to arrive on a track of the
/// usual pace, for a test of a view's.
#[cfg(test)]
pub fn arrival(from: Bounds<Pixels>, to: Bounds<Pixels>) -> Duration {
    let gap = |a: Pixels, b: Pixels, c: Pixels, d: Pixels| (a - b).abs().max((c - d).abs()).as_f32();
    let across = gap(from.left(), to.left(), from.right(), to.right());
    let down = gap(from.top(), to.top(), from.bottom(), to.bottom());
    Duration::from_secs_f32(slide_time(across.hypot(down)))
}

/// The spring that takes a shape in the state `from` (x, y, width, height)
/// to `to`: one for all four, so that it arrives as one piece.
///
/// The distance is how far the corner with the farthest to go is from its
/// place. A shape that grows without moving has corners that travel, so
/// growing counts as moving does.
///
/// The spring's frequency is the one that gets there in `share` of
/// [`slide_time`] from rest. One already under way keeps its speed, and gets there sooner or
/// later for it. If any edge would pass its place by more than
/// [`SLIDE_OVERSHOOT`], the spring is damped harder; if that isn't enough
/// (it comes in fast at a target close by), it is made stiffer, to brake in
/// the room there is.
fn slide_spring(from: [SpringState; 4], to: [f32; 4], share: f32) -> SpringConfig {
    // The left, top, right and bottom edges, each from its place.
    let [x, y, w, h] = [0, 1, 2, 3].map(|i| SpringState {
        position: from[i].position - to[i],
        velocity: from[i].velocity,
    });
    let far = |near: SpringState, size: SpringState| SpringState {
        position: near.position + size.position,
        velocity: near.velocity + size.velocity,
    };
    let edges = [x, y, far(x, w), far(y, h)];
    let gap = |a: SpringState, b: SpringState| a.position.abs().max(b.position.abs());
    let distance = gap(edges[0], edges[2]).hypot(gap(edges[1], edges[3]));

    let (mut damping, mut time) = (SLIDE_DAMPING, share * slide_time(distance));
    loop {
        let spring = spring_arriving_in(time, damping);
        if edges.iter().all(|edge| overshoot(spring, *edge) <= SLIDE_OVERSHOOT) {
            return spring;
        }
        if damping < SLIDE_DAMPING_MAX {
            damping = (damping + 0.01).min(SLIDE_DAMPING_MAX);
        } else {
            time *= 0.9;
        }
    }
}

/// The spring with the ratio `damping` (under 1) that first reaches its
/// target `time` seconds after it leaves rest.
fn spring_arriving_in(time: f32, damping: f32) -> SpringConfig {
    let frequency = (std::f32::consts::PI - damping.acos()) / ((1.0 - damping * damping).sqrt() * time);
    SpringConfig::new(frequency * frequency, 2.0 * damping * frequency, 1.0)
}

/// How far `spring` (underdamped) takes `edge`, whose place is 0, past that
/// place. An edge moving away from its place carries on that way first; that
/// is not counted.
fn overshoot(spring: SpringConfig, edge: SpringState) -> f32 {
    let (frequency, damping) = spring.canonical();
    let decay = damping * frequency;
    let damped = frequency * (1.0 - damping * damping).sqrt();
    // It turns around every half period. The first turn is past its place,
    // or on the side it came from (at once, from rest) and the next one is.
    let half = std::f32::consts::PI / damped;
    let first = (edge.velocity * damped)
        .atan2(frequency * frequency * edge.position + decay * edge.velocity)
        .rem_euclid(std::f32::consts::PI)
        / damped;
    let turn = spring.step(edge, 0.0, first).position;
    if turn * edge.position <= 0.0 {
        turn.abs()
    } else {
        spring.step(edge, 0.0, first + half).position.abs()
    }
}

/// An invisible element filling its row that records the row's bounds into
/// `track` under `key` each frame. The row needs `.relative()`.
pub fn probe(track: &SharedTrack, key: impl Into<SharedString>) -> impl IntoElement {
    let (track, key) = (track.clone(), key.into());
    canvas(
        move |bounds, _, _| track.borrow_mut().measure(key, bounds),
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// An invisible element at the floating layer's top-left that records its
/// origin. The layer needs `.relative()`.
pub fn origin_probe(track: &SharedTrack) -> impl IntoElement {
    let track = track.clone();
    canvas(
        move |bounds, _, _| track.borrow_mut().origin = Some(bounds.origin),
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_0()
}

/// The floating chip at `bounds` (from [`SlideTrack::frame`]), painted by
/// `paint`: absolutely positioned in the layer.
pub fn floating_chip(bounds: Bounds<Pixels>, paint: impl FnOnce(Div) -> Div) -> Div {
    paint(
        div()
            .debug_selector(|| "sliding-chip".into())
            .absolute()
            .left(bounds.origin.x)
            .top(bounds.origin.y)
            .w(bounds.size.width)
            .h(bounds.size.height),
    )
}

// ---- Hover and press fades -------------------------------------------------

/// What the pointer is doing to each fading element, by key. The UI thread
/// owns it. The element's hover listener writes it as the pointer moves, and
/// the element's own hit test overrules that every frame it paints
/// ([`paint_pointer`]), so the state can't outlive the element's place under
/// the pointer.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Pointer {
    hovered: bool,
    pressed: bool,
    /// Held by [`hold_pointer`]: the hit test and the sweep leave it alone.
    held: bool,
    /// The window and frame (a [`Frame::serial`]) that last painted the
    /// key's element, and its hovered and pressed as that frame's render
    /// read them.
    painted: Option<(WindowId, u64, bool, bool)>,
}

impl Pointer {
    fn fill(&self) -> (bool, bool) {
        (self.hovered, self.pressed)
    }
}

/// A window's paint passes over its fading elements.
#[derive(Debug, Default)]
struct Frame {
    /// Counts the window's frames that painted a fade.
    serial: u64,
    /// The frame `serial` is still painting (its sweep hasn't run).
    open: bool,
    /// The pointer left the window. gpui keeps its last position inside, so
    /// the hit test alone would keep finding the element there.
    left: bool,
}

thread_local! {
    static POINTERS: RefCell<HashMap<SharedString, Pointer>> = RefCell::new(HashMap::new());
    static FRAMES: RefCell<HashMap<WindowId, Frame>> = RefCell::new(HashMap::new());
}

/// Forget every control's pointer state, so a fresh offscreen window starts
/// with nothing hovered or pressed (the state is keyed by id, not window).
#[cfg(any(test, feature = "visual-check"))]
pub fn reset_pointers() {
    POINTERS.with(|p| p.borrow_mut().clear());
    FRAMES.with(|f| f.borrow_mut().clear());
}

/// Hold `key` hovered, and pressed too if `pressed`, as if under the
/// pointer: the components sheet's buttons in their hover and press fills
/// (a fill layer mounted after this starts at that fill). It stays held
/// wherever the real pointer is, until [`reset_pointers`].
#[cfg(any(test, feature = "visual-check"))]
pub fn hold_pointer(key: impl Into<SharedString>, pressed: bool) {
    POINTERS.with(|p| {
        let mut map = p.borrow_mut();
        let entry = map.entry(key.into()).or_default();
        entry.hovered = true;
        entry.pressed = pressed;
        entry.held = true;
    });
}

/// Whether `key`'s element is hovered, as its fill layer sees it: what its
/// fill fades toward this frame. Lets a fading element's content follow its
/// fill (a table row's actions show while the row's fill is up).
pub fn is_hovered(key: &str) -> bool {
    pointer(&SharedString::from(key.to_string())).hovered
}

/// Whether `key`'s element is pressed, as its fill layer sees it.
#[cfg(test)]
pub fn is_pressed(key: &str) -> bool {
    pointer(&SharedString::from(key.to_string())).pressed
}

fn pointer(key: &SharedString) -> Pointer {
    POINTERS.with(|p| p.borrow().get(key).copied().unwrap_or_default())
}

fn set_pointer(key: &SharedString, f: impl FnOnce(&mut Pointer)) -> bool {
    POINTERS.with(|p| {
        let mut map = p.borrow_mut();
        let entry = map.entry(key.clone()).or_default();
        let before = entry.fill();
        if entry.held {
            return false;
        }
        f(entry);
        entry.fill() != before
    })
}

/// Settle `key`'s pointer state from the hit test of the frame painting its
/// element: `under` is whether the element's hitbox is under the pointer.
/// The first fade a window paints each frame opens the frame: it listens for
/// the pointer leaving the window and coming back, and defers
/// [`close_frame`] until the frame has painted.
fn paint_pointer(key: &SharedString, under: bool, window: &mut Window, cx: &mut App) {
    let id = window.window_handle().window_id();
    let (serial, opened, left) = FRAMES.with(|f| {
        let mut f = f.borrow_mut();
        let frame = f.entry(id).or_default();
        let opened = !frame.open;
        if opened {
            frame.serial += 1;
            frame.open = true;
        }
        (frame.serial, opened, frame.left)
    });
    if opened {
        window.on_mouse_event(move |_: &MouseExitEvent, phase, window, _| {
            if phase == DispatchPhase::Bubble && set_left(id, true) {
                window.refresh();
            }
        });
        window.on_mouse_event(move |_: &MouseMoveEvent, phase, _, _| {
            if phase == DispatchPhase::Capture {
                set_left(id, false);
            }
        });
        window.defer(cx, move |window, _| close_frame(id, serial, window));
    }
    let under = under && !left;
    POINTERS.with(|p| {
        let mut map = p.borrow_mut();
        let entry = map.entry(key.clone()).or_default();
        if entry.held {
            return;
        }
        match entry.painted {
            // Another element with the same key, in the same frame: hovered
            // if either is, so the two can't flip it back and forth.
            Some((w, s, ..)) if w == id && s == serial => entry.hovered |= under,
            _ => {
                entry.painted = Some((id, serial, entry.hovered, entry.pressed));
                entry.hovered = under;
            }
        }
        if !entry.hovered {
            entry.pressed = false;
        }
    });
}

fn set_left(id: WindowId, left: bool) -> bool {
    FRAMES.with(|f| {
        let mut f = f.borrow_mut();
        let frame = f.entry(id).or_default();
        std::mem::replace(&mut frame.left, left) != left
    })
}

/// After frame `serial` of window `id` has painted: forget the keys whose
/// elements it didn't paint (unmounted, or scrolled out of a list), and
/// redraw if its hit tests changed what its render showed.
fn close_frame(id: WindowId, serial: u64, window: &mut Window) {
    FRAMES.with(|f| {
        if let Some(frame) = f.borrow_mut().get_mut(&id) {
            if frame.serial == serial {
                frame.open = false;
            }
        }
    });
    let changed = POINTERS.with(|p| {
        let mut changed = false;
        p.borrow_mut().retain(|_, entry| match entry.painted {
            _ if entry.held => true,
            Some((w, s, hovered, pressed)) if w == id => {
                if s == serial {
                    changed |= entry.fill() != (hovered, pressed);
                    true
                } else {
                    changed |= entry.hovered || entry.pressed;
                    false
                }
            }
            _ => true,
        });
        changed
    });
    if changed {
        window.refresh();
    }
}

/// An invisible element filling a fading element, whose own hitbox (in front
/// of the element's, behind its content) tells [`paint_pointer`] whether the
/// element is under the pointer this frame: hovered as gpui's own hover
/// listener counts it, so not while dragging or after a key press.
fn pointer_probe(key: SharedString) -> impl IntoElement {
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |_, hitbox, window, cx| {
            let under = !cx.has_active_drag() && hitbox.is_hovered(window);
            paint_pointer(&key, under, window, cx);
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// A fill that fades between `rest`, `hover` and `pressed` as the pointer
/// enters, leaves and presses `el`: a layer under `el`'s content (added as
/// its first child) with `el`'s own corner `radius`. The fade follows the
/// key, not the element, and is settled against the hit test each frame
/// `el` paints, so it fades out when `el` moves out from under a still
/// pointer and is forgotten when `el` stops painting. `el` must not set a
/// background of its own (the layer is it), and gets `.relative()`.
pub fn fill_layer(
    el: Stateful<Div>,
    key: impl Into<SharedString>,
    radius: Pixels,
    colors: [Hsla; 3],
) -> Stateful<Div> {
    fill_layer_corners(el, key, Corners::all(radius), colors)
}

/// [`fill_layer`] with each corner's own radius: a row at the foot of a
/// rounded frame rounds only its bottom corners (gpui clips to a
/// rectangle, so the fill has to round itself).
pub fn fill_layer_corners(
    el: Stateful<Div>,
    key: impl Into<SharedString>,
    corners: Corners<Pixels>,
    [rest, hover, pressed]: [Hsla; 3],
) -> Stateful<Div> {
    let key: SharedString = key.into();
    let state = pointer(&key);
    let target = if state.pressed {
        2.0
    } else if state.hovered {
        1.0
    } else {
        0.0
    };
    let (k1, k2, k3, k4) = (key.clone(), key.clone(), key.clone(), key.clone());
    let layer = div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .rounded_tl(corners.top_left)
        .rounded_tr(corners.top_right)
        .rounded_bl(corners.bottom_left)
        .rounded_br(corners.bottom_right)
        .with_spring(
            SharedString::from(format!("{key}-fill")),
            SpringAnimation::new(FADE_SPRING).to(target).with_epsilon(0.01),
            move |d, v: f32| {
                let color = if v <= 1.0 {
                    mix(rest, hover, v.clamp(0.0, 1.0))
                } else {
                    mix(hover, pressed, (v - 1.0).clamp(0.0, 1.0))
                };
                d.bg(color)
            },
        );
    // The layer goes in first so the content paints over it.
    el.relative()
        .on_hover(move |hovered, window, _| {
            let h = *hovered;
            if set_pointer(&k1, |p| {
                p.hovered = h;
                if !h {
                    p.pressed = false;
                }
            }) {
                window.refresh();
            }
        })
        .on_mouse_down(gpui::MouseButton::Left, move |_, window, _| {
            if set_pointer(&k2, |p| p.pressed = true) {
                window.refresh();
            }
        })
        .on_mouse_up(gpui::MouseButton::Left, move |_, window, _| {
            if set_pointer(&k3, |p| p.pressed = false) {
                window.refresh();
            }
        })
        .child(layer)
        .child(pointer_probe(k4))
}

/// `a` toward `b` by `t`, channel by channel (alpha included), so a fade from
/// transparent doesn't pass through black.
pub fn mix(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let (a, b): (Rgba, Rgba) = (a.into(), b.into());
    let l = |x: f32, y: f32| x + (y - x) * t;
    Rgba {
        r: l(a.r, b.r),
        g: l(a.g, b.g),
        b: l(a.b, b.b),
        a: l(a.a, b.a),
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taskpages_curve_starts_fast_and_lands_softly() {
        assert_eq!(ease_out_expo(0.0), 0.0);
        assert!((ease_out_expo(1.0) - 1.0).abs() < 1e-4);
        // Most of the travel in the first quarter.
        assert!(ease_out_expo(0.25) > 0.75, "{}", ease_out_expo(0.25));
        let mut last = 0.0;
        for i in 1..=20 {
            let v = ease_out_expo(i as f32 / 20.0);
            assert!(v >= last, "monotonic");
            last = v;
        }
    }

    #[test]
    fn the_switch_spring_lands_in_150_to_200ms_without_overshoot() {
        let mut s = SpringState {
            position: 0.0,
            velocity: 0.0,
        };
        let mut settled_at = None;
        for frame in 1..=120 {
            s = SWITCH_SPRING.step(s, 1.0, 1.0 / 240.0);
            assert!(s.position <= 1.0 + 1e-4, "no overshoot past the far end: {}", s.position);
            if settled_at.is_none() && SWITCH_SPRING.is_settled(s, 1.0, SWITCH_EPSILON) {
                settled_at = Some(frame);
            }
        }
        let ms = settled_at.expect("settles") as f32 * 1000.0 / 240.0;
        assert!((150.0..=200.0).contains(&ms), "settles in {ms}ms");
    }

    fn b(y: f32) -> Bounds<Pixels> {
        Bounds::new(gpui::point(px(8.0), px(y)), gpui::size(px(200.0), px(36.0)))
    }

    fn track() -> SlideTrack {
        let mut t = SlideTrack {
            origin: Some(gpui::point(px(0.0), px(0.0))),
            ..Default::default()
        };
        t.measure("a".into(), b(0.0));
        t.measure("b".into(), b(100.0));
        t.measure("c".into(), b(200.0));
        t
    }

    #[test]
    fn a_paced_slide_plays_through_a_late_frame() {
        let mut t = track();
        let t0 = Instant::now();
        t.select(Some("a".into()), t0, || false);
        t.select(Some("b".into()), t0, || false);
        let late = t0 + Duration::from_millis(500);
        t.pace(late);
        let held = t.frame(late).expect("still to play");
        assert!(held.origin.y < px(30.0), "one step of it: {:?}", held.origin.y);
        // A window back from being hidden shows it landed.
        let mut unseen = SlideTrack { motion: t.motion, ..track() };
        unseen.target = Some("b".into());
        unseen.pace(late + Duration::from_secs(1));
        assert!(unseen.frame(late + Duration::from_secs(1)).is_none());
        // On-time frames play in full.
        for frame in 1..=40 {
            let now = late + Duration::from_millis(16) * frame;
            t.pace(now);
            if t.frame(now).is_none() {
                return;
            }
        }
        panic!("settles");
    }

    #[test]
    fn a_row_not_painted_yet_is_slid_to_from_the_one_it_replaces() {
        let mut t = track();
        let t0 = Instant::now();
        t.select(Some("c".into()), t0, || false);
        t.expect(&"new".into(), "c");
        t.select(Some("new".into()), t0, || false);
        t.retain(|key| key != "c");
        assert_eq!(t.frame(t0).expect("its first frame shows").origin.y, px(200.0));
        t.measure("new".into(), b(300.0));
        let mid = t.frame(t0 + Duration::from_millis(60)).expect("sliding to where it painted");
        assert!(mid.origin.y > px(200.0) && mid.origin.y < px(300.0), "{:?}", mid.origin.y);
        t.land();
        assert!(t.frame(t0 + Duration::from_millis(61)).is_none(), "landed at once");
    }

    #[test]
    fn a_slide_runs_from_the_old_row_to_the_new_and_settles() {
        let mut t = track();
        let t0 = Instant::now();
        t.select(Some("a".into()), t0, || false);
        assert!(!t.is_sliding(), "the first selection doesn't slide");
        t.select(Some("b".into()), t0, || false);
        let first = t.frame(t0).expect("sliding");
        assert_eq!(first.origin.y, px(0.0), "starts at the old row");
        let mid = t.frame(t0 + Duration::from_millis(120)).expect("still sliding");
        assert!(mid.origin.y > px(30.0) && mid.origin.y < px(110.0), "{:?}", mid.origin.y);
        assert!(t.frame(t0 + Duration::from_millis(800)).is_none(), "settled");
        assert!(!t.is_sliding());
    }

    #[test]
    fn a_retarget_mid_slide_starts_from_where_the_chip_is() {
        let mut t = track();
        let t0 = Instant::now();
        t.select(Some("a".into()), t0, || false);
        t.select(Some("b".into()), t0, || false);
        let at = t0 + Duration::from_millis(80);
        let y = t.frame(at).unwrap().origin.y;
        t.select(Some("c".into()), at, || false);
        let restart = t.frame(at).unwrap().origin.y;
        assert!((restart - y).abs() < px(0.01), "no jump: {y:?} -> {restart:?}");
    }

    const MS: Duration = Duration::from_millis(1);

    fn shape(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(gpui::point(px(x), px(y)), gpui::size(px(w), px(h)))
    }

    /// A slide from `from` to `to`, about to start at `t0`.
    fn slide(from: Bounds<Pixels>, to: Bounds<Pixels>, t0: Instant) -> SlideTrack {
        slide_taking(1.0, from, to, t0)
    }

    /// The same on a track that takes `share` of the time.
    fn slide_taking(share: f32, from: Bounds<Pixels>, to: Bounds<Pixels>, t0: Instant) -> SlideTrack {
        let mut t = SlideTrack { share, ..track() };
        t.measure("from".into(), from);
        t.measure("to".into(), to);
        t.select(Some("from".into()), t0, || false);
        t.select(Some("to".into()), t0, || false);
        t
    }

    /// `t`'s left, top, right and bottom at each millisecond from `t0`
    /// until it settles.
    fn play(t: &mut SlideTrack, t0: Instant) -> Vec<[f32; 4]> {
        (0..2000)
            .map_while(|ms| t.frame(t0 + MS * ms))
            .map(|b| [b.left(), b.top(), b.right(), b.bottom()].map(|p| p.as_f32()))
            .collect()
    }

    /// A slide of a tab-sized pill `distance` to the right, from rest: when
    /// it arrives and settles (ms), and how far past it goes.
    fn measured(distance: f32) -> (usize, usize, f32) {
        measured_taking(1.0, distance)
    }

    /// The same on a track that takes `share` of the time.
    fn measured_taking(share: f32, distance: f32) -> (usize, usize, f32) {
        let t0 = Instant::now();
        let mut t = slide_taking(share, shape(0.0, 0.0, 120.0, 28.0), shape(distance, 0.0, 120.0, 28.0), t0);
        let xs: Vec<f32> = play(&mut t, t0).iter().map(|e| e[0]).collect();
        let arrives = xs.iter().position(|x| *x >= distance).expect("arrives");
        let peak = xs.iter().fold(0.0f32, |a, b| a.max(*b));
        (arrives, xs.len(), peak - distance)
    }

    #[test]
    fn a_longer_slide_takes_longer_within_limits() {
        let mut last = 0;
        // `--nocapture` prints the table.
        for (distance, about) in [(40.0, 170), (120.0, 220), (300.0, 285), (600.0, 355), (1200.0, 455)] {
            let (arrives, settles, past) = measured(distance);
            println!("{distance:>5}pt: arrives {arrives}ms, settles {settles}ms, {past:.1}pt past");
            assert!(arrives.abs_diff(about) <= 8, "{distance}pt arrives in {arrives}ms, not about {about}");
            assert!(arrives > last + 30, "{distance}pt arrives in {arrives}ms, after {last}");
            last = arrives;
        }
        // The next row is as quick as it was on the one fixed spring (166ms),
        // and nothing is quicker.
        assert!((165..=172).contains(&measured(40.0).0));
        assert!((165..=168).contains(&measured(20.0).0), "the shortest");
        // Nor does the longest go on: past the ceiling they all take as long.
        for distance in [1500.0, 3000.0, 6000.0] {
            let (arrives, settles, _) = measured(distance);
            assert!((478..=482).contains(&arrives), "{distance}pt: {arrives}ms");
            assert!(settles < 850, "{distance}pt settles in {settles}ms");
        }
    }

    #[test]
    fn the_cards_slide_takes_half_the_time_at_every_distance() {
        use crate::theme::card::SLIDE_SHARE;
        let mut last = 0;
        // The shortest, near, middle, far and the longest.
        for (distance, about) in [(20.0, 83), (300.0, 140), (600.0, 175), (1200.0, 228), (1500.0, 240), (6000.0, 240)] {
            let (arrives, settles, past) = measured_taking(SLIDE_SHARE, distance);
            let (others, others_settle, _) = measured(distance);
            println!("{distance:>5}pt: arrives {arrives}ms, settles {settles}ms, {past:.1}pt past; others {others}ms");
            assert!(arrives.abs_diff(about) <= 4, "{distance}pt arrives in {arrives}ms, not about {about}");
            assert!((arrives * 2).abs_diff(others) <= 2, "{distance}pt: {arrives}ms, half of {others}ms");
            assert!((settles * 2).abs_diff(others_settle) <= 2, "{distance}pt settles in {settles}ms, others in {others_settle}ms");
            assert!(past <= SLIDE_OVERSHOOT + 0.05, "{distance}pt: {past}pt past");
            assert!(arrives >= last, "{distance}pt: farther is no quicker");
            last = arrives;
        }
    }

    /// Turned to another region on the way it is still the same motion at
    /// twice the speed: the place, the bounce and what the turn does.
    #[test]
    fn a_quicker_track_plays_the_same_motion_faster() {
        let region = |x: f32, w: f32| shape(x, 60.0, w, 900.0);
        for turn_at in [20u32, 60, 110, 180, 235] {
            for next in [region(0.0, 280.0), region(700.0, 500.0), region(1300.0, 290.0)] {
                let t0 = Instant::now();
                let run = |share: f32, each: Duration| {
                    let mut t = slide_taking(share, region(0.0, 280.0), region(900.0, 690.0), t0);
                    t.measure("next".into(), next);
                    let mut places = Vec::new();
                    for step in 0..500 {
                        let now = t0 + each * step;
                        if step == turn_at {
                            t.select(Some("next".into()), now, || false);
                        }
                        places.extend(t.frame(now).map(|b| (step, rect(b))));
                    }
                    places
                };
                let (quick, plain) = (run(0.5, MS), run(1.0, MS * 2));
                assert!(quick.len().abs_diff(plain.len()) <= 1, "{} and {} steps", quick.len(), plain.len());
                for ((step, a), (_, b)) in quick.iter().zip(&plain) {
                    assert!((0..4).all(|i| (a[i] - b[i]).abs() < 0.1), "turned at {turn_at}, step {step}: {a:?} vs {b:?}");
                }
            }
        }
    }

    /// Frames at 60Hz, a few milliseconds early or late, don't stretch even
    /// the shortest of the card's slides.
    #[test]
    fn frames_on_time_never_hold_a_slide_up() {
        for distance in [20.0, 300.0, 1200.0] {
            let t0 = Instant::now();
            let to = shape(distance, 0.0, 120.0, 28.0);
            let new = || slide_taking(crate::theme::card::SLIDE_SHARE, shape(0.0, 0.0, 120.0, 28.0), to, t0);
            let (mut paced, mut free) = (new(), new());
            let mut now = t0;
            for early_or_late in [0u64, 4, 0, 8, 3, 5].iter().cycle().take(60) {
                paced.pace(now);
                assert_eq!(paced.frame(now), free.frame(now), "{distance}pt, {:?} in", now - t0);
                now += Duration::from_micros(12_667 + early_or_late * 1000);
            }
            assert!(!paced.is_sliding(), "{distance}pt landed");
        }
    }

    #[test]
    fn a_slide_passes_its_target_by_a_few_points_at_most() {
        for distance in (1..=600).map(|n| n as f32 * 10.0) {
            let (_, _, past) = measured(distance);
            assert!(past <= SLIDE_OVERSHOOT + 0.05, "{distance}pt: {past}pt past");
            assert!(distance < 40.0 || past > 1.0, "{distance}pt still bounces: {past}pt");
        }
        // A short one bounces as it did: 3% of the way.
        for distance in [40.0, 100.0] {
            let share = measured(distance).2 / distance;
            assert!((0.027..=0.03).contains(&share), "{distance}pt: {share}");
        }
    }

    #[test]
    fn growing_counts_as_distance_and_the_shape_arrives_as_one() {
        let t0 = Instant::now();
        // A narrow sidebar becoming the wide pane beside it, which moves its
        // left edge little and its right one far.
        let (from, to) = (shape(0.0, 40.0, 240.0, 700.0), shape(248.0, 60.0, 900.0, 640.0));
        let frames = play(&mut slide(from, to, t0), t0);
        let start = frames[0];
        let end = [248.0, 60.0, 1148.0, 700.0];
        let arrives = frames.iter().position(|e| e[2] >= end[2]).expect("arrives");
        assert!(arrives.abs_diff(measured(908.0).0) <= 2, "as a 908pt move takes: {arrives}ms");
        for e in &frames {
            let share = |i: usize| (e[i] - start[i]) / (end[i] - start[i]);
            assert!((0..4).all(|i| (share(i) - share(2)).abs() < 0.01), "all as far along: {e:?}");
        }
        // Growing in place, too.
        let grown = play(&mut slide(shape(0.0, 0.0, 100.0, 30.0), shape(0.0, 0.0, 700.0, 30.0), t0), t0);
        let arrives = grown.iter().position(|e| e[2] >= 700.0).expect("arrives");
        assert!(arrives.abs_diff(measured(600.0).0) <= 1, "{arrives}ms");
    }

    #[test]
    fn a_new_target_halfway_keeps_the_place_and_the_speed() {
        let pill = |x: f32| shape(x, 0.0, 120.0, 28.0);
        // Across the window, turned at each point of the way toward a
        // target farther on, one just ahead, and one behind.
        for turn_at in [1u32, 40, 120, 200, 300, 400, 470] {
            for next in [2000.0, 1250.0, 1160.0, 700.0, 400.0, 0.0] {
                let t0 = Instant::now();
                let mut t = slide(pill(0.0), pill(1200.0), t0);
                t.measure("next".into(), pill(next));
                let left = |t: &mut SlideTrack, at| t.frame(at).expect("sliding").origin.x.as_f32();
                let at = t0 + MS * turn_at;
                let half = Duration::from_micros(100);
                let (before, here) = (left(&mut t, at - half), left(&mut t, at));
                t.select(Some("next".into()), at, || false);
                assert!((left(&mut t, at) - here).abs() < 0.01, "no jump at {turn_at}ms");
                let speed = (here - before) / half.as_secs_f32();
                let after = (left(&mut t, at + half) - here) / half.as_secs_f32();
                // What the spring itself changes it by in that time is the
                // most it may differ.
                assert!(
                    (after - speed).abs() < 150.0 + speed.abs() * 0.12,
                    "{turn_at}ms, to {next}: {speed}pt/s -> {after}pt/s"
                );
                let xs: Vec<f32> = play(&mut t, at).iter().map(|e| e[0]).collect();
                let ahead = next >= here;
                let past = xs.iter().map(|x| if ahead { x - next } else { next - x }).fold(0.0, f32::max);
                assert!(past <= SLIDE_OVERSHOOT + 0.1, "{turn_at}ms, to {next}: {past}pt past");
                assert!(xs.len() < 1000, "{turn_at}ms, to {next}: settles in {}ms", xs.len());
            }
        }
    }

    #[test]
    fn a_new_target_halfway_takes_its_time_from_the_distance_left() {
        let pill = |x: f32| shape(x, 0.0, 120.0, 28.0);
        let t0 = Instant::now();
        // Near the end of a long slide, on to the next tab.
        let arrives = |next: f32| {
            let mut t = slide(pill(0.0), pill(1200.0), t0);
            t.measure("next".into(), pill(next));
            let at = t0 + MS * 440;
            t.frame(at);
            t.select(Some("next".into()), at, || false);
            play(&mut t, at).iter().position(|e| e[0] >= next).expect("arrives")
        };
        let (near, far) = (arrives(1320.0), arrives(2400.0));
        assert!(near <= measured(120.0).0 + 15, "{near}ms for what is left, not for the whole way");
        assert!(far > near + 100, "{far}ms on across the next window");
    }

    #[test]
    fn a_row_that_paints_elsewhere_is_timed_to_where_it_is() {
        let mut t = track();
        let t0 = Instant::now();
        t.select(Some("a".into()), t0, || false);
        // Stood in for by the row the chip is on, and painted 600pt away.
        t.expect(&"new".into(), "a");
        t.select(Some("new".into()), t0, || false);
        t.frame(t0).expect("its first frame");
        t.measure("new".into(), b(600.0));
        let ys: Vec<f32> = play(&mut t, t0).iter().map(|e| e[1]).collect();
        let arrives = ys.iter().position(|y| *y >= 600.0).expect("arrives");
        assert!(arrives.abs_diff(measured(600.0).0) <= 1, "{arrives}ms");
    }

    #[test]
    fn reduce_motion_and_unmeasured_rows_jump() {
        let mut t = track();
        let t0 = Instant::now();
        t.select(Some("a".into()), t0, || false);
        t.select(Some("b".into()), t0, || true);
        assert!(t.frame(t0).is_none(), "Reduce Motion: no slide");
        t.select(Some("never-drawn".into()), t0, || false);
        assert!(t.frame(t0).is_none(), "no row to land on");
        t.select(None, t0, || false);
        assert!(!t.is_sliding());
    }

    #[test]
    fn mix_fades_alpha_too() {
        let clear = gpui::hsla(0.0, 0.0, 1.0, 0.0);
        let white = gpui::hsla(0.0, 0.0, 1.0, 1.0);
        let half: Rgba = mix(clear, white, 0.5).into();
        assert!((half.a - 0.5).abs() < 0.01);
        assert!(half.r > 0.99, "no darkening on the way");
    }
}

/// The fades against a pointer: rows that move, reorder and unmount under
/// it, a press, the pointer leaving the window, and a held pointer.
#[cfg(test)]
mod pointer_tests {
    use super::*;
    use gpui::{
        point, size, Context, Entity, Modifiers, MouseButton, MouseExitEvent, TestAppContext,
        VisualTestContext, Window,
    };

    const ROW_H: f32 = 30.0;

    /// A column of fading rows, keyed by name but laid out by position: each
    /// row's element id is its index, as the sidebar's workspace rows were,
    /// so a row inserted above shifts every element id below it.
    struct Rows {
        keys: Vec<&'static str>,
    }

    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let fills = [
                gpui::hsla(0.0, 0.0, 1.0, 0.0),
                gpui::hsla(0.0, 0.0, 1.0, 0.5),
                gpui::hsla(0.0, 0.0, 1.0, 1.0),
            ];
            div().flex().flex_col().size_full().children(self.keys.iter().enumerate().map(|(i, key)| {
                fill_layer(div().id(("row", i)).flex_none().w_full().h(px(ROW_H)), *key, px(6.0), fills)
            }))
        }
    }

    struct Harness {
        view: Entity<Rows>,
        cx: VisualTestContext,
    }

    impl Harness {
        fn open(cx: &mut TestAppContext, keys: &[&'static str]) -> Harness {
            let bounds = gpui::Bounds::new(point(px(0.0), px(0.0)), size(px(200.0), px(300.0)));
            let keys = keys.to_vec();
            let window = cx.update(|cx| {
                cx.open_window(
                    gpui::WindowOptions {
                        window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                        ..Default::default()
                    },
                    |_, cx| cx.new(|_| Rows { keys }),
                )
                .unwrap()
            });
            let mut cx = VisualTestContext::from_window(window.into(), cx);
            let view = window.root(&mut cx).unwrap();
            let mut h = Harness { view, cx };
            h.draw();
            h
        }

        /// Draw until nothing is left to redraw (a hover found while painting
        /// shows in the next frame).
        fn draw(&mut self) {
            for _ in 0..4 {
                self.cx.update(|window, cx| window.draw(cx).clear(cx));
                self.cx.run_until_parked();
            }
        }

        /// The middle of row `i`.
        fn row(i: usize) -> Point<Pixels> {
            point(px(100.0), px(ROW_H * i as f32 + ROW_H / 2.0))
        }

        fn hover(&mut self, i: usize) {
            self.cx.simulate_mouse_move(Self::row(i), None, Modifiers::default());
            self.draw();
        }

        /// Change the rows (a model refresh) under a still pointer.
        fn set(&mut self, keys: &[&'static str]) {
            let keys = keys.to_vec();
            self.view.update(&mut self.cx, |v, cx| {
                v.keys = keys;
                cx.notify();
            });
            self.draw();
        }

        fn hovered(&mut self) -> Vec<&'static str> {
            let keys = self.view.read_with(&self.cx, |v, _| v.keys.clone());
            keys.into_iter().filter(|k| is_hovered(k)).collect()
        }
    }

    #[gpui::test]
    fn a_row_that_moves_out_from_under_a_still_pointer_drops_its_hover(cx: &mut TestAppContext) {
        let mut h = Harness::open(cx, &["mv-a", "mv-b", "mv-c"]);
        h.hover(0);
        assert_eq!(h.hovered(), ["mv-a"]);
        // A row arrives above: mv-a slides down a row, mv-x is under the
        // pointer now.
        h.set(&["mv-x", "mv-a", "mv-b", "mv-c"]);
        assert!(!is_hovered("mv-a"), "mv-a moved out from under the pointer");
        assert_eq!(h.hovered(), ["mv-x"]);
        // And a reorder.
        h.set(&["mv-c", "mv-b", "mv-x", "mv-a"]);
        assert_eq!(h.hovered(), ["mv-c"]);
    }

    #[gpui::test]
    fn a_row_unmounted_while_hovered_forgets_its_hover(cx: &mut TestAppContext) {
        let mut h = Harness::open(cx, &["um-a", "um-b", "um-c"]);
        h.hover(1);
        assert_eq!(h.hovered(), ["um-b"]);
        h.set(&["um-a"]);
        assert!(!is_hovered("um-b"), "um-b is gone");
        // Back, but not under the pointer: it starts at rest.
        h.set(&["um-b"]);
        assert!(!is_hovered("um-b"), "um-b came back away from the pointer");
        assert!(h.hovered().is_empty());
    }

    #[gpui::test]
    fn two_rows_are_never_both_hovered(cx: &mut TestAppContext) {
        let all = ["two-a", "two-b", "two-c", "two-d", "two-e"];
        let mut h = Harness::open(cx, &all);
        let orders: [&[&'static str]; 4] = [
            &all,
            &["two-e", "two-d", "two-c", "two-b", "two-a"],
            &["two-z", "two-a", "two-c", "two-e"],
            &["two-b", "two-d"],
        ];
        for (n, keys) in orders.iter().enumerate() {
            h.set(keys);
            for i in 0..5 {
                h.hover(i);
                let hovered = h.hovered();
                let under = keys.get(i).copied();
                assert_eq!(hovered, under.into_iter().collect::<Vec<_>>(), "order {n}, row {i}");
                // The rows change under the still pointer.
                h.set(orders[(n + 1) % orders.len()]);
                let next = orders[(n + 1) % orders.len()];
                assert_eq!(h.hovered(), next.get(i).copied().into_iter().collect::<Vec<_>>(), "after order {n}, row {i}");
                h.set(keys);
            }
        }
        let stale: Vec<_> = all.iter().chain(["two-z"].iter()).filter(|k| is_hovered(k)).collect();
        assert!(stale.len() <= 1, "{stale:?}");
    }

    #[gpui::test]
    fn a_press_fades_in_and_drops_when_the_pointer_leaves(cx: &mut TestAppContext) {
        let mut h = Harness::open(cx, &["pr-a", "pr-b"]);
        h.hover(0);
        h.cx.simulate_mouse_down(Harness::row(0), MouseButton::Left, Modifiers::default());
        h.draw();
        assert!(is_pressed("pr-a"));
        h.cx.simulate_mouse_up(Harness::row(0), MouseButton::Left, Modifiers::default());
        h.draw();
        assert!(!is_pressed("pr-a"));
        assert!(is_hovered("pr-a"), "still under the pointer");
        // Pressed, then the row moves away under the held button.
        h.cx.simulate_mouse_down(Harness::row(0), MouseButton::Left, Modifiers::default());
        h.draw();
        h.set(&["pr-b", "pr-a"]);
        assert!(!is_pressed("pr-a") && !is_hovered("pr-a"), "pr-a left the pointer");
    }

    #[gpui::test]
    fn the_pointer_leaving_the_window_drops_the_hover_for_good(cx: &mut TestAppContext) {
        let mut h = Harness::open(cx, &["ex-a", "ex-b"]);
        h.hover(1);
        assert_eq!(h.hovered(), ["ex-b"]);
        h.cx.simulate_event(MouseExitEvent {
            position: point(px(-5.0), Harness::row(1).y),
            pressed_button: None,
            modifiers: Modifiers::default(),
        });
        h.draw();
        assert!(h.hovered().is_empty());
        // A refresh while the pointer is away doesn't bring it back.
        h.set(&["ex-a", "ex-b"]);
        assert!(h.hovered().is_empty());
        h.hover(0);
        assert_eq!(h.hovered(), ["ex-a"]);
    }

    #[gpui::test]
    fn a_held_pointer_survives_the_hit_test(cx: &mut TestAppContext) {
        hold_pointer("held-a", true);
        let mut h = Harness::open(cx, &["held-a", "held-b"]);
        h.hover(1);
        assert!(is_hovered("held-a") && is_pressed("held-a"), "held, away from the pointer");
        h.set(&["held-b"]);
        h.set(&["held-b", "held-a"]);
        assert!(is_hovered("held-a"), "held across an unmount");
        hold_pointer("held-a", false);
        assert!(is_hovered("held-a") && !is_pressed("held-a"), "held again, unpressed");
        reset_pointers();
    }

    /// The window's card (`theme::card`), sent from region to region at any
    /// moment, never reaches the window's edge or the title bar.
    #[test]
    fn a_card_sent_anywhere_at_any_moment_stays_in_the_window() {
        use crate::theme::card::{EDGE, GAP, TOP};
        let bar = 52.0;
        let (w, h) = (1600.0, 1000.0);
        let place = |x: f32, y: f32, w: f32, h: f32| Bounds::new(gpui::point(px(x), px(y)), gpui::size(px(w), px(h)));
        let (top, tall, main) = (bar + TOP, h - bar - TOP - EDGE, 280.0 + EDGE + GAP);
        let half = (w - main - EDGE - GAP) / 2.0;
        let short = (tall - GAP) / 2.0;
        let mut t = SlideTrack {
            share: crate::theme::card::SLIDE_SHARE,
            origin: Some(gpui::point(px(0.0), px(0.0))),
            ..Default::default()
        };
        t.measure("a".into(), place(EDGE, top, 280.0, tall));
        t.measure("b".into(), place(main, top, half, tall));
        t.measure("c".into(), place(main + half + GAP, top, half, short));
        t.measure("d".into(), place(main + half + GAP, top + short + GAP, half, short));
        let mut now = Instant::now();
        let mut seed = 7u64;
        let mut next = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        for turn in 0..4000 {
            t.select(Some(["a", "b", "c", "d"][next(4) as usize].into()), now, || false);
            for _ in 0..=next(24) {
                now += Duration::from_millis(8);
                t.pace(now);
                let Some(card) = t.frame(now) else { continue };
                assert!(card.left() > px(0.0) && card.right() < px(w), "turn {turn}: {card:?}");
                assert!(card.top() >= px(bar) && card.bottom() < px(h), "turn {turn}: {card:?}");
                assert!(card.size.width > px(200.0) && card.size.height > px(300.0), "turn {turn}: {card:?}");
            }
        }
    }
}
