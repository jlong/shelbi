//! The Changelog timeline strip's motion under the pointer
//! (`changelog.rs` draws the strip): the ticks' pull toward the pointer
//! easing off when it moves out of reach, and the strip's own scroll while
//! the pointer is over its column, easing back to following the reader
//! when it leaves.
//!
//! - **Pull.** While the pointer is within reach of a tick
//!   ([`shelbi_app::changelog::STRIP_REACH`]) the ticks grow toward it at
//!   once, frame for frame ([`StripMotion::pull`] gives where from, at full
//!   strength). When it moves out of reach, or off the page, the ticks ease
//!   back to rest from where it last pulled, over [`PULL_FADE`].
//! - **Hold.** Once the pointer is over the strip's column, the strip
//!   keeps the offset it had when the pointer came in, so a click that
//!   scrolls the entries leaves the clicked tick under the pointer, and the
//!   wheel over the column moves it within its overflow
//!   ([`StripMotion::wheel`]). The hold lasts while the pointer stays within
//!   [`STRIP_HOLD_REACH`] of the column, so drifting a little off it,
//!   toward the entries or past the label, leaves the strip where it is
//!   (the wheel there scrolls the entries, and the strip stays held). When
//!   the pointer goes that far or farther, or off the page, the strip
//!   springs from there back to the offset that follows the reader
//!   ([`Spring1D`]: the farther, the longer it takes); the target is read
//!   every frame, so it lands where the reader is even if they move. Back
//!   within reach of the column mid-return, it coasts to a stop from the
//!   speed it had ([`Spring1D::coast`]) and holds there. Coming near the
//!   column while the strip follows the reader doesn't hold it: only the
//!   column itself does.
//!
//! - **Glide.** A click on a tick springs the entries to its entry
//!   ([`Glide`], on a [`Spring1D`]): a nearby entry in about 150ms, a far
//!   one cruising and easing in, never past the spring's time cap (an
//!   entry farther than the spring goes in that time is jumped toward, to
//!   that distance short of it: [`glide_gap`], [`glide_top`]). A click
//!   mid-glide carries its speed on to the new entry. Each frame the list lays out
//!   tells the glide where the entry really is ([`Glide::correct`]), so
//!   heights it only estimated never leave it short.
//!
//! - **Label.** While the ticks pull (the pointer within reach, over the
//!   column or off it among the entries) or the pointer is over the
//!   strip's column, a label right of the strip names the slot nearest the
//!   pointer's height ([`nearest_slot`]), the one the pull centers on
//!   ([`StripMotion::named`]), when that slot is an entry: a release's
//!   name is printed beside its tick, so none shows for it
//!   ([`label_target`]), and one showing fades out as it would off the
//!   column, then back in at the next entry. It fades in over [`LABEL_FADE`] at the
//!   pointer's height and follows the pointer up and down, closing on it
//!   on an exponential ease ([`LABEL_FOLLOW`], [`follow`]), and fades out
//!   where it is the moment the ticks start easing back (off the column)
//!   or the pointer leaves the column (out of reach). Its x never changes.
//!   [`label_top`] keeps it in the page's body.
//!
//! Under Reduce Motion none of them eases: the ticks are at rest and the
//! strip follows the reader the moment the pointer goes, a click lands on
//! its entry at once, and the label shows, moves with the pointer and goes
//! at once. The growth itself stays.
//!
//! Positions are in points from the page body's top-left corner (the room
//! the list and the strip share); times come from the caller's clock.

use std::time::{Duration, Instant};

use shelbi_app::changelog::{strip_scrolled, STRIP_REACH};

use crate::theme::motion::ease_out_smooth;
use crate::theme::spring::Spring1D;

/// How long the ticks take to ease back to rest once the pointer is out of
/// their reach.
pub const PULL_FADE: Duration = Duration::from_millis(150);

/// How far from the strip's column the pointer can go and keep the strip
/// held (see the module docs): at this distance or farther, it springs back
/// to following the reader.
pub const STRIP_HOLD_REACH: f32 = 200.0;

/// A point on the page's body, in points from its top-left corner.
pub type Spot = (f32, f32);

/// The strip's motion under the pointer (see the module docs).
#[derive(Debug, Clone, Default)]
pub struct StripMotion {
    /// The pointer over the page's body, while it is.
    at: Option<Spot>,
    /// Whether the pointer was within reach of a tick when it last moved.
    near: bool,
    /// Whether it was over the strip's column.
    over: bool,
    /// Where the pointer last pulled from when it went out of reach, and
    /// when: the ticks ease back to rest from there.
    fading: Option<(Spot, Instant)>,
    /// The strip's own offset while the pointer is over its column, or
    /// within [`STRIP_HOLD_REACH`] of it since.
    held: Option<f32>,
    /// The strip moving on its own, while it does: back to following the
    /// reader, or coasting to a stop at its held offset.
    spring: Option<Spring1D>,
    /// The offset the strip last drew at (where a hold starts from).
    drawn: f32,
}

/// How far `start` is through a `span` long ease at `now`, 0 to 1.
fn progress(start: Instant, span: Duration, now: Instant) -> f32 {
    (now.saturating_duration_since(start).as_secs_f32() / span.as_secs_f32()).min(1.0)
}

impl StripMotion {
    /// The pointer moved to `at` on the page's body (`None`: off it, or the
    /// page is covered), `near` a tick or not and `away` from the strip's
    /// column by that much (0 over it). Whether the strip draws differently
    /// for it.
    pub fn point(&mut self, at: Option<Spot>, near: bool, away: f32, now: Instant, reduce_motion: bool) -> bool {
        let near = near && at.is_some();
        let over = at.is_some() && away <= 0.0;
        let within = at.is_some() && away < STRIP_HOLD_REACH;
        let was_near = self.near;
        if near {
            self.fading = None;
        } else if was_near {
            // Out of reach: ease back from where it last pulled.
            self.fading = self.at.filter(|_| !reduce_motion).map(|spot| (spot, now));
        }
        let was_held = self.held.is_some();
        // A hold starts over the column, or anywhere within reach of it
        // while the strip is on its way back from one; it lasts while the
        // pointer stays within reach.
        let returning = !was_held && self.spring.is_some();
        let hold = if was_held { within } else { over || (within && returning) };
        if hold && !was_held {
            // Hold the strip where it is; mid-return, where it coasts to
            // from the speed it has.
            self.held = Some(self.spring.map_or(self.drawn, |s| s.coast()));
        } else if !hold && was_held {
            self.held = None;
            self.spring = if reduce_motion {
                None
            } else {
                Some(self.spring.unwrap_or_else(|| Spring1D::new(self.drawn, now)))
            };
        }
        self.at = at;
        self.near = near;
        self.over = over;
        near || was_near || hold != was_held
    }

