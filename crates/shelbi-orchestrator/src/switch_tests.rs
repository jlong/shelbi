//! The provider switch against a disposable `SHELBI_HOME`: real saves, the
//! real handoff preflight (and its Codex queue handover), and a fake for the
//! two steps that would spawn or kill a session. No hub socket, no daemon, no
//! live orchestrator is reached: the handoff finds no `shelbi-demo` session in
//! the throwaway home and proceeds as `PaneNotAlive`.

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;

use shelbi_core::RunnerKind;
use shelbi_proto::control::{SwitchPhase, SwitchScope};

use super::*;

const PROJECT: &str = "demo";

fn yaml(runner: &str) -> String {
    format!(
        "\
repo: /tmp/demo
default_branch: main
# The orchestrator's runner.
orchestrator:
  runner: {runner}
agent_runners:
  {runner}:
    command: {runner}
machines:
  - name: local
    kind: local
    work_dir: /tmp/demo
"
    )
}

/// The project on `runner`, its orchestrator agent's `agent.yaml` as given.
fn project(runner: &str, manifest: &str) -> (PathBuf, PathBuf) {
    let projects = shelbi_state::projects_dir().unwrap();
    fs::create_dir_all(projects.join(PROJECT)).unwrap();
    let yaml_path = projects.join(format!("{PROJECT}.yaml"));
    fs::write(&yaml_path, yaml(runner)).unwrap();
    let agent = shelbi_state::agents_dir(PROJECT).unwrap().join(shelbi_state::ORCHESTRATOR_AGENT);
    fs::create_dir_all(&agent).unwrap();
    fs::write(agent.join("instructions.md"), "# Orchestrator\n").unwrap();
    let manifest_path = agent.join("agent.yaml");
    fs::write(&manifest_path, manifest).unwrap();
    (yaml_path, manifest_path)
}

fn thread_marker() -> PathBuf {
    let dir = shelbi_state::project_dir(PROJECT).unwrap();
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("codex-thread.json");
    fs::write(
        &path,
        r#"{"version":1,"project":"demo","thread_id":"thread-owned","bootstrap_generation":3,"native_active":true}"#,
    )
    .unwrap();
    path
}

/// The session steps, faked: each replacement records the runner the
/// settings name at that moment (what a real launch would start), and
/// `came_up` answers from a script.
struct Ops {
    handoff_refuses: bool,
    up: RefCell<Vec<bool>>,
    replaced: RefCell<Vec<OrchestratorChoice>>,
}

impl Ops {
    fn new(up: &[bool]) -> Ops {
        Ops {
            handoff_refuses: false,
            up: RefCell::new(up.iter().rev().copied().collect()),
            replaced: RefCell::new(Vec::new()),
        }
    }
}

impl SwitchOps for Ops {
    fn handoff(&self, project: &str) -> Result<HandoffOutcome> {
        if self.handoff_refuses {
            return Err(Error::Other("the project YAML doesn't load".into()));
        }
        crate::handoff::request_orchestrator_handoff(project)
    }

    fn replace(&self, project: &str) -> Result<()> {
        self.replaced.borrow_mut().push(current_choice(project).unwrap());
        Ok(())
    }

    fn came_up(&self, _project: &str) -> bool {
        self.up.borrow_mut().pop().unwrap_or(true)
    }
}

fn run(ops: &Ops, runner: RunnerKind, model: Option<&str>) -> (std::result::Result<SwitchOutcome, String>, Vec<SwitchPhase>) {
    run_scoped(ops, runner, model, SwitchScope::AgentDefault)
}

fn run_scoped(
    ops: &Ops,
    runner: RunnerKind,
    model: Option<&str>,
    scope: SwitchScope,
) -> (std::result::Result<SwitchOutcome, String>, Vec<SwitchPhase>) {
    let mut phases = Vec::new();
    let result = switch_orchestrator_with(ops, PROJECT, runner, model, scope, &mut |p| phases.push(p));
    (result, phases)
}

fn choice(runner: RunnerKind, model: Option<&str>) -> OrchestratorChoice {
    OrchestratorChoice { runner, model: model.map(str::to_string) }
}

fn events_log() -> String {
    fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default()
}

