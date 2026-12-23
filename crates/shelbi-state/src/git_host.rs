//! What a project has to work with: no Git, a local repository, GitHub, or
//! one of those it expects and can't use. Decided once from its settings and
//! its hub checkout, as one [`Capabilities`].
//!
//! Everything that would call `gh` (opening a PR at handoff, merging through
//! `gh pr merge`, polling PRs and CI, Zen's `pr-create` / `ci-watch`) asks
//! [`for_project`] first, instead of trying `gh` and reading its error text.
//! A project that isn't on GitHub merges with plain git in the hub checkout:
//! fetching from and pushing to `origin` when it has one (a GitLab remote, a
//! bare repository on a server), touching nothing remote when it has none.
//!
//! The project's `git.host` setting wins ([`Project::git_host`]). Without one,
//! the hub checkout's `origin` decides: a URL on a GitHub host means GitHub,
//! anything else (another host, a path on disk) or no `origin` at all means
//! local.
//!
//! No Git is only ever chosen (`git.host: none`), never detected. A project
//! that expects a repository and has none that git can read (a drive that
//! isn't mounted, a deleted `.git`) is a [`Problem`], and behaves as it did
//! when the repository was there: the historical answer, GitHub, or local for
//! `git.host: local`. So an outage never changes what a project does, and a
//! real failure still surfaces from the step that needed the repository.
//!
//! [`for_project`] only reads the checkout, so it's cheap enough to ask before
//! every action. [`check`] also asks `gh` whether it's signed in; it's for
//! telling the user (Settings ▸ Project), not for routing.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use shelbi_core::{GitHost, MachineKind, Project, Requirement, TransitionAction};

use crate::issue_auth::{gh_sign_in, GhSignIn};

/// What a project has, resolved against its hub checkout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capabilities {
    /// A plain folder, set on purpose (`git.host: none`): no branches, pull
    /// requests or merges.
    NoGit,
    /// A repository that isn't on GitHub. `origin` is whether it has an
    /// `origin` remote to fetch from and push to.
    LocalGit { origin: bool },
    /// On GitHub: PRs, `gh` and CI apply.
    Github,
    /// Git or GitHub is expected and can't be used.
    Problem(Problem),
}

/// Why a project can't use the Git or GitHub it expects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    pub cause: Cause,
    /// The hub checkout.
    pub folder: PathBuf,
    /// Whether the project still counts as one on GitHub, so what it does
    /// doesn't change while the problem lasts.
    pub on_github: bool,
}

/// What's wrong, one cause per fix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    /// The hub checkout isn't there (a drive that isn't mounted).
    FolderMissing,
    /// The folder is there, with no repository in or around it.
    NoRepository,
    /// There is no `git` to run.
    GitMissing,
    /// Git refused the repository. Its own words.
    Unreadable(String),
    /// `git.host: github` on a repository with no `origin` remote.
    NoOrigin,
    /// `gh` has no login ([`check`] only).
    NotSignedIn,
    /// There is no `gh` to run ([`check`] only).
    GhMissing,
}

impl Cause {
    /// Whether the repository itself can't be used, so no branch can be cut.
    /// The rest only stop what goes through `origin` or GitHub.
    pub fn no_usable_repository(&self) -> bool {
        matches!(self, Cause::FolderMissing | Cause::NoRepository | Cause::GitMissing | Cause::Unreadable(_))
    }
}

impl Problem {
    /// What's wrong and how to fix it, for the user. `offer_no_git` is
    /// whether they can choose No Git where they read this.
    pub fn message(&self, offer_no_git: bool) -> String {
        let folder = shown(&self.folder);
        match &self.cause {
            Cause::FolderMissing => {
                format!("{folder} isn't there. If it's on another drive, connect it, then check again.")
            }
            Cause::NoRepository if offer_no_git => {
                format!("No Git repository found in {folder}. Initialize one, or choose No Git.")
            }
            Cause::NoRepository => {
                format!("No Git repository found in {folder}. Run `git init` there and commit its files, then check again.")
            }
            Cause::GitMissing => "Git isn't installed. Install it, then check again.".into(),
            Cause::Unreadable(why) => format!("Git can't read the repository in {folder}: {why}"),
            Cause::NoOrigin => format!(
                "The repository in {folder} has no `origin` remote. Add one that points at GitHub, or choose Local git."
            ),
            Cause::NotSignedIn => "Not signed in to GitHub. Run `gh auth login`, then check again.".into(),
            Cause::GhMissing => {
                "The GitHub CLI (gh) isn't installed. Install it from https://cli.github.com, then check again.".into()
            }
        }
    }
}

