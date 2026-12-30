//! Letting a simulator's device go.
//!
//! This is the only code that stops or deletes a device, and [`let_go`] is where
//! it is decided. The two fields it goes by are [`Simulator::made`] and
//! [`Simulator::boot`]; `shelbi_state::simulators` says what they prove. Devices
//! that were left behind have no entry, and [`clear_leftovers`] ends those.

use std::time::Duration;

use anyhow::{Context, Result};
use shelbi_core::platform::{self, LockKind};
use shelbi_state::simulators::{self as store, SimPaths, SimState, Simulator};

use crate::backend::Backend;

/// Let go of the device of `sim`. Shuts down and deletes one Shelbi made. One it
/// didn't make is shut down only if it is still in the run Shelbi started, and
/// otherwise isn't touched: someone else has started it since, or it was never
/// Shelbi's.
async fn let_go(backend: &dyn Backend, sim: &Simulator) -> Result<()> {
    let udid = &sim.device.udid;
    if let Some(made) = &sim.made {
        // With no id yet, the making of it was cut short. If it got made, it has
        // the name written down for it.
        if let Some(udid) = backend.made(made, udid).await? {
            backend.shutdown(&udid).await?;
            backend.delete(&udid).await?;
            crate::log!("deleted {made} ({udid})");
        }
        return Ok(());
    }
    let Some(boot) = &sim.boot else { return Ok(()) };
    if backend.run_of(udid).await?.as_ref() == Some(boot) {
        backend.shutdown(udid).await?;
        crate::log!("shut down {} ({udid})", sim.device.name);
    } else {
        crate::log!("{} ({udid}) isn't in the run Shelbi started; leaving it as it is", sim.device.name);
    }
    Ok(())
}

/// End what earlier runs left behind: what the connection of the simulator whose
/// directory is `dir` started, and devices Shelbi made that no simulator has any
/// more. What can't be ended now is found again by the next to start.
pub async fn clear_leftovers(backend: &dyn Backend, dir: &std::path::Path) {
    backend.clear_leftovers(dir).await;
    let left = backend.leftovers().await.unwrap_or_else(|e| {
        crate::log!("can't tell what was left behind: {e:#}");
        Vec::new()
    });
    for udid in left {
        let gone = match backend.shutdown(&udid).await {
            Ok(()) => backend.delete(&udid).await,
            e => e,
        };
        match gone {
            Ok(()) => crate::log!("deleted {udid}, which was left behind"),
            Err(e) => crate::log!("{udid} was left behind and can't be deleted: {e:#}"),
        }
    }
}

/// End `sim`: let its device go and take it out of the store. When the device
/// can't be let go the entry stays, `stopping`, for the hub to try again.
pub async fn end(backend: &dyn Backend, sim: &Simulator) -> Result<()> {
    persistently(backend, sim).await?;
    // The entry before the folder, which has the lock that says a host is up:
    // an entry without one looks like its host died, and gets another cleanup.
    store::update_simulators(|s| {
        s.simulators.retain(|s| s.id != sim.id);
        Ok(())
    })?;
    if let Ok(paths) = sim.paths() {
        remove_folder(&paths);
    }
    Ok(())
}

/// Remove the folder of a simulator the store doesn't have. Ids aren't used
/// again, so nobody else comes to need it.
pub fn remove_folder(paths: &SimPaths) {
    match std::fs::remove_dir_all(&paths.dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            crate::log!("couldn't remove {}: {e}", paths.dir.display());
        }
        _ => {}
    }
}

/// Give `sim` up: let its device go, and keep the entry to say why. An entry
/// whose device couldn't be let go keeps the proof that it is Shelbi's, for when
/// the entry itself is ended.
pub async fn fail(backend: &dyn Backend, sim: &Simulator, reason: &str) -> Result<()> {
    crate::log!("failed: {reason}");
    let let_go = persistently(backend, sim).await;
    store::update_simulator(&sim.id, |s| {
        s.state = SimState::Failed { reason: reason.to_string() };
        if let_go.is_ok() {
            (s.made, s.boot) = (None, None);
            s.device.udid.clear();
        }
    })?;
    let_go
}

/// [`let_go`], a few times: the tools fail now and then under load.
async fn persistently(backend: &dyn Backend, sim: &Simulator) -> Result<()> {
    let mut tries = 3;
    loop {
        tries -= 1;
        match let_go(backend, sim).await {
            Err(e) if tries > 0 => {
                crate::log!("couldn't let the device go, trying again: {e:#}");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            done => return done,
        }
    }
}

/// `shelbi-sim cleanup`: end a simulator that has no host, or with `failed` give
/// it up. One that has a host after all is left to it.
pub async fn cleanup(backend: &dyn Backend, id: &str, failed: Option<&str>) -> Result<()> {
    let paths = SimPaths::resolve(id)?;
    let Some(_lock) = own(&paths)? else { return Ok(()) };
    // As it is now that nobody else has it.
    let store = store::read_simulators()?;
    let Some(sim) = store.get(id) else {
        remove_folder(&paths);
        return Ok(());
    };
    clear_leftovers(backend, &paths.dir).await;
    match failed {
        _ if sim.stopping => end(backend, sim).await,
        Some(why) => fail(backend, sim, why).await,
        None => Ok(()),
    }
}

/// Take a simulator for this process, for as long as the file is kept. `None`
/// when another has it.
pub fn own(paths: &SimPaths) -> Result<Option<std::fs::File>> {
    shelbi_state::ensure_dir(&paths.dir)?;
    let lock = std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(paths.lock());
    let lock = lock.with_context(|| paths.lock().display().to_string())?;
    // Someone asking whether it is held holds it for a moment themselves.
    for _ in 0..20 {
        if platform::try_lock_file(&lock, LockKind::Exclusive)? {
            return Ok(Some(lock));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Ok(None)
}
