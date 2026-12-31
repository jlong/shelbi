//! The layout tree and its operations (`Plans/split-panes.md` 2.1).
//!
//! A [`Layout`] is an n-ary tree, as in tmux and iTerm: a split along an
//! axis has two or more children, each with a weight (its share of the
//! split's length), and a split in the same direction as its parent adds a
//! sibling instead of nesting. Every operation is pure state: it returns
//! what happened for the client to render, and [`Layout::check`] holds
//! after each one (asserted in debug builds).

use std::collections::BTreeMap;
use std::fmt;
use std::mem;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::solve::{Metrics, Rect, Unit};
use super::{PaneCommand, PaneContent, PaneId, PaneLaunch, PaneModel, SimPane, MAX_PANES};

/// Which way a split lays its children out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Axis {
    /// Side by side (Split Right). Its dividers are vertical lines.
    Row,
    /// Stacked (Split Down). Its dividers are horizontal lines.
    Column,
}

impl Axis {
    pub fn other(self) -> Self {
        match self {
            Axis::Row => Axis::Column,
            Axis::Column => Axis::Row,
        }
    }
}

/// Where a split puts the new pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitDir {
    /// Beside the focused pane, to its right.
    Right,
    /// Below the focused pane.
    Down,
}

impl SplitDir {
    pub fn axis(self) -> Axis {
        match self {
            SplitDir::Right => Axis::Row,
            SplitDir::Down => Axis::Column,
        }
    }

    /// The side of the split pane its new pane goes on.
    fn side(self) -> Direction {
        match self {
            SplitDir::Right => Direction::Right,
            SplitDir::Down => Direction::Down,
        }
    }
}

/// What [`Layout::arrange`] did with a [`PaneCommand`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Arranged {
    /// Split Right or Split Down: the host splits, where the new pane
    /// starts and its load menu being the client's.
    Split(SplitDir),
    /// Close Pane: the host closes the focused pane, asking first for a busy
    /// one and ending its session.
    Close,
    /// Focus moved from one pane to another: the host moves the keyboard.
    Focused { from: PaneId, to: PaneId },
    /// The layout changed in place, or nothing applied; focus stayed.
    InPlace,
}

/// A direction to move focus, resize or swap in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    pub fn axis(self) -> Axis {
        match self {
            Direction::Left | Direction::Right => Axis::Row,
            Direction::Up | Direction::Down => Axis::Column,
        }
    }

    /// Whether it points the way the axis counts up (right, down).
    fn forward(self) -> bool {
        matches!(self, Direction::Right | Direction::Down)
    }
}

/// How far one resize moves a divider: 2 cells in the TUI, 5% of the
/// split on the desktop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step<U> {
    /// A length in the solve's unit.
    By(U),
    /// A fraction of the split's length (`0.05` is 5%).
    Share(f32),
}

/// Whether a layout is a project's page's (exactly one main pane) or a
/// desktop shell tab's (none).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TabKind {
    Project,
    Shell,
}

/// A node of the tree: a pane, or a split of two or more children.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Node {
    Leaf(PaneId),
    Split { axis: Axis, children: Vec<Child> },
}

/// One child of a split, with its weight: its share of the split's length
/// is its weight over the sum of its siblings'. Always finite and above 0.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Child {
    pub node: Node,
    pub weight: f32,
}

impl Child {
    fn new(node: Node, weight: f32) -> Self {
        Self { node, weight }
    }
}

/// Why a split was refused. The layout is unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitRefused {
    /// One of the two halves would fall under its minimum size.
    TooSmall,
    /// The layout already has [`MAX_PANES`].
    TooMany,
}

impl fmt::Display for SplitRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SplitRefused::TooSmall => {
                f.write_str("No room to split: make the window bigger or close a pane")
            }
            SplitRefused::TooMany => write!(f, "No more than {MAX_PANES} panes fit here: close one first"),
        }
    }
}

/// Where a pane goes on another ([`Layout::land`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Place {
    /// Beside it, on this side.
    Beside(Direction),
    /// In its place, the other one going where this one was.
    Swap,
}

/// Why a pane wasn't moved. The layout is unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveRefused {
    /// No such pane.
    Unknown,
    /// It is there already: on itself, or beside the pane it is beside.
    InPlace,
    /// Some pane would fall under its minimum size.
    TooSmall,
}

/// A pane that was closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Closed {
    /// What it showed, so the client can end its session.
    pub content: PaneContent,
    /// The pane that has focus now.
    pub focus: PaneId,
}

/// Why a close was refused. The layout is unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseRefused {
    /// The main pane is the project's own view and never closes.
    Main,
    /// The only pane of a shell tab: closing it is closing the tab, which
    /// the client does.
    LastPane,
    /// No such pane.
    Unknown,
}

impl fmt::Display for CloseRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            CloseRefused::Main => "The project view stays; zoom a pane to hide it",
            CloseRefused::LastPane => "This is the tab's only pane; close the tab instead",
            CloseRefused::Unknown => "No such pane",
        })
    }
}

/// Why a load was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadRefused {
    Unknown,
    /// Only a pane still choosing (just split) loads; a session pane
    /// relaunches instead.
    NotChoosing,
}

/// A layout that breaks an invariant: what [`Layout::check`] reports, and
/// why a saved layout won't restore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutError(pub String);

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LayoutError {}

/// A page's (or shell tab's) panes: the tree, what each pane shows, focus
/// and zoom.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    tab: TabKind,
    root: Node,
    panes: BTreeMap<PaneId, PaneContent>,
    focused: PaneId,
    zoomed: Option<PaneId>,
    /// Most recently focused first: where focus goes when a pane closes,
    /// and which neighbour a focus move prefers.
    recent: Vec<PaneId>,
}

/// A rect in the unit square, for the geometric focus and swap moves:
/// `[left, top, right, bottom]`.
type UnitRect = [f64; 4];

/// How close two unit-square edges must be to touch.
const EPS: f64 = 1e-9;

/// The least of a split's length a pane put beside another may start with.
/// Far under any minimum size, which is what the solver goes by.
const LEAST_SHARE: f32 = 1e-4;

/// Whether two trees have the same panes in the same places, whatever share
/// each has.
fn same_places(a: &Node, b: &Node) -> bool {
    match (a, b) {
        (Node::Leaf(a), Node::Leaf(b)) => a == b,
        (Node::Split { axis: a, children: x }, Node::Split { axis: b, children: y }) => {
            a == b && x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same_places(&x.node, &y.node))
        }
        _ => false,
    }
}

impl Layout {
    /// A page that isn't split: its main pane alone, which is what a page
    /// with no saved layout opens with.
    pub fn project() -> Self {
        Self::single(TabKind::Project, PaneContent::Main)
    }

    /// A desktop shell tab of one pane showing `content` (never the main
    /// pane: a shell tab has none).
    pub fn shell_tab(content: PaneContent) -> Self {
        debug_assert!(!content.is_main(), "a shell tab has no main pane");
        Self::single(TabKind::Shell, content)
    }

    fn single(tab: TabKind, content: PaneContent) -> Self {
        let id = PaneId::fresh(&|_| false);
        Self {
            tab,
            root: Node::Leaf(id.clone()),
            panes: BTreeMap::from([(id.clone(), content)]),
            focused: id.clone(),
            zoomed: None,
            recent: vec![id],
        }
    }

    /// A layout from its saved parts, checked. Focus history starts at the
    /// focused pane, then the rest in reading order.
    pub(crate) fn from_parts(
        tab: TabKind,
        root: Node,
        panes: BTreeMap<PaneId, PaneContent>,
        focused: PaneId,
        zoomed: Option<PaneId>,
    ) -> Result<Self, LayoutError> {
        let mut layout = Self {
            tab,
            root,
            panes,
            focused: focused.clone(),
            zoomed,
            recent: Vec::new(),
        };
        let mut recent = vec![focused.clone()];
        recent.extend(layout.leaves().into_iter().filter(|id| *id != focused));
        layout.recent = recent;
        layout.check()?;
        Ok(layout)
    }

