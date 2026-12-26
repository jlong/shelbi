//! Settings ▸ Issues' **Board rules** in the TUI
//! (`Plans/tracker-matching-rules.md` §4.4), over the shared
//! [`BoardRulesList`] and [`RuleBuilder`] the desktop's card and sheet draw.
//!
//! The list sits between the connection and the agent rules, one row a rule:
//!
//! ```text
//!  Board rules                                         38 issues on the board
//!  An issue is on the board when it matches any rule below, unless an
//!  exclude rule matches it.
//!  [x] My work                Assignee is me and label has none of …   24 ★
//!      New issues get: assigned to you
//!  [x] Private       Exclude  Label has any of private.           hides 2
//!  [ ] Q1 experiment          Label has any of experiment.            (5)
//!  3 issues match more than one rule
//!  [ Add rule ]  [ Add exclude rule ]
//!  enter edit · space on/off · a add · x exclude · d duplicate · D delete · K/J move
//! ```
//!
//! Like the desktop's, the list saves itself: each switch, move, duplicate
//! and delete is written at once (shown before the write lands, put back if
//! it's refused); Delete asks first, naming what leaves the board.
//!
//! Enter on a rule (or `a` / `x`) opens the rule editor over the page, one
//! condition a row; Enter on a row's field, operator or value (←/→ pick
//! which) opens a fuzzy picker over the same values the desktop lists:
//!
//! ```text
//!  Edit rule ── My work                                      include · on
//!    Name      My work
//!    Kind      Include
//!    On        [x]
//!    Match     all of these
//!      Assignee    is            Me
//!      Label       has none of   wontfix
//!      Any of these
//!          Priority  is at least   High
//!          + condition
//!      + condition
//!      + group
//!  ───────────────────────────────────────────────────────────────────────
//!  This rule matches 3 issues · with your other rules: 8 issues on the board
//!    #2412  Tracker per workflow                                   My work
//!  ───────────────────────────────────────────────────────────────────────
//!  [ Edit as YAML ]  [ Cancel ]  [ Save ]
//! ```
//!
//! Every read and write runs off the UI thread with the page's other tracker
//! work ([`super::TrackerWork::Rules`]); an answer for a closed editor, or an
//! older draft, is dropped.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use shelbi_app::settings::board_rules::draft::{field_title, op_title, ops_for, DraftItem, Read, RowPath};
use shelbi_app::settings::board_rules::{
    copy, sentence, BoardRulesList, Counts, Join, ListEdit, Op, RuleBuilder, RulesReply, RulesRequest,
};
use shelbi_app::settings::general::LineInput;
use shelbi_core::matching::{Field, Value};
use shelbi_core::IssueTrackerConfig;

use super::super::workflows::Nav;
use super::super::{wrapped, Hit, Row};
use super::Item;
use crate::panel;
use crate::theme::palette;

/// The list's key hints.
pub(crate) const LIST_KEYS: &str = "enter edit · space on/off · a add · x exclude · d duplicate · D delete · K/J move";
/// The editor's.
pub(crate) const EDITOR_KEYS: &str =
    "enter change · ←→ part · n condition · g group · - remove · s save · y YAML · esc cancel";
/// The most picker entries shown at once.
const PICKER_SHOWN: usize = 8;
/// The widest a rule's name column gets in the list.
const NAME_MAX: usize = 22;
/// A condition row's field and operator columns.
const FIELD_W: usize = 12;
const OP_W: usize = 14;
/// The editor's label column (Name, Kind, On, Match).
const LABEL_W: usize = 10;

/// Who a rules request is for: the list (its saves and counts), or the
/// editor open as `sheet` (its pickers' values and the preview of draft
/// `generation`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RulesFrom {
    Save,
    Counts(u64),
    Builder { sheet: u64, generation: u64 },
}

/// The section's state on the page.
#[derive(Debug, Default)]
pub(crate) struct BoardUi {
    list: BoardRulesList,
    /// The rule Delete waits on.
    confirm: Option<usize>,
    editor: Option<RuleEditor>,
    /// Each editor opened gets the next number (an answer for one closed is
    /// dropped).
    sheets: u64,
    counts_generation: u64,
    work: Vec<(RulesFrom, RulesRequest)>,
    /// Edit as YAML was asked for.
    open_yaml: bool,
    grant_projects: bool,
}

/// What a list key asks the page to do with its cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum After {
    Stay,
    /// Onto the rule at this index (it moved).
    Rule(usize),
    /// Onto Delete's confirm.
    Confirm,
}

impl BoardUi {
    pub(crate) fn list(&self) -> &BoardRulesList {
        &self.list
    }

    pub(crate) fn editor(&self) -> Option<&RuleEditor> {
        self.editor.as_ref()
    }

    pub(crate) fn confirming(&self) -> Option<usize> {
        self.confirm
    }

    /// An editor or a confirm is open (it holds every key).
    pub(super) fn modal(&self) -> bool {
        self.editor.is_some() || self.confirm.is_some()
    }

    /// The connection was read (or read again).
    pub(super) fn load(&mut self, cfg: &IssueTrackerConfig) {
        self.list.load(cfg);
        if self.confirm.is_some_and(|i| i >= self.list.rules().len()) {
            self.confirm = None;
        }
        self.queue();
    }

    pub(super) fn reset(&mut self) {
        *self = Self {
            sheets: self.sheets,
            counts_generation: self.counts_generation + 1,
            ..Self::default()
        };
    }

    /// Queue the reads due: the list's counts, the editor's pickers and
    /// preview.
    fn queue(&mut self) {
        if let Some(req) = self.list.counts_due() {
            self.counts_generation += 1;
            self.work.push((RulesFrom::Counts(self.counts_generation), req));
        }
        if let Some(ed) = self.editor.as_mut() {
            let sheet = ed.sheet;
            if let Some(req) = ed.builder.choices_due() {
                self.work.push((RulesFrom::Builder { sheet, generation: ed.builder.generation() }, req));
            }
            if let Some((generation, req)) = ed.builder.preview_due() {
                self.work.push((RulesFrom::Builder { sheet, generation }, req));
            }
        }
    }

    pub(super) fn work_due(&self) -> bool {
        !self.work.is_empty()
    }

    pub(super) fn take_work(&mut self) -> Vec<(RulesFrom, RulesRequest)> {
        std::mem::take(&mut self.work)
    }

    pub(super) fn take_open_yaml(&mut self) -> bool {
        std::mem::take(&mut self.open_yaml)
    }

    pub(super) fn take_grant_projects(&mut self) -> bool {
        std::mem::take(&mut self.grant_projects)
    }

