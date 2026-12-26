//! Keeping a page's layout and bringing its panes back (`Plans/split-panes.md`
//! 2.4 and 2.5, `sp-desktop-restore`).
//!
//! - **Where**: a project tab's layouts, one per page, are in the project's
//!   `panes.json` (`shelbi_app::panes::store`), here or under
//!   `remote/<host>/` for a remote project. A shell tab has no project: its
//!   layout is saved with the window (`WindowState::shell_tabs`).
//! - **When**: [`SAVE_DELAY`](shelbi_app::panes::store::SAVE_DELAY) after
//!   the last change (a burst of resizes is one write), as its page or tab
//!   leaves, and on quit.
//! - **Restore**: each session pane's name is looked up first, off the UI
//!   thread ([`look_for_session`]). A live session attaches with its replay;
//!   a shell that exited cleanly while nobody watched closes; anything else
//!   keeps a card saying how it ended, with Relaunch ([`outcome`]). Nothing
//!   relaunches by itself, but for a shell tab's shell (`restore-session`):
//!   its session gone (a reboot, a full quit), it starts afresh where it
//!   last was ([`outcome_in`], [`fresh_launch`]), so the tab comes back as
//!   it was left.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use shelbi_app::panes::remote::FarProbe;
use shelbi_app::panes::store::{self as layouts, Client, Loaded, SavedLayout};
use shelbi_app::panes::{self, LaunchKind, PaneLaunch, TabKind};
use shelbi_app::session::pane::EXIT_WAIT;
use shelbi_app::session::{PaneEnded, PaneProbe};

use super::set::{Ended, PaneSet};

/// What a look under a pane's name found.
#[derive(Debug, Clone)]
// A one-off answer, never stored in bulk. `Gone` sits just past the lint's
// 200-byte line on Windows only, where paths and times are larger.
#[allow(clippy::large_enum_variant)]
pub enum Found {
    /// A live session.
    Live,
    /// One on its way out: in a moment it is gone.
    Exiting,
    /// Its machine can't be reached now (a remote tab's link is down).
    Unreachable,
    /// None runs under the name, and this is how the last one ended.
    Gone(PaneEnded),
}

impl From<PaneProbe> for Found {
    fn from(probe: PaneProbe) -> Found {
        match probe {
            PaneProbe::Live(_) => Found::Live,
            PaneProbe::Exiting => Found::Exiting,
            PaneProbe::Gone(ended) => Found::Gone(ended),
        }
    }
}

impl From<FarProbe> for Found {
    fn from(probe: FarProbe) -> Found {
        match probe {
            FarProbe::Live => Found::Live,
            FarProbe::Exiting => Found::Exiting,
            FarProbe::Gone { ended } => Found::Gone(ended),
        }
    }
}

/// What a restored session pane found under its name, after waiting out
/// one on its way out.
#[derive(Debug, Clone)]
pub enum Restored {
    /// A live session: attach.
    Live,
    /// Its machine can't be reached, so nobody knows: a project tab's pane
    /// attaches and waits for the machine, as the tab's other sessions do; a
    /// shell tab's is looked for again (`app_far_shells.rs`), since a gone
    /// shell starts afresh.
    Unreachable,
    /// No session runs under the name, and this is how the last one ended.
    Gone(PaneEnded),
    /// The look itself failed, or the last session never let go.
    Failed(String),
}

/// Pane `id`'s session as a restore finds it with `probe`: waiting out one
/// that is on its way out (up to [`EXIT_WAIT`] and a little), so a quit's
/// last moments aren't mistaken for a live session. Blocking.
pub fn look_for_session(probe: &dyn Fn() -> Result<Found, String>) -> Restored {
    let deadline = Instant::now() + EXIT_WAIT + Duration::from_millis(500);
    loop {
        match probe() {
            Ok(Found::Live) => return Restored::Live,
            Ok(Found::Unreachable) => return Restored::Unreachable,
            Ok(Found::Gone(ended)) => return Restored::Gone(ended),
            Ok(Found::Exiting) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Ok(Found::Exiting) => return Restored::Failed("its last session is still exiting".into()),
            Err(error) => return Restored::Failed(error),
        }
    }
}

/// What a restored session pane does (plan 2.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Attach to its session, with replay.
    Attach,
    /// Close quietly: a shell exited cleanly while nobody watched (row 8).
    Close,
    /// Keep the pane, with this card (rows 6 and 7).
    Card(Ended),
    /// Start a fresh session under its name ([`fresh_launch`]): a shell
    /// tab's shell whose session is gone.
    Recreate,
}

/// What pane running `launch` does with what its restore found. Only a
/// Shell's clean exit closes it: an editor or anything else that ended
/// while nobody watched keeps its card, so a pane never disappears without
/// anyone having seen it go.
pub fn outcome(launch: &PaneLaunch, restored: Restored) -> Outcome {
    match restored {
        Restored::Live | Restored::Unreachable => Outcome::Attach,
        Restored::Gone(ended) if panes::closes_when_found_ended(&launch.kind, &ended) => Outcome::Close,
        Restored::Gone(ended) => Outcome::Card(Ended {
            how: ended.how(),
            lines: ended.last_lines.clone(),
            by_quit: ended.ended_by_quit(),
            cant_attach: false,
        }),
        Restored::Failed(why) => Outcome::Card(Ended::cant_attach(why)),
    }
}

