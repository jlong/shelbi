//! The pane commands (`Plans/split-panes.md` 3.1): what the registry's
//! `CommandKind::Pane` carries, and what each client's pane host runs, from
//! the palette, a menu or a key.
//!
//! One enum for every way in: the TUI's `pane` keymap actions map onto it
//! ([`PaneCommand::from`]), the desktop's pane chords name it, and the
//! registry lists it with its id, title and gating here. Each client's host
//! then calls the shared [`super::Layout`] operation.

use shelbi_state::keymap::PaneAction;

use super::{Direction, PaneModel};

/// A split-pane command. Matched exhaustively in `shelbi-app` and in both
/// clients' pane hosts, with no wildcard arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneCommand {
    /// Split Right: a new pane beside the focused one.
    SplitRight,
    /// Split Down: a new pane below the focused one.
    SplitDown,
    /// Close Pane: end the focused session pane's session and close it.
    Close,
    /// Focus the neighbor that way.
    Focus(Direction),
    /// Focus the next pane, in reading order.
    FocusNext,
    /// Focus the previous pane, in reading order.
    FocusPrevious,
    /// Move the focused pane's nearest divider on that axis, that way.
    Resize(Direction),
    /// Trade places with the neighbor that way.
    Swap(Direction),
    /// Zoom the focused pane to the whole tab, or back.
    Zoom,
    /// Give every pane the same share.
    Equalize,
}

/// The registry ids' prefix: every pane command is `pane:<name>`.
const PREFIX: &str = "pane:";

const DIRECTIONS: [Direction; 4] = [Direction::Left, Direction::Right, Direction::Up, Direction::Down];

impl PaneCommand {
    /// Every pane command, in the order the palette lists them and the
    /// Window ▸ Panes submenu groups them: split, close, zoom and equalize,
    /// then the focus, resize and swap groups.
    pub fn all() -> Vec<PaneCommand> {
        let mut out = vec![
            PaneCommand::SplitRight,
            PaneCommand::SplitDown,
            PaneCommand::Close,
            PaneCommand::Zoom,
            PaneCommand::Equalize,
        ];
        out.extend(DIRECTIONS.map(PaneCommand::Focus));
        out.extend([PaneCommand::FocusNext, PaneCommand::FocusPrevious]);
        out.extend(DIRECTIONS.map(PaneCommand::Resize));
        out.extend(DIRECTIONS.map(PaneCommand::Swap));
        out
    }

    /// The registry id (`pane:split-right`, `pane:focus-left` ...).
    pub fn id(self) -> String {
        let dir = |d: Direction| match d {
            Direction::Left => "left",
            Direction::Right => "right",
            Direction::Up => "up",
            Direction::Down => "down",
        };
        let name = match self {
            PaneCommand::SplitRight => "split-right".to_string(),
            PaneCommand::SplitDown => "split-down".to_string(),
            PaneCommand::Close => "close".to_string(),
            PaneCommand::Focus(d) => format!("focus-{}", dir(d)),
            PaneCommand::FocusNext => "focus-next".to_string(),
            PaneCommand::FocusPrevious => "focus-previous".to_string(),
            PaneCommand::Resize(d) => format!("resize-{}", dir(d)),
            PaneCommand::Swap(d) => format!("swap-{}", dir(d)),
            PaneCommand::Zoom => "zoom".to_string(),
            PaneCommand::Equalize => "equalize".to_string(),
        };
        format!("{PREFIX}{name}")
    }

    /// The command with registry id `id`, the inverse of [`Self::id`].
    pub fn from_id(id: &str) -> Option<PaneCommand> {
        id.strip_prefix(PREFIX)?;
        PaneCommand::all().into_iter().find(|c| c.id() == id)
    }

