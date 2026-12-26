//! The tracker-per-workflow integration pass (`docs:Plans/tracker-per-workflow.md`),
//! end to end on one mixed board: a project connected to Linear (the stateful
//! simulator, `shelbi_state::tracker_sim::linear::Sim`) or to GitHub (the
//! stateful `gh` stub, `tracker_sim::github`), with a tracked `default`
//! workflow and local `design-lab` and `subtask` workflows. Everything goes
//! through the paths the daemon and the CLI use: the store resolved from the
//! project's config, [`crate::mutate::apply`] for each mutation, the published
//! board index for the board read, the dispatch ownership gate, Zen's
//! eligibility, the branch-cut base and the PR target, and the workflow
//! editor's bulk move.

use std::sync::{Arc, Mutex};

use serde_json::json;
use shelbi_core::{Column, IssueTrackerBackend, Project};
use shelbi_proto::control::{AddSpec, EditSpec, IssueHomeTarget, MutationKind};
use shelbi_state::tracker_sim::github::{install_gh_world, GhShared};
use shelbi_state::tracker_sim::linear::Sim;
use shelbi_state::{IssueFile, IssueStore};

use crate::mutate::{apply, no_recheck, MutateError, RecordingSink};

const P: &str = "mixed";

// --- the project ----------------------------------------------------------------

fn write_project(tracker: &str) {
    let projects = shelbi_state::projects_dir().unwrap();
    std::fs::create_dir_all(&projects).unwrap();
    std::fs::create_dir_all(shelbi_state::project_dir(P).unwrap().join("tasks")).unwrap();
    std::fs::write(
        projects.join(format!("{P}.yaml")),
        format!(
            "name: {P}\nrepo: /tmp/{P}\ndefault_branch: main\n{tracker}\
             orchestrator:\n  runner: claude\n\
             agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
             machines:\n  - name: local\n    kind: local\n    work_dir: /tmp/{P}\n\
             workspaces:\n  - {{ name: dev, machine: local, runner: claude }}\n"
        ),
    )
    .unwrap();
    shelbi_state::save_project_statuses(P, &shelbi_core::default_project_statuses()).unwrap();
    let dir = shelbi_state::workflows_dir(P).unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let statuses = "statuses:\n\
                    - { id: backlog, owner: user, agent: orchestrator }\n\
                    - { id: todo, owner: agent, agent: orchestrator }\n\
                    - { id: in-progress, owner: agent, agent: developer }\n\
                    - { id: done, owner: user }\n\
                    - { id: canceled, owner: user }\n";
    std::fs::write(dir.join("default.yaml"), format!("name: default\n{statuses}")).unwrap();
    std::fs::write(
        dir.join("design-lab.yaml"),
        format!("name: design-lab\ntracked: false\n{statuses}"),
    )
    .unwrap();
    std::fs::write(
        dir.join("subtask.yaml"),
        format!(
            "name: subtask\ntracked: false\n{statuses}\
             required_params: [task]\n\
             git:\n  base_branch: jlong/{{{{task}}}}\n  branch: subtask/{{{{id}}}}\n  merge_strategy: squash\n"
        ),
    )
    .unwrap();
}

fn project() -> Project {
    shelbi_state::load_project(P).unwrap()
}

fn set_agent_rules(require_review: bool, assigned_only: bool) {
    let mut p = project();
    p.issue_tracker.agent_rules = shelbi_core::AgentRules { require_review, assigned_only };
    shelbi_state::save_project(&p).unwrap();
}

// --- driving it ------------------------------------------------------------------

fn run(id: &str, kind: MutationKind) -> Result<RecordingSink, MutateError> {
    let mut sink = RecordingSink::default();
    let mut recheck = no_recheck();
    apply(P, id, &kind, &mut sink, &mut recheck).map(|_| sink)
}

fn ok(id: &str, kind: MutationKind) -> String {
    match run(id, kind) {
        Ok(sink) => sink.lines.iter().map(|(_, l)| l.as_str()).collect::<Vec<_>>().join("\n"),
        Err(e) => panic!("{id}: {e}"),
    }
}

fn add(title: &str, status: Column, workflow: Option<&str>, tracked: Option<bool>) -> String {
    let before: Vec<String> = ids(&store().list().unwrap());
    ok(
        "",
        MutationKind::Add(Box::new(AddSpec {
            title: title.into(),
            id: None,
            status: status.as_str().into(),
            body: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            workflow: workflow.map(str::to_string),
            branch: None,
            top: false,
            tracked,
            reason: None,
            review_path: None,
            rule_ask: Default::default(),
        })),
    );
    let after = ids(&store().list().unwrap());
    let mut new: Vec<String> = after.into_iter().filter(|id| !before.contains(id)).collect();
    assert_eq!(new.len(), 1, "one new issue for `{title}`: {new:?}");
    new.pop().unwrap()
}

