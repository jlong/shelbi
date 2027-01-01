use super::*;
use crate::test_lock::LOCK as TEST_LOCK;
use shelbi_core::{AwarenessMode, MergeStrategy, TransitionAction};

const PROJECT: &str = "wfc";

/// A temp `SHELBI_HOME` holding project `wfc` with the files `shelbi init`
/// ships (`statuses.yaml`, `task.yaml`, `subtask.yaml`) and the agents the
/// shipped workflows name. Restores the environment on drop.
struct Home {
    root: PathBuf,
    projects: PathBuf,
    _lock: Box<dyn std::any::Any>,
}

impl Home {
    fn new() -> Home {
        let lock = TEST_LOCK.lock().unwrap();
        let root = std::env::temp_dir().join(format!(
            "shelbi-wfc-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::env::set_var("SHELBI_HOME", &root);
        let projects = crate::projects_dir().unwrap();
        fs::create_dir_all(projects.join(PROJECT).join("workflows")).unwrap();
        for agent in ["orchestrator", "developer", "review"] {
            fs::create_dir_all(projects.join(PROJECT).join("agents").join(agent)).unwrap();
        }
        fs::write(projects.join(format!("{PROJECT}.yaml")), PROJECT_YAML).unwrap();
        let home = Home {
            root,
            projects,
            _lock: Box::new(lock),
        };
        home.write(
            "statuses.yaml",
            &shelbi_core::scaffold::default_statuses_yaml().unwrap(),
        );
        home.write(
            "task.yaml",
            &shelbi_core::scaffold::task_workflow_yaml().unwrap(),
        );
        home.write(
            "subtask.yaml",
            &shelbi_core::scaffold::subtask_workflow_yaml().unwrap(),
        );
        home
    }

    fn path(&self, file: &str) -> PathBuf {
        self.projects.join(PROJECT).join("workflows").join(file)
    }

    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.path(file)).unwrap()
    }

    fn write(&self, file: &str, text: &str) {
        fs::write(self.path(file), text).unwrap();
    }

    fn project_yaml(&self) -> String {
        fs::read_to_string(self.projects.join(format!("{PROJECT}.yaml"))).unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        std::env::remove_var("SHELBI_HOME");
        let _ = fs::remove_dir_all(&self.root);
    }
}

const PROJECT_YAML: &str = "\
## Project header.
repo: /tmp/wfc
default_branch: main
default_workflow: task   # tasks without a workflow
orchestrator:
  runner: claude
agent_runners:
  claude:
    command: claude
    flags: []
machines:
  - name: local
    kind: local
    work_dir: /tmp/wfc
workspaces:
  - { name: dev, machine: local, runner: claude }
";

fn load() -> WorkflowConfig {
    WorkflowConfig::load(PROJECT).unwrap()
}

/// Save, and check the real loader reads every workflow back.
fn save(cfg: &WorkflowConfig) -> Saved {
    let saved = cfg.save().unwrap();
    let names: Vec<String> = crate::list_workflows(PROJECT)
        .unwrap()
        .into_iter()
        .map(|w| w.name)
        .collect();
    let mut expected: Vec<String> = saved.config.workflows().map(|w| w.name.clone()).collect();
    expected.sort();
    assert_eq!(names, expected);
    saved
}

fn transition(from: &str, to: &str, actions: &[TransitionAction]) -> Transition {
    Transition {
        from: from.into(),
        to: to.into(),
        actions: actions.to_vec(),
        target: None,
        run: Vec::new(),
        ready: None,
        ready_timeout: None,
        url: None,
    }
}

// ---------------------------------------------------------------------------
// Load and the index

#[test]
fn the_index_shows_counts_default_and_usage() {
    let _home = Home::new();
    let cfg = load();
    assert_eq!(
        cfg.workflow_summaries(),
        vec![
            WorkflowSummary {
                name: "subtask".into(),
                description: shelbi_core::subtask_workflow().description,
                statuses: 5,
                transitions: shelbi_core::subtask_workflow().transitions.unwrap().len(),
                is_default: false,
                tracked: true,
            },
            WorkflowSummary {
                name: "task".into(),
                description: shelbi_core::task_workflow().description,
                statuses: 6,
                transitions: 4,
                is_default: true,
                tracked: true,
            },
        ]
    );
    let rows = cfg.status_summaries();
    assert_eq!(rows.len(), 6);
    let review = rows.iter().find(|r| r.id == "review").unwrap();
    assert_eq!(review.used_in, vec!["task"]);
    let done = rows.iter().find(|r| r.id == "done").unwrap();
    assert_eq!(done.used_in, vec!["subtask", "task"]);
    assert_eq!(done.category, StatusCategory::Done);
    assert_eq!(cfg.statuses_path(), _home.path("statuses.yaml"));
    assert_eq!(
        cfg.agents().unwrap(),
        ["developer", "orchestrator", "review"]
    );
    assert!(!cfg.is_dirty());
}

#[test]
fn a_save_without_edits_writes_nothing() {
    let home = Home::new();
    let before = home.read("task.yaml");
    let saved = save(&load());
    assert!(saved.written.is_empty() && saved.removed.is_empty());
    assert_eq!(home.read("task.yaml"), before);
}

#[test]
fn an_unreadable_workflow_is_listed_and_protects_its_statuses() {
    let home = Home::new();
    home.write(
        "broken.yaml",
        "name: broken\nstatuses:\n- {id: todo, owner: user}\n- {id: nope, owner: user}\n",
    );
    let cfg = load();
    assert_eq!(cfg.unreadable().len(), 1);
    assert_eq!(cfg.unreadable()[0].name, "broken");
    assert!(
        cfg.unreadable()[0].error.contains("nope"),
        "{}",
        cfg.unreadable()[0].error
    );
    assert!(cfg.workflow("broken").is_none());
    assert_eq!(cfg.used_in("todo"), vec!["subtask", "task", "broken"]);
    // Its name is taken.
    assert_eq!(
        cfg.create_workflow("broken", None).unwrap_err(),
        ConfigError::WorkflowExists("broken".into())
    );
}

// ---------------------------------------------------------------------------
// The status catalog

#[test]
fn renaming_a_status_keeps_its_id_and_touches_one_line() {
    let home = Home::new();
    let before = home.read("statuses.yaml");
    let task_before = home.read("task.yaml");
    let cfg = load().rename_status("todo", "To Do").unwrap();
    assert_eq!(cfg.status("todo").unwrap().name, "To Do");
    // The workflows see the new name under the same id.
    assert_eq!(
        cfg.workflow("task").unwrap().status("todo").unwrap().name,
        "To Do"
    );
    let saved = save(&cfg);
    assert_eq!(saved.written, vec![home.path("statuses.yaml")]);
    assert_eq!(
        home.read("statuses.yaml"),
        before.replace("name: Todo", "name: To Do")
    );
    assert_eq!(home.read("task.yaml"), task_before);
    assert_eq!(
        crate::load_workflow(PROJECT, "task")
            .unwrap()
            .status("todo")
            .unwrap()
            .name,
        "To Do"
    );
}

#[test]
fn adding_a_status_derives_a_unique_kebab_id() {
    let home = Home::new();
    let before = home.read("statuses.yaml");
    let cfg = load();
    assert_eq!(cfg.status_id_for("QA / Staging!"), "qa-staging");
    assert_eq!(cfg.status_id_for("In Progress"), "in-progress-2");
    assert_eq!(cfg.status_id_for("  "), "status");
    let cfg = cfg.add_status("QA", StatusCategory::Handoff).unwrap();
    assert_eq!(cfg.statuses().last().unwrap().id, "qa");
    assert_eq!(cfg.used_in("qa"), Vec::<String>::new());
    save(&cfg);
    // Appended to the list, above the commented example section.
    assert_eq!(
        home.read("statuses.yaml"),
        before.replace(
            "  category: archived\n",
            "  category: archived\n- id: qa\n  name: QA\n  category: handoff\n"
        )
    );
    assert!(matches!(
        load().add_status("", StatusCategory::Done),
        Err(ConfigError::Invalid(_))
    ));
}

#[test]
fn a_status_category_and_order_can_change() {
    let home = Home::new();
    let before = home.read("statuses.yaml");
    let cfg = load()
        .set_status_category("canceled", StatusCategory::Done)
        .unwrap();
    assert_eq!(
        cfg.workflow("task")
            .unwrap()
            .status("canceled")
            .unwrap()
            .category,
        StatusCategory::Done
    );
    let cfg = cfg.move_status("backlog", 1).unwrap();
    let ids: Vec<&str> = cfg.statuses().iter().map(|s| s.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "todo",
            "backlog",
            "in-progress",
            "review",
            "done",
            "canceled"
        ]
    );
    save(&cfg);
    let expected = before
        .replace("  name: Canceled\n  category: archived", "  name: Canceled\n  category: done")
        .replace(
            "- id: backlog\n  name: Backlog\n  category: backlog\n- id: todo\n  name: Todo\n  category: ready\n",
            "- id: todo\n  name: Todo\n  category: ready\n- id: backlog\n  name: Backlog\n  category: backlog\n",
        );
    assert_eq!(home.read("statuses.yaml"), expected);
    assert_eq!(
        load().move_status("todo", 6).unwrap_err(),
        ConfigError::OutOfRange { index: 6 }
    );
}

