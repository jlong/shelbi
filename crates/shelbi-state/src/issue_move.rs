//! Moving one issue between a tracker project's two homes
//! (`Plans/tracker-per-workflow.md` §5, D12, and the user's U1 and U2).
//!
//! `shelbi issue track <id>` makes a local issue a tracker issue, `shelbi
//! issue untrack <id>` makes a tracker issue local, and `shelbi workflow
//! move-issues` runs the same move over a workflow's mismatched issues. The
//! daemon runs each one (`MutationKind::MoveHome`), so a far client's move
//! happens on the hub. Either way the issue keeps its id, so its branch, its
//! overlay, its events and a subtask's `task:` reference all still hold.
//!
//! * **Local to tracker** ([`HomeTarget::Tracker`]): the tracker issue is
//!   created with the project's filters (the tracker store's own `add`), the
//!   Shelbi metadata carrying the same id, in the same status (a local issue
//!   in a tracker project uses the tracker's status catalog, D15), with its
//!   comments and `pr`. Only then are `tasks/<id>.md` and its comments
//!   removed: a failed create leaves the local issue as it was. An issue that
//!   was made local earlier still has its canceled tracker copy, so that copy
//!   is reopened instead of creating a second one (it keeps `ENG-482`).
//! * **Tracker to local** ([`HomeTarget::Local`]): `tasks/<id>.md` is
//!   written first (body, status, params, `pr`, the tracker's rank so it
//!   keeps its place, `assigned_to` from the overlay) with the comments, then
//!   the tracker issue gets a comment saying it moved, is canceled (Linear's
//!   canceled state, GitHub's close as not planned) and stamped `moved:
//!   local` ([`crate::split_store::moved_away`] keeps it off the board). A
//!   failed cancel takes the local copy back out, so nothing changed.
//!
//! An issue a workspace is working on (an active status) doesn't move
//! ([`move_refusal`]): `Stop <workspace> first`.

use std::collections::BTreeMap;

use shelbi_core::{
    Column, Error, IssueTrackerBackend, Result, StatusCategory, ISSUE_MOVED_KEY, ISSUE_MOVED_LOCAL,
    ISSUE_RANK_KEY,
};

use crate::issue_store::{is_terminal_column, IssueFields, IssueStore, PrioMove};
use crate::{IssueFile, IssueHome, SplitStore};

/// The tracker-metadata key beside `moved: local` counting the comments
/// copied onto Shelbi's board with it (a string, as params are): the first
/// that many local comments are the tracker's own, so a move back copies only
/// the ones after them.
const MOVED_COMMENTS_KEY: &str = "moved_comments";

/// Where a move sends an issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeTarget {
    /// Onto Shelbi's own board (`shelbi issue untrack`).
    Local,
    /// Into the project's tracker (`shelbi issue track`).
    Tracker,
}

impl HomeTarget {
    /// The target that sends an issue living at `home` to the other place.
    pub fn away_from(home: &IssueHome) -> Self {
        if home.is_local() {
            HomeTarget::Tracker
        } else {
            HomeTarget::Local
        }
    }

    /// Whether an issue living at `home` is already here.
    pub fn holds(self, home: &IssueHome) -> bool {
        home.is_local() == (self == HomeTarget::Local)
    }
}

/// What a move did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedHome {
    pub id: String,
    pub to: HomeTarget,
    /// The tracker's name for the issue after a move into it (`ENG-482`,
    /// `#12`), or before a move out of it.
    pub identifier: Option<String>,
    /// Whether an earlier tracker copy was reopened instead of a new one
    /// created.
    pub reopened: bool,
    /// Comments copied with it.
    pub comments: usize,
    /// Steps that didn't finish but don't undo the move, one line each.
    pub warnings: Vec<String>,
    /// What the tracker create has to say: the board rule it went under.
    pub notes: Vec<String>,
}

/// The tracker's display name: `Linear`, `GitHub`.
pub fn tracker_title(backend: IssueTrackerBackend) -> &'static str {
    match backend {
        IssueTrackerBackend::Github => "GitHub",
        IssueTrackerBackend::Linear => "Linear",
        IssueTrackerBackend::Jira => "Jira",
        IssueTrackerBackend::FileSystem => "Shelbi's board",
    }
}

