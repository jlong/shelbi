//! OpenCode: its own API, through `opencode api --standalone` (a private
//! server for the one call), on the machine that ran the session.
//!
//! The server is pointed at the real database with `OPENCODE_DB` and gets a
//! throwaway folder for everything else (home, config, data, state, cache), so
//! the user's plugins and MCP servers don't start, and nothing is written to
//! OpenCode's folders. With 2.6.6 the calls used here leave the database byte
//! for byte as it was, a session marked busy included, and call no model.
//!
//! `opencode session export` reads the same data, but only all of it at once;
//! the message list pages back from the newest.

use std::time::Duration;

use serde_json::Value;
use shelbi_core::{Error, Host, Result};

use super::files::Tail;
use super::{blocks_text, millis_of, Entry, Line, Role};

/// Upper bound on one run (each call in it starts a server).
const DEADLINE: Duration = Duration::from_secs(60);
/// The most messages OpenCode gives per page.
const PAGE: usize = 200;
/// What the script prints before the answer, so a login shell's own output
/// isn't read as part of it.
const ANSWER: &str = "SHELBI_OPENCODE_ANSWER";

/// One `opencode api` call on a host.
pub(super) trait Api {
    /// The JSON it answered, or `None` when OpenCode has no database there.
    fn call(&self, args: &[String]) -> Result<Option<Value>>;
}

pub(super) struct LiveApi {
    pub host: Host,
    /// The runner command, `opencode` unless the project says otherwise.
    pub command: String,
}

