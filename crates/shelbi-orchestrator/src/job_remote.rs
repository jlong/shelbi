//! Jobs a worker on **another machine** starts: registered on the hub, run
//! where the worker is.
//!
//! A worker's `shelbi job run` on a remote machine must be a job of the hub's
//! store, or the hub shows the worker as idle, never alerts on the job, and
//! never hands back its result; but the command has to run beside the worker's
//! worktree. So the work is split:
//!
//! - the CLI asks the hub to register the job (the `job` verb of the hub
//!   socket, a [`JobRequest`]), over the address its session carries;
//! - it starts a runner here ([`spawn`]): a Shelbi session of its own whose
//!   child is `shelbi __job-remote <dir>` ([`run`]), in a directory of this
//!   machine's Shelbi home that belongs to no project
//!   (`hub-jobs/<id>-<key>/`), so a project registered here under the same name
//!   is neither read nor written. The hub gives it an identity for this job
//!   ([`shelbi_state::session_identity`]), since it outlives the session that
//!   started it;
//! - the runner reports ([`JobRequest::Report`]) the command's output as it is
//!   written and, once the command ends, how it ended. The hub files both where
//!   a job of its own has them ([`accept_report`]: `output.log`,
//!   `result.json`), so its tick, `job log`, the history and the Jobs screen
//!   read a remote job as they read any other.
//!
//! Reports go one way, from the runner. Each names the offset it starts at and is answered with how much
//! the hub has, so one that is lost or repeated is put right by the next, and a
//! runner keeps trying for [`REPORT_FOR`] when the connection is down. A report
//! for a job the hub no longer has is answered `gone`, which is how a canceled
//! job's runner learns to stop its command.
//!
//! What a runner can't report is its own death (a reboot, a kill), nor can it
//! find a hub that moved: the socket forwarded to its machine is named after the
//! daemon, so a restarted one has another address. So when a job's runner goes
//! quiet, the tick asks the machine's relay whether its session is still up, and
//! tells one that is where the hub is now ([`runner_gone`], [`readdress`]).

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use shelbi_core::{Error, Host, Project, Result};
use shelbi_state::awareness::{self, JobKind, JobRemote, JobResult, JobStarter};
use shelbi_state::hub_link::{AskError, HubAddr};
use shelbi_state::session_identity::Identity;

use crate::job_exec;
use crate::session_backend::Liveness;

/// How long a request waits for the hub's answer.
pub const HUB_WAIT: Duration = Duration::from_secs(10);

/// The most of a job's output one frame carries. The hub refuses a frame over
/// 64 KiB, and the text grows when quoted ([`FRAME_TEXT_MAX`]).
const CHUNK: usize = 48 * 1024;

/// The most a chunk may take up once quoted as JSON.
const FRAME_TEXT_MAX: usize = 60 * 1024;

/// How often a runner looks for new output to report.
const REPORT_POLL: Duration = Duration::from_secs(1);

/// The longest a runner goes without a report, so a canceled job that prints
/// nothing still stops promptly.
const REPORT_IDLE: Duration = Duration::from_secs(3);

/// How long a runner keeps trying to hand over the result of a finished job.
const REPORT_FOR: Duration = Duration::from_secs(24 * 3600);

/// The longest pause between those tries.
const REPORT_BACKOFF_MAX: Duration = Duration::from_secs(30);

/// How long a finished job's directory is kept on the machine it ran on. The
/// hub has its own copy of everything in it.
const KEEP_FOR: Duration = Duration::from_secs(7 * 24 * 3600);

/// How long a running job's runner, which reports at least every
/// [`REPORT_IDLE`], goes unheard before the hub looks for it.
const RUNNER_QUIET: Duration = Duration::from_secs(15);

/// How often the hub asks a machine whether a quiet runner is still up.
const RUNNER_PROBE_CADENCE: Duration = Duration::from_secs(60);

/// How long telling a runner the hub's address may take.
const READDRESS_DEADLINE: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------------------
// The wire

