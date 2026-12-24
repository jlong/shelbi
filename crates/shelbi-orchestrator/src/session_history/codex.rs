//! Codex: one JSONL "rollout" per thread, by date, under
//! `$CODEX_HOME/sessions` (`archived_sessions` once archived).
//!
//! The files are read directly rather than through `codex app-server`, whose
//! `thread/read` calls no model but whose start does far more than read: with
//! 0.180 it created and migrated its databases, installed its bundled skills
//! and cloned a plugin marketplace into `CODEX_HOME`. The SQLite history
//! (`thread_history_1.sqlite`) is an index of these files (it stores offsets
//! into them), so the files have everything it has.
//!
//! What was seen in 0.174 to 0.180: a thread in the older `legacy` form
//! records what the user typed as a `user_message` event, one in the newer
//! `paginated` form as a completed `UserMessage` item. In both, `user` rows
//! among the `response_item`s also hold text Codex adds (`AGENTS.md`, the
//! environment), so those aren't used. A compaction adds a `compacted` row and
//! leaves everything before it in place. `workspace/codex_session.rs` reads the
//! start of the same files, to resume one: a change of format is for both.

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::files::{heads, FileInfo, Files};
use super::{blocks_text, time_of, Entry, Head, Line, Opening, Role};

/// Row types, and `event_msg` types, that hold no conversation this reader
/// doesn't get from another row.
const QUIET: &[&str] = &[
    "compacted",
    "inter_agent_communication_metadata",
    "session_meta",
    "token_usage_record",
    "turn_context",
    "world_state",
];
const QUIET_EVENTS: &[&str] = &[
    "agent_message",
    "agent_reasoning",
    "agent_reasoning_raw_content",
    "agent_reasoning_section_break",
    "context_compacted",
    "entered_review_mode",
    "error",
    "exec_command_end",
    "exited_review_mode",
    "image_generation_end",
    "item_completed",
    "mcp_tool_call_end",
    "patch_apply_end",
    "raw_response_completed",
    "stream_error",
    "sub_agent_activity",
    "task_complete",
    "task_started",
    "thread_goal_updated",
    "thread_name_updated",
    "thread_rolled_back",
    "thread_settings_applied",
    "token_count",
    "turn_aborted",
    "view_image_tool_call",
    "warning",
    "web_search_end",
];
const QUIET_ITEMS: &[&str] = &[
    "additional_tools",
    "agent_message",
    "compaction",
    "compaction_summary",
    "configuration_update",
    "ghost_snapshot",
    "reasoning",
];

/// A thread's id and start time, from its file's name:
/// `rollout-<local time>-<id>.jsonl[.zst]`. The id is a UUIDv7, which begins
/// with the time in milliseconds.
pub(super) fn id_and_start(info: &FileInfo) -> Option<(String, DateTime<Utc>)> {
    let name = info.name();
    let stem = name.strip_suffix(".zst").unwrap_or(name).strip_suffix(".jsonl")?;
    let id = stem.strip_prefix("rollout-")?.get(20..).filter(|id| id.len() == 36 && id.is_ascii())?;
    let millis = i64::from_str_radix(&format!("{}{}", &id[..8], &id[9..13]), 16).ok()?;
    Some((id.to_string(), DateTime::from_timestamp_millis(millis)?))
}

/// Every thread's file, newest first. A thread that has both a plain and a
/// compressed file is listed once, as the plain one.
pub(super) fn rollouts(files: &dyn Files, home: &str) -> shelbi_core::Result<Vec<(String, DateTime<Utc>, FileInfo)>> {
    let mut all = Vec::new();
    for (dir, deep) in [("sessions", true), ("archived_sessions", false)] {
        all.extend(files.list(&format!("{home}/{dir}"), deep, &[".jsonl", ".jsonl.zst"])?);
    }
    let mut out: Vec<_> = all
        .into_iter()
        .filter_map(|info| id_and_start(&info).map(|(id, started)| (id, started, info)))
        .collect();
    out.sort_by(|a, b| (b.1, &b.0, a.2.path.len()).cmp(&(a.1, &a.0, b.2.path.len())));
    out.dedup_by(|a, b| a.0 == b.0);
    Ok(out)
}

/// How much of a file [`maybe_in_folder`] reads. A plain one names its folder
/// in the first 500 bytes. A compressed one gives nothing before the end of its
/// first block, which was at 69 KB in every one of 400 looked at.
const PEEK: u64 = 4 * 1024;
const PEEK_COMPRESSED: u64 = 72 * 1024;

