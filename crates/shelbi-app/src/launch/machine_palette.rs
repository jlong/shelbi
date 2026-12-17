//! The palette's machine rows (`ms-command`, plan
//! `Plans/desktop-machine-switcher.md` section 6.1): "Switch to <machine>"
//! for every machine the switcher lists but the window's own, and
//! "Disconnect from <machine>" for each remote the app holds.
//!
//! They are the switcher's rows in the palette, so a client lists them only
//! while its switcher shows (the desktop's, beside the registry's Switch
//! Machine…). They aren't registry commands: they come and go with the app's
//! machines, which only a client that switches machines has, and the menu
//! bar reaches them through the switcher (View ▸ Switch Machine…), as the
//! row menu's Disconnect does. Their ids never collide with the registry's
//! (`machine:` is no registry prefix), so a client tries [`MachineCommand::from_id`]
//! before [`crate::CommandKind::from_id`].

use shelbi_palette::{Decoration, DecorationColor, Entry, EntryKind};

use chrono::{DateTime, Utc};
use shelbi_state::tailnet::Offline;

use super::machines::{Dot, MachineId, MachineStatus};

/// The id prefix of Switch to <host>: the host follows it.
const SWITCH_TO_HOST: &str = "machine:switch:";
/// The id of Switch to This Mac. Not a host suffix, so no host (even one
/// named `local`) collides with it.
const SWITCH_TO_LOCAL: &str = "machine:switch-local";
/// The id prefix of Disconnect from <host>.
const DISCONNECT: &str = "machine:disconnect:";

/// What one of the palette's machine rows does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MachineCommand {
    /// Move the window to the machine, as a pick in the switcher does
    /// (connecting a recent one first, retrying a red one).
    SwitchTo(MachineId),
    /// Let go of the remote `host`, as its row menu's Disconnect does: every
    /// window on it goes home.
    Disconnect(String),
}

impl MachineCommand {
    /// The palette id.
    pub fn id(&self) -> String {
        match self {
            MachineCommand::SwitchTo(MachineId::Local) => SWITCH_TO_LOCAL.to_string(),
            MachineCommand::SwitchTo(MachineId::Host(host)) => format!("{SWITCH_TO_HOST}{host}"),
            MachineCommand::Disconnect(host) => format!("{DISCONNECT}{host}"),
        }
    }

    /// The command a palette id names, or `None` for any other id.
    pub fn from_id(id: &str) -> Option<MachineCommand> {
        if id == SWITCH_TO_LOCAL {
            return Some(MachineCommand::SwitchTo(MachineId::Local));
        }
        if let Some(host) = id.strip_prefix(SWITCH_TO_HOST).filter(|h| !h.is_empty()) {
            return Some(MachineCommand::SwitchTo(MachineId::Host(host.to_string())));
        }
        id.strip_prefix(DISCONNECT)
            .filter(|h| !h.is_empty())
            .map(|host| MachineCommand::Disconnect(host.to_string()))
    }
}

/// A machine as the palette lists it: the switcher's row and its status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteMachine {
    pub id: MachineId,
    /// Its name as the switcher shows it (`mac1`, `devbox`, `jlong@devbox`
    /// where two hosts share a bare name).
    pub name: String,
    /// Where it is; This Mac's is ignored (always "this Mac", green).
    pub status: MachineStatus,
    /// What Tailscale says when that is that it's offline.
    pub offline: Option<Offline>,
    /// The window is on it.
    pub current: bool,
}

/// The palette's machine rows for `machines` (the switcher's, in its order):
/// every Switch to first (the window's own machine left out), then a
/// Disconnect for each held remote. All wait for a query, as the registry's
/// other actions do, and each carries its machine's dot.
pub fn entries(machines: &[PaletteMachine], now: DateTime<Utc>) -> Vec<Entry> {
    let switches = machines.iter().filter(|m| !m.current).map(|m| {
        let (title, subtitle) = match &m.id {
            MachineId::Local => ("Switch to This Mac".to_string(), format!("{}, this Mac", m.name)),
            MachineId::Host(_) => (format!("Switch to {}", m.name), switch_line(m, now)),
        };
        entry(MachineCommand::SwitchTo(m.id.clone()), title, subtitle, dot(m))
    });
    let disconnects = machines.iter().filter_map(|m| {
        let host = m.id.host().filter(|_| m.status.is_held())?;
        Some(entry(
            MachineCommand::Disconnect(host.to_string()),
            format!("Disconnect from {}", m.name),
            "Move its windows to this Mac; its agents keep running".to_string(),
            dot(m),
        ))
    });
    switches.chain(disconnects).collect()
}

/// The line under a remote's Switch to: where it is and what the pick does.
fn switch_line(m: &PaletteMachine, now: DateTime<Utc>) -> String {
    if let Some(offline) = m.status.offline_or(m.offline) {
        let detail = offline.detail(now).map(|d| format!(", {d}")).unwrap_or_default();
        return format!("Offline{detail}: switch and try anyway");
    }
    match &m.status {
        MachineStatus::Connected => "Connected",
        MachineStatus::Connecting => "Connecting",
        MachineStatus::Reconnecting => "Reconnecting",
        MachineStatus::Error(_) => "Can't connect: switch and try again",
        MachineStatus::Recent => "Not connected: connect and switch",
    }
    .to_string()
}

/// The dot's color, as a decoration (This Mac is always green).
fn dot(m: &PaletteMachine) -> Dot {
    if m.id.is_local() {
        Dot::Green
    } else {
        m.status.dot()
    }
}

