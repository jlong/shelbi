//! Finding the `tailscale` CLI and running it.
//!
//! Finding checks for files and runs nothing. Running closes stdin, and kills
//! the CLI (its whole process group) at a deadline or an output cap, so a hung
//! or runaway one can't hold up the caller ([`output`], which `ssh -G` runs
//! through too).
//!
//! **No test runs the real `tailscale`.** A test binary, and a debug build of
//! Shelbi whose home is in the temp directory (what a test spawns), sees only
//! a `tools.tailscale` inside its own home ([`confined_to`]): the finder finds
//! nothing else, and the runner refuses anything else.

use std::io::Read;
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::tools::{find_on_path, is_executable_file, login_path_dirs};

/// How long one `tailscale` run may take.
pub const DEADLINE: Duration = Duration::from_secs(5);
/// The most output one run may print.
pub const OUTPUT_CAP: usize = 16 * 1024 * 1024;

/// Where the CLI is looked for after the login shell's `PATH`, which a
/// process started by the system may not have been able to read.
#[cfg(unix)]
fn usual_dirs() -> Vec<PathBuf> {
    ["/usr/local/bin", "/opt/homebrew/bin", "/usr/bin", "/run/current-system/sw/bin"].map(PathBuf::from).to_vec()
}

/// Where Tailscale's Windows installer puts `tailscale.exe`.
#[cfg(windows)]
fn usual_dirs() -> Vec<PathBuf> {
    ["ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|base| PathBuf::from(base).join("Tailscale"))
        .collect()
}
/// The macOS app's binary, which is both the app and the CLI.
const MAC_APP: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";

/// The `tailscale` CLI on this machine: `tools.tailscale`, then the login
/// shell's `PATH`, then the usual directories, then the macOS app.
pub fn find() -> Option<PathBuf> {
    let set = crate::tool_paths::located().tailscale.map(|p| crate::expand_tilde_path(&p));
    if let Some(home) = confined_to() {
        return set.filter(|p| is_executable_file(p) && is_inside(p, &home));
    }
    let mac_app = cfg!(target_os = "macos").then(|| Path::new(MAC_APP));
    find_in(set.as_deref(), login_path_dirs, &usual_dirs(), mac_app)
}

/// [`find`] over given places. The login `PATH` is asked for only when
/// `tools.tailscale` doesn't settle it, since reading it can start a shell.
pub(super) fn find_in(
    set: Option<&Path>,
    login_path: impl FnOnce() -> Vec<PathBuf>,
    usual: &[PathBuf],
    mac_app: Option<&Path>,
) -> Option<PathBuf> {
    set.filter(|p| is_executable_file(p))
        .map(Path::to_path_buf)
        .or_else(|| find_on_path("tailscale", &login_path()))
        .or_else(|| find_on_path("tailscale", usual))
        .or_else(|| mac_app.filter(|p| is_executable_file(p)).map(Path::to_path_buf))
}

/// The home whose files are the only `tailscale` this process may run, or
/// `None` in a real install.
pub(super) fn confined_to() -> Option<PathBuf> {
    if !cfg!(debug_assertions) {
        return None;
    }
    let home = crate::shelbi_home().ok()?;
    let in_temp = || [std::env::temp_dir(), PathBuf::from("/tmp")].iter().any(|t| is_inside(&home, t));
    (crate::in_test_binary() || in_temp()).then_some(home)
}

/// `path` is under `dir`, through any symlinks.
fn is_inside(path: &Path, dir: &Path) -> bool {
    match (path.canonicalize(), dir.canonicalize()) {
        (Ok(path), Ok(dir)) => path.starts_with(dir),
        _ => false,
    }
}

/// Where the standalone Mac app says which local port it listens on: a link
/// whose target is the port number. It outlives the app.
const MAC_APP_PORT: &str = "/Library/Tailscale/ipnport";

/// Whether Tailscale is up, so that running `cli` can't start it.
///
/// On a Mac with the Tailscale app, the CLI is the app's own binary, and
/// running it while the app is quit **turns the VPN back on** (measured on
/// 1.106.4, `Plans/tailnet-machines.md` section 1). So for that build the
/// app's local port has to answer first. Every other CLI only dials the
/// service, and reports when it isn't there.
pub(super) fn is_up(cli: &Path) -> bool {
    match mac_build(cli) {
        MacBuild::None => true,
        MacBuild::Standalone => port_answers(Path::new(MAC_APP_PORT)),
        MacBuild::AppStore => false,
    }
}

/// Which Mac app a CLI belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MacBuild {
    /// Not an app's: Linux, or the open-source CLI.
    None,
    Standalone,
    /// The App Store's. Whether it can be read without starting it hasn't been
    /// tested, so Shelbi doesn't use it.
    AppStore,
}

