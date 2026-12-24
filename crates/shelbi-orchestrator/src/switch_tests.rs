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
    out_of_usage: bool,
    /// Its conversation can be read.
    takeover: Option<Takeover>,
    up: RefCell<Vec<bool>>,
    replaced: RefCell<Vec<OrchestratorChoice>>,
}

impl Ops {
    fn new(up: &[bool]) -> Ops {
        Ops {
            handoff_refuses: false,
            out_of_usage: false,
            takeover: None,
            up: RefCell::new(up.iter().rev().copied().collect()),
            replaced: RefCell::new(Vec::new()),
        }
    }
}

fn unreadable(takeover: &Option<Takeover>) -> std::result::Result<Takeover, String> {
    takeover.clone().ok_or_else(|| "there is no saved conversation".into())
}

impl SwitchOps for Ops {
    fn take_over(&self, _: &str) -> std::result::Result<Takeover, String> {
        unreadable(&self.takeover)
    }

    fn limit(&self, _: &str, _: RunnerKind) -> Option<SessionLimit> {
        self.out_of_usage.then(SessionLimit::default)
    }

    fn handoff(
        &self,
        project: &str,
        runner: RunnerKind,
        skip: &dyn Fn() -> Option<SkipReason>,
    ) -> Result<HandoffOutcome> {
        if self.handoff_refuses {
            return Err(Error::Other("the project YAML doesn't load".into()));
        }
        crate::handoff::request_orchestrator_handoff_unless(project, Some(runner), skip)
    }

    fn replace(&self, project: &str) -> Result<()> {
        let now = current_choice(project).unwrap();
        if now.runner != RunnerKind::Claude {
            // As the launch of a runner Shelbi doesn't name conversations for does.
            shelbi_state::forget_orchestrator_session(project).unwrap();
        }
        self.replaced.borrow_mut().push(now);
        Ok(())
    }

    fn came_up(&self, _project: &str, _: chrono::DateTime<chrono::Utc>) -> bool {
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
    let to = SwitchTo { runner, model, scope, without_handoff: false };
    let result = switch_orchestrator_with(ops, PROJECT, to, &mut |p| phases.push(p));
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
    assert_eq!(phases, [SwitchPhase::Reading, SwitchPhase::Saving, SwitchPhase::Handoff, SwitchPhase::Starting]);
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
    let conversation = shelbi_state::begin_orchestrator_session(PROJECT, RunnerKind::Claude, None).unwrap();

    let ops = Ops::new(&[false, true]);
    let (result, phases) = run(&ops, RunnerKind::Codex, Some("gpt-5"));
    let error = result.unwrap_err();
    assert_eq!(
        phases,
        [SwitchPhase::Reading, SwitchPhase::Saving, SwitchPhase::Handoff, SwitchPhase::Starting, SwitchPhase::RollingBack]
    );
    assert!(error.starts_with("Couldn't start Codex on gpt-5: it exited as it started"), "{error}");
    assert!(error.ends_with("The orchestrator is back on Claude Code on opus."), "{error}");
    assert_eq!(
        *ops.replaced.borrow(),
        [choice(RunnerKind::Codex, Some("gpt-5")), choice(RunnerKind::Claude, Some("opus"))],
        "tried the new runner, then relaunched the old one"
    );
    assert_eq!((fs::read(&yaml_path).unwrap(), fs::read(&manifest_path).unwrap()), before, "byte for byte");
    let recorded = shelbi_state::load_orchestrator_session(PROJECT).unwrap().unwrap();
    assert_eq!(recorded.id, Some(conversation), "Claude goes back to its conversation");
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
    assert_eq!(phases, [SwitchPhase::Reading, SwitchPhase::Saving, SwitchPhase::Handoff]);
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
    assert_eq!(phases, [SwitchPhase::Reading, SwitchPhase::Saving]);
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
    assert_eq!(phases, [SwitchPhase::Reading, SwitchPhase::Saving, SwitchPhase::Handoff, SwitchPhase::Starting]);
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
    assert_eq!(phases, [SwitchPhase::Reading, SwitchPhase::Saving, SwitchPhase::Handoff, SwitchPhase::Starting]);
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
    /// Its conversation can be read.
    takeover: Option<Takeover>,
    /// What `session` answers in turn; the last one from then on.
    sessions: RefCell<Vec<SlotSession>>,
    /// `limit` finds one from this look on.
    limited_from: Option<usize>,
    looks: std::cell::Cell<usize>,
    /// The user chooses Switch without handoff during the first pause.
    skip_on_pause: bool,
    asked_for_handoff: std::cell::Cell<bool>,
    relaunched: RefCell<Vec<(SessionChoice, bool, Option<WorkspaceHandoff>)>>,
    paused: RefCell<Duration>,
}

impl Worker {
    fn new(busy: &[bool], up: &[bool]) -> Worker {
        Worker {
            busy: RefCell::new(busy.iter().rev().copied().collect()),
            up: RefCell::new(up.iter().rev().copied().collect()),
            handoff_text: Some("Parser half done; next: the error path."),
            takeover: None,
            sessions: RefCell::new(vec![SlotSession::Live("one".into())]),
            limited_from: None,
            looks: Default::default(),
            skip_on_pause: false,
            asked_for_handoff: Default::default(),
            relaunched: RefCell::new(Vec::new()),
            paused: RefCell::new(Duration::ZERO),
        }
    }
}

impl WorkerOps for Worker {
    fn take_over(
        &self,
        _: &shelbi_core::Project,
        _: &WorkerSession,
        _: RunnerKind,
    ) -> std::result::Result<Takeover, String> {
        unreadable(&self.takeover)
    }

