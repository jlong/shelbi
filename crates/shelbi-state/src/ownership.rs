//! Tracker ownership: which issues on a shared remote tracker belong to the
//! authenticated user, and so may be started by this user's orchestrator.
//!
//! Several people can share one GitHub repository's issues or one Linear team,
//! each running their own
//! Shelbi hub. Without a gate, one person's orchestrator would dispatch any card
//! that reached a `ready` status, including a teammate's. So on a remote tracker
//! an issue is this user's only when its native tracker assignees
//! ([`IssueFile::tracker_assignees`]) include the authenticated login, and every
//! orchestrator-driven start (the Zen scan, `issue start` / `issue resume`, the
//! daemon's active-gate dispatch and review auto-load) goes through the one
//! [`OwnershipGate`] here.
//!
//! The filesystem backend has no ownership concept: its gate is
//! [`OwnershipGate::Unrestricted`] and nothing is filtered, so local boards
//! behave exactly as before. When the login can't be resolved the gate **fails
//! closed** ([`OwnershipGate::FailClosed`]): starting an issue we can't prove is
//! the user's is the one outcome this exists to prevent. Never fail open.
//!
//! On a tracker project some issues can stay **local** (`IssueHome::Local`,
//! plan `Plans/tracker-per-workflow.md` D13): they live in Shelbi's own
//! `tasks/` files, not on the shared tracker, so nobody else can be working on
//! them and they are always the user's. A decision about one issue therefore
//! takes the project's gate narrowed to that issue ([`OwnershipGate::for_issue`]):
//! [`OwnershipGate::Unrestricted`] for a local issue, the login gate for a
//! tracker one.
//!
//! A human can claim an issue explicitly with `shelbi issue start <id> --take`
//! ([`ensure_owned_for_dispatch`] with `take`), which assigns it to them on the
//! tracker first. The orchestrator never passes that override on its own.
//!
//! The agent rules each issue is under (the project's `agent_rules`, with the
//! board rules' overrides) adjust the gate: with `assigned_only` off an
//! **unassigned** issue is startable too, and starting it claims it as `--take`
//! would. [`crate::issue_rules::StartPolicy`] combines the two, and is what a
//! caller deciding about an issue asks. A teammate's issue stays off limits
//! either way, and an unresolved login still fails closed (there is no one to
//! assign it to).

use std::fmt;

use serde::{Deserialize, Serialize};

use shelbi_core::{IssueTrackerBackend, IssueTrackerConfig, Result};

use crate::issue_rules::{RuleSource, StartPolicy};
use crate::{IssueFile, IssueStore};

/// Who "the user" is for tracker ownership, and hence which issues pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnershipGate {
    /// Filesystem backend (or any backend with no tracker-side ownership): no
    /// ownership filtering.
    Unrestricted,
    /// Remote tracker with the authenticated login resolved: an issue passes
    /// only when its tracker assignees include this login (case-insensitive,
    /// matching GitHub login semantics).
    RequireAssignee(String),
    /// Remote tracker whose authenticated login could not be resolved: nothing
    /// passes (fail closed).
    FailClosed,
}

/// Whose an issue is on a remote tracker, relative to the authenticated user.
/// What `issue list` / `show`, the boards and the `owner=` event token show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackerOwner {
    /// Assigned to the authenticated user (possibly alongside others).
    Me,
    /// Assigned only to other accounts (their logins).
    Other(Vec<String>),
    /// Nobody is assigned on the tracker.
    Unassigned,
    /// Nobody is assigned, and starting the issue assigns it to the user first
    /// (its `assigned_only` rule is off).
    ClaimOnStart,
    /// The user's own login is unknown, so it can't be told whether these
    /// assignees include them (an empty list reads as unassigned instead).
    Unknown(Vec<String>),
}

impl TrackerOwner {
    /// Whether the issue is the authenticated user's.
    pub fn is_mine(&self) -> bool {
        matches!(self, TrackerOwner::Me)
    }

