// Unix only: runs `shelbi init` under a PATH of `#!/bin/sh` tool stubs and a
// symlinked `git`, and on a real PTY (openpty); Windows needs `.exe`/`.cmd`
// stubs and a ConPTY for the same coverage.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use shelbi_core::Project;
use tempfile::TempDir;

const PROCESS_DEADLINE: Duration = Duration::from_secs(10);

struct CompletedProcess {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

#[derive(Clone, Copy)]
struct FakePath {
    git: bool,
    claude: bool,
    codex: bool,
    /// A fake `gh` that passes the GitHub issue-tracker preflight (installed,
    /// authenticated, Issues enabled, push access).
    gh_ok: bool,
}

impl FakePath {
    fn one_runner() -> Self {
        Self {
            git: true,
            claude: true,
            codex: false,
            gh_ok: false,
        }
    }

    fn one_runner_with_gh() -> Self {
        Self {
            gh_ok: true,
            ..Self::one_runner()
        }
    }
}

fn real_program(name: &str) -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").expect("test PATH"))
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("{name} must be installed to run this test"))
}

fn executable(path: &Path, body: &str) {
    shelbi_state::test_support::write_executable(path, body);
}

fn fake_path(root: &Path, tools: FakePath) -> PathBuf {
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    if tools.git {
        symlink(real_program("git"), bin.join("git")).unwrap();
    }
    if tools.claude {
        executable(&bin.join("claude"), "#!/bin/sh\nprintf 'claude 2.1.0\\n'\n");
    }
    if tools.codex {
        executable(&bin.join("codex"), "#!/bin/sh\nprintf 'codex 0.101.0\\n'\n");
    }
    if tools.gh_ok {
        executable(
            &bin.join("gh"),
            "#!/bin/sh\ncase \"$1\" in\n  --version) printf 'gh version 2.40.0\\n' ;;\n  \
             api) printf '{\"has_issues\": true, \"permissions\": {\"push\": true}}\\n' ;;\n  \
             *) exit 1 ;;\nesac\n",
        );
    }
    bin
}

fn git_init(repo: &Path) {
    fs::create_dir_all(repo).unwrap();
    let status = Command::new(real_program("git"))
        .args(["init", "-q", "-b", "main"])
        .current_dir(repo)
        .status()
        .unwrap();
    assert!(status.success());
}

/// Spawn with an open stdin pipe and keep the parent writer alive until the
/// process exits. A prompt or terminal read therefore blocks and hits this
/// deadline instead of receiving EOF and looking like a clean noninteractive
/// failure.
fn run_init(cwd: &Path, home: &Path, path: &Path, args: &[&str]) -> CompletedProcess {
    let mut command = init_command(cwd, home, path, args);
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let open_stdin = child.stdin.take().expect("piped stdin");
    wait_for_init(child, open_stdin)
}

