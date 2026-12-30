//! Where the window's simulator panes get their simulators: this machine's
//! store and tools ([`shelbi_orchestrator::simulators`]), or a test's fakes.
//! Every call blocks (a file read, or the tools, which take a fraction of a
//! second): never on the UI thread.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::App;
use shelbi_app::panes::sim_menu::SimMenuFacts;
use shelbi_state::awareness::JobPlace;
use shelbi_state::simulators::{SimState, Simulator};

/// Why a start didn't happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartRefused {
    /// `simulators: limit:` is unset: setup first.
    NeedsSetup,
    /// Anything else, said for the user.
    Other(String),
}

/// What a simulator pane finds when it looks for its simulator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// Its host listens at `sock`.
    Here { sock: PathBuf },
    /// It is in the store but its host isn't up yet (just started).
    Starting,
    /// It ended: why, for the pane to say.
    Gone(String),
}

/// See the module docs.
pub trait Simulators: Send + Sync {
    /// The split menu's Simulator › rows.
    fn menu_facts(&self) -> SimMenuFacts;
    /// Whether `simulators: limit:` is unset, so opening one sets them up
    /// first. A config read.
    fn needs_setup(&self) -> bool;
    /// Every simulator Shelbi has here (Simulators…).
    fn list(&self) -> Result<Vec<Simulator>, String>;
    /// Start `device` for `project`, its pill on the pane at `place` (the one
    /// it was opened from). Returns its id once its host is launched; the
    /// device takes a while more.
    fn start(&self, project: &str, device: &str, place: JobPlace) -> Result<Simulator, StartRefused>;
    /// Opened in a pane of `project` from the pane at `place`: give
    /// simulator `id` its pill there, unless it has one already, on a pane
    /// that is `known` (this window's) or a worker's
    /// ([`shelbi_app::panes::sim_pills::adopt`]).
    fn pill_on(&self, project: &str, id: &str, place: JobPlace, known: Vec<String>) -> Result<(), String>;
    /// A picture of simulator `id`'s screen now, as a PNG, and how many
    /// degrees clockwise the device is turned.
    fn screenshot(&self, id: &str) -> Result<(Vec<u8>, u16), String>;
    /// Where simulator `id` is.
    fn find(&self, id: &str) -> Found;
    /// Stop it. Returns once that is under way.
    fn stop(&self, id: &str) -> Result<(), String>;
    /// Show it in Apple's Simulator app too.
    fn open_in_simulator(&self, id: &str) -> Result<(), String>;
}

/// A test's [`Simulators`].
#[cfg(any(test, feature = "visual-check"))]
pub struct TestSims(pub Arc<dyn Simulators>);

#[cfg(any(test, feature = "visual-check"))]
impl gpui::Global for TestSims {}

/// The window's simulators: a test's, else this machine's. A test that set
/// none has none, and never asks the tools.
pub fn sims(cx: &App) -> Arc<dyn Simulators> {
    #[cfg(any(test, feature = "visual-check"))]
    if let Some(t) = cx.try_global::<TestSims>() {
        return t.0.clone();
    }
    if cfg!(any(test, feature = "visual-check")) {
        let _ = cx;
        return Arc::new(NoSims);
    }
    Arc::new(LiveSims)
}

/// No simulators, and nothing asked.
pub struct NoSims;

impl Simulators for NoSims {
    fn menu_facts(&self) -> SimMenuFacts {
        SimMenuFacts::unavailable("Simulators aren't available here.")
    }

    fn needs_setup(&self) -> bool {
        false
    }

    fn list(&self) -> Result<Vec<Simulator>, String> {
        Ok(Vec::new())
    }

    fn start(&self, _: &str, _: &str, _: JobPlace) -> Result<Simulator, StartRefused> {
        Err(StartRefused::Other("Simulators aren't available here.".into()))
    }

    fn pill_on(&self, _: &str, _: &str, _: JobPlace, _: Vec<String>) -> Result<(), String> {
        Ok(())
    }

    fn screenshot(&self, _: &str) -> Result<(Vec<u8>, u16), String> {
        Err("Simulators aren't available here.".into())
    }

    fn find(&self, id: &str) -> Found {
        Found::Gone(format!("{id} isn't running."))
    }

