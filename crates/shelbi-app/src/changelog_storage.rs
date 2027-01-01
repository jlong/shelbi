//! Where the Changelog is stored, toolkit-free: the requests the hub answers
//! about it, and the form both clients draw for it, on the Changelog page's
//! set-up screen (a project with no changelog yet) and on Settings ▸
//! Changelog.
//!
//! The hub where the project lives does the work ([`StorageRequest`], riding
//! a control `AppRequest` like the docs' requests): it writes the project
//! YAML's `changelog:` block, sets the new place up (checking out or creating
//! the orphan branch, or the rolling branch of a folder), and, when asked,
//! moves every entry and its files there in one commit. So a remote window
//! sets a far project's changelog up where it lives.
//!
//! [`StorageForm`] is the draft: the source picked, its branch or folder
//! field (checked as typed, as `shelbi changelog init` checks them), and
//! what applying it will do. On a changelog that's set up, picking another
//! place says how many entries will move, and offers Move (switch and take
//! them along) or Switch without moving (they stay where they are, and the
//! new place starts empty). Nothing is written before one is pressed.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use shelbi_core::changelog::{check_branch, check_path, DEFAULT_CHANGELOG_BRANCH, DEFAULT_CHANGELOG_PATH};
use shelbi_core::{ChangelogConfig, ChangelogSource};

use crate::far::{Reply, Request};
use crate::source::ProjectLink;

// ---------------------------------------------------------------------------
// Requests

/// One request about where a project's changelog is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageRequest {
    /// Where it's stored, and how many entries are there.
    Status,
    /// Store it as `config` says: write the `changelog:` block, set the place
    /// up, and with `move_entries` move every entry (and its files) from
    /// where they are now.
    Configure {
        config: ChangelogConfig,
        #[serde(default)]
        move_entries: bool,
        /// The block this edits, as the asking side read it. The hub keeps what
        /// it has beyond that ([`crate::far::edit_over`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shown: Option<serde_json::Value>,
    },
    /// Make sure the hub syncs a git-mode changelog now that an entry was
    /// written to it (`shelbi changelog add`, `attach`).
    Sync,
}

/// The hub's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageReply {
    Status(StorageStatus),
    Failed(String),
}

/// Where a changelog stands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageStatus {
    /// The project YAML's `changelog:` block.
    pub block: Option<ChangelogConfig>,
    /// What's in effect: the block, `state` for a project whose state
    /// folder already has entries, `None` when there's no changelog yet.
    pub config: Option<ChangelogConfig>,
    /// How many entries are there.
    pub entries: usize,
    /// Where the entries are on the hub's machine.
    pub root: Option<String>,
    /// A git mode's sync: `synced`, `pending`, `offline`, `error …`.
    pub sync: Option<String>,
    /// After a [`StorageRequest::Configure`] that moved entries: how many.
    pub moved: Option<usize>,
}

impl StorageStatus {
    pub fn is_set_up(&self) -> bool {
        self.config.is_some()
    }
}

/// Ask this machine's hub about `project`'s changelog (started on demand).
/// Blocking.
pub fn ask_local(project: &str, req: StorageRequest) -> StorageReply {
    match crate::exec_daemon::app_request(project, &Request::Changelog(req)) {
        Ok(Reply::Changelog(reply)) => reply,
        Ok(other) => StorageReply::Failed(format!("the hub answered something else ({other:?})")),
        Err(e) => StorageReply::Failed(e.to_string()),
    }
}

/// Ask this machine's hub when it's running, starting nothing: `None` when
/// it isn't (or answered something else). Blocking.
pub fn ask_running(project: &str, req: StorageRequest) -> Option<StorageReply> {
    match crate::exec_daemon::app_request_if_running(project, &Request::Changelog(req)) {
        Some(Ok(Reply::Changelog(reply))) => Some(reply),
        _ => None,
    }
}

/// Ask where `link`'s project lives: this machine's hub, or the far one.
/// Blocking.
pub fn ask(link: &ProjectLink, req: StorageRequest) -> StorageReply {
    if !link.is_remote() {
        return ask_local(&link.key().name, req);
    }
    match link.far_request(&Request::Changelog(req)) {
        Ok(Reply::Changelog(reply)) => reply,
        Ok(other) => StorageReply::Failed(format!("the far hub answered something else ({other:?})")),
        Err(e) => StorageReply::Failed(e),
    }
}

/// How a client asks: [`ask`] over its link, or a test's fake.
pub type Ask = Arc<dyn Fn(StorageRequest) -> StorageReply + Send + Sync>;

// ---------------------------------------------------------------------------
// Copy both clients show