fn store() -> Box<dyn IssueStore> {
    shelbi_state::issue_store_for(P).unwrap()
}

fn get(id: &str) -> IssueFile {
    store().get(id).unwrap().unwrap_or_else(|| panic!("`{id}` is on the board"))
}

fn ids(board: &[IssueFile]) -> Vec<String> {
    board.iter().map(|tf| tf.task.id.clone()).collect()
}

fn column(status: &Column) -> Vec<String> {
    ids(&store().list_in_status(status).unwrap())
}

fn on_disk(id: &str) -> bool {
    shelbi_state::task_path(P, id).unwrap().exists()
}

/// Publish the tracker half as the daemon's refresh does, so the board read
/// (`read_board`, Zen) sees what the tracker holds now.
fn publish_index(viewer: &str) {
    let tracker = shelbi_state::raw_issue_store_for(P).unwrap();
    let read = tracker.refresh_board(None, &[]).unwrap();
    let mut idx = shelbi_state::BoardIndex::fresh(read.board);
    idx.viewer_login = read.viewer_login.or_else(|| Some(viewer.into()));
    idx.repo = shelbi_state::board_index::expected_board_repo(&project().issue_tracker);
    shelbi_state::write_board_index(P, &idx).unwrap();
}

fn read_board() -> Vec<IssueFile> {
    let board = shelbi_state::read_board(P).unwrap();
    assert!(matches!(board, shelbi_state::BoardState::Warm(_)), "a fresh index reads warm");
    board.into_issues()
}

/// The dispatch ownership gate `issue start` runs, on the issue as the store
/// reads it.
fn dispatch_gate(id: &str) -> Result<shelbi_state::ownership::Claim, String> {
    let s = store();
    let tf = s.get(id).unwrap().unwrap();
    shelbi_state::ownership::ensure_owned_for_dispatch(P, &project().issue_tracker, s.as_ref(), &tf, false)
}

/// The workflow editor's Move these N issues, each through the daemon's
/// move-home, as `shelbi workflow move-issues` runs it.
fn bulk_move(workflow: &str, to: IssueHomeTarget) -> shelbi_app::settings::workflow_editor::MovedIssues {
    use shelbi_app::settings::workflow_editor::{run_move, MoveJob, MoveTo};
    let (target, move_to) = match to {
        IssueHomeTarget::Local => (shelbi_state::HomeTarget::Local, MoveTo::Local),
        IssueHomeTarget::Tracker => (shelbi_state::HomeTarget::Tracker, MoveTo::Tracker),
    };
    let ids: Vec<String> = shelbi_state::workflow_move_candidates(P, workflow, target)
        .unwrap()
        .into_iter()
        .map(|tf| tf.task.id)
        .collect();
    let job = MoveJob { project: P.into(), workflow: workflow.into(), to: move_to, ids };
    let send = |m: &shelbi_app::Mutation| {
        let shelbi_app::Mutation::MoveIssueHome { id, to, .. } = m else {
            return Err("not a move".to_string());
        };
        run(id, MutationKind::MoveHome { to: *to, rule_ask: Default::default() }).map(|_| ()).map_err(|e| e.to_string())
    };
    run_move(&job, &send).unwrap()
}

// --- the pass --------------------------------------------------------------------

