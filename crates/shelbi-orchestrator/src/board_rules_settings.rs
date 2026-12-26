//! Settings ▸ Issues' Board rules, run where the project lives
//! ([`shelbi_app::settings::board_rules`]): saves, previews and the rule
//! builder's picker values, for this machine's project or a far window's
//! (through [`crate::far`]).
//!
//! - **Save** validates the list as `shelbi tracker rules` does: problems
//!   with the rule being saved refuse it (a duplicate name, an unknown
//!   workflow, a label the tracker doesn't have); problems elsewhere are
//!   returned as warnings. It writes through
//!   [`shelbi_state::tracker_config::write_board_rules`], which keeps every
//!   rule the edit didn't touch as written, comments included.
//! - **Preview** evaluates the rules over the open issues in scope with the
//!   board's own evaluator: GitHub's last board read (no request) or one cold
//!   read; on Linear one page of the team's open issues (up to
//!   [`LINEAR_PREVIEW_CAP`]), read at most once a minute, and the rules'
//!   names resolved.
//! - **Choices** reads the tracker's labels, users, projects, milestones and
//!   issue types, the project's statuses and workflows, and whether the
//!   GitHub login can read Projects (`gh auth status`).

use std::sync::Mutex;
use std::time::{Duration, Instant};

use shelbi_app::settings::board_rules::{
    copy, ChoiceItem, PreviewAnswer, ProjectsAccess, RuleChoices, RulesReply, RulesRequest, Saved,
};
use shelbi_core::matching::{
    self, check_references, preview_rule, preview_rules, validate_rules, BoardRule, DiagnosticLevel, PreviewIssue,
    Resolution, RuleDiagnostic, RulesContext,
};
use shelbi_core::{IssueTrackerBackend, IssueTrackerConfig, StatusCategory};
use shelbi_state::board_rules as br;
use shelbi_state::tracker_config::{rules_block, write_board_rules};

/// How many of a Linear team's open issues a preview reads (one page).
pub const LINEAR_PREVIEW_CAP: u32 = 250;

/// How long a Linear preview's issues are reused.
const LINEAR_PREVIEW_TTL: Duration = Duration::from_secs(60);

/// Answer `req` for `project` on this machine.
pub fn answer(project: &str, req: RulesRequest) -> RulesReply {
    match req {
        RulesRequest::Save { rules, touched } => RulesReply::Saved(save(project, &rules, touched.as_deref())),
        RulesRequest::Preview { rules, rule, sample } => RulesReply::Preview(preview(project, &rules, rule, sample)),
        RulesRequest::Choices => RulesReply::Choices(choices(project)),
    }
}

fn load(project: &str) -> Result<IssueTrackerConfig, String> {
    let cfg = shelbi_state::load_project(project).map_err(|e| e.to_string())?;
    rules_block(&cfg.issue_tracker).map_err(|e| e.to_string())?;
    Ok(cfg.issue_tracker)
}

/// The ids and names of the project's finished statuses.
fn terminal_statuses(project: &str) -> Option<Vec<String>> {
    let statuses = shelbi_state::load_project_statuses(project).ok()?;
    Some(
        statuses
            .statuses
            .iter()
            .filter(|s| matches!(s.category, StatusCategory::Done | StatusCategory::Archived))
            .flat_map(|s| [s.id.clone(), s.name.clone()])
            .collect(),
    )
}

fn workflow_ids(project: &str) -> Option<Vec<String>> {
    shelbi_state::list_workflows(project).ok().map(|ws| ws.into_iter().map(|w| w.name).collect())
}

