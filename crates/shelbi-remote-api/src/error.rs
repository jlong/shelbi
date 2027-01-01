//! Why a request failed.

use serde::{Deserialize, Serialize};

use crate::features::MissingFeature;
use crate::models::IssueRevision;

/// What kind of failure, for the client to act on. The message says it for a
/// person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// The call's feature isn't agreed: [`RemoteError::missing`] says why.
    FeatureMissing,
    /// A write's expected state is out of date. Nothing was changed; read
    /// again and retry.
    Stale,
    /// What the call names isn't there.
    NotFound,
    /// The hub won't do it for this connection (another project than the one
    /// it was opened for, or something no remote client may do).
    NotAllowed,
    /// The call didn't make sense (a missing argument).
    BadRequest,
    /// A method the hub doesn't know.
    UnknownMethod,
    /// The hub tried, and it didn't work.
    Failed,
    /// The answer is past [`crate::MAX_MESSAGE_LEN`], so it can't be sent.
    TooLarge,
    /// A kind this build doesn't know.
    #[serde(other)]
    Other,
}

/// What the out-of-date state was, when it is an issue's.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Stale {
    /// What the client said it saw.
    #[serde(default)]
    pub expected: Option<IssueRevision>,
    /// What it is now.
    #[serde(default)]
    pub actual: Option<IssueRevision>,
    /// For an accept: the commit the client reviewed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_head: Option<String>,
    /// For an accept: the commit the branch is at now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_head: Option<String>,
}

/// A failed request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteError {
    pub kind: ErrorKind,
    /// A sentence a person understands.
    pub message: String,
    /// For [`ErrorKind::FeatureMissing`]: which, and why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing: Option<Box<MissingFeature>>,
    /// For [`ErrorKind::Stale`] on an issue: what was seen and what is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale: Option<Box<Stale>>,
}

impl RemoteError {
    /// A failure of `kind`, in words.
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        RemoteError {
            kind,
            message: message.into(),
            missing: None,
            stale: None,
        }
    }

    /// [`ErrorKind::Failed`].
    pub fn failed(message: impl Into<String>) -> Self {
        RemoteError::new(ErrorKind::Failed, message)
    }

    /// [`ErrorKind::FeatureMissing`], explained.
    pub fn missing(missing: MissingFeature) -> Self {
        RemoteError {
            kind: ErrorKind::FeatureMissing,
            message: missing.explain(),
            missing: Some(Box::new(missing)),
            stale: None,
        }
    }

    /// [`ErrorKind::Stale`] for issue `id`, which the client saw at `expected`
    /// and is at `actual` now.
    pub fn stale_issue(id: &str, expected: IssueRevision, actual: IssueRevision) -> Self {
        let message = if expected.status != actual.status {
            format!(
                "{id} moved to {} since you last looked (you saw it in {}). Nothing was changed: refresh and try again.",
                actual.status, expected.status
            )
        } else {
            format!("{id} changed since you last looked. Nothing was changed: refresh and try again.")
        };
        RemoteError {
            kind: ErrorKind::Stale,
            message,
            missing: None,
            stale: Some(Box::new(Stale {
                expected: Some(expected),
                actual: Some(actual),
                ..Stale::default()
            })),
        }
    }

    /// [`ErrorKind::Stale`] for review `id`, whose branch the client reviewed
    /// at `expected` and is at `actual` now (either empty: no commit could be
    /// named).
    pub fn stale_head(id: &str, expected: &str, actual: &str) -> Self {
        let short = |sha: &str| sha.chars().take(7).collect::<String>();
        let message = match (expected.is_empty(), actual.is_empty()) {
            (true, false) => format!(
                "{id}'s changes can be read now, and you haven't seen them. Nothing was changed: refresh and review them first."
            ),
            (false, true) => format!(
                "{id}'s changes can't be read any more, so Shelbi can't tell they're what you reviewed. Nothing was changed."
            ),
            _ => format!(
                "{id} has new commits since you reviewed it (you saw {}, it's at {}). Nothing was changed: refresh and review them first.",
                short(expected),
                short(actual)
            ),
        };
        RemoteError {
            kind: ErrorKind::Stale,
            message,
            missing: None,
            stale: Some(Box::new(Stale {
                expected_head: Some(expected.to_string()),
                actual_head: Some(actual.to_string()),
                ..Stale::default()
            })),
        }
    }
}

impl std::fmt::Display for RemoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RemoteError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn rev(status: &str, at: &str) -> IssueRevision {
        IssueRevision {
            status: status.into(),
            updated_at: at.into(),
        }
    }

    #[test]
    fn a_stale_write_says_what_moved_in_words() {
        let e = RemoteError::stale_issue("web-12", rev("in-progress", "a"), rev("review", "b"));
        assert_eq!(
            e.message,
            "web-12 moved to review since you last looked (you saw it in in-progress). Nothing was changed: refresh and try again."
        );
        let e = RemoteError::stale_issue("web-12", rev("review", "a"), rev("review", "b"));
        assert_eq!(e.message, "web-12 changed since you last looked. Nothing was changed: refresh and try again.");
        assert_eq!(e.kind, ErrorKind::Stale);
    }

    #[test]
    fn a_moved_head_says_so_in_words() {
        let e = RemoteError::stale_head("web-1", "abcdef0123", "9876543210");
        assert_eq!(
            e.message,
            "web-1 has new commits since you reviewed it (you saw abcdef0, it's at 9876543). Nothing was changed: refresh and review them first."
        );
        assert_eq!(e.stale.unwrap().actual_head.as_deref(), Some("9876543210"));
    }

    #[test]
    fn an_unknown_kind_reads_as_other() {
        let e: RemoteError = serde_json::from_str(r#"{"kind":"gremlins","message":"m","extra":1}"#).unwrap();
        assert_eq!(e.kind, ErrorKind::Other);
    }
}
