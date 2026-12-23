//! Messages for a worker that has already ended its turn.
//!
//! `shelbi message` appends to the task's log in the worker's worktree, and the
//! worker's Stop hook reads the log when a turn ends. A worker idle at its
//! prompt has no turn to end, so its unread lines would wait for whatever wakes
//! it next. The poller sends them as a prompt instead ([`deliver_unread`]),
//! then moves the same cursor the hook reads and acks each message, so a message
//! arrives once whichever of the two gets to it.
//!
//! A message a dialog kept out of the session waits in the same log
//! (`agent_send` puts it there) and is delivered here or by the hook,
//! whichever comes first once the dialog closes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use shelbi_core::{Host, Machine, Project, WorkspaceSpec};

use crate::agent_send::PaneSend;
use crate::session_backend::{backend, SessionBackend, SessionTarget};

/// Print the unread part of `$1/$2.log`: the cursor as stored, the number of
/// complete lines, then the unread lines. Prints nothing when there is nothing
/// to read or no session has opened the channel. The rules are the Stop hook's
/// (`MESSAGE_DRAIN_STOP_SH`), except that it changes nothing.
const READ_UNREAD_SH: &str = r#"LOG=$1/$2.log
CURSOR=$(cat "$1/$2.cursor" 2>/dev/null)
[ -f "$LOG" ] || exit 0
case "$CURSOR" in ''|*[!0-9]*|0) exit 0 ;; esac
TOTAL=$(($(wc -l < "$LOG")))
NEXT=$CURSOR
[ "$NEXT" -le $((TOTAL + 1)) ] || NEXT=1
[ "$NEXT" -le "$TOTAL" ] || exit 0
echo "$CURSOR $TOTAL"
tail -n +"$NEXT" "$LOG" | head -n $((TOTAL - NEXT + 1))
"#;

/// Move the cursor from `$3` to `$4`, unless a drain moved it first.
const ADVANCE_SH: &str = r#"CURSOR=$1/$2.cursor
[ "$(cat "$CURSOR" 2>/dev/null)" = "$3" ] || exit 0
echo "$4" > "$CURSOR.hub" && mv "$CURSOR.hub" "$CURSOR"
"#;

/// How long a batch that couldn't be sent is left alone. Trying again on every
/// poll would stack copies of it in a wedged input box. The messages stay in
/// the log, so a turn that ends meanwhile still delivers them.
const RETRY_AFTER: Duration = Duration::from_secs(5 * 60);

/// The last batch that failed, by messages dir: its first message and when.
static FAILED: LazyLock<Mutex<HashMap<PathBuf, (String, Instant)>>> = LazyLock::new(Default::default);

/// The unread part of a task's log.
#[derive(Debug, PartialEq, Eq)]
struct Unread {
    /// The cursor as it was read, and the one that follows this batch.
    cursor: String,
    next: u64,
    lines: Vec<String>,
}

impl Unread {
    fn parse(out: &str) -> Option<Self> {
        let (head, body) = out.split_once('\n')?;
        let (cursor, total) = head.split_once(' ')?;
        let lines: Vec<String> = body.lines().map(str::to_string).collect();
        Some(Unread { cursor: cursor.to_string(), next: total.trim().parse::<u64>().ok()? + 1, lines })
            .filter(|unread| !unread.lines.is_empty())
    }

    /// The prompt that carries the batch: each message under a line that says
    /// where it's from, in the order they were sent.
    fn prompt(&self) -> String {
        let parts: Vec<String> = self
            .lines
            .iter()
            .map(|line| {
                let Ok(message) = serde_json::from_str::<serde_json::Value>(line) else {
                    return format!("Shelbi message: {line}");
                };
                let text = |key: &str| message.get(key).and_then(|v| v.as_str()).unwrap_or_default();
                let kind = match (text("kind"), text("in_response_to")) {
                    ("", _) => "message".to_string(),
                    (kind, "") => kind.to_string(),
                    (kind, question) => format!("{kind} to your question {question}"),
                };
                format!("Shelbi message ({kind}): {}", text("body"))
            })
            .collect();
        parts.join("\n\n")
    }

    fn message_ids(&self) -> Vec<String> {
        self.lines
            .iter()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter_map(|message| Some(message.get("msg_id")?.as_str()?.to_string()))
            .collect()
    }
}

fn read_unread(host: &Host, dir: &Path, task: &str) -> Option<Unread> {
    let out = shelbi_ssh::run(host, ["sh", "-c", READ_UNREAD_SH, "sh", &dir.to_string_lossy(), task]).ok()?;
    Unread::parse(&String::from_utf8_lossy(&out.stdout))
}

fn advance(host: &Host, dir: &Path, task: &str, unread: &Unread) -> std::io::Result<()> {
    let next = unread.next.to_string();
    let out = shelbi_ssh::run(
        host,
        ["sh", "-c", ADVANCE_SH, "sh", &dir.to_string_lossy(), task, &unread.cursor, &next],
    )?;
    if out.status.success() {
        return Ok(());
    }
    Err(std::io::Error::other(String::from_utf8_lossy(&out.stderr).trim().to_string()))
}