/// Validate `rules`, refuse problems with `touched`, write them.
pub fn save(project: &str, rules: &[BoardRule], touched: Option<&str>) -> Result<Saved, String> {
    let tracker = load(project)?;
    let workflows = workflow_ids(project);
    let terminal = terminal_statuses(project);
    let rctx = RulesContext {
        backend: tracker.backend,
        workflows: workflows.as_deref(),
        terminal_statuses: terminal.as_deref(),
    };
    let mut diags = validate_rules(rules, &rctx);
    let mut notes = Vec::new();
    let is_touched =
        |d: &RuleDiagnostic| touched.is_some_and(|t| d.rule.as_deref().is_some_and(|r| r.trim().eq_ignore_ascii_case(t.trim())));
    let refusals = |diags: &[RuleDiagnostic]| -> Result<(), String> {
        let lines: Vec<String> = diags
            .iter()
            .filter(|d| d.level == DiagnosticLevel::Error && is_touched(d))
            .map(|d| sentence(&d.message))
            .collect();
        if lines.is_empty() {
            Ok(())
        } else {
            Err(lines.join(" "))
        }
    };
    refusals(&diags)?;
    // The touched rule's names, checked against the tracker (plan §3.3: the
    // pickers offer only real values, and a save refuses an unknown one).
    if let Some(name) = touched {
        let touched_rules: Vec<BoardRule> =
            rules.iter().filter(|r| r.name.trim().eq_ignore_ascii_case(name.trim())).cloned().collect();
        if !matching::rule_names(&touched_rules).is_empty() {
            match resolve_for_save(project, &tracker, rules) {
                Ok(res) => diags.extend(check_references(rules, &res, tracker.backend)),
                Err(why) => notes.push(format!("Saved without checking the names against the tracker ({why}).")),
            }
        }
    }
    refusals(&diags)?;
    let file = write_board_rules(project, rules).map_err(|e| e.to_string())?;
    if tracker.has_legacy_filters() && tracker.effective_rules() != rules {
        notes.push(copy::OLDER_FILTERS_SAVED.into());
    }
    let mut warnings: Vec<String> = diags
        .iter()
        .filter(|d| d.level != DiagnosticLevel::Hint && !is_touched(d))
        .map(|d| sentence(&d.message))
        .collect();
    warnings.extend(notes);
    Ok(Saved { file: file.display().to_string(), warnings })
}

fn sentence(s: &str) -> String {
    let s = shelbi_app::settings::board_rules::sentence(s.trim());
    if s.ends_with(['.', '?', '!']) {
        s
    } else {
        format!("{s}.")
    }
}

/// The names `rules` use, checked against the tracker now (GitHub's cached
/// check when it covers them and is fresh).
pub(crate) fn resolve_for_save(project: &str, tracker: &IssueTrackerConfig, rules: &[BoardRule]) -> Result<Resolution, String> {
    match tracker.backend {
        IssueTrackerBackend::Github => {
            let gh = tracker.github.as_ref().ok_or("no GitHub repository")?;
            let store = shelbi_state::GitHubStore::new(project, gh.repo.clone()).with_rules(rules.to_vec());
            let check = store.board_rules_check();
            if let Some(e) = check.as_ref().and_then(|c| c.error.clone()) {
                return Err(e.lines().next().unwrap_or_default().to_string());
            }
            let rows = scan_rows(project, &gh.repo, rules).unwrap_or_default();
            Ok(br::github_resolution(rules, viewer_login(project).as_deref(), check.as_ref(), &rows))
        }
        IssueTrackerBackend::Linear => {
            let conn = tracker.linear.as_ref().ok_or("no Linear team")?.with_board_rules(rules.to_vec());
            let client = shelbi_state::linear_client::LinearClient::for_project(Some(project)).map_err(|e| e.to_string())?;
            shelbi_state::linear_client::resolve_board_rules(&client, &conn)
                .map(|b| b.resolution)
                .map_err(|e| e.to_string())
        }
        other => Err(format!("a {other} board has no rules")),
    }
}

fn viewer_login(project: &str) -> Option<String> {
    shelbi_state::board_index::read_board_index(project).and_then(|i| i.viewer_login)
}

/// The last board read's open issues, when it serves `rules`.
fn scan_rows(project: &str, repo: &str, rules: &[BoardRule]) -> Option<Vec<br::ScanRow>> {
    let identity = shelbi_state::board_index::github_board_repo(repo);
    br::read_tracker_scan(project).filter(|s| s.serves(&identity, br::rules_use_projects(rules))).map(|s| s.issues)
}

