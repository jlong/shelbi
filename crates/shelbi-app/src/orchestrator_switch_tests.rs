use super::*;
use shelbi_proto::control::{SwitchScope, SwitchSession};
use crate::settings::agents::fixture::Home;

const PROJECT: &str = "osw";

fn home(tag: &str) -> Home {
    let lock = crate::test_env::ENV_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Home::new(&format!("osw-{tag}"), PROJECT, lock)
}

fn loaded() -> SwitchState {
    let mut state = SwitchState::new(PROJECT);
    state.loaded(AgentsConfig::load(PROJECT).map_err(|e| e.to_string()));
    assert!(state.is_loaded(), "{:?}", state.model().error);
    state
}

#[test]
fn the_chip_names_the_runner_and_model_the_orchestrator_runs_on() {
    assert_eq!(chip_label(RunnerKind::Claude, Some("opus")), "Claude Code · Opus");
    assert_eq!(chip_label(RunnerKind::Codex, Some("gpt-5")), "Codex · GPT-5");
    assert_eq!(chip_label(RunnerKind::Codex, None), "Codex");
    assert_eq!(chip_label(RunnerKind::OpenCode, Some("anthropic/claude-sonnet-5-5")), "OpenCode · anthropic/claude-sonnet-5-5");

    let _home = home("chip");
    let unread = SwitchState::new(PROJECT);
    assert_eq!(unread.model().chip, None);
    assert!(unread.model().loading);
    let state = loaded();
    let (runner, model) = state.current().unwrap();
    assert_eq!(runner, RunnerKind::Claude);
    assert_eq!(state.model().chip, Some(chip_label(runner, model.as_deref())));
}

#[test]
fn a_switch_runs_once_reports_its_phases_and_closes() {
    let _home = home("run");
    let mut state = loaded();
    let (_, from_model) = state.current().unwrap();
    assert!(state.begin().is_none(), "the panel isn't open");
    state.open();
    assert!(state.is_open());
    assert_eq!(state.runner(), RunnerKind::Claude, "starts on the current choice");
    assert_eq!(state.model_choice(), from_model.as_deref());
    let model = state.model();
    assert!(!model.can_switch, "nothing to switch to yet");
    assert_eq!((model.cancel_label.as_str(), model.switch_label.as_str()), (CANCEL, SWITCH));
    assert!(state.begin().is_none());

    state.select_runner(RunnerKind::Codex);
    state.select_model(Some("gpt-5"));
    assert!(state.changed() && state.model().can_switch);
    let job = state.begin().expect("a switch to run");
    assert_eq!(
        job,
        SwitchJob {
            project: PROJECT.into(),
            session: SwitchSession::Orchestrator,
            runner: RunnerKind::Codex,
            model: Some("gpt-5".into()),
            scope: SwitchScope::Session,
        }
    );
    assert!(state.busy() && state.begin().is_none(), "one at a time");
    state.select_runner(RunnerKind::Claude);
    assert_eq!(state.runner(), RunnerKind::Codex, "the pickers wait");
    state.close();
    assert!(state.is_open(), "a running switch can't be cancelled");

    let shown = |state: &SwitchState| state.model().progress;
    assert_eq!(shown(&state).as_deref(), Some("Saving…"));
    state.progress(&SwitchPhase::Handoff.token());
    assert_eq!(shown(&state).as_deref(), Some("Writing handoff…"));
    state.progress("some other line");
    assert_eq!(shown(&state).as_deref(), Some("Writing handoff…"));
    state.progress(&SwitchPhase::Starting.token());
    assert_eq!(shown(&state).as_deref(), Some("Starting Codex…"));

    state.finished(Ok(()));
    assert!(!state.is_open() && !state.busy());
    assert_eq!(state.model().progress, None);
}

#[test]
fn a_failed_switch_offers_to_keep_the_previous_runner_or_try_again() {
    let _home = home("fail");
    let mut state = loaded();
    state.open();
    state.select_runner(RunnerKind::Codex);
    let _ = state.begin().unwrap();
    state.progress(&SwitchPhase::RollingBack.token());
    assert_eq!(state.model().progress.as_deref(), Some("Going back to Claude Code…"));
    let message = "Couldn't start Codex: it exited as it started. The orchestrator is back on Claude Code.";
    state.finished(Err(message.into()));

    let model = state.model();
    assert!(model.open && !model.busy);
    assert_eq!(model.error.as_deref(), Some(message));
    assert_eq!(model.cancel_label, "Keep Claude Code");
    assert_eq!(model.switch_label, TRY_AGAIN);
    assert!(model.can_switch, "the same choice can be tried again");
    assert!(state.begin().is_some(), "Try again");
    state.finished(Err(message.into()));

    // Another choice clears the failure; Keep closes on the current runner.
    state.select_model(Some("gpt-5-codex"));
    assert_eq!(state.model().error, None);
    assert_eq!(state.model().switch_label, SWITCH);
    state.close();
    assert!(!state.is_open());
    state.open();
    assert_eq!(state.runner(), RunnerKind::Claude, "reopens on what runs");
}

