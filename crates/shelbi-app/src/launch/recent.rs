//! The recent remote sessions: the remote projects connected to lately,
//! newest first, kept in `<SHELBI_HOME>/recent-remotes.json`.
//!
//! The list holds one entry per session ([`RemoteSession::same_session`]):
//! connecting again moves it to the top with the folder and name it has
//! now. It keeps the [`MAX_RECENT_REMOTES`] newest and drops the rest.
//!
//! The same file keeps the recent **machines** (the desktop's machine
//! switcher and New tab), under a `machines` key beside `sessions`:
//!
//! ```json
//! { "sessions": [ … ],
//!   "machines": [ { "host": "devbox", "last_connected": "2026-12-11T…Z" } ] }
//! ```
//!
//! [`RecentRemotes::machines`] is the union of that list and the hosts of
//! the sessions, so a file from before it (no `machines`) yields its hosts
//! with no migration. A reader that doesn't know the key (an older build)
//! ignores it: the file's shape denies no unknown fields. An older build
//! that saves the file drops the key; the machines its sessions name come
//! back from them.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::machines::MachineId;
use super::remote::RemoteSession;

/// The file under the Shelbi home. The tailnet status reads its hosts too.
pub use shelbi_state::tailnet::RECENT_REMOTES_FILE;

/// How many sessions the list keeps.
pub const MAX_RECENT_REMOTES: usize = 8;

/// How many machines [`RecentRemotes::machines`] lists, apart from the
/// sessions' own cap, so one host with many projects can't push every
/// other machine off the list.
pub const MAX_RECENT_MACHINES: usize = 8;

/// A session connected to before, and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentRemote {
    #[serde(flatten)]
    pub session: RemoteSession,
    pub last_connected: DateTime<Utc>,
}

/// A machine connected to before, and when: the host exactly as the link
/// is keyed by it (an alias and `user@host` for one box are two machines).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentMachine {
    pub host: String,
    pub last_connected: DateTime<Utc>,
}

impl RecentMachine {
    /// The machine this entry is.
    pub fn id(&self) -> MachineId {
        MachineId::Host(self.host.clone())
    }
}

/// The file's shape: lists under keys, so it can grow fields. It must never
/// deny unknown fields: older builds and the TUI read files newer builds
/// wrote.
#[derive(Debug, Default, Serialize, Deserialize)]
struct RecentFile {
    #[serde(default)]
    sessions: Vec<RecentRemote>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    machines: Vec<RecentMachine>,
}

/// Where the recent remote sessions are kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentRemotes {
    /// `None`: nothing is remembered (no Shelbi home).
    path: Option<PathBuf>,
}

impl RecentRemotes {
    /// The list in the Shelbi home.
    pub fn live() -> RecentRemotes {
        RecentRemotes {
            path: shelbi_state::shelbi_home()
                .ok()
                .map(|home| home.join(RECENT_REMOTES_FILE)),
        }
    }

    /// No list: nothing loads and nothing is remembered (a client's tests,
    /// which never touch the real home).
    pub fn none() -> RecentRemotes {
        RecentRemotes { path: None }
    }

