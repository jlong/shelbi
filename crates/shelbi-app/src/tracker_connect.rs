//! Connecting an existing project to a tracker, or switching it: the
//! request every front end makes and its answer. The operation itself is
//! `shelbi_orchestrator::tracker_connect::apply_tracker_connection`; the CLI
//! (`shelbi tracker linear connect`, `shelbi tracker disconnect`) calls it
//! in process, and Settings sends a [`crate::far::Request::ConnectTracker`]
//! to the project's daemon (this machine's or the far one), which runs it
//! where the project lives.
//!
//! **One external integration per project**: a connection replaces the
//! project's whole `issue_tracker:` block, so it ends up with GitHub, Linear,
//! or neither (the local file system), never two.

pub mod flow;
pub mod starter;

use serde::{Deserialize, Serialize};
use shelbi_core::matching::BoardRule;
use shelbi_core::{AgentRules, GithubConnection, IssueTrackerBackend, IssueTrackerConfig, LinearConnection};

/// The agent rules' copy (04-agent-rules), shared by the connection flow and
/// Settings ▸ Issues.
pub mod rules_copy {
    /// "Require review before work starts"
    /// ([`shelbi_core::AgentRules::require_review`]).
    pub const REVIEW_TITLE: &str = "Require review before work starts";
    pub const REVIEW_HELP: &str = "Agents wait until someone moves an issue out of the backlog, even in Zen mode.";
    /// "Only issues assigned to me"
    /// ([`shelbi_core::AgentRules::assigned_only`]); [`assigned_help`] names
    /// the account.
    pub const ASSIGNED_TITLE: &str = "Only issues assigned to me";
    /// [`assigned_help`] while the account isn't known.
    pub const ASSIGNED_HELP: &str = "Agents start only issues assigned to you.";

    /// "Agents start only issues assigned to @ada.", or to "you" while the
    /// account isn't known.
    pub fn assigned_help(account: Option<&str>) -> String {
        match account.map(str::trim).filter(|a| !a.is_empty()) {
            Some(account) => format!("Agents start only issues assigned to {account}."),
            None => ASSIGNED_HELP.to_string(),
        }
    }

    /// How the assigned-only rule names a GitHub login: `@octocat`.
    pub fn github_account(login: &str) -> String {
        format!("@{}", login.trim())
    }
}

/// What a first import would bring in (06-review-import): one read of the
/// chosen connection on the project's machine, before anything is written.
/// GitHub's counts are the repository's issues (pull requests aside); Linear's
/// are the team's, narrowed by the chosen project.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportPreview {
    /// Open issues: what the board will show.
    pub open: usize,
    /// Open issues assigned to the connected account.
    pub mine: usize,
    /// Open issues assigned to no one.
    pub unassigned: usize,
    /// Closed issues, which the import leaves out.
    pub closed: usize,
    /// `closed` stopped counting at a cap: there are at least that many.
    #[serde(default)]
    pub closed_capped: bool,
    /// The first few open issues (newest first).
    #[serde(default)]
    pub first: Vec<PreviewIssue>,
}

/// One issue in the preview: `#128` or `ENG-12`, and its title.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewIssue {
    pub key: String,
    pub title: String,
}

/// How many issues the preview lists.
pub const PREVIEW_ISSUES: usize = 3;

impl ImportPreview {
    /// Open issues assigned to someone else.
    pub fn others(&self) -> usize {
        self.open.saturating_sub(self.mine + self.unassigned)
    }

    /// Open issues agents may start under `rules`: the user's own, plus the
    /// unassigned ones when `assigned_only` is off (they're claimed on start).
    pub fn eligible(&self, rules: AgentRules) -> usize {
        if rules.assigned_only {
            self.mine
        } else {
            (self.mine + self.unassigned).min(self.open)
        }
    }
}

/// The review and importing steps' counted copy (06-review-import,
/// 07-importing), and the board's toast after an import (08-connected-board).
pub mod import_copy {
    use super::{AgentRules, ImportPreview};

    pub const ISSUES_TO_IMPORT: &str = "Issues to import";
    pub const ALL_OPEN: &str = "All open issues";
    pub const LOADING: &str = "Reading the issues to import…";
    pub const SYNCED_NOW: &str = "Synced just now";
    /// How long the board's import toast stays up (a click dismisses it
    /// sooner).
    pub const TOAST_LIFETIME: std::time::Duration = std::time::Duration::from_secs(6);