    /// A row's switch, move, duplicate or delete: shown at once, written off
    /// the UI thread.
    pub(super) fn edit(&mut self, edit: ListEdit) {
        self.confirm = None;
        if let Some(req) = self.list.edit(edit) {
            self.work.push((RulesFrom::Save, req));
        }
        self.queue();
    }

    /// Open the editor on the rule at `index`, or on a new one.
    pub(super) fn open(&mut self, index: Option<usize>, exclude: bool) {
        let builder = match index {
            Some(i) => match self.list.edit_rule(i) {
                Some(b) => b,
                None => return,
            },
            None => self.list.new_rule(exclude),
        };
        self.sheets += 1;
        self.confirm = None;
        self.editor = Some(RuleEditor::new(builder, self.sheets));
        self.queue();
    }

    pub(super) fn ask_delete(&mut self, i: usize) {
        if i < self.list.rules().len() && !self.list.saving() {
            self.confirm = Some(i);
        }
    }

    pub(super) fn cancel_delete(&mut self) {
        self.confirm = None;
    }

    pub(super) fn confirm_delete(&mut self) {
        if let Some(i) = self.confirm.take() {
            self.edit(ListEdit::Delete(i));
        }
    }

    /// A rules answer. Returns whether a save was written (the page reads
    /// the project again, and the board follows).
    pub(super) fn done(&mut self, from: RulesFrom, reply: RulesReply) -> bool {
        let editor_is = |ed: &RuleEditor, sheet: u64| ed.sheet == sheet;
        let wrote = match reply {
            RulesReply::Saved(result) if self.list.saving() => {
                let close = match self.editor.as_mut() {
                    Some(ed) if ed.builder.saving() => ed.builder.saved(&result),
                    _ => false,
                };
                if close {
                    self.editor = None;
                }
                let ok = result.is_ok();
                self.list.saved(result);
                ok
            }
            RulesReply::Preview(result) => {
                match from {
                    RulesFrom::Counts(gen) if gen == self.counts_generation => self.list.counted(result),
                    RulesFrom::Builder { sheet, generation } => {
                        if let Some(ed) = self.editor.as_mut().filter(|ed| editor_is(ed, sheet)) {
                            ed.builder.previewed(generation, result);
                        }
                    }
                    _ => {}
                }
                false
            }
            RulesReply::Saved(_) => false,
            RulesReply::Choices(result) => {
                if let RulesFrom::Builder { sheet, .. } = from {
                    if let Some(ed) = self.editor.as_mut().filter(|ed| editor_is(ed, sheet)) {
                        ed.builder.choices_answer(result);
                    }
                }
                false
            }
        };
        self.queue();
        wrote
    }

    // --- keys --------------------------------------------------------------------

    /// A key on the list, `rule` the row the cursor is on: `None` when it
    /// isn't one of the list's.
    pub(super) fn list_key(&mut self, k: KeyEvent, rule: Option<usize>) -> Option<After> {
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let plain = k.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        match (k.code, rule) {
            (KeyCode::Char('a'), _) if plain => self.open(None, false),
            (KeyCode::Char('x'), _) if plain => self.open(None, true),
            (KeyCode::Char(' '), Some(i)) if plain => self.edit(ListEdit::Toggle(i)),
            (KeyCode::Char('e'), Some(i)) if plain => self.open(Some(i), false),
            (KeyCode::Char('d'), Some(i)) if plain => self.edit(ListEdit::Duplicate(i)),
            (KeyCode::Char('D'), Some(i)) if plain => {
                self.ask_delete(i);
                return Some(if self.confirm.is_some() { After::Confirm } else { After::Stay });
            }
            (KeyCode::Char('K'), Some(i)) if plain => return Some(self.shift(i, true)),
            (KeyCode::Up, Some(i)) if alt => return Some(self.shift(i, true)),
            (KeyCode::Char('J'), Some(i)) if plain => return Some(self.shift(i, false)),
            (KeyCode::Down, Some(i)) if alt => return Some(self.shift(i, false)),
            _ => return None,
        }
        Some(After::Stay)
    }

    /// Move the rule at `i` up or down; the cursor follows it.
    fn shift(&mut self, i: usize, up: bool) -> After {
        let n = self.list.rules().len();
        let to = if up { i.checked_sub(1) } else { (i + 1 < n).then_some(i + 1) };
        let Some(to) = to else { return After::Stay };
        if self.list.saving() {
            return After::Stay;
        }
        self.edit(if up { ListEdit::MoveUp(i) } else { ListEdit::MoveDown(i) });
        After::Rule(to)
    }

    /// A key while the editor is open (it holds every key).
    pub(super) fn editor_key(&mut self, k: KeyEvent, nav: Nav) {
        let Some(ed) = self.editor.as_mut() else { return };
        let out = ed.key(k, nav);
        self.editor_out(out);
    }

    /// A click (or Enter) on the editor's stop `i`.
    pub(super) fn editor_activate(&mut self, i: usize) {
        let Some(ed) = self.editor.as_mut() else { return };
        let out = ed.activate(i);
        self.editor_out(out);
    }

    /// Paste into the editor's name or picker query.
    pub(super) fn editor_paste(&mut self, text: &str) -> bool {
        let Some(ed) = self.editor.as_mut() else { return false };
        let taken = ed.paste(text);
        self.queue();
        taken
    }

    fn editor_out(&mut self, out: EditorOut) {
        match out {
            EditorOut::Stay => {}
            EditorOut::Close => self.editor = None,
            EditorOut::Yaml => self.open_yaml = true,
            EditorOut::Grant => self.grant_projects = true,
            EditorOut::Save => self.save_editor(),
        }
        self.queue();
    }

    /// The editor's Save: the list with its draft, written as the list's own
    /// edits are (the editor closes when it lands).
    fn save_editor(&mut self) {
        if self.list.saving() {
            return;
        }
        let Some(ed) = self.editor.as_mut() else { return };
        if let Ok(RulesRequest::Save { rules, touched }) = ed.builder.save() {
            let req = self.list.save(rules, touched);
            self.work.push((RulesFrom::Save, req));
        }
    }

    // --- drawing -----------------------------------------------------------------

