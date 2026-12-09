//! Typed Markdown triggers: ContextStore's input rules
//! (`docs-contextstore-shortcuts`). Its editor (Milkdown, with the
//! CommonMark and GFM presets and a few rules of its own) turns Markdown
//! typed at the start of a line into the block it stands for as the space
//! after it lands (`## ` a heading, `> ` a quote, `[ ] ` a task, `|3x4| ` a
//! table), and closed inline delimiters into their formatting (`**bold**`).
//!
//! Here the source is the model, so most of these already read as the
//! block they stand for once typed: `## Hi` is a heading. What a rule adds
//! is the rest of ContextStore's behaviour:
//!
//! - **Rewrites** for the triggers that aren't Markdown as typed: `• ` and
//!   `[ ] ` become `- ` and `- [ ] `, `|3x4| ` a table, ```` ```lang ```` and
//!   a space a fenced block with the caret in it, `---` a rule with a new
//!   paragraph under it, and `## ` typed at the start of a heading (the
//!   `# Title` a new document starts with) that heading's new level.
//! - **One undo step** for the conversion that leaves the typed characters:
//!   each firing is two steps, the typed text written so it reads as typed
//!   (a backslash before its marker where Markdown would format it, `\## `),
//!   then the conversion. Undo takes the conversion back and the characters
//!   stay, as ProseMirror's input rules do.

use std::ops::Range;

use super::blocks::{Doc, RowKind};
use super::inline::MarkKind;

/// A rule that fired on a typed character.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Trigger {
    /// Offsets in the typed text (the text with the character in) a
    /// backslash goes before, so the typed characters read as typed: the
    /// undo step's text. Empty when they already do.
    pub escapes: Vec<usize>,
    /// The conversion, as edits of the typed text (sorted, disjoint). Empty
    /// when the typed text is already the Markdown it stands for.
    pub edits: Vec<(Range<usize>, String)>,
    /// The caret after the conversion, in the converted text. `None`: just
    /// after the typed character.
    pub caret: Option<usize>,
}

/// The tallest table `|CxR| ` makes, and the widest.
const MAX_ROWS: usize = 100;
const MAX_COLS: usize = 20;

/// The rule typing `c` at `at` fires, if any. `doc` is `text` laid out.
pub(super) fn find(doc: &Doc, text: &str, at: usize, c: char) -> Option<Trigger> {
    match c {
        ' ' | '-' => block(doc, text, at, c),
        '*' | '_' | '~' | '`' => inline(doc, text, at, c),
        _ => None,
    }
}

/// `text` with `c` at `at`.
fn typed(text: &str, at: usize, c: char) -> String {
    let mut t = String::with_capacity(text.len() + c.len_utf8());
    t.push_str(&text[..at]);
    t.push(c);
    t.push_str(&text[at..]);
    t
}

/// Where the line holding `at` ends (its `\n`, or the text's end).
fn line_end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |i| at + i)
}

/// What opening a block's room after a line ending at `end` needs, as
/// [`super::Editor`]'s Enter does: the text to put at `end` and how far
/// into it the caret goes (the empty line it opens).
fn open_after(text: &str, end: usize) -> (String, usize) {
    let next_blank = || {
        let start = end + 1;
        let stop = text[start..].find('\n').map_or(text.len(), |i| start + i);
        text[start..stop].trim().is_empty()
    };
    let suffix = if end >= text.len() || !next_blank() {
        "\n"
    } else {
        ""
    };
    (format!("\n\n{suffix}"), 2)
}

/// The blank line a block written up to `end` needs before the text under
/// it (none at the text's end or over a blank line).
fn gap_after(text: &str, end: usize) -> &'static str {
    if end >= text.len() {
        return "";
    }
    let start = end + 1;
    let stop = text[start..].find('\n').map_or(text.len(), |i| start + i);
    if start >= text.len() || text[start..stop].trim().is_empty() {
        ""
    } else {
        "\n"
    }
}

/// Whether the typed text lays out with the row starting at `at` as `want`.
fn reads_as(t: &str, at: usize, want: impl Fn(&RowKind) -> bool) -> bool {
    let doc = Doc::parse(t);
    let row = &doc.rows[doc.row_of(at)];
    row.lines.start <= at && want(&row.kind)
}