    /// `1 issue`, `64 issues`.
    pub fn issues(n: usize) -> String {
        format!("{n} issue{}", if n == 1 { "" } else { "s" })
    }

    /// "64 open issues will be imported" (the summary card's title).
    pub fn will_import(n: usize) -> String {
        match n {
            0 => "No open issues to import".to_string(),
            1 => "1 open issue will be imported".to_string(),
            n => format!("{n} open issues will be imported"),
        }
    }

    /// The summary card's lines under its title: who agents may work for.
    pub fn eligibility(p: &ImportPreview, rules: AgentRules) -> Vec<String> {
        let them = |n: usize| if n == 1 { "stays" } else { "stay" };
        let others = p.others();
        if rules.assigned_only {
            let mut lines = vec![format!("{} assigned to you {} eligible for agents.", p.mine, are(p.mine))];
            let rest = p.open.saturating_sub(p.mine);
            if rest > 0 {
                lines.push(format!(
                    "{rest} other{} {} visible, but agents will not pick {} up.",
                    if rest == 1 { "" } else { "s" },
                    them(rest),
                    if rest == 1 { "it" } else { "them" }
                ));
            }
            lines
        } else {
            let mut lines = vec![format!(
                "{} assigned to you and {} unassigned {} eligible for agents.",
                p.mine,
                p.unassigned,
                are(p.mine + p.unassigned)
            )];
            if others > 0 {
                lines.push(format!(
                    "{others} assigned to others {} visible, but agents will not pick {} up.",
                    them(others),
                    if others == 1 { "it" } else { "them" }
                ));
            }
            lines
        }
    }

    fn are(n: usize) -> &'static str {
        if n == 1 {
            "is"
        } else {
            "are"
        }
    }

    /// "12 closed issues are excluded. Imported tasks will follow your
    /// review and assignment rules."
    pub fn closed_note(p: &ImportPreview) -> String {
        let n = p.closed;
        let count = if p.closed_capped { format!("{n}+ closed issues are") } else if n == 1 {
            "1 closed issue is".to_string()
        } else {
            format!("{n} closed issues are")
        };
        format!("{count} excluded. Imported tasks will follow your review and assignment rules.")
    }

    /// "Import 64 issues" (the review step's primary button).
    pub fn import_button(n: usize) -> String {
        format!("Import {}", issues(n))
    }

    /// "Importing 64 issues…" while the board's first read is on its way.
    pub fn importing(n: Option<usize>) -> String {
        match n {
            Some(n) => format!("Importing {}…", issues(n)),
            None => "Importing your issues…".to_string(),
        }
    }

    /// "Imported 64 issues" once the board has them.
    pub fn imported(n: usize) -> String {
        format!("Imported {}", issues(n))
    }

    /// The board's toast: "64 issues imported".
    pub fn toast_title(n: usize) -> String {
        format!("{} imported", issues(n))
    }

    /// The board's toast's second line: "acme/app · Synced just now".
    pub fn toast_detail(source: &str) -> String {
        format!("{source} · {SYNCED_NOW}")
    }

    /// The Issues header's connection: "Connected · acme/app".
    pub fn connected(source: &str) -> String {
        format!("Connected · {source}")
    }
}

/// What the Issues header names a connection by: the GitHub repository, or
/// the Linear project (else its team). `None` on the local board.
pub fn source_name(cfg: &IssueTrackerConfig) -> Option<String> {
    let name = match cfg.backend {
        IssueTrackerBackend::Github => cfg.github.as_ref().map(|g| g.repo.trim().to_string()),
        IssueTrackerBackend::Linear => cfg.linear.as_ref().map(|l| {
            l.project.clone().filter(|p| !p.trim().is_empty()).unwrap_or_else(|| l.team.clone())
        }),
        IssueTrackerBackend::FileSystem | IssueTrackerBackend::Jira => None,
    }?;
    (!name.trim().is_empty()).then_some(name)
}

/// A connection's first import, watched until the board has it: the flow
/// hands it to the project's board, which reports the first read of the
/// new tracker's board ([`ImportWatch::observe`]); the Importing step and
/// the board's toast follow it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportWatch {
    backend: IssueTrackerBackend,
    source: String,
    landed: Option<usize>,
}