pub(super) fn mac_build(cli: &Path) -> MacBuild {
    let Some(app) = mac_app_of(cli) else {
        return MacBuild::None;
    };
    match app.join("Contents/_MASReceipt").exists() {
        true => MacBuild::AppStore,
        false => MacBuild::Standalone,
    }
}

/// The app bundle `cli` runs: it's the app's binary, a link to it, or the
/// small script the app installs as `/usr/local/bin/tailscale`.
fn mac_app_of(cli: &Path) -> Option<PathBuf> {
    let real = cli.canonicalize().ok()?;
    let bundle = |path: &Path| {
        path.ancestors().find(|dir| dir.extension().is_some_and(|e| e.eq_ignore_ascii_case("app"))).map(Path::to_path_buf)
    };
    if let Some(app) = bundle(&real) {
        return Some(app);
    }
    let mut start = Vec::new();
    std::fs::File::open(&real).ok()?.take(4096).read_to_end(&mut start).ok()?;
    let script = std::str::from_utf8(&start).ok().filter(|text| text.starts_with("#!"))?;
    let end = script.find(".app/Contents/MacOS/")? + ".app".len();
    let begin = script[..end].rfind(['"', '\'', '\n']).map_or(0, |i| i + 1);
    let path = script[begin..end].trim_start();
    bundle(Path::new(path.strip_prefix("exec ").unwrap_or(path).trim_start()))
}

/// Whether something listens on the port `link` names.
pub(super) fn port_answers(link: &Path) -> bool {
    let port = std::fs::read_link(link).ok().and_then(|t| t.to_str()?.parse::<u16>().ok());
    port.is_some_and(|port| {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        TcpStream::connect_timeout(&addr, Duration::from_secs(1)).is_ok()
    })
}

/// Why a command gave no output to read. From `tailscale`, every one means "no
/// Tailscale right now". The difference is only for the debug log, which puts
/// the command's name in front.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunError {
    /// A test tried to run a `tailscale` outside its own home.
    NotInATest(PathBuf),
    DidNotStart(String),
    TimedOut(Duration),
    TooMuchOutput(usize),
    /// It exited with a failure: the code (none when a signal ended it), and
    /// its last line.
    Failed(Option<i32>, String),
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunError::NotInATest(p) => write!(
                f,
                "may not run {} in a test: point `tools.tailscale` at a script in the test's own home",
                p.display()
            ),
            RunError::DidNotStart(e) => write!(f, "didn't start: {e}"),
            RunError::TimedOut(d) => write!(f, "didn't finish within {d:?}"),
            RunError::TooMuchOutput(cap) => write!(f, "printed more than {cap} bytes"),
            RunError::Failed(code, line) => match code {
                Some(code) => write!(f, "exited {code}: {line}"),
                None => write!(f, "was killed: {line}"),
            },
        }
    }
}

/// `tailscale status --json`, as printed.
pub fn status_json(cli: &Path) -> Result<Vec<u8>, RunError> {
    run(cli, &["status", "--json"], DEADLINE, OUTPUT_CAP)
}

/// Whether this machine's Tailscale SSH server is on. `None` when it can't be
/// told. (`Self.sshHostKeys` in the status stays empty on the machine itself.)
pub(super) fn serves_ssh(cli: &Path) -> Option<bool> {
    if let Ok(said) = run(cli, &["get", "ssh"], DEADLINE, OUTPUT_CAP) {
        if let Ok(on) = String::from_utf8_lossy(&said).trim().parse() {
            return Some(on);
        }
    }
    // Before there was `get`.
    let prefs = run(cli, &["debug", "prefs"], DEADLINE, OUTPUT_CAP).ok()?;
    serde_json::from_slice::<serde_json::Value>(&prefs).ok()?["RunSSH"].as_bool()
}

/// The control server this machine signed in to, as its preferences have it.
pub(super) fn control_server(cli: &Path) -> Option<String> {
    let prefs = run(cli, &["debug", "prefs"], DEADLINE, OUTPUT_CAP).ok()?;
    let prefs: serde_json::Value = serde_json::from_slice(&prefs).ok()?;
    prefs["ControlURL"].as_str().map(str::to_string)
}

/// `tailscale set --ssh`, or `--ssh=false`. The error is everything it said.
///
/// With `accept_risk` it also does what cuts off the caller's own connection.
/// Without, current versions refuse that when nobody can be asked.
pub(super) fn set_ssh(cli: &Path, on: bool, accept_risk: bool, deadline: Duration) -> Result<(), String> {
    let mut args = vec!["set", if on { "--ssh" } else { "--ssh=false" }];
    if accept_risk {
        args.push("--accept-risk=lose-ssh");
    }
    let command = command(cli, &args).map_err(|e| e.to_string())?;
    let ran = finish(command, deadline, OUTPUT_CAP).map_err(|e| e.to_string())?;
    match ran.status {
        Some(status) if status.success() => Ok(()),
        Some(_) if !ran.stderr.trim().is_empty() => Err(ran.stderr.trim().to_string()),
        Some(status) => Err(format!("tailscale ended with {status}")),
        None => Err(RunError::TimedOut(deadline).to_string()),
    }
}

