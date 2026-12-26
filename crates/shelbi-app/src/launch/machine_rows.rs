//! The desktop New tab's and launch window's machine list
//! (`ms-new-tab-machines`, `Plans/desktop-machine-switcher.md` 5.1 and
//! 5.2): "Projects on <machine>" over the window's machine's projects, then
//! "Remote machines", one row per recent machine, by recency (never by
//! status, so rows don't jump while the screen is open).
//!
//! A row reads the machine's dot, its name ([`MachineNames`]), a line with
//! the far user and host and then what is known about it (why it's red, the
//! projects last open there in this window, when it was last used), and at
//! its trailing edge the status in a word, or Connect for one that isn't
//! held. On a remote window, This Mac comes first (Switch). The window's own
//! machine is never listed.
//!
//! Under those, "On your tailnet": the machines a picker would offer that
//! aren't listed yet ([`tailnet_rows`]), for people who have any.
//!
//! Toolkit-free: the client hands over what its registry and window know
//! ([`MachineFacts`]) and draws the rows. The TUI's launch screen doesn't
//! use it (it has no machines: [`super::LaunchModel::row_count`] leaves them
//! out).

use chrono::{DateTime, Utc};
use shelbi_state::tailnet::Offline;

use super::machines::{Dot, MachineError, MachineId, MachineNames, MachineStatus};
use super::recent::{RecentMachine, RecentRemote};
use super::tailnet_peers::TailnetPeer;
use crate::remote_window::bare_host;

/// The machines section's heading.
pub const MACHINES_HEADING: &str = "Remote machines";
/// The machines section with no machine to list.
pub const MACHINES_EMPTY: &str = "Machines you connect to show here.";
/// The heading over the tailnet's other machines ([`tailnet_rows`]). With none
/// of them it isn't there.
pub const TAILNET_HEADING: &str = "On your tailnet";
/// How many of those show until [`SHOW_ALL_LABEL`] is picked.
pub const TAILNET_SHOWN: usize = 5;
pub const SHOW_ALL_LABEL: &str = "Show all";
/// The local machine's row title, before its name.
pub const THIS_MAC: &str = if cfg!(target_os = "macos") { "This Mac" } else { "This computer" };
/// This Mac's row's trailing word (a remote window's New tab).
pub const SWITCH_WORD: &str = "Switch";
/// A machine that isn't held: its row's button.
pub const CONNECT_LABEL: &str = "Connect";
/// What a machine Tailscale says is offline has at its trailing edge, here
/// and in the machine switcher.
pub const OFFLINE_WORD: &str = "Offline";
/// A row's context menu.
pub const OPEN_IN_NEW_WINDOW: &str = "Open in New Window";
pub const DISCONNECT: &str = "Disconnect";
pub const REMOVE_FROM_RECENTS: &str = "Remove from Recents";

/// The projects section's heading for the machine named `name`
/// ("Projects on mac1", "Projects on devbox").
pub fn projects_heading(name: &str) -> String {
    format!("Projects on {name}")
}

/// What the projects section says on a remote machine whose listing has no
/// project (or hasn't come yet).
pub fn no_projects_on(name: &str) -> String {
    format!("No projects on {name} yet.")
}

/// What a machine row has at its trailing edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trailing {
    /// The status, in `muted` ("Connected", "Can't connect", This Mac's
    /// "Switch").
    Word(&'static str),
    /// A machine that isn't held: a Connect button.
    Connect,
}

/// One row under [`MACHINES_HEADING`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineRow {
    pub id: MachineId,
    /// The name ("devbox", "This Mac · mac1").
    pub title: String,
    /// The far user and host, then what is known ("jlong@devbox · far, api").
    pub subtitle: String,
    pub dot: Dot,
    pub trailing: Trailing,
    /// Whether the app holds the machine (Disconnect rather than Remove from
    /// Recents in its context menu). This Mac is never held.
    pub held: bool,
    /// Set when it's shown as offline.
    pub offline: Option<Offline>,
    /// It's only known from the tailnet ([`tailnet_rows`]).
    pub from_tailnet: bool,
}

impl MachineRow {
    /// The row's spoken label ("devbox, connected", "devbox, offline, last
    /// seen 2h ago", "This Mac, mac1").
    pub fn spoken(&self, status: &MachineStatus, now: DateTime<Utc>) -> String {
        match self.id {
            _ if self.from_tailnet => format!("{}, {}", self.title, self.subtitle.replace(" · ", ", ")),
            MachineId::Local => self.title.replace(" · ", ", "),
            MachineId::Host(_) => format!("{}, {}", self.title, status.spoken_at(self.offline, now)),
        }
    }

