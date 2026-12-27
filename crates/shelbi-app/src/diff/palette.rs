//! The diff view's palette: files (`Ctrl-p`, `>` switches to commands),
//! commands (`:`, deleting the `>` goes back to files), the commits to
//! review one at a time, and the branches to compare with. The state and its
//! keys live here; a client draws [`DiffPalette::items`].

use shelbi_palette::Scorer;
use shelbi_state::keymap::{DiffAction, Key, KeyChord, Mods};

use super::backend::TargetKind;
use super::base::{BranchList, DefaultBase};
use super::help::{action_label, applies};
use super::model::{Changeset, CommitScope};

/// What the palette lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteMode {
    Files,
    Commands,
    Commits,
    /// The branches to compare with ([`super::base`]).
    Bases,
}

/// What choosing an item does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteTarget {
    File(usize),
    Action(DiffAction),
    Scope(CommitScope),
    /// Compare with this branch or ref.
    Base(String),
    /// A row that says something and does nothing: the branches are still
    /// being listed, or couldn't be.
    Nothing,
}

/// One row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteItem {
    pub label: String,
    /// What a row shows beside the label: a file's counts, a commit's author.
    pub detail: String,
    pub target: PaletteTarget,
    /// What's on show: a client draws a check beside it.
    pub marked: bool,
}

/// What a base picker lists from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BaseChoices {
    pub default: Option<DefaultBase>,
    /// The base the diff on show was read against.
    pub shown: String,
    /// The repository's branches, once listed.
    pub branches: Option<Result<BranchList, String>>,
}

/// What a key did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteStep {
    Stay,
    Close,
    Choose(PaletteTarget),
}

/// The commands `:` lists, in order: what's useful without leaving the palette
/// (the moves are all faster on their keys).
const COMMANDS: &[DiffAction] = &[
    DiffAction::ToggleSplit,
    DiffAction::ToggleImageMode,
    DiffAction::NextHunkFilter,
    DiffAction::ToggleBlame,
    DiffAction::ReplyOrRefresh,
    DiffAction::PickCommit,
    DiffAction::PickBase,
    DiffAction::Search,
    DiffAction::ToggleViewed,
    DiffAction::ToggleFileList,
    DiffAction::CloseAllFolds,
    DiffAction::OpenAllFolds,
    DiffAction::YankAll,
    DiffAction::SendToAgent,
    DiffAction::SendToReviewer,
    DiffAction::RevertHunk,
    DiffAction::RevertFile,
    DiffAction::ClearComments,
    DiffAction::PrInfo,
    DiffAction::SubmitReview,
    DiffAction::ToggleCommentTarget,
    DiffAction::ToggleResolved,
    DiffAction::OpenInEditor,
    DiffAction::Help,
];

/// A command's name in the palette.
fn command_label(action: DiffAction, kind: TargetKind) -> String {
    match action {
        DiffAction::ReplyOrRefresh => "Refresh".to_string(),
        other => action_label(other, kind).to_string(),
    }
}

/// The palette's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffPalette {
    pub mode: PaletteMode,
    /// The text typed. In files mode a leading `>` switches to commands.
    pub query: String,
    /// The selected row of [`Self::items`].
    pub selected: usize,
    /// What the commands are for: a review has no revert, a workspace no
    /// Reviewer.
    pub kind: TargetKind,
    /// What [`PaletteMode::Bases`] lists.
    pub bases: BaseChoices,
}

impl DiffPalette {
    pub fn new(mode: PaletteMode) -> Self {
        DiffPalette { mode, query: String::new(), selected: 0, kind: TargetKind::Workspace, bases: BaseChoices::default() }
    }

    /// With the commands a `kind` target has.
    pub fn for_kind(mut self, kind: TargetKind) -> Self {
        self.kind = kind;
        self
    }

