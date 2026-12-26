//! `shelbi workspace <subcommand>` — manage the project's declared workspace
//! pool. Workspaces are durable slots (one worktree each); tasks come and go.
//! See [`shelbi_orchestrator::workspace`] for the lifecycle primitives.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};

use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use clap::Subcommand;
use shelbi_core::{Column, Host, IntegrationMode, Issue, WorkspaceSpec};
use shelbi_orchestrator::machine::tailnet_failure;
use shelbi_orchestrator::pool_admin::{self, PoolError};
use shelbi_orchestrator::session_backend::KillReason;
use shelbi_orchestrator::workspace as orch_workspace;
use shelbi_ssh::failure::classify_failure;
use shelbi_state::tailnet::{self, FailedPart, Failure, MachineState, Offline};
use shelbi_state::WorkspaceStatus;

use super::require_project;

/// Default agent name surfaced for any in-progress task whose frontmatter
/// doesn't pin an explicit `agent:` (the long-term plan threads this
/// through the task status; until then "developer" matches the only
/// task-running agent the scaffold materializes).
const DEFAULT_TASK_AGENT: &str = "developer";

/// Idle-row placeholder for the AGENT column. Plain text (no glyph) so the
/// column reads cleanly in a non-fancy terminal.
const IDLE_AGENT_CELL: &str = "-";

/// Exit code for `shelbi workspace add` when it refuses to touch a
/// user-authored `.claude/settings.local.json`. Distinct from the generic
/// failure code (1) so the orchestrator (or a script) can tell "merge these
/// hooks and re-run" apart from any other error.
pub const SETTINGS_MERGE_REQUIRED_EXIT: i32 = 3;

#[derive(Debug, Subcommand)]
pub enum WorkspaceCmd {
    /// Add a workspace to the project's pool on the local machine and
    /// materialize its worktree (wiring Shelbi's Claude hooks into
    /// `.claude/settings.local.json`). Refuses a name that already exists or
    /// slug-collides with an existing workspace.
    ///
    /// `--tag review` makes it a review slot: dev dispatch skips it, and a
    /// handed-off branch is loaded onto it for you to inspect. A review slot
    /// added without `--slot` is given a free dev-server port (4310 and up).
    Add {
        /// Name for the new workspace (task-id character set: lowercase
        /// letters, digits, `-`, `_`).
        name: String,
        /// Machine to place the workspace on. Defaults to the local hub.
        #[arg(long)]
        machine: Option<String>,
        /// Tag the workspace (repeatable), e.g. `--tag review` for a review
        /// slot. Written as the entry's `tags:`.
        #[arg(long = "tag", value_name = "TAG")]
        tags: Vec<String>,
        /// The workspace's slot, `$SLOT` to workflow commands. On a review
        /// slot it is the dev-server port. Omitted: a review slot gets a free
        /// port, any other workspace its position on the machine.
        #[arg(long)]
        slot: Option<u32>,
        /// Retired: a workspace no longer selects a runner — the dispatched
        /// agent owns runner/model resolution. Accepted-and-ignored so an
        /// existing script keeps working; will be removed in a later release.
        #[arg(long, hide = true)]
        runner: Option<String>,
    },
    /// Remove a workspace from the pool and tear down its worktree + pane.
    /// Refuses a workspace with an active task, or whose worktree holds
    /// uncommitted or unpushed work, unless `--force`.
    Rm {
        name: String,
        /// Remove even if the workspace holds an in-progress/review task or
        /// its worktree holds uncommitted or unpushed work.
        #[arg(long)]
        force: bool,
    },
    /// List declared workspaces with their host, currently loaded agent (or
    /// `-` when idle), integration tier, and state
    /// (`idle` / `in_progress: <task-id>`).
    List,
    /// Kill a workspace's tmux pane. Releases the workspace's in-flight task back
    /// to `todo` (unassigned) so the board doesn't show an orphaned
    /// in_progress card; pass `--keep-task` to leave the task in place.
    Stop {
        name: String,
        /// Leave the in-flight task in `in_progress` with `assigned_to`
        /// pointing at this workspace. Use when you're about to restart the
        /// workspace on the same task and don't want the card to move.
        #[arg(long)]
        keep_task: bool,
    },
    /// Show observed workspace state from the hub-side poller. Reads
    /// `~/.shelbi/projects/<project>/workspaces/<name>/status.yaml` files, no tmux probing.
    /// With NAME, prints a single row + the raw status.yaml.
    Status {
        /// Workspace to inspect. Omit to show every declared workspace.
        name: Option<String>,
    },
}

pub fn run(project_opt: Option<String>, cmd: WorkspaceCmd) -> Result<()> {
    let project = require_project(project_opt)?;
    // Version gate: `add`/`rm`/`stop` mutate board/config state; the views
    // warn and proceed.
    match &cmd {
        WorkspaceCmd::List | WorkspaceCmd::Status { .. } => super::hub_version::warn_on_mismatch(),
        _ => super::hub_version::ensure_daemon_matches_for_mutation()?,
    }
    match cmd {
        WorkspaceCmd::Add {
            name,
            machine,
            tags,
            slot,
            runner,
        } => {
            if runner.is_some() {
                eprintln!(
                    "shelbi: --runner is retired and ignored — a workspace no longer selects a \
                     runner; the dispatched agent owns runner/model resolution"
                );
            }
            let req = pool_admin::AddWorkspace {
                name,
                machine,
                tags,
                slot,
            };
            add(&project, req)
        }
        WorkspaceCmd::Rm { name, force } => rm(&project, &name, force),
        WorkspaceCmd::List => list(&project),
        WorkspaceCmd::Stop { name, keep_task } => stop(&project, &name, keep_task),
        WorkspaceCmd::Status { name } => status(&project, name.as_deref()),
    }
}

/// `shelbi workspace add <name>` — append a workspace to the pool on the local
/// machine, materialize its worktree, and wire Shelbi's Claude hooks into
/// `.claude/settings.local.json`. The lifecycle lives in
/// [`pool_admin::add_workspace`], shared with the desktop.
///
/// The worktree is materialized and wired BEFORE the pool entry is persisted.
/// That's what makes the user-authored-settings merge flow work: on
/// [`PoolError::HooksMergeRequired`] the command exits with
/// [`SETTINGS_MERGE_REQUIRED_EXIT`] without having added the name, so when the
/// orchestrator merges the hooks and re-runs `workspace add <name>`, the
/// name-collision guard doesn't refuse the re-run.
///
/// A review-tagged workspace added without a slot is given a free dev-server
/// port first ([`pool_admin::with_review_port`]).
fn add(project: &str, req: pool_admin::AddWorkspace) -> Result<()> {
    let req = pool_admin::with_review_port(project, req).map_err(|e| anyhow!(e))?;
    let name = req.name.as_str();
    match pool_admin::add_workspace(project, &req) {
        Ok(added) => {
            if added.hooks == pool_admin::HooksOutcome::SelfHealed {
                eprintln!("{}", orch_workspace::settings_selfheal_notice(name));
            }
            println!("{}", added_line(&added.workspace));
            Ok(())
        }
        Err(PoolError::HooksMergeRequired { message, .. }) => {
            // A user-authored settings.local.json whose shape Shelbi can't
            // safely self-heal. Print the structured, orchestrator-addressed
            // message and exit with a DISTINCT status; the pool entry wasn't
            // persisted.
            eprintln!("{message}");
            std::process::exit(SETTINGS_MERGE_REQUIRED_EXIT);
        }
        Err(e) => Err(anyhow!(e)),
    }
}

/// The confirmation `workspace add` prints: the name and machine, plus the
/// tags and explicit slot when it has them.
fn added_line(w: &WorkspaceSpec) -> String {
    let mut details = format!("machine {}", w.machine);
    if !w.tags.is_empty() {
        details.push_str(&format!(", tags {}", w.tags.join(", ")));
    }
    if let Some(slot) = w.slot {
        details.push_str(&format!(", slot {slot}"));
    }
    format!("✓ added workspace `{}` ({details})", w.name)
}

