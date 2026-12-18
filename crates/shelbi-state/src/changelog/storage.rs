//! Where a project's changelog entries are stored, as its `changelog:` block
//! ([`shelbi_core::changelog`]) says.
//!
//! - **`state`**: `~/.shelbi/projects/<name>/changelog/`, this machine only
//!   (every changelog's place before the block existed).
//! - **`branch`** and **`folder`**: a git worktree the hub keeps and syncs,
//!   at `~/.shelbi/projects/<name>/changelog-git/<branch>/` (one per branch,
//!   so switching between them never finds the wrong branch checked out).
//!   The entries are the worktree's root in `branch` mode, its repo folder in
//!   `folder` mode. Anything written there (by [`super::add_entry`], or an
//!   attachment) is committed and pushed by the hub's changelog service,
//!   which notices the write on its own.
//!
//! A project with no block has no changelog ([`Storage::NotSetUp`]) unless
//! its state folder already holds entries: that one keeps using it, as
//! `state`, until the setting is changed. Nothing here moves entries; that's
//! [`copy_entries`] and [`remove_entries`], which only a setting change the
//! user asked for runs.

use std::fs;
use std::path::{Path, PathBuf};

use shelbi_core::{ChangelogConfig, ChangelogSource, Error, Result};

use super::attachments::ASSETS_DIR;
use super::CHANGELOG_DIR;
use crate::{ensure_dir, project_dir};

/// The folder under a project's state root holding the git modes' worktrees,
/// one per branch.
pub const WORKTREES_DIR: &str = "changelog-git";

/// The words a not-set-up changelog is refused with.
pub fn not_set_up_message(project: &str) -> String {
    format!(
        "project `{project}` has no changelog yet; `shelbi changelog init` sets one up (on the orphan branch {} \
         unless told otherwise)",
        shelbi_core::changelog::DEFAULT_CHANGELOG_BRANCH
    )
}

/// Where a project's changelog lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Storage {
    /// No `changelog:` block and no entries: nothing until it's set up.
    NotSetUp,
    /// The state folder. `configured` is whether the block says so; without
    /// it the project counts as `state` because the folder has entries.
    State { dir: PathBuf, configured: bool },
    /// A git worktree the hub keeps: `branch` or `folder` mode.
    Git {
        config: ChangelogConfig,
        worktree: PathBuf,
        /// The entries' folder: the worktree, or its repo folder.
        dir: PathBuf,
    },
}

impl Storage {
    /// The folder the entries are read from and written to. A changelog
    /// that isn't set up reads from the (empty) state folder.
    pub fn dir(&self, project: &str) -> Result<PathBuf> {
        match self {
            Storage::NotSetUp => state_dir(project),
            Storage::State { dir, .. } | Storage::Git { dir, .. } => Ok(dir.clone()),
        }
    }

    /// The config in effect: the block, `state` for a project that counts
    /// as state, `None` when there's no changelog.
    pub fn config(&self) -> Option<ChangelogConfig> {
        match self {
            Storage::NotSetUp => None,
            Storage::State { .. } => Some(ChangelogConfig::state()),
            Storage::Git { config, .. } => Some(config.clone()),
        }
    }

    pub fn is_set_up(&self) -> bool {
        !matches!(self, Storage::NotSetUp)
    }

    /// A git mode whose worktree the hub hasn't checked out yet.
    pub fn needs_checkout(&self) -> bool {
        matches!(self, Storage::Git { worktree, .. } if !worktree.join(".git").exists())
    }
}

/// `~/.shelbi/projects/<name>/changelog/`: the `state` mode's folder.
pub fn state_dir(project: &str) -> Result<PathBuf> {
    Ok(project_dir(project)?.join(CHANGELOG_DIR))
}

/// The worktree a git-mode `config` is checked out at, `None` in `state`
/// mode.
pub fn worktree_dir(project: &str, config: &ChangelogConfig) -> Result<Option<PathBuf>> {
    let Some(branch) = config.worktree_branch() else {
        return Ok(None);
    };
    let mut dir = project_dir(project)?.join(WORKTREES_DIR);
    for part in branch.split('/').filter(|p| !p.is_empty()) {
        dir.push(part);
    }
    Ok(Some(dir))
}

/// Where `project`'s changelog lives, from its project YAML. A project
/// whose YAML can't be read is taken as having no block.
pub fn storage(project: &str) -> Result<Storage> {
    let block = crate::load_project(project).ok().and_then(|p| p.changelog);
    storage_for(project, block.as_ref())
}

