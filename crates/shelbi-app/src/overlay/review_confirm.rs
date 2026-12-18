//! The "Load for review" dialog's state machine.
//!
//! Choosing a queued review task (the palette's `review:<id>`, a Queued for
//! Review sidebar row) asks which review slot to load it onto. One dialog,
//! several shapes:
//!
//! - **0 slots**, informational: "No review workspace is configured." (or the
//!   host's own line). Any key dismisses.
//! - **1 slot**, a yes/no confirm: "Load onto review workspace `review`?"
//!   with `[ Load ]` / `[ Cancel ]`. When the slot is serving another issue it
//!   names what goes back to the queue, and the button reads `[ Bump ]`.
//! - **>1 slots**, a picker listing every slot with what it serves and
//!   whether its agent is idle or busy (`bump-queued-review`); pick one, then
//!   `[ Load ]` (a free slot) or `[ Bump ]` (an occupied one) / `[ Cancel ]`.
//! - **A pending bump** ([`Dialog::waiting`]): the wait in words, with
//!   `[ Stop waiting ]` / `[ Keep waiting ]`.
//! - **A failed bump** ([`Dialog::failed`]): what went wrong and what to do,
//!   with `[ Pick again ]` / `[ Dismiss ]`.
//!
//! It resolves to an [`Outcome`].

use shelbi_state::keymap::{Key, KeyChord};

/// The dialog's title and buttons.
pub const TITLE: &str = "Load for review";
pub const LOAD_LABEL: &str = "[ Load ]";
pub const BUMP_LABEL: &str = "[ Bump ]";
pub const CANCEL_LABEL: &str = "[ Cancel ]";
pub const DISMISS_LABEL: &str = "[ Dismiss ]";
pub const STOP_WAITING_LABEL: &str = "[ Stop waiting ]";
pub const KEEP_WAITING_LABEL: &str = "[ Keep waiting ]";
pub const PICK_AGAIN_LABEL: &str = "[ Pick again ]";

/// The default no-slots line.
pub const NO_WORKSPACE: &str = "No review workspace is configured.";

/// A review slot: its workspace name and, when occupied, the title of the
/// task loaded on it and whether its agent is busy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Slot {
    pub name: String,
    pub occupant: Option<String>,
    /// The occupant's review agent is mid-turn (a bump onto it waits).
    /// `None` when unknown.
    pub busy: Option<bool>,
    /// The title of an issue a pending bump is waiting to load here: picking
    /// this slot replaces that bump.
    pub pending: Option<String>,
}

impl Slot {
    /// A free slot.
    pub fn free(name: impl Into<String>) -> Self {
        Slot {
            name: name.into(),
            ..Slot::default()
        }
    }

    /// The picker row's state note: `  (free)` /
    /// `  (serving "<title>" · idle)` / `  (serving "<title>" · busy)`, then
    /// any pending bump it would replace (`· "<title>" waiting`).
    pub fn state_note(&self) -> String {
        let mut note = match &self.occupant {
            Some(title) => match self.busy {
                Some(true) => format!("serving \"{title}\" · busy"),
                Some(false) => format!("serving \"{title}\" · idle"),
                None => format!("serving \"{title}\""),
            },
            None => "free".to_string(),
        };
        if let Some(pending) = &self.pending {
            note.push_str(&format!(" · \"{pending}\" waiting"));
        }
        format!("  ({note})")
    }

    /// Loading here bumps another issue back to the queue.
    pub fn is_bump(&self) -> bool {
        self.occupant.is_some()
    }

    /// The one-slot confirm's second line: what the load sends back to the
    /// queue, whether it waits, and what it replaces. Empty for a free slot
    /// with nothing pending.
    pub fn consequence(&self) -> String {
        let mut parts = Vec::new();
        if let Some(occ) = &self.occupant {
            parts.push(format!("returns \"{occ}\" to the queue"));
            if self.busy == Some(true) {
                parts.push(format!("waits for {} to finish its turn", self.name));
            }
        }
        if let Some(pending) = &self.pending {
            parts.push(format!("replaces the wait of \"{pending}\""));
        }
        if parts.is_empty() {
            String::new()
        } else {
            format!("({})", parts.join("; "))
        }
    }
}