    /// Where the ticks are pulled toward and how strongly (1 while the
    /// pointer is in reach, easing to 0 after it leaves), or `None` when
    /// they're at rest.
    pub fn pull(&self, now: Instant) -> Option<(Spot, f32)> {
        if self.near {
            return self.at.map(|spot| (spot, 1.0));
        }
        let (spot, start) = self.fading?;
        let t = progress(start, PULL_FADE, now);
        (t < 1.0).then(|| (spot, 1.0 - ease_out_smooth(t)))
    }

    /// The strip's offset at `now`: its own while held (kept within its
    /// `overflow`), else `follow`, the one that follows the reader; on the
    /// way to it while the strip springs there.
    pub fn offset(&mut self, follow: f32, overflow: f32, now: Instant) -> f32 {
        let target = match self.held {
            Some(held) => held.clamp(0.0, overflow.max(0.0)),
            None => follow,
        };
        let Some(spring) = self.spring.as_mut() else {
            return target;
        };
        spring.to(target, now);
        let at = spring.position();
        if spring.settled() {
            self.spring = None;
        }
        at
    }

    /// The strip drew at `offset` (where a hold starts from).
    pub fn drew(&mut self, offset: f32) {
        self.drawn = offset;
    }

    /// The wheel over the strip's column moved it `delta` toward its end:
    /// within its overflow, from where it is (the pointer is over it, so it
    /// holds). Whether it moved.
    pub fn wheel(&mut self, delta: f32, length: f32, room: f32) -> bool {
        // Still coasting: the wheel takes it from where it drew.
        let from = if self.spring.take().is_some() { self.drawn } else { self.held.unwrap_or(self.drawn) };
        let from = from.clamp(0.0, (length - room).max(0.0));
        let to = strip_scrolled(from, delta, length, room);
        self.held = Some(to);
        to != self.drawn
    }

    /// Whether an ease is still running at `now` (draw again next frame).
    pub fn moving(&self, now: Instant) -> bool {
        let fading = !self.near && self.fading.is_some_and(|(_, s)| progress(s, PULL_FADE, now) < 1.0);
        fading || self.spring.is_some()
    }

    /// The offset the strip last drew at.
    pub fn drawn(&self) -> f32 {
        self.drawn
    }

    /// Where the label names the slot nearest: the pointer, while the
    /// ticks pull toward it at full strength (within reach of one, over
    /// the column or off it among the entries; the slot named is the one
    /// the pull centers on) or while it is over the column (out of reach
    /// below a short strip, the last slot).
    pub fn named(&self) -> Option<Spot> {
        self.at.filter(|_| self.near || self.over)
    }

    /// Whether the strip keeps its own offset (the pointer is over its
    /// column, or within reach of it since).
    #[cfg(test)]
    pub fn held(&self) -> bool {
        self.held.is_some()
    }

    /// Whether the pointer is within reach of a tick.
    #[cfg(test)]
    pub fn near(&self) -> bool {
        self.near
    }
}

/// The label's follow: the time constant of its exponential close on the
/// pointer's height (a twentieth of the way left after 75ms, settled within
/// a hundredth by about 120ms), so it trails the pointer a touch without
/// lagging behind it.
pub const LABEL_FOLLOW: Duration = Duration::from_millis(25);
/// How long the label takes to fade in or out.
pub const LABEL_FADE: Duration = Duration::from_millis(100);
/// The label lands on the pointer's height once it is this close.
const LABEL_SETTLE: f32 = 0.5;

/// Whether a pointer at `at` is within [`STRIP_REACH`] of the strip's
/// ticks: their line at `x`, from `span.0` down to `span.1` (heights from
/// the body's top). Over the column or off it among the entries alike.
pub fn within_reach(at: Spot, x: f32, span: (f32, f32)) -> bool {
    let (px, y) = at;
    let (top, bottom) = span;
    let dy = if y < top { top - y } else { (y - bottom).max(0.0) };
    (px - x).hypot(dy) < STRIP_REACH
}

/// The slot whose tick is nearest a point `at` points down the strip from
/// its first tick (negative: above it), on a `pitch`, among `count` slots:
/// the first above them, the last below. `None` with no slots.
pub fn nearest_slot(at: f32, pitch: f32, count: usize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let k = if at.is_nan() || pitch <= 0.0 { 0.0 } else { (at / pitch).round() };
    Some(k.clamp(0.0, (count - 1) as f32) as usize)
}

/// The slot nearest the pointer at height `y` (from the body's top), with
/// the ticks spanning `span` down the body (the first at its top) and the
/// strip scrolled `offset`, `pitch` apart among `count` slots: past the
/// ends, the end's. `None` with no slots.
pub fn slot_at(y: f32, span: (f32, f32), offset: f32, pitch: f32, count: usize) -> Option<usize> {
    let (top, bottom) = span;
    let y = y.clamp(top, bottom.max(top));
    nearest_slot(y - (top + 0.5) + offset, pitch, count)
}

/// The height the label closes on: the pointer's (`at`, where it names a
/// slot: [`StripMotion::named`]) while the slot nearest it ([`slot_at`])
/// is `labelled` (an entry). `None`, so no label, while it is a release:
/// its name is printed beside its tick already.
pub fn label_target(
    at: Option<f32>,
    span: (f32, f32),
    offset: f32,
    pitch: f32,
    count: usize,
    labelled: impl Fn(usize) -> bool,
) -> Option<f32> {
    at.filter(|&y| slot_at(y, span, offset, pitch, count).is_some_and(labelled))
}

/// Where a `height` tall label's top goes for its middle to be at `middle`,
/// with all of it between `low` and `high` (its top at `low` when it's
/// taller than that).
pub fn label_top(middle: f32, height: f32, low: f32, high: f32) -> f32 {
    (middle - height / 2.0).min(high - height).max(low)
}

