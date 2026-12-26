//! Where each pane and divider of a [`Layout`] goes in an area.
//!
//! The solver is generic over the unit ([`Unit`]): the desktop solves in
//! points (`f32`), the TUI in whole cells (`u16`). In cells the lengths are
//! rounded by largest remainder, so the panes and the 1-cell dividers tile
//! the area exactly, with no gap and no overlap.
//!
//! Each pane has a minimum size ([`Metrics`]): a session pane's and the main
//! pane's. A split hands its length out by weight, but a child that would
//! fall under its minimum is held at it, and the rest is shared by the
//! others in proportion to their weights. When even every pane at its
//! minimum doesn't fit, the layout is **squeezed**: only the focused pane
//! shows, as if zoomed, until the area grows back. The weights are never
//! changed by a squeeze.

use std::fmt::Debug;

use super::layout::{Axis, Layout, Node};
use super::{PaneContent, PaneId};

/// A length unit the solver can lay out in: points or cells.
pub trait Unit: Copy + PartialOrd + Default + Debug + 'static {
    fn plus(self, other: Self) -> Self;
    /// `self - other`, never below zero.
    fn minus(self, other: Self) -> Self;
    fn times(self, n: usize) -> Self;
    /// Half of `self` (rounded down in cells).
    fn half(self) -> Self;
    fn to_f64(self) -> f64;
    /// `value` in this unit: exact in points, rounded to the nearest cell
    /// (never below zero) in cells.
    fn from_f64(value: f64) -> Self;
    /// Lengths for `shares` (which sum to `total`, each at least its entry
    /// in `mins`) that sum to exactly `total` and keep every minimum.
    fn apportion(total: Self, shares: &[f64], mins: &[Self]) -> Vec<Self>;
}

impl Unit for f32 {
    fn plus(self, other: Self) -> Self {
        self + other
    }
    fn minus(self, other: Self) -> Self {
        (self - other).max(0.0)
    }
    fn times(self, n: usize) -> Self {
        self * n as f32
    }
    fn half(self) -> Self {
        self / 2.0
    }
    fn to_f64(self) -> f64 {
        f64::from(self)
    }
    fn from_f64(value: f64) -> Self {
        value as f32
    }
    fn apportion(total: Self, shares: &[f64], _mins: &[Self]) -> Vec<Self> {
        // The last child takes what the others leave, so the lengths sum to
        // the total whatever the float rounding.
        let mut lengths: Vec<f32> = shares.iter().map(|s| *s as f32).collect();
        if let Some((last, rest)) = lengths.split_last_mut() {
            *last = total.minus(rest.iter().sum());
        }
        lengths
    }
}

impl Unit for u16 {
    fn plus(self, other: Self) -> Self {
        self.saturating_add(other)
    }
    fn minus(self, other: Self) -> Self {
        self.saturating_sub(other)
    }
    fn times(self, n: usize) -> Self {
        u16::try_from(usize::from(self).saturating_mul(n)).unwrap_or(u16::MAX)
    }
    fn half(self) -> Self {
        self / 2
    }
    fn to_f64(self) -> f64 {
        f64::from(self)
    }
    fn from_f64(value: f64) -> Self {
        value.round().clamp(0.0, f64::from(u16::MAX)) as u16
    }
    fn apportion(total: Self, shares: &[f64], mins: &[Self]) -> Vec<Self> {
        largest_remainder(total, shares, mins)
    }
}

/// Whole-cell lengths for `shares`, summing to exactly `total`: each share's
/// floor, then the cells left over one each to the largest fractional
/// parts (the earliest child first on a tie).
fn largest_remainder(total: u16, shares: &[f64], mins: &[u16]) -> Vec<u16> {
    // The epsilon keeps a share that float arithmetic left at 19.9999999
    // from flooring a cell short of the 20 it is.
    let mut lengths: Vec<u16> = shares
        .iter()
        .map(|s| u16::from_f64((s + 1e-9).floor()))
        .collect();
    let sum: i64 = lengths.iter().map(|l| i64::from(*l)).sum();
    let mut left = i64::from(total) - sum;
    if left > 0 {
        let mut order: Vec<usize> = (0..shares.len()).collect();
        let frac = |i: usize| shares[i] - shares[i].floor();
        order.sort_by(|a, b| frac(*b).total_cmp(&frac(*a)).then(a.cmp(b)));
        for i in order.iter().cycle() {
            if left == 0 {
                break;
            }
            lengths[*i] += 1;
            left -= 1;
        }
    }
    // Only float drift could overshoot: take the extra back from the child
    // furthest above its minimum.
    while left < 0 {
        let Some(i) = (0..lengths.len())
            .filter(|i| lengths[*i] > mins.get(*i).copied().unwrap_or(0))
            .max_by_key(|i| lengths[*i] - mins.get(*i).copied().unwrap_or(0))
        else {
            break;
        };
        lengths[i] -= 1;
        left += 1;
    }
    lengths
}