#[test]
fn codex_to_claude_with_pending_events_hands_them_over_once() {
    let _home = crate::test_lock::isolated_home();
    project("codex", "name: orchestrator\npreferred_runner: codex\n");
    let marker = thread_marker();
    // A batch delivered to the Codex thread and never confirmed, and an
    // actionable one behind it.
    let ids = crate::wake::seed_codex_queue(
        PROJECT,
        &[
            crate::wake::SeedBatch {
                from: 0,
                through: 100,
                lines: &["2026-12-08T09:00:00Z project=demo job id=j1 status=failed exit=1 label=\"cargo test\""],
                delivered_to: Some("thread-owned"),
            },
            crate::wake::SeedBatch {
                from: 100,
                through: 200,
                lines: &["2026-12-08T09:05:00Z project=demo task=fix-login backlog -> ready to_category=ready"],
                delivered_to: None,
            },
        ],
    )
    .unwrap();
    assert_eq!(crate::wake::pending_codex_delivery_ids(PROJECT).unwrap(), ids);

    let ops = Ops::new(&[true]);
    let (result, phases) = run(&ops, RunnerKind::Claude, Some("opus"));
    let outcome = result.unwrap();
    assert_eq!(phases, [SwitchPhase::Saving, SwitchPhase::Handoff, SwitchPhase::Starting]);
    assert_eq!(outcome.from, choice(RunnerKind::Codex, None));
    assert_eq!(outcome.to, choice(RunnerKind::Claude, Some("opus")));
    assert_eq!(outcome.handoff, HandoffOutcome::PaneNotAlive);
    assert_eq!(*ops.replaced.borrow(), [choice(RunnerKind::Claude, Some("opus"))], "one launch, on the new runner");

    // Handed over, not dropped: the cursor is past both batches (the new
    // runner's feed won't deliver them again), the queue is empty, and the
    // new orchestrator's handoff names the actionable events once.
    assert_eq!(shelbi_state::read_or_initialize_event_cursor(PROJECT).unwrap(), 200);
    assert!(crate::wake::pending_codex_delivery_ids(PROJECT).unwrap().is_empty());
    assert!(!marker.exists(), "the Codex thread is archived");
    let claim = shelbi_state::claim_orchestrator_handoff(PROJECT).unwrap().expect("a handoff to ingest");
    let text = claim.contents().to_string();
    assert_eq!(text.matches("job id=j1 status=failed").count(), 1, "{text}");
    assert_eq!(text.matches("task=fix-login backlog -> ready").count(), 1, "{text}");
    claim.commit();

    let log = events_log();
    assert!(log.contains("project=demo orchestrator-switch result=begin from=codex to=claude/opus"), "{log}");
    assert!(log.contains("project=demo orchestrator-switch result=ok from=codex to=claude/opus detail=pane-not-alive"), "{log}");
}

#[test]
fn a_runner_that_wont_start_puts_the_previous_one_back() {
    let _home = crate::test_lock::isolated_home();
    let (yaml_path, manifest_path) =
        project("claude", "name: orchestrator\npreferred_runner: claude\nrunners:\n  claude:\n    model: opus\n");
    let before = (fs::read(&yaml_path).unwrap(), fs::read(&manifest_path).unwrap());

    let ops = Ops::new(&[false, true]);
    let (result, phases) = run(&ops, RunnerKind::Codex, Some("gpt-5"));
    let error = result.unwrap_err();
    assert_eq!(
        phases,
        [SwitchPhase::Saving, SwitchPhase::Handoff, SwitchPhase::Starting, SwitchPhase::RollingBack]
    );
    assert!(error.starts_with("Couldn't start Codex on gpt-5: it exited as it started"), "{error}");
    assert!(error.ends_with("The orchestrator is back on Claude Code on opus."), "{error}");
    assert_eq!(
        *ops.replaced.borrow(),
        [choice(RunnerKind::Codex, Some("gpt-5")), choice(RunnerKind::Claude, Some("opus"))],
        "tried the new runner, then relaunched the old one"
    );
    assert_eq!((fs::read(&yaml_path).unwrap(), fs::read(&manifest_path).unwrap()), before, "byte for byte");
    assert!(events_log().contains("orchestrator-switch result=rolled-back from=claude/opus to=codex/gpt-5"));
}

#[test]
fn a_refused_handoff_kills_nothing_and_keeps_the_old_settings() {
    let _home = crate::test_lock::isolated_home();
    let (yaml_path, manifest_path) = project("claude", "name: orchestrator\n");
    let before = (fs::read(&yaml_path).unwrap(), fs::read(&manifest_path).unwrap());
    let mut ops = Ops::new(&[]);
    ops.handoff_refuses = true;
    let (result, phases) = run(&ops, RunnerKind::Codex, None);
    assert_eq!(
        result.unwrap_err(),
        "The orchestrator didn't hand off: the project YAML doesn't load. It's still running on Claude Code."
    );
    assert_eq!(phases, [SwitchPhase::Saving, SwitchPhase::Handoff]);
    assert!(ops.replaced.borrow().is_empty(), "nothing was replaced");
    assert_eq!((fs::read(&yaml_path).unwrap(), fs::read(&manifest_path).unwrap()), before);
}

