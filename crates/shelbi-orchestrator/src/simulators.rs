//! Simulators from the hub's side: who gets which device, and when it ends.
//!
//! The devices themselves are `shelbi-sim`'s business, a program of its own
//! (`sim/`) with one process per simulator, its **host**. Nothing here runs a
//! device tool. This module reads what `shelbi-sim devices` lists, claims a
//! device in the store ([`shelbi_state::simulators`]), and launches a host for
//! it, detached, so it outlives whoever asked. Ending one is the same the other
//! way: the entry is marked `stopping` and its host lets the device go. When
//! the host is gone, `shelbi-sim cleanup` does it instead.
//!
//! When a simulator ends:
//!
//! - its worker's issue leaves the workspace ([`fate`]). An issue in review
//!   keeps it, until it is accepted or sent back;
//! - its project is quit ([`stop_project`]), or Shelbi is ([`stop_all`]);
//! - someone stops it ([`stop`]).
//!
//! [`tick`] runs on the poller's 5 s supervisor tick. It also relaunches a host
//! that died, whose device is still running.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::Utc;
use shelbi_core::{Project, StatusCategory};
use shelbi_state::awareness::{JobPlace, JobStarter};
use shelbi_state::simulators::{
    self as store, is_made_name, made_name, ListedDevice, SimDevice, SimInventory, SimModel, SimPaths, SimPlatform, SimState, Simulator,
    SimulatorStore, SupportLevel,
};
use shelbi_state::BoardState;

/// Names the `shelbi-sim` to run, over the one beside this program.
pub const PROGRAM_ENV: &str = "SHELBI_SIM";

/// What a host's environment takes from whoever launches it, on top of the
/// login shell's: the tools to use, and (in tests) the pretend ones.
const PASSED_ON: [&str; 7] = [
    "SHELBI_IDB_COMPANION",
    "DEVELOPER_DIR",
    "ANDROID_HOME",
    "ANDROID_SDK_ROOT",
    "ANDROID_USER_HOME",
    "ANDROID_AVD_HOME",
    "SHELBI_SIM_FAKE_DIR",
];

/// How long a launched host may take to hold its lock before it counts as gone.
const LAUNCH_GRACE: Duration = Duration::from_secs(20);
/// How often a host is launched again, one time after another, before its
/// simulator is given up. One that lasted [`STEADY`] starts the count over.
const MAX_RELAUNCHES: u32 = 3;
const STEADY: Duration = Duration::from_secs(600);
/// How long between tries at the same thing (a cleanup, an issue's status) for
/// one simulator.
const RETRY: Duration = Duration::from_secs(30);

pub type Result<T> = std::result::Result<T, SimError>;

/// Why a simulator didn't start (or stop). The clients tell these apart: setup
/// can be offered for one, and what is running shown for another.
#[derive(Debug, thiserror::Error)]
pub enum SimError {
    #[error(
        "simulators aren't set up on this machine: the user hasn't chosen how many may run at once. \
         Ask them to set them up, with `shelbi sim setup` in their own terminal or Set Up Simulators in \
         the app's Settings. Don't choose for them (`simulators: limit:` in {config})"
    )]
    NeedsSetup { config: String },
    #[error("{} already running here, and the limit is {limit}: {}", count(running.len()), listed(running))]
    AtLimit { limit: u32, running: Vec<Simulator> },
    #[error("{0}")]
    NoSuchDevice(String),
    #[error("simulators can't run on this machine: {0}")]
    Unsupported(String),
    #[error("no simulator `{0}`. `shelbi sim list` shows the ones there are")]
    NoSuchSimulator(String),
    #[error(
        "{id} was started by {owner}, and a worker changes only the simulators it started. Start one \
         of your own with `shelbi sim start \"{device}\"`"
    )]
    NotYours { id: String, owner: String, device: String },
    #[error(
        "Shelbi didn't start \"{name}\" ({os}), so it leaves it alone. Start one of Shelbi's own with \
         `shelbi sim start \"{name}\"`"
    )]
    NotShelbis { name: String, os: String },
    #[error("{id} {state}")]
    NotRunning { id: String, state: String },
    #[error("{0}")]
    Failed(String),
    #[error(transparent)]
    Shelbi(#[from] shelbi_core::Error),
}

