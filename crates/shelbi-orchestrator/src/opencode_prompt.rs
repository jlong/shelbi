//! The first prompt of an OpenCode pane reopened on a session it already has.
//!
//! OpenCode submits `--prompt` by itself only into a session with no
//! conversation. On any other it fills the composer and waits for Enter, so an
//! agent resumed with `--prompt` sits idle on it (seen in 2.6.6). A launch that
//! may be reopening a session therefore asks OpenCode whether it exists
//! ([`session_state`]). A session OpenCode doesn't know is a new one and keeps
//! `--prompt`; any other launch leaves the flag out and hands the prompt over
//! once the pane is up ([`deliver`]), through the plugin's inbox as `shelbi
//! send` does.
//!
//! The plugin's ack is the proof that it landed. A prompt that had to be
//! pasted instead, or that the plugin took and never acked, counts only once
//! OpenCode says the session started a turn after the launch (`time.busy` of
//! `session.get`); otherwise it's reported as undelivered.

use std::path::Path;
use std::time::{Duration, Instant};

use shelbi_core::{Host, Result};

use crate::session_backend::SessionTarget;
use crate::submit::{self, InboxSend, SubmitStatus};

/// Upper bound on one `opencode api` call (it starts a private server; about
/// half a second when all is well).
const PROBE_DEADLINE: Duration = Duration::from_secs(10);

/// How long an unacked or pasted prompt has to start a turn.
const TURN_WAIT: Duration = Duration::from_secs(10);
const TURN_POLL: Duration = Duration::from_millis(500);

/// What OpenCode knows about a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SessionState {
    /// It has no such session: the launch creates it.
    Missing,
    /// `last_turn` is when its newest turn started (OpenCode's clock, in
    /// milliseconds), or `None` before its first.
    Exists { last_turn: Option<i64> },
    /// OpenCode couldn't be asked.
    Unknown(String),
}

impl SessionState {
    /// Whether the launch may find a conversation there, so `--prompt` can't
    /// be relied on. An unanswered question counts: the inbox works either
    /// way, `--prompt` doesn't.
    pub(crate) fn may_exist(&self) -> bool {
        !matches!(self, SessionState::Missing)
    }

    /// Whether `self` has a turn that `before` didn't. An unknown on either
    /// side proves nothing.
    fn has_new_turn_since(&self, before: &SessionState) -> bool {
        let SessionState::Exists { last_turn: Some(now) } = self else {
            return false;
        };
        match before {
            SessionState::Missing => true,
            SessionState::Exists { last_turn } => last_turn.is_none_or(|then| *now > then),
            SessionState::Unknown(_) => false,
        }
    }
}

/// Ask OpenCode on `host` about `session`, through a login shell so it finds
/// `command` on the same PATH the pane does, and on a private server so the
/// user's background service is never touched.
pub(crate) fn session_state(host: &Host, command: &str, session: &str) -> SessionState {
    match crate::git::run_login_shell_script_with_deadline(host, &probe_script(command, session), PROBE_DEADLINE) {
        Ok(out) => parse_probe(
            out.status.success(),
            &String::from_utf8_lossy(&out.stdout),
            &String::from_utf8_lossy(&out.stderr),
        ),
        Err(e) => SessionState::Unknown(e.to_string()),
    }
}

fn probe_script(command: &str, session: &str) -> String {
    format!(
        "OPENCODE_DISABLE_AUTOUPDATE=1 exec {command} api --standalone session.get --param {param}",
        command = shelbi_agent::shell_escape(command),
        param = shelbi_agent::shell_escape(&format!("sessionID={session}")),
    )
}

