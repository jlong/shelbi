//! A remote project source answers exactly what the local one does.
//!
//! One fixture project in a temp Shelbi home is read twice: by this
//! machine's `LocalSource`, and by a `RemoteSource` whose every query crosses
//! an in-process relay (`serve_relay_with` over a socket pair) to the far
//! side's handler, `QueryAnswers`, which reads through its own `LocalSource`
//! on the same disk. Every `ProjectSource` query's answer must be equal.
//! No SSH, no daemon, nothing of the real `~/.shelbi` or the real hub.

use std::fmt::Debug;
use shelbi_core::platform::ipc::UnixStream;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use shelbi_app::settings::agents::fixture::Home;
use shelbi_app::source::remote::{ChannelLink, RemoteSource};
use shelbi_app::source::{ActivityWindow, ProjectKey, ProjectSource};
use shelbi_client::{QueryHandler, RelayChannel, RelayServices};
use shelbi_orchestrator::source::{LocalSource, QueryAnswers};

/// How long a wait lasts at most. Each ends as soon as what it waits for happens, so only
/// a stuck test gets there.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

const PROJECT: &str = "far-project";

/// This test binary's lock over `SHELBI_HOME` (one test, but the fixture
/// asks for a guard).
static ENV: Mutex<()> = Mutex::new(());

/// The project as both sources read it: the shared agents/workflows fixture
/// plus an error, a changelog entry, a keys.yaml with a section for the
/// project, and a few event-log lines.
fn fixture() -> Home {
    // The real hub's sockets must stay out of it: a read that probes the
    // daemon goes to the fixture home's own (absent) sockets instead.
    for var in ["SHELBI_HUB_SOCK", "SHELBI_CONTROL_SOCK", "SHELBI_HUB_ADDR"] {
        std::env::remove_var(var);
    }
    let lock = ENV.lock().unwrap_or_else(|p| p.into_inner());
    let home = Home::new("remote-source", PROJECT, lock);
    shelbi_state::append_error(PROJECT, "the board didn't refresh", Some("poller")).unwrap();
    shelbi_state::changelog::add_entry(
        PROJECT,
        shelbi_state::changelog::NewEntry {
            title: "Remote windows read over the relay".into(),
            date: shelbi_state::changelog::now(),
            author: "orchestrator".into(),
            issues: vec!["t-1".into()],
            prs: Vec::new(),
            urls: Vec::new(),
            description: "Shipped.".into(),
        },
    )
    .unwrap();
    std::fs::write(
        home.root.join("keys.yaml"),
        format!("defaults:\n  global:\n    zen_toggle: alt-z\nprojects:\n  {PROJECT}:\n    kanban:\n      nav_up: [alt-y]\n"),
    )
    .unwrap();
    std::fs::write(
        home.root.join("events.log"),
        format!(
            "2026-11-02T10:00:00Z project={PROJECT} workspace=alpha task=t-1 -> working\n\
             2026-11-02T10:05:00Z project={PROJECT} workspace=alpha task=t-1 -> awaiting_input\n\
             2026-11-02T10:06:00Z project=other workspace=beta note=elsewhere\n"
        ),
    )
    .unwrap();
    // A tailnet, as a stand-in for `tailscale` prints it.
    let status = concat!(env!("CARGO_MANIFEST_DIR"), "/../shelbi-state/tests/fixtures/tailnet/running.json");
    let cli = home.root.join("tailscale");
    shelbi_state::test_support::write_executable(&cli, format!("#!/bin/sh\ncat '{status}'\n"));
    std::fs::write(home.root.join("config.yaml"), format!("tools:\n  tailscale: {}\n", cli.display())).unwrap();
    home
}

/// Two of the project's commands: `j1` runs (its terminal gone), `j2` failed.
fn jobs() {
    use shelbi_state::awareness::{
        job_output_path, record_finished_jobs, update_awareness, Job, JobKind, JobPlace, JobRecord, JobStatus,
    };
    let now = chrono::Utc::now();
    let job = |id: &str| {
        let log = job_output_path(PROJECT, id).unwrap();
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::write(&log, format!("{id} printed this\n")).unwrap();
        Job {
            id: id.into(),
            kind: JobKind::Command,
            target: "make".into(),
            label: Some("build".into()),
            started_at: now,
            runner_pid: None,
            estimate: Some(std::time::Duration::from_secs(60)),
            next_alert_at: None,
            started_by: None,
            started_in: Some(JobPlace::Orchestrator),
            remote: None,
        }
    };
    update_awareness(PROJECT, |s| {
        s.jobs = vec![job("j1")];
        Ok(())
    })
    .unwrap();
    record_finished_jobs(PROJECT, vec![JobRecord::finished(&job("j2"), JobStatus::Failed, now)], now).unwrap();
}

