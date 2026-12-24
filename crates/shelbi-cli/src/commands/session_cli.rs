//! `shelbi session …` — the debug surface over the remove-tmux session
//! backend.
//!
//! These subcommands drive `shelbi-session` processes directly through
//! `shelbi-client`, with no tmux and no orchestrator in the loop:
//!
//! - `ls` — enumerate sessions under `~/.shelbi/sessions` with name, short-id,
//!   state (live/dead), size, task, a split pane's kind, and launch time.
//! - `new` — spawn a detached session running a command.
//! - `kill` — signal a session's child process group.
//! - `send` — deliver text (optionally with a trailing Enter) to a session's
//!   PTY, via a bracketed paste.
//! - `key` — press named keys (Escape, Enter, the arrows, Tab, C-c, ...) in a
//!   session, as the raw bytes a terminal sends for them: how a modal dialog
//!   that only a keypress clears is closed from outside the pane.
//! - `snapshot` — print a session's visible screen as text.
//! - `history` — list an agent's earlier conversations, or print one (see
//!   [`super::session_history_cli`]).
//! - `attach` — a rendered, full-screen, single-session client (see
//!   [`super::session_attach`]).
//!
//! It is a *debug* surface: nothing in the product routes through it yet (the
//! tmux backend stays the default until the remove-tmux cutover). The session
//! selector accepts a short-id, a full session name, a workspace (the last
//! path segment of a name), or any unambiguous prefix/substring of either;
//! when `--project` is set it breaks ties toward that project's sessions.
//!
//! `key` and `snapshot` also reach a workspace on another machine: when the
//! selector names a workspace the project config places on an SSH machine,
//! they address its agent session through that machine's relay, as the
//! orchestrator's own sends do.

use std::path::PathBuf;

use anyhow::{anyhow, bail, Result};
use clap::Subcommand;
use shelbi_client::DiscoveredSession;
use shelbi_core::Host;
use shelbi_orchestrator::session_backend::{backend, Key, SessionBackend, SessionTarget};
use shelbi_proto::capability;
use shelbi_session::SpawnSpec;

use super::session_attach;

/// Subcommands of `shelbi session`.
#[derive(Debug, Subcommand)]
pub enum SessionCmd {
    /// List sessions: name, short-id, state, size, task, pane kind, launch
    /// time.
    Ls,
    /// Spawn a detached session running a command (everything after `--`).
    New {
        /// Readable session name recorded in `meta.json`.
        #[arg(long)]
        name: String,
        /// Working directory for the child (default: the current directory).
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Initial screen width in columns.
        #[arg(long, default_value_t = 80)]
        cols: u16,
        /// Initial screen height in rows.
        #[arg(long, default_value_t = 24)]
        rows: u16,
        /// Task id this session serves, if any.
        #[arg(long)]
        task: Option<String>,
        /// Keep the full raw output log (off by default).
        #[arg(long = "raw-log")]
        raw_log: bool,
        /// A variable the child gets on top of the login environment, as
        /// `KEY=VALUE`. Repeatable.
        #[arg(long = "env", value_parser = shelbi_session::parse_env_arg)]
        env: Vec<(String, String)>,
        /// The child program and its arguments — everything after `--`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        command: Vec<String>,
    },
    /// Kill a session (signal its child's process group).
    Kill {
        /// Session selector (short-id, name, workspace, or unambiguous prefix).
        session: String,
        /// Signal number to send (default: the session's graceful default).
        #[arg(long)]
        signal: Option<i32>,
    },
    /// Send text to a session's PTY, delivered as a bracketed paste.
    Send {
        /// Session selector (short-id, name, workspace, or unambiguous prefix).
        session: String,
        /// The text to deliver.
        text: String,
        /// Also send a carriage return after the text (submit the line).
        #[arg(long)]
        enter: bool,
    },
    /// Press named keys in a session, in order, as raw keypresses (no paste).
    /// Closes a dialog only a keypress clears, e.g. `key <workspace> Escape`.
    Key {
        /// Session selector (short-id, name, workspace, or unambiguous prefix).
        /// A workspace on a remote machine is reached through its relay.
        session: String,
        /// Keys to press: Escape, Enter, Up, Down, Left, Right, Tab, BTab,
        /// Space, BSpace, C-c (case-insensitive; Esc, Return, Ctrl-C also work).
        #[arg(required = true, value_parser = parse_key)]
        keys: Vec<Key>,
    },
    /// Print a session's visible screen as text (optionally with history).
    Snapshot {
        /// Session selector (short-id, name, workspace, or unambiguous prefix).
        session: String,
        /// Include this many lines of scrollback above the visible screen.
        #[arg(long)]
        history: Option<u32>,
    },
    /// Record everything that passes through a session's PTY (output, input,
    /// resizes, client attaches) to `~/.shelbi/captures/<id>.cap`, to find a
    /// rendering glitch afterwards with `capture-show`. Off by default; once on
    /// it records until `--off`, starting within a second. On Windows it also
    /// checks the session's screen against conhost's and records where they
    /// differ. It records what is typed into the session too.
    Capture {
        /// Session selector (short-id, name, workspace, or unambiguous prefix).
        #[arg(required_unless_present = "all")]
        session: Option<String>,
        /// Every session on this machine, running or started later.
        #[arg(long, conflicts_with = "session")]
        all: bool,
        /// Stop recording.
        #[arg(long)]
        off: bool,
    },
    /// Replay a capture to a moment: the session's screen then, what passed
    /// through the PTY just before, and every divergence the capture found.
    CaptureShow {
        /// A capture file, or a session selector (its capture).
        capture: String,
        /// The moment: a local time `HH:MM:SS[.fff]` on the capture's day, or
        /// an RFC 3339 time. Without it, only the findings are listed.
        #[arg(long)]
        at: Option<String>,
        /// How much to list before `--at`, in milliseconds.
        #[arg(long, default_value_t = 2000)]
        window: u64,
        /// Also check that a client attaching at any point of the capture would
        /// have stayed in step with the session (its attach replay carries all
        /// the state later output relies on).
        #[arg(long)]
        check_replay: bool,
    },
    /// List the conversations a workspace's agent or the orchestrator has had,
    /// or print one, from what the harness (Claude Code, Codex, OpenCode)
    /// saved. Only sessions Shelbi started are shown. Calls no model and
    /// changes nothing, so it works while the provider is out of usage.
    History(super::session_history_cli::HistoryArgs),
}

