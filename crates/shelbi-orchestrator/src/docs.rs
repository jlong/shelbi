//! The hub's docs services, one per project, and the requests clients send
//! them ([`shelbi_app::docs`], riding a control `AppRequest`).
//!
//! The daemon owns these: [`reconcile`] (called on the daemon's docs tick)
//! starts a service for each open project that has docs and stops the
//! ones nobody has used for a while after their project closed; [`answer`]
//! (called from [`crate::far::answer`]) runs one request, starting the
//! project's service on demand. Setting docs up can be slow (it fetches from
//! the remote), so it never holds up another request: those hear that it's in
//! progress ([`DocsStatus::setting_up`]). A project has docs when its YAML has
//! a `docs:` block, or when its docs worktree
//! (`~/.shelbi/projects/<name>/docs/`) already exists; anything else gets
//! one only from [`DocsRequest::Init`].
//!
//! Docs with `source: state` are a plain directory ([`state_docs_dir`]): the
//! same service keeps them, with no git repository, history or sync.
//!
//! Every change and status the services report goes two places: a line on
//! `events.log` (`docs_changed project=… paths=… source=…`,
//! `docs_status project=… status=…`) and a push to subscribed clients on
//! the change bus ([`shelbi_state::ChangeNotification::Docs`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use shelbi_app::docs::{
    Author, DocsFailure, EntryKind, FailureKind, NodeKind, SaveKind, SyncOp, SyncState, DocsCommit, DocsConflict, DocsEntry, DocsMatch,
    DocsNode, DocsReply, DocsRequest, DocsSetup, DocsSetupLine, DocsStatus, DocsTask,
};
use shelbi_app::settings::machine_check::StageState;
use shelbi_core::{Project, DocsConfig, DocsSource, DocsSyncMode};
use shelbi_docs::service::{
    ChangeSource, DocsService, EventSink, OpError, Save, Saved, ServiceSpec, StatusReport, SyncStatus, Timing,
};
use shelbi_docs::sync::renames::Move;
use shelbi_docs::sync::{Layout, SetupStep, SyncError};

/// How long docs whose project closed keeps running after its last
/// request (an agent or the CLI may still be writing to it).
const IDLE_STOP: Duration = Duration::from_secs(10 * 60);

/// How long a failed start (a remote out of reach while creating the
/// worktree) waits before the next tick retries it.
const START_BACKOFF: Duration = Duration::from_secs(60);

/// How long `shelbi docs sync now` waits for its sync.
const SYNC_NOW_WAIT: Duration = Duration::from_secs(180);

/// The longest `paths=` value an event line carries before it summarizes.
const MAX_PATHS_BYTES: usize = 2048;

/// How long a request that finds the docs' service still starting waits for
/// it before answering that it is. Opening docs that are already set up takes a
/// moment, and so does most setups; only a slow one is worth telling about.
/// (A [`DocsRequest::Status`] never waits for a setup.)
const STARTING_WAIT: Duration = Duration::from_secs(2);

/// One project's service, while it runs, its start, and its start backoff.
#[derive(Default)]
struct Slot {
    running: Option<Running>,
    /// A thread is starting the service now, without holding the slot's lock:
    /// setting docs up fetches from the remote, which can take minutes.
    starting: Option<Starting>,
    /// The last start's failure.
    failed: Option<SetupFailure>,
}

/// A start that failed.
#[derive(Debug, Clone)]
struct SetupFailure {
    at: Instant,
    why: String,
    /// The steps it took, the last the one that failed; `None` when it wasn't
    /// a setup, or failed before its first step.
    setup: Option<DocsSetup>,
}

impl Slot {
    fn backing_off(&self) -> bool {
        self.failed.as_ref().is_some_and(|f| f.at.elapsed() < START_BACKOFF)
    }
}

/// What a start in progress is doing.
#[derive(Debug, Clone)]
struct Starting {
    /// Setting the docs up (they aren't there yet), not only opening
    /// them.
    creating: bool,
    /// Where the setup is, once its first step has begun.
    progress: Option<Progress>,
}

impl Starting {
    fn setup(&self) -> Option<DocsSetup> {
        self.progress.as_ref().map(Progress::running)
    }
}

/// Where a setup is: its steps, and the one that is running.
#[derive(Debug, Clone)]
struct Progress {
    /// What the remote is called ([`shelbi_state::git_host::origin_label`]).
    remote: String,
    steps: Vec<SetupStep>,
    at: usize,
    since: Instant,
}

impl Progress {
    fn line(&self, i: usize, state: StageState) -> DocsSetupLine {
        let step = &self.steps[i];
        DocsSetupLine {
            text: step_text(step, &self.remote, state),
            state,
            detail: None,
            limit_secs: step.limit().as_secs(),
        }
    }

    /// The steps with the current one running.
    fn running(&self) -> DocsSetup {
        let state = |i: usize| match i.cmp(&self.at) {
            std::cmp::Ordering::Less => StageState::Passed,
            std::cmp::Ordering::Equal => StageState::Running,
            std::cmp::Ordering::Greater => StageState::Waiting,
        };
        DocsSetup {
            steps: (0..self.steps.len()).map(|i| self.line(i, state(i))).collect(),
            running_ms: self.since.elapsed().as_millis() as u64,
        }
    }

    /// The steps up to the current one, which failed for `error`.
    fn failed(&self, error: &SyncError) -> DocsSetup {
        let mut steps: Vec<_> = (0..self.at).map(|i| self.line(i, StageState::Passed)).collect();
        let mut last = self.line(self.at, StageState::Failed);
        if let (SetupStep::CheckRemote { branch }, true) = (&self.steps[self.at], error.is_offline()) {
            last.text = format!("Couldn’t reach {} for {branch}", self.remote);
        }
        last.detail = Some(error.to_string());
        steps.push(last);
        DocsSetup { steps, running_ms: 0 }
    }
}

/// `step` in words, for where it stands.
fn step_text(step: &SetupStep, remote: &str, state: StageState) -> String {
    // "Check", "Checking", "Checked", then the rest; a failure is "Couldn’t
    // create" and the rest.
    let (verb, rest) = match step {
        SetupStep::CheckRemote { branch } => (["Check", "Checking", "Checked"], format!("{remote} for {branch}")),
        SetupStep::CheckOut { what } => (["Check out", "Checking out", "Checked out"], what.clone()),
        SetupStep::CreateBranch => (["Create", "Creating", "Created"], "the docs branch".into()),
        SetupStep::StarterFiles => (["Add", "Adding", "Added"], "starter files".into()),
    };
    match state {
        StageState::Waiting | StageState::Skipped => format!("{} {rest}", verb[0]),
        StageState::Running => format!("{} {rest}…", verb[1]),
        StageState::Passed | StageState::Attention => format!("{} {rest}", verb[2]),
        StageState::Failed if matches!(step, SetupStep::CheckRemote { .. }) => format!("Couldn’t reach {rest}"),
        StageState::Failed => format!("Couldn’t {} {rest}", verb[0].to_lowercase()),
    }
}

struct Running {
    service: Arc<DocsService>,
    config: DocsConfig,
    last_used: Instant,
}

/// A project's [`Slot`], and the signal that its start ended.
#[derive(Default)]
struct Cell {
    slot: Mutex<Slot>,
    started: Condvar,
}

type Registry = Mutex<HashMap<String, Arc<Cell>>>;

fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn cell(project: &str) -> Arc<Cell> {
    lock(registry()).entry(project.to_string()).or_default().clone()
}

/// The worktree a project's docs live in: `<project dir>/docs/`. One set up
/// before Documentation was called that is at `wiki/`, and is moved here the
/// first time it's asked for ([`moved_from_legacy`]).
pub fn docs_dir(project: &str) -> Result<PathBuf, String> {
    let dir = shelbi_state::project_dir(project).map_err(|e| e.to_string())?;
    Ok(moved_from_legacy(&dir, LEGACY_WORKTREE, "docs"))
}

/// The directory `source: state` docs live in: `<project dir>/docs-state/`.
/// Not `docs/`, the git modes' worktree, so switching the source never mixes
/// the two or finds the other's files in its way.
pub fn state_docs_dir(project: &str) -> Result<PathBuf, String> {
    let dir = shelbi_state::project_dir(project).map_err(|e| e.to_string())?;
    Ok(dir.join("docs-state"))
}

fn conflicts_file(project: &str) -> Result<PathBuf, String> {
    let dir = shelbi_state::project_dir(project).map_err(|e| e.to_string())?;
    Ok(moved_from_legacy(&dir, LEGACY_CONFLICTS_FILE, "docs-conflicts.json"))
}

/// Where the docs' worktree and its held-conflicts file were kept before
/// Documentation was called that, beside the project's other state.
const LEGACY_WORKTREE: &str = "wiki";
const LEGACY_CONFLICTS_FILE: &str = "wiki-conflicts.json";

/// `dir/current`, after moving `dir/legacy` there when only the legacy one
/// exists. A git worktree moves with `git worktree move` (so the hub
/// checkout's record of it follows, and nothing uncommitted is lost);
/// anything else with a rename. When the move fails the legacy path is
/// returned and used as is, so the documents are never out of reach; the
/// next start tries again.
fn moved_from_legacy(dir: &Path, legacy: &str, current: &str) -> PathBuf {
    static MOVING: Mutex<()> = Mutex::new(());
    let _guard = lock(&MOVING);
    let (old, new) = (dir.join(legacy), dir.join(current));
    if new.exists() || !old.exists() {
        return new;
    }
    let moved = if old.join(".git").is_file() {
        worktree_move_command(&old)
            .args(["worktree", "move"])
            .arg(&old)
            .arg(&new)
            .envs(git_env())
            .output()
            .map_err(|e| e.to_string())
            .and_then(|out| {
                if out.status.success() {
                    Ok(())
                } else {
                    Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
                }
            })
    } else {
        std::fs::rename(&old, &new).map_err(|e| e.to_string())
    };
    match moved {
        Ok(()) => {
            tracing::info!(from = %old.display(), to = %new.display(), "docs: moved from its pre-rename place");
            new
        }
        Err(e) => {
            tracing::warn!(from = %old.display(), to = %new.display(), error = %e, "docs: couldn't move from its pre-rename place; using it there");
            old
        }
    }
}

/// A `git` that can `worktree move` the linked worktree `old`: run from
/// inside it on Unix. Windows can't rename a directory that is a process's
/// cwd, so there git runs from `old`'s parent against the repository's common
/// git dir instead.
fn worktree_move_command(old: &Path) -> std::process::Command {
    let mut cmd = shelbi_core::platform::command("git");
    #[cfg(windows)]
    {
        let common = shelbi_core::platform::command("git")
            .arg("-C")
            .arg(old)
            .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
            .envs(git_env())
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
            .filter(|s| !s.is_empty());
        if let (Some(common), Some(parent)) = (common, old.parent()) {
            cmd.current_dir(parent).arg("--git-dir").arg(common);
            return cmd;
        }
    }
    cmd.arg("-C").arg(old);
    cmd
}