/// `path` with the home folder as `~`.
fn shown(path: &Path) -> String {
    match shelbi_core::home_dir().and_then(|home| path.strip_prefix(home).ok().map(Path::to_path_buf)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

impl Capabilities {
    /// Whether the project counts as on GitHub, so PRs, `gh` and CI apply.
    /// One with a [`Problem`] keeps the answer it has without it.
    pub fn on_github(&self) -> bool {
        match self {
            Capabilities::Github => true,
            Capabilities::Problem(problem) => problem.on_github,
            Capabilities::NoGit | Capabilities::LocalGit { .. } => false,
        }
    }

    /// Whether git work should fetch from and push to `origin`. Always so
    /// for a GitHub project: its `origin` is GitHub, and a missing one fails
    /// loudly at the step that needs it.
    pub fn has_origin(&self) -> bool {
        match self {
            Capabilities::LocalGit { origin } => *origin,
            _ => self.on_github(),
        }
    }

    /// What's wrong, when something is.
    pub fn problem(&self) -> Option<&Problem> {
        match self {
            Capabilities::Problem(problem) => Some(problem),
            _ => None,
        }
    }

    /// Why a workflow's built-in `action` doesn't apply to this project, so
    /// it's skipped instead of run: everything in a plain folder, a push with
    /// no remote, a PR off GitHub. `None` means it runs.
    ///
    /// A [`Problem`] never skips: the project expects what it can't use, so
    /// the action runs and its failure says what's wrong and keeps the retry.
    /// That covers a signed-out `gh` too, which routing never asks about.
    pub fn skips(&self, action: TransitionAction) -> Option<SkipReason> {
        match self {
            Capabilities::NoGit => Some(SkipReason::NoGit),
            Capabilities::Problem(_) => None,
            Capabilities::LocalGit { .. } | Capabilities::Github => match action {
                TransitionAction::PushBranch if !self.has_origin() => Some(SkipReason::NoRemote),
                TransitionAction::OpenPr | TransitionAction::ClosePr if !self.on_github() => {
                    Some(SkipReason::NotOnGithub)
                }
                _ => None,
            },
        }
    }

    /// Whether the project has what a workflow's `requires:` entry asks for.
    /// A [`Problem`] counts as what it expects, as everywhere else: starting
    /// then fails at the step that needs the repository, naming the fix.
    pub fn meets(&self, requirement: Requirement) -> bool {
        match requirement {
            Requirement::Git => !matches!(self, Capabilities::NoGit),
            Requirement::Remote => self.has_origin(),
            Requirement::Github => self.on_github(),
        }
    }

    /// What this project lacks that `requirement` asks for, ending a
    /// sentence that starts "and this project …".
    fn lacks(&self, requirement: Requirement) -> &'static str {
        match (self, requirement) {
            (Capabilities::NoGit, _) => "has no Git repository",
            (_, Requirement::Github) => "isn't on GitHub",
            _ => "has no remote",
        }
    }
}

/// Why a built-in action was skipped ([`Capabilities::skips`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// The project is a plain folder: its changes are already in place.
    NoGit,
    /// The repository has no remote to push to.
    NoRemote,
    /// The project isn't on GitHub, so it has no pull requests.
    NotOnGithub,
}

impl SkipReason {
    /// The spelling on `events.log` and in an action's `skipped:` line.
    pub fn token(self) -> &'static str {
        match self {
            SkipReason::NoGit => "no-git",
            SkipReason::NoRemote => "no-remote",
            SkipReason::NotOnGithub => "not-on-github",
        }
    }

    /// The reason read back from its [`SkipReason::token`].
    pub fn parse(token: &str) -> Option<Self> {
        [SkipReason::NoGit, SkipReason::NoRemote, SkipReason::NotOnGithub]
            .into_iter()
            .find(|r| r.token() == token)
    }

    /// Why, for a person: "this project isn't on GitHub".
    pub fn because(self) -> &'static str {
        match self {
            SkipReason::NoGit => "this project has no Git",
            SkipReason::NoRemote => "this project has no remote",
            SkipReason::NotOnGithub => "this project isn't on GitHub",
        }
    }
}

/// The actions an edge skipped, as `events.log` carries them:
/// `push_branch:no-remote,open_pr:not-on-github`.
pub fn skips_token(skips: &[(TransitionAction, SkipReason)]) -> String {
    skips
        .iter()
        .map(|(action, reason)| format!("{action}:{}", reason.token()))
        .collect::<Vec<_>>()
        .join(",")
}

