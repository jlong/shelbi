//! Documents that changed names: committing a rename so its history holds,
//! saying where an old path went, and settling one document renamed twice.
//! Shelbi's own code.
//!
//! Git doesn't record renames; it finds them by comparing contents. A short
//! document whose title and body both changed no longer looks like the one it
//! was, and its history would end at the rename. So a rename the docs' service
//! makes is committed on its own first ([`Engine::note_rename`]), with the
//! content it had, and what changed in it is the next commit.

use std::collections::{BTreeMap, BTreeSet};

use super::{io, Conflict, Engine, SyncError};
use crate::git::split_z;
use crate::merge::MergeResult;
use crate::relink;

/// A document or folder that is at `to` now, docs-relative.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Move {
    pub from: String,
    pub to: String,
}

impl Move {
    pub fn new(from: impl Into<String>, to: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            to: to.into(),
        }
    }

    /// Where the move took `path`: itself, or something in the folder it
    /// moved. `None` when it didn't touch it.
    pub fn apply(&self, path: &str) -> Option<String> {
        let rest = path.strip_prefix(&self.from)?;
        (rest.is_empty() || rest.starts_with('/')).then(|| format!("{}{rest}", self.to))
    }
}

/// How many moves the engine remembers. The history has the rest.
const KEEP: usize = 512;

/// How many renames in a row [`Engine::moved_to`] follows.
const HOPS: usize = 32;

/// What the engine knows of renames.
#[derive(Debug, Default)]
pub(super) struct Renames {
    /// Document renames since the last commit, each from its committed name.
    uncommitted: Vec<Move>,
    /// Every move since the service started, oldest first.
    moves: Vec<Move>,
}

/// One document that two sides of a merge have under different names.
/// Worktree-relative.
pub(super) struct TwoNames {
    from: String,
    ours: String,
    theirs: String,
    /// The one it keeps.
    kept: String,
}

impl Engine {
    /// The document at `from` was just renamed to `to` in the worktree: its
    /// next commit is the rename alone.
    pub fn note_rename(&mut self, from: &str, to: &str) {
        self.note_move(Move::new(from, to));
        if !self.layout.is_git() {
            return;
        }
        match self.renames.uncommitted.iter_mut().find(|m| m.to == from) {
            Some(earlier) => earlier.to = to.to_string(),
            None => self.renames.uncommitted.push(Move::new(from, to)),
        }
        self.renames.uncommitted.retain(|m| m.from != m.to);
    }

    /// Remember where a document or folder went, for [`Self::moved_to`].
    pub fn note_move(&mut self, moved: Move) {
        if self.renames.moves.len() == KEEP {
            self.renames.moves.remove(0);
        }
        self.renames.moves.push(moved);
    }

    /// Another document is at `path` now, so what was there before is no
    /// longer what the path means.
    pub fn forget_moves_from(&mut self, path: &str) {
        self.renames.moves.retain(|m| m.from != path);
    }

    /// How many moves are remembered, for [`Self::moves_after`].
    pub(super) fn move_count(&self) -> usize {
        self.renames.moves.len()
    }

    /// The moves noted since [`Self::move_count`] answered `count`.
    pub(super) fn moves_after(&self, count: usize) -> Vec<Move> {
        self.renames.moves.get(count..).unwrap_or_default().to_vec()
    }

    /// Where the document that was at `path` is now, however many times it
    /// has been renamed since. `None` when it is still there, was deleted, or
    /// never was.
    pub fn moved_to(&self, path: &str) -> Option<String> {
        let root = self.layout.docs_root();
        let exists = |p: &str| root.join(p).exists();
        let mut at = path.trim_matches('/').to_string();
        if at.is_empty() || exists(&at) {
            return None;
        }
        // Moves seen here first: they may not be committed yet, and the ones
        // after a move are the only ones that can have moved it again.
        let first = self.renames.moves.iter().rposition(|m| m.apply(&at).is_some());
        for m in first.map_or(&[][..], |i| &self.renames.moves[i..]) {
            at = m.apply(&at).unwrap_or(at);
        }
        for _ in 0..HOPS {
            if exists(&at) {
                return Some(at);
            }
            at = self.renamed_in_history(&at)?;
        }
        None
    }

