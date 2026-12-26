//! `shelbi doctor` — runtime health checks for a project's issue-tracker API
//! budget (GitHub's, or for a Linear project the Linear key's; see
//! [`report_linear`]).
//!
//! Phase 3 §6 of `Plans/github-issue-caching-and-rate-limits.md` asks for a
//! `shelbi doctor` that "warns when the observed request rate would exhaust a
//! budget in under 30 minutes and names the top callers". This is a *runtime*
//! health report — the observed API request rate against the live budget — not a
//! configuration-file check, so it lives in its own command rather than in
//! `shelbi config lint` (whose contract is "exit 1 iff a config surface is
//! invalid"; a fluctuating rate warning has no place tripping that exit code).
//!
//! It reads two durable, side-effect-free sources:
//!
//! - the hub-wide request log ([`shelbi_state::gh_requests`]) for the observed
//!   rate and the callers driving it, and
//! - the per-token budget file ([`shelbi_state::gh_budget`]) for the live
//!   `remaining`, falling back to the published board index's last-seen budget.
//!
//! It also reports hub-wide health that isn't about any one budget: the macOS
//! login session, and whether `events.log` rotation is being held back. And it
//! checks the machines the project reaches over SSH (`doctor_remotes`).
//!
//! For each budget it projects a time-to-exhaustion (`remaining / rate`) and, when
//! that is under [`EXHAUSTION_WARN`], prints a warning naming the top callers so an
//! operator knows which reader to throttle.

use std::time::Duration;

use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};

use shelbi_state::gh_budget::Budget;
use shelbi_state::gh_requests::{self, RequestEntry};

use super::linear_health::{bucket_line, failure_classes, LinearHealth};
use super::require_project;

/// Time-to-exhaustion under which a budget's rate earns a warning: 30 minutes,
/// matching the plan's acceptance criterion.
const EXHAUSTION_WARN: Duration = Duration::from_secs(30 * 60);

/// How far back the observed request rate is measured. The rate itself is
/// computed over the *span* the observed requests actually cover (see
/// [`observed_rate`]), so this only bounds how much history is read.
const OBSERVATION_WINDOW: Duration = Duration::from_secs(3_600);

/// Entry point for `shelbi doctor [--project NAME]`. It changes nothing on any
/// machine; always exits 0 (it is a report, not a gate) — the warning is the signal.
pub fn run(project: Option<String>) -> Result<()> {
    let project = require_project(project)?;

    // macOS login-session health is independent of the issue backend, so report
    // it first — before the local-backend early return below. A lost session is
    // the most actionable thing `doctor` can surface (it's why agents silently
    // lost DNS/SSH/user lookups).
    report_session_health();
    if let Some(line) = super::codex_server::stale_line() {
        println!("{line}\n");
    }
    report_event_log_rotation();

    let loaded = shelbi_state::load_project(&project).map_err(|e| anyhow!(e))?;
    super::doctor_remotes::report(&loaded);

    let cfg = loaded.issue_tracker;
    if !cfg.backend.is_remote() {
        println!(
            "doctor: project `{project}` uses a local ({}) issue backend — no API budget to check",
            cfg.backend
        );
        return Ok(());
    }

    report_id_collisions(&project, &cfg);

    let now = Utc::now();
    if let Some(health) = LinearHealth::read(&project, now) {
        report_linear(&project, &health, now);
        return Ok(());
    }
    let entries = gh_requests::recent_entries(OBSERVATION_WINDOW, now);
    let budget = github_budget_snapshot(&project);

    println!("GitHub API budget health for `{project}`:");
    // The connection-level circuit breaker is per token, not per budget: a dead
    // network parks both. Surface it up front — a parked breaker is why the board
    // stopped advancing, and it explains a burst of failed attempts below.
    if let Some(until) = budget
        .as_ref()
        .and_then(|s| shelbi_state::gh_budget::unreachable_verdict(&s.unreachable, now.timestamp()))
    {
        let until_str = DateTime::from_timestamp(until, 0)
            .map(|dt| dt.with_timezone(&chrono::Local).format("%H:%M:%S").to_string())
            .unwrap_or_else(|| "an unknown time".to_string());
        println!("  network: UNREACHABLE — board reads parked, retrying after {until_str}");
    }
    for (label, kind) in [("graphql", Budget::Graphql), ("rest", Budget::Rest)] {
        let remaining = budget.as_ref().and_then(|s| s.tier(kind).remaining);
        report_budget(label, kind, &entries, remaining, now);
    }
    // The daemon's last board-refresh failure, if the board is not currently
    // refreshing — the single most useful line when the board is cold and the
    // budget looks idle only because no request is getting out.
    if let Some(err) = shelbi_state::read_board_refresh_error(&project) {
        println!(
            "  board refresh: FAILING — last error: {} (at {})",
            err.error, err.at
        );
    }
    for line in board_rules_lines(&project, &cfg, now) {
        println!("{line}");
    }
    Ok(())
}