    /// The list in `path`.
    pub fn at(path: impl Into<PathBuf>) -> RecentRemotes {
        RecentRemotes {
            path: Some(path.into()),
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// The sessions, newest first. Empty when the file is missing or
    /// unreadable (the launch screen never fails over it). A file edited by
    /// hand is put back in order, de-duplicated and capped.
    pub fn load(&self) -> Vec<RecentRemote> {
        self.read().sessions
    }

    /// The recent machines, newest first: the ones remembered
    /// ([`remember_machine`](Self::remember_machine)) and the hosts of the
    /// sessions, each once with its newest time, at most
    /// [`MAX_RECENT_MACHINES`]. Empty when the file is missing or
    /// unreadable.
    pub fn machines(&self) -> Vec<RecentMachine> {
        let file = self.read();
        let from_sessions = file.sessions.iter().map(|r| RecentMachine {
            host: r.session.host.clone(),
            last_connected: r.last_connected,
        });
        normalize_machines(file.machines.into_iter().chain(from_sessions).collect())
    }

    /// The file as read, each list put back in order, de-duplicated and
    /// capped. Empty when missing or unreadable.
    fn read(&self) -> RecentFile {
        let Some(path) = &self.path else {
            return RecentFile::default();
        };
        let file: RecentFile = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        RecentFile {
            sessions: normalize(file.sessions),
            machines: normalize_machines(file.machines),
        }
    }

    /// Remember connecting to `session` at `now`: it moves to the top,
    /// replacing its earlier entry. Returns the list as saved.
    pub fn remember(
        &self,
        session: RemoteSession,
        now: DateTime<Utc>,
    ) -> std::io::Result<Vec<RecentRemote>> {
        let mut file = self.read();
        file.sessions.insert(
            0,
            RecentRemote {
                session,
                last_connected: now,
            },
        );
        file.sessions = normalize(file.sessions);
        Ok(self.save(file)?.sessions)
    }

    /// Drop `session` from the list. Returns the list as saved. Its machine
    /// stays a recent machine.
    pub fn forget(&self, session: &RemoteSession) -> std::io::Result<Vec<RecentRemote>> {
        let mut file = self.read();
        file.sessions.retain(|r| !r.session.same_session(session));
        Ok(self.save(file)?.sessions)
    }

    /// Remember connecting to the machine `host` at `now` (any successful
    /// connect: the switcher, the New tab, the Connect dialog, a restore):
    /// it moves to the top. Returns the recent machines as
    /// [`machines`](Self::machines) reads them after the save.
    pub fn remember_machine(&self, host: &str, now: DateTime<Utc>) -> std::io::Result<Vec<RecentMachine>> {
        let mut file = self.read();
        file.machines.insert(
            0,
            RecentMachine {
                host: host.to_string(),
                last_connected: now,
            },
        );
        file.machines = normalize_machines(file.machines);
        self.save(file)?;
        Ok(self.machines())
    }

    /// Forget the machine `host` (Remove from Recents): the machine and every
    /// session on it, or it would come back from them. Other machines and
    /// their sessions are kept. Returns the recent machines after the save.
    pub fn forget_machine(&self, host: &str) -> std::io::Result<Vec<RecentMachine>> {
        let mut file = self.read();
        file.machines.retain(|m| m.host != host);
        file.sessions.retain(|r| r.session.host != host);
        self.save(file)?;
        Ok(self.machines())
    }

    /// Write the file whole, through a temporary file of this process's own
    /// so two clients saving at once never interleave.
    fn save(&self, file: RecentFile) -> std::io::Result<RecentFile> {
        let Some(path) = &self.path else {
            return Ok(file);
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_string_pretty(&file).map_err(std::io::Error::other)?;
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)?;
        Ok(file)
    }
}

/// Newest first, one entry per host string (the newest wins), at most
/// [`MAX_RECENT_MACHINES`].
fn normalize_machines(mut machines: Vec<RecentMachine>) -> Vec<RecentMachine> {
    machines.sort_by_key(|m| std::cmp::Reverse(m.last_connected));
    let mut out: Vec<RecentMachine> = Vec::with_capacity(machines.len());
    for machine in machines {
        if !out.iter().any(|kept| kept.host == machine.host) {
            out.push(machine);
        }
    }
    out.truncate(MAX_RECENT_MACHINES);
    out
}

/// Newest first, one entry per session (the newest wins), at most
/// [`MAX_RECENT_REMOTES`].
fn normalize(mut sessions: Vec<RecentRemote>) -> Vec<RecentRemote> {
    // Stable, so of two entries connected at the same instant the one
    // listed first (the one just remembered) stays first.
    sessions.sort_by_key(|r| std::cmp::Reverse(r.last_connected));
    let mut out: Vec<RecentRemote> = Vec::with_capacity(sessions.len());
    for recent in sessions {
        if !out.iter().any(|kept| kept.session.same_session(&recent.session)) {
            out.push(recent);
        }
    }
    out.truncate(MAX_RECENT_REMOTES);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launch::test_support::Sandbox;
    use chrono::TimeZone;

    fn session(host: &str, project: &str) -> RemoteSession {
        RemoteSession {
            host: host.into(),
            user: "jlong".into(),
            project: project.into(),
            label: None,
            path: format!("~/Workspaces/{project}"),
        }
    }

    fn at(minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 28, 12, minute, 0).unwrap()
    }

    fn projects(list: &[RecentRemote]) -> Vec<String> {
        list.iter()
            .map(|r| format!("{}:{}", r.session.host, r.session.project))
            .collect()
    }

    #[test]
    fn the_live_list_lives_in_the_shelbi_home() {
        let sandbox = Sandbox::new("recent-live");
        let recents = RecentRemotes::live();
        assert_eq!(recents.path(), Some(sandbox.home().join(RECENT_REMOTES_FILE).as_path()));
        assert!(recents.load().is_empty(), "no file yet reads as empty");

        recents.remember(session("devbox", "shelbi"), at(1)).unwrap();
        // A fresh handle reads what the first one saved.
        let reread = RecentRemotes::live().load();
        assert_eq!(projects(&reread), ["devbox:shelbi"]);
        assert_eq!(reread[0].last_connected, at(1));
    }

    #[test]
    fn reconnecting_moves_a_session_to_the_top_without_a_duplicate() {
        let sandbox = Sandbox::new("recent-dedup");
        let recents = RecentRemotes::at(sandbox.home().join("r.json"));
        recents.remember(session("devbox", "shelbi"), at(1)).unwrap();
        recents.remember(session("devbox", "web"), at(2)).unwrap();
        let mut moved = session("devbox", "shelbi");
        moved.path = "/srv/shelbi".into();
        let saved = recents.remember(moved, at(3)).unwrap();

        assert_eq!(projects(&saved), ["devbox:shelbi", "devbox:web"]);
        assert_eq!(saved[0].session.path, "/srv/shelbi", "the newest folder wins");
        assert_eq!(recents.load(), saved);
    }

    #[test]
    fn the_list_keeps_only_the_newest() {
        let sandbox = Sandbox::new("recent-cap");
        let recents = RecentRemotes::at(sandbox.home().join("r.json"));
        for i in 0..(MAX_RECENT_REMOTES as u32 + 3) {
            recents.remember(session("devbox", &format!("p{i}")), at(i)).unwrap();
        }
        let list = recents.load();
        assert_eq!(list.len(), MAX_RECENT_REMOTES);
        assert_eq!(list[0].session.project, format!("p{}", MAX_RECENT_REMOTES + 2));
        assert_eq!(list.last().unwrap().session.project, "p3");
    }

    #[test]
    fn a_hand_edited_or_broken_file_never_fails_the_load() {
        let sandbox = Sandbox::new("recent-broken");
        let path = sandbox.home().join("r.json");
        let recents = RecentRemotes::at(&path);

        std::fs::write(&path, "not json").unwrap();
        assert!(recents.load().is_empty());

        // Out of order and doubled up: read back newest first, once each.
        let file = RecentFile {
            machines: Vec::new(),
            sessions: vec![
                RecentRemote { session: session("devbox", "web"), last_connected: at(1) },
                RecentRemote { session: session("devbox", "shelbi"), last_connected: at(5) },
                RecentRemote { session: session("devbox", "web"), last_connected: at(3) },
            ],
        };
        std::fs::write(&path, serde_json::to_string(&file).unwrap()).unwrap();
        let list = recents.load();
        assert_eq!(projects(&list), ["devbox:shelbi", "devbox:web"]);
        assert_eq!(list[1].last_connected, at(3));
    }

    #[test]
    fn forgetting_drops_the_session() {
        let sandbox = Sandbox::new("recent-forget");
        let recents = RecentRemotes::at(sandbox.home().join("r.json"));
        recents.remember(session("devbox", "shelbi"), at(1)).unwrap();
        recents.remember(session("build", "shelbi"), at(2)).unwrap();
        let saved = recents.forget(&session("devbox", "shelbi")).unwrap();
        assert_eq!(projects(&saved), ["build:shelbi"]);
        assert_eq!(recents.load(), saved);
    }

    #[test]
    fn the_file_stores_each_field_by_name() {
        let sandbox = Sandbox::new("recent-shape");
        let path = sandbox.home().join("r.json");
        RecentRemotes::at(&path)
            .remember(session("devbox", "shelbi"), at(7))
            .unwrap();
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let entry = &json["sessions"][0];
        assert_eq!(entry["host"], "devbox");
        assert_eq!(entry["user"], "jlong");
        assert_eq!(entry["project"], "shelbi");
        assert_eq!(entry["path"], "~/Workspaces/shelbi");
        assert_eq!(entry["last_connected"], "2026-10-28T12:07:00Z");
    }

    fn hosts(list: &[RecentMachine]) -> Vec<&str> {
        list.iter().map(|m| m.host.as_str()).collect()
    }

    /// A file exactly as builds before the machines list wrote it.
    const OLD_FILE: &str = r#"{
  "sessions": [
    { "host": "devbox", "user": "jlong", "project": "shelbi",
      "path": "~/Workspaces/shelbi", "last_connected": "2026-10-28T12:05:00Z" },
    { "host": "build1", "user": "ci", "project": "api", "label": "API",
      "path": "/srv/api", "last_connected": "2026-10-28T12:03:00Z" },
    { "host": "devbox", "user": "jlong", "project": "web",
      "path": "~/Workspaces/web", "last_connected": "2026-10-28T12:01:00Z" }
  ]
}"#;