/// `from` closing on `to` over `elapsed`, on an exponential ease with time
/// constant [`LABEL_FOLLOW`]: frame-rate independent (two steps land where
/// one as long does), and on `to` once within [`LABEL_SETTLE`].
pub fn follow(from: f32, to: f32, elapsed: Duration) -> f32 {
    let left = (-elapsed.as_secs_f32() / LABEL_FOLLOW.as_secs_f32()).exp();
    let at = to + (from - to) * left;
    if (to - at).abs() < LABEL_SETTLE {
        to
    } else {
        at
    }
}

/// The label beside the strip (see the module docs): its height and
/// its fade. Heights are in points from the page body's top.
#[derive(Debug, Clone, Default)]
pub struct StripLabel {
    /// The pointer's height while the label names a slot (the label
    /// shows and closes on it).
    target: Option<f32>,
    /// The height the label is at: its middle.
    y: f32,
    /// When `y` was last brought up to date.
    stepped: Option<Instant>,
    /// The fade under way: its opacity when it turned, and when.
    fade: Option<(f32, Instant)>,
}

impl StripLabel {
    /// The pointer moved to height `at` where the label names a slot
    /// ([`StripMotion::named`]; `None`: nowhere it does, off the page, or
    /// the strip has no slots). Whether the label draws
    /// differently for it.
    pub fn point(&mut self, at: Option<f32>, now: Instant, reduce_motion: bool) -> bool {
        self.step(now);
        let opacity = self.opacity(now);
        let was = self.target;
        match at {
            Some(y) => {
                // A first show (or under Reduce Motion): at the pointer,
                // with no slide in from wherever it was last.
                if reduce_motion || (was.is_none() && opacity <= 0.0) {
                    self.y = y;
                }
                if was.is_none() {
                    self.fade = (!reduce_motion).then_some((opacity, now));
                }
                self.target = Some(y);
            }
            None if was.is_some() => {
                self.fade = (!reduce_motion).then_some((opacity, now));
                self.target = None;
            }
            None => {}
        }
        self.target != was
    }

    /// Bring the label's height up to `now`, closer to the pointer's.
    pub fn step(&mut self, now: Instant) {
        if let (Some(to), Some(then)) = (self.target, self.stepped) {
            self.y = follow(self.y, to, now.saturating_duration_since(then));
        }
        self.stepped = Some(now);
    }

    /// The label's middle, from the body's top (as last stepped).
    pub fn y(&self) -> f32 {
        self.y
    }

    /// The pointer's height while the label names a slot: the slot
    /// nearest it is the one named.
    pub fn target(&self) -> Option<f32> {
        self.target
    }

    /// How opaque the label is at `now`: 1 while shown, 0 once gone, and
    /// on the way between while it fades.
    pub fn opacity(&self, now: Instant) -> f32 {
        let shown = self.target.is_some();
        match self.fade {
            Some((from, start)) => {
                let t = progress(start, LABEL_FADE, now);
                if shown {
                    from + (1.0 - from) * t
                } else {
                    from * (1.0 - t)
                }
            }
            None if shown => 1.0,
            None => 0.0,
        }
    }

    /// Whether the label is still on its way (draw again next frame): to
    /// the pointer's height, or in or out.
    pub fn moving(&self, now: Instant) -> bool {
        let following = self.target.is_some_and(|to| to != self.y);
        let fading = self.fade.is_some_and(|(_, start)| progress(start, LABEL_FADE, now) < 1.0);
        following || fading
    }
}

/// A tick click's scroll to entry `target`: the view's top `gap` points
/// above the entry's top when it started (below it when negative), closing
/// on a [`Spring1D`] (a nearby entry fast, a far one longer, never past
/// [`TIME_CAP`](crate::theme::spring::TIME_CAP)).
///
/// The place a frame asks for is walked through the rows' heights, some of
/// them estimates until the list lays them out (a row far off, an image not
/// yet decoded). So once the list has laid out a frame, the glide is told
/// where the entry really is ([`Glide::correct`]) and carries on from
/// there, at the speed it had: it never jumps to make up an estimate, and
/// it lands with the entry's top at the view's top whatever the heights
/// turned out to be.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Glide {
    pub target: usize,
    /// How far the view's top is above the entry's top, closing on 0.
    spring: Spring1D,
    /// The place ([`Glide::remaining`]) of the frame last asked for
    /// ([`Glide::step`]), until the list has laid it out.
    asked: Option<f32>,
}

impl Glide {
    /// A glide to entry `target`, `gap` points away at `now`. Mid-glide
    /// (`from`, the glide under way), it carries on at the speed that one
    /// had, so a second click never stops and restarts the scroll.
    pub fn new(target: usize, gap: f32, now: Instant, from: Option<&Glide>) -> Self {
        let spring = match from {
            Some(glide) => {
                let mut spring = glide.spring;
                spring.place(gap);
                spring
            }
            None => {
                let mut spring = Spring1D::new(gap, now);
                spring.to(0.0, now);
                spring
            }
        };
        Glide {
            target,
            spring,
            asked: None,
        }
    }

    /// How far above the entry's top the view's top is (below it when
    /// negative), as last stepped, or `None` once it has landed.
    pub fn remaining(&self) -> Option<f32> {
        (!self.spring.settled()).then(|| self.spring.position())
    }

    /// How fast the view's top is closing on the entry's, in points a
    /// second.
    #[cfg(test)]
    pub fn velocity(&self) -> f32 {
        self.spring.velocity()
    }

    /// [`Glide::remaining`] for the frame drawn at `now`, noted for
    /// [`Glide::correct`].
    pub fn step(&mut self, now: Instant) -> Option<f32> {
        self.spring.advance(now);
        self.asked = self.remaining();
        self.asked
    }

    /// The list laid out the frame [`Glide::step`] last asked for with the
    /// view's top `actual` points above the entry's top (below it when
    /// negative): where the heights it walked were estimates, that is not
    /// where the frame asked for. The glide carries on from there, at the
    /// speed it had. True when it moved.
    pub fn correct(&mut self, actual: f32) -> bool {
        let Some(before) = self.asked.take() else {
            return false;
        };
        if (actual - before).abs() < 0.5 {
            return false;
        }
        self.spring.place(actual);
        true
    }
}

