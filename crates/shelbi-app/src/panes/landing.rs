//! Where a pane dragged by its header would go if it were let go of now.
//!
//! ```text
//! ┌──────────────────────┐
//! │ ╲        up        ╱ │  Within a quarter of an edge, the dragged pane
//! │   ┌──────────────┐   │  goes on that side and takes half; in a corner,
//! │ l │     swap     │ r │  the nearer edge. In the middle the two trade
//! │   └──────────────┘   │  places.
//! │ ╱       down       ╲ │
//! └──────────────────────┘
//! ```
//!
//! [`Layout::landing`] only offers what [`Layout::land`] would do: not the
//! pane's own place, and not one that leaves a pane too small.

use super::layout::{Direction, Layout, Place};
use super::solve::{Metrics, Rect, Unit};
use super::PaneId;

/// How far into a pane its edges reach, as a share of its length.
const EDGE: f64 = 0.25;

/// A place for a dragged pane.
#[derive(Debug, Clone, PartialEq)]
pub struct Landing<U> {
    /// The pane under the pointer.
    pub onto: PaneId,
    /// Where on it the dragged one goes.
    pub place: Place,
    /// What to light: the half of it that would be taken, or all of it for a
    /// swap.
    pub rect: Rect<U>,
}

impl Layout {
    /// Where pane `id`, dragged to the point (`x`, `y`) of `area`, would go.
    /// `None` over its own place, outside the panes, where there is no room,
    /// and in a layout that shows one pane.
    pub fn landing<U: Unit>(&self, id: &PaneId, x: U, y: U, area: Rect<U>, metrics: &Metrics<U>) -> Option<Landing<U>> {
        if !area.contains(x, y) {
            return None;
        }
        let solved = self.solve(area, metrics);
        if solved.panes.len() < 2 {
            return None;
        }
        let (x, y) = (x.to_f64(), y.to_f64());
        // Between two panes it is over the nearer one, so that the light goes
        // from one to the other without going out.
        let (onto, rect) = solved.panes.iter().min_by(|(_, a), (_, b)| away(a, x, y).total_cmp(&away(b, x, y)))?;
        let place = place_at(rect, x, y);
        self.clone().land(id, onto, place, area, metrics).ok()?;
        Some(Landing { onto: onto.clone(), place, rect: part(rect, place) })
    }
}

/// How far the point is from `r`, squared.
fn away<U: Unit>(r: &Rect<U>, x: f64, y: f64) -> f64 {
    let beyond = |at: f64, from: f64, len: f64| (from - at).max(at - (from + len)).max(0.0);
    beyond(x, r.x.to_f64(), r.w.to_f64()).powi(2) + beyond(y, r.y.to_f64(), r.h.to_f64()).powi(2)
}

/// What the point asks of the pane at `r`.
fn place_at<U: Unit>(r: &Rect<U>, x: f64, y: f64) -> Place {
    let across = (x - r.x.to_f64()) / r.w.to_f64();
    let down = (y - r.y.to_f64()) / r.h.to_f64();
    let (side, depth) = [
        (Direction::Left, across),
        (Direction::Right, 1.0 - across),
        (Direction::Up, down),
        (Direction::Down, 1.0 - down),
    ]
    .into_iter()
    .min_by(|(_, a), (_, b)| a.total_cmp(b))
    .expect("four sides");
    if depth < EDGE { Place::Beside(side) } else { Place::Swap }
}

/// The part of `r` a pane at `place` on it takes.
fn part<U: Unit>(r: &Rect<U>, place: Place) -> Rect<U> {
    let (w, h) = (r.w.half(), r.h.half());
    match place {
        Place::Swap => *r,
        Place::Beside(Direction::Left) => Rect::new(r.x, r.y, w, r.h),
        Place::Beside(Direction::Right) => Rect::new(r.x.plus(r.w.minus(w)), r.y, w, r.h),
        Place::Beside(Direction::Up) => Rect::new(r.x, r.y, r.w, h),
        Place::Beside(Direction::Down) => Rect::new(r.x, r.y.plus(r.h.minus(h)), r.w, h),
    }
}

#[cfg(test)]
mod tests {
    use super::super::layout::tests::{four_panes, project};
    use super::super::layout::SplitDir;
    use super::super::solve::tests::{random_layout, Gen};
    use super::super::Size;
    use super::*;

    fn points() -> Metrics<f32> {
        Metrics::points(Size::new(200.0, 100.0))
    }

    /// `main` at the left and a shell at the right, 500 wide each.
    fn two() -> (Layout, PaneId, PaneId, Rect<f32>) {
        let mut layout = project();
        let main = layout.focused().clone();
        let area = Rect::new(0.0, 0.0, 1008.0, 600.0);
        let shell = layout.split(SplitDir::Right, "/".into(), area, &points()).unwrap();
        (layout, main, shell, area)
    }