/// [`skips_token`] read back. A pair it doesn't know is left out, so a newer
/// Shelbi's line still reads.
pub fn parse_skips(token: &str) -> Vec<(TransitionAction, SkipReason)> {
    token
        .split(',')
        .filter_map(|pair| {
            let (action, reason) = pair.split_once(':')?;
            Some((TransitionAction::parse(action)?, SkipReason::parse(reason)?))
        })
        .collect()
}

/// What an edge's skips read as in the issue's activity: `Skipped: open pull
/// request (this project isn't on GitHub)`. Actions skipped for the same
/// reason share it: `Skipped: push branch and merge (this project has no Git)`.
pub fn skipped_sentence(skips: &[(TransitionAction, SkipReason)]) -> String {
    let mut groups: Vec<(SkipReason, Vec<&'static str>)> = Vec::new();
    for &(action, reason) in skips {
        match groups.iter_mut().find(|(r, _)| *r == reason) {
            Some((_, labels)) => labels.push(action.label()),
            None => groups.push((reason, vec![action.label()])),
        }
    }
    let parts: Vec<String> = groups
        .iter()
        .map(|(reason, labels)| format!("{} ({})", and_list(labels), reason.because()))
        .collect();
    format!("Skipped: {}", parts.join("; "))
}

/// `a`, `a and b`, `a, b and c`.
fn and_list(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [one] => (*one).to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Why `issue` can't start: its workflow `workflow` has a `requires:` entry
/// the project doesn't meet. `None` when it meets them all. `instead` names a
/// workflow to suggest in its place.
pub fn unmet_requirement_message(
    capabilities: &Capabilities,
    requires: &[Requirement],
    issue: &str,
    workflow: &str,
    instead: Option<&str>,
) -> Option<String> {
    // The most it asks for first: GitHub implies a remote, which implies Git.
    let mut unmet: Vec<Requirement> = requires.iter().copied().filter(|r| !capabilities.meets(*r)).collect();
    unmet.sort();
    let requirement = *unmet.last()?;
    let fix = match requirement {
        Requirement::Git => ("Or set up Git:", "Settings ▸ Project ▸ Code host".to_string()),
        Requirement::Remote if matches!(capabilities, Capabilities::NoGit) => {
            ("Or set up Git:", "Settings ▸ Project ▸ Code host".to_string())
        }
        Requirement::Remote => ("Or add a remote:", "git remote add origin <url>".to_string()),
        Requirement::Github => ("Or connect GitHub:", "Settings ▸ Project ▸ Code host".to_string()),
    };
    let edit = format!("shelbi issue edit {issue} --workflow {}", instead.unwrap_or("<name>"));
    Some(format!(
        "Can't start `{issue}`: its workflow `{workflow}` needs {}, and\nthis project {}.\n\n  {:<23}{edit}\n  {:<23}{}",
        requirement.label(),
        capabilities.lacks(requirement),
        "Use another workflow:",
        fix.0,
        fix.1,
    ))
}

/// The hub checkout: the work dir of the project's first local machine, the
/// same one every hub-side git action runs in.
pub fn hub_checkout(project: &Project) -> Option<PathBuf> {
    project
        .machines
        .iter()
        .find(|m| matches!(m.kind, MachineKind::Local))
        .map(|m| m.work_dir.clone())
}

/// What `project` has, read from its settings and its hub checkout. See the
/// module docs for the rules.
pub fn for_project(project: &Project) -> Capabilities {
    match hub_checkout(project) {
        Some(dir) => for_repo(project.git_host(), &dir),
        // No local machine: nothing to read, and every hub-side action
        // already refuses such a project, so keep the historical answer.
        None => match project.git_host() {
            Some(GitHost::NoGit) => Capabilities::NoGit,
            Some(GitHost::Local) => Capabilities::LocalGit { origin: false },
            Some(GitHost::Github) | None => Capabilities::Github,
        },
    }
}

/// [`for_project`] for a repository at `repo` with the `git.host` setting
/// `setting` (`None` for auto).
pub fn for_repo(setting: Option<GitHost>, repo: &Path) -> Capabilities {
    // Before anything runs: `git` in a plain folder would answer for a
    // repository around it.
    if setting == Some(GitHost::NoGit) {
        return Capabilities::NoGit;
    }
    let problem = |cause| {
        Capabilities::Problem(Problem {
            cause,
            folder: repo.to_path_buf(),
            on_github: setting != Some(GitHost::Local),
        })
    };
    match (setting, origin_url(repo)) {
        (_, Origin::Unreadable(cause)) => problem(cause),
        (Some(GitHost::Github), Origin::Missing) => problem(Cause::NoOrigin),
        (Some(GitHost::Github), Origin::Url(_)) => Capabilities::Github,
        (Some(GitHost::Local), origin) => Capabilities::LocalGit { origin: origin != Origin::Missing },
        (_, Origin::Missing) => Capabilities::LocalGit { origin: false },
        (_, Origin::Url(url)) if url_is_github(&url) => Capabilities::Github,
        (_, Origin::Url(_)) => Capabilities::LocalGit { origin: true },
    }
}

/// [`for_project`], and for a project on GitHub whether `gh` can reach it: a
/// missing or signed-out `gh` is a [`Problem`] too. Starts `gh`, so it's for a
/// screen that tells the user, off the UI thread. Never for routing: a
/// signed-out `gh` has to fail the step that needs it, not skip it.
pub fn check(project: &Project) -> Capabilities {
    check_with(project, |repo| {
        let host = match origin_url(repo) {
            Origin::Url(url) => url_host(&url).map(str::to_string),
            _ => None,
        };
        gh_sign_in(host.as_deref())
    })
}

fn check_with(project: &Project, sign_in: impl FnOnce(&Path) -> GhSignIn) -> Capabilities {
    let found = for_project(project);
    let (Capabilities::Github, Some(folder)) = (&found, hub_checkout(project)) else {
        return found;
    };
    let cause = match sign_in(&folder) {
        GhSignIn::SignedIn => return found,
        GhSignIn::SignedOut => Cause::NotSignedIn,
        GhSignIn::NotInstalled => Cause::GhMissing,
    };
    Capabilities::Problem(Problem { cause, folder, on_github: true })
}

/// Why an issue can't be started in `project`, when it has no Git: its
/// workspaces are worktrees, and can't work in a plain folder yet.
pub fn no_git_start_message(project: &Project, issue: &str) -> Option<String> {
    if !project.no_git() {
        return None;
    }
    let folder = hub_checkout(project).map_or_else(|| "its folder".to_string(), |dir| shown(&dir));
    Some(format!(
        "can't start `{issue}`: project `{}` is set to No Git, and workspaces can't work in a plain \
         folder yet. To start issues, run `git init` in {folder} and commit its files, then change \
         Settings ▸ Project ▸ Code host to Automatic",
        project.name
    ))
}

/// What a Git step says on a project with no Git.
pub fn no_git_message(project: &Project) -> String {
    format!(
        "project `{}` has no Git (its `git.host` setting is `none`), so it has no branches, pull \
         requests or merges",
        project.name
    )
}

/// What the hub checkout says about `origin`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Origin {
    /// git couldn't read the checkout, and why.
    Unreadable(Cause),
    /// A repository with no `origin` remote.
    Missing,
    /// `origin`'s URL, after `insteadOf` rewrites.
    Url(String),
}

fn origin_url(repo: &Path) -> Origin {
    let git = |args: &[&str]| -> Result<String, Cause> {
        let out = shelbi_core::platform::command("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => Cause::GitMissing,
                _ => Cause::Unreadable(e.to_string()),
            })?;
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
        }
        Err(unreadable(repo, &String::from_utf8_lossy(&out.stderr)))
    };
    let remotes = match git(&["remote"]) {
        Ok(remotes) => remotes,
        Err(cause) => return Origin::Unreadable(cause),
    };
    if !remotes.lines().any(|r| r.trim() == "origin") {
        return Origin::Missing;
    }
    match git(&["remote", "get-url", "origin"]) {
        Ok(url) if !url.trim().is_empty() => Origin::Url(url.trim().to_string()),
        Ok(_) => Origin::Unreadable(Cause::Unreadable("its `origin` remote has no URL".into())),
        Err(cause) => Origin::Unreadable(cause),
    }
}