/// Dispatch a `shelbi session` subcommand.
pub fn run(project: Option<String>, cmd: SessionCmd) -> Result<()> {
    match cmd {
        SessionCmd::Ls => ls(),
        SessionCmd::New {
            name,
            cwd,
            cols,
            rows,
            task,
            raw_log,
            env,
            command,
        } => new(NewSession { name, cwd, cols, rows, task, raw_log, env, command }),
        SessionCmd::Kill { session, signal } => kill(project.as_deref(), &session, signal),
        SessionCmd::Send {
            session,
            text,
            enter,
        } => send(project.as_deref(), &session, &text, enter),
        SessionCmd::Key { session, keys } => key(project.as_deref(), &session, &keys),
        SessionCmd::Snapshot { session, history } => {
            snapshot(project.as_deref(), &session, history)
        }
        SessionCmd::Capture { session, all, off } => {
            capture(project.as_deref(), session.as_deref(), all, off)
        }
        SessionCmd::CaptureShow {
            capture,
            at,
            window,
            check_replay,
        } => capture_show(
            project.as_deref(),
            &capture,
            at.as_deref(),
            window,
            check_replay,
        ),
        SessionCmd::History(args) => super::session_history_cli::run(project, args),
    }
}

/// `shelbi attach <workspace>` — attach a rendered, full-screen client to a
/// workspace's session. Detach with `detach_key` (default Ctrl+]); the terminal
/// is restored on exit. The workspace name resolves to its session the same way
/// any session selector does.
pub fn attach_workspace(
    project: Option<String>,
    workspace: String,
    detach_key: String,
) -> Result<()> {
    attach(project.as_deref(), &workspace, &detach_key)
}

/// Enumerate the sessions on disk.
fn discover() -> Result<Vec<DiscoveredSession>> {
    let root = shelbi_state::sessions_dir().map_err(|e| anyhow!(e))?;
    shelbi_client::list(&root).map_err(|e| anyhow!("listing sessions: {e}"))
}

// --- ls --------------------------------------------------------------------

