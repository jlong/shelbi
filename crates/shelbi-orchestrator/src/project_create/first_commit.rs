//! Initializing Git in a plain folder: what its first commit would hold
//! ([`read_first_commit`]), and making the repository with that commit
//! ([`init_with_first_commit`]).
//!
//! `git init` alone leaves a repository no workspace can be cut from: there
//! is no `main`, and an empty first commit would leave every workspace empty.
//! So the files already in the folder are committed. What may be in them is
//! the user's to say ([`shelbi_app::first_commit`]): a front end shows them
//! first, and [`ensure_agreed`] looks again before anything is written.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use shelbi_app::first_commit::{looks_secret, FirstCommit, Identity, LargeFile, TopEntry, LARGE_FILE_BYTES};
use shelbi_app::prereqs::{git_to_initialize, Platform};
use shelbi_core::platform::git_installed;
use shelbi_core::Host;

use super::{validate_root, RootValidation, ScaffoldReporter};

/// The first commit's message.
const MESSAGE: &str = "Initial commit";
/// How long listing a folder's files may take: a home folder or a disk's
/// root would take minutes, and nobody means to commit one.
const LIST_DEADLINE: Duration = Duration::from_secs(10);
/// How long [`count_files`] may take: a front end shows the count beside a
/// choice, and says it without a number when this runs out.
const COUNT_DEADLINE: Duration = Duration::from_secs(2);
/// How long adding and committing them may take (a hook, or a signing prompt
/// nobody answers).
const COMMIT_DEADLINE: Duration = Duration::from_secs(300);

/// What initializing Git in `root` would commit, read without changing it.
/// Git itself lists the files (through a repository in the temp folder), so
/// every ignore rule counts as it will for the commit. The error is for the
/// user. Runs git and reads every file's size: keep it off any UI thread.
pub fn read_first_commit(root: &Path) -> std::result::Result<FirstCommit, String> {
    if !git_installed() {
        return Err(git_to_initialize(Platform::current()));
    }
    read(root, LIST_DEADLINE).map_err(|e| format!("{e:#}"))
}

/// How many files initializing Git in `root` would commit, or `None` when
/// that can't be told quickly. Runs git: keep it off any UI thread that a
/// second's wait would hurt.
pub fn count_files(root: &Path) -> Option<usize> {
    if shelbi_core::platform::git_is_stub() {
        return None;
    }
    let listed = list(root, COUNT_DEADLINE).ok()?;
    // `path/` is a repository inside the folder, left out of the commit.
    Some(listed.split(|b| *b == 0).filter(|p| !p.is_empty() && !p.ends_with(b"/")).count())
}

/// The files Git would add in `root`, each ending in a NUL.
fn list(root: &Path, deadline: Duration) -> Result<Vec<u8>> {
    let scratch = Scratch::new()?;
    git(["init", "-q"].map(OsStr::new).into_iter().chain([scratch.0.as_os_str()]), COMMIT_DEADLINE)?;
    git_in(&scratch.0.join(".git"), root, &["ls-files", "-z", "--others", "--exclude-standard"], deadline)
        .map(|listed| listed.stdout)
        .map_err(|e| match e.downcast_ref::<std::io::Error>() {
        Some(io) if io.kind() == std::io::ErrorKind::TimedOut => anyhow!(
            "{} has too many files to look through. Choose a smaller folder, or add a .gitignore that leaves out what \
             shouldn't be committed.",
            root.display()
        ),
        _ => e,
    })
}

fn read(root: &Path, deadline: Duration) -> Result<FirstCommit> {
    let listed = list(root, deadline)?;
    let mut found = FirstCommit {
        gitignore: root.join(".gitignore").is_file(),
        identity: identity(root),
        ..FirstCommit::default()
    };
    let mut folders: BTreeMap<String, usize> = BTreeMap::new();
    let mut loose = Vec::new();
    for raw in listed.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        let path = String::from_utf8_lossy(raw).into_owned();
        // Git lists a repository inside the folder as one entry, `path/`.
        if let Some(repo) = path.strip_suffix('/') {
            found.nested.push(repo.to_string());
            continue;
        }
        found.files += 1;
        match path.split_once('/') {
            Some((folder, _)) => *folders.entry(folder.to_string()).or_default() += 1,
            None => loose.push(path.clone()),
        }
        let on_disk = root.join(&path);
        if looks_secret(&path) && !is_keynote(&path, &on_disk) {
            found.secrets.push(path.clone());
        }
        let bytes = std::fs::symlink_metadata(&on_disk).map(|m| m.len()).unwrap_or(0);
        if bytes > LARGE_FILE_BYTES {
            found.large.push(LargeFile { path, bytes });
        }
    }
    found.large.sort_by_key(|l| std::cmp::Reverse(l.bytes));
    found.top = folders.into_iter().map(|(name, n)| TopEntry { name, files: Some(n) }).collect();
    found.top.sort_by_key(|e| std::cmp::Reverse(e.files));
    found.top.extend(loose.into_iter().map(|name| TopEntry { name, files: None }));
    Ok(found)
}

