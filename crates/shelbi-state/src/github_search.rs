//! GitHub search pushdown for large repositories
//! (`Plans/tracker-matching-rules.md` §2.2, D12, task `tmr-github-search`).
//!
//! A repository with more than [`SEARCH_THRESHOLD`] open issues reads its board
//! cold through `search(type: ISSUE_ADVANCED)` instead of paging through every
//! open issue: the board rules compile to one search query
//!
//! ```text
//! repo:OWNER/NAME is:issue is:open ((<rule 1>) OR (<rule 2>) ...) -<exclude terms> sort:updated-desc
//! ```
//!
//! and the scan cache holds only what search returned. The compiled query is a
//! **superset** of the rules, never narrower: a condition search can't say
//! exactly (a status, an unset issue type, a project the name check couldn't
//! pin down) widens to "anything", and the client-side evaluator, which runs on
//! every read anyway, narrows the result back to exactly the rules. An exclude
//! rule is pushed down only when it compiles exactly and negates into plain
//! `-qualifier:value` terms; any other exclude rule is applied client-side
//! only. An include rule that widens to "anything" means search can't narrow
//! the read at all, so the board stays on the repo scan.
//!
//! GitHub documents five levels of parentheses in a search query. A rule list
//! that compiles deeper than [`MAX_NESTING`], or longer than [`MAX_QUERY_LEN`],
//! splits into one search per include rule ([`SearchPlan::Split`]); the reader
//! unions the results and drops the duplicates.

use shelbi_core::matching::{
    broken_references, BoardRule, Condition, Field, FieldCondition, Resolution, Value,
};

/// Open issues past which a cold read searches instead of scanning
/// (`totalCount` on the cold read).
pub const SEARCH_THRESHOLD: u64 = 1_000;

/// The most results one GitHub search returns, however it is paged.
pub const SEARCH_CAP: u64 = 1_000;

/// The deepest parenthesis nesting a compiled query may have before it splits
/// into one search per include rule (GitHub documents five).
pub const MAX_NESTING: usize = 5;

/// The longest compiled query before it splits.
pub const MAX_QUERY_LEN: usize = 1_000;

/// One search the reader runs: the query, and the include rule it serves when
/// the rule list was split (`None` for the one combined search).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedSearch {
    pub query: String,
    pub rule: Option<String>,
}

/// How the rules read through search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchPlan {
    /// One search for the whole rule list.
    One(PlannedSearch),
    /// One search per include rule, unioned and de-duplicated: the combined
    /// query nested deeper than [`MAX_NESTING`] or ran past [`MAX_QUERY_LEN`].
    Split(Vec<PlannedSearch>),
}

impl SearchPlan {
    /// The searches to run, in order.
    pub fn searches(&self) -> Vec<&PlannedSearch> {
        match self {
            SearchPlan::One(s) => vec![s],
            SearchPlan::Split(all) => all.iter().collect(),
        }
    }

    /// The query strings, in order: what a scan cache read through this plan
    /// records, so a later read can tell whether the cache serves its rules.
    pub fn queries(&self) -> Vec<String> {
        self.searches().into_iter().map(|s| s.query.clone()).collect()
    }
}

/// Why the rules can't be read through search (the board stays on the repo
/// scan). Worded to follow "can't search: ".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoPushdown {
    /// No enabled include rule: everything in scope is on the board.
    NoIncludeRules,
    /// This include rule matches more than search can narrow (a status, an
    /// unset issue type, a project Shelbi couldn't pin down, or no condition).
    Unsearchable(String),
    /// Every include rule matches nothing.
    MatchesNothing,
    /// Even one rule on its own nests too deep or runs too long.
    TooComplex(String),
}

impl NoPushdown {
    /// The reason in words, for `shelbi doctor`.
    pub fn describe(&self) -> String {
        match self {
            NoPushdown::NoIncludeRules => "there are no include rules, so every open issue is on the board".into(),
            NoPushdown::Unsearchable(rule) => format!(
                "rule `{rule}` has a condition GitHub search can't express (a status, an unset issue type, \
                 or a project Shelbi can't resolve)"
            ),
            NoPushdown::MatchesNothing => "every include rule matches nothing".into(),
            NoPushdown::TooComplex(rule) => format!(
                "rule `{rule}` nests deeper than {MAX_NESTING} levels or runs past {MAX_QUERY_LEN} characters \
                 even on its own"
            ),
        }
    }
}

