//! A result issue's review: what the reviewer sees where the diff would be
//! (`Plans/standalone-project-workflows.md` §3).
//!
//! A workflow that says `produces: result` hands off a written result instead
//! of commits. Its review opens straight from the issue's row, with no review
//! workspace and no Review agent: the result card (outcome, who handed it off
//! and when, the round, the text, the links) with Accept, Send Back… and Open
//! Workspace. There is no diff, branch or pull request to show.
//!
//! Every issue of a project with No Git opens the same way (§9): its changes
//! are already in the project's folder, so the card lists the files that
//! changed ([`ChangedFiles`]) and offers Open Folder, under the result when the
//! worker wrote one.
//!
//! Both clients draw [`ResultReview`]: the TUI's `shell/result_review.rs` and
//! the desktop's `views/result_review.rs`. It does no IO; the host resolves
//! the review ([`crate::source::ReviewOpenTarget::Result`]) off its UI thread
//! and carries out the [`ResultEffect`]s.

use chrono::{DateTime, Utc};
use shelbi_core::ResultOutcome;
use shelbi_state::folder_listing::{ChangeKind, MAX_FILES};
use shelbi_state::keymap::{Key, KeyChord, Mods};

use crate::diff::model::FileStatus;
use crate::view::thousands;
pub use crate::source::{FolderReview, ResultOpenInfo, ResultRound};

/// What Accept asks first when the round on show says it failed.
pub const ACCEPT_FAILED_QUESTION: &str = "This result says it failed. Accept it anyway?";

/// The confirm's yes button.
pub const ACCEPT_ANYWAY: &str = "Accept Anyway";

/// The card's text when no result was handed off (a card moved into review by
/// hand).
pub const NO_RESULT: &str = "No result was handed off. Send it back to ask for one.";

/// Under a list of changed files: they were told by comparing the folder at
/// the issue's start and at its handoff, which can't say who changed them.
pub const INCLUDES_YOUR_EDITS: &str = "Includes any edits you made while this was in progress.";

/// In place of the files when none were recorded for the issue.
pub const CHANGES_NOT_RECORDED: &str = "Shelbi has no list of the files this issue changed.";

/// In place of the files when the folder is too big to list.
pub fn too_many_files() -> String {
    format!(
        "This folder has more than {} files, so Shelbi can't list the ones that changed.",
        thousands(MAX_FILES)
    )
}

/// A result review's inputs, read once when it opens.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ResultInfo {
    pub task_id: String,
    pub title: String,
    /// The issue as read from the store (the description popover). `None`
    /// when the store couldn't produce it.
    pub task: Option<Box<shelbi_state::IssueFile>>,
    /// Every saved round, oldest first.
    pub rounds: Vec<ResultRound>,
    /// The issue hands off changes: a missing result isn't one to ask for.
    pub result_optional: bool,
    /// What it changed in a No Git project's folder.
    pub folder: Option<FolderReview>,
}

impl ResultInfo {
    /// The review of `task_id` from the hub's answer.
    pub fn from_open(task_id: &str, open: ResultOpenInfo) -> ResultInfo {
        let title = open
            .task
            .as_ref()
            .map(|t| t.task.title.clone())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| task_id.to_string());
        ResultInfo {
            task_id: task_id.to_string(),
            title,
            task: open.task,
            rounds: open.rounds,
            result_optional: open.result_optional,
            folder: open.folder,
        }
    }

    /// The issue's description (its Markdown body), empty without one.
    pub fn body(&self) -> &str {
        self.task.as_ref().map(|t| t.body.as_str()).unwrap_or("")
    }
}

/// One changed file, as the card lists it: `M  onboarding/checklist.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFile {
    /// How it changed, with the diff's letters and colors.
    pub status: FileStatus,
    /// Its path from the folder, on one line whatever its name holds.
    pub path: String,
}

/// The card's changed files, for an issue of a project with No Git.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangedFiles {
    /// `Changed files · 3`, or `No files changed`.
    pub heading: String,
    /// The folder they're in (`~/Work/handbook`), shown after `Already in`.
    pub folder: String,
    pub files: Vec<ChangedFile>,
    /// `and 312 more`, when there are more than the list names.
    pub more: Option<String>,
    /// The line under the list: that the user's own edits are in it, or why
    /// there is no list.
    pub note: String,
}

