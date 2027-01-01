//! Records what this build answers a window on another machine, into
//! `crates/shelbi-app/recorded/window/current/`: its listing, and every query
//! with its answer. Each release keeps a copy under its version
//! (`scripts/release/record-remote-api.sh`), so the window a later desktop
//! opens is tested against every Shelbi still out there, and this Shelbi
//! against the windows of older ones.
//!
//! The first test fails when the recording's shape is out of date (a field or
//! a query came or went; values don't count). Record again with:
//!
//! ```sh
//! SHELBI_RECORD_REMOTE=1 cargo test -p shelbi-orchestrator --test remote_window_recorded
//! ```
//!
//! An older release's folder never changes: a change there means today's
//! window would read that release differently.

mod remote_window_support;
#[cfg(unix)]
#[path = "remote_window_support/jobs.rs"]
mod window_jobs;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Value};
use shelbi_app::launch::RemoteListing;
use shelbi_app::source::remote::{ChannelLink, RelayLink, RemoteSource};
use shelbi_app::source::wire::{Querier, Query};
use shelbi_app::source::ProjectSource;
use shelbi_client::{QueryHandler, RelayChannel, RelayServices};
use shelbi_core::platform::ipc::UnixStream;
use shelbi_orchestrator::source::QueryAnswers;

use remote_window_support::*;
#[cfg(unix)]
use window_jobs::jobs;

const AGAIN: &str = "SHELBI_RECORD_REMOTE=1 cargo test -p shelbi-orchestrator --test remote_window_recorded";

fn recorded() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../shelbi-app/recorded/window")
}

/// Every query a window asks. A new one goes here too:
/// [`every_query_is_recorded`] fails until it does.
fn queries() -> Vec<Query> {
    let project = || PROJECT.to_string();
    vec![
        Query::Sidebar { project: project() },
        Query::ConfigSkeleton { project: project() },
        Query::ProjectExists { project: project() },
        Query::ProjectSummary { project: project() },
        Query::EditTargets { project: project() },
        Query::OpenBoard { project: project() },
        Query::ClosedPage { project: project(), retry: false },
        Query::MoreClosed { project: project(), cursor: "cursor-1".into() },
        Query::Search { project: project(), text: "issue".into(), page: 1 },
        Query::IssueState { project: project(), id: "t-1".into() },
        Query::ActivityWindow { project: project(), window: 50 },
        Query::Changelog { project: project(), unless: None },
        Query::SearchCorpus { project: project() },
        Query::Errors { project: project() },
        Query::ZenState { project: project() },
        Query::WorkspaceDetails { project: project(), workspace: "alpha".into() },
        Query::ReviewOpenTarget { project: project(), task: "t-1".into() },
        Query::ReviewSlots { project: project() },
        Query::Machines { project: project() },
        Query::Jobs { project: project() },
        Query::JobOutput { project: project(), job: "j2".into() },
        Query::MachineReachability { project: project(), host: "devbox-3".into() },
        Query::TailnetPeers { project: project() },
        Query::WorkflowConfig { project: project() },
        Query::ProjectGit { project: project() },
        Query::CodeHost { project: project() },
        Query::AgentsConfig { project: project() },
        Query::WorkspacesConfig { project: project() },
        Query::ProjectKeymap { project: project() },
    ]
}

/// The answer (`{"Ok": ..}`), or its error, as the far side's
/// real handler sends it: the last reply to the request.
fn answer(handler: &QueryHandler, query: &Value) -> Value {
    let mut last = Value::Null;
    let request = serde_json::to_vec(&json!({ "id": 1, "query": query })).unwrap();
    handler(&request, &mut |reply| last = serde_json::from_slice(&reply).unwrap());
    last["result"].take()
}

/// `value` without what differs on each machine and each run (the fixture's
/// folder, and times), and with its files cut short.
#[cfg(unix)]
fn scrub(value: &mut Value, home: &str) {
    match value {
        Value::String(s) => {
            *s = s.replace(home, "/home/recorded/.shelbi");
            if chrono::DateTime::parse_from_rfc3339(s).is_ok() {
                *s = "2027-01-01T00:00:00Z".into();
            }
        }
        // A file's bytes: a few say as much as all of them.
        Value::Array(items) if items.iter().all(Value::is_number) => items.truncate(16),
        Value::Array(items) => items.iter_mut().for_each(|v| scrub(v, home)),
        Value::Object(fields) => fields.iter_mut().for_each(|(key, v)| match key.as_str() {
            // A file's modification time, as serde writes a `SystemTime`.
            "secs_since_epoch" => *v = 1_798_761_600.into(),
            "nanos_since_epoch" => *v = 0.into(),
            _ => scrub(v, home),
        }),
        _ => {}
    }
}

