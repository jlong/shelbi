//! The diff foundation against real git: fixture repositories for every shape
//! a changeset can take, through local git, SSH (a stub `ssh` that does what
//! ssh does to an argv), a far daemon's answer over JSON, and a whole session.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use shelbi_app::diff::backend::{answer, DiffBackend, DiffOp, DiffReply, DiffRequest, DiffTarget, HostBackend, TargetKind};
use shelbi_app::diff::comments::{Anchor, Author, Comment, CommentOp};
use shelbi_app::diff::git::{collect, read_image, HostGit, RawChangeset};
use shelbi_app::diff::image::{DiffImage, ImageFormat, ImageSetup, ImageSpec, MAX_IMAGE_BYTES};
use shelbi_app::diff::model::{Changeset, CommitScope, Eol, FileDiff, FileStatus, LineKind, Side};
use shelbi_app::diff::store::{DiffStore, ViewedOp};
use shelbi_app::diff::{DiffOptions, DiffSession, Row};
use shelbi_core::Host;
use shelbi_state::keymap::{validate_keymaps_yaml, KeyChord};

/// A git repository in a temp directory, on a feature branch cut from `main`.
struct Repo {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

fn git_in(path: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(path)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

impl Repo {
    fn new() -> Repo {
        let dir = tempfile::tempdir().unwrap();
        let path = shelbi_core::platform::canonicalize(dir.path()).unwrap();
        let repo = Repo { _dir: dir, path };
        repo.git(&["init", "-q", "-b", "main"]);
        repo.git(&["config", "user.name", "Fixture"]);
        repo.git(&["config", "user.email", "fixture@example.com"]);
        repo.git(&["config", "core.autocrlf", "false"]);
        repo
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.path, args)
    }

    fn write(&self, path: &str, content: impl AsRef<[u8]>) {
        let full = self.path.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, content).unwrap();
    }

    fn commit(&self, message: &str) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Base files on `main`, then the feature branch.
    fn with_base(files: &[(&str, &[u8])]) -> Repo {
        let repo = Repo::new();
        for (path, content) in files {
            repo.write(path, content);
        }
        repo.commit("base");
        repo.git(&["checkout", "-q", "-b", "feature"]);
        repo
    }

    fn runner(&self) -> HostGit {
        HostGit { host: Host::Local, worktree: self.path.to_string_lossy().into_owned() }
    }

    fn read(&self, kind: TargetKind, scope: &CommitScope) -> RawChangeset {
        collect(&self.runner(), kind, "main", scope).unwrap()
    }

    fn review(&self) -> Changeset {
        self.read(TargetKind::Review, &CommitScope::All).parse()
    }

    fn workspace(&self) -> Changeset {
        self.read(TargetKind::Workspace, &CommitScope::All).parse()
    }
}

fn file<'a>(changeset: &'a Changeset, path: &str) -> &'a FileDiff {
    changeset
        .files
        .iter()
        .find(|f| f.path == path)
        .unwrap_or_else(|| panic!("no {path} in {:?}", changeset.files.iter().map(|f| &f.path).collect::<Vec<_>>()))
}

const TEN: &[u8] = b"1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n";

#[test]
fn adds_deletes_edits_and_counts() {
    let repo = Repo::with_base(&[("keep.txt", TEN), ("gone.txt", b"bye\n")]);
    repo.write("keep.txt", "1\n2\n3\n4\nfive\n6\n7\n8\n9\n10\n11\n");
    repo.write("new/added.txt", "hello\nworld\n");
    fs::remove_file(repo.path.join("gone.txt")).unwrap();
    repo.commit("work");

    let cs = repo.review();
    assert_eq!(cs.files.len(), 3);
    assert_eq!((cs.additions, cs.deletions), (4, 2));

    let keep = file(&cs, "keep.txt");
    assert_eq!((keep.status, keep.additions, keep.deletions), (FileStatus::Modified, 2, 1));
    let added = file(&cs, "new/added.txt");
    assert_eq!((added.status, added.additions, added.deletions), (FileStatus::Added, 2, 0));
    let gone = file(&cs, "gone.txt");
    assert_eq!((gone.status, gone.additions, gone.deletions), (FileStatus::Deleted, 0, 1));

    // Numbers on both sides, and the changed word found.
    let lines: Vec<_> = keep.hunks.iter().flat_map(|h| &h.lines).collect();
    let five = lines.iter().find(|l| l.text == "five").unwrap();
    assert_eq!((five.kind, five.old, five.new), (LineKind::Added, None, Some(5)));
    let old = lines.iter().find(|l| l.text == "5").unwrap();
    assert_eq!((old.kind, old.old, old.new), (LineKind::Deleted, Some(5), None));
    let ctx = lines.iter().find(|l| l.text == "4").unwrap();
    assert_eq!((ctx.old, ctx.new), (Some(4), Some(4)));
}

#[test]
fn renames_keep_both_paths_and_their_edits() {
    let repo = Repo::with_base(&[("src/old name.txt", TEN), ("plain.txt", b"same\nsame\nsame\nsame\n")]);
    repo.git(&["mv", "src/old name.txt", "src/new name.txt"]);
    repo.git(&["mv", "plain.txt", "moved.txt"]);
    repo.write("src/new name.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\nten\n");
    repo.commit("rename");
    let cs = repo.review();
    let edited = file(&cs, "src/new name.txt");
    assert_eq!(edited.status, FileStatus::Renamed);
    assert_eq!(edited.old_path.as_deref(), Some("src/old name.txt"));
    assert!(edited.similarity.unwrap() > 50);
    assert_eq!((edited.additions, edited.deletions), (1, 1));
    let moved = file(&cs, "moved.txt");
    assert_eq!((moved.status, moved.old_path.as_deref(), moved.hunks.len()), (FileStatus::Renamed, Some("plain.txt"), 0));
}

#[test]
fn binary_files_have_no_lines() {
    let repo = Repo::with_base(&[("image.png", b"\x89PNG\0\x01\x02")]);
    repo.write("image.png", b"\x89PNG\0\x03\x04\x05");
    repo.write("added.bin", b"\0\0\0");
    repo.commit("bytes");
    let cs = repo.review();
    let image = file(&cs, "image.png");
    assert!(image.binary && image.hunks.is_empty());
    assert_eq!(image.status, FileStatus::Modified);
    assert_eq!(file(&cs, "added.bin").status, FileStatus::Added);
    assert!(file(&cs, "added.bin").binary);

    // The fingerprint still sees the bytes change.
    let before = image.fingerprint;
    repo.write("image.png", b"\x89PNG\0\x06");
    repo.commit("more bytes");
    assert_ne!(file(&repo.review(), "image.png").fingerprint, before);
}

