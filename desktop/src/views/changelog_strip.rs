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
//! - **Hold.** While the pointer is over the strip's column, the strip
//!   keeps the offset it had when the pointer came in, so a click that
//!   scrolls the entries leaves the clicked tick under the pointer, and the
//!   wheel moves it within its overflow ([`StripMotion::wheel`]). When the
//!   pointer leaves the column, the strip eases from there back to the
//!   offset that follows the reader, over [`STRIP_RETURN`]; the target is
//!   read every frame, so it lands where the reader is even if they move.
//!
//! - **Glide.** A click on a tick scrolls the entries to its entry over
//!   [`GLIDE`], whatever the distance: an entry farther than a view away is
//!   jumped to just short of, a view's height ([`glide_gap`]), and the last
//!   stretch glides ([`Glide`], [`glide_top`]).
//!
//! Under Reduce Motion none of them eases: the ticks are at rest and the
//! strip follows the reader the moment the pointer goes, and a click lands
//! on its entry at once. The growth itself stays.
//!
//! Positions are in points from the page body's top-left corner (the room
//! the list and the strip share); times come from the caller's clock.

use std::time::{Duration, Instant};

use shelbi_app::changelog::strip_scrolled;

use crate::theme::motion::ease_out_smooth;

/// How long the ticks take to ease back to rest once the pointer is out of
/// their reach.
pub const PULL_FADE: Duration = Duration::from_millis(150);
/// How long the strip takes to ease back to following the reader once the
/// pointer leaves its column.
pub const STRIP_RETURN: Duration = Duration::from_millis(200);

/// How long a tick click's scroll to its entry takes, near or far.
pub const GLIDE: Duration = Duration::from_millis(250);

/// A point on the page's body, in points from its top-left corner.
pub type Spot = (f32, f32);

/// The strip's motion under the pointer (see the module docs).
#[derive(Debug, Clone, Default)]
pub struct StripMotion {
    /// The pointer over the page's body, while it is.
    at: Option<Spot>,
    /// Whether the pointer was within reach of a tick when it last moved.
    near: bool,
    /// Where the pointer last pulled from when it went out of reach, and
    /// when: the ticks ease back to rest from there.
    fading: Option<(Spot, Instant)>,
    /// The strip's own offset while the pointer is over its column.
    held: Option<f32>,
    /// From a held offset back to following the reader: from where, since
    /// when.
    returning: Option<(f32, Instant)>,
    /// The offset the strip last drew at (where a hold starts from).
    drawn: f32,
}

/// How far `start` is through a `span` long ease at `now`, 0 to 1.
fn progress(start: Instant, span: Duration, now: Instant) -> f32 {
    (now.saturating_duration_since(start).as_secs_f32() / span.as_secs_f32()).min(1.0)
}

