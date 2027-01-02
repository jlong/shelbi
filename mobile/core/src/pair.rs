//! The one exchange with a machine's pairing command.
//!
//! The phone signs in with the code's one-time key, which can only run
//! `shelbi remote pair-accept` (sshd runs that whatever the phone asks for),
//! sends one [`PairRequest`] line with its name and public key, and reads
//! one [`PairAnswer`] line. From then on it signs in with its own key, which
//! can only run `shelbi relay`. See docs: Engineering/phone-pairing.md.

use std::time::Duration;

use shelbi_remote_api::pairing::{PairAnswer, PairRequest, PairingCode, MAX_REQUEST_LEN};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

use crate::hostkey::KnownKey;
use crate::ssh::{self, SignIn, Target};
use crate::state::Failure;

/// How long the pairing command has to answer.
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

/// The command sent. sshd runs the one-time key's own command instead, so
/// this only names what is expected.
const PAIR_COMMAND: &str = "shelbi remote pair-accept";

/// Why pairing didn't go through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairError {
    /// Reaching or signing in failed.
    Connection(Failure),
    /// The one-time key was refused: used already, expired or cancelled.
    CodeRefused,
    /// The machine answered, and said no. Its sentence.
    Refused(String),
    /// The answer didn't come or didn't read.
    NoAnswer(String),
}

/// Pair with the machine `code` names, sending `request`. Answers the
/// machine's answer (its `ok` is true) and the address that answered.
pub async fn pair(
    code: &PairingCode,
    request: &PairRequest,
    cancel: &CancellationToken,
) -> Result<(PairAnswer, String), PairError> {
    let seed = code
        .one_time_key
        .as_deref()
        .ok_or_else(|| PairError::NoAnswer("the code has no key".into()))?;
    let key = ssh::one_time_key(seed).map_err(PairError::NoAnswer)?;
    let target = Target {
        addresses: code.addresses.clone(),
        port: code.port,
        user: code.user.clone(),
        host_keys: code.host_keys.iter().map(KnownKey::from).collect(),
    };
    let session = match ssh::open(&target, SignIn::OneTime(Box::new(key)), cancel).await {
        Ok(s) => s,
        Err(Failure::SignInRefused { .. }) => return Err(PairError::CodeRefused),
        Err(f) => return Err(PairError::Connection(f)),
    };
    let result = exchange(&session, request).await;
    session.close().await;
    let answer = result?;
    if !answer.ok {
        let why = if answer.error.is_empty() {
            "The machine didn't pair this phone.".to_string()
        } else {
            answer.error.clone()
        };
        return Err(PairError::Refused(why));
    }
    Ok((answer, session.address.clone()))
}

async fn exchange(session: &ssh::Session, request: &PairRequest) -> Result<PairAnswer, PairError> {
    let mut exec = ssh::exec(session, PAIR_COMMAND)
        .await
        .map_err(PairError::Connection)?;
    let mut line =
        serde_json::to_string(request).map_err(|e| PairError::NoAnswer(e.to_string()))?;
    line.push('\n');
    if line.len() > MAX_REQUEST_LEN {
        return Err(PairError::NoAnswer("the phone's name is too long".into()));
    }
    exec.input
        .write_all(line.as_bytes())
        .await
        .map_err(|e| PairError::NoAnswer(e.to_string()))?;
    exec.input
        .flush()
        .await
        .map_err(|e| PairError::NoAnswer(e.to_string()))?;
    let mut reader = BufReader::new(&mut exec.output);
    let mut answer = String::new();
    let read = tokio::time::timeout(ANSWER_TIMEOUT, reader.read_line(&mut answer)).await;
    match read {
        Err(_) => {
            return Err(PairError::NoAnswer(
                "the machine didn't answer in time".into(),
            ))
        }
        Ok(Err(e)) => return Err(PairError::NoAnswer(e.to_string())),
        Ok(Ok(_)) => {}
    }
    if answer.trim().is_empty() {
        let (_, stderr) = exec.ended(Duration::from_secs(2)).await;
        let said = stderr
            .lines()
            .map(str::trim)
            .rfind(|l| !l.is_empty())
            .unwrap_or("it closed without a word")
            .to_string();
        return Err(PairError::NoAnswer(said));
    }
    serde_json::from_str(answer.trim())
        .map_err(|_| PairError::NoAnswer(format!("it answered {}", answer.trim())))
}
