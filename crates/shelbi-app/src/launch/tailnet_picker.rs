//! The machine picker a form's SSH host field opens: the tailnet's machines
//! ([`super::tailnet_peers()`]), which one the keyboard is on, and what a pick
//! gives. Toolkit-free: the client reads the machines, hands them over as they
//! come, and draws the rows.
//!
//! With no machine to offer there is no picker at all
//! ([`TailnetPicker::is_offered`]), which is what everyone without Tailscale
//! gets. A machine the project already has ([`TailnetPeer::added`]) is listed
//! but can't be picked.

use std::time::Duration;

use shelbi_state::keymap::{Key, KeyChord, Mods};
use shelbi_state::tailnet::{IDLE_POLL, POLL};

use super::tailnet_peers::TailnetPeer;

/// Marks a machine the project already has.
pub const ADDED_MARK: &str = "Added";

/// How long until the machines are read again, while something shows them.
/// With none to show, it's as rare as any other look at a Tailscale that isn't
/// running.
pub fn look_again(peers: &[TailnetPeer]) -> Duration {
    if peers.is_empty() {
        IDLE_POLL
    } else {
        POLL
    }
}

/// What a key did to an open picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerKey {
    /// It moved, or closed.
    Taken,
    Picked(TailnetPeer),
}

#[derive(Debug, Clone, Default)]
pub struct TailnetPicker {
    peers: Vec<TailnetPeer>,
    is_open: bool,
    /// The row the keyboard is on, always one that can be picked.
    at: Option<usize>,
}

impl TailnetPicker {
    pub fn peers(&self) -> &[TailnetPeer] {
        &self.peers
    }

    /// Whether the form shows anything about it.
    pub fn is_offered(&self) -> bool {
        !self.peers.is_empty()
    }

    pub fn is_open(&self) -> bool {
        self.is_open
    }

    /// The row the keyboard is on, while it's open.
    pub fn highlighted(&self) -> Option<usize> {
        self.at.filter(|_| self.is_open)
    }

    /// The machines as just read. The keyboard stays on its machine wherever
    /// that moved to, and with none left to offer the picker closes.
    pub fn set_peers(&mut self, peers: Vec<TailnetPeer>) {
        let on = self.at.and_then(|i| self.peers.get(i)).map(|p| p.host.clone());
        self.peers = peers;
        self.is_open &= self.is_offered();
        let same = self.peers.iter().position(|p| !p.added && Some(&p.host) == on.as_ref());
        self.at = same.or_else(|| self.first());
    }

    fn first(&self) -> Option<usize> {
        self.peers.iter().position(|p| !p.added)
    }

    /// Open it, on the first machine that can be picked.
    pub fn open(&mut self) {
        self.is_open = self.is_offered();
        self.at = self.first();
    }

    pub fn close(&mut self) {
        self.is_open = false;
    }

    pub fn toggle(&mut self) {
        match self.is_open {
            true => self.close(),
            false => self.open(),
        }
    }

    /// To the next machine that can be picked, or the one before. It stops at
    /// the ends.
    fn step(&mut self, forward: bool) {
        let Some(at) = self.at else { return };
        let can_pick = |i: &usize| !self.peers[*i].added;
        let to = match forward {
            true => (at + 1..self.peers.len()).find(can_pick),
            false => (0..at).rev().find(can_pick),
        };
        self.at = to.or(self.at);
    }

    /// Pick `row` and close. `None` for one that can't be picked, which
    /// leaves it open.
    pub fn pick(&mut self, row: usize) -> Option<TailnetPeer> {
        let peer = self.peers.get(row).filter(|p| !p.added)?.clone();
        self.close();
        Some(peer)
    }

    /// A key while it's open: ↑ and ↓ move, Return picks, Esc closes only the
    /// picker. `None` is the form's key.
    pub fn key(&mut self, chord: KeyChord) -> Option<PickerKey> {
        if !self.is_open || chord.mods != Mods::NONE {
            return None;
        }
        match chord.code {
            Key::Up => self.step(false),
            Key::Down => self.step(true),
            Key::Esc => self.close(),
            Key::Enter => {
                let picked = self.at.and_then(|row| self.pick(row));
                return Some(picked.map_or(PickerKey::Taken, PickerKey::Picked));
            }
            _ => return None,
        }
        Some(PickerKey::Taken)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(host: &str, added: bool) -> TailnetPeer {
        TailnetPeer { name: host.into(), host: host.into(), added, ..TailnetPeer::default() }
    }

    fn picker() -> TailnetPicker {
        let mut picker = TailnetPicker::default();
        picker.set_peers(vec![peer("mac2", true), peer("devbox", false), peer("ohmacky", false), peer("old", true)]);
        picker
    }

    fn press(picker: &mut TailnetPicker, key: Key) -> Option<PickerKey> {
        picker.key(KeyChord::new(key, Mods::NONE))
    }

    #[test]
    fn without_machines_there_is_nothing_to_open() {
        let mut picker = TailnetPicker::default();
        picker.toggle();
        assert!(!picker.is_offered() && !picker.is_open());
        assert_eq!(press(&mut picker, Key::Enter), None);
    }

    #[test]
    fn moving_skips_the_added_ones_and_stops_at_the_ends() {
        let mut picker = picker();
        picker.open();
        for (key, want) in [(Key::Up, 1), (Key::Down, 2), (Key::Down, 2), (Key::Up, 1)] {
            assert_eq!(press(&mut picker, key), Some(PickerKey::Taken));
            assert_eq!(picker.highlighted(), Some(want));
        }
    }

    #[test]
    fn a_pick_closes_it_and_an_added_machine_cannot_be_picked() {
        let mut picker = picker();
        picker.open();
        assert_eq!(picker.pick(0), None);
        assert!(picker.is_open());
        assert_eq!(press(&mut picker, Key::Enter), Some(PickerKey::Picked(peer("devbox", false))));
        assert!(!picker.is_open());
        picker.open();
        assert_eq!(press(&mut picker, Key::Esc), Some(PickerKey::Taken));
        assert!(!picker.is_open());
    }

    #[test]
    fn a_list_of_added_machines_highlights_none() {
        let mut picker = TailnetPicker::default();
        picker.set_peers(vec![peer("mac2", true)]);
        picker.open();
        assert_eq!(press(&mut picker, Key::Enter), Some(PickerKey::Taken));
        assert!(picker.is_open());
        assert_eq!(picker.highlighted(), None);
    }

    #[test]
    fn a_new_reading_keeps_the_machine_or_closes_an_empty_list() {
        let mut picker = picker();
        picker.open();
        press(&mut picker, Key::Down);
        picker.set_peers(vec![peer("ohmacky", false), peer("devbox", false)]);
        assert_eq!(picker.highlighted(), Some(0));
        picker.set_peers(Vec::new());
        assert!(!picker.is_open());
    }
}