    /// The rows, best match first.
    pub fn items(&self, changeset: &Changeset) -> Vec<PaletteItem> {
        let mut all = match self.mode {
            PaletteMode::Files => changeset
                .files
                .iter()
                .enumerate()
                .map(|(i, f)| PaletteItem {
                    label: f.path.clone(),
                    detail: format!("{} +{} −{}", f.status.letter(), f.additions, f.deletions),
                    target: PaletteTarget::File(i),
                    marked: false,
                })
                .collect::<Vec<_>>(),
            PaletteMode::Commands => COMMANDS
                .iter()
                .filter(|a| applies(**a, self.kind))
                .map(|a| PaletteItem {
                    label: command_label(*a, self.kind),
                    detail: String::new(),
                    target: PaletteTarget::Action(*a),
                    marked: false,
                })
                .collect(),
            PaletteMode::Commits => commit_items(changeset),
            PaletteMode::Bases => base_items(&self.bases),
        };
        let query = self.query.trim();
        if query.is_empty() {
            return all;
        }
        // A note only says the list isn't all there yet.
        all.retain(|item| item.target != PaletteTarget::Nothing);
        // What's typed can be any ref, listed or not.
        let typed = (self.mode == PaletteMode::Bases && !all.iter().any(|i| i.label == query)).then(|| typed_base(query));
        let mut scorer = Scorer::new(query);
        let mut scored: Vec<(u16, usize)> = all
            .iter()
            .enumerate()
            .filter_map(|(i, item)| Some((scorer.score(&item.label)?, i)))
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let order: Vec<usize> = scored.into_iter().map(|(_, i)| i).collect();
        let mut items: Vec<Option<PaletteItem>> = all.drain(..).map(Some).collect();
        let mut out: Vec<PaletteItem> = order.into_iter().filter_map(|i| items[i].take()).collect();
        out.extend(typed);
        out
    }

    /// A key.
    pub fn key(&mut self, chord: KeyChord, changeset: &Changeset) -> PaletteStep {
        let ctrl = chord.mods.contains(Mods::CONTROL);
        match chord.code {
            Key::Esc => return PaletteStep::Close,
            Key::Enter => {
                let items = self.items(changeset);
                return match items.into_iter().nth(self.selected) {
                    Some(item) if item.target != PaletteTarget::Nothing => PaletteStep::Choose(item.target),
                    _ => PaletteStep::Stay,
                };
            }
            Key::Up => self.selected = self.selected.saturating_sub(1),
            Key::Char('p') if ctrl => self.selected = self.selected.saturating_sub(1),
            Key::Down => self.step_down(changeset),
            Key::Char('n') if ctrl => self.step_down(changeset),
            Key::Backspace => {
                if self.query.is_empty() && self.mode == PaletteMode::Commands {
                    // Deleting the `>` goes back to files.
                    self.mode = PaletteMode::Files;
                } else {
                    self.query.pop();
                }
                self.selected = 0;
            }
            Key::Char('>') if self.query.is_empty() && self.mode == PaletteMode::Files => {
                self.mode = PaletteMode::Commands;
                self.selected = 0;
            }
            Key::Char(c) if !ctrl && !chord.mods.contains(Mods::SUPER) && !chord.mods.contains(Mods::ALT) => {
                self.query.push(c);
                self.selected = 0;
            }
            _ => {}
        }
        PaletteStep::Stay
    }

    fn step_down(&mut self, changeset: &Changeset) {
        let count = self.items(changeset).len();
        if self.selected + 1 < count {
            self.selected += 1;
        }
    }
}

/// `All`, then uncommitted work where it can exist, then each commit.
pub(super) fn commit_items(changeset: &Changeset) -> Vec<PaletteItem> {
    let mut out = vec![PaletteItem {
        label: "All changes".to_string(),
        detail: String::new(),
        target: PaletteTarget::Scope(CommitScope::All),
        marked: false,
    }];
    out.push(PaletteItem {
        label: "Uncommitted changes".to_string(),
        detail: String::new(),
        target: PaletteTarget::Scope(CommitScope::Uncommitted),
        marked: false,
    });
    out.extend(changeset.commits.iter().map(|c| PaletteItem {
        label: format!("{} {}", c.short, c.subject),
        detail: c.author.clone(),
        target: PaletteTarget::Scope(CommitScope::Commit(c.sha.clone())),
        marked: false,
    }));
    out
}