    /// The `owner=` value on task event lines: `me`, `other:<login>[,<login>]`,
    /// `unassigned`, or `unknown` (the user's login is unresolved). One token,
    /// so a reaction rule can match it without another call. An issue that
    /// starting would claim gets a second one, `unassigned claim=on_start`
    /// ([`CLAIM_ON_START`]).
    pub fn token(&self) -> String {
        match self {
            TrackerOwner::Me => "me".to_string(),
            TrackerOwner::Other(logins) => format!("other:{}", logins.join(",")),
            TrackerOwner::Unassigned => "unassigned".to_string(),
            TrackerOwner::ClaimOnStart => format!("unassigned {CLAIM_ON_START}"),
            TrackerOwner::Unknown(_) => "unknown".to_string(),
        }
    }

    /// A short label for a list column or a board card: `me`, `@alice`,
    /// `@alice, @bob`, `unassigned`, or `claim on start`. An unknown owner names the assignees,
    /// since that is all that is known.
    pub fn label(&self) -> String {
        match self {
            TrackerOwner::Me => "me".to_string(),
            TrackerOwner::Other(logins) | TrackerOwner::Unknown(logins) => at_logins(logins),
            TrackerOwner::Unassigned => "unassigned".to_string(),
            TrackerOwner::ClaimOnStart => "claim on start".to_string(),
        }
    }
}