#[test]
fn a_codex_model_change_keeps_the_native_thread() {
    let _home = crate::test_lock::isolated_home();
    project("codex", "name: orchestrator\npreferred_runner: codex\nrunners:\n  codex:\n    model: gpt-5\n");
    let marker = thread_marker();
    let ops = Ops::new(&[true]);
    let (result, _) = run(&ops, RunnerKind::Codex, Some("gpt-5-codex"));
    let outcome = result.unwrap();
    assert_eq!(outcome.handoff, HandoffOutcome::NativeThread, "the thread is the handoff");
    assert!(marker.exists(), "same thread, resumed on the new model");
    assert_eq!(*ops.replaced.borrow(), [choice(RunnerKind::Codex, Some("gpt-5-codex"))]);
}

#[test]
fn a_claude_model_change_relaunches_on_the_new_model() {
    let _home = crate::test_lock::isolated_home();
    let (yaml_path, _) = project("claude", "name: orchestrator\nrunners:\n  claude:\n    model: opus\n");
    let yaml_before = fs::read_to_string(&yaml_path).unwrap();
    let ops = Ops::new(&[true]);
    let (result, _) = run(&ops, RunnerKind::Claude, Some("sonnet"));
    assert_eq!(result.unwrap().to, choice(RunnerKind::Claude, Some("sonnet")));
    assert_eq!(fs::read_to_string(&yaml_path).unwrap(), yaml_before, "the runner didn't change");
    assert_eq!(*ops.replaced.borrow(), [choice(RunnerKind::Claude, Some("sonnet"))]);
}

#[test]
fn an_undeclared_generic_runner_is_refused_before_anything_runs() {
    let _home = crate::test_lock::isolated_home();
    project("claude", "name: orchestrator\n");
    let ops = Ops::new(&[]);
    let (result, phases) = run(&ops, RunnerKind::Generic, None);
    let error = result.unwrap_err();
    assert!(error.starts_with("No generic runner is declared in this project."), "{error}");
    assert!(error.ends_with("The orchestrator is still on Claude Code."), "{error}");
    assert_eq!(phases, [SwitchPhase::Saving]);
    assert!(ops.replaced.borrow().is_empty());
}

/// One of the runners #2616 added, onto a Codex queue: the switch saves it
/// (declaring its `pi` command), hands the pending batch over once, and the
/// launch it leads to has no awareness plugin, so even an awareness project's
/// orchestrator reads the heartbeat (v1) instructions.
#[test]
fn codex_to_pi_with_a_model_hands_the_queue_over_and_launches_on_heartbeat() {
    let _home = crate::test_lock::isolated_home();
    let (yaml_path, _) = project("codex", "name: orchestrator\n");
    let mut text = fs::read_to_string(&yaml_path).unwrap();
    text = text.replace("  runner: codex\n", "  runner: codex\n  awareness: awareness\n");
    fs::write(&yaml_path, text).unwrap();
    let marker = thread_marker();

    let ops = Ops::new(&[true]);
    let (result, phases) = run(&ops, RunnerKind::Pi, Some("anthropic/claude-opus-5-5"));
    let outcome = result.unwrap();
    assert_eq!(outcome.from, choice(RunnerKind::Codex, None));
    assert_eq!(outcome.to, choice(RunnerKind::Pi, Some("anthropic/claude-opus-5-5")));
    assert_eq!(phases, [SwitchPhase::Saving, SwitchPhase::Handoff, SwitchPhase::Starting]);
    assert_eq!(*ops.replaced.borrow(), [choice(RunnerKind::Pi, Some("anthropic/claude-opus-5-5"))]);
    assert!(!marker.exists(), "the Codex thread is archived, not resumed by Pi");

    let project = shelbi_state::load_project(PROJECT).unwrap();
    assert_eq!(project.orchestrator.runner, "pi");
    assert_eq!(project.orchestrator.awareness, shelbi_core::AwarenessMode::Awareness);
    let spec = crate::with_orchestrator_model(&project, project.runner("pi").unwrap());
    assert_eq!(spec.command, "pi");
    assert!(spec.flags.iter().any(|f| f.contains("anthropic/claude-opus-5-5")), "{:?}", spec.flags);
    assert!(!crate::orchestrator_plugin_runner(&spec), "no plugin is staged for Pi");
    assert_eq!(
        crate::instructions_awareness(project.orchestrator.awareness, &spec, false),
        shelbi_core::AwarenessMode::Heartbeat,
    );
}

// ---------------------------------------------------------------------------
// Scope: this session only