/// One issue a preview runs over.
struct Owned {
    id: String,
    reference: String,
    title: String,
    facts: matching::IssueFacts,
    /// Sort key: newest first.
    order: i64,
}

/// Count `rules` (and the rule at `rule`) over the open issues in scope.
pub fn preview(project: &str, rules: &[BoardRule], rule: Option<usize>, sample: usize) -> Result<PreviewAnswer, String> {
    let tracker = load(project)?;
    let (mut owned, res, capped, source) = match tracker.backend {
        IssueTrackerBackend::Github => github_issues(project, &tracker, rules)?,
        IssueTrackerBackend::Linear => linear_issues(project, &tracker, rules)?,
        other => return Err(format!("a {other} board has no rules")),
    };
    owned.sort_by_key(|o| std::cmp::Reverse(o.order));
    Ok(evaluate(rules, rule, sample, &owned, res, capped, source))
}

fn evaluate(
    rules: &[BoardRule],
    rule: Option<usize>,
    sample: usize,
    owned: &[Owned],
    res: Resolution,
    capped: bool,
    source: String,
) -> PreviewAnswer {
    let issues: Vec<PreviewIssue<'_>> = owned
        .iter()
        .map(|o| PreviewIssue { id: &o.id, title: &o.title, reference: &o.reference, facts: &o.facts })
        .collect();
    PreviewAnswer {
        // The list's sample names the rules each of the rule's sample
        // matches, so it holds every board issue the rule's sample could be.
        list: preview_rules(rules, &issues, &res, if rule.is_some() { usize::MAX } else { sample }),
        rule: rule.filter(|i| *i < rules.len()).map(|i| preview_rule(rules, i, &issues, &res, sample)),
        capped,
        source,
        resolution: res,
    }
}

type Read = (Vec<Owned>, Resolution, bool, String);

fn github_issues(project: &str, tracker: &IssueTrackerConfig, rules: &[BoardRule]) -> Result<Read, String> {
    let gh = tracker.github.as_ref().ok_or("no GitHub repository")?;
    let store = shelbi_state::GitHubStore::new(project, gh.repo.clone()).with_rules(rules.to_vec());
    let read = store.rules_preview_rows(false).map_err(|e| e.to_string())?;
    // A name check only when there's a fresh one to hand: a preview never
    // waits on GitHub for it (Save checks).
    let check = store.cached_board_rules_check();
    let mut res = br::github_resolution(rules, viewer_login(project).as_deref(), check.as_ref(), &read.rows);
    if res.me.is_none() {
        res.me = read.viewer.as_deref().map(br::github_id);
    }
    let source = if read.from_cache { "the last board read" } else { "GitHub, read now" };
    let owned = read
        .rows
        .into_iter()
        .map(|r| Owned {
            id: r.issue.task.id.clone(),
            reference: format!("#{}", r.number),
            title: r.issue.task.title.clone(),
            facts: r.facts,
            order: r.number,
        })
        .collect();
    Ok((owned, res, false, source.into()))
}

/// The last Linear scope read per project, reused for [`LINEAR_PREVIEW_TTL`].
static LINEAR_SCOPE: Mutex<Vec<ScopeRead>> = Mutex::new(Vec::new());

/// One [`LINEAR_SCOPE`] entry: project, team id, when, the issues, more past
/// the cap.
type ScopeRead = (String, String, Instant, Vec<shelbi_state::linear_store::preview::ScopeIssue>, bool);

