//! What Shelbi adds to a No Git project's folder, so it can tell its own entries
//! from the user's and take them out again exactly.
//!
//! In a worktree, git answers "is this the user's?": a tracked path is. In a No
//! Git project's folder every entry is the user's unless Shelbi made it, whether
//! or not the folder happens to be a repository. So each path Shelbi creates
//! there outside its own `.shelbi/` (a mounted skill, a `.claude/` directory that
//! wasn't there) is written down in [`FOOTPRINT_REL`], and the user's own
//! `.claude/settings.local.json` is kept as it was in [`SETTINGS_KEPT_REL`]
//! before Shelbi's hooks are merged into it. [`remove`] undoes exactly that.
//!
//! Everything here takes the project's folder, on this machine. Which
//! directories that is, is [`super::AgentDir`]'s to say.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use shelbi_core::{Error, Result};

/// The record of what Shelbi created outside `.shelbi/`: one JSON [`Entry`] a
/// line. A line that doesn't read as one is ignored, so nothing is deleted on
/// its account.
pub(crate) const FOOTPRINT_REL: &str = ".shelbi/folder-footprint";

/// The user's `.claude/settings.local.json`, as it was before Shelbi first
/// merged its hooks in.
pub(crate) const SETTINGS_KEPT_REL: &str = ".shelbi/settings.local.json.user";

/// Shelbi's own files under the folder's `.shelbi/`, removed with the folder
/// workspace. Only these: in-repo config lives in `.shelbi/` too.
const OWN_FILES: &[&str] = &[
    ".shelbi/hooks",
    crate::workspace::WORKTREE_STARTUP_PROMPT_REL,
    ".shelbi/mounted-claude-skills",
    crate::workspace::opencode::OPENCODE_DIR_REL,
    ".shelbi/messages",
    FOOTPRINT_REL,
    SETTINGS_KEPT_REL,
];

/// One line of the footprint: something Shelbi created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    /// Relative to the folder; a directory made only to hold things has a
    /// trailing `/`.
    path: String,
    /// What Shelbi made there, for an entry it made whole (a mounted skill).
    /// Only that same entry is taken out again. Without this, Shelbi never
    /// deletes the entry (a directory is removed once it's empty).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    made: Option<Made>,
}

/// An entry as Shelbi made it, in enough detail that anything the user has put
/// in its place, or changed in it, doesn't match.
///
/// The inode alone isn't enough: a file system gives a freed one to the next
/// file made, so the user's replacement can have the very same number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Made {
    /// `None` where there is no such number (Windows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inode: Option<u64>,
    #[serde(flatten)]
    what: What,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum What {
    Link { target: String },
    /// `contents` is a hash of the bytes.
    File { contents: String },
    /// `contents` is a hash of every name, kind and content below it.
    Dir { contents: String },
}

impl Made {
    /// The entry at `path` as it is now; `None` when there is none, or part of
    /// it can't be read.
    fn at(path: &Path) -> Option<Made> {
        let meta = path.symlink_metadata().ok()?;
        let hashed = || {
            let mut hash = Fnv::new();
            hash_contents(path, &mut hash).ok()?;
            Some(format!("{:016x}", hash.0))
        };
        let what = if meta.file_type().is_symlink() {
            What::Link { target: std::fs::read_link(path).ok()?.to_string_lossy().into_owned() }
        } else if meta.is_dir() {
            What::Dir { contents: hashed()? }
        } else {
            What::File { contents: hashed()? }
        };
        Some(Made { inode: inode(&meta), what })
    }
}

#[cfg(unix)]
fn inode(meta: &std::fs::Metadata) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.ino())
}

#[cfg(not(unix))]
fn inode(_meta: &std::fs::Metadata) -> Option<u64> {
    None
}