    fn mid_turn(&self, _: &str, _: &WorkerSession) -> bool {
        self.busy.borrow_mut().pop().unwrap_or(false)
    }

    fn session(&self, _: &shelbi_core::Project, _: &WorkerSession) -> SlotSession {
        let mut sessions = self.sessions.borrow_mut();
        if sessions.len() > 1 {
            return sessions.remove(0);
        }
        sessions[0].clone()
    }

    fn limit(&self, _: &shelbi_core::Project, _: &WorkerSession, _: RunnerKind) -> Option<SessionLimit> {
        let look = self.looks.replace(self.looks.get() + 1);
        self.limited_from.is_some_and(|from| look >= from).then(SessionLimit::default)
    }

    fn pause(&self, wait: Duration, _: &Control) {
        *self.paused.borrow_mut() += wait;
        if self.skip_on_pause {
            assert!(skip_handoff(PROJECT, &SwitchSession::Workspace { workspace: "alpha".into() }));
        }
    }

    fn handoff(
        &self,
        _: &shelbi_core::Project,
        _: &WorkerSession,
        _: RunnerKind,
        skip: &dyn Fn() -> Option<SkipReason>,
    ) -> (HandoffOutcome, Option<String>) {
        self.asked_for_handoff.set(true);
        if let Some(reason) = skip() {
            return (HandoffOutcome::Skipped(reason), None);
        }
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

    fn came_up(&self, _: &shelbi_core::Project, _: &WorkerSession, _: chrono::DateTime<chrono::Utc>) -> bool {
        self.up.borrow_mut().pop().unwrap_or(true)
    }
}

fn written(text: &str) -> WorkspaceHandoff {
    WorkspaceHandoff::Written(text.into())
}

fn run_worker(
    ops: &Worker,
    runner: RunnerKind,
    model: Option<&str>,
    scope: SwitchScope,
) -> (std::result::Result<SwitchOutcome, String>, Vec<SwitchPhase>) {
    let mut phases = Vec::new();
    let to = SwitchTo { runner, model, scope, without_handoff: false };
    let result = switch_worker_with(ops, PROJECT, "alpha", to, &mut |p| phases.push(p));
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
        [SwitchPhase::Reading, SwitchPhase::Saving, SwitchPhase::Waiting, SwitchPhase::Handoff, SwitchPhase::Starting]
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
    assert_eq!(relaunched[0].2, Some(written("Parser half done; next: the error path.")));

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
        Ok(crate::poller::Redispatch::StoodAside(why)) => Err::<(), _>(why),
        other => panic!("not relaunched: {other:?}"),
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
    standing_down(|| {
        crate::poller::resume_dev_workspace(&project, alpha, "fix-login", shelbi_state::ResumeReason::Quit)
    });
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
        [SwitchPhase::Reading, SwitchPhase::Saving, SwitchPhase::Handoff, SwitchPhase::Starting, SwitchPhase::RollingBack]
    );
    assert!(error.starts_with("Couldn't start alpha on Codex: it exited as it started"), "{error}");
    assert!(error.ends_with("alpha is back on Claude Code."), "{error}");
    assert_eq!(fs::read(developer_manifest()).unwrap(), manifest_before, "byte for byte");
    let relaunched = ops.relaunched.borrow();
    assert_eq!(relaunched.len(), 2);
    assert_eq!(relaunched[1].0.runner, RunnerKind::Claude);
    assert_eq!(relaunched[1].2, Some(written("Parser half done; next: the error path.")), "the handoff goes along");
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
    assert_eq!(phases, [SwitchPhase::Reading, SwitchPhase::Saving, SwitchPhase::Waiting]);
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
    assert!(phases.is_empty());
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
    let to = SwitchTo { runner: RunnerKind::Codex, model: None, scope: SwitchScope::Session, without_handoff: false };
    let result = switch_worker_with(&ops, PROJECT, "review-1", to, &mut |p| phases.push(p));
    assert_eq!(result.unwrap_err(), "review-1 isn't working an issue, so there's no session to switch.");
    assert!(phases.is_empty());
}

// ---------------------------------------------------------------------------
// Coming up (the rollback after a handoff `timeout`)

/// What a launch looks like to a probe: nothing until the session's process has
/// written its record, then whatever `after` says.
fn launched(up_after: usize, after: Liveness) -> impl FnMut() -> Liveness {
    let mut probes = 0;
    move || {
        probes += 1;
        match probes {
            n if n <= up_after => Liveness::Dead,
            n if n == up_after + 1 => Liveness::Alive,
            _ => after.clone(),
        }
    }
}

#[test]
fn a_session_not_up_yet_when_its_launch_returns_has_not_died() {
    let settle = Duration::from_millis(30);
    let patient = Duration::from_secs(60);
    assert!(stays_up(launched(3, Liveness::Alive), || false, patient, settle));
    // One that came up and exited, exited before it was ever seen, or never came up.
    assert!(!stays_up(launched(3, Liveness::Dead), || false, patient, Duration::from_secs(60)));
    assert!(!stays_up(|| Liveness::Dead, || true, patient, settle));
    assert!(!stays_up(|| Liveness::Dead, || false, Duration::from_millis(30), settle));
    // A machine that stops answering hasn't lost its session.
    let unreachable = Liveness::Unreachable { reason: "offline".into() };
    assert!(stays_up(launched(0, unreachable.clone()), || false, patient, settle));
    assert!(!stays_up(move || unreachable.clone(), || false, Duration::from_millis(30), settle));
}

// ---------------------------------------------------------------------------
// Without a handoff

fn orchestrator_without_handoff(ops: &Ops, without_handoff: bool) -> SwitchOutcome {
    let to = SwitchTo { runner: RunnerKind::Codex, model: None, scope: SwitchScope::Session, without_handoff };
    switch_orchestrator_with(ops, PROJECT, to, &mut |_| {}).unwrap()
}

/// What the next orchestrator launch is handed.
fn next_orchestrator_reads() -> String {
    let claim = shelbi_state::claim_orchestrator_handoff(PROJECT).unwrap().expect("a note to read");
    let text = claim.contents().to_string();
    claim.commit();
    text
}

#[test]
fn an_orchestrator_out_of_usage_is_replaced_without_a_handoff_and_no_older_one_passes_for_it() {
    let _home = crate::test_lock::isolated_home();
    project("claude", "name: orchestrator\n");
    let handoff = shelbi_state::orchestrator_handoff_path(PROJECT).unwrap();
    fs::create_dir_all(handoff.parent().unwrap()).unwrap();
    fs::write(&handoff, "LAST WEEK").unwrap();

    let mut ops = Ops::new(&[true]);
    ops.out_of_usage = true;
    let outcome = orchestrator_without_handoff(&ops, false);
    assert_eq!(outcome.handoff, HandoffOutcome::Skipped(SkipReason::UsageLimit));
    assert_eq!(*ops.replaced.borrow(), [choice(RunnerKind::Codex, None)]);
    let text = next_orchestrator_reads();
    assert!(text.contains("No handoff from the previous orchestrator") && text.contains("out of usage"), "{text}");
    assert!(!text.contains("LAST WEEK"), "{text}");
    let log = events_log();
    assert!(log.contains("result=ok from=claude to=codex detail=skipped-usage-limit"), "{log}");
}

#[test]
fn an_orchestrator_switched_without_handoff_by_the_user_says_so() {
    let _home = crate::test_lock::isolated_home();
    project("claude", "name: orchestrator\n");
    let ops = Ops::new(&[true]);
    assert_eq!(orchestrator_without_handoff(&ops, true).handoff, HandoffOutcome::Skipped(SkipReason::ByUser));
    assert!(next_orchestrator_reads().contains("the user chose to go on without one"));
    assert!(events_log().contains("detail=skipped-by-user"));
}

#[test]
fn a_skipped_handoff_still_hands_the_codex_queue_over() {
    let _home = crate::test_lock::isolated_home();
    project("codex", "name: orchestrator\npreferred_runner: codex\n");
    let marker = thread_marker();
    crate::wake::seed_codex_queue(
        PROJECT,
        &[crate::wake::SeedBatch {
            from: 0,
            through: 100,
            lines: &["2026-12-08T09:05:00Z project=demo task=fix-login backlog -> ready to_category=ready"],
            delivered_to: None,
        }],
    )
    .unwrap();
    let mut ops = Ops::new(&[true]);
    ops.out_of_usage = true;
    let outcome = run(&ops, RunnerKind::Claude, None).0.unwrap();
    assert_eq!(outcome.handoff, HandoffOutcome::Skipped(SkipReason::UsageLimit));
    assert!(!marker.exists());
    let text = next_orchestrator_reads();
    assert!(text.contains("task=fix-login backlog -> ready") && text.contains("No handoff"), "{text}");
}

#[test]
fn a_worker_stopped_mid_turn_by_its_limit_is_switched_at_once() {
    let _home = crate::test_lock::isolated_home();
    worker_project(None);
    // An older switch's handoff that no launch claimed.
    shelbi_state::session_runner::write_workspace_handoff(PROJECT, "alpha", "fix-login", &written("OLD")).unwrap();
    let mut ops = Worker::new(&[true; 400], &[true]);
    ops.limited_from = Some(0);
    let (result, phases) = run_worker(&ops, RunnerKind::Codex, None, SwitchScope::Session);
    assert_eq!(result.unwrap().handoff, HandoffOutcome::Skipped(SkipReason::UsageLimit));
    assert_eq!(phases, [SwitchPhase::Reading, SwitchPhase::Saving, SwitchPhase::Starting]);
    assert_eq!(*ops.paused.borrow(), Duration::ZERO, "no wait for the turn");
    assert!(!ops.asked_for_handoff.get());
    assert_eq!(ops.relaunched.borrow()[..], [(choice(RunnerKind::Codex, None), false, Some(WorkspaceHandoff::Missing))]);

    let project = shelbi_state::load_project(PROJECT).unwrap();
    let issue = shelbi_state::issue_store_for_project(&project).unwrap().get("fix-login").unwrap().unwrap();
    assert_eq!(issue.task.column, shelbi_core::Column::in_progress());
    assert_eq!(issue.task.branch.as_deref(), Some("shelbi/fix-login"));
    assert!(events_log().contains("to=codex detail=skipped-usage-limit scope=session"));
}

#[test]
fn a_limit_reached_while_the_switch_waits_ends_the_wait() {
    let _home = crate::test_lock::isolated_home();
    worker_project(None);
    let mut ops = Worker::new(&[true; 400], &[true]);
    ops.limited_from = Some(3);
    let (result, _) = run_worker(&ops, RunnerKind::Claude, Some("sonnet"), SwitchScope::Session);
    assert_eq!(result.unwrap().handoff, HandoffOutcome::Skipped(SkipReason::UsageLimit));
    assert_eq!(*ops.paused.borrow(), TURN_POLL * 3);
    assert!(ops.relaunched.borrow()[0].1, "another model of the same runner keeps the conversation");
}

#[test]
fn the_user_can_end_the_wait_for_a_turn() {
    let _home = crate::test_lock::isolated_home();
    worker_project(None);
    let mut ops = Worker::new(&[true; 400], &[true]);
    ops.skip_on_pause = true;
    let (result, phases) = run_worker(&ops, RunnerKind::Codex, None, SwitchScope::Session);
    assert_eq!(result.unwrap().handoff, HandoffOutcome::Skipped(SkipReason::ByUser));
    assert_eq!(phases, [SwitchPhase::Reading, SwitchPhase::Saving, SwitchPhase::Waiting, SwitchPhase::Starting]);
    assert_eq!(*ops.paused.borrow(), TURN_POLL);
    assert!(events_log().contains("detail=skipped-by-user"));
    let alpha = SwitchSession::Workspace { workspace: "alpha".into() };
    assert!(!skip_handoff(PROJECT, &alpha), "the switch is over");
}

#[test]
fn a_wait_ends_as_soon_as_the_user_says_so() {
    let running = Running::begin("wakes", None).unwrap();
    assert!(Running::begin("wakes", None).is_err(), "one switch of a session at a time");
    let control = running.control.clone();
    let started = Instant::now();
    let waiter = std::thread::spawn(move || control.wait(Duration::from_secs(600)));
    assert!(skip_handoff("wakes", &SwitchSession::Orchestrator));
    waiter.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(300));
    assert_eq!(Skip::new(&running.control, false, &|| false).while_waiting(), Some(SkipReason::ByUser));
}

