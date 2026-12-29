//! `shelbi job` from a worker on another machine: the same commands, over the
//! hub's records instead of this machine's.
//!
//! [`run`] is the worker's side, and [`answer_hub`] the hub daemon's, behind
//! the `job` verb of its socket. A command started this way still runs on the
//! worker's machine, under a runner that reports to the hub
//! ([`shelbi_orchestrator::job_remote`]).
//!
//! The hub answers a session it gave an identity to
//! ([`shelbi_state::session_identity`]), over that session's own project, and a
//! job reports to the session that asked for it. A runner reports with the
//! identity of its job.
//!
//! Which machine's records a worker means is decided by its session's
//! environment ([`HubSession`]), never by whether a project of that name is
//! registered here.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use shelbi_core::Host;
use shelbi_orchestrator::hub_caller::{self, SessionCaller};
use shelbi_orchestrator::job_remote::{self, AskFailure, Caller, JobRequest, RunSpec, Work};
use shelbi_orchestrator::job_route;
use shelbi_state::awareness::{self, Job, JobKind, JobRemote, JobRecord, JobResult, NewJob};
use shelbi_state::hub_link::{AskError, HubAddr};
use shelbi_state::session_identity::{self, Identity};

use super::super::hub_session::{HubSession, SINCE_RESTARTED};
use super::{Found, JobCmd};

/// How often `job log --follow` asks the hub for more.
const FOLLOW_POLL: Duration = Duration::from_secs(1);

/// The most output one `log` answer carries.
const LOG_CHUNK: u64 = 256 * 1024;

/// A worker's session whose hub is, as far as its environment says, on another
/// machine.
pub(super) struct Session {
    addr: HubAddr,
    /// Whether the environment settles that ([`HubAddr::elsewhere`]).
    sure: bool,
    caller: Caller,
    identity: Option<Identity>,
}

impl Session {
    /// The session this process runs in, when it is such a worker's.
    pub(super) fn of_worker() -> Option<Self> {
        let HubSession { addr, sure, caller } = HubSession::current()?;
        Some(Self { addr, sure, caller: caller?, identity: Identity::from_env() })
    }

    /// The hub's answer, or `None` when this machine's records are the ones
    /// meant after all: the hub says the worker is on its own machine, or
    /// nothing answers at an address that was only a guess.
    fn ask(&self, project: &str, request: &JobRequest) -> Result<Option<Value>> {
        match job_remote::ask(&self.addr, project, Some(&self.caller), self.identity.as_ref(), request) {
            Ok(answer) if answer["local"].as_bool() == Some(true) => Ok(None),
            Ok(answer) => Ok(Some(answer)),
            Err(AskFailure::Hub(_)) if !self.sure => Ok(None),
            Err(AskFailure::Hub(e)) => Err(anyhow!(
                "this worker's jobs are kept on its hub ({}), and {e}. To go ahead without a job, run the command directly.{}",
                self.addr.as_str(),
                if matches!(e, AskError::Unreachable(_)) { format!(" {SINCE_RESTARTED}") } else { String::new() },
            )),
            Err(AskFailure::Refused(why)) => Err(anyhow!(why)),
        }
    }
}

/// Run `cmd` over the hub's records. `Ok(false)`: this machine's are the ones
/// to use (see [`Session::ask`]), and nothing was done.
pub(super) fn run(session: &Session, project: &str, cmd: &JobCmd) -> Result<bool> {
    match cmd {
        JobCmd::Run { label, estimate, cmd } => {
            let estimate = super::parse_estimate(estimate.as_deref())?;
            let target = cmd.iter().map(|a| shelbi_core::shell_escape(a)).collect::<Vec<_>>().join(" ");
            let work = Work::Command(cmd.clone());
            let Some((job, spec)) =
                start(session, project, JobKind::Command, target, label.clone(), estimate, Some(work))?
            else {
                return Ok(false);
            };
            println!("✓ job {} started: {}", job.id, job.display_label());
            if let Some(spec) = spec {
                println!("  output: {}", spec.output_path().map_err(|e| anyhow!(e))?.display());
            }
            super::print_estimate(&job);
            super::print_reports_to(&job);
        }
        JobCmd::Watch { pid, ci, pr, label, estimate } => {
            let estimate = super::parse_estimate(estimate.as_deref())?;
            let (kind, target) = super::watch_target(*pid, ci.as_deref(), *pr)?;
            let work = pid.map(Work::Pid);
            let Some((job, _)) = start(session, project, kind, target, label.clone(), estimate, work)? else {
                return Ok(false);
            };
            println!("✓ job {} watching {}", job.id, job.display_label());
            super::print_estimate(&job);
            super::print_reports_to(&job);
        }
        JobCmd::Estimate { id, duration } => {
            let d = shelbi_core::parse_duration(duration).map_err(|e| anyhow!(e))?;
            let request = JobRequest::Estimate { id: id.clone(), secs: d.as_secs() };
            let Some(answer) = session.ask(project, &request)? else {
                return Ok(false);
            };
            super::print_estimated(&field(&answer, "job")?, answer["had"].as_bool() == Some(true), d);
        }
        JobCmd::List { all, json } => {
            let Some(answer) = session.ask(project, &JobRequest::List { all: *all })? else {
                return Ok(false);
            };
            let jobs: Vec<Job> = field(&answer, "jobs")?;
            let history: Vec<JobRecord> = field(&answer, "history")?;
            super::print_list(&jobs, &history, *all, *json)?;
        }
        JobCmd::Log { id, lines, follow } => {
            let request = JobRequest::Log { id: id.clone(), lines: *lines, offset: None };
            let Some(answer) = session.ask(project, &request)? else {
                return Ok(false);
            };
            super::quietly_closed(print_log(session, project, id, answer, *follow))?;
        }
        JobCmd::Cancel { id } => {
            let Some(answer) = session.ask(project, &JobRequest::Cancel { id: id.clone() })? else {
                return Ok(false);
            };
            super::print_canceled(&field(&answer, "job")?);
        }
    }
    Ok(true)
}

