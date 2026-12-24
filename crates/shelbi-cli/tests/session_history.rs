//! `shelbi session history` through the real binary, for a workspace on this
//! machine, one on another (`ssh` is a stub that runs the command here, with a
//! home of its own), and the orchestrator.
//!
//! Every home the command could look in is a temp dir, and every conversation
//! is made up.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{json, Value};

const TIME: &str = "2026-03-02T10:00:00+00:00";

struct Rig {
    dir: tempfile::TempDir,
    root: PathBuf,
}

impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        // What the harnesses record is the folder without links in it.
        let root = dir.path().canonicalize().unwrap();
        let root = PathBuf::from(root.to_string_lossy().trim_start_matches(r"\\?\"));
        let rig = Rig { dir, root };
        for d in ["shelbi/projects/demo", "repo/.shelbi/wt/alpha", "repo/.shelbi/wt/far", "repo/.shelbi/wt/open", "home", "bin"] {
            std::fs::create_dir_all(rig.root.join(d)).unwrap();
        }
        let repo = json!(rig.root.join("repo"));
        rig.write(
            "shelbi/projects/demo.yaml",
            &format!(
                "name: demo\nrepo: {repo}\ndefault_branch: main\norchestrator:\n  runner: claude\n\
                 agent_runners:\n  claude:\n    command: claude\n    flags: []\n  \
                 opencode:\n    command: opencode\n    flags: []\n  grok:\n    command: grok\n    flags: []\n\
                 machines:\n  - {{ name: here, kind: local, work_dir: {repo} }}\n  \
                 - {{ name: box, kind: ssh, host: box, work_dir: {repo} }}\n\
                 workspaces:\n  - {{ name: alpha, machine: here, runner: claude }}\n  \
                 - {{ name: far, machine: box, runner: claude }}\n  \
                 - {{ name: open, machine: here, runner: opencode }}\n  \
                 - {{ name: beta, machine: here, runner: grok }}\n"
            ),
        );
        let launch = |ws: &str, runner: &str| {
            format!("{TIME} dispatch project=demo task=shed workspace={ws} status=message-channel detail=mode=hooks_runner={runner}\n")
        };
        rig.write(
            "shelbi/events.log",
            &[launch("alpha", "claude"), launch("far", "claude"), launch("open", "opencode"), launch("beta", "grok")].concat(),
        );
        rig
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// A Claude Code session under `home`, run in `cwd`.
    fn claude(&self, home: &str, id: &str, cwd: &Path, first: &str) {
        let cwd = cwd.to_string_lossy();
        let folder: String = cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        let rows = [
            json!({"type": "user", "timestamp": TIME, "cwd": cwd, "message": {"content": first}}),
            json!({"type": "assistant", "timestamp": TIME, "message": {"content": [
                {"type": "tool_use", "id": "t1", "name": "Bash", "input": {}}]}}),
            json!({"type": "user", "timestamp": TIME, "cwd": cwd, "message": {"content": [
                {"type": "tool_result", "tool_use_id": "t1", "content": "painted it"}]}}),
            json!({"type": "assistant", "timestamp": TIME, "message": {"content": [{"type": "text", "text": "The shed is red."}]}}),
        ];
        let text: String = rows.iter().map(|r| format!("{r}\n")).collect();
        self.write(&format!("{home}/.claude/projects/{folder}/{id}.jsonl"), &text);
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut path = vec![self.root.join("bin")];
        path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()));
        Command::new(env!("CARGO_BIN_EXE_shelbi"))
            .args(["session", "history", "-p", "demo"])
            .args(args)
            .current_dir(self.dir.path())
            .env("SHELBI_HOME", self.root.join("shelbi"))
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("FAR_HOME", self.root.join("far-home"))
            .env("SHELL", "/bin/sh")
            .env("PATH", std::env::join_paths(path).unwrap())
            .env_remove("SHELBI_ROOT")
            .env_remove("SHELBI_PROJECT")
            .env_remove("SHELBI_HUB_SOCK")
            .env_remove("SHELBI_CONTROL_SOCK")
            .env_remove("SHELBI_MANAGED_CONTEXT")
            .env_remove("SHELBI_WORKSPACE")
            .env_remove("TASK_ID")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("OPENCODE_DB")
            .env_remove("XDG_DATA_HOME")
            .output()
            .expect("run shelbi")
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?}: {stderr}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(&[args, &["--json"]].concat())).unwrap()
    }
}

