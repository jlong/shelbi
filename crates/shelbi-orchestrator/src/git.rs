//! Shared git/gh helpers for the per-workflow action primitives and the
//! Zen Mode merge primitives. Kept here so `zen.rs` and `actions.rs` don't
//! drift on the basics — running a shell command in a worktree, finding
//! the right host for an operation, looking up an open PR, composing a PR
//! body, parsing the PR number out of `gh pr create`'s URL.

use std::path::{Path, PathBuf};
use std::process::Output;

use chrono::{DateTime, Utc};
use shelbi_core::{Error, Host, MachineKind, MergeStrategy, PrState, Project, Result, Issue};

use crate::workspace::workspace_worktree;

/// Run `argv` with cwd = `dir` on `host`, picking up the user's login
/// `PATH` on both local and remote hosts so `gh` / `git` (and anything
/// else a per-workflow primitive may reach for) resolve the same way they
/// do in the user's own terminal.
///
/// We can't trust the orchestrator's inherited environment on local
/// either: when shelbi is launched outside an interactive terminal (from
/// launchd, Spotlight, a cron schedule, or a tmux server that itself
/// started in a non-login context), the inherited `PATH` is the
/// `/usr/bin:/bin` skeleton and is missing every tool installed via a
/// version manager or under `/opt/homebrew/bin`. The login shell sources
/// the user's rc files and rebuilds `PATH` the same way it does in
/// their terminal — see [`login_shell_prefix`] for the exact contract.
pub(crate) fn run_in_dir(host: &Host, dir: &str, argv: &[&str]) -> Result<Output> {
    run_in_dir_with_deadline(host, dir, argv, GIT_OP_DEADLINE)
}

/// Wall-clock ceiling on a single git/gh invocation routed through
/// [`run_in_dir`]. Generous enough that no healthy `git push` / `gh pr
/// create` / `git fetch` brushes it, low enough that a wedged network op
/// (a dead SSH connection to `git@github.com`, a Tailscale web-auth park)
/// fails the step in a couple of minutes instead of freezing the caller.
///
/// The poller runs every per-workflow action (`push_branch`, `open_pr`,
/// `merge`, `delete_branch`) through here on a single workspace thread, so
/// without a bound one hung child stalls that workspace's whole poll loop
/// indefinitely — the exact six-minute freeze this guards against.
const GIT_OP_DEADLINE: std::time::Duration = std::time::Duration::from_secs(120);

/// [`run_in_dir`] with an explicit wall-clock `deadline` instead of the
/// [`GIT_OP_DEADLINE`] default — split out so tests can drive the timeout
/// path with a short deadline. On a timeout the child (and the whole
/// process group it leads, ssh grandchildren included) is killed and the
/// `ErrorKind::TimedOut` is surfaced to the caller after a `warn`.
pub(crate) fn run_in_dir_with_deadline(
    host: &Host,
    dir: &str,
    argv: &[&str],
    deadline: std::time::Duration,
) -> Result<Output> {
    #[cfg(test)]
    record_git_invocation(argv);
    let escaped: Vec<String> = argv.iter().map(|a| shelbi_agent::shell_escape(a)).collect();
    let line = format!(
        "cd {} && {}",
        shelbi_agent::shell_escape(dir),
        escaped.join(" ")
    );
    match run_login_shell_script_with_deadline(host, &line, deadline) {
        Ok(out) => Ok(out),
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
            tracing::warn!(
                dir = %dir,
                argv = ?argv,
                deadline_secs = deadline.as_secs(),
                error = %e,
                "git/gh command exceeded its wall-clock deadline and was killed",
            );
            Err(Error::Io(e))
        }
        Err(e) => Err(Error::Io(e)),
    }
}

/// A `gh` call that spends the GraphQL budget, run in the checkout at `dir`
/// under the hub's shared rate-limit parking and recorded as `caller` in
/// `gh-requests.log` (see [`shelbi_state::graphql_governed`]). Returns stdout.
///
/// A response that answered for the repository but failed for part of the query
/// is returned for the caller to judge, although `gh` exits non-zero on it.
pub(crate) struct GovernedGh<'a> {
    pub project: &'a str,
    /// The GitHub host the call goes to, which the parking is kept per.
    pub gh_host: &'a str,
    pub caller: &'a str,
    /// Names the call in errors: its arguments, less anything secret.
    pub what: &'a str,
}

impl GovernedGh<'_> {
    pub(crate) fn run(&self, host: &Host, dir: &str, argv: &[&str]) -> Result<String> {
        shelbi_state::graphql_governed(self.project, self.gh_host, self.caller, self.what, &|| {
            let out = run_gh(host, dir, argv)?;
            let body = String::from_utf8_lossy(&out.stdout).into_owned();
            if out.status.success() || answers_for_repository(&body) {
                return Ok(body);
            }
            Err(Error::Command {
                cmd: format!("gh {}", self.what),
                status: out.status.to_string(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            })
        })
    }
}

fn answers_for_repository(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .is_ok_and(|v| v.pointer("/data/repository").is_some_and(serde_json::Value::is_object))
}

fn run_gh(host: &Host, dir: &str, argv: &[&str]) -> Result<Output> {
    #[cfg(test)]
    if let Some(out) = fake_gh::answer(argv) {
        return Ok(out);
    }
    run_in_dir(host, dir, argv)
}

/// Stands in for `gh` in [`GovernedGh`] calls on one test thread, below the
/// parking and the request log, so a test counts what would reach GitHub.
#[cfg(test)]
pub(crate) mod fake_gh {
    use std::cell::RefCell;
    use std::process::Output;

    type Fake = Box<dyn FnMut(&[&str]) -> Output>;

    thread_local! {
        static FAKE: RefCell<Option<Fake>> = const { RefCell::new(None) };
    }

    /// Removes the fake when dropped.
    pub(crate) struct Installed;

    impl Drop for Installed {
        fn drop(&mut self) {
            FAKE.with(|f| *f.borrow_mut() = None);
        }
    }

    pub(crate) fn install(fake: impl FnMut(&[&str]) -> Output + 'static) -> Installed {
        FAKE.with(|f| *f.borrow_mut() = Some(Box::new(fake)));
        Installed
    }

    pub(super) fn answer(argv: &[&str]) -> Option<Output> {
        FAKE.with(|f| f.borrow_mut().as_mut().map(|fake| fake(argv)))
    }
}

// Test-only recorder of the argv every `run_in_dir_with_deadline` call
// spawns, so a test can assert *which* git commands ran (e.g. that a no-op
// `push_branch` never reached `git push`). Off unless a test opts in via
// `record_git_invocations`; the real command still runs.
#[cfg(test)]
thread_local! {
    static GIT_INVOCATIONS: std::cell::RefCell<Option<Vec<Vec<String>>>> =
        const { std::cell::RefCell::new(None) };
}

/// Begin recording git/gh invocations on this thread; clears any prior log.
#[cfg(test)]
pub(crate) fn record_git_invocations() {
    GIT_INVOCATIONS.with(|c| *c.borrow_mut() = Some(Vec::new()));
}

/// Take and stop the recording started by [`record_git_invocations`],
/// returning each invocation's argv in call order.
#[cfg(test)]
pub(crate) fn take_git_invocations() -> Vec<Vec<String>> {
    GIT_INVOCATIONS.with(|c| c.borrow_mut().take().unwrap_or_default())
}

#[cfg(test)]
fn record_git_invocation(argv: &[&str]) {
    GIT_INVOCATIONS.with(|c| {
        if let Some(log) = c.borrow_mut().as_mut() {
            log.push(argv.iter().map(|a| a.to_string()).collect());
        }
    });
}

/// Hand `script` to a login shell on `host`.
///
/// Local just spawns `$SHELL -lc <script>` through `std::process`, which
/// passes `script` as a single argv element — so the shell sees exactly
/// the string we built.
///
/// SSH is the historical trap. `shelbi_ssh::build_command` now shell-
/// escapes every argv element at the wire (F2), so we can no longer smuggle
/// a bare `$SHELL` token across for the remote account shell to expand — it
/// would arrive single-quoted and the remote shell would try to `exec` a
/// file literally named `$SHELL`. Instead we hand the remote a fixed `sh -c`
/// bootstrap that reintroduces exactly one controlled layer of
/// interpretation: it expands `$SHELL` and re-execs the user's login shell
/// in login mode (`-lc`) so their rc files rebuild `PATH`. The real script
/// rides in as the positional parameter `$0` (not spliced into the code
/// string), so `build_command`'s escaping is the *only* quoting applied —
/// no caller-side pre-escape, nothing to double-escape.
pub(crate) fn run_login_shell_script(host: &Host, script: &str) -> std::io::Result<Output> {
    shelbi_ssh::run(host, login_shell_argv(host, script))
}

/// Like [`run_login_shell_script`], but bound the child's total wall-clock
/// time: if the login shell (and whatever it spawns) hasn't finished within
/// `deadline`, it is killed and the call returns `ErrorKind::TimedOut`.
///
/// This is the guard the Zen local-check runner uses. A local check is
/// arbitrary user-supplied shell (`cargo test --workspace`, `npm test`, …);
/// on a loaded hub such a command can wedge for many minutes — long enough
/// that a worker looping on verification, or `shelbi zen probe` itself,
/// appears hung. Without a deadline the wedge propagates all the way up and
/// stalls the orchestrator; with one, the check fails fast and CI (which
/// runs the authoritative suite in isolation) stays the source of truth.
pub(crate) fn run_login_shell_script_with_deadline(
    host: &Host,
    script: &str,
    deadline: std::time::Duration,
) -> std::io::Result<Output> {
    shelbi_ssh::run_with_deadline(host, login_shell_argv(host, script), deadline)
}

/// The argv `run_login_shell_script` hands to `shelbi_ssh::run` for `host`.
/// Split out so tests can inspect / round-trip the wire without spawning a
/// real command.
fn login_shell_argv(host: &Host, script: &str) -> Vec<String> {
    #[cfg(test)]
    if let (Host::Local, Some(argv)) = (host, crate::test_lock::stubbed_login_shell(script)) {
        return argv;
    }
    let (shell, flag) = login_shell_prefix(host);
    match host {
        Host::Local => vec![shell, flag.to_string(), script.to_string()],
        Host::Ssh { .. } => vec![
            "sh".to_string(),
            "-c".to_string(),
            // `sh -c CODE ARG0` binds ARG0 to `$0`; CODE expands $SHELL and
            // re-execs it in login mode with the script as its `-c` arg.
            format!("exec \"{shell}\" {flag} \"$0\""),
            script.to_string(),
        ],
    }
}

