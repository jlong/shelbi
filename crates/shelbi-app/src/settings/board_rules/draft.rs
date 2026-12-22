//! The rule builder (plan §4.2): one rule's draft, as rows a person edits,
//! and the sheet's state around it (the values its pickers list, the live
//! preview, Save).
//!
//! ```text
//!  Name  [ My work              ]   [ Include ▾ ]   On ( ●)
//!  Match [ all ▾ ] of these
//!   [ Assignee ▾ ] [ is ▾          ] [ Me × ]              (−)
//!   [ Label    ▾ ] [ has none of ▾ ] [ wontfix × ] [Add…]  (−)
//!   ┌ [ any ▾ ] of ──────────────────────────────────────┐ (−)
//!   │ [ Priority ▾ ] [ is at least ▾ ] [ High × ]     (−) │
//!   │ [Add condition]                                     │
//!   └─────────────────────────────────────────────────────┘
//!   [Add condition] [Add group]
//! ```
//!
//! A rule's condition tree maps onto the draft when it nests at most one
//! group under the rule's own all/any (plan D5); a deeper rule opens
//! read-only, with Edit as YAML. Each draft row is one key of one field
//! condition (`label: { any: [bug] }` is a row, `label: { none: [wontfix] }`
//! another), and [`RuleDraft::to_rule`] writes the rows back as the shortest
//! condition that means the same: rows of an `all` become one map where their
//! keys don't collide.

use shelbi_core::matching::{
    derive_creation, BoardRule, Condition, CycleRef, Field, FieldCondition, Priority, Value,
};
use shelbi_core::IssueTrackerBackend;

use super::{copy, Counts, PreviewAnswer, ProjectsAccess, RuleChoices, RulesRequest};

/// How a list of conditions combines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Join {
    #[default]
    All,
    Any,
}

impl Join {
    pub fn word(self) -> &'static str {
        match self {
            Join::All => "all",
            Join::Any => "any",
        }
    }
}

/// A row's operator: which key of the field condition it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    /// `any:` (is / has any of).
    AnyOf,
    /// `all:` (has all of; set-valued fields).
    AllOf,
    /// `none:` (is not / has none of).
    NoneOf,
    /// `at_least:` (priority).
    AtLeast,
    /// `at_most:` (priority).
    AtMost,
}

/// One row: a field, an operator and its values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftCondition {
    pub field: Field,
    pub op: Op,
    /// The values, in order (one [`Value::Priority`] for a bound).
    pub values: Vec<Value>,
}

impl DraftCondition {
    pub fn new(field: Field) -> Self {
        DraftCondition { field, op: Op::AnyOf, values: Vec::new() }
    }

    fn field_condition(&self) -> FieldCondition {
        let bound = || match self.values.first() {
            Some(Value::Priority(p)) => Some(*p),
            _ => None,
        };
        match self.op {
            Op::AnyOf => FieldCondition::any_of(self.field, self.values.clone()),
            Op::AllOf => FieldCondition::all_of(self.field, self.values.clone()),
            Op::NoneOf => FieldCondition::none_of(self.field, self.values.clone()),
            // A bound without its value never gets here (`check_row`).
            Op::AtLeast => bound().map_or_else(|| FieldCondition::none_of(self.field, []), FieldCondition::priority_at_least),
            Op::AtMost => bound().map_or_else(|| FieldCondition::none_of(self.field, []), FieldCondition::priority_at_most),
        }
    }
}

/// A nested group: its own all/any over rows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DraftGroup {
    pub join: Join,
    pub conditions: Vec<DraftCondition>,
}

/// One item of the rule's top list: a row, or a group of rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DraftItem {
    Condition(DraftCondition),
    Group(DraftGroup),
}

/// Where a row is: the top item, and the row within it when it is a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RowPath {
    pub item: usize,
    pub row: Option<usize>,
}

impl RowPath {
    pub fn top(item: usize) -> Self {
        RowPath { item, row: None }
    }

    pub fn in_group(item: usize, row: usize) -> Self {
        RowPath { item, row: Some(row) }
    }
}

/// The rule nests groups deeper than the builder edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TooDeep;

