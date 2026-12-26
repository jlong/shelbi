//! `shelbi issue why <ref>`: why an issue is, or isn't, on the board
//! (`Plans/tracker-matching-rules.md` §5).
//!
//! The answer is worded by [`shelbi_core::matching::IssueWhy`]; this module
//! finds the issue and its facts, cheapest first:
//!
//! 1. the reference itself: a pull request URL, another repository or team
//!    (out of scope), a local issue (board rules don't apply);
//! 2. the scan cache (`tracker-scan.json`): every open issue the last board
//!    read saw, with its facts, so an issue on the board or kept off it by the
//!    rules is explained with no API call;
//! 3. the published index's facts (a scan that couldn't be read);
//! 4. one fresh read through the tracker ([`IssueStore::why_subject`]): a
//!    closed issue, one that joined since the last read, a pull request
//!    number, or a reference that names nothing.
//!
//! Whether an issue is **held**, and the settings it keeps while it is, come
//! from the published index: both depend on the board as last published (plan
//! §3.1, U4).

use shelbi_core::matching::{explain, HeldBy, IssueWhy, WhyOutcome};
use shelbi_core::{IssueTrackerBackend, IssueTrackerConfig, Result};

use crate::board_index::{github_board_repo, read_board_index, BoardIndex};
use crate::board_rules::{
    github_resolution, held_by, own_workflow, read_github_rules_cache, read_tracker_scan, settle, ScanRow,
};
use crate::issue_store::{WhySubject, WhyTarget};
use crate::IssueFile;

/// Why the issue `reference` names is, or isn't, on `project`'s board.
/// `reference` is a Shelbi id, `#123` / `123`, `owner/repo#123`, `ENG-123`,
/// or an issue or pull request URL.
pub fn issue_why(project: &str, reference: &str) -> Result<IssueWhy> {
    let cfg = crate::load_project(project)?.issue_tracker;
    issue_why_with(project, &cfg, reference.trim())
}

/// [`issue_why`] for a caller that holds the tracker config.
pub fn issue_why_with(project: &str, cfg: &IssueTrackerConfig, reference: &str) -> Result<IssueWhy> {
    let with_note = |mut why: IssueWhy| {
        why.note = stays_in_tracker(project, cfg.backend, &why);
        why
    };
    match cfg.backend {
        IssueTrackerBackend::Github => github_why(project, cfg, reference).map(with_note),
        IssueTrackerBackend::Linear => linear_why(project, cfg, reference).map(with_note),
        IssueTrackerBackend::FileSystem | IssueTrackerBackend::Jira => Ok(local_why(project, reference)
            .unwrap_or_else(|| {
                IssueWhy::new(
                    reference,
                    WhyOutcome::Unresolved { problem: format!("no issue `{reference}` on this project's board") },
                )
            })),
    }
}

/// What to add when a rule puts the issue on a workflow that keeps its own
/// issues on Shelbi's board: rules never move an issue between the two (plan
/// §3.7), so this one stays where it is.
fn stays_in_tracker(project: &str, backend: IssueTrackerBackend, why: &IssueWhy) -> Option<String> {
    let workflow = &why.trace.as_ref()?.attrs.workflow.as_ref()?.value;
    let tracked = crate::load_workflow(project, workflow).ok()?.tracked;
    (!tracked).then(|| {
        format!(
            "It stays in {}: {workflow} keeps new issues on Shelbi's board, but a board rule never moves one.",
            crate::issue_move::tracker_title(backend)
        )
    })
}

/// The answer for a local issue (`tasks/<id>.md`), or `None` when `id` isn't
/// one.
fn local_why(project: &str, id: &str) -> Option<IssueWhy> {
    if shelbi_core::validate_task_id(id).is_err() || !crate::split_store::issue_is_local(project, id) {
        return None;
    }
    let mut why = IssueWhy::new(id, WhyOutcome::Local);
    why.id = Some(id.to_string());
    why.title = crate::load_task(project, id).ok().map(|tf| tf.task.title);
    Some(why)
}

