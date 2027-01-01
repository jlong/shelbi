//! The hub's changelog end to end: set up on each source, entries written
//! where the block says and synced to a (local bare) origin, and moves
//! between sources.

use super::*;
use crate::docs::tests::GIT_ENV;
use chrono::DateTime;
use shelbi_state::changelog::{self, NewEntry};
use std::process::Command;

fn git(env: &[(String, String)], dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A hub checkout with a bare origin, and project `demo` on it.
struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    env: Vec<(String, String)>,
}

impl Fixture {
    fn new() -> Fixture {
        let home = PathBuf::from(std::env::var_os("SHELBI_HOME").unwrap());
        let dir = tempfile::tempdir().unwrap();
        let root = shelbi_core::platform::canonicalize(dir.path()).unwrap();
        let gitconfig = root.join("gitconfig");
        std::fs::write(
            &gitconfig,
            "[user]\n\tname = Test\n\temail = test@example.invalid\n[init]\n\tdefaultBranch = main\n\
             [commit]\n\tgpgsign = false\n[core]\n\thooksPath = /dev/null\n",
        )
        .unwrap();
        let env = vec![
            ("GIT_CONFIG_GLOBAL".to_string(), gitconfig.to_string_lossy().into_owned()),
            ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
            // The folder mode's PR: no GitHub here, and no prompt.
            ("GH_TOKEN".to_string(), "none".to_string()),
        ];
        GIT_ENV.with(|e| *e.borrow_mut() = env.clone());
        git(&env, &root, &["init", "-q", "--bare", "origin.git"]);
        git(&env, &root, &["clone", "-q", "origin.git", "hub"]);
        let hub = root.join("hub");
        std::fs::write(hub.join("main.txt"), "code\n").unwrap();
        git(&env, &hub, &["add", "-A"]);
        git(&env, &hub, &["commit", "-q", "-m", "init"]);
        git(&env, &hub, &["push", "-q", "origin", "main"]);
        std::fs::create_dir_all(shelbi_state::projects_dir_in(&home)).unwrap();
        std::fs::write(
            shelbi_state::projects_dir_in(&home).join("demo.yaml"),
            format!(
                "name: Demo\nrepo: {hub}\ndefault_branch: main\n\
                 orchestrator:\n  runner: claude\n\
                 agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
                 machines:\n  - name: local\n    kind: local\n    work_dir: {hub}\n\
                 workspaces:\n  - {{ name: dev, machine: local, runner: claude }}\n",
                hub = hub.display()
            ),
        )
        .unwrap();
        Fixture { _dir: dir, root, home, env }
    }

    fn origin(&self, args: &[&str]) -> String {
        git(&self.env, &self.root.join("origin.git"), args)
    }

    fn yaml(&self) -> String {
        std::fs::read_to_string(shelbi_state::projects_dir_in(&self.home).join("demo.yaml")).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        stop_all();
        GIT_ENV.with(|e| e.borrow_mut().clear());
    }
}

fn entry(title: &str, date: &str) -> NewEntry {
    NewEntry {
        title: title.into(),
        date: DateTime::parse_from_rfc3339(date).unwrap(),
        author: "orchestrator".into(),
        issues: vec![],
        prs: vec![],
        urls: vec![],
        description: "Shipped.".into(),
    }
}

fn status_of(reply: StorageReply) -> StorageStatus {
    match reply {
        StorageReply::Status(s) => s,
        StorageReply::Failed(e) => panic!("failed: {e}"),
    }
}

#[test]
fn a_new_changelog_is_not_set_up_then_lives_on_its_orphan_branch() {
    let _home = crate::test_lock::isolated_home();
    let fx = Fixture::new();

    let s = status_of(answer("demo", StorageRequest::Status));
    assert!(!s.is_set_up() && s.block.is_none() && s.entries == 0, "{s:?}");
    assert!(matches!(changelog::writable_storage("demo"), Err(e) if e.to_string().contains("shelbi changelog init")));

    let s = status_of(answer(
        "demo",
        StorageRequest::Configure {
            config: ChangelogConfig::default(),
            move_entries: true,
            shown: None,
        },
    ));
    assert_eq!(s.config, Some(ChangelogConfig::default()));
    assert!(fx.yaml().ends_with("changelog:\n  source: branch\n"), "{}", fx.yaml());
    let worktree = shelbi_state::projects_dir_in(&fx.home).join("demo/changelog-git/docs/changelog");
    let readme = std::fs::read_to_string(worktree.join("README.md")).unwrap();
    assert!(readme.starts_with("# Demo changelog"), "{readme}");
    assert!(!worktree.join(".contextstore").exists(), "not a docs space");

    // An entry lands in the worktree, and the sync commits and pushes it,
    // leaving the main branch alone.
    let added = changelog::add_entry("demo", entry("Changelog storage", "2026-12-18T10:00:00Z")).unwrap();
    assert!(added.path.starts_with(&worktree), "{}", added.path.display());
    assert_eq!(sync_now("demo"), Some(SyncStatus::Synced));
    let file = format!("docs/changelog:{}.md", added.id);
    assert!(fx.origin(&["show", &file]).contains("title: Changelog storage"));
    assert_eq!(fx.origin(&["log", "--format=%s", "docs/changelog"]).lines().last(), Some("Create changelog"));
    assert_eq!(fx.origin(&["ls-tree", "--name-only", "main"]).trim(), "main.txt");

    // The clients read the same entries from there; the README isn't one.
    let read = changelog::read_entries("demo").unwrap();
    assert_eq!(read.entries.len(), 1);
    assert!(read.skipped.is_empty(), "{:?}", read.skipped);
    assert_eq!(status_of(answer("demo", StorageRequest::Status)).entries, 1);
}

