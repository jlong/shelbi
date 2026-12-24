//! Which of Codex's threads a worker is in, so a relaunch can bring it back
//! (`codex resume <id>`; `docs:Plans/llm-session-resume.md`).
//!
//! Codex names its own threads and takes no id at launch. Two things say which
//! one a pane is in:
//!
//! - Codex saves each thread as a "rollout" under `$CODEX_HOME/sessions`, within
//!   about a second of its first prompt. The pane's is the one begun since the
//!   launch, in the worker's folder, by an interactive Codex, whose first
//!   message is the startup prompt Shelbi launched it with. That leaves out a
//!   `codex` the user runs in the same folder. The poller looks for it after a
//!   launch ([`maybe_capture`]), and a relaunch looks once more
//!   ([`plan_resume`]).
//! - Codex gives every command it runs its thread's id (`CODEX_THREAD_ID`), so
//!   any `shelbi` command the agent runs writes it down ([`report_thread`])
//!   where Claude's SessionStart hook does. Only this follows a `/new`. A
//!   `codex exec` the agent runs has an id of its own, so a report counts only
//!   for a thread that is an interactive one in the worker's folder.
//!
//! The rollouts are read as they are, not through `codex app-server`, which
//! writes to `CODEX_HOME` just by starting. The layout isn't documented: this
//! was written against 0.174 to 0.180. `session_history/codex.rs` reads whole
//! conversations from the same files, on the hub: a change of format is for both.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde_json::Value;
use shelbi_core::{Error, Host, Machine, Project, Result, RunnerKind, WorkspaceSpec};
use shelbi_state::{AgentSession, ResumeReason};

use super::session_plan::{left_behind, Conversation, Ran, Slot, AGENT_SESSION_REL};
use super::WORKTREE_STARTUP_PROMPT_REL;

/// The source a `shelbi` command run by Codex gives in [`AGENT_SESSION_REL`].
pub(super) const REPORT_SOURCE: &str = "codex";

/// How long after a launch every poll looks for its thread, how often one does
/// after that (the agent may be waiting at a question of Codex's, with nothing
/// saved yet), and when they stop.
const EAGER: Duration = Duration::from_secs(60);
const PATIENT: Duration = Duration::from_secs(30);
const GIVE_UP: Duration = Duration::from_secs(60 * 60);

/// Upper bound on one [`LOOK`], from a relaunch and from a poll.
const RELAUNCH_DEADLINE: Duration = Duration::from_secs(60);
const POLL_DEADLINE: Duration = Duration::from_secs(20);

/// How much a launch's time and its thread's may differ beyond what the look
/// itself took.
const CLOCK_SLACK: chrono::Duration = chrono::Duration::seconds(2);

/// Prints the machine's time and the real name of the agent's folder `$2`; what
/// was reported in `$1`; and the first line and the first user message of the
/// rollouts of that thread, of thread `$4`, and with a startup prompt `$3` of
/// every thread in a folder of that name written to since, and that prompt. The
/// last line says it got to the end.
///
/// `$5` is a double quote. There is no backslash and no single quote in here,
/// which not every login shell passes on the same way.
const LOOK: &str = r#"export LC_ALL=C
q=$5
kept="${CODEX_HOME:-$HOME/.codex}/sessions"
here=$(cd "$2" 2>/dev/null && pwd -P)
echo "shelbi-here $(date +%s) $here"
text() {
  case $1 in
    *.zst) zstd -dc "$1" 2>/dev/null ;;
    *) cat "$1" 2>/dev/null ;;
  esac
}
show() {
  [ -f "$1" ] || return 0
  meta=$(text "$1" | head -n 1)
  case $meta in *"$2"*) ;; *) return 0 ;; esac
  printf %s "shelbi-thread $meta"
  echo
  said=$(text "$1" | grep -m 1 -e "${q}user_message$q" -e "${q}UserMessage$q")
  printf %s "shelbi-said $said"
  echo
}
ran=
if [ -f "$1" ]; then
  line=$(head -n 1 "$1")
  ran=${line%% *}
  echo "shelbi-ran $line"