/// The status `tf` is in, as its workflow names it ("In Review").
pub fn status_name(project: &str, tf: &IssueFile) -> String {
    let status = tf.task.column.as_str();
    crate::load_project(project)
        .ok()
        .and_then(|p| crate::load_workflow(project, crate::resolve_task_workflow_name(&p, &tf.task)).ok())
        .or_else(|| Some(shelbi_core::default_workflow()))
        .and_then(|w| w.status(status).map(|s| s.name.clone()))
        .unwrap_or_else(|| tf.task.column.default_status_name().to_string())
}

/// What a GitHub reference names.
#[derive(Debug, Clone, PartialEq, Eq)]
enum GhRef {
    /// An issue number in the project's repository.
    Number(i64),
    /// A pull request in the project's repository (a `/pull/` URL).
    Pull(i64),
    /// A Shelbi id.
    Id(String),
    /// Somewhere this board doesn't read: another repository, another tracker.
    Elsewhere(String),
}

/// Parse `reference` against the project's `repo` (`owner/name`).
fn parse_github_ref(repo: &str, reference: &str) -> GhRef {
    let same_repo = |r: &str| r.eq_ignore_ascii_case(repo);
    let number = |s: &str| s.trim_start_matches('#').parse::<i64>().ok().filter(|n| *n > 0);
    if let Some(rest) = reference.strip_prefix("https://").or_else(|| reference.strip_prefix("http://")) {
        let parts: Vec<&str> = rest.trim_end_matches('/').split('/').collect();
        let host = parts.first().copied().unwrap_or("");
        if host.ends_with("linear.app") {
            return GhRef::Elsewhere("Linear".into());
        }
        if let [_, owner, name, kind, n, ..] = parts.as_slice() {
            let place = format!("{owner}/{name}");
            if !same_repo(&place) {
                return GhRef::Elsewhere(place);
            }
            if let Some(n) = number(n.split(['?', '#']).next().unwrap_or("")) {
                match *kind {
                    "pull" | "pulls" => return GhRef::Pull(n),
                    "issues" => return GhRef::Number(n),
                    _ => {}
                }
            }
        }
        return GhRef::Elsewhere(host.to_string());
    }
    if let Some((place, n)) = reference.split_once('#') {
        if place.contains('/') {
            return match number(n) {
                Some(n) if same_repo(place) => GhRef::Number(n),
                _ => GhRef::Elsewhere(place.to_string()),
            };
        }
    }
    if reference.starts_with('#') || reference.bytes().all(|b| b.is_ascii_digit()) {
        if let Some(n) = number(reference) {
            return GhRef::Number(n);
        }
    }
    GhRef::Id(reference.to_string())
}

/// One issue found for an answer: the card (assignment overlay folded), its
/// number, facts and whether it is closed.
struct Found {
    row: ScanRow,
    closed: bool,
}

