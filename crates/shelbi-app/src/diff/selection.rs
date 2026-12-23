//! Which lines a selection is on, so it can be found again after the rows
//! change under it.
//!
//! A selection is two rows of the table. When something read in the background
//! lands (a changeset, comments, the pull request, an image) the table is built
//! again and those rows are other lines. [`Selection`] remembers what was
//! selected, and [`Selection::find`] says which rows that is now.
//!
//! What's left is what stays selected: a line that's gone from one end leaves
//! the rest, and once no line is left there's no selection. A line is followed
//! by diffing the file's old lines with its new ones, not by looking for its
//! text, so a brace that was deleted isn't mistaken for the next one down.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use similar::{capture_diff_slices_deadline, Algorithm, DiffTag};

use super::model::{Changeset, FileDiff, LineKind};
use super::rows::{Row, RowTable, ThreadPart};

/// How long matching one file's lines may take: the client's UI thread waits.
/// Past it, what isn't matched yet counts as changed.
const MATCH_DEADLINE: Duration = Duration::from_millis(250);

/// A line or a hunk's header, by index in its file.
type At = (u32, u32);

/// What was selected.
pub(super) struct Selection {
    /// The changeset the rows are of.
    changeset: Arc<Changeset>,
    /// The rows, as [`marks`] has them. Threads aside.
    rows: HashSet<Row>,
    /// The threads' rows, by the comment's id: a thread's index changes.
    threads: HashSet<(String, ThreadPart)>,
    /// Whether any row was a line.
    lines: bool,
}

/// The rows that stand for `row`, whichever way it's laid out: a split row is
/// its lines, a fold is the same header, and the notice where a preview will
/// go is the preview's first row.
fn marks(row: Row) -> [Option<Row>; 2] {
    match row {
        Row::Split { file, hunk, old, new } => [old, new].map(|line| line.map(|line| Row::Line { file, hunk, line })),
        Row::File { file, .. } => [Some(Row::File { file, folded: false }), None],
        Row::Hunk { file, hunk, .. } => [Some(Row::Hunk { file, hunk, folded: false }), None],
        Row::Notice { file, .. } => [Some(Row::Image { file, line: 0 }), None],
        Row::Line { .. } | Row::Image { .. } | Row::Pr { .. } => [Some(row), None],
        Row::Thread { .. } => [None, None],
    }
}

impl Selection {
    /// `rows` of `changeset`. `thread_id` is the id of the thread at an index.
    pub(super) fn new(changeset: &Arc<Changeset>, rows: &[Row], thread_id: impl Fn(u32) -> Option<String>) -> Self {
        let threads = rows.iter().filter_map(|row| match *row {
            Row::Thread { thread, part, .. } => Some((thread_id(thread)?, part)),
            _ => None,
        });
        Selection {
            changeset: changeset.clone(),
            threads: threads.collect(),
            lines: rows.iter().any(|row| matches!(row, Row::Line { .. } | Row::Split { .. })),
            rows: rows.iter().flat_map(|row| marks(*row)).flatten().collect(),
        }
    }

    /// The first and last rows of `table` that were selected, or `None` when
    /// what was has gone.
    pub(super) fn find(
        &self,
        changeset: &Arc<Changeset>,
        table: &RowTable,
        thread_id: impl Fn(u32) -> Option<String>,
    ) -> Option<(usize, usize)> {
        let was_thread = |row: Row| match row {
            Row::Thread { thread, part, .. } => thread_id(thread).is_some_and(|id| self.threads.contains(&(id, part))),
            _ => false,
        };
        if self.rows.is_empty() {
            return ends(table, was_thread);
        }

        let now = self.rows_in(changeset);
        let lines_of = |row: Row| match row {
            Row::Line { file, hunk, .. } => Some((file, hunk)),
            _ => None,
        };
        let hunks: HashSet<At> = now.iter().filter_map(|row| lines_of(*row)).collect();
        let files: HashSet<u32> = hunks.iter().map(|(file, _)| *file).collect();
        // Whether a row has a line that was selected, on it or folded into it.
        let has_line = |row: Row| match row {
            Row::File { file, folded: true } => files.contains(&file),
            Row::Hunk { file, hunk, folded: true } => hunks.contains(&(file, hunk)),
            Row::Line { .. } | Row::Split { .. } => marks(row).into_iter().flatten().any(|mark| now.contains(&mark)),
            _ => false,
        };
        // Headers alone aren't what was selected, if there were lines.
        if self.lines && !table.rows.iter().any(|row| has_line(*row)) {
            return None;
        }
        let was_selected =
            |row: Row| has_line(row) || marks(row).into_iter().flatten().any(|mark| now.contains(&mark));
        let (mut first, mut last) = ends(table, was_selected)?;

        // A thread can move to another line, so it never stretches a selection
        // to where it is now: it counts where it adjoins the rest.
        while first > 0 && was_thread(table.rows[first - 1]) {
            first -= 1;
        }
        while table.rows.get(last + 1).is_some_and(|row| was_thread(*row)) {
            last += 1;
        }
        Some((first, last))
    }

