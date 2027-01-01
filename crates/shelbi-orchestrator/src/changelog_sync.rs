//! The hub's changelog services, one per project whose changelog is stored
//! in git (`branch` or `folder` mode), and the requests clients send about
//! where it's stored ([`shelbi_app::changelog_storage`], riding a control
//! `AppRequest`).
//!
//! A git-mode changelog rides the docs' sync engine
//! ([`shelbi_docs::service::DocsService`]) with its own worktree
//! ([`shelbi_state::changelog::storage::worktree_dir`]), its own starter
//! README and, in folder mode, its own rolling branch and PR
//! ([`shelbi_core::changelog::CHANGELOG_EDIT_BRANCH`]). Entries are written
//! straight into the worktree by whoever adds them (`shelbi changelog add`,
//! the orchestrator through it); the service's watcher notices, commits a few
//! seconds later, and pushes. A write made while no service ran is committed
//! by the next start's first sync.
//!
//! The daemon owns the services: [`reconcile`] (on the docs manager's tick)
//! starts one for each open project with a git-mode changelog and stops the
//! ones nobody has used for a while after their project closed; [`answer`]
//! (from [`crate::far::answer`]) runs one request, starting the project's
//! service on demand.
//!
//! A status change worth a look (an error, a conflict, offline) is a
//! `changelog_status project=… status=…` line on `events.log`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use shelbi_app::changelog_storage::{StorageReply, StorageRequest, StorageStatus};
use shelbi_core::{ChangelogConfig, ChangelogSource, Project};
use shelbi_docs::service::{ChangeSource, DocsService, EventSink, ServiceSpec, SyncStatus, Timing};
use shelbi_docs::sync::renames::Move;
use shelbi_docs::sync::{Content, Layout};
use shelbi_state::changelog::storage::{self, Storage};

/// How long the changelog of a project that closed keeps running after its
/// last request.
const IDLE_STOP: Duration = Duration::from_secs(10 * 60);

/// How long a failed start waits before the next tick retries it.
const START_BACKOFF: Duration = Duration::from_secs(60);

/// How long a move waits for the old place's removal to sync.
const SYNC_WAIT: Duration = Duration::from_secs(120);

#[derive(Default)]
struct Slot {
    running: Option<Running>,
    failed_at: Option<Instant>,
}

struct Running {
    service: Arc<DocsService>,
    config: ChangelogConfig,
    last_used: Instant,
}

type Registry = Mutex<HashMap<String, Arc<Mutex<Slot>>>>;

fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn slot(project: &str) -> Arc<Mutex<Slot>> {
    lock(registry()).entry(project.to_string()).or_default().clone()
}

/// The service spec for `project`'s changelog as the git-mode `config`
/// describes it.
pub fn spec_for(project: &Project, config: &ChangelogConfig) -> Result<ServiceSpec, String> {
    config.validate().map_err(|e| e.to_string())?;
    let branch = config
        .worktree_branch()
        .ok_or_else(|| "a changelog in Shelbi's state folder has nothing to sync".to_string())?;
    if let Some(docs) = &project.docs {
        if docs.worktree_branch() == Some(branch) {
            return Err(format!(
                "the changelog can't use `{branch}`: the project's docs are on that branch; pick another"
            ));
        }
    }
    let repo = crate::docs::hub_checkout(project).map_err(|e| e.replace("its docs", "its changelog"))?;
    let worktree = storage::worktree_dir(&project.name, config)
        .map_err(|e| e.to_string())?
        .expect("a git source has a worktree");
    let layout = match config.folder() {
        Some(folder) => Layout::folder(repo, &worktree, branch, folder, project.base_branch()),
        None => Layout::branch(repo, &worktree, branch),
    }
    .with_content(Content::Changelog);
    let pull_requests: Option<Arc<dyn shelbi_docs::sync::pr::PullRequests>> = match config.source {
        ChangelogSource::Folder => Some(Arc::new(shelbi_docs::sync::pr::GhPullRequests::changelog(
            shelbi_core::gh_cli::command,
        ))),
        _ => None,
    };
    Ok(ServiceSpec {
        layout,
        name: project.display_label().to_string(),
        auto: true,
        conflicts_file: PathBuf::from(format!("{}.conflicts.json", worktree.display())),
        timing: Timing::default(),
        git_env: crate::docs::git_env(),
        pull_requests,
    })
}

/// `project`'s running service, started when its changelog is in git.
/// `Ok(None)` when it isn't (no changelog, or the state folder).
fn service(project: &str) -> Result<Option<Arc<DocsService>>, String> {
    let loaded = shelbi_state::load_project(project).map_err(|e| e.to_string())?;
    let config = loaded.changelog.clone().filter(ChangelogConfig::is_git);
    let slot = slot(project);
    let mut slot = lock(&slot);
    let Some(config) = config else {
        slot.running = None;
        return Ok(None);
    };
    if let Some(running) = slot.running.as_mut() {
        if running.config.same_place(&config) {
            running.last_used = Instant::now();
            return Ok(Some(running.service.clone()));
        }
    }
    slot.running = None;
    match start(&loaded, &config) {
        Ok(service) => {
            slot.failed_at = None;
            slot.running = Some(Running {
                service: service.clone(),
                config,
                last_used: Instant::now(),
            });
            Ok(Some(service))
        }
        Err(e) => {
            slot.failed_at = Some(Instant::now());
            Err(e)
        }
    }
}