/// The docs `project` has: its `docs:` block, else the default when its
/// worktree is already there (or `create` asks for one), else none.
fn effective_config(project: &Project, create: bool) -> Result<Option<DocsConfig>, String> {
    if let Some(cfg) = &project.docs {
        return Ok(Some(cfg.clone()));
    }
    if create || docs_dir(&project.name)?.join(".git").exists() {
        return Ok(Some(DocsConfig::default()));
    }
    Ok(None)
}

/// The project's hub checkout: its first local machine's `work_dir`.
pub(crate) fn hub_checkout(project: &Project) -> Result<PathBuf, String> {
    if project.no_git() {
        return Err("this project has no Git repository to keep its docs in".to_string());
    }
    project
        .machines
        .iter()
        .find(|m| matches!(m.kind, shelbi_core::MachineKind::Local))
        .map(|m| m.work_dir.clone())
        .ok_or_else(|| "the project has no local machine to keep its docs on".to_string())
}

/// The service spec for `project`'s docs as `config` describes it.
pub fn spec_for(project: &Project, config: &DocsConfig) -> Result<ServiceSpec, String> {
    config.validate().map_err(|e| e.to_string())?;
    let layout = match config.worktree_branch() {
        // No repository is needed, nor a local machine to have one on.
        None => Layout::plain(state_docs_dir(&project.name)?),
        Some(branch) => {
            let (repo, worktree) = (hub_checkout(project)?, docs_dir(&project.name)?);
            match config.folder() {
                Some(folder) => Layout::folder(repo, worktree, branch, folder, project.base_branch()),
                None => Layout::branch(repo, worktree, branch),
            }
        }
    };
    let pull_requests: Option<Arc<dyn shelbi_docs::sync::pr::PullRequests>> = match config.source {
        DocsSource::Folder => Some(Arc::new(shelbi_docs::sync::pr::GhPullRequests::docs(shelbi_core::gh_cli::command))),
        DocsSource::Branch | DocsSource::State => None,
    };
    Ok(ServiceSpec {
        layout,
        name: project.display_label().to_string(),
        auto: config.sync == DocsSyncMode::Auto,
        conflicts_file: conflicts_file(&project.name)?,
        timing: Timing::default(),
        git_env: git_env(),
        pull_requests,
    })
}

/// Extra environment for the services' git: none in production (the
/// user's own config applies); a test's isolated git config otherwise.
#[cfg(not(test))]
pub(crate) fn git_env() -> Vec<(String, String)> {
    Vec::new()
}

#[cfg(test)]
pub(crate) fn git_env() -> Vec<(String, String)> {
    tests::GIT_ENV.with(|e| e.borrow().clone())
}

/// What [`service`] found.
enum Found {
    Running(Arc<DocsService>),
    /// The project has no docs.
    None,
    /// Its service is still starting: setting the docs up, or only opening
    /// them.
    Starting(Starting),
    /// The start this caller asked for failed or, for [`Need::Status`], the
    /// last setup did, too recently to try again.
    Failed(SetupFailure),
}

/// What a caller wants of [`service`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Need {
    /// The service, for docs the project has.
    Docs,
    /// The service, setting docs up for a project that has none.
    Create,
    /// Only where the docs stand. Never waits for a setup: one that is due is
    /// begun on a thread of its own.
    Status,
}

/// `project`'s running service, started if it has docs (or `need` asks for
/// some). The start runs without the slot's lock; whoever else asks
/// meanwhile hears [`Found::Starting`].
fn service(project: &str, need: Need) -> Result<Found, String> {
    let loaded = shelbi_state::load_project(project).map_err(|e| e.to_string())?;
    let config = effective_config(&loaded, need == Need::Create)?;
    let cell = cell(project);
    let mut slot = lock(&cell.slot);
    let asked = Instant::now();
    while let Some(starting) = &slot.starting {
        let waited = asked.elapsed();
        if waited >= STARTING_WAIT || (starting.creating && need == Need::Status) {
            return Ok(Found::Starting(starting.clone()));
        }
        slot = cell.started.wait_timeout(slot, STARTING_WAIT - waited).unwrap_or_else(|p| p.into_inner()).0;
    }
    let Some(config) = config else {
        let stopped = slot.running.take();
        drop(slot);
        drop(stopped);
        return Ok(Found::None);
    };
    if let Some(running) = slot.running.as_mut() {
        if running.config == config {
            running.last_used = Instant::now();
            return Ok(Found::Running(running.service.clone()));
        }
    }
    let spec = spec_for(&loaded, &config)?;
    let creating = !spec.layout.is_set_up();
    if creating && need == Need::Status && slot.backing_off() {
        // The end of a failed setup is announced, and clients answer that by
        // asking for the status: trying again here would never stop.
        if let Some(failed) = &slot.failed {
            return Ok(Found::Failed(failed.clone()));
        }
    }
    // The block changed (or nothing runs yet): start afresh.
    let starting = Starting { creating, progress: None };
    slot.starting = Some(starting.clone());
    let start = Start {
        project: project.to_string(),
        config: Some(config),
        replaces: slot.running.take(),
        creating,
        cell: cell.clone(),
        git_host: loaded.git_host(),
        over: false,
    };
    drop(slot);
    if creating && need == Need::Status {
        std::thread::Builder::new()
            .name("shelbi-docs-setup".into())
            .spawn(move || {
                if let Err(e) = start.run(spec) {
                    tracing::warn!(error = %e.why, "docs: setup failed");
                }
            })
            .map_err(|e| format!("couldn't start setting up the docs: {e}"))?;
        return Ok(Found::Starting(starting));
    }
    Ok(match start.run(spec) {
        Ok(service) => Found::Running(service),
        Err(failed) => Found::Failed(failed),
    })
}

/// A start this thread took on (it set [`Slot::starting`]). Dropping it before
/// it has an outcome ends the start too, so one that panics (or whose thread
/// never ran) doesn't leave the docs "starting" for good.
struct Start {
    project: String,
    config: Option<DocsConfig>,
    /// The service on the old block, stopped before the new one starts.
    replaces: Option<Running>,
    creating: bool,
    cell: Arc<Cell>,
    /// The project's `git.host` setting, for what the remote is called.
    git_host: Option<shelbi_core::GitHost>,
    /// The outcome is in the slot: another start may own it by now.
    over: bool,
}

impl Start {
    fn run(mut self, spec: ServiceSpec) -> Result<Arc<DocsService>, SetupFailure> {
        drop(self.replaces.take());
        self.announce("setting-up");
        let sink = Arc::new(HubSink {
            project: self.project.clone(),
        });
        let remote = if self.creating && spec.layout.is_git() {
            shelbi_state::git_host::origin_label(self.git_host, &spec.layout.repo)
        } else {
            String::new()
        };
        let cell = self.cell.clone();
        let started = DocsService::start_reporting(spec, sink, &mut |steps, at| {
            if let Some(starting) = lock(&cell.slot).starting.as_mut() {
                starting.progress =
                    Some(Progress { remote: remote.clone(), steps: steps.to_vec(), at, since: Instant::now() });
            }
        });
        let mut slot = lock(&self.cell.slot);
        let progress = slot.starting.take().and_then(|s| s.progress);
        self.over = true;
        let result = match started {
            Ok((service, setup)) => {
                let service = Arc::new(service);
                tracing::info!(project = %self.project, ?setup, root = %service.root().display(), "docs: service started");
                slot.failed = None;
                slot.running = self.config.take().map(|config| Running {
                    service: service.clone(),
                    config,
                    last_used: Instant::now(),
                });
                Ok(service)
            }
            Err(e) => {
                let failed = SetupFailure {
                    at: Instant::now(),
                    why: e.to_string(),
                    setup: progress.map(|p| p.failed(&e)),
                };
                slot.failed = Some(failed.clone());
                Err(failed)
            }
        };
        drop(slot);
        self.cell.started.notify_all();
        // Said after the slot has the outcome, so a client that asks on
        // hearing it reads it.
        match &result {
            Ok(service) => self.announce(&service.status().status.to_string()),
            Err(failed) => self.announce(&format!("error {}", failed.why)),
        }
        result
    }

    /// Tell the clients a setup began or ended, so one showing "setting up"
    /// asks again. (Opening docs that are set up says nothing.) Not an
    /// `events.log` line: only the screens follow it.
    fn announce(&self, status: &str) {
        if self.creating {
            shelbi_state::publish_change(shelbi_state::ChangeNotification::DocsStatus {
                project: self.project.clone(),
                status: status.to_string(),
            });
        }
    }
}

impl Drop for Start {
    fn drop(&mut self) {
        if !self.over {
            lock(&self.cell.slot).starting = None;
            self.cell.started.notify_all();
        }
    }
}

/// One docs tick: start a service for each open project with docs, and
/// stop those whose project closed and that have sat unused for a while.
pub fn reconcile(open: &[String]) {
    for project in open {
        if lock(&cell(project).slot).backing_off() {
            continue;
        }
        let error = match service(project, Need::Docs) {
            Ok(Found::Failed(failed)) => failed.why,
            Ok(_) => continue,
            Err(e) => e,
        };
        tracing::warn!(project = %project, %error, "docs: service didn't start");
    }
    let cells: Vec<(String, Arc<Cell>)> = lock(registry()).iter().map(|(p, c)| (p.clone(), c.clone())).collect();
    for (project, cell) in cells {
        if open.contains(&project) {
            continue;
        }
        let mut slot = lock(&cell.slot);
        if slot.running.as_ref().is_some_and(|r| r.last_used.elapsed() >= IDLE_STOP) {
            tracing::info!(project = %project, "docs: service stopped (project closed)");
            slot.running = None;
        }
    }
}

/// Stop every service (the daemon is exiting). Each commits what's pending.
/// A setup still running is left to end with the process.
pub fn stop_all() {
    let cells: Vec<Arc<Cell>> = lock(registry()).drain().map(|(_, c)| c).collect();
    for cell in cells {
        lock(&cell.slot).running = None;
    }
}

/// Run one docs request for `project`. Blocking, but while the docs are being
/// set up only briefly: the answer is then that they are.
pub fn answer(project: &str, req: DocsRequest) -> DocsReply {
    let need = match req {
        DocsRequest::Init => Need::Create,
        DocsRequest::Status => Need::Status,
        _ => Need::Docs,
    };
    let svc = match service(project, need) {
        Ok(Found::Running(svc)) => svc,
        Ok(Found::None) if need == Need::Status => return DocsReply::Status(DocsStatus::not_set_up()),
        Ok(Found::None) => {
            return DocsReply::failed(
                FailureKind::NotSetUp,
                format!("project `{project}` has no docs yet; `shelbi docs init` sets them up"),
            )
        }
        Ok(Found::Starting(starting)) => return starting_reply(&req, &starting),
        Ok(Found::Failed(failed)) if need == Need::Status => {
            return DocsReply::Status(DocsStatus::setup_failed(failed.why).with_setup(failed.setup))
        }
        Ok(Found::Failed(failed)) => {
            return DocsReply::Failed(DocsFailure {
                kind: FailureKind::Failed,
                message: format!("couldn't set up the docs: {}", failed.why),
                setup: failed.setup,
                moved_to: None,
            })
        }
        Err(e) => return DocsReply::failed(FailureKind::Failed, e),
    };
    let source_kind = shelbi_state::load_project(project)
        .ok()
        .and_then(|p| p.docs)
        .map(|w| w.source)
        .unwrap_or_default();
    answer_for(&svc, source_kind, Some(project), req)
}

