//! The docs' hub protocol: what a client (the CLI, an agent, the desktop
//! app, the TUI) asks the hub's docs service, and what it answers.
//!
//! The hub is the docs' single writer, so every read and write goes
//! through it, on this machine or, for a project on another machine, over
//! the relay. These ride the app's own request (`far::Request::Docs` in a
//! control-socket `AppRequest`), which a remote project tab already sends
//! to its host. The hub side is `shelbi_orchestrator::docs`.
//!
//! Plain data only: the storage and sync live in `shelbi-docs`, which the
//! clients don't link.

use serde::{Deserialize, Serialize};

use crate::diff::image::ImageBytes;
use crate::far::{Reply, Request};
use crate::settings::machine_check::StageState;
use crate::source::ProjectLink;

/// A request to a project's docs. Paths are relative to the docs' root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DocsRequest {
    /// Set the docs up if it isn't: the project's `docs:` block, or the
    /// default orphan branch when it has none. Answers [`DocsReply::Status`].
    Init,
    /// Where the sync stands. Answers [`DocsReply::Status`] (with
    /// `set_up: false` for a project without docs).
    Status,
    /// The folders and documents under `path` (the root when `None`).
    /// Answers [`DocsReply::Tree`].
    Tree { path: Option<String> },
    /// A document, or one section of it (`## Heading`, as written). Answers
    /// [`DocsReply::Doc`].
    Read { path: String, section: Option<String> },
    /// Replace a document (creating it), or one section's body. A write that
    /// changes the document's title (any of these, not only this one) renames
    /// its file after it, unless the docs' settings say not to: the answer is
    /// [`DocsReply::Saved`] then.
    Write {
        path: String,
        content: String,
        section: Option<String>,
        by: Author,
        /// Absent (a plain replacement) from an older client's.
        #[serde(default, skip_serializing_if = "SaveKind::is_replace")]
        save: SaveKind,
    },
    /// Add to the end of a document or section.
    Append {
        path: String,
        content: String,
        section: Option<String>,
        by: Author,
    },
    /// Add to the start of a document (after its frontmatter and title) or
    /// section.
    Prepend {
        path: String,
        content: String,
        section: Option<String>,
        by: Author,
    },
    /// Add an image to a document: the hub saves it beside the document and
    /// shows it at the end of the document, or of a section. `name` is the
    /// file's, and `alt` the image's text. [`crate::docs_image::read`] makes
    /// `name` and `image` from a file; the hub checks them again. Answers
    /// [`DocsReply::Attached`].
    Attach {
        path: String,
        name: String,
        image: ImageBytes,
        alt: String,
        section: Option<String>,
        by: Author,
    },
    /// Replace a document's text with `cstore write`'s rules: its
    /// frontmatter and H1 stay unless `content` brings its own, and `title`
    /// sets the H1. The document must exist. (A client's save of the whole
    /// text sends [`DocsRequest::Write`].)
    Overwrite {
        path: String,
        content: String,
        title: Option<String>,
        by: Author,
    },
    /// A new document or folder. With a `title` and a folder's path (ending
    /// in `/`, or `""` for the root), a document in that folder named after
    /// the title. A path ending in `.md` is a document there, or under its
    /// title's name in that folder when it has a title (`title`, or an H1
    /// that starts `content`) saying something else; without one its title is
    /// made from its file name. Any other path is a folder, and `content` its
    /// description. Answers [`DocsReply::Saved`] when the document isn't at
    /// `path`.
    New {
        path: String,
        content: Option<String>,
        title: Option<String>,
        by: Author,
    },
    /// Move or rename a document or folder.
    Move { from: String, to: String, by: Author },
    /// Copy a document or folder.
    Copy { from: String, to: String, by: Author },
    /// Remove a document or folder, or one section of a document.
    Remove {
        path: String,
        section: Option<String>,
        by: Author,
    },
    /// Remove a document or folder, keeping it in the hub's memory so
    /// [`DocsRequest::Untrash`] can put it back (a client's Delete with its
    /// undo). Answers [`DocsReply::Trashed`].
    Trash { path: String, by: Author },
    /// Put back what [`DocsRequest::Trash`] answered `token` for. Refused
    /// once its path is taken again, or when the hub has forgotten it (it
    /// keeps the last few, until it restarts).
    Untrash { token: String, by: Author },
    /// Order `folder`'s subfolders (docs-relative, `""` the root) as
    /// `order` names them: the docs' `folderOrder`. Names it leaves out
    /// sort after, by name.
    Reorder {
        folder: String,
        order: Vec<String>,
        by: Author,
    },
    /// One folder's entries (subfolders, then documents, with their
    /// counts), or a document's headings. Answers [`DocsReply::Entries`].
    List { path: Option<String> },
    /// The GFM tasks (`- [ ]`, `- [x]`) of a document, or of every document
    /// directly in a folder; only one section's with `section`, only the
    /// open ones with `pending`. Answers [`DocsReply::Tasks`].
    Tasks {
        path: String,
        section: Option<String>,
        pending: bool,
    },
    /// Check (or uncheck) the one task of a document whose text contains
    /// `text` (case-insensitive), looking only in `section` when given.
    SetTask {
        path: String,
        text: String,
        section: Option<String>,
        checked: bool,
        by: Author,
    },
    /// The uncommitted change under `path` (the whole docs when `None`), as
    /// a unified diff. Answers [`DocsReply::Text`].
    Diff { path: Option<String> },
    /// The commits that touched `path` (the whole docs when `None`), newest
    /// first, at most `limit`. Answers [`DocsReply::Log`].
    Log { path: Option<String>, limit: usize },
    /// Ask the clients to show the Documentation at `path` (its root when `None`):
    /// the hub announces it on the change bus.
    Open { path: Option<String> },
    /// Grep the docs' documents. Answers [`DocsReply::Matches`].
    Search {
        query: String,
        folder: Option<String>,
        regex: bool,
    },
    /// Control the sync. Answers [`DocsReply::Status`].
    Sync(SyncOp),
    /// A held file's three sides. Answers [`DocsReply::Conflict`].
    Conflict { path: String },
    /// Resolve a held file as `resolution` says, commit it as "Resolve
    /// merge conflicts" (even when the result is what's committed), stop
    /// holding it, and sync.
    Resolve {
        path: String,
        resolution: Resolution,
        by: Author,
    },
}

