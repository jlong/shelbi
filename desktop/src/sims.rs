//! Where the window's simulator panes get their simulators: this machine's
//! store and tools ([`shelbi_orchestrator::simulators`]), a project's other
//! machines through the hub's relay to each (`sim-relay`,
//! [`shelbi_orchestrator::sim_far`]), a remote window's host through the
//! window's own link to it ([`FarHubSims`]), or a test's fakes. Every call
//! blocks (a file read, the tools, or a relay's answer): never on the UI
//! thread.
//!
//! A simulator goes by where it runs ([`SimOn`]: its project and, when it
//! isn't the hub, the machine) and its id in that machine's store.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::App;
use shelbi_app::panes::sim_menu::SimMenuFacts;
use shelbi_app::remote_window::bare_host;
use shelbi_app::sim_remote::{self, SimOn, SimRef, SimReply, SimRequest};
use shelbi_client::Transport;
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
    /// It runs on another machine: [`Simulators::attach`] reaches it.
    There,
    /// It is in the store but its host isn't up yet (just started).
    Starting,
    /// It ended: why, for the pane to say.
    Gone(String),
}

/// Why [`Simulators::attach`] didn't reach a simulator on another machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachFailed {
    /// The machine can't be reached now: the pane tries again.
    Unreachable(String),
    /// Its host isn't up yet (just started).
    Starting,
    /// It answered: the simulator isn't there, or its Shelbi can't show it.
    Refused(String),
}

/// Everything Simulators… lists: this machine's, and those heard of on other
/// machines, by machine name.
pub type Listed = (Vec<Simulator>, Vec<(String, Simulator)>);

/// See the module docs.
pub trait Simulators: Send + Sync {
    /// The split menu's Simulator › rows, for a pane of `on`'s project on its
    /// machine.
    fn menu_facts(&self, on: &SimOn) -> SimMenuFacts;
    /// Whether `simulators: limit:` is unset on `on`'s machine, so opening
    /// one sets them up first. A config read here; another machine's is its
    /// own, and its start says so.
    fn needs_setup(&self, on: &SimOn) -> bool;
    /// Every simulator Shelbi has (Simulators…), from a window on `project`.
    fn list(&self, project: &str) -> Result<Listed, String>;
    /// Start `device` there, its pill on the pane at `place` (the one it was
    /// opened from). Returns it once its host is launched; the device takes a
    /// while more.
    fn start(&self, on: &SimOn, device: &str, place: JobPlace) -> Result<Simulator, StartRefused>;
    /// Opened in a pane from the pane at `place`: give `sim` its pill there,
    /// unless it has one already, on a pane that is `known` (this window's)
    /// or a worker's ([`shelbi_app::panes::sim_pills::adopt`]).
    fn pill_on(&self, sim: &SimRef, place: JobPlace, known: Vec<String>) -> Result<(), String>;
    /// A picture of its screen now, as a PNG, and how many degrees clockwise
    /// the device is turned.
    fn screenshot(&self, sim: &SimRef) -> Result<(Vec<u8>, u16), String>;
    /// Where it is.
    fn find(&self, sim: &SimRef) -> Found;
    /// A stream to its host on another machine ([`Found::There`]), paced by
    /// that machine's relay.
    fn attach(&self, sim: &SimRef) -> Result<Box<dyn Transport>, AttachFailed> {
        Err(AttachFailed::Refused(format!("{} isn't on another machine.", sim.name())))
    }
    /// Stop it. Returns once that is under way.
    fn stop(&self, sim: &SimRef) -> Result<(), String>;
    /// Show it in Apple's Simulator app too.
    fn open_in_simulator(&self, sim: &SimRef) -> Result<(), String>;
    /// The host a remote tab's simulators are on, for the user, when these are
    /// one's: its panes reconnect as another machine's do, and its menus name
    /// it.
    fn far_host(&self) -> Option<String> {
        None
    }
}

/// A test's [`Simulators`].
#[cfg(any(test, feature = "visual-check"))]
pub struct TestSims(pub Arc<dyn Simulators>);

#[cfg(any(test, feature = "visual-check"))]
impl gpui::Global for TestSims {}