/// `@a, @b` for a non-empty login list.
fn at_logins(logins: &[String]) -> String {
    logins
        .iter()
        .map(|l| format!("@{l}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The gate a local issue answers to, whatever the project's gate is.
static UNRESTRICTED: OwnershipGate = OwnershipGate::Unrestricted;

impl OwnershipGate {
    /// This (project) gate narrowed to one issue: [`OwnershipGate::Unrestricted`]
    /// for a local issue (it lives on Shelbi's own board, so it is always the
    /// user's), this gate unchanged for an issue that lives in the tracker.
    /// Every per-issue ownership decision goes through it (plan D13).
    pub fn for_issue(&self, tf: &IssueFile) -> &OwnershipGate {
        if tf.home.is_local() {
            &UNRESTRICTED
        } else {
            self
        }
    }

    /// Whether an issue carrying these tracker assignees passes the gate.
    pub fn allows(&self, tracker_assignees: &[String]) -> bool {
        match self {
            OwnershipGate::Unrestricted => true,
            OwnershipGate::RequireAssignee(login) => tracker_assignees
                .iter()
                .any(|a| a.eq_ignore_ascii_case(login)),
            OwnershipGate::FailClosed => false,
        }
    }

    /// Whose an issue with these assignees is, or `None` on an unrestricted
    /// (filesystem) board, which has no ownership to show.
    pub fn owner(&self, tracker_assignees: &[String]) -> Option<TrackerOwner> {
        match self {
            OwnershipGate::Unrestricted => None,
            _ if tracker_assignees.is_empty() => Some(TrackerOwner::Unassigned),
            OwnershipGate::RequireAssignee(_) if self.allows(tracker_assignees) => {
                Some(TrackerOwner::Me)
            }
            OwnershipGate::RequireAssignee(_) => {
                Some(TrackerOwner::Other(tracker_assignees.to_vec()))
            }
            OwnershipGate::FailClosed => Some(TrackerOwner::Unknown(tracker_assignees.to_vec())),
        }
    }

    /// The authenticated login, when this gate resolved one.
    pub fn login(&self) -> Option<&str> {
        match self {
            OwnershipGate::RequireAssignee(login) => Some(login),
            _ => None,
        }
    }

    /// Refuse issue `id` unless it passes, with a message that names its
    /// assignees and how to claim it.
    pub fn check(&self, id: &str, tracker_assignees: &[String]) -> std::result::Result<(), NotOwned> {
        if self.allows(tracker_assignees) {
            return Ok(());
        }
        Err(NotOwned {
            id: id.to_string(),
            login: self.login().map(str::to_string),
            owner: self
                .owner(tracker_assignees)
                .unwrap_or(TrackerOwner::Unassigned),
            login_check: login_check(None),
            assigned_only: None,
        })
    }
}

/// Why the gate refused an issue. `Display` is the user-facing refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotOwned {
    pub id: String,
    /// The authenticated login, when it resolved.
    pub login: Option<String>,
    pub owner: TrackerOwner,
    /// What to check when the login didn't resolve ([`login_check`]).
    pub login_check: &'static str,
    /// Where the "Only work on issues assigned to me" rule that refused an
    /// unassigned issue came from (with it off, the start would claim it).
    /// `None` when something else refused it.
    pub assigned_only: Option<RuleSource>,
}

impl NotOwned {
    /// Name `backend`'s own login check in the refusal.
    pub fn for_backend(mut self, backend: IssueTrackerBackend) -> Self {
        self.login_check = login_check(Some(backend));
        self
    }
}

/// What a user runs to see whether their tracker login works: `gh auth
/// status` on GitHub, `shelbi tracker linear status` on Linear, else a
/// generic phrase.
pub fn login_check(backend: Option<IssueTrackerBackend>) -> &'static str {
    match backend {
        Some(IssueTrackerBackend::Github) => "`gh auth status`",
        Some(IssueTrackerBackend::Linear) => "`shelbi tracker linear status`",
        _ => "your issue-tracker login",
    }
}

impl fmt::Display for NotOwned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let id = &self.id;
        let you = self
            .login
            .as_deref()
            .map(|l| format!("you (@{l})"))
            .unwrap_or_else(|| "you".to_string());
        match &self.owner {
            TrackerOwner::Me => write!(f, "issue `{id}` is assigned to {you}"),
            TrackerOwner::Other(logins) => write!(
                f,
                "issue `{id}` is assigned to {} on the issue tracker, not to {you}; Shelbi only \
                 starts issues assigned to you. To take it over, run `shelbi issue start {id} \
                 --take` (assigns it to you on the tracker, then starts it)",
                at_logins(logins)
            ),
            TrackerOwner::Unassigned | TrackerOwner::ClaimOnStart => {
                write!(
                    f,
                    "issue `{id}` is not assigned to anyone on the issue tracker; Shelbi only \
                     starts issues assigned to you. Assign it to yourself on the tracker, or run \
                     `shelbi issue start {id} --take` to claim and start it"
                )?;
                match &self.assigned_only {
                    None => Ok(()),
                    Some(RuleSource::Project) => write!(
                        f,
                        ". This is the project's agent rule \"Only work on issues assigned to me\" \
                         (`issue_tracker.agent_rules.assigned_only`); turn it off in Settings ▸ \
                         Issues to let Shelbi start unassigned issues"
                    ),
                    Some(RuleSource::BoardRule(rule)) => write!(
                        f,
                        ". This is \"Only work on issues assigned to me\" on the board rule `{rule}` \
                         (its `agent_rules.assigned_only`); turn it off there, in Settings ▸ Issues, \
                         to let Shelbi start its unassigned issues"
                    ),
                    Some(RuleSource::Unsettled) => write!(
                        f,
                        ". The project's board rules haven't been applied to it yet, so Shelbi \
                         can't tell whether one lets it start unassigned issues; they are applied \
                         at the next board refresh"
                    ),
                }
            }
            TrackerOwner::Unknown(logins) => {
                let assigned = if logins.is_empty() {
                    String::new()
                } else {
                    format!(" (assigned to {})", at_logins(logins))
                };
                write!(
                    f,
                    "refusing to start issue `{id}`{assigned}: your issue-tracker login could \
                     not be resolved, so Shelbi can't tell whether it is assigned to you. Check \
                     {}, then retry",
                    self.login_check
                )
            }
        }
    }
}

impl std::error::Error for NotOwned {}

/// The gate for a board render or a cadence scan (the Zen scan, the daemon's
/// dispatch passes, event lines): the login comes from the daemon-owned board
/// index (`board-index.json`'s `viewer_login`) with **no** API call, so a
/// heartbeat-cadence caller adds no tracker request per tick. A remote backend
/// whose index carries no login (cold, or a token with no identity) fails
/// closed.
pub fn gate_from_index(project: &str, cfg: &IssueTrackerConfig) -> Result<OwnershipGate> {
    if !cfg.backend.is_remote() {
        return Ok(OwnershipGate::Unrestricted);
    }
    Ok(match crate::read_board_index_viewer_login(project, cfg)? {
        Some(login) if !login.is_empty() => OwnershipGate::RequireAssignee(login),
        _ => OwnershipGate::FailClosed,
    })
}

