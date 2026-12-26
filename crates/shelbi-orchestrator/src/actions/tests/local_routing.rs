//! A project's hosting decides its route: with no remote, merging is a git
//! merge in the hub checkout's own refs; with a remote that isn't GitHub, it
//! fetches, merges and pushes there; neither ever calls `gh`. A GitHub
//! project still goes through `gh`, and a `gh` failure there still fails.

use super::*;

/// The project over `local` with `git.host` unset: auto-detected from its
/// `origin`, the way every existing project starts.
fn auto_project(local: &std::path::Path) -> Project {
    let mut project = project_at(local, MergeStrategy::Squash);
    project.git.host = None;
    project
}

/// A repository with no remote: `main` with one commit, checked out, and a
/// `feature` branch two commits ahead of it.
fn repo_without_remote() -> (tempfile::TempDir, PathBuf) {
    let (tmp, repo) = fixture_repo_with_feature();
    commit_on(&repo, "feature", "feature.txt", "widget\n", "feat: the widget");
    commit_on(&repo, "feature", "feature.txt", "widget, fixed\n", "fix: a typo");
    (tmp, repo)
}

/// Commit `file` = `body` on `branch`, then check `main` back out.
fn commit_on(repo: &std::path::Path, branch: &str, file: &str, body: &str, subject: &str) {
    run_git(repo, &["checkout", "-q", branch]);
    std::fs::write(repo.join(file), body).unwrap();
    run_git(repo, &["add", file]);
    run_git(repo, &["commit", "-q", "-m", subject]);
    run_git(repo, &["checkout", "-q", "main"]);
}

fn git_out(repo: &std::path::Path, args: &[&str]) -> String {
    let mut argv = vec!["git"];
    argv.extend_from_slice(args);
    run_capture_stdout(&Host::Local, &repo.to_string_lossy(), &argv).unwrap()
}

fn subjects(repo: &std::path::Path, rev: &str) -> Vec<String> {
    git_out(repo, &["log", rev, "--format=%s"]).lines().map(str::to_string).collect()
}

/// `merge()` with every git/gh call recorded: the result, and whether any
/// call was `gh`.
fn merge_recorded(project: &Project, task: &Issue) -> (Result<MergeResult>, bool) {
    crate::git::record_git_invocations();
    let result = merge(project, "fixture", task, None);
    let calls = crate::git::take_git_invocations();
    (result, calls.iter().any(|argv| argv.first().map(String::as_str) == Some("gh")))
}

#[test]
fn the_hosting_follows_the_origin_and_the_setting() {
    let (_tmp, repo) = fixture_repo_with_feature();
    let hosting = |p: &Project| hosting_at(p, &repo);
    assert_eq!(
        hosting(&auto_project(&repo)),
        shelbi_state::git_host::Capabilities::LocalGit { origin: false }
    );
    run_git(&repo, &["remote", "add", "origin", "git@github.com:owner/repo.git"]);
    assert!(hosting(&auto_project(&repo)).on_github(), "a GitHub origin is GitHub");
    let mut local = auto_project(&repo);
    local.git.host = Some(shelbi_core::GitHost::Local);
    assert!(!hosting(&local).on_github(), "the setting wins");
}

#[test]
fn a_host_nobody_can_place_is_asked_about_before_anything_is_merged() {
    let _home = crate::test_lock::isolated_home();
    let (_tmp, repo) = repo_without_remote();
    let bare = tempfile::tempdir().unwrap();
    run_git(bare.path(), &["init", "-q", "--bare", "-b", "main"]);
    run_git(&repo, &["remote", "add", "origin", &bare.path().to_string_lossy()]);
    run_git(&repo, &["push", "-q", "origin", "main", "feature"]);
    // The address of a server that could be anything.
    run_git(&repo, &["remote", "set-url", "origin", "git@git.corp.invalid:acme/widgets.git"]);
    let task = task_on_branch("t", "feature");
    let tip = || git_out(bare.path(), &["rev-parse", "main"]);
    let before = tip();

    let mut project = auto_project(&repo);
    assert!(!hosting_at(&project, &repo).on_github(), "it counts as plain Git");
    for _ in 0..2 {
        let (result, called_gh) = merge_recorded(&project, &task);
        let said = result.unwrap_err().to_string();
        assert!(said.contains("git.corp.invalid") && said.contains("Code host"), "{said}");
        assert!(!called_gh);
        assert_eq!(tip(), before, "nothing reached the target");
    }

    // Once the project says, it merges (to a server that answers).
    project.git.host = Some(shelbi_core::GitHost::Local);
    run_git(&repo, &["remote", "set-url", "origin", &bare.path().to_string_lossy()]);
    merge_recorded(&project, &task).0.unwrap();
    assert_ne!(tip(), before);
}

