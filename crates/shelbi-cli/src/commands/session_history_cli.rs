//! `shelbi session history`: the conversations an agent had in earlier (and
//! its current) sessions, read from what the harness saved
//! ([`shelbi_orchestrator::session_history`]).

use std::io::Write;

use anyhow::{bail, Result};
use chrono::{DateTime, Local, Utc};
use clap::Args;
use shelbi_orchestrator::session_history::{
    unsupported_message, Agent, History, Latest, Listing, PastSession, Range, Role, SessionHistory,
};
use shelbi_orchestrator::switch::runner_name;

/// Sessions listed unless `--limit` says otherwise.
const SESSIONS: usize = 20;
/// Messages printed unless `--limit` says otherwise.
const MESSAGES: usize = 50;

#[derive(Debug, Args)]
pub struct HistoryArgs {
    /// A workspace of the project, or `orchestrator`.
    agent: String,
    /// Print this session's messages: its id, the start of its id, or `latest`
    /// for the one the agent was last launched on. Without it, the sessions
    /// are listed.
    session: Option<String>,
    /// How many sessions to list (default 20), or messages to print, counted
    /// from the end (default 50).
    #[arg(long, short = 'n')]
    limit: Option<usize>,
    /// Leave out this many of the newest messages, to look further back.
    #[arg(long, default_value_t = 0, requires = "session")]
    skip: usize,
    /// Include what tools returned. Tool calls are otherwise only named.
    #[arg(long, requires = "session")]
    tool_output: bool,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

pub fn run(project: Option<String>, args: HistoryArgs) -> Result<()> {
    let project = super::require_project(project)?;
    super::ensure_registered(&project)?;
    let agent = match args.agent.as_str() {
        "orchestrator" => Agent::Orchestrator,
        name => Agent::Workspace(name.to_string()),
    };
    let history = SessionHistory::open(&project, agent)?;
    let Some(selector) = args.session.as_deref() else {
        let mut listing = history.list();
        let found = listing.sessions.len();
        listing.sessions.truncate(args.limit.unwrap_or(SESSIONS));
        if args.json {
            return print(&format!("{}\n", serde_json::to_string_pretty(&listing)?));
        }
        for problem in &listing.problems {
            eprintln!("shelbi: {problem}");
        }
        return print(&listing_text(&listing, found, &args.agent));
    };
    let session = if selector == "latest" {
        match history.latest() {
            Latest::One(session) => session,
            Latest::Ambiguous(sessions) => bail!(
                "Shelbi can't tell which of these is the latest session:\n{}Name one by its id.",
                table(&sessions)
            ),
            Latest::None(why) => bail!("{why}"),
        }
    } else {
        history.find(selector)?
    };
    let range = Range { limit: args.limit.unwrap_or(MESSAGES), skip: args.skip, tool_output: args.tool_output };
    let read = history.read(&session, range)?;
    if args.json {
        return print(&format!("{}\n", serde_json::to_string_pretty(&read)?));
    }
    if read.skipped > 0 {
        eprintln!("shelbi: left out {} Shelbi doesn't understand", count(read.skipped, "entry", "entries"));
    }
    if read.cut_short {
        eprintln!("shelbi: the last entry is incomplete, so it isn't shown");
    }
    print(&history_text(&read, range))
}

/// Write to stdout. A reader that has seen enough (`| head`) isn't an error.
fn print(text: &str) -> Result<()> {
    let mut out = std::io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => Err(e.into()),
        _ => Ok(()),
    }
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn time(at: DateTime<Utc>) -> String {
    at.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string()
}

fn table(sessions: &[PastSession]) -> String {
    let mut rows: Vec<[String; 5]> =
        vec![["ID", "HARNESS", "ISSUE", "STARTED", "LAST ACTIVE"].map(str::to_string)];
    rows.extend(sessions.iter().map(|s| {
        [
            s.id.clone(),
            runner_name(s.runner).to_string(),
            if s.after_clear { "(after /clear)".into() } else { s.task.clone().unwrap_or_else(|| "-".into()) },
            time(s.started),
            s.last_active.map_or_else(|| "-".into(), time),
        ]
    }));
    super::session_cli::format_table(&rows)
}

fn listing_text(listing: &Listing, found: usize, agent: &str) -> String {
    let mut out = if listing.sessions.is_empty() {
        format!("No sessions of Shelbi's found for {agent}.\n")
    } else {
        table(&listing.sessions)
    };
    let mut note = |text: String| out.push_str(&format!("{text}\n"));
    if found > listing.sessions.len() {
        note(format!("{} more. Use --limit to list them.", found - listing.sessions.len()));
    }
    if listing.others > 0 {
        let were = if listing.others == 1 { "wasn't" } else { "weren't" };
        note(format!(
            "{} in the same folder {were} started by Shelbi, so not listed.",
            count(listing.others, "session", "sessions")
        ));
    }
    for runner in &listing.unsupported {
        note(unsupported_message(*runner));
    }
    out
}

fn history_text(read: &History, range: Range) -> String {
    let s = &read.session;
    let mut out = format!("{} session {}\nStarted {}", runner_name(s.runner), s.id, time(s.started));
    if let Some(at) = s.last_active {
        out.push_str(&format!(", last active {}", time(at)));
    }
    if let Some(task) = &s.task {
        out.push_str(&format!(", issue {task}"));
    }
    out.push('\n');
    if read.earlier {
        out.push_str(&format!(
            "There are earlier messages. Use --skip {} to see them.\n",
            range.skip.saturating_add(read.messages.len())
        ));
    }
    if read.messages.is_empty() {
        out.push_str("\nNo messages.\n");
    }
    for message in &read.messages {
        let who = match (message.role, &message.tool) {
            (Role::User, _) => "User".to_string(),
            (Role::Assistant, _) => "Assistant".to_string(),
            (Role::Tool, tool) => format!("Tool: {}", tool.as_deref().unwrap_or("tool")),
        };
        out.push_str(&format!("\n[{}] {}\n", message.time.map_or_else(|| "-".into(), time), printable(&who)));
        let text = printable(message.text.trim_end());
        if !text.is_empty() {
            out.push_str(&format!("{text}\n"));
        }
    }
    out
}

/// `text` without the control characters that would move the cursor or change
/// the terminal's settings: tool output can hold any bytes.
fn printable(text: &str) -> String {
    text.chars().filter(|c| matches!(c, '\n' | '\t') || !c.is_control()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printed_text_cannot_drive_the_terminal() {
        assert_eq!(printable("a\x1b]0;title\x07b\r\n\tc\u{9b}2J"), "a]0;titleb\n\tc2J");
    }
}