/// The comment a tracker issue gets when it is made local.
pub fn moved_local_comment(viewer: Option<&str>) -> String {
    match viewer.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => format!("Moved to a local Shelbi board by {v}."),
        None => "Moved to a local Shelbi board.".to_string(),
    }
}

/// The comment a reopened tracker copy gets when the issue moves back.
pub fn moved_back_comment(viewer: Option<&str>) -> String {
    match viewer.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => format!("Moved back from a local Shelbi board by {v}."),
        None => "Moved back from a local Shelbi board.".to_string(),
    }
}

/// Why issue `tf` can't move now, when it can't: a workspace is working on
/// it (its status is active). `Stop <workspace> first`, or with no workspace
/// assigned, `Move it out of <status> first`.
pub fn move_refusal(project: &str, tf: &IssueFile) -> Option<String> {
    let catalog = crate::load_project_statuses(project).ok();
    let status = catalog.as_ref().and_then(|c| c.get(tf.task.column.as_str()));
    let category = status.map_or_else(|| tf.task.column.category(), |s| s.category);
    if category != StatusCategory::Active {
        return None;
    }
    Some(match tf.task.assigned_to.as_deref().filter(|w| !w.is_empty()) {
        Some(ws) => format!("Stop {ws} first"),
        None => {
            let name = status.map_or_else(|| tf.task.column.default_status_name().to_string(), |s| s.name.clone());
            format!("Move it out of {name} first")
        }
    })
}

/// The note when an issue's workflow changes to one whose `tracked` setting
/// disagrees with where the issue lives (plan D11): the workflow never moves
/// it. `name` is how the issue is shown (its tracker identifier, else its
/// id). `None` when they agree, or with no tracker.
pub fn workflow_home_note(name: &str, home: &IssueHome, tracked: bool, tracker: IssueTrackerBackend) -> Option<String> {
    if !tracker.is_remote() {
        return None;
    }
    let title = tracker_title(tracker);
    match (home.is_local(), tracked) {
        (false, false) => Some(format!("{name} stays in {title}. Make it local from its menu.")),
        (true, true) => Some(format!("{name} stays on Shelbi's board. Move it to {title} from its menu.")),
        _ => None,
    }
}

/// [`workflow_home_note`] for issue `tf` of `project` moving onto
/// `workflow` (the project's default when `None`).
pub fn workflow_change_note(project: &str, tf: &IssueFile, workflow: Option<&str>) -> Option<String> {
    let p = crate::load_project(project).ok()?;
    let backend = p.issue_tracker.backend;
    if !backend.is_remote() {
        return None;
    }
    let name = workflow.unwrap_or_else(|| p.default_workflow_name());
    let tracked = crate::load_workflow(project, name).map_or(true, |w| w.tracked);
    let shown = tf.home.identifier().unwrap_or(&tf.task.id).to_string();
    workflow_home_note(&shown, &tf.home, tracked, backend)
}

/// `project`'s split store, for a move: its tracker half behind the process
/// cache, and its local board. Refuses a project with no tracker.
fn split_store(project: &str) -> Result<(SplitStore, IssueTrackerBackend)> {
    let cfg = crate::load_project_tracker(project)?;
    if !cfg.backend.is_remote() {
        return Err(Error::Other(format!(
            "project `{project}` has no issue tracker: every issue is already on Shelbi's board"
        )));
    }
    let tracker = crate::issue_store::cached_tracker_store(project, &cfg)?;
    Ok((SplitStore::new(project, tracker), cfg.backend))
}

/// Move issue `id` of `project` to `to`. See the module docs. Into the
/// tracker, a new tracker issue is created under the board rules with
/// `rule_ask` (the default rule when `None`), and refused when no rule would
/// show it (`Plans/tracker-matching-rules.md` §3.7).
pub fn move_issue_home(project: &str, id: &str, to: HomeTarget, rule_ask: Option<crate::RuleAsk>) -> Result<MovedHome> {
    let (split, backend) = split_store(project)?;
    move_issue_home_with(project, &split, backend, id, to, rule_ask.unwrap_or_else(crate::RuleAsk::cli))
}

