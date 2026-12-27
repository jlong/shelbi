//! What a diff is compared with: its base branch.
//!
//! By default that's the branch the work will merge into, so what's reviewed is
//! what will merge:
//!
//! 1. the base of the task's open pull request, if it has one;
//! 2. else the branch the task's workflow merges into (a subtask's parent task
//!    branch, a templated `base_branch`), through the same
//!    [`shelbi_core::Workflow::merge_target`] the merge transition uses;
//! 3. else the project's base branch.
//!
//! The backend answers 2 and 3 ([`resolve_default`]) before the first read. The
//! pull request comes from the PR reader the view already runs, so no second
//! GitHub read is spent on it: when it says the PR is open on another base,
//! [`BaseView::adopt_pr`] makes that the default, and the diff reads again.
//!
//! The reader can pick another branch, or type a ref, for as long as the view
//! is open ([`BaseView::chosen`]). A ref that can't be read keeps the diff that
//! was on show, and says why ([`BaseView::failed`]).

use serde::{Deserialize, Serialize};
use shelbi_core::{Issue, Project, Workflow};

/// Where the default base came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BaseSource {
    /// The task's open pull request, by number.
    PullRequest(u64),
    /// The task's workflow merges into it.
    Workflow,
    /// The project's base branch.
    Project,
}

impl BaseSource {
    /// How the header and the picker say it.
    pub fn label(&self) -> String {
        match self {
            BaseSource::PullRequest(n) => format!("PR #{n} base"),
            BaseSource::Workflow => "merge target".to_string(),
            BaseSource::Project => "project base".to_string(),
        }
    }
}

/// A target's default base, and the project's (which the picker always lists).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefaultBase {
    pub branch: String,
    pub source: BaseSource,
    pub project_base: String,
}

impl DefaultBase {
    /// The project's base branch, as the default.
    pub fn project(project_base: impl Into<String>) -> DefaultBase {
        let project_base = project_base.into();
        DefaultBase { branch: project_base.clone(), source: BaseSource::Project, project_base }
    }
}

/// The default base for `task` (or for a workspace with none), short of a pull
/// request: the branch its workflow merges into, else the project's base. A
/// workflow that can't be read, or names a param the task lacks, leaves the
/// project's base: the merge itself would refuse, and the diff still reads.
pub fn resolve_default(project_name: &str, project: &Project, task: Option<&Issue>) -> DefaultBase {
    let project_base = project.base_branch().to_string();
    let Some(task) = task else { return DefaultBase::project(project_base) };
    let target = shelbi_state::load_task_workflow(project_name, project, task)
        .ok()
        .and_then(|workflow| workflow_target(&workflow, task));
    default_from(project_base, target)
}

/// What `workflow` merges `task` into, if it says.
pub fn workflow_target(workflow: &Workflow, task: &Issue) -> Option<String> {
    workflow
        .merge_target(&task.string_params())
        .ok()
        .flatten()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

/// The default, given the workflow's target.
pub fn default_from(project_base: String, workflow_target: Option<String>) -> DefaultBase {
    match workflow_target {
        Some(branch) if branch != project_base => DefaultBase { branch, source: BaseSource::Workflow, project_base },
        _ => DefaultBase::project(project_base),
    }
}

/// Refuse a ref git would read as something else: an option, or more than one
/// argument. Anything else is git's to resolve, and to refuse in its words.
pub fn check_ref(name: &str) -> Result<(), String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Type a branch, tag or commit to compare with".to_string());
    }
    if trimmed.starts_with('-') {
        return Err(format!("`{trimmed}` isn't a branch or a commit"));
    }
    if trimmed.len() > 255 || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!("`{trimmed}` isn't a branch or a commit"));
    }
    Ok(())
}

/// The branches a picker lists, as git names them: local first, then remote.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BranchList {
    pub local: Vec<String>,
    pub remote: Vec<String>,
}

