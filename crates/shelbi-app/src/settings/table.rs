//! The Settings table's toolkit-free half: how a table is sorted, and the
//! small decisions its rows make that don't need a toolkit (which row the
//! keyboard moves to, which row a typed letter jumps to, how a long path
//! shortens, how many pills fit before a `+N`, how a cell's text becomes
//! one line).
//!
//! A sort is a view, never a write. A table starts in its default order
//! (the order its rows come in: shipped agents first, config order, ...).
//! Clicking a sortable heading cycles that column ascending, then
//! descending, then back to the default order ([`Sort::cycle`]). Sorting is
//! stable, and rows whose values tie keep their default order between
//! them, so a sorted table never shuffles rows the user can't tell apart.
//! Rows with no value in the sorted column (an empty cell, "None") sort
//! after the rest in both directions, so flipping the direction never puts
//! the blanks on top.
//!
//! The desktop's table component (`desktop/src/views/settings_ui/table.rs`)
//! draws over this; the TUI may adopt it later.

use std::borrow::Cow;
use std::cmp::Ordering;

/// A sortable column, named by the table that declares it (`"agent"`,
/// `"runner"`). Unique within its table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SortKey(pub &'static str);

/// Which way a sorted column runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SortDir {
    /// A to Z, smallest first.
    Asc,
    /// Z to A, largest first.
    Desc,
}

/// How a table is ordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Sort {
    /// The table's own order: the order its rows come in.
    #[default]
    Default,
    /// By one column's values.
    By { key: SortKey, dir: SortDir },
}

impl Sort {
    /// The sort after a click on column `key`'s heading: a column not yet
    /// sorted goes ascending, ascending goes descending, and descending goes
    /// back to the default order (a third click clears it).
    pub fn cycle(self, key: SortKey) -> Sort {
        match self {
            Sort::By { key: k, dir: SortDir::Asc } if k == key => Sort::By { key, dir: SortDir::Desc },
            Sort::By { key: k, dir: SortDir::Desc } if k == key => Sort::Default,
            _ => Sort::By { key, dir: SortDir::Asc },
        }
    }

    /// Which way column `key` is sorted, if it's the sorted column.
    pub fn dir(self, key: SortKey) -> Option<SortDir> {
        match self {
            Sort::By { key: k, dir } if k == key => Some(dir),
            _ => None,
        }
    }

    /// The sorted column, if any.
    pub fn key(self) -> Option<SortKey> {
        match self {
            Sort::By { key, .. } => Some(key),
            Sort::Default => None,
        }
    }
}

/// A cell's value as a sort compares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SortValue {
    /// Text, compared case-insensitively with runs of digits as numbers
    /// (`ws-2` before `ws-10`).
    Text(String),
    /// A count or a slot.
    Number(i64),
    /// Nothing in the cell: after every value, whichever the direction.
    Missing,
}

impl SortValue {
    /// `text`, or [`SortValue::Missing`] when it's blank.
    pub fn text(text: impl Into<String>) -> SortValue {
        let text = text.into();
        if text.trim().is_empty() {
            SortValue::Missing
        } else {
            SortValue::Text(text)
        }
    }

    /// Compare two present values (numbers before text when a column mixes
    /// them, which a well-formed column doesn't).
    fn cmp_present(&self, other: &SortValue) -> Ordering {
        match (self, other) {
            (SortValue::Number(a), SortValue::Number(b)) => a.cmp(b),
            (SortValue::Text(a), SortValue::Text(b)) => natural_cmp(a, b),
            (SortValue::Number(_), SortValue::Text(_)) => Ordering::Less,
            (SortValue::Text(_), SortValue::Number(_)) => Ordering::Greater,
            // Missing never reaches here (see `compare`).
            _ => Ordering::Equal,
        }
    }
}

impl From<&str> for SortValue {
    fn from(text: &str) -> Self {
        SortValue::text(text)
    }
}