fn count(n: usize) -> String {
    if n == 1 { "1 simulator is".into() } else { format!("{n} simulators are") }
}

/// `s1 "iPhone 17" (demo, alpha)`, one after another.
fn listed(sims: &[Simulator]) -> String {
    let one = |s: &Simulator| {
        let by = format!(", {}", s.owner());
        let stopping = if s.stopping { ", stopping" } else { "" };
        format!("{} \"{}\" ({}{by}{stopping})", s.id, s.device.name, s.project)
    };
    sims.iter().map(one).collect::<Vec<_>>().join("; ")
}

// ---------------------------------------------------------------------------
// Starting

/// A simulator to start.
#[derive(Debug, Clone, Default)]
pub struct StartSim {
    pub project: String,
    /// The machine this runs on, by its name in the project.
    pub machine: String,
    /// A device's name or id, or a model's name, with or without its system:
    /// `iPhone 17`, `iPhone 17 (iOS 26.3)`.
    pub device: String,
    /// The worker starting it ([`crate::job_route::starter_from_env`]).
    pub started_by: Option<JobStarter>,
    /// Where else it is started from ([`crate::job_route::place_from_env`]).
    pub started_in: Option<JobPlace>,
}

/// Start a simulator on this machine. Returns once its device is claimed and
/// its host launched: the device itself takes a while ([`wait_until_ready`]).
pub fn start(req: &StartSim) -> Result<Simulator> {
    let limit = limit()?;
    // Before asking the tools, which can take seconds. The claim checks again.
    check_limit(&store::read_simulators()?, limit)?;
    let inventory = inventory()?;
    let sim = claim(req, limit, &inventory)?;
    if let Err(e) = launch_host(&sim.id) {
        let _ = store::update_simulators(|s| {
            s.simulators.retain(|s| s.id != sim.id);
            Ok(())
        });
        return Err(e);
    }
    Ok(sim)
}

fn limit() -> Result<u32> {
    let config = shelbi_state::load_user_config()?;
    config.simulators.limit.ok_or_else(|| SimError::NeedsSetup {
        config: shelbi_state::user_config_path().map(|p| p.display().to_string()).unwrap_or_default(),
    })
}

fn check_limit(store: &SimulatorStore, limit: u32) -> Result<()> {
    let running: Vec<Simulator> = store.holding().cloned().collect();
    if running.len() >= limit as usize {
        return Err(SimError::AtLimit { limit, running });
    }
    Ok(())
}

/// Give `req` a device nobody has and write it down, in one step under the
/// store's lock. That step is what keeps two owners off one device.
fn claim(req: &StartSim, limit: u32, inventory: &SimInventory) -> Result<Simulator> {
    // `Err` out of the update writes nothing, so a refusal travels inside `Ok`.
    store::update_simulators(|s| {
        Ok((|| {
            check_limit(s, limit)?;
            let choice = choose(&req.device, inventory, s)?;
            s.last_id += 1;
            let id = format!("s{}", s.last_id);
            let (platform, device, made) = match choice {
                Choice::Use(platform, device) => (platform, device, None),
                Choice::Make(model) => {
                    let device = SimDevice {
                        udid: String::new(),
                        name: model.name.clone(),
                        model: model.model,
                        runtime: model.runtime,
                        os: model.os,
                    };
                    (model.platform, device, Some(made_name(&model.name, &id)))
                }
            };
            let now = Utc::now();
            let sim = Simulator {
                id,
                project: req.project.clone(),
                machine: req.machine.clone(),
                platform,
                device,
                made,
                boot: None,
                state: SimState::Starting,
                stopping: false,
                started_by: req.started_by.clone(),
                started_in: req.started_in.clone(),
                in_review: false,
                started_at: now,
                launched_at: now,
                relaunches: 0,
            };
            s.simulators.push(sim.clone());
            Ok(sim)
        })())
    })?
}

/// What a start gets: a device that is there and free, or a new one like it.
#[derive(Debug, Clone, PartialEq)]
enum Choice {
    Use(SimPlatform, SimDevice),
    Make(SimModel),
}

