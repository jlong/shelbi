//! `shelbi workflow <subcommand>` — manage the per-project workflow YAML
//! files that supersede the hardcoded five-column board.
//!
//! Workflows live at `~/.shelbi/projects/<project>/workflows/<name>.yaml`.
//! When no files exist the loader (`shelbi_state::list_workflows`) returns
//! a built-in default; these commands surface that fallback to the user
//! without writing anything until they explicitly run `new` or `edit`.

use std::fs;
use std::path::Path;

use anyhow::{anyhow, bail, Result};
use clap::Subcommand;
use shelbi_core::{default_project_statuses, default_workflow, ProjectStatuses, Workflow};

use super::require_project;

#[derive(Debug, Subcommand)]
pub enum WorkflowCmd {
    /// List every workflow declared under
    /// `~/.shelbi/projects/<project>/workflows/`. Shows the built-in
    /// default with a `·` marker when no files have been written yet.
    List,
    /// Print a workflow's per-status owner / agent table. Statuses are
    /// listed in the canonical `statuses.yaml` order, filtered to the
    /// subset the workflow declares.
    Show { name: String },
    /// Create a new workflow YAML pre-populated with the default
    /// statuses. Errors if a workflow with that name already exists.
    New {
        name: String,
        /// Open the new file in $EDITOR after creating it.
        #[arg(long)]
        edit: bool,
    },
    /// Open a workflow YAML in $EDITOR. When the file doesn't exist yet
    /// and the name is `default`, the built-in default is materialized
    /// first so the user has something concrete to tweak.
    Edit { name: String },
    /// Move the workflow's open issues that live in the other place than
    /// its Track in tracker setting says: onto Shelbi's board (`--to
    /// local`) or into the tracker (`--to tracker`). Each keeps its id,
    /// branch and comments; one a workspace is working on is skipped and
    /// reported. Changing the setting alone moves nothing.
    MoveIssues {
        name: String,
        #[arg(long, value_enum)]
        to: MoveIssuesTo,
    },
    /// Set up review workspaces to serve the project's website: `detect`
    /// proposes a review server from the project's own run scripts, `set`
    /// saves the one the user confirmed as the workflow's `review:` block.
    Serve {
        #[command(subcommand)]
        cmd: super::workflow_serve::ServeCmd,
    },
}

/// Where `shelbi workflow move-issues` sends them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum MoveIssuesTo {
    /// Onto Shelbi's own board.
    Local,
    /// Into the project's issue tracker.
    Tracker,
}

pub fn run(project_opt: Option<String>, cmd: WorkflowCmd) -> Result<()> {
    let project = require_project(project_opt)?;
    match cmd {
        WorkflowCmd::List => list(&project),
        WorkflowCmd::Show { name } => show(&project, &name),
        WorkflowCmd::New { name, edit } => new(&project, &name, edit),
        WorkflowCmd::Edit { name } => edit_cmd(&project, &name),
        WorkflowCmd::MoveIssues { name, to } => move_issues(&project, &name, to),
        WorkflowCmd::Serve { cmd } => super::workflow_serve::run(&project, cmd),
    }
}