/// Register a job with the hub and, for `work` to be done here, start its
/// runner. `None`: the hub is this machine's, and nothing was registered.
fn start(
    session: &Session,
    project: &str,
    kind: JobKind,
    target: String,
    label: Option<String>,
    estimate: Option<Duration>,
    work: Option<Work>,
) -> Result<Option<(Job, Option<RunSpec>)>> {
    let key = job_remote::new_key().map_err(|e| anyhow!(e))?;
    let request = JobRequest::Add {
        kind,
        target,
        label,
        estimate_secs: estimate.map(|d| d.as_secs()),
        starter: job_route::starter_from_env(project),
        key: work.is_some().then(|| key.clone()),
    };
    let Some(answer) = session.ask(project, &request)? else {
        return Ok(None);
    };
    let job: Job = field(&answer, "job")?;
    let Some(work) = work else {
        return Ok(Some((job, None)));
    };
    let spec = RunSpec {
        hub: session.addr.as_str().to_string(),
        project: project.to_string(),
        id: job.id.clone(),
        // The hub's own, or from an older hub the one it was sent.
        key: job.remote.as_ref().map_or(key, |r| r.key.clone()),
        identity: field(&answer, "identity")?,
        work,
    };
    if let Err(e) = job_remote::spawn(&spec) {
        // Best-effort: left alone, the hub finds the runner gone and says so.
        let request = JobRequest::Abandon { id: job.id, key: spec.key };
        let _ = job_remote::ask(&session.addr, project, Some(&session.caller), spec.identity.as_ref(), &request);
        bail!("the job couldn't be started here: {e}");
    }
    Ok(Some((job, Some(spec))))
}

/// `job log` from the hub's first `answer` on.
fn print_log(session: &Session, project: &str, id: &str, mut answer: Value, follow: bool) -> Result<()> {
    let found = match (field::<Option<Job>>(&answer, "running")?, field::<Option<JobRecord>>(&answer, "finished")?) {
        (Some(job), _) => Found::Running(job),
        (None, Some(record)) => Found::Finished(record),
        (None, None) => Found::DirOnly,
    };
    let kept = answer["kept"].as_bool() == Some(true);
    let mut stdout = std::io::stdout().lock();
    if !super::print_log_heading(&found, id, kept, "the hub no longer has it", &mut stdout)? {
        return Ok(());
    }
    let follow = follow && matches!(found, Found::Running(_));
    loop {
        let data = job_remote::decode(answer["data"].as_str().unwrap_or_default()).map_err(|e| anyhow!(e))?;
        stdout.write_all(&data)?;
        stdout.flush()?;
        let more = answer["more"].as_bool() == Some(true);
        if !more {
            if !follow {
                return Ok(());
            }
            if answer["ended"].as_bool() == Some(true) {
                super::print_log_end(id, field::<Option<JobResult>>(&answer, "result")?.as_ref());
                return Ok(());
            }
            std::thread::sleep(FOLLOW_POLL);
        }
        let offset = answer["start"].as_u64().unwrap_or(0) + data.len() as u64;
        let request = JobRequest::Log { id: id.to_string(), lines: None, offset: Some(offset) };
        answer = match session.ask(project, &request) {
            Ok(Some(answer)) => answer,
            Ok(None) => bail!("the hub stopped answering for job {id}"),
            Err(e) => return Err(e),
        };
    }
}

fn field<T: serde::de::DeserializeOwned>(answer: &Value, name: &str) -> Result<T> {
    serde_json::from_value(answer[name].clone())
        .map_err(|e| anyhow!("the hub's answer doesn't parse (`{name}`: {e}); its shelbi may be another version"))
}

// ---------------------------------------------------------------------------
// The hub's side

/// The `job` verb, on the hub. Always a line of JSON, so the worker hears why
/// it was refused.
pub fn answer_hub(project: Option<&str>, identity: Option<&str>, job: Option<&Value>) -> String {
    match answer(project, identity, job) {
        Ok(mut answer) => {
            answer["ok"] = true.into();
            answer.to_string()
        }
        Err(e) => json!({"ok": false, "error": e.to_string()}).to_string(),
    }
}