/// Every file of the recording, by name.
#[cfg(unix)]
fn record() -> BTreeMap<String, Value> {
    let home = fixture();
    board();
    jobs();
    // Tailscale's word on one machine, so nothing is reached over a network.
    let now = chrono::Utc::now();
    let tailnet = json!({
        "version": 1, "checked_at": now, "every_secs": 20, "backend": "running",
        "hosts": { "devbox-3": { "peer": "n3", "tailscale": "offline", "last_seen": now } },
    });
    std::fs::write(home.root.join("tailnet.json"), tailnet.to_string()).unwrap();

    let handler = QueryAnswers::default().handler();
    let mut out = BTreeMap::new();
    for query in queries() {
        let name = query.name();
        if name == "tailnet_peers" {
            // Without the file above the stand-in `tailscale` is read.
            std::fs::remove_file(home.root.join("tailnet.json")).unwrap();
        }
        let query = serde_json::to_value(&query).unwrap();
        let answer = answer(&handler, &query);
        out.insert(format!("query.{name}.json"), json!({ "query": query, "answer": answer }));
    }
    let mut listing = serde_json::to_value(RemoteListing::local().unwrap()).unwrap();
    listing["user"] = "recorded".into();
    listing["binary"] = "/home/recorded/.shelbi/bin/shelbi".into();
    out.insert("listing.json".into(), listing);
    let root = home.root.to_string_lossy().into_owned();
    for file in out.values_mut() {
        scrub(file, &root);
    }
    out
}

/// Two issues on the fixture's board, one of them done.
fn board() {
    for (id, status) in [("t-1", "review"), ("t-2", "done")] {
        let issue = serde_json::from_value(json!({
            "id": id, "title": format!("Far issue {id}"), "column": status, "priority": 0, "assigned_to": "alpha",
            "created_at": "2026-11-02T10:00:00Z", "updated_at": "2026-11-02T10:00:00Z",
        }))
        .unwrap();
        shelbi_state::save_task(PROJECT, &issue, "What it asks for.").unwrap();
    }
}

/// The paths `value` has, with the kind of value at each: what reading it
/// depends on. A list's entries share one path, so how many there are doesn't
/// count, and neither does a null (an absent value).
#[cfg(unix)]
fn shape(at: &str, value: &Value, out: &mut BTreeSet<String>) {
    match value {
        Value::Object(fields) => fields.iter().for_each(|(key, v)| shape(&format!("{at}.{key}"), v, out)),
        Value::Array(items) => items.iter().for_each(|v| shape(&format!("{at}[]"), v, out)),
        Value::Null => {}
        Value::Bool(_) => drop(out.insert(format!("{at}: bool"))),
        Value::Number(_) => drop(out.insert(format!("{at}: number"))),
        Value::String(_) => drop(out.insert(format!("{at}: text"))),
    }
}

fn read(dir: &std::path::Path) -> BTreeMap<String, Value> {
    std::fs::read_dir(dir)
        .unwrap_or_else(|_| panic!("no recording at {}: record it with `{AGAIN}`", dir.display()))
        .map(|entry| {
            let path = entry.unwrap().path();
            let text = std::fs::read_to_string(&path).unwrap();
            (path.file_name().unwrap().to_string_lossy().into_owned(), serde_json::from_str(&text).unwrap())
        })
        .collect()
}

// (The stand-in `tailscale` is a shell script, so Windows has other answers.)
#[cfg(unix)]
#[test]
fn the_recorded_answers_of_this_build_are_current() {
    let dir = recorded().join("current");
    let now = record();
    if std::env::var_os("SHELBI_RECORD_REMOTE").is_some() {
        if dir.exists() {
            std::fs::remove_dir_all(&dir).unwrap();
        }
        std::fs::create_dir_all(&dir).unwrap();
        for (name, value) in &now {
            std::fs::write(dir.join(name), serde_json::to_string_pretty(value).unwrap() + "\n").unwrap();
        }
        return;
    }
    let was = read(&dir);
    assert_eq!(
        was.keys().collect::<Vec<_>>(),
        now.keys().collect::<Vec<_>>(),
        "recorded/window/current is out of date: record it again with `{AGAIN}`"
    );
    for (name, value) in &now {
        let (mut before, mut after) = (BTreeSet::new(), BTreeSet::new());
        shape("$", &was[name], &mut before);
        shape("$", value, &mut after);
        assert_eq!(before, after, "recorded/window/current/{name} is out of date: record it again with `{AGAIN}`");
    }
}

/// Every release's folder, by version.
fn releases() -> Vec<(String, BTreeMap<String, Value>)> {
    let mut all: Vec<_> = std::fs::read_dir(recorded())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), read(&p)))
        .collect();
    all.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(all.len() > 1, "the previous release's answers are kept");
    all
}