/// Run `cli` and return its stdout.
pub(super) fn run(cli: &Path, args: &[&str], deadline: Duration, cap: usize) -> Result<Vec<u8>, RunError> {
    output(command(cli, args)?, deadline, cap)
}

/// [`run`] for a command whose lines say more than its exit code: whatever it
/// printed, also when it failed or was killed at the deadline.
pub(super) fn run_for_lines(
    cli: &Path,
    args: &[&str],
    deadline: Duration,
    cap: usize,
) -> Result<Vec<u8>, RunError> {
    let ran = finish(command(cli, args)?, deadline, cap)?;
    match ran.out {
        Some(Output::Whole(bytes)) => Ok(bytes),
        Some(Output::OverCap) => Err(RunError::TooMuchOutput(cap)),
        None => Err(RunError::TimedOut(deadline)),
    }
}

fn command(cli: &Path, args: &[&str]) -> Result<Command, RunError> {
    if confined_to().is_some_and(|home| !is_inside(cli, &home)) {
        return Err(RunError::NotInATest(cli.to_path_buf()));
    }
    let mut command = shelbi_core::platform::command(cli);
    // The macOS app's binary is the CLI only when told so. `cli` may be a link
    // to it, and every other build ignores this, so always say it.
    command.args(args).env("TAILSCALE_BE_CLI", "1");
    Ok(command)
}

/// Run `command` with stdin closed and return its stdout. At the deadline or
/// past `cap` bytes it's killed, with everything it started.
pub(super) fn output(command: Command, deadline: Duration, cap: usize) -> Result<Vec<u8>, RunError> {
    let ran = finish(command, deadline, cap)?;
    match (ran.out, ran.status) {
        (Some(Output::OverCap), _) => Err(RunError::TooMuchOutput(cap)),
        (Some(Output::Whole(bytes)), Some(status)) if status.success() => Ok(bytes),
        (_, Some(status)) => Err(RunError::Failed(status.code(), last_line(&ran.stderr))),
        (_, None) => Err(RunError::TimedOut(deadline)),
    }
}

/// How a run ended.
struct Ran {
    /// What it printed, up to the kill if it was killed. `None` if something
    /// it started still holds the pipe.
    out: Option<Output>,
    /// `None` when it was killed.
    status: Option<ExitStatus>,
    /// What it said on stderr, when it failed.
    stderr: String,
}

/// How long to wait, after a kill, for what was already printed.
const LAST_WORDS_WAIT: Duration = Duration::from_millis(200);

fn finish(mut command: Command, deadline: Duration, cap: usize) -> Result<Ran, RunError> {
    let until = Instant::now() + deadline;
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // Its own group, so a kill reaches what it started too.
    shelbi_core::platform::new_process_group(&mut command);
    let mut child = command
        .spawn()
        .map_err(|e| RunError::DidNotStart(e.to_string()))?;
    let group = child.id();
    let stdout = read_capped(child.stdout.take().expect("stdout is piped"), cap);
    let stderr = read_capped(child.stderr.take().expect("stderr is piped"), cap);

    // The output ends when the command and everything holding its pipe is gone,
    // or at the cap. Then the command itself must exit by the same deadline.
    let left = |until: Instant| until.saturating_duration_since(Instant::now());
    let mut out = stdout.recv_timeout(left(until)).ok();
    let status = match &out {
        Some(Output::Whole(_)) => loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
                _ => break None,
            }
        },
        _ => None,
    };
    if status.is_none() {
        // The group led by our own unreaped child, so the id can't have been
        // reused. On Windows, the child's tree.
        let _ = shelbi_core::platform::signal_group(group, shelbi_core::platform::signal::SIGKILL);
        let _ = child.wait();
        out = out.or_else(|| stdout.recv_timeout(LAST_WORDS_WAIT).ok());
    }
    let stderr = match status {
        Some(status) if !status.success() => match stderr.recv_timeout(left(until)) {
            Ok(Output::Whole(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
            _ => String::new(),
        },
        _ => String::new(),
    };
    Ok(Ran { out, status, stderr })
}

enum Output {
    Whole(Vec<u8>),
    OverCap,
}

/// Read `pipe` on its own thread, to its end or just past `cap`.
fn read_capped(pipe: impl Read + Send + 'static, cap: usize) -> mpsc::Receiver<Output> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.take(cap as u64 + 1).read_to_end(&mut bytes);
        let _ = tx.send(if bytes.len() > cap { Output::OverCap } else { Output::Whole(bytes) });
    });
    rx
}

fn last_line(text: &str) -> String {
    text.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or_default().to_string()
}