/// The session a request comes from, as a hub older than
/// [`shelbi_state::session_identity`] takes it. A newer one goes by the
/// identity alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Caller {
    /// The project the session belongs to (which may not be the job's).
    pub project: String,
    pub workspace: String,
}

/// What the `job` verb asks of the hub, under its `job` field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum JobRequest {
    /// Register a job. A `key` says that the caller will start a runner here (a
    /// command, or a watched pid). The hub answers with the job, whose own key
    /// is the hub's, and the runner's `identity`. `starter` is for an older hub:
    /// a newer one knows who asks.
    Add {
        kind: JobKind,
        target: String,
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        estimate_secs: Option<u64>,
        #[serde(default)]
        starter: Option<JobStarter>,
        #[serde(default)]
        key: Option<String>,
    },
    /// Drop a job whose runner couldn't be started. Like a report, it is told
    /// from others by the job's identity; `id` and `key` are for an older hub.
    Abandon { id: String, key: String },
    /// A runner's report: the output from byte `offset` on, and with the last
    /// of it how the job ended.
    Report {
        id: String,
        key: String,
        offset: u64,
        /// The bytes, each as the character of that code ([`encode`]).
        #[serde(default)]
        data: String,
        #[serde(default)]
        ended: Option<Ended>,
    },
    /// `job list`.
    List { all: bool },
    /// `job log`: the output from byte `offset` on, or its last `lines`.
    Log {
        id: String,
        #[serde(default)]
        lines: Option<usize>,
        #[serde(default)]
        offset: Option<u64>,
    },
    /// `job estimate`.
    Estimate { id: String, secs: u64 },
    /// `job cancel`.
    Cancel { id: String },
}

/// How a job ended, as its runner reports it. The end is an age, not a time:
/// the two machines' clocks needn't agree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ended {
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub signal: Option<i32>,
    #[serde(default)]
    pub error: Option<String>,
    pub ago_ms: u64,
}

/// The hub's answer to a report.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    /// The hub has no such running job: it was canceled, or its result is
    /// already in.
    #[serde(default)]
    pub gone: bool,
    /// How much of the output the hub has.
    #[serde(default)]
    pub size: u64,
    /// The result is in.
    #[serde(default)]
    pub done: bool,
}

/// The `job` verb's frame for `request`. `identity` is the session's, or for a
/// report the job's.
pub fn frame(project: &str, from: Option<&Caller>, identity: Option<&Identity>, request: &JobRequest) -> Value {
    json!({"verb": "job", "project": project, "from": from, "identity": identity, "job": request})
}

/// Ask the hub at `addr` and return its answer, or why it refused.
pub fn ask(
    addr: &HubAddr,
    project: &str,
    from: Option<&Caller>,
    identity: Option<&Identity>,
    request: &JobRequest,
) -> std::result::Result<Value, AskFailure> {
    let answer = addr.ask(&frame(project, from, identity, request), HUB_WAIT).map_err(AskFailure::Hub)?;
    if answer["ok"].as_bool() == Some(true) {
        return Ok(answer);
    }
    Err(AskFailure::Refused(
        answer["error"].as_str().unwrap_or("the hub refused it").to_string(),
    ))
}

/// Why a request to the hub came to nothing.
#[derive(Debug)]
pub enum AskFailure {
    /// No answer.
    Hub(AskError),
    /// The hub said no, and why.
    Refused(String),
}

impl std::fmt::Display for AskFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AskFailure::Hub(e) => e.fmt(f),
            AskFailure::Refused(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for AskFailure {}

/// Output bytes as a JSON string that gives back exactly those bytes, whatever
/// they are: each is the character of its code, so plain text stays itself.
pub fn encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| char::from(*b)).collect()
}

/// The bytes [`encode`] made `text` of.
pub fn decode(text: &str) -> Result<Vec<u8>> {
    text.chars()
        .map(|c| u8::try_from(u32::from(c)).map_err(|_| Error::Other("job output isn't encoded as bytes".into())))
        .collect()
}