/// A link to a far side that answers `query`.
fn link(query: QueryHandler) -> Arc<ChannelLink> {
    let (near, far) = UnixStream::pair().unwrap();
    let far_read = far.try_clone().unwrap();
    let services = RelayServices { query: Some(query), ..RelayServices::default() };
    let root = std::env::temp_dir().join(format!("rw-{}-no-sessions", std::process::id()));
    std::thread::spawn(move || {
        let _ = shelbi_client::serve_relay_with(Box::new(far_read), Box::new(far), &root, services);
    });
    let near_read = near.try_clone().unwrap();
    Arc::new(ChannelLink::new("devbox", RelayChannel::new(Box::new(near_read), Box::new(near)).unwrap()))
}

/// A far side that answers as `release` recorded.
fn replaying(release: &BTreeMap<String, Value>) -> Arc<ChannelLink> {
    let files: Vec<Value> = release.iter().filter(|(n, _)| n.starts_with("query.")).map(|(_, v)| v.clone()).collect();
    link(Arc::new(move |payload: &[u8], reply: &mut dyn FnMut(Vec<u8>)| {
        let request: Value = serde_json::from_slice(payload).unwrap();
        let asked = &request["query"]["query"];
        let result = files.iter().find(|f| f["query"]["query"] == *asked).map_or_else(
            || json!({ "Err": { "error": "unsupported", "message": "not recorded" } }),
            |f| f["answer"].clone(),
        );
        reply(serde_json::to_vec(&json!({ "id": request["id"], "result": result })).unwrap());
    }))
}

/// Today's window reads every release's answers whole: each decodes to what
/// it said (`replay::lost`), and the settings files build with today's loader.
#[test]
fn every_releases_answers_read_in_the_current_window() {
    for (release, files) in releases() {
        let link = replaying(&files);
        let mut querier = Querier::new(link.open_query().unwrap());
        for (name, file) in files.iter().filter(|(n, _)| n.starts_with("query.")) {
            let query: Query = serde_json::from_value(file["query"].clone())
                .unwrap_or_else(|e| panic!("{release}: {name}: today's window can't ask it: {e}"));
            let was = file["answer"].get("Ok").unwrap_or_else(|| panic!("{release}: {name} recorded an error"));
            let read = querier.ask(query).unwrap_or_else(|e| panic!("{release}: {name}: {e:?}"));
            if let Some(lost) = shelbi_remote_api::replay::lost(was, &serde_json::to_value(&read).unwrap()) {
                panic!("{release}: {name}: today's window loses {lost}");
            }
        }
        let source = RemoteSource::new(PROJECT, link);
        source.workflow_config().unwrap_or_else(|e| panic!("{release}: workflows: {e}"));
        source.agents_config().unwrap_or_else(|e| panic!("{release}: agents: {e}"));
        assert!(source.project_keymap().1.is_empty(), "{release}: keys");
        assert!(source.sidebar().is_some(), "{release}: sidebar");
    }
}

/// The other way around: this Shelbi answers everything an older release's
/// window asks.
#[test]
fn every_releases_questions_are_answered_by_the_current_hub() {
    let home = fixture();
    board();
    // No `ssh` and no network: that question fails at once, which is an answer.
    let path = std::env::var_os("PATH");
    std::env::set_var("PATH", "/nonexistent");
    let handler = QueryAnswers::default().handler();
    let mut refused = Vec::new();
    for (release, files) in releases() {
        for (name, file) in files.iter().filter(|(n, _)| n.starts_with("query.")) {
            let answer = answer(&handler, &file["query"]);
            if answer["Err"]["error"] == "unsupported" {
                refused.push(format!("{release}: {name}: {answer}"));
            }
        }
    }
    match path {
        Some(p) => std::env::set_var("PATH", p),
        None => std::env::remove_var("PATH"),
    }
    drop(home);
    assert!(refused.is_empty(), "{refused:#?}");
}

/// How each release's projects open today: in full from the first that lists
/// its features, and in the terminal view before it.
#[test]
fn every_releases_listing_says_how_its_projects_open() {
    for (release, files) in releases() {
        let listing: RemoteListing = serde_json::from_value(files["listing.json"].clone()).unwrap();
        let decision = listing.window_decision("devbox");
        if files["listing.json"].get("features").is_some() {
            assert!(decision.is_native(), "{release}: {decision:?}");
        } else {
            let notice = decision.notice("devbox").unwrap_or_default();
            assert!(!decision.is_native() && notice.contains("Update Shelbi on devbox"), "{release}: {notice}");
        }
    }
}

#[test]
fn every_query_is_recorded() {
    let asked: BTreeSet<&str> = queries().iter().map(Query::name).collect();
    // Serde names every query when it's asked for one there isn't.
    let refused = serde_json::from_value::<Query>(json!({ "query": "none such" })).unwrap_err().to_string();
    let known: BTreeSet<&str> = refused.split('`').skip(1).step_by(2).filter(|name| *name != "none such").collect();
    assert_eq!(asked, known, "a query is missing from `queries()`");
}