/// Equal as the wire sees them (most answers have no `PartialEq`).
#[track_caller]
fn same<T: Serialize>(what: &str, local: T, remote: T) {
    let local = serde_json::to_value(&local).unwrap();
    let remote = serde_json::to_value(&remote).unwrap();
    assert_eq!(local, remote, "`{what}` answered differently over the relay");
}

/// Equal as `Debug` prints them, for the config models (no serde, no
/// `PartialEq`), whose `Debug` shows every field including the files they
/// were built from.
#[track_caller]
fn same_debug<T: Debug>(what: &str, local: T, remote: T) {
    assert_eq!(format!("{local:#?}"), format!("{remote:#?}"), "`{what}` built differently");
}

#[test]
fn every_query_answers_over_the_relay_what_the_local_source_does() {
    let home = fixture();
    let local = LocalSource::new(PROJECT);
    let remote = remote_for(PROJECT);
    assert_eq!(remote.key(), &ProjectKey::remote("devbox", PROJECT));

    // The fixture reads as a real project, so the comparisons below compare
    // something.
    assert!(local.project_exists());
    assert!(local.sidebar().is_some());
    assert!(local.workflow_config().is_ok());
    assert!(local.agents_config().is_ok());
    assert!(!local.errors().unwrap().is_empty());
    assert!(local.changelog(None).is_some_and(|c| !c.entries.is_empty()));

    // --- sidebar and project
    same("sidebar", local.sidebar(), remote.sidebar());
    same("config_skeleton", local.config_skeleton(), remote.config_skeleton());
    same("project_exists", local.project_exists(), remote.project_exists());
    same("project_summary", local.project_summary(), remote.project_summary());
    same("edit_targets", local.edit_targets(), remote.edit_targets());

    // --- board
    same("open_board", local.open_board(), remote.open_board());
    same("closed_page", local.closed_page(), remote.closed_page());
    same("more_closed", local.more_closed("cursor-1"), remote.more_closed("cursor-1"));
    same("search", local.search("remote", 1), remote.search("remote", 1));
    same("issue_state", local.issue_state("t-1"), remote.issue_state("t-1"));

    // --- activity and history (the remote source keeps its own title cache
    // far side, like the local one does here: both start cold)
    let staged = |source: &dyn ProjectSource| {
        let mut early: Vec<ActivityWindow> = Vec::new();
        let full = source.activity_window(50, &mut |read| early.push(read));
        (early, full)
    };
    assert!(!staged(&local).1.data.events.is_empty(), "the fixture's events read");
    same("activity_window", staged(&local), staged(&remote));
    same("activity_window (warm)", staged(&local), staged(&remote));
    same("changelog", local.changelog(None), remote.changelog(None));
    let stamp = local.changelog(None).unwrap().stamp;
    same("changelog (unchanged)", local.changelog(Some(&stamp)), remote.changelog(Some(&stamp)));
    same("errors", local.errors(), remote.errors());
    same("zen_state", local.zen_state(), remote.zen_state());

    // --- jobs: one running, one finished with its output kept
    jobs();
    let shelbi_app::jobs::JobsRead::Jobs { running, finished, .. } = local.jobs() else {
        panic!("the fixture's jobs read");
    };
    assert_eq!((running.len(), finished.len()), (1, 1));
    same("jobs", local.jobs(), remote.jobs());
    let rows = shelbi_app::jobs::JobsModel::from_read(remote.jobs());
    for row in rows.rows() {
        let shown = |load| match load {
            shelbi_app::jobs::SheetLoad::Saved(bytes) => String::from_utf8(bytes).unwrap(),
            _ => panic!("{} has saved output", row.id),
        };
        let (here, there) = (shown(local.open_job(row)), shown(remote.open_job(row)));
        assert!(here.contains(&format!("{} printed this", row.id)), "{here}");
        assert_eq!(here, there);
    }
    let older = remote_answering(PROJECT, older_than("jobs"));
    assert_eq!(older.jobs(), shelbi_app::jobs::JobsRead::Unavailable, "the screen says to update it");
    assert!(older.project_exists());

    // --- workspaces and machines
    same("workspace_details", local.workspace_details("alpha"), remote.workspace_details("alpha"));
    same("workspace_details (unknown)", local.workspace_details("nope"), remote.workspace_details("nope"));
    same("review_open_target", local.review_open_target("t-1"), remote.review_open_target("t-1"));
    same("review_slots", local.review_slots(), remote.review_slots());
    same("machines", local.machines(), remote.machines());
    {
        // The probe runs `ssh` from the project's machine. With no `ssh` on
        // the PATH it fails at once, the same way on both sides, and nothing
        // reaches a network or the real hub.
        let path = std::env::var_os("PATH");
        std::env::set_var("PATH", "/nonexistent");
        let answers = (local.machine_reachability("devbox-2"), remote.machine_reachability("devbox-2"));
        match path {
            Some(p) => std::env::set_var("PATH", p),
            None => std::env::remove_var("PATH"),
        }
        same("machine_reachability", answers.0, answers.1);

        // A machine Tailscale says is offline, as the far hub's file has it.
        let now = chrono::Utc::now();
        let file = serde_json::json!({
            "version": 1, "checked_at": now, "every_secs": 20, "backend": "running",
            "hosts": { "devbox-3": { "peer": "n3", "tailscale": "offline", "last_seen": now - chrono::TimeDelta::hours(2) } },
        });
        std::fs::write(home.root.join("tailnet.json"), file.to_string()).unwrap();
        let answers = (local.machine_reachability("devbox-3"), remote.machine_reachability("devbox-3"));
        assert!(matches!(answers.1, shelbi_core::Reachability::Unreachable { offline: Some(_), .. }), "{:?}", answers.1);
        same("machine_reachability (offline)", answers.0, answers.1);
    }
    // The file above is fresh and has no machines: without it, the stand-in
    // `tailscale` is read again.
    let _ = std::fs::remove_file(home.root.join("tailnet.json"));
    // (The stand-in is `#!/bin/sh`, which Windows can't start.)
    if cfg!(unix) {
        assert_eq!(local.tailnet_peers().len(), 3, "the fixture's tailnet reads");
    }
    same("tailnet_peers", local.tailnet_peers(), remote.tailnet_peers());
    // A far Shelbi from before the question has nothing to offer, and the
    // same link still answers everything else.
    let older = remote_answering(PROJECT, older_than("tailnet_peers"));
    assert!(older.tailnet_peers().is_empty());
    assert!(older.project_exists());

    // --- config
    same_debug("workflow_config", local.workflow_config(), remote.workflow_config());
    same("project_git", local.project_git(), remote.project_git());
    assert!(local.code_host().is_some(), "the fixture's code host reads");
    same("code_host", local.code_host(), remote.code_host());
    let older = remote_answering(PROJECT, older_than("code_host"));
    assert_eq!(older.code_host(), None);
    assert!(older.project_exists());
    same_debug("agents_config", local.agents_config(), remote.agents_config());
    same("workspaces_config", local.workspaces_config(), remote.workspaces_config());
    let (local_keys, remote_keys) = (local.project_keymap(), remote.project_keymap());
    assert_eq!(local_keys, remote_keys, "`project_keymap` merged differently");
    // The project's section applied (it differs from the keys without it),
    // and cleanly.
    assert!(local_keys.1.is_empty(), "{:?}", local_keys.1);
    assert_ne!(remote_keys.0, shelbi_state::keymap::load_keymaps(None).0);

    // A project the far machine doesn't have reads as nothing on both sides.
    let missing = LocalSource::new("not-registered");
    let channel_less = remote_for("not-registered");
    same("sidebar (missing)", missing.sidebar(), channel_less.sidebar());
    same("project_exists (missing)", missing.project_exists(), channel_less.project_exists());
    same("machines (missing)", missing.machines(), channel_less.machines());
    // Its history read fails, and the far side's reason crosses the relay
    // (the done column shows the failure rather than loading forever).
    let failed = missing.closed_page().unwrap_err();
    assert!(failed.contains("not-registered"), "{failed}");
    same("closed_page (missing)", missing.closed_page(), channel_less.closed_page());
}