/// A width and a height.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Size<U> {
    pub w: U,
    pub h: U,
}

impl<U: Unit> Size<U> {
    pub fn new(w: U, h: U) -> Self {
        Self { w, h }
    }

    fn along(&self, axis: Axis) -> U {
        match axis {
            Axis::Row => self.w,
            Axis::Column => self.h,
        }
    }
}

/// A rectangle: its top-left corner and its size.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect<U> {
    pub x: U,
    pub y: U,
    pub w: U,
    pub h: U,
}

impl<U: Unit> Rect<U> {
    pub fn new(x: U, y: U, w: U, h: U) -> Self {
        Self { x, y, w, h }
    }

    /// Whether the rect has no area.
    pub fn is_empty(&self) -> bool {
        !(self.w > U::default() && self.h > U::default())
    }

    pub fn right(&self) -> U {
        self.x.plus(self.w)
    }

    pub fn bottom(&self) -> U {
        self.y.plus(self.h)
    }

    /// Whether the point is inside (the right and bottom edges excluded).
    pub fn contains(&self, x: U, y: U) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    pub fn size(&self) -> Size<U> {
        Size::new(self.w, self.h)
    }

    /// Where the rect starts along `axis`, and how long it is.
    fn span(&self, axis: Axis) -> (U, U) {
        match axis {
            Axis::Row => (self.x, self.w),
            Axis::Column => (self.y, self.h),
        }
    }

    /// The rect with its span along `axis` replaced.
    fn with_span(&self, axis: Axis, start: U, len: U) -> Self {
        match axis {
            Axis::Row => Self::new(start, self.y, len, self.h),
            Axis::Column => Self::new(self.x, start, self.w, len),
        }
    }
}

/// The sizes a layout is solved with (`Plans/split-panes.md` 2.3).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Metrics<U> {
    /// The space a divider takes between two panes.
    pub divider: U,
    /// How thick a divider's grab area is, centred on it (at least
    /// [`Self::divider`]): what the mouse hits to drag it.
    pub grab: U,
    /// A session (or choosing) pane's smallest size.
    pub min_session: Size<U>,
    /// The main pane's smallest size, so the board and the chat stay usable.
    pub min_main: Size<U>,
}

impl Metrics<u16> {
    /// The TUI's: 1-cell dividers, session panes at least 20 × 4 cells, the
    /// main pane at least 40 × 8.
    pub fn cells() -> Self {
        Self {
            divider: 1,
            grab: 1,
            min_session: Size::new(20, 4),
            min_main: Size::new(40, 8),
        }
    }
}

/// The desktop's gap between two panes, and between any two regions of its
/// window: all of it is the divider's grab area, and nothing is drawn in it
/// until it's dragged.
pub const GAP_PT: f32 = 8.0;

impl Metrics<f32> {
    /// The desktop's: panes [`GAP_PT`] apart, the main pane at least
    /// 360 × 200pt, and a session pane at least `min_session`: 20 columns ×
    /// 5 rows of the current font plus the pane's insets, which only the
    /// desktop can measure.
    pub fn points(min_session: Size<f32>) -> Self {
        Self {
            divider: GAP_PT,
            grab: GAP_PT,
            min_session,
            min_main: Size::new(360.0, 200.0),
        }
    }
}

/// Which divider: the split it belongs to (child indices from the root) and
/// the child it follows.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DividerPath {
    pub split: Vec<usize>,
    pub after: usize,
}

/// A divider between two panes (or two groups of panes): what both clients
/// draw and hit-test, and what a drag moves.
#[derive(Debug, Clone, PartialEq)]
pub struct Divider<U> {
    pub path: DividerPath,
    /// The axis of the split it divides: a `Row` split's dividers are
    /// vertical lines.
    pub axis: Axis,
    /// Where it is drawn: the space between its two neighbours.
    pub rect: Rect<U>,
    /// What the mouse hits: [`Self::rect`] widened to [`Metrics::grab`],
    /// inside the split.
    pub grab: Rect<U>,
}

