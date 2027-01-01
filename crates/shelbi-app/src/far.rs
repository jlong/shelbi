//! The app's requests that run where a project lives (remote-window P8).
//!
//! A window on a project on another machine reads that project through its
//! source and saves its config with `SaveConfig`. The rest of Settings'
//! actions, and Edit, can't run on this Mac at all:
//!
//! - **Workspace and machine changes** (`shelbi_orchestrator::pool_admin`)
//!   provision worktrees and check sessions on the project's machines, over
//!   the far hub's routes and keys.
//! - **Machine checks** (`shelbi_orchestrator::machine_readiness`) run SSH
//!   from the far hub to the machine, and record what they verified in the
//!   far hub's state.
//! - **Tracker connections** (`shelbi_orchestrator::tracker_connect`) and
//!   the Linear reads behind their pickers ([`crate::linear_setup`]) use the
//!   far machine's API keys and write the far project's config.
//! - **Edit** opens a far file: in a terminal session on the far machine
//!   running the far `$EDITOR` ([`FarFile`]), which the window shows in a
//!   window of its own. Far paths are never opened as local files.
//! - **Files** the changelog and docs refer to (their images, a changelog
//!   entry's attachments) are read there and copied here
//!   ([`crate::far_files`]).
//!
//! Each is one [`Request`] in a control `AppRequest` to the far daemon,
//! answered with one [`Reply`] (`shelbi_orchestrator::far::answer` is the
//! far side). [`crate::source::ProjectLink`] sends them, and builds the
//! Settings forms' services over them ([`pool_service`], [`machine_service`],
//! [`readiness_service`]).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use shelbi_core::pool::{
    AddWorkspace, MachineChange, MachineFields, PoolError, RemoveWorkspace, UpdateMachine, UpdateWorkspace,
    WorkspaceChange, WorkspaceRemoved,
};

use crate::exec::EditTarget;
use crate::settings::machine_check::{CheckOutcome, ReadinessRequest, ReadinessService, Record, Report};
use crate::settings::machine_form::MachineService;
use crate::settings::workspace_form::PoolService;
use crate::source::ProjectLink;

/// The file an editor session opens, on the far machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FarFile {
    /// An `edit:*` command's target, resolved there
    /// (`command_model::edit_target_path`).
    Target(EditTarget),
    /// A path on the far machine: a Settings file (a workflow's YAML, an
    /// agent's), or one Cmd+clicked in a far terminal. The first of
    /// `candidates` that exists there opens, at `line` and `column` when the
    /// editor takes them.
    Path {
        candidates: Vec<String>,
        #[serde(default)]
        line: Option<u32>,
        #[serde(default)]
        column: Option<u32>,
    },
    /// The project's `statuses.yaml`, written from the shipped catalog first
    /// when the project has none yet.
    Statuses,
}

impl FarFile {
    /// One far path.
    pub fn path(path: impl Into<String>) -> FarFile {
        FarFile::Path {
            candidates: vec![path.into()],
            line: None,
            column: None,
        }
    }
}