/// What both backends must do the same way. `parent` is a tracked issue in
/// progress on `jlong/<parent>`; `theirs` a tracked issue assigned to a
/// teammate.
fn the_mixed_board(backend: IssueTrackerBackend, theirs: &str) {
    let tracker_name = shelbi_state::issue_move::tracker_title(backend);

    // 1. One tracked issue and one local one, on different workflows, by the
    //    workflow's own setting (no flag), and one overridden each way.
    let tracked = add("Tracked work", Column::todo(), None, None);
    let local = add("Header glow", Column::todo(), Some("design-lab"), None);
    assert!(!get(&tracked).home.is_local(), "the default workflow is tracked");
    assert!(!on_disk(&tracked));
    assert!(get(&local).home.is_local(), "design-lab keeps its issues local");
    assert!(on_disk(&local));
    let forced_local = add("Scratch note", Column::backlog(), None, Some(false));
    assert!(get(&forced_local).home.is_local(), "--local wins over the workflow");
    let forced_tracked = add("Lab for Linear", Column::backlog(), Some("design-lab"), Some(true));
    assert!(!get(&forced_tracked).home.is_local(), "--tracked wins over the workflow");

    // 2. Listed together.
    let all = ids(&store().list().unwrap());
    for id in [tracked.as_str(), &local, &forced_local, &forced_tracked, theirs] {
        assert!(all.iter().any(|a| a == id), "{id} listed: {all:?}");
    }
    publish_index("ada");
    let board = ids(&read_board());
    for id in [&tracked, &local, &forced_local, &forced_tracked] {
        assert!(board.contains(id), "{id} on the published board: {board:?}");
    }

    // 3. Prioritize across them: the local card above the tracked ones and back.
    let todo = column(&Column::todo());
    assert_eq!(todo.last(), Some(&local), "a new local card lands at the end: {todo:?}");
    ok(&local, MutationKind::Prioritize { position: 0 });
    assert_eq!(column(&Column::todo()).first(), Some(&local));
    let n = column(&Column::todo()).len() as u32;
    ok(&local, MutationKind::Prioritize { position: n - 1 });
    assert_eq!(column(&Column::todo()).last(), Some(&local));
    ok(&local, MutationKind::Prioritize { position: 0 });
    publish_index("ada");
    let todo_on_board: Vec<String> = read_board()
        .into_iter()
        .filter(|tf| tf.task.column == Column::todo())
        .map(|tf| tf.task.id)
        .collect();
    assert_eq!(todo_on_board.first(), Some(&local), "the board read keeps the merged order: {todo_on_board:?}");

    // 4. Dispatch both, with "only issues assigned to me" on: the local issue is
    //    always the user's, the tracked one is theirs by assignment, and a
    //    teammate's stays off limits.
    set_agent_rules(false, true);
    assert_eq!(dispatch_gate(&local), Ok(shelbi_state::ownership::Claim::NotNeeded));
    assert!(dispatch_gate(&tracked).is_ok(), "{:?}", dispatch_gate(&tracked));
    let refused = dispatch_gate(theirs).unwrap_err();
    assert!(refused.contains("assigned to"), "{refused}");
    publish_index("ada");
    let eligible = crate::zen::mechanically_eligible(&project()).unwrap();
    assert!(eligible.contains(&forced_local), "a local backlog issue is eligible: {eligible:?}");
    assert!(eligible.contains(&forced_tracked), "my tracked backlog issue is eligible: {eligible:?}");
    assert!(!eligible.contains(&theirs.to_string()), "{eligible:?}");
    // "Require review" holds back tracker issues, never a local one.
    set_agent_rules(true, true);
    let eligible = crate::zen::mechanically_eligible(&project()).unwrap();
    assert!(eligible.contains(&forced_local), "{eligible:?}");
    assert!(!eligible.contains(&forced_tracked), "{eligible:?}");
    set_agent_rules(false, true);

    // 5. A local subtask under the tracked parent: its base branch comes from
    //    the parent's id, its PR target from the parent's branch.
    let parent = tracked.clone();
    // In progress as a worker would have it (the move's branch cut needs a
    // real hub repo, which this pass doesn't have).
    store().move_status(&parent, &Column::in_progress(), "user:cli").unwrap();
    ok(
        &parent,
        MutationKind::Edit(Box::new(EditSpec {
            branch: Some(format!("jlong/{parent}")),
            ..Default::default()
        })),
    );
    let sub = add("Sub piece", Column::todo(), Some("subtask"), None);
    assert!(get(&sub).home.is_local(), "the subtask workflow keeps it local");
    let mut frontmatter = std::collections::BTreeMap::new();
    frontmatter.insert("task".to_string(), Some(json!(parent)));
    frontmatter.insert("depends_on".to_string(), Some(json!([parent])));
    ok(&sub, MutationKind::Edit(Box::new(EditSpec { frontmatter, ..Default::default() })));
    let sub_tf = get(&sub);
    assert!(sub_tf.home.is_local());
    assert_eq!(sub_tf.task.depends_on, std::slice::from_ref(&parent));
    let workflow = shelbi_state::load_workflow(P, "subtask").unwrap();
    let all = store().list().unwrap();
    let base = crate::lifecycle::resolve_base_branch(&project(), &workflow, &sub_tf.task, &all).unwrap();
    assert_eq!(base, format!("jlong/{parent}"), "cut from the tracked parent's branch");
    assert_eq!(
        crate::actions::resolve_pr_target(&project(), &sub_tf.task, None).unwrap(),
        format!("jlong/{parent}"),
        "targets the tracked parent's branch"
    );
    // Linear (or GitHub) sees only the parent.
    assert!(on_disk(&sub));

    // 6. One issue each way, keeping id, branch and status.
    let out = ok(&local, MutationKind::MoveHome { to: IssueHomeTarget::Tracker, rule_ask: Default::default() });
    assert!(out.contains(&format!("moved to {tracker_name}")), "{out}");
    let moved = get(&local);
    assert!(!moved.home.is_local());
    assert!(!on_disk(&local));
    assert_eq!(moved.task.column, Column::todo());
    let out = ok(&forced_tracked, MutationKind::MoveHome { to: IssueHomeTarget::Local, rule_ask: Default::default() });
    assert!(out.contains("moved to Shelbi's board"), "{out}");
    assert!(on_disk(&forced_tracked));
    assert!(get(&forced_tracked).home.is_local());
    let copies = store().list().unwrap().into_iter().filter(|tf| tf.task.id == forced_tracked).count();
    assert_eq!(copies, 1, "the canceled tracker copy is hidden");
    // Moving a local issue that is already local is refused, not a no-op write.
    assert!(run(&forced_tracked, MutationKind::MoveHome { to: IssueHomeTarget::Local, rule_ask: Default::default() }).is_err());

    // 7. Bulk-move a workflow's issues: design-lab is local, so its issues in
    //    the tracker (the one just moved there) come back; then track them all.
    let report = bulk_move("design-lab", IssueHomeTarget::Local);
    assert_eq!(report.skipped, Vec::<(String, String)>::new());
    assert_eq!(report.moved, vec![local.clone()], "the one design-lab issue in {tracker_name}");
    assert!(get(&local).home.is_local());
    let report = bulk_move("design-lab", IssueHomeTarget::Tracker);
    let mut moved = report.moved.clone();
    moved.sort();
    let mut want = vec![local.clone(), forced_tracked.clone()];
    want.sort();
    assert_eq!(moved, want, "both design-lab issues tracked");
    assert!(!get(&local).home.is_local());
    assert!(!get(&forced_tracked).home.is_local());
    assert!(shelbi_state::workflow_move_candidates(P, "design-lab", shelbi_state::HomeTarget::Tracker)
        .unwrap()
        .is_empty());

    // 8. Delete a local card (its file goes) vs cancel a tracked one.
    let out = ok(&forced_local, MutationKind::Delete);
    assert!(out.contains("deleted"), "{out}");
    assert!(!on_disk(&forced_local));
    assert!(store().get(&forced_local).unwrap().is_none());
    let out = ok(&local, MutationKind::Delete);
    let canceled = match backend {
        IssueTrackerBackend::Linear => "moved to Canceled",
        _ => "closed as not planned",
    };
    assert!(out.contains(canceled), "{out}");
    let after = store().get(&local).unwrap();
    assert!(after.as_ref().is_none_or(|tf| tf.task.column == Column::canceled()), "{after:?}");
}