/// Why git failed in `repo`, from what's on disk and what it said. The
/// folder is looked at rather than git's words, which follow the user's
/// language.
fn unreadable(repo: &Path, stderr: &str) -> Cause {
    match std::fs::metadata(repo) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Cause::FolderMissing,
        Err(e) => return Cause::Unreadable(e.to_string()),
        Ok(_) => {}
    }
    // git looks for a repository in the folder and then around it. With none
    // anywhere there is nothing it could have failed to read.
    if !repo.ancestors().any(|dir| dir.join(".git").exists()) {
        return Cause::NoRepository;
    }
    let why = stderr
        .lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix("fatal: ").or(line.strip_prefix("error: ")))
        .or_else(|| stderr.lines().map(str::trim).find(|line| !line.is_empty()))
        .unwrap_or("git didn't say why");
    Cause::Unreadable(why.to_string())
}

/// Whether a remote URL points at GitHub: its host is `github.com` or any
/// host with `github` in its name (GitHub Enterprise usually is, and `gh`'s
/// `ssh.github.com`), or a host `gh` is logged in to. A path on disk or a
/// `file://` URL is never GitHub. A GitHub Enterprise host that matches
/// neither rule sets `git.host: github`.
pub fn url_is_github(url: &str) -> bool {
    let Some(host) = url_host(url) else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    host.contains("github") || gh_logged_in_hosts().iter().any(|h| h.eq_ignore_ascii_case(&host))
}

