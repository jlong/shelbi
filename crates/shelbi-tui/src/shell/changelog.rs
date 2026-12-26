//! The Changelog page: the project's record of what has shipped, as an
//! old-style blog. It takes the sidebar's Changelog row (Activity is
//! palette-only now) and draws the shared [`ChangelogModel`].
//!
//! Entries run one after another, newest first, in a centered reading
//! column. Wherever one of the project's releases (its `releases:` tag glob)
//! falls between entries, a version header: a rule, then the release's name
//! on a cyan-tinted tag with its point to the left (`◀ v0.16.0 `) and its
//! date spelled out, muted (several in one gap stack under one rule; one
//! newer than every entry heads the list, one older than them all shows
//! nothing). The rows are [`ChangelogModel::rows`], so row `k` is the
//! strip's slot `k`.
//!
//! Down the page's left edge, the timeline strip ([`strip`]): a minimap of
//! every match (not only the shown pages), a tick a row, a release's in cyan
//! with its name beside it, the entry at the top of the view's loud. It
//! slides with the reader so its last tick reaches the bottom as the last
//! entry's top comes into view; under the pointer the ticks grow toward it,
//! a label names the nearest entry, a click brings a tick's entry (or a
//! release's header) to the top of the view, loading pages as it must, and
//! the wheel over its column scrolls the strip. The strip takes the left
//! margin, moving the column over only as much as it must; under
//! [`strip::MIN_WIDTH`] columns it hides and the headers stay.
//!
//! Each entry is
//! the title in bold with the date at the right, a rule, the
//! description through the TUI's markdown renderer
//! ([`crate::markdown::render_note`], each image as an `[image: alt]`
//! placeholder, or, where the terminal speaks the kitty graphics protocol,
//! the picture itself under its caption: [`crate::kitty`]), the entry's files and
//! the videos its description shows under an "Attachments" label (`⎘` a file,
//! its name and size, opened with the system opener, or shown in its folder
//! when it's a program: [`shelbi_app::changelog_files`]), and the entry's links
//! as a row of chips (`⧉` an issue, opened in Shelbi; `↗` a PR or URL, opened
//! in the browser). Over them, the title row: "Changelog", the match count, and
//! the sidebar's half-block search box.
//!
//! Keys: `j` / `k` and the arrows scroll, Page Up / Page Down (Space,
//! Ctrl+D / Ctrl+U) by the page, `n` / `p` (or `]` / `[`) jump to the
//! next or previous entry (never a header alone: an entry comes in with the
//! headers over it, [`entry_starts`]), `g` / `G` (Home / End) to the newest
//! or oldest.
//! Tab / Shift+Tab step through the attachments and links, Enter opens the
//! focused one
//! or, with none, folds or unfolds the entry. `/` searches as you type;
//! Enter keeps the query, Esc clears it. The wheel scrolls, a click on a
//! title folds its entry, a click on a chip follows it, and the strip's
//! column takes its own clicks and wheel. Older entries load
//! as the reader nears the end ([`ChangelogModel::load_more`]).
//!
//! The focused entry's title and the focused link wear the half-block
//! selection pill; what's under the pointer, the quieter hover one.
//!
//! [`Doc`] lays the entries out for a width (cached until they, the query
//! or the folds change); drawing and the mouse both read it.

use std::collections::HashSet;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use shelbi_app::changelog::{
    entry_slot, entry_starts, is_video, release_date, strip_target, ChangelogAttachment, ChangelogData,
    ChangelogEntryView, ChangelogLink, ChangelogModel, LinkKind, LinkTarget, StripSlot,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::kitty::{Figure, Figures, Graphics, Placement};
use crate::shell::changelog_storage::{EditorLine, StorageEditor};
use shelbi_app::changelog_files::{short_name, Opening};
use shelbi_app::changelog_storage::{StorageDone, StorageWork, SETUP_BODY, SETUP_TITLE};
use crate::panel::{padded_label, truncate_right};
use crate::sidebar::{BLEED_ABOVE, BLEED_BELOW};
use crate::theme::palette;

/// The page's title.
const TITLE: &str = "Changelog";
/// The search box's leading glyph and label (the sidebar's).
const SEARCH_GLYPH: &str = " 🔍 ";
const PLACEHOLDER: &str = "Search";
/// The search box's key hint, at its right while it's empty.
const SEARCH_KEY: &str = "/";
/// The clear button at the search box's right, once it has text.
const CLEAR: &str = "×";
/// The empty state, and how to add an entry.
const EMPTY: &str = "No changelog entries yet. Shipped work shows up here.";
const EMPTY_HINT: &str = "Add one with: shelbi changelog add --title \"…\"";
/// Blank rows between one entry's end (its chips, or its body) and the
/// next entry's top bleed row: they don't belong to either entry.
const ENTRY_GAP: usize = 1;
/// The widest the reading column gets: a blog's measure, not the terminal's.
const MAX_MEASURE: u16 = 100;
/// The search box's widest.
const SEARCH_MAX: u16 = 34;
/// A version header's tag: its point, left of the release's name on the
/// tag's tint.
const TAG_POINT: &str = "◀";
/// Columns between a version tag and its date.
const TAG_DATE_GAP: u16 = 2;
/// A row's height in lines, for the strip's progress, where its page
/// isn't laid out and none of its kind is yet.
const ENTRY_LINES_GUESS: f32 = 8.0;
const VERSION_LINES_GUESS: f32 = 4.0;
/// Rows the header takes: the search box's two caps around the title row.
const HEADER_ROWS: u16 = 3;
/// The key hints along the bottom show from this height up.
const HINTS_MIN_HEIGHT: u16 = 14;
const HINTS: &str =
    "j/k scroll · n/p entry · g/G ends · / search · Tab links · ↵ open";
/// Lines one wheel notch scrolls.
const WHEEL_LINES: usize = 3;
/// How near the end (in screens) the next page of entries loads.
const LOAD_AHEAD_SCREENS: usize = 1;

/// The label over an entry's files.
const ATTACHMENTS: &str = "Attachments";
/// An attachment's chip glyph.
const FILE_GLYPH: &str = "⎘";

/// What a chip stands for. A chip's index runs over the entry's links, then
/// its attachments: `links.len() + i` is attachment `i`.
#[derive(Debug, Clone, Copy)]
enum Item<'a> {
    Link(&'a ChangelogLink),
    File(&'a ChangelogAttachment),
}

/// Chip `ix` of `entry`, when there is one.
fn item(entry: &ChangelogEntryView, ix: usize) -> Option<Item<'_>> {
    match entry.links.get(ix) {
        Some(link) => Some(Item::Link(link)),
        None => entry.attachments.get(ix - entry.links.len()).map(Item::File),
    }
}

/// Whether chip `ix` of `entry` goes anywhere: a link that resolves, a file
/// this machine can read (not a remote window's).
fn item_followable(entry: &ChangelogEntryView, ix: usize) -> bool {
    match item(entry, ix) {
        Some(Item::Link(link)) => followable(link),
        Some(Item::File(_)) => entry.dir.is_some(),
        None => false,
    }
}

/// A chip's glyph for its kind.
fn glyph(kind: LinkKind) -> &'static str {
    match kind {
        LinkKind::Issue => "⧉",
        LinkKind::Pr | LinkKind::Url => "↗",
    }
}

/// Whether a link goes anywhere (a PR number with no known repository
/// doesn't, and isn't focusable).
fn followable(link: &ChangelogLink) -> bool {
    link.target != LinkTarget::Unresolved
}

/// A clickable line of the set-up screen: its row, its item, and its
/// buttons (`x`, `w`, item).
type SetupHit = (u16, Option<usize>, Vec<(u16, u16, usize)>);

/// What a key or click asks of the shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Stay,
    /// Open this Shelbi issue's detail.
    OpenIssue(String),
    /// Open this URL in the browser.
    OpenUrl(String),
    /// Open this file, or show where it is (an attachment).
    OpenFile(Opening),
    /// Say this on the status line: why an attachment didn't open.
    Say(String),
    /// The set-up screen has work for the hub
    /// ([`ChangelogPage::take_storage_work`]).
    StorageWork,
}