/// A history the far machine couldn't refresh crosses the relay whole: its
/// cards, how old they are and why, and the user's Retry going the other way.
#[test]
fn an_old_history_crosses_the_relay() {
    let home = fixture();
    let project = "gh-project";
    let yaml = std::fs::read_to_string(home.root.join(format!("projects/{PROJECT}.yaml"))).unwrap();
    let yaml = yaml.replace(&format!("name: {PROJECT}"), &format!("name: {project}"));
    std::fs::write(
        home.root.join(format!("projects/{project}.yaml")),
        format!("{yaml}\nissue_tracker:\n  backend: github\n  github:\n    repo: owner/repo\n"),
    )
    .unwrap();
    std::fs::create_dir_all(home.root.join(format!("projects/{project}/tasks"))).unwrap();
    let workflows = |p: &str| home.root.join(format!("projects/{p}/workflows"));
    std::fs::create_dir_all(workflows(project)).unwrap();
    for file in std::fs::read_dir(workflows(PROJECT)).unwrap() {
        let file = file.unwrap();
        std::fs::copy(file.path(), workflows(project).join(file.file_name())).unwrap();
    }
    let at: chrono::DateTime<chrono::Utc> = "2026-11-02T10:00:00Z".parse().unwrap();
    let card = shelbi_state::IssueFile {
        task: serde_json::from_value(serde_json::json!({
            "id": "shipped", "title": "Ship it", "column": "done", "priority": 0,
            "created_at": at, "updated_at": at
        }))
        .unwrap(),
        body: String::new(),
        tracker_assignees: Vec::new(),
        home: shelbi_state::IssueHome::Tracker {
            backend: shelbi_core::IssueTrackerBackend::Github,
            identifier: None,
            url: None,
            rank: None,
        },
    };
    let mut history = shelbi_state::DoneHistory::from_page(&shelbi_state::ClosedPage {
        issues: vec![card],
        ..Default::default()
    })
    .from_tracker(Some(shelbi_state::github_board_repo("owner/repo")));
    history.fetched_at = (chrono::Utc::now() - chrono::Duration::minutes(27)).to_rfc3339();
    shelbi_state::write_done_history(project, &history).unwrap();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = calls.clone();
    shelbi_state::set_test_gh_runner(move |_| {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(shelbi_core::Error::Other("gh isn't installed".into()))
    });

    let remote = remote_for(project);
    let until = |what: &str, done: &dyn Fn(&shelbi_app::board::ClosedPage) -> bool| {
        let deadline = std::time::Instant::now() + TEST_WAIT;
        while std::time::Instant::now() < deadline {
            let page = remote.closed_page().unwrap();
            assert_eq!(page.issues.len(), 1, "the saved card is always there");
            if done(&page) {
                return page;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("{what}");
    };
    let settled = |page: &shelbi_app::board::ClosedPage| page.stale.as_ref().is_some_and(|s| !s.retrying);
    let page = until("the failed refresh never showed", &settled);
    let stale = page.stale.unwrap();
    assert!(stale.error.contains("gh isn't installed"), "{}", stale.error);
    assert_eq!(stale.age(chrono::Utc::now()), "27m");
    let before = calls.load(std::sync::atomic::Ordering::SeqCst);
    remote.closed_page().unwrap();
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), before, "left alone until it's due");
    remote.retry_closed_page().unwrap();
    until("the retry never settled", &settled);
    assert!(calls.load(std::sync::atomic::Ordering::SeqCst) > before, "Retry read the tracker again");
    shelbi_state::clear_test_gh_runner();
}

