//! What the hub answers a request on its forwarded socket, by whose session it
//! comes from (`hub-request-identity`). Over the two machines of
//! [`two_machines`], each case through a forwarded Unix socket and through a
//! forwarded TCP port.

#![cfg(unix)]

mod two_machines;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use shelbi_state::hub_link::HubAddr;

use two_machines::{exists, ok, text, wait_for, Forward, Machines, LOGIN_SHELL};

const WAIT: Duration = Duration::from_secs(30);

/// What a session started before an update, or an older `shelbi`, is told.
const WHO: &str = "the hub can't tell which session this request comes from";

/// The two machines over each forward, set up by `prepare` before the daemon
/// starts.
fn each(tag: &str, prepare: impl Fn(&mut Machines), test: impl Fn(&Machines)) {
    for (end, forward) in [("u", Forward::Unix), ("t", Forward::Tcp)] {
        let mut m = Machines::new(&format!("{tag}{end}"), false).over(forward);
        prepare(&mut m);
        test(&m.with_daemon());
    }
}

fn docs(m: &Machines, mut head: Value, call: Value) -> Value {
    let body = call.to_string();
    head["verb"] = "docs".into();
    head["bytes"] = body.len().into();
    m.addr().ask_with_body(&head, body.as_bytes(), WAIT).unwrap()
}

fn job(addr: &HubAddr, mut frame: Value, request: Value) -> Value {
    frame["verb"] = "job".into();
    frame["job"] = request;
    addr.ask(&frame, WAIT).unwrap()
}

fn refused(answer: &Value, why: &str) {
    let said = answer["error"].as_str().or(answer["failure"]["message"].as_str()).unwrap_or_default();
    assert!(answer["ok"] == false && said.contains(why), "{answer}");
}

fn list() -> Value {
    json!({"op": "list", "all": true})
}

/// A second project on the hub, on the same machine.
fn add_other(m: &mut Machines) {
    let yaml = std::fs::read_to_string(m.root.join("hub/projects/demo.yaml")).unwrap();
    std::fs::write(m.root.join("hub/projects/other.yaml"), yaml.replace("name: demo", "name: other")).unwrap();
    std::fs::create_dir_all(m.root.join("hub/projects/other")).unwrap();
}

#[test]
fn a_request_without_a_valid_identity_is_refused() {
    let nothing = |_: &mut Machines| {};
    each("anon", nothing, |m| {
        // As an older `shelbi` asks, naming itself.
        let from = json!({"project": "demo", "workspace": "charlie"});
        for from in [json!(null), from] {
            refused(&job(&m.addr(), json!({"project": "demo", "from": from}), list()), WHO);
            let add = json!({"op": "add", "kind": "pr", "target": "1", "starter": {"workspace": "charlie", "task": "t1"}});
            refused(&job(&m.addr(), json!({"project": "demo", "from": from}), add), WHO);
        }
        for call in [json!("block"), json!({"ask": "Status"})] {
            refused(&docs(m, json!({"project": "demo"}), call.clone()), WHO);
            let made_up = format!("shelbi-id-{}", "0".repeat(64));
            refused(&docs(m, json!({"project": "demo", "identity": made_up}), call), "the hub no longer knows this session");
        }
        // A long document is taken whole before its refusal is heard.
        let long = json!({"ask": {"Write": {"path": "a.md", "content": "x".repeat(4_000_000)}}});
        refused(&docs(m, json!({"project": "demo"}), long), WHO);

        // The commands say so too, and nothing was run or filed.
        let ran = m.root.join("ran");
        for args in [&["docs", "ls"][..], &["job", "run", "--", "touch", ran.to_str().unwrap()]] {
            let out = m.worker(args).env_remove("SHELBI_HUB_IDENTITY").output().unwrap();
            let said = text(&out.stderr);
            assert!(!out.status.success() && said.contains(WHO), "{args:?}: {said}");
            assert!(said.contains("shelbi machine setup") && said.contains("shelbi issue resume"), "{args:?}: {said}");
        }
        assert!(!ran.exists());
        assert_eq!(m.hub_jobs(), Vec::<Value>::new());
    });
}