#[test]
fn an_orchestrator_session_switch_leaves_its_settings_alone_and_ends_with_a_restart() {
    let _home = crate::test_lock::isolated_home();
    let (yaml_path, manifest_path) =
        project("claude", "name: orchestrator\npreferred_runner: claude\nrunners:\n  claude:\n    model: opus\n");
    let before = (fs::read(&yaml_path).unwrap(), fs::read(&manifest_path).unwrap());

    let ops = Ops::new(&[true]);
    let (result, phases) = run_scoped(&ops, RunnerKind::Codex, Some("gpt-6.2"), SwitchScope::Session);
    let outcome = result.unwrap();
    assert_eq!(phases, [SwitchPhase::Saving, SwitchPhase::Handoff, SwitchPhase::Starting]);
    assert_eq!(outcome.from, choice(RunnerKind::Claude, Some("opus")));
    assert_eq!(outcome.to, choice(RunnerKind::Codex, Some("gpt-6.2")));
    assert_eq!(*ops.replaced.borrow(), [choice(RunnerKind::Codex, Some("gpt-6.2"))], "the launch reads the override");
    assert_eq!((fs::read(&yaml_path).unwrap(), fs::read(&manifest_path).unwrap()), before, "the default is untouched");
    assert!(events_log().contains("orchestrator-switch result=ok from=claude/opus to=codex/gpt-6.2"));
    assert!(events_log().contains("scope=session"));

    // A normal restart ends the session, and the override with it.
    crate::end_orchestrator_session_override(PROJECT);
    assert_eq!(current_choice(PROJECT).unwrap(), choice(RunnerKind::Claude, Some("opus")));
}

#[test]
fn a_failed_orchestrator_session_switch_drops_its_override() {
    let _home = crate::test_lock::isolated_home();
    project("claude", "name: orchestrator\n");
    let ops = Ops::new(&[false, true]);
    let (result, _) = run_scoped(&ops, RunnerKind::Codex, None, SwitchScope::Session);
    assert!(result.unwrap_err().ends_with("The orchestrator is back on Claude Code."));
    assert!(shelbi_state::session_runner::read_orchestrator_session_runner(PROJECT).is_none());
    assert_eq!(*ops.replaced.borrow(), [choice(RunnerKind::Codex, None), choice(RunnerKind::Claude, None)]);
}

#[test]
fn saving_the_orchestrator_default_replaces_a_session_override() {
    let _home = crate::test_lock::isolated_home();
    project("claude", "name: orchestrator\n");
    let ops = Ops::new(&[true, true]);
    run_scoped(&ops, RunnerKind::Codex, None, SwitchScope::Session).0.unwrap();
    run_scoped(&ops, RunnerKind::OpenCode, None, SwitchScope::AgentDefault).0.unwrap();
    assert!(shelbi_state::session_runner::read_orchestrator_session_runner(PROJECT).is_none());
    assert_eq!(shelbi_state::load_project(PROJECT).unwrap().orchestrator.runner, "opencode");
}

// ---------------------------------------------------------------------------
// A worker

const WORKER_YAML: &str = "\
repo: /tmp/demo
default_branch: main
orchestrator:
  runner: claude
agent_runners:
  claude:
    command: claude
machines:
  - name: local
    kind: local
    work_dir: /tmp/demo
workspaces:
  - name: alpha
    machine: local
  - name: review-1
    machine: local
    tags: [review]
";

/// A project with workspace `alpha` working issue `fix-login` (in progress,
/// the Developer) and its agents materialized; `developer`'s `agent.yaml`
/// replaced by `developer` when given.
fn worker_project(developer: Option<&str>) {
    let projects = shelbi_state::projects_dir().unwrap();
    fs::create_dir_all(projects.join(PROJECT)).unwrap();
    fs::write(projects.join(format!("{PROJECT}.yaml")), WORKER_YAML).unwrap();
    shelbi_state::save_project_statuses(PROJECT, &shelbi_core::default_project_statuses()).unwrap();
    shelbi_state::materialize_default_agents(PROJECT).unwrap();
    if let Some(manifest) = developer {
        let dir = shelbi_state::agents_dir(PROJECT).unwrap().join("developer");
        fs::write(dir.join("agent.yaml"), manifest).unwrap();
    }
    // The relaunch paths read the issue's workflow from disk.
    let workflows = shelbi_state::workflows_dir(PROJECT).unwrap();
    fs::create_dir_all(&workflows).unwrap();
    fs::write(workflows.join("default.yaml"), DEFAULT_WORKFLOW).unwrap();
    put_issue("fix-login", "alpha");
}

const DEFAULT_WORKFLOW: &str = "\
name: default
statuses:
  - { id: backlog,     owner: user }
  - { id: todo,        owner: agent, agent: orchestrator }
  - { id: in-progress, owner: agent, agent: developer }
  - { id: review,      owner: user }
  - { id: done,        owner: user }
  - { id: canceled,    owner: user }
";

/// Seeds the local board directly. `#[cfg(test)]` is redundant here (this
/// whole file is the `switch::tests` module) but tells the board-seam gate,
/// which scans files without seeing that, it's a fixture.
#[cfg(test)]
fn put_issue(id: &str, workspace: &str) {
    let now = chrono::Utc::now();
    let issue = shelbi_core::Issue {
        id: id.into(),
        title: id.into(),
        column: shelbi_core::Column::in_progress(),
        priority: 0,
        assigned_to: Some(workspace.into()),
        workflow: None,
        branch: Some(format!("shelbi/{id}")),
        pr: None,
        depends_on: Vec::new(),
        prefers_machine: None,
        zen: None,
        launch: None,
        params: std::collections::BTreeMap::new(),
        created_at: now,
        updated_at: now,
    };
    shelbi_state::save_task(PROJECT, &issue, "Fix the login form.").unwrap();
}