// ---- block triggers (at the start of a row) --------------------------------

fn block(doc: &Doc, text: &str, at: usize, c: char) -> Option<Trigger> {
    let r = doc.row_of(at);
    let row = &doc.rows[r];
    // What's typed so far may already read as a rule (`***`), an open fence
    // (```` ```rust ````) or a pipe line (`|3x4|`): those rows start at their
    // line's start.
    let cs = match row.kind {
        RowKind::Rule | RowKind::Raw => row.lines.start,
        RowKind::Fence { open: true } if !closed(doc, r) => row.lines.start,
        _ => row.content_start,
    };
    if at < cs || text[cs..at].contains('\n') {
        return None;
    }
    let typed_prefix = format!("{}{c}", &text[cs..at]);
    let t = typed(text, at, c);
    // The typed line's end in the typed text, and what follows the caret
    // on it.
    let end = line_end(&t, at + 1);
    let rest = &t[at + 1..end];
    match &row.kind {
        RowKind::Paragraph | RowKind::Empty | RowKind::Rule | RowKind::Raw => textblock(&t, cs, at, end, &typed_prefix, rest),
        RowKind::Fence { open: true } if !closed(doc, r) => textblock(&t, cs, at, end, &typed_prefix, rest),
        RowKind::Heading(_) => {
            // `## ` at the start of an ATX heading's text: that level.
            let level = hashes(&typed_prefix)?;
            let start = row.lines.start;
            if !text[start..cs].trim_start().starts_with('#') {
                return None;
            }
            let prefix = format!("{} ", "#".repeat(level));
            let caret = start + prefix.len();
            Some(Trigger {
                escapes: Vec::new(),
                edits: vec![(start..at + 1, prefix)],
                caret: Some(caret),
            })
        }
        RowKind::Item(item) if item.task.is_none() && cs == item.marker_end => {
            // `[ ] `, `[x] ` or `[] ` at the start of a list item: a task.
            match typed_prefix.as_str() {
                "[ ] " | "[x] " => reads_as(&t, row.lines.start, |k| {
                    matches!(k, RowKind::Item(i) if i.task.is_some())
                })
                .then(|| Trigger {
                    escapes: vec![cs],
                    edits: Vec::new(),
                    caret: None,
                }),
                "[] " => Some(Trigger {
                    escapes: Vec::new(),
                    edits: vec![(cs..at + 1, "[ ] ".into())],
                    caret: Some(cs + 4),
                }),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Whether the fence opening at row `r` has a closing one.
fn closed(doc: &Doc, r: usize) -> bool {
    let block = doc.rows[r].block;
    doc.rows[r + 1..]
        .iter()
        .any(|o| o.block == block && o.kind == RowKind::Fence { open: false })
}

/// `#` to `######` and a space: the level.
fn hashes(prefix: &str) -> Option<usize> {
    let marks = prefix.strip_suffix(' ')?;
    (!marks.is_empty() && marks.len() <= 6 && marks.bytes().all(|b| b == b'#')).then_some(marks.len())
}

/// A trigger typed at the start of a paragraph (or an empty row): `t` is
/// the typed text, `cs` where the row's text starts, `at` where the
/// character went, `end` the line's end.
fn textblock(t: &str, cs: usize, at: usize, end: usize, prefix: &str, rest: &str) -> Option<Trigger> {
    // Markdown as typed: its marker escaped is the undo step's text.
    let native = |escape: usize, want: &dyn Fn(&RowKind) -> bool| {
        reads_as(t, cs, want).then(|| Trigger {
            escapes: vec![escape],
            edits: Vec::new(),
            caret: None,
        })
    };
    if hashes(prefix).is_some() {
        return native(cs, &|k| matches!(k, RowKind::Heading(_)));
    }
    match prefix {
        "> " => return native(cs, &|k| *k == RowKind::Quote),
        "- " | "+ " | "* " => return native(cs, &|k| matches!(k, RowKind::Item(_))),
        "• " => {
            return Some(Trigger {
                escapes: Vec::new(),
                edits: vec![(cs..at + 1, "- ".into())],
                caret: Some(cs + 2),
            })
        }
        "[ ] " | "[] " | "[x] " => {
            let checked = prefix == "[x] ";
            let task = format!("- [{}] ", if checked { 'x' } else { ' ' });
            let caret = cs + task.len();
            return Some(Trigger {
                escapes: Vec::new(),
                edits: vec![(cs..at + 1, task)],
                caret: Some(caret),
            });
        }
        "---" | "*** " | "___ " if rest.trim().is_empty() => {
            let rule = prefix.trim_end();
            let (after, into) = open_after(t, end);
            let caret = cs + rule.len() + into;
            return Some(Trigger {
                escapes: vec![cs],
                edits: vec![(cs..end, format!("{rule}{after}"))],
                caret: Some(caret),
            });
        }
        _ => {}
    }
    // `1. `: an ordered list starting at that number.
    if let Some(number) = prefix.strip_suffix(". ") {
        if (1..=9).contains(&number.len()) && number.bytes().all(|b| b.is_ascii_digit()) {
            return native(cs + number.len(), &|k| matches!(k, RowKind::Item(_)));
        }
    }
    // ```` ```lang ```` and a space: a code block in that language, the
    // caret on its first line.
    if let Some(lang) = prefix.strip_prefix("```").and_then(|l| l.strip_suffix(' ')) {
        if lang.bytes().all(|b| b.is_ascii_graphic() && b != b'`') {
            let open = format!("```{lang}\n");
            let caret = cs + open.len();
            let block = format!("{open}{}\n```{}", rest.trim_start(), gap_after(t, end));
            return Some(Trigger {
                escapes: vec![cs],
                edits: vec![(cs..end, block)],
                caret: Some(caret),
            });
        }
    }
    // `|3x4| `: a table 3 columns wide, 4 rows tall (its header row one of
    // them, as Milkdown counts).
    table(t, cs, end, prefix, rest)
}

fn table(t: &str, cs: usize, end: usize, prefix: &str, rest: &str) -> Option<Trigger> {
    let size = prefix.strip_prefix('|')?.strip_suffix("| ")?;
    let (cols, rows) = size.split_once(['x', 'X'])?;
    if cols.is_empty() || rows.is_empty() || !(cols.bytes().chain(rows.bytes())).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let cols: usize = cols.parse().ok()?;
    let rows: usize = rows.parse::<usize>().ok()?.max(2);
    if cols == 0 || cols > MAX_COLS || rows > MAX_ROWS {
        return None;
    }
    let line = |cell: &str| format!("|{}", format!("{cell}|").repeat(cols));
    let mut md = line("  ");
    md.push('\n');
    md.push_str(&line(" --- "));
    for _ in 1..rows {
        md.push('\n');
        md.push_str(&line("  "));
    }
    let rest = rest.trim();
    if !rest.is_empty() {
        md.push_str("\n\n");
        md.push_str(rest);
    }
    md.push_str(gap_after(t, end));
    Some(Trigger {
        escapes: Vec::new(),
        edits: vec![(cs..end, md)],
        // In the first header cell, between its spaces.
        caret: Some(cs + 2),
    })
}

// ---- inline triggers (a closing delimiter) -----------------------------------

/// A closing `*`, `_`, `~` or `` ` `` that makes a mark: the typed text
/// already formats; its opening delimiter escaped is the undo step's text.
fn inline(doc: &Doc, text: &str, at: usize, c: char) -> Option<Trigger> {
    let t = typed(text, at, c);
    let after = Doc::parse(&t);
    let row = &after.rows[after.row_of(at)];
    let kinds = [MarkKind::Bold, MarkKind::Italic, MarkKind::Strike, MarkKind::Code];
    let mark = row
        .marks
        .iter()
        .find(|m| kinds.contains(&m.kind) && m.close.start <= at && m.close.end == at + 1)?;
    // Not new: the same mark was there before the character.
    let before = &doc.rows[doc.row_of(at)];
    if before
        .marks
        .iter()
        .any(|m| m.kind == mark.kind && m.open.start == mark.open.start)
    {
        return None;
    }
    Some(Trigger {
        escapes: mark.open.clone().collect(),
        edits: Vec::new(),
        caret: None,
    })
}
