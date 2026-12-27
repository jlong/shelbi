//! The diff view's state machine: a cursor over [`RowTable`] rows, the modes,
//! and what each [`DiffAction`] does. No IO and no toolkit: a client feeds it
//! keys ([`DiffState::key`]) and its viewport, draws the rows in view, and
//! carries out the [`DiffEffect`]s that come back.
//!
//! The modes follow Skim's. NORMAL and VISUAL read keys through the `diff`
//! keymap, with vim's counts and two-key bindings. SEARCH, FIND, COMMENT and
//! the palette take text, so they read keys directly and aren't rebindable.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::Utc;
use shelbi_core::IssuePr;
use shelbi_state::keymap::{DiffAction, Key, KeyChord, Mods, ModeKeymap};

use super::backend::{AgentDelivery, DiffTarget, TargetKind};
use super::base::{BaseHeader, BaseView, BranchList, DefaultBase};
use super::comments::{
    agent_message, anchor_for, format_comment, format_comments, place, Author, Comment, CommentDoc, CommentOp,
    CommentReply, Placement,
};
use super::draft::{CommentDraft, DraftStep, DraftTarget};
use super::git::BlameLine;
use super::highlight::FileHighlights;
use super::image::{
    self, ImageLayout, ImageMode, ImagePreview, ImageRequest, ImageSetup, ImageVersion, IMAGE_HEAD_ROWS, MAX_IMAGE_ROWS,
};
use super::model::{Changeset, CommitScope, DiffLine, FileDiff, LineKind, Side};
use super::palette::{DiffPalette, PaletteItem, PaletteMode, PaletteStep, PaletteTarget};
use super::pr::{place_threads, PrDetails, PrPart, PrSpan, PrThread, PrTone, PrView, PrWrite, ReviewEvent};
use super::revert::{RevertPlan, RevertSpec};
use super::rows::{build_rows, Folds, HunkFilter, NoticeKind, Row, RowInput, RowTable, ThreadPart, Threads, ViewMode};
use super::search::{matches_on, search, SearchMatch};
use super::selection::Selection;
use super::store::{ViewedDoc, ViewedOp};

/// What a client (or the session's workers) has to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffEffect {
    /// Copy this to the clipboard.
    Yank(String),
    /// Open the worktree's file at this line in the user's editor.
    OpenInEditor { path: String, line: Option<u32> },
    /// Send this message to the target's agent. The session does, and marks
    /// these threads sent once it's delivered.
    SendToAgent { message: String, ids: Vec<String> },
    /// `gY` in a review: ask for Reject's reason, starting from this.
    RejectWithComments { reason: String },
    /// Check a revert, so the confirm can say what it'd do.
    PlanRevert(RevertSpec),
    /// Carry out a revert that's been confirmed.
    Revert(RevertPlan),
    /// Read the changeset again.
    Refresh,
    /// Read another commit's changes.
    LoadScope(CommitScope),
    /// Read the changes again compared with this branch (or ref), from all of
    /// them ([`super::base`]).
    LoadBase(String),
    /// List the branches a base picker offers.
    ListBranches,
    /// Read `path`'s blame at `rev` (the worktree when `None`).
    LoadBlame { path: String, rev: Option<String> },
    /// Save this change to the task's comments.
    SaveComment(CommentOp),
    /// Save this change to the task's viewed marks.
    SaveViewed(ViewedOp),
    /// Change this on the pull request, through `gh`.
    PrWrite(PrWrite),
}

/// Which character find.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindKind {
    Forward,
    Backward,
    TillForward,
    TillBackward,
}

/// The mode, and the state only it has.
#[derive(Debug, Clone)]
pub enum Mode {
    Normal,
    /// Selecting lines from this row to the cursor.
    Visual { anchor: usize },
    /// Typing a search. Enter runs it, Esc goes back to the search before it.
    Search { query: String },
    /// Waiting for the character of an `f`, `F`, `t` or `T`.
    Find { kind: FindKind, count: usize },
    Comment(Box<CommentDraft>),
    Palette(DiffPalette),
    /// The keys. A client draws them from the live keymap.
    Help { scroll: usize },
    /// A revert, waiting for `y`. [`RevertPlan::prompt`] is the question, which
    /// the status bar asks.
    Confirm(Box<RevertPlan>),
    /// The `i` panel: every check and review. A client draws
    /// [`DiffState::pr_info_rows`].
    PrInfo { scroll: usize },
}

impl Mode {
    /// The mode's name, as the status line shows it.
    pub fn label(&self) -> &'static str {
        match self {
            Mode::Normal => "NORMAL",
            Mode::Visual { .. } => "VISUAL",
            Mode::Search { .. } => "SEARCH",
            Mode::Find { .. } => "FIND",
            Mode::Comment(_) => "COMMENT",
            Mode::Palette(_) => "PALETTE",
            Mode::Help { .. } => "HELP",
            Mode::Confirm(_) => "CONFIRM",
            Mode::PrInfo { .. } => "PR INFO",
        }
    }
}

/// What the cursor is on, so it can be found again after the rows change.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Spot {
    File { path: String },
    Hunk { path: String, old_start: u32 },
    Line { path: String, old_start: u32, side: Side, number: u32, text: String },
    Thread { id: String, path: String },
    /// A row of an image's preview, or the notice where one will go.
    Image { path: String, line: u16 },
    Pr(PrPart),
    Nothing,
}

/// What the cursor and a selection were on before the rows changed.
struct Held {
    cursor: Spot,
    /// In VISUAL.
    selection: Option<Selection>,
    /// The cursor was at the selection's first row, not its last.
    upwards: bool,
}

/// The bytes of pictures held before the ones far from view are let go of.
const IMAGE_BUDGET: usize = 64 * 1024 * 1024;

/// A changed image's versions, as far as they've been read.
struct Preview {
    /// The change they're of.
    fingerprint: u64,
    /// A read is out for them.
    reading: bool,
    /// The old and new versions, at least one of them a picture, or why there's
    /// nothing to show.
    found: Option<Result<[ImageVersion; 2], String>>,
}

impl Preview {
    fn versions(&self) -> Option<&[ImageVersion; 2]> {
        self.found.as_ref()?.as_ref().ok()
    }

    /// The bytes held, in both versions.
    fn held(&self) -> usize {
        self.versions().into_iter().flatten().filter_map(|v| Some(v.image()?.bytes()?.len())).sum()
    }

    /// Whether a picture's bytes were let go of.
    fn released(&self) -> bool {
        self.versions().into_iter().flatten().any(|v| v.image().is_some_and(|i| i.bytes().is_none()))
    }

    /// What was found, or why none of it can be shown.
    fn settle(versions: [ImageVersion; 2]) -> Result<[ImageVersion; 2], String> {
        if versions.iter().any(|v| v.image().is_some()) {
            return Ok(versions);
        }
        let why = versions.into_iter().find_map(|v| match v {
            ImageVersion::Failed(why) => Some(why),
            _ => None,
        });
        Err(why.unwrap_or_else(|| "there's nothing to show".to_string()))
    }
}

/// The state.
pub struct DiffState {
    changeset: Arc<Changeset>,
    comments: CommentDoc,
    /// The threads a row can show: the task's comments, then GitHub's.
    shown: Vec<Comment>,
    /// The task's pull request.
    pr: PrView,
    /// GitHub threads opened or closed against how they open by default.
    pr_toggled: HashSet<String>,
    /// New comments go to the pull request's pending review.
    comment_on_github: bool,
    /// How many rows the `i` panel shows, which isn't how many the diff does.
    pr_info_height: usize,
    viewed: ViewedDoc,
    places: HashMap<String, Placement>,
    threads: Threads,
    expanded: HashSet<String>,
    table: RowTable,
    view: ViewMode,
    filter: HunkFilter,
    folds: Folds,
    /// The cursor's row.
    cursor: usize,
    /// The cursor's byte offset in its line (`f` and friends move it).
    col: usize,
    /// The first row in view, and how many rows are.
    top: usize,
    height: usize,
    mode: Mode,
    /// A two-key binding's first key, held.
    pending: Option<KeyChord>,
    /// The count typed so far.
    count: Option<usize>,
    /// The search run last, with its matches in reading order.
    query: String,
    matches: Vec<SearchMatch>,
    current_match: Option<usize>,
    last_find: Option<(FindKind, char)>,
    blame_on: bool,
    blame: HashMap<String, Arc<Vec<BlameLine>>>,
    highlights: HashMap<u32, Arc<FileHighlights>>,
    file_list: bool,
    /// One line for the status bar, until the next key.
    flash: Option<String>,
    /// `D` was pressed once: the next `D` clears.
    confirm_clear: bool,
    author: Author,
    /// What this diff is of, which decides where `gY` goes and whether anything
    /// can revert.
    kind: TargetKind,
    /// The project and the task's state key, which a message tells an agent to
    /// reply through.
    project: String,
    key: String,
    /// A message is on its way to the agent: the comments stay put until it's
    /// known to have landed, and `gY` doesn't send them twice.
    sending: bool,
    loading: bool,
    error: Option<String>,
    /// What the changes are compared with.
    base: BaseView,
    /// How the client draws images. `None` when it can't, which leaves a
    /// changed image its notice.
    image_setup: Option<ImageSetup>,
    image_mode: ImageMode,
    /// The images read, by path.
    previews: HashMap<String, Preview>,
}

impl DiffState {
    /// An empty view, loading. `author` signs new comments.
    pub fn new(author: Author) -> Self {
        DiffState {
            changeset: Arc::new(Changeset::default()),
            comments: CommentDoc::default(),
            shown: Vec::new(),
            pr: PrView::default(),
            pr_toggled: HashSet::new(),
            comment_on_github: false,
            pr_info_height: 20,
            viewed: ViewedDoc::default(),
            places: HashMap::new(),
            threads: Threads::default(),
            expanded: HashSet::new(),
            table: RowTable::default(),
            view: ViewMode::default(),
            filter: HunkFilter::default(),
            folds: Folds::default(),
            cursor: 0,
            col: 0,
            top: 0,
            height: 24,
            mode: Mode::Normal,
            pending: None,
            count: None,
            query: String::new(),
            matches: Vec::new(),
            current_match: None,
            last_find: None,
            blame_on: false,
            blame: HashMap::new(),
            highlights: HashMap::new(),
            file_list: true,
            flash: None,
            confirm_clear: false,
            author,
            kind: TargetKind::Workspace,
            project: String::new(),
            key: String::new(),
            sending: false,
            loading: true,
            error: None,
            base: BaseView::default(),
            image_setup: None,
            image_mode: ImageMode::default(),
            previews: HashMap::new(),
        }
    }

    /// The target it's a view of.
    pub fn for_target(mut self, target: &DiffTarget) -> Self {
        self.kind = target.kind;
        self.project = target.project.clone();
        self.key = target.state_key();
        self
    }

    pub fn kind(&self) -> TargetKind {
        self.kind
    }

    // ---- What a client reads ------------------------------------------------

    pub fn changeset(&self) -> &Arc<Changeset> {
        &self.changeset
    }

    pub fn table(&self) -> &RowTable {
        &self.table
    }

