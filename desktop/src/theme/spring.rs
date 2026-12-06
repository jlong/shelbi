//! A one-dimensional spring for scripted scrolls ([`Spring1D`]): a move
//! takes time in proportion to the distance it covers, so a nudge settles
//! fast and a long trip visibly travels.
//!
//! - **Critically damped.** The spring closes on its target at
//!   [`OMEGA`] rad/s with no overshoot or wobble: a move of tens of points
//!   settles in about 120 to 180ms.
//! - **A speed cap.** A plain spring takes about as long for any distance,
//!   so its speed is held to [`MAX_SPEED`]: a long trip cruises, then eases
//!   into its target.
//! - **A time cap.** No move runs past about [`TIME_CAP`]: a target farther
//!   than the spring covers in that time ([`reach`]) is jumped toward, to
//!   that distance short of it, in the direction of travel (it reads as a
//!   fast scroll, not a teleport), and the rest animates.
//! - **Retargeting keeps momentum.** A new target ([`Spring1D::to`]) keeps
//!   the spring's position and velocity, so there is never a velocity jump
//!   or a restart stutter.
//!
//! It is stepped by real elapsed time from the caller's clock, in whole
//! [`STEP`]s on the exact critically damped solution, so it is frame-rate
//! independent: one long frame lands exactly where many short ones do.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The spring's natural frequency, rad/s (critically damped: its damping
/// is `2 * OMEGA`). 20pt settle in about 125ms, 100pt in about 170ms.
pub const OMEGA: f32 = 44.0;
/// The fastest the spring moves, in points a second: a trip much past
/// 300pt cruises at it.
pub const MAX_SPEED: f32 = 5000.0;
/// The longest a move takes from rest.
pub const TIME_CAP: Duration = Duration::from_millis(700);
/// The spring's integration step: it moves in whole steps of this.
pub const STEP: Duration = Duration::from_millis(1);
/// It is at its target once within this many points...
const SETTLE: f32 = 0.5;
/// ...and slower than this many points a second.
const SETTLE_SPEED: f32 = 50.0;

/// A critically damped spring with a speed cap and a time cap (see the
/// module docs), in points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring1D {
    /// Where it is, from its target: the motion depends on this alone, so
    /// a far target costs it no precision.
    d: f32,
    v: f32,
    target: f32,
    /// The time the state is as of (a whole number of [`STEP`]s after the
    /// last time it was at rest).
    at: Instant,
    settled: bool,
}

impl Spring1D {
    /// At rest at `x`, at `now`.
    pub fn new(x: f32, now: Instant) -> Self {
        Spring1D {
            d: 0.0,
            v: 0.0,
            target: x,
            at: now,
            settled: true,
        }
    }

    /// Head for `target` from `now` on, from where it is and as fast as it
    /// is going: no velocity jump. A target farther than [`reach`] is
    /// jumped toward first, to that distance short of it.
    pub fn to(&mut self, target: f32, now: Instant) {
        self.advance(now);
        if target == self.target {
            return;
        }
        self.d = self.target + self.d - target;
        self.target = target;
        self.settled = false;
        self.within_reach();
    }

    /// It is really at `x` (its state was a guess): carry on from there, as
    /// fast as it was going. Within [`reach`] of the target, as for
    /// [`Spring1D::to`].
    pub fn place(&mut self, x: f32) {
        self.d = x - self.target;
        self.settled = false;
        self.within_reach();
        self.check_settled();
    }

    /// Bring it up to `now` (in whole [`STEP`]s), and where it is.
    pub fn advance(&mut self, now: Instant) -> f32 {
        let h = STEP.as_secs_f32();
        // A move takes TIME_CAP; a guard against one that somehow doesn't.
        let mut steps = 4 * TIME_CAP.as_millis();
        while !self.settled && self.at + STEP <= now {
            self.step(h);
            self.at += STEP;
            steps -= 1;
            if steps == 0 {
                self.rest();
            }
        }
        if self.settled {
            self.at = self.at.max(now);
        }
        self.position()
    }