    fn stop(&self, _: &str) -> Result<(), String> {
        Ok(())
    }

    fn open_in_simulator(&self, _: &str) -> Result<(), String> {
        Err("Simulators aren't available here.".into())
    }
}

/// This machine's.
pub struct LiveSims;

impl Simulators for LiveSims {
    fn menu_facts(&self) -> SimMenuFacts {
        use shelbi_orchestrator::simulators as sims;
        let listed = match sims::list() {
            Ok(list) => list,
            Err(e) => return SimMenuFacts::unavailable(e.to_string()),
        };
        let inventory = sims::inventory().map_err(|e| e.to_string());
        SimMenuFacts::new(&listed, inventory.as_ref().map_err(String::clone))
    }

    fn needs_setup(&self) -> bool {
        shelbi_state::load_user_config().ok().and_then(|c| c.simulators.limit).is_none()
    }

    fn list(&self) -> Result<Vec<Simulator>, String> {
        shelbi_orchestrator::simulators::list().map_err(|e| e.to_string())
    }

    fn start(&self, project: &str, device: &str, place: JobPlace) -> Result<Simulator, StartRefused> {
        use shelbi_orchestrator::simulators::{self as sims, SimError, StartSim};
        let machine = shelbi_state::load_project(project)
            .ok()
            .map_or_else(|| "local".to_string(), |p| sims::local_machine(&p));
        let req = StartSim {
            project: project.to_string(),
            machine,
            device: device.to_string(),
            started_by: None,
            started_in: Some(place),
        };
        sims::start(&req).map_err(|e| match e {
            SimError::NeedsSetup { .. } => StartRefused::NeedsSetup,
            other => StartRefused::Other(other.to_string()),
        })
    }

    fn find(&self, id: &str) -> Found {
        let Ok(sim) = shelbi_orchestrator::simulators::find(id) else {
            return Found::Gone(format!("{id} has ended."));
        };
        if sim.stopping {
            return Found::Gone(format!("{id} was stopped."));
        }
        if let SimState::Failed { reason } = &sim.state {
            return Found::Gone(format!("{id} failed: {reason}"));
        }
        match sim.paths() {
            Ok(paths) if paths.host_alive() => Found::Here { sock: paths.sock() },
            Ok(_) => Found::Starting,
            Err(e) => Found::Gone(e.to_string()),
        }
    }

    fn stop(&self, id: &str) -> Result<(), String> {
        shelbi_orchestrator::simulators::stop(id).map_err(|e| e.to_string())
    }

    fn pill_on(&self, project: &str, id: &str, place: JobPlace, known: Vec<String>) -> Result<(), String> {
        let known = |pane: &str| known.iter().any(|k| k == pane);
        shelbi_state::simulators::update_simulator(id, |sim| {
            shelbi_app::panes::sim_pills::adopt(sim, project, place, &known);
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    #[cfg(unix)]
    fn screenshot(&self, id: &str) -> Result<(Vec<u8>, u16), String> {
        use shelbi_orchestrator::{sim_client::SimClient, simulators as sims};
        let sim = sims::running(id).map_err(|e| e.to_string())?;
        let mut client = SimClient::connect(&sim, "app").map_err(|e| e.to_string())?;
        client.ready().map_err(|e| e.to_string())?;
        let png = client.screenshot().map_err(|e| e.to_string())?;
        let turn = client.status().screen.as_ref().map_or(0, |s| s.turn);
        Ok((png, turn))
    }

    #[cfg(not(unix))]
    fn screenshot(&self, _: &str) -> Result<(Vec<u8>, u16), String> {
        Err("Simulators run on a Mac.".into())
    }

    fn open_in_simulator(&self, id: &str) -> Result<(), String> {
        let sim = shelbi_orchestrator::simulators::find(id).map_err(|e| e.to_string())?;
        let udid = sim.device.udid.clone();
        let status = shelbi_core::platform::command("open")
            .args(["-a", "Simulator", "--args", "-CurrentDeviceUDID", &udid])
            .status()
            .map_err(|e| format!("Couldn't open Simulator: {e}"))?;
        status.success().then_some(()).ok_or_else(|| "Simulator didn't open.".to_string())
    }
}
