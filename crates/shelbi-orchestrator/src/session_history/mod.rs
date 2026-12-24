//! Reading the messages of an agent's earlier sessions, whichever harness ran
//! them, from what the harness itself saved.
//!
//! Nothing here calls a model, needs the provider to be reachable or signed
//! in, or writes to a harness's files. A harness Shelbi has no adapter for is
//! reported as such ([`supported`]).
//!
//! ## Which sessions are Shelbi's
//!
//! The user can run their own `claude` or `codex` in a workspace's folder, and
//! those conversations are theirs. A session counts as Shelbi's when
//!
//! - Shelbi holds its id: a workspace's are in its ledger
//!   ([`shelbi_state::agent_sessions`]), the orchestrator's in
//!   `orchestrator-session.json` (Claude) and `codex-thread.json` (Codex); or
//! - it ran in the workspace's folder and its first message is a startup
//!   prompt Shelbi writes ([`worker_prompt`]).
//!
//! [`SessionHistory::latest`] then picks the one a launch ran: the one recorded
//! for its issue, or with none recorded, by runner, issue and time. When more
//! than one could be it, it says so ([`Latest`]) rather than choose.

mod claude;
mod codex;
mod files;
mod opencode;
#[cfg(test)]
pub(crate) mod tests;

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use serde_json::Value;
use shelbi_core::{Error, Host, Project, Result, RunnerKind};

use files::{FileInfo, Files, LocalFiles, RemoteFiles, Tail};

/// How many of a harness's sessions in the folder a listing opens, newest
/// first.
const MAX_OPENED: usize = 50;
/// How many of Codex's threads, which it keeps together for every folder, a
/// listing checks the folder of.
const MAX_PEEKED: usize = 200;
/// How much earlier than its launch was logged a session may say it started:
/// clocks, another machine's above all, don't agree exactly.
const CLOCK_SLACK: Duration = Duration::seconds(5);
const REMOTE_CLOCK_SLACK: Duration = Duration::seconds(120);

/// Whether Shelbi can read the sessions of `runner`.
pub fn supported(runner: RunnerKind) -> bool {
    shelbi_core::conversation_readable(runner)
}

/// Why there is nothing to read for a runner without an adapter.
pub fn unsupported_message(runner: RunnerKind) -> String {
    format!(
        "Shelbi can't read the sessions of {} yet. It reads Claude Code, Codex and OpenCode.",
        crate::switch::runner_name(runner)
    )
}

/// Whose sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Agent {
    Workspace(String),
    Orchestrator,
}

/// One earlier (or running) session of an agent Shelbi launched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PastSession {
    pub runner: RunnerKind,
    /// The harness's own session or thread id.
    pub id: String,
    /// The folder it ran in, on the workspace's machine.
    pub folder: String,
    pub started: DateTime<Utc>,
    pub last_active: Option<DateTime<Utc>>,
    /// The issue it was launched on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// It began with a `/clear` and Shelbi has no record of its id, so nothing
    /// says whose it is: it may go on from Shelbi's session or from the user's own.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub after_clear: bool,
    #[serde(skip)]
    file: Option<FileInfo>,
}

/// What [`SessionHistory::list`] found.
#[derive(Debug, Default, Serialize)]
pub struct Listing {
    /// Newest first.
    pub sessions: Vec<PastSession>,
    /// Conversations in the same folder that Shelbi didn't start.
    pub others: usize,
    /// Runners this agent was launched on that have no adapter.
    pub unsupported: Vec<RunnerKind>,
    /// A harness that couldn't be read, and why.
    pub problems: Vec<String>,
}

/// What [`SessionHistory::latest`] found.
#[derive(Debug)]
pub enum Latest {
    One(PastSession),
    /// Any of these could be it.
    Ambiguous(Vec<PastSession>),
    /// Nothing to read, and why.
    None(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
    Tool,
}

/// One message, in the same shape for every harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Message {
    pub time: Option<DateTime<Utc>>,
    pub role: Role,
    /// What was said. For a tool call, its output when that was asked for.
    pub text: String,
    /// The tool's name, for a tool call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
}

/// Which part of a session to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    /// At most this many messages.
    pub limit: usize,
    /// Leave out this many of the newest first, to look further back.
    pub skip: usize,
    /// Include what tools returned.
    pub tool_output: bool,
}

