//! ⌘` and Window ▸ Previous Place: the app's most-recently-used list of
//! places, as plain data (no gpui; `crate::app`'s `places` glue drives it).
//!
//! A place is a window showing a machine: window A on This Mac, window A on
//! devbox and window B on This Mac are three places. The list is newest
//! first. ⌘` walks back through it like ⌘Tab: each tap goes to the next
//! place at once, ⇧⌘` steps the other way, and releasing ⌘ commits, the
//! place landed on becoming the newest. So a single ⌘` flips between the
//! last two places.
//!
//! A walk is a snapshot taken at its first tap: the place the user is on,
//! then every other place still live (its window open, its machine
//! reachable), newest first. Places the walk only passes through aren't
//! visited: a window the walk moved to another machine on the way is put
//! back where it was when the walk ends somewhere else ([`Landed::restore`]).
//!
//! A double tap (the second tap within [`DOUBLE_TAP`] of the first, ⌘ held)
//! goes back to where the walk started and asks for the machine switcher's
//! menu there ([`Step::Menu`]). The first tap still switches at once, so a
//! single ⌘` has no added delay; only a walk that may open the menu (the
//! switcher shows) reads the second tap that way.

use std::time::{Duration, Instant};

use shelbi_app::launch::machines::MachineId;

/// Two taps of ` this close together, ⌘ held, are a double tap.
pub const DOUBLE_TAP: Duration = Duration::from_millis(300);

/// How many places the list keeps (a stale one falls off the end).
const KEEP: usize = 64;

/// A window showing a machine. `W` is the window's id (gpui's `WindowId`
/// in the app, a number in the tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place<W> {
    pub window: W,
    pub machine: MachineId,
}

impl<W> Place<W> {
    pub fn new(window: W, machine: MachineId) -> Self {
        Self { window, machine }
    }
}

/// What one tap asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step<W> {
    /// Nothing to go to: one live place only.
    Stay,
    /// Go to this place: bring its window forward, on its machine.
    Go(Place<W>),
    /// A double tap: the walk is over. Go back to where it started
    /// ([`Landed::place`]), putting back every window it moved on the way,
    /// and open the machine switcher's menu there.
    Menu(Landed<W>),
}

/// Where a walk ended, and the windows to put back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Landed<W> {
    pub place: Place<W>,
    /// Windows the walk moved to another machine on the way, other than the
    /// one landed on, each with the machine it was on when the walk began.
    pub restore: Vec<Place<W>>,
}

#[derive(Debug, Clone)]
struct Walk<W> {
    /// The places the walk goes through: where it started first.
    ring: Vec<Place<W>>,
    /// The place it's on now (an index into `ring`).
    at: usize,
    taps: u32,
    first_tap: Instant,
    /// Whether a second quick tap opens the switcher's menu.
    menu: bool,
    /// Each window the walk moved to another machine, with the machine it
    /// was on before ([`Places::note_origin`]).
    origins: Vec<Place<W>>,
}

/// The most-recently-used places and the walk in progress, if any.
#[derive(Debug, Clone)]
pub struct Places<W> {
    recent: Vec<Place<W>>,
    walk: Option<Walk<W>>,
}

impl<W> Default for Places<W> {
    fn default() -> Self {
        Self { recent: Vec::new(), walk: None }
    }
}

impl<W: Clone + PartialEq> Places<W> {
    /// The places, newest first.
    pub fn recent(&self) -> &[Place<W>] {
        &self.recent
    }

    /// Whether a walk is in progress (⌘ still held after a tap).
    pub fn walking(&self) -> bool {
        self.walk.is_some()
    }

    /// The user is on `place` (a window came forward, or the front window
    /// changed machine): it becomes the newest. A walk's own moves aren't
    /// visits; it commits its landing place itself ([`Self::commit`]).
    pub fn visit(&mut self, place: Place<W>) {
        if self.walk.is_some() {
            return;
        }
        self.recent.retain(|p| *p != place);
        self.recent.insert(0, place);
        self.recent.truncate(KEEP);
    }

