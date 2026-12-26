//! `shelbi job` from a worker on another machine (`remote-job-run-hub`), over
//! the two machines of [`two_machines`].

#![cfg(unix)]

mod two_machines;

use std::process::{Command, Stdio};

use two_machines::{ok, text, wait_for, Forward, Machines};

/// What the hub typed at the worker's session, once it has `what`.
fn told(m: &Machines, what: &str) -> String {
    wait_for(&format!("the worker to hear {what:?}"), || {
        std::fs::read_to_string(m.heard()).ok().filter(|t| t.contains(what))
    })
}

/// The devbox case: the worker's machine has no project of that name.
#[test]
fn a_job_a_remote_worker_starts_is_the_hubs() {
    is_the_hubs("none", Forward::Unix);
}

/// The same over a loopback port, as on a machine reached over Tailscale SSH.
#[test]
fn a_job_started_over_a_tcp_forward_is_the_hubs() {
    is_the_hubs("tcp", Forward::Tcp);
}

fn is_the_hubs(tag: &str, forward: Forward) {
    let m = Machines::new(tag, false).over(forward).with_daemon();
    let go = m.root.join("go");
    let script = format!("echo one; echo \"$JOB_E2E\"; while [ ! -e '{}' ]; do sleep 0.1; done; echo two; exit 3", go.display());
    let started = ok(&m
        .worker(&["job", "run", "--label", "far tests", "--estimate", "1s", "--", "sh", "-c", &script])
        .env("JOB_E2E", "from-the-worker")
        .output()
        .unwrap());
    assert!(started.contains("✓ job j1 started: far tests"), "{started}");
    assert!(started.contains("reports to: charlie"), "{started}");

    // While it runs: on the hub's list as the worker's, its output readable
    // there, and past its estimate the worker is told.
    let listed = ok(&m.on_hub(&["-p", "demo", "job", "list"]).output().unwrap());
    assert!(listed.contains("far tests") && listed.trim_end().ends_with("by charlie"), "{listed}");
    assert!(ok(&m.worker(&["job", "list"]).output().unwrap()).contains("by charlie"));
    wait_for("the output on the hub", || {
        let out = m.on_hub(&["-p", "demo", "job", "log", "j1"]).output().unwrap();
        (text(&out.stdout) == "one\nfrom-the-worker\n").then_some(())
    });
    told(&m, "Shelbi job j1 \"far tests\" is past its estimate");
    let revised = ok(&m.worker(&["job", "estimate", "j1", "45m"]).output().unwrap());
    assert!(revised.contains("✓ revised estimate for job j1: 45m"), "{revised}");

    // The worker follows it to its end.
    let follow = m.worker(&["job", "log", "j1", "-f"]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    std::fs::write(&go, "").unwrap();
    let followed = follow.wait_with_output().unwrap();
    assert_eq!(ok(&followed), "one\nfrom-the-worker\ntwo\n");
    assert!(text(&followed.stderr).contains("job j1 finished: failed, exit 3"), "{}", text(&followed.stderr));

    let done = m.finished("j1");
    assert_eq!((&done["status"], &done["exit_code"], &done["detail"]), (&"failed".into(), &3.into(), &"two".into()), "{done}");
    assert_eq!(done["started_by"]["workspace"], "charlie");
    told(&m, "Shelbi job j1 \"far tests\" finished: failed, exit 3");
    // Finished, it reads the same from either side.
    for mut log in [m.on_hub(&["-p", "demo", "job", "log", "j1", "-n", "1"]), m.worker(&["job", "log", "j1", "-n", "1"])] {
        assert_eq!(ok(&log.output().unwrap()), "two\n");
    }
    m.assert_far_kept_nothing();
}

/// The mac2 case: a project of the same name is registered on the worker's
/// machine. The result comes back to the worker's session as a prompt.
#[test]
fn a_project_registered_on_the_workers_machine_never_takes_the_job() {
    let m = Machines::new("same", true).with_daemon();
    ok(&m.worker(&["job", "run", "--label", "far build", "--", "sh", "-c", "echo built"]).output().unwrap());
    let done = m.finished("j1");
    assert_eq!((&done["status"], &done["detail"]), (&"ok".into(), &"built".into()), "{done}");
    m.assert_far_kept_nothing();
    told(&m, "Shelbi job j1 \"far build\" finished: ok, exit 0");
}

/// The session ends while its job runs. The job goes on and its result goes to
/// the hub's feed, while the session's identity is good for nothing more.
#[test]
fn a_job_outlives_its_session_and_reports_to_the_feed() {
    for (tag, forward) in [("over", Forward::Unix), ("overt", Forward::Tcp)] {
        let m = Machines::new(tag, false).over(forward).with_daemon();
        let go = m.root.join("go");
        let script = format!("while [ ! -e '{}' ]; do sleep 0.1; done; echo late", go.display());
        ok(&m.worker(&["job", "run", "--label", "far", "--", "sh", "-c", &script]).output().unwrap());
        m.end_agent();
        for args in [&["job", "list"][..], &["job", "cancel", "j1"], &["docs", "ls"]] {
            let out = m.worker(args).output().unwrap();
            let said = text(&out.stderr);
            assert!(!out.status.success() && said.contains("the hub no longer knows this session"), "{args:?}: {said}");
        }
        std::fs::write(&go, "").unwrap();
        let done = m.finished("j1");
        assert_eq!((&done["status"], &done["detail"]), (&"ok".into(), &"late".into()), "{done}");
        wait_for("the job line", || {
            m.events().lines().any(|l| l.contains("job id=j1 kind=command label=\"far\" status=ok exit=0")).then_some(())
        });
    }
}

#[test]
fn a_remote_worker_cancels_its_job_and_watches_its_own_pids() {
    let m = Machines::new("stop", false).with_daemon();
    // Canceled through the hub, the command stops where it runs.
    let pid_file = m.root.join("pid");
    let script = format!("echo $$ > '{}'; sleep 300", pid_file.display());
    ok(&m.worker(&["job", "run", "--", "sh", "-c", &script]).output().unwrap());
    let pid: i32 = wait_for("the command", || std::fs::read_to_string(&pid_file).ok()?.trim().parse().ok());
    let canceled = ok(&m.worker(&["job", "cancel", "j1"]).output().unwrap());
    assert!(canceled.contains("✓ canceled job j1"), "{canceled}");
    wait_for("the command to stop", || (unsafe { libc::kill(pid, 0) } != 0).then_some(()));
    assert_eq!(m.finished("j1")["status"], "canceled");

    // A watched pid is one of the worker's machine, so its runner watches it.
    let mut child = Command::new("sleep").arg("300").spawn().unwrap();
    let watched = ok(&m.worker(&["job", "watch", "--pid", &child.id().to_string(), "--label", "server"]).output().unwrap());
    assert!(watched.contains("✓ job j2 watching server"), "{watched}");
    assert_eq!(m.hub_jobs()[0]["status"], "running");
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(m.finished("j2")["status"], "exited");

    // What the hub refuses, the worker hears.
    let refused = m.worker(&["job", "cancel", "j9"]).output().unwrap();
    assert!(!refused.status.success() && text(&refused.stderr).contains("no job `j9`"), "{}", text(&refused.stderr));
    m.assert_far_kept_nothing();
}

/// A restarted daemon forwards its socket under another name, so the address
/// the runner was started with answers nobody.
#[test]
fn a_job_outlives_the_hub_daemon_that_took_it() {
    let mut m = Machines::new("move", false).with_daemon();
    let go = m.root.join("go");
    let script = format!("echo one; while [ ! -e '{}' ]; do sleep 0.1; done; echo two", go.display());
    ok(&m.worker(&["job", "run", "--", "sh", "-c", &script]).output().unwrap());
    m.stop_daemon();
    std::fs::write(&go, "").unwrap();
    m.start_daemon("l2.sock");
    let done = m.finished("j1");
    assert_eq!((&done["status"], &done["detail"]), (&"ok".into(), &"two".into()), "{done}");
    assert_eq!(ok(&m.on_hub(&["-p", "demo", "job", "log", "j1"]).output().unwrap()), "one\ntwo\n");
    let run = std::fs::read_dir(m.root.join("far/hub-jobs")).unwrap().next().unwrap().unwrap();
    let told = std::fs::read_to_string(run.path().join("hub")).unwrap();
    assert_eq!(told, format!("unix:{}", m.landing.display()), "the hub said where it is now");
}

#[test]
fn with_the_hub_out_of_reach_the_job_is_refused_not_filed_here() {
    let m = Machines::new("down", true);
    let ran = m.root.join("ran");
    let out = m.worker(&["job", "run", "--", "touch", ran.to_str().unwrap()]).output().unwrap();
    assert!(!out.status.success());
    let said = text(&out.stderr);
    assert!(said.contains("the hub can't be reached") && said.contains("run the command directly"), "{said}");
    assert!(!ran.exists());
    m.assert_far_kept_nothing();
}