/// One rule as the builder edits it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RuleDraft {
    pub name: String,
    pub exclude: bool,
    pub enabled: bool,
    pub join: Join,
    pub items: Vec<DraftItem>,
    pub workflow: Option<String>,
    pub require_review: Option<bool>,
    pub assigned_only: Option<bool>,
}

impl RuleDraft {
    /// `rule` as rows, or [`TooDeep`].
    pub fn from_rule(rule: &BoardRule) -> Result<RuleDraft, TooDeep> {
        let (join, items) = match &rule.matcher {
            Condition::Fields(fcs) => (Join::All, rows_of(fcs).into_iter().map(DraftItem::Condition).collect()),
            Condition::All(items) => (Join::All, items_of(Join::All, items)?),
            Condition::Any(items) => (Join::Any, items_of(Join::Any, items)?),
        };
        Ok(RuleDraft {
            name: rule.name.clone(),
            exclude: rule.exclude,
            enabled: rule.enabled,
            join,
            items,
            workflow: rule.workflow.clone(),
            require_review: rule.agent_rules.require_review,
            assigned_only: rule.agent_rules.assigned_only,
        })
    }

    /// The rule the rows mean, or what's missing ("Pick a value for Label").
    pub fn to_rule(&self) -> Result<BoardRule, String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err("The rule needs a name.".into());
        }
        let mut rows: Vec<&DraftCondition> = Vec::new();
        let mut groups: Vec<Condition> = Vec::new();
        for item in &self.items {
            match item {
                DraftItem::Condition(c) => {
                    check_row(c)?;
                    rows.push(c);
                }
                DraftItem::Group(g) => {
                    if g.conditions.is_empty() {
                        return Err("A group needs at least one condition (or remove it).".into());
                    }
                    for c in &g.conditions {
                        check_row(c)?;
                    }
                    groups.push(group_condition(g.join, &g.conditions.iter().collect::<Vec<_>>()));
                }
            }
        }
        let matcher = match self.join {
            Join::All => {
                let mut parts = maps(&rows);
                parts.extend(groups);
                match parts.len() {
                    0 => Condition::default(),
                    1 => parts.pop().unwrap_or_default(),
                    _ => Condition::All(parts),
                }
            }
            Join::Any => {
                let mut parts: Vec<Condition> = rows.iter().map(|c| Condition::field(c.field_condition())).collect();
                parts.extend(groups);
                match parts.len() {
                    0 => Condition::default(),
                    1 => parts.pop().unwrap_or_default(),
                    _ => Condition::Any(parts),
                }
            }
        };
        Ok(BoardRule {
            name: name.to_string(),
            enabled: self.enabled,
            exclude: self.exclude,
            matcher,
            workflow: self.workflow.clone().filter(|w| !w.trim().is_empty()),
            agent_rules: shelbi_core::matching::AgentRulesOverride {
                require_review: self.require_review,
                assigned_only: self.assigned_only,
            },
        })
    }

    /// The row at `path`.
    pub fn row(&self, path: RowPath) -> Option<&DraftCondition> {
        match (self.items.get(path.item)?, path.row) {
            (DraftItem::Condition(c), None) => Some(c),
            (DraftItem::Group(g), Some(r)) => g.conditions.get(r),
            _ => None,
        }
    }

    fn row_mut(&mut self, path: RowPath) -> Option<&mut DraftCondition> {
        match (self.items.get_mut(path.item)?, path.row) {
            (DraftItem::Condition(c), None) => Some(c),
            (DraftItem::Group(g), Some(r)) => g.conditions.get_mut(r),
            _ => None,
        }
    }

    /// Every row's path, in order (a group's rows after its place).
    pub fn paths(&self) -> Vec<RowPath> {
        let mut out = Vec::new();
        for (i, item) in self.items.iter().enumerate() {
            match item {
                DraftItem::Condition(_) => out.push(RowPath::top(i)),
                DraftItem::Group(g) => out.extend((0..g.conditions.len()).map(|r| RowPath::in_group(i, r))),
            }
        }
        out
    }
}

fn check_row(c: &DraftCondition) -> Result<(), String> {
    if c.values.is_empty() {
        return Err(format!("Pick a value for {}.", field_title(c.field)));
    }
    Ok(())
}