// ---------------------------------------------------------------------------
// The hub's side

/// One report at a time, so an append's offset check and its write are one
/// step: a runner that gave up on a slow answer sends the same bytes again.
static REPORTS: Mutex<()> = Mutex::new(());

/// File a runner's report on the job of `project` with this `key`.
pub fn accept_report(
    project: &str,
    key: &str,
    offset: u64,
    data: &str,
    ended: Option<&Ended>,
) -> Result<Receipt> {
    const GONE: Receipt = Receipt { gone: true, size: 0, done: false };
    let _one = REPORTS.lock().unwrap_or_else(|p| p.into_inner());
    if !shelbi_state::has_project_registration(project)? {
        return Ok(GONE);
    }
    let store = awareness::read_awareness(project)?;
    let ours = |j: &awareness::Job| j.remote.as_ref().filter(|r| r.key == key).map(|r| r.local_id(&j.id));
    let Some((job, local_id)) = store.jobs.iter().find_map(|j| Some((j, ours(j)?))) else {
        return Ok(GONE);
    };
    let id = job.id.as_str();
    heard(&session_name(project, &local_id));
    if awareness::read_job_result(project, id)?.is_some() {
        return Ok(GONE);
    }
    shelbi_state::ensure_dir(&awareness::job_dir(project, id)?)?;
    let path = awareness::job_output_path(project, id)?;
    let mut size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    if offset != size {
        return Ok(Receipt { gone: false, size, done: false });
    }
    let bytes = decode(data)?;
    if job.kind == JobKind::Command {
        let mut log = std::fs::OpenOptions::new().create(true).append(true).open(&path).map_err(Error::Io)?;
        log.write_all(&bytes).map_err(Error::Io)?;
        size += bytes.len() as u64;
    }
    let Some(ended) = ended else {
        return Ok(Receipt { gone: false, size, done: false });
    };
    let ago = i64::try_from(ended.ago_ms).ok().and_then(chrono::Duration::try_milliseconds).unwrap_or_default();
    let finished_at = Utc::now().checked_sub_signed(ago).unwrap_or(job.started_at).max(job.started_at);
    let result = JobResult {
        exit_code: ended.exit_code,
        signal: ended.signal,
        finished_at,
        tail: awareness::tail_lines(&path, awareness::JOB_TAIL_LINES),
        error: ended.error.clone(),
    };
    awareness::write_job_result(project, id, &result)?;
    Ok(Receipt { gone: false, size, done: true })
}

/// Drop the job of `project` with this `key`, whose runner never started.
pub fn abandon(project: &str, key: &str) -> Result<()> {
    awareness::update_awareness(project, |store| {
        store.jobs.retain(|j| j.remote.as_ref().is_none_or(|r| r.key != key));
        Ok(())
    })
}

/// What this process knows of the runner of a running job.
struct RunnerSeen {
    /// Its last report here, or when this process first saw the job.
    heard: Instant,
    /// When the tick last asked about it: a job that left the store stops being
    /// asked about, and is forgotten.
    wanted: Instant,
    /// When its machine last answered, or was last asked.
    asked: Option<Instant>,
    asking: bool,
    /// That its machine's last answer was that its session is gone.
    gone: bool,
}

/// By the runner's session name, whose key no two jobs share.
static RUNNERS: Mutex<Option<HashMap<String, RunnerSeen>>> = Mutex::new(None);

fn with_runner<T>(session: &str, f: impl FnOnce(&mut RunnerSeen) -> T) -> T {
    let mut guard = RUNNERS.lock().unwrap_or_else(|p| p.into_inner());
    let runners = guard.get_or_insert_with(HashMap::new);
    runners.retain(|name, r| name == session || r.asking || r.wanted.elapsed() < 10 * RUNNER_PROBE_CADENCE);
    let now = Instant::now();
    f(runners
        .entry(session.to_string())
        .or_insert(RunnerSeen { heard: now, wanted: now, asked: None, asking: false, gone: false }))
}