/// The set-up screen's title and line.
pub const SETUP_TITLE: &str = "Set up the changelog";
pub const SETUP_BODY: &str = "A record of what has shipped, written by you and your orchestrator. \
     Choose where its entries are stored; you can change this later in Settings ▸ Changelog.";
/// The set-up screen's button.
pub const SET_UP: &str = "Set up the changelog";
/// Any apply while it runs.
pub const WORKING: &str = "Working…";
/// Shown while the hub is asked where the changelog is.
pub const LOADING: &str = "Loading…";

/// Settings ▸ Changelog's title, and its option list's heading.
pub const TITLE: &str = "Changelog";
pub const STORAGE_TITLE: &str = "Where the changelog is stored";
/// Settings' line before the changelog is set up.
pub const NOT_SET_UP: &str = "This project has no changelog yet. Pick where it goes and set it up.";
/// Move the entries along to the new place.
pub const MOVE: &str = "Move";
/// Switch, leaving the entries where they are.
pub const SWITCH_ONLY: &str = "Switch without moving";
/// Switch when there's nothing to move.
pub const SWITCH: &str = "Switch";

/// The sources, in the order the options list them.
pub const SOURCES: [ChangelogSource; 3] = ChangelogSource::ALL;

/// An option's title.
pub fn option_title(source: ChangelogSource) -> &'static str {
    match source {
        ChangelogSource::Branch => "A branch of the repository",
        ChangelogSource::Folder => "A folder in the repository",
        ChangelogSource::State => "Shelbi's project settings (this machine only)",
    }
}

/// The line under an option's title.
pub fn option_body(source: ChangelogSource) -> &'static str {
    match source {
        ChangelogSource::Branch => "Kept on its own orphan branch, so entries never mix with code or need a PR.",
        ChangelogSource::Folder => "Kept beside the code, landing through one rolling pull request.",
        ChangelogSource::State => "Kept in Shelbi's folder for the project on this machine. Nothing is committed.",
    }
}

/// An option's field label (none for `state`).
pub fn field_label(source: ChangelogSource) -> Option<&'static str> {
    match source {
        ChangelogSource::Branch => Some("Branch"),
        ChangelogSource::Folder => Some("Folder"),
        ChangelogSource::State => None,
    }
}

/// What an empty field stands for.
pub fn placeholder(source: ChangelogSource) -> &'static str {
    match source {
        ChangelogSource::Branch => DEFAULT_CHANGELOG_BRANCH,
        ChangelogSource::Folder => DEFAULT_CHANGELOG_PATH,
        ChangelogSource::State => "",
    }
}

/// "42 entries will be moved to the new location."
pub fn move_line(entries: usize) -> String {
    match entries {
        1 => "1 entry will be moved to the new location.".to_string(),
        n => format!("{n} entries will be moved to the new location."),
    }
}

/// What a finished apply says.
pub fn applied_line(status: &StorageStatus) -> String {
    let place = status.config.as_ref().map(ChangelogConfig::describe).unwrap_or_default();
    match status.moved {
        Some(1) => format!("Moved 1 entry to {place}."),
        Some(n) if n > 0 => format!("Moved {n} entries to {place}."),
        _ => format!("The changelog is stored on {place}."),
    }
}

// ---------------------------------------------------------------------------
// The form

/// Work a client runs off its UI thread and hands back with
/// [`StorageForm::done`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageWork {
    /// Ask the hub where the changelog is.
    Load,
    /// Store it as `config` says.
    Apply {
        config: ChangelogConfig,
        move_entries: bool,
        /// The block it replaces, as read.
        was: Option<ChangelogConfig>,
    },
}

/// Its outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageDone {
    Loaded(StorageReply),
    Applied(StorageReply),
}

impl StorageWork {
    /// Run it (blocking) through `ask`.
    pub fn run(self, ask: &Ask) -> StorageDone {
        match self {
            StorageWork::Load => StorageDone::Loaded(ask(StorageRequest::Status)),
            StorageWork::Apply { config, move_entries, was } => {
                let shown = was.and_then(|block| serde_json::to_value(block).ok());
                StorageDone::Applied(ask(StorageRequest::Configure { config, move_entries, shown }))
            }
        }
    }
}

/// The draft of where the changelog is stored. See the module docs.
#[derive(Debug, Clone)]
pub struct StorageForm {
    status: Option<StorageStatus>,
    load_error: Option<String>,
    source: ChangelogSource,
    branch: String,
    folder: String,
    busy: bool,
    error: Option<String>,
    notice: Option<String>,
    work: Vec<StorageWork>,
}

impl Default for StorageForm {
    fn default() -> Self {
        Self::new()
    }
}