fn github_why(project: &str, cfg: &IssueTrackerConfig, reference: &str) -> Result<IssueWhy> {
    let Some(gh) = cfg.github.as_ref() else {
        return Err(shelbi_core::Error::InvalidIssueTracker("issue_tracker.github.repo is required".into()));
    };
    let repo = gh.repo.as_str();
    let identity = github_board_repo(repo);
    let target = parse_github_ref(repo, reference);
    let out_of_scope = |place: String| Ok(IssueWhy::new(reference, WhyOutcome::OutOfScope { place }));
    let target = match target {
        GhRef::Elsewhere(place) => return out_of_scope(place),
        GhRef::Pull(n) => {
            let mut why = IssueWhy::new(reference, WhyOutcome::PullRequest);
            why.tracker_ref = Some(format!("#{n}"));
            return Ok(why);
        }
        GhRef::Id(id) => {
            if let Some(why) = local_why(project, &id) {
                return Ok(why);
            }
            shelbi_core::validate_task_id(&id).map_err(|_| {
                shelbi_core::Error::Other(format!(
                    "`{reference}` isn't an issue reference: use a Shelbi id, #123, {repo}#123 or an issue URL"
                ))
            })?;
            GhRef::Id(id)
        }
        other => other,
    };

    let index = read_board_index(project).filter(|i| i.repo.as_deref() == Some(identity.as_str()));
    let scan = read_tracker_scan(project).filter(|s| s.serves(&identity, false)).map(|s| s.issues).unwrap_or_default();
    let assignments = crate::task_assignments(project)?;

    let found = scan
        .iter()
        .find(|r| match &target {
            GhRef::Number(n) => r.number == *n,
            GhRef::Id(id) => r.issue.task.id == *id,
            _ => false,
        })
        .cloned()
        .map(|mut row| {
            row.issue.task.assigned_to = assignments.get(&row.issue.task.id).cloned();
            Found { row, closed: false }
        })
        .or_else(|| index.as_ref().and_then(|i| index_row(i, &target)));
    let mut found = match found {
        Some(f) => f,
        None => {
            let store = crate::issue_store::raw_issue_store_for(project)?;
            let subject = match &target {
                GhRef::Number(n) => store.why_subject(WhyTarget::Number(*n))?,
                GhRef::Id(id) => store.why_subject(WhyTarget::Id(id))?,
                _ => None,
            };
            match subject {
                Some(WhySubject::Issue { row, closed }) => Found { row: *row, closed },
                Some(WhySubject::PullRequest) => {
                    let mut why = IssueWhy::new(reference, WhyOutcome::PullRequest);
                    if let GhRef::Number(n) = target {
                        why.tracker_ref = Some(format!("#{n}"));
                    }
                    return Ok(why);
                }
                Some(WhySubject::Missing) | None => {
                    let problem = match &target {
                        GhRef::Number(n) => format!("no issue #{n} in {repo}"),
                        _ => format!("no issue `{reference}` in {repo} or on Shelbi's board"),
                    };
                    return Ok(IssueWhy::new(reference, WhyOutcome::Unresolved { problem }));
                }
            }
        }
    };

    // An id several open issues have names none of them, and none is on the
    // board, whatever the rules say.
    let shared = index.as_ref().and_then(|i| i.shared_ids.get_key_value(&found.row.issue.task.id));
    if let Some((id, numbers)) = shared.filter(|_| !found.closed) {
        let problem = crate::board_index::shared_id_text(id, numbers);
        return Ok(IssueWhy::new(reference, WhyOutcome::Unresolved { problem }));
    }

    let viewer = index.as_ref().and_then(|i| i.viewer_login.clone());
    let check = read_github_rules_cache(project)
        .filter(|c| c.schema_version == crate::board_rules::GITHUB_RULES_SCHEMA_VERSION && c.repo == repo);
    let res = github_resolution(&gh.rules, viewer.as_deref(), check.as_ref(), &scan);
    let mut trace = explain(&gh.rules, &found.row.facts, &res);
    let id = found.row.issue.task.id.clone();
    let holding = index.as_ref().filter(|i| !found.closed && !trace.on_board && i.held.contains(&id));
    if let Some(index) = holding {
        // It matches nothing now: say what it is being worked under.
        trace.attrs = index.settings.get(&id).cloned().unwrap_or_default();
    }
    settle(project, &mut found.row, &trace.attrs);
    trace.keep_own_workflow(&gh.rules, &found.row.facts, own_workflow(&found.row.issue));
    let held: Option<HeldBy> =
        holding.map(|_| held_by(&found.row.issue, &status_name(project, &found.row.issue)));
    let mut why = IssueWhy::evaluated(reference, trace, held);
    if found.closed {
        why = why.closed();
    }
    why.id = Some(id);
    why.tracker_ref = Some(format!("#{}", found.row.number));
    why.title = Some(found.row.issue.task.title.clone());
    Ok(why)
}

/// An issue on the published board with the facts the index stamped for it
/// (a scan that couldn't be read).
fn index_row(index: &BoardIndex, target: &GhRef) -> Option<Found> {
    let id = match target {
        GhRef::Id(id) => id.clone(),
        GhRef::Number(n) => index.numbers.iter().find(|(_, num)| *num == n).map(|(id, _)| id.clone())?,
        _ => return None,
    };
    let issue = index.board.iter().find(|f| f.task.id == id)?.clone();
    let facts = index.facts.get(&id)?.clone();
    let number = *index.numbers.get(&id)?;
    Some(Found { row: ScanRow { issue, number, facts, entering: false }, closed: false })
}