/// The device for `asked`. One of that name that nobody uses is used, on the
/// newest system that has one. If they are all in use, a new one like the newest
/// is made, as it is of a device that is only ever copied
/// ([`ListedDevice::copy_only`]). A model nobody has a device of (or only under a
/// name of their own, which makes it theirs) is made too.
fn choose(asked: &str, inventory: &SimInventory, store: &SimulatorStore) -> Result<Choice> {
    let asked = asked.trim();
    let matches = |name: &str, os: &str| {
        asked.eq_ignore_ascii_case(name) || asked.eq_ignore_ascii_case(&format!("{name} ({os})"))
    };
    // Not the devices Shelbi made for another start, now or one whose entry is gone.
    let mut named: Vec<&ListedDevice> = inventory
        .devices
        .iter()
        .filter(|d| d.device.udid.eq_ignore_ascii_case(asked) || matches(&d.device.name, &d.device.os))
        .filter(|d| !is_made_name(&d.device.name))
        .collect();
    named.sort_by_key(|d| std::cmp::Reverse(version(&d.device.os)));
    let free = |d: &ListedDevice| !d.copy_only && !d.in_use && !store.claims(&d.device.udid);
    if let Some(newest) = named.first().copied() {
        let same_system = |d: &&&ListedDevice| d.device.os == newest.device.os;
        let choice = match named.iter().filter(same_system).find(|d| free(d)) {
            Some(d) => Choice::Use(d.platform, d.device.clone()),
            None => Choice::Make(like(newest, inventory)),
        };
        supported(inventory, newest.platform)?;
        return Ok(choice);
    }
    let mut models: Vec<&SimModel> = inventory.models.iter().filter(|m| matches(&m.name, &m.os)).collect();
    models.sort_by_key(|m| std::cmp::Reverse(version(&m.os)));
    if let Some(model) = models.first().copied() {
        supported(inventory, model.platform)?;
        return Ok(Choice::Make(model.clone()));
    }
    // Nothing by that name. When nothing can run at all, that is the answer.
    if inventory.devices.is_empty() && inventory.models.is_empty() {
        let why: Vec<&str> = inventory.support.iter().filter_map(|s| s.why.as_deref()).collect();
        let why = if why.is_empty() { "no simulators are installed".into() } else { why.join(" ") };
        return Err(SimError::Unsupported(why));
    }
    Err(SimError::NoSuchDevice(no_such_device(asked, inventory)))
}

fn supported(inventory: &SimInventory, platform: SimPlatform) -> Result<()> {
    match inventory.support.iter().find(|s| s.platform == platform) {
        Some(s) if s.level == SupportLevel::None => {
            let why = s.why.clone().unwrap_or_else(|| format!("{} isn't supported.", platform.label()));
            Err(SimError::Unsupported(why))
        }
        _ => Ok(()),
    }
}

/// A new device like `d`: its model on its system, named for the model rather
/// than for what its owner called it.
fn like(d: &ListedDevice, inventory: &SimInventory) -> SimModel {
    let model = inventory.models.iter().find(|m| m.model == d.device.model);
    SimModel {
        platform: d.platform,
        name: model.map_or_else(|| d.device.name.clone(), |m| m.name.clone()),
        model: d.device.model.clone(),
        runtime: d.device.runtime.clone(),
        os: d.device.os.clone(),
    }
}

fn no_such_device(asked: &str, inventory: &SimInventory) -> String {
    const SHOWN: usize = 12;
    let devices = inventory.devices.iter().filter(|d| !is_made_name(&d.device.name)).map(|d| d.device.name.as_str());
    let mut names: Vec<&str> = Vec::new();
    for name in devices.chain(inventory.models.iter().map(|m| m.name.as_str())) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let more = names.len().saturating_sub(SHOWN);
    names.truncate(SHOWN);
    let more = if more > 0 { format!(", and {more} more") } else { String::new() };
    format!("no device named \"{asked}\". There are: {}{more}", names.join(", "))
}

/// The numbers in `iOS 27.2`, to compare systems by.
fn version(os: &str) -> Vec<u32> {
    os.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect()
}