#[test]
fn the_catalog_keeps_a_terminal_status() {
    let _home = Home::new();
    let cfg = load()
        .set_status_category("done", StatusCategory::Handoff)
        .unwrap();
    let err = cfg
        .set_status_category("canceled", StatusCategory::Handoff)
        .unwrap_err();
    assert!(
        matches!(&err, ConfigError::Invalid(m) if m.contains("terminal")),
        "{err}"
    );
}

#[test]
fn deleting_a_status_in_use_names_the_workflows() {
    let home = Home::new();
    let cfg = load();
    let err = cfg.delete_status("todo").unwrap_err();
    assert_eq!(
        err,
        ConfigError::StatusInUse {
            status: "todo".into(),
            workflows: vec!["subtask".into(), "task".into()],
        }
    );
    assert_eq!(err.to_string(), "status `todo` is used in subtask, task");
    // Once no workflow uses it, it goes.
    let before = home.read("statuses.yaml");
    let cfg = cfg
        .remove_workflow_status("task", "todo")
        .unwrap()
        .remove_workflow_status("subtask", "todo")
        .unwrap()
        .delete_status("todo")
        .unwrap();
    assert!(cfg.status("todo").is_none());
    save(&cfg);
    assert_eq!(
        home.read("statuses.yaml"),
        before.replace("- id: todo\n  name: Todo\n  category: ready\n", "")
    );
    assert_eq!(
        load().delete_status("nope").unwrap_err(),
        ConfigError::UnknownStatus("nope".into())
    );
}

// ---------------------------------------------------------------------------
// Workflows

#[test]
fn creating_a_workflow_writes_a_new_file() {
    let home = Home::new();
    let cfg = load()
        .create_workflow("research", Some("Reading, no code."))
        .unwrap();
    let wf = cfg.workflow("research").unwrap();
    assert_eq!(wf.statuses.len(), 6);
    assert_eq!(
        wf.status("in-progress").unwrap().agent.as_deref(),
        Some("developer")
    );
    assert_eq!(cfg.workflow_summaries().last().unwrap().name, "research");
    let saved = save(&cfg);
    assert_eq!(saved.written, vec![home.path("research.yaml")]);
    let text = home.read("research.yaml");
    assert!(text.starts_with("## Shelbi workflow"), "{text}");
    assert!(
        text.contains("name: research\ndescription: Reading, no code.\n"),
        "{text}"
    );
    for bad in ["", "Bad Name", "../x", "-x"] {
        assert!(
            matches!(
                load().create_workflow(bad, None),
                Err(ConfigError::Invalid(_))
            ),
            "{bad}"
        );
    }
    assert_eq!(
        load().create_workflow("task", None).unwrap_err(),
        ConfigError::WorkflowExists("task".into())
    );
}

#[test]
fn a_duplicate_keeps_the_source_files_comments() {
    let home = Home::new();
    let source = home.read("task.yaml");
    let cfg = load().duplicate_workflow("task", "task-copy").unwrap();
    assert_eq!(
        cfg.workflow("task-copy").unwrap().transitions,
        cfg.workflow("task").unwrap().transitions
    );
    let saved = save(&cfg);
    assert_eq!(saved.written, vec![home.path("task-copy.yaml")]);
    assert_eq!(
        home.read("task-copy.yaml"),
        source.replace("name: task\n", "name: task-copy\n")
    );
    assert_eq!(home.read("task.yaml"), source);
}

#[test]
fn renaming_a_workflow_moves_its_file_and_the_default() {
    let home = Home::new();
    let source = home.read("task.yaml");
    let cfg = load().rename_workflow("task", "feature").unwrap();
    assert_eq!(cfg.default_workflow(), "feature");
    assert!(cfg
        .workflow_summaries()
        .iter()
        .any(|w| w.name == "feature" && w.is_default));
    let saved = save(&cfg);
    assert_eq!(saved.removed, vec![home.path("task.yaml")]);
    assert!(!home.path("task.yaml").exists());
    assert_eq!(
        home.read("feature.yaml"),
        source.replace("name: task\n", "name: feature\n")
    );
    assert_eq!(
        home.project_yaml(),
        PROJECT_YAML.replace(
            "default_workflow: task   #",
            "default_workflow: feature   #"
        )
    );
    assert_eq!(saved.config.default_workflow(), "feature");
    assert_eq!(
        load().rename_workflow("feature", "subtask").unwrap_err(),
        ConfigError::WorkflowExists("subtask".into())
    );
}

fn issue(id: &str, status: &str, workflow: Option<&str>) {
    let now = chrono::Utc::now();
    let task = shelbi_core::Issue {
        id: id.to_string(),
        title: id.to_string(),
        column: shelbi_core::Column::from_status_id(status),
        priority: 1,
        assigned_to: None,
        workflow: workflow.map(str::to_string),
        branch: None,
        pr: None,
        depends_on: Vec::new(),
        prefers_machine: None,
        zen: None,
        launch: None,
        created_at: now,
        updated_at: now,
        params: std::collections::BTreeMap::new(),
    };
    crate::save_task(PROJECT, &task, "").unwrap();
}

#[test]
fn open_issues_on_a_workflow_block_its_rename() {
    let _home = Home::new();
    issue("finished", "done", Some("subtask"));
    issue("dropped", "canceled", Some("subtask"));
    issue("no-workflow", "todo", None);
    // Terminal issues and issues on the default don't block.
    load().check_rename("subtask").unwrap();
    load().rename_workflow("task", "feature").unwrap();

    issue("busy", "in-progress", Some("subtask"));
    let err = load().rename_workflow("subtask", "piece").unwrap_err();
    assert_eq!(
        err,
        ConfigError::WorkflowInUse {
            workflow: "subtask".into(),
            issues: vec!["busy".into()],
            total: 1,
        }
    );
    assert_eq!(
        err.to_string(),
        "workflow `subtask` is used by 1 open issue: busy; finish them or move them to another \
         workflow first"
    );
    // Other edits to it are fine, and so is renaming a copy made here.
    load()
        .set_description("subtask", Some("x"))
        .unwrap()
        .duplicate_workflow("subtask", "copy")
        .unwrap()
        .rename_workflow("copy", "copy-2")
        .unwrap();

    for n in 0..11 {
        issue(&format!("more-{n:02}"), "backlog", Some("subtask"));
    }
    let err = load().check_rename("subtask").unwrap_err();
    let ConfigError::WorkflowInUse { issues, total, .. } = &err else {
        panic!("{err}");
    };
    assert_eq!((issues.len(), *total), (10, 12));
    assert!(err.to_string().contains(" and 2 more; "), "{err}");
    // Deleting it would strand them the same way.
    assert!(matches!(
        load().delete_workflow("subtask"),
        Err(ConfigError::WorkflowInUse { .. })
    ));
    assert!(matches!(
        load().check_delete("subtask"),
        Err(ConfigError::WorkflowInUse { .. })
    ));
}

#[test]
fn issues_on_the_legacy_default_name_block_its_target() {
    let _home = Home::new();
    // `workflow: default` resolves to `task` when there's no default.yaml.
    issue("legacy", "todo", Some("default"));
    assert!(matches!(
        load().check_rename("task"),
        Err(ConfigError::WorkflowInUse { .. })
    ));
    load().check_rename("subtask").unwrap();
}

#[test]
fn a_rename_is_refused_when_the_board_cant_be_read() {
    let home = Home::new();
    let path = home.projects.join(format!("{PROJECT}.yaml"));
    fs::write(
        &path,
        format!("{PROJECT_YAML}issue_tracker:\n  backend: carrier-pigeon\n"),
    )
    .unwrap();
    let err = load().rename_workflow("subtask", "piece").unwrap_err();
    assert!(
        matches!(&err, ConfigError::BoardUnavailable { workflow, reason } if workflow == "subtask" && reason.starts_with("couldn't read the board")),
        "{err}"
    );
}

#[test]
fn renames_can_swap_names() {
    let home = Home::new();
    let task = home.read("task.yaml");
    let subtask = home.read("subtask.yaml");
    let cfg = load()
        .rename_workflow("task", "tmp")
        .unwrap()
        .rename_workflow("subtask", "task")
        .unwrap()
        .rename_workflow("tmp", "subtask")
        .unwrap();
    assert_eq!(cfg.default_workflow(), "subtask");
    save(&cfg);
    assert_eq!(
        home.read("subtask.yaml"),
        task.replace("name: task\n", "name: subtask\n")
    );
    assert_eq!(
        home.read("task.yaml"),
        subtask.replace("name: subtask\n", "name: task\n")
    );
}