    /// The list's rows, `at` an item's stop index and `on` whether it holds
    /// the page's focus.
    pub(super) fn list_rows(
        &self,
        rows: &mut Vec<Row>,
        width: usize,
        at: &dyn Fn(Item) -> Option<usize>,
        on: &dyn Fn(Item) -> bool,
    ) {
        let muted = Style::default().fg(palette().muted);
        let list = &self.list;
        let total = list.total_line().or_else(|| match list.counts() {
            Counts::Loading => Some(copy::COUNTING.to_string()),
            _ => None,
        });
        rows.push(Row::text(spread(
            vec![Span::styled(copy::TITLE, Style::default().fg(palette().white).add_modifier(Modifier::BOLD))],
            total.map(|t| Span::styled(t, muted)),
            width,
        )));
        wrapped(rows, copy::HELP, width, muted);
        if let Some((title, detail)) = list.older_filters_note() {
            wrapped(rows, &format!("⚠ {title}"), width, Style::default().fg(palette().yellow));
            wrapped(rows, &detail, width, muted);
        }
        if let Some(line) = list.empty_line() {
            wrapped(rows, &line, width, muted);
        }
        let rule_rows = list.rows();
        let name_w = rule_rows.iter().map(|r| panel::display_width(&r.name)).max().unwrap_or(0).min(NAME_MAX);
        let excl_w = if rule_rows.iter().any(|r| r.exclude) { panel::display_width(copy::EXCLUDE_CHIP) + 2 } else { 0 };
        let count_w = rule_rows.iter().filter_map(|r| r.count.as_deref()).map(panel::display_width).max().unwrap_or(0);
        let star_w = if rule_rows.iter().any(|r| r.creates) { 2 } else { 0 };
        for (i, row) in rule_rows.iter().enumerate() {
            let item = Item::Rule(i);
            let focused = on(item);
            let mut name_style = Style::default().fg(if row.enabled { palette().white } else { palette().gray });
            if focused {
                name_style = name_style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
            }
            let mut spans = vec![
                Span::styled(if row.enabled { "[x] " } else { "[ ] " }, Style::default().fg(palette().cyan)),
                Span::styled(pad(&panel::truncate_right(&row.name, name_w), name_w), name_style),
                Span::raw("  "),
            ];
            if excl_w > 0 {
                let chip = if row.exclude { copy::EXCLUDE_CHIP } else { "" };
                spans.push(Span::styled(pad(chip, excl_w), Style::default().fg(palette().yellow)));
            }
            let used = 4 + name_w + 2 + excl_w;
            let tail_w = if count_w + star_w > 0 { count_w + star_w + 2 } else { 0 };
            let summary_w = width.saturating_sub(used + tail_w);
            let summary_style = Style::default().fg(if row.enabled { palette().foreground } else { palette().muted });
            spans.push(Span::styled(pad(&panel::truncate_right(&row.summary, summary_w), summary_w), summary_style));
            if tail_w > 0 {
                let count = row.count.clone().unwrap_or_default();
                spans.push(Span::styled(format!("  {count:>count_w$}"), muted));
                if star_w > 0 {
                    spans.push(Span::styled(if row.creates { " ★" } else { "  " }, Style::default().fg(palette().yellow)));
                }
            }
            rows.push(Row { action: at(item), focus: focused, ..Row::text(Line::from(spans)) });
            let indent = "    ";
            if let Some(line) = &row.creation {
                wrapped(rows, &format!("{indent}{line}"), width, muted);
            }
            if let Some(attrs) = &row.attrs {
                wrapped(rows, &format!("{indent}{attrs}"), width, muted);
            }
            if let Some(why) = &row.broken {
                let (text, color) = if row.ignored {
                    (format!("{indent}⚠ Ignored: {why}"), palette().red)
                } else {
                    (format!("{indent}⚠ {why}"), palette().yellow)
                };
                wrapped(rows, &text, width, Style::default().fg(color));
            }
            if self.confirm == Some(i) {
                let body = list.delete_body(i);
                wrapped(
                    rows,
                    &format!("{indent}Delete {}? {body}", row.name),
                    width,
                    Style::default().fg(palette().foreground),
                );
                rows.push(button_line(
                    indent.len() as u16,
                    &[
                        (copy::DELETE_CONFIRM, at(Item::ConfirmDelete), true, on(Item::ConfirmDelete), Tone::Danger),
                        (copy::CANCEL, at(Item::CancelDelete), true, on(Item::CancelDelete), Tone::Plain),
                    ],
                ));
            }
        }
        if let Some(line) = list.overlap_line() {
            wrapped(rows, &line, width, muted);
        }
        if let Counts::Failed(e) = list.counts() {
            wrapped(rows, &format!("Couldn't count the issues: {e}"), width, Style::default().fg(palette().red));
        }
        if list.saving() {
            wrapped(rows, copy::SAVING, width, muted);
        }
        if let Some(e) = list.error() {
            wrapped(rows, &format!("✗ {e}"), width, Style::default().fg(palette().red));
        }
        for w in list.warnings() {
            wrapped(rows, &format!("⚠ {w}"), width, Style::default().fg(palette().yellow));
        }
        rows.push(button_line(
            0,
            &[
                (copy::ADD, at(Item::AddRule), !list.saving(), on(Item::AddRule), Tone::Plain),
                (copy::ADD_EXCLUDE, at(Item::AddExclude), !list.saving(), on(Item::AddExclude), Tone::Plain),
            ],
        ));
        wrapped(rows, LIST_KEYS, width, muted);
    }
}

/// `left` and `right` on one line, `right` flush to `width`.
fn spread(mut left: Vec<Span<'static>>, right: Option<Span<'static>>, width: usize) -> Line<'static> {
    if let Some(right) = right {
        let used: usize = left.iter().map(|s| panel::display_width(&s.content)).sum();
        let gap = width.saturating_sub(used + panel::display_width(&right.content)).max(2);
        left.push(Span::raw(" ".repeat(gap)));
        left.push(right);
    }
    Line::from(left)
}

/// `text` padded with spaces to `w` columns.
fn pad(text: &str, w: usize) -> String {
    let n = panel::display_width(text);
    format!("{text}{}", " ".repeat(w.saturating_sub(n)))
}

/// How a button reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tone {
    Plain,
    Primary,
    Danger,
}

/// Buttons on one line, `lead` columns in, each its own click target:
/// `(label, its stop, enabled, focused, tone)`.
fn button_line(lead: u16, buttons: &[(&str, Option<usize>, bool, bool, Tone)]) -> Row {
    let mut spans = vec![Span::raw(" ".repeat(lead as usize))];
    let mut targets = Vec::new();
    let mut x = lead;
    let mut focus = false;
    for (n, &(label, action, enabled, focused, tone)) in buttons.iter().enumerate() {
        if n > 0 {
            spans.push(Span::raw("  "));
            x += 2;
        }
        let text = format!("[ {label} ]");
        let w = panel::display_width(&text) as u16;
        let mut style = Style::default().fg(match (enabled, tone) {
            (false, _) => palette().muted,
            (true, Tone::Plain) => palette().foreground,
            (true, Tone::Primary) => palette().cyan,
            (true, Tone::Danger) => palette().red,
        });
        if focused {
            style = style.add_modifier(Modifier::BOLD | Modifier::REVERSED);
            focus = true;
        }
        if let Some(i) = action {
            targets.push((x, w, Hit::Action(i)));
        }
        spans.push(Span::styled(text, style));
        x += w;
    }
    Row { targets, focus, ..Row::text(Line::from(spans)) }
}

