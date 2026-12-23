//! What a No Git project's folder held when an issue started and when it was
//! handed off: every file's path, size and modified time. There is no Git to
//! ask what an issue changed, so the review compares the two.
//!
//! A listing skips Shelbi's `.shelbi/`, `.git/`, and folders that hold
//! installed or built files (`node_modules/` and the like), and gives up on a
//! folder with more than [`MAX_FILES`] files, saying so instead of listing
//! part of it. The user's own edits in the meantime are listed too: nothing
//! can tell them apart.
//!
//! Saved on the hub, per issue, at `<project>/folder-listings/<issue>/`
//! (`start.json` and `handoff.json`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use shelbi_core::Result;

/// The most files a listing holds; a folder with more isn't listed.
pub const MAX_FILES: usize = 50_000;

/// Folders never listed, wherever they are: Shelbi's, Git's, and the ones
/// that hold installed or built files rather than the user's own.
pub const SKIPPED_DIRS: &[&str] = &[
    ".shelbi",
    ".git",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    "target",
    ".next",
    ".cache",
];

const DIR: &str = "folder-listings";

/// One file in a listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub size: u64,
    /// Nanoseconds since the Unix epoch; `0` when the system didn't say.
    pub modified_ns: i64,
}

/// The folder's files at one moment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing {
    pub taken_at: DateTime<Utc>,
    /// Each file by its path from the folder, with `/` between names.
    pub files: BTreeMap<String, Entry>,
    /// The folder had more than [`MAX_FILES`] files, so `files` is empty.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gave_up: bool,
}

/// When a listing was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moment {
    /// The issue first started in the folder.
    Start,
    /// Its latest handoff.
    Handoff,
}

impl Moment {
    fn file(self) -> &'static str {
        match self {
            Moment::Start => "start.json",
            Moment::Handoff => "handoff.json",
        }
    }
}

/// How a file differs between two listings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

/// One file that differs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    pub kind: ChangeKind,
}

/// List `folder`, skipping [`SKIPPED_DIRS`] and every path `skip` says to
/// (Shelbi's own additions to the folder, which the caller knows). Symbolic
/// links are listed, never followed. A file that can't be read is left out.
pub fn scan(folder: &Path, skip: &dyn Fn(&str) -> bool) -> Listing {
    let mut files = BTreeMap::new();
    let mut stack: Vec<PathBuf> = vec![PathBuf::new()];
    let mut gave_up = false;
    'walk: while let Some(rel_dir) = stack.pop() {
        let Ok(read) = std::fs::read_dir(folder.join(&rel_dir)) else {
            continue;
        };
        for entry in read.flatten() {
            let name = entry.file_name();
            let rel = rel_dir.join(&name);
            let shown = rel.to_string_lossy().replace('\\', "/");
            let Ok(meta) = entry.path().symlink_metadata() else {
                continue;
            };
            if meta.is_dir() {
                let skipped = name.to_str().is_some_and(|n| SKIPPED_DIRS.contains(&n));
                if !skipped && !skip(&shown) {
                    stack.push(rel);
                }
                continue;
            }
            if skip(&shown) {
                continue;
            }
            if files.len() == MAX_FILES {
                gave_up = true;
                break 'walk;
            }
            let modified_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .and_then(|d| i64::try_from(d.as_nanos()).ok())
                .unwrap_or(0);
            files.insert(shown, Entry { size: meta.len(), modified_ns });
        }
    }
    if gave_up {
        files.clear();
    }
    Listing { taken_at: Utc::now(), files, gave_up }
}

/// What differs from `before` to `after`, by path. Nothing when either gave
/// up.
pub fn changes(before: &Listing, after: &Listing) -> Vec<Change> {
    if before.gave_up || after.gave_up {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (path, now) in &after.files {
        match before.files.get(path) {
            None => out.push(Change { path: path.clone(), kind: ChangeKind::Added }),
            Some(then) if then != now => out.push(Change { path: path.clone(), kind: ChangeKind::Modified }),
            Some(_) => {}
        }
    }
    for path in before.files.keys().filter(|p| !after.files.contains_key(*p)) {
        out.push(Change { path: path.clone(), kind: ChangeKind::Deleted });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

fn path(project: &str, issue: &str, moment: Moment) -> Result<PathBuf> {
    crate::validate_task_id(issue)?;
    Ok(crate::project_dir(project)?.join(DIR).join(issue).join(moment.file()))
}

/// Save `listing` as `issue`'s listing at `moment`, replacing any before it.
pub fn save(project: &str, issue: &str, moment: Moment, listing: &Listing) -> Result<()> {
    let path = path(project, issue, moment)?;
    if let Some(dir) = path.parent() {
        crate::ensure_dir(dir)?;
    }
    let body = serde_json::to_vec(listing).map_err(|e| shelbi_core::Error::Other(e.to_string()))?;
    crate::atomic_write(&path, &body)
}

/// `issue`'s listing at `moment`, if one was saved.
pub fn load(project: &str, issue: &str, moment: Moment) -> Result<Option<Listing>> {
    let path = path(project, issue, moment)?;
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| shelbi_core::Error::Other(format!("{}: {e}", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(shelbi_core::Error::Io(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory of this test's own, removed when it's dropped.
    struct Tmp(PathBuf);
    impl Tmp {
        fn new(tag: &str) -> Tmp {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let dir = std::env::temp_dir().join(format!("shelbi-listing-{tag}-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Tmp(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write(dir: &Path, rel: &str, body: &str) {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn a_listing_skips_shelbis_and_built_folders_and_what_the_caller_says() {
        let tmp = Tmp::new("skips");
        let dir = tmp.path();
        write(dir, "notes/a.md", "a");
        write(dir, ".shelbi/wt/dev/.shelbi/shelbi-ready", "t");
        write(dir, "web/node_modules/x/index.js", "x");
        write(dir, ".claude/settings.local.json", "{}");
        let listing = scan(dir, &|p| p == ".claude/settings.local.json");
        assert_eq!(listing.files.keys().collect::<Vec<_>>(), ["notes/a.md"]);
        assert_eq!(listing.files["notes/a.md"].size, 1);
        assert!(!listing.gave_up);
    }

    #[test]
    fn changes_are_added_modified_and_deleted_by_path() {
        let tmp = Tmp::new("changes");
        let dir = tmp.path();
        write(dir, "keep.md", "same");
        write(dir, "edit.md", "one");
        write(dir, "gone.md", "bye");
        let before = scan(dir, &|_| false);
        write(dir, "edit.md", "two, longer");
        std::fs::remove_file(dir.join("gone.md")).unwrap();
        write(dir, "new/added.md", "hi");
        let after = scan(dir, &|_| false);
        let diff = changes(&before, &after);
        let got: Vec<(&str, ChangeKind)> = diff.iter().map(|c| (c.path.as_str(), c.kind)).collect();
        assert_eq!(
            got,
            [("edit.md", ChangeKind::Modified), ("gone.md", ChangeKind::Deleted), ("new/added.md", ChangeKind::Added)]
        );
    }

    #[test]
    fn a_listing_that_gave_up_shows_no_changes() {
        let empty = Listing { taken_at: Utc::now(), files: BTreeMap::new(), gave_up: true };
        let one = Listing {
            taken_at: Utc::now(),
            files: [("a".to_string(), Entry { size: 1, modified_ns: 1 })].into_iter().collect(),
            gave_up: false,
        };
        assert!(changes(&empty, &one).is_empty());
    }
}