#[test]
fn description_and_default_edits() {
    let home = Home::new();
    let cfg = load()
        .set_description("subtask", Some("Smaller work."))
        .unwrap()
        .set_default_workflow("subtask")
        .unwrap();
    let subtask_before = home.read("subtask.yaml");
    save(&cfg);
    let desc_line = subtask_before
        .lines()
        .find(|l| l.starts_with("description:"))
        .unwrap();
    assert_eq!(
        home.read("subtask.yaml"),
        subtask_before.replace(desc_line, "description: Smaller work.")
    );
    assert_eq!(
        home.project_yaml(),
        PROJECT_YAML.replace(
            "default_workflow: task   #",
            "default_workflow: subtask   #"
        )
    );
    assert_eq!(load().default_workflow(), "subtask");
    assert_eq!(
        load().set_default_workflow("nope").unwrap_err(),
        ConfigError::UnknownWorkflow("nope".into())
    );
}

#[test]
fn an_untracked_workflow_round_trips_and_tracked_is_never_written() {
    let home = Home::new();
    // A shipped workflow has no `tracked:` line and loads as tracked.
    let task_before = home.read("task.yaml");
    assert!(!task_before.contains("tracked:"), "{task_before}");
    assert!(load().workflow("task").unwrap().tracked);

    // A hand-written `tracked: false` loads as untracked, and a save that
    // edits something else keeps it (and the comment beside it) as written.
    let lab = "\
## Design lab.
name: lab
description: Quick exploration.
tracked: false   # never filed in the tracker
statuses:
  - { id: backlog, owner: user }
  - { id: in-progress, owner: agent, agent: developer }
  - { id: done, owner: user }
";
    home.write("lab.yaml", lab);
    let cfg = load();
    assert!(!cfg.workflow("lab").unwrap().tracked);
    assert!(save(&cfg).written.is_empty());
    save(&cfg.set_description("lab", Some("Scratch work.")).unwrap());
    assert_eq!(
        home.read("lab.yaml"),
        lab.replace("Quick exploration.", "Scratch work.")
    );
    assert!(!load().workflow("lab").unwrap().tracked);

    // Turning it back on drops the line rather than writing `tracked: true`.
    save(&load().set_tracked("lab", true).unwrap());
    let text = home.read("lab.yaml");
    assert!(!text.contains("tracked"), "{text}");
    assert!(load().workflow("lab").unwrap().tracked);

    // Turning a shipped workflow off writes one line and nothing else; on
    // again restores the file exactly.
    save(&load().set_tracked("task", false).unwrap());
    let off = home.read("task.yaml");
    assert_eq!(off.matches("tracked: false\n").count(), 1, "{off}");
    assert_eq!(off.replace("tracked: false\n", ""), task_before);
    assert!(!load().workflow("task").unwrap().tracked);
    save(&load().set_tracked("task", true).unwrap());
    assert_eq!(home.read("task.yaml"), task_before);

    // A new workflow written untracked carries the line from the start.
    save(&load().create_workflow("notes", None).unwrap().set_tracked("notes", false).unwrap());
    assert!(home.read("notes.yaml").contains("\ntracked: false\n"));
    assert!(!load().workflow("notes").unwrap().tracked);
}

#[test]
fn produces_round_trips_and_a_conflicting_edge_is_refused() {
    let home = Home::new();
    let task_before = home.read("task.yaml");
    assert!(!task_before.contains("produces:"), "{task_before}");

    // A hand-written key survives a save that edits something else, and so
    // does the comment beside it.
    let plan = "\
name: plan
description: Write a plan.
produces: result   # the plan goes in the docs
statuses:
  - { id: backlog, owner: user }
  - { id: in-progress, owner: agent, agent: developer }
  - { id: done, owner: user }
";
    home.write("plan.yaml", plan);
    let cfg = load();
    assert_eq!(cfg.workflow("plan").unwrap().produces, Some(Produces::Result));
    assert!(save(&cfg).written.is_empty());
    save(&cfg.set_description("plan", Some("Write it down.")).unwrap());
    assert_eq!(home.read("plan.yaml"), plan.replace("Write a plan.", "Write it down."));

    // `produces: changes` is kept too: it isn't the same as no key.
    save(&load().set_produces("plan", Some(Produces::Changes)).unwrap());
    assert!(home.read("plan.yaml").contains("produces: changes"), "{}", home.read("plan.yaml"));
    assert_eq!(load().workflow("plan").unwrap().produces, Some(Produces::Changes));
    save(&load().set_produces("plan", None).unwrap());
    assert!(!home.read("plan.yaml").contains("produces"), "{}", home.read("plan.yaml"));

    // The shipped workflow pushes and merges, so it can't be a result, and a
    // result can't gain an edge that pushes.
    let refused = load().set_produces("task", Some(Produces::Result)).unwrap_err().to_string();
    assert!(refused.contains("`in-progress -> review`") && refused.contains("`push_branch`"), "{refused}");
    let push = Transition {
        from: "in-progress".into(),
        to: "done".into(),
        actions: vec![shelbi_core::TransitionAction::Merge],
        target: None,
        run: Vec::new(),
        ready: None,
        ready_timeout: None,
        url: None,
    };
    let result = load().set_produces("plan", Some(Produces::Result)).unwrap();
    let refused = result.add_transition("plan", push).unwrap_err().to_string();
    assert!(refused.contains("`in-progress -> done`") && refused.contains("`merge`"), "{refused}");

    // On a workflow with nothing to conflict, one line and nothing else.
    save(&load().set_produces("task", Some(Produces::Changes)).unwrap());
    let said = home.read("task.yaml");
    assert_eq!(said.replace("produces: changes\n", ""), task_before);
    save(&load().set_produces("task", None).unwrap());
    assert_eq!(home.read("task.yaml"), task_before);
}

#[test]
fn the_orchestrator_awareness_saves_to_the_project_yaml_alone() {
    let home = Home::new();
    let cfg = load();
    assert_eq!(cfg.awareness(), AwarenessMode::Awareness, "unset is the awareness system");
    assert_eq!(
        crate::load_project(PROJECT).unwrap().orchestrator.awareness,
        AwarenessMode::Awareness,
        "the loader agrees"
    );
    assert!(!cfg.set_awareness(AwarenessMode::Awareness).is_dirty(), "no change, no write");
    let task_before = home.read("task.yaml");

    // The heartbeat isn't the default, so choosing it writes the key.
    let saved = save(&cfg.set_awareness(AwarenessMode::Heartbeat));
    assert_eq!(saved.written, vec![home.projects.join(format!("{PROJECT}.yaml"))]);
    assert_eq!(
        home.project_yaml(),
        PROJECT_YAML.replace("  runner: claude\n", "  runner: claude\n  awareness: heartbeat\n"),
        "only the key is added; the comments stay"
    );
    assert_eq!(home.read("task.yaml"), task_before);
    assert_eq!(load().awareness(), AwarenessMode::Heartbeat, "survives a reload");
    let project = crate::load_project(PROJECT).unwrap();
    assert_eq!(project.orchestrator.awareness, AwarenessMode::Heartbeat, "the loader reads it");

    // Back to the default takes the key out again.
    save(&load().set_awareness(AwarenessMode::Awareness));
    assert_eq!(home.project_yaml(), PROJECT_YAML, "the default leaves no key");
    assert_eq!(load().awareness(), AwarenessMode::Awareness);
    assert_eq!(crate::load_project(PROJECT).unwrap().orchestrator.awareness, AwarenessMode::Awareness);
}

#[test]
fn an_explicit_awareness_key_reads_and_drops_on_the_next_awareness_change() {
    let home = Home::new();
    let explicit = PROJECT_YAML.replace("  runner: claude\n", "  runner: claude\n  awareness: awareness\n");
    std::fs::write(home.projects.join(format!("{PROJECT}.yaml")), &explicit).unwrap();
    let cfg = load();
    assert_eq!(cfg.awareness(), AwarenessMode::Awareness);
    assert!(!cfg.set_awareness(AwarenessMode::Awareness).is_dirty(), "no change, no write");
    assert_eq!(home.project_yaml(), explicit, "a redundant key is left alone until a change");

    save(&cfg.set_awareness(AwarenessMode::Heartbeat));
    assert_eq!(
        home.project_yaml(),
        PROJECT_YAML.replace("  runner: claude\n", "  runner: claude\n  awareness: heartbeat\n"),
        "patched in place"
    );
    save(&load().set_awareness(AwarenessMode::Awareness));
    assert_eq!(home.project_yaml(), PROJECT_YAML);
}