/// One request the far daemon runs for a window on its project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    AddWorkspace(AddWorkspace),
    UpdateWorkspace(UpdateWorkspace),
    RemoveWorkspace(RemoveWorkspace),
    AddMachine(MachineFields),
    UpdateMachine(UpdateMachine),
    /// Run a readiness check (or an install) from the far hub. Nothing is
    /// recorded: the window records a ready answer with
    /// [`Request::RecordMachine`] unless the check was stopped meanwhile.
    CheckMachine(ReadinessRequest),
    /// Record a verified binary in the far hub's state.
    RecordMachine(Record),
    /// Start an editor session on `file`, named [`editor_session_name`] with
    /// `key`.
    OpenEditor { key: String, file: FarFile },
    /// A read or write for the diff view (`crate::diff`): its changeset,
    /// blame, comments and viewed marks live on the project's machine.
    Diff(crate::diff::DiffRequest),
    /// Connect the project to a tracker, switch it, or disconnect it
    /// ([`crate::tracker_connect`]).
    ConnectTracker(crate::tracker_connect::ConnectTracker),
    /// A Linear read (or a key's login) for Settings' Linear pickers, with
    /// the project's machine's key.
    Linear(crate::linear_setup::LinearRequest),
    /// A GitHub read for Connect to an Issue tracker's pickers, through the
    /// project's machine's `gh` ([`crate::github_setup`]).
    Github(crate::github_setup::GithubRequest),
    /// Sync the project's status catalog from its tracker now (Settings ▸
    /// Workflows' "Sync now" on a Linear-managed catalog).
    SyncStatuses,
    /// What a first import of this connection would bring in (Connect to an
    /// Issue tracker's Review your first import), read where the project
    /// lives.
    ImportPreview(crate::tracker_connect::TrackerChoice),
    /// How many issues the project's local board holds (Review your first
    /// import's move card).
    LocalIssues,
    /// Move the project's local issues into this connection before it's
    /// switched to (the move card's Import), where the project lives.
    MoveIssues(crate::tracker_connect::TrackerChoice),
    /// A read or write of the project's docs, which the hub where the
    /// project lives is the single writer of ([`crate::docs`]). `wiki` is
    /// its name from before Documentation was called that, which an older
    /// client still sends.
    #[serde(alias = "wiki")]
    Docs(crate::docs::DocsRequest),
    /// Settings ▸ Issues' Board rules: a save, a preview or the pickers'
    /// values ([`crate::settings::board_rules`]), where the project lives.
    BoardRules(crate::settings::board_rules::RulesRequest),
    /// Where the project's changelog is stored, and changing it
    /// ([`crate::changelog_storage`]): the hub where the project lives
    /// writes the block, sets the place up and moves the entries.
    Changelog(crate::changelog_storage::StorageRequest),
    /// What Switch provider asks about a running session
    /// ([`crate::orchestrator_switch::ask`]), which the hub where the project
    /// lives reads and switches.
    Switch(crate::orchestrator_switch::SwitchRequest),
    /// A piece of a file the project's changelog or docs refer to: an image,
    /// or a changelog attachment ([`crate::far_files`]).
    File(crate::far_files::FileRequest),
    /// What Settings asks about the project's icon ([`crate::project_icon`]):
    /// the images there to choose from, and whether one can be it.
    Icon(crate::project_icon::IconRequest),
    /// Cancel job `id` (`shelbi job cancel`), which the project's machine
    /// runs.
    CancelJob { id: String },
}

impl Request {
    /// Whether this writes the project's settings. A hub that can't read part
    /// of one refuses it rather than save without that part.
    pub fn saves_settings(&self) -> bool {
        match self {
            Request::AddWorkspace(_)
            | Request::UpdateWorkspace(_)
            | Request::RemoveWorkspace(_)
            | Request::AddMachine(_)
            | Request::UpdateMachine(_)
            | Request::ConnectTracker(_)
            | Request::MoveIssues(_)
            | Request::BoardRules(_)
            | Request::Changelog(_) => true,
            Request::CheckMachine(_)
            | Request::RecordMachine(_)
            | Request::OpenEditor { .. }
            | Request::Diff(_)
            | Request::Linear(_)
            | Request::Github(_)
            | Request::SyncStatuses
            | Request::ImportPreview(_)
            | Request::LocalIssues
            | Request::Docs(_)
            | Request::Switch(_)
            | Request::File(_)
            | Request::Icon(_)
            | Request::CancelJob { .. } => false,
        }
    }
}

/// The settings an edit makes of `current`, when the side that made it may be
/// an older Shelbi: `shown` is what it read, `edited` what it wants. What
/// `current` has that it didn't read stays, where taking `edited` as it is
/// would drop it.
pub fn edit_over<T: Serialize + serde::de::DeserializeOwned>(
    current: &T,
    shown: &serde_json::Value,
    edited: T,
) -> T {
    use serde_json::Value::Object;
    let (Ok(Object(mut out)), Object(shown), Ok(Object(new))) =
        (serde_json::to_value(current), shown, serde_json::to_value(&edited))
    else {
        return edited;
    };
    out.retain(|key, _| new.contains_key(key) || !shown.contains_key(key));
    for (key, value) in new {
        if shown.get(&key) != Some(&value) {
            out.insert(key, value);
        }
    }
    serde_json::from_value(Object(out)).unwrap_or(edited)
}