#[test]
fn a_mixed_board_on_linear_end_to_end() {
    let _home = crate::test_lock::isolated_home();
    shelbi_state::linear_store::clear_linear_caches_for_test();
    let sim = Sim::new();
    let _guard = sim.install();
    write_project("issue_tracker:\n  backend: linear\n  linear:\n    team: ENG\n");
    // A teammate's issue already in Linear.
    sim.seed(
        "Grace's",
        "state-backlog",
        9.0,
        json!({ "assignee": shelbi_state::tracker_sim::linear::user("user-grace") }),
    );

    the_mixed_board(IssueTrackerBackend::Linear, "eng-1");

    let w = sim.w();
    // Moving back into Linear reopened the copy each move to local canceled,
    // so each issue has one Linear issue, and only the deleted one is canceled.
    for title in ["Header glow", "Lab for Linear", "Tracked work"] {
        assert_eq!(w.issues.iter().filter(|i| i["title"] == title).count(), 1, "one Linear issue for {title}");
    }
    let canceled: Vec<&serde_json::Value> =
        w.issues.iter().filter(|i| i["state"]["type"] == "canceled").map(|i| &i["title"]).collect();
    assert_eq!(canceled, [&json!("Header glow")], "only the deleted issue is canceled");
    assert!(
        !w.issues.iter().any(|i| i["title"] == "Sub piece" || i["title"] == "Scratch note"),
        "local issues never reach Linear"
    );
}

/// Move these N issues finds an issue the process cache hasn't seen yet.
#[test]
fn a_bulk_move_includes_an_issue_newer_than_the_cached_board() {
    let _home = crate::test_lock::isolated_home();
    shelbi_state::linear_store::clear_linear_caches_for_test();
    let sim = Sim::new();
    let _guard = sim.install();
    write_project("issue_tracker:\n  backend: linear\n  linear:\n    team: ENG\n");
    sim.seed("Old", "state-backlog", 1.0, json!({}));
    assert_eq!(ids(&store().list_open().unwrap()), ["eng-1"], "the cache is warm");
    sim.seed("New", "state-backlog", 2.0, json!({}));
    assert_eq!(bulk_move("default", IssueHomeTarget::Local).moved, ["eng-1", "eng-2"]);
}