impl ImportWatch {
    pub fn new(backend: IssueTrackerBackend, source: impl Into<String>) -> Self {
        ImportWatch { backend, source: source.into(), landed: None }
    }

    /// A board read landed: on the new tracker, warm and without an error,
    /// it's the import, `open` issues in all. True the first time.
    pub fn observe(&mut self, tracker: IssueTrackerBackend, loading: bool, error: bool, open: usize) -> bool {
        if self.landed.is_some() || tracker != self.backend || loading || error {
            return false;
        }
        self.landed = Some(open);
        true
    }

    /// How many issues the import brought in, once the board has them.
    pub fn landed(&self) -> Option<usize> {
        self.landed
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub fn backend(&self) -> IssueTrackerBackend {
        self.backend
    }
}

/// One issue a move names: its shelbi id and title.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovedIssue {
    pub id: String,
    pub title: String,
}

/// The local board's issues were moved into the connection (Review your
/// first import's move card, run on Importing before the switch): the
/// project's own `shelbi issue-store migrate --apply`, with comments, run
/// where the project lives.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Moved {
    /// The issues this run created on the tracker.
    pub moved: Vec<MovedIssue>,
    /// Issues the tracker already held (an earlier run moved them).
    #[serde(default)]
    pub already: usize,
    /// Comments copied with them.
    #[serde(default)]
    pub comments: usize,
    /// Local issues left on Shelbi's board because their workflow keeps its
    /// issues local (`Plans/tracker-per-workflow.md` D10).
    #[serde(default)]
    pub staying: usize,
}

/// The local board's issues as Connect to an Issue tracker's move card
/// counts them: the ones a move takes (on workflows tracked in the
/// tracker) and the ones that stay on Shelbi's board (on local workflows).
/// Read from a bare count too, as an older far hub answers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "LocalIssueCountWire")]
pub struct LocalIssueCount {
    pub moving: usize,
    pub staying: usize,
}

impl LocalIssueCount {
    /// `n` issues to move, none staying.
    pub fn moving(n: usize) -> Self {
        LocalIssueCount { moving: n, staying: 0 }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum LocalIssueCountWire {
    Bare(usize),
    Split {
        moving: usize,
        #[serde(default)]
        staying: usize,
    },
}

impl From<LocalIssueCountWire> for LocalIssueCount {
    fn from(wire: LocalIssueCountWire) -> Self {
        match wire {
            LocalIssueCountWire::Bare(n) => LocalIssueCount::moving(n),
            LocalIssueCountWire::Split { moving, staying } => LocalIssueCount { moving, staying },
        }
    }
}

impl Moved {
    /// Every local issue now on the tracker: this run's and an earlier one's.
    pub fn total(&self) -> usize {
        self.moved.len() + self.already
    }
}

/// A move that stopped: what made it to the tracker, what didn't, and why.
/// Nothing was switched; moving again picks up where it stopped (the move
/// matches issues by shelbi id).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveFailed {
    /// The issues on the tracker now (this run's, then an earlier run's
    /// count in `already`).
    pub moved: Vec<MovedIssue>,
    #[serde(default)]
    pub already: usize,
    /// The issues still only on the local board.
    pub left: Vec<MovedIssue>,
    /// Why it stopped, one sentence.
    pub reason: String,
}

impl MoveFailed {
    /// A failure before anything was written (the boards couldn't be read).
    pub fn before_start(reason: impl Into<String>) -> Self {
        MoveFailed { reason: reason.into(), ..MoveFailed::default() }
    }
}

/// The move card's copy (06-review-import) and the Importing step's move
/// line and failure (07-importing).
pub mod move_copy {
    use super::{MoveFailed, MovedIssue};

    /// How many issues a failure lists by name before "and N more".
    const NAMED: usize = 3;

    fn issues(n: usize) -> String {
        format!("{n} local issue{}", if n == 1 { "" } else { "s" })
    }

    /// "Move your 3 local issues to Linear", or "your local issues" while
    /// the count isn't known.
    pub fn card_title(count: Option<usize>, tracker: &str) -> String {
        match count {
            Some(n) => format!("Move your {} to {tracker}", issues(n)),
            None => format!("Move your local issues to {tracker}"),
        }
    }