/// The board-rules lines for a GitHub project (`Plans/tracker-matching-rules.md`
/// §4.5): how the board reads the repository and why, what the rules make of
/// it, rules the board couldn't apply (an exclude rule naming something gone is
/// ignored, U10), and the age of the name check. Nothing with no rules.
fn board_rules_lines(project: &str, cfg: &shelbi_core::IssueTrackerConfig, now: DateTime<Utc>) -> Vec<String> {
    use shelbi_state::board_rules as br;
    use shelbi_state::github_search as gs;
    let rules = shelbi_state::tracker_config::board_rules(cfg);
    let Some(gh) = cfg.github.as_ref().filter(|_| cfg.backend == shelbi_core::IssueTrackerBackend::Github) else {
        return Vec::new();
    };
    if rules.is_empty() {
        return Vec::new();
    }
    let mut out = vec![format!("Board rules for `{project}`:")];
    let on = rules.iter().filter(|r| r.enabled).count();
    let excludes = rules.iter().filter(|r| r.is_active_exclude()).count();
    out.push(format!(
        "  rules: {} ({on} on, {} off; {excludes} exclude)",
        rules.len(),
        rules.len() - on
    ));
    let identity = shelbi_state::board_index::github_board_repo(&gh.repo);
    match br::read_tracker_scan(project).filter(|s| s.serves(&identity, false)) {
        Some(scan) if scan.strategy.strategy == br::Strategy::Search => {
            let threshold = gs::thousands(gs::SEARCH_THRESHOLD);
            let open = match scan.strategy.open_count {
                Some(n) => format!("{} open issues (over {threshold})", gs::thousands(n)),
                None => format!("over {threshold} open issues"),
            };
            let searches = match scan.strategy.searches {
                0 | 1 => "one search".to_string(),
                n => format!("{n} searches, one per include rule (the rules nest too deep for one)"),
            };
            out.push(format!(
                "  read strategy: search: the repository has {open}, so a cold read runs {searches} \
                 for the rules' issues instead of reading every one"
            ));
            if let Some(notice) = scan.strategy.cap_notice() {
                out.push(format!("  ⚠ {notice}"));
            }
        }
        Some(scan) => {
            let n = scan.strategy.open_count.unwrap_or(scan.issues.len() as u64);
            out.push(format!(
                "  read strategy: repo scan: every open issue ({}) is read and the rules are applied \
                 here, so a rules edit needs no request",
                gs::thousands(n)
            ));
            if n > gs::SEARCH_THRESHOLD {
                let check = br::read_github_rules_cache(project).filter(|c| c.repo == gh.repo);
                let res = br::github_resolution(&rules, Some("@me"), check.as_ref(), &scan.issues);
                let why = match gs::plan(&gh.repo, &rules, &res) {
                    Err(why) => format!(", because {}", why.describe()),
                    Ok(_) => "; the next cold read switches to search".into(),
                };
                out.push(format!(
                    "  ⚠ over {} open issues: each cold read pages through all {}{why}",
                    gs::thousands(gs::SEARCH_THRESHOLD),
                    gs::thousands(n)
                ));
            }
        }
        None => out.push("  read strategy: repo scan (no board read yet)".into()),
    }
    if let Some(index) = shelbi_state::read_valid_board_index(project, Some(&identity)) {
        let fresh = index.rules_fingerprint.as_deref() == Some(br::rules_fingerprint(&rules).as_str());
        out.push(format!(
            "  board: {} issues ({} held: no longer match, kept while work is under way){}",
            index.board.len(),
            index.held.len(),
            if fresh { "" } else { " · published under older rules; the next refresh applies the current ones" }
        ));
        for notice in &index.rule_notices {
            out.push(format!("  ⚠ {}", notice.describe()));
        }
        for (id, numbers) in &index.shared_ids {
            out.push(format!("  ⚠ {}", shelbi_state::board_index::shared_id_text(id, numbers)));
        }
    }
    let names = shelbi_core::matching::rule_names(&rules);
    if !names.is_empty() {
        match br::read_github_rules_cache(project).filter(|c| c.repo == gh.repo) {
            Some(check) => {
                let age = chrono::DateTime::parse_from_rfc3339(&check.checked_at)
                    .map(|at| format_duration(now.signed_duration_since(at).num_seconds().max(0) as f64))
                    .unwrap_or_else(|_| "an unknown time".into());
                let covers = if check.covers(&gh.repo, &rules) {
                    ""
                } else {
                    " (made for other rules; the next cold read re-checks)"
                };
                out.push(format!("  name check: {age} old{covers}"));
                if let Some(err) = &check.error {
                    out.push(format!("  ⚠ the last name check failed: {err}"));
                }
                if check.projects_scope_missing {
                    out.push(format!(
                        "  ⚠ the GitHub token lacks `{}`, so project conditions can't match \
                         (grant it with `gh auth refresh -s {}`)",
                        br::PROJECT_SCOPE,
                        br::PROJECT_SCOPE
                    ));
                }
            }
            None => out.push("  name check: none yet (the next board read makes one)".into()),
        }
    }
    out
}

/// Name every id that both Shelbi's board and the tracker hold
/// (`Plans/tracker-per-workflow.md` D8). The board shows the local issue and
/// leaves the tracker copy off. A file a migration copied into the tracker is
/// the usual cause, and the hub archives those on its next board refresh
/// ([`shelbi_state::heal_migrated_leftovers`]); what stays is an edit made
/// outside Shelbi.
fn report_id_collisions(project: &str, cfg: &shelbi_core::IssueTrackerConfig) {
    let Some(index) =
        shelbi_state::read_valid_board_index(project, shelbi_state::expected_board_repo(cfg).as_deref())
    else {
        return;
    };
    let Ok(collisions) = shelbi_state::split_store::id_collisions(project, &index.board) else {
        return;
    };
    for line in id_collision_lines(&collisions) {
        println!("{line}");
    }
}

