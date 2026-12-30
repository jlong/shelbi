//! Running an emulator: starting it, knowing it again, and ending it.
//!
//! An emulator is a process of its own that outlives this one, as a simulator's
//! host may be replaced while its device goes on. What a run needs to be known
//! again and talked to is written down in `runs/<device>.json`.
//!
//! Three of its options are never left out ([`arguments`]):
//!
//! - `-gpu host`: without it the processor draws the screen, at about six cores
//!   for one that moves, with nobody watching.
//! - `-grpc-use-token`: without it the emulator's interface is open to the whole
//!   network, with no password.
//! - `-idle-grpc-timeout`: an emulator nobody has called for this long ends. Its
//!   host calls every few seconds, so one whose host is gone for good doesn't go
//!   on for ever.

use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use shelbi_core::platform::{self, LockKind};

use super::adb::Adb;
use super::avd::Own;
use super::sdk::{properties, value, Sdk};
use crate::backend::Boot;

/// How long an emulator goes on with nobody calling it. Long enough for a host
/// that was killed to be replaced.
const IDLE: Duration = Duration::from_secs(60);
/// Its console's ports, which are even: `adb` is the next one. Above the ones
/// (to 5585) that the `adb` Android Studio uses looks for emulators on.
const CONSOLES: std::ops::Range<u16> = 5600..5680;
/// Its interface's ports, one for each console.
const GRPC: u16 = 8600;
/// How often a process is looked at before an unclear answer is taken.
const LOOKS: u32 = 10;
/// How long it may take to say where its interface is.
const UP: Duration = Duration::from_secs(90);
/// How long it may take to end by itself.
const DOWN: Duration = Duration::from_secs(20);

/// One run of an emulator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub pid: u32,
    /// When the process started, as `ps` says it: with the pid, what makes a run
    /// that run and no other.
    pub started: String,
    /// The console's port. `adb` calls the device `emulator-<port>`.
    pub console: u16,
    pub grpc: u16,
    /// The password of its interface. Empty until it has said it.
    #[serde(default)]
    pub token: String,
}

impl Run {
    /// What tells this run from every other.
    pub fn id(&self) -> String {
        format!("{} {}", self.pid, self.started)
    }

    pub fn serial(&self) -> String {
        format!("emulator-{}", self.console)
    }
}

/// The options an emulator of the device `udid` is started with.
fn arguments(udid: &str, console: u16, grpc: u16) -> Vec<String> {
    let idle = IDLE.as_secs().to_string();
    let (console, grpc) = (console.to_string(), grpc.to_string());
    let args = [
        "-avd", udid, "-port", &console, "-grpc", &grpc, "-grpc-use-token", "-idle-grpc-timeout", &idle, "-gpu", "host",
        // Snapshots double what a device takes on the disk.
        "-no-window", "-no-snapshot", "-no-audio", "-no-boot-anim", "-no-metrics", "-crash-report-mode", "never",
    ];
    args.map(str::to_string).to_vec()
}

/// The environment Google's tools get: nothing of the user's that would point
/// them at their devices, their list of running emulators or their `adb`.
pub fn environment(own: &Own, sdk: &Sdk, adb_port: u16) -> Vec<(String, String)> {
    let path = |p: PathBuf| p.display().to_string();
    let android = path(own.home().join(".android"));
    let mut env = vec![
        ("PATH".into(), "/usr/bin:/bin:/usr/sbin:/sbin".into()),
        ("HOME".into(), path(own.home())),
        ("TMPDIR".into(), path(own.tmp())),
        ("LANG".into(), "en_US.UTF-8".into()),
        ("ANDROID_HOME".into(), path(sdk.root.clone())),
        ("ANDROID_USER_HOME".into(), android.clone()),
        ("ANDROID_EMULATOR_HOME".into(), android),
        ("ANDROID_AVD_HOME".into(), path(own.avds())),
        ("ANDROID_ADB_SERVER_PORT".into(), adb_port.to_string()),
        // In `/tmp` otherwise, for everyone.
        ("ANDROID_EMU_CRASH_REPORTING_DATABASE".into(), path(own.tmp().join("crashes.db"))),
        // This `adb` knows the emulators that call on it, and no others: it
        // doesn't look for them, for phones on a cable, or for ones on the
        // network.
        ("ADB_EMU".into(), "0".into()),
        ("ADB_LOCAL_TRANSPORT_MAX_PORT".into(), "1".into()),
        ("ADB_USB".into(), "0".into()),
        ("ADB_MDNS".into(), "0".into()),
    ];
    // Who runs them, and what it takes to reach the network from some places.
    for key in ["USER", "LOGNAME", "HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY", "http_proxy", "https_proxy", "no_proxy"] {
        env.extend(std::env::var(key).ok().map(|value| (key.to_string(), value)));
    }
    env
}