    /// What the commit that took `path` away renamed it to.
    fn renamed_in_history(&self, path: &str) -> Option<String> {
        if !path.ends_with(".md") || !self.layout.is_git() {
            return None;
        }
        // Committed and not on disk: deleted, just not committed yet.
        if self.committed(path).ok()?.is_some() {
            return None;
        }
        let repo_path = self.layout.repo_path(path);
        let spec = format!(":(literal){repo_path}");
        // The second walk sees what merges did: a name only this machine
        // had, given up for the other's in one.
        for walk in [&[][..], &["--first-parent", "-m"]] {
            let mut args = vec!["log", "-1", "--format=%H", "--no-renames", "--diff-filter=D"];
            args.extend(walk);
            args.extend(["--", &spec]);
            let sha = self.git.ok(&args).ok()?;
            let Some(sha) = sha.split_whitespace().next() else {
                continue;
            };
            let renames = self.renames_between(&format!("{sha}^"), sha).ok()?;
            if let Some(to) = renames.get(&repo_path) {
                return self.layout.docs_path(to);
            }
        }
        None
    }

    /// The renames git finds between two commits, by the path each was at
    /// (worktree-relative).
    fn renames_between(&self, a: &str, b: &str) -> Result<BTreeMap<String, String>, SyncError> {
        let out = self.git.ok(&[
            "diff-tree",
            "-r",
            "-z",
            "-M",
            "--no-commit-id",
            "--name-status",
            "--diff-filter=R",
            a,
            b,
            "--",
            self.layout.scope(),
        ])?;
        let fields = split_z(&out);
        Ok(fields
            .chunks(3)
            .filter_map(|f| match f {
                [_, from, to] => Some((from.to_string(), to.to_string())),
                _ => None,
            })
            .collect())
    }

    /// The documents that moved between two commits, docs-relative.
    pub(super) fn moves_between(&self, a: &str, b: &str) -> Result<Vec<Move>, SyncError> {
        Ok(self
            .renames_between(a, b)?
            .into_iter()
            .filter_map(|(from, to)| Some(Move::new(self.layout.docs_path(&from)?, self.layout.docs_path(&to)?)))
            .filter(|m| m.from.ends_with(".md"))
            .collect())
    }

