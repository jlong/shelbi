use std::fs;
use std::path::PathBuf;

use shelbi_core::platform::{try_lock_file, unlock_file, LockKind};

use super::*;

/// A build folder with two profiles, as cargo lays it out.
struct Built {
    _base: tempfile::TempDir,
    target: PathBuf,
    holding: PathBuf,
}

impl Built {
    fn new() -> Self {
        let base = tempfile::tempdir().unwrap();
        // A space, as in a home folder's name.
        let target = base.path().join("my repo/target");
        let holding = base.path().join("my repo/.shelbi/cache");
        for profile in ["debug", "aarch64-apple-darwin/release"] {
            fs::create_dir_all(target.join(profile).join("deps")).unwrap();
            for lock in [".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock"] {
                fs::write(target.join(profile).join(lock), "").unwrap();
            }
        }
        Self { _base: base, target, holding }
    }

    fn clear(&self) -> Cleared {
        clear(&Host::Local, &self.target, &self.holding).unwrap()
    }

    fn held(&self) -> usize {
        fs::read_dir(&self.holding).map(|d| d.count()).unwrap_or(0)
    }
}

#[test]
fn an_unused_folder_is_cleared() {
    let built = Built::new();
    assert_eq!(built.clear(), Cleared::Yes);
    assert!(!built.target.exists());
    assert_eq!(built.held(), 0, "the moved copy is deleted too");
}

#[test]
fn a_folder_without_cargo_locks_is_cleared() {
    let built = Built::new();
    fs::remove_dir_all(&built.target).unwrap();
    fs::create_dir_all(built.target.join("debug")).unwrap();
    assert_eq!(built.clear(), Cleared::Yes);
    assert!(!built.target.exists());
}

#[test]
fn what_an_interrupted_cleanup_left_is_deleted() {
    let built = Built::new();
    fs::create_dir_all(built.holding.join("cleared-target-1-0/debug")).unwrap();
    fs::create_dir_all(built.holding.join("zen-node")).unwrap();
    delete_cleared(&Host::Local, &built.holding).unwrap();
    assert_eq!(built.held(), 1, "only the other cache is left");
    assert!(built.holding.join("zen-node").exists());
}

/// Both kinds: cargo holds some of its locks shared.
#[test]
fn a_cargo_lock_held_in_any_profile_folder_keeps_the_folder() {
    let built = Built::new();
    for lock in [
        "debug/.cargo-lock",
        "debug/.cargo-artifact-lock",
        "aarch64-apple-darwin/release/.cargo-lock",
        "aarch64-apple-darwin/release/.cargo-build-lock",
    ] {
        for shared in [false, true] {
            let file = fs::File::options().read(true).write(true).open(built.target.join(lock)).unwrap();
            let kind = if shared { LockKind::Shared } else { LockKind::Exclusive };
            assert!(try_lock_file(&file, kind).unwrap());
            let said = built.clear();
            // Dropping the file isn't enough: a child another test is starting
            // right now shares the lock until its own program runs.
            unlock_file(&file).unwrap();
            let Cleared::InUse(why) = said else { panic!("{lock} was held: {said:?}") };
            #[cfg(unix)]
            assert!(why.contains(lock), "{why}");
            #[cfg(windows)]
            let _ = why;
            assert!(built.target.join("debug/deps").exists());
        }
    }
    assert_eq!(built.clear(), Cleared::Yes, "cleared once the locks are free");
}

/// A copy of this test binary, running [`runs_until_its_input_ends`] until it is
/// dropped. A copy of a system program won't do: macOS kills it moments after it
/// starts, and where `sleep` is one of many tools in one file, it won't run under
/// another name.
#[cfg(unix)]
struct Running(std::process::Child);

#[cfg(unix)]
impl Running {
    fn start(program: &std::path::Path) -> Self {
        use std::io::Read;
        use std::process::{Command, Stdio};
        // Copied by another process: Linux won't start a file that is open for
        // writing, and a child another test starts meanwhile would inherit ours.
        let copied = Command::new("cp").arg(std::env::current_exe().unwrap()).arg(program).status();
        assert!(copied.unwrap().success());
        let mut child = Command::new(program)
            .args(["--ignored", "--exact", "build_folder::tests::runs_until_its_input_ends"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // `/proc` can still be empty when `spawn` returns, so wait for a word.
        child.stdout.as_mut().unwrap().read_exact(&mut [0]).unwrap();
        Self(child)
    }

    fn is_alive(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
}

#[cfg(unix)]
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(unix)]
#[test]
#[ignore = "the program that `Running` starts"]
fn runs_until_its_input_ends() {
    std::io::copy(&mut std::io::stdin(), &mut std::io::sink()).unwrap();
}

/// `cargo test` holds no lock while the tests run.
#[cfg(unix)]
#[test]
fn a_program_running_from_the_folder_keeps_it() {
    let built = Built::new();
    let program = built.target.join("debug/deps/some_test-0123456789abcdef");
    let mut running = Running::start(&program);

    let said = built.clear();
    assert!(running.is_alive(), "it has to run for as long as the check looks");
    let Cleared::InUse(why) = said else { panic!("a test was running: {said:?}") };
    assert!(why.contains("some_test-0123456789abcdef"), "{why}");
    assert!(program.exists());

    drop(running);
    assert_eq!(built.clear(), Cleared::Yes, "cleared once the program ended");
}

/// A folder with a similar name is somebody else's.
#[cfg(unix)]
#[test]
fn a_program_running_from_a_folder_beside_it_does_not_count() {
    let built = Built::new();
    let mut running = Running::start(&built.target.with_file_name("target-other"));
    let said = built.clear();
    assert!(running.is_alive(), "it has to run for as long as the check looks");
    assert_eq!(said, Cleared::Yes);
}