impl StripMotion {
    /// The pointer moved to `at` on the page's body (`None`: off it, or the
    /// page is covered), `near` a tick or not and `over` the strip's
    /// column or not. Whether the strip draws differently for it.
    pub fn point(&mut self, at: Option<Spot>, near: bool, over: bool, now: Instant, reduce_motion: bool) -> bool {
        let near = near && at.is_some();
        let over = over && at.is_some();
        let was_near = self.near;
        if near {
            self.fading = None;
        } else if was_near {
            // Out of reach: ease back from where it last pulled.
            self.fading = self.at.filter(|_| !reduce_motion).map(|spot| (spot, now));
        }
        let was_over = self.held.is_some();
        if over && !was_over {
            // Hold the strip where it is (mid-return included).
            self.held = Some(self.drawn);
            self.returning = None;
        } else if !over && was_over {
            let from = self.held.take().unwrap_or(self.drawn);
            self.returning = (!reduce_motion).then_some((from, now));
        }
        self.at = at;
        self.near = near;
        near || was_near || over != was_over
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
    /// `overflow`), on its way back, or `follow`, the one that follows the
    /// reader.
    pub fn offset(&self, follow: f32, overflow: f32, now: Instant) -> f32 {
        if let Some(held) = self.held {
            return held.clamp(0.0, overflow.max(0.0));
        }
        match self.returning {
            Some((from, start)) => {
                let t = progress(start, STRIP_RETURN, now);
                from + (follow - from) * ease_out_smooth(t)
            }
            None => follow,
        }
    }

    /// The strip drew at `offset` (where a hold starts from).
    pub fn drew(&mut self, offset: f32) {
        self.drawn = offset;
    }

    /// The wheel over the strip's column moved it `delta` toward its end:
    /// within its overflow, from where it is (the pointer is over it, so it
    /// holds). Whether it moved.
    pub fn wheel(&mut self, delta: f32, length: f32, room: f32) -> bool {
        let from = self.held.unwrap_or(self.drawn).clamp(0.0, (length - room).max(0.0));
        let to = strip_scrolled(from, delta, length, room);
        self.held = Some(to);
        self.returning = None;
        to != self.drawn
    }

    /// Whether an ease is still running at `now` (draw again next frame).
    pub fn moving(&self, now: Instant) -> bool {
        let fading = !self.near && self.fading.is_some_and(|(_, s)| progress(s, PULL_FADE, now) < 1.0);
        let returning = self.held.is_none() && self.returning.is_some_and(|(_, s)| progress(s, STRIP_RETURN, now) < 1.0);
        fading || returning
    }

    /// The offset the strip last drew at.
    #[cfg(feature = "visual-check")]
    pub fn drawn(&self) -> f32 {
        self.drawn
    }

    /// Whether the strip keeps its own offset (the pointer is over it).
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

/// A tick click's scroll to entry `target`: the view's top `gap` points
/// above the entry's top when it started (below it when negative), closing
/// on an ease-out over [`GLIDE`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Glide {
    pub target: usize,
    gap: f32,
    start: Instant,
}

impl Glide {
    pub fn new(target: usize, gap: f32, start: Instant) -> Self {
        Glide { target, gap, start }
    }

    /// How far above the entry's top the view's top is at `now` (below it
    /// when negative), or `None` once it has landed.
    pub fn remaining(&self, now: Instant) -> Option<f32> {
        let t = progress(self.start, GLIDE, now);
        (t < 1.0).then(|| self.gap * (1.0 - ease_out_smooth(t)))
    }
}

/// How far the view's top, `top` (an entry and the points into it), is
/// above entry `target`'s top (negative: below it), walked through the
/// entries' heights (`height(ix)`), and no farther than `cap` either way: a
/// glide from farther starts `cap` short of the entry.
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