fn prompt(task: &str) -> String {
    format!("You are working on it.\n\n---\nYou are working on task `{task}` on branch `me/{task}`.")
}

#[test]
fn a_workspaces_sessions_are_listed_and_printed() {
    let rig = Rig::new();
    let alpha = rig.root.join("repo/.shelbi/wt/alpha");
    rig.claude("home", "aaaa-1", &alpha, &prompt("shed"));
    rig.claude("home", "bbbb-2", &alpha, "my own question");

    let list = rig.ok(&["alpha"]);
    assert!(list.contains("aaaa-1") && list.contains("Claude Code") && list.contains("shed"), "{list}");
    assert!(!list.contains("bbbb-2"), "{list}");
    assert!(list.contains("1 session in the same folder wasn't started by Shelbi"), "{list}");

    let read = rig.ok(&["alpha", "latest"]);
    assert!(read.contains("] User\n") && read.contains("] Tool: Bash\n"), "{read}");
    assert!(read.contains("] Assistant\nThe shed is red."), "{read}");
    assert!(!read.contains("painted it"), "{read}");
    assert!(rig.ok(&["alpha", "aaaa", "--tool-output"]).contains("painted it"));

    let read = rig.json(&["alpha", "latest", "-n", "1"]);
    assert_eq!(read["session"]["id"], "aaaa-1");
    assert_eq!(read["session"]["runner"], "claude");
    assert_eq!(read["messages"], json!([{"time": "2026-03-02T10:00:00Z", "role": "assistant", "text": "The shed is red."}]));
    assert_eq!(read["earlier"], true);
}

#[test]
fn the_orchestrators_sessions_are_listed_and_printed() {
    let rig = Rig::new();
    let boot = "Run the \"Bootstrap on session start\" sequence from your instructions now.";
    let dir = rig.root.join("shelbi/projects/demo");
    rig.claude("home", "orch-1", &dir, boot);
    rig.claude("home", "mine-1", &dir, "my own question");
    let list = rig.json(&["orchestrator"]);
    assert_eq!(list["sessions"].as_array().unwrap().len(), 1);
    assert_eq!((&list["sessions"][0]["id"], &list["others"]), (&json!("orch-1"), &json!(1)));
    assert!(rig.ok(&["orchestrator", "latest"]).contains("The shed is red."));
}

#[test]
fn a_harness_shelbi_cannot_read_is_named() {
    let rig = Rig::new();
    std::fs::create_dir_all(rig.root.join("repo/.shelbi/wt/beta")).unwrap();
    let says = "Shelbi can't read the sessions of Grok yet. It reads Claude Code, Codex and OpenCode.";
    assert!(rig.ok(&["beta"]).contains(says));
    let out = rig.run(&["beta", "latest"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains(says));
    let out = rig.run(&["nobody"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("`nobody` isn't a workspace in this project."));
}

/// `ssh <options> box [--] <command>`: run the command here, as a user whose
/// home is `$FAR_HOME`, and note it.
#[cfg(unix)]
const STUB_SSH: &str = r#"#!/bin/sh
while [ $# -gt 0 ]; do
  case "$1" in
    -O) exit 255 ;;
    -o|-L|-R|-S|-p|-l|-F|-i) shift 2 ;;
    --) shift; break ;;
    -*) shift ;;
    *) shift; break ;;
  esac
done
[ "$1" = -- ] && shift
echo call >> "$FAR_HOME/calls"
HOME=$FAR_HOME exec /bin/sh -c "$*"
"#;

