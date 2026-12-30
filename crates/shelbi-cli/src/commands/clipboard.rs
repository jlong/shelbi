//! `shelbi clipboard`: the clipboard of the device showing this pane, from a
//! command in it.
//!
//! The command talks to the session it runs in, over that session's own socket
//! ([`shelbi_core::SESSION_SOCK_VAR`]), and the session passes the request to
//! the client that controls the pane (`shelbi_session::clipboard`). The text
//! never touches the PTY, so it is in nobody's scrollback.
//!
//! Away from a session (typically over an `ssh` typed in the pane) a copy still
//! gets there as an OSC 52 on the terminal. A read has no such way: the answer
//! to an OSC 52 would be typed at whatever program reads the terminal next.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use clap::Subcommand;
use shelbi_client::{ClientError, Connection};
use shelbi_proto::{capability, ClipboardOp, ClipboardOutcome, ClipboardReply, ClipboardText, MAX_CLIPBOARD_BYTES};

/// How long a copy may take: nobody is asked.
const COPY_TIMEOUT: Duration = Duration::from_secs(15);

const OLD_SESSION: &str = "this session was started by an older Shelbi, which has no clipboard support. \
     Start it again to use the clipboard from it";

#[derive(Debug, Subcommand)]
pub enum ClipboardCmd {
    /// Copy stdin to the clipboard of the device showing this pane, as
    /// `pbcopy` does on a Mac: `git diff | shelbi clipboard copy`. The pane must
    /// be the one you are in. Text only, up to 1 MB.
    Copy,
    /// Print the text on that device's clipboard, as `pbpaste` does. Shelbi
    /// asks you in the pane first: paste there to allow it, Esc to deny it.
    Paste {
        /// Give up when nobody has answered after this many seconds.
        #[arg(long, value_name = "SECONDS", default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..=3600))]
        timeout: u64,
    },
    /// Print `pbcopy` and `pbpaste` aliases for this shell only:
    /// `eval "$(shelbi clipboard aliases)"`.
    Aliases,
}

pub fn run(cmd: ClipboardCmd) -> Result<()> {
    match cmd {
        ClipboardCmd::Copy => copy(),
        ClipboardCmd::Paste { timeout } => paste(Duration::from_secs(timeout)),
        ClipboardCmd::Aliases => {
            print!("{ALIASES}");
            Ok(())
        }
    }
}

/// The same words in sh, bash, zsh and fish.
const ALIASES: &str = "alias pbcopy='shelbi clipboard copy'\nalias pbpaste='shelbi clipboard paste'\n";

fn copy() -> Result<()> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take(MAX_CLIPBOARD_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .context("reading stdin")?;
    let text = copyable(bytes)?;
    let Some(sock) = session_sock() else {
        return copy_through_terminal(&text);
    };
    let reply = ask(&sock, ClipboardOp::Copy { text: ClipboardText::new(text) }, COPY_TIMEOUT)?;
    if let Some(problem) = problem(&reply) {
        bail!("nothing was copied: {problem}");
    }
    if let Some(note) = said(&reply) {
        eprintln!("shelbi clipboard: {note}");
    }
    Ok(())
}

/// What was piped in, when it can go on a clipboard.
fn copyable(bytes: Vec<u8>) -> Result<String> {
    if bytes.is_empty() {
        bail!("nothing to copy: stdin was empty");
    }
    if bytes.len() > MAX_CLIPBOARD_BYTES {
        bail!("nothing was copied: {}", over_limit());
    }
    String::from_utf8(bytes).map_err(|_| anyhow!("nothing was copied: only UTF-8 text can go on the clipboard"))
}

fn paste(timeout: Duration) -> Result<()> {
    let sock = session_sock().ok_or_else(|| {
        anyhow!(
            "this isn't a Shelbi pane, so there is no clipboard to ask for. Over an `ssh` typed in a pane, run it \
             before the `ssh`, or paste with your terminal's own key"
        )
    })?;
    let reply = ask(&sock, ClipboardOp::Read, timeout)?;
    if let Some(problem) = problem(&reply) {
        bail!("{problem}");
    }
    let text = reply.text.ok_or_else(|| anyhow!("the clipboard's text didn't arrive"))?;
    let mut out = std::io::stdout().lock();
    out.write_all(text.as_str().as_bytes()).and_then(|()| out.flush()).context("writing to stdout")
}