/// Part of a session's conversation.
#[derive(Debug, Serialize)]
pub struct History {
    pub session: PastSession,
    /// Oldest first.
    pub messages: Vec<Message>,
    /// There are messages before these.
    pub earlier: bool,
    /// Entries in the part read that Shelbi didn't understand and left out.
    pub skipped: usize,
    /// The file's last entry was incomplete: it was being written, or the
    /// harness died writing it.
    pub cut_short: bool,
}

// --- what the adapters produce -----------------------------------------------

/// One thing read from a session.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    Message { time: Option<DateTime<Utc>>, role: Role, text: String },
    ToolCall { time: Option<DateTime<Utc>>, id: String, name: String },
    ToolOutput { id: String, text: String },
}

impl Entry {
    /// Counts toward a [`Range`]'s limit. A tool's output belongs to its call.
    fn is_message(&self) -> bool {
        !matches!(self, Entry::ToolOutput { .. })
    }
}

/// What one line (or row) of a session holds.
#[derive(Debug, Default)]
struct Line {
    entries: Vec<Entry>,
    /// The adapter doesn't know this kind of entry.
    unknown: bool,
}

/// How a session began.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Opening {
    Prompt(String),
    Cleared,
}

/// The start of a session file.
#[derive(Debug, Clone)]
struct Head {
    folder: String,
    started: DateTime<Utc>,
    opening: Opening,
}

/// Read each file's [`Head`] from its first `sizes[0]` bytes, trying again with
/// the next size where that wasn't enough.
fn openings(
    infos: &[&FileInfo],
    sizes: &[u64],
    read: impl Fn(&[&FileInfo], u64) -> Result<Vec<Vec<u8>>>,
    head: fn(&[u8]) -> Option<Head>,
) -> Result<Vec<Option<Head>>> {
    let mut out: Vec<Option<Head>> = vec![None; infos.len()];
    let mut tried = 0;
    for size in sizes {
        let missing: Vec<usize> = (0..infos.len())
            .filter(|i| out[*i].is_none() && infos[*i].size > tried)
            .collect();
        if missing.is_empty() {
            break;
        }
        let some: Vec<&FileInfo> = missing.iter().map(|i| infos[*i]).collect();
        for (i, bytes) in missing.into_iter().zip(read(&some, *size)?) {
            out[i] = head(&bytes);
        }
        tried = *size;
    }
    Ok(out)
}

fn time_of(value: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value.as_str()?).ok().map(|t| t.with_timezone(&Utc))
}

fn millis_of(value: &Value) -> Option<DateTime<Utc>> {
    DateTime::from_timestamp_millis(value.as_i64()?)
}

/// The text of a message's content: a string, or a list of blocks, of which
/// the ones with text count. An image is named, so a message that was only one
/// isn't lost.
fn blocks_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| match block["type"].as_str() {
                Some("image" | "input_image" | "local_image") => Some("[image]"),
                Some("tool_result") => None,
                _ => block["text"].as_str(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Turn entries into messages: each tool call takes its output when that was
/// asked for. An output whose call is further back than what was read has no
/// message to go to.
fn messages(entries: Vec<Entry>, tool_output: bool) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::new();
    let mut calls: std::collections::HashMap<String, usize> = Default::default();
    for entry in entries {
        match entry {
            Entry::Message { time, role, text } => out.push(Message { time, role, text, tool: None }),
            Entry::ToolCall { time, id, name } => {
                calls.insert(id, out.len());
                out.push(Message { time, role: Role::Tool, text: String::new(), tool: Some(name) });
            }
            Entry::ToolOutput { id, text } => {
                if let Some(at) = calls.get(&id).filter(|_| tool_output) {
                    out[*at].text = text;
                }
            }
        }
    }
    out
}

// --- which sessions are Shelbi's ---------------------------------------------

/// Whether `prompt` is one Shelbi starts a workspace's agent with, and the
/// issue it names. A review agent's prompt names none in a fixed place.
fn worker_prompt(prompt: &str) -> Option<Option<String>> {
    const NAMES_ISSUE: [&str; 3] = [
        "\nYou are working on task `",
        "\nYou are running as a review gate for task `",
        "**Resumed.** You are being resumed on task `",
    ];
    // The last one: the issue's own text comes before Shelbi's.
    let task = NAMES_ISSUE
        .iter()
        .filter_map(|phrase| prompt.rfind(phrase).map(|at| at + phrase.len()))
        .max()
        .and_then(|at| prompt[at..].split_once('`'))
        .map(|(task, _)| task.to_string());
    let instructions = prompt.contains("===== BEGIN AGENT INSTRUCTIONS =====")
        && prompt.starts_with("You are the `")
        && prompt.contains("` agent for this Shelbi workspace. ");
    (instructions || task.is_some()).then_some(task)
}

/// Whether `text` is a prompt Shelbi starts one of its agents with, rather than
/// something a user typed.
pub(crate) fn is_startup_prompt(text: &str) -> bool {
    worker_prompt(text).is_some() || orchestrator_prompt(text)
}

/// Whether `prompt` is one Shelbi starts an orchestrator with.
fn orchestrator_prompt(prompt: &str) -> bool {
    prompt.contains("Run the \"Bootstrap on session start\" sequence from your instructions now")
}

/// One time Shelbi launched the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Launch {
    at: DateTime<Utc>,
    /// `None` when the record doesn't say.
    runner: Option<RunnerKind>,
    task: Option<String>,
}