/// What a view knows of its base.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BaseView {
    /// The default, once the backend has said.
    pub default: Option<DefaultBase>,
    /// The reader's pick. `None` follows the default.
    pub chosen: Option<String>,
    /// A read against this was asked for and hasn't answered.
    pub asked: Option<String>,
    /// Why the last base asked for couldn't be read: `(ref, why)`.
    pub failed: Option<(String, String)>,
    /// The picker's list, once read.
    pub branches: Option<Result<BranchList, String>>,
    /// A read of the list is out.
    pub listing: bool,
}

impl BaseView {
    /// What the diff should be read against: the pick, else the default.
    pub fn wanted(&self) -> Option<&str> {
        self.chosen.as_deref().or(self.default.as_ref().map(|d| d.branch.as_str()))
    }

    /// Whether `name` is the default.
    pub fn is_default(&self, name: &str) -> bool {
        self.default.as_ref().is_some_and(|d| d.branch == name)
    }

    /// The backend's default arrived.
    pub fn set_default(&mut self, default: DefaultBase) {
        // A PR's base, once known, outranks what the backend can work out on
        // its own: keep it across a re-read.
        if let Some(BaseSource::PullRequest(_)) = self.default.as_ref().map(|d| &d.source) {
            return;
        }
        self.default = Some(default);
    }

    /// The task's pull request is open on `base`: that's the default now. A
    /// view following the default reads again ([`Self::drift`]).
    pub fn adopt_pr(&mut self, number: u64, base: &str) {
        let base = base.trim();
        if base.is_empty() {
            return;
        }
        let project_base = self.default.as_ref().map_or_else(|| base.to_string(), |d| d.project_base.clone());
        self.default = Some(DefaultBase { branch: base.to_string(), source: BaseSource::PullRequest(number), project_base });
    }

    /// The base to read again against, when what's on show (`shown`) isn't what
    /// the view wants and nothing's on its way: the default moved under a view
    /// following it. A base that just failed isn't asked for again.
    pub fn drift(&self, shown: &str) -> Option<String> {
        let wanted = self.wanted()?;
        if shown.is_empty() || wanted == shown || self.asked.is_some() {
            return None;
        }
        if self.failed.as_ref().is_some_and(|(r, _)| r == wanted) {
            return None;
        }
        Some(wanted.to_string())
    }

    /// The reader picked `name`. Returns the ref to read against, if that's a
    /// change; picking the default goes back to following it.
    pub fn choose(&mut self, name: &str, shown: &str) -> Result<Option<String>, String> {
        let name = name.trim();
        check_ref(name)?;
        self.chosen = if self.is_default(name) { None } else { Some(name.to_string()) };
        self.failed = None;
        if name == shown && self.asked.is_none() {
            return Ok(None);
        }
        self.asked = Some(name.to_string());
        Ok(Some(name.to_string()))
    }

    /// A read against `against` landed.
    pub fn loaded(&mut self, against: &str) {
        if self.asked.as_deref() == Some(against) {
            self.asked = None;
        }
        if !against.is_empty() && self.failed.as_ref().is_some_and(|(r, _)| r == against) {
            self.failed = None;
        }
    }

    /// The read against `asked` failed: the pick goes back to what's on show.
    pub fn refused(&mut self, asked: String, why: String, shown: &str) {
        self.asked = None;
        self.chosen = if shown.is_empty() || self.is_default(shown) { None } else { Some(shown.to_string()) };
        self.failed = Some((asked, why));
    }
}

/// The header's "compared with" control: what both clients draw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseHeader {
    /// The branch the diff on show is compared with, or the one being read.
    /// Empty until the first read says.
    pub branch: String,
    /// It's the default.
    pub is_default: bool,
    /// What the TUI says beside it: `PR #12 base · default`, or `default:
    /// main`. The desktop's menu says which branch is the default.
    pub note: String,
    /// A read against `branch` is on its way.
    pub reading: bool,
    /// Why the last pick couldn't be read.
    pub error: Option<String>,
}