#[test]
fn the_docs_block_saves_to_the_project_yaml_and_round_trips() {
    use shelbi_core::{DocsSource, DocsSyncMode};
    let home = Home::new();
    let cfg = load();
    assert_eq!(cfg.docs(), None, "no block");
    assert!(!cfg.set_docs(None).unwrap().is_dirty(), "no change, no write");

    let block = DocsConfig {
        branch: Some("docs/planning".into()),
        ..DocsConfig::default()
    };
    let saved = save(&cfg.set_docs(Some(block.clone())).unwrap());
    assert_eq!(saved.written, vec![home.projects.join(format!("{PROJECT}.yaml"))]);
    let text = home.project_yaml();
    assert!(text.starts_with("## Project header.\n"), "the comments stay: {text}");
    assert!(
        text.ends_with("docs:\n  source: branch\n  branch: docs/planning\n  sync: auto\n"),
        "{text}"
    );
    assert_eq!(load().docs(), Some(&block));
    let project = crate::load_project(PROJECT).unwrap();
    assert_eq!(project.docs.as_ref(), Some(&block), "the loader reads it");

    // A change patches the block in place.
    let folder = DocsConfig {
        source: DocsSource::Folder,
        path: Some("handbook".into()),
        sync: DocsSyncMode::Manual,
        ..block.clone()
    };
    save(&load().set_docs(Some(folder.clone())).unwrap());
    assert_eq!(load().docs(), Some(&folder));
    assert!(home.project_yaml().contains("  source: folder\n"), "{}", home.project_yaml());

    // None takes the block out again.
    save(&load().set_docs(None).unwrap());
    assert_eq!(home.project_yaml(), PROJECT_YAML);
}

#[test]
fn a_legacy_wiki_block_is_read_as_docs_and_a_save_renames_it() {
    use shelbi_core::DocsSyncMode;
    let home = Home::new();
    let text = format!("{PROJECT_YAML}wiki:\n  source: branch\n  sync: auto\n");
    fs::write(home.projects.join(format!("{PROJECT}.yaml")), &text).unwrap();
    let cfg = load();
    assert_eq!(cfg.docs(), Some(&DocsConfig::default()), "the block before the rename");
    assert_eq!(cfg.docs_unreadable(), None);
    // Saving it writes it under its current name only.
    let manual = DocsConfig {
        sync: DocsSyncMode::Manual,
        ..DocsConfig::default()
    };
    save(&cfg.set_docs(Some(manual.clone())).unwrap());
    let text = home.project_yaml();
    assert!(!text.contains("wiki:"), "{text}");
    assert!(text.ends_with("docs:\n  source: branch\n  sync: manual\n"), "{text}");
    assert_eq!(load().docs(), Some(&manual));
}

#[test]
fn an_invalid_docs_block_is_refused_with_its_field() {
    let _home = Home::new();
    let cfg = load();
    let bad = DocsConfig {
        path: Some("/etc".into()),
        ..DocsConfig::default()
    };
    let err = cfg.set_docs(Some(bad)).unwrap_err().to_string();
    assert!(err.contains("docs.path `/etc`") && err.contains("relative"), "{err}");
    let bad = DocsConfig {
        branch: Some("has space".into()),
        ..DocsConfig::default()
    };
    assert!(cfg.set_docs(Some(bad)).unwrap_err().to_string().contains("docs.branch"));
}

#[test]
fn a_docs_block_that_doesnt_parse_says_why_and_is_left_alone() {
    let home = Home::new();
    let text = format!("{PROJECT_YAML}docs:\n  source: git\n");
    fs::write(home.projects.join(format!("{PROJECT}.yaml")), &text).unwrap();
    let cfg = load();
    assert_eq!(cfg.docs(), None);
    assert!(cfg.docs_unreadable().unwrap().contains("unknown docs source `git`"));
    // Another setting's save doesn't touch it.
    assert!(!cfg.set_docs(None).unwrap().is_dirty());
    // Replacing it writes a good block.
    save(&cfg.set_docs(Some(DocsConfig::default())).unwrap());
    assert!(home.project_yaml().ends_with("docs:\n  source: branch\n  sync: auto\n"), "{}", home.project_yaml());
}

#[test]
fn the_default_and_the_last_workflow_cant_be_deleted() {
    let home = Home::new();
    let cfg = load();
    assert_eq!(
        cfg.delete_workflow("task").unwrap_err(),
        ConfigError::DeleteDefault("task".into())
    );
    let cfg = cfg.delete_workflow("subtask").unwrap();
    assert_eq!(
        cfg.delete_workflow("task").unwrap_err(),
        ConfigError::DeleteDefault("task".into())
    );
    let saved = save(&cfg);
    assert_eq!(saved.removed, vec![home.path("subtask.yaml")]);
    // A project whose only workflow isn't the default (say it's named in
    // the project YAML but missing).
    let cfg = load().set_default_workflow("task").unwrap();
    let mut cfg = cfg;
    cfg.default_workflow = "elsewhere".into();
    assert_eq!(
        cfg.delete_workflow("task").unwrap_err(),
        ConfigError::DeleteLast("task".into())
    );
}

// ---------------------------------------------------------------------------
// Inside a workflow

#[test]
fn status_assignment_edits_touch_only_their_lines() {
    let home = Home::new();
    let before = home.read("task.yaml");
    let cfg = load()
        .set_status_assignment("task", "review", Owner::Agent, Some("review"))
        .unwrap()
        .set_status_agent("task", "backlog", None)
        .unwrap()
        .set_status_tags(
            "task",
            "in-progress",
            &[" gpu ".into(), "gpu".into(), "".into(), "mac".into()],
        )
        .unwrap()
        .set_status_tags("task", "review", &[])
        .unwrap();
    assert_eq!(
        cfg.workflow("task")
            .unwrap()
            .status("in-progress")
            .unwrap()
            .tags,
        ["gpu", "mac"]
    );
    let saved = save(&cfg);
    assert_eq!(saved.written, vec![home.path("task.yaml")]);
    let expected = before
        .replace(
            "- id: backlog\n  owner: user\n  agent: orchestrator\n",
            "- id: backlog\n  owner: user\n",
        )
        .replace(
            "  agent: developer\n",
            "  agent: developer\n  tags:\n  - gpu\n  - mac\n",
        )
        .replace(
            "- id: review\n  owner: user\n  agent: review\n  tags:\n  - review\n",
            "- id: review\n  owner: agent\n  agent: review\n",
        );
    assert_eq!(home.read("task.yaml"), expected);
}

#[test]
fn owner_agent_needs_an_existing_agent() {
    let _home = Home::new();
    let cfg = load();
    let err = cfg
        .set_status_owner("task", "done", Owner::Agent)
        .unwrap_err();
    assert!(
        matches!(&err, ConfigError::Invalid(m) if m.contains("no agent")),
        "{err}"
    );
    let err = cfg
        .set_status_agent("task", "done", Some("ghost"))
        .unwrap_err();
    assert_eq!(
        err,
        ConfigError::UnknownAgent {
            workflow: "task".into(),
            status: "done".into(),
            agent: "ghost".into(),
            available: vec!["developer".into(), "orchestrator".into(), "review".into()],
        }
    );
    assert!(err
        .to_string()
        .contains("available: developer, orchestrator, review"));
    assert_eq!(
        cfg.set_status_agent("task", "qa", Some("developer"))
            .unwrap_err(),
        ConfigError::NotInWorkflow {
            workflow: "task".into(),
            status: "qa".into()
        }
    );
    assert_eq!(
        cfg.set_status_agent("nope", "done", None).unwrap_err(),
        ConfigError::UnknownWorkflow("nope".into())
    );
}

#[test]
fn workflow_statuses_are_added_removed_and_reordered() {
    let home = Home::new();
    let before = home.read("subtask.yaml");
    let cfg = load();
    assert_eq!(
        cfg.add_workflow_status("subtask", "todo", None)
            .unwrap_err(),
        ConfigError::AlreadyInWorkflow {
            workflow: "subtask".into(),
            status: "todo".into()
        }
    );
    assert_eq!(
        cfg.add_workflow_status("subtask", "qa", None).unwrap_err(),
        ConfigError::UnknownStatus("qa".into())
    );
    let cfg = cfg
        .add_workflow_status("subtask", "review", Some(3))
        .unwrap();
    let ids: Vec<&str> = cfg
        .workflow("subtask")
        .unwrap()
        .statuses
        .iter()
        .map(|s| s.id.as_str())
        .collect();
    assert_eq!(
        ids,
        [
            "backlog",
            "todo",
            "in-progress",
            "review",
            "done",
            "canceled"
        ]
    );
    assert_eq!(cfg.used_in("review"), vec!["subtask", "task"]);
    save(&cfg);
    assert_eq!(
        home.read("subtask.yaml"),
        before.replace("- id: done\n", "- id: review\n  owner: user\n- id: done\n")
    );

    let cfg = load().move_workflow_status("subtask", "review", 5).unwrap();
    save(&cfg);
    assert_eq!(
        home.read("subtask.yaml"),
        before.replace(
            "  owner: user\n- id: canceled\n  owner: user\n",
            "  owner: user\n- id: canceled\n  owner: user\n- id: review\n  owner: user\n"
        )
    );
}