    /// The selected rows that `changeset` still has, by its own indexes.
    fn rows_in(&self, changeset: &Arc<Changeset>) -> HashSet<Row> {
        if Arc::ptr_eq(changeset, &self.changeset) {
            return self.rows.clone();
        }
        let mut files: HashMap<u32, Option<(u32, Matched)>> = HashMap::new();
        let mut now = HashSet::with_capacity(self.rows.len());
        for row in &self.rows {
            if let Row::Pr { .. } = row {
                now.insert(*row);
                continue;
            }
            let found = files.entry(row.file()).or_insert_with(|| {
                let was = self.changeset.files.get(row.file() as usize)?;
                let file = changeset.file_index(&was.path)?;
                Some((file as u32, Matched::new(was, &changeset.files[file])))
            });
            let Some((file, matched)) = found else { continue };
            let file = *file;
            now.extend(match *row {
                Row::Line { hunk, line, .. } => {
                    matched.lines.get(&(hunk, line)).map(|(hunk, line)| Row::Line { file, hunk: *hunk, line: *line })
                }
                Row::Hunk { hunk, .. } => {
                    matched.hunks.get(&hunk).map(|hunk| Row::Hunk { file, hunk: *hunk, folded: false })
                }
                Row::File { .. } => Some(Row::File { file, folded: false }),
                Row::Image { line, .. } => Some(Row::Image { file, line }),
                _ => None,
            });
        }
        now
    }
}

/// The first and last rows that `is`.
fn ends(table: &RowTable, is: impl Fn(Row) -> bool) -> Option<(usize, usize)> {
    let first = table.rows.iter().position(|row| is(*row))?;
    let last = table.rows.iter().rposition(|row| is(*row))?;
    Some((first, last))
}

/// Where a file's lines and hunks went.
struct Matched {
    /// (hunk, line) → (hunk, line).
    lines: HashMap<At, At>,
    /// A hunk → the one that starts with its lines. Of two hunks that became
    /// one, that's the first.
    hunks: HashMap<u32, u32>,
}

impl Matched {
    fn new(was: &FileDiff, now: &FileDiff) -> Self {
        // A deleted line isn't the same line as one that's there.
        fn flat(file: &FileDiff) -> (Vec<At>, Vec<(bool, &str)>) {
            let hunks = file.hunks.iter().enumerate();
            hunks
                .flat_map(|(h, hunk)| hunk.lines.iter().enumerate().map(move |(l, line)| (h, l, line)))
                .map(|(h, l, line)| ((h as u32, l as u32), (line.kind == LineKind::Deleted, line.text.as_str())))
                .unzip()
        }
        let ((was_at, was), (now_at, now)) = (flat(was), flat(now));
        let deadline = Some(Instant::now() + MATCH_DEADLINE);
        let mut lines = HashMap::new();
        let mut hunks = HashMap::new();
        let mut started = HashSet::new();
        for op in capture_diff_slices_deadline(Algorithm::Myers, &was, &now, deadline) {
            if op.tag() != DiffTag::Equal {
                continue;
            }
            for (from, to) in op.old_range().zip(op.new_range()) {
                let (from, to) = (was_at[from], now_at[to]);
                lines.insert(from, to);
                if started.insert(to.0) {
                    hunks.entry(from.0).or_insert(to.0);
                }
            }
        }
        Matched { lines, hunks }
    }
}