impl ChangedFiles {
    fn of(folder: &FolderReview) -> ChangedFiles {
        let (heading, files, more, note) = match &folder.changes {
            None => ("Changed files".to_string(), Vec::new(), None, CHANGES_NOT_RECORDED.to_string()),
            Some(c) if c.gave_up => ("Changed files".to_string(), Vec::new(), None, too_many_files()),
            Some(c) => {
                let files: Vec<ChangedFile> = c
                    .files
                    .iter()
                    .map(|f| ChangedFile {
                        status: match f.kind {
                            ChangeKind::Added => FileStatus::Added,
                            ChangeKind::Modified => FileStatus::Modified,
                            ChangeKind::Deleted => FileStatus::Deleted,
                        },
                        path: f.path.replace(char::is_control, "\u{fffd}"),
                    })
                    .collect();
                let rest = c.total.saturating_sub(files.len());
                let more = (rest > 0).then(|| format!("and {} more", thousands(rest)));
                match c.total {
                    0 => ("No files changed".to_string(), files, more, String::new()),
                    n => (format!("Changed files · {}", thousands(n)), files, more, INCLUDES_YOUR_EDITS.to_string()),
                }
            }
        };
        ChangedFiles { heading, folder: folder.label.clone(), files, more, note }
    }
}

/// How the card's outcome reads: the color it takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutcomeTone {
    Success,
    /// A partial result: the warning color.
    Warning,
    /// A failed result: the error color.
    Error,
    /// No result handed off.
    Muted,
}

impl OutcomeTone {
    pub fn of(outcome: Option<ResultOutcome>) -> OutcomeTone {
        match outcome {
            Some(ResultOutcome::Succeeded) => OutcomeTone::Success,
            Some(ResultOutcome::Partial) => OutcomeTone::Warning,
            Some(ResultOutcome::Failed) => OutcomeTone::Error,
            None => OutcomeTone::Muted,
        }
    }
}

/// Where a result's link goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    /// A web address: the browser.
    Url(String),
    /// A `docs:` reference: the project's doc at this path.
    Doc(String),
    /// Anything else: shown, and copied when activated.
    Text(String),
}

/// One of a result's links, as the card lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultLink {
    /// What the card shows: a URL without its scheme
    /// (`status.example.com/deploys/812`), a doc as `docs: Plans/auth.md`.
    pub label: String,
    pub target: LinkTarget,
}

impl ResultLink {
    /// The link a worker wrote as `raw`.
    pub fn parse(raw: &str) -> ResultLink {
        let raw = raw.trim();
        if let Some(path) = raw.strip_prefix("docs:") {
            let path = path.trim().trim_start_matches('/');
            return ResultLink {
                label: format!("docs: {path}"),
                target: LinkTarget::Doc(path.to_string()),
            };
        }
        for scheme in ["https://", "http://"] {
            if let Some(rest) = raw.strip_prefix(scheme) {
                return ResultLink {
                    label: rest.trim_end_matches('/').to_string(),
                    target: LinkTarget::Url(raw.to_string()),
                };
            }
        }
        ResultLink {
            label: raw.to_string(),
            target: LinkTarget::Text(raw.to_string()),
        }
    }
}

/// One focusable control on the card, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultControl {
    /// The issue's description (only with one).
    More,
    /// The round on show's link `n`.
    Link(usize),
    Accept,
    SendBack,
    /// Show the workspace that handed the round off (only when it says).
    OpenWorkspace,
    /// Show the project's folder in the system's file manager (only for an
    /// issue that worked in it, in place of Open Workspace).
    OpenFolder,
    /// The failed-accept confirm's yes.
    AcceptAnyway,
    /// The failed-accept confirm's no.
    Cancel,
}

impl ResultControl {
    /// A button's label. Links and More draw their own text.
    pub fn label(self) -> &'static str {
        match self {
            ResultControl::More => "More",
            ResultControl::Link(_) => "",
            ResultControl::Accept => "Accept",
            ResultControl::SendBack => "Send Back…",
            ResultControl::OpenWorkspace => "Open Workspace",
            ResultControl::OpenFolder => "Open Folder",
            ResultControl::AcceptAnyway => ACCEPT_ANYWAY,
            ResultControl::Cancel => "Cancel",
        }
    }

    /// Whether it decides the issue, so it's held while a decision runs.
    pub fn decides(self) -> bool {
        matches!(self, ResultControl::Accept | ResultControl::SendBack | ResultControl::AcceptAnyway)
    }
}