/// Send `task`'s unread messages to the worker idle at its prompt in
/// `workspace`. The caller has just seen it idle; that is checked again under
/// the workspace's lock, and a busy workspace is left for the next poll.
/// Blocks for as long as a verified send takes.
pub(crate) fn deliver_unread(
    project: &Project,
    workspace: &WorkspaceSpec,
    machine: &Machine,
    host: &Host,
    addr: &SessionTarget,
    task: &str,
) {
    let dir = crate::workspace::workspace_worktree(machine, workspace).join(".shelbi").join("messages");
    let Some(runner) = project.default_runner_spec() else {
        return;
    };
    if read_unread(host, &dir, task).is_none() {
        return;
    }
    let Ok(Some(_lock)) = shelbi_state::try_lock_workspace(&project.name, &workspace.name) else {
        return;
    };
    // Whoever held the lock may have drained the log, started a turn, or put
    // another task on the slot.
    let idle = backend().snapshot(host, addr).is_ok_and(|screen| {
        crate::ready::is_input_ready(&screen) && !crate::ready::is_claude_working(&screen)
    });
    if !idle || crate::poller::current_task_for(project, &workspace.name).as_deref() != Some(task) {
        return;
    }
    let Some(unread) = read_unread(host, &dir, task) else {
        return;
    };
    let first = unread.lines[0].clone();
    let mut failed = FAILED.lock().unwrap_or_else(|p| p.into_inner());
    if failed.get(&dir).is_some_and(|(batch, at)| *batch == first && at.elapsed() < RETRY_AFTER) {
        return;
    }
    failed.remove(&dir);
    drop(failed);

    let why = match crate::agent_send::send_to_pane(host, addr, runner, &unread.prompt()) {
        // A dialog opened over the prompt. The batch goes once it closes.
        Ok(PaneSend::Blocked { .. }) => return,
        Ok(sent) if sent.landed() => {
            if let Err(e) = advance(host, &dir, task, &unread) {
                tracing::warn!(workspace = %workspace.name, task, error = %e, "messages delivered, but their cursor didn't move; they may arrive again");
            }
            for id in unread.message_ids() {
                if let Err(e) = shelbi_state::append_message_ack_event(&id, task, "worker") {
                    tracing::warn!(workspace = %workspace.name, task, error = %e, "couldn't record a delivered message");
                }
            }
            return;
        }
        Ok(_) => "unconfirmed".to_string(),
        Err(e) => e.to_string(),
    };
    tracing::warn!(workspace = %workspace.name, task, reason = %why, "messages for an idle worker not confirmed; leaving them on its log");
    let _ = shelbi_state::append_send_event(&project.name, &workspace.name, "stuck", "idle_message_unconfirmed");
    FAILED.lock().unwrap_or_else(|p| p.into_inner()).insert(dir, (first, Instant::now()));
}

// The scripts run under a POSIX sh, as they do on a worker's machine.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    struct Log(tempfile::TempDir);

    impl Log {
        fn new(log: &str, cursor: Option<&str>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("t.log"), log).unwrap();
            if let Some(cursor) = cursor {
                std::fs::write(dir.path().join("t.cursor"), cursor).unwrap();
            }
            Log(dir)
        }
        fn read(&self) -> Option<Unread> {
            read_unread(&Host::Local, self.0.path(), "t")
        }
        fn cursor(&self) -> String {
            std::fs::read_to_string(self.0.path().join("t.cursor")).unwrap().trim().to_string()
        }
    }

    #[test]
    fn reads_whole_lines_past_the_cursor_and_moves_it_once() {
        let log = Log::new("{\"msg_id\":\"m-1\"}\n{\"msg_id\":\"m-2\"}\n{\"msg_id\":\"m-3\"}\n{\"msg_id\":", Some("2\n"));
        let unread = log.read().expect("two unread");
        assert_eq!(unread.message_ids(), ["m-2", "m-3"], "the torn line waits");
        advance(&Host::Local, log.0.path(), "t", &unread).unwrap();
        assert_eq!(log.cursor(), "4");
        assert_eq!(log.read(), None);

        // The hook drained first: its cursor stands.
        std::fs::write(log.0.path().join("t.cursor"), "9\n").unwrap();
        advance(&Host::Local, log.0.path(), "t", &unread).unwrap();
        assert_eq!(log.cursor(), "9");
    }

    #[test]
    fn a_log_no_session_opened_is_history() {
        assert_eq!(Log::new("{\"msg_id\":\"m-1\"}\n", None).read(), None);
        assert_eq!(Log::new("", Some("1\n")).read(), None);
        // A cursor past the end means the log was replaced: read it all.
        assert_eq!(Log::new("{\"msg_id\":\"m-1\"}\n", Some("7\n")).read().unwrap().message_ids(), ["m-1"]);
    }

    #[test]
    fn the_prompt_says_what_each_message_is() {
        let unread = Unread {
            cursor: "1".into(),
            next: 3,
            lines: vec![
                r#"{"msg_id":"m-1","kind":"directive","body":"/stop using the old API"}"#.into(),
                r#"{"msg_id":"m-2","kind":"reply","in_response_to":"q-001","body":"yes"}"#.into(),
            ],
        };
        assert_eq!(
            unread.prompt(),
            "Shelbi message (directive): /stop using the old API\n\n\
             Shelbi message (reply to your question q-001): yes"
        );
    }
}