#[test]
fn an_existing_state_changelog_keeps_working_then_moves_to_a_branch_in_one_commit() {
    let _home = crate::test_lock::isolated_home();
    let fx = Fixture::new();
    // Entries from before the block existed.
    let state = shelbi_state::projects_dir_in(&fx.home).join("demo/changelog");
    let first = changelog::add_entry_in(&state, "{{description}}", None, entry("First", "2026-10-01T00:00:00Z")).unwrap();
    changelog::add_entry_in(&state, "{{description}}", None, entry("Second", "2026-10-02T00:00:00Z")).unwrap();
    let shot = std::env::temp_dir().join(format!("shelbi-cl-shot-{}.png", std::process::id()));
    std::fs::write(&shot, b"png").unwrap();
    changelog::attach_files(
        &first,
        &changelog::prepare_attachments(&[changelog::NewAttachment { source: shot.clone(), attach_as: changelog::AttachAs::File, alt: None }]).unwrap(),
    )
    .unwrap();

    let s = status_of(answer("demo", StorageRequest::Status));
    assert_eq!((s.block.clone(), s.config.clone(), s.entries), (None, Some(ChangelogConfig::state()), 2));
    assert!(changelog::writable_storage("demo").is_ok(), "still writable as state");

    // Declining the move: the new place starts empty, the old entries stay.
    let notes = ChangelogConfig {
        branch: Some("notes".into()),
        ..ChangelogConfig::default()
    };
    let s = status_of(answer(
        "demo",
        StorageRequest::Configure {
            config: notes.clone(),
            move_entries: false,
            shown: None,
        },
    ));
    assert_eq!((s.entries, s.moved), (0, None));
    assert_eq!(storage::count_entries(&state), 2);

    // Back to state, then moving: every entry and file goes in one commit.
    status_of(answer(
        "demo",
        StorageRequest::Configure {
            config: ChangelogConfig::state(),
            move_entries: true,
            shown: None,
        },
    ));
    let s = status_of(answer(
        "demo",
        StorageRequest::Configure {
            config: notes,
            move_entries: true,
            shown: None,
        },
    ));
    assert_eq!((s.entries, s.moved), (2, Some(2)));
    assert_eq!(storage::count_entries(&state), 0);
    assert!(!state.join("assets").exists());
    assert_eq!(sync_now("demo"), Some(SyncStatus::Synced));
    let log = fx.origin(&["log", "--format=%s", "notes"]);
    assert!(log.starts_with("Move 2 changelog entries from Shelbi's project state folder"), "{log}");
    let files = fx.origin(&["ls-tree", "-r", "--name-only", "notes"]);
    assert!(files.contains(&format!("assets/{}/", first.id)), "{files}");
    let read = changelog::read_entries("demo").unwrap();
    assert_eq!(read.entries.iter().map(|e| e.title.as_str()).collect::<Vec<_>>(), ["Second", "First"]);
    let _ = std::fs::remove_file(shot);
}

#[test]
fn a_folder_changelog_commits_to_its_rolling_branch_and_a_move_empties_the_old_branch() {
    let _home = crate::test_lock::isolated_home();
    let fx = Fixture::new();
    status_of(answer(
        "demo",
        StorageRequest::Configure {
            config: ChangelogConfig::default(),
            move_entries: false,
            shown: None,
        },
    ));
    changelog::add_entry("demo", entry("On the branch", "2026-11-01T00:00:00Z")).unwrap();
    assert_eq!(sync_now("demo"), Some(SyncStatus::Synced));

    let folder = ChangelogConfig {
        source: ChangelogSource::Folder,
        path: Some("notes/shipped".into()),
        branch: None,
    };
    let s = status_of(answer(
        "demo",
        StorageRequest::Configure {
            config: folder,
            move_entries: true,
            shown: None,
        },
    ));
    assert_eq!(s.moved, Some(1));
    let worktree = shelbi_state::projects_dir_in(&fx.home).join("demo/changelog-git/shelbi/changelog");
    assert_eq!(storage::count_entries(&worktree.join("notes/shipped")), 1);
    // The push lands before the PR step (there's no GitHub here).
    sync_now("demo");
    let files = fx.origin(&["ls-tree", "-r", "--name-only", "shelbi/changelog"]);
    assert!(files.contains("notes/shipped/") && files.contains("on-the-branch.md"), "{files}");
    assert!(files.contains("main.txt"), "cut from main: {files}");
    // The old branch's entry is gone, and that's pushed too.
    let old = fx.origin(&["ls-tree", "-r", "--name-only", "docs/changelog"]);
    assert_eq!(old.trim(), "README.md", "{old}");
}

#[test]
fn a_changelog_cannot_share_the_docs_branch() {
    let _home = crate::test_lock::isolated_home();
    let fx = Fixture::new();
    let yaml = format!("{}docs:\n  source: branch\n  branch: docs/shared\n", fx.yaml());
    std::fs::write(shelbi_state::projects_dir_in(&fx.home).join("demo.yaml"), yaml).unwrap();
    let reply = answer(
        "demo",
        StorageRequest::Configure {
            config: ChangelogConfig {
                branch: Some("docs/shared".into()),
                ..ChangelogConfig::default()
            },
            move_entries: false,
            shown: None,
        },
    );
    assert!(matches!(&reply, StorageReply::Failed(e) if e.contains("docs are on that branch")), "{reply:?}");
    assert!(!fx.yaml().contains("changelog:"), "nothing is written");
}