/// `shelbi workspace rm <name>` — remove a workspace from the pool and tear
/// down its worktree + pane ([`pool_admin::remove_workspace`]). Refuses a
/// workspace holding an active (in-progress/review) task, or whose worktree
/// holds uncommitted or unpushed work, unless `--force`.
fn rm(project: &str, name: &str, force: bool) -> Result<()> {
    let req = pool_admin::RemoveWorkspace {
        name: name.to_string(),
        expected: None,
        force,
    };
    match pool_admin::remove_workspace(project, &req) {
        Ok(removed) => {
            for warning in &removed.warnings {
                eprintln!("warning: {warning}");
            }
            println!("✓ removed workspace `{name}`");
            Ok(())
        }
        Err(PoolError::ActiveTask { task, .. }) => Err(anyhow!(
            "workspace `{name}` has an active task `{task}` — release it \
             (`shelbi workspace stop {name}`) or pass --force"
        )),
        Err(PoolError::Unsafe(reason)) if !force => Err(anyhow!("{reason} (or pass --force)")),
        Err(e) => Err(anyhow!(e)),
    }
}

fn list(project: &str) -> Result<()> {
    print_workspaces(project)
}

/// The workspace-pool rendering used by both `shelbi workspace list` and
/// the `## Workspaces` section of `shelbi status --full`. Extracted so
/// the bootstrap snapshot reuses the exact table shape callers already
/// depend on.
pub(crate) fn print_workspaces(project: &str) -> Result<()> {
    let p = shelbi_state::load_project(project).map_err(|e| anyhow!(e))?;
    if p.workspaces.is_empty() {
        println!(
            "(no workspaces declared in {project} — add a `workspaces:` block to the project YAML)"
        );
        return Ok(());
    }

    // One read of the daemon-owned `board-index.json` (§5) with owners resolved
    // from the assignment overlay, never a backend sweep from this CLI.
    let occupancy = shelbi_state::BoardOccupancy::read(&p).map_err(|e| anyhow!(e))?;

    // Surfaces every card working on the workspace, an agent-owned gate as much
    // as an in-progress one. There should normally be at most one, but if
    // shelbi's state diverged we print all of them in the STATE cell so the user
    // sees the mess.
    let assigned: Vec<&Issue> = occupancy.working().map(|tf| &tf.task).collect();

    // A `review`-tagged slot holds a handoff task while it serves the branch for
    // inspection. Without this it looks like a live pane no active task points
    // at and gets mislabeled `orphaned session`. Map each review slot to the task
    // it's serving so `list` renders it as `review: <id>` (and the probe skips it).
    let review: Vec<shelbi_state::IssueFile> = occupancy.serving().cloned().collect();
    let review_by_ws = review_assignments(&p, &review);

    let offline = tailnet::offline_machines(&p);
    let (occupied, diagnoses) = occupied_idle_workspaces(&p, &assigned, &review_by_ws, &offline)?;
    let modes = workspace_integration_modes(&p);
    for line in
        render_list_with_occupied(&p.workspaces, &assigned, &review_by_ws, &occupied, &modes, &offline)?
    {
        println!("{line}");
    }
    for line in diagnoses {
        println!("\n{line}");
    }

    print_not_polled(project, None);

    // Cutover: call out workspaces still pending the tmux→session migration, so
    // the user can see why dispatch to them is paused. Only surfaced when
    // something is actually pending, so the table is unchanged for a
    // fully-migrated install.
    {
        if let Ok(states) = shelbi_state::all_workspace_migration_states(project) {
            let pending: Vec<&str> = p
                .workspaces
                .iter()
                .filter(|w| {
                    matches!(
                        states.get(&w.name),
                        Some(shelbi_state::MigrationState::Pending)
                    )
                })
                .map(|w| w.name.as_str())
                .collect();
            if !pending.is_empty() {
                println!(
                    "\nmigration pending: {} — dispatch paused until each workspace's \
                     previous-runtime tmux session is confirmed gone (reopen the project \
                     to re-run migration)",
                    pending.join(", ")
                );
            }
        }
    }
    Ok(())
}

/// Map each `review`-tagged workspace to the review-column task currently
/// assigned to it (`workspace name -> task id`). A review slot serving a
/// handoff task is legitimately occupied — not an orphaned session — so both
/// the probe ([`occupied_idle_workspaces`]) and the renderer
/// ([`render_list_with_occupied`]) consult this to treat it as busy.
fn review_assignments(
    project: &shelbi_core::Project,
    review: &[shelbi_state::IssueFile],
) -> BTreeMap<String, String> {
    review
        .iter()
        .filter_map(|tf| {
            let ws = tf.task.assigned_to.as_deref()?;
            let spec = project.workspace(ws)?;
            project
                .effective_tags(spec)
                .contains("review")
                .then(|| (ws.to_string(), tf.task.id.clone()))
        })
        .collect()
}

/// The integration transport tier for each declared workspace, keyed by
/// workspace name. Workspace agents don't run the native Codex bridge; their
/// tier is decided by whether Shelbi can push/verify against the runner —
/// Claude Code and Codex panes get the verified tmux-submission + OSC-hook
/// contract (`conventional`), anything Shelbi can only poll is `degraded`.
fn workspace_integration_modes(
    project: &shelbi_core::Project,
) -> BTreeMap<String, IntegrationMode> {
    // A workspace no longer selects a runner; its integration tier follows the
    // project's baseline runner (uniform-fleet assumption).
    let mode = project
        .default_runner_spec()
        .map(|runner| workspace_integration_mode(&runner.command))
        .unwrap_or(IntegrationMode::Degraded);
    project
        .workspaces
        .iter()
        .map(|workspace| (workspace.name.clone(), mode))
        .collect()
}

/// Classify a workspace runner command into its integration tier. A runner
/// Shelbi knows how to wake with verified submission and read OSC pane-title
/// markers from (Claude Code, Codex, OpenCode) is `conventional`; an unrecognized runner
/// is `degraded` (polling contract only).
fn workspace_integration_mode(runner_command: &str) -> IntegrationMode {
    match shelbi_agent::RunnerAdapter::for_command(runner_command).kind() {
        shelbi_core::RunnerKind::Claude
        | shelbi_core::RunnerKind::Codex
        | shelbi_core::RunnerKind::OpenCode => IntegrationMode::Conventional,
        shelbi_core::RunnerKind::Grok
        | shelbi_core::RunnerKind::Antigravity
        | shelbi_core::RunnerKind::Pi
        | shelbi_core::RunnerKind::Generic => IntegrationMode::Degraded,
    }
}

/// Why an idle workspace's STATE cell isn't the plain `idle` token. A
/// **user shell** is the sidebar's click-an-idle-workspace pane
/// (deliberate, user-occupied, not dispatchable — `shelbi task start`
/// refuses it); an **orphaned session** is any other leftover allocation
/// (e.g. an agent pane whose task was moved away), which dispatch will
/// reset as before; **offline** means Tailscale says its machine is, so it
/// wasn't probed; **unreachable** means the workspace's machine couldn't
/// be probed (timeout or transport failure) and carries the one-line
/// reason to render.
#[derive(Debug, Clone, PartialEq, Eq)]
enum OccupiedKind {
    UserShell,
    Orphaned,
    /// The machine's name, and what is known about it.
    Offline(String, Offline),
    Unreachable(String),
}

impl OccupiedKind {
    fn state_cell(&self) -> String {
        match self {
            OccupiedKind::UserShell => "occupied (user shell)".to_string(),
            OccupiedKind::Orphaned => "orphaned session".to_string(),
            OccupiedKind::Offline(machine, offline) => match offline.detail(Utc::now()) {
                Some(why) if offline.expired => format!("offline ({machine}: {why})"),
                Some(seen) => format!("offline ({machine} {seen})"),
                None => format!("offline ({machine})"),
            },
            OccupiedKind::Unreachable(reason) => format!("unreachable ({reason})"),
        }
    }
}

/// What a failed probe of `machine` means: offline if Tailscale says so by now,
/// else unreachable for `reason`, which also says when Tailscale has it online.
fn probe_failed(machine: &shelbi_core::Machine, reason: String) -> OccupiedKind {
    let failure = Failure { part: FailedPart::Shelbi, line: None, approval: None };
    match tailnet::host_state(&machine.host(), Some(failure)) {
        Some(MachineState::Offline(offline)) => OccupiedKind::Offline(machine.name.clone(), offline),
        Some(MachineState::Unreachable(it)) if it.online => {
            let reason = match machine.host() {
                Host::Ssh { host } => reason.replacen(&format!("relay to `{host}`: "), "relay: ", 1),
                Host::Local => reason,
            };
            OccupiedKind::Unreachable(format!("{} is online; {reason}", machine.name))
        }
        _ => OccupiedKind::Unreachable(reason),
    }
}

/// What a recent `tailscale ping` adds to `machine` failing for `reason`. It
/// only looks at the last result: a listing never pings.
fn last_diagnosis(machine: &shelbi_core::Machine, reason: &str) -> Option<String> {
    let Host::Ssh { host } = machine.host() else { return None };
    let said = reason.strip_prefix(&format!("relay to `{host}`: ")).unwrap_or(reason);
    tailnet::last_diagnosis(&host, &machine.name, &tailnet_failure(&classify_failure(None, said)))
}

