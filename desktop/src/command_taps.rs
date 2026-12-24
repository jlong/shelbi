//! A double tap of ⌘ on its own, as plain data (no gpui; `crate::app`'s
//! `command_taps` glue feeds it, one per window). macOS only: elsewhere
//! nothing feeds it.
//!
//! A tap is ⌘ pressed and let go with nothing else in between. Two of them
//! close together are the double tap, which counts as ⌘ comes up the second
//! time: until then it could still be the start of ⌘C. Anything else the
//! user does while ⌘ is down or between the taps ([`CommandTaps::cancel`])
//! ends it, and what is left of a hold that was cancelled counts for nothing.
//!
//! gpui reports modifiers as a window sees them, and only when they differ
//! from the last ones that window saw. So a window can miss half of a tap:
//!
//! - ⌘Tab away: the press is seen, the release goes to another app. Back in
//!   the window, the next press looks like no change and isn't reported.
//! - ⌘` to another window: that window comes forward with ⌘ held, which it
//!   never saw pressed, so letting go isn't reported.
//!
//! [`CommandTaps::arrived`] is told what is really held as the window comes
//! forward, and works out which of the two to expect.

use std::time::{Duration, Instant};

/// The longest ⌘ can be down and still be a tap. A quick press of one key
/// lasts 60 to 150 ms; a hold that is about to become a shortcut, or that
/// shows the tabs' ⌘1 to ⌘9 badges, lasts longer.
pub const MAX_TAP: Duration = Duration::from_millis(250);

/// The longest gap between the taps, from letting go to pressing again. The
/// same 300 ms as `places::DOUBLE_TAP`, but that runs from press to press
/// and this only while the key is up, so a relaxed double tap fits. It is
/// under macOS's own double-click time (500 ms): a modifier is tapped
/// absent-mindedly far more often than a button is clicked.
pub const MAX_GAP: Duration = Duration::from_millis(300);

/// The modifiers held, as far as a tap of ⌘ cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    Nothing,
    /// ⌘ and nothing else (either ⌘ key, or both).
    Command,
    /// Any other modifier, with ⌘ or without.
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    /// ⌘ is down alone since `at`; `second`: a tap came just before.
    Down { at: Instant, second: bool },
    /// One tap, ended at `at`.
    Tapped { at: Instant },
    /// Something else happened during this hold: it's no tap, and nothing
    /// counts until every modifier is up.
    Spoiled,
    /// The window came forward at `at` with nothing held, but the last it
    /// saw was ⌘ down: the next press won't be reported, only its release.
    PressUnseen { at: Instant },
    /// The window came forward with ⌘ held: its release may not be
    /// reported, so ⌘ alone next is a new press.
    ReleaseUnseen,
}

/// Follows ⌘ in one window and says when it was double-tapped.
#[derive(Debug, Clone)]
pub struct CommandTaps {
    state: State,
    /// The modifiers this window last heard of.
    seen: Held,
    /// Caps Lock, once heard of: it comes with the modifiers, and turning it
    /// on or off is another key pressed.
    caps: Option<bool>,
}

impl Default for CommandTaps {
    fn default() -> Self {
        Self { state: State::Idle, seen: Held::Nothing, caps: None }
    }
}

impl CommandTaps {
    /// The modifiers changed to `held` at `now`. `true` when that was ⌘
    /// coming up from the second of two taps.
    pub fn modifiers(&mut self, held: Held, caps: bool, now: Instant) -> bool {
        self.seen = held;
        if self.caps.replace(caps).is_some_and(|was| was != caps) {
            self.state = if held == Held::Nothing { State::Idle } else { State::Spoiled };
            return false;
        }
        let (next, double) = match (held, self.state) {
            (Held::Other, _) => (State::Spoiled, false),
            (Held::Command, State::Tapped { at }) => {
                let second = now.saturating_duration_since(at) <= MAX_GAP;
                (State::Down { at: now, second }, false)
            }
            // Still the same hold.
            (Held::Command, State::Down { .. } | State::Spoiled) => (State::Spoiled, false),
            (Held::Command, State::Idle | State::PressUnseen { .. } | State::ReleaseUnseen) => {
                (State::Down { at: now, second: false }, false)
            }
            (Held::Nothing, State::Down { at, second }) if now.saturating_duration_since(at) <= MAX_TAP => {
                if second {
                    (State::Idle, true)
                } else {
                    (State::Tapped { at: now }, false)
                }
            }
            // A first tap whose press went unreported. How long it was held
            // isn't known; the second tap is still timed. Right after the
            // window came forward it is more likely the ⌘ of the ⌘Tab that
            // brought it, its release arriving late.
            (Held::Nothing, State::PressUnseen { at }) if now.saturating_duration_since(at) > MAX_GAP => {
                (State::Tapped { at: now }, false)
            }
            (Held::Nothing, _) => (State::Idle, false),
        };
        self.state = next;
        double
    }