// --- the rule editor -------------------------------------------------------------

/// A place the editor's keys stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stop {
    Name,
    Kind,
    On,
    Join,
    /// A condition row.
    Row(RowPath),
    /// A group's header (its all/any).
    Group(usize),
    /// A group's "+ condition".
    AddIn(usize),
    AddCondition,
    AddGroup,
    Workflow,
    Review,
    Assigned,
    Grant,
    CheckAgain,
    Yaml,
    Cancel,
    Save,
}

/// The part of a condition row the keys are on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Col {
    #[default]
    Field,
    Op,
    Values,
}

/// What a picker sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Field(RowPath),
    Op(RowPath),
    Value(RowPath),
    Workflow,
}

/// One entry a picker lists.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Choice {
    label: String,
    /// A label's color, `rrggbb`.
    color: Option<String>,
    /// The row has it now (a value picked again comes off).
    checked: bool,
    pick: Pick,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Pick {
    Field(Field),
    Op(Op),
    Value(Value),
    Workflow(Option<String>),
}

/// A picker open over a row: its query and the entry selected.
#[derive(Debug, Clone)]
struct Picker {
    target: Target,
    query: LineInput,
    selected: usize,
}

/// What an editor key asks of the section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorOut {
    Stay,
    Close,
    Save,
    Yaml,
    Grant,
}

/// The rule editor: the shared builder, the stop the keys are on, and the
/// name or picker being typed.
#[derive(Debug)]
pub(crate) struct RuleEditor {
    builder: RuleBuilder,
    sheet: u64,
    cursor: usize,
    col: Col,
    name: Option<LineInput>,
    picker: Option<Picker>,
}

impl RuleEditor {
    fn new(builder: RuleBuilder, sheet: u64) -> Self {
        RuleEditor { builder, sheet, cursor: 0, col: Col::Field, name: None, picker: None }
    }

    #[cfg(test)]
    pub(crate) fn builder(&self) -> &RuleBuilder {
        &self.builder
    }

    pub(crate) fn cursor(&self) -> usize {
        self.cursor
    }

    #[cfg(test)]
    pub(crate) fn col(&self) -> Col {
        self.col
    }

    /// The stops, top to bottom.
    pub(crate) fn stops(&self) -> Vec<Stop> {
        let b = &self.builder;
        let mut out = vec![Stop::Name, Stop::Kind, Stop::On];
        if !b.too_deep() {
            out.push(Stop::Join);
            for (i, item) in b.draft().items.iter().enumerate() {
                match item {
                    DraftItem::Condition(_) => out.push(Stop::Row(RowPath::top(i))),
                    DraftItem::Group(g) => {
                        out.push(Stop::Group(i));
                        out.extend((0..g.conditions.len()).map(|r| Stop::Row(RowPath::in_group(i, r))));
                        out.push(Stop::AddIn(i));
                    }
                }
            }
            out.extend([Stop::AddCondition, Stop::AddGroup]);
        }
        if !b.draft().exclude {
            out.extend([Stop::Workflow, Stop::Review, Stop::Assigned]);
        }
        if b.offers_grant() {
            out.extend([Stop::Grant, Stop::CheckAgain]);
        }
        out.extend([Stop::Yaml, Stop::Cancel, Stop::Save]);
        out
    }

    pub(crate) fn current(&self) -> Option<Stop> {
        self.stops().get(self.cursor).copied()
    }

    fn go_to(&mut self, stop: Stop) {
        if let Some(at) = self.stops().iter().position(|s| *s == stop) {
            self.cursor = at;
        }
    }

    fn clamp(&mut self) {
        let n = self.stops().len();
        self.cursor = self.cursor.min(n.saturating_sub(1));
    }

    fn step(&mut self, down: bool) {
        let n = self.stops().len();
        self.cursor = if down { (self.cursor + 1).min(n.saturating_sub(1)) } else { self.cursor.saturating_sub(1) };
    }

    /// Take what's typed into the name.
    fn commit_name(&mut self) {
        if let Some(input) = self.name.take() {
            self.builder.set_name(&input.text());
        }
    }

    fn paste(&mut self, text: &str) -> bool {
        if let Some(input) = self.name.as_mut() {
            input.paste(text.trim());
            return true;
        }
        if let Some(p) = self.picker.as_mut() {
            p.query.paste(text.trim());
            p.selected = 0;
            return true;
        }
        false
    }

    fn key(&mut self, k: KeyEvent, nav: Nav) -> EditorOut {
        if self.builder.saving() {
            // Wait for the write; nothing changes meanwhile.
            return EditorOut::Stay;
        }
        if self.name.is_some() {
            self.name_key(k);
            return EditorOut::Stay;
        }
        if self.picker.is_some() {
            self.picker_key(k);
            return EditorOut::Stay;
        }
        let plain = k.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        let stop = self.current();
        let on_row = match stop {
            Some(Stop::Row(path)) => Some(path),
            _ => None,
        };
        match k.code {
            KeyCode::Esc => return EditorOut::Close,
            KeyCode::Up => self.step(false),
            KeyCode::Down => self.step(true),
            KeyCode::Tab => match on_row {
                Some(_) if self.col != Col::Values => self.col = next_col(self.col, true),
                _ => {
                    self.col = Col::Field;
                    self.step(true);
                }
            },
            KeyCode::BackTab => match on_row {
                Some(_) if self.col != Col::Field => self.col = next_col(self.col, false),
                _ => self.step(false),
            },
            KeyCode::Left | KeyCode::Right => {
                let forward = k.code == KeyCode::Right;
                match stop {
                    Some(Stop::Row(_)) => self.col = next_col(self.col, forward),
                    Some(s) if is_toggle(s) => self.toggle(s, forward),
                    _ => {}
                }
            }
            KeyCode::Enter => return self.activate(self.cursor),
            KeyCode::Char(' ') if plain => match stop {
                Some(s) if is_toggle(s) => self.toggle(s, true),
                _ => return self.activate(self.cursor),
            },
            KeyCode::Char('n') if plain => self.add_condition(),
            KeyCode::Char('g') if plain => self.add_group(),
            KeyCode::Char('-') | KeyCode::Delete => self.remove(),
            KeyCode::Backspace => {
                if let (Some(path), Col::Values) = (on_row, self.col) {
                    let n = self.builder.draft().row(path).map_or(0, |r| r.values.len());
                    if n > 0 {
                        self.builder.remove_value(path, n - 1);
                    }
                }
            }
            KeyCode::Char('s') if plain => return EditorOut::Save,
            KeyCode::Char('y') if plain => return EditorOut::Yaml,
            _ if nav.up || nav.down => self.step(nav.down),
            _ if nav.activate => return self.activate(self.cursor),
            _ => {}
        }
        EditorOut::Stay
    }

