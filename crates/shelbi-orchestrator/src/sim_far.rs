//! Simulators on a project's other machines (`sim-relay`).
//!
//! A worker on another Mac starts its simulator there, with `shelbi sim
//! start`, as one on the hub does. That machine keeps it: its store, its
//! limit, its setup, and the `shelbi-sim` host that runs it. The hub reaches
//! it over the SSH connection it already has, through the machine's relay and
//! its `simulator` service ([`shelbi_client::relay::sims`]), and opens no port.
//!
//! Both sides are here:
//!
//! - **The machine's side**: [`services`], what `shelbi relay` serves. It
//!   answers [`SimRequest`]s from this machine's store
//!   ([`crate::simulators`]), connects a stream to a simulator's host, and
//!   passes a stream for another of the project's machines on to that
//!   machine's relay (a remote window's second hop).
//! - **The hub's side**: [`ask`] and [`attach`] for a window, and [`tick`]
//!   for the poller. Each tick it lists the project's simulators on each of
//!   its machines it is connected to, and writes down what it heard
//!   ([`shelbi_state::simulators::FarSimulators`]): what their pills show.
//!   Their owners follow the issue on the hub, as a job on another machine's
//!   does: when a worker's issue leaves its workspace the hub tells the
//!   machine to stop its simulator, and while it is in review to keep it.
//!   The machine sees to its own hosts when asked, as the hub does to its own.
//!
//! A simulator on another machine goes by its machine and its id there:
//! [`key`] `mac2:s3`. One on the hub is plain `s3`.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use shelbi_app::sim_remote::{self, SimReply, SimRequest};
use shelbi_client::{ClientError, RelayStream, SimServices, Transport};
use shelbi_core::{Host, Project};
use shelbi_proto::RelayService;
use shelbi_state::simulators::{self as store, SimInventory, Simulator};

use crate::simulators::{self as sims, Fate, SimError, SimTickState, StartSim};

pub use sim_remote::{key, split_key};

// ---------------------------------------------------------------------------
// The machine's side

/// What `shelbi relay` serves of this machine's simulators.
pub fn services() -> SimServices {
    SimServices {
        answer: Arc::new(|project, payload, reply| {
            let answer = match serde_json::from_slice::<SimRequest>(payload) {
                Ok(request) => answer(project, request),
                Err(e) => SimReply::Failed { message: format!("a simulator request this Shelbi can't read: {e}") },
            };
            if let Ok(bytes) = serde_json::to_vec(&answer) {
                reply(bytes);
            }
        }),
        host: Arc::new(open_host),
        route: Some(Arc::new(route)),
    }
}

/// What this machine's relay remembers between the hub's ticks: when it last
/// tried a cleanup.
fn care_state() -> &'static Mutex<SimTickState> {
    static STATE: OnceLock<Mutex<SimTickState>> = OnceLock::new();
    STATE.get_or_init(Mutex::default)
}

/// Answer `request` for `project` from this machine's store. Blocking.
pub fn answer(project: &str, request: SimRequest) -> SimReply {
    let failed = |e: SimError| SimReply::Failed { message: e.to_string() };
    let ours = |id: &str| -> Result<Simulator, SimError> {
        let sim = sims::find(id)?;
        if sim.project != project {
            return Err(SimError::NoSuchSimulator(id.to_string()));
        }
        Ok(sim)
    };
    match request {
        SimRequest::List { care } => {
            if care {
                sims::care(project, &mut care_state().lock().unwrap_or_else(|p| p.into_inner()));
            }
            // The hub's tick asks for this machine's own; a window for all
            // the project has, as this machine's hub knows them.
            let elsewhere = if care { Vec::new() } else { heard_elsewhere(project) };
            match sims::list() {
                Ok(all) => {
                    let simulators = all.into_iter().filter(|s| s.project == project).collect();
                    SimReply::Listed { simulators, elsewhere }
                }
                Err(e) => failed(e),
            }
        }
        SimRequest::Menu => match sims::list() {
            Ok(all) => menu(project, all, sims::inventory()),
            Err(e) => failed(e),
        },
        SimRequest::Start { device, started_in } => {
            let req = StartSim {
                project: project.to_string(),
                machine: this_machine(project),
                device,
                started_by: None,
                started_in,
            };
            match sims::start(&req) {
                Ok(simulator) => SimReply::Started { simulator: Box::new(simulator) },
                Err(SimError::NeedsSetup { .. }) => SimReply::NeedsSetup,
                Err(SimError::AtLimit { limit, running }) => SimReply::Failed { message: at_limit(project, limit, &running) },
                Err(e) => failed(e),
            }
        }
        SimRequest::Stop { id } => match ours(&id).and_then(|sim| sims::stop(&sim.id)) {
            Ok(()) => SimReply::Done,
            Err(e) => failed(e),
        },
        SimRequest::PillOn { id, place, known } => {
            let known = |pane: &str| known.iter().any(|k| k == pane);
            let adopted = ours(&id).and_then(|sim| {
                store::update_simulator(&sim.id, |sim| {
                    shelbi_app::panes::sim_pills::adopt(sim, project, place, &known);
                })
                .map_err(SimError::from)
            });
            match adopted {
                Ok(_) => SimReply::Done,
                Err(e) => failed(e),
            }
        }
        SimRequest::Review { id } => {
            match ours(&id).and_then(|sim| store::update_simulator(&sim.id, |s| s.in_review = true).map_err(SimError::from)) {
                Ok(_) => SimReply::Done,
                Err(e) => failed(e),
            }
        }
        SimRequest::Unknown => SimReply::Failed { message: sim_remote::UNKNOWN_REQUEST.into() },
    }
}

