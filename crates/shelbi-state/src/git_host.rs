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
//! A GitHub Enterprise host often has a name that says nothing, like
//! `git.corp.example`. `gh` works with one when a login for it is saved or
//! `GH_HOST` names it, so [`url_is_github`] looks in the same places. When
//! they don't settle it either, two things keep a guess from changing how
//! work lands:
//!
//! - A project with GitHub history on that host ([`has_github_history`]) gets
//!   `git.host: github` saved for this machine by the config upgrade that runs
//!   when the hub starts.
//! - Any other has to say what the host is before the first merge without a
//!   pull request ([`unknown_host`]).
//!
//! No Git is only ever chosen (`git.host: none`), never detected. A project
//! that expects a repository and has none that git can read (a drive that
//! isn't mounted, a deleted `.git`) is a [`Problem`], and behaves as it did
//! when the repository was there: the historical answer, GitHub, or local for
//! `git.host: local`. So an outage never changes what a project does, and a
//! real failure still surfaces from the step that needed the repository.
//!
//! [`for_project`] only reads the checkout (and keeps what it read until the
//! checkout's git config changes), so it's cheap enough to ask before every
//! action. [`check`] also asks `gh` whether it's signed in; it's for
//! telling the user (Settings ▸ Project), not for routing.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use shelbi_core::{GitHost, IssueTrackerBackend, MachineKind, Project, Requirement, TransitionAction};

use crate::issue_auth::{gh_sign_in, GhSignIn};
use crate::IssueStore;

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
    /// `origin` is on this host, and nothing says whether it's GitHub
    /// ([`check`] only; see [`unknown_host`]).
    UnknownHost(String),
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
            Cause::UnknownHost(host) => format!(
                "Can't tell whether {host} is GitHub. Choose GitHub if it's GitHub Enterprise, or Local git if it isn't."
            ),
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
    let Some(folder) = hub_checkout(project) else {
        return found;
    };
    if let Some(host) = unknown_host(project.git_host(), &folder) {
        return Capabilities::Problem(Problem { cause: Cause::UnknownHost(host), folder, on_github: false });
    }
    if found != Capabilities::Github {
        return found;
    }
    let cause = match sign_in(&folder) {
        GhSignIn::SignedIn => return found,
        GhSignIn::SignedOut => Cause::NotSignedIn,
        GhSignIn::NotInstalled => Cause::GhMissing,
    };
    Capabilities::Problem(Problem { cause, folder, on_github: true })
}

/// What a Git step says on a project with no Git.
pub fn no_git_message(project: &Project) -> String {
    format!(
        "project `{}` has no Git (its `git.host` setting is `none`), so it has no branches, pull \
         requests or merges",
        project.name
    )
}

/// What every way of opening a diff says for a project with No Git. A diff is
/// read, and reverted, by git in the workspace's directory, and git run there
/// would act on a repository in or around the user's folder.
pub const NO_GIT_DIFF: &str =
    "This project has no Git, so there's no diff to show. Its changes are already in the project's folder.";

/// Refuse to open a diff of a workspace of `project` when it has No Git
/// ([`NO_GIT_DIFF`]).
pub fn require_git_for_diff(project: &Project) -> shelbi_core::Result<()> {
    if project.no_git() {
        return Err(shelbi_core::Error::Other(NO_GIT_DIFF.into()));
    }
    Ok(())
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

/// How long a read of a checkout's `origin` is used while none of its config
/// files has changed: a bound on what an `[include]` elsewhere can hide. Longer
/// than the CI poll's 30 seconds, the most frequent asker.
const ORIGIN_REUSE: std::time::Duration = std::time::Duration::from_secs(600);

/// What a checkout's `origin` was last read as, and its config files then.
struct OriginRead {
    stamp: ConfigStamp,
    at: std::time::Instant,
    origin: Origin,
}

/// The config files `git remote` answers from, as they are on disk: the
/// checkout's own and the user's. Each one's time, size and inode, `None`
/// where there is none.
#[derive(PartialEq, Eq)]
struct ConfigStamp(Vec<Option<(std::time::SystemTime, u64, u64)>>);

impl ConfigStamp {
    /// `None` for a checkout whose `.git` isn't a folder (a worktree, a
    /// submodule): its config is elsewhere, so it isn't kept.
    fn of(repo: &Path) -> Option<ConfigStamp> {
        let git_dir = repo.join(".git");
        if !git_dir.is_dir() {
            return None;
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let xdg = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".config")));
        let files = [
            Some(git_dir.join("config")),
            home.map(|h| h.join(".gitconfig")),
            xdg.map(|x| x.join("git").join("config")),
            std::env::var_os("GIT_CONFIG_GLOBAL").map(PathBuf::from),
        ];
        Some(ConfigStamp(files.iter().map(|f| f.as_deref().and_then(file_stamp)).collect()))
    }
}