/// `workspace`'s launches in the event log, oldest first. Every launch logs
/// one `message-channel` line, wherever the workspace is.
fn worker_launches(project: &Project, workspace: &str, log: &str) -> Vec<Launch> {
    log.lines()
        .filter_map(|line| {
            let (at, rest) = line.split_once(' ')?;
            let rest = rest.strip_prefix("dispatch ")?;
            let field = |key: &str| rest.split(' ').find_map(|w| w.strip_prefix(key)?.strip_prefix('='));
            if field("status") != Some("message-channel")
                || field("project") != Some(&project.name)
                || field("workspace") != Some(workspace)
            {
                return None;
            }
            let command = field("detail")?.split_once("runner=")?.1;
            Some(Launch {
                at: DateTime::parse_from_rfc3339(at).ok()?.with_timezone(&Utc),
                runner: Some(runner_kind(project, command)),
                task: field("task").map(str::to_string),
            })
        })
        .collect()
}

/// The kind of the runner whose command's file name is `command`: the
/// project's own word on a wrapper, else the name.
fn runner_kind(project: &Project, command: &str) -> RunnerKind {
    project
        .agent_runners
        .values()
        .find(|spec| {
            let name = std::path::Path::new(&spec.command).file_name();
            name.is_some_and(|n| n.to_string_lossy().replace(' ', "_") == command)
        })
        .map(RunnerKind::detect)
        .unwrap_or_else(|| RunnerKind::from_command(command))
}

/// The orchestrator's launches, oldest first, from the session processes that
/// ran it. Only the newest one's runner is known: what the settings name.
fn orchestrator_launches(project: &str) -> Result<Vec<Launch>> {
    let name = format!("{project}/orch");
    let mut launches: Vec<Launch> = shelbi_client::list(&shelbi_state::sessions_dir()?)
        .map_err(|e| Error::Other(format!("Couldn't list Shelbi's sessions: {e}")))?
        .into_iter()
        .filter(|s| s.meta.name == name)
        .filter_map(|s| DateTime::parse_from_rfc3339(&s.meta.launched_at).ok())
        .map(|at| Launch { at: at.with_timezone(&Utc), runner: None, task: None })
        .collect();
    launches.sort_by_key(|l| l.at);
    if let (Some(newest), Ok(choice)) = (launches.last_mut(), crate::switch::current_choice(project)) {
        newest.runner = Some(choice.runner);
    }
    Ok(launches)
}

// --- the reader --------------------------------------------------------------

/// Where the harnesses on a machine keep their files.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Homes {
    /// `CLAUDE_CONFIG_DIR`, or `~/.claude`.
    claude: String,
    /// `CODEX_HOME`, or `~/.codex`.
    codex: String,
}

impl Homes {
    fn new(home: &str, claude: &str, codex: &str) -> Self {
        let or = |set: &str, default: &str| {
            if set.is_empty() { format!("{home}/{default}") } else { set.trim_end_matches('/').to_string() }
        };
        Homes { claude: or(claude, ".claude"), codex: or(codex, ".codex") }
    }