#[test]
fn a_session_acts_for_itself_whatever_its_request_says() {
    each("self", add_other, |m| {
        let id = &m.identity;
        for project in ["other", "nope"] {
            let why = format!("this session belongs to project `demo`, so it can't use the jobs of `{project}`");
            for request in [list(), json!({"op": "cancel", "id": "j1"}), json!({"op": "log", "id": "j1"})] {
                refused(&job(&m.addr(), json!({"project": project, "identity": id}), request), &why);
            }
            refused(&docs(m, json!({"project": project, "identity": id}), json!({"ask": "Status"})), "belongs to project `demo`");
        }

        // The hub knows whom a job reports to.
        let frame = json!({"project": "demo", "identity": id, "from": {"project": "other", "workspace": "alpha"}});
        let starter = json!({"workspace": "alpha", "agent": "review", "task": "t9"});
        let add = json!({"op": "add", "kind": "pr", "target": "1", "starter": starter});
        let added = job(&m.addr(), frame.clone(), add);
        assert_eq!(added["job"]["started_by"], json!({"workspace": "charlie", "agent": "developer", "task": "t1"}), "{added}");
        assert!(added["identity"].is_null(), "nothing runs there to report: {added}");
        assert_eq!(job(&m.addr(), frame, list())["jobs"].as_array().unwrap().len(), 1);

        // What is settled on the hub.
        let mine = || json!({"project": "demo", "identity": id});
        let block = json!({"set-block": {"source": "branch", "branch": "docs/elsewhere"}});
        for call in [block, json!({"ask": "Init"})] {
            refused(&docs(m, mine(), call), "can't set up the project's docs");
        }
        refused(&docs(m, mine(), json!("launch-desktop")), "can't start the desktop app");
        assert!(!std::fs::read_to_string(m.root.join("hub/projects/demo.yaml")).unwrap().contains("elsewhere"));
        assert!(!m.root.join("hub/projects/other/awareness.json").exists());
    });
}

#[test]
fn a_runner_reports_on_its_own_job_only() {
    each("run", |_| {}, |m| {
        let start = || {
            let add = json!({"op": "add", "kind": "command", "target": "make", "key": "mine"});
            job(&m.addr(), json!({"project": "demo", "identity": m.identity}), add)
        };
        let (one, two) = (start(), start());
        assert_ne!(one["identity"], two["identity"]);
        let key = &two["job"]["remote"]["key"];
        assert!(key != "mine" && *key != one["job"]["remote"]["key"], "the hub names a job's runner: {two}");

        // Without the job's identity, knowing its key is not enough.
        let ended = json!({"exit_code": 0, "ago_ms": 0});
        let report = json!({"op": "report", "id": "j2", "key": key, "offset": 0, "data": "x\n", "ended": ended});
        refused(&job(&m.addr(), json!({"project": "demo"}), report.clone()), "which job this report is about");
        let session = json!({"project": "demo", "identity": m.identity});
        refused(&job(&m.addr(), session, report.clone()), "the hub doesn't know this job");
        // And a job's identity is no session's.
        refused(&job(&m.addr(), json!({"project": "demo", "identity": one["identity"]}), list()), "no longer knows this session");

        // One runner that names the other's job reports on its own.
        let done = job(&m.addr(), json!({"project": "demo", "identity": one["identity"]}), report);
        assert_eq!(done["done"], true, "{done}");
        assert_eq!(m.finished("j1")["detail"], "x");
        assert_eq!(m.hub_jobs().iter().find(|j| j["id"] == "j2").unwrap()["status"], "running");
    });
}

/// A connection as a client that isn't `shelbi` may use one.
trait Wire: Read + Write + Send {}
impl<T: Read + Write + Send> Wire for T {}

fn connect(m: &Machines) -> Box<dyn Wire> {
    let addr = m.addr();
    match addr.as_str().strip_prefix("tcp:") {
        Some(at) => {
            let s = TcpStream::connect(at).unwrap();
            s.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
            Box::new(s)
        }
        None => {
            let s = UnixStream::connect(addr.as_str().strip_prefix("unix:").unwrap()).unwrap();
            s.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
            Box::new(s)
        }
    }
}

#[test]
fn a_request_that_never_ends_loses_its_connection() {
    let short = |m: &mut Machines| m.daemon_env.push(("SHELBI_HUB_READ_WITHIN_MS", "1500".into()));
    each("slow", short, |m| {
        let head = |id: &str| json!({"verb": "docs", "project": "demo", "identity": id, "bytes": 1_000_000}).to_string() + "\n";
        // Nothing at all, a line without an end, and a document without one,
        // from a session and from nobody.
        for (what, start) in [("silence", String::new()), ("line", "{".into()), ("call", head(&m.identity)), ("refused", head(""))] {
            let mut wire = connect(m);
            wire.write_all(start.as_bytes()).unwrap();
            let began = Instant::now();
            loop {
                // It trickles, so no single read is slow.
                let gone = what != "silence" && wire.write_all(b" ").is_err();
                let closed = match wire.read(&mut [0; 64]) {
                    Ok(n) => n == 0,
                    Err(e) => !matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut),
                };
                if gone || closed {
                    break;
                }
                assert!(began.elapsed() < WAIT, "{what}: still connected");
            }
            assert!(began.elapsed() > Duration::from_millis(500), "{what}: closed before its time");
        }
        // Others are answered as ever.
        assert_eq!(job(&m.addr(), json!({"identity": m.identity}), list())["ok"], true);
    });
}