/// Who a [`DocsRequest::Write`] of a whole document is from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SaveKind {
    /// Someone giving a path and its text.
    #[default]
    Replace,
    /// An editor saving back what it opened: if the document has been
    /// renamed since, it's saved where it is now.
    Edited,
    /// [`Self::Edited`], from an editor that saves as its user types: a
    /// changed title renames the file once it stops changing, announced as a
    /// move, and not in the answer.
    Typing,
}

impl SaveKind {
    fn is_replace(&self) -> bool {
        *self == SaveKind::Replace
    }
}

/// How [`DocsRequest::Resolve`] settles a held file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Resolution {
    /// Keep this machine's version whole (a deletion stays deleted).
    Ours,
    /// Take the version from elsewhere whole.
    Theirs,
    /// One side per hunk of [`crate::docs_conflict::diff_of`] the conflict,
    /// in order. `revision` is [`crate::docs_conflict::revision`] of the
    /// conflict the choices were made on; the hub refuses them when its
    /// sides have moved on since.
    Hunks {
        choices: Vec<crate::docs_conflict::Side>,
        revision: String,
    },
    /// This text (`None` deletes the file).
    Content(Option<String>),
}

/// Who a write is from, for the `source` the change is announced with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Author {
    /// A person: the CLI in a shell, a client's save.
    Person,
    /// An agent (a Shelbi-managed pane).
    Agent,
}

impl Author {
    /// The author of a write from this process: an agent inside a
    /// Shelbi-managed pane, a person otherwise.
    pub fn of_this_process() -> Self {
        if std::env::var_os("SHELBI_MANAGED_CONTEXT").is_some() {
            Author::Agent
        } else {
            Author::Person
        }
    }
}

/// What [`DocsRequest::Sync`] does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncOp {
    /// Commit, pull and push now, and answer once it's done.
    Now,
    /// Stop syncing on the clock.
    Pause,
    Resume,
    /// A client shows the Documentation: pull every 30 s instead of every 5 min for
    /// the next minute and a half. Clients send it while the Documentation is open.
    Active,
}