#[test]
fn crlf_and_missing_final_newlines() {
    let repo = Repo::with_base(&[("crlf.txt", b"one\r\ntwo\r\n"), ("eof.txt", b"a\nb\n"), ("mixed.txt", b"same\r\nother\n")]);
    repo.write("crlf.txt", "one\r\nTWO\r\n");
    repo.write("eof.txt", "a\nb");
    repo.write("mixed.txt", "same\nother\n");
    repo.commit("line endings");
    let cs = repo.review();

    let crlf: Vec<_> = file(&cs, "crlf.txt").hunks.iter().flat_map(|h| &h.lines).collect();
    assert!(crlf.iter().all(|l| l.eol == Eol::Crlf));
    assert!(crlf.iter().all(|l| !l.text.ends_with('\r')));
    assert_eq!(crlf.iter().find(|l| l.kind == LineKind::Added).unwrap().text, "TWO");

    let eof: Vec<_> = file(&cs, "eof.txt").hunks.iter().flat_map(|h| &h.lines).collect();
    let (old, new) = (
        eof.iter().find(|l| l.kind == LineKind::Deleted).unwrap(),
        eof.iter().find(|l| l.kind == LineKind::Added).unwrap(),
    );
    assert_eq!((old.text.as_str(), old.eol), ("b", Eol::Lf));
    assert_eq!((new.text.as_str(), new.eol), ("b", Eol::None));

    // A change that only touches a line ending still has both lines to show.
    let mixed: Vec<_> = file(&cs, "mixed.txt").hunks.iter().flat_map(|h| &h.lines).collect();
    let changed: Vec<_> = mixed.iter().filter(|l| l.kind != LineKind::Context).collect();
    assert_eq!(changed.len(), 2);
    assert_eq!(changed[0].text, changed[1].text);
    assert_ne!(changed[0].eol, changed[1].eol);
}

#[test]
fn an_empty_diff_is_no_files_not_an_error() {
    let repo = Repo::with_base(&[("a.txt", TEN)]);
    let cs = repo.review();
    assert!(cs.files.is_empty());
    assert_eq!(cs.base, cs.head);
    assert!(cs.commits.is_empty());
    assert!(repo.workspace().files.is_empty());
}

#[test]
fn empty_files_mode_changes_and_awkward_paths() {
    let repo = Repo::with_base(&[("script.sh", b"#!/bin/sh\n")]);
    repo.write("empty file.txt", "");
    repo.write("sp\u{e9}cial/fil\u{e9}.txt", "x\n");
    repo.write("a b/c d.txt", "x\n");
    #[cfg(unix)]
    fs::set_permissions(repo.path.join("script.sh"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    // Windows files have no execute bit: set the mode in the index instead.
    #[cfg(windows)]
    {
        repo.git(&["add", "-A"]);
        repo.git(&["update-index", "--chmod=+x", "script.sh"]);
    }
    repo.commit("shapes");
    let cs = repo.review();
    assert_eq!(file(&cs, "empty file.txt").status, FileStatus::Added);
    assert!(file(&cs, "empty file.txt").hunks.is_empty());
    assert_eq!(file(&cs, "sp\u{e9}cial/fil\u{e9}.txt").additions, 1);
    assert_eq!(file(&cs, "a b/c d.txt").additions, 1);
    assert_eq!(file(&cs, "script.sh").mode_change, Some(("100644".into(), "100755".into())));
}

#[test]
fn non_utf8_content_reads_as_replacement_characters() {
    let repo = Repo::with_base(&[("latin.txt", b"caf\xe9 one\ntwo\n")]);
    repo.write("latin.txt", b"caf\xe9 ONE\ntwo\n");
    repo.commit("bytes");
    let cs = repo.review();
    let lines: Vec<_> = file(&cs, "latin.txt").hunks.iter().flat_map(|h| &h.lines).collect();
    assert!(lines.iter().any(|l| l.text == "caf\u{fffd} ONE"));
}

#[test]
fn the_users_git_config_doesnt_change_what_we_parse() {
    let repo = Repo::with_base(&[("a.txt", TEN)]);
    repo.write("a.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\nten\n");
    repo.commit("edit");
    for (key, value) in [
        ("diff.noprefix", "true"),
        ("diff.mnemonicPrefix", "true"),
        ("color.ui", "always"),
        ("color.diff", "always"),
        ("diff.external", "false"),
        ("diff.renames", "false"),
        ("core.quotePath", "false"),
    ] {
        repo.git(&["config", key, value]);
    }
    let cs = repo.review();
    let a = file(&cs, "a.txt");
    assert_eq!((a.additions, a.deletions), (1, 1));
    assert_eq!(a.hunks[0].lines.iter().find(|l| l.kind == LineKind::Added).unwrap().text, "ten");
}

#[test]
fn a_workspace_includes_uncommitted_work_and_new_files_and_a_review_doesnt() {
    let repo = Repo::with_base(&[("a.txt", TEN), ("b.txt", b"b\n"), ("c.txt", b"c\n")]);
    repo.write("a.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\nten\n");
    repo.commit("committed");
    repo.write("b.txt", "staged\n");
    repo.git(&["add", "b.txt"]);
    repo.write("c.txt", "unstaged\n");
    repo.write("new.txt", "brand new\n");
    repo.write("dir/nested new.txt", "also new\n");
    repo.write(".gitignore", "ignored.txt\n");
    repo.write("ignored.txt", "nope\n");

    let review = repo.review();
    assert_eq!(review.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["a.txt"]);

    let ws = repo.workspace();
    let paths: Vec<&str> = ws.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, [".gitignore", "a.txt", "b.txt", "c.txt", "dir/nested new.txt", "new.txt"]);
    assert!(file(&ws, "new.txt").untracked);
    assert_eq!(file(&ws, "new.txt").status, FileStatus::Added);
    assert_eq!(file(&ws, "dir/nested new.txt").additions, 1);
    assert!(!file(&ws, "a.txt").untracked);

    let uncommitted = repo.read(TargetKind::Workspace, &CommitScope::Uncommitted).parse();
    let paths: Vec<&str> = uncommitted.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, [".gitignore", "b.txt", "c.txt", "dir/nested new.txt", "new.txt"]);
    assert_eq!(uncommitted.base, uncommitted.head);
}

#[test]
fn too_many_new_files_are_counted_not_read() {
    let repo = Repo::with_base(&[("a.txt", TEN)]);
    for i in 0..(shelbi_app::diff::git::MAX_UNTRACKED + 7) {
        repo.write(&format!("gen/{i:04}.txt"), "x\n");
    }
    let raw = repo.read(TargetKind::Workspace, &CommitScope::All);
    assert_eq!(raw.omitted_untracked, 7);
    assert_eq!(raw.parse().files.len(), shelbi_app::diff::git::MAX_UNTRACKED);
}

