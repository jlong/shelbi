//! One simulator, from start to end.
//!
//! The host takes the simulator's lock, gets its device running, and serves it
//! until it is told to end: by the store, where the hub marks the simulator
//! `stopping`, and not by a signal. A host that is killed leaves the device
//! running, and the hub launches another that takes it over.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use shelbi_proto::sim::{SimPhase, SimStatus};
use shelbi_state::simulators::{self as store, made_name, SimPaths, SimState, Simulator};
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::{watch, Notify, Semaphore};
use tokio::time::Instant;

use crate::backend::{Backend, Boot, Event, Link};
use crate::input::Input;
use crate::live::Live;
use crate::server::{self, Server};
use crate::teardown;

/// How often the store is read for word to end.
const LOOK: Duration = Duration::from_millis(500);
/// How often the device is checked to be on still.
const CHECK: Duration = Duration::from_secs(5);
/// How often the connection may be lost and made again before the device is given
/// up. One that held for [`STEADY`] starts the count over.
const RECONNECTS: u32 = 5;
const STEADY: Duration = Duration::from_secs(60);
/// How long after it was turned the screen has settled.
const TURNING: Duration = Duration::from_secs(1);
/// Left Shift, which does nothing by itself.
const HARMLESS_KEY: u32 = 225;

/// Told to end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// Let the device go.
    Stop,
    /// This process has to go, and the device stays.
    Leave,
}

/// Why the simulator doesn't go on.
enum Halt {
    End(End),
    Failed(anyhow::Error),
}

impl From<anyhow::Error> for Halt {
    fn from(e: anyhow::Error) -> Self {
        Halt::Failed(e)
    }
}

struct Host {
    backend: Arc<dyn Backend>,
    paths: SimPaths,
    /// The entry as last seen, for when the store has it no more.
    sim: Mutex<Simulator>,
    end: watch::Receiver<Option<End>>,
    status: watch::Sender<SimStatus>,
    link: watch::Sender<Option<Arc<dyn Link>>>,
}

pub async fn run(backend: Arc<dyn Backend>, id: &str) -> Result<()> {
    let paths = SimPaths::resolve(id)?;
    let Some(_lock) = teardown::own(&paths)? else {
        crate::log!("{id} has a host already");
        return Ok(());
    };
    // As it is now that nobody else has it.
    let Some(sim) = store::read_simulators()?.get(id).cloned() else {
        let _ = std::fs::remove_dir_all(&paths.dir);
        return Ok(());
    };
    if !sim.holds_device() && !sim.stopping {
        return Ok(());
    }
    crate::log!("hosting {id}: {} ({})", sim.device.name, sim.device.os);
    let (status, _) = watch::channel(SimStatus {
        id: id.to_string(),
        device: sim.device.name.clone(),
        os: sim.device.os.clone(),
        ..Default::default()
    });
    let host = Arc::new(Host {
        backend,
        end: watch_for_end(id.to_string())?,
        paths,
        sim: Mutex::new(sim),
        status,
        link: watch::Sender::new(None),
    });
    let halt = host.serve().await;
    host.finish(halt).await
}

/// Watch the store and the signals for word to end.
fn watch_for_end(id: String) -> Result<watch::Receiver<Option<End>>> {
    let (say, end) = watch::channel(None);
    let (mut term, mut int) = (signal(SignalKind::terminate())?, signal(SignalKind::interrupt())?);
    tokio::spawn(async move {
        loop {
            // A store that can't be read says nothing. One without this
            // simulator says it is nobody's now.
            if store::read_simulators().is_ok_and(|s| s.get(&id).is_none_or(|s| s.stopping)) {
                let _ = say.send(Some(End::Stop));
                return;
            }
            tokio::select! {
                _ = tokio::time::sleep(LOOK) => {}
                _ = term.recv() => break,
                _ = int.recv() => break,
            }
        }
        let _ = say.send(Some(End::Leave));
    });
    Ok(end)
}