fn developer_manifest() -> PathBuf {
    shelbi_state::agents_dir(PROJECT).unwrap().join("developer").join("agent.yaml")
}

/// A worker's live steps, faked: `busy` answers `mid_turn` from a script,
/// each relaunch records what the worker would launch on then, and
/// `came_up` answers from a script.
struct Worker {
    busy: RefCell<Vec<bool>>,
    up: RefCell<Vec<bool>>,
    handoff_text: Option<&'static str>,
    relaunched: RefCell<Vec<(SessionChoice, bool, Option<String>)>>,
    paused: RefCell<Duration>,
}

impl Worker {
    fn new(busy: &[bool], up: &[bool]) -> Worker {
        Worker {
            busy: RefCell::new(busy.iter().rev().copied().collect()),
            up: RefCell::new(up.iter().rev().copied().collect()),
            handoff_text: Some("Parser half done; next: the error path."),
            relaunched: RefCell::new(Vec::new()),
            paused: RefCell::new(Duration::ZERO),
        }
    }
}

impl WorkerOps for Worker {
    fn mid_turn(&self, _: &str, _: &WorkerSession) -> bool {
        self.busy.borrow_mut().pop().unwrap_or(false)
    }

    fn pause(&self, wait: Duration) {
        *self.paused.borrow_mut() += wait;
    }

    fn handoff(&self, _: &shelbi_core::Project, _: &WorkerSession) -> (HandoffOutcome, Option<String>) {
        match self.handoff_text {
            Some(text) => (HandoffOutcome::Written { path: "/tmp/h.md".into() }, Some(text.to_string())),
            None => (HandoffOutcome::Timeout, None),
        }
    }

    fn relaunch(&self, project: &str, w: &WorkerSession, continue_conversation: bool) -> Result<()> {
        // What a real launch would start on, and the handoff it would claim.
        let loaded = shelbi_state::load_project(project).unwrap();
        let launch = crate::workspace::resolve_session_launch(
            &loaded,
            &w.workspace,
            Some(&w.agent),
            &w.task,
            w.task_launch.as_ref(),
        )
        .unwrap();
        let kind = RunnerKind::detect(&launch.runner);
        let handoff = shelbi_state::session_runner::take_workspace_handoff(project, &w.workspace.name, &w.task);
        let model = worker_choice(&loaded, w).model;
        assert_eq!(worker_choice(&loaded, w).runner, kind, "the chip and the launch agree");
        self.relaunched.borrow_mut().push((SessionChoice { runner: kind, model }, continue_conversation, handoff));
        Ok(())
    }

    fn came_up(&self, _: &shelbi_core::Project, _: &WorkerSession) -> bool {
        self.up.borrow_mut().pop().unwrap_or(true)
    }
}

fn run_worker(
    ops: &Worker,
    runner: RunnerKind,
    model: Option<&str>,
    scope: SwitchScope,
) -> (std::result::Result<SwitchOutcome, String>, Vec<SwitchPhase>) {
    let mut phases = Vec::new();
    let result = switch_worker_with(ops, PROJECT, "alpha", runner, model, scope, &mut |p| phases.push(p));
    (result, phases)
}

#[test]
fn a_worker_switched_mid_issue_waits_hands_off_and_continues_for_this_session_only() {
    let _home = crate::test_lock::isolated_home();
    worker_project(None);
    let manifest_before = fs::read(developer_manifest()).unwrap();
    let project = shelbi_state::load_project(PROJECT).unwrap();
    let w = worker_session(&project, "alpha").unwrap();
    assert_eq!((w.task.as_str(), w.agent.as_str(), w.review), ("fix-login", "developer", false));
    let from = worker_choice(&project, &w);

    // Mid-turn for two checks, then idle.
    let ops = Worker::new(&[true, true, false], &[true]);
    let (result, phases) = run_worker(&ops, RunnerKind::Codex, Some("gpt-6.2"), SwitchScope::Session);
    let outcome = result.unwrap();
    assert_eq!(
        phases,
        [SwitchPhase::Saving, SwitchPhase::Waiting, SwitchPhase::Handoff, SwitchPhase::Starting]
    );
    assert_eq!(*ops.paused.borrow(), TURN_POLL * 2, "waited for the turn to end");
    assert_eq!(outcome.from, from);
    assert_eq!(outcome.to, choice(RunnerKind::Codex, Some("gpt-6.2")));

    // One relaunch, on the new runner, with a fresh conversation (the runner
    // changed) and the handoff in its prompt.
    let relaunched = ops.relaunched.borrow();
    assert_eq!(relaunched.len(), 1);
    assert_eq!(relaunched[0].0, choice(RunnerKind::Codex, Some("gpt-6.2")));
    assert!(!relaunched[0].1, "no --continue across runners");
    assert_eq!(relaunched[0].2.as_deref(), Some("Parser half done; next: the error path."));

    // The same issue, still in progress on alpha; the agent's default unchanged.
    let issue = shelbi_state::issue_store_for_project(&project).unwrap().get("fix-login").unwrap().unwrap();
    assert_eq!(issue.task.column, shelbi_core::Column::in_progress());
    assert_eq!(issue.task.assigned_to.as_deref(), Some("alpha"));
    assert_eq!(fs::read(developer_manifest()).unwrap(), manifest_before, "the Developer default is untouched");

    let log = events_log();
    assert!(log.contains("project=demo workspace=alpha agent-switch agent=developer result=waiting"), "{log}");
    assert!(log.contains("workspace=alpha agent-switch agent=developer result=ok"), "{log}");
    assert!(log.contains("to=codex/gpt-6.2 detail=written scope=session"), "{log}");
}