    #[cfg(not(test))]
    fn local() -> Result<Self> {
        let home = shelbi_core::home::home_dir()
            .ok_or_else(|| Error::Other("Shelbi can't tell where your home folder is.".into()))?;
        let var = |key| std::env::var(key).unwrap_or_default();
        Ok(Self::new(&home.to_string_lossy(), &var("CLAUDE_CONFIG_DIR"), &var("CODEX_HOME")))
    }

    /// This crate's tests give their own ([`SessionHistory::at`]) and never
    /// read the developer's.
    #[cfg(test)]
    fn local() -> Result<Self> {
        Err(Error::Other("a test has to say where the harnesses' files are".into()))
    }
}

/// The folder an agent runs in, on its machine.
struct Place {
    files: Box<dyn Files>,
    homes: Homes,
    /// The folder as Shelbi names it, and as the machine resolves it: Codex and
    /// Claude record the resolved one.
    folder: String,
    real_folder: String,
    remote: bool,
}

impl Place {
    fn on(host: &Host, folder: &str) -> Result<Self> {
        if host.is_local() {
            let real = std::fs::canonicalize(folder).map(|p| p.to_string_lossy().into_owned());
            let real = real.unwrap_or_else(|_| folder.to_string());
            return Ok(Place {
                files: Box::new(LocalFiles),
                homes: Homes::local()?,
                folder: folder.to_string(),
                real_folder: real.trim_start_matches(r"\\?\").to_string(),
                remote: false,
            });
        }
        // The agent's pane starts in a login shell, so its settings count.
        const WHERE: &str = r#"cd "$1" 2>/dev/null && d=$(pwd -P) || d=$1
printf 'SHELBI_HARNESS_HOMES\n%s\n%s\n%s\n%s\n' "$HOME" "$CLAUDE_CONFIG_DIR" "$CODEX_HOME" "$d""#;
        let line = format!("exec sh -c {} sh {}", shelbi_agent::shell_escape(WHERE), shelbi_agent::shell_escape(folder));
        let out = crate::git::run_login_shell_script_with_deadline(host, &line, std::time::Duration::from_secs(30))
            .map_err(Error::Io)?;
        let text = String::from_utf8_lossy(&out.stdout);
        let answer: Vec<&str> = text
            .rsplit_once("SHELBI_HARNESS_HOMES\n")
            .map(|(_, rest)| rest.lines().collect())
            .unwrap_or_default();
        let [home, claude, codex, real, ..] = answer[..] else {
            return Err(Error::Other(format!(
                "Couldn't look for the sessions on the other machine: {}",
                shelbi_ssh::describe_failure(host, &out)
            )));
        };
        Ok(Place {
            files: Box::new(RemoteFiles { host: host.clone() }),
            homes: Homes::new(home, claude, codex),
            folder: folder.to_string(),
            real_folder: real.to_string(),
            remote: true,
        })
    }

    fn is_here(&self, folder: &str) -> bool {
        let plain = |s: &str| {
            let s = s.trim_end_matches(['/', '\\']);
            // Windows spells one folder several ways.
            if cfg!(windows) && !self.remote { s.replace('\\', "/").to_lowercase() } else { s.to_string() }
        };
        let folder = plain(folder);
        folder == plain(&self.folder) || folder == plain(&self.real_folder)
    }
}

/// An id Shelbi holds, and the issue the session was launched on.
#[derive(Debug, Clone, PartialEq, Eq)]
struct KnownId {
    runner: RunnerKind,
    id: String,
    task: Option<String>,
    /// The newest launch of `task` on this runner ran this session, on the
    /// machine the agent is on now.
    current: bool,
}

/// Which sessions are being looked for, so that no other's file is opened.
#[derive(Default)]
struct Wanted<'a> {
    runner: Option<RunnerKind>,
    /// Written to at this time or later.
    since: Option<DateTime<Utc>>,
    /// The start of its id.
    id: &'a str,
}

impl Wanted<'_> {
    fn file(&self, id: &str, info: &FileInfo) -> bool {
        id.starts_with(self.id) && self.since.is_none_or(|t| info.modified.is_none_or(|m| m >= t))
    }
}

