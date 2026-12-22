//! Resolve a Linear connection's board rules (`issue_tracker.linear.rules`,
//! or the legacy filters as one rule) into the ids the compiled filter and
//! the evaluator compare (`docs:Plans/tracker-matching-rules.md` §1.6, §2.3).
//!
//! The team must resolve (it scopes every read); any other name that matches
//! nothing is left out of the [`Resolution`], so the board reports it as a
//! broken reference instead of failing: an include rule's condition on it
//! matches nothing, and an exclude rule naming it is ignored (the user's
//! decision U10). Only the lists the rules need are read (labels, members,
//! projects, milestones, states, cycles, teams), once each.
//!
//! The result is cached in `linear.json` keyed by the team and the rules as
//! applied, so a board read makes no extra request; editing the rules misses
//! and re-resolves. A rule on a relative cycle (`cycle: current`) also expires
//! the cache when the current cycle ends, so the board re-reads at rollover.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use shelbi_core::matching::{rule_names, BoardRule, CycleRef, Field, Resolution, Value};
use shelbi_core::LinearConnection;

use super::client::LinearClient;
use super::error::{LinearError, LinearResult};
use super::filters::{filter_cache_path, pick_team, read_cache_doc, write_cache_doc};
use super::queries::{LinearLabel, LinearMilestone, LinearProject, LinearState, LinearTeam, LinearUser};

/// The key under `linear.json` this cache owns.
pub(crate) const RULES_CACHE_KEY: &str = "board_rules";

/// Bumped when [`LinearBoardRules`] changes shape; an older entry re-resolves.
const RULES_CACHE_VERSION: u32 = 1;

/// How long a resolution naming a relative cycle is kept when the team has
/// no current cycle to end (a new one may start).
const NO_CYCLE_RECHECK: chrono::Duration = chrono::Duration::hours(1);

/// A Linear board's rules, resolved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinearBoardRules {
    pub team_id: String,
    pub team_key: String,
    pub team_name: String,
    /// The rules in effect ([`LinearConnection::effective_rules`]).
    pub rules: Vec<BoardRule>,
    /// Every name the rules use, as ids; `me` is the API key's owner and
    /// `scope_team` the connected team.
    pub resolution: Resolution,
    /// The resolution is stale after this (the current cycle ends): set only
    /// when a rule names a relative cycle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_after: Option<DateTime<Utc>>,
}

impl LinearBoardRules {
    /// Whether a relative cycle has rolled over since this was resolved.
    pub fn is_stale(&self, now: DateTime<Utc>) -> bool {
        self.refresh_after.is_some_and(|at| now >= at)
    }
}

/// The lists a resolve reads, each at most once.
struct Lists<'a> {
    client: &'a LinearClient,
    team: &'a LinearTeam,
    teams: Vec<LinearTeam>,
    labels: Option<Vec<LinearLabel>>,
    members: Option<Vec<LinearUser>>,
    projects: Option<Vec<LinearProject>>,
    milestones: Option<Vec<LinearMilestone>>,
    states: Option<Vec<LinearState>>,
}

impl Lists<'_> {
    fn labels(&mut self) -> LinearResult<&[LinearLabel]> {
        if self.labels.is_none() {
            self.labels = Some(self.client.labels(&self.team.id)?);
        }
        Ok(self.labels.as_deref().unwrap_or_default())
    }

    fn members(&mut self) -> LinearResult<&[LinearUser]> {
        if self.members.is_none() {
            self.members = Some(self.client.team_members(&self.team.id)?);
        }
        Ok(self.members.as_deref().unwrap_or_default())
    }

    fn projects(&mut self) -> LinearResult<&[LinearProject]> {
        if self.projects.is_none() {
            self.projects = Some(self.client.team_projects(&self.team.id)?);
        }
        Ok(self.projects.as_deref().unwrap_or_default())
    }

    fn milestones(&mut self) -> LinearResult<&[LinearMilestone]> {
        if self.milestones.is_none() {
            self.milestones = Some(self.client.team_milestones(&self.team.id)?);
        }
        Ok(self.milestones.as_deref().unwrap_or_default())
    }

    fn states(&mut self) -> LinearResult<&[LinearState]> {
        if self.states.is_none() {
            self.states = Some(self.client.team_states(&self.team.id)?);
        }
        Ok(self.states.as_deref().unwrap_or_default())
    }
}