#[test]
fn a_mixed_board_on_github_end_to_end() {
    let _home = crate::test_lock::isolated_home();
    let world: GhShared = Arc::new(Mutex::new(Default::default()));
    // A teammate's issue already on GitHub.
    world.lock().unwrap().issues.push(json!({
        "number": 1, "title": "Theirs", "body": "", "state": "open",
        "labels": [{ "name": "shelbi:id/theirs" }, { "name": "shelbi:status/backlog" }],
        "assignees": [{ "login": "grace" }],
        "html_url": "https://github.com/owner/repo/issues/1",
        "created_at": "2026-08-01T00:00:00Z", "updated_at": "2026-08-01T00:00:00Z",
    }));
    install_gh_world(world.clone());
    write_project("issue_tracker:\n  backend: github\n  github:\n    repo: owner/repo\n");

    the_mixed_board(IssueTrackerBackend::Github, "theirs");

    let w = world.lock().unwrap();
    assert!(
        !w.issues.iter().any(|i| i["title"] == "Sub piece" || i["title"] == "Scratch note"),
        "local issues never reach GitHub"
    );
    for title in ["Header glow", "Lab for Linear", "Tracked work"] {
        assert_eq!(w.issues.iter().filter(|i| i["title"] == title).count(), 1, "one GitHub issue for {title}");
    }
    let closed: Vec<&serde_json::Value> =
        w.issues.iter().filter(|i| i["state"] == "closed").map(|i| &i["title"]).collect();
    assert_eq!(closed, [&json!("Header glow")], "only the deleted issue is closed");
    assert!(w.unknown.is_empty(), "unhandled gh calls: {:#?}", w.unknown);
    drop(w);
    shelbi_state::clear_test_gh_runner();
}

/// Board rules on a GitHub project (`Plans/tracker-matching-rules.md` U7): an
/// add with nothing asked goes under the first rule a new issue can meet and
/// gets what it needs; `--rule` names one; a rule nobody else can create
/// under is refused with what's missing; `issue track` takes the same path.
#[test]
fn adds_and_tracks_on_github_meet_the_board_rules() {
    use shelbi_proto::control::{FieldPick, RuleAsk};
    let _home = crate::test_lock::isolated_home();
    let world: GhShared = Arc::new(Mutex::new(Default::default()));
    install_gh_world(world.clone());
    write_project(
        "issue_tracker:\n  backend: github\n  github:\n    repo: owner/repo\n    rules:\n\
         \x20     - name: Triage\n        match: { assignee: unassigned, label: needs-triage }\n\
         \x20     - name: Bugs from support\n        match: { label: { all: [bug, from-support] } }\n\
         \x20     - name: From Sam\n        match: { author: sam }\n",
    );
    let spec = |title: &str, rule_ask: RuleAsk, workflow: Option<&str>| {
        MutationKind::Add(Box::new(AddSpec {
            title: title.into(),
            id: None,
            status: "todo".into(),
            body: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            workflow: workflow.map(str::to_string),
            branch: None,
            top: false,
            tracked: None,
            reason: None,
            review_path: None,
            rule_ask,
        }))
    };
    let labels = |title: &str| -> Vec<String> {
        let w = world.lock().unwrap();
        let issue = w.issues.iter().find(|i| i["title"] == title).unwrap_or_else(|| panic!("{title} on GitHub"));
        issue["labels"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|l| l["name"].as_str())
            .filter(|n| !n.starts_with("shelbi:"))
            .map(str::to_string)
            .collect()
    };

    // Nothing asked: the first rule a new issue can meet (Triage).
    let out = ok("", spec("Look at this", RuleAsk::default(), None));
    assert!(out.contains("On the board through rule \u{201c}Triage\u{201d}"), "{out}");
    assert_eq!(labels("Look at this"), ["needs-triage"]);
    assert_eq!(world.lock().unwrap().issues[0]["assignees"], json!([]));

    // Named, with what it needs applied.
    let ask = |rule: &str, picks: &[(&str, &str)]| RuleAsk {
        rule: Some(rule.into()),
        picks: picks.iter().map(|(f, v)| FieldPick { field: (*f).into(), value: (*v).into() }).collect(),
    };
    ok("", spec("Support bug", ask("Bugs from support", &[]), None));
    assert_eq!(labels("Support bug"), ["bug", "from-support"]);

    // Refused before anything is written, naming the rule and why.
    let before = world.lock().unwrap().issues.len();
    let err = run("", spec("Sam's", ask("From Sam", &[]), None)).unwrap_err().to_string();
    assert!(err.contains("From Sam") && err.contains("author"), "{err}");
    let err = run("", spec("Typo", ask("Bugz", &[("label", "bug")]), None)).unwrap_err().to_string();
    assert!(err.contains("Bugz"), "{err}");
    assert_eq!(world.lock().unwrap().issues.len(), before, "nothing created");

    // A local issue moved into the tracker meets the rules the same way.
    let local = add("Lab idea", Column::from_status_id("todo"), Some("design-lab"), None);
    let out = ok(&local, MutationKind::MoveHome { to: IssueHomeTarget::Tracker, rule_ask: ask("Bugs from support", &[]) });
    assert!(out.contains("Bugs from support"), "{out}");
    assert_eq!(labels("Lab idea"), ["bug", "from-support"]);
    let err = run(&local, MutationKind::MoveHome { to: IssueHomeTarget::Tracker, rule_ask: ask("From Sam", &[]) });
    assert!(err.is_err(), "already tracked or refused");

    assert!(world.lock().unwrap().unknown.is_empty(), "{:#?}", world.lock().unwrap().unknown);
    shelbi_state::clear_test_gh_runner();
}