fn entry(command: MachineCommand, title: String, subtitle: String, dot: Dot) -> Entry {
    let (glyph, color) = match dot {
        Dot::Green => ("●", DecorationColor::Green),
        Dot::Yellow => ("●", DecorationColor::Yellow),
        Dot::Red => ("●", DecorationColor::Red),
        Dot::Hollow => ("○", DecorationColor::Gray),
    };
    Entry {
        id: command.id(),
        label: title,
        kind: EntryKind::Action,
        subtitle: Some(subtitle),
        shortcut: None,
        decoration: Some(Decoration {
            glyph: glyph.into(),
            color,
        }),
        hidden_until_query: true,
    }
}

/// The dot an entry's decoration carries, for a client drawing its own
/// glyph for it: `None` for an entry that isn't a machine row.
pub fn entry_dot(entry: &Entry) -> Option<Dot> {
    MachineCommand::from_id(&entry.id)?;
    Some(match entry.decoration.as_ref()?.color {
        DecorationColor::Green => Dot::Green,
        DecorationColor::Yellow => Dot::Yellow,
        DecorationColor::Red => Dot::Red,
        _ => Dot::Hollow,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::machines::MachineError;

    fn machine(id: MachineId, name: &str, status: MachineStatus, current: bool) -> PaletteMachine {
        PaletteMachine {
            id,
            name: name.into(),
            status,
            offline: None,
            current,
        }
    }

    fn host(h: &str) -> MachineId {
        MachineId::Host(h.into())
    }

    #[test]
    fn ids_round_trip_and_never_collide() {
        for command in [
            MachineCommand::SwitchTo(MachineId::Local),
            MachineCommand::SwitchTo(host("devbox")),
            // A host named like the local id's suffix is still a host.
            MachineCommand::SwitchTo(host("local")),
            MachineCommand::SwitchTo(host("jlong@devbox")),
            MachineCommand::Disconnect("jlong@devbox".into()),
        ] {
            assert_eq!(MachineCommand::from_id(&command.id()), Some(command.clone()), "{command:?}");
            assert_eq!(crate::CommandKind::from_id(&command.id()), None, "not a registry id");
        }
        assert_eq!(MachineCommand::from_id("machine:switch:"), None);
        assert_eq!(MachineCommand::from_id("machine:disconnect:"), None);
        assert_eq!(MachineCommand::from_id("action:switch-machine"), None);
    }

    #[test]
    fn every_machine_but_the_windows_own_is_a_switch_and_held_ones_disconnect() {
        let error = MachineStatus::Error(MachineError::Unreachable { retrying: false });
        let got = entries(&[
            machine(MachineId::Local, "mac1", MachineStatus::Connected, false),
            machine(host("devbox"), "devbox", MachineStatus::Connected, true),
            machine(host("build1"), "build1", MachineStatus::Connecting, false),
            machine(host("mac2"), "mac2", error, false),
            machine(host("win1"), "win1", MachineStatus::Recent, false),
        ], Utc::now());
        let rows: Vec<(&str, &str)> = got.iter().map(|e| (e.id.as_str(), e.label.as_str())).collect();
        assert_eq!(
            rows,
            [
                ("machine:switch-local", "Switch to This Mac"),
                ("machine:switch:build1", "Switch to build1"),
                ("machine:switch:mac2", "Switch to mac2"),
                ("machine:switch:win1", "Switch to win1"),
                // Held: the window's own too (Disconnect sends it home).
                ("machine:disconnect:devbox", "Disconnect from devbox"),
                ("machine:disconnect:build1", "Disconnect from build1"),
                ("machine:disconnect:mac2", "Disconnect from mac2"),
            ]
        );
        assert!(got.iter().all(|e| e.hidden_until_query && e.kind == EntryKind::Action));
        assert_eq!(got[0].subtitle.as_deref(), Some("mac1, this Mac"));
        assert_eq!(got[3].subtitle.as_deref(), Some("Not connected: connect and switch"));
        let dots: Vec<Option<Dot>> = got.iter().map(entry_dot).collect();
        assert_eq!(
            dots[..4],
            [Some(Dot::Green), Some(Dot::Yellow), Some(Dot::Red), Some(Dot::Hollow)]
        );
    }

    #[test]
    fn a_window_on_this_mac_lists_no_switch_to_it() {
        let got = entries(&[
            machine(MachineId::Local, "mac1", MachineStatus::Connected, true),
            machine(host("devbox"), "devbox", MachineStatus::Reconnecting, false),
        ], Utc::now());
        let ids: Vec<&str> = got.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["machine:switch:devbox", "machine:disconnect:devbox"]);
        assert_eq!(got[0].subtitle.as_deref(), Some("Reconnecting"));
    }

    #[test]
    fn an_offline_machine_says_so_and_can_still_be_switched_to() {
        let now = Utc::now();
        let offline = Offline { last_seen: Some(now - chrono::TimeDelta::hours(2)), expired: false };
        let mut recent = machine(host("ohmacky"), "ohmacky", MachineStatus::Recent, false);
        recent.offline = Some(offline);
        let mut up = machine(host("mac2"), "mac2", MachineStatus::Connected, false);
        up.offline = Some(offline);
        let red = MachineStatus::Error(MachineError::Offline(Offline { last_seen: None, expired: false }));
        let got = entries(&[recent, up, machine(host("devbox"), "devbox", red, false)], now);
        let lines: Vec<_> = got.iter().take(3).map(|e| e.subtitle.as_deref().unwrap()).collect();
        assert_eq!(
            lines,
            ["Offline, last seen 2h ago: switch and try anyway", "Connected", "Offline: switch and try anyway"]
        );
    }
}