fi
for id in "$ran" "$4"; do
  [ -n "$id" ] || continue
  for file in "$kept"/*/*/*/rollout-*-"$id".jsonl*; do show "$file" ""; done
done
if [ -n "$3" ] && [ -f "$3" ]; then
  find "$kept" -type f -name "rollout-*.jsonl*" -newer "$3" 2>/dev/null |
    while IFS= read -r file; do show "$file" "${here##*/}$q"; done
  echo shelbi-prompt
  cat "$3"
  echo
fi
echo shelbi-asked"#;

/// Where a worker's agent runs, and where to look for its thread.
#[derive(Clone, Copy)]
struct Place<'a> {
    host: &'a Host,
    /// The workspace's own directory, where a thread is reported.
    dir: &'a Path,
    /// The folder the agent runs in, where its startup prompt is.
    cwd: &'a Path,
}

/// One saved thread.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Thread {
    id: String,
    /// It is an interactive session in the worker's folder, not a `codex exec`,
    /// one of Codex's own sub-agents, or one from somewhere else.
    in_place: bool,
    began: Option<DateTime<Utc>>,
    /// The first message, once it has one.
    said: Option<String>,
}

/// What [`LOOK`] found.
#[derive(Debug, Default)]
struct Found {
    ran: Option<Ran>,
    threads: Vec<Thread>,
    /// The prompt the pane was launched with.
    prompt: Option<String>,
    /// The machine's clock.
    now: Option<DateTime<Utc>>,
}

impl Found {
    fn thread(&self, id: &str) -> Option<&Thread> {
        self.threads.iter().find(|t| t.id == id)
    }

    /// The thread a command in `task`'s pane said it ran in.
    fn reported(&self, task: &str) -> Option<&Thread> {
        let ran = self.ran.as_ref().filter(|ran| ran.source == REPORT_SOURCE && ran.task == task)?;
        self.thread(&ran.id).filter(|t| t.in_place)
    }

    /// The thread the launch at `launched` began. The oldest one, as a fork of
    /// it starts with the same prompt.
    ///
    /// The two clocks may disagree, so its age is what's compared: how long ago
    /// the launch was, asked after the look, is never less than it was when the
    /// machine gave its time.
    fn launched(&self, launched: DateTime<Utc>) -> Option<&Thread> {
        let prompt = self.prompt.as_deref().map(str::trim).filter(|p| !p.is_empty())?;
        let since = self.now? - (Utc::now() - launched) - CLOCK_SLACK;
        self.threads
            .iter()
            .filter(|t| t.in_place && t.began.is_some_and(|began| began >= since))
            .filter(|t| t.said.as_deref().is_some_and(|said| said.trim() == prompt))
            .min_by_key(|t| t.began)
    }
}

/// Run [`LOOK`] at `place`, under the login shell the pane runs under, so both
/// see the same `CODEX_HOME`: for the thread reported there, for `id`, and with
/// `for_launch` for the one its last launch began.
fn look(place: Place<'_>, id: Option<&str>, for_launch: bool, deadline: Duration) -> Result<Found> {
    let quoted = |s: &str| shelbi_agent::shell_escape(s);
    let path = |p: PathBuf| quoted(&p.to_string_lossy());
    let script = format!(
        "exec sh -c {} sh {} {} {} {} {}",
        quoted(LOOK),
        path(place.dir.join(AGENT_SESSION_REL)),
        path(place.cwd.to_path_buf()),
        if for_launch { path(place.cwd.join(WORKTREE_STARTUP_PROMPT_REL)) } else { quoted("") },
        quoted(id.unwrap_or_default()),
        quoted("\""),
    );
    let failed = |why: String| Error::Other(format!("couldn't look for the session's saved conversation: {why}"));
    let out = crate::git::run_login_shell_script_with_deadline(place.host, &script, deadline)
        .map_err(|e| failed(e.to_string()))?;
    let real = place.host.is_local().then(|| shelbi_core::platform::canonicalize(place.cwd).ok()).flatten();
    parse(&String::from_utf8_lossy(&out.stdout), &[Some(place.cwd), real.as_deref()])
        .ok_or_else(|| failed(shelbi_ssh::describe_failure(place.host, &out)))
}