/// The report lines for [`report_id_collisions`].
fn id_collision_lines(collisions: &[(String, shelbi_state::IssueHome)]) -> Vec<String> {
    if collisions.is_empty() {
        return Vec::new();
    }
    let mut out = vec![format!(
        "Issue ids held twice ({}): the board shows the local issue and leaves the tracker's off \
         (a file a migration copied into the tracker is archived out of tasks/ by the hub's next \
         board refresh)",
        collisions.len()
    )];
    for (id, home) in collisions {
        let tracker = match (home.backend(), home.identifier()) {
            (Some(b), Some(ident)) => format!("{b} {ident}"),
            (Some(b), None) => b.to_string(),
            _ => "the tracker".to_string(),
        };
        let url = home.url().map(|u| format!(" {u}")).unwrap_or_default();
        out.push(format!("  {id}: tasks/{id}.md and {tracker}{url}"));
    }
    out
}

/// The Linear project's budget health: the key and account, each bucket's
/// remaining and reset, the observed request rate projected against the
/// requests bucket (warning, with the top callers, when it would run out
/// within [`EXHAUSTION_WARN`]), failed attempts, a live rate-limit park, and
/// the daemon's last refresh failure. Linear's log carries no per-request
/// complexity, so only the requests bucket is projected.
fn report_linear(project: &str, h: &LinearHealth, now: DateTime<Utc>) {
    print!("{}", linear_report(project, h, now));
}

fn linear_report(project: &str, h: &LinearHealth, now: DateTime<Utc>) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let _ = writeln!(out, "Linear API budget health for `{project}`:");
    match &h.key_source {
        Some(_) => {
            let _ = writeln!(out, "  api key: {}", h.key_line());
        }
        None => {
            let _ = writeln!(out, "  api key: MISSING; {}", h.key_line().trim_start_matches("missing; "));
        }
    }
    let _ = writeln!(
        out,
        "  account: {} · {}",
        h.account.as_deref().unwrap_or("unknown (no board read yet)"),
        h.filters_line()
    );
    let budget = h.budget.clone().unwrap_or_default();

    // The requests bucket: rate and projection over the sent requests.
    let sent: Vec<&shelbi_state::linear_client::RequestLogEntry> = h.sent().collect();
    let requests = bucket_line(&budget.requests);
    match sent.iter().map(|e| e.at).min() {
        None => {
            let _ = writeln!(out, "  requests: 0 in the last hour · {requests} · idle");
        }
        Some(oldest) => {
            let span = (now - oldest).num_seconds().max(1) as f64;
            let rate = sent.len() as f64 / span;
            let per_hour = (rate * 3_600.0).round() as u64;
            let _ = write!(out, "  requests: ~{per_hour}/hr ({} in the last hour) · {requests}", sent.len());
            match budget.requests.remaining {
                Some(left) => {
                    let secs = left as f64 / rate;
                    let _ = writeln!(out, " · exhausts in ~{}", format_duration(secs));
                    if secs < EXHAUSTION_WARN.as_secs_f64() {
                        let _ = writeln!(
                            out,
                            "    WARNING: at the observed rate the requests budget runs out in ~{} (under {} min).",
                            format_duration(secs),
                            EXHAUSTION_WARN.as_secs() / 60,
                        );
                        let mut by: std::collections::HashMap<&str, u64> = Default::default();
                        for e in &sent {
                            *by.entry(e.caller.as_str()).or_insert(0) += 1;
                        }
                        let mut ranked: Vec<(&str, u64)> = by.into_iter().collect();
                        ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
                        ranked.truncate(3);
                        let named = ranked
                            .iter()
                            .map(|(c, n)| format!("{c} ({n} req)"))
                            .collect::<Vec<_>>()
                            .join(", ");
                        let _ = writeln!(out, "    Top callers: {named}");
                    }
                }
                None => {
                    let _ = writeln!(out);
                }
            }
        }
    }
    let failed: Vec<_> = h.failed().collect();
    if !failed.is_empty() {
        let _ = writeln!(
            out,
            "    {} failed attempt(s): {}",
            failed.len(),
            failure_classes(failed.into_iter())
        );
    }
    let _ = writeln!(out, "  complexity: {}", bucket_line(&budget.complexity));
    if let Some(until) = h.parked_until(now) {
        let _ = writeln!(
            out,
            "  rate limited: RATELIMITED, requests paused until {}",
            until.with_timezone(&chrono::Local).format("%H:%M:%S")
        );
    }
    if let Some(err) = &h.refresh_error {
        let _ = writeln!(out, "  board refresh: FAILING — last error: {} (at {})", err.error, err.at);
    }
    out
}

/// Report the daemon's macOS login-session health: a loud, actionable warning
/// when the marker is present, a one-line OK otherwise. Always a report, never a
/// gate (doctor exits 0).
fn report_session_health() {
    match shelbi_state::read_session_lost() {
        Some(rec) => {
            let outside = rec.cause == Some(shelbi_state::OutsideCause::StartedOutside);
            println!("macOS login session: {}", if outside { "OUTSIDE" } else { "LOST" });
            println!("  ⚠ {}", rec.banner());
            println!("  detected: {}  (reason: {})", rec.detected_at, rec.reason);
            if let Some(failure) = &rec.failure {
                println!("  recovery failed: {failure}");
            }
        }
        None => {
            println!("macOS login session: ok");
        }
    }
    println!();
}

/// Report where `events.log` stands against its rotation limits and, when
/// rotation is being held back, which projects are holding it. Hub-wide, so like
/// the session check it runs for every project and backend.
fn report_event_log_rotation() {
    match shelbi_state::event_log_rotation_status() {
        Ok(status) => {
            for line in event_log_rotation_report(&status, Utc::now()) {
                println!("{line}");
            }
        }
        Err(e) => println!("events.log rotation: unknown ({e})"),
    }
    println!();
}