/// A Keynote presentation shares its `.key` extension with private keys, and
/// is a zip file.
fn is_keynote(path: &str, on_disk: &Path) -> bool {
    use std::io::Read;
    let mut head = [0u8; 2];
    path.to_ascii_lowercase().ends_with(".key")
        && std::fs::File::open(on_disk).and_then(|mut f| f.read_exact(&mut head)).is_ok()
        && &head == b"PK"
}

/// Whether Git has a name and an email to commit with in `root`, from its
/// config or the environment. A guess from the user and host names, which
/// Git would otherwise make, doesn't count.
fn identity(root: &Path) -> Identity {
    let run = |args: &[&str]| {
        let argv = [OsStr::new("-C"), root.as_os_str()].into_iter().chain(args.iter().map(OsStr::new));
        git(argv, LIST_DEADLINE).ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    let known = |who: &str| run(&["-c", "user.useConfigOnly=true", "var", who]).is_some();
    if known("GIT_AUTHOR_IDENT") && known("GIT_COMMITTER_IDENT") {
        return Identity::default();
    }
    // An identity set per folder (`includeIf "gitdir:…"`) only applies once
    // the repository is there: the commit itself finds out.
    if !root.join(".git").exists() && run(&["config", "--get-regexp", r"^includeif\."]).is_some() {
        return Identity::default();
    }
    let missing = |key: &str| run(&["config", "--get", key]).is_none_or(|v| v.is_empty());
    let (name_missing, email_missing) = (missing("user.name"), missing("user.email"));
    // Set, yet Git won't use them: say how to set both.
    let neither = !name_missing && !email_missing;
    Identity { name_missing: name_missing || neither, email_missing: email_missing || neither }
}

/// `root` isn't a Git repository yet, or is one with no commit (an earlier
/// attempt stopped between the two).
fn needs_first_commit(root: &Path) -> bool {
    let git_dir = root.join(".git");
    match validate_root(root) {
        RootValidation::NotGitRepo => true,
        RootValidation::Ok => {
            git_dir.is_dir() && git_in(&git_dir, root, &["rev-parse", "--verify", "--quiet", "HEAD"], LIST_DEADLINE).is_err()
        }
        _ => false,
    }
}

/// Refuse, before anything is written, a first commit that can't be made or
/// that holds a flagged file `agreed` doesn't name (nobody was asked, or it
/// appeared since).
pub(super) fn ensure_agreed(root: &Path, agreed: &[String]) -> std::result::Result<(), String> {
    if !needs_first_commit(root) {
        return Ok(());
    }
    let found = read_first_commit(root)?;
    if let Some(why) = found.identity.problem() {
        return Err(why);
    }
    let unasked: Vec<String> = found.flagged().into_iter().filter(|p| !agreed.contains(p)).collect();
    if unasked.is_empty() {
        Ok(())
    } else {
        Err(refusal(&unasked))
    }
}

/// Why `files` stop the first commit, and what to do.
pub fn refusal(files: &[String]) -> String {
    const SHOWN: usize = 10;
    let mut lines = vec!["Git wasn't initialized: these files look like secrets or are over 50 MB.".to_string()];
    lines.extend(files.iter().take(SHOWN).map(|f| format!("  {f}")));
    if files.len() > SHOWN {
        lines.push(format!("  and {} more", files.len() - SHOWN));
    }
    lines.push("Add them to a .gitignore, or commit the folder yourself, then try again.".into());
    lines.join("\n")
}

/// Initialize a Git repository at `root` on `branch` and commit the files
/// already there (an empty folder gets an empty commit, so there is a branch
/// to work from). A repository with commits is left as it is; one without
/// (an earlier attempt that was stopped here) gets its commit. When the
/// commit fails, the repository this call made is removed again.
pub(super) fn init_with_first_commit(root: &Path, branch: &str, out: &mut dyn ScaffoldReporter) -> Result<()> {
    if !needs_first_commit(root) {
        return Ok(());
    }
    let git_dir = root.join(".git");
    let fresh = validate_root(root) == RootValidation::NotGitRepo;
    if fresh {
        let output = shelbi_core::platform::command("git")
            .args(["init", "-b", branch])
            .current_dir(root)
            .output()
            .with_context(|| format!("running git init in {}", root.display()))?;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
            bail!("git init failed in {}: {detail}", root.display());
        }
    }
    let files = match commit_everything(root, &git_dir, out) {
        Ok(files) => files,
        Err(e) => {
            if fresh {
                // Nothing but this call's own `git init` is in it.
                let _ = std::fs::remove_dir_all(&git_dir);
            }
            return Err(e);
        }
    };
    out.note(&format!("✓ initialized a Git repository in {} on {branch}", root.display()));
    out.note(&match files {
        0 => "✓ made an empty first commit (the folder has no files yet)".to_string(),
        1 => "✓ committed the 1 file already there".to_string(),
        n => format!("✓ committed the {n} files already there"),
    });
    Ok(())
}