    /// Window `window` closed: its places go, from a walk too.
    pub fn forget_window(&mut self, window: &W) {
        self.recent.retain(|p| p.window != *window);
        if let Some(walk) = &mut self.walk {
            walk.origins.retain(|p| p.window != *window);
            let at = walk.ring[walk.at].clone();
            walk.ring.retain(|p| p.window != *window);
            if walk.ring.is_empty() {
                self.walk = None;
                return;
            }
            walk.at = walk.ring.iter().position(|p| *p == at).unwrap_or(0);
        }
    }

    /// A tap of ⌘` (`backward`: ⇧⌘`) at `now`, the user on `current`.
    /// `live` says whether a place can be gone to (its window open, its
    /// machine reachable); `current` always can. `menu`: whether a double
    /// tap opens the switcher's menu (it shows), read at a walk's first tap.
    pub fn tap(
        &mut self,
        current: Place<W>,
        backward: bool,
        now: Instant,
        menu: bool,
        live: impl Fn(&Place<W>) -> bool,
    ) -> Step<W> {
        if let Some(walk) = &mut self.walk {
            if walk.menu && walk.taps == 1 && now.saturating_duration_since(walk.first_tap) <= DOUBLE_TAP {
                let landed = Self::land(walk, 0);
                self.walk = None;
                return Step::Menu(landed);
            }
            walk.taps += 1;
            walk.at = Self::next(walk.at, walk.ring.len(), backward);
            return Step::Go(walk.ring[walk.at].clone());
        }
        let mut ring = vec![current.clone()];
        for place in &self.recent {
            if !ring.contains(place) && live(place) {
                ring.push(place.clone());
            }
        }
        if ring.len() < 2 {
            return Step::Stay;
        }
        let at = Self::next(0, ring.len(), backward);
        let to = ring[at].clone();
        self.walk = Some(Walk { ring, at, taps: 1, first_tap: now, menu, origins: Vec::new() });
        Step::Go(to)
    }

    /// The walk is about to move `origin.window` off `origin.machine` (the
    /// machine it is on now): remember it, to put the window back if the
    /// walk ends elsewhere. Only the first move of each window counts.
    pub fn note_origin(&mut self, origin: Place<W>) {
        if let Some(walk) = &mut self.walk {
            if !walk.origins.iter().any(|p| p.window == origin.window) {
                walk.origins.push(origin);
            }
        }
    }

    /// ⌘ released: the walk ends where it is, and that place becomes the
    /// newest. `None` with no walk.
    pub fn commit(&mut self) -> Option<Landed<W>> {
        let walk = self.walk.take()?;
        let landed = Self::land(&walk, walk.at);
        self.visit(landed.place.clone());
        Some(landed)
    }

    fn land(walk: &Walk<W>, at: usize) -> Landed<W> {
        let place = walk.ring[at].clone();
        let restore = walk.origins.iter().filter(|p| p.window != place.window).cloned().collect();
        Landed { place, restore }
    }