/// The gate for a one-off dispatch (`issue start`, `issue resume`, a gate
/// dispatch): the store's [`IssueStore::viewer_login`], which reads the board
/// index first and falls back to one live identity read, so a start right after
/// the hub opens (before the index carries a login) still resolves. Fails
/// closed when neither yields a login.
pub fn dispatch_gate(cfg: &IssueTrackerConfig, store: &dyn IssueStore) -> OwnershipGate {
    if !cfg.backend.is_remote() {
        return OwnershipGate::Unrestricted;
    }
    match store.viewer_login() {
        Some(login) if !login.is_empty() => OwnershipGate::RequireAssignee(login),
        _ => OwnershipGate::FailClosed,
    }
}

/// What [`ensure_owned_for_dispatch`] did to let a dispatch through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Claim {
    /// The board has no ownership (filesystem): nothing to check.
    NotNeeded,
    /// Already assigned to the user.
    AlreadyMine,
    /// `--take`: the issue was assigned to `login` on the tracker just now.
    Took { login: String },
}

/// The one ownership check every dispatch path runs before starting `tf`:
/// `Ok` when the issue is the user's (or it has no ownership: a filesystem
/// board, or a local issue on a tracker project); with
/// `take`, an issue that isn't yet is first assigned to the user on the
/// tracker. `Err` is the user-facing refusal. Only an explicit human request
/// passes `take`; automatic dispatch never does. With the issue's
/// `assigned_only` rule off (the project's, or a board rule's:
/// [`StartPolicy::claims_on_start`]), an unassigned issue is claimed the same
/// way without `take`; a teammate's still needs it.
pub fn ensure_owned_for_dispatch(
    project: &str,
    cfg: &IssueTrackerConfig,
    store: &dyn IssueStore,
    tf: &IssueFile,
    take: bool,
) -> std::result::Result<Claim, String> {
    if tf.home.is_local() {
        // A local issue has no tracker-side owner: it is always the user's,
        // and there is no tracker login to resolve for it.
        return Ok(Claim::NotNeeded);
    }
    let policy = StartPolicy::for_dispatch(project, cfg, store);
    let gate = &policy.gate;
    match gate {
        OwnershipGate::Unrestricted => return Ok(Claim::NotNeeded),
        _ if policy.is_mine(tf) => return Ok(Claim::AlreadyMine),
        _ => {}
    }
    let id = &tf.task.id;
    if !take && !policy.claims_on_start(tf) {
        let mut refusal = gate
            .check(id, &tf.tracker_assignees)
            .expect_err("a refused issue fails the check")
            .for_backend(cfg.backend);
        let under = policy.rules.for_issue(tf);
        if under.rules.assigned_only && refusal.owner == TrackerOwner::Unassigned && gate.login().is_some() {
            refusal.assigned_only = Some(under.assigned_only_from);
        }
        return Err(refusal.to_string());
    }
    let Some(login) = gate.login().map(str::to_string) else {
        return Err(format!(
            "can't take issue `{id}`: your issue-tracker login could not be resolved (check \
             {}), so Shelbi can't assign it to you",
            login_check(Some(cfg.backend))
        ));
    };
    let after = store
        .claim(id)
        .map_err(|e| format!("taking issue `{id}` (assigning it to @{login}): {e}"))?;
    if !gate.allows(&after) {
        return Err(format!(
            "the issue tracker did not assign `{id}` to @{login} (assignees now: {}); you may \
             lack permission to assign issues on this tracker. Nothing was started",
            if after.is_empty() { "none".to_string() } else { at_logins(&after) }
        ));
    }
    Ok(Claim::Took { login })
}