/// Read [`LOOK`]'s output; `None` when it didn't get to the end. `folders` are
/// further names of the agent's folder.
fn parse(text: &str, folders: &[Option<&Path>]) -> Option<Found> {
    let (text, _) = text.rsplit_once("shelbi-asked")?;
    let (lines, prompt) = match text.split_once("\nshelbi-prompt\n") {
        Some((lines, prompt)) => (lines, Some(prompt.to_string())),
        None => (text, None),
    };
    let mut found = Found { prompt, ..Found::default() };
    let mut folders: Vec<String> = folders.iter().flatten().map(|f| f.to_string_lossy().into_owned()).collect();
    // The thread the last line was about, if that line could be read. A login
    // shell may print lines of its own.
    let mut told = false;
    for line in lines.lines() {
        if let Some((now, here)) = line.strip_prefix("shelbi-here ").and_then(|l| l.split_once(' ')) {
            found.now = now.parse().ok().and_then(|secs| DateTime::from_timestamp(secs, 0));
            folders.push(here.to_string());
        } else if let Some(ran) = line.strip_prefix("shelbi-ran ") {
            found.ran = Ran::parse(ran);
        } else if let Some(meta) = line.strip_prefix("shelbi-thread ") {
            let thread = thread(meta, &folders);
            told = thread.is_some();
            found.threads.extend(thread);
        } else if let Some(said) = line.strip_prefix("shelbi-said ") {
            if let Some(thread) = found.threads.last_mut().filter(|_| told) {
                thread.said = said_in(said);
            }
        }
    }
    Some(found)
}

/// A thread from its rollout's first line, `session_meta`.
fn thread(meta: &str, folders: &[String]) -> Option<Thread> {
    let row: Value = serde_json::from_str(meta).ok()?;
    let meta = &row["payload"];
    let id = meta["id"].as_str().filter(|id| shelbi_state::is_session_uuid(id))?;
    let cwd = meta["cwd"].as_str()?;
    Some(Thread {
        id: id.to_string(),
        in_place: meta["source"] == "cli" && folders.iter().any(|f| same_folder(f, cwd)),
        began: DateTime::parse_from_rfc3339(meta["timestamp"].as_str().unwrap_or_default())
            .ok()
            .map(|t| t.with_timezone(&Utc)),
        said: None,
    })
}

/// The text of a user message's line: an event of its own in the older of
/// Codex's two forms, a completed item in the newer one.
fn said_in(line: &str) -> Option<String> {
    let row: Value = serde_json::from_str(line).ok()?;
    let what = &row["payload"];
    if what["type"] == "user_message" {
        return what["message"].as_str().map(str::to_string);
    }
    let blocks = what["item"]["content"].as_array().filter(|_| what["item"]["type"] == "UserMessage")?;
    let texts: Vec<_> = blocks.iter().filter_map(|b| b["text"].as_str()).collect();
    Some(texts.join("\n"))
}