/// Which control has focus. The picker's list, and both buttons, take focus.
/// `Load` is the first (primary) button and `Cancel` the second, whatever
/// their labels in the shape at hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmFocus {
    List,
    Load,
    Cancel,
}

/// The dialog's resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Load the task onto this slot (the workspace name): a bump when the
    /// slot is occupied ([`Slot::is_bump`]).
    Load(String),
    /// Close, changing nothing.
    Cancel,
    /// Stop the task's pending bump, or dismiss its failure.
    StopWaiting,
    /// Dismiss the failed bump and pick a review workspace again.
    PickAgain,
}

/// One key or click: keep the dialog open, or resolve it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Continue,
    Done(Outcome),
}

/// The shapes that aren't a slot list.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Shape {
    Slots,
    Waiting(String),
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    Load,
    Cancel,
    Activate,
    Up,
    Down,
    FocusLoad,
    FocusCancel,
    ToggleFocus,
    Ignore,
}

/// The decision table. With no slots every key dismisses. `y` confirms only
/// in the single-slot shape (in the picker it would be ambiguous). `l` is the
/// slot shapes' Load; the pending shapes take Enter on a focused button.
fn decide(code: Key, has_slots: bool, is_picker: bool, pending: bool) -> Decision {
    if !has_slots && !pending {
        return Decision::Cancel;
    }
    match code {
        Key::Char('l') | Key::Char('L') if !pending => Decision::Load,
        Key::Char('c')
        | Key::Char('C')
        | Key::Char('n')
        | Key::Char('N')
        | Key::Char('q')
        | Key::Esc => Decision::Cancel,
        Key::Char('y') | Key::Char('Y') if !is_picker && !pending => Decision::Load,
        Key::Enter | Key::Char(' ') => Decision::Activate,
        Key::Up | Key::Char('k') if is_picker => Decision::Up,
        Key::Down | Key::Char('j') if is_picker => Decision::Down,
        Key::Left => Decision::FocusLoad,
        Key::Right => Decision::FocusCancel,
        Key::Tab | Key::BackTab => Decision::ToggleFocus,
        _ => Decision::Ignore,
    }
}

/// The dialog's state.
#[derive(Debug, Clone)]
pub struct Dialog {
    title: String,
    slots: Vec<Slot>,
    selected: usize,
    focus: ConfirmFocus,
    empty_message: Option<String>,
    shape: Shape,
}

impl Dialog {
    /// The dialog for task `title` over `slots`. The picker starts on the
    /// list, on the first free slot when there is one; the confirm starts on
    /// its first button.
    pub fn new(title: impl Into<String>, slots: Vec<Slot>) -> Self {
        let is_picker = slots.len() > 1;
        let selected = slots.iter().position(|s| s.occupant.is_none()).unwrap_or(0);
        Dialog {
            title: title.into(),
            slots,
            selected,
            focus: if is_picker {
                ConfirmFocus::List
            } else {
                ConfirmFocus::Load
            },
            empty_message: None,
            shape: Shape::Slots,
        }
    }

    /// The no-slots shape with the host's own line (e.g. every review slot is
    /// busy). Any key dismisses it.
    pub fn informational(title: impl Into<String>, message: impl Into<String>) -> Self {
        Dialog {
            title: title.into(),
            slots: Vec::new(),
            selected: 0,
            focus: ConfirmFocus::Load,
            empty_message: Some(message.into()),
            shape: Shape::Slots,
        }
    }

    /// A pending bump of task `title`: `message` says what it waits for
    /// ([`crate::view::ReviewBumpNote::message`]). `[ Stop waiting ]` /
    /// `[ Keep waiting ]`, focus on keeping it.
    pub fn waiting(title: impl Into<String>, message: impl Into<String>) -> Self {
        Dialog {
            title: title.into(),
            slots: Vec::new(),
            selected: 0,
            focus: ConfirmFocus::Cancel,
            empty_message: None,
            shape: Shape::Waiting(message.into()),
        }
    }

