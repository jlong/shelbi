//! The Orchestrator page's shared state (`awareness-setting`): how events
//! reach the project's orchestrator (`orchestrator.awareness:` in the project
//! YAML), picked from two radio options, and the Restart orchestrator button
//! that makes a change take effect.
//!
//! ```text
//!  Orchestrator
//!    Event delivery
//!    How the orchestrator learns that something happened.
//!    ( ) Heartbeat
//!        Checks in on a timer.
//!    (•) Awareness
//!        The default. Wakes only for board changes, reminders, finished
//!        jobs and overdue tasks.
//!    Takes effect when the orchestrator restarts.  [ Restart orchestrator ]
//! ```
//!
//! The setting lives beside `default_workflow:` in the project YAML, so the
//! page loads and saves it through the project's
//! [`WorkflowConfig`](shelbi_state::workflow_config::WorkflowConfig): the
//! same hash-checked, comment-preserving plan, sent to the daemon that owns
//! the project (this machine's, or the far machine's for a remote window).
//! Picking an option saves it at once, as the General page's controls do;
//! until the write lands the radio shows the new choice as pending, and a
//! failed write puts it back and says why.
//!
//! The orchestrator reads the mode when it launches, so the page says the
//! change applies on restart and offers Restart orchestrator: the project's
//! daemon asks the orchestrator for its handoff and replaces its session, as
//! `shelbi reload` does, with every worker left running ([`restart`]). Unlike a
//! reload, it gives a Claude orchestrator a new conversation.
//!
//! Toolkit-free: the TUI's and the desktop app's Orchestrator pages both draw
//! [`OrchestratorForm`] with the labels here.

use shelbi_core::AwarenessMode;
use shelbi_state::workflow_config::WorkflowConfig;

use crate::settings::store::{self, ConfigStore};
use crate::source::ProjectLink;
use crate::state_write::{self, StateWrite};

/// The page's one group's heading.
pub const EVENT_DELIVERY_LABEL: &str = "Event delivery";
/// The line under it: the heading alone doesn't say what it's about.
pub const EVENT_DELIVERY_HELP: &str = "How the orchestrator learns that something happened.";
/// The note beside the Restart button.
pub const APPLIES_NOTE: &str = "Takes effect when the orchestrator restarts.";
/// The Restart button.
pub const RESTART_LABEL: &str = "Restart orchestrator";
/// The Restart button while its restart runs.
pub const RESTARTING_LABEL: &str = "Restarting…";
/// What a restart that landed says.
pub const RESTARTED: &str = "Orchestrator restarted.";
/// What a restart that failed says first (its error follows).
pub const RESTART_FAILED: &str = "Couldn't restart the orchestrator.";

/// The modes, in the order the radio lists them.
pub const MODES: [AwarenessMode; 2] = AwarenessMode::ALL;

/// A mode's radio label (no version numbers: the config values,
/// `heartbeat` and `awareness`, are unchanged).
pub fn mode_label(mode: AwarenessMode) -> &'static str {
    match mode {
        AwarenessMode::Heartbeat => "Heartbeat",
        AwarenessMode::Awareness => "Awareness",
    }
}

/// A mode's description, under its label. The default's says so: a
/// project without `orchestrator.awareness:` runs on it.
pub fn mode_description(mode: AwarenessMode) -> &'static str {
    match mode {
        AwarenessMode::Heartbeat => "Checks in on a timer.",
        AwarenessMode::Awareness => {
            "The default. Wakes only for board changes, reminders, finished jobs and overdue tasks."
        }
    }
}

/// The note the Awareness option adds when the orchestrator's runner
/// (Antigravity, Pi, a custom runner) can't hear the awareness system's
/// events, so it runs the heartbeat whatever is saved. Grok hears them.
pub const RUNNER_USES_HEARTBEAT: &str = "This orchestrator's runner can't receive Awareness events, so it uses Heartbeat.";

/// Where the last save of the setting stands: the General page's status,
/// so the desktop's save indicator follows it as it does General's.
pub use crate::settings::general::SaveStatus;

/// Where the last Restart orchestrator stands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RestartStatus {
    #[default]
    Idle,
    /// The daemon is handing off and replacing the session (it can take as
    /// long as the orchestrator's handoff).
    Restarting,
    Restarted,
    Failed(String),
}

impl RestartStatus {
    /// The line the page shows for it, if any (the TUI's; the desktop
    /// shows Restarting in its button and a failure as a callout).
    pub fn message(&self) -> Option<String> {
        match self {
            RestartStatus::Idle => None,
            RestartStatus::Restarting => Some(RESTARTING_LABEL.into()),
            RestartStatus::Restarted => Some(RESTARTED.into()),
            RestartStatus::Failed(e) => Some(format!("{RESTART_FAILED} {}", crate::settings::workspace_form::sentence(e))),
        }
    }
}