fn ls() -> Result<()> {
    let mut sessions = discover()?;
    if sessions.is_empty() {
        println!("no sessions");
        return Ok(());
    }
    sessions.sort_by(|a, b| a.meta.name.cmp(&b.meta.name).then(a.short_id.cmp(&b.short_id)));

    let mut rows: Vec<[String; 7]> = vec![[
        "NAME".into(),
        "ID".into(),
        "STATE".into(),
        "SIZE".into(),
        "TASK".into(),
        "KIND".into(),
        "LAUNCHED".into(),
    ]];
    for s in &sessions {
        let state = if s.alive {
            "live".to_string()
        } else {
            dead_state(s)
        };
        let size = if s.alive {
            live_size(s).unwrap_or_else(|| "?".into())
        } else {
            "-".into()
        };
        let task = s.meta.task.clone().unwrap_or_else(|| "-".into());
        rows.push([
            s.meta.name.clone(),
            s.short_id.clone(),
            state,
            size,
            task,
            pane_kind(&s.meta),
            short_time(&s.meta.launched_at),
        ]);
    }
    print!("{}", format_table(&rows));
    Ok(())
}

/// The `KIND` cell: a split pane's launch (`pane:shell`, `pane:agent:qa`),
/// or `-` for every other session.
fn pane_kind(meta: &shelbi_session::Meta) -> String {
    match &meta.pane {
        Some(pane) => format!("pane:{}", pane.kind),
        None => "-".to_string(),
    }
}

/// The `STATE` cell for a dead session, enriched with its exit record when one
/// is on disk (`dead(code=0)` / `dead(sig=15)`).
fn dead_state(s: &DiscoveredSession) -> String {
    let exit_path = s.dir.join("exit.json");
    let Ok(text) = std::fs::read_to_string(&exit_path) else {
        return "dead".to_string();
    };
    match serde_json::from_str::<shelbi_session::ExitRecord>(&text) {
        Ok(rec) => match (rec.code, rec.signal) {
            (Some(c), _) => format!("dead(code={c})"),
            (_, Some(sig)) => format!("dead(sig={sig})"),
            _ => "dead".to_string(),
        },
        Err(_) => "dead".to_string(),
    }
}

/// Best-effort live size: connect and ask the session for its current
/// emulator size. Any failure (a session that just died, a slow socket)
/// collapses to `None` so the listing never blocks on one bad session.
fn live_size(s: &DiscoveredSession) -> Option<String> {
    let (conn, _events) = shelbi_client::Connection::open(&s.sock, None, capability::ALL).ok()?;
    let info = conn.info().ok()?;
    Some(format!("{}x{}", info.cols, info.rows))
}

/// Render an RFC3339 launch timestamp as a compact local `MM-DD HH:MM`, or the
/// raw string if it does not parse.
fn short_time(rfc3339: &str) -> String {
    match chrono::DateTime::parse_from_rfc3339(rfc3339) {
        Ok(dt) => dt
            .with_timezone(&chrono::Local)
            .format("%m-%d %H:%M")
            .to_string(),
        Err(_) => rfc3339.to_string(),
    }
}

/// Left-align every column to the widest cell in it, with a two-space gutter.
pub(super) fn format_table<const N: usize>(rows: &[[String; N]]) -> String {
    let mut widths = [0usize; N];
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }
    let mut out = String::new();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if i + 1 == row.len() {
                out.push_str(cell);
            } else {
                let pad = widths[i] - cell.chars().count();
                out.push_str(cell);
                out.push_str(&" ".repeat(pad + 2));
            }
        }
        out.push('\n');
    }
    out
}

// --- new -------------------------------------------------------------------

/// `shelbi session new`'s arguments.
struct NewSession {
    name: String,
    cwd: Option<PathBuf>,
    cols: u16,
    rows: u16,
    task: Option<String>,
    raw_log: bool,
    env: Vec<(String, String)>,
    command: Vec<String>,
}

fn new(args: NewSession) -> Result<()> {
    let NewSession { name, cwd, cols, rows, task, raw_log, env, command } = args;
    let cwd = match cwd {
        Some(c) => c,
        None => std::env::current_dir().map_err(|e| anyhow!("resolving cwd: {e}"))?,
    };
    let spec = SpawnSpec {
        env,
        pane: None,
        name: name.clone(),
        cwd,
        cols,
        rows,
        task,
        raw_output_log: raw_log,
        child_argv: command,
    };
    let spawned = shelbi_client::spawn(&spec).map_err(|e| anyhow!("spawning session: {e}"))?;
    println!("started session {} ({name})", spawned.id);
    println!("  socket: {}", spawned.sock.display());
    Ok(())
}