/// What an interaction asks the host to do. The model never does it itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResultEffect {
    None,
    /// Leave the review, back to the view it was opened over.
    Back,
    /// Accept: the review → done move, with its edge.
    Accept,
    /// Ask for the reason to send it back with (the reject prompt).
    SendBack,
    /// Show workspace `name`.
    OpenWorkspace(String),
    /// Show this folder, on the hub's machine, in the file manager.
    OpenFolder(String),
    /// Open a link.
    OpenLink(LinkTarget),
    /// Show the issue's full description.
    ShowDescription,
}

/// A result issue's review: the [`ResultInfo`], the round on show, the
/// focused control, and the failed-accept confirm.
#[derive(Debug, Clone, PartialEq)]
pub struct ResultReview {
    info: ResultInfo,
    /// Index into `info.rounds` of the round on show: the latest at first.
    round: usize,
    focus: ResultControl,
    /// Accept on a failed round asked first: the buttons are the question's.
    confirming: bool,
    /// The decision running (or refused) on this issue, from the host.
    deciding: bool,
    status_line: Option<String>,
}

impl ResultReview {
    /// The review of `info`, on its latest round, Accept focused.
    pub fn new(info: ResultInfo) -> ResultReview {
        let round = info.rounds.len().saturating_sub(1);
        ResultReview {
            info,
            round,
            focus: ResultControl::Accept,
            confirming: false,
            deciding: false,
            status_line: None,
        }
    }

    pub fn info(&self) -> &ResultInfo {
        &self.info
    }

    pub fn task_id(&self) -> &str {
        &self.info.task_id
    }

    pub fn title(&self) -> &str {
        &self.info.title
    }

    /// Follow a fresh read of the same issue (a new round after a bounce):
    /// the latest round shows when the one on show was the latest.
    pub fn refresh(&mut self, info: ResultInfo) {
        let was_latest = self.round + 1 >= self.info.rounds.len();
        self.info = info;
        let last = self.info.rounds.len().saturating_sub(1);
        self.round = if was_latest { last } else { self.round.min(last) };
        self.keep_focus();
    }

    /// The round on show, when one was handed off.
    pub fn round(&self) -> Option<&ResultRound> {
        self.info.rounds.get(self.round)
    }

    /// `Round 1 of 2`, empty with none.
    pub fn round_label(&self) -> String {
        match self.round() {
            Some(r) => format!("Round {} of {}", r.round, self.info.rounds.len()),
            None => String::new(),
        }
    }

    /// Whether an earlier round can be shown.
    pub fn has_earlier(&self) -> bool {
        self.round > 0
    }

    /// Whether a later round can be shown.
    pub fn has_later(&self) -> bool {
        self.round + 1 < self.info.rounds.len()
    }

    /// Show the earlier (`-1`) or later (`+1`) round. Returns whether it moved.
    pub fn step_round(&mut self, delta: i32) -> bool {
        let moved = match delta {
            d if d < 0 && self.has_earlier() => {
                self.round -= 1;
                true
            }
            d if d > 0 && self.has_later() => {
                self.round += 1;
                true
            }
            _ => false,
        };
        if moved {
            self.confirming = false;
            self.keep_focus();
        }
        moved
    }

    pub fn outcome(&self) -> Option<ResultOutcome> {
        self.round().map(|r| r.outcome)
    }

    pub fn tone(&self) -> OutcomeTone {
        OutcomeTone::of(self.outcome())
    }

    /// The card's heading: `✓ Result · succeeded`, `✗ Result · failed`, or
    /// `Result · none yet`.
    pub fn heading(&self) -> String {
        match self.outcome() {
            Some(o) => format!("{} Result · {o}", o.glyph()),
            None => "Result · none yet".to_string(),
        }
    }

    /// What follows the heading: who handed the round off and how long ago
    /// as of `now` (`bravo · 4m ago`).
    pub fn byline(&self, now: DateTime<Utc>) -> String {
        let Some(r) = self.round() else {
            return String::new();
        };
        let age = crate::jobs::age_label(r.saved_at, now);
        match &r.workspace {
            Some(ws) => format!("{ws} · {age}"),
            None => age,
        }
    }

    /// Whether the card has a result part: not for an issue that handed off
    /// changes alone.
    pub fn shows_result(&self) -> bool {
        self.round().is_some() || !self.info.result_optional || self.info.folder.is_none()
    }