/// Rows ANDed, as few maps as keep their meaning: a row joins the first map
/// that doesn't already set its field's key.
fn maps(rows: &[&DraftCondition]) -> Vec<Condition> {
    let mut maps: Vec<Vec<FieldCondition>> = Vec::new();
    'rows: for row in rows {
        let fc = row.field_condition();
        for map in maps.iter_mut() {
            match map.iter_mut().find(|f| f.field == fc.field) {
                None => {
                    map.push(fc);
                    continue 'rows;
                }
                Some(existing) => {
                    if merge_key(existing, &fc) {
                        continue 'rows;
                    }
                }
            }
        }
        maps.push(vec![fc]);
    }
    maps.into_iter().map(Condition::Fields).collect()
}

/// Put `fc`'s one key into `into` when `into` doesn't set it.
fn merge_key(into: &mut FieldCondition, fc: &FieldCondition) -> bool {
    macro_rules! take {
        ($k:ident) => {
            if fc.$k.is_some() {
                if into.$k.is_some() {
                    return false;
                }
                into.$k = fc.$k.clone();
                return true;
            }
        };
    }
    take!(any);
    take!(all);
    take!(none);
    take!(at_least);
    take!(at_most);
    true
}

fn group_condition(join: Join, rows: &[&DraftCondition]) -> Condition {
    match join {
        Join::All => {
            let mut parts = maps(rows);
            if parts.len() == 1 {
                parts.pop().unwrap_or_default()
            } else {
                Condition::All(parts)
            }
        }
        Join::Any => {
            let mut parts: Vec<Condition> = rows.iter().map(|c| Condition::field(c.field_condition())).collect();
            if parts.len() == 1 {
                parts.pop().unwrap_or_default()
            } else {
                Condition::Any(parts)
            }
        }
    }
}

/// A map's field conditions as rows, one per key.
fn rows_of(fcs: &[FieldCondition]) -> Vec<DraftCondition> {
    let mut out = Vec::new();
    for fc in fcs {
        let row = |op, values: Vec<Value>| DraftCondition { field: fc.field, op, values };
        if let Some(v) = &fc.any {
            out.push(row(Op::AnyOf, v.clone()));
        }
        if let Some(v) = &fc.all {
            out.push(row(Op::AllOf, v.clone()));
        }
        if let Some(v) = &fc.none {
            out.push(row(Op::NoneOf, v.clone()));
        }
        if let Some(p) = fc.at_least {
            out.push(row(Op::AtLeast, vec![Value::Priority(p)]));
        }
        if let Some(p) = fc.at_most {
            out.push(row(Op::AtMost, vec![Value::Priority(p)]));
        }
    }
    out
}

/// A top group's items as the draft's.
fn items_of(join: Join, items: &[Condition]) -> Result<Vec<DraftItem>, TooDeep> {
    let mut out = Vec::new();
    for item in items {
        match item {
            Condition::Fields(fcs) => {
                let rows = rows_of(fcs);
                match (join, rows.len()) {
                    (_, 1) | (Join::All, _) => out.extend(rows.into_iter().map(DraftItem::Condition)),
                    (Join::Any, _) => out.push(DraftItem::Group(DraftGroup { join: Join::All, conditions: rows })),
                }
            }
            Condition::All(sub) | Condition::Any(sub) => {
                let sub_join = if matches!(item, Condition::All(_)) { Join::All } else { Join::Any };
                let mut rows = Vec::new();
                for s in sub {
                    let Condition::Fields(fcs) = s else { return Err(TooDeep) };
                    let r = rows_of(fcs);
                    if sub_join == Join::Any && r.len() != 1 {
                        return Err(TooDeep);
                    }
                    rows.extend(r);
                }
                out.push(DraftItem::Group(DraftGroup { join: sub_join, conditions: rows }));
            }
        }
    }
    Ok(out)
}

/// A field's name in the builder.
pub fn field_title(field: Field) -> &'static str {
    match field {
        Field::Label => "Label",
        Field::Assignee => "Assignee",
        Field::Author => "Author",
        Field::Project => "Project",
        Field::Team => "Team",
        Field::Milestone => "Milestone",
        Field::Status => "Status",
        Field::Type => "Type",
        Field::Priority => "Priority",
        Field::Cycle => "Cycle",
    }
}

