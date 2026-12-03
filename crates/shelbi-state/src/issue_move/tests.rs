//! Moving issues between the two homes of a tracker project, over the
//! Linear simulator (`linear_store::tests::Sim`) and a stateful `gh` stub
//! driving a real `GitHubStore`.

use serde_json::json;
use shelbi_core::{Column, IssueTrackerBackend, LinearConnection};

use super::*;
use crate::issue_store::{IssueStore, NewIssue};
use crate::linear_client::test_home;
use crate::linear_store::tests::{Fault, Sim};
use crate::LinearStore;

struct LinearEnv {
    _home: test_home::Home,
    sim: Sim,
}

fn linear_env() -> LinearEnv {
    let home = test_home::fresh();
    std::fs::create_dir_all(home.path.join("projects/p/tasks")).unwrap();
    LinearEnv { _home: home, sim: Sim::new() }
}

impl LinearEnv {
    fn store(&self) -> SplitStore {
        let linear = LinearStore::with_client("p", LinearConnection::for_team("ENG"), self.sim.client());
        SplitStore::new("p", Box::new(linear))
    }

    /// The simulator's issues carrying Shelbi id `id` in their attachment.
    fn tracker_copies(&self, id: &str) -> Vec<serde_json::Value> {
        self.sim
            .w()
            .issues
            .iter()
            .filter(|i| {
                i["attachments"]["nodes"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|att| att["url"].as_str().is_some_and(|u| u.ends_with(&format!("/{id}")))))
            })
            .cloned()
            .collect()
    }
}

fn local_spec(id: &str, column: Column) -> NewIssue {
    let mut spec = NewIssue::new(id, format!("Title {id}"), column, format!("Body of {id}."));
    spec.tracked = Some(false);
    spec.branch = Some(format!("jlong/{id}"));
    spec.workflow = Some("task".into());
    spec.params.insert("task".into(), yaml_serde::Value::String("parent".into()));
    spec
}

fn on_disk(id: &str) -> bool {
    crate::task_path("p", id).unwrap().exists()
}

fn comments_dir(id: &str) -> std::path::PathBuf {
    crate::project_dir("p").unwrap().join("comments").join(id)
}

fn mv(store: &SplitStore, id: &str, to: HomeTarget) -> Result<MovedHome> {
    move_issue_home_in("p", store, IssueTrackerBackend::Linear, id, to)
}

