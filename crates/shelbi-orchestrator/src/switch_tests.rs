//! The provider switch against a disposable `SHELBI_HOME`: real saves, the
//! real handoff preflight (and its Codex queue handover), and a fake for the
//! two steps that would spawn or kill a session. No hub socket, no daemon, no
//! live orchestrator is reached: the handoff finds no `shelbi-demo` session in
//! the throwaway home and proceeds as `PaneNotAlive`.

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;

use shelbi_core::RunnerKind;
use shelbi_proto::control::SwitchPhase;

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
    let mut phases = Vec::new();
    let result = switch_with(ops, PROJECT, runner, model, &mut |p| phases.push(p));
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