/// With no tracker the setting and the flags are inert: every issue is a
/// plain filesystem card, deleted outright, and nobody's gate applies.
#[test]
fn with_no_tracker_every_issue_stays_a_filesystem_card() {
    let _home = crate::test_lock::isolated_home();
    write_project("");
    let plain = add("Plain", Column::todo(), None, None);
    let flagged = add("Flagged", Column::todo(), None, Some(true));
    let lab = add("Lab", Column::todo(), Some("design-lab"), Some(false));
    for id in [&plain, &flagged, &lab] {
        assert!(on_disk(id), "{id} is a file");
        assert_eq!(get(id).home, shelbi_state::IssueHome::Local);
        assert_eq!(dispatch_gate(id), Ok(shelbi_state::ownership::Claim::NotNeeded));
    }
    assert!(!shelbi_state::new_issue_tracked(P, None));
    assert!(shelbi_state::workflow_move_candidates(P, "default", shelbi_state::HomeTarget::Tracker).is_err());
    ok(&lab, MutationKind::Prioritize { position: 0 });
    assert_eq!(column(&Column::todo()), [lab.clone(), plain.clone(), flagged.clone()]);
    assert_eq!(shelbi_state::load_task(P, &lab).unwrap().task.rank(), None, "no rank without a tracker");
    let out = ok(&flagged, MutationKind::Delete);
    assert!(out.contains("deleted"), "{out}");
    assert!(!on_disk(&flagged));
}

/// A board migrated to Linear before tracker-per-workflow left its source
/// files in `tasks/`; once `tasks/` became the local half, the old copies
/// came back as live local issues. The hub's heal pass archives them, and
/// keeps an issue a workflow deliberately keeps local.
#[test]
fn a_migrations_leftover_files_leave_the_board_and_zen() {
    let _home = crate::test_lock::isolated_home();
    shelbi_state::linear_store::clear_linear_caches_for_test();
    let sim = Sim::new();
    let _guard = sim.install();
    write_project("issue_tracker:\n  backend: linear\n  linear:\n    team: ENG\n");
    set_agent_rules(false, false);

    // The old file board, from September.
    for (id, status) in [("stale-todo", "todo"), ("stale-backlog", "backlog"), ("old-done", "done")] {
        let task: shelbi_core::Issue = yaml_serde::from_str(&format!(
            "id: {id}\ntitle: Old {id}\ncolumn: {status}\npriority: 0\n\
             created_at: 2026-09-01T00:00:00Z\nupdated_at: 2026-09-01T00:00:00Z\n"
        ))
        .unwrap();
        shelbi_state::create_task(P, &task, "Old body.").unwrap();
    }
    // Copied into Linear, where the open two have since been finished.
    let tracker = shelbi_state::raw_issue_store_for(P).unwrap();
    let from = shelbi_state::FileSystemStore::new(P);
    let plan = shelbi_state::plan_issue_migration(&from, tracker.as_ref()).unwrap();
    let mut on_created = |_: usize, _: usize, _: &shelbi_core::Issue| {};
    shelbi_state::apply_issue_migration(
        tracker.as_ref(),
        &plan,
        &mut shelbi_state::MigrationControls::silent(&mut on_created),
    )
    .unwrap();
    for id in ["stale-todo", "stale-backlog"] {
        tracker.move_status(id, &Column::done(), "user:cli").unwrap();
    }
    // A design-lab issue, deliberately local.
    let lab = add("Header glow", Column::backlog(), Some("design-lab"), None);

    // The bug: the old copies shadow their closed Linear issues.
    publish_index("ada");
    let board = ids(&read_board());
    assert!(board.contains(&"stale-todo".to_string()), "{board:?}");
    let eligible = crate::zen::mechanically_eligible(&project()).unwrap();
    assert!(eligible.contains(&"stale-backlog".to_string()), "{eligible:?}");

    // One heal pass, as the daemon runs it after a tick.
    let published = shelbi_state::read_board_index(P).unwrap().board;
    let mut verified = std::collections::HashSet::new();
    let archived =
        shelbi_state::heal_migrated_leftovers(P, tracker.as_ref(), &published, &mut verified, chrono::Utc::now())
            .unwrap()
            .expect("the leftovers are archived");
    assert_eq!(archived.ids, ["old-done", "stale-backlog", "stale-todo"]);
    assert!(archived.dir.join("stale-todo.md").exists());

    let board = ids(&read_board());
    assert!(!board.contains(&"stale-todo".to_string()) && !board.contains(&"stale-backlog".to_string()), "{board:?}");
    assert!(board.contains(&lab), "a deliberately local issue stays: {board:?}");
    let eligible = crate::zen::mechanically_eligible(&project()).unwrap();
    assert!(!eligible.contains(&"stale-backlog".to_string()), "{eligible:?}");
    assert!(eligible.contains(&lab), "{eligible:?}");
    assert_eq!(get("stale-todo").task.column, Column::done(), "the Linear copy answers for the id");
    assert!(verified.contains(&lab));
}