fn linear_issues(project: &str, tracker: &IssueTrackerConfig, rules: &[BoardRule]) -> Result<Read, String> {
    let conn = tracker.linear.as_ref().ok_or("no Linear team")?.with_board_rules(rules.to_vec());
    let client = shelbi_state::linear_client::LinearClient::for_project(Some(project)).map_err(|e| e.to_string())?;
    let board = shelbi_state::linear_client::resolve_board_rules(&client, &conn).map_err(|e| e.to_string())?;
    let cached = LINEAR_SCOPE.lock().ok().and_then(|memo| {
        memo.iter()
            .find(|(p, team, at, _, _)| p == project && *team == board.team_id && at.elapsed() < LINEAR_PREVIEW_TTL)
            .map(|(_, _, _, issues, more)| (issues.clone(), *more))
    });
    let (issues, more) = match cached {
        Some(hit) => hit,
        None => {
            let read = shelbi_state::linear_store::preview::scope_issues(&client, &board.team_id, LINEAR_PREVIEW_CAP)
                .map_err(|e| e.to_string())?;
            if let Ok(mut memo) = LINEAR_SCOPE.lock() {
                memo.retain(|(p, ..)| p != project);
                memo.push((project.to_string(), board.team_id.clone(), Instant::now(), read.0.clone(), read.1));
            }
            read
        }
    };
    let owned = issues
        .into_iter()
        .enumerate()
        .map(|(i, s)| Owned { id: s.id, reference: s.reference, title: s.title, facts: s.facts, order: -(i as i64) })
        .collect();
    Ok((owned, board.resolution, more, format!("Linear {}, read now", board.team_key)))
}

/// The builder's picker values.
pub fn choices(project: &str) -> Result<RuleChoices, String> {
    let tracker = load(project)?;
    let mut out = RuleChoices {
        workflows: workflow_ids(project).unwrap_or_default(),
        statuses: shelbi_state::load_project_statuses(project)
            .map(|s| s.statuses.iter().map(|st| ChoiceItem::named(st.name.clone())).collect())
            .unwrap_or_default(),
        ..RuleChoices::default()
    };
    match tracker.backend {
        IssueTrackerBackend::Github => {
            let gh = tracker.github.as_ref().ok_or("no GitHub repository")?;
            let access = github_projects_access();
            out.projects_access = access;
            let store = shelbi_state::GitHubStore::new(project, gh.repo.clone());
            match store.rule_choices(access == ProjectsAccess::Granted) {
                Ok(c) => {
                    out.labels = c
                        .labels
                        .into_iter()
                        .map(|(name, color)| ChoiceItem {
                            label: name.clone(),
                            value: name,
                            color: (!color.is_empty()).then_some(color),
                        })
                        .collect();
                    out.users = c
                        .users
                        .into_iter()
                        .map(|(login, name)| ChoiceItem {
                            label: if name.trim().is_empty() { login.clone() } else { format!("{name} ({login})") },
                            value: login,
                            color: None,
                        })
                        .collect();
                    out.milestones = c.milestones.into_iter().map(ChoiceItem::named).collect();
                    out.types = c.types.into_iter().map(ChoiceItem::named).collect();
                    out.projects = c.projects.into_iter().map(ChoiceItem::named).collect();
                    if c.projects_scope_missing {
                        out.projects_access = ProjectsAccess::Missing;
                    }
                }
                Err(e) => out.problems.push(format!("Couldn't read the repository's labels and users: {e}")),
            }
            // Labels on the board's open issues, in case the listing stopped
            // short.
            if let Some(rows) = scan_rows(project, &gh.repo, &[]) {
                for r in &rows {
                    for l in &r.facts.labels {
                        if !l.name.starts_with("shelbi:") && !out.labels.iter().any(|c| c.value.eq_ignore_ascii_case(&l.name)) {
                            out.labels.push(ChoiceItem::named(l.name.clone()));
                        }
                    }
                }
            }
        }
        IssueTrackerBackend::Linear => {
            let conn = tracker.linear.as_ref().ok_or("no Linear team")?;
            let client =
                shelbi_state::linear_client::LinearClient::for_project(Some(project)).map_err(|e| e.to_string())?;
            let teams = client.teams().map_err(|e| e.to_string())?;
            let team = teams
                .iter()
                .find(|t| t.key.eq_ignore_ascii_case(conn.team.trim()) || t.id == conn.team.trim())
                .ok_or_else(|| format!("no Linear team `{}`", conn.team.trim()))?;
            let mut problem = |what: &str, e: shelbi_state::linear_client::LinearError| {
                out.problems.push(format!("Couldn't read the team's {what}: {e}"));
            };
            match client.labels(&team.id) {
                Ok(ls) => {
                    out.labels = ls
                        .into_iter()
                        .map(|l| ChoiceItem {
                            label: l.name.clone(),
                            value: l.name,
                            color: Some(l.color.trim_start_matches('#').to_string()).filter(|c| !c.is_empty()),
                        })
                        .collect()
                }
                Err(e) => problem("labels", e),
            }
            match client.team_members(&team.id) {
                Ok(us) => {
                    out.users = us
                        .into_iter()
                        .filter(|u| u.active)
                        .map(|u| ChoiceItem {
                            label: u.name.clone(),
                            value: if u.email.is_empty() { u.name } else { u.email },
                            color: None,
                        })
                        .collect()
                }
                Err(e) => problem("members", e),
            }
            match client.team_projects(&team.id) {
                Ok(ps) => out.projects = ps.into_iter().map(|p| ChoiceItem::named(p.name)).collect(),
                Err(e) => problem("projects", e),
            }
            match client.team_milestones(&team.id) {
                Ok(ms) => out.milestones = ms.into_iter().map(|m| ChoiceItem::named(m.name)).collect(),
                Err(e) => problem("milestones", e),
            }
            // The rules' statuses are the team's workflow states.
            if let Ok(states) = client.team_states(&team.id) {
                out.statuses = states.into_iter().map(|s| ChoiceItem::named(s.name)).collect();
            }
        }
        other => return Err(format!("a {other} board has no rules")),
    }
    Ok(out)
}

