//! "Initialize Git here" through the creation engine, against
//! real repositories: the files are committed, after the check for secrets
//! and large files, and nothing is left behind when they can't be.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use shelbi_app::first_commit::{Identity, LARGE_FILE_BYTES};
use shelbi_core::ConfigMode;
use shelbi_orchestrator::project_create::{
    check_folder, count_files, create_project, read_first_commit, AddProjectError, Attempt, CollectReporter, GitSetup,
    NewProject, NullReporter, ScaffoldReporter,
};

/// Every test sets Git's and Shelbi's environment, so they take turns.
static ENV: Mutex<()> = Mutex::new(());

/// A Shelbi home, a folder `app` to initialize, and a Git config with (or
/// without) an identity. Restores the environment when dropped.
struct Rig {
    dir: tempfile::TempDir,
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    _lock: MutexGuard<'static, ()>,
}

impl Rig {
    fn new(gitconfig: &str) -> Rig {
        let lock = ENV.lock().unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("home/projects")).unwrap();
        std::fs::create_dir_all(dir.path().join("app")).unwrap();
        std::fs::write(dir.path().join("gitconfig"), gitconfig).unwrap();
        let set = [
            ("SHELBI_HOME", dir.path().join("home")),
            ("GIT_CONFIG_GLOBAL", dir.path().join("gitconfig")),
            ("GIT_CONFIG_SYSTEM", dir.path().join("none")),
        ];
        let cleared = ["GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL", "EMAIL"];
        let saved = set.iter().map(|(k, _)| *k).chain(cleared).map(|k| (k, std::env::var_os(k))).collect();
        for (k, v) in &set {
            std::env::set_var(k, v);
        }
        for k in cleared {
            std::env::remove_var(k);
        }
        Rig { dir, saved, _lock: lock }
    }

    fn known() -> Rig {
        Rig::new("[user]\n\tname = Ada\n\temail = ada@example.invalid\n")
    }

    fn app(&self) -> PathBuf {
        self.dir.path().join("app")
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.app().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn git(&self, args: &[&str]) -> String {
        let out = std::process::Command::new("git").args(args).current_dir(self.app()).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn create(&self, agreed: &[&str], out: &mut dyn ScaffoldReporter) -> Result<String, AddProjectError> {
        self.create_in("app", agreed, out)
    }

    fn create_in(&self, folder: &str, agreed: &[&str], out: &mut dyn ScaffoldReporter) -> Result<String, AddProjectError> {
        let check = check_folder(self.dir.path(), folder, None);
        let mut plan = NewProject::detected(&check);
        plan.git = GitSetup::Initialize;
        plan.commit_anyway = agreed.iter().map(|s| s.to_string()).collect();
        plan.mode = ConfigMode::Global;
        create_project(&plan, Attempt::New, out)
    }

    fn registered(&self) -> bool {
        self.dir.path().join("home/projects/app.yaml").exists()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        for (k, v) in self.saved.drain(..) {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
    }
}

#[test]
fn initializing_git_commits_the_files_and_a_branch_can_be_cut() {
    let rig = Rig::known();
    rig.write(".gitignore", "target/\n");
    rig.write("README.md", "hi\n");
    rig.write("src/a b.rs", "x\n");
    rig.write("target/out", "x\n");
    let mut out = CollectReporter::default();
    rig.create(&[], &mut out).unwrap();
    assert_eq!(rig.git(&["ls-files"]), ".gitignore\nREADME.md\nsrc/a b.rs");
    assert_eq!(rig.git(&["log", "--format=%s %an %ae"]), "Initial commit Ada ada@example.invalid");
    assert_eq!(rig.git(&["status", "--porcelain"]), "");
    assert!(out.notes.iter().any(|n| n.contains("committed the 3 files")), "{:?}", out.notes);

    let project = shelbi_state::load_project("app").unwrap();
    shelbi_orchestrator::lifecycle::cut_branch_on_hub(&project, "ada/first", "main").unwrap();
    assert_eq!(rig.git(&["rev-parse", "ada/first"]), rig.git(&["rev-parse", "main"]));
}

#[test]
fn an_empty_folder_gets_an_empty_commit() {
    let rig = Rig::known();
    rig.create(&[], &mut NullReporter).unwrap();
    assert_eq!(rig.git(&["rev-list", "--count", "main"]), "1");
}

#[test]
fn a_secret_or_large_file_nobody_agreed_to_stops_everything() {
    let rig = Rig::known();
    rig.write(".gitignore", "ignored.pem\n");
    rig.write("ignored.pem", "x");
    rig.write("api/.env", "TOKEN=1\n");
    rig.write("deck.key", "PK\u{3}\u{4}");
    let big = std::fs::File::create(rig.app().join("video.mov")).unwrap();
    big.set_len(LARGE_FILE_BYTES + 1).unwrap();
    let found = read_first_commit(&rig.app()).unwrap();
    assert_eq!(found.secrets, ["api/.env"], "not the ignored key, nor the Keynote file");
    assert_eq!(found.flagged(), ["api/.env", "video.mov"]);
    assert_eq!(count_files(&rig.app()), Some(found.files));
    assert!(!rig.app().join(".git").exists(), "looking changes nothing");

    let Err(AddProjectError::Invalid(why)) = rig.create(&["video.mov"], &mut NullReporter) else {
        panic!("refused")
    };
    assert!(why.contains("api/.env") && !why.contains("video.mov"), "{why}");
    assert!(!rig.app().join(".git").exists() && !rig.registered());

    rig.create(&["api/.env", "video.mov"], &mut NullReporter).unwrap();
    assert!(rig.git(&["ls-files"]).contains("api/.env"));
}

#[test]
fn a_repository_inside_the_folder_is_left_out() {
    let rig = Rig::known();
    rig.write("README.md", "hi\n");
    rig.write("vendor/lib/x", "x\n");
    rig.git(&["init", "-q", "vendor/lib"]);
    rig.write("a [b]/y", "y\n");
    rig.git(&["init", "-q", "a [b]"]);
    rig.git(&["-C", "a [b]", "add", "y"]);
    rig.git(&["-C", "a [b]", "commit", "-qm", "y"]);
    let found = read_first_commit(&rig.app()).unwrap();
    assert_eq!((found.files, found.nested.as_slice()), (1, ["a [b]".to_string(), "vendor/lib".into()].as_slice()));
    let mut out = CollectReporter::default();
    rig.create(&[], &mut out).unwrap();
    assert_eq!(rig.git(&["ls-files"]), "README.md");
    assert!(out.warnings.iter().any(|w| w.contains("vendor/lib/")), "{:?}", out.warnings);
}

#[test]
fn a_missing_identity_says_how_to_set_it_and_writes_nothing() {
    let rig = Rig::new("[user]\n\tname = Ada\n");
    rig.write("README.md", "hi\n");
    let found = read_first_commit(&rig.app()).unwrap();
    assert_eq!(found.identity, Identity { name_missing: false, email_missing: true });
    let Err(AddProjectError::Invalid(why)) = rig.create(&[], &mut NullReporter) else { panic!("refused") };
    assert!(why.contains("git config --global user.email"), "{why}");
    assert!(!rig.app().join(".git").exists() && !rig.registered());
}

#[test]
fn an_identity_set_per_folder_is_found_once_the_repository_is_there() {
    let rig = Rig::new("");
    let app = rig.app().canonicalize().unwrap();
    let work = rig.dir.path().join("work");
    std::fs::write(&work, "[user]\n\tname = Work\n\temail = work@example.invalid\n").unwrap();
    // The canonical path (macOS's `/private/var`, Windows' long names rather
    // than `RUNNER~1`), but without the `\\?\` that `canonicalize` puts in
    // front on Windows: Git never matches a `gitdir:` with it.
    let slashed = |p: &Path| {
        let p = p.display().to_string();
        let p = match p.strip_prefix(r"\\?\UNC\") {
            Some(rest) => format!(r"\\{rest}"),
            None => p.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(p),
        };
        p.replace('\\', "/")
    };
    std::fs::write(
        rig.dir.path().join("gitconfig"),
        format!("[includeIf \"gitdir:{}/\"]\n\tpath = {}\n", slashed(&app), slashed(&work)),
    )
    .unwrap();
    assert_eq!(read_first_commit(&rig.app()).unwrap().identity.problem(), None);
    rig.create(&[], &mut NullReporter).unwrap();
    assert_eq!(rig.git(&["log", "--format=%an"]), "Work");

    // An `includeIf` for somewhere else: the commit fails, and the
    // repository it was for goes again.
    let other = rig.dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let Err(AddProjectError::Failed(why)) = rig.create_in("other", &[], &mut NullReporter) else { panic!("failed") };
    assert!(why.contains("user.email"), "{why}");
    assert!(!other.join(".git").exists());
}

#[test]
fn a_commit_a_hook_refuses_leaves_no_repository_behind() {
    let rig = Rig::known();
    let hooks = rig.dir.path().join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    shelbi_state::test_support::write_executable(hooks.join("pre-commit"), "#!/bin/sh\necho no secrets please >&2\nexit 1\n");
    rig.git(&["config", "--global", "core.hooksPath", &hooks.display().to_string().replace('\\', "/")]);
    rig.write("README.md", "hi\n");
    let Err(AddProjectError::Failed(why)) = rig.create(&[], &mut NullReporter) else { panic!("failed") };
    assert!(why.contains("no secrets please"), "{why}");
    assert!(!rig.app().join(".git").exists() && !rig.registered());
}

#[test]
fn an_interrupted_attempt_is_finished_with_the_same_check() {
    let rig = Rig::known();
    rig.write("README.md", "hi\n");
    rig.write(".env", "TOKEN=1\n");
    rig.git(&["init", "-q", "-b", "main"]);
    let refused = rig.create(&[], &mut NullReporter);
    assert!(matches!(&refused, Err(AddProjectError::Invalid(why)) if why.contains(".env")), "{refused:?}");
    assert!(rig.app().join(".git").exists(), "not this attempt's to remove");
    rig.create(&[".env"], &mut NullReporter).unwrap();
    assert_eq!(rig.git(&["ls-files"]), ".env\nREADME.md");
}

#[test]
fn a_repository_with_commits_is_left_alone() {
    let rig = Rig::known();
    rig.git(&["init", "-q", "-b", "main"]);
    rig.git(&["commit", "-q", "--allow-empty", "-m", "mine"]);
    rig.write(".env", "TOKEN=1\n");
    rig.create(&[], &mut NullReporter).unwrap();
    assert_eq!(rig.git(&["log", "--format=%s"]), "mine");
    assert_eq!(rig.git(&["status", "--porcelain"]), "?? .env");
}