fn same_folder(a: &str, b: &str) -> bool {
    let plain = |s: &str| {
        let s = s.trim_end_matches(['/', '\\']);
        // Windows spells one folder several ways.
        if cfg!(windows) { s.trim_start_matches(r"\\?\").replace('\\', "/").to_lowercase() } else { s.to_string() }
    };
    !a.is_empty() && plain(a) == plain(b)
}

/// Whether `said` is a prompt Shelbi starts an agent on `task` with, so that
/// thread needs only a note when it comes back.
fn starts_task(said: &str, task: &str) -> bool {
    ["You are working on task", "You are running as a review gate for task", "You are being resumed on task"]
        .iter()
        .any(|phrase| said.contains(&format!("{phrase} `{task}`")))
}

/// Decide how `slot`'s task comes back on Codex: in its own thread, or, when
/// Shelbi never learned which that is, in a new one. An error means the host
/// couldn't be asked.
pub(super) fn plan_resume(slot: &Slot<'_>, why: ResumeReason) -> Result<Conversation> {
    let mut ledger = shelbi_state::load_agent_sessions(slot.project, &slot.workspace.name)?;
    let newest = ledger.current.as_deref() == Some(slot.task);
    let session = match why {
        // Back from a runner that didn't start.
        ResumeReason::Switch => ledger.session_mut(slot.task, RunnerKind::Codex).cloned(),
        _ => ledger.tasks.remove(slot.task),
    };
    let Some(session) = session else { return Ok(Conversation::Lost("no-id")) };
    if let Some(why) = left_behind(&session, RunnerKind::Codex, slot.workspace) {
        return Ok(Conversation::Lost(why));
    }

    // The prompt on disk is the last launch's.
    let for_launch = session.id.is_none() && newest;
    if session.id.is_none() && !newest {
        return Ok(Conversation::Lost("no-id"));
    }
    let place = Place { host: slot.host, dir: slot.dir, cwd: slot.cwd };
    let found = look(place, session.id.as_deref(), for_launch, RELAUNCH_DEADLINE)?;
    let Some(id) = learned(&found, slot.task, &session).or(session.id.as_deref()) else {
        return Ok(Conversation::Lost("no-id"));
    };
    let Some(thread) = found.thread(id) else {
        return Ok(Conversation::Lost("transcript-missing"));
    };
    if session.id.as_deref() != Some(id) {
        shelbi_state::capture_agent_session(slot.project, &slot.workspace.name, slot.task, &session, id)?;
    }
    let prompted = thread.said.as_deref().is_some_and(|said| starts_task(said, slot.task));
    Ok(Conversation::Resume { why, prompted })
}

/// The thread `found` shows `session` to be in, when it says.
fn learned<'a>(found: &'a Found, task: &str, session: &AgentSession) -> Option<&'a str> {
    let launched = || found.launched(session.launched_at.filter(|_| session.id.is_none())?);
    found.reported(task).or_else(launched).map(|t| t.id.as_str())
}

/// Put down the thread `ran` reports for its own task, before another launch on
/// the slot replaces the report. It is looked at first, since a report can be a
/// `codex exec`'s.
pub(super) fn adopt_report(project: &str, workspace: &WorkspaceSpec, host: &Host, cwd: &Path, ran: &Ran) -> Result<()> {
    let mut ledger = shelbi_state::load_agent_sessions(project, &workspace.name)?;
    let session = ledger.session_mut(&ran.task, RunnerKind::Codex);
    let Some(session) = session.filter(|s| s.id.as_ref() != Some(&ran.id)) else { return Ok(()) };
    if session.machine.as_ref() != Some(&workspace.machine) {
        return Ok(());
    }
    let found = look(Place { host, dir: cwd, cwd }, Some(&ran.id), false, RELAUNCH_DEADLINE)?;
    if found.thread(&ran.id).is_some_and(|t| t.in_place) {
        shelbi_state::capture_agent_session(project, &workspace.name, &ran.task, session, &ran.id)?;
    }
    Ok(())
}

/// Put down the thread `workspace`'s Codex is in now, when the ledger has none
/// for its launch yet or the agent has reported another since (a `/new`).
pub(super) fn note_live(project: &str, workspace: &WorkspaceSpec, host: &Host, dir: &Path, cwd: &Path) -> Result<()> {
    let ledger = shelbi_state::load_agent_sessions(project, &workspace.name)?;
    let session = ledger
        .current_session()
        .filter(|s| s.runner == RunnerKind::Codex && s.machine.as_ref() == Some(&workspace.machine));
    let (Some(task), Some(session)) = (ledger.current.as_deref(), session) else { return Ok(()) };
    let found = look(Place { host, dir, cwd }, session.id.as_deref(), session.id.is_none(), RELAUNCH_DEADLINE)?;
    if let Some(id) = learned(&found, task, session).filter(|id| session.id.as_deref() != Some(*id)) {
        shelbi_state::capture_agent_session(project, &workspace.name, task, session, id)?;
    }
    Ok(())
}

/// The last look for a launch's thread: which launch, and when.
pub(crate) type LastLook = Option<(DateTime<Utc>, Instant)>;