/// The earlier sessions of one of a project's agents.
pub struct SessionHistory {
    agent: Agent,
    place: Place,
    opencode: Box<dyn opencode::Api>,
    /// Oldest first.
    launches: Vec<Launch>,
    known: Vec<KnownId>,
    /// Other workspaces' agents, and the user, run in this folder too (a
    /// project with No Git works in the user's own).
    shared_folder: bool,
}

impl SessionHistory {
    /// Open the history of `agent`. Reads what Shelbi recorded about its
    /// launches, and for a workspace on another machine asks it where its
    /// harnesses keep their files.
    pub fn open(project: &str, agent: Agent) -> Result<Self> {
        let config = shelbi_state::load_project(project)?;
        let (host, folder, _) = Self::locate(&config, &agent)?;
        let place = Place::on(&host, &folder)?;
        Self::at(&config, agent, place)
    }

    fn locate(project: &Project, agent: &Agent) -> Result<(Host, String, bool)> {
        let Agent::Workspace(name) = agent else {
            let dir = shelbi_state::project_dir(&project.name)?;
            return Ok((Host::Local, dir.to_string_lossy().into_owned(), false));
        };
        let workspace = project
            .workspace(name)
            .ok_or_else(|| Error::Other(format!("`{name}` isn't a workspace in this project.")))?;
        let machine = project
            .machine(&workspace.machine)
            .ok_or_else(|| Error::UnknownMachine(workspace.machine.clone()))?;
        let shared = project.folder_workspace().is_some_and(|w| w.name == *name);
        let folder = if shared {
            machine.work_dir.clone()
        } else {
            crate::workspace::workspace_worktree(machine, workspace)
        };
        Ok((machine.host(), folder.to_string_lossy().into_owned(), shared))
    }

    fn at(project: &Project, agent: Agent, place: Place) -> Result<Self> {
        let (host, _, shared_folder) = Self::locate(project, &agent)?;
        let mut command = project
            .agent_runners
            .values()
            .find(|spec| RunnerKind::detect(spec) == RunnerKind::OpenCode)
            .map_or_else(|| "opencode".to_string(), |spec| spec.command.trim().to_string());
        let mut known = Vec::new();
        let launches = match &agent {
            Agent::Workspace(name) => {
                let ledger = shelbi_state::load_agent_sessions(&project.name, name)?;
                let machine = project.workspace(name).map(|w| &w.machine);
                for (task, session) in ledger.sessions() {
                    let Some(id) = &session.id else { continue };
                    let mut know = |id: String, current| {
                        known.push(KnownId { runner: session.runner, id, task: Some(task.to_string()), current });
                    };
                    if session.runner == RunnerKind::OpenCode {
                        // The ones before the newest, by the name each was given.
                        let mut ids = session.opencode_ids(&project.name, name, task);
                        ids.pop();
                        ids.into_iter().for_each(|id| know(id, false));
                    }
                    know(id.clone(), session.machine.is_none() || session.machine.as_ref() == machine);
                }
                let current = ledger.current_session();
                if let Some(session) = current.filter(|s| s.runner == RunnerKind::OpenCode) {
                    command.clone_from(&session.command);
                }
                let mut launches = worker_launches(project, name, &shelbi_state::read_event_log_retained()?.text());
                if launches.is_empty() {
                    // The event log only goes back so far.
                    launches.extend(current.and_then(|s| {
                        Some(Launch { at: s.launched_at?, runner: Some(s.runner), task: ledger.current.clone() })
                    }));
                }
                launches
            }
            Agent::Orchestrator => {
                for (i, id) in crate::wake::codex_thread_ids(&project.name)?.into_iter().enumerate() {
                    known.push(KnownId { runner: RunnerKind::Codex, id, task: None, current: i == 0 });
                }
                let mut launches = orchestrator_launches(&project.name)?;
                if let Some(session) = shelbi_state::load_orchestrator_session(&project.name)? {
                    if launches.is_empty() {
                        // Its session process is gone, and what that recorded with it.
                        let runner = Some(session.runner);
                        launches.extend(session.launched_at.map(|at| Launch { at, runner, task: None }));
                    }
                    known.extend(session.id.map(|id| KnownId { runner: session.runner, id, task: None, current: true }));
                }
                known.push(KnownId {
                    runner: RunnerKind::OpenCode,
                    id: shelbi_core::opencode_orchestrator_session_id(&project.name),
                    task: None,
                    current: true,
                });
                launches
            }
        };
        let opencode = Box::new(opencode::LiveApi { host, command });
        Ok(SessionHistory { agent, place, opencode, launches, known, shared_folder })
    }

