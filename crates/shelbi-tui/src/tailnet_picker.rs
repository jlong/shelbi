//! Picking one of the tailnet's machines for an SSH host field: Ctrl+T in the
//! Add machine form and in Connect to Remote Session.
//!
//! ```text
//!  Ctrl+T: pick from your tailnet           ↑↓ move · ⏎ pick · Esc close
//!                                            ● devbox   Linux  devbox
//!                                            ● mac2     macOS  mac2     Added
//!                                            ○ ohmacky  Linux  ohmacky  offline · last seen 2h ago
//! ```
//!
//! Without Tailscale there are no machines to offer, so there's no hint and
//! the chord does nothing.

use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;
use std::time::Instant;

use chrono::{DateTime, Utc};
use crossterm::event::KeyEvent;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use shelbi_app::launch::tailnet_peers::{others_start, OTHER_MACHINES_HEADING};
use shelbi_app::launch::tailnet_picker::{self as model, PickerKey, ADDED_MARK};
use shelbi_app::launch::TailnetPeer;
use shelbi_state::keymap::{Key, KeyChord, Mods};
use shelbi_state::tailnet::PeerState;

use crate::modal_form::FormLines;
use crate::panel;
use crate::theme::palette;

pub(crate) const HINT: &str = "Ctrl+T: pick from your tailnet";
const OPEN_HINT: &str = "↑↓ move · ⏎ pick · Esc close";

/// The most machines the list shows at once.
const MOST_SHOWN: usize = 8;

/// Reads the machines to offer. It can block for seconds.
pub(crate) type PeersReader = Arc<dyn Fn() -> Vec<TailnetPeer> + Send + Sync>;

/// The machines this computer sees, for `project` when one is being added to
/// it. A test gets none unless it gives its own.
pub(crate) fn live_peers(project: Option<String>) -> PeersReader {
    if cfg!(test) {
        return Arc::new(Vec::new);
    }
    Arc::new(move || shelbi_app::launch::tailnet_peers(project.as_deref()))
}

/// A line of the picker that takes a click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Row {
    /// The hint, which opens and closes the list.
    Hint,
    Peer(usize),
}

/// What a key or a click did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Took {
    /// It's the form's.
    Pass,
    /// It opened, closed or moved in the list.
    Moved,
    /// Fill this machine's host in.
    Picked(TailnetPeer),
}

pub(crate) struct TailnetPicker {
    menu: model::TailnetPicker,
    reader: PeersReader,
    reading: Option<Receiver<Vec<TailnetPeer>>>,
    /// When to read the machines again.
    due: Instant,
}

impl std::fmt::Debug for TailnetPicker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TailnetPicker").field("menu", &self.menu).finish_non_exhaustive()
    }
}

impl TailnetPicker {
    /// A closed list. The first [`Self::poll`] starts reading the machines.
    pub(crate) fn new(reader: PeersReader) -> Self {
        TailnetPicker { menu: model::TailnetPicker::default(), reader, reading: None, due: Instant::now() }
    }

    /// The run loop's tick, while the form is up: take the machines that were
    /// read, and read them again when they're due. Returns whether to redraw.
    pub(crate) fn poll(&mut self, now: Instant) -> bool {
        if let Some(rx) = &self.reading {
            let peers = match rx.try_recv() {
                Ok(peers) => Some(peers),
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => None,
            };
            self.reading = None;
            let changed = peers.is_some_and(|peers| {
                let changed = self.menu.peers() != peers;
                self.menu.set_peers(peers);
                changed
            });
            self.due = now + model::look_again(self.menu.peers());
            // An open list says how long ago a machine was last seen.
            return changed || self.is_open();
        }
        if now >= self.due {
            let (tx, rx) = std::sync::mpsc::channel();
            let reader = self.reader.clone();
            let spawned = std::thread::Builder::new().name("shelbi-tailnet-peers".into()).spawn(move || {
                let _ = tx.send(reader());
            });
            match spawned {
                Ok(_) => self.reading = Some(rx),
                Err(_) => self.due = now + model::look_again(self.menu.peers()),
            }
        }
        false
    }

    pub(crate) fn is_open(&self) -> bool {
        self.menu.is_open()
    }

    pub(crate) fn close(&mut self) {
        self.menu.close();
    }

    /// The line to keep in view while the list is open.
    pub(crate) fn focus(&self) -> Option<Row> {
        self.is_open().then(|| self.menu.highlighted().map_or(Row::Hint, Row::Peer))
    }

    /// A key, before the form sees it. Any key that isn't the list's closes it
    /// and goes on to the form.
    pub(crate) fn key(&mut self, k: KeyEvent) -> Took {
        let Some(chord) = crate::keymap::chord_from_event(k) else {
            return Took::Pass;
        };
        if chord == KeyChord::new(Key::Char('t'), Mods::CONTROL) && self.menu.is_offered() {
            return self.click(Row::Hint);
        }
        match self.menu.key(chord) {
            Some(PickerKey::Picked(peer)) => Took::Picked(peer),
            Some(PickerKey::Taken) => Took::Moved,
            None => {
                self.close();
                Took::Pass
            }
        }
    }

    pub(crate) fn click(&mut self, row: Row) -> Took {
        match row {
            Row::Hint => self.menu.toggle(),
            Row::Peer(i) => {
                if let Some(peer) = self.menu.pick(i) {
                    return Took::Picked(peer);
                }
            }
        }
        Took::Moved
    }

