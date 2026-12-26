//! Reads the files a worker leaves in its worktree for the hub to save or
//! post: `.shelbi/result.md`, `.shelbi/pr-body.md`, `.shelbi/review-path`, and
//! the stamp naming the task they belong to.
//!
//! [`read`] takes a file only when it is an ordinary one, in the worktree's own
//! `.shelbi` folder, no larger than its [`WorkerFile::limit`]. Anything else is
//! [`Refused`](WorktreeFile::Refused) with a [`NotTaken`] that says why, in
//! words the worker can act on.
//!
//! On this machine the file is opened once, and what is checked is the open
//! file itself, so what was checked is what is read. On another machine a short
//! `sh` script does the same checks over SSH, before and after it reads.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};

use shelbi_core::Host;

const SHELBI_DIR: &str = ".shelbi";

/// How long a read on another machine may take.
const REMOTE_READ_DEADLINE: std::time::Duration = std::time::Duration::from_secs(60);

/// A file a worker (or, for [`TASK_STAMP`], dispatch) leaves in `.shelbi/`.
#[derive(Debug)]
pub(crate) struct WorkerFile {
    /// Relative to the worktree: `.shelbi/<name>`.
    pub path: &'static str,
    /// The largest file taken, in bytes.
    pub limit: u64,
}

pub(crate) const RESULT: WorkerFile =
    WorkerFile { path: shelbi_core::RESULT_WORKTREE_PATH, limit: 256 * 1024 };
pub(crate) const PR_BODY: WorkerFile =
    WorkerFile { path: crate::git::PR_BODY_WORKTREE_PATH, limit: 256 * 1024 };
pub(crate) const TASK_STAMP: WorkerFile =
    WorkerFile { path: crate::git::PR_BODY_TASK_WORKTREE_PATH, limit: 4 * 1024 };
pub(crate) const REVIEW_PATH: WorkerFile = WorkerFile { path: ".shelbi/review-path", limit: 4 * 1024 };

impl WorkerFile {
    fn name(&self) -> &'static str {
        self.path.rsplit('/').next().unwrap_or(self.path)
    }
}

/// What reading a [`WorkerFile`] came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorktreeFile {
    Missing,
    Found(String),
    /// There is something there, but not a file the hub takes.
    Refused(NotTaken),
    /// The worktree couldn't be asked, so nothing is known about the file.
    Unreadable(String),
}

/// Why a file wasn't taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NotTaken {
    /// `.shelbi` itself is a link.
    LinkedFolder,
    Link,
    /// The file has a second name somewhere.
    HardLink,
    Folder,
    /// A pipe, a socket or a device.
    Special,
    TooBig,
    /// The hub isn't allowed to open it.
    Denied,
}

impl NotTaken {
    /// A short name for the reason, to tell one refusal from another.
    pub(crate) fn token(&self) -> &'static str {
        match self {
            NotTaken::LinkedFolder => "linked-folder",
            NotTaken::Link => "link",
            NotTaken::HardLink => "hard-link",
            NotTaken::Folder => "folder",
            NotTaken::Special => "special",
            NotTaken::TooBig => "too-big",
            NotTaken::Denied => "denied",
        }
    }

    /// What is wrong with `file` and how to put it right, for the worker.
    pub(crate) fn describe(&self, file: &WorkerFile) -> String {
        let path = file.path;
        let kib = file.limit / 1024;
        let ordinary = "Replace it with an ordinary file that holds the text itself.";
        match self {
            NotTaken::LinkedFolder => format!(
                "`{SHELBI_DIR}` in your workspace is a link, so Shelbi didn't read `{path}`. Replace the link \
                 with an ordinary folder that holds the files."
            ),
            NotTaken::Link => format!("`{path}` is a link, so Shelbi didn't read it. {ordinary}"),
            NotTaken::HardLink => format!(
                "`{path}` is a hard link to a file that has another name, so Shelbi didn't read it. {ordinary}"
            ),
            NotTaken::Folder => format!("`{path}` is a folder, so Shelbi didn't read it. {ordinary}"),
            NotTaken::Special => {
                format!("`{path}` is a pipe, a socket or a device, so Shelbi didn't read it. {ordinary}")
            }
            NotTaken::TooBig => {
                format!("`{path}` is over {kib} KiB, so Shelbi didn't take it. Shorten it to {kib} KiB or less.")
            }
            NotTaken::Denied => format!(
                "`{path}` can't be opened: its permissions don't allow it. Make it a file your user can read."
            ),
        }
    }
}