fn file_stamp(path: &Path) -> Option<(std::time::SystemTime, u64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    let ino = std::os::unix::fs::MetadataExt::ino(&meta);
    #[cfg(not(unix))]
    let ino = 0;
    Some((meta.modified().ok()?, meta.len(), ino))
}

/// `origin` in `repo`, read again only when its config has changed or
/// [`ORIGIN_REUSE`] has passed. The hub's per-project passes (the CI poll,
/// the GitHub reconcile, every action's routing) ask this of every open
/// project, and each read is two `git` processes.
fn origin_url(repo: &Path) -> Origin {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};
    static READS: LazyLock<Mutex<HashMap<PathBuf, OriginRead>>> = LazyLock::new(Mutex::default);
    let Some(stamp) = ConfigStamp::of(repo) else {
        return read_origin_url(repo);
    };
    {
        let reads = READS.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(read) = reads.get(repo) {
            if read.stamp == stamp && read.at.elapsed() < ORIGIN_REUSE {
                return read.origin.clone();
            }
        }
    }
    let origin = read_origin_url(repo);
    let mut reads = READS.lock().unwrap_or_else(|p| p.into_inner());
    match origin {
        // A checkout git couldn't read may be one moment from readable.
        Origin::Unreadable(_) => {
            reads.remove(repo);
        }
        Origin::Missing | Origin::Url(_) => {
            reads.insert(
                repo.to_path_buf(),
                OriginRead {
                    stamp,
                    at: std::time::Instant::now(),
                    origin: origin.clone(),
                },
            );
        }
    }
    origin
}

fn read_origin_url(repo: &Path) -> Origin {
    if shelbi_core::platform::git_is_stub() {
        return Origin::Unreadable(Cause::GitMissing);
    }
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

/// Whether a remote URL points at GitHub: its host is `github.com`, any host
/// with `github` in its name (GitHub Enterprise usually is, and `gh`'s
/// `ssh.github.com`) or one of GitHub's own `ghe.com` hosts, or a host `gh` is
/// set up for ([`gh_hosts`]). A path on disk or a `file://` URL is never
/// GitHub.
pub fn url_is_github(url: &str) -> bool {
    match url_says(url) {
        UrlSays::Github => true,
        UrlSays::NotGithub | UrlSays::Unknown(_) => url_host(url).is_some_and(gh_knows),
    }
}

/// What a remote URL says about GitHub by itself.
#[derive(Debug, PartialEq, Eq)]
enum UrlSays<'a> {
    Github,
    /// Another service, a path on disk, or an address GitHub can't have.
    NotGithub,
    /// It could be GitHub Enterprise or any other server, on this host.
    Unknown(&'a str),
}

/// Names of Git services that aren't GitHub, as their hosts carry them.
const OTHER_SERVICES: [&str; 7] = ["gitlab", "bitbucket", "codeberg", "gitea", "forgejo", "gogs", "gitee"];

fn url_says(url: &str) -> UrlSays<'_> {
    let Some(remote) = remote_url(url) else {
        return UrlSays::NotGithub;
    };
    let host = remote.host.to_ascii_lowercase();
    if host.contains("github") || host.ends_with(".ghe.com") {
        return UrlSays::Github;
    }
    // GitHub's addresses are `<owner>/<repo>`, and over SSH its user is `git`
    // (or `org-<id>`, for an organization's SSH certificates).
    let github_user = remote.ssh_user.is_none_or(|user| user == "git" || user.starts_with("org-"));
    if OTHER_SERVICES.iter().any(|name| host.contains(name)) || !github_user || slug(remote.path).is_none() {
        return UrlSays::NotGithub;
    }
    UrlSays::Unknown(remote.host)
}

/// The host of `repo`'s `origin` when nothing says whether it's GitHub: not
/// the setting, not the address, not `gh`. The project counts as one that
/// isn't ([`for_repo`]), which is a guess; a merge without a pull request is
/// where a wrong one can't be taken back, so that asks first.
pub fn unknown_host(setting: Option<GitHost>, repo: &Path) -> Option<String> {
    if setting.is_some() {
        return None;
    }
    let Origin::Url(url) = origin_url(repo) else {
        return None;
    };
    match url_says(&url) {
        UrlSays::Unknown(host) if !gh_knows(host) => Some(host.to_string()),
        _ => None,
    }
}