#[test]
fn with_no_remote_merging_squashes_into_the_checked_out_base_without_gh() {
    let _home = crate::test_lock::isolated_home();
    let (_tmp, repo) = repo_without_remote();
    let project = auto_project(&repo);
    let task = task_on_branch("t", "feature");

    let (result, called_gh) = merge_recorded(&project, &task);
    let result = result.unwrap();
    assert!(!called_gh, "a project with no remote never calls gh");
    let MergeOutcome::HubSide { sha, target } = &result.merge else {
        panic!("expected a local merge, got {:?}", result.merge);
    };
    assert_eq!(target, "main");
    // One squash commit, titled after the branch's first commit.
    assert_eq!(subjects(&repo, "main"), ["feat: the widget", "init"]);
    assert_eq!(git_out(&repo, &["rev-parse", "main"]).trim(), sha);
    // `main` is checked out in the hub: its files followed, and it's clean.
    assert_eq!(std::fs::read_to_string(repo.join("feature.txt")).unwrap(), "widget, fixed\n");
    assert_eq!(git_out(&repo, &["status", "--porcelain"]).trim(), "");

    // Merging again changes nothing.
    let (again, _) = merge_recorded(&project, &task);
    assert_eq!(again.unwrap().merge, MergeOutcome::AlreadyIntegrated { target: "main".into() });
    assert_eq!(subjects(&repo, "main").len(), 2);
}

#[test]
fn with_no_remote_a_base_nobody_has_checked_out_moves_by_ref() {
    let _home = crate::test_lock::isolated_home();
    let (_tmp, repo) = repo_without_remote();
    run_git(&repo, &["checkout", "-q", "-b", "scratch"]);
    let mut project = auto_project(&repo);
    project.git.merge_strategy = MergeStrategy::Merge;

    let (result, called_gh) = merge_recorded(&project, &task_on_branch("t", "feature"));
    assert!(!called_gh);
    assert!(matches!(result.unwrap().merge, MergeOutcome::HubSide { .. }));
    // `merge` keeps the branch's commits under a merge commit.
    let log = subjects(&repo, "main");
    assert_eq!(log.len(), 4, "{log:?}");
    assert!(log[0].starts_with("Merge "), "{log:?}");
    assert_eq!(git_out(&repo, &["symbolic-ref", "--short", "HEAD"]).trim(), "scratch", "the hub stays put");
}

#[test]
fn with_no_remote_a_branch_cut_from_an_old_base_is_rebased_first() {
    let _home = crate::test_lock::isolated_home();
    let (_tmp, repo) = repo_without_remote();
    // `main` moves on after `feature` was cut.
    std::fs::write(repo.join("other.txt"), "sibling\n").unwrap();
    run_git(&repo, &["add", "other.txt"]);
    run_git(&repo, &["commit", "-q", "-m", "feat: a sibling"]);

    let (result, _) = merge_recorded(&auto_project(&repo), &task_on_branch("t", "feature"));
    result.unwrap();
    assert_eq!(subjects(&repo, "main"), ["feat: the widget", "feat: a sibling", "init"]);
    assert!(repo.join("other.txt").exists(), "the sibling's work stays");
}

#[test]
fn with_no_remote_a_conflicting_branch_goes_back_to_its_worker() {
    let _home = crate::test_lock::isolated_home();
    let (_tmp, repo) = repo_without_remote();
    std::fs::write(repo.join("feature.txt"), "main's own\n").unwrap();
    run_git(&repo, &["add", "feature.txt"]);
    run_git(&repo, &["commit", "-q", "-m", "main's take"]);
    let before = git_out(&repo, &["rev-parse", "main", "feature"]);

    let (result, _) = merge_recorded(&auto_project(&repo), &task_on_branch("t", "feature"));
    match result {
        Err(Error::RebaseConflict { branch, target, .. }) => {
            assert_eq!((branch.as_str(), target.as_str()), ("feature", "main"));
        }
        other => panic!("expected a rebase conflict, got {other:?}"),
    }
    assert_eq!(git_out(&repo, &["rev-parse", "main", "feature"]), before, "nothing moved");
}