    /// The agent's sessions, newest first. A harness that can't be read is
    /// named in [`Listing::problems`] and doesn't keep the others from being
    /// listed.
    pub fn list(&self) -> Listing {
        self.look(&Wanted::default())
    }

    fn look(&self, wanted: &Wanted) -> Listing {
        let mut listing = Listing::default();
        for launch in &self.launches {
            if let Some(runner) = launch.runner.filter(|r| !supported(*r)) {
                if !listing.unsupported.contains(&runner) {
                    listing.unsupported.push(runner);
                }
            }
        }
        for runner in [RunnerKind::Claude, RunnerKind::Codex, RunnerKind::OpenCode] {
            if wanted.runner.is_some_and(|r| r != runner) {
                continue;
            }
            let found = match runner {
                RunnerKind::Claude => self.claude(wanted, &mut listing.others),
                RunnerKind::Codex => self.codex(wanted, &mut listing.others),
                _ => self.opencode(wanted),
            };
            match found {
                Ok(sessions) => listing.sessions.extend(sessions),
                Err(e) => listing.problems.push(e.to_string()),
            }
        }
        listing.sessions.sort_by(|a, b| b.started.cmp(&a.started).then_with(|| a.id.cmp(&b.id)));
        listing
    }

    fn claude(&self, wanted: &Wanted, others: &mut usize) -> Result<Vec<PastSession>> {
        let files = self.place.files.as_ref();
        let mut infos = claude::files_in(files, &self.place.homes.claude, &[&self.place.folder, &self.place.real_folder])?;
        infos.retain(|info| wanted.file(info.name(), info));
        infos.sort_by_key(|i| std::cmp::Reverse(i.modified));
        infos.truncate(MAX_OPENED);
        let refs: Vec<&FileInfo> = infos.iter().collect();
        let heads = claude::openings(files, &refs)?;
        Ok(infos
            .iter()
            .zip(heads)
            .filter_map(|(info, head)| {
                let id = info.name().strip_suffix(".jsonl")?;
                self.ours(RunnerKind::Claude, id, info, head?, others)
            })
            .collect())
    }

    fn codex(&self, wanted: &Wanted, others: &mut usize) -> Result<Vec<PastSession>> {
        let files = self.place.files.as_ref();
        let known = |id: &str| self.known.iter().any(|k| k.runner == RunnerKind::Codex && k.id == id);
        let rollouts = codex::rollouts(files, &self.place.homes.codex)?;
        // Every known thread, however old, and the newest of the rest.
        let mut rest = 0;
        let mut opened = 0;
        let some: Vec<_> = rollouts
            .into_iter()
            .filter(|(id, _, info)| wanted.file(id, info))
            .filter(|(id, ..)| {
                known(id) || {
                    rest += 1;
                    rest <= MAX_PEEKED
                }
            })
            .collect();
        let refs: Vec<&FileInfo> = some.iter().map(|(_, _, info)| info).collect();
        let here = codex::maybe_in_folder(files, &refs, |cwd| self.place.is_here(cwd))?;
        let some: Vec<_> = some
            .into_iter()
            .zip(here)
            .filter(|((id, ..), here)| {
                (known(id) || *here) && {
                    opened += 1;
                    opened <= MAX_OPENED
                }
            })
            .map(|(thread, _)| thread)
            .collect();
        let refs: Vec<&FileInfo> = some.iter().map(|(_, _, info)| info).collect();
        let heads = codex::openings(files, &refs)?;
        Ok(some
            .iter()
            .zip(heads)
            .filter_map(|((id, _, info), head)| self.ours(RunnerKind::Codex, id, info, head?, others))
            .collect())
    }