    /// This layout with `other`'s panes to the right of its own, each side
    /// taking half. An error when that is no layout (too many panes).
    pub fn beside(self, other: Layout) -> Result<Layout, LayoutError> {
        let half = |node: Node| match node {
            Node::Split { axis: Axis::Row, mut children } => {
                let sum: f32 = children.iter().map(|c| c.weight).sum();
                children.iter_mut().for_each(|c| c.weight /= sum);
                children
            }
            node => vec![Child::new(node, 1.0)],
        };
        let children = half(self.root).into_iter().chain(half(other.root)).collect();
        let panes = self.panes.into_iter().chain(other.panes).collect();
        Layout::from_parts(self.tab, Node::Split { axis: Axis::Row, children }, panes, self.focused, None)
    }

    pub fn tab(&self) -> TabKind {
        self.tab
    }

    pub fn root(&self) -> &Node {
        &self.root
    }

    pub fn pane(&self, id: &PaneId) -> Option<&PaneContent> {
        self.panes.get(id)
    }

    /// Every pane and what it shows, by id.
    pub fn panes(&self) -> impl Iterator<Item = (&PaneId, &PaneContent)> {
        self.panes.iter()
    }

    pub fn focused(&self) -> &PaneId {
        &self.focused
    }

    pub fn focused_content(&self) -> &PaneContent {
        &self.panes[&self.focused]
    }

    pub fn zoomed(&self) -> Option<&PaneId> {
        self.zoomed.as_ref()
    }

    /// Panes, most recently focused first.
    pub fn recent(&self) -> &[PaneId] {
        &self.recent
    }

    /// How many panes the tab has.
    pub fn len(&self) -> usize {
        self.panes.len()
    }

    /// Never true: a layout always has a pane. Here for clippy's sake.
    pub fn is_empty(&self) -> bool {
        self.panes.is_empty()
    }

    /// The main pane, in a project tab.
    pub fn main_pane(&self) -> Option<&PaneId> {
        self.panes
            .iter()
            .find(|(_, c)| c.is_main())
            .map(|(id, _)| id)
    }