/// A solved layout.
#[derive(Debug, Clone, PartialEq)]
pub struct Solved<U> {
    /// Each shown pane and its rect, in reading order. A zoomed or squeezed
    /// layout shows only one; an empty area shows none.
    pub panes: Vec<(PaneId, Rect<U>)>,
    pub dividers: Vec<Divider<U>>,
    /// Whether the area is too small for the layout, so only the focused
    /// pane shows. The clients say so ("Window too small for 4 panes").
    pub squeezed: bool,
}

impl<U: Unit> Solved<U> {
    /// The rect of pane `id`, when it shows.
    pub fn rect(&self, id: &PaneId) -> Option<Rect<U>> {
        self.panes.iter().find(|(p, _)| p == id).map(|(_, r)| *r)
    }

    /// The pane under the point, if any.
    pub fn pane_at(&self, x: U, y: U) -> Option<&PaneId> {
        self.panes
            .iter()
            .find(|(_, r)| r.contains(x, y))
            .map(|(id, _)| id)
    }

    /// The divider whose grab area is under the point, if any.
    pub fn divider_at(&self, x: U, y: U) -> Option<&Divider<U>> {
        self.dividers.iter().find(|d| d.grab.contains(x, y))
    }
}

/// Where each child of one split sits along its axis: the solve's record of
/// a split, for the resize and drag operations.
#[derive(Debug, Clone)]
pub(crate) struct SplitSpans<U> {
    pub path: Vec<usize>,
    /// Each child's start and length along the axis.
    pub children: Vec<(U, U)>,
    /// Each child's minimum length along the axis.
    pub mins: Vec<U>,
}

/// The full, unzoomed placement of every pane, or `None` when the area is
/// too small for it.
pub(crate) struct Placement<U> {
    pub panes: Vec<(PaneId, Rect<U>)>,
    pub dividers: Vec<Divider<U>>,
    pub splits: Vec<SplitSpans<U>>,
}

impl Layout {
    /// Where every pane and divider goes in `area`.
    ///
    /// A zoomed layout solves to the zoomed pane alone; one too big for the
    /// area to the focused pane alone, with [`Solved::squeezed`] set. A
    /// layout of one pane always fills the area. Rects are never empty,
    /// never overlap and never leave `area`; a pane that would get no area
    /// (only when `area` itself is empty) is left out.
    pub fn solve<U: Unit>(&self, area: Rect<U>, metrics: &Metrics<U>) -> Solved<U> {
        let alone = |id: &PaneId, squeezed: bool| Solved {
            panes: if area.is_empty() {
                Vec::new()
            } else {
                vec![(id.clone(), area)]
            },
            dividers: Vec::new(),
            squeezed,
        };
        if let Node::Leaf(id) = self.root() {
            return alone(id, false);
        }
        if let Some(zoomed) = self.zoomed() {
            return alone(zoomed, false);
        }
        match self.place(area, metrics) {
            Some(placed) => Solved {
                panes: placed.panes,
                dividers: placed.dividers,
                squeezed: false,
            },
            None => alone(self.focused(), true),
        }
    }

    /// The smallest area the whole layout fits in, dividers included.
    pub fn min_size<U: Unit>(&self, metrics: &Metrics<U>) -> Size<U> {
        min_size(self, self.root(), metrics)
    }

    /// Every pane placed in `area` (zoom ignored), or `None` when the area
    /// is smaller than [`Self::min_size`].
    pub(crate) fn place<U: Unit>(&self, area: Rect<U>, metrics: &Metrics<U>) -> Option<Placement<U>> {
        let min = self.min_size(metrics);
        if min.w > area.w || min.h > area.h {
            return None;
        }
        let mut placed = Placement {
            panes: Vec::new(),
            dividers: Vec::new(),
            splits: Vec::new(),
        };
        place(self, self.root(), area, &mut Vec::new(), metrics, &mut placed);
        Some(placed)
    }
}

/// A pane's minimum size, by what it shows.
fn pane_min<U: Unit>(layout: &Layout, id: &PaneId, metrics: &Metrics<U>) -> Size<U> {
    match layout.pane(id) {
        Some(PaneContent::Main) => metrics.min_main,
        _ => metrics.min_session,
    }
}