/// The Orchestrator page's state: the project's config as loaded, the choice
/// being saved, and the restart in flight.
#[derive(Debug, Clone, Default)]
pub struct OrchestratorForm {
    /// The project's config as read; `None` until it is, or while it
    /// doesn't read (then nothing can be saved over it).
    config: Option<WorkflowConfig>,
    unreadable: Option<String>,
    /// The mode being written.
    pending: Option<AwarenessMode>,
    status: SaveStatus,
    restart: RestartStatus,
}

impl OrchestratorForm {
    /// The config was read: `Ok` with it, or why it doesn't read. Ignored
    /// while a save is in flight (its result is newer).
    pub fn load(&mut self, read: Result<WorkflowConfig, String>) {
        if self.pending.is_some() {
            return;
        }
        match read {
            Ok(config) => {
                self.config = Some(config);
                self.unreadable = None;
            }
            Err(e) => {
                self.config = None;
                self.unreadable = Some(e);
            }
        }
    }

    /// Forget everything (another project is shown). A save or restart still
    /// in flight is the client's to drop by its ticket.
    pub fn reset(&mut self) {
        *self = OrchestratorForm::default();
    }

    /// Whether the config has been read (or failed to).
    pub fn loaded(&self) -> bool {
        self.config.is_some() || self.unreadable.is_some()
    }

    /// Whether the config read: the radio has a setting to show.
    pub fn has_config(&self) -> bool {
        self.config.is_some()
    }

    /// Why the config doesn't read, if it doesn't.
    pub fn unreadable(&self) -> Option<&str> {
        self.unreadable.as_deref()
    }

    /// Whether the radio takes a change: the config read, and no save in
    /// flight.
    pub fn editable(&self) -> bool {
        self.config.is_some() && self.pending.is_none()
    }

    /// Whether a save is in flight.
    pub fn saving(&self) -> bool {
        self.pending.is_some()
    }

    /// The mode the radio shows: the one being saved, else the file's.
    pub fn mode(&self) -> AwarenessMode {
        self.pending
            .or_else(|| self.config.as_ref().map(WorkflowConfig::awareness))
            .unwrap_or_default()
    }

    /// Whether the orchestrator's runner hears the awareness system's events
    /// (`true` until the config reads: no note before there's a runner).
    pub fn runner_delivers_awareness(&self) -> bool {
        self.config.as_ref().is_none_or(WorkflowConfig::runner_delivers_awareness)
    }

    /// `mode`'s description under its label: [`mode_description`], and on
    /// Awareness, when the orchestrator's runner can't hear its events,
    /// [`RUNNER_USES_HEARTBEAT`] after it (the saved value stays shown).
    pub fn description(&self, mode: AwarenessMode) -> String {
        let text = mode_description(mode);
        if mode == AwarenessMode::Awareness && !self.runner_delivers_awareness() {
            format!("{text} {RUNNER_USES_HEARTBEAT}")
        } else {
            text.to_string()
        }
    }

    /// Pick `mode`: the config to save ([`save`]), or `None` when it is
    /// already the file's or the form can't save.
    pub fn choose(&mut self, mode: AwarenessMode) -> Option<WorkflowConfig> {
        if !self.editable() || self.mode() == mode {
            return None;
        }
        let next = self.config.as_ref()?.set_awareness(mode);
        self.pending = Some(mode);
        self.status = SaveStatus::Saving;
        Some(next)
    }

    /// The mode `steps` places from the shown one, wrapping (the radio's
    /// arrow keys).
    pub fn step(&mut self, steps: isize) -> Option<WorkflowConfig> {
        let at = MODES.iter().position(|m| *m == self.mode()).unwrap_or(0) as isize;
        self.choose(MODES[(at + steps).rem_euclid(MODES.len() as isize) as usize])
    }

    /// The save landed: on success the form holds the config as now on
    /// disk; on failure the radio goes back to the file's and the status
    /// says why.
    pub fn saved_result(&mut self, result: Result<WorkflowConfig, String>) {
        if self.pending.take().is_none() {
            return;
        }
        match result {
            Ok(config) => {
                self.config = Some(config);
                self.status = SaveStatus::Saved;
            }
            Err(e) => self.status = SaveStatus::Failed(e),
        }
    }

    pub fn status(&self) -> &SaveStatus {
        &self.status
    }

