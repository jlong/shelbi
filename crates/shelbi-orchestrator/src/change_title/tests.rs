//! Each test builds a branch in a real repository and asks what it's called.

use std::path::Path;

use super::*;

const ISSUE: &str = "PRs are named after the last commit";

fn issue() -> Issue {
    let now = chrono::Utc::now();
    Issue {
        id: "pr-title".into(),
        title: ISSUE.into(),
        column: shelbi_core::Column::in_progress(),
        priority: 0,
        assigned_to: None,
        workflow: None,
        branch: None,
        pr: None,
        depends_on: Vec::new(),
        prefers_machine: None,
        zen: None,
        launch: None,
        params: Default::default(),
        created_at: now,
        updated_at: now,
    }
}

/// A repository on `topic`, cut from a `main` with one commit.
struct Repo(tempfile::TempDir);

impl Repo {
    fn new() -> Repo {
        static REPO: std::sync::OnceLock<crate::repo_snapshot::Snapshot> = std::sync::OnceLock::new();
        let built = REPO.get_or_init(|| {
            crate::repo_snapshot::Snapshot::of(|dir| {
                let repo = Repo(tempfile::tempdir_in(dir).unwrap());
                repo.build();
                // Its files are what the snapshot is of, not its directory.
                for entry in std::fs::read_dir(repo.path()).unwrap() {
                    let entry = entry.unwrap();
                    std::fs::rename(entry.path(), dir.join(entry.file_name())).unwrap();
                }
            })
        });
        Repo(built.write_out())
    }

    fn build(&self) {
        self.git(&["init", "-q", "-b", "main"]);
        self.git(&["config", "user.email", "test@example.com"]);
        self.git(&["config", "user.name", "Test"]);
        self.git(&["config", "commit.gpgsign", "false"]);
        self.commit("base.txt", "chore: start");
        self.git(&["checkout", "-q", "-b", "topic"]);
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn git(&self, args: &[&str]) -> String {
        let out = std::process::Command::new("git").current_dir(self.path()).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// Commit a change to `file`.
    fn commit(&self, file: &str, message: &str) {
        let path = self.path().join(file);
        let was = std::fs::read_to_string(&path).unwrap_or_default();
        std::fs::write(path, format!("{was}{message}\n")).unwrap();
        self.git(&["add", "-A"]);
        // From a file: a long message doesn't fit on a Windows command line.
        std::fs::write(self.path().join(".git/MESSAGE"), message).unwrap();
        self.git(&["commit", "-q", "-F", ".git/MESSAGE"]);
    }

    fn remove(&self, file: &str, message: &str) {
        self.git(&["rm", "-q", file]);
        self.git(&["commit", "-q", "-m", message]);
    }

    /// Another change lands on `main`, and `topic` merges it.
    fn merge_main(&self) {
        self.git(&["checkout", "-q", "main"]);
        self.commit("other.txt", "feat: somebody else's work");
        self.git(&["checkout", "-q", "topic"]);
        self.git(&["merge", "-q", "--no-ff", "-m", "Merge main into jlong/topic", "main"]);
    }

    fn describe(&self) -> ChangeTitle {
        describe_change(&Host::Local, &self.path().to_string_lossy(), "main", "HEAD", &issue())
    }

    fn title(&self) -> String {
        self.describe().title
    }
}

#[test]
fn a_single_commit_names_the_change_and_gives_its_message() {
    let repo = Repo::new();
    repo.commit("a.txt", "fix: hold the tabs still\n\nThey moved.\n\nCo-Authored-By: A <a@example.com>");
    let change = repo.describe();
    assert_eq!(change.title, "fix: hold the tabs still");
    assert_eq!(
        change.message,
        "fix: hold the tabs still\n\nThey moved.\n\nCo-Authored-By: A <a@example.com>"
    );
}

#[test]
fn a_merge_at_the_end_does_not_name_the_change() {
    let repo = Repo::new();
    repo.commit("a.txt", "fix: hold the tabs still");
    repo.merge_main();
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "Merge main into jlong/topic");
    assert_eq!(repo.title(), "fix: hold the tabs still");
}

#[test]
fn an_empty_commit_at_the_end_does_not_name_the_change() {
    let repo = Repo::new();
    repo.commit("a.txt", "fix: hold the tabs still");
    repo.git(&["commit", "-q", "--allow-empty", "-m", "Run CI again"]);
    assert_eq!(repo.title(), "fix: hold the tabs still");
}

/// #2972: the pushed commit was made an ancestor of its rebase, so the branch has
/// the work twice under a merge that changes nothing.
#[test]
fn a_pushed_commit_kept_under_its_rebase_counts_once() {
    let repo = Repo::new();
    repo.commit("a.txt", "fix: hold the tabs still");
    let pushed = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["checkout", "-q", "main"]);
    repo.commit("other.txt", "feat: somebody else's work");
    repo.git(&["checkout", "-q", "topic"]);
    repo.git(&["rebase", "-q", "main"]);
    repo.git(&["merge", "-q", "-s", "ours", "-m", "Keep the pushed commit as an ancestor of its rebase", &pushed]);
    let change = repo.describe();
    assert_eq!(change.title, "fix: hold the tabs still");
    assert_eq!(change.message, "fix: hold the tabs still");
}