#[test]
fn an_oversized_new_file_is_listed_without_its_body() {
    let repo = Repo::with_base(&[("a.txt", TEN)]);
    repo.write("huge.log", "line\n".repeat(shelbi_app::diff::git::MAX_UNTRACKED_PATCH / 4));
    let cs = repo.workspace();
    let huge = file(&cs, "huge.log");
    assert!(huge.omitted.is_some() && huge.hunks.is_empty() && huge.untracked);
}

#[test]
fn one_commit_at_a_time() {
    let repo = Repo::with_base(&[("a.txt", TEN)]);
    repo.write("a.txt", "one\n2\n3\n4\n5\n6\n7\n8\n9\n10\n");
    let first = repo.commit("first change");
    repo.write("b.txt", "b\n");
    let second = repo.commit("second change");

    let all = repo.review();
    assert_eq!(all.files.len(), 2);
    assert_eq!(all.commits.len(), 2);
    assert_eq!(all.commits[0].sha, second, "newest first");
    assert_eq!(all.commits[1].subject, "first change");
    assert_eq!(all.commits[1].author, "Fixture");
    assert!(all.commits[1].time > 0);

    let one = repo.read(TargetKind::Review, &CommitScope::Commit(first.clone())).parse();
    assert_eq!(one.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["a.txt"]);
    assert_eq!(one.scope, CommitScope::Commit(first.clone()));
    let two = repo.read(TargetKind::Review, &CommitScope::Commit(second)).parse();
    assert_eq!(two.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["b.txt"]);
    // The list stays the branch's whichever commit is on show.
    assert_eq!(two.commits.len(), 2);

    let err = collect(&repo.runner(), TargetKind::Review, "main", &CommitScope::Commit("--output=/tmp/x".into()));
    assert!(err.unwrap_err().contains("isn't a commit id"));
}

#[test]
fn a_root_commit_diffs_against_nothing() {
    let repo = Repo::new();
    repo.write("a.txt", "x\n");
    let root = repo.commit("root");
    repo.git(&["checkout", "-q", "-b", "feature"]);
    let cs = repo.read(TargetKind::Review, &CommitScope::Commit(root)).parse();
    assert_eq!(cs.files[0].status, FileStatus::Added);
}

#[test]
fn the_fork_point_follows_a_newer_origin_and_a_newer_local_base() {
    // A branch rebased onto an `origin/main` the local `main` hasn't caught up
    // to shows only its own commit.
    let repo = Repo::with_base(&[("a.txt", TEN)]);
    repo.git(&["checkout", "-q", "main"]);
    repo.write("landed.txt", "someone else's\n");
    let landed = repo.commit("landed on origin");
    repo.git(&["update-ref", "refs/remotes/origin/main", &landed]);
    repo.git(&["reset", "-q", "--hard", "HEAD~1"]);
    repo.git(&["checkout", "-q", "feature"]);
    repo.git(&["reset", "-q", "--hard", &landed]);
    repo.write("mine.txt", "mine\n");
    repo.commit("mine");
    let cs = repo.review();
    assert_eq!(cs.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["mine.txt"]);
    assert_eq!(cs.commits.len(), 1);

    // A base with a local commit origin doesn't have.
    let repo = Repo::with_base(&[("a.txt", TEN)]);
    let start = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["update-ref", "refs/remotes/origin/main", &start]);
    repo.git(&["checkout", "-q", "main"]);
    repo.write("local.txt", "local\n");
    repo.commit("local only");
    repo.git(&["checkout", "-q", "-B", "feature"]);
    repo.write("mine.txt", "mine\n");
    repo.commit("mine");
    let cs = repo.review();
    assert_eq!(cs.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["mine.txt"]);

    // No base at all says so.
    let repo = Repo::new();
    repo.write("a.txt", "x\n");
    repo.commit("only");
    let err = collect(&repo.runner(), TargetKind::Review, "develop", &CommitScope::All).unwrap_err();
    assert!(err.contains("develop"), "{err}");
}

#[test]
fn blame_reads_lines_and_says_whats_uncommitted() {
    let repo = Repo::with_base(&[("a.txt", b"one\ntwo\n")]);
    repo.write("a.txt", "one\nTWO\nthree\n");
    let commit = repo.commit("edit");
    repo.write("a.txt", "one\nTWO\nthree\nfour\n");
    let lines = shelbi_app::diff::git::blame(&repo.runner(), "a.txt", None).unwrap();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[1].author, "Fixture");
    assert_eq!(lines[1].summary, "edit");
    assert!(lines[3].uncommitted);
    assert!(!lines[0].uncommitted);
    let at = shelbi_app::diff::git::blame(&repo.runner(), "a.txt", Some(&commit)).unwrap();
    assert_eq!(at.len(), 3);
    assert!(shelbi_app::diff::git::blame(&repo.runner(), "a.txt", Some("HEAD; rm -rf")).is_err());
}

/// A `ssh` on `PATH` that does what ssh does: drops its options and the host,
/// and hands the rest to a shell as one line. A command that survives this has
/// survived the wire. Unix only: ssh from a Windows hub isn't supported.
#[cfg(unix)]
fn fake_ssh() {
    static ONCE: OnceLock<PathBuf> = OnceLock::new();
    ONCE.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("shelbi-diff-fake-ssh-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("ssh");
        shelbi_state::test_support::write_executable(
            &script,
            "#!/bin/sh\nwhile [ \"$1\" != \"--\" ]; do shift; done\nshift\nexec /bin/sh -c \"$*\"\n",
        );
        let path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", format!("{}:{path}", dir.display()));
        dir
    });
}

/// Set once, before any reader: this binary's Shelbi home.
fn scratch_home() -> &'static Path {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("shelbi-diff-home-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // Set once, before any reader. `SHELBI_ROOT` wins over `SHELBI_HOME`,
        // so a pane that exports it can't leak in.
        std::env::set_var("SHELBI_ROOT", &dir);
        fs::create_dir_all(shelbi_state::projects_dir().unwrap()).unwrap();
        dir
    })
}

#[test]
#[cfg(unix)] // over ssh: unsupported from a Windows hub
fn over_ssh_the_same_read_gives_the_same_changeset() {
    fake_ssh();
    scratch_home();
    let repo = Repo::with_base(&[("a b.txt", TEN), ("gone.txt", b"x\n")]);
    repo.write("a b.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\nten\n");
    fs::remove_file(repo.path.join("gone.txt")).unwrap();
    repo.commit("edit");
    repo.write("uncommitted new.txt", "new\n");

    let local = repo.read(TargetKind::Workspace, &CommitScope::All);
    let ssh = HostGit { host: Host::Ssh { host: "fixture-host".into() }, worktree: repo.path.to_string_lossy().into_owned() };
    let remote = collect(&ssh, TargetKind::Workspace, "main", &CommitScope::All).unwrap();
    assert_eq!(remote, local);
    assert_eq!(remote.parse().files.len(), 3);
    assert_eq!(shelbi_app::diff::git::blame(&ssh, "a b.txt", None).unwrap().len(), 10);
}