/// `project`'s simulators on its other machines, as this machine's hub last
/// heard of them, each with that machine's name. None on a machine that isn't
/// the project's hub.
fn heard_elsewhere(project: &str) -> Vec<Simulator> {
    let heard = store::read_far_simulators(project).unwrap_or_default();
    let named = |(machine, sim): (&str, &Simulator)| Simulator { machine: machine.to_string(), ..sim.clone() };
    heard.all().filter(|(_, sim)| sim.project == project).map(named).collect()
}

/// The answer to [`SimRequest::Menu`]: `project`'s simulators of `all`, and
/// what the tools have less the devices of anyone else's, which are neither
/// the project's to open nor free.
fn menu(project: &str, all: Vec<Simulator>, inventory: Result<SimInventory, SimError>) -> SimReply {
    let (simulators, others): (Vec<_>, Vec<_>) = all.into_iter().partition(|s| s.project == project);
    match inventory {
        Ok(mut inventory) => {
            inventory.devices.retain(|d| {
                let mine = simulators.iter().any(|s| s.device.udid == d.device.udid);
                let taken = others.iter().any(|s| s.holds_device() && s.device.udid == d.device.udid);
                mine || !(taken || store::is_made_name(&d.device.name))
            });
            SimReply::Menu { simulators, inventory: Some(inventory), why: None }
        }
        Err(e) => SimReply::Menu { simulators, inventory: None, why: Some(e.to_string()) },
    }
}

/// Why a start for `project` found no room here, for a person at another
/// machine: what of theirs is running, and how many of anyone else's, whose
/// names aren't theirs to see.
fn at_limit(project: &str, limit: u32, running: &[Simulator]) -> String {
    let (own, others): (Vec<_>, Vec<_>) = running.iter().partition(|s| s.project == project);
    let mut said: Vec<String> =
        own.iter().map(|s| format!("{} \"{}\" ({})", s.id, s.device.name, s.owner())).collect();
    if !others.is_empty() {
        said.push(format!("{} of another project", others.len()));
    }
    let count = if running.len() == 1 { "1 simulator is".into() } else { format!("{} simulators are", running.len()) };
    format!("{count} already running on that machine, and its limit is {limit}: {}.", said.join("; "))
}

/// This machine's name in `project`, when the project is registered here (a
/// remote window's hub); a worker's machine has no name for itself, and the
/// hub knows it by its own.
fn this_machine(project: &str) -> String {
    shelbi_state::load_project(project).map_or_else(|_| "this machine".to_string(), |p| sims::local_machine(&p))
}

/// The host of `project`'s simulator `id` here.
fn open_host(project: &str, id: &str) -> Result<Box<dyn Transport>, String> {
    let sim = sims::find(id).map_err(|e| e.to_string())?;
    if sim.project != project {
        return Err(SimError::NoSuchSimulator(id.to_string()).to_string());
    }
    if sim.stopping {
        return Err(format!("{id} was stopped."));
    }
    let paths = sim.paths().map_err(|e| e.to_string())?;
    if !paths.host_alive() {
        return Err(sim_remote::HOST_NOT_UP.to_string());
    }
    #[cfg(unix)]
    {
        let stream = std::os::unix::net::UnixStream::connect(paths.sock())
            .map_err(|e| format!("{id}'s host isn't answering ({e})."))?;
        Ok(Box::new(shelbi_client::LocalTransport(stream)))
    }
    #[cfg(not(unix))]
    {
        let _ = paths;
        Err("Simulators run on a Mac.".into())
    }
}