/// The workspaces with no work on them that aren't just idle, and what there is
/// to add below the table about the machines that can't be reached.
fn occupied_idle_workspaces(
    project: &shelbi_core::Project,
    in_progress: &[&Issue],
    review_by_ws: &BTreeMap<String, String>,
    offline: &BTreeMap<String, Offline>,
) -> Result<(BTreeMap<String, OccupiedKind>, Vec<String>)> {
    // A slot assigned an in-progress task OR serving a review-column task is
    // already accounted for by the renderer (`in_progress: <id>` / `review:
    // <id>`) — skip it here so a live review pane is never probed into an
    // `orphaned session` verdict, and so we don't burn a probe deadline on it.
    let assigned: BTreeSet<&str> = in_progress
        .iter()
        .filter_map(|t| t.assigned_to.as_deref())
        .chain(review_by_ws.keys().map(|s| s.as_str()))
        .collect();
    let deadline = orch_workspace::probe_deadline();
    // One unreachable verdict per *machine*, not per workspace: once a
    // machine's probe times out or fails, its remaining workspaces inherit
    // the verdict without burning another deadline each — that's what keeps
    // `workspace list` bounded (~one deadline per dead machine) instead of
    // deadline × workspaces.
    let mut machine_down: BTreeMap<String, OccupiedKind> = BTreeMap::new();
    let mut occupied = BTreeMap::new();
    let mut diagnoses = Vec::new();
    for workspace in &project.workspaces {
        if assigned.contains(workspace.name.as_str()) {
            continue;
        }
        if let Some(down) = machine_down.get(&workspace.machine) {
            occupied.insert(workspace.name.clone(), down.clone());
            continue;
        }
        if let Some(it) = offline.get(&workspace.machine) {
            let kind = OccupiedKind::Offline(workspace.machine.clone(), *it);
            occupied.insert(workspace.name.clone(), kind);
            continue;
        }
        let machine = project.machine(&workspace.machine).ok_or_else(|| {
            anyhow!(
                "workspace `{}` references unknown machine `{}`",
                workspace.name,
                workspace.machine
            )
        })?;
        let host = machine.host();
        let addr =
            orch_workspace::workspace_target(project, workspace).map_err(|e| anyhow!(e))?;
        let probe = orch_workspace::probe_workspace_slot(&host, &addr, deadline);
        if let (Host::Ssh { host }, false) =
            (&host, matches!(probe, orch_workspace::SlotProbe::Unreachable { .. }))
        {
            tailnet::note_answer(host);
        }
        match probe {
            orch_workspace::SlotProbe::Dead => {}
            orch_workspace::SlotProbe::Alive { user_shell } => {
                let kind = if user_shell {
                    OccupiedKind::UserShell
                } else {
                    OccupiedKind::Orphaned
                };
                occupied.insert(workspace.name.clone(), kind);
            }
            orch_workspace::SlotProbe::Unreachable { reason } => {
                diagnoses.extend(last_diagnosis(machine, &reason));
                let kind = probe_failed(machine, reason);
                machine_down.insert(workspace.machine.clone(), kind.clone());
                occupied.insert(workspace.name.clone(), kind);
            }
        }
    }
    Ok((occupied, diagnoses))
}

/// Render the `shelbi workspace list` table: a header row followed by one
/// row per workspace. Pure so the column rendering can be tested without
/// touching stdout. The caller has already filtered `in_progress` to
/// `Column::in_progress()` tasks — we still re-filter by `assigned_to` per
/// workspace.
///
/// Errors when a workspace references an undeclared machine: that's a
/// project YAML bug the user should fix, and surfacing it from `list` is
/// the same behavior as the old per-row `machine().ok_or_else(...)` path.
#[cfg(test)]
fn render_list(
    workspaces: &[WorkspaceSpec],
    in_progress: &[&Issue],
) -> Result<Vec<String>> {
    render_list_with_occupied(
        workspaces,
        in_progress,
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
        &BTreeMap::new(),
    )
}

fn render_list_with_occupied(
    workspaces: &[WorkspaceSpec],
    in_progress: &[&Issue],
    review_by_ws: &BTreeMap<String, String>,
    occupied_idle: &BTreeMap<String, OccupiedKind>,
    integration: &BTreeMap<String, IntegrationMode>,
    offline: &BTreeMap<String, Offline>,
) -> Result<Vec<String>> {
    let mut out = Vec::with_capacity(workspaces.len() + 1);
    out.push(format!(
        "{:<12} {:<8} {:<14} {:<13} {}",
        "NAME", "HOST", "AGENT", "INTEG", "STATE"
    ));
    for workspace in workspaces {
        // What a workspace with work on it adds while its machine is offline.
        let away = match offline.get(&workspace.machine) {
            Some(it) => {
                let detail = it.detail(Utc::now()).map(|d| format!(", {d}")).unwrap_or_default();
                format!(" ({} offline{detail})", workspace.machine)
            }
            None => String::new(),
        };
        let mine: Vec<&Issue> = in_progress
            .iter()
            .copied()
            .filter(|t| t.assigned_to.as_deref() == Some(workspace.name.as_str()))
            .collect();
        let (agent, state) = if mine.is_empty() {
            // A review slot serving a handoff task reads as `review: <id>`
            // (agent `review`), never `orphaned session` — its loaded task
            // just lives in the review column, not `in_progress`. Checked
            // before the occupied-idle probe so a live review pane is never
            // misclassified.
            if let Some(task_id) = review_by_ws.get(&workspace.name) {
                (
                    shelbi_state::REVIEW_AGENT.to_string(),
                    format!("review: {task_id}{away}"),
                )
            } else {
                let state = match occupied_idle.get(&workspace.name) {
                    Some(kind) => kind.state_cell(),
                    None => "idle".to_string(),
                };
                (IDLE_AGENT_CELL.to_string(), state)
            }
        } else {
            // `agent:` from the task frontmatter wins when present —
            // matches the same lookup the task-start path uses to load
            // agent instructions/skills. Multiple assignments shouldn't
            // happen but the first one's agent is the best we can render
            // in a single cell.
            let agent = mine[0]
                .param_str("agent")
                .unwrap_or(DEFAULT_TASK_AGENT)
                .to_string();
            let ids = mine
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            (agent, format!("in_progress: {ids}{away}"))
        };
        // Missing entry (the bare `render_list` helper passes an empty map)
        // defaults to `conventional` — the tier an ordinary Claude Code
        // workspace runs at.
        let integ = integration
            .get(&workspace.name)
            .copied()
            .unwrap_or(IntegrationMode::Conventional);
        out.push(format!(
            "{:<12} {:<8} {:<14} {:<13} {}",
            workspace.name, workspace.machine, agent, integ, state
        ));
    }
    Ok(out)
}