impl Host {
    /// Get the device up and serve it for as long as it goes.
    async fn serve(self: &Arc<Self>) -> Halt {
        let refresh = Arc::new(Notify::new());
        let live = Live::start(self.link.subscribe(), refresh.clone());
        let input = Input::start(self.link.subscribe(), self.status.subscribe(), refresh.clone());
        match server::listen(&self.paths) {
            Ok(listener) => {
                let server = Server {
                    status: self.status.subscribe(),
                    live: live.clone(),
                    input: input.clone(),
                    link: self.link.subscribe(),
                    shots: Arc::new(Semaphore::new(1)),
                };
                tokio::spawn(server.run(listener));
            }
            Err(e) => return Halt::Failed(e),
        }
        tokio::spawn(self.clone().keep_screen_current(refresh));
        let halt = match self.go().await {
            Ok(never) => match never {},
            Err(halt) => halt,
        };
        // The capture first: a companion that loses its client while capturing
        // goes on for nobody.
        live.close().await;
        input.close().await;
        if let Some(link) = self.link.send_replace(None) {
            link.close().await;
        }
        halt
    }

    async fn go(&self) -> Result<std::convert::Infallible, Halt> {
        let run = self.start_device().await?;
        let udid = self.udid();
        self.unless_ended(async {
            self.backend.wait_booted(&udid).await.with_context(|| "the device didn't finish starting")
        })
        .await?;
        let tools = self.backend.support().await.tools;
        self.status.send_modify(|s| s.tools = tools);
        let mut lost = 0;
        loop {
            let link = self.unless_ended(self.backend.connect(&udid, &self.paths.dir)).await?;
            let connected = Instant::now();
            self.up(&link).await?;
            let why = tokio::select! {
                why = link.ended() => why,
                halt = self.device_gone(&udid, &run) => return Err(halt),
                end = self.ended() => return Err(Halt::End(end)),
            };
            self.link.send_replace(None);
            link.close().await;
            if self.backend.run_of(&udid).await?.as_ref() != Some(&run) {
                return Err(gone());
            }
            lost = if connected.elapsed() > STEADY { 1 } else { lost + 1 };
            if lost > RECONNECTS {
                return Err(Halt::Failed(anyhow!("the connection to the device keeps being lost: {why}")));
            }
            crate::log!("connecting again: {why}");
            tokio::time::sleep(Duration::from_millis(200) * lost).await;
        }
    }

    /// Get the device running, making it first if it is one to make, and return
    /// the run it is in. Not interrupted between doing something to the device
    /// and writing it down: what isn't written down can't be undone.
    async fn start_device(&self) -> Result<String, Halt> {
        self.backend.clear_leftovers(&self.paths.dir).await;
        if self.sim().made.is_some() && self.udid().is_empty() {
            self.make().await?;
        }
        let run = self.backend.run_of(&self.udid()).await?;
        match (run, self.sim().boot) {
            // An earlier host started it, and it is still going.
            (Some(run), Some(boot)) if run == boot => return Ok(run),
            (Some(_), Some(_)) => return Err(gone()),
            _ => {}
        }
        if let Some(end) = *self.end.borrow() {
            return Err(Halt::End(end));
        }
        let boot = self.backend.boot(&self.udid()).await?;
        if boot == Boot::AlreadyOn && self.sim().made.is_none() {
            // Someone else started it since it was picked, so it is theirs.
            crate::log!("{} is in use by someone else; making another", self.sim().device.name);
            let id = self.sim().id;
            self.record(|sim| {
                sim.made = Some(made_name(&sim.device.name, &id));
                sim.device.udid.clear();
            })?;
            self.make().await?;
            self.backend.boot(&self.udid()).await?;
        }
        let run = self.backend.run_of(&self.udid()).await?.ok_or_else(gone)?;
        self.record(|sim| sim.boot = Some(run.clone()))?;
        Ok(run)
    }

    /// Make the device the entry names, unless an earlier host did and was cut
    /// off before it could write that down.
    async fn make(&self) -> Result<()> {
        let sim = self.sim();
        let name = sim.made.context("not a device to make")?;
        let udid = match self.backend.devices().await?.into_iter().find(|d| d.name == name) {
            Some(made) => made.udid,
            None => self.backend.make(&sim.device, &name).await.context("the device couldn't be made")?,
        };
        crate::log!("made {name} ({udid})");
        self.record(|sim| sim.device.udid.clone_from(&udid))
    }