/// The socket of the session this command runs in.
fn session_sock() -> Option<PathBuf> {
    std::env::var_os(shelbi_core::SESSION_SOCK_VAR).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn ask(sock: &std::path::Path, op: ClipboardOp, timeout: Duration) -> Result<ClipboardReply> {
    let read = op == ClipboardOp::Read;
    let (conn, _events) = Connection::open(sock, None, &[capability::CLIPBOARD])
        .map_err(|e| anyhow!("can't reach this pane's session: {e}"))?;
    conn.clipboard(op, timeout).map_err(|e| match e {
        ClientError::Unsupported(_) => anyhow!(OLD_SESSION),
        ClientError::NoReply(_) if read => anyhow!(
            "nobody answered within {} seconds. Shelbi asks in this pane: paste there to allow it. If pasting there \
             types the text instead, your terminal has no bracketed paste, which this needs",
            timeout.as_secs()
        ),
        ClientError::NoReply(_) => anyhow!("the device showing this pane didn't answer. Check its connection and try again"),
        e => anyhow!("this pane's session went away: {e}"),
    })
}

/// What went wrong, and what to do about it. `None` for a reply that is
/// [`ClipboardOutcome::Done`].
fn problem(reply: &ClipboardReply) -> Option<String> {
    let what = match reply.outcome {
        ClipboardOutcome::Done => return None,
        ClipboardOutcome::Denied => "you denied it".into(),
        ClipboardOutcome::NotInFront => {
            "this pane isn't the one you are in. Go to it in Shelbi and run the command again".into()
        }
        ClipboardOutcome::NoClient => {
            "no Shelbi window controls this pane. Open it in the Shelbi app or the TUI, click or type in it, and run \
             the command again"
                .into()
        }
        ClipboardOutcome::Unsupported => said(reply).unwrap_or_else(|| {
            "what shows this pane can't share its clipboard. Open the pane in an up-to-date Shelbi app or TUI \
             (`shelbi attach` can't)"
                .into()
        }),
        ClipboardOutcome::TooLarge => over_limit(),
        ClipboardOutcome::Busy => "another clipboard request from this pane is still waiting for an answer".into(),
        ClipboardOutcome::Empty => "there is no text on the clipboard".into(),
        ClipboardOutcome::NotThisPane => format!(
            "this command doesn't run in the pane its {} names. Run it from the pane itself",
            shelbi_core::SESSION_SOCK_VAR
        ),
        ClipboardOutcome::Unknown => "the answer came from a newer Shelbi than this one. Update Shelbi here".into(),
    };
    Some(what)
}

/// The client's note, as one plain line: it came over the wire.
fn said(reply: &ClipboardReply) -> Option<String> {
    let note: String = reply.note.as_deref()?.chars().filter(|c| !c.is_control()).collect();
    (!note.is_empty()).then_some(note)
}

fn over_limit() -> String {
    format!("the clipboard takes up to {} MB of text", MAX_CLIPBOARD_BYTES / (1024 * 1024))
}

/// Copy with an OSC 52 on the controlling terminal.
#[cfg(unix)]
fn copy_through_terminal(text: &str) -> Result<()> {
    let mut tty = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/tty")
        .map_err(|_| anyhow!("this isn't a Shelbi pane, and there is no terminal to copy through"))?;
    tty.write_all(&shelbi_term::selection::osc52_copy(text))
        .and_then(|()| tty.flush())
        .context("writing to the terminal")?;
    eprintln!("shelbi clipboard: sent to the terminal as OSC 52, which doesn't say whether it was taken");
    Ok(())
}

#[cfg(not(unix))]
fn copy_through_terminal(_text: &str) -> Result<()> {
    bail!("this isn't a Shelbi pane")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_text_within_the_limit_is_copied() {
        assert_eq!(copyable("é\n🦀".into()).unwrap(), "é\n🦀");
        assert!(copyable(vec![b'x'; MAX_CLIPBOARD_BYTES]).is_ok());
        for (bytes, why) in [
            (vec![], "empty"),
            (vec![b'x'; MAX_CLIPBOARD_BYTES + 1], "up to 1 MB"),
            (vec![0xff], "UTF-8"),
        ] {
            assert!(copyable(bytes).unwrap_err().to_string().contains(why), "{why}");
        }
    }

    #[test]
    fn a_clients_note_is_one_plain_line() {
        let reply = ClipboardReply::new(1, ClipboardOutcome::Unsupported).with_note(Some("no\x1b[31m\nway".into()));
        assert_eq!(problem(&reply).as_deref(), Some("no[31mway"));
        assert!(problem(&ClipboardReply::new(1, ClipboardOutcome::Unsupported)).unwrap().contains("up-to-date"));
        assert_eq!(problem(&ClipboardReply::new(1, ClipboardOutcome::Done)), None);
    }
}