#[test]
fn a_round_trip_local_linear_local_keeps_id_branch_comments_and_status() {
    let env = linear_env();
    let store = env.store();
    store.add(local_spec("lab", Column::todo())).unwrap();
    store.add_comment("lab", "first thought").unwrap();
    store.add_comment("lab", "second thought").unwrap();

    // Local to Linear: created there, the local copy gone.
    let done = mv(&store, "lab", HomeTarget::Tracker).unwrap();
    assert_eq!(done.to, HomeTarget::Tracker);
    assert!(!done.reopened);
    assert_eq!(done.comments, 2);
    assert!(done.warnings.is_empty(), "{:?}", done.warnings);
    assert!(done.identifier.as_deref().is_some_and(|i| i.starts_with("ENG-")), "{:?}", done.identifier);
    assert!(!on_disk("lab"), "the local file is removed");
    assert!(!comments_dir("lab").exists(), "and its comments");
    let tf = store.get("lab").unwrap().expect("in Linear now");
    assert!(!tf.home.is_local());
    assert_eq!(tf.task.id, "lab");
    assert_eq!(tf.task.branch.as_deref(), Some("jlong/lab"));
    assert_eq!(tf.task.column, Column::todo());
    assert_eq!(tf.task.workflow.as_deref(), Some("task"));
    assert_eq!(tf.task.param_str("task"), Some("parent"));
    assert_eq!(tf.task.rank(), None, "the merged rank stays behind");
    let comments = store.list_comments("lab").unwrap();
    assert_eq!(comments.len(), 2);
    assert!(comments[0].body.ends_with("first thought") && comments[0].body.starts_with("> Migrated comment"));
    assert_eq!(env.tracker_copies("lab").len(), 1);

    // A comment made in Linear meanwhile comes back too.
    store.add_comment("lab", "from linear").unwrap();

    // Linear to local: written locally, canceled and hidden in Linear.
    let back = mv(&store, "lab", HomeTarget::Local).unwrap();
    assert_eq!(back.to, HomeTarget::Local);
    assert_eq!(back.comments, 3);
    assert!(back.warnings.is_empty(), "{:?}", back.warnings);
    assert!(on_disk("lab"));
    let tf = crate::load_task("p", "lab").unwrap();
    assert_eq!(tf.task.branch.as_deref(), Some("jlong/lab"));
    assert_eq!(tf.task.column, Column::todo());
    assert_eq!(tf.task.param_str("task"), Some("parent"));
    assert_eq!(tf.task.param_str(ISSUE_MOVED_KEY), None, "never on the local issue");
    assert_eq!(tf.body.trim_end(), "Body of lab.");
    let local_comments = store.list_comments("lab").unwrap();
    assert_eq!(local_comments.len(), 3);
    assert!(local_comments[0].body.contains("first thought"));
    assert!(local_comments[2].body.ends_with("from linear"));

    let copies = env.tracker_copies("lab");
    assert_eq!(copies.len(), 1, "no second Linear issue");
    let linear = &copies[0];
    assert_eq!(linear["state"]["type"], "canceled", "canceled in Linear");
    let meta = &linear["attachments"]["nodes"][0]["metadata"]["shelbi"];
    assert_eq!(meta["moved"], "local", "stamped: {meta}");
    let uuid = linear["id"].as_str().unwrap().to_string();
    let said = env.sim.w().comments.get(&uuid).cloned().unwrap_or_default();
    assert!(
        said.iter().any(|c| c["body"].as_str().is_some_and(|b| b.starts_with("Moved to a local Shelbi board by ada."))),
        "the move is said in Linear: {said:?}"
    );

    // The canceled copy never shows beside the local one.
    let got = store.get("lab").unwrap().unwrap();
    assert!(got.home.is_local());
    let all = store.list().unwrap();
    let labs: Vec<&IssueFile> = all.iter().filter(|tf| tf.task.id == "lab").collect();
    assert_eq!(labs.len(), 1);
    assert!(labs[0].home.is_local());
    assert!(store.list_closed().unwrap().iter().all(|tf| tf.task.id != "lab"), "not in history either");

    // Even with the local issue gone, the hidden copy stays off the board.
    let tracker_view = store.tracker().get("lab").unwrap().unwrap();
    assert!(crate::split_store::moved_away(&tracker_view));

    // Back to Linear: the same issue reopens, with the new local comment.
    store.add_comment("lab", "made locally").unwrap();
    let again = mv(&store, "lab", HomeTarget::Tracker).unwrap();
    assert!(again.reopened);
    assert_eq!(again.comments, 1, "only the comment made since it was made local");
    assert_eq!(env.tracker_copies("lab").len(), 1);
    let tf = store.get("lab").unwrap().unwrap();
    assert!(!tf.home.is_local());
    assert_eq!(tf.task.column, Column::todo());
    assert_eq!(tf.task.param_str(ISSUE_MOVED_KEY), None, "the stamp is cleared");
    assert_eq!(tf.task.param_str("moved_comments"), None);
    assert!(!crate::split_store::moved_away(&tf));
    assert!(!on_disk("lab"));
    assert_eq!(env.tracker_copies("lab")[0]["id"].as_str(), Some(uuid.as_str()), "the same Linear issue");
}

#[test]
fn a_linear_issue_made_local_keeps_its_native_id() {
    let env = linear_env();
    env.sim.seed("Made in Linear", "state-backlog", 1.0, json!({}));
    let store = env.store();
    let done = mv(&store, "eng-1", HomeTarget::Local).unwrap();
    assert_eq!(done.identifier.as_deref(), Some("ENG-1"));
    let tf = crate::load_task("p", "eng-1").unwrap();
    assert_eq!(tf.task.title, "Made in Linear");
    assert_eq!(tf.task.column, Column::backlog());
    assert!(tf.task.rank().is_some(), "ranked in the merged column");
    assert!(store.get("eng-1").unwrap().unwrap().home.is_local());
    assert_eq!(env.sim.issue("uuid-1")["state"]["type"], "canceled");
}