/// Answer one request. `named` is the project it names, which must be the
/// session's own.
fn answer(named: Option<&str>, identity: Option<&str>, request: Option<&Value>) -> Result<Value> {
    let request = request.ok_or_else(|| anyhow!("job needs a request"))?;
    let request: JobRequest = serde_json::from_value(request.clone())
        .map_err(|e| anyhow!("the hub doesn't know this job request ({e}); its shelbi may be older"))?;
    // A runner's: it outlives its session, and a project's registration, so it
    // is told that its job is gone rather than refused.
    match &request {
        JobRequest::Report { offset, data, ended, .. } => {
            let (project, key) = hub_caller::job(identity).map_err(|e| anyhow!(e))?;
            let receipt = job_remote::accept_report(&project, &key, *offset, data, ended.as_ref())
                .map_err(|e| anyhow!(e))?;
            return Ok(serde_json::to_value(receipt)?);
        }
        JobRequest::Abandon { .. } => {
            let (project, key) = hub_caller::job(identity).map_err(|e| anyhow!(e))?;
            job_remote::abandon(&project, &key).map_err(|e| anyhow!(e))?;
            return Ok(json!({}));
        }
        _ => {}
    }
    let caller = SessionCaller::of(identity)
        .map_err(|e| anyhow!("{e}. To go ahead without a job, run the command directly"))?;
    caller.check_project(named, "jobs").map_err(|e| anyhow!(e))?;
    // A worker on this machine has these records at hand.
    let Host::Ssh { host } = caller.host else {
        return Ok(json!({"local": true}));
    };
    let project = caller.project.name.as_str();
    Ok(match request {
        JobRequest::Add { kind, target, label, estimate_secs, key, .. } => {
            let estimate = estimate_secs.map(Duration::from_secs);
            let new = NewJob { kind, target, label, estimate, started_by: Some(caller.starter), started_in: None };
            match (kind, key) {
                (JobKind::Ci | JobKind::Pr, _) => {
                    json!({"job": awareness::add_job_at(project, new, None).map_err(|e| anyhow!(e))?})
                }
                (JobKind::Command | JobKind::Pid, None) => bail!("a {kind} job needs a runner on its machine"),
                (JobKind::Command | JobKind::Pid, Some(_)) => {
                    let key = job_remote::new_key().map_err(|e| anyhow!(e))?;
                    // Before the job, whose runner is then never without one.
                    let identity = session_identity::issue_job(project, &key).map_err(|e| anyhow!(e))?;
                    let remote = JobRemote { host, key, identified: true };
                    let job = awareness::add_job_at(project, new, Some(remote)).map_err(|e| anyhow!(e))?;
                    json!({"job": job, "identity": identity})
                }
            }
        }
        JobRequest::List { all } => {
            let (jobs, history) = super::read_list(project, all)?;
            json!({"jobs": jobs, "history": history})
        }
        JobRequest::Log { id, lines, offset } => answer_log(project, &id, lines, offset)?,
        JobRequest::Estimate { id, secs } => {
            let (job, had) = super::set_estimate(project, &id, Duration::from_secs(secs))?;
            json!({"job": job, "had": had})
        }
        JobRequest::Cancel { id } => json!({"job": super::cancel(project, &id)?}),
        JobRequest::Report { .. } | JobRequest::Abandon { .. } => unreachable!("answered above"),
    })
}

fn answer_log(project: &str, id: &str, lines: Option<usize>, offset: Option<u64>) -> Result<Value> {
    let found = super::find(project, id)?;
    let path = awareness::job_output_path(project, id).map_err(|e| anyhow!(e))?;
    // Asked before reading, so an answer that says the job ended has the last
    // of its output.
    let ended = match &found {
        Found::Running(job) => super::job_ended(project, job),
        _ => true,
    };
    let start = match (offset, lines) {
        (Some(offset), _) => offset,
        (None, Some(n)) if path.exists() => awareness::last_lines_offset(&path, n)?,
        _ => 0,
    };
    let (data, more) = read_chunk(&path, start)?;
    let (running, finished) = match found {
        Found::Running(job) => (Some(job), None),
        Found::Finished(record) => (None, Some(record)),
        Found::DirOnly => (None, None),
    };
    Ok(json!({
        "running": running,
        "finished": finished,
        "kept": path.exists(),
        "start": start,
        "data": job_remote::encode(&data),
        "more": more,
        "ended": ended,
        "result": awareness::read_job_result(project, id).ok().flatten(),
    }))
}

/// Up to [`LOG_CHUNK`] of `path` from byte `start`, and whether there is more.
fn read_chunk(path: &Path, start: u64) -> Result<(Vec<u8>, bool)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), false)),
        Err(e) => return Err(e.into()),
    };
    file.seek(SeekFrom::Start(start))?;
    let mut data = Vec::new();
    file.take(LOG_CHUNK + 1).read_to_end(&mut data)?;
    let more = data.len() as u64 > LOG_CHUNK;
    data.truncate(LOG_CHUNK as usize);
    Ok((data, more))
}