/// Compile `rules` for `repo` (`owner/name`) into the searches that read the
/// board's issues, or say why they can't be. `res` is the resolution the board
/// evaluates with: a project condition searches by the `owner/number` ids it
/// resolves to, and an exclude rule it finds broken (ignored, U10) is not
/// pushed down.
pub fn plan(repo: &str, rules: &[BoardRule], res: &Resolution) -> Result<SearchPlan, NoPushdown> {
    let mut includes: Vec<(&BoardRule, Q)> = Vec::new();
    let mut any_include = false;
    for rule in rules.iter().filter(|r| r.is_active_include()) {
        any_include = true;
        let (q, _) = condition(&rule.matcher, res);
        match q {
            Q::True => return Err(NoPushdown::Unsearchable(rule.name.clone())),
            Q::False => {}
            q => includes.push((rule, q)),
        }
    }
    if !any_include {
        return Err(NoPushdown::NoIncludeRules);
    }
    if includes.is_empty() {
        return Err(NoPushdown::MatchesNothing);
    }
    // Exclude rules that negate into plain terms; the rest stay client-side.
    let mut negated: Vec<Q> = Vec::new();
    for rule in rules.iter().filter(|r| r.is_active_exclude()) {
        if !broken_references(rule, res).is_empty() {
            continue;
        }
        let (q, exact) = condition(&rule.matcher, res);
        if exact {
            if let Some(terms) = negate(&q) {
                negated.extend(terms);
            }
        }
    }
    let base = |middle: Q| {
        let mut items = vec![
            Q::Atom(format!("repo:{repo}")),
            Q::Atom("is:issue".into()),
            Q::Atom("is:open".into()),
            middle,
        ];
        items.extend(negated.iter().cloned());
        items.push(Q::Atom("sort:updated-desc".into()));
        Q::and(items)
    };
    let combined = base(Q::or(includes.iter().map(|(_, q)| q.clone()).collect()));
    let (query, depth) = combined.render();
    if depth <= MAX_NESTING && query.len() <= MAX_QUERY_LEN {
        return Ok(SearchPlan::One(PlannedSearch { query, rule: None }));
    }
    let mut split = Vec::new();
    for (rule, q) in includes {
        let (query, depth) = base(q).render();
        if depth > MAX_NESTING || query.len() > MAX_QUERY_LEN {
            return Err(NoPushdown::TooComplex(rule.name.clone()));
        }
        split.push(PlannedSearch { query, rule: Some(rule.name.clone()) });
    }
    Ok(SearchPlan::Split(split))
}

/// A search expression: `True` is "no restriction" (it drops out of an AND),
/// `False` matches nothing (it drops out of an OR).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Q {
    True,
    False,
    /// One qualifier term, as written (`label:bug`, `-assignee:@me`).
    Atom(String),
    And(Vec<Q>),
    Or(Vec<Q>),
}

impl Q {
    /// An AND, flattened and simplified.
    fn and(items: Vec<Q>) -> Q {
        let mut out = Vec::new();
        for q in items {
            match q {
                Q::True => {}
                Q::False => return Q::False,
                Q::And(inner) => out.extend(inner),
                q => out.push(q),
            }
        }
        match out.len() {
            0 => Q::True,
            1 => out.pop().unwrap_or(Q::True),
            _ => Q::And(out),
        }
    }

    /// An OR, flattened and simplified.
    fn or(items: Vec<Q>) -> Q {
        let mut out = Vec::new();
        for q in items {
            match q {
                Q::False => {}
                Q::True => return Q::True,
                Q::Or(inner) => out.extend(inner),
                q => {
                    if !out.contains(&q) {
                        out.push(q)
                    }
                }
            }
        }
        match out.len() {
            0 => Q::False,
            1 => out.pop().unwrap_or(Q::False),
            _ => Q::Or(out),
        }
    }

    /// The query text and its deepest parenthesis nesting. An OR inside an AND
    /// and an AND inside an OR are parenthesized.
    fn render(&self) -> (String, usize) {
        match self {
            Q::True | Q::False => (String::new(), 0),
            Q::Atom(a) => (a.clone(), 0),
            Q::And(items) => join(items, " ", |q| matches!(q, Q::Or(_))),
            Q::Or(items) => join(items, " OR ", |q| matches!(q, Q::And(_))),
        }
    }
}

fn join(items: &[Q], sep: &str, wrap: impl Fn(&Q) -> bool) -> (String, usize) {
    let mut parts = Vec::new();
    let mut depth = 0;
    for q in items {
        let (text, d) = q.render();
        if wrap(q) {
            parts.push(format!("({text})"));
            depth = depth.max(d + 1);
        } else {
            parts.push(text);
            depth = depth.max(d);
        }
    }
    (parts.join(sep), depth)
}

/// Compile a condition. The flag says whether the result is exact (no
/// condition widened), which an exclude rule needs to be pushed down.
fn condition(c: &Condition, res: &Resolution) -> (Q, bool) {
    match c {
        Condition::All(items) => {
            let parts: Vec<(Q, bool)> = items.iter().map(|i| condition(i, res)).collect();
            let exact = parts.iter().all(|(_, e)| *e);
            (Q::and(parts.into_iter().map(|(q, _)| q).collect()), exact)
        }
        Condition::Any(items) => {
            let parts: Vec<(Q, bool)> = items.iter().map(|i| condition(i, res)).collect();
            let exact = parts.iter().all(|(_, e)| *e);
            (Q::or(parts.into_iter().map(|(q, _)| q).collect()), exact)
        }
        Condition::Fields(fields) => {
            let parts: Vec<(Q, bool)> = fields.iter().map(|fc| field(fc, res)).collect();
            let exact = parts.iter().all(|(_, e)| *e);
            (Q::and(parts.into_iter().map(|(q, _)| q).collect()), exact)
        }
    }
}