/// A result handed off on a tracked issue is posted to it as a comment; a
/// tracker outage keeps it pending (never blocking anything) until a retry
/// posts it, once. An untracked workflow's result stays on the hub.
#[test]
fn a_result_is_posted_to_a_tracked_issue_and_kept_local_for_an_untracked_one() {
    use crate::result_handoff::{post_result_comment, retry_pending_result_comments_at, save_handoff_result};
    use shelbi_state::results::pending_comments;
    use shelbi_state::tracker_sim::linear::Fault;

    let _home = crate::test_lock::isolated_home();
    shelbi_state::linear_store::clear_linear_caches_for_test();
    let sim = Sim::new();
    let _guard = sim.install();
    write_project("issue_tracker:\n  backend: linear\n  linear:\n    team: ENG\n");
    let tracked = add("Deploy", Column::todo(), None, None);
    let local = add("Sketch", Column::todo(), Some("design-lab"), None);
    let project = project();
    let result =
        shelbi_core::IssueResult::parse("---\noutcome: partial\n---\nDeployed to staging only.\n").unwrap();

    // Untracked: kept on the hub, nothing to post.
    let saved = save_handoff_result(&project, &get(&local), "dev", &result).unwrap();
    assert!(post_result_comment(&project, &local, "dev", saved.round, true));
    assert!(store().list_comments(&local).unwrap().is_empty());
    assert!(pending_comments(P).is_empty());

    // Tracked, during an outage: the handoff's own post fails and stays pending.
    sim.fault("CommentCreate", Fault::Timeout);
    let saved = save_handoff_result(&project, &get(&tracked), "dev", &result).unwrap();
    assert!(!post_result_comment(&project, &tracked, "dev", saved.round, true));
    assert_eq!(pending_comments(P), [(tracked.clone(), 1)]);
    let events = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
    assert!(
        events.lines().any(|l| l.contains(&format!(" result project={P} task={tracked} ")) && l.contains("status=comment-failed")),
        "{events}"
    );

    // The retry posts it, and only once.
    let later = chrono::Utc::now() + chrono::Duration::minutes(6);
    retry_pending_result_comments_at(&project, later);
    assert!(pending_comments(P).is_empty());
    let comments = store().list_comments(&tracked).unwrap();
    assert_eq!(comments.len(), 1, "{comments:?}");
    assert!(comments[0].body.starts_with("**Result** · partial · round 1\n\nDeployed to staging only."), "{}", comments[0].body);
    retry_pending_result_comments_at(&project, later);
    assert_eq!(store().list_comments(&tracked).unwrap().len(), 1);
}

/// A result too long for a comment is posted shortened, saying so; the saved
/// one is whole.
#[test]
fn a_result_too_long_for_a_comment_is_posted_shortened_and_saved_whole() {
    use crate::result_handoff::{post_result_comment, save_handoff_result};
    let _home = crate::test_lock::isolated_home();
    shelbi_state::linear_store::clear_linear_caches_for_test();
    let sim = Sim::new();
    let _guard = sim.install();
    write_project("issue_tracker:\n  backend: linear\n  linear:\n    team: ENG\n");
    let id = add("Audit", Column::todo(), None, None);
    let text = format!("Audited.\n\n{}", "One more finding.\n".repeat(10_000));
    let result = shelbi_core::IssueResult::parse(&text).unwrap();

    let saved = save_handoff_result(&project(), &get(&id), "dev", &result).unwrap();
    assert!(post_result_comment(&project(), &id, "dev", saved.round, true));
    let comments = store().list_comments(&id).unwrap();
    assert_eq!(comments.len(), 1);
    let body = &comments[0].body;
    assert!(body.starts_with("**Result** · succeeded · round 1\n\nAudited."));
    assert!(body.chars().count() < 65_536, "{}", body.chars().count());
    assert!(body.contains("Shortened"), "it says so");
    assert_eq!(shelbi_state::latest_result(P, &id).unwrap().unwrap().result.body, text.trim());
}