impl BaseHeader {
    /// The header for a view whose changes on show were read against `shown`.
    pub fn of(view: &BaseView, shown: &str) -> BaseHeader {
        let branch = view
            .asked
            .clone()
            .or_else(|| (!shown.is_empty()).then(|| shown.to_string()))
            .or_else(|| view.wanted().map(str::to_string))
            .unwrap_or_default();
        let is_default = view.is_default(&branch);
        let note = match &view.default {
            Some(d) if is_default => format!("{} · default", d.source.label()),
            Some(d) => format!("default: {}", d.branch),
            None => String::new(),
        };
        BaseHeader {
            branch,
            is_default,
            note,
            reading: view.asked.is_some(),
            error: view.failed.as_ref().map(|(name, why)| format!("Couldn't compare with `{name}`: {why}")),
        }
    }

    /// The control's label: the branch, or a placeholder before the first
    /// read. Each client adds its own arrow.
    pub fn label(&self) -> String {
        if self.branch.is_empty() {
            "…".to_string()
        } else {
            self.branch.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(default: &str, source: BaseSource) -> BaseView {
        BaseView {
            default: Some(DefaultBase { branch: default.into(), source, project_base: "main".into() }),
            ..BaseView::default()
        }
    }

    fn issue(params: serde_json::Value) -> Issue {
        let mut fields = serde_json::json!({
            "id": "sub-1", "title": "Sub", "column": "todo", "priority": 0,
            "created_at": "2026-12-18T00:00:00Z", "updated_at": "2026-12-18T00:00:00Z",
        });
        fields.as_object_mut().unwrap().extend(params.as_object().unwrap().clone());
        serde_json::from_value(fields).unwrap()
    }

    #[test]
    fn a_subtask_merges_into_its_parent_task_branch() {
        let sub = issue(serde_json::json!({ "task": "parent" }));
        let target = workflow_target(&shelbi_core::subtask_workflow(), &sub);
        assert_eq!(target.as_deref(), Some("task/parent"));
        let d = default_from("main".into(), target);
        assert_eq!((d.branch.as_str(), &d.source), ("task/parent", &BaseSource::Workflow));
    }

    #[test]
    fn a_plain_task_and_a_subtask_missing_its_parent_use_the_project_base() {
        let plain = issue(serde_json::json!({}));
        // The shipped task workflow names `main`: the project's base, as such.
        let task = workflow_target(&shelbi_core::task_workflow(), &plain);
        assert_eq!(default_from("main".into(), task), DefaultBase::project("main"));
        assert_eq!(workflow_target(&shelbi_core::default_workflow(), &plain), None);
        // `{{task}}` can't resolve: the merge would refuse, the diff still reads.
        assert_eq!(workflow_target(&shelbi_core::subtask_workflow(), &plain), None);
        assert_eq!(default_from("main".into(), None), DefaultBase::project("main"));
    }

    #[test]
    fn a_merge_edge_target_wins_over_the_git_base() {
        let yaml = "name: stacked\nstatuses:\n- { id: todo, name: Todo, category: ready, owner: agent }\n- { id: done, name: Done, category: done, owner: user }\ntransitions:\n- from: todo\n  to: done\n  actions: [merge]\n  target: release/{{train}}\ngit:\n  base_branch: develop\n";
        let workflow = Workflow::from_yaml_str(yaml).unwrap();
        let task = issue(serde_json::json!({ "train": "7" }));
        assert_eq!(workflow_target(&workflow, &task).as_deref(), Some("release/7"));
    }

    #[test]
    fn the_workflow_target_is_the_default_unless_it_is_the_project_base() {
        let d = default_from("main".into(), Some("task/parent".into()));
        assert_eq!((d.branch.as_str(), &d.source), ("task/parent", &BaseSource::Workflow));
        assert_eq!(default_from("main".into(), Some("main".into())).source, BaseSource::Project);
        assert_eq!(default_from("main".into(), None), DefaultBase::project("main"));
    }

    #[test]
    fn an_open_pr_moves_the_default_and_a_view_following_it_drifts() {
        let mut v = view("task/parent", BaseSource::Workflow);
        assert_eq!(v.drift("task/parent"), None);
        v.adopt_pr(7, "release");
        assert_eq!(v.default.as_ref().unwrap().source, BaseSource::PullRequest(7));
        assert_eq!(v.drift("task/parent"), Some("release".into()));
        // Nothing read yet: the first read asks for the default itself.
        assert_eq!(v.drift(""), None);
        // A backend re-read doesn't take the PR's place.
        v.set_default(DefaultBase::project("main"));
        assert_eq!(v.wanted(), Some("release"));

        let mut picked = view("task/parent", BaseSource::Workflow);
        picked.chosen = Some("main".into());
        picked.adopt_pr(7, "release");
        assert_eq!(picked.drift("main"), None);
    }

    #[test]
    fn a_pr_on_the_default_marks_it_without_a_read() {
        let mut v = view("task/parent", BaseSource::Workflow);
        v.adopt_pr(7, "task/parent");
        assert_eq!(v.drift("task/parent"), None);
        assert_eq!(v.default.unwrap().source.label(), "PR #7 base");
    }

    #[test]
    fn a_default_that_failed_is_not_asked_for_again() {
        let mut v = view("task/parent", BaseSource::Workflow);
        v.adopt_pr(7, "gone");
        v.asked = Some("gone".into());
        v.refused("gone".into(), "no such ref".into(), "task/parent");
        assert_eq!(v.chosen.as_deref(), Some("task/parent"));
        assert_eq!(v.drift("task/parent"), None);
    }

    #[test]
    fn choosing_the_default_follows_it_again() {
        let mut v = view("task/parent", BaseSource::Workflow);
        assert_eq!(v.choose("main", "task/parent"), Ok(Some("main".into())));
        assert_eq!(v.chosen.as_deref(), Some("main"));
        v.loaded("main");
        assert_eq!(v.choose("task/parent", "main"), Ok(Some("task/parent".into())));
        assert_eq!(v.chosen, None);
        // What's on show already: nothing to read.
        v.loaded("task/parent");
        assert_eq!(v.choose("task/parent", "task/parent"), Ok(None));
    }

    #[test]
    fn a_ref_that_fails_goes_back_to_what_was_shown() {
        let mut v = view("task/parent", BaseSource::Workflow);
        v.choose("nope", "task/parent").unwrap();
        v.refused("nope".into(), "no such ref".into(), "task/parent");
        assert_eq!(v.chosen, None);
        assert_eq!(v.wanted(), Some("task/parent"));
        assert_eq!(v.failed, Some(("nope".into(), "no such ref".into())));
    }

    #[test]
    fn the_header_names_the_base_and_marks_the_default() {
        let mut v = view("task/parent", BaseSource::Workflow);
        let h = BaseHeader::of(&v, "task/parent");
        assert_eq!((h.label().as_str(), h.is_default, h.note.as_str()), ("task/parent", true, "merge target · default"));
        v.choose("main", "task/parent").unwrap();
        let h = BaseHeader::of(&v, "task/parent");
        assert_eq!((h.branch.as_str(), h.reading, h.note.as_str()), ("main", true, "default: task/parent"));
        v.refused("main".into(), "gone".into(), "task/parent");
        let h = BaseHeader::of(&v, "task/parent");
        assert_eq!(h.branch, "task/parent");
        assert_eq!(h.error.as_deref(), Some("Couldn't compare with `main`: gone"));
        assert_eq!(BaseHeader::of(&BaseView::default(), "").label(), "…");
    }

    #[test]
    fn options_and_spaces_are_refused_before_git_sees_them() {
        assert!(check_ref("--output=/tmp/x").is_err());
        assert!(check_ref("a b").is_err());
        assert!(check_ref("").is_err());
        assert!(check_ref("origin/main").is_ok());
        assert!(check_ref("HEAD~3").is_ok());
    }
}