/// The smallest size `node` fits in: along a split's axis its children's
/// minimums plus the dividers between them; across it, the largest
/// child's.
fn min_size<U: Unit>(layout: &Layout, node: &Node, metrics: &Metrics<U>) -> Size<U> {
    match node {
        Node::Leaf(id) => pane_min(layout, id, metrics),
        Node::Split { axis, children } => {
            let mins: Vec<Size<U>> = children
                .iter()
                .map(|c| min_size(layout, &c.node, metrics))
                .collect();
            let dividers = metrics.divider.times(children.len().saturating_sub(1));
            let along = mins
                .iter()
                .fold(dividers, |sum, m| sum.plus(m.along(*axis)));
            let across = mins.iter().fold(U::default(), |max, m| {
                let len = m.along(axis.other());
                if len > max { len } else { max }
            });
            match axis {
                Axis::Row => Size::new(along, across),
                Axis::Column => Size::new(across, along),
            }
        }
    }
}

/// Shares of `total` by `weights`, none under its entry in `mins`: a child
/// whose share would be short is held at its minimum and the rest is
/// shared again among the others, until every share fits. When the
/// minimums alone exceed the total (a caller's bug), the shares are the
/// minimums.
pub(crate) fn fill(total: f64, weights: &[f64], mins: &[f64]) -> Vec<f64> {
    let n = weights.len();
    let mut pinned = vec![false; n];
    loop {
        let held: f64 = (0..n).filter(|i| pinned[*i]).map(|i| mins[i]).sum();
        let free_weight: f64 = (0..n).filter(|i| !pinned[*i]).map(|i| weights[i]).sum();
        let free = (total - held).max(0.0);
        let share = |i: usize| free * weights[i] / free_weight;
        let short: Vec<usize> = (0..n)
            .filter(|i| !pinned[*i] && share(*i) < mins[*i])
            .collect();
        if short.is_empty() || free_weight <= 0.0 {
            return (0..n)
                .map(|i| if pinned[i] { mins[i] } else { share(i) })
                .collect();
        }
        for i in short {
            pinned[i] = true;
        }
        if pinned.iter().all(|p| *p) {
            return mins.to_vec();
        }
    }
}