/// A warning when an issue Shelbi just created on a remote tracker did not end
/// up assigned to the user (the login was unresolved, or the tracker dropped
/// the assignee), so the create still lands but the user learns why it won't
/// be dispatched. `None` when it is theirs, or the board has no ownership. Only
/// for an issue created in the tracker: one a tracker project created local
/// has no tracker owner, so its caller doesn't ask.
pub fn creation_warning(
    cfg: &IssueTrackerConfig,
    store: &dyn IssueStore,
    id: &str,
    tracker_assignees: &[String],
) -> Option<String> {
    let gate = dispatch_gate(cfg, store);
    if gate.allows(tracker_assignees) {
        return None;
    }
    Some(match gate.login() {
        Some(login) => format!(
            "warning: created `{id}`, but the issue tracker did not assign it to @{login} (you \
             may lack permission to assign issues on this tracker). Shelbi will not start it \
             until it is assigned to you; assign it on the tracker, or run `shelbi issue start \
             {id} --take`"
        ),
        None => format!(
            "warning: created `{id}` unassigned: your issue-tracker login could not be resolved \
             (check {}). Shelbi will not start it until it is assigned to you",
            login_check(Some(cfg.backend))
        ),
    })
}

/// The `owner=` token for task `task_id`'s event lines, read with no API call
/// from the board index (its assignees and the viewer login). `None` on a
/// filesystem board, for a local issue on a tracker project (it lives in
/// `tasks/`, not the tracker's index, and is always the user's: the template
/// reads a line with no `owner=` that way), or when the open index doesn't
/// carry the issue (a terminal card, or one created since the last tick), so
/// the token is simply omitted.
///
/// An unassigned issue that starting would claim (its `assigned_only` rule is
/// off, by the project or by a board rule) gets a second token, `owner=unassigned
/// claim=on_start`, so the orchestrator knows a plain `shelbi issue start`
/// takes it. `owner=` itself never changes meaning.
pub fn event_owner_token(project: &str, task_id: &str) -> Option<String> {
    let cfg = crate::load_project(project).ok()?.issue_tracker;
    if !cfg.backend.is_remote() {
        return None;
    }
    // A local issue lives on disk, never in the tracker's index; an id both
    // halves hold is the local one's (plan D8).
    if crate::issue_is_local(project, task_id) {
        return None;
    }
    let tf = crate::indexed_issue(project, &cfg, task_id)?;
    Some(StartPolicy::from_index(project, &cfg).ok()?.owner(&tf)?.token())
}

/// The token after `owner=unassigned` on a task event line when starting the
/// issue would claim it (the `assigned_only` rule is off).
pub const CLAIM_ON_START: &str = "claim=on_start";

#[cfg(test)]
mod tests {
    use shelbi_core::AgentRules;

    use super::*;

