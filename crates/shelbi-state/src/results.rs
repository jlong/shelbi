//! The results issues hand off instead of commits, as the hub keeps them.
//!
//! At a ready handoff on a result workflow the hub reads the worker's
//! `.shelbi/result.md` ([`shelbi_core::IssueResult`]) and saves it here, one
//! file per round so a bounced issue keeps its history:
//!
//! ```text
//! ~/.shelbi/projects/<name>/results/<issue>/1.md
//! ~/.shelbi/projects/<name>/results/<issue>/2.md
//! ```
//!
//! The hub's copy is the real one. An issue that lives in a tracker also gets
//! it as a comment; until that post succeeds, a `<n>.comment-pending` file sits
//! beside the round and the poller retries it, so a tracker outage never blocks
//! a handoff (`Plans/standalone-project-workflows.md` §2).

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use shelbi_core::{Error, IssueResult, Result, ResultOutcome};

const DIR: &str = "results";
const PENDING_SUFFIX: &str = ".comment-pending";

/// One saved round of an issue's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedResult {
    /// 1 for the first handoff, then one more per bounce.
    pub round: u32,
    /// The saved file, `results/<issue>/<round>.md`.
    pub path: PathBuf,
    pub result: IssueResult,
    /// The workspace that handed it off.
    pub workspace: Option<String>,
    pub saved_at: DateTime<Utc>,
}

/// The frontmatter of a saved round: the worker's two keys plus what the hub
/// knows about the handoff.
#[derive(Debug, Serialize, Deserialize)]
struct SavedFrontmatter {
    outcome: ResultOutcome,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    links: Vec<String>,
    round: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace: Option<String>,
    saved_at: DateTime<Utc>,
}

/// `results/` under `project`'s state directory.
pub fn results_root(project: &str) -> Result<PathBuf> {
    Ok(crate::project_dir(project)?.join(DIR))
}

/// `results/<issue>/` for `project`.
pub fn results_dir(project: &str, issue: &str) -> Result<PathBuf> {
    crate::validate_task_id(issue)?;
    Ok(results_root(project)?.join(issue))
}

fn round_path(dir: &Path, round: u32) -> PathBuf {
    dir.join(format!("{round}.md"))
}

fn pending_path(dir: &Path, round: u32) -> PathBuf {
    dir.join(format!("{round}{PENDING_SUFFIX}"))
}

/// The round numbers saved in `dir`, ascending.
fn rounds_in(dir: &Path) -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut rounds: Vec<u32> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name();
            let name = name.to_str()?;
            name.strip_suffix(".md")?.parse().ok()
        })
        .filter(|n| *n > 0)
        .collect();
    rounds.sort_unstable();
    rounds
}

/// Save `result`, handed off by `workspace`, as `issue`'s next round and
/// return it. Idempotent: when the latest round already holds the same
/// outcome, links and text (a handoff that saved and then failed to move the
/// card, retried on the next tick), that round is returned and nothing is
/// written.
pub fn save_result(
    project: &str,
    issue: &str,
    workspace: Option<&str>,
    result: &IssueResult,
) -> Result<SavedResult> {
    let dir = results_dir(project, issue)?;
    if let Some(latest) = latest_result(project, issue)? {
        if latest.result == *result {
            return Ok(latest);
        }
    }
    let round = rounds_in(&dir).last().copied().unwrap_or(0) + 1;
    let saved = SavedResult {
        round,
        path: round_path(&dir, round),
        result: result.clone(),
        workspace: workspace.map(str::to_string),
        saved_at: Utc::now(),
    };
    crate::atomic_write(&saved.path, render(&saved)?.as_bytes())?;
    Ok(saved)
}

fn render(saved: &SavedResult) -> Result<String> {
    let front = SavedFrontmatter {
        outcome: saved.result.outcome,
        links: saved.result.links.clone(),
        round: saved.round,
        workspace: saved.workspace.clone(),
        saved_at: saved.saved_at,
    };
    let yaml = yaml_serde::to_string(&front)
        .map_err(|e| Error::Other(format!("serialize result frontmatter: {e}")))?;
    Ok(format!("---\n{yaml}---\n{}\n", saved.result.body))
}

fn read_round(dir: &Path, round: u32) -> Result<SavedResult> {
    let path = round_path(dir, round);
    let text = std::fs::read_to_string(&path)
        .map_err(|e| Error::Other(format!("read {}: {e}", path.display())))?;
    let bad = |why: String| Error::Other(format!("{} isn't a saved result: {why}", path.display()));
    let rest = text.strip_prefix("---\n").ok_or_else(|| bad("no frontmatter".into()))?;
    let end = rest.find("\n---\n").ok_or_else(|| bad("frontmatter never closes".into()))?;
    let front: SavedFrontmatter =
        yaml_serde::from_str(&rest[..end + 1]).map_err(|e| bad(e.to_string()))?;
    let body = rest[end + "\n---\n".len()..].trim().to_string();
    Ok(SavedResult {
        round,
        path,
        result: IssueResult {
            outcome: front.outcome,
            links: front.links,
            body,
        },
        workspace: front.workspace,
        saved_at: front.saved_at,
    })
}