/// The folder `project`'s docs are in here, and the text of its document
/// `path`: what an image the document shows is found by
/// ([`shelbi_app::far_files`]).
pub(crate) fn document(project: &str, path: &str) -> Result<(PathBuf, String), String> {
    match service(project, Need::Docs)? {
        Found::Running(svc) => {
            let text = svc.read(path).map_err(|e| e.to_string())?;
            Ok((svc.root().to_path_buf(), text))
        }
        Found::None => Err(format!("project `{project}` has no docs yet")),
        Found::Starting(_) => Err("the docs are still being opened".to_string()),
        Found::Failed(failed) => Err(failed.why),
    }
}

/// The answer to `req` while the docs' service starts: a status that says so,
/// for the requests answered with one, else a failure that does.
fn starting_reply(req: &DocsRequest, starting: &Starting) -> DocsReply {
    match req {
        DocsRequest::Init | DocsRequest::Status | DocsRequest::Sync(_) => {
            DocsReply::Status(DocsStatus::in_setup().with_setup(starting.setup()))
        }
        _ if starting.creating => DocsReply::failed(
            FailureKind::NotSetUp,
            "the docs are still being set up; try again in a moment",
        ),
        _ => DocsReply::failed(FailureKind::Failed, "the docs are still being opened; try again in a moment"),
    }
}

/// Run `req` against a running service.
pub fn answer_with(svc: &DocsService, source_kind: DocsSource, req: DocsRequest) -> DocsReply {
    answer_for(svc, source_kind, None, req)
}

/// [`answer_with`] for `project`, which names the docs an
/// [`DocsRequest::Open`] is announced for.
fn answer_for(svc: &DocsService, source_kind: DocsSource, project: Option<&str>, req: DocsRequest) -> DocsReply {
    use shelbi_docs::markdown::{compose, sections};
    let status = |svc: &DocsService| DocsReply::Status(status_reply(&svc.status(), source_kind));
    let result: Result<DocsReply, OpError> = match req {
        DocsRequest::Init | DocsRequest::Status => Ok(status(svc)),
        DocsRequest::Tree { path } => tree(svc.root(), path.as_deref().unwrap_or("")).map(DocsReply::Tree),
        DocsRequest::Read { path, section } => svc.read(&path).and_then(|content| {
            let content = match section {
                Some(h) => sections::read_section(&content, &h).map_err(section_error)?,
                None => content,
            };
            Ok(DocsReply::Doc { path, content })
        }),
        DocsRequest::Write {
            path,
            content,
            section,
            by,
            save,
        } => match section {
            None => svc.write(&path, &content, save_kind(save), source(by)),
            Some(h) => svc.update(&path, source(by), |c| compose::write_section(c, &h, &content).map_err(section_error)),
        }
        .map(|at| saved(&path, at)),
        DocsRequest::Overwrite {
            path,
            content,
            title,
            by,
        } => svc
            .update(&path, source(by), |c| Ok(compose::render_write_output(c, &content, title.as_deref())))
            .map(|at| saved(&path, at)),
        DocsRequest::Append {
            path,
            content,
            section,
            by,
        } => svc
            .update(&path, source(by), |c| match &section {
                None => Ok(compose::append_to_document(c, &content)),
                Some(h) => compose::append_to_section(c, h, &content).map_err(section_error),
            })
            .map(|at| saved(&path, at)),
        DocsRequest::Prepend {
            path,
            content,
            section,
            by,
        } => svc
            .update(&path, source(by), |c| match &section {
                None => Ok(compose::prepend_to_document(c, &content)),
                Some(h) => compose::prepend_to_section(c, h, &content).map_err(section_error),
            })
            .map(|at| saved(&path, at)),
        DocsRequest::Attach {
            path,
            name,
            image,
            alt,
            section,
            by,
        } => attach(svc, &path, (&name, &image.0), &alt, section.as_deref(), source(by)),
        DocsRequest::New {
            path,
            content,
            title,
            by,
        } => new(svc, &path, content.as_deref(), title.as_deref(), source(by)),
        DocsRequest::Move { from, to, by } => svc.rename(&from, &to, source(by)).map(|()| DocsReply::Done),
        DocsRequest::Copy { from, to, by } => svc.copy(&from, &to, source(by)).map(|()| DocsReply::Done),
        DocsRequest::Remove { path, section, by } => match section {
            None => svc.remove(&path, source(by)).map(|()| DocsReply::Done),
            Some(h) => svc
                .update(&path, source(by), |c| compose::remove_section(c, &h).map_err(section_error))
                .map(|at| saved(&path, at)),
        },
        DocsRequest::Trash { path, by } => svc.trash(&path, source(by)).map(|token| DocsReply::Trashed { token }),
        DocsRequest::Untrash { token, by } => svc.untrash(&token, source(by)).map(|_| DocsReply::Done),
        DocsRequest::Reorder { folder, order, by } => {
            svc.set_folder_order(&folder, &order, source(by)).map(|()| DocsReply::Done)
        }
        DocsRequest::Search { query, folder, regex } => search(svc.root(), &query, folder, regex).map(DocsReply::Matches),
        DocsRequest::List { path } => list(svc.root(), path.as_deref().unwrap_or("")).map(DocsReply::Entries),
        DocsRequest::Tasks { path, section, pending } => {
            tasks(svc, &path, section.as_deref(), pending).map(DocsReply::Tasks)
        }
        DocsRequest::SetTask {
            path,
            text,
            section,
            checked,
            by,
        } => svc
            .update(&path, source(by), |c| set_task(c, &text, section.as_deref(), checked))
            .map(|at| saved(&path, at)),
        DocsRequest::Diff { path } => svc.diff(path.as_deref()).map(DocsReply::Text),
        DocsRequest::Log { path, limit } => svc.log(path.as_deref(), limit).map(|commits| {
            DocsReply::Log(
                commits
                    .into_iter()
                    .map(|c| DocsCommit {
                        sha: c.sha,
                        author: c.author,
                        date: c.date,
                        subject: c.subject,
                        paths: c.paths,
                        by: match c.by.as_slice() {
                            [one] if one == "agent" => Some(Author::Agent),
                            [one] if one == "person" => Some(Author::Person),
                            _ => None,
                        },
                    })
                    .collect(),
            )
        }),
        DocsRequest::Open { path } => open(svc, project, path),
        // A client showing the docs says so whatever their source.
        DocsRequest::Sync(op) if op != SyncOp::Active && !svc.is_git() => Err(OpError::Invalid(NO_SYNC.into())),
        DocsRequest::Sync(op) => {
            match op {
                SyncOp::Now => {
                    svc.sync_now(SYNC_NOW_WAIT);
                }
                SyncOp::Pause => svc.pause(),
                SyncOp::Resume => svc.resume(),
                SyncOp::Active => svc.touch_active(),
            }
            Ok(status(svc))
        }
        DocsRequest::Conflict { path } => svc
            .conflict(&path)
            .map(|c| DocsReply::Conflict(wire_conflict(c)))
            .ok_or_else(|| OpError::Conflict(format!("`{path}` isn't in conflict"))),
        DocsRequest::Resolve { path, resolution, by } => svc
            .resolve_with(&path, source(by), |held| {
                shelbi_app::docs_conflict::resolve(&wire_conflict(held.clone()), &resolution).map_err(OpError::Conflict)
            })
            .map(|at| saved(&path, at)),
    };
    result.unwrap_or_else(|e| match &e {
        OpError::NotFound(path) => match svc.moved_to(path) {
            Some(to) => moved_failure(path, to),
            None => op_failure(e),
        },
        _ => op_failure(e),
    })
}

/// Why docs outside git refuse a sync.
const NO_SYNC: &str = "there's nothing to sync: these docs are kept in Shelbi's project state folder, not in git";

/// The failure for a document that isn't at `path` any more.
fn moved_failure(path: &str, to: String) -> DocsReply {
    DocsReply::Failed(DocsFailure {
        kind: FailureKind::NotFound,
        message: format!("not found: {path} (it's at {to} now)"),
        setup: None,
        moved_to: Some(to),
    })
}

/// The answer to a write that asked for `path`.
fn saved(path: &str, at: Saved) -> DocsReply {
    if at.path == path.trim_matches('/') {
        return DocsReply::Done;
    }
    DocsReply::Saved { path: at.path, why: at.why }
}

fn save_kind(save: SaveKind) -> Save {
    match save {
        SaveKind::Replace => Save::Replace,
        SaveKind::Edited => Save::Edited,
        SaveKind::Typing => Save::Typing,
    }
}

/// A new document or folder (see [`DocsRequest::New`]).
fn new(
    svc: &DocsService,
    path: &str,
    content: Option<&str>,
    title: Option<&str>,
    by: ChangeSource,
) -> Result<DocsReply, OpError> {
    let title = title.map(str::trim).filter(|t| !t.is_empty());
    let in_folder = path.ends_with('/') || matches!(path, "" | ".");
    if let Some(title) = title.filter(|_| in_folder) {
        return svc
            .create_titled(path, title, &new_document(path, content, Some(title)), by)
            .map(|at| saved(path, at));
    }
    if path.ends_with(".md") {
        let text = new_document(path, content, title);
        // A title made from the file name says nothing the name doesn't.
        let own = content.and_then(shelbi_docs::doc_rename::heading);
        let titled = title.is_some() || (own.is_some() && own == shelbi_docs::doc_rename::heading(&text));
        return svc.create_document(path, &text, titled, by).map(|at| saved(path, at));
    }
    svc.create_folder(path, by)?;
    if let Some(description) = content.map(str::trim).filter(|c| !c.is_empty()) {
        describe_folder(svc, path, description, by)?;
    }
    Ok(DocsReply::Done)
}

/// Add an image to a document (see [`DocsRequest::Attach`]).
fn attach(
    svc: &DocsService,
    path: &str,
    (name, bytes): (&str, &[u8]),
    alt: &str,
    section: Option<&str>,
    by: ChangeSource,
) -> Result<DocsReply, OpError> {
    // Whoever sent it checked it too, but may be an agent's own script.
    let name = shelbi_app::docs_image::stored_name(name, bytes).map_err(OpError::Invalid)?;
    let mut markdown = String::new();
    let (saved, image) = svc.attach_image(path, &name, bytes, by, |text, link| {
        markdown = shelbi_app::docs_image::markdown(alt, link);
        shelbi_docs::markdown::compose::append_block(text, section, &markdown).map_err(section_error)
    })?;
    Ok(DocsReply::Attached { path: saved.path, image, markdown })
}

fn wire_conflict(c: shelbi_docs::sync::conflicts::Conflict) -> DocsConflict {
    DocsConflict {
        path: c.path,
        base: c.base,
        ours: c.ours,
        theirs: c.theirs,
        detected_at: c.detected_at,
    }
}

fn source(by: Author) -> ChangeSource {
    match by {
        Author::Person => ChangeSource::Local,
        Author::Agent => ChangeSource::Agent,
    }
}