/// [`storage`] with the project's `changelog:` block already read.
pub fn storage_for(project: &str, block: Option<&ChangelogConfig>) -> Result<Storage> {
    let Some(config) = block else {
        let dir = state_dir(project)?;
        return Ok(if count_entries(&dir) > 0 {
            Storage::State { dir, configured: false }
        } else {
            Storage::NotSetUp
        });
    };
    match config.source {
        ChangelogSource::State => Ok(Storage::State {
            dir: state_dir(project)?,
            configured: true,
        }),
        ChangelogSource::Branch | ChangelogSource::Folder => {
            let worktree = worktree_dir(project, config)?.expect("a git source has a worktree");
            let dir = match config.folder() {
                Some(folder) => folder.split('/').filter(|p| !p.is_empty()).fold(worktree.clone(), |d, p| d.join(p)),
                None => worktree.clone(),
            };
            Ok(Storage::Git {
                config: config.clone(),
                worktree,
                dir,
            })
        }
    }
}

/// [`storage`], refusing a changelog that isn't set up (with
/// [`not_set_up_message`]) or whose branch the hub hasn't checked out yet:
/// what a write checks first.
pub fn writable_storage(project: &str) -> Result<Storage> {
    let storage = storage(project)?;
    if !storage.is_set_up() {
        return Err(Error::Other(not_set_up_message(project)));
    }
    if storage.needs_checkout() {
        let place = storage.config().map(|c| c.describe()).unwrap_or_default();
        return Err(Error::Other(format!(
            "the changelog on {place} isn't checked out on this machine yet; `shelbi changelog init` sets it up"
        )));
    }
    Ok(storage)
}

/// How many entries `dir` holds (not its README, its assets or anything
/// else). A missing folder holds none.
pub fn count_entries(dir: &Path) -> usize {
    entry_files(dir).len()
}

/// The entry files directly in `dir`, sorted by name.
fn entry_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && super::entry_id(p).is_some())
        .collect();
    files.sort();
    files
}

/// What [`copy_entries`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Copied {
    /// Entries now in the destination (copied, or already there with the
    /// same bytes).
    pub entries: usize,
    /// Attachment files copied.
    pub files: usize,
}

/// Copy every entry in `from` and its attachments (`assets/`) into `to`,
/// keeping their names, so their ids and attachment paths stay the same. An
/// entry already in `to` with the same bytes counts as copied; one with
/// other bytes under the same name refuses the whole copy before anything is
/// written, so the two never mix. Nothing in `from` is touched.
pub fn copy_entries(from: &Path, to: &Path) -> Result<Copied> {
    let entries = entry_files(from);
    for src in &entries {
        let dst = to.join(src.file_name().expect("an entry file has a name"));
        if dst.exists() && fs::read(&dst).ok() != fs::read(src).ok() {
            return Err(Error::Other(format!(
                "{} already has a different entry named {}; move one of them aside first",
                to.display(),
                dst.file_name().unwrap_or_default().to_string_lossy()
            )));
        }
    }
    ensure_dir(to)?;
    let mut copied = Copied::default();
    for src in &entries {
        let dst = to.join(src.file_name().expect("an entry file has a name"));
        if !dst.exists() {
            fs::copy(src, &dst).map_err(|e| crate::annotate_io_error(&dst, e))?;
        }
        copied.entries += 1;
    }
    copied.files = copy_tree(&from.join(ASSETS_DIR), &to.join(ASSETS_DIR))?;
    Ok(copied)
}

/// Copy the files under `from` into `to`, recursively, leaving a file that's
/// already there alone. Answers how many files it copied.
fn copy_tree(from: &Path, to: &Path) -> Result<usize> {
    let Ok(rd) = fs::read_dir(from) else {
        return Ok(0);
    };
    let mut n = 0;
    for entry in rd.flatten() {
        let path = entry.path();
        let dst = to.join(entry.file_name());
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            n += copy_tree(&path, &dst)?;
        } else if kind.is_file() {
            if !dst.exists() {
                ensure_dir(to)?;
                fs::copy(&path, &dst).map_err(|e| crate::annotate_io_error(&dst, e))?;
            }
            n += 1;
        }
    }
    Ok(n)
}