/// Every saved round of `issue`'s result, oldest first. Empty when it has
/// none.
pub fn list_results(project: &str, issue: &str) -> Result<Vec<SavedResult>> {
    let dir = results_dir(project, issue)?;
    rounds_in(&dir).into_iter().map(|n| read_round(&dir, n)).collect()
}

/// `issue`'s latest round, if it has one.
pub fn latest_result(project: &str, issue: &str) -> Result<Option<SavedResult>> {
    let dir = results_dir(project, issue)?;
    match rounds_in(&dir).last() {
        Some(&n) => read_round(&dir, n).map(Some),
        None => Ok(None),
    }
}

/// Mark round `round` of `issue`'s result as waiting to be posted to its
/// tracker.
pub fn mark_comment_pending(project: &str, issue: &str, round: u32) -> Result<()> {
    let dir = results_dir(project, issue)?;
    crate::atomic_write(&pending_path(&dir, round), b"")
}

/// The round was posted (or no longer needs to be).
pub fn clear_comment_pending(project: &str, issue: &str, round: u32) -> Result<()> {
    let dir = results_dir(project, issue)?;
    match std::fs::remove_file(pending_path(&dir, round)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::Io(e)),
    }
}

/// Whether round `round` of `issue`'s result still waits to be posted.
pub fn comment_pending(project: &str, issue: &str, round: u32) -> bool {
    results_dir(project, issue).is_ok_and(|dir| pending_path(&dir, round).exists())
}

/// Every `(issue, round)` in `project` still waiting to be posted, in no
/// particular order.
pub fn pending_comments(project: &str) -> Vec<(String, u32)> {
    let Ok(root) = results_root(project) else {
        return Vec::new();
    };
    let Ok(issues) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for issue in issues.filter_map(|e| e.ok()) {
        let Some(id) = issue.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Ok(files) = std::fs::read_dir(issue.path()) else {
            continue;
        };
        for f in files.filter_map(|e| e.ok()) {
            let name = f.file_name();
            if let Some(round) = name
                .to_str()
                .and_then(|n| n.strip_suffix(PENDING_SUFFIX))
                .and_then(|n| n.parse().ok())
            {
                out.push((id.clone(), round));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_lock::LOCK;

    fn with_home(f: impl FnOnce()) {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = std::env::temp_dir().join(format!(
            "shelbi-results-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&home);
        std::env::set_var("SHELBI_HOME", &home);
        f();
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    fn result(outcome: ResultOutcome, body: &str) -> IssueResult {
        IssueResult {
            outcome,
            links: vec!["docs:Plans/a.md".into()],
            body: body.into(),
        }
    }

    #[test]
    fn rounds_are_saved_in_order_and_read_back() {
        with_home(|| {
            assert!(latest_result("p", "deploy").unwrap().is_none());
            assert!(list_results("p", "deploy").unwrap().is_empty());

            let first = save_result("p", "deploy", Some("bravo"), &result(ResultOutcome::Failed, "Broke.")).unwrap();
            assert_eq!(first.round, 1);
            assert!(first.path.ends_with("results/deploy/1.md"), "{}", first.path.display());
            let second = save_result("p", "deploy", None, &result(ResultOutcome::Succeeded, "Fixed.\n\nMore.")).unwrap();
            assert_eq!(second.round, 2);

            let all = list_results("p", "deploy").unwrap();
            assert_eq!(all.len(), 2);
            assert_eq!(all[0].result.outcome, ResultOutcome::Failed);
            assert_eq!(all[0].workspace.as_deref(), Some("bravo"));
            assert_eq!(all[0].result.links, ["docs:Plans/a.md"]);
            let latest = latest_result("p", "deploy").unwrap().unwrap();
            assert_eq!(latest.round, 2);
            assert_eq!(latest.result.body, "Fixed.\n\nMore.");
            assert_eq!(latest.saved_at, second.saved_at);
        });
    }

    #[test]
    fn saving_the_same_result_again_reuses_its_round() {
        with_home(|| {
            let r = result(ResultOutcome::Succeeded, "Done.");
            assert_eq!(save_result("p", "x", Some("a"), &r).unwrap().round, 1);
            assert_eq!(save_result("p", "x", Some("a"), &r).unwrap().round, 1);
            assert_eq!(list_results("p", "x").unwrap().len(), 1);
        });
    }

    #[test]
    fn pending_comments_are_listed_until_cleared() {
        with_home(|| {
            save_result("p", "x", None, &result(ResultOutcome::Succeeded, "Done.")).unwrap();
            assert!(pending_comments("p").is_empty());
            mark_comment_pending("p", "x", 1).unwrap();
            assert!(comment_pending("p", "x", 1));
            assert_eq!(pending_comments("p"), [("x".to_string(), 1)]);
            // A pending marker isn't a round.
            assert_eq!(list_results("p", "x").unwrap().len(), 1);
            clear_comment_pending("p", "x", 1).unwrap();
            clear_comment_pending("p", "x", 1).unwrap();
            assert!(pending_comments("p").is_empty());
        });
    }

    #[test]
    fn an_issue_id_cant_escape_the_results_dir() {
        with_home(|| {
            assert!(results_dir("p", "../x").is_err());
        });
    }
}