    /// The files the issue changed in a No Git project's folder. Every
    /// round's: they don't follow the round on show.
    pub fn changed_files(&self) -> Option<ChangedFiles> {
        self.info.folder.as_ref().map(ChangedFiles::of)
    }

    /// The round's Markdown, or [`NO_RESULT`].
    pub fn text(&self) -> &str {
        self.round().map(|r| r.body.as_str()).unwrap_or(NO_RESULT)
    }

    /// The round on show's links.
    pub fn links(&self) -> Vec<ResultLink> {
        self.round()
            .map(|r| r.links.iter().map(|l| ResultLink::parse(l)).collect())
            .unwrap_or_default()
    }

    /// The workspace Open Workspace shows: the round's.
    pub fn workspace(&self) -> Option<&str> {
        self.round().and_then(|r| r.workspace.as_deref())
    }

    pub fn has_body(&self) -> bool {
        !self.info.body().trim().is_empty()
    }

    /// The issue's description as one paragraph of prose (the clamped
    /// preview).
    pub fn description(&self) -> String {
        super::description_text(self.info.body())
    }

    /// Whether Accept is asking first.
    pub fn is_confirming(&self) -> bool {
        self.confirming
    }

    /// The buttons along the bottom, left to right: Accept, Send Back… and
    /// Open Folder (when the card lists its changes) or Open Workspace (when
    /// the round names one), or the confirm's two.
    pub fn buttons(&self) -> Vec<ResultControl> {
        if self.confirming {
            return vec![ResultControl::AcceptAnyway, ResultControl::Cancel];
        }
        let mut out = vec![ResultControl::Accept, ResultControl::SendBack];
        if self.info.folder.is_some() {
            out.push(ResultControl::OpenFolder);
        } else if self.workspace().is_some() {
            out.push(ResultControl::OpenWorkspace);
        }
        out
    }

    /// Every focusable control, top to bottom: More, the links, the buttons.
    pub fn controls(&self) -> Vec<ResultControl> {
        let mut out = Vec::new();
        if self.has_body() {
            out.push(ResultControl::More);
        }
        out.extend((0..self.links().len()).map(ResultControl::Link));
        out.extend(self.buttons());
        out
    }

    pub fn focus(&self) -> ResultControl {
        self.focus
    }

    /// Move focus to the previous (`-1`) or next (`+1`) control, wrapping.
    pub fn step_focus(&mut self, delta: i32) {
        let controls = self.controls();
        let at = controls.iter().position(|c| *c == self.focus).unwrap_or(0);
        let next = super::step_selection(at, controls.len(), delta);
        if let Some(c) = controls.get(next) {
            self.focus = *c;
        }
    }

    /// The focused control is gone (a round change, the confirm ending):
    /// focus the first button.
    fn keep_focus(&mut self) {
        if !self.controls().contains(&self.focus) {
            self.focus = self.buttons()[0];
        }
    }

    /// A decision (Accept or Send Back) is running on this issue: the
    /// buttons do nothing until it lands or fails.
    pub fn set_deciding(&mut self, on: bool) {
        self.deciding = on;
        if on {
            self.confirming = false;
            self.status_line = None;
            self.keep_focus();
        }
    }

    pub fn is_deciding(&self) -> bool {
        self.deciding
    }

    pub fn status_line(&self) -> Option<&str> {
        self.status_line.as_deref()
    }

    pub fn set_status(&mut self, line: Option<String>) {
        self.status_line = line;
    }

    /// Activate the focused control (Enter / Space).
    pub fn activate(&mut self) -> ResultEffect {
        self.press(self.focus)
    }

    /// Focus and activate `control` (a click). One the card doesn't have
    /// does nothing.
    pub fn click(&mut self, control: ResultControl) -> ResultEffect {
        if !self.controls().contains(&control) {
            return ResultEffect::None;
        }
        self.focus = control;
        self.press(control)
    }