// --- capture ---------------------------------------------------------------

/// Switch a session's PTY capture (or every session's) on or off.
fn capture(project: Option<&str>, selector: Option<&str>, all: bool, off: bool) -> Result<()> {
    use shelbi_session::capture;
    let dir = capture::captures_dir()?;
    let (marker, what, file) = if all {
        (
            capture::global_marker(&dir),
            "every session".to_string(),
            dir.join("<id>.cap"),
        )
    } else {
        let sessions = discover()?;
        let idx = resolve_index(&sessions, project, selector.unwrap_or_default())?;
        let s = &sessions[idx];
        if !s.alive {
            bail!("session {} ({}) is not running", s.short_id, s.meta.name);
        }
        let (file, _) = capture::capture_files(&dir, &s.short_id);
        (
            capture::session_marker(&s.dir),
            format!("{} ({})", s.meta.name, s.short_id),
            file,
        )
    };
    if off {
        match std::fs::remove_file(&marker) {
            Ok(()) => println!("stopped capturing {what}"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                println!("{what} wasn't being captured")
            }
            Err(e) => return Err(anyhow!("removing {}: {e}", marker.display())),
        }
        if !all && capture::global_marker(&dir).exists() {
            println!("(every session is still captured: `shelbi session capture --all --off`)");
        }
        return Ok(());
    }
    std::fs::create_dir_all(&dir)?;
    if let Some(parent) = marker.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&marker, b"").map_err(|e| anyhow!("writing {}: {e}", marker.display()))?;
    println!("capturing {what} to {}", file.display());
    println!("note the time when you see a glitch, then:");
    println!("  shelbi session capture-show <session> --at HH:MM:SS");
    Ok(())
}

/// Replay a capture to a moment and print what it shows.
fn capture_show(
    project: Option<&str>,
    target: &str,
    at: Option<&str>,
    window_ms: u64,
    check_replay: bool,
) -> Result<()> {
    use shelbi_session::{capture, capture_show};
    let path = PathBuf::from(target);
    let files = if path.is_file() {
        vec![path]
    } else {
        let sessions = discover()?;
        let idx = resolve_index(&sessions, project, target)?;
        let (current, rotated) =
            capture::capture_files(&capture::captures_dir()?, &sessions[idx].short_id);
        if !current.is_file() {
            bail!("no capture for {target} (start one with `shelbi session capture {target}`)");
        }
        // The rotated file holds the earlier part.
        [rotated, current]
            .into_iter()
            .filter(|p| p.is_file())
            .collect()
    };
    let mut records = Vec::new();
    for f in &files {
        records.extend(capture::read_file(f)?);
    }
    let Some(first) = records.first() else {
        bail!("the capture is empty");
    };
    let at =
        match at {
            Some(s) => Some(capture_show::parse_moment(s, first.at).ok_or_else(|| {
                anyhow!("can't read the time {s:?}: use HH:MM:SS[.fff] or RFC 3339")
            })?),
            None => None,
        };
    let last = records.last().map(|r| r.at).unwrap_or(first.at);
    println!(
        "capture from {} to {} ({} records)",
        capture_show::clock(first.at),
        capture_show::clock(last),
        records.len()
    );
    let opts = capture_show::ShowOptions {
        at,
        window: window_ms * 1000,
    };
    let shown = capture_show::replay(&records, &opts);
    print!("{}", capture_show::render(&shown, &opts));
    if check_replay {
        let outputs = records
            .iter()
            .filter(|r| r.kind == capture::kind::OUTPUT)
            .count();
        // Every output on a short capture; about 2000 attach points on a long one.
        let stride = (outputs / 2000).max(1);
        let found = capture_show::check_replays(&records, stride, 200, 5);
        println!(
            "\n== replay check: a client attached before every {}output record, followed 200 records",
            if stride == 1 { String::new() } else { format!("{stride}th ") }
        );
        if found.is_empty() {
            println!("every such client stayed in step with the session");
        } else {
            let shown = capture_show::Shown {
                screen: None,
                findings: found,
                recent: Vec::new(),
                notes: Vec::new(),
            };
            print!(
                "{}",
                capture_show::render(&shown, &capture_show::ShowOptions::default())
            );
        }
    }
    Ok(())
}

