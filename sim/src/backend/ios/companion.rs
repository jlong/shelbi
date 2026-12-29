//! The `idb_companion` process of one simulator: started by its host, as the
//! host's own child, and ended with it.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tokio::process::{Child, Command};
use tokio::sync::{oneshot, watch, Mutex};

use super::idb::{Described, Idb};
use super::simctl;

/// How long the companion may take to answer after it starts.
const START: Duration = Duration::from_secs(90);

fn socket(dir: &Path) -> PathBuf {
    dir.join("idb.sock")
}

fn pid_file(dir: &Path) -> PathBuf {
    dir.join("idb.pid")
}

/// A running companion. Dropping it kills it.
pub struct Companion {
    end: Mutex<Option<oneshot::Sender<()>>>,
    ended: watch::Receiver<Option<String>>,
}

impl Companion {
    /// Start `program` for the device `udid` and wait for it to answer.
    pub async fn start(program: &Path, udid: &str, dir: &Path) -> Result<(Companion, Idb, Described)> {
        clear_leftovers(dir).await;
        let socket = socket(dir);
        let log = std::fs::File::create(dir.join("idb.log")).context("the companion's log")?;
        let mut child = Command::new(program)
            .args(["--udid", udid, "--log-level", "info", "--only", "simulator", "--terminate-offline", "1"])
            .arg("--grpc-domain-sock")
            .arg(&socket)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("can't run {}", program.display()))?;
        // For the next host, should this one die without ending it.
        if let Some(pid) = child.id() {
            std::fs::write(pid_file(dir), pid.to_string())?;
        }
        let (idb, described) = tokio::select! {
            answered = tokio::time::timeout(START, answer(&socket)) => match answered {
                Ok(answered) => answered?,
                Err(_) => bail!("idb_companion didn't answer within {} s", START.as_secs()),
            },
            status = child.wait() => bail!("idb_companion ended as it started ({}). {}", status?, last_line(dir)),
        };
        let (end, told) = oneshot::channel();
        let (say, ended) = watch::channel(None);
        tokio::spawn(async move {
            let why = attend(&mut child, told).await;
            let _ = say.send(Some(why));
        });
        Ok((Companion { end: Mutex::new(Some(end)), ended }, idb, described))
    }

    /// Returns when it has ended, with how.
    pub async fn ended(&self) -> String {
        let mut ended = self.ended.clone();
        let why = ended.wait_for(Option::is_some).await.ok().and_then(|why| why.clone());
        why.unwrap_or_else(|| "idb_companion ended".into())
    }

    pub async fn close(&self) {
        if let Some(end) = self.end.lock().await.take() {
            let _ = end.send(());
        }
        self.ended().await;
    }
}

/// See the companion to its end: its own, or the one it is told.
async fn attend(child: &mut Child, told: oneshot::Receiver<()>) -> String {
    tokio::select! {
        status = child.wait() => match status {
            Ok(status) => format!("idb_companion ended ({status})"),
            Err(e) => format!("idb_companion was lost: {e}"),
        },
        // Told to, or the `Companion` was dropped.
        _ = told => {
            if let Some(pid) = child.id() {
                let _ = shelbi_core::platform::send_signal(pid, libc::SIGTERM);
            }
            if tokio::time::timeout(Duration::from_secs(5), child.wait()).await.is_err() {
                let _ = child.kill().await;
            }
            "idb_companion was stopped".into()
        }
    }
}

/// Connect, once it listens, and have it describe the device, which is when it
/// is known to work.
async fn answer(socket: &Path) -> Result<(Idb, Described)> {
    let idb = loop {
        match Idb::connect(socket).await {
            Ok(idb) => break idb,
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    };
    let described = idb.describe().await?;
    Ok((idb, described))
}

/// The last thing the companion logged.
fn last_line(dir: &Path) -> String {
    let lines = shelbi_state::awareness::tail_lines(&dir.join("idb.log"), 1);
    lines.into_iter().next().unwrap_or_default()
}

/// Kill the companion a dead host left running for the simulator in `dir`: it
/// may be encoding for nobody. Only a process that has this directory's socket on
/// its command line is one: its id can be another program's by now.
pub async fn clear_leftovers(dir: &Path) {
    let socket = socket(dir);
    let left = std::fs::read_to_string(pid_file(dir)).ok().and_then(|pid| pid.trim().parse::<u32>().ok());
    if let Some(pid) = left {
        if is_ours(pid, &socket).await {
            crate::log!("killing the idb_companion an earlier host left ({pid})");
            let _ = shelbi_core::platform::send_signal(pid, libc::SIGKILL);
        }
    }
    let _ = std::fs::remove_file(pid_file(dir));
    let _ = std::fs::remove_file(socket);
}

async fn is_ours(pid: u32, socket: &Path) -> bool {
    let args = simctl::run("/bin/ps", &["-ww", "-o", "args=", "-p", &pid.to_string()], Duration::from_secs(10)).await;
    args.is_ok_and(|args| String::from_utf8_lossy(&args).contains(&*socket.to_string_lossy()))
}