/// `shelbi workflow move-issues`: the workflow editor's Move these N issues
/// (`shelbi_app::settings::workflow_editor::run_move`), each issue through
/// the daemon's move-home as `shelbi issue track` / `untrack` send it.
/// Issues a workspace is working on are skipped up front, with why.
fn move_issues(project: &str, name: &str, to: MoveIssuesTo) -> Result<()> {
    use shelbi_app::settings::workflow_editor::{run_move, MoveJob, MoveTo};
    shelbi_state::load_workflow(project, name).map_err(|e| anyhow!(e))?;
    let (target, move_to) = match to {
        MoveIssuesTo::Local => (shelbi_state::HomeTarget::Local, MoveTo::Local),
        MoveIssuesTo::Tracker => (shelbi_state::HomeTarget::Tracker, MoveTo::Tracker),
    };
    let candidates = shelbi_state::workflow_move_candidates(project, name, target).map_err(|e| anyhow!(e))?;
    let mut skipped = Vec::new();
    let mut ids = Vec::new();
    for tf in &candidates {
        match shelbi_state::move_refusal(project, tf) {
            Some(why) => skipped.push((tf.task.id.clone(), why)),
            None => ids.push(tf.task.id.clone()),
        }
    }
    let job = MoveJob { project: project.to_string(), workflow: name.to_string(), to: move_to, ids };
    let send = |m: &shelbi_app::Mutation| {
        let shelbi_app::Mutation::MoveIssueHome { id, to, .. } = m else {
            return Err("not a move".to_string());
        };
        super::mutate_client::run_mutation(project, id, shelbi_proto::control::MutationKind::MoveHome { to: *to, rule_ask: Default::default() })
            .map_err(|e| e.to_string())
    };
    let mut report = run_move(&job, &send).map_err(|e| anyhow!(e))?;
    for (id, why) in &skipped {
        eprintln!("skipped {id}: {why}");
    }
    for (id, why) in &report.skipped {
        eprintln!("skipped {id}: {why}");
    }
    skipped.append(&mut report.skipped);
    let place = match move_to {
        MoveTo::Local => "Shelbi's board",
        MoveTo::Tracker => shelbi_state::load_project_tracker(project)
            .map(|t| shelbi_state::issue_move::tracker_title(t.backend))
            .unwrap_or("the tracker"),
    };
    println!("{}", move_summary(report.moved.len(), skipped.len(), place));
    Ok(())
}

/// The last line of `shelbi workflow move-issues`.
fn move_summary(moved: usize, skipped: usize, place: &str) -> String {
    let issues = |n: usize| if n == 1 { "1 issue".to_string() } else { format!("{n} issues") };
    format!("moved {} to {place}, skipped {}", issues(moved), skipped)
}

fn list(project: &str) -> Result<()> {
    let workflows = shelbi_state::list_workflows(project).map_err(|e| anyhow!(e))?;
    let dir = shelbi_state::workflows_dir(project).map_err(|e| anyhow!(e))?;
    let tracker = has_tracker(project);
    for wf in &workflows {
        let on_disk = dir.join(format!("{}.yaml", wf.name)).exists();
        println!("{}", list_line(wf, on_disk, tracker));
    }
    Ok(())
}

/// One `workflow list` row. With an issue tracker connected it gains a
/// `tracked` / `local` column saying where new issues on the workflow go.
fn list_line(wf: &Workflow, on_disk: bool, tracker: bool) -> String {
    let marker = if on_disk { " " } else { "·" };
    let summary = format!("{} statuses", wf.statuses.len());
    let desc = wf.description.as_deref().unwrap_or("");
    let line = if tracker {
        format!("{marker} {:<20} {:<14} {:<8} {desc}", wf.name, summary, home(wf))
    } else {
        format!("{marker} {:<20} {:<14} {desc}", wf.name, summary)
    };
    line.trim_end().to_string()
}

/// Where new issues on `wf` live when the project has a tracker.
fn home(wf: &Workflow) -> &'static str {
    if wf.tracked {
        "tracked"
    } else {
        "local"
    }
}

/// True when the project has a remote issue tracker (Linear, GitHub), the
/// only case where a workflow's `tracked` setting means anything. A project
/// whose config can't be read is treated as having none.
fn has_tracker(project: &str) -> bool {
    shelbi_state::load_project_tracker(project)
        .map(|t| t.backend.is_remote())
        .unwrap_or(false)
}

fn show(project: &str, name: &str) -> Result<()> {
    // Either load the workflow (and the project's statuses.yaml) from
    // disk, or fall back to the built-in default. The fallback mirrors
    // `list`: it lets users probe the canonical shape on a fresh project
    // before any files have been written.
    let path = shelbi_state::workflow_path(project, name).map_err(|e| anyhow!(e))?;
    let (workflow, statuses): (Workflow, ProjectStatuses) = if path.exists() {
        let wf = shelbi_state::load_workflow(project, name).map_err(|e| anyhow!(e))?;
        let st = shelbi_state::load_project_statuses(project).map_err(|e| anyhow!(e))?;
        (wf, st)
    } else if name == "default" {
        (default_workflow(), default_project_statuses())
    } else {
        bail!("workflow `{name}` not found at {}", path.display());
    };
    if has_tracker(project) {
        println!("new issues: {}\n", home(&workflow));
    }
    print_table(&workflow, &statuses);
    Ok(())
}