/// A docs' answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DocsReply {
    Status(DocsStatus),
    Tree(Vec<DocsNode>),
    Doc { path: String, content: String },
    Matches(Vec<DocsMatch>),
    Entries(Vec<DocsEntry>),
    Tasks(Vec<DocsTask>),
    Log(Vec<DocsCommit>),
    /// Plain text (a diff).
    Text(String),
    Conflict(DocsConflict),
    /// A write (or move, copy, remove) was made.
    Done,
    /// A write was made, and its document is at `path`, not the one the
    /// request named (or, for a new one, the name its title gave it). `why`
    /// says so in a few words, when there's a reason to give.
    Saved { path: String, why: Option<String> },
    /// [`DocsRequest::Attach`] saved the image at `image` and shows it in the
    /// document at `path` with `markdown`.
    Attached { path: String, image: String, markdown: String },
    /// [`DocsRequest::Trash`] removed it; `token` undoes it.
    Trashed { token: String },
    Failed(DocsFailure),
}

/// The sync's state, as `shelbi docs sync status` and the sidebars show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncState {
    Synced,
    Syncing,
    /// Changes wait to be committed or pushed.
    Pending,
    Offline,
    /// Some files couldn't be merged and are held.
    Conflict,
    Error(String),
}

impl std::fmt::Display for SyncState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SyncState::Synced => f.write_str("synced"),
            SyncState::Syncing => f.write_str("syncing"),
            SyncState::Pending => f.write_str("pending"),
            SyncState::Offline => f.write_str("offline"),
            SyncState::Conflict => f.write_str("conflict"),
            SyncState::Error(detail) => write!(f, "error {detail}"),
        }
    }
}

/// A docs' sync, for [`DocsReply::Status`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocsStatus {
    /// Whether the project has docs yet. The rest is meaningless when not,
    /// except [`Self::setting_up`] and [`Self::setup_error`].
    pub set_up: bool,
    /// The hub is setting the docs up now (`set_up` is false until it's
    /// done). It announces the end as a status change. Absent from an older
    /// hub's answer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub setting_up: bool,
    /// Why the hub's last try at setting the docs up failed, while they
    /// aren't. It tries again on its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_error: Option<String>,
    /// The setup's steps: while [`Self::setting_up`], where it is; with a
    /// [`Self::setup_error`], where it stopped. Absent from an older hub's
    /// answer, and for the moment before the first step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<DocsSetup>,
    pub state: SyncState,
    /// Held files.
    pub conflicts: Vec<String>,
    pub paused: bool,
    /// `sync: auto`.
    pub auto: bool,
    /// `branch`, `folder` or `state`.
    pub source: String,
    /// The branch the docs' worktree has checked out (none for `state`).
    pub branch: String,
    /// The docs' root folder on the project's machine.
    pub root: String,
    /// When the last sync finished cleanly, RFC3339.
    pub last_synced: Option<String>,
    /// Folder mode: the rolling pull request's URL, once one is open.
    pub pull_request: Option<String>,
}

impl DocsStatus {
    /// The answer for a project without docs.
    pub fn not_set_up() -> Self {
        Self {
            set_up: false,
            setting_up: false,
            setup_error: None,
            setup: None,
            state: SyncState::Synced,
            conflicts: Vec::new(),
            paused: false,
            auto: false,
            source: String::new(),
            branch: String::new(),
            root: String::new(),
            last_synced: None,
            pull_request: None,
        }
    }

    /// Whether the docs live in git, which their history and sync come from.
    /// Clients show neither for docs that don't (`source: state`).
    pub fn in_git(&self) -> bool {
        self.source != shelbi_core::DocsSource::State.as_str()
    }

    /// The answer while the hub sets the docs up.
    pub fn in_setup() -> Self {
        Self {
            setting_up: true,
            state: SyncState::Syncing,
            ..Self::not_set_up()
        }
    }

    /// The answer once a setup failed, for `why`.
    pub fn setup_failed(why: impl Into<String>) -> Self {
        Self {
            setup_error: Some(why.into()),
            ..Self::not_set_up()
        }
    }

    /// This answer with the setup's steps.
    pub fn with_setup(self, setup: Option<DocsSetup>) -> Self {
        Self { setup, ..self }
    }
}

/// A setup's steps as the hub reports them, for [`DocsStatus::setup`]. The
/// hub words them, so a client shows steps it doesn't know.
/// [`crate::docs_setup`] is what the clients draw from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocsSetup {
    /// In order: those done, then the one running and those after it, or
    /// the one that failed (with none after it).
    pub steps: Vec<DocsSetupLine>,
    /// How long the running step had been running when this was answered. A
    /// length, not a time: the hub's clock may be another machine's.
    pub running_ms: u64,
}