fn stop(project: &str, name: &str, keep_task: bool) -> Result<()> {
    let p = shelbi_state::load_project(project).map_err(|e| anyhow!(e))?;
    let workspace = p.workspace(name).ok_or_else(|| {
        anyhow!(
            "workspace `{name}` not declared in project `{project}` (known: {})",
            p.workspaces
                .iter()
                .map(|w| w.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    let machine = p.machine(&workspace.machine).ok_or_else(|| {
        anyhow!(
            "workspace references unknown machine `{}`",
            workspace.machine
        )
    })?;
    let host = machine.host();
    let addr = orch_workspace::workspace_target(&p, workspace).map_err(|e| anyhow!(e))?;

    // Release/park the task BEFORE killing the pane. The stranded-slot resume
    // only acts on a *dead* review pane whose task is still assigned on disk;
    // parking (unassign + marker) while the pane is still alive means no tick
    // can observe the (dead + assigned) state that would trigger a resume, so
    // there's no window for the churn loop. `--keep-task` skips this entirely
    // (a bare pane bounce that resume is meant to bring back).
    if !keep_task {
        let review_slot = p.effective_tags(workspace).contains("review");
        let report = release_workspace_issues(&p, name, review_slot).map_err(|e| {
            anyhow!(
                "{name} is still running: reading its issues failed, so nothing was \
                 released and its session was not stopped: {e}"
            )
        })?;
        report.print(name);
        if !report.failed.is_empty() {
            if !report.changed_any() {
                return Err(anyhow!(still_running_message(name, &report)));
            }
            // An issue already went back to todo (or left its review slot), so
            // the agent must not keep working on it: stop the session anyway,
            // then fail on the issues that could not be released.
            orch_workspace::kill_workspace_pane(
                project,
                &host,
                &addr,
                &workspace.name,
                KillReason::Stop,
            )
            .map_err(|e| anyhow!(e))?;
            println!("✓ {name} pane stopped");
            return Err(anyhow!(stopped_with_failures_message(name, &report)));
        }
    }

    let reason = if keep_task {
        KillReason::Bounce
    } else {
        KillReason::Stop
    };
    orch_workspace::kill_workspace_pane(project, &host, &addr, &workspace.name, reason)
        .map_err(|e| anyhow!(e))?;
    println!("✓ {name} pane stopped");
    Ok(())
}

/// What stopping a workspace did to the issues assigned to it.
#[derive(Debug, Default, PartialEq, Eq)]
struct Release {
    /// Review issues unloaded from a review slot (unassigned and parked).
    parked: Vec<String>,
    /// In-progress issues moved back to todo and unassigned.
    released: Vec<String>,
    /// Issues the board listed for this workspace that the live read showed
    /// somewhere else, with why. Left exactly as they are.
    left: Vec<(String, String)>,
    /// Issues that could not be checked or released, with the error.
    failed: Vec<(String, String)>,
}

impl Release {
    /// Whether any issue was changed: one released to todo or parked.
    fn changed_any(&self) -> bool {
        !self.parked.is_empty() || !self.released.is_empty()
    }

    fn print(&self, name: &str) {
        for id in &self.parked {
            println!("✓ {id} unloaded from review (parked — won't auto-reload)");
        }
        for id in &self.released {
            println!("✓ {id} released → todo (was assigned to {name})");
        }
        for (id, why) in &self.left {
            println!("· {id} left as it is: {why}");
        }
    }

    fn failure_lines(&self) -> String {
        self.failed
            .iter()
            .map(|(id, e)| format!("  {id}: {e}"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// The error for a stop that released nothing because an issue failed: the
/// session is left running, and the command says so.
fn still_running_message(name: &str, report: &Release) -> String {
    format!(
        "{name} is still running: releasing its issue failed, so its session was not stopped.\n\
         {}\n\
         Run `shelbi workspace stop {name}` again once the cause is fixed.",
        report.failure_lines()
    )
}

/// The error for a stop that released some issues and failed on others: the
/// session was stopped, and the failed issues may still name the workspace.
fn stopped_with_failures_message(name: &str, report: &Release) -> String {
    format!(
        "{name} was stopped, but releasing some of its issues failed; they may still \
         be assigned to {name}:\n{}",
        report.failure_lines()
    )
}

/// Release the issues assigned to `workspace_name` before its session stops:
/// on a review slot, park its review issue; on any slot, move its in-progress
/// issue back to todo.
///
/// The board only *proposes* the issues: the CLI's board (the daemon's
/// `board-index.json` on a tracker, with owners from the assignment overlay)
/// can lag, and the per-process `board-snapshot.json` the store's
/// `list_in_status` serves to a CLI one-shot can be days old. An issue that
/// merged since still reads as in progress there, and its assignment marker
/// still names the workspace that built it, so releasing from the list alone
/// once reopened a Done issue to todo. Each proposed issue is read live first
/// ([`release_from_board`]), and only one still in the expected column and
/// still assigned here is changed.
fn release_workspace_issues(
    project: &shelbi_core::Project,
    workspace_name: &str,
    review_slot: bool,
) -> Result<Release> {
    let mut board = super::read_open_board_for_cli(&project.name)?;
    shelbi_state::fold_assignment_overlay(&project.name, &project.issue_tracker, &mut board);
    let store = shelbi_state::issue_store_for(&project.name).map_err(|e| anyhow!(e))?;
    Ok(release_from_board(
        &project.name,
        store.as_ref(),
        &board,
        workspace_name,
        review_slot,
    ))
}

/// The core of [`release_workspace_issues`]: `board` names the candidates,
/// `store` is read live for each before anything is written.
///
/// A review slot's review issues are parked (unassigned and marked so neither
/// the auto-loader nor the stranded-slot resume re-grabs them); they stay in
/// review. In-progress issues go back to todo. The in-progress pass runs on a
/// review slot too, so a slot whose state diverged is reconciled rather than
/// left with a dangling card. There is normally at most one issue of either.
fn release_from_board(
    project: &str,
    store: &dyn shelbi_state::IssueStore,
    board: &[shelbi_state::IssueFile],
    workspace_name: &str,
    review_slot: bool,
) -> Release {
    let mine = |column: &Column| -> Vec<String> {
        board
            .iter()
            .filter(|tf| {
                tf.task.column == *column && tf.task.assigned_to.as_deref() == Some(workspace_name)
            })
            .map(|tf| tf.task.id.clone())
            .collect()
    };
    let mut out = Release::default();

    if review_slot {
        let review = Column::review();
        for id in mine(&review) {
            match still_held(store, &id, &review, workspace_name) {
                Err(e) => out.failed.push((id, e)),
                Ok(Some(why)) => out.left.push((id, why)),
                Ok(None) => match store.park_review(&id) {
                    Ok(_) => out.parked.push(id),
                    Err(e) => out.failed.push((id, e.to_string())),
                },
            }
        }
    }

    let in_progress = Column::in_progress();
    for id in mine(&in_progress) {
        match still_held(store, &id, &in_progress, workspace_name) {
            Err(e) => out.failed.push((id, e)),
            Ok(Some(why)) => out.left.push((id, why)),
            Ok(None) => {
                // Unassign + move-to-todo in one atomic locked write. A prior
                // unassign-then-move split could crash between the two writes
                // and strand the card unowned-but-still-in-progress, where the
                // owner-keyed recovery scan would never see it again (F18).
                match store.move_status_and_unassign(&id, &Column::todo(), "workspace:stop") {
                    Ok(moved) => {
                        if let Some(shelbi_state::StatusMove { from, to, workflow }) = moved {
                            if let Err(e) = shelbi_state::append_task_event(
                                project,
                                &id,
                                &workflow,
                                from,
                                to,
                                "workspace:stop",
                            ) {
                                eprintln!("warning: append_task_event failed: {e}");
                            }
                        }
                        out.released.push(id);
                    }
                    Err(e) => out.failed.push((id, e.to_string())),
                }
            }
        }
    }
    out
}

/// Read issue `id` live and say why it must be left alone, or `None` when it is
/// still in `column` and still assigned to `workspace_name`. `Err` when the
/// read fails: an issue whose status can't be confirmed is never written.
fn still_held(
    store: &dyn shelbi_state::IssueStore,
    id: &str,
    column: &Column,
    workspace_name: &str,
) -> std::result::Result<Option<String>, String> {
    let tf = match store.get(id) {
        Ok(Some(tf)) => tf,
        Ok(None) => return Ok(Some("it is no longer on the board".to_string())),
        Err(e) => return Err(format!("reading its current status failed: {e}")),
    };
    if tf.task.column != *column {
        return Ok(Some(format!("it is in {} now", tf.task.column.as_str())));
    }
    match tf.task.assigned_to.as_deref() {
        Some(owner) if owner == workspace_name => Ok(None),
        Some(owner) => Ok(Some(format!("it is assigned to {owner} now"))),
        None => Ok(Some(format!(
            "it is no longer assigned to {workspace_name}"
        ))),
    }
}

fn status(project: &str, name: Option<&str>) -> Result<()> {
    let p = shelbi_state::load_project(project).map_err(|e| anyhow!(e))?;

    if let Some(only) = name {
        if p.workspace(only).is_none() {
            return Err(anyhow!(
                "workspace `{only}` not declared in project `{project}` (known: {})",
                p.workspaces
                    .iter()
                    .map(|w| w.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        print_status_table(project, &[only.to_string()])?;
        print_not_polled(project, Some(only));
        println!();
        let path = shelbi_state::workspace_status_path(project, only).map_err(|e| anyhow!(e))?;
        if path.exists() {
            let yaml = fs::read_to_string(&path)
                .map_err(|e| anyhow!("reading {}: {e}", path.display()))?;
            println!("--- {}", path.display());
            print!("{yaml}");
            if !yaml.ends_with('\n') {
                println!();
            }
        } else {
            println!("(no status.yaml yet — workspace hasn't been polled)");
        }
        return Ok(());
    }

    if p.workspaces.is_empty() {
        println!("(no workspaces declared in {project})");
        return Ok(());
    }
    let names: Vec<String> = p.workspaces.iter().map(|w| w.name.clone()).collect();
    print_status_table(project, &names)?;
    print_not_polled(project, None);
    Ok(())
}

/// Say below a table which workspaces the hub hasn't been able to poll, so
/// what the table has for them may be out of date.
fn print_not_polled(project: &str, only: Option<&str>) {
    for line in not_polled_lines(project, only, Utc::now()) {
        println!("\n{line}");
    }
}

fn not_polled_lines(project: &str, only: Option<&str>, now: DateTime<Utc>) -> Vec<String> {
    shelbi_state::poll_stalls::poll_stalls(project)
        .iter()
        .filter(|(name, _)| only.is_none_or(|only| only == *name))
        .map(|(name, stall)| {
            let what = shelbi_app::view::no_update_sentence(&stall.machine, &stall.age(now));
            format!("{name}: {what}")
        })
        .collect()
}

fn print_status_table(project: &str, names: &[String]) -> Result<()> {
    let now = Utc::now();
    println!(
        "{:<12} {:<24} {:<14} {:<12} IN STATE",
        "WORKSPACE", "TASK", "STATE", "LAST SEEN"
    );
    for name in names {
        match shelbi_state::load_workspace_status(project, name) {
            Ok(Some(s)) => println!(
                "{:<12} {:<24} {:<14} {:<12} {}",
                s.workspace,
                task_cell(&s),
                s.state.as_str(),
                format_ago(now, s.last_seen),
                format_ago(now, s.last_transition),
            ),
            Ok(None) => println!("{:<12} {:<24} {:<14} {:<12} —", name, "—", "?", "never"),
            // A corrupt or unreadable status.yaml for one workspace must
            // not blank out the whole fleet table. Surface the failure on
            // its own row (and to stderr) and keep rendering the rest.
            Err(e) => {
                eprintln!("workspace status: reading status for `{name}`: {e}");
                println!(
                    "{:<12} {:<24} {:<14} {:<12} —",
                    name, "(unreadable)", "err", "?"
                );
            }
        }
    }
    Ok(())
}

fn task_cell(s: &WorkspaceStatus) -> String {
    s.current_task
        .clone()
        .unwrap_or_else(|| "(idle)".to_string())
}

/// Compact "12s" / "5m" / "2h" / "3d" style age. Floors at the unit
/// boundary so the output stays narrow for the table.
fn format_ago(now: DateTime<Utc>, then: DateTime<Utc>) -> String {
    let secs = (now - then).num_seconds();
    if secs < 0 {
        // Clock skew on a remote-written status file — show 0 rather
        // than a negative number that'd confuse the reader.
        return "0s".to_string();
    }
    let s = secs as u64;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m", s / 60)
    } else if s < 86_400 {
        format!("{}h", s / 3600)
    } else {
        format!("{}d", s / 86_400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::test_support::ENV_LOCK as TEST_LOCK;
    use std::path::PathBuf;

    #[derive(clap::Parser)]
    struct Cli {
        #[command(subcommand)]
        cmd: WorkspaceCmd,
    }

    fn parse_add(args: &[&str]) -> (String, Option<String>, Vec<String>, Option<u32>) {
        use clap::Parser;
        let argv = std::iter::once("workspace").chain(args.iter().copied());
        match Cli::try_parse_from(argv).unwrap().cmd {
            WorkspaceCmd::Add { name, machine, tags, slot, .. } => (name, machine, tags, slot),
            other => panic!("parsed as {other:?}"),
        }
    }

    #[test]
    fn a_workspace_that_is_not_polled_is_named_with_how_long() {
        use shelbi_state::poll_stalls::{save_poll_stalls, PollStall};
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = tempfile::tempdir().unwrap();
        let before = std::env::var_os("SHELBI_HOME");
        std::env::set_var("SHELBI_HOME", home.path());
        let now = Utc::now();
        let stall = PollStall { machine: "mac2".into(), since: now - chrono::Duration::minutes(7) };
        save_poll_stalls("demo", &[("india".to_string(), stall)].into()).unwrap();
        let all = not_polled_lines("demo", None, now);
        let other = not_polled_lines("demo", Some("juliet"), now);
        match before {
            Some(home) => std::env::set_var("SHELBI_HOME", home),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        assert_eq!(all, ["india: No update from mac2 for 7m, so what it's doing isn't known."]);
        assert!(other.is_empty());
    }

    #[test]
    fn add_takes_repeatable_tags_and_a_slot() {
        assert_eq!(
            parse_add(&["add", "review", "--tag", "review", "--tag", "gpu", "--slot", "4400"]),
            ("review".into(), None, vec!["review".into(), "gpu".into()], Some(4400))
        );
    }

    #[test]
    fn add_without_tags_parses_as_before() {
        assert_eq!(
            parse_add(&["add", "alpha", "--machine", "hub"]),
            ("alpha".into(), Some("hub".into()), Vec::new(), None)
        );
    }

    #[test]
    fn added_line_is_unchanged_for_a_plain_workspace_and_names_tags_and_slot() {
        let mut w = WorkspaceSpec {
            name: "alpha".into(),
            machine: "hub".into(),
            tags: Vec::new(),
            slot: None,
        };
        assert_eq!(added_line(&w), "✓ added workspace `alpha` (machine hub)");
        w.name = "review".into();
        w.tags = vec!["review".into()];
        w.slot = Some(4310);
        assert_eq!(
            added_line(&w),
            "✓ added workspace `review` (machine hub, tags review, slot 4310)"
        );
    }

    fn fresh_home() -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shelbi-cli-workspace-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    /// Register a minimal `p` project so board reads/writes routed through the
    /// `IssueStore` can resolve a (file-system) store. Kept off `fresh_home` so
    /// the `add`/`rm` layout tests still exercise project creation from scratch.
    fn register_project(home: &std::path::Path, name: &str) {
        let projects = home.join("projects");
        std::fs::create_dir_all(&projects).unwrap();
        std::fs::write(
            projects.join(format!("{name}.yaml")),
            format!(
                "name: {name}\n\
repo: /tmp/{name}\n\
default_branch: main\n\
orchestrator:\n\
\x20 runner: claude\n\
agent_runners:\n\
\x20 claude:\n\
\x20\x20\x20 command: claude\n\
\x20\x20\x20 flags: []\n\
machines:\n\
\x20 - name: local\n\
\x20\x20\x20 kind: local\n\
\x20\x20\x20 work_dir: /tmp/{name}\n\
workspaces: []\n"
            ),
        )
        .unwrap();
    }

    /// Register a `github`-backed project `name` with a dev slot `alpha` and a
    /// `review`-tagged slot `review-1`, so `print_workspaces` reads a remote
    /// board the daemon owns (`board-index.json`, never `gh`).
    fn register_github_project_with_slots(home: &std::path::Path, name: &str) {
        let projects = home.join("projects");
        std::fs::create_dir_all(&projects).unwrap();
        std::fs::write(
            projects.join(format!("{name}.yaml")),
            format!(
                "name: {name}\nrepo: /tmp/{name}\ndefault_branch: main\n\
orchestrator:\n  runner: claude\nagent_runners:\n  claude:\n    command: claude\n    flags: []\n\
machines:\n  - name: local\n    kind: local\n    work_dir: /tmp/{name}\n\
workspaces:\n  - name: alpha\n    machine: local\n  - name: review-1\n    machine: local\n    tags: [review]\n\
issue_tracker:\n  backend: github\n  github:\n    repo: owner/repo\n"
            ),
        )
        .unwrap();
    }

    #[test]
    fn workspace_list_reads_the_index_and_makes_no_gh_call() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        // `shelbi workspace list` on a `github` project reads the in-progress and
        // review columns from the daemon-owned index (§5) in one file read, not a
        // pair of backend `list_in_status` sweeps. A recording `gh` runner proves
        // no `gh` is spawned; the seeded index carries the assignments the render
        // reflects.
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        register_github_project_with_slots(&home, "gw");
        let mut idx = shelbi_state::BoardIndex::fresh(vec![
            shelbi_state::IssueFile {
                task: make_task("work-1", Column::in_progress(), 0, Some("alpha")),
                body: String::new(),
                tracker_assignees: Vec::new(),
                home: shelbi_state::IssueHome::Local,
            },
            shelbi_state::IssueFile {
                task: make_task("rev-1", Column::review(), 0, Some("review-1")),
                body: String::new(),
                tracker_assignees: Vec::new(),
                home: shelbi_state::IssueHome::Local,
            },
        ]);
        idx.repo = Some(shelbi_state::github_board_repo("owner/repo"));
        shelbi_state::write_board_index("gw", &idx).unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let rec = Arc::clone(&calls);
        shelbi_state::set_test_gh_runner(move |_| {
            rec.fetch_add(1, Ordering::SeqCst);
            Ok(String::new())
        });

        print_workspaces("gw").unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "workspace list must read the index, never issue a `gh` list"
        );

        shelbi_state::clear_test_gh_runner();
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    fn make_task(id: &str, column: Column, priority: u32, assigned_to: Option<&str>) -> Issue {
        let now = Utc::now();
        Issue {
            id: id.to_string(),
            title: id.replace('-', " "),
            column,
            priority,
            assigned_to: assigned_to.map(str::to_string),
            workflow: None,
            branch: None,
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: now,
            updated_at: now,
            params: std::collections::BTreeMap::new(),
        }
    }

    fn make_workspace(name: &str, machine: &str) -> WorkspaceSpec {
        WorkspaceSpec {
            name: name.to_string(),
            machine: machine.to_string(),
            tags: Vec::new(),
            slot: None,
        }
    }

    #[test]
    fn render_list_emits_header_followed_by_one_row_per_workspace() {
        let workspaces = vec![
            make_workspace("alpha", "hub"),
            make_workspace("bravo", "hub"),
        ];
        let assigned = make_task("aw-task-1", Column::in_progress(), 0, Some("alpha"));
        let in_progress: Vec<&Issue> = vec![&assigned];

        let rows = render_list(&workspaces, &in_progress).unwrap();
        assert_eq!(rows.len(), 3);
        // Header is the canonical column order — clients reading the
        // pipe-format depend on it.
        let header = &rows[0];
        let name_at = header.find("NAME").unwrap();
        let host_at = header.find("HOST").unwrap();
        let agent_at = header.find("AGENT").unwrap();
        let state_at = header.find("STATE").unwrap();
        assert!(name_at < host_at);
        assert!(host_at < agent_at);
        assert!(agent_at < state_at);
        // A workspace no longer selects a runner, so there is no RUNNER column.
        assert!(!header.contains("RUNNER"));
        assert!(!header.contains("CLAUDE"));
        assert!(!header.contains("MODEL"));
        // The integration tier column sits between AGENT and STATE so STATE
        // stays the trailing free-form cell.
        let integ_at = header.find("INTEG").unwrap();
        assert!(agent_at < integ_at);
        assert!(integ_at < state_at);
    }

    #[test]
    fn render_list_surfaces_per_workspace_integration_tier() {
        let workspaces = vec![
            make_workspace("alpha", "hub"),
            make_workspace("bravo", "hub"),
        ];
        let in_progress: Vec<&Issue> = Vec::new();
        // alpha runs a hook-capable runner (conventional); bravo's runner is
        // unrecognized, so it can only be polled (degraded).
        let modes = BTreeMap::from([
            ("alpha".to_string(), IntegrationMode::Conventional),
            ("bravo".to_string(), IntegrationMode::Degraded),
        ]);

        let rows = render_list_with_occupied(
            &workspaces,
            &in_progress,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &modes,
            &BTreeMap::new(),
        )
        .unwrap();
        assert!(rows[1].contains("conventional"), "row: {}", rows[1]);
        assert!(rows[2].contains("degraded"), "row: {}", rows[2]);
        // STATE stays last: an idle workspace still ends with `idle`.
        assert!(rows[1].trim_end().ends_with("idle"), "row: {}", rows[1]);
    }

    #[test]
    fn workspace_integration_mode_classifies_runner_commands() {
        assert_eq!(
            workspace_integration_mode("claude"),
            IntegrationMode::Conventional
        );
        assert_eq!(
            workspace_integration_mode("/opt/homebrew/bin/codex"),
            IntegrationMode::Conventional
        );
        assert_eq!(
            workspace_integration_mode("some-unknown-runner"),
            IntegrationMode::Degraded
        );
    }

    #[test]
    fn render_list_active_workspace_surfaces_default_agent() {
        let workspaces = vec![make_workspace("alpha", "hub")];
        let task = make_task("aw-fix-login", Column::in_progress(), 0, Some("alpha"));
        let in_progress: Vec<&Issue> = vec![&task];

        let rows = render_list(&workspaces, &in_progress).unwrap();
        let row = &rows[1];
        assert!(row.contains("alpha"), "row: {row}");
        assert!(row.contains("hub"), "row: {row}");
        // Tasks without an explicit `agent:` frontmatter fall back to the
        // default task agent.
        assert!(row.contains(DEFAULT_TASK_AGENT), "row: {row}");
        assert!(
            row.contains("in_progress: aw-fix-login"),
            "row should carry STATE cell: {row}"
        );
    }

    #[test]
    fn render_list_honors_explicit_agent_frontmatter() {
        let workspaces = vec![make_workspace("delta", "devbox")];
        let mut task = make_task("aw-write-tests", Column::in_progress(), 0, Some("delta"));
        task.params.insert("agent".into(), "qa".into());
        let in_progress: Vec<&Issue> = vec![&task];

        let rows = render_list(&workspaces, &in_progress).unwrap();
        let row = &rows[1];
        // The task's `agent: qa` wins over the developer default.
        assert!(
            row.contains(" qa "),
            "row should carry AGENT=qa cell: {row}"
        );
        assert!(row.contains("in_progress: aw-write-tests"), "row: {row}");
    }

    #[test]
    fn render_list_idle_workspace_uses_placeholder_agent_and_idle_state() {
        let workspaces = vec![make_workspace("bravo", "hub")];
        // No in-progress tasks at all — bravo is idle.
        let in_progress: Vec<&Issue> = Vec::new();

        let rows = render_list(&workspaces, &in_progress).unwrap();
        let row = &rows[1];
        assert!(row.contains("bravo"), "row: {row}");
        // AGENT cell collapses to the idle placeholder, not the literal
        // `developer` (so an idle workspace doesn't masquerade as one
        // that's loaded the default agent).
        assert!(
            row.contains(&format!(" {IDLE_AGENT_CELL} ")),
            "row should carry AGENT={IDLE_AGENT_CELL} cell: {row}"
        );
        // STATE is the plain `idle` token. Not `in_progress: ...` because
        // there's no assigned task.
        assert!(row.trim_end().ends_with("idle"), "row: {row}");
        assert!(!row.contains("in_progress:"), "row: {row}");
    }

    #[test]
    fn render_list_marks_unassigned_live_slot_as_orphaned_session() {
        let workspaces = vec![make_workspace("delta", "devbox")];
        let in_progress: Vec<&Issue> = Vec::new();
        let occupied = BTreeMap::from([("delta".to_string(), OccupiedKind::Orphaned)]);

        let rows = render_list_with_occupied(
            &workspaces,
            &in_progress,
            &BTreeMap::new(),
            &occupied,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        let row = &rows[1];
        assert!(row.contains("delta"), "row: {row}");
        assert!(row.contains(&format!(" {IDLE_AGENT_CELL} ")), "row: {row}");
        assert!(row.trim_end().ends_with("orphaned session"), "row: {row}");
    }

    /// A `review`-tagged slot serving a handoff (review-column) task renders
    /// as `review: <id>`, never `orphaned session` — even though its loaded
    /// task is NOT in `in_progress`. This is the regression from the
    /// stranded-review-slot bug: a live review agent pane was mislabeled
    /// orphaned because only in-progress assignments counted as "occupied".
    #[test]
    fn render_list_review_slot_serving_handoff_is_not_orphaned() {
        let mut ws = make_workspace("review-1", "hub");
        ws.tags = vec!["review".to_string()];
        let workspaces = vec![ws];
        let in_progress: Vec<&Issue> = Vec::new();
        let review_by_ws =
            BTreeMap::from([("review-1".to_string(), "palette-second-column".to_string())]);
        // Even if a probe had (wrongly) flagged it orphaned, the review
        // assignment wins and the probe should have skipped it anyway.
        let occupied = BTreeMap::from([("review-1".to_string(), OccupiedKind::Orphaned)]);

        let rows = render_list_with_occupied(
            &workspaces,
            &in_progress,
            &review_by_ws,
            &occupied,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        let row = &rows[1];
        assert!(!row.contains("orphaned session"), "row: {row}");
        assert!(
            row.contains("review: palette-second-column"),
            "row should show the served task: {row}"
        );
        // AGENT cell reads `review`, not the idle placeholder.
        assert!(row.contains(" review "), "row: {row}");
    }

    /// A live slot carrying the user-shell mark (sidebar click on an idle
    /// workspace) renders as user-occupied, not as an orphaned session —
    /// that's the cell the orchestrator reads to skip the slot for
    /// dispatch while the user is in it.
    #[test]
    fn render_list_marks_user_shell_slot_as_occupied() {
        let workspaces = vec![make_workspace("delta", "devbox")];
        let in_progress: Vec<&Issue> = Vec::new();
        let occupied = BTreeMap::from([("delta".to_string(), OccupiedKind::UserShell)]);

        let rows = render_list_with_occupied(
            &workspaces,
            &in_progress,
            &BTreeMap::new(),
            &occupied,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        let row = &rows[1];
        assert!(row.contains("delta"), "row: {row}");
        assert!(row.contains(&format!(" {IDLE_AGENT_CELL} ")), "row: {row}");
        assert!(
            row.trim_end().ends_with("occupied (user shell)"),
            "row: {row}"
        );
        assert!(!row.contains("orphaned session"), "row: {row}");
    }

    /// A machine that can't be probed (SSH parked on interactive auth, or
    /// any transport failure) renders its idle workspaces as `unreachable`
    /// with the one-line reason — instead of hanging or aborting the table.
    #[test]
    fn render_list_marks_unprobeable_machine_workspaces_unreachable() {
        let workspaces = vec![make_workspace("delta", "devbox")];
        let in_progress: Vec<&Issue> = Vec::new();
        let occupied = BTreeMap::from([(
            "delta".to_string(),
            OccupiedKind::Unreachable(
                "ssh probe timed out after 5s (interactive auth pending?)".to_string(),
            ),
        )]);

        let rows = render_list_with_occupied(
            &workspaces,
            &in_progress,
            &BTreeMap::new(),
            &occupied,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        let row = &rows[1];
        assert!(row.contains("delta"), "row: {row}");
        assert!(row.contains(&format!(" {IDLE_AGENT_CELL} ")), "row: {row}");
        assert!(
            row.trim_end()
                .ends_with("unreachable (ssh probe timed out after 5s (interactive auth pending?))"),
            "row: {row}"
        );
        assert!(!row.contains("idle"), "row: {row}");
    }

    #[test]
    fn render_list_prefers_assigned_task_over_orphan_marker() {
        let workspaces = vec![make_workspace("delta", "devbox")];
        let task = make_task("bug-fix", Column::in_progress(), 0, Some("delta"));
        let in_progress: Vec<&Issue> = vec![&task];
        let occupied = BTreeMap::from([("delta".to_string(), OccupiedKind::Orphaned)]);

        let rows = render_list_with_occupied(
            &workspaces,
            &in_progress,
            &BTreeMap::new(),
            &occupied,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .unwrap();
        let row = &rows[1];
        assert!(row.contains("in_progress: bug-fix"), "row: {row}");
        assert!(!row.contains("orphaned session"), "row: {row}");
    }

    #[test]
    fn render_list_only_counts_tasks_assigned_to_this_workspace() {
        // alpha has a task; bravo is on the same host but idle. The bravo
        // row should not show alpha's task.
        let workspaces = vec![
            make_workspace("alpha", "hub"),
            make_workspace("bravo", "hub"),
        ];
        let task = make_task("aw-fix-login", Column::in_progress(), 0, Some("alpha"));
        let in_progress: Vec<&Issue> = vec![&task];

        let rows = render_list(&workspaces, &in_progress).unwrap();
        assert!(rows[1].contains("in_progress: aw-fix-login"));
        assert!(!rows[2].contains("in_progress:"), "bravo row: {}", rows[2]);
        assert!(
            rows[2].trim_end().ends_with("idle"),
            "bravo row: {}",
            rows[2]
        );
    }

    /// The deprecated `shelbi worker list` alias dispatches into the same
    /// `commands::workspace::run` handler the canonical `shelbi workspace
    /// list` uses, so by construction the column set is identical. We
    /// exercise the dispatch path here so a future refactor that
    /// accidentally diverges the alias gets caught.
    #[test]
    fn deprecation_alias_prints_the_same_columns() {
        let workspaces = vec![make_workspace("alpha", "hub")];
        let in_progress: Vec<&Issue> = Vec::new();
        let canonical = render_list(&workspaces, &in_progress).unwrap();
        // The alias arm in main.rs forwards into `commands::workspace::run`,
        // which calls into `list`, which calls `render_list`. Asserting
        // here on the same `render_list` output is what `shelbi worker
        // list` would render too — modulo the one-line stderr nag the
        // alias arm prints before dispatching.
        assert!(canonical[0].contains("NAME"));
        assert!(canonical[0].contains("AGENT"));
        assert!(canonical[0].contains("STATE"));
        assert!(!canonical[0].contains("RUNNER"));
        assert!(!canonical[0].contains("CLAUDE"));
    }

    #[test]
    fn release_moves_in_flight_back_to_todo_and_unassigns() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        register_project(&home, "p");

        // Bob's task should stay put; alice's should come back to todo.
        shelbi_state::save_task(
            "p",
            &make_task("fix-login", Column::in_progress(), 0, Some("alice")),
            "# body\n",
        )
        .unwrap();
        shelbi_state::save_task(
            "p",
            &make_task("other", Column::in_progress(), 1, Some("bob")),
            "",
        )
        .unwrap();
        shelbi_state::save_task("p", &make_task("a", Column::todo(), 0, None), "").unwrap();

        let report = release_for("p", "alice");
        assert_eq!(report.released, vec!["fix-login"]);
        assert!(
            report.left.is_empty() && report.failed.is_empty(),
            "{report:?}"
        );

        let fix = shelbi_state::load_task("p", "fix-login").unwrap();
        assert_eq!(fix.task.column, Column::todo());
        assert_eq!(fix.task.assigned_to, None);
        // Lands at the bottom of `todo` (after the existing `a`).
        assert_eq!(fix.task.priority, 1);
        assert!(fix.body.contains("# body"));

        // Bob's task is untouched.
        let bob_task = shelbi_state::load_task("p", "other").unwrap();
        assert_eq!(bob_task.task.column, Column::in_progress());
        assert_eq!(bob_task.task.assigned_to.as_deref(), Some("bob"));
        // After alice's task moves out, in_progress is renumbered 0..N.
        assert_eq!(bob_task.task.priority, 0);

        // The release path emits a `workspace:stop` task event so the
        // orchestrator's events.log tail sees the column return — with the
        // workflow-aware shape from `Plans/workflows.md` §10.
        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains(" task=fix-login "), "line: {}", lines[0]);
        assert!(
            lines[0].contains(" workflow=default "),
            "line: {}",
            lines[0]
        );
        assert!(
            lines[0].contains(" in_progress -> todo "),
            "line: {}",
            lines[0]
        );
        assert!(
            lines[0].contains(" reason=workspace:stop "),
            "line: {}",
            lines[0]
        );
        assert!(
            lines[0].ends_with(" to_category=ready"),
            "line: {}",
            lines[0]
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn format_ago_picks_unit_by_magnitude() {
        use chrono::TimeZone;
        let now = Utc.with_ymd_and_hms(2026, 6, 19, 12, 0, 0).unwrap();
        assert_eq!(format_ago(now, now - chrono::Duration::seconds(0)), "0s");
        assert_eq!(format_ago(now, now - chrono::Duration::seconds(45)), "45s");
        assert_eq!(format_ago(now, now - chrono::Duration::seconds(90)), "1m");
        assert_eq!(format_ago(now, now - chrono::Duration::minutes(75)), "1h");
        assert_eq!(format_ago(now, now - chrono::Duration::hours(50)), "2d");
        // Future timestamp from clock skew clamps to "0s" rather than
        // surfacing a negative value.
        assert_eq!(format_ago(now, now + chrono::Duration::seconds(5)), "0s");
    }

    #[test]
    fn release_is_noop_when_workspace_has_no_in_flight_task() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        register_project(&home, "p");
        shelbi_state::save_task("p", &make_task("a", Column::todo(), 0, None), "").unwrap();

        let report = release_for("p", "alice");
        assert_eq!(report, Release::default());

        std::env::remove_var("SHELBI_HOME");
    }

    /// Release `ws`'s issues on dev slot terms (no review parking), as `stop`.
    fn release_for(project: &str, ws: &str) -> Release {
        let p = shelbi_state::load_project(project).unwrap();
        release_workspace_issues(&p, ws, false).unwrap()
    }

    fn board_entry(id: &str, column: Column, assigned_to: Option<&str>) -> shelbi_state::IssueFile {
        shelbi_state::IssueFile {
            task: make_task(id, column, 0, assigned_to),
            body: String::new(),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Local,
        }
    }

    /// The reported bug: a Done (and a Review) issue still assigned to the
    /// workspace, which a lagging board lists as in progress. `stop` releases
    /// only the issue the workspace is working on now; the finished ones keep
    /// their column and owner, because the live read shows where they are.
    #[test]
    fn release_leaves_finished_issues_still_assigned_to_the_workspace_alone() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        register_project(&home, "p");

        shelbi_state::save_task(
            "p",
            &make_task("merged", Column::done(), 0, Some("alice")),
            "",
        )
        .unwrap();
        shelbi_state::save_task(
            "p",
            &make_task("handed-off", Column::review(), 0, Some("alice")),
            "",
        )
        .unwrap();
        shelbi_state::save_task(
            "p",
            &make_task("current", Column::in_progress(), 0, Some("alice")),
            "",
        )
        .unwrap();

        // The board as a stale snapshot would list it: all three in progress.
        let stale = vec![
            board_entry("merged", Column::in_progress(), Some("alice")),
            board_entry("handed-off", Column::in_progress(), Some("alice")),
            board_entry("current", Column::in_progress(), Some("alice")),
        ];
        let store = shelbi_state::issue_store_for("p").unwrap();
        let report = release_from_board("p", store.as_ref(), &stale, "alice", false);

        assert_eq!(report.released, vec!["current"]);
        assert!(report.failed.is_empty(), "{report:?}");
        assert_eq!(
            report.left,
            vec![
                ("merged".to_string(), "it is in done now".to_string()),
                ("handed-off".to_string(), "it is in review now".to_string()),
            ]
        );
        let merged = shelbi_state::load_task("p", "merged").unwrap();
        assert_eq!(merged.task.column, Column::done());
        assert_eq!(merged.task.assigned_to.as_deref(), Some("alice"));
        let handed_off = shelbi_state::load_task("p", "handed-off").unwrap();
        assert_eq!(handed_off.task.column, Column::review());
        assert_eq!(handed_off.task.assigned_to.as_deref(), Some("alice"));
        let current = shelbi_state::load_task("p", "current").unwrap();
        assert_eq!(current.task.column, Column::todo());
        assert_eq!(current.task.assigned_to, None);

        // Read from the real board, the finished issues are never candidates.
        shelbi_state::save_task(
            "p",
            &make_task("current-2", Column::in_progress(), 0, Some("alice")),
            "",
        )
        .unwrap();
        let report = release_for("p", "alice");
        assert_eq!(report.released, vec!["current-2"]);
        assert!(report.left.is_empty(), "{report:?}");
        assert_eq!(
            shelbi_state::load_task("p", "merged").unwrap().task.column,
            Column::done()
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// The incident on a GitHub board: the board index (like the stale
    /// `board-snapshot.json` the store served before) lists a merged issue as
    /// in progress, and its assignment marker still names the workspace that
    /// built it. The live read finds it closed as done, so no write is sent:
    /// it is never reopened to todo.
    #[test]
    fn release_never_reopens_a_done_github_issue_a_stale_board_lists_as_in_progress() {
        use std::sync::{Arc, Mutex};

        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        register_github_project_with_slots(&home, "gw");
        let mut idx = shelbi_state::BoardIndex::fresh(vec![board_entry(
            "remote-job-run-hub",
            Column::in_progress(),
            Some("alpha"),
        )]);
        idx.repo = Some(shelbi_state::github_board_repo("owner/repo"));
        idx.numbers.insert("remote-job-run-hub".to_string(), 2796);
        shelbi_state::write_board_index("gw", &idx).unwrap();
        shelbi_state::set_task_assignment("gw", "remote-job-run-hub", Some("alpha")).unwrap();

        let done = r#"{"number":2796,"title":"Remote job run","body":"","state":"closed","state_reason":"completed","labels":[{"name":"shelbi:id/remote-job-run-hub"},{"name":"shelbi:status/done"}],"created_at":"2026-12-14T00:00:00Z","updated_at":"2026-12-15T20:56:57Z"}"#;
        let calls: Arc<Mutex<Vec<String>>> = Arc::default();
        let rec = Arc::clone(&calls);
        shelbi_state::set_test_gh_runner(move |args| {
            let line = args.join(" ");
            rec.lock().unwrap().push(line.clone());
            if line.contains("-X GET") && line.contains("repos/owner/repo/issues/2796") {
                Ok(done.to_string())
            } else {
                Err(shelbi_core::Error::Other(format!(
                    "unexpected gh call: {line}"
                )))
            }
        });

        let p = shelbi_state::load_project("gw").unwrap();
        let report = release_workspace_issues(&p, "alpha", false).unwrap();
        shelbi_state::clear_test_gh_runner();

        assert!(report.released.is_empty(), "{report:?}");
        assert!(report.failed.is_empty(), "{report:?}");
        assert_eq!(
            report.left,
            vec![(
                "remote-job-run-hub".to_string(),
                "it is in done now".to_string()
            )]
        );
        let calls = calls.lock().unwrap();
        assert!(
            !calls
                .iter()
                .any(|c| c.contains("PATCH") || c.contains("POST") || c.contains("PUT")),
            "a done issue must get no write: {calls:?}"
        );
        assert_eq!(
            shelbi_state::get_task_assignment("gw", "remote-job-run-hub")
                .unwrap()
                .as_deref(),
            Some("alpha"),
            "nothing about the finished issue changes"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// An issue whose status can't be read is never written, and with nothing
    /// released `stop` leaves the session running and says so.
    #[test]
    fn release_failure_changes_nothing_and_stop_says_the_session_still_runs() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        register_project(&home, "p");
        shelbi_state::save_task(
            "p",
            &make_task("current", Column::in_progress(), 0, Some("alice")),
            "",
        )
        .unwrap();
        // Make the live read fail: the card on disk no longer parses.
        let path = shelbi_state::task_path("p", "current").unwrap();
        std::fs::write(&path, "---\nnot: [valid\n---\n").unwrap();

        let board = vec![board_entry("current", Column::in_progress(), Some("alice"))];
        let store = shelbi_state::issue_store_for("p").unwrap();
        let report = release_from_board("p", store.as_ref(), &board, "alice", false);

        assert!(report.released.is_empty(), "{report:?}");
        assert!(!report.changed_any());
        assert_eq!(report.failed.len(), 1, "{report:?}");
        assert_eq!(report.failed[0].0, "current");
        assert!(
            report.failed[0]
                .1
                .starts_with("reading its current status failed"),
            "{report:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "---\nnot: [valid\n---\n",
            "the card is untouched"
        );

        let msg = still_running_message("alice", &report);
        assert!(msg.starts_with("alice is still running"), "{msg}");
        assert!(msg.contains("its session was not stopped"), "{msg}");
        assert!(
            msg.contains("  current: reading its current status failed"),
            "{msg}"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_partial_release_failure_says_the_session_was_stopped() {
        let report = Release {
            released: vec!["current".to_string()],
            failed: vec![("other".to_string(), "HTTP 502".to_string())],
            ..Release::default()
        };
        assert!(report.changed_any());
        let msg = stopped_with_failures_message("alpha", &report);
        assert!(msg.starts_with("alpha was stopped"), "{msg}");
        assert!(msg.contains("  other: HTTP 502"), "{msg}");
    }

    /// On a review slot, a review issue the stale board lists that has since
    /// merged is not parked; one still serving here is.
    #[test]
    fn review_slot_parks_only_the_issue_still_in_review() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        register_project(&home, "p");
        shelbi_state::save_task(
            "p",
            &make_task("merged", Column::done(), 0, Some("rev")),
            "",
        )
        .unwrap();
        shelbi_state::save_task(
            "p",
            &make_task("serving", Column::review(), 0, Some("rev")),
            "",
        )
        .unwrap();

        let stale = vec![
            board_entry("merged", Column::review(), Some("rev")),
            board_entry("serving", Column::review(), Some("rev")),
        ];
        let store = shelbi_state::issue_store_for("p").unwrap();
        let report = release_from_board("p", store.as_ref(), &stale, "rev", true);

        assert_eq!(report.parked, vec!["serving"]);
        assert_eq!(
            report.left,
            vec![("merged".to_string(), "it is in done now".to_string())]
        );
        let merged = shelbi_state::load_task("p", "merged").unwrap();
        assert_eq!(merged.task.column, Column::done());
        assert_eq!(merged.task.assigned_to.as_deref(), Some("rev"));
        assert!(!shelbi_state::is_task_parked("p", "merged").unwrap_or(false));
        let serving = shelbi_state::load_task("p", "serving").unwrap();
        assert_eq!(serving.task.column, Column::review());
        assert_eq!(serving.task.assigned_to, None);

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }
}
