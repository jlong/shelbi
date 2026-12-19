//! The rules preview (plan §4.5 `shelbi tracker rules test`, and Settings'
//! live preview): over every open issue in scope, how many each rule
//! matches, how many end up on the board, and how many more than one include
//! rule brings in, without saving anything.

use serde::Serialize;

use super::eval::condition_matches;
use super::{broken_references, evaluate, BoardRule, IssueFacts, Resolution};

/// One issue a preview evaluates: its id, title, tracker reference (`#12`)
/// and facts.
#[derive(Debug, Clone, Copy)]
pub struct PreviewIssue<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub reference: &'a str,
    pub facts: &'a IssueFacts,
}

/// An issue in a preview's sample.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct SampleIssue {
    pub id: String,
    pub reference: String,
    pub title: String,
    /// The include rules that bring it on (empty with no include rules).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<String>,
}

/// What one rule does in a preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct RuleCount {
    pub name: String,
    pub exclude: bool,
    pub enabled: bool,
    /// Open issues its condition matches, on its own (what it would match
    /// turned on, for a rule that is off).
    pub matches: usize,
    /// Include rule: of those, the ones on the board (not hidden by an
    /// exclude rule). Exclude rule: the issues it hides that would otherwise
    /// be on the board. Zero for a rule that is off.
    pub effective: usize,
    /// Include rule: board issues no other include rule brings in.
    pub only_this: usize,
    /// The rule names something the tracker doesn't have (an exclude rule is
    /// then ignored, U10).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub broken: Vec<String>,
}

/// A preview of a rule list over the open issues in scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct RulesPreview {
    /// Open issues in scope (what the board would be with no rules).
    pub scope: usize,
    /// Issues on the board under these rules.
    pub on_board: usize,
    /// Board issues more than one include rule brings in.
    pub overlap: usize,
    /// Issues an exclude rule hides.
    pub hidden: usize,
    pub rules: Vec<RuleCount>,
    /// Up to the asked number of board issues, in the order given.
    pub sample: Vec<SampleIssue>,
}

/// Preview `rules` over `issues`, sampling at most `limit` board issues.
pub fn preview_rules(rules: &[BoardRule], issues: &[PreviewIssue<'_>], res: &Resolution, limit: usize) -> RulesPreview {
    let mut counts: Vec<RuleCount> = rules
        .iter()
        .map(|r| RuleCount {
            name: r.name.clone(),
            exclude: r.exclude,
            enabled: r.enabled,
            matches: 0,
            effective: 0,
            only_this: 0,
            broken: broken_references(r, res).iter().map(|b| b.describe()).collect(),
        })
        .collect();
    let has_include = rules.iter().any(BoardRule::is_active_include);
    let mut out = RulesPreview {
        scope: issues.len(),
        on_board: 0,
        overlap: 0,
        hidden: 0,
        rules: Vec::new(),
        sample: Vec::new(),
    };
    for issue in issues {
        let result = evaluate(rules, issue.facts, res);
        for (rule, count) in rules.iter().zip(counts.iter_mut()) {
            if condition_matches(&rule.matcher, issue.facts, res) {
                count.matches += 1;
            }
            if !rule.enabled {
                continue;
            }
            if rule.exclude {
                let would_be_on = !has_include || !result.included_by.is_empty();
                if would_be_on && result.excluded_by.contains(&rule.name) {
                    count.effective += 1;
                }
            } else if result.on_board && result.included_by.contains(&rule.name) {
                count.effective += 1;
                if result.included_by.len() == 1 {
                    count.only_this += 1;
                }
            }
        }
        if !result.excluded_by.is_empty() && (!has_include || !result.included_by.is_empty()) {
            out.hidden += 1;
        }
        if result.on_board {
            out.on_board += 1;
            if result.included_by.len() > 1 {
                out.overlap += 1;
            }
            if out.sample.len() < limit {
                out.sample.push(SampleIssue {
                    id: issue.id.to_string(),
                    reference: issue.reference.to_string(),
                    title: issue.title.to_string(),
                    rules: result.included_by.clone(),
                });
            }
        }
    }
    out.rules = counts;
    out
}

/// What one rule matches on its own: its count and a sample (`shelbi tracker
/// rules test <name>`), and how many of those the list's exclude rules hide.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct RulePreview {
    pub name: String,
    pub exclude: bool,
    pub enabled: bool,
    /// Open issues in scope.
    pub scope: usize,
    /// Issues the rule's condition matches.
    pub matches: usize,
    /// Include rule: of its matches, the ones the list's (other) exclude
    /// rules hide.
    pub hidden_by_excludes: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub broken: Vec<String>,
    pub sample: Vec<SampleIssue>,
}

/// Preview the rule at `index` of `rules` on its own.
pub fn preview_rule(
    rules: &[BoardRule],
    index: usize,
    issues: &[PreviewIssue<'_>],
    res: &Resolution,
    limit: usize,
) -> RulePreview {
    let rule = &rules[index];
    let excludes: Vec<BoardRule> = rules
        .iter()
        .enumerate()
        .filter(|(i, r)| *i != index && r.is_active_exclude())
        .map(|(_, r)| r.clone())
        .collect();
    let mut out = RulePreview {
        name: rule.name.clone(),
        exclude: rule.exclude,
        enabled: rule.enabled,
        scope: issues.len(),
        matches: 0,
        hidden_by_excludes: 0,
        broken: broken_references(rule, res).iter().map(|b| b.describe()).collect(),
        sample: Vec::new(),
    };
    for issue in issues {
        if !condition_matches(&rule.matcher, issue.facts, res) {
            continue;
        }
        out.matches += 1;
        if !rule.exclude && !excludes.is_empty() && !evaluate(&excludes, issue.facts, res).on_board {
            out.hidden_by_excludes += 1;
        }
        if out.sample.len() < limit {
            out.sample.push(SampleIssue {
                id: issue.id.to_string(),
                reference: issue.reference.to_string(),
                title: issue.title.to_string(),
                rules: Vec::new(),
            });
        }
    }
    out
}