    #[test]
    fn each_edge_is_a_side_and_the_middle_a_swap() {
        let (layout, main, shell, area) = two();
        let at = |x: f32, y: f32| layout.landing(&shell, x, y, area, &points());
        let whole = Rect::new(0.0, 0.0, 500.0, 600.0);
        for (x, y, place, rect) in [
            (10.0, 300.0, Place::Beside(Direction::Left), Rect::new(0.0, 0.0, 250.0, 600.0)),
            (124.0, 300.0, Place::Beside(Direction::Left), Rect::new(0.0, 0.0, 250.0, 600.0)),
            (126.0, 300.0, Place::Swap, whole),
            (250.0, 300.0, Place::Swap, whole),
            (250.0, 149.0, Place::Beside(Direction::Up), Rect::new(0.0, 0.0, 500.0, 300.0)),
            (250.0, 599.0, Place::Beside(Direction::Down), Rect::new(0.0, 300.0, 500.0, 300.0)),
            // A corner is the nearer edge's.
            (20.0, 60.0, Place::Beside(Direction::Left), Rect::new(0.0, 0.0, 250.0, 600.0)),
            (60.0, 20.0, Place::Beside(Direction::Up), Rect::new(0.0, 0.0, 500.0, 300.0)),
        ] {
            assert_eq!(at(x, y), Some(Landing { onto: main.clone(), place, rect }), "{x}, {y}");
        }
        // Main's right edge is where the shell is.
        assert_eq!(at(499.0, 300.0), None);
        assert_eq!(at(503.0, 300.0), None, "and so is the gap, nearer main");
        // Its own place, and outside.
        assert_eq!(at(700.0, 300.0), None);
        assert_eq!(at(-1.0, 300.0), None);
        assert_eq!(at(1008.0, 300.0), None);
        assert_eq!(at(250.0, 600.0), None);
        // Main dragged over the shell's right edge.
        let over = layout.landing(&main, 1000.0, 300.0, area, &points()).unwrap();
        assert_eq!((over.onto, over.place), (shell, Place::Beside(Direction::Right)));
        assert_eq!(over.rect, Rect::new(758.0, 0.0, 250.0, 600.0));
    }

    #[test]
    fn a_side_without_room_is_not_offered() {
        let (layout, _, shell, _) = two();
        // Stacked, main and the shell need 200 + 8 + 100.
        let low = Rect::new(0.0, 0.0, 1008.0, 300.0);
        assert_eq!(layout.landing(&shell, 250.0, 5.0, low, &points()), None);
        assert!(layout.landing(&shell, 250.0, 150.0, low, &points()).is_some(), "trading places fits");
        let enough = Rect::new(0.0, 0.0, 1008.0, 308.0);
        assert!(layout.landing(&shell, 250.0, 5.0, enough, &points()).is_some());
    }

    #[test]
    fn one_pane_showing_has_nowhere_to_go() {
        let (mut layout, main, shell, area) = two();
        let small = Rect::new(0.0, 0.0, 400.0, 150.0);
        assert!(layout.solve(small, &points()).squeezed);
        assert_eq!(layout.landing(&shell, 10.0, 75.0, small, &points()), None);
        layout.zoom();
        assert_eq!(layout.landing(&main, 10.0, 300.0, area, &points()), None);
        let alone = project();
        assert_eq!(alone.landing(alone.focused(), 10.0, 300.0, area, &points()), None);
    }

    #[test]
    fn between_two_panes_the_nearer_one_is_offered() {
        let layout = four_panes();
        let [_, _, c, d] = <[PaneId; 4]>::try_from(layout.leaves()).unwrap();
        let area = Rect::new(0.0, 0.0, 1208.0, 808.0);
        // The gap under main, 400 to 408.
        let above = layout.landing(&d, 300.0, 403.0, area, &points()).unwrap();
        let below = layout.landing(&d, 300.0, 405.0, area, &points()).unwrap();
        assert_eq!(above.place, Place::Beside(Direction::Down));
        assert_eq!(below.place, Place::Beside(Direction::Up));
        assert_ne!(above.onto, below.onto);
        assert_ne!(above.onto, c);
    }

    /// Over random trees: whatever is offered can be done, keeps every
    /// invariant, pane and content, fits, and moves something; whatever isn't
    /// leaves the layout as it was.
    #[test]
    fn whatever_is_offered_fits_and_keeps_every_pane() {
        let metrics = Metrics::cells();
        let sides = [Direction::Left, Direction::Right, Direction::Up, Direction::Down];
        let (mut done, mut refused) = (0, 0);
        for seed in 0..400u64 {
            let mut g = Gen(seed);
            let mut layout = random_layout(&mut g);
            let area = Rect::new(3u16, 2u16, 60 + g.below(500) as u16, 20 + g.below(200) as u16);
            for _ in 0..12 {
                let ids = layout.leaves();
                let id = ids[g.below(ids.len() as u64) as usize].clone();
                let before = layout.clone();
                let ctx = format!("seed {seed}, {id} in {area:?}, {before:?}");
                let (x, y) = (area.x + g.below(area.w.into()) as u16, area.y + g.below(area.h.into()) as u16);
                if let Some(to) = layout.landing(&id, x, y, area, &metrics) {
                    let rect = layout.solve(area, &metrics).rect(&to.onto).unwrap();
                    assert!(to.rect.x >= rect.x && to.rect.right() <= rect.right(), "{ctx}");
                    assert!(to.rect.y >= rect.y && to.rect.bottom() <= rect.bottom(), "{ctx}");
                    layout.land(&id, &to.onto, to.place, area, &metrics).expect("it was offered");
                    layout.check().unwrap_or_else(|e| panic!("{e}: {ctx}"));
                    assert!(layout.panes().eq(before.panes()), "{ctx}");
                    assert_eq!(layout.focused(), &id, "{ctx}");
                    assert_ne!(layout.root(), before.root(), "{ctx}");
                    let solved = layout.solve(area, &metrics);
                    assert!(!solved.squeezed && solved.panes.len() == ids.len(), "{ctx}");
                    done += 1;
                }
                // Any move at all, offered or not.
                let onto = ids[g.below(ids.len() as u64) as usize].clone();
                let place = sides.get(g.below(5) as usize).map_or(Place::Swap, |side| Place::Beside(*side));
                let before = layout.clone();
                if layout.land(&id, &onto, place, area, &metrics).is_err() {
                    assert_eq!(layout, before, "{ctx}");
                    refused += 1;
                }
                layout.check().unwrap_or_else(|e| panic!("{e}: {ctx}"));
            }
        }
        assert!(done > 500 && refused > 500, "{done} done, {refused} refused");
    }
}
