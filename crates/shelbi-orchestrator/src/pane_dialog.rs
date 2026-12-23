//! Dialogs a runner opens over a worker's session, as a sender sees them.
//!
//! While Claude Code shows a dialog, its input box is gone: text pasted there is
//! swallowed, and the Enter after it answers the dialog. So a send looks first
//! ([`clear_for_send`]). The one dialog Shelbi answers for the user is Claude's
//! offer to set up auto mode ([`close_auto_mode_setup`]), and only ever with
//! Escape. Every other dialog is the user's (or the orchestrator's) to answer,
//! and the message waits for it.

use std::time::{Duration, Instant};

use shelbi_core::{AgentRunnerSpec, Host, Result};

use crate::ready;
use crate::session_backend::{backend, Key, SessionBackend, SessionTarget};

/// How long one Escape gets to close the prompt, and how long the input box
/// gets to come back after it.
const CLOSE_WAIT: Duration = Duration::from_secs(3);
const CLOSE_POLL: Duration = Duration::from_millis(100);

/// The kind of a menu no signature names.
const UNKNOWN_KIND: &str = "unknown";
const UNKNOWN_SETTLE: Duration = Duration::from_secs(1);

/// The kind of dialog `screen` is stopped on, in the vocabulary of
/// `reason=dialog:<kind>`, or `None` when the input box can take a message.
pub fn open_dialog(screen: &str, runner: &AgentRunnerSpec) -> Option<String> {
    ready::detect_blocking_dialog(screen, &runner.effective_dialog_signatures()).or_else(|| {
        ready::is_unknown_selection_dialog(screen).then(|| {
            match ready::detect_usage_limit(screen) {
                Some(_) => "usage-limit",
                None => UNKNOWN_KIND,
            }
            .to_string()
        })
    })
}

/// Make a Claude session ready to take a message: close the auto-mode setup
/// prompt if it's up, and return the kind of any dialog still open. The caller
/// holds the workspace's lock, so the poller isn't closing the prompt as well.
pub fn clear_for_send(host: &Host, addr: &SessionTarget, runner: &AgentRunnerSpec) -> Option<String> {
    let screen = || backend().snapshot(host, addr).unwrap_or_default();
    let mut kind = open_dialog(&screen(), runner)?;
    if kind == UNKNOWN_KIND {
        // Only a guess from the screen's shape, and a frame caught mid-repaint
        // can have that shape, so it has to still be there a moment later.
        std::thread::sleep(UNKNOWN_SETTLE);
        kind = open_dialog(&screen(), runner)?;
    }
    if kind != ready::AUTO_MODE_SETUP_KIND {
        return Some(kind);
    }
    if !close_auto_mode_setup(host, addr) {
        return Some(kind);
    }
    let deadline = Instant::now() + CLOSE_WAIT;
    loop {
        let now = screen();
        if ready::is_input_ready(&now) || Instant::now() >= deadline {
            return open_dialog(&now, runner);
        }
        std::thread::sleep(CLOSE_POLL);
    }
}

/// Decline Claude's auto-mode setup prompt with one Escape. `true` once it's no
/// longer on screen. The caller holds the workspace's lock.
pub fn close_auto_mode_setup(host: &Host, addr: &SessionTarget) -> bool {
    let _injection = backend().injection_lock(addr);
    close_auto_mode_setup_with(
        CLOSE_WAIT,
        CLOSE_POLL,
        || backend().snapshot(host, addr).ok(),
        |key| backend().send_key(host, addr, key),
    )
}

/// [`close_auto_mode_setup`] over injected screen reads and key presses.
///
/// Escape is the only key it can send. Enter and Space accept the prompt or
/// change what it would scan (the user's shell history among them), and that is
/// the user's decision. The screen is read again right before the key, so a
/// prompt that closed meanwhile gets nothing.
fn close_auto_mode_setup_with(
    wait: Duration,
    poll: Duration,
    mut snapshot: impl FnMut() -> Option<String>,
    mut send_key: impl FnMut(Key) -> Result<()>,
) -> bool {
    match snapshot() {
        Some(screen) if ready::is_auto_mode_setup_prompt(&screen) => {}
        Some(_) => return true,
        None => return false,
    }
    if let Err(e) = send_key(Key::Escape) {
        tracing::warn!(error = %e, "couldn't press Escape on Claude's auto-mode setup prompt");
        return false;
    }
    let deadline = Instant::now() + wait;
    loop {
        if snapshot().is_some_and(|screen| !ready::is_auto_mode_setup_prompt(&screen)) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(poll);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const PROMPT: &str = "\
⏺ Waiting on the build.

  Teach auto mode about your environment?
    How you use Claude here     Mixed
  ❯ Also scan shell history     on
    Also scan your other repos  off
    Continue
  ↑/↓ to navigate · space to toggle · esc to cancel";
    const IDLE: &str = "────────\n❯ \n────────\n  ⏵⏵ auto mode on (shift+tab to cycle)";

    /// Close the prompt on a session that shows it until `closes_after` keys
    /// have arrived: whether it closed, and the keys it was sent.
    fn close(first: &str, closes_after: usize) -> (bool, Vec<Key>) {
        let keys = RefCell::new(Vec::new());
        let closed = close_auto_mode_setup_with(
            Duration::from_millis(20),
            Duration::from_millis(1),
            || Some(if keys.borrow().len() >= closes_after { IDLE } else { first }.to_string()),
            |key| {
                keys.borrow_mut().push(key);
                Ok(())
            },
        );
        (closed, keys.into_inner())
    }

    #[test]
    fn the_setup_prompt_is_closed_with_one_escape_and_no_other_key() {
        assert_eq!(close(PROMPT, 1), (true, vec![Key::Escape]));
        // It didn't close: still nothing but the one Escape. The next poll
        // tries again.
        assert_eq!(close(PROMPT, usize::MAX), (false, vec![Key::Escape]));
    }

    #[test]
    fn a_prompt_that_is_already_gone_gets_no_key() {
        assert_eq!(close(IDLE, usize::MAX), (true, vec![]));
        // Nor does a session that couldn't be read.
        let closed = close_auto_mode_setup_with(
            Duration::ZERO,
            Duration::ZERO,
            || None,
            |_| panic!("no key without a screen"),
        );
        assert!(!closed);
    }

    #[test]
    fn an_open_dialog_is_named_and_a_ready_prompt_is_not_one() {
        let claude = AgentRunnerSpec {
            command: "claude".into(),
            flags: vec![],
            prompt_injection: None,
            dialog_signatures: vec![],
            integration: None,
        };
        let kind = |screen: &str| open_dialog(screen, &claude);
        assert_eq!(kind(PROMPT).as_deref(), Some("auto-mode-setup"));
        assert_eq!(
            kind("Do you want to proceed?\n❯ 1. Yes\n  2. No\n Enter to confirm · Esc to cancel").as_deref(),
            Some("permission")
        );
        assert_eq!(kind("Pick a theme\n❯ Dark\n  Light\n ↑/↓ to navigate · esc to cancel").as_deref(), Some("unknown"));
        assert_eq!(
            kind("You've hit your usage limit.\n❯ 1. Stop and wait for limit to reset\n  2. Upgrade your plan").as_deref(),
            Some("usage-limit")
        );
        assert_eq!(kind(IDLE), None);
    }
}