#[test]
fn a_session_that_exits_ends_the_wait() {
    let _home = crate::test_lock::isolated_home();
    worker_project(None);
    // Its saved status still says it's working.
    let mut ops = Worker::new(&[true; 400], &[true]);
    ops.handoff_text = None;
    ops.sessions = RefCell::new(vec![SlotSession::Live("one".into()), SlotSession::Live("one".into()), SlotSession::Gone]);
    let (result, _) = run_worker(&ops, RunnerKind::Codex, None, SwitchScope::Session);
    result.unwrap();
    assert_eq!(*ops.paused.borrow(), TURN_POLL, "not the full ten minutes");
    assert_eq!(ops.relaunched.borrow()[0].2, Some(WorkspaceHandoff::Missing));
    assert!(events_log().contains("result=waited"));
}

#[test]
fn a_session_relaunched_during_the_wait_is_the_switched_one() {
    let _home = crate::test_lock::isolated_home();
    worker_project(None);
    let ops = Worker::new(&[true; 400], &[true]);
    *ops.sessions.borrow_mut() =
        vec![SlotSession::Live("one".into()), SlotSession::Unknown, SlotSession::Live("two".into())];
    let (result, _) = run_worker(&ops, RunnerKind::Codex, None, SwitchScope::Session);
    assert_eq!(result.unwrap().to, choice(RunnerKind::Codex, None));
    assert_eq!(*ops.paused.borrow(), TURN_POLL);
    // It was launched on the saved choice, so it isn't restarted or asked.
    assert!(ops.relaunched.borrow().is_empty());
    assert!(!ops.asked_for_handoff.get());
    assert!(alpha_override().is_some());
}

