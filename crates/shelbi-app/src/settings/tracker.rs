//! Settings ▸ Issues (`linear-settings-ui`, `settings-issues-page`),
//! toolkit-free: where the project's issues live, and switching or editing
//! that connection. The desktop app's and the TUI's Issues pages draw
//! [`TrackerForm`].
//!
//! ```text
//!  Tracker
//!    ( ) Local board      ( ) GitHub Issues      (•) Linear
//!
//!  Connection
//!    Account          ● Ada Lovelace <ada@…>               [Change key]
//!    Team             [ Engineering              ⇅ ]
//!
//!  Which issues belong on this board?        (a board being connected only)
//!    (•) Everything in ENG
//!    ( ) Assigned to me
//!    ( ) Labelled…    [                        ]
//!
//!  Agent rules
//!    Require review before work starts                              ( ●)
//!    Only issues assigned to me                                     (● )
//!                                                     [Cancel] [Connect]
//! ```
//!
//! The choice is the new-project flow's ([`IssuesChoice`], with Linear's
//! key, team and filter pickers in [`crate::linear_setup::LinearChoice`]),
//! seeded with the project's connection. Unlike the other Settings fields
//! nothing saves until Connect (or Save, for the same board's new filters):
//! a connection is one operation
//! (`shelbi_orchestrator::tracker_connect::apply_tracker_connection`), run
//! where the project lives through a [`TrackerService`]. It preflights the
//! new tracker, writes exactly one tracker block (**one external
//! integration**: GitHub or Linear, never both), and, for Linear, syncs the
//! status catalog. It refuses to switch boards while the current one has
//! issues; the refusal says how to migrate them, and the section offers
//! [`SWITCH_ANYWAY`] (the CLI's `--force`).

use std::sync::Arc;

use shelbi_core::{AgentRules, IssueTrackerBackend, IssueTrackerConfig};

use crate::github_setup::{GithubAnswer, GithubRequest};
use crate::linear_setup::{Filter, LinearAnswer, LinearChoice, LinearRequest, TEAM_REQUIRED};
use crate::new_project::{github_config, IssuesChoice, Tracker};
use crate::source::ProjectLink;
use crate::tracker_connect::starter::{self, Starter, StarterKind};
use crate::tracker_connect::{
    rules_copy, ConnectError, ConnectTracker, Connected, GithubLogin, StatusSync, TrackerChoice,
};

/// The page's description, and its first section's title (the boards).
pub const HELP: &str = "Where this project's issues live.";
pub const TITLE: &str = "Tracker";
/// The other sections' titles: the chosen tracker's fields, the agent rules.
pub const CONNECTION_TITLE: &str = "Connection";
pub const RULES_TITLE: &str = "Agent rules";
/// The header's button: the Connect to Issue Tracker window.
pub const GUIDED_SETUP: &str = "Guided setup…";
/// The GitHub repository field's label.
pub const REPO_LABEL: &str = "Repository";
/// The Linear card's line (the other boards' are the new-project flow's).
pub const LINEAR_BODY: &str = "Issues in a Linear team.";
/// The project's settings didn't read (the error follows it).
pub const UNREADABLE: &str = "Couldn't read the project's settings.";
/// The local board's choice, as Settings names it.
pub const LOCAL_TITLE: &str = "Local board";
/// The buttons.
pub const CONNECT: &str = "Connect";
pub const SAVE: &str = "Save";
pub const USE_LOCAL: &str = "Use local board";
pub const CANCEL: &str = "Cancel";
pub const SWITCH_ANYWAY: &str = "Switch anyway";
/// While a connection runs.
pub const CONNECTING: &str = "Connecting…";

/// A choice's name in Settings (the local board reads as a board here, not
/// as "File system").
pub fn choice_title(tracker: Tracker) -> &'static str {
    match tracker {
        Tracker::FileSystem => LOCAL_TITLE,
        other => other.title(),
    }
}

/// A choice's line in Settings: what the board is.
pub fn choice_body(tracker: Tracker) -> &'static str {
    match tracker {
        Tracker::FileSystem => crate::new_project::FILE_SYSTEM_BODY,
        Tracker::Github => crate::new_project::GITHUB_BODY,
        Tracker::Linear => LINEAR_BODY,
    }
}

/// How a connection's outcome reads: it worked, or it worked but the
/// statuses didn't sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutcomeTone {
    Success,
    Warning,
}

/// The last connection's outcome: one sentence, then what became of the
/// statuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub tone: OutcomeTone,
    pub message: String,
    pub detail: Option<String>,
}

/// The choices in the order Settings lists them: the local board first.
pub const CHOICES: [Tracker; 3] = [Tracker::FileSystem, Tracker::Github, Tracker::Linear];

/// The board `cfg` connects to.
fn tracker_of(cfg: &IssueTrackerConfig) -> Tracker {
    match cfg.backend {
        IssueTrackerBackend::Github => Tracker::Github,
        IssueTrackerBackend::Linear => Tracker::Linear,
        IssueTrackerBackend::FileSystem | IssueTrackerBackend::Jira => Tracker::FileSystem,
    }
}