/// Something the pointer can be over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hit {
    /// An entry's title row: its position among the shown entries.
    Title(usize),
    /// A chip: the entry's position and the link's index in its links.
    Link(usize, usize),
    Search,
    Clear,
}

/// One chip, placed on its row: `x` is the column of its pill's left
/// edge, relative to the reading column's left minus one (so a chip's
/// glyph lines up with the text above it).
#[derive(Debug, Clone)]
struct Chip {
    link: usize,
    x: u16,
    width: u16,
    /// The label as it fits.
    label: String,
}

/// One entry laid out: where its rows land in the document.
#[derive(Debug, Clone)]
struct EntryRows {
    /// The gap row over the title (the pill's top bleed).
    top: usize,
    /// The description, wrapped to the measure; empty when folded.
    body: Vec<Line<'static>>,
    /// The description's images drawn as pictures, by their line in `body`.
    figures: Vec<Figure>,
    /// The "Attachments" label's document line, when the entry lists files.
    attachments: Option<usize>,
    /// Each chip row's document line and its chips.
    chips: Vec<(usize, Vec<Chip>)>,
    /// One past its last row.
    end: usize,
}

impl EntryRows {
    fn title(&self) -> usize {
        self.top + 1
    }
    fn rule(&self) -> usize {
        self.top + 2
    }
    fn body_top(&self) -> usize {
        self.top + 3
    }
}

/// A version header laid out: where a release falls between entries.
#[derive(Debug, Clone)]
struct VersionRows {
    /// Its rule's document line; none on a header stacked under another
    /// (several releases in one gap share the first one's rule).
    rule: Option<usize>,
    /// The tag's line: the release's name, then its date.
    tag: usize,
    /// The release's name and its day spelled out (`November 10, 2026`).
    label: String,
    date: String,
}

/// Where one of the list's rows ([`ChangelogModel::rows`]: an entry or a
/// version header, row `k` being the strip's slot `k`) lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RowSpan {
    /// Its first line: a header's rule (or its tag, stacked), an entry's
    /// top bleed row.
    top: usize,
    /// One past its last line.
    end: usize,
}

/// The shown entries laid out for one measure.
#[derive(Debug, Clone, Default)]
struct Doc {
    width: u16,
    generation: u64,
    /// Each row's lines, by row (the strip's slot).
    rows: Vec<RowSpan>,
    /// The shown entries, by their position among the matches.
    entries: Vec<EntryRows>,
    /// The version headers, top to bottom.
    versions: Vec<VersionRows>,
    /// Where each entry's run starts (the first version header over it,
    /// else its top): `n` / `p` bring an entry in with its headers.
    starts: Vec<usize>,
    /// Each entry's row.
    entry_rows: Vec<usize>,
    /// The "Loading older entries…" row, when more are past the shown pages.
    more: Option<usize>,
    /// Why the releases couldn't be read, on the document's first line.
    releases_error: Option<String>,
    height: usize,
}

