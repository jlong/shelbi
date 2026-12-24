//! Finding a worker's Codex thread, against a real shell and a Codex home of the
//! test's own. `CODEX_HOME` always points at it, so nothing here can look in the
//! real `~/.codex`. The rollouts are shaped as Codex 0.180 writes them.

use super::*;
use serde_json::json;
use shelbi_state::{load_agent_sessions, IdSource, SessionLaunch, WorkerEnv};

const PROMPT: &str = "You are the `developer` agent.\n\n\"Quoted\", back\\slash, tab\t and é ✓\n\n\
                      You are working on task `fix` on branch `fix`. When it is done, say so.\n";

/// Thread ids: a UUIDv7 begins with its time, which nothing here reads.
fn id(n: u32) -> String {
    format!("01a2a826-8d3b-7531-a3d4-{n:012}")
}

struct Rig {
    // Dropped first: the variable goes before the lock on the environment does.
    _codex: CodexHome,
    _home: crate::test_lock::IsolatedHome,
    dir: tempfile::TempDir,
    workspace: WorkspaceSpec,
}

struct CodexHome;

impl Drop for CodexHome {
    fn drop(&mut self) {
        std::env::remove_var("CODEX_HOME");
    }
}

/// A thread as Codex saves it.
struct Saved<'a> {
    id: u32,
    cwd: PathBuf,
    source: Value,
    began: DateTime<Utc>,
    said: &'a str,
}

impl Rig {
    fn new() -> Self {
        let home = crate::test_lock::isolated_home();
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".shelbi/wt/bravo/.shelbi")).unwrap();
        std::fs::create_dir_all(dir.path().join("codex/sessions/2026/12/24")).unwrap();
        std::env::set_var("CODEX_HOME", dir.path().join("codex"));
        let workspace = WorkspaceSpec { name: "bravo".into(), machine: "hub".into(), tags: Vec::new(), slot: None };
        Rig { _codex: CodexHome, _home: home, dir, workspace }
    }

    fn wt(&self) -> PathBuf {
        self.dir.path().join(".shelbi/wt/bravo")
    }

    /// The worktree as Codex names it: links resolved.
    fn real_wt(&self) -> PathBuf {
        shelbi_core::platform::canonicalize(self.wt()).unwrap()
    }

    /// Launch Codex on `task` with `prompt`, as a dispatch does.
    fn launch(&self, task: &str, prompt: &str) -> AgentSession {
        let file = self.wt().join(WORKTREE_STARTUP_PROMPT_REL);
        std::fs::write(&file, prompt).unwrap();
        // A file system may keep whole seconds.
        let earlier = std::time::SystemTime::now() - Duration::from_secs(10);
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(earlier).unwrap();
        self.record(task, RunnerKind::Codex)
    }

    fn record(&self, task: &str, runner: RunnerKind) -> AgentSession {
        let launch = SessionLaunch {
            runner,
            command: runner.as_str(),
            machine: "hub",
            cwd: &self.wt(),
            resume: None,
            mint: false,
        };
        shelbi_state::begin_agent_session("demo", "bravo", task, &launch).unwrap();
        self.session(task)
    }

    fn session(&self, task: &str) -> AgentSession {
        load_agent_sessions("demo", "bravo").unwrap().tasks[task].clone()
    }

    /// One the pane's Codex began with `said`, just now.
    fn own<'a>(&self, id: u32, said: &'a str) -> Saved<'a> {
        Saved { id, cwd: self.real_wt(), source: json!("cli"), began: Utc::now(), said }
    }

    fn save(&self, thread: Saved<'_>) -> PathBuf {
        let time = thread.began.to_rfc3339();
        let row = |kind: &str, payload: Value| json!({"timestamp": time, "type": kind, "payload": payload});
        let text = |text: &str| json!([{"type": "text", "text": text}]);
        let rows = [
            row(
                "session_meta",
                json!({"id": id(thread.id), "timestamp": time, "cwd": thread.cwd, "source": thread.source,
                       "base_instructions": {"text": "You are Codex.\n\"UserMessage\""}}),
            ),
            row("response_item", json!({"type": "message", "role": "user", "content": text("<environment_context>")})),
            row("event_msg", json!({"type": "item_completed", "item": {"type": "UserMessage", "content": text(thread.said)}})),
            row("event_msg", json!({"type": "item_completed", "item": {"type": "UserMessage", "content": text("later")}})),
        ];
        let lines: String = rows.iter().map(|r| format!("{r}\n")).collect();
        let name = format!("rollout-2026-12-24T08-03-48-{}.jsonl", id(thread.id));
        let path = self.dir.path().join("codex/sessions/2026/12/24").join(name);
        std::fs::write(&path, lines).unwrap();
        path
    }

    fn report(&self, line: &str) {
        std::fs::write(self.wt().join(AGENT_SESSION_REL), format!("{line}\n")).unwrap();
    }

    fn look(&self) -> Found {
        let wt = self.wt();
        look(Place { host: &Host::Local, dir: &wt, cwd: &wt }, None, true, RELAUNCH_DEADLINE).unwrap()
    }

    fn plan(&self, task: &str) -> Conversation {
        let wt = self.wt();
        let slot =
            Slot { project: "demo", workspace: &self.workspace, task, host: &Host::Local, dir: &wt, cwd: &wt };
        plan_resume(&slot, ResumeReason::Crash).unwrap()
    }
}