fn heard(session: &str) {
    with_runner(session, |r| (r.heard, r.gone) = (Instant::now(), false));
}

/// Whether job `id`'s runner is known to have gone, from the last time its
/// machine said. Never blocks: once the runner is quiet, its machine is asked on
/// a thread of its own, at most every [`RUNNER_PROBE_CADENCE`], and the answer is
/// for a later tick. A machine that can't be reached says nothing, so its jobs
/// stay running. A runner that is up but quiet is told where the hub is.
pub(crate) fn runner_gone(project: &Project, id: &str, remote: &JobRemote) -> bool {
    let local_id = remote.local_id(id);
    let session = session_name(&project.name, &local_id);
    let (gone, ask) = with_runner(&session, |r| {
        r.wanted = Instant::now();
        let due = !r.asking
            && r.heard.elapsed() >= RUNNER_QUIET
            && r.asked.is_none_or(|at| at.elapsed() >= RUNNER_PROBE_CADENCE);
        if due {
            (r.asking, r.asked) = (true, Some(Instant::now()));
        }
        (r.gone, due)
    });
    if !ask {
        return gone;
    }
    let pin = project.machines.iter().find(|m| m.host() == (Host::Ssh { host: remote.host.clone() })).and_then(|m| m.forward);
    let (hostname, name) = (remote.host.clone(), session.clone());
    let look = move || {
        let host = Host::Ssh { host: hostname.clone() };
        let live = crate::remote_session::probe(&host, &name);
        if live == Liveness::Alive {
            let hub = shelbi_state::remote_hub_endpoint(&hostname, pin).addr_env_value();
            if let Err(e) = readdress(&host, &local_id, &hub) {
                tracing::debug!(job = %name, error = %e, "a quiet job runner wasn't told the hub's address");
            }
        }
        with_runner(&name, |r| {
            // A report that came meanwhile settles it.
            let quiet = r.heard.elapsed() >= RUNNER_QUIET;
            (r.asking, r.gone) = (false, live == Liveness::Dead && quiet);
        });
    };
    if let Err(e) = std::thread::Builder::new().name(format!("job-runner-probe-{id}")).spawn(look) {
        with_runner(&session, |r| r.asking = false);
        tracing::warn!(project = %project.name, job = id, error = %e, "no thread to ask after a remote job's runner");
    }
    gone
}

/// Tell the runner of job `local_id` on `host` that the hub is at `hub`.
fn readdress(host: &Host, local_id: &str, hub: &str) -> Result<()> {
    let bin = crate::remote_session::relay_bin_for_host(host);
    let out = shelbi_ssh::run_with_deadline(host, [bin.as_str(), "__job-hub", local_id, hub], READDRESS_DEADLINE)
        .map_err(Error::Io)?;
    if !out.status.success() {
        return Err(Error::Other(String::from_utf8_lossy(&out.stderr).trim().to_string()));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The worker's machine: starting a runner

/// What a runner does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Work {
    /// Run this command.
    Command(Vec<String>),
    /// Wait for this process to exit.
    Pid(u32),
}

/// A registered job's runner, as its directory's `run.json` records it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSpec {
    /// The hub to report to ([`HubAddr::as_str`]).
    pub hub: String,
    pub project: String,
    pub id: String,
    pub key: String,
    /// What its reports are signed with. `None` from a hub older than
    /// [`shelbi_state::session_identity`], which goes by `id` and `key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<Identity>,
    pub work: Work,
}

const RUN_FILE: &str = "run.json";
const LOG_FILE: &str = "output.log";
const RESULT_FILE: &str = "result.json";
/// The hub's address since it moved, if it did ([`set_hub`]).
const HUB_FILE: &str = "hub";

impl RunSpec {
    fn local_id(&self) -> String {
        JobRemote { host: String::new(), key: self.key.clone(), identified: false }.local_id(&self.id)
    }