#[test]
fn a_project_model_over_the_choice_is_noted() {
    let _home = home("note");
    let projects = shelbi_state::projects_dir().unwrap();
    let path = projects.join(format!("{PROJECT}.yaml"));
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{text}runners:\n  codex:\n    model: gpt-5\n")).unwrap();
    let mut state = loaded();
    state.open();
    state.select_runner(RunnerKind::Codex);
    assert_eq!(state.model_choice(), Some("gpt-5"), "starts on the model that applies");
    assert_eq!(state.model().model_note, None);
    state.select_model(None);
    assert_eq!(
        state.model().model_note.as_deref(),
        Some("The project’s settings set GPT-5 for every Codex agent, over this choice.")
    );
    state.select_runner(RunnerKind::Generic);
    assert_eq!(state.model().model_note.as_deref(), Some("Generic runners take no model."));
    assert!(!state.model().model_enabled);
}

#[test]
fn the_job_is_one_switch_write_to_the_projects_daemon() {
    let job = SwitchJob {
        project: PROJECT.into(),
        session: SwitchSession::Orchestrator,
        runner: RunnerKind::OpenCode,
        model: None,
        scope: SwitchScope::AgentDefault,
    };
    assert_eq!(
        job.write(),
        StateWrite::SwitchSession {
            session: SwitchSession::Orchestrator,
            runner: "opencode".into(),
            model: None,
            scope: SwitchScope::AgentDefault,
        }
    );
    let session = SwitchSession::Workspace { workspace: "alpha".into() };
    let job = SwitchJob {
        project: PROJECT.into(),
        session: session.clone(),
        runner: RunnerKind::Claude,
        model: Some("sonnet".into()),
        scope: SwitchScope::Session,
    };
    assert_eq!(
        job.write(),
        StateWrite::SwitchSession {
            session,
            runner: "claude".into(),
            model: Some("sonnet".into()),
            scope: SwitchScope::Session,
        }
    );
}

/// Grok, Antigravity and Pi are offered, and a live-catalog runner's models
/// are the ones its CLI lists ([`crate::runner_models`]).
#[test]
fn the_new_runners_are_offered_with_their_listed_models() {
    let _home = home("new-runners");
    let mut state = loaded();
    state.open();
    let harnesses: Vec<RunnerKind> = state.model().harnesses.iter().map(|h| h.kind).collect();
    for kind in [RunnerKind::Grok, RunnerKind::Antigravity, RunnerKind::Pi] {
        assert!(harnesses.contains(&kind), "{kind:?} in {harnesses:?}");
    }

    crate::runner_models::set_for_this_thread(
        RunnerKind::Pi,
        Some(crate::runner_models::listed(&["anthropic/claude-opus-5-5", "openai/gpt-5"])),
    );
    state.select_runner(RunnerKind::Pi);
    let labels: Vec<String> = state.model().models.iter().map(|m| m.label.clone()).collect();
    crate::runner_models::set_for_this_thread(RunnerKind::Pi, None);
    assert_eq!(labels[1..], ["anthropic/claude-opus-5-5", "openai/gpt-5"]);

    state.select_model(Some("anthropic/claude-opus-5-5"));
    let job = state.begin().expect("a switch to run");
    assert_eq!((job.runner, job.model.as_deref()), (RunnerKind::Pi, Some("anthropic/claude-opus-5-5")));
    state.progress(&SwitchPhase::Starting.token());
    assert_eq!(state.model().progress.as_deref(), Some("Starting Pi…"));
}

fn alpha() -> Target {
    Target::Workspace { workspace: "alpha".into(), agent: "developer".into(), task: "fix-login".into() }
}

fn loaded_for(target: Target) -> SwitchState {
    let mut state = SwitchState::for_target(PROJECT, target);
    state.loaded(AgentsConfig::load(PROJECT).map_err(|e| e.to_string()));
    assert!(state.is_loaded(), "{:?}", state.model().error);
    state
}