    /// The device can be used from here on.
    async fn up(&self, link: &Arc<dyn Link>) -> Result<()> {
        let screen = link.screen().await.context("the size of the screen")?;
        // The first thing sent can take seconds to arrive. Let it be this.
        if link.view().input {
            if let Err(e) = wake(&**link).await {
                crate::log!("waking the input: {e:#}");
            }
        }
        self.link.send_replace(Some(link.clone()));
        self.record(|sim| sim.state = SimState::Running)?;
        self.status.send_modify(|s| {
            s.phase = SimPhase::Running;
            s.screen = Some(screen);
            s.view = link.view();
        });
        crate::log!("running, {}", if link.view().video { "live" } else { "with screenshots" });
        Ok(())
    }

    /// Read the screen's size again whenever it may have changed, and once more
    /// when it has settled.
    async fn keep_screen_current(self: Arc<Self>, refresh: Arc<Notify>) {
        loop {
            refresh.notified().await;
            self.read_screen().await;
            tokio::time::sleep(TURNING).await;
            self.read_screen().await;
        }
    }

    async fn read_screen(&self) {
        let link = self.link.borrow().clone();
        let Some(link) = link else { return };
        match link.screen().await {
            Ok(screen) => {
                self.status.send_if_modified(|s| s.screen.replace(screen) != Some(screen));
            }
            Err(e) => crate::log!("the size of the screen: {e:#}"),
        }
    }

    /// Returns when the device isn't in the run it was started in any more.
    async fn device_gone(&self, udid: &str, run: &str) -> Halt {
        loop {
            tokio::time::sleep(CHECK).await;
            match self.backend.run_of(udid).await {
                Ok(Some(now)) if now == run => {}
                Ok(_) => return gone(),
                Err(e) => crate::log!("can't tell whether the device is on: {e:#}"),
            }
        }
    }

    /// `step`, given up when told to end.
    async fn unless_ended<T>(&self, step: impl Future<Output = Result<T>>) -> Result<T, Halt> {
        tokio::select! {
            done = step => Ok(done?),
            end = self.ended() => Err(Halt::End(end)),
        }
    }

    async fn ended(&self) -> End {
        let mut end = self.end.clone();
        let told = end.wait_for(Option::is_some).await.ok().and_then(|end| *end);
        told.unwrap_or(End::Leave)
    }

    async fn finish(&self, halt: Halt) -> Result<()> {
        // It may have been told to stop while it failed.
        let sim = self.sim();
        let done = match halt {
            Halt::End(End::Leave) => {
                crate::log!("leaving the device as it is");
                return Ok(());
            }
            Halt::End(End::Stop) => {
                self.status.send_modify(|s| s.phase = SimPhase::Stopping);
                teardown::end(&*self.backend, &sim).await
            }
            Halt::Failed(e) => {
                let reason = format!("{e:#}");
                let done = teardown::fail(&*self.backend, &sim, &reason).await;
                self.status.send_modify(|s| (s.phase, s.reason) = (SimPhase::Failed, Some(reason)));
                done
            }
        };
        let _ = std::fs::remove_file(self.paths.sock());
        // Let the clients hear it.
        tokio::time::sleep(Duration::from_millis(100)).await;
        done
    }

    fn sim(&self) -> Simulator {
        self.sim.lock().unwrap().clone()
    }

    fn udid(&self) -> String {
        self.sim().device.udid
    }

    /// Write down a change to the entry, here and in the store. An entry that is
    /// gone from the store is still changed here, to let the device go by.
    fn record(&self, change: impl Fn(&mut Simulator)) -> Result<()> {
        change(&mut self.sim.lock().unwrap());
        store::update_simulator(&self.sim().id, change)?;
        Ok(())
    }
}

fn gone() -> Halt {
    Halt::Failed(anyhow!("the device was shut down by someone else"))
}

async fn wake(link: &dyn Link) -> Result<()> {
    let mut stream = link.open_input().await?;
    for down in [true, false] {
        stream.send(Event::Key { code: HARMLESS_KEY, down }).await?;
    }
    stream.finish().await
}
