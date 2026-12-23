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
//! Saved on the hub, per issue, at `<project>/folder-listings/<issue>/`:
//! `start.json`, `handoff.json`, and `changes.json`, what differs between the
//! two ([`FolderChanges`]), worked out once at the handoff so a sidebar row or a
//! review never reads two whole listings. [`begin`] and [`finish`] keep them.

use std::collections::{BTreeMap, BTreeSet};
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

/// The most changed files [`FolderChanges`] names. A build or an unpacked
/// archive can change thousands, which nobody reviews by name; the rest are
/// counted.
pub const MAX_NAMED_CHANGES: usize = 500;

const DIR: &str = "folder-listings";
const CHANGES_FILE: &str = "changes.json";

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
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

/// One file that differs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub path: String,
    pub kind: ChangeKind,
}

/// What an issue's review shows of the folder: the files that differ between
/// its start and its latest handoff.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FolderChanges {
    /// How many files differ.
    pub total: usize,
    /// The first [`MAX_NAMED_CHANGES`] of them, by path.
    pub files: Vec<Change>,
    /// The folder had more than [`MAX_FILES`] files at one end, so nothing
    /// could be compared.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub gave_up: bool,
}

impl FolderChanges {
    /// What differs from `before` to `after`.
    pub fn between(before: &Listing, after: &Listing) -> FolderChanges {
        let mut files = changes(before, after);
        let total = files.len();
        files.truncate(MAX_NAMED_CHANGES);
        FolderChanges { total, files, gave_up: before.gave_up || after.gave_up }
    }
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

/// `start` for the next round of an issue that was handed off at `handoff` and
/// starts again with the folder as it is `now`: what others changed while it was
/// away (the user, or another issue in the same folder) moves into the start, so
/// it isn't listed as this issue's. A file this issue had already changed keeps
/// its entry, so every round's changes stay listed.
fn next_round(mut start: Listing, handoff: &Listing, now: &Listing) -> Listing {
    if start.gave_up {
        return start;
    }
    let own: BTreeSet<String> = changes(&start, handoff).into_iter().map(|c| c.path).collect();
    for Change { path, .. } in changes(handoff, now) {
        if own.contains(&path) {
            continue;
        }
        match now.files.get(&path) {
            Some(entry) => {
                start.files.insert(path, entry.clone());
            }
            None => {
                start.files.remove(&path);
            }
        }
    }
    start
}

/// `issue` starts in the folder, which `scan` lists when that's needed. Its
/// first start is kept through a restart, and through a bounce as
/// [`next_round`] says. The last handoff's listing goes: it is what tells a
/// new round from a restart in the middle of one.
pub fn begin(project: &str, issue: &str, scan: impl FnOnce() -> Listing) -> Result<()> {
    // One that can't be read is taken again, like one that isn't there.
    let start = load(project, issue, Moment::Start).ok().flatten();
    let handoff = load(project, issue, Moment::Handoff).ok().flatten();
    match (start, handoff) {
        (Some(_), None) => return Ok(()),
        (Some(start), Some(handoff)) => save(project, issue, Moment::Start, &next_round(start, &handoff, &scan()))?,
        (None, _) => save(project, issue, Moment::Start, &scan())?,
    }
    for name in [Moment::Handoff.file(), CHANGES_FILE] {
        match std::fs::remove_file(file(project, issue, name)?) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(shelbi_core::Error::Io(e)),
            _ => {}
        }
    }
    Ok(())
}

/// `issue` is handed off with the folder as `scan` lists it: save that and what
/// changed since the start. Nothing for an issue that never started in the
/// folder.
pub fn finish(project: &str, issue: &str, scan: impl FnOnce() -> Listing) -> Result<()> {
    let Some(start) = load(project, issue, Moment::Start)? else {
        return Ok(());
    };
    let now = scan();
    save(project, issue, Moment::Handoff, &now)?;
    write(&file(project, issue, CHANGES_FILE)?, &FolderChanges::between(&start, &now))
}

/// What `issue` had changed at its latest handoff, if it was handed off from
/// the folder.
pub fn load_changes(project: &str, issue: &str) -> Result<Option<FolderChanges>> {
    read(&file(project, issue, CHANGES_FILE)?)
}