fn parse_probe(ok: bool, stdout: &str, stderr: &str) -> SessionState {
    if stdout.contains("SessionNotFoundError") || stderr.contains("SessionNotFoundError") {
        return SessionState::Missing;
    }
    // The user's shell may print something of its own first.
    let session = stdout
        .find("{\"data\"")
        .and_then(|at| serde_json::Deserializer::from_str(&stdout[at..]).into_iter::<serde_json::Value>().next())
        .and_then(|value| value.ok())
        .filter(|value| value["data"]["id"].is_string());
    match session {
        Some(value) if ok => SessionState::Exists { last_turn: value["data"]["time"]["busy"].as_i64() },
        _ => {
            let said = if stderr.trim().is_empty() { stdout } else { stderr };
            SessionState::Unknown(said.trim().lines().last().unwrap_or("no answer").to_string())
        }
    }
}

/// A pane just launched on a session that may have a conversation.
pub(crate) struct ReopenedPane<'a> {
    pub host: &'a Host,
    pub addr: &'a SessionTarget,
    /// The pane's launch directory, which holds the plugin's inbox.
    pub workdir: &'a Path,
    /// The OpenCode command the pane runs.
    pub command: &'a str,
    pub session: &'a str,
    /// The session as it was before the launch.
    pub before: &'a SessionState,
    /// Whether the pane's plugin has reported in.
    pub plugin_up: bool,
}

/// Whether the first prompt went in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FirstPrompt {
    /// It did; `detail` says how, as an `events.log` token.
    Started { detail: String },
    /// No proof that it did. `why` is for a person.
    Undelivered { detail: &'static str, why: String },
}

/// Hand `text` to the session as its next prompt, once, and say whether it
/// landed. Blocks until it's known: about a second with the plugin up.
pub(crate) fn deliver(pane: &ReopenedPane<'_>, text: &str) -> FirstPrompt {
    let sent = if pane.plugin_up {
        submit::send_through_opencode_inbox(pane.host, pane.addr, pane.workdir, text)
    } else {
        // Nothing reads the inbox.
        submit::deliver_text(pane.host, pane.addr, text).map(|()| InboxSend {
            status: SubmitStatus::DeliveredUnverified { detail: "plugin_silent_paste" },
            degraded: Some(crate::workspace::OPENCODE_PLUGIN_SILENT_REASON),
            delivery_id: String::new(),
        })
    };
    verdict(sent, || {
        let deadline = Instant::now() + TURN_WAIT;
        loop {
            if session_state(pane.host, pane.command, pane.session).has_new_turn_since(pane.before) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(TURN_POLL);
        }
    })
}

