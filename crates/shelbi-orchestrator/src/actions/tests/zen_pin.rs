//! Off GitHub, a merge lands only what Zen's latest check graded: the branch
//! and the branch it merges into are the commits on record, or nothing moves.
//!
//! These tests run git for real, which is slow on Windows, so they keep the
//! number of processes down. A fixture's commits all exist from the start, and
//! a branch moves by pointing it at another one. The real check runs where what
//! it records matters; elsewhere [`Fixture::graded`] stands in for it, and
//! [`Fixture::assert_recorded`] holds the two together. The comparison on its
//! own is tested in `zen_flow`, without a repository.

use super::*;
use crate::zen::{probe_in_workflow, ProbeReport, RebasePolicy};
use shelbi_state::zen_flow::{self, ZenFlowPhase, ZenFlowRecord};
use shelbi_state::ZenModeState;
use std::path::Path;

const TASK: &str = "t";

/// Every commit a fixture has: its name (a tag), its parent, and the files it
/// adds. `main` starts at `start`, and `feature` at `checked`.
const COMMITS: [(&str, Option<&str>, &[&str]); 5] = [
    ("start", None, &["README.md"]),
    ("checked", Some("start"), &["feature.txt"]),
    ("late", Some("checked"), &["late.txt"]),
    ("sibling", Some("start"), &["sibling.txt"]),
    ("by-hand", Some("start"), &["feature.txt"]),
];

struct Fixture {
    _home: crate::test_lock::IsolatedHome,
    _tmp: tempfile::TempDir,
    /// The hub checkout, whose refs the workspace shares.
    repo: PathBuf,
    origin: Option<PathBuf>,
    project: Project,
    task: Issue,
}

impl Fixture {
    /// A handed-off `feature` branch with one commit, and Zen on.
    fn new(with_origin: bool) -> Fixture {
        let home = crate::test_lock::isolated_home();
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("local");
        run_git(tmp.path(), &["init", "-q", "-b", "main", "local"]);
        let config = repo.join(".git/config");
        let mut settings = std::fs::read_to_string(&config).unwrap();
        settings += "[user]\n\tname = Test\n\temail = test@example.com\n";
        // Or most git commands would start another one to tidy up.
        settings += "[maintenance]\n\tauto = false\n";
        std::fs::write(&config, settings).unwrap();
        import_commits(&repo, tmp.path());
        run_git(&repo, &["reset", "-q", "--hard"]);
        // The same import gives origin the same commits, without a push.
        let origin = with_origin.then(|| {
            let origin = tmp.path().join("origin.git");
            run_git(tmp.path(), &["init", "-q", "--bare", "origin.git"]);
            import_commits(&origin, tmp.path());
            run_git(&repo, &["remote", "add", "origin", origin.to_str().unwrap()]);
            origin
        });

        let mut project = project_at(&repo, MergeStrategy::Squash);
        project.git.host = None;
        project.workspaces = vec![WorkspaceSpec {
            name: "alice".into(),
            machine: "hub".into(),
            tags: Vec::new(),
            slot: None,
        }];
        let mut task = task_on_branch(TASK, "feature");
        task.assigned_to = Some("alice".into());

        let fixture = Fixture { _home: home, _tmp: tmp, repo, origin, project, task };
        fixture.set_zen(ZenModeState::On);
        fixture
    }

    /// Run `test` on a fixture with an `origin`, then on one with no remote:
    /// the two merge along different paths.
    fn each(test: impl Fn(&Fixture)) {
        for with_origin in [true, false] {
            println!("with an origin: {with_origin}");
            test(&Fixture::new(with_origin));
        }
    }

    fn set_zen(&self, zen_mode: ZenModeState) {
        let mut state = shelbi_state::read_state(&self.project.name).unwrap();
        state.zen_mode = zen_mode;
        shelbi_state::write_state(&self.project.name, &state).unwrap();
    }

    /// Move `feature` to `commit` in the hub's repository, and on `origin`.
    fn move_branch(&self, commit: &str) {
        point(&self.repo, "feature", commit);
        if let Some(origin) = &self.origin {
            point(origin, "feature", commit);
        }
    }