impl From<String> for SortValue {
    fn from(text: String) -> Self {
        SortValue::text(text)
    }
}

impl From<i64> for SortValue {
    fn from(n: i64) -> Self {
        SortValue::Number(n)
    }
}

impl From<usize> for SortValue {
    fn from(n: usize) -> Self {
        SortValue::Number(i64::try_from(n).unwrap_or(i64::MAX))
    }
}

impl<T: Into<SortValue>> From<Option<T>> for SortValue {
    fn from(value: Option<T>) -> Self {
        value.map_or(SortValue::Missing, Into::into)
    }
}

/// `a` against `b` in direction `dir`, a missing value last either way.
fn compare(a: &SortValue, b: &SortValue, dir: SortDir) -> Ordering {
    match (a, b) {
        (SortValue::Missing, SortValue::Missing) => Ordering::Equal,
        (SortValue::Missing, _) => Ordering::Greater,
        (_, SortValue::Missing) => Ordering::Less,
        _ => match dir {
            SortDir::Asc => a.cmp_present(b),
            SortDir::Desc => b.cmp_present(a),
        },
    }
}

/// The order to show `rows` in under `sort`: their indices, the default
/// order being `0..rows.len()`. `value` reads a row's value in a column.
/// Stable, so rows that tie keep their default order.
pub fn order<T>(rows: &[T], sort: Sort, value: impl Fn(&T, SortKey) -> SortValue) -> Vec<usize> {
    let mut ix: Vec<usize> = (0..rows.len()).collect();
    let Sort::By { key, dir } = sort else {
        return ix;
    };
    let values: Vec<SortValue> = rows.iter().map(|row| value(row, key)).collect();
    ix.sort_by(|&a, &b| compare(&values[a], &values[b], dir));
    ix
}

/// `rows` in the order [`order`] gives.
pub fn sorted<T>(rows: Vec<T>, sort: Sort, value: impl Fn(&T, SortKey) -> SortValue) -> Vec<T> {
    let order = order(&rows, sort, value);
    let mut slots: Vec<Option<T>> = rows.into_iter().map(Some).collect();
    order.into_iter().filter_map(|i| slots[i].take()).collect()
}

/// `a` against `b`, ignoring case, with each run of ASCII digits compared
/// as a number. Text that ties ignoring case falls back to a plain compare,
/// so the order is total.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(p), Some(q)) if p.is_ascii_digit() && q.is_ascii_digit() => {
                let m = digits(&mut x);
                let n = digits(&mut y);
                // Leading zeros don't make a number bigger; a longer run
                // without them does.
                let (m, n) = (m.trim_start_matches('0'), n.trim_start_matches('0'));
                let by_value = m.len().cmp(&n.len()).then_with(|| m.cmp(n));
                if by_value != Ordering::Equal {
                    return by_value;
                }
            }
            (Some(p), Some(q)) => {
                let by_char = p.to_lowercase().cmp(q.to_lowercase());
                if by_char != Ordering::Equal {
                    return by_char;
                }
                x.next();
                y.next();
            }
        }
    }
}

fn digits(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
    let mut run = String::new();
    while let Some(c) = chars.peek().copied().filter(char::is_ascii_digit) {
        run.push(c);
        chars.next();
    }
    run
}

/// The keyboard's row after ↑ (`delta` -1) or ↓ (+1) from `current` in a
/// table of `len` rows: the first row when there is none yet, stopping at
/// either end. `None` for an empty table.
pub fn step(len: usize, current: Option<usize>, delta: isize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(match current {
        None => 0,
        Some(at) => (at as isize + delta).clamp(0, len as isize - 1) as usize,
    })
}