    /// The save's line on the page, if any (the TUI's; the desktop shows
    /// the header's save indicator, and a failure as a callout).
    pub fn status_message(&self) -> Option<String> {
        match &self.status {
            SaveStatus::Idle => None,
            SaveStatus::Saving => Some("Saving…".into()),
            SaveStatus::Saved => Some(match &self.config {
                Some(c) => format!("Saved to {}", crate::settings::summary::display_path(c.project_path())),
                None => "Saved".into(),
            }),
            SaveStatus::Failed(e) => Some(e.clone()),
        }
    }

    /// Start a restart: `false` (nothing to start) while one is in flight.
    pub fn begin_restart(&mut self) -> bool {
        if self.restarting() {
            return false;
        }
        self.restart = RestartStatus::Restarting;
        true
    }

    pub fn restarting(&self) -> bool {
        self.restart == RestartStatus::Restarting
    }

    /// The restart finished.
    pub fn restart_result(&mut self, result: Result<(), String>) {
        self.restart = match result {
            Ok(()) => RestartStatus::Restarted,
            Err(e) => RestartStatus::Failed(e),
        };
    }

    pub fn restart_status(&self) -> &RestartStatus {
        &self.restart
    }

    /// Forget the save and restart lines (a new visit to the page).
    pub fn clear_status(&mut self) {
        if self.pending.is_none() {
            self.status = SaveStatus::Idle;
        }
        if !self.restarting() {
            self.restart = RestartStatus::Idle;
        }
    }
}

/// Write `config` (from [`OrchestratorForm::choose`]) through `store` and read
/// it back. Blocking: run it off the UI thread.
pub fn save(store: &dyn ConfigStore, config: &WorkflowConfig) -> Result<WorkflowConfig, String> {
    store::save_workflows(store, config)
        .map(|saved| saved.config)
        .map_err(|e| e.to_string())
}