// --- kill / send / snapshot / attach ---------------------------------------

fn kill(project: Option<&str>, selector: &str, signal: Option<i32>) -> Result<()> {
    let sessions = discover()?;
    let idx = resolve_index(&sessions, project, selector)?;
    let s = &sessions[idx];
    if !s.alive {
        println!("session {} ({}) is already dead", s.short_id, s.meta.name);
        return Ok(());
    }
    let (conn, _events) = shelbi_client::Connection::open(&s.sock, None, capability::ALL)
        .map_err(|e| anyhow!("connecting to session: {e}"))?;
    conn.kill(signal).map_err(|e| anyhow!("sending kill: {e}"))?;
    println!("sent kill to {} ({})", s.short_id, s.meta.name);
    Ok(())
}

fn send(project: Option<&str>, selector: &str, text: &str, enter: bool) -> Result<()> {
    let sessions = discover()?;
    let idx = resolve_index(&sessions, project, selector)?;
    let s = &sessions[idx];
    if !s.alive {
        bail!("session {} ({}) is dead; cannot send to it", s.short_id, s.meta.name);
    }
    let (conn, _events) = shelbi_client::Connection::open(&s.sock, None, capability::ALL)
        .map_err(|e| anyhow!("connecting to session: {e}"))?;
    // Deliver as a paste so the session brackets it when the program asked for
    // bracketed paste; Enter is a separate keystroke so it submits the line
    // rather than landing inside the bracketed block.
    conn.paste(text).map_err(|e| anyhow!("sending text: {e}"))?;
    if enter {
        conn.input(b"\r").map_err(|e| anyhow!("sending enter: {e}"))?;
    }
    println!("sent {} bytes to {} ({})", text.len(), s.short_id, s.meta.name);
    Ok(())
}

/// clap's parser for a key name.
fn parse_key(name: &str) -> std::result::Result<Key, String> {
    Key::parse(name).ok_or_else(|| {
        let names: Vec<&str> = Key::ALL.iter().map(|k| k.name()).collect();
        format!("unknown key `{name}`; one of: {}", names.join(", "))
    })
}

fn key_names(keys: &[Key]) -> String {
    keys.iter().map(|k| k.name()).collect::<Vec<_>>().join(" ")
}

fn key(project: Option<&str>, selector: &str, keys: &[Key]) -> Result<()> {
    if let Some((host, target)) = remote_workspace(project, selector) {
        for k in keys {
            backend().send_key(&host, &target, *k).map_err(|e| anyhow!(e))?;
        }
        println!("pressed {} in {selector} on {}", key_names(keys), host_label(&host));
        return Ok(());
    }
    let sessions = discover()?;
    let idx = resolve_index(&sessions, project, selector)?;
    let s = &sessions[idx];
    if !s.alive {
        bail!("session {} ({}) is dead; cannot send keys to it", s.short_id, s.meta.name);
    }
    let (conn, _events) = shelbi_client::Connection::open(&s.sock, None, capability::ALL)
        .map_err(|e| anyhow!("connecting to session: {e}"))?;
    for k in keys {
        conn.input(k.bytes()).map_err(|e| anyhow!("sending {}: {e}", k.name()))?;
    }
    println!("pressed {} in {} ({})", key_names(keys), s.short_id, s.meta.name);
    Ok(())
}

fn snapshot(project: Option<&str>, selector: &str, history: Option<u32>) -> Result<()> {
    let text = if let Some((host, target)) = remote_workspace(project, selector) {
        backend()
            .history(&host, &target, history.unwrap_or(0) as usize)
            .map_err(|e| anyhow!(e))?
    } else {
        let sessions = discover()?;
        let idx = resolve_index(&sessions, project, selector)?;
        shelbi_client::snapshot(&sessions[idx], history)
            .map_err(|e| anyhow!("snapshotting session: {e}"))?
            .text
    };
    print!("{text}");
    if !text.ends_with('\n') {
        println!();
    }
    Ok(())
}