/// A `simulator` stream for `project` on its machine `machine`, through that
/// machine's relay: a remote window's second hop. `attach`, or requests. A
/// machine that can't be reached is told from one that answered
/// ([`sim_remote::unreachable`]), so the window's pane waits for it.
fn route(project: &str, machine: &str, attach: Option<&str>) -> Result<Box<dyn Transport>, String> {
    let project = shelbi_state::load_project(project).map_err(|e| e.to_string())?;
    let host = host_of(&project, machine)?;
    match open(&host, &project.name, attach, true) {
        Ok(Ok(stream)) => Ok(Box::new(stream)),
        Ok(Err(e)) if shelbi_client::link_lost(&e, None) => Err(sim_remote::unreachable(sim_remote::failure(machine, &e))),
        Ok(Err(e)) => Err(sim_remote::failure(machine, &e)),
        Err(why) => Err(sim_remote::unreachable(why)),
    }
}

// ---------------------------------------------------------------------------
// The hub's side

/// The machine `machine` of `project`, when it is another machine.
fn host_of(project: &Project, machine: &str) -> Result<Host, String> {
    let found = project.machines.iter().find(|m| m.name == machine);
    let found = found.ok_or_else(|| format!("{} has no machine {machine}.", project.name))?;
    match found.host() {
        Host::Local => Err(format!("{machine} is this machine.")),
        host => Ok(host),
    }
}

fn open(
    host: &Host,
    project: &str,
    attach: Option<&str>,
    person: bool,
) -> Result<Result<RelayStream, ClientError>, String> {
    let service = RelayService::Simulator {
        project: project.to_string(),
        machine: None,
        attach: attach.map(str::to_string),
    };
    crate::remote_session::open_simulator(host, service, person)
}

/// Ask `project`'s machine `machine` `request`, for a person waiting on it.
/// `Err` is a sentence for the user. Blocking.
pub fn ask(project: &str, machine: &str, request: &SimRequest) -> Result<SimReply, String> {
    let project = shelbi_state::load_project(project).map_err(|e| e.to_string())?;
    ask_in(&project, machine, request, true)
}

/// How long the hub waits for a machine's answer to what it asks for itself
/// (its [`tick`], a quit's [`stop_project`]): a machine that is connected but
/// doesn't answer is passed over until the next tick, and a quit goes on.
/// The relay's own answer deadline, which a request over it gets at least.
pub const HUB_LIMIT: Duration = Duration::from_secs(30);

/// Ask `project`'s machine `machine` `request`: for a `person` waiting on it,
/// for as long as it takes; for the hub itself, within [`HUB_LIMIT`].
fn ask_in(project: &Project, machine: &str, request: &SimRequest, person: bool) -> Result<SimReply, String> {
    let host = host_of(project, machine)?;
    let stream = open(&host, &project.name, None, person)?.map_err(|e| sim_remote::failure(machine, &e))?;
    let limit = (!person).then_some(HUB_LIMIT);
    sim_remote::ask_within(stream, request, limit).map_err(|e| sim_remote::failure(machine, &e))
}

/// Why attaching to a simulator on another machine didn't work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachError {
    /// The machine can't be reached now: try again.
    Unreachable(String),
    /// It answered: the simulator isn't there, or its Shelbi is too old.
    Refused(String),
}

/// A stream to simulator `id`'s host on `project`'s machine `machine`, paced
/// by that machine's relay. Blocking.
pub fn attach(project: &str, machine: &str, id: &str) -> Result<RelayStream, AttachError> {
    let project = shelbi_state::load_project(project).map_err(|e| AttachError::Refused(e.to_string()))?;
    let host = host_of(&project, machine).map_err(AttachError::Refused)?;
    match open(&host, &project.name, Some(id), true) {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(e)) if shelbi_client::link_lost(&e, None) => Err(AttachError::Unreachable(sim_remote::failure(machine, &e))),
        Ok(Err(e)) => Err(AttachError::Refused(sim_remote::failure(machine, &e))),
        Err(why) => Err(AttachError::Unreachable(why)),
    }
}