/// The lines [`report_event_log_rotation`] prints.
fn event_log_rotation_report(
    status: &shelbi_state::EventLogRotationStatus,
    now: DateTime<Utc>,
) -> Vec<String> {
    let (len, limit, ceiling) = (
        format_mib(status.len),
        format_mib(status.limit),
        format_mib(status.ceiling),
    );
    if status.len >= status.limit && status.blockers.is_empty() {
        return vec![format!(
            "events.log rotation: ok ({len}, over the {limit} limit, rotates on the next event)"
        )];
    }
    if !status.deferred() {
        return vec![format!("events.log rotation: ok ({len} of {limit})")];
    }
    let mut lines = vec![
        format!("events.log rotation: DEFERRED ({len}, limit {limit}, forced at {ceiling})"),
        "  ⚠ held back by projects still reading the previous generation:".to_string(),
    ];
    for blocker in &status.blockers {
        let position = match (blocker.cursor, blocker.behind) {
            (Some(cursor), Some(behind)) => {
                format!("cursor {cursor}, {} behind", format_mib(behind))
            }
            _ => "unreadable cursor".to_string(),
        };
        let acked = blocker.last_ack.map_or_else(
            || "last ack unknown".to_string(),
            |at| {
                let age = (now - at).num_seconds() as f64;
                format!("last acked {} ago", format_duration(age))
            },
        );
        lines.push(format!("    {}: {position}, {acked}", blocker.project));
    }
    lines
}

fn format_mib(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
}

/// Print one budget's line plus, when the projected exhaustion is under the
/// threshold, a warning naming the top callers.
fn report_budget(
    label: &str,
    kind: Budget,
    entries: &[RequestEntry],
    remaining: Option<i64>,
    now: DateTime<Utc>,
) {
    let mine: Vec<&RequestEntry> = entries.iter().filter(|e| e.budget == kind).collect();
    // Split spent requests from failed attempts: only spend drives the
    // exhaustion projection, so a dead network (all `err:conn`) never reads as a
    // 34k/hr burn rate (the 2026-09-08 misreport). Failed attempts are reported
    // on their own line.
    let spent: Vec<&RequestEntry> = mine.iter().copied().filter(|e| e.spent).collect();
    // A 304 (`not_modified`) reached GitHub but spent no primary quota and is not
    // an error — keep it out of the failed set so it never reads as a failed
    // attempt, and count it on its own line.
    let failed: Vec<&RequestEntry> = mine
        .iter()
        .copied()
        .filter(|e| !e.spent && !e.not_modified)
        .collect();
    let not_modified = mine.iter().copied().filter(|e| e.not_modified).count();
    let count = spent.len();
    // The budget's spend unit: GraphQL is priced in *points* (a request can cost
    // several), REST in whole *requests*. The projection and the caller breakdown
    // are built on this unit so the GraphQL number matches the `remaining` deltas,
    // never the request count that hid this burn.
    let unit = match kind {
        Budget::Graphql => "points",
        Budget::Rest | Budget::Search => "req",
    };
    let points = spend_total(&spent);
    let remaining_str = remaining
        .map(|r| format!("{r} remaining"))
        .unwrap_or_else(|| "remaining unknown".to_string());

    let Some(rate) = observed_rate(&spent, now) else {
        // No spend on this budget in the window: nothing to project. Still note
        // any failed attempts so a dead-network burst is visible.
        println!("  {label}: {count} requests in the last hour · {remaining_str} · idle");
        report_failed_attempts(&failed);
        report_not_modified(not_modified);
        return;
    };

    let per_hour = (rate * 3_600.0).round() as i64;
    let remaining_for_projection = remaining.filter(|r| *r >= 0).map(|r| r as u64);
    let exhaust_secs = seconds_to_exhaustion(rate, remaining_for_projection);
    let exhaust_str = format_duration(exhaust_secs);
    println!(
        "  {label}: ~{per_hour} {unit}/hr ({count} requests, {points} {unit}) · {remaining_str} \
         · exhausts in ~{exhaust_str}",
    );

    if exhaust_secs < EXHAUSTION_WARN.as_secs_f64() {
        println!(
            "    WARNING: at the observed rate the {label} budget exhausts in ~{exhaust_str} \
             (under {} min).",
            EXHAUSTION_WARN.as_secs() / 60,
        );
        let callers = top_callers(&spent);
        if !callers.is_empty() {
            let named = callers
                .iter()
                .map(|(name, n)| format!("{name} ({n} {unit})"))
                .collect::<Vec<_>>()
                .join(", ");
            println!("    Top callers: {named}");
        }
    }
    report_failed_attempts(&failed);
    report_not_modified(not_modified);
}

/// The spend one request charged against its budget: the GraphQL point `cost`
/// when the response surfaced it, else one (a REST request spends one of its
/// request-count budget, and a pre-`cost=` GraphQL line charges one point so the
/// total degrades to a count rather than vanishing).
fn entry_spend(e: &RequestEntry) -> u64 {
    e.cost.unwrap_or(1)
}

/// Total budget units spent across `entries` — GraphQL points (summed `cost`) or
/// REST requests (one each).
fn spend_total(entries: &[&RequestEntry]) -> u64 {
    entries.iter().map(|e| entry_spend(e)).sum()
}

/// Print a line for REST conditional-`GET` 304s — requests that reached GitHub,
/// proved a cached copy fresh, and spent no primary quota. Reported apart from
/// both spend and failed attempts so an operator reads them as the freshness
/// checks they are. No-op when there were none.
fn report_not_modified(count: usize) {
    if count == 0 {
        return;
    }
    println!("    {count} not-modified (304) read(s), no budget spent");
}