/// What a merge says instead of merging `issue` without a pull request, on a
/// project whose `origin` is on an [`unknown_host`].
pub fn unknown_host_message(host: &str, issue: &str) -> String {
    format!(
        "Nothing was merged: Shelbi can't tell whether {host} is GitHub, and without GitHub `{issue}` merges \
         straight into its target branch, with no pull request. Say which it is in Settings ▸ Project ▸ Code host \
         (`git.host` in the project's config):\n\
         - Local git, if it isn't GitHub. Then merge `{issue}` again.\n\
         - GitHub, if it's GitHub Enterprise. Then open its pull request with `shelbi action open-pr {issue}`, \
         and merge it once its checks pass."
    )
}

/// Whether the project `name` was already using GitHub through an `origin`
/// whose address doesn't say it's GitHub, so an upgrade can save that for it
/// instead of leaving it to detection: its GitHub tracker is `origin`'s own
/// repository, or a pull request it recorded is on `origin`'s host. `false`
/// once `git.host` is set, and where the address answers by itself.
///
/// Reads the project's files and its checkout, never the network.
pub fn has_github_history(name: &str) -> bool {
    let Ok(project) = crate::load_project_bare(name) else {
        return false;
    };
    if project.git_host().is_some() {
        return false;
    }
    let Some(Origin::Url(url)) = hub_checkout(&project).map(|dir| origin_url(&dir)) else {
        return false;
    };
    let (UrlSays::Unknown(host), Some(repo)) = (url_says(&url), remote_url(&url).and_then(|r| slug(r.path))) else {
        return false;
    };
    let tracker = &project.issue_tracker;
    let tracked_there = tracker.backend == IssueTrackerBackend::Github
        && tracker.github.as_ref().is_some_and(|github| slug(&github.repo).as_ref() == Some(&repo));
    tracked_there || recorded_pr_urls(name).iter().any(|pr| pr_is_from(pr, host, &repo))
}

/// The URLs of the pull requests on record for the project `name`: the hub's
/// PR cache, and the issues it keeps on disk.
fn recorded_pr_urls(name: &str) -> Vec<String> {
    let cached = crate::pr_status::load(name).prs.into_values().filter_map(|pr| pr.url);
    let issues = crate::FileSystemStore::new(name).list().unwrap_or_default();
    cached.chain(issues.into_iter().filter_map(|issue| issue.task.pr?.url)).collect()
}

/// Whether the pull request at `pr` shows that `origin`, `repo` on `host`, is
/// on GitHub: it is on the same host, or on the same repository where `host`
/// is a name from the user's SSH config, which has no dots. A pull request
/// elsewhere is from before the project moved.
fn pr_is_from(pr: &str, host: &str, repo: &str) -> bool {
    let Some(remote) = remote_url(pr) else {
        return false;
    };
    let Some((pr_repo, _)) = remote.path.split_once("/pull/") else {
        return false;
    };
    remote.host.eq_ignore_ascii_case(host) || (!host.contains('.') && slug(pr_repo).as_deref() == Some(repo))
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

/// The parts of a git remote URL that say where it points.
struct RemoteUrl<'a> {
    /// The user it signs in as over SSH, when it names one.
    ssh_user: Option<&'a str>,
    host: &'a str,
    path: &'a str,
}

/// The host part of a git remote URL ([`remote_url`]).
fn url_host(url: &str) -> Option<&str> {
    remote_url(url).map(|remote| remote.host)
}

/// A git remote URL's parts: `https://host/…`, `ssh://user@host:22/…`, or
/// scp-like `user@host:path`. `None` for a local path or `file://`.
fn remote_url(url: &str) -> Option<RemoteUrl<'_>> {
    let url = url.trim();
    let (ssh, authority, path) = if let Some((scheme, rest)) = url.split_once("://") {
        if scheme.eq_ignore_ascii_case("file") {
            return None;
        }
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        (scheme.to_ascii_lowercase().contains("ssh"), authority, path)
    } else {
        // scp-like `[user@]host:path`. A Windows path (`C:\…`, `C:/…`) and a
        // plain path have no host.
        if url.starts_with('/') || url.starts_with('.') || url.starts_with('~') {
            return None;
        }
        let (before, path) = url.split_once(':')?;
        if before.contains('/') || before.contains('\\') || before.len() == 1 {
            return None;
        }
        (true, before, path)
    };
    let (user, host_port) = match authority.rsplit_once('@') {
        Some((user, host_port)) => (Some(user), host_port),
        None => (None, authority),
    };
    let host = host_port.split(':').next()?;
    (!host.is_empty()).then_some(RemoteUrl { ssh_user: user.filter(|_| ssh), host, path })
}