/// The wireframe: a worker's panel names the workspace and its agent, and
/// its scopes say what each one does.
#[test]
fn a_workers_panel_offers_this_session_or_its_agents_default() {
    let _home = home("worker");
    let mut state = loaded_for(alpha());
    state.open();
    let model = state.model();
    assert_eq!(model.title, "Switch provider for alpha (Developer)");
    let scopes: Vec<(&str, bool)> = model.scopes.iter().map(|s| (s.label.as_str(), s.selected)).collect();
    assert_eq!(scopes, [("This session", true), ("Developer default", false)]);
    assert_eq!(
        model.body,
        "alpha writes a handoff, then restarts on the new provider and continues its issue. Other sessions keep running."
    );

    state.select_runner(RunnerKind::Codex);
    state.select_model(Some("gpt-5"));
    state.select_scope(SwitchScope::AgentDefault);
    assert_eq!(
        state.model().body,
        "Saves Codex · GPT-5 as the Developer default. New Developer sessions start on it; this session restarts on it now."
    );
    let job = state.begin().expect("a switch to run");
    assert_eq!(job.session, SwitchSession::Workspace { workspace: "alpha".into() });
    assert_eq!(job.scope, SwitchScope::AgentDefault);
    state.finished(Ok(()));
    assert_eq!(state.switched_line(), "alpha restarted on Codex · GPT-5.");

    let orchestrator = loaded_for(Target::Orchestrator);
    let scopes: Vec<String> = orchestrator.model().scopes.iter().map(|s| s.label.clone()).collect();
    assert_eq!(scopes, ["This session", "Orchestrator default"]);
    assert_eq!(orchestrator.model().title, TITLE);
}

/// A session's own override is what its chip says, for that session's issue
/// only; the agent's default is what Save as default compares against.
#[test]
fn the_chip_follows_the_sessions_own_override() {
    let _home = home("override");
    let over = shelbi_state::session_runner::WorkspaceSessionRunner {
        task: "fix-login".into(),
        agent: "developer".into(),
        runner: RunnerKind::Codex,
        model: Some("gpt-5".into()),
    };
    shelbi_state::session_runner::write_workspace_session_runner(PROJECT, "alpha", &over).unwrap();
    let mut state = loaded_for(alpha());
    assert_eq!(state.model().chip.as_deref(), Some("Codex · GPT-5"));

    // The same choice as the default isn't a change for this session, but is
    // one for the Developer default (still Claude Code).
    state.open();
    assert!(!state.model().can_switch);
    state.select_scope(SwitchScope::AgentDefault);
    assert!(state.model().can_switch, "saving it as the default changes the default");

    // Another issue in the same workspace starts on the default.
    let next = loaded_for(Target::Workspace {
        workspace: "alpha".into(),
        agent: "developer".into(),
        task: "next-issue".into(),
    });
    assert_eq!(next.current().unwrap().0, RunnerKind::Claude);

    // The orchestrator's own override, likewise.
    let choice = shelbi_state::session_runner::RunnerChoice { runner: RunnerKind::OpenCode, model: None };
    shelbi_state::session_runner::write_orchestrator_session_runner(PROJECT, &choice).unwrap();
    assert_eq!(loaded().current().unwrap().0, RunnerKind::OpenCode);
}

#[test]
fn harnesses_the_agent_doesnt_allow_are_left_out() {
    let home = home("kinds");
    let manifest = home.agents().join("developer").join("agent.yaml");
    std::fs::write(&manifest, "name: developer\npreferred_runner: claude\nrequires:\n  runner_kinds: [claude, codex]\n")
        .unwrap();
    let mut state = loaded_for(alpha());
    state.open();
    let kinds: Vec<RunnerKind> = state.model().harnesses.iter().map(|h| h.kind).collect();
    assert_eq!(kinds, [RunnerKind::Claude, RunnerKind::Codex]);
    state.select_runner(RunnerKind::OpenCode);
    assert_eq!(state.runner(), RunnerKind::Claude, "not offered, not taken");
}

#[test]
fn a_project_pin_blocks_saving_another_default() {
    let home = home("pin");
    let path = home.project_dir().with_extension("yaml");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{text}agents:\n  developer:\n    runner: claude\n")).unwrap();
    let mut state = loaded_for(alpha());
    state.open();
    state.select_runner(RunnerKind::Codex);
    assert!(state.model().can_switch && state.model().scope_note.is_none(), "this session isn't under the pin");
    state.select_scope(SwitchScope::AgentDefault);
    let model = state.model();
    assert!(!model.can_switch);
    assert!(model.scope_note.unwrap().starts_with("The project’s settings pin the Developer agent to Claude Code"));
    assert!(state.begin().is_none());
}

#[test]
fn a_closed_panel_follows_its_session_and_an_open_one_keeps_it() {
    let _home = home("follow");
    let mut state = loaded_for(alpha());
    state.open();
    let next = Target::Workspace { workspace: "alpha".into(), agent: "qa".into(), task: "fix-login".into() };
    state.set_target(next.clone());
    assert_eq!(state.target(), &alpha(), "open: kept");
    state.close();
    state.set_target(next.clone());
    assert_eq!(state.target(), &next);
    state.open();
    assert_eq!(state.model().title, "Switch provider for alpha (QA)");
}

#[test]
fn the_waiting_phase_reads_as_waiting_for_the_turn() {
    let _home = home("waiting");
    let mut state = loaded_for(alpha());
    state.open();
    state.select_runner(RunnerKind::Codex);
    state.begin().unwrap();
    state.progress(&SwitchPhase::Waiting.token());
    assert_eq!(state.model().progress.as_deref(), Some("Waiting for its turn to end…"));
}