/// #2952 and #2977: screenshots are committed for the PR, then removed.
#[test]
fn a_cleanup_at_the_end_does_not_name_the_change() {
    let repo = Repo::new();
    // Untyped, so only what the commits did can tell them apart.
    repo.commit("a.txt", "Hold the tabs still");
    repo.commit("shot.png", "The PR's screenshots");
    repo.remove("shot.png", "Remove the PR's screenshots");
    let change = repo.describe();
    assert_eq!(change.title, "Hold the tabs still");
    assert_eq!(change.message, "Hold the tabs still");
}

#[test]
fn a_cleanup_of_the_change_itself_does_not_name_it() {
    let repo = Repo::new();
    repo.commit("a.txt", "feat(desktop): the new window");
    repo.commit("a.txt", "chore: remove a debug line");
    assert_eq!(repo.title(), "feat(desktop): the new window");
}

#[test]
fn the_one_feature_among_supporting_commits_names_the_change() {
    let repo = Repo::new();
    repo.commit("t.txt", "test: the window opens");
    repo.commit("a.txt", "feat(desktop)!: the new window");
    repo.commit("d.txt", "docs: the new window");
    repo.merge_main();
    let change = repo.describe();
    assert_eq!(change.title, "feat(desktop)!: the new window");
    assert_eq!(
        change.message,
        "feat(desktop)!: the new window\n\n* test: the window opens\n\n\
         * feat(desktop)!: the new window\n\n* docs: the new window"
    );
}

#[test]
fn several_commits_without_a_clear_choice_take_the_issues_title() {
    for (first, last) in [
        ("feat: the new window", "fix: what the review found"),
        ("Add the window", "Remove a debug line"),
        ("feat: the new window", "Remove a debug line"),
        ("docs: one page", "docs: another page"),
        ("feat: the new window", "Note: not a commit type"),
    ] {
        let repo = Repo::new();
        repo.commit("a.txt", first);
        repo.commit("a.txt", last);
        let change = repo.describe();
        assert_eq!(change.title, ISSUE, "{first} / {last}");
        assert_eq!(change.message, format!("{ISSUE}\n\n* {first}\n\n* {last}"));
    }
}

/// #2758: `main` was merged by squashing, so an ordinary commit has a merge's
/// subject and most of the branch's work. The small one after it can't speak for both.
#[test]
fn a_squashed_merge_never_names_the_change_or_leaves_it_to_the_rest() {
    let repo = Repo::new();
    repo.commit("a.txt", "Merge main into jlong/split-panes");
    assert_eq!(repo.title(), ISSUE);
    repo.commit("t.txt", "fix(test): build the paths another way");
    assert_eq!(repo.title(), ISSUE);
}

#[test]
fn a_change_that_merges_something_is_not_a_merge() {
    let repo = Repo::new();
    repo.commit("a.txt", "Merge the two lists into one");
    assert_eq!(repo.title(), "Merge the two lists into one");
}