/// The simulators of a pane set on `machine`: a remote tab's are its host's,
/// over the window's own link, unless a test set some.
pub fn sims_on(cx: &App, machine: &crate::panes::set::PaneMachine) -> Arc<dyn Simulators> {
    match machine {
        crate::panes::set::PaneMachine::Remote(far) if !set_by_test(cx) => {
            Arc::new(FarHubSims { host: far.host.clone(), sessions: far.sessions.clone() })
        }
        _ => sims(cx),
    }
}

/// The simulators of a remote tab whose link isn't up yet: none can be had,
/// and this machine's aren't its.
pub fn sims_awaiting(cx: &App, host: &str) -> Arc<dyn Simulators> {
    if set_by_test(cx) {
        return sims(cx);
    }
    Arc::new(NoSims { why: format!("This window isn't connected to {} yet.", bare_host(host)), host: Some(bare_host(host).into()) })
}

/// Whether a test set the simulators.
fn set_by_test(cx: &App) -> bool {
    #[cfg(any(test, feature = "visual-check"))]
    return cx.try_global::<TestSims>().is_some();
    #[cfg(not(any(test, feature = "visual-check")))]
    {
        let _ = cx;
        false
    }
}

/// The window's simulators: a test's, else this machine's. A test that set
/// none has none, and never asks the tools.
pub fn sims(cx: &App) -> Arc<dyn Simulators> {
    #[cfg(any(test, feature = "visual-check"))]
    if let Some(t) = cx.try_global::<TestSims>() {
        return t.0.clone();
    }
    if cfg!(any(test, feature = "visual-check")) {
        let _ = cx;
        return Arc::new(NoSims { why: "Simulators aren't available here.".into(), host: None });
    }
    Arc::new(LiveSims)
}

/// No simulators, and nothing asked: `why`.
pub struct NoSims {
    why: String,
    /// The remote tab's host, when it is one's.
    host: Option<String>,
}

impl Simulators for NoSims {
    fn menu_facts(&self, _: &SimOn) -> SimMenuFacts {
        SimMenuFacts::unavailable(self.why.clone())
    }

    fn needs_setup(&self, _: &SimOn) -> bool {
        false
    }

    fn list(&self, _: &str) -> Result<Listed, String> {
        match &self.host {
            Some(_) => Err(self.why.clone()),
            None => Ok(Default::default()),
        }
    }

    fn start(&self, _: &SimOn, _: &str, _: JobPlace) -> Result<Simulator, StartRefused> {
        Err(StartRefused::Other(self.why.clone()))
    }

    fn pill_on(&self, _: &SimRef, _: JobPlace, _: Vec<String>) -> Result<(), String> {
        Ok(())
    }

    fn screenshot(&self, _: &SimRef) -> Result<(Vec<u8>, u16), String> {
        Err(self.why.clone())
    }

    fn find(&self, sim: &SimRef) -> Found {
        match &self.host {
            Some(_) => Found::There,
            None => Found::Gone(format!("{} isn't running.", sim.name())),
        }
    }

    fn attach(&self, _: &SimRef) -> Result<Box<dyn Transport>, AttachFailed> {
        Err(AttachFailed::Unreachable(self.why.clone()))
    }

    fn stop(&self, _: &SimRef) -> Result<(), String> {
        match &self.host {
            Some(_) => Err(self.why.clone()),
            None => Ok(()),
        }
    }

    fn open_in_simulator(&self, _: &SimRef) -> Result<(), String> {
        Err(self.why.clone())
    }

    fn far_host(&self) -> Option<String> {
        self.host.clone()
    }
}

/// This machine's, and its projects' other machines' through the hub.
pub struct LiveSims;

/// What `answer` comes to for a request that wants [`SimReply::Done`].
fn done(answer: Result<SimReply, String>) -> Result<(), String> {
    match answer? {
        SimReply::Done => Ok(()),
        other => Err(not_said(other)),
    }
}

/// Why an answer isn't the one asked for.
fn not_said(answer: SimReply) -> String {
    match answer {
        SimReply::Failed { message } => message,
        _ => sim_remote::UNKNOWN_ANSWER.into(),
    }
}

