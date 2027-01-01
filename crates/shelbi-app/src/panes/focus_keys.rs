//! Ctrl+H, J, K and L: moving focus between the panes, with the sidebar as
//! the leftmost place (`ctrl-hjkl-panes`). The decision is here so the TUI
//! and the desktop app make the same one; each carries it out on its own
//! sidebar, panes and terminals.
//!
//! - **Ctrl+H** focuses the pane on the left; with none, the sidebar (or,
//!   while a review or workspace is open, its panel, which stands in the
//!   sidebar's column).
//! - **Ctrl+L** focuses the pane on the right; with none, focus stays. From
//!   the sidebar it returns to the pane that last had focus.
//! - **Ctrl+J / Ctrl+K** focus the pane below / above, but only while the
//!   focused pane has a pane above or below it. Otherwise the key is the
//!   program's, as it always was: Ctrl+J is a new line in Claude Code and
//!   Enter in a shell, Ctrl+K clears to the end of the line. Between stacked
//!   panes Shelbi takes both keys, even at the end of the stack, so a Ctrl+J
//!   pressed once too often in the bottom pane never runs a shell's
//!   half-typed command. From the sidebar they do what they did before.
//!
//! Moves follow [`Layout::neighbour`] (the same as the Focus Pane commands
//! and the Alt / arrow chords): the touching pane, the most recently
//! focused when several touch. A tab that never split is one main pane, so
//! there Ctrl+H and Ctrl+L step between the sidebar and the main area as
//! they always did, and Ctrl+J and Ctrl+K are never taken.
//!
//! A shell tab ([`TabKind::Shell`], the desktop app's) shows no project, so
//! it has no sidebar: nothing is to the left of its leftmost pane. There
//! Ctrl+H and Ctrl+L go by Ctrl+J and Ctrl+K's rule on their own axis
//! ([`beside`]): Shelbi's only while the focused pane has a pane to its left
//! or right, then even at the edge, else the shell's.

use shelbi_state::keymap::GlobalAction;

use super::{Direction, Layout, PaneId, TabKind};

/// Where a focus key sends the keyboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusStep {
    /// To this pane: a neighbor, or from the sidebar the pane that last had
    /// focus.
    Pane(PaneId),
    /// To the sidebar's column (the sidebar, or the panel standing in it).
    Column,
    /// Shelbi takes the key and focus stays where it is.
    Stay,
    /// Not Shelbi's: the key goes on to what has focus (the program, the
    /// sidebar's own keys) as if Shelbi had no binding for it.
    Pass,
}

/// The direction a global focus action moves in: Ctrl+H, J, K and L's
/// actions; `None` for every other.
pub fn direction(action: GlobalAction) -> Option<Direction> {
    match action {
        GlobalAction::FocusSidebar => Some(Direction::Left),
        GlobalAction::FocusMain => Some(Direction::Right),
        GlobalAction::FocusBelow => Some(Direction::Down),
        GlobalAction::FocusAbove => Some(Direction::Up),
        GlobalAction::Quit
        | GlobalAction::ZenToggle
        | GlobalAction::OpenPalette
        | GlobalAction::SwitchProvider
        | GlobalAction::NextTab
        | GlobalAction::PreviousTab
        | GlobalAction::Print => None,
    }
}

/// Where a focus key in `dir` goes, from the sidebar's column (`in_column`)
/// or from the layout's focused pane. A shell tab has no column, so
/// `in_column` says nothing there.
pub fn step(layout: &Layout, in_column: bool, dir: Direction) -> FocusStep {
    let has_column = layout.tab() == TabKind::Project;
    if in_column && has_column {
        return match dir {
            Direction::Left => FocusStep::Column,
            Direction::Right => FocusStep::Pane(layout.focused().clone()),
            Direction::Up | Direction::Down => FocusStep::Pass,
        };
    }
    let ours = match dir {
        Direction::Up | Direction::Down => stacked(layout),
        Direction::Left | Direction::Right => has_column || beside(layout),
    };
    if !ours {
        return FocusStep::Pass;
    }
    match (layout.neighbour(dir), dir) {
        (Some(next), _) => FocusStep::Pane(next),
        (None, Direction::Left) if has_column => FocusStep::Column,
        (None, _) => FocusStep::Stay,
    }
}

/// Whether the focused pane has a pane above or below it: then Ctrl+J and
/// Ctrl+K are Shelbi's.
pub fn stacked(layout: &Layout) -> bool {
    layout.neighbour(Direction::Up).is_some() || layout.neighbour(Direction::Down).is_some()
}

