//! The hub's background CI check: grades the pull requests of every task in
//! review and puts a `ci` event on the log when one passes or fails.
//!
//! GitHub gives a user 5,000 GraphQL points an hour, shared by every project on
//! the machine, and any query costs at least one. Two things keep this check
//! cheap:
//!
//! - **One query covers many pull requests.** Each carries, for up to
//!   [`PRS_PER_QUERY`] tasks, the branch's open PR and that PR's full CI
//!   snapshot. Measured on 2026-12-16, 25 PRs cost 1 point, the same as one.
//! - **A settled PR is read less often.** Once there is nothing to wait for
//!   (see [`Watch::settled`]) its task is only read by the full sweep, every
//!   [`FULL_SWEEP_CADENCE`], which is what notices a new push or a re-run. With
//!   every task settled, the sweeps in between make no call.
//!
//! The calls go through [`GovernedGh`], so they stop while the shared budget is
//! parked and appear in `gh-requests.log` as `ci-poll`.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use shelbi_core::{Error, Host, Issue, PrCi, Project, Result};

use crate::git::{
    locate_hub_workdir, lookup_repository_governed, origin_push_target, repository_owner_and_name,
    GovernedGh, OriginPushTarget, RepositoryIdentity,
};
use crate::zen::{self, CiSnapshot, CiVerdict, CI_SETTLE_GRACE};

/// How often every task in review is read, settled or not: the longest a new
/// push or a re-run check on a settled PR goes unnoticed.
const FULL_SWEEP_CADENCE: Duration = Duration::from_secs(120);

/// How long a check can sit unfinished, with nothing else on its PR changing,
/// before the PR counts as settled anyway. A check waiting for a person to
/// approve a deployment can stay that way for days.
const STUCK_CHECK: Duration = Duration::from_secs(60 * 60);

/// How many tasks one query covers. GitHub prices a query by the connections it
/// opens, so this many still cost one point; it also bounds how long GitHub
/// takes to answer (25 took about two seconds).
const PRS_PER_QUERY: usize = 25;

/// What the sweep remembers between ticks.
///
/// It is in memory and starts empty on a hub restart, deliberately: the first
/// sweep after a restart re-emits each in-review PR's current verdict, which
/// recovers a `ci` event missed while the hub was down.
#[derive(Default)]
pub struct ScopedCiState {
    /// One entry per task in review, by task id.
    watches: BTreeMap<String, Watch>,
    last_full_sweep: Option<Instant>,
    /// The repository `origin` names, so it is only looked up when that changes.
    repository: Option<(OriginPushTarget, RepositoryIdentity)>,
}

impl ScopedCiState {
    pub fn new() -> Self {
        Self::default()
    }
}

/// One task in review.
#[derive(Default)]
struct Watch {
    branch: String,
    /// The PR recorded on the task when it was last read. A different one means
    /// someone opened a PR since, so the task is read again at once.
    recorded_pr: Option<u64>,
    /// The PR found open for the branch.
    pr: Option<u64>,
    /// The head under watch and when it was first seen, which the settle grace
    /// ([`CI_SETTLE_GRACE`]) is measured from.
    head: Option<(String, Instant)>,
    /// The last verdict put on the event log: head and conclusion.
    emitted: Option<(String, &'static str)>,
    /// What the last read found, and since when it has been the same.
    found: Option<(Found, Instant)>,
    /// Nothing more is expected soon: the PR has a verdict, or it has stayed the
    /// same for a while with nothing running (blocked on a review, conflicting
    /// with its base, no PR at all). Only the full sweep reads it.
    settled: bool,
}

/// What one read says about a task's pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Found {
    NoPr,
    /// GitHub's answer doesn't name one open PR (the branch has two, say).
    Unclear(String),
    Pr { number: u64, url: Option<String>, ci: PrRead },
}

/// The CI half of [`Found`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum PrRead {
    /// Found for the branch, but its checks weren't part of the query.
    Unread,
    /// The answer couldn't be graded (more than 100 checks, say).
    Unreadable(String),
    Graded(CiSnapshot),
}

/// One conditional CI sweep over the PRs currently in review.
///
/// For every task in a `handoff`-category status with an open PR, this emits a
/// `ci` line into `events.log` when the PR's checks reach a verdict that hasn't
/// been reported for its head, so CI reaches the orchestrator the way any other
/// event does. With nothing in review, or nothing due to be read, it makes no
/// call at all.
///
/// Best-effort: a failed query is logged and tried again next tick, and one
/// unreadable PR doesn't hold up the rest. Grades with the same
/// [`zen::classify_ci_snapshot`] as the blocking [`zen::ci_watch`].
///
/// A project that isn't on GitHub has no PRs or hosted CI, so it is never
/// polled ([`shelbi_state::git_host`]).
pub fn scoped_ci_poll(project: &Project, state: &mut ScopedCiState) -> Result<()> {
    if !shelbi_state::git_host::for_project(project).on_github() {
        return Ok(());
    }
    scoped_ci_poll_at(project, state, Instant::now(), CI_SETTLE_GRACE)
}

