//! [`plan_resume`] against a real shell and a Claude and a Grok home of the
//! test's own. `CLAUDE_CONFIG_DIR` and `GROK_HOME` always point at them, so
//! nothing here can look in the real `~/.claude` or `~/.grok`.

use super::*;
use shelbi_core::{AgentRunnerSpec, WorkspaceSpec};
use shelbi_state::{load_agent_sessions, SessionLaunch, SessionPlan};

const CLEARED: &str = "9b4ea629-0000-4000-8000-000000000002";

struct Rig {
    // Dropped first: the variable goes before the lock on the environment does.
    _homes: Homes,
    _home: crate::test_lock::IsolatedHome,
    dir: tempfile::TempDir,
    workspace: WorkspaceSpec,
}

struct Homes;

impl Drop for Homes {
    fn drop(&mut self) {
        std::env::remove_var("CLAUDE_CONFIG_DIR");
        std::env::remove_var("GROK_HOME");
    }
}

impl Rig {
    fn new() -> Self {
        let home = crate::test_lock::isolated_home();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("wt/.shelbi")).unwrap();
        std::fs::create_dir_all(dir.path().join("claude/projects/-wt")).unwrap();
        std::env::set_var("CLAUDE_CONFIG_DIR", dir.path().join("claude"));
        std::env::set_var("GROK_HOME", dir.path().join("grok"));
        let workspace = WorkspaceSpec { name: "bravo".into(), machine: "hub".into(), tags: Vec::new(), slot: None };
        Rig { _homes: Homes, _home: home, dir, workspace }
    }

    /// Launch `runner` on `task`, as a dispatch does, and return its id.
    fn launch(&self, runner: RunnerKind, task: &str) -> Option<String> {
        let launch = SessionLaunch {
            runner,
            command: runner.as_str(),
            machine: "hub",
            cwd: Path::new("/wt"),
            resume: None,
            mint: matches!(runner, RunnerKind::Claude | RunnerKind::Grok),
        };
        match shelbi_state::begin_agent_session("demo", "bravo", task, &launch).unwrap() {
            SessionPlan::Fresh { id } => id,
            other => panic!("{other:?}"),
        }
    }

    fn save_transcript(&self, id: &str) {
        std::fs::write(self.transcript(id), "{}\n").unwrap();
    }

    fn transcript(&self, id: &str) -> std::path::PathBuf {
        self.dir.path().join("claude/projects/-wt").join(format!("{id}.jsonl"))
    }

    fn report(&self, line: &str) {
        std::fs::write(self.dir.path().join("wt").join(AGENT_SESSION_REL), format!("{line}\n")).unwrap();
    }

    fn plan(&self, task: &str) -> Conversation {
        self.plan_with(task, &[])
    }

    fn plan_with(&self, task: &str, flags: &[&str]) -> Conversation {
        self.plan_for(task, flags, ResumeReason::Manual)
    }

    fn plan_for(&self, task: &str, flags: &[&str], why: ResumeReason) -> Conversation {
        self.plan_on("claude", task, flags, why)
    }

    fn plan_on(&self, command: &str, task: &str, flags: &[&str], why: ResumeReason) -> Conversation {
        let runner = AgentRunnerSpec {
            command: command.into(),
            flags: flags.iter().map(|f| f.to_string()).collect(),
            prompt_injection: None,
            dialog_signatures: vec![],
            integration: None,
        };
        let slot = Slot {
            project: "demo",
            workspace: &self.workspace,
            task,
            host: &Host::Local,
            dir: &self.dir.path().join("wt"),
            cwd: &self.dir.path().join("wt"),
        };
        plan_resume(&slot, &runner, why).unwrap()
    }

    fn id(&self, task: &str) -> Option<String> {
        load_agent_sessions("demo", "bravo").unwrap().tasks[task].id.clone()
    }
}

const PROMPTED: Conversation = Conversation::Resume { why: ResumeReason::Manual, prompted: true };
const UNPROMPTED: Conversation = Conversation::Resume { why: ResumeReason::Manual, prompted: false };