/// Read `file` from `worktree` on `host`.
pub(crate) fn read(host: &Host, worktree: &Path, file: &WorkerFile) -> WorktreeFile {
    let read = if host.is_local() { read_here(worktree, file) } else { read_by_script(host, worktree, file) };
    match &read {
        // What the worker was told no longer holds: a later refusal is news.
        WorktreeFile::Missing | WorktreeFile::Found(_) => {
            told().remove(&told_key(host, worktree, file));
        }
        WorktreeFile::Refused(why) => {
            tracing::debug!(worktree = %worktree.display(), file = file.path, reason = why.token(), "worktree file not taken");
        }
        WorktreeFile::Unreadable(why) => {
            tracing::debug!(worktree = %worktree.display(), file = file.path, error = %why, "reading a worktree file failed");
        }
    }
    read
}

/// [`read`], counting `file` only when the worktree is stamped for `task_id`
/// (`git::claim_worktree_pr_body`): one another task left is
/// [`Missing`](WorktreeFile::Missing).
pub(crate) fn read_for_task(host: &Host, worktree: &Path, file: &WorkerFile, task_id: &str) -> WorktreeFile {
    let read = read(host, worktree, file);
    match read {
        WorktreeFile::Missing | WorktreeFile::Unreadable(_) => read,
        // The stamp is behind the same link, so it can't vouch for anything.
        WorktreeFile::Refused(NotTaken::LinkedFolder) => read,
        WorktreeFile::Found(_) | WorktreeFile::Refused(_) => {
            if crate::git::read_pr_body_task(host, worktree).as_deref() == Some(task_id) {
                read
            } else {
                WorktreeFile::Missing
            }
        }
    }
}

type ToldKey = (Option<String>, PathBuf, &'static str);

/// The refusals workers have been told about, by file: `<task>:<reason>`.
static TOLD: LazyLock<Mutex<HashMap<ToldKey, String>>> = LazyLock::new(Mutex::default);

fn told() -> MutexGuard<'static, HashMap<ToldKey, String>> {
    TOLD.lock().unwrap_or_else(|p| p.into_inner())
}

fn told_key(host: &Host, worktree: &Path, file: &WorkerFile) -> ToldKey {
    let machine = match host {
        Host::Local => None,
        Host::Ssh { host } => Some(host.clone()),
    };
    (machine, worktree.to_path_buf(), file.path)
}

/// Tell `task_id`'s worker that `file` wasn't taken: what is wrong with it,
/// then `and_so`. Said once for as long as the file stays the way it is.
pub(crate) fn tell_worker_once(
    host: &Host,
    worktree: &Path,
    file: &WorkerFile,
    task_id: &str,
    why: &NotTaken,
    and_so: &str,
) {
    let token = format!("{task_id}:{}", why.token());
    let before = told().insert(told_key(host, worktree, file), token.clone());
    if before.as_deref() == Some(token.as_str()) {
        return;
    }
    tracing::warn!(task = %task_id, file = file.path, reason = why.token(), "worktree file not taken; telling the worker");
    let message = format!("{} {and_so}", why.describe(file));
    crate::workspace::push_worker_directive(host, worktree, task_id, message.trim_end());
}

/// Read what is left of an open, checked `opened`, up to `file`'s limit.
fn read_open(opened: &std::fs::File, file: &WorkerFile) -> WorktreeFile {
    use std::io::Read;
    let mut bytes = Vec::new();
    match opened.take(file.limit + 1).read_to_end(&mut bytes) {
        Ok(_) => found(bytes, file),
        Err(e) => WorktreeFile::Unreadable(e.to_string()),
    }
}

fn found(bytes: Vec<u8>, file: &WorkerFile) -> WorktreeFile {
    if bytes.len() as u64 > file.limit {
        return WorktreeFile::Refused(NotTaken::TooBig);
    }
    WorktreeFile::Found(String::from_utf8_lossy(&bytes).into_owned())
}

/// A failed open of something that is there.
fn not_opened(e: std::io::Error) -> WorktreeFile {
    if e.kind() == std::io::ErrorKind::PermissionDenied {
        WorktreeFile::Refused(NotTaken::Denied)
    } else {
        WorktreeFile::Unreadable(e.to_string())
    }
}