/// Whether to look again for the thread of a launch `age` ago.
fn due(age: Duration, last: Option<Duration>) -> bool {
    age < GIVE_UP && (age < EAGER || last.is_none_or(|ago| ago >= PATIENT))
}

/// Find out which thread `workspace`'s Codex is in, if it isn't known yet. Run on
/// every poll that heard from the machine; it reads only the ledger when there is
/// nothing to find.
pub(crate) fn maybe_capture(project: &Project, workspace: &WorkspaceSpec, machine: &Machine, last: &mut LastLook) {
    let Ok(ledger) = shelbi_state::load_agent_sessions(&project.name, &workspace.name) else { return };
    let session = ledger
        .current_session()
        .filter(|s| s.runner == RunnerKind::Codex && s.id.is_none() && s.machine.as_ref() == Some(&machine.name));
    let (Some(task), Some(session)) = (ledger.current.as_deref(), session) else { return };
    let (Some(launched), Some(cwd)) = (session.launched_at, session.cwd.as_deref()) else { return };
    let age = (Utc::now() - launched).to_std().unwrap_or_default();
    if !due(age, last.filter(|(of, _)| *of == launched).map(|(_, at)| at.elapsed())) {
        return;
    }
    if shelbi_state::ensure_daemon_matches_for_mutation().is_err() {
        return;
    }
    let dir = shelbi_core::pool::workspace_dir(project, machine, workspace);
    let place = Place { host: &machine.host(), dir: dir.own().path(), cwd: Path::new(cwd) };
    let captured = look(place, None, true, POLL_DEADLINE).and_then(|found| match learned(&found, task, session) {
        Some(id) => shelbi_state::capture_agent_session(&project.name, &workspace.name, task, session, id),
        None => Ok(false),
    });
    *last = Some((launched, Instant::now()));
    match captured {
        Ok(true) => tracing::info!(workspace = %workspace.name, task, "found the Codex thread the worker is in"),
        Ok(false) => {}
        Err(error) => tracing::debug!(workspace = %workspace.name, task, %error, "looking for the Codex thread failed"),
    }
}

/// Write down which Codex thread this command runs in, for the hub to read back
/// ([`AGENT_SESSION_REL`]). Nothing happens outside a worker's Codex. Best-effort:
/// the command itself goes on either way.
pub fn report_thread() {
    let var = |key: &str| std::env::var(key).ok();
    let Some(thread) = var("CODEX_THREAD_ID") else { return };
    let own = var(super::WORKSPACE_DIR_ENV).filter(|dir| !dir.is_empty()).map(PathBuf::from);
    if let (Some(worker), Ok(cwd)) = (shelbi_state::WorkerEnv::current(), std::env::current_dir()) {
        if let Err(error) = report_thread_in(&thread, &worker, own, &cwd) {
            tracing::debug!(%error, "reporting the Codex thread failed");
        }
    }
}

fn report_thread_in(thread: &str, worker: &shelbi_state::WorkerEnv, own: Option<PathBuf>, cwd: &Path) -> Result<()> {
    let is_own = |dir: &&Path| {
        dir.file_name().is_some_and(|name| name == worker.workspace.as_str())
            && dir.parent().is_some_and(|wt| wt.ends_with(".shelbi/wt"))
    };
    let own = own.or_else(|| cwd.ancestors().find(is_own).map(Path::to_path_buf));
    let (Some(own), Some(task)) = (own, worker.task.as_deref()) else { return Ok(()) };
    if !shelbi_state::is_session_uuid(thread) || task.contains(char::is_whitespace) {
        return Ok(());
    }
    let path = own.join(AGENT_SESSION_REL);
    let line = format!("{thread} {REPORT_SOURCE} {task} -\n");
    let before = std::fs::read_to_string(&path).unwrap_or_default();
    // Claude's own report stands: this is a Codex that Claude ran.
    let claudes = before.split_whitespace().nth(1).is_some_and(|source| source != REPORT_SOURCE);
    if claudes || before == line {
        return Ok(());
    }
    shelbi_state::atomic_write(&path, line.as_bytes())
}

#[cfg(test)]
#[path = "codex_session_tests.rs"]
mod tests;