#[test]
fn a_worker_that_finishes_while_the_switch_waits_is_left_finished() {
    struct Finishes(Worker);
    impl WorkerOps for Finishes {
        fn take_over(
            &self,
            project: &shelbi_core::Project,
            w: &WorkerSession,
            runner: RunnerKind,
        ) -> std::result::Result<Takeover, String> {
            self.0.take_over(project, w, runner)
        }
        fn mid_turn(&self, project: &str, w: &WorkerSession) -> bool {
            self.0.mid_turn(project, w)
        }
        fn session(&self, project: &shelbi_core::Project, w: &WorkerSession) -> SlotSession {
            self.0.session(project, w)
        }
        fn limit(&self, _: &shelbi_core::Project, _: &WorkerSession, _: RunnerKind) -> Option<SessionLimit> {
            None
        }
        fn pause(&self, _: Duration, _: &Control) {
            put_issue_at("fix-login", "alpha", shelbi_core::Column::review());
        }
        fn handoff(
            &self,
            _: &shelbi_core::Project,
            _: &WorkerSession,
            _: RunnerKind,
            _: &dyn Fn() -> Option<SkipReason>,
        ) -> (HandoffOutcome, Option<String>) {
            panic!("nothing to ask")
        }
        fn relaunch(&self, _: &str, _: &WorkerSession, _: bool) -> Result<()> {
            panic!("nothing to relaunch")
        }
        fn came_up(&self, _: &shelbi_core::Project, _: &WorkerSession, _: chrono::DateTime<chrono::Utc>) -> bool {
            true
        }
    }
    let _home = crate::test_lock::isolated_home();
    worker_project(None);
    let ops = Finishes(Worker::new(&[true, false], &[]));
    let to = SwitchTo { runner: RunnerKind::Codex, model: None, scope: SwitchScope::Session, without_handoff: false };
    let error = switch_worker_with(&ops, PROJECT, "alpha", to, &mut |_| {}).unwrap_err();
    assert!(error.starts_with("alpha finished its work on `fix-login`"), "{error}");
    assert!(alpha_override().is_none());
}