    /// The context menu's items, in order.
    pub fn menu(&self) -> Vec<RowMenuItem> {
        match (&self.id, self.held) {
            // There's nothing to forget.
            _ if self.from_tailnet => vec![RowMenuItem::OpenInNewWindow],
            (MachineId::Local, _) => vec![RowMenuItem::OpenInNewWindow],
            (MachineId::Host(_), true) => vec![RowMenuItem::OpenInNewWindow, RowMenuItem::Disconnect],
            (MachineId::Host(_), false) => vec![RowMenuItem::OpenInNewWindow, RowMenuItem::RemoveFromRecents],
        }
    }
}

/// A machine row's context menu item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowMenuItem {
    /// A new window on the machine (connecting it if it isn't).
    OpenInNewWindow,
    /// Let go of a held machine: every window on it goes to this Mac.
    Disconnect,
    /// Forget a machine that isn't held, and its sessions.
    RemoveFromRecents,
}

impl RowMenuItem {
    pub fn label(self) -> &'static str {
        match self {
            RowMenuItem::OpenInNewWindow => OPEN_IN_NEW_WINDOW,
            RowMenuItem::Disconnect => DISCONNECT,
            RowMenuItem::RemoveFromRecents => REMOVE_FROM_RECENTS,
        }
    }

    /// The item's selector suffix.
    pub fn slug(self) -> &'static str {
        match self {
            RowMenuItem::OpenInNewWindow => "new-window",
            RowMenuItem::Disconnect => "disconnect",
            RowMenuItem::RemoveFromRecents => "remove",
        }
    }
}

/// What the client knows about the machines, read when the rows are built.
pub trait MachineFacts {
    /// `host`'s status in the app's registry ([`MachineStatus::Recent`] for
    /// one it doesn't hold).
    fn status(&self, host: &str) -> MachineStatus;
    /// The hosts the registry holds, in any order: listed even when the
    /// recent list lost them (a write that failed, a test's empty list).
    fn held(&self) -> Vec<String>;
    /// The far user on `host`, when the registry's connection knows it.
    fn user(&self, host: &str) -> Option<String>;
    /// What Tailscale says about `host` when that is that it's offline.
    fn offline(&self, host: &str) -> Option<Offline>;
    /// The projects (by name) the window left open on `machine`, in tab
    /// order: its away set there.
    fn open_here(&self, machine: &MachineId) -> Vec<String>;
}

/// Everything a list of machine rows is built from.
pub struct MachineList<'a> {
    /// The window's machine (never listed; This Mac comes first on a remote).
    pub on: &'a MachineId,
    /// This Mac's short host name ([`super::machines::local_name`]).
    pub local_name: &'a str,
    /// The recent machines, newest first ([`super::RecentRemotes::machines`]).
    pub recent: &'a [RecentMachine],
    /// The recent sessions: a host's far user when the registry doesn't know
    /// it.
    pub sessions: &'a [RecentRemote],
    pub now: DateTime<Utc>,
}