    /// Move the `main` that merges land on to `commit`.
    fn move_main(&self, commit: &str) {
        match &self.origin {
            Some(origin) => point(origin, "main", commit),
            // The hub has it checked out, so its files move along.
            None => run_git(&self.repo, &["reset", "-q", "--hard", commit]),
        }
    }

    /// Run the real check in the issue's workspace.
    fn check(&self) -> ProbeReport {
        let workspace = &self.project.workspaces[0];
        let slot = crate::workspace::workspace_worktree(&self.project.machines[0], workspace);
        if !slot.exists() {
            run_git(&self.repo, &["worktree", "add", "-q", "--detach", slot.to_str().unwrap(), "start"]);
        }
        probe_in_workflow(&self.project, None, &self.task, "feature", RebasePolicy::RebaseOntoDefault)
            .unwrap()
    }

    /// What a check records for a workspace branch at `head`, with `published`
    /// as origin's copy of it and `main` at `start`.
    fn graded(&self, head: &str, published: &str) -> ZenFlowRecord {
        let shas = self.git(&self.repo, &["rev-parse", head, published, "start", &format!("{head}^{{tree}}")]);
        let shas: Vec<String> = shas.lines().map(str::to_string).collect();
        let [head_sha, published_head_sha, base_sha, tree] = <[String; 4]>::try_from(shas).unwrap();
        ZenFlowRecord {
            task_id: TASK.into(),
            repository: "repository".into(),
            repository_id: "id".into(),
            base_branch: "main".into(),
            base_sha,
            integration_sha: Some("integration".into()),
            integration_tree: Some(tree),
            head_sha,
            published_head_sha,
            phase: ZenFlowPhase::Probed,
        }
    }

    /// Put [`Self::graded`] on record without running the check.
    fn record(&self, head: &str, published: &str) {
        zen_flow::save(&self.project.name, &self.graded(head, published)).unwrap();
    }

    /// The real check recorded what [`Self::graded`] says it does. The names of
    /// the repository and of the commit it made differ, and no merge off GitHub
    /// reads them.
    fn assert_recorded(&self, head: &str, published: &str) {
        let real = zen_flow::load(&self.project.name, TASK).unwrap().unwrap();
        assert!(real.integration_sha.is_some());
        let expected = ZenFlowRecord {
            repository: real.repository.clone(),
            repository_id: real.repository_id.clone(),
            integration_sha: real.integration_sha.clone(),
            ..self.graded(head, published)
        };
        assert_eq!(real, expected);
    }

    fn merge_into(&self, target: Option<&str>) -> Result<MergeResult> {
        merge(&self.project, &self.project.name, &self.task, target)
    }

    /// The repository merges land in.
    fn published(&self) -> &Path {
        self.origin.as_deref().unwrap_or(&self.repo)
    }

    fn git(&self, repo: &Path, args: &[&str]) -> String {
        let mut argv = vec!["git"];
        argv.extend_from_slice(args);
        run_capture_stdout(&Host::Local, &repo.to_string_lossy(), &argv).unwrap().trim().to_string()
    }

    /// Every branch and its commit, in the hub's repository and on `origin`.
    fn branches(&self) -> Vec<BTreeMap<String, String>> {
        let hub = branches_in(&self.repo.join(".git"));
        std::iter::once(hub).chain(self.origin.as_deref().map(branches_in)).collect()
    }

    /// The merge is refused for `expected`, and every branch, the record and
    /// the hub's files stay as they were.
    fn assert_refused(&self, expected: &str) {
        self.assert_refused_into(None, expected);
    }

    fn assert_refused_into(&self, target: Option<&str>, expected: &str) {
        let before = self.branches();
        let error = self.merge_into(target).expect_err("the merge must be refused").to_string();
        assert!(error.contains(&format!("refusing to land `{TASK}`")), "{error}");
        assert!(error.contains(expected), "{error}");
        assert!(error.contains("Nothing was merged"), "{error}");
        assert!(error.contains(&format!("shelbi zen probe {TASK}")), "{error}");
        assert_eq!(self.branches(), before, "no branch may move");
        assert_eq!(self.git(&self.repo, &["status", "--porcelain", "-uno"]), "");
        assert!(self.has_record());
    }