fn file(project: &str, issue: &str, name: &str) -> Result<PathBuf> {
    crate::validate_task_id(issue)?;
    Ok(crate::project_dir(project)?.join(DIR).join(issue).join(name))
}

/// Save `listing` as `issue`'s listing at `moment`, replacing any before it.
fn save(project: &str, issue: &str, moment: Moment, listing: &Listing) -> Result<()> {
    write(&file(project, issue, moment.file())?, listing)
}

/// `issue`'s listing at `moment`, if one was saved.
pub fn load(project: &str, issue: &str, moment: Moment) -> Result<Option<Listing>> {
    read(&file(project, issue, moment.file())?)
}

fn write(path: &Path, value: &impl Serialize) -> Result<()> {
    if let Some(dir) = path.parent() {
        crate::ensure_dir(dir)?;
    }
    let body = serde_json::to_vec(value).map_err(|e| shelbi_core::Error::Other(e.to_string()))?;
    crate::atomic_write(path, &body)
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match std::fs::read(path) {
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

    /// A listing of `files`, each `(path, its version)`.
    fn listing(files: &[(&str, i64)]) -> Listing {
        Listing {
            taken_at: Utc::now(),
            files: files.iter().map(|(p, v)| (p.to_string(), Entry { size: 1, modified_ns: *v })).collect(),
            gave_up: false,
        }
    }

    fn letters(c: &FolderChanges) -> Vec<(&str, ChangeKind)> {
        c.files.iter().map(|c| (c.path.as_str(), c.kind)).collect()
    }

    #[test]
    fn a_long_list_names_the_first_files_and_counts_them_all() {
        let after = Listing {
            files: (0..MAX_NAMED_CHANGES + 7).map(|n| (format!("f{n:05}"), Entry { size: 1, modified_ns: 1 })).collect(),
            ..listing(&[])
        };
        let c = FolderChanges::between(&listing(&[]), &after);
        assert_eq!((c.total, c.files.len(), c.gave_up), (MAX_NAMED_CHANGES + 7, MAX_NAMED_CHANGES, false));
        assert_eq!(c.files[0].path, "f00000");
        let gave_up = Listing { gave_up: true, ..listing(&[]) };
        assert_eq!(
            FolderChanges::between(&listing(&[("a", 1)]), &gave_up),
            FolderChanges { gave_up: true, ..Default::default() }
        );
    }

    #[test]
    fn a_bounced_issue_keeps_its_changes_and_takes_nobody_elses() {
        let _lock = crate::test_lock::LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = Tmp::new("rounds");
        std::env::set_var("SHELBI_HOME", tmp.path());
        let never = || -> Listing { panic!("not listed again") };

        // Handed off without ever starting in the folder: nothing to compare.
        finish("p", "t", never).unwrap();
        assert_eq!(load_changes("p", "t").unwrap(), None);

        begin("p", "t", || listing(&[("edited", 1), ("gone", 1), ("other", 1), ("kept", 1)])).unwrap();
        // A restart in the middle of the round keeps the first start.
        begin("p", "t", never).unwrap();
        finish("p", "t", || listing(&[("edited", 2), ("other", 1), ("kept", 1)])).unwrap();
        let first = load_changes("p", "t").unwrap().unwrap();
        assert_eq!(letters(&first), [("edited", ChangeKind::Modified), ("gone", ChangeKind::Deleted)]);

        // While it was in review, others edited, added and deleted files, and
        // edited one of its own.
        begin("p", "t", || listing(&[("edited", 3), ("other", 9), ("theirs", 9)])).unwrap();
        assert_eq!(load_changes("p", "t").unwrap(), None, "the last round's list goes when a new one starts");
        begin("p", "t", never).unwrap();
        finish("p", "t", || listing(&[("edited", 3), ("other", 9), ("theirs", 10), ("new", 10)])).unwrap();
        let second = load_changes("p", "t").unwrap().unwrap();
        assert_eq!(
            letters(&second),
            [
                ("edited", ChangeKind::Modified),
                ("gone", ChangeKind::Deleted),
                ("new", ChangeKind::Added),
                ("theirs", ChangeKind::Modified),
            ]
        );
        std::env::remove_var("SHELBI_HOME");
    }
}