/// What [`tick`] remembers from one time to the next.
#[derive(Debug, Default)]
pub struct FarTickState {
    tried: SimTickState,
}

/// Look after `project`'s simulators on its other machines once: hear what
/// each one it is connected to has, see to their hosts there, and end the
/// ones whose work is over. A machine nothing was heard from keeps what was
/// last heard: its simulators most likely still run.
pub fn tick(project: &Project, state: &mut FarTickState) {
    let heard = store::read_far_simulators(&project.name).unwrap_or_default();
    // A machine the project no longer has.
    for machine in heard.machines.keys() {
        if !project.machines.iter().any(|m| &m.name == machine) {
            let _ = store::write_far_machine(&project.name, machine, None);
        }
    }
    for machine in project.machines.iter().filter(|m| !m.host().is_local()) {
        let had = heard.machines.get(&machine.name).is_some_and(|m| !m.simulators.is_empty());
        // Only over a connection the hub has for other reasons, unless there
        // is something there to look after.
        if !had && !crate::remote_session::relay_cached(&machine.host()) {
            continue;
        }
        let listed = match ask_in(project, &machine.name, &SimRequest::List { care: true }, false) {
            Ok(SimReply::Listed { simulators, .. }) => simulators,
            Ok(SimReply::Failed { message }) => {
                tracing::debug!(project = %project.name, machine = %machine.name, %message, "simulators not listed");
                continue;
            }
            Ok(_) => continue,
            Err(why) => {
                tracing::debug!(project = %project.name, machine = %machine.name, %why, "simulators not heard from");
                continue;
            }
        };
        let listed: Vec<Simulator> = listed.into_iter().map(|s| Simulator { machine: machine.name.clone(), ..s }).collect();
        if let Err(e) = store::write_far_machine(&project.name, &machine.name, Some(listed.clone())) {
            tracing::warn!(project = %project.name, machine = %machine.name, error = %e, "simulators heard but not written down");
        }
        follow_issues(project, &machine.name, &listed, state);
    }
}

/// End the simulators on `machine` whose worker's issue is over, and keep the
/// ones in review, as the hub does its own ([`sims::fate`]).
fn follow_issues(project: &Project, machine: &str, listed: &[Simulator], state: &mut FarTickState) {
    let Some(places) = sims::issue_places(project, listed) else {
        return;
    };
    for sim in listed.iter().filter(|s| !s.stopping) {
        let Some(task) = sim.started_by.as_ref().and_then(|by| by.task.as_deref()) else {
            continue;
        };
        let asked = match sims::fate(sim, places.get(task)) {
            Fate::KeepForReview if !sim.in_review => SimRequest::Review { id: sim.id.clone() },
            Fate::Stop(_) if state.tried.due(&key(Some(machine), &sim.id)) => {
                // Ending one can't be taken back: ask for the issue itself.
                let Ok(now) = sims::issue_place(project, task) else { continue };
                let Fate::Stop(why) = sims::fate(sim, now.as_ref()) else { continue };
                tracing::info!(project = %project.name, machine, simulator = %sim.id, task, why, "stopping simulator");
                SimRequest::Stop { id: sim.id.clone() }
            }
            _ => continue,
        };
        if let Err(why) = ask_in(project, machine, &asked, false) {
            tracing::warn!(project = %project.name, machine, simulator = %sim.id, %why, "simulator not told");
        }
    }
}

/// End `project`'s simulators on its other machines, for a quit, as far as
/// the hub can reach them. Returns their keys.
pub fn stop_project(project: &str) -> Vec<String> {
    let Ok(heard) = store::read_far_simulators(project) else {
        return Vec::new();
    };
    if heard.all().next().is_none() {
        return Vec::new();
    }
    let Ok(loaded) = shelbi_state::load_project(project) else {
        return Vec::new();
    };
    let stopped = stop_heard(project, &heard, |machine, request| ask_in(&loaded, machine, request, false));
    let _ = std::fs::remove_file(store::far_simulators_path(project).unwrap_or_default());
    stopped
}