/// Render the workflow → status table in canonical statuses.yaml order.
/// Columns are STATUS / OWNER / AGENT, matching the wireframe in
/// `Plans/shared-statuses.md`. Status order follows the project-wide
/// declaration in `statuses.yaml`; statuses the workflow doesn't include
/// are dropped from the listing.
fn print_table(workflow: &Workflow, statuses: &ProjectStatuses) {
    // Sort the workflow's statuses by their position in `statuses.yaml`
    // so a workflow that lists `[done, backlog]` still renders the
    // catalogue order. Unknown ids (won't happen for a loaded workflow,
    // but defensive for the built-in fallback paired with a custom
    // `statuses.yaml`) land at the end in declaration order.
    let mut entries: Vec<&shelbi_core::WorkflowStatus> = workflow.statuses.iter().collect();
    entries.sort_by_key(|s| statuses.position(&s.id).unwrap_or(usize::MAX));

    println!("{:<13} {:<8} AGENT", "STATUS", "OWNER");
    for st in entries {
        let owner = match st.owner {
            shelbi_core::Owner::User => "user",
            shelbi_core::Owner::Agent => "agent",
        };
        let agent = st.agent.as_deref().unwrap_or("—");
        println!("{:<13} {:<8} {}", st.id, owner, agent);
    }
}

fn new(project: &str, name: &str, edit_after: bool) -> Result<()> {
    validate_workflow_name(name)?;
    let path = shelbi_state::workflow_path(project, name).map_err(|e| anyhow!(e))?;
    if path.exists() {
        bail!("workflow `{name}` already exists at {}", path.display());
    }
    let dir = shelbi_state::workflows_dir(project).map_err(|e| anyhow!(e))?;
    shelbi_state::ensure_dir(&dir).map_err(|e| anyhow!(e))?;
    write_starter(&path, name)?;
    println!("✓ created {}", path.display());
    if edit_after {
        open_editor(&path)?;
    }
    Ok(())
}

fn edit_cmd(project: &str, name: &str) -> Result<()> {
    let path = shelbi_state::workflow_path(project, name).map_err(|e| anyhow!(e))?;
    if !path.exists() {
        if name != "default" {
            bail!(
                "workflow `{name}` not found at {} — run `shelbi workflow new {name}` first",
                path.display()
            );
        }
        let dir = shelbi_state::workflows_dir(project).map_err(|e| anyhow!(e))?;
        shelbi_state::ensure_dir(&dir).map_err(|e| anyhow!(e))?;
        write_starter(&path, name)?;
        println!("✓ materialized built-in default at {}", path.display());
    }
    open_editor(&path)
}

/// Write a starter workflow YAML for `name`. The shape is the canonical
/// six-status default (the five historical lanes plus `Canceled`); only
/// the workflow id changes so the file's `name:` matches its basename
/// (the convention the loader documents). For non-default names we drop
/// the description — the default's copy ("standard one-track flow…")
/// would misrepresent a freshly-named workflow whose author hasn't
/// written a real description yet.
fn write_starter(path: &Path, name: &str) -> Result<()> {
    let mut wf: Workflow = default_workflow();
    wf.name = name.to_string();
    if name != "default" {
        wf.description = None;
    }
    let yaml =
        yaml_serde::to_string(&wf).map_err(|e| anyhow!("serializing starter workflow: {e}"))?;
    fs::write(path, yaml).map_err(|e| anyhow!("writing {}: {e}", path.display()))?;
    Ok(())
}

fn open_editor(path: &Path) -> Result<()> {
    let editor = std::env::var("EDITOR").unwrap_or_else(|_| super::DEFAULT_EDITOR.to_string());
    let status = std::process::Command::new(super::program_on_path(&editor)).arg(path).status()?;
    if !status.success() {
        bail!("{editor} exited with {status}");
    }
    Ok(())
}