    /// Where it is (as last advanced).
    pub fn position(&self) -> f32 {
        self.target + self.d
    }

    /// How fast it is going, in points a second (toward a higher position
    /// when positive).
    #[cfg(test)]
    pub fn velocity(&self) -> f32 {
        self.v
    }

    /// Whether it is at rest on its target.
    pub fn settled(&self) -> bool {
        self.settled
    }

    /// Where it would come to rest, if told to stop as gently as it can:
    /// a target there brings it to a halt on a smooth exponential ease,
    /// with no turn back.
    pub fn coast(&self) -> f32 {
        self.position() + self.v / OMEGA
    }

    /// One step `h` seconds long: the critically damped spring's exact
    /// motion, its speed held to [`MAX_SPEED`] (cruising at it), and never
    /// past the target.
    fn step(&mut self, h: f32) {
        let d = self.d;
        let e = (-OMEGA * h).exp();
        let c = self.v + OMEGA * d;
        let (mut nd, mut nv) = ((d + c * h) * e, (self.v - OMEGA * c * h) * e);
        if nv.abs() > MAX_SPEED {
            nv = MAX_SPEED.copysign(nv);
            nd = d + nv * h;
        }
        if d * nd < 0.0 {
            // Would pass the target (momentum toward it from a retarget):
            // stop on it instead of overshooting.
            nd = 0.0;
            nv = 0.0;
        }
        self.d = nd;
        self.v = nv;
        self.check_settled();
    }

    fn check_settled(&mut self) {
        if self.d.abs() < SETTLE && self.v.abs() < SETTLE_SPEED {
            self.rest();
        }
    }

    fn rest(&mut self) {
        self.d = 0.0;
        self.v = 0.0;
        self.settled = true;
    }

    /// A target farther than [`reach`]: jump toward it, to that distance
    /// short of it.
    fn within_reach(&mut self) {
        let reach = reach();
        if self.d.abs() > reach {
            self.d = reach.copysign(self.d);
        }
    }
}