/// The ids of the candidates `wanted` names: an exact id first, else every
/// candidate one of whose keys equals it case-insensitively.
fn named<'a, T>(
    wanted: &str,
    candidates: &'a [T],
    id: impl Fn(&T) -> &str,
    keys: impl Fn(&T) -> Vec<&str>,
) -> Vec<&'a T> {
    if let Some(hit) = candidates.iter().find(|c| id(c) == wanted) {
        return vec![hit];
    }
    candidates
        .iter()
        .filter(|c| {
            id(c).eq_ignore_ascii_case(wanted)
                || keys(c).iter().any(|k| !k.trim().is_empty() && k.trim().eq_ignore_ascii_case(wanted))
        })
        .collect()
}

/// Record `hits` for `name`: one object is found, several are ambiguous,
/// none leaves the name unknown.
fn record(res: &mut Resolution, field: Field, name: &str, ids: Vec<String>) {
    match ids.len() {
        0 => {}
        1 => res.insert(field, name, ids),
        _ => res.insert_ambiguous(field, name, ids),
    }
}

/// The `In Review` → `in-review` slug a Shelbi status id is.
fn slug(name: &str) -> String {
    crate::linear_store::slug_name(name)
}

/// Resolve `conn`'s board rules against Linear (see the module docs).
pub fn resolve_board_rules(client: &LinearClient, conn: &LinearConnection) -> LinearResult<LinearBoardRules> {
    let team_ref = conn.team_ref().ok_or_else(|| {
        LinearError::Local(shelbi_core::Error::InvalidIssueTracker(
            "issue_tracker.linear.team is required".into(),
        ))
    })?;
    let teams = client.teams()?;
    let team = pick_team(&teams, team_ref)?.clone();
    let rules = conn.effective_rules();
    let mut res = Resolution {
        scope_team: Some(team.id.clone()),
        me: Some(client.viewer()?.id),
        ..Resolution::default()
    };
    let mut lists = Lists {
        client,
        team: &team,
        teams,
        labels: None,
        members: None,
        projects: None,
        milestones: None,
        states: None,
    };
    for (field, name) in rule_names(&rules) {
        let wanted = name.trim();
        match field {
            Field::Label => {
                let labels = lists.labels()?;
                let hits = named(wanted, labels, |l| &l.id, |l| vec![&l.name]);
                match hits.as_slice() {
                    // A group label can't be on an issue; it stands for its
                    // children.
                    [group] if group.is_group => {
                        let children: Vec<String> = labels
                            .iter()
                            .filter(|l| l.parent.as_ref().is_some_and(|p| p.id == group.id))
                            .map(|l| l.id.clone())
                            .collect();
                        let ids = if children.is_empty() { vec![group.id.clone()] } else { children };
                        res.insert(field, wanted, ids);
                    }
                    _ => record(&mut res, field, wanted, hits.iter().map(|l| l.id.clone()).collect()),
                }
            }
            Field::Assignee | Field::Author => {
                let members = lists.members()?;
                let hits = named(wanted, members, |u| &u.id, |u| vec![&u.email, &u.name, &u.display_name]);
                record(&mut res, field, wanted, hits.iter().map(|u| u.id.clone()).collect());
            }
            Field::Project => {
                let projects = lists.projects()?;
                let hits = named(wanted, projects, |p| &p.id, |p| vec![&p.name]);
                record(&mut res, field, wanted, hits.iter().map(|p| p.id.clone()).collect());
            }
            Field::Milestone => {
                // Milestones belong to projects, and two projects may each
                // have a "Beta": the name means all of them.
                let milestones = lists.milestones()?;
                let ids: Vec<String> =
                    named(wanted, milestones, |m| &m.id, |m| vec![&m.name]).iter().map(|m| m.id.clone()).collect();
                if !ids.is_empty() {
                    res.insert(field, wanted, ids);
                }
            }
            Field::Status => {
                // A workflow state by name, or by the Shelbi status id its
                // name slugs to (`in-review`).
                let states = lists.states()?;
                let wanted_slug = slug(wanted);
                let ids: Vec<String> = states
                    .iter()
                    .filter(|s| s.id == wanted || s.name.trim().eq_ignore_ascii_case(wanted) || slug(&s.name) == wanted_slug)
                    .map(|s| s.id.clone())
                    .collect();
                if !ids.is_empty() {
                    res.insert(field, wanted, ids);
                }
            }
            Field::Team => {
                let hits = named(wanted, &lists.teams, |t| &t.id, |t| vec![&t.key, &t.name]);
                record(&mut res, field, wanted, hits.iter().map(|t| t.id.clone()).collect());
            }
            // Linear has no issue types (a lint error); priority and cycle
            // values are words, not names.
            Field::Type | Field::Priority | Field::Cycle => {}
        }
    }

    let mut refresh_after = None;
    if uses_relative_cycle(&rules) {
        let cycles = client.team_cycles(&team.id)?;
        let pick = |f: fn(&super::queries::LinearCycle) -> bool| cycles.iter().find(|c| f(c)).map(|c| c.id.clone());
        res.current_cycle = pick(|c| c.is_active);
        res.next_cycle = pick(|c| c.is_next);
        res.previous_cycle = pick(|c| c.is_previous);
        refresh_after = Some(
            cycles
                .iter()
                .find(|c| c.is_active)
                .and_then(|c| c.ends_at)
                .unwrap_or_else(|| Utc::now() + NO_CYCLE_RECHECK),
        );
    }

    Ok(LinearBoardRules {
        team_id: team.id.clone(),
        team_key: team.key.clone(),
        team_name: team.name.clone(),
        rules,
        resolution: res,
        refresh_after,
    })
}