    /// The session in `info` when it is Shelbi's; counted in `others` when it
    /// is someone else's.
    fn ours(&self, runner: RunnerKind, id: &str, info: &FileInfo, head: Head, others: &mut usize) -> Option<PastSession> {
        let known = self.known.iter().find(|k| k.runner == runner && k.id == id);
        if known.is_none() && !self.place.is_here(&head.folder) {
            // Another folder whose name Claude writes the same way.
            return None;
        }
        let launch = self.launch_at(runner, head.started);
        let (mut task, mut after_clear) = (known.and_then(|k| k.task.clone()), false);
        let is_ours = known.is_some()
            || match (&head.opening, &self.agent) {
                (Opening::Cleared, _) => {
                    after_clear = true;
                    launch.is_some()
                }
                (Opening::Prompt(prompt), Agent::Orchestrator) => orchestrator_prompt(prompt),
                (Opening::Prompt(prompt), Agent::Workspace(_)) => match worker_prompt(prompt) {
                    None => false,
                    Some(named) => {
                        task = named.or_else(|| launch.and_then(|l| l.task.clone()));
                        !self.shared_folder || launch.is_some_and(|l| l.task == task)
                    }
                },
            };
        if !is_ours {
            *others += 1;
            return None;
        }
        Some(PastSession {
            runner,
            id: id.to_string(),
            folder: head.folder,
            started: head.started,
            last_active: info.modified,
            task,
            after_clear,
            file: Some(info.clone()),
        })
    }

    fn opencode(&self, wanted: &Wanted) -> Result<Vec<PastSession>> {
        // The orchestrator's id is the same whether or not it ever ran on
        // OpenCode, so there the launch has to say it did.
        let ran = match self.agent {
            Agent::Workspace(_) => true,
            Agent::Orchestrator => self.launches.iter().any(|l| l.runner == Some(RunnerKind::OpenCode)),
        };
        let known: Vec<&KnownId> = self
            .known
            .iter()
            .filter(|k| k.runner == RunnerKind::OpenCode && k.id.starts_with(wanted.id))
            .collect();
        if !ran || known.is_empty() {
            return Ok(Vec::new());
        }
        let listed = opencode::sessions(self.opencode.as_ref(), &self.place.real_folder)?;
        Ok(listed
            .into_iter()
            .filter_map(|s| {
                let known = known.iter().find(|k| k.id == s.id)?;
                Some(PastSession {
                    runner: RunnerKind::OpenCode,
                    id: s.id,
                    folder: s.folder,
                    started: s.started?,
                    last_active: s.updated,
                    task: known.task.clone(),
                    after_clear: false,
                    file: None,
                })
            })
            .collect())
    }

    fn slack(&self) -> Duration {
        if self.place.remote { REMOTE_CLOCK_SLACK } else { CLOCK_SLACK }
    }

    /// The launch a session that began at `started` belongs to: the newest one
    /// before it, when that was on `runner`.
    fn launch_at(&self, runner: RunnerKind, started: DateTime<Utc>) -> Option<&Launch> {
        self.launches
            .iter()
            .rfind(|l| l.at - self.slack() <= started)
            .filter(|l| l.runner.is_none_or(|r| r == runner))
    }

