use super::*;
use shelbi_state::awareness::{JobStatus, NewJob};

const P: &str = "demo";

fn home() -> crate::test_lock::IsolatedHome {
    let home = crate::test_lock::isolated_home();
    let projects = shelbi_state::project_dir(P).unwrap();
    std::fs::create_dir_all(&projects).unwrap();
    std::fs::write(
        projects.parent().unwrap().join("demo.yaml"),
        "repo: /tmp/p\nmachines:\n  - { name: far, kind: ssh, host: far.example, work_dir: /w }\n\
         workspaces:\n  - { name: charlie, machine: far }\n\
         orchestrator:\n  runner: claude\nagent_runners:\n  claude:\n    command: claude\n",
    )
    .unwrap();
    home
}

fn add(kind: JobKind) -> String {
    let remote = JobRemote { host: "far.example".into(), key: "k1".into() };
    let starter = JobStarter { workspace: "charlie".into(), agent: None, task: Some("t1".into()) };
    let new = NewJob { kind, target: "make".into(), started_by: Some(starter), ..NewJob::default() };
    awareness::add_job_at(P, new, Some(remote)).unwrap().id
}

fn exit(code: i32) -> Ended {
    Ended { exit_code: Some(code), signal: None, error: None, ago_ms: 0 }
}

fn report(id: &str, offset: u64, data: &str, ended: Option<&Ended>) -> Receipt {
    accept_report(P, id, "k1", offset, data, ended).unwrap()
}

#[test]
fn output_survives_the_wire_byte_for_byte() {
    let bytes: Vec<u8> = (0..=255).collect();
    let text = serde_json::to_string(&encode(&bytes)).unwrap();
    assert_eq!(decode(&serde_json::from_str::<String>(&text).unwrap()).unwrap(), bytes);
    assert!(decode("€").is_err());
}

#[test]
fn a_chunk_fits_a_frame_however_its_text_quotes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("log");
    for byte in [b'x', b'\n', 0x01, 0xff] {
        let bytes = vec![byte; 2 * CHUNK];
        std::fs::write(&path, &bytes).unwrap();
        let (mut from, mut got) = (0, Vec::new());
        loop {
            let (text, last) = next_chunk(&path, from).unwrap();
            let request = JobRequest::Report { id: "j1".into(), key: "k1".into(), offset: from, data: text.clone(), ended: None };
            assert!(frame(P, None, &request).to_string().len() < 64 * 1024, "{byte:#x}");
            let chunk = decode(&text).unwrap();
            from += chunk.len() as u64;
            got.extend(chunk);
            if last {
                break;
            }
        }
        assert_eq!(got, bytes);
    }
    assert_eq!(next_chunk(&dir.path().join("none"), 0).unwrap(), (String::new(), true));
}

#[test]
fn a_lost_or_repeated_report_is_put_right_by_the_next() {
    let _home = home();
    let id = add(JobKind::Command);
    assert_eq!(report(&id, 0, "one\n", None), Receipt { gone: false, size: 4, done: false });
    // Its answer was lost, so it comes again: the hub says where it is.
    assert_eq!(report(&id, 0, "one\n", None).size, 4);
    // One from past the hub's copy, with the result: not taken until the gap
    // is filled.
    assert_eq!(report(&id, 8, "", Some(&exit(0))), Receipt { gone: false, size: 4, done: false });
    assert!(awareness::read_job_result(P, &id).unwrap().is_none());
    assert_eq!(report(&id, 4, "two\n", Some(&exit(3))), Receipt { gone: false, size: 8, done: true });

    let log = awareness::job_output_path(P, &id).unwrap();
    assert_eq!(std::fs::read_to_string(log).unwrap(), "one\ntwo\n");
    let result = awareness::read_job_result(P, &id).unwrap().unwrap();
    assert_eq!((result.exit_code, result.tail), (Some(3), vec!["one".to_string(), "two".to_string()]));
    // Handed over again after its answer was lost: the runner is done.
    assert!(report(&id, 8, "", Some(&exit(3))).gone);
}

#[test]
fn a_report_is_matched_on_its_key_and_a_canceled_job_is_gone() {
    let _home = home();
    let id = add(JobKind::Command);
    // Another hub's job of the same id, or this hub's from before a reset.
    assert!(accept_report(P, &id, "k2", 0, "x", None).unwrap().gone);
    assert!(accept_report("nope", &id, "k1", 0, "x", None).unwrap().gone);
    crate::awareness::cancel_job(P, &id).unwrap().unwrap();
    assert!(report(&id, 0, "x", None).gone);
    assert_eq!(awareness::find_job_record(P, &id).unwrap().unwrap().status, JobStatus::Canceled);
}

#[test]
fn the_end_is_told_by_its_age_and_never_precedes_the_start() {
    let _home = home();
    let id = add(JobKind::Pid);
    let late = Ended { exit_code: None, signal: None, error: None, ago_ms: 3_600_000 };
    assert!(report(&id, 0, "", Some(&late)).done);
    let started = awareness::read_awareness(P).unwrap().jobs[0].started_at;
    assert_eq!(awareness::read_job_result(P, &id).unwrap().unwrap().finished_at, started);
    assert!(!awareness::job_output_path(P, &id).unwrap().exists(), "a watch has no output");
}

#[test]
fn a_worker_waits_on_its_remote_job() {
    let _home = home();
    add(JobKind::Command);
    assert!(shelbi_state::read_turn_end_wake(P, "charlie", Some("t1"), Utc::now()).job_pending);
}

#[test]
fn a_runners_directory_and_session_are_no_projects_own() {
    let _home = home();
    let spec = RunSpec {
        hub: "unix:/tmp/h.sock".into(),
        project: P.into(),
        id: "j4".into(),
        key: "1f0c9a3e".into(),
        work: Work::Pid(1),
    };
    assert!(spec.dir().unwrap().ends_with("hub-jobs/j4-1f0c9a3e"));
    let session = session_name(P, &spec.local_id());
    assert_eq!(session, "demo/job/j4-1f0c9a3e");
    assert!(awareness::is_job_session(&session));
    assert!(RunSpec { id: "../j4".into(), ..spec }.dir().is_err());
    assert_ne!(new_key().unwrap(), new_key().unwrap());
}