/// Whether any rule (enabled or not) names `cycle: current | next | previous`.
pub fn uses_relative_cycle(rules: &[BoardRule]) -> bool {
    rules.iter().flat_map(|r| r.matcher.field_conditions()).any(|fc| {
        fc.field == Field::Cycle
            && fc.values().any(|v| matches!(v, Value::Cycle(CycleRef::Current | CycleRef::Next | CycleRef::Previous)))
    })
}

/// The cache entry: what was resolved, for which team and rules.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct RulesCache {
    version: u32,
    team: String,
    rules: Vec<BoardRule>,
    resolved: LinearBoardRules,
    resolved_at: DateTime<Utc>,
}

/// The cached resolution for `conn`, if `linear.json` holds a current one
/// (same team, same rules, not past a cycle rollover). No request.
pub fn cached_board_rules(project: &str, conn: &LinearConnection) -> Option<LinearBoardRules> {
    let path = filter_cache_path(project).ok()?;
    let doc = read_cache_doc(&path);
    let cache: RulesCache = serde_json::from_value(doc.get(RULES_CACHE_KEY)?.clone()).ok()?;
    let team = conn.team_ref()?;
    (cache.version == RULES_CACHE_VERSION
        && cache.team.eq_ignore_ascii_case(team)
        && cache.rules == conn.effective_rules()
        && !cache.resolved.is_stale(Utc::now()))
    .then_some(cache.resolved)
}

/// [`resolve_board_rules`] behind the `linear.json` cache: a hit makes no
/// request. A failed cache write is ignored (the next call resolves again).
pub fn resolve_board_rules_cached(
    client: &LinearClient,
    project: &str,
    conn: &LinearConnection,
) -> LinearResult<LinearBoardRules> {
    if let Some(hit) = cached_board_rules(project, conn) {
        return Ok(hit);
    }
    let resolved = resolve_board_rules(client, conn)?;
    let _ = store_board_rules(project, conn, &resolved);
    Ok(resolved)
}