/// `(shell, "-lc")` — the pair shelbi prepends to a shell script so it
/// runs through a login shell on `host`. Used by every primitive that
/// shells out to environment-sensitive tools (zen probe's local checks,
/// pr-create / ci-watch / pr-merge, the per-workflow actions).
///
/// Local: read `$SHELL` from the orchestrator's env, defaulting to
/// `/bin/sh` for the no-`$SHELL` edge case (launchd, container, etc.).
/// Reading `$SHELL` matters because zsh users want `.zprofile` /
/// `.zshenv` sourced rather than bash's startup files — picking the
/// wrong shell silently runs the wrong rc files and misses whatever
/// `PATH` mutations the user wired up there.
///
/// Remote: pass the literal string `"$SHELL"` so the user's login shell
/// — which `sshd` hands the command to — expands it to whichever shell
/// that account actually uses. Avoids us guessing which shells are
/// installed on the remote.
pub(crate) fn login_shell_prefix(host: &Host) -> (String, &'static str) {
    let shell = match host {
        Host::Local => crate::local_login_shell(),
        Host::Ssh { .. } => "$SHELL".to_string(),
    };
    (shell, "-lc")
}

/// Find the workspace assigned to `task`, then return its host + worktree.
/// Errors if the task is unassigned or the workspace/machine resolution
/// fails — those are caller bugs, not policy decisions.
pub(crate) fn locate_workspace_worktree(project: &Project, task: &Issue) -> Result<(Host, PathBuf)> {
    let workspace_name = task.assigned_to.as_deref().ok_or_else(|| {
        Error::Other(format!(
            "task `{}` has no assigned workspace — assign one before running this action",
            task.id
        ))
    })?;
    let workspace = project.workspace(workspace_name).ok_or_else(|| {
        Error::Other(format!(
            "task `{}` references unknown workspace `{workspace_name}`",
            task.id
        ))
    })?;
    let machine = project
        .machine(&workspace.machine)
        .ok_or_else(|| Error::UnknownMachine(workspace.machine.clone()))?;
    Ok((machine.host(), workspace_worktree(machine, workspace)))
}

/// Refuse a project with no Git (`git.host: none`), before anything runs git
/// in its folder: git would answer for a repository around it.
pub(crate) fn require_git(project: &Project) -> Result<()> {
    if project.no_git() {
        return Err(Error::Other(shelbi_state::git_host::no_git_message(project)));
    }
    Ok(())
}

/// Refuse to start `issue` when its workflow says it can't do without
/// something the project doesn't have (`requires: [github]`): checked at start
/// so nobody finds out at handoff, after the work is done. The message names
/// another workflow to use and how to get what's missing.
pub(crate) fn require_workflow_needs(project: &Project, workflow: &shelbi_core::Workflow, issue: &str) -> Result<()> {
    if workflow.requires.is_empty() {
        return Ok(());
    }
    let caps = shelbi_state::git_host::for_project(project);
    if workflow.requires.iter().all(|r| caps.meets(*r)) {
        return Ok(());
    }
    let instead = workflow_to_suggest(project, &workflow.name, &caps);
    let why = shelbi_state::git_host::unmet_requirement_message(
        &caps,
        &workflow.requires,
        issue,
        &workflow.name,
        instead.as_deref(),
    );
    why.map_or(Ok(()), |why| Err(Error::Other(why)))
}

/// A workflow to start the issue on instead of `current`, one this project
/// has what it needs for: the project's default, else `task`.
fn workflow_to_suggest(project: &Project, current: &str, caps: &shelbi_state::git_host::Capabilities) -> Option<String> {
    [project.default_workflow_name(), shelbi_core::TASK_WORKFLOW_NAME]
        .into_iter()
        .filter(|name| *name != current)
        .find_map(|name| {
            let workflow = shelbi_state::load_workflow(&project.name, name).ok()?;
            workflow.requires.iter().all(|r| caps.meets(*r)).then_some(workflow.name)
        })
}

/// The first local machine in the project — by convention the hub. The
/// hub's `work_dir` is a clean checkout of the project repo, so gh / git
/// commands routed through it have a remote to talk to without needing
/// a workspace's worktree to exist yet. A project with no Git has no such
/// checkout ([`require_git`]).
pub(crate) fn locate_hub_workdir(project: &Project) -> Result<(Host, PathBuf)> {
    require_git(project)?;
    let machine = project
        .machines
        .iter()
        .find(|m| matches!(m.kind, MachineKind::Local))
        .ok_or_else(|| {
            Error::Other(
                "project has no local machine to run gh on — hub-side actions require one".into(),
            )
        })?;
    Ok((machine.host(), machine.work_dir.clone()))
}