    fn next(at: usize, len: usize, backward: bool) -> usize {
        if backward {
            (at + len - 1) % len
        } else {
            (at + 1) % len
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(w: u32) -> Place<u32> {
        Place::new(w, MachineId::Local)
    }

    fn on(w: u32, host: &str) -> Place<u32> {
        Place::new(w, MachineId::Host(host.into()))
    }

    fn t0() -> Instant {
        Instant::now()
    }

    fn later(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    /// `visit` each place in order: the last is the newest.
    fn visited(places: &[Place<u32>]) -> Places<u32> {
        let mut p = Places::default();
        for place in places {
            p.visit(place.clone());
        }
        p
    }

    fn all(_: &Place<u32>) -> bool {
        true
    }

    #[test]
    fn visits_keep_the_newest_first_without_repeats() {
        let p = visited(&[local(1), local(2), on(1, "devbox"), local(2)]);
        assert_eq!(p.recent(), [local(2), on(1, "devbox"), local(1)]);
    }

    #[test]
    fn a_single_tap_and_release_flips_between_the_last_two_places() {
        let start = t0();
        let mut p = visited(&[local(1), on(1, "devbox")]);
        // On devbox in window 1: back to This Mac.
        assert_eq!(p.tap(on(1, "devbox"), false, start, true, all), Step::Go(local(1)));
        assert!(p.walking());
        let landed = p.commit().unwrap();
        assert_eq!(landed.place, local(1));
        assert!(landed.restore.is_empty());
        assert!(!p.walking());
        assert_eq!(p.recent(), [local(1), on(1, "devbox")]);
        // And again: back to devbox.
        assert_eq!(p.tap(local(1), false, later(start, 2000), true, all), Step::Go(on(1, "devbox")));
        assert_eq!(p.commit().unwrap().place, on(1, "devbox"));
        assert_eq!(p.recent(), [on(1, "devbox"), local(1)]);
    }

    #[test]
    fn holding_and_tapping_walks_further_back_and_shift_walks_forward() {
        let start = t0();
        // Newest first: B@devbox, A@devbox, B@mac, A@mac.
        let mut p = visited(&[local(1), local(2), on(1, "devbox"), on(2, "devbox")]);
        let here = on(2, "devbox");
        assert_eq!(p.tap(here.clone(), false, start, true, all), Step::Go(on(1, "devbox")));
        // Slower than a double tap: the walk goes on.
        assert_eq!(p.tap(here.clone(), false, later(start, 400), true, all), Step::Go(local(2)));
        assert_eq!(p.tap(here.clone(), false, later(start, 800), true, all), Step::Go(local(1)));
        // ⇧⌘` steps back the other way.
        assert_eq!(p.tap(here.clone(), true, later(start, 1200), true, all), Step::Go(local(2)));
        // Nothing moved until ⌘ comes up.
        assert_eq!(p.recent()[0], on(2, "devbox"));
        assert_eq!(p.commit().unwrap().place, local(2));
        assert_eq!(p.recent(), [local(2), on(2, "devbox"), on(1, "devbox"), local(1)]);
    }

    #[test]
    fn the_walk_wraps_and_a_first_shift_tap_goes_to_the_oldest() {
        let start = t0();
        let mut p = visited(&[local(1), local(2), local(3)]);
        assert_eq!(p.tap(local(3), true, start, false, all), Step::Go(local(1)));
        assert_eq!(p.commit().unwrap().place, local(1));
        let mut p = visited(&[local(1), local(2)]);
        assert_eq!(p.tap(local(2), false, start, false, all), Step::Go(local(1)));
        assert_eq!(p.tap(local(2), false, later(start, 500), false, all), Step::Go(local(2)), "round to the start");
        assert_eq!(p.commit().unwrap().place, local(2));
        assert_eq!(p.recent(), [local(2), local(1)]);
    }

    #[test]
    fn places_that_are_gone_or_unreachable_are_skipped() {
        let start = t0();
        let mut p = visited(&[local(1), on(1, "devbox"), local(2), on(2, "mac2")]);
        // mac2 is red, devbox is fine.
        let live = |place: &Place<u32>| place.machine != MachineId::Host("mac2".into());
        // On window 2, at This Mac.
        assert_eq!(p.tap(local(2), false, start, false, live), Step::Go(on(1, "devbox")));
        assert_eq!(p.tap(local(2), false, later(start, 400), false, live), Step::Go(local(1)));
        p.commit();
        // A closed window drops out.
        p.forget_window(&1);
        assert!(p.recent().iter().all(|place| place.window != 1));
        assert_eq!(p.tap(local(2), false, later(start, 2000), false, live), Step::Stay, "only the current place is left");
        assert!(!p.walking());
    }

    #[test]
    fn one_place_does_nothing_and_the_current_place_always_counts() {
        let mut p: Places<u32> = Places::default();
        assert_eq!(p.tap(local(1), false, t0(), true, all), Step::Stay);
        // The current place counts even when it isn't live (a red machine
        // the window is on), and even if never visited.
        let mut p = visited(&[local(1)]);
        let live = |place: &Place<u32>| place.machine.is_local();
        assert_eq!(p.tap(on(1, "devbox"), false, t0(), true, live), Step::Go(local(1)));
    }

    #[test]
    fn a_double_tap_goes_back_to_the_start_and_asks_for_the_menu() {
        let start = t0();
        let mut p = visited(&[local(2), local(1), on(1, "devbox")]);
        assert_eq!(p.tap(on(1, "devbox"), false, start, true, all), Step::Go(local(1)));
        // The first step moved window 1 off devbox.
        p.note_origin(on(1, "devbox"));
        let Step::Menu(landed) = p.tap(local(1), false, later(start, 250), true, all) else {
            panic!("a double tap");
        };
        assert_eq!(landed.place, on(1, "devbox"), "where the walk began");
        assert!(landed.restore.is_empty(), "window 1 is the one landed on");
        assert!(!p.walking());
        // Nothing moved in the list.
        assert_eq!(p.recent(), [on(1, "devbox"), local(1), local(2)]);
        assert_eq!(p.commit(), None, "the walk is over: ⌘ coming up does nothing");
    }

    #[test]
    fn without_the_switcher_a_quick_second_tap_just_walks() {
        let start = t0();
        let mut p = visited(&[local(1), local(2), local(3)]);
        assert_eq!(p.tap(local(3), false, start, false, all), Step::Go(local(2)));
        assert_eq!(p.tap(local(3), false, later(start, 100), false, all), Step::Go(local(1)));
        assert_eq!(p.commit().unwrap().place, local(1));
    }

    #[test]
    fn only_the_second_tap_can_be_a_double_tap() {
        let start = t0();
        let mut p = visited(&[local(1), local(2), local(3), local(4)]);
        assert_eq!(p.tap(local(4), false, start, true, all), Step::Go(local(3)));
        assert_eq!(p.tap(local(4), false, later(start, 400), true, all), Step::Go(local(2)));
        // Quick after the second, but it's the third tap.
        assert_eq!(p.tap(local(4), false, later(start, 450), true, all), Step::Go(local(1)));
    }

    #[test]
    fn windows_moved_on_the_way_are_put_back_when_the_walk_lands_elsewhere() {
        let start = t0();
        // Newest first: 2@mac, 1@mac, 1@devbox, 2@devbox.
        let mut p = visited(&[on(2, "devbox"), on(1, "devbox"), local(1), local(2)]);
        assert_eq!(p.tap(local(2), false, start, true, all), Step::Go(local(1)));
        assert_eq!(p.tap(local(2), false, later(start, 400), true, all), Step::Go(on(1, "devbox")));
        p.note_origin(local(1));
        assert_eq!(p.tap(local(2), false, later(start, 800), true, all), Step::Go(on(2, "devbox")));
        p.note_origin(local(2));
        // A second note for a window keeps its first machine.
        p.note_origin(on(2, "devbox"));
        let landed = p.commit().unwrap();
        assert_eq!(landed.place, on(2, "devbox"));
        assert_eq!(landed.restore, [local(1)], "window 1 back on This Mac; 2 stays where it landed");
    }

    #[test]
    fn visits_during_a_walk_are_the_walks_own_and_are_ignored() {
        let start = t0();
        let mut p = visited(&[local(1), local(2)]);
        p.tap(local(2), false, start, false, all);
        // Window 1 came forward because the walk raised it.
        p.visit(local(1));
        assert_eq!(p.recent(), [local(2), local(1)]);
        p.commit();
        assert_eq!(p.recent(), [local(1), local(2)]);
    }

    #[test]
    fn a_window_closing_mid_walk_leaves_the_walk_on_a_place_that_is() {
        let start = t0();
        let mut p = visited(&[local(1), local(2), local(3)]);
        assert_eq!(p.tap(local(3), false, start, false, all), Step::Go(local(2)));
        p.forget_window(&2);
        assert_eq!(p.tap(local(3), false, later(start, 500), false, all), Step::Go(local(1)));
        assert_eq!(p.commit().unwrap().place, local(1));
    }
}