    #[test]
    fn recent_machines_derive_from_old_sessions() {
        // Catalog row 24: an older build's file loads unchanged and yields
        // its hosts, newest first, once each.
        let sandbox = Sandbox::new("recent-old-file");
        let path = sandbox.home().join("r.json");
        std::fs::write(&path, OLD_FILE).unwrap();
        let recents = RecentRemotes::at(&path);

        assert_eq!(projects(&recents.load()), ["devbox:shelbi", "build1:api", "devbox:web"]);
        let machines = recents.machines();
        assert_eq!(hosts(&machines), ["devbox", "build1"]);
        assert_eq!(machines[0].last_connected, at(5), "a host's newest session dates it");
        assert_eq!(machines[0].id(), MachineId::Host("devbox".into()));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), OLD_FILE, "reading writes nothing");
    }

    #[test]
    fn the_tui_loads_a_file_with_machines() {
        // Catalog row 24: the sessions read the same with `machines` (and
        // a key from some later build) beside them.
        let sandbox = Sandbox::new("recent-new-file");
        let path = sandbox.home().join("r.json");
        let mut json: serde_json::Value = serde_json::from_str(OLD_FILE).unwrap();
        json["machines"] = serde_json::json!([{ "host": "win1", "last_connected": "2026-10-28T12:09:00Z" }]);
        json["later"] = serde_json::json!({ "anything": true });
        std::fs::write(&path, json.to_string()).unwrap();

        let recents = RecentRemotes::at(&path);
        assert_eq!(projects(&recents.load()), ["devbox:shelbi", "build1:api", "devbox:web"]);
        assert_eq!(hosts(&recents.machines()), ["win1", "devbox", "build1"]);

        // A build that knows only the sessions (the shape before this one)
        // reads it too.
        #[derive(Deserialize)]
        struct OldShape {
            sessions: Vec<RecentRemote>,
        }
        let old: OldShape = serde_json::from_value(json).unwrap();
        assert_eq!(old.sessions.len(), 3);
    }

    #[test]
    fn remembering_a_machine_moves_it_to_the_top_once() {
        let sandbox = Sandbox::new("recent-machine-top");
        let recents = RecentRemotes::at(sandbox.home().join("r.json"));
        recents.remember(session("devbox", "shelbi"), at(1)).unwrap();
        recents.remember_machine("build1", at(2)).unwrap();
        let saved = recents.remember_machine("devbox", at(3)).unwrap();
        assert_eq!(hosts(&saved), ["devbox", "build1"]);
        assert_eq!(saved[0].last_connected, at(3));
        assert_eq!(recents.machines(), saved);

        // A machine with no session of its own is still listed (a native
        // connect records no session).
        let only = recents.remember_machine("win1", at(4)).unwrap();
        assert_eq!(hosts(&only), ["win1", "devbox", "build1"]);
    }

    #[test]
    fn saving_sessions_keeps_the_machines_and_back() {
        let sandbox = Sandbox::new("recent-machine-keep");
        let recents = RecentRemotes::at(sandbox.home().join("r.json"));
        recents.remember_machine("win1", at(1)).unwrap();
        recents.remember(session("devbox", "shelbi"), at(2)).unwrap();
        recents.forget(&session("devbox", "shelbi")).unwrap();
        assert_eq!(hosts(&recents.machines()), ["win1"], "a session save kept the machine");

        recents.remember(session("devbox", "web"), at(3)).unwrap();
        recents.remember_machine("build1", at(4)).unwrap();
        assert_eq!(projects(&recents.load()), ["devbox:web"], "a machine save kept the session");
    }

    #[test]
    fn forget_machine_drops_its_sessions() {
        // Catalog row 25: removed, it doesn't come back from its sessions.
        let sandbox = Sandbox::new("recent-machine-forget");
        let recents = RecentRemotes::at(sandbox.home().join("r.json"));
        recents.remember(session("devbox", "shelbi"), at(1)).unwrap();
        recents.remember(session("devbox", "web"), at(2)).unwrap();
        recents.remember(session("build1", "api"), at(3)).unwrap();
        recents.remember_machine("devbox", at(4)).unwrap();
        recents.remember_machine("jlong@devbox", at(5)).unwrap();

        let left = recents.forget_machine("devbox").unwrap();
        assert_eq!(hosts(&left), ["jlong@devbox", "build1"], "only that exact host goes");
        assert_eq!(projects(&recents.load()), ["build1:api"]);
        assert_eq!(recents.machines(), left);

        // Forgetting what isn't there is harmless.
        assert_eq!(recents.forget_machine("nowhere").unwrap(), left);
    }

    #[test]
    fn the_machines_cap_apart_from_the_sessions() {
        let sandbox = Sandbox::new("recent-machine-cap");
        let recents = RecentRemotes::at(sandbox.home().join("r.json"));
        // One busy host fills the sessions.
        for i in 0..MAX_RECENT_REMOTES as u32 {
            recents.remember(session("devbox", &format!("p{i}")), at(i)).unwrap();
        }
        for i in 0..(MAX_RECENT_MACHINES as u32 + 2) {
            recents.remember_machine(&format!("m{i}"), at(20 + i)).unwrap();
        }
        let machines = recents.machines();
        assert_eq!(machines.len(), MAX_RECENT_MACHINES);
        assert_eq!(machines[0].host, format!("m{}", MAX_RECENT_MACHINES + 1));
        assert!(!hosts(&machines).contains(&"devbox"), "the oldest falls off: {machines:?}");
        assert_eq!(recents.load().len(), MAX_RECENT_REMOTES, "the sessions keep their own cap");

        // The stored list is capped too.
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(recents.path().unwrap()).unwrap()).unwrap();
        assert_eq!(json["machines"].as_array().unwrap().len(), MAX_RECENT_MACHINES);
    }

    #[test]
    fn two_aliases_for_one_box_are_two_recent_machines() {
        // Catalog row 23: keyed by the host string, as the link is.
        let sandbox = Sandbox::new("recent-machine-alias");
        let recents = RecentRemotes::at(sandbox.home().join("r.json"));
        recents.remember_machine("devbox", at(1)).unwrap();
        recents.remember_machine("jlong@devbox", at(2)).unwrap();
        assert_eq!(hosts(&recents.machines()), ["jlong@devbox", "devbox"]);
    }

    #[test]
    fn without_a_home_nothing_is_remembered() {
        let none = RecentRemotes::none();
        assert!(none.remember_machine("devbox", at(1)).unwrap().is_empty());
        assert!(none.machines().is_empty());
        assert!(none.forget_machine("devbox").unwrap().is_empty());
    }
}