fn op_failure(e: OpError) -> DocsReply {
    let kind = match &e {
        OpError::NotFound(_) => FailureKind::NotFound,
        OpError::Invalid(_) => FailureKind::Invalid,
        OpError::Exists(_) => FailureKind::Exists,
        OpError::Conflict(_) => FailureKind::Conflict,
        OpError::Failed(_) => FailureKind::Failed,
    };
    DocsReply::failed(kind, e.to_string())
}

fn section_error(e: shelbi_docs::markdown::MarkdownError) -> OpError {
    use shelbi_docs::markdown::MarkdownError;
    match e {
        MarkdownError::SectionNotFound(h) => OpError::NotFound(format!("section `{h}`")),
        MarkdownError::TaskNotFound(t) => OpError::NotFound(format!("a task matching `{t}`")),
        other => OpError::Invalid(other.to_string()),
    }
}

/// A new document's text: `content` under `# <title>`, in place of the H1 it
/// starts with, if any. With no title, `content`'s H1 is it, else one made
/// from the file name.
fn new_document(path: &str, content: Option<&str>, title: Option<&str>) -> String {
    use shelbi_docs::markdown::compose;
    let content = content.unwrap_or("");
    match title {
        Some(title) => compose::render_write_output("", content, Some(title)),
        None => {
            let stem = Path::new(path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            compose::render_new_document(&shelbi_docs::fs::paths::humanize_folder_name(&stem), content)
        }
    }
}

/// Give a folder a description: its `.contextstore/settings.yml`, as
/// ContextStore writes it.
fn describe_folder(svc: &DocsService, path: &str, description: &str, by: ChangeSource) -> Result<(), OpError> {
    use shelbi_docs::fs::settings::{ProjectSettings, ProjectSettingsFile};
    let name = path.trim_matches('/').rsplit('/').next().unwrap_or(path).to_string();
    let file = ProjectSettingsFile::current(ProjectSettings {
        name,
        icon: None,
        description: Some(description.to_string()),
    });
    let yaml = yaml_serde::to_string(&file).map_err(|e| OpError::Failed(e.to_string()))?;
    svc.write(&format!("{}/.contextstore/settings.yml", path.trim_matches('/')), &yaml, Save::Replace, by)
        .map(|_| ())
}

/// Check or uncheck the one task matching `needle` (in `section` when
/// given), as `cstore check` does: the match is made within the section,
/// the toggle on the whole document by the matched task's full text.
fn set_task(content: &str, needle: &str, section: Option<&str>, checked: bool) -> Result<String, OpError> {
    use shelbi_docs::markdown::{sections, tasks, MarkdownError};
    let needle = match section {
        None => needle.to_string(),
        Some(h) => {
            let scoped = sections::read_section(content, h).map_err(section_error)?;
            let lowered = needle.to_lowercase();
            let found: Vec<tasks::Task> =
                tasks::list(&scoped).into_iter().filter(|t| t.text.to_lowercase().contains(&lowered)).collect();
            match found.len() {
                0 => return Err(section_error(MarkdownError::TaskNotFound(needle.to_string()))),
                1 => found[0].text.clone(),
                count => {
                    return Err(section_error(MarkdownError::AmbiguousTask {
                        needle: needle.to_string(),
                        count,
                    }))
                }
            }
        }
    };
    let out = if checked {
        tasks::check(content, &needle)
    } else {
        tasks::uncheck(content, &needle)
    };
    out.map(|mut o| {
        if content.ends_with('\n') && !o.ends_with('\n') {
            o.push('\n');
        }
        o
    })
    .map_err(section_error)
}

/// The tasks of the document at `path`, or of every document directly in
/// the folder at `path`, with document line numbers.
fn tasks(svc: &DocsService, path: &str, section: Option<&str>, pending: bool) -> Result<Vec<DocsTask>, OpError> {
    use shelbi_docs::markdown::sections;
    let abs = svc.resolve_path(path)?;
    let root = svc.root();
    let docs: Vec<String> = if abs.is_dir() {
        let folder_name = abs.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        shelbi_docs::model::list_documents(&abs, root, &folder_name)
            .map_err(|e| OpError::Failed(e.to_string()))?
            .into_iter()
            .map(|d| relative(root, &d.path))
            .collect()
    } else {
        vec![path.trim_matches('/').to_string()]
    };
    let folder_mode = abs.is_dir();
    let mut out = Vec::new();
    for doc in docs {
        let content = svc.read(&doc)?;
        let (text, offset) = match section {
            None => (content.clone(), 0),
            Some(h) => match sections::find_section(&content, h) {
                Ok(found) => (sections::read_section(&content, h).map_err(section_error)?, found.start_line - 1),
                // Across a folder, a document without the section has none
                // of its tasks.
                Err(_) if folder_mode => continue,
                Err(e) => return Err(section_error(e)),
            },
        };
        for task in shelbi_docs::markdown::tasks::list(&text) {
            if pending && task.checked {
                continue;
            }
            out.push(DocsTask {
                path: doc.clone(),
                line: task.line + offset,
                checked: task.checked,
                text: task.text,
            });
        }
    }
    Ok(out)
}

/// Announce that someone wants to see the docs at `path`.
fn open(svc: &DocsService, project: Option<&str>, path: Option<String>) -> Result<DocsReply, OpError> {
    let path = path.map(|p| p.trim_matches('/').to_string()).filter(|p| !p.is_empty());
    if let Some(p) = &path {
        if !svc.resolve_path(p)?.exists() {
            return Err(OpError::NotFound(p.clone()));
        }
    }
    if let Some(project) = project {
        shelbi_state::publish_change(shelbi_state::ChangeNotification::DocsOpen {
            project: project.to_string(),
            path,
        });
    }
    Ok(DocsReply::Done)
}

fn relative(root: &Path, abs: &Path) -> String {
    abs.strip_prefix(root).unwrap_or(abs).to_string_lossy().replace('\\', "/")
}

/// One folder's entries (its subfolders, then its documents, each with its
/// counts), or a document's headings when `under` is a document.
pub fn list(root: &Path, under: &str) -> Result<Vec<DocsEntry>, OpError> {
    use shelbi_docs::markdown::compose;
    let under = under.trim_matches('/');
    let fail = |e: shelbi_docs::fs::FsError| OpError::Failed(e.to_string());
    let abs = if under.is_empty() {
        root.to_path_buf()
    } else {
        shelbi_docs::fs::paths::resolve_in_space(root, under).map_err(|e| OpError::Invalid(e.to_string()))?
    };
    if abs.is_file() {
        let content = std::fs::read_to_string(&abs).map_err(|e| OpError::Failed(e.to_string()))?;
        return Ok(compose::section_counts(&content)
            .into_iter()
            .map(|s| DocsEntry {
                kind: EntryKind::Section,
                name: s.heading,
                path: under.to_string(),
                title: s.text,
                level: s.level,
                lines: s.lines,
                words: s.words,
                bytes: 0,
                documents: 0,
            })
            .collect());
    }
    if !abs.is_dir() {
        return Err(OpError::NotFound(under.to_string()));
    }
    let folder_name = if under.is_empty() {
        shelbi_docs::fs::settings::load_space_settings(root)
            .map(|s| s.name)
            .unwrap_or_default()
    } else {
        abs.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    };
    let mut out = Vec::new();
    for folder in shelbi_docs::fs::tree::build_children(root, Some(root), under).map_err(fail)? {
        if shelbi_docs::images::is_images_folder(&folder.path) {
            continue;
        }
        let documents = shelbi_docs::model::list_documents(&folder.path, root, &folder.name)
            .map(|d| d.len())
            .unwrap_or(0);
        out.push(DocsEntry {
            kind: EntryKind::Folder,
            title: folder.name.clone(),
            name: folder.name,
            path: folder.relative_path,
            level: 0,
            lines: 0,
            words: 0,
            bytes: 0,
            documents,
        });
    }
    for doc in shelbi_docs::model::list_documents(&abs, root, &folder_name).map_err(fail)? {
        let content = std::fs::read_to_string(&doc.path).unwrap_or_default();
        let counts = compose::counts(&content);
        out.push(DocsEntry {
            kind: EntryKind::Document,
            name: doc.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            path: relative(root, &doc.path),
            title: doc.title,
            level: 0,
            lines: counts.lines,
            words: counts.words,
            bytes: counts.bytes,
            documents: 0,
        });
    }
    Ok(out)
}

/// The wire form of a service's status.
pub fn status_reply(report: &StatusReport, source_kind: DocsSource) -> DocsStatus {
    DocsStatus {
        set_up: true,
        setting_up: false,
        setup_error: None,
        setup: None,
        state: match &report.status {
            SyncStatus::Synced => SyncState::Synced,
            SyncStatus::Syncing => SyncState::Syncing,
            SyncStatus::Pending => SyncState::Pending,
            SyncStatus::Offline => SyncState::Offline,
            SyncStatus::Conflict => SyncState::Conflict,
            SyncStatus::Error(d) => SyncState::Error(d.clone()),
        },
        conflicts: report.conflicts.clone(),
        paused: report.paused,
        auto: report.auto,
        source: source_kind.as_str().into(),
        branch: report.branch.clone(),
        root: report.root.to_string_lossy().into_owned(),
        last_synced: report.last_synced.clone(),
        pull_request: report.pull_request.as_ref().map(|pr| pr.url.clone()),
    }
}

/// The folders and documents under `under` (docs-relative; `""` is the
/// root): subfolders in `folderOrder`, then documents pinned and by title.
pub fn tree(root: &Path, under: &str) -> Result<Vec<DocsNode>, OpError> {
    let under = under.trim_matches('/');
    let dir = if under.is_empty() {
        root.to_path_buf()
    } else {
        shelbi_docs::fs::paths::resolve_in_space(root, under).map_err(|e| OpError::Invalid(e.to_string()))?
    };
    if !dir.is_dir() {
        return Err(OpError::NotFound(under.to_string()));
    }
    let folder_name = if under.is_empty() {
        shelbi_docs::fs::settings::load_space_settings(root)
            .map(|s| s.name)
            .unwrap_or_default()
    } else {
        dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    };
    build_level(root, under, &folder_name)
}

fn build_level(root: &Path, under: &str, folder_name: &str) -> Result<Vec<DocsNode>, OpError> {
    let fail = |e: shelbi_docs::fs::FsError| OpError::Failed(e.to_string());
    let mut out = Vec::new();
    for folder in shelbi_docs::fs::tree::build_children(root, Some(root), under).map_err(fail)? {
        if shelbi_docs::images::is_images_folder(&folder.path) {
            continue;
        }
        let children = build_level(root, &folder.relative_path, &folder.name)?;
        let icon = shelbi_docs::fs::folder::folder_icon(&root.join(&folder.relative_path));
        out.push(DocsNode {
            icon,
            path: folder.relative_path,
            title: folder.name.clone(),
            name: folder.name,
            kind: NodeKind::Folder,
            children,
        });
    }
    let dir = if under.is_empty() { root.to_path_buf() } else { root.join(under) };
    for doc in shelbi_docs::model::list_documents(&dir, root, folder_name).map_err(fail)? {
        let rel = doc.path.strip_prefix(root).unwrap_or(&doc.path).to_string_lossy().replace('\\', "/");
        out.push(DocsNode {
            name: doc.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            path: rel,
            title: doc.title,
            kind: NodeKind::Document,
            icon: None,
            children: Vec::new(),
        });
    }
    Ok(out)
}

fn search(root: &Path, pattern: &str, folder: Option<String>, regex: bool) -> Result<Vec<DocsMatch>, OpError> {
    use shelbi_docs::search::{Query, QueryMode};
    let query = Query {
        pattern: pattern.to_string(),
        mode: if regex { QueryMode::Regex } else { QueryMode::Substring },
        folder: folder.map(PathBuf::from),
        ..Query::default()
    };
    let found = shelbi_docs::search::search(root, &query).map_err(|e| OpError::Invalid(e.to_string()))?;
    Ok(found
        .into_iter()
        .map(|m| DocsMatch {
            path: m.relative_path.to_string_lossy().replace('\\', "/"),
            line: m.line_index + 1,
            text: m.line_text,
            start: m.byte_range.0,
            end: m.byte_range.1,
        })
        .collect())
}

/// Announces one project's docs change on `events.log` and the change bus.
struct HubSink {
    project: String,
}

impl EventSink for HubSink {
    fn changed(&self, paths: &[String], moves: &[Move], source: ChangeSource) {
        let line = changed_line(&self.project, paths, source.as_str());
        if let Err(e) = shelbi_state::append_external_event(&line) {
            tracing::warn!(project = %self.project, error = %e, "docs: couldn't log a change");
        }
        shelbi_state::publish_change(shelbi_state::ChangeNotification::Docs {
            project: self.project.clone(),
            paths: paths.to_vec(),
            source: source.as_str().to_string(),
            moves: moves
                .iter()
                .map(|m| shelbi_state::DocsMove { from: m.from.clone(), to: m.to.clone() })
                .collect(),
        });
    }

    fn status(&self, status: &SyncStatus) {
        let status = status.to_string();
        let line = format!("docs_status project={} status={}", self.project, quoted(&status));
        if let Err(e) = shelbi_state::append_external_event(&line) {
            tracing::warn!(project = %self.project, error = %e, "docs: couldn't log a status");
        }
        shelbi_state::publish_change(shelbi_state::ChangeNotification::DocsStatus {
            project: self.project.clone(),
            status,
        });
    }
}

/// The `docs_changed` event line: the paths comma-separated, summarized
/// past [`MAX_PATHS_BYTES`] so the line stays one atomic append.
pub fn changed_line(project: &str, paths: &[String], source: &str) -> String {
    let mut shown = String::new();
    let mut count = 0;
    for path in paths {
        let next = if shown.is_empty() { path.len() } else { shown.len() + 1 + path.len() };
        if next > MAX_PATHS_BYTES {
            break;
        }
        if !shown.is_empty() {
            shown.push(',');
        }
        shown.push_str(path);
        count += 1;
    }
    if count < paths.len() {
        shown.push_str(&format!(",+{}", paths.len() - count));
    }
    format!("docs_changed project={project} paths={} source={source}", quoted(&shown))
}

/// An event value, quoted when it holds whitespace (`split_event_words`
/// keeps a quoted value whole). Quotes and line breaks inside it are
/// replaced so the record stays one well-formed line.
fn quoted(value: &str) -> String {
    let clean: String = value
        .chars()
        .map(|c| match c {
            '"' => '\'',
            '\n' | '\r' => ' ',
            c => c,
        })
        .collect();
    if clean.chars().any(char::is_whitespace) || clean.is_empty() {
        format!("\"{clean}\"")
    } else {
        clean
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::process::Command;

    thread_local! {
        pub(crate) static GIT_ENV: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
    }

    fn git(env: &[(String, String)], dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn events() -> String {
        std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default()
    }

    /// A docs worktree and conflicts file set up before the rename (at
    /// `wiki/`, `wiki-conflicts.json`) move to `docs/` and
    /// `docs-conflicts.json` with their uncommitted work, once.
    #[test]
    fn a_worktree_from_before_the_rename_moves_to_docs_with_its_work() {
        let fixture = tempfile::tempdir().unwrap();
        let root = shelbi_core::platform::canonicalize(fixture.path()).unwrap();
        let gitconfig = root.join("gitconfig");
        std::fs::write(&gitconfig, "[user]\n\tname = T\n\temail = t@example.invalid\n[init]\n\tdefaultBranch = main\n[commit]\n\tgpgsign = false\n").unwrap();
        let env = vec![
            ("GIT_CONFIG_GLOBAL".to_string(), gitconfig.to_string_lossy().into_owned()),
            ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
        ];
        GIT_ENV.with(|e| *e.borrow_mut() = env.clone());
        let hub = root.join("hub");
        std::fs::create_dir_all(&hub).unwrap();
        git(&env, &hub, &["init", "-q"]);
        git(&env, &hub, &["commit", "-q", "--allow-empty", "-m", "init"]);
        let state = root.join("projects/demo");
        std::fs::create_dir_all(&state).unwrap();
        let legacy = state.join("wiki");
        git(&env, &hub, &["worktree", "add", "-q", "-b", "docs/planning", legacy.to_str().unwrap()]);
        std::fs::write(legacy.join("Plan.md"), "# Plan\n\nNot committed yet.\n").unwrap();
        std::fs::write(state.join("wiki-conflicts.json"), "[]").unwrap();

        let dir = moved_from_legacy(&state, LEGACY_WORKTREE, "docs");
        assert_eq!(dir, state.join("docs"));
        assert!(!legacy.exists());
        assert_eq!(std::fs::read_to_string(dir.join("Plan.md")).unwrap(), "# Plan\n\nNot committed yet.\n");
        // git prints Windows paths with `/`.
        assert!(
            git(&env, &hub, &["worktree", "list"]).contains(&dir.to_str().unwrap().replace('\\', "/")),
            "git knows where it went"
        );
        assert_eq!(git(&env, &dir, &["branch", "--show-current"]).trim(), "docs/planning");
        let file = moved_from_legacy(&state, LEGACY_CONFLICTS_FILE, "docs-conflicts.json");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "[]");
        assert!(!state.join("wiki-conflicts.json").exists());

        // Once moved (or for a project that never had one), it's `docs/`.
        assert_eq!(moved_from_legacy(&state, LEGACY_WORKTREE, "docs"), dir);
        let fresh = root.join("projects/fresh");
        assert_eq!(moved_from_legacy(&fresh, LEGACY_WORKTREE, "docs"), fresh.join("docs"));
    }

    /// The hub path end to end: a project with no docs, `Init`, writes and
    /// reads through [`answer`], the `docs_changed` / `docs_status` lines on
    /// events.log, and a sync that lands on the (local bare) origin.
    #[test]
    fn a_project_docs_is_set_up_written_and_synced_through_the_hub() {
        let _home = crate::test_lock::isolated_home();
        let home = PathBuf::from(std::env::var_os("SHELBI_HOME").unwrap());
        let fixture = tempfile::tempdir().unwrap();
        let root = shelbi_core::platform::canonicalize(fixture.path()).unwrap();
        let gitconfig = root.join("gitconfig");
        std::fs::write(
            &gitconfig,
            "[user]\n\tname = Test\n\temail = test@example.invalid\n[init]\n\tdefaultBranch = main\n[commit]\n\tgpgsign = false\n",
        )
        .unwrap();
        let env = vec![
            ("GIT_CONFIG_GLOBAL".to_string(), gitconfig.to_string_lossy().into_owned()),
            ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
        ];
        GIT_ENV.with(|e| *e.borrow_mut() = env.clone());
        git(&env, &root, &["init", "-q", "--bare", "origin.git"]);
        git(&env, &root, &["clone", "-q", "origin.git", "hub"]);
        let hub = root.join("hub");
        std::fs::write(hub.join("main.txt"), "code\n").unwrap();
        git(&env, &hub, &["add", "-A"]);
        git(&env, &hub, &["commit", "-q", "-m", "init"]);
        git(&env, &hub, &["push", "-q", "origin", "main"]);
        std::fs::create_dir_all(home.join("projects")).unwrap();
        std::fs::write(
            home.join("projects/demo.yaml"),
            format!(
                "name: Demo\nrepo: {hub}\ndefault_branch: main\n\
                 orchestrator:\n  runner: claude\n\
                 agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
                 machines:\n  - name: local\n    kind: local\n    work_dir: {hub}\n\
                 workspaces:\n  - {{ name: dev, machine: local, runner: claude }}\n",
                hub = hub.display()
            ),
        )
        .unwrap();

        // No `docs:` block and no worktree: no docs until asked.
        match answer("demo", DocsRequest::Status) {
            DocsReply::Status(s) => assert!(!s.set_up),
            other => panic!("{other:?}"),
        }
        match answer("demo", DocsRequest::Read { path: "README.md".into(), section: None }) {
            DocsReply::Failed(f) => assert_eq!(f.kind, FailureKind::NotSetUp),
            other => panic!("{other:?}"),
        }
        assert!(!home.join("projects/demo/docs").exists());

        match answer("demo", DocsRequest::Init) {
            DocsReply::Status(s) => {
                assert!(s.set_up);
                assert_eq!((s.source.as_str(), s.branch.as_str()), ("branch", "docs/planning"));
            }
            other => panic!("{other:?}"),
        }
        assert!(home.join("projects/demo/docs/.contextstore/settings.yml").is_file());

        let doc = "# Plan\n\n## Goals\n\nShip it.\n";
        assert_eq!(
            answer("demo", DocsRequest::Write { path: "Plans/plan.md".into(), content: doc.into(), section: None, by: Author::Agent, save: SaveKind::Replace }),
            DocsReply::Done
        );
        assert!(
            events().contains("docs_changed project=demo paths=Plans/plan.md source=agent"),
            "{}",
            events()
        );
        assert_eq!(
            answer("demo", DocsRequest::Append { path: "Plans/plan.md".into(), content: "Soon.".into(), section: Some("## Goals".into()), by: Author::Person }),
            DocsReply::Done
        );
        match answer("demo", DocsRequest::Read { path: "Plans/plan.md".into(), section: Some("## Goals".into()) }) {
            DocsReply::Doc { content, .. } => assert!(content.contains("Ship it.") && content.contains("Soon."), "{content}"),
            other => panic!("{other:?}"),
        }
        // An image in it, for a window on another machine: read from beside
        // the document as it's saved, and nothing outside the docs.
        {
            use shelbi_app::far::{Reply, Request};
            use shelbi_app::far_files::{FileRef, FileRefusal, FileReply, FileRequest};
            let docs = home.join("projects/demo/docs");
            std::fs::write(docs.join("Plans/shot.png"), b"picture").unwrap();
            std::fs::write(home.join("secret.png"), b"secret").unwrap();
            let up = "../../../../secret.png";
            assert!(docs.join("Plans").join(up).is_file());
            let text = format!("![Shot](shot.png)\n\n![Out]({up})");
            let append = DocsRequest::Append { path: "Plans/plan.md".into(), content: text, section: None, by: Author::Person };
            assert_eq!(answer("demo", append), DocsReply::Done);
            let ask = |doc: &str, url: &str| {
                let file = FileRef::DocsImage { doc: doc.into(), url: url.into() };
                match crate::far::answer("demo", Request::File(FileRequest { file, have: None, at: 0 })) {
                    Reply::File(reply) => reply,
                    other => panic!("{other:?}"),
                }
            };
            match ask("Plans/plan.md", "shot.png") {
                FileReply::Piece { bytes, .. } => assert_eq!(bytes.0, b"picture"),
                other => panic!("{other:?}"),
            }
            assert_eq!(ask("Plans/plan.md", up), FileReply::Refused(FileRefusal::Outside));
            assert_eq!(ask("Plans/plan.md", "other.png"), FileReply::Refused(FileRefusal::NotReferred));
            assert!(matches!(ask("../demo.yaml", "shot.png"), FileReply::Refused(FileRefusal::Failed(_))));
            std::fs::remove_file(docs.join("Plans/shot.png")).unwrap();
        }
        match answer("demo", DocsRequest::Tree { path: None }) {
            DocsReply::Tree(nodes) => {
                let plans = nodes.iter().find(|n| n.path == "Plans").expect("the Plans folder");
                assert_eq!(plans.kind, NodeKind::Folder);
                assert_eq!(plans.children[0].title, "Plan");
                assert_eq!(plans.children[0].path, "Plans/plan.md");
                assert!(nodes.iter().any(|n| n.path == "README.md" && n.title == "Demo"));
            }
            other => panic!("{other:?}"),
        }
        match answer("demo", DocsRequest::Search { query: "ship".into(), folder: None, regex: false }) {
            DocsReply::Matches(m) => assert_eq!((m[0].path.as_str(), m[0].line), ("Plans/plan.md", 5)),
            other => panic!("{other:?}"),
        }
        match answer("demo", DocsRequest::Read { path: "nope.md".into(), section: None }) {
            DocsReply::Failed(f) => assert_eq!(f.kind.exit_code(), 2),
            other => panic!("{other:?}"),
        }

        match answer("demo", DocsRequest::Sync(SyncOp::Now)) {
            DocsReply::Status(s) => assert_eq!(s.state, SyncState::Synced, "{s:?}"),
            other => panic!("{other:?}"),
        }
        let pushed = git(&env, &root.join("origin.git"), &["show", "docs/planning:Plans/plan.md"]);
        assert!(pushed.contains("Soon."), "{pushed}");
        assert!(events().contains("docs_status project=demo status=synced"), "{}", events());

        // Another machine adds a document in a new folder, renames one and
        // deletes another, and pushes. The next sync tells a subscribed
        // client every path the pull touched (what re-reads its tree).
        git(&env, &root, &["clone", "-q", "-b", "docs/planning", "origin.git", "other"]);
        let other = root.join("other");
        std::fs::create_dir_all(other.join("Research")).unwrap();
        std::fs::write(other.join("Research/notes.md"), "# Notes\n").unwrap();
        git(&env, &other, &["mv", "Plans/plan.md", "Plans/renamed.md"]);
        git(&env, &other, &["rm", "-q", "README.md"]);
        git(&env, &other, &["add", "-A"]);
        git(&env, &other, &["commit", "-q", "-m", "elsewhere"]);
        git(&env, &other, &["push", "-q", "origin", "docs/planning"]);
        let sub = shelbi_state::subscribe_changes();
        match answer("demo", DocsRequest::Sync(SyncOp::Now)) {
            DocsReply::Status(s) => assert_eq!(s.state, SyncState::Synced, "{s:?}"),
            other => panic!("{other:?}"),
        }
        let mut pulled: Vec<String> = Vec::new();
        while let Some(change) = sub.recv_timeout(Duration::from_millis(200)) {
            if let shelbi_state::ChangeNotification::Docs { project, paths, source, .. } = change {
                if project == "demo" && source == "pull" {
                    pulled.extend(paths);
                }
            }
        }
        pulled.sort();
        assert_eq!(pulled, vec!["Plans/plan.md", "Plans/renamed.md", "README.md", "Research/notes.md"], "{}", events());
        match answer("demo", DocsRequest::Tree { path: None }) {
            DocsReply::Tree(nodes) => {
                assert!(nodes.iter().any(|n| n.path == "Research"), "{nodes:?}");
                assert!(!nodes.iter().any(|n| n.path == "README.md"), "{nodes:?}");
            }
            other => panic!("{other:?}"),
        }

        stop_all();
        GIT_ENV.with(|e| e.borrow_mut().clear());
    }

    /// A home with one project, `demo`, whose origin is reached through an
    /// `ssh` stand-in that waits for the file `go` before it answers.
    #[cfg(unix)]
    struct SlowOrigin {
        root: PathBuf,
        env: Vec<(String, String)>,
        _fixture: tempfile::TempDir,
    }

    #[cfg(unix)]
    impl SlowOrigin {
        fn new() -> Self {
            let home = PathBuf::from(std::env::var_os("SHELBI_HOME").unwrap());
            let fixture = tempfile::tempdir().unwrap();
            let root = shelbi_core::platform::canonicalize(fixture.path()).unwrap();
            let gitconfig = root.join("gitconfig");
            std::fs::write(
                &gitconfig,
                "[user]\n\tname = Test\n\temail = test@example.invalid\n[init]\n\tdefaultBranch = main\n[commit]\n\tgpgsign = false\n",
            )
            .unwrap();
            let ssh = root.join("ssh.sh");
            std::fs::write(
                &ssh,
                format!(
                    "for far; do :; done\nn=0\nwhile [ ! -e '{go}' ] && [ $n -lt 600 ]; do sleep 0.05; n=$((n+1)); done\nexec sh -c \"$far\"\n",
                    go = root.join("go").display()
                ),
            )
            .unwrap();
            let env = vec![
                ("GIT_CONFIG_GLOBAL".to_string(), gitconfig.to_string_lossy().into_owned()),
                ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
                ("GIT_SSH_COMMAND".to_string(), format!("sh '{}'", ssh.display())),
                ("GIT_SSH_VARIANT".to_string(), "ssh".to_string()),
            ];
            let hub = root.join("hub");
            git(&env, &root, &["init", "-q", "--bare", "origin.git"]);
            git(&env, &root, &["init", "-q", "hub"]);
            git(&env, &hub, &["commit", "-q", "--allow-empty", "-m", "init"]);
            let url = format!("ssh://stand-in{}", root.join("origin.git").display());
            git(&env, &hub, &["remote", "add", "origin", &url]);
            std::fs::create_dir_all(home.join("projects")).unwrap();
            std::fs::write(
                home.join("projects/demo.yaml"),
                format!(
                    "name: Demo\nrepo: {hub}\ndefault_branch: main\n\
                     orchestrator:\n  runner: claude\n\
                     agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
                     machines:\n  - name: local\n    kind: local\n    work_dir: {hub}\n\
                     workspaces:\n  - {{ name: dev, machine: local, runner: claude }}\n\
                     docs:\n  source: branch\n  sync: manual\n",
                    hub = hub.display()
                ),
            )
            .unwrap();
            Self {
                root,
                env,
                _fixture: fixture,
            }
        }

        /// Let the origin answer.
        fn go(&self) {
            std::fs::write(self.root.join("go"), "").unwrap();
        }
    }

    #[cfg(unix)]
    fn status() -> DocsStatus {
        match answer("demo", DocsRequest::Status) {
            DocsReply::Status(s) => s,
            other => panic!("{other:?}"),
        }
    }

    #[cfg(unix)]
    fn status_until(what: &str, ok: impl Fn(&DocsStatus) -> bool) -> DocsStatus {
        let start = Instant::now();
        loop {
            let s = status();
            if ok(&s) {
                return s;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "timed out waiting for {what}: {s:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    fn step_lines(status: &DocsStatus) -> Vec<(String, StageState)> {
        status.setup.iter().flat_map(|p| &p.steps).map(|l| (l.text.clone(), l.state)).collect()
    }

    /// While a setup waits on a slow remote, every other request hears that
    /// it's in progress instead of waiting on it, and the clients are told
    /// when it starts and ends.
    #[cfg(unix)]
    #[test]
    fn requests_during_a_slow_setup_hear_that_it_is_in_progress() {
        let _home = crate::test_lock::isolated_home();
        let fx = SlowOrigin::new();
        let sub = shelbi_state::subscribe_changes();
        let env = fx.env.clone();
        let setup = std::thread::spawn(move || {
            GIT_ENV.with(|e| *e.borrow_mut() = env);
            answer("demo", DocsRequest::Init)
        });
        let begun = Instant::now();
        while lock(&cell("demo").slot).starting.is_none() {
            assert!(begun.elapsed() < Duration::from_secs(10), "the setup never began");
            std::thread::sleep(Duration::from_millis(5));
        }

        let asked = Instant::now();
        let first = status();
        assert!(asked.elapsed() < STARTING_WAIT, "a status waited {:?}", asked.elapsed());
        assert!(first.setting_up && !first.set_up, "{first:?}");
        let running = status_until("the first step", |s| s.setup.is_some());
        assert_eq!(
            step_lines(&running),
            [
                ("Checking stand-in for docs/planning…", StageState::Running),
                ("Create the docs branch", StageState::Waiting),
                ("Add starter files", StageState::Waiting),
            ]
            .map(|(t, s)| (t.to_string(), s))
        );
        assert_eq!(running.setup.as_ref().unwrap().steps[0].limit_secs, 120, "when it stops by itself");
        status_until("the step's time to count", |s| s.setup.as_ref().is_some_and(|p| p.running_ms > 0));
        let asked = Instant::now();
        match answer("demo", DocsRequest::Tree { path: None }) {
            DocsReply::Failed(f) => {
                assert_eq!(f.kind, FailureKind::NotSetUp);
                assert!(f.message.contains("still being set up"), "{}", f.message);
            }
            other => panic!("{other:?}"),
        }
        match answer("demo", DocsRequest::Init) {
            DocsReply::Status(s) => assert!(s.setting_up && s.setup.is_some(), "{s:?}"),
            other => panic!("{other:?}"),
        }
        assert!(asked.elapsed() < Duration::from_secs(15), "{:?}", asked.elapsed());
        assert!(!setup.is_finished(), "the setup was running all along");

        fx.go();
        match setup.join().unwrap() {
            DocsReply::Status(s) => assert!(s.set_up && !s.setting_up, "{s:?}"),
            other => panic!("{other:?}"),
        }
        assert!(status().set_up);
        let mut said = Vec::new();
        while let Some(change) = sub.recv_timeout(Duration::from_millis(200)) {
            if let shelbi_state::ChangeNotification::DocsStatus { project, status } = change {
                if project == "demo" {
                    said.push(status);
                }
            }
        }
        assert_eq!(said.first().map(String::as_str), Some("setting-up"), "{said:?}");
        assert!(said.iter().any(|s| s != "setting-up"), "the end is announced too: {said:?}");
        stop_all();
    }

    /// `source: state` docs need no repository, nor a machine with one: the
    /// hub keeps them in the project's state folder and answers everything but
    /// history and sync.
    #[test]
    fn state_docs_work_without_a_repo_and_refuse_history_and_sync() {
        let _home = crate::test_lock::isolated_home();
        let home = PathBuf::from(std::env::var_os("SHELBI_HOME").unwrap());
        std::fs::create_dir_all(home.join("projects")).unwrap();
        std::fs::write(
            home.join("projects/demo.yaml"),
            "name: Demo\nrepo: /nowhere/at/all\ndefault_branch: main\n\
             orchestrator:\n  runner: claude\n\
             agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
             machines:\n  - name: far\n    kind: ssh\n    host: far.invalid\n    work_dir: /nowhere\n\
             docs:\n  source: state\n",
        )
        .unwrap();
        let ok = |req: DocsRequest| match answer("demo", req) {
            DocsReply::Status(s) => s,
            other => panic!("{other:?}"),
        };
        let s = ok(DocsRequest::Init);
        assert!(s.set_up && !s.in_git(), "{s:?}");
        assert_eq!((s.source.as_str(), s.branch.as_str(), s.state), ("state", "", SyncState::Synced));
        let root = state_docs_dir("demo").unwrap();
        assert_eq!(std::path::Path::new(&s.root), root);
        assert!(root.ends_with("demo/docs-state") && root.join("README.md").is_file());
        assert!(!docs_dir("demo").unwrap().exists(), "no worktree is made");

        let new = DocsRequest::New {
            path: "Plans/".into(),
            title: Some("Auth".into()),
            content: None,
            by: shelbi_app::docs::Author::Agent,
        };
        match answer("demo", new) {
            DocsReply::Saved { path, .. } => assert_eq!(path, "Plans/auth.md"),
            other => panic!("{other:?}"),
        }
        assert!(root.join("Plans/auth.md").is_file());

        for (req, why) in [
            (DocsRequest::Log { path: None, limit: 5 }, "no history"),
            (DocsRequest::Diff { path: None }, "no history"),
            (DocsRequest::Sync(SyncOp::Now), "nothing to sync"),
            (DocsRequest::Sync(SyncOp::Pause), "nothing to sync"),
            (DocsRequest::Sync(SyncOp::Resume), "nothing to sync"),
        ] {
            match answer("demo", req.clone()) {
                DocsReply::Failed(f) => {
                    assert_eq!(f.kind, FailureKind::Invalid, "{req:?}");
                    assert!(f.message.contains(why), "{req:?}: {}", f.message);
                }
                other => panic!("{req:?}: {other:?}"),
            }
        }
        // A client showing the docs still gets the status.
        assert!(ok(DocsRequest::Sync(SyncOp::Active)).set_up);
        assert!(ok(DocsRequest::Status).set_up);
        stop_all();
    }

    /// A status asked before anything runs begins the setup without waiting
    /// for it. A failed one is answered with its reason, not tried again at
    /// once (its end makes every client ask), while Set up docs does try.
    #[cfg(unix)]
    #[test]
    fn a_failed_setup_is_reported_by_status_and_retried_by_init() {
        let _home = crate::test_lock::isolated_home();
        let fx = SlowOrigin::new();
        GIT_ENV.with(|e| *e.borrow_mut() = fx.env.clone());
        let origin = fx.root.join("origin.git");
        std::fs::rename(&origin, fx.root.join("away.git")).unwrap();

        assert!(status().setting_up);
        fx.go();
        let failed = status_until("the setup to fail", |s| !s.setting_up);
        assert!(!failed.set_up);
        assert!(failed.setup_error.as_deref().is_some_and(|e| e.contains("git fetch failed")), "{failed:?}");
        assert_eq!(status(), failed, "asking again doesn't try again");
        // The step it failed at, with git's reason; none of the later ones.
        let setup = failed.setup.as_ref().expect("the steps");
        assert_eq!(step_lines(&failed), [("Couldn’t reach stand-in for docs/planning".to_string(), StageState::Failed)]);
        let why = setup.steps[0].detail.as_deref().unwrap();
        assert!(why.contains("git fetch failed"), "{why}");
        // The client that asked for the setup is told the same.
        match answer("demo", DocsRequest::Init) {
            DocsReply::Failed(f) => assert_eq!(f.setup.expect("the steps").steps[0].text, setup.steps[0].text),
            other => panic!("{other:?}"),
        }

        std::fs::rename(fx.root.join("away.git"), &origin).unwrap();
        match answer("demo", DocsRequest::Init) {
            DocsReply::Status(s) => assert!(s.set_up, "{s:?}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(status().setup_error, None);
        stop_all();
        GIT_ENV.with(|e| e.borrow_mut().clear());
    }

    struct NoSink;

    impl EventSink for NoSink {
        fn changed(&self, _: &[String], _: &[Move], _: ChangeSource) {}
        fn status(&self, _: &SyncStatus) {}
    }

    /// The docs of a throwaway project, syncing only when told, and the
    /// folder and git environment they live in.
    fn throwaway_docs() -> (DocsService, PathBuf, Vec<(String, String)>, tempfile::TempDir) {
        let fixture = tempfile::tempdir().unwrap();
        let root = shelbi_core::platform::canonicalize(fixture.path()).unwrap();
        let gitconfig = root.join("gitconfig");
        std::fs::write(
            &gitconfig,
            "[user]\n\tname = Test\n\temail = test@example.invalid\n[init]\n\tdefaultBranch = main\n\
             [commit]\n\tgpgsign = false\n[core]\n\thooksPath = /dev/null\n",
        )
        .unwrap();
        let env = vec![
            ("GIT_CONFIG_GLOBAL".to_string(), gitconfig.to_string_lossy().into_owned()),
            ("GIT_CONFIG_NOSYSTEM".to_string(), "1".to_string()),
        ];
        git(&env, &root, &["init", "-q", "--bare", "origin.git"]);
        git(&env, &root, &["clone", "-q", "origin.git", "hub"]);
        let hub = root.join("hub");
        std::fs::write(hub.join("main.txt"), "code\n").unwrap();
        git(&env, &hub, &["add", "-A"]);
        git(&env, &hub, &["commit", "-q", "-m", "init"]);
        git(&env, &hub, &["push", "-q", "origin", "main"]);
        let spec = ServiceSpec {
            layout: Layout::branch(&hub, root.join("docs"), "docs/planning"),
            name: "Demo".into(),
            auto: false,
            conflicts_file: root.join("conflicts.json"),
            timing: Timing::default(),
            git_env: env.clone(),
            pull_requests: None,
        };
        let (svc, _) = DocsService::start(spec, Arc::new(NoSink)).unwrap();
        (svc, root, env, fixture)
    }

    /// An image is checked by the hub too, shown where it was asked for, and
    /// found by the clients where the link says; its folder isn't listed as one
    /// of documents.
    #[test]
    fn an_image_is_attached_and_shows() {
        use shelbi_app::changelog::ImageSource;
        use shelbi_app::diff::image::ImageBytes;
        use shelbi_app::docs_document::ImageBase;
        const PNG: &[u8] = b"\x89PNG\r\n\x1a\nrest";
        let _home = crate::test_lock::isolated_home();
        let (svc, _, _, _fixture) = throwaway_docs();
        let by = Author::Agent;
        let ask = |req| answer_with(&svc, DocsSource::Branch, req);
        let content = "# Auth\n\n## Design\n\nText.\n\n## Notes\n";
        let write = DocsRequest::Write { path: "Plans/auth.md".into(), content: content.into(), section: None, by, save: SaveKind::Replace };
        assert_eq!(ask(write), DocsReply::Done);
        let attach = |path: &str, bytes: &[u8], section: Option<&str>| {
            ask(DocsRequest::Attach {
                path: path.into(),
                name: "../the flow".into(),
                image: ImageBytes(bytes.to_vec()),
                alt: "Flow [1]".into(),
                section: section.map(Into::into),
                by,
            })
        };
        for (path, bytes, section, kind) in [
            ("Plans/auth.md", &b"not a picture"[..], None, FailureKind::Invalid),
            ("Plans/auth.md", PNG, Some("## Gone"), FailureKind::NotFound),
            ("Plans/gone.md", PNG, None, FailureKind::NotFound),
            ("Plans", PNG, None, FailureKind::Invalid),
        ] {
            match attach(path, bytes, section) {
                DocsReply::Failed(f) => assert_eq!(f.kind, kind, "{path} {section:?}: {}", f.message),
                other => panic!("{path} {section:?}: {other:?}"),
            }
        }
        assert!(!svc.root().join("Plans/images").exists());
        assert_eq!(svc.read("Plans/auth.md").unwrap(), content);

        let DocsReply::Attached { path, image, markdown } = attach("Plans/auth.md", PNG, Some("## Design")) else {
            panic!("not attached");
        };
        assert_eq!(path, "Plans/auth.md");
        let link = image.strip_prefix("Plans/").unwrap();
        assert_eq!(markdown, format!("![Flow \\[1\\]]({link})"));
        assert_eq!(svc.read(&path).unwrap(), format!("# Auth\n\n## Design\n\nText.\n\n{markdown}\n\n## Notes\n"));
        let base = ImageBase { root: Some(svc.root().to_path_buf()), doc: path, far: None };
        assert_eq!(base.source(link), ImageSource::File(svc.root().join(&image)));

        let folders = |nodes: &[DocsNode]| nodes.iter().map(|n| n.path.clone()).collect::<Vec<_>>();
        assert_eq!(folders(&tree(svc.root(), "Plans").unwrap()), ["Plans/auth.md"]);
        assert_eq!(list(svc.root(), "Plans").unwrap().len(), 1);
        // One with a document in it is a folder like any other.
        std::fs::write(svc.root().join("Plans/images/credits.md"), "# Credits\n").unwrap();
        assert_eq!(folders(&tree(svc.root(), "Plans").unwrap()), ["Plans/images", "Plans/auth.md"]);
    }

    /// A title names its document's file whichever request sets it, and the
    /// answer says where the document is.
    #[test]
    fn a_title_names_the_file_whatever_request_sets_it() {
        let _home = crate::test_lock::isolated_home();
        let (svc, _, _, _fixture) = throwaway_docs();
        let by = Author::Agent;
        let ask = |req| answer_with(&svc, DocsSource::Branch, req);
        let new = |path: &str, title: Option<&str>, content: Option<&str>| {
            ask(DocsRequest::New {
                path: path.into(),
                content: content.map(Into::into),
                title: title.map(Into::into),
                by,
            })
        };
        let at = |reply: DocsReply| match reply {
            DocsReply::Saved { path, why } => (path, why.unwrap_or_default()),
            other => panic!("{other:?}"),
        };
        let read = |path: &str| match ask(DocsRequest::Read { path: path.into(), section: None }) {
            DocsReply::Doc { content, .. } => content,
            other => panic!("{other:?}"),
        };

        assert_eq!(at(new("Plans/", Some("API design"), None)), ("Plans/api-design.md".into(), String::new()));
        assert_eq!(at(new("", Some("At the root"), None)).0, "at-the-root.md");
        let (path, why) = at(new("Plans/", Some("API design"), Some("Another.")));
        assert_eq!((path.as_str(), why.as_str()), ("Plans/api-design-1.md", "`Plans/api-design.md` is taken"));
        let (path, why) = at(new("Plans/foo.md", Some("Auth"), Some("# Something else\n\nBody.")));
        assert_eq!(path, "Plans/auth.md");
        assert!(why.contains("named after its title"), "{why}");
        assert_eq!(read(&path), "# Auth\n\nBody.\n", "the title asked for is the document's");
        assert_eq!(at(new("Plans/bar.md", None, Some("# Sessions\n"))).0, "Plans/sessions.md");
        // A file name alone is kept, however its title reads.
        assert_eq!(new("Plans/v1.2 notes.md", None, None), DocsReply::Done);
        assert_eq!(new("Plans/Archive", None, None), DocsReply::Done, "a folder");

        let path = "Plans/auth.md".to_string();
        let retitle = DocsRequest::Overwrite { path, content: "Body.".into(), title: Some("Tokens".into()), by };
        assert_eq!(at(ask(retitle)).0, "Plans/tokens.md");
        let write = |path: &str, content: &str, save| {
            ask(DocsRequest::Write { path: path.into(), content: content.into(), section: None, by, save })
        };
        assert_eq!(write("Plans/tokens.md", "# Tokens\n\nMore.\n", SaveKind::Replace), DocsReply::Done);
        assert_eq!(at(write("Plans/tokens.md", "# Keys\n", SaveKind::Replace)).0, "Plans/keys.md");

        // Every request for the old path says where it is now, but an editor
        // that had it open just saves there.
        for req in [
            DocsRequest::Read { path: "Plans/auth.md".into(), section: None },
            DocsRequest::Log { path: Some("Plans/auth.md".into()), limit: 5 },
            DocsRequest::Open { path: Some("Plans/auth.md".into()) },
            DocsRequest::Append { path: "Plans/auth.md".into(), content: "x".into(), section: None, by },
            DocsRequest::Write {
                path: "Plans/auth.md".into(),
                content: "# Auth\n".into(),
                section: None,
                by,
                save: SaveKind::Replace,
            },
            DocsRequest::Move { from: "Plans/auth.md".into(), to: "a.md".into(), by },
            DocsRequest::Remove { path: "Plans/auth.md".into(), section: None, by },
        ] {
            match ask(req.clone()) {
                DocsReply::Failed(f) => {
                    assert_eq!((f.kind, f.moved_to.as_deref()), (FailureKind::NotFound, Some("Plans/keys.md")), "{req:?}");
                    assert_eq!(f.message, "not found: Plans/auth.md (it's at Plans/keys.md now)");
                }
                other => panic!("{req:?}: {other:?}"),
            }
        }
        assert_eq!(at(write("Plans/auth.md", "# Keys\n\nEdited.\n", SaveKind::Edited)).0, "Plans/keys.md");
        assert_eq!(read("Plans/keys.md"), "# Keys\n\nEdited.\n");
        match ask(DocsRequest::Read { path: "Plans/never.md".into(), section: None }) {
            DocsReply::Failed(f) => assert_eq!((f.message.as_str(), f.moved_to), ("not found: Plans/never.md", None)),
            other => panic!("{other:?}"),
        }
    }

    /// A conflict settled per hunk through [`answer_with`]: the client's
    /// choices, made on the [`DocsRequest::Conflict`] it read, applied to the
    /// hub's own diff of the sides; stale choices are refused.
    #[test]
    fn a_held_document_resolves_per_hunk_through_the_hub() {
        use shelbi_app::docs::Resolution;
        use shelbi_app::docs_conflict::{diff_of, revision, Side};

        let _home = crate::test_lock::isolated_home();
        let (svc, root, env, _fixture) = throwaway_docs();
        let ask = |req| answer_with(&svc, DocsSource::Branch, req);
        let write = |content: &str| DocsRequest::Write {
            path: "Plan.md".into(),
            content: content.into(),
            section: None,
            by: Author::Person,
            save: SaveKind::Replace,
        };
        let sync = || match ask(DocsRequest::Sync(SyncOp::Now)) {
            DocsReply::Status(s) => s,
            other => panic!("{other:?}"),
        };

        let base = "# Plan\n\n## Alpha\n\nAlpha.\n\n## Beta\n\nBeta.\n";
        assert_eq!(ask(write(base)), DocsReply::Done);
        assert_eq!(sync().state, SyncState::Synced);
        // Both sections change on both sides: the merge can't combine them.
        git(&env, &root, &["clone", "-q", "-b", "docs/planning", "origin.git", "other"]);
        let other = root.join("other");
        let theirs = base.replace("Alpha.", "Alpha theirs.").replace("Beta.", "Beta theirs.");
        std::fs::write(other.join("Plan.md"), &theirs).unwrap();
        git(&env, &other, &["commit", "-qam", "elsewhere"]);
        git(&env, &other, &["push", "-q", "origin", "docs/planning"]);
        let ours = base.replace("Alpha.", "Alpha ours.").replace("Beta.", "Beta ours.");
        assert_eq!(ask(write(&ours)), DocsReply::Done);
        let status = sync();
        assert_eq!((status.state.clone(), status.conflicts.clone()), (SyncState::Conflict, vec!["Plan.md".to_string()]));

        let conflict = match ask(DocsRequest::Conflict { path: "Plan.md".into() }) {
            DocsReply::Conflict(c) => c,
            other => panic!("{other:?}"),
        };
        assert_eq!(diff_of(&conflict).hunks.len(), 2);
        let pick = Resolution::Hunks {
            choices: vec![Side::Theirs, Side::Ours],
            revision: revision(&conflict),
        };

        // An edit since the read makes the choices stale: refused, still held.
        let edited = ours.replace("## Beta", "## Beta (edited)");
        assert_eq!(ask(write(&edited)), DocsReply::Done);
        match ask(DocsRequest::Resolve { path: "Plan.md".into(), resolution: pick, by: Author::Person }) {
            DocsReply::Failed(f) => assert_eq!(f.kind, FailureKind::Conflict, "{}", f.message),
            other => panic!("{other:?}"),
        }
        assert_eq!(ask(write(&ours)), DocsReply::Done);

        let conflict = match ask(DocsRequest::Conflict { path: "Plan.md".into() }) {
            DocsReply::Conflict(c) => c,
            other => panic!("{other:?}"),
        };
        let pick = Resolution::Hunks {
            choices: vec![Side::Theirs, Side::Ours],
            revision: revision(&conflict),
        };
        assert_eq!(
            ask(DocsRequest::Resolve { path: "Plan.md".into(), resolution: pick, by: Author::Person }),
            DocsReply::Done
        );
        let status = sync();
        assert_eq!(status.state, SyncState::Synced, "{status:?}");
        assert!(status.conflicts.is_empty());
        let merged = base.replace("Alpha.", "Alpha theirs.").replace("Beta.", "Beta ours.");
        assert_eq!(git(&env, &root.join("origin.git"), &["show", "docs/planning:Plan.md"]), merged);
        assert_eq!(
            git(&env, &root.join("origin.git"), &["log", "-1", "--format=%s", "docs/planning"]).trim(),
            "Resolve merge conflicts"
        );
        match ask(DocsRequest::Resolve { path: "Plan.md".into(), resolution: Resolution::Ours, by: Author::Person }) {
            DocsReply::Failed(f) => assert_eq!(f.kind, FailureKind::Conflict),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_changed_line_lists_its_paths_and_source() {
        let line = changed_line("demo", &["Plans/a.md".into(), "README.md".into()], "agent");
        assert_eq!(line, "docs_changed project=demo paths=Plans/a.md,README.md source=agent");
        let line = changed_line("demo", &["My Plan.md".into()], "local");
        let words = shelbi_state::split_event_words(&line);
        assert_eq!(words, vec!["docs_changed", "project=demo", "paths=\"My Plan.md\"", "source=local"]);
    }

    #[test]
    fn a_long_path_list_is_summarized() {
        let paths: Vec<String> = (0..500).map(|i| format!("Folder/document-{i}.md")).collect();
        let line = changed_line("demo", &paths, "pull");
        assert!(line.len() < 2300, "{}", line.len());
        assert!(line.contains(",+"), "{line}");
    }

    #[test]
    fn a_task_is_toggled_by_its_text_within_a_section() {
        let doc = "# T\n\n## A\n\n- [ ] Ship\n\n## B\n\n- [ ] Ship docs\n";
        assert_eq!(
            set_task(doc, "ship", Some("## B"), true).unwrap(),
            "# T\n\n## A\n\n- [ ] Ship\n\n## B\n\n- [x] Ship docs\n"
        );
        assert!(matches!(set_task(doc, "ship", None, true), Err(OpError::Invalid(_))), "two match");
        assert!(matches!(set_task(doc, "nope", None, true), Err(OpError::NotFound(_))));
        assert!(matches!(set_task(doc, "x", Some("## C"), true), Err(OpError::NotFound(_))));
    }

    #[test]
    fn list_answers_folders_documents_and_headings() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("Plans/Old")).unwrap();
        std::fs::write(root.join("Plans/Old/x.md"), "# X\n").unwrap();
        std::fs::write(root.join("Plans/b.md"), "# Bee\n\n## One\n\ntwo words\n").unwrap();
        std::fs::write(root.join("Plans/a.md"), "# Ay\n").unwrap();
        let entries = list(root, "Plans/").unwrap();
        let shape: Vec<(EntryKind, &str)> = entries.iter().map(|e| (e.kind, e.path.as_str())).collect();
        assert_eq!(
            shape,
            vec![(EntryKind::Folder, "Plans/Old"), (EntryKind::Document, "Plans/a.md"), (EntryKind::Document, "Plans/b.md")]
        );
        assert_eq!(entries[0].documents, 1);
        assert_eq!((entries[2].title.as_str(), entries[2].words), ("Bee", 6));
        let headings = list(root, "Plans/b.md").unwrap();
        assert_eq!(headings.iter().map(|h| h.name.as_str()).collect::<Vec<_>>(), ["# Bee", "## One"]);
        assert!(matches!(list(root, "Nope"), Err(OpError::NotFound(_))));
    }

    #[test]
    fn the_tree_carries_a_folders_emoji_icon() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("Research/.contextstore")).unwrap();
        std::fs::create_dir_all(root.join("Plans")).unwrap();
        std::fs::write(
            root.join("Research/.contextstore/settings.yml"),
            "version: 1\nproject:\n  name: Research\n  icon: \"🔬\"\n",
        )
        .unwrap();
        std::fs::write(root.join("Research/a.md"), "# A\n").unwrap();
        let nodes = tree(root, "").unwrap();
        let icon = |path: &str| nodes.iter().find(|n| n.path == path).and_then(|n| n.icon.clone());
        assert_eq!(icon("Research").as_deref(), Some("🔬"));
        assert_eq!(icon("Plans"), None);
        // An answer without icons (an older hub's) still reads.
        let old = r#"{"path":"Plans","name":"Plans","title":"Plans","kind":"Folder","children":[]}"#;
        let node: DocsNode = serde_json::from_str(old).unwrap();
        assert_eq!(node.icon, None);
    }

    #[test]
    fn a_new_document_is_titled_from_its_file_name() {
        assert_eq!(new_document("Plans/docs-sync.md", None, None), "# Docs Sync\n");
        assert_eq!(new_document("Plans/a.md", Some("Body."), Some("API")), "# API\n\nBody.\n");
    }
}