/// A registered project whose `name` workspace is `repo`'s worktree. The
/// machine's `work_dir` is laid out so `<work_dir>/.shelbi/wt/<workspace>` is
/// the repo.
fn project_on(name: &str, workspace: &str, repo: &Repo, machine: &str) {
    scratch_home();
    let work_dir = tempfile::tempdir().unwrap().keep();
    let wt = work_dir.join(".shelbi").join("wt");
    fs::create_dir_all(&wt).unwrap();
    link_dir(&repo.path, &wt.join(workspace));
    fs::write(
        shelbi_state::projects_dir().unwrap().join(format!("{name}.yaml")),
        format!(
            "repo: {repo}\nbase_branch: main\nagent_runners:\n  claude: {{ command: claude, flags: [] }}\norchestrator: {{ runner: claude }}\nmachines:\n  - {machine}\nworkspaces:\n  - {{ name: {workspace}, machine: hub, runner: claude }}\n",
            repo = repo.path.display(),
            machine = format_args!("{{ name: hub, {machine}, work_dir: {} }}", work_dir.display()),
        ),
    )
    .unwrap();
}

/// `link` pointing at the directory `target`: a symlink, or on Windows a
/// junction (which, unlike a symlink there, needs no privilege).
fn link_dir(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        let out = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
        assert!(out.status.success(), "mklink /J: {}", String::from_utf8_lossy(&out.stderr));
    }
}

#[test]
fn a_far_daemons_answer_survives_the_wire() {
    let repo = Repo::with_base(&[("a.txt", TEN)]);
    repo.write("a.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\nten\n");
    let sha = repo.commit("edit");
    project_on("far-project", "dev", &repo, "kind: local");
    let target = DiffTarget {
        project: "far-project".into(),
        workspace: "dev".into(),
        kind: TargetKind::Review,
        task: Some("t-1".into()),
    };
    let ask = |op: DiffOp| -> DiffReply {
        let agent: shelbi_app::diff::AgentSend = Arc::new(|target, message| {
            assert_eq!(target.workspace, "dev");
            assert!(message.contains("Review comments"), "{message}");
            Ok(shelbi_app::diff::AgentDelivery::Queued)
        });
        let reply = shelbi_app::far::Reply::Diff(answer(&DiffRequest { target: target.clone(), op }, agent));
        let wire = serde_json::to_string(&reply).unwrap();
        match serde_json::from_str(&wire).unwrap() {
            shelbi_app::far::Reply::Diff(reply) => reply,
            other => panic!("{other:?}"),
        }
    };

    let reply = ask(DiffOp::Changeset(CommitScope::All));
    let DiffReply::Changeset(Ok(raw)) = reply else { panic!("{reply:?}") };
    assert_eq!(raw, repo.read(TargetKind::Review, &CommitScope::All));
    let DiffReply::Changeset(Ok(raw)) = ask(DiffOp::Changeset(CommitScope::Commit(sha))) else { panic!() };
    assert_eq!(raw.parse().files[0].additions, 1);
    let DiffReply::Blame(Ok(blame)) = ask(DiffOp::Blame { path: "a.txt".into(), rev: None }) else { panic!() };
    assert_eq!(blame.len(), 10);

    // A picture's bytes, and why there are none.
    let image = |path: &str, rev: Option<&str>| {
        let DiffReply::Image(reply) = ask(DiffOp::Image(ImageSpec { path: path.into(), rev: rev.map(str::to_string) }))
        else {
            panic!()
        };
        reply.map(|bytes| bytes.0)
    };
    assert_eq!(image("a.txt", Some(&raw.head)).unwrap(), b"1\n2\n3\n4\n5\n6\n7\n8\n9\nten\n");
    assert_eq!(image("a.txt", Some(&raw.base)).unwrap(), TEN);
    assert!(image("../secret.png", None).unwrap_err().contains("isn't a path in the worktree"));

    // Comments live on the far machine, keyed by task.
    let DiffReply::Comments(Ok(doc)) = ask(DiffOp::ApplyComment(CommentOp::Add(comment("c1", "a.txt", 10, "ten")))) else {
        panic!()
    };
    assert_eq!(doc.comments.len(), 1);
    let DiffReply::Comments(Ok(doc)) = ask(DiffOp::Comments) else { panic!() };
    assert_eq!(doc.comments[0].id, "c1");
    let on_disk = shelbi_state::project_dir("far-project").unwrap().join("diff/t-1/comments.json");
    assert!(on_disk.exists(), "{}", on_disk.display());
    assert!(!on_disk.to_string_lossy().contains(".claude"));
    let DiffReply::Viewed(Ok(doc)) = ask(DiffOp::ApplyViewed(ViewedOp::Mark { path: "a.txt".into(), fingerprint: 3 })) else {
        panic!()
    };
    assert!(doc.is_viewed("a.txt", 3));

    // Reject reaches them by task alone: its reason starts from what's unsent,
    // and a reject that lands marks only what its reason still carries.
    let access = shelbi_app::diff::comment_access("far-project", "t-1", None);
    let reason = access.reject_reason().unwrap().expect("c1 is unsent");
    assert!(reason.contains("[thread c1] a.txt:10"), "{reason}");
    access.mark_sent_in("Nothing of theirs in here").unwrap();
    assert!(!access.comments().unwrap().comments[0].sent);
    access.mark_sent_in(&format!("Please redo this.\n\n{reason}")).unwrap();
    assert!(access.comments().unwrap().comments[0].sent);
    assert_eq!(access.reject_reason().unwrap(), None);

    // The agent's session and a revert's refusal answer across it too.
    let reply = ask(DiffOp::SendToAgent("Review comments on this branch:".into()));
    assert_eq!(reply, DiffReply::Sent(Ok(shelbi_app::diff::AgentDelivery::Queued)));
    let spec = shelbi_app::diff::revert::RevertSpec {
        scope: CommitScope::All,
        path: "a.txt".into(),
        hunk: None,
        fingerprint: 0,
        base: String::new(),
    };
    let DiffReply::RevertPlanned(Err(e)) = ask(DiffOp::PlanRevert(spec)) else { panic!() };
    assert!(e.contains("checkout of the branch"), "{e}");

    // What isn't there says so. A task's comments don't need the workspace.
    let nowhere = DiffTarget { workspace: "nope".into(), ..target.clone() };
    let no_agent = no_agent();
    let bad = DiffRequest { target: nowhere.clone(), op: DiffOp::Viewed };
    let DiffReply::Viewed(Err(e)) = answer(&bad, no_agent.clone()) else { panic!() };
    assert!(e.contains("nope"), "{e}");
    let still = DiffRequest { target: nowhere, op: DiffOp::Comments };
    let DiffReply::Comments(Ok(doc)) = answer(&still, no_agent) else { panic!() };
    assert_eq!(doc.comments[0].id, "c1");
}

