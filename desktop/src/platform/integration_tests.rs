//! Bootstrap end to end against real processes and sockets: a fake `shelbi`
//! script on a fake `PATH` (it records being asked to start the daemon), and
//! a test daemon serving the hub socket's hello and the control socket's
//! protocol from `shelbi_proto::control`. (The real control server lives in
//! the `shelbi` binary crate, which the app can't link.)
//!
//! Only the login-shell capture is replaced (it would run the developer's own
//! shell); discovery, the CLI install (from a `file://` release fixture), the
//! daemon start, the hello, and the version check are the real code.

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use shelbi_proto::control::{self, ClientMsg, ServerMsg, CONTROL_PROTOCOL_VERSION};
use shelbi_proto::ProtoError;

use super::bootstrap::{
    Bootstrap, BootstrapEvent, BootstrapState, ConnectError, Failure, Platform, SystemPlatform,
};
use super::app_image::AppImage;
use super::control::{ControlError, RelaunchKind};
use super::daemon::DaemonFailure;
use super::discovery::CliSource;
use super::env::{self, Env};
use super::install::{self, InstallError, InstallErrorKind};
use super::version::{ProtocolCheck, APP_VERSION};

const LOCATION_VARS: [&str; 3] = ["SHELBI_HOME", "SHELBI_HUB_SOCK", "SHELBI_CONTROL_SOCK"];

