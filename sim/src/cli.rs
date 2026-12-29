//! The commands. All are the hub's to run (`shelbi_orchestrator::simulators`);
//! nobody types them.

use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{anyhow, bail, Result};
use shelbi_state::simulators::{self as store, SimInventory};

use crate::backend::Backend;
use crate::{host, teardown};

const USAGE: &str = "\
usage: shelbi-sim devices                       the devices there are, as JSON
       shelbi-sim host <id>                     run simulator <id> of the store
       shelbi-sim cleanup <id> [--failed <why>] let go of the device of one with no host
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
        ["host", id] => {
            let backend = backend_of(backends, id)?;
            host::run(backend, id).await
        }
        ["cleanup", id] => teardown::cleanup(&*backend_of(backends, id)?, id, None).await,
        ["cleanup", id, "--failed", why] => teardown::cleanup(&*backend_of(backends, id)?, id, Some(why)).await,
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
        let one = backend.inventory().await?;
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