/// `<owner>/<repo>` from a remote URL's path, in lower case as GitHub compares
/// them. `None` for a path of any other shape.
fn slug(path: &str) -> Option<String> {
    let path = path.trim_matches('/');
    let (owner, repo) = path.strip_suffix(".git").unwrap_or(path).split_once('/')?;
    let whole = !owner.is_empty() && !owner.starts_with('~') && !repo.is_empty() && !repo.contains('/');
    whole.then(|| format!("{owner}/{repo}").to_ascii_lowercase())
}

/// Whether `gh` is set up for `host`.
fn gh_knows(host: &str) -> bool {
    gh_hosts().iter().any(|known| known.eq_ignore_ascii_case(host))
}

/// The hosts `gh` takes for GitHub in a repository's remotes, by its own rule:
/// the one `GH_HOST` names, which is how a sign-in by token
/// (`GH_ENTERPRISE_TOKEN`) says whose it is, and every one `gh auth login`
/// saved. Read from the environment a `gh` started here would have
/// ([`shelbi_core::gh_cli::var`]) and from its file, so it never starts `gh`.
fn gh_hosts() -> Vec<String> {
    gh_hosts_in(shelbi_core::gh_cli::var, shelbi_core::home_dir(), cfg!(windows))
}

fn gh_hosts_in(var: impl Fn(&str) -> Option<String>, home: Option<PathBuf>, windows: bool) -> Vec<String> {
    let named = var("GH_HOST").map(|host| host.trim().to_string()).filter(|host| !host.is_empty());
    let saved = gh_config_dir(var, home, windows).and_then(|dir| std::fs::read_to_string(dir.join("hosts.yml")).ok());
    named.into_iter().chain(saved.as_deref().map(saved_hosts).unwrap_or_default()).collect()
}