fn start(project: &Project, config: &ChangelogConfig) -> Result<Arc<DocsService>, String> {
    let spec = spec_for(project, config)?;
    let sink = Arc::new(HubSink {
        project: project.name.clone(),
    });
    let (service, setup) =
        DocsService::start(spec, sink).map_err(|e| format!("couldn't set up the changelog: {e}"))?;
    tracing::info!(project = %project.name, ?setup, root = %service.root().display(), "changelog: service started");
    Ok(Arc::new(service))
}

/// Stop `project`'s service (it commits what's pending first).
fn stop(project: &str) {
    lock(&slot(project)).running = None;
}

/// One tick: start a service for each open project whose changelog is in
/// git, and stop those whose project closed and that sat unused a while.
pub fn reconcile(open: &[String]) {
    for project in open {
        let backing_off = lock(&slot(project))
            .failed_at
            .is_some_and(|at| at.elapsed() < START_BACKOFF);
        if backing_off {
            continue;
        }
        if let Err(e) = service(project) {
            tracing::warn!(project = %project, error = %e, "changelog: service didn't start");
        }
    }
    let slots: Vec<(String, Arc<Mutex<Slot>>)> =
        lock(registry()).iter().map(|(p, s)| (p.clone(), s.clone())).collect();
    for (project, slot) in slots {
        if open.contains(&project) {
            continue;
        }
        let mut slot = lock(&slot);
        if slot.running.as_ref().is_some_and(|r| r.last_used.elapsed() >= IDLE_STOP) {
            tracing::info!(project = %project, "changelog: service stopped (project closed)");
            slot.running = None;
        }
    }
}

/// Stop every service (the daemon is exiting).
pub fn stop_all() {
    let slots: Vec<Arc<Mutex<Slot>>> = lock(registry()).drain().map(|(_, s)| s).collect();
    for slot in slots {
        lock(&slot).running = None;
    }
}

/// Run one request for `project`. Blocking.
pub fn answer(project: &str, req: StorageRequest) -> StorageReply {
    let result = match req {
        StorageRequest::Status => status(project, None),
        StorageRequest::Sync => service(project).and_then(|_| status(project, None)),
        StorageRequest::Configure { config, move_entries, shown } => {
            let config = match (shown, shelbi_state::load_project(project).ok().and_then(|p| p.changelog)) {
                (Some(shown), Some(was)) => shelbi_app::far::edit_over(&was, &shown, config),
                _ => config,
            };
            configure(project, config, move_entries)
        }
    };
    result.unwrap_or_else(StorageReply::Failed)
}

/// Where `project`'s changelog stands, the service's sync with it.
fn status(project: &str, moved: Option<usize>) -> Result<StorageReply, String> {
    let loaded = shelbi_state::load_project(project).map_err(|e| e.to_string())?;
    let store = storage::storage_for(project, loaded.changelog.as_ref()).map_err(|e| e.to_string())?;
    let sync = match &store {
        Storage::Git { .. } => Some(match service(project) {
            Ok(Some(svc)) => svc.status().status.to_string(),
            Ok(None) => "not set up".to_string(),
            Err(e) => format!("error {e}"),
        }),
        _ => None,
    };
    let dir = store.dir(project).map_err(|e| e.to_string())?;
    Ok(StorageReply::Status(StorageStatus {
        block: loaded.changelog.clone(),
        config: store.config(),
        entries: storage::count_entries(&dir),
        root: store.is_set_up().then(|| dir.display().to_string()),
        sync,
        moved,
    }))
}

