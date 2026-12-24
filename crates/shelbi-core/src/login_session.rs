//! Which macOS login session a process is in, and how to start a program in
//! the one at the screen from outside it.
//!
//! A process started over SSH runs in launchd's `Background` session. DNS and
//! user lookups work there, but the login keychain and the login session's
//! `ssh-agent` don't, and every process it starts inherits that. The hub daemon
//! has to live in the `Aqua` session instead: the one the user logged in to at
//! the screen.
//!
//! [`launch`] gets there without root and without a window: it loads a one-shot
//! job into the `gui/<uid>` domain, which launchd lets the same user do from any
//! live session. The job backgrounds the program and exits. It is
//! `LaunchOnlyOnce`, so launchd forgets it as soon as it has run, and its plist
//! lives in a temporary directory, never in `~/Library/LaunchAgents`: nothing is
//! left to start at the next login.
//!
//! What was tried from a `Background` process on macOS 26:
//!
//! * `launchctl asuser <uid> …` fails without root: `Could not switch to audit
//!   session …: 1: Operation not permitted`.
//! * `launchctl bootstrap gui/<uid> <plist>` works.
//!
//! A process whose session is *gone* (the user logged out) can't reach launchd
//! at all, so neither works from there. Someone in a live session has to start
//! the replacement; see `shelbi_state::daemon_lifecycle`.
//!
//! [`run`] is for a short program whose result matters: it waits for the end and
//! says how it went. An orchestrator's session is started with it.
//!
//! Off macOS nothing is ever outside its login session and [`launch`] fails.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::platform;

/// What launchd calls the session this process is in (`launchctl managername`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionManager {
    /// The login session at the screen.
    Aqua,
    /// A live session that isn't the one at the screen. An SSH login or a
    /// background job says `Background`.
    Other(String),
    /// launchd wouldn't say. The session this process was started in is gone,
    /// or the query itself failed.
    Unreadable,
}

impl SessionManager {
    /// From the answer `launchctl managername` gave, `None` when it failed.
    pub fn from_answer(answer: Option<&str>) -> Self {
        match answer.map(str::trim) {
            Some("Aqua") => Self::Aqua,
            Some(name) if !name.is_empty() => Self::Other(name.to_string()),
            _ => Self::Unreadable,
        }
    }
}

/// The session this process is in. Always [`SessionManager::Aqua`] off macOS.
/// A local query: it never touches the network.
pub fn session_manager() -> SessionManager {
    if !cfg!(target_os = "macos") {
        return SessionManager::Aqua;
    }
    let out = quiet_launchctl(&["managername"]);
    SessionManager::from_answer(
        out.as_ref()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout))
            .as_deref(),
    )
}

/// Whether this user is logged in at the screen of this Mac, so that there is a
/// login session to be in. Always `true` off macOS.
///
/// launchd answers for a user switched away from as well. A process that can't
/// reach launchd falls back on who owns the console.
pub fn user_at_screen() -> bool {
    if !cfg!(target_os = "macos") {
        return true;
    }
    let domain = gui_domain();
    quiet_launchctl(&["print", &domain]).is_some_and(|o| o.status.success()) || owns_console()
}

#[cfg(unix)]
fn owns_console() -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/dev/console").is_ok_and(|m| m.uid().to_string() == platform::user_tag())
}

#[cfg(not(unix))]
fn owns_console() -> bool {
    false
}

fn quiet_launchctl(args: &[&str]) -> Option<std::process::Output> {
    platform::command("launchctl")
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()
}

fn gui_domain() -> String {
    format!("gui/{}", platform::user_tag())
}

/// A program to start in the login session at the screen.
#[derive(Debug, Clone)]
pub struct LoginLaunch {
    pub exe: PathBuf,
    pub args: Vec<String>,
    /// Its environment. What belongs to the launching session is left out, see
    /// [`portable_env`].
    pub env: BTreeMap<OsString, OsString>,
    /// Where its stderr goes; `None` discards it.
    pub stderr: Option<PathBuf>,
}

/// A program [`launch`] started. It isn't this process's child, so it is
/// watched by pid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Launched {
    pub pid: u32,
}

impl Launched {
    pub fn is_running(&self) -> bool {
        platform::pid_alive(self.pid)
    }
}

/// The login session as something that starts programs sees it. A seam, so tests
/// start things "over SSH" on any OS and never reach launchd.
pub trait LoginSession {
    /// The session this process is in.
    fn manager(&self) -> SessionManager;
    /// Whether this user is logged in at the screen.
    fn user_at_screen(&self) -> bool;
    /// Start a program in the login session at the screen.
    fn launch(&self, what: &LoginLaunch) -> Result<Launched, String>;
}