/// The farthest a move from rest goes within [`TIME_CAP`]: a target
/// farther than this is jumped toward.
pub fn reach() -> f32 {
    static REACH: OnceLock<f32> = OnceLock::new();
    *REACH.get_or_init(|| {
        // Settle time grows with distance: bisect for the cap. Nothing
        // past MAX_SPEED * TIME_CAP can make it.
        let (mut lo, mut hi) = (0.0f32, MAX_SPEED * TIME_CAP.as_secs_f32());
        for _ in 0..24 {
            let mid = (lo + hi) / 2.0;
            if settle_steps(mid).is_some_and(|n| n <= TIME_CAP.as_millis() as u32) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo
    })
}

/// How many [`STEP`]s a move of `distance` from rest takes, with no time
/// cap; `None` past [`TIME_CAP`].
fn settle_steps(distance: f32) -> Option<u32> {
    let t0 = Instant::now();
    let mut s = Spring1D {
        d: distance,
        v: 0.0,
        target: 0.0,
        at: t0,
        settled: false,
    };
    let h = STEP.as_secs_f32();
    let limit = TIME_CAP.as_millis() as u32 + 1;
    (1..=limit).find(|_| {
        s.step(h);
        s.settled
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Run a move from rest `distance` from its target, a frame every
    /// `frame`; how long it took and every position on the way.
    fn run(distance: f32, frame: Duration) -> (Duration, Vec<f32>) {
        let t0 = Instant::now();
        let mut s = Spring1D::new(0.0, t0);
        s.to(distance, t0);
        let mut seen = vec![s.position()];
        let mut t = Duration::ZERO;
        while !s.settled() {
            t += frame;
            seen.push(s.advance(t0 + t));
            assert!(t < Duration::from_secs(2), "it settles");
        }
        (t, seen)
    }

    #[test]
    fn settle_time_grows_with_distance() {
        let times: Vec<Duration> = [10.0, 20.0, 50.0, 100.0, 200.0, 400.0, 800.0, 1600.0, 2400.0]
            .iter()
            .map(|&d| run(d, ms(1)).0)
            .collect();
        assert!(times.windows(2).all(|w| w[0] < w[1]), "{times:?}");
        // Tens of points: about 120 to 180ms.
        for (d, t) in [(20.0, times[1]), (50.0, times[2]), (100.0, times[3])] {
            assert!(ms(110) <= t && t <= ms(185), "{d}: {t:?}");
        }
        // A few viewport heights: noticeably longer.
        assert!(times[7] > ms(400), "{times:?}");
        // Downward the same as up.
        assert_eq!(run(-100.0, ms(1)).0, times[3]);
    }

    #[test]
    fn the_speed_cap_holds_and_a_long_trip_cruises() {
        let (_, seen) = run(2000.0, ms(1));
        let speeds: Vec<f32> = seen.windows(2).map(|w| (w[1] - w[0]) * 1000.0).collect();
        assert!(speeds.iter().all(|&v| v <= MAX_SPEED + 0.5), "{speeds:?}");
        // At the cap for a good part of the way.
        let cruising = speeds.iter().filter(|&&v| v > MAX_SPEED - 1.0).count();
        assert!(cruising > 150, "{cruising}");
    }

    #[test]
    fn the_time_cap_holds_with_a_jump_in_the_direction_of_travel() {
        let reach = reach();
        assert!(2000.0 < reach && reach < MAX_SPEED * TIME_CAP.as_secs_f32(), "{reach}");
        assert!(run(reach, ms(1)).0 <= TIME_CAP);
        for d in [5_000.0, 100_000.0, -40_000.0f32] {
            let (t, seen) = run(d, ms(16));
            assert!(t <= TIME_CAP + ms(16), "{d}: {t:?}");
            // It jumped to `reach` short of the target, from its side.
            assert!((seen[0] - (d - reach.copysign(d))).abs() < 1e-2, "{d}: {}", seen[0]);
        }
        // Going the other way at full speed, a retarget still makes it.
        let t0 = Instant::now();
        let mut s = Spring1D::new(0.0, t0);
        s.to(-10_000.0, t0);
        s.advance(t0 + ms(300));
        assert!(s.velocity() < -MAX_SPEED + 1.0);
        s.to(20_000.0, t0 + ms(300));
        let mut t = ms(300);
        while !s.settled() {
            t += ms(1);
            s.advance(t0 + t);
        }
        assert!(t - ms(300) <= TIME_CAP + ms(5), "{t:?}");
        assert_eq!(s.position(), 20_000.0);
    }

    #[test]
    fn it_never_overshoots() {
        for d in [3.0, 40.0, 300.0, 2000.0, 9000.0, -700.0] {
            let (_, seen) = run(d, ms(1));
            let toward = |y: f32| if d > 0.0 { y } else { -y };
            assert!(seen.iter().all(|&y| toward(y) <= toward(d) + 1e-3), "{d}: {seen:?}");
            assert!(seen.windows(2).all(|w| toward(w[1]) >= toward(w[0]) - 1e-3), "{d}: steadily on");
            assert_eq!(*seen.last().unwrap(), d, "lands exactly");
        }
        // Momentum toward a near target from a retarget: it stops on it.
        let t0 = Instant::now();
        let mut s = Spring1D::new(0.0, t0);
        s.to(3000.0, t0);
        s.advance(t0 + ms(200));
        let at = s.position();
        s.to(at + 15.0, t0 + ms(200));
        for k in 1..200 {
            assert!(s.advance(t0 + ms(200 + k)) <= at + 15.0);
        }
        assert!(s.settled());
    }

    #[test]
    fn it_is_frame_rate_independent() {
        let t0 = Instant::now();
        let start = |s: &mut Spring1D| s.to(1500.0, t0);
        let mut one = Spring1D::new(0.0, t0);
        start(&mut one);
        one.advance(t0 + ms(333));
        for frame in [ms(4), ms(7), ms(16), ms(33)] {
            let mut many = Spring1D::new(0.0, t0);
            start(&mut many);
            let mut t = Duration::ZERO;
            while t + frame <= ms(333) {
                t += frame;
                many.advance(t0 + t);
            }
            many.advance(t0 + ms(333));
            assert_eq!((many.position(), many.velocity()), (one.position(), one.velocity()), "{frame:?}");
        }
        // Sub-step frames too: time carries over.
        let mut tiny = Spring1D::new(0.0, t0);
        start(&mut tiny);
        for k in 1..=666 {
            tiny.advance(t0 + Duration::from_micros(500 * k));
        }
        assert_eq!(tiny.position(), one.position());
    }

    #[test]
    fn a_retarget_keeps_its_momentum() {
        let t0 = Instant::now();
        let mut s = Spring1D::new(0.0, t0);
        s.to(2000.0, t0);
        let x = s.advance(t0 + ms(150));
        let v = s.velocity();
        assert!(v > 1000.0, "{v}");
        // A farther target: on from where it is, as fast as it was going.
        s.to(2600.0, t0 + ms(150));
        assert_eq!((s.position(), s.velocity()), (x, v));
        let next = s.advance(t0 + ms(151));
        assert!((next - x - v / 1000.0).abs() < 2.0, "no velocity jump: {next} {x} {v}");
        // A target behind it: it slows and turns, with no jump in speed.
        let mut back = s;
        back.to(x - 400.0, t0 + ms(151));
        let mut last = (back.position(), back.velocity());
        for k in 2..40 {
            let p = back.advance(t0 + ms(150 + k));
            let dv = (back.velocity() - last.1).abs();
            assert!(dv < 0.25 * MAX_SPEED, "a smooth turn: {dv}");
            assert!((p - last.0).abs() <= MAX_SPEED / 1000.0 + 0.5);
            last = (p, back.velocity());
        }
        // Retargeting to where it already is going changes nothing.
        let before = s;
        s.to(2600.0, t0 + ms(151));
        assert_eq!(s, before);
    }

    #[test]
    fn a_target_at_its_coast_point_brings_it_to_a_halt_without_turning_back() {
        let t0 = Instant::now();
        let mut s = Spring1D::new(0.0, t0);
        s.to(1000.0, t0);
        s.advance(t0 + ms(60));
        let (x, v) = (s.position(), s.velocity());
        let stop = s.coast();
        assert!(stop > x);
        s.to(stop, t0 + ms(60));
        let mut last = x;
        let mut t = ms(60);
        while !s.settled() {
            t += ms(1);
            let p = s.advance(t0 + t);
            assert!(p >= last - 1e-3 && p <= stop + 1e-3, "{p} after {last}");
            last = p;
        }
        assert!(v > 0.0 && t < ms(300), "{t:?}");
    }

    #[test]
    fn it_can_be_told_where_it_really_is() {
        let t0 = Instant::now();
        let mut s = Spring1D::new(600.0, t0);
        s.to(0.0, t0);
        s.advance(t0 + ms(50));
        let v = s.velocity();
        s.place(s.position() + 120.0);
        assert_eq!(s.velocity(), v, "as fast as it was going");
        let mut t = ms(50);
        while !s.settled() {
            t += ms(16);
            s.advance(t0 + t);
        }
        assert!(t < TIME_CAP, "{t:?}");
        assert_eq!(s.position(), 0.0);
        // Told it is far past its reach: it jumps within it.
        s.to(10.0, t0 + t);
        s.place(50_000.0);
        assert!((s.position() - (10.0 + reach())).abs() < 1e-2);
    }
}