/// Commit everything in `root` that isn't ignored, leaving out repositories
/// of their own (Git would record a link to one, which checks out as an
/// empty folder). Returns how many files.
fn commit_everything(root: &Path, git_dir: &Path, out: &mut dyn ScaffoldReporter) -> Result<usize> {
    let found = read(root, COMMIT_DEADLINE)?;
    if let Some(why) = found.identity.problem() {
        bail!(why);
    }
    if found.files > 0 {
        let mut add: Vec<String> = ["add", "-A", "--", "."].map(String::from).to_vec();
        add.extend(found.nested.iter().map(|p| format!(":(exclude,literal){p}")));
        let add: Vec<&str> = add.iter().map(String::as_str).collect();
        git_in(git_dir, root, &add, COMMIT_DEADLINE).context("adding the folder's files to Git")?;
    }
    for repo in &found.nested {
        out.warn(&format!("{repo}/ is a Git repository of its own, so it was left out of the first commit."));
    }
    git_in(
        git_dir,
        root,
        &["-c", "user.useConfigOnly=true", "commit", "-q", "--allow-empty", "-m", MESSAGE],
        COMMIT_DEADLINE,
    )
    .context("making the first commit")?;
    Ok(found.files)
}

/// Run git on `root` with the repository `git_dir`, whatever repository the
/// environment names (a hook's `GIT_DIR`).
fn git_in(git_dir: &Path, root: &Path, args: &[&str], deadline: Duration) -> Result<Output> {
    let argv = [
        OsStr::new("-C"),
        root.as_os_str(),
        OsStr::new("--git-dir"),
        git_dir.as_os_str(),
        OsStr::new("--work-tree"),
        root.as_os_str(),
    ];
    git(argv.into_iter().chain(args.iter().map(OsStr::new)), deadline)
}

/// Run git with no terminal to ask at, killed at `deadline`. A failure
/// carries what git said.
fn git<'a>(args: impl IntoIterator<Item = &'a OsStr>, deadline: Duration) -> Result<Output> {
    let argv = std::iter::once(OsStr::new("git")).chain(args);
    let output = shelbi_ssh::run_with_deadline(&Host::Local, argv, deadline)?;
    if !output.status.success() {
        let said = [&output.stderr, &output.stdout]
            .map(|b| String::from_utf8_lossy(b).trim().to_string())
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or_else(|| format!("git failed ({})", output.status));
        bail!(said);
    }
    Ok(output)
}

/// A temp folder, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("shelbi-first-commit-{}-{}-{n}", std::process::id(), since.as_nanos()));
        // Fails on one that's already there, so it's always ours to remove.
        std::fs::create_dir(&dir).with_context(|| format!("creating {}", dir.display()))?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The rest is in `tests/first_commit.rs`, a process of its own: it sets
    // Git's config through the environment.
    #[test]
    fn a_folder_that_takes_too_long_to_list_says_so() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("README.md"), "hi\n").unwrap();
        let err = read(dir.path(), Duration::ZERO).unwrap_err();
        assert!(err.to_string().contains("too many files"), "{err:#}");
    }
}