impl StorageForm {
    /// The branch picked with its default, the hub's answer queued.
    pub fn new() -> StorageForm {
        StorageForm {
            status: None,
            load_error: None,
            source: ChangelogSource::Branch,
            branch: DEFAULT_CHANGELOG_BRANCH.to_string(),
            folder: DEFAULT_CHANGELOG_PATH.to_string(),
            busy: false,
            error: None,
            notice: None,
            work: vec![StorageWork::Load],
        }
    }

    /// Read the hub again (the page was shown again), keeping the draft
    /// unless the read finds the changelog moved.
    pub fn reload(&mut self) {
        if !self.work.contains(&StorageWork::Load) {
            self.work.push(StorageWork::Load);
        }
    }

    /// Whether work waits for [`Self::take_work`].
    pub fn work_due(&self) -> bool {
        !self.work.is_empty()
    }

    /// The work queued since the last call.
    pub fn take_work(&mut self) -> Vec<StorageWork> {
        std::mem::take(&mut self.work)
    }

    /// Take a finished piece of work back.
    pub fn done(&mut self, done: StorageDone) {
        match done {
            StorageDone::Loaded(StorageReply::Status(s)) => {
                self.load_error = None;
                self.adopt(s);
            }
            StorageDone::Loaded(StorageReply::Failed(e)) => self.load_error = Some(e),
            StorageDone::Applied(reply) => {
                self.busy = false;
                match reply {
                    StorageReply::Status(s) => {
                        self.error = None;
                        self.notice = Some(applied_line(&s));
                        self.adopt(s);
                    }
                    StorageReply::Failed(e) => self.error = Some(e),
                }
            }
        }
    }

    /// Take `status` in, the fields following the place in effect.
    fn adopt(&mut self, status: StorageStatus) {
        if let Some(config) = &status.config {
            self.source = config.source;
            match config.source {
                ChangelogSource::Branch => self.branch = config.branch_name().to_string(),
                ChangelogSource::Folder => self.folder = config.folder_path().to_string(),
                ChangelogSource::State => {}
            }
        }
        self.status = Some(status);
    }

    /// The hub's last answer, once there is one.
    pub fn status(&self) -> Option<&StorageStatus> {
        self.status.as_ref()
    }

    /// Why the hub couldn't be asked.
    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    pub fn loaded(&self) -> bool {
        self.status.is_some()
    }

    pub fn is_set_up(&self) -> bool {
        self.status.as_ref().is_some_and(StorageStatus::is_set_up)
    }

    pub fn source(&self) -> ChangelogSource {
        self.source
    }

    pub fn select(&mut self, source: ChangelogSource) {
        self.source = source;
        self.notice = None;
    }

    /// The next (`+1`) or previous (`-1`) option, wrapping.
    pub fn step(&mut self, by: i32) {
        let at = SOURCES.iter().position(|s| *s == self.source).unwrap_or(0) as i32;
        let n = SOURCES.len() as i32;
        self.select(SOURCES[(at + by).rem_euclid(n) as usize]);
    }

    /// The field's text for `source` (empty for `state`).
    pub fn field(&self, source: ChangelogSource) -> &str {
        match source {
            ChangelogSource::Branch => &self.branch,
            ChangelogSource::Folder => &self.folder,
            ChangelogSource::State => "",
        }
    }

    pub fn set_field(&mut self, source: ChangelogSource, text: impl Into<String>) {
        match source {
            ChangelogSource::Branch => self.branch = text.into(),
            ChangelogSource::Folder => self.folder = text.into(),
            ChangelogSource::State => {}
        }
        self.notice = None;
    }

    /// What's wrong with `source`'s field, if anything.
    pub fn field_error(&self, source: ChangelogSource) -> Option<String> {
        match source {
            ChangelogSource::Branch => check_branch(self.branch.trim()).err(),
            ChangelogSource::Folder => check_path(self.folder.trim()).err(),
            ChangelogSource::State => None,
        }
    }

    /// The block the picked option stands for, when its field is valid.
    pub fn draft(&self) -> Option<ChangelogConfig> {
        if self.field_error(self.source).is_some() {
            return None;
        }
        let text = |t: &str, default: &str| {
            let t = t.trim().trim_matches('/');
            Some(if t.is_empty() { default.to_string() } else { t.to_string() })
        };
        Some(match self.source {
            ChangelogSource::Branch => ChangelogConfig {
                source: ChangelogSource::Branch,
                branch: text(&self.branch, DEFAULT_CHANGELOG_BRANCH),
                path: None,
            },
            ChangelogSource::Folder => ChangelogConfig {
                source: ChangelogSource::Folder,
                branch: None,
                path: text(&self.folder, DEFAULT_CHANGELOG_PATH),
            },
            ChangelogSource::State => ChangelogConfig::state(),
        })
    }