#[test]
fn the_override_ends_with_the_issue() {
    let _home = crate::test_lock::isolated_home();
    worker_project(None);
    let ops = Worker::new(&[], &[true]);
    run_worker(&ops, RunnerKind::Codex, None, SwitchScope::Session).0.unwrap();
    assert_eq!(launches_on("alpha", "fix-login"), RunnerKind::Codex, "the switched session");
    assert_eq!(launches_on("alpha", "next-issue"), RunnerKind::Claude, "the next issue starts on the Developer default");

    // The next issue's dispatch onto alpha removes it.
    put_issue("next-issue", "alpha");
    standing_down(|| crate::load::load_task_by_id(PROJECT, "next-issue"));
    assert!(alpha_override().is_none());
}

// --- "This session" ends with the session (`session-override-ends-on-bounce`).
// Each launch below runs while the project is quitting: it settles the
// override, then stands down at its cancellation check before it touches a
// worktree or a session.

/// `fix-login`'s Developer session on alpha switched to Codex, "This session".
fn switch_alpha_for_this_session() {
    let ops = Worker::new(&[], &[true]);
    run_worker(&ops, RunnerKind::Codex, None, SwitchScope::Session).0.unwrap();
    assert_eq!(launches_on("alpha", "fix-login"), RunnerKind::Codex);
}

fn alpha_override() -> Option<shelbi_state::session_runner::WorkspaceSessionRunner> {
    shelbi_state::session_runner::read_workspace_session_runner(PROJECT, "alpha")
}

/// The runner the Developer's session on `workspace` working `task` launches on.
fn launches_on(workspace: &str, task: &str) -> RunnerKind {
    let project = shelbi_state::load_project(PROJECT).unwrap();
    let ws = project.workspace(workspace).unwrap();
    let launch = crate::workspace::resolve_session_launch(&project, ws, Some("developer"), task, None).unwrap();
    RunnerKind::detect(&launch.runner)
}

/// Run `launch` while the project quits, so it goes no further than its
/// cancellation check, and check it got that far.
fn standing_down<T, E: std::fmt::Display>(launch: impl FnOnce() -> std::result::Result<T, E>) {
    let quit = crate::cancel::begin_quit(PROJECT);
    let result = launch();
    drop(quit);
    match result {
        Ok(_) => panic!("the launch got past its cancellation check"),
        Err(e) => {
            let e = e.to_string();
            assert!(e.contains("was cancelled before spawning"), "stood down for another reason: {e}");
        }
    }
}

/// Move `id` to `column`, assigned to `workspace`.
fn put_issue_at(id: &str, workspace: &str, column: shelbi_core::Column) {
    put_issue(id, workspace);
    let store = shelbi_state::issue_store_for(PROJECT).unwrap();
    store.move_status(id, &column, "test").unwrap();
}

#[test]
fn an_issue_bounced_back_to_its_workspace_starts_on_the_agent_default() {
    let _home = crate::test_lock::isolated_home();
    worker_project(None);
    switch_alpha_for_this_session();

    // fix-login goes to review, is bounced back to todo, and is dispatched
    // onto alpha again: a new session, though the same issue and workspace.
    put_issue_at("fix-login", "alpha", shelbi_core::Column::review());
    put_issue_at("fix-login", "alpha", shelbi_core::Column::in_progress());
    standing_down(|| crate::load::load_task_by_id(PROJECT, "fix-login"));
    assert!(alpha_override().is_none(), "the override file is gone");
    assert_eq!(launches_on("alpha", "fix-login"), RunnerKind::Claude);

    // `issue start` launches the same way.
    switch_alpha_for_this_session();
    let project = shelbi_state::load_project(PROJECT).unwrap();
    standing_down(|| {
        crate::workspace::start_workspace_on_task(crate::workspace::StartSpec {
            project: &project,
            workspace: project.workspace("alpha").unwrap(),
            task_id: "fix-login",
            checkout: &crate::branch::Checkout::Branch("shelbi/fix-login".into()),
            task_body: "",
            agent: Some("developer"),
            launch_override: None,
            fresh_dispatch: true,
            started_by: StartedBy::User,
        })
    });
    assert!(alpha_override().is_none());
}