/// The real one.
pub struct MacLoginSession;

impl LoginSession for MacLoginSession {
    fn manager(&self) -> SessionManager {
        session_manager()
    }
    fn user_at_screen(&self) -> bool {
        user_at_screen()
    }
    fn launch(&self, what: &LoginLaunch) -> Result<Launched, String> {
        launch(what)
    }
}

/// Runs the program after `$1` and leaves its exit status in `$1`, renamed into
/// place so it is never read half written.
const RUN_SCRIPT: &str = r#"s=$1
shift
"$@"
echo $? >"$s.new" && mv "$s.new" "$s""#;

/// Why [`run`] failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunError {
    pub why: String,
    /// It was running when it was stopped, so it may have done its work.
    pub cut_short: bool,
}

impl From<String> for RunError {
    fn from(why: String) -> Self {
        Self { why, cut_short: false }
    }
}

/// Run `what` in the login session and wait for it to end, for at most `limit`
/// (then it is killed). `what.stderr` is ignored: the last line it prints there
/// is the reason when it fails.
pub fn run(
    session: &dyn LoginSession,
    what: &LoginLaunch,
    limit: Duration,
) -> Result<(), RunError> {
    let dir = private_temp_dir().map_err(|e| format!("making a directory for the job: {e}"))?;
    let result = run_from(session, what, limit, &dir);
    let _ = std::fs::remove_dir_all(&dir);
    result
}