/// A throwaway `SHELBI_HOME` (short, under `/tmp`: macOS caps socket paths at
/// ~104 bytes) with a `bin/` for the fake CLI. Restores the env on drop and
/// releases any fake daemon still waiting on its stop file.
struct Sandbox {
    home: PathBuf,
    bin: PathBuf,
    prev: Vec<(&'static str, Option<std::ffi::OsString>)>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl Sandbox {
    fn new(tag: &str) -> Self {
        // The tests set process-wide env vars (`SHELBI_HOME`), so they run
        // one at a time (with every other test that does).
        let lock = crate::test_env::lock();
        let home = PathBuf::from(format!("/tmp/shb-dt-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let bin = home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let prev = LOCATION_VARS
            .iter()
            .map(|var| (*var, std::env::var_os(var)))
            .collect();
        // A worker pane exports SHELBI_HUB_SOCK; the sandbox must not inherit it.
        std::env::remove_var("SHELBI_HUB_SOCK");
        std::env::remove_var("SHELBI_CONTROL_SOCK");
        std::env::set_var("SHELBI_HOME", &home);
        Self {
            home,
            bin,
            prev,
            _lock: lock,
        }
    }

    /// Write the fake `shelbi`: `--version` prints `version`, `daemon` runs
    /// `daemon_body`, `__control-protocol` prints this build's protocol.
    fn write_cli(&self, version: &str, daemon_body: &str) -> PathBuf {
        self.write_cli_speaking(version, Some(CONTROL_PROTOCOL_VERSION), daemon_body)
    }

    /// [`write_cli`](Self::write_cli) speaking control protocol `protocol`;
    /// `None` is a CLI from before `__control-protocol` (a usage error).
    fn write_cli_speaking(
        &self,
        version: &str,
        protocol: Option<u32>,
        daemon_body: &str,
    ) -> PathBuf {
        let cli = self.bin.join("shelbi");
        shelbi_state::test_support::write_executable(&cli, cli_script(version, protocol, daemon_body));
        cli
    }

    /// Publish a release of the fake CLI the way goreleaser does (the
    /// archive, its plugin, `checksums.txt`) under the sandbox; its download
    /// URL base.
    fn publish_release(&self, version: &str, daemon_body: &str) -> String {
        let pkg = self.home.join("pkg");
        let plugin = pkg.join("plugins").join(install::PLUGIN);
        for file in install::PLUGIN_FILES {
            let path = plugin.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, file).unwrap();
        }
        let cli = pkg.join("shelbi");
        let script = cli_script(version, Some(CONTROL_PROTOCOL_VERSION), daemon_body);
        shelbi_state::test_support::write_executable(&cli, script);
        let sim = format!("#!/bin/sh\necho '{} {version}'\n", install::SIM_NAME);
        shelbi_state::test_support::write_executable(pkg.join(install::SIM_NAME), sim);
        let release = self.home.join("release");
        std::fs::create_dir_all(&release).unwrap();
        let name = install::archive_name(std::env::consts::ARCH).unwrap();
        let archive = release.join(&name);
        let tar = std::process::Command::new("/usr/bin/tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&pkg)
            .args(["shelbi", install::SIM_NAME, "plugins"])
            .status()
            .unwrap();
        assert!(tar.success());
        let sum = install::sha256_file(&archive).unwrap();
        std::fs::write(release.join(install::CHECKSUMS), format!("{sum}  {name}\n")).unwrap();
        format!("file://{}", release.display())
    }

    /// A `daemon` body that records its start, then stays up (as a real
    /// daemon does) until the sandbox is dropped.
    fn staying_daemon(&self) -> String {
        format!(
            "touch {started}; while [ ! -f {stop} ]; do sleep 0.05; done",
            started = self.started_marker().display(),
            stop = self.home.join("stop").display(),
        )
    }

    fn started_marker(&self) -> PathBuf {
        self.home.join("daemon-started")
    }

    /// The platform: the real one, except the login environment is a fixed
    /// `PATH` with the fake CLI first, and `$HOME` is the sandbox.
    fn platform(&self) -> TestPlatform {
        TestPlatform {
            real: SystemPlatform {
                daemon_deadline: Duration::from_secs(15),
            },
            path: format!("{}:/usr/bin:/bin", self.bin.display()),
            home: self.home.clone(),
            release_base: None,
        }
    }
}

/// The fake `shelbi`'s script: `--version` prints `version`, `daemon` runs
/// `daemon_body`, `__control-protocol` prints `protocol` (`None`: a usage
/// error, as before the command existed).
fn cli_script(version: &str, protocol: Option<u32>, daemon_body: &str) -> String {
    let protocol = match protocol {
        Some(p) => format!("echo {p}"),
        None => "exit 2".to_string(),
    };
    format!(
        "#!/bin/sh\n\
         case \"$1\" in\n\
           --version) echo \"shelbi {version}\" ;;\n\
           __control-protocol) {protocol} ;;\n\
           daemon) {daemon_body} ;;\n\
           *) exit 64 ;;\n\
         esac\n"
    )
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::write(self.home.join("stop"), "");
        for (var, value) in &self.prev {
            match value {
                Some(v) => std::env::set_var(var, v),
                None => std::env::remove_var(var),
            }
        }
        // Let the fake daemon notice the stop file before its dir goes.
        std::thread::sleep(Duration::from_millis(150));
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

struct TestPlatform {
    real: SystemPlatform,
    path: String,
    home: PathBuf,
    /// Where an install downloads from (`None`: nowhere, so it fails).
    release_base: Option<String>,
}

impl Platform for TestPlatform {
    // The install machinery is exercised on every OS, though only macOS
    // runs it for real.
    fn installs_cli(&self) -> bool {
        true
    }
    fn login_env(&mut self) -> Env {
        let login: Env = [
            ("PATH".to_string(), self.path.clone()),
            ("HOME".to_string(), self.home.display().to_string()),
        ]
        .into();
        env::child_env(login, |var| std::env::var(var).ok())
    }
    fn cli_setting(&mut self) -> Result<Option<PathBuf>, String> {
        self.real.cli_setting()
    }
    fn home_dir(&self) -> Option<PathBuf> {
        Some(self.home.clone())
    }
    fn is_executable(&self, path: &Path) -> bool {
        self.real.is_executable(path)
    }
    fn cli_version(&mut self, cli: &Path, env: &Env) -> Option<String> {
        self.real.cli_version(cli, env)
    }
    fn cli_control_protocol(&mut self, cli: &Path, env: &Env) -> Option<u32> {
        self.real.cli_control_protocol(cli, env)
    }
    fn install_cli(
        &mut self,
        version: &str,
        env: &Env,
        progress: &mut dyn FnMut(install::Step),
    ) -> Result<PathBuf, InstallError> {
        let base = self
            .release_base
            .clone()
            .unwrap_or_else(|| format!("file://{}/no-release", self.home.display()));
        let plan = install::Plan::new(version, &self.home, std::env::consts::ARCH, Some(&base))?;
        install::install(&plan, &install::SystemIo { env: env.clone() }, progress)
    }
    fn start_daemon(&mut self, cli: &Path, env: &Env) -> Result<(), DaemonFailure> {
        self.real.start_daemon(cli, env)
    }
    fn connect(&mut self, app_version: &str) -> Result<super::bootstrap::Connected, ConnectError> {
        self.real.connect(app_version)
    }
}

/// A stand-in daemon: answers the hub socket's hello probe and speaks the
/// control protocol (hello, subscribe), with a version the test can change
/// and `Reexec` pushes it can send. Stops serving when dropped.
struct TestDaemon {
    shared: Arc<Shared>,
}

struct Shared {
    version: Mutex<String>,
    /// The control protocol its hello reports.
    protocol: Mutex<u32>,
    subscribers: Mutex<Vec<UnixStream>>,
    /// "Mid-restart": every control connection is closed unanswered.
    down: AtomicBool,
    stop: AtomicBool,
}

impl TestDaemon {
    /// Serve `<home>/hub.sock` and `<home>/control.sock`.
    fn serve(home: &Path, version: &str) -> Self {
        Self::serve_speaking(home, version, CONTROL_PROTOCOL_VERSION)
    }

    /// [`serve`](Self::serve), with a hello reporting control protocol
    /// `protocol`.
    fn serve_speaking(home: &Path, version: &str, protocol: u32) -> Self {
        let shared = Arc::new(Shared {
            version: Mutex::new(version.to_string()),
            protocol: Mutex::new(protocol),
            subscribers: Mutex::new(Vec::new()),
            down: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        });
        let hub = UnixListener::bind(home.join("hub.sock")).unwrap();
        let ctl = UnixListener::bind(home.join("control.sock")).unwrap();
        let s = shared.clone();
        std::thread::spawn(move || s.accept_loop(hub, Shared::hub_conn));
        let s = shared.clone();
        std::thread::spawn(move || s.accept_loop(ctl, Shared::control_conn));
        TestDaemon { shared }
    }

    fn push_reexec(&self, reason: &str) {
        let frame = control::encode(&ServerMsg::Reexec {
            reason: reason.to_string(),
        })
        .unwrap();
        for sub in self.shared.subscribers.lock().unwrap().iter_mut() {
            let _ = sub.write_all(&frame);
        }
    }

    /// "Restart onto a new binary": drop every subscriber, answer later hellos
    /// with `version`.
    fn restart_as(&self, version: &str) {
        *self.shared.version.lock().unwrap() = version.to_string();
        for sub in self.shared.subscribers.lock().unwrap().drain(..) {
            let _ = sub.shutdown(std::net::Shutdown::Both);
        }
    }

    /// The first half of a restart (what `shelbi reload` does after its
    /// push): drop every subscriber and answer no hello until
    /// [`come_back_as`](Self::come_back_as).
    fn go_down(&self) {
        self.shared.down.store(true, Ordering::SeqCst);
        for sub in self.shared.subscribers.lock().unwrap().drain(..) {
            let _ = sub.shutdown(std::net::Shutdown::Both);
        }
    }

    /// The second half: answer hellos again, as `version` speaking control
    /// protocol `protocol`.
    fn come_back_as(&self, version: &str, protocol: u32) {
        *self.shared.version.lock().unwrap() = version.to_string();
        *self.shared.protocol.lock().unwrap() = protocol;
        self.shared.down.store(false, Ordering::SeqCst);
    }

    fn has_subscriber(&self) -> bool {
        !self.shared.subscribers.lock().unwrap().is_empty()
    }
}

impl Drop for TestDaemon {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
    }
}

impl Shared {
    fn accept_loop(self: Arc<Self>, listener: UnixListener, handle: fn(&Shared, UnixStream)) {
        listener.set_nonblocking(true).unwrap();
        while !self.stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).unwrap();
                    let s = self.clone();
                    std::thread::spawn(move || handle(&s, stream));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }

    /// The hub probe half-closes and reads one hello line.
    fn hub_conn(&self, mut stream: UnixStream) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut sink = Vec::new();
        let _ = stream.read_to_end(&mut sink);
        let line = shelbi_state::DaemonHello::new(&self.version.lock().unwrap()).to_line();
        let _ = stream.write_all(line.as_bytes());
    }

    fn control_conn(&self, mut stream: UnixStream) {
        if self.down.load(Ordering::SeqCst) {
            return;
        }
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            match control::decode::<ClientMsg>(&buf) {
                Ok((msg, used)) => {
                    buf.drain(..used);
                    self.answer(msg, &mut stream);
                    continue;
                }
                Err(ProtoError::Incomplete { .. }) => {}
                Err(_) => return,
            }
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => return,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
    }

    fn answer(&self, msg: ClientMsg, stream: &mut UnixStream) {
        match msg {
            ClientMsg::Hello { .. } => {
                let hello = ServerMsg::Hello {
                    protocol: *self.protocol.lock().unwrap(),
                    daemon_version: self.version.lock().unwrap().clone(),
                };
                let _ = stream.write_all(&control::encode(&hello).unwrap());
            }
            ClientMsg::Subscribe { .. } => {
                self.subscribers
                    .lock()
                    .unwrap()
                    .push(stream.try_clone().unwrap());
            }
            _ => {}
        }
    }
}

fn wait_for(what: &str, timeout: Duration, mut cond: impl FnMut() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Collect events until `done` accepts one, or panic after `timeout`.
fn events_until(
    rx: &async_channel::Receiver<BootstrapEvent>,
    timeout: Duration,
    mut done: impl FnMut(&BootstrapEvent) -> bool,
) -> Vec<BootstrapEvent> {
    let start = Instant::now();
    let mut seen = Vec::new();
    loop {
        match rx.try_recv() {
            Ok(event) => {
                let finished = done(&event);
                seen.push(event);
                if finished {
                    return seen;
                }
            }
            Err(_) => {
                assert!(start.elapsed() < timeout, "timed out; saw {seen:?}");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

fn is_terminal(event: &BootstrapEvent) -> bool {
    matches!(
        event,
        BootstrapEvent::State(BootstrapState::Ready(_) | BootstrapState::Failed(_))
    )
}

/// Bring a sandbox to `Ready`, starting the fake daemon through the fake CLI.
fn boot_to_ready(
    sandbox: &Sandbox,
) -> (
    TestDaemon,
    super::bootstrap::Ready,
    async_channel::Receiver<BootstrapEvent>,
) {
    sandbox.write_cli(APP_VERSION, &sandbox.staying_daemon());
    let rx = Bootstrap::spawn(sandbox.platform(), APP_VERSION.to_string());

    // The CLI was asked to start the daemon; bind its sockets on its behalf.
    wait_for(
        "the CLI to be asked to start the daemon",
        Duration::from_secs(20),
        || sandbox.started_marker().exists(),
    );
    let daemon = TestDaemon::serve(&sandbox.home, APP_VERSION);

    let events = events_until(&rx, Duration::from_secs(30), is_terminal);
    let labels: Vec<&str> = events
        .iter()
        .map(|e| match e {
            BootstrapEvent::State(BootstrapState::ResolvingEnv) => "env",
            BootstrapEvent::State(BootstrapState::FindingCli) => "cli",
            BootstrapEvent::State(BootstrapState::InstallingCli { .. }) => "install",
            BootstrapEvent::State(BootstrapState::StartingDaemon { .. }) => "daemon",
            BootstrapEvent::State(BootstrapState::Connecting { .. }) => "connect",
            BootstrapEvent::State(BootstrapState::Ready(_)) => "ready",
            BootstrapEvent::State(BootstrapState::Failed(_)) => "failed",
            BootstrapEvent::Reloading(_) => "reloading",
            BootstrapEvent::Reconnected => "reconnected",
            BootstrapEvent::RelaunchRequired(_) => "relaunch",
            BootstrapEvent::Detach(_) => "detach",
        })
        .collect();
    assert_eq!(
        labels,
        ["env", "cli", "daemon", "connect", "ready"],
        "{events:?}"
    );
    let Some(BootstrapEvent::State(BootstrapState::Ready(ready))) = events.into_iter().last()
    else {
        unreachable!()
    };
    (daemon, ready, rx)
}

#[test]
fn bootstrap_starts_a_stopped_daemon_through_the_cli_and_reaches_ready() {
    let sandbox = Sandbox::new("ready");
    let (_daemon, ready, _rx) = boot_to_ready(&sandbox);

    assert_eq!(ready.cli.path, sandbox.bin.join("shelbi"));
    assert_eq!(ready.cli.source, CliSource::LoginPath);
    assert_eq!(ready.cli_version.as_deref(), Some(APP_VERSION));
    assert_eq!(ready.control.daemon_version(), APP_VERSION);
    assert_eq!(ready.control.socket(), sandbox.home.join("control.sock"));
    // The handle opens command connections.
    assert!(ready.control.connect().is_ok());
}

#[test]
fn the_cli_path_setting_overrides_discovery() {
    let sandbox = Sandbox::new("setting");
    // The fake CLI lives outside PATH; only the setting can find it.
    let elsewhere = sandbox.home.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let cli = sandbox.write_cli(APP_VERSION, "exit 1");
    let moved = elsewhere.join("shelbi");
    std::fs::rename(&cli, &moved).unwrap();
    std::fs::write(
        sandbox.home.join("config.yaml"),
        format!("desktop:\n  cli_path: {}\n", moved.display()),
    )
    .unwrap();

    let rx = Bootstrap::spawn(sandbox.platform(), APP_VERSION.to_string());
    let events = events_until(&rx, Duration::from_secs(30), is_terminal);
    // It got as far as starting the daemon with the overridden CLI.
    let started = events.iter().find_map(|e| match e {
        BootstrapEvent::State(BootstrapState::StartingDaemon { cli }) => Some(cli.clone()),
        _ => None,
    });
    let started = started.expect("reached StartingDaemon");
    assert_eq!(started.path, moved);
    assert_eq!(started.source, CliSource::Setting);
}

#[test]
fn a_daemon_that_dies_on_start_fails_with_its_stderr_tail() {
    let sandbox = Sandbox::new("dies");
    sandbox.write_cli(
        APP_VERSION,
        "echo 'error: config.yaml line 3: bad key' >&2; exit 2",
    );
    let rx = Bootstrap::spawn(sandbox.platform(), APP_VERSION.to_string());
    let events = events_until(&rx, Duration::from_secs(30), is_terminal);
    let Some(BootstrapEvent::State(BootstrapState::Failed(Failure::DaemonFailedToStart {
        cli,
        failure,
    }))) = events.last()
    else {
        panic!("expected DaemonFailedToStart, got {events:?}")
    };
    assert_eq!(cli, &sandbox.bin.join("shelbi"));
    assert!(failure.reason.contains("exited"), "{}", failure.reason);
    assert_eq!(failure.stderr_tail, ["error: config.yaml line 3: bad key"]);
}

/// A stand-in for the app's own executable under the sandbox, which the
/// handle checks the app on disk against instead of the test binary.
fn fake_app(sandbox: &Sandbox, ready: &super::bootstrap::Ready) -> PathBuf {
    let app = sandbox.home.join("shelbi-desktop");
    std::fs::write(&app, "build one").unwrap();
    ready.control.set_app_image(AppImage::capture(&app));
    app
}

/// Install another build of the fake app the way an installer does: written
/// beside it, renamed over it. Same size, same version string.
fn replace_app(app: &Path) {
    let next = app.with_extension("new");
    std::fs::write(&next, "build two").unwrap();
    std::fs::rename(&next, app).unwrap();
}

/// Boot, register the fake app, and send `shelbi reload`'s push: the app
/// reports a reload (never an update) and holds commands.
fn boot_and_reload(
    sandbox: &Sandbox,
) -> (
    TestDaemon,
    super::bootstrap::Ready,
    async_channel::Receiver<BootstrapEvent>,
    PathBuf,
) {
    let (daemon, ready, rx) = boot_to_ready(sandbox);
    let app = fake_app(sandbox, &ready);
    wait_for("the watch to subscribe", Duration::from_secs(10), || {
        daemon.has_subscriber()
    });
    daemon.push_reexec("shelbi reload");
    let events = events_until(&rx, Duration::from_secs(10), |e| {
        matches!(e, BootstrapEvent::Reloading(_) | BootstrapEvent::RelaunchRequired(_))
    });
    let Some(BootstrapEvent::Reloading(status)) = events.last() else {
        panic!("expected a reload, got {events:?}")
    };
    assert_eq!(status.reason, "shelbi reload");
    assert!(ready.control.relaunch_required().is_none());
    assert!(matches!(
        ready.control.connect(),
        Err(ControlError::Reloading(_))
    ));
    (daemon, ready, rx, app)
}

/// Wait for the reload to end, either way.
fn reload_outcome(rx: &async_channel::Receiver<BootstrapEvent>) -> BootstrapEvent {
    let events = events_until(rx, Duration::from_secs(15), |e| {
        matches!(e, BootstrapEvent::Reconnected | BootstrapEvent::RelaunchRequired(_))
    });
    events.into_iter().last().unwrap()
}

#[test]
fn a_same_build_reload_reconnects_without_a_relaunch() {
    let sandbox = Sandbox::new("reload");
    let (daemon, ready, rx, _app) = boot_and_reload(&sandbox);

    // The hub restarts on the same build.
    daemon.go_down();
    std::thread::sleep(Duration::from_millis(600));
    daemon.come_back_as(APP_VERSION, CONTROL_PROTOCOL_VERSION);

    let outcome = reload_outcome(&rx);
    assert!(matches!(outcome, BootstrapEvent::Reconnected), "{outcome:?}");
    assert!(ready.control.relaunch_required().is_none());
    assert!(ready.control.reloading().is_none());
    // Commands reach the daemon again, and the watch is subscribed to the
    // new one (so the next reload or detach still reaches the app).
    assert!(ready.control.connect().is_ok());
    wait_for("the watch to resubscribe", Duration::from_secs(10), || {
        daemon.has_subscriber()
    });

    // A second reload goes the same way.
    daemon.push_reexec("shelbi reload");
    let events = events_until(&rx, Duration::from_secs(10), |e| {
        matches!(e, BootstrapEvent::Reloading(_) | BootstrapEvent::RelaunchRequired(_))
    });
    assert!(matches!(events.last(), Some(BootstrapEvent::Reloading(_))), "{events:?}");
    daemon.go_down();
    daemon.come_back_as(APP_VERSION, CONTROL_PROTOCOL_VERSION);
    let outcome = reload_outcome(&rx);
    assert!(matches!(outcome, BootstrapEvent::Reconnected), "{outcome:?}");
    assert!(ready.control.connect().is_ok());
}

#[test]
fn a_reload_whose_hub_stays_up_reconnects_to_it() {
    // The reload's restart was refused: the daemon that pushed it is the one
    // to keep working with, once the settle wait is over.
    let sandbox = Sandbox::new("reload-stay");
    let (_daemon, ready, rx, _app) = boot_and_reload(&sandbox);
    let outcome = reload_outcome(&rx);
    assert!(matches!(outcome, BootstrapEvent::Reconnected), "{outcome:?}");
    assert!(ready.control.connect().is_ok());
}

#[test]
fn a_reload_onto_a_new_build_of_the_app_requires_a_relaunch() {
    let sandbox = Sandbox::new("reload-app");
    let (daemon, ready, rx, app) = boot_and_reload(&sandbox);

    // Same version everywhere; only the app on disk is another build.
    replace_app(&app);
    daemon.go_down();
    daemon.come_back_as(APP_VERSION, CONTROL_PROTOCOL_VERSION);

    let BootstrapEvent::RelaunchRequired(notice) = reload_outcome(&rx) else {
        panic!("expected a relaunch")
    };
    assert_eq!(notice.kind, RelaunchKind::AppReplaced);
    assert!(matches!(
        ready.control.connect(),
        Err(ControlError::RelaunchRequired(_))
    ));
}

#[test]
fn a_reload_push_after_the_app_was_replaced_requires_a_relaunch_at_once() {
    let sandbox = Sandbox::new("reload-app-now");
    let (daemon, ready, rx) = boot_to_ready(&sandbox);
    let app = fake_app(&sandbox, &ready);
    wait_for("the watch to subscribe", Duration::from_secs(10), || {
        daemon.has_subscriber()
    });
    replace_app(&app);
    daemon.push_reexec("shelbi reload");
    let BootstrapEvent::RelaunchRequired(notice) = reload_outcome(&rx) else {
        panic!("expected a relaunch")
    };
    assert_eq!(notice.kind, RelaunchKind::AppReplaced);
}

#[test]
fn a_reload_onto_a_new_version_requires_a_relaunch_and_blocks_commands() {
    let sandbox = Sandbox::new("reload-ver");
    let (daemon, ready, rx, _app) = boot_and_reload(&sandbox);
    daemon.go_down();
    daemon.come_back_as("99.0.0", CONTROL_PROTOCOL_VERSION);

    let BootstrapEvent::RelaunchRequired(notice) = reload_outcome(&rx) else {
        panic!("expected a relaunch")
    };
    assert_eq!(notice.kind, RelaunchKind::Updated);
    assert_eq!(notice.daemon_version.as_deref(), Some("99.0.0"));
    assert!(matches!(
        ready.control.connect(),
        Err(ControlError::RelaunchRequired(_))
    ));
}

#[test]
fn a_reload_onto_an_incompatible_hub_requires_a_relaunch() {
    // A same-version rebuild of the CLI that changed the control protocol.
    let sandbox = Sandbox::new("reload-proto");
    let (daemon, ready, rx, _app) = boot_and_reload(&sandbox);
    daemon.go_down();
    daemon.come_back_as(APP_VERSION, CONTROL_PROTOCOL_VERSION + 1);

    let BootstrapEvent::RelaunchRequired(notice) = reload_outcome(&rx) else {
        panic!("expected a relaunch")
    };
    assert_eq!(notice.kind, RelaunchKind::Incompatible);
    assert!(notice.reason.contains("control protocol"), "{}", notice.reason);
    assert!(matches!(
        ready.control.connect(),
        Err(ControlError::RelaunchRequired(_))
    ));
}

#[test]
fn a_reload_whose_hub_stays_down_says_so_and_not_that_shelbi_was_updated() {
    let sandbox = Sandbox::new("reload-down");
    let (daemon, ready, _rx, _app) = boot_and_reload(&sandbox);
    daemon.go_down();
    wait_for("a failed reconnect", Duration::from_secs(10), || {
        ready
            .control
            .reloading()
            .is_some_and(|status| status.attempts > 0 && status.last_error.is_some())
    });
    // Still a reload in progress, with the reconnect's real error: no
    // relaunch, and commands are held as reloading.
    assert!(ready.control.relaunch_required().is_none());
    assert!(matches!(
        ready.control.connect(),
        Err(ControlError::Reloading(_))
    ));
    // When the hub does come back, the app carries on.
    daemon.come_back_as(APP_VERSION, CONTROL_PROTOCOL_VERSION);
    wait_for("the reconnect", Duration::from_secs(10), || {
        ready.control.reloading().is_none()
    });
    assert!(ready.control.relaunch_required().is_none());
    assert!(ready.control.connect().is_ok());
}

#[test]
fn a_daemon_restarted_on_a_new_version_requires_a_relaunch() {
    let sandbox = Sandbox::new("upgrade");
    let (daemon, ready, rx) = boot_to_ready(&sandbox);
    wait_for("the watch to subscribe", Duration::from_secs(10), || {
        daemon.has_subscriber()
    });

    daemon.restart_as("99.0.0");
    let events = events_until(&rx, Duration::from_secs(15), |e| {
        matches!(e, BootstrapEvent::RelaunchRequired(_))
    });
    let Some(BootstrapEvent::RelaunchRequired(notice)) = events.last() else {
        unreachable!()
    };
    assert_eq!(notice.daemon_version.as_deref(), Some("99.0.0"));
    assert_eq!(notice.app_version, APP_VERSION);
    assert!(matches!(
        ready.control.connect(),
        Err(ControlError::RelaunchRequired(_))
    ));
}

/// Boot against a running daemon whose hello reports an older control
/// protocol (same version string), under a CLI written by `write_cli`, and
/// return the failure.
fn boot_against_an_older_protocol(sandbox: &Sandbox) -> Failure {
    let old = CONTROL_PROTOCOL_VERSION - 2;
    let _daemon = TestDaemon::serve_speaking(&sandbox.home, APP_VERSION, old);
    let started = Instant::now();
    let rx = Bootstrap::spawn(sandbox.platform(), APP_VERSION.to_string());
    let events = events_until(&rx, Duration::from_secs(30), is_terminal);
    // An answer is final: no waiting out the connect deadline.
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    match events.into_iter().last() {
        Some(BootstrapEvent::State(BootstrapState::Failed(failure))) => failure,
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[test]
fn an_older_daemon_protocol_under_an_older_cli_is_cli_older_not_unreachable() {
    let sandbox = Sandbox::new("proto-cli");
    // The Oct 13 CLI: same version string, no `__control-protocol`.
    sandbox.write_cli_speaking(APP_VERSION, None, &sandbox.staying_daemon());
    let failure = boot_against_an_older_protocol(&sandbox);
    assert_eq!(
        failure,
        Failure::ProtocolMismatch {
            cli: sandbox.bin.join("shelbi"),
            check: ProtocolCheck::CliOlder {
                app: CONTROL_PROTOCOL_VERSION,
                cli: None,
                daemon: CONTROL_PROTOCOL_VERSION - 2,
            },
        }
    );
}

#[test]
fn an_older_daemon_protocol_under_a_current_cli_is_a_stale_daemon() {
    let sandbox = Sandbox::new("proto-stale");
    sandbox.write_cli(APP_VERSION, &sandbox.staying_daemon());
    let failure = boot_against_an_older_protocol(&sandbox);
    assert_eq!(
        failure,
        Failure::ProtocolMismatch {
            cli: sandbox.bin.join("shelbi"),
            check: ProtocolCheck::DaemonStale {
                app: CONTROL_PROTOCOL_VERSION,
                cli: CONTROL_PROTOCOL_VERSION,
                daemon: CONTROL_PROTOCOL_VERSION - 2,
            },
        }
    );
}

#[test]
fn a_missing_cli_is_installed_from_the_release_and_the_next_launch_finds_it() {
    let sandbox = Sandbox::new("install");
    let base = sandbox.publish_release(APP_VERSION, &sandbox.staying_daemon());
    let mut platform = sandbox.platform();
    platform.release_base = Some(base);
    let rx = Bootstrap::spawn(platform, APP_VERSION.to_string());
    wait_for(
        "the installed CLI to be asked to start the daemon",
        Duration::from_secs(30),
        || sandbox.started_marker().exists(),
    );
    let _daemon = TestDaemon::serve(&sandbox.home, APP_VERSION);
    let events = events_until(&rx, Duration::from_secs(30), is_terminal);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, BootstrapEvent::State(BootstrapState::InstallingCli { .. }))),
        "{events:?}"
    );
    let Some(BootstrapEvent::State(BootstrapState::Ready(ready))) = events.last() else {
        panic!("expected Ready: {events:?}")
    };
    // `~/bin/shelbi` (the sandbox's `bin/` is its home's), and the plugin
    // beside it under `~/share/shelbi/plugins`.
    assert_eq!(ready.cli.path, sandbox.bin.join("shelbi"));
    assert_eq!(ready.cli_version.as_deref(), Some(APP_VERSION));
    assert!(sandbox.bin.join(install::SIM_NAME).is_file(), "it starts simulators too");
    let plugin = sandbox.home.join("share/shelbi/plugins").join(install::PLUGIN);
    for file in install::PLUGIN_FILES {
        assert!(plugin.join(file).is_file(), "{file}");
    }

    // Relaunch with the release gone: the installed CLI is found, and
    // nothing is downloaded.
    std::fs::remove_dir_all(sandbox.home.join("release")).unwrap();
    let rx = Bootstrap::spawn(sandbox.platform(), APP_VERSION.to_string());
    let events = events_until(&rx, Duration::from_secs(30), is_terminal);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, BootstrapEvent::State(BootstrapState::InstallingCli { .. }))),
        "{events:?}"
    );
    assert!(
        matches!(events.last(), Some(BootstrapEvent::State(BootstrapState::Ready(_)))),
        "{events:?}"
    );
}

#[test]
fn an_unreachable_release_fails_the_install_and_installs_nothing() {
    let sandbox = Sandbox::new("install-fail");
    let rx = Bootstrap::spawn(sandbox.platform(), APP_VERSION.to_string());
    let events = events_until(&rx, Duration::from_secs(30), is_terminal);
    let Some(BootstrapEvent::State(BootstrapState::Failed(Failure::InstallFailed(e)))) =
        events.last()
    else {
        panic!("expected InstallFailed: {events:?}")
    };
    assert!(
        matches!(e.kind, InstallErrorKind::Network | InstallErrorKind::NotPublished),
        "{e:?}"
    );
    assert!(!sandbox.bin.join("shelbi").exists());
    assert!(!sandbox.started_marker().exists(), "no daemon start without a CLI");
}