    /// The palette's title. Zoom Pane reads Unzoom Pane while a pane is
    /// zoomed.
    pub fn title(self, zoomed: bool) -> String {
        let dir = |d: Direction| match d {
            Direction::Left => "Left",
            Direction::Right => "Right",
            Direction::Up => "Up",
            Direction::Down => "Down",
        };
        match self {
            PaneCommand::SplitRight => "Split Right".to_string(),
            PaneCommand::SplitDown => "Split Down".to_string(),
            PaneCommand::Close => "Close Pane".to_string(),
            PaneCommand::Focus(d) => format!("Focus Pane {}", dir(d)),
            PaneCommand::FocusNext => "Focus Next Pane".to_string(),
            PaneCommand::FocusPrevious => "Focus Previous Pane".to_string(),
            PaneCommand::Resize(d) => format!("Resize Pane {}", dir(d)),
            PaneCommand::Swap(d) => format!("Swap Pane {}", dir(d)),
            PaneCommand::Zoom if zoomed => "Unzoom Pane".to_string(),
            PaneCommand::Zoom => "Zoom Pane".to_string(),
            PaneCommand::Equalize => "Equalize Panes".to_string(),
        }
    }

    /// The line under the title in the palette.
    pub fn subtitle(self, zoomed: bool) -> String {
        let toward = |d: Direction| match d {
            Direction::Left => "on the left",
            Direction::Right => "on the right",
            Direction::Up => "above",
            Direction::Down => "below",
        };
        let way = |d: Direction| match d {
            Direction::Left => "left",
            Direction::Right => "right",
            Direction::Up => "up",
            Direction::Down => "down",
        };
        match self {
            PaneCommand::SplitRight => "Open a pane beside this one".to_string(),
            PaneCommand::SplitDown => "Open a pane below this one".to_string(),
            PaneCommand::Close => "End this pane's session and close it".to_string(),
            PaneCommand::Focus(d) => format!("Move to the pane {}", toward(d)),
            PaneCommand::FocusNext => "Move to the next pane".to_string(),
            PaneCommand::FocusPrevious => "Move to the previous pane".to_string(),
            PaneCommand::Resize(d) => format!("Move this pane's edge {}", way(d)),
            PaneCommand::Swap(d) => format!("Trade places with the pane {}", toward(d)),
            PaneCommand::Zoom if zoomed => "Show every pane again".to_string(),
            PaneCommand::Zoom => "Give this pane the whole tab".to_string(),
            PaneCommand::Equalize => "Give every pane the same space".to_string(),
        }
    }

    /// Whether the registry lists it for a tab with `panes` (plan 3.1): a
    /// split while another pane fits, Close Pane while a session pane has
    /// focus, and the rest while the tab has two panes or more.
    pub fn listed(self, panes: &PaneModel) -> bool {
        match self {
            PaneCommand::SplitRight | PaneCommand::SplitDown => panes.can_split,
            PaneCommand::Close => panes.focused_is_session,
            PaneCommand::Focus(_)
            | PaneCommand::FocusNext
            | PaneCommand::FocusPrevious
            | PaneCommand::Resize(_)
            | PaneCommand::Swap(_)
            | PaneCommand::Zoom
            | PaneCommand::Equalize => panes.count >= 2,
        }
    }

    /// Whether the palette waits for a query before listing it: the resize
    /// and swap groups, which keys and the mouse do better.
    pub fn hidden_until_query(self) -> bool {
        match self {
            PaneCommand::Resize(_) | PaneCommand::Swap(_) => true,
            PaneCommand::SplitRight
            | PaneCommand::SplitDown
            | PaneCommand::Close
            | PaneCommand::Focus(_)
            | PaneCommand::FocusNext
            | PaneCommand::FocusPrevious
            | PaneCommand::Zoom
            | PaneCommand::Equalize => false,
        }
    }
}

/// The TUI's `pane` keymap actions are the same commands, one to one.
impl From<PaneAction> for PaneCommand {
    fn from(action: PaneAction) -> Self {
        match action {
            PaneAction::SplitRight => PaneCommand::SplitRight,
            PaneAction::SplitDown => PaneCommand::SplitDown,
            PaneAction::Close => PaneCommand::Close,
            PaneAction::FocusLeft => PaneCommand::Focus(Direction::Left),
            PaneAction::FocusDown => PaneCommand::Focus(Direction::Down),
            PaneAction::FocusUp => PaneCommand::Focus(Direction::Up),
            PaneAction::FocusRight => PaneCommand::Focus(Direction::Right),
            PaneAction::FocusNext => PaneCommand::FocusNext,
            PaneAction::FocusPrevious => PaneCommand::FocusPrevious,
            PaneAction::ResizeLeft => PaneCommand::Resize(Direction::Left),
            PaneAction::ResizeDown => PaneCommand::Resize(Direction::Down),
            PaneAction::ResizeUp => PaneCommand::Resize(Direction::Up),
            PaneAction::ResizeRight => PaneCommand::Resize(Direction::Right),
            PaneAction::SwapLeft => PaneCommand::Swap(Direction::Left),
            PaneAction::SwapDown => PaneCommand::Swap(Direction::Down),
            PaneAction::SwapUp => PaneCommand::Swap(Direction::Up),
            PaneAction::SwapRight => PaneCommand::Swap(Direction::Right),
            PaneAction::Zoom => PaneCommand::Zoom,
            PaneAction::Equalize => PaneCommand::Equalize,
        }
    }
}