    /// Every pane in reading order: left to right, top to bottom, as the
    /// tree nests them. Focus Next and Previous go in this order.
    pub fn leaves(&self) -> Vec<PaneId> {
        fn walk(node: &Node, out: &mut Vec<PaneId>) {
            match node {
                Node::Leaf(id) => out.push(id.clone()),
                Node::Split { children, .. } => {
                    children.iter().for_each(|c| walk(&c.node, out));
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.root, &mut out);
        out
    }

    /// What the command registry needs ([`PaneModel`]).
    pub fn pane_model(&self) -> PaneModel {
        PaneModel {
            can_split: self.len() < MAX_PANES,
            count: self.len(),
            focused_is_session: self.focused_content().is_session(),
            zoomed: self.zoomed.is_some(),
        }
    }

    // ----- operations -------------------------------------------------

    /// Split the focused pane: the new pane goes after it (right of it, or
    /// below it), taking half its share, as a pane still choosing what to
    /// load in `start_in`. The new pane takes focus. A split un-zooms.
    ///
    /// Refused, with the layout unchanged, at [`MAX_PANES`], or when the
    /// layout after the split wouldn't fit `area` with every pane at least
    /// its minimum size.
    pub fn split<U: Unit>(
        &mut self,
        how: SplitDir,
        start_in: PathBuf,
        area: Rect<U>,
        metrics: &Metrics<U>,
    ) -> Result<PaneId, SplitRefused> {
        self.split_avoiding(how, start_in, area, metrics, &|_| false)
    }

    /// [`Self::split`], with a new id that `taken` doesn't claim either: a
    /// client that knows the live pane sessions (another client's panes,
    /// one no layout knows) passes them, so a name is never reused.
    pub fn split_avoiding<U: Unit>(
        &mut self,
        how: SplitDir,
        start_in: PathBuf,
        area: Rect<U>,
        metrics: &Metrics<U>,
        taken: &dyn Fn(&PaneId) -> bool,
    ) -> Result<PaneId, SplitRefused> {
        if self.len() >= MAX_PANES {
            return Err(SplitRefused::TooMany);
        }
        let id = PaneId::fresh(&|id| self.panes.contains_key(id) || taken(id));
        let mut next = self.clone();
        next.zoomed = None;
        next.insert_beside(&self.focused, how.side(), id.clone());
        next.panes
            .insert(id.clone(), PaneContent::Choosing { dir: start_in });
        next.set_focus(id.clone());
        if next.place(area, metrics).is_none() {
            return Err(SplitRefused::TooSmall);
        }
        *self = next;
        self.debug_check();
        Ok(id)
    }

    /// Put the new leaf `id` on `side` of `pane`, taking half its share.
    fn insert_beside(&mut self, pane: &PaneId, side: Direction, id: PaneId) {
        let axis = side.axis();
        let path = self.path_of(pane).expect("every pane is a leaf");
        if let Some((idx, parent)) = path.split_last() {
            if let Node::Split { axis: a, children } = self.node_at_mut(parent) {
                if *a == axis {
                    // Halved again and again (a pane moved here and away, over
                    // and over) it must never reach 0.
                    let sum: f32 = children.iter().map(|c| c.weight).sum();
                    let half = (children[*idx].weight / 2.0).max(sum * LEAST_SHARE);
                    children[*idx].weight = half;
                    children.insert(idx + usize::from(side.forward()), Child::new(Node::Leaf(id), half));
                    return;
                }
            }
        }
        let leaf = self.node_at_mut(&path);
        let old = Child::new(mem::replace(leaf, Node::Leaf(id.clone())), 1.0);
        let new = Child::new(Node::Leaf(id), 1.0);
        *leaf = Node::Split {
            axis,
            children: if side.forward() { vec![old, new] } else { vec![new, old] },
        };
    }

    /// Take pane `id`'s leaf out of the tree, its siblings sharing its space
    /// by their weights. The layout has another pane.
    fn take_out(&mut self, id: &PaneId) {
        let path = self.path_of(id).expect("every pane is a leaf");
        let (idx, parent) = path.split_last().expect("a layout of 2+ panes has splits");
        let Node::Split { children, .. } = self.node_at_mut(parent) else {
            unreachable!("a leaf's parent is a split");
        };
        children.remove(*idx);
        if children.len() == 1 {
            let only = children.remove(0).node;
            *self.node_at_mut(parent) = only;
            self.flatten_into_parent(parent);
        }
    }

    /// Take in pane `id`, showing `content`, from another layout (its page is
    /// gone, [`super::pages`]). It halves the largest pane along its longer
    /// side, a pane other than the main one when they're as large. Focus and
    /// zoom stay where they are: this happens to a layout the user may be
    /// working in, or can't see. False, with nothing changed, at
    /// [`MAX_PANES`], when the pane is already here, or for the main pane.
    ///
    /// Unlike a split it doesn't ask for room, since the pane has nowhere
    /// else to be: a window too small for the result shows it squeezed.
    pub fn adopt(&mut self, id: &PaneId, content: PaneContent) -> bool {
        if self.len() >= MAX_PANES || content.is_main() || self.panes.contains_key(id) {
            return false;
        }
        let area = |r: &UnitRect| (r[2] - r[0]) * (r[3] - r[1]);
        let rects = self.unit_rects();
        let main = self.main_pane().cloned();
        let mut best: Option<&(PaneId, UnitRect)> = None;
        for next in &rects {
            let larger = best.is_none_or(|b| {
                let by = area(&next.1) - area(&b.1);
                by > EPS || (by.abs() <= EPS && Some(&b.0) == main.as_ref())
            });
            if larger {
                best = Some(next);
            }
        }
        let (beside, rect) = best.expect("a layout has a pane");
        // Windows are wider than they are tall, so a square share of one is
        // split side by side.
        let how = if rect[2] - rect[0] + EPS >= rect[3] - rect[1] { SplitDir::Right } else { SplitDir::Down };
        self.insert_beside(&beside.clone(), how.side(), id.clone());
        self.panes.insert(id.clone(), content);
        self.recent.push(id.clone());
        self.debug_check();
        true
    }

    /// Close pane `id`. Its siblings share its space by their weights, and
    /// when it had focus, focus goes to the most recently focused pane
    /// still open. A close un-zooms.
    pub fn close(&mut self, id: &PaneId) -> Result<Closed, CloseRefused> {
        let content = self.panes.get(id).ok_or(CloseRefused::Unknown)?.clone();
        if content.is_main() {
            return Err(CloseRefused::Main);
        }
        if self.len() == 1 {
            return Err(CloseRefused::LastPane);
        }
        self.take_out(id);
        self.panes.remove(id);
        self.recent.retain(|p| p != id);
        self.zoomed = None;
        if self.focused == *id {
            let next = self
                .recent
                .first()
                .cloned()
                .unwrap_or_else(|| self.leaves()[0].clone());
            self.set_focus(next);
        }
        self.debug_check();
        Ok(Closed {
            content,
            focus: self.focused.clone(),
        })
    }

    /// When the node at `path` is a split on the same axis as its parent,
    /// move its children into the parent, scaled so each keeps its share.
    fn flatten_into_parent(&mut self, path: &[usize]) {
        let Some((idx, parent)) = path.split_last() else {
            return;
        };
        let parent_axis = match self.node_at(parent) {
            Node::Split { axis, .. } => *axis,
            Node::Leaf(_) => return,
        };
        let Node::Split { axis, .. } = self.node_at(path) else {
            return;
        };
        if *axis != parent_axis {
            return;
        }
        let Node::Split { children: parent_children, .. } = self.node_at_mut(parent) else {
            unreachable!();
        };
        let removed = parent_children.remove(*idx);
        let Node::Split { children, .. } = removed.node else {
            unreachable!();
        };
        let sum: f32 = children.iter().map(|c| c.weight).sum();
        for (k, c) in children.into_iter().enumerate() {
            let weight = removed.weight * c.weight / sum;
            parent_children.insert(idx + k, Child::new(c.node, weight));
        }
    }

    /// Focus pane `id` (a click). False when there's no such pane.
    pub fn focus_pane(&mut self, id: &PaneId) -> bool {
        if !self.panes.contains_key(id) {
            return false;
        }
        self.set_focus(id.clone());
        true
    }

    /// Move focus to the neighbour in `dir`: the pane whose edge touches the
    /// focused pane's on that side, the most recently focused when several
    /// do (tmux's rule). A zoomed layout zooms the newly focused pane.
    pub fn focus(&mut self, dir: Direction) -> Option<PaneId> {
        let next = self.neighbour(dir)?;
        self.set_focus(next.clone());
        Some(next)
    }

    /// Focus the next pane in reading order, wrapping.
    pub fn focus_next(&mut self) -> Option<PaneId> {
        self.focus_step(1)
    }

    /// Focus the previous pane in reading order, wrapping.
    pub fn focus_previous(&mut self) -> Option<PaneId> {
        self.focus_step(-1)
    }

    fn focus_step(&mut self, by: isize) -> Option<PaneId> {
        let leaves = self.leaves();
        if leaves.len() < 2 {
            return None;
        }
        let at = leaves.iter().position(|id| *id == self.focused)? as isize;
        let n = leaves.len() as isize;
        let next = leaves[(at + by).rem_euclid(n) as usize].clone();
        self.set_focus(next.clone());
        Some(next)
    }

    fn set_focus(&mut self, id: PaneId) {
        self.recent.retain(|p| *p != id);
        self.recent.insert(0, id.clone());
        if self.zoomed.is_some() {
            self.zoomed = Some(id.clone());
        }
        self.focused = id;
        self.debug_check();
    }

    /// Move the nearest divider on `dir`'s axis toward `dir`: the one on
    /// that side of the focused pane's branch when it has one, else the one
    /// on the other side. It stops where a pane would fall under its
    /// minimum. A resize un-zooms. False when nothing moved (no split on
    /// that axis, already at the limit, or the area is too small to lay the
    /// layout out).
    pub fn resize<U: Unit>(
        &mut self,
        dir: Direction,
        step: Step<U>,
        area: Rect<U>,
        metrics: &Metrics<U>,
    ) -> bool {
        let path = self.path_of(&self.focused).expect("the focused pane is a leaf");
        for depth in (0..path.len()).rev() {
            let split = &path[..depth];
            let idx = path[depth];
            let Node::Split { axis, children } = self.node_at(split) else {
                continue;
            };
            if *axis != dir.axis() {
                continue;
            }
            let n = children.len();
            let after = match (dir.forward(), idx + 1 < n, idx > 0) {
                (true, true, _) | (false, _, false) => idx,
                (true, false, _) | (false, _, true) => idx - 1,
            };
            let Some(placed) = self.place(area, metrics) else {
                return false;
            };
            let Some(spans) = placed.splits.iter().find(|s| s.path == split) else {
                return false;
            };
            let length: f64 = spans.children.iter().map(|(_, len)| len.to_f64()).sum();
            let by = match step {
                Step::By(len) => len.to_f64(),
                Step::Share(fraction) => length * f64::from(fraction),
            };
            let by = if dir.forward() { by } else { -by };
            let split = split.to_vec();
            self.zoomed = None;
            return self.move_divider(&split, after, by, area, metrics);
        }
        false
    }

    /// Drag divider `path` so it starts at `pos` along its axis (the mouse
    /// version of [`Self::resize`]), stopping at the panes' minimums.
    pub fn drag<U: Unit>(
        &mut self,
        path: &super::DividerPath,
        pos: U,
        area: Rect<U>,
        metrics: &Metrics<U>,
    ) -> bool {
        if self.zoomed.is_some() {
            return false;
        }
        let Some(placed) = self.place(area, metrics) else {
            return false;
        };
        let Some(spans) = placed.splits.iter().find(|s| s.path == path.split) else {
            return false;
        };
        let Some((start, len)) = spans.children.get(path.after) else {
            return false;
        };
        let at = start.to_f64() + len.to_f64();
        self.move_divider(&path.split, path.after, pos.to_f64() - at, area, metrics)
    }

    /// Move the divider after child `after` of the split at `split` by `by`
    /// (in the solve's unit), clamped so both of its neighbours keep their
    /// minimums. Only those two children's weights change.
    fn move_divider<U: Unit>(
        &mut self,
        split: &[usize],
        after: usize,
        by: f64,
        area: Rect<U>,
        metrics: &Metrics<U>,
    ) -> bool {
        let Some(placed) = self.place(area, metrics) else {
            return false;
        };
        let Some(spans) = placed.splits.iter().find(|s| s.path == split) else {
            return false;
        };
        if after + 1 >= spans.children.len() {
            return false;
        }
        let a = spans.children[after].1.to_f64();
        let b = spans.children[after + 1].1.to_f64();
        // At least one unit each, so neither weight reaches zero.
        let min_a = spans.mins[after].to_f64().max(1.0);
        let min_b = spans.mins[after + 1].to_f64().max(1.0);
        let total = a + b;
        if min_a + min_b > total {
            return false;
        }
        let new_a = (a + by).clamp(min_a, total - min_b);
        if (new_a - a).abs() < 1e-6 {
            return false;
        }
        let Node::Split { children, .. } = self.node_at_mut(split) else {
            return false;
        };
        let pair = children[after].weight + children[after + 1].weight;
        let wa = (f64::from(pair) * new_a / total) as f32;
        children[after].weight = wa;
        children[after + 1].weight = pair - wa;
        self.debug_check();
        true
    }

    /// Swap the focused pane with its neighbour in `dir` (the one a focus
    /// move would pick). Contents and focus move together; the weights stay
    /// with the positions. Returns the pane it swapped with.
    pub fn swap(&mut self, dir: Direction) -> Option<PaneId> {
        let other = self.neighbour(dir)?;
        self.trade(&self.focused.clone(), &other)?;
        self.debug_check();
        Some(other)
    }

    /// Put panes `a` and `b` in each other's place.
    fn trade(&mut self, a: &PaneId, b: &PaneId) -> Option<()> {
        let (here, there) = (self.path_of(a)?, self.path_of(b)?);
        *self.node_at_mut(&here) = Node::Leaf(b.clone());
        *self.node_at_mut(&there) = Node::Leaf(a.clone());
        Some(())
    }

    /// Put pane `id` at `place` on pane `onto`, wherever the two are: a drag
    /// of its header. Beside it, `id` leaves its place to its siblings, as
    /// [`Self::close`] does, and takes half of `onto`'s. Every pane keeps its
    /// id and what it shows, and `id` takes the focus. A move un-zooms.
    ///
    /// Refused, with the layout unchanged, when every pane would be where it
    /// is, or one wouldn't have its minimum size in `area`.
    pub fn land<U: Unit>(
        &mut self,
        id: &PaneId,
        onto: &PaneId,
        place: Place,
        area: Rect<U>,
        metrics: &Metrics<U>,
    ) -> Result<(), MoveRefused> {
        if !self.panes.contains_key(id) || !self.panes.contains_key(onto) {
            return Err(MoveRefused::Unknown);
        }
        if id == onto {
            return Err(MoveRefused::InPlace);
        }
        let mut next = self.clone();
        match place {
            Place::Beside(side) => {
                next.take_out(id);
                next.insert_beside(onto, side, id.clone());
            }
            Place::Swap => next.trade(id, onto).ok_or(MoveRefused::Unknown)?,
        }
        if same_places(&self.root, &next.root) {
            return Err(MoveRefused::InPlace);
        }
        if next.place(area, metrics).is_none() {
            return Err(MoveRefused::TooSmall);
        }
        next.zoomed = None;
        next.set_focus(id.clone());
        *self = next;
        Ok(())
    }

    /// Zoom the focused pane to the whole tab, or un-zoom. False (and
    /// nothing changes) for a tab of one pane.
    pub fn zoom(&mut self) -> bool {
        if self.len() < 2 {
            return false;
        }
        self.zoomed = match self.zoomed {
            Some(_) => None,
            None => Some(self.focused.clone()),
        };
        self.debug_check();
        true
    }

    /// Set every weight to 1, at every level.
    pub fn equalize(&mut self) {
        fn walk(node: &mut Node) {
            if let Node::Split { children, .. } = node {
                for c in children {
                    c.weight = 1.0;
                    walk(&mut c.node);
                }
            }
        }
        walk(&mut self.root);
        self.debug_check();
    }

    /// Run a [`PaneCommand`] that arranges the tab or moves focus: focus,
    /// resize (by `step`, within `area`; nothing moves without one), swap,
    /// zoom and equalize. A split and Close Pane need the client (the load
    /// menu, the session to end), so they come back for the host to run.
    /// What each client's pane host runs from the registry and its keys.
    pub fn arrange<U: Unit>(
        &mut self,
        command: PaneCommand,
        step: Step<U>,
        area: Option<Rect<U>>,
        metrics: &Metrics<U>,
    ) -> Arranged {
        let from = self.focused.clone();
        match command {
            PaneCommand::SplitRight => return Arranged::Split(SplitDir::Right),
            PaneCommand::SplitDown => return Arranged::Split(SplitDir::Down),
            PaneCommand::Close => return Arranged::Close,
            PaneCommand::Focus(dir) => {
                self.focus(dir);
            }
            PaneCommand::FocusNext => {
                self.focus_next();
            }
            PaneCommand::FocusPrevious => {
                self.focus_previous();
            }
            PaneCommand::Resize(dir) => {
                if let Some(area) = area {
                    self.resize(dir, step, area, metrics);
                }
            }
            PaneCommand::Swap(dir) => {
                self.swap(dir);
            }
            PaneCommand::Zoom => {
                self.zoom();
            }
            PaneCommand::Equalize => self.equalize(),
        }
        if self.focused == from {
            Arranged::InPlace
        } else {
            Arranged::Focused { from, to: self.focused.clone() }
        }
    }

    /// Set the weights of one split's children to 1 (a double-click on one
    /// of its dividers). False when `split` isn't a split.
    pub fn equalize_split(&mut self, split: &[usize]) -> bool {
        let Some(Node::Split { children, .. }) = self.try_node_at_mut(split) else {
            return false;
        };
        children.iter_mut().for_each(|c| c.weight = 1.0);
        true
    }

    /// Load `launch` into pane `id`, which is still choosing: the load
    /// menu's answer.
    pub fn load(&mut self, id: &PaneId, launch: PaneLaunch) -> Result<(), LoadRefused> {
        let content = self.panes.get_mut(id).ok_or(LoadRefused::Unknown)?;
        if !matches!(content, PaneContent::Choosing { .. }) {
            return Err(LoadRefused::NotChoosing);
        }
        *content = PaneContent::Session(launch);
        Ok(())
    }

    /// Show simulator `sim` in pane `id`: one still choosing (the load menu's
    /// Simulator › answer), or one showing a simulator already (another
    /// started in place of one that ended).
    pub fn show_simulator(&mut self, id: &PaneId, sim: SimPane) -> Result<(), LoadRefused> {
        let content = self.panes.get_mut(id).ok_or(LoadRefused::Unknown)?;
        if !matches!(content, PaneContent::Choosing { .. } | PaneContent::Simulator(_)) {
            return Err(LoadRefused::NotChoosing);
        }
        *content = PaneContent::Simulator(sim);
        Ok(())
    }

    // ----- invariants ---------------------------------------------------

    /// Every invariant of `Plans/split-panes.md` 2.1:
    /// - the tree is normalized: every split has two or more children, no
    ///   child split has its parent's axis, and every weight is finite and
    ///   above 0;
    /// - every leaf is a pane, every pane is exactly one leaf;
    /// - a project tab has exactly one main pane, a shell tab none;
    /// - focus and zoom name panes, and focus history names each open pane
    ///   at most once, the focused pane first;
    /// - at most [`MAX_PANES`] panes.
    pub fn check(&self) -> Result<(), LayoutError> {
        fn walk(node: &Node, parent: Option<Axis>, leaves: &mut Vec<PaneId>) -> Result<(), String> {
            match node {
                Node::Leaf(id) => leaves.push(id.clone()),
                Node::Split { axis, children } => {
                    if children.len() < 2 {
                        return Err(format!("a {axis:?} split has {} child", children.len()));
                    }
                    if parent == Some(*axis) {
                        return Err(format!("a {axis:?} split inside a {axis:?} split"));
                    }
                    for c in children {
                        if !(c.weight.is_finite() && c.weight > 0.0) {
                            return Err(format!("weight {}", c.weight));
                        }
                        walk(&c.node, Some(*axis), leaves)?;
                    }
                }
            }
            Ok(())
        }
        let err = |m: String| Err(LayoutError(m));
        let mut leaves = Vec::new();
        if let Err(m) = walk(&self.root, None, &mut leaves) {
            return err(m);
        }
        let mut sorted = leaves.clone();
        sorted.sort();
        sorted.dedup();
        if sorted.len() != leaves.len() {
            return err("a pane is in the tree twice".into());
        }
        if !sorted.iter().eq(self.panes.keys()) {
            return err("the tree's leaves and the panes differ".into());
        }
        let mains = self.panes.values().filter(|c| c.is_main()).count();
        match (self.tab, mains) {
            (TabKind::Project, 1) | (TabKind::Shell, 0) => {}
            (tab, n) => return err(format!("a {tab:?} tab with {n} main panes")),
        }
        if !self.panes.contains_key(&self.focused) {
            return err(format!("focus on {}, which isn't a pane", self.focused));
        }
        if let Some(z) = &self.zoomed {
            if !self.panes.contains_key(z) {
                return err(format!("{z} is zoomed but isn't a pane"));
            }
        }
        if self.recent.first() != Some(&self.focused) {
            return err("focus history doesn't start at the focused pane".into());
        }
        let mut recent = self.recent.clone();
        recent.sort();
        recent.dedup();
        if recent.len() != self.recent.len() || recent.iter().any(|id| !self.panes.contains_key(id)) {
            return err("focus history repeats a pane or names a closed one".into());
        }
        if self.len() > MAX_PANES {
            return err(format!("{} panes", self.len()));
        }
        Ok(())
    }

    fn debug_check(&self) {
        debug_assert!(self.check().is_ok(), "{:?}: {self:?}", self.check());
    }

    // ----- paths and geometry -----------------------------------------

    /// The child indices from the root down to pane `id`'s leaf.
    fn path_of(&self, id: &PaneId) -> Option<Vec<usize>> {
        fn walk(node: &Node, id: &PaneId, path: &mut Vec<usize>) -> bool {
            match node {
                Node::Leaf(leaf) => leaf == id,
                Node::Split { children, .. } => children.iter().enumerate().any(|(i, c)| {
                    path.push(i);
                    let found = walk(&c.node, id, path);
                    if !found {
                        path.pop();
                    }
                    found
                }),
            }
        }
        let mut path = Vec::new();
        walk(&self.root, id, &mut path).then_some(path)
    }

    fn node_at(&self, path: &[usize]) -> &Node {
        path.iter().fold(&self.root, |node, i| match node {
            Node::Split { children, .. } => &children[*i].node,
            Node::Leaf(_) => panic!("path {path:?} runs through a leaf"),
        })
    }

    fn node_at_mut(&mut self, path: &[usize]) -> &mut Node {
        self.try_node_at_mut(path)
            .unwrap_or_else(|| panic!("no node at {path:?}"))
    }

    fn try_node_at_mut(&mut self, path: &[usize]) -> Option<&mut Node> {
        let mut node = &mut self.root;
        for i in path {
            node = match node {
                Node::Split { children, .. } => &mut children.get_mut(*i)?.node,
                Node::Leaf(_) => return None,
            };
        }
        Some(node)
    }

    /// Every pane's rect in the unit square, by weight alone (no dividers,
    /// no minimums): the geometry the focus and swap moves reason over, so
    /// they work the same zoomed, squeezed or at any size.
    fn unit_rects(&self) -> Vec<(PaneId, UnitRect)> {
        fn walk(node: &Node, r: UnitRect, out: &mut Vec<(PaneId, UnitRect)>) {
            match node {
                Node::Leaf(id) => out.push((id.clone(), r)),
                Node::Split { axis, children } => {
                    let sum: f64 = children.iter().map(|c| f64::from(c.weight)).sum();
                    let (lo, hi) = match axis {
                        Axis::Row => (r[0], r[2]),
                        Axis::Column => (r[1], r[3]),
                    };
                    let mut at = lo;
                    let mut acc = 0.0;
                    for (i, c) in children.iter().enumerate() {
                        acc += f64::from(c.weight);
                        let end = if i + 1 == children.len() {
                            hi
                        } else {
                            lo + (hi - lo) * acc / sum
                        };
                        let child = match axis {
                            Axis::Row => [at, r[1], end, r[3]],
                            Axis::Column => [r[0], at, r[2], end],
                        };
                        walk(&c.node, child, out);
                        at = end;
                    }
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.root, [0.0, 0.0, 1.0, 1.0], &mut out);
        out
    }

    /// The pane a move in `dir` from the focused pane lands on: the one whose
    /// edge touches the focused pane's on that side, the most recently
    /// focused when several do. `None` at the tab's edge. Zoom doesn't
    /// change it (a move while zoomed zooms the pane it lands on).
    pub fn neighbour(&self, dir: Direction) -> Option<PaneId> {
        let rects = self.unit_rects();
        let here = rects.iter().find(|(id, _)| *id == self.focused)?.1;
        let overlap = |a0: f64, a1: f64, b0: f64, b1: f64| a1.min(b1) - a0.max(b0) > EPS;
        let touches = |r: &UnitRect| match dir {
            Direction::Left => (r[2] - here[0]).abs() < EPS && overlap(r[1], r[3], here[1], here[3]),
            Direction::Right => (r[0] - here[2]).abs() < EPS && overlap(r[1], r[3], here[1], here[3]),
            Direction::Up => (r[3] - here[1]).abs() < EPS && overlap(r[0], r[2], here[0], here[2]),
            Direction::Down => (r[1] - here[3]).abs() < EPS && overlap(r[0], r[2], here[0], here[2]),
        };
        let rank = |id: &PaneId| self.recent.iter().position(|p| p == id).unwrap_or(usize::MAX);
        rects
            .iter()
            .enumerate()
            .filter(|(_, (id, r))| *id != self.focused && touches(r))
            .min_by_key(|(order, (id, _))| (rank(id), *order))
            .map(|(_, (id, _))| id.clone())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::panes::{LaunchKind, Size};

    pub(crate) fn project() -> Layout {
        Layout::project()
    }

    fn roomy() -> Rect<u16> {
        Rect::new(0, 0, 400, 120)
    }

    fn split(layout: &mut Layout, how: SplitDir) -> PaneId {
        layout
            .split(how, PathBuf::from("/src/api"), roomy(), &Metrics::cells())
            .expect("room to split")
    }

    /// Main top-left, a pane below it, and a column of two on the right:
    ///
    /// ```text
    /// main │ c
    /// ─────┼──
    ///  b   │ d
    /// ```
    pub(crate) fn four_panes() -> Layout {
        let mut layout = project();
        let main = layout.focused().clone();
        split(&mut layout, SplitDir::Right);
        split(&mut layout, SplitDir::Down);
        layout.focus_pane(&main);
        split(&mut layout, SplitDir::Down);
        layout
    }

    fn weights(node: &Node) -> Vec<f32> {
        match node {
            Node::Leaf(_) => Vec::new(),
            Node::Split { children, .. } => children
                .iter()
                .flat_map(|c| std::iter::once(c.weight).chain(weights(&c.node)))
                .collect(),
        }
    }

    #[test]
    fn split_right_then_down_nests_a_column_in_a_row() {
        let mut layout = project();
        let main = layout.focused().clone();
        let a = split(&mut layout, SplitDir::Right);
        assert_eq!(layout.focused(), &a, "the new pane takes focus");
        assert_eq!(
            layout.pane(&a),
            Some(&PaneContent::Choosing { dir: PathBuf::from("/src/api") })
        );
        let b = split(&mut layout, SplitDir::Down);
        assert_eq!(
            layout.root(),
            &Node::Split {
                axis: Axis::Row,
                children: vec![
                    Child::new(Node::Leaf(main), 1.0),
                    Child::new(
                        Node::Split {
                            axis: Axis::Column,
                            children: vec![
                                Child::new(Node::Leaf(a), 1.0),
                                Child::new(Node::Leaf(b.clone()), 1.0),
                            ],
                        },
                        1.0
                    ),
                ],
            }
        );
        assert_eq!(layout.focused(), &b);
        layout.check().unwrap();
    }

    #[test]
    fn a_same_axis_split_adds_a_sibling() {
        let mut layout = project();
        let main = layout.focused().clone();
        let a = split(&mut layout, SplitDir::Right);
        let b = split(&mut layout, SplitDir::Right);
        assert_eq!(
            layout.root(),
            &Node::Split {
                axis: Axis::Row,
                children: vec![
                    Child::new(Node::Leaf(main), 1.0),
                    Child::new(Node::Leaf(a), 0.5),
                    Child::new(Node::Leaf(b), 0.5),
                ],
            },
            "not nested: the split halves the focused pane's share"
        );
    }

    #[test]
    fn close_hands_space_to_siblings_by_weight() {
        let mut layout = project();
        let main = layout.focused().clone();
        let a = split(&mut layout, SplitDir::Right);
        let b = split(&mut layout, SplitDir::Right);
        // main 1, a 0.5, b 0.5: closing a leaves main 1 and b 0.5, so main
        // gets two thirds of the room.
        let closed = layout.close(&a).unwrap();
        assert_eq!(closed.focus, b, "b had focus and keeps it");
        assert_eq!(weights(layout.root()), vec![1.0, 0.5]);
        let solved = layout.solve(Rect::new(0, 0, 91, 20), &Metrics::cells());
        assert_eq!(solved.rect(&main).unwrap().w, 60);
        assert_eq!(solved.rect(&b).unwrap().w, 30);

        // Closing one of two collapses the split: the survivor takes its
        // place and its weight.
        let c = split(&mut layout, SplitDir::Down);
        layout.close(&c).unwrap();
        assert_eq!(weights(layout.root()), vec![1.0, 0.5]);
        assert_eq!(layout.leaves(), vec![main.clone(), b.clone()]);

        // A collapse that leaves a split inside one on its own axis is
        // flattened, each child keeping its share.
        let mut layout = project();
        let main = layout.focused().clone();
        let a = split(&mut layout, SplitDir::Right);
        let _b = split(&mut layout, SplitDir::Down);
        layout.focus_pane(&a);
        let _c = split(&mut layout, SplitDir::Right);
        // Row[main, Column[Row[a, c], b]]: close b and Row[a, c] joins the
        // root row.
        let b = layout.leaves()[3].clone();
        layout.close(&b).unwrap();
        assert_eq!(layout.leaves().first(), Some(&main));
        match layout.root() {
            Node::Split { axis: Axis::Row, children } => {
                assert_eq!(children.len(), 3);
                assert_eq!(weights(layout.root()), vec![1.0, 0.5, 0.5]);
            }
            other => panic!("{other:?}"),
        }
        layout.check().unwrap();
    }

    #[test]
    fn closing_focus_goes_to_the_most_recent_pane() {
        let mut layout = four_panes();
        let [main, b, c, d] = <[PaneId; 4]>::try_from(layout.leaves()).unwrap();
        layout.focus_pane(&c);
        layout.focus_pane(&b);
        let closed = layout.close(&b).unwrap();
        assert_eq!(closed.focus, c, "c was focused before b");
        // Closing a pane without focus leaves focus alone.
        assert_eq!(layout.close(&d).unwrap().focus, c);
        assert_eq!(layout.leaves(), vec![main, c]);
    }

    #[test]
    fn the_main_pane_is_never_closed() {
        let mut layout = four_panes();
        let main = layout.main_pane().unwrap().clone();
        let before = layout.clone();
        assert_eq!(layout.close(&main), Err(CloseRefused::Main));
        assert_eq!(layout, before);

        let mut shell = Layout::shell_tab(PaneContent::Choosing { dir: "/".into() });
        let only = shell.focused().clone();
        assert_eq!(shell.close(&only), Err(CloseRefused::LastPane));
    }

    #[test]
    fn focus_left_prefers_the_most_recent_neighbor() {
        // main and b stacked on the left, c the full height on the right.
        let mut layout = project();
        let main = layout.focused().clone();
        let c = split(&mut layout, SplitDir::Right);
        layout.focus_pane(&main);
        let b = split(&mut layout, SplitDir::Down);
        // Both main and b touch c's left edge; b was focused more recently.
        layout.focus_pane(&c);
        assert_eq!(layout.focus(Direction::Left), Some(b.clone()));
        assert_eq!(layout.focus(Direction::Up), Some(main.clone()));
        assert_eq!(layout.focus(Direction::Right), Some(c.clone()));
        // Now main is the more recent of the two.
        assert_eq!(layout.focus(Direction::Left), Some(main.clone()));
        // Nothing left of main.
        assert_eq!(layout.focus(Direction::Left), None);
        assert_eq!(layout.focused(), &main);
    }

    #[test]
    fn focus_next_and_previous_go_in_reading_order() {
        let mut layout = four_panes();
        let order = layout.leaves();
        layout.focus_pane(&order[3]);
        assert_eq!(layout.focus_next(), Some(order[0].clone()), "wraps");
        assert_eq!(layout.focus_previous(), Some(order[3].clone()));
        assert_eq!(layout.focus_previous(), Some(order[2].clone()));
        assert_eq!(project().focus_next(), None);
    }

    #[test]
    fn zoom_survives_focus_moves() {
        let mut layout = four_panes();
        let focused = layout.focused().clone();
        assert!(layout.zoom());
        assert_eq!(layout.zoomed(), Some(&focused));
        let next = layout.focus_next().unwrap();
        assert_eq!(layout.zoomed(), Some(&next), "the zoom follows focus");
        let left = layout.focus(Direction::Left).unwrap();
        assert_eq!(layout.zoomed(), Some(&left));
        assert!(layout.zoom());
        assert_eq!(layout.zoomed(), None, "zoom toggles");

        // A split or a close un-zooms.
        layout.zoom();
        split(&mut layout, SplitDir::Right);
        assert_eq!(layout.zoomed(), None);
        layout.zoom();
        let id = layout.focused().clone();
        layout.close(&id).unwrap();
        assert_eq!(layout.zoomed(), None);
        assert!(!project().zoom(), "one pane doesn't zoom");
    }

    #[test]
    fn arrange_runs_every_pane_command_but_the_hosts_own() {
        let mut layout = four_panes();
        let step = Step::By(2u16);
        let metrics = Metrics::cells();
        // A split and Close Pane are the host's to run.
        for (command, back) in [
            (PaneCommand::SplitRight, Arranged::Split(SplitDir::Right)),
            (PaneCommand::SplitDown, Arranged::Split(SplitDir::Down)),
            (PaneCommand::Close, Arranged::Close),
        ] {
            let before = layout.clone();
            assert_eq!(layout.arrange(command, step, Some(roomy()), &metrics), back);
            assert_eq!(layout, before, "{command:?} leaves the layout to the host");
        }
        // A focus move says where focus went.
        let from = layout.focused().clone();
        let Arranged::Focused { from: was, to } =
            layout.arrange(PaneCommand::FocusNext, step, Some(roomy()), &metrics)
        else {
            panic!("focus moved");
        };
        assert_eq!((was, &to), (from, layout.focused()));
        // The rest change the layout in place.
        assert_eq!(layout.arrange(PaneCommand::Zoom, step, Some(roomy()), &metrics), Arranged::InPlace);
        assert_eq!(layout.zoomed(), Some(&to));
        assert_eq!(layout.arrange(PaneCommand::Zoom, step, None, &metrics), Arranged::InPlace);
        assert_eq!(layout.zoomed(), None);
        // A resize with no area to measure moves nothing.
        let before = layout.clone();
        layout.arrange(PaneCommand::Resize(Direction::Left), step, None, &metrics);
        assert_eq!(layout, before);
        layout.check().unwrap();
    }

    #[test]
    fn equalize_sets_every_weight_to_one() {
        let mut layout = four_panes();
        split(&mut layout, SplitDir::Down);
        layout.resize(Direction::Right, Step::By(7), roomy(), &Metrics::cells());
        assert!(weights(layout.root()).iter().any(|w| *w != 1.0));
        layout.equalize();
        assert!(weights(layout.root()).iter().all(|w| *w == 1.0));
        layout.check().unwrap();
    }

    #[test]
    fn splitting_past_the_minimum_size_is_refused() {
        let metrics = Metrics::cells();
        let mut layout = project();
        // Main needs 40 columns and a session pane 20, plus the divider.
        let narrow = Rect::new(0, 0, 60, 20);
        let before = layout.clone();
        assert_eq!(
            layout.split(SplitDir::Right, "/".into(), narrow, &metrics),
            Err(SplitRefused::TooSmall)
        );
        assert_eq!(layout, before, "unchanged");
        assert!(layout.split(SplitDir::Right, "/".into(), Rect::new(0, 0, 61, 20), &metrics).is_ok());
        // 8 rows of main + 1 + 4 of a pane fit 13 rows, not 12.
        let mut layout = project();
        assert_eq!(
            layout.split(SplitDir::Down, "/".into(), Rect::new(0, 0, 80, 12), &metrics),
            Err(SplitRefused::TooSmall)
        );
        assert!(layout.split(SplitDir::Down, "/".into(), Rect::new(0, 0, 80, 13), &metrics).is_ok());
        assert_eq!(
            SplitRefused::TooSmall.to_string(),
            "No room to split: make the window bigger or close a pane"
        );

        // The same in points.
        let points = Metrics::points(Size::new(200.0, 100.0));
        let mut layout = project();
        let area = Rect::new(0.0, 0.0, 567.0, 400.0);
        assert_eq!(
            layout.split(SplitDir::Right, "/".into(), area, &points),
            Err(SplitRefused::TooSmall)
        );
        let area = Rect::new(0.0, 0.0, 568.0, 400.0);
        assert!(layout.split(SplitDir::Right, "/".into(), area, &points).is_ok());
    }

    #[test]
    fn the_seventeenth_pane_is_refused() {
        let metrics = Metrics::cells();
        let area = Rect::new(0, 0, 2000, 500);
        let mut layout = project();
        while layout.len() < MAX_PANES {
            layout.split(SplitDir::Right, "/".into(), area, &metrics).unwrap();
            layout.equalize();
        }
        assert!(!layout.pane_model().can_split);
        let before = layout.clone();
        assert_eq!(
            layout.split(SplitDir::Down, "/".into(), area, &metrics),
            Err(SplitRefused::TooMany)
        );
        assert_eq!(layout, before);
    }

    #[test]
    fn resize_moves_the_nearest_divider_on_its_axis() {
        let metrics = Metrics::cells();
        let area = Rect::new(0, 0, 101, 40);
        let mut layout = project();
        let main = layout.focused().clone();
        let a = split(&mut layout, SplitDir::Right);
        assert_eq!(layout.solve(area, &metrics).rect(&a).unwrap().w, 50);

        // a has no divider on its right, so Right moves its left one right.
        assert!(layout.resize(Direction::Right, Step::By(2), area, &metrics));
        assert_eq!(layout.solve(area, &metrics).rect(&a).unwrap().w, 48);
        assert!(layout.resize(Direction::Left, Step::By(4), area, &metrics));
        assert_eq!(layout.solve(area, &metrics).rect(&a).unwrap().w, 52);
        // No Column split above a: nothing to move up or down.
        assert!(!layout.resize(Direction::Up, Step::By(2), area, &metrics));

        // It stops at main's minimum (40 of 100).
        assert!(layout.resize(Direction::Left, Step::By(30), area, &metrics));
        assert_eq!(layout.solve(area, &metrics).rect(&main).unwrap().w, 40);
        assert!(!layout.resize(Direction::Left, Step::By(1), area, &metrics), "at the limit");
        // A share is a fraction of the split's length.
        assert!(layout.resize(Direction::Right, Step::Share(0.1), area, &metrics));
        assert_eq!(layout.solve(area, &metrics).rect(&main).unwrap().w, 50);
    }

    #[test]
    fn a_divider_drags_to_the_pointer_and_stops_at_the_minimums() {
        let metrics = Metrics::cells();
        let area = Rect::new(0, 0, 101, 40);
        let mut layout = project();
        let main = layout.focused().clone();
        split(&mut layout, SplitDir::Right);
        let divider = layout.solve(area, &metrics).dividers[0].path.clone();
        assert!(layout.drag(&divider, 70u16, area, &metrics));
        assert_eq!(layout.solve(area, &metrics).rect(&main).unwrap().w, 70);
        assert!(layout.drag(&divider, 95u16, area, &metrics));
        assert_eq!(layout.solve(area, &metrics).rect(&main).unwrap().w, 80, "the pane keeps 20");
        assert!(layout.equalize_split(&divider.split));
        assert_eq!(layout.solve(area, &metrics).rect(&main).unwrap().w, 50);
    }

    #[test]
    fn swap_trades_places_and_keeps_focus_and_weights() {
        let mut layout = project();
        let main = layout.focused().clone();
        let a = split(&mut layout, SplitDir::Right);
        layout.resize(Direction::Left, Step::By(10), roomy(), &Metrics::cells());
        let before = weights(layout.root());
        assert_eq!(layout.swap(Direction::Left), Some(main.clone()));
        assert_eq!(layout.leaves(), vec![a.clone(), main]);
        assert_eq!(layout.focused(), &a);
        assert_eq!(weights(layout.root()), before);
        assert_eq!(layout.swap(Direction::Left), None);
    }

    /// The tree in short: `main | [a / b]` is a row of main and a column.
    fn drawn(layout: &Layout, names: &[(&PaneId, &str)]) -> String {
        fn walk(node: &Node, names: &[(&PaneId, &str)], top: bool) -> String {
            match node {
                Node::Leaf(id) => names.iter().find(|(p, _)| *p == id).expect("a named pane").1.to_string(),
                Node::Split { axis, children } => {
                    let sep = if *axis == Axis::Row { " | " } else { " / " };
                    let inner = children.iter().map(|c| walk(&c.node, names, false)).collect::<Vec<_>>().join(sep);
                    if top { inner } else { format!("[{inner}]") }
                }
            }
        }
        walk(layout.root(), names, true)
    }

    #[test]
    fn a_pane_lands_on_each_side_of_another_or_trades_places_with_it() {
        use Direction::*;
        let layout = four_panes();
        let [main, b, c, d] = <[PaneId; 4]>::try_from(layout.leaves()).unwrap();
        let names = [(&main, "main"), (&b, "b"), (&c, "c"), (&d, "d")];
        assert_eq!(drawn(&layout, &names), "[main / b] | [c / d]");
        let metrics = Metrics::cells();
        for (id, onto, place, after) in [
            (&d, &main, Place::Beside(Left), "[[d | main] / b] | c"),
            (&d, &main, Place::Beside(Right), "[[main | d] / b] | c"),
            (&d, &main, Place::Beside(Up), "[d / main / b] | c"),
            (&d, &main, Place::Beside(Down), "[main / d / b] | c"),
            (&d, &main, Place::Swap, "[d / b] | [c / main]"),
            // The column it leaves collapses, and joins the row it is in.
            (&d, &c, Place::Beside(Right), "[main / b] | c | d"),
            (&d, &c, Place::Beside(Up), "[main / b] | [d / c]"),
            (&d, &c, Place::Swap, "[main / b] | [d / c]"),
            // The main pane moves as any other.
            (&main, &d, Place::Beside(Left), "b | [c / [main | d]]"),
            (&main, &d, Place::Beside(Down), "b | [c / d / main]"),
            (&main, &b, Place::Swap, "[b / main] | [c / d]"),
        ] {
            let mut moved = layout.clone();
            moved.land(id, onto, place, roomy(), &metrics).unwrap();
            assert_eq!(drawn(&moved, &names), after, "{place:?}");
            assert_eq!(moved.focused(), id, "{after}: the moved pane has the focus");
            assert!(moved.panes().eq(layout.panes()), "{after}: each shows what it did");
            moved.check().unwrap();
        }
    }

    #[test]
    fn a_moved_pane_takes_half_and_leaves_its_share_to_its_siblings() {
        let mut layout = project();
        let main = layout.focused().clone();
        let a = split(&mut layout, SplitDir::Right);
        let b = split(&mut layout, SplitDir::Right);
        // main 1, a 0.5, b 0.5: b goes to main's left.
        layout.land(&b, &main, Place::Beside(Direction::Left), roomy(), &Metrics::cells()).unwrap();
        assert_eq!(layout.leaves(), [b.clone(), main.clone(), a.clone()]);
        assert_eq!(weights(layout.root()), [0.5, 0.5, 0.5]);
        // A swap leaves the shares with the places.
        layout.resize(Direction::Right, Step::By(30), roomy(), &Metrics::cells());
        let before = weights(layout.root());
        layout.land(&b, &a, Place::Swap, roomy(), &Metrics::cells()).unwrap();
        assert_eq!(layout.leaves(), [a.clone(), main.clone(), b.clone()]);
        assert_eq!(weights(layout.root()), before);

        // Back and forth for as long as anyone likes.
        for _ in 0..200 {
            for (onto, side) in [(&main, Direction::Up), (&a, Direction::Right)] {
                layout.land(&b, onto, Place::Beside(side), roomy(), &Metrics::cells()).unwrap();
                layout.check().unwrap();
            }
        }
    }

    #[test]
    fn a_move_to_where_the_pane_is_changes_nothing() {
        let mut layout = project();
        let main = layout.focused().clone();
        let a = split(&mut layout, SplitDir::Right);
        layout.resize(Direction::Left, Step::By(10), roomy(), &Metrics::cells());
        let before = layout.clone();
        let mut refused = |id: &PaneId, onto: &PaneId, place| {
            let why = layout.land(id, onto, place, roomy(), &Metrics::cells()).unwrap_err();
            assert_eq!(layout, before, "{place:?}");
            why
        };
        assert_eq!(refused(&a, &a, Place::Swap), MoveRefused::InPlace);
        assert_eq!(refused(&a, &main, Place::Beside(Direction::Right)), MoveRefused::InPlace);
        assert_eq!(refused(&main, &a, Place::Beside(Direction::Left)), MoveRefused::InPlace);
        let gone = PaneId::parse("zzzzzzzz").unwrap();
        assert_eq!(refused(&gone, &a, Place::Swap), MoveRefused::Unknown);
        assert_eq!(refused(&a, &gone, Place::Swap), MoveRefused::Unknown);
    }

    #[test]
    fn a_move_without_room_is_refused() {
        // main 40 wide at least, a and b 20; main 8 high, the others 4.
        let mut layout = project();
        let main = layout.focused().clone();
        let a = split(&mut layout, SplitDir::Right);
        let b = split(&mut layout, SplitDir::Down);
        let metrics = Metrics::cells();
        let before = layout.clone();
        let narrow = Rect::new(0, 0, 61, 40);
        assert_eq!(
            layout.land(&b, &a, Place::Beside(Direction::Right), narrow, &metrics),
            Err(MoveRefused::TooSmall),
            "three side by side need 82"
        );
        assert_eq!(layout, before);
        assert!(layout.clone().land(&b, &a, Place::Beside(Direction::Right), Rect::new(0, 0, 82, 40), &metrics).is_ok());
        // Trading places can take more room too: main over a, 13 high.
        let low = Rect::new(0, 0, 100, 12);
        assert!(layout.solve(low, &metrics).panes.len() == 3);
        assert_eq!(layout.land(&main, &a, Place::Swap, low, &metrics), Err(MoveRefused::TooSmall));
        assert!(layout.land(&main, &a, Place::Swap, Rect::new(0, 0, 100, 13), &metrics).is_ok());
    }

    #[test]
    fn a_move_unzooms_and_leaves_the_rules_for_closing() {
        let mut layout = four_panes();
        let main = layout.main_pane().unwrap().clone();
        let last = layout.leaves()[3].clone();
        layout.zoom();
        layout.land(&main, &last, Place::Beside(Direction::Down), roomy(), &Metrics::cells()).unwrap();
        assert_eq!(layout.zoomed(), None);
        assert_eq!(layout.close(&main), Err(CloseRefused::Main));
        assert!(layout.close(&last).is_ok());
    }

    #[test]
    fn only_a_choosing_pane_loads() {
        let mut layout = project();
        let main = layout.focused().clone();
        let a = split(&mut layout, SplitDir::Right);
        let launch = PaneLaunch {
            kind: LaunchKind::Shell,
            dir: "/src/api".into(),
        };
        assert_eq!(layout.load(&main, launch.clone()), Err(LoadRefused::NotChoosing));
        assert_eq!(layout.load(&a, launch.clone()), Ok(()));
        assert_eq!(layout.pane(&a), Some(&PaneContent::Session(launch.clone())));
        assert_eq!(layout.load(&a, launch), Err(LoadRefused::NotChoosing));
        let model = layout.pane_model();
        assert!(model.focused_is_session && model.can_split && !model.zoomed);
        assert_eq!(model.count, 2);
    }

    #[test]
    fn an_adopted_pane_halves_the_largest_one_and_leaves_focus_alone() {
        let shell = || PaneContent::Session(PaneLaunch { kind: LaunchKind::Shell, dir: "/src".into() });
        let id = |n: usize| PaneId::parse(&format!("aaaaaa{}a", (b'a' + n as u8) as char)).unwrap();
        let mut layout = Layout::project();
        let main = layout.main_pane().unwrap().clone();
        assert!(!layout.adopt(&id(0), PaneContent::Main), "a page keeps its one main pane");
        assert!(layout.adopt(&id(0), shell()));
        assert_eq!(layout.leaves(), [main.clone(), id(0)], "beside the main pane");
        assert_eq!(layout.focused(), &main);
        assert!(!layout.adopt(&id(0), shell()), "never twice");
        // Equal halves: the main pane keeps its size, and a tall half stacks.
        layout.zoom();
        assert!(layout.adopt(&id(1), shell()));
        assert_eq!(layout.leaves(), [main.clone(), id(0), id(1)]);
        let Node::Split { axis: Axis::Row, children } = layout.root() else { panic!("{layout:?}") };
        assert!(matches!(&children[1].node, Node::Split { axis: Axis::Column, .. }));
        assert_eq!((layout.focused(), layout.zoomed()), (&main, Some(&main)));
        for n in 2..MAX_PANES - 1 {
            assert!(layout.adopt(&id(n), shell()));
            layout.check().unwrap();
        }
        assert_eq!(layout.len(), MAX_PANES);
        let full = layout.clone();
        assert!(!layout.adopt(&PaneId::parse("zzzzzzzz").unwrap(), shell()));
        assert_eq!(layout, full);
    }

    #[test]
    fn check_rejects_a_broken_tree() {
        let layout = four_panes();
        let ok = |root: Node| {
            Layout {
                root,
                ..layout.clone()
            }
            .check()
        };
        let leaves = layout.leaves();
        let leaf = |i: usize| Child::new(Node::Leaf(leaves[i].clone()), 1.0);
        // A split of one child.
        let one = Node::Split {
            axis: Axis::Row,
            children: vec![
                Child::new(Node::Split { axis: Axis::Column, children: vec![leaf(0)] }, 1.0),
                leaf(1),
                leaf(2),
                leaf(3),
            ],
        };
        assert!(ok(one).is_err());
        // A row in a row.
        let nested = Node::Split {
            axis: Axis::Row,
            children: vec![
                Child::new(Node::Split { axis: Axis::Row, children: vec![leaf(0), leaf(1)] }, 1.0),
                leaf(2),
                leaf(3),
            ],
        };
        assert!(ok(nested).is_err());
        // A zero weight.
        let mut zero = Node::Split {
            axis: Axis::Row,
            children: vec![leaf(0), leaf(1), leaf(2), leaf(3)],
        };
        assert!(ok(zero.clone()).is_ok());
        if let Node::Split { children, .. } = &mut zero {
            children[1].weight = 0.0;
        }
        assert!(ok(zero).is_err());
        // A pane missing from the tree.
        let missing = Node::Split {
            axis: Axis::Row,
            children: vec![leaf(0), leaf(1), leaf(2)],
        };
        assert!(ok(missing).is_err());
        // A shell tab with a main pane.
        assert!(Layout { tab: TabKind::Shell, ..layout.clone() }.check().is_err());
    }
}