/// Wait for simulator `id` to be ready to use. `Err` when it failed (saying why),
/// was stopped, or isn't ready within `limit`. It keeps starting after that.
pub fn wait_until_ready(id: &str, limit: Duration) -> Result<Simulator> {
    let until = Instant::now() + limit;
    loop {
        let sim = find(id)?;
        match &sim.state {
            SimState::Failed { reason } => return Err(SimError::Failed(format!("{id} didn't start: {reason}"))),
            _ if sim.stopping => return Err(SimError::Failed(format!("{id} was stopped while it was starting"))),
            SimState::Running => return Ok(sim),
            SimState::Starting => {}
        }
        if Instant::now() >= until {
            let secs = limit.as_secs();
            return Err(SimError::Failed(format!("{id} isn't ready after {secs} s. It is still starting")));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The simulator `id`.
pub fn find(id: &str) -> Result<Simulator> {
    store::read_simulators()?.get(id).cloned().ok_or_else(|| SimError::NoSuchSimulator(id.to_string()))
}

/// Every simulator Shelbi has on this machine, whichever project it is in.
pub fn list() -> Result<Vec<Simulator>> {
    Ok(store::read_simulators()?.simulators)
}

// ---------------------------------------------------------------------------
// Who may do what

/// Who is asking, as a job records who started it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Caller {
    pub started_by: Option<JobStarter>,
    pub started_in: Option<JobPlace>,
}

impl Caller {
    /// This process, asking in `project`.
    pub fn from_env(project: &str) -> Caller {
        let started_by = crate::job_route::starter_from_env(project);
        let started_in = if started_by.is_some() { None } else { crate::job_route::place_from_env(project) };
        Caller { started_by, started_in }
    }

    /// Whether it may change `sim`: install on it, touch it, stop it. A worker
    /// may change only the simulators it started on its issue, so two workers
    /// never work on one. The orchestrator and the user may change any of them.
    pub fn may_change(&self, sim: &Simulator) -> bool {
        match (&self.started_by, &sim.started_by) {
            (None, _) => true,
            (Some(me), Some(by)) => by.workspace == me.workspace && (by.task.is_none() || by.task == me.task),
            (Some(_), None) => false,
        }
    }
}

/// Simulator `id`, running, to be changed by `caller`. Says plainly why not.
pub fn to_change(id: &str, caller: &Caller) -> Result<Simulator> {
    let sim = running(id)?;
    if !caller.may_change(&sim) {
        return Err(not_yours(&sim));
    }
    Ok(sim)
}

/// The refusal of a worker that would change `sim`, which isn't its own.
pub fn not_yours(sim: &Simulator) -> SimError {
    let owner = match (&sim.started_by, &sim.started_in) {
        (Some(by), _) => by.describe(),
        _ => format!("the {}", sim.owner()).replace("the a ", "a "),
    };
    SimError::NotYours { id: sim.id.clone(), owner, device: sim.device.name.clone() }
}

/// Simulator `id`, ready to use.
pub fn running(id: &str) -> Result<Simulator> {
    let sim = find(id)?;
    let state = match &sim.state {
        _ if sim.stopping => "is stopping".to_string(),
        SimState::Failed { reason } => format!("failed: {reason}"),
        SimState::Starting => "is still starting. `shelbi sim list` says when it is running".to_string(),
        SimState::Running => return Ok(sim),
    };
    Err(SimError::NotRunning { id: sim.id, state })
}

/// Simulator `id` of the store. When there is none, a device of this machine
/// by that name or id is refused for being someone else's, which says more than
/// that there is no such simulator.
pub fn find_or_explain(id: &str) -> Result<Simulator> {
    match find(id) {
        Err(SimError::NoSuchSimulator(_)) if !store::is_sim_id(id) => {
            let inventory = inventory()?;
            let asked = id.trim();
            let device = inventory.devices.iter().find(|d| {
                d.device.udid.eq_ignore_ascii_case(asked) || d.device.name.eq_ignore_ascii_case(asked)
            });
            match device {
                Some(d) => {
                    // A device a simulator of Shelbi's has goes by its id.
                    let store = store::read_simulators()?;
                    if let Some(sim) = store.holding().find(|s| s.device.udid == d.device.udid) {
                        return Ok(sim.clone());
                    }
                    Err(SimError::NotShelbis { name: d.device.name.clone(), os: d.device.os.clone() })
                }
                None => Err(SimError::NoSuchSimulator(id.to_string())),
            }
        }
        other => other,
    }
}

/// This machine's name in `project`: the machine a simulator started here
/// runs on.
pub fn local_machine(project: &Project) -> String {
    let local = project.machines.iter().find(|m| m.host().is_local());
    local.map_or_else(|| "local".to_string(), |m| m.name.clone())
}

// ---------------------------------------------------------------------------
// Apps and logs

/// Install the app at `app` (iOS: a `.app` folder, Android: an `.apk` file) on simulator `id`. Returns the
/// app's id when it says it.
pub fn install(id: &str, app: &std::path::Path) -> Result<Option<String>> {
    let answer = tool(&["install", id, &app.to_string_lossy()])?;
    Ok(answer["bundle"].as_str().map(str::to_string))
}

/// Open app `bundle` on simulator `id`, quitting it first if it is open.
/// Returns its process id when the tools say it.
pub fn open_app(id: &str, bundle: &str, args: &[String]) -> Result<Option<u32>> {
    let mut all = vec!["launch", id, bundle];
    all.extend(args.iter().map(String::as_str));
    let answer = tool(&all)?;
    Ok(answer["pid"].as_u64().and_then(|pid| u32::try_from(pid).ok()))
}

/// Which of a simulator's log to print.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogAsk {
    /// Only this app's lines, by its id.
    pub app: Option<String>,
    /// Go on printing what comes, until it stops.
    pub follow: bool,
    /// How far back, when not following.
    pub last: Option<Duration>,
    /// Only the last lines, when not following.
    pub lines: Option<usize>,
}

/// Print simulator `id`'s log to this process's stdout, as `ask` says. Returns
/// when it is printed, or (following) when the simulator stops.
pub fn print_logs(id: &str, ask: &LogAsk) -> Result<()> {
    let mut args = vec!["logs".to_string(), id.to_string()];
    if ask.follow {
        args.push("--follow".into());
    }
    if let Some(app) = &ask.app {
        args.extend(["--app".into(), app.clone()]);
    }
    if let Some(last) = ask.last {
        args.extend(["--last".into(), last.as_secs().max(1).to_string()]);
    }
    if let Some(lines) = ask.lines {
        args.extend(["--lines".into(), lines.to_string()]);
    }
    let status = shelbi_core::platform::command(program()?)
        .args(&args)
        .envs(home_env()?)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .and_then(|child| child.wait_with_output())
        .map_err(shelbi_core::Error::Io)?;
    if !status.status.success() {
        return Err(SimError::Failed(said(&status.stderr)));
    }
    let note = String::from_utf8_lossy(&status.stderr);
    if !note.trim().is_empty() {
        eprintln!("{}", note.trim_end());
    }
    Ok(())
}

/// Run `shelbi-sim <args>` and read the JSON it answers with.
fn tool(args: &[&str]) -> Result<serde_json::Value> {
    let out = shelbi_core::platform::command(program()?)
        .args(args)
        .envs(home_env()?)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(shelbi_core::Error::Io)?;
    if !out.status.success() {
        return Err(SimError::Failed(said(&out.stderr)));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let last = text.lines().last().unwrap_or("{}");
    serde_json::from_str(last).map_err(|e| SimError::Failed(format!("`shelbi-sim` answered `{last}`: {e}")))
}

/// What a tool said went wrong, as one line.
fn said(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let text = text.trim();
    if text.is_empty() { "`shelbi-sim` failed and didn't say why".into() } else { text.to_string() }
}

// ---------------------------------------------------------------------------
// Stopping

/// End simulator `id`: its host lets the device go, and a device Shelbi made is
/// deleted. Returns once that is under way, not when it is done. Only what is in
/// the store can be stopped, which is only what Shelbi started.
pub fn stop(id: &str) -> Result<()> {
    match store::update_simulator(id, |s| s.stopping = true)? {
        Some(sim) => finish_stopping(&sim),
        None => Err(SimError::NoSuchSimulator(id.to_string())),
    }
}

/// A host that is up sees the mark by itself. Without one, clean up here.
fn finish_stopping(sim: &Simulator) -> Result<()> {
    if sim.paths()?.host_alive() {
        return Ok(());
    }
    // A host still on its way up takes the lock first or finds it taken. Either
    // way one of the two lets the device go, and the other finds no entry.
    launch(&["cleanup", &sim.id], &sim.id)
}

/// End the simulators started in `project`, for a quit. Returns their ids.
pub fn stop_project(project: &str) -> Vec<String> {
    stop_where(|s| s.project == project)
}

/// End every simulator Shelbi started on this machine.
pub fn stop_all() -> Vec<String> {
    stop_where(|_| true)
}

fn stop_where(which: impl Fn(&Simulator) -> bool) -> Vec<String> {
    // Almost always there are none. Don't make a store to say so.
    match store::read_simulators() {
        Ok(s) if !s.simulators.iter().any(&which) => return Vec::new(),
        Ok(_) => {}
        Err(e) => {
            tracing::warn!(error = %e, "can't read which simulators to stop; they keep running");
            return Vec::new();
        }
    }
    let marked = store::update_simulators(|s| {
        let mut marked = Vec::new();
        for sim in s.simulators.iter_mut().filter(|s| which(s)) {
            sim.stopping = true;
            marked.push(sim.clone());
        }
        Ok(marked)
    });
    let marked = marked.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "simulators couldn't be marked to stop; they keep running");
        Vec::new()
    });
    for sim in &marked {
        if let Err(e) = finish_stopping(sim) {
            tracing::warn!(simulator = %sim.id, error = %e, "simulator not cleaned up yet");
        }
    }
    marked.into_iter().map(|s| s.id).collect()
}

