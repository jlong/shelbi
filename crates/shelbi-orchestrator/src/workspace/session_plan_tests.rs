//! [`plan_resume`] against a real shell and a Claude home of the test's own.
//! `CLAUDE_CONFIG_DIR` always points at it, so nothing here can look in the
//! real `~/.claude`.

use super::*;
use shelbi_core::{AgentRunnerSpec, WorkspaceSpec};
use shelbi_state::{load_agent_sessions, SessionLaunch, SessionPlan};

const CLEARED: &str = "9b4ea629-0000-4000-8000-000000000002";

struct Rig {
    // Dropped first: the variable goes before the lock on the environment does.
    _claude: ClaudeHome,
    _home: crate::test_lock::IsolatedHome,
    dir: tempfile::TempDir,
    workspace: WorkspaceSpec,
}

struct ClaudeHome;

impl Drop for ClaudeHome {
    fn drop(&mut self) {
        std::env::remove_var("CLAUDE_CONFIG_DIR");
    }
}

impl Rig {
    fn new() -> Self {
        let home = crate::test_lock::isolated_home();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("wt/.shelbi")).unwrap();
        std::fs::create_dir_all(dir.path().join("claude/projects/-wt")).unwrap();
        std::env::set_var("CLAUDE_CONFIG_DIR", dir.path().join("claude"));
        let workspace = WorkspaceSpec { name: "bravo".into(), machine: "hub".into(), tags: Vec::new(), slot: None };
        Rig { _claude: ClaudeHome, _home: home, dir, workspace }
    }

    /// Launch `runner` on `task`, as a dispatch does, and return its id.
    fn launch(&self, runner: RunnerKind, task: &str) -> Option<String> {
        let launch = SessionLaunch {
            runner,
            command: runner.as_str(),
            machine: "hub",
            cwd: Path::new("/wt"),
            resume: None,
            mint: runner == RunnerKind::Claude,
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
        let runner = AgentRunnerSpec {
            command: "claude".into(),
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