#[test]
fn removing_a_workflow_status_takes_its_transitions() {
    let home = Home::new();
    let cfg = load().set_initial_status("task", Some("review")).unwrap();
    let cfg = cfg.remove_workflow_status("task", "review").unwrap();
    let wf = cfg.workflow("task").unwrap();
    assert!(wf.status("review").is_none());
    assert_eq!(wf.initial_status, None);
    let edges: Vec<(&str, &str)> = wf
        .transitions
        .iter()
        .flatten()
        .map(|t| (t.from.as_str(), t.to.as_str()))
        .collect();
    assert_eq!(edges, [("in-progress", "canceled")]);
    save(&cfg);
    let text = home.read("task.yaml");
    assert!(
        !text.contains("id: review") && !text.contains(": review\n"),
        "{text}"
    );
    assert!(text.contains("## Stable id a new task lands in."), "{text}");
}

#[test]
fn the_initial_status_must_be_in_the_workflow() {
    let home = Home::new();
    let before = home.read("task.yaml");
    let cfg = load();
    let err = cfg
        .set_initial_status("subtask", Some("review"))
        .unwrap_err();
    assert!(
        matches!(&err, ConfigError::Invalid(m) if m.contains("initial_status")),
        "{err}"
    );
    let cfg = cfg.set_initial_status("task", Some("todo")).unwrap();
    save(&cfg);
    // A new top-level key goes after the last entry, above the commented
    // sections.
    assert_eq!(
        home.read("task.yaml"),
        before.replace(
            "  merge_strategy: squash\n",
            "  merge_strategy: squash\ninitial_status: todo\n"
        )
    );
    save(&load().set_initial_status("task", None).unwrap());
    assert_eq!(home.read("task.yaml"), before);
}

#[test]
fn transitions_are_added_edited_reordered_and_deleted() {
    let home = Home::new();
    let before = home.read("task.yaml");
    let cfg = load();
    let add = transition("todo", "in-progress", &[TransitionAction::Restack]);
    let cfg = cfg.add_transition("task", add.clone()).unwrap();
    assert_eq!(
        cfg.workflow("task").unwrap().transitions.as_ref().unwrap()[4],
        add
    );
    // Edit the first: one more action, and a details field.
    let mut first = cfg.workflow("task").unwrap().transitions.as_ref().unwrap()[0].clone();
    first.actions.push(TransitionAction::Restack);
    first.url = Some("http://localhost:$PORT".into());
    let cfg = cfg.update_transition("task", 0, first).unwrap();
    save(&cfg);
    let expected = before
        .replace(
            "  - push_branch\n  - open_pr\n",
            "  - push_branch\n  - open_pr\n  - restack\n  url: http://localhost:$PORT\n",
        )
        .replace(
            "  to: canceled\n  actions:\n  - close_pr\n  - delete_branch\ngit:",
            "  to: canceled\n  actions:\n  - close_pr\n  - delete_branch\n- from: todo\n  to: in-progress\n  actions:\n  - restack\ngit:",
        );
    assert_eq!(home.read("task.yaml"), expected);

    // Move the new one first, then delete it: back to the edited file.
    let cfg = load().move_transition("task", 4, 0).unwrap();
    assert_eq!(
        cfg.workflow("task").unwrap().transitions.as_ref().unwrap()[0].from,
        "todo"
    );
    let cfg = cfg.delete_transition("task", 0).unwrap();
    save(&cfg);
    assert_eq!(
        home.read("task.yaml"),
        expected.replace(
            "- from: todo\n  to: in-progress\n  actions:\n  - restack\n",
            ""
        )
    );

    let cfg = load();
    assert_eq!(
        cfg.delete_transition("task", 9).unwrap_err(),
        ConfigError::UnknownTransition {
            workflow: "task".into(),
            index: 9
        }
    );
    let err = cfg
        .add_transition("subtask", transition("in-progress", "review", &[]))
        .unwrap_err();
    assert!(
        matches!(&err, ConfigError::Invalid(m) if m.contains("undeclared status id `review`")),
        "{err}"
    );
    let err = cfg
        .add_transition("task", transition("in-progress", "review", &[]))
        .unwrap_err();
    assert!(
        matches!(&err, ConfigError::Invalid(m) if m.contains("duplicate transition")),
        "{err}"
    );
}

#[test]
fn deleting_every_transition_drops_the_block() {
    let home = Home::new();
    let mut cfg = load();
    for _ in 0..4 {
        cfg = cfg.delete_transition("task", 0).unwrap();
    }
    assert_eq!(cfg.workflow("task").unwrap().transitions, None);
    save(&cfg);
    assert!(!home.read("task.yaml").contains("transitions:"));
}

#[test]
fn git_review_and_other_fields() {
    let home = Home::new();
    let before = home.read("task.yaml");
    let cfg = load();
    let mut git = cfg.workflow("task").unwrap().git.clone().unwrap();
    git.base_branch = Some("develop".into());
    git.merge_strategy = MergeStrategy::Rebase;
    let cfg = cfg.set_git("task", Some(git)).unwrap();
    save(&cfg);
    assert_eq!(
        home.read("task.yaml"),
        before
            .replace("  base_branch: main\n", "  base_branch: develop\n")
            .replace("  merge_strategy: squash\n", "  merge_strategy: rebase\n")
    );

    // `branch` and `branch_prefix` are exclusive.
    let mut git = load().workflow("task").unwrap().git.clone().unwrap();
    assert_eq!(git.branch.as_deref(), Some("{{github_user}}/{{id}}"));
    git.branch_prefix = Some("feature".into());
    let err = load().set_git("task", Some(git)).unwrap_err();
    assert!(err.to_string().contains("branch_prefix"), "{err}");

    let review = ReviewServe {
        workdir: None,
        setup: None,
        serve: "npm run dev -- --port $PORT &".into(),
        ready: None,
        url: Some("http://localhost:$PORT".into()),
    };
    let cfg = load()
        .set_review("task", Some(review.clone()))
        .unwrap()
        .update_workflow("task", |w| w.name = "ignored".into())
        .unwrap();
    assert_eq!(cfg.workflow("task").unwrap().review.as_ref(), Some(&review));
    save(&cfg);
    assert_eq!(
        crate::load_workflow(PROJECT, "task").unwrap().review,
        Some(review)
    );
    save(&load().set_review("task", None).unwrap());
    assert_eq!(
        home.read("task.yaml"),
        before
            .replace("  base_branch: main\n", "  base_branch: develop\n")
            .replace("  merge_strategy: squash\n", "  merge_strategy: rebase\n")
    );

    let err = load()
        .set_git(
            "task",
            Some(GitConfig {
                base_branch: Some("task/{{task}}".into()),
                ..GitConfig::default()
            }),
        )
        .unwrap_err();
    assert!(err.to_string().contains("required_params"), "{err}");
    let cfg = load()
        .set_required_params("task", vec!["task".into()])
        .unwrap()
        .set_git(
            "task",
            Some(GitConfig {
                base_branch: Some("task/{{task}}".into()),
                ..GitConfig::default()
            }),
        )
        .unwrap();
    save(&cfg);
    assert!(home
        .read("task.yaml")
        .contains("required_params:\n- task\n"));
}

// ---------------------------------------------------------------------------
// Hand-written files

/// A workflow the way users hand-edit them: flow transitions, comments
/// inside lists, a block-scalar description, unknown and aliased keys.
const HAND: &str = "\
## My workflow, by hand.

name: app
description: |
  Rust app track.
  Squash-merge to main.
future_key: kept   # not a Shelbi key (yet)

statuses:
- { id: backlog,     owner: user, agent: orchestrator }
- { id: in-progress, owner: agent, agent: developer }
- id: review
  owner: user
  tag: review      # one tag, scalar alias
- { id: done,        owner: user }

initial_status: backlog

transitions:
  # Disk cap on the way out.
  - from: in-progress
    to: review
    actions: [push_branch, open_pr]
    run:
      - '[ -d target ] && rm -rf target; true'
  - { from: review,      to: done,     actions: [merge, delete_branch] }

zen:
  checks:
    local: []  # CI runs these
";