// ---------------------------------------------------------------------------
// The tick

/// What [`tick`] remembers from one time to the next: when it last tried
/// something for a simulator that is not to be tried every 5 s.
#[derive(Debug, Default)]
pub struct SimTickState {
    tried: HashMap<String, Instant>,
}

impl SimTickState {
    pub(crate) fn due(&mut self, id: &str) -> bool {
        if self.tried.get(id).is_some_and(|at| at.elapsed() < RETRY) {
            return false;
        }
        self.tried.insert(id.to_string(), Instant::now());
        true
    }
}

/// Where an issue is: its status's category, and the workspace it is assigned to.
pub(crate) type Place = (StatusCategory, Option<String>);

/// What becomes of a simulator, going by its worker's issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fate {
    Keep,
    /// Its issue is in review.
    KeepForReview,
    Stop(&'static str),
}

/// What becomes of `sim`, its issue being at `issue` (`None`: there is no such
/// issue). A simulator no worker started, or whose worker had no issue, isn't an
/// issue's to end.
pub(crate) fn fate(sim: &Simulator, issue: Option<&Place>) -> Fate {
    let Some(by) = sim.started_by.as_ref().filter(|by| by.task.is_some()) else {
        return Fate::Keep;
    };
    match issue {
        None => Fate::Stop("its issue is gone"),
        Some((StatusCategory::Handoff, _)) => Fate::KeepForReview,
        Some((StatusCategory::Active, _)) if sim.in_review => Fate::Stop("its issue was sent back from review"),
        Some((StatusCategory::Active, at)) if at.as_deref() == Some(by.workspace.as_str()) => Fate::Keep,
        Some((StatusCategory::Done | StatusCategory::Archived, _)) => Fate::Stop("its issue is finished"),
        Some(_) => Fate::Stop("its issue left the workspace"),
    }
}