/// Look up an *open* PR for `branch` and return its number, if any. Uses
/// `gh pr list --head <branch> --state open`; a closed/merged PR for the
/// same branch is intentionally ignored — a fresh push warrants a fresh
/// PR.
///
/// Errors when the branch has *more than one* open PR (same head, two
/// different bases — GitHub allows it). Every downstream action (merge,
/// close, retarget) assumes "the PR for this branch" is well-defined;
/// silently picking the first listing would merge or close an arbitrary
/// one.
pub(crate) fn lookup_open_pr(host: &Host, wt: &str, branch: &str) -> Result<Option<u64>> {
    let out = run_in_dir(host, wt, &open_pr_list_args(branch, None))?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("gh pr list --head {branch}"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    parse_open_pr_list(&String::from_utf8_lossy(&out.stdout), branch)
}

/// Repository-bound variant used by Zen after resolving the exact `origin`
/// push target, governed like the rest of its CI reads. This prevents a `gh repo set-default` override from selecting
/// a same-named branch in a different base repository.
pub(crate) fn lookup_open_pr_in_repository(
    project: &str,
    host: &Host,
    wt: &str,
    branch: &str,
    repository: &RepositoryIdentity,
) -> Result<Option<u64>> {
    let what = format!("pr list --repo {} --head {branch}", repository.selector);
    let gh = GovernedGh { project, gh_host: &repository.host, caller: "pr-lookup", what: &what };
    let stdout = gh.run(host, wt, &open_pr_list_args(branch, Some(&repository.selector)))?;
    parse_open_pr_list(&stdout, branch)
}

fn open_pr_list_args<'a>(branch: &'a str, repository: Option<&'a str>) -> Vec<&'a str> {
    let mut args = vec!["gh", "pr", "list"];
    if let Some(repository) = repository {
        args.extend(["--repo", repository]);
    }
    args.extend([
        "--head",
        branch,
        "--state",
        "open",
        "--json",
        "number",
        "--jq",
        ".[].number",
    ]);
    args
}

/// The URL of PR `pr` in the repo at `wt`, or in `repository` when the caller
/// has resolved the exact one (a `gh repo set-default` override would otherwise
/// answer for another repository's PR of that number).
pub(crate) fn lookup_pr_url(host: &Host, wt: &str, repository: Option<&str>, pr: u64) -> Result<String> {
    let number = pr.to_string();
    let mut args = vec!["gh", "pr", "view", number.as_str()];
    if let Some(repository) = repository {
        args.extend(["--repo", repository]);
    }
    args.extend(["--json", "url", "--jq", ".url"]);
    let out = run_in_dir(host, wt, &args)?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("gh pr view {pr} --json url"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if url.is_empty() {
        return Err(Error::Other(format!("gh pr view {pr} returned no URL")));
    }
    Ok(url)
}

/// The repo's `limit` most recent PRs in any state, for the PR status cache
/// (one listing instead of a lookup per task).
pub(crate) fn list_recent_prs(
    host: &Host,
    wt: &str,
    limit: u32,
) -> Result<Vec<shelbi_state::pr_status::PrEntry>> {
    let limit = limit.to_string();
    let out = run_in_dir(
        host,
        wt,
        &[
            "gh",
            "pr",
            "list",
            "--state",
            "all",
            "--limit",
            &limit,
            "--json",
            "number,url,state,headRefName,createdAt",
        ],
    )?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("gh pr list --state all --limit {limit}"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    parse_pr_listing(&String::from_utf8_lossy(&out.stdout))
}

/// One `gh pr list --json number,url,state,headRefName,createdAt` row per PR.
/// Split out of [`list_recent_prs`] for the tests.
fn parse_pr_listing(stdout: &str) -> Result<Vec<shelbi_state::pr_status::PrEntry>> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Row {
        number: u64,
        url: String,
        state: String,
        head_ref_name: String,
        created_at: Option<chrono::DateTime<chrono::Utc>>,
    }
    let rows: Vec<Row> = serde_json::from_str(stdout.trim())
        .map_err(|e| Error::Other(format!("gh pr list returned unparseable JSON: {e}")))?;
    Ok(rows
        .into_iter()
        .map(|row| shelbi_state::pr_status::PrEntry {
            head: row.head_ref_name,
            url: Some(row.url),
            state: match row.state.as_str() {
                "OPEN" => Some(PrState::Open),
                "MERGED" => Some(PrState::Merged),
                "CLOSED" => Some(PrState::Closed),
                _ => None,
            },
            created_at: row.created_at,
            ..shelbi_state::pr_status::PrEntry::new(row.number)
        })
        .collect())
}

/// Merge an open pull request through GitHub's own PR merge —
/// `gh pr merge <pr> [--repo <sel>] --<strategy> [--subject <s>] [--match-head-commit <sha>]`
/// — in `wt` on `host`.
///
/// This is the **single** place both the per-workflow `merge` action (via
/// [`crate::actions::merge`] / `shelbi merge`) and Zen's required-PR landing
/// path shell out to GitHub to merge a PR, so the two can never drift on the
/// invocation. It deliberately omits `--delete-branch`: branch cleanup is the
/// `delete_branch` action's job, sequenced *after* `merge` in the shipped
/// workflows. Callers read the resulting merge SHA back themselves (they
/// differ on how) and map a non-zero exit to their own error type.
///
/// `subject` pins the squash commit's title explicitly (via gh's `--subject`).
/// Callers pass the PR title here so a bounce-and-rework cycle — a feature
/// commit followed by a later fix-up commit — can't let GitHub's default title
/// the squash commit after whichever commit happened to land *last*. Left
/// `None`, gh falls back to its own default (which is exactly the behavior this
/// guards against on a multi-commit branch).
pub(crate) fn gh_pr_merge(
    host: &Host,
    wt: &str,
    pr: u64,
    strategy: MergeStrategy,
    repo: Option<&str>,
    subject: Option<&str>,
    match_head_commit: Option<&str>,
) -> Result<Output> {
    let argv = gh_pr_merge_argv(pr, strategy, repo, subject, match_head_commit);
    let argv_ref: Vec<&str> = argv.iter().map(String::as_str).collect();
    run_in_dir(host, wt, &argv_ref)
}

/// Build the `gh pr merge` argv. Split out from [`gh_pr_merge`] so the exact
/// invocation both merge paths share is lockable by a unit test without
/// spawning `gh`. `--repo` (when set) precedes the strategy flag;
/// `--subject` (when set) and then `--match-head-commit` (when set) follow it,
/// matching gh's own ordering.
fn gh_pr_merge_argv(
    pr: u64,
    strategy: MergeStrategy,
    repo: Option<&str>,
    subject: Option<&str>,
    match_head_commit: Option<&str>,
) -> Vec<String> {
    let mut argv = vec![
        "gh".to_string(),
        "pr".to_string(),
        "merge".to_string(),
        pr.to_string(),
    ];
    if let Some(repo) = repo {
        argv.push("--repo".to_string());
        argv.push(repo.to_string());
    }
    argv.push(strategy.gh_flag().to_string());
    if let Some(subject) = subject {
        argv.push("--subject".to_string());
        argv.push(subject.to_string());
    }
    if let Some(sha) = match_head_commit {
        argv.push("--match-head-commit".to_string());
        argv.push(sha.to_string());
    }
    argv
}

/// The explicit squash-merge commit title Shelbi hands gh's `--subject`: the
/// PR `title` with GitHub's conventional ` (#<pr>)` suffix appended, so the
/// pinned title is byte-identical to the one GitHub's own default produces for
/// a *single-commit* PR. Pinning it means a multi-commit branch (feature +
/// later fix-up) gets the same title rather than the last commit's subject.
pub(crate) fn squash_merge_subject(title: &str, pr: u64) -> String {
    format!("{} (#{pr})", title.trim())
}

/// Fetch a PR's title via `gh pr view <pr> [--repo <sel>] --json title`, used
/// to pin the squash-merge commit title (see [`squash_merge_subject`]). `repo`
/// mirrors [`gh_pr_merge`]: `Some` on Zen's repo-pinned path, `None` for the
/// per-workflow `merge` action that runs inside the repo.
pub(crate) fn pr_title(host: &Host, wt: &str, pr: u64, repo: Option<&str>) -> Result<String> {
    let pr_str = pr.to_string();
    let mut args = vec!["gh", "pr", "view", pr_str.as_str()];
    if let Some(repo) = repo {
        args.extend(["--repo", repo]);
    }
    args.extend(["--json", "title", "--jq", ".title"]);
    let out = run_in_dir(host, wt, &args)?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("gh pr view {pr_str} --json title"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The immutable and routing-sensitive identity of an open pull request.
///
/// A branch name and commit OID are not sufficient to identify the PR Shelbi
/// just published: GitHub permits the same head branch to have PRs against
/// different bases, and a fork can expose the same branch name and commit.
/// Zen PR reuse checks every field before allowing the number into CI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PrIdentity {
    pub(crate) head_oid: String,
    pub(crate) head_ref: String,
    pub(crate) base_ref: String,
    pub(crate) base_oid: String,
    pub(crate) head_repository: RepositoryIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RepositoryIdentity {
    pub(crate) id: String,
    pub(crate) name_with_owner: String,
    /// Credential-free `[HOST/]OWNER/REPO` selector for every downstream gh
    /// command. Keeping the host is mandatory for GitHub Enterprise.
    pub(crate) selector: String,
    pub(crate) host: String,
}

/// Split a repository's `OWNER/REPO` name for a GraphQL `repository(owner:,
/// name:)` lookup, refusing anything ambiguous.
pub(crate) fn repository_owner_and_name<'a>(
    repository: &'a RepositoryIdentity,
    operation: &str,
) -> Result<(&'a str, &'a str)> {
    let (owner, name) = repository.name_with_owner.split_once('/').ok_or_else(|| {
        Error::Other(format!(
            "GitHub repository `{}` is not in OWNER/REPO form; refusing an ambiguous {operation} query",
            repository.name_with_owner
        ))
    })?;
    if owner.is_empty() || name.is_empty() || name.contains('/') {
        return Err(Error::Other(format!(
            "GitHub repository `{}` is not in OWNER/REPO form; refusing an ambiguous {operation} query",
            repository.name_with_owner
        )));
    }
    Ok((owner, name))
}

/// PR identity query. GraphQL rather than `gh pr view --json`: the base
/// commit (`baseRefOid`) is only a `pr view` JSON field in newer gh releases
/// (gh 2.46.0, Ubuntu's packaged build, rejects it with `Unknown JSON field`),
/// while the GraphQL field exists on every GitHub version gh talks to. One
/// request also keeps the head and base OIDs an atomic snapshot of one PR.
const PR_IDENTITY_QUERY: &str = r#"
query ShelbiPrIdentity($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      headRefOid
      headRefName
      baseRefName
      baseRefOid
      headRepository { id nameWithOwner }
    }
  }
}
"#;

/// Return the PR head commit, head/base branch names and base commit, and the
/// owning head repository, read from `repository` (the resolved `origin`).
pub(crate) fn lookup_pr_identity(
    host: &Host,
    wt: &str,
    repository: &RepositoryIdentity,
    pr: u64,
) -> Result<PrIdentity> {
    let (owner, name) = repository_owner_and_name(repository, "PR identity")?;
    let query = format!("query={PR_IDENTITY_QUERY}");
    let owner_field = format!("owner={owner}");
    let name_field = format!("name={name}");
    let number_field = format!("number={pr}");
    let jq = "[.data.repository.pullRequest | .headRefOid, .headRefName, .baseRefName, \
              .baseRefOid, .headRepository.id, .headRepository.nameWithOwner] | .[]";
    let out = run_in_dir(
        host,
        wt,
        &[
            "gh",
            "api",
            "graphql",
            "--hostname",
            repository.host.as_str(),
            "-f",
            query.as_str(),
            "-F",
            owner_field.as_str(),
            "-F",
            name_field.as_str(),
            "-F",
            number_field.as_str(),
            "--jq",
            jq,
        ],
    )?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!(
                "gh api graphql --hostname {} <Shelbi PR identity for {} #{pr}>",
                repository.host, repository.name_with_owner
            ),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    let values: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .map(str::to_string)
        .collect();
    let [head_oid, head_ref, base_ref, base_oid, head_repository_id, head_repository_name] =
        values.as_slice()
    else {
        return Err(Error::Other(format!(
            "GitHub PR #{pr}: expected head/base OIDs, head/base names, and head repository identity, got {} value(s)",
            values.len()
        )));
    };
    if values
        .iter()
        .any(|value| value.is_empty() || value == "null")
    {
        return Err(Error::Other(format!(
            "GitHub PR #{pr} in {}: PR identity contains an empty head, base, or repository field",
            repository.name_with_owner
        )));
    }
    Ok(PrIdentity {
        head_oid: head_oid.clone(),
        head_ref: head_ref.clone(),
        base_ref: base_ref.clone(),
        base_oid: base_oid.clone(),
        head_repository: RepositoryIdentity {
            id: head_repository_id.clone(),
            name_with_owner: head_repository_name.clone(),
            // The PR was queried through the already resolved origin
            // repository, so its host/routing identity is the same API host.
            // Equality is still decided by the immutable repository id.
            selector: repository.selector.clone(),
            host: repository.host.clone(),
        },
    })
}

/// Resolve the immutable GitHub identity of the exact `origin` push target.
/// This avoids both similarly named forks and a `gh repo set-default` override
/// that points somewhere other than the remote Shelbi just pushed.
pub(crate) fn lookup_origin_repository(host: &Host, wt: &str) -> Result<RepositoryIdentity> {
    lookup_origin_repository_with_push_target(host, wt).map(|(repository, _)| repository)
}

/// Resolve `origin` once and return both its immutable GitHub identity and the
/// exact push target that produced that identity. Callers that mutate remote
/// state can use the captured target instead of re-reading a mutable remote
/// name after the identity check.
pub(crate) fn lookup_origin_repository_with_push_target(
    host: &Host,
    wt: &str,
) -> Result<(RepositoryIdentity, String)> {
    let (remote, selector) = lookup_origin_push_target(host, wt)?;
    let out = run_in_dir(host, wt, &repository_view_args(&selector))?;
    if !out.status.success() {
        return Err(Error::Command {
            // Push URLs can contain credentials. Keep the actual argv out of
            // diagnostics while still naming the failed verification step.
            cmd: "gh repo view <origin-push-url> --json id,nameWithOwner,url".into(),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).replace(&remote, "<origin-push-url>"),
        });
    }
    Ok((parse_repository_view(&String::from_utf8_lossy(&out.stdout))?, remote))
}

/// `origin`'s push target in the checkout at `wt`, for
/// [`lookup_repository_governed`].
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct OriginPushTarget {
    /// The remote as configured, which can hold credentials.
    remote: String,
    selector: String,
}

impl OriginPushTarget {
    /// The host named in the push URL.
    pub(crate) fn gh_host(&self) -> &str {
        self.selector.split('/').next().unwrap_or("")
    }
}

pub(crate) fn origin_push_target(host: &Host, wt: &str) -> Result<OriginPushTarget> {
    let (remote, selector) = lookup_origin_push_target(host, wt)?;
    Ok(OriginPushTarget { remote, selector })
}

/// [`lookup_origin_repository`] for an `origin` already read, governed like the
/// CI reads that follow it.
pub(crate) fn lookup_repository_governed(
    project: &str,
    host: &Host,
    wt: &str,
    origin: &OriginPushTarget,
) -> Result<RepositoryIdentity> {
    let gh = GovernedGh {
        project,
        gh_host: origin.gh_host(),
        caller: "repo-view",
        what: "repo view <origin-push-url> --json id,nameWithOwner,url",
    };
    match gh.run(host, wt, &repository_view_args(&origin.selector)) {
        Ok(stdout) => parse_repository_view(&stdout),
        Err(Error::Command { cmd, status, stderr }) => Err(Error::Command {
            cmd,
            status,
            stderr: stderr.replace(&origin.remote, "<origin-push-url>"),
        }),
        Err(e) => Err(e),
    }
}

fn repository_view_args(selector: &str) -> [&str; 8] {
    [
        "gh",
        "repo",
        "view",
        selector,
        "--json",
        "id,nameWithOwner,url",
        "--jq",
        "[.id, .nameWithOwner, .url] | .[]",
    ]
}

fn parse_repository_view(stdout: &str) -> Result<RepositoryIdentity> {
    let values: Vec<String> = stdout
        .lines()
        .map(str::trim)
        .map(str::to_string)
        .collect();
    let [id, name_with_owner, repository_url] = values.as_slice() else {
        return Err(Error::Other(
            "gh repo view: expected repository id, nameWithOwner, and URL; refusing to identify a PR by branch name alone"
                .into(),
        ));
    };
    if id.is_empty()
        || id == "null"
        || name_with_owner.is_empty()
        || name_with_owner == "null"
        || repository_url.is_empty()
        || repository_url == "null"
    {
        return Err(Error::Other(
            "gh repo view: repository id, nameWithOwner, or URL is empty; refusing to identify a PR by branch name alone"
                .into(),
        ));
    }
    let canonical = credential_free_repository_selector(repository_url)?;
    let host = canonical.split('/').next().unwrap_or("").to_string();
    if host.is_empty() {
        return Err(Error::Other(
            "gh repo view: repository URL has no host; refusing ambiguous GitHub routing".into(),
        ));
    }
    Ok(RepositoryIdentity {
        id: id.clone(),
        name_with_owner: name_with_owner.clone(),
        selector: format!("{host}/{name_with_owner}"),
        host,
    })
}