#[test]
fn with_no_remote_children_restack_locally_and_branches_delete_locally() {
    let _home = crate::test_lock::isolated_home();
    let (_tmp, repo) = repo_without_remote();
    // `child` is stacked on `feature`.
    run_git(&repo, &["branch", "child", "feature"]);
    commit_on(&repo, "child", "child.txt", "child\n", "child work");
    let mut parent = task_on_branch("par", "feature");
    parent.id = "par".into();
    write_task_file("fixture", &parent);
    let mut child = task_on_branch("ch", "child");
    child.depends_on = vec!["par".into()];
    write_task_file("fixture", &child);
    let project = auto_project(&repo);

    let (result, called_gh) = merge_recorded(&project, &parent);
    let result = result.unwrap();
    assert!(!called_gh);
    match result.restacks.as_slice() {
        [RestackOutcome::Restacked { task_id, new_base, retargeted_pr, .. }] => {
            assert_eq!((task_id.as_str(), new_base.as_str(), *retargeted_pr), ("ch", "main", None));
        }
        other => panic!("expected the child restacked, got {other:?}"),
    }
    assert_eq!(subjects(&repo, "child"), ["child work", "feat: the widget", "init"]);

    // The merged branch goes from the hub's refs; there's no remote to touch.
    assert_eq!(delete_branch(&project, &parent).unwrap(), DeleteOutcome::Deleted);
    assert!(!local_branch_exists(&Host::Local, &repo.to_string_lossy(), "feature").unwrap());
}

#[test]
fn with_no_remote_the_pr_actions_and_the_push_have_nothing_to_do() {
    let _home = crate::test_lock::isolated_home();
    let (_tmp, repo) = repo_without_remote();
    let project = auto_project(&repo);
    // Unassigned: a push or a PR that got as far as the workspace would fail.
    let task = task_on_branch("t", "feature");
    crate::git::record_git_invocations();
    push_branch(&project, &task).unwrap();
    assert_eq!(open_pr(&project, "fixture", &task, "body", None).unwrap(), None);
    assert_eq!(close_pr(&project, &task).unwrap(), None);
    assert_eq!(detect_open_pr(&project, "feature").unwrap(), None);
    assert!(crate::git::take_git_invocations().is_empty(), "no git or gh ran");
}

#[test]
fn with_an_origin_off_github_merging_fetches_merges_and_pushes_without_gh() {
    let _home = crate::test_lock::isolated_home();
    let (_tmp, _remote, local) = fixture_repo_with_origin();
    advance_feature_with_origin(&local);
    let project = auto_project(&local);
    assert!(!hosting_at(&project, &local).on_github(), "a bare repository on disk isn't GitHub");

    let (result, called_gh) = merge_recorded(&project, &task_on_branch("t", "feature"));
    let result = result.unwrap();
    assert!(!called_gh, "an origin off GitHub never calls gh");
    let MergeOutcome::HubSide { sha, .. } = &result.merge else {
        panic!("expected a hub-side merge, got {:?}", result.merge);
    };
    run_git(&local, &["fetch", "-q", "origin"]);
    assert_eq!(git_out(&local, &["rev-parse", "origin/main"]).trim(), sha, "pushed to origin");
    assert_eq!(subjects(&local, "origin/main"), ["feature work", "init"]);
}

#[test]
fn a_github_project_still_asks_gh_and_a_gh_failure_still_fails() {
    let _g = crate::test_lock::acquire();
    let home = fresh_shelbi_home("github-gh-fails");
    let (_tmp, _remote, local) = fixture_repo_with_origin();
    advance_feature_with_origin(&local);
    // On GitHub by setting (the fixture's origin is a stand-in).
    let project = project_at(&local, MergeStrategy::Squash);

    let stub = tempfile::tempdir().unwrap();
    let bin = stub.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    shelbi_state::test_support::write_executable(
        bin.join("gh"),
        "#!/bin/sh\necho 'gh: authentication required' >&2\nexit 4\n",
    );
    std::fs::write(
        stub.path().join(".profile"),
        format!("export PATH=\"{}:$PATH\"\n", crate::test_lock::sh_path(&bin)),
    )
    .unwrap();
    let prev_shell = std::env::var_os("SHELL");
    let prev_home = std::env::var_os("HOME");
    std::env::set_var("SHELL", "/bin/sh");
    std::env::set_var("HOME", stub.path());
    std::env::set_var("SHELBI_HOME", &home);

    let (result, called_gh) = merge_recorded(&project, &task_on_branch("t", "feature"));

    match prev_shell {
        Some(v) => std::env::set_var("SHELL", v),
        None => std::env::remove_var("SHELL"),
    }
    match prev_home {
        Some(v) => std::env::set_var("HOME", v),
        None => std::env::remove_var("HOME"),
    }
    std::env::remove_var("SHELBI_HOME");

    assert!(called_gh, "a GitHub project looks for its PR with gh");
    let err = result.unwrap_err().to_string();
    assert!(err.contains("authentication required"), "{err}");
    // Nothing was merged hub-side behind gh's back.
    assert_eq!(subjects(&local, "origin/main"), ["init"]);
}