#[test]
fn a_worker_switched_without_handoff_that_wont_start_goes_back_and_is_told_too() {
    let _home = crate::test_lock::isolated_home();
    worker_project(None);
    let mut ops = Worker::new(&[], &[false, true]);
    ops.limited_from = Some(0);
    let error = run_worker(&ops, RunnerKind::Codex, None, SwitchScope::Session).0.unwrap_err();
    assert!(error.ends_with("alpha is back on Claude Code."), "{error}");
    let relaunched = ops.relaunched.borrow();
    assert_eq!(relaunched[1].0.runner, RunnerKind::Claude);
    assert_eq!(relaunched[1].2, Some(WorkspaceHandoff::Missing));
}

/// The old session's pause, and the resume the poller scheduled for its reset,
/// end with it.
#[test]
fn a_switch_ends_the_old_sessions_pause() {
    let _home = crate::test_lock::isolated_home();
    worker_project(None);
    let now = chrono::Utc::now();
    let paused = shelbi_state::WorkspaceStatus {
        workspace: "alpha".into(),
        current_task: Some("fix-login".into()),
        state: shelbi_state::WorkspaceState::Paused,
        last_transition: now,
        last_seen: now,
        agent_session: None,
        pause: Some(shelbi_state::PauseDetail { limit: Some("weekly".into()), ..Default::default() }),
    };
    shelbi_state::save_workspace_status(PROJECT, &paused).unwrap();
    let before = session_generation(PROJECT, "alpha");
    let resumes = || crate::poller::limit_resume_owns_session(PROJECT, "alpha", "fix-login", before);
    assert!(resumes(), "the scheduled resume would go to the old session");
    let switching = Running::begin(PROJECT, Some("alpha")).unwrap();
    assert!(!resumes(), "not while it's being switched");
    drop(switching);
    let mut ops = Worker::new(&[], &[true]);
    ops.limited_from = Some(0);
    run_worker(&ops, RunnerKind::Codex, None, SwitchScope::Session).0.unwrap();
    let status = shelbi_state::load_workspace_status(PROJECT, "alpha").unwrap().unwrap();
    assert_eq!(status.state, shelbi_state::WorkspaceState::Working);
    assert_eq!(status.pause, None);
    assert_ne!(session_generation(PROJECT, "alpha"), before);
    assert!(!resumes(), "nor to the new session");
}