    fn name_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let Some(input) = self.name.as_mut() else { return };
        match k.code {
            KeyCode::Enter | KeyCode::Tab => self.commit_name(),
            KeyCode::Esc => self.name = None,
            KeyCode::Backspace => input.backspace(),
            KeyCode::Delete => input.delete(),
            KeyCode::Left => input.left(),
            KeyCode::Right => input.right(),
            KeyCode::Home => input.home(),
            KeyCode::End => input.end(),
            KeyCode::Char('u') if ctrl => input.clear(),
            KeyCode::Char(c) if !ctrl && !k.modifiers.contains(KeyModifiers::ALT) => input.insert(c),
            _ => {}
        }
    }

    fn picker_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let n = self.picker_choices().len();
        let Some(p) = self.picker.as_mut() else { return };
        match k.code {
            KeyCode::Esc => self.picker = None,
            KeyCode::Up => p.selected = p.selected.saturating_sub(1),
            KeyCode::Down => p.selected = (p.selected + 1).min(n.saturating_sub(1)),
            KeyCode::Enter => {
                let choice = self.picker_choices().get(self.picker.as_ref().map_or(0, |p| p.selected)).cloned();
                if let Some(choice) = choice {
                    self.apply(choice);
                }
                self.picker = None;
            }
            KeyCode::Backspace => {
                p.query.backspace();
                p.selected = 0;
            }
            KeyCode::Char('u') if ctrl => {
                p.query.clear();
                p.selected = 0;
            }
            KeyCode::Char(c) if !ctrl && !k.modifiers.contains(KeyModifiers::ALT) => {
                p.query.insert(c);
                p.selected = 0;
            }
            _ => {}
        }
    }

    /// Enter (or a click) on stop `i`.
    fn activate(&mut self, i: usize) -> EditorOut {
        if self.builder.saving() {
            return EditorOut::Stay;
        }
        let Some(stop) = self.stops().get(i).copied() else { return EditorOut::Stay };
        if stop != Stop::Name {
            self.commit_name();
        }
        self.picker = None;
        self.cursor = i;
        match stop {
            Stop::Name => {
                if self.name.is_none() {
                    self.name = Some(LineInput::new(&self.builder.draft().name));
                }
            }
            Stop::Kind | Stop::On | Stop::Join | Stop::Group(_) | Stop::Review | Stop::Assigned => {
                self.toggle(stop, true)
            }
            Stop::Row(path) => {
                let target = match self.col {
                    Col::Field => Target::Field(path),
                    Col::Op => Target::Op(path),
                    Col::Values => Target::Value(path),
                };
                self.open_picker(target);
            }
            Stop::AddIn(g) => {
                if let Some(path) = self.builder.add_condition(Some(g)) {
                    self.col = Col::Field;
                    self.go_to(Stop::Row(path));
                }
            }
            Stop::AddCondition => {
                if let Some(path) = self.builder.add_condition(None) {
                    self.col = Col::Field;
                    self.go_to(Stop::Row(path));
                }
            }
            Stop::AddGroup => self.add_group(),
            Stop::Workflow => self.open_picker(Target::Workflow),
            Stop::Grant => return EditorOut::Grant,
            Stop::CheckAgain => self.builder.reload_choices(),
            Stop::Yaml => {
                self.cursor = i;
                return EditorOut::Yaml;
            }
            Stop::Cancel => return EditorOut::Close,
            Stop::Save => return EditorOut::Save,
        }
        self.clamp();
        EditorOut::Stay
    }

    /// `n`: a condition after the row the cursor is in (in its group when
    /// it's in one).
    fn add_condition(&mut self) {
        let group = match self.current() {
            Some(Stop::Row(RowPath { item, row: Some(_) })) | Some(Stop::Group(item)) | Some(Stop::AddIn(item)) => {
                Some(item)
            }
            _ => None,
        };
        if let Some(path) = self.builder.add_condition(group) {
            self.col = Col::Field;
            self.go_to(Stop::Row(path));
        }
    }

    fn add_group(&mut self) {
        if let Some(item) = self.builder.add_group() {
            self.col = Col::Field;
            self.go_to(Stop::Row(RowPath::in_group(item, 0)));
        }
    }

    /// `-`: the row (or the group) the cursor is on.
    fn remove(&mut self) {
        match self.current() {
            Some(Stop::Row(path)) => self.builder.remove_row(path),
            Some(Stop::Group(item)) => self.builder.remove_group(item),
            _ => return,
        }
        self.clamp();
    }

    /// Flip (or step, for the agent-rule overrides) a toggle.
    fn toggle(&mut self, stop: Stop, forward: bool) {
        let d = self.builder.draft().clone();
        let other = |j: Join| if j == Join::All { Join::Any } else { Join::All };
        let cycle = |v: Option<bool>| match (v, forward) {
            (None, true) => Some(true),
            (Some(true), true) => Some(false),
            (Some(false), true) => None,
            (None, false) => Some(false),
            (Some(false), false) => Some(true),
            (Some(true), false) => None,
        };
        match stop {
            Stop::Kind => self.builder.set_exclude(!d.exclude),
            Stop::On => self.builder.set_enabled(!d.enabled),
            Stop::Join => self.builder.set_join(other(d.join)),
            Stop::Group(i) => {
                if let Some(DraftItem::Group(g)) = d.items.get(i) {
                    self.builder.set_group_join(i, other(g.join));
                }
            }
            Stop::Review => self.builder.set_require_review(cycle(d.require_review)),
            Stop::Assigned => self.builder.set_assigned_only(cycle(d.assigned_only)),
            _ => {}
        }
        self.clamp();
    }

    fn open_picker(&mut self, target: Target) {
        let mut picker = Picker { target, query: LineInput::new(""), selected: 0 };
        // Start on the entry the row has (a field, an operator, a workflow).
        self.picker = Some(picker.clone());
        if !matches!(target, Target::Value(_)) {
            if let Some(at) = self.picker_choices().iter().position(|c| c.checked) {
                picker.selected = at;
            }
        }
        self.picker = Some(picker);
    }

    /// What the open picker lists, its query applied (best match first).
    fn picker_choices(&self) -> Vec<Choice> {
        let Some(p) = &self.picker else { return Vec::new() };
        let b = &self.builder;
        let backend = b.backend();
        let row = |path: RowPath| b.draft().row(path).cloned();
        let mut all: Vec<Choice> = match p.target {
            Target::Field(path) => {
                let now = row(path).map(|r| r.field);
                b.fields_offered()
                    .into_iter()
                    .map(|f| Choice { label: field_title(f).into(), color: None, checked: now == Some(f), pick: Pick::Field(f) })
                    .collect()
            }
            Target::Op(path) => {
                let Some(r) = row(path) else { return Vec::new() };
                ops_for(r.field, backend)
                    .into_iter()
                    .map(|op| Choice {
                        label: op_title(op, r.field, backend).into(),
                        color: None,
                        checked: r.op == op,
                        pick: Pick::Op(op),
                    })
                    .collect()
            }
            Target::Value(path) => {
                let Some(r) = row(path) else { return Vec::new() };
                let has = |v: &Value| {
                    r.values.iter().any(|w| match (w, v) {
                        (Value::Name(a), Value::Name(b)) => a.eq_ignore_ascii_case(b),
                        (a, b) => a == b,
                    })
                };
                b.value_options(r.field)
                    .into_iter()
                    .map(|o| Choice { checked: has(&o.value), label: o.label, color: o.color, pick: Pick::Value(o.value) })
                    .collect()
            }
            Target::Workflow => {
                let now = b.draft().workflow.clone();
                std::iter::once(Choice {
                    label: copy::PROJECT_DEFAULT.into(),
                    color: None,
                    checked: now.is_none(),
                    pick: Pick::Workflow(None),
                })
                .chain(b.workflows().into_iter().map(|w| Choice {
                    label: w.clone(),
                    color: None,
                    checked: now.as_deref() == Some(w.as_str()),
                    pick: Pick::Workflow(Some(w)),
                }))
                .collect()
            }
        };
        let query = p.query.text();
        let query = query.trim();
        if !query.is_empty() {
            let mut scorer = shelbi_palette::Scorer::new(query);
            let mut hits: Vec<(u16, Choice)> =
                all.into_iter().filter_map(|c| scorer.score(&c.label).map(|s| (s, c))).collect();
            hits.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
            all = hits.into_iter().map(|(_, c)| c).collect();
            // A name the lists don't have (they didn't load, or it's new)
            // can still be typed in.
            if let Target::Value(path) = p.target {
                let named = row(path).is_some_and(|r| takes_names(r.field));
                if named && !all.iter().any(|c| c.label.eq_ignore_ascii_case(query)) {
                    all.push(Choice {
                        label: format!("Add “{query}”"),
                        color: None,
                        checked: false,
                        pick: Pick::Value(Value::name(query)),
                    });
                }
            }
        }
        all
    }

    fn apply(&mut self, choice: Choice) {
        let Some(target) = self.picker.as_ref().map(|p| p.target) else { return };
        match (target, choice.pick) {
            (Target::Field(path), Pick::Field(f)) => self.builder.set_field(path, f),
            (Target::Op(path), Pick::Op(op)) => self.builder.set_op(path, op),
            (Target::Value(path), Pick::Value(v)) => {
                if choice.checked {
                    let at = self.builder.draft().row(path).and_then(|r| {
                        r.values.iter().position(|w| match (w, &v) {
                            (Value::Name(a), Value::Name(b)) => a.eq_ignore_ascii_case(b),
                            (a, b) => a == b,
                        })
                    });
                    if let Some(at) = at {
                        self.builder.remove_value(path, at);
                    }
                } else {
                    self.builder.add_value(path, v);
                }
            }
            (Target::Workflow, Pick::Workflow(w)) => self.builder.set_workflow(w),
            _ => {}
        }
    }

    // --- drawing -------------------------------------------------------------------

    /// The editor's rows: it takes the page while it's open.
    pub(super) fn rows(&self, width: usize) -> Vec<Row> {
        let b = &self.builder;
        let d = b.draft();
        let stops = self.stops();
        let at = |s: Stop| stops.iter().position(|x| *x == s);
        let on = |s: Stop| at(s) == Some(self.cursor);
        let muted = Style::default().fg(palette().muted);
        let fg = Style::default().fg(palette().foreground);
        let mut rows = Vec::new();

        let state = format!(
            "{} · {}",
            if d.exclude { "exclude" } else { "include" },
            if d.enabled { "on" } else { "off" }
        );
        let title = format!("{} ── {}", b.title(), d.name.trim());
        rows.push(Row::text(spread(
            vec![Span::styled(
                panel::truncate_right(&title, width.saturating_sub(state.len() + 2)),
                Style::default().fg(palette().white).add_modifier(Modifier::BOLD),
            )],
            Some(Span::styled(state, muted)),
            width,
        )));
        wrapped(&mut rows, b.help(), width, muted);
        rows.push(Row::blank());

        // Name, kind, on.
        let label = |text: &str, stop: Stop| {
            let mut style = Style::default().fg(palette().gray);
            if on(stop) {
                style = Style::default().fg(palette().white).add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
            }
            Span::styled(pad(text, LABEL_W), style)
        };
        let name = match &self.name {
            Some(input) => {
                let text = input.text();
                let caret = input.caret().min(text.chars().count());
                let (before, after): (String, String) =
                    (text.chars().take(caret).collect(), text.chars().skip(caret).collect());
                vec![
                    Span::styled(before, fg),
                    Span::styled("▏", Style::default().fg(palette().cyan)),
                    Span::styled(after, fg),
                    Span::styled("  ⏎ done", muted),
                ]
            }
            None => vec![Span::styled(d.name.clone(), fg)],
        };
        let mut spans = vec![Span::raw("  "), label(copy::NAME, Stop::Name)];
        spans.extend(name);
        rows.push(Row { action: at(Stop::Name), focus: on(Stop::Name), ..Row::text(Line::from(spans)) });
        let kind = if d.exclude { copy::EXCLUDE } else { copy::INCLUDE };
        rows.push(Row {
            action: at(Stop::Kind),
            focus: on(Stop::Kind),
            ..Row::text(Line::from(vec![
                Span::raw("  "),
                label(copy::KIND, Stop::Kind),
                Span::styled(kind, fg),
                Span::styled(if on(Stop::Kind) { "  ←→" } else { "" }, muted),
            ]))
        });
        rows.push(Row {
            action: at(Stop::On),
            focus: on(Stop::On),
            ..Row::text(Line::from(vec![
                Span::raw("  "),
                label(copy::ON, Stop::On),
                Span::styled(if d.enabled { "[x]" } else { "[ ]" }, Style::default().fg(palette().cyan)),
            ]))
        });
        rows.push(Row::blank());

        // The conditions.
        if b.too_deep() {
            wrapped(&mut rows, copy::TOO_DEEP, width, Style::default().fg(palette().yellow));
        } else {
            rows.push(Row {
                action: at(Stop::Join),
                focus: on(Stop::Join),
                ..Row::text(Line::from(vec![
                    Span::raw("  "),
                    label(copy::MATCH, Stop::Join),
                    Span::styled(d.join.word(), Style::default().fg(palette().cyan)),
                    Span::styled(format!(" {}", copy::OF_THESE), fg),
                ]))
            });
            if d.items.is_empty() {
                wrapped(&mut rows, &format!("    {}", copy::EVERY_ISSUE), width, muted);
            }
            for (i, item) in d.items.iter().enumerate() {
                match item {
                    DraftItem::Condition(_) => self.condition_rows(&mut rows, RowPath::top(i), 4, width, &stops),
                    DraftItem::Group(g) => {
                        let stop = Stop::Group(i);
                        let mut style = Style::default().fg(palette().cyan);
                        if on(stop) {
                            style = style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
                        }
                        rows.push(Row {
                            action: at(stop),
                            focus: on(stop),
                            ..Row::text(Line::from(vec![
                                Span::raw("    "),
                                Span::styled(format!("{} of these", sentence(g.join.word())), style),
                            ]))
                        });
                        for r in 0..g.conditions.len() {
                            self.condition_rows(&mut rows, RowPath::in_group(i, r), 8, width, &stops);
                        }
                        rows.push(add_row(8, "+ condition", at(Stop::AddIn(i)), on(Stop::AddIn(i))));
                    }
                }
            }
            rows.push(add_row(4, "+ condition", at(Stop::AddCondition), on(Stop::AddCondition)));
            rows.push(add_row(4, "+ group", at(Stop::AddGroup), on(Stop::AddGroup)));
        }
        if let Read::Failed(e) = b.choices() {
            wrapped(&mut rows, &format!("Couldn't load the pickers' values: {e}"), width, Style::default().fg(palette().yellow));
        }
        if let Some(c) = b.choices().loaded() {
            for p in &c.problems {
                wrapped(&mut rows, &format!("⚠ {p}"), width, Style::default().fg(palette().yellow));
            }
        }

        // Grant access (GitHub Projects).
        if b.offers_grant() {
            rows.push(Row::blank());
            wrapped(&mut rows, copy::GRANT_TITLE, width, Style::default().fg(palette().yellow));
            wrapped(&mut rows, copy::GRANT_BODY, width, muted);
            rows.push(button_line(
                2,
                &[
                    (copy::GRANT, at(Stop::Grant), true, on(Stop::Grant), Tone::Plain),
                    (copy::CHECK_AGAIN, at(Stop::CheckAgain), true, on(Stop::CheckAgain), Tone::Plain),
                ],
            ));
        }

        // What it sets on the issues it brings in.
        if !d.exclude {
            rows.push(Row::blank());
            rows.push(Row::text(Line::from(Span::styled(
                format!("  {}", copy::ATTRS),
                Style::default().fg(palette().white).add_modifier(Modifier::BOLD),
            ))));
            let tri = |v: Option<bool>| match v {
                None => copy::PROJECT_DEFAULT,
                Some(true) => copy::YES,
                Some(false) => copy::NO,
            };
            let workflow = d.workflow.clone().unwrap_or_else(|| copy::PROJECT_DEFAULT.to_string());
            let attr_w = [copy::WORKFLOW, copy::REQUIRE_REVIEW, copy::ASSIGNED_ONLY]
                .iter()
                .map(|s| panel::display_width(s))
                .max()
                .unwrap_or(0)
                + 3;
            for (stop, title, value) in [
                (Stop::Workflow, copy::WORKFLOW, workflow),
                (Stop::Review, copy::REQUIRE_REVIEW, tri(d.require_review).to_string()),
                (Stop::Assigned, copy::ASSIGNED_ONLY, tri(d.assigned_only).to_string()),
            ] {
                let mut style = Style::default().fg(palette().gray);
                if on(stop) {
                    style = Style::default().fg(palette().white).add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
                }
                rows.push(Row {
                    action: at(stop),
                    focus: on(stop),
                    ..Row::text(Line::from(vec![
                        Span::raw("    "),
                        Span::styled(pad(title, attr_w), style),
                        Span::styled(value, fg),
                    ]))
                });
                if stop == Stop::Workflow && matches!(self.picker.as_ref().map(|p| p.target), Some(Target::Workflow)) {
                    self.picker_rows(&mut rows, 6, width);
                }
            }
        }
        if let Some(line) = b.creation_line() {
            rows.push(Row::blank());
            wrapped(&mut rows, &format!("  {line}"), width, muted);
        }

        // The preview.
        let rule = Style::default().fg(palette().muted);
        rows.push(Row::blank());
        rows.push(Row::text(Line::from(Span::styled("─".repeat(width), rule))));
        match (b.preview(), b.preview_lines()) {
            (_, Some(lines)) => {
                wrapped(&mut rows, &lines.headline, width, Style::default().fg(palette().white));
                let ref_w = lines.sample.iter().map(|s| panel::display_width(&s.0)).max().unwrap_or(0);
                for (reference, title, rules) in &lines.sample {
                    let rules_w = panel::display_width(rules);
                    let title_w = width.saturating_sub(2 + ref_w + 2 + rules_w + 2);
                    rows.push(Row::text(Line::from(vec![
                        Span::styled(format!("  {}  ", pad(reference, ref_w)), muted),
                        Span::styled(pad(&panel::truncate_right(title, title_w), title_w), fg),
                        Span::styled(format!("  {rules}"), muted),
                    ])));
                }
                let tail: Vec<String> = lines.more.into_iter().chain(lines.hidden).collect();
                if !tail.is_empty() {
                    wrapped(&mut rows, &format!("  {}", tail.join(" · ")), width, muted);
                }
                for broken in lines.broken {
                    wrapped(&mut rows, &format!("This rule {broken}."), width, Style::default().fg(palette().yellow));
                }
            }
            (Counts::Failed(e), _) => {
                wrapped(&mut rows, &format!("Couldn't preview: {e}"), width, Style::default().fg(palette().red))
            }
            _ => wrapped(&mut rows, copy::COUNTING, width, muted),
        }
        rows.push(Row::text(Line::from(Span::styled("─".repeat(width), rule))));

        // What's wrong, the buttons, the keys.
        if let Some(e) = b.error() {
            wrapped(&mut rows, &format!("✗ {e}"), width, Style::default().fg(palette().red));
        }
        let save = if b.saving() { copy::SAVING } else { copy::SAVE };
        rows.push(button_line(
            0,
            &[
                (copy::EDIT_AS_YAML, at(Stop::Yaml), true, on(Stop::Yaml), Tone::Plain),
                (copy::CANCEL, at(Stop::Cancel), !b.saving(), on(Stop::Cancel), Tone::Plain),
                (save, at(Stop::Save), !b.saving(), on(Stop::Save), Tone::Primary),
            ],
        ));
        wrapped(&mut rows, EDITOR_KEYS, width, muted);
        rows
    }

    /// A condition row (and its picker, when one is open on it), `indent`
    /// columns in.
    fn condition_rows(&self, rows: &mut Vec<Row>, path: RowPath, indent: usize, width: usize, stops: &[Stop]) {
        let b = &self.builder;
        let Some(row) = b.draft().row(path) else { return };
        let at = stops.iter().position(|s| *s == Stop::Row(path));
        let focused = at == Some(self.cursor);
        let cell = |col: Col, text: String, w: usize, color: Color| {
            let mut style = Style::default().fg(color);
            if focused && self.col == col {
                style = style.add_modifier(Modifier::REVERSED | Modifier::BOLD);
            } else if focused {
                style = style.add_modifier(Modifier::UNDERLINED);
            }
            let text = if w > 0 { pad(&panel::truncate_right(&text, w.saturating_sub(1)), w.saturating_sub(1)) } else { text };
            Span::styled(text, style)
        };
        let mut spans = vec![
            Span::raw(" ".repeat(indent)),
            cell(Col::Field, field_title(row.field).to_string(), FIELD_W, palette().foreground),
            Span::raw(" "),
            cell(Col::Op, op_title(row.op, row.field, b.backend()).to_string(), OP_W, palette().foreground),
            Span::raw(" "),
        ];
        if row.values.is_empty() {
            spans.push(cell(Col::Values, copy::PICK_VALUE.to_string(), 0, palette().muted));
        } else {
            let room = width.saturating_sub(indent + FIELD_W + OP_W + 2);
            let mut vals = Vec::new();
            for v in &row.values {
                let text = b.value_label(row.field, v);
                if let Some(c) = b.value_color(row.field, v).and_then(|c| hex(&c)) {
                    vals.push(Span::styled("● ", Style::default().fg(c)));
                }
                vals.push(cell(Col::Values, text, 0, palette().foreground));
                vals.push(Span::raw(", "));
            }
            vals.pop();
            let used: usize = vals.iter().map(|s| panel::display_width(&s.content)).sum();
            if used > room {
                let text: String = vals.iter().map(|s| s.content.to_string()).collect();
                spans.push(cell(Col::Values, panel::truncate_right(&text, room), 0, palette().foreground));
            } else {
                spans.extend(vals);
            }
        }
        rows.push(Row { action: at, focus: focused, ..Row::text(Line::from(spans)) });
        let picking = self.picker.as_ref().is_some_and(|p| match p.target {
            Target::Field(x) | Target::Op(x) | Target::Value(x) => x == path,
            Target::Workflow => false,
        });
        if picking {
            self.picker_rows(rows, indent + 2, width);
        }
    }

    /// The open picker: its query, then a window of its entries around the
    /// one selected.
    fn picker_rows(&self, rows: &mut Vec<Row>, indent: usize, width: usize) {
        let Some(p) = &self.picker else { return };
        let muted = Style::default().fg(palette().muted);
        let lead = " ".repeat(indent);
        let query = p.query.text();
        rows.push(Row::text(Line::from(vec![
            Span::raw(lead.clone()),
            Span::styled("/ ", muted),
            Span::styled(query, Style::default().fg(palette().foreground)),
            Span::styled("▏", Style::default().fg(palette().cyan)),
            Span::styled("  type to filter · ⏎ pick · esc close", muted),
        ])));
        let choices = self.picker_choices();
        if choices.is_empty() {
            rows.push(Row::text(Line::from(vec![Span::raw(lead), Span::styled("No matches.", muted)])));
            return;
        }
        let selected = p.selected.min(choices.len() - 1);
        let start = selected.saturating_sub(PICKER_SHOWN - 1).min(choices.len().saturating_sub(PICKER_SHOWN));
        let entry_w = width.saturating_sub(indent + 6);
        for (n, c) in choices.iter().enumerate().skip(start).take(PICKER_SHOWN) {
            let on = n == selected;
            let mut style = Style::default().fg(palette().foreground);
            if on {
                style = Style::default().fg(palette().white).bg(palette().selection).add_modifier(Modifier::BOLD);
            }
            let mut spans = vec![Span::raw(lead.clone()), Span::styled(if on { "▸ " } else { "  " }, Style::default().fg(palette().cyan))];
            if let Some(color) = c.color.as_deref().and_then(hex) {
                spans.push(Span::styled("● ", Style::default().fg(color)));
            }
            spans.push(Span::styled(pad(&panel::truncate_right(&c.label, entry_w), entry_w), style));
            spans.push(Span::styled(if c.checked { " ✓" } else { "  " }, Style::default().fg(palette().green)));
            rows.push(Row { focus: on, ..Row::text(Line::from(spans)) });
        }
        if choices.len() > PICKER_SHOWN {
            rows.push(Row::text(Line::from(vec![
                Span::raw(lead),
                Span::styled(format!("{} of {}", selected + 1, choices.len()), muted),
            ])));
        }
    }
}