    /// Add the hint, and the list while it's open. Adds nothing when there are
    /// no machines to offer.
    pub(crate) fn lines<H: Copy + PartialEq>(&self, out: &mut FormLines<H>, now: DateTime<Utc>, hit: impl Fn(Row) -> H) {
        if !self.menu.is_offered() {
            return;
        }
        let muted = Style::default().fg(palette().muted);
        let width = out.width;
        let text = |s: &str| Line::from(Span::styled(panel::truncate_right(s, width), muted));
        out.rows([text(if self.is_open() { OPEN_HINT } else { HINT })], hit(Row::Hint));
        if !self.is_open() {
            return;
        }
        let peers = self.menu.peers();
        let columns = Columns::fit(peers, width, now);
        let others = others_start(peers);
        let shown = window(peers.len(), self.menu.highlighted().unwrap_or(0));
        let first = out.lines.len();
        for i in shown.clone() {
            if others == Some(i) {
                out.lines.push(text(&format!(" {OTHER_MACHINES_HEADING}")));
            }
            out.rows([columns.line(&peers[i], self.menu.highlighted() == Some(i), width, now)], hit(Row::Peer(i)));
        }
        if shown.len() < peers.len() {
            out.lines.push(text(&format!(" {}–{} of {}", shown.start + 1, shown.end, peers.len())));
        }
        // A short terminal shows the selected machine with the ones around it.
        let last = out.lines.len();
        if let Some(c) = self.focus().and_then(|row| out.controls.iter_mut().find(|c| c.hit == hit(row))) {
            c.first = c.line.saturating_sub(2).max(first);
            c.end = (c.line + 3).min(last);
        }
    }
}

/// The machines shown of `n`, with the selected one near the middle.
fn window(n: usize, selected: usize) -> std::ops::Range<usize> {
    let start = selected.saturating_sub(MOST_SHOWN / 2).min(n.saturating_sub(MOST_SHOWN));
    start..(start + MOST_SHOWN).min(n)
}

/// How much is said beside a machine that's added or offline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Note {
    /// "offline · last seen 2h ago"
    Full,
    /// "offline"
    Brief,
    /// Only its dot and color say it.
    None,
}

impl Note {
    fn of(self, peer: &TailnetPeer, now: DateTime<Utc>) -> String {
        match peer.offline() {
            _ if self == Note::None => String::new(),
            _ if peer.added => ADDED_MARK.into(),
            Some(_) if self == Note::Brief => "offline".into(),
            Some(offline) => offline.short(now),
            None => String::new(),
        }
    }
}

/// The list's columns and their widths; a narrow form leaves some out.
struct Columns {
    name: usize,
    os: Option<usize>,
    host: Option<usize>,
    note: Note,
}

impl Columns {
    /// The edge, the dot and a space before the name, and the edge after.
    const FRAME: usize = 4;
    const GAP: usize = 2;

    /// The most that shows every name of `peers` in `width`.
    fn fit(peers: &[TailnetPeer], width: usize, now: DateTime<Utc>) -> Columns {
        let widest = |text: &dyn Fn(&TailnetPeer) -> String| {
            peers.iter().map(|p| panel::display_width(&text(p))).max().unwrap_or(0)
        };
        let name = widest(&|p| p.name.clone()).min(24);
        let os = Some(widest(&|p| p.os_label().to_string()));
        let host = Some(widest(&|p| p.host.clone()).min(32));
        let choices = [(os, host, Note::Full), (os, host, Note::Brief), (None, host, Note::Brief), (None, None, Note::Brief)];
        let room = |(os, host, note): (Option<usize>, Option<usize>, Note)| {
            let notes = Some(widest(&|p| note.of(p, now))).filter(|w| *w > 0);
            let beside: usize = [os, host, notes].into_iter().flatten().map(|w| w + Self::GAP).sum();
            width.saturating_sub(Self::FRAME + beside)
        };
        match choices.into_iter().find(|c| room(*c) >= name) {
            Some((os, host, note)) => Columns { name, os, host, note },
            None => Columns { name: name.min(room((None, None, Note::None))), os: None, host: None, note: Note::None },
        }
    }

    fn line(&self, peer: &TailnetPeer, selected: bool, width: usize, now: DateTime<Utc>) -> Line<'static> {
        let p = palette();
        let fill = match selected {
            true => Style::default().bg(p.input_focus),
            false => Style::default(),
        };
        let muted = fill.fg(p.muted);
        let text = match (peer.added, selected) {
            (true, _) => muted,
            (_, true) => fill.fg(p.white),
            _ => fill.fg(p.foreground),
        };
        let online = peer.state == PeerState::Online;
        let dot = if online { Span::styled("●", fill.fg(p.green)) } else { Span::styled("○", muted) };
        let mut spans = vec![Span::styled(" ", fill), dot, Span::styled(" ", fill)];
        let cell = |s: &str, w: usize| {
            let s = panel::truncate_right(s, w);
            let pad = w - panel::display_width(&s).min(w) + Self::GAP;
            s + &" ".repeat(pad)
        };
        spans.push(Span::styled(cell(&peer.name, self.name), text));
        if let Some(w) = self.os {
            spans.push(Span::styled(cell(peer.os_label(), w), muted));
        }
        if let Some(w) = self.host {
            spans.push(Span::styled(cell(&peer.host, w), text));
        }
        spans.push(Span::styled(self.note.of(peer, now), muted));
        let used: usize = spans.iter().map(|s| panel::display_width(&s.content)).sum();
        spans.push(Span::styled(" ".repeat(width.saturating_sub(used)), fill));
        Line::from(spans)
    }
}

#[cfg(test)]
#[path = "tailnet_picker/tests.rs"]
pub(crate) mod tests;