const PROMPTED: Conversation = Conversation::Resume { why: ResumeReason::Crash, prompted: true };
const UNPROMPTED: Conversation = Conversation::Resume { why: ResumeReason::Crash, prompted: false };

/// Everything else that can be there: only the thread with this launch's prompt,
/// begun since, in this folder, by an interactive Codex, is the pane's.
#[test]
fn only_the_thread_this_launch_began_is_the_panes() {
    let rig = Rig::new();
    let session = rig.launch("fix", PROMPT);
    let hour = chrono::Duration::hours(1);
    rig.save(rig.own(1, "what does this repo do?"));
    rig.save(Saved { source: json!("exec"), ..rig.own(2, PROMPT) });
    rig.save(Saved { source: json!({"subagent": "review"}), ..rig.own(3, PROMPT) });
    rig.save(Saved { cwd: rig.dir.path().join("else/bravo"), ..rig.own(4, PROMPT) });
    rig.save(Saved { began: Utc::now() - hour, ..rig.own(5, PROMPT) });
    assert_eq!(learned(&rig.look(), "fix", &session), None);

    // Codex gets it without the newlines at its end: a shell's `$(cat file)`.
    rig.save(rig.own(6, PROMPT.trim_end()));
    // A fork of it, made since, begins with the same message.
    rig.save(Saved { began: Utc::now() + hour, ..rig.own(7, PROMPT) });
    assert_eq!(learned(&rig.look(), "fix", &session), Some(id(6).as_str()));
}

#[test]
fn an_older_codexs_message_and_a_compressed_rollout_are_read_too() {
    let old = json!({"type": "event_msg", "payload": {"type": "user_message", "message": "hi\nthere"}});
    assert_eq!(said_in(&old.to_string()).as_deref(), Some("hi\nthere"));

    let rig = Rig::new();
    let session = rig.launch("fix", PROMPT);
    let plain = rig.save(rig.own(1, PROMPT));
    let zstd = shelbi_core::platform::command("zstd").args(["-q", "--rm"]).arg(&plain).status();
    if !zstd.is_ok_and(|s| s.success()) {
        eprintln!("no zstd here, so no compressed rollout to read");
        return;
    }
    assert_eq!(learned(&rig.look(), "fix", &session), Some(id(1).as_str()));
}

/// What a login shell prints, a rollout that can't be read, and output that
/// was cut off.
#[test]
fn only_whole_answers_count() {
    let meta = json!({"payload": {"id": id(1), "cwd": "/wt", "source": "cli", "timestamp": "2026-12-24T08:00:00Z"}});
    let said = |text: &str| json!({"payload": {"type": "user_message", "message": text}});
    let text = format!(
        "Welcome!\nshelbi-here 1798099200 /wt\nshelbi-thread {meta}\nshelbi-said {}\nshelbi-thread \nshelbi-said {}\n",
        said("first"),
        said("whose?")
    );
    assert!(parse(&text, &[]).is_none());
    let found = parse(&format!("{text}shelbi-asked\n"), &[]).unwrap();
    assert_eq!(found.threads.len(), 1);
    assert_eq!(found.thread(&id(1)).unwrap().said.as_deref(), Some("first"));
    assert!(found.thread(&id(1)).unwrap().in_place && found.now.is_some());
}