/// Restart `project`'s orchestrator through the window's `link` (`None`: this
/// machine's daemon): the daemon hands off and replaces the orchestrator
/// session, workers left running. Blocking: run it off the UI thread.
pub fn restart(project: &str, link: Option<&ProjectLink>) -> Result<(), String> {
    state_write::write(project, link, StateWrite::RestartOrchestrator)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_labels_match_the_wireframe() {
        assert_eq!(MODES, [AwarenessMode::Heartbeat, AwarenessMode::Awareness]);
        assert_eq!(mode_label(AwarenessMode::Heartbeat), "Heartbeat");
        assert_eq!(mode_label(AwarenessMode::Awareness), "Awareness");
        assert_eq!(mode_description(AwarenessMode::Heartbeat), "Checks in on a timer.");
        assert_eq!(
            mode_description(AwarenessMode::Awareness),
            "The default. Wakes only for board changes, reminders, finished jobs and overdue tasks."
        );
        assert!(AwarenessMode::Awareness.is_default(), "the description that says so names the default");
        assert_eq!(EVENT_DELIVERY_HELP, "How the orchestrator learns that something happened.");
        assert_eq!(APPLIES_NOTE, "Takes effect when the orchestrator restarts.");
        assert_eq!(RESTART_LABEL, "Restart orchestrator");
    }

    #[test]
    fn nothing_saves_before_the_config_reads() {
        let mut form = OrchestratorForm::default();
        assert!(!form.loaded());
        assert_eq!(form.mode(), AwarenessMode::Awareness);
        assert!(form.choose(AwarenessMode::Heartbeat).is_none());
        form.load(Err("no project YAML".into()));
        assert!(form.loaded());
        assert_eq!(form.unreadable(), Some("no project YAML"));
        assert!(form.step(1).is_none());
        assert_eq!(form.status(), &SaveStatus::Idle);
    }

    #[test]
    fn picking_a_mode_saves_it_to_the_project_yaml() {
        let lock = crate::test_env::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = crate::settings::agents::fixture::Home::new("orch", "orch-page", lock);
        let store = store::Disk::store("orch-page");
        let mut form = OrchestratorForm::default();
        form.load(store.workflows());
        assert!(form.editable());
        assert_eq!(form.mode(), AwarenessMode::Awareness, "no key is the default");
        assert!(form.choose(AwarenessMode::Awareness).is_none(), "already the file's");
        let yaml = || std::fs::read_to_string(shelbi_state::projects_dir().unwrap().join("orch-page.yaml")).unwrap();

        let next = form.step(-1).expect("a change to save");
        assert_eq!(form.mode(), AwarenessMode::Heartbeat, "pending shows at once");
        assert!(!form.editable() && form.status() == &SaveStatus::Saving);
        assert!(form.choose(AwarenessMode::Awareness).is_none(), "one save at a time");
        form.load(store.workflows());
        assert_eq!(form.mode(), AwarenessMode::Heartbeat, "a reload doesn't undo a pending save");
        form.saved_result(save(store.as_ref(), &next));
        assert_eq!(form.status(), &SaveStatus::Saved);
        assert!(form.status_message().unwrap().starts_with("Saved to "));
        assert_eq!(form.mode(), AwarenessMode::Heartbeat);
        assert!(yaml().contains("  awareness: heartbeat\n"), "the heartbeat is written: {}", yaml());
        let project = shelbi_state::load_project("orch-page").unwrap();
        assert_eq!(project.orchestrator.awareness, AwarenessMode::Heartbeat);
        let mut reread = OrchestratorForm::default();
        reread.load(store.workflows());
        assert_eq!(reread.mode(), AwarenessMode::Heartbeat, "survives a reload");

        // A failed write puts the radio back on the file's.
        let _ = form.choose(AwarenessMode::Awareness).unwrap();
        form.saved_result(Err("changed since it was loaded".into()));
        assert_eq!(form.mode(), AwarenessMode::Heartbeat);
        assert_eq!(form.status_message().as_deref(), Some("changed since it was loaded"));

        // Back on the default, the key goes.
        let next = form.choose(AwarenessMode::Awareness).unwrap();
        form.saved_result(save(store.as_ref(), &next));
        assert_eq!(form.mode(), AwarenessMode::Awareness);
        assert!(!yaml().contains("awareness"), "the default leaves no key: {}", yaml());
        assert_eq!(shelbi_state::load_project("orch-page").unwrap().orchestrator.awareness, AwarenessMode::Awareness);
        drop(home);
    }

    #[test]
    fn a_runner_with_no_awareness_delivery_says_it_uses_the_heartbeat() {
        let lock = crate::test_env::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = crate::settings::agents::fixture::Home::new("orch", "orch-grok", lock);
        let store = store::Disk::store("orch-grok");
        let mut form = OrchestratorForm::default();
        assert!(form.runner_delivers_awareness(), "no note before the config reads");
        form.load(store.workflows());
        assert!(form.runner_delivers_awareness(), "the fixture's orchestrator is on Claude");
        assert_eq!(form.description(AwarenessMode::Awareness), mode_description(AwarenessMode::Awareness));

        let path = shelbi_state::projects_dir().unwrap().join("orch-grok.yaml");
        let yaml = std::fs::read_to_string(&path).unwrap();
        // Pi still has no delivery path. The saved value stays Awareness, and
        // the runtime falls back to the heartbeat.
        let pi = yaml.replace("    command: claude\n", "    command: pi\n");
        assert_ne!(pi, yaml);
        std::fs::write(&path, &pi).unwrap();
        form.load(store.workflows());
        assert!(!form.runner_delivers_awareness());
        assert_eq!(form.mode(), AwarenessMode::Awareness, "the saved value stays shown");
        assert_eq!(
            form.description(AwarenessMode::Awareness),
            format!("{} {RUNNER_USES_HEARTBEAT}", mode_description(AwarenessMode::Awareness))
        );
        assert_eq!(form.description(AwarenessMode::Heartbeat), "Checks in on a timer.", "no note on Heartbeat");
        let project = shelbi_state::load_project("orch-grok").unwrap();
        assert_eq!(project.orchestrator_awareness(), AwarenessMode::Heartbeat, "and the runtime agrees");

        // Grok hears v2 events, so the note stays off and the runtime stays
        // on the awareness system.
        let grok = yaml.replace("    command: claude\n", "    command: grok\n");
        std::fs::write(&path, grok).unwrap();
        form.load(store.workflows());
        assert!(form.runner_delivers_awareness());
        assert_eq!(form.description(AwarenessMode::Awareness), mode_description(AwarenessMode::Awareness));
        assert_eq!(
            shelbi_state::load_project("orch-grok").unwrap().orchestrator_awareness(),
            AwarenessMode::Awareness
        );
        drop(home);
    }

    #[test]
    fn a_restart_runs_one_at_a_time() {
        let mut form = OrchestratorForm::default();
        assert!(form.begin_restart());
        assert!(!form.begin_restart(), "already restarting");
        form.clear_status();
        assert!(form.restarting(), "a restart in flight survives a revisit");
        form.restart_result(Err("handoff refused".into()));
        assert_eq!(
            form.restart_status().message().as_deref(),
            Some("Couldn't restart the orchestrator. Handoff refused.")
        );
        assert!(form.begin_restart());
        form.restart_result(Ok(()));
        assert_eq!(form.restart_status(), &RestartStatus::Restarted);
        form.clear_status();
        assert_eq!(form.restart_status(), &RestartStatus::Idle);
    }
}