#[test]
fn a_failed_tracker_create_leaves_the_local_issue_in_place() {
    let env = linear_env();
    let store = env.store();
    store.add(local_spec("keep", Column::todo())).unwrap();
    store.add_comment("keep", "note").unwrap();
    env.sim.fault("IssueCreate", Fault::Timeout);
    env.sim.fault("IssueCreate", Fault::Timeout);
    let err = mv(&store, "keep", HomeTarget::Tracker).unwrap_err();
    assert!(!err.to_string().is_empty());
    assert!(on_disk("keep"), "the local file stays");
    assert_eq!(store.list_comments("keep").unwrap().len(), 1, "with its comments");
    assert!(env.sim.w().issues.is_empty(), "nothing in Linear");
    assert!(store.get("keep").unwrap().unwrap().home.is_local());
}

#[test]
fn a_failed_cancel_takes_the_local_copy_back_out() {
    let env = linear_env();
    env.sim.seed("Linear one", "state-todo", 1.0, json!({}));
    let store = env.store();
    // The cancel is an IssueUpdate; fail every attempt.
    for _ in 0..4 {
        env.sim.fault("IssueUpdate", Fault::Timeout);
    }
    let err = mv(&store, "eng-1", HomeTarget::Local).unwrap_err();
    assert!(err.to_string().contains("nothing moved"), "{err}");
    assert!(!on_disk("eng-1"), "the local copy was taken back out");
    assert!(!comments_dir("eng-1").exists());
    assert!(!store.get("eng-1").unwrap().unwrap().home.is_local());
}

#[test]
fn an_active_issue_refuses_to_move() {
    let env = linear_env();
    let store = env.store();
    store.add(local_spec("busy", Column::in_progress())).unwrap();
    store
        .set_fields("busy", IssueFields { assigned_to: Some(Some("alpha".into())), ..Default::default() })
        .unwrap();
    let err = mv(&store, "busy", HomeTarget::Tracker).unwrap_err().to_string();
    assert!(err.contains("Stop alpha first"), "{err}");
    assert!(on_disk("busy"));
    assert!(env.sim.w().issues.is_empty());

    // An issue already there, or closed, doesn't move either.
    store.add(local_spec("here", Column::todo())).unwrap();
    assert!(mv(&store, "here", HomeTarget::Local).unwrap_err().to_string().contains("already on Shelbi's board"));
    store.add(local_spec("shipped", Column::done())).unwrap();
    assert!(mv(&store, "shipped", HomeTarget::Tracker).unwrap_err().to_string().contains("only open issues move"));
}

#[test]
fn the_workflow_note_names_where_the_issue_stays() {
    let tracker = IssueHome::Tracker {
        backend: IssueTrackerBackend::Linear,
        identifier: Some("ENG-482".into()),
        url: None,
        rank: None,
    };
    assert_eq!(
        workflow_home_note("ENG-482", &tracker, false, IssueTrackerBackend::Linear).as_deref(),
        Some("ENG-482 stays in Linear. Make it local from its menu.")
    );
    assert_eq!(workflow_home_note("ENG-482", &tracker, true, IssueTrackerBackend::Linear), None);
    assert_eq!(
        workflow_home_note("lab", &IssueHome::Local, true, IssueTrackerBackend::Github).as_deref(),
        Some("lab stays on Shelbi's board. Move it to GitHub from its menu.")
    );
    assert_eq!(workflow_home_note("lab", &IssueHome::Local, true, IssueTrackerBackend::FileSystem), None);
}

#[test]
fn the_move_comments_name_the_viewer() {
    assert_eq!(moved_local_comment(Some("ada")), "Moved to a local Shelbi board by ada.");
    assert_eq!(moved_local_comment(None), "Moved to a local Shelbi board.");
    assert_eq!(moved_back_comment(Some(" ")), "Moved back from a local Shelbi board.");
}

// --- a GitHub project --------------------------------------------------------------

/// A stateful `gh` stub: a repository's issues and comments in memory, the
/// REST calls `GitHubStore` makes applied to them, and its GraphQL id search
/// answered from the same table.
#[derive(Default)]
struct GhWorld {
    issues: Vec<serde_json::Value>,
    comments: std::collections::BTreeMap<i64, Vec<serde_json::Value>>,
    clock: i64,
    unknown: Vec<String>,
}