    /// A failed bump of task `title`: `message` says what went wrong and what
    /// to do. `[ Pick again ]` / `[ Dismiss ]`.
    pub fn failed(title: impl Into<String>, message: impl Into<String>) -> Self {
        Dialog {
            title: title.into(),
            slots: Vec::new(),
            selected: 0,
            focus: ConfirmFocus::Load,
            empty_message: None,
            shape: Shape::Failed(message.into()),
        }
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn slots(&self) -> &[Slot] {
        &self.slots
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn focus(&self) -> ConfirmFocus {
        self.focus
    }

    pub fn is_picker(&self) -> bool {
        self.slots.len() > 1
    }

    pub fn has_slots(&self) -> bool {
        !self.slots.is_empty()
    }

    /// A pending or failed bump's shape: a message and two buttons.
    pub fn is_pending(&self) -> bool {
        self.shape != Shape::Slots
    }

    /// The pending shapes' message.
    pub fn pending_message(&self) -> Option<&str> {
        match &self.shape {
            Shape::Slots => None,
            Shape::Waiting(m) | Shape::Failed(m) => Some(m),
        }
    }

    /// The failed shape.
    pub fn is_failed(&self) -> bool {
        matches!(self.shape, Shape::Failed(_))
    }

    /// The no-slots shape's line.
    pub fn empty_message(&self) -> &str {
        self.empty_message.as_deref().unwrap_or(NO_WORKSPACE)
    }

    /// The first button's label: `[ Bump ]` on an occupied slot, `[ Load ]`
    /// on a free one, `[ Stop waiting ]` / `[ Pick again ]` on a pending bump.
    pub fn primary_label(&self) -> &'static str {
        match &self.shape {
            Shape::Waiting(_) => STOP_WAITING_LABEL,
            Shape::Failed(_) => PICK_AGAIN_LABEL,
            Shape::Slots if self.slots.get(self.selected).is_some_and(Slot::is_bump) => BUMP_LABEL,
            Shape::Slots => LOAD_LABEL,
        }
    }

    /// The second button's label.
    pub fn secondary_label(&self) -> &'static str {
        match &self.shape {
            Shape::Waiting(_) => KEEP_WAITING_LABEL,
            Shape::Failed(_) => DISMISS_LABEL,
            Shape::Slots => CANCEL_LABEL,
        }
    }

    /// Feed one key.
    pub fn handle_key(&mut self, chord: KeyChord) -> Step {
        self.handle_code(chord.code)
    }

    /// Feed one key by its code alone (the table ignores modifiers). A key
    /// outside the chord vocabulary should still dismiss the no-slots shape:
    /// hosts pass any code they have, or call [`Self::dismiss_if_empty`].
    pub fn handle_code(&mut self, code: Key) -> Step {
        match decide(code, self.has_slots(), self.is_picker(), self.is_pending()) {
            Decision::Load => Step::Done(self.primary()),
            Decision::Cancel => Step::Done(Outcome::Cancel),
            Decision::Activate => Step::Done(self.activate()),
            Decision::Up => {
                self.move_selected(true);
                Step::Continue
            }
            Decision::Down => {
                self.move_selected(false);
                Step::Continue
            }
            Decision::FocusLoad => {
                self.focus = ConfirmFocus::Load;
                Step::Continue
            }
            Decision::FocusCancel => {
                self.focus = ConfirmFocus::Cancel;
                Step::Continue
            }
            Decision::ToggleFocus => {
                self.focus = match self.focus {
                    ConfirmFocus::Load => ConfirmFocus::Cancel,
                    ConfirmFocus::Cancel | ConfirmFocus::List => ConfirmFocus::Load,
                };
                Step::Continue
            }
            Decision::Ignore => Step::Continue,
        }
    }

    /// For a key with no chord: the no-slots shape still dismisses.
    pub fn dismiss_if_empty(&self) -> Step {
        if self.has_slots() || self.is_pending() {
            Step::Continue
        } else {
            Step::Done(Outcome::Cancel)
        }
    }

    /// A click on the `index`-th slot row selects it. On the no-slots shape
    /// any click dismisses.
    pub fn click_slot(&mut self, index: usize) -> Step {
        if !self.has_slots() {
            return self.dismiss_if_empty();
        }
        if index < self.slots.len() {
            self.selected = index;
            self.focus = ConfirmFocus::List;
        }
        Step::Continue
    }

    /// A click on the first button (`[ Load ]` / `[ Bump ]` / `[ Stop
    /// waiting ]` / `[ Pick again ]`, or `[ Dismiss ]` on the no-slots shape).
    pub fn click_load(&mut self) -> Step {
        Step::Done(self.primary())
    }