    /// The session of the agent's newest launch.
    pub fn latest(&self) -> Latest {
        let launch = self.launches.last();
        if let Some(runner) = launch.and_then(|l| l.runner).filter(|r| !supported(*r)) {
            return Latest::None(unsupported_message(runner));
        }
        // Shelbi named it, or wrote its id down.
        let known = launch.and_then(|launch| {
            self.known.iter().find(|k| {
                k.current && launch.runner == Some(k.runner) && (launch.task.is_none() || k.task == launch.task)
            })
        });
        let listing = self.look(&match (launch, known) {
            (_, Some(known)) => Wanted { runner: Some(known.runner), since: None, id: &known.id },
            // Begun by the launch, or gone on with after it: written to since,
            // either way.
            (Some(launch), None) => Wanted { runner: launch.runner, since: Some(launch.at - self.slack()), id: "" },
            (None, None) => Wanted::default(),
        });
        let trouble = |none: String| {
            Latest::None(if listing.problems.is_empty() { none } else { format!("{none} {}", listing.problems.join(" ")) })
        };
        let Some(launch) = launch else {
            return match <[PastSession; 1]>::try_from(listing.sessions) {
                Ok([only]) if !only.after_clear => Latest::One(only),
                Ok([only]) => Latest::Ambiguous(vec![only]),
                Err(none) if none.is_empty() => trouble("Shelbi has no session on record here.".into()),
                Err(many) => Latest::Ambiguous(many),
            };
        };
        let candidates: Vec<&PastSession> = listing.sessions.iter().collect();
        let begun = |s: &&&PastSession| s.started >= launch.at - self.slack();
        if let Some(known) = known {
            let Some(session) = candidates.iter().find(|s| s.id == known.id) else {
                return trouble(format!("Shelbi found no saved conversation for session {}.", known.id));
            };
            // A `/clear` moves Claude to another id. The orchestrator's is put
            // down at once, a worker's only at its next launch.
            if known.runner != RunnerKind::Claude || self.agent == Agent::Orchestrator {
                return Latest::One((*session).clone());
            }
            let since = self.look(&Wanted { runner: launch.runner, since: Some(launch.at - self.slack()), id: "" });
            let cleared = since.sessions.iter().filter(|s| s.after_clear && s.started > session.started);
            let mut fits: Vec<PastSession> = cleared.filter(|s| begun(&s)).cloned().collect();
            if fits.is_empty() {
                return Latest::One((*session).clone());
            }
            fits.push((*session).clone());
            return Latest::Ambiguous(fits);
        }
        let same_issue = |s: &&&PastSession| s.after_clear || launch.task.is_none() || s.task == launch.task;
        let mut fits: Vec<&PastSession> = candidates.iter().filter(begun).filter(same_issue).copied().collect();
        if !fits.iter().any(|s| !s.after_clear) {
            // The launch went on with an earlier conversation.
            let resumed = |s: &&&PastSession| {
                !s.after_clear && s.last_active.is_some_and(|t| t >= launch.at - self.slack())
            };
            fits.extend(candidates.iter().filter(|s| !begun(s)).filter(same_issue).filter(resumed));
        }
        match fits[..] {
            [] => trouble("Shelbi found no saved session for the last launch.".into()),
            [only] if !only.after_clear => Latest::One(only.clone()),
            _ => Latest::Ambiguous(fits.into_iter().cloned().collect()),
        }
    }

    /// The session `selector` names among the agent's: an id, or the start of
    /// one.
    pub fn find(&self, selector: &str) -> Result<PastSession> {
        let listing = self.look(&Wanted { id: selector, ..Wanted::default() });
        let mut fits = listing.sessions;
        if let Some(exact) = fits.iter().position(|s| s.id == selector) {
            return Ok(fits.swap_remove(exact));
        }
        match fits.len() {
            1 => Ok(fits.remove(0)),
            0 => {
                let mut why = format!("No session of Shelbi's here has an id starting with `{selector}`.");
                for problem in listing.problems {
                    why = format!("{why} {problem}");
                }
                Err(Error::Other(why))
            }
            n => Err(Error::Other(format!("{n} sessions have an id starting with `{selector}`. Give more of it."))),
        }
    }

    /// Part of `session`'s conversation, counted from its end. Costs what is
    /// returned, not what the session holds.
    pub fn read(&self, session: &PastSession, range: Range) -> Result<History> {
        // One more, to know whether there are any before.
        let want = range.limit.saturating_add(range.skip).saturating_add(1);
        let files = self.place.files.as_ref();
        let Tail { entries, skipped, cut_short } = match (&session.file, session.runner) {
            (Some(file), RunnerKind::Claude) => files::last_entries(files, file, want, claude::parse)?,
            (Some(file), RunnerKind::Codex) => files::last_entries(files, file, want, codex::parse)?,
            (_, RunnerKind::OpenCode) => opencode::last_entries(self.opencode.as_ref(), &session.id, want)?,
            (_, runner) => return Err(Error::Other(unsupported_message(runner))),
        };
        let mut messages = messages(entries, range.tool_output);
        messages.truncate(messages.len().saturating_sub(range.skip));
        let earlier = messages.len() > range.limit;
        messages.drain(..messages.len().saturating_sub(range.limit));
        Ok(History { session: session.clone(), messages, earlier, skipped, cut_short })
    }
}