/// Each step is opened from the one before it without following a link, and
/// the file's kind is asked of the open file.
#[cfg(unix)]
fn read_here(worktree: &Path, file: &WorkerFile) -> WorktreeFile {
    use std::ffi::CString;
    use std::fs::File;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::MetadataExt;

    fn open_at(dir: &File, name: &CString, flags: libc::c_int) -> std::io::Result<File> {
        let flags = flags | libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `dir` is open and `name` is NUL-terminated for the call.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `fd` was just opened and has no other owner.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    /// What `name` is, not following a link. `None` when there is nothing.
    fn kind_at(dir: &File, name: &CString) -> Option<libc::mode_t> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: as in `open_at`; `stat` is only read once the call filled it.
        unsafe {
            (libc::fstatat(dir.as_raw_fd(), name.as_ptr(), stat.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW) == 0)
                .then(|| stat.assume_init().st_mode & libc::S_IFMT)
        }
    }

    let name = |s: &str| CString::new(s).expect("a fixed name has no NUL");
    let root = match File::open(worktree) {
        Ok(root) => root,
        Err(e) => return WorktreeFile::Unreadable(e.to_string()),
    };
    let shelbi = name(SHELBI_DIR);
    let dir = match open_at(&root, &shelbi, libc::O_DIRECTORY) {
        Ok(dir) => dir,
        Err(e) => {
            return match kind_at(&root, &shelbi) {
                Some(libc::S_IFLNK) => WorktreeFile::Refused(NotTaken::LinkedFolder),
                Some(libc::S_IFDIR) => not_opened(e),
                _ => WorktreeFile::Missing,
            }
        }
    };
    let leaf = name(file.name());
    // `O_NONBLOCK`: opening a pipe nobody writes to would wait for a writer.
    let opened = match open_at(&dir, &leaf, libc::O_NONBLOCK | libc::O_NOCTTY) {
        Ok(opened) => opened,
        Err(e) => {
            return match kind_at(&dir, &leaf) {
                None => WorktreeFile::Missing,
                Some(libc::S_IFLNK) => WorktreeFile::Refused(NotTaken::Link),
                Some(libc::S_IFREG | libc::S_IFDIR) => not_opened(e),
                Some(_) => WorktreeFile::Refused(NotTaken::Special),
            }
        }
    };
    let meta = match opened.metadata() {
        Ok(meta) => meta,
        Err(e) => return WorktreeFile::Unreadable(e.to_string()),
    };
    if meta.is_dir() {
        return WorktreeFile::Refused(NotTaken::Folder);
    }
    if !meta.is_file() {
        return WorktreeFile::Refused(NotTaken::Special);
    }
    // None at all is a file the worker replaced since: still its own words.
    if meta.nlink() > 1 {
        return WorktreeFile::Refused(NotTaken::HardLink);
    }
    read_open(&opened, file)
}