    fn press(&mut self, control: ResultControl) -> ResultEffect {
        if control.decides() && self.deciding {
            return ResultEffect::None;
        }
        match control {
            ResultControl::More => {
                if self.has_body() {
                    ResultEffect::ShowDescription
                } else {
                    ResultEffect::None
                }
            }
            ResultControl::Link(n) => match self.links().into_iter().nth(n) {
                Some(link) => ResultEffect::OpenLink(link.target),
                None => ResultEffect::None,
            },
            ResultControl::Accept if self.outcome() == Some(ResultOutcome::Failed) => {
                self.confirming = true;
                self.focus = ResultControl::Cancel;
                ResultEffect::None
            }
            ResultControl::Accept | ResultControl::AcceptAnyway => {
                self.confirming = false;
                self.keep_focus();
                ResultEffect::Accept
            }
            ResultControl::Cancel => {
                self.confirming = false;
                self.focus = ResultControl::Accept;
                ResultEffect::None
            }
            ResultControl::SendBack => ResultEffect::SendBack,
            ResultControl::OpenWorkspace => match self.workspace() {
                Some(ws) => ResultEffect::OpenWorkspace(ws.to_string()),
                None => ResultEffect::None,
            },
            ResultControl::OpenFolder => match &self.info.folder {
                Some(f) => ResultEffect::OpenFolder(f.path.clone()),
                None => ResultEffect::None,
            },
        }
    }

    /// Esc: the confirm's no while it asks, else leave the review.
    pub fn escape(&mut self) -> ResultEffect {
        if self.confirming {
            self.press(ResultControl::Cancel)
        } else {
            ResultEffect::Back
        }
    }

