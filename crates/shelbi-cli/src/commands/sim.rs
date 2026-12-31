//! `shelbi sim`: run an app in a simulator and check it from the terminal.
//!
//! The simulators are `shelbi-sim`'s, one host process each
//! ([`shelbi_orchestrator::simulators`]). Starting and stopping go through the
//! store, the screen and the touches through the simulator's host
//! ([`shelbi_orchestrator::sim_client`]), and installing, opening and the log
//! through `shelbi-sim` itself. Nothing here runs a device tool.
//!
//! Who started a simulator owns it, as with a job: a worker on its issue, the
//! orchestrator, a split pane, or someone's own terminal. A worker changes only
//! its own (installs on it, touches it, stops it); anyone may look.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use clap::{Subcommand, ValueEnum};
use serde_json::json;
use shelbi_app::sim_setup::{self as words, LineAction};
use shelbi_orchestrator::sim_setup::{self, InstallStep};
use shelbi_orchestrator::simulators::{self as sims, Caller, LogAsk, SimError, StartSim};
use shelbi_state::simulators::{is_made_name, ListedDevice, SimInventory, SimModel, SimPlatform, SimState, Simulator};

/// How long `start` waits for a device by default. A new one's first start
/// copies and migrates its data, which takes minutes on a busy Mac.
const START_WAIT: Duration = Duration::from_secs(600);
/// How long `stop` waits to see it gone.
const STOP_WAIT: Duration = Duration::from_secs(90);