fn run_from(
    session: &dyn LoginSession,
    what: &LoginLaunch,
    limit: Duration,
    dir: &Path,
) -> Result<(), RunError> {
    let text = |path: &Path| {
        path.to_str()
            .map(str::to_string)
            .ok_or_else(|| format!("can't be put in a launchd job: {}", path.display()))
    };
    let (status_file, stderr) = (dir.join("status"), dir.join("stderr"));
    let mut args = vec!["-c".into(), RUN_SCRIPT.into(), "sh".into()];
    args.extend([text(&status_file)?, text(&what.exe)?]);
    args.extend(what.args.iter().cloned());
    let launched = session.launch(&LoginLaunch {
        exe: "/bin/sh".into(),
        args,
        env: what.env.clone(),
        stderr: Some(stderr.clone()),
    })?;

    let cut_short = |why: String| Err(RunError { why, cut_short: true });
    let status = || std::fs::read_to_string(&status_file).ok().map(|s| s.trim().to_string());
    let deadline = Instant::now() + limit;
    let ended = loop {
        // Whether it runs is read first: it can end right after the file is read.
        let running = launched.is_running();
        if let Some(status) = status() {
            break status;
        }
        if !running {
            return cut_short("it was stopped before it finished".into());
        }
        if Instant::now() >= deadline {
            // It leads its own group, so this reaches what it is running too.
            let _ = platform::signal_group(launched.pid, platform::signal::SIGKILL);
            return cut_short(format!("it didn't finish within {}s", limit.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if ended == "0" {
        return Ok(());
    }
    let said = std::fs::read_to_string(&stderr).unwrap_or_default();
    let said = said.lines().map(str::trim).rfind(|l| !l.is_empty());
    Err(said.map_or_else(|| format!("exit status {ended}"), str::to_string).into())
}

/// How long launchd gets to run the job. It takes milliseconds; the rest is for
/// a loaded machine.
const JOB_DEADLINE: Duration = Duration::from_secs(10);

/// Backgrounds the program in its own process group (`set -m`) and reports its
/// pid. `$1` is the pid file, `$2` the program's stderr, `$3` its directory. The
/// pid file is renamed into place, so it is never read half written.
const JOB_SCRIPT: &str = r#"p=$1 e=$2 d=$3
shift 3
cd "$d" 2>/dev/null
set -m
"$@" </dev/null >/dev/null 2>"$e" &
echo $! >"$p.new" && mv "$p.new" "$p""#;

/// Start `what` in the login session at the screen. On failure, says why in
/// launchd's own words where it gave any.
pub fn launch(what: &LoginLaunch) -> Result<Launched, String> {
    if !cfg!(target_os = "macos") {
        return Err("only macOS has a login session to start in".into());
    }
    let dir = private_temp_dir().map_err(|e| format!("making a directory for the job: {e}"))?;
    let result = launch_from(what, &dir);
    let _ = std::fs::remove_dir_all(&dir);
    result
}

fn launch_from(what: &LoginLaunch, dir: &Path) -> Result<Launched, String> {
    let label = job_label();
    let pid_file = dir.join("pid");
    let plist = dir.join("job.plist");
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    write_private(&plist, job_plist(&label, what, &pid_file, &cwd)?.as_bytes())
        .map_err(|e| format!("writing the job: {e}"))?;

    run_launchctl(
        platform::command("launchctl").arg("bootstrap").arg(gui_domain()).arg(&plist),
    )?;
    let deadline = Instant::now() + JOB_DEADLINE;
    loop {
        let pid = std::fs::read_to_string(&pid_file).ok().and_then(|t| t.trim().parse().ok());
        if let Some(pid) = pid {
            return Ok(Launched { pid });
        }
        if Instant::now() >= deadline {
            // Still loaded, then: don't leave it to run later.
            let _ = quiet_launchctl(&["bootout", &format!("{}/{label}", gui_domain())]);
            return Err(format!(
                "launchd took the job but didn't run it within {}s",
                JOB_DEADLINE.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Run a `launchctl` command. A failure is what it printed, else its status.
pub fn run_launchctl(cmd: &mut Command) -> Result<(), String> {
    let verb = cmd
        .get_args()
        .next()
        .map(|a| a.to_string_lossy().into_owned())
        .unwrap_or_default();
    let out = cmd
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("could not run launchctl: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    let said = said.split_whitespace().collect::<Vec<_>>().join(" ");
    let said = if said.is_empty() { out.status.to_string() } else { said };
    Err(format!("launchctl {verb}: {said}"))
}

/// One label per launch. Not the retired supervisor's `dev.shelbi.daemon`, which
/// a starting daemon boots out.
fn job_label() -> String {
    format!("dev.shelbi.start-in-login-session.{}", unique())
}

fn unique() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("{}-{nanos}", std::process::id())
}

/// A directory only this user can read: the job's plist holds the program's
/// environment for the moment it takes launchd to load it.
fn private_temp_dir() -> std::io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("shelbi-login-{}", unique()));
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&dir)?;
    Ok(dir)
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    std::io::Write::write_all(&mut open.open(path)?, bytes)
}

/// Variables that describe the session they were set in. The login session has
/// its own (`SSH_AUTH_SOCK` above all), or none.
const SESSION_VARS: &[&str] = &[
    "SSH_AUTH_SOCK",
    "SSH_AGENT_PID",
    "SSH_CLIENT",
    "SSH_CONNECTION",
    "SSH_ORIGINAL_COMMAND",
    "SSH_TTY",
    "SECURITYSESSIONID",
    "XPC_FLAGS",
    "XPC_SERVICE_NAME",
    "__CFBundleIdentifier",
    "_",
];

/// `env` without the variables that belong to the session it came from, so a
/// program started in another session with it gets that session's own.
pub fn portable_env(
    env: impl IntoIterator<Item = (OsString, OsString)>,
) -> BTreeMap<OsString, OsString> {
    env.into_iter()
        .filter(|(key, _)| !SESSION_VARS.iter().any(|v| key == v))
        .collect()
}

/// The one-shot job that starts `what`.
///
/// `ProcessType` matters: without it launchd throttles the CPU and disk use of
/// the job and everything it starts, which here is every agent on the machine.
fn job_plist(
    label: &str,
    what: &LoginLaunch,
    pid_file: &Path,
    cwd: &Path,
) -> Result<String, String> {
    let text = |what: &str, path: &Path| {
        path.to_str()
            .and_then(xml_text)
            .ok_or_else(|| format!("{what} can't be put in a launchd job: {}", path.display()))
    };
    let stderr = what.stderr.as_deref().unwrap_or(Path::new("/dev/null"));
    let mut argv = vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        xml_text(JOB_SCRIPT).unwrap_or_default(),
        "sh".to_string(),
        text("the pid file", pid_file)?,
        text("the log", stderr)?,
        text("the directory", cwd).unwrap_or_else(|_| "/".into()),
        text("the program", &what.exe)?,
    ];
    for arg in &what.args {
        argv.push(xml_text(arg).ok_or_else(|| format!("bad argument: {arg:?}"))?);
    }
    let argv: String = argv.iter().map(|a| format!("<string>{a}</string>")).collect();
    // A value XML can't carry (a raw escape sequence, say) is left out: the
    // daemon reads the login shell's environment again anyway.
    let env: String = portable_env(what.env.clone())
        .iter()
        .filter_map(|(k, v)| Some((xml_text(k.to_str()?)?, xml_text(v.to_str()?)?)))
        .map(|(k, v)| format!("<key>{k}</key><string>{v}</string>"))
        .collect();
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>{label}</string>
<key>ProgramArguments</key><array>{argv}</array>
<key>EnvironmentVariables</key><dict>{env}</dict>
<key>RunAtLoad</key><true/>
<key>LaunchOnlyOnce</key><true/>
<key>AbandonProcessGroup</key><true/>
<key>ProcessType</key><string>Interactive</string>
</dict></plist>
"#
    ))
}

/// `text` escaped for an XML element, or `None` when XML 1.0 can't hold it.
fn xml_text(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\n' | '\t' => out.push(c),
            // A bare one would be read back as a newline.
            '\r' => out.push_str("&#13;"),
            c if c.is_control() || matches!(c, '\u{FFFE}' | '\u{FFFF}') => return None,
            c => out.push(c),
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> BTreeMap<OsString, OsString> {
        pairs.iter().map(|(k, v)| (k.into(), v.into())).collect()
    }

    fn launch_of(pairs: &[(&str, &str)]) -> LoginLaunch {
        LoginLaunch {
            exe: "/x/a & b/shelbi".into(),
            args: vec!["daemon".into()],
            env: env(pairs),
            stderr: None,
        }
    }

    fn plist_of(what: &LoginLaunch) -> String {
        job_plist("dev.shelbi.test", what, Path::new("/t/pid"), Path::new("/work")).unwrap()
    }

    #[test]
    fn launchds_answer_names_the_session() {
        assert_eq!(SessionManager::from_answer(Some("Aqua\n")), SessionManager::Aqua);
        assert_eq!(
            SessionManager::from_answer(Some("Background\n")),
            SessionManager::Other("Background".into())
        );
        assert_eq!(SessionManager::from_answer(Some("\n")), SessionManager::Unreadable);
        assert_eq!(SessionManager::from_answer(None), SessionManager::Unreadable);
    }

    #[test]
    fn the_job_takes_the_environment_but_not_the_ssh_sessions_part_of_it() {
        let plist = plist_of(&launch_of(&[
            ("SHELBI_HOME", "/h"),
            ("SSH_AUTH_SOCK", "/tmp/ssh-forwarded/agent"),
            ("SSH_CONNECTION", "10.0.0.1 1 10.0.0.2 22"),
            ("SSH_TTY", "/dev/ttys001"),
        ]));
        assert!(plist.contains("<key>SHELBI_HOME</key><string>/h</string>"), "{plist}");
        assert!(!plist.contains("SSH_"), "{plist}");
    }

    #[test]
    fn the_job_runs_once_unthrottled_and_escaped() {
        let plist = plist_of(&launch_of(&[("A", "1 < 2"), ("ESC", "\u{1b}[1m")]));
        for key in ["RunAtLoad", "LaunchOnlyOnce", "AbandonProcessGroup"] {
            assert!(plist.contains(&format!("<key>{key}</key><true/>")), "{key}: {plist}");
        }
        assert!(!plist.contains("KeepAlive"));
        assert!(plist.contains("<key>ProcessType</key><string>Interactive</string>"));
        assert!(plist.contains("<string>/x/a &amp; b/shelbi</string><string>daemon</string>"));
        assert!(plist.contains("<key>A</key><string>1 &lt; 2</string>"));
        assert!(!plist.contains("ESC"), "XML can't hold it: {plist}");
    }

    #[test]
    fn a_failed_launchctl_is_reported_in_its_own_words() {
        // Stands in for launchctl: `sh -c <script>`, so the "verb" is `-c`.
        let run = |script: &str| run_launchctl(&mut platform::sh_command(script));
        let err = run("echo 'Bootstrap failed: 125: Domain does not support it' >&2; exit 125")
            .unwrap_err();
        assert!(err.ends_with("Bootstrap failed: 125: Domain does not support it"), "{err}");
        let err = run("exit 3").unwrap_err();
        assert!(err.contains('3'), "the status is all there is: {err}");
        assert_eq!(run("exit 0"), Ok(()));
    }

    /// Stops the process the job's script started, and removes the script's
    /// directory, however the test ends.
    #[cfg(unix)]
    struct JobCleanup {
        dir: PathBuf,
        pid_file: PathBuf,
    }

    #[cfg(unix)]
    impl Drop for JobCleanup {
        fn drop(&mut self) {
            let pid = std::fs::read_to_string(&self.pid_file)
                .ok()
                .and_then(|pid| pid.trim().parse::<libc::pid_t>().ok())
                .filter(|pid| *pid > 0);
            if let Some(pid) = pid {
                // SAFETY: kill(2) on the process this test started.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// The job's script, run by hand the way launchd would.
    #[cfg(unix)]
    #[test]
    fn the_jobs_script_starts_the_program_and_reports_its_pid() {
        let dir = private_temp_dir().unwrap();
        let (pid, err) = (dir.join("pid"), dir.join("err"));
        let _cleanup = JobCleanup { dir: dir.clone(), pid_file: pid.clone() };
        let status = Command::new("/bin/sh")
            .args(["-c", JOB_SCRIPT, "sh"])
            .args([&pid, &err, &dir])
            .args(["/bin/sh", "-c", "echo \"$1 $$ $(pwd -P)\" >&2; exec sleep 5", "sh", "a b"])
            .status()
            .unwrap();
        assert!(status.success());
        let launched = Launched {
            pid: std::fs::read_to_string(&pid).unwrap().trim().parse().unwrap(),
        };
        let start = Instant::now();
        let mut said = String::new();
        while !said.ends_with('\n') && start.elapsed() < Duration::from_secs(60) {
            said = std::fs::read_to_string(&err).unwrap_or_default();
            std::thread::sleep(Duration::from_millis(10));
        }
        let real_dir = std::fs::canonicalize(&dir).unwrap();
        assert_eq!(said.trim(), format!("a b {} {}", launched.pid, real_dir.display()));
        // Only where the script really runs: with no terminal, a Linux
        // `/bin/sh` (dash) turns `set -m` off and the group stays the shell's.
        #[cfg(target_os = "macos")]
        {
            let pid = launched.pid as libc::pid_t;
            // SAFETY: getpgid(2) on the process this test started.
            let group = unsafe { libc::getpgid(pid) };
            assert!(group == pid || !launched.is_running(), "its own group");
        }
    }

    /// Launches the way launchd's job does, without launchd: not as a child
    /// this process has to reap.
    #[cfg(unix)]
    struct Direct;

    #[cfg(unix)]
    impl LoginSession for Direct {
        fn manager(&self) -> SessionManager {
            SessionManager::Other("Background".into())
        }
        fn user_at_screen(&self) -> bool {
            true
        }
        fn launch(&self, what: &LoginLaunch) -> Result<Launched, String> {
            let mut cmd = Command::new(&what.exe);
            platform::new_process_group(&mut cmd);
            let mut child = cmd
                .args(&what.args)
                .stderr(std::fs::File::create(what.stderr.as_ref().unwrap()).unwrap())
                .spawn()
                .map_err(|e| e.to_string())?;
            let pid = child.id();
            std::thread::spawn(move || child.wait());
            Ok(Launched { pid })
        }
    }

    #[cfg(unix)]
    fn run_sh(script: &str, limit: Duration) -> Result<(), RunError> {
        let what = LoginLaunch {
            exe: "/bin/sh".into(),
            args: vec!["-c".into(), script.into(), "sh".into(), "a b".into()],
            env: BTreeMap::new(),
            stderr: None,
        };
        run(&Direct, &what, limit)
    }

    #[cfg(unix)]
    #[test]
    fn a_run_waits_for_the_end_and_reports_how_it_went() {
        let limit = Duration::from_secs(60);
        assert_eq!(run_sh("sleep 0.1; [ \"$1\" = 'a b' ]", limit), Ok(()));
        let err = run_sh("echo noise >&2; echo 'Error: no such folder' >&2; echo >&2; exit 1", limit);
        assert_eq!(err, Err("Error: no such folder".to_string().into()));
        assert_eq!(run_sh("exit 7", limit), Err("exit status 7".to_string().into()));
        let killed = run_sh("kill -9 $PPID", limit).unwrap_err();
        assert!(killed.cut_short && killed.why.contains("stopped"), "{killed:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_run_past_its_limit_is_killed() {
        let dir = private_temp_dir().unwrap();
        let pid_file = dir.join("pid");
        let _cleanup = JobCleanup { dir: dir.clone(), pid_file: pid_file.clone() };
        // The limit starts with the launch, so leave time to write the pid.
        let script = format!("echo $$ >'{}'; exec sleep 300", pid_file.display());
        let err = run_sh(&script, Duration::from_secs(3)).unwrap_err();
        assert!(err.cut_short && err.why.contains("within 3s"), "{err:?}");
        let pid: u32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        let start = Instant::now();
        while platform::pid_alive(pid) && start.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!platform::pid_alive(pid), "what it ran is gone too");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn off_macos_everything_is_in_its_login_session() {
        assert_eq!(session_manager(), SessionManager::Aqua);
        assert!(user_at_screen());
        assert!(launch(&launch_of(&[])).is_err());
    }
}
