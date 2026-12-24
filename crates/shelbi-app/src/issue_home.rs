//! Moving an issue between a tracker project's tracker and Shelbi's own
//! board from a client (`Plans/tracker-per-workflow.md` D10–D12): the card
//! menu's and issue pane's Move to Linear / Make local, named for the
//! project's tracker, and when it isn't offered.
//!
//! The move itself is `shelbi issue track` / `untrack`'s
//! ([`crate::CommandKind::MoveIssueHome`], the daemon's `move-home`
//! mutation): the id, branch and comments are kept, and a tracker issue made
//! local is canceled there and hidden from the board. An issue a workspace
//! is working on isn't offered ([`move_refusal`]); neither is a closed one.

use shelbi_core::{IssueTrackerBackend, StatusCategory};
pub use shelbi_proto::control::IssueHomeTarget;

use crate::board::BoardInput;

/// The tracker's name as the menu says it.
pub fn tracker_name(backend: IssueTrackerBackend) -> &'static str {
    match backend {
        IssueTrackerBackend::Github => "GitHub",
        IssueTrackerBackend::Linear => "Linear",
        IssueTrackerBackend::Jira => "Jira",
        IssueTrackerBackend::FileSystem => "the tracker",
    }
}

/// Where a move of issue `id` on `input`'s board goes: into the tracker for
/// a local issue, onto Shelbi's board for a tracker one. `None` on a project
/// without a tracker (every issue is local and has nowhere to go), or for an
/// id the board doesn't carry.
pub fn target(input: &BoardInput, id: &str) -> Option<IssueHomeTarget> {
    if !input.tracker.is_remote() {
        return None;
    }
    let tasks = input.tasks();
    let tf = tasks.iter().find(|tf| tf.task.id == id)?;
    Some(if tf.home.is_local() { IssueHomeTarget::Tracker } else { IssueHomeTarget::Local })
}

/// The menu row: "Move to Linear" or "Make local".
pub fn label(to: IssueHomeTarget, tracker: IssueTrackerBackend) -> &'static str {
    match (to, tracker) {
        (IssueHomeTarget::Local, _) => "Make local",
        (IssueHomeTarget::Tracker, IssueTrackerBackend::Github) => "Move to GitHub",
        (IssueHomeTarget::Tracker, IssueTrackerBackend::Linear) => "Move to Linear",
        (IssueHomeTarget::Tracker, IssueTrackerBackend::Jira) => "Move to Jira",
        (IssueHomeTarget::Tracker, IssueTrackerBackend::FileSystem) => "Move to the tracker",
    }
}

/// What the card says while it moves.
pub fn progress_label(to: IssueHomeTarget) -> &'static str {
    match to {
        IssueHomeTarget::Tracker => "Moving…",
        IssueHomeTarget::Local => "Making local…",
    }
}

/// The status line once it's done.
pub fn done_line(id: &str, to: IssueHomeTarget, tracker: IssueTrackerBackend) -> String {
    match to {
        IssueHomeTarget::Tracker => format!("{id} moved to {}", tracker_name(tracker)),
        IssueHomeTarget::Local => format!("{id} made local"),
    }
}

/// The status line's prefix when it fails.
pub fn failed_line(to: IssueHomeTarget) -> &'static str {
    match to {
        IssueHomeTarget::Tracker => "move failed",
        IssueHomeTarget::Local => "make local failed",
    }
}

/// What moving issue `id` onto `workflow` (the task pane's Workflow
/// property) doesn't do (D11): a workflow never moves an issue between the
/// tracker and Shelbi's board, so when its setting disagrees with where the
/// issue lives, the status line says so ("ENG-482 stays in Linear. Make it
/// local from its menu."). `None` when they agree, or without a tracker.
pub fn workflow_note(input: &BoardInput, id: &str, workflow: &str) -> Option<String> {
    let tasks = input.tasks();
    let tf = tasks.iter().find(|tf| tf.task.id == id)?;
    let tracked = input.workflows.iter().find(|w| w.name == workflow).is_none_or(|w| w.tracked);
    let shown = tf.home.identifier().unwrap_or(&tf.task.id);
    shelbi_state::issue_move::workflow_home_note(shown, &tf.home, tracked, input.tracker)
}