/// The machine and agent session of a workspace on another machine, when
/// `selector` names a workspace of the project whose machine the project
/// config reaches over SSH. `None` for anything else, which resolves against
/// this machine's sessions instead.
fn remote_workspace(project: Option<&str>, selector: &str) -> Option<(Host, SessionTarget)> {
    let project_name = super::require_project(project.map(str::to_string)).ok()?;
    let config = shelbi_state::load_project(&project_name).ok()?;
    let ws = config.workspace(selector)?;
    let host = config.machine(&ws.machine)?.host();
    if !host.is_ssh() {
        return None;
    }
    let target = shelbi_orchestrator::workspace::workspace_target(&config, ws).ok()?;
    Some((host, target))
}

fn host_label(host: &Host) -> String {
    match host {
        Host::Local => "this machine".to_string(),
        Host::Ssh { host } => host.clone(),
    }
}

fn attach(project: Option<&str>, selector: &str, detach_key: &str) -> Result<()> {
    let detach = session_attach::parse_detach_key(detach_key)?;
    let mut sessions = discover()?;
    let idx = resolve_index(&sessions, project, selector)?;
    let session = sessions.swap_remove(idx);
    if !session.alive {
        bail!(
            "session {} ({}) is dead; `shelbi session snapshot` shows its final screen",
            session.short_id,
            session.meta.name
        );
    }
    session_attach::attach(session, detach)
}

// --- selector resolution ---------------------------------------------------

/// Resolve a user-typed selector to an index into `sessions`.
///
/// Tried in order, each stage short-circuiting on a unique hit: exact short-id,
/// exact name, workspace (the last `/`-segment of a name), unique short-id
/// prefix, unique name substring. When a stage finds several candidates, ties
/// are broken first toward names under `"<project>/"` (when a `project` is set
/// and owns any hit), then toward the single *live* session among what remains
/// (dead predecessor dirs outlive a relaunch), and — when none is live and all
/// share one name — toward the newest of those exited predecessors; a tie that
/// still has several candidates is an error that lists them.
pub(crate) fn resolve_index(
    sessions: &[DiscoveredSession],
    project: Option<&str>,
    selector: &str,
) -> Result<usize> {
    if sessions.is_empty() {
        bail!("no sessions on this machine (try `shelbi session ls`)");
    }
    // Exact short-id wins outright — ids are unique by construction.
    if let Some(i) = sessions.iter().position(|s| s.short_id == selector) {
        return Ok(i);
    }

    for stage in 0..4 {
        let hits: Vec<usize> = (0..sessions.len())
            .filter(|&i| stage_match(stage, &sessions[i], selector))
            .collect();
        match hits.len() {
            0 => continue,
            1 => return Ok(hits[0]),
            _ => {
                // Narrow by project first (if one is set and it owns any hit),
                // then break any remaining tie toward a *live* session. Dead
                // session dirs linger after a relaunch (the prune keeps a couple
                // per name for their `final.txt`), so a workspace selector that
                // matches one live session plus its exited predecessors should
                // land on the live one rather than erroring
                // (`rt-review-slot-relaunch-loop`).
                let mut candidates = hits.clone();
                if let Some(proj) = project {
                    let prefix = format!("{proj}/");
                    let narrowed: Vec<usize> = candidates
                        .iter()
                        .copied()
                        .filter(|&i| sessions[i].meta.name.starts_with(&prefix))
                        .collect();
                    if !narrowed.is_empty() {
                        candidates = narrowed;
                    }
                }
                if candidates.len() == 1 {
                    return Ok(candidates[0]);
                }
                let live: Vec<usize> =
                    candidates.iter().copied().filter(|&i| sessions[i].alive).collect();
                if live.len() == 1 {
                    return Ok(live[0]);
                }
                // No live candidate, and every hit is the same logical session:
                // the exited predecessors of one workspace (no relaunch since).
                // They are not distinct things to choose between, so land on
                // the most recently launched one (its `final.txt` is the latest
                // screen) rather than erroring (`phantom-working-dead-session`).
                // Different names stay ambiguous, as do several live sessions.
                let first_name = &sessions[candidates[0]].meta.name;
                if live.is_empty()
                    && candidates.iter().all(|&i| &sessions[i].meta.name == first_name)
                {
                    if let Some(&newest) =
                        candidates.iter().max_by(|&&a, &&b| {
                            sessions[a].meta.launched_at.cmp(&sessions[b].meta.launched_at)
                        })
                    {
                        return Ok(newest);
                    }
                }
                let names: Vec<String> = candidates
                    .iter()
                    .map(|&i| format!("{} ({})", sessions[i].short_id, sessions[i].meta.name))
                    .collect();
                bail!(
                    "`{selector}` matches several sessions; be more specific:\n  {}",
                    names.join("\n  ")
                );
            }
        }
    }
    bail!("no session matching `{selector}` (try `shelbi session ls`)")
}