#[test]
fn a_task_comes_back_to_its_own_conversation_while_it_is_there() {
    let rig = Rig::new();
    let fix = rig.launch(RunnerKind::Claude, "fix").unwrap();
    assert_eq!(rig.plan("fix"), Conversation::Lost("transcript-missing"), "killed before it said anything");
    rig.save_transcript(&fix);
    assert_eq!(rig.plan("fix"), PROMPTED);

    // Another task on the slot since.
    let other = rig.launch(RunnerKind::Claude, "other").unwrap();
    rig.save_transcript(&other);
    rig.report(&format!("{other} startup other 12"));
    assert_eq!(rig.plan("fix"), PROMPTED);
    assert_eq!(rig.id("fix"), Some(fix.clone()));

    std::fs::remove_file(rig.transcript(&fix)).unwrap();
    assert_eq!(rig.plan("fix"), Conversation::Lost("transcript-missing"));
}

/// After a `/clear` the pane's conversation is the new one, which never had the
/// task in it, so it gets the whole prompt.
#[test]
fn a_cleared_pane_comes_back_to_the_conversation_after_the_clear() {
    let rig = Rig::new();
    let fix = rig.launch(RunnerKind::Claude, "fix").unwrap();
    rig.save_transcript(&fix);
    rig.save_transcript(CLEARED);
    rig.report(&format!("{CLEARED} clear fix 12"));
    assert_eq!(rig.plan("fix"), UNPROMPTED);
    assert_eq!(rig.id("fix").as_deref(), Some(CLEARED));
}

/// A session from before Shelbi kept ids: `--continue`, whose id is then known.
#[test]
fn a_session_with_no_id_continues_the_newest_conversation() {
    let rig = Rig::new();
    assert_eq!(rig.plan("fix"), UNPROMPTED, "never recorded");
    assert_eq!(rig.plan_with("fix", &["--resume=mine"]), UNPROMPTED, "the user's own choice");

    let old = SessionLaunch {
        runner: RunnerKind::Claude,
        command: "claude",
        machine: "hub",
        cwd: Path::new("/wt"),
        resume: None,
        mint: false,
    };
    shelbi_state::begin_agent_session("demo", "bravo", "fix", &old).unwrap();
    assert_eq!(rig.plan("fix"), UNPROMPTED);
    assert_eq!(rig.id("fix"), None);
}

#[test]
fn another_runner_or_machine_has_no_conversation_to_bring_back() {
    let mut rig = Rig::new();
    let fix = rig.launch(RunnerKind::Claude, "fix").unwrap();
    rig.save_transcript(&fix);
    rig.workspace.machine = "devbox".into();
    assert_eq!(rig.plan("fix"), Conversation::Lost("machine-changed"));
    rig.workspace.machine = "hub".into();
    rig.launch(RunnerKind::Codex, "fix");
    assert_eq!(rig.plan("fix"), Conversation::Lost("runner-changed"));
}

/// The new runner exited as it started, so the switch puts Claude back.
#[test]
fn a_switch_that_failed_goes_back_to_the_conversation_it_left() {
    let rig = Rig::new();
    let fix = rig.launch(RunnerKind::Claude, "fix").unwrap();
    rig.save_transcript(&fix);
    rig.launch(RunnerKind::Codex, "fix");
    let back = rig.plan_for("fix", &[], ResumeReason::Switch);
    assert_eq!(back, Conversation::Resume { why: ResumeReason::Switch, prompted: true });

    let launch = SessionLaunch {
        runner: RunnerKind::Claude,
        command: "claude",
        machine: "hub",
        cwd: Path::new("/wt"),
        resume: back.resume(),
        mint: true,
    };
    let plan = shelbi_state::begin_agent_session("demo", "bravo", "fix", &launch).unwrap();
    assert_eq!(plan, SessionPlan::Resume { id: fix, note: ResumeReason::Switch });
}