/// The operators a field offers on `backend`, in picker order.
pub fn ops_for(field: Field, backend: IssueTrackerBackend) -> Vec<Op> {
    if field == Field::Priority {
        vec![Op::AnyOf, Op::NoneOf, Op::AtLeast, Op::AtMost]
    } else if field.multi_valued(backend) {
        vec![Op::AnyOf, Op::AllOf, Op::NoneOf]
    } else {
        vec![Op::AnyOf, Op::NoneOf]
    }
}

/// An operator's words for a field.
pub fn op_title(op: Op, field: Field, backend: IssueTrackerBackend) -> &'static str {
    let multi = field.multi_valued(backend);
    match op {
        Op::AnyOf if multi => "has any of",
        Op::AnyOf => "is",
        Op::AllOf => "has all of",
        Op::NoneOf if multi => "has none of",
        Op::NoneOf => "is not",
        Op::AtLeast => "is at least",
        Op::AtMost => "is at most",
    }
}

/// One value a row's picker offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueOption {
    pub value: Value,
    pub label: String,
    pub color: Option<String>,
}

impl ValueOption {
    fn word(value: Value, label: &str) -> Self {
        ValueOption { value, label: label.to_string(), color: None }
    }
}

/// The sheet: a draft over the list it belongs to, with its pickers' values,
/// its preview and its save.
#[derive(Debug, Clone)]
pub struct RuleBuilder {
    backend: IssueTrackerBackend,
    /// The list the rule is in (or is added to), as when the sheet opened.
    base: Vec<BoardRule>,
    /// The rule's place in `base`; `None` for a new rule (added last).
    index: Option<usize>,
    /// The rule as it was.
    original: BoardRule,
    draft: RuleDraft,
    /// The rule nests deeper than the builder shows (read-only).
    too_deep: bool,
    choices: Read<RuleChoices>,
    choices_due: bool,
    preview: Counts,
    /// Bumped by every change: a preview answering an older draft is dropped.
    generation: u64,
    previewed: Option<u64>,
    saving: bool,
    error: Option<String>,
}

/// A read and where it stands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Read<T> {
    #[default]
    Idle,
    Loading,
    Loaded(T),
    Failed(String),
}

impl<T> Read<T> {
    pub fn loaded(&self) -> Option<&T> {
        match self {
            Read::Loaded(t) => Some(t),
            _ => None,
        }
    }
}

/// The builder's preview, in words.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PreviewLines {
    /// "This rule matches 24 issues · with your other rules: 38 on the
    /// board", or an exclude rule's "Hides 2 issues that other rules match".
    pub headline: String,
    /// The sample: reference, title, and the rules that bring it in.
    pub sample: Vec<(String, String, String)>,
    /// "…and 20 more".
    pub more: Option<String>,
    /// "2 hidden by exclude rules".
    pub hidden: Option<String>,
    /// The rule's broken references.
    pub broken: Vec<String>,
}

impl RuleBuilder {
    pub fn new(backend: IssueTrackerBackend, base: Vec<BoardRule>, index: Option<usize>, rule: BoardRule) -> Self {
        let (draft, too_deep) = match RuleDraft::from_rule(&rule) {
            Ok(d) => (d, false),
            Err(TooDeep) => (
                RuleDraft {
                    name: rule.name.clone(),
                    exclude: rule.exclude,
                    enabled: rule.enabled,
                    ..RuleDraft::default()
                },
                true,
            ),
        };
        RuleBuilder {
            backend,
            base,
            index,
            original: rule,
            draft,
            too_deep,
            choices: Read::Idle,
            choices_due: true,
            preview: Counts::Idle,
            generation: 1,
            previewed: None,
            saving: false,
            error: None,
        }
    }

    pub fn backend(&self) -> IssueTrackerBackend {
        self.backend
    }

    pub fn draft(&self) -> &RuleDraft {
        &self.draft
    }

    pub fn is_new(&self) -> bool {
        self.index.is_none()
    }

    pub fn too_deep(&self) -> bool {
        self.too_deep
    }