/// The match predicate for resolution stage `stage` (ascending specificity):
/// 0 = exact name, 1 = workspace (last `/`-segment), 2 = short-id prefix,
/// 3 = name substring.
fn stage_match(stage: u8, s: &DiscoveredSession, selector: &str) -> bool {
    match stage {
        0 => s.meta.name == selector,
        1 => s.meta.name.rsplit('/').next() == Some(selector),
        2 => s.short_id.starts_with(selector),
        _ => s.meta.name.contains(selector),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_session::Meta;
    use std::path::PathBuf;

    fn session(short_id: &str, name: &str, alive: bool) -> DiscoveredSession {
        DiscoveredSession {
            short_id: short_id.to_string(),
            dir: PathBuf::from(format!("/tmp/{short_id}")),
            sock: PathBuf::from(format!("/tmp/{short_id}/sock")),
            meta: Meta {
                pane: None,
                id: short_id.to_string(),
                name: name.to_string(),
                argv: vec!["/bin/sh".into()],
                cwd: PathBuf::from("/tmp"),
                task: None,
                launched_at: "2026-10-04T12:00:00Z".into(),
                protocol_version: shelbi_proto::PROTOCOL_VERSION,
                pid: 0,
            },
            alive,
        }
    }

    #[test]
    fn resolves_by_exact_id_name_segment_prefix_and_substring() {
        let sessions = vec![
            session("aabbccdd", "demo/orch", true),
            session("11223344", "demo/ws/alpha", true),
            session("99887766", "other/ws/beta", true),
        ];
        // exact short-id
        assert_eq!(resolve_index(&sessions, None, "11223344").unwrap(), 1);
        // exact name
        assert_eq!(resolve_index(&sessions, None, "demo/orch").unwrap(), 0);
        // workspace (last segment)
        assert_eq!(resolve_index(&sessions, None, "alpha").unwrap(), 1);
        assert_eq!(resolve_index(&sessions, None, "beta").unwrap(), 2);
        // unique short-id prefix
        assert_eq!(resolve_index(&sessions, None, "aabb").unwrap(), 0);
        // unique name substring
        assert_eq!(resolve_index(&sessions, None, "other").unwrap(), 2);
    }

    #[test]
    fn ambiguous_selector_is_an_error_listing_candidates() {
        let sessions = vec![
            session("aaaa1111", "demo/ws/shared", true),
            session("bbbb2222", "other/ws/shared", true),
        ];
        let err = resolve_index(&sessions, None, "shared").unwrap_err().to_string();
        assert!(err.contains("matches several"), "{err}");
        assert!(err.contains("demo/ws/shared") && err.contains("other/ws/shared"), "{err}");
    }

    #[test]
    fn project_breaks_a_tie_toward_its_own_sessions() {
        let sessions = vec![
            session("aaaa1111", "demo/ws/shared", true),
            session("bbbb2222", "other/ws/shared", true),
        ];
        // With `--project demo`, the ambiguous workspace selector resolves to
        // the demo session.
        assert_eq!(resolve_index(&sessions, Some("demo"), "shared").unwrap(), 0);
        assert_eq!(resolve_index(&sessions, Some("other"), "shared").unwrap(), 1);
    }

    #[test]
    fn live_session_wins_over_same_named_dead_predecessors() {
        // After a relaunch the sessions dir holds the live session plus a couple
        // of its exited predecessors (the prune keeps them for `final.txt`). A
        // workspace selector that matches all three must resolve to the live one
        // rather than erroring ambiguously (`rt-review-slot-relaunch-loop`).
        let sessions = vec![
            session("dead1111", "demo/ws/review", false),
            session("live2222", "demo/ws/review", true),
            session("dead3333", "demo/ws/review", false),
        ];
        assert_eq!(resolve_index(&sessions, None, "review").unwrap(), 1);
        // The project tie-break and the live tie-break compose: `--project demo`
        // narrows nothing here (all are demo) and the live pick still lands.
        assert_eq!(resolve_index(&sessions, Some("demo"), "review").unwrap(), 1);
    }

    #[test]
    fn dead_sessions_never_make_a_workspace_selector_ambiguous() {
        // `phantom-working-dead-session`: `shelbi session snapshot golf` with
        // only golf's two exited sessions errored "matches several". Both are
        // the same workspace session, so the newest one's final screen is the
        // answer.
        let mut older = session("53041a7e", "shelbi/ws/golf", false);
        older.meta.launched_at = "2026-10-13T14:27:00Z".into();
        let mut newer = session("d70e097b", "shelbi/ws/golf", false);
        newer.meta.launched_at = "2026-10-13T14:28:00Z".into();
        let sessions = vec![newer, older, session("aaaa1111", "shelbi/ws/golfer", false)];
        assert_eq!(resolve_index(&sessions, None, "golf").unwrap(), 0);
        assert_eq!(resolve_index(&sessions, Some("shelbi"), "golf").unwrap(), 0);
        // A live golf session still wins over both dead ones.
        let mut with_live = sessions.clone();
        with_live.push(session("live9999", "shelbi/ws/golf", true));
        assert_eq!(resolve_index(&with_live, None, "golf").unwrap(), 3);
        // Dead sessions under *different* names stay ambiguous.
        let mixed = vec![
            session("aaaa1111", "demo/ws/golf", false),
            session("bbbb2222", "other/ws/golf", false),
        ];
        let err = resolve_index(&mixed, None, "golf").unwrap_err().to_string();
        assert!(err.contains("matches several"), "{err}");
    }

    #[test]
    fn several_live_matches_are_still_ambiguous() {
        // The live tie-break only resolves a *unique* live session; two live ones
        // under the same selector remain an error listing both.
        let sessions = vec![
            session("aaaa1111", "demo/ws/shared", true),
            session("bbbb2222", "other/ws/shared", true),
            session("cccc3333", "gone/ws/shared", false),
        ];
        let err = resolve_index(&sessions, None, "shared").unwrap_err().to_string();
        assert!(err.contains("matches several"), "{err}");
        assert!(err.contains("demo/ws/shared") && err.contains("other/ws/shared"), "{err}");
    }

    #[test]
    fn no_match_is_an_error() {
        let sessions = vec![session("aaaa1111", "demo/orch", true)];
        assert!(resolve_index(&sessions, None, "nope").is_err());
        assert!(resolve_index(&[], None, "anything").is_err());
    }

    #[test]
    fn table_aligns_columns_with_a_two_space_gutter() {
        let rows = vec![
            ["NAME".into(), "ID".into(), "STATE".into(), "SIZE".into(), "TASK".into(), "KIND".into(), "LAUNCHED".into()],
            ["demo/orch".into(), "aabb".into(), "live".into(), "80x24".into(), "-".into(), "-".into(), "10-04 12:00".into()],
        ];
        let out = format_table(&rows);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 2);
        // Header "NAME" is padded to the width of "demo/orch" (9) + 2 gutter.
        assert!(lines[0].starts_with("NAME       ID"), "{:?}", lines[0]);
        assert!(lines[1].starts_with("demo/orch  aabb"), "{:?}", lines[1]);
        // The last column is not trailing-padded.
        assert!(lines[0].ends_with("LAUNCHED"));
    }

    #[test]
    fn a_pane_session_lists_its_kind() {
        let mut pane = session("aabbccdd", "demo/pane/k3v7q2xa", true);
        pane.meta.pane = Some(shelbi_session::PaneMeta {
            kind: "agent:developer".into(),
            dir: PathBuf::from("/tmp"),
        });
        assert_eq!(pane_kind(&pane.meta), "pane:agent:developer");
        assert_eq!(pane_kind(&session("11223344", "demo/orch", true).meta), "-");
    }

    #[test]
    fn short_time_formats_or_passes_through() {
        // A well-formed RFC3339 renders as MM-DD HH:MM in local time; we only
        // assert the shape (local offset varies by host).
        let t = short_time("2026-10-04T12:00:00Z");
        assert_eq!(t.len(), "10-04 12:00".len());
        assert_eq!(&t[2..3], "-");
        // A bad timestamp passes through verbatim.
        assert_eq!(short_time("not-a-time"), "not-a-time");
    }
}