#[derive(Debug, Subcommand)]
pub enum SimCmd {
    /// Set simulators up on this machine: see what is installed, install
    /// `idb_companion` if you want it, and choose how many may run at once.
    /// The user's to answer: an agent can't.
    Setup {
        /// Choose this many (1 to 4) without being asked.
        #[arg(long, value_name = "N")]
        limit: Option<u32>,
    },
    /// The devices this machine has, and which are running. Those Shelbi didn't
    /// start are marked: they can't be stopped or changed from here.
    List {
        /// Print them as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Start a simulator: `shelbi sim start "iPhone 17"` or `"Medium Phone"` (or
    /// `"iPhone 17 (iOS 26.3)"`, or a device's id). Uses a device nobody is using, or makes a copy
    /// for you, and prints the simulator's id (`s3`) once it is ready.
    Start {
        /// The device or model.
        #[arg(required = true, num_args = 1..)]
        device: Vec<String>,
        /// Print the id at once instead of waiting for the device.
        #[arg(long)]
        no_wait: bool,
        /// How long to wait for it (`10m`).
        #[arg(long, value_name = "DURATION")]
        wait: Option<String>,
    },
    /// Install an app on a simulator: a `.app` folder on iOS, an `.apk` file on
    /// Android.
    Install { id: String, app: PathBuf },
    /// Open an installed app by its id (`com.example.app`), quitting it first if
    /// it is open. Arguments after `--` go to the app, on Android as `am start`
    /// takes them (`--es name value`).
    Launch {
        id: String,
        bundle: String,
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Save a picture of the screen as a PNG, and print the screen's size in
    /// points: the units `tap` and `swipe` take.
    Screenshot {
        id: String,
        /// Where to save it. Default: `<id>.png`.
        file: Option<PathBuf>,
    },
    /// Tap at a point: `shelbi sim tap s3 120 340`. Points from the top left.
    Tap { id: String, x: f64, y: f64 },
    /// Swipe from one point to another: `shelbi sim swipe s3 200 600 200 200`.
    Swipe {
        id: String,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        /// How long the swipe takes (`300ms`, `1s`).
        #[arg(long, value_name = "DURATION", default_value = "300ms")]
        duration: String,
    },
    /// Type text into whatever has the focus, as a keyboard would. Characters
    /// an iOS device's keyboard hasn't got (emoji) are left out and named.
    Type {
        id: String,
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
    },
    /// Press a hardware button. `back` and `recents` are Android's, `siri` is
    /// iOS's.
    Button { id: String, button: Button },
    /// Hold the device another way. An Android device isn't held upside down.
    Rotate { id: String, to: Orientation },
    /// Print the device's log: the last 5 minutes (`--last`), its last 200 lines
    /// (`-n`), or what comes from now on (`-f`).
    Logs {
        id: String,
        /// Only what this app writes, by its id.
        #[arg(long, value_name = "BUNDLE_ID")]
        app: Option<String>,
        /// How far back (`5m`, `1h`).
        #[arg(long, value_name = "DURATION")]
        last: Option<String>,
        /// Print only the last N lines.
        #[arg(short = 'n', long = "lines", value_name = "N")]
        lines: Option<usize>,
        /// Keep printing new lines until the simulator stops.
        #[arg(short = 'f', long)]
        follow: bool,
    },
    /// Stop a simulator Shelbi started. A device Shelbi made for it is deleted.
    Stop {
        id: String,
        /// Return once it is stopping instead of waiting for it to be gone.
        #[arg(long)]
        no_wait: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Button {
    Home,
    Back,
    Recents,
    Lock,
    Siri,
    VolumeUp,
    VolumeDown,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Orientation {
    Portrait,
    UpsideDown,
    LandscapeLeft,
    LandscapeRight,
}

pub fn run(project: Option<String>, cmd: SimCmd) -> Result<()> {
    if !cfg!(unix) {
        bail!("simulators can't run on this machine: they need a Mac, with Xcode or the Android tools");
    }
    let plain = |e: SimError| anyhow!(e);
    match cmd {
        SimCmd::Setup { limit } => setup(limit),
        SimCmd::List { json } => list(json),
        SimCmd::Start { device, no_wait, wait } => {
            let wait = wait.as_deref().map(duration).transpose()?.unwrap_or(START_WAIT);
            start(project, &device.join(" "), (!no_wait).then_some(wait))
        }
        SimCmd::Install { id, app } => {
            let sim = to_change(&id)?;
            let app = std::fs::canonicalize(&app).map_err(|e| anyhow!("{}: {e}", app.display()))?;
            match sims::install(&sim.id, &app).map_err(plain)? {
                Some(bundle) => {
                    println!("✓ installed {bundle} on {}", sim.id);
                    println!("  open it: shelbi sim launch {} {bundle}", sim.id);
                }
                None => println!("✓ installed {} on {}", app.display(), sim.id),
            }
            Ok(())
        }
        SimCmd::Launch { id, bundle, args } => {
            let sim = to_change(&id)?;
            let pid = sims::open_app(&sim.id, &bundle, &args).map_err(|e| match e {
                SimError::Failed(why) if why.contains("isn't installed") => {
                    let app = match sim.platform {
                        SimPlatform::Ios => ".app",
                        SimPlatform::Android => ".apk",
                    };
                    anyhow!("{why}. Install it first: shelbi sim install {} <path to the {app}>", sim.id)
                }
                e => anyhow!(e),
            })?;
            let pid = pid.map(|pid| format!(" (process {pid})")).unwrap_or_default();
            println!("✓ opened {bundle} on {}{pid}", sim.id);
            println!("  see it: shelbi sim screenshot {} {}.png", sim.id, sim.id);
            Ok(())
        }
        SimCmd::Screenshot { id, file } => screenshot(&id, file),
        SimCmd::Tap { id, x, y } => {
            input(&id, shelbi_proto::sim::SimInput::Tap { x, y })?;
            println!("✓ tapped {id} at ({}, {})", num(x), num(y));
            Ok(())
        }
        SimCmd::Swipe { id, x1, y1, x2, y2, duration: d } => {
            let millis = u32::try_from(duration(&d)?.as_millis()).unwrap_or(u32::MAX);
            input(&id, shelbi_proto::sim::SimInput::Swipe { from: (x1, y1), to: (x2, y2), millis })?;
            println!("✓ swiped {id} from ({}, {}) to ({}, {})", num(x1), num(y1), num(x2), num(y2));
            Ok(())
        }
        SimCmd::Type { id, text } => type_text(&id, &text.join(" ")),
        SimCmd::Button { id, button } => {
            use shelbi_proto::sim::SimButton as B;
            let pressed = match button {
                Button::Home => B::Home,
                Button::Back => B::Back,
                Button::Recents => B::Recents,
                Button::Lock => B::Lock,
                Button::Siri => B::Siri,
                Button::VolumeUp => B::VolumeUp,
                Button::VolumeDown => B::VolumeDown,
            };
            input(&id, shelbi_proto::sim::SimInput::Button { button: pressed })?;
            println!("✓ pressed {} on {id}", button.to_possible_value().map(|v| v.get_name().to_string()).unwrap_or_default());
            Ok(())
        }
        SimCmd::Rotate { id, to } => {
            use shelbi_proto::sim::SimOrientation as O;
            let held = match to {
                Orientation::Portrait => O::Portrait,
                Orientation::UpsideDown => O::PortraitUpsideDown,
                Orientation::LandscapeLeft => O::LandscapeLeft,
                Orientation::LandscapeRight => O::LandscapeRight,
            };
            input(&id, shelbi_proto::sim::SimInput::Rotate { to: held })?;
            let name = to.to_possible_value().map(|v| v.get_name().to_string()).unwrap_or_default();
            println!("✓ turned {id} to {name}. A screenshot gives its new size");
            Ok(())
        }
        SimCmd::Logs { id, app, last, lines, follow } => {
            let sim = sims::running(&sims::find_or_explain(&id).map_err(plain)?.id).map_err(plain)?;
            let last = last.as_deref().map(duration).transpose()?;
            let lines = if follow { None } else { Some(lines.unwrap_or(200)) };
            sims::print_logs(&sim.id, &LogAsk { app, follow, last, lines }).map_err(plain)
        }
        SimCmd::Stop { id, no_wait } => stop(&id, no_wait),
    }
}

fn duration(text: &str) -> Result<Duration> {
    let text = text.trim();
    if let Some(ms) = text.strip_suffix("ms") {
        return Ok(Duration::from_millis(ms.trim().parse().map_err(|_| anyhow!("`{text}` isn't a duration"))?));
    }
    shelbi_core::parse_duration(text).map_err(|e| anyhow!(e))
}

/// `120` for 120.0, `120.5` otherwise.
fn num(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 { format!("{}", n as i64) } else { format!("{n}") }
}

/// An Android screen's size in points has no end of digits.
#[cfg(unix)]
fn tenths(n: f64) -> f64 {
    (n * 10.0).round() / 10.0
}

/// Simulator `id`, running, and this process allowed to change it.
fn to_change(id: &str) -> Result<Simulator> {
    let sim = sims::find_or_explain(id).map_err(|e| anyhow!(e))?;
    sims::to_change(&sim.id, &Caller::from_env(&sim.project)).map_err(|e| anyhow!(e))
}

#[cfg(unix)]
fn connect(sim: &Simulator) -> Result<shelbi_orchestrator::sim_client::SimClient> {
    let client = shelbi_orchestrator::sim_client::SimClient::connect(sim, "cli").map_err(|e| anyhow!(e))?;
    client.ready().map_err(|e| anyhow!(e))?;
    Ok(client)
}

#[cfg(unix)]
fn input(id: &str, input: shelbi_proto::sim::SimInput) -> Result<String> {
    let sim = to_change(id)?;
    let mut client = connect(&sim)?;
    client.input(input).map_err(|e| anyhow!(e))
}

#[cfg(not(unix))]
fn input(_id: &str, _input: shelbi_proto::sim::SimInput) -> Result<String> {
    unreachable!("refused before")
}

fn type_text(id: &str, text: &str) -> Result<()> {
    let skipped = input(id, shelbi_proto::sim::SimInput::Text { text: text.to_string() })?;
    let count = |s: &str| s.chars().count();
    let typed = count(text) - count(&skipped);
    let chars = |n: usize| if n == 1 { "1 character".to_string() } else { format!("{n} characters") };
    println!("✓ typed {} on {id}", chars(typed));
    if !skipped.is_empty() {
        let named: Vec<String> = skipped.chars().map(|c| format!("{c} (U+{:04X})", u32::from(c))).collect();
        eprintln!(
            "! left out {}, which the device's keyboard can't type: {}",
            chars(count(&skipped)),
            named.join(", ")
        );
    }
    Ok(())
}

#[cfg(unix)]
fn screenshot(id: &str, file: Option<PathBuf>) -> Result<()> {
    let sim = sims::find_or_explain(id).map_err(|e| anyhow!(e))?;
    let sim = sims::running(&sim.id).map_err(|e| anyhow!(e))?;
    let mut client = connect(&sim)?;
    let png = client.screenshot().map_err(|e| anyhow!(e))?;
    let status = client.status().clone();
    let file = file.unwrap_or_else(|| PathBuf::from(format!("{}.png", sim.id)));
    std::fs::write(&file, &png).map_err(|e| anyhow!("{}: {e}", file.display()))?;
    let screen = status.screen.ok_or_else(|| anyhow!("{} didn't say how big its screen is", sim.id))?;
    let turned = screen.turn != 0 && turn_picture(&file, screen.turn);
    println!("✓ saved {}", file.display());
    let pixels = |points: f64| (points * screen.scale).round() as u64;
    println!(
        "  the screen is {} x {} points ({} x {} pixels). tap and swipe take points, from the top left",
        num(tenths(screen.width)),
        num(tenths(screen.height)),
        pixels(screen.width),
        pixels(screen.height)
    );
    if screen.turn != 0 && !turned {
        println!("  the picture is upright, and the device is held turned {} degrees clockwise", screen.turn);
    }
    if !status.view.input {
        println!("  it takes no touches or typing: {}", status.view.why.unwrap_or_default());
    }
    Ok(())
}

#[cfg(not(unix))]
fn screenshot(_id: &str, _file: Option<PathBuf>) -> Result<()> {
    unreachable!("refused before")
}

/// Turn the picture at `file` by `degrees` clockwise, as the device is held,
/// with macOS's own `sips`. Whether it did. Only the unix `screenshot` turns one.
#[cfg(unix)]
fn turn_picture(file: &Path, degrees: u16) -> bool {
    let done = std::process::Command::new("sips")
        .args(["--rotate", &degrees.to_string()])
        .arg(file)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    done.is_ok_and(|s| s.success())
}

// ---------------------------------------------------------------------------
// setup

/// What an agent is told when it would answer setup.
const AGENT_SETUP: &str = "setting simulators up is the user's to do, and an agent can't answer for them. \
     Ask the user to run `shelbi sim setup` in their own terminal, or to use Set Up Simulators in the \
     app's Settings, and wait for them";

fn setup(limit: Option<u32>) -> Result<()> {
    if sim_setup::asked_by_agent() {
        bail!(AGENT_SETUP);
    }
    if let Some(n) = limit {
        if !sim_setup::LIMITS.contains(&n) {
            bail!("--limit takes 1 to 4, not {n}");
        }
    }
    let interactive = std::io::stdin().is_terminal();
    if !interactive && limit.is_none() {
        bail!("setup asks its questions in a terminal. Run it in one, or choose with `--limit N`");
    }
    eprintln!("{}\n", words::TITLE);
    eprintln!("  {}", words::LOOKING);
    let mut facts = sim_setup::gather();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut form = words::SimSetup::new();
    form.load(facts.clone());
    print_lines(&form, home.as_deref());

    let offers_install =
        form.lines(home.as_deref()).iter().any(|l| l.id == "companion" && l.action == Some(LineAction::Install));
    if offers_install && interactive {
        let to = facts.companion_install_dir.as_deref().map(|d| words::tilde(d, home.as_deref())).unwrap_or_default();
        let pin = &sim_setup::COMPANION;
        let ask = format!(
            "\nInstall idb_companion {} now? It downloads {} MB from GitHub into {to} [y/N] ",
            pin.version, pin.download_mb
        );
        if yes(&ask)? {
            let installed = sim_setup::install_companion(pin, &mut |step| {
                let said = match step {
                    InstallStep::Downloading => "Downloading idb_companion…",
                    InstallStep::Checking => "Checking the download…",
                    InstallStep::Unpacking => "Unpacking idb_companion…",
                };
                eprintln!("  {said}");
            });
            match installed {
                Ok(path) => {
                    eprintln!("  ✓ installed {}", words::tilde(&path, home.as_deref()));
                    facts = sim_setup::gather();
                    form.load(facts.clone());
                }
                Err(e) => eprintln!("  ! couldn't install idb_companion: {e}. Simulators show as screenshots without it"),
            }
        }
    }

    let chosen = match limit {
        Some(n) => n,
        None => ask_limit(form.limit(), &form.memory_note())?,
    };
    sim_setup::save_limit(chosen).map_err(|e| anyhow!(e))?;
    let many = if chosen == 1 { "1 simulator".to_string() } else { format!("{chosen} simulators") };
    println!("✓ up to {many} may run at once here");
    eprintln!("  Change it with `shelbi sim setup`, or in Settings ▸ General ▸ Simulators in the app");
    Ok(())
}

fn print_lines(form: &words::SimSetup, home: Option<&Path>) {
    for line in form.lines(home) {
        let link = match &line.action {
            Some(LineAction::Link { label, url }) => format!("  ({label}: {url})"),
            _ => String::new(),
        };
        eprintln!("  {} {}{link}", line.mark.glyph(), line.text);
        if let Some(detail) = &line.detail {
            eprintln!("    {detail}");
        }
    }
}

/// Ask a yes-or-no question. No is the answer unless `y` is typed.
fn yes(question: &str) -> Result<bool> {
    eprint!("{question}");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

/// Ask how many, `suggested` on a bare Return, until the answer is one of them.
fn ask_limit(suggested: u32, note: &str) -> Result<u32> {
    eprintln!("\n{}  {note}", words::question());
    loop {
        eprint!("1, 2, 3 or 4 [{suggested}]: ");
        std::io::stderr().flush()?;
        let mut answer = String::new();
        if std::io::stdin().read_line(&mut answer)? == 0 {
            bail!("no answer, so nothing was set up");
        }
        match parse_limit(&answer, suggested) {
            Some(n) => return Ok(n),
            None => eprintln!("  that isn't 1, 2, 3 or 4"),
        }
    }
}

fn parse_limit(answer: &str, suggested: u32) -> Option<u32> {
    let answer = answer.trim();
    if answer.is_empty() {
        return Some(suggested);
    }
    answer.parse().ok().filter(|n| sim_setup::LIMITS.contains(n))
}

// ---------------------------------------------------------------------------
// start, stop

fn start(project: Option<String>, device: &str, wait: Option<Duration>) -> Result<()> {
    let project = start_project(project)?;
    // A person's first start sets them up first. An agent's is refused below,
    // telling it to ask.
    let set_up = shelbi_state::load_user_config().ok().and_then(|c| c.simulators.limit).is_some();
    if !set_up && !sim_setup::asked_by_agent() && std::io::stdin().is_terminal() {
        eprintln!("Simulators aren't set up on this machine yet. First, a few questions.\n");
        setup(None)?;
        eprintln!();
    }
    let caller = Caller::from_env(&project);
    let req = StartSim {
        project: project.clone(),
        machine: match shelbi_state::load_project(&project) {
            Ok(loaded) => sims::local_machine(&loaded),
            // A worker's machine has no name for itself: the hub knows it by
            // its own when it hears of the simulator.
            Err(_) => "this machine".to_string(),
        },
        device: device.to_string(),
        started_by: caller.started_by,
        started_in: caller.started_in,
    };
    let sim = sims::start(&req).map_err(start_refused)?;
    let what = format!("{} ({})", sim.device.name, sim.device.os);
    let made = if sim.made.is_some() { ", a new device of its own" } else { "" };
    let Some(wait) = wait else {
        eprintln!("starting {what} as {}{made}. `shelbi sim list` says when it is running", sim.id);
        println!("{}", sim.id);
        return Ok(());
    };
    eprintln!("starting {what} as {}{made}…", sim.id);
    let began = Instant::now();
    let sim = loop {
        match sims::wait_until_ready(&sim.id, Duration::from_secs(30).min(wait.saturating_sub(began.elapsed()))) {
            Ok(sim) => break sim,
            Err(SimError::Failed(_)) if began.elapsed() < wait && still_starting(&sim.id) => {
                eprintln!("  still starting ({})", shelbi_core::format_duration(whole_seconds(began.elapsed())));
            }
            Err(e) => return Err(anyhow!(e)),
        }
    };
    println!("{}", sim.id);
    eprintln!("{} is running: {what}. Stop it with `shelbi sim stop {}` when you are done", sim.id, sim.id);
    Ok(())
}

/// The project a simulator is started for: the one named, or the session's.
/// A worker whose hub is on another machine names its project, which needn't
/// be registered here: the simulator runs here, and the hub hears of it
/// through this machine's relay (`shelbi_orchestrator::sim_far`).
fn start_project(project: Option<String>) -> Result<String> {
    let session = super::hub_session::HubSession::current().and_then(|s| s.caller).map(|c| c.project);
    match (project, session) {
        (Some(named), Some(own)) if named == own => Ok(named),
        (None, Some(own)) => Ok(own),
        (named, _) => super::require_registered_project(named),
    }
}

fn still_starting(id: &str) -> bool {
    sims::find(id).is_ok_and(|s| s.state == SimState::Starting && !s.stopping)
}

fn whole_seconds(d: Duration) -> Duration {
    Duration::from_secs(d.as_secs())
}

/// What `start` says when it can't, with what to do about it.
fn start_refused(e: SimError) -> anyhow::Error {
    match &e {
        SimError::AtLimit { .. } => anyhow!("{e}. Stop one with `shelbi sim stop <id>`, or ask the user to raise the limit"),
        SimError::NoSuchDevice(_) => anyhow!("{e}. `shelbi sim list` shows them"),
        _ => anyhow!(e),
    }
}

fn stop(id: &str, no_wait: bool) -> Result<()> {
    let sim = sims::find_or_explain(id).map_err(|e| anyhow!(e))?;
    if !Caller::from_env(&sim.project).may_change(&sim) {
        return Err(anyhow!(sims::not_yours(&sim)));
    }
    let already = sim.stopping;
    sims::stop(&sim.id).map_err(|e| anyhow!(e))?;
    let what = format!("{} ({})", sim.id, sim.device.name);
    if no_wait {
        println!("✓ stopping {what}");
        return Ok(());
    }
    if already {
        eprintln!("{} was already stopping", sim.id);
    }
    let until = Instant::now() + STOP_WAIT;
    while Instant::now() < until {
        if sims::find(&sim.id).is_err() {
            println!("✓ stopped {what}");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    println!("✓ stopping {what}. It goes on in the background");
    Ok(())
}

// ---------------------------------------------------------------------------
// list

/// One row of `list`: a simulator of Shelbi's, or a device it doesn't run.
#[derive(Debug, Clone, PartialEq)]
struct Row {
    id: Option<String>,
    name: String,
    os: String,
    udid: String,
    state: String,
    owner: Option<String>,
    reason: Option<String>,
    /// Its owner's, which Shelbi only ever copies.
    copied: bool,
}

fn list(as_json: bool) -> Result<()> {
    let store = shelbi_state::simulators::read_simulators().map_err(|e| anyhow!(e))?;
    let inventory = sims::inventory();
    let limit = shelbi_state::load_user_config().ok().and_then(|c| c.simulators.limit);
    let empty = SimInventory::default();
    let rows = rows(&store.simulators, inventory.as_ref().unwrap_or(&empty));
    let leftovers = inventory
        .as_ref()
        .map(|inv| {
            inv.devices.iter().filter(|d| is_made_name(&d.device.name) && !store.claims(&d.device.udid)).count()
        })
        .unwrap_or(0);
    if as_json {
        let devices: Vec<_> = rows
            .iter()
            .map(|r| {
                json!({ "id": r.id, "name": r.name, "os": r.os, "udid": r.udid, "state": r.state,
                        "shelbi": r.id.is_some(), "owner": r.owner, "reason": r.reason })
            })
            .collect();
        let (models, support, error) = match &inventory {
            Ok(inv) => (json!(inv.models), json!(inv.support), None),
            Err(e) => (json!([]), json!([]), Some(e.to_string())),
        };
        let out = json!({ "limit": limit, "running": store.holding().count(), "devices": devices,
                          "models": models, "support": support, "leftover_copies": leftovers, "error": error });
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    print_rows(&rows);
    if let Err(e) = &inventory {
        println!("\n! {e}");
    }
    if let Ok(inv) = &inventory {
        if let Some(line) = android_models(inv) {
            println!("\n{line}");
        }
        for s in inv.support.iter().filter(|s| s.why.is_some()) {
            println!("\n{}: {}", s.platform.label(), s.why.as_deref().unwrap_or_default());
        }
    }
    let running = store.holding().count();
    match limit {
        Some(limit) => println!("\n{running} of {limit} running (the limit on this machine)"),
        None => println!(
            "\nSimulators aren't set up on this machine: the user chooses how many may run at once, with \
             `shelbi sim setup` or in the app's Settings"
        ),
    }
    if leftovers > 0 {
        println!("{leftovers} device(s) Shelbi made are left over from earlier simulators");
    }
    Ok(())
}

/// The Android devices a start can make. Xcode comes with a device of each
/// model, which the list shows. Android's tools come with none.
fn android_models(inventory: &SimInventory) -> Option<String> {
    let models = || inventory.models.iter().filter(|m| m.platform == SimPlatform::Android);
    let each = |of: fn(&SimModel) -> &str| {
        let mut seen: Vec<&str> = Vec::new();
        for name in models().map(of) {
            if !seen.contains(&name) {
                seen.push(name);
            }
        }
        seen.join(", ")
    };
    models().next()?;
    Some(format!("Android devices `start` can make: {} ({})", each(|m| &m.name), each(|m| &m.os)))
}

/// Shelbi's simulators first, then the devices that are on, then the rest.
fn rows(simulators: &[Simulator], inventory: &SimInventory) -> Vec<Row> {
    let mut out: Vec<Row> = simulators
        .iter()
        .map(|s| {
            let (state, reason) = match &s.state {
                _ if s.stopping => ("stopping", None),
                SimState::Starting => ("starting", None),
                SimState::Running => ("running", None),
                SimState::Failed { reason } => ("failed", Some(reason.clone())),
            };
            Row {
                id: Some(s.id.clone()),
                name: s.device.name.clone(),
                os: s.device.os.clone(),
                udid: s.device.udid.clone(),
                state: state.into(),
                owner: Some(s.owner()),
                reason,
                copied: false,
            }
        })
        .collect();
    let held = |d: &ListedDevice| simulators.iter().any(|s| s.holds_device() && s.device.udid == d.device.udid);
    let mut others: Vec<&ListedDevice> =
        inventory.devices.iter().filter(|d| !held(d) && !is_made_name(&d.device.name)).collect();
    others.sort_by_key(|d| !d.in_use);
    out.extend(others.into_iter().map(|d| Row {
        id: None,
        name: d.device.name.clone(),
        os: d.device.os.clone(),
        udid: d.device.udid.clone(),
        state: if d.in_use { "on".into() } else { "off".into() },
        owner: None,
        reason: None,
        copied: d.copy_only,
    }));
    out
}

fn print_rows(rows: &[Row]) {
    if rows.is_empty() {
        println!("No simulators on this machine.");
        return;
    }
    let cells: Vec<[String; 5]> = rows
        .iter()
        .map(|r| {
            let owner = match (&r.id, &r.owner) {
                (Some(_), Some(owner)) => owner.clone(),
                _ if r.state == "on" => "not Shelbi's: listed only".into(),
                _ if r.copied => "a start makes a copy".into(),
                _ => String::new(),
            };
            let state = match &r.reason {
                Some(why) => format!("{}: {why}", r.state),
                None => r.state.clone(),
            };
            [r.id.clone().unwrap_or_else(|| "-".into()), r.name.clone(), r.os.clone(), state, owner]
        })
        .collect();
    let header = ["ID", "DEVICE", "SYSTEM", "STATE", "STARTED BY"].map(String::from);
    let width = |i: usize| cells.iter().chain([&header]).map(|c| c[i].chars().count()).max().unwrap_or(0);
    let widths: Vec<usize> = (0..4).map(width).collect();
    for row in [&header].into_iter().chain(&cells) {
        let mut line = String::new();
        for (i, cell) in row.iter().enumerate().take(4) {
            line.push_str(&format!("{cell:<w$}  ", w = widths[i]));
        }
        line.push_str(&row[4]);
        println!("{}", line.trim_end());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_state::awareness::{JobPlace, JobStarter};
    use shelbi_state::simulators::SimDevice;

    fn sim(id: &str, udid: &str, state: SimState) -> Simulator {
        Simulator {
            id: id.into(),
            project: "demo".into(),
            machine: "hub".into(),
            platform: SimPlatform::Ios,
            device: SimDevice { udid: udid.into(), name: "iPhone 17".into(), os: "iOS 26.3".into(), ..Default::default() },
            made: None,
            boot: None,
            state,
            stopping: false,
            started_by: None,
            started_in: None,
            in_review: false,
            started_at: chrono::Utc::now(),
            launched_at: chrono::Utc::now(),
            relaunches: 0,
        }
    }

    fn listed(udid: &str, name: &str, in_use: bool) -> ListedDevice {
        let device = SimDevice { udid: udid.into(), name: name.into(), os: "iOS 26.3".into(), ..Default::default() };
        ListedDevice { platform: SimPlatform::Ios, device, in_use, copy_only: false }
    }

    #[test]
    fn the_list_puts_shelbis_first_and_marks_the_rest_by_whether_they_are_on() {
        let mut worker = sim("s3", "A", SimState::Running);
        worker.started_by = Some(JobStarter { workspace: "alpha".into(), agent: Some("developer".into()), task: Some("t-1".into()) });
        let mut pane = sim("s4", "", SimState::Failed { reason: "no room".into() });
        pane.started_in = Some(JobPlace::Pane("k3".into()));
        let inventory = SimInventory {
            devices: vec![
                listed("A", "iPhone 17", true),
                listed("B", "iPhone 16", false),
                listed("C", "Mine", true),
                listed("D", "iPhone 17 (Shelbi s2 abcdef)", false),
            ],
            ..Default::default()
        };
        let rows = rows(&[worker, pane], &inventory);
        let seen: Vec<(Option<&str>, &str, &str, Option<&str>)> =
            rows.iter().map(|r| (r.id.as_deref(), r.name.as_str(), r.state.as_str(), r.owner.as_deref())).collect();
        assert_eq!(
            seen,
            [
                (Some("s3"), "iPhone 17", "running", Some("alpha (developer, t-1)")),
                (Some("s4"), "iPhone 17", "failed", Some("split pane")),
                (None, "Mine", "on", None),
                (None, "iPhone 16", "off", None),
            ],
            "a copy Shelbi made is counted, not listed"
        );
        assert_eq!(rows[1].reason.as_deref(), Some("no room"));
    }

    #[test]
    fn the_android_devices_there_could_be_are_named_once() {
        let model = |platform, name: &str, os: &str| SimModel {
            platform,
            name: name.into(),
            model: String::new(),
            runtime: String::new(),
            os: os.into(),
        };
        let mut inventory = SimInventory { models: vec![model(SimPlatform::Ios, "iPhone 17", "iOS 26.3")], ..Default::default() };
        assert_eq!(android_models(&inventory), None);
        for os in ["Android 17", "Android 16"] {
            inventory.models.extend(["Medium Phone", "Pixel 10"].map(|name| model(SimPlatform::Android, name, os)));
        }
        let line = android_models(&inventory).unwrap();
        assert!(line.ends_with("can make: Medium Phone, Pixel 10 (Android 17, Android 16)"), "{line}");
    }

    #[test]
    fn a_limit_is_typed_or_taken_as_suggested() {
        assert_eq!(parse_limit("\n", 2), Some(2));
        assert_eq!(parse_limit(" 3 \n", 1), Some(3));
        assert_eq!(parse_limit("5", 1), None);
        assert_eq!(parse_limit("two", 1), None);
    }

    #[test]
    fn durations_take_milliseconds_too() {
        assert_eq!(duration("300ms").unwrap(), Duration::from_millis(300));
        assert_eq!(duration("2s").unwrap(), Duration::from_secs(2));
        assert_eq!(duration("10m").unwrap(), Duration::from_secs(600));
        assert!(duration("soon").is_err());
        assert_eq!((num(120.0), num(12.5)), ("120".to_string(), "12.5".to_string()));
    }
}