/// Look after `project`'s simulators once: end the ones whose work is over, and
/// see to the ones whose host has died. Costs one small file read when there are
/// none.
pub fn tick(project: &Project, state: &mut SimTickState) {
    let sims: Vec<Simulator> = match store::read_simulators() {
        Ok(s) => s.simulators.into_iter().filter(|s| s.project == project.name).collect(),
        Err(e) => {
            tracing::debug!(error = %e, "simulator store not read this tick");
            return;
        }
    };
    state.tried.retain(|id, _| sims.iter().any(|s| s.id == *id));
    if sims.is_empty() {
        return;
    }
    let places = issue_places(project, &sims);
    for sim in &sims {
        if let Err(e) = tick_one(project, sim, places.as_ref(), state) {
            tracing::warn!(project = %project.name, simulator = %sim.id, error = %e, "simulator not looked after this tick");
        }
    }
}

fn tick_one(
    project: &Project,
    sim: &Simulator,
    places: Option<&HashMap<String, Place>>,
    state: &mut SimTickState,
) -> Result<()> {
    if !sim.stopping {
        let task = sim.started_by.as_ref().and_then(|by| by.task.as_deref());
        // A board that can't be read says nothing about anyone's issue.
        if let (Some(task), Some(places)) = (task, places) {
            match fate(sim, places.get(task)) {
                Fate::Keep => {}
                Fate::KeepForReview if sim.in_review => {}
                Fate::KeepForReview => {
                    store::update_simulator(&sim.id, |s| s.in_review = true)?;
                }
                // The board lists open issues, as of a moment ago. Ending one
                // can't be taken back, so ask for the issue itself first.
                Fate::Stop(_) if state.due(&sim.id) => {
                    let now = issue_place(project, task)?;
                    if let Fate::Stop(why) = fate(sim, now.as_ref()) {
                        tracing::info!(project = %project.name, simulator = %sim.id, task, why, "stopping simulator");
                        return stop(&sim.id);
                    }
                }
                Fate::Stop(_) => {}
            }
        }
    }
    care_for(sim, state)
}