#[test]
fn hand_written_files_keep_their_shape() {
    let home = Home::new();
    home.write("app.yaml", HAND);
    let cfg = load();
    assert_eq!(
        cfg.workflow("app").unwrap().status("review").unwrap().tags,
        ["review"]
    );

    let cfg = cfg
        .set_status_agent("app", "backlog", None)
        .unwrap()
        .set_status_tags("app", "review", &["review".into(), "web".into()])
        .unwrap();
    let mut t = cfg.workflow("app").unwrap().transitions.as_ref().unwrap()[1].clone();
    t.actions = vec![TransitionAction::Merge];
    let cfg = cfg
        .update_transition("app", 1, t)
        .unwrap()
        .add_transition(
            "app",
            transition("review", "in-progress", &[TransitionAction::Restack]),
        )
        .unwrap();
    let saved = save(&cfg);
    // The aliased tag's line is rewritten as a list; its comment goes with it.
    assert_eq!(
        saved.dropped_comments,
        vec![(
            home.path("app.yaml"),
            vec!["# one tag, scalar alias".to_string()]
        )]
    );
    let expected = HAND
        .replace(
            "- { id: backlog,     owner: user, agent: orchestrator }",
            "- { id: backlog, owner: user }",
        )
        .replace(
            "  owner: user\n  tag: review      # one tag, scalar alias\n",
            "  owner: user\n  tags:\n  - review\n  - web\n",
        )
        .replace(
            "  - { from: review,      to: done,     actions: [merge, delete_branch] }\n",
            "  - { from: review, to: done, actions: [merge] }\n  - { from: review, to: in-progress, actions: [restack] }\n",
        );
    assert_eq!(home.read("app.yaml"), expected);

    // Reordering statuses moves each one's text.
    let cfg = load().move_workflow_status("app", "review", 0).unwrap();
    save(&cfg);
    assert_eq!(
        home.read("app.yaml"),
        expected.replace(
            "statuses:\n- { id: backlog, owner: user }\n- { id: in-progress, owner: agent, agent: developer }\n- id: review\n  owner: user\n  tags:\n  - review\n  - web\n",
            "statuses:\n- id: review\n  owner: user\n  tags:\n  - review\n  - web\n- { id: backlog, owner: user }\n- { id: in-progress, owner: agent, agent: developer }\n",
        )
    );
    assert!(home
        .read("app.yaml")
        .contains("future_key: kept   # not a Shelbi key (yet)"));
}

#[test]
fn a_missing_statuses_file_is_written_from_the_shipped_default() {
    let home = Home::new();
    fs::remove_file(home.path("statuses.yaml")).unwrap();
    // The loader would refuse these workflows without the file, but the
    // model falls back to the default catalog, as `load_project_statuses`
    // does, and a save writes it.
    let cfg = load().rename_status("todo", "Ready").unwrap();
    save(&cfg);
    assert_eq!(
        home.read("statuses.yaml"),
        shelbi_core::scaffold::default_statuses_yaml()
            .unwrap()
            .replace("name: Todo", "name: Ready")
    );
}

// ---------------------------------------------------------------------------
// Concurrent edits

#[test]
fn a_hand_edit_since_load_is_never_overwritten() {
    let home = Home::new();
    let cfg = load().rename_status("todo", "To Do").unwrap();
    let hand = home
        .read("statuses.yaml")
        .replace("name: Backlog", "name: Inbox");
    home.write("statuses.yaml", &hand);
    let err = cfg.save().unwrap_err();
    assert_eq!(err, ConfigError::Conflict(vec![home.path("statuses.yaml")]));
    assert!(err
        .to_string()
        .starts_with("changed on disk since it was loaded: "));
    assert_eq!(home.read("statuses.yaml"), hand);
    // Reloading picks the hand edit up, and the edit applies over it.
    save(&load().rename_status("todo", "To Do").unwrap());
    let text = home.read("statuses.yaml");
    assert!(
        text.contains("name: Inbox") && text.contains("name: To Do"),
        "{text}"
    );
}

#[test]
fn a_conflict_anywhere_writes_nothing() {
    let home = Home::new();
    let statuses = home.read("statuses.yaml");
    let cfg = load()
        .add_status("QA", StatusCategory::Handoff)
        .unwrap()
        .add_workflow_status("task", "qa", None)
        .unwrap()
        .create_workflow("research", None)
        .unwrap();
    // Someone creates research.yaml by hand meanwhile.
    home.write(
        "research.yaml",
        "name: research\nstatuses:\n- {id: done, owner: user}\n",
    );
    let err = cfg.save().unwrap_err();
    assert_eq!(err, ConfigError::Conflict(vec![home.path("research.yaml")]));
    assert_eq!(home.read("statuses.yaml"), statuses);
    assert!(!home.read("task.yaml").contains("qa"));
}

#[test]
fn a_deleted_file_counts_as_a_change() {
    let home = Home::new();
    let cfg = load().set_description("task", Some("x")).unwrap();
    fs::remove_file(home.path("task.yaml")).unwrap();
    assert_eq!(
        cfg.save().unwrap_err(),
        ConfigError::Conflict(vec![home.path("task.yaml")])
    );
    assert!(!home.path("task.yaml").exists());
}

#[test]
fn a_save_plan_applies_where_the_project_lives_and_refuses_what_it_shouldnt() {
    // The plan a remote window sends the far daemon: applied by
    // `config_write::apply`, which validates it first.
    let home = Home::new();
    let before = home.read("statuses.yaml");
    let cfg = load().rename_status("todo", "Up next").unwrap();
    let plan = cfg.save_plan().unwrap();
    crate::config_write::apply(PROJECT, &plan.plan).unwrap();
    let after = home.read("statuses.yaml");
    assert!(after.contains("Up next"), "{after}");
    assert_eq!(before.lines().count(), after.lines().count(), "comments and layout kept");

    // The same plan again: the file isn't what it was planned against.
    let again = crate::config_write::apply(PROJECT, &plan.plan).unwrap_err();
    assert_eq!(again, crate::config_write::WriteError::Changed(vec![home.path("statuses.yaml")]));

    // A path outside the project's workflows, and YAML the loader can't
    // read, are refused before anything is written.
    let mut outside = plan.plan.clone();
    outside.checks.clear();
    outside.ops = vec![crate::config_write::Op::Write {
        path: home.root.join("elsewhere.yaml"),
        contents: crate::config_write::Contents::Text("a: 1\n".into()),
    }];
    let refused = crate::config_write::apply(PROJECT, &outside).unwrap_err();
    assert!(refused.to_string().contains("outside project `wfc`"), "{refused}");
    let mut climbing = outside.clone();
    climbing.ops = vec![crate::config_write::Op::Write {
        path: home.path("../../escape.yaml"),
        contents: crate::config_write::Contents::Text("a: 1\n".into()),
    }];
    assert!(matches!(
        crate::config_write::apply(PROJECT, &climbing),
        Err(crate::config_write::WriteError::Refused { .. })
    ));
    let mut broken = outside.clone();
    broken.ops = vec![crate::config_write::Op::Write {
        path: home.path("statuses.yaml"),
        contents: crate::config_write::Contents::Text("statuses: [unclosed\n".into()),
    }];
    assert!(matches!(
        crate::config_write::apply(PROJECT, &broken),
        Err(crate::config_write::WriteError::Refused { .. })
    ));
    assert_eq!(home.read("statuses.yaml"), after, "nothing written");
}

#[test]
fn the_properties_save_to_the_project_yaml_keeping_its_comments() {
    let home = Home::new();
    let cfg = load();
    assert_eq!(cfg.layout(), ConfigMode::Global);
    let before = cfg.properties().clone();
    assert_eq!(before.label, None);
    assert_eq!(before.default_branch, "main");
    assert_eq!((before.workspace_poll_interval_secs, before.github_reconcile_interval_secs), (5, 900));
    assert_eq!(cfg.issue_tracker().summary(), "Files on disk");
    assert!(!cfg.set_properties(before.clone()).unwrap().is_dirty(), "no change, no write");

    let edited = cfg
        .set_properties(Properties {
            icon: None,
            label: Some("Workflow Config".into()),
            github_url: Some("git@github.com:a/wfc.git".into()),
            default_branch: "trunk".into(),
            git_host: Some(shelbi_core::GitHost::Local),
            workspace_poll_interval_secs: 10,
            github_reconcile_interval_secs: 0,
        })
        .unwrap();
    let saved = save(&edited);
    assert_eq!(saved.written, vec![home.projects.join(format!("{PROJECT}.yaml"))]);
    let text = home.project_yaml();
    assert!(text.starts_with("## Project header.\n"), "the header stays: {text}");
    assert!(text.contains("default_workflow: task   # tasks without a workflow\n"));
    assert!(text.contains("default_branch: trunk\n"));
    let project = crate::load_project(PROJECT).unwrap();
    assert_eq!(project.display_label(), "Workflow Config", "the loader reads the label");
    assert_eq!(project.github_url.as_deref(), Some("git@github.com:a/wfc.git"));
    assert_eq!(project.default_branch, "trunk");
    assert_eq!(project.workspace_poll_interval_secs, 10);
    assert_eq!(project.github_reconcile_interval_secs, 0);
    assert_eq!(project.git_host(), Some(shelbi_core::GitHost::Local), "the loader reads git.host");
    assert_eq!(load().properties(), edited.properties(), "it reads back as saved");

    // Clearing the label removes the key.
    let cleared = load()
        .set_properties(Properties {
            label: None,
            ..edited.properties().clone()
        })
        .unwrap();
    save(&cleared);
    let text = home.project_yaml();
    assert!(!text.contains("\nname:"), "{text}");
}