/// Whether the focused pane has a pane to its left or right: then, in a
/// shell tab, Ctrl+H and Ctrl+L are Shelbi's.
pub fn beside(layout: &Layout) -> bool {
    layout.neighbour(Direction::Left).is_some() || layout.neighbour(Direction::Right).is_some()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::panes::{Metrics, PaneContent, Rect, SplitDir};

    fn split(layout: &mut Layout, how: SplitDir) -> PaneId {
        layout
            .split(how, PathBuf::from("/src/api"), Rect::new(0, 0, 400, 120), &Metrics::cells())
            .expect("room to split")
    }

    /// A shell tab of one pane.
    fn shell_tab() -> Layout {
        Layout::shell_tab(PaneContent::Choosing { dir: "/Users/me".into() })
    }

    /// The task's drawing: the main pane A on the left, B over C on the
    /// right. Focus ends on C.
    ///
    /// ```text
    /// ┌─────────┬─────┬─────┐
    /// │         │     │  B  │
    /// │ sidebar │  A  ├─────┤
    /// │         │     │  C  │
    /// └─────────┴─────┴─────┘
    /// ```
    fn drawing() -> (Layout, PaneId, PaneId, PaneId) {
        let mut layout = Layout::project();
        let a = layout.focused().clone();
        let b = split(&mut layout, SplitDir::Right);
        let c = split(&mut layout, SplitDir::Down);
        (layout, a, b, c)
    }

    /// Carry out `step` as a client does: a pane step focuses it.
    fn go(layout: &mut Layout, step: &FocusStep) {
        if let FocusStep::Pane(id) = step {
            assert!(layout.focus_pane(id));
        }
    }

    #[test]
    fn each_move_in_the_drawing_lands_where_it_says() {
        let (mut l, a, b, c) = drawing();
        assert_eq!(l.focused(), &c);
        // From C: Ctrl+K to B, Ctrl+H to A.
        assert_eq!(step(&l, false, Direction::Up), FocusStep::Pane(b.clone()));
        assert_eq!(step(&l, false, Direction::Left), FocusStep::Pane(a.clone()));
        // From A: Ctrl+H to the sidebar; Ctrl+L to the more recent of B and
        // C, C here.
        l.focus_pane(&a);
        assert_eq!(step(&l, false, Direction::Left), FocusStep::Column);
        assert_eq!(step(&l, false, Direction::Right), FocusStep::Pane(c.clone()));
        // Once B was focused last, B.
        l.focus_pane(&b);
        l.focus_pane(&a);
        assert_eq!(step(&l, false, Direction::Right), FocusStep::Pane(b.clone()));
        // From the sidebar: Ctrl+L to the pane last focused.
        assert_eq!(step(&l, true, Direction::Right), FocusStep::Pane(a.clone()));
        l.focus_pane(&c);
        assert_eq!(step(&l, true, Direction::Right), FocusStep::Pane(c.clone()));
        // And Ctrl+H stays on the sidebar.
        assert_eq!(step(&l, true, Direction::Left), FocusStep::Column);
    }

    #[test]
    fn the_right_edge_keeps_focus() {
        let (mut l, _, b, c) = drawing();
        assert_eq!(step(&l, false, Direction::Right), FocusStep::Stay);
        l.focus_pane(&b);
        assert_eq!(step(&l, false, Direction::Right), FocusStep::Stay);
        assert_eq!(step(&l, false, Direction::Down), FocusStep::Pane(c));
    }

    #[test]
    fn the_vertical_keys_are_the_programs_without_a_pane_above_or_below() {
        // One pane.
        let l = Layout::project();
        for dir in [Direction::Up, Direction::Down] {
            assert_eq!(step(&l, false, dir), FocusStep::Pass, "{dir:?}");
        }
        assert_eq!(step(&l, false, Direction::Left), FocusStep::Column, "as before");
        assert_eq!(step(&l, false, Direction::Right), FocusStep::Stay, "as before");
        assert_eq!(step(&l, true, Direction::Right), FocusStep::Pane(l.focused().clone()));
        // Side by side only, from either pane.
        let mut l = Layout::project();
        let main = l.focused().clone();
        split(&mut l, SplitDir::Right);
        for at in [l.focused().clone(), main] {
            l.focus_pane(&at);
            assert!(!stacked(&l));
            for dir in [Direction::Up, Direction::Down] {
                assert_eq!(step(&l, false, dir), FocusStep::Pass, "{dir:?}");
            }
        }
        // In the drawing, A has none above or below it.
        let (mut l, a, _, _) = drawing();
        l.focus_pane(&a);
        assert_eq!(step(&l, false, Direction::Down), FocusStep::Pass);
    }

    #[test]
    fn between_stacked_panes_the_ends_of_the_stack_swallow_the_key() {
        let (mut l, _, b, c) = drawing();
        // C is the bottom pane: Ctrl+J does nothing and sends nothing.
        assert_eq!(step(&l, false, Direction::Down), FocusStep::Stay);
        // B is the top pane: so does Ctrl+K.
        l.focus_pane(&b);
        assert_eq!(step(&l, false, Direction::Up), FocusStep::Stay);
        assert_eq!(step(&l, false, Direction::Down), FocusStep::Pane(c));
    }

    #[test]
    fn from_the_sidebar_the_vertical_keys_do_what_they_did() {
        let (l, ..) = drawing();
        for dir in [Direction::Up, Direction::Down] {
            assert_eq!(step(&l, true, dir), FocusStep::Pass, "{dir:?}");
        }
    }

    #[test]
    fn a_zoomed_pane_moves_as_the_pane_chords_do() {
        let (mut l, a, b, _) = drawing();
        l.zoom();
        let up = step(&l, false, Direction::Up);
        assert_eq!(up, FocusStep::Pane(b.clone()), "the same neighbor as unzoomed");
        go(&mut l, &up);
        assert_eq!(l.zoomed(), Some(&b), "the zoom follows focus, as with Alt+k");
        assert_eq!(step(&l, false, Direction::Left), FocusStep::Pane(a));
    }

    #[test]
    fn a_walk_from_the_sidebar_and_back() {
        let (mut l, a, b, c) = drawing();
        // From C, Ctrl+H twice reaches the sidebar through A.
        let first = step(&l, false, Direction::Left);
        assert_eq!(first, FocusStep::Pane(a.clone()));
        go(&mut l, &first);
        assert_eq!(step(&l, false, Direction::Left), FocusStep::Column);
        // Ctrl+L from the sidebar lands on A (the pane last focused), and
        // once more on C (the more recent of B and C).
        let back = step(&l, true, Direction::Right);
        assert_eq!(back, FocusStep::Pane(a));
        go(&mut l, &back);
        let right = step(&l, false, Direction::Right);
        assert_eq!(right, FocusStep::Pane(c));
        go(&mut l, &right);
        assert_eq!(step(&l, false, Direction::Up), FocusStep::Pane(b));
    }

    /// Every direction, with what each does from the focused pane.
    fn steps(l: &Layout) -> [FocusStep; 4] {
        // A shell tab has no column: saying the keys are in one is no news.
        [Direction::Left, Direction::Down, Direction::Up, Direction::Right].map(|dir| {
            let step = step(l, false, dir);
            assert_eq!(step, super::step(l, true, dir), "{dir:?}");
            assert_ne!(step, FocusStep::Column, "{dir:?}: no sidebar to go to");
            step
        })
    }

    #[test]
    fn an_unsplit_shell_tab_leaves_all_four_to_the_shell() {
        let l = shell_tab();
        assert_eq!(steps(&l), [FocusStep::Pass, FocusStep::Pass, FocusStep::Pass, FocusStep::Pass]);
    }

    #[test]
    fn a_shell_tabs_panes_side_by_side_take_left_and_right_alone() {
        let mut l = shell_tab();
        let a = l.focused().clone();
        let b = split(&mut l, SplitDir::Right);
        let pane = |id: &PaneId| FocusStep::Pane(id.clone());
        // H, J, K, L from each: the edge keeps the key, the sides are the
        // shell's.
        assert_eq!(steps(&l), [pane(&a), FocusStep::Pass, FocusStep::Pass, FocusStep::Stay]);
        l.focus_pane(&a);
        assert_eq!(steps(&l), [FocusStep::Stay, FocusStep::Pass, FocusStep::Pass, pane(&b)]);
    }

    #[test]
    fn a_shell_tabs_stacked_panes_take_up_and_down_alone() {
        let mut l = shell_tab();
        let a = l.focused().clone();
        let b = split(&mut l, SplitDir::Down);
        let pane = |id: &PaneId| FocusStep::Pane(id.clone());
        assert_eq!(steps(&l), [FocusStep::Pass, FocusStep::Stay, pane(&a), FocusStep::Pass]);
        l.focus_pane(&a);
        assert_eq!(steps(&l), [FocusStep::Pass, pane(&b), FocusStep::Stay, FocusStep::Pass]);
    }

    /// "Beside it" is the focused pane's own: A over a row of B and C.
    #[test]
    fn a_shell_tab_split_both_ways_goes_by_the_focused_pane() {
        let mut l = shell_tab();
        let a = l.focused().clone();
        let b = split(&mut l, SplitDir::Down);
        let c = split(&mut l, SplitDir::Right);
        let pane = |id: &PaneId| FocusStep::Pane(id.clone());
        assert_eq!(steps(&l), [pane(&b), FocusStep::Stay, pane(&a), FocusStep::Stay]);
        l.focus_pane(&b);
        assert_eq!(steps(&l), [FocusStep::Stay, FocusStep::Stay, pane(&a), pane(&c)]);
        l.focus_pane(&a);
        assert_eq!(steps(&l), [FocusStep::Pass, pane(&b), FocusStep::Stay, FocusStep::Pass], "none beside A");
    }

    #[test]
    fn only_the_four_focus_actions_have_a_direction() {
        assert_eq!(direction(GlobalAction::FocusSidebar), Some(Direction::Left));
        assert_eq!(direction(GlobalAction::FocusMain), Some(Direction::Right));
        assert_eq!(direction(GlobalAction::FocusBelow), Some(Direction::Down));
        assert_eq!(direction(GlobalAction::FocusAbove), Some(Direction::Up));
        assert_eq!(direction(GlobalAction::OpenPalette), None);
    }
}