/// The default, the project's base, then each local and remote branch, once
/// each. The one on show is marked.
pub(super) fn base_items(bases: &BaseChoices) -> Vec<PaletteItem> {
    let mut out: Vec<PaletteItem> = Vec::new();
    let add = |out: &mut Vec<PaletteItem>, name: &str, detail: String| {
        if name.is_empty() || out.iter().any(|i| i.label == name) {
            return;
        }
        out.push(PaletteItem {
            label: name.to_string(),
            detail,
            target: PaletteTarget::Base(name.to_string()),
            marked: name == bases.shown,
        });
    };
    if let Some(d) = &bases.default {
        add(&mut out, &d.branch, format!("{} (default)", d.source.label()));
        add(&mut out, &d.project_base, "project base".to_string());
    }
    // A pick that isn't a listed branch (a typed ref) stays findable.
    let shown = bases.shown.clone();
    match &bases.branches {
        Some(Ok(list)) => {
            for name in &list.local {
                add(&mut out, name, String::new());
            }
            for name in &list.remote {
                add(&mut out, name, "remote".to_string());
            }
            add(&mut out, &shown, String::new());
        }
        Some(Err(why)) => {
            add(&mut out, &shown, String::new());
            out.push(note(format!("Couldn't list the branches: {why}")));
        }
        None => {
            add(&mut out, &shown, String::new());
            out.push(note("Listing branches…".to_string()));
        }
    }
    out
}

/// The row for a ref that's typed and isn't listed.
pub fn typed_base(name: &str) -> PaletteItem {
    PaletteItem {
        label: format!("Compare with “{name}”"),
        detail: "a branch, tag or commit".to_string(),
        target: PaletteTarget::Base(name.to_string()),
        marked: false,
    }
}