/// [`move_issue_home`] over an explicit store (tests), with the default rule.
pub fn move_issue_home_in(
    project: &str,
    split: &SplitStore,
    backend: IssueTrackerBackend,
    id: &str,
    to: HomeTarget,
) -> Result<MovedHome> {
    move_issue_home_with(project, split, backend, id, to, crate::RuleAsk::cli())
}

/// [`move_issue_home`] over an explicit store and rule ask.
pub fn move_issue_home_with(
    project: &str,
    split: &SplitStore,
    backend: IssueTrackerBackend,
    id: &str,
    to: HomeTarget,
    rule_ask: crate::RuleAsk,
) -> Result<MovedHome> {
    shelbi_core::validate_task_id(id)?;
    let tf = split
        .get(id)?
        .ok_or_else(|| Error::Other(format!("issue `{id}` not found")))?;
    let title = tracker_title(backend);
    if to.holds(&tf.home) {
        return Err(Error::Other(match to {
            HomeTarget::Local => format!("`{id}` is already on Shelbi's board"),
            HomeTarget::Tracker => format!("`{id}` is already in {title}"),
        }));
    }
    if is_terminal_column(&tf.task.column) {
        return Err(Error::Other(format!(
            "`{id}` is {}: only open issues move",
            tf.task.column.default_status_name().to_lowercase()
        )));
    }
    if let Some(why) = move_refusal(project, &tf) {
        return Err(Error::Other(format!(
            "`{id}` can't move while a workspace is working on it. {why}."
        )));
    }
    match to {
        HomeTarget::Tracker => to_tracker(project, split, tf, rule_ask),
        HomeTarget::Local => to_local(project, split, tf),
    }
}

/// The issue's place in its merged column, for keeping it there after a move.
fn merged_position(split: &SplitStore, tf: &IssueFile) -> Option<u32> {
    if is_terminal_column(&tf.task.column) {
        return None;
    }
    split.position_in_column(&tf.task.id, &tf.task.column).ok()?.map(|p| p as u32)
}