/// Record `resolved` as `conn`'s resolution, keeping every other key of
/// `linear.json`.
pub fn store_board_rules(
    project: &str,
    conn: &LinearConnection,
    resolved: &LinearBoardRules,
) -> shelbi_core::Result<()> {
    let path = filter_cache_path(project)?;
    let cache = RulesCache {
        version: RULES_CACHE_VERSION,
        team: conn.team.trim().to_string(),
        rules: conn.effective_rules(),
        resolved: resolved.clone(),
        resolved_at: Utc::now(),
    };
    let value = serde_json::to_value(cache)
        .map_err(|e| shelbi_core::Error::Other(format!("encoding linear.json: {e}")))?;
    let mut doc = read_cache_doc(&path);
    doc.insert(RULES_CACHE_KEY.into(), value);
    write_cache_doc(&path, &doc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linear_client::{test_home, FakeLinear};
    use shelbi_core::matching::Lookup;

    fn conn(yaml: &str) -> LinearConnection {
        yaml_serde::from_str(yaml).unwrap()
    }

    #[test]
    fn a_rule_free_team_resolves_with_the_team_and_viewer_only() {
        let _home = test_home::fresh();
        let fake = FakeLinear::new();
        let r = resolve_board_rules(&fake.client(), &conn("team: eng\n")).unwrap();
        assert_eq!((r.team_id.as_str(), r.team_key.as_str()), ("team-eng", "ENG"));
        assert_eq!(r.resolution.me.as_deref(), Some("user-ada"));
        assert_eq!(r.resolution.scope_team.as_deref(), Some("team-eng"));
        assert!(r.rules.is_empty());
        let ops: Vec<String> = fake.calls().into_iter().map(|c| c.operation).collect();
        assert_eq!(ops, ["Teams", "Viewer"]);
    }

    #[test]
    fn every_field_resolves_from_the_lists_it_needs() {
        let _home = test_home::fresh();
        let fake = FakeLinear::new();
        let c = conn(
            "team: ENG\nrules:\n  - name: All\n    match:\n      label: [bug, Feature]\n      \
             assignee: grace@example.com\n      author: Grace Hopper\n      project: shelbi\n      \
             milestone: beta\n      status: in-review\n      team: Engineering\n      cycle: current\n",
        );
        let r = resolve_board_rules(&fake.client(), &c).unwrap();
        let res = &r.resolution;
        assert_eq!(res.ids(Field::Label, "bug"), Some(&["label-bug".to_string()][..]));
        // A group label stands for its children.
        assert_eq!(res.ids(Field::Label, "feature"), Some(&["label-improvement".to_string()][..]));
        assert_eq!(res.ids(Field::Assignee, "grace@example.com"), Some(&["user-grace".to_string()][..]));
        assert_eq!(res.ids(Field::Author, "grace hopper"), Some(&["user-grace".to_string()][..]));
        assert_eq!(res.ids(Field::Project, "Shelbi"), Some(&["proj-shelbi".to_string()][..]));
        assert_eq!(res.ids(Field::Milestone, "Beta"), Some(&["ms-beta".to_string()][..]));
        assert_eq!(res.ids(Field::Status, "in-review"), Some(&["state-review".to_string()][..]));
        assert_eq!(res.ids(Field::Team, "engineering"), Some(&["team-eng".to_string()][..]));
        assert_eq!(res.current_cycle.as_deref(), Some("cycle-8"));
        assert_eq!(res.next_cycle.as_deref(), Some("cycle-9"));
        assert_eq!(res.previous_cycle.as_deref(), Some("cycle-7"));
        assert!(r.refresh_after.is_some());
        for op in ["Labels", "TeamMembers", "TeamProjects", "TeamMilestones", "TeamStates", "TeamCycles"] {
            assert_eq!(fake.calls_for(op).len(), 1, "{op} read once");
        }
    }

    #[test]
    fn unknown_and_ambiguous_names_are_recorded_not_fatal() {
        let _home = test_home::fresh();
        let fake = FakeLinear::new();
        let c = conn("team: ENG\nlabel: nope\nrules: []\nassignee: sam\n");
        let r = resolve_board_rules(&fake.client(), &c).unwrap();
        assert!(r.resolution.lookup(Field::Label, "nope").is_none());
        assert!(matches!(r.resolution.lookup(Field::Assignee, "sam"), Some(Lookup::Ambiguous(ids)) if ids.len() == 2));
        // An unknown team still fails: it scopes every read.
        let err = resolve_board_rules(&fake.client(), &conn("team: OPS\n")).unwrap_err();
        assert!(err.to_string().contains("no Linear team `OPS`"), "{err}");
    }

    #[test]
    fn the_cache_skips_linear_until_the_rules_change() {
        let home = test_home::fresh();
        std::fs::create_dir_all(home.path.join("projects/p")).unwrap();
        let fake = FakeLinear::new();
        let client = fake.client();
        let mut c = conn("team: ENG\nlabel: bug\n");
        let first = resolve_board_rules_cached(&client, "p", &c).unwrap();
        let calls = fake.calls().len();
        assert_eq!(resolve_board_rules_cached(&client, "p", &c).unwrap(), first);
        assert_eq!(fake.calls().len(), calls, "a hit makes no request");
        // The same rules written as `rules:` are the same cache entry.
        c = c.with_legacy_as_rules().unwrap();
        assert_eq!(resolve_board_rules_cached(&client, "p", &c).unwrap(), first);
        assert_eq!(fake.calls().len(), calls);
        c.rules[0].name = "Bugs".into();
        resolve_board_rules_cached(&client, "p", &c).unwrap();
        assert!(fake.calls().len() > calls, "an edit re-resolves");
    }

    #[test]
    fn a_cycle_rollover_expires_the_cache() {
        let mut r = LinearBoardRules {
            team_id: "t".into(),
            team_key: "T".into(),
            team_name: "T".into(),
            rules: Vec::new(),
            resolution: Resolution::default(),
            refresh_after: None,
        };
        assert!(!r.is_stale(Utc::now()));
        r.refresh_after = Some(Utc::now() - chrono::Duration::seconds(1));
        assert!(r.is_stale(Utc::now()));
    }
}