/// Whether this machine's `gh` login can read Projects: its token's scopes,
/// from `gh auth status`.
pub fn github_projects_access() -> ProjectsAccess {
    let out = shelbi_core::gh_cli::command()
        .args(["auth", "status", "--hostname", "github.com"])
        .stdin(std::process::Stdio::null())
        .output();
    match out {
        Ok(o) => {
            let text = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
            projects_access_in(&text)
        }
        Err(_) => ProjectsAccess::Missing,
    }
}

/// [`github_projects_access`] over `gh auth status`'s text: a `Token
/// scopes:` line naming `read:project` or `project` grants it. A login whose
/// scopes `gh` doesn't list (a fine-grained token, `GH_TOKEN`) is taken as
/// granted: its board read will say otherwise.
pub fn projects_access_in(status: &str) -> ProjectsAccess {
    let Some(line) = status.lines().find(|l| l.contains("Token scopes:")) else {
        return ProjectsAccess::Granted;
    };
    let scopes = line.split_once("Token scopes:").map(|(_, s)| s).unwrap_or_default();
    let granted = scopes.split(',').map(|s| s.trim().trim_matches('\'').trim_matches('"')).any(|s| s == "read:project" || s == "project");
    if granted {
        ProjectsAccess::Granted
    } else {
        ProjectsAccess::Missing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_scope_line_says_whether_projects_can_be_read() {
        let missing = "github.com\n  ✓ Logged in to github.com account jlong (keyring)\n  - Token scopes: 'admin:public_key', 'gist', 'read:org', 'repo'\n";
        assert_eq!(projects_access_in(missing), ProjectsAccess::Missing);
        assert_eq!(projects_access_in(&missing.replace("'gist'", "'read:project'")), ProjectsAccess::Granted);
        assert_eq!(projects_access_in(&missing.replace("'gist'", "'project'")), ProjectsAccess::Granted);
        assert_eq!(projects_access_in("github.com\n  ✓ Logged in (GH_TOKEN)\n"), ProjectsAccess::Granted);
    }

    fn rules() -> Vec<BoardRule> {
        shelbi_app::settings::board_rules::fixture::rules()
    }

    /// A GitHub project whose rules are hand-commented YAML.
    fn github_project(name: &str) -> (crate::test_lock::IsolatedHome, std::path::PathBuf) {
        let guard = crate::test_lock::isolated_home();
        let home = std::path::PathBuf::from(std::env::var_os("SHELBI_HOME").unwrap());
        let dir = shelbi_state::projects_dir_in(&home);
        std::fs::create_dir_all(dir.join(name)).unwrap();
        let file = dir.join(format!("{name}.yaml"));
        std::fs::write(
            &file,
            format!(
                "# {name}\nname: {name}\nrepo: /tmp/{name}\ndefault_branch: main\n\
orchestrator:\n  runner: claude\nagent_runners:\n  claude:\n    command: claude\n    flags: []\n\
machines:\n  - name: local\n    kind: local\n    work_dir: /tmp/{name}\nworkspaces: []\n\
issue_tracker:\n  backend: github\n  github:\n    repo: jlong/shelbi\n    rules:\n      # Mine, always.\n      - name: Mine\n        match: {{ assignee: me }}\n"
            ),
        )
        .unwrap();
        (guard, file)
    }

    #[test]
    fn a_save_writes_the_rules_and_keeps_comments_on_rules_it_left_alone() {
        let (_home, file) = github_project("rules-save");
        let mut list = shelbi_state::tracker_config::board_rules(&shelbi_state::load_project("rules-save").unwrap().issue_tracker);
        list.push(BoardRule::exclude("Hidden", matching::Condition::default()));
        // No `touched` rule names anything: no tracker is asked.
        let saved = save("rules-save", &list, None).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("# Mine, always.") && text.contains("name: Hidden") && text.contains("exclude: true"), "{text}");
        assert!(saved.warnings.iter().any(|w| w.contains("Hidden")), "an exclude rule matching everything is a warning: {saved:?}");
    }

    #[test]
    fn a_save_over_the_older_linear_filters_says_what_it_means_for_older_versions() {
        let (_home, file) = github_project("rules-older");
        let text = std::fs::read_to_string(&file).unwrap();
        let project = text.split_once("issue_tracker:").unwrap().0;
        std::fs::write(
            &file,
            format!("{project}issue_tracker:\n  backend: linear\n  linear:\n    team: ENG\n    label: shelbi\n"),
        )
        .unwrap();
        let tracker = || shelbi_state::load_project("rules-older").unwrap().issue_tracker;
        let mut list = tracker().effective_rules();
        // Saved as it was: nothing changed, nothing to say.
        assert_eq!(save("rules-older", &list, None).unwrap().warnings, Vec::<String>::new());
        assert!(tracker().has_legacy_filters());

        list[0].enabled = false;
        let saved = save("rules-older", &list, None).unwrap();
        assert!(saved.warnings.iter().any(|w| w == copy::OLDER_FILTERS_SAVED), "{saved:?}");
        assert!(!tracker().has_legacy_filters());
        assert_eq!(tracker().effective_rules(), list);
    }

    #[test]
    fn a_save_refuses_problems_with_the_rule_it_is_about() {
        let (_home, file) = github_project("rules-refuse");
        let before = std::fs::read_to_string(&file).unwrap();
        let mut list = rules();
        list.push(list[0].clone());
        let err = save("rules-refuse", &list, Some("My work")).unwrap_err();
        assert!(err.to_lowercase().contains("my work"), "{err}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), before, "nothing written");
    }

    #[test]
    fn a_preview_runs_the_evaluator_over_the_issues_given() {
        let owned: Vec<Owned> = (1..=3)
            .map(|n| Owned {
                id: format!("i{n}"),
                reference: format!("#{n}"),
                title: format!("Issue {n}"),
                facts: matching::IssueFacts {
                    labels: if n == 2 { vec![matching::FactRef::new("bug", "bug")] } else { Vec::new() },
                    ..Default::default()
                },
                order: n,
            })
            .collect();
        let mut res = Resolution::default();
        res.insert(matching::Field::Label, "bug", ["bug"]);
        let rule = BoardRule::include(
            "Bugs",
            matching::Condition::field(matching::FieldCondition::any_of(matching::Field::Label, [matching::Value::name("bug")])),
        );
        let p = evaluate(&[rule], Some(0), 5, &owned, res, false, "test".into());
        assert_eq!((p.list.scope, p.list.on_board, p.rule.unwrap().matches), (3, 1, 1));
    }
}