/// Every file under `dir` but the sockets, that has `what` in it.
fn holding(dir: &Path, what: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().map(|e| e.unwrap()) {
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            found.extend(holding(&entry.path(), what));
        } else if kind.is_file() && text(&std::fs::read(entry.path()).unwrap_or_default()).contains(what) {
            found.push(entry.path());
        }
    }
    found
}

fn assert_private(file: &Path) {
    let mode = std::fs::metadata(file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "{}", file.display());
}

/// From a real dispatch: a session gets its identity in its environment alone,
/// and the next one on its workspace gets another.
#[test]
fn a_launched_session_has_an_identity_nobody_else_sees() {
    let mut m = Machines::new("launch", false);
    let told = m.root.join("told");
    let agent = format!(
        "#!/bin/sh\necho \"$SHELBI_HUB_IDENTITY\" > '{told}.tmp'\nps -axww -o command >> '{told}.ps'\n\
         mv '{told}.tmp' '{told}'\nexec sleep 600\n",
        told = told.display()
    );
    m.dispatchable(
        "agent",
        &agent,
        "workspaces:\n  - { name: charlie, machine: box }\n  - { name: alice, machine: hub }\n",
    );
    shelbi_state::test_support::write_executable(m.root.join("bin/login-shell"), LOGIN_SHELL);
    m.start_daemon("l1.sock");
    let launch = |args: &[&str]| {
        let _ = std::fs::remove_file(&told);
        ok(&m.on_hub(&["-p", "demo", "issue"]).args(args).output().unwrap());
        wait_for("the worker", || exists(&told));
        std::fs::read_to_string(&told).unwrap().trim().to_string()
    };
    let ask = |id: &str| job(&m.addr(), json!({"project": "demo", "identity": id}), list());

    ok(&m.on_hub(&["-p", "demo", "issue", "add", "Try it", "--id", "t1", "--status", "todo"]).output().unwrap());
    let first = launch(&["start", "t1", "--workspace", "charlie"]);
    assert_eq!(first.len(), "shelbi-id-".len() + 64, "{first:?}");
    let answer = ask(&first);
    assert!(answer["ok"] == true && answer["local"].is_null(), "{answer}");
    refused(&ask(&m.identity), "no longer knows this session");

    let second = launch(&["resume", "t1"]);
    assert_ne!(first, second);
    assert_eq!(ask(&second)["ok"], true);
    refused(&ask(&first), "no longer knows this session");

    // One on the hub's own machine has its own, and its records at hand.
    ok(&m.on_hub(&["-p", "demo", "issue", "add", "Here", "--id", "t2", "--status", "todo"]).output().unwrap());
    let here = launch(&["start", "t2", "--workspace", "alice"]);
    assert_eq!(ask(&here)["local"], true);

    // A frame the hub can't take is logged without it.
    let odd = json!({"verb": "job", "identity": second, "until": 5}).to_string() + "\n";
    let mut wire = connect(&m);
    wire.write_all(odd.as_bytes()).unwrap();
    let log = m.root.join("daemon.log");
    wait_for("the rejection in the log", || {
        std::fs::read_to_string(&log).ok().filter(|l| l.contains("rejected message") && l.contains("shelbi-id-…"))
    });

    let store = m.root.join("hub/session-identities.json");
    for id in [&first, &second, &here] {
        // `told` is the stand-in's own note of the last.
        let mut found = holding(&m.root, id);
        found.retain(|f| *f != store && *f != told);
        assert_eq!(found, Vec::<PathBuf>::new());
    }
    assert_private(&store);
}

#[test]
fn a_runners_record_is_private_to_the_user() {
    let m = Machines::new("mode", false).with_daemon();
    ok(&m.worker(&["job", "run", "--", "sleep", "60"]).output().unwrap());
    let run = std::fs::read_dir(m.root.join("far/hub-jobs")).unwrap().next().unwrap().unwrap().path().join("run.json");
    let spec: Value = serde_json::from_slice(&std::fs::read(&run).unwrap()).unwrap();
    assert_private(&run);
    let id = spec["identity"].as_str().expect("the job's identity");
    assert!(id != m.identity);
    let jobs = ok(&m.worker(&["job", "list", "--json"]).output().unwrap());
    assert!(!jobs.contains(id), "{jobs}");
    ok(&m.worker(&["job", "cancel", "j1"]).output().unwrap());
}
