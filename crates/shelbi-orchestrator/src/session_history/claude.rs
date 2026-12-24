//! Claude Code: one JSONL file per session, in a folder named after the
//! working directory.
//!
//! What was seen in 2.1.358: each content block of a reply is a row of its
//! own; a compaction appends a `compact_boundary` and a summary row and leaves
//! everything before them in place, under the same id; `/clear` starts a new
//! file whose first row is the `/clear` command. A sub-agent's rows are in a
//! folder beside the file (older releases: rows marked `isSidechain`). A
//! message the user typed while a turn ran is a `queued_command` attachment.

use serde_json::Value;

use super::files::{heads, FileInfo, Files};
use super::{blocks_text, time_of, Entry, Head, Line, Opening, Role};

/// Row types that hold no conversation.
const QUIET: &[&str] = &[
    "agent-color",
    "agent-name",
    "agent-setting",
    "ai-title",
    "api-request",
    "api-request-blob",
    "api-request-route",
    "api-request-shape",
    "artifact-autoreact-ledger",
    "atis-latch",
    "call-started",
    "cost-state",
    "custom-title",
    "data-flow-records",
    "derived-from",
    "file-history-delta",
    "file-history-snapshot",
    "last-prompt",
    "mode",
    "permission-mode",
    "pr-link",
    "progress",
    "queue-operation",
    "session-owner",
    "summary",
    "system",
    "tag",
    "tools-used",
];

/// The longest folder name Claude writes in full; past it, it cuts the name
/// and adds a hash.
const LONGEST_NAME: usize = 200;

/// The folder under `projects/` for sessions run in `cwd`: everything but
/// ASCII letters and digits becomes `-`, one per UTF-16 unit.
fn folder_name(cwd: &str) -> String {
    cwd.encode_utf16()
        .map(|unit| match u8::try_from(unit) {
            Ok(b) if b.is_ascii_alphanumeric() => b as char,
            _ => '-',
        })
        .collect()
}

/// The session files for any of `cwds` (one folder's spellings). The folder's
/// name is lossy, so each file's own `cwd` still has to be checked.
pub(super) fn files_in(files: &dyn Files, root: &str, cwds: &[&str]) -> shelbi_core::Result<Vec<FileInfo>> {
    let projects = format!("{root}/projects");
    let mut names: Vec<String> = Vec::new();
    for cwd in cwds {
        let name = folder_name(cwd);
        if name.len() <= LONGEST_NAME {
            names.push(name);
        } else {
            let cut = format!("{}-", &name[..LONGEST_NAME]);
            names.extend(files.folders(&projects)?.into_iter().filter(|n| n.starts_with(&cut)));
        }
    }
    names.sort();
    names.dedup();
    let mut out = Vec::new();
    for name in names {
        out.extend(files.list(&format!("{projects}/{name}"), false, &[".jsonl"])?);
    }
    Ok(out)
}

/// The start of each session, or `None` where there is no first message yet.
pub(super) fn openings(files: &dyn Files, infos: &[&FileInfo]) -> shelbi_core::Result<Vec<Option<Head>>> {
    super::openings(infos, &[64 * 1024, 4 * 1024 * 1024], |some, len| heads(files, some, len), head)
}

fn head(bytes: &[u8]) -> Option<Head> {
    bytes.split(|b| *b == b'\n').find_map(|line| {
        let row: Value = serde_json::from_slice(line).ok()?;
        if row["type"] != "user" || row["isMeta"] == true || row["isSidechain"] == true {
            return None;
        }
        let text = blocks_text(&row["message"]["content"]);
        Some(Head {
            folder: row["cwd"].as_str()?.to_string(),
            started: time_of(&row["timestamp"])?,
            opening: match command_name(&text) {
                Some("/clear") => Opening::Cleared,
                _ => Opening::Prompt(text),
            },
        })
    })
}