/// The identity and push target a project that isn't on GitHub probes with:
/// no `gh` call, just what git says. With an `origin`, its credential-free
/// selector names the repository and its push URL is the target the probe
/// reads the published task tip from. With no remote, the repository at `wt`
/// is its own target: `git ls-remote <wt>` reads its local branches.
pub(crate) fn local_repository_identity(
    host: &Host,
    wt: &str,
    has_origin: bool,
) -> Result<(RepositoryIdentity, String)> {
    let (target, selector) = if has_origin {
        lookup_origin_push_target(host, wt)?
    } else {
        (wt.to_string(), wt.to_string())
    };
    Ok((
        RepositoryIdentity {
            id: format!("local:{selector}"),
            name_with_owner: selector.clone(),
            selector,
            host: "local".into(),
        },
        target,
    ))
}

pub(crate) fn lookup_origin_repository_selector(host: &Host, wt: &str) -> Result<String> {
    lookup_origin_push_target(host, wt).map(|(_, selector)| selector)
}

fn lookup_origin_push_target(host: &Host, wt: &str) -> Result<(String, String)> {
    #[cfg(test)]
    if let Some(origin) = test_origin::remembered(wt) {
        return Ok(origin);
    }
    let remote = run_in_dir(
        host,
        wt,
        &["git", "remote", "get-url", "--push", "--all", "origin"],
    )?;
    if !remote.status.success() {
        return Err(Error::Command {
            cmd: "git remote get-url --push --all origin".into(),
            status: remote.status.to_string(),
            stderr: String::from_utf8_lossy(&remote.stderr).into_owned(),
        });
    }
    let mut remotes: Vec<String> = String::from_utf8_lossy(&remote.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect();
    remotes.sort();
    remotes.dedup();
    let [remote] = remotes.as_slice() else {
        return Err(Error::Other(
            "origin must have exactly one distinct push target before Shelbi can verify a PR's head repository"
                .into(),
        ));
    };

    let selector = credential_free_repository_selector(remote)?;
    #[cfg(test)]
    test_origin::remember(wt, remote, &selector);
    Ok((remote.clone(), selector))
}

/// For a test that runs an hour of polling in a moment: `origin` is read from
/// the checkout once and then remembered, on this thread. Each read starts a
/// login shell, a fifth of a second on Windows, and the hour has over a hundred.
#[cfg(test)]
pub(crate) mod test_origin {
    use std::cell::RefCell;
    use std::collections::HashMap;

    type Origins = HashMap<String, (String, String)>;

    thread_local! {
        static ORIGINS: RefCell<Option<Origins>> = const { RefCell::new(None) };
    }

    /// Until dropped.
    pub(crate) struct Remembering(std::marker::PhantomData<*const ()>);

    pub(crate) fn remember_once_read() -> Remembering {
        ORIGINS.set(Some(HashMap::new()));
        Remembering(std::marker::PhantomData)
    }

    impl Drop for Remembering {
        fn drop(&mut self) {
            ORIGINS.set(None);
        }
    }

    pub(super) fn remembered(wt: &str) -> Option<(String, String)> {
        ORIGINS.with_borrow(|origins| origins.as_ref()?.get(wt).cloned())
    }

    pub(super) fn remember(wt: &str, remote: &str, selector: &str) {
        ORIGINS.with_borrow_mut(|origins| {
            if let Some(origins) = origins {
                origins.insert(wt.into(), (remote.into(), selector.into()));
            }
        });
    }
}

/// Convert a network Git URL to gh's credential-free `[HOST/]OWNER/REPO`
/// selector. Local filesystem remotes are retained for hermetic/test setups;
/// unlike URL userinfo they do not place an authentication secret in argv.
fn credential_free_repository_selector(remote: &str) -> Result<String> {
    if remote
        .chars()
        .any(|character| matches!(character, '\n' | '\r' | '\0'))
    {
        return Err(Error::Other(
            "origin push URL contains control characters; refusing GitHub repository lookup".into(),
        ));
    }

    if let Some((scheme, rest)) = remote.split_once("://") {
        if scheme.is_empty() {
            return Err(Error::Other(
                "origin push URL has an empty scheme; refusing GitHub repository lookup".into(),
            ));
        }
        let (authority, path) = rest.split_once('/').ok_or_else(|| {
            Error::Other(
                "origin push URL does not identify an owner and repository; refusing GitHub repository lookup"
                    .into(),
            )
        })?;
        let host = authority.rsplit('@').next().unwrap_or("");
        return hosted_repository_selector(host, path);
    }

    // SCP-style SSH remotes: `git@github.example:owner/repo.git`.
    if let Some((authority, path)) = remote.split_once(':') {
        if authority.contains('@') && !authority.contains('/') {
            let host = authority.rsplit('@').next().unwrap_or("");
            return hosted_repository_selector(host, path);
        }
    }

    Ok(remote.to_string())
}

fn hosted_repository_selector(host: &str, path: &str) -> Result<String> {
    let host = host.trim();
    let path = path
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if host.is_empty() || path.is_empty() || !path.contains('/') {
        return Err(Error::Other(
            "origin push URL does not identify a host, owner, and repository; refusing GitHub repository lookup"
                .into(),
        ));
    }
    Ok(format!("{host}/{path}"))
}

/// Parse `gh pr list`'s one-number-per-line `--jq .[].number` output.
/// Split out of [`lookup_open_pr`] so the zero/one/many rules are
/// unit-testable without gh.
fn parse_open_pr_list(stdout: &str, branch: &str) -> Result<Option<u64>> {
    let mut numbers = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let n = trimmed.parse::<u64>().map_err(|_| {
            Error::Other(format!(
                "gh pr list returned non-numeric value `{trimmed}` for branch `{branch}`"
            ))
        })?;
        numbers.push(n);
    }
    match numbers.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some(*one)),
        many => {
            let list = many
                .iter()
                .map(|n| format!("#{n}"))
                .collect::<Vec<_>>()
                .join(", ");
            Err(Error::Other(format!(
                "branch `{branch}` has {} open PRs ({list}) — close or retarget \
                 the extras so shelbi knows which one to operate on",
                many.len()
            )))
        }
    }
}

/// The stored base branch (`baseRefName`) of a PR. Read by [`crate::actions::merge`]
/// *before* merging so restack cascades land children on the branch
/// GitHub actually merged into — not a recomputation of what the base
/// "should" be.
pub(crate) fn lookup_pr_base(host: &Host, wt: &str, pr: u64) -> Result<String> {
    let pr_str = pr.to_string();
    let out = run_in_dir(
        host,
        wt,
        &[
            "gh",
            "pr",
            "view",
            &pr_str,
            "--json",
            "baseRefName",
            "--jq",
            ".baseRefName",
        ],
    )?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("gh pr view {pr_str} --json baseRefName"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    let base = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if base.is_empty() {
        return Err(Error::Other(format!(
            "gh pr view {pr_str}: baseRefName is empty"
        )));
    }
    Ok(base)
}

/// How many files PR `pr`'s diff changes, as GitHub reports them. An unreadable
/// count is an error, never a zero or a pass, because merging depends on it.
pub(crate) fn lookup_pr_changed_files(host: &Host, wt: &str, pr: u64) -> Result<u64> {
    let pr_str = pr.to_string();
    let out = run_in_dir(
        host,
        wt,
        &[
            "gh",
            "pr",
            "view",
            &pr_str,
            "--json",
            "changedFiles",
            "--jq",
            ".changedFiles",
        ],
    )?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("gh pr view {pr_str} --json changedFiles"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    stdout.trim().parse().map_err(|_| {
        Error::Other(format!(
            "gh pr view {pr_str}: changedFiles is `{}`, not a count",
            stdout.trim()
        ))
    })
}

/// A pull request GitHub already reports as **MERGED**, discovered by
/// [`lookup_merged_pr`]. Carries exactly what [`crate::actions::merge`] needs
/// to treat an out-of-band merge (`gh pr merge`, a human clicking merge in
/// the UI) as already satisfied without re-integrating: the PR number, the
/// merge commit SHA GitHub recorded (`None` only in the rare window before
/// GitHub materializes it), and the branch it merged into (`base`) so a
/// restack cascade lands children on the ref GitHub actually used.
///
/// `head` and `merged_at` are the provenance the GitHub-merge reconcile pass
/// (`crate::zen::github_merge_reconcile`) needs to reject a *stale* PR on a
/// **reused** branch: the exact commit the PR merged (`headRefOid`) so it can
/// check the branch's current tip is actually contained in it, and when the
/// merge happened (`mergedAt`) so a PR from a previous cycle of the same
/// branch — one that merged before the issue was reopened and re-dispatched —
/// never finalizes the new cycle. `merged_at` is `None` only in the rare
/// window before GitHub materializes it (or if it fails to parse).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MergedPr {
    pub(crate) pr: u64,
    pub(crate) sha: Option<String>,
    pub(crate) base: String,
    /// The PR's `headRefOid` — the branch tip GitHub integrated.
    pub(crate) head: String,
    /// When GitHub recorded the merge (`mergedAt`).
    pub(crate) merged_at: Option<DateTime<Utc>>,
}

/// Detect a *merged* GitHub PR for `branch`, returning the most recent one if
/// GitHub has already integrated it out-of-band. Used by
/// [`crate::actions::merge`] to make the `review -> done` transition
/// idempotent: once the PR is merged and its branch deleted, the hub-side
/// fetch path errors "branch not on origin" and strands the card even though
/// the code is fully shipped. Spotting the merged PR lets `merge` record the
/// existing merge SHA and advance instead.
///
/// Degraded to `None` when `origin` isn't a GitHub remote — the same
/// tolerance [`lookup_open_pr_tolerant`] applies — so a purely-local project
/// falls through to the hub-side merge rather than erroring here. A real gh
/// failure (auth, network) still propagates.
///
/// `--limit 1` takes the most recently merged PR for the head. A branch that
/// was merged, deleted, re-created, and merged again is a degenerate case
/// where the latest merge is the one worth recording.
pub(crate) fn lookup_merged_pr(host: &Host, wt: &str, branch: &str) -> Result<Option<MergedPr>> {
    let out = run_in_dir(
        host,
        wt,
        &[
            "gh",
            "pr",
            "list",
            "--head",
            branch,
            "--state",
            "merged",
            "--limit",
            "1",
            "--json",
            "number,mergeCommit,headRefOid,mergedAt,baseRefName",
            // `.[0] // empty` yields nothing for an empty array (jq would
            // otherwise choke on indexing `null`), so no merged PR prints a
            // blank line that [`parse_merged_pr`] reads as `None`. `baseRefName`
            // is emitted last because it is the only field that could (in
            // principle) be read as the rest of the line — the OID / timestamp
            // fields never contain spaces — so [`parse_merged_pr`]'s
            // `splitn(5, ' ')` recovers the leading four cleanly and the branch
            // name is whatever remains.
            "--jq",
            r#".[0] // empty | "\(.number) \(.mergeCommit.oid // "") \(.headRefOid) \(.mergedAt // "") \(.baseRefName)""#,
        ],
    )?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.contains(
            "none of the git remotes configured for this repository point to a known GitHub host",
        ) {
            return Ok(None);
        }
        return Err(Error::Command {
            cmd: format!("gh pr list --head {branch} --state merged"),
            status: out.status.to_string(),
            stderr: stderr.into_owned(),
        });
    }
    parse_merged_pr(&String::from_utf8_lossy(&out.stdout), branch)
}