// ---------------------------------------------------------------------------
// Taking over from the saved conversation

fn saved(runner: RunnerKind) -> Option<Takeover> {
    Some(Takeover { path: "/tmp/previous-session.md".into(), runner, id: "session-1".into() })
}

/// Codex's queue still goes over, and the next orchestrator is sent to the
/// conversation instead of being told there is nothing.
#[test]
fn an_orchestrator_whose_conversation_can_be_read_is_asked_for_nothing() {
    let _home = crate::test_lock::isolated_home();
    project("codex", "name: orchestrator\npreferred_runner: codex\n");
    let marker = thread_marker();
    crate::wake::seed_codex_queue(
        PROJECT,
        &[crate::wake::SeedBatch {
            from: 0,
            through: 100,
            lines: &["2026-12-08T09:05:00Z project=demo task=fix-login backlog -> ready to_category=ready"],
            delivered_to: None,
        }],
    )
    .unwrap();
    fs::write(shelbi_state::orchestrator_handoff_path(PROJECT).unwrap(), "an older handoff\n").unwrap();

    // Out of usage or not makes no difference, and nothing may ask.
    let mut ops = Ops::new(&[true]);
    ops.takeover = saved(RunnerKind::Codex);
    ops.out_of_usage = true;
    ops.handoff_refuses = true;
    let (result, phases) = run(&ops, RunnerKind::Claude, None);
    let outcome = result.unwrap();
    assert_eq!(phases, [SwitchPhase::Reading, SwitchPhase::Saving, SwitchPhase::Starting]);
    assert_eq!(outcome.handoff, HandoffOutcome::Conversation { path: "/tmp/previous-session.md".into() });
    assert!(!marker.exists(), "the Codex thread is archived");

    let text = next_orchestrator_reads();
    let handoff = takeover::Handoff::parse(&text);
    let notes = handoff.notes.as_deref().unwrap();
    assert!(notes.contains("task=fix-login backlog -> ready"), "{notes}");
    assert!(!text.contains("an older handoff") && !text.contains("No handoff"), "{text}");
    let told = handoff.takeover(None).expect("the takeover");
    assert!(told.contains("`/tmp/previous-session.md`") && told.contains("running on Codex"), "{told}");
    assert!(events_log().contains("orchestrator-switch result=ok from=codex to=claude detail=conversation"));
}

