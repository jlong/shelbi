//! Build the clients' [`SidebarModel`] from disk: the rich, IO-backed builder
//! a client's off-thread refresher calls each tick. Shared by the TUI shell and
//! the desktop app, so both read the same sidebar from the same state.
//!
//! `shelbi_app::view::SidebarModel::from_board` is the toolkit- and
//! orchestrator-free *structural* builder (it can't read a workspace's
//! `status.yaml` or resolve a review slot's serving marker, since `shelbi-app`
//! must not depend on `shelbi-orchestrator`). This module layers the
//! disk-derived data the former tmux-runtime sidebar showed on top: machine
//! grouping, per-workspace state badges, the review sections split by lifecycle
//! state (with branch + serving location), the config-load error, the collapse
//! set, and the footer's daemon-version probe and board-freshness banner.
//!
//! Every function here can block (disk, the daemon socket, and for a remote
//! review slot an SSH liveness probe), so call them off the UI thread.

use shelbi_app::view::{
    nav_items, ReviewRow, ReviewState, SidebarModel, WorkspaceBadge, WorkspaceRow,
};
use shelbi_core::Column;
use shelbi_state::{
    daemon_version_status, fold_assignment_overlay, issue_store_for, load_project,
    load_task_workflow, load_workspace_status, read_board_index_numbers, read_board_report, read_state,
    sidebar_collapsed_machines, unread_error_count, BoardOccupancy, DaemonVersionStatus, IssueFile,
    WorkspaceState, ZenModeState,
};