/// Remove every entry in `dir` and its `assets/`, after they were copied
/// elsewhere ([`copy_entries`]). Anything else there (a README) stays.
pub fn remove_entries(dir: &Path) -> Result<usize> {
    let entries = entry_files(dir);
    for path in &entries {
        fs::remove_file(path).map_err(|e| crate::annotate_io_error(path, e))?;
    }
    let assets = dir.join(ASSETS_DIR);
    if assets.exists() {
        fs::remove_dir_all(&assets).map_err(|e| crate::annotate_io_error(&assets, e))?;
    }
    Ok(entries.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "shelbi-changelog-storage-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    /// Run `f` under a fresh `SHELBI_HOME`.
    fn with_home(f: impl FnOnce(&Path)) {
        let _g = crate::test_lock::LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = scratch();
        std::env::set_var("SHELBI_HOME", &home);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&home)));
        std::env::remove_var("SHELBI_HOME");
        let _ = fs::remove_dir_all(&home);
        if let Err(e) = result {
            std::panic::resume_unwind(e);
        }
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn no_block_and_no_entries_is_not_set_up_and_entries_make_it_state() {
        with_home(|_| {
        assert_eq!(storage_for("p", None).unwrap(), Storage::NotSetUp);
        let dir = state_dir("p").unwrap();
        // A README or a stray file isn't an entry.
        write(&dir.join("README.md"), "# hi\n");
        assert_eq!(storage_for("p", None).unwrap(), Storage::NotSetUp);
        write(&dir.join("2026-01-01-000000-a.md"), "---\n---\n");
        assert_eq!(
            storage_for("p", None).unwrap(),
            Storage::State {
                dir: dir.clone(),
                configured: false
            }
        );
        assert_eq!(storage_for("p", None).unwrap().config(), Some(ChangelogConfig::state()));
        });
    }

    #[test]
    fn git_modes_live_in_a_worktree_per_branch() {
        with_home(|_| {
        let root = project_dir("p").unwrap().join(WORKTREES_DIR);
        let branch = storage_for("p", Some(&ChangelogConfig::default())).unwrap();
        let Storage::Git { worktree, dir, .. } = &branch else {
            panic!("{branch:?}")
        };
        assert_eq!(worktree, &root.join("docs").join("changelog"));
        assert_eq!(dir, worktree);
        assert!(branch.needs_checkout());
        let folder = ChangelogConfig {
            source: ChangelogSource::Folder,
            path: Some("notes/shipped/".into()),
            branch: None,
        };
        let Storage::Git { worktree, dir, .. } = storage_for("p", Some(&folder)).unwrap() else {
            panic!()
        };
        assert_eq!(worktree, root.join("shelbi").join("changelog"));
        assert_eq!(dir, worktree.join("notes").join("shipped"));
        let state = storage_for("p", Some(&ChangelogConfig::state())).unwrap();
        assert_eq!(
            state,
            Storage::State {
                dir: state_dir("p").unwrap(),
                configured: true
            }
        );
        });
    }

    #[test]
    fn copying_keeps_names_and_assets_and_removing_leaves_the_readme() {
        let tmp = scratch();
        let (from, to) = (tmp.join("from"), tmp.join("to"));
        write(&from.join("2026-01-01-000000-a.md"), "a");
        write(&from.join("2026-01-02-000000-b.md"), "b");
        write(&from.join("assets/2026-01-01-000000-a/shot.png"), "png");
        write(&from.join("README.md"), "readme");
        write(&to.join("2026-01-01-000000-a.md"), "a");
        let copied = copy_entries(&from, &to).unwrap();
        assert_eq!(copied, Copied { entries: 2, files: 1 });
        assert_eq!(fs::read_to_string(to.join("2026-01-02-000000-b.md")).unwrap(), "b");
        assert_eq!(fs::read_to_string(to.join("assets/2026-01-01-000000-a/shot.png")).unwrap(), "png");
        assert!(!to.join("README.md").exists());
        assert_eq!(remove_entries(&from).unwrap(), 2);
        assert_eq!(count_entries(&from), 0);
        assert!(from.join("README.md").exists() && !from.join("assets").exists());
    }

    #[test]
    fn a_different_entry_under_the_same_name_refuses_the_copy() {
        let tmp = scratch();
        let (from, to) = (tmp.join("from"), tmp.join("to"));
        write(&from.join("2026-01-01-000000-a.md"), "a");
        write(&from.join("2026-01-02-000000-b.md"), "b");
        write(&to.join("2026-01-02-000000-b.md"), "other");
        let err = copy_entries(&from, &to).unwrap_err().to_string();
        assert!(err.contains("2026-01-02-000000-b.md"), "{err}");
        assert!(!to.join("2026-01-01-000000-a.md").exists(), "nothing is written");
    }
}
