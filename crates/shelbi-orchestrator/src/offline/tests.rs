use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use shelbi_core::Column;
use shelbi_proto::control::MutationKind;
use shelbi_session::SpawnSpec;
use shelbi_ssh::failure::ConnectionFailure;
use shelbi_state::test_support::{tailscale_offline, write_tailnet_file};

use super::*;
use crate::mutate::{apply, MutateError, RecordingSink};
use crate::remote_session::{set_test_seam, RelayHandle, RemoteSsh};

/// A machine that answers SSH or doesn't, and counts every time it's reached.
struct Machine {
    /// What `ssh` printed as it failed; `None` for a machine that answers.
    down: Option<&'static str>,
    /// Why the shared connection isn't open.
    not_ready: Option<ConnectionFailure>,
    tries: AtomicUsize,
    others: AtomicUsize,
}

impl Machine {
    fn install(down: Option<&'static str>) -> Arc<Machine> {
        Machine::install_with(down, None)
    }

    fn install_with(down: Option<&'static str>, not_ready: Option<ConnectionFailure>) -> Arc<Machine> {
        let machine = Arc::new(Machine { down, not_ready, tries: AtomicUsize::new(0), others: AtomicUsize::new(0) });
        set_test_seam(Some(machine.clone()));
        machine
    }

    fn tries(&self) -> usize {
        self.tries.load(Ordering::SeqCst)
    }

    /// Everything else that needed SSH.
    fn others(&self) -> usize {
        self.others.load(Ordering::SeqCst)
    }
}

impl RemoteSsh for Machine {
    fn launch(&self, _: &Host, _: &str, _: &SpawnSpec) -> Result<()> {
        self.others.fetch_add(1, Ordering::SeqCst);
        Err(Error::Other("no launches here".into()))
    }

    fn open_relay(&self, _: &Host, _: &str) -> std::result::Result<RelayHandle, ConnectionFailure> {
        self.others.fetch_add(1, Ordering::SeqCst);
        Err(classify_failure(Some(1), "no relay here"))
    }

    fn answers(&self, _: &Host) -> std::result::Result<(), ConnectionFailure> {
        self.tries.fetch_add(1, Ordering::SeqCst);
        self.down.map_or(Ok(()), |said| Err(classify_failure(Some(255), said)))
    }

    fn ready(&self, _: &Host) -> std::result::Result<(), ConnectionFailure> {
        self.not_ready.clone().map_or(Ok(()), Err)
    }
}

/// Project `s`: a local repo with one commit, the workspace `delta` on the SSH
/// machine `devbox`, and `fix-login` in todo. `delta`'s runner isn't declared,
/// so a start that gets as far as the launch fails there.
struct Fixture {
    repo: tempfile::TempDir,
    home: PathBuf,
    _home: crate::test_lock::IsolatedHome,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        set_test_seam(None);
    }
}

// `board_seam_gate` reads one file at a time, so it has to be told.
#[cfg(test)]
impl Fixture {
    fn new() -> Fixture {
        let isolated = crate::test_lock::isolated_home();
        let home = PathBuf::from(std::env::var_os("SHELBI_HOME").unwrap());
        let repo = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| assert!(run_git(repo.path(), args).0, "git {args:?}");
        git(&["init", "-q", "-b", "main", "."]);
        let who = ["-c", "user.email=t@example.com", "-c", "user.name=T"];
        git(&[&who[..], &["commit", "-q", "--allow-empty", "-m", "init"]].concat());
        std::fs::create_dir_all(shelbi_state::projects_dir().unwrap()).unwrap();
        let repo_path = repo.path().display();
        let yaml = format!(
            "name: s\nrepo: {repo_path}\ndefault_branch: main\n\
             orchestrator:\n  runner: claude\n\
             agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
             machines:\n  - {{ name: hub, kind: local, work_dir: {repo_path} }}\n\
             \x20 - {{ name: devbox, kind: ssh, host: devbox, work_dir: /nowhere }}\n\
             workspaces:\n  - {{ name: delta, machine: devbox, runner: no-such-runner }}\n",
        );
        std::fs::write(shelbi_state::projects_dir().unwrap().join("s.yaml"), yaml).unwrap();
        // The first read of a project writes these, whoever makes it.
        shelbi_state::scaffold_project_statuses("s").unwrap();
        shelbi_state::scaffold_project_workflow("s").unwrap();
        let now = chrono::Utc::now();
        let issue = shelbi_core::Issue {
            id: "fix-login".into(),
            title: "Fix login".into(),
            column: Column::todo(),
            priority: 0,
            assigned_to: None,
            workflow: None,
            branch: None,
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: now,
            updated_at: now,
            params: Default::default(),
        };
        shelbi_state::save_task("s", &issue, "body").unwrap();
        Fixture { repo, home, _home: isolated }
    }