    /// Whether the draft stores the changelog somewhere other than it is
    /// now (always, before it's set up).
    pub fn changes_place(&self) -> bool {
        let Some(draft) = self.draft() else {
            return false;
        };
        match self.status.as_ref().and_then(|s| s.config.as_ref()) {
            None => true,
            Some(now) => !now.same_place(&draft),
        }
    }

    /// How many entries applying the draft would move.
    pub fn entries_to_move(&self) -> usize {
        if !self.changes_place() || !self.is_set_up() {
            return 0;
        }
        self.status.as_ref().map_or(0, |s| s.entries)
    }

    /// Whether the apply buttons are live.
    pub fn can_apply(&self) -> bool {
        self.loaded() && !self.busy && self.changes_place()
    }

    /// Store the changelog as the draft says, moving its entries along when
    /// `move_entries`.
    pub fn apply(&mut self, move_entries: bool) {
        let Some(config) = self.draft().filter(|_| self.can_apply()) else {
            return;
        };
        self.busy = true;
        self.error = None;
        self.notice = None;
        self.work.push(StorageWork::Apply {
            config,
            move_entries: move_entries && self.entries_to_move() > 0,
            was: self.status.as_ref().and_then(|s| s.block.clone()),
        });
    }

    /// Whether an apply is running.
    pub fn busy(&self) -> bool {
        self.busy
    }

    /// Why the last apply failed.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// What the last apply did.
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(config: Option<ChangelogConfig>, entries: usize) -> StorageStatus {
        StorageStatus {
            block: config.clone(),
            config,
            entries,
            ..StorageStatus::default()
        }
    }

    #[test]
    fn a_new_changelog_sets_up_on_docs_changelog_by_default() {
        let mut form = StorageForm::new();
        assert_eq!(form.take_work(), vec![StorageWork::Load]);
        assert!(!form.can_apply(), "nothing before the hub answers");
        form.done(StorageDone::Loaded(StorageReply::Status(status(None, 0))));
        assert!(!form.is_set_up());
        assert_eq!(form.source(), ChangelogSource::Branch);
        assert!(form.can_apply());
        assert_eq!(form.entries_to_move(), 0);
        form.apply(true);
        assert!(form.busy());
        assert_eq!(
            form.take_work(),
            vec![StorageWork::Apply {
                config: ChangelogConfig {
                    branch: Some("docs/changelog".into()),
                    ..ChangelogConfig::default()
                },
                move_entries: false,
                was: None,
            }]
        );
        let mut done = status(Some(ChangelogConfig::default()), 0);
        done.moved = None;
        form.done(StorageDone::Applied(StorageReply::Status(done)));
        assert!(!form.busy());
        assert_eq!(form.notice(), Some("The changelog is stored on the orphan branch docs/changelog."));
        assert!(!form.can_apply(), "already there");
    }

    #[test]
    fn switching_a_set_up_changelog_counts_what_moves() {
        let mut form = StorageForm::new();
        form.take_work();
        form.done(StorageDone::Loaded(StorageReply::Status(status(Some(ChangelogConfig::state()), 42))));
        assert_eq!(form.source(), ChangelogSource::State);
        assert!(!form.can_apply(), "no change yet");
        form.select(ChangelogSource::Folder);
        assert_eq!(form.entries_to_move(), 42);
        assert_eq!(move_line(form.entries_to_move()), "42 entries will be moved to the new location.");
        form.set_field(ChangelogSource::Folder, "../out");
        assert!(form.field_error(ChangelogSource::Folder).is_some());
        assert!(!form.can_apply());
        form.set_field(ChangelogSource::Folder, "notes/");
        form.apply(true);
        let work = form.take_work();
        assert_eq!(
            work,
            vec![StorageWork::Apply {
                config: ChangelogConfig {
                    source: ChangelogSource::Folder,
                    path: Some("notes".into()),
                    branch: None
                },
                move_entries: true,
                was: Some(ChangelogConfig::state()),
            }]
        );
        form.done(StorageDone::Applied(StorageReply::Failed("no origin".into())));
        assert_eq!(form.error(), Some("no origin"));
        assert!(form.can_apply(), "a failure keeps the draft to retry");
    }

    #[test]
    fn the_wire_shape_is_stable() {
        let req = Request::Changelog(StorageRequest::Configure {
            config: ChangelogConfig::state(),
            move_entries: true,
            shown: None,
        });
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"changelog":{"configure":{"config":{"source":"state"},"move_entries":true}}}"#);
        assert_eq!(serde_json::from_str::<Request>(&json).unwrap(), req);
        let reply: StorageReply = serde_json::from_str(r#"{"status":{"entries":3}}"#).unwrap();
        assert_eq!(reply, StorageReply::Status(StorageStatus { entries: 3, ..StorageStatus::default() }));
    }
}