/// The far daemon's answer to a [`Request`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Workspace(Result<WorkspaceChange, PoolError>),
    Removed(Result<WorkspaceRemoved, PoolError>),
    Machine(Result<MachineChange, PoolError>),
    Checked(CheckOutcome),
    Recorded,
    /// The editor session's name, or why it couldn't start.
    Editor(Result<String, String>),
    Diff(crate::diff::DiffReply),
    TrackerConnected(Result<crate::tracker_connect::Connected, crate::tracker_connect::ConnectError>),
    Linear(crate::linear_setup::LinearAnswer),
    Github(crate::github_setup::GithubAnswer),
    StatusesSynced(crate::tracker_connect::StatusSync),
    ImportPreview(Result<crate::tracker_connect::ImportPreview, String>),
    LocalIssues(Result<crate::tracker_connect::LocalIssueCount, String>),
    MovedIssues(Result<crate::tracker_connect::Moved, crate::tracker_connect::MoveFailed>),
    /// Read as `wiki` too, from an older far hub.
    #[serde(alias = "wiki")]
    Docs(crate::docs::DocsReply),
    BoardRules(crate::settings::board_rules::RulesReply),
    Changelog(crate::changelog_storage::StorageReply),
    Switch(crate::orchestrator_switch::SwitchReply),
    File(crate::far_files::FileReply),
    Icon(crate::project_icon::IconReply),
    JobCanceled(Result<(), String>),
}

/// The far paths a path Cmd+clicked in a far terminal may name: as
/// written when absolute or `~/…` (the far machine expands it), else under
/// the session's working directory `cwd` (a far path), with a diff's
/// `a/` / `b/` prefix dropped too. The far side opens the first that
/// exists.
pub fn link_candidates(path: &str, cwd: Option<&std::path::Path>) -> Vec<String> {
    if path.starts_with("~/") {
        return vec![path.to_string()];
    }
    if path.starts_with('/') {
        return vec![path.to_string()];
    }
    let Some(cwd) = cwd else {
        return Vec::new();
    };
    let mut out = vec![far_join(cwd, path)];
    if let Some(rest) = path.strip_prefix("a/").or_else(|| path.strip_prefix("b/")) {
        out.push(far_join(cwd, rest));
    }
    out
}

/// `rest` under the far directory `cwd`. A far path is POSIX, so on a
/// Windows hub it is joined with `/`, not this machine's `\`.
fn far_join(cwd: &std::path::Path, rest: &str) -> String {
    if cfg!(windows) {
        let base = cwd.to_string_lossy();
        if base.is_empty() || base.ends_with('/') {
            format!("{base}{rest}")
        } else {
            format!("{base}/{rest}")
        }
    } else {
        cwd.join(rest).to_string_lossy().into_owned()
    }
}

/// The session name an editor session started with `key` has.
pub fn editor_session_name(project: &str, key: &str) -> String {
    format!("{project}/edit/{key}")
}

/// Whether `key` may name an editor session: short, lowercase letters,
/// digits and `-`.
pub fn valid_editor_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 32 && key.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// A fresh key for an editor session.
pub fn fresh_editor_key() -> String {
    shelbi_client::fresh_client_id().to_ascii_lowercase()
}

/// Why a reply isn't the one the request asks for.
pub(crate) fn unexpected(reply: &Reply) -> String {
    format!("the far daemon answered something else ({reply:?})")
}

/// Connect `link`'s project to a tracker through its daemon (blocking).
pub fn connect_tracker(
    link: &ProjectLink,
    req: crate::tracker_connect::ConnectTracker,
) -> Result<crate::tracker_connect::Connected, crate::tracker_connect::ConnectError> {
    use crate::tracker_connect::ConnectError;
    match link.far_request(&Request::ConnectTracker(req)) {
        Ok(Reply::TrackerConnected(result)) => result,
        Ok(other) => Err(ConnectError::Failed(unexpected(&other))),
        Err(e) => Err(ConnectError::Failed(e)),
    }
}