/// Grok waits on a session picker when it doesn't have the id, so it is only
/// asked for a conversation that is there, in either of the folders it may use.
#[test]
fn a_grok_worker_comes_back_to_its_own_conversation_while_it_is_there() {
    let rig = Rig::new();
    let fix = rig.launch(RunnerKind::Grok, "fix").unwrap();
    let plan = || rig.plan_on("grok", "fix", &[], ResumeReason::Manual);
    assert_eq!(plan(), Conversation::Lost("transcript-missing"));
    for kept in ["agent-host/sessions", "sessions/%2Fwt"] {
        let kept = rig.dir.path().join("grok").join(kept).join(&fix);
        std::fs::create_dir_all(&kept).unwrap();
        assert_eq!(plan(), PROMPTED, "{}", kept.display());
        std::fs::remove_dir_all(&kept).unwrap();
        assert_eq!(plan(), Conversation::Lost("transcript-missing"));
    }
    // Claude's report of a session it ran in the same folder isn't Grok's.
    rig.report(&format!("{CLEARED} clear fix 12"));
    assert_eq!(plan(), Conversation::Lost("transcript-missing"));
    assert_eq!(rig.id("fix"), Some(fix));
}

const PROJECT: &str = "\
name: demo
repo: /tmp/demo
default_branch: main
orchestrator:
  runner: claude
agent_runners:
  claude: { command: claude, flags: [] }
agents:
  developer: { runner: RUNNER }
machines:
  - { name: hub, kind: local, work_dir: /tmp/demo }
workspaces:
  - { name: alpha, machine: hub }
  - { name: review-1, machine: hub, tags: [review] }
";

/// What `issue show` and the clients say about a slot's session agrees with what
/// a relaunch would do.
#[test]
fn a_slots_session_says_what_its_next_relaunch_does() {
    let _home = crate::test_lock::isolated_home();
    let path = shelbi_state::projects_dir().unwrap().join("demo.yaml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let issue = |status: &str, workspace: Option<&str>| shelbi_state::IssueFile {
        task: shelbi_core::Issue {
            id: "fix".into(),
            title: "Fix it".into(),
            column: shelbi_core::Column::from_status_id(status),
            priority: 0,
            assigned_to: workspace.map(str::to_string),
            workflow: None,
            branch: None,
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            params: Default::default(),
        },
        body: String::new(),
        tracker_assignees: Vec::new(),
        home: shelbi_state::IssueHome::Local,
    };
    let record = |workspace: &str, task: &str, runner: RunnerKind, machine: &str, mint: bool| {
        let cwd = Path::new("/wt");
        let launch = SessionLaunch { runner, command: runner.as_str(), machine, cwd, resume: None, mint };
        let plan = shelbi_state::begin_agent_session("demo", workspace, task, &launch).unwrap();
        plan.id().map(str::to_string)
    };
    let sessions = |runner: &str, held: &shelbi_state::IssueFile| {
        std::fs::write(&path, PROJECT.replace("RUNNER", runner)).unwrap();
        let project = shelbi_state::load_project("demo").unwrap();
        let occupancy = shelbi_state::BoardOccupancy::from_board(&project, vec![held.clone()]);
        working_sessions(&project, &occupancy)
    };
    let fix = issue("in-progress", Some("alpha"));
    assert_eq!(sessions("claude", &fix), [], "never launched");

    for (runner, kind) in [("claude", RunnerKind::Claude), ("grok", RunnerKind::Grok)] {
        let id = record("alpha", "fix", kind, "hub", true);
        assert!(id.is_some());
        let expected = AgentSessionInfo {
            task_id: "fix".into(),
            workspace: "alpha".into(),
            runner: kind,
            id,
            relaunch: Relaunch::Resumes,
        };
        assert_eq!(sessions(runner, &fix), [expected]);
        // The agent was given another runner since.
        assert_eq!(sessions("codex", &fix)[0].relaunch, Relaunch::StartsOver);
    }
    // The user's own flags pick the conversation since.
    record("alpha", "fix", RunnerKind::Claude, "hub", true);
    let flags = PROJECT.replace("RUNNER", "claude").replace("flags: []", "flags: [--continue]");
    std::fs::write(&path, flags).unwrap();
    let project = shelbi_state::load_project("demo").unwrap();
    let occupancy = shelbi_state::BoardOccupancy::from_board(&project, vec![fix.clone()]);
    assert_eq!(working_sessions(&project, &occupancy)[0].relaunch, Relaunch::Continues);

    record("alpha", "fix", RunnerKind::Claude, "devbox", true);
    assert_eq!(sessions("claude", &fix)[0].relaunch, Relaunch::StartsOver, "the slot moved");
    for (runner, kind, then) in [
        ("claude", RunnerKind::Claude, Relaunch::Continues),
        ("pi", RunnerKind::Pi, Relaunch::Continues),
        ("codex", RunnerKind::Codex, Relaunch::StartsOver),
        ("opencode", RunnerKind::OpenCode, Relaunch::Resumes),
    ] {
        record("alpha", "fix", kind, "hub", false);
        assert_eq!(sessions(runner, &fix)[0].relaunch, then, "{runner}");
    }

    // Codex names its own threads: one comes back once Shelbi has found its id.
    record("alpha", "fix", RunnerKind::Codex, "hub", false);
    let found = || sessions("codex", &fix).remove(0);
    assert_eq!((found().id, found().relaunch), (None, Relaunch::StartsOver));
    let launch = shelbi_state::load_agent_sessions("demo", "alpha").unwrap().tasks["fix"].clone();
    assert!(shelbi_state::capture_agent_session("demo", "alpha", "fix", &launch, CLEARED).unwrap());
    assert_eq!((found().id.as_deref(), found().relaunch), (Some(CLEARED), Relaunch::Resumes));

    // A review slot is loaded again from scratch. An issue waiting for one, or
    // with no slot, has no session.
    record("review-1", "fix", RunnerKind::Claude, "hub", true);
    assert_eq!(sessions("claude", &issue("review", Some("review-1")))[0].relaunch, Relaunch::StartsOver);
    assert_eq!(sessions("claude", &issue("review", Some("alpha"))), []);
    assert_eq!(sessions("claude", &issue("in-progress", None)), []);
}