/// Stop each simulator in `heard` with `ask`, every machine at once, so one
/// that doesn't answer holds up no other. A machine that couldn't be asked
/// (unreachable, or past [`HUB_LIMIT`]) has the rest of its simulators passed
/// over: each would wait as long again. Returns the keys of those stopped.
fn stop_heard(
    project: &str,
    heard: &store::FarSimulators,
    ask: impl Fn(&str, &SimRequest) -> Result<SimReply, String> + Sync,
) -> Vec<String> {
    let ask = &ask;
    std::thread::scope(|scope| {
        let machines: Vec<_> = heard
            .machines
            .iter()
            .map(|(machine, there)| {
                scope.spawn(move || {
                    let mut stopped = Vec::new();
                    for sim in there.simulators.iter().filter(|s| !s.stopping) {
                        match ask(machine, &SimRequest::Stop { id: sim.id.clone() }) {
                            Ok(SimReply::Done) => stopped.push(key(Some(machine), &sim.id)),
                            Ok(SimReply::Failed { message: why }) => {
                                tracing::warn!(project, machine, simulator = %sim.id, %why, "simulator not stopped");
                            }
                            Ok(_) => {}
                            Err(why) => {
                                tracing::warn!(project, machine, simulator = %sim.id, %why, "machine not reached; its simulators not stopped");
                                break;
                            }
                        }
                    }
                    stopped
                })
            })
            .collect();
        machines.into_iter().flat_map(|m| m.join().unwrap_or_default()).collect()
    })
}