#[test]
fn a_properties_save_keeps_the_projects_editor_key() {
    // The page doesn't edit `editor:` (nothing reads it), but a project YAML
    // that has one still loads, and saving the other properties neither
    // drops nor rewrites it.
    let home = Home::new();
    let path = home.projects.join(format!("{PROJECT}.yaml"));
    let with_editor = PROJECT_YAML.replace(
        "default_branch: main\n",
        "default_branch: main\neditor: zed --wait   # mine\n",
    );
    fs::write(&path, &with_editor).unwrap();
    assert_eq!(crate::load_project(PROJECT).unwrap().editor.as_deref(), Some("zed --wait"));

    let cfg = load();
    let edited = cfg
        .set_properties(Properties {
            label: Some("Renamed".into()),
            default_branch: "trunk".into(),
            workspace_poll_interval_secs: 9,
            ..cfg.properties().clone()
        })
        .unwrap();
    save(&edited);
    let text = home.project_yaml();
    assert!(text.contains("editor: zed --wait   # mine\n"), "the key and its comment stay: {text}");
    assert_eq!(text.matches("editor:").count(), 1, "{text}");
    let project = crate::load_project(PROJECT).unwrap();
    assert_eq!(project.editor.as_deref(), Some("zed --wait"));
    assert_eq!((project.display_label(), project.default_branch.as_str()), ("Renamed", "trunk"));
}

#[test]
fn bad_properties_are_refused_and_nothing_is_written() {
    let home = Home::new();
    let cfg = load();
    let bad = Properties {
        workspace_poll_interval_secs: 0,
        ..cfg.properties().clone()
    };
    assert!(matches!(cfg.set_properties(bad), Err(ConfigError::Invalid(_))));
    let bad_branch = Properties {
        default_branch: "no spaces".into(),
        ..cfg.properties().clone()
    };
    assert!(cfg.set_properties(bad_branch).is_err());

    // A project YAML the loader would refuse (a workspace on a machine it
    // doesn't declare) isn't written over, whatever the page changed.
    let broken = PROJECT_YAML.replace("machine: local, runner", "machine: nowhere, runner");
    fs::write(home.projects.join(format!("{PROJECT}.yaml")), &broken).unwrap();
    let cfg = load();
    let renamed = cfg
        .set_properties(Properties {
            label: Some("Renamed".into()),
            ..cfg.properties().clone()
        })
        .unwrap();
    let err = renamed.save().unwrap_err();
    assert!(err.to_string().contains("nowhere"), "{err}");
    assert_eq!(home.project_yaml(), broken, "nothing was written");
}

#[test]
fn an_in_repo_projects_properties_save_to_the_shared_file_only() {
    let home = Home::new();
    let repo = home.root.join("repo");
    fs::create_dir_all(repo.join(".shelbi/workflows")).unwrap();
    fs::write(
        repo.join(".shelbi/workflows/task.yaml"),
        shelbi_core::scaffold::task_workflow_yaml().unwrap(),
    )
    .unwrap();
    fs::write(
        repo.join(".shelbi/workflows/statuses.yaml"),
        shelbi_core::scaffold::default_statuses_yaml().unwrap(),
    )
    .unwrap();
    let global = home.projects.join(format!("{PROJECT}.yaml"));
    fs::remove_file(&global).unwrap();
    let shared = "\
# Shared settings.
config_mode: in-repo
default_branch: main
default_workflow: task
orchestrator:
  runner: claude
agent_runners:
  claude:
    command: claude
    flags: []
";
    let local = format!(
        "# Mine.\nrepo: {}\neditor: nvim\nmachines:\n  - name: local\n    kind: local\n    work_dir: /tmp/wfc\n",
        repo.display()
    );
    fs::write(repo.join(".shelbi/project.yaml"), shared).unwrap();
    let local_path = home.projects.join(PROJECT).join("local.yaml");
    fs::write(&local_path, &local).unwrap();

    let cfg = load();
    assert_eq!(cfg.layout(), ConfigMode::InRepo);
    let edited = cfg
        .set_properties(Properties {
            label: Some("Shared Name".into()),
            ..cfg.properties().clone()
        })
        .unwrap();
    // (An in-repo project's workflows live in the repo, so not `save`.)
    let saved = edited.save().unwrap();
    assert_eq!(saved.written, vec![repo.join(".shelbi/project.yaml")], "local.yaml isn't written");
    let shared_now = fs::read_to_string(repo.join(".shelbi/project.yaml")).unwrap();
    assert!(shared_now.starts_with("# Shared settings.\n") && shared_now.contains("name: Shared Name"));
    assert!(!shared_now.contains("editor"), "{shared_now}");
    assert_eq!(fs::read_to_string(&local_path).unwrap(), local, "the user-local editor: stays as it was");
    let project = crate::load_project(PROJECT).unwrap();
    assert_eq!(project.editor.as_deref(), Some("nvim"));
    assert_eq!(project.display_label(), "Shared Name");

    // A far machine's validation takes the plan.
    let plan = load()
        .set_properties(Properties {
            label: None,
            ..load().properties().clone()
        })
        .unwrap()
        .save_plan()
        .unwrap();
    crate::config_write::validate(PROJECT, &plan.plan).unwrap();

    // A host saved for this machine shows as the project's, and a pick takes
    // its place.
    use shelbi_core::GitHost;
    let pin = || {
        let text = crate::project_properties::pin_git_host(&local, GitHost::Github).unwrap();
        fs::write(&local_path, text).unwrap();
    };
    let pick = |host| {
        let cfg = load();
        assert_eq!(cfg.properties().git_host, Some(GitHost::Github));
        cfg.set_properties(Properties { git_host: host, ..cfg.properties().clone() }).unwrap()
    };
    let host = || crate::load_project(PROJECT).unwrap().git_host();
    pin();
    assert_eq!(host(), Some(GitHost::Github));
    let automatic = pick(None);
    crate::config_write::validate(PROJECT, &automatic.save_plan().unwrap().plan).unwrap();
    assert_eq!(automatic.save().unwrap().written, vec![local_path.clone()], "the project YAML had none");
    assert_eq!(host(), None);
    assert_eq!(fs::read_to_string(&local_path).unwrap(), local);
    pin();
    pick(Some(GitHost::Local)).save().unwrap();
    assert_eq!(host(), Some(GitHost::Local));
    assert_eq!(fs::read_to_string(&local_path).unwrap(), local);
}

#[test]
fn the_nav_saves_to_the_project_yaml_in_the_fixed_order() {
    use shelbi_core::NavView;
    let home = Home::new();
    let cfg = load();
    assert_eq!(cfg.nav(), NavView::DEFAULTS.to_vec(), "unset is the defaults");
    assert_eq!(project_nav(PROJECT), NavView::DEFAULTS.to_vec());

    let saved = save(&cfg.set_nav(&[NavView::Changelog, NavView::JobsReminders, NavView::Orchestrator]));
    assert_eq!(saved.written, vec![home.projects.join(format!("{PROJECT}.yaml"))]);
    let yaml = home.project_yaml();
    assert!(yaml.starts_with("## Project header.\n"), "the comments stay: {yaml}");
    assert!(yaml.contains("nav:"), "{yaml}");
    let want = vec![NavView::Orchestrator, NavView::Changelog, NavView::JobsReminders];
    assert_eq!(load().nav(), want);
    assert_eq!(project_nav(PROJECT), want);
    crate::load_project(PROJECT).expect("the loader still takes the file");

    // Every view off is a list, not the defaults.
    save(&load().set_nav(&[]));
    assert_eq!(load().nav(), Vec::<NavView>::new());
    assert_eq!(project_nav(PROJECT), Vec::<NavView>::new());
    assert!(!load().set_nav(&[]).is_dirty(), "no change, no write");
}

