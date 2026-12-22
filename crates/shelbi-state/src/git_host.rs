//! Whether a project is on GitHub, decided once from its settings and its
//! hub checkout.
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
//! local. A hub checkout git can't read keeps the historical answer, GitHub,
//! so a real failure still surfaces from the step that needed the repository.

use std::path::{Path, PathBuf};

use shelbi_core::{GitHost, MachineKind, Project};

/// Where a project's repository lives, resolved against its hub checkout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GitHosting {
    /// GitHub or local, after the `git.host` setting and auto-detection.
    pub host: GitHost,
    /// Whether the hub checkout has an `origin` remote to fetch from and push
    /// to. Always `true` for a GitHub project (its `origin` is GitHub; a
    /// missing one fails loudly at the step that needs it, as it always has).
    pub origin: bool,
}

impl GitHosting {
    /// A project on GitHub.
    pub const GITHUB: GitHosting = GitHosting { host: GitHost::Github, origin: true };

    /// Whether the project is on GitHub, so PRs, `gh` and CI apply.
    pub fn on_github(self) -> bool {
        self.host == GitHost::Github
    }

    /// Whether git work should fetch from and push to `origin`.
    pub fn has_origin(self) -> bool {
        self.origin
    }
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

/// Whether `project` is on GitHub, and whether its hub checkout has an
/// `origin`. See the module docs for the rules.
pub fn for_project(project: &Project) -> GitHosting {
    match hub_checkout(project) {
        Some(dir) => for_repo(project.git_host(), &dir),
        // No local machine: nothing to read, and every hub-side action
        // already refuses such a project, so keep the historical answer.
        None => match project.git_host() {
            Some(GitHost::Local) => GitHosting { host: GitHost::Local, origin: false },
            _ => GitHosting::GITHUB,
        },
    }
}

/// [`for_project`] for a repository at `repo` with the `git.host` setting
/// `setting` (`None` for auto).
pub fn for_repo(setting: Option<GitHost>, repo: &Path) -> GitHosting {
    if setting == Some(GitHost::Github) {
        return GitHosting::GITHUB;
    }
    let origin = origin_url(repo);
    match (setting, origin) {
        (Some(GitHost::Local), origin) => GitHosting {
            host: GitHost::Local,
            origin: matches!(origin, Origin::Url(_)),
        },
        (_, Origin::Unreadable) => GitHosting::GITHUB,
        (_, Origin::Missing) => GitHosting { host: GitHost::Local, origin: false },
        (_, Origin::Url(url)) if url_is_github(&url) => GitHosting::GITHUB,
        (_, Origin::Url(_)) => GitHosting { host: GitHost::Local, origin: true },
    }
}

/// What the hub checkout says about `origin`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Origin {
    /// git couldn't read the checkout (missing, not a repository).
    Unreadable,
    /// A repository with no `origin` remote.
    Missing,
    /// `origin`'s URL, after `insteadOf` rewrites.
    Url(String),
}

fn origin_url(repo: &Path) -> Origin {
    let git = |args: &[&str]| {
        shelbi_core::platform::command("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let Some(remotes) = git(&["remote"]) else {
        return Origin::Unreadable;
    };
    if !remotes.lines().any(|r| r.trim() == "origin") {
        return Origin::Missing;
    }
    match git(&["remote", "get-url", "origin"]) {
        Some(url) if !url.trim().is_empty() => Origin::Url(url.trim().to_string()),
        _ => Origin::Unreadable,
    }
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
/// else the URL's host, and `origin` itself for a path on disk or no remote.
pub fn origin_label(setting: Option<GitHost>, repo: &Path) -> String {
    let host = match origin_url(repo) {
        Origin::Url(url) if setting != Some(GitHost::Local) && url_is_github(&url) => return "GitHub".into(),
        Origin::Url(url) => url_host(&url).map(str::to_string),
        Origin::Missing | Origin::Unreadable => None,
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
            GitHosting { host: GitHost::Local, origin: false }
        );
    }

    #[test]
    fn an_origin_off_github_is_local_with_origin() {
        let dir = repo();
        let bare = Scratch::new();
        git(dir.path(), &["remote", "add", "origin", &bare.path().to_string_lossy()]);
        assert_eq!(
            for_repo(None, dir.path()),
            GitHosting { host: GitHost::Local, origin: true }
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
            GitHosting { host: GitHost::Local, origin: true }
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

    #[test]
    fn an_unreadable_checkout_keeps_github() {
        let dir = Scratch::new();
        let missing = dir.path().join("nope");
        assert_eq!(for_repo(None, &missing), GitHosting::GITHUB);
    }
}