#[test]
fn an_issue_bounced_onto_another_workspace_starts_on_the_agent_default() {
    let _home = crate::test_lock::isolated_home();
    worker_project(None);
    switch_alpha_for_this_session();
    let project = shelbi_state::load_project(PROJECT).unwrap();
    let mut beta = project.workspace("alpha").unwrap().clone();
    beta.name = "beta".into();
    standing_down(|| {
        crate::workspace::start_workspace_on_task(crate::workspace::StartSpec {
            project: &project,
            workspace: &beta,
            task_id: "fix-login",
            checkout: &crate::branch::Checkout::Branch("shelbi/fix-login".into()),
            task_body: "",
            agent: Some("developer"),
            launch_override: None,
            fresh_dispatch: true,
            started_by: StartedBy::User,
        })
    });
    let launch = crate::workspace::resolve_session_launch(&project, &beta, Some("developer"), "fix-login", None).unwrap();
    assert_eq!(RunnerKind::detect(&launch.runner), RunnerKind::Claude, "beta's session starts on the default");
}

#[test]
fn a_crash_relaunch_keeps_the_override() {
    let _home = crate::test_lock::isolated_home();
    worker_project(None);
    switch_alpha_for_this_session();
    let project = shelbi_state::load_project(PROJECT).unwrap();
    let alpha = project.workspace("alpha").unwrap();
    standing_down(|| match crate::poller::redispatch_workspace(&project, alpha, "fix-login") {
        Ok(crate::poller::Redispatch::Superseded(why)) => panic!("not relaunched: {why}"),
        other => other.map(|_| ()),
    });
    assert!(alpha_override().is_some());
    assert_eq!(launches_on("alpha", "fix-login"), RunnerKind::Codex);
}

#[test]
fn a_resume_and_the_switch_relaunch_keep_the_override() {
    let _home = crate::test_lock::isolated_home();
    worker_project(None);
    switch_alpha_for_this_session();
    let project = shelbi_state::load_project(PROJECT).unwrap();
    let alpha = project.workspace("alpha").unwrap();

    // The stranded slot's resume after quit and reopen (`issue resume` makes
    // the same launch).
    standing_down(|| crate::poller::resume_dev_workspace(&project, alpha, "fix-login"));
    assert!(alpha_override().is_some(), "resume");

    // The switch's own relaunch onto the new runner.
    let w = worker_session(&project, "alpha").unwrap();
    standing_down(|| relaunch_worker(PROJECT, &w, false));
    assert!(alpha_override().is_some(), "switch relaunch");
    assert_eq!(launches_on("alpha", "fix-login"), RunnerKind::Codex);
}

#[test]
fn a_review_slot_keeps_its_override_until_a_fresh_load() {
    use shelbi_state::session_runner::{read_workspace_session_runner, write_workspace_session_runner, WorkspaceSessionRunner};
    let _home = crate::test_lock::isolated_home();
    worker_project(None);
    put_issue_at("fix-login", "review-1", shelbi_core::Column::review());
    let over = WorkspaceSessionRunner {
        task: "fix-login".into(),
        agent: shelbi_state::REVIEW_AGENT.into(),
        runner: RunnerKind::Codex,
        model: None,
    };
    write_workspace_session_runner(PROJECT, "review-1", &over).unwrap();

    // A re-load onto the slot the issue owns is its session coming back (a
    // stranded slot's resume, the switch's relaunch).
    standing_down(|| crate::load::load_review_task(PROJECT, "fix-login", "review-1"));
    assert_eq!(read_workspace_session_runner(PROJECT, "review-1"), Some(over));

    // Rejected and re-dispatched to alpha, then back in review: its next
    // load onto review-1 is a new session.
    put_issue_at("fix-login", "alpha", shelbi_core::Column::review());
    standing_down(|| crate::load::load_review_task(PROJECT, "fix-login", "review-1"));
    assert!(read_workspace_session_runner(PROJECT, "review-1").is_none());
}

