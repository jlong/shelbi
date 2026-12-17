//! The machine picker a form's SSH host field opens: the tailnet's machines
//! ([`super::tailnet_peers()`]), which one the keyboard is on, and what a pick
//! does. Toolkit-free: the client reads the machines, hands them over as they
//! come, and draws the rows.
//!
//! With no machine to offer there is no picker at all
//! ([`TailnetPicker::is_offered`]), which is what everyone without Tailscale
//! gets. A machine the project already has ([`TailnetPeer::added`]) is listed
//! but can't be picked.

use std::time::Duration;

use chrono::{DateTime, Utc};
use shelbi_state::keymap::{Key, KeyChord, Mods};
use shelbi_state::tailnet::{PeerState, IDLE_POLL, POLL};

use super::tailnet_peers::TailnetPeer;

/// What the button that opens it says.
pub const TAILNET_LABEL: &str = "Tailnet";
/// Marks a host that is one of the user's own SSH aliases.
pub const ALIAS_MARK: &str = "SSH";
/// Marks a machine the project already has.
pub const ADDED_MARK: &str = "Added";

impl TailnetPeer {
    /// Its one mark, if it has one.
    pub fn mark(&self) -> Option<&'static str> {
        match (self.added, self.alias) {
            (true, _) => Some(ADDED_MARK),
            (false, true) => Some(ALIAS_MARK),
            (false, false) => None,
        }
    }

    /// "online", "offline · last seen 2h ago", or nothing when Tailscale
    /// can't say.
    pub fn state_line(&self, now: DateTime<Utc>) -> Option<String> {
        match self.state {
            PeerState::Online => Some("online".into()),
            PeerState::Offline => self.offline().map(|o| o.short(now)),
            PeerState::Unknown => None,
        }
    }

    /// Its row, spoken: "devbox, Linux, online, SSH host devbox".
    pub fn spoken(&self, now: DateTime<Utc>) -> String {
        let mut parts = vec![self.name.clone(), self.os_label().into()];
        parts.extend(self.state_line(now).map(|s| s.replace(" · ", ", ")));
        parts.push(match self.added {
            true => "already added".into(),
            false => format!("SSH host {}", self.host),
        });
        parts.join(", ")
    }
}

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
        self.at = self
            .peers
            .iter()
            .position(|p| !p.added && Some(&p.host) == on.as_ref())
            .or_else(|| self.first());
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

    /// The pointer is over `row`.
    pub fn point_at(&mut self, row: usize) {
        if self.peers.get(row).is_some_and(|p| !p.added) {
            self.at = Some(row);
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
    /// picker. `None` is the form's key. Tab is too, and closes this first.
    pub fn key(&mut self, chord: KeyChord) -> Option<PickerKey> {
        if !self.is_open {
            return None;
        }
        if matches!(chord.code, Key::Tab | Key::BackTab) {
            self.close();
            return None;
        }
        if chord.mods != Mods::NONE {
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

    fn peer(name: &str) -> TailnetPeer {
        TailnetPeer { name: name.into(), os: "linux".into(), host: name.into(), state: PeerState::Online, ..Default::default() }
    }

    fn added(name: &str) -> TailnetPeer {
        TailnetPeer { added: true, ..peer(name) }
    }

    fn picker(peers: Vec<TailnetPeer>) -> TailnetPicker {
        let mut picker = TailnetPicker::default();
        picker.set_peers(peers);
        picker
    }

    fn press(picker: &mut TailnetPicker, code: Key) -> Option<PickerKey> {
        picker.key(KeyChord::new(code, Mods::NONE))
    }

    #[test]
    fn no_machines_is_no_picker() {
        let mut p = picker(Vec::new());
        assert!(!p.is_offered());
        p.open();
        assert!(!p.is_open());
        assert_eq!(press(&mut p, Key::Enter), None, "the form's own key");
    }

    #[test]
    fn the_keyboard_skips_machines_already_added() {
        let mut p = picker(vec![added("mac2"), peer("devbox"), added("ohmacky"), peer("pi")]);
        p.open();
        assert_eq!(p.highlighted(), Some(1));
        press(&mut p, Key::Up);
        assert_eq!(p.highlighted(), Some(1), "nothing above can be picked");
        press(&mut p, Key::Down);
        assert_eq!(p.highlighted(), Some(3));
        press(&mut p, Key::Down);
        assert_eq!(p.highlighted(), Some(3), "it stops at the end");
        p.point_at(2);
        assert_eq!(p.highlighted(), Some(3));
        assert_eq!(p.pick(2), None);
        assert!(p.is_open());
        assert_eq!(press(&mut p, Key::Enter), Some(PickerKey::Picked(peer("pi"))));
        assert!(!p.is_open());
    }

    #[test]
    fn with_every_machine_added_return_does_nothing() {
        let mut p = picker(vec![added("mac2")]);
        p.open();
        assert!(p.is_open() && p.highlighted().is_none());
        press(&mut p, Key::Down);
        assert_eq!(press(&mut p, Key::Enter), Some(PickerKey::Taken), "never the form's Return");
        assert!(p.is_open());
    }

    #[test]
    fn esc_closes_it_and_tab_moves_on() {
        let mut p = picker(vec![peer("devbox")]);
        p.open();
        assert_eq!(press(&mut p, Key::Esc), Some(PickerKey::Taken));
        assert!(!p.is_open());
        assert_eq!(press(&mut p, Key::Esc), None, "the form's once it's closed");
        p.open();
        assert_eq!(press(&mut p, Key::Tab), None);
        assert!(!p.is_open());
    }

    #[test]
    fn a_new_reading_keeps_the_keyboard_on_its_machine() {
        let mut p = picker(vec![peer("a"), peer("b")]);
        p.open();
        press(&mut p, Key::Down);
        p.set_peers(vec![peer("b"), peer("a"), peer("c")]);
        assert_eq!(p.highlighted(), Some(0), "on b");
        p.set_peers(vec![added("b"), peer("a")]);
        assert_eq!(p.highlighted(), Some(1), "b was added meanwhile");
        p.set_peers(Vec::new());
        assert!(!p.is_open());
    }

    #[test]
    fn a_row_says_what_it_is() {
        let now = Utc::now();
        let alias = TailnetPeer { alias: true, ..peer("devbox") };
        assert_eq!((alias.mark(), peer("mac2").mark()), (Some("SSH"), None));
        assert_eq!(TailnetPeer { added: true, ..alias.clone() }.mark(), Some("Added"));
        assert_eq!(alias.spoken(now), "devbox, Linux, online, SSH host devbox");
        let gone = TailnetPeer {
            state: PeerState::Offline,
            last_seen: Some(now - chrono::TimeDelta::hours(2)),
            ..added("ohmacky")
        };
        assert_eq!(gone.state_line(now).unwrap(), "offline · last seen 2h ago");
        assert_eq!(gone.spoken(now), "ohmacky, Linux, offline, last seen 2h ago, already added");
        let unknown = TailnetPeer { state: PeerState::Unknown, ..peer("x") };
        assert_eq!(unknown.state_line(now), None);
    }
}