/// Why issue `id` can't move now, when it can't (the row is drawn dimmed,
/// with this on hover): a workspace is working on it (an active status), or
/// it's closed. `None` when it can, or when it isn't on the board.
pub fn move_refusal(input: &BoardInput, id: &str) -> Option<String> {
    let tasks = input.tasks();
    let tf = tasks.iter().find(|tf| tf.task.id == id)?;
    let status_id = input.rules().resolved_status_id(&tf.task);
    let status = input.project_statuses.statuses.iter().find(|st| st.id == status_id);
    let category = status.map_or_else(|| tf.task.column.category(), |st| st.category);
    match category {
        StatusCategory::Active => Some(match tf.task.assigned_to.as_deref() {
            Some(ws) => format!("A workspace is working on this issue. Stop {ws} first."),
            None => {
                let name = status.map_or_else(|| tf.task.column.default_status_name().to_string(), |st| st.name.clone());
                format!("A workspace is working on this issue. Move it out of {name} first.")
            }
        }),
        StatusCategory::Done | StatusCategory::Archived => Some("Only open issues move.".into()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::{BoardOutcome, BoardProject, BoardRead};
    use shelbi_core::{default_project_statuses, default_workflow, Column, Issue};
    use shelbi_state::{IssueFile, IssueHome, OwnershipGate};

    fn issue(id: &str, column: Column, home: IssueHome) -> IssueFile {
        let now = chrono::Utc::now();
        IssueFile {
            task: Issue {
                id: id.into(),
                title: id.into(),
                column,
                priority: 0,
                assigned_to: None,
                workflow: None,
                branch: None,
                pr: None,
                depends_on: Vec::new(),
                prefers_machine: None,
                zen: None,
                launch: None,
                created_at: now,
                updated_at: now,
                params: Default::default(),
            },
            body: String::new(),
            tracker_assignees: Vec::new(),
            home,
        }
    }

    fn linear() -> IssueHome {
        IssueHome::Tracker {
            backend: IssueTrackerBackend::Linear,
            identifier: Some("ENG-4".into()),
            url: None,
            rank: None,
        }
    }

    fn input(tracker: IssueTrackerBackend, tasks: Vec<IssueFile>) -> BoardInput {
        let mut input = BoardInput::default();
        input.apply_open(BoardRead {
            project: Some(BoardProject {
                default_workflow_name: "default".into(),
                display_name: None,
                workspaces: Vec::new(),
                ownership: OwnershipGate::Unrestricted,
                start_rules: Default::default(),
                remote_search: false,
                tracker,
                connection: None,
                new_issue: None,
            }),
            state_snapshot: None,
            workflows: Ok(vec![default_workflow()]),
            project_statuses: Ok(default_project_statuses()),
            board: BoardOutcome::Warm {
                banner: None,
                base_tasks: tasks,
            },
            estimates: None,
            sessions: None,
            membership: None,
        });
        input
    }

    #[test]
    fn the_row_is_named_for_where_the_issue_goes() {
        let board = input(
            IssueTrackerBackend::Linear,
            vec![issue("lab", Column::todo(), IssueHome::Local), issue("eng-4", Column::todo(), linear())],
        );
        assert_eq!(target(&board, "lab"), Some(IssueHomeTarget::Tracker));
        assert_eq!(label(IssueHomeTarget::Tracker, board.tracker), "Move to Linear");
        assert_eq!(target(&board, "eng-4"), Some(IssueHomeTarget::Local));
        assert_eq!(label(IssueHomeTarget::Local, board.tracker), "Make local");
        assert_eq!(done_line("lab", IssueHomeTarget::Tracker, IssueTrackerBackend::Github), "lab moved to GitHub");
        assert_eq!(target(&board, "nope"), None);

        let local = input(IssueTrackerBackend::FileSystem, vec![issue("lab", Column::todo(), IssueHome::Local)]);
        assert_eq!(target(&local, "lab"), None, "nowhere to go without a tracker");
    }

    #[test]
    fn a_workflow_change_says_where_the_issue_stays() {
        let mut scratch = default_workflow();
        scratch.name = "scratch".into();
        scratch.tracked = false;
        let mut board = input(
            IssueTrackerBackend::Linear,
            vec![issue("lab", Column::todo(), IssueHome::Local), issue("eng-4", Column::todo(), linear())],
        );
        board.workflows.push(scratch);
        assert_eq!(
            workflow_note(&board, "eng-4", "scratch").as_deref(),
            Some("ENG-4 stays in Linear. Make it local from its menu.")
        );
        assert_eq!(workflow_note(&board, "eng-4", "default"), None);
        assert_eq!(
            workflow_note(&board, "lab", "default").as_deref(),
            Some("lab stays on Shelbi's board. Move it to Linear from its menu.")
        );
        assert_eq!(workflow_note(&board, "lab", "scratch"), None);
    }

    #[test]
    fn a_worked_or_closed_issue_doesnt_move() {
        let mut busy = issue("busy", Column::in_progress(), IssueHome::Local);
        busy.task.assigned_to = Some("alpha".into());
        let board = input(
            IssueTrackerBackend::Linear,
            vec![busy, issue("done", Column::done(), linear()), issue("open", Column::todo(), linear())],
        );
        assert_eq!(move_refusal(&board, "busy").as_deref(), Some("A workspace is working on this issue. Stop alpha first."));
        assert_eq!(move_refusal(&board, "done").as_deref(), Some("Only open issues move."));
        assert_eq!(move_refusal(&board, "open"), None);
    }
}