    /// The card's help with the move on: `target` is where they're created
    /// (the Linear team, the GitHub repository).
    pub fn card_on(count: Option<usize>, target: &str) -> String {
        let they = if count == Some(1) { "It's" } else { "They're" };
        let its = if count == Some(1) { "its" } else { "their" };
        format!("{they} created in {target} first, keeping {its} status, so nothing is left behind.")
    }

    /// The sentence the card adds when some local issues are on workflows
    /// that keep their issues on Shelbi's board: "3 issues on local
    /// workflows stay on Shelbi's board."
    pub fn staying(n: usize) -> Option<String> {
        match n {
            0 => None,
            1 => Some("1 issue on a local workflow stays on Shelbi's board.".into()),
            n => Some(format!("{n} issues on local workflows stay on Shelbi's board.")),
        }
    }

    /// The card's help with the move off.
    pub fn card_off(count: Option<usize>) -> String {
        if count == Some(1) {
            "It stays on the local file system and won't be visible to this project.".into()
        } else {
            "They stay on the local file system and won't be visible to this project.".into()
        }
    }

    /// "Moving 3 local issues…" while the move runs.
    pub fn moving(count: Option<usize>) -> String {
        match count {
            Some(n) => format!("Moving {}…", issues(n)),
            None => "Moving your local issues…".into(),
        }
    }

    /// "Moved 3 local issues to Linear" once they're there.
    pub fn moved(n: usize, tracker: &str) -> String {
        match n {
            0 => "No local issues to move".into(),
            n => format!("Moved {} to {tracker}", issues(n)),
        }
    }

    /// `Fix login, Add tests and 2 more`.
    fn names(list: &[MovedIssue]) -> String {
        let named: Vec<&str> = list
            .iter()
            .take(NAMED)
            .map(|i| if i.title.trim().is_empty() { i.id.as_str() } else { i.title.as_str() })
            .collect();
        let rest = list.len().saturating_sub(NAMED);
        if rest > 0 {
            format!("{} and {rest} more", named.join(", "))
        } else {
            named.join(", ")
        }
    }

    /// Why the move stopped, what made it and what didn't, and that Try
    /// again picks up there. Nothing was switched.
    pub fn failed(f: &MoveFailed, tracker: &str) -> String {
        let done = f.moved.len() + f.already;
        let total = done + f.left.len();
        let reason = crate::view::title_case(f.reason.trim().trim_end_matches('.'));
        let mut text = if total == 0 || done == 0 {
            format!("Couldn't move your local issues to {tracker}. {reason}.")
        } else {
            format!("Moved {done} of {total} local issues to {tracker}, then it stopped. {reason}.")
        };
        if !f.moved.is_empty() {
            text.push_str(&format!(" Moved: {}.", names(&f.moved)));
        }
        if !f.left.is_empty() && done > 0 {
            text.push_str(&format!(" Not moved yet: {}.", names(&f.left)));
        }
        text.push_str(" The project wasn't switched. Try again picks up where it stopped.");
        text
    }

    /// The Importing step's refusal when the local board still has issues
    /// the tracker doesn't (they were added after Review): readable, with
    /// the move offered again.
    pub fn still_local(count: Option<usize>, tracker: &str) -> String {
        let (n, are) = match count {
            Some(1) => ("1 local issue".to_string(), "isn't"),
            Some(n) => (issues(n), "aren't"),
            None => ("Some local issues".to_string(), "may not be"),
        };
        format!(
            "{n} {are} on {tracker} yet, so the project wasn't switched. Move them now, or switch \
             anyway and leave them on the local file system, where this project won't see them."
        )
    }
}

/// A canned preview for tests and the offscreen renders: the frame's
/// counts (64 open, 48 yours, 12 closed), keyed for the tracker.
pub mod fixture {
    use super::{ImportPreview, PreviewIssue, TrackerChoice};

    pub const TITLES: [&str; 3] = ["Fix keyboard navigation", "Restore the previous view", "Keep the sidebar width"];