    /// The rows in view.
    pub fn visible_rows(&self) -> &[Row] {
        self.table.slice(self.top, self.height)
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// The cursor's byte offset in its line.
    pub fn col(&self) -> usize {
        self.col
    }

    pub fn top(&self) -> usize {
        self.top
    }

    pub fn mode(&self) -> &Mode {
        &self.mode
    }

    pub fn view(&self) -> ViewMode {
        self.view
    }

    pub fn filter(&self) -> HunkFilter {
        self.filter
    }

    pub fn folds(&self) -> &Folds {
        &self.folds
    }

    pub fn file_list_open(&self) -> bool {
        self.file_list
    }

    pub fn blame_on(&self) -> bool {
        self.blame_on
    }

    /// A client's blame gutter for `path`, once it's read.
    pub fn blame_for(&self, path: &str) -> Option<&[BlameLine]> {
        self.blame.get(path).map(|b| b.as_slice())
    }

    pub fn highlights(&self, file: u32) -> Option<&FileHighlights> {
        self.highlights.get(&file).map(|h| &**h)
    }

    pub fn loading(&self) -> bool {
        self.loading
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn flash(&self) -> Option<&str> {
        self.flash.as_deref()
    }

    /// The first key of a two-key binding, held (a client can show it).
    pub fn pending(&self) -> Option<KeyChord> {
        self.pending
    }

    pub fn count(&self) -> Option<usize> {
        self.count
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// The matches of the last search.
    pub fn match_count(&self) -> usize {
        self.matches.len()
    }

    /// The current match's place in them, from 1.
    pub fn current_match(&self) -> Option<usize> {
        self.current_match.map(|c| c + 1)
    }

    /// The matches on a line, for a client to mark.
    pub fn matches_on(&self, file: u32, hunk: u32, line: u32) -> &[SearchMatch] {
        matches_on(&self.matches, file, hunk, line)
    }

    /// The selected rows, in VISUAL.
    pub fn selection(&self) -> Option<(usize, usize)> {
        match self.mode {
            Mode::Visual { anchor } => Some((anchor.min(self.cursor), anchor.max(self.cursor))),
            _ => None,
        }
    }

    /// The file the cursor is in. The description block is in none.
    pub fn current_file(&self) -> Option<usize> {
        match self.table.rows.get(self.cursor)? {
            Row::Pr { .. } => None,
            row => Some(row.file() as usize),
        }
    }

    pub fn file(&self, index: u32) -> Option<&FileDiff> {
        self.changeset.files.get(index as usize)
    }

    /// A line of a row, when it has one.
    pub fn line(&self, file: u32, hunk: u32, line: u32) -> Option<&DiffLine> {
        self.changeset
            .files
            .get(file as usize)?
            .hunks
            .get(hunk as usize)?
            .lines
            .get(line as usize)
    }

    /// Whether `file`'s changes have been viewed since it last changed.
    pub fn is_viewed(&self, file: &FileDiff) -> bool {
        self.viewed.is_viewed(&file.path, file.fingerprint)
    }

    /// Every thread, in document order.
    pub fn comments(&self) -> &[Comment] {
        &self.comments.comments
    }

    /// The thread a [`Row::Thread`] shows.
    pub fn thread(&self, index: u32) -> Option<&Comment> {
        let (comment, _) = self.threads.placed.get(index as usize)?;
        self.shown.get(*comment)
    }

    /// The GitHub thread behind `shown[comment]`, if that's what it is.
    fn github_thread(&self, comment: usize) -> Option<&PrThread> {
        let id = self.shown.get(comment)?.id.as_str();
        self.pr_thread(id)
    }

    fn pr_thread(&self, comment_id: &str) -> Option<&PrThread> {
        self.pr.details.as_ref()?.threads.iter().find(|t| t.comment_id() == comment_id)
    }

    /// Whether a thread is out of date: GitHub says so of its own, and a task's
    /// comment is when its lines are gone.
    pub fn thread_outdated(&self, index: u32) -> bool {
        let Some((comment, place)) = self.threads.placed.get(index as usize) else { return false };
        match self.github_thread(*comment) {
            Some(thread) => thread.outdated,
            None => place.at.is_none(),
        }
    }

    /// Whether a thread's replies are showing.
    pub fn thread_expanded(&self, id: &str) -> bool {
        match self.pr_thread(id) {
            Some(thread) => thread.opens_expanded() != self.pr_toggled.contains(id),
            None => self.expanded.contains(id),
        }
    }

    /// The tag at the end of a thread's head row: where a GitHub thread stands.
    pub fn thread_tag(&self, index: u32) -> Option<(&'static str, PrTone)> {
        let (comment, _) = self.threads.placed.get(index as usize)?;
        self.github_thread(*comment).map(PrThread::tag)
    }

    /// What's known of the task's pull request.
    pub fn pr(&self) -> &PrView {
        &self.pr
    }

    /// What a [`Row::Pr`] says.
    pub fn pr_row(&self, part: PrPart) -> Vec<PrSpan> {
        self.pr.spans(part)
    }

    /// The `i` panel's rows.
    pub fn pr_info_rows(&self) -> Vec<Vec<PrSpan>> {
        self.pr.info_rows(&self.changeset)
    }

    /// How many rows the client's `i` panel has room for, so its keys stop at
    /// the last page.
    pub fn set_pr_info_height(&mut self, rows: usize) {
        self.pr_info_height = rows.max(1);
    }

    /// Whether new comments go to GitHub (`C`).
    pub fn comment_on_github(&self) -> bool {
        self.comment_on_github
    }

    /// The text of a [`Row::Thread`].
    pub fn thread_row_text(&self, thread: u32, part: ThreadPart) -> Option<String> {
        let comment = self.thread(thread)?;
        Some(super::rows::thread_text(comment, part, self.thread_expanded(&comment.id), self.thread_outdated(thread)))
    }

    /// How changed images show.
    pub fn image_mode(&self) -> ImageMode {
        self.image_mode
    }

    /// The preview a [`Row::Image`] is part of.
    pub fn image_preview(&self, file: u32) -> Option<ImagePreview<'_>> {
        let setup = self.image_setup.as_ref()?;
        let file = self.file(file)?;
        let preview = self.previews.get(&file.path).filter(|p| p.fingerprint == file.fingerprint)?;
        let [old, new] = preview.versions()?;
        let both = old.image().is_some() && new.image().is_some();
        let mode = if both { self.image_mode } else { ImageMode::SideBySide };
        let size = |v: &ImageVersion| v.image().map(|i| (i.width, i.height));
        let layout: ImageLayout = image::lay_out(size(old), size(new), mode, setup, self.image_rows());
        Some(ImagePreview { old, new, mode, button: both.then(|| mode.other()), layout })
    }

    /// The most rows a picture gets: its button and labels stay in view with it.
    fn image_rows(&self) -> usize {
        self.height.saturating_sub(usize::from(IMAGE_HEAD_ROWS) + 1).clamp(3, MAX_IMAGE_ROWS)
    }

    /// What a [`Row::Notice`] says. A changed image that has no preview says
    /// why, or that it's on its way.
    pub fn notice_text(&self, file: u32, kind: NoticeKind) -> String {
        let Some(f) = self.file(file) else { return String::new() };
        let text = kind.text(f);
        match self.previews.get(&f.path).filter(|p| p.fingerprint == f.fingerprint) {
            Some(Preview { found: Some(Err(why)), .. }) => format!("{text} · no preview: {why}"),
            Some(Preview { found: None, .. }) => format!("{text} · loading the preview…"),
            _ => text,
        }
    }

    /// What's shown of the changes: `all`, `uncommitted`, or a commit's short
    /// sha (`Commits: all ▾`).
    pub fn scope_label(&self) -> String {
        match &self.changeset.scope {
            CommitScope::All => "all".to_string(),
            CommitScope::Uncommitted => "uncommitted".to_string(),
            CommitScope::Commit(sha) => self
                .changeset
                .commits
                .iter()
                .find(|c| c.sha == *sha)
                .map_or_else(|| sha.chars().take(7).collect(), |c| c.short.clone()),
        }
    }

    /// What the changes are compared with: the default, the reader's pick, and
    /// what's on its way.
    pub fn base(&self) -> &BaseView {
        &self.base
    }

    /// The header's "compared with" control, as both clients word it.
    pub fn base_header(&self) -> BaseHeader {
        BaseHeader::of(&self.base, &self.changeset.against)
    }

    /// Whether the mode reads typed text rather than the keymap: a client
    /// passes it the character typed, not the key pressed.
    pub fn takes_text(&self) -> bool {
        matches!(self.mode, Mode::Search { .. } | Mode::Find { .. } | Mode::Comment(_) | Mode::Palette(_))
    }

    /// Whether [`Self::key`] would do something with `chord`. A client gives
    /// the diff the keys it wants ahead of its own (the umbrella's `Ctrl-p`
    /// and `?`) and leaves the rest to whatever's behind it.
    pub fn wants_key(&self, chord: KeyChord, keymap: &ModeKeymap<DiffAction>) -> bool {
        let chord = normalize_key(chord);
        match self.mode {
            Mode::Normal | Mode::Visual { .. } => {}
            // A modal mode holds the keyboard, short of the window's own
            // chords (Cmd+anything), which it has no use for.
            _ => return !chord.mods.contains(Mods::SUPER),
        }
        if self.pending.is_some() || self.count.is_some() {
            return true;
        }
        if chord.code == Key::Esc && chord.mods == Mods::NONE {
            return matches!(self.mode, Mode::Visual { .. }) || !self.query.is_empty();
        }
        let digit = matches!(chord.code, Key::Char(c) if c.is_ascii_digit() && c != '0') && chord.mods == Mods::NONE;
        digit || keymap.is_leader(chord) || keymap.dispatch(chord).is_some()
    }

    /// The status bar, in the order the wireframe has it.
    pub fn status(&self) -> String {
        if let Mode::Confirm(plan) = &self.mode {
            return format!("{} · {} y revert · n cancel", self.mode.label(), plan.prompt());
        }
        let mut parts = vec![self.mode.label().to_string(), self.view.label().to_string(), self.filter.label().to_string()];
        let files = self.changeset.files.len();
        if files > 0 {
            parts.push(match self.current_file() {
                Some(file) => format!("{}/{files}", file + 1),
                // On the description block, which is in none of them.
                None => format!("{files} {}", if files == 1 { "file" } else { "files" }),
            });
        }
        let comments = self.comments.comments.len();
        if comments > 0 {
            let noun = if comments == 1 { "comment" } else { "comments" };
            let unsent = self.comments.comments.iter().any(|c| !c.sent);
            parts.push(match (unsent, self.kind) {
                (false, _) => format!("{comments} {noun}"),
                (true, TargetKind::Workspace) => format!("{comments} {noun} (gY send to agent)"),
                (true, TargetKind::Review) => format!("{comments} {noun} (gY reject with them · gA send to the Reviewer)"),
            });
        }
        if self.comment_on_github {
            parts.push("new comments go to GitHub (C)".to_string());
        }
        if !self.query.is_empty() {
            match self.current_match() {
                Some(at) => parts.push(format!("/{} {at}/{}", self.query, self.matches.len())),
                None => parts.push(format!("/{} 0/{}", self.query, self.matches.len())),
            }
        }
        if let Some(flash) = &self.flash {
            parts.push(flash.clone());
        }
        parts.push("? help".to_string());
        parts.join(" · ")
    }

    // ---- What a client and the session tell it ------------------------------

    /// How many rows the client shows.
    pub fn set_viewport(&mut self, height: usize) {
        let image_rows = self.image_rows();
        self.height = height.max(1);
        if self.image_rows() != image_rows {
            self.refit_images();
        }
        self.keep_cursor_in_view();
    }

    /// How the client draws images, or that it can't (a terminal with no
    /// graphics). [`super::DiffSession::set_images`] reads the ones in view.
    pub fn set_image_setup(&mut self, setup: Option<ImageSetup>) {
        if self.image_setup != setup {
            self.image_setup = setup;
            self.refit_images();
        }
    }

    /// The room for images changed: lay the rows out again.
    fn refit_images(&mut self) {
        if self.previews.values().any(|p| p.versions().is_some()) {
            self.keeping_rows(|_| {});
        }
    }

    /// The files whose rows are in view, or within a screen of it.
    fn files_near_view(&self) -> Vec<u32> {
        let start = self.top.saturating_sub(self.height);
        let mut files: Vec<u32> = self
            .table
            .slice(start, self.top - start + self.height * 2)
            .iter()
            .filter(|row| !matches!(row, Row::Pr { .. }))
            .map(Row::file)
            .collect();
        files.dedup();
        files
    }

    /// The images to read now: those near the view that aren't here and
    /// haven't been asked for.
    pub fn wanted_images(&mut self) -> Vec<ImageRequest> {
        if self.image_setup.is_none() {
            return Vec::new();
        }
        let mut wanted = Vec::new();
        for file in self.files_near_view() {
            let Some(f) = self.changeset.files.get(file as usize) else { continue };
            if self.folds.file_folded(&f.path) || !image::previewable(f) {
                continue;
            }
            match self.previews.get_mut(&f.path).filter(|p| p.fingerprint == f.fingerprint) {
                Some(preview) if preview.reading || !preview.released() => continue,
                Some(preview) => preview.reading = true,
                None => {
                    let preview = Preview { fingerprint: f.fingerprint, reading: true, found: None };
                    self.previews.insert(f.path.clone(), preview);
                }
            }
            wanted.push(ImageRequest::of(&self.changeset, self.kind, f));
        }
        wanted
    }

    /// An [`ImageRequest`]'s answer. One for a change that has moved on is
    /// dropped.
    pub fn set_images(&mut self, path: &str, fingerprint: u64, versions: [ImageVersion; 2]) {
        let Some(setup) = self.image_setup else { return };
        let Some(preview) = self.previews.get_mut(path).filter(|p| p.fingerprint == fingerprint) else { return };
        let found = Preview::settle(versions.map(|version| match version {
            ImageVersion::Image(image) => match setup.check(&image) {
                Ok(()) => ImageVersion::Image(image),
                Err(why) => ImageVersion::Failed(why),
            },
            other => other,
        }));
        preview.reading = false;
        self.keeping_rows(|state| {
            if let Some(preview) = state.previews.get_mut(path) {
                preview.found = Some(found);
            }
        });
        self.release_far_images();
    }

    /// Past the budget, let go of the bytes of pictures that aren't near the
    /// view. They're read again when they are.
    fn release_far_images(&mut self) {
        let mut held: usize = self.previews.values().map(Preview::held).sum();
        if held <= IMAGE_BUDGET {
            return;
        }
        let files = &self.changeset.files;
        let near: HashSet<&str> =
            self.files_near_view().into_iter().filter_map(|f| Some(files.get(f as usize)?.path.as_str())).collect();
        for (path, preview) in &mut self.previews {
            if held <= IMAGE_BUDGET {
                return;
            }
            if near.contains(path.as_str()) {
                continue;
            }
            held -= preview.held();
            if let Some(Ok(versions)) = &mut preview.found {
                for version in versions {
                    if let ImageVersion::Image(image) = version {
                        image.release();
                    }
                }
            }
        }
    }

    /// The client couldn't decode the picture `id`: say so in its place.
    pub fn image_failed(&mut self, id: u64) {
        let is_it = |v: &ImageVersion| v.image().is_some_and(|i| i.id == id);
        if !self.previews.values().any(|p| p.versions().into_iter().flatten().any(is_it)) {
            return;
        }
        self.keeping_rows(|state| {
            for preview in state.previews.values_mut() {
                let Some(Ok(versions)) = preview.found.take_if(|found| {
                    found.as_ref().is_ok_and(|versions| versions.iter().any(is_it))
                }) else {
                    continue;
                };
                preview.found = Some(Preview::settle(versions.map(|version| {
                    if is_it(&version) {
                        ImageVersion::Failed("the file is damaged".to_string())
                    } else {
                        version
                    }
                })));
            }
        });
    }

    /// Asked to read everything again: try the images that couldn't be.
    pub(super) fn retry_images(&mut self) {
        let failed = |preview: &Preview| match &preview.found {
            None => false,
            Some(Err(_)) => true,
            Some(Ok(versions)) => versions.iter().any(|v| matches!(v, ImageVersion::Failed(_))),
        };
        if self.previews.values().any(|p| !p.reading && failed(p)) {
            self.keeping_rows(|state| state.previews.retain(|_, p| p.reading || !failed(p)));
        }
    }

    /// Switch between side by side and onion skin.
    fn toggle_image_mode(&mut self) {
        if self.image_setup.is_none() {
            self.flash = Some("This terminal doesn't show images".to_string());
            return;
        }
        let here = self.current_file().and_then(|f| self.image_preview(f as u32));
        if here.is_some_and(|preview| preview.button.is_none()) {
            self.flash = Some("There's only one version of this image to show".to_string());
            return;
        }
        self.image_mode = self.image_mode.other();
        self.keeping_rows(|_| {});
        self.flash = Some(format!("Images: {}", self.image_mode.label()));
    }

    /// Scroll the view without moving past the rows. The cursor stays in view.
    pub fn scroll_by(&mut self, rows: isize) {
        let max = self.max_top();
        self.top = self.top.saturating_add_signed(rows).min(max);
        let bottom = self.top + self.height.saturating_sub(1);
        self.cursor = self.cursor.clamp(self.top, bottom.min(self.table.len().saturating_sub(1)));
    }

    /// Put the cursor on a row (a click).
    pub fn click_row(&mut self, row: usize) {
        if row < self.table.len() {
            self.cursor = row;
            self.col = 0;
            self.keep_cursor_in_view();
        }
    }

    /// Jump to a file (a click in the file list, the palette).
    pub fn goto_file(&mut self, file: usize) {
        self.reveal_file(file);
        if let Some(row) = self.table.file_rows.get(file) {
            self.cursor = *row as usize;
            self.col = 0;
            self.top = self.cursor.min(self.max_top());
        }
    }

    /// Show the file list, or not.
    pub fn set_file_list(&mut self, open: bool) {
        self.file_list = open;
    }

    /// Mark `file`'s changes viewed, or not (the check in a file list).
    pub fn set_viewed(&mut self, file: usize, viewed: bool) -> Vec<DiffEffect> {
        let Some(f) = self.changeset.files.get(file) else { return Vec::new() };
        let op = if viewed {
            ViewedOp::Mark { path: f.path.clone(), fingerprint: f.fingerprint }
        } else {
            ViewedOp::Unmark { path: f.path.clone() }
        };
        self.viewed.apply(&op);
        vec![DiffEffect::SaveViewed(op)]
    }

    /// A new changeset arrived: the rows change under the cursor, which stays
    /// on the same line if it's still there. So does a selection.
    pub fn set_changeset(&mut self, changeset: Arc<Changeset>) {
        let held = self.hold();
        let (top_offset, had_rows) = (self.cursor.saturating_sub(self.top), !self.table.is_empty());
        let same_files = self.changeset.files.len() == changeset.files.len();
        self.changeset = changeset;
        self.base.loaded(&self.changeset.against);
        self.highlights.clear();
        self.blame.clear();
        let changeset = &self.changeset;
        self.previews.retain(|path, preview| {
            let file = changeset.file_index(path).map(|f| &changeset.files[f]);
            file.is_some_and(|f| f.fingerprint == preview.fingerprint)
        });
        self.loading = false;
        self.error = None;
        self.place_threads();
        if !self.query.is_empty() {
            self.matches = search(&self.changeset, &self.query);
            self.current_match = None;
        }
        self.rebuild();
        self.put_back(&held);
        if had_rows && same_files {
            self.top = self.cursor.saturating_sub(top_offset).min(self.max_top());
        }
        self.keep_cursor_in_view();
    }

    /// Reading failed, with why. What's on show stays. A read against a newly
    /// picked base that fails takes the pick back, and the header says why.
    pub fn set_error(&mut self, error: String) {
        self.loading = false;
        if let Some(asked) = self.base.asked.clone() {
            self.base.refused(asked, error.clone(), &self.changeset.against);
            if !self.table.is_empty() {
                return;
            }
        }
        self.error = Some(error);
    }

    /// The backend's default base arrived.
    pub fn set_default_base(&mut self, default: DefaultBase) {
        self.base.set_default(default);
        self.update_base_palette();
    }

    /// The branches a base picker lists, or why they couldn't be.
    pub fn set_branches(&mut self, branches: Result<BranchList, String>) {
        self.base.listing = false;
        self.base.branches = Some(branches);
        self.update_base_palette();
    }

    /// A base picker that's open shows what's known now.
    fn update_base_palette(&mut self) {
        let choices = self.base_choices();
        if let Mode::Palette(palette) = &mut self.mode {
            if palette.mode == PaletteMode::Bases {
                palette.bases = choices;
            }
        }
    }

    fn base_choices(&self) -> super::palette::BaseChoices {
        super::palette::BaseChoices {
            default: self.base.default.clone(),
            shown: self.changeset.against.clone(),
            branches: self.base.branches.clone(),
        }
    }

    /// Compare with `name` (a branch, or a ref typed in). The scope goes back
    /// to all the changes: a base changes which commits there are.
    pub fn choose_base(&mut self, name: &str) -> Vec<DiffEffect> {
        let shown = self.changeset.against.clone();
        match self.base.choose(name, &shown) {
            Err(why) => {
                self.flash = Some(why);
                Vec::new()
            }
            Ok(None) => Vec::new(),
            Ok(Some(base)) => {
                self.loading = true;
                vec![DiffEffect::LoadBase(base)]
            }
        }
    }

    /// When the default moved under a view following it (the PR's base came),
    /// read against the new one. The session asks after each batch of answers.
    pub fn follow_default(&mut self) -> Vec<DiffEffect> {
        if self.loading {
            return Vec::new();
        }
        match self.base.drift(&self.changeset.against) {
            Some(base) => {
                self.base.asked = Some(base.clone());
                self.loading = true;
                vec![DiffEffect::LoadBase(base)]
            }
            None => Vec::new(),
        }
    }

    /// The task's comments as stored (a save's answer, another client's).
    pub fn set_comments(&mut self, doc: CommentDoc) {
        if doc == self.comments {
            return;
        }
        let held = self.hold();
        self.comments = doc;
        self.place_threads();
        self.rebuild();
        self.put_back(&held);
        self.keep_cursor_in_view();
    }

    /// What looking up the task's pull request found.
    pub fn set_pr_lookup(&mut self, lookup: Result<Option<IssuePr>, String>) {
        self.keeping_view(|state| state.pr.set_lookup(lookup));
        if !self.pr.shows() {
            self.comment_on_github = false;
        }
    }

    /// What a read of the pull request found. The rows change above and among
    /// what's on show, so the view stays on the same text.
    pub fn set_pr_details(&mut self, details: Result<Arc<PrDetails>, String>) {
        // An open PR's base is what it merges into: the diff's default.
        if let Ok(d) = &details {
            if d.state == shelbi_core::PrState::Open {
                self.base.adopt_pr(d.number, &d.base);
                self.update_base_palette();
            }
        }
        self.keeping_view(|state| state.pr.set_details(details));
    }

    /// Change the threads or the block, with the cursor on the same text at the
    /// same height in the view.
    fn keeping_view(&mut self, change: impl FnOnce(&mut Self)) {
        self.keeping_rows(|state| {
            change(state);
            state.place_threads();
        });
    }

    /// Change what the rows are built from and build them again, with the
    /// cursor and a selection on the same text at the same height in the view.
    fn keeping_rows(&mut self, change: impl FnOnce(&mut Self)) {
        let held = self.hold();
        let offset = self.cursor.saturating_sub(self.top);
        // Nobody has moved yet: the block that just came is what they should see.
        let at_start = self.cursor == 0 && self.top == 0 && held.selection.is_none();
        change(self);
        self.rebuild();
        if at_start {
            return;
        }
        self.put_back(&held);
        self.top = self.cursor.saturating_sub(offset).min(self.max_top());
        self.keep_cursor_in_view();
    }

    /// How a change to the pull request went. Words GitHub refused aren't lost:
    /// a new comment stays as a local one, and a reply or a review goes back to
    /// its editor (or to the clipboard if something else has the keyboard now).
    pub fn pr_written(&mut self, change: PrWrite, result: Result<String, String>) -> Vec<DiffEffect> {
        let why = match result {
            Ok(done) => {
                self.flash = Some(done);
                return Vec::new();
            }
            Err(why) => why,
        };
        match change {
            PrWrite::Resolve { .. } => {
                self.flash = Some(format!("GitHub didn't take that: {why}"));
                Vec::new()
            }
            PrWrite::AddThread { anchor, body } => {
                self.flash = Some(format!("Kept as a local comment: {why}"));
                let comment = Comment {
                    id: super::comments::fresh_id(),
                    anchor,
                    author: self.author.clone(),
                    body,
                    created_at: Utc::now(),
                    replies: Vec::new(),
                    sent: false,
                };
                let op = CommentOp::Add(comment);
                self.apply_comment_op(&op);
                vec![DiffEffect::SaveComment(op)]
            }
            PrWrite::Reply { thread, body } => {
                self.back_to_draft(DraftTarget::GithubReply { thread }, body, &why)
            }
            PrWrite::SubmitReview { event, body } => {
                self.back_to_draft(DraftTarget::Review { event }, body, &why)
            }
        }
    }

    /// The editor again with `text`, saying why it's back. If a mode has the
    /// keyboard, the words go to the clipboard instead of taking it away.
    fn back_to_draft(&mut self, target: DraftTarget, text: String, why: &str) -> Vec<DiffEffect> {
        if matches!(self.mode, Mode::Normal) {
            self.flash = Some(format!("GitHub didn't take that: {why}"));
            self.mode = Mode::Comment(Box::new(CommentDraft::new(target, &text)));
            return Vec::new();
        }
        self.flash = Some(format!("GitHub didn't take that, so your words are on the clipboard: {why}"));
        vec![DiffEffect::Yank(text)]
    }

    /// The task's viewed marks as stored.
    pub fn set_viewed_doc(&mut self, doc: ViewedDoc) {
        self.viewed = doc;
    }

    pub fn set_blame(&mut self, path: String, blame: Vec<BlameLine>) {
        self.blame.insert(path, Arc::new(blame));
    }

    /// A file's highlights arrived.
    pub fn set_highlights(&mut self, file: u32, highlights: Arc<FileHighlights>) {
        self.highlights.insert(file, highlights);
    }

    /// One line for the status bar, until the next key: what a client did
    /// with an effect.
    pub fn set_flash(&mut self, line: impl Into<String>) {
        self.flash = Some(line.into());
    }

    /// `ids` were delivered to the agent.
    pub fn mark_sent(&mut self, ids: Vec<String>) -> Vec<DiffEffect> {
        let op = CommentOp::MarkSent { ids };
        self.apply_comment_op(&op);
        vec![DiffEffect::SaveComment(op)]
    }

    /// How a message with `ids` went. Comments that didn't get there stay
    /// unsent, so `gY` sends them again.
    pub fn agent_sent(&mut self, ids: Vec<String>, result: Result<AgentDelivery, String>) -> Vec<DiffEffect> {
        self.sending = false;
        let delivery = match result {
            Ok(delivery) => delivery,
            Err(e) => {
                self.flash = Some(format!("Couldn't send the comments: {e}"));
                return Vec::new();
            }
        };
        let (count, noun) = (ids.len(), if ids.len() == 1 { "comment" } else { "comments" });
        let who = self.agent_name();
        self.flash = Some(match delivery {
            AgentDelivery::Submitted => format!("Sent {count} {noun} to {who}"),
            AgentDelivery::Queued => format!("Queued {count} {noun} for {who}: it's mid-turn"),
            AgentDelivery::Unverified => format!("Sent {count} {noun} to {who} (this agent can't confirm it)"),
        });
        self.mark_sent(ids)
    }

    /// A revert's check came back: ask, or say why not. A key pressed while it
    /// was out wins over the question.
    pub fn revert_planned(&mut self, result: Result<RevertPlan, String>) {
        match result {
            Ok(plan) if matches!(self.mode, Mode::Normal | Mode::Visual { .. }) => {
                self.flash = None;
                self.mode = Mode::Confirm(Box::new(plan));
            }
            Ok(_) => {}
            Err(e) => self.flash = Some(e),
        }
    }

    /// A revert finished: what happened, or why it couldn't.
    pub fn reverted(&mut self, result: Result<String, String>) {
        self.flash = Some(match result {
            Ok(done) => done,
            Err(e) => e,
        });
    }

    fn agent_name(&self) -> &'static str {
        match self.kind {
            TargetKind::Workspace => "the agent",
            TargetKind::Review => "the Reviewer",
        }
    }

    // ---- Keys ----------------------------------------------------------------

    /// A key. The answers are for the client to carry out, in order.
    pub fn key(&mut self, chord: KeyChord, keymap: &ModeKeymap<DiffAction>) -> Vec<DiffEffect> {
        let chord = normalize_key(chord);
        self.flash = None;
        let was_confirming = std::mem::take(&mut self.confirm_clear);
        match &mut self.mode {
            Mode::Normal | Mode::Visual { .. } => {}
            Mode::Search { .. } => return self.key_search(chord),
            Mode::Find { .. } => return self.key_find(chord),
            Mode::Comment(_) => return self.key_comment(chord),
            Mode::Palette(_) => return self.key_palette(chord),
            Mode::Confirm(_) => return self.key_confirm(chord),
            Mode::PrInfo { .. } => return self.key_pr_info(chord),
            Mode::Help { scroll } => {
                match chord.code {
                    Key::Char('j') | Key::Down => *scroll += 1,
                    Key::Char('k') | Key::Up => *scroll = scroll.saturating_sub(1),
                    _ => self.mode = Mode::Normal,
                }
                return Vec::new();
            }
        }
        // Esc lets go of what's held: a first key, a count, a selection, a
        // search's marks.
        if chord.code == Key::Esc && chord.mods == Mods::NONE {
            if self.pending.take().is_none() && self.count.take().is_none() {
                if matches!(self.mode, Mode::Visual { .. }) {
                    self.mode = Mode::Normal;
                } else {
                    self.clear_search();
                }
            }
            return Vec::new();
        }
        let bound = match self.pending.take() {
            Some(first) => keymap.dispatch(chord.after(first)),
            None => {
                if self.take_count_digit(chord, keymap) {
                    return Vec::new();
                }
                if keymap.is_leader(chord) {
                    self.pending = Some(chord);
                    return Vec::new();
                }
                keymap.dispatch(chord)
            }
        };
        let count = self.count.take();
        let Some(action) = bound else { return Vec::new() };
        if action == DiffAction::ClearComments {
            self.confirm_clear = was_confirming;
        }
        self.apply(action, count)
    }

    /// A digit starts or adds to a count, unless the keymap binds it.
    fn take_count_digit(&mut self, chord: KeyChord, keymap: &ModeKeymap<DiffAction>) -> bool {
        let Key::Char(c) = chord.code else { return false };
        let Some(digit) = c.to_digit(10) else { return false };
        if chord.mods != Mods::NONE || keymap.dispatch(chord).is_some() || (digit == 0 && self.count.is_none()) {
            return false;
        }
        self.count = Some(self.count.unwrap_or(0).saturating_mul(10).saturating_add(digit as usize).min(100_000));
        true
    }

    /// The panel's keys, as Skim's: `j` `k`, `Ctrl-d` `Ctrl-u`, `g` `G`, `r`
    /// reads it again, and `i`, `q` or `Esc` closes it.
    fn key_pr_info(&mut self, chord: KeyChord) -> Vec<DiffEffect> {
        let Mode::PrInfo { scroll } = self.mode else { return Vec::new() };
        let last = self.pr_info_rows().len().saturating_sub(self.pr_info_height);
        let page = (self.pr_info_height / 2).max(1);
        let ctrl = chord.mods.contains(Mods::CONTROL);
        let shift = chord.mods.contains(Mods::SHIFT);
        let to = match chord.code {
            Key::Char('d') if ctrl => scroll + page,
            Key::Char('u') if ctrl => scroll.saturating_sub(page),
            Key::Char('j') | Key::Down => scroll + 1,
            Key::Char('k') | Key::Up => scroll.saturating_sub(1),
            Key::Char('g') if shift => last,
            Key::Char('g') => 0,
            Key::Char('r') => return vec![DiffEffect::Refresh],
            Key::Char('i' | 'q') | Key::Esc => {
                self.mode = Mode::Normal;
                return Vec::new();
            }
            _ => scroll,
        };
        self.mode = Mode::PrInfo { scroll: to.min(last) };
        Vec::new()
    }

    /// `y` or `Enter` goes ahead. Anything else keeps the work.
    fn key_confirm(&mut self, chord: KeyChord) -> Vec<DiffEffect> {
        let Mode::Confirm(plan) = std::mem::replace(&mut self.mode, Mode::Normal) else { return Vec::new() };
        let plain = chord.mods == Mods::NONE;
        if plain && matches!(chord.code, Key::Char('y') | Key::Enter) {
            self.flash = Some(format!("Reverting {}…", plan.label));
            return vec![DiffEffect::Revert(*plan)];
        }
        self.flash = Some("Not reverted".to_string());
        Vec::new()
    }

    fn key_search(&mut self, chord: KeyChord) -> Vec<DiffEffect> {
        let Mode::Search { query } = &mut self.mode else { return Vec::new() };
        let plain = !chord.mods.intersects(Mods::CONTROL | Mods::ALT | Mods::SUPER);
        match chord.code {
            Key::Esc => self.mode = Mode::Normal,
            Key::Enter => {
                let query = std::mem::take(query);
                self.mode = Mode::Normal;
                self.run_search(query);
            }
            Key::Backspace => {
                query.pop();
            }
            Key::Char(c) if plain => query.push(with_shift(c, chord.mods)),
            _ => {}
        }
        Vec::new()
    }

    /// Run `query` and go to its first match after the cursor.
    pub fn run_search(&mut self, query: String) {
        self.query = query;
        self.matches = search(&self.changeset, &self.query);
        self.current_match = None;
        if self.query.is_empty() {
            return;
        }
        if self.matches.is_empty() {
            self.flash = Some(format!("Nothing matches {}", self.query));
            return;
        }
        self.goto_next_match(true, 1);
    }

    fn clear_search(&mut self) {
        self.query.clear();
        self.matches.clear();
        self.current_match = None;
    }

    fn key_find(&mut self, chord: KeyChord) -> Vec<DiffEffect> {
        let Mode::Find { kind, count } = self.mode else { return Vec::new() };
        self.mode = Mode::Normal;
        if let (Key::Char(c), false) = (chord.code, chord.mods.intersects(Mods::CONTROL | Mods::ALT | Mods::SUPER)) {
            let c = with_shift(c, chord.mods);
            self.last_find = Some((kind, c));
            self.find(kind, c, count);
        }
        Vec::new()
    }

    fn key_comment(&mut self, chord: KeyChord) -> Vec<DiffEffect> {
        let Mode::Comment(draft) = &mut self.mode else { return Vec::new() };
        if let DraftTarget::Review { event } = &mut draft.target {
            match chord.code {
                Key::Tab => {
                    *event = event.next();
                    return Vec::new();
                }
                Key::BackTab => {
                    *event = event.prev();
                    return Vec::new();
                }
                _ => {}
            }
        }
        match draft.key(typed(chord)) {
            DraftStep::Editing => Vec::new(),
            DraftStep::Cancel => {
                self.mode = Mode::Normal;
                Vec::new()
            }
            DraftStep::Save => {
                let (target, text) = (draft.target.clone(), draft.text());
                // GitHub would refuse it: the editor's the place to say so.
                if let DraftTarget::Review { event } = target {
                    if event.needs_body() && text.is_empty() {
                        self.flash = Some(format!("{} needs some words: Tab to Approve without any", event.label()));
                        return Vec::new();
                    }
                    self.mode = Mode::Normal;
                    self.flash = Some("Submitting the review…".to_string());
                    return vec![DiffEffect::PrWrite(PrWrite::SubmitReview { event, body: text })];
                }
                self.mode = Mode::Normal;
                self.save_draft(target, text)
            }
        }
    }

    fn save_draft(&mut self, target: DraftTarget, text: String) -> Vec<DiffEffect> {
        if text.is_empty() {
            return Vec::new();
        }
        let id = super::comments::fresh_id();
        let (op, focus) = match target {
            DraftTarget::GithubNew(anchor) => {
                self.flash = Some("Adding it to your pending review…".to_string());
                return vec![DiffEffect::PrWrite(PrWrite::AddThread { anchor, body: text })];
            }
            DraftTarget::GithubReply { thread } => {
                self.flash = Some("Replying on GitHub…".to_string());
                return vec![DiffEffect::PrWrite(PrWrite::Reply { thread, body: text })];
            }
            // Only a review saves with no words, and `key_comment` sent it.
            DraftTarget::Review { .. } => return Vec::new(),
            DraftTarget::New(anchor) => {
                let comment = Comment {
                    id: id.clone(),
                    anchor,
                    author: self.author.clone(),
                    body: text,
                    created_at: Utc::now(),
                    replies: Vec::new(),
                    sent: false,
                };
                (CommentOp::Add(comment), Some(id))
            }
            DraftTarget::Edit { id, reply } => (CommentOp::Edit { id, reply, body: text }, None),
            DraftTarget::Reply { id: thread } => {
                self.expanded.insert(thread.clone());
                let reply = CommentReply { id, author: self.author.clone(), body: text, created_at: Utc::now() };
                (CommentOp::Reply { id: thread.clone(), reply }, Some(thread))
            }
        };
        self.apply_comment_op(&op);
        if let Some(id) = focus {
            if let Some(row) = self.thread_row(&id) {
                self.cursor = row;
                self.keep_cursor_in_view();
            }
        }
        vec![DiffEffect::SaveComment(op)]
    }

    /// Apply `op` here. The rows change with it.
    fn apply_comment_op(&mut self, op: &CommentOp) {
        let held = self.hold();
        self.comments.apply(op);
        self.place_threads();
        self.rebuild();
        self.put_back(&held);
        self.keep_cursor_in_view();
    }

    fn key_palette(&mut self, chord: KeyChord) -> Vec<DiffEffect> {
        let Mode::Palette(palette) = &mut self.mode else { return Vec::new() };
        match palette.key(typed(chord), &self.changeset) {
            PaletteStep::Stay => Vec::new(),
            PaletteStep::Close => {
                self.mode = Mode::Normal;
                Vec::new()
            }
            PaletteStep::Choose(target) => {
                self.mode = Mode::Normal;
                match target {
                    PaletteTarget::File(file) => {
                        self.goto_file(file);
                        Vec::new()
                    }
                    // The palette's Refresh is a refresh, wherever the cursor is.
                    PaletteTarget::Action(DiffAction::ReplyOrRefresh) => vec![DiffEffect::Refresh],
                    PaletteTarget::Action(action) => self.apply(action, None),
                    PaletteTarget::Scope(scope) => self.choose_scope(scope),
                    PaletteTarget::Base(name) => self.choose_base(&name),
                    PaletteTarget::Nothing => Vec::new(),
                }
            }
        }
    }

    /// The base picker. Its branches are read on a worker the first time, and
    /// again each time it opens, so a branch made since shows.
    fn open_base_picker(&mut self) -> Vec<DiffEffect> {
        let mut palette = DiffPalette::new(PaletteMode::Bases);
        palette.bases = self.base_choices();
        self.mode = Mode::Palette(palette);
        self.list_branches()
    }

    /// Read the branches a base picker lists, unless a read is out.
    pub fn list_branches(&mut self) -> Vec<DiffEffect> {
        if self.base.listing {
            return Vec::new();
        }
        self.base.listing = true;
        vec![DiffEffect::ListBranches]
    }

    /// Take a base or commit picker that was just opened out of the palette, for
    /// a client that has a dropdown for it ([`Self::base_items`],
    /// [`Self::commit_items`]): which one, the mode back to normal.
    pub fn take_picker(&mut self) -> Option<PaletteMode> {
        let Mode::Palette(palette) = &self.mode else { return None };
        let picker = palette.mode;
        if !matches!(picker, PaletteMode::Bases | PaletteMode::Commits) {
            return None;
        }
        self.mode = Mode::Normal;
        Some(picker)
    }

    /// The rows of the base picker, the base on show marked.
    pub fn base_items(&self) -> Vec<PaletteItem> {
        super::palette::base_items(&self.base_choices())
    }

    /// The rows of the commit picker.
    pub fn commit_items(&self) -> Vec<PaletteItem> {
        super::palette::commit_items(&self.changeset)
    }

    /// Choose the palette's row `index`, as if it were selected and Enter
    /// pressed (a click).
    pub fn palette_choose(&mut self, index: usize) -> Vec<DiffEffect> {
        let Mode::Palette(palette) = &mut self.mode else { return Vec::new() };
        palette.selected = index;
        self.key_palette(KeyChord::new(Key::Enter, Mods::NONE))
    }

    /// Read another commit's changes (`Commits: all ▾`). Comments stay, shown
    /// where their lines are in it.
    pub fn choose_scope(&mut self, scope: CommitScope) -> Vec<DiffEffect> {
        if self.changeset.scope == scope && !self.loading {
            return Vec::new();
        }
        self.loading = true;
        vec![DiffEffect::LoadScope(scope)]
    }

    // ---- Actions -------------------------------------------------------------

    /// Do `action`, `count` times where that means something. Exposed so a
    /// menu or a button does what the key does.
    pub fn apply(&mut self, action: DiffAction, count: Option<usize>) -> Vec<DiffEffect> {
        let n = count.unwrap_or(1).max(1);
        match action {
            DiffAction::CursorDown => self.move_cursor(n as isize),
            DiffAction::CursorUp => self.move_cursor(-(n as isize)),
            DiffAction::PrevFile => self.step_file(-(n as isize)),
            DiffAction::NextFile => self.step_file(n as isize),
            DiffAction::PageDown => self.page(self.height.saturating_mul(n) as isize),
            DiffAction::PageUp => self.page(-(self.height.saturating_mul(n) as isize)),
            DiffAction::HalfPageDown => self.page((self.height / 2).max(1).saturating_mul(n) as isize),
            DiffAction::HalfPageUp => self.page(-((self.height / 2).max(1).saturating_mul(n) as isize)),
            DiffAction::Top => {
                self.cursor = 0;
                self.col = 0;
                self.top = 0;
            }
            DiffAction::Bottom => {
                self.cursor = self.table.len().saturating_sub(1);
                self.col = 0;
                self.keep_cursor_in_view();
            }
            DiffAction::CenterViewport => {
                self.top = self.cursor.saturating_sub(self.height / 2).min(self.max_top());
            }
            DiffAction::CenterCursor => {
                let middle = self.top + self.height / 2;
                self.cursor = middle.min(self.table.len().saturating_sub(1));
                self.col = 0;
            }
            DiffAction::NextChange => self.jump(n, true, Self::is_change_start),
            DiffAction::PrevChange => self.jump(n, false, Self::is_change_start),
            DiffAction::NextComment => self.jump(n, true, Self::is_thread_head),
            DiffAction::PrevComment => self.jump(n, false, Self::is_thread_head),
            DiffAction::NextEmptyLine => self.jump(n, true, Self::is_empty_line),
            DiffAction::PrevEmptyLine => self.jump(n, false, Self::is_empty_line),
            DiffAction::FindForward => self.mode = Mode::Find { kind: FindKind::Forward, count: n },
            DiffAction::FindBackward => self.mode = Mode::Find { kind: FindKind::Backward, count: n },
            DiffAction::TillForward => self.mode = Mode::Find { kind: FindKind::TillForward, count: n },
            DiffAction::TillBackward => self.mode = Mode::Find { kind: FindKind::TillBackward, count: n },
            DiffAction::RepeatFind => {
                if let Some((kind, c)) = self.last_find {
                    self.find(kind, c, n);
                }
            }
            DiffAction::Search => self.mode = Mode::Search { query: String::new() },
            DiffAction::NextMatch => self.goto_next_match(true, n),
            DiffAction::PrevMatch => self.goto_next_match(false, n),
            DiffAction::FilePalette => self.mode = Mode::Palette(DiffPalette::new(PaletteMode::Files).for_kind(self.kind)),
            DiffAction::CommandPalette => self.mode = Mode::Palette(DiffPalette::new(PaletteMode::Commands).for_kind(self.kind)),
            DiffAction::Help => self.mode = Mode::Help { scroll: 0 },
            DiffAction::ToggleSplit => {
                self.view = match self.view {
                    ViewMode::Unified => ViewMode::Split,
                    ViewMode::Split => ViewMode::Unified,
                };
                self.reflow();
            }
            DiffAction::ToggleImageMode => self.toggle_image_mode(),
            DiffAction::NextHunkFilter => {
                self.filter = self.filter.next();
                self.reflow();
            }
            DiffAction::PrevHunkFilter => {
                self.filter = self.filter.prev();
                self.reflow();
            }
            DiffAction::ToggleBlame => return self.toggle_blame(),
            DiffAction::ToggleHunkFold => self.fold_hunk(None),
            DiffAction::CloseHunkFold => self.fold_hunk(Some(true)),
            DiffAction::OpenHunkFold => self.fold_hunk(Some(false)),
            DiffAction::CloseFileFold => self.fold_file(true),
            DiffAction::OpenFileFold => self.fold_file(false),
            DiffAction::CloseAllFolds => {
                self.folds.files = self.changeset.files.iter().map(|f| f.path.clone()).collect();
                self.reflow();
            }
            DiffAction::OpenAllFolds => {
                self.folds.clear();
                self.reflow();
            }
            DiffAction::VisualSelect => {
                self.mode = match self.mode {
                    Mode::Visual { .. } => Mode::Normal,
                    _ => Mode::Visual { anchor: self.cursor },
                };
            }
            DiffAction::Comment => return self.comment(),
            DiffAction::ReplyOrRefresh => return self.reply_or_refresh(),
            DiffAction::ToggleThread => self.toggle_thread(),
            DiffAction::DeleteComment => return self.delete_comment(),
            DiffAction::ClearComments => return self.clear_comments(),
            DiffAction::Yank => return self.yank(),
            DiffAction::YankAll => {
                if self.comments.comments.is_empty() {
                    self.flash = Some("No comments to yank".to_string());
                    return Vec::new();
                }
                return vec![DiffEffect::Yank(format_comments(&self.comments.comments))];
            }
            DiffAction::SendToAgent => return self.send_comments(self.kind == TargetKind::Review),
            DiffAction::SendToReviewer => {
                if self.kind == TargetKind::Review {
                    return self.send_comments(false);
                }
                self.flash = Some("There's no Reviewer here: gY sends to this workspace's agent".to_string());
            }
            DiffAction::RevertHunk => return self.revert(false),
            DiffAction::RevertFile => return self.revert(true),
            DiffAction::OpenInEditor => return self.open_in_editor(),
            DiffAction::ToggleViewed => {
                let Some(file) = self.current_file() else { return Vec::new() };
                let viewed = !self.is_viewed(&self.changeset.files[file].clone());
                return self.set_viewed(file, viewed);
            }
            DiffAction::PickCommit => self.mode = Mode::Palette(DiffPalette::new(PaletteMode::Commits)),
            DiffAction::PickBase => return self.open_base_picker(),
            DiffAction::ToggleFileList => self.file_list = !self.file_list,
            DiffAction::ToggleResolved => return self.toggle_resolved(),
            DiffAction::ToggleCommentTarget => self.toggle_comment_target(),
            DiffAction::SubmitReview => self.start_review(),
            DiffAction::PrInfo => {
                if self.pr.shows() {
                    self.mode = Mode::PrInfo { scroll: 0 };
                } else {
                    self.flash = Some(NO_PR.to_string());
                }
            }
        }
        Vec::new()
    }

    /// `x`: resolve the GitHub thread here, or reopen it.
    fn toggle_resolved(&mut self) -> Vec<DiffEffect> {
        let thread = self.thread_at_cursor().and_then(|(comment, _)| self.github_thread(comment));
        let Some(thread) = thread else {
            self.flash = Some("Move onto a GitHub thread to resolve it".to_string());
            return Vec::new();
        };
        let change = PrWrite::Resolve { thread: thread.id.clone(), resolved: !thread.resolved };
        self.flash = Some(if thread.resolved { "Reopening the thread…" } else { "Resolving the thread…" }.to_string());
        vec![DiffEffect::PrWrite(change)]
    }

    /// `C`: where new comments go.
    fn toggle_comment_target(&mut self) {
        if self.comment_on_github {
            self.comment_on_github = false;
            self.flash = Some("New comments stay here".to_string());
            return;
        }
        match self.pr_needed() {
            Ok(_) => {
                self.comment_on_github = true;
                self.flash = Some("New comments go to your pending review on GitHub".to_string());
            }
            Err(why) => self.flash = Some(why),
        }
    }

    /// `R`: the review's editor.
    fn start_review(&mut self) {
        match self.pr_needed() {
            Ok(_) => {
                let target = DraftTarget::Review { event: ReviewEvent::Comment };
                self.mode = Mode::Comment(Box::new(CommentDraft::new(target, "")));
            }
            Err(why) => self.flash = Some(why),
        }
    }

    /// The pull request, or why there's nothing to write to.
    fn pr_needed(&self) -> Result<&PrDetails, String> {
        match (&self.pr.details, &self.pr.why) {
            (Some(details), _) => Ok(details),
            (None, Some(why)) => Err(format!("The pull request isn't here: {why}")),
            (None, None) if self.pr.shows() => Err("Still reading the pull request".to_string()),
            (None, None) => Err(NO_PR.to_string()),
        }
    }

    fn max_top(&self) -> usize {
        self.table.len().saturating_sub(self.height)
    }

    fn keep_cursor_in_view(&mut self) {
        let last = self.table.len().saturating_sub(1);
        self.cursor = self.cursor.min(last);
        if self.cursor < self.top {
            self.top = self.cursor;
        } else if self.cursor >= self.top + self.height {
            self.top = self.cursor + 1 - self.height;
        }
        self.top = self.top.min(self.max_top());
    }

    fn move_cursor(&mut self, by: isize) {
        let last = self.table.len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(by).min(last);
        self.col = 0;
        self.keep_cursor_in_view();
    }

    /// Move the cursor and the view together.
    fn page(&mut self, by: isize) {
        let last = self.table.len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(by).min(last);
        self.col = 0;
        self.top = self.top.saturating_add_signed(by).min(self.max_top());
        self.keep_cursor_in_view();
    }

    fn step_file(&mut self, by: isize) {
        let Some(file) = self.current_file() else {
            // On the description block, the first file is next.
            if by > 0 {
                self.goto_file(by as usize - 1);
            }
            return;
        };
        let last = self.changeset.files.len().saturating_sub(1);
        self.goto_file(file.saturating_add_signed(by).min(last));
    }

    /// The first (or next) row where `test` holds, repeated `n` times. A jump
    /// past the last one stays put.
    fn jump(&mut self, n: usize, forward: bool, test: fn(&DiffState, usize) -> bool) {
        for _ in 0..n {
            let found = if forward {
                (self.cursor + 1..self.table.len()).find(|r| test(self, *r))
            } else {
                (0..self.cursor).rev().find(|r| test(self, *r))
            };
            match found {
                Some(row) => {
                    self.cursor = row;
                    self.col = 0;
                }
                None => break,
            }
        }
        self.keep_cursor_in_view();
    }

    /// A changed line's kind in a row, unified or split.
    fn row_changed(&self, row: &Row) -> bool {
        match *row {
            Row::Line { file, hunk, line } => {
                self.line(file, hunk, line).is_some_and(|l| l.kind != LineKind::Context)
            }
            Row::Split { file, hunk, old, new } => [old, new]
                .into_iter()
                .flatten()
                .any(|at| self.line(file, hunk, at).is_some_and(|l| l.kind != LineKind::Context)),
            Row::Image { .. } => true,
            _ => false,
        }
    }

    /// The first row of a run of changed lines. A thread between two changed
    /// lines doesn't start a new run.
    fn is_change_start(&self, at: usize) -> bool {
        let Some(row) = self.table.rows.get(at) else { return false };
        if !self.row_changed(row) {
            return false;
        }
        let mut before = at;
        while before > 0 {
            before -= 1;
            let prior = &self.table.rows[before];
            if matches!(prior, Row::Thread { .. }) {
                continue;
            }
            return !self.row_changed(prior);
        }
        true
    }

    fn is_thread_head(&self, at: usize) -> bool {
        matches!(self.table.rows.get(at), Some(Row::Thread { part: ThreadPart::Head, .. }))
    }

    fn is_empty_line(&self, at: usize) -> bool {
        match self.table.rows.get(at) {
            Some(row @ (Row::Line { .. } | Row::Split { .. })) => {
                self.row_line(row).is_some_and(|l| l.text.trim().is_empty())
            }
            _ => false,
        }
    }

    /// The line a row is about: its only line, or a split row's new side.
    fn row_line(&self, row: &Row) -> Option<&DiffLine> {
        match *row {
            Row::Line { file, hunk, line } => self.line(file, hunk, line),
            Row::Split { file, hunk, old, new } => self.line(file, hunk, new.or(old)?),
            _ => None,
        }
    }

    /// Move to the `count`th `c` from the cursor, in the line under it. Nothing
    /// to find moves nothing. A till already against its character skips it, so
    /// `;` keeps going.
    fn find(&mut self, kind: FindKind, c: char, count: usize) {
        let Some(row) = self.table.rows.get(self.cursor).copied() else { return };
        let Some(text) = self.row_line(&row).map(|l| l.text.clone()) else { return };
        let mut at = self.col.min(text.len());
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        let forward = matches!(kind, FindKind::Forward | FindKind::TillForward);
        let till = matches!(kind, FindKind::TillForward | FindKind::TillBackward);
        let mut from = at;
        if till {
            if forward && text[char_after(&text, at, 1)..].starts_with(c) {
                from = char_after(&text, at, 1);
            }
            if !forward && text[..at].ends_with(c) {
                from = char_before(&text, at);
            }
        }
        for _ in 0..count {
            let hit = if forward {
                let start = char_after(&text, from, 1);
                text[start..].find(c).map(|o| start + o)
            } else {
                text[..from].rfind(c)
            };
            let Some(hit) = hit else { return };
            from = hit;
        }
        self.col = match (forward, till) {
            (_, false) => from,
            (true, true) => char_before(&text, from),
            (false, true) => char_after(&text, from, 1),
        };
    }

    fn goto_next_match(&mut self, forward: bool, n: usize) {
        if self.matches.is_empty() {
            self.flash = Some(if self.query.is_empty() {
                "Nothing to search for: press /".to_string()
            } else {
                format!("Nothing matches {}", self.query)
            });
            return;
        }
        let total = self.matches.len();
        // With no current match, the first step lands on the nearest one.
        let (from, steps) = match self.current_match {
            Some(current) => (current, n),
            None => (self.first_match_from_cursor(forward), n - 1),
        };
        let steps = steps % total;
        self.current_match = Some(if forward { from + steps } else { from + total - steps } % total);
        self.goto_current_match();
    }

    /// The match to start from when there's no current one: the first at or
    /// after the cursor going forward, the last before it going back.
    fn first_match_from_cursor(&self, forward: bool) -> usize {
        let total = self.matches.len();
        let here = self.table.rows.get(self.cursor).map_or((0, 0, 0), |row| match *row {
            Row::Line { file, hunk, line } => (file, hunk, line),
            Row::Split { file, hunk, old, new } => (file, hunk, new.or(old).unwrap_or(0)),
            Row::Hunk { file, hunk, .. } => (file, hunk, 0),
            other => (other.file(), 0, 0),
        });
        let after = self.matches.partition_point(|m| (m.file, m.hunk, m.line) < here);
        if forward {
            after % total
        } else {
            (after + total - 1) % total
        }
    }

    /// Open whatever hides the current match and put the cursor on it.
    fn goto_current_match(&mut self) {
        let Some(m) = self.current_match.and_then(|c| self.matches.get(c)).copied() else { return };
        let path = self.changeset.files[m.file as usize].path.clone();
        let hunk = &self.changeset.files[m.file as usize].hunks[m.hunk as usize];
        let kind = hunk.lines[m.line as usize].kind;
        let (hidden_by_filter, hunk_folded) = (!self.filter.shows(kind), self.folds.hunk_folded(&path, hunk));
        let file_folded = self.folds.file_folded(&path);
        if hidden_by_filter || hunk_folded || file_folded {
            if hidden_by_filter {
                self.filter = HunkFilter::All;
            }
            let hunk = hunk.clone();
            self.folds.set_hunk(&path, &hunk, false);
            self.folds.set_file(&path, false);
            self.reflow();
        }
        let row = self.table.rows.iter().position(|r| match *r {
            Row::Line { file, hunk, line } => (file, hunk, line) == (m.file, m.hunk, m.line),
            Row::Split { file, hunk, old, new } => {
                (file, hunk) == (m.file, m.hunk) && (old == Some(m.line) || new == Some(m.line))
            }
            _ => false,
        });
        if let Some(row) = row {
            self.cursor = row;
            self.col = m.start as usize;
            self.keep_cursor_in_view();
        }
    }

    fn reveal_file(&mut self, file: usize) {
        let Some(path) = self.changeset.files.get(file).map(|f| f.path.clone()) else { return };
        if self.folds.file_folded(&path) {
            self.folds.set_file(&path, false);
            self.reflow();
        }
    }

    /// The hunk under the cursor.
    fn cursor_hunk(&self) -> Option<(u32, u32)> {
        let row = self.table.rows.get(self.cursor)?;
        Some((row.file(), row.hunk()?))
    }

    fn fold_hunk(&mut self, to: Option<bool>) {
        let Some((file, hunk)) = self.cursor_hunk() else {
            // On a file's header there's no hunk: `za` folds the file.
            if to.is_none() {
                if let Some(Row::File { folded, .. }) = self.table.rows.get(self.cursor).copied() {
                    self.fold_file(!folded);
                }
            }
            return;
        };
        let f = &self.changeset.files[file as usize];
        let (path, hunk) = (f.path.clone(), f.hunks[hunk as usize].clone());
        let folded = to.unwrap_or(!self.folds.hunk_folded(&path, &hunk));
        self.folds.set_hunk(&path, &hunk, folded);
        self.reflow();
    }

    fn fold_file(&mut self, folded: bool) {
        let Some(file) = self.current_file() else { return };
        let path = self.changeset.files[file].path.clone();
        self.folds.set_file(&path, folded);
        self.reflow();
    }

    fn toggle_blame(&mut self) -> Vec<DiffEffect> {
        self.blame_on = !self.blame_on;
        if !self.blame_on {
            return Vec::new();
        }
        self.blame_request().into_iter().collect()
    }

    /// The read for the current file's blame, if it isn't here yet.
    pub fn blame_request(&self) -> Option<DiffEffect> {
        if !self.blame_on {
            return None;
        }
        let file = self.changeset.files.get(self.current_file()?)?;
        if self.blame.contains_key(&file.path) || file.status == super::model::FileStatus::Deleted || file.untracked {
            return None;
        }
        let rev = match &self.changeset.scope {
            CommitScope::Commit(sha) => Some(sha.clone()),
            // A branch's worktree, as it is now: uncommitted lines read so.
            _ => None,
        };
        Some(DiffEffect::LoadBlame { path: file.path.clone(), rev })
    }

    /// The thread the cursor is on: its row, or the line it hangs from.
    fn thread_at_cursor(&self) -> Option<(usize, Option<usize>)> {
        match self.table.rows.get(self.cursor)? {
            Row::Thread { thread, part, .. } => {
                let (comment, _) = self.threads.placed.get(*thread as usize)?;
                let reply = match part {
                    ThreadPart::Reply(r) | ThreadPart::More { reply: Some(r), .. } => Some(*r as usize),
                    _ => None,
                };
                Some((*comment, reply))
            }
            row @ (Row::Line { .. } | Row::Split { .. }) => {
                let (f, h, lines) = match *row {
                    Row::Line { file, hunk, line } => (file, hunk, [Some(line), None]),
                    Row::Split { file, hunk, old, new } => (file, hunk, [new, old]),
                    _ => unreachable!(),
                };
                lines.into_iter().flatten().find_map(|l| {
                    self.threads.placed.iter().find_map(|(comment, place)| {
                        (place.file == f && place.at == Some((h, l))).then_some((*comment, None))
                    })
                })
            }
            _ => None,
        }
    }

    fn comment(&mut self) -> Vec<DiffEffect> {
        if let Mode::Visual { anchor } = self.mode {
            let start = anchor.min(self.cursor);
            let end = anchor.max(self.cursor);
            self.mode = Mode::Normal;
            return self.comment_on_rows(start, end);
        }
        // `Enter` presses the preview's button.
        if self.on_image() {
            self.toggle_image_mode();
            return Vec::new();
        }
        if let Some((comment, reply)) = self.thread_at_cursor() {
            // A GitHub thread can't be edited from here: `Enter` answers it.
            if let Some(thread) = self.github_thread(comment) {
                let target = DraftTarget::GithubReply { thread: thread.id.clone() };
                self.mode = Mode::Comment(Box::new(CommentDraft::new(target, "")));
                return Vec::new();
            }
            let c = &self.shown[comment];
            let (id, reply, text) = match reply {
                Some(r) => (c.id.clone(), Some(c.replies[r].id.clone()), c.replies[r].body.clone()),
                None => (c.id.clone(), None, c.body.clone()),
            };
            self.mode = Mode::Comment(Box::new(CommentDraft::new(DraftTarget::Edit { id, reply }, &text)));
            return Vec::new();
        }
        self.comment_on_rows(self.cursor, self.cursor)
    }

    /// Start a new thread on rows `start..=end`, staying in the first's file.
    fn comment_on_rows(&mut self, start: usize, end: usize) -> Vec<DiffEffect> {
        let Some(first) = self.table.rows.get(start) else { return Vec::new() };
        let file = first.file();
        let mut new_side = Vec::new();
        let mut old_side = Vec::new();
        for row in &self.table.rows[start..=end.min(self.table.len() - 1)] {
            if row.file() != file {
                break;
            }
            match *row {
                Row::Line { file, hunk, line } => {
                    if let Some(l) = self.line(file, hunk, line) {
                        new_side.extend(l.new);
                        old_side.extend(l.old);
                    }
                }
                Row::Split { file, hunk, old, new } => {
                    new_side.extend(new.and_then(|n| self.line(file, hunk, n)).and_then(|l| l.new));
                    old_side.extend(old.and_then(|o| self.line(file, hunk, o)).and_then(|l| l.old));
                }
                _ => {}
            }
        }
        // The new side, unless the rows are nothing but deleted lines.
        let (side, numbers) = match (new_side.is_empty(), old_side.is_empty()) {
            (false, _) => (Side::New, new_side),
            (true, false) => (Side::Old, old_side),
            (true, true) => {
                self.flash = Some("Move onto a line to comment".to_string());
                return Vec::new();
            }
        };
        let (first_line, last_line) = (numbers[0], numbers[numbers.len() - 1]);
        let Some(anchor) = anchor_for(&self.changeset.files[file as usize], side, first_line, last_line) else {
            self.flash = Some("A comment's lines have to stay within one hunk".to_string());
            return Vec::new();
        };
        let target = if self.comment_on_github && self.pr.details.is_some() {
            DraftTarget::GithubNew(anchor)
        } else {
            DraftTarget::New(anchor)
        };
        self.mode = Mode::Comment(Box::new(CommentDraft::new(target, "")));
        Vec::new()
    }

    fn reply_or_refresh(&mut self) -> Vec<DiffEffect> {
        match self.thread_at_cursor() {
            Some((comment, _)) => {
                let target = match self.github_thread(comment) {
                    Some(thread) => DraftTarget::GithubReply { thread: thread.id.clone() },
                    None => DraftTarget::Reply { id: self.shown[comment].id.clone() },
                };
                self.mode = Mode::Comment(Box::new(CommentDraft::new(target, "")));
                Vec::new()
            }
            None => vec![DiffEffect::Refresh],
        }
    }

    /// Whether the cursor is on an image's preview.
    fn on_image(&self) -> bool {
        matches!(self.table.rows.get(self.cursor), Some(Row::Image { .. }))
    }

    fn toggle_thread(&mut self) {
        if self.on_image() {
            self.toggle_image_mode();
            return;
        }
        if matches!(self.table.rows.get(self.cursor), Some(Row::Pr { .. })) {
            self.pr.folded = !self.pr.folded;
            self.reflow();
            return;
        }
        let Some((comment, _)) = self.thread_at_cursor() else { return };
        let id = self.shown[comment].id.clone();
        let toggles = if self.github_thread(comment).is_some() { &mut self.pr_toggled } else { &mut self.expanded };
        if !toggles.remove(&id) {
            toggles.insert(id);
        }
        self.reflow();
    }

    fn delete_comment(&mut self) -> Vec<DiffEffect> {
        let Some((comment, reply)) = self.thread_at_cursor() else { return Vec::new() };
        if self.github_thread(comment).is_some() {
            self.flash = Some("That thread is GitHub's: delete it there".to_string());
            return Vec::new();
        }
        let c = &self.shown[comment];
        let op = CommentOp::Delete { id: c.id.clone(), reply: reply.map(|r| c.replies[r].id.clone()) };
        self.apply_comment_op(&op);
        vec![DiffEffect::SaveComment(op)]
    }

    /// `D` clears everything, so it takes two: the first says what the second
    /// will do.
    fn clear_comments(&mut self) -> Vec<DiffEffect> {
        let count = self.comments.comments.len();
        if count == 0 {
            self.flash = Some("No comments to clear".to_string());
            return Vec::new();
        }
        if !self.confirm_clear {
            self.confirm_clear = true;
            self.flash = Some(format!("Press D again to clear {count} comments"));
            return Vec::new();
        }
        self.confirm_clear = false;
        let op = CommentOp::Clear;
        self.apply_comment_op(&op);
        vec![DiffEffect::SaveComment(op)]
    }

    fn yank(&mut self) -> Vec<DiffEffect> {
        if let Mode::Visual { anchor } = self.mode {
            let (start, end) = (anchor.min(self.cursor), anchor.max(self.cursor));
            let lines: Vec<String> = self.table.rows[start..=end.min(self.table.len().saturating_sub(1))]
                .iter()
                .filter_map(|r| self.row_line(r).map(|l| l.text.clone()))
                .collect();
            self.mode = Mode::Normal;
            return vec![DiffEffect::Yank(lines.join("\n"))];
        }
        match self.thread_at_cursor() {
            Some((comment, _)) => vec![DiffEffect::Yank(format_comment(&self.shown[comment]))],
            None => {
                self.flash = Some("No comment here to yank".to_string());
                Vec::new()
            }
        }
    }

    /// The unsent comments, to Reject's reason or to the target's session.
    fn send_comments(&mut self, through_reject: bool) -> Vec<DiffEffect> {
        let Some((message, ids)) = agent_message(&self.comments, &self.project, &self.key) else {
            self.flash = Some("No comments to send".to_string());
            return Vec::new();
        };
        if through_reject {
            return vec![DiffEffect::RejectWithComments { reason: message }];
        }
        if self.sending {
            self.flash = Some(format!("Still sending to {}…", self.agent_name()));
            return Vec::new();
        }
        self.sending = true;
        self.flash = Some(format!("Sending to {}…", self.agent_name()));
        vec![DiffEffect::SendToAgent { message, ids }]
    }

    /// The hunk under the cursor. A thread's row is in the hunk its lines are.
    fn revert_hunk(&self) -> Option<u32> {
        match *self.table.rows.get(self.cursor)? {
            Row::Thread { thread, .. } => self.threads.placed.get(thread as usize)?.1.at.map(|(hunk, _)| hunk),
            row => row.hunk(),
        }
    }

    /// Ask for a check of the revert under the cursor. Its answer brings the
    /// confirm, or why it can't.
    fn revert(&mut self, whole_file: bool) -> Vec<DiffEffect> {
        if self.kind == TargetKind::Review {
            self.flash = Some("A review is a checkout of the branch: there's nothing of its own to revert".to_string());
            return Vec::new();
        }
        let Some(file) = self.current_file().and_then(|f| self.changeset.files.get(f)) else {
            self.flash = Some("Nothing here to revert".to_string());
            return Vec::new();
        };
        let hunk = self.revert_hunk();
        if !whole_file && hunk.is_none() {
            self.flash = Some("Move onto a hunk to revert it: gR reverts the whole file".to_string());
            return Vec::new();
        }
        // Against another branch, all the changes include work that isn't this
        // branch's to undo: a revert would write the other branch's changes
        // back out of this worktree.
        let against = self.changeset.against.clone();
        if self.changeset.scope == CommitScope::All && !against.is_empty() && !self.base.is_default(&against) {
            let default = self.base.default.as_ref().map_or("the default base", |d| d.branch.as_str());
            self.flash = Some(format!(
                "Revert works against {default}, the default base: compare with it again first (or pick one commit)"
            ));
            return Vec::new();
        }
        let spec = RevertSpec {
            scope: self.changeset.scope.clone(),
            path: file.path.clone(),
            hunk: if whole_file { None } else { hunk },
            fingerprint: file.fingerprint,
            base: against,
        };
        self.flash = Some("Checking the worktree…".to_string());
        vec![DiffEffect::PlanRevert(spec)]
    }

    fn open_in_editor(&mut self) -> Vec<DiffEffect> {
        let Some(row) = self.table.rows.get(self.cursor).copied() else { return Vec::new() };
        if matches!(row, Row::Pr { .. }) {
            self.flash = Some("Move onto a file to open it".to_string());
            return Vec::new();
        }
        let file = &self.changeset.files[row.file() as usize];
        if file.status == super::model::FileStatus::Deleted {
            self.flash = Some("This file is gone from the worktree".to_string());
            return Vec::new();
        }
        let line = self.row_line(&row).and_then(|l| l.new.or(l.old)).or_else(|| {
            row.hunk().map(|h| file.hunks[h as usize].new_start)
        });
        vec![DiffEffect::OpenInEditor { path: file.path.clone(), line }]
    }

    // ---- Rows ----------------------------------------------------------------

    fn thread_row(&self, id: &str) -> Option<usize> {
        let thread = self.threads.placed.iter().position(|(c, _)| self.shown[*c].id == id)? as u32;
        self.table
            .rows
            .iter()
            .position(|r| matches!(r, Row::Thread { thread: t, part: ThreadPart::Head, .. } if *t == thread))
    }

    /// Rebuild keeping the cursor and a selection where they are in the text.
    fn reflow(&mut self) {
        let held = self.hold();
        self.rebuild();
        self.put_back(&held);
        self.keep_cursor_in_view();
    }

    /// Work out what threads there are and where each one sits: the task's
    /// comments and GitHub's.
    fn place_threads(&mut self) {
        self.shown = self.comments.comments.clone();
        self.places = place(&self.comments, &self.changeset);
        if let Some(details) = self.pr.details.clone() {
            self.shown.extend(details.threads.iter().filter_map(PrThread::as_comment));
            self.places.extend(place_threads(&details.threads, &self.changeset));
        }
    }

    /// The threads whose replies show.
    fn open_threads(&self) -> HashSet<String> {
        let mut open = self.expanded.clone();
        if let Some(details) = &self.pr.details {
            for thread in &details.threads {
                let id = thread.comment_id();
                if thread.opens_expanded() != self.pr_toggled.contains(&id) {
                    open.insert(id);
                }
            }
        }
        open
    }

    fn rebuild(&mut self) {
        let show_outdated = self.changeset.scope == CommitScope::All;
        self.threads = Threads::new(&self.shown, &self.places, self.open_threads(), show_outdated);
        let pr = self.pr.parts();
        let mut images = HashMap::new();
        if !self.previews.is_empty() {
            for file in 0..self.changeset.files.len() as u32 {
                if let Some(preview) = self.image_preview(file) {
                    images.insert(file, IMAGE_HEAD_ROWS + preview.layout.rows);
                }
            }
        }
        self.table = build_rows(&RowInput {
            changeset: &self.changeset,
            mode: self.view,
            filter: self.filter,
            folds: &self.folds,
            threads: &self.threads,
            pr: &pr,
            images: &images,
        });
    }

    /// What the cursor and a selection are on, for [`Self::put_back`] once the
    /// rows have changed. Every rebuild goes between the two.
    fn hold(&self) -> Held {
        let selection = self.selection().map(|(first, last)| {
            let rows = self.table.slice(first, last - first + 1);
            Selection::new(&self.changeset, rows, |t| self.thread_id(t))
        });
        let upwards = matches!(self.mode, Mode::Visual { anchor } if anchor > self.cursor);
        Held { cursor: self.spot(), selection, upwards }
    }

    /// Put the cursor and a selection back on what they were on. A selection
    /// whose lines have gone ends.
    fn put_back(&mut self, held: &Held) {
        self.restore(&held.cursor);
        let Some(selection) = &held.selection else { return };
        self.mode = match selection.find(&self.changeset, &self.table, |t| self.thread_id(t)) {
            Some((first, last)) => {
                let (anchor, cursor) = if held.upwards { (last, first) } else { (first, last) };
                self.cursor = cursor;
                Mode::Visual { anchor }
            }
            None => Mode::Normal,
        };
    }

    fn thread_id(&self, thread: u32) -> Option<String> {
        self.thread(thread).map(|comment| comment.id.clone())
    }

    fn spot(&self) -> Spot {
        let Some(row) = self.table.rows.get(self.cursor) else { return Spot::Nothing };
        if let Row::Pr { part } = row {
            return Spot::Pr(*part);
        }
        let Some(file) = self.changeset.files.get(row.file() as usize) else { return Spot::Nothing };
        let path = file.path.clone();
        match *row {
            Row::File { .. } => Spot::File { path },
            Row::Notice { .. } => Spot::Image { path, line: 0 },
            Row::Image { line, .. } => Spot::Image { path, line },
            Row::Hunk { hunk, .. } => Spot::Hunk { path, old_start: file.hunks[hunk as usize].old_start },
            Row::Line { .. } | Row::Split { .. } => {
                let hunk = row.hunk().unwrap_or(0) as usize;
                let old_start = file.hunks[hunk].old_start;
                match self.row_line(row) {
                    Some(line) => {
                        let side = line.side();
                        let number = line.number(side).unwrap_or(0);
                        Spot::Line { path, old_start, side, number, text: line.text.clone() }
                    }
                    None => Spot::Hunk { path, old_start },
                }
            }
            Row::Thread { thread, .. } => match self.thread(thread) {
                Some(comment) => Spot::Thread { id: comment.id.clone(), path },
                None => Spot::File { path },
            },
            Row::Pr { .. } => Spot::Nothing,
        }
    }

    /// Put the cursor back on `spot`, or on what's left of it: the hunk, the
    /// file, or the same place in the list.
    fn restore(&mut self, spot: &Spot) {
        let (path, found) = match spot {
            Spot::Nothing => return,
            Spot::Pr(part) => {
                let row = Row::Pr { part: *part };
                // Its row, or the block's first, or the first file: the block
                // has gone or shrunk.
                self.cursor = self.table.rows.iter().position(|r| *r == row).unwrap_or(0);
                return;
            }
            Spot::Thread { id, path } => (path, self.thread_row(id)),
            Spot::File { path } => (path, None),
            Spot::Image { path, line } => (path, self.image_row(path, *line)),
            Spot::Hunk { path, old_start } => (path, self.hunk_row(path, *old_start)),
            Spot::Line { path, old_start, side, number, text } => {
                let line = self.line_row(path, *side, *number, text);
                (path, line.or_else(|| self.hunk_row(path, *old_start)))
            }
        };
        if let Some(row) = found {
            self.cursor = row;
            return;
        }
        if let Some(file) = self.changeset.file_index(path) {
            self.cursor = self.table.file_rows.get(file).map_or(0, |r| *r as usize);
            return;
        }
        self.cursor = self.cursor.min(self.table.len().saturating_sub(1));
    }

    fn file_range(&self, path: &str) -> Option<std::ops::Range<usize>> {
        let file = self.changeset.file_index(path)?;
        let start = *self.table.file_rows.get(file)? as usize;
        let end = self.table.file_rows.get(file + 1).map_or(self.table.len(), |r| *r as usize);
        Some(start..end)
    }

    /// The row of `path`'s preview at `line`, or its last one, or the notice
    /// that's there instead.
    fn image_row(&self, path: &str, line: u16) -> Option<usize> {
        self.file_range(path)?.rev().find(|at| match self.table.rows[*at] {
            Row::Image { line: here, .. } => here <= line,
            Row::Notice { .. } => true,
            _ => false,
        })
    }

    fn hunk_row(&self, path: &str, old_start: u32) -> Option<usize> {
        let file = self.changeset.file_index(path)?;
        let range = self.file_range(path)?;
        self.table.rows[range.clone()]
            .iter()
            .position(|r| match *r {
                Row::Hunk { hunk, .. } => self.changeset.files[file].hunks[hunk as usize].old_start == old_start,
                _ => false,
            })
            .map(|at| range.start + at)
    }

    /// The row of the line `number` on `side` with this text, or the nearest
    /// with this text (lines above it came or went), or whatever's now at
    /// `number`.
    fn line_row(&self, path: &str, side: Side, number: u32, text: &str) -> Option<usize> {
        let range = self.file_range(path)?;
        let mut same_text: Option<(u32, usize)> = None;
        let mut same_number = None;
        for at in range {
            let lines: [Option<&DiffLine>; 2] = match self.table.rows[at] {
                Row::Line { file, hunk, line } => [self.line(file, hunk, line), None],
                Row::Split { file, hunk, old, new } => [
                    old.and_then(|o| self.line(file, hunk, o)),
                    new.and_then(|n| self.line(file, hunk, n)),
                ],
                _ => continue,
            };
            for line in lines.into_iter().flatten() {
                let Some(here) = line.number(side) else { continue };
                if here == number {
                    same_number = same_number.or(Some(at));
                }
                let distance = here.abs_diff(number);
                if line.text == text && same_text.is_none_or(|(d, _)| distance < d) {
                    same_text = Some((distance, at));
                }
            }
        }
        same_text.map(|(_, at)| at).or(same_number)
    }
}

/// What a pull request key says when the task hasn't one.
const NO_PR: &str = "This task has no pull request";

/// `Char('G')` with no Shift, or `Shift` with a symbol, reads as the keymap
/// spells them: terminals and window systems disagree. Letters become lowercase
/// plus Shift; a shifted symbol (`?`, `{`) is just the symbol, and so is
/// Shift+Tab (`back-tab`), which both clients report with Shift still held.
pub fn normalize_key(chord: KeyChord) -> KeyChord {
    match chord.code {
        Key::BackTab => KeyChord::new(Key::BackTab, chord.mods.without(Mods::SHIFT)),
        Key::Char(c) if c.is_ascii_uppercase() => {
            KeyChord::new(Key::Char(c.to_ascii_lowercase()), chord.mods | Mods::SHIFT)
        }
        Key::Char(c) if !c.is_alphanumeric() && chord.mods.contains(Mods::SHIFT) => {
            KeyChord::new(Key::Char(c), chord.mods.without(Mods::SHIFT))
        }
        _ => chord,
    }
}

/// A [`normalize_key`]d chord as text entry reads it: the capital, no Shift.
fn typed(chord: KeyChord) -> KeyChord {
    match chord.code {
        Key::Char(c) => KeyChord::new(Key::Char(with_shift(c, chord.mods)), chord.mods.without(Mods::SHIFT)),
        _ => chord,
    }
}

/// The character a [`normalize_key`]d chord types.
fn with_shift(c: char, mods: Mods) -> char {
    if mods.contains(Mods::SHIFT) {
        c.to_ascii_uppercase()
    } else {
        c
    }
}

/// The byte offset `n` characters after `at`.
fn char_after(text: &str, at: usize, n: usize) -> usize {
    text[at..].char_indices().nth(n).map_or(text.len(), |(o, _)| at + o)
}

/// The byte offset one character before `at`.
fn char_before(text: &str, at: usize) -> usize {
    text[..at].char_indices().next_back().map_or(0, |(o, _)| o)
}