/// One step of a [`DocsSetup`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocsSetupLine {
    /// What the step does, worded for its state ("Checking GitHub for
    /// docs/planning…").
    pub text: String,
    pub state: StageState,
    /// Why it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// How long the step runs before the hub stops it.
    pub limit_secs: u64,
}

/// One folder or document of [`DocsReply::Tree`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocsNode {
    pub path: String,
    /// The file or folder name on disk.
    pub name: String,
    /// A document's first H1 (else its file name); a folder's name.
    pub title: String,
    pub kind: NodeKind,
    /// A folder's emoji icon, from its `.contextstore/settings.yml`, when
    /// it sets one. Absent from an older hub's answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// A folder's subfolders (in `folderOrder`), then its documents (pinned
    /// first, then by title). Empty for a document.
    pub children: Vec<DocsNode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NodeKind {
    Folder,
    Document,
}

/// One line of [`DocsReply::Matches`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocsMatch {
    pub path: String,
    /// 1-based.
    pub line: usize,
    pub text: String,
    /// Byte range of the match within `text`.
    pub start: usize,
    pub end: usize,
}

/// One row of [`DocsReply::Entries`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocsEntry {
    pub kind: EntryKind,
    /// A folder's or document's name on disk; a section's heading line as
    /// written (`## Goals`).
    pub name: String,
    /// Documentation-relative; a section's is its document's.
    pub path: String,
    /// A document's first H1 (else its file name); a folder's display name;
    /// a section's heading text.
    pub title: String,
    /// A section's heading level (1..=6); 0 otherwise.
    pub level: u8,
    /// A document's or section's lines and words; 0 for a folder.
    pub lines: usize,
    pub words: usize,
    /// A document's size; 0 otherwise.
    pub bytes: u64,
    /// A folder's documents (directly in it); 0 otherwise.
    pub documents: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryKind {
    Folder,
    Document,
    Section,
}

/// One task of [`DocsReply::Tasks`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocsTask {
    /// The document it's in.
    pub path: String,
    /// 1-based, in the document (also when asked for one section).
    pub line: usize,
    pub checked: bool,
    pub text: String,
}

/// One commit of [`DocsReply::Log`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocsCommit {
    pub sha: String,
    pub author: String,
    /// RFC3339.
    pub date: String,
    pub subject: String,
    /// The docs-relative files it touched.
    pub paths: Vec<String>,
    /// Who made its changes, when the hub that committed them said so and
    /// it was one of the two (`None` for a commit made elsewhere, or by
    /// both). Every commit is the hub's, in the user's git name, so this is
    /// what tells an agent's edit from the user's. Absent from an older
    /// hub's answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<Author>,
}

/// A held file's sides, for [`DocsReply::Conflict`]. `None` is "deleted on
/// that side" (or, for `base`, "added on both"). `ours` is the file as it
/// is on the hub's machine now (edits made while it's held included);
/// `theirs` what is committed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocsConflict {
    pub path: String,
    pub base: Option<String>,
    pub ours: Option<String>,
    pub theirs: Option<String>,
    pub detected_at: String,
}

/// Why docs request failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocsFailure {
    pub kind: FailureKind,
    pub message: String,
    /// [`DocsRequest::Init`]'s failure: the setup's steps, the last the one
    /// that failed. Absent from an older hub's answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<DocsSetup>,
    /// [`FailureKind::NotFound`] for a document that was renamed or moved:
    /// where it is now. Absent from an older hub's answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_to: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FailureKind {
    NotFound,
    Invalid,
    Exists,
    /// The file is held for a conflict, or the request needs one that isn't.
    Conflict,
    /// The project has no docs yet (`shelbi docs init` sets them up), or
    /// they're still being set up (the message says which).
    NotSetUp,
    Failed,
}

impl FailureKind {
    /// The exit code `shelbi docs` ends with: 2 not found, 3 invalid, 4
    /// conflict, 1 anything else (as `cstore`).
    pub fn exit_code(self) -> i32 {
        match self {
            FailureKind::NotFound => 2,
            FailureKind::Invalid | FailureKind::Exists => 3,
            FailureKind::Conflict => 4,
            FailureKind::NotSetUp | FailureKind::Failed => 1,
        }
    }
}