    /// ⌘ came up at `now`, pressed alone, in a window where nothing has the
    /// focus: gpui says only that much there, so how long it was held isn't
    /// known. The second must still come as soon as two taps would. `true`
    /// when it's the second.
    pub fn lone_release(&mut self, now: Instant) -> bool {
        let double =
            matches!(self.state, State::Tapped { at } if now.saturating_duration_since(at) <= MAX_GAP + MAX_TAP);
        self.state = if double { State::Idle } else { State::Tapped { at: now } };
        self.seen = Held::Nothing;
        double
    }

    /// The user did something else: another key, a click, a drag or a
    /// scroll, with ⌘ held (`command`) or not.
    pub fn cancel(&mut self, command: bool) {
        self.state = match self.state {
            State::Down { .. } => State::Spoiled,
            State::Tapped { .. } => State::Idle,
            // The press that wasn't reported has happened: this is ⌘C.
            State::PressUnseen { .. } if command => State::Spoiled,
            State::ReleaseUnseen if !command => State::Idle,
            state => state,
        };
    }

    /// The window lost the keyboard.
    pub fn left(&mut self) {
        self.state = State::Idle;
    }

    /// The window has the keyboard again at `now`, with `held` really down.
    pub fn arrived(&mut self, held: Held, caps: bool, now: Instant) {
        self.caps = Some(caps);
        self.state = match (held, self.seen) {
            (Held::Nothing, Held::Command) => State::PressUnseen { at: now },
            (Held::Nothing, _) => State::Idle,
            // Its release differs from what the window saw: it will come.
            (Held::Command, Held::Command) => State::Spoiled,
            (Held::Command, _) => State::ReleaseUnseen,
            (Held::Other, _) => State::Spoiled,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The state machine with a clock the test moves.
    struct Rig {
        taps: CommandTaps,
        now: Instant,
    }

    impl Rig {
        fn new() -> Self {
            Self { taps: CommandTaps::default(), now: Instant::now() }
        }

        fn pass(&mut self, ms: u64) {
            self.now += Duration::from_millis(ms);
        }

        fn held(&mut self, held: Held) -> bool {
            self.taps.modifiers(held, false, self.now)
        }

        /// ⌘ down for `ms`, then up.
        fn tap(&mut self, ms: u64) -> bool {
            assert!(!self.held(Held::Command), "never as ⌘ goes down");
            self.pass(ms);
            self.held(Held::Nothing)
        }

        /// A tap, a usual gap, and a second tap.
        fn double(&mut self) -> bool {
            assert!(!self.tap(80), "one tap is not two");
            self.pass(120);
            self.tap(80)
        }

        fn arrive(&mut self, held: Held) {
            self.taps.arrived(held, false, self.now);
        }
    }

    #[test]
    fn two_taps_count_as_the_second_comes_up() {
        let mut r = Rig::new();
        assert!(r.double());
        // The next two count again, however soon.
        assert!(r.double());
    }

    #[test]
    fn three_taps_are_one_double_tap() {
        let mut r = Rig::new();
        assert!(r.double());
        r.pass(100);
        assert!(!r.tap(80));
    }

    #[test]
    fn the_limits_are_included() {
        let (tap, gap) = (MAX_TAP.as_millis() as u64, MAX_GAP.as_millis() as u64);
        let mut r = Rig::new();
        r.tap(tap);
        r.pass(gap);
        assert!(r.tap(tap));
    }

    #[test]
    fn a_long_hold_is_no_tap_first_or_second() {
        let long = MAX_TAP.as_millis() as u64 + 1;
        let mut r = Rig::new();
        r.tap(long);
        r.pass(100);
        assert!(!r.tap(80), "a hold, then a tap");
        r.pass(100);
        assert!(!r.tap(long), "a tap, then a hold");
        r.pass(100);
        assert!(!r.tap(80), "the hold left nothing behind");
    }

    #[test]
    fn a_slow_gap_starts_over() {
        let mut r = Rig::new();
        r.tap(80);
        r.pass(MAX_GAP.as_millis() as u64 + 1);
        assert!(!r.tap(80));
        // The late tap is a first one.
        r.pass(100);
        assert!(r.tap(80));
    }

    #[test]
    fn anything_else_during_a_tap_or_between_two_cancels() {
        // During the first.
        let mut r = Rig::new();
        r.held(Held::Command);
        r.taps.cancel(true);
        assert!(!r.held(Held::Nothing));
        r.pass(100);
        assert!(!r.tap(80));
        // Between them.
        let mut r = Rig::new();
        r.tap(80);
        r.taps.cancel(false);
        r.pass(100);
        assert!(!r.tap(80));
        // During the second.
        let mut r = Rig::new();
        r.tap(80);
        r.pass(100);
        r.held(Held::Command);
        r.taps.cancel(true);
        assert!(!r.held(Held::Nothing));
        // And a clean double tap still works after each.
        r.pass(100);
        assert!(r.double());
    }

    #[test]
    fn another_modifier_cancels_until_all_are_up() {
        // ⌘ then ⇧, and ⌘ alone again as ⇧ comes up first.
        let mut r = Rig::new();
        r.tap(80);
        r.pass(100);
        r.held(Held::Command);
        r.held(Held::Other);
        r.held(Held::Command);
        assert!(!r.held(Held::Nothing));
        // ⇧ between the taps.
        let mut r = Rig::new();
        r.tap(80);
        r.held(Held::Other);
        r.held(Held::Nothing);
        r.pass(100);
        assert!(!r.tap(80));
        // ⇧ first, then ⌘ with it.
        let mut r = Rig::new();
        for _ in 0..2 {
            r.held(Held::Other);
            r.held(Held::Command);
            assert!(!r.held(Held::Nothing));
            r.pass(50);
        }
    }

    #[test]
    fn caps_lock_is_another_key() {
        let mut r = Rig::new();
        r.tap(80);
        r.pass(50);
        assert!(!r.taps.modifiers(Held::Nothing, true, r.now));
        r.taps.modifiers(Held::Command, true, r.now);
        r.pass(80);
        assert!(!r.taps.modifiers(Held::Nothing, true, r.now));
        // Turned on with ⌘ down.
        let mut r = Rig::new();
        r.tap(80);
        r.pass(50);
        r.held(Held::Command);
        r.taps.modifiers(Held::Command, true, r.now);
        assert!(!r.taps.modifiers(Held::Nothing, true, r.now));
    }

    #[test]
    fn lone_releases_count_when_they_are_all_there_is() {
        let mut r = Rig::new();
        assert!(!r.taps.lone_release(r.now));
        r.pass(200);
        assert!(r.taps.lone_release(r.now));
        // Too far apart, or with a key between them.
        assert!(!r.taps.lone_release(r.now));
        r.pass(600);
        assert!(!r.taps.lone_release(r.now));
        r.taps.cancel(true);
        r.pass(200);
        assert!(!r.taps.lone_release(r.now));
    }

    #[test]
    fn losing_the_keyboard_forgets_the_first_tap() {
        let mut r = Rig::new();
        r.tap(80);
        r.taps.left();
        r.arrive(Held::Nothing);
        r.pass(100);
        assert!(!r.tap(80));
    }

    #[test]
    fn after_a_command_tab_away_the_unreported_press_still_counts() {
        let mut r = Rig::new();
        // ⌘ down, Tab: the release goes elsewhere.
        r.held(Held::Command);
        r.taps.left();
        r.pass(5000);
        r.arrive(Held::Nothing);
        r.pass(2000);
        // The first press isn't reported, its release is.
        assert!(!r.held(Held::Nothing));
        r.pass(100);
        assert!(r.tap(80));
    }

    #[test]
    fn an_unreported_press_that_became_a_shortcut_is_no_tap() {
        let mut r = Rig::new();
        r.held(Held::Command);
        r.taps.left();
        r.arrive(Held::Nothing);
        r.pass(2000);
        // Typing first changes nothing: the press is still to come.
        r.taps.cancel(false);
        // ⌘C.
        r.taps.cancel(true);
        assert!(!r.held(Held::Nothing));
        r.pass(100);
        assert!(!r.tap(80));
    }

    #[test]
    fn the_release_that_brought_the_window_forward_is_no_tap() {
        let mut r = Rig::new();
        r.held(Held::Command);
        r.taps.left();
        r.pass(5000);
        // ⌘Tab back: ⌘ is up by the time the window is told, and the
        // release is reported just after.
        r.arrive(Held::Nothing);
        r.pass(10);
        assert!(!r.held(Held::Nothing));
        r.pass(100);
        assert!(!r.tap(80));
        r.pass(100);
        assert!(r.tap(80));
    }

    #[test]
    fn a_window_reached_with_command_held_starts_clean() {
        // Its release is reported: no tap.
        let mut r = Rig::new();
        r.arrive(Held::Command);
        assert!(!r.held(Held::Nothing));
        r.pass(100);
        assert!(!r.tap(80));
        // It isn't: the next press is a first one, even after another `.
        let mut r = Rig::new();
        r.arrive(Held::Command);
        r.taps.cancel(true);
        r.pass(1000);
        assert!(r.double());
        // ⇧⌘`: ⇧ up first, then ⌘.
        let mut r = Rig::new();
        r.arrive(Held::Other);
        r.held(Held::Command);
        assert!(!r.held(Held::Nothing));
        r.pass(100);
        assert!(!r.tap(80));
    }

    #[test]
    fn back_in_a_window_that_saw_the_press_its_release_is_no_tap() {
        // ⌘` away and back again, ⌘ held throughout.
        let mut r = Rig::new();
        r.held(Held::Command);
        r.taps.cancel(true);
        r.taps.left();
        r.arrive(Held::Command);
        assert!(!r.held(Held::Nothing));
        r.pass(100);
        assert!(!r.tap(80));
    }
}
