//! The docs' sync against real git: temp repos with a local bare origin,
//! under a git config of their own (no signing, a fixed identity), so the
//! user's config and repos are never touched.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use shelbi_docs::service::{ChangeSource, Clock, DocsService, EventSink, Save, ServiceSpec, SyncStatus, Timing};
use shelbi_docs::sync::pr::{PullRequest, PullRequests};
use shelbi_docs::sync::renames::Move;
use shelbi_docs::sync::{Layout, Setup, SetupStep};

#[path = "sync/images.rs"]
mod images;
#[path = "sync/names.rs"]
mod names;

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    env: Vec<(String, String)>,
}

impl Fixture {
    /// A bare `origin.git`, and `hub/`, a clone with one commit on `main`.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        // `dunce` because std's canonicalize gives `\\?\C:\...` on Windows, which git can't use.
        let root = dunce::canonicalize(dir.path()).unwrap();
        let gitconfig = root.join("gitconfig");
        std::fs::write(
            &gitconfig,
            "[user]\n\tname = Test\n\temail = test@example.invalid\n[init]\n\tdefaultBranch = main\n\
             [commit]\n\tgpgsign = false\n[tag]\n\tgpgsign = false\n[maintenance]\n\tauto = false\n[core]\n\thooksPath = /dev/null\n\tautocrlf = false\n",
        )
        .unwrap();
        let env = vec![
            ("GIT_CONFIG_GLOBAL".to_string(), gitconfig.to_string_lossy().into_owned()),
            ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
        ];
        let fx = Self { _dir: dir, root, env };
        fx.git(&fx.root, &["init", "-q", "--bare", "origin.git"]);
        fx.git(&fx.root, &["clone", "-q", "origin.git", "hub"]);
        std::fs::write(fx.hub().join("main.txt"), "code\n").unwrap();
        std::fs::create_dir_all(fx.hub().join("docs")).unwrap();
        std::fs::write(fx.hub().join("docs/intro.md"), "# Intro\n\nHello.\n").unwrap();
        fx.git(&fx.hub(), &["add", "-A"]);
        fx.git(&fx.hub(), &["commit", "-q", "-m", "init"]);
        fx.git(&fx.hub(), &["push", "-q", "origin", "main"]);
        fx
    }

    fn hub(&self) -> PathBuf {
        self.root.join("hub")
    }

    fn origin(&self) -> PathBuf {
        self.root.join("origin.git")
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .envs(self.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Another machine: a fresh clone of origin with `branch` checked out.
    fn elsewhere(&self, name: &str, branch: &str) -> PathBuf {
        let dir = self.root.join(name);
        self.git(&self.root, &["clone", "-q", "-b", branch, "origin.git", name]);
        dir
    }

    fn origin_log(&self, branch: &str) -> Vec<String> {
        self.git(&self.origin(), &["log", "--format=%s", branch])
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn origin_file(&self, branch: &str, path: &str) -> Option<String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(self.origin())
            .args(["show", &format!("{branch}:{path}")])
            .envs(self.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .output()
            .unwrap();
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn worktree(&self) -> PathBuf {
        self.root.join("home/projects/demo/docs")
    }

    fn branch_layout(&self) -> Layout {
        Layout::branch(self.hub(), self.worktree(), "docs/planning")
    }

    fn spec(&self, layout: Layout, auto: bool) -> ServiceSpec {
        ServiceSpec {
            layout,
            name: "Demo".into(),
            auto,
            conflicts_file: self.root.join("home/projects/demo/docs-conflicts.json"),
            timing: fast(),
            git_env: self.env.clone(),
            pull_requests: None,
        }
    }
}

fn fast() -> Timing {
    Timing {
        commit_delay: Duration::from_millis(400),
        pull_active: Duration::from_secs(3600),
        pull_idle: Duration::from_secs(3600),
        active_lease: Duration::from_secs(60),
        coalesce: Duration::from_millis(50),
        rescan: Duration::from_millis(500),
        title_settles: Duration::from_millis(600),
        title_clock: Clock::default(),
    }
}

#[derive(Default)]
struct Recorder {
    changes: Mutex<Vec<(Vec<String>, ChangeSource)>>,
    moves: Mutex<Vec<(Move, ChangeSource)>>,
    statuses: Mutex<Vec<SyncStatus>>,
}

impl EventSink for Recorder {
    fn changed(&self, paths: &[String], moves: &[Move], source: ChangeSource) {
        self.moves.lock().unwrap().extend(moves.iter().map(|m| (m.clone(), source)));
        self.changes.lock().unwrap().push((paths.to_vec(), source));
    }
    fn status(&self, status: &SyncStatus) {
        self.statuses.lock().unwrap().push(status.clone());
    }
}

impl Recorder {
    fn pulled(&self) -> Vec<String> {
        self.changes
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, s)| *s == ChangeSource::Pull)
            .flat_map(|(p, _)| p.clone())
            .collect()
    }
}

fn wait_for(what: &str, timeout: Duration, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !ok() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

const SYNC: Duration = Duration::from_secs(30);

#[test]
fn a_fresh_project_gets_an_orphan_branch_with_starter_files_pushed() {
    let fx = Fixture::new();
    let sink = Arc::new(Recorder::default());
    let (svc, setup) = DocsService::start(fx.spec(fx.branch_layout(), true), sink.clone()).unwrap();
    assert_eq!(setup, Setup::Created);
    assert!(fx.worktree().join(".contextstore/settings.yml").is_file());
    assert!(fx.worktree().join("README.md").is_file());
    assert!(!fx.worktree().join("main.txt").exists(), "an orphan holds none of main's files");

    wait_for("the new branch on origin", SYNC, || fx.origin_file("docs/planning", "README.md").is_some());
    assert_eq!(fx.origin_log("docs/planning"), vec!["Create docs".to_string()], "an orphan: one root commit");
    let settings = fx.origin_file("docs/planning", ".contextstore/settings.yml").unwrap();
    assert!(settings.contains("name: Demo"), "{settings}");
    wait_for("synced", SYNC, || svc.status().status == SyncStatus::Synced);
}

/// What a report said: the steps, and which one is running.
type Report = (Vec<SetupStep>, usize);

/// Start `spec`'s service: what each report said, and how it ended.
fn reported(spec: ServiceSpec) -> (Vec<Report>, Result<Setup, String>) {
    let mut said: Vec<Report> = Vec::new();
    let mut report = |steps: &[SetupStep], at: usize| said.push((steps.to_vec(), at));
    let end = DocsService::start_reporting(spec, Arc::new(Recorder::default()), &mut report)
        .map(|(_, setup)| setup)
        .map_err(|e| e.to_string());
    (said, end)
}

/// Every step is told as it begins, in order; an existing branch turns the
/// rest of the plan into its checkout.
#[test]
fn a_setup_reports_each_step_as_it_begins() {
    let check = |branch: &str| SetupStep::CheckRemote { branch: branch.into() };
    let fx = Fixture::new();
    let (said, end) = reported(fx.spec(fx.branch_layout(), true));
    assert_eq!(end, Ok(Setup::Created));
    let plan = vec![check("docs/planning"), SetupStep::CreateBranch, SetupStep::StarterFiles];
    assert_eq!(said, (0..3).map(|at| (plan.clone(), at)).collect::<Vec<_>>());

    // The branch is on origin now: another clone checks it out.
    let there = Fixture::new();
    there.git(&there.hub(), &["push", "-q", "origin", "main:docs/planning"]);
    let (said, end) = reported(there.spec(there.branch_layout(), true));
    assert_eq!(end, Ok(Setup::CheckedOut));
    assert_eq!(said[0], (plan, 0));
    let (steps, at) = said.last().unwrap();
    assert_eq!(steps, &[check("docs/planning"), SetupStep::CheckOut { what: "docs/planning".into() }]);
    assert_eq!(*at, 1);

    let fx = Fixture::new();
    let layout = Layout::folder(fx.hub(), fx.worktree(), "shelbi/docs", "docs", "main");
    let (said, end) = reported(fx.spec(layout, true));
    assert_eq!(end, Ok(Setup::CheckedOut));
    let plan = vec![check("shelbi/docs"), check("main"), SetupStep::CheckOut { what: "docs/".into() }];
    assert_eq!(said, (0..3).map(|at| (plan.clone(), at)).collect::<Vec<_>>());
}

/// A failure leaves the last report at the step it happened in.
#[test]
fn a_failed_setup_stops_at_its_step() {
    let fx = Fixture::new();
    std::fs::rename(fx.origin(), fx.root.join("away.git")).unwrap();
    let (said, end) = reported(fx.spec(fx.branch_layout(), true));
    assert!(end.unwrap_err().contains("git fetch"));
    assert_eq!(said.len(), 1);
    assert_eq!(said[0].1, 0);
}

#[test]
fn an_existing_branch_is_checked_out_as_is() {
    let fx = Fixture::new();
    // Someone already made the docs on another machine.
    let other = fx.root.join("other");
    fx.git(&fx.root, &["clone", "-q", "origin.git", "other"]);
    fx.git(&other, &["checkout", "-q", "--orphan", "docs/planning"]);
    fx.git(&other, &["rm", "-rq", "--cached", "."]);
    std::fs::remove_file(other.join("main.txt")).unwrap();
    std::fs::remove_dir_all(other.join("docs")).unwrap();
    std::fs::write(other.join("Plan.md"), "# Plan\n").unwrap();
    fx.git(&other, &["add", "-A"]);
    fx.git(&other, &["commit", "-q", "-m", "theirs"]);
    fx.git(&other, &["push", "-q", "origin", "docs/planning"]);

    let sink = Arc::new(Recorder::default());
    let (svc, setup) = DocsService::start(fx.spec(fx.branch_layout(), true), sink).unwrap();
    assert_eq!(setup, Setup::CheckedOut);
    assert_eq!(std::fs::read_to_string(fx.worktree().join("Plan.md")).unwrap(), "# Plan\n");
    assert!(!fx.worktree().join("README.md").exists(), "no starter files in existing docs");
    let status = svc.sync_now(SYNC);
    assert_eq!(status.status, SyncStatus::Synced);
    assert_eq!(fx.origin_log("docs/planning"), vec!["theirs".to_string()]);

    // A second start finds the worktree there.
    drop(svc);
    let (_svc, again) = DocsService::start(fx.spec(fx.branch_layout(), true), Arc::new(Recorder::default())).unwrap();
    assert_eq!(again, Setup::Existing);
}

#[test]
fn a_change_is_committed_after_the_last_write_with_a_generated_message_and_pushed() {
    let fx = Fixture::new();
    let sink = Arc::new(Recorder::default());
    let (svc, _) = DocsService::start(fx.spec(fx.branch_layout(), true), sink.clone()).unwrap();
    wait_for("the docs on origin", SYNC, || fx.origin_file("docs/planning", "README.md").is_some());

    // Two writes in a burst land in one commit, made only after the last.
    svc.write("Plans/a.md", "# A\n", Save::Replace, ChangeSource::Agent).unwrap();
    std::thread::sleep(Duration::from_millis(150));
    svc.write("Plans/a.md", "# A\n\nMore.\n", Save::Replace, ChangeSource::Agent).unwrap();
    svc.write("README.md", "# Demo\n\nEdited.\n", Save::Replace, ChangeSource::Local).unwrap();
    assert!(
        sink.changes.lock().unwrap().iter().any(|(p, s)| p == &vec!["Plans/a.md".to_string()] && *s == ChangeSource::Agent),
        "each write is announced at once with its source"
    );

    wait_for("the commit on origin", SYNC, || fx.origin_log("docs/planning").len() == 2);
    assert_eq!(fx.origin_log("docs/planning")[0], "Add a.md; Update README.md");
    assert_eq!(fx.origin_file("docs/planning", "Plans/a.md").unwrap(), "# A\n\nMore.\n");

    // An edit straight to the files (an editor on the folder) is noticed too.
    std::fs::write(fx.worktree().join("Plans/b.md"), "# B\n").unwrap();
    wait_for("the watched edit on origin", SYNC, || fx.origin_file("docs/planning", "Plans/b.md").is_some());
    assert!(sink
        .changes
        .lock()
        .unwrap()
        .iter()
        .any(|(p, s)| p.contains(&"Plans/b.md".to_string()) && *s == ChangeSource::Local));
    wait_for("synced", SYNC, || svc.status().status == SyncStatus::Synced);
}

#[test]
fn a_commit_pushed_elsewhere_is_pulled_and_announced_with_its_paths() {
    let fx = Fixture::new();
    let sink = Arc::new(Recorder::default());
    let (svc, _) = DocsService::start(fx.spec(fx.branch_layout(), true), sink.clone()).unwrap();
    wait_for("the docs on origin", SYNC, || fx.origin_file("docs/planning", "README.md").is_some());

    let other = fx.elsewhere("other", "docs/planning");
    std::fs::create_dir_all(other.join("Research")).unwrap();
    std::fs::write(other.join("Research/notes.md"), "# Notes\n").unwrap();
    fx.git(&other, &["add", "-A"]);
    fx.git(&other, &["commit", "-q", "-m", "notes"]);
    fx.git(&other, &["push", "-q", "origin", "docs/planning"]);

    let status = svc.sync_now(SYNC);
    assert_eq!(status.status, SyncStatus::Synced);
    assert_eq!(std::fs::read_to_string(fx.worktree().join("Research/notes.md")).unwrap(), "# Notes\n");
    assert_eq!(sink.pulled(), vec!["Research/notes.md".to_string()]);
}

#[test]
fn the_pull_clock_runs_faster_while_a_client_shows_the_docs() {
    let fx = Fixture::new();
    let mut spec = fx.spec(fx.branch_layout(), true);
    spec.timing.pull_active = Duration::from_millis(300);
    let sink = Arc::new(Recorder::default());
    let (svc, _) = DocsService::start(spec, sink.clone()).unwrap();
    wait_for("the docs on origin", SYNC, || fx.origin_file("docs/planning", "README.md").is_some());
    svc.touch_active();

    let other = fx.elsewhere("other", "docs/planning");
    std::fs::write(other.join("x.md"), "# X\n").unwrap();
    fx.git(&other, &["add", "-A"]);
    fx.git(&other, &["commit", "-q", "-m", "x"]);
    fx.git(&other, &["push", "-q", "origin", "docs/planning"]);

    wait_for("the pull", SYNC, || sink.pulled().contains(&"x.md".to_string()));
}

/// Start a manual-sync service on docs that already exists on origin with
/// `doc` at `Plan.md`, and a second clone of it.
fn diverge_setup(fx: &Fixture, doc: &str) -> (DocsService, Arc<Recorder>, PathBuf) {
    let sink = Arc::new(Recorder::default());
    let (svc, _) = DocsService::start(fx.spec(fx.branch_layout(), false), sink.clone()).unwrap();
    svc.write("Plan.md", doc, Save::Replace, ChangeSource::Local).unwrap();
    assert_eq!(svc.sync_now(SYNC).status, SyncStatus::Synced);
    let other = fx.elsewhere("other", "docs/planning");
    (svc, sink, other)
}

fn push_from(fx: &Fixture, dir: &Path, path: &str, content: &str) {
    std::fs::write(dir.join(path), content).unwrap();
    fx.git(dir, &["add", "-A"]);
    fx.git(dir, &["commit", "-q", "-m", "elsewhere"]);
    fx.git(dir, &["push", "-q", "origin", "docs/planning"]);
}

const TWO_SECTIONS: &str = "# Plan\n\n## Alpha\n\nAlpha text.\n\n## Beta\n\nBeta text.\n";

#[test]
fn edits_to_different_sections_of_one_doc_merge_cleanly() {
    let fx = Fixture::new();
    let (svc, sink, other) = diverge_setup(&fx, TWO_SECTIONS);

    // Here: Alpha changes. Elsewhere: Beta changes, pushed first.
    svc.update("Plan.md", ChangeSource::Agent, |c| {
        Ok(shelbi_docs::markdown::sections::write_section(c, "## Alpha", "\nAlpha, edited here.\n\n").unwrap())
    })
    .unwrap();
    push_from(&fx, &other, "Plan.md", &TWO_SECTIONS.replace("Beta text.", "Beta, edited elsewhere."));

    let status = svc.sync_now(SYNC);
    assert_eq!(status.status, SyncStatus::Synced, "{status:?}");
    assert!(status.conflicts.is_empty());
    let merged = std::fs::read_to_string(fx.worktree().join("Plan.md")).unwrap();
    assert!(merged.contains("Alpha, edited here."), "{merged}");
    assert!(merged.contains("Beta, edited elsewhere."), "{merged}");
    assert_eq!(fx.origin_file("docs/planning", "Plan.md").unwrap(), merged, "the merge is pushed");
    assert!(sink.pulled().contains(&"Plan.md".to_string()));
}

#[test]
fn an_unresolvable_edit_is_held_reported_and_resolved() {
    let fx = Fixture::new();
    let (svc, _sink, other) = diverge_setup(&fx, TWO_SECTIONS);

    svc.write("Plan.md", &TWO_SECTIONS.replace("Alpha text.", "Ours."), Save::Replace, ChangeSource::Local).unwrap();
    let theirs = TWO_SECTIONS.replace("Alpha text.", "Theirs.");
    push_from(&fx, &other, "Plan.md", &theirs);

    let status = svc.sync_now(SYNC);
    assert_eq!(status.status, SyncStatus::Conflict, "{status:?}");
    assert_eq!(status.conflicts, vec!["Plan.md".to_string()]);
    // The worktree keeps ours; origin keeps theirs (never overwritten).
    let local = std::fs::read_to_string(fx.worktree().join("Plan.md")).unwrap();
    assert!(local.contains("Ours."), "{local}");
    assert_eq!(fx.origin_file("docs/planning", "Plan.md").unwrap(), theirs);
    let held = svc.conflict("Plan.md").unwrap();
    assert!(held.ours.unwrap().contains("Ours."));
    assert!(held.theirs.unwrap().contains("Theirs."));
    assert!(held.base.unwrap().contains("Alpha text."));

    // Other files keep syncing; the held one stays out of commits.
    svc.write("Other.md", "# Other\n", Save::Replace, ChangeSource::Local).unwrap();
    let status = svc.sync_now(SYNC);
    assert_eq!(status.status, SyncStatus::Conflict);
    assert_eq!(fx.origin_file("docs/planning", "Other.md").unwrap(), "# Other\n");
    assert_eq!(fx.origin_file("docs/planning", "Plan.md").unwrap(), theirs, "held: not pushed");

    // The hold survives a restart.
    drop(svc);
    let (svc, _) = DocsService::start(fx.spec(fx.branch_layout(), false), Arc::new(Recorder::default())).unwrap();
    assert_eq!(svc.status().conflicts, vec!["Plan.md".to_string()]);
    assert_eq!(svc.status().status, SyncStatus::Conflict);

    // Resolving commits it and releases the hold.
    let resolved = TWO_SECTIONS.replace("Alpha text.", "Both.");
    svc.resolve("Plan.md", Some(&resolved)).unwrap();
    let status = svc.sync_now(SYNC);
    assert_eq!(status.status, SyncStatus::Synced, "{status:?}");
    assert!(status.conflicts.is_empty());
    assert_eq!(fx.origin_file("docs/planning", "Plan.md").unwrap(), resolved);
    assert_eq!(fx.origin_log("docs/planning")[0], "Resolve merge conflicts");
}

/// A service holding `Plan.md`: "Ours." here, "Theirs." on origin.
fn held_setup(fx: &Fixture) -> (DocsService, Arc<Recorder>, String, String) {
    let (svc, sink, other) = diverge_setup(fx, TWO_SECTIONS);
    let ours = TWO_SECTIONS.replace("Alpha text.", "Ours.");
    svc.write("Plan.md", &ours, Save::Replace, ChangeSource::Local).unwrap();
    let theirs = TWO_SECTIONS.replace("Alpha text.", "Theirs.");
    push_from(fx, &other, "Plan.md", &theirs);
    assert_eq!(svc.sync_now(SYNC).status, SyncStatus::Conflict);
    (svc, sink, ours, theirs)
}

fn origin_trailers(fx: &Fixture) -> String {
    fx.git(&fx.origin(), &["log", "-1", "--format=%(trailers:key=Shelbi-By,valueonly)", "docs/planning"])
}

#[test]
fn keeping_ours_whole_commits_it_and_syncs() {
    let fx = Fixture::new();
    let (svc, _sink, ours, _) = held_setup(&fx);
    svc.resolve_with("Plan.md", ChangeSource::Local, |held| {
        assert_eq!(held.ours.as_deref(), Some(ours.as_str()));
        Ok(held.ours.clone())
    })
    .unwrap();
    let status = svc.sync_now(SYNC);
    assert_eq!(status.status, SyncStatus::Synced, "{status:?}");
    assert!(status.conflicts.is_empty());
    assert_eq!(fx.origin_file("docs/planning", "Plan.md").unwrap(), ours);
    assert_eq!(fx.origin_log("docs/planning")[0], "Resolve merge conflicts");
    assert_eq!(origin_trailers(&fx).trim(), "person");
}

#[test]
fn taking_theirs_whole_still_commits_the_resolution() {
    let fx = Fixture::new();
    let (svc, sink, _, theirs) = held_setup(&fx);
    svc.resolve_with("Plan.md", ChangeSource::Agent, |held| Ok(held.theirs.clone())).unwrap();
    // The worktree takes theirs, and the clients hear of it.
    assert_eq!(std::fs::read_to_string(fx.worktree().join("Plan.md")).unwrap(), theirs);
    assert!(sink
        .changes
        .lock()
        .unwrap()
        .iter()
        .any(|(p, s)| p.contains(&"Plan.md".to_string()) && *s == ChangeSource::Agent));
    let status = svc.sync_now(SYNC);
    assert_eq!(status.status, SyncStatus::Synced, "{status:?}");
    assert_eq!(fx.origin_file("docs/planning", "Plan.md").unwrap(), theirs);
    // Nothing changed in the file, but the history says it was settled.
    assert_eq!(fx.origin_log("docs/planning")[0], "Resolve merge conflicts");
    assert_eq!(origin_trailers(&fx).trim(), "agent");
}

#[test]
fn an_edit_while_held_is_ours_and_a_refused_resolution_keeps_the_hold() {
    let fx = Fixture::new();
    let (svc, _sink, ours, theirs) = held_setup(&fx);
    // Ours is the file as it is now, not as it was when the pull found it.
    let edited = ours.replace("Beta text.", "Beta, edited while held.");
    svc.write("Plan.md", &edited, Save::Replace, ChangeSource::Local).unwrap();
    assert_eq!(svc.conflict("Plan.md").unwrap().ours.as_deref(), Some(edited.as_str()));

    let refused = svc.resolve_with("Plan.md", ChangeSource::Local, |_| {
        Err(shelbi_docs::service::OpError::Conflict("stale".into()))
    });
    assert!(refused.is_err());
    assert_eq!(svc.status().conflicts, vec!["Plan.md".to_string()]);
    assert_eq!(std::fs::read_to_string(fx.worktree().join("Plan.md")).unwrap(), edited, "nothing written");
    assert_eq!(fx.origin_file("docs/planning", "Plan.md").unwrap(), theirs);

    // A file that isn't held can't be resolved.
    assert!(svc.resolve("README.md", Some("# x\n")).is_err());
}

#[test]
fn an_unreachable_remote_reads_offline() {
    let fx = Fixture::new();
    let (svc, _) = DocsService::start(fx.spec(fx.branch_layout(), false), Arc::new(Recorder::default())).unwrap();
    assert_eq!(svc.sync_now(SYNC).status, SyncStatus::Synced);
    std::fs::rename(fx.origin(), fx.root.join("gone.git")).unwrap();
    svc.write("a.md", "# A\n", Save::Replace, ChangeSource::Local).unwrap();
    assert_eq!(svc.sync_now(SYNC).status, SyncStatus::Offline);
    std::fs::rename(fx.root.join("gone.git"), fx.origin()).unwrap();
    assert_eq!(svc.sync_now(SYNC).status, SyncStatus::Synced);
    assert_eq!(fx.origin_file("docs/planning", "a.md").unwrap(), "# A\n");
}

#[derive(Default)]
struct FakePrs {
    open: Mutex<Option<PullRequest>>,
    created: Mutex<u32>,
}

impl PullRequests for FakePrs {
    fn ensure_open(&self, _worktree: &Path, head: &str, base: &str) -> Result<PullRequest, String> {
        assert_eq!((head, base), ("shelbi/wiki-docs", "main"));
        let mut open = self.open.lock().unwrap();
        if let Some(pr) = open.clone() {
            return Ok(pr);
        }
        let mut created = self.created.lock().unwrap();
        *created += 1;
        let pr = PullRequest {
            number: *created as u64,
            url: format!("https://example.invalid/pull/{created}"),
        };
        *open = Some(pr.clone());
        Ok(pr)
    }
}

#[test]
fn folder_mode_commits_to_the_rolling_branch_and_keeps_one_pr() {
    let fx = Fixture::new();
    let prs = Arc::new(FakePrs::default());
    let layout = Layout::folder(fx.hub(), fx.worktree(), "shelbi/wiki-docs", "docs", "main");
    let mut spec = fx.spec(layout, true);
    spec.pull_requests = Some(prs.clone());
    let sink = Arc::new(Recorder::default());
    let (svc, setup) = DocsService::start(spec, sink.clone()).unwrap();
    assert_eq!(setup, Setup::CheckedOut);
    assert_eq!(svc.root(), fx.worktree().join("docs"));
    assert_eq!(svc.read("intro.md").unwrap(), "# Intro\n\nHello.\n", "main's docs show");

    // A stray file outside the folder is never committed.
    std::fs::write(fx.worktree().join("stray.txt"), "no\n").unwrap();
    svc.write("guide.md", "# Guide\n", Save::Replace, ChangeSource::Local).unwrap();
    wait_for("the edit on the rolling branch", SYNC, || fx.origin_file("shelbi/wiki-docs", "docs/guide.md").is_some());
    assert_eq!(fx.origin_log("shelbi/wiki-docs")[0], "Add guide.md");
    assert!(fx.origin_file("shelbi/wiki-docs", "stray.txt").is_none());
    assert!(fx.origin_file("main", "docs/guide.md").is_none(), "main is untouched until the PR merges");
    wait_for("the PR", SYNC, || svc.status().pull_request.is_some());

    // A second edit rides the same PR.
    svc.write("intro.md", "# Intro\n\nHello again.\n", Save::Replace, ChangeSource::Local).unwrap();
    wait_for("the second edit", SYNC, || {
        fx.origin_file("shelbi/wiki-docs", "docs/intro.md").as_deref() == Some("# Intro\n\nHello again.\n")
    });
    let _ = svc.sync_now(SYNC);
    assert_eq!(*prs.created.lock().unwrap(), 1, "one rolling PR");

    // Main moving on is merged in, so the docs shows main's docs too.
    let other = fx.elsewhere("other", "main");
    push_main(&fx, &other, "docs/new-on-main.md", "# New\n");
    let status = svc.sync_now(SYNC);
    assert_ne!(status.status, SyncStatus::Conflict);
    assert_eq!(svc.read("new-on-main.md").unwrap(), "# New\n");
    assert!(sink.pulled().contains(&"new-on-main.md".to_string()));
}

fn push_main(fx: &Fixture, dir: &Path, path: &str, content: &str) {
    let file = dir.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, content).unwrap();
    fx.git(dir, &["add", "-A"]);
    fx.git(dir, &["commit", "-q", "-m", "main moves"]);
    fx.git(dir, &["push", "-q", "origin", "main"]);
}

#[test]
fn writes_refuse_paths_outside_the_docs() {
    let fx = Fixture::new();
    let (svc, _) = DocsService::start(fx.spec(fx.branch_layout(), false), Arc::new(Recorder::default())).unwrap();
    assert!(svc.write("../escape.md", "x", Save::Replace, ChangeSource::Local).is_err());
    assert!(svc.write(".git/config", "x", Save::Replace, ChangeSource::Local).is_err());
    assert!(!fx.root.join("home/projects/demo/escape.md").exists());
}

/// `diff` and `log` read docs-relative in folder mode (the repo folder is
/// stripped), include new files, and narrow to one path.
#[test]
fn diff_and_log_answer_docs_relative_paths_in_folder_mode() {
    let fx = Fixture::new();
    let layout = Layout::folder(fx.hub(), fx.worktree(), "shelbi/wiki-docs", "docs", "main");
    let mut spec = fx.spec(layout, false);
    spec.pull_requests = Some(Arc::new(FakePrs::default()));
    let (svc, _) = DocsService::start(spec, Arc::new(Recorder::default())).unwrap();
    assert_eq!(svc.diff(None).unwrap(), "");

    svc.write("intro.md", "# Intro\n\nChanged.\n", Save::Replace, ChangeSource::Local).unwrap();
    svc.write("Guides/new.md", "# New\n", Save::Replace, ChangeSource::Local).unwrap();
    std::fs::write(fx.worktree().join("stray.txt"), "outside the docs\n").unwrap();
    let diff = svc.diff(None).unwrap();
    assert!(diff.contains("a/intro.md") && diff.contains("+Changed."), "{diff}");
    assert!(diff.contains("b/Guides/new.md") && diff.contains("+# New"), "{diff}");
    assert!(!diff.contains("docs/") && !diff.contains("stray"), "{diff}");
    let one = svc.diff(Some("Guides/new.md")).unwrap();
    assert!(one.contains("+# New") && !one.contains("intro"), "{one}");

    let _ = svc.sync_now(SYNC);
    assert_eq!(svc.diff(None).unwrap(), "");
    let log = svc.log(None, 10).unwrap();
    assert!(log.len() >= 2, "{log:?}");
    assert!(log[0].paths.contains(&"Guides/new.md".to_string()), "{log:?}");
    assert!(log.iter().all(|c| c.paths.iter().all(|p| !p.starts_with("docs/"))), "{log:?}");
    let intro = svc.log(Some("intro.md"), 1).unwrap();
    assert_eq!(intro.len(), 1);
    assert_eq!(intro[0].paths, vec!["intro.md".to_string()]);
    assert!(svc.log(Some("../main.txt"), 5).is_err());
}

/// A commit says who made its changes (`Shelbi-By`), and `log` reads it
/// back: an agent's write alone, a person's alone, both when mixed.
#[test]
fn log_says_who_made_each_commits_changes() {
    let fx = Fixture::new();
    let (svc, _) = DocsService::start(fx.spec(fx.branch_layout(), false), Arc::new(Recorder::default())).unwrap();
    svc.write("plan.md", "# Plan\n", Save::Replace, ChangeSource::Agent).unwrap();
    let _ = svc.sync_now(SYNC);
    assert_eq!(svc.log(Some("plan.md"), 1).unwrap()[0].by, vec!["agent".to_string()]);

    svc.write("plan.md", "# Plan\n\nMine.\n", Save::Replace, ChangeSource::Local).unwrap();
    let _ = svc.sync_now(SYNC);
    let last = &svc.log(Some("plan.md"), 1).unwrap()[0];
    assert_eq!(last.by, vec!["person".to_string()]);
    assert!(!last.subject.contains("Shelbi-By"), "the trailer stays out of the subject: {last:?}");

    svc.write("plan.md", "# Plan\n\nBoth.\n", Save::Replace, ChangeSource::Local).unwrap();
    svc.write("plan.md", "# Plan\n\nBoth, then.\n", Save::Replace, ChangeSource::Agent).unwrap();
    let _ = svc.sync_now(SYNC);
    let mut by = svc.log(Some("plan.md"), 1).unwrap()[0].by.clone();
    by.sort();
    assert_eq!(by, vec!["agent".to_string(), "person".to_string()]);
}

/// A trashed document or folder (empty subfolders too) comes back where it
/// was on undo, once; a path taken since refuses it.
#[test]
fn a_trashed_folder_is_put_back_by_its_token() {
    let fx = Fixture::new();
    let (svc, _) = DocsService::start(fx.spec(fx.branch_layout(), false), Arc::new(Recorder::default())).unwrap();
    svc.write("Plans/a.md", "# A\n", Save::Replace, ChangeSource::Local).unwrap();
    svc.write("Plans/Deep/b.md", "# B\n", Save::Replace, ChangeSource::Local).unwrap();
    svc.create_folder("Plans/Empty", ChangeSource::Local).unwrap();
    let token = svc.trash("Plans", ChangeSource::Local).unwrap();
    assert!(svc.read("Plans/a.md").is_err());

    assert_eq!(svc.untrash(&token, ChangeSource::Local).unwrap(), "Plans");
    assert_eq!(svc.read("Plans/a.md").unwrap(), "# A\n");
    assert_eq!(svc.read("Plans/Deep/b.md").unwrap(), "# B\n");
    assert!(svc.resolve_path("Plans/Empty").unwrap().is_dir());
    assert!(svc.untrash(&token, ChangeSource::Local).is_err(), "an undo runs once");

    let token = svc.trash("Plans/a.md", ChangeSource::Local).unwrap();
    svc.write("Plans/a.md", "# A\n\nSomeone else's.\n", Save::Replace, ChangeSource::Local).unwrap();
    assert!(svc.untrash(&token, ChangeSource::Local).is_err());
    assert_eq!(svc.read("Plans/a.md").unwrap(), "# A\n\nSomeone else's.\n");
}

/// A folder order lands in `folderOrder`, keeping the settings' other keys.
#[test]
fn a_folder_order_is_written_to_the_space_settings() {
    let fx = Fixture::new();
    let (svc, _) = DocsService::start(fx.spec(fx.branch_layout(), false), Arc::new(Recorder::default())).unwrap();
    svc.create_folder("Plans/B", ChangeSource::Local).unwrap();
    svc.create_folder("Plans/A", ChangeSource::Local).unwrap();
    let before = shelbi_docs::fs::settings::load_space_settings(svc.root()).unwrap();
    svc.set_folder_order("Plans", &["B".into(), "A".into()], ChangeSource::Local).unwrap();
    let after = shelbi_docs::fs::settings::load_space_settings(svc.root()).unwrap();
    assert_eq!(after.name, before.name);
    assert_eq!(after.folder_order.unwrap()["Plans"], vec!["B".to_string(), "A".to_string()]);
    assert!(svc.set_folder_order("Plans", &["x/y".into()], ChangeSource::Local).is_err());
    assert!(svc.set_folder_order("Nope", &["A".into()], ChangeSource::Local).is_err());
    svc.set_folder_order("Plans", &[], ChangeSource::Local).unwrap();
    let cleared = shelbi_docs::fs::settings::load_space_settings(svc.root()).unwrap();
    assert!(cleared.folder_order.is_none_or(|m| !m.contains_key("Plans")));
}

/// A remote reached the way GitHub is, over an `ssh` git starts and must stop.
#[cfg(unix)]
mod over_ssh {
    use super::*;
    use shelbi_docs::git::{Git, GitError};
    use std::os::unix::fs::PermissionsExt;

    /// Much less than git's own deadline, which is what a hang would take.
    const PROMPT: Duration = Duration::from_secs(20);

    impl Fixture {
        /// Point the hub's origin at itself through a stand-in for `ssh` that
        /// runs the far command here. Like the real one it exits only on
        /// SIGTERM or at the end of its input, and git keeps its input open.
        fn use_ssh(&mut self) {
            let ssh = self.root.join("ssh.sh");
            std::fs::write(&ssh, "#!/bin/sh\nfor far; do :; done\nexec sh -c \"$far\"\n").unwrap();
            std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
            self.env.push(("GIT_SSH_COMMAND".into(), format!("sh '{}'", ssh.display())));
            self.env.push(("GIT_SSH_VARIANT".into(), "ssh".into()));
            self.set_origin(&format!("ssh://stand-in{}", self.origin().display()));
        }

        fn set_origin(&self, url: &str) {
            self.git(&self.hub(), &["remote", "set-url", "origin", url]);
        }
    }

    /// Run `f` on a thread that blocks SIGTERM, as macOS's Grand Central
    /// Dispatch threads do (and so everything started from one).
    fn with_sigterm_blocked<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // SAFETY: plain mask calls on this thread, which ends here.
            unsafe {
                let mut term: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut term);
                libc::sigaddset(&mut term, libc::SIGTERM);
                libc::pthread_sigmask(libc::SIG_BLOCK, &term, std::ptr::null_mut());
            }
            let _ = tx.send(f());
        });
        rx.recv_timeout(PROMPT).expect("git hung: its ssh never heard the SIGTERM")
    }

    #[test]
    fn a_missing_branch_is_reported_at_once_from_a_thread_that_blocks_sigterm() {
        let mut fx = Fixture::new();
        fx.use_ssh();
        let git = Git::new(fx.hub()).with_env(&fx.env);
        let err = with_sigterm_blocked(move || {
            git.ok_within(&["fetch", "-q", "origin", "+refs/heads/docs/planning:refs/remotes/origin/docs/planning"], PROMPT)
        })
        .unwrap_err();
        assert!(matches!(err, GitError::Failed { .. }), "{err:?}");
        assert!(err.stderr().contains("couldn't find remote ref"), "{err:?}");
    }

    #[test]
    fn docs_new_to_origin_are_created_and_pushed_from_a_thread_that_blocks_sigterm() {
        let mut fx = Fixture::new();
        fx.use_ssh();
        let spec = fx.spec(fx.branch_layout(), true);
        // The service's own thread starts from this one, so its sync is under
        // the same mask.
        let (svc, setup) =
            with_sigterm_blocked(move || DocsService::start(spec, Arc::new(Recorder::default())).unwrap());
        assert_eq!(setup, Setup::Created);
        wait_for("the first sync", PROMPT, || svc.status().last_synced.is_some());
        assert_eq!(svc.status().status, SyncStatus::Synced);
        assert_eq!(fx.origin_log("docs/planning"), vec!["Create docs".to_string()]);
    }

    /// Docs set up on this machine that every sync since left `offline`: the
    /// next start picks them up as they are and pushes everything.
    #[test]
    fn docs_left_offline_sync_again_with_everything_they_hold() {
        let mut fx = Fixture::new();
        let (svc, _) = DocsService::start(fx.spec(fx.branch_layout(), false), Arc::new(Recorder::default())).unwrap();
        fx.set_origin(&fx.root.join("out-of-reach.git").display().to_string());
        svc.write("Plans/kept.md", "# Kept\n\nWritten offline.\n", Save::Replace, ChangeSource::Agent).unwrap();
        assert_eq!(svc.sync_now(SYNC).status, SyncStatus::Offline);
        svc.write("Plans/late.md", "# Late\n", Save::Replace, ChangeSource::Local).unwrap();
        drop(svc);
        assert_eq!(fx.origin_file("docs/planning", "README.md"), None, "never pushed");

        fx.use_ssh();
        let spec = fx.spec(fx.branch_layout(), false);
        let (svc, setup) =
            with_sigterm_blocked(move || DocsService::start(spec, Arc::new(Recorder::default())).unwrap());
        assert_eq!(setup, Setup::Existing);
        assert_eq!(svc.sync_now(PROMPT).status, SyncStatus::Synced);
        let kept = "# Kept\n\nWritten offline.\n";
        assert_eq!(std::fs::read_to_string(fx.worktree().join("Plans/kept.md")).unwrap(), kept);
        assert_eq!(fx.origin_file("docs/planning", "Plans/kept.md").as_deref(), Some(kept));
        assert_eq!(fx.origin_file("docs/planning", "Plans/late.md").as_deref(), Some("# Late\n"));
        assert!(fx.origin_file("docs/planning", "README.md").is_some());
    }
}