/// [`stop_project`] for every project the hub heard of simulators for.
pub fn stop_all() -> Vec<String> {
    let Ok(dir) = store::simulators_dir().map(|d| d.join("far")) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let projects: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.path().file_stem().and_then(|s| s.to_str()).map(str::to_string))
        .collect();
    projects.iter().flat_map(|p| stop_project(p)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_state::awareness::JobPlace;
    use shelbi_state::simulators::{ListedDevice, SimDevice, SimPlatform, SimState};

    fn sim(id: &str, project: &str) -> Simulator {
        Simulator {
            id: id.into(),
            project: project.into(),
            machine: "this machine".into(),
            platform: SimPlatform::Ios,
            device: SimDevice { udid: format!("U-{id}"), name: "iPhone 17".into(), ..Default::default() },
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

    #[test]
    fn a_machine_answers_for_the_streams_project_only() {
        let _home = crate::test_lock::isolated_home();
        store::update_simulators(|s| {
            s.simulators = vec![sim("s1", "demo"), sim("s2", "web")];
            Ok(())
        })
        .unwrap();
        let ids = |reply: SimReply| match reply {
            SimReply::Listed { simulators, .. } => simulators.into_iter().map(|s| s.id).collect::<Vec<_>>(),
            other => panic!("{other:?}"),
        };
        assert_eq!(ids(answer("demo", SimRequest::List { care: false })), ["s1"]);
        // Another project's can't be stopped, or kept, from this one.
        let refused = answer("demo", SimRequest::Stop { id: "s2".into() });
        assert!(matches!(refused, SimReply::Failed { .. }), "{refused:?}");
        assert!(matches!(answer("demo", SimRequest::Review { id: "s2".into() }), SimReply::Failed { .. }));
        // The hub's board says review: it is kept until the issue leaves it.
        assert_eq!(answer("demo", SimRequest::Review { id: "s1".into() }), SimReply::Done);
        assert!(sims::find("s1").unwrap().in_review);
        // Opened in a pane of the hub's: its pill goes there.
        let pill = SimRequest::PillOn { id: "s1".into(), place: JobPlace::Pane("k3v7q2xa".into()), known: vec![] };
        assert_eq!(answer("demo", pill), SimReply::Done);
        assert_eq!(sims::find("s1").unwrap().started_in, Some(JobPlace::Pane("k3v7q2xa".into())));
        // A newer hub's request is named as such.
        assert_eq!(answer("demo", SimRequest::Unknown), SimReply::Failed { message: sim_remote::UNKNOWN_REQUEST.into() });
    }

    #[test]
    fn a_window_hears_of_the_projects_on_its_other_machines_and_the_hubs_tick_doesnt() {
        let _home = crate::test_lock::isolated_home();
        store::write_far_machine("demo", "mac2", Some(vec![sim("s1", "demo")])).unwrap();
        store::write_far_machine("web", "mac2", Some(vec![sim("s2", "web")])).unwrap();
        let elsewhere = |care| match answer("demo", SimRequest::List { care }) {
            SimReply::Listed { elsewhere, .. } => {
                elsewhere.into_iter().map(|s| key(Some(&s.machine), &s.id)).collect::<Vec<_>>()
            }
            other => panic!("{other:?}"),
        };
        assert_eq!(elsewhere(false), ["mac2:s1"], "web's is web's");
        assert!(elsewhere(true).is_empty(), "or two hubs would take each other's for the machine's own");
    }

    /// Checked here, on the machine with the simulators: what leaves it for a
    /// window on `demo` has nothing of `web`'s in it.
    #[test]
    fn another_projects_simulators_never_leave_the_machine() {
        let listed = |s: &Simulator, name: &str| ListedDevice {
            platform: SimPlatform::Ios,
            device: SimDevice { name: name.into(), ..s.device.clone() },
            in_use: true,
            copy_only: false,
        };
        let (mine, theirs) = (sim("s1", "demo"), sim("s2", "web"));
        let mut copy = sim("s3", "web");
        copy.device.name = "iPhone 17 (Shelbi s3 abc)".into();
        let free = sim("s9", "nobody");
        let inventory = SimInventory {
            devices: vec![
                listed(&mine, "iPhone 17"),
                listed(&theirs, "Their iPhone"),
                listed(&copy, "iPhone 17 (Shelbi s3 abc)"),
                listed(&free, "iPad Air"),
            ],
            ..Default::default()
        };
        let SimReply::Menu { simulators, inventory: Some(inventory), .. } =
            menu("demo", vec![mine.clone(), theirs.clone(), copy], Ok(inventory))
        else {
            panic!("a menu");
        };
        assert_eq!(simulators.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["s1"]);
        let names: Vec<&str> = inventory.devices.iter().map(|d| d.device.name.as_str()).collect();
        assert_eq!(names, ["iPhone 17", "iPad Air"], "theirs isn't free, so it isn't offered");

        // No room: whose they are isn't said, only that they are there.
        let full = at_limit("demo", 2, &[mine, theirs.clone()]);
        assert_eq!(
            full,
            "2 simulators are already running on that machine, and its limit is 2: s1 \"iPhone 17\" (a terminal); 1 of another project."
        );
        assert!(!at_limit("demo", 1, &[theirs]).contains("web"));
    }

    #[test]
    fn a_quit_passes_over_a_machine_that_doesnt_answer_and_stops_the_rest() {
        let heard_at = chrono::Utc::now();
        let mut heard = store::FarSimulators::default();
        for (machine, ids) in [("mac2", ["s1", "s2"]), ("devbox", ["s4", "s5"])] {
            let simulators = ids.iter().map(|id| sim(id, "demo")).collect();
            heard.machines.insert(machine.into(), store::FarMachineSims { heard_at, simulators });
        }
        let asked = Mutex::new(Vec::new());
        let stopped = stop_heard("demo", &heard, |machine, request| {
            let SimRequest::Stop { id } = request else { panic!("{request:?}") };
            asked.lock().unwrap().push(key(Some(machine), id));
            match machine {
                // Connected, but it ran past the limit.
                "mac2" => Err("Couldn't reach mac2: the session did not answer within 30s.".into()),
                _ => Ok(SimReply::Done),
            }
        });
        let mut stopped = stopped;
        stopped.sort();
        assert_eq!(stopped, ["devbox:s4", "devbox:s5"], "the other machine's are stopped");
        let mut asked = asked.into_inner().unwrap();
        asked.sort();
        assert_eq!(asked, ["devbox:s4", "devbox:s5", "mac2:s1"], "mac2's second isn't asked after its first ran out");
    }

    #[test]
    fn a_host_is_reached_only_for_its_project_and_once_it_is_up() {
        let _home = crate::test_lock::isolated_home();
        store::update_simulators(|s| {
            s.simulators = vec![sim("s1", "demo")];
            Ok(())
        })
        .unwrap();
        let err = |r: Result<Box<dyn Transport>, String>| r.map(|_| ()).unwrap_err();
        assert_eq!(err(open_host("demo", "s1")), sim_remote::HOST_NOT_UP, "a pane waits for it");
        assert!(err(open_host("web", "s1")).contains("s1"));
        // What the relay is given answers a request it can't read.
        let mut said = Vec::new();
        (services().answer)("demo", b"not json", &mut |bytes| said = bytes);
        assert!(matches!(serde_json::from_slice::<SimReply>(&said).unwrap(), SimReply::Failed { .. }));
    }
}