/// Run a Linear picker read for `link`'s project through its daemon
/// (blocking). A failure to reach the daemon answers as a failed read.
pub fn linear(link: &ProjectLink, req: crate::linear_setup::LinearRequest) -> crate::linear_setup::LinearAnswer {
    use crate::linear_setup::{LinearAnswer, LinearFailure, LinearRequest};
    let failed = |req: &LinearRequest, why: String| match req {
        LinearRequest::Teams => LinearAnswer::Teams(Err(LinearFailure::Other(why))),
        LinearRequest::Login(_) => LinearAnswer::Login(Err(LinearFailure::Other(why))),
        LinearRequest::TeamLists { team_id } => LinearAnswer::TeamLists {
            team_id: team_id.clone(),
            projects: Err(why.clone()),
            labels: Err(why.clone()),
            users: Err(why),
        },
        LinearRequest::Preflight(connection) => {
            LinearAnswer::Preflight { connection: connection.clone(), result: Err(why) }
        }
        LinearRequest::Viewer => LinearAnswer::Viewer(Err(LinearFailure::Other(why))),
        LinearRequest::Workspace => LinearAnswer::Workspace(Err(LinearFailure::Other(why))),
    };
    match link.far_request(&Request::Linear(req.clone())) {
        Ok(Reply::Linear(answer)) => answer,
        Ok(other) => failed(&req, unexpected(&other)),
        Err(e) => failed(&req, e),
    }
}

/// Run a GitHub picker read for `link`'s project through its daemon
/// (blocking). A failure to reach the daemon answers as a failed read.
pub fn github(link: &ProjectLink, req: crate::github_setup::GithubRequest) -> crate::github_setup::GithubAnswer {
    use crate::github_setup::{GithubAnswer, GithubFailure, GithubRequest};
    let failed = |req: &GithubRequest, why: String| match req {
        GithubRequest::Account => GithubAnswer::Account(Err(GithubFailure::Other(why))),
        GithubRequest::Repos { owner } => GithubAnswer::Repos { owner: owner.clone(), result: Err(why) },
        GithubRequest::Preflight { repo } => GithubAnswer::Preflight { repo: repo.clone(), result: Err(why) },
        GithubRequest::Labels { repo } => GithubAnswer::Labels { repo: repo.clone(), result: Err(why) },
    };
    match link.far_request(&Request::Github(req.clone())) {
        Ok(Reply::Github(answer)) => answer,
        Ok(other) => failed(&req, unexpected(&other)),
        Err(e) => failed(&req, e),
    }
}

/// Sync `link`'s project's status catalog from its tracker through its
/// daemon (blocking). A failure to reach the daemon answers as a failed
/// sync.
pub fn sync_statuses(link: &ProjectLink) -> crate::tracker_connect::StatusSync {
    use crate::tracker_connect::StatusSync;
    match link.far_request(&Request::SyncStatuses) {
        Ok(Reply::StatusesSynced(sync)) => sync,
        Ok(other) => StatusSync::Failed(unexpected(&other)),
        Err(e) => StatusSync::Failed(e),
    }
}

/// Read what a first import of `choice` would bring in for `link`'s project
/// through its daemon (blocking).
pub fn import_preview(
    link: &ProjectLink,
    choice: crate::tracker_connect::TrackerChoice,
) -> Result<crate::tracker_connect::ImportPreview, String> {
    match link.far_request(&Request::ImportPreview(choice)) {
        Ok(Reply::ImportPreview(result)) => result,
        Ok(other) => Err(unexpected(&other)),
        Err(e) => Err(e),
    }
}

/// Run a Board rules request for `link`'s project through its daemon
/// (blocking). A failure to reach the daemon answers as a failed request.
pub fn board_rules(
    link: &ProjectLink,
    req: crate::settings::board_rules::RulesRequest,
) -> crate::settings::board_rules::RulesReply {
    use crate::settings::board_rules::{RulesReply, RulesRequest};
    let failed = |req: &RulesRequest, why: String| match req {
        RulesRequest::Save { .. } => RulesReply::Saved(Err(why)),
        RulesRequest::Preview { .. } => RulesReply::Preview(Err(why)),
        RulesRequest::Choices => RulesReply::Choices(Err(why)),
    };
    match link.far_request(&Request::BoardRules(req.clone())) {
        Ok(Reply::BoardRules(reply)) => reply,
        Ok(other) => failed(&req, unexpected(&other)),
        Err(e) => failed(&req, e),
    }
}

/// Count `link`'s project's local issues through its daemon (blocking).
pub fn local_issues(link: &ProjectLink) -> Result<crate::tracker_connect::LocalIssueCount, String> {
    match link.far_request(&Request::LocalIssues) {
        Ok(Reply::LocalIssues(result)) => result,
        Ok(other) => Err(unexpected(&other)),
        Err(e) => Err(e),
    }
}