#[test]
fn a_runner_that_knows_no_such_conversation_is_told_from_any_other_failure() {
    assert!(names_no_conversation("$ claude\nNo conversation found with session ID: 82937768-0000\n"));
    assert!(names_no_conversation("No conversation\nfound with session ID:\n82937768-0000"), "a narrow pane");
    assert!(names_no_conversation("No conversation found to continue"));
    assert!(names_no_conversation("ERROR: No saved session found with ID 01a2a646-0000. Run `codex resume` witho\nut an ID"));
    assert!(names_no_conversation("Error: thread/resume failed: no rollo\nut found for thread id 01a2a646-0000"));
    assert!(!names_no_conversation("Invalid API key. Please run /login"));
    assert!(!names_no_conversation(""));
}

#[test]
fn only_a_uuid_is_read_from_the_report() {
    let ran = Ran::parse(&format!("{CLEARED} clear fix 12")).unwrap();
    assert_eq!((ran.id.as_str(), ran.task.as_str()), (CLEARED, "fix"));
    for bad in ["", CLEARED, "../../etc clear fix 12", "$(reboot) clear fix 1", "-------------------------------- clear f 1"] {
        assert_eq!(Ran::parse(bad), None, "{bad}");
    }
}

#[test]
fn the_restart_note_names_the_task_and_where_it_is() {
    let branch = restart_note("fix", &Checkout::Branch("me/fix".into()), ResumeReason::Manual);
    for part in ["`shelbi issue resume`", "`fix`", "branch `me/fix`", "`git status`", "write the marker again"] {
        assert!(branch.contains(part), "{part} in {branch}");
    }
    for (why, said) in [
        (ResumeReason::Crash, "(a crash)"),
        (ResumeReason::Quit, "(a Shelbi quit and reopen)"),
        (ResumeReason::Reboot, "(a reboot)"),
    ] {
        assert!(restart_note("fix", &Checkout::NoGit, why).contains(said), "{said}");
    }
    let folder = restart_note("fix", &Checkout::NoGit, ResumeReason::Reopen);
    assert!(folder.contains("same folder") && !folder.contains("git "), "{folder}");
}
