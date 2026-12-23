//! Split panes on a remote machine, end to end (`Plans/split-panes.md`,
//! `sp-relay-panes`): a real `shelbi relay` serving a far Shelbi home, and
//! this process as the near client with a home of its own.
//!
//! The far side is the real binary started as `ssh <host> shelbi relay`
//! would start it, minus the `ssh`: `shelbi relay` with its stdio piped to
//! a [`RelayChannel`] here and `SHELBI_HOME` set to the far root. So the
//! `pane` service resolves launches with the far config, and the pane's
//! session is spawned into the far root by the far binary. The near root
//! has a different editor and no project at all, so anything resolved on
//! this side would show.
//!
//! Both roots are short `/tmp` paths (macOS caps socket paths at 104
//! bytes), neither inherits a hub socket, and every session started is
//! ended by the pid its own `meta.json` recorded.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use shelbi_app::panes::launch::Availability;
use shelbi_app::panes::remote::FarProbe;
use shelbi_app::panes::{LaunchKind, PaneId, PaneLaunch};
use shelbi_app::session::remote::{
    attach_pane_over, end_pane_over, ensure_pane_over, pane_menu_over, probe_pane_over,
};
use shelbi_app::session::{Connected, GridSize};
use shelbi_app::source::remote::{ChannelLink, RelayLink};
use shelbi_client::{RelayChannel, SessionEvent};

/// How long a wait lasts at most. Each ends as soon as what it waits for happens, so only
/// a stuck test gets there.
const TEST_WAIT: Duration = Duration::from_secs(60);

const BIN: &str = env!("CARGO_BIN_EXE_shelbi");

/// A Shelbi root that ends every session it ran, and goes, on drop.
struct Root {
    path: PathBuf,
}