/// Move `link`'s project's local issues into `choice` through its daemon
/// (blocking). A failure to reach the daemon answers as a move that never
/// started.
pub fn move_issues(
    link: &ProjectLink,
    choice: crate::tracker_connect::TrackerChoice,
) -> Result<crate::tracker_connect::Moved, crate::tracker_connect::MoveFailed> {
    use crate::tracker_connect::MoveFailed;
    match link.far_request(&Request::MoveIssues(choice)) {
        Ok(Reply::MovedIssues(result)) => result,
        Ok(other) => Err(MoveFailed::before_start(unexpected(&other))),
        Err(e) => Err(MoveFailed::before_start(format!("couldn't reach the project's machine: {e}"))),
    }
}

/// The workspace form's operations, run by the far daemon over `link`.
pub fn pool_service(link: &ProjectLink) -> PoolService {
    let (a, u, r) = (link.clone(), link.clone(), link.clone());
    PoolService {
        add: Arc::new(move |_, req| match a.far_request(&Request::AddWorkspace(req.clone())) {
            Ok(Reply::Workspace(result)) => result,
            Ok(other) => Err(PoolError::Provisioning(unexpected(&other))),
            Err(e) => Err(PoolError::Provisioning(e)),
        }),
        update: Arc::new(move |_, req| match u.far_request(&Request::UpdateWorkspace(req.clone())) {
            Ok(Reply::Workspace(result)) => result,
            Ok(other) => Err(PoolError::Provisioning(unexpected(&other))),
            Err(e) => Err(PoolError::Provisioning(e)),
        }),
        remove: Arc::new(move |_, req| match r.far_request(&Request::RemoveWorkspace(req.clone())) {
            Ok(Reply::Removed(result)) => result,
            Ok(other) => Err(PoolError::Provisioning(unexpected(&other))),
            Err(e) => Err(PoolError::Provisioning(e)),
        }),
    }
}

/// The machine form's operations, run by the far daemon over `link`.
pub fn machine_service(link: &ProjectLink) -> MachineService {
    let (a, u) = (link.clone(), link.clone());
    MachineService {
        add: Arc::new(move |_, fields| match a.far_request(&Request::AddMachine(fields.clone())) {
            Ok(Reply::Machine(result)) => result,
            Ok(other) => Err(PoolError::Persistence(unexpected(&other))),
            Err(e) => Err(PoolError::Persistence(e)),
        }),
        update: Arc::new(move |_, req| match u.far_request(&Request::UpdateMachine(req.clone())) {
            Ok(Reply::Machine(result)) => result,
            Ok(other) => Err(PoolError::Persistence(unexpected(&other))),
            Err(e) => Err(PoolError::Persistence(e)),
        }),
    }
}

/// How often a far check's waiter looks at its stop flag.
const STOP_POLL: Duration = Duration::from_millis(100);

/// The machine forms' readiness check and setup, run from the far hub
/// over `link`. A check stopped meanwhile answers [`Report::cancelled`] at
/// once (the far one runs out on its own deadline, and its answer is
/// dropped); a ready one is recorded far side, unless it was stopped
/// ([`ReadinessService::run`]).
pub fn readiness_service(link: &ProjectLink) -> ReadinessService {
    let (c, r) = (link.clone(), link.clone());
    ReadinessService {
        check: Arc::new(move |request, cancel: Arc<AtomicBool>| {
            let (tx, rx) = std::sync::mpsc::channel();
            let link = c.clone();
            let request = request.clone();
            std::thread::spawn(move || {
                let _ = tx.send(link.far_request(&Request::CheckMachine(request)));
            });
            loop {
                if cancel.load(Ordering::Acquire) {
                    return CheckOutcome::Checked(Report::cancelled());
                }
                match rx.recv_timeout(STOP_POLL) {
                    Ok(Ok(Reply::Checked(outcome))) => return outcome,
                    Ok(Ok(other)) => return far_check_failed(unexpected(&other)),
                    Ok(Err(e)) => return far_check_failed(e),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        return far_check_failed("the check stopped without an answer".into())
                    }
                }
            }
        }),
        record: Arc::new(move |record| {
            if let Err(e) = r.far_request(&Request::RecordMachine(record.clone())) {
                tracing::warn!(machine = %record.machine, error = %e, "couldn't record the far machine's check");
            }
        }),
    }
}