#[test]
#[cfg(unix)] // over ssh: unsupported from a Windows hub
fn a_workspace_on_another_machine_reads_through_its_host() {
    fake_ssh();
    let repo = Repo::with_base(&[("a.txt", TEN)]);
    repo.write("b.txt", "uncommitted\n");
    project_on("ssh-project", "dev", &repo, "kind: ssh, host: fixture-host");
    let target = DiffTarget {
        project: "ssh-project".into(),
        workspace: "dev".into(),
        kind: TargetKind::Workspace,
        task: None,
    };
    assert_eq!(target.state_key(), "ws-dev");
    let backend = HostBackend::for_target(&target, no_agent()).unwrap();
    let default = backend.default_base().unwrap();
    assert_eq!((default.branch.as_str(), &default.source), ("main", &shelbi_app::diff::BaseSource::Project));
    let raw = backend.changeset(&CommitScope::All, &default.branch).unwrap();
    assert_eq!(raw.untracked, ["b.txt"]);
    assert_eq!(raw.against, "main");
}

/// A project with No Git has no diff, and no revert: git in its workspace's
/// directory would answer for, and change, a repository in or around its folder.
#[test]
fn a_project_with_no_git_has_no_diff_to_show_or_revert() {
    let repo = Repo::with_base(&[("a.txt", TEN)]);
    repo.write("a.txt", "the user's edit\n");
    repo.write("b.txt", "the user's new file\n");
    project_on("no-git-project", "dev", &repo, "kind: local");
    let config = shelbi_state::projects_dir().unwrap().join("no-git-project.yaml");
    // The workspace's directory is an ordinary one inside the repository.
    let yaml = fs::read_to_string(&config).unwrap();
    let work_dir = yaml.split("work_dir: ").nth(1).unwrap().split(" }").next().unwrap().to_string();
    let yaml = yaml.replace(&format!("work_dir: {work_dir}"), &format!("work_dir: {}", repo.path.display()));
    fs::write(&config, format!("git: {{ host: none }}\n{yaml}")).unwrap();
    fs::create_dir_all(repo.path.join(".shelbi/wt/dev")).unwrap();

    for (kind, task) in [(TargetKind::Workspace, None), (TargetKind::Review, Some("t".to_string()))] {
        let target = DiffTarget { project: "no-git-project".into(), workspace: "dev".into(), kind, task };
        let refused = HostBackend::for_target(&target, no_agent()).err().expect("no backend");
        assert_eq!(refused, shelbi_state::git_host::NO_GIT_DIFF);
        // A window on another machine asks through `answer`.
        let spec = shelbi_app::diff::revert::RevertSpec {
            scope: CommitScope::All,
            path: "a.txt".into(),
            hunk: None,
            fingerprint: 0,
            base: "main".into(),
        };
        let asked = shelbi_app::diff::backend::DiffRequest { target, op: shelbi_app::diff::backend::DiffOp::PlanRevert(spec) };
        match shelbi_app::diff::backend::answer(&asked, no_agent()) {
            shelbi_app::diff::backend::DiffReply::RevertPlanned(Err(why)) => assert_eq!(why, refused),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(fs::read_to_string(repo.path.join("a.txt")).unwrap(), "the user's edit\n");
    assert_eq!(fs::read_to_string(repo.path.join("b.txt")).unwrap(), "the user's new file\n");
}

fn comment(id: &str, path: &str, line: u32, code: &str) -> Comment {
    Comment {
        id: id.into(),
        anchor: Anchor { path: path.into(), side: Side::New, start: line, end: line, code: vec![code.into()] },
        author: Author::human("jlong"),
        body: "why?".into(),
        created_at: chrono::Utc::now(),
        replies: Vec::new(),
        sent: false,
    }
}

fn key(spec: &str) -> KeyChord {
    KeyChord::parse(spec).unwrap()
}

/// Poll until `done`, or fail after a while.
fn wait(session: &mut DiffSession, what: &str, done: impl Fn(&DiffSession) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        session.poll();
        if done(session) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn target_of(kind: TargetKind) -> DiffTarget {
    DiffTarget { project: "fixture".into(), workspace: "alpha".into(), kind, task: Some("t".into()) }
}

fn no_agent() -> shelbi_app::diff::AgentSend {
    Arc::new(|_, _| Err("no agent in this test".to_string()))
}

fn options(watch: Option<Duration>) -> (DiffOptions, Arc<AtomicUsize>) {
    let woken = Arc::new(AtomicUsize::new(0));
    let count = woken.clone();
    (
        DiffOptions {
            author: Author::human("jlong"),
            target: target_of(TargetKind::Workspace),
            watch,
            wake: Arc::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
            }),
        },
        woken,
    )
}

fn session_on(repo: &Repo, store: &Path, kind: TargetKind, watch: Option<Duration>) -> (DiffSession, Arc<AtomicUsize>) {
    let backend: Arc<dyn DiffBackend> = Arc::new(HostBackend::over(
        Host::Local,
        repo.path.to_string_lossy().into_owned(),
        target_of(kind),
        "main",
        DiffStore::at(store),
        no_agent(),
    ));
    let (mut options, woken) = options(watch);
    options.target = target_of(kind);
    (DiffSession::open(move || Ok(backend), options), woken)
}

#[test]
fn a_session_loads_highlights_comments_and_restarts_with_them() {
    let keymap = validate_keymaps_yaml("", None).0.diff;
    let repo = Repo::with_base(&[("src/x.rs", b"fn one() {}\nfn two() {}\n")]);
    repo.write("src/x.rs", "fn one() {}\nfn three() {}\n");
    repo.write("notes.txt", "a\n");
    let first = repo.commit("edit");
    repo.write("later.txt", "b\n");
    repo.commit("later");
    let store = tempfile::tempdir().unwrap();

    let (mut s, woken) = session_on(&repo, store.path(), TargetKind::Review, None);
    assert!(s.state().loading(), "open returns before the read does");
    wait(&mut s, "the changeset", |s| !s.state().loading());
    assert!(woken.load(Ordering::SeqCst) > 0, "the client was woken");
    assert_eq!(s.state().changeset().files.len(), 3);
    wait(&mut s, "highlights", |s| s.state().highlights(2).is_some());

    // Write a comment and a viewed mark, and let them save.
    s.state_mut().goto_file(2);
    s.key(key("] h"), &keymap);
    s.key(key("j"), &keymap);
    let on = s.state().cursor();
    assert!(matches!(s.state().table().rows[on], Row::Line { file: 2, .. }));
    s.key(key("enter"), &keymap);
    for c in "a note".chars() {
        s.key(KeyChord::new(shelbi_state::keymap::Key::Char(c), shelbi_state::keymap::Mods::NONE), &keymap);
    }
    s.key(key("enter"), &keymap);
    s.key(key("m"), &keymap);
    let stored = DiffStore::at(store.path());
    let deadline = Instant::now() + Duration::from_secs(10);
    while (stored.comments().unwrap().comments.is_empty() || stored.viewed().unwrap().files.is_empty())
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(stored.comments().unwrap().comments[0].body, "a note");
    assert_eq!(s.store_error(), None);

    // A refresh still answers when nothing changed.
    s.refresh();
    wait(&mut s, "the refresh", |s| !s.state().loading());

    // One commit at a time.
    let effects = s.key(key("c"), &keymap);
    assert!(effects.is_empty());
    for c in first.chars().take(7) {
        s.key(KeyChord::new(shelbi_state::keymap::Key::Char(c), shelbi_state::keymap::Mods::NONE), &keymap);
    }
    s.key(key("enter"), &keymap);
    assert!(s.state().loading());
    wait(&mut s, "the commit", |s| !s.state().loading());
    assert_eq!(s.state().changeset().scope, CommitScope::Commit(first));
    assert_eq!(s.state().changeset().files.len(), 2);

    // Restart: a new session finds them.
    drop(s);
    let (mut s, _) = session_on(&repo, store.path(), TargetKind::Review, None);
    wait(&mut s, "the comments", |s| !s.state().loading() && !s.state().comments().is_empty());
    wait(&mut s, "the marks", |s| {
        let file = &s.state().changeset().files[2];
        s.state().is_viewed(file)
    });
    assert_eq!(s.state().comments()[0].body, "a note");
    assert!(s.state().table().rows.iter().any(|r| matches!(r, Row::Thread { .. })));
}

#[test]
fn a_workspace_session_follows_the_agents_edits() {
    let repo = Repo::with_base(&[("a.txt", TEN)]);
    let store = tempfile::tempdir().unwrap();
    let (mut s, _) = session_on(&repo, store.path(), TargetKind::Workspace, Some(Duration::from_millis(50)));
    wait(&mut s, "the empty diff", |s| !s.state().loading());
    assert!(s.state().changeset().files.is_empty());

    repo.write("a.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\nten\n");
    wait(&mut s, "the edit", |s| s.state().changeset().files.len() == 1);
    let first_viewed_file = s.state().changeset().files[0].fingerprint;

    // A comment written elsewhere (an agent's reply through the CLI) shows up.
    DiffStore::at(store.path()).apply_comment(&CommentOp::Add(comment("c", "a.txt", 10, "ten"))).unwrap();
    wait(&mut s, "the comment", |s| s.state().comments().len() == 1);
    assert!(s.state().table().rows.iter().any(|r| matches!(r, Row::Thread { .. })));

    repo.write("a.txt", "1\n2\n3\n4\n5\n6\n7\n8\nnine\nten\n");
    wait(&mut s, "the second edit", |s| s.state().changeset().files[0].fingerprint != first_viewed_file);
    assert!(s.state().table().rows.iter().any(|r| matches!(r, Row::Thread { .. })), "the line is still there");
}

#[test]
fn a_hidden_workspace_rests_and_catches_up_when_shown() {
    let repo = Repo::with_base(&[("a.txt", TEN)]);
    let store = tempfile::tempdir().unwrap();
    // An interval a test would never outlast: only showing it again can read.
    let (mut s, _) = session_on(&repo, store.path(), TargetKind::Workspace, Some(Duration::from_secs(600)));
    wait(&mut s, "the empty diff", |s| !s.state().loading());
    s.set_visible(false);
    repo.write("a.txt", "1\n2\n3\n4\n5\n6\n7\n8\n9\nten\n");
    s.set_visible(false);
    std::thread::sleep(Duration::from_millis(50));
    s.poll();
    assert!(s.state().changeset().files.is_empty(), "nobody's looking");
    s.set_visible(true);
    wait(&mut s, "the catch-up", |s| s.state().changeset().files.len() == 1);
}

#[test]
fn a_session_that_cant_read_says_why_and_keeps_going() {
    let dir = tempfile::tempdir().unwrap();
    let store = tempfile::tempdir().unwrap();
    let backend: Arc<dyn DiffBackend> = Arc::new(HostBackend::over(
        Host::Local,
        dir.path().to_string_lossy().into_owned(),
        target_of(TargetKind::Review),
        "main",
        DiffStore::at(store.path()),
        no_agent(),
    ));
    let (options, _) = options(None);
    let mut s = DiffSession::open(move || Ok(backend), options);
    wait(&mut s, "the failure", |s| s.state().error().is_some());
    assert!(!s.state().loading());
    assert!(s.state().table().is_empty());

    let (options2, _) = self::options(None);
    let mut s = DiffSession::open(|| Err("no such project".to_string()), options2);
    wait(&mut s, "the failure", |s| s.state().error().is_some());
    assert_eq!(s.state().error(), Some("no such project"));
}

/// A repository whose diff is 80 files and 5,000 lines of hunks, every one of
/// them an edit or beside one, which is the most work a line can be.
fn large_repo() -> Repo {
    const LINES: usize = 40;
    let repo = Repo::new();
    for i in 0..80 {
        let mut text = String::new();
        for line in 0..LINES {
            text.push_str(&format!("let value_{line} = compute({line}, \"file {i}\");\n"));
        }
        repo.write(&format!("src/module_{i:02}/file.rs"), text);
    }
    repo.commit("base");
    repo.git(&["checkout", "-q", "-b", "feature"]);
    for i in 0..80 {
        let mut text = String::new();
        for line in 0..LINES {
            if line % 3 == 1 {
                text.push_str(&format!("let value_{line} = compute_changed({line}, \"file {i}\");\n"));
                text.push_str(&format!("let extra_{line} = {line} * 2;\n"));
            } else {
                text.push_str(&format!("let value_{line} = compute({line}, \"file {i}\");\n"));
            }
        }
        repo.write(&format!("src/module_{i:02}/file.rs"), text);
    }
    repo.commit("work");
    repo
}

#[test]
fn the_large_diff_opens_in_under_a_second() {
    let repo = large_repo();
    let keymap = validate_keymaps_yaml("", None).0.diff;
    let store = tempfile::tempdir().unwrap();

    // Best of three: the bar is what the code takes, not what a loaded machine
    // lets it have.
    let mut best = Duration::MAX;
    let mut lines = 0;
    for _ in 0..3 {
        let start = Instant::now();
        let (mut s, _) = session_on(&repo, store.path(), TargetKind::Review, None);
        wait(&mut s, "the large diff", |s| !s.state().loading());
        best = best.min(start.elapsed());
        lines = s.state().changeset().line_count();
        assert_eq!(s.state().changeset().files.len(), 80);
        assert!(s.state().table().len() >= lines);

        // Moving through it stays cheap: the table doesn't change, only a slice
        // of it is read.
        let start = Instant::now();
        for _ in 0..200 {
            s.key(key("space"), &keymap);
            assert!(s.state().visible_rows().len() <= 24);
        }
        assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
    }
    assert!(lines >= 5_000, "the fixture is the size it says: {lines} lines");
    eprintln!("{lines} lines in 80 files opened in {best:?}");
    assert!(best < Duration::from_secs(1), "took {best:?}");
}

/// `main`, a parent task's branch with a sibling subtask merged into it, and a
/// subtask cut from the parent. Checked out on the subtask, which changed
/// `mine.txt` only.
fn stacked_repo() -> Repo {
    let repo = Repo::with_base(&[("a.txt", TEN)]);
    repo.git(&["checkout", "-q", "-b", "task/parent"]);
    repo.write("sibling.txt", "a sibling's work\n");
    repo.commit("sibling");
    repo.git(&["checkout", "-q", "-b", "subtask/mine"]);
    repo.write("mine.txt", "this subtask's work\n");
    repo.commit("mine");
    repo
}

fn paths(s: &DiffSession) -> Vec<String> {
    s.state().changeset().files.iter().map(|f| f.path.clone()).collect()
}

#[test]
fn a_subtask_diffs_against_its_parent_and_can_switch_bases() {
    let repo = stacked_repo();
    let store = tempfile::tempdir().unwrap();
    let backend: Arc<dyn DiffBackend> = Arc::new(
        HostBackend::over(
            Host::Local,
            repo.path.to_string_lossy().into_owned(),
            target_of(TargetKind::Review),
            "main",
            DiffStore::at(store.path()),
            no_agent(),
        )
        .with_default(shelbi_app::diff::DefaultBase {
            branch: "task/parent".into(),
            source: shelbi_app::diff::BaseSource::Workflow,
            project_base: "main".into(),
        }),
    );
    let (options, _) = options(None);
    let mut s = DiffSession::open(move || Ok(backend), options);

    // By default: the parent task's branch, so only this subtask's work.
    wait(&mut s, "the first read", |s| !s.state().loading());
    assert_eq!(paths(&s), ["mine.txt"]);
    assert_eq!(s.state().changeset().commits.len(), 1);
    let header = s.state().base_header();
    assert_eq!((header.branch.as_str(), header.is_default), ("task/parent", true));

    // The picker lists the branches, read on the loader.
    let keymap = validate_keymaps_yaml("", None).0.diff;
    s.key(KeyChord::parse("g").unwrap(), &keymap);
    s.key(KeyChord::parse("b").unwrap(), &keymap);
    wait(&mut s, "the branches", |s| s.state().base().branches.is_some());
    let Some(Ok(list)) = &s.state().base().branches else { panic!("{:?}", s.state().base().branches) };
    assert!(list.local.contains(&"main".to_string()) && list.local.contains(&"task/parent".to_string()));
    assert!(!list.local.contains(&"subtask/mine".to_string()), "not the branch checked out");

    // Against main: the sibling's work too, and both commits.
    let effects = s.state_mut().choose_base("main");
    s.carry_out(effects);
    wait(&mut s, "main", |s| !s.state().loading());
    assert_eq!(paths(&s), ["mine.txt", "sibling.txt"]);
    assert_eq!(s.state().changeset().commits.len(), 2);
    assert_eq!(s.state().changeset().against, "main");
    assert!(!s.state().base_header().is_default);

    // A ref that isn't there: the diff stays, the header says why.
    let effects = s.state_mut().choose_base("no-such-branch");
    s.carry_out(effects);
    wait(&mut s, "the refusal", |s| s.state().base().failed.is_some());
    assert_eq!(paths(&s), ["mine.txt", "sibling.txt"]);
    let header = s.state().base_header();
    assert_eq!(header.branch, "main");
    assert!(header.error.unwrap().contains("There's no branch or commit `no-such-branch`"));
    // `r` reads against what's on show, not the ref that failed.
    s.refresh();
    wait(&mut s, "the refresh", |s| !s.state().loading());
    assert_eq!(s.state().changeset().against, "main");

    // A typed commit works as well as a branch.
    let parent = repo.git(&["rev-parse", "task/parent"]);
    let effects = s.state_mut().choose_base(&parent);
    s.carry_out(effects);
    wait(&mut s, "the commit", |s| !s.state().loading() && s.state().changeset().against == parent);
    assert_eq!(paths(&s), ["mine.txt"]);
}

#[test]
fn an_open_prs_base_takes_over_from_the_workflows() {
    use shelbi_app::diff::pr::{PrDetails, PrSource, PrWrite};
    use shelbi_core::{IssuePr, PrState};

    /// A PR open on `main`, though the workflow would merge into the parent.
    struct OpenOnMain;
    impl PrSource for OpenOnMain {
        fn lookup(&self) -> Result<Option<IssuePr>, String> {
            Ok(Some(IssuePr::new(42, None)))
        }
        fn details(&self, _pr: &IssuePr) -> Result<PrDetails, String> {
            Ok(PrDetails {
                number: 42,
                title: "Mine".into(),
                url: "https://github.com/o/r/pull/42".into(),
                body: String::new(),
                author: "ada".into(),
                head: "subtask/mine".into(),
                base: "main".into(),
                state: PrState::Open,
                draft: false,
                reviews: Vec::new(),
                checks: Vec::new(),
                threads: Vec::new(),
                threads_cut: false,
            })
        }
        fn write(&self, _pr: &IssuePr, _change: &PrWrite) -> Result<String, String> {
            Err("read only".into())
        }
    }

    let repo = stacked_repo();
    let store = tempfile::tempdir().unwrap();
    let backend: Arc<dyn DiffBackend> = Arc::new(
        HostBackend::over(
            Host::Local,
            repo.path.to_string_lossy().into_owned(),
            target_of(TargetKind::Review),
            "main",
            DiffStore::at(store.path()),
            no_agent(),
        )
        .with_default(shelbi_app::diff::DefaultBase {
            branch: "task/parent".into(),
            source: shelbi_app::diff::BaseSource::Workflow,
            project_base: "main".into(),
        })
        .with_pr(Arc::new(OpenOnMain)),
    );
    let (options, _) = options(None);
    let mut s = DiffSession::open(move || Ok(backend), options);
    wait(&mut s, "the PR's base", |s| !s.state().loading() && s.state().changeset().against == "main");
    assert_eq!(paths(&s), ["mine.txt", "sibling.txt"]);
    let header = s.state().base_header();
    assert_eq!((header.is_default, header.note.as_str()), (true, "PR #42 base · default"));
}

/// A picture that's only a header: nothing here decodes one.
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    b.extend(width.to_be_bytes());
    b.extend(height.to_be_bytes());
    // Not text in any encoding.
    b.extend([0, 0xff, 0xfe, b'\r', b'\n', 0]);
    b
}