    pub fn saving(&self) -> bool {
        self.saving
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn choices(&self) -> &Read<RuleChoices> {
        &self.choices
    }

    pub fn preview(&self) -> &Counts {
        &self.preview
    }

    /// The draft changed since it opened.
    pub fn dirty(&self) -> bool {
        self.is_new() || self.rule().map_or(true, |r| r != self.original)
    }

    /// The sheet's title.
    pub fn title(&self) -> &'static str {
        match (self.is_new(), self.draft.exclude) {
            (true, false) => copy::NEW_RULE,
            (true, true) => copy::NEW_EXCLUDE_RULE,
            (false, false) => copy::EDIT_RULE,
            (false, true) => copy::EDIT_EXCLUDE_RULE,
        }
    }

    pub fn help(&self) -> &'static str {
        if self.draft.exclude {
            copy::BUILDER_HELP_EXCLUDE
        } else {
            copy::BUILDER_HELP
        }
    }

    /// The rule the draft means (the original when it is too deep to edit).
    pub fn rule(&self) -> Result<BoardRule, String> {
        if self.too_deep {
            let mut rule = self.original.clone();
            rule.name = self.draft.name.trim().to_string();
            rule.exclude = self.draft.exclude;
            rule.enabled = self.draft.enabled;
            return Ok(rule);
        }
        self.draft.to_rule()
    }

    /// The list with the draft in its place (or added last).
    pub fn rules_with_draft(&self) -> Result<(Vec<BoardRule>, usize), String> {
        let rule = self.rule()?;
        let mut rules = self.base.clone();
        let taken = rules
            .iter()
            .enumerate()
            .any(|(i, r)| Some(i) != self.index && r.name.trim().eq_ignore_ascii_case(rule.name.trim()));
        if taken {
            return Err(format!("There is already a rule named {}.", rule.name.trim()));
        }
        let at = match self.index {
            Some(i) if i < rules.len() => {
                rules[i] = rule;
                i
            }
            _ => {
                rules.push(rule);
                rules.len() - 1
            }
        };
        Ok((rules, at))
    }

    fn changed(&mut self) {
        self.generation += 1;
        self.error = None;
    }

    // ---- edits ------------------------------------------------------------

    pub fn set_name(&mut self, name: &str) {
        if self.draft.name != name {
            self.draft.name = name.to_string();
            self.changed();
        }
    }

    pub fn set_exclude(&mut self, exclude: bool) {
        if self.draft.exclude != exclude {
            self.draft.exclude = exclude;
            self.changed();
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        if self.draft.enabled != enabled {
            self.draft.enabled = enabled;
            self.changed();
        }
    }

    pub fn set_join(&mut self, join: Join) {
        if self.draft.join != join {
            self.draft.join = join;
            self.changed();
        }
    }

    pub fn set_group_join(&mut self, item: usize, join: Join) {
        if let Some(DraftItem::Group(g)) = self.draft.items.get_mut(item) {
            if g.join != join {
                g.join = join;
                self.changed();
            }
        }
    }

    /// Add a row: at the top (`group` `None`), or in the group at that item.
    pub fn add_condition(&mut self, group: Option<usize>) -> Option<RowPath> {
        if self.too_deep {
            return None;
        }
        let field = self.fields_offered().first().copied().unwrap_or(Field::Label);
        let row = DraftCondition::new(field);
        let path = match group {
            None => {
                self.draft.items.push(DraftItem::Condition(row));
                RowPath::top(self.draft.items.len() - 1)
            }
            Some(i) => match self.draft.items.get_mut(i) {
                Some(DraftItem::Group(g)) => {
                    g.conditions.push(row);
                    RowPath::in_group(i, g.conditions.len() - 1)
                }
                _ => return None,
            },
        };
        self.changed();
        Some(path)
    }

    /// Add a group (its join the other of the rule's) with one row.
    pub fn add_group(&mut self) -> Option<usize> {
        if self.too_deep {
            return None;
        }
        let field = self.fields_offered().first().copied().unwrap_or(Field::Label);
        let join = match self.draft.join {
            Join::All => Join::Any,
            Join::Any => Join::All,
        };
        self.draft.items.push(DraftItem::Group(DraftGroup { join, conditions: vec![DraftCondition::new(field)] }));
        self.changed();
        Some(self.draft.items.len() - 1)
    }

    /// Remove the row at `path` (a group emptied by it goes too).
    pub fn remove_row(&mut self, path: RowPath) {
        match path.row {
            None => {
                if path.item < self.draft.items.len() {
                    self.draft.items.remove(path.item);
                }
            }
            Some(r) => {
                if let Some(DraftItem::Group(g)) = self.draft.items.get_mut(path.item) {
                    if r < g.conditions.len() {
                        g.conditions.remove(r);
                    }
                    if g.conditions.is_empty() {
                        self.draft.items.remove(path.item);
                    }
                }
            }
        }
        self.changed();
    }

    /// Remove the group at `item`.
    pub fn remove_group(&mut self, item: usize) {
        if matches!(self.draft.items.get(item), Some(DraftItem::Group(_))) {
            self.draft.items.remove(item);
            self.changed();
        }
    }

    /// Change a row's field: its operator stays when the field has it, its
    /// values go.
    pub fn set_field(&mut self, path: RowPath, field: Field) {
        let backend = self.backend;
        let Some(row) = self.draft.row_mut(path) else { return };
        if row.field == field {
            return;
        }
        row.field = field;
        if !ops_for(field, backend).contains(&row.op) {
            row.op = Op::AnyOf;
        }
        row.values.clear();
        self.changed();
    }

    pub fn set_op(&mut self, path: RowPath, op: Op) {
        let Some(row) = self.draft.row_mut(path) else { return };
        if row.op == op {
            return;
        }
        let was_bound = matches!(row.op, Op::AtLeast | Op::AtMost);
        let is_bound = matches!(op, Op::AtLeast | Op::AtMost);
        row.op = op;
        if was_bound != is_bound {
            row.values.clear();
        }
        self.changed();
    }

    /// Add `value` to a row (a bound replaces its one value).
    pub fn add_value(&mut self, path: RowPath, value: Value) {
        let Some(row) = self.draft.row_mut(path) else { return };
        if matches!(row.op, Op::AtLeast | Op::AtMost) {
            row.values = vec![value];
        } else if !row.values.contains(&value) {
            row.values.push(value);
        } else {
            return;
        }
        self.changed();
    }

    pub fn remove_value(&mut self, path: RowPath, index: usize) {
        let Some(row) = self.draft.row_mut(path) else { return };
        if index < row.values.len() {
            row.values.remove(index);
            self.changed();
        }
    }

    pub fn set_workflow(&mut self, workflow: Option<String>) {
        if self.draft.workflow != workflow {
            self.draft.workflow = workflow;
            self.changed();
        }
    }

    pub fn set_require_review(&mut self, v: Option<bool>) {
        if self.draft.require_review != v {
            self.draft.require_review = v;
            self.changed();
        }
    }

    pub fn set_assigned_only(&mut self, v: Option<bool>) {
        if self.draft.assigned_only != v {
            self.draft.assigned_only = v;
            self.changed();
        }
    }

    // ---- pickers ----------------------------------------------------------

    /// The fields the field picker offers: the tracker's (plan §1.3), less
    /// Team (one Linear team per project) and, on GitHub, Project until the
    /// login can read Projects (U6).
    pub fn fields_offered(&self) -> Vec<Field> {
        let projects_hidden = self.backend == IssueTrackerBackend::Github && !self.projects_granted();
        Field::supported_fields(self.backend)
            .into_iter()
            .filter(|f| *f != Field::Team)
            .filter(|f| !(projects_hidden && *f == Field::Project))
            .collect()
    }

    /// GitHub Projects can be read.
    pub fn projects_granted(&self) -> bool {
        self.choices.loaded().is_some_and(|c| c.projects_access == ProjectsAccess::Granted)
    }

    /// Show Grant access: a GitHub board whose login lacks `read:project`.
    pub fn offers_grant(&self) -> bool {
        self.backend == IssueTrackerBackend::Github
            && self.choices.loaded().is_some_and(|c| c.projects_access == ProjectsAccess::Missing)
    }

    /// The values a row of `field` offers, words first.
    pub fn value_options(&self, field: Field) -> Vec<ValueOption> {
        let empty = RuleChoices::default();
        let c = self.choices.loaded().unwrap_or(&empty);
        let named = |items: &[super::ChoiceItem]| -> Vec<ValueOption> {
            items
                .iter()
                .map(|i| ValueOption { value: Value::name(i.value.clone()), label: i.label.clone(), color: i.color.clone() })
                .collect()
        };
        let mut out = match field {
            Field::Label => Vec::new(),
            Field::Assignee => vec![
                ValueOption::word(Value::Me, "Me"),
                ValueOption::word(Value::Unassigned, "Unassigned"),
                ValueOption::word(Value::Anyone, "Anyone"),
            ],
            Field::Author => vec![ValueOption::word(Value::Me, "Me")],
            Field::Project | Field::Milestone | Field::Type | Field::Cycle => Vec::new(),
            Field::Priority => {
                Priority::ALL.iter().map(|p| ValueOption::word(Value::Priority(*p), &super::sentence(p.word()))).collect()
            }
            Field::Status | Field::Team => Vec::new(),
        };
        if field == Field::Cycle {
            out.extend([
                ValueOption::word(Value::Cycle(CycleRef::Current), "Current cycle"),
                ValueOption::word(Value::Cycle(CycleRef::Next), "Next cycle"),
                ValueOption::word(Value::Cycle(CycleRef::Previous), "Previous cycle"),
            ]);
        }
        let set_words = |what: &str| {
            [
                ValueOption::word(Value::NoneSet, &format!("No {what}")),
                ValueOption::word(Value::AnySet, &format!("Any {what}")),
            ]
        };
        match field {
            Field::Label => out.extend(named(&c.labels)),
            Field::Assignee | Field::Author => out.extend(named(&c.users)),
            Field::Project => {
                out.extend(set_words("project"));
                out.extend(named(&c.projects));
            }
            Field::Milestone => {
                out.extend(set_words("milestone"));
                out.extend(named(&c.milestones));
            }
            Field::Type => {
                out.extend(set_words("type"));
                out.extend(named(&c.types));
            }
            Field::Cycle => out.extend(set_words("cycle")),
            Field::Priority => out.push(ValueOption::word(Value::NoneSet, "No priority")),
            Field::Status => out.extend(named(&c.statuses)),
            Field::Team => {}
        }
        out
    }

    /// How a row's value reads on its chip.
    pub fn value_label(&self, field: Field, value: &Value) -> String {
        self.value_options(field)
            .into_iter()
            .find(|o| match (&o.value, value) {
                (Value::Name(a), Value::Name(b)) => a.eq_ignore_ascii_case(b),
                (a, b) => a == b,
            })
            .map(|o| o.label)
            .unwrap_or_else(|| value.label())
    }

    /// A label's color for its chip.
    pub fn value_color(&self, field: Field, value: &Value) -> Option<String> {
        if field != Field::Label {
            return None;
        }
        let Value::Name(n) = value else { return None };
        self.choices.loaded()?.labels.iter().find(|l| l.value.eq_ignore_ascii_case(n)).and_then(|l| l.color.clone())
    }

    /// The workflows the Workflow picker lists.
    pub fn workflows(&self) -> Vec<String> {
        self.choices.loaded().map(|c| c.workflows.clone()).unwrap_or_default()
    }

    // ---- reads --------------------------------------------------------------

    /// The pickers' values, once: run with the service, answer with
    /// [`Self::choices_answer`].
    pub fn choices_due(&mut self) -> Option<RulesRequest> {
        if !self.choices_due {
            return None;
        }
        self.choices_due = false;
        self.choices = Read::Loading;
        Some(RulesRequest::Choices)
    }

    /// Ask for the pickers' values again (Check again, after Grant access).
    pub fn reload_choices(&mut self) {
        self.choices_due = true;
    }

    pub fn choices_answer(&mut self, result: Result<RuleChoices, String>) {
        self.choices = match result {
            Ok(c) => Read::Loaded(c),
            Err(e) => Read::Failed(e),
        };
    }

    /// The preview the draft needs, with the generation it answers: run it
    /// (the host waits for typing to settle first) and answer with
    /// [`Self::previewed`]. `None` while the draft is incomplete or already
    /// previewed.
    pub fn preview_due(&mut self) -> Option<(u64, RulesRequest)> {
        if self.previewed == Some(self.generation) {
            return None;
        }
        let (rules, at) = self.rules_with_draft().ok()?;
        self.previewed = Some(self.generation);
        if !matches!(self.preview, Counts::Loaded(_)) {
            self.preview = Counts::Loading;
        }
        Some((self.generation, RulesRequest::Preview { rules, rule: Some(at), sample: 5 }))
    }

    /// The draft's generation now (a host debouncing the preview compares).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn previewed(&mut self, generation: u64, result: Result<PreviewAnswer, String>) {
        if generation != self.generation {
            return;
        }
        self.preview = match result {
            Ok(p) => Counts::Loaded(Box::new(p)),
            Err(e) => Counts::Failed(e),
        };
    }

    /// The preview in words, once read.
    pub fn preview_lines(&self) -> Option<PreviewLines> {
        let Counts::Loaded(p) = &self.preview else { return None };
        let rule = p.rule.as_ref()?;
        let plus = if p.capped { "+" } else { "" };
        let issues = |n: usize| format!("{n}{plus} {}", super::plural(n, "issue"));
        let headline = if rule.exclude {
            let hides = p.list.rules.iter().find(|c| c.name == rule.name).map_or(0, |c| c.effective);
            if rule.enabled {
                format!("Hides {} that other rules match · {} on the board", issues(hides), issues(p.list.on_board))
            } else {
                format!("Would hide {} (it is off) · {} on the board", issues(rule.matches), issues(p.list.on_board))
            }
        } else if rule.enabled {
            format!("This rule matches {} · with your other rules: {} on the board", issues(rule.matches), issues(p.list.on_board))
        } else {
            format!("This rule would match {} (it is off) · {} on the board", issues(rule.matches), issues(p.list.on_board))
        };
        let sample = rule
            .sample
            .iter()
            .map(|s| {
                // An issue the rule matches that isn't on the board says why.
                let rules = match p.list.sample.iter().find(|b| b.id == s.id) {
                    Some(b) => b.rules.join(", "),
                    None if !rule.enabled => "not on the board".to_string(),
                    None if rule.exclude => "hidden".to_string(),
                    None => "hidden by an exclude rule".to_string(),
                };
                (s.reference.clone(), s.title.clone(), rules)
            })
            .collect::<Vec<_>>();
        let more = (rule.matches > sample.len()).then(|| format!("…and {}{plus} more", rule.matches - sample.len()));
        let hidden = (!rule.exclude && rule.hidden_by_excludes > 0)
            .then(|| format!("{} hidden by exclude rules", rule.hidden_by_excludes));
        Some(PreviewLines { headline, sample, more, hidden, broken: rule.broken.clone() })
    }

    /// "New issues created under this rule get: assigned to you · label
    /// bug", for an include rule that can hold a new issue.
    pub fn creation_line(&self) -> Option<String> {
        let rule = self.rule().ok()?;
        if rule.exclude || !rule.enabled {
            return None;
        }
        let res = match &self.preview {
            Counts::Loaded(p) => p.resolution.clone(),
            _ => Default::default(),
        };
        let creation = derive_creation(&rule, &res, self.backend);
        if !creation.is_creatable() || creation.is_trivial() {
            return None;
        }
        Some(format!("New issues created under this rule get: {}", creation.summary()))
    }

    // ---- save ---------------------------------------------------------------

    /// Save: the list with the draft, to write; or why it can't yet.
    pub fn save(&mut self) -> Result<RulesRequest, String> {
        let result = self.rules_with_draft().map(|(rules, at)| {
            let touched = rules[at].name.clone();
            RulesRequest::Save { rules, touched: Some(touched) }
        });
        match &result {
            Ok(_) => {
                self.saving = true;
                self.error = None;
            }
            Err(e) => self.error = Some(e.clone()),
        }
        result
    }

    /// Save's answer: `true` closes the sheet.
    pub fn saved(&mut self, result: &Result<super::Saved, String>) -> bool {
        self.saving = false;
        match result {
            Ok(_) => true,
            Err(e) => {
                self.error = Some(e.clone());
                false
            }
        }
    }
}