    fn logins(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn require_assignee_passes_only_the_users_own_issue() {
        let gate = OwnershipGate::RequireAssignee("octocat".into());
        assert!(gate.allows(&logins(&["octocat"])));
        assert!(gate.allows(&logins(&["hubot", "OctoCat"])), "case-insensitive, co-assigned");
        assert!(!gate.allows(&logins(&["someone-else"])));
        assert!(!gate.allows(&[]));
    }

    #[test]
    fn fail_closed_passes_nothing_and_unrestricted_passes_everything() {
        assert!(!OwnershipGate::FailClosed.allows(&logins(&["octocat"])));
        assert!(!OwnershipGate::FailClosed.allows(&[]));
        assert!(OwnershipGate::Unrestricted.allows(&logins(&["someone-else"])));
        assert!(OwnershipGate::Unrestricted.allows(&[]));
    }

    #[test]
    fn owner_classifies_mine_others_and_unassigned() {
        let gate = OwnershipGate::RequireAssignee("octocat".into());
        assert_eq!(gate.owner(&logins(&["octocat"])), Some(TrackerOwner::Me));
        assert_eq!(
            gate.owner(&logins(&["alice", "bob"])),
            Some(TrackerOwner::Other(logins(&["alice", "bob"])))
        );
        assert_eq!(gate.owner(&[]), Some(TrackerOwner::Unassigned));
        assert_eq!(
            OwnershipGate::FailClosed.owner(&logins(&["alice"])),
            Some(TrackerOwner::Unknown(logins(&["alice"])))
        );
        assert_eq!(OwnershipGate::FailClosed.owner(&[]), Some(TrackerOwner::Unassigned));
        // A filesystem board has no ownership to show.
        assert_eq!(OwnershipGate::Unrestricted.owner(&logins(&["alice"])), None);
    }

    #[test]
    fn owner_tokens_and_labels() {
        assert_eq!(TrackerOwner::Me.token(), "me");
        assert_eq!(TrackerOwner::Other(logins(&["alice", "bob"])).token(), "other:alice,bob");
        assert_eq!(TrackerOwner::Unassigned.token(), "unassigned");
        assert_eq!(TrackerOwner::Unknown(logins(&["alice"])).token(), "unknown");
        assert_eq!(TrackerOwner::Me.label(), "me");
        assert_eq!(TrackerOwner::Other(logins(&["alice", "bob"])).label(), "@alice, @bob");
        assert_eq!(TrackerOwner::Unassigned.label(), "unassigned");
        assert_eq!(TrackerOwner::ClaimOnStart.token(), "unassigned claim=on_start");
        assert_eq!(TrackerOwner::ClaimOnStart.label(), "claim on start");
    }

    #[test]
    fn refusals_name_the_assignees_and_the_take_override() {
        let gate = OwnershipGate::RequireAssignee("octocat".into());
        let theirs = gate.check("t", &logins(&["alice"])).unwrap_err().to_string();
        assert!(theirs.contains("assigned to @alice"), "{theirs}");
        assert!(theirs.contains("not to you (@octocat)"), "{theirs}");
        assert!(theirs.contains("shelbi issue start t --take"), "{theirs}");

        let nobody = gate.check("t", &[]).unwrap_err().to_string();
        assert!(nobody.contains("not assigned to anyone"), "{nobody}");
        assert!(nobody.contains("--take"), "{nobody}");

        let unknown = OwnershipGate::FailClosed
            .check("t", &logins(&["octocat"]))
            .unwrap_err()
            .to_string();
        assert!(unknown.contains("login could not be resolved"), "{unknown}");
        assert!(unknown.contains("assigned to @octocat"), "{unknown}");
        assert!(unknown.contains("Check your issue-tracker login, then retry"), "{unknown}");
        // Each tracker names its own login check; Linear never mentions `gh`.
        let refused = |backend| {
            OwnershipGate::FailClosed
                .check("t", &logins(&["grace"]))
                .unwrap_err()
                .for_backend(backend)
                .to_string()
        };
        assert!(refused(IssueTrackerBackend::Github).contains("Check `gh auth status`"));
        let linear = refused(IssueTrackerBackend::Linear);
        assert!(linear.contains("Check `shelbi tracker linear status`"), "{linear}");
        assert!(!linear.contains("gh "), "{linear}");

        assert!(gate.check("t", &logins(&["octocat"])).is_ok());
    }

    #[test]
    fn assigned_only_off_makes_unassigned_issues_startable_but_never_a_teammates() {
        let policy = |gate: OwnershipGate, assigned_only| StartPolicy {
            gate,
            rules: crate::StartRules::project_only(AgentRules { assigned_only, ..AgentRules::default() }),
        };
        let octocat = OwnershipGate::RequireAssignee("octocat".into());
        let issue = |assignees: &[&str]| issue_at("eng-1", linear_home(), assignees);
        // On (the default): only the user's own.
        let on = policy(octocat.clone(), true);
        assert!(on.startable(&issue(&["octocat"])));
        assert!(!on.startable(&issue(&[])));
        assert!(!on.claims_on_start(&issue(&[])));
        assert_eq!(on.owner(&issue(&[])), Some(TrackerOwner::Unassigned));
        // Off: an unassigned issue too, claimed on start; a teammate's never.
        let off = policy(octocat, false);
        assert!(off.startable(&issue(&[])));
        assert!(off.claims_on_start(&issue(&[])));
        assert_eq!(off.owner(&issue(&[])), Some(TrackerOwner::ClaimOnStart));
        assert!(!off.startable(&issue(&["alice"])));
        assert!(!off.claims_on_start(&issue(&["octocat"])), "already mine: nothing to claim");
        // An unknown login can't claim anything, so it still fails closed.
        assert!(!policy(OwnershipGate::FailClosed, false).startable(&issue(&[])));
        // The filesystem board is unrestricted whatever the rules.
        assert!(policy(OwnershipGate::Unrestricted, true).startable(&issue(&["alice"])));
        assert!(!policy(OwnershipGate::Unrestricted, false).claims_on_start(&issue(&[])), "no login, no claim");
    }

    fn issue_at(id: &str, home: crate::IssueHome, assignees: &[&str]) -> IssueFile {
        let task: shelbi_core::Issue = yaml_serde::from_str(&format!(
            "id: {id}\ntitle: {id}\ncolumn: todo\npriority: 0\n\
             created_at: 2026-01-01T00:00:00Z\nupdated_at: 2026-01-01T00:00:00Z\n"
        ))
        .unwrap();
        IssueFile { task, body: String::new(), tracker_assignees: logins(assignees), home }
    }

    fn linear_home() -> crate::IssueHome {
        crate::IssueHome::Tracker {
            backend: IssueTrackerBackend::Linear,
            identifier: Some("ENG-1".into()),
            url: None,
            rank: None,
        }
    }

    #[test]
    fn a_local_issue_answers_to_no_gate_and_a_tracker_issue_to_the_projects() {
        let gate = OwnershipGate::RequireAssignee("octocat".into());
        let local = issue_at("scratch", crate::IssueHome::Local, &[]);
        let theirs = issue_at("eng-1", linear_home(), &["alice"]);
        assert_eq!(*gate.for_issue(&local), OwnershipGate::Unrestricted);
        assert_eq!(gate.for_issue(&local).owner(&local.tracker_assignees), None);
        assert!(StartPolicy::from(gate.clone()).startable(&local));
        assert_eq!(*gate.for_issue(&theirs), gate);
        assert!(!gate.for_issue(&theirs).allows(&theirs.tracker_assignees));
        // An unresolved login fails tracker issues closed, never local work.
        assert!(OwnershipGate::FailClosed.for_issue(&local).allows(&[]));
        assert!(!OwnershipGate::FailClosed.for_issue(&theirs).allows(&theirs.tracker_assignees));
    }

    /// A local `ready` issue on a Linear project dispatches with "Only work on
    /// issues assigned to me" on, without resolving a login; an unassigned
    /// Linear issue beside it is refused.
    #[test]
    fn dispatch_lets_a_local_issue_through_with_assigned_only_on() {
        let cfg = IssueTrackerConfig {
            backend: IssueTrackerBackend::Linear,
            linear: Some(shelbi_core::LinearConnection::for_team("ENG")),
            agent_rules: AgentRules::default(),
            ..Default::default()
        };
        assert!(cfg.agent_rules.assigned_only);
        // A store that knows no login: the tracker gate fails closed.
        let store = crate::FileSystemStore::local_half("p");
        let local = issue_at("scratch", crate::IssueHome::Local, &[]);
        assert_eq!(ensure_owned_for_dispatch("p", &cfg, &store, &local, false), Ok(Claim::NotNeeded));
        let tracked = issue_at("eng-1", linear_home(), &[]);
        let refused = ensure_owned_for_dispatch("p", &cfg, &store, &tracked, false).unwrap_err();
        assert!(refused.contains("not assigned to anyone"), "{refused}");
    }

    #[test]
    fn an_unassigned_refusal_names_the_rule_only_when_it_is_the_reason() {
        let gate = OwnershipGate::RequireAssignee("octocat".into());
        let mut refusal = gate.check("t", &[]).unwrap_err();
        assert!(!refusal.to_string().contains("agent rule"));
        refusal.assigned_only = Some(RuleSource::Project);
        let text = refusal.to_string();
        assert!(text.contains("\"Only work on issues assigned to me\""), "{text}");
        assert!(text.contains("Settings ▸ Issues to let"), "{text}");
        assert!(text.contains("--take"), "the override still shows: {text}");
        // A board rule's own setting is named as that rule's.
        refusal.assigned_only = Some(RuleSource::BoardRule("Triage".into()));
        let text = refusal.to_string();
        assert!(text.contains("on the board rule `Triage`") && !text.contains("the project's agent rule"), "{text}");
    }
}