#[test]
fn a_worker_agent_default_is_saved_where_settings_shows_it() {
    let _home = crate::test_lock::isolated_home();
    worker_project(Some("name: developer\npreferred_runner: claude\nrunners:\n  claude:\n    model: opus\n"));
    let ops = Worker::new(&[], &[true]);
    let (result, _) = run_worker(&ops, RunnerKind::Claude, Some("sonnet"), SwitchScope::AgentDefault);
    assert_eq!(result.unwrap().to, choice(RunnerKind::Claude, Some("sonnet")));
    let config = shelbi_state::agents_config::AgentsConfig::load(PROJECT).unwrap();
    assert_eq!(config.agent("developer").unwrap().model(RunnerKind::Claude), Some("sonnet"));
    assert!(shelbi_state::session_runner::read_workspace_session_runner(PROJECT, "alpha").is_none());
    let relaunched = ops.relaunched.borrow();
    assert_eq!(relaunched[0].0, choice(RunnerKind::Claude, Some("sonnet")));
    assert!(relaunched[0].1, "same runner: the conversation carries over");
    assert!(events_log().contains("scope=default"));
}

#[test]
fn a_worker_that_wont_start_goes_back_to_its_previous_runner() {
    let _home = crate::test_lock::isolated_home();
    worker_project(None);
    let manifest_before = fs::read(developer_manifest()).unwrap();
    let ops = Worker::new(&[], &[false, true]);
    let (result, phases) = run_worker(&ops, RunnerKind::Codex, None, SwitchScope::AgentDefault);
    let error = result.unwrap_err();
    assert_eq!(
        phases,
        [SwitchPhase::Saving, SwitchPhase::Handoff, SwitchPhase::Starting, SwitchPhase::RollingBack]
    );
    assert!(error.starts_with("Couldn't start alpha on Codex: it exited as it started"), "{error}");
    assert!(error.ends_with("alpha is back on Claude Code."), "{error}");
    assert_eq!(fs::read(developer_manifest()).unwrap(), manifest_before, "byte for byte");
    let relaunched = ops.relaunched.borrow();
    assert_eq!(relaunched.len(), 2);
    assert_eq!(relaunched[1].0.runner, RunnerKind::Claude);
    assert_eq!(relaunched[1].2.as_deref(), Some("Parser half done; next: the error path."), "the handoff goes along");
    assert!(events_log().contains("workspace=alpha agent-switch agent=developer result=rolled-back"));
}

#[test]
fn a_worker_still_busy_after_the_wait_changes_nothing() {
    let _home = crate::test_lock::isolated_home();
    worker_project(None);
    let polls = (TURN_WAIT.as_secs() / TURN_POLL.as_secs()) as usize + 2;
    let ops = Worker::new(&vec![true; polls], &[]);
    let (result, phases) = run_worker(&ops, RunnerKind::Codex, None, SwitchScope::Session);
    assert!(result.unwrap_err().starts_with("alpha was still mid-turn after 10 minutes"));
    assert_eq!(phases, [SwitchPhase::Saving, SwitchPhase::Waiting]);
    assert!(ops.relaunched.borrow().is_empty());
    assert!(shelbi_state::session_runner::read_workspace_session_runner(PROJECT, "alpha").is_none());
}

#[test]
fn a_harness_the_agent_doesnt_allow_is_refused() {
    let _home = crate::test_lock::isolated_home();
    worker_project(Some("name: developer\npreferred_runner: claude\nrequires:\n  runner_kinds: [claude, codex]\n"));
    let ops = Worker::new(&[], &[]);
    let (result, phases) = run_worker(&ops, RunnerKind::OpenCode, None, SwitchScope::Session);
    let error = result.unwrap_err();
    assert!(error.starts_with("The Developer agent doesn't run on OpenCode"), "{error}");
    assert_eq!(phases, [SwitchPhase::Saving]);
    assert!(ops.relaunched.borrow().is_empty());
}

#[test]
fn an_agent_default_under_a_project_pin_is_refused() {
    let _home = crate::test_lock::isolated_home();
    worker_project(None);
    let yaml = shelbi_state::projects_dir().unwrap().join(format!("{PROJECT}.yaml"));
    fs::write(&yaml, format!("{WORKER_YAML}agents:\n  developer:\n    runner: claude\n")).unwrap();
    let ops = Worker::new(&[], &[]);
    let (result, _) = run_worker(&ops, RunnerKind::Codex, None, SwitchScope::AgentDefault);
    assert!(result.unwrap_err().starts_with("The project's settings pin the Developer agent to Claude Code"));
    // This session only isn't under the pin.
    let ops = Worker::new(&[], &[true]);
    assert_eq!(run_worker(&ops, RunnerKind::Codex, None, SwitchScope::Session).0.unwrap().to.runner, RunnerKind::Codex);
}

#[test]
fn an_idle_workspace_has_no_session_to_switch() {
    let _home = crate::test_lock::isolated_home();
    worker_project(None);
    let ops = Worker::new(&[], &[]);
    let mut phases = Vec::new();
    let result = switch_worker_with(&ops, PROJECT, "review-1", RunnerKind::Codex, None, SwitchScope::Session, &mut |p| {
        phases.push(p)
    });
    assert_eq!(result.unwrap_err(), "review-1 isn't working an issue, so there's no session to switch.");
    assert!(phases.is_empty());
}