fn note(label: String) -> PaletteItem {
    PaletteItem { label, detail: String::new(), target: PaletteTarget::Nothing, marked: false }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::model::CommitInfo;
    use crate::diff::parse::parse_patch;

    fn changeset() -> Changeset {
        Changeset {
            files: parse_patch(
                "diff --git a/src/review.rs b/src/review.rs\n--- a/src/review.rs\n+++ b/src/review.rs\n@@ -1 +1 @@\n-a\n+b\ndiff --git a/src/app.rs b/src/app.rs\n--- a/src/app.rs\n+++ b/src/app.rs\n@@ -1 +1 @@\n-a\n+b\n",
            ),
            commits: vec![CommitInfo {
                sha: "abc123".into(),
                short: "abc".into(),
                author: "Ada".into(),
                time: 0,
                subject: "Fix it".into(),
            }],
            ..Changeset::default()
        }
    }

    fn ch(c: char) -> KeyChord {
        KeyChord::new(Key::Char(c), Mods::NONE)
    }

    #[test]
    fn typing_filters_files_and_enter_jumps() {
        let cs = changeset();
        let mut p = DiffPalette::new(PaletteMode::Files);
        assert_eq!(p.items(&cs).len(), 2);
        for c in "app".chars() {
            p.key(ch(c), &cs);
        }
        let items = p.items(&cs);
        assert_eq!(items[0].label, "src/app.rs");
        assert_eq!(items[0].detail, "M +1 −1");
        assert_eq!(p.key(KeyChord::new(Key::Enter, Mods::NONE), &cs), PaletteStep::Choose(PaletteTarget::File(1)));
    }

    #[test]
    fn a_leading_angle_switches_to_commands_and_backspace_returns() {
        let cs = changeset();
        let mut p = DiffPalette::new(PaletteMode::Files);
        p.key(ch('>'), &cs);
        assert_eq!(p.mode, PaletteMode::Commands);
        assert!(p.items(&cs).iter().any(|i| i.label == "Refresh"));
        p.key(KeyChord::new(Key::Backspace, Mods::NONE), &cs);
        assert_eq!(p.mode, PaletteMode::Files);
    }

    #[test]
    fn the_selection_stays_on_the_list() {
        let cs = changeset();
        let mut p = DiffPalette::new(PaletteMode::Files);
        let down = KeyChord::new(Key::Down, Mods::NONE);
        p.key(down, &cs);
        p.key(down, &cs);
        p.key(down, &cs);
        assert_eq!(p.selected, 1);
        p.key(KeyChord::new(Key::Char('p'), Mods::CONTROL), &cs);
        assert_eq!(p.selected, 0);
        assert_eq!(p.key(KeyChord::new(Key::Esc, Mods::NONE), &cs), PaletteStep::Close);
    }

    #[test]
    fn commits_list_all_uncommitted_and_each_commit() {
        let cs = changeset();
        let p = DiffPalette::new(PaletteMode::Commits);
        let items = p.items(&cs);
        assert_eq!(items[0].target, PaletteTarget::Scope(CommitScope::All));
        assert_eq!(items[1].target, PaletteTarget::Scope(CommitScope::Uncommitted));
        assert_eq!(items[2].label, "abc Fix it");
        assert_eq!(items[2].target, PaletteTarget::Scope(CommitScope::Commit("abc123".into())));
    }

    fn bases(branches: Option<Result<BranchList, String>>) -> DiffPalette {
        let mut p = DiffPalette::new(PaletteMode::Bases);
        p.bases = BaseChoices {
            default: Some(DefaultBase {
                branch: "jlong/native-diff-view".into(),
                source: crate::diff::base::BaseSource::PullRequest(12),
                project_base: "main".into(),
            }),
            shown: "jlong/native-diff-view".into(),
            branches,
        };
        p
    }

    #[test]
    fn bases_list_the_default_the_project_base_and_each_branch_once() {
        let list = BranchList {
            local: vec!["main".into(), "jlong/other".into()],
            remote: vec!["origin/main".into(), "origin/jlong/native-diff-view".into()],
        };
        let p = bases(Some(Ok(list)));
        let items = p.items(&Changeset::default());
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(
            labels,
            ["jlong/native-diff-view", "main", "jlong/other", "origin/main", "origin/jlong/native-diff-view"]
        );
        assert!(items[0].marked && !items[1].marked);
        assert_eq!(items[0].detail, "PR #12 base (default)");
        assert_eq!(items[1].detail, "project base");
        assert_eq!(items[3].detail, "remote");
    }

    #[test]
    fn bases_say_they_are_listing_and_take_a_typed_ref() {
        let cs = Changeset::default();
        let mut p = bases(None);
        let items = p.items(&cs);
        assert_eq!(items.last().unwrap().target, PaletteTarget::Nothing);
        assert_eq!(items.last().unwrap().label, "Listing branches…");
        for c in "v1.2".chars() {
            p.key(ch(c), &cs);
        }
        let items = p.items(&cs);
        assert_eq!(items.len(), 1, "{items:?}");
        assert_eq!(items[0].target, PaletteTarget::Base("v1.2".into()));
        assert_eq!(p.key(KeyChord::new(Key::Enter, Mods::NONE), &cs), PaletteStep::Choose(PaletteTarget::Base("v1.2".into())));
    }

    #[test]
    fn a_note_row_does_nothing() {
        let cs = Changeset::default();
        let mut p = bases(Some(Err("offline".into())));
        p.selected = p.items(&cs).len() - 1;
        assert_eq!(p.key(KeyChord::new(Key::Enter, Mods::NONE), &cs), PaletteStep::Stay);
    }
}