/// Store `project`'s changelog as `config` says: write the block, set the
/// new place up, and with `move_entries` move every entry there (one commit
/// in a git mode) and out of the old place.
fn configure(project: &str, config: ChangelogConfig, move_entries: bool) -> Result<StorageReply, String> {
    config.validate().map_err(|e| e.to_string())?;
    let loaded = shelbi_state::load_project(project).map_err(|e| e.to_string())?;
    let old = storage::storage_for(project, loaded.changelog.as_ref()).map_err(|e| e.to_string())?;
    if config.is_git() {
        // Checked before anything is written.
        let mut with = loaded.clone();
        with.changelog = Some(config.clone());
        spec_for(&with, &config)?;
    }
    write_block(project, &config)?;
    let new = storage::storage_for(project, Some(&config)).map_err(|e| e.to_string())?;
    // Set the new place up: the branch checked out (or created), the
    // folder there.
    match &new {
        Storage::Git { .. } => {
            service(project).map_err(|e| format!("{e} (the `changelog:` block is written; the hub tries again on its own)"))?;
        }
        _ => stop(project),
    }
    let (old_dir, new_dir) = (
        old.dir(project).map_err(|e| e.to_string())?,
        new.dir(project).map_err(|e| e.to_string())?,
    );
    let moving = move_entries && old.is_set_up() && old_dir != new_dir && storage::count_entries(&old_dir) > 0;
    if !moving {
        return status(project, None);
    }
    let from = old.config().map(|c| c.describe()).unwrap_or_default();
    let to = config.describe();
    // The new place: its service stopped (and kept from restarting) while
    // the entries land, so they go in as one commit of our own, which its
    // restart pushes.
    let copied = {
        let slot = slot(project);
        let mut held = lock(&slot);
        held.running = None;
        let copied = storage::copy_entries(&old_dir, &new_dir).map_err(|e| e.to_string())?;
        if let Storage::Git { worktree, .. } = &new {
            let scope = config.folder().unwrap_or(".");
            commit(worktree, scope, &format!("Move {} from {from}", entries_word(copied.entries)))?;
        }
        copied
    };
    if let Storage::Git { .. } = &new {
        service(project)?;
    }
    // The old place.
    match &old {
        Storage::State { .. } => {
            storage::remove_entries(&old_dir).map_err(|e| e.to_string())?;
        }
        Storage::Git {
            config: old_config,
            worktree,
            ..
        } => {
            storage::remove_entries(&old_dir).map_err(|e| e.to_string())?;
            let scope = old_config.folder().unwrap_or(".");
            commit(worktree, scope, &format!("Move {} to {to}", entries_word(copied.entries)))?;
            sync_once(&loaded, old_config);
        }
        Storage::NotSetUp => {}
    }
    shelbi_state::append_external_event(&format!(
        "changelog_moved project={project} entries={} to={}",
        copied.entries,
        config.source.as_str()
    ))
    .ok();
    status(project, Some(copied.entries))
}

fn entries_word(n: usize) -> String {
    if n == 1 {
        "1 changelog entry".to_string()
    } else {
        format!("{n} changelog entries")
    }
}

/// Write the project YAML's `changelog:` block (the comment-preserving,
/// hash-checked write Settings makes).
fn write_block(project: &str, config: &ChangelogConfig) -> Result<(), String> {
    let current = shelbi_state::workflow_config::WorkflowConfig::load(project)
        .map_err(|e| format!("reading the project's settings: {e}"))?;
    if current.changelog() == Some(config) {
        return Ok(());
    }
    let next = current.set_changelog(Some(config.clone())).map_err(|e| e.to_string())?;
    next.save()
        .map(|_| ())
        .map_err(|e| format!("writing the project's settings: {e}"))
}

/// Stage `scope` in `worktree` and commit it as `message`, when there's
/// anything to commit.
fn commit(worktree: &Path, scope: &str, message: &str) -> Result<(), String> {
    let git = |args: &[&str]| -> Result<std::process::Output, String> {
        shelbi_core::platform::command("git")
            .arg("-C")
            .arg(worktree)
            .args(args)
            .envs(crate::docs::git_env())
            .output()
            .map_err(|e| format!("couldn't run git: {e}"))
    };
    let check = |out: std::process::Output, what: &str| -> Result<(), String> {
        if out.status.success() {
            Ok(())
        } else {
            Err(format!("git {what} failed: {}", String::from_utf8_lossy(&out.stderr).trim()))
        }
    };
    check(git(&["add", "-A", "--", scope])?, "add")?;
    let staged = git(&["diff", "--cached", "--quiet", "--", scope])?;
    if staged.status.success() {
        return Ok(());
    }
    check(git(&["commit", "-q", "--no-verify", "-m", message])?, "commit")
}

/// Sync a place the changelog no longer uses once (pushing a move's
/// removal), with a service of its own that's dropped after.
fn sync_once(project: &Project, config: &ChangelogConfig) {
    let mut with = project.clone();
    with.changelog = Some(config.clone());
    match start(&with, config) {
        Ok(svc) => {
            let report = svc.sync_now(SYNC_WAIT);
            tracing::info!(project = %project.name, status = %report.status, "changelog: synced the old place after a move");
        }
        Err(e) => tracing::warn!(project = %project.name, error = %e, "changelog: couldn't sync the old place after a move"),
    }
}

/// Logs the statuses worth a look on `events.log`.
struct HubSink {
    project: String,
}

impl EventSink for HubSink {
    fn changed(&self, _paths: &[String], _moves: &[Move], _source: ChangeSource) {}

    fn status(&self, status: &SyncStatus) {
        if !matches!(status, SyncStatus::Error(_) | SyncStatus::Conflict | SyncStatus::Offline) {
            return;
        }
        let status = status.to_string().replace(['\n', '\r', '"'], " ");
        let line = format!("changelog_status project={} status=\"{status}\"", self.project);
        if let Err(e) = shelbi_state::append_external_event(&line) {
            tracing::warn!(project = %self.project, error = %e, "changelog: couldn't log a status");
        }
    }
}

/// Commit, pull and push `project`'s changelog now, waiting for it (a
/// test's clock).
#[cfg(test)]
fn sync_now(project: &str) -> Option<SyncStatus> {
    service(project).ok().flatten().map(|svc| svc.sync_now(SYNC_WAIT).status)
}

#[cfg(test)]
#[path = "changelog_sync_tests.rs"]
mod tests;