pub(super) fn parse(line: &[u8]) -> Option<Line> {
    let row: Value = serde_json::from_slice(line).ok()?;
    let mut out = Line::default();
    let kind = row["type"].as_str().unwrap_or_default();
    if QUIET.contains(&kind) || row["isSidechain"] == true {
        return Some(out);
    }
    let time = time_of(&row["timestamp"]);
    let mut say = |role, text: String| {
        if !text.trim().is_empty() {
            out.entries.push(Entry::Message { time, role, text });
        }
    };
    match kind {
        "attachment" => {
            let what = &row["attachment"];
            if what["type"] == "queued_command" && what["commandMode"] == "prompt" && from_the_user(what) {
                say(Role::User, blocks_text(&what["prompt"]));
            }
        }
        "user" => {
            if !from_the_user(&row) || row["isCompactSummary"] == true || row["isVisibleInTranscriptOnly"] == true {
                return Some(out);
            }
            if let Some(blocks) = row["message"]["content"].as_array() {
                for block in blocks {
                    match block["type"].as_str().unwrap_or_default() {
                        "tool_result" => out.entries.push(Entry::ToolOutput {
                            id: block["tool_use_id"].as_str().unwrap_or_default().to_string(),
                            text: blocks_text(&block["content"]),
                        }),
                        "text" | "image" | "document" => {}
                        _ => out.unknown = true,
                    }
                }
            }
            if let Some(text) = typed(&blocks_text(&row["message"]["content"])) {
                out.entries.push(Entry::Message { time, role: Role::User, text });
            }
        }
        "assistant" => {
            // "You've hit your limit" and the like: Claude Code's words, not
            // the model's.
            if row["isApiErrorMessage"] == true {
                return Some(out);
            }
            match &row["message"]["content"] {
                Value::String(text) => say(Role::Assistant, text.clone()),
                Value::Array(blocks) => {
                    for block in blocks {
                        match block["type"].as_str().unwrap_or_default() {
                            "text" => out.entries.push(Entry::Message {
                                time,
                                role: Role::Assistant,
                                text: block["text"].as_str().unwrap_or_default().to_string(),
                            }),
                            "tool_use" | "server_tool_use" | "mcp_tool_use" => out.entries.push(Entry::ToolCall {
                                time,
                                id: block["id"].as_str().unwrap_or_default().to_string(),
                                name: block["name"].as_str().unwrap_or("tool").to_string(),
                            }),
                            "thinking" | "redacted_thinking" => {}
                            t if t.ends_with("_tool_result") => {}
                            _ => out.unknown = true,
                        }
                    }
                }
                _ => out.unknown = true,
            }
        }
        _ => out.unknown = true,
    }
    Some(out)
}

/// The user's own words, rather than something the harness put in their place
/// (a finished background task, another agent, a skill's text). Older releases
/// don't record an origin.
fn from_the_user(row: &Value) -> bool {
    row["isMeta"] != true && row["origin"]["kind"].as_str().is_none_or(|kind| kind == "human")
}

/// A user row's text as the user typed it: a slash or `!` command without its
/// markup, and nothing for a command's output.
fn typed(text: &str) -> Option<String> {
    let trimmed = text.trim();
    let output = ["<local-command-", "<bash-stdout>", "<bash-stderr>", "<task-notification>"];
    if trimmed.is_empty() || output.iter().any(|tag| trimmed.starts_with(tag)) {
        return None;
    }
    if let Some(name) = command_name(trimmed) {
        let args = between(trimmed, "<command-args>", "</command-args>").unwrap_or_default();
        return Some(format!("{name} {args}").trim().to_string());
    }
    if let Some(command) = between(trimmed, "<bash-input>", "</bash-input>").filter(|_| trimmed.starts_with("<bash-input>")) {
        return Some(format!("! {command}"));
    }
    Some(text.to_string())
}

fn command_name(text: &str) -> Option<&str> {
    let text = text.trim_start();
    let command = text.starts_with("<command-name>") || text.starts_with("<command-message>");
    between(text, "<command-name>", "</command-name>").filter(|_| command)
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let rest = &text[text.find(open)? + open.len()..];
    Some(rest[..rest.find(close)?].trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_is_named_the_way_claude_names_it() {
        assert_eq!(folder_name("/Users/me/my.app/.shelbi/wt/a_b"), "-Users-me-my-app--shelbi-wt-a-b");
        assert_eq!(folder_name(r"C:\Users\me"), "C--Users-me");
        // One dash per UTF-16 unit.
        assert_eq!(folder_name("/é😀"), "----");
    }

    #[test]
    fn commands_read_as_they_were_typed() {
        let command = "<command-name>/model</command-name>\n<command-message>model</command-message>\n<command-args>opus</command-args>";
        assert_eq!(typed(command).as_deref(), Some("/model opus"));
        assert_eq!(typed("<bash-input>ls -l</bash-input>").as_deref(), Some("! ls -l"));
        assert_eq!(typed("<local-command-stdout>ok</local-command-stdout>"), None);
        assert_eq!(typed("what does <command-name>x</command-name> do?").as_deref(), Some("what does <command-name>x</command-name> do?"));
    }
}