/// Attach stdin to a real PTY and leave its master open without
/// sending input. This catches prompts hidden behind `stdin.is_terminal()`.
fn run_init_with_tty(cwd: &Path, home: &Path, path: &Path, args: &[&str]) -> CompletedProcess {
    let mut master_fd = -1;
    let mut slave_fd = -1;
    let result = unsafe {
        libc::openpty(
            &mut master_fd,
            &mut slave_fd,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(
        result,
        0,
        "openpty failed: {}",
        std::io::Error::last_os_error()
    );

    let master = unsafe { File::from_raw_fd(master_fd) };
    let slave = unsafe { File::from_raw_fd(slave_fd) };
    assert_eq!(unsafe { libc::isatty(slave.as_raw_fd()) }, 1);

    let mut command = init_command(cwd, home, path, args);
    let child = command
        .stdin(Stdio::from(slave))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_init(child, master)
}

fn init_command(cwd: &Path, home: &Path, path: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_shelbi"));
    command
        .args(args)
        .current_dir(cwd)
        .env("SHELBI_HOME", home)
        .env("HOME", home.parent().unwrap_or(home))
        .env("PATH", path)
        // The commit that comes with `git init` needs a name and an email.
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env_remove("SHELBI_ROOT")
        .env_remove("SHELBI_PROJECT")
        .stdin(Stdio::null());
    command
}

fn wait_for_init<T>(mut child: Child, input_guard: T) -> CompletedProcess {
    let deadline = Instant::now() + PROCESS_DEADLINE;

    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            drop(input_guard);
            let _ = child.wait();
            let mut stdout = String::new();
            let mut stderr = String::new();
            child
                .stdout
                .take()
                .unwrap()
                .read_to_string(&mut stdout)
                .unwrap();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut stderr)
                .unwrap();
            panic!(
                "shelbi did not exit while stdin remained open\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }
        thread::sleep(Duration::from_millis(20));
    };

    drop(input_guard);
    let mut stdout = String::new();
    let mut stderr = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    CompletedProcess {
        status,
        stdout,
        stderr,
    }
}

fn load_project(home: &Path, name: &str) -> Project {
    // The id is the config filename stem now, not a YAML key — match on the
    // file `<name>.yaml` and stamp the id the way the real loader does.
    snapshot_files(home)
        .into_iter()
        .filter(|(path, _)| path.file_stem().and_then(|s| s.to_str()) == Some(name))
        .find_map(|(_, contents)| {
            yaml_serde::from_slice::<Project>(&contents).ok().map(|mut project| {
                project.name = name.to_string();
                project
            })
        })
        .unwrap_or_else(|| panic!("project registration for {name} was not generated"))
}

fn snapshot_files(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn visit(base: &Path, path: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let mut entries = fs::read_dir(path)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>();
        entries.sort();
        for entry in entries {
            if entry.is_dir() {
                visit(base, &entry, files);
            } else {
                files.insert(
                    entry.strip_prefix(base).unwrap().to_path_buf(),
                    fs::read(&entry).unwrap(),
                );
            }
        }
    }

    let mut files = BTreeMap::new();
    visit(root, root, &mut files);
    files
}

#[test]
fn yes_mode_with_one_runner_initializes_git_while_stdin_is_open() {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("demo");
    let home = temp.path().join("home");
    fs::create_dir_all(&repo).unwrap();
    let bin = fake_path(&temp.path().join("path"), FakePath::one_runner());

    let result = run_init(
        &repo,
        &home,
        &bin,
        &["init", "-y", "--default-branch", "develop"],
    );
    assert!(
        result.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        result.stdout,
        result.stderr
    );
    assert!(result.stdout.contains("Project demo created"));
    assert!(repo.join(".git").is_dir());
    let project = load_project(&home, "demo");
    assert_eq!(project.default_branch, "develop");
    assert_eq!(project.orchestrator.runner, "claude");
    // A new project runs the awareness system, the default, with no key.
    assert_eq!(project.orchestrator.awareness, shelbi_core::AwarenessMode::Awareness);
    assert_eq!(project.orchestrator_awareness(), shelbi_core::AwarenessMode::Awareness);
    assert!(
        snapshot_files(&home)
            .iter()
            .filter(|(path, _)| path.file_stem().and_then(|s| s.to_str()) == Some("demo"))
            .all(|(_, contents)| !String::from_utf8_lossy(contents).contains("awareness:")),
        "init writes no `awareness:` key"
    );
    // The pool is provisioned by the orchestrator's first-boot interview.
    assert!(project.workspaces.is_empty());
    let branch = Command::new(real_program("git"))
        .args(["branch", "--show-current"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(branch.status.success());
    assert_eq!(String::from_utf8(branch.stdout).unwrap().trim(), "develop");

    // A new install's global config: Roadster dark in each client (the theme
    // itself left to its default), and a translucent desktop window.
    let text = fs::read_to_string(home.join("config.yaml")).unwrap();
    let cfg: shelbi_state::UserConfig = yaml_serde::from_str(&text).unwrap();
    assert_eq!(cfg.legacy_theme, None);
    assert_eq!(cfg.tui.appearance, Some(shelbi_state::ThemePreference::Dark));
    assert_eq!(cfg.desktop.appearance, Some(shelbi_state::ThemePreference::Dark));
    assert_eq!(cfg.desktop.contrast, Some(50));
    assert_eq!((cfg.desktop.window_opacity, cfg.desktop.window_blur), (Some(85), Some(30)));
}

#[test]
fn init_leaves_an_existing_global_config_byte_for_byte() {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("kept");
    let home = temp.path().join("home");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&home).unwrap();
    let existing = "keymap:\n  zen_toggle: ctrl-g\neditor: hx\n";
    fs::write(home.join("config.yaml"), existing).unwrap();
    let bin = fake_path(&temp.path().join("path"), FakePath::one_runner());

    let result = run_init(&repo, &home, &bin, &["init", "-y"]);
    assert!(
        result.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        result.stdout,
        result.stderr
    );
    assert_eq!(fs::read_to_string(home.join("config.yaml")).unwrap(), existing);
}

#[test]
fn yes_mode_issue_tracker_github_preflights_and_writes_a_loadable_github_board() {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("ghproj");
    let home = temp.path().join("home");
    git_init(&repo);
    // Give the repo a GitHub origin so detection is exercised too.
    let add_remote = Command::new(real_program("git"))
        .args(["remote", "add", "origin", "git@github.com:acme/ghproj.git"])
        .current_dir(&repo)
        .status()
        .unwrap();
    assert!(add_remote.success());
    let bin = fake_path(&temp.path().join("path"), FakePath::one_runner_with_gh());

    let result = run_init(&repo, &home, &bin, &["init", "-y", "--issue-tracker", "github"]);
    assert!(
        result.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        result.stdout,
        result.stderr
    );
    // The plan summary names the chosen backend and the detected repo.
    assert!(result.stdout.contains("issue tracker: GitHub (acme/ghproj)"));
    // The written project loads from the GitHub backend with the detected repo.
    let project = load_project(&home, "ghproj");
    assert_eq!(
        project.issue_tracker.backend,
        shelbi_core::IssueTrackerBackend::Github
    );
    assert_eq!(
        project.issue_tracker.github.as_ref().unwrap().repo,
        "acme/ghproj"
    );
    project.issue_tracker.validate().unwrap();
}

#[test]
fn yes_mode_issue_tracker_github_fails_clearly_when_gh_is_missing() {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("noghproj");
    let home = temp.path().join("home");
    git_init(&repo);
    // one_runner() has no `gh` on PATH, so the preflight must fail before any
    // project is written.
    let bin = fake_path(&temp.path().join("path"), FakePath::one_runner());

    let result = run_init(
        &repo,
        &home,
        &bin,
        &["init", "-y", "--issue-tracker", "github", "--github-repo", "acme/noghproj"],
    );
    assert!(!result.status.success(), "stdout:\n{}", result.stdout);
    assert!(
        result.stderr.contains("gh") || result.stdout.contains("gh"),
        "expected a gh-related fix, stderr:\n{}\nstdout:\n{}",
        result.stderr,
        result.stdout
    );
    // Nothing was written: no project registration.
    assert!(!home.join("projects/noghproj.yaml").exists());
}

#[test]
fn yes_mode_with_one_runner_never_reads_from_a_tty() {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("tty-demo");
    let home = temp.path().join("home");
    git_init(&repo);
    let bin = fake_path(&temp.path().join("path"), FakePath::one_runner());

    let result = run_init_with_tty(&repo, &home, &bin, &["init", "-y"]);
    assert!(
        result.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        result.stdout,
        result.stderr
    );
    assert!(result.stdout.contains("Project tty-demo created"));
    assert_eq!(
        load_project(&home, "tty-demo").orchestrator.runner,
        "claude"
    );
}

#[test]
fn root_before_init_selects_state_while_project_defaults_to_cwd() {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("project");
    let env_home = temp.path().join("state-from-env");
    let flag_home = temp.path().join("state-from-flag");
    git_init(&repo);
    let bin = fake_path(&temp.path().join("path"), FakePath::one_runner());
    let flag_home_arg = flag_home.to_str().unwrap();

    let result = run_init(
        &repo,
        &env_home,
        &bin,
        &["--root", flag_home_arg, "init", "-y"],
    );
    assert!(
        result.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        result.stdout,
        result.stderr
    );
    let project = load_project(&flag_home, "project");
    assert_eq!(
        project.repo,
        fs::canonicalize(&repo).unwrap().display().to_string()
    );
    assert!(
        !env_home.exists(),
        "the global --root flag must beat SHELBI_HOME"
    );
}

#[test]
fn both_runners_default_to_claude_like_the_interactive_flow_and_runner_picks_codex() {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("both");
    git_init(&repo);
    let bin = fake_path(
        &temp.path().join("path"),
        FakePath {
            git: true,
            claude: true,
            codex: true,
            gh_ok: false,
        },
    );

    // `-y` takes the Agents step's preselection: Claude Code.
    let default_home = temp.path().join("default-home");
    let default = run_init(&repo, &default_home, &bin, &["init", "-y"]);
    assert!(default.status.success(), "stdout:\n{}\nstderr:\n{}", default.stdout, default.stderr);
    assert_eq!(load_project(&default_home, "both").orchestrator.runner, "claude");

    let codex_home = temp.path().join("codex-home");
    let codex = run_init(&repo, &codex_home, &bin, &["init", "-y", "--runner", "codex"]);
    assert!(codex.status.success(), "stdout:\n{}\nstderr:\n{}", codex.stdout, codex.stderr);
    let project = load_project(&codex_home, "both");
    assert_eq!(project.orchestrator.runner, "codex");
    // The pool is provisioned by the orchestrator's first-boot interview, so
    // nothing is pinned to a runner the user didn't choose.
    assert!(project.workspaces.is_empty());
    let yaml = fs::read_to_string(codex_home.join("projects/both.yaml")).unwrap();
    assert!(!yaml.contains("runner: claude"), "{yaml}");
}

#[test]
fn missing_prerequisites_do_not_initialize_git_or_scaffold_state() {
    let temp = TempDir::new().unwrap();

    let no_runner_repo = temp.path().join("no-runner");
    fs::create_dir_all(&no_runner_repo).unwrap();
    let no_runner_home = temp.path().join("no-runner-home");
    let no_runner_bin = fake_path(
        &temp.path().join("no-runner-path"),
        FakePath {
            git: true,
            claude: false,
            codex: false,
            gh_ok: false,
        },
    );
    let no_runner = run_init(
        &no_runner_repo,
        &no_runner_home,
        &no_runner_bin,
        &["init", "-y"],
    );
    assert!(!no_runner.status.success());
    assert!(no_runner.stderr.contains("No supported agent runner"));
    assert!(!no_runner_home.exists());
    assert!(!no_runner_repo.join(".git").exists());

    let no_git_repo = temp.path().join("no-git");
    fs::create_dir_all(&no_git_repo).unwrap();
    let no_git_home = temp.path().join("no-git-home");
    let no_git_bin = fake_path(
        &temp.path().join("no-git-path"),
        FakePath {
            git: false,
            claude: true,
            codex: false,
            gh_ok: false,
        },
    );
    let no_git = run_init(&no_git_repo, &no_git_home, &no_git_bin, &["init", "-y"]);
    assert!(!no_git.status.success());
    assert!(no_git.stderr.contains("Git isn't installed") && no_git.stderr.contains("without Git"), "{}", no_git.stderr);
    assert!(!no_git_home.exists());
    assert!(!no_git_repo.join(".git").exists());

    // The same folder without Git needs none.
    let plain = run_init(&no_git_repo, &no_git_home, &no_git_bin, &["init", "-y", "--no-git"]);
    assert!(plain.status.success(), "stderr: {}", plain.stderr);
    assert!(!no_git_repo.join(".git").exists());

    // One that already is a repository isn't added on a guessed branch.
    let cloned = temp.path().join("cloned");
    fs::create_dir_all(&cloned).unwrap();
    git_says(&cloned, &["init", "-q"]);
    let cloned_home = temp.path().join("cloned-home");
    let refused = run_init(&cloned, &cloned_home, &no_git_bin, &["init", "-y"]);
    assert!(!refused.status.success());
    assert!(refused.stderr.contains("is a Git repository, but Git isn't installed"), "{}", refused.stderr);
    assert!(!cloned_home.exists());
}

/// `git` in `repo`, trimmed.
fn git_says(repo: &Path, args: &[&str]) -> String {
    let out = Command::new(real_program("git")).args(args).current_dir(repo).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn yes_mode_commits_the_folders_files_but_never_a_secret() {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("notes");
    let home = temp.path().join("home");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(repo.join("src/a.md"), "hi\n").unwrap();
    fs::write(repo.join(".env"), "TOKEN=1\n").unwrap();
    let bin = fake_path(&temp.path().join("path"), FakePath::one_runner());

    let refused = run_init(&repo, &home, &bin, &["init", "-y"]);
    assert!(!refused.status.success());
    assert!(refused.stderr.contains(".env") && refused.stderr.contains(".gitignore"), "stderr: {}", refused.stderr);
    assert!(!repo.join(".git").exists());
    assert!(!home.join("projects/notes.yaml").exists());

    fs::write(repo.join(".gitignore"), ".env\n").unwrap();
    let result = run_init(&repo, &home, &bin, &["init", "-y"]);
    assert!(result.status.success(), "stdout:\n{}\nstderr:\n{}", result.stdout, result.stderr);
    assert!(result.stdout.contains("committed the 2 files already there"), "stdout: {}", result.stdout);
    assert_eq!(git_says(&repo, &["ls-tree", "-r", "--name-only", "main"]), ".gitignore\nsrc/a.md");
}

#[test]
fn invalid_state_root_fails_before_deferred_git_initialization() {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    let state_root = temp.path().join("state-is-a-file");
    fs::write(&state_root, "keep me\n").unwrap();
    let bin = fake_path(&temp.path().join("path"), FakePath::one_runner());

    let result = run_init(&repo, &state_root, &bin, &["init", "-y"]);
    assert!(!result.status.success());
    assert!(
        result.stderr.contains("not a directory"),
        "stderr: {}",
        result.stderr
    );
    assert_eq!(fs::read_to_string(&state_root).unwrap(), "keep me\n");
    assert!(!repo.join(".git").exists());
}

#[test]
fn blocked_scaffold_directory_fails_before_git_or_state_writes() {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("blocked");
    let home = temp.path().join("home");
    fs::create_dir_all(&repo).unwrap();
    let project_dir = home.join("projects/blocked");
    fs::create_dir_all(&project_dir).unwrap();
    fs::write(project_dir.join("agents"), "keep me\n").unwrap();
    let before = snapshot_files(&home);
    let bin = fake_path(&temp.path().join("path"), FakePath::one_runner());

    let result = run_init(&repo, &home, &bin, &["init", "-y"]);
    assert!(!result.status.success());
    assert!(
        result.stderr.contains("agents") && result.stderr.contains("not a directory"),
        "stderr: {}",
        result.stderr
    );
    assert_eq!(snapshot_files(&home), before);
    assert!(!repo.join(".git").exists());
}

#[test]
fn all_explicit_plan_flags_override_detected_defaults() {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("detected-name");
    let home = temp.path().join("home");
    git_init(&repo);
    let bin = fake_path(
        &temp.path().join("path"),
        FakePath {
            git: true,
            claude: true,
            codex: true,
            gh_ok: false,
        },
    );
    let repo_arg = repo.to_str().unwrap();

    let result = run_init(
        temp.path(),
        &home,
        &bin,
        &[
            "init",
            "-y",
            "--root",
            repo_arg,
            "--project",
            "scripted",
            "--runner",
            "codex",
            "--default-branch",
            "develop",
            "--github-url",
            "https://user:secret@github.com/example/scripted.git?token=hidden",
            "--mode",
            "global",
        ],
    );
    assert!(
        result.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        result.stdout,
        result.stderr
    );

    let project = load_project(&home, "scripted");
    assert_eq!(project.name, "scripted");
    assert_eq!(project.default_branch, "develop");
    assert_eq!(
        project.github_url.as_deref(),
        Some("https://github.com/example/scripted.git")
    );
    assert_eq!(project.orchestrator.runner, "codex");
    assert!(!repo.join(".shelbi/project.yaml").exists(), "global: nothing committed");
    // Workspace provisioning moved to the orchestrator's first-boot interview,
    // so a freshly-init'd project ships with an empty pool.
    assert!(project.workspaces.is_empty());
}

#[test]
fn configured_repository_is_a_write_free_success_even_without_prerequisites() {
    let temp = TempDir::new().unwrap();
    let repo = temp.path().join("configured");
    let home = temp.path().join("home");
    git_init(&repo);
    let ready_bin = fake_path(&temp.path().join("ready-path"), FakePath::one_runner());

    let first = run_init(&repo, &home, &ready_bin, &["init", "-y"]);
    assert!(
        first.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        first.stdout,
        first.stderr
    );
    let before = snapshot_files(&home);

    let empty_bin = fake_path(
        &temp.path().join("empty-path"),
        FakePath {
            git: false,
            claude: false,
            codex: false,
            gh_ok: false,
        },
    );
    let second = run_init(&repo, &home, &empty_bin, &["init", "-y"]);
    assert!(
        second.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        second.stdout,
        second.stderr
    );
    assert!(second.stdout.contains("already configured"));
    assert_eq!(before, snapshot_files(&home));
}

#[test]
fn yes_mode_picks_up_a_committed_config_and_fails_clearly_without_one() {
    let temp = TempDir::new().unwrap();
    let bin = fake_path(&temp.path().join("path"), FakePath::one_runner());

    // A teammate's project: the Folder step's pick-up, taken by default.
    let home = temp.path().join("home");
    let first = temp.path().join("teamproj");
    git_init(&first);
    let created = run_init(&first, &home, &bin, &["init", "-y", "--mode", "in-repo"]);
    assert!(created.status.success(), "stdout:\n{}\nstderr:\n{}", created.stdout, created.stderr);
    let clone_home = temp.path().join("clone-home");
    assert!(first.join(".shelbi/project.yaml").is_file(), "`--mode in-repo` wrote the committed half");
    // The new project got `research`. The team doesn't use it, and a clone's
    // pick-up isn't a new project, so it doesn't put it back.
    let research = first.join(".shelbi/workflows/research.yaml");
    fs::remove_file(&research).expect("a new project ships `research`");
    let picked = run_init(&first, &clone_home, &bin, &["init", "-y"]);
    assert!(picked.status.success(), "stdout:\n{}\nstderr:\n{}", picked.stdout, picked.stderr);
    assert!(picked.stdout.contains("picked up `teamproj`"), "stdout:\n{}", picked.stdout);
    assert!(clone_home.join("projects/teamproj/local.yaml").is_file());
    assert!(!research.exists(), "stdout:\n{}", picked.stdout);

    // `--pick-up` with nothing committed says so and writes nothing.
    let repo = temp.path().join("bare");
    fs::create_dir_all(&repo).unwrap();
    let none_home = temp.path().join("none-home");
    let result = run_init(&repo, &none_home, &bin, &["init", "-y", "--pick-up"]);
    assert!(!result.status.success());
    assert!(result.stderr.contains(".shelbi/project.yaml"), "stderr: {}", result.stderr);
    assert!(!none_home.exists());
}