/// What a send came to. `turn_started` is asked only when the send itself
/// proves nothing.
fn verdict(sent: Result<InboxSend>, turn_started: impl FnOnce() -> bool) -> FirstPrompt {
    let sent = match sent {
        Ok(sent) => sent,
        Err(e) => {
            return FirstPrompt::Undelivered {
                detail: "opencode_paste_failed",
                why: format!("it couldn't be typed into the pane: {e}"),
            }
        }
    };
    if let SubmitStatus::Submitted { detail } = sent.status {
        return FirstPrompt::Started { detail: detail.to_string() };
    }
    let started = turn_started();
    match (sent.degraded, started) {
        (Some(reason), true) => FirstPrompt::Started { detail: format!("pasted_turn_started reason={reason}") },
        (None, true) => FirstPrompt::Started { detail: "inbox_unacked_turn_started".to_string() },
        (Some(reason), false) => FirstPrompt::Undelivered {
            detail: "opencode_paste_unconfirmed",
            why: format!("Shelbi's plugin didn't take it ({reason}), and pasting it started no turn"),
        },
        (None, false) => FirstPrompt::Undelivered {
            detail: "opencode_inbox_unacked",
            why: "Shelbi's plugin took it and never confirmed it, and no turn started".to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_core::Error;

    fn exists(last_turn: impl Into<Option<i64>>) -> SessionState {
        SessionState::Exists { last_turn: last_turn.into() }
    }

    #[test]
    fn the_probe_asks_a_private_server_for_one_session() {
        assert_eq!(
            probe_script("opencode", "ses_shelbi0123"),
            "OPENCODE_DISABLE_AUTOUPDATE=1 exec opencode api --standalone session.get --param sessionID=ses_shelbi0123"
        );
        assert!(probe_script("/opt/my tools/opencode", "ses_x").contains("exec '/opt/my tools/opencode' api"));
    }

    /// Answers of OpenCode 2.6.6, shortened.
    #[test]
    fn the_probe_tells_a_missing_session_from_one_it_couldnt_ask_about() {
        let missing = r#"{"_tag":"SessionNotFoundError","sessionID":"ses_x","message":"Session not found: ses_x"}"#;
        assert_eq!(parse_probe(false, missing, "HTTP 404 Not Found\n"), SessionState::Missing);

        let ran = r#"{"data":{"id":"ses_x","outcome":"failed","time":{"created":1,"updated":3,"busy":2,"idle":3}}}"#;
        assert_eq!(parse_probe(true, ran, ""), exists(2));
        let chatty = format!("Welcome back {{you}}\n{ran}\n");
        assert_eq!(parse_probe(true, &chatty, ""), exists(2));
        let unused = r#"{"data":{"id":"ses_x","time":{"created":1,"updated":1}}}"#;
        assert_eq!(parse_probe(true, unused, ""), exists(None));

        let gone = parse_probe(false, "", "sh: opencode: command not found\n");
        assert_eq!(gone, SessionState::Unknown("sh: opencode: command not found".into()));
        assert_eq!(parse_probe(true, "", ""), SessionState::Unknown("no answer".into()));
    }

    #[test]
    fn only_a_session_opencode_denies_keeps_the_prompt_flag() {
        assert!(!SessionState::Missing.may_exist());
        assert!(exists(None).may_exist());
        assert!(exists(5).may_exist());
        assert!(SessionState::Unknown("timed out".into()).may_exist());
    }

    #[test]
    fn a_new_turn_is_one_that_started_after_the_launch() {
        let unknown = SessionState::Unknown("timed out".into());
        assert!(exists(6).has_new_turn_since(&exists(5)));
        assert!(exists(6).has_new_turn_since(&exists(None)));
        assert!(exists(6).has_new_turn_since(&SessionState::Missing));
        assert!(!exists(5).has_new_turn_since(&exists(5)));
        assert!(!exists(None).has_new_turn_since(&exists(None)));
        assert!(!exists(6).has_new_turn_since(&unknown));
        assert!(!unknown.has_new_turn_since(&exists(5)));
    }

    #[test]
    fn a_prompt_counts_only_with_an_ack_or_a_turn() {
        let sent = |status, degraded| Ok(InboxSend { status, degraded, delivery_id: String::new() });
        let pasted = SubmitStatus::DeliveredUnverified { detail: "inbox_fallback_paste" };
        let silent = Some("opencode-inbox-silent");

        // The ack is enough: OpenCode isn't asked again.
        let acked = verdict(sent(SubmitStatus::Submitted { detail: "inbox_admitted" }, None), || panic!("asked"));
        assert_eq!(acked, FirstPrompt::Started { detail: "inbox_admitted".into() });

        // Pasted, or taken and never acked: only a turn proves it.
        assert_eq!(
            verdict(sent(pasted, silent), || true),
            FirstPrompt::Started { detail: "pasted_turn_started reason=opencode-inbox-silent".into() }
        );
        assert_eq!(
            verdict(sent(SubmitStatus::Unconfirmed, None), || true),
            FirstPrompt::Started { detail: "inbox_unacked_turn_started".into() }
        );
        for (status, degraded, expected) in [
            (pasted, silent, "opencode_paste_unconfirmed"),
            (SubmitStatus::Unconfirmed, None, "opencode_inbox_unacked"),
        ] {
            let lost = verdict(sent(status, degraded), || false);
            assert!(matches!(lost, FirstPrompt::Undelivered { detail, .. } if detail == expected), "{lost:?}");
        }
        let failed = verdict(Err(Error::Other("no live session".into())), || panic!("asked"));
        assert!(
            matches!(&failed, FirstPrompt::Undelivered { detail: "opencode_paste_failed", why } if why.contains("no live session")),
            "{failed:?}"
        );
    }
}