impl MachineList<'_> {
    /// The rows, in order: This Mac (on a remote window), then the recent
    /// machines newest first, then any held machine the recent list lacks.
    pub fn rows(&self, facts: &dyn MachineFacts) -> Vec<MachineRow> {
        let mut hosts: Vec<(String, Option<DateTime<Utc>>)> = Vec::new();
        for m in self.recent {
            if !hosts.iter().any(|(h, _)| h == &m.host) {
                hosts.push((m.host.clone(), Some(m.last_connected)));
            }
        }
        let mut held = facts.held();
        held.sort();
        for host in held {
            if !hosts.iter().any(|(h, _)| h == &host) {
                hosts.push((host, None));
            }
        }
        let names = MachineNames::new(
            self.local_name,
            hosts.iter().map(|(h, _)| h.as_str()).chain(self.on.host()),
        );
        let mut rows = Vec::new();
        if !self.on.is_local() {
            rows.push(self.this_mac(facts));
        }
        for (host, last) in hosts {
            if self.on.host() == Some(host.as_str()) {
                continue;
            }
            rows.push(self.row(&host, last, &names, facts));
        }
        rows
    }

    fn this_mac(&self, facts: &dyn MachineFacts) -> MachineRow {
        let open = facts.open_here(&MachineId::Local);
        MachineRow {
            id: MachineId::Local,
            title: format!("{THIS_MAC} · {}", self.local_name),
            subtitle: if open.is_empty() {
                format!("Back to the projects on {}", self.local_name)
            } else {
                open.join(", ")
            },
            dot: super::machines::LOCAL_DOT,
            trailing: Trailing::Word(SWITCH_WORD),
            held: false,
            offline: None,
            from_tailnet: false,
        }
    }

    fn row(&self, host: &str, last: Option<DateTime<Utc>>, names: &MachineNames, facts: &dyn MachineFacts) -> MachineRow {
        let id = MachineId::Host(host.to_string());
        let status = facts.status(host);
        let address = self.address(host, facts);
        let open = facts.open_here(&id);
        let offline = status.offline_or(facts.offline(host));
        let detail = match &status {
            _ if offline.is_some() => offline.map(|o| o.short(self.now)),
            MachineStatus::Error(error) => Some(short_line(error).to_string()),
            _ if !open.is_empty() => Some(open.join(", ")),
            _ => last.map(|at| last_used(at, self.now)),
        };
        MachineRow {
            title: names.name(&id),
            subtitle: match detail {
                Some(detail) => format!("{address} · {detail}"),
                None => address,
            },
            dot: status.dot(),
            trailing: trailing(&status),
            held: status.is_held(),
            offline,
            from_tailnet: false,
            id,
        }
    }

    /// `user@host` for the far side: the registry's user, else a recent
    /// session's on that host, else the host as typed (it may carry one).
    fn address(&self, host: &str, facts: &dyn MachineFacts) -> String {
        if host.contains('@') {
            return host.to_string();
        }
        let user = facts.user(host).filter(|u| !u.is_empty()).or_else(|| {
            self.sessions
                .iter()
                .find(|r| r.session.host == host && !r.session.user.is_empty())
                .map(|r| r.session.user.clone())
        });
        match user {
            Some(user) => format!("{user}@{}", bare_host(host)),
            None => host.to_string(),
        }
    }
}

/// The rows under [`TAILNET_HEADING`], in the order the machines come in: the
/// ones `listed` above doesn't have, nor the machine the window is `on`. None
/// is connected, since a connected machine is listed above.
pub fn tailnet_rows(peers: &[TailnetPeer], on: &MachineId, listed: &[MachineRow], now: DateTime<Utc>) -> Vec<MachineRow> {
    let is_new = |p: &&TailnetPeer| {
        on.host() != Some(p.host.as_str()) && !listed.iter().any(|row| row.id.host() == Some(p.host.as_str()))
    };
    let row = |p: &TailnetPeer| MachineRow {
        id: MachineId::Host(p.host.clone()),
        title: p.name.clone(),
        subtitle: match p.state_line(now) {
            Some(state) => format!("{} · {state}", p.os_label()),
            None => p.os_label().to_string(),
        },
        dot: MachineStatus::Recent.dot(),
        trailing: Trailing::Connect,
        held: false,
        offline: p.offline(),
        from_tailnet: true,
    };
    peers.iter().filter(is_new).map(row).collect()
}

/// A row's trailing edge for a machine in `status`.
pub fn trailing(status: &MachineStatus) -> Trailing {
    match status {
        MachineStatus::Recent => Trailing::Connect,
        MachineStatus::Connecting => Trailing::Word("Connecting…"),
        MachineStatus::Connected => Trailing::Word("Connected"),
        MachineStatus::Reconnecting => Trailing::Word("Reconnecting…"),
        MachineStatus::Error(MachineError::Offline(_)) => Trailing::Word(OFFLINE_WORD),
        MachineStatus::Error(_) => Trailing::Word("Can't connect"),
    }
}

/// Why a machine is red, in the few words a row's second line has room for.
/// Every error has one (no wildcard).
pub fn short_line(error: &MachineError) -> &'static str {
    match error {
        MachineError::Unreachable { retrying: true } => "Can't reach it, still trying",
        MachineError::Unreachable { retrying: false } => "Can't reach it",
        MachineError::Offline(_) => "offline",
        MachineError::SignIn { .. } => "Needs you to sign in",
        MachineError::NeedsApproval { .. } => "Needs approval",
        MachineError::HostKey => "Its host key isn't trusted",
        MachineError::NoShelbi => "Shelbi isn't installed there",
        MachineError::NotNative { .. } => "Runs another version of Shelbi",
        MachineError::Changed { .. } => "Shelbi there changed",
        MachineError::DaemonStopped => "Shelbi isn't running there",
        MachineError::Failed(_) => "Couldn't connect",
    }
}