    #[test]
    fn a_glide_closes_on_its_entry_in_a_fixed_time() {
        let t0 = Instant::now();
        let near = Glide::new(4, 120.0, t0);
        let far = Glide::new(400, 600.0, t0);
        assert_eq!(near.remaining(t0), Some(120.0));
        // Ease-out: most of the way in the first half.
        let half = near.remaining(t0 + GLIDE / 2).unwrap();
        assert!(0.0 < half && half < 60.0, "{half}");
        // Near or far, it lands at GLIDE.
        assert_eq!(near.remaining(t0 + GLIDE), None);
        assert_eq!(far.remaining(t0 + GLIDE), None);
        assert!(far.remaining(t0 + GLIDE - ms(1)).is_some());
        // Upward (the entry above the view) closes from below.
        let up = Glide::new(0, -90.0, t0);
        let r = up.remaining(t0 + GLIDE / 4).unwrap();
        assert!(-90.0 < r && r < 0.0, "{r}");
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

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn the_pull_follows_the_pointer_and_eases_off_when_it_leaves() {
        let t0 = Instant::now();
        let mut m = StripMotion::default();
        assert_eq!(m.pull(t0), None);
        // Far from the ticks: nothing to draw.
        assert!(!m.point(Some((300.0, 40.0)), false, false, t0, false));
        assert_eq!(m.pull(t0), None);
        // In reach: full strength from where it is, at once.
        assert!(m.point(Some((40.0, 80.0)), true, false, t0, false));
        assert_eq!(m.pull(t0), Some(((40.0, 80.0), 1.0)));
        assert!(m.point(Some((44.0, 90.0)), true, false, t0, false));
        assert_eq!(m.pull(t0 + ms(500)), Some(((44.0, 90.0), 1.0)), "no lag, no decay while in reach");
        assert!(!m.moving(t0));
        // Out of reach in one jump: eases back from where it last pulled.
        let left = t0 + ms(1000);
        assert!(m.point(Some((400.0, 90.0)), false, false, left, false));
        let (spot, strength) = m.pull(left).unwrap();
        assert_eq!((spot, strength), ((44.0, 90.0), 1.0));
        let (_, mid) = m.pull(left + PULL_FADE / 2).unwrap();
        assert!(0.0 < mid && mid < 0.5, "{mid}");
        assert!(m.moving(left + PULL_FADE / 2));
        assert_eq!(m.pull(left + PULL_FADE), None);
        assert!(!m.moving(left + PULL_FADE));
        // Back in reach mid-fade: the pointer pulls again, at full.
        let mut m2 = m.clone();
        assert!(m2.point(Some((30.0, 20.0)), true, false, left + ms(50), false));
        assert_eq!(m2.pull(left + ms(50)), Some(((30.0, 20.0), 1.0)));
        // Off the page: the same ease.
        let mut m3 = StripMotion::default();
        m3.point(Some((10.0, 10.0)), true, false, t0, false);
        m3.point(None, true, false, t0, false);
        assert!(!m3.near());
        assert_eq!(m3.pull(t0), Some(((10.0, 10.0), 1.0)));
    }

    #[test]
    fn reduce_motion_drops_the_eases_but_not_the_pull() {
        let t0 = Instant::now();
        let mut m = StripMotion::default();
        m.point(Some((40.0, 80.0)), true, true, t0, true);
        assert_eq!(m.pull(t0), Some(((40.0, 80.0), 1.0)), "the growth stays");
        m.drew(30.0);
        m.point(Some((400.0, 80.0)), false, false, t0, true);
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
        assert!(m.point(Some((30.0, 100.0)), true, true, t0, false));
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
        fits.point(Some((30.0, 10.0)), true, true, t0, false);
        assert!(!fits.wheel(30.0, 300.0, 400.0));
        assert_eq!(fits.offset(0.0, 0.0, t0), 0.0);
        // Moving within the column keeps the hold.
        m.point(Some((32.0, 140.0)), true, true, t0, false);
        assert_eq!(m.offset(90.0, 200.0, t0), 200.0);
        // Out of the column (still near): eases back to the reader's.
        let out = t0 + ms(1000);
        assert!(m.point(Some((80.0, 140.0)), true, false, out, false));
        assert!(!m.held());
        assert_eq!(m.offset(90.0, 200.0, out), 200.0);
        let mid = m.offset(90.0, 200.0, out + STRIP_RETURN / 2);
        assert!(90.0 < mid && mid < 200.0, "{mid}");
        assert!(m.moving(out + STRIP_RETURN / 2));
        // The target is read each frame: it lands on where the reader is.
        assert_eq!(m.offset(120.0, 200.0, out + STRIP_RETURN), 120.0);
        assert!(!m.moving(out + STRIP_RETURN));
        // Back in mid-return: held where it drew.
        let mut back = m.clone();
        back.drew(150.0);
        back.point(Some((30.0, 140.0)), true, true, out + ms(50), false);
        assert_eq!(back.offset(90.0, 200.0, out + ms(60)), 150.0);
        // A held offset past a room that grew is kept within the overflow.
        assert_eq!(back.offset(90.0, 100.0, out), 100.0);
    }
}