/// See to the hosts of `project`'s simulators on this machine: one that died
/// is launched again, or cleaned up after when its simulator was stopping.
/// What the hub's tick does here, and a machine's relay does for its own when
/// the hub's tick asks (`crate::sim_far`).
pub fn care(project: &str, state: &mut SimTickState) {
    let sims: Vec<Simulator> = match store::read_simulators() {
        Ok(s) => s.simulators.into_iter().filter(|s| s.project == project).collect(),
        Err(e) => {
            tracing::debug!(error = %e, "simulator store not read");
            return;
        }
    };
    for sim in &sims {
        if let Err(e) = care_for(sim, state) {
            tracing::warn!(project, simulator = %sim.id, error = %e, "simulator host not looked after");
        }
    }
}

fn care_for(sim: &Simulator, state: &mut SimTickState) -> Result<()> {
    if !sim.holds_device() && !sim.stopping {
        return Ok(());
    }
    let since = (Utc::now() - sim.launched_at).to_std().unwrap_or_default();
    if since < LAUNCH_GRACE || sim.paths()?.host_alive() {
        return Ok(());
    }
    if sim.stopping {
        return if state.due(&sim.id) { finish_stopping(sim) } else { Ok(()) };
    }
    relaunch(sim, since)
}

/// Launch the host of `sim` again, its last one having died after `lasted`. The
/// device is still up, so the new host takes it over.
fn relaunch(sim: &Simulator, lasted: Duration) -> Result<()> {
    let again = if lasted >= STEADY { 1 } else { sim.relaunches + 1 };
    if again > MAX_RELAUNCHES {
        tracing::warn!(simulator = %sim.id, "simulator host keeps ending; giving it up");
        // Written first, so a cleanup slower than a tick isn't launched twice.
        store::update_simulator(&sim.id, |s| s.launched_at = Utc::now())?;
        return launch(&["cleanup", &sim.id, "--failed", "its host process kept ending"], &sim.id);
    }
    tracing::warn!(simulator = %sim.id, again, "simulator host ended; launching it again");
    store::update_simulator(&sim.id, |s| {
        s.relaunches = again;
        s.launched_at = Utc::now();
    })?;
    launch_host(&sim.id)
}

/// Where each open issue of `project` is, when some simulator needs to know and
/// the board can be read.
pub(crate) fn issue_places(project: &Project, sims: &[Simulator]) -> Option<HashMap<String, Place>> {
    if !sims.iter().any(|s| !s.stopping && s.started_by.as_ref().is_some_and(|by| by.task.is_some())) {
        return None;
    }
    let cfg = &project.issue_tracker;
    let mut board = match shelbi_state::read_board_with_cfg(&project.name, cfg) {
        Ok(BoardState::Warm(board)) => board,
        _ => return None,
    };
    shelbi_state::fold_assignment_overlay(&project.name, cfg, &mut board);
    let category = categories(&project.name);
    Some(board.into_iter().map(|i| (i.task.id.clone(), (category(&i.task.column), i.task.assigned_to))).collect())
}

/// Where the issue `task` is, read from the tracker itself. `None` when it has no
/// such issue.
pub(crate) fn issue_place(project: &Project, task: &str) -> Result<Option<Place>> {
    let issue = shelbi_state::issue_store_for(&project.name)?.get(task)?;
    let category = categories(&project.name);
    Ok(issue.map(|i| (category(&i.task.column), i.task.assigned_to)))
}

fn categories(project: &str) -> impl Fn(&shelbi_core::Column) -> StatusCategory {
    let catalog = shelbi_state::load_project_statuses(project).ok();
    move |column| {
        let known = catalog.as_ref().and_then(|c| c.get(column.as_str())).map(|s| s.category);
        known.unwrap_or_else(|| column.category())
    }
}