/// `$1` is the OpenCode command; the rest go to `opencode api --standalone`.
const SCRIPT: &str = r#"data=${XDG_DATA_HOME:-$HOME/.local/share}/opencode
db=${OPENCODE_DB:-$data/opencode.db}
case $db in /*|?:*) ;; *) db=$data/$db ;; esac
[ -f "$db" ] || { echo SHELBI_OPENCODE_ANSWER; exit 0; }
cmd=$1; shift
command -v "$cmd" >/dev/null || { echo "$cmd isn't installed, or isn't on the PATH" >&2; exit 127; }
t=$(mktemp -d) || exit 1
trap 'rm -rf "$t"' EXIT
trap 'exit 1' HUP INT TERM
cd "$t" || exit 1
echo SHELBI_OPENCODE_ANSWER
HOME=$t XDG_CONFIG_HOME=$t/config XDG_DATA_HOME=$t/data XDG_STATE_HOME=$t/state XDG_CACHE_HOME=$t/cache \
OPENCODE_DB=$db OPENCODE_DISABLE_AUTOUPDATE=1 OPENCODE_DISABLE_MODELS_FETCH=1 \
"$cmd" api --standalone "$@" </dev/null"#;

/// The line for the host's login shell, which may not be a POSIX one: it only
/// has to start `sh`.
fn script(command: &str, args: &[String]) -> String {
    let mut line = format!("exec sh -c {} sh {}", shelbi_agent::shell_escape(SCRIPT), shelbi_agent::shell_escape(command));
    for arg in args {
        line.push(' ');
        line.push_str(&shelbi_agent::shell_escape(arg));
    }
    line
}

impl Api for LiveApi {
    fn call(&self, args: &[String]) -> Result<Option<Value>> {
        let line = script(&self.command, args);
        let out = crate::git::run_login_shell_script_with_deadline(&self.host, &line, DEADLINE)
            .map_err(|e| Error::Other(format!("Couldn't ask OpenCode for its sessions: {e}")))?;
        let text = String::from_utf8_lossy(&out.stdout);
        let answer = text.rsplit_once(ANSWER).map(|(_, a)| a.trim()).unwrap_or_default();
        // The answer to a refused call is JSON too, with the reason.
        let value = serde_json::from_str::<Value>(answer).ok();
        if !out.status.success() {
            let why = value
                .as_ref()
                .and_then(|v| v["message"].as_str().map(str::to_string))
                .unwrap_or_else(|| shelbi_ssh::describe_failure(&self.host, &out));
            return Err(Error::Other(format!("Couldn't ask OpenCode for its sessions: {why}")));
        }
        match value {
            Some(value) => Ok(Some(value)),
            None if answer.is_empty() => Ok(None),
            None => Err(Error::Other("OpenCode's answer wasn't JSON.".into())),
        }
    }
}

/// A session as OpenCode lists it.
pub(super) struct Listed {
    pub id: String,
    pub folder: String,
    pub started: Option<chrono::DateTime<chrono::Utc>>,
    pub updated: Option<chrono::DateTime<chrono::Utc>>,
}

/// The newest sessions run in `folder`, archived ones included (Shelbi
/// archives a session once its issue is done).
pub(super) fn sessions(api: &dyn Api, folder: &str) -> Result<Vec<Listed>> {
    let answer = api.call(&call("session.list", &[("directory", folder), ("limit", "200")]))?;
    let rows = answer.as_ref().and_then(|a| a["data"].as_array()).into_iter().flatten();
    Ok(rows
        .filter_map(|row| {
            Some(Listed {
                id: row["id"].as_str()?.to_string(),
                folder: row["location"]["directory"].as_str().unwrap_or(folder).to_string(),
                started: millis_of(&row["time"]["created"]),
                updated: millis_of(&row["time"]["updated"]),
            })
        })
        .collect())
}

fn call(operation: &str, params: &[(&str, &str)]) -> Vec<String> {
    let mut args = vec![operation.to_string()];
    for (key, value) in params {
        args.push("--param".into());
        args.push(format!("{key}={value}"));
    }
    args
}

/// The newest entries of session `id`, going back until `want` are messages.
pub(super) fn last_entries(api: &dyn Api, id: &str, want: usize) -> Result<Tail> {
    let limit = want.clamp(20, PAGE).to_string();
    let mut tail = Tail::default();
    let mut found = 0;
    let mut cursor: Option<String> = None;
    while found < want {
        let from = match &cursor {
            None => ("order", "desc"),
            Some(cursor) => ("cursor", cursor.as_str()),
        };
        let Some(page) = api.call(&call("session.message.list", &[("sessionID", id), ("limit", &limit), from]))? else {
            break;
        };
        let rows = page["data"].as_array().map(Vec::as_slice).unwrap_or_default();
        for row in rows {
            let line = parse(row);
            tail.skipped += usize::from(line.unknown);
            found += line.entries.iter().filter(|e| e.is_message()).count();
            tail.entries.extend(line.entries.into_iter().rev());
            if found >= want {
                break;
            }
        }
        let next = page["cursor"]["next"].as_str().map(str::to_string);
        if rows.is_empty() || next.is_none() || next == cursor {
            break;
        }
        cursor = next;
    }
    tail.entries.reverse();
    Ok(tail)
}

fn parse(row: &Value) -> Line {
    let mut out = Line::default();
    let time = millis_of(&row["time"]["created"]);
    let mut say = |role, text: &str| {
        if !text.trim().is_empty() {
            out.entries.push(Entry::Message { time, role, text: text.to_string() });
        }
    };
    match row["type"].as_str().unwrap_or_default() {
        "user" => say(Role::User, row["text"].as_str().unwrap_or_default()),
        // A command the user ran with `!`.
        "shell" => say(Role::User, &format!("! {}", row["command"].as_str().unwrap_or_default())),
        "assistant" => {
            for part in row["content"].as_array().into_iter().flatten() {
                match part["type"].as_str().unwrap_or_default() {
                    "text" => {
                        let text = part["text"].as_str().unwrap_or_default();
                        if !text.trim().is_empty() {
                            out.entries.push(Entry::Message { time, role: Role::Assistant, text: text.to_string() });
                        }
                    }
                    "tool" => {
                        let id = part["id"].as_str().unwrap_or_default().to_string();
                        out.entries.push(Entry::ToolCall {
                            time: millis_of(&part["time"]["created"]).or(time),
                            id: id.clone(),
                            name: part["name"].as_str().unwrap_or("tool").to_string(),
                        });
                        let text = blocks_text(&part["state"]["content"]);
                        out.entries.push(Entry::ToolOutput { id, text });
                    }
                    "reasoning" => {}
                    _ => out.unknown = true,
                }
            }
        }
        "agent-switched" | "compaction" | "idle" | "location-switched" | "model-switched" | "skill" | "synthetic"
        | "system" => {}
        _ => out.unknown = true,
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_login_shell_only_starts_sh() {
        let line = script("/opt/my tools/opencode", &call("session.list", &[("directory", "/w/it's here")]));
        assert!(line.starts_with("exec sh -c "), "{line}");
        assert!(line.contains("'/opt/my tools/opencode' session.list --param"), "{line}");
        assert!(SCRIPT.contains(&format!("echo {ANSWER}\n")));
    }
}