/// A far check that never ran: the far hub couldn't be asked.
fn far_check_failed(why: String) -> CheckOutcome {
    use crate::settings::machine_check::Reach;
    CheckOutcome::Checked(Report::unreached(
        Reach::Unreachable,
        "Not checked",
        format!("Couldn't ask the project's hub to check the machine: {why}"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edit_by_an_older_side_keeps_what_it_never_saw() {
        #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
        struct Team {
            team: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            label: Option<String>,
            /// Only this, newer, build knows it.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            cycle: Option<String>,
        }
        let team = |label: Option<&str>, cycle: Option<&str>| Team {
            team: "ENG".into(),
            label: label.map(Into::into),
            cycle: cycle.map(Into::into),
        };
        let current = team(Some("bug"), Some("7"));
        let shown = serde_json::json!({ "team": "ENG", "label": "bug" });
        // A change, and a removal: the cycle stays either way.
        assert_eq!(edit_over(&current, &shown, team(Some("feature"), None)), team(Some("feature"), Some("7")));
        assert_eq!(edit_over(&current, &shown, team(None, None)), team(None, Some("7")));
        // A side that did see it may remove it.
        let all = serde_json::to_value(&current).unwrap();
        assert_eq!(edit_over(&current, &all, team(Some("bug"), None)), team(Some("bug"), None));
    }

    #[test]
    fn requests_and_replies_cross_the_wire() {
        let requests = [
            Request::AddMachine(MachineFields {
                name: "Build".into(),
                kind: shelbi_core::MachineKind::Ssh,
                host: Some("build".into()),
                work_dir: "/srv/p".into(),
                tags: vec!["gpu".into()],
            }),
            Request::OpenEditor {
                key: "ab12".into(),
                file: FarFile::Target(EditTarget::Agent("developer".into())),
            },
            Request::OpenEditor {
                key: "ab13".into(),
                file: FarFile::Path {
                    candidates: vec!["/srv/p/src/main.rs".into()],
                    line: Some(4),
                    column: None,
                },
            },
        ];
        for r in requests {
            let json = serde_json::to_value(&r).unwrap();
            assert_eq!(serde_json::from_value::<Request>(json).unwrap(), r);
        }
        let replies = [
            Reply::Machine(Err(PoolError::Conflict("changed".into()))),
            Reply::Checked(CheckOutcome::Checked(Report::cancelled())),
            Reply::Editor(Ok("p/edit/ab12".into())),
            Reply::Recorded,
        ];
        for r in replies {
            let json = serde_json::to_value(&r).unwrap();
            assert_eq!(serde_json::from_value::<Reply>(json).unwrap(), r);
        }
    }

    #[test]
    fn a_docs_request_and_reply_read_under_their_old_wiki_name() {
        // An older client or hub says `wiki`; this one writes `docs`.
        let req = Request::Docs(crate::docs::DocsRequest::Init);
        let json = serde_json::to_string(&req).unwrap();
        assert!(json.starts_with(r#"{"docs":"#), "{json}");
        let old = json.replacen(r#"{"docs":"#, r#"{"wiki":"#, 1);
        assert_eq!(serde_json::from_str::<Request>(&old).unwrap(), req);
        let reply = Reply::Docs(crate::docs::DocsReply::failed(crate::docs::FailureKind::Failed, "x"));
        let json = serde_json::to_string(&reply).unwrap();
        let old = json.replacen(r#"{"docs":"#, r#"{"wiki":"#, 1);
        assert_eq!(serde_json::from_str::<Reply>(&old).unwrap(), reply);
    }

    #[test]
    fn a_clicked_far_path_resolves_on_the_far_side() {
        let cwd = std::path::Path::new("/srv/p");
        assert_eq!(link_candidates("~/notes.md", Some(cwd)), ["~/notes.md"]);
        assert_eq!(link_candidates("/etc/hosts", Some(cwd)), ["/etc/hosts"]);
        assert_eq!(link_candidates("b/src/main.rs", Some(cwd)), ["/srv/p/b/src/main.rs", "/srv/p/src/main.rs"]);
        assert!(link_candidates("src/main.rs", None).is_empty());
    }

    #[test]
    fn editor_keys_are_plain_and_name_their_session() {
        let key = fresh_editor_key();
        assert!(valid_editor_key(&key), "{key}");
        assert!(!valid_editor_key("../x"));
        assert!(!valid_editor_key(""));
        assert_eq!(editor_session_name("shelbi", "ab12"), "shelbi/edit/ab12");
    }
}