// ---------------------------------------------------------------------------
// Running shelbi-sim

/// Where else `shelbi-sim` may be: beside the `shelbi` a client found, when the
/// client itself isn't `shelbi` (the desktop app). Set once.
static ALSO_BESIDE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Look for `shelbi-sim` beside `shelbi` too, the CLI a client runs (the
/// desktop app, whose own binary has nothing beside it). The first call wins.
pub fn also_beside(shelbi: &std::path::Path) {
    let _ = ALSO_BESIDE.set(shelbi.to_path_buf());
}

/// The `shelbi-sim` to run: `$SHELBI_SIM`, else the one installed beside this
/// program, else the one beside the `shelbi` a client found.
fn program() -> Result<PathBuf> {
    if let Some(named) = std::env::var_os(PROGRAM_ENV).filter(|p| !p.is_empty()) {
        return Ok(named.into());
    }
    let name = format!("shelbi-sim{}", std::env::consts::EXE_SUFFIX);
    let beside = |exe: PathBuf| Some(exe.parent()?.join(&name)).filter(|p| p.is_file());
    shelbi_core::current_shelbi_exe()
        .and_then(beside)
        .or_else(|| ALSO_BESIDE.get().cloned().and_then(beside))
        .ok_or_else(|| no_program(cfg!(target_os = "macos")))
}

/// Why there is no `shelbi-sim`. Every install on a Mac puts it beside `shelbi`.
/// No other system's does, since simulators need a Mac.
fn no_program(on_a_mac: bool) -> SimError {
    SimError::Unsupported(if on_a_mac {
        "this Shelbi was installed without `shelbi-sim`, which runs them. Install Shelbi again to add it.".into()
    } else {
        "they need a Mac, with Xcode or the Android tools.".into()
    })
}

/// The devices this machine has and what works here. Asks the tools, which can
/// take seconds.
pub fn inventory() -> Result<SimInventory> {
    let out = shelbi_core::platform::command(program()?)
        .arg("devices")
        .envs(home_env()?)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(shelbi_core::Error::Io)?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        return Err(SimError::Failed(format!("can't list the simulators: {}", said.trim())));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| SimError::Failed(format!("can't read the list of simulators: {e}")))
}

/// This Shelbi's home, for a program it runs: it can have been named by a flag.
fn home_env() -> Result<[(&'static str, PathBuf); 1]> {
    Ok([("SHELBI_ROOT", shelbi_state::shelbi_home()?)])
}

fn launch_host(id: &str) -> Result<()> {
    launch(&["host", id], id)
}

/// Launch `shelbi-sim <args>` detached, so it outlives this process and its
/// terminal, with the user's login environment and not the caller's: the caller
/// can be an agent's session. What it prints goes to simulator `id`'s log.
fn launch(args: &[&str], id: &str) -> Result<()> {
    use shelbi_core::platform::{command, spawn_detached, Detached};
    let paths = SimPaths::resolve(id)?;
    shelbi_state::ensure_dir(&paths.dir)?;
    let log = std::fs::OpenOptions::new().create(true).append(true).open(paths.log()).map_err(shelbi_core::Error::Io)?;
    let program = program()?;
    let mut env = shelbi_core::session_child_env();
    env.extend(PASSED_ON.iter().filter_map(|key| Some((key.to_string(), std::env::var(key).ok()?))));
    let env = env
        .into_iter()
        .filter(|(key, _)| key != "SHELBI_HOME")
        .map(|(key, value)| (key.into(), value.into()))
        .chain(home_env()?.into_iter().map(|(key, home)| (key.into(), home.into_os_string())))
        .collect::<Vec<(std::ffi::OsString, std::ffi::OsString)>>();
    let mut cmd = command(&program);
    cmd.args(args);
    let mut child = spawn_detached(&mut cmd, Detached::new().env(env).stderr(log))
        .map_err(|e| SimError::Failed(format!("can't run {}: {e}", program.display())))?;
    // Reaped when it ends, for a launcher that lives on (the hub, the app). A
    // zombie left behind would only be clutter: liveness is the lock's to say.
    let _ = std::thread::Builder::new().name(format!("sim-reap-{id}")).spawn(move || child.wait());
    Ok(())
}

#[cfg(test)]
#[path = "simulators_tests.rs"]
mod tests;