    /// Commit the renames made since the last commit, each document with the
    /// content it had, so the history follows it to its new name.
    pub(super) fn commit_renames(&mut self, by: &[&str]) -> Result<(), SyncError> {
        let renamed = std::mem::take(&mut self.renames.uncommitted);
        if renamed.is_empty() || self.head()?.is_none() {
            return Ok(());
        }
        let root = self.layout.docs_root();
        let mut said = Vec::new();
        for Move { from, to } in renamed {
            if self.conflicts.is_held(&from) || self.conflicts.is_held(&to) {
                continue;
            }
            if root.join(&from).exists() || !root.join(&to).exists() || self.committed(&to)?.is_some() {
                continue;
            }
            let (from_repo, to_repo) = (self.layout.repo_path(&from), self.layout.repo_path(&to));
            // `<mode> blob <sha>\t<path>`; nothing for one never committed.
            let entry = self.git.ok(&["ls-tree", "-z", "HEAD", "--", &from_repo])?;
            let mut parts = entry.split_whitespace();
            let (Some(mode), Some("blob"), Some(sha)) = (parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            self.git
                .ok(&["update-index", "--add", "--cacheinfo", &format!("{mode},{sha},{to_repo}")])?;
            self.git.ok(&["update-index", "--force-remove", "--", &from_repo])?;
            said.push(format!("{} to {}", relink::file_name(&from), relink::file_name(&to)));
        }
        if !said.is_empty() {
            self.commit_staged(Some(&format!("Rename {}", said.join(", "))), by)?;
        }
        Ok(())
    }

    /// The name `path`'s history is under: its last committed one while its
    /// rename waits for a commit.
    pub(super) fn committed_name<'a>(&'a self, path: &'a str) -> &'a str {
        self.renames.uncommitted.iter().find(|m| m.to == path).map_or(path, |m| &m.from)
    }

    /// The renames on one side of a merge since `base`, by the first name.
    /// Those of its commits, one after another, know a short document that
    /// changed too much since for the two ends to look alike.
    fn renames_since(&self, base: &str, side: &str) -> Result<BTreeMap<String, String>, SyncError> {
        let out = self.git.ok(&[
            "log",
            "--reverse",
            "--topo-order",
            "-z",
            "-M",
            "--format=",
            "--name-status",
            "--diff-filter=R",
            &format!("{base}..{side}"),
            "--",
            self.layout.scope(),
        ])?;
        let mut steps: BTreeMap<String, String> = BTreeMap::new();
        for f in split_z(&out).chunks(3) {
            let [_, from, to] = f else {
                continue;
            };
            let first = steps.iter().find(|(_, now)| now == from).map(|(first, _)| first.clone());
            steps.insert(first.unwrap_or_else(|| from.to_string()), to.to_string());
        }
        steps.extend(self.renames_between(base, side)?);
        // Only what the side still says: a name it gave up isn't one.
        let mut out = BTreeMap::new();
        for (from, to) in steps {
            if from != to && self.blob(side, &to)?.is_some() && self.blob(side, &from)?.is_none() {
                out.insert(from, to);
            }
        }
        Ok(out)
    }

    /// The documents a merge of `target` into `head` left under two names:
    /// both sides renamed them, or one did and git, finding them too
    /// different, took it for a deletion (`unmerged` has the paths it gave up
    /// on). One whose names another document has on the other side is left to
    /// git's own conflicts.
    pub(super) fn under_two_names(
        &self,
        head: &str,
        target: &str,
        unmerged: &[String],
    ) -> Result<Vec<TwoNames>, SyncError> {
        let base = self.git.run(&["merge-base", head, target], crate::git::LOCAL_DEADLINE)?;
        let Some(base) = base.stdout.split_whitespace().next().filter(|_| base.success()) else {
            return Ok(Vec::new());
        };
        let ours = self.renames_since(base, head)?;
        let theirs = self.renames_since(base, target)?;
        let mut out = Vec::new();
        for from in ours.keys().chain(theirs.keys().filter(|k| !ours.contains_key(*k))) {
            let (our_name, their_name) = (ours.get(from).unwrap_or(from), theirs.get(from).unwrap_or(from));
            if our_name == their_name || !our_name.ends_with(".md") || !their_name.ends_with(".md") {
                continue;
            }
            let both = our_name != from && their_name != from;
            if !both && !unmerged.contains(from) {
                continue;
            }
            // Deleted on a side, or a name that is another document's there.
            if self.blob(head, our_name)?.is_none()
                || self.blob(target, their_name)?.is_none()
                || self.blob(target, our_name)?.is_some()
                || self.blob(head, their_name)?.is_some()
            {
                continue;
            }
            out.push(TwoNames {
                from: from.clone(),
                ours: our_name.clone(),
                theirs: their_name.clone(),
                kept: if their_name != from { their_name.clone() } else { our_name.clone() },
            });
        }
        Ok(out)
    }

    /// In a merge under way, give a document under two names one: the
    /// remote's when it renamed it, which other machines have already seen.
    /// Both sides' edits are merged there; edits that can't be are held there, as any conflict is.
    /// Answers the hold's path and this side's text when it is held.
    pub(super) fn settle_two_names(
        &mut self,
        two: &TwoNames,
        head: &str,
        target: &str,
    ) -> Result<Option<(String, Option<String>)>, SyncError> {
        let base = self.git.ok(&["merge-base", head, target])?;
        let base = self.blob(base.split_whitespace().next().unwrap_or(""), &two.from)?;
        let ours = self.blob(head, &two.ours)?;
        let theirs = self.blob(target, &two.theirs)?;
        for name in [&two.from, &two.ours, &two.theirs] {
            if *name != two.kept {
                self.stage_repo_path(name, None)?;
            }
        }
        if let (Some(from), Some(to)) = (self.layout.docs_path(&two.ours), self.layout.docs_path(&two.kept)) {
            if from != to {
                self.note_move(Move::new(from, to));
            }
        }
        let merged = crate::merge::resolve(
            base.as_deref().unwrap_or(""),
            ours.as_deref().unwrap_or(""),
            theirs.as_deref().unwrap_or(""),
        );
        if let MergeResult::Resolved(content) = merged {
            self.stage_repo_path(&two.kept, Some(&content))?;
            return Ok(None);
        }
        self.stage_repo_path(&two.kept, theirs.as_deref())?;
        let Some(path) = self.layout.docs_path(&two.kept) else {
            return Ok(None);
        };
        self.conflicts
            .hold(Conflict {
                path: path.clone(),
                base,
                ours: ours.clone(),
                theirs,
                detected_at: crate::fs::paths::iso8601_now(),
            })
            .map_err(|e| io("recording a conflict", e))?;
        Ok(Some((path, ours)))
    }

    /// `content` of the document at `repo_path` with its links to this
    /// side's names in `twice` pointing at the ones that were kept.
    pub(super) fn with_kept_names(&self, repo_path: &str, content: &str, twice: &[TwoNames]) -> Option<String> {
        let doc = self.layout.docs_path(repo_path)?;
        let mut out: Option<String> = None;
        for two in twice {
            let (Some(from), Some(to)) = (self.layout.docs_path(&two.ours), self.layout.docs_path(&two.kept)) else {
                continue;
            };
            if from == to {
                continue;
            }
            let rename = relink::Rename {
                from: &from,
                to: &to,
                unique: true,
            };
            if let Some(next) = relink::retarget(out.as_deref().unwrap_or(content), &doc, rename) {
                out = Some(next);
            }
        }
        out
    }

    /// Point every document's links at the kept names, in a merge under way.
    /// Those in `skip` (worktree-relative) and the held ones are left.
    pub(super) fn relink_kept_names(&self, twice: &[TwoNames], skip: &BTreeSet<String>) -> Result<(), SyncError> {
        if twice.is_empty() {
            return Ok(());
        }
        let root = self.layout.docs_root();
        for doc in relink::documents(&root) {
            let repo_path = self.layout.repo_path(&doc);
            if skip.contains(&repo_path) || self.conflicts.is_held(&doc) {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(root.join(&doc)) else {
                continue;
            };
            if let Some(next) = self.with_kept_names(&repo_path, &content, twice) {
                self.stage_repo_path(&repo_path, Some(&next))?;
            }
        }
        Ok(())
    }

    /// A worktree-relative path's content in `commit`; `None` when it isn't
    /// there.
    fn blob(&self, commit: &str, repo_path: &str) -> Result<Option<String>, SyncError> {
        let spec = format!("{commit}:{repo_path}");
        if !self.git.run(&["cat-file", "-e", &spec], crate::git::LOCAL_DEADLINE)?.success() {
            return Ok(None);
        }
        Ok(Some(String::from_utf8_lossy(&self.git.bytes(&["cat-file", "blob", &spec])?).into_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_move_takes_what_is_under_a_folder() {
        let folder = Move::new("Plans", "Archive/Plans");
        assert_eq!(folder.apply("Plans/a.md").as_deref(), Some("Archive/Plans/a.md"));
        assert_eq!(folder.apply("Plans").as_deref(), Some("Archive/Plans"));
        assert_eq!(folder.apply("Plans-2/a.md"), None);
        assert_eq!(Move::new("a.md", "b.md").apply("a.md").as_deref(), Some("b.md"));
    }
}
