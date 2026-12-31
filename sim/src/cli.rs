//! The commands. All are Shelbi's to run (`shelbi_orchestrator::simulators`,
//! for the hub and for `shelbi sim`); nobody types them.

use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{anyhow, bail, Result};
use shelbi_state::simulators::{self as store, SimInventory, SimSupport, SupportLevel};

use crate::backend::{Backend, LogAsk};
use crate::{host, teardown};

const USAGE: &str = "\
usage: shelbi-sim devices                       the devices there are, as JSON
       shelbi-sim host <id>                     run simulator <id> of the store
       shelbi-sim cleanup <id> [--failed <why>] let go of the device of one with no host
       shelbi-sim install <id> <app>            install an app, and print its id as JSON
       shelbi-sim launch <id> <app id> [arg...] open an app, and print its process as JSON
       shelbi-sim logs <id> [--follow] [--app <app id>] [--last <seconds>] [--lines <n>]
       shelbi-sim licenses                      the licenses of what it is built from
       shelbi-sim --version";

pub fn main(backends: Vec<Arc<dyn Backend>>) -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let runtime = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let done = runtime.block_on(run(&backends, &args));
    // Whatever is still going on (a client that reads nothing) ends here.
    runtime.shutdown_background();
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(backends: &[Arc<dyn Backend>], args: &[String]) -> Result<()> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["devices"] => {
            println!("{}", serde_json::to_string(&inventory(backends).await?)?);
            Ok(())
        }
        // It can have ended while this was being launched, which made its folder
        // again.
        ["host" | "cleanup", id, ..] if store::read_simulators()?.get(id).is_none() => {
            teardown::remove_folder(&store::SimPaths::resolve(id)?);
            Ok(())
        }
        ["host", id] => {
            let backend = backend_of(backends, id)?;
            host::run(backend, id).await
        }
        ["cleanup", id] => teardown::cleanup(&*backend_of(backends, id)?, id, None).await,
        ["cleanup", id, "--failed", why] => teardown::cleanup(&*backend_of(backends, id)?, id, Some(why)).await,
        ["install", id, app] => {
            let (backend, udid) = running(backends, id)?;
            let bundle = backend.install(&udid, std::path::Path::new(app)).await?;
            println!("{}", serde_json::json!({ "bundle": bundle }));
            Ok(())
        }
        ["launch", id, bundle, ref args @ ..] => {
            let (backend, udid) = running(backends, id)?;
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            let pid = backend.launch(&udid, bundle, &args).await?;
            println!("{}", serde_json::json!({ "pid": pid }));
            Ok(())
        }
        ["logs", id, ref flags @ ..] => {
            let (ask, lines) = log_flags(flags)?;
            let (backend, udid) = running(backends, id)?;
            logs(backend.logs(&udid, &ask).await?, id, ask.follow, lines).await
        }
        ["licenses"] => {
            // Long, so often cut short by a pager or `head`.
            let _ = std::io::Write::write_all(&mut std::io::stdout(), crate::licenses::text().as_bytes());
            Ok(())
        }
        ["--version"] => {
            println!("shelbi-sim {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => bail!("{USAGE}"),
    }
}

async fn inventory(backends: &[Arc<dyn Backend>]) -> Result<SimInventory> {
    let mut all = SimInventory::default();
    for backend in backends {
        // Tools that fail are no reason to hide another platform's devices.
        let one = backend.inventory().await.unwrap_or_else(|e| SimInventory {
            support: vec![SimSupport {
                platform: backend.platform(),
                level: SupportLevel::None,
                why: Some(format!("{} devices can't be listed: {e:#}", backend.platform().label())),
                tools: None,
                wants_companion: false,
                wants_tools: false,
            }],
            ..Default::default()
        });
        all.devices.extend(one.devices);
        all.models.extend(one.models);
        all.support.extend(one.support);
    }
    Ok(all)
}

/// The backend of simulator `id`'s platform.
fn backend_of(backends: &[Arc<dyn Backend>], id: &str) -> Result<Arc<dyn Backend>> {
    let store = store::read_simulators()?;
    let platform = store.get(id).ok_or_else(|| anyhow!("no simulator `{id}`"))?.platform;
    let backend = backends.iter().find(|b| b.platform() == platform);
    backend.cloned().ok_or_else(|| anyhow!("this shelbi-sim doesn't run {} devices", platform.label()))
}

/// The backend and device of simulator `id`, which has to be running.
fn running(backends: &[Arc<dyn Backend>], id: &str) -> Result<(Arc<dyn Backend>, String)> {
    let sim = store::read_simulators()?.get(id).cloned().ok_or_else(|| anyhow!("no simulator `{id}`"))?;
    match &sim.state {
        _ if sim.stopping => bail!("{id} is stopping"),
        store::SimState::Failed { reason } => bail!("{id} failed: {reason}"),
        store::SimState::Starting => bail!("{id} is still starting"),
        store::SimState::Running => {}
    }
    Ok((backend_of(backends, id)?, sim.device.udid))
}

fn log_flags(flags: &[&str]) -> Result<(LogAsk, Option<usize>)> {
    let (mut ask, mut lines) = (LogAsk::default(), None);
    let mut flags = flags.iter();
    while let Some(flag) = flags.next() {
        let mut value = || flags.next().copied().ok_or_else(|| anyhow!("{flag} needs a value"));
        match *flag {
            "--follow" => ask.follow = true,
            "--app" => ask.app = Some(value()?.to_string()),
            "--last" => ask.last = std::time::Duration::from_secs(value()?.parse()?),
            "--lines" => lines = Some(value()?.parse()?),
            _ => bail!("{USAGE}"),
        }
    }
    Ok((ask, lines))
}

/// Run the log's command: its last `lines`, or everything as it comes until the
/// simulator ends.
async fn logs(mut cmd: tokio::process::Command, id: &str, follow: bool, lines: Option<usize>) -> Result<()> {
    use std::process::Stdio;
    if follow {
        let mut child = cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit()).spawn()?;
        let ended = async {
            while store::read_simulators().map_or(true, |s| s.get(id).is_some_and(|s| !s.stopping)) {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
        };
        tokio::select! {
            done = child.wait() => {
                let done = done?;
                if !done.success() {
                    bail!("the log ended: {done}");
                }
            }
            _ = ended => {
                let _ = child.kill().await;
                eprintln!("{id} has stopped");
            }
        }
        return Ok(());
    }
    let out = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).output().await?;
    if !out.status.success() {
        bail!("the log can't be read: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let all: Vec<&str> = text.lines().collect();
    let from = lines.map_or(0, |n| all.len().saturating_sub(n));
    use std::io::Write;
    let mut stdout = std::io::stdout().lock();
    for line in &all[from..] {
        if writeln!(stdout, "{line}").is_err() {
            break; // A reader that has had enough, like `head`.
        }
    }
    Ok(())
}