/// The local issue's params as a tracker carries them: without the
/// merged-column rank, which means nothing there.
fn tracker_params(tf: &IssueFile) -> BTreeMap<String, yaml_serde::Value> {
    tf.task
        .params
        .iter()
        .filter(|(k, _)| ![ISSUE_RANK_KEY, ISSUE_MOVED_KEY, MOVED_COMMENTS_KEY].contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn to_tracker(project: &str, split: &SplitStore, tf: IssueFile, rule_ask: crate::RuleAsk) -> Result<MovedHome> {
    let id = tf.task.id.clone();
    let tracker = split.tracker();
    let local = split.local();
    let comments = local.list_comments(&id)?;
    let position = merged_position(split, &tf);
    let mut warnings = Vec::new();
    let mut notes = Vec::new();

    // A copy left behind when the issue was made local is reopened, so the
    // tracker keeps one issue (and its identifier) per id.
    let earlier = tracker.get(&id)?;
    let reopened = match &earlier {
        Some(old) if crate::split_store::moved_away(old) => true,
        Some(old) => {
            return Err(Error::Other(format!(
                "the tracker already holds `{id}` ({}); `shelbi doctor` names both copies",
                old.home.identifier().unwrap_or("another issue")
            )))
        }
        None => false,
    };

    let mut copied = 0usize;
    if reopened {
        let old = earlier.expect("checked above");
        let mut params: BTreeMap<String, Option<yaml_serde::Value>> =
            tracker_params(&tf).into_iter().map(|(k, v)| (k, Some(v))).collect();
        // Every param the old copy had that the local issue doesn't is
        // cleared, `moved:` with them.
        for k in old.task.params.keys() {
            params.entry(k.clone()).or_insert(None);
        }
        tracker.set_fields(
            &id,
            IssueFields {
                branch: Some(tf.task.branch.clone()),
                depends_on: Some(tf.task.depends_on.clone()),
                prefers_machine: Some(tf.task.prefers_machine.clone()),
                assigned_to: None,
                title: Some(tf.task.title.clone()),
                workflow: Some(tf.task.workflow.clone()),
                body: Some(tf.body.clone()),
                pr: Some(tf.task.pr.clone()),
                zen: Some(tf.task.zen.clone()),
                launch: Some(tf.task.launch.clone()),
                params,
            },
        )?;
        tracker.move_status(&id, &tf.task.column, "moved back from Shelbi's board")?;
        // The comments made on Shelbi's board since it was made local: the
        // first ones are the tracker's own, copied over at that move.
        let theirs = old.task.param_str(MOVED_COMMENTS_KEY).and_then(|n| n.parse::<usize>().ok()).unwrap_or(0);
        for c in comments.iter().skip(theirs) {
            tracker.add_comment(&id, &crate::issue_migrate::migrated_comment_body(c))?;
            copied += 1;
        }
        if let Err(e) = tracker.add_comment(&id, &moved_back_comment(tracker.viewer_login().as_deref())) {
            warnings.push(format!("couldn't comment on the reopened issue: {e}"));
        }
    } else {
        let mut spec = crate::issue_migrate::new_issue_from(&tf);
        spec.params = tracker_params(&tf);
        // Created at the end of the tracker's column, then put back in its
        // place in the merged column below.
        spec.priority = None;
        spec.rule_ask = Some(rule_ask);
        let added = tracker.add_with_assignees(spec)?;
        warnings.extend(added.warnings);
        notes.extend(added.notes);
        for c in &comments {
            if let Err(e) = tracker.add_comment(&id, &crate::issue_migrate::migrated_comment_body(c)) {
                return Err(Error::Other(format!(
                    "`{id}` was created in the tracker, but copying its comments failed, so the \
                     local issue was kept (both copies exist; `shelbi doctor` names them): {e}"
                )));
            }
            copied += 1;
        }
    }

    // Workspace routing rides the overlay on a tracker issue.
    if let Some(ws) = tf.task.assigned_to.as_deref() {
        if let Err(e) = crate::set_task_assignment(project, &id, Some(ws)) {
            warnings.push(format!("couldn't keep its workspace ({ws}): {e}"));
        }
    }

    // The tracker holds it now: the local copy goes, comments and all.
    local.delete(&id)?;
    if let Ok(dir) = crate::project_dir(project).map(|d| d.join("comments").join(&id)) {
        if dir.exists() {
            if let Err(e) = std::fs::remove_dir_all(&dir) {
                warnings.push(format!("couldn't remove its local comments ({}): {e}", dir.display()));
            }
        }
    }
    if let Some(p) = position {
        if let Err(e) = split.set_priority(&id, PrioMove::Set(p)) {
            warnings.push(format!("couldn't keep its place in {}: {e}", tf.task.column));
        }
    }
    let identifier = split
        .tracker()
        .get(&id)
        .ok()
        .flatten()
        .and_then(|t| t.home.identifier().map(str::to_string));
    Ok(MovedHome {
        id,
        to: HomeTarget::Tracker,
        identifier,
        reopened,
        comments: copied,
        warnings,
        notes,
    })
}

fn to_local(project: &str, split: &SplitStore, tf: IssueFile) -> Result<MovedHome> {
    let id = tf.task.id.clone();
    let tracker = split.tracker();
    let local = split.local();
    if crate::task_path(project, &id)?.exists() {
        return Err(Error::Other(format!("Shelbi's board already holds `{id}`")));
    }
    let comments = tracker.list_comments(&id)?;

    // The local issue first, in the tracker card's place: its order value
    // is the merged column's rank space (D7).
    let mut task = tf.task.clone();
    task.params.remove(ISSUE_MOVED_KEY);
    task.params.remove(MOVED_COMMENTS_KEY);
    task.priority = crate::list_column(project, task.column.clone())?.len() as u32;
    if !is_terminal_column(&task.column) {
        task.set_rank(Some(tf.home.rank().unwrap_or(tf.task.priority as f64)));
    }
    task.assigned_to = crate::get_task_assignment(project, &id)?.or(task.assigned_to);
    crate::save_task(project, &task, &tf.body)?;
    let undo = |e: Error| -> Error {
        let _ = local.delete(&id);
        if let Ok(dir) = crate::project_dir(project).map(|d| d.join("comments").join(&id)) {
            let _ = std::fs::remove_dir_all(dir);
        }
        e
    };
    let mut copied = 0usize;
    for c in &comments {
        local
            .add_comment(&id, &crate::issue_migrate::migrated_comment_body(c))
            .map_err(undo)?;
        copied += 1;
    }

    // Then the tracker copy: said, canceled, stamped. Until the cancel lands
    // the move can be taken back; after it, the local copy stands.
    let mut warnings = Vec::new();
    let viewer = tracker.viewer_login();
    if let Err(e) = tracker.add_comment(&id, &moved_local_comment(viewer.as_deref())) {
        warnings.push(format!("couldn't comment on the tracker issue: {e}"));
    }
    tracker
        .cancel(&id, "made local")
        .map_err(|e| undo(Error::Other(format!("canceling it in the tracker failed, so nothing moved: {e}"))))?;
    // The overlay is the tracker's; the local file holds it now.
    let _ = crate::set_task_assignment(project, &id, None);
    let mut stamp = BTreeMap::new();
    stamp.insert(
        ISSUE_MOVED_KEY.to_string(),
        Some(yaml_serde::Value::String(ISSUE_MOVED_LOCAL.to_string())),
    );
    stamp.insert(MOVED_COMMENTS_KEY.to_string(), Some(yaml_serde::Value::String(copied.to_string())));
    if let Err(e) = tracker.set_fields(&id, IssueFields { params: stamp, ..Default::default() }) {
        warnings.push(format!(
            "it was canceled in the tracker, but marking it as moved failed ({e}); the local issue \
             is the one on the board"
        ));
    }
    Ok(MovedHome {
        id,
        to: HomeTarget::Local,
        identifier: tf.home.identifier().map(str::to_string),
        reopened: false,
        comments: copied,
        warnings,
        notes: Vec::new(),
    })
}

/// The open issues on `workflow` of `project` that live in the other place
/// than `to`: what `shelbi workflow move-issues` moves (U2). `workflow` is
/// matched against each issue's own, else the project's default.
pub fn workflow_move_candidates(project: &str, workflow: &str, to: HomeTarget) -> Result<Vec<IssueFile>> {
    let p = crate::load_project(project)?;
    if !p.issue_tracker.backend.is_remote() {
        return Err(Error::Other(format!(
            "project `{project}` has no issue tracker: every issue is already on Shelbi's board"
        )));
    }
    let default = p.default_workflow_name().to_string();
    let catalog = crate::load_project_statuses(project).ok();
    let closed = |col: &Column| {
        is_terminal_column(col)
            || catalog
                .as_ref()
                .and_then(|c| c.get(col.as_str()))
                .is_some_and(|s| matches!(s.category, StatusCategory::Done | StatusCategory::Archived))
    };
    let store = crate::issue_store_for(project)?;
    // Live: an issue that changed homes a moment ago is a candidate too.
    Ok(store
        .list_open_live()?
        .into_iter()
        .filter(|tf| tf.task.workflow.as_deref().unwrap_or(&default) == workflow)
        .filter(|tf| !to.holds(&tf.home) && !closed(&tf.task.column))
        .collect())
}

/// Whether `issue`'s workflow (or the project's default) is set to track
/// its issues in the tracker: the workflow's own setting, whatever the
/// project's tracker is today (Connect to an Issue tracker asks before
/// there is one). A workflow that can't be read counts as tracked, as new
/// workflows are.
pub fn issue_workflow_tracked(project: &str, issue: &shelbi_core::Issue) -> bool {
    let name = match crate::load_project(project) {
        Ok(p) => crate::resolve_task_workflow_name(&p, issue).to_string(),
        Err(_) => issue.workflow_or_default().to_string(),
    };
    crate::load_workflow(project, &name).map_or(true, |w| w.tracked)
}

/// How many of `project`'s local issues are on workflows that keep their
/// issues on Shelbi's board: the ones a move to the tracker leaves where
/// they are.
pub fn local_issues_staying(project: &str) -> usize {
    crate::list_tasks(project)
        .map(|all| all.iter().filter(|tf| !issue_workflow_tracked(project, &tf.task)).count())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