    fn tailscale_says(&self, known: serde_json::Value) {
        write_tailnet_file(&self.home, 1, "devbox", known);
    }

    fn start(&self, reason: Option<&str>) -> (std::result::Result<(), MutateError>, Vec<String>) {
        let kind = MutationKind::Start {
            workspace: Some("delta".into()),
            branch: None,
            reason: reason.map(Into::into),
            force: false,
            take: false,
        };
        let mut sink = RecordingSink::default();
        let out = apply("s", "fix-login", &kind, &mut sink, &mut || Ok(()));
        (out.map(|_| ()), sink.lines.into_iter().map(|(_, line)| line).collect())
    }

    /// Everything a refused start must leave alone: the issue, the events log,
    /// the repo's branches and worktrees, and what else the home holds.
    fn everything(&self) -> Vec<(PathBuf, String)> {
        let mut files = Vec::new();
        collect(&self.home, &mut files);
        // Read locks and the file the answer is noted in say nothing about the board.
        files.retain(|(path, _)| path.extension().is_none_or(|e| e != "lock") && !path.ends_with("tailnet.json"));
        for args in [&["for-each-ref"][..], &["worktree", "list"][..]] {
            files.push((args.concat().into(), run_git(self.repo.path(), args).1));
        }
        files.sort();
        files
    }
}

fn run_git(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = std::process::Command::new("git").current_dir(dir).args(args).output().unwrap();
    (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned())
}

fn collect(dir: &Path, into: &mut Vec<(PathBuf, String)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect(&path, into);
        } else {
            into.push((path.clone(), String::from_utf8_lossy(&std::fs::read(&path).unwrap_or_default()).into_owned()));
        }
    }
}

const REFUSED: &str = "ssh: connect to host devbox port 22: Operation timed out";

#[test]
fn an_automatic_dispatch_refuses_at_once() {
    let fixture = Fixture::new();
    fixture.tailscale_says(tailscale_offline(120));
    let machine = Machine::install(Some(REFUSED));
    let before = fixture.everything();
    for reason in ["zen: next ready issue", "orchestrator:zen-dispatch category=1"] {
        let (out, said) = fixture.start(Some(reason));
        assert_eq!(
            out.unwrap_err().to_string(),
            "devbox is offline (Tailscale last saw it 2h ago), so delta can't start fix-login. \
             Nothing was changed. Pick another workspace, or start it when devbox is back."
        );
        assert!(said.is_empty(), "{said:?}");
    }
    assert_eq!((machine.tries(), machine.others()), (0, 0), "no SSH at all");
    assert_eq!(fixture.everything(), before);

    // Every other way Shelbi starts something ends in this call.
    let project = shelbi_state::load_project("s").unwrap();
    let checkout = crate::branch::Checkout::Branch("fix-login".into());
    let spec = |started_by| crate::workspace::StartSpec {
        project: &project,
        workspace: &project.workspaces[0],
        checkout: &checkout,
        task_id: "fix-login",
        task_body: "body",
        agent: None,
        launch_override: None,
        fresh_dispatch: false,
        started_by,
    };
    let refused = crate::workspace::start_workspace_on_task(spec(StartedBy::Shelbi));
    assert!(matches!(refused, Err(Error::MachineOffline(_))), "{:?}", refused.err());
    assert_eq!((machine.tries(), machine.others()), (0, 0));
    assert_eq!(fixture.everything(), before);
    let users = crate::workspace::start_workspace_on_task(spec(StartedBy::User));
    assert!(!matches!(users, Err(Error::MachineOffline(_))), "a user's start was settled before this");
}