fn spec(path: &str, rev: Option<&str>) -> ImageSpec {
    ImageSpec { path: path.into(), rev: rev.map(str::to_string) }
}

#[test]
fn a_changed_images_versions_are_read_whole() {
    let repo = Repo::with_base(&[("art/a b.png", &png(1, 1))]);
    let base = repo.git(&["rev-parse", "HEAD"]);
    repo.write("art/a b.png", png(2, 2));
    let head = repo.commit("redraw");
    repo.write("art/a b.png", png(3, 3));
    let git = repo.runner();
    assert_eq!(read_image(&git, &spec("art/a b.png", Some(&base))).unwrap(), png(1, 1));
    assert_eq!(read_image(&git, &spec("art/a b.png", Some(&head))).unwrap(), png(2, 2));
    assert_eq!(read_image(&git, &spec("art/a b.png", None)).unwrap(), png(3, 3));
}

#[test]
fn an_image_read_stays_in_the_worktree_and_within_its_limit() {
    let repo = Repo::with_base(&[("a.png", &png(1, 1))]);
    let head = repo.git(&["rev-parse", "HEAD"]);
    let git = repo.runner();
    let why = |path: &str, rev: Option<&str>| read_image(&git, &spec(path, rev)).unwrap_err();
    for path in ["../a.png", "/etc/hosts", "", "art/../../a.png", "a\0b"] {
        assert!(why(path, None).contains("isn't a path in the worktree"), "{path:?}");
    }
    for rev in ["--output=x", "HEAD", "main", ""] {
        assert!(why("a.png", Some(rev)).contains("isn't a commit id"), "{rev:?}");
    }
    assert!(!why("none.png", Some(&head)).is_empty());
    assert!(!why("none.png", None).is_empty());
    fs::create_dir(repo.path.join("dir.png")).unwrap();
    assert!(!why("dir.png", None).is_empty());

    repo.write("big.png", vec![0u8; MAX_IMAGE_BYTES + 1]);
    assert!(why("big.png", None).contains("too large"));
    let big = repo.commit("big");
    assert!(why("big.png", Some(&big)).contains("too large"));
}