    pub fn preview(choice: &TrackerChoice) -> ImportPreview {
        let key = |n: usize| match choice {
            TrackerChoice::Linear(conn) => {
                let team = conn.team_ref().unwrap_or("ENG").to_ascii_uppercase();
                format!("{team}-{n}")
            }
            _ => format!("#{n}"),
        };
        // Everything, the account's, or one label's.
        let rules = match choice {
            TrackerChoice::Github { rules, .. } => rules.as_slice(),
            TrackerChoice::Linear(conn) => conn.rules.as_slice(),
            TrackerChoice::FileSystem => &[],
        };
        let (open, mine, unassigned) = match rules.first().map(|r| r.name.as_str()) {
            Some(name) if name.starts_with("Labelled") => (12, 9, 1),
            Some(name) if name.starts_with("Assigned") => (48, 48, 0),
            _ => (64, 48, 4),
        };
        ImportPreview {
            open,
            mine,
            unassigned,
            closed: 12,
            closed_capped: false,
            first: TITLES
                .iter()
                .enumerate()
                .map(|(i, t)| PreviewIssue { key: key(128 + i), title: t.to_string() })
                .collect(),
        }
    }

    /// [`preview`] as a service answers it.
    pub fn answer(choice: TrackerChoice) -> Result<ImportPreview, String> {
        Ok(preview(&choice))
    }

    /// A move that finds nothing to move (the fixtures' local board is
    /// empty).
    pub fn moved(_: TrackerChoice) -> Result<super::Moved, super::MoveFailed> {
        Ok(super::Moved::default())
    }
}

/// Who the connected account is on GitHub, for "assigned to me (<account>)"
/// in Settings: the host runs [`crate::github_setup::GithubRequest::Account`]
/// once and answers. (The connection flow reads it through its
/// [`crate::github_setup::GithubChoice`]; Linear's is the key's viewer,
/// [`crate::linear_setup::LinearChoice::account`].)
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum GithubLogin {
    #[default]
    NotAsked,
    Asking,
    Known(String),
    /// `gh` isn't signed in (or couldn't be run): the title goes without.
    Failed(String),
}

impl GithubLogin {
    /// Mark it asked, returning whether the host should ask now.
    pub fn take_due(&mut self) -> bool {
        if *self == GithubLogin::NotAsked {
            *self = GithubLogin::Asking;
            return true;
        }
        false
    }

    pub fn answer(&mut self, result: Result<String, String>) {
        *self = match result {
            Ok(login) if !login.trim().is_empty() => GithubLogin::Known(login.trim().to_string()),
            Ok(_) => GithubLogin::Failed("no GitHub login".into()),
            Err(why) => GithubLogin::Failed(why),
        };
    }

    /// Answer from a [`crate::github_setup::GithubAnswer::Account`] (any
    /// other answer is ignored).
    pub fn answer_account(&mut self, answer: crate::github_setup::GithubAnswer) {
        if let crate::github_setup::GithubAnswer::Account(result) = answer {
            self.answer(result.map(|a| a.login).map_err(|e| format!("{e:?}")));
        }
    }

    pub fn login(&self) -> Option<&str> {
        match self {
            GithubLogin::Known(login) => Some(login),
            _ => None,
        }
    }
}

/// The board to connect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackerChoice {
    /// The local markdown board (disconnects any external tracker).
    FileSystem,
    Github {
        repo: String,
        /// The board rules a new connection starts with
        /// ([`starter::Starter`]). Empty keeps the project's own on the same
        /// repository, and starts another with none.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rules: Vec<BoardRule>,
    },
    Linear(LinearConnection),
}

impl TrackerChoice {
    /// `repo`, with no starter rule.
    pub fn github(repo: impl Into<String>) -> Self {
        TrackerChoice::Github { repo: repo.into(), rules: Vec::new() }
    }

    pub fn backend(&self) -> IssueTrackerBackend {
        match self {
            TrackerChoice::FileSystem => IssueTrackerBackend::FileSystem,
            TrackerChoice::Github { .. } => IssueTrackerBackend::Github,
            TrackerChoice::Linear(_) => IssueTrackerBackend::Linear,
        }
    }