#[test]
fn a_users_dispatch_tries_once() {
    // It answers, whatever Tailscale says: the start goes ahead.
    let fixture = Fixture::new();
    fixture.tailscale_says(tailscale_offline(120));
    let machine = Machine::install(None);
    let (out, said) = fixture.start(Some("orchestrator:auto-dispatch workspace=delta"));
    assert!(!matches!(&out, Err(MutateError::Backend(e)) if e.contains("Nothing was changed")), "{out:?}");
    assert_eq!(said[0], "devbox looks offline (Tailscale last saw it 2h ago). Trying it anyway…");
    assert_eq!(machine.tries(), 1);
    // The answer was noted, so nobody asks again, not even a start by Shelbi.
    let (_, said) = fixture.start(None);
    assert!(!said.iter().any(|line| line.contains("looks offline")), "{said:?}");
    assert_eq!(machine.tries(), 1);
    let project = shelbi_state::load_project("s").unwrap();
    refuse_if_not_ready(&project, &project.workspaces[0], "fix-login").unwrap();
    drop(fixture);

    // It doesn't: one attempt, then the refusal.
    let fixture = Fixture::new();
    fixture.tailscale_says(tailscale_offline(120));
    let machine = Machine::install(Some(REFUSED));
    let (out, said) = fixture.start(None);
    assert_eq!(
        out.unwrap_err().to_string(),
        "devbox didn't answer, so delta can't start fix-login. Nothing was changed. \
         Pick another workspace, or start it when devbox is back."
    );
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!((machine.tries(), machine.others()), (1, 0));

    // A machine that refused the sign-in did answer.
    Machine::install(Some("me@devbox: Permission denied (publickey)."));
    let error = fixture.start(None).0.unwrap_err().to_string();
    assert!(error.starts_with("devbox answered, but SSH couldn't sign in ("), "{error}");
}

#[test]
fn a_refused_dispatch_changes_nothing() {
    let fixture = Fixture::new();
    let machine = Machine::install(Some(REFUSED));
    let known = [
        tailscale_offline(120),
        serde_json::json!({ "tailscale": "offline" }),
        serde_json::json!({ "tailscale": "offline", "expired": true }),
    ];
    for known in known {
        fixture.tailscale_says(known);
        let before = fixture.everything();
        for reason in [None, Some("zen: go")] {
            let error = fixture.start(reason).0.unwrap_err().to_string();
            assert!(error.contains("Nothing was changed."), "{error}");
            assert_eq!(fixture.everything(), before, "{reason:?}");
        }
    }
    assert_eq!(machine.others(), 0);
    assert!(!fixture.home.join("events.log").exists());
}