/// Compile one field condition: its keys are ANDed.
fn field(fc: &FieldCondition, res: &Resolution) -> (Q, bool) {
    let mut exact = true;
    let mut keys = Vec::new();
    if let Some(values) = &fc.any {
        let terms: Vec<Q> = values
            .iter()
            .map(|v| term(fc.field, v, false, res).unwrap_or_else(|| {
                exact = false;
                Q::True
            }))
            .collect();
        keys.push(Q::or(terms));
    }
    if let Some(values) = &fc.all {
        let terms: Vec<Q> = values
            .iter()
            .map(|v| term(fc.field, v, false, res).unwrap_or_else(|| {
                exact = false;
                Q::True
            }))
            .collect();
        keys.push(Q::and(terms));
    }
    if let Some(values) = &fc.none {
        let terms: Vec<Q> = values
            .iter()
            .map(|v| term(fc.field, v, true, res).unwrap_or_else(|| {
                exact = false;
                Q::True
            }))
            .collect();
        keys.push(Q::and(terms));
    }
    if fc.at_least.is_some() || fc.at_most.is_some() {
        // Priority: not a GitHub field (a lint error); never narrows.
        exact = false;
    }
    (Q::and(keys), exact)
}

/// The search term for "`field` is/has `value`" (or, `negated`, "is not / has
/// not"), or `None` when search can't say it exactly.
fn term(field: Field, value: &Value, negated: bool, res: &Resolution) -> Option<Q> {
    let qualifier = match field {
        Field::Label => "label",
        Field::Assignee => "assignee",
        Field::Author => "author",
        Field::Milestone => "milestone",
        Field::Type => "type",
        Field::Project => "project",
        // A status lives in labels Shelbi reads with defaults (an open issue
        // with no status label is in the backlog); not GitHub fields: team,
        // priority, cycle.
        Field::Status | Field::Team | Field::Priority | Field::Cycle => return None,
    };
    let sign = if negated { "-" } else { "" };
    match value {
        // `@me` is the token's account; the evaluator's `me` is the login the
        // board read last saw. Without one, `me` matches nothing client-side,
        // so the term isn't exact.
        Value::Me if field.takes_me() && res.me.is_some() => Some(Q::Atom(format!("{sign}{qualifier}:@me"))),
        Value::Name(name) if field == Field::Project => {
            let ids = res.ids(field, name)?;
            let terms: Vec<Q> = ids
                .iter()
                .map(|id| search_value(id).map(|v| Q::Atom(format!("{sign}project:{v}"))))
                .collect::<Option<_>>()?;
            if terms.is_empty() {
                return None;
            }
            Some(if negated { Q::and(terms) } else { Q::or(terms) })
        }
        Value::Name(name) => Some(Q::Atom(format!("{sign}{qualifier}:{}", search_value(name)?))),
        // "Is unset": `no:` exists for these; never negated (`-no:` isn't
        // documented).
        Value::NoneSet | Value::Unassigned if !negated => no_qualifier(field),
        // "Has none of: anything" is "unset".
        Value::AnySet | Value::Anyone if negated => no_qualifier(field),
        _ => None,
    }
}

/// `no:<field>` where GitHub search documents it.
fn no_qualifier(field: Field) -> Option<Q> {
    match field {
        Field::Label => Some(Q::Atom("no:label".into())),
        Field::Assignee => Some(Q::Atom("no:assignee".into())),
        Field::Milestone => Some(Q::Atom("no:milestone".into())),
        Field::Project => Some(Q::Atom("no:project".into())),
        _ => None,
    }
}

/// A name as a qualifier value: bare when it is plain, quoted when it has a
/// space or punctuation search reads as syntax, `None` when it can't be
/// written at all (a double quote in it).
fn search_value(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() || name.contains('"') {
        return None;
    }
    let plain = name.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '@'));
    Some(if plain { name.to_string() } else { format!("\"{name}\"") })
}

/// An exclude rule's condition as negated terms to AND onto the query, when
/// it negates into plain ones: one term, or an OR of terms (`NOT (a OR b)` is
/// `-a -b`). An AND of several (`-(a b)`) can't be written, and `no:` terms
/// don't negate; both are left to the client.
fn negate(q: &Q) -> Option<Vec<Q>> {
    let one = |q: &Q| match q {
        Q::Atom(a) if !a.starts_with("no:") => {
            Some(Q::Atom(a.strip_prefix('-').map(str::to_string).unwrap_or_else(|| format!("-{a}"))))
        }
        _ => None,
    };
    match q {
        Q::Atom(_) => one(q).map(|t| vec![t]),
        Q::Or(items) => items.iter().map(one).collect(),
        _ => None,
    }
}

/// `n` with thousands separators (`1,340`), for the cap banner.
pub fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
#[path = "github_search_tests.rs"]
mod tests;