/// The next (or previous) part of a condition row.
fn next_col(col: Col, forward: bool) -> Col {
    match (col, forward) {
        (Col::Field, true) => Col::Op,
        (Col::Op, true) => Col::Values,
        (Col::Values, true) => Col::Values,
        (Col::Field, false) => Col::Field,
        (Col::Op, false) => Col::Field,
        (Col::Values, false) => Col::Op,
    }
}

/// The stops ←/→ and space flip.
fn is_toggle(stop: Stop) -> bool {
    matches!(stop, Stop::Kind | Stop::On | Stop::Join | Stop::Group(_) | Stop::Review | Stop::Assigned)
}

/// The fields whose values are names a person can type (a label, a login).
fn takes_names(field: Field) -> bool {
    matches!(
        field,
        Field::Label | Field::Assignee | Field::Author | Field::Project | Field::Milestone | Field::Type | Field::Status
    )
}

/// A "+ condition" / "+ group" row.
fn add_row(indent: usize, text: &str, action: Option<usize>, focused: bool) -> Row {
    let mut style = Style::default().fg(palette().cyan);
    if focused {
        style = style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    }
    Row {
        action,
        focus: focused,
        ..Row::text(Line::from(vec![Span::raw(" ".repeat(indent)), Span::styled(text.to_string(), style)]))
    }
}

/// A label's `rrggbb` as a color.
fn hex(rgb: &str) -> Option<Color> {
    let rgb = rgb.trim_start_matches('#');
    if rgb.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(rgb, 16).ok()?;
    Some(crate::theme::to_color(shelbi_app::theme::Swatch::rgb(n)))
}