/// The file is opened without following a link in its last step; where the open
/// file really is then says whether `.shelbi` was one.
#[cfg(windows)]
fn read_here(worktree: &Path, file: &WorkerFile) -> WorktreeFile {
    use std::fs::File;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, GetFinalPathNameByHandleW, BY_HANDLE_FILE_INFORMATION,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };

    fn open(path: &Path, flags: u32) -> std::io::Result<File> {
        // Backup semantics open a folder too, so one is told from a missing file.
        std::fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS | flags).open(path)
    }

    /// Where the open `file` is, with every link on the way resolved.
    fn real_path(file: &File) -> std::io::Result<String> {
        let mut buf = vec![0u16; 512];
        loop {
            // SAFETY: the handle is open and `buf` is as long as it is said to be.
            let len = unsafe {
                GetFinalPathNameByHandleW(file.as_raw_handle() as HANDLE, buf.as_mut_ptr(), buf.len() as u32, 0)
            } as usize;
            if len == 0 {
                return Err(std::io::Error::last_os_error());
            }
            if len < buf.len() {
                return Ok(String::from_utf16_lossy(&buf[..len]));
            }
            buf.resize(len + 1, 0);
        }
    }

    fn names(file: &File) -> std::io::Result<u32> {
        let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        // SAFETY: the handle is open; `info` is only read once the call filled it.
        unsafe {
            if GetFileInformationByHandle(file.as_raw_handle() as HANDLE, info.as_mut_ptr()) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(info.assume_init().nNumberOfLinks)
        }
    }

    let root = match open(worktree, 0) {
        Ok(root) => root,
        Err(e) => return WorktreeFile::Unreadable(e.to_string()),
    };
    let shelbi = worktree.join(SHELBI_DIR);
    let opened = match open(&shelbi.join(file.name()), FILE_FLAG_OPEN_REPARSE_POINT) {
        Ok(opened) => opened,
        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
            let linked = std::fs::symlink_metadata(&shelbi).is_ok_and(|m| m.file_type().is_symlink());
            return if linked { WorktreeFile::Refused(NotTaken::LinkedFolder) } else { WorktreeFile::Missing };
        }
        Err(e) => return not_opened(e),
    };
    let asked = opened
        .metadata()
        .and_then(|meta| Ok((meta, real_path(&root)?, real_path(&opened)?, names(&opened)?)));
    let (meta, root, real, names) = match asked {
        Ok(asked) => asked,
        Err(e) => return WorktreeFile::Unreadable(e.to_string()),
    };
    let expected = format!("{}\\{SHELBI_DIR}\\{}", root.trim_end_matches('\\'), file.name());
    if !real.eq_ignore_ascii_case(&expected) {
        return WorktreeFile::Refused(NotTaken::LinkedFolder);
    }
    if meta.file_type().is_symlink() {
        return WorktreeFile::Refused(NotTaken::Link);
    }
    if meta.is_dir() {
        return WorktreeFile::Refused(NotTaken::Folder);
    }
    if names > 1 {
        return WorktreeFile::Refused(NotTaken::HardLink);
    }
    read_open(&opened, file)
}

/// `$1` is the worktree, `$2` the file under it and `$3` how many bytes to
/// print. The exit codes are [`read_by_script`]'s.
const READ_SCRIPT: &str = r#"cd "$1" || exit 50
look() {
  if [ -L .shelbi ]; then exit 41; fi
  if [ -L "$2" ]; then exit 42; fi
  if [ ! -e "$2" ]; then exit 40; fi
  if [ -d "$2" ]; then exit 43; fi
  if [ ! -f "$2" ]; then exit 44; fi
  if [ -z "$(find "$2" -links 1)" ]; then exit 45; fi
  if [ ! -r "$2" ]; then exit 46; fi
}
look "$@"
head -c "$3" "$2" || exit 51
look "$@""#;