/// The blocking work the section needs, run where the project lives: this
/// machine (`shelbi_orchestrator::tracker_connect::local_service`) or the
/// far daemon ([`TrackerService::far`]).
#[derive(Clone)]
pub struct TrackerService {
    /// Connect, switch or disconnect.
    pub connect: Arc<dyn Fn(ConnectTracker) -> Result<Connected, ConnectError> + Send + Sync>,
    /// One Linear read for the pickers (or a pasted key's login).
    pub linear: Arc<dyn Fn(LinearRequest) -> LinearAnswer + Send + Sync>,
    /// One GitHub read for Connect to an Issue tracker's pickers (the
    /// account, an owner's repositories, the preflight).
    pub github: Arc<dyn Fn(GithubRequest) -> GithubAnswer + Send + Sync>,
    /// Sync the status catalog from the tracker now (Workflows' Sync now).
    pub sync_statuses: Arc<dyn Fn() -> StatusSync + Send + Sync>,
    /// What a first import of a connection would bring in (Connect to an
    /// Issue tracker's Review your first import).
    pub preview: Arc<dyn Fn(crate::tracker_connect::TrackerChoice) -> Result<crate::tracker_connect::ImportPreview, String> + Send + Sync>,
    /// How many issues the project's local board holds (Review your first
    /// import's move card).
    pub local_issues: Arc<dyn Fn() -> Result<crate::tracker_connect::LocalIssueCount, String> + Send + Sync>,
    /// Move the local board's issues into a connection before switching to
    /// it (`shelbi issue-store migrate --apply`, with comments).
    pub move_issues: Arc<dyn Fn(crate::tracker_connect::TrackerChoice) -> Result<crate::tracker_connect::Moved, crate::tracker_connect::MoveFailed> + Send + Sync>,
    /// The Board rules' saves, counts and pickers' values
    /// ([`super::board_rules`]).
    pub rules: Arc<dyn Fn(super::board_rules::RulesRequest) -> super::board_rules::RulesReply + Send + Sync>,
}

impl std::fmt::Debug for TrackerService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TrackerService")
    }
}

impl TrackerService {
    /// The far daemon's, over `link`.
    pub fn far(link: &ProjectLink) -> Self {
        let (a, b, c, d, e) = (link.clone(), link.clone(), link.clone(), link.clone(), link.clone());
        let (f, g, h) = (link.clone(), link.clone(), link.clone());
        TrackerService {
            connect: Arc::new(move |req| crate::far::connect_tracker(&a, req)),
            linear: Arc::new(move |req| crate::far::linear(&b, req)),
            github: Arc::new(move |req| crate::far::github(&d, req)),
            sync_statuses: Arc::new(move || crate::far::sync_statuses(&c)),
            preview: Arc::new(move |choice| crate::far::import_preview(&e, choice)),
            local_issues: Arc::new(move || crate::far::local_issues(&f)),
            move_issues: Arc::new(move |choice| crate::far::move_issues(&g, choice)),
            rules: Arc::new(move |req| crate::far::board_rules(&h, req)),
        }
    }
}

/// The section's state: the connection as read, the choice as picked, and
/// the connection in flight or its outcome.
#[derive(Debug, Clone)]
pub struct TrackerForm {
    /// The project's `issue_tracker:` as last read; `None` until it is.
    current: Option<IssueTrackerConfig>,
    choice: IssuesChoice,
    /// The user changed the choice since it was seeded: a reload keeps it.
    edited: bool,
    connecting: bool,
    /// Why Connect was refused before it ran (no team, a misspelled repo).
    error: Option<String>,
    /// The last connection's refusal.
    refused: Option<ConnectError>,
    /// The last connection that was written.
    connected: Option<Connected>,
    /// The agent rules as picked (the project's until edited).
    rules: AgentRules,
    /// Whose GitHub account `gh` is, for the assigned-only rule's title.
    github_login: GithubLogin,
}

impl Default for TrackerForm {
    fn default() -> Self {
        TrackerForm {
            current: None,
            choice: IssuesChoice::recommended(None),
            edited: false,
            connecting: false,
            error: None,
            refused: None,
            connected: None,
            rules: AgentRules::default(),
            github_login: GithubLogin::default(),
        }
    }
}

impl TrackerForm {
    /// The project's config was read. The choice follows it unless the user
    /// has changed it (or a connection is running, whose outcome is newer).
    pub fn load(&mut self, cfg: &IssueTrackerConfig) {
        if self.connecting {
            return;
        }
        let changed = self.current.as_ref() != Some(cfg);
        self.current = Some(cfg.clone());
        if changed && !self.edited {
            self.seed();
        } else if changed && self.tracker() == Tracker::Linear {
            // A draft kept over a reload keeps the board rules as written
            // now (they save on their own, from the Board rules card).
            let same_team = cfg.linear.as_ref().filter(|l| {
                cfg.backend == IssueTrackerBackend::Linear
                    && l.team.trim().eq_ignore_ascii_case(self.choice.linear().connection().team.trim())
            });
            if let Some(l) = same_team {
                self.choice.linear_mut().keep_board(l);
            }
        }
    }