#[test]
fn a_task_comes_back_to_its_own_thread_while_it_is_there() {
    let rig = Rig::new();
    assert_eq!(rig.plan("fix"), Conversation::Lost("no-id"), "never launched");
    rig.launch("fix", PROMPT);
    rig.save(rig.own(1, "the user's own"));
    assert_eq!(rig.plan("fix"), Conversation::Lost("no-id"), "died before it said anything");
    assert_eq!(rig.session("fix").id_source, IdSource::None);

    // No poll has found it yet, and the relaunch does.
    let own = rig.save(rig.own(2, PROMPT));
    assert_eq!(rig.plan("fix"), PROMPTED);
    let session = rig.session("fix");
    assert_eq!((session.id, session.id_source), (Some(id(2)), IdSource::Captured));

    // Another task on the slot since, whose prompt is the one on disk.
    rig.launch("other", "You are working on task `other` on branch `other`.");
    assert_eq!(rig.plan("fix"), PROMPTED);

    std::fs::remove_file(own).unwrap();
    assert_eq!(rig.plan("fix"), Conversation::Lost("transcript-missing"));
    rig.record("fix", RunnerKind::Claude);
    assert_eq!(rig.plan("fix"), Conversation::Lost("runner-changed"));
}

/// After a `/new` the pane is in a thread that never had the task in it, so it
/// gets the whole prompt.
#[test]
fn a_reported_thread_counts_when_it_is_the_panes_own() {
    let rig = Rig::new();
    rig.launch("fix", PROMPT);
    rig.save(rig.own(1, PROMPT));
    assert_eq!(rig.plan("fix"), PROMPTED);

    // A `codex exec` the agent ran, which ran a `shelbi` command.
    rig.save(Saved { source: json!("exec"), ..rig.own(2, "review this") });
    rig.report(&format!("{} codex fix -", id(2)));
    assert_eq!(rig.plan("fix"), PROMPTED);
    assert_eq!(rig.session("fix").id, Some(id(1)));

    rig.save(rig.own(3, "start over"));
    rig.report(&format!("{} codex fix -", id(3)));
    assert_eq!(rig.plan("fix"), UNPROMPTED);
    assert_eq!(rig.session("fix").id, Some(id(3)));
}

/// The next launch on the slot reads the report of the task that had it.
#[test]
fn a_report_is_adopted_for_its_own_task_and_not_a_codex_execs() {
    let rig = Rig::new();
    rig.launch("fix", PROMPT);
    rig.save(Saved { source: json!("exec"), ..rig.own(1, "review this") });
    rig.save(rig.own(2, "start over"));
    let adopt = |n: u32| {
        let ran = Ran::parse(&format!("{} codex fix -", id(n))).unwrap();
        adopt_report("demo", &rig.workspace, &Host::Local, &rig.wt(), &ran).unwrap();
        rig.session("fix").id
    };
    assert_eq!(adopt(1), None);
    assert_eq!(adopt(2), Some(id(2)));
}

#[test]
fn a_command_codex_runs_reports_its_thread_from_anywhere_in_the_worktree() {
    let dir = tempfile::tempdir().unwrap();
    let wt = dir.path().join(".shelbi/wt/bravo");
    std::fs::create_dir_all(wt.join("src/deep")).unwrap();
    let report = wt.join(AGENT_SESSION_REL);
    let worker = WorkerEnv { project: "demo".into(), workspace: "bravo".into(), task: Some("fix".into()) };
    let run = |n: u32, own: Option<PathBuf>, cwd: &Path| report_thread_in(&id(n), &worker, own, cwd).unwrap();
    let told = |path: &Path| std::fs::read_to_string(path).ok();

    run(1, None, dir.path());
    run(1, None, &dir.path().join(".shelbi/wt/alpha"));
    assert_eq!(told(&report), None, "nobody's directory, or another workspace's");
    run(1, None, &wt.join("src/deep"));
    assert_eq!(told(&report), Some(format!("{} codex fix -\n", id(1))));
    run(2, None, &wt);
    assert_eq!(told(&report), Some(format!("{} codex fix -\n", id(2))));
    report_thread_in("../../x", &worker, None, &wt).unwrap();
    assert_eq!(told(&report), Some(format!("{} codex fix -\n", id(2))));

    // A project's own folder has the directory in its environment.
    let scratch = dir.path().join("scratch");
    run(3, Some(scratch.clone()), dir.path());
    assert_eq!(told(&scratch.join(AGENT_SESSION_REL)), Some(format!("{} codex fix -\n", id(3))));

    // A Codex that a Claude worker runs.
    let claudes = format!("{} startup fix 12\n", id(9));
    std::fs::write(&report, &claudes).unwrap();
    run(1, None, &wt);
    assert_eq!(told(&report), Some(claudes));
}

#[test]
fn a_launch_is_looked_at_eagerly_then_patiently_then_not() {
    let secs = Duration::from_secs;
    assert!(due(secs(3), None) && due(secs(59), Some(secs(1))));
    assert!(due(secs(90), None), "the hub was restarted");
    assert!(!due(secs(90), Some(secs(5))) && due(secs(90), Some(secs(31))));
    assert!(!due(secs(3601), None));
}