/// What to call `repo`'s `origin` in a sentence ("Checking GitHub for …"):
/// GitHub when [`for_repo`] says it is that, GitLab for a host of that name,
/// else the URL's host, and `origin` itself for a path on disk, no remote or
/// no Git.
pub fn origin_label(setting: Option<GitHost>, repo: &Path) -> String {
    if setting == Some(GitHost::NoGit) {
        return "origin".into();
    }
    let host = match origin_url(repo) {
        Origin::Url(url) if setting != Some(GitHost::Local) && url_is_github(&url) => return "GitHub".into(),
        Origin::Url(url) => url_host(&url).map(str::to_string),
        Origin::Missing | Origin::Unreadable(_) => None,
    };
    match host {
        _ if setting == Some(GitHost::Github) => "GitHub".into(),
        Some(host) if host.to_ascii_lowercase().contains("gitlab") => "GitLab".into(),
        Some(host) => host,
        None => "origin".into(),
    }
}

/// The host part of a git remote URL: `https://host/…`, `ssh://user@host:22/…`,
/// or scp-like `user@host:path`. `None` for a local path or `file://`.
fn url_host(url: &str) -> Option<&str> {
    let url = url.trim();
    if let Some((scheme, rest)) = url.split_once("://") {
        if scheme.eq_ignore_ascii_case("file") {
            return None;
        }
        let authority = rest.split('/').next()?;
        let host_port = authority.rsplit('@').next()?;
        let host = host_port.split(':').next()?;
        return (!host.is_empty()).then_some(host);
    }
    // scp-like `[user@]host:path`. A Windows path (`C:\…`, `C:/…`) and a
    // plain path have no host.
    if url.starts_with('/') || url.starts_with('.') || url.starts_with('~') {
        return None;
    }
    let (before, _) = url.split_once(':')?;
    if before.contains('/') || before.contains('\\') || before.len() == 1 {
        return None;
    }
    let host = before.rsplit('@').next()?;
    (!host.is_empty()).then_some(host)
}

/// The hosts `gh auth login` has saved (the top-level keys of its
/// `hosts.yml`), so a GitHub Enterprise host whose name doesn't say GitHub is
/// still recognized on a machine logged in to it.
fn gh_logged_in_hosts() -> Vec<String> {
    let dir = match std::env::var_os("GH_CONFIG_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => match shelbi_core::home_dir() {
            Some(home) => home.join(".config").join("gh"),
            None => return Vec::new(),
        },
    };
    let Ok(text) = std::fs::read_to_string(dir.join("hosts.yml")) else {
        return Vec::new();
    };
    text.lines()
        .filter(|line| !line.starts_with(' ') && !line.starts_with('\t') && !line.starts_with('#'))
        .filter_map(|line| line.strip_suffix(':').or_else(|| line.split_once(':').map(|(k, _)| k)))
        .map(|host| host.trim().trim_matches('"').to_string())
        .filter(|host| !host.is_empty())
        .collect()
}