#[cfg(unix)]
#[test]
fn a_remote_workspaces_sessions_are_read_over_ssh() {
    let rig = Rig::new();
    shelbi_state::test_support::write_executable(rig.root.join("bin/ssh"), STUB_SSH);
    let far = rig.root.join("repo/.shelbi/wt/far");
    rig.claude("far-home", "cccc-3", &far, &prompt("shed"));
    rig.claude("far-home", "dddd-4", &far, "my own question");
    // The same folder on this machine is another place.
    rig.claude("home", "eeee-5", &far, &prompt("shed"));
    // And a Codex thread there.
    let id = "019cadfd-8900-7000-8000-000000000001";
    let rows = [
        json!({"type": "session_meta", "timestamp": TIME, "payload": {"id": id, "cwd": far, "source": "cli", "timestamp": TIME}}),
        json!({"type": "event_msg", "timestamp": TIME, "payload": {"type": "user_message", "message": prompt("fence")}}),
    ];
    let text: String = rows.iter().map(|r| format!("{r}\n")).collect();
    rig.write(&format!("far-home/.codex/sessions/2026/03/02/rollout-2026-03-02T10-00-00-{id}.jsonl"), &text);

    let list = rig.json(&["far"]);
    let mut ids: Vec<&str> = list["sessions"].as_array().unwrap().iter().map(|s| s["id"].as_str().unwrap()).collect();
    ids.sort();
    assert_eq!((ids, &list["others"], &list["problems"]), (vec![id, "cccc-3"], &json!(1), &json!([])));
    let read = rig.json(&["far", "latest", "--tool-output"]);
    assert_eq!(read["session"]["id"], "cccc-3");
    assert_eq!(read["messages"][1], json!({"time": "2026-03-02T10:00:00Z", "role": "tool", "text": "painted it", "tool": "Bash"}));
    assert_eq!(read["messages"][2]["text"], "The shed is red.");
    // Each call to the other machine costs a round trip.
    let calls = std::fs::read_to_string(rig.root.join("far-home/calls")).unwrap().lines().count();
    assert!(calls <= 24, "{calls} calls for two commands");
}

/// Answers `opencode api --standalone`, and fails if it is let near the real
/// home: only the database's path may point there.
#[cfg(unix)]
const STUB_OPENCODE: &str = r#"#!/bin/sh
[ "$OPENCODE_DB" = "$REAL_DB" ] || { echo "wrong database $OPENCODE_DB" >&2; exit 1; }
case "$HOME$XDG_DATA_HOME$XDG_CONFIG_HOME$PWD" in *"$REAL_HOME"*) echo "not isolated" >&2; exit 1 ;; esac
touch "$HOME/scratch"
case "$3" in
  session.list) cat "$ANSWERS/list.json" ;;
  session.message.list) cat "$ANSWERS/messages.json" ;;
  *) echo "unexpected $*" >&2; exit 1 ;;
esac
"#;

#[cfg(unix)]
#[test]
fn an_opencode_session_is_read_through_its_own_api() {
    let rig = Rig::new();
    let home = rig.root.join("home");
    let db = home.join(".local/share/opencode/opencode.db");
    let stub = STUB_OPENCODE
        .replace("$REAL_DB", &db.to_string_lossy())
        .replace("$REAL_HOME", &home.to_string_lossy())
        .replace("$ANSWERS", &rig.root.to_string_lossy());
    shelbi_state::test_support::write_executable(rig.root.join("bin/opencode"), stub);
    let id = shelbi_core::opencode_session_id("demo", "open", "shed", 0);
    rig.write(
        "shelbi/projects/demo/workspaces/open/opencode-sessions.yaml",
        &format!("current: shed\ntasks:\n  shed:\n    generation: 0\n    id: {id}\n    command: opencode\n"),
    );
    // Without a database there is nothing to ask, and OpenCode would make one.
    assert!(rig.ok(&["open"]).contains("No sessions of Shelbi's found for open."));

    rig.write("home/.local/share/opencode/opencode.db", "made up");
    let session = |id: &str| json!({"id": id, "time": {"created": 1772445600000i64, "updated": 1772445660000i64}});
    rig.write("list.json", &json!({"data": [session(&id), session("ses_mine")]}).to_string());
    rig.write(
        "messages.json",
        &json!({"cursor": {}, "data": [
            {"type": "assistant", "time": {"created": 1772445660000i64}, "content": [{"type": "text", "text": "The shed is red."}]},
            {"type": "user", "time": {"created": 1772445600000i64}, "text": "Paint it."},
        ]})
        .to_string(),
    );
    let read = rig.json(&["open", "latest"]);
    assert_eq!((&read["session"]["id"], &read["session"]["task"]), (&json!(id), &json!("shed")));
    assert_eq!(read["messages"][0]["text"], "Paint it.");
    assert_eq!(read["messages"][1]["text"], "The shed is red.");
    assert_eq!(std::fs::read_to_string(&db).unwrap(), "made up");
    let left: Vec<_> = std::fs::read_dir(&home).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(left, [".local"], "nothing else was written to the home");
}