    /// One key while the card has focus: Tab / Shift+Tab, the arrows and
    /// `j`/`k`/`h`/`l` move between controls, Enter and Space activate, `[`
    /// and `]` show the earlier and later round, `m` opens the description,
    /// Esc answers no to the confirm or goes back. Chords with Ctrl, Alt or
    /// Cmd are not the card's.
    pub fn handle_key(&mut self, chord: KeyChord) -> ResultEffect {
        if chord.mods.intersects(Mods::CONTROL | Mods::ALT | Mods::SUPER) {
            return ResultEffect::None;
        }
        match chord.code {
            Key::Esc => self.escape(),
            Key::Enter | Key::Char(' ') => self.activate(),
            Key::BackTab => {
                self.step_focus(-1);
                ResultEffect::None
            }
            Key::Tab if chord.mods.contains(Mods::SHIFT) => {
                self.step_focus(-1);
                ResultEffect::None
            }
            Key::Tab | Key::Down | Key::Right | Key::Char('j') | Key::Char('l') => {
                self.step_focus(1);
                ResultEffect::None
            }
            Key::Up | Key::Left | Key::Char('k') | Key::Char('h') => {
                self.step_focus(-1);
                ResultEffect::None
            }
            Key::Char('[') => {
                self.step_round(-1);
                ResultEffect::None
            }
            Key::Char(']') => {
                self.step_round(1);
                ResultEffect::None
            }
            Key::Char('m') if self.has_body() => ResultEffect::ShowDescription,
            _ => ResultEffect::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_state::folder_listing::{Change, FolderChanges};

    fn at(min: i64) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-22T10:00:00Z").unwrap().to_utc() + chrono::Duration::minutes(min)
    }

    fn round(n: u32, outcome: ResultOutcome, body: &str) -> ResultRound {
        ResultRound {
            round: n,
            outcome,
            links: vec!["https://status.example.com/deploys/812".into(), "docs:Plans/auth.md".into()],
            body: body.into(),
            workspace: Some("bravo".into()),
            saved_at: at(0),
        }
    }

    fn review(rounds: Vec<ResultRound>) -> ResultReview {
        ResultReview::new(ResultInfo {
            task_id: "deploy".into(),
            title: "Deploy v1.8.2".into(),
            rounds,
            ..Default::default()
        })
    }

    /// A No Git issue that hands off changes: `changes` in `~/Work/handbook`.
    fn in_folder(rounds: Vec<ResultRound>, changes: Option<FolderChanges>) -> ResultReview {
        ResultReview::new(ResultInfo {
            task_id: "checklist".into(),
            title: "Update the onboarding checklist".into(),
            rounds,
            result_optional: true,
            folder: Some(FolderReview {
                path: "/home/ada/Work/handbook".into(),
                label: "~/Work/handbook".into(),
                changes,
            }),
            ..Default::default()
        })
    }

    fn change(path: &str, kind: ChangeKind) -> Change {
        Change { path: path.into(), kind }
    }

    fn key(code: Key) -> KeyChord {
        KeyChord { code, mods: Mods::NONE, leader: None }
    }

    #[test]
    fn the_card_reads_the_latest_round() {
        let r = review(vec![
            round(1, ResultOutcome::Failed, "Deploy failed"),
            round(2, ResultOutcome::Succeeded, "Deployed v1.8.2 to production."),
        ]);
        assert_eq!(r.heading(), "✓ Result · succeeded");
        assert_eq!(r.byline(at(4)), "bravo · 4m ago");
        assert_eq!(r.round_label(), "Round 2 of 2");
        assert_eq!(r.tone(), OutcomeTone::Success);
        assert_eq!(r.text(), "Deployed v1.8.2 to production.");
        assert_eq!(
            r.links().iter().map(|l| l.label.as_str()).collect::<Vec<_>>(),
            ["status.example.com/deploys/812", "docs: Plans/auth.md"]
        );
        assert_eq!(
            r.buttons(),
            [ResultControl::Accept, ResultControl::SendBack, ResultControl::OpenWorkspace]
        );
        assert_eq!(r.focus(), ResultControl::Accept);
    }

    #[test]
    fn rounds_step_with_the_brackets_and_stop_at_the_ends() {
        let mut r = review(vec![
            round(1, ResultOutcome::Failed, "Deploy failed"),
            round(2, ResultOutcome::Succeeded, "Deployed"),
        ]);
        assert!(!r.has_later());
        r.handle_key(key(Key::Char(']')));
        assert_eq!(r.round_label(), "Round 2 of 2");
        r.handle_key(key(Key::Char('[')));
        assert_eq!(r.round_label(), "Round 1 of 2");
        assert_eq!(r.heading(), "✗ Result · failed");
        assert_eq!(r.tone(), OutcomeTone::Error);
        assert!(!r.step_round(-1));
    }

    #[test]
    fn accepting_a_failed_result_asks_first() {
        let mut r = review(vec![round(1, ResultOutcome::Failed, "Deploy failed")]);
        assert_eq!(r.activate(), ResultEffect::None);
        assert!(r.is_confirming());
        assert_eq!(r.buttons(), [ResultControl::AcceptAnyway, ResultControl::Cancel]);
        // The safe answer is focused.
        assert_eq!(r.focus(), ResultControl::Cancel);
        assert_eq!(r.activate(), ResultEffect::None);
        assert!(!r.is_confirming());
        assert_eq!(r.focus(), ResultControl::Accept);

        r.activate();
        assert_eq!(r.escape(), ResultEffect::None, "Esc answers no");
        assert!(!r.is_confirming());

        r.activate();
        assert_eq!(r.click(ResultControl::AcceptAnyway), ResultEffect::Accept);
        assert!(!r.is_confirming());
    }

    #[test]
    fn a_succeeded_or_partial_result_accepts_at_once() {
        for outcome in [ResultOutcome::Succeeded, ResultOutcome::Partial] {
            let mut r = review(vec![round(1, outcome, "Done")]);
            assert_eq!(r.activate(), ResultEffect::Accept);
            assert!(!r.is_confirming());
        }
    }

    #[test]
    fn a_running_decision_holds_the_buttons() {
        let mut r = review(vec![round(1, ResultOutcome::Succeeded, "Done")]);
        r.set_deciding(true);
        assert_eq!(r.click(ResultControl::Accept), ResultEffect::None);
        assert_eq!(r.click(ResultControl::SendBack), ResultEffect::None);
        assert_eq!(r.click(ResultControl::OpenWorkspace), ResultEffect::OpenWorkspace("bravo".into()));
        r.set_deciding(false);
        assert_eq!(r.click(ResultControl::SendBack), ResultEffect::SendBack);
    }

    #[test]
    fn focus_walks_the_links_and_buttons() {
        let mut r = review(vec![round(1, ResultOutcome::Succeeded, "Done")]);
        assert_eq!(
            r.controls(),
            [
                ResultControl::Link(0),
                ResultControl::Link(1),
                ResultControl::Accept,
                ResultControl::SendBack,
                ResultControl::OpenWorkspace
            ]
        );
        r.handle_key(key(Key::Up));
        r.handle_key(key(Key::Up));
        assert_eq!(r.focus(), ResultControl::Link(0));
        assert_eq!(
            r.activate(),
            ResultEffect::OpenLink(LinkTarget::Url("https://status.example.com/deploys/812".into()))
        );
        r.handle_key(key(Key::Tab));
        assert_eq!(r.activate(), ResultEffect::OpenLink(LinkTarget::Doc("Plans/auth.md".into())));
        assert_eq!(r.handle_key(key(Key::Esc)), ResultEffect::Back);
    }

    #[test]
    fn with_no_round_it_says_so_and_still_sends_back() {
        let mut r = review(Vec::new());
        assert_eq!(r.heading(), "Result · none yet");
        assert_eq!(r.text(), NO_RESULT);
        assert_eq!(r.round_label(), "");
        assert_eq!(r.byline(at(0)), "");
        assert_eq!(r.tone(), OutcomeTone::Muted);
        assert_eq!(r.buttons(), [ResultControl::Accept, ResultControl::SendBack]);
        assert_eq!(r.click(ResultControl::SendBack), ResultEffect::SendBack);
    }

    #[test]
    fn a_new_round_shows_when_the_latest_was_on_show() {
        let mut r = review(vec![round(1, ResultOutcome::Failed, "Deploy failed")]);
        r.refresh(ResultInfo {
            task_id: "deploy".into(),
            title: "Deploy v1.8.2".into(),
            rounds: vec![
                round(1, ResultOutcome::Failed, "Deploy failed"),
                round(2, ResultOutcome::Succeeded, "Deployed"),
            ],
            ..Default::default()
        });
        assert_eq!(r.round_label(), "Round 2 of 2");
    }

    #[test]
    fn a_folder_issue_lists_its_files_and_needs_no_result() {
        let mut r = in_folder(
            Vec::new(),
            Some(FolderChanges {
                total: 1_502,
                files: vec![
                    change("onboarding/checklist.md", ChangeKind::Modified),
                    change("onboarding/laptop\nsetup.md", ChangeKind::Added),
                    change("onboarding/old-checklist.md", ChangeKind::Deleted),
                ],
                gave_up: false,
            }),
        );
        assert!(!r.shows_result(), "no result isn't something missing");
        let f = r.changed_files().unwrap();
        assert_eq!((f.heading.as_str(), f.folder.as_str()), ("Changed files · 1,502", "~/Work/handbook"));
        let rows: Vec<String> = f.files.iter().map(|f| format!("{} {}", f.status.letter(), f.path)).collect();
        assert_eq!(
            rows,
            ["M onboarding/checklist.md", "A onboarding/laptop\u{fffd}setup.md", "D onboarding/old-checklist.md"]
        );
        assert_eq!(f.more.as_deref(), Some("and 1,499 more"));
        assert_eq!(f.note, INCLUDES_YOUR_EDITS);
        assert_eq!(r.buttons(), [ResultControl::Accept, ResultControl::SendBack, ResultControl::OpenFolder]);
        // The folder opens while a decision runs; the decision waits.
        r.set_deciding(true);
        assert_eq!(
            r.click(ResultControl::OpenFolder),
            ResultEffect::OpenFolder("/home/ada/Work/handbook".into())
        );
        assert_eq!(r.click(ResultControl::Accept), ResultEffect::None);

        // A result the worker did write shows too.
        let r = in_folder(vec![round(1, ResultOutcome::Succeeded, "Done")], Some(FolderChanges::default()));
        assert!(r.shows_result());
        let f = r.changed_files().unwrap();
        assert_eq!((f.heading.as_str(), f.note.as_str(), f.more), ("No files changed", "", None));
    }

    #[test]
    fn a_folder_with_no_list_says_why() {
        let big = FolderChanges { gave_up: true, ..Default::default() };
        let f = in_folder(Vec::new(), Some(big)).changed_files().unwrap();
        assert_eq!(f.heading, "Changed files");
        assert_eq!(
            f.note,
            "This folder has more than 50,000 files, so Shelbi can't list the ones that changed."
        );
        let f = in_folder(Vec::new(), None).changed_files().unwrap();
        assert_eq!((f.heading.as_str(), f.note.as_str()), ("Changed files", CHANGES_NOT_RECORDED));
    }

    #[test]
    fn links_read_as_urls_docs_or_text() {
        assert_eq!(
            ResultLink::parse("http://x.example/a/"),
            ResultLink { label: "x.example/a".into(), target: LinkTarget::Url("http://x.example/a/".into()) }
        );
        assert_eq!(
            ResultLink::parse("docs: /Plans/a.md"),
            ResultLink { label: "docs: Plans/a.md".into(), target: LinkTarget::Doc("Plans/a.md".into()) }
        );
        assert_eq!(ResultLink::parse("ticket 12").target, LinkTarget::Text("ticket 12".into()));
    }
}