fn place<U: Unit>(
    layout: &Layout,
    node: &Node,
    rect: Rect<U>,
    path: &mut Vec<usize>,
    metrics: &Metrics<U>,
    out: &mut Placement<U>,
) {
    let (axis, children) = match node {
        Node::Leaf(id) => {
            out.panes.push((id.clone(), rect));
            return;
        }
        Node::Split { axis, children } => (*axis, children),
    };
    let (start, length) = rect.span(axis);
    let n = children.len();
    let room = length.minus(metrics.divider.times(n - 1));
    let mins: Vec<U> = children
        .iter()
        .map(|c| min_size(layout, &c.node, metrics).along(axis))
        .collect();
    let weights: Vec<f64> = children.iter().map(|c| f64::from(c.weight)).collect();
    let min_f: Vec<f64> = mins.iter().map(|m| m.to_f64()).collect();
    let shares = fill(room.to_f64(), &weights, &min_f);
    let lengths = U::apportion(room, &shares, &mins);

    let mut spans = Vec::with_capacity(n);
    let mut at = start;
    for (i, (child, len)) in children.iter().zip(&lengths).enumerate() {
        spans.push((at, *len));
        path.push(i);
        place(layout, &child.node, rect.with_span(axis, at, *len), path, metrics, out);
        path.pop();
        at = at.plus(*len);
        if i + 1 < n {
            let line = rect.with_span(axis, at, metrics.divider);
            let reach = metrics.grab.minus(metrics.divider).half();
            let grab_start = if at.minus(reach) > start { at.minus(reach) } else { start };
            let line_end = at.plus(metrics.divider).plus(reach);
            let grab_end = if line_end < rect.span(axis).0.plus(length) {
                line_end
            } else {
                start.plus(length)
            };
            out.dividers.push(Divider {
                path: DividerPath {
                    split: path.clone(),
                    after: i,
                },
                axis,
                rect: line,
                grab: rect.with_span(axis, grab_start, grab_end.minus(grab_start)),
            });
            at = at.plus(metrics.divider);
        }
    }
    out.splits.push(SplitSpans {
        path: path.clone(),
        children: spans,
        mins,
    });
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::layout::tests::{four_panes, project};
    use super::super::layout::{Direction, SplitDir};
    use super::*;
    use std::path::PathBuf;

    fn cells(w: u16, h: u16) -> Rect<u16> {
        Rect::new(0, 0, w, h)
    }

    /// A small deterministic generator (SplitMix64), so the property test
    /// needs no crate and every failure replays from its seed.
    pub(crate) struct Gen(pub(crate) u64);

    impl Gen {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }

        pub(crate) fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// A random layout built through the operations themselves, so it is a
    /// tree the UI could reach.
    pub(crate) fn random_layout(g: &mut Gen) -> crate::panes::Layout {
        let mut layout = project();
        let roomy = cells(2000, 2000);
        let metrics = Metrics::cells();
        for _ in 0..g.below(24) {
            match g.below(6) {
                0 | 1 => {
                    let how = if g.below(2) == 0 { SplitDir::Right } else { SplitDir::Down };
                    let _ = layout.split(how, PathBuf::from("/tmp"), roomy, &metrics);
                }
                2 => {
                    let ids: Vec<_> = layout.leaves();
                    let id = ids[g.below(ids.len() as u64) as usize].clone();
                    let _ = layout.close(&id);
                }
                3 => {
                    let dir = [Direction::Left, Direction::Right, Direction::Up, Direction::Down]
                        [g.below(4) as usize];
                    layout.focus(dir);
                }
                4 => {
                    let dir = [Direction::Left, Direction::Right, Direction::Up, Direction::Down]
                        [g.below(4) as usize];
                    let step = crate::panes::Step::By(1 + g.below(40) as u16);
                    layout.resize(dir, step, roomy, &metrics);
                }
                _ => {
                    if g.below(4) == 0 {
                        layout.zoom();
                    } else {
                        layout.focus_next();
                    }
                }
            }
            layout.check().expect("invariants after an operation");
        }
        layout
    }

    fn overlaps(a: &Rect<u16>, b: &Rect<u16>) -> bool {
        a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
    }

    #[test]
    fn solve_never_overlaps_or_overflows() {
        let metrics = Metrics::cells();
        for seed in 0..400u64 {
            let mut g = Gen(seed);
            let layout = random_layout(&mut g);
            let mut areas = vec![cells(0, 0), cells(1, 1), cells(500, 300)];
            for _ in 0..12 {
                areas.push(Rect::new(
                    g.below(5) as u16,
                    g.below(5) as u16,
                    g.below(400) as u16,
                    g.below(160) as u16,
                ));
            }
            for area in areas {
                let solved = layout.solve(area, &metrics);
                let ctx = format!("seed {seed}, area {area:?}, layout {layout:?}");
                let mut rects: Vec<Rect<u16>> = solved.panes.iter().map(|(_, r)| *r).collect();
                rects.extend(solved.dividers.iter().map(|d| d.rect));
                for r in &rects {
                    assert!(!r.is_empty(), "empty rect {r:?}: {ctx}");
                    assert!(
                        r.x >= area.x && r.y >= area.y && r.right() <= area.right() && r.bottom() <= area.bottom(),
                        "{r:?} leaves the area: {ctx}"
                    );
                }
                for (i, a) in rects.iter().enumerate() {
                    for b in &rects[i + 1..] {
                        assert!(!overlaps(a, b), "{a:?} overlaps {b:?}: {ctx}");
                    }
                }
                for d in &solved.dividers {
                    let g = d.grab;
                    assert!(
                        g.x >= area.x && g.y >= area.y && g.right() <= area.right() && g.bottom() <= area.bottom(),
                        "grab {g:?} leaves the area: {ctx}"
                    );
                }
                let tiled = layout.len() > 1 && layout.zoomed().is_none() && !solved.squeezed;
                if tiled {
                    // Exactly tiled: every pane shows, and the pieces cover
                    // the area with nothing left over.
                    assert_eq!(solved.panes.len(), layout.len(), "{ctx}");
                    let covered: u32 = rects.iter().map(|r| u32::from(r.w) * u32::from(r.h)).sum();
                    assert_eq!(covered, u32::from(area.w) * u32::from(area.h), "gap: {ctx}");
                    for (id, r) in &solved.panes {
                        let min = pane_min(&layout, id, &metrics);
                        assert!(r.w >= min.w && r.h >= min.h, "{id} under its minimum: {ctx}");
                    }
                } else if !area.is_empty() {
                    assert_eq!(solved.panes.len(), 1, "{ctx}");
                    assert_eq!(solved.panes[0].1, area, "{ctx}");
                    let shown = layout.zoomed().unwrap_or(layout.focused());
                    assert_eq!(&solved.panes[0].0, shown, "{ctx}");
                }
            }
        }
    }

    #[test]
    fn points_tile_the_area_too() {
        let metrics = Metrics::points(Size::new(180.0, 90.0));
        for seed in 0..200u64 {
            let mut g = Gen(seed);
            let layout = random_layout(&mut g);
            let area = Rect::new(10.0, 20.0, 1800.0 + g.below(800) as f32, 900.0 + g.below(400) as f32);
            let solved = layout.solve(area, &metrics);
            if layout.zoomed().is_some() || solved.squeezed {
                continue;
            }
            let covered: f64 = solved
                .panes
                .iter()
                .map(|(_, r)| r.w as f64 * r.h as f64)
                .chain(solved.dividers.iter().map(|d| d.rect.w as f64 * d.rect.h as f64))
                .sum();
            let whole = area.w as f64 * area.h as f64;
            assert!((covered - whole).abs() < 1.0, "seed {seed}: {covered} of {whole}");
            for (_, r) in &solved.panes {
                assert!(r.right() <= area.right() + 0.01 && r.bottom() <= area.bottom() + 0.01);
            }
        }
    }

    #[test]
    fn cells_are_handed_out_by_largest_remainder() {
        // 3 equal shares of 10 cells: 3.33 each, the leftover cell goes to
        // the first.
        assert_eq!(largest_remainder(10, &[10.0 / 3.0; 3], &[0; 3]), vec![4, 3, 3]);
        // 11 cells at 0.5 / 0.25 / 0.25: 5.5, 2.75, 2.75 → 5, 3, 3.
        assert_eq!(largest_remainder(11, &[5.5, 2.75, 2.75], &[0; 3]), vec![5, 3, 3]);
    }

    #[test]
    fn a_short_child_is_held_at_its_minimum_and_the_rest_share_by_weight() {
        let shares = fill(100.0, &[1.0, 1.0, 8.0], &[20.0, 5.0, 5.0]);
        assert_eq!(shares[0], 20.0, "held at its minimum");
        assert!((shares[1] - 80.0 / 9.0).abs() < 1e-9);
        assert!((shares[2] - 640.0 / 9.0).abs() < 1e-9);
    }

    #[test]
    fn a_window_too_small_for_its_layout_shows_the_focused_pane_only() {
        let mut layout = four_panes();
        let metrics = Metrics::cells();
        let weights = layout.clone();
        let roomy = cells(200, 60);
        assert!(!layout.solve(roomy, &metrics).squeezed);
        assert_eq!(layout.solve(roomy, &metrics).panes.len(), 4);

        let small = cells(50, 10);
        let solved = layout.solve(small, &metrics);
        assert!(solved.squeezed);
        assert_eq!(solved.panes, vec![(layout.focused().clone(), small)]);
        assert!(solved.dividers.is_empty());

        // A focus move shows the newly focused pane, still squeezed.
        layout.focus_next();
        let solved = layout.solve(small, &metrics);
        assert_eq!(solved.panes[0].0, *layout.focused());

        // The weights never changed, and the layout comes back when the
        // window grows.
        assert_eq!(layout.root(), weights.root());
        let solved = layout.solve(roomy, &metrics);
        assert!(!solved.squeezed);
        assert_eq!(solved.panes.len(), 4);
    }

    #[test]
    fn a_divider_grab_area_is_centred_and_stays_in_its_split() {
        let mut layout = project();
        let mut metrics = Metrics::points(Size::new(100.0, 60.0));
        metrics.grab = 12.0;
        let area = Rect::new(0.0, 0.0, 1008.0, 400.0);
        layout.split(SplitDir::Right, PathBuf::from("/tmp"), area, &metrics).unwrap();
        let solved = layout.solve(area, &metrics);
        let d = &solved.dividers[0];
        assert_eq!(d.axis, Axis::Row);
        assert_eq!(d.rect, Rect::new(500.0, 0.0, 8.0, 400.0));
        assert_eq!(d.grab, Rect::new(498.0, 0.0, 12.0, 400.0));
        assert_eq!(solved.divider_at(498.5, 10.0).map(|d| d.path.after), Some(0));
        assert_eq!(solved.pane_at(10.0, 10.0), Some(layout.leaves().first().unwrap()));
    }
}