/// The keymap action a command is bound through in the TUI: the inverse of
/// [`PaneCommand::from`], for its key hints.
impl From<PaneCommand> for PaneAction {
    fn from(command: PaneCommand) -> Self {
        match command {
            PaneCommand::SplitRight => PaneAction::SplitRight,
            PaneCommand::SplitDown => PaneAction::SplitDown,
            PaneCommand::Close => PaneAction::Close,
            PaneCommand::Focus(Direction::Left) => PaneAction::FocusLeft,
            PaneCommand::Focus(Direction::Down) => PaneAction::FocusDown,
            PaneCommand::Focus(Direction::Up) => PaneAction::FocusUp,
            PaneCommand::Focus(Direction::Right) => PaneAction::FocusRight,
            PaneCommand::FocusNext => PaneAction::FocusNext,
            PaneCommand::FocusPrevious => PaneAction::FocusPrevious,
            PaneCommand::Resize(Direction::Left) => PaneAction::ResizeLeft,
            PaneCommand::Resize(Direction::Down) => PaneAction::ResizeDown,
            PaneCommand::Resize(Direction::Up) => PaneAction::ResizeUp,
            PaneCommand::Resize(Direction::Right) => PaneAction::ResizeRight,
            PaneCommand::Swap(Direction::Left) => PaneAction::SwapLeft,
            PaneCommand::Swap(Direction::Down) => PaneAction::SwapDown,
            PaneCommand::Swap(Direction::Up) => PaneAction::SwapUp,
            PaneCommand::Swap(Direction::Right) => PaneAction::SwapRight,
            PaneCommand::Zoom => PaneAction::Zoom,
            PaneCommand::Equalize => PaneAction::Equalize,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_pane_command_round_trips_its_id() {
        let all = PaneCommand::all();
        assert_eq!(all.len(), 19, "plan 3.1's nineteen commands");
        let ids: HashSet<String> = all.iter().map(|c| c.id()).collect();
        assert_eq!(ids.len(), all.len(), "ids are unique");
        for c in all {
            assert!(c.id().starts_with("pane:"), "{c:?}");
            assert_eq!(PaneCommand::from_id(&c.id()), Some(c), "{}", c.id());
            assert_eq!(PaneCommand::from(PaneAction::from(c)), c);
        }
        assert_eq!(PaneCommand::from_id("pane:"), None);
        assert_eq!(PaneCommand::from_id("pane:focus-sideways"), None);
        assert_eq!(PaneCommand::from_id("action:zoom"), None);
    }

    #[test]
    fn every_keymap_action_is_a_command() {
        use shelbi_state::keymap::Action;
        let actions: Vec<PaneAction> = Action::all()
            .filter_map(|a| match a {
                Action::Pane(p) => Some(p),
                _ => None,
            })
            .collect();
        assert_eq!(actions.len(), PaneCommand::all().len());
        for a in actions {
            assert_eq!(PaneAction::from(PaneCommand::from(a)), a);
        }
    }

    #[test]
    fn zoom_reads_unzoom_while_zoomed() {
        assert_eq!(PaneCommand::Zoom.title(false), "Zoom Pane");
        assert_eq!(PaneCommand::Zoom.title(true), "Unzoom Pane");
        assert_eq!(PaneCommand::Focus(Direction::Up).title(false), "Focus Pane Up");
        assert_eq!(PaneCommand::Equalize.title(true), "Equalize Panes");
    }
}