/// The runs of Shelbi's own emulators.
pub struct Runs<'a> {
    pub own: &'a Own,
}

impl Runs<'_> {
    fn read(&self, udid: &str) -> Option<Run> {
        serde_json::from_slice(&std::fs::read(self.own.run(udid)).ok()?).ok()
    }

    fn write(&self, udid: &str, run: &Run) -> Result<()> {
        Ok(shelbi_state::atomic_write_private(&self.own.run(udid), &serde_json::to_vec_pretty(run)?)?)
    }

    /// The run the device `udid` is in. `None` when it is off.
    pub fn now(&self, udid: &str) -> Option<Run> {
        self.read(udid).filter(|run| is_it(run, udid))
    }

    /// Start the device `udid`. Blocks until the emulator is up, which is well
    /// before Android is.
    pub fn boot(&self, sdk: &Sdk, udid: &str) -> Result<Boot> {
        self.own.folder(udid)?;
        self.own.make_dirs()?;
        // One start at a time: each picks ports, and wipes the folder emulators
        // write their passwords in.
        let _lock = lock(&self.own.root.join("start.lock"))?;
        if self.now(udid).is_some() {
            return Ok(Boot::AlreadyOn);
        }
        let adb = Adb::start_server(self.own, sdk)?;
        let (console, grpc) = self.ports()?;
        let log = std::fs::File::create(self.own.log(udid))?;
        let mut command = Command::new(sdk.emulator());
        command
            .args(arguments(udid, console, grpc))
            .env_clear()
            .envs(environment(self.own, sdk, adb.port()))
            .current_dir(&self.own.root)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        // A session of its own, so nothing that ends this process ends it.
        // SAFETY: `setsid` may be called between fork and exec.
        unsafe {
            command.pre_exec(|| match libc::setsid() {
                -1 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
        let mut child = command.spawn().with_context(|| format!("can't run {}", sdk.emulator().display()))?;
        let pid = child.id();
        let started = process(pid).map(|(started, _)| started).unwrap_or_default();
        // Waited for, or once it ends it would look like it goes on.
        std::thread::spawn(move || child.wait());
        let mut run = Run { pid, started, console, grpc, token: String::new() };
        self.write(udid, &run)?;
        let up = self.wait_for_token(udid, &run);
        match up {
            Ok(token) => {
                run.token = token;
                self.write(udid, &run)?;
                Ok(Boot::Started)
            }
            Err(e) => {
                let _ = self.end(udid);
                Err(e)
            }
        }
    }

    /// The password the emulator made up. It writes it where only it and the
    /// user can read it, and the next emulator to start may wipe that.
    fn wait_for_token(&self, udid: &str, run: &Run) -> Result<String> {
        let file = running(self.own).join(format!("pid_{}.ini", run.pid));
        let until = Instant::now() + UP;
        while Instant::now() < until {
            if let Some(token) = value(&properties(&file), "grpc.token") {
                return Ok(token.to_string());
            }
            if !is_it(run, udid) {
                bail!("the emulator ended as it started. {}", self.last_words(udid));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err(anyhow!("the emulator didn't start within {} s. {}", UP.as_secs(), self.last_words(udid)))
    }

    /// What the emulator of `udid` said last, to go after what went wrong.
    pub fn last_words(&self, udid: &str) -> String {
        let said = std::fs::read(self.own.log(udid)).unwrap_or_default();
        let said = String::from_utf8_lossy(&said).into_owned();
        let bad = |l: &&str| ["ERROR", "FATAL", "PANIC"].iter().any(|word| l.contains(word));
        let line = said.lines().rev().find(bad).or(said.lines().rev().find(|l| !l.trim().is_empty()));
        line.map_or_else(|| "It said nothing.".into(), |line| format!("It said: {}", line.trim()))
    }

    /// Ports nobody has.
    fn ports(&self) -> Result<(u16, u16)> {
        // Also ones an emulator that is still starting will take.
        let taken: Vec<u16> = super::sdk::names(&self.own.runs())
            .iter()
            .filter_map(|file| file.strip_suffix(".json"))
            .filter_map(|udid| self.now(udid).map(|run| run.console))
            .collect();
        let free = |port| TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok();
        CONSOLES
            .step_by(2)
            .map(|console| (console, GRPC + (console - CONSOLES.start) / 2))
            .find(|(console, grpc)| !taken.contains(console) && free(*console) && free(console + 1) && free(*grpc))
            .context("there is no free port to run an emulator on")
    }

    /// Turn the device `udid` off. Blocks until it is. It takes no more than what
    /// was written down of its run: the device may not be whole, and its system
    /// image or the whole SDK may be gone. Without the SDK only `adb` stays.
    pub fn shutdown(&self, sdk: Option<&Sdk>, udid: &str) -> Result<()> {
        self.own.check(udid)?;
        self.end(udid)?;
        let _lock = lock(&self.own.root.join("start.lock"))?;
        let on = |file: &String| file.strip_suffix(".json").is_some_and(|udid| self.now(udid).is_some());
        if let Some(sdk) = sdk.filter(|_| !super::sdk::names(&self.own.runs()).iter().any(on)) {
            Adb::stop_server(self.own, sdk);
        }
        Ok(())
    }

    fn end(&self, udid: &str) -> Result<()> {
        for (signal, patience) in [(libc::SIGTERM, DOWN), (libc::SIGKILL, DOWN / 2)] {
            // Asked again each time: the number may be another program's by now.
            let Some(run) = self.now(udid) else { break };
            let _ = platform::send_signal(run.pid, signal);
            let until = Instant::now() + patience;
            while is_it(&run, udid) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        if let Some(run) = self.now(udid) {
            bail!("the emulator (process {}) doesn't end", run.pid);
        }
        let _ = std::fs::remove_file(self.own.run(udid));
        let _ = std::fs::remove_file(self.own.log(udid));
        Ok(())
    }
}

/// Where the emulators with this home folder say that they are running.
fn running(own: &Own) -> PathBuf {
    if cfg!(target_os = "macos") {
        own.home().join("Library/Caches/TemporaryItems/avd/running")
    } else {
        own.home().join(".android/avd/running")
    }
}

/// Whether `run` is going on, and is the emulator of the device `udid`.
fn is_it(run: &Run, udid: &str) -> bool {
    process(run.pid).is_some_and(|(started, command)| {
        let named = || command.split_whitespace().collect::<Vec<_>>().windows(2).any(|w| w == ["-avd", udid]);
        started == run.started && (unread(&command) || named())
    })
}

/// Whether `ps` couldn't read what a process was started as, and gave its name
/// in brackets: `(sh)` on a Mac, `[sh]` on Linux.
fn unread(command: &str) -> bool {
    [('(', ')'), ('[', ']')].iter().any(|(open, close)| command.starts_with(*open) && command.ends_with(*close))
}

/// When the process `pid` started and what it was started as. `None` when there
/// is none, or it has ended and only its parent hasn't noticed.
///
/// The SDK's `emulator` turns itself into another program as it starts, and for
/// that moment nobody can read what it was started as. So it is asked again.
fn process(pid: u32) -> Option<(String, String)> {
    let mut last = None;
    for _ in 0..LOOKS {
        last = look(pid);
        match &last {
            Some((_, command)) if unread(command) => {}
            None if platform::pid_alive(pid) => {}
            _ => break,
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    last
}

fn look(pid: u32) -> Option<(String, String)> {
    let mut ps = Command::new("ps");
    // In UTC, so a run stays the same when the machine is taken elsewhere.
    ps.env("LC_ALL", "C").env("TZ", "UTC").args(["-ww", "-o", "stat=", "-o", "lstart=", "-o", "args=", "-p", &pid.to_string()]);
    let out = ps.stdin(Stdio::null()).output().ok()?;
    let said = String::from_utf8_lossy(&out.stdout).into_owned();
    let words: Vec<&str> = said.split_whitespace().collect();
    // `Ss Wed Dec 30 14:24:42 2026 /…/emulator -avd …`
    let (stat, started, command) = (words.first()?, words.get(1..6)?, words.get(6..)?);
    (!stat.starts_with('Z')).then(|| (started.join(" "), command.join(" ")))
}

pub fn lock(path: &Path) -> Result<std::fs::File> {
    let file = std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(path);
    let file = file.with_context(|| path.display().to_string())?;
    platform::lock_file(&file, LockKind::Exclusive)?;
    Ok(file)
}

#[cfg(test)]
#[path = "run_tests.rs"]
mod tests;