    fn has_record(&self) -> bool {
        zen_flow::load(&self.project.name, TASK).unwrap().is_some()
    }

    fn assert_merged(&self, files: &[&str]) {
        let merged = self.merge_into(None).unwrap();
        assert!(matches!(merged.merge, MergeOutcome::HubSide { .. }), "{:?}", merged.merge);
        let on_main = self.git(self.published(), &["ls-tree", "--name-only", "main"]);
        assert_eq!(on_main.lines().collect::<Vec<_>>(), files);
        assert!(!self.has_record(), "a landing ends the flow");
    }
}

/// Make [`COMMITS`], `main` and `feature` in `repo`, in one git process. Their
/// dates are fixed, so every repository gets the same commits.
fn import_commits(repo: &Path, tmp: &Path) {
    let mut stream = String::new();
    for (name, parent, files) in COMMITS {
        stream += &format!(
            "commit refs/tags/{name}\ncommitter Test <test@example.com> 1700000000 +0000\n\
             data {}\n{name}\n",
            name.len()
        );
        if let Some(parent) = parent {
            stream += &format!("from refs/tags/{parent}\n");
        }
        for file in files {
            stream += &format!("M 100644 inline {file}\ndata 5\ntext\n\n");
        }
    }
    stream += "reset refs/heads/main\nfrom refs/tags/start\n\n";
    stream += "reset refs/heads/feature\nfrom refs/tags/checked\n\n";
    let path = tmp.join("commits");
    std::fs::write(&path, stream).unwrap();
    let status = shelbi_core::platform::command("git")
        .current_dir(repo)
        .args(["fast-import", "--quiet"])
        .stdin(std::fs::File::open(&path).unwrap())
        .status()
        .unwrap();
    assert!(status.success(), "git fast-import failed in {}", repo.display());
}

/// The branches of a repository, read from its files rather than by asking git.
/// Nothing in these tests packs them, and this fails if something starts to.
fn branches_in(git_dir: &Path) -> BTreeMap<String, String> {
    let branches: BTreeMap<_, _> = std::fs::read_dir(git_dir.join("refs/heads"))
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            (name, std::fs::read_to_string(entry.path()).unwrap())
        })
        .collect();
    assert!(branches.contains_key("main") && branches.contains_key("feature"), "{branches:?}");
    branches
}

/// Point `branch`, which isn't checked out in `repo`, at `commit`.
fn point(repo: &Path, branch: &str, commit: &str) {
    run_git(repo, &["update-ref", &format!("refs/heads/{branch}"), commit]);
}

#[test]
fn a_merge_is_refused_while_a_branch_is_off_the_checked_commit_and_lands_what_was_checked() {
    Fixture::each(|f| {
        let report = f.check();
        f.assert_recorded("checked", "checked");

        f.move_branch("late");
        f.assert_refused("branch `feature` moved after the check");
        // An emptied branch is refused too, not taken for merged.
        f.move_branch("start");
        f.assert_refused("branch `feature` moved after the check");
        f.move_branch("checked");

        f.move_main("sibling");
        f.assert_refused("base `main` moved after the check");
        f.move_main("start");

        point(f.published(), "release", "start");
        f.assert_refused_into(
            Some("release"),
            "the merge goes into `release`, but the check graded it against `main`",
        );

        f.assert_merged(&["README.md", "feature.txt"]);
        let tree = |repo: &Path, rev: &str| f.git(repo, &["rev-parse", &format!("{rev}^{{tree}}")]);
        assert_eq!(
            tree(f.published(), "main"),
            tree(&f.repo, report.integration_sha.as_deref().unwrap()),
        );
    });
}