impl Doc {
    fn build(
        slots: &[StripSlot<'_>],
        releases_error: Option<&str>,
        collapsed: &HashSet<String>,
        has_more: bool,
        width: u16,
        generation: u64,
        graphics: Option<Graphics>,
    ) -> Doc {
        // The releases' error, and a blank under it.
        let mut y = if releases_error.is_some() { 2 } else { 0 };
        let mut rows = Vec::with_capacity(slots.len());
        let mut spans = Vec::with_capacity(slots.len());
        let mut versions = Vec::new();
        for (k, slot) in slots.iter().enumerate() {
            let after_entry = k > 0 && matches!(slots[k - 1], StripSlot::Entry { .. });
            let e = match slot {
                StripSlot::Release(release) => {
                    // A gap after an entry, then the rule and a blank; a
                    // header stacked under another goes on the next line.
                    if after_entry {
                        y += ENTRY_GAP;
                    }
                    let top = y;
                    let stacked = k > 0 && matches!(slots[k - 1], StripSlot::Release(_));
                    let rule = if stacked {
                        None
                    } else {
                        y += 2;
                        Some(top)
                    };
                    versions.push(VersionRows {
                        rule,
                        tag: y,
                        label: release.label.clone(),
                        date: release_date(release),
                    });
                    y += 1;
                    spans.push(RowSpan { top, end: y });
                    continue;
                }
                StripSlot::Entry { entry, .. } => *entry,
            };
            // Blank rows between one entry's end and the next's bleed row
            // (under a version header, its tag's own blank line is enough).
            if after_entry {
                y += ENTRY_GAP;
            }
            let top = y;
            let folded = collapsed.contains(&e.id);
            let mut body = Vec::new();
            let mut figures = Vec::new();
            let mut chips = Vec::new();
            let mut attachments = None;
            y = top + 3;
            if !folded {
                (body, figures) = description_lines(e, width as usize, graphics);
                y += body.len();
                // The files, one chip a row under their label: a video the
                // description shows too, which only opens from here.
                let files: Vec<(usize, &ChangelogAttachment)> = e
                    .attachments
                    .iter()
                    .enumerate()
                    .filter(|(_, a)| a.listed || is_video(&a.path))
                    .map(|(i, a)| (e.links.len() + i, a))
                    .collect();
                if !files.is_empty() {
                    if !body.is_empty() {
                        y += 1;
                    }
                    attachments = Some(y);
                    y += 1;
                    for (ix, file) in files {
                        y += 1;
                        chips.push((y, vec![file_chip(ix, file, width)]));
                        y += 1;
                    }
                }
                let links: Vec<(usize, &ChangelogLink)> = e.links.iter().enumerate().collect();
                if !links.is_empty() {
                    // A blank over each chip row for its pill's top bleed,
                    // one under the last for the bottom.
                    for row in chip_rows(&links, width) {
                        y += 1;
                        chips.push((y, row));
                        y += 1;
                    }
                } else if !body.is_empty() && attachments.is_none() {
                    y += 1;
                }
            }
            spans.push(RowSpan { top, end: y });
            rows.push(EntryRows {
                top,
                body,
                figures,
                attachments,
                chips,
                end: y,
            });
        }
        let more = has_more.then(|| {
            // As far under the last entry as the next one would sit.
            if !rows.is_empty() {
                y += ENTRY_GAP;
            }
            y += 1;
            y - 1
        });
        let starts = entry_starts(slots).into_iter().map(|k| spans[k].top).collect();
        let entry_rows = (0..slots.len()).filter(|&k| matches!(slots[k], StripSlot::Entry { .. })).collect();
        Doc {
            width,
            generation,
            rows: spans,
            entries: rows,
            versions,
            starts,
            entry_rows,
            more,
            releases_error: releases_error.map(str::to_string),
            height: y,
        }
    }

    /// The entry whose rows hold document line `line` (or the last one
    /// starting at or before it; the first, above them all, as under a
    /// version header heading the list).
    fn entry_at(&self, line: usize) -> Option<usize> {
        if self.entries.is_empty() {
            return None;
        }
        Some(self.entries.partition_point(|e| e.top <= line).saturating_sub(1))
    }

    /// The row holding document line `line` (or the last one starting at
    /// or before it; the first above them all).
    fn row_at(&self, line: usize) -> Option<usize> {
        if self.rows.is_empty() {
            return None;
        }
        Some(self.rows.partition_point(|r| r.top <= line).saturating_sub(1))
    }
}

/// An entry's description as lines for the measure: the markdown
/// renderer's, blank lines at either end dropped, unstyled text in the
/// body color. With `graphics`, its drawable images are figures (the
/// pictures' rows, and where they go); else placeholders.
fn description_lines(entry: &ChangelogEntryView, width: usize, graphics: Option<Graphics>) -> (Vec<Line<'static>>, Vec<Figure>) {
    let trimmed = entry.description.trim_matches('\n').trim_end();
    if trimmed.trim().is_empty() {
        return (Vec::new(), Vec::new());
    }
    let resolve = |url: &str| entry.image_source(url);
    let figures = graphics.map(|gfx| Figures { gfx, resolve: &resolve });
    let (lines, figures) = crate::markdown::render_note_figures(trimmed, width, figures.as_ref());
    let lines = lines
        .into_iter()
        .map(|mut line| {
            for span in &mut line.spans {
                if span.style.fg.is_none() {
                    span.style = span.style.fg(palette().foreground);
                }
            }
            line
        })
        .collect();
    (lines, figures)
}

/// An attachment's chip, on a row of its own: its name and size, the name's
/// middle cut to fit.
fn file_chip(ix: usize, file: &ChangelogAttachment, width: u16) -> Chip {
    let room = (width as usize + 2).saturating_sub(4).max(1);
    let size = format!("  {}", file.size_label());
    let name = short_name(&file.name, room.saturating_sub(size.width()).max(1), |c| c.width().unwrap_or(0));
    let label = truncate_right(&format!("{name}{size}"), room);
    Chip {
        link: ix,
        x: 0,
        width: (label.width() + 4) as u16,
        label,
    }
}

/// Flow `links` into rows of chips across `width`: each chip's pill is
/// one cell of padding, its glyph, a space, its label, one of padding;
/// one blank between pills.
fn chip_rows(links: &[(usize, &ChangelogLink)], width: u16) -> Vec<Vec<Chip>> {
    let room = width as usize + 2;
    let mut rows: Vec<Vec<Chip>> = Vec::new();
    let mut row: Vec<Chip> = Vec::new();
    let mut x = 0usize;
    for (ix, link) in links {
        // The most a label can take on a row of its own.
        let label = truncate_right(&link.label, room.saturating_sub(4).max(1));
        let w = label.width() + 4;
        let at = if row.is_empty() { 0 } else { x + 1 };
        if !row.is_empty() && at + w > room {
            rows.push(std::mem::take(&mut row));
            x = 0;
        }
        let at = if row.is_empty() { 0 } else { x + 1 };
        row.push(Chip {
            link: *ix,
            x: at as u16,
            width: w as u16,
            label,
        });
        x = at + w;
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
}

/// Where everything sits for one area: the header, the document's
/// viewport, the hints.
#[derive(Debug, Clone, Copy, Default)]
struct Plan {
    /// The reading column (left edge and measure).
    column: Rect,
    title_y: u16,
    search: Option<Rect>,
    viewport: Rect,
    hints: Option<Rect>,
    /// The timeline strip's column, at the page's left edge beside the
    /// viewport: none on a screen under [`strip::MIN_WIDTH`].
    strip: Option<Rect>,
}

/// The page's plan for `area`, with a timeline strip `strip_w` wide when
/// the screen has room for one.
fn plan(area: Rect, strip_w: u16) -> Plan {
    let mut measure = area.width.saturating_sub(4).min(MAX_MEASURE);
    let mut x = area.x + (area.width - measure) / 2;
    // The strip takes the left margin first; where the margin is narrower
    // than the strip, the column moves over (and narrows) only as much as
    // it must. The pills reach one column left of the text.
    let strip_w = (area.width >= strip::MIN_WIDTH).then_some(strip_w);
    if let Some(w) = strip_w {
        let need = w + 1;
        let margin = x - area.x;
        if margin < need {
            let short = (need - margin).min(measure.saturating_sub(1));
            x += short;
            measure -= short;
        }
    }
    let column = Rect {
        x,
        y: area.y,
        width: measure,
        height: area.height,
    };
    let hints = (area.height >= HINTS_MIN_HEIGHT).then(|| Rect {
        x,
        y: area.bottom() - 1,
        width: measure,
        height: 1,
    });
    let top = area.y + HEADER_ROWS.min(area.height);
    let bottom = hints.map_or(area.bottom(), |h| h.y.saturating_sub(1));
    let viewport = Rect {
        x,
        y: top,
        width: measure,
        height: bottom.saturating_sub(top),
    };
    let search_w = SEARCH_MAX.min(measure / 2);
    let search = (area.height >= HEADER_ROWS && search_w >= 12).then(|| Rect {
        x: column.right() + 1 - search_w,
        y: area.y,
        width: search_w,
        height: 3,
    });
    let strip = strip_w.map(|w| Rect {
        x: area.x,
        y: viewport.y,
        width: w,
        height: viewport.height,
    });
    Plan {
        column,
        title_y: area.y + 1.min(area.height.saturating_sub(1)),
        search,
        viewport,
        hints,
        strip,
    }
}

/// The Changelog page's state: the shared model, which entries are
/// folded, the focused entry and link, the scroll, and the search.
pub struct ChangelogPage {
    model: ChangelogModel,
    /// Folded entries, by id (kept across refreshes).
    collapsed: HashSet<String>,
    /// The focused entry, by id (kept across refreshes).
    selected: Option<String>,
    /// The focused link: an index into the focused entry's links.
    link: Option<usize>,
    /// Document lines scrolled past.
    scroll: usize,
    /// Whether the search has the keys.
    searching: bool,
    hover: Option<Hit>,
    /// Bumped whenever the laid-out document would change.
    generation: u64,
    doc: Doc,
    last_area: Rect,
    /// An entry to bring into view (the palette's Changelog result) once
    /// it's read and the page has been laid out.
    reveal: Option<String>,
    /// The terminal's kitty graphics, when it draws images.
    graphics: Option<Graphics>,
    /// Where the last frame drew pictures, for the shell to put them up.
    placements: Vec<Placement>,
    /// The timeline strip's state under the pointer.
    strip: strip::Strip,
    /// Where the strip last drew (none while it's hidden).
    strip_frame: Option<strip::Frame>,
    /// The row a strip click brought up, the current one until the reader
    /// moves on (the end of the list can't scroll a late row to the top).
    picked: Option<usize>,
    /// The set-up screen, while the project has no changelog yet.
    setup: Option<StorageEditor>,
    /// Where the set-up screen last drew its clickable lines: the row, the
    /// line's item and its buttons (`x`, `w`, item).
    setup_hits: Vec<SetupHit>,
}

impl Default for ChangelogPage {
    fn default() -> Self {
        Self::new()
    }
}

impl ChangelogPage {
    pub fn new() -> Self {
        ChangelogPage {
            model: ChangelogModel::new(),
            collapsed: HashSet::new(),
            selected: None,
            link: None,
            scroll: 0,
            searching: false,
            hover: None,
            generation: 1,
            doc: Doc::default(),
            last_area: Rect::default(),
            reveal: None,
            graphics: None,
            placements: Vec::new(),
            strip: strip::Strip::default(),
            strip_frame: None,
            picked: None,
            setup: None,
            setup_hits: Vec::new(),
        }
    }

    /// Draw images (with the terminal's `graphics`) or their placeholders
    /// (`None`). Lays out again when it changes.
    pub fn set_graphics(&mut self, graphics: Option<Graphics>) {
        if self.graphics != graphics {
            self.graphics = graphics;
            self.generation += 1;
        }
    }

    /// Lay out again: an image couldn't be decoded, so it falls back to
    /// its placeholder.
    pub fn relayout_images(&mut self) {
        self.generation += 1;
    }

    /// Where the last frame drew pictures.
    pub fn take_placements(&mut self) -> Vec<Placement> {
        std::mem::take(&mut self.placements)
    }

    #[cfg(test)]
    pub fn model(&self) -> &ChangelogModel {
        &self.model
    }

    /// Whether the search has the keys.
    #[cfg(test)]
    pub fn searching(&self) -> bool {
        self.searching
    }

    /// The focused entry's id.
    #[cfg(test)]
    pub fn selected_entry(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// Document lines scrolled past.
    #[cfg(test)]
    pub fn scroll(&self) -> usize {
        self.scroll
    }

    /// Every entry of the last read, newest first (the palette searches
    /// them).
    pub fn entries(&self) -> Vec<ChangelogEntryView> {
        self.model.data().map(|d| d.entries.clone()).unwrap_or_default()
    }

    /// Show entry `id` (the palette's Changelog result): the search cleared,
    /// the entry unfolded, focused and at the top of the screen. Waits for
    /// the read, and for the first layout, if the page has neither yet.
    pub fn reveal(&mut self, id: &str) {
        self.searching = false;
        self.set_query("");
        self.collapsed.remove(id);
        self.reveal = Some(id.to_string());
        self.apply_reveal();
    }

    fn apply_reveal(&mut self) {
        let Some(id) = self.reveal.clone() else {
            return;
        };
        if self.model.entry(&id).is_none() {
            return;
        }
        while self.position_of(&id).is_none() && self.model.has_more() {
            self.model.load_more();
        }
        self.relayout_now();
        if let Some(ix) = self.position_of(&id) {
            self.jump_to(ix);
        }
        // Laid out for a real screen: done (else the first draw does it).
        if self.last_area.height > 0 {
            self.reveal = None;
        }
    }

    /// Take a fresh read. Reading in place stays in place: when the reader
    /// has scrolled, the entry at the top of the screen stays there as new
    /// ones land above it.
    pub fn set_data(&mut self, data: ChangelogData) {
        // No changelog yet: the set-up screen (kept across reads, so a
        // draft survives them); set up, it goes.
        if data.not_set_up {
            self.setup.get_or_insert_with(|| StorageEditor::new(true));
        } else {
            self.setup = None;
        }
        let anchor = (self.scroll > 0)
            .then(|| self.anchor())
            .flatten();
        self.model.set_data(data);
        self.picked = None;
        self.relayout_now();
        if let Some((id, offset)) = anchor {
            if let Some(ix) = self.position_of(&id) {
                self.scroll = self.doc.entries[ix].top + offset;
            }
        }
        self.keep_selection();
        self.apply_reveal();
    }

    /// The set-up screen, while it shows.
    #[cfg(test)]
    pub(crate) fn setup(&self) -> Option<&StorageEditor> {
        self.setup.as_ref()
    }

    /// The set-up screen's work for the hub.
    pub(crate) fn take_storage_work(&mut self) -> Vec<StorageWork> {
        self.setup.as_mut().map(StorageEditor::take_work).unwrap_or_default()
    }

    /// Whether the set-up screen has work for the hub.
    pub(crate) fn storage_work_due(&self) -> bool {
        self.setup.as_ref().is_some_and(StorageEditor::work_due)
    }

    /// A piece of the set-up screen's work landed. Returns whether the
    /// changelog is now set up (the shell reads it again).
    pub(crate) fn storage_done(&mut self, done: StorageDone) -> bool {
        self.setup.as_mut().is_some_and(|e| e.done(done))
    }

    /// A key on the set-up screen.
    fn setup_key(&mut self, k: KeyEvent) -> Step {
        let Some(editor) = self.setup.as_mut() else {
            return Step::Stay;
        };
        if k.code == KeyCode::Char('r') && k.modifiers.is_empty() && !editor.typing() {
            editor.reload();
        } else {
            editor.key(k);
        }
        self.storage_step()
    }

    fn storage_step(&self) -> Step {
        if self.storage_work_due() {
            Step::StorageWork
        } else {
            Step::Stay
        }
    }

    /// The set-up screen over the page's body: its title and lines in the
    /// column.
    fn render_setup(&mut self, buf: &mut Buffer, plan: &Plan) {
        self.setup_hits.clear();
        let Some(editor) = self.setup.as_ref() else { return };
        let col = plan.column;
        let width = col.width as usize;
        let muted = Style::default().fg(palette().muted);
        let title = Style::default().fg(palette().white).add_modifier(Modifier::BOLD);
        let mut lines: Vec<EditorLine> = vec![EditorLine {
            line: Line::from(Span::styled(SETUP_TITLE, title)),
            action: None,
            targets: Vec::new(),
            focus: false,
        }];
        for text in shelbi_app::overlay::error_log::wrap(SETUP_BODY, width.max(1)) {
            lines.push(EditorLine { line: Line::from(Span::styled(text, muted)), action: None, targets: Vec::new(), focus: false });
        }
        lines.push(EditorLine { line: Line::default(), action: None, targets: Vec::new(), focus: false });
        lines.extend(editor.lines(width, true));
        let vp = plan.viewport;
        // Keep the focused line in view.
        let focus = lines.iter().position(|l| l.focus).unwrap_or(0) as u16;
        let skip = focus.saturating_sub(vp.height.saturating_sub(2));
        for (i, line) in lines.into_iter().skip(skip as usize).enumerate() {
            let y = vp.y + i as u16;
            if y >= vp.bottom() {
                break;
            }
            buf.set_line(col.x, y, &line.line, col.width);
            if line.action.is_some() || !line.targets.is_empty() {
                self.setup_hits.push((y, line.action, line.targets));
            }
        }
    }

    /// A click on the set-up screen.
    fn setup_click(&mut self, column: u16, row: u16) -> Step {
        let x0 = self.plan(self.last_area).column.x;
        let Some((_, action, targets)) = self.setup_hits.iter().find(|(y, ..)| *y == row) else {
            return Step::Stay;
        };
        let at = column.saturating_sub(x0);
        let hit = if targets.is_empty() {
            *action
        } else {
            targets.iter().find(|(x, w, _)| at >= *x && at < x + w).map(|t| t.2)
        };
        let Some(editor) = self.setup.as_mut() else {
            return Step::Stay;
        };
        if let Some(i) = hit {
            if editor.typing() && i != editor.cursor() {
                editor.commit_typing();
            }
            if !(editor.typing() && i == editor.cursor()) {
                editor.activate(i);
            }
        }
        self.storage_step()
    }

    /// Search: narrow to entries holding every word of `query`. Back to the
    /// newest match.
    pub fn set_query(&mut self, query: &str) {
        if query == self.model.query() {
            return;
        }
        self.model.set_query(query);
        self.scroll = 0;
        self.picked = None;
        self.selected = None;
        self.link = None;
        self.relayout_now();
        self.keep_selection();
    }

    /// The entry at the top of the screen and how far into it the screen
    /// starts.
    fn anchor(&self) -> Option<(String, usize)> {
        let ix = self.doc.entry_at(self.scroll)?;
        let id = self.shown().get(ix)?.id.clone();
        Some((id, self.scroll.checked_sub(self.doc.entries[ix].top)?))
    }

    fn shown(&self) -> Vec<&ChangelogEntryView> {
        self.model.visible().collect()
    }

    fn position_of(&self, id: &str) -> Option<usize> {
        self.model.visible().position(|e| e.id == id)
    }

    fn selected_ix(&self) -> Option<usize> {
        self.selected.as_deref().and_then(|id| self.position_of(id))
    }

    fn select(&mut self, ix: usize) {
        let id = self.model.visible().nth(ix).map(|e| e.id.clone());
        if id != self.selected {
            self.link = None;
        }
        self.selected = id;
    }

    /// The focused entry's still shown and its focused link still there; or
    /// focus the entry at the top of the screen.
    fn keep_selection(&mut self) {
        match self.selected_ix() {
            Some(ix) => {
                let links = self.shown()[ix].links.len();
                if self.link.is_some_and(|l| l >= links) || self.collapsed.contains(self.selected.as_deref().unwrap_or("")) {
                    self.link = None;
                }
            }
            None => {
                self.selected = None;
                self.link = None;
                if let Some(ix) = self.doc.entry_at(self.scroll) {
                    self.select(ix);
                }
            }
        }
    }

    /// The page's plan for `area`, the strip as wide as its release names
    /// need.
    fn plan(&self, area: Rect) -> Plan {
        let releases = self.model.data().map_or(&[][..], |d| &d.releases[..]);
        plan(area, strip::width(releases))
    }

    /// The row at the top of the view: the one a strip click brought up,
    /// else the one the screen starts in.
    fn top_row(&self) -> Option<usize> {
        self.picked
            .filter(|&k| k < self.doc.rows.len())
            .or_else(|| self.doc.row_at(self.scroll))
    }

    /// The reader's progress through every match
    /// ([`shelbi_app::changelog::strip_progress`]), in rows (one per strip
    /// slot): the view's top, against where it is when the last entry's
    /// top reaches the bottom, walked through the rows' laid-out heights
    /// and, past the shown pages, the average of their kind's.
    fn strip_progress(&self, slots: &[StripSlot<'_>]) -> f32 {
        let rows = &self.doc.rows;
        let Some(k) = self.doc.row_at(self.scroll) else {
            return 0.0;
        };
        let laid = |j: usize| {
            let next = rows.get(j + 1).map_or(self.doc.height, |r| r.top);
            next.saturating_sub(rows[j].top) as f32
        };
        let is_version = |j: usize| matches!(slots.get(j), Some(StripSlot::Release(_)));
        let average = |version: bool, guess: f32| {
            let (sum, n) = (0..rows.len())
                .filter(|&j| is_version(j) == version)
                .fold((0.0, 0usize), |(sum, n), j| (sum + laid(j), n + 1));
            if n == 0 {
                guess
            } else {
                sum / n as f32
            }
        };
        let (entry_avg, version_avg) = (average(false, ENTRY_LINES_GUESS), average(true, VERSION_LINES_GUESS));
        let height = |j: usize| {
            if j < rows.len() {
                laid(j)
            } else if is_version(j) {
                version_avg
            } else {
                entry_avg
            }
        };
        let into = self.scroll.saturating_sub(rows[k].top) as f32 / height(k).max(1.0);
        let top = k as f32 + into.min(1.0);
        // The last entry's top comes into view on the bottom row: the view's
        // top a row less than its height above it.
        let bottom = self.viewport_height().saturating_sub(1) as f32;
        let end = shelbi_app::changelog::strip_end(slots.len(), bottom, height);
        shelbi_app::changelog::strip_progress(top, end)
    }

    /// Strip slot `k` was clicked: its row to the top of the view (an
    /// entry's, or a release's version header), loading the pages it needs
    /// (and those under it, so it can reach the top), its entry focused and
    /// its tick the current one.
    fn pick(&mut self, k: usize) {
        if k >= self.model.strip().len() {
            return;
        }
        // The row's page, then the pages under it until it can reach the
        // top (a page loading after the jump never moves it: pages append).
        let mut grew = false;
        while self.model.rows().len() <= k && self.model.has_more() {
            self.model.load_more();
            grew = true;
        }
        if grew {
            self.relayout_now();
        }
        let screen = self.viewport_height();
        while self.model.has_more()
            && self.doc.rows.get(k).is_some_and(|r| self.doc.height.saturating_sub(r.top) < screen)
        {
            self.model.load_more();
            self.relayout_now();
        }
        let Some(row) = self.doc.rows.get(k).copied() else {
            return;
        };
        self.searching = false;
        self.scroll = row.top.min(self.max_scroll());
        if let Some(ix) = strip_target(&self.model.rows(), k) {
            self.select(ix);
        }
        self.link = None;
        self.picked = Some(k);
    }

    /// The pointer left the page (into the sidebar, or the page is
    /// covered): the strip's magnifier and label go, and it follows the
    /// reader again.
    pub fn pointer_left(&mut self) {
        self.strip.point(None, None);
        self.hover = None;
    }

    fn relayout_now(&mut self) {
        self.generation += 1;
        self.relayout(self.plan(self.last_area).column.width);
    }

    /// Lay the shown entries out for `width`, unless they already are.
    fn relayout(&mut self, width: u16) {
        if self.doc.width == width && self.doc.generation == self.generation {
            return;
        }
        let rows = self.model.rows();
        self.doc = Doc::build(
            &rows,
            self.model.releases_error(),
            &self.collapsed,
            self.model.has_more(),
            width,
            self.generation,
            self.graphics,
        );
    }

    fn viewport_height(&self) -> usize {
        (self.plan(self.last_area).viewport.height as usize).max(1)
    }

    fn max_scroll(&self) -> usize {
        self.doc.height.saturating_sub(self.viewport_height())
    }

    /// Scroll by `delta` lines; the focus follows when its entry leaves the
    /// screen.
    fn scroll_by(&mut self, delta: isize) {
        self.picked = None;
        self.scroll = self.scroll.saturating_add_signed(delta).min(self.max_scroll());
        self.load_ahead();
        let (top, bottom) = (self.scroll, self.scroll + self.viewport_height());
        let on_screen = self.selected_ix().is_some_and(|ix| {
            let e = &self.doc.entries[ix];
            e.top < bottom && e.end > top
        });
        if !on_screen {
            if let Some(ix) = self.doc.entry_at(self.scroll) {
                // The entry the screen starts in, or the next when only its
                // tail shows.
                let ix = if self.doc.entries[ix].title() < top && ix + 1 < self.doc.entries.len() {
                    ix + 1
                } else {
                    ix
                };
                self.select(ix);
            }
        }
    }

    /// Load the next page when the reader is within a screen of the end.
    fn load_ahead(&mut self) {
        let screen = self.viewport_height();
        if self.model.has_more()
            && self.scroll + screen * (1 + LOAD_AHEAD_SCREENS) >= self.doc.height
        {
            self.model.load_more();
            self.relayout_now();
        }
    }

    /// Focus entry `ix` and bring it to the top of the screen, with the
    /// version headers over it.
    fn jump_to(&mut self, ix: usize) {
        let Some(&start) = self.doc.starts.get(ix) else {
            return;
        };
        self.scroll = start.min(self.max_scroll());
        // Near the end the list can't bring it to the top: its tick is the
        // current one all the same.
        self.picked = (self.scroll < start).then(|| self.doc.entry_rows.get(ix).copied()).flatten();
        self.select(ix);
        self.link = None;
        self.load_ahead();
    }

    fn jump_by(&mut self, delta: isize) {
        let n = self.doc.entries.len();
        if n == 0 {
            return;
        }
        let from = self.selected_ix().unwrap_or(0);
        let to = from.saturating_add_signed(delta).min(n - 1);
        if to == from && delta > 0 && self.model.has_more() {
            self.model.load_more();
            self.relayout_now();
            return self.jump_by(delta);
        }
        self.jump_to(to);
    }

    /// `G`: every page, then the oldest entry.
    fn jump_to_oldest(&mut self) {
        let mut grew = false;
        while self.model.has_more() {
            self.model.load_more();
            grew = true;
        }
        if grew {
            self.relayout_now();
        }
        let last = self.doc.entries.len().saturating_sub(1);
        self.jump_to(last);
    }

    /// The followable links in document order, as (entry, link).
    fn focus_order(&self) -> Vec<(usize, usize)> {
        let shown = self.shown();
        self.doc
            .entries
            .iter()
            .enumerate()
            .flat_map(|(ix, rows)| {
                let entry = shown[ix];
                rows.chips
                    .iter()
                    .flat_map(|(_, chips)| chips.iter().map(|c| c.link))
                    .filter(move |l| item_followable(entry, *l))
                    .map(move |l| (ix, l))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// Tab / Shift+Tab: the next or previous link, from the focused one (or
    /// the focused entry), its row scrolled into view.
    fn step_link(&mut self, forward: bool) {
        let order = self.focus_order();
        if order.is_empty() {
            return;
        }
        let sel = self.selected_ix().unwrap_or(0);
        let next = match self.link {
            Some(l) => {
                let at = order.iter().position(|&p| p == (sel, l));
                match (at, forward) {
                    (Some(i), true) => order.get(i + 1).copied(),
                    (Some(i), false) => i.checked_sub(1).map(|i| order[i]),
                    (None, _) => None,
                }
            }
            None if forward => order.iter().find(|(e, _)| *e >= sel).copied(),
            None => order.iter().rev().find(|(e, _)| *e < sel).copied(),
        };
        let Some((ix, l)) = next else {
            return;
        };
        self.select(ix);
        self.link = Some(l);
        self.reveal_link(ix, l);
    }

    /// Scroll the least that shows link `l` of entry `ix` with its pill.
    fn reveal_link(&mut self, ix: usize, l: usize) {
        let Some(y) = self.doc.entries[ix]
            .chips
            .iter()
            .find(|(_, chips)| chips.iter().any(|c| c.link == l))
            .map(|(y, _)| *y)
        else {
            return;
        };
        let screen = self.viewport_height();
        if y < self.scroll + 1 {
            self.scroll = y.saturating_sub(1);
        } else if y + 2 > self.scroll + screen {
            self.scroll = (y + 2).saturating_sub(screen).min(self.max_scroll());
        }
        self.load_ahead();
    }

    /// Fold or unfold entry `ix`, keeping its title where it is on screen.
    fn toggle(&mut self, ix: usize) {
        let Some(id) = self.model.visible().nth(ix).map(|e| e.id.clone()) else {
            return;
        };
        let screen_y = self.doc.entries[ix].top as isize - self.scroll as isize;
        if !self.collapsed.remove(&id) {
            self.collapsed.insert(id);
        }
        self.picked = None;
        self.select(ix);
        self.link = None;
        self.relayout_now();
        if screen_y >= 0 {
            self.scroll = (self.doc.entries[ix].top - screen_y as usize).min(self.max_scroll());
        }
        self.load_ahead();
    }

    fn follow(&self, ix: usize, l: usize) -> Step {
        let Some(entry) = self.model.visible().nth(ix) else {
            return Step::Stay;
        };
        let link = match item(entry, l) {
            Some(Item::Link(link)) => link,
            Some(Item::File(file)) => {
                return match entry.open_attachment(file) {
                    Some(Ok(opening)) => Step::OpenFile(opening),
                    Some(Err(why)) => Step::Say(why),
                    None => Step::Stay,
                };
            }
            None => return Step::Stay,
        };
        match &link.target {
            LinkTarget::Issue(id) => Step::OpenIssue(id.clone()),
            LinkTarget::Url(url) => Step::OpenUrl(url.clone()),
            LinkTarget::Unresolved => Step::Stay,
        }
    }

    pub fn handle_key(&mut self, k: KeyEvent) -> Step {
        if self.setup.is_some() {
            return self.setup_key(k);
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let page = self.viewport_height().saturating_sub(2).max(1) as isize;
        // The keys the search shares with the page: the arrows and paging.
        match k.code {
            KeyCode::Up => return self.stay(|p| p.scroll_by(-1)),
            KeyCode::Down => return self.stay(|p| p.scroll_by(1)),
            KeyCode::PageUp => return self.stay(|p| p.scroll_by(-page)),
            KeyCode::PageDown => return self.stay(|p| p.scroll_by(page)),
            _ => {}
        }
        if self.searching {
            self.search_key(k);
            return Step::Stay;
        }
        match k.code {
            KeyCode::Char('k') if !ctrl => self.scroll_by(-1),
            KeyCode::Char('j') if !ctrl => self.scroll_by(1),
            KeyCode::Char('u') if ctrl => self.scroll_by(-page / 2),
            KeyCode::Char('d') if ctrl => self.scroll_by(page / 2),
            KeyCode::Char(' ') => self.scroll_by(page),
            KeyCode::Char('n') | KeyCode::Char(']') => self.jump_by(1),
            KeyCode::Char('p') | KeyCode::Char('[') => self.jump_by(-1),
            KeyCode::Char('g') | KeyCode::Home => self.jump_to(0),
            KeyCode::Char('G') | KeyCode::End => self.jump_to_oldest(),
            KeyCode::Char('/') => self.searching = true,
            KeyCode::Char('f') if ctrl => self.searching = true,
            KeyCode::Tab => self.step_link(true),
            KeyCode::BackTab => self.step_link(false),
            KeyCode::Enter => {
                if let (Some(ix), Some(l)) = (self.selected_ix(), self.link) {
                    return self.follow(ix, l);
                }
                if let Some(ix) = self.selected_ix() {
                    self.toggle(ix);
                }
            }
            KeyCode::Esc if self.link.is_some() => self.link = None,
            KeyCode::Esc => self.set_query(""),
            _ => {}
        }
        Step::Stay
    }

    fn stay(&mut self, f: impl FnOnce(&mut Self)) -> Step {
        f(self);
        Step::Stay
    }

    /// A key while the search has them: typing narrows as it goes, Enter
    /// keeps the query, Esc clears it.
    fn search_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Enter | KeyCode::Tab => self.searching = false,
            KeyCode::Esc => {
                self.searching = false;
                self.set_query("");
            }
            KeyCode::Backspace => {
                let mut q = self.model.query().to_string();
                q.pop();
                self.set_query(&q);
            }
            KeyCode::Char('u') if ctrl => self.set_query(""),
            KeyCode::Char(c) if !ctrl && !k.modifiers.contains(KeyModifiers::ALT) => {
                let q = format!("{}{c}", self.model.query());
                self.set_query(&q);
            }
            _ => {}
        }
    }

    /// Pasted text goes into the search while it has the keys.
    pub fn paste(&mut self, text: &str) -> bool {
        if let Some(editor) = self.setup.as_mut() {
            return editor.paste(text);
        }
        if !self.searching {
            return false;
        }
        let line = text.lines().next().unwrap_or("");
        let q = format!("{}{line}", self.model.query());
        self.set_query(&q);
        true
    }

    /// A mouse event over `area` (the main area).
    pub fn handle_mouse(&mut self, m: MouseEvent, area: Rect) -> Step {
        self.last_area = area;
        if self.setup.is_some() {
            return match m.kind {
                MouseEventKind::Down(MouseButton::Left) => self.setup_click(m.column, m.row),
                _ => Step::Stay,
            };
        }
        // The strip follows the pointer over the page's body (the rows
        // under the header, all the way across); its column takes clicks
        // and the wheel before the entries.
        let vp = self.plan(area).viewport;
        let on_body = m.column >= area.x && m.column < area.right() && m.row >= vp.y && m.row < vp.bottom();
        let frame = self.strip_frame;
        self.strip.point(on_body.then_some((m.column, m.row)), frame.as_ref());
        if let Some(frame) = frame.filter(|f| f.over(m.column, m.row)) {
            match m.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    if let Some(k) = frame.slot_on(m.row) {
                        self.pick(k);
                    }
                    return Step::Stay;
                }
                MouseEventKind::ScrollUp => {
                    self.strip.wheel(-strip::WHEEL_ROWS, &frame);
                    return Step::Stay;
                }
                MouseEventKind::ScrollDown => {
                    self.strip.wheel(strip::WHEEL_ROWS, &frame);
                    return Step::Stay;
                }
                _ => {}
            }
        }
        let hit = self.hit(m.column, m.row);
        match m.kind {
            MouseEventKind::Moved | MouseEventKind::Drag(_) => {
                self.hover = hit;
                Step::Stay
            }
            MouseEventKind::Down(MouseButton::Left) => match hit {
                Some(Hit::Title(ix)) => {
                    self.searching = false;
                    self.toggle(ix);
                    Step::Stay
                }
                Some(Hit::Link(ix, l)) => {
                    self.searching = false;
                    self.select(ix);
                    self.link = Some(l);
                    self.follow(ix, l)
                }
                Some(Hit::Search) => {
                    self.searching = true;
                    Step::Stay
                }
                Some(Hit::Clear) => {
                    self.searching = true;
                    self.set_query("");
                    Step::Stay
                }
                None => {
                    self.searching = false;
                    Step::Stay
                }
            },
            MouseEventKind::ScrollUp => self.stay(|p| p.scroll_by(-(WHEEL_LINES as isize))),
            MouseEventKind::ScrollDown => self.stay(|p| p.scroll_by(WHEEL_LINES as isize)),
            _ => Step::Stay,
        }
    }

    fn hit(&self, col: u16, row: u16) -> Option<Hit> {
        let plan = self.plan(self.last_area);
        let inside = |r: Rect| col >= r.x && col < r.right() && row >= r.y && row < r.bottom();
        if let Some(search) = plan.search.filter(|s| inside(*s)) {
            if !self.model.query().is_empty() && col == clear_x(search) && row == search.y + 1 {
                return Some(Hit::Clear);
            }
            return Some(Hit::Search);
        }
        let vp = plan.viewport;
        if !inside(Rect { x: vp.x.saturating_sub(1), width: vp.width + 2, ..vp }) {
            return None;
        }
        let line = self.scroll + (row - vp.y) as usize;
        let ix = self.doc.entry_at(line)?;
        let rows = &self.doc.entries[ix];
        if line == rows.title() {
            return Some(Hit::Title(ix));
        }
        let entry = self.model.visible().nth(ix)?;
        let (_, chips) = rows.chips.iter().find(|(y, _)| *y == line)?;
        let left = vp.x.saturating_sub(1);
        chips
            .iter()
            .find(|c| col >= left + c.x && col < left + c.x + c.width)
            .filter(|c| item_followable(entry, c.link))
            .map(|c| Hit::Link(ix, c.link))
    }

    /// Paint the page over `area`. Returns where the terminal's cursor
    /// goes: the search's caret while it has the keys.
    pub fn render(&mut self, buf: &mut Buffer, area: Rect) -> Option<(u16, u16)> {
        self.last_area = area;
        self.placements.clear();
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                buf[(x, y)].reset();
            }
        }
        if area.width < 8 || area.height < 4 {
            return None;
        }
        let plan = self.plan(area);
        if self.setup.is_some() {
            let title = Style::default().fg(palette().white).add_modifier(Modifier::BOLD);
            buf.set_stringn(plan.column.x, plan.title_y, TITLE, plan.column.width as usize, title);
            self.strip_frame = None;
            self.render_setup(buf, &plan);
            return None;
        }
        self.relayout(plan.column.width);
        self.apply_reveal();
        self.load_ahead();
        self.scroll = self.scroll.min(self.max_scroll());
        if self.selected_ix().is_none() {
            self.keep_selection();
        }

        let cursor = self.render_header(buf, &plan);
        if let Some(h) = plan.hints {
            let style = Style::default().fg(palette().muted);
            buf.set_stringn(h.x, h.y, truncate_right(HINTS, h.width as usize), h.width as usize, style);
        }
        let vp = plan.viewport;
        if vp.height == 0 {
            return cursor;
        }
        self.strip_frame = None;
        if let Some(notice) = self.notice() {
            render_notice(buf, vp, &notice);
            return cursor;
        }
        self.placements = self.render_doc(buf, vp);
        if let Some(rect) = plan.strip {
            self.render_strip(buf, rect, Rect { x: area.x, width: area.width, ..vp });
        }
        cursor
    }

    /// The timeline strip in its column (see [`strip`]), slid to follow
    /// the reader unless the pointer holds it, and the label naming the
    /// entry nearest the pointer over the page's `body`.
    fn render_strip(&mut self, buf: &mut Buffer, rect: Rect, body: Rect) {
        let slots = self.model.strip();
        let (len, room) = (slots.len(), rect.height as usize);
        let progress = self.strip_progress(&slots);
        // Whole rows, down: the last tick reaches the bottom only once the
        // progress is all the way.
        let follow = (shelbi_app::changelog::strip_offset(len as f32, room as f32, progress) + 1e-3).floor() as usize;
        let offset = self.strip.offset(follow, len.saturating_sub(room));
        let frame = strip::Frame { rect, len, offset };
        // The current tick: the entry at the top of the view, or the one
        // the version header there heads.
        let current = self.top_row().and_then(|k| entry_slot(&slots, k));
        self.strip.draw(buf, &frame, &slots, current);
        self.strip.draw_label(buf, &frame, &slots, body);
        self.strip_frame = Some(frame);
    }

    /// The page's message in place of entries, if it has one.
    fn notice(&self) -> Option<Vec<(String, Style)>> {
        let muted = Style::default().fg(palette().muted);
        if self.model.is_loading() {
            return Some(vec![("Loading…".into(), muted)]);
        }
        if let Some(err) = self.model.data().and_then(|d| d.error.as_ref()) {
            return Some(vec![(format!("Couldn't read the changelog: {err}"), muted)]);
        }
        if self.model.total() == 0 {
            return Some(vec![
                (EMPTY.into(), Style::default().fg(palette().foreground)),
                (String::new(), muted),
                (EMPTY_HINT.into(), muted),
            ]);
        }
        if self.model.match_count() == 0 {
            return Some(vec![(
                format!("No entries match “{}”.", self.model.query()),
                muted,
            )]);
        }
        None
    }

    fn render_header(&self, buf: &mut Buffer, plan: &Plan) -> Option<(u16, u16)> {
        let col = plan.column;
        let y = plan.title_y;
        let title = Style::default().fg(palette().white).add_modifier(Modifier::BOLD);
        let end = plan.search.map_or(col.right(), |s| s.x.saturating_sub(2));
        let room = end.saturating_sub(col.x) as usize;
        let (x, _) = buf.set_stringn(col.x, y, TITLE, room, title);
        let count = self.count_label();
        if !count.is_empty() && x + 2 + count.width() as u16 <= end {
            buf.set_string(x + 2, y, &count, Style::default().fg(palette().muted));
        }
        let search = plan.search?;
        self.render_search(buf, search)
    }

    /// "41 entries", or with a query "3 of 41".
    fn count_label(&self) -> String {
        if self.model.is_loading() || self.model.total() == 0 {
            return String::new();
        }
        let total = self.model.total();
        if self.model.query().is_empty() {
            format!("{total} {}", if total == 1 { "entry" } else { "entries" })
        } else {
            format!("{} of {total}", self.model.match_count())
        }
    }

    fn render_search(&self, buf: &mut Buffer, rect: Rect) -> Option<(u16, u16)> {
        let fill = if self.searching { palette().input_focus } else { palette().search };
        let (above, below) = crate::textbox::caps(rect.width as usize, fill);
        buf.set_line(rect.x, rect.y, &above, rect.width);
        buf.set_line(rect.x, rect.y + 2, &below, rect.width);
        let y = rect.y + 1;
        let base = Style::default().bg(fill);
        for x in rect.left()..rect.right() {
            buf[(x, y)].set_symbol(" ").set_style(base);
        }
        let gray = base.fg(palette().gray);
        buf.set_stringn(rect.x, y, SEARCH_GLYPH, rect.width as usize, gray);
        let text_x = rect.x + (SEARCH_GLYPH.width() as u16).min(rect.width);
        let query = self.model.query();
        let caret = if query.is_empty() {
            let hint = if self.searching { "" } else { SEARCH_KEY };
            let room = rect.right().saturating_sub(text_x) as usize;
            buf.set_stringn(text_x, y, truncate_right(PLACEHOLDER, room), room, gray);
            if !hint.is_empty() {
                buf.set_string(rect.right() - 1 - hint.width() as u16, y, hint, gray);
            }
            (text_x, y)
        } else {
            let clear = clear_x(rect);
            let room = clear.saturating_sub(text_x + 1) as usize;
            let shown = tail_to_width(query, room.saturating_sub(1));
            buf.set_stringn(text_x, y, &shown, room, base.fg(palette().white));
            let lit = self.hover == Some(Hit::Clear);
            let fg = if lit { palette().white } else { palette().gray };
            buf.set_string(clear, y, CLEAR, base.fg(fg));
            (text_x + shown.width() as u16, y)
        };
        // The double-width 🔍 clears its trailing cell's fill as it's laid
        // down: paint the fill back over the row.
        for x in rect.left()..rect.right() {
            buf[(x, y)].set_bg(fill);
        }
        Some(caret).filter(|(x, _)| self.searching && *x < rect.right())
    }

    /// The entries in the viewport; returns where their pictures go.
    fn render_doc(&self, buf: &mut Buffer, vp: Rect) -> Vec<Placement> {
        let mut placements = Vec::new();
        let shown = self.shown();
        let selected = self.selected_ix();
        let top = self.scroll;
        let bottom = top + vp.height as usize;
        let screen = |line: usize| (line >= top && line < bottom).then(|| vp.y + (line - top) as u16);
        // The pills reach one column past the reading column on each side.
        let pill_x = vp.x.saturating_sub(1);
        let pill_w = vp.width + 2;
        if let (Some(err), Some(y)) = (&self.doc.releases_error, screen(0)) {
            let text = format!("Couldn\u{2019}t read the releases: {err}");
            let room = vp.width as usize;
            buf.set_stringn(vp.x, y, truncate_right(&text, room), room, Style::default().fg(palette().yellow));
        }
        for v in &self.doc.versions {
            self.render_version(buf, v, vp, &screen);
        }
        for (ix, rows) in self.doc.entries.iter().enumerate() {
            if rows.end <= top || rows.top >= bottom {
                continue;
            }
            let entry = shown[ix];
            let fill = if Some(ix) == selected && self.link.is_none() {
                Some(palette().selection)
            } else if self.hover == Some(Hit::Title(ix)) {
                Some(palette().row_hover)
            } else {
                None
            };
            if let (Some(y), Some(f)) = (screen(rows.top), fill) {
                buf.set_string(pill_x, y, BLEED_ABOVE.repeat(pill_w as usize), Style::default().fg(f));
            }
            if let Some(y) = screen(rows.title()) {
                self.render_title(buf, entry, pill_x, y, pill_w, fill);
            }
            if let Some(y) = screen(rows.rule()) {
                match fill {
                    Some(f) => buf.set_string(pill_x, y, BLEED_BELOW.repeat(pill_w as usize), Style::default().fg(f)),
                    None => buf.set_string(vp.x, y, "─".repeat(vp.width as usize), Style::default().fg(palette().divider)),
                };
            }
            for (i, line) in rows.body.iter().enumerate() {
                if let Some(y) = screen(rows.body_top() + i) {
                    buf.set_line(vp.x, y, line, vp.width);
                }
            }
            for fig in &rows.figures {
                placements.extend(crate::kitty::place(buf, fig, rows.body_top(), top, vp, vp.x));
            }
            if let Some(y) = rows.attachments.and_then(screen) {
                let style = Style::default().fg(palette().muted).add_modifier(Modifier::BOLD);
                buf.set_stringn(vp.x, y, ATTACHMENTS, vp.width as usize, style);
            }
            for (line, chips) in &rows.chips {
                for chip in chips {
                    self.render_chip(buf, entry, ix, chip, pill_x, *line, &screen);
                }
            }
        }
        if let Some(y) = self.doc.more.and_then(screen) {
            let style = Style::default().fg(palette().muted);
            buf.set_stringn(vp.x, y, "Loading older entries…", vp.width as usize, style);
        }
        placements
    }

    /// A version header: a rule across the column (a header stacked under
    /// another shares its), then the release's name on a cyan-tinted tag
    /// with its point to the left, and its date spelled out, muted.
    fn render_version(&self, buf: &mut Buffer, v: &VersionRows, vp: Rect, screen: &dyn Fn(usize) -> Option<u16>) {
        if let Some(y) = v.rule.and_then(screen) {
            buf.set_string(vp.x, y, "─".repeat(vp.width as usize), Style::default().fg(palette().divider));
        }
        let Some(y) = screen(v.tag) else {
            return;
        };
        let tint = palette().input_focus;
        // The point hangs in the pills' column, left of the text's edge.
        let x = vp.x.saturating_sub(1);
        buf.set_string(x, y, TAG_POINT, Style::default().fg(tint));
        let room = vp.right().saturating_sub(x + 1) as usize;
        let label = format!(" {} ", truncate_right(&v.label, room.saturating_sub(2).max(1)));
        let style = Style::default().bg(tint).fg(palette().cyan).add_modifier(Modifier::BOLD);
        let (end, _) = buf.set_stringn(x + 1, y, &label, room, style);
        let at = end + TAG_DATE_GAP;
        if at < vp.right() {
            let room = (vp.right() - at) as usize;
            buf.set_stringn(at, y, truncate_right(&v.date, room), room, Style::default().fg(palette().muted));
        }
    }

    /// An entry's title row: the title in bold, `⋯` after it when folded,
    /// the date at the right; on its pill's fill when it has one.
    fn render_title(
        &self,
        buf: &mut Buffer,
        entry: &ChangelogEntryView,
        pill_x: u16,
        y: u16,
        pill_w: u16,
        fill: Option<Color>,
    ) {
        let base = fill.map_or(Style::default(), |f| Style::default().bg(f));
        if fill.is_some() {
            for x in pill_x..pill_x + pill_w {
                buf[(x, y)].set_symbol(" ").set_style(base);
            }
        }
        let x = pill_x + 1;
        let width = pill_w.saturating_sub(2) as usize;
        let title = base.fg(palette().white).add_modifier(Modifier::BOLD);
        let date_fg = if fill.is_some() { palette().gray } else { palette().muted };
        let date_style = base.fg(date_fg);
        let folded = self.collapsed.contains(&entry.id);
        let suffix = if folded { " ⋯" } else { "" };
        let title_w = entry.title.width() + suffix.width();
        // The date at the right: spelled out, or short, or not at all when
        // the title needs the room.
        let long = entry.date_label();
        let short = entry.date.format("%b %-d, %Y").to_string();
        let date = if title_w + 2 + long.width() <= width {
            long
        } else if title_w + 2 + short.width() <= width || width >= 48 {
            short
        } else {
            String::new()
        };
        let date_w = date.width();
        let title_room = if date.is_empty() { width } else { width - date_w - 2 };
        let shown = truncate_right(&entry.title, title_room.saturating_sub(suffix.width()).max(1));
        let (end, _) = buf.set_stringn(x, y, &shown, title_room, title);
        if folded {
            buf.set_stringn(end, y, suffix, title_room.saturating_sub(shown.width()), base.fg(palette().muted));
        }
        if !date.is_empty() {
            buf.set_string(x + (width - date_w) as u16, y, &date, date_style);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_chip(
        &self,
        buf: &mut Buffer,
        entry: &ChangelogEntryView,
        ix: usize,
        chip: &Chip,
        pill_x: u16,
        line: usize,
        screen: &dyn Fn(usize) -> Option<u16>,
    ) {
        let (live, glyph) = match item(entry, chip.link) {
            Some(Item::Link(link)) => (followable(link), glyph(link.kind)),
            Some(Item::File(_)) => (item_followable(entry, chip.link), FILE_GLYPH),
            None => return,
        };
        let focused = self.selected_ix() == Some(ix) && self.link == Some(chip.link);
        let hovered = self.hover == Some(Hit::Link(ix, chip.link));
        let x = pill_x + chip.x;
        let fill = if focused {
            Some(palette().selection)
        } else if hovered {
            Some(palette().row_hover)
        } else {
            None
        };
        if let Some(f) = fill {
            let caps = Style::default().fg(f);
            if let Some(y) = line.checked_sub(1).and_then(screen) {
                buf.set_string(x, y, BLEED_ABOVE.repeat(chip.width as usize), caps);
            }
            if let Some(y) = screen(line + 1) {
                buf.set_string(x, y, BLEED_BELOW.repeat(chip.width as usize), caps);
            }
        }
        let Some(y) = screen(line) else {
            return;
        };
        let base = fill.map_or(Style::default(), |f| Style::default().bg(f));
        let fg = match (live, focused) {
            (false, _) => palette().muted,
            (true, true) => palette().white,
            (true, false) => palette().cyan,
        };
        let mut style = base.fg(fg);
        if focused {
            style = style.add_modifier(Modifier::BOLD);
        }
        if hovered {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        let mut spans = vec![
            Span::styled(" ", base),
            Span::styled(glyph, base.fg(fg)),
        ];
        spans.extend(padded_label(chip.label.clone(), 1, 1, style));
        buf.set_line(x, y, &Line::from(spans), chip.width);
    }
}

/// The clear button's column: one in from the search box's right edge.
fn clear_x(search: Rect) -> u16 {
    search.right().saturating_sub(2)
}

/// The end of `s` that fits `width` columns.
fn tail_to_width(s: &str, width: usize) -> String {
    let mut w = 0;
    let mut out: Vec<char> = Vec::new();
    for c in s.chars().rev() {
        let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if w + cw > width {
            break;
        }
        w += cw;
        out.push(c);
    }
    out.into_iter().rev().collect()
}

/// A message in place of the entries, centered in the viewport.
fn render_notice(buf: &mut Buffer, vp: Rect, lines: &[(String, Style)]) {
    let width = vp.width as usize;
    let wrapped: Vec<(String, Style)> = lines
        .iter()
        .flat_map(|(text, style)| {
            if text.is_empty() {
                return vec![(String::new(), *style)];
            }
            shelbi_app::overlay::error_log::wrap(text, width)
                .into_iter()
                .map(|l| (l, *style))
                .collect()
        })
        .collect();
    let top = vp.y + (vp.height.saturating_sub(wrapped.len() as u16)) / 3;
    for (i, (text, style)) in wrapped.iter().enumerate() {
        let y = top + i as u16;
        if y >= vp.bottom() {
            break;
        }
        let x = vp.x + vp.width.saturating_sub(text.width() as u16) / 2;
        buf.set_stringn(x, y, text, width, *style);
    }
}

mod strip;

#[cfg(test)]
pub(crate) mod tests;