/// What a machine's answer to a start comes to.
fn started(machine: &str, answer: Result<SimReply, String>) -> Result<Simulator, StartRefused> {
    match answer.map_err(StartRefused::Other)? {
        SimReply::Started { simulator } => Ok(*simulator),
        SimReply::NeedsSetup => Err(StartRefused::Other(sim_remote::needs_setup_there(machine))),
        other => Err(StartRefused::Other(not_said(other))),
    }
}

/// What a machine's answer to Menu comes to, for the Simulator › rows of a
/// pane of `project`: its relay there opens only the project's own, so only
/// those are offered. It sends no others; a Shelbi there from before that
/// sends every project's, whose devices are taken.
fn menu_of(project: &str, answer: Result<SimReply, String>) -> SimMenuFacts {
    match answer {
        Ok(SimReply::Menu { simulators, inventory, why }) => {
            let inventory = inventory.ok_or_else(|| why.unwrap_or_else(|| "The simulator tools couldn't be asked.".into()));
            SimMenuFacts::new_in(Some(project), &simulators, inventory.as_ref().map_err(String::clone))
        }
        Ok(other) => SimMenuFacts::unavailable(not_said(other)),
        Err(why) => SimMenuFacts::unavailable(why),
    }
}

/// What a machine's listing says of `id` there: where a pane finds it.
fn found_in(sim: &SimRef, answer: Result<SimReply, String>) -> Found {
    let name = sim.name();
    match answer {
        Ok(SimReply::Listed { simulators, .. }) => match simulators.into_iter().find(|s| s.id == sim.id) {
            None => Found::Gone(format!("{name} has ended.")),
            Some(s) if s.stopping => Found::Gone(format!("{name} was stopped.")),
            Some(Simulator { state: SimState::Failed { reason }, .. }) => Found::Gone(format!("{name} failed: {reason}")),
            Some(_) => Found::There,
        },
        // Unreachable, or an older Shelbi: attaching says which.
        _ => Found::There,
    }
}