fn scoped_ci_poll_at(
    project: &Project,
    state: &mut ScopedCiState,
    now: Instant,
    settle_grace: Duration,
) -> Result<()> {
    let in_review = zen::in_review_tasks_with_branch(project)?;
    let live: BTreeSet<&str> = in_review.iter().map(|(task, _)| task.id.as_str()).collect();
    state.watches.retain(|id, _| live.contains(id.as_str()));

    let full = state
        .last_full_sweep
        .is_none_or(|at| now.saturating_duration_since(at) >= FULL_SWEEP_CADENCE);
    let mut due: Vec<&(Issue, String)> = Vec::new();
    for entry in &in_review {
        let (task, branch) = entry;
        let watch = state.watches.entry(task.id.clone()).or_default();
        if watch.branch != *branch {
            *watch = Watch { branch: branch.clone(), ..Watch::default() };
        }
        let recorded = task.pr.as_ref().map(|pr| pr.number);
        if watch.recorded_pr != recorded {
            watch.recorded_pr = recorded;
            watch.settled = false;
        }
        if full || !watch.settled {
            due.push(entry);
        }
    }
    if due.is_empty() {
        return Ok(());
    }

    let (host, dir) = locate_hub_workdir(project)?;
    let wt = dir.to_string_lossy().into_owned();
    let origin = origin_push_target(&host, &wt)?;
    let repository = match &state.repository {
        Some((known, repository)) if *known == origin => repository.clone(),
        _ => match lookup_repository_governed(&project.name, &host, &wt, &origin) {
            Ok(repository) => {
                state.repository = Some((origin, repository.clone()));
                repository
            }
            Err(e) => {
                tracing::debug!(project = %project.name, error = %e, "scoped CI poll: repository lookup failed");
                return Ok(());
            }
        },
    };
    let github = GitHub { project: &project.name, host: &host, wt: &wt, repository: &repository };

    // A PR's checks can only be asked for by its number, so a task whose PR
    // isn't known yet, or has been replaced, takes a second query.
    let asks: Vec<Ask> = due
        .iter()
        .map(|(task, branch)| Ask { branch, pr: state.watches[&task.id].pr })
        .collect();
    let mut answers = match github.read(&asks) {
        Ok(answers) => answers,
        Err(e) => {
            tracing::debug!(project = %project.name, error = %e, "scoped CI poll: read failed");
            return Ok(());
        }
    };
    let (again, asks): (Vec<usize>, Vec<Ask>) = answers
        .iter()
        .enumerate()
        .filter_map(|(i, answer)| match answer {
            Found::Pr { number, ci: PrRead::Unread, .. } => {
                Some((i, Ask { branch: &due[i].1, pr: Some(*number) }))
            }
            _ => None,
        })
        .unzip();
    if !asks.is_empty() {
        match github.read(&asks) {
            Ok(second) => again.into_iter().zip(second).for_each(|(i, answer)| answers[i] = answer),
            Err(e) => {
                tracing::debug!(project = %project.name, error = %e, "scoped CI poll: read failed");
                return Ok(());
            }
        }
    }

    for ((task, branch), answer) in due.into_iter().zip(answers) {
        let watch = state.watches.entry(task.id.clone()).or_default();
        note(project, &github, task, branch, watch, answer, now, settle_grace)?;
    }
    if full {
        state.last_full_sweep = Some(now);
    }
    Ok(())
}