/// Print a line summarizing failed attempts (requests that did not spend budget)
/// grouped by class, so an operator sees a dead network (`conn`) as attempts, not
/// as spend. No-op when there were none.
fn report_failed_attempts(failed: &[&RequestEntry]) {
    if failed.is_empty() {
        return;
    }
    use std::collections::BTreeMap;
    let mut by_class: BTreeMap<&str, usize> = BTreeMap::new();
    for e in failed {
        *by_class.entry(e.err_class.as_deref().unwrap_or("unknown")).or_insert(0) += 1;
    }
    let named = by_class
        .iter()
        .map(|(class, n)| format!("{class} ({n})"))
        .collect::<Vec<_>>()
        .join(", ");
    println!(
        "    {} failed attempt(s), no budget spent: {named}",
        failed.len()
    );
}

/// The observed **budget units** per second for a budget's entries — GraphQL
/// points (summed `cost`) or REST requests (one each) — measured over the span
/// the entries actually cover (oldest → now), floored at one second so a burst
/// clustered in a moment doesn't divide by ~zero. `None` when there are no
/// entries. Span-based (rather than dividing by the fixed window) so a short,
/// intense burst reads as its true instantaneous rate rather than being diluted
/// across an hour of otherwise-quiet history.
///
/// Spending in points (not request count) is what lets the projection catch the
/// 13-call GraphQL `id-search` burst: ~13 requests looked cheap on a request
/// rate, but each spends a point, so the points rate projects the real
/// ~4k-points/hr exhaustion the request count hid.
fn observed_rate(entries: &[&RequestEntry], now: DateTime<Utc>) -> Option<f64> {
    if entries.is_empty() {
        return None;
    }
    let oldest = entries.iter().map(|e| e.at).min()?;
    let span_secs = (now - oldest).num_seconds().max(1) as f64;
    Some(spend_total(entries) as f64 / span_secs)
}

/// Seconds until a budget at `rate` req/s runs out, given `remaining` (falling
/// back to the full GitHub per-hour limit when the live remaining is unknown).
fn seconds_to_exhaustion(rate: f64, remaining: Option<u64>) -> f64 {
    let budget_left = remaining.unwrap_or(gh_requests::GITHUB_BUDGET_LIMIT) as f64;
    budget_left / rate
}

/// Callers for a budget's entries, ordered by descending **spend** — GraphQL
/// points (summed `cost`) or REST requests — ties broken by name, capped at the
/// top three so the warning stays legible. Ranking by spend (not request count)
/// names the reader actually draining the budget: a caller making a few costly
/// GraphQL queries outranks one making many one-point calls.
fn top_callers(entries: &[&RequestEntry]) -> Vec<(String, u64)> {
    use std::collections::HashMap;
    let mut spend: HashMap<&str, u64> = HashMap::new();
    for e in entries {
        *spend.entry(e.caller.as_str()).or_insert(0) += entry_spend(e);
    }
    let mut ranked: Vec<(String, u64)> =
        spend.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(3);
    ranked
}

/// Read the token's persisted rate-limit budget for `project`, or `None` when
/// the token can't be resolved (then the projection uses the full limit).
fn github_budget_snapshot(project: &str) -> Option<shelbi_state::gh_budget::RateLimitState> {
    let token = shelbi_state::resolve_github_token_by_name(project).ok()?;
    let key = shelbi_state::gh_budget::token_key(token.expose());
    Some(shelbi_state::gh_budget::read_state(&key))
}