#[test]
fn a_dispatch_needing_approval_changes_nothing() {
    let fixture = Fixture::new();
    let link = ssh::ApprovalLink::read("https://login.tailscale.com/a/123").unwrap();
    let waits = std::io::Error::from(shelbi_ssh::NeedsApproval(link.clone()));
    let said = waits.to_string();
    let machine = Machine::install_with(None, Some(waits.into()));
    let refused = format!(
        "devbox needs you to approve the sign-in on Tailscale, so delta can't start fix-login. \
         Nothing was changed. Approve it, then start it again: {link}"
    );
    let before = fixture.everything();
    for reason in [None, Some("zen: go")] {
        assert_eq!(fixture.start(reason).0.unwrap_err().to_string(), refused, "{reason:?}");
        assert_eq!(fixture.everything(), before, "{reason:?}");
    }
    let loaded = crate::load::load_task_by_id("s", "fix-login").unwrap_err().to_string();
    assert_eq!(fixture.everything(), before, "{loaded}");
    assert_eq!((machine.tries(), machine.others()), (0, 0));

    // Any other trouble is for the launch to run into, as it always was. So is
    // a machine that prints the same words.
    for printed in [REFUSED, &said] {
        let machine = Machine::install_with(None, Some(classify_failure(Some(255), printed)));
        let error = fixture.start(None).0.unwrap_err().to_string();
        assert!(!error.contains("Nothing was changed"), "{error}");
        assert_eq!(machine.tries(), 0);
    }
}

#[test]
fn no_tailscale_changes_nothing() {
    let fixture = Fixture::new();
    let machine = Machine::install(Some(REFUSED));
    let project = shelbi_state::load_project("s").unwrap();
    let online = serde_json::json!({ "tailscale": "online" });
    let cases: [&dyn Fn(); 3] = [
        &|| {},
        // Two hours since the last refresh: nothing in it counts.
        &|| write_tailnet_file(&fixture.home, 7200, "devbox", tailscale_offline(10)),
        &|| write_tailnet_file(&fixture.home, 1, "devbox", online.clone()),
    ];
    for (n, set_up) in cases.iter().enumerate() {
        set_up();
        for by in [StartedBy::User, StartedBy::Shelbi] {
            let mut said = Vec::new();
            let mut say = |line: &str| said.push(line.to_string());
            check_before_start(&project, &project.workspaces[0], "fix-login", by, &mut say).unwrap();
            assert!(said.is_empty(), "{said:?}");
        }
        let explained = explain_launch_failure(
            &project,
            &project.workspaces[0],
            "fix-login",
            "ssh launch exited exit status: 255: ssh: connect to host devbox port 22: Connection refused",
        );
        // Tailscale has something to add only when it knows the machine.
        assert_eq!(explained.is_some(), n == 2, "{explained:?}");
    }
    assert_eq!(machine.tries(), 0);
}

#[test]
fn a_failed_launch_says_what_tailscale_knows() {
    let fixture = Fixture::new();
    Machine::install(None);
    let project = shelbi_state::load_project("s").unwrap();
    let explain = |error: &str| explain_launch_failure(&project, &project.workspaces[0], "fix-login", error);
    let refused = "ssh launch exited exit status: 255: ssh: connect to host devbox port 22: Connection refused";

    fixture.tailscale_says(serde_json::json!({ "tailscale": "online" }));
    let said = explain(refused).unwrap();
    assert!(said.starts_with("devbox is online, but SSH didn't connect"), "{said}");
    assert!(said.contains("Connection refused"), "{said}");
    // A failure on the far side isn't about the connection.
    assert_eq!(explain("external command failed: git fetch: exit status: 128\nConnection refused"), None);
    assert_eq!(explain("the worktree has changes"), None);

    fixture.tailscale_says(tailscale_offline(1));
    assert_eq!(
        explain(refused).unwrap(),
        "devbox went offline while delta was starting fix-login (Tailscale last saw it 1m ago)"
    );
}

#[test]
fn only_zens_reasons_are_shelbis_own() {
    for zen in ["zen: x", "zen:auto", "orchestrator:zen-promote category=1"] {
        assert_eq!(StartedBy::from_reason(Some(zen)), StartedBy::Shelbi, "{zen}");
    }
    for user in [None, Some("orchestrator:auto-dispatch workspace=a"), Some("user: go"), Some("zenith")] {
        assert_eq!(StartedBy::from_reason(user), StartedBy::User, "{user:?}");
    }
}