/// Read every surface the sidebar needs for `project` and assemble the model.
/// Mirrors the old sidebar's `refresh`: one board read feeds both the workspace
/// pool and the review sections; the store-build result gates config-error
/// classification exactly as before.
pub fn read_sidebar_model(project: &str) -> Option<SidebarModel> {
    // Read on this refresh like the rest, so a job starting or finishing
    // shows on the next tick whichever view is open.
    let running_jobs = shelbi_app::jobs::running_jobs(project);
    let mut model = SidebarModel {
        project_label: project.to_string(),
        // Settings ▸ Navigation's choice, read each refresh so a save shows
        // on the next tick.
        nav: nav_items(&shelbi_state::workflow_config::project_nav(project)),
        workspaces: Vec::new(),
        reviews: Vec::new(),
        config_error: None,
        board_loading: false,
        board_failed: false,
        collapsed_machines: sidebar_collapsed_machines().unwrap_or_default(),
        board_banner: None,
        daemon_version_line: None,
        daemon_version_mismatch: false,
        // Set on the UI thread (startup state, not a per-refresh read).
        status_line: String::new(),
        zen_mode: read_state(project)
            .map(|s| s.zen_mode)
            .unwrap_or(ZenModeState::Off),
        unread_errors: unread_error_count(project).unwrap_or(0),
        // Hub-global: present when the daemon recorded that it isn't in the
        // macOS login session. Read once per refresh (not per frame) and painted as a
        // persistent top banner by the shell's `draw`.
        session_lost: shelbi_state::read_session_lost().map(|r| r.banner().to_string()),
        // Daemon-written when the orchestrator supervisor's relaunch failed or
        // gave up (cleared once the orchestrator is alive again), else when its
        // event delivery stalled (cleared once the cursor moves). A dead
        // orchestrator is the more urgent of the two, so it wins the row.
        orchestrator_status: shelbi_state::read_orchestrator_supervision_status(project)
            .or_else(|| shelbi_state::read_orchestrator_event_stall(project)),
        // The Jobs & Reminders row's count.
        active_jobs: running_jobs.len(),
        running_jobs,
        // Read each tick too: a pill comes when one starts, and goes when it
        // is stopped.
        running_sims: shelbi_app::jobs::running_sims(project),
        review_bumps: review_bump_notes(project),
    };

    // A human-readable label when the project config carries one.
    if let Ok(p) = load_project(project) {
        if let Some(label) = p.display_name.clone().or_else(|| p.label.clone()) {
            model.project_label = label;
        }
    }

    // The store-build is the config-validity gate: a broken/absent project
    // classifies in `apply_workspaces` below. A readable store then serves the
    // published board index (Warm/Stale/Cold), never a live backend read here.
    match issue_store_for(project) {
        Ok(_store) => match read_board_report(project) {
            Ok(report) if report.state.is_cold() => {
                model.board_banner = report.freshness.banner();
                model.board_loading = true;
            }
            Ok(report) => {
                model.board_banner = report.freshness.banner();
                let board = report.state.into_issues();
                let mut review: Vec<IssueFile> = board
                    .iter()
                    .filter(|f| f.task.column == Column::review())
                    .cloned()
                    .collect();
                // Resolve review-slot ownership from the local assignment
                // overlay, not the index's publish-time fold — a fresh load
                // lands in the overlay first and the index can lag it.
                let mut numbers = Default::default();
                if let Ok(p) = load_project(project) {
                    fold_assignment_overlay(project, &p.issue_tracker, &mut review);
                    // The desktop labels each review row with its tracker
                    // number (`#401`); only a remote board has one.
                    if !review.is_empty() {
                        numbers = read_board_index_numbers(project, &p.issue_tracker);
                    }
                }
                model.reviews = split_reviews(project, review);
                for row in &mut model.reviews {
                    row.number = numbers.get(&row.task_id).copied();
                }
                // Which card each workspace row shows, by status category so a
                // running gate reads as working. No project config means no
                // rows: `apply_workspaces` reports that case itself.
                let in_progress: Vec<IssueFile> = load_project(project)
                    .map(|p| {
                        let mut board = board;
                        fold_assignment_overlay(project, &p.issue_tracker, &mut board);
                        BoardOccupancy::from_board(&p, board)
                            .working()
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                apply_workspaces(project, &in_progress, &mut model);
            }
            // The board read itself failed: keep the (empty) sections rather
            // than flagging the config as broken.
            Err(_) => model.board_failed = true,
        },
        Err(_) => {
            // The store couldn't be built — broken/absent config. Let
            // `apply_workspaces` decide broken (inline error) vs absent (quiet).
            model.board_failed = true;
            apply_workspaces(project, &[], &mut model);
        }
    }

    // Footer daemon/CLI version segment, refreshed with the rest of the state.
    let (line, mismatch) = probe_daemon_version();
    model.daemon_version_line = Some(line);
    model.daemon_version_mismatch = mismatch;

    Some(model)
}

/// A sidebar skeleton for `project` built from its **config alone** — the
/// display label and the declared (non-review) workspaces, each with a
/// [`WorkspaceBadge::Loading`] badge — plus the persisted machine-collapse set.
/// No board, status, review-slot, or daemon reads, so it is cheap, but it still
/// touches disk: the shell builds these off the UI thread ahead of time
/// (the TUI's `ShellState::spawn_skeleton_prefetch`, the desktop's project
/// prefetch) so a *cold* project switch can paint
/// the target's workspace rows on the very next frame. `None` when the
/// project's config doesn't load (the caller falls back to the bare skeleton).
pub fn read_config_skeleton(project: &str) -> Option<SidebarModel> {
    let p = load_project(project).ok()?;
    let workspaces = p
        .workspaces
        .iter()
        .filter(|w| !p.effective_tags(w).contains("review"))
        .filter_map(|w| {
            let machine = p.machine(&w.machine)?;
            Some(WorkspaceRow {
                name: w.name.clone(),
                machine: w.machine.clone(),
                is_remote: !machine.host().is_local(),
                current_task: None,
                agent: None,
                badge: WorkspaceBadge::Loading,
                pause_reason: None,
                pause_detail: None,
                waiting_on: None,
            })
        })
        .collect();
    Some(SidebarModel {
        project_label: p
            .display_name
            .clone()
            .or_else(|| p.label.clone())
            .unwrap_or_else(|| project.to_string()),
        nav: nav_items(&shelbi_state::workflow_config::project_nav(project)),
        workspaces,
        reviews: Vec::new(),
        config_error: None,
        board_loading: false,
        board_failed: false,
        collapsed_machines: sidebar_collapsed_machines().unwrap_or_default(),
        board_banner: None,
        daemon_version_line: None,
        daemon_version_mismatch: false,
        status_line: String::new(),
        zen_mode: ZenModeState::Off,
        unread_errors: 0,
        session_lost: None,
        orchestrator_status: None,
        // Painted before the first full read, which brings the jobs.
        active_jobs: 0,
        running_jobs: Vec::new(),
        running_sims: Vec::new(),
        review_bumps: Vec::new(),
    })
}

/// Default agent surfaced when a task has no explicit `agent:` — matches
/// `shelbi workspace list`'s `DEFAULT_TASK_AGENT`.
const DEFAULT_TASK_AGENT: &str = "developer";

/// Build the workspace rows from `in_progress` and set `config_error`: a
/// *present* but unloadable config surfaces an inline error; an absent one
/// stays quiet (a fresh/half-set-up project).
fn apply_workspaces(project: &str, in_progress: &[IssueFile], model: &mut SidebarModel) {
    match load_workspaces(project, in_progress) {
        Ok(ws) => {
            model.workspaces = ws;
            model.config_error = None;
        }
        Err(e) => {
            model.workspaces = Vec::new();
            model.config_error = project_config_present(project).then(|| e.to_string());
        }
    }
}

/// The sidebar's view of declared dev workspaces — review-tagged slots are
/// skipped (their capacity surfaces only through the review sections). Errors
/// when the project config can't load, so the caller can distinguish "not set
/// up" from "broken config".
fn load_workspaces(project: &str, in_progress: &[IssueFile]) -> anyhow::Result<Vec<WorkspaceRow>> {
    let p = load_project(project)?;
    let not_polled = shelbi_state::poll_stalls::poll_stalls(project);
    let now = chrono::Utc::now();
    let mut out = Vec::with_capacity(p.workspaces.len());
    for workspace in &p.workspaces {
        if p.effective_tags(workspace).contains("review") {
            continue;
        }
        let machine = match p.machine(&workspace.machine) {
            Some(m) => m,
            None => continue, // mis-configured workspace, skip silently
        };
        let is_remote = !machine.host().is_local();
        let assigned_task = in_progress
            .iter()
            .find(|tf| tf.task.assigned_to.as_deref() == Some(workspace.name.as_str()));
        let current_task = assigned_task.map(|tf| tf.task.id.clone());
        let agent = assigned_task.map(|tf| {
            tf.task
                .param_str("agent")
                .map(str::to_string)
                .unwrap_or_else(|| DEFAULT_TASK_AGENT.to_string())
        });
        let badge = derive_workspace_badge(project, &workspace.name, current_task.as_deref());
        let (badge, pause_reason, pause_detail) = if let Some(stall) = not_polled.get(&workspace.name) {
            // What's on record is as old as the last poll.
            let age = stall.age(now);
            (
                WorkspaceBadge::Unknown,
                Some(shelbi_app::view::no_update_label(&age)),
                Some(shelbi_app::view::no_update_sentence(&stall.machine, &age)),
            )
        } else if badge == WorkspaceBadge::Paused {
            paused_display(project, &workspace.name, current_task.as_deref())
        } else {
            (badge, None, None)
        };
        let waiting_on = (badge == WorkspaceBadge::Waiting)
            .then(|| waiting_on(project, &workspace.name, current_task.as_deref()))
            .flatten();
        out.push(WorkspaceRow {
            name: workspace.name.clone(),
            machine: workspace.machine.clone(),
            is_remote,
            current_task,
            agent,
            badge,
            pause_reason,
            pause_detail,
            waiting_on,
        });
    }
    Ok(out)
}

/// How a paused workspace's row reads: its badge, short reason and tooltip.
///
/// A runner that reports its own pause (OpenCode) is read from that report:
/// a retry it will make by itself stays [`WorkspaceBadge::Paused`] (`⏸
/// Rate limited`), a stop at a limit is [`WorkspaceBadge::LimitReached`]
/// (`✋ Free limit`). Otherwise the pause is the poller's usage-limit stall
/// read off a Claude pane, always a stop at a limit, described by the detail
/// it recorded with the pause (`✋ Weekly limit · resumes 11pm`). A status
/// written before that detail existed still reads as a limit, unnamed.
fn paused_display(
    project: &str,
    workspace: &str,
    task: Option<&str>,
) -> (WorkspaceBadge, Option<String>, Option<String>) {
    if let Some(report) = shelbi_state::read_runner_state(project, workspace)
        .filter(|r| r.state == shelbi_state::RunnerState::Paused && r.is_for_task(task))
    {
        let retrying = report.until.is_some();
        let badge = if shelbi_app::view::reported_pause_is_limit(report.reason.as_deref(), retrying) {
            WorkspaceBadge::LimitReached
        } else {
            WorkspaceBadge::Paused
        };
        let reason = shelbi_app::view::pause_reason_label(report.reason.as_deref(), retrying);
        return (badge, reason, None);
    }
    let detail = load_workspace_status(project, workspace)
        .ok()
        .flatten()
        .and_then(|status| status.pause)
        .unwrap_or_default();
    (
        WorkspaceBadge::LimitReached,
        Some(shelbi_app::view::limit_pause_label(&detail)),
        Some(shelbi_app::view::limit_pause_sentence(&detail)),
    )
}

/// What a waiting workspace waits on, in words: the running Shelbi jobs it
/// started for the task it serves ([`shelbi_state::waiting_jobs`], the same
/// jobs that made the poller read its turn end as Waiting). `None` when it
/// waits on its runner's own background work, or on a job that just finished
/// and whose report is on its way.
fn waiting_on(project: &str, workspace: &str, task: Option<&str>) -> Option<String> {
    let jobs = shelbi_state::waiting_jobs(project, workspace, task);
    shelbi_app::view::waiting_on_label(jobs.iter().map(|j| (j.id.as_str(), j.label.as_deref())))
}

/// Pick the badge for a workspace from the task-board signal + its on-disk
/// `status.yaml`. Idle wins when there is no in-progress task, so a stale
/// status file never shows "working" for an idle slot.
fn derive_workspace_badge(
    project: &str,
    workspace_name: &str,
    current_task: Option<&str>,
) -> WorkspaceBadge {
    let Some(task_id) = current_task else {
        return WorkspaceBadge::Idle;
    };
    match load_workspace_status(project, workspace_name).ok().flatten() {
        // A Blocked pane is hard-stuck on a human — surface the red ⚠ whether
        // or not the status names the currently-assigned task.
        Some(s) if s.state == WorkspaceState::Blocked => WorkspaceBadge::AwaitingPermission,
        // Otherwise only trust a status that describes the current task; a
        // status still naming a prior task is stale.
        Some(s) if s.current_task.as_deref() == Some(task_id) => match s.state {
            WorkspaceState::Working => WorkspaceBadge::Working,
            WorkspaceState::AwaitingInput => WorkspaceBadge::AwaitingInput,
            WorkspaceState::Waiting => WorkspaceBadge::Waiting,
            WorkspaceState::Blocked => WorkspaceBadge::AwaitingPermission,
            WorkspaceState::Paused => WorkspaceBadge::Paused,
            WorkspaceState::Serving => WorkspaceBadge::Working,
        },
        // Assigned but no matching marker yet — best-guess working; firms up
        // within one poll tick.
        _ => WorkspaceBadge::Working,
    }
}

/// The project's pending review bumps as the sidebar shows them
/// (`bump-queued-review`). Unreadable reads as none.
fn review_bump_notes(project: &str) -> Vec<shelbi_app::view::ReviewBumpNote> {
    shelbi_state::review_bumps::review_bumps(project)
        .unwrap_or_default()
        .into_values()
        .map(|b| shelbi_app::view::ReviewBumpNote {
            title: if b.title.is_empty() { b.task_id.clone() } else { b.title },
            task_id: b.task_id,
            workspace: b.workspace,
            waiting_for: b.waiting_for_title.or(b.waiting_for),
            error: b.error,
        })
        .collect()
}

/// Split the Review column into the Ready (Serving/Loading) and Queued
/// (Pending) sections, resolving each task's branch and (when serving) its
/// `machine:port` location. A single flat vec is returned — the renderer
/// partitions it by [`ReviewState`]. When the project can't load, every row
/// falls back to Pending with no location.
pub(crate) fn split_reviews(project_name: &str, mut queue: Vec<IssueFile>) -> Vec<ReviewRow> {
    if !queue.is_empty() {
        shelbi_state::pr_status::fold(project_name, &mut queue);
    }
    let project = match load_project(project_name) {
        Ok(p) => p,
        Err(_) => {
            return queue
                .iter()
                .map(|tf| ReviewRow {
                    task_id: tf.task.id.clone(),
                    title: tf.task.title.clone(),
                    branch: tf
                        .task
                        .branch
                        .clone()
                        .unwrap_or_else(|| format!("user/{}", tf.task.id)),
                    location: None,
                    workspace: None,
                    state: ReviewState::Pending,
                    number: None,
                    pr: shelbi_app::board::task_pr(&tf.task),
                    review_path: tf.task.review_path(),
                    result: None,
                })
                .collect();
        }
    };

    let entry = |task: &shelbi_core::Issue,
                 location: Option<String>,
                 workspace: Option<String>,
                 state: ReviewState| {
        let workflow = load_task_workflow(project_name, &project, task).ok();
        // A `produces: result` issue has no branch: an empty one, which the
        // row leaves out.
        let branch = crate::branch::task_branch(&project, workflow.as_ref(), task)
            .map(Option::unwrap_or_default)
            .unwrap_or_else(|_| {
                task.branch
                    .clone()
                    .unwrap_or_else(|| format!("user/{}", task.id))
            });
        ReviewRow {
            task_id: task.id.clone(),
            title: task.title.clone(),
            branch,
            location,
            workspace,
            state,
            number: None,
            pr: shelbi_app::board::task_pr(task),
            review_path: task.review_path(),
            result: None,
        }
    };

    let mut out = Vec::with_capacity(queue.len());
    for tf in &queue {
        // A result issue needs no slot, nor does one in a project with No Git:
        // it reads ready, its outcome and summary (or how many files it
        // changed) where the branch goes
        // (`Plans/standalone-project-workflows.md` §3, §9).
        if let Some(workflow) = crate::result_handoff::slotless_workflow(&project, &tf.task) {
            out.push(ReviewRow {
                task_id: tf.task.id.clone(),
                title: tf.task.title.clone(),
                branch: String::new(),
                location: None,
                workspace: None,
                state: ReviewState::Serving,
                number: None,
                pr: None,
                review_path: None,
                result: Some(crate::result_handoff::review_row_result(&project, &workflow, &tf.task.id)),
            });
            continue;
        }
        let loaded_on = tf
            .task
            .assigned_to
            .as_deref()
            .and_then(|name| project.workspace(name))
            .filter(|w| project.effective_tags(w).contains("review"));
        match loaded_on {
            Some(ws)
                if crate::workspace::review_slot_is_serving(
                    &project,
                    ws,
                    &tf.task.id,
                ) =>
            {
                let location = Some(format!("{}:{}", ws.machine, ws.name));
                out.push(entry(
                    &tf.task,
                    location,
                    Some(ws.name.clone()),
                    ReviewState::Serving,
                ));
            }
            Some(ws) => out.push(entry(
                &tf.task,
                None,
                Some(ws.name.clone()),
                ReviewState::Loading,
            )),
            None => out.push(entry(&tf.task, None, None, ReviewState::Pending)),
        }
    }
    out
}

/// Whether a config file for `project` exists on disk in either supported
/// layout — deliberately *not* validating the name (the point is to detect a
/// present-but-invalid config).
fn project_config_present(project: &str) -> bool {
    let Ok(dir) = shelbi_state::projects_dir() else {
        return false;
    };
    dir.join(format!("{project}.yaml")).is_file() || dir.join(project).join("local.yaml").is_file()
}

/// Probe the hub daemon and precompute the footer version segment + mismatch
/// flag. `cli` is this build's version (the workspace version every client
/// shares).
fn probe_daemon_version() -> (String, bool) {
    let cli = shelbi_state::CLIENT_VERSION;
    match daemon_version_status() {
        DaemonVersionStatus::NotRunning => (format!("daemon not running · cli {cli}"), false),
        DaemonVersionStatus::Match { version } => (format!("daemon {version} · cli {cli}"), false),
        DaemonVersionStatus::Mismatch { daemon } => (
            format!("daemon {daemon} ≠ cli {cli} — shelbi daemon restart"),
            true,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A workspace row shows the card running on it by status category, so a
    /// slot running an agent-owned gate reads as working rather than idle, and a
    /// dev slot whose card moved on to review reads as idle.
    #[test]
    fn a_workspace_row_shows_a_running_gate_and_not_a_queued_review() {
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-sidebar-gate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(home.join("projects")).unwrap();
        std::fs::write(
            home.join("projects/demo.yaml"),
            "name: demo\nrepo: ''\ndefault_branch: main\n\
             orchestrator:\n  runner: claude\nagent_runners:\n  claude:\n    command: claude\n    flags: []\n\
             machines:\n- name: hub\n  kind: local\n  work_dir: /tmp/demo\n\
             workspaces:\n- name: alpha\n  machine: hub\n- name: beta\n  machine: hub\n",
        )
        .unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        let workflows = shelbi_state::workflows_dir("demo").unwrap();
        std::fs::create_dir_all(&workflows).unwrap();
        std::fs::write(
            workflows.join("statuses.yaml"),
            "statuses:\n\
             - { id: todo, name: Todo, category: ready }\n\
             - { id: in-progress, name: InProgress, category: active }\n\
             - { id: adversarial-review, name: Gate, category: active }\n\
             - { id: review, name: Review, category: handoff }\n\
             - { id: done, name: Done, category: done }\n",
        )
        .unwrap();
        std::fs::write(
            workflows.join("default.yaml"),
            "name: default\nstatuses:\n\
             - { id: todo, owner: agent, agent: orchestrator }\n\
             - { id: in-progress, owner: agent, agent: developer }\n\
             - { id: adversarial-review, owner: agent, agent: adversarial-review }\n\
             - { id: review, owner: user }\n\
             - { id: done, owner: user }\n",
        )
        .unwrap();
        for (id, column, workspace) in [
            ("t-gate", "adversarial-review", "alpha"),
            ("t-queued", "review", "beta"),
        ] {
            let now = chrono::Utc::now();
            let issue = shelbi_core::Issue {
                id: id.into(),
                title: id.into(),
                column: Column::from_status_id(column),
                priority: 0,
                assigned_to: Some(workspace.into()),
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
            };
            shelbi_state::save_task("demo", &issue, "").unwrap();
        }

        let model = read_sidebar_model("demo").expect("a sidebar for the project");
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);

        let row = |name: &str| model.workspaces.iter().find(|w| w.name == name).unwrap();
        assert_eq!(row("alpha").current_task.as_deref(), Some("t-gate"));
        assert_eq!(row("beta").current_task, None);
    }

    /// The status file's state picks the row's badge: a worker parked on its
    /// own job reads Waiting (`⋯`), one that needs the user the `?`.
    #[test]
    fn a_waiting_status_shows_the_waiting_badge() {
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-sidebar-waiting-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(home.join("projects/demo")).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        let badge_for = |state| {
            let now = chrono::Utc::now();
            shelbi_state::save_workspace_status(
                "demo",
                &shelbi_state::WorkspaceStatus {
                    workspace: "alpha".into(),
                    current_task: Some("t1".into()),
                    state,
                    last_transition: now,
                    last_seen: now,
                    agent_session: None,
                    pause: None,
                },
            )
            .unwrap();
            derive_workspace_badge("demo", "alpha", Some("t1"))
        };
        let waiting = badge_for(WorkspaceState::Waiting);
        let question = badge_for(WorkspaceState::AwaitingInput);
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);

        assert_eq!(waiting, WorkspaceBadge::Waiting);
        assert_eq!(waiting.glyph(), "⋯");
        assert_eq!(question, WorkspaceBadge::AwaitingInput);
        assert_eq!(question.glyph(), "?");
    }

    /// The orchestrator row carries an event-delivery stall, but a supervisor
    /// failure (a dead orchestrator) wins the row while both hold.
    #[test]
    fn the_orchestrator_row_shows_an_event_stall_under_a_supervisor_failure() {
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-sidebar-stall-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(home.join("projects/demo")).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        let status = || read_sidebar_model("demo").and_then(|m| m.orchestrator_status);
        let healthy = status();
        shelbi_state::write_orchestrator_event_stall("demo", "event delivery stalled: 2 batch(es)")
            .unwrap();
        let stalled = status();
        shelbi_state::write_orchestrator_supervision_status("demo", "supervisor gave up: x").unwrap();
        let both = status();
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);

        assert_eq!(healthy, None);
        assert_eq!(stalled.as_deref(), Some("event delivery stalled: 2 batch(es)"));
        assert_eq!(both.as_deref(), Some("supervisor gave up: x"));
    }

    /// A waiting row names the running jobs its worker started for its task;
    /// the orchestrator's jobs and another workspace's never count.
    #[test]
    fn a_waiting_row_names_its_own_running_jobs() {
        use shelbi_state::awareness::{add_job, remove_job, JobKind, JobStarter, NewJob};
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-sidebar-waiting-on-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(home.join("projects/demo")).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        let job = |by: Option<(&str, &str)>, label: &str| NewJob {
            kind: JobKind::Pid,
            target: "1".into(),
            label: Some(label.into()),
            estimate: None,
            started_by: by.map(|(ws, task)| JobStarter {
                workspace: ws.into(),
                agent: Some("developer".into()),
                task: Some(task.into()),
            }),
            started_in: None,
        };
        let nothing = waiting_on("demo", "alpha", Some("t1"));
        add_job("demo", job(None, "orchestrator checks")).unwrap();
        add_job("demo", job(Some(("beta", "t1")), "beta checks")).unwrap();
        let others_only = waiting_on("demo", "alpha", Some("t1"));
        let mine = add_job("demo", job(Some(("alpha", "t1")), "alpha checks")).unwrap();
        let one = waiting_on("demo", "alpha", Some("t1"));
        remove_job("demo", &mine.id).unwrap();
        let done = waiting_on("demo", "alpha", Some("t1"));
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);

        assert_eq!(nothing, None);
        assert_eq!(others_only, None);
        assert_eq!(one, Some(format!("job {} · alpha checks", mine.id)));
        assert_eq!(done, None);
    }

    /// The sidebar counts the project's running jobs, whoever started them
    /// and of either kind: none, one, several, and one fewer once a job
    /// finishes. Another project's jobs never count.
    #[test]
    fn the_sidebar_counts_the_projects_running_jobs() {
        use shelbi_state::awareness::{add_job, remove_job, JobKind, JobPlace, JobStarter, NewJob};
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-sidebar-active-jobs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(home.join("projects/demo")).unwrap();
        std::fs::create_dir_all(home.join("projects/other")).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        let job = |kind: JobKind, by: Option<&str>| NewJob {
            kind,
            target: "1".into(),
            label: None,
            estimate: None,
            started_by: by.map(|ws| JobStarter {
                workspace: ws.into(),
                agent: Some("developer".into()),
                task: Some("t1".into()),
            }),
            started_in: by.is_none().then_some(JobPlace::Orchestrator),
        };
        let count = |project: &str| read_sidebar_model(project).map(|m| m.active_jobs);
        let listed = |project: &str| {
            let jobs = read_sidebar_model(project).unwrap().running_jobs;
            jobs.into_iter().map(|j| (j.id, j.label, j.started_by, j.started_in)).collect::<Vec<_>>()
        };
        let none = count("demo");
        let first = add_job("demo", job(JobKind::Pid, None)).unwrap();
        let one = count("demo");
        add_job("demo", job(JobKind::Command, Some("alpha"))).unwrap();
        add_job("demo", job(JobKind::Pid, Some("beta"))).unwrap();
        // The same workspace name in another project.
        let theirs = NewJob { label: Some("their\nbuild".into()), ..job(JobKind::Pid, Some("alpha")) };
        add_job("other", theirs).unwrap();
        let several = count("demo");
        let (ours, theirs) = (listed("demo"), listed("other"));
        remove_job("demo", &first.id).unwrap();
        let after_one_finished = count("demo");
        let other = count("other");
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);

        assert_eq!(none, Some(0));
        assert_eq!(one, Some(1));
        assert_eq!(several, Some(3), "the other project's job doesn't count");
        assert_eq!(after_one_finished, Some(2));
        assert_eq!(other, Some(1));
        let starters: Vec<_> = ours
            .iter()
            .map(|(_, _, by, place)| (by.as_ref().map(|by| (by.workspace.as_str(), by.task.as_deref())), place.as_ref()))
            .collect();
        assert_eq!(
            starters,
            [
                (None, Some(&JobPlace::Orchestrator)),
                (Some(("alpha", Some("t1"))), None),
                (Some(("beta", Some("t1"))), None)
            ],
            "oldest first, each with who started it, and for which task"
        );
        assert_eq!(ours[0].0, first.id);
        assert_eq!(ours[0].1, first.display_label(), "a job with no label says what it is");
        assert_eq!(theirs.len(), 1, "{theirs:?}");
        assert_eq!(theirs[0].1, "their build");
        assert_eq!(theirs[0].2.as_ref().map(|by| by.workspace.as_str()), Some("alpha"));
    }

    /// A paused slot whose runner reported why (an OpenCode pane on its
    /// provider's free limit) carries the reason in words; a report for
    /// another task, or one that isn't a pause, carries none.
    #[test]
    fn a_runner_reported_pause_names_its_reason() {
        use shelbi_state::{RunnerState, RunnerStateReport};
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-sidebar-pause-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(home.join("projects/demo")).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        let reason_for = |state, reason: &str, task: &str, until: bool| {
            shelbi_state::write_runner_state(
                "demo",
                "alpha",
                &RunnerStateReport {
                    state,
                    reason: Some(reason.into()),
                    until: until.then(chrono::Utc::now),
                    task: Some(task.into()),
                    at: chrono::Utc::now(),
                },
            )
            .unwrap();
            paused_display("demo", "alpha", Some("t1"))
        };
        let free = reason_for(RunnerState::Paused, "provider.free-limit", "t1", false);
        let retry = reason_for(RunnerState::Paused, "provider.internal", "t1", true);
        let rate = reason_for(RunnerState::Paused, "provider.rate-limit", "t1", true);
        let other_task = reason_for(RunnerState::Paused, "provider.free-limit", "t0", false);
        let blocked = reason_for(RunnerState::Blocked, "permission", "t1", false);
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);

        // A stop at the provider's limit raises the hand; a retry the runner
        // makes by itself stays the pause glyph.
        assert_eq!(free.0, WorkspaceBadge::LimitReached);
        assert_eq!(free.1.as_deref(), Some("Free limit"));
        assert_eq!(retry.0, WorkspaceBadge::Paused);
        assert_eq!(retry.1.as_deref(), Some("Retrying"));
        assert_eq!(rate.0, WorkspaceBadge::Paused);
        assert_eq!(rate.1.as_deref(), Some("Rate limited"));
        // A report that isn't this task's pause falls through to the
        // poller's own record: a limit, unnamed (no detail on file here).
        for other in [other_task, blocked] {
            assert_eq!(other.0, WorkspaceBadge::LimitReached);
            assert_eq!(other.1.as_deref(), Some("Usage limit"));
        }
    }

    /// A Claude pane the poller recorded paused on its weekly limit reads as
    /// a raised hand naming the limit and when it resumes, with the reset's
    /// timezone in the tooltip; the task stays on the row.
    #[test]
    fn a_weekly_limit_pause_reads_as_a_raised_hand_with_its_reset() {
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-sidebar-limit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(home.join("projects/demo")).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        let now = chrono::Utc::now();
        let mut status = shelbi_state::WorkspaceStatus {
            workspace: "alpha".into(),
            current_task: Some("t1".into()),
            state: WorkspaceState::Paused,
            last_transition: now,
            last_seen: now,
            agent_session: None,
            pause: Some(shelbi_state::PauseDetail {
                limit: Some("weekly".into()),
                resets: Some("11pm (America/New_York)".into()),
                continues_automatically: true,
            }),
        };
        shelbi_state::save_workspace_status("demo", &status).unwrap();
        let badge = derive_workspace_badge("demo", "alpha", Some("t1"));
        let limited = paused_display("demo", "alpha", Some("t1"));
        // The pause is reread from disk, so a refresh or a reconnecting
        // client shows the same thing.
        let reread = shelbi_state::load_workspace_status("demo", "alpha").unwrap().unwrap();
        // Resumed: the poller saves the next state without the detail.
        status.state = WorkspaceState::Working;
        status.pause = None;
        shelbi_state::save_workspace_status("demo", &status).unwrap();
        let resumed = derive_workspace_badge("demo", "alpha", Some("t1"));
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);

        assert_eq!(badge, WorkspaceBadge::Paused);
        assert_eq!(limited.0, WorkspaceBadge::LimitReached);
        assert_eq!(limited.1.as_deref(), Some("Weekly limit · resumes 11pm"));
        assert_eq!(
            limited.2.as_deref(),
            Some("Stopped at its weekly limit. Continues automatically at 11pm (America/New_York).")
        );
        assert_eq!(reread.pause.unwrap().limit.as_deref(), Some("weekly"));
        assert_eq!(resumed, WorkspaceBadge::Working);
    }

    /// One the hub can't poll doesn't go on showing what was last known.
    #[test]
    fn a_workspace_that_is_not_polled_says_so_instead_of_its_last_state() {
        use shelbi_state::poll_stalls::{save_poll_stalls, PollStall};
        let _home = crate::test_lock::isolated_home();
        let projects = shelbi_state::shelbi_home().unwrap().join("projects");
        std::fs::create_dir_all(&projects).unwrap();
        std::fs::write(
            projects.join("demo.yaml"),
            "name: demo\nrepo: https://example.com/demo.git\ndefault_branch: main\n\
             machines:\n  - name: hub\n    kind: local\n    work_dir: /tmp/demo\n\
             orchestrator:\n  runner: claude\n\
             agent_runners:\n  claude:\n    command: claude\n\
             workspaces:\n  - name: alpha\n    machine: hub\n    runner: claude\n\
             \x20 - name: bravo\n    machine: hub\n    runner: claude\n",
        )
        .unwrap();
        let since = chrono::Utc::now() - chrono::Duration::minutes(7);
        let stall = PollStall { machine: "hub".into(), since };
        save_poll_stalls("demo", &[("alpha".to_string(), stall)].into()).unwrap();
        let rows = load_workspaces("demo", &[]).unwrap();
        assert_eq!(rows[0].badge, WorkspaceBadge::Unknown);
        assert_eq!(rows[0].right_label(), "No update 7m");
        assert_eq!(
            rows[0].state_detail().as_deref(),
            Some("No update from hub for 7m, so what it's doing isn't known.")
        );
        assert_ne!(rows[1].badge, WorkspaceBadge::Unknown);
    }

    #[test]
    fn read_config_skeleton_lists_declared_workspaces_awaiting_state() {
        let _g = crate::test_lock::acquire();
        let home = std::env::temp_dir().join(format!(
            "shelbi-skeleton-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(home.join("projects")).unwrap();
        std::fs::write(
            home.join("projects/demo.yaml"),
            "name: demo\ndisplay_name: Demo Board\nrepo: ''\ndefault_branch: main\n\
             orchestrator:\n  runner: claude\nagent_runners:\n  claude:\n    command: claude\n    flags: []\n\
             machines:\n- name: hub\n  kind: local\n  work_dir: /tmp/demo\n\
             - name: devbox\n  kind: ssh\n  host: devbox.local\n  work_dir: /work/demo\n\
             workspaces:\n- name: review\n  machine: hub\n  tags: [review]\n\
             - name: alpha\n  machine: hub\n- name: delta\n  machine: devbox\n",
        )
        .unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let model = read_config_skeleton("demo").expect("a skeleton from config");
        let missing = read_config_skeleton("nope");
        std::env::remove_var("SHELBI_HOME");

        assert_eq!(model.project_label, "Demo Board");
        let rows: Vec<_> = model
            .workspaces
            .iter()
            .map(|w| (w.name.as_str(), w.machine.as_str(), w.is_remote))
            .collect();
        assert_eq!(
            rows,
            [("alpha", "hub", false), ("delta", "devbox", true)],
            "declared dev workspaces, review slot excluded"
        );
        assert!(model
            .workspaces
            .iter()
            .all(|w| w.badge == WorkspaceBadge::Loading && w.agent.is_none()));
        assert!(!model.board_loading, "the rows themselves carry the loading state");
        assert!(missing.is_none(), "an unknown project falls back to the bare skeleton");
    }
}