/// The row typing `letter` jumps to: the next row after `current` (wrapping
/// round) whose name starts with it, ignoring case. `None` when no row
/// does.
pub fn jump<S: AsRef<str>>(names: &[S], current: Option<usize>, letter: char) -> Option<usize> {
    let len = names.len();
    if len == 0 {
        return None;
    }
    let start = current.map_or(0, |at| at + 1);
    let wanted: String = letter.to_lowercase().collect();
    (0..len)
        .map(|i| (start + i) % len)
        .find(|&i| names[i].as_ref().trim_start().to_lowercase().starts_with(&wanted))
}

/// The ellipsis a shortened path keeps in place of the folders it drops.
pub const PATH_ELLIPSIS: &str = "…";

/// A path's shortenings, longest first, for a cell that shows the first
/// that fits: the whole path, then with more and more of its middle folders
/// replaced by `…`, down to the first segment and the last two
/// (`/Users/…/wt/charlie`, `~/…/wt/charlie`). A path of three segments or
/// fewer has only itself.
pub fn path_shortenings(path: &str) -> Vec<String> {
    let (root, rest) = match path.strip_prefix('/') {
        Some(rest) => ("/", rest),
        None => ("", path),
    };
    let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
    let mut out = vec![path.to_string()];
    if parts.len() <= 3 {
        return out;
    }
    let (first, tail) = (parts[0], &parts[parts.len() - 2..]);
    let middle = &parts[1..parts.len() - 2];
    // Drop middle folders from the left of the middle, one at a time, so
    // the folders nearest the end (the more telling ones) stay longest.
    for dropped in 1..=middle.len() {
        let kept = &middle[dropped..];
        let mut segments = vec![first, PATH_ELLIPSIS];
        segments.extend(kept);
        segments.extend(tail);
        out.push(format!("{root}{}", segments.join("/")));
    }
    out
}

/// `text` as one line, for a cell (or anything else drawn on a single
/// line): line breaks and runs of whitespace become one space, and the ends
/// are trimmed. A multi-line description (a YAML `|` or `>` block) reads as
/// its words in order, cut with "…" like any long line. Borrowed when the
/// text is already one line, the common case.
pub fn one_line(text: &str) -> Cow<'_, str> {
    let mut prev_space = true; // a leading space isn't one line either
    let clean = text.chars().all(|c| {
        let ok = if c == ' ' { !prev_space } else { !c.is_whitespace() };
        prev_space = c == ' ';
        ok
    }) && !text.ends_with(' ');
    if clean {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(text.split_whitespace().collect::<Vec<_>>().join(" "))
    }
}