    /// Forget everything (another project is shown).
    pub fn reset(&mut self) {
        *self = TrackerForm::default();
    }

    fn seed(&mut self) {
        let Some(cfg) = &self.current else { return };
        self.choice = match TrackerChoice::from_config(cfg) {
            TrackerChoice::FileSystem => {
                let mut c = IssuesChoice::recommended(None);
                c.select(Tracker::FileSystem);
                c
            }
            TrackerChoice::Github { repo, .. } => IssuesChoice::recommended(Some(&repo)),
            TrackerChoice::Linear(conn) => IssuesChoice::linear_with(conn),
        };
        self.rules = cfg.agent_rules;
        self.edited = false;
        self.error = None;
    }

    /// Whether the connection has been read.
    pub fn loaded(&self) -> bool {
        self.current.is_some()
    }

    /// The connection as read.
    pub fn current(&self) -> Option<&IssueTrackerConfig> {
        self.current.as_ref()
    }

    /// The board the project uses now.
    pub fn current_tracker(&self) -> Option<Tracker> {
        self.current.as_ref().map(tracker_of)
    }

    /// The board picked.
    pub fn tracker(&self) -> Tracker {
        self.choice.tracker()
    }

    pub fn issues(&self) -> &IssuesChoice {
        &self.choice
    }

    pub fn linear(&self) -> &LinearChoice {
        self.choice.linear()
    }

    /// Whether the section takes edits: the connection was read and none is
    /// running.
    pub fn editable(&self) -> bool {
        self.loaded() && !self.connecting
    }

    fn edit(&mut self) {
        self.edited = true;
        self.error = None;
        self.refused = None;
        self.connected = None;
    }

    /// Pick a board.
    pub fn select(&mut self, tracker: Tracker) {
        if self.editable() && tracker != self.tracker() {
            self.choice.select(tracker);
            self.edit();
        }
    }

    /// The next (or previous) board, in [`CHOICES`] order, wrapping.
    pub fn step(&mut self, forward: bool) {
        let n = CHOICES.len();
        let at = CHOICES.iter().position(|t| *t == self.tracker()).unwrap_or(0);
        self.select(CHOICES[if forward { (at + 1) % n } else { (at + n - 1) % n }]);
    }

    /// The GitHub repo field's text.
    pub fn set_repo(&mut self, text: &str) {
        if self.editable() && text != self.choice.repo() {
            self.choice.set_repo(text);
            self.edit();
        }
    }

    /// Pick the Linear team (a team row's value).
    pub fn select_team(&mut self, team: &str) {
        if self.editable() && team.trim() != self.linear().team() {
            self.choice.linear_mut().select_team(team);
            self.edit();
        }
    }

    /// Pick a Linear filter (a row's value; `None` or blank: none).
    pub fn select_filter(&mut self, filter: Filter, value: Option<&str>) {
        if self.editable() {
            let before = self.linear().filter(filter).map(str::to_string);
            self.choice.linear_mut().select_filter(filter, value);
            if self.linear().filter(filter).map(str::to_string) != before {
                self.edit();
            }
        }
    }

    /// An arrow key on the team picker.
    pub fn step_team(&mut self, forward: bool) {
        if self.editable() {
            let before = self.linear().connection();
            self.choice.linear_mut().step_team(forward);
            if self.linear().connection() != before {
                self.edit();
            }
        }
    }

    /// An arrow key on a filter's picker.
    pub fn step_filter(&mut self, filter: Filter, forward: bool) {
        if self.editable() {
            let before = self.linear().connection();
            self.choice.linear_mut().step_filter(filter, forward);
            if self.linear().connection() != before {
                self.edit();
            }
        }
    }

    /// The Linear key field's text.
    pub fn set_key_input(&mut self, text: &str) {
        self.choice.linear_mut().set_key_input(text);
    }

    /// Verify: check the pasted key with Linear and store it (the host runs
    /// the login from [`Self::linear_due`]). False when nothing was sent.
    pub fn submit_key(&mut self) -> bool {
        self.choice.linear_mut().submit_key()
    }

    /// "Change key…" / its Cancel.
    pub fn change_key(&mut self) {
        self.choice.linear_mut().change_key();
    }

    pub fn cancel_change_key(&mut self) {
        self.choice.linear_mut().cancel_change_key();
    }

    /// Ask Linear again for the lists whose read failed.
    pub fn retry_linear(&mut self) {
        self.choice.linear_mut().retry();
    }

    /// The Linear read due now (Linear picked), marked running: the host
    /// runs it off the UI thread with its [`TrackerService::linear`] and
    /// answers with [`Self::linear_answer`]. Call until `None`.
    pub fn linear_due(&mut self) -> Option<LinearRequest> {
        self.choice.linear_due()
    }

    pub fn linear_answer(&mut self, answer: LinearAnswer) {
        self.choice.linear_answer(answer);
    }

    // ---- the starter board rule --------------------------------------------

    /// Whether the board rule the connection starts with is offered: for an
    /// external tracker the project isn't on yet. Once connected its Board
    /// rules card takes over.
    pub fn shows_starter(&self) -> bool {
        self.loaded() && self.tracker() != Tracker::FileSystem && Some(self.tracker()) != self.current_tracker()
    }