/// What a GitHub-only command says on a project that isn't on GitHub.
pub fn not_on_github_message(project: &Project) -> String {
    if project.no_git() {
        return no_git_message(project);
    }
    let why = match project.git_host() {
        Some(GitHost::Local) => "its `git.host` setting is `local`".to_string(),
        _ => "its repository's `origin` doesn't point at GitHub".to_string(),
    };
    format!(
        "project `{}` isn't on GitHub ({why}), so it has no pull requests or CI. \
         Moving the issue to done merges its branch with git, locally",
        project.name
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// A fresh directory under the system temp dir, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Scratch {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("shelbi-git-host-{}-{seq}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn repo() -> Scratch {
        let dir = Scratch::new();
        git(dir.path(), &["init", "-q"]);
        dir
    }

    #[test]
    fn github_urls_in_every_spelling() {
        for url in [
            "git@github.com:owner/repo.git",
            "https://github.com/owner/repo",
            "https://token@github.com/owner/repo.git",
            "ssh://git@ssh.github.com:443/owner/repo.git",
            "git@github.example.com:owner/repo.git",
        ] {
            assert!(url_is_github(url), "{url}");
        }
    }

    #[test]
    fn other_hosts_and_paths_are_not_github() {
        for url in [
            "git@gitlab.com:owner/repo.git",
            "https://codeberg.org/owner/repo",
            "ssh://me@server.lan/srv/git/repo.git",
            "/srv/git/repo.git",
            "./relative.git",
            "file:///srv/git/repo.git",
            "C:\\repos\\thing.git",
            "C:/repos/thing.git",
        ] {
            assert!(!url_is_github(url), "{url}");
        }
    }

    #[test]
    fn a_repository_with_no_remotes_is_local_without_origin() {
        let dir = repo();
        assert_eq!(
            for_repo(None, dir.path()),
            Capabilities::LocalGit { origin: false }
        );
    }

    #[test]
    fn an_origin_off_github_is_local_with_origin() {
        let dir = repo();
        let bare = Scratch::new();
        git(dir.path(), &["remote", "add", "origin", &bare.path().to_string_lossy()]);
        assert_eq!(
            for_repo(None, dir.path()),
            Capabilities::LocalGit { origin: true }
        );
    }

    #[test]
    fn a_github_origin_is_github() {
        let dir = repo();
        git(dir.path(), &["remote", "add", "origin", "git@github.com:owner/repo.git"]);
        assert!(for_repo(None, dir.path()).on_github());
    }

    #[test]
    fn the_setting_wins_over_the_remote() {
        let dir = repo();
        git(dir.path(), &["remote", "add", "origin", "git@github.com:owner/repo.git"]);
        assert_eq!(
            for_repo(Some(GitHost::Local), dir.path()),
            Capabilities::LocalGit { origin: true }
        );
        let bare = repo();
        assert!(for_repo(Some(GitHost::Github), bare.path()).on_github());
    }

    #[test]
    fn origin_is_called_by_its_host() {
        for (url, label) in [
            ("git@github.com:owner/repo.git", "GitHub"),
            ("git@gitlab.com:owner/repo.git", "GitLab"),
            ("https://codeberg.org/owner/repo", "codeberg.org"),
            ("ssh://me@server.lan:22/srv/repo.git", "server.lan"),
            ("/srv/git/repo.git", "origin"),
        ] {
            let dir = repo();
            git(dir.path(), &["remote", "add", "origin", url]);
            assert_eq!(origin_label(None, dir.path()), label, "{url}");
        }
        assert_eq!(origin_label(None, repo().path()), "origin", "no remote");
    }

    /// The problem for a repository at `dir`, and whether it still counts as
    /// GitHub.
    fn problem_at(setting: Option<GitHost>, dir: &Path) -> (Cause, bool) {
        let found = for_repo(setting, dir);
        let problem = found.problem().unwrap_or_else(|| panic!("a problem, got {found:?}"));
        assert_eq!(problem.folder, dir);
        assert_eq!((found.on_github(), found.has_origin()), (problem.on_github, problem.on_github));
        (problem.cause.clone(), problem.on_github)
    }

    #[test]
    fn a_missing_repository_is_a_problem_and_changes_no_routing() {
        let dir = Scratch::new();
        let missing = dir.path().join("nope");
        for (setting, on_github) in [(None, true), (Some(GitHost::Github), true), (Some(GitHost::Local), false)] {
            assert_eq!(problem_at(setting, &missing), (Cause::FolderMissing, on_github), "{setting:?}");
            assert_eq!(problem_at(setting, dir.path()), (Cause::NoRepository, on_github), "{setting:?}");
        }
    }

    #[test]
    fn a_repository_git_refuses_is_a_problem_in_gits_words() {
        let dir = Scratch::new();
        std::fs::write(dir.path().join(".git"), "gitdir: /nowhere/at/all\n").unwrap();
        let (cause, on_github) = problem_at(None, dir.path());
        assert!(matches!(&cause, Cause::Unreadable(why) if !why.starts_with("fatal")), "{cause:?}");
        assert!(on_github);
    }

    #[test]
    fn github_without_an_origin_is_a_problem() {
        let dir = repo();
        assert_eq!(problem_at(Some(GitHost::Github), dir.path()), (Cause::NoOrigin, true));
        assert!(!Cause::NoOrigin.no_usable_repository(), "branches can still be cut");
    }

    #[test]
    fn no_git_ignores_the_repository_around_the_folder() {
        let outer = repo();
        git(outer.path(), &["remote", "add", "origin", "git@github.com:someone/else.git"]);
        let folder = outer.path().join("handbook");
        std::fs::create_dir(&folder).unwrap();
        assert!(for_repo(None, &folder).on_github(), "git itself looks around the folder");
        for dir in [folder.as_path(), outer.path(), &outer.path().join("nope")] {
            let found = for_repo(Some(GitHost::NoGit), dir);
            assert_eq!(found, Capabilities::NoGit);
            assert!(!found.on_github() && !found.has_origin() && found.problem().is_none());
        }
        assert_eq!(origin_label(Some(GitHost::NoGit), &folder), "origin");
    }

    fn project(dir: &Path, host: Option<&str>) -> Project {
        let git = host.map(|h| format!("git:\n  host: {h}\n")).unwrap_or_default();
        let dir = dir.display();
        yaml_serde::from_str(&format!(
            "name: handbook\nrepo: '{dir}'\n{git}machines:\n  - name: hub\n    kind: local\n    work_dir: '{dir}'\n\
             orchestrator:\n  runner: claude\nagent_runners:\n  claude:\n    command: claude\nworkspaces: []\n"
        ))
        .unwrap()
    }

    #[test]
    fn none_is_a_word_in_the_yaml_and_an_unknown_host_is_refused() {
        let dir = Scratch::new();
        let none = project(dir.path(), Some("none"));
        assert!(none.no_git());
        assert_eq!(for_project(&none), Capabilities::NoGit);
        assert!(yaml_serde::to_string(&none).unwrap().contains("host: none"));
        assert!(!project(dir.path(), None).no_git(), "an empty folder doesn't choose it");
        assert!(yaml_serde::from_str::<GitHost>("elsewhere").is_err());
    }

    #[test]
    fn only_a_github_project_is_asked_about_its_login() {
        let github = repo();
        git(github.path(), &["remote", "add", "origin", "git@github.com:owner/repo.git"]);
        let on_github = project(github.path(), None);
        let cause = |answer| check_with(&on_github, |_| answer).problem().map(|p| (p.cause.clone(), p.on_github));
        assert_eq!(cause(GhSignIn::SignedIn), None);
        assert_eq!(cause(GhSignIn::SignedOut), Some((Cause::NotSignedIn, true)));
        assert_eq!(cause(GhSignIn::NotInstalled), Some((Cause::GhMissing, true)));
        assert_eq!(for_project(&on_github), Capabilities::Github, "routing never asks");

        let plain = Scratch::new();
        for (dir, host) in [(repo(), None), (repo(), Some("local")), (plain, Some("none"))] {
            let project = project(dir.path(), host);
            assert_eq!(check_with(&project, |_| panic!("gh was asked")), for_project(&project));
        }
    }

    #[test]
    fn a_problem_says_what_to_do_and_offers_no_git_only_where_it_can_be_picked() {
        let problem = |cause| Problem { cause, folder: "/work/handbook".into(), on_github: true };
        let missing = problem(Cause::NoRepository);
        assert_eq!(
            missing.message(true),
            "No Git repository found in /work/handbook. Initialize one, or choose No Git."
        );
        assert!(!missing.message(false).contains("No Git."));
        assert_eq!(
            problem(Cause::NotSignedIn).message(false),
            "Not signed in to GitHub. Run `gh auth login`, then check again."
        );
        let home = shelbi_core::home_dir().unwrap();
        assert_eq!(shown(&home.join("Work/handbook")), "~/Work/handbook");
    }

    #[test]
    fn a_no_git_project_says_so_in_its_own_words() {
        let dir = Scratch::new();
        // The loader names a project after its file.
        let none = Project { name: "handbook".into(), ..project(dir.path(), Some("none")) };
        let refused = no_git_start_message(&none, "fix-login").unwrap();
        assert!(refused.starts_with("can't start `fix-login`: project `handbook` is set to No Git"), "{refused}");
        assert!(not_on_github_message(&none).contains("has no Git"));
        assert_eq!(no_git_start_message(&project(dir.path(), None), "fix-login"), None);
    }

    fn problem_with(cause: Cause, on_github: bool) -> Capabilities {
        Capabilities::Problem(Problem { cause, folder: "/work/handbook".into(), on_github })
    }

    #[test]
    fn an_action_is_skipped_only_where_the_project_lacks_what_it_needs() {
        use SkipReason::*;
        use TransitionAction::*;
        let local = Capabilities::LocalGit { origin: false };
        let remote = Capabilities::LocalGit { origin: true };
        // The table in the plan: push, PRs, merge, delete and restack.
        for (action, no_git, local_no_remote, local_remote, github) in [
            (PushBranch, Some(NoGit), Some(NoRemote), None, None),
            (OpenPr, Some(NoGit), Some(NotOnGithub), Some(NotOnGithub), None),
            (ClosePr, Some(NoGit), Some(NotOnGithub), Some(NotOnGithub), None),
            (Merge, Some(NoGit), None, None, None),
            (DeleteBranch, Some(NoGit), None, None, None),
            (Restack, Some(NoGit), None, None, None),
        ] {
            assert_eq!(Capabilities::NoGit.skips(action), no_git, "{action}");
            assert_eq!(local.skips(action), local_no_remote, "{action}");
            assert_eq!(remote.skips(action), local_remote, "{action}");
            assert_eq!(Capabilities::Github.skips(action), github, "{action}");
        }
    }

    #[test]
    fn an_integration_that_is_set_up_and_fails_is_never_a_skip() {
        // Signed out, no `gh`, no `origin`, an unreadable or missing repository:
        // the action runs, fails and keeps its retry.
        for cause in [
            Cause::NotSignedIn,
            Cause::GhMissing,
            Cause::NoOrigin,
            Cause::Unreadable("bad object".into()),
            Cause::FolderMissing,
            Cause::NoRepository,
            Cause::GitMissing,
        ] {
            for on_github in [true, false] {
                let caps = problem_with(cause.clone(), on_github);
                for action in TransitionAction::ALL {
                    assert_eq!(caps.skips(action), None, "{cause:?} {on_github} {action}");
                }
            }
        }
    }

    #[test]
    fn a_requirement_is_met_by_what_the_project_has_or_expects() {
        use Requirement::*;
        let cases = [
            (Capabilities::NoGit, [false, false, false]),
            (Capabilities::LocalGit { origin: false }, [true, false, false]),
            (Capabilities::LocalGit { origin: true }, [true, true, false]),
            (Capabilities::Github, [true, true, true]),
            // Still what it was before the outage: the start fails at the step
            // that needs the repository, with the fix.
            (problem_with(Cause::NotSignedIn, true), [true, true, true]),
            (problem_with(Cause::NoRepository, false), [true, false, false]),
        ];
        for (caps, met) in cases {
            assert_eq!([Git, Remote, Github].map(|r| caps.meets(r)), met, "{caps:?}");
        }
    }

    #[test]
    fn an_unmet_requirement_says_which_workflow_to_use_and_how_to_get_it() {
        use Requirement::*;
        let said = |caps: &Capabilities, requires: &[Requirement], instead| {
            unmet_requirement_message(caps, requires, "release-notes", "release", instead)
        };
        assert_eq!(
            said(&Capabilities::NoGit, &[Github], Some("task")).unwrap(),
            "Can't start `release-notes`: its workflow `release` needs GitHub, and\n\
             this project has no Git repository.\n\
             \n  Use another workflow:  shelbi issue edit release-notes --workflow task\
             \n  Or connect GitHub:     Settings ▸ Project ▸ Code host"
        );
        let local = said(&Capabilities::LocalGit { origin: true }, &[Git, Github], None).unwrap();
        assert!(local.contains("needs GitHub, and\nthis project isn't on GitHub."), "{local}");
        assert!(local.contains("--workflow <name>"), "{local}");
        let remote = said(&Capabilities::LocalGit { origin: false }, &[Remote], None).unwrap();
        assert!(remote.contains("needs a remote, and\nthis project has no remote."), "{remote}");
        assert!(remote.contains("Or add a remote:       git remote add origin <url>"), "{remote}");
        let git = said(&Capabilities::NoGit, &[Git], None).unwrap();
        assert!(git.contains("needs Git, and\nthis project has no Git repository."), "{git}");
        assert!(git.contains("Or set up Git:"), "{git}");
        assert_eq!(said(&Capabilities::Github, &[Git, Remote, Github], None), None);
        assert_eq!(said(&Capabilities::NoGit, &[], None), None);
    }

    #[test]
    fn skips_read_as_one_sentence_and_survive_the_log() {
        use SkipReason::*;
        use TransitionAction::*;
        let one = [(OpenPr, NotOnGithub)];
        assert_eq!(skipped_sentence(&one), "Skipped: open pull request (this project isn't on GitHub)");
        let local = [(PushBranch, NoRemote), (OpenPr, NotOnGithub)];
        assert_eq!(
            skipped_sentence(&local),
            "Skipped: push branch (this project has no remote); open pull request (this project isn't on GitHub)"
        );
        let none = [(PushBranch, NoGit), (Merge, NoGit), (DeleteBranch, NoGit)];
        assert_eq!(skipped_sentence(&none), "Skipped: push branch, merge and delete branch (this project has no Git)");

        let token = skips_token(&local);
        assert_eq!(token, "push_branch:no-remote,open_pr:not-on-github");
        assert_eq!(parse_skips(&token), local.to_vec());
        // A pair from a newer Shelbi is left out; the rest still reads.
        assert_eq!(parse_skips("deploy:no-cloud,merge:no-git"), vec![(Merge, NoGit)]);
    }
}