/// 64-bit FNV-1a. The hash is kept on disk between Shelbi versions, which the
/// standard library's hasher doesn't promise to be the same across.
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }

    /// Hash `bytes` and their length, so two fields never run together.
    fn field(&mut self, bytes: &[u8]) {
        for b in (bytes.len() as u64).to_le_bytes().iter().chain(bytes) {
            self.0 = (self.0 ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

/// Hash the entry at `path`: a link's target (it isn't followed), a file's
/// bytes, and a directory's entries in name order.
fn hash_contents(path: &Path, hash: &mut Fnv) -> std::io::Result<()> {
    let kind = path.symlink_metadata()?.file_type();
    if kind.is_symlink() {
        hash.field(b"link");
        hash.field(std::fs::read_link(path)?.as_os_str().as_encoded_bytes());
    } else if kind.is_dir() {
        hash.field(b"dir");
        let mut names = std::fs::read_dir(path)?
            .map(|e| e.map(|e| e.file_name()))
            .collect::<std::io::Result<Vec<_>>>()?;
        names.sort();
        hash.field(&(names.len() as u64).to_le_bytes());
        for name in names {
            hash.field(name.as_encoded_bytes());
            hash_contents(&path.join(&name), hash)?;
        }
    } else if kind.is_file() {
        hash.field(b"file");
        hash.field(&std::fs::read(path)?);
    } else {
        // A pipe or a socket: Shelbi makes none, and reading one can hang.
        return Err(std::io::Error::other("not a file, directory or link"));
    }
    Ok(())
}

/// Whether `rel` can be in a footprint: a plain relative path of names, with
/// nothing that climbs out of the folder or reaches into Shelbi's `.shelbi/`.
/// A line that isn't is never acted on, however it got there.
fn plain(rel: &str) -> bool {
    use std::path::Component;
    let path = Path::new(rel.trim_end_matches('/'));
    let mut parts = path.components().peekable();
    parts.peek().is_some()
        && path.components().all(|c| matches!(c, Component::Normal(_)))
        && path.components().next() != Some(Component::Normal(".shelbi".as_ref()))
}

fn entries(dir: &Path) -> Vec<Entry> {
    let Ok(body) = std::fs::read_to_string(dir.join(FOOTPRINT_REL)) else {
        return Vec::new();
    };
    body.lines()
        .filter_map(|line| serde_json::from_str::<Entry>(line).ok())
        .filter(|e| plain(&e.path))
        .collect()
}

/// The paths recorded in `dir`'s footprint.
pub(crate) fn recorded(dir: &Path) -> Vec<String> {
    entries(dir).into_iter().map(|e| e.path).collect()
}

/// Whether Shelbi has added anything to `dir` that is still to be taken out.
pub(crate) fn exists(dir: &Path) -> bool {
    [FOOTPRINT_REL, SETTINGS_KEPT_REL].iter().any(|rel| dir.join(rel).symlink_metadata().is_ok())
}

/// Whether the entry at its path is still the one Shelbi recorded making, with
/// nothing about it changed.
fn still_shelbis(dir: &Path, entry: &Entry) -> bool {
    entry.made.is_some() && Made::at(&dir.join(&entry.path)) == entry.made
}

fn write_recorded(dir: &Path, lines: &[Entry]) -> Result<()> {
    let path = dir.join(FOOTPRINT_REL);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(Error::Io)?;
    }
    let mut body = String::new();
    for e in lines {
        body.push_str(&serde_json::to_string(e).map_err(|e| Error::Other(e.to_string()))?);
        body.push('\n');
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, body).map_err(Error::Io)?;
    std::fs::rename(&tmp, &path).map_err(Error::Io)
}

/// Record that Shelbi created `rel` in `dir`, as it is now.
pub(crate) fn record(dir: &Path, rel: &str) -> Result<()> {
    if !plain(rel) {
        return Err(Error::Other(format!("`{rel}` isn't a path Shelbi records in a folder")));
    }
    let entry = Entry {
        path: rel.to_string(),
        made: if rel.ends_with('/') { None } else { Made::at(&dir.join(rel)) },
    };
    let mut lines = entries(dir);
    match lines.iter_mut().find(|e| e.path == rel) {
        Some(e) if *e == entry => return Ok(()),
        Some(e) => *e = entry,
        None => lines.push(entry),
    }
    write_recorded(dir, &lines)
}

/// Record that Shelbi removed `rel` again, so a later entry of that name is
/// the user's.
pub(crate) fn forget(dir: &Path, rel: &str) -> Result<()> {
    let mut lines = entries(dir);
    let before = lines.len();
    lines.retain(|e| e.path != rel);
    if lines.len() != before {
        write_recorded(dir, &lines)?;
    }
    Ok(())
}

/// About to make directory `rel_dir` (and its parents) in `dir`: record each
/// of them that isn't there yet, so [`remove`] can take them out if they end
/// up empty.
pub(crate) fn note_dirs(dir: &Path, rel_dir: &str) -> Result<()> {
    let mut so_far = std::path::PathBuf::new();
    for part in Path::new(rel_dir).components() {
        so_far.push(part);
        if !dir.join(&so_far).exists() {
            record(dir, &format!("{}/", so_far.to_string_lossy().replace('\\', "/")))?;
        }
    }
    Ok(())
}

/// Whether the entry at `rel` in `dir` is the user's, so Shelbi must leave it
/// as it is: any entry is, unless it's the one Shelbi recorded making.
pub(crate) fn is_users(dir: &Path, rel: &str) -> bool {
    dir.join(rel).symlink_metadata().is_ok()
        && !entries(dir).iter().any(|e| e.path == rel && still_shelbis(dir, e))
}

/// Before Shelbi writes its hooks into `dir`'s `.claude/settings.local.json`:
/// keep the user's file as it is, or record that Shelbi is creating it. Once:
/// a no-op when a copy is already kept or Shelbi created the file.
pub(crate) fn keep_users_settings(dir: &Path) -> Result<()> {
    let rel = crate::workspace::WORKTREE_SETTINGS_LOCAL_REL;
    let kept = dir.join(SETTINGS_KEPT_REL);
    match std::fs::read(dir.join(rel)) {
        Ok(bytes) => {
            if kept.exists() || recorded(dir).iter().any(|l| l == rel) {
                return Ok(());
            }
            if let Some(parent) = kept.parent() {
                std::fs::create_dir_all(parent).map_err(Error::Io)?;
            }
            std::fs::write(&kept, bytes).map_err(Error::Io)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            note_dirs(dir, ".claude")?;
            record(dir, rel)
        }
        Err(e) => Err(Error::Io(e)),
    }
}

/// `settings` without Shelbi's hooks: every hook whose command runs one of
/// Shelbi's scripts goes, then any group, event or `hooks` object left empty.
pub(crate) fn without_shelbi_hooks(settings: &Value) -> Value {
    let mut out = settings.clone();
    let Some(root) = out.as_object_mut() else {
        return out;
    };
    let Some(hooks) = root.get_mut("hooks").and_then(Value::as_object_mut) else {
        return out;
    };
    let shelbis = |hook: &Value| {
        hook.get("command")
            .and_then(Value::as_str)
            .is_some_and(|c| c.contains(crate::workspace::SHELBI_HOOK_COMMAND_PREFIX))
    };
    for groups in hooks.values_mut() {
        let Some(groups) = groups.as_array_mut() else {
            continue;
        };
        for group in groups.iter_mut() {
            if let Some(list) = group.get_mut("hooks").and_then(Value::as_array_mut) {
                list.retain(|h| !shelbis(h));
            }
        }
        groups.retain(|g| g.get("hooks").and_then(Value::as_array).is_none_or(|l| !l.is_empty()));
    }
    hooks.retain(|_, groups| groups.as_array().is_none_or(|g| !g.is_empty()));
    if hooks.is_empty() {
        root.remove("hooks");
    }
    out
}

/// Take back out of the folder `dir` everything Shelbi added to it for a
/// workspace: its hooks in `.claude/settings.local.json` (the user's own file
/// comes back byte for byte when nothing else in it changed), each entry it
/// recorded making, the directories it made once they're empty, and its own
/// files under `.shelbi/`. Nothing else is touched.
pub(crate) fn remove(dir: &Path) -> Result<()> {
    let lines = entries(dir);
    let rels: Vec<String> = lines.iter().map(|e| e.path.clone()).collect();
    restore_settings(dir, &rels)?;
    let (dirs, made): (Vec<&Entry>, Vec<&Entry>) = lines.iter().partition(|e| e.path.ends_with('/'));
    for entry in made {
        // Only what Shelbi made is still Shelbi's: an entry the user put in
        // its place, or edited, stays.
        if still_shelbis(dir, entry) {
            remove_entry(&dir.join(&entry.path))?;
        }
    }
    for rel in OWN_FILES {
        remove_entry(&dir.join(rel))?;
    }
    // Deepest first; a directory that holds anything stays.
    let mut dirs: Vec<&str> = dirs.iter().map(|e| e.path.as_str()).collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.matches('/').count()));
    for rel in dirs {
        let _ = std::fs::remove_dir(dir.join(rel.trim_end_matches('/')));
    }
    Ok(())
}