/// Docs in a plain directory: set up with starter files, written, renamed and
/// watched as any docs are, with no git command, no history and nothing to
/// sync. The directory is inside a repo here, which must stay untouched.
#[test]
fn a_plain_directory_keeps_docs_with_no_history_and_no_sync() {
    let fx = Fixture::new();
    let dir = fx.hub().join("state/docs-state");
    let head = fx.git(&fx.hub(), &["rev-parse", "HEAD"]);
    let spec = || fx.spec(Layout::plain(&dir), true);
    // A hold left by docs that were in git before isn't these docs'.
    let holds = fx.root.join("home/projects/demo/docs-conflicts.json");
    std::fs::create_dir_all(holds.parent().unwrap()).unwrap();
    let held = r#"{"conflicts":[{"path":"README.md","detected_at":"2026-11-27T00:00:00Z"}]}"#;
    std::fs::write(&holds, held).unwrap();

    let (said, end) = reported(spec());
    assert_eq!(end, Ok(Setup::Created));
    assert_eq!(said, vec![(vec![SetupStep::StarterFiles], 0)], "no remote to check, no branch to make");
    let readme = std::fs::read_to_string(dir.join("README.md")).unwrap();
    assert!(readme.starts_with("# Demo\n") && !readme.contains("in sync"), "{readme}");
    assert!(dir.join(".contextstore/settings.yml").is_file());

    let sink = Arc::new(Recorder::default());
    let (svc, again) = DocsService::start(spec(), sink.clone()).unwrap();
    assert_eq!(again, Setup::Existing);
    assert!(!svc.is_git());
    svc.write("Plans/first.md", "# First\n", Save::Replace, ChangeSource::Agent).unwrap();
    let saved = svc.write("Plans/first.md", "# Second\n", Save::Replace, ChangeSource::Agent).unwrap();
    assert_eq!(saved.path, "Plans/second.md", "a title names its file here too");
    assert_eq!(svc.moved_to("Plans/first.md").as_deref(), Some("Plans/second.md"));
    assert_eq!(svc.moved_to("Plans/never.md"), None);
    std::fs::write(dir.join("Plans/outside.md"), "# Outside\n").unwrap();
    wait_for("the watched edit", SYNC, || {
        sink.changes.lock().unwrap().iter().any(|(p, _)| p.contains(&"Plans/outside.md".to_string()))
    });

    // Past the commit delay nothing is waiting, and every sync is a no-op.
    std::thread::sleep(fast().commit_delay * 2);
    svc.touch_active();
    let status = svc.sync_now(SYNC);
    assert_eq!((status.status, status.last_synced, status.conflicts), (SyncStatus::Synced, None, Vec::new()));
    assert!(sink.statuses.lock().unwrap().iter().all(|s| *s == SyncStatus::Synced), "never pending");
    for refused in [svc.diff(None).map(|_| ()), svc.log(Some("README.md"), 5).map(|_| ())] {
        assert!(matches!(&refused, Err(shelbi_docs::service::OpError::Invalid(why)) if why.contains("no history")), "{refused:?}");
    }

    drop(svc);
    assert!(!dir.join(".git").exists());
    assert_eq!(fx.git(&fx.hub(), &["rev-parse", "HEAD"]), head, "nothing committed to the repo around it");
    assert_eq!(fx.git(&fx.hub(), &["diff", "--cached", "--name-only"]), "", "nor staged");
    assert_eq!(std::fs::read_to_string(&holds).unwrap(), held, "the other source's holds are left alone");
}