/// A host nobody can place is asked about first, whatever the check graded, and
/// the check's record is still there to hold the merge once that's answered.
#[test]
fn a_merge_asks_about_an_unknown_host_first_and_keeps_the_record() {
    let mut f = Fixture::new(true);
    f.record("checked", "checked");
    f.move_branch("late");
    let origin = f.published().to_str().unwrap().to_string();
    run_git(&f.repo, &["remote", "set-url", "origin", "git@git.corp.invalid:acme/widgets.git"]);

    let before = f.branches();
    let error = f.merge_into(None).unwrap_err().to_string();
    assert!(error.contains("git.corp.invalid") && error.contains("Code host"), "{error}");
    assert_eq!(f.branches(), before, "no branch may move");
    assert!(f.has_record());

    f.project.git.host = Some(shelbi_core::GitHost::Local);
    run_git(&f.repo, &["remote", "set-url", "origin", &origin]);
    f.assert_refused("branch `feature` moved after the check");
    f.move_branch("checked");
    f.assert_merged(&["README.md", "feature.txt"]);
}

/// The new check rebases the branch, and the merge leaves it as it is.
#[test]
fn a_new_check_after_a_refusal_lets_the_moved_branches_merge() {
    Fixture::each(|f| {
        f.record("checked", "checked");
        f.move_branch("late");
        f.move_main("sibling");
        f.assert_refused("branch `feature` moved after the check");

        let report = f.check();
        assert_ne!(report.head_sha, report.published_head_sha, "the check rebased the branch");
        let before = f.branches();
        f.assert_merged(&["README.md", "feature.txt", "late.txt", "sibling.txt"]);
        for (before, after) in before.iter().zip(f.branches()) {
            assert_eq!(after["feature"], before["feature"]);
        }
    });
}

/// The check reads the workspace's branch and the merge reads origin's, so
/// commits that never reached origin were checked but wouldn't be merged.
#[test]
fn work_checked_but_never_pushed_is_refused_until_it_is_on_origin() {
    let f = Fixture::new(true);
    let origin = f.published();
    point(&f.repo, "feature", "late");
    f.check();
    f.assert_recorded("late", "checked");
    f.assert_refused("doesn't hold the work the check graded");

    // Same when origin has nothing to merge yet: that isn't "already merged".
    point(origin, "feature", "start");
    f.record("late", "start");
    f.assert_refused("doesn't hold the work the check graded");

    point(origin, "feature", "late");
    f.assert_merged(&["README.md", "feature.txt", "late.txt"]);
}

/// Merging by hand is the way around a refusal, so the move after it goes
/// ahead although the target moved.
#[test]
fn a_branch_already_merged_by_hand_has_nothing_left_to_land() {
    Fixture::each(|f| {
        f.record("checked", "checked");
        f.move_main("by-hand");
        let merged = f.merge_into(None).unwrap();
        assert_eq!(merged.merge, MergeOutcome::AlreadyIntegrated { target: "main".into() });
        assert!(!f.has_record());
    });
}

#[test]
fn with_no_check_on_record_or_zen_off_the_merge_takes_the_branch_as_it_is() {
    Fixture::each(|f| {
        assert!(!f.has_record());
        f.assert_merged(&["README.md", "feature.txt"]);

        f.record("checked", "checked");
        f.move_branch("late");
        f.move_main("sibling");
        f.set_zen(ZenModeState::Off);
        f.assert_merged(&["README.md", "feature.txt", "late.txt", "sibling.txt"]);
    });
}

/// The branch moves while the merge is under way (git runs `post-checkout` as
/// the merge makes its worktree). What lands is still the commit compared.
#[cfg(unix)]
#[test]
fn a_branch_that_moves_during_the_merge_lands_as_it_was_compared() {
    Fixture::each(|f| {
        f.record("checked", "checked");
        shelbi_state::test_support::write_executable(
            f.repo.join(".git/hooks/post-checkout"),
            "#!/bin/sh\ngit update-ref refs/heads/feature late\n\
             git update-ref refs/remotes/origin/feature late\n",
        );
        f.assert_merged(&["README.md", "feature.txt"]);
        let at = f.git(&f.repo, &["rev-parse", "feature", "late"]);
        let (feature, late) = at.split_once('\n').unwrap();
        assert_eq!(feature, late, "the hook ran");
    });
}