/// A remote source for `project` over an in-process relay answering with
/// the far side's real handler.
fn remote_for(project: &str) -> RemoteSource {
    remote_answering(project, QueryAnswers::default().handler())
}

/// The far side's handler as it was before it knew `query`: it can't read it.
fn older_than(query: &'static str) -> QueryHandler {
    let now = QueryAnswers::default().handler();
    Arc::new(move |payload: &[u8], reply: &mut dyn FnMut(Vec<u8>)| {
        let then = String::from_utf8_lossy(payload).replace(query, "not_known_yet");
        now(then.as_bytes(), reply)
    })
}

fn remote_answering(project: &str, query: QueryHandler) -> RemoteSource {
    let (near, far) = UnixStream::pair().unwrap();
    let far_read = far.try_clone().unwrap();
    let services = RelayServices {
        query: Some(query),
        ..RelayServices::default()
    };
    let root = std::env::temp_dir().join(format!("rs-{}-no-sessions", std::process::id()));
    std::thread::spawn(move || {
        let _ = shelbi_client::serve_relay_with(Box::new(far_read), Box::new(far), &root, services);
    });
    let near_read = near.try_clone().unwrap();
    let channel = RelayChannel::new(Box::new(near_read), Box::new(near)).unwrap();
    RemoteSource::new(project, Arc::new(ChannelLink::new("devbox", channel)))
}