/// Put the user's `.claude/settings.local.json` back: their kept copy when
/// what's there now, without Shelbi's hooks, is the same settings; otherwise
/// what's there now without Shelbi's hooks, so an edit they made since stays.
/// A file Shelbi created that holds nothing else goes. One that doesn't parse
/// is left as it is.
fn restore_settings(dir: &Path, lines: &[String]) -> Result<()> {
    let rel = crate::workspace::WORKTREE_SETTINGS_LOCAL_REL;
    let path = dir.join(rel);
    let kept_path = dir.join(SETTINGS_KEPT_REL);
    let kept = std::fs::read(&kept_path).ok();
    let now = match std::fs::read_to_string(&path) {
        Ok(now) => now,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::Io(e)),
    };
    let Ok(value) = serde_json::from_str::<Value>(&now) else {
        tracing::warn!(path = %path.display(), "settings.local.json doesn't parse; leaving it as it is");
        return Ok(());
    };
    let stripped = without_shelbi_hooks(&value);
    if let Some(kept) = kept {
        let same = serde_json::from_slice::<Value>(&kept).is_ok_and(|k| without_shelbi_hooks(&k) == stripped);
        if same {
            return std::fs::write(&path, kept).map_err(Error::Io);
        }
    }
    let created = lines.iter().any(|l| l == rel);
    if created && stripped.as_object().is_some_and(|o| o.is_empty()) {
        return std::fs::remove_file(&path).map_err(Error::Io);
    }
    if stripped == value {
        return Ok(());
    }
    let body = serde_json::to_string_pretty(&stripped).map_err(|e| Error::Other(e.to_string()))?;
    std::fs::write(&path, format!("{body}\n")).map_err(Error::Io)
}

/// Remove `path`, whatever it is; a symlink goes, never what it points at.
fn remove_entry(path: &Path) -> Result<()> {
    let Ok(meta) = path.symlink_metadata() else {
        return Ok(());
    };
    let removed = if meta.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    match removed {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::Io(e)),
    }
}