    /// The board rule the connection starts with.
    pub fn starter(&self) -> &Starter {
        self.choice.starter()
    }

    /// An option's words, naming the repository or team picked.
    pub fn starter_title(&self, kind: StarterKind) -> String {
        let source = match self.tracker() {
            Tracker::Github => self.choice.repo(),
            Tracker::Linear => self.linear().team(),
            Tracker::FileSystem => "",
        };
        self.starter().title(kind, source)
    }

    /// Pick a starter option.
    pub fn select_starter(&mut self, kind: StarterKind) {
        if self.editable() && self.shows_starter() && kind != self.starter().kind() {
            self.choice.starter_mut().select(kind);
            self.edit();
        }
    }

    /// The next (or previous) starter option, wrapping.
    pub fn step_starter(&mut self, forward: bool) {
        let mut next = self.starter().clone();
        next.step(forward);
        self.select_starter(next.kind());
    }

    /// The starter label field's text.
    pub fn set_starter_label(&mut self, label: &str) {
        if self.editable() && self.shows_starter() && label != self.starter().label() {
            self.choice.starter_mut().set_label(label);
            self.edit();
        }
    }

    // ---- agent rules ------------------------------------------------------

    /// Whether the agent rules apply to the board picked: an external
    /// tracker's issues only (the local board has no tracker to obey).
    pub fn shows_rules(&self) -> bool {
        self.tracker() != Tracker::FileSystem
    }

    /// The agent rules as picked.
    pub fn rules(&self) -> AgentRules {
        self.rules
    }

    /// Change the agent rules (a toggle). They save with the connection:
    /// Save on the same board, Connect on a new one.
    pub fn set_rules(&mut self, rules: AgentRules) {
        if self.editable() && self.shows_rules() && rules != self.rules {
            self.rules = rules;
            self.edit();
        }
    }

    /// Flip "Require review before work starts".
    pub fn toggle_require_review(&mut self) {
        let rules = self.rules;
        self.set_rules(AgentRules { require_review: !rules.require_review, ..rules });
    }

    /// Flip "Only issues assigned to me".
    pub fn toggle_assigned_only(&mut self) {
        let rules = self.rules;
        self.set_rules(AgentRules { assigned_only: !rules.assigned_only, ..rules });
    }

    /// The GitHub account read due now (GitHub picked, not asked yet),
    /// marked asked: the host runs it with [`TrackerService::github`] and
    /// answers [`Self::github_answer`].
    pub fn github_due(&mut self) -> Option<GithubRequest> {
        (self.tracker() == Tracker::Github && self.github_login.take_due()).then_some(GithubRequest::Account)
    }

    /// The answer to [`Self::github_due`]'s read.
    pub fn github_answer(&mut self, answer: GithubAnswer) {
        self.github_login.answer_account(answer);
    }

    /// The connected account the assigned-only rule names: GitHub's `gh`
    /// login, or the Linear key's owner.
    pub fn account(&self) -> Option<&str> {
        match self.tracker() {
            Tracker::Github => self.github_login.login(),
            Tracker::Linear => self.linear().account(),
            Tracker::FileSystem => None,
        }
    }

    /// "Agents start only issues assigned to <account>." (a GitHub login
    /// as `@octocat`).
    pub fn assigned_help(&self) -> String {
        match self.tracker() {
            Tracker::Github => rules_copy::assigned_help(self.account().map(rules_copy::github_account).as_deref()),
            _ => rules_copy::assigned_help(self.account()),
        }
    }

    /// The request Connect / Save sends for `choice`: with the rules when
    /// they apply.
    fn request(&self, choice: TrackerChoice, force: bool) -> ConnectTracker {
        let req = ConnectTracker::new(choice, force).editing(self.current.as_ref());
        if self.shows_rules() {
            req.with_rules(self.rules)
        } else {
            req
        }
    }

    /// The connection as picked, a new one with its starter board rule;
    /// `None` while it can't be one (a Linear choice with no team, an empty
    /// repo).
    pub fn wanted(&self) -> Option<TrackerChoice> {
        match self.tracker() {
            Tracker::FileSystem => Some(TrackerChoice::FileSystem),
            Tracker::Github => {
                let repo = self.choice.repo().trim();
                (!repo.is_empty()).then(|| match self.shows_starter() {
                    true => self.starter().github(repo),
                    false => TrackerChoice::github(repo),
                })
            }
            Tracker::Linear => {
                let conn = self.linear().connection();
                conn.team_ref().is_some().then(|| match self.shows_starter() {
                    true => self.starter().linear(&conn),
                    false => TrackerChoice::Linear(conn),
                })
            }
        }
    }

    /// The choice differs from the project's connection.
    pub fn dirty(&self) -> bool {
        let Some(current) = &self.current else { return false };
        Some(self.tracker()) != self.current_tracker()
            || self.wanted() != Some(TrackerChoice::from_config(current))
            || (self.shows_rules() && self.rules != current.agent_rules)
    }