/// When a machine was last connected, in words ("last used 3 days ago").
pub fn last_used(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let ago = now - at;
    let plural = |n: i64, unit: &str| {
        if n == 1 {
            format!("1 {unit} ago")
        } else {
            format!("{n} {unit}s ago")
        }
    };
    let when = if ago.num_minutes() < 1 {
        "just now".to_string()
    } else if ago.num_hours() < 1 {
        plural(ago.num_minutes(), "minute")
    } else if ago.num_days() < 1 {
        plural(ago.num_hours(), "hour")
    } else if ago.num_days() == 1 {
        "yesterday".to_string()
    } else if ago.num_days() < 7 {
        plural(ago.num_days(), "day")
    } else if ago.num_days() < 35 {
        plural(ago.num_days() / 7, "week")
    } else {
        format!("on {}", at.format("%b %-d, %Y"))
    };
    format!("last used {when}")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use chrono::TimeZone;

    use super::*;
    use crate::launch::test_support::approve_at;
    use crate::launch::RemoteSession;

    #[derive(Default)]
    struct Facts {
        status: BTreeMap<String, MachineStatus>,
        users: BTreeMap<String, String>,
        open: BTreeMap<MachineId, Vec<String>>,
        offline: BTreeMap<String, Offline>,
    }

    impl MachineFacts for Facts {
        fn status(&self, host: &str) -> MachineStatus {
            self.status.get(host).cloned().unwrap_or(MachineStatus::Recent)
        }
        fn held(&self) -> Vec<String> {
            self.status.iter().filter(|(_, s)| s.is_held()).map(|(h, _)| h.clone()).collect()
        }
        fn user(&self, host: &str) -> Option<String> {
            self.users.get(host).cloned()
        }
        fn offline(&self, host: &str) -> Option<Offline> {
            self.offline.get(host).copied()
        }
        fn open_here(&self, machine: &MachineId) -> Vec<String> {
            self.open.get(machine).cloned().unwrap_or_default()
        }
    }

    fn at(day: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, day, 9, 0, 0).unwrap()
    }

    fn recent(host: &str, day: u32) -> RecentMachine {
        RecentMachine {
            host: host.into(),
            last_connected: at(day),
        }
    }

    fn session(host: &str, user: &str) -> RecentRemote {
        RecentRemote {
            session: RemoteSession {
                host: host.into(),
                user: user.into(),
                project: "far".into(),
                label: None,
                path: "~/far".into(),
            },
            last_connected: at(1),
        }
    }

    fn host(h: &str) -> MachineId {
        MachineId::Host(h.into())
    }

    fn rows(on: &MachineId, recent: &[RecentMachine], sessions: &[RecentRemote], facts: &Facts) -> Vec<MachineRow> {
        MachineList {
            on,
            local_name: "mac1",
            recent,
            sessions,
            now: at(12),
        }
        .rows(facts)
    }

    #[test]
    fn the_rows_follow_recency_not_status() {
        let mut facts = Facts::default();
        facts.status.insert("devbox".into(), MachineStatus::Connected);
        facts
            .status
            .insert("mac2".into(), MachineStatus::Error(MachineError::DaemonStopped));
        facts.users.insert("devbox".into(), "jlong".into());
        facts.open.insert(host("devbox"), vec!["Shelbi".into(), "api".into()]);
        let recent = [recent("win1", 11), recent("devbox", 10), recent("mac2", 2)];
        let sessions = [session("win1", "jlong"), session("mac2", "jlong")];
        let got = rows(&MachineId::Local, &recent, &sessions, &facts);
        let ids: Vec<_> = got.iter().map(|r| r.id.clone()).collect();
        assert_eq!(ids, [host("win1"), host("devbox"), host("mac2")], "newest first, whatever the status");

        assert_eq!(got[0].title, "win1");
        assert_eq!(got[0].subtitle, "jlong@win1 · last used yesterday");
        assert_eq!((got[0].dot, got[0].trailing, got[0].held), (Dot::Hollow, Trailing::Connect, false));

        assert_eq!(got[1].subtitle, "jlong@devbox · Shelbi, api", "the projects open there in this window");
        assert_eq!((got[1].dot, got[1].trailing, got[1].held), (Dot::Green, Trailing::Word("Connected"), true));

        assert_eq!(got[2].subtitle, "jlong@mac2 · Shelbi isn't running there", "red says why");
        assert_eq!((got[2].dot, got[2].trailing), (Dot::Red, Trailing::Word("Can't connect")));
    }

    #[test]
    fn a_remote_window_lists_this_mac_first_and_never_itself() {
        let mut facts = Facts::default();
        facts.status.insert("devbox".into(), MachineStatus::Connected);
        facts.status.insert("build1".into(), MachineStatus::Connecting);
        facts.open.insert(MachineId::Local, vec!["alpha".into(), "beta".into()]);
        let recent = [recent("devbox", 11), recent("build1", 3)];
        let got = rows(&host("devbox"), &recent, &[], &facts);
        let ids: Vec<_> = got.iter().map(|r| r.id.clone()).collect();
        assert_eq!(ids, [MachineId::Local, host("build1")]);
        assert_eq!(got[0].title, format!("{THIS_MAC} · mac1"));
        assert_eq!(got[0].subtitle, "alpha, beta");
        assert_eq!((got[0].dot, got[0].trailing, got[0].held), (Dot::Green, Trailing::Word(SWITCH_WORD), false));
        assert_eq!(got[1].trailing, Trailing::Word("Connecting…"));
        assert_eq!(got[1].dot, Dot::Yellow);
        assert_eq!(got[1].subtitle, "build1 · last used 1 week ago", "no user known");

        // Nothing left there: This Mac says where it goes.
        let got = rows(&host("devbox"), &recent, &[], &Facts::default());
        assert_eq!(got[0].subtitle, "Back to the projects on mac1");
    }

    #[test]
    fn a_held_machine_the_recent_list_lacks_is_still_listed() {
        let mut facts = Facts::default();
        facts.status.insert("ghost".into(), MachineStatus::Reconnecting);
        let got = rows(&MachineId::Local, &[recent("devbox", 11)], &[], &facts);
        let ids: Vec<_> = got.iter().map(|r| r.id.clone()).collect();
        assert_eq!(ids, [host("devbox"), host("ghost")], "after the recent ones");
        assert_eq!(got[1].subtitle, "ghost", "no time to tell");
        assert_eq!(got[1].trailing, Trailing::Word("Reconnecting…"));
    }

    #[test]
    fn two_hosts_with_one_bare_name_show_in_full() {
        let recent = [recent("jlong@devbox", 11), recent("root@devbox", 10), recent("win1", 9)];
        let got = rows(&MachineId::Local, &recent, &[], &Facts::default());
        let titles: Vec<_> = got.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, ["jlong@devbox", "root@devbox", "win1"]);
        assert!(got[0].subtitle.starts_with("jlong@devbox · "), "a typed user is the address");
    }

    #[test]
    fn nothing_recent_and_nothing_held_lists_nothing() {
        assert!(rows(&MachineId::Local, &[], &[], &Facts::default()).is_empty());
    }

    #[test]
    fn the_context_menu_offers_disconnect_only_while_held() {
        let mut facts = Facts::default();
        facts.status.insert("devbox".into(), MachineStatus::Connected);
        let got = rows(&host("mac2"), &[recent("devbox", 11), recent("win1", 2)], &[], &facts);
        assert_eq!(got[0].menu(), [RowMenuItem::OpenInNewWindow], "This Mac");
        assert_eq!(got[1].menu(), [RowMenuItem::OpenInNewWindow, RowMenuItem::Disconnect]);
        assert_eq!(got[2].menu(), [RowMenuItem::OpenInNewWindow, RowMenuItem::RemoveFromRecents]);
        assert_eq!(got[1].spoken(&MachineStatus::Connected, at(12)), "devbox, connected");
    }

    #[test]
    fn the_tailnet_rows_are_the_machines_not_listed_above() {
        use shelbi_state::tailnet::PeerState;
        let peer = |name: &str, host: &str, state| TailnetPeer {
            name: name.into(),
            os: "linux".into(),
            host: host.into(),
            state,
            last_seen: (state == PeerState::Offline).then(|| at(12) - chrono::TimeDelta::hours(2)),
            ..Default::default()
        };
        let peers = [
            peer("devbox", "jlong@devbox", PeerState::Online),
            peer("mac2", "mac2", PeerState::Online),
            peer("pi", "pi.tail0000.ts.net", PeerState::Unknown),
            peer("ohmacky", "ohmacky", PeerState::Offline),
            peer("here", "here", PeerState::Online),
        ];
        let on = host("here");
        let above = rows(&on, &[recent("jlong@devbox", 11)], &[], &Facts::default());
        let got = tailnet_rows(&peers, &on, &above, at(12));
        let lines: Vec<_> = got.iter().map(|r| (r.title.as_str(), r.subtitle.as_str())).collect();
        assert_eq!(lines, [("mac2", "Linux · online"), ("pi", "Linux"), ("ohmacky", "Linux · offline · last seen 2h ago")]);
        assert_eq!(got[1].id, host("pi.tail0000.ts.net"), "connects to what SSH knows it by");
        assert!(got.iter().all(|r| (r.dot, r.trailing) == (Dot::Hollow, Trailing::Connect)));
        assert_eq!(got[0].menu(), [RowMenuItem::OpenInNewWindow], "nothing to forget");
        assert_eq!(got[2].spoken(&MachineStatus::Recent, at(12)), "ohmacky, Linux, offline, last seen 2h ago");
        assert!(tailnet_rows(&[], &on, &above, at(12)).is_empty());
    }

    #[test]
    fn every_error_has_a_short_line_without_dashes() {
        for error in [
            MachineError::Unreachable { retrying: true },
            MachineError::Unreachable { retrying: false },
            MachineError::Offline(Offline { last_seen: None, expired: false }),
            MachineError::SignIn { asked: true },
            MachineError::NeedsApproval { link: approve_at("https://login.tailscale.com/a/1") },
            MachineError::HostKey,
            MachineError::NoShelbi,
            MachineError::NotNative { notice: "x".into() },
            MachineError::Changed { notice: "x".into() },
            MachineError::DaemonStopped,
            MachineError::Failed("ssh exploded".into()),
        ] {
            let line = short_line(&error);
            assert!(!line.is_empty() && !line.contains('—'), "{error:?}: {line}");
        }
    }

    #[test]
    fn last_used_reads_in_words() {
        let now = at(12);
        let cases = [
            (now - chrono::Duration::seconds(20), "last used just now"),
            (now - chrono::Duration::minutes(1), "last used 1 minute ago"),
            (now - chrono::Duration::minutes(5), "last used 5 minutes ago"),
            (now - chrono::Duration::hours(3), "last used 3 hours ago"),
            (now - chrono::Duration::days(1), "last used yesterday"),
            (now - chrono::Duration::days(3), "last used 3 days ago"),
            (now - chrono::Duration::days(14), "last used 2 weeks ago"),
            (Utc.with_ymd_and_hms(2026, 1, 5, 9, 0, 0).unwrap(), "last used on Jan 5, 2026"),
        ];
        for (then, want) in cases {
            assert_eq!(last_used(then, now), want);
        }
    }

    #[test]
    fn an_offline_machine_says_since_when_held_or_not() {
        let offline = Offline { last_seen: Some(at(12) - chrono::TimeDelta::hours(2)), expired: false };
        let mut facts = Facts::default();
        for name in ["ohmacky", "mac2", "devbox"] {
            facts.offline.insert(name.into(), offline);
        }
        facts.status.insert("mac2".into(), MachineStatus::Connected);
        facts.status.insert("devbox".into(), MachineStatus::Error(MachineError::Offline(offline)));
        facts.open.insert(host("devbox"), vec!["Shelbi".into()]);
        let recents = [recent("ohmacky", 11), recent("mac2", 10), recent("devbox", 9)];
        let got = rows(&MachineId::Local, &recents, &[session("ohmacky", "jlong")], &facts);

        assert_eq!(got[0].subtitle, "jlong@ohmacky · offline · last seen 2h ago");
        assert_eq!((got[0].dot, got[0].trailing), (Dot::Hollow, Trailing::Connect), "it can still be tried");
        assert_eq!(got[0].spoken(&MachineStatus::Recent, at(12)), "ohmacky, offline, last seen 2h ago");

        assert_eq!(got[1].subtitle, "mac2 · last used 2 days ago", "a live link knows better");
        assert_eq!(got[1].spoken(&MachineStatus::Connected, at(12)), "mac2, connected");

        assert_eq!(got[2].subtitle, "devbox · offline · last seen 2h ago");
        assert_eq!((got[2].dot, got[2].trailing), (Dot::Red, Trailing::Word("Offline")));
    }
}