/// How many of a row of items (pills, status glyphs) fit in `room`, `gap`
/// apart, leaving room for the `+N` item after them when some don't fit.
/// `widths` are the items' widths in order; `overflow(n)` is the width of
/// the `+n` item. Shows at least one item when there is one, even if it
/// overruns (the cell truncates it), so a cell is never just `+N`.
pub fn fit_count(widths: &[f32], gap: f32, room: f32, overflow: impl Fn(usize) -> f32) -> usize {
    let total: f32 = widths.iter().sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
    if total <= room + 0.5 {
        return widths.len();
    }
    let mut used = 0.0;
    let mut fits = 0;
    for (i, w) in widths.iter().enumerate() {
        let next = used + if i == 0 { 0.0 } else { gap } + w;
        let rest = widths.len() - (i + 1);
        let tail = if rest > 0 { gap + overflow(rest) } else { 0.0 };
        if next + tail > room + 0.5 {
            break;
        }
        used = next;
        fits = i + 1;
    }
    fits.max(1).min(widths.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAME: SortKey = SortKey("name");
    const SKILLS: SortKey = SortKey("skills");

    #[test]
    fn one_line_joins_lines_and_collapses_whitespace() {
        assert_eq!(one_line("line one\nline two"), "line one line two");
        assert_eq!(one_line("a\r\nb"), "a b");
        assert_eq!(one_line("A feature,\n  built\tand\u{2028}shipped.\n"), "A feature, built and shipped.");
        assert_eq!(one_line("  padded  "), "padded");
        assert_eq!(one_line("\n\n"), "");
        assert_eq!(one_line(""), "");
        assert!(!one_line("x\ny").contains(['\n', '\r']));
    }

    #[test]
    fn one_line_borrows_text_that_is_already_one_line() {
        assert!(matches!(one_line("Build and ship a feature."), Cow::Borrowed(_)));
        assert!(matches!(one_line("x"), Cow::Borrowed(_)));
        assert!(matches!(one_line("two  spaces"), Cow::Owned(_)));
        assert!(matches!(one_line(" lead"), Cow::Owned(_)));
        assert!(matches!(one_line("trail "), Cow::Owned(_)));
    }

    #[test]
    fn a_heading_cycles_ascending_descending_then_default() {
        let s = Sort::default();
        assert_eq!(s, Sort::Default);
        let s = s.cycle(NAME);
        assert_eq!(s, Sort::By { key: NAME, dir: SortDir::Asc });
        let s = s.cycle(NAME);
        assert_eq!(s, Sort::By { key: NAME, dir: SortDir::Desc });
        assert_eq!(s.cycle(NAME), Sort::Default);
    }

    #[test]
    fn another_heading_starts_its_own_column_ascending() {
        let s = Sort::default().cycle(NAME).cycle(NAME);
        assert_eq!(s.cycle(SKILLS), Sort::By { key: SKILLS, dir: SortDir::Asc });
        assert_eq!(s.dir(NAME), Some(SortDir::Desc));
        assert_eq!(s.dir(SKILLS), None);
        assert_eq!(s.key(), Some(NAME));
        assert_eq!(Sort::Default.key(), None);
    }

    /// (name, skills): the default order is this list's.
    fn agents() -> Vec<(&'static str, Option<usize>)> {
        vec![
            ("orchestrator", Some(0)),
            ("Developer", Some(3)),
            ("reviewer", Some(3)),
            ("architect", None),
            ("designer", Some(1)),
        ]
    }

    fn value(row: &(&'static str, Option<usize>), key: SortKey) -> SortValue {
        match key {
            NAME => row.0.into(),
            SKILLS => row.1.into(),
            _ => SortValue::Missing,
        }
    }

    fn names(rows: Vec<(&'static str, Option<usize>)>) -> Vec<&'static str> {
        rows.into_iter().map(|r| r.0).collect()
    }

    #[test]
    fn the_default_order_is_the_rows_own() {
        assert_eq!(order(&agents(), Sort::Default, value), vec![0, 1, 2, 3, 4]);
        assert_eq!(
            names(sorted(agents(), Sort::Default, value)),
            ["orchestrator", "Developer", "reviewer", "architect", "designer"]
        );
    }

    #[test]
    fn text_sorts_ignoring_case_both_ways() {
        let asc = Sort::By { key: NAME, dir: SortDir::Asc };
        assert_eq!(
            names(sorted(agents(), asc, value)),
            ["architect", "designer", "Developer", "orchestrator", "reviewer"]
        );
        let desc = Sort::By { key: NAME, dir: SortDir::Desc };
        assert_eq!(
            names(sorted(agents(), desc, value)),
            ["reviewer", "orchestrator", "Developer", "designer", "architect"]
        );
    }

    #[test]
    fn ties_keep_the_default_order_and_missing_values_sort_last() {
        // Developer and reviewer both have 3: Developer stays first, in
        // either direction. architect has none: last both ways.
        let asc = Sort::By { key: SKILLS, dir: SortDir::Asc };
        assert_eq!(
            names(sorted(agents(), asc, value)),
            ["orchestrator", "designer", "Developer", "reviewer", "architect"]
        );
        let desc = Sort::By { key: SKILLS, dir: SortDir::Desc };
        assert_eq!(
            names(sorted(agents(), desc, value)),
            ["Developer", "reviewer", "designer", "orchestrator", "architect"]
        );
    }

    #[test]
    fn clearing_the_sort_restores_the_default_order() {
        let rows = agents();
        let s = Sort::default().cycle(NAME).cycle(NAME).cycle(NAME);
        assert_eq!(order(&rows, s, value), vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn digits_compare_as_numbers() {
        let mut v = vec!["ws-10", "ws-2", "WS-1", "ws-02", "alpha"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["alpha", "WS-1", "ws-02", "ws-2", "ws-10"]);
        assert_eq!(natural_cmp("a", "A"), "a".cmp("A"), "a case-only tie is still ordered");
    }

    #[test]
    fn blank_text_is_missing() {
        assert_eq!(SortValue::text("  "), SortValue::Missing);
        assert_eq!(SortValue::from(None::<&str>), SortValue::Missing);
        assert_eq!(SortValue::from(4usize), SortValue::Number(4));
    }

    #[test]
    fn the_keyboard_steps_within_the_table() {
        assert_eq!(step(0, None, 1), None);
        assert_eq!(step(3, None, 1), Some(0), "focus enters on the first row");
        assert_eq!(step(3, None, -1), Some(0));
        assert_eq!(step(3, Some(0), 1), Some(1));
        assert_eq!(step(3, Some(2), 1), Some(2), "stops at the last row");
        assert_eq!(step(3, Some(0), -1), Some(0), "stops at the first row");
    }

    #[test]
    fn a_letter_jumps_to_the_next_row_starting_with_it() {
        let names = ["Developer", "designer", "orchestrator", "Reviewer"];
        assert_eq!(jump(&names, None, 'd'), Some(0));
        assert_eq!(jump(&names, Some(0), 'd'), Some(1), "the next match after the current row");
        assert_eq!(jump(&names, Some(1), 'D'), Some(0), "wraps round, ignoring case");
        assert_eq!(jump(&names, Some(1), 'r'), Some(3));
        assert_eq!(jump(&names, Some(1), 'z'), None);
        assert_eq!(jump::<&str>(&[], None, 'a'), None);
    }

    #[test]
    fn a_path_shortens_from_the_middle_keeping_the_first_and_last_two() {
        assert_eq!(
            path_shortenings("/Users/jlong/Workspaces/shelbi/wt/charlie"),
            [
                "/Users/jlong/Workspaces/shelbi/wt/charlie",
                "/Users/…/Workspaces/shelbi/wt/charlie",
                "/Users/…/shelbi/wt/charlie",
                "/Users/…/wt/charlie",
            ]
        );
        assert_eq!(path_shortenings("~/code/shelbi/wt/alpha").last().unwrap(), "~/…/wt/alpha");
        assert_eq!(path_shortenings("/srv/wt/alpha"), ["/srv/wt/alpha"], "three segments stay whole");
        assert_eq!(path_shortenings("relative/a/b/c"), ["relative/a/b/c", "relative/…/b/c"]);
    }

    #[test]
    fn pills_fit_before_an_overflow_pill() {
        let plus = |_n: usize| 24.0;
        // 40 + 4 + 40 + 4 + 40 = 128: all fit in 128.
        assert_eq!(fit_count(&[40.0, 40.0, 40.0], 4.0, 128.0, plus), 3);
        // In 100: two (84) leave no room for +1 (84 + 4 + 24 = 112); one
        // does (40 + 4 + 24 = 68).
        assert_eq!(fit_count(&[40.0, 40.0, 40.0], 4.0, 100.0, plus), 1);
        // In 120: two plus +1 is 112.
        assert_eq!(fit_count(&[40.0, 40.0, 40.0], 4.0, 120.0, plus), 2);
        // Never only +N: one item shows even when it overruns.
        assert_eq!(fit_count(&[200.0, 40.0], 4.0, 100.0, plus), 1);
        assert_eq!(fit_count(&[], 4.0, 100.0, plus), 0);
    }
}
