//! `shelbi issue list --status done` when the tracker can't be read: it prints
//! the history saved on this computer, and says on stderr that it's old.
//!
//! The real binary runs in an isolated home with no daemon, on a GitHub project
//! whose `gh` is a stub that fails every call.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_shelbi");

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn home(tag: &str) -> Home {
    let path = std::env::temp_dir().join(format!("shelbi-history-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    for dir in ["projects/p/tasks", "bin"] {
        std::fs::create_dir_all(path.join(dir)).unwrap();
    }
    std::fs::write(
        path.join("projects/p.yaml"),
        "name: p\nrepo: /tmp/p\ndefault_branch: main\n\
         issue_tracker:\n  backend: github\n  github:\n    repo: owner/repo\n\
         orchestrator:\n  runner: claude\n\
         agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
         machines:\n  - name: local\n    kind: local\n    work_dir: /tmp/p\n\
         workspaces:\n  - { name: dev, machine: local, runner: claude }\n",
    )
    .unwrap();
    shelbi_state::test_support::write_executable(
        path.join("bin/gh"),
        "#!/bin/sh\necho 'gh: something went wrong' >&2\nexit 1\n",
    );
    Home(path)
}

/// Save a page of one done issue, read `minutes` ago from `repo`.
fn save(home: &Path, repo: &str, minutes: i64) {
    let at: chrono::DateTime<chrono::Utc> = "2026-01-01T00:00:00Z".parse().unwrap();
    let issue = shelbi_state::IssueFile {
        task: serde_json::from_value(serde_json::json!({
            "id": "shipped", "title": "Ship it", "column": "done", "priority": 0,
            "created_at": at, "updated_at": at
        }))
        .unwrap(),
        body: String::new(),
        tracker_assignees: Vec::new(),
        home: shelbi_state::IssueHome::Tracker {
            backend: shelbi_core::IssueTrackerBackend::Github,
            identifier: None,
            url: None,
            rank: None,
        },
    };
    let mut history = shelbi_state::DoneHistory::from_page(&shelbi_state::ClosedPage {
        issues: vec![issue],
        ..Default::default()
    })
    .from_tracker(Some(shelbi_state::github_board_repo(repo)));
    history.fetched_at = (chrono::Utc::now() - chrono::Duration::minutes(minutes)).to_rfc3339();
    std::fs::write(
        home.join("projects/p/done-history.json"),
        serde_json::to_vec(&history).unwrap(),
    )
    .unwrap();
}

fn list(home: &Path, args: &[&str]) -> (Output, String, String) {
    let path = format!("{}:/usr/bin:/bin", home.join("bin").display());
    let out = Command::new(BIN)
        .args(["--project", "p", "issue", "list", "--status", "done"])
        .args(args)
        .env("PATH", path)
        .env("SHELBI_HOME", home)
        .env("SHELBI_HUB_SOCK", home.join("h.sock"))
        .env("SHELBI_CONTROL_SOCK", home.join("c.sock"))
        .env("GH_TOKEN", "test-token")
        .env("SHELBI_NO_RETIRE_UNITS", "1")
        .env_remove("SHELBI_ROOT")
        .env_remove("SHELBI_PROJECT")
        .env_remove("SHELBI_HUB_ADDR")
        .stdin(Stdio::null())
        .output()
        .expect("run shelbi issue list");
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
    (out, stdout, stderr)
}

#[test]
fn an_old_history_is_listed_with_a_note_on_stderr() {
    let home = home("old");
    save(&home.0, "owner/repo", 27);
    let (out, stdout, stderr) = list(&home.0, &[]);
    assert!(out.status.success(), "{stderr}");
    assert!(stdout.contains("shipped") && stdout.contains("Ship it"), "{stdout}");
    assert!(stderr.contains("couldn't read the tracker (something went wrong)"), "{stderr}");
    assert!(stderr.contains("the history saved 27m ago"), "{stderr}");

    // The JSON listing is the issues alone, as a fresh page prints them.
    let (out, old, stderr) = list(&home.0, &["--format", "json"]);
    assert!(out.status.success() && stderr.contains("27m ago"), "{stderr}");
    save(&home.0, "owner/repo", 1);
    let (out, fresh, stderr) = list(&home.0, &["--format", "json"]);
    assert!(out.status.success() && !stderr.contains("history saved"), "{stderr}");
    assert_eq!(old, fresh);
    assert!(serde_json::from_str::<serde_json::Value>(&old).is_ok(), "{old}");
}

#[test]
fn another_trackers_history_is_an_error_not_a_listing() {
    let home = home("moved");
    save(&home.0, "other/repo", 1);
    let (out, stdout, _) = list(&home.0, &[]);
    assert!(!out.status.success());
    assert!(!stdout.contains("shipped"), "{stdout}");
}