/// Which of `infos` may have run in the folder `here` is true of, from the
/// start of each. One that doesn't say there is kept, for [`openings`] to
/// settle.
pub(super) fn maybe_in_folder(
    files: &dyn Files,
    infos: &[&FileInfo],
    here: impl Fn(&str) -> bool,
) -> shelbi_core::Result<Vec<bool>> {
    let mut out = vec![true; infos.len()];
    for (compressed, len) in [(false, PEEK), (true, PEEK_COMPRESSED)] {
        let some: Vec<usize> = (0..infos.len()).filter(|i| infos[*i].compressed() == compressed).collect();
        let these: Vec<&FileInfo> = some.iter().map(|i| infos[*i]).collect();
        for (i, head) in some.into_iter().zip(heads(files, &these, len)?) {
            // The row goes on with the whole system prompt, so it isn't parsed
            // as one: the folder is read from where its key is.
            let head = String::from_utf8_lossy(&head);
            let Some(at) = head.find("\"cwd\":") else { continue };
            let cwd = serde_json::Deserializer::from_str(&head[at + 6..]).into_iter::<String>().next();
            out[i] = cwd.and_then(|c| c.ok()).is_none_or(|c| here(&c));
        }
    }
    Ok(out)
}

pub(super) fn openings(files: &dyn Files, infos: &[&FileInfo]) -> shelbi_core::Result<Vec<Option<Head>>> {
    super::openings(infos, &[192 * 1024, 1024 * 1024, 8 * 1024 * 1024], |some, len| heads(files, some, len), head)
}

fn head(bytes: &[u8]) -> Option<Head> {
    let mut lines = bytes.split(|b| *b == b'\n');
    let meta: Value = serde_json::from_slice(lines.next()?).ok()?;
    // `cli`, `vscode`, `exec`…, or an object for a sub-agent's thread.
    if meta["payload"]["source"].is_object() {
        return None;
    }
    let folder = meta["payload"]["cwd"].as_str()?.to_string();
    let started = time_of(&meta["payload"]["timestamp"]).or_else(|| time_of(&meta["timestamp"]))?;
    let prompt = lines.filter_map(parse).flat_map(|line| line.entries).find_map(|entry| match entry {
        Entry::Message { role: Role::User, text, .. } => Some(text),
        _ => None,
    })?;
    Some(Head { folder, started, opening: Opening::Prompt(prompt) })
}

pub(super) fn parse(line: &[u8]) -> Option<Line> {
    let row: Value = serde_json::from_slice(line).ok()?;
    let mut out = Line::default();
    let time = time_of(&row["timestamp"]);
    let what = &row["payload"];
    let kind = what["type"].as_str().unwrap_or_default();
    let id = || what["call_id"].as_str().unwrap_or_default().to_string();
    let entry = match (row["type"].as_str().unwrap_or_default(), kind) {
        ("event_msg", "user_message") => Some(Entry::Message {
            time,
            role: Role::User,
            text: what["message"].as_str().unwrap_or_default().to_string(),
        }),
        ("event_msg", "item_completed") if what["item"]["type"] == "UserMessage" => Some(Entry::Message {
            time,
            role: Role::User,
            text: blocks_text(&what["item"]["content"]),
        }),
        ("event_msg", kind) => {
            out.unknown = !QUIET_EVENTS.contains(&kind);
            None
        }
        ("response_item", "message") => (what["role"] == "assistant").then(|| Entry::Message {
            time,
            role: Role::Assistant,
            text: blocks_text(&what["content"]),
        }),
        ("response_item", "function_call" | "custom_tool_call") => {
            let name = what["name"].as_str().unwrap_or("tool");
            Some(Entry::ToolCall {
                time,
                id: id(),
                name: match what["namespace"].as_str() {
                    Some(space) => format!("{space}.{name}"),
                    None => name.to_string(),
                },
            })
        }
        ("response_item", "function_call_output" | "custom_tool_call_output") => {
            Some(Entry::ToolOutput { id: id(), text: blocks_text(&what["output"]) })
        }
        ("response_item", "local_shell_call") => Some(Entry::ToolCall { time, id: id(), name: "shell".into() }),
        ("response_item", "web_search_call") => Some(Entry::ToolCall { time, id: id(), name: "web_search".into() }),
        ("response_item", "image_generation_call") => {
            Some(Entry::ToolCall { time, id: id(), name: "image_generation".into() })
        }
        ("response_item", kind) => {
            out.unknown = !QUIET_ITEMS.contains(&kind);
            None
        }
        (kind, _) => {
            out.unknown = !QUIET.contains(&kind);
            None
        }
    };
    out.entries.extend(entry.filter(|e| !matches!(e, Entry::Message { text, .. } if text.trim().is_empty())));
    Some(out)
}