#[test]
#[cfg(unix)]
fn an_image_read_doesnt_follow_a_link_out_of_the_worktree() {
    let elsewhere = tempfile::tempdir().unwrap();
    fs::write(elsewhere.path().join("secret.png"), png(9, 9)).unwrap();
    let repo = Repo::with_base(&[("a.png", &png(1, 1))]);
    std::os::unix::fs::symlink(elsewhere.path().join("secret.png"), repo.path.join("link.png")).unwrap();
    assert!(read_image(&repo.runner(), &spec("link.png", None)).is_err());
}

#[test]
#[cfg(unix)] // over ssh: unsupported from a Windows hub
fn an_image_reads_the_same_over_ssh() {
    fake_ssh();
    let repo = Repo::with_base(&[("it's a.png", &png(1, 1))]);
    let base = repo.git(&["rev-parse", "HEAD"]);
    repo.write("it's a.png", png(2, 2));
    repo.write("big.png", vec![0u8; MAX_IMAGE_BYTES + 1]);
    let ssh = HostGit { host: Host::Ssh { host: "fixture-host".into() }, worktree: repo.path.to_string_lossy().into_owned() };
    assert_eq!(read_image(&ssh, &spec("it's a.png", Some(&base))).unwrap(), png(1, 1));
    assert_eq!(read_image(&ssh, &spec("it's a.png", None)).unwrap(), png(2, 2));
    assert!(read_image(&ssh, &spec("big.png", None)).unwrap_err().contains("too large"));
    assert!(!read_image(&ssh, &spec("none.png", None)).unwrap_err().is_empty());
}