/// Take in what a read `found` for `task`: record its PR, put a new verdict on
/// the event log, and decide whether the next sweeps can skip it.
#[allow(clippy::too_many_arguments)]
fn note(
    project: &Project,
    github: &GitHub<'_>,
    task: &Issue,
    branch: &str,
    watch: &mut Watch,
    found: Found,
    now: Instant,
    settle_grace: Duration,
) -> Result<()> {
    watch.observe(found.clone(), now);
    let quiet = watch.unchanged_for(now);
    let (pr, url, ci) = match found {
        Found::Pr { number, url, ci } => (number, url, ci),
        Found::NoPr | Found::Unclear(_) => {
            if let Found::Unclear(reason) = found {
                tracing::debug!(task = %task.id, branch = %branch, error = %reason, "scoped CI poll: PR lookup failed");
            }
            watch.pr = None;
            watch.settled = quiet >= settle_grace;
            return Ok(());
        }
    };
    watch.pr = Some(pr);
    // A task that reached review without its PR recorded (it predates
    // recording, or a person opened the PR) gets it here.
    if watch.recorded_pr != Some(pr) {
        let repo = crate::pr_record::PrRepo {
            host: github.host,
            wt: github.wt,
            repository: Some(&github.repository.selector),
        };
        crate::pr_record::record_found(project, &repo, task, branch, pr, url.as_deref());
        watch.recorded_pr = Some(pr);
    }
    let snapshot = match ci {
        PrRead::Graded(snapshot) => snapshot,
        PrRead::Unread => return Ok(()),
        PrRead::Unreadable(reason) => {
            tracing::debug!(task = %task.id, pr, error = %reason, "scoped CI poll: snapshot failed");
            watch.settled = quiet >= settle_grace;
            return Ok(());
        }
    };

    let head_sha = snapshot.head_oid.clone();
    // A moved head restarts the settle grace: the new commit's Actions runs have
    // their own race to win before an all-passing snapshot is trusted.
    if watch.head.as_ref().is_none_or(|(head, _)| *head != head_sha) {
        watch.head = Some((head_sha.clone(), now));
    }
    let head_age = watch.head.as_ref().map_or(Duration::ZERO, |(_, at)| now.saturating_duration_since(*at));
    let (conclusion, check, ci) = match zen::classify_ci_snapshot(&snapshot, head_age >= settle_grace) {
        Some(CiVerdict::Green) => ("success", "all".to_string(), PrCi::Passing),
        Some(CiVerdict::Red { check, .. }) => ("failure", check, PrCi::Failing),
        // Still running, or not mergeable yet. (`Timeout` only comes from the
        // blocking watch.)
        Some(CiVerdict::Timeout) | None => {
            note_pr_ci(project, pr, branch, &head_sha, None);
            let patience = if snapshot.has_pending_check() { STUCK_CHECK } else { settle_grace };
            watch.settled = quiet >= patience;
            return Ok(());
        }
    };
    note_pr_ci(project, pr, branch, &head_sha, Some(ci));
    // A first verdict, a moved head, and a flipped conclusion each count; an
    // unchanged verdict doesn't, so a settled PR gets one line, not one a sweep.
    let verdict = (head_sha, conclusion);
    if watch.emitted.as_ref() != Some(&verdict) {
        shelbi_state::append_ci_event(&project.name, &task.id, pr, &check, conclusion, &verdict.0)?;
        watch.emitted = Some(verdict);
    }
    watch.settled = true;
    Ok(())
}

impl Watch {
    fn observe(&mut self, found: Found, now: Instant) {
        if self.found.as_ref().is_none_or(|(last, _)| *last != found) {
            self.found = Some((found, now));
        }
    }

    fn unchanged_for(&self, now: Instant) -> Duration {
        self.found.as_ref().map_or(Duration::ZERO, |(_, since)| now.saturating_duration_since(*since))
    }
}

/// What the task sheet shows of a PR's checks. Best-effort, like the rest of
/// the sweep's bookkeeping.
fn note_pr_ci(project: &Project, pr: u64, branch: &str, head_sha: &str, verdict: Option<PrCi>) {
    if let Err(e) = shelbi_state::pr_status::note_ci(&project.name, pr, branch, head_sha, verdict) {
        tracing::debug!(pr, error = %e, "scoped CI poll: status note failed");
    }
}

/// One task's part of a query: the open PR of `branch`, and the checks of `pr`
/// when its number is known.
struct Ask<'a> {
    branch: &'a str,
    pr: Option<u64>,
}

/// The repository the sweep reads, and the checkout it runs `gh` in.
struct GitHub<'a> {
    project: &'a str,
    host: &'a Host,
    wt: &'a str,
    repository: &'a RepositoryIdentity,
}