/// The folder `gh` keeps its settings in, by its own rule. A variable that is
/// set and empty counts as unset.
fn gh_config_dir(var: impl Fn(&str) -> Option<String>, home: Option<PathBuf>, windows: bool) -> Option<PathBuf> {
    let dir = |name: &str| var(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    dir("GH_CONFIG_DIR")
        .or_else(|| Some(dir("XDG_CONFIG_HOME")?.join("gh")))
        .or_else(|| Some(dir("AppData").filter(|_| windows)?.join("GitHub CLI")))
        .or_else(|| Some(home?.join(".config").join("gh")))
}

/// The hosts in a `hosts.yml`: its top-level keys.
fn saved_hosts(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| !line.starts_with([' ', '\t', '#', '-']))
        .filter_map(|line| line.split_once(':').map(|(key, _)| key))
        .map(|host| host.trim().trim_matches(['"', '\'']).to_string())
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
    fn an_address_that_could_be_github_enterprise_is_told_from_one_that_cannot() {
        for url in [
            "git@git.corp.example:acme/widgets.git",
            "ssh://git@git.corp.example:2222/acme/widgets.git",
            "https://me@git.corp.example/acme/widgets/",
            "work:acme/widgets.git",
            "org-12@git.corp.example:acme/widgets",
        ] {
            assert!(matches!(url_says(url), UrlSays::Unknown(_)), "{url}");
        }
        for url in [
            "git@gitlab.corp.example:acme/widgets.git",
            "git@git.corp.example:acme/tools/widgets.git",
            "git@bitbucket.org:acme/widgets.git",
            "ssh://me@server.lan/srv/widgets.git",
            "git@server.lan:widgets.git",
            "git@server.lan:/srv/git/widgets.git",
            "git@git.sr.ht:~me/widgets",
            "/srv/git/widgets.git",
        ] {
            assert_eq!(url_says(url), UrlSays::NotGithub, "{url}");
        }
        for url in ["git@github.com:acme/widgets.git", "https://acme.ghe.com/acme/widgets"] {
            assert_eq!(url_says(url), UrlSays::Github, "{url}");
        }
    }

    #[test]
    fn gh_settings_are_looked_for_where_gh_keeps_them() {
        let dir = |vars: &[(&str, &str)], windows| {
            let var = |name: &str| vars.iter().find(|(n, _)| *n == name).map(|(_, v)| v.to_string());
            gh_config_dir(var, Some("/home/me".into()), windows).unwrap()
        };
        let all = [("GH_CONFIG_DIR", "/own"), ("XDG_CONFIG_HOME", "/xdg"), ("AppData", "/roaming")];
        assert_eq!(dir(&all, true), Path::new("/own"));
        assert_eq!(dir(&all[1..], true), Path::new("/xdg/gh"));
        assert_eq!(dir(&all[2..], true), Path::new("/roaming/GitHub CLI"));
        assert_eq!(dir(&all[2..], false), Path::new("/home/me/.config/gh"));
        assert_eq!(dir(&[("GH_CONFIG_DIR", ""), ("XDG_CONFIG_HOME", "")], true), Path::new("/home/me/.config/gh"));
    }

    #[test]
    fn saved_logins_are_the_top_level_keys() {
        let text = "# mine\r\ngithub.com:\r\n    user: me\r\n\"git.corp.example\":\r\n    users:\r\n        me:\r\n";
        assert_eq!(saved_hosts(text), ["github.com", "git.corp.example"]);
        assert!(saved_hosts("").is_empty());
    }

    #[test]
    fn a_pull_request_counts_only_where_origin_is() {
        let repo = "acme/widgets";
        for (pr, host, counts) in [
            ("https://git.corp.example/acme/widgets/pull/7", "git.corp.example", true),
            ("https://git.corp.example/acme/renamed/pull/7", "git.corp.example", true),
            // Moved from GitHub to a server of one's own.
            ("https://github.com/acme/widgets/pull/7", "git.corp.example", false),
            // A name from the SSH config.
            ("https://github.com/Acme/Widgets/pull/7", "work", true),
            ("https://github.com/acme/other/pull/7", "work", false),
            ("https://git.corp.example/acme/widgets/issues/7", "git.corp.example", false),
        ] {
            assert_eq!(pr_is_from(pr, host, repo), counts, "{pr} on {host}");
        }
    }

    #[test]
    fn settings_asks_about_a_host_it_cannot_tell() {
        let dir = repo();
        git(dir.path(), &["remote", "add", "origin", "git@git.corp.invalid:acme/widgets.git"]);
        let found = |host| check_with(&project(dir.path(), host), |_| GhSignIn::SignedIn);
        let auto = found(None);
        let problem = auto.problem().expect("a problem");
        assert_eq!(problem.cause, Cause::UnknownHost("git.corp.invalid".into()));
        assert!(!auto.on_github() && problem.message(true).contains("git.corp.invalid"));
        assert_eq!(found(Some("github")), Capabilities::Github);
        assert_eq!(found(Some("local")), Capabilities::LocalGit { origin: true });
        // It's for Settings: routing goes on as plain Git.
        assert_eq!(for_repo(None, dir.path()), Capabilities::LocalGit { origin: true });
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
    fn origin_is_read_again_once_the_checkout_changes_it() {
        let dir = repo();
        assert_eq!(for_repo(None, dir.path()), Capabilities::LocalGit { origin: false });
        // Kept while nothing changes: the same answer from the same config.
        assert_eq!(origin_url(dir.path()), Origin::Missing);
        // Without asking git: a checkout git can't read now still answers
        // from its unchanged config.
        let head = dir.path().join(".git").join("HEAD");
        let was = std::fs::read(&head).unwrap();
        std::fs::write(&head, "not a ref\n").unwrap();
        assert!(matches!(read_origin_url(dir.path()), Origin::Unreadable(_)), "git can't read it");
        assert_eq!(origin_url(dir.path()), Origin::Missing);
        std::fs::write(&head, was).unwrap();
        git(dir.path(), &["remote", "add", "origin", "git@github.com:owner/repo.git"]);
        assert!(for_repo(None, dir.path()).on_github(), "a new origin is seen at once");
        let bare = Scratch::new();
        git(dir.path(), &["remote", "set-url", "origin", &bare.path().to_string_lossy()]);
        assert_eq!(for_repo(None, dir.path()), Capabilities::LocalGit { origin: true });
        git(dir.path(), &["remote", "remove", "origin"]);
        assert_eq!(for_repo(None, dir.path()), Capabilities::LocalGit { origin: false });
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
        assert!(not_on_github_message(&none).contains("has no Git"));
        assert!(no_git_message(&none).starts_with("project `handbook` has no Git"));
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