/// How far the view's top, `top` (an entry and the points into it), is
/// above entry `target`'s top (negative: below it), walked through the
/// entries' heights (`height(ix)`), and no farther than `cap` either way
/// (the walk stops there: a glide's spring jumps to within
/// [`reach`](crate::theme::spring::reach) of its entry anyway).
pub fn glide_gap(top: (usize, f32), target: usize, cap: f32, height: impl Fn(usize) -> f32) -> f32 {
    let (ix, into) = top;
    let cap = cap.max(0.0);
    if target >= ix {
        let mut gap = -into;
        for k in ix..target {
            if gap >= cap {
                break;
            }
            gap += height(k).max(0.0);
        }
        gap.min(cap)
    } else {
        let mut gap = into;
        for k in (target..ix).rev() {
            if gap >= cap {
                break;
            }
            gap += height(k).max(0.0);
        }
        -gap.min(cap)
    }
}

/// The view's top `before` points above entry `target`'s top (below it
/// when negative), as an entry and the points into it, walked through the
/// heights of the `count` entries; not before the first entry's top nor
/// past the last one's.
pub fn glide_top(target: usize, before: f32, count: usize, height: impl Fn(usize) -> f32) -> (usize, f32) {
    let h = |k: usize| height(k).max(0.0);
    if before > 0.0 {
        let mut rest = before;
        for k in (0..target.min(count)).rev() {
            if rest <= h(k) {
                return (k, h(k) - rest);
            }
            rest -= h(k);
        }
        (0, 0.0)
    } else {
        let mut rest = -before;
        let mut k = target;
        while k + 1 < count && rest >= h(k) {
            rest -= h(k);
            k += 1;
        }
        (k, rest.min(h(k)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::spring;

    /// Run `glide` a frame every 16ms from `t0` until it lands: how long
    /// it took.
    fn land(glide: &mut Glide, t0: Instant) -> Duration {
        let mut t = Duration::ZERO;
        while glide.step(t0 + t).is_some() {
            t += ms(16);
            assert!(t < Duration::from_secs(2), "it lands");
        }
        t
    }

    #[test]
    fn a_glide_takes_longer_the_farther_it_goes_and_never_past_its_cap() {
        let t0 = Instant::now();
        let mut near = Glide::new(4, 60.0, t0, None);
        assert_eq!(near.remaining(), Some(60.0));
        let near = land(&mut near, t0);
        assert!(ms(110) <= near && near <= ms(200), "{near:?}");
        let mut mid = Glide::new(40, 1200.0, t0, None);
        let mid = land(&mut mid, t0);
        assert!(mid > near + ms(150), "{mid:?} {near:?}");
        // Far past what the spring covers in spring::TIME_CAP: it starts that
        // distance short of the entry, on the side it comes from.
        let mut far = Glide::new(400, 40_000.0, t0, None);
        assert_eq!(far.remaining(), Some(spring::reach()));
        let far_t = land(&mut far, t0);
        assert!(mid < far_t && far_t <= spring::TIME_CAP + ms(16), "{far_t:?}");
        // Upward (the entry above the view) closes from below, never past.
        let mut up = Glide::new(0, -90.0, t0, None);
        let r = up.step(t0 + ms(30)).unwrap();
        assert!(-90.0 < r && r < 0.0, "{r}");
        let mut t = ms(30);
        while let Some(r) = up.step(t0 + t) {
            assert!(r < 0.0, "no overshoot: {r}");
            t += ms(8);
        }
    }

    #[test]
    fn a_glide_carries_on_from_where_the_list_really_put_its_entry() {
        let t0 = Instant::now();
        let mut glide = Glide::new(40, 600.0, t0, None);
        // The first frame, walked through estimates, laid the entry out
        // 850pt down instead of 600: the glide closes from there.
        assert_eq!(glide.step(t0), Some(600.0));
        assert!(glide.correct(850.0));
        assert_eq!(glide.remaining(), Some(850.0));
        // Told twice for one frame, or where it asked: nothing to do.
        assert!(!glide.correct(700.0));
        let at = t0 + ms(50);
        let before = glide.step(at).unwrap();
        let speed = glide.velocity();
        assert!(!glide.correct(before + 0.2));
        assert_eq!(glide.step(at), Some(before));
        // A frame partway: on from the real place, at the speed it had,
        // steadily closing.
        assert!(glide.correct(before - 40.0));
        assert_eq!((glide.remaining(), glide.velocity()), (Some(before - 40.0), speed));
        let mut last = before - 40.0;
        let mut t = ms(50);
        while let Some(r) = glide.step(at + t) {
            assert!(0.0 < r && r < last, "steadily closing: {r} after {last}");
            last = r;
            t += ms(16);
        }
        assert!(t < spring::TIME_CAP, "{t:?}");
        // Upward, the same.
        let mut up = Glide::new(0, -300.0, t0, None);
        up.step(t0 + ms(40));
        assert!(up.correct(-20.0));
        assert_eq!(up.remaining(), Some(-20.0));
    }

    #[test]
    fn a_click_mid_glide_carries_its_speed_to_the_new_entry() {
        let t0 = Instant::now();
        let mut first = Glide::new(40, 2000.0, t0, None);
        let at = t0 + ms(100);
        let r = first.step(at).unwrap();
        let speed = first.velocity();
        assert!(speed < -1000.0, "on its way: {speed}");
        // A tick 500pt farther on: no stop, no restart.
        let mut second = Glide::new(48, r + 500.0, at, Some(&first));
        assert_eq!((second.remaining(), second.velocity()), (Some(r + 500.0), speed));
        let next = second.step(at + ms(16)).unwrap();
        let moved = r + 500.0 - next;
        assert!((moved - -speed * 0.016).abs() < 5.0, "the same pace: {moved} at {speed}");
        // Fresh, it would have started from rest.
        let mut fresh = Glide::new(48, r + 500.0, at, None);
        assert_eq!(fresh.velocity(), 0.0);
        let from_rest = r + 500.0 - fresh.step(at + ms(16)).unwrap();
        assert!(from_rest < moved, "{from_rest} {moved}");
    }

    #[test]
    fn the_glide_measures_its_gap_through_the_entries_up_to_a_cap() {
        let h = |k: usize| if k == 2 { 50.0 } else { 100.0 };
        // Down from the top of entry 0 to entry 3: 100 + 100 + 50.
        assert_eq!(glide_gap((0, 0.0), 3, 1000.0, h), 250.0);
        // From 30 into entry 1.
        assert_eq!(glide_gap((1, 30.0), 3, 1000.0, h), 120.0);
        // Already there, or partway into it (it comes back up).
        assert_eq!(glide_gap((3, 0.0), 3, 1000.0, h), 0.0);
        assert_eq!(glide_gap((3, 20.0), 3, 1000.0, h), -20.0);
        // Up to an entry above.
        assert_eq!(glide_gap((3, 10.0), 1, 1000.0, h), -160.0);
        // Far: no more than the cap, without walking every entry.
        let walked = std::cell::Cell::new(0);
        let counted = |_: usize| {
            walked.set(walked.get() + 1);
            100.0
        };
        assert_eq!(glide_gap((0, 0.0), 10_000, 500.0, counted), 500.0);
        assert!(walked.get() <= 6, "{}", walked.get());
        assert_eq!(glide_gap((9_000, 0.0), 2, 500.0, |_| 100.0), -500.0);
    }

    #[test]
    fn the_glides_top_is_placed_through_the_entries() {
        let h = |k: usize| if k == 2 { 50.0 } else { 100.0 };
        // At the entry.
        assert_eq!(glide_top(3, 0.0, 10, h), (3, 0.0));
        // Above it: back through entry 2 (50) into entry 1.
        assert_eq!(glide_top(3, 30.0, 10, h), (2, 20.0));
        assert_eq!(glide_top(3, 50.0, 10, h), (2, 0.0));
        assert_eq!(glide_top(3, 120.0, 10, h), (1, 30.0));
        // Not above the first entry's top.
        assert_eq!(glide_top(3, 1000.0, 10, h), (0, 0.0));
        // Below it: into the entry, then past it.
        assert_eq!(glide_top(3, -40.0, 10, h), (3, 40.0));
        assert_eq!(glide_top(1, -130.0, 10, h), (2, 30.0));
        // Not past the last entry.
        assert_eq!(glide_top(8, -1000.0, 10, h), (9, 100.0));
        // A gap measured by glide_gap places the top back where it was.
        let top = (1, 30.0);
        assert_eq!(glide_top(3, glide_gap(top, 3, 1000.0, h), 10, h), top);
        let top = (5, 12.0);
        assert_eq!(glide_top(2, glide_gap(top, 2, 1000.0, h), 10, h), top);
    }

    #[test]
    fn the_label_names_the_slot_nearest_the_pointer() {
        // Ticks 9 apart: halfway between two goes to the lower one, short
        // of it to the upper.
        assert_eq!(nearest_slot(0.0, 9.0, 5), Some(0));
        assert_eq!(nearest_slot(4.0, 9.0, 5), Some(0));
        assert_eq!(nearest_slot(4.5, 9.0, 5), Some(1));
        assert_eq!(nearest_slot(20.0, 9.0, 5), Some(2));
        assert_eq!(nearest_slot(22.6, 9.0, 5), Some(3));
        // Above the first tick: the first; below the last: the last.
        assert_eq!(nearest_slot(-40.0, 9.0, 5), Some(0));
        assert_eq!(nearest_slot(500.0, 9.0, 5), Some(4));
        // No slots, none; a NaN, the first.
        assert_eq!(nearest_slot(10.0, 9.0, 0), None);
        assert_eq!(nearest_slot(f32::NAN, 9.0, 5), Some(0));
    }

    #[test]
    fn the_label_names_entries_and_never_a_release() {
        // Ticks 10 apart from 8 down, slot 2 a release, the strip scrolled
        // 5: a slot's tick is at 8.5 + 10k - 5.
        let span = (8.0, 48.0);
        let release = |k: usize| k != 2;
        let target = |y: f32| label_target(Some(y), span, 5.0, 10.0, 5, release);
        assert_eq!(slot_at(13.5, span, 5.0, 10.0, 5), Some(1));
        assert_eq!(slot_at(23.5, span, 5.0, 10.0, 5), Some(2));
        // Nearest an entry: at the pointer.
        assert_eq!(target(13.5), Some(13.5));
        assert_eq!(target(17.0), Some(17.0));
        // Nearest the release, from halfway on either side of it: none.
        assert_eq!(target(18.5), None);
        assert_eq!(target(23.5), None);
        assert_eq!(target(28.4), None);
        // Past it, the next entry again.
        assert_eq!(target(28.5), Some(28.5));
        // Above or below the ticks, the end's slot names it.
        assert_eq!(slot_at(-30.0, span, 5.0, 10.0, 5), Some(0));
        assert_eq!(slot_at(400.0, span, 5.0, 10.0, 5), Some(4));
        // Nowhere it names a slot, or no slots: none.
        assert_eq!(label_target(None, span, 5.0, 10.0, 5, release), None);
        assert_eq!(label_target(Some(13.5), span, 5.0, 10.0, 0, release), None);
    }

    #[test]
    fn the_label_stays_inside_the_body() {
        // Centered on the pointer where there's room.
        assert_eq!(label_top(200.0, 40.0, 8.0, 592.0), 180.0);
        // Near the top or the foot: held inside.
        assert_eq!(label_top(10.0, 40.0, 8.0, 592.0), 8.0);
        assert_eq!(label_top(590.0, 40.0, 8.0, 592.0), 552.0);
        // Taller than the room: its top at the top.
        assert_eq!(label_top(50.0, 700.0, 8.0, 592.0), 8.0);
    }

    #[test]
    fn the_label_follows_the_pointer_on_a_short_ease() {
        // Most of the way in a frame or two, all of it by ~120ms.
        let one = follow(0.0, 100.0, ms(16));
        assert!(40.0 < one && one < 60.0, "{one}");
        let three_tau = follow(0.0, 100.0, ms(75));
        assert!(94.0 < three_tau && three_tau < 96.0, "{three_tau}");
        assert!(follow(0.0, 100.0, ms(80)) > 95.0);
        assert!(100.0 - follow(0.0, 100.0, ms(120)) < 1.0);
        assert_eq!(follow(0.0, 100.0, ms(140)), 100.0, "settles on it");
        // Upward the same.
        assert!((follow(100.0, 0.0, ms(16)) - (100.0 - one)).abs() < 1e-3);
        // Frame-rate independent: two frames land where one as long does.
        let twice = follow(follow(0.0, 100.0, ms(8)), 100.0, ms(8));
        assert!((twice - one).abs() < 1e-3, "{twice} {one}");
        assert_eq!(follow(30.0, 30.0, ms(0)), 30.0);
    }

    #[test]
    fn the_label_fades_in_at_the_pointer_follows_it_and_fades_out_where_it_is() {
        let t0 = Instant::now();
        let mut l = StripLabel::default();
        assert_eq!(l.opacity(t0), 0.0);
        assert!(!l.point(None, t0, false), "nothing to hide");
        // In: at the pointer at once, fading in.
        assert!(l.point(Some(200.0), t0, false));
        assert_eq!((l.y(), l.opacity(t0)), (200.0, 0.0));
        let half = l.opacity(t0 + LABEL_FADE / 2);
        assert!(0.4 < half && half < 0.6, "{half}");
        assert_eq!(l.opacity(t0 + LABEL_FADE), 1.0);
        assert!(l.moving(t0));
        l.step(t0 + LABEL_FADE);
        assert!(!l.moving(t0 + LABEL_FADE));
        // The pointer moves: the label closes on it over the frames after.
        let t1 = t0 + ms(200);
        l.step(t1);
        assert!(l.point(Some(300.0), t1, false), "a new height to close on");
        assert_eq!(l.y(), 200.0);
        assert!(l.moving(t1));
        l.step(t1 + ms(16));
        assert!(200.0 < l.y() && l.y() < 300.0, "{}", l.y());
        l.step(t1 + ms(150));
        assert_eq!(l.y(), 300.0);
        assert!(!l.moving(t1 + ms(150)));
        assert_eq!(l.target(), Some(300.0));
        // Out: it fades where it is.
        let t2 = t1 + ms(400);
        assert!(l.point(None, t2, false));
        assert_eq!(l.target(), None);
        assert_eq!((l.y(), l.opacity(t2)), (300.0, 1.0));
        let half = l.opacity(t2 + LABEL_FADE / 2);
        assert!(0.4 < half && half < 0.6, "{half}");
        assert_eq!(l.opacity(t2 + LABEL_FADE), 0.0);
        // Back mid-fade: it fades back in from where it got to, gliding
        // from where it is.
        let mut back = l.clone();
        let t3 = t2 + LABEL_FADE / 2;
        back.point(Some(100.0), t3, false);
        assert!((back.opacity(t3) - half).abs() < 1e-4);
        assert_eq!(back.y(), 300.0);
        // Back once it's gone: at the pointer, no slide.
        let t4 = t2 + LABEL_FADE * 2;
        l.point(Some(100.0), t4, false);
        assert_eq!((l.y(), l.opacity(t4)), (100.0, 0.0));
    }

    #[test]
    fn under_reduce_motion_the_label_moves_with_the_pointer_and_does_not_fade() {
        let t0 = Instant::now();
        let mut l = StripLabel::default();
        l.point(Some(200.0), t0, true);
        assert_eq!((l.y(), l.opacity(t0)), (200.0, 1.0));
        l.point(Some(260.0), t0 + ms(5), true);
        assert_eq!(l.y(), 260.0, "exactly with the pointer");
        assert!(!l.moving(t0 + ms(5)));
        l.point(None, t0 + ms(10), true);
        assert_eq!(l.opacity(t0 + ms(10)), 0.0);
        assert!(!l.moving(t0 + ms(10)));
    }

    #[test]
    fn the_reach_takes_in_the_column_and_the_entries_beside_it() {
        // Ticks on x = 20 from 20 down to 380.
        let span = (20.0, 380.0);
        // Over the column, along the ticks.
        assert!(within_reach((10.0, 200.0), 20.0, span));
        // Off the column among the entries, 60pt right of the strip.
        assert!(within_reach((80.0, 200.0), 20.0, span));
        assert!(within_reach((119.0, 200.0), 20.0, span));
        // Past the reach across, or beyond the ends.
        assert!(!within_reach((120.0, 200.0), 20.0, span));
        assert!(within_reach((20.0, 470.0), 20.0, span));
        assert!(!within_reach((20.0, 480.0), 20.0, span));
        assert!(!within_reach((80.0, 460.0), 20.0, span), "60 across and 80 down is 100 away");
        assert!(within_reach((20.0, 0.0), 20.0, span));
    }

    #[test]
    fn the_label_shows_and_goes_with_the_pull() {
        let t0 = Instant::now();
        let (mut m, mut l) = (StripMotion::default(), StripLabel::default());
        // What the page does with each move: the motion first, then the
        // label from where the ticks reach.
        let point = |m: &mut StripMotion, l: &mut StripLabel, at: Option<Spot>, near: bool, now: Instant| {
            m.point(at, near, OFF, now, false);
            l.point(m.named().map(|(_, y)| y), now, false);
        };
        // Out of reach: neither.
        point(&mut m, &mut l, Some((300.0, 40.0)), false, t0);
        assert_eq!((m.pull(t0), l.target()), (None, None));
        // Off the column but in reach, 60pt right of the strip: the ticks
        // pull and the label shows at the pointer's height.
        point(&mut m, &mut l, Some((80.0, 120.0)), true, t0);
        assert_eq!(m.pull(t0), Some(((80.0, 120.0), 1.0)));
        assert_eq!((l.target(), l.y()), (Some(120.0), 120.0));
        assert_eq!(l.opacity(t0 + LABEL_FADE), 1.0);
        // Out of reach: the ticks start easing back and the label fading,
        // the same moment.
        let t1 = t0 + ms(400);
        point(&mut m, &mut l, Some((300.0, 120.0)), false, t1);
        assert!(m.pull(t1).is_some_and(|(_, s)| s == 1.0) && m.pull(t1 + ms(1)).is_some_and(|(_, s)| s < 1.0));
        assert_eq!(l.target(), None);
        assert!(l.opacity(t1 + ms(1)) < 1.0);
        assert_eq!(l.opacity(t1 + LABEL_FADE), 0.0);
        // Back in reach, then off the page: the same.
        let t2 = t1 + ms(400);
        point(&mut m, &mut l, Some((40.0, 200.0)), true, t2);
        assert_eq!(l.target(), Some(200.0));
        point(&mut m, &mut l, None, true, t2 + ms(50));
        assert_eq!(m.named(), None);
        assert_eq!(l.target(), None, "off the page counts as out of reach");
    }

    #[test]
    fn over_the_column_the_label_shows_in_reach_or_not() {
        let t0 = Instant::now();
        let mut m = StripMotion::default();
        // Over the column (0 away) among the ticks.
        m.point(Some((10.0, 120.0)), true, 0.0, t0, false);
        assert_eq!(m.named(), Some((10.0, 120.0)));
        // Over the column but below a short strip, out of the ticks' reach:
        // still named (the last slot), the ticks at rest.
        m.point(Some((10.0, 560.0)), false, 0.0, t0 + ms(10), false);
        assert_eq!(m.named(), Some((10.0, 560.0)));
        assert!(m.pull(t0 + PULL_FADE * 2).is_none());
        // Just off the column there, out of reach: gone.
        m.point(Some((60.0, 560.0)), false, 4.0, t0 + ms(20), false);
        assert_eq!(m.named(), None);
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Out of the strip column's hold reach.
    const OFF: f32 = STRIP_HOLD_REACH + 100.0;

    #[test]
    fn the_pull_follows_the_pointer_and_eases_off_when_it_leaves() {
        let t0 = Instant::now();
        let mut m = StripMotion::default();
        assert_eq!(m.pull(t0), None);
        // Far from the ticks: nothing to draw.
        assert!(!m.point(Some((300.0, 40.0)), false, OFF, t0, false));
        assert_eq!(m.pull(t0), None);
        // In reach: full strength from where it is, at once.
        assert!(m.point(Some((40.0, 80.0)), true, OFF, t0, false));
        assert_eq!(m.pull(t0), Some(((40.0, 80.0), 1.0)));
        assert!(m.point(Some((44.0, 90.0)), true, OFF, t0, false));
        assert_eq!(m.pull(t0 + ms(500)), Some(((44.0, 90.0), 1.0)), "no lag, no decay while in reach");
        assert!(!m.moving(t0));
        // Out of reach in one jump: eases back from where it last pulled.
        let left = t0 + ms(1000);
        assert!(m.point(Some((400.0, 90.0)), false, OFF, left, false));
        let (spot, strength) = m.pull(left).unwrap();
        assert_eq!((spot, strength), ((44.0, 90.0), 1.0));
        let (_, mid) = m.pull(left + PULL_FADE / 2).unwrap();
        assert!(0.0 < mid && mid < 0.5, "{mid}");
        assert!(m.moving(left + PULL_FADE / 2));
        assert_eq!(m.pull(left + PULL_FADE), None);
        assert!(!m.moving(left + PULL_FADE));
        // Back in reach mid-fade: the pointer pulls again, at full.
        let mut m2 = m.clone();
        assert!(m2.point(Some((30.0, 20.0)), true, OFF, left + ms(50), false));
        assert_eq!(m2.pull(left + ms(50)), Some(((30.0, 20.0), 1.0)));
        // Off the page: the same ease.
        let mut m3 = StripMotion::default();
        m3.point(Some((10.0, 10.0)), true, OFF, t0, false);
        m3.point(None, true, OFF, t0, false);
        assert!(!m3.near());
        assert_eq!(m3.pull(t0), Some(((10.0, 10.0), 1.0)));
    }

    #[test]
    fn reduce_motion_drops_the_eases_but_not_the_pull() {
        let t0 = Instant::now();
        let mut m = StripMotion::default();
        m.point(Some((40.0, 80.0)), true, 0.0, t0, true);
        assert_eq!(m.pull(t0), Some(((40.0, 80.0), 1.0)), "the growth stays");
        m.drew(30.0);
        m.point(Some((400.0, 80.0)), false, OFF, t0, true);
        assert_eq!(m.pull(t0), None, "at rest at once");
        assert_eq!(m.offset(120.0, 500.0, t0), 120.0, "following the reader at once");
        assert!(!m.moving(t0));
    }

    #[test]
    fn over_the_column_the_strip_holds_scrolls_and_eases_back() {
        let t0 = Instant::now();
        let mut m = StripMotion::default();
        m.drew(40.0);
        // Following the reader while the pointer is elsewhere.
        assert_eq!(m.offset(40.0, 200.0, t0), 40.0);
        // In over the column: held where it drew, whatever the reader does.
        assert!(m.point(Some((30.0, 100.0)), true, 0.0, t0, false));
        assert!(m.held());
        assert_eq!(m.offset(90.0, 200.0, t0), 40.0);
        // The wheel scrolls it within its overflow (600 in a 400 room).
        assert!(m.wheel(25.0, 600.0, 400.0));
        assert_eq!(m.offset(90.0, 200.0, t0), 65.0);
        m.drew(65.0);
        assert!(m.wheel(-500.0, 600.0, 400.0));
        assert_eq!(m.offset(90.0, 200.0, t0), 0.0);
        m.drew(0.0);
        assert!(!m.wheel(-5.0, 600.0, 400.0), "already at its start");
        assert!(m.wheel(1000.0, 600.0, 400.0));
        assert_eq!(m.offset(90.0, 200.0, t0), 200.0);
        m.drew(200.0);
        // A strip that fits holds at 0 and the wheel moves nothing.
        let mut fits = StripMotion::default();
        fits.point(Some((30.0, 10.0)), true, 0.0, t0, false);
        assert!(!fits.wheel(30.0, 300.0, 400.0));
        assert_eq!(fits.offset(0.0, 0.0, t0), 0.0);
        // Moving within the column keeps the hold.
        m.point(Some((32.0, 140.0)), true, 0.0, t0, false);
        assert_eq!(m.offset(90.0, 200.0, t0), 200.0);
        // Off the column but within reach of it: still held, whatever the
        // reader does.
        m.point(Some((80.0, 140.0)), true, 24.0, t0, false);
        assert!(m.held());
        assert_eq!(m.offset(150.0, 200.0, t0), 200.0);
        // Out of reach (still near a tick): springs back to the reader's.
        let out = t0 + ms(1000);
        assert!(m.point(Some((300.0, 140.0)), true, OFF, out, false));
        assert!(!m.held());
        assert_eq!(m.offset(90.0, 200.0, out), 200.0);
        let mut back = m.clone();
        let mid = m.offset(90.0, 200.0, out + ms(60));
        assert!(90.0 < mid && mid < 200.0, "{mid}");
        m.drew(mid);
        assert!(m.moving(out + ms(60)));
        // The target is read each frame: it lands on where the reader is.
        let mut t = ms(60);
        while m.moving(out + t) {
            t += ms(16);
            let at = m.offset(120.0, 200.0, out + t);
            m.drew(at);
        }
        assert_eq!(m.offset(120.0, 200.0, out + t), 120.0);
        assert!(t < ms(250), "{t:?}");
        // Back in mid-return: it coasts to a stop from the speed it had,
        // and holds there.
        let x = back.offset(90.0, 200.0, out + ms(20));
        back.drew(x);
        assert!(back.point(Some((30.0, 140.0)), true, 0.0, out + ms(20), false));
        let mut last = x;
        let mut t = ms(20);
        while back.moving(out + t) {
            t += ms(8);
            let at = back.offset(400.0, 200.0, out + t);
            assert!(at <= last && at > 90.0, "slowing to a stop on its way: {at} after {last}");
            back.drew(at);
            last = at;
        }
        assert!(last < x - 1.0, "it carried on a way: {last} from {x}");
        assert_eq!(back.offset(400.0, 200.0, out + t + ms(500)), last, "and holds");
        // A held offset past a room that grew is kept within the overflow.
        assert_eq!(back.offset(90.0, 100.0, out), 100.0);
    }

    #[test]
    fn the_hold_lasts_until_the_pointer_is_its_reach_from_the_column() {
        let t0 = Instant::now();
        // Held from over the column, then off it by `away`.
        let held_then = |away: f32| {
            let mut m = StripMotion::default();
            m.drew(80.0);
            m.point(Some((30.0, 100.0)), false, 0.0, t0, false);
            m.point(Some((30.0 + away, 100.0)), false, away, t0 + ms(10), false);
            m
        };
        // Just inside the reach: still held, wherever the reader is.
        let mut inside = held_then(STRIP_HOLD_REACH - 1.0);
        assert!(inside.held());
        assert_eq!(inside.offset(300.0, 500.0, t0 + ms(20)), 80.0);
        assert!(!inside.moving(t0 + ms(20)));
        // At or just past it: springs back to following the reader.
        for away in [STRIP_HOLD_REACH, STRIP_HOLD_REACH + 1.0] {
            let mut past = held_then(away);
            assert!(!past.held(), "{away}");
            assert!(past.moving(t0 + ms(10)));
            // The frame it let go on starts the spring from where it drew.
            assert_eq!(past.offset(300.0, 500.0, t0 + ms(10)), 80.0);
            let at = past.offset(300.0, 500.0, t0 + ms(40));
            assert!(80.0 < at && at < 300.0, "{away}: {at}");
        }
        // Off the page (out of the window) from within reach: let go too.
        let mut gone = held_then(50.0);
        assert!(gone.point(None, false, 50.0, t0 + ms(20), false));
        assert!(!gone.held());
        assert!(gone.moving(t0 + ms(20)));
        // Near the column, with no hold to keep: the strip follows the
        // reader (only the column itself starts a hold).
        let mut m = StripMotion::default();
        m.drew(40.0);
        assert!(!m.point(Some((150.0, 100.0)), false, 100.0, t0, false));
        assert!(!m.held());
        assert_eq!(m.offset(90.0, 500.0, t0), 90.0);
    }

    #[test]
    fn back_within_reach_mid_return_the_strip_coasts_to_a_stop_and_holds() {
        let t0 = Instant::now();
        let mut m = StripMotion::default();
        m.drew(400.0);
        m.point(Some((30.0, 100.0)), false, 0.0, t0, false);
        m.point(Some((300.0, 100.0)), false, OFF, t0, false);
        assert_eq!(m.offset(0.0, 1000.0, t0), 400.0);
        let x = m.offset(0.0, 1000.0, t0 + ms(30));
        m.drew(x);
        assert!(0.0 < x && x < 400.0, "{x}");
        // Back within reach, though not over the column.
        let away = STRIP_HOLD_REACH - 1.0;
        assert!(m.point(Some((30.0 + away, 100.0)), false, away, t0 + ms(30), false));
        assert!(m.held());
        let mut last = x;
        let mut t = ms(30);
        while m.moving(t0 + t) {
            t += ms(8);
            let at = m.offset(0.0, 1000.0, t0 + t);
            assert!(at <= last && at > 0.0, "slowing to a stop on its way: {at} after {last}");
            assert!(last - at < 400.0 * 8.0 / 30.0, "no snap: {at} after {last}");
            m.drew(at);
            last = at;
        }
        assert_eq!(m.offset(0.0, 1000.0, t0 + t + ms(500)), last, "and holds");
        // Moving about within reach keeps it there.
        m.point(Some((100.0, 300.0)), false, 44.0, t0 + t + ms(600), false);
        assert_eq!(m.offset(0.0, 1000.0, t0 + t + ms(600)), last);
    }

    #[test]
    fn the_strip_takes_longer_to_return_the_farther_it_has_to_go() {
        let t0 = Instant::now();
        let back = |from: f32| {
            let mut m = StripMotion::default();
            m.drew(from);
            m.point(Some((30.0, 100.0)), true, 0.0, t0, false);
            m.point(Some((300.0, 100.0)), false, OFF, t0, false);
            let mut t = Duration::ZERO;
            while m.moving(t0 + t) {
                t += ms(1);
                let at = m.offset(0.0, 5000.0, t0 + t);
                m.drew(at);
            }
            t
        };
        let (near, far, farther) = (back(30.0), back(600.0), back(2000.0));
        assert!(near < ms(180) && near < far && far < farther, "{near:?} {far:?} {farther:?}");
        assert!(farther <= spring::TIME_CAP, "{farther:?}");
    }

    #[test]
    fn the_wheel_mid_return_takes_the_strip_from_where_it_drew() {
        let t0 = Instant::now();
        let mut m = StripMotion::default();
        m.drew(200.0);
        m.point(Some((30.0, 100.0)), true, 0.0, t0, false);
        m.point(Some((300.0, 100.0)), false, OFF, t0, false);
        let at = m.offset(0.0, 400.0, t0 + ms(40));
        m.drew(at);
        m.point(Some((30.0, 100.0)), true, 0.0, t0 + ms(40), false);
        assert!(m.wheel(10.0, 800.0, 400.0));
        assert_eq!(m.offset(0.0, 400.0, t0 + ms(41)), at + 10.0);
        assert!(!m.moving(t0 + ms(41)));
    }
}
