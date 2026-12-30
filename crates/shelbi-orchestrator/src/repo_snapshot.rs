//! Test repositories built once with git and written out again for each test.
//!
//! Building one takes a dozen `git` processes, which is half a second or more
//! on Windows, and many tests start from the same one.

use std::path::{Path, PathBuf};

/// The files under a directory, held in memory.
pub(crate) struct Snapshot {
    /// Where it was built. A repository's config names its remote by path.
    built_at: PathBuf,
    /// Each path from the root, and its bytes, or `None` for a directory.
    entries: Vec<(PathBuf, Option<Vec<u8>>)>,
}

impl Snapshot {
    /// What `build` leaves in the empty directory it is given.
    pub(crate) fn of(build: impl FnOnce(&Path)) -> Snapshot {
        let dir = tempfile::tempdir().unwrap();
        build(dir.path());
        let mut entries = Vec::new();
        read(dir.path(), Path::new(""), &mut entries);
        Snapshot { built_at: dir.path().to_path_buf(), entries }
    }

    /// The same files in a directory of their own, with every git config that
    /// named a path in the original naming the one here.
    pub(crate) fn write_out(&self) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        self.write_into(dir.path());
        dir
    }

    /// [`write_out`](Self::write_out), into a directory that is there already.
    pub(crate) fn write_into(&self, dir: &Path) {
        for (path, bytes) in &self.entries {
            let to = dir.join(path);
            match bytes {
                None => std::fs::create_dir_all(&to).unwrap(),
                Some(bytes) if path.ends_with("config") => {
                    let config = std::str::from_utf8(bytes).unwrap();
                    std::fs::write(&to, config.replace(&in_config(&self.built_at), &in_config(dir))).unwrap();
                }
                Some(bytes) => std::fs::write(&to, bytes).unwrap(),
            }
        }
    }
}

/// `path` as git writes it in a config value.
fn in_config(path: &Path) -> String {
    path.to_str().unwrap().replace('\\', "\\\\")
}

fn read(root: &Path, at: &Path, entries: &mut Vec<(PathBuf, Option<Vec<u8>>)>) {
    for entry in std::fs::read_dir(root.join(at)).unwrap() {
        let entry = entry.unwrap();
        let path = at.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            entries.push((path.clone(), None));
            read(root, &path, entries);
        } else if path.extension().is_none_or(|e| e != "sample") {
            entries.push((path, Some(std::fs::read(entry.path()).unwrap())));
        }
    }
}

#[test]
fn a_repository_written_out_is_whole_and_has_its_own_remote() {
    let git = |dir: &Path, args: &[&str]| {
        let out = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    let snapshot = Snapshot::of(|dir| {
        git(dir, &["init", "-q", "--bare", "origin.git"]);
        git(dir, &["init", "-q", "-b", "main", "local"]);
        let local = dir.join("local");
        git(&local, &["remote", "add", "origin", dir.join("origin.git").to_str().unwrap()]);
        std::fs::write(local.join("a.txt"), "a\n").unwrap();
        git(&local, &["add", "a.txt"]);
        git(&local, &["-c", "user.name=T", "-c", "user.email=t@example.com", "commit", "-q", "-m", "init"]);
    });
    let (one, two) = (snapshot.write_out(), snapshot.write_out());
    let local = one.path().join("local");
    assert_eq!(git(&local, &["status", "--porcelain"]), "");
    git(&local, &["fsck", "--strict"]);
    git(&local, &["push", "-q", "origin", "main"]);
    assert_eq!(git(&one.path().join("origin.git"), &["log", "--format=%s", "main"]), "init");
    assert_eq!(git(&two.path().join("origin.git"), &["for-each-ref"]), "", "the other copy's remote is its own");
}