/// A compact human duration for a seconds count: `8m`, `2h`, `45s`.
fn format_duration(secs: f64) -> String {
    let secs = secs.max(0.0) as u64;
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3_600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3_600)
    } else {
        format!("{}d", secs / 86_400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn board_rules_lines_name_the_strategy_the_rules_and_the_name_check() {
        use shelbi_state::board_rules as br;
        let _lock = crate::commands::test_support::ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = std::env::temp_dir().join(format!("shelbi-doctor-rules-{}", std::process::id()));
        let prev = std::env::var("SHELBI_HOME").ok();
        std::env::set_var("SHELBI_HOME", &home);
        let projects = shelbi_state::projects_dir_in(&home);
        std::fs::create_dir_all(projects.join("proj")).unwrap();
        let cfg: shelbi_core::IssueTrackerConfig = yaml_serde::from_str(
            concat!(
                "backend: github\ngithub:\n  repo: owner/repo\n  rules:\n",
                "    - name: Mine\n      match: { assignee: me }\n",
                "    - name: Roadmap\n      match: { project: Roadmap }\n",
                "    - name: Private\n      exclude: true\n      match: { label: private }\n",
                "    - name: Old\n      enabled: false\n",
            ),
        )
        .unwrap();
        let now = Utc::now();

        let lines = board_rules_lines("proj", &cfg, now).join("\n");
        assert!(lines.contains("rules: 4 (3 on, 1 off; 1 exclude)"), "{lines}");
        assert!(lines.contains("repo scan (no board read yet)"), "{lines}");
        assert!(lines.contains("name check: none yet"), "{lines}");

        let rows = (1..=3)
            .map(|n| br::ScanRow {
                issue: shelbi_state::test_support::issue_file(&format!("i{n}"), "todo"),
                number: n,
                facts: Default::default(),
                entering: false,
            })
            .collect();
        br::write_tracker_scan("proj", &br::TrackerScan::new("github.com/owner/repo", false, rows)).unwrap();
        let check = br::GithubRulesCache {
            schema_version: br::GITHUB_RULES_SCHEMA_VERSION,
            repo: "owner/repo".into(),
            names: br::checked_names(&cfg.github.as_ref().unwrap().rules),
            checked_at: (now - chrono::Duration::minutes(5)).to_rfc3339(),
            projects_scope_missing: true,
            ..Default::default()
        };
        br::write_github_rules_cache("proj", &check).unwrap();
        let lines = board_rules_lines("proj", &cfg, now).join("\n");
        assert!(lines.contains("repo scan: every open issue (3)"), "{lines}");
        assert!(lines.contains("name check: 5m old"), "{lines}");
        assert!(lines.contains("lacks `read:project`"), "{lines}");

        // Past the threshold on the scan: say why it isn't searching. The
        // `Roadmap` project can't be pinned down without the scope.
        let big: Vec<br::ScanRow> = (1..=1_200)
            .map(|n| br::ScanRow {
                issue: shelbi_state::test_support::issue_file(&format!("i{n}"), "todo"),
                number: n,
                facts: Default::default(),
                entering: false,
            })
            .collect();
        br::write_tracker_scan("proj", &br::TrackerScan::new("github.com/owner/repo", false, big)).unwrap();
        let lines = board_rules_lines("proj", &cfg, now).join("\n");
        assert!(lines.contains("over 1,000 open issues: each cold read pages through all 1,200, because rule `Roadmap`"), "{lines}");

        // On search, with a capped search.
        let searched = br::TrackerScan::new("github.com/owner/repo", false, Vec::new()).read_with(
            br::StrategyRead {
                strategy: br::Strategy::Search,
                open_count: Some(1_500),
                searches: 1,
                capped: vec![br::CappedSearch { rule: None, matches: 1_340 }],
            },
            vec!["repo:owner/repo is:issue is:open assignee:@me".into()],
        );
        br::write_tracker_scan("proj", &searched).unwrap();
        let lines = board_rules_lines("proj", &cfg, now).join("\n");
        assert!(
            lines.contains("read strategy: search: the repository has 1,500 open issues (over 1,000), so a cold read runs one search"),
            "{lines}"
        );
        assert!(lines.contains("⚠ Your rules match 1,340 issues; Shelbi shows the 1,000 most recently updated."), "{lines}");

        let none: shelbi_core::IssueTrackerConfig =
            yaml_serde::from_str("backend: github\ngithub:\n  repo: owner/repo\n").unwrap();
        assert!(board_rules_lines("proj", &none, now).is_empty());

        match prev {
            Some(v) => std::env::set_var("SHELBI_HOME", v),
            None => std::env::remove_var("SHELBI_HOME"),
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn linear_report_projects_the_requests_bucket_and_names_callers() {
        use shelbi_state::linear_client::{BucketSnapshot, LinearBudget, RequestLogEntry};
        let now = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let entry = |secs_ago: i64, caller: &str, outcome: &str| RequestLogEntry {
            at: now - chrono::Duration::seconds(secs_ago),
            op: "Issues".into(),
            outcome: outcome.into(),
            millis: 40,
            caller: caller.into(),
        };
        // 60 requests in the last minute: 3,600/hr against 100 left.
        let mut requests: Vec<_> = (0..40).map(|i| entry(60 - i, "daemon", "ok")).collect();
        requests.extend((0..19).map(|i| entry(30 - i, "cli", "ok")));
        requests.push(entry(5, "cli", "err:timeout"));
        requests.push(entry(1, "daemon", "err:parked"));
        let health = LinearHealth {
            conn: shelbi_core::LinearConnection::for_team("ENG"),
            key_source: Some("the macOS keychain".into()),
            budget: Some(LinearBudget {
                requests: BucketSnapshot { limit: Some(1500), remaining: Some(100), reset_at: None },
                complexity: BucketSnapshot { limit: Some(250_000), remaining: Some(90_000), reset_at: None },
                parked_until: Some(now.timestamp() + 120),
                updated_at: None,
            }),
            account: Some("ada".into()),
            last_refresh: None,
            refresh_error: None,
            requests,
        };
        let out = linear_report("lin", &health, now);
        for want in [
            "Linear API budget health for `lin`:\n",
            "  api key: from the macOS keychain\n",
            "  account: ada · team ENG\n",
            "  requests: ~3600/hr (60 in the last hour) · 100 of 1500 remaining · exhausts in ~1m\n",
            "WARNING: at the observed rate the requests budget runs out",
            "Top callers: daemon (40 req), cli (20 req)\n",
            "1 failed attempt(s): timeout (1)\n",
            "  complexity: 90000 of 250000 remaining\n",
            "  rate limited: RATELIMITED, requests paused until ",
        ] {
            assert!(out.contains(want), "missing {want:?} in:\n{out}");
        }
        assert!(!out.contains("graphql") && !out.contains("GitHub"), "{out}");

        // No key: the fix is named.
        let none = LinearHealth { key_source: None, budget: None, requests: Vec::new(), ..health };
        let out = linear_report("lin", &none, now);
        assert!(out.contains("api key: MISSING; run `shelbi tracker linear login`"), "{out}");
        assert!(out.contains("requests: 0 in the last hour · remaining unknown · idle"), "{out}");
    }

    fn entry(caller: &str, budget: Budget, at: DateTime<Utc>) -> RequestEntry {
        RequestEntry {
            at,
            budget,
            caller: caller.to_string(),
            spent: true,
            not_modified: false,
            err_class: None,
            cost: None,
        }
    }

    /// A spent GraphQL entry carrying a point `cost`.
    fn cost_entry(caller: &str, cost: u64, at: DateTime<Utc>) -> RequestEntry {
        RequestEntry {
            at,
            budget: Budget::Graphql,
            caller: caller.to_string(),
            spent: true,
            not_modified: false,
            err_class: None,
            cost: Some(cost),
        }
    }

    fn failed_entry(class: &str, budget: Budget, at: DateTime<Utc>) -> RequestEntry {
        RequestEntry {
            at,
            budget,
            caller: "issue-fetch".to_string(),
            spent: false,
            not_modified: false,
            err_class: Some(class.to_string()),
            cost: None,
        }
    }

    #[test]
    fn an_id_held_by_both_halves_names_both() {
        let home = shelbi_state::IssueHome::Tracker {
            backend: shelbi_core::IssueTrackerBackend::Linear,
            identifier: Some("ENG-7".into()),
            url: Some("https://linear.app/acme/issue/ENG-7".into()),
            rank: None,
        };
        assert!(id_collision_lines(&[]).is_empty());
        let lines = id_collision_lines(&[("eng-7".into(), home)]);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].contains("held twice (1)"), "{lines:?}");
        assert_eq!(lines[1], "  eng-7: tasks/eng-7.md and linear ENG-7 https://linear.app/acme/issue/ENG-7");
    }

    #[test]
    fn rotation_report_names_blockers_only_when_deferred() {
        const MIB: u64 = 1024 * 1024;
        let now = Utc::now();
        let mut status = shelbi_state::EventLogRotationStatus {
            len: 10 * MIB,
            limit: 8 * MIB,
            ceiling: 32 * MIB,
            blockers: vec![
                shelbi_state::EventLogBlocker {
                    project: "chartme".to_string(),
                    cursor: Some(1234),
                    behind: Some(3 * MIB),
                    last_ack: Some(now - chrono::Duration::days(2)),
                },
                shelbi_state::EventLogBlocker {
                    project: "garbled".to_string(),
                    cursor: None,
                    behind: None,
                    last_ack: None,
                },
            ],
        };
        assert_eq!(
            event_log_rotation_report(&status, now),
            vec![
                "events.log rotation: DEFERRED (10.0 MiB, limit 8.0 MiB, forced at 32.0 MiB)",
                "  ⚠ held back by projects still reading the previous generation:",
                "    chartme: cursor 1234, 3.0 MiB behind, last acked 2d ago",
                "    garbled: unreadable cursor, last ack unknown",
            ]
        );

        // A lagging cursor under the limit isn't holding anything back yet.
        status.len = 2 * MIB;
        assert_eq!(
            event_log_rotation_report(&status, now),
            vec!["events.log rotation: ok (2.0 MiB of 8.0 MiB)"]
        );

        // Over the limit with nothing in the way isn't a deferral, and doesn't
        // read like one.
        status.len = 9 * MIB;
        status.blockers.clear();
        assert_eq!(
            event_log_rotation_report(&status, now),
            vec!["events.log rotation: ok (9.0 MiB, over the 8.0 MiB limit, rotates on the next event)"]
        );
    }

    #[test]
    fn observed_rate_is_span_based() {
        let now = Utc::now();
        // 10 entries spanning 10s → 1 req/s.
        let entries: Vec<RequestEntry> = (0..10)
            .map(|i| entry("pollers", Budget::Rest, now - chrono::Duration::seconds(10 - i)))
            .collect();
        let refs: Vec<&RequestEntry> = entries.iter().collect();
        let rate = observed_rate(&refs, now).unwrap();
        assert!((rate - 1.0).abs() < 0.2, "≈1 req/s over a 10s span, got {rate}");
    }

    #[test]
    fn ten_per_second_exhausts_a_full_budget_in_well_under_thirty_minutes() {
        // The acceptance shape: 10 req/s against the 5,000 REST budget.
        let exhaust = seconds_to_exhaustion(10.0, Some(5_000));
        assert!(exhaust < EXHAUSTION_WARN.as_secs_f64(), "{exhaust}s should be < 1800s");
        assert!((exhaust - 500.0).abs() < 1e-6);
    }

    #[test]
    fn top_callers_ranks_by_count() {
        let now = Utc::now();
        let entries = [
            entry("pollers", Budget::Rest, now),
            entry("pollers", Budget::Rest, now),
            entry("write", Budget::Rest, now),
        ];
        let refs: Vec<&RequestEntry> = entries.iter().collect();
        let ranked = top_callers(&refs);
        assert_eq!(ranked[0], ("pollers".to_string(), 2u64));
        assert_eq!(ranked[1], ("write".to_string(), 1u64));
    }

    /// The acceptance path (plan Phase 3): a simulated ~10-requests-per-second log
    /// drives the observed rate high enough that the REST budget would exhaust in
    /// well under 30 minutes, so the doctor warns and names the top caller. Reads
    /// the real request log through `gh_requests`, so the whole read path is
    /// exercised, not just the arithmetic.
    #[test]
    fn a_ten_per_second_log_fires_the_warning_and_names_the_caller() {
        let _lock = crate::commands::test_support::ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let home = std::env::temp_dir().join(format!(
            "shelbi-doctor-rate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let now = Utc::now();
        // 100 REST requests spread across ~10s → ≈10 req/s, all from `pollers`.
        for i in 0..100 {
            shelbi_state::gh_requests::record_request_at(
                Budget::Rest,
                "pollers",
                shelbi_state::gh_requests::Outcome::Ok,
                now - chrono::Duration::milliseconds(100 * (100 - i)),
            );
        }

        let entries = gh_requests::recent_entries(OBSERVATION_WINDOW, now);
        let rest: Vec<&RequestEntry> = entries.iter().filter(|e| e.budget == Budget::Rest).collect();
        let rate = observed_rate(&rest, now).expect("a rate over the burst");
        assert!(rate > 5.0, "≈10 req/s expected, got {rate}");

        // Against the full 5,000 REST budget this exhausts in ~500s — under 30 min.
        let exhaust = seconds_to_exhaustion(rate, Some(5_000));
        assert!(
            exhaust < EXHAUSTION_WARN.as_secs_f64(),
            "{exhaust}s should trip the < 30m warning"
        );
        // And the doctor names the caller driving it.
        let callers = top_callers(&rest);
        assert_eq!(callers[0].0, "pollers", "the warning names the top caller");

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// AC3: a dead network (100 connection failures, 2 real fetches) must not
    /// read as a burn rate — the projection is built on *spent* requests only, so
    /// the observed rate stays low and no false exhaustion warning fires.
    #[test]
    fn failed_attempts_do_not_inflate_the_spend_rate() {
        let now = Utc::now();
        let mut entries: Vec<RequestEntry> = (0..100)
            .map(|i| {
                failed_entry("conn", Budget::Graphql, now - chrono::Duration::milliseconds(100 * (100 - i)))
            })
            .collect();
        // Two genuinely spent fetches over ~5s.
        entries.push(entry("issue-fetch", Budget::Graphql, now - chrono::Duration::seconds(5)));
        entries.push(entry("issue-fetch", Budget::Graphql, now));

        let spent: Vec<&RequestEntry> = entries.iter().filter(|e| e.spent).collect();
        let failed: Vec<&RequestEntry> = entries.iter().filter(|e| !e.spent).collect();
        assert_eq!(failed.len(), 100, "the connection failures are counted as attempts");

        let rate = observed_rate(&spent, now).expect("a rate over the spent requests");
        // 2 spent over ~5s ≈ 0.4 req/s — nowhere near the ~10 req/s a naive
        // count-all rate would have faked from the dead network.
        assert!(rate < 1.0, "spend rate stays low despite 100 failed attempts, got {rate}");
        let exhaust = seconds_to_exhaustion(rate, Some(5_000));
        assert!(
            exhaust >= EXHAUSTION_WARN.as_secs_f64(),
            "no false exhaustion warning from a dead network ({exhaust}s)"
        );
    }

    fn not_modified_entry(budget: Budget, at: DateTime<Utc>) -> RequestEntry {
        RequestEntry {
            at,
            budget,
            caller: "issue-fetch".to_string(),
            spent: false,
            not_modified: true,
            err_class: None,
            cost: None,
        }
    }

    /// AC3: the GraphQL projection is **points**-based. A burst of id-searches
    /// that looks cheap on a request rate still spends a point each, so the
    /// points rate projects the real exhaustion — and matches the `remaining`
    /// delta the hub observed (~38 points per 30s tick ⇒ ~4,560/hr).
    #[test]
    fn graphql_projection_is_points_based_and_matches_the_remaining_delta() {
        let now = Utc::now();
        // One tick's worth of the live burst: 13 id-searches (1 pt each) + two
        // issue-fetch batches costing 10 and 15 points — 38 points over ~8s.
        let mut entries: Vec<RequestEntry> = (0..13)
            .map(|i| cost_entry("id-search", 1, now - chrono::Duration::seconds(8 - i / 2)))
            .collect();
        entries.push(cost_entry("issue-fetch", 10, now - chrono::Duration::seconds(1)));
        entries.push(cost_entry("issue-fetch", 15, now));

        let spent: Vec<&RequestEntry> = entries.iter().collect();
        assert_eq!(spend_total(&spent), 38, "13 + 10 + 15 points spent this tick");

        // The points rate (38 / ~8s ≈ 4.75 pts/s) projects the 5,000-point budget
        // to exhaust in ~1,050s — well under 30 min — where the 15-request count
        // over 8s (~1.9/s) would have projected ~44 min and hidden the burn.
        let rate = observed_rate(&spent, now).expect("a points rate");
        let exhaust = seconds_to_exhaustion(rate, Some(5_000));
        assert!(
            exhaust < EXHAUSTION_WARN.as_secs_f64(),
            "points projection trips the <30m warning ({exhaust}s)"
        );
        // And the costly issue-fetch outranks the many cheap id-searches by spend.
        let callers = top_callers(&spent);
        assert_eq!(callers[0], ("issue-fetch".to_string(), 25u64));
        assert_eq!(callers[1], ("id-search".to_string(), 13u64));
    }

    /// A pre-`cost=` GraphQL line (an older shelbi) charges one point, so the
    /// projection degrades to the request count rather than reading as zero spend.
    #[test]
    fn a_costless_graphql_line_charges_one_point() {
        let now = Utc::now();
        let e = entry("id-search", Budget::Graphql, now);
        assert_eq!(entry_spend(&e), 1);
    }

    /// A 304 is neither spend nor a failed attempt: it stays out of the failed
    /// set the doctor prints as "failed attempt(s)" and out of the spend rate.
    #[test]
    fn not_modified_reads_are_counted_apart_from_spend_and_failures() {
        let now = Utc::now();
        let mine = [
            entry("issue-fetch", Budget::Rest, now),
            not_modified_entry(Budget::Rest, now),
            not_modified_entry(Budget::Rest, now),
            failed_entry("conn", Budget::Rest, now),
        ];
        // Mirror `report_budget`'s bucketing.
        let spent: Vec<&RequestEntry> = mine.iter().filter(|e| e.spent).collect();
        let failed: Vec<&RequestEntry> =
            mine.iter().filter(|e| !e.spent && !e.not_modified).collect();
        let not_modified = mine.iter().filter(|e| e.not_modified).count();
        assert_eq!(spent.len(), 1, "only the 200 spends");
        assert_eq!(failed.len(), 1, "the 304s are not failed attempts");
        assert_eq!(not_modified, 2, "the 304s are counted on their own");
        // The failed-attempt line never names a 304.
        assert!(
            failed.iter().all(|e| e.err_class.as_deref() == Some("conn")),
            "the failed set holds only real failures"
        );
    }
}