/// What pane running `launch`, in a tab of kind `tab`, does with what its
/// restore found: [`outcome`], but a shell tab's Shell pane whose session is
/// gone, however it ended, starts a fresh shell ([`Outcome::Recreate`]). A
/// shell tab's shells end only with the machine (a reboot) or a full quit
/// while the app isn't there to watch, so the tab comes back as it was left
/// rather than as cards. A session that is there but won't attach still
/// keeps its card: Shelbi never starts a second one under a live name.
pub fn outcome_in(tab: TabKind, launch: &PaneLaunch, restored: Restored) -> Outcome {
    match restored {
        Restored::Gone(_) if tab == TabKind::Shell && launch.kind == LaunchKind::Shell => Outcome::Recreate,
        restored => outcome(launch, restored),
    }
}

/// The launch a recreated pane starts with: `launch` in `cwd`, the
/// directory its shell was last in, while that is still a directory; else
/// in the directory it was opened in; else (both gone) in `home`. A
/// directory that's gone is no error: the shell just starts in the next one.
pub fn fresh_launch(launch: &PaneLaunch, cwd: Option<&Path>, home: Option<&Path>) -> PaneLaunch {
    let dir = cwd
        .filter(|d| d.is_dir())
        .or_else(|| Some(launch.dir.as_path()).filter(|d| d.is_dir()))
        .or(home)
        .unwrap_or(&launch.dir)
        .to_path_buf();
    PaneLaunch {
        kind: launch.kind.clone(),
        dir,
    }
}

impl Ended {
    /// The card a pane shows when its session couldn't be attached to
    /// (plan 2.5's last row): why, with Try Again beside Relaunch.
    pub fn cant_attach(why: impl Into<String>) -> Ended {
        Ended {
            how: why.into(),
            lines: Vec::new(),
            by_quit: false,
            cant_attach: true,
        }
    }
}

/// The desktop's saved layouts of the project whose file is `path`, by page:
/// none for a missing file, a bad one (kept as `panes.json.bad`, logged) or a
/// newer Shelbi's (left alone, with a notice for the user).
pub fn load(path: &std::path::Path) -> Loaded {
    let loaded = layouts::load(path, Client::Desktop);
    if let Some(problem) = &loaded.problem {
        tracing::warn!(%problem, "some of the panes' saved layouts weren't used");
    }
    loaded
}

impl PaneSet {
    /// Keep the layout in `path` from now on, taking what's there as saved.
    pub(crate) fn keep_in(&mut self, path: Option<PathBuf>) {
        self.path = path;
        self.saved = Some(self.layout.save());
        self.seen = self.saved.clone();
    }

    /// Note a change in the layout since the last look: its write is pushed
    /// back [`SAVE_DELAY`](layouts::SAVE_DELAY). When a write is pending.
    pub(crate) fn note_changes(&mut self, now: Instant) -> Option<Instant> {
        let current = self.layout.save();
        if self.seen.as_ref() != Some(&current) {
            self.seen = Some(current);
            self.save_due.changed(now);
        }
        self.save_due.deadline()
    }

    /// Whether the pending write is due now (true once).
    pub(crate) fn save_is_due(&mut self, now: Instant) -> bool {
        self.save_due.take_due(now)
    }

    /// The layout as it is saved, when it changed since the last save:
    /// marked saved (a write that fails is tried once per change, so a
    /// `panes.json` from a newer Shelbi isn't retried every tick).
    pub(crate) fn take_unsaved(&mut self) -> Option<SavedLayout> {
        let current = self.layout.save();
        if self.saved.as_ref() == Some(&current) {
            return None;
        }
        self.saved = Some(current.clone());
        self.seen = Some(current.clone());
        self.save_due = Default::default();
        Some(current)
    }