impl DocsReply {
    /// A [`DocsReply::Failed`] of `kind`.
    pub fn failed(kind: FailureKind, message: impl Into<String>) -> Self {
        DocsReply::Failed(DocsFailure {
            kind,
            message: message.into(),
            setup: None,
            moved_to: None,
        })
    }
}

/// Ask `project`'s docs on this machine's hub (started on demand).
/// Blocking.
pub fn ask_local(project: &str, req: DocsRequest) -> DocsReply {
    match crate::exec_daemon::app_request(project, &Request::Docs(req)) {
        Ok(Reply::Docs(reply)) => reply,
        Ok(other) => DocsReply::failed(FailureKind::Failed, format!("the hub answered something else ({other:?})")),
        Err(e) => DocsReply::failed(FailureKind::Failed, e.to_string()),
    }
}

/// Ask `link`'s project's docs, where the project lives: this machine's hub,
/// or the far one over the relay. Blocking.
pub fn ask(link: &ProjectLink, req: DocsRequest) -> DocsReply {
    if !link.is_remote() {
        return ask_local(&link.key().name, req);
    }
    match link.far_request(&Request::Docs(req)) {
        Ok(Reply::Docs(reply)) => reply,
        Ok(other) => DocsReply::failed(FailureKind::Failed, format!("the far hub answered something else ({other:?})")),
        Err(e) => DocsReply::failed(FailureKind::Failed, e),
    }
}

/// The editor command for `file`: $EDITOR, else $VISUAL, else `vi`, split
/// on whitespace so `code --wait` works. `shelbi docs edit` and the TUI's
/// Documentation `e` both run it, and wait for it to exit.
pub fn editor_argv(file: &std::path::Path, editor: Option<&str>, visual: Option<&str>) -> Vec<String> {
    let editor = editor
        .filter(|s| !s.trim().is_empty())
        .or_else(|| visual.filter(|s| !s.trim().is_empty()))
        .unwrap_or("vi");
    let mut argv: Vec<String> = editor.split_whitespace().map(String::from).collect();
    argv.push(file.to_string_lossy().into_owned());
    argv
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_round_trips_as_json() {
        let req = Request::Docs(DocsRequest::Write {
            path: "Plans/a.md".into(),
            content: "# A\n".into(),
            section: Some("## Goals".into()),
            by: Author::Agent,
            save: SaveKind::Replace,
        });
        let json = serde_json::to_value(&req).unwrap();
        let back: Request = serde_json::from_value(json).unwrap();
        assert_eq!(back, req);
    }

    #[test]
    fn failures_map_to_cstore_exit_codes() {
        assert_eq!(FailureKind::NotFound.exit_code(), 2);
        assert_eq!(FailureKind::Invalid.exit_code(), 3);
        assert_eq!(FailureKind::Conflict.exit_code(), 4);
        assert_eq!(FailureKind::Failed.exit_code(), 1);
    }

    /// A hub and a client of different versions still understand each other's
    /// status: the setup's fields are left out unless they say something, and
    /// their absence reads as "no setup running".
    #[test]
    fn the_setup_fields_are_optional_on_the_wire() {
        let plain = serde_json::to_string(&DocsStatus::not_set_up()).unwrap();
        assert!(!plain.contains("setting_up") && !plain.contains("\"setup"), "{plain}");
        assert_eq!(serde_json::from_str::<DocsStatus>(&plain).unwrap(), DocsStatus::not_set_up());
        let setup = DocsSetup {
            steps: vec![DocsSetupLine {
                text: "Checking GitHub for docs/planning…".into(),
                state: StageState::Running,
                detail: None,
                limit_secs: 120,
            }],
            running_ms: 1500,
        };
        for status in [
            DocsStatus::in_setup(),
            DocsStatus::in_setup().with_setup(Some(setup)),
            DocsStatus::setup_failed("no network"),
        ] {
            let json = serde_json::to_string(&status).unwrap();
            assert_eq!(serde_json::from_str::<DocsStatus>(&json).unwrap(), status);
            assert!(!status.set_up, "an older client reads it as not set up");
        }
    }

    #[test]
    fn sync_state_reads_as_its_wire_word() {
        assert_eq!(SyncState::Pending.to_string(), "pending");
        assert_eq!(SyncState::Error("no network".into()).to_string(), "error no network");
    }
}