/// A comment the tracker never takes is tried less and less often, a set number
/// of times, and then given up on with an event.
#[test]
fn a_comment_that_keeps_failing_is_given_up_on_with_an_event() {
    use crate::result_handoff::{post_result_comment, retry_pending_result_comments_at, save_handoff_result};
    use shelbi_state::results::{pending_comments, MAX_COMMENT_TRIES};
    use shelbi_state::tracker_sim::linear::Fault;

    let _home = crate::test_lock::isolated_home();
    shelbi_state::linear_store::clear_linear_caches_for_test();
    let sim = Sim::new();
    let _guard = sim.install();
    write_project("issue_tracker:\n  backend: linear\n  linear:\n    team: ENG\n");
    let id = add("Deploy", Column::todo(), None, None);
    let project = project();
    let result = shelbi_core::IssueResult::parse("Deployed.\n").unwrap();
    for _ in 0..MAX_COMMENT_TRIES * 2 {
        sim.fault("CommentCreate", Fault::Timeout);
    }
    let tries = || sim.calls("CommentCreate").len();
    let events = |status: &str| {
        std::fs::read_to_string(shelbi_state::events_log_path().unwrap())
            .unwrap()
            .lines()
            .filter(|l| l.contains(&format!(" task={id} ")) && l.contains(&format!(" status={status} ")))
            .map(str::to_string)
            .collect::<Vec<_>>()
    };

    let saved = save_handoff_result(&project, &get(&id), "dev", &result).unwrap();
    assert!(!post_result_comment(&project, &id, "dev", saved.round, true));
    assert_eq!(tries(), 1);

    // The poller asks every five minutes, for a week.
    let start = chrono::Utc::now();
    let mut at = Vec::new();
    for tick in 1..=7 * 24 * 12 {
        let before = tries();
        let now = start + chrono::Duration::minutes(5 * tick + 1);
        retry_pending_result_comments_at(&project, now);
        if tries() > before {
            at.push(now);
        }
    }
    assert_eq!(tries(), MAX_COMMENT_TRIES as usize);
    let gaps: Vec<_> = at.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(gaps.windows(2).all(|g| g[1] > g[0]), "each wait is longer than the last: {gaps:?}");
    assert!(pending_comments(P).is_empty(), "nothing is left to try");
    let gave_up = events("comment-abandoned");
    assert_eq!(gave_up.len(), 1, "{gave_up:?}");
    assert!(gave_up[0].contains("round=1") && gave_up[0].contains("gave-up-after-10-tries"), "{gave_up:?}");
    assert_eq!(events("comment-failed").len(), 1, "one line when it starts failing");
    // The result itself is still there.
    assert_eq!(shelbi_state::latest_result(P, &id).unwrap().unwrap().result.body, "Deployed.");
}

/// An issue tracked on GitHub reaches Done with no commit behind it: its result
/// is posted as a comment, accepting it closes the GitHub issue, and it never has
/// a branch.
#[test]
fn a_result_issue_on_github_closes_with_its_result_and_no_branch() {
    use crate::result_handoff::{post_result_comment, save_handoff_result};
    let _home = crate::test_lock::isolated_home();
    let world: GhShared = Arc::new(Mutex::new(Default::default()));
    install_gh_world(world.clone());
    write_project("issue_tracker:\n  backend: github\n  github:\n    repo: owner/repo\n");
    let research = shelbi_core::scaffold::research_workflow_yaml().unwrap();
    std::fs::write(shelbi_state::workflows_dir(P).unwrap().join("research.yaml"), research).unwrap();
    let to = |status: &str| MutationKind::Move { to: status.into(), reason: None, skip_transition_actions: false };

    let id = add("When is the release?", Column::todo(), Some("research"), None);
    assert!(!get(&id).home.is_local(), "tracked on GitHub");
    ok(&id, to("in-progress"));
    let result = shelbi_core::IssueResult::parse("Tuesday.\n\nThe calendar says so.\n").unwrap();
    let saved = save_handoff_result(&project(), &get(&id), "dev", &result).unwrap();
    assert!(post_result_comment(&project(), &id, "dev", saved.round, true));
    ok(&id, to("review"));
    ok(&id, to("done"));

    let done = get(&id);
    assert_eq!((done.task.column, done.task.branch), (Column::done(), None));
    let comments = store().list_comments(&id).unwrap();
    assert_eq!(comments.len(), 1, "{comments:?}");
    assert!(comments[0].body.contains("Tuesday."), "{}", comments[0].body);
    let w = world.lock().unwrap();
    assert_eq!((w.issues.len(), &w.issues[0]["state"]), (1, &json!("closed")));
    assert!(w.unknown.is_empty(), "unhandled gh calls: {:#?}", w.unknown);
    drop(w);
    shelbi_state::clear_test_gh_runner();
}