/// Parse the single `"<number> <mergeCommitOid> <headRefOid> <mergedAt> <baseRefName>"`
/// line [`lookup_merged_pr`]'s `--jq` emits. Split out so the empty / populated
/// cases are unit-testable without gh. SHAs and an RFC3339 timestamp never
/// contain spaces, so `splitn(5, ' ')` recovers the leading four fields even
/// when the merge-commit OID or `mergedAt` slot is empty, and the branch name
/// (which also never contains a space in practice) is whatever remains.
fn parse_merged_pr(stdout: &str, branch: &str) -> Result<Option<MergedPr>> {
    let line = stdout.trim();
    if line.is_empty() {
        return Ok(None);
    }
    let mut parts = line.splitn(5, ' ');
    let number = parts.next().unwrap_or("");
    let oid = parts.next().unwrap_or("");
    let head = parts.next().unwrap_or("").trim();
    let merged_at_raw = parts.next().unwrap_or("").trim();
    let base = parts.next().unwrap_or("").trim();
    let pr = number.parse::<u64>().map_err(|_| {
        Error::Other(format!(
            "gh pr list --state merged returned non-numeric PR number `{number}` for branch `{branch}`"
        ))
    })?;
    if base.is_empty() {
        return Err(Error::Other(format!(
            "gh pr list --state merged: merged PR #{pr} for branch `{branch}` has an empty baseRefName"
        )));
    }
    let sha = (!oid.is_empty()).then(|| oid.to_string());
    // A merged PR always has a `headRefOid`; a blank slot means a malformed /
    // truncated row. Fail loud rather than silently finalizing against an
    // empty head the reconcile containment check can't trust.
    if head.is_empty() {
        return Err(Error::Other(format!(
            "gh pr list --state merged: merged PR #{pr} for branch `{branch}` has an empty headRefOid"
        )));
    }
    // `mergedAt` is best-effort: a blank slot (the pre-materialize window) or
    // an unparseable value yields `None`, and the reconcile pass treats a
    // missing merge time as "can't prove this PR is fresh" rather than erroring.
    let merged_at = (!merged_at_raw.is_empty())
        .then(|| DateTime::parse_from_rfc3339(merged_at_raw).ok())
        .flatten()
        .map(|dt| dt.with_timezone(&Utc));
    Ok(Some(MergedPr {
        pr,
        sha,
        base: base.to_string(),
        head: head.to_string(),
        merged_at,
    }))
}

/// Resolve the branch's **current** tip in the hub worktree: the local
/// `refs/heads/<branch>` if present (worktrees share the common object store
/// and refs, so a task branch an agent worktree committed to resolves here),
/// else the `origin/<branch>` remote-tracking ref. `None` when neither exists —
/// the merged-and-deleted finished state, where there is no un-integrated work
/// to protect.
///
/// Used by [`crate::zen::github_merge_reconcile`] to decide whether a merged
/// PR actually covers the work the branch currently points at, which is how a
/// reopened issue re-dispatched on the same branch (new, un-merged tip) is told
/// apart from the finished case the reconcile is meant to close.
pub(crate) fn resolve_branch_tip(host: &Host, wt: &str, branch: &str) -> Result<Option<String>> {
    for refspec in [
        format!("refs/heads/{branch}"),
        format!("refs/remotes/origin/{branch}"),
    ] {
        let out = run_in_dir(
            host,
            wt,
            &["git", "rev-parse", "--verify", "--quiet", &refspec],
        )?;
        if out.status.success() {
            let oid = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !oid.is_empty() {
                return Ok(Some(oid));
            }
        }
    }
    Ok(None)
}

/// Is `tip` contained in the merged PR head `pr_head` — i.e. does the PR
/// already integrate the branch's current tip? True when they are the same
/// commit (the common case: the merged PR head IS the current branch tip) or
/// when `tip` is an ancestor of `pr_head`. A non-zero `merge-base
/// --is-ancestor` (tip is a *descendant* — new work beyond the merged PR — or
/// `pr_head` isn't resolvable locally) yields `false`: the conservative answer
/// that leaves the task in review rather than finalizing against a stale PR.
pub(crate) fn pr_head_contains_tip(
    host: &Host,
    wt: &str,
    tip: &str,
    pr_head: &str,
) -> Result<bool> {
    if tip == pr_head {
        return Ok(true);
    }
    let out = run_in_dir(
        host,
        wt,
        &["git", "merge-base", "--is-ancestor", tip, pr_head],
    )?;
    Ok(out.status.success())
}

/// Backoff schedule for [`wait_for_merge_commit_sha`] — ~15s total, enough
/// to cover GitHub's usual post-merge bookkeeping lag without stalling a
/// merge-queue acknowledgement for long.
const MERGE_SHA_BACKOFF_SECS: [u64; 4] = [1, 2, 4, 8];

#[derive(Debug, Clone, PartialEq, Eq)]
enum MergeCommitPoll {
    Complete(Option<String>),
    Retry,
}

/// Interpret one `gh pr view` result from the post-merge poll.
fn classify_merge_commit_poll(
    pr: u64,
    state: &str,
    oid: &str,
    retries_exhausted: bool,
) -> Result<MergeCommitPoll> {
    if !oid.is_empty() {
        return Ok(MergeCommitPoll::Complete(Some(oid.to_string())));
    }
    if !retries_exhausted {
        return Ok(MergeCommitPoll::Retry);
    }
    match state {
        "MERGED" => Ok(MergeCommitPoll::Complete(None)),
        _ => Err(Error::Other(format!(
            "gh pr view {pr}: merge reported success but the PR is `{state}` and \
             mergeCommit.oid is still empty after retries; check the PR on GitHub"
        ))),
    }
}

/// Read the merge commit SHA of a merged PR, polling with backoff.
///
/// GitHub finalizes merges asynchronously (merge queues, busy repos), so
/// `mergeCommit` can be null for a window after `gh pr merge` exits 0.
/// Returns:
///
/// - `Ok(Some(sha))` once the SHA materializes;
/// - `Ok(None)` when the PR reports `MERGED` without a recorded SHA;
/// - `Err` when gh fails or the PR reaches another terminal state.
pub(crate) fn wait_for_merge_commit_sha(host: &Host, wt: &str, pr: u64) -> Result<Option<String>> {
    wait_for_merge_commit_sha_impl(host, wt, pr)
}