impl GhWorld {
    fn tick(&mut self) -> String {
        self.clock += 1;
        format!("2026-08-01T00:00:{:02}Z", self.clock)
    }

    fn issue_mut(&mut self, n: i64) -> Option<&mut serde_json::Value> {
        self.issues.iter_mut().find(|i| i["number"] == n)
    }

    fn by_label(&self, label: &str) -> Option<&serde_json::Value> {
        self.issues
            .iter()
            .find(|i| i["labels"].as_array().is_some_and(|l| l.iter().any(|x| x["name"] == label)))
    }
}

type Shared = std::sync::Arc<std::sync::Mutex<GhWorld>>;

fn fields(args: &[&str]) -> Vec<(String, String)> {
    args.windows(2)
        .filter(|w| w[0] == "-f" || w[0] == "-F")
        .filter_map(|w| w[1].split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
        .collect()
}

fn gh_world_store(world: Shared) -> crate::github_store::GitHubStore {
    use crate::github_store::tests::rest_to_graphql;
    crate::github_store::GitHubStore::with_runner("owner/repo", move |args| {
        let joined = args.join(" ");
        let mut w = world.lock().unwrap();
        if args == ["api", "user", "--jq", ".login"] {
            return Ok("ada\n".into());
        }
        if args.contains(&"graphql") {
            let hit = w
                .issues
                .iter()
                .find(|i| {
                    i["labels"].as_array().is_some_and(|l| {
                        l.iter().any(|x| x["name"].as_str().is_some_and(|n| n.starts_with("shelbi:id/") && joined.contains(&format!("label:\"{n}\""))))
                    }) || joined.contains(&format!("number={}", i["number"]))
                })
                .map(|i| i.to_string())
                .unwrap_or_default();
            return Ok(rest_to_graphql(args, &hit));
        }
        let method = args
            .iter()
            .position(|a| *a == "-X")
            .and_then(|i| args.get(i + 1))
            .copied()
            .unwrap_or("GET");
        let path = args.iter().find(|a| a.starts_with("repos/owner/repo")).copied().unwrap_or("");
        let route = path.split('?').next().unwrap_or("");
        let segs: Vec<&str> = route.split('/').collect();
        let number = segs.get(4).and_then(|s| s.parse::<i64>().ok());
        let f = fields(args);
        let at = w.tick();
        match (method, segs.get(3).copied(), number, segs.get(5).copied()) {
            ("POST", Some("labels"), _, _) => Ok("{}".into()),
            ("GET", Some("labels"), _, _) => Ok(String::new()),
            ("POST", Some("issues"), None, _) => {
                let n = w.issues.len() as i64 + 1;
                let mut labels = Vec::new();
                let (mut title, mut body) = (String::new(), String::new());
                for (k, v) in &f {
                    match k.as_str() {
                        "title" => title = v.clone(),
                        "body" => body = v.clone(),
                        "labels[]" => labels.push(json!({ "name": v })),
                        _ => {}
                    }
                }
                let issue = json!({
                    "number": n, "title": title, "body": body, "state": "open", "labels": labels,
                    "assignees": [{ "login": "ada" }], "html_url": format!("https://github.com/owner/repo/issues/{n}"),
                    "created_at": at, "updated_at": at,
                });
                w.issues.push(issue.clone());
                Ok(issue.to_string())
            }
            ("PATCH", Some("issues"), Some(n), None) => {
                let issue = w.issue_mut(n).expect("patched issue exists");
                let labels: Vec<serde_json::Value> =
                    f.iter().filter(|(k, _)| k == "labels[]").map(|(_, v)| json!({ "name": v })).collect();
                if !labels.is_empty() {
                    issue["labels"] = json!(labels);
                }
                for (k, v) in &f {
                    match k.as_str() {
                        "state" | "state_reason" | "title" | "body" => issue[k.as_str()] = json!(v),
                        _ => {}
                    }
                }
                if issue["state"] == "open" {
                    issue["state_reason"] = json!(null);
                }
                issue["updated_at"] = json!(at);
                Ok(issue.to_string())
            }
            ("POST", Some("issues"), Some(n), Some("comments")) => {
                let id = w.comments.values().map(Vec::len).sum::<usize>() as i64 + 100;
                let body = f.iter().find(|(k, _)| k == "body").map(|(_, v)| v.clone()).unwrap_or_default();
                let c = json!({ "id": id, "body": body, "created_at": at, "user": { "login": "ada" } });
                w.comments.entry(n).or_default().push(c.clone());
                Ok(c.to_string())
            }
            ("GET", Some("issues"), Some(n), Some("comments")) => Ok(w
                .comments
                .get(&n)
                .map(|cs| cs.iter().map(|c| c.to_string()).collect::<Vec<_>>().join("\n"))
                .unwrap_or_default()),
            ("GET", Some("issues"), Some(n), None) => {
                Ok(w.issues.iter().find(|i| i["number"] == n).map(|i| i.to_string()).unwrap_or_default())
            }
            ("GET", Some("issues"), None, _) => {
                if let Some(label) = args.iter().find_map(|a| a.strip_prefix("labels=")) {
                    return Ok(w.by_label(label).map(|i| i.to_string()).unwrap_or_default());
                }
                let state = if joined.contains("state=closed") {
                    Some("closed")
                } else if joined.contains("state=all") {
                    None
                } else {
                    Some("open")
                };
                Ok(w.issues
                    .iter()
                    .filter(|i| state.is_none_or(|s| i["state"] == s))
                    .map(|i| i.to_string())
                    .collect::<Vec<_>>()
                    .join("\n"))
            }
            _ => {
                w.unknown.push(joined);
                Ok(String::new())
            }
        }
    })
}

#[test]
fn a_round_trip_local_github_local_keeps_id_branch_comments_and_status() {
    let _home = crate::github_store::tests::HomeGuard::new("move-home-gh");
    let home = std::path::PathBuf::from(std::env::var("SHELBI_HOME").unwrap());
    std::fs::create_dir_all(home.join("projects/test-project/tasks")).unwrap();
    let world: Shared = Default::default();
    let store = SplitStore::new("test-project", Box::new(gh_world_store(world.clone())));
    let p = "test-project";
    let gh = |id: &str, to| move_issue_home_in(p, &store, IssueTrackerBackend::Github, id, to);

    let mut spec = local_spec("lab", Column::todo());
    spec.tracked = Some(false);
    store.add(spec).unwrap();
    store.add_comment("lab", "first thought").unwrap();

    let done = gh("lab", HomeTarget::Tracker).unwrap();
    assert_eq!(done.identifier.as_deref(), Some("#1"), "{done:?}");
    assert!(!crate::task_path(p, "lab").unwrap().exists());
    let tf = store.get("lab").unwrap().expect("on GitHub now");
    assert!(!tf.home.is_local());
    assert_eq!(tf.task.branch.as_deref(), Some("jlong/lab"));
    assert_eq!(tf.task.column, Column::todo());
    assert_eq!(store.list_comments("lab").unwrap().len(), 1);

    let back = gh("lab", HomeTarget::Local).unwrap();
    assert_eq!(back.comments, 1);
    let local = crate::load_task(p, "lab").unwrap();
    assert_eq!(local.task.branch.as_deref(), Some("jlong/lab"));
    assert_eq!(local.task.column, Column::todo());
    assert_eq!(store.list_comments("lab").unwrap().len(), 1);
    {
        let w = world.lock().unwrap();
        assert_eq!(w.issues.len(), 1, "one GitHub issue");
        assert_eq!(w.issues[0]["state"], "closed");
        assert_eq!(w.issues[0]["state_reason"], "not_planned", "closed as not planned");
        assert!(w.issues[0]["body"].as_str().unwrap().contains("moved: local"), "{}", w.issues[0]["body"]);
        assert!(w.comments[&1].iter().any(|c| c["body"].as_str().unwrap().starts_with("Moved to a local Shelbi board by ada.")));
        assert!(w.unknown.is_empty(), "unhandled gh calls: {:?}", w.unknown);
    }
    let labs: Vec<IssueFile> = store.list().unwrap().into_iter().filter(|tf| tf.task.id == "lab").collect();
    assert_eq!(labs.len(), 1);
    assert!(labs[0].home.is_local(), "the closed copy is hidden");
}