    /// Write a page's layout to its project's `panes.json` now, if it
    /// changed.
    pub(crate) fn write(&mut self) {
        let (Some(path), Some(page)) = (self.path.clone(), self.page.clone()) else {
            return;
        };
        if self.take_unsaved().is_none() {
            return;
        }
        if let Err(error) = layouts::save(&path, Client::Desktop, &[(&page, &self.layout)]) {
            tracing::warn!(%error, "couldn't save the panes' layout");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell() -> PaneLaunch {
        PaneLaunch {
            kind: LaunchKind::Shell,
            dir: "/src".into(),
        }
    }

    fn gone(code: Option<i32>, kill: Option<&str>) -> Restored {
        let exit = serde_json::json!({ "code": code, "exited_at": "2026-12-12T10:00:00Z" });
        Restored::Gone(PaneEnded {
            exit: Some(serde_json::from_value(exit).unwrap()),
            last_lines: vec!["$ make".into()],
            kill_reason: kill.map(str::to_string),
            pane: None,
            found: true,
        })
    }

    #[test]
    fn a_restored_pane_attaches_closes_or_keeps_its_card() {
        assert_eq!(outcome(&shell(), Restored::Live), Outcome::Attach);
        assert_eq!(outcome(&shell(), gone(Some(0), None)), Outcome::Close);
        let editor = PaneLaunch {
            kind: LaunchKind::Editor,
            ..shell()
        };
        let Outcome::Card(card) = outcome(&editor, gone(Some(0), None)) else {
            panic!("an editor that ended unwatched keeps its card");
        };
        assert!(!card.by_quit && !card.cant_attach);
        let Outcome::Card(card) = outcome(&shell(), gone(None, Some("quit"))) else {
            panic!("a quit's shell keeps its card");
        };
        assert_eq!(card.how, "ended when the project was quit");
        assert!(card.by_quit);
        assert_eq!(card.lines, ["$ make"]);
        let Outcome::Card(card) = outcome(&shell(), Restored::Failed("wedged".into())) else {
            panic!("a failed look keeps a card");
        };
        assert!(card.cant_attach);
    }

    #[test]
    fn a_shell_tabs_gone_shell_is_recreated_and_a_live_one_reattaches() {
        // Gone, however it ended: a fresh shell.
        for restored in [gone(Some(0), None), gone(None, Some("quit")), gone(Some(1), None)] {
            assert_eq!(outcome_in(TabKind::Shell, &shell(), restored), Outcome::Recreate);
        }
        assert_eq!(
            outcome_in(TabKind::Shell, &shell(), Restored::Gone(PaneEnded::default())),
            Outcome::Recreate,
            "no session dir left at all (a cleaned sessions folder)"
        );
        // Still running: it reattaches, never a second session.
        assert_eq!(outcome_in(TabKind::Shell, &shell(), Restored::Live), Outcome::Attach);
        let Outcome::Card(card) = outcome_in(TabKind::Shell, &shell(), Restored::Failed("wedged".into())) else {
            panic!("a session that won't answer keeps its can't-attach card");
        };
        assert!(card.cant_attach);
        // An editor in a shell tab, and a project tab's shell, keep the old
        // rules: nothing else relaunches by itself.
        let editor = PaneLaunch {
            kind: LaunchKind::Editor,
            ..shell()
        };
        assert!(matches!(outcome_in(TabKind::Shell, &editor, gone(Some(0), None)), Outcome::Card(_)));
        assert_eq!(outcome_in(TabKind::Project, &shell(), gone(Some(0), None)), Outcome::Close);
        assert!(matches!(outcome_in(TabKind::Project, &shell(), gone(None, Some("quit"))), Outcome::Card(_)));
    }

    #[test]
    fn a_recreated_shell_starts_where_it_was_else_where_it_opened_else_home() {
        let root = std::env::temp_dir().join(format!("shelbi-fresh-launch-{}", std::process::id()));
        let (opened, went, home) = (root.join("opened"), root.join("went"), root.join("home"));
        for d in [&opened, &went, &home] {
            std::fs::create_dir_all(d).unwrap();
        }
        let launch = PaneLaunch {
            kind: LaunchKind::Shell,
            dir: opened.clone(),
        };
        let fresh = |cwd: Option<&Path>| fresh_launch(&launch, cwd, Some(&home)).dir;
        assert_eq!(fresh(Some(&went)), went, "where it was last");
        assert_eq!(fresh(None), opened, "never asked (an older file): where it opened");
        assert_eq!(fresh(Some(&root.join("removed"))), opened, "a removed directory falls back");
        std::fs::remove_dir_all(&opened).unwrap();
        assert_eq!(fresh(Some(&root.join("removed"))), home, "both gone: home");
        assert_eq!(fresh_launch(&launch, None, None).dir, opened, "no home either: as saved");
        assert_eq!(fresh_launch(&launch, Some(&went), None).kind, LaunchKind::Shell);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_session_on_its_way_out_is_waited_for() {
        let n = std::cell::Cell::new(0);
        let restored = look_for_session(&|| {
            n.set(n.get() + 1);
            Ok(if n.get() < 3 { Found::Exiting } else { Found::Gone(PaneEnded::default()) })
        });
        assert!(matches!(restored, Restored::Gone(_)));
        assert_eq!(n.get(), 3);
    }

    /// Nobody knows whether a session on a machine out of reach runs: a
    /// project tab's pane attaches and waits for it, never starting another.
    #[test]
    fn a_session_out_of_reach_is_neither_live_nor_gone() {
        let restored = look_for_session(&|| Ok(Found::Unreachable));
        assert!(matches!(restored, Restored::Unreachable), "{restored:?}");
        let shell = PaneLaunch {
            kind: shelbi_app::panes::LaunchKind::Shell,
            dir: "/src".into(),
        };
        assert_eq!(outcome(&shell, restored), Outcome::Attach);
    }
}