#[test]
fn a_session_shows_images_from_each_side_of_every_scope() {
    let repo = Repo::with_base(&[("both.png", &png(10, 10)), ("gone.png", &png(11, 11))]);
    repo.write("both.png", png(20, 20));
    let sha = repo.commit("redraw");
    repo.write("both.png", png(30, 30));
    repo.write("new.png", png(31, 31));
    fs::remove_file(repo.path.join("gone.png")).unwrap();
    let store = tempfile::tempdir().unwrap();
    let setup =
        || Some(ImageSetup { width: 800.0, row: 10.0, gap: 10.0, max_side: 1_000, formats: &[ImageFormat::Png] });
    /// Each previewed file with its widths, before and after.
    fn sides(s: &DiffSession) -> Vec<(String, Option<u32>, Option<u32>)> {
        let state = s.state();
        let width = |image: Option<&DiffImage>| image.map(|i| i.width);
        let files = state.changeset().files.iter().enumerate();
        let mut sides: Vec<_> = files
            .filter_map(|(i, f)| {
                let preview = state.image_preview(i as u32)?;
                Some((f.path.clone(), width(preview.old.image()), width(preview.new.image())))
            })
            .collect();
        sides.sort();
        sides
    }
    let show = |kind: TargetKind, scope: CommitScope, expected: &[(&str, Option<u32>, Option<u32>)]| {
        let (mut s, _) = session_on(&repo, store.path(), kind, None);
        wait(&mut s, "the changeset", |s| !s.state().loading());
        if scope != CommitScope::All {
            let effects = s.state_mut().choose_scope(scope.clone());
            s.carry_out(effects);
            wait(&mut s, "the scope", |s| s.state().changeset().scope == scope);
        }
        s.state_mut().set_viewport(60);
        s.set_images(setup());
        wait(&mut s, "the images", |s| sides(s).len() == expected.len());
        let expected: Vec<_> = expected.iter().map(|(p, a, b)| (p.to_string(), *a, *b)).collect();
        assert_eq!(sides(&s), expected, "{kind:?} {scope:?}");
        s
    };
    show(TargetKind::Review, CommitScope::All, &[("both.png", Some(10), Some(20))]);
    show(TargetKind::Review, CommitScope::Commit(sha), &[("both.png", Some(10), Some(20))]);
    let worktree = [("gone.png", Some(11), None), ("new.png", None, Some(31))];
    show(
        TargetKind::Workspace,
        CommitScope::Uncommitted,
        &[("both.png", Some(20), Some(30)), worktree[0], worktree[1]],
    );
    let mut s = show(
        TargetKind::Workspace,
        CommitScope::All,
        &[("both.png", Some(10), Some(30)), worktree[0], worktree[1]],
    );

    // Edited again while it's on show, the picture follows.
    repo.write("both.png", png(40, 40));
    s.refresh();
    let deadline = Instant::now() + Duration::from_secs(30);
    while sides(&s).first().map(|(_, _, new)| *new) != Some(Some(40)) {
        assert!(Instant::now() < deadline, "the preview kept the old picture: {:?}", sides(&s));
        s.poll();
        s.set_images(setup());
        std::thread::sleep(Duration::from_millis(5));
    }
}