    /// The primary button's label: Connect a new board, Save the same
    /// board's changes, or go back to the local board.
    pub fn primary_label(&self) -> &'static str {
        match self.tracker() {
            _ if Some(self.tracker()) == self.current_tracker() => SAVE,
            Tracker::FileSystem => USE_LOCAL,
            _ => CONNECT,
        }
    }

    /// The primary button can be pressed.
    pub fn primary_enabled(&self) -> bool {
        if !self.editable() || self.linear_busy() {
            return false;
        }
        if self.tracker() == Tracker::Linear && self.linear().needs_key() {
            // Verify the key first (the key field's own button).
            return false;
        }
        self.dirty()
    }

    /// Cancel can be pressed: there's a change to throw away.
    pub fn cancel_enabled(&self) -> bool {
        self.editable() && (self.dirty() || self.edited || self.refused.is_some())
    }

    fn linear_busy(&self) -> bool {
        self.tracker() == Tracker::Linear && self.linear().busy()
    }

    /// Connect (or Save): the request the host runs with its
    /// [`TrackerService::connect`], answering [`Self::connected`]. `None`
    /// when there's nothing to send, or the choice was refused up front
    /// ([`Self::error`] says why). `force` switches even though the
    /// current board has issues ([`SWITCH_ANYWAY`]).
    pub fn submit(&mut self, force: bool) -> Option<ConnectTracker> {
        if !self.editable() || self.linear_busy() || !self.dirty() {
            return None;
        }
        if self.tracker() == Tracker::Linear && self.linear().needs_key() {
            return None;
        }
        let refused = match self.tracker() {
            Tracker::Github => github_config(self.choice.repo()).err(),
            Tracker::Linear if self.wanted().is_none() => Some(TEAM_REQUIRED.into()),
            _ => None,
        };
        let refused =
            refused.or_else(|| (self.shows_starter() && !self.starter().ready()).then(|| starter::LABEL_REQUIRED.into()));
        if refused.is_some() {
            self.error = refused;
            return None;
        }
        let choice = self.wanted()?;
        self.error = None;
        self.refused = None;
        self.connected = None;
        self.connecting = true;
        Some(self.request(choice, force))
    }

    /// The connection's outcome. Written: the section shows the new
    /// connection (the host reads the project again, and the Workflows page
    /// picks up a synced catalog). Refused: the choice stays, with why.
    pub fn connected(&mut self, result: Result<Connected, ConnectError>) {
        if !std::mem::take(&mut self.connecting) {
            return;
        }
        match result {
            Ok(done) => {
                if let (Some(current), Some(wanted)) = (&self.current, self.wanted()) {
                    let now = self.request(wanted, false).config(current);
                    // The starter is the board's own rule now.
                    *self.choice.starter_mut() = Starter::default();
                    if let Some(conn) = &now.linear {
                        self.choice.linear_mut().written(conn);
                    }
                    self.current = Some(now);
                }
                self.edited = false;
                self.connected = Some(done);
            }
            Err(e) => self.refused = Some(e),
        }
    }

    /// Cancel: back to the project's connection.
    pub fn cancel(&mut self) {
        if self.editable() {
            self.seed();
            self.refused = None;
        }
    }

    /// A connection is running.
    pub fn connecting(&self) -> bool {
        self.connecting
    }

    /// Why the choice can't be connected, or why the last connection was
    /// refused, as a sentence.
    pub fn error(&self) -> Option<String> {
        if let Some(e) = &self.error {
            return Some(e.clone());
        }
        if let Some(e) = &self.refused {
            return Some(crate::view::title_case(e.message()));
        }
        match self.tracker() {
            Tracker::Linear => self.linear().error().map(str::to_string),
            _ => None,
        }
    }

    /// Why the choice can't be connected, refused before it ran: a
    /// malformed repo, no team. It belongs to the field it names.
    pub fn field_error(&self) -> Option<&str> {
        self.error.as_deref().filter(|e| *e != starter::LABEL_REQUIRED)
    }

    /// The starter rule's label is missing: it belongs to the label field.
    pub fn starter_error(&self) -> Option<&str> {
        self.error.as_deref().filter(|e| *e == starter::LABEL_REQUIRED)
    }

    /// Why the last connection was refused (or the Linear choice didn't
    /// pass), as a sentence.
    pub fn refusal(&self) -> Option<String> {
        if let Some(e) = &self.refused {
            return Some(crate::view::title_case(e.message()));
        }
        match self.tracker() {
            Tracker::Linear => self.linear().error().map(str::to_string),
            _ => None,
        }
    }

    /// The last refusal can be overridden: the current board has issues
    /// (or couldn't be counted), and [`SWITCH_ANYWAY`] leaves them behind.
    pub fn offers_force(&self) -> bool {
        matches!(self.refused, Some(ConnectError::NotEmpty { .. } | ConnectError::Unverified { .. }))
    }

    /// The connection just written, until the next edit: "Connected to
    /// {summary}." and the statuses synced, or a warning that they didn't.
    pub fn outcome(&self) -> Option<Outcome> {
        let done = self.connected.as_ref()?;
        let sentence = |s: &str| format!("{}.", s.trim().trim_end_matches('.'));
        let connected = format!("Connected to {}", done.summary.trim());
        Some(match &done.statuses {
            StatusSync::NotNeeded => Outcome { tone: OutcomeTone::Success, message: sentence(&connected), detail: None },
            StatusSync::Synced(what) => Outcome {
                tone: OutcomeTone::Success,
                message: sentence(&connected),
                detail: Some(sentence(&format!("Statuses synced: {what}"))),
            },
            StatusSync::Failed(why) => Outcome {
                tone: OutcomeTone::Warning,
                message: "Connected, but the statuses didn't sync.".into(),
                detail: Some(sentence(why)),
            },
        })
    }

    /// The line under the buttons (the TUI's): the connection running, or
    /// the one just written ([`Self::outcome`] as one line).
    pub fn status_line(&self) -> Option<String> {
        if self.connecting {
            return Some(CONNECTING.into());
        }
        let o = self.outcome()?;
        Some(match o.detail {
            Some(detail) => format!("{} {detail}", o.message),
            None => o.message,
        })
    }

    /// The last connection written, until the next edit.
    pub fn last_connected(&self) -> Option<&Connected> {
        self.connected.as_ref()
    }

    /// The sentence saying what the Linear choice shows and creates.
    pub fn scope_line(&self) -> Option<String> {
        (self.tracker() == Tracker::Linear).then(|| self.linear().scope_line()).flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linear_setup::{LinearFailure, PickOption, KEY_EMPTY};
    use shelbi_core::{GithubConnection, LinearConnection};

    fn opt(id: &str, value: &str, label: &str) -> PickOption {
        PickOption { id: id.into(), value: value.into(), label: label.into(), detail: None }
    }

    fn github(repo: &str) -> IssueTrackerConfig {
        IssueTrackerConfig {
            backend: IssueTrackerBackend::Github,
            github: Some(GithubConnection::for_repo(repo)),
            ..IssueTrackerConfig::default()
        }
    }

    fn linear_cfg(conn: LinearConnection) -> IssueTrackerConfig {
        IssueTrackerConfig { backend: IssueTrackerBackend::Linear, linear: Some(conn), ..IssueTrackerConfig::default() }
    }

    fn connected(backend: IssueTrackerBackend) -> Connected {
        Connected {
            backend,
            previous: IssueTrackerBackend::Github,
            file: "app.yaml".into(),
            summary: "Linear: ENG (Engineering)".into(),
            statuses: StatusSync::Synced("6 statuses from the Linear team".into()),
        }
    }

    /// Run the form's Linear reads with canned answers: one team, its lists.
    fn answer_reads(form: &mut TrackerForm) -> Vec<LinearRequest> {
        let mut asked = Vec::new();
        while let Some(req) = form.linear_due() {
            asked.push(req.clone());
            let answer = match req {
                LinearRequest::Teams => LinearAnswer::Teams(Ok(vec![opt("team-eng", "ENG", "ENG")])),
                LinearRequest::Viewer => LinearAnswer::Viewer(Ok("Ada <ada@example.com>".into())),
                LinearRequest::TeamLists { team_id } => LinearAnswer::TeamLists {
                    team_id,
                    projects: Ok(vec![opt("p1", "Shelbi", "Shelbi")]),
                    labels: Ok(vec![opt("l1", "shelbi", "shelbi")]),
                    users: Ok(vec![]),
                },
                LinearRequest::Login(_) => LinearAnswer::Login(Ok("Ada <ada@example.com>".into())),
                LinearRequest::Preflight(connection) => LinearAnswer::Preflight { connection, result: Ok("ENG".into()) },
                LinearRequest::Workspace => LinearAnswer::Workspace(Ok("Example".into())),
            };
            form.linear_answer(answer);
        }
        asked
    }

    #[test]
    fn an_edited_linear_draft_keeps_board_rules_saved_meanwhile() {
        use shelbi_core::matching::{BoardRule, Condition};
        let cfg = |rules: Vec<BoardRule>| IssueTrackerConfig {
            backend: IssueTrackerBackend::Linear,
            linear: Some(shelbi_core::LinearConnection { rules, ..shelbi_core::LinearConnection::for_team("ENG") }),
            ..IssueTrackerConfig::default()
        };
        let mut form = TrackerForm::default();
        form.load(&cfg(Vec::new()));
        answer_reads(&mut form);
        form.toggle_require_review();
        assert!(form.dirty());
        // The Board rules card saved a rule while the agent-rule edit waits.
        let rules = vec![BoardRule::include("Mine", Condition::default())];
        form.load(&cfg(rules.clone()));
        assert!(form.dirty(), "the draft survives");
        answer_reads(&mut form);
        let req = form.submit(false).unwrap();
        let TrackerChoice::Linear(conn) = req.choice else { panic!("{req:?}") };
        assert_eq!(conn.rules, rules, "saving the draft keeps the new rules");
    }

    #[test]
    fn it_seeds_from_the_project_and_saves_nothing_until_connect() {
        let mut form = TrackerForm::default();
        assert!(!form.editable() && form.submit(false).is_none());
        form.load(&github("acme/app"));
        assert_eq!((form.tracker(), form.issues().repo()), (Tracker::Github, "acme/app"));
        assert!(!form.dirty() && !form.primary_enabled());
        assert_eq!(form.primary_label(), SAVE);

        form.select(Tracker::FileSystem);
        assert!(form.dirty());
        assert_eq!(form.primary_label(), USE_LOCAL);
        // A reload keeps the user's pick.
        form.load(&github("acme/other"));
        assert_eq!(form.tracker(), Tracker::FileSystem);
        form.cancel();
        assert_eq!((form.tracker(), form.issues().repo()), (Tracker::Github, "acme/other"));

        form.set_repo("not a repo");
        assert!(form.submit(false).is_none());
        assert!(form.error().unwrap().contains("owner/repo"), "{:?}", form.error());
        form.set_repo("acme/new");
        let req = form.submit(false).unwrap();
        assert_eq!(req.choice, TrackerChoice::github("acme/new"));
        assert!(form.connecting() && !form.editable());
        assert_eq!(form.status_line().as_deref(), Some(CONNECTING));
    }

    #[test]
    fn linear_needs_a_working_key_and_a_team_and_shows_its_scope() {
        let mut form = TrackerForm::default();
        form.load(&IssueTrackerConfig::default());
        assert_eq!(form.tracker(), Tracker::FileSystem);
        assert_eq!(form.linear_due(), None, "nothing to read for the local board");
        form.select(Tracker::Linear);
        assert_eq!(form.primary_label(), CONNECT);

        // No key: the key field shows and Connect waits for Verify.
        assert_eq!(form.linear_due(), Some(LinearRequest::Teams));
        form.linear_answer(LinearAnswer::Teams(Err(LinearFailure::MissingKey("no key".into()))));
        assert!(form.linear().needs_key() && !form.primary_enabled());
        assert!(!form.submit_key());
        assert_eq!(form.error().as_deref(), Some(KEY_EMPTY));
        form.set_key_input("lin_api_x");
        assert!(form.submit_key());
        let asked = answer_reads(&mut form);
        assert!(matches!(asked[0], LinearRequest::Login(_)));
        assert_eq!(asked[1], LinearRequest::Teams, "the teams load with the stored key");
        assert_eq!(form.linear().account(), Some("Ada <ada@example.com>"));

        assert!(form.submit(false).is_none());
        assert_eq!(form.error().as_deref(), Some(TEAM_REQUIRED));
        assert_eq!((form.field_error(), form.refusal()), (Some(TEAM_REQUIRED), None), "the team's own error");
        form.select_team("ENG");
        answer_reads(&mut form);
        form.select_filter(Filter::Project, Some("Shelbi"));
        form.select_filter(Filter::Label, Some("shelbi"));
        form.select_filter(Filter::Assignee, Some("me"));
        assert_eq!(
            form.scope_line().as_deref(),
            Some("Shelbi shows and creates issues in ENG, project Shelbi, labeled shelbi, assigned to you.")
        );
        let req = form.submit(false).unwrap();
        let TrackerChoice::Linear(conn) = &req.choice else { panic!("{req:?}") };
        assert_eq!((conn.team.as_str(), conn.has_legacy_filters()), ("ENG", false));
        assert_eq!(conn.rules[0].name, "Labelled shelbi, assigned to me in Shelbi", "one board rule, not filters");

        form.connected(Ok(connected(IssueTrackerBackend::Linear)));
        assert!(!form.dirty(), "the section shows the new connection");
        assert_eq!(form.primary_label(), SAVE);
        assert_eq!(
            form.status_line().as_deref(),
            Some("Connected to Linear: ENG (Engineering). Statuses synced: 6 statuses from the Linear team.")
        );
        let outcome = form.outcome().unwrap();
        assert_eq!(outcome.tone, OutcomeTone::Success);
        assert_eq!(outcome.message, "Connected to Linear: ENG (Engineering).");
    }

    #[test]
    fn a_new_connection_offers_a_starter_rule_and_a_connected_one_doesnt() {
        let mut form = TrackerForm::default();
        assert!(!form.shows_starter());
        form.load(&github("acme/app"));
        assert!(!form.shows_starter(), "its Board rules card has the rules");
        form.select(Tracker::Linear);
        answer_reads(&mut form);
        assert!(form.shows_starter());
        assert_eq!(form.starter_title(StarterKind::Everything), "Everything");
        form.select_team("ENG");
        answer_reads(&mut form);
        assert_eq!(form.starter_title(StarterKind::Everything), "Everything in ENG");
        form.step_starter(false);
        assert_eq!(form.starter().kind(), StarterKind::Labelled);
        assert!(form.submit(false).is_none());
        assert_eq!((form.starter_error(), form.field_error()), (Some(starter::LABEL_REQUIRED), None));
        form.set_starter_label("shelbi");
        let req = form.submit(false).unwrap();
        let TrackerChoice::Linear(conn) = &req.choice else { panic!("{req:?}") };
        assert_eq!(conn.rules[0].name, "Labelled shelbi");
        form.connected(Ok(connected(IssueTrackerBackend::Linear)));
        assert!(!form.shows_starter() && !form.dirty(), "written: nothing left to save");
        assert_eq!(form.current().unwrap().linear.as_ref().unwrap().rules.len(), 1);

        // GitHub from the local board, and back: no rule leaks.
        let mut form = TrackerForm::default();
        form.load(&IssueTrackerConfig::default());
        form.select(Tracker::Github);
        form.set_repo("acme/app");
        form.select_starter(StarterKind::Mine);
        let Some(TrackerChoice::Github { rules, .. }) = form.wanted() else { panic!() };
        assert_eq!(rules[0].name, "Assigned to me");
        form.select(Tracker::FileSystem);
        assert!(!form.shows_starter());
        assert_eq!(form.wanted(), Some(TrackerChoice::FileSystem));
    }

    #[test]
    fn a_refused_switch_says_how_to_migrate_and_offers_to_force_it() {
        let mut form = TrackerForm::default();
        form.load(&github("acme/app"));
        form.select(Tracker::Linear);
        answer_reads(&mut form);
        form.select_team("ENG");
        let req = form.submit(false).unwrap();
        assert!(!req.force);
        form.connected(Err(ConnectError::NotEmpty {
            from: IssueTrackerBackend::Github,
            to: IssueTrackerBackend::Linear,
            issues: 3,
            message: "project `app` has 3 issues on GitHub (acme/app); run `shelbi issue-store migrate --to linear`"
                .into(),
        }));
        assert!(form.error().unwrap().starts_with("Project `app` has 3 issues"));
        assert_eq!(form.refusal(), form.error(), "a refusal, not a field's error");
        assert_eq!(form.field_error(), None);
        assert!(form.offers_force());
        assert_eq!(form.tracker(), Tracker::Linear, "the pick stays");
        let forced = form.submit(true).unwrap();
        assert!(forced.force);
        form.connected(Err(ConnectError::Preflight("no team ENG".into())));
        assert!(!form.offers_force(), "a failed preflight can't be forced");
        form.cancel();
        assert_eq!((form.tracker(), form.error()), (Tracker::Github, None));
    }

    #[test]
    fn a_linear_project_seeds_its_filters_and_a_filter_change_is_a_save() {
        let mut form = TrackerForm::default();
        let conn = LinearConnection { label: Some("shelbi".into()), ..LinearConnection::for_team("ENG") };
        form.load(&linear_cfg(conn));
        answer_reads(&mut form);
        assert_eq!(form.linear().filter(Filter::Label), Some("shelbi"));
        assert!(!form.dirty());
        form.select_filter(Filter::Label, None);
        assert!(form.dirty() && form.primary_enabled());
        assert_eq!(form.primary_label(), SAVE);
        form.select_filter(Filter::Label, Some("shelbi"));
        assert!(!form.dirty(), "back as it was");
    }

    #[test]
    fn a_draft_kept_over_a_rules_edit_drops_the_older_filters_it_replaced() {
        let mut form = TrackerForm::default();
        let conn = LinearConnection { label: Some("shelbi".into()), ..LinearConnection::for_team("ENG") };
        form.load(&linear_cfg(conn.clone()));
        answer_reads(&mut form);
        form.toggle_require_review();
        let saved = conn.with_legacy_as_rules().unwrap();
        form.load(&linear_cfg(saved.clone()));
        assert!(form.dirty() && form.rules().require_review, "the draft stays");
        assert_eq!(form.submit(false).unwrap().choice, TrackerChoice::Linear(saved));
    }

    #[test]
    fn the_agent_rules_seed_from_the_project_save_with_it_and_name_the_github_account() {
        let mut form = TrackerForm::default();
        let mut cfg = github("acme/app");
        cfg.agent_rules = AgentRules { require_review: true, assigned_only: true };
        form.load(&cfg);
        assert!(form.shows_rules());
        assert_eq!(form.rules(), cfg.agent_rules);
        assert!(!form.dirty());

        // The account: one read through the GitHub service.
        assert_eq!(form.assigned_help(), "Agents start only issues assigned to you.");
        assert_eq!(form.github_due(), Some(GithubRequest::Account));
        assert_eq!(form.github_due(), None, "asked once");
        form.github_answer(crate::github_setup::fixture::answer(GithubRequest::Account));
        assert_eq!(form.assigned_help(), "Agents start only issues assigned to @octocat.");

        // A toggle is a change on the same board: Save sends it.
        form.toggle_assigned_only();
        assert!(form.dirty() && form.primary_enabled());
        assert_eq!(form.primary_label(), SAVE);
        let req = form.submit(false).expect("a save");
        let want = AgentRules { require_review: true, assigned_only: false };
        assert_eq!(req.rules, Some(want));
        form.connected(Ok(connected(IssueTrackerBackend::Github)));
        assert_eq!(form.current().unwrap().agent_rules, want, "the form holds what it wrote");
        assert!(!form.dirty());

        // Cancel puts an unsaved toggle back; the local board has none.
        form.toggle_require_review();
        form.cancel();
        assert_eq!(form.rules(), want);
        form.select(Tracker::FileSystem);
        assert!(!form.shows_rules());
        let rules = form.rules();
        form.toggle_require_review();
        assert_eq!(form.rules(), rules, "no rules on the local board");
    }
}