#[test]
fn a_fixup_leaves_the_name_to_the_commit_it_fixes() {
    let repo = Repo::new();
    repo.commit("a.txt", "Hold the tabs still");
    repo.commit("a.txt", "fixup! Hold the tabs still");
    assert_eq!(repo.title(), "Hold the tabs still");
}

#[test]
fn a_skip_ci_meant_for_one_commit_stays_out_of_the_message() {
    let repo = Repo::new();
    repo.commit("a.txt", "Add the window");
    repo.commit("b.txt", "Fix a typo [skip ci]");
    repo.commit("c.txt", "Add the menu");
    assert_eq!(repo.describe().message, format!("{ISSUE}\n\n* Add the window\n\n* Add the menu"));
}

#[test]
fn several_commits_with_too_much_text_are_listed_by_subject() {
    let repo = Repo::new();
    let body = "All about it. ".repeat(MAX_MESSAGE / 20);
    repo.commit("a.txt", &format!("Add the window\n\n{body}"));
    repo.commit("b.txt", &format!("Add the menu\n\n{body}"));
    assert_eq!(repo.describe().message, format!("{ISSUE}\n\n* Add the window\n\n* Add the menu"));
}

#[test]
fn a_single_commit_with_too_much_text_is_cut_after_a_whole_line() {
    let repo = Repo::new();
    // `é` is two bytes, so a cut that counts bytes could split one.
    let line = "é".repeat(50);
    let body = vec![line.as_str(); MAX_MESSAGE / 100].join("\n");
    repo.commit("a.txt", &format!("Add the window\n\n{body}"));
    let change = repo.describe();
    assert_eq!(change.title, "Add the window");
    assert!(change.message.len() <= MAX_MESSAGE, "{} bytes", change.message.len());
    assert!(change.message.len() > MAX_MESSAGE - 200, "{} bytes", change.message.len());
    let kept = change.message.strip_suffix(CUT).unwrap();
    assert!(kept.starts_with("Add the window\n\n"));
    assert!(kept.lines().skip(2).all(|l| l == line), "a line was split");
}

#[test]
fn a_list_of_too_many_subjects_is_cut_after_a_whole_one() {
    let repo = Repo::new();
    // A few long subjects take as much room as very many short ones.
    let subjects: Vec<String> =
        (0..8).map(|i| format!("Part {i}{}", " and more".repeat(MAX_MESSAGE / 50))).collect();
    for subject in &subjects {
        repo.commit("a.txt", subject);
    }
    let change = repo.describe();
    assert_eq!(change.title, ISSUE);
    assert!(change.message.len() <= MAX_MESSAGE, "{} bytes", change.message.len());
    let kept = change.message.strip_suffix(CUT).unwrap();
    let list = subjects[..5].iter().fold(ISSUE.to_string(), |all, s| format!("{all}\n\n* {s}"));
    assert_eq!(kept, list);
}

/// A subject is all of a commit's first paragraph, so one line can be too long.
#[test]
fn a_single_line_that_is_too_long_is_cut_between_characters() {
    for start in ["", "a"] {
        let mut message = format!("{start}{}", "é".repeat(MAX_MESSAGE));
        cut(&mut message);
        assert!(message.len() <= MAX_MESSAGE);
        assert!(message.strip_suffix(CUT).unwrap().ends_with('é'));
    }
}

#[test]
fn commits_that_cannot_be_read_leave_the_issues_title() {
    let repo = Repo::new();
    repo.commit("a.txt", "Add the window");
    let wt = repo.path().to_string_lossy().into_owned();
    let mut issue = issue();
    let change = describe_change(&Host::Local, &wt, "origin/gone", "HEAD", &issue);
    assert_eq!((change.title.as_str(), change.message.as_str()), (ISSUE, ISSUE));
    issue.title = " ".into();
    assert_eq!(describe_change(&Host::Local, &wt, "origin/gone", "HEAD", &issue).title, "pr-title");
}