fn wait_for_merge_commit_sha_impl(
    host: &Host,
    wt: &str,
    pr: u64,
) -> Result<Option<String>> {
    let pr_str = pr.to_string();
    let mut attempt = 0;
    loop {
        let mut args = vec!["gh", "pr", "view", pr_str.as_str()];
        args.extend([
            "--json",
            "state,mergeCommit",
            "--jq",
            r#".state + " " + (.mergeCommit.oid // "")"#,
        ]);
        let out = run_in_dir(host, wt, &args)?;
        if !out.status.success() {
            return Err(Error::Command {
                cmd: format!(
                    "gh pr view {pr_str} --json state,mergeCommit"
                ),
                status: out.status.to_string(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            });
        }
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let mut parts = stdout.split_whitespace();
        let state = parts.next().unwrap_or("").to_string();
        let oid = parts.next().unwrap_or("").to_string();
        match classify_merge_commit_poll(
            pr,
            &state,
            &oid,
            attempt >= MERGE_SHA_BACKOFF_SECS.len(),
        )? {
            MergeCommitPoll::Complete(sha) => return Ok(sha),
            MergeCommitPoll::Retry => {}
        }
        std::thread::sleep(std::time::Duration::from_secs(
            MERGE_SHA_BACKOFF_SECS[attempt],
        ));
        attempt += 1;
    }
}

/// `git log -1 --format=%s <revision>` in `wt`.
pub(crate) fn commit_subject(host: &Host, wt: &str, revision: &str) -> Result<String> {
    let out = run_in_dir(
        host,
        wt,
        &["git", "log", "-1", "--format=%s", revision, "--"],
    )?;
    if !out.status.success() {
        return Err(Error::Command {
            cmd: format!("git -C {wt} log -1 --format=%s {revision} --"),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Relative path, inside the task's worktree, where the developer worker
/// writes the PR description it authored for the human reviewer (following
/// the project's `pr-template.md`). Shelbi's namespace in the worktree — the
/// same `.shelbi/` tree the runner hooks live under, and covered by the same
/// git exclude, so it never dirties `git status` or gets committed.
pub(crate) const PR_BODY_WORKTREE_PATH: &str = ".shelbi/pr-body.md";

/// Relative path, inside the worktree, of the stamp naming the task the
/// worktree's [`PR_BODY_WORKTREE_PATH`] belongs to. Only dispatch writes it
/// ([`claim_worktree_pr_body`]), so a worker never has to know it exists and a
/// project's forked agent instructions keep working unchanged.
pub(crate) const PR_BODY_TASK_WORKTREE_PATH: &str = ".shelbi/pr-body-task";

/// Lay out the PR body for `task_id`. When the worker authored a description
/// at `.shelbi/pr-body.md` in the worktree, and the worktree is stamped for
/// this task, *that* is the body (with the footer appended); otherwise fall
/// back to the task body (or an empty body when the task has none). Either way
/// the auto-opened footer points the reviewer back at the task file on disk.
///
/// `host`/`worktree` locate the worktree (which may be remote), so the read
/// goes to the machine that has it. A missing, empty, unreadable, or
/// differently-stamped file quietly falls back to the task-body path: the
/// author step is best-effort and must never break the handoff. So does one
/// Shelbi won't take (`crate::worktree_file`), and the worker is told. A body
/// too long for a pull request is shortened, with a note.
pub(crate) fn compose_pr_body(
    host: &Host,
    worktree: &str,
    task_id: &str,
    task_body: &str,
    task_path: &str,
) -> String {
    let authored = read_worktree_pr_body(host, worktree, task_id);
    let lead = match authored.as_deref().map(str::trim) {
        Some(body) if !body.is_empty() => format!("{body}\n\n"),
        _ => {
            let trimmed = task_body.trim();
            if trimmed.is_empty() {
                String::new()
            } else {
                format!("{trimmed}\n\n")
            }
        }
    };
    shelbi_core::tracker_text::fit(
        &lead,
        &format!("---\n\nAuto-opened by Shelbi — review at: {task_path}\n"),
        "_Shortened: this description was too long for a pull request._",
    )
}

/// Read the worker-authored `.shelbi/pr-body.md` for `task_id`, returning
/// `None` when the file is absent, the read fails, the file isn't one Shelbi
/// takes (the worker is told), or the worktree isn't stamped for this task. A
/// missing stamp counts as a mismatch: nothing can vouch for whose body the
/// file is, and a default body is the safe outcome.
fn read_worktree_pr_body(host: &Host, worktree: &str, task_id: &str) -> Option<String> {
    use crate::worktree_file::{read_for_task, tell_worker_once, WorktreeFile, PR_BODY};
    let worktree = Path::new(worktree);
    match read_for_task(host, worktree, &PR_BODY, task_id) {
        WorktreeFile::Found(body) => Some(body),
        WorktreeFile::Refused(why) => {
            let and_so = format!(
                "The pull request is described by the issue's text instead. To use yours, fix the file, then \
                 run `gh pr edit <number> --body-file {PR_BODY_WORKTREE_PATH}`."
            );
            tell_worker_once(host, worktree, &PR_BODY, task_id, &why, &and_so);
            None
        }
        WorktreeFile::Missing | WorktreeFile::Unreadable(_) => None,
    }
}

/// The task id in the worktree's [`PR_BODY_TASK_WORKTREE_PATH`] stamp, or
/// `None` when it's absent, blank, or unreadable. The stamp also vouches for
/// the worktree's `.shelbi/result.md` ([`shelbi_core::RESULT_WORKTREE_PATH`]).
pub(crate) fn read_pr_body_task(host: &Host, worktree: &Path) -> Option<String> {
    use crate::worktree_file::{read, WorktreeFile, TASK_STAMP};
    let WorktreeFile::Found(stamp) = read(host, worktree, &TASK_STAMP) else {
        return None;
    };
    let id = stamp.trim();
    (!id.is_empty()).then(|| id.to_string())
}

/// Claim the worktree's PR body slot for the task being dispatched onto it.
///
/// A worktree stamped for another task (or not stamped at all) has its
/// `.shelbi/pr-body.md` and `.shelbi/result.md` removed, then the stamp is
/// moved to `task_id`, so only this task's worker can supply a body or a
/// result. A worktree already stamped for
/// `task_id` is left alone: a supervised redispatch, a bounce back to the
/// developer, or a gate landing on the same slot is the same task, and its PR
/// may not be open yet, so the body written for it has to survive.
///
/// The stamp moves only after the removal succeeds. If either step fails the
/// old stamp stays, so [`compose_pr_body`] keeps refusing the file rather than
/// trusting one this claim couldn't clear.
pub(crate) fn claim_worktree_pr_body(host: &Host, worktree: &Path, task_id: &str) -> Result<()> {
    if read_pr_body_task(host, worktree).as_deref() == Some(task_id) {
        return Ok(());
    }
    let wt = worktree.to_string_lossy().into_owned();
    let result = shelbi_core::RESULT_WORKTREE_PATH;
    let cleared = run_in_dir(host, &wt, &["rm", "-f", PR_BODY_WORKTREE_PATH, result])?;
    if !cleared.status.success() {
        return Err(Error::Command {
            cmd: format!("rm -f {PR_BODY_WORKTREE_PATH} {result}"),
            status: cleared.status.to_string(),
            stderr: String::from_utf8_lossy(&cleared.stderr).into_owned(),
        });
    }
    let script = format!(
        "mkdir -p .shelbi && printf '%s\\n' {id} > {path}.tmp && mv {path}.tmp {path}",
        id = shelbi_agent::shell_escape(task_id),
        path = PR_BODY_TASK_WORKTREE_PATH,
    );
    let stamped = run_in_dir(host, &wt, &["sh", "-c", &script])?;
    if !stamped.status.success() {
        return Err(Error::Command {
            cmd: format!("write {PR_BODY_TASK_WORKTREE_PATH}"),
            status: stamped.status.to_string(),
            stderr: String::from_utf8_lossy(&stamped.stderr).into_owned(),
        });
    }
    Ok(())
}

/// `gh pr create` prints the new PR's URL like
/// `https://github.com/owner/repo/pull/42`. Pull the trailing `42`.
pub(crate) fn parse_pr_number_from_url(s: &str) -> Option<u64> {
    let last = s
        .rsplit_terminator(|c: char| c == '/' || c.is_whitespace())
        .next()?;
    last.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A worktree path with no `.shelbi/pr-body.md`, so `compose_pr_body`
    /// exercises the task-body fallback. A missing directory makes the
    /// worktree `cat` fail fast, which is exactly the "no authored body" case.
    fn no_authored_body_worktree() -> String {
        std::env::temp_dir()
            .join(format!("shelbi-no-prbody-{}", std::process::id()))
            .to_string_lossy()
            .into_owned()
    }

    /// Create a fresh temp worktree containing `.shelbi/pr-body.md` with
    /// `contents`, stamped for `owner` (unstamped when `None`). Returns the
    /// worktree dir.
    fn worktree_with_pr_body(contents: &str, owner: Option<&str>) -> PathBuf {
        let dir = empty_worktree();
        std::fs::write(dir.join(PR_BODY_WORKTREE_PATH), contents).unwrap();
        if let Some(owner) = owner {
            std::fs::write(dir.join(PR_BODY_TASK_WORKTREE_PATH), format!("{owner}\n")).unwrap();
        }
        dir
    }

    /// A fresh temp worktree with an empty `.shelbi/`.
    fn empty_worktree() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "shelbi-prbody-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        ));
        std::fs::create_dir_all(dir.join(".shelbi")).unwrap();
        dir
    }

    #[test]
    fn pr_body_includes_summary_and_footer() {
        let wt = no_authored_body_worktree();
        let body = compose_pr_body(
            &Host::Local,
            &wt,
            "add-foo",
            "Add foo to bar.",
            "/tmp/p/tasks/add-foo.md",
        );
        assert!(body.starts_with("Add foo to bar.\n\n---\n"));
        assert!(body.contains("Auto-opened by Shelbi"));
        assert!(body.contains("/tmp/p/tasks/add-foo.md"));
    }

    #[test]
    fn pr_body_handles_empty_task_body() {
        let wt = no_authored_body_worktree();
        let body = compose_pr_body(&Host::Local, &wt, "t", "", "/tmp/t.md");
        assert!(body.starts_with("---\n"));
        assert!(body.contains("Auto-opened by Shelbi"));
    }

    #[test]
    fn pr_body_prefers_worker_authored_file_over_task_body() {
        let authored = "## Summary\n\nFixes the widget.\n\n## QA checklist\n- [ ] click it";
        let wt = worktree_with_pr_body(authored, Some("widget"));
        let body = compose_pr_body(
            &Host::Local,
            &wt.to_string_lossy(),
            "widget",
            "RAW TASK REQUIREMENTS — should not appear",
            "/tmp/p/tasks/widget.md",
        );
        assert!(body.starts_with("## Summary\n\nFixes the widget."));
        assert!(body.contains("## QA checklist"));
        assert!(!body.contains("RAW TASK REQUIREMENTS"));
        // Footer preserved.
        assert!(body.contains("Auto-opened by Shelbi — review at: /tmp/p/tasks/widget.md"));
        std::fs::remove_dir_all(&wt).ok();
    }

    #[test]
    fn pr_body_falls_back_when_authored_file_is_empty() {
        // A blank/whitespace-only authored file is treated as "no body" so a
        // worker that touched the file but wrote nothing still gets a real PR.
        let wt = worktree_with_pr_body("   \n\n", Some("t"));
        let body = compose_pr_body(
            &Host::Local,
            &wt.to_string_lossy(),
            "t",
            "Issue body fallback.",
            "/tmp/t.md",
        );
        assert!(body.starts_with("Issue body fallback.\n\n---\n"));
        assert!(body.contains("Auto-opened by Shelbi"));
        std::fs::remove_dir_all(&wt).ok();
    }

    #[test]
    fn pr_body_ignores_a_file_stamped_for_another_task() {
        // The worktree moved on: the body on disk belongs to `old-task`.
        let wt = worktree_with_pr_body("STALE BODY", Some("old-task"));
        let body = compose_pr_body(
            &Host::Local,
            &wt.to_string_lossy(),
            "new-task",
            "New task's own body.",
            "/tmp/t.md",
        );
        assert!(body.starts_with("New task's own body.\n\n---\n"));
        assert!(!body.contains("STALE BODY"));
        std::fs::remove_dir_all(&wt).ok();
    }

    #[test]
    fn pr_body_ignores_an_unstamped_file() {
        // Nothing vouches for an unstamped file, e.g. one left by a release
        // from before the stamp existed.
        let wt = worktree_with_pr_body("STALE BODY", None);
        let body = compose_pr_body(
            &Host::Local,
            &wt.to_string_lossy(),
            "new-task",
            "New task's own body.",
            "/tmp/t.md",
        );
        assert!(!body.contains("STALE BODY"));
        std::fs::remove_dir_all(&wt).ok();
    }

    #[test]
    fn pr_body_falls_back_when_the_stamped_worktree_has_no_file() {
        let wt = empty_worktree();
        std::fs::write(wt.join(PR_BODY_TASK_WORKTREE_PATH), "t\n").unwrap();
        let body = compose_pr_body(
            &Host::Local,
            &wt.to_string_lossy(),
            "t",
            "Issue body fallback.",
            "/tmp/t.md",
        );
        assert!(body.starts_with("Issue body fallback.\n\n---\n"));
        std::fs::remove_dir_all(&wt).ok();
    }

    #[cfg(unix)]
    #[test]
    fn pr_body_takes_only_an_ordinary_file_and_tells_the_worker_once() {
        let _home = crate::test_lock::isolated_home();
        let elsewhere = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(elsewhere.path(), "SOMETHING ELSE").unwrap();
        let wt = worktree_with_pr_body("", Some("t"));
        let file = wt.join(PR_BODY_WORKTREE_PATH);
        std::fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), &file).unwrap();
        let compose = || compose_pr_body(&Host::Local, &wt.to_string_lossy(), "t", "The issue.", "/tmp/t.md");

        for _ in 0..2 {
            let body = compose();
            assert!(body.starts_with("The issue.\n\n---\n"), "{body}");
        }
        let messages = std::fs::read_to_string(wt.join(".shelbi/messages/t.log")).unwrap();
        assert_eq!(messages.matches("`.shelbi/pr-body.md` is a link").count(), 1, "{messages}");
        assert!(messages.contains("gh pr edit"), "{messages}");

        std::fs::remove_file(&file).unwrap();
        std::fs::write(&file, "My own words.").unwrap();
        assert!(compose().starts_with("My own words.\n\n---\n"));
        std::fs::remove_dir_all(&wt).ok();
    }

    #[test]
    fn a_pr_body_too_long_for_github_is_shortened() {
        let wt = worktree_with_pr_body(&"A long line of prose.\n".repeat(5_000), Some("t"));
        let body = compose_pr_body(&Host::Local, &wt.to_string_lossy(), "t", "The issue.", "/tmp/t.md");
        assert!(body.starts_with("A long line of prose.\n"));
        assert!(body.chars().count() < 65_536, "{}", body.chars().count());
        assert!(body.contains("Shortened"));
        assert!(body.ends_with("Auto-opened by Shelbi — review at: /tmp/t.md\n"));
        std::fs::remove_dir_all(&wt).ok();
    }

    #[test]
    fn claim_clears_another_tasks_body_and_stamps_the_new_task() {
        let wt = worktree_with_pr_body("STALE BODY", Some("old-task"));
        claim_worktree_pr_body(&Host::Local, &wt, "new-task").unwrap();
        assert!(!wt.join(PR_BODY_WORKTREE_PATH).exists());
        assert_eq!(
            std::fs::read_to_string(wt.join(PR_BODY_TASK_WORKTREE_PATH)).unwrap(),
            "new-task\n"
        );
        std::fs::remove_dir_all(&wt).ok();
    }

    #[test]
    fn claim_clears_an_unstamped_body() {
        let wt = worktree_with_pr_body("STALE BODY", None);
        claim_worktree_pr_body(&Host::Local, &wt, "new-task").unwrap();
        assert!(!wt.join(PR_BODY_WORKTREE_PATH).exists());
        std::fs::remove_dir_all(&wt).ok();
    }

    #[test]
    fn claim_keeps_the_body_when_the_same_task_comes_back() {
        // A bounce or a gate on the same slot: the PR may not be open yet, so
        // the body this task's worker wrote must survive the re-dispatch.
        let wt = worktree_with_pr_body("MY BODY", Some("task"));
        claim_worktree_pr_body(&Host::Local, &wt, "task").unwrap();
        assert_eq!(
            std::fs::read_to_string(wt.join(PR_BODY_WORKTREE_PATH)).unwrap(),
            "MY BODY"
        );
        std::fs::remove_dir_all(&wt).ok();
    }

    #[test]
    fn claim_creates_the_scratch_dir_in_a_fresh_worktree() {
        let wt = empty_worktree();
        std::fs::remove_dir_all(wt.join(".shelbi")).unwrap();
        claim_worktree_pr_body(&Host::Local, &wt, "task").unwrap();
        assert_eq!(
            std::fs::read_to_string(wt.join(PR_BODY_TASK_WORKTREE_PATH)).unwrap(),
            "task\n"
        );
        std::fs::remove_dir_all(&wt).ok();
    }

    #[test]
    fn claim_failure_leaves_the_old_stamp_so_the_stale_body_stays_refused() {
        // `rm -f` can't remove a directory, standing in for any clear failure.
        let wt = empty_worktree();
        std::fs::create_dir_all(wt.join(PR_BODY_WORKTREE_PATH)).unwrap();
        std::fs::write(wt.join(PR_BODY_TASK_WORKTREE_PATH), "old-task\n").unwrap();
        assert!(claim_worktree_pr_body(&Host::Local, &wt, "new-task").is_err());
        assert_eq!(
            std::fs::read_to_string(wt.join(PR_BODY_TASK_WORKTREE_PATH)).unwrap(),
            "old-task\n"
        );
        std::fs::remove_dir_all(&wt).ok();
    }

    #[test]
    fn gh_pr_merge_argv_plain_matches_the_action_shape() {
        // The per-workflow `merge` action / `shelbi merge`: no repo pin, no
        // head match — just `gh pr merge <pr> --<strategy>`.
        assert_eq!(
            gh_pr_merge_argv(42, MergeStrategy::Squash, None, None, None),
            vec!["gh", "pr", "merge", "42", "--squash"]
        );
        assert_eq!(
            gh_pr_merge_argv(7, MergeStrategy::Merge, None, None, None),
            vec!["gh", "pr", "merge", "7", "--merge"]
        );
    }

    #[test]
    fn gh_pr_merge_argv_pins_squash_subject_after_strategy() {
        // The per-workflow `merge` action pins the squash title so a
        // feature-plus-fixup branch isn't retitled after the last commit.
        // `--subject` lands right after the strategy flag.
        assert_eq!(
            gh_pr_merge_argv(
                42,
                MergeStrategy::Squash,
                None,
                Some("feat: do the thing (#42)"),
                None,
            ),
            vec![
                "gh",
                "pr",
                "merge",
                "42",
                "--squash",
                "--subject",
                "feat: do the thing (#42)",
            ]
        );
    }

    #[test]
    fn gh_pr_merge_argv_zen_shape_pins_repo_subject_and_head() {
        // Zen's required-PR path: `--repo` precedes the strategy flag;
        // `--subject` then `--match-head-commit` follow it — the exact
        // ordering gh expects.
        assert_eq!(
            gh_pr_merge_argv(
                42,
                MergeStrategy::Squash,
                Some("jlong/shelbi"),
                Some("feat: do the thing (#42)"),
                Some("abc123"),
            ),
            vec![
                "gh",
                "pr",
                "merge",
                "42",
                "--repo",
                "jlong/shelbi",
                "--squash",
                "--subject",
                "feat: do the thing (#42)",
                "--match-head-commit",
                "abc123",
            ]
        );
    }

    #[test]
    fn squash_merge_subject_appends_pr_suffix() {
        // Byte-identical to GitHub's own default single-commit title, so
        // pinning it never changes a single-commit branch's merge title.
        assert_eq!(
            squash_merge_subject("feat: do the thing", 42),
            "feat: do the thing (#42)"
        );
        // Trailing whitespace in the PR title is trimmed before the suffix.
        assert_eq!(
            squash_merge_subject("feat: do the thing  ", 7),
            "feat: do the thing (#7)"
        );
    }

    #[test]
    fn parses_pr_number_from_url() {
        assert_eq!(
            parse_pr_number_from_url("https://github.com/jlong/shelbi/pull/42"),
            Some(42)
        );
        assert_eq!(
            parse_pr_number_from_url("https://github.com/jlong/shelbi/pull/42\n"),
            Some(42)
        );
    }

    #[test]
    fn parse_pr_number_rejects_garbage() {
        assert_eq!(parse_pr_number_from_url(""), None);
        assert_eq!(parse_pr_number_from_url("not a url"), None);
    }

    #[test]
    fn pr_listing_parses_each_state_and_tolerates_an_unknown_one() {
        let rows = parse_pr_listing(
            r#"[
              {"number":2,"url":"https://h/o/r/pull/2","state":"OPEN","headRefName":"a","createdAt":"2026-11-05T05:00:00Z"},
              {"number":1,"url":"https://h/o/r/pull/1","state":"MERGED","headRefName":"b","createdAt":"2026-11-04T05:00:00Z"},
              {"number":3,"url":"https://h/o/r/pull/3","state":"CLOSED","headRefName":"c","createdAt":null},
              {"number":4,"url":"https://h/o/r/pull/4","state":"DRAFTY","headRefName":"d","createdAt":null}
            ]"#,
        )
        .unwrap();
        let states: Vec<_> = rows.iter().map(|r| r.state).collect();
        assert_eq!(
            states,
            [Some(PrState::Open), Some(PrState::Merged), Some(PrState::Closed), None]
        );
        assert_eq!(rows[0].head, "a");
        assert_eq!(rows[0].url.as_deref(), Some("https://h/o/r/pull/2"));
        assert!(rows[0].created_at.is_some());
        assert!(rows[2].created_at.is_none());
        assert!(parse_pr_listing("not json").is_err());
    }

    #[test]
    fn open_pr_list_zero_and_one_are_clean() {
        assert_eq!(parse_open_pr_list("", "b").unwrap(), None);
        assert_eq!(parse_open_pr_list("\n", "b").unwrap(), None);
        assert_eq!(parse_open_pr_list("42\n", "b").unwrap(), Some(42));
    }

    #[test]
    fn merged_pr_none_for_empty_output() {
        // `.[0] // empty` prints nothing when no merged PR exists.
        assert_eq!(parse_merged_pr("", "b").unwrap(), None);
        assert_eq!(parse_merged_pr("\n", "b").unwrap(), None);
    }

    #[test]
    fn merged_pr_parses_number_sha_head_merged_at_and_base() {
        assert_eq!(
            parse_merged_pr(
                "564 feedfacecafebeef deadbeefcafe 2026-10-05T12:00:00Z main\n",
                "b"
            )
            .unwrap(),
            Some(MergedPr {
                pr: 564,
                sha: Some("feedfacecafebeef".into()),
                base: "main".into(),
                head: "deadbeefcafe".into(),
                merged_at: Some(
                    DateTime::parse_from_rfc3339("2026-10-05T12:00:00Z")
                        .unwrap()
                        .with_timezone(&Utc)
                ),
            })
        );
    }

    #[test]
    fn merged_pr_tolerates_empty_merge_commit_oid_and_merged_at() {
        // GitHub can report MERGED before recording the merge commit; the OID
        // slot is blank (`"564  <head> <mergedAt> main"`) and we surface
        // `sha: None` rather than mis-parsing the head as the SHA. A blank
        // `mergedAt` slot likewise surfaces `merged_at: None`.
        assert_eq!(
            parse_merged_pr("564  deadbeefcafe  main", "b").unwrap(),
            Some(MergedPr {
                pr: 564,
                sha: None,
                base: "main".into(),
                head: "deadbeefcafe".into(),
                merged_at: None,
            })
        );
    }

    #[test]
    fn merged_pr_errors_on_empty_head() {
        // A merged PR always has a headRefOid; a blank slot is a malformed row
        // and must fail loud rather than finalize against an unknown head.
        assert!(parse_merged_pr("564 feedface  2026-10-05T12:00:00Z main", "b").is_err());
    }

    #[test]
    fn merged_pr_rejects_empty_base() {
        assert!(parse_merged_pr("564 deadbeef ", "b").is_err());
        assert!(parse_merged_pr("564", "b").is_err());
    }

    #[test]
    fn merged_pr_rejects_non_numeric_number() {
        assert!(parse_merged_pr("not-a-number deadbeef main", "b").is_err());
    }

    #[test]
    fn open_pr_list_with_multiple_prs_errors_naming_them_all() {
        // GitHub allows two open PRs with the same head and different
        // bases. Downstream actions must not silently operate on `.[0]`;
        // the error names every candidate so the operator can pick.
        let err = parse_open_pr_list("42\n77\n", "shelbi/x").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("2 open PRs"), "{msg}");
        assert!(msg.contains("#42"), "{msg}");
        assert!(msg.contains("#77"), "{msg}");
        assert!(msg.contains("shelbi/x"), "{msg}");
    }

    #[test]
    fn open_pr_list_rejects_non_numeric_rows() {
        let err = parse_open_pr_list("nope\n", "b").unwrap_err();
        assert!(err.to_string().contains("non-numeric"), "{err}");
    }

    #[test]
    fn repository_selector_strips_network_credentials() {
        assert_eq!(
            credential_free_repository_selector(
                "https://oauth2:secret-token@github.example/owner/repo.git"
            )
            .unwrap(),
            "github.example/owner/repo"
        );
        assert_eq!(
            credential_free_repository_selector("git@github.com:owner/repo.git").unwrap(),
            "github.com/owner/repo"
        );
    }

    #[test]
    fn repository_selector_retains_credential_free_local_remote() {
        assert_eq!(
            credential_free_repository_selector("/tmp/repositories/repo.git").unwrap(),
            "/tmp/repositories/repo.git"
        );
    }

    #[test]
    fn generic_workflow_merge_does_not_treat_open_pr_as_landed() {
        let error = classify_merge_commit_poll(379, "OPEN", "", true).unwrap_err();
        assert!(error.to_string().contains("PR is `OPEN`"));
    }

    #[test]
    fn post_merge_poll_preserves_existing_terminal_behavior() {
        assert_eq!(
            classify_merge_commit_poll(379, "MERGED", "abc123", false).unwrap(),
            MergeCommitPoll::Complete(Some("abc123".into()))
        );
        assert_eq!(
            classify_merge_commit_poll(379, "MERGED", "", true).unwrap(),
            MergeCommitPoll::Complete(None)
        );

        let error = classify_merge_commit_poll(379, "CLOSED", "", true).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("PR is `CLOSED`"), "{message}");
        assert!(message.contains("mergeCommit.oid"), "{message}");
    }

    // $SHELL is ignored on Windows (see local_login_shell).
    #[cfg(unix)]
    #[test]
    fn login_shell_prefix_local_uses_shell_env() {
        let _guard = crate::test_lock::acquire();
        let prev = std::env::var_os("SHELL");
        std::env::set_var("SHELL", "/bin/sh");
        let (shell, flag) = login_shell_prefix(&Host::Local);
        match prev {
            Some(v) => std::env::set_var("SHELL", v),
            None => std::env::remove_var("SHELL"),
        }
        assert_eq!(shell, "/bin/sh");
        assert_eq!(flag, "-lc");
    }

    #[cfg(windows)]
    #[test]
    fn login_shell_prefix_local_is_the_posix_shell_on_windows() {
        let (shell, flag) = login_shell_prefix(&Host::Local);
        assert_eq!(shell, shelbi_core::platform::posix_shell().to_string_lossy());
        assert_eq!(flag, "-lc");
    }

    #[cfg(unix)]
    #[test]
    fn login_shell_prefix_local_defaults_when_shell_unset() {
        let _guard = crate::test_lock::acquire();
        let prev = std::env::var_os("SHELL");
        std::env::remove_var("SHELL");
        let (shell, _) = login_shell_prefix(&Host::Local);
        match prev {
            Some(v) => std::env::set_var("SHELL", v),
            None => std::env::remove_var("SHELL"),
        }
        assert_eq!(shell, "/bin/sh");
    }

    #[test]
    fn run_in_dir_with_deadline_kills_a_wedged_child() {
        // A hung `git push` (its `ssh git@github.com` child parked on a dead
        // connection) is the freeze this bounds. `sleep 30` stands in for that
        // never-returning child: the deadline must kill the whole process group
        // — login shell + `sleep` grandchild — and surface `TimedOut` promptly,
        // not block for the full sleep. `run_in_dir_with_deadline` logs the
        // kill at `warn` before returning (see its body).
        let _guard = crate::test_lock::acquire();
        let tmp = tempfile::tempdir().unwrap();
        let deadline = std::time::Duration::from_millis(300);

        let start = std::time::Instant::now();
        let result = run_in_dir_with_deadline(
            &Host::Local,
            tmp.path().to_str().unwrap(),
            &["sleep", "30"],
            deadline,
        );
        let elapsed = start.elapsed();

        match result {
            Err(Error::Io(io)) => assert_eq!(
                io.kind(),
                std::io::ErrorKind::TimedOut,
                "expected a TimedOut error, got: {io}"
            ),
            other => panic!("expected Err(Io(TimedOut)), got {other:?}"),
        }
        assert!(
            elapsed < std::time::Duration::from_secs(10),
            "the deadline must fire promptly (child killed), took {elapsed:?}"
        );
    }

    #[test]
    fn run_in_dir_runs_in_login_shell_that_sources_rc() {
        let _guard = crate::test_lock::acquire();
        // `pr_create` / `ci_watch` / `pr_merge` all funnel through
        // `run_in_dir` — they have to launch under a login shell so the
        // user's `PATH` (gh/git installed via homebrew, asdf, mise, nvm,
        // etc.) is rebuilt from their rc files before the command runs.
        //
        // Override `$HOME` to a tempdir, drop a `.profile` that exports
        // a marker, and assert the marker came through — proving the
        // outer login shell sourced rc files before executing the
        // wrapped argv. (Bash, dash, and bash-as-sh in login mode all
        // source `~/.profile`; zsh sources `~/.zprofile` / `~/.zshenv`
        // — pinning `$SHELL` to `/bin/sh` keeps this hermetic.)
        let tmp = tempfile::tempdir().unwrap();
        let profile = tmp.path().join(".profile");
        std::fs::write(&profile, "export SHELBI_LOGIN_MARK=ran-in-login\n").unwrap();

        let prev_shell = std::env::var_os("SHELL");
        let prev_home = std::env::var_os("HOME");
        std::env::set_var("SHELL", "/bin/sh");
        std::env::set_var("HOME", tmp.path());

        let out = run_in_dir(
            &Host::Local,
            tmp.path().to_str().unwrap(),
            &["sh", "-c", "echo $SHELBI_LOGIN_MARK"],
        );

        match prev_shell {
            Some(v) => std::env::set_var("SHELL", v),
            None => std::env::remove_var("SHELL"),
        }
        match prev_home {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }

        let out = out.expect("run_in_dir failed");
        assert!(out.status.success(), "exited {:?}", out.status);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("ran-in-login"),
            "expected outer login shell to source ~/.profile, got: {stdout}"
        );
    }

    /// The `run_login_shell_script` SSH argv, replayed through the local
    /// `ssh` argv builder and then a local `sh -c` standing in for the
    /// remote login shell. Returns the words after `--` joined the way ssh
    /// would send them to the remote.
    #[cfg(unix)]
    fn ssh_login_shell_wire(host: &Host, script: &str) -> String {
        let cmd = shelbi_ssh::build_command(host, login_shell_argv(host, script));
        let parts: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let dd = parts.iter().position(|a| a == "--").expect("missing --");
        parts[dd + 1..].join(" ")
    }

    /// Regression test for the `shelbi zen probe` devbox bug (and its F2
    /// evolution): the `cd <wt> && <cmd>` script has to survive OpenSSH's
    /// "join argv with literal spaces" join AND the remote login-shell
    /// bootstrap, or the `&&` leaks out to the outer remote shell and the
    /// `cd` silently no-ops. We can't reach a real remote, so we replay the
    /// exact wire through a local `sh -c` (with `$SHELL` forced to `/bin/sh`
    /// for hermeticity) and assert both the `$SHELL` expansion and the `&&`
    /// survive: only if the whole chain holds does the second clause run.
    // The SSH argv builder refuses on a Windows hub (no SSH remotes there).
    #[cfg(unix)]
    #[test]
    fn ssh_login_shell_script_round_trips_through_remote_shell() {
        let _home = crate::test_lock::isolated_home();
        let host = Host::Ssh {
            host: "devbox".into(),
        };
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_string_lossy();
        // `cd <dir> && printf` — dir is shell_escaped into the script the
        // way `run_in_dir` builds it. If `$SHELL` fails to expand, exec dies;
        // if `&&` leaks, the printf runs from the wrong cwd or not at all.
        let script = format!(
            "cd {} && printf ran-in:%s \"$PWD\"",
            shelbi_agent::shell_escape(&dir)
        );
        let wire = ssh_login_shell_wire(&host, &script);
        let out = std::process::Command::new(shelbi_core::platform::posix_shell())
            .arg("-c")
            .arg(&wire)
            .env("SHELL", "/bin/sh")
            .output()
            .expect("sh -c failed to run");
        assert!(out.status.success(), "sh exited nonzero (wire: {wire})");
        let stdout = String::from_utf8_lossy(&out.stdout);
        // Canonicalize: macOS /var symlinks to /private/var, and login sh
        // may resolve $PWD differently — compare on the trailing component.
        assert!(
            stdout.starts_with("ran-in:")
                && stdout
                    .trim()
                    .ends_with(tmp.path().file_name().unwrap().to_str().unwrap()),
            "expected the cd+printf chain to run in {}, got: {stdout} (wire: {wire})",
            dir,
        );
    }

    /// Double-escape guard: the caller passes a *raw* script — no
    /// `shell_escape` before `run_login_shell_script`. If a future edit
    /// reintroduced a pre-escape, the script would arrive at the remote
    /// wrapped in an extra layer of quotes and `sh -c` would echo the quote
    /// characters back. Assert the payload comes through byte-for-byte.
    // The SSH argv builder refuses on a Windows hub (no SSH remotes there).
    #[cfg(unix)]
    #[test]
    fn ssh_login_shell_script_is_not_double_escaped() {
        let _home = crate::test_lock::isolated_home();
        let host = Host::Ssh {
            host: "devbox".into(),
        };
        let script = "printf %s hello-world";
        let wire = ssh_login_shell_wire(&host, script);
        let out = std::process::Command::new(shelbi_core::platform::posix_shell())
            .arg("-c")
            .arg(&wire)
            .env("SHELL", "/bin/sh")
            .output()
            .expect("sh -c failed to run");
        assert!(out.status.success(), "sh exited nonzero (wire: {wire})");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "hello-world",
            "payload was mangled — likely double-escaped (wire: {wire})",
        );
    }

    #[test]
    fn local_login_shell_argv_passes_script_verbatim() {
        // The local path goes through `std::process::Command`, which hands
        // each argv element to exec without a shell in between, so the
        // script must NOT be wrapped in single quotes — `$SHELL -lc` would
        // then try to run a command literally named `'cd ... && echo hi'`.
        let script = "cd '/tmp' && echo hi";
        let argv = login_shell_argv(&Host::Local, script);
        assert_eq!(argv.last().map(String::as_str), Some(script));
        assert_eq!(argv.get(1).map(String::as_str), Some("-lc"));
    }
}