fn linear_why(project: &str, cfg: &IssueTrackerConfig, reference: &str) -> Result<IssueWhy> {
    let Some(conn) = cfg.linear.as_ref() else {
        return Err(shelbi_core::Error::InvalidIssueTracker("issue_tracker.linear.team is required".into()));
    };
    let lower = reference.to_ascii_lowercase();
    if lower.contains("github.com/") {
        return Ok(IssueWhy::new(reference, WhyOutcome::OutOfScope { place: "GitHub".into() }));
    }
    // `https://linear.app/<workspace>/issue/ENG-123/<slug>` names ENG-123.
    let key = match reference.split('/').skip_while(|p| *p != "issue").nth(1) {
        Some(identifier) if lower.contains("linear.app/") => identifier.to_string(),
        _ => reference.to_string(),
    };
    if let Some(why) = local_why(project, &key) {
        return Ok(why);
    }
    let index = read_board_index(project);
    let on_board = index.as_ref().and_then(|i| {
        i.board
            .iter()
            .find(|f| f.task.id == key || f.home.identifier().is_some_and(|ident| ident.eq_ignore_ascii_case(&key)))
            .cloned()
    });
    if let Some(tf) = on_board {
        let traced = index
            .as_ref()
            .and_then(|i| i.membership())
            .and_then(|m| m.why(&tf, &status_name(project, &tf)));
        if let Some(mut why) = traced {
            why.reference = reference.to_string();
            return Ok(why);
        }
        return Ok(identified(reference, &tf, WhyOutcome::Untraced { on_board: true }));
    }
    // `DES-12` on a board reading team ENG: another team.
    if let Some((prefix, n)) = key.split_once('-') {
        let team_is_key = !conn.team.is_empty() && conn.team.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
        if team_is_key
            && n.bytes().all(|b| b.is_ascii_digit())
            && prefix.chars().all(|c| c.is_ascii_alphanumeric())
            && !prefix.eq_ignore_ascii_case(&conn.team)
        {
            return Ok(IssueWhy::new(
                reference,
                WhyOutcome::OutOfScope { place: format!("team {}", prefix.to_ascii_uppercase()) },
            ));
        }
    }
    let id = key.to_ascii_lowercase();
    if shelbi_core::validate_task_id(&id).is_ok() {
        // Off the board: read it in the whole team, so an issue the rules
        // hide is explained rather than called missing.
        if let Some(why) = crate::LinearStore::new(project, conn.clone()).why(reference, &id)? {
            return Ok(why);
        }
    }
    Ok(IssueWhy::new(
        reference,
        WhyOutcome::Unresolved { problem: format!("no issue `{key}` in Linear team {} or on Shelbi's board", conn.team) },
    ))
}

/// An answer about `tf`, with its id, tracker name and title.
fn identified(reference: &str, tf: &IssueFile, outcome: WhyOutcome) -> IssueWhy {
    let mut why = IssueWhy::new(reference, outcome);
    why.id = Some(tf.task.id.clone());
    why.tracker_ref = tf.home.identifier().map(str::to_string);
    why.title = Some(tf.task.title.clone());
    why
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_references_parse_against_the_repo() {
        let p = |r: &str| parse_github_ref("Octo/Shelbi", r);
        assert_eq!(p("#12"), GhRef::Number(12));
        assert_eq!(p("12"), GhRef::Number(12));
        assert_eq!(p("octo/shelbi#12"), GhRef::Number(12));
        assert_eq!(p("octo/other#12"), GhRef::Elsewhere("octo/other".into()));
        assert_eq!(p("https://github.com/octo/shelbi/issues/12"), GhRef::Number(12));
        assert_eq!(p("https://github.com/octo/shelbi/issues/12#issuecomment-1"), GhRef::Number(12));
        assert_eq!(p("https://github.com/octo/shelbi/pull/7"), GhRef::Pull(7));
        assert_eq!(p("https://github.com/octo/other/issues/1"), GhRef::Elsewhere("octo/other".into()));
        assert_eq!(p("https://linear.app/acme/issue/ENG-1/x"), GhRef::Elsewhere("Linear".into()));
        assert_eq!(p("tmr-why"), GhRef::Id("tmr-why".into()));
    }
}