    /// The `issue_tracker:` block this choice writes over `current`: only
    /// this choice's connection block, with `current`'s refresh cadence,
    /// budget and agent rules kept (they aren't a connection).
    pub fn config(&self, current: &IssueTrackerConfig) -> IssueTrackerConfig {
        let mut cfg = IssueTrackerConfig {
            backend: self.backend(),
            refresh_secs: current.refresh_secs,
            budget: current.budget.clone(),
            agent_rules: current.agent_rules,
            ..IssueTrackerConfig::default()
        };
        match self {
            TrackerChoice::FileSystem => {}
            TrackerChoice::Github { repo, rules: starter } => {
                let repo = repo.trim().to_string();
                // Board rules belong to the repo: reconnecting the same one keeps them.
                let kept = || {
                    current
                        .github
                        .as_ref()
                        .filter(|g| g.repo.trim().eq_ignore_ascii_case(&repo))
                        .map(|g| g.rules.clone())
                        .unwrap_or_default()
                };
                let rules = if starter.is_empty() { kept() } else { starter.clone() };
                cfg.github = Some(GithubConnection { repo, rules });
            }
            TrackerChoice::Linear(conn) => cfg.linear = Some(conn.clone()),
        }
        cfg
    }

    /// The choice a config is connected to now.
    pub fn from_config(cfg: &IssueTrackerConfig) -> Self {
        match cfg.backend {
            IssueTrackerBackend::Github => {
                TrackerChoice::github(cfg.github.as_ref().map(|g| g.repo.clone()).unwrap_or_default())
            }
            IssueTrackerBackend::Linear => TrackerChoice::Linear(cfg.linear.clone().unwrap_or_default()),
            IssueTrackerBackend::FileSystem | IssueTrackerBackend::Jira => TrackerChoice::FileSystem,
        }
    }
}

fn same_team(a: &LinearConnection, b: &LinearConnection) -> bool {
    a.team.trim().eq_ignore_ascii_case(b.team.trim())
}

/// Connect (or switch, or disconnect) a project's tracker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectTracker {
    pub choice: TrackerChoice,
    /// Switch even though the current board has issues (they stay where
    /// they are, unseen by the project).
    #[serde(default)]
    pub force: bool,
    /// The agent rules to write with the connection (the flow's agent-rules
    /// step, Settings' toggles). `None` keeps the project's current rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<AgentRules>,
    /// The Linear connection this edits, as the asking side read it. The hub
    /// keeps what it has beyond that ([`crate::far::edit_over`]): the asker may
    /// be an older Shelbi, which never saw it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown: Option<serde_json::Value>,
}

impl ConnectTracker {
    /// Connect to `choice`, keeping the project's agent rules.
    pub fn new(choice: TrackerChoice, force: bool) -> Self {
        ConnectTracker { choice, force, rules: None, shown: None }
    }

    /// Also write `rules`.
    pub fn with_rules(mut self, rules: AgentRules) -> Self {
        self.rules = Some(rules);
        self
    }

    /// Made from `current`, as this side read it ([`Self::shown`]).
    pub fn editing(mut self, current: Option<&IssueTrackerConfig>) -> Self {
        let linear = current.and_then(|c| c.linear.as_ref());
        self.shown = match (&self.choice, linear) {
            (TrackerChoice::Linear(conn), Some(was)) if same_team(was, conn) => serde_json::to_value(was).ok(),
            _ => None,
        };
        self
    }

    /// The `issue_tracker:` block this request writes over `current`: the
    /// choice's ([`TrackerChoice::config`]) with the requested rules, if any.
    pub fn config(&self, current: &IssueTrackerConfig) -> IssueTrackerConfig {
        let mut cfg = self.choice.config(current);
        if let (Some(shown), Some(was), Some(conn)) = (&self.shown, &current.linear, cfg.linear.as_mut()) {
            if same_team(was, conn) {
                *conn = crate::far::edit_over(was, shown, conn.clone());
            }
        }
        if let Some(rules) = self.rules {
            cfg.agent_rules = rules;
        }
        cfg
    }
}

/// What became of the Linear status catalog after a Linear connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusSync {
    /// Not a Linear connection: nothing to sync.
    NotNeeded,
    /// The team's workflow states were synced into the project's catalog
    /// (a line saying what changed).
    Synced(String),
    /// The sync failed (the connection still stands): why.
    Failed(String),
}

/// A connection that was written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connected {
    pub backend: IssueTrackerBackend,
    /// The backend before.
    pub previous: IssueTrackerBackend,
    /// The project YAML written.
    pub file: String,
    /// What the connection resolved to, one line (`Linear: ENG
    /// (Engineering) · label Bug`).
    pub summary: String,
    pub statuses: StatusSync,
}