#[test]
fn a_codex_orchestrator_that_keeps_its_thread_is_not_sent_to_a_copy_of_it() {
    let _home = crate::test_lock::isolated_home();
    project("codex", "name: orchestrator\npreferred_runner: codex\n");
    thread_marker();
    let mut ops = Ops::new(&[true]);
    ops.takeover = saved(RunnerKind::Codex);
    assert_eq!(run(&ops, RunnerKind::Codex, Some("gpt-5")).0.unwrap().handoff, HandoffOutcome::NativeThread);
    assert!(shelbi_state::claim_orchestrator_handoff(PROJECT).unwrap().is_none());
}

/// The new runner's launch has claimed the word about the conversation by the
/// time it dies, and a Codex thread that was archived doesn't come back.
#[test]
fn an_orchestrator_put_back_after_a_failed_start_can_take_over_too() {
    let _home = crate::test_lock::isolated_home();
    project("codex", "name: orchestrator\npreferred_runner: codex\n");
    thread_marker();
    struct Claims(Ops, RefCell<Vec<String>>);
    impl SwitchOps for Claims {
        fn take_over(&self, project: &str) -> std::result::Result<Takeover, String> {
            self.0.take_over(project)
        }
        fn limit(&self, project: &str, runner: RunnerKind) -> Option<SessionLimit> {
            self.0.limit(project, runner)
        }
        fn handoff(&self, _: &str, _: RunnerKind, _: &dyn Fn() -> Option<SkipReason>) -> Result<HandoffOutcome> {
            panic!("nothing to ask")
        }
        fn replace(&self, project: &str) -> Result<()> {
            self.1.borrow_mut().push(next_orchestrator_reads());
            self.0.replace(project)
        }
        fn came_up(&self, project: &str, since: chrono::DateTime<chrono::Utc>) -> bool {
            self.0.came_up(project, since)
        }
    }
    let mut ops = Ops::new(&[false, true]);
    ops.takeover = saved(RunnerKind::Codex);
    let ops = Claims(ops, RefCell::default());
    let to = SwitchTo { runner: RunnerKind::Claude, model: None, scope: SwitchScope::Session, without_handoff: false };
    let error = switch_orchestrator_with(&ops, PROJECT, to, &mut |_| {}).unwrap_err();
    assert!(error.ends_with("The orchestrator is back on Codex."), "{error}");
    let read = ops.1.borrow();
    assert_eq!(read.len(), 2);
    assert!(read.iter().all(|text| takeover::Handoff::parse(text).takeover(None).is_some()), "{read:?}");
}

#[test]
fn a_worker_whose_conversation_can_be_read_is_replaced_mid_turn_without_a_word() {
    let _home = crate::test_lock::isolated_home();
    worker_project(None);
    let mut ops = Worker::new(&[true; 400], &[false, true]);
    ops.takeover = saved(RunnerKind::Claude);
    let (result, phases) = run_worker(&ops, RunnerKind::Codex, None, SwitchScope::Session);
    assert_eq!(
        phases,
        [SwitchPhase::Reading, SwitchPhase::Saving, SwitchPhase::Starting, SwitchPhase::RollingBack]
    );
    assert!(result.unwrap_err().ends_with("alpha is back on Claude Code."));
    assert!(ops.paused.borrow().is_zero() && !ops.asked_for_handoff.get());
    // Both the new session and the one put back are given it.
    let file = WorkspaceHandoff::Conversation(saved(RunnerKind::Claude).unwrap().file());
    let given: Vec<_> = ops.relaunched.borrow().iter().map(|(on, _, left)| (on.runner, left.clone())).collect();
    assert_eq!(given, [(RunnerKind::Codex, Some(file.clone())), (RunnerKind::Claude, Some(file))]);
}