/// Read `file` with [`READ_SCRIPT`] on `host`.
fn read_by_script(host: &Host, worktree: &Path, file: &WorkerFile) -> WorktreeFile {
    let worktree = worktree.to_string_lossy();
    let most = (file.limit + 1).to_string();
    let argv = ["sh", "-c", READ_SCRIPT, "sh", worktree.as_ref(), file.path, most.as_str()];
    let out = match shelbi_ssh::run_with_deadline(host, argv, REMOTE_READ_DEADLINE) {
        Ok(out) => out,
        Err(e) => return WorktreeFile::Unreadable(e.to_string()),
    };
    match out.status.code() {
        Some(0) => found(out.stdout, file),
        Some(40) => WorktreeFile::Missing,
        Some(41) => WorktreeFile::Refused(NotTaken::LinkedFolder),
        Some(42) => WorktreeFile::Refused(NotTaken::Link),
        Some(43) => WorktreeFile::Refused(NotTaken::Folder),
        Some(44) => WorktreeFile::Refused(NotTaken::Special),
        Some(45) => WorktreeFile::Refused(NotTaken::HardLink),
        Some(46) => WorktreeFile::Refused(NotTaken::Denied),
        _ => WorktreeFile::Unreadable(shelbi_ssh::describe_failure(host, &out)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A worktree with an empty `.shelbi`, beside a file and a folder that
    /// aren't in it.
    struct Fixture {
        root: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Fixture {
            Fixture::at(tempfile::tempdir().unwrap())
        }

        fn at(root: tempfile::TempDir) -> Fixture {
            std::fs::create_dir_all(root.path().join("wt/.shelbi")).unwrap();
            std::fs::create_dir_all(root.path().join("outside")).unwrap();
            std::fs::write(root.path().join("outside/result.md"), "outside").unwrap();
            Fixture { root }
        }

        fn wt(&self) -> PathBuf {
            self.root.path().join("wt")
        }

        fn file(&self) -> PathBuf {
            self.wt().join(".shelbi").join("result.md")
        }

        fn outside(&self) -> PathBuf {
            self.root.path().join("outside")
        }

        /// The read of this machine and, where there is an `sh` to run it, the
        /// one of another: they must agree.
        fn read(&self) -> WorktreeFile {
            let here = read_here(&self.wt(), &RESULT);
            #[cfg(unix)]
            assert_eq!(read_by_script(&Host::Local, &self.wt(), &RESULT), here, "the two reads disagree");
            here
        }
    }

    fn refused(read: WorktreeFile) -> NotTaken {
        match read {
            WorktreeFile::Refused(why) => why,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn an_ordinary_file_is_read_and_a_missing_one_is_missing() {
        let f = Fixture::new();
        assert_eq!(f.read(), WorktreeFile::Missing);
        std::fs::write(f.file(), "Deployed.\n\nIt's \"live\".\n").unwrap();
        assert_eq!(f.read(), WorktreeFile::Found("Deployed.\n\nIt's \"live\".\n".into()));
        std::fs::write(f.file(), "").unwrap();
        assert_eq!(f.read(), WorktreeFile::Found(String::new()));
        std::fs::remove_dir_all(f.wt().join(".shelbi")).unwrap();
        assert_eq!(f.read(), WorktreeFile::Missing);
    }

    #[test]
    fn a_worktree_that_is_gone_says_nothing_about_the_file() {
        let f = Fixture::new();
        std::fs::remove_dir_all(f.wt()).unwrap();
        assert!(matches!(read_here(&f.wt(), &RESULT), WorktreeFile::Unreadable(_)));
        #[cfg(unix)]
        assert!(matches!(read_by_script(&Host::Local, &f.wt(), &RESULT), WorktreeFile::Unreadable(_)));
    }

    #[test]
    fn a_file_is_taken_up_to_its_limit() {
        let f = Fixture::new();
        std::fs::write(f.file(), vec![b'a'; RESULT.limit as usize]).unwrap();
        assert!(matches!(f.read(), WorktreeFile::Found(text) if text.len() as u64 == RESULT.limit));
        std::fs::write(f.file(), vec![b'a'; RESULT.limit as usize + 1]).unwrap();
        assert_eq!(refused(f.read()), NotTaken::TooBig);
    }

    #[test]
    fn a_folder_is_refused() {
        let f = Fixture::new();
        std::fs::create_dir(f.file()).unwrap();
        assert_eq!(refused(f.read()), NotTaken::Folder);
    }

    #[test]
    fn a_hard_link_is_refused() {
        let f = Fixture::new();
        std::fs::hard_link(f.outside().join("result.md"), f.file()).unwrap();
        assert_eq!(refused(f.read()), NotTaken::HardLink);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_refused_wherever_it_points() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        std::fs::write(f.wt().join("notes.md"), "in the worktree").unwrap();
        for target in [
            f.outside().join("result.md"),
            f.wt().join("notes.md"),
            f.outside(),
            "/dev/zero".into(),
            f.root.path().join("nowhere"),
        ] {
            symlink(&target, f.file()).unwrap();
            assert_eq!(refused(f.read()), NotTaken::Link, "{}", target.display());
            std::fs::remove_file(f.file()).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_shelbi_folder_is_refused_wherever_it_points() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        let shelbi = f.wt().join(".shelbi");
        std::fs::remove_dir(&shelbi).unwrap();
        std::fs::create_dir(f.wt().join("inside")).unwrap();
        for target in [f.outside(), f.wt().join("inside"), f.root.path().join("nowhere")] {
            symlink(&target, &shelbi).unwrap();
            assert_eq!(refused(f.read()), NotTaken::LinkedFolder, "{}", target.display());
            std::fs::remove_file(&shelbi).unwrap();
        }
    }

    /// Neither waits for a writer, nor for an end that never comes.
    #[cfg(unix)]
    #[test]
    fn a_pipe_and_a_socket_are_refused_at_once() {
        // Short, because a socket's path can't be long.
        let f = Fixture::at(tempfile::Builder::new().prefix("s").tempdir_in("/tmp").unwrap());
        let status = std::process::Command::new("mkfifo").arg(f.file()).status().unwrap();
        assert!(status.success());
        assert_eq!(refused(f.read()), NotTaken::Special);
        std::fs::remove_file(f.file()).unwrap();
        let _listener = std::os::unix::net::UnixListener::bind(f.file()).unwrap();
        assert_eq!(refused(f.read()), NotTaken::Special);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_the_hub_may_not_open_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: no arguments, no memory.
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("skipping: root may open anything");
            return;
        }
        let f = Fixture::new();
        std::fs::write(f.file(), "Done.").unwrap();
        std::fs::set_permissions(f.file(), std::fs::Permissions::from_mode(0o000)).unwrap();
        assert_eq!(refused(f.read()), NotTaken::Denied);
    }

    /// The name can change hands while it is being read. Whichever of the two
    /// the read finds, it never returns the text outside the worktree.
    #[cfg(unix)]
    #[test]
    fn a_name_that_keeps_changing_never_yields_what_a_link_points_to() {
        use std::os::unix::fs::symlink;
        use std::sync::atomic::{AtomicBool, Ordering};
        let f = Fixture::new();
        let (wt, outside) = (f.wt(), f.outside());
        std::fs::write(f.file(), "mine").unwrap();
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let next = wt.join(".shelbi/next");
                while !stop.load(Ordering::Relaxed) {
                    symlink(outside.join("result.md"), &next).unwrap();
                    std::fs::rename(&next, f.file()).unwrap();
                    std::fs::write(&next, "mine").unwrap();
                    std::fs::rename(&next, f.file()).unwrap();
                }
            });
            let reads: Vec<_> = (0..20_000).map(|_| read_here(&wt, &RESULT)).collect();
            stop.store(true, Ordering::Relaxed);
            let texts = |read: &&WorktreeFile| matches!(read, WorktreeFile::Found(_));
            assert!(reads.iter().filter(texts).all(|r| *r == WorktreeFile::Found("mine".into())));
            assert!(reads.iter().any(|r| texts(&r)), "it never found the file");
            assert!(reads.contains(&WorktreeFile::Refused(NotTaken::Link)), "it never found the link");
        });
    }

    #[cfg(windows)]
    #[test]
    fn links_and_junctions_are_refused() {
        let f = Fixture::new();
        // Making a symbolic link needs a right not every account has.
        if std::os::windows::fs::symlink_file(f.outside().join("result.md"), f.file()).is_ok() {
            assert_eq!(refused(f.read()), NotTaken::Link);
            std::fs::remove_file(f.file()).unwrap();
        } else {
            eprintln!("skipping the symbolic link: not allowed to make one");
        }
        let shelbi = f.wt().join(".shelbi");
        std::fs::remove_dir(&shelbi).unwrap();
        for target in [f.outside(), f.wt().join("inside")] {
            std::fs::create_dir_all(&target).unwrap();
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&shelbi)
                .arg(&target)
                .output()
                .unwrap();
            assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
            assert_eq!(refused(f.read()), NotTaken::LinkedFolder, "{}", target.display());
            std::fs::remove_dir(&shelbi).unwrap();
        }
    }

    #[test]
    fn a_file_left_by_another_task_is_missing() {
        let f = Fixture::new();
        std::fs::write(f.file(), "Done.").unwrap();
        let read = |task: &str| read_for_task(&Host::Local, &f.wt(), &RESULT, task);
        assert_eq!(read("mine"), WorktreeFile::Missing, "no stamp");
        std::fs::write(f.wt().join(TASK_STAMP.path), "mine\n").unwrap();
        assert_eq!(read("mine"), WorktreeFile::Found("Done.".into()));
        assert_eq!(read("another"), WorktreeFile::Missing);
    }

    #[test]
    fn every_refusal_names_the_file_and_what_to_do() {
        for why in [
            NotTaken::LinkedFolder,
            NotTaken::Link,
            NotTaken::HardLink,
            NotTaken::Folder,
            NotTaken::Special,
            NotTaken::TooBig,
            NotTaken::Denied,
        ] {
            let words = why.describe(&RESULT);
            assert!(words.contains("`.shelbi/result.md`"), "{words}");
            assert!(["Replace", "Shorten", "Make"].iter().any(|verb| words.contains(verb)), "{words}");
        }
        assert!(NotTaken::TooBig.describe(&REVIEW_PATH).contains("over 4 KiB"));
    }
}