/// Why a connection wasn't written. Nothing changed in any of these cases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectError {
    /// The current board has issues, and switching would leave them behind.
    /// `message` says how to migrate them, or to force the switch.
    NotEmpty {
        from: IssueTrackerBackend,
        to: IssueTrackerBackend,
        issues: usize,
        message: String,
    },
    /// Whether the current board is empty couldn't be checked.
    Unverified { message: String },
    /// The new connection didn't pass its preflight: the fix.
    Preflight(String),
    /// Anything else (the project doesn't load, the write failed).
    Failed(String),
}

impl ConnectError {
    pub fn message(&self) -> &str {
        match self {
            ConnectError::NotEmpty { message, .. } | ConnectError::Unverified { message } => message,
            ConnectError::Preflight(m) | ConnectError::Failed(m) => m,
        }
    }
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for ConnectError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_writes_only_its_own_block_and_keeps_the_cadence() {
        let current = IssueTrackerConfig {
            backend: IssueTrackerBackend::Github,
            github: Some(GithubConnection::for_repo("acme/app")),
            refresh_secs: Some(90),
            ..IssueTrackerConfig::default()
        };
        let linear = TrackerChoice::Linear(LinearConnection::for_team("ENG")).config(&current);
        assert_eq!(linear.connection_blocks(), vec!["linear"]);
        assert_eq!(linear.refresh_secs, Some(90));
        linear.validate().unwrap();

        let fs = TrackerChoice::FileSystem.config(&IssueTrackerConfig::default());
        assert!(fs.is_default(), "the file system writes no block");
        assert_eq!(TrackerChoice::from_config(&current), TrackerChoice::github("acme/app"));
        assert_eq!(TrackerChoice::from_config(&linear), TrackerChoice::Linear(LinearConnection::for_team("ENG")));
    }

    #[test]
    fn a_reconnect_keeps_the_agent_rules_unless_the_request_sets_them() {
        let rules = AgentRules { require_review: true, assigned_only: false };
        let current = IssueTrackerConfig {
            backend: IssueTrackerBackend::Github,
            github: Some(GithubConnection::for_repo("acme/app")),
            agent_rules: rules,
            ..IssueTrackerConfig::default()
        };
        let linear = TrackerChoice::Linear(LinearConnection::for_team("ENG"));
        assert_eq!(linear.config(&current).agent_rules, rules, "a switch keeps them");
        let req = ConnectTracker::new(linear, false);
        assert_eq!(req.config(&current).agent_rules, rules);
        let req = req.with_rules(AgentRules::default());
        assert_eq!(req.config(&current).agent_rules, AgentRules::default(), "the request's win");
    }

    #[test]
    fn requests_round_trip_as_json() {
        let req = ConnectTracker::new(TrackerChoice::Linear(LinearConnection::for_team("ENG")), true);
        let back: ConnectTracker = serde_json::from_value(serde_json::to_value(&req).unwrap()).unwrap();
        assert_eq!(back, req);
        // The rules ride along, and a request from before they existed reads
        // as "keep the project's".
        let ruled = req.clone().with_rules(AgentRules { require_review: true, assigned_only: false });
        let back: ConnectTracker = serde_json::from_value(serde_json::to_value(&ruled).unwrap()).unwrap();
        assert_eq!(back, ruled);
        let old: ConnectTracker =
            serde_json::from_str(r#"{"choice":"file_system","force":false}"#).unwrap();
        assert_eq!(old.rules, None);
    }

    #[test]
    fn the_assigned_rule_names_the_account_once_known() {
        assert_eq!(rules_copy::assigned_help(None), "Agents start only issues assigned to you.");
        assert_eq!(rules_copy::assigned_help(Some(" ")), "Agents start only issues assigned to you.");
        assert_eq!(rules_copy::assigned_help(Some("ada")), "Agents start only issues assigned to ada.");
        assert_eq!(rules_copy::github_account("octocat"), "@octocat");
        let mut login = GithubLogin::default();
        assert!(login.take_due());
        assert!(!login.take_due(), "asked once");
        login.answer(Ok("octocat\n".into()));
        assert_eq!(login.login(), Some("octocat"));
        login.answer(Err("gh is not signed in".into()));
        assert_eq!(login.login(), None);
        let err = ConnectError::Preflight("no team".into());
        assert_eq!(err.to_string(), "no team");
    }
}