/// What a machine's listing says when [`Simulators::screenshot`] asks one on
/// another machine: a picture through its host, as a pane gets it.
fn far_screenshot(transport: Box<dyn Transport>, sim: &SimRef) -> Result<(Vec<u8>, u16), String> {
    use shelbi_proto::sim::{decode, ClientMessage, HostMessage, SimFrame, SIM_PROTOCOL_VERSION};
    use std::io::{Read, Write};
    let (mut reader, mut writer, _shutdown) = transport.split().map_err(|e| e.to_string())?;
    for message in [
        ClientMessage::Hello { version: SIM_PROTOCOL_VERSION, client: "app".into() },
        ClientMessage::Screenshot { seq: 1 },
    ] {
        let frame = SimFrame::Client(message).encode().map_err(|e| e.to_string())?;
        writer.write_all(&frame).map_err(|e| e.to_string())?;
    }
    writer.flush().map_err(|e| e.to_string())?;
    let (mut buf, mut more, mut turn) = (Vec::new(), vec![0u8; 64 * 1024], 0u16);
    loop {
        while let Some((frame, taken)) = decode(&buf).map_err(|e| e.to_string())? {
            buf.drain(..taken);
            match frame {
                Some(SimFrame::Host(HostMessage::Hello { status, .. } | HostMessage::Status { status })) => {
                    turn = status.screen.map_or(turn, |s| s.turn);
                }
                Some(SimFrame::Image(image)) if image.seq == 1 => return Ok((image.png, turn)),
                Some(SimFrame::Host(HostMessage::Refused { seq: 1, error })) => return Err(error),
                _ => {}
            }
        }
        match reader.read(&mut more) {
            Ok(0) => return Err(format!("{} closed the connection.", sim.name())),
            Ok(n) => buf.extend_from_slice(&more[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// Apple's Simulator shows only the Mac it runs on.
fn not_here(sim: &SimRef) -> String {
    let machine = sim.on.machine.as_deref().unwrap_or("its machine");
    format!("{} runs on {machine}: open Apple's Simulator there to see it in it.", sim.name())
}

impl Simulators for LiveSims {
    fn menu_facts(&self, on: &SimOn) -> SimMenuFacts {
        use shelbi_orchestrator::simulators as sims;
        if let Some(machine) = &on.machine {
            let answer = shelbi_orchestrator::sim_far::ask(&on.project, machine, &SimRequest::Menu);
            return menu_of(&on.project, answer).on(Some(machine.clone()));
        }
        let listed = match sims::list() {
            Ok(list) => list,
            Err(e) => return SimMenuFacts::unavailable(e.to_string()),
        };
        let inventory = sims::inventory().map_err(|e| e.to_string());
        SimMenuFacts::new(&listed, inventory.as_ref().map_err(String::clone))
    }

    fn needs_setup(&self, on: &SimOn) -> bool {
        on.machine.is_none() && shelbi_state::load_user_config().ok().and_then(|c| c.simulators.limit).is_none()
    }

    fn list(&self, _: &str) -> Result<Listed, String> {
        let here = shelbi_orchestrator::simulators::list().map_err(|e| e.to_string())?;
        Ok((here, shelbi_state::simulators::all_far_simulators()))
    }

    fn start(&self, on: &SimOn, device: &str, place: JobPlace) -> Result<Simulator, StartRefused> {
        use shelbi_orchestrator::simulators::{self as sims, SimError, StartSim};
        if let Some(machine) = &on.machine {
            let start = SimRequest::Start { device: device.to_string(), started_in: Some(place) };
            let answer = shelbi_orchestrator::sim_far::ask(&on.project, machine, &start);
            return started(machine, answer).map(|s| Simulator { machine: machine.clone(), ..s });
        }
        let machine = shelbi_state::load_project(&on.project)
            .ok()
            .map_or_else(|| "local".to_string(), |p| sims::local_machine(&p));
        let req = StartSim {
            project: on.project.clone(),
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

    fn find(&self, sim: &SimRef) -> Found {
        if let Some(machine) = &sim.on.machine {
            let listed = shelbi_orchestrator::sim_far::ask(&sim.on.project, machine, &SimRequest::List { care: false });
            return found_in(sim, listed);
        }
        let id = &sim.id;
        let Ok(found) = shelbi_orchestrator::simulators::find(id) else {
            return Found::Gone(format!("{id} has ended."));
        };
        if found.stopping {
            return Found::Gone(format!("{id} was stopped."));
        }
        if let SimState::Failed { reason } = &found.state {
            return Found::Gone(format!("{id} failed: {reason}"));
        }
        match found.paths() {
            Ok(paths) if paths.host_alive() => Found::Here { sock: paths.sock() },
            Ok(_) => Found::Starting,
            Err(e) => Found::Gone(e.to_string()),
        }
    }

    fn attach(&self, sim: &SimRef) -> Result<Box<dyn Transport>, AttachFailed> {
        use shelbi_orchestrator::sim_far::{self, AttachError};
        let Some(machine) = &sim.on.machine else {
            return Err(AttachFailed::Refused(format!("{} is on this Mac.", sim.id)));
        };
        match sim_far::attach(&sim.on.project, machine, &sim.id) {
            Ok(stream) => Ok(Box::new(stream)),
            Err(AttachError::Unreachable(why)) => Err(AttachFailed::Unreachable(why)),
            Err(AttachError::Refused(why)) if why == sim_remote::HOST_NOT_UP => Err(AttachFailed::Starting),
            Err(AttachError::Refused(why)) => Err(AttachFailed::Refused(why)),
        }
    }

    fn stop(&self, sim: &SimRef) -> Result<(), String> {
        match &sim.on.machine {
            Some(machine) => {
                done(shelbi_orchestrator::sim_far::ask(&sim.on.project, machine, &SimRequest::Stop { id: sim.id.clone() }))
            }
            None => shelbi_orchestrator::simulators::stop(&sim.id).map_err(|e| e.to_string()),
        }
    }

    fn pill_on(&self, sim: &SimRef, place: JobPlace, known: Vec<String>) -> Result<(), String> {
        if let Some(machine) = &sim.on.machine {
            let pill = SimRequest::PillOn { id: sim.id.clone(), place, known };
            return done(shelbi_orchestrator::sim_far::ask(&sim.on.project, machine, &pill));
        }
        let known = |pane: &str| known.iter().any(|k| k == pane);
        shelbi_state::simulators::update_simulator(&sim.id, |s| {
            shelbi_app::panes::sim_pills::adopt(s, &sim.on.project, place, &known);
        })
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    #[cfg(unix)]
    fn screenshot(&self, sim: &SimRef) -> Result<(Vec<u8>, u16), String> {
        use shelbi_orchestrator::{sim_client::SimClient, simulators as sims};
        if sim.on.machine.is_some() {
            let transport = self.attach(sim).map_err(|e| match e {
                AttachFailed::Unreachable(why) | AttachFailed::Refused(why) => why,
                AttachFailed::Starting => format!("{} is still starting.", sim.name()),
            })?;
            return far_screenshot(transport, sim);
        }
        let found = sims::running(&sim.id).map_err(|e| e.to_string())?;
        let mut client = SimClient::connect(&found, "app").map_err(|e| e.to_string())?;
        client.ready().map_err(|e| e.to_string())?;
        let png = client.screenshot().map_err(|e| e.to_string())?;
        let turn = client.status().screen.as_ref().map_or(0, |s| s.turn);
        Ok((png, turn))
    }

    #[cfg(not(unix))]
    fn screenshot(&self, _: &SimRef) -> Result<(Vec<u8>, u16), String> {
        Err("Simulators run on a Mac.".into())
    }

    fn open_in_simulator(&self, sim: &SimRef) -> Result<(), String> {
        if sim.on.machine.is_some() {
            return Err(not_here(sim));
        }
        let found = shelbi_orchestrator::simulators::find(&sim.id).map_err(|e| e.to_string())?;
        let udid = found.device.udid.clone();
        let status = shelbi_core::platform::command("open")
            .args(["-a", "Simulator", "--args", "-CurrentDeviceUDID", &udid])
            .status()
            .map_err(|e| format!("Couldn't open Simulator: {e}"))?;
        status.success().then_some(()).ok_or_else(|| "Simulator didn't open.".to_string())
    }
}

/// A remote window's: its host's simulators, and its host's other machines'
/// through the host, over the window's link (the relay's `simulator`
/// service). The host keeps them, and says which are the project's; this only
/// asks.
pub struct FarHubSims {
    pub host: String,
    pub sessions: Arc<shelbi_app::session::remote::RemoteSessionConnector>,
}

impl FarHubSims {
    fn open(&self, on: &SimOn, attach: Option<&str>) -> Result<shelbi_client::RelayStream, AttachFailed> {
        use shelbi_app::session::ConnectFailure;
        let service = shelbi_proto::RelayService::Simulator {
            project: on.project.clone(),
            machine: on.machine.clone(),
            attach: attach.map(str::to_string),
        };
        self.sessions.open_simulator(service).map_err(|e| match e {
            ConnectFailure::Unreachable(why) => AttachFailed::Unreachable(why),
            ConnectFailure::Message(why) if why == sim_remote::HOST_NOT_UP => AttachFailed::Starting,
            ConnectFailure::Message(why) => AttachFailed::Refused(why),
            _ => AttachFailed::Refused(format!("{}'s Shelbi didn't show its simulators.", self.name())),
        })
    }

    fn ask(&self, on: &SimOn, request: &SimRequest) -> Result<SimReply, String> {
        let stream = self.open(on, None).map_err(|e| match e {
            AttachFailed::Unreachable(why) | AttachFailed::Refused(why) => why,
            AttachFailed::Starting => sim_remote::HOST_NOT_UP.to_string(),
        })?;
        sim_remote::ask(stream, request).map_err(|e| sim_remote::failure(self.machine(on), &e))
    }

    /// The host, for the user: without the `user@` they typed.
    fn name(&self) -> &str {
        bare_host(&self.host)
    }

    /// The machine `on` names, for the user: the host when none.
    fn machine<'a>(&'a self, on: &'a SimOn) -> &'a str {
        on.machine.as_deref().unwrap_or(self.name())
    }
}

impl Simulators for FarHubSims {
    fn menu_facts(&self, on: &SimOn) -> SimMenuFacts {
        menu_of(&on.project, self.ask(on, &SimRequest::Menu)).on(on.machine.clone()).on_host(self.name())
    }

    fn needs_setup(&self, _: &SimOn) -> bool {
        false
    }

    /// The project's, on the host and on the machines the host reaches: a
    /// remote window's are its project's.
    fn list(&self, project: &str) -> Result<Listed, String> {
        match self.ask(&SimOn::new(project, None), &SimRequest::List { care: false })? {
            SimReply::Listed { simulators, elsewhere } => {
                Ok((simulators, elsewhere.into_iter().map(|s| (s.machine.clone(), s)).collect()))
            }
            other => Err(not_said(other)),
        }
    }

    fn start(&self, on: &SimOn, device: &str, place: JobPlace) -> Result<Simulator, StartRefused> {
        let start = SimRequest::Start { device: device.to_string(), started_in: Some(place) };
        started(self.machine(on), self.ask(on, &start))
    }

    fn pill_on(&self, sim: &SimRef, place: JobPlace, known: Vec<String>) -> Result<(), String> {
        done(self.ask(&sim.on, &SimRequest::PillOn { id: sim.id.clone(), place, known }))
    }

    fn screenshot(&self, sim: &SimRef) -> Result<(Vec<u8>, u16), String> {
        let transport = self.attach(sim).map_err(|e| match e {
            AttachFailed::Unreachable(why) | AttachFailed::Refused(why) => why,
            AttachFailed::Starting => format!("{} is still starting.", sim.name()),
        })?;
        far_screenshot(transport, sim)
    }

    fn find(&self, sim: &SimRef) -> Found {
        found_in(sim, self.ask(&sim.on, &SimRequest::List { care: false }))
    }

    fn attach(&self, sim: &SimRef) -> Result<Box<dyn Transport>, AttachFailed> {
        Ok(Box::new(self.open(&sim.on, Some(&sim.id))?))
    }

    fn stop(&self, sim: &SimRef) -> Result<(), String> {
        done(self.ask(&sim.on, &SimRequest::Stop { id: sim.id.clone() }))
    }

    fn far_host(&self) -> Option<String> {
        Some(self.name().to_string())
    }

    fn open_in_simulator(&self, sim: &SimRef) -> Result<(), String> {
        let machine = self.machine(&sim.on).to_string();
        Err(not_here(&SimRef { on: SimOn { machine: Some(machine), ..sim.on.clone() }, ..sim.clone() }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_state::simulators::{ListedDevice, SimDevice, SimInventory, SimPlatform};

    fn sim(id: &str, project: &str, udid: &str) -> Simulator {
        Simulator {
            id: id.into(),
            project: project.into(),
            machine: "this machine".into(),
            platform: SimPlatform::Ios,
            device: SimDevice { udid: udid.into(), name: "iPhone 17".into(), os: "iOS 26.3".into(), ..Default::default() },
            made: None,
            boot: None,
            state: SimState::Running,
            stopping: false,
            started_by: None,
            started_in: None,
            in_review: false,
            started_at: chrono::Utc::now(),
            launched_at: chrono::Utc::now(),
            relaunches: 0,
        }
    }

    /// mac2's relay opens a pane of `demo` only `demo`'s simulators: `web`'s
    /// isn't offered, and its device isn't offered as free either.
    #[test]
    fn another_machines_menu_offers_only_what_its_relay_opens() {
        let held = sim("s3", "web", "A");
        let device = ListedDevice { platform: SimPlatform::Ios, device: held.device.clone(), in_use: true, copy_only: false };
        let inventory = SimInventory { devices: vec![device], ..Default::default() };
        let answer = SimReply::Menu { simulators: vec![held, sim("s4", "demo", "B")], inventory: Some(inventory), why: None };
        let facts = menu_of("demo", Ok(answer)).on(Some("mac2".into()));
        let ids: Vec<&str> = facts.simulators.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["s4"]);
        assert!(facts.devices.is_empty(), "{:?}", facts.devices);
        assert_eq!(facts.machine.as_deref(), Some("mac2"));
    }
}