/// Reject anything that wouldn't survive a round-trip through the
/// filesystem cleanly: empties, path separators, leading dots. We're
/// stricter than POSIX because the workflow name doubles as a YAML
/// identifier referenced from task frontmatter.
fn validate_workflow_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("workflow name must not be empty");
    }
    if name.starts_with('.') {
        bail!("workflow name `{name}` must not start with `.`");
    }
    for c in name.chars() {
        if !(c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            bail!(
                "workflow name `{name}` contains invalid character `{c}` — \
                 use a-z, 0-9, `-`, `_`"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn move_issues_ends_with_its_counts() {
        assert_eq!(super::move_summary(3, 1, "Linear"), "moved 3 issues to Linear, skipped 1");
        assert_eq!(super::move_summary(1, 0, "Shelbi's board"), "moved 1 issue to Shelbi's board, skipped 0");
    }

    use super::*;
    use crate::commands::test_support::ENV_LOCK as TEST_LOCK;
    use std::path::PathBuf;

    fn fresh_home() -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shelbi-cli-workflow-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    /// Reference-form fixture — identity (name + category) lives in
    /// `statuses.yaml`. Tests that load this must also write the default
    /// catalogue so the loader can resolve the ids.
    const DESIGN_YAML: &str = r#"
name: design
description: Smoke-test fixture.
statuses:
  - { id: backlog, owner: user }
  - { id: done,    owner: user }
"#;

    #[test]
    fn validate_workflow_name_accepts_kebab_and_snake() {
        validate_workflow_name("default").unwrap();
        validate_workflow_name("design-review").unwrap();
        validate_workflow_name("research_v2").unwrap();
        validate_workflow_name("a1").unwrap();
    }

    #[test]
    fn validate_workflow_name_rejects_path_traversal_and_separators() {
        assert!(validate_workflow_name("").is_err());
        assert!(validate_workflow_name(".hidden").is_err());
        assert!(validate_workflow_name("..").is_err());
        assert!(validate_workflow_name("a/b").is_err());
        assert!(validate_workflow_name("foo bar").is_err());
        assert!(validate_workflow_name("foo.yaml").is_err());
    }

    #[test]
    fn new_creates_file_with_starter_yaml_that_round_trips() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        new("p", "research", false).unwrap();
        let path = shelbi_state::workflow_path("p", "research").unwrap();
        assert!(path.exists());

        // The file must parse + validate — otherwise a downstream
        // `list_workflows` would error rather than fall back.
        let text = std::fs::read_to_string(&path).unwrap();
        let wf = Workflow::from_yaml_str(&text).unwrap();
        assert_eq!(wf.name, "research");
        assert_eq!(wf.statuses.len(), default_workflow().statuses.len());

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn new_refuses_to_clobber_existing_file() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        new("p", "research", false).unwrap();
        let err = new("p", "research", false).unwrap_err();
        assert!(err.to_string().contains("already exists"), "got: {err}");

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn new_rejects_invalid_name_before_touching_disk() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let err = new("p", "escape/me", false).unwrap_err();
        assert!(err.to_string().contains("invalid character"));
        // Validation runs first — no workflows/ directory should have been
        // created as a side effect.
        assert!(!shelbi_state::workflows_dir("p").unwrap().exists());

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn edit_cmd_errors_when_non_default_workflow_missing() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let err = edit_cmd("p", "ghost").unwrap_err();
        assert!(err.to_string().contains("not found"));
        assert!(err.to_string().contains("shelbi workflow new"));

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn edit_cmd_materializes_default_when_missing_but_does_not_spawn_editor_in_test() {
        // We can't realistically launch $EDITOR from a unit test. Drive
        // the materialize-then-open path by pointing EDITOR at a no-op (`true`)
        // so the spawn step is a successful no-op.
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        std::env::set_var("EDITOR", crate::commands::test_support::noop_editor());

        edit_cmd("p", "default").unwrap();

        let path = shelbi_state::workflow_path("p", "default").unwrap();
        assert!(
            path.exists(),
            "default workflow should be on disk after edit"
        );
        let text = std::fs::read_to_string(&path).unwrap();
        // The materialized file is in post-migration form — identity
        // lives in `statuses.yaml`. Resolve before comparing.
        let wf = Workflow::from_yaml_str(&text)
            .unwrap()
            .resolve_against(&default_project_statuses())
            .unwrap();
        assert_eq!(wf, default_workflow());

        std::env::remove_var("EDITOR");
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn list_shows_tracked_or_local_only_with_a_tracker() {
        let mut wf = default_workflow();
        let plain = list_line(&wf, true, false);
        assert!(!plain.contains("tracked") && !plain.contains("local"), "{plain}");
        let tracked = list_line(&wf, true, true);
        assert!(tracked.contains(" tracked "), "{tracked}");
        wf.tracked = false;
        assert_eq!(list_line(&wf, true, false), plain);
        let local = list_line(&wf, true, true);
        assert!(local.contains(" local "), "{local}");
        assert_eq!(local.replace(" local  ", " tracked"), tracked);
    }

    #[test]
    fn a_project_without_a_tracker_config_has_none() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        assert!(!has_tracker("p"));
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn list_succeeds_when_directory_is_absent() {
        // Smoke test: the fallback path doesn't crash and we don't blow up
        // on the on-disk marker probe (the file simply doesn't exist).
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        list("p").unwrap();
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn list_sees_files_written_via_new() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        // `shelbi workflow new` only writes the workflow file; the
        // project-wide status catalogue is materialized by
        // `shelbi init` / `shelbi reload` (via `load_project`). Stand
        // in for that step here so the loader has its prerequisite.
        shelbi_state::save_project_statuses("p", &shelbi_core::default_project_statuses()).unwrap();
        new("p", "design-review", false).unwrap();
        // The loader returns the on-disk workflow plus skips the default
        // fallback once at least one file exists.
        let workflows = shelbi_state::list_workflows("p").unwrap();
        assert_eq!(workflows.len(), 1);
        assert_eq!(workflows[0].name, "design-review");
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn show_prints_file_when_present() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let dir = shelbi_state::workflows_dir("p").unwrap();
        shelbi_state::ensure_dir(&dir).unwrap();
        shelbi_state::save_project_statuses("p", &shelbi_core::default_project_statuses()).unwrap();
        std::fs::write(dir.join("design.yaml"), DESIGN_YAML).unwrap();
        show("p", "design").unwrap();
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn show_renders_owner_agent_table_in_statuses_yml_order() {
        // Smoke-check the table layout against a workflow whose
        // statuses are declared in a different order than `statuses.yaml`.
        // The renderer must re-sort by the canonical position so the
        // table reads top-to-bottom in column order.
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let dir = shelbi_state::workflows_dir("p").unwrap();
        shelbi_state::ensure_dir(&dir).unwrap();
        shelbi_state::save_project_statuses("p", &shelbi_core::default_project_statuses()).unwrap();
        std::fs::write(
            dir.join("app.yaml"),
            r#"
name: app
statuses:
  - { id: done,    owner: user }
  - { id: backlog, owner: user }
  - { id: review,  owner: user, agent: orchestrator }
"#,
        )
        .unwrap();
        // The loader resolves + sorts internally; `show` reuses that
        // order. Just make sure the call succeeds without erroring on
        // the reordering — we can't easily capture stdout here.
        show("p", "app").unwrap();
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn show_falls_back_to_built_in_default_when_missing() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        // The default name has a built-in fallback even before any file
        // exists on disk; the call must succeed without writing anything.
        show("p", "default").unwrap();
        assert!(!shelbi_state::workflow_path("p", "default")
            .unwrap()
            .exists());
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn show_errors_on_unknown_workflow() {
        let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let err = show("p", "ghost").unwrap_err();
        assert!(err.to_string().contains("not found"));
        std::env::remove_var("SHELBI_HOME");
    }
}