    /// The job's directory on this machine, which belongs to no project.
    pub fn dir(&self) -> Result<PathBuf> {
        let name = self.local_id();
        shelbi_state::ensure_flat_path_component("job id", &name)?;
        Ok(jobs_root()?.join(name))
    }

    /// The command's output on this machine.
    pub fn output_path(&self) -> Result<PathBuf> {
        Ok(self.dir()?.join(LOG_FILE))
    }
}

/// `<Shelbi home>/hub-jobs/`: the runners' directories.
fn jobs_root() -> Result<PathBuf> {
    Ok(shelbi_state::shelbi_home()?.join("hub-jobs"))
}

/// A remote job's session on its own machine: `<project>/job/<id>-<key>`, a job
/// session like any other ([`awareness::is_job_session`]), under a name no job
/// of that machine's own projects can have.
fn session_name(project: &str, local_id: &str) -> String {
    awareness::job_session_name(project, local_id)
}

/// A key for a job about to be registered ([`JobRemote::key`]).
pub fn new_key() -> Result<String> {
    let mut bytes = [0u8; 4];
    shelbi_core::platform::random_bytes(&mut bytes).map_err(Error::Io)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Start the runner of a job the hub has registered, with this process's
/// environment and directory. Returns once it is started.
pub fn spawn(spec: &RunSpec) -> Result<()> {
    sweep();
    let dir = spec.dir()?;
    let started = (|| -> Result<()> {
        shelbi_state::ensure_dir(&dir)?;
        job_exec::write_job_env(&dir)?;
        let body = serde_json::to_vec_pretty(spec).map_err(|e| Error::Other(format!("{RUN_FILE}: {e}")))?;
        shelbi_state::atomic_write_private(&dir.join(RUN_FILE), &body)?;
        let exe = shelbi_core::current_shelbi_exe()
            .ok_or_else(|| Error::Other("cannot locate the shelbi binary".into()))?;
        let argv = vec![
            exe.to_string_lossy().into_owned(),
            "__job-remote".to_string(),
            dir.to_string_lossy().into_owned(),
        ];
        crate::awareness::spawn_job_session(session_name(&spec.project, &spec.local_id()), argv)
    })();
    if started.is_err() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    started
}

/// The body of `shelbi __job-hub <local id> <address>`, which the hub runs here:
/// leave its address for the runner of that job.
pub fn set_hub(local_id: &str, hub: &str) -> Result<()> {
    shelbi_state::ensure_flat_path_component("job id", local_id)?;
    let dir = jobs_root()?.join(local_id);
    if !dir.join(RUN_FILE).exists() {
        return Err(Error::Other(format!("no job `{local_id}` runs here")));
    }
    shelbi_state::atomic_write(&dir.join(HUB_FILE), hub.as_bytes())
}

/// Remove what finished runners left here: their ended sessions, and after
/// [`KEEP_FOR`] their directories. No daemon need run on a worker's machine, so
/// each new job clears up after the old ones.
fn sweep() {
    let (Ok(root), Ok(sessions)) = (jobs_root(), shelbi_state::sessions_dir()) else {
        return;
    };
    for session in shelbi_client::list(&sessions).unwrap_or_default() {
        let Some(local_id) = session.meta.name.rsplit('/').next().filter(|_| awareness::is_job_session(&session.meta.name))
        else {
            continue;
        };
        // A session still starting up looks ended, but has no result yet.
        if !session.alive && root.join(local_id).join(RESULT_FILE).exists() {
            let _ = std::fs::remove_dir_all(&session.dir);
        }
    }
    for entry in std::fs::read_dir(&root).into_iter().flatten().flatten() {
        let result = entry.path().join(RESULT_FILE);
        let finished = std::fs::metadata(&result).and_then(|m| m.modified());
        // One whose runner died has no result: its directory's age will do, and
        // no job that still writes there leaves it untouched.
        let last = finished.or_else(|_| {
            std::fs::metadata(entry.path().join(LOG_FILE)).or_else(|_| entry.metadata()).and_then(|m| m.modified())
        });
        let keep = if result.exists() { KEEP_FOR } else { 4 * KEEP_FOR };
        let old = last.ok().and_then(|t| SystemTime::now().duration_since(t).ok()).is_some_and(|age| age > keep);
        if old {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

// ---------------------------------------------------------------------------
// The worker's machine: the runner

/// The body of `shelbi __job-remote <dir>`: do the job's work, reporting to the
/// hub as it goes, then hand over the result.
pub fn run(dir: &Path) -> Result<()> {
    let text = std::fs::read(dir.join(RUN_FILE)).map_err(Error::Io)?;
    let spec: RunSpec = serde_json::from_slice(&text).map_err(|e| Error::Other(format!("{RUN_FILE}: {e}")))?;
    let mut reporter = Reporter {
        addr: HubAddr::new(spec.hub.clone()),
        project: spec.project.clone(),
        id: spec.id.clone(),
        key: spec.key.clone(),
        identity: spec.identity.clone(),
        log: dir.join(LOG_FILE),
        sent: 0,
    };
    let result = match &spec.work {
        Work::Command(argv) => {
            let env = job_exec::take_job_env(dir);
            let argv = job_exec::login_shell_argv(&job_exec::job_shell(env.as_ref()), argv);
            let over = Arc::new(AtomicBool::new(false));
            let reporting = {
                let over = over.clone();
                std::thread::spawn(move || {
                    let canceled = reporter.follow(|| over.load(Ordering::SeqCst));
                    if canceled {
                        // Passed on to the command, as `job cancel`'s own is on
                        // the hub (`job_exec::forward_signals`).
                        // SAFETY: plain kill(2) on this process.
                        #[cfg(unix)]
                        unsafe {
                            libc::kill(libc::getpid(), libc::SIGTERM);
                        }
                        // No signals to pass on: exiting closes the command's
                        // kill-on-close Job Object, which ends it and all it
                        // started.
                        #[cfg(windows)]
                        std::process::exit(1);
                    }
                    (reporter, canceled)
                })
            };
            let result = job_exec::run_to_result(&dir.join(LOG_FILE), &argv, env.as_ref(), true);
            job_exec::COMMAND_GONE.store(true, Ordering::SeqCst);
            over.store(true, Ordering::SeqCst);
            let (back, canceled) = reporting.join().map_err(|_| Error::Other("the job's reporter panicked".into()))?;
            reporter = back;
            write_result(dir, &result)?;
            if canceled {
                return Ok(());
            }
            result
        }
        Work::Pid(pid) => {
            let _ = job_exec::take_job_env(dir);
            job_exec::COMMAND_GONE.store(true, Ordering::SeqCst);
            let canceled = reporter.follow(|| !crate::awareness::pid_alive(*pid));
            let result =
                JobResult { exit_code: None, signal: None, finished_at: Utc::now(), tail: Vec::new(), error: None };
            write_result(dir, &result)?;
            if canceled {
                return Ok(());
            }
            result
        }
    };
    reporter.hand_over(&result, Instant::now())
}

fn write_result(dir: &Path, result: &JobResult) -> Result<()> {
    let body = serde_json::to_vec_pretty(result).map_err(|e| Error::Other(format!("{RESULT_FILE}: {e}")))?;
    std::fs::write(dir.join(RESULT_FILE), body).map_err(Error::Io)
}

/// A runner's line to the hub: what of the job's output it has been given.
struct Reporter {
    addr: HubAddr,
    project: String,
    id: String,
    key: String,
    identity: Option<Identity>,
    log: PathBuf,
    sent: u64,
}

impl Reporter {
    /// Report new output until the work is `over`. Returns whether the hub no
    /// longer wants the job. A report that fails is made good by the next.
    fn follow(&mut self, over: impl Fn() -> bool) -> bool {
        let mut heard = Instant::now();
        while !over() {
            std::thread::sleep(REPORT_POLL);
            let grown = std::fs::metadata(&self.log).is_ok_and(|m| m.len() > self.sent);
            if !grown && heard.elapsed() < REPORT_IDLE {
                continue;
            }
            heard = Instant::now();
            match self.report(None) {
                Ok(receipt) if receipt.gone => return true,
                Ok(_) => {}
                Err(e) => tracing::debug!(job = %self.id, error = %e, "job report not taken; trying again"),
            }
        }
        false
    }

    /// Hand the hub the rest of the output and `result`, trying for up to
    /// [`REPORT_FOR`].
    fn hand_over(&mut self, result: &JobResult, ended_at: Instant) -> Result<()> {
        let mut pause = REPORT_POLL;
        loop {
            match self.report(Some((result, ended_at))) {
                Ok(_) => return Ok(()),
                Err(e) if ended_at.elapsed() > REPORT_FOR => {
                    return Err(Error::Other(format!("the hub never took job {}'s result: {e}", self.id)));
                }
                Err(e) => tracing::debug!(job = %self.id, error = %e, "job result not taken; trying again"),
            }
            std::thread::sleep(pause);
            pause = (pause * 2).min(REPORT_BACKOFF_MAX);
        }
    }

    /// [`Self::send`], going by the address the hub left here if it did.
    fn report(&mut self, ended: Option<(&JobResult, Instant)>) -> std::result::Result<Receipt, String> {
        let failed = match self.send(ended) {
            Ok(receipt) => return Ok(receipt),
            Err(e) => e,
        };
        let moved = std::fs::read_to_string(self.log.with_file_name(HUB_FILE)).ok().map(HubAddr::new);
        match moved.filter(|addr| *addr != self.addr) {
            Some(addr) => {
                self.addr = addr;
                self.send(ended)
            }
            None => Err(failed),
        }
    }

    /// Send everything the hub doesn't have yet, with the `ended` result on the
    /// last frame. `Err` when it took none of a frame.
    fn send(&mut self, ended: Option<(&JobResult, Instant)>) -> std::result::Result<Receipt, String> {
        loop {
            let (data, last) = next_chunk(&self.log, self.sent).map_err(|e| e.to_string())?;
            let ended = ended.filter(|_| last).map(|(result, at)| Ended {
                exit_code: result.exit_code,
                signal: result.signal,
                error: result.error.clone(),
                ago_ms: u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX),
            });
            let (offset, finishing) = (self.sent, ended.is_some());
            let request =
                JobRequest::Report { id: self.id.clone(), key: self.key.clone(), offset, data, ended };
            let answer = ask(&self.addr, &self.project, None, self.identity.as_ref(), &request).map_err(|e| e.to_string())?;
            let receipt: Receipt = serde_json::from_value(answer).map_err(|e| e.to_string())?;
            if receipt.gone || receipt.done {
                return Ok(receipt);
            }
            self.sent = receipt.size;
            if last && !finishing {
                return Ok(receipt);
            }
            if receipt.size == offset {
                return Err("the hub took none of the report".into());
            }
        }
    }
}

/// The output at `path` from byte `from`, encoded and small enough for one
/// frame, and whether that is all there is for now. A missing file has none.
fn next_chunk(path: &Path, from: u64) -> std::io::Result<(String, bool)> {
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((String::new(), true)),
        Err(e) => return Err(e),
    };
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    // One byte over, to see whether there is more.
    file.take(CHUNK as u64 + 1).read_to_end(&mut bytes)?;
    let mut take = bytes.len().min(CHUNK);
    loop {
        let text = encode(&bytes[..take]);
        if Value::from(text.as_str()).to_string().len() <= FRAME_TEXT_MAX {
            return Ok((text, take == bytes.len()));
        }
        take /= 2;
    }
}

#[cfg(test)]
#[path = "job_remote_tests.rs"]
mod tests;