    /// A click on the second button.
    pub fn click_cancel(&mut self) -> Step {
        Step::Done(self.secondary())
    }

    fn move_selected(&mut self, up: bool) {
        if up {
            self.selected = self.selected.saturating_sub(1);
        } else if self.selected + 1 < self.slots.len() {
            self.selected += 1;
        }
        self.focus = ConfirmFocus::List;
    }

    fn activate(&self) -> Outcome {
        match self.focus {
            ConfirmFocus::Cancel => self.secondary(),
            ConfirmFocus::Load | ConfirmFocus::List => self.primary(),
        }
    }

    fn primary(&self) -> Outcome {
        match &self.shape {
            Shape::Waiting(_) => Outcome::StopWaiting,
            Shape::Failed(_) => Outcome::PickAgain,
            Shape::Slots => match self.slots.get(self.selected) {
                Some(slot) => Outcome::Load(slot.name.clone()),
                None => Outcome::Cancel,
            },
        }
    }

    fn secondary(&self) -> Outcome {
        match &self.shape {
            Shape::Failed(_) => Outcome::StopWaiting,
            Shape::Waiting(_) | Shape::Slots => Outcome::Cancel,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::test_keys::{ch, key};

    fn slots(n: usize) -> Vec<Slot> {
        (0..n)
            .map(|i| Slot {
                name: format!("review-{}", i + 1),
                occupant: (i == 1).then(|| "Busy task".to_string()),
                ..Slot::default()
            })
            .collect()
    }

    fn load(name: &str) -> Step {
        Step::Done(Outcome::Load(name.into()))
    }

    #[test]
    fn the_slot_count_picks_the_shape() {
        assert!(!Dialog::new("t", slots(0)).has_slots());
        assert!(!Dialog::new("t", slots(1)).is_picker());
        assert!(Dialog::new("t", slots(2)).is_picker());
        assert_eq!(Dialog::new("t", slots(1)).focus(), ConfirmFocus::Load);
        assert_eq!(Dialog::new("t", slots(3)).focus(), ConfirmFocus::List);
    }

    #[test]
    fn the_confirm_loads_on_l_y_or_enter_and_cancels_on_esc_c_n_q() {
        for c in ['l', 'L', 'y', 'Y'] {
            assert_eq!(Dialog::new("t", slots(1)).handle_key(ch(c)), load("review-1"));
        }
        assert_eq!(Dialog::new("t", slots(1)).handle_key(key(Key::Enter)), load("review-1"));
        for chord in [key(Key::Esc), ch('c'), ch('n'), ch('q')] {
            assert_eq!(
                Dialog::new("t", slots(1)).handle_key(chord),
                Step::Done(Outcome::Cancel)
            );
        }
    }

    #[test]
    fn the_picker_navigates_and_ignores_y() {
        let mut d = Dialog::new("t", slots(3));
        assert_eq!(d.handle_key(ch('y')), Step::Continue);
        d.handle_key(key(Key::Down));
        d.handle_key(ch('j'));
        d.handle_key(ch('j'));
        assert_eq!(d.selected(), 2, "saturates at the last slot");
        d.handle_key(ch('k'));
        assert_eq!(d.handle_key(key(Key::Enter)), load("review-2"));
    }

    #[test]
    fn focus_moves_with_tab_and_arrows() {
        let mut d = Dialog::new("t", slots(1));
        d.handle_key(key(Key::Tab));
        assert_eq!(d.focus(), ConfirmFocus::Cancel);
        assert_eq!(d.handle_key(ch(' ')), Step::Done(Outcome::Cancel));
        d.handle_key(key(Key::Left));
        assert_eq!(d.focus(), ConfirmFocus::Load);
        d.handle_key(key(Key::Right));
        assert_eq!(d.focus(), ConfirmFocus::Cancel);
        d.handle_key(key(Key::BackTab));
        assert_eq!(d.focus(), ConfirmFocus::Load);
    }

    #[test]
    fn the_no_slots_shapes_dismiss_on_any_key_or_click() {
        let mut d = Dialog::new("t", Vec::new());
        assert_eq!(d.empty_message(), NO_WORKSPACE);
        assert_eq!(d.handle_key(ch('l')), Step::Done(Outcome::Cancel));
        assert_eq!(d.dismiss_if_empty(), Step::Done(Outcome::Cancel));
        let mut busy = Dialog::informational("t", "Every review slot is busy.");
        assert_eq!(busy.empty_message(), "Every review slot is busy.");
        assert_eq!(busy.click_slot(0), Step::Done(Outcome::Cancel));
        assert_eq!(busy.click_load(), Step::Done(Outcome::Cancel));
        assert_eq!(
            Dialog::new("t", slots(1)).dismiss_if_empty(),
            Step::Continue
        );
    }

    #[test]
    fn clicks_select_slots_and_press_buttons() {
        let mut d = Dialog::new("t", slots(3));
        assert_eq!(d.click_slot(2), Step::Continue);
        assert_eq!(d.selected(), 2);
        assert_eq!(d.click_load(), load("review-3"));
        assert_eq!(d.click_cancel(), Step::Done(Outcome::Cancel));
        assert_eq!(slots(2)[1].state_note(), "  (serving \"Busy task\")");
        assert_eq!(slots(1)[0].state_note(), "  (free)");
    }

    #[test]
    fn occupied_slots_bump_and_say_idle_or_busy() {
        let mut idle = Slot {
            name: "review".into(),
            occupant: Some("Desktop app".into()),
            busy: Some(false),
            pending: None,
        };
        assert_eq!(idle.state_note(), "  (serving \"Desktop app\" · idle)");
        idle.busy = Some(true);
        idle.pending = Some("Login fix".into());
        assert_eq!(
            idle.state_note(),
            "  (serving \"Desktop app\" · busy · \"Login fix\" waiting)"
        );
        assert_eq!(
            idle.consequence(),
            "(returns \"Desktop app\" to the queue; waits for review to finish its turn; \
             replaces the wait of \"Login fix\")"
        );
        assert_eq!(Slot::free("r").consequence(), "");

        // The picker starts on the first free slot, and its button follows
        // the selection: Load on a free slot, Bump on an occupied one.
        let mut d = Dialog::new("t", vec![idle.clone(), Slot::free("review2")]);
        assert_eq!(d.selected(), 1);
        assert_eq!(d.primary_label(), LOAD_LABEL);
        d.handle_key(key(Key::Up));
        assert_eq!(d.primary_label(), BUMP_LABEL);
        assert_eq!(d.handle_key(key(Key::Enter)), load("review"));

        // One occupied slot: still a confirm, naming what it swaps out.
        let one = Dialog::new("t", vec![idle]);
        assert!(!one.is_picker());
        assert_eq!(one.primary_label(), BUMP_LABEL);
    }

    #[test]
    fn a_pending_bump_stops_or_keeps_waiting() {
        let mut d = Dialog::waiting("Session reconnect", "Waiting for review…");
        assert!(d.is_pending() && !d.is_failed());
        assert_eq!(d.pending_message(), Some("Waiting for review…"));
        assert_eq!((d.primary_label(), d.secondary_label()), (STOP_WAITING_LABEL, KEEP_WAITING_LABEL));
        assert_eq!(d.focus(), ConfirmFocus::Cancel, "Enter keeps waiting");
        assert_eq!(d.clone().handle_key(key(Key::Enter)), Step::Done(Outcome::Cancel));
        assert_eq!(d.handle_key(ch('l')), Step::Continue, "no Load key on a wait");
        assert_eq!(d.dismiss_if_empty(), Step::Continue);
        d.handle_key(key(Key::Left));
        assert_eq!(d.handle_key(key(Key::Enter)), Step::Done(Outcome::StopWaiting));
        assert_eq!(d.click_load(), Step::Done(Outcome::StopWaiting));
        assert_eq!(d.click_cancel(), Step::Done(Outcome::Cancel));
        assert_eq!(d.handle_key(key(Key::Esc)), Step::Done(Outcome::Cancel));

        let mut f = Dialog::failed("Session reconnect", "Couldn't load…");
        assert!(f.is_failed());
        assert_eq!((f.primary_label(), f.secondary_label()), (PICK_AGAIN_LABEL, DISMISS_LABEL));
        assert_eq!(f.clone().handle_key(key(Key::Enter)), Step::Done(Outcome::PickAgain));
        assert_eq!(f.click_cancel(), Step::Done(Outcome::StopWaiting));
        assert_eq!(f.handle_key(key(Key::Esc)), Step::Done(Outcome::Cancel));
    }
}