#[test]
fn the_nav_order_saves_beside_the_nav_and_a_toggle_keeps_it() {
    use shelbi_core::NavView;
    let home = Home::new();
    let cfg = load();
    // A move with no `nav:` key writes only `nav_order:`.
    let moved = cfg.nav_config().moved(NavView::Changelog, -4).unwrap();
    save(&cfg.set_nav_config(moved));
    let yaml = home.project_yaml();
    assert!(yaml.starts_with("## Project header.\n"), "the comments stay: {yaml}");
    assert!(yaml.contains("nav_order:") && !yaml.contains("\nnav:"), "{yaml}");
    let want = vec![NavView::Changelog, NavView::Orchestrator, NavView::Issues, NavView::Docs];
    assert_eq!(load().nav(), want);
    assert_eq!(project_nav(PROJECT), want);
    crate::load_project(PROJECT).expect("the loader still takes the file");

    // A toggle writes `nav:` and keeps the order: Jobs, turned on, comes
    // back where `nav_order:` has it.
    save(&load().set_nav(&[NavView::Changelog, NavView::JobsReminders, NavView::Issues]));
    assert_eq!(
        project_nav(PROJECT),
        [NavView::Changelog, NavView::Issues, NavView::JobsReminders]
    );
    let cfg = load();
    assert_eq!(
        cfg.nav_config().order(),
        [NavView::Changelog, NavView::Orchestrator, NavView::Issues, NavView::Docs, NavView::JobsReminders]
    );
    assert!(!cfg.set_nav_config(cfg.nav_config().clone()).is_dirty(), "no change, no write");
}

#[test]
fn the_changelog_block_saves_round_trips_and_a_bad_one_never_fails_the_load() {
    use shelbi_core::{ChangelogConfig, ChangelogSource};
    let home = Home::new();
    let cfg = load();
    assert_eq!(cfg.changelog(), None, "no block");
    assert!(!cfg.set_changelog(None).unwrap().is_dirty(), "no change, no write");

    save(&cfg.set_changelog(Some(ChangelogConfig::default())).unwrap());
    let text = home.project_yaml();
    assert!(text.starts_with("## Project header.\n"), "the comments stay: {text}");
    assert!(text.ends_with("changelog:\n  source: branch\n"), "{text}");
    assert_eq!(load().changelog(), Some(&ChangelogConfig::default()));
    let project = crate::load_project(PROJECT).unwrap();
    assert_eq!(project.changelog, Some(ChangelogConfig::default()), "the loader reads it");

    let folder = ChangelogConfig {
        source: ChangelogSource::Folder,
        path: Some("notes".into()),
        branch: None,
    };
    save(&load().set_changelog(Some(folder.clone())).unwrap());
    assert_eq!(load().changelog(), Some(&folder));

    let bad = ChangelogConfig {
        path: Some("../out".into()),
        ..ChangelogConfig::default()
    };
    assert!(load().set_changelog(Some(bad)).unwrap_err().to_string().contains("changelog.path"));

    save(&load().set_changelog(None).unwrap());
    assert_eq!(home.project_yaml(), PROJECT_YAML);

    // An unknown source: the project still loads, with no block.
    fs::write(home.projects.join(format!("{PROJECT}.yaml")), format!("{PROJECT_YAML}changelog:\n  source: git\n")).unwrap();
    assert_eq!(crate::load_project(PROJECT).unwrap().changelog, None);
    let cfg = load();
    assert_eq!(cfg.changelog(), None);
    assert!(cfg.changelog_unreadable().unwrap().contains("unknown changelog source `git`"));
    assert!(!cfg.set_changelog(None).unwrap().is_dirty(), "left alone");
}

/// The review-workspace setup's save (`review_serve_setup`): it writes the
/// recipe into the workflows that route to a review workspace, keeps a
/// different recipe the user already set unless told to replace it, and
/// writes nothing when nothing changes.
#[test]
fn review_serve_setup_saves_without_clobbering_a_custom_recipe() {
    use crate::review_serve_setup::{review_routes, save_review_serve, SaveError, SaveOutcome};

    let home = Home::new();
    let routes = review_routes(&load());
    assert_eq!(routes.len(), 1, "{routes:?}");
    assert_eq!((routes[0].workflow.as_str(), routes[0].status.as_str()), ("task", "review"));
    assert_eq!(routes[0].review, None);

    let site = ReviewServe {
        workdir: Some("site/".into()),
        setup: Some("npm install --no-audit --no-fund".into()),
        serve: "npm run dev -- -p $SLOT".into(),
        ready: Some(" ".into()),
        url: Some("http://localhost:$SLOT".into()),
    };
    // Only `task` routes to a review workspace, so only it is written; the
    // blank probe is dropped and the workdir tidied.
    let out = save_review_serve(PROJECT, &site, &[], false).unwrap();
    assert_eq!(out, [("task".to_string(), SaveOutcome::Saved)]);
    let saved = crate::load_workflow(PROJECT, "task").unwrap().review.unwrap();
    assert_eq!(saved.workdir.as_deref(), Some("site"));
    assert_eq!(saved.ready, None);
    assert_eq!(crate::load_workflow(PROJECT, "subtask").unwrap().review, None);
    assert!(home.read("task.yaml").contains("serve: npm run dev -- -p $SLOT"));

    // The same recipe again changes nothing.
    let before = home.read("task.yaml");
    let out = save_review_serve(PROJECT, &saved, &[], false).unwrap();
    assert_eq!(out, [("task".to_string(), SaveOutcome::Unchanged)]);
    assert_eq!(home.read("task.yaml"), before);

    // A different recipe keeps the user's own, until replacing is asked for.
    let other = ReviewServe { serve: "make serve PORT=$SLOT".into(), ..saved.clone() };
    let out = save_review_serve(PROJECT, &other, &[], false).unwrap();
    assert_eq!(out, [("task".to_string(), SaveOutcome::Kept)]);
    assert_eq!(home.read("task.yaml"), before);
    let out = save_review_serve(PROJECT, &other, &[], true).unwrap();
    assert_eq!(out, [("task".to_string(), SaveOutcome::Replaced)]);
    assert_eq!(crate::load_workflow(PROJECT, "task").unwrap().review, Some(other.clone()));

    // A named workflow is written even though it doesn't route to review.
    let out = save_review_serve(PROJECT, &other, &["subtask".to_string()], false).unwrap();
    assert_eq!(out, [("subtask".to_string(), SaveOutcome::Saved)]);

    // An empty serve command and an unknown workflow are refused.
    let empty = ReviewServe { serve: "  ".into(), ..other.clone() };
    assert!(matches!(save_review_serve(PROJECT, &empty, &[], false), Err(SaveError::EmptyServe)));
    let err = save_review_serve(PROJECT, &other, &["nope".to_string()], false).unwrap_err();
    assert!(err.to_string().contains("nope"), "{err}");

    // With no workflow routing to a review workspace, the caller must name one.
    let cfg = load()
        .set_status_tags("task", "review", &[])
        .unwrap();
    save(&cfg);
    assert!(matches!(
        save_review_serve(PROJECT, &other, &[], false),
        Err(SaveError::NoReviewWorkflow)
    ));
}

/// A newer Shelbi wrote views, and keys in the docs and changelog blocks, that
/// this one has no name for. Saving from this one changes what was changed and
/// leaves the rest.
#[test]
fn a_save_keeps_what_a_newer_shelbi_wrote_in_the_project_file() {
    use shelbi_core::{ChangelogConfig, DocsConfig, NavView};
    let home = Home::new();
    let file = home.projects.join(format!("{PROJECT}.yaml"));
    let newer = "nav: [orchestrator, timeline, issues, docs]\n\
                 nav_order: [timeline, orchestrator, issues, docs, changelog, jobs]\n\
                 docs:\n  source: branch\n  search: semantic\n\
                 changelog:\n  source: branch\n  channels:\n  - beta\n";
    fs::write(&file, home.project_yaml() + newer).unwrap();

    let views = |key: &str| -> Vec<String> {
        let yaml: yaml_serde::Value = yaml_serde::from_str(&home.project_yaml()).unwrap();
        yaml_serde::from_value(yaml[key].clone()).unwrap()
    };
    save(&load().set_nav(&[NavView::Orchestrator, NavView::Docs]));
    assert_eq!(views("nav"), ["orchestrator", "timeline", "docs"], "Issues went, and only Issues");
    let moved = load().nav_config().moved(NavView::Docs, -1).unwrap();
    save(&load().set_nav_config(moved));
    assert_eq!(views("nav_order")[0], "timeline", "{}", home.project_yaml());

    let docs = DocsConfig { branch: Some("handbook".into()), ..load().docs().cloned().unwrap() };
    save(&load().set_docs(Some(docs)).unwrap());
    let changelog = ChangelogConfig { branch: Some("news".into()), ..load().changelog().cloned().unwrap() };
    save(&load().set_changelog(Some(changelog)).unwrap());
    let yaml: yaml_serde::Value = yaml_serde::from_str(&home.project_yaml()).unwrap();
    assert_eq!(yaml["docs"]["branch"].as_str(), Some("handbook"));
    assert_eq!(yaml["docs"]["search"].as_str(), Some("semantic"), "{}", home.project_yaml());
    assert_eq!(yaml["changelog"]["branch"].as_str(), Some("news"));
    assert_eq!(yaml["changelog"]["channels"][0].as_str(), Some("beta"), "{}", home.project_yaml());
}