impl Root {
    fn new(tag: &str) -> Root {
        let path = PathBuf::from(format!("/tmp/shb-rp{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(shelbi_state::projects_dir_in(&path)).unwrap();
        Root { path }
    }

    fn sessions(&self) -> PathBuf {
        self.path.join("sessions")
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        for session in shelbi_client::list(&self.sessions()).unwrap_or_default() {
            let pid = session.meta.pid as i32;
            if pid > 1 && session.lock_held() {
                unsafe {
                    let pgid = libc::getpgid(pid);
                    if pgid > 1 && pgid != libc::getpgid(0) {
                        libc::killpg(pgid, libc::SIGKILL);
                    }
                    libc::kill(pid, libc::SIGKILL);
                }
            }
        }
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// The relay child; killed (it is ours) and reaped on drop.
struct Relay(Child);

impl Drop for Relay {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn executable(path: &Path, script: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, script).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The far machine's Shelbi: project `demo` (checked out at `work`) with a
/// `far-only` agent and an orchestrator, and an `editor:` that names a
/// script only this root has.
fn far_shelbi(far: &Root) -> (PathBuf, PathBuf) {
    let work = far.path.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let editor = far.path.join("bin").join("far-edit");
    // It says where it runs and for which project, and records the signal
    // that ends it.
    executable(
        &editor,
        &format!(
            "#!/bin/sh\ntrap 'echo HUP > {m}; exit 0' HUP\ntrap 'echo TERM > {m}; exit 0' TERM\n\
             printf 'FAR-EDITOR in %s for %s\\n' \"$PWD\" \"$SHELBI_PROJECT\"\n\
             while :; do sleep 0.1; done\n",
            m = far.path.join("signal.txt").display()
        ),
    );
    std::fs::write(far.path.join("config.yaml"), format!("editor: {}\n", editor.display())).unwrap();
    let projects = shelbi_state::projects_dir_in(&far.path);
    std::fs::write(
        projects.join("demo.yaml"),
        format!(
            "name: demo\nrepo: {work}\ndefault_branch: main\n\
             orchestrator:\n  runner: claude\n\
             agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
             machines:\n  - name: local\n    kind: local\n    work_dir: {work}\n",
            work = work.display()
        ),
    )
    .unwrap();
    let project = projects.join("demo");
    std::fs::create_dir_all(project.join("tasks")).unwrap();
    for agent in ["far-only", "orchestrator"] {
        let dir = project.join("agents").join(agent);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("instructions.md"), format!("# {agent}\n")).unwrap();
    }
    (work, editor)
}

/// `shelbi relay` serving `far`, as the far machine's `ssh` would start it,
/// and a link to it.
fn relay_to(far: &Root) -> (ChannelLink, Relay) {
    let mut child = Command::new(BIN)
        .arg("relay")
        .env("SHELBI_HOME", &far.path)
        .env("SHELL", "/bin/sh")
        .env_remove("SHELBI_ROOT")
        .env_remove("SHELBI_HUB_SOCK")
        .env_remove("SHELBI_HUB_ADDR")
        .env_remove("SHELBI_CONTROL_SOCK")
        .env_remove("SHELBI_MANAGED_CONTEXT")
        .env_remove("EDITOR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start shelbi relay");
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let channel = RelayChannel::new(Box::new(stdout), Box::new(stdin)).expect("the relay channel");
    (ChannelLink::new("devbox", channel), Relay(child))
}

/// Read `connected`'s output until it holds `want`.
fn read_until(connected: &Connected, want: &str, deadline: Duration) -> Result<(), String> {
    let start = Instant::now();
    let mut seen = Vec::new();
    while start.elapsed() < deadline {
        match connected.events.try_recv() {
            Some(SessionEvent::Output { data, .. }) => seen.extend(data),
            Some(SessionEvent::Resync { replay, .. }) => seen.extend(replay),
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(20)),
        }
        if String::from_utf8_lossy(&seen).contains(want) {
            return Ok(());
        }
    }
    Err(String::from_utf8_lossy(&seen).into_owned())
}

fn wait_for<T>(deadline: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let start = Instant::now();
    loop {
        if let Some(v) = f() {
            return Some(v);
        }
        if start.elapsed() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_far_pane_spawns_on_the_far_machine_with_far_config() {
    // The near side: a home of its own, with another editor and no project.
    let near = Root::new("n");
    std::fs::write(near.path.join("config.yaml"), "editor: near-edit\n").unwrap();
    std::env::set_var("SHELBI_HOME", &near.path);
    for var in ["SHELBI_ROOT", "SHELBI_HUB_SOCK", "SHELBI_HUB_ADDR", "SHELBI_CONTROL_SOCK"] {
        std::env::remove_var(var);
    }

    let far = Root::new("f");
    let (work, editor) = far_shelbi(&far);
    let (link, _relay) = relay_to(&far);
    assert!(link.channel().supports_services().unwrap());

    // The far load menu: the far editor, the far project's agents (no
    // orchestrator), the CLIs.
    let menu = pane_menu_over(&link, "demo").expect("the far menu");
    assert!(menu.has_project);
    assert_eq!(menu.editor.detail, "Far-edit", "{menu:?}");
    assert_eq!(menu.editor.available, Availability::Ready);
    let agents: Vec<&str> = menu.agents.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(agents, ["far-only"], "{menu:?}");
    assert_eq!(menu.agents[0].runner, "Claude Code");
    assert!(menu.runners.iter().any(|r| r.name == "Claude Code"), "{menu:?}");

    // Spawn: an Editor pane in the far checkout, resolved there.
    let id = PaneId::parse("k3v7q2xa").unwrap();
    let launch = PaneLaunch { kind: LaunchKind::Editor, dir: work.clone() };
    let spawned = ensure_pane_over(&link, "demo", &id, &launch, GridSize::new(100, 30)).expect("ensure");
    assert!(spawned, "the far side spawned it");
    assert!(
        !ensure_pane_over(&link, "demo", &id, &launch, GridSize::new(100, 30)).expect("ensure again"),
        "a live pane isn't spawned over"
    );

    // List: the far relay finds it, alive, in the far checkout, running the
    // far editor; it lives under the far root and nothing came here.
    let name = "demo/pane/k3v7q2xa";
    let listed = link.list_sessions().expect("list");
    let session = listed.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("not listed: {listed:?}"));
    assert!(session.alive);
    assert_eq!(Path::new(&session.cwd), work.as_path());
    assert!(session.argv.join(" ").contains(&editor.display().to_string()), "{:?}", session.argv);
    let far_sessions = shelbi_client::list(&far.sessions()).unwrap();
    let far_meta = &far_sessions.iter().find(|s| s.meta.name == name).expect("in the far root").meta;
    assert_eq!(far_meta.pane.as_ref().map(|p| p.kind.as_str()), Some("editor"));
    assert!(shelbi_client::list(&near.sessions()).unwrap_or_default().is_empty(), "nothing spawned here");

    // Attach: through the `session` service's pane target, with a replay.
    let connected = attach_pane_over(&link, "demo", &id, true).expect("attach");
    assert_eq!((connected.size.cols, connected.size.rows), (100, 30));
    // `$PWD` may spell `/tmp` as its real path, `/private/tmp`, on macOS.
    let want = format!("FAR-EDITOR in {}", work.canonicalize().unwrap().display());
    if let Err(seen) = read_until(&connected, &format!("{want} for demo"), Duration::from_secs(15)) {
        panic!("never saw {want:?}; saw {seen:?}");
    }
    assert_eq!(probe_pane_over(&link, "demo", &id).expect("probe"), FarProbe::Live);

    // End: a hangup over the session stream; the probe then reads it gone.
    drop(connected);
    end_pane_over(&link, "demo", &id).expect("end");
    let ended = wait_for(Duration::from_secs(10), || match probe_pane_over(&link, "demo", &id) {
        Ok(FarProbe::Gone { ended }) => Some(ended),
        _ => None,
    })
    .expect("the far pane ended");
    assert!(ended.found);
    let signal = std::fs::read_to_string(far.path.join("signal.txt")).unwrap_or_default();
    assert_eq!(signal.trim(), "HUP", "a pane is ended with a hangup, as locally");
    // Attach-only now finds nothing, and says so rather than spawning.
    assert!(attach_pane_over(&link, "demo", &id, false).is_err());

    // A far refusal comes back typed: an agent the far project lacks.
    let missing = PaneLaunch { kind: LaunchKind::Agent("orchestrator".into()), dir: work };
    let refused = ensure_pane_over(&link, "demo", &PaneId::parse("b4v7q2xa").unwrap(), &missing, GridSize::new(80, 24));
    assert_eq!(
        refused.unwrap_err().to_string(),
        "The orchestrator can't run in a pane.",
        "the far side's reason"
    );

    std::env::remove_var("SHELBI_HOME");
}

/// The same far pane path over a real machine (`sp-qa`'s devbox walk): `ssh
/// <host> shelbi relay` into an isolated far root, as the desktop's remote
/// tabs ride it ([`ensure_pane_over`], [`attach_pane_over`]). Ignored: it
/// reaches the network and needs a far Shelbi with the `pane` service.
///
/// ```sh
/// SHELBI_REAL_RELAY_HOST=devbox \
/// SHELBI_REAL_RELAY_ROOT=/home/me/.shelbi-spqa \
/// SHELBI_REAL_RELAY_PROJECT=spqa \
///   cargo test -p shelbi --test relay_panes real_far -- --ignored --nocapture
/// ```
///
/// The far root holds the binary at `bin/shelbi` and a project whose
/// checkout is `work`. Every pane the test starts it ends with a hangup.
#[test]
#[ignore = "reaches a real machine over ssh"]
fn a_real_far_pane_reconnects_without_a_respawn() {
    let (Ok(host), Ok(root), Ok(project)) = (
        std::env::var("SHELBI_REAL_RELAY_HOST"),
        std::env::var("SHELBI_REAL_RELAY_ROOT"),
        std::env::var("SHELBI_REAL_RELAY_PROJECT"),
    ) else {
        eprintln!("set SHELBI_REAL_RELAY_HOST, _ROOT and _PROJECT");
        return;
    };
    let near = Root::new("rn");
    std::env::set_var("SHELBI_HOME", &near.path);
    for var in ["SHELBI_ROOT", "SHELBI_HUB_SOCK", "SHELBI_HUB_ADDR", "SHELBI_CONTROL_SOCK"] {
        std::env::remove_var(var);
    }
    let connect = || {
        let far = format!(
            "env -u SHELBI_HUB_SOCK -u SHELBI_HUB_ADDR -u SHELBI_CONTROL_SOCK SHELBI_ROOT={root} {root}/bin/shelbi relay"
        );
        let mut child = Command::new("ssh")
            .args(["-o", "BatchMode=yes", "-T", &host, &far])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("ssh");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let channel = RelayChannel::new(Box::new(stdout), Box::new(stdin)).expect("the relay channel");
        (ChannelLink::new(&host, channel), Relay(child))
    };
    let work = PathBuf::from(format!("{root}/work"));
    let started = Instant::now();
    let (link, relay) = connect();
    assert!(link.channel().supports_services().unwrap(), "the far relay serves the pane service");
    eprintln!("linked to {host} in {:?}", started.elapsed());

    // The far load menu, from the far config.
    let menu = pane_menu_over(&link, &project).expect("the far menu");
    eprintln!("far menu: editor {:?}, agents {:?}, runners {:?}", menu.editor.detail,
        menu.agents.iter().map(|a| (&a.name, &a.available)).collect::<Vec<_>>(),
        menu.runners.iter().map(|r| (&r.name, &r.available)).collect::<Vec<_>>());
    assert!(menu.has_project, "{menu:?}");

    // Two shell panes, the second split from the first's live directory.
    let (a, b) = (PaneId::parse("k3v7q2xa").unwrap(), PaneId::parse("b4v7q2xa").unwrap());
    let shell = PaneLaunch { kind: LaunchKind::Shell, dir: work.clone() };
    assert!(ensure_pane_over(&link, &project, &a, &shell, GridSize::new(100, 30)).expect("ensure a"));
    let first = attach_pane_over(&link, &project, &a, true).expect("attach a");
    first.conn.input(b"mkdir -p sub && cd sub && echo FAR-$(uname -s)-A\r").unwrap();
    if let Err(seen) = read_until(&first, "FAR-Linux-A", Duration::from_secs(15)) {
        panic!("never saw FAR-Linux-A; saw {seen:?}");
    }
    let live = wait_for(TEST_WAIT, || first.conn.cwd().filter(|d| d.ends_with("sub")));
    let live = live.expect("the far shell's live directory follows its cd");
    eprintln!("pane a's live directory: {}", live.display());
    let split = PaneLaunch { kind: LaunchKind::Shell, dir: live.clone() };
    assert!(ensure_pane_over(&link, &project, &b, &split, GridSize::new(100, 30)).expect("ensure b"));
    let listed = link.list_sessions().expect("list");
    for id in [&a, &b] {
        let name = format!("{project}/pane/{id}");
        let s = listed.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("{name} not listed"));
        assert!(s.alive, "{name}");
    }

    // The link drops (the ssh goes): nothing far ends. A new link finds both
    // live, attaches only (no respawn), and replays the screen.
    drop(first);
    drop(link);
    drop(relay);
    let (link, _relay) = connect();
    for id in [&a, &b] {
        assert_eq!(probe_pane_over(&link, &project, id).expect("probe"), FarProbe::Live, "{id} survived the drop");
        assert!(!ensure_pane_over(&link, &project, id, &shell, GridSize::new(100, 30)).expect("ensure"), "{id}: no respawn");
    }
    let again = attach_pane_over(&link, &project, &a, false).expect("reattach a");
    if let Err(seen) = read_until(&again, "FAR-Linux-A", Duration::from_secs(15)) {
        panic!("the replay lacks FAR-Linux-A; saw {seen:?}");
    }
    eprintln!("reattached with replay in {:?} since start", started.elapsed());

    // Quit Project's hangup ends both; the far probe then says so.
    drop(again);
    for id in [&a, &b] {
        end_pane_over(&link, &project, id).expect("end");
        let ended = wait_for(Duration::from_secs(10), || match probe_pane_over(&link, &project, id) {
            Ok(FarProbe::Gone { ended }) => Some(ended),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{id} never ended"));
        eprintln!("{id}: {}", ended.how());
        assert!(ended.found);
    }
    std::env::remove_var("SHELBI_HOME");
}