impl GitHub<'_> {
    /// Read every ask, [`PRS_PER_QUERY`] to a query. The answers line up with
    /// `asks`; one GitHub couldn't answer doesn't fail the rest.
    fn read(&self, asks: &[Ask]) -> Result<Vec<Found>> {
        let mut answers = Vec::with_capacity(asks.len());
        for chunk in asks.chunks(PRS_PER_QUERY) {
            answers.extend(self.read_one_query(chunk)?);
        }
        Ok(answers)
    }

    fn read_one_query(&self, asks: &[Ask]) -> Result<Vec<Found>> {
        let (owner, name) = repository_owner_and_name(self.repository, "CI")?;
        let mut fields = vec![
            format!("query={}", ci_poll_query(asks)),
            format!("owner={owner}"),
            format!("name={name}"),
        ];
        fields.extend(asks.iter().enumerate().map(|(i, ask)| format!("head{i}={}", ask.branch)));
        let mut argv = vec!["gh", "api", "graphql", "--hostname", self.repository.host.as_str()];
        for field in &fields {
            argv.extend(["-f", field.as_str()]);
        }
        let what = format!("api graphql <Shelbi CI poll of {} branches>", asks.len());
        let gh = GovernedGh {
            project: self.project,
            gh_host: &self.repository.host,
            caller: "ci-poll",
            what: &what,
        };
        let body = gh.run(self.host, self.wt, &argv)?;
        parse_ci_poll(&body, asks)
    }
}

/// `open<i>` is the branch's open PRs (two, to tell "the" PR from several) and
/// `pr<i>` the checks of the PR already known for it.
fn ci_poll_query(asks: &[Ask]) -> String {
    let mut variables = String::new();
    let mut reads = String::new();
    for (i, ask) in asks.iter().enumerate() {
        variables.push_str(&format!(", $head{i}: String!"));
        reads.push_str(&format!(
            "\n    open{i}: pullRequests(headRefName: $head{i}, states: [OPEN], first: 2) {{ nodes {{ number url }} }}"
        ));
        if let Some(pr) = ask.pr {
            let fields = zen::ci_fields_of_pull_request(pr);
            reads.push_str(&format!("\n    pr{i}: pullRequest(number: {pr}) {{{fields}\n    }}"));
        }
    }
    format!(
        "query ShelbiCiPoll($owner: String!, $name: String!{variables}) {{\n  \
           rateLimit {{ cost remaining resetAt }}\n  \
           repository(owner: $owner, name: $name) {{\n    id{reads}\n  }}\n}}"
    )
}

fn parse_ci_poll(body: &str, asks: &[Ask]) -> Result<Vec<Found>> {
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|e| Error::Other(format!("GitHub returned invalid JSON for the CI poll: {e}")))?;
    // An error names the part of the query it is about, as
    // ["repository", "pr3", ...]. One that doesn't is about all of it.
    let mut failed: BTreeMap<&str, &str> = BTreeMap::new();
    for error in zen::graphql_errors(&value) {
        let message = zen::graphql_error_message(error);
        match error.pointer("/path/1").and_then(serde_json::Value::as_str) {
            Some(part) => failed.insert(part, message),
            None => return Err(Error::Other(format!("GitHub refused the CI poll: {message}"))),
        };
    }
    let repository = value
        .pointer("/data/repository")
        .filter(|r| r.is_object())
        .ok_or_else(|| Error::Other("GitHub's CI poll answer has no repository".into()))?;
    let repository_id = repository.get("id").and_then(serde_json::Value::as_str).unwrap_or("");

    let answer = |i: usize, ask: &Ask| -> Found {
        let open_part = format!("open{i}");
        if let Some(message) = failed.get(open_part.as_str()) {
            return Found::Unclear(message.to_string());
        }
        let open = repository
            .get(&open_part)
            .and_then(|found| found.get("nodes"))
            .and_then(serde_json::Value::as_array);
        let row = match open.map(Vec::as_slice) {
            Some([]) => return Found::NoPr,
            Some([row]) => row,
            Some(_) => return Found::Unclear("more than one open pull request".into()),
            None => return Found::Unclear("no answer for the branch".into()),
        };
        let Some(number) = row.get("number").and_then(serde_json::Value::as_u64) else {
            return Found::Unclear("the pull request has no number".into());
        };
        let pr_part = format!("pr{i}");
        let ci = if ask.pr != Some(number) {
            PrRead::Unread
        } else if let Some(message) = failed.get(pr_part.as_str()) {
            PrRead::Unreadable(message.to_string())
        } else {
            let pull_request = repository.get(&pr_part).unwrap_or(&serde_json::Value::Null);
            match zen::parse_pull_request_snapshot(repository_id, number, pull_request) {
                Ok(snapshot) => PrRead::Graded(snapshot),
                Err(e) => PrRead::Unreadable(e.to_string()),
            }
        };
        let url = row.get("url").and_then(serde_json::Value::as_str).map(str::to_string);
        Found::Pr { number, url, ci }
    };
    Ok(asks.iter().enumerate().map(|(i, ask)| answer(i, ask)).collect())
}

#[cfg(test)]
mod tests;
