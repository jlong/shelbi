//! Apple's `simctl`: listing, making, starting and stopping devices.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use shelbi_state::simulators::{ListedDevice, SimDevice, SimModel, SimPlatform};
use tokio::process::Command;

use crate::backend::{Boot, LogAsk};

/// How long a command may take on a busy machine before it counts as stuck.
const COMMAND: Duration = Duration::from_secs(120);
/// How long an install may take: a large app is copied and checked.
const INSTALL: Duration = Duration::from_secs(600);
/// How long a device may take to start. The first start of a new one copies and
/// migrates its data, which takes minutes on a slow or busy Mac.
const BOOT: Duration = Duration::from_secs(600);

/// Run a tool, and return what it printed.
pub async fn run(program: &str, args: &[&str], limit: Duration) -> Result<Vec<u8>> {
    let child = Command::new(program).args(args).stdin(Stdio::null()).kill_on_drop(true).output();
    let what = || format!("`{program} {}`", args.join(" "));
    let out = match tokio::time::timeout(limit, child).await {
        Ok(out) => out.with_context(|| format!("can't run {}", what()))?,
        Err(_) => bail!("{} hasn't finished after {} s", what(), limit.as_secs()),
    };
    if !out.status.success() {
        bail!("{} failed: {}", what(), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

async fn simctl(args: &[&str], limit: Duration) -> Result<Vec<u8>> {
    run("xcrun", &[&["simctl"], args].concat(), limit).await
}

/// `simctl list -j`, the parts used.
#[derive(Debug, Default, Deserialize)]
pub struct List {
    #[serde(default)]
    devices: HashMap<String, Vec<Device>>,
    #[serde(default)]
    runtimes: Vec<Runtime>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Device {
    udid: String,
    name: String,
    state: String,
    #[serde(default)]
    is_available: bool,
    #[serde(default)]
    device_type_identifier: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Runtime {
    identifier: String,
    name: String,
    version: String,
    #[serde(default)]
    platform: String,
    #[serde(default)]
    is_available: bool,
    #[serde(default)]
    supported_device_types: Vec<DeviceType>,
}

#[derive(Debug, Deserialize)]
struct DeviceType {
    identifier: String,
    name: String,
}

pub async fn list() -> Result<List> {
    let text = simctl(&["list", "-j"], COMMAND).await?;
    serde_json::from_slice(&text).context("reading `simctl list`")
}

impl List {
    /// The iOS systems that can run, newest first. Watches, TVs and headsets
    /// aren't supported.
    fn systems(&self) -> Vec<&Runtime> {
        let mut found: Vec<&Runtime> =
            self.runtimes.iter().filter(|r| r.is_available && r.platform == "iOS").collect();
        found.sort_by_key(|r| std::cmp::Reverse(numbers(&r.version)));
        found
    }

    pub fn devices(&self) -> Vec<ListedDevice> {
        let mut out = Vec::new();
        for system in self.systems() {
            for d in self.devices.get(&system.identifier).into_iter().flatten().filter(|d| d.is_available) {
                out.push(ListedDevice {
                    platform: SimPlatform::Ios,
                    device: SimDevice {
                        udid: d.udid.clone(),
                        name: d.name.clone(),
                        model: d.device_type_identifier.clone(),
                        runtime: system.identifier.clone(),
                        os: system.name.clone(),
                    },
                    in_use: d.state != "Shutdown",
                    copy_only: false,
                });
            }
        }
        out
    }

    /// The id of the device Shelbi made as `name`: the one with the id `udid`, or
    /// with that name when its making was cut short and `udid` is empty. Goes
    /// through every device, also one whose runtime has been removed.
    pub fn made(&self, name: &str, udid: &str) -> Option<String> {
        let ours = |d: &&Device| if udid.is_empty() { d.name == name } else { d.udid == udid };
        self.devices.values().flatten().find(ours).map(|d| d.udid.clone())
    }

    /// Each model once, on the newest system that runs it.
    pub fn models(&self) -> Vec<SimModel> {
        let mut out: Vec<SimModel> = Vec::new();
        for system in self.systems() {
            for t in &system.supported_device_types {
                if !out.iter().any(|m| m.model == t.identifier) {
                    out.push(SimModel {
                        platform: SimPlatform::Ios,
                        name: t.name.clone(),
                        model: t.identifier.clone(),
                        runtime: system.identifier.clone(),
                        os: system.name.clone(),
                    });
                }
            }
        }
        out
    }
}

pub fn numbers(version: &str) -> Vec<u32> {
    version.split('.').filter_map(|n| n.trim().parse().ok()).collect()
}

/// Start the device. `simctl` refuses one that is on already, which is how a
/// start someone else got in first with is told from this one.
pub async fn boot(udid: &str) -> Result<Boot> {
    match simctl(&["boot", udid], BOOT).await {
        Ok(_) => Ok(Boot::Started),
        Err(e) if in_state(&e, &["Booted", "Booting"]) => Ok(Boot::AlreadyOn),
        Err(e) => Err(e),
    }
}

/// Wait for a device that is on. Without `-b`, which would start one that has
/// been shut down meanwhile.
pub async fn wait_booted(udid: &str) -> Result<()> {
    simctl(&["bootstatus", udid], BOOT).await.map(|_| ())
}

pub async fn shutdown(udid: &str) -> Result<()> {
    match simctl(&["shutdown", udid], COMMAND).await {
        Err(e) if in_state(&e, &["Shutdown"]) => Ok(()),
        other => other.map(|_| ()),
    }
}

fn in_state(e: &anyhow::Error, states: &[&str]) -> bool {
    let said = e.to_string();
    states.iter().any(|state| said.contains(&format!("current state: {state}")))
}

pub async fn create(name: &str, model: &str, runtime: &str) -> Result<String> {
    let said = simctl(&["create", name, model, runtime], COMMAND).await?;
    let said = String::from_utf8_lossy(&said);
    let udid = said.lines().last().unwrap_or("").trim();
    if !is_udid(udid) {
        bail!("`simctl create` printed `{udid}`, not a device id");
    }
    Ok(udid.to_string())
}

/// Delete the device, and the logs `simctl` leaves behind.
pub async fn delete(udid: &str) -> Result<()> {
    if !is_udid(udid) {
        bail!("`{udid}` isn't a device id");
    }
    simctl(&["delete", udid], COMMAND).await?;
    if let Some(home) = std::env::var_os("HOME") {
        let _ = std::fs::remove_dir_all(std::path::Path::new(&home).join("Library/Logs/CoreSimulator").join(udid));
    }
    Ok(())
}

/// Install the app at `app`. Returns its id, read from the app itself.
pub async fn install(udid: &str, app: &Path) -> Result<Option<String>> {
    let path = app.to_string_lossy();
    simctl(&["install", udid, &path], INSTALL).await?;
    Ok(plist_value(&app.join("Info.plist"), "CFBundleIdentifier").await)
}

/// Open `bundle`, quitting it first if it is open. Returns its process id.
pub async fn launch(udid: &str, bundle: &str, args: &[String]) -> Result<Option<u32>> {
    // Asked first, for a plainer answer than the one `launch` gives.
    if app_container(udid, bundle).await.is_err() {
        bail!("`{bundle}` isn't installed on this device");
    }
    let mut all = vec!["launch", "--terminate-running-process", udid, bundle];
    all.extend(args.iter().map(String::as_str));
    let said = simctl(&all, COMMAND).await?;
    Ok(launched_pid(&String::from_utf8_lossy(&said)))
}

/// `com.example.app: 4242`, as `simctl launch` prints it.
fn launched_pid(said: &str) -> Option<u32> {
    said.lines().find_map(|line| line.rsplit_once(": ")?.1.trim().parse().ok())
}

/// Where the app `bundle` is installed on the device.
async fn app_container(udid: &str, bundle: &str) -> Result<PathBuf> {
    let said = simctl(&["get_app_container", udid, bundle, "app"], COMMAND).await?;
    let path = String::from_utf8_lossy(&said).trim().to_string();
    if path.is_empty() {
        bail!("`{bundle}` isn't installed on this device");
    }
    Ok(path.into())
}

/// The name of the program the app `bundle` runs as, which is what its log
/// lines go by.
pub async fn app_program(udid: &str, bundle: &str) -> Result<String> {
    let container = app_container(udid, bundle).await?;
    let program = plist_value(&container.join("Info.plist"), "CFBundleExecutable").await;
    Ok(program.unwrap_or_else(|| container.file_stem().unwrap_or_default().to_string_lossy().into_owned()))
}

/// One string out of a property list.
async fn plist_value(plist: &Path, key: &str) -> Option<String> {
    let path = plist.to_string_lossy();
    let said = run("plutil", &["-extract", key, "raw", "-o", "-", &path], COMMAND).await.ok()?;
    let value = String::from_utf8_lossy(&said).trim().to_string();
    (!value.is_empty()).then_some(value)
}

/// What prints the device's log: what came in the last `ask.last`, or what
/// comes from now on.
pub fn log_command(udid: &str, ask: &LogAsk, program: Option<&str>) -> Command {
    let mut cmd = Command::new("xcrun");
    cmd.args(["simctl", "spawn", udid, "log"]);
    if ask.follow {
        cmd.args(["stream", "--style", "compact"]);
    } else {
        cmd.args(["show", "--style", "compact", "--last", &format!("{}s", ask.last.as_secs().max(1))]);
    }
    if let (Some(bundle), Some(program)) = (&ask.app, program) {
        cmd.args(["--predicate", &log_predicate(bundle, program)]);
    }
    cmd.stdin(Stdio::null()).kill_on_drop(true);
    cmd
}

/// An app's own lines: those it files under its id, and those its program
/// writes other than Apple's frameworks', which are most of them.
fn log_predicate(bundle: &str, program: &str) -> String {
    let quoted = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    format!(
        "subsystem == {} OR (process == {} AND NOT subsystem BEGINSWITH \"com.apple.\")",
        quoted(bundle),
        quoted(program)
    )
}

/// Change a setting of the device's: `simctl ui <udid> appearance dark`.
pub async fn ui(udid: &str, ui: crate::backend::Ui) -> Result<()> {
    let (what, value) = match ui {
        crate::backend::Ui::Appearance { dark } => ("appearance", if dark { "dark" } else { "light" }),
        crate::backend::Ui::TextSize(size) => ("content_size", size.simctl()),
    };
    simctl(&["ui", udid, what, value], COMMAND).await.map(drop)
}

pub async fn screenshot(udid: &str) -> Result<Vec<u8>> {
    simctl(&["io", udid, "screenshot", "--type=png", "-"], COMMAND).await
}

fn is_udid(udid: &str) -> bool {
    udid.len() == 36
        && udid.char_indices().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_hexdigit() })
}

/// The run the device is in: the process id and start time of its `launchd_sim`,
/// which lives exactly as long as the device is on. (`simctl` gives nothing that
/// tells one run from the next.)
pub async fn run_of(udid: &str) -> Result<Option<String>> {
    // UTC and the C locale, or the same start would read differently after a
    // change of time zone.
    let out = Command::new("/bin/ps")
        .args(["-axww", "-o", "pid=,lstart=,args="])
        .env("TZ", "UTC")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .context("can't list processes")?;
    if !out.status.success() {
        return Err(anyhow!("can't list processes: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(find_run(&String::from_utf8_lossy(&out.stdout), udid))
}

fn find_run(processes: &str, udid: &str) -> Option<String> {
    let place = format!("/Devices/{udid}/");
    processes.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        let started: Vec<&str> = words.by_ref().take(6).collect();
        let program = words.next()?;
        (program.ends_with("launchd_sim") && line.contains(&place)).then(|| started.join(" "))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> List {
        serde_json::from_str(include_str!("../../../tests/fixtures/simctl-list.json")).unwrap()
    }

    #[test]
    fn devices_and_models_come_newest_system_first_and_only_ios() {
        let list = sample();
        let devices: Vec<(String, String, bool)> =
            list.devices().into_iter().map(|d| (d.device.name, d.device.os, d.in_use)).collect();
        let row = |name: &str, os: &str, in_use| (name.to_string(), os.to_string(), in_use);
        assert_eq!(
            devices,
            [
                row("iPhone 17", "iOS 27.2", true),
                row("Going down", "iOS 27.2", true),
                row("iPhone 17", "iOS 26.3", false),
            ],
            "no watch, and none whose system is missing"
        );
        let models: Vec<(String, String)> = list.models().into_iter().map(|m| (m.name, m.os)).collect();
        let row = |name: &str, os: &str| (name.to_string(), os.to_string());
        assert_eq!(models, [row("iPhone 17", "iOS 27.2"), row("iPhone 11", "iOS 26.3")]);
    }

    /// What `simctl` said of two devices whose runtime was missing: one named the
    /// way Shelbi names those it makes, and one of the user's.
    #[test]
    fn a_device_shelbi_made_is_found_without_its_runtime_and_the_users_never_is() {
        const MADE: &str = "iPhone 17 (Shelbi s3 k3f9qa)";
        const UDID: &str = "FEE515C4-F87F-4E4A-960F-8258306756FD";
        const USERS: &str = "4E4FF281-B95F-4552-8CA6-72DA95D0216C";
        let gone = include_str!("../../../tests/fixtures/simctl-runtime-gone.json");
        let list: List = serde_json::from_str(gone).unwrap();
        assert!(list.devices().is_empty(), "neither can be started");
        assert_eq!(list.made(MADE, UDID).as_deref(), Some(UDID));
        assert_eq!(list.made(MADE, "").as_deref(), Some(UDID), "its making was cut short");

        // With Shelbi's gone too, nothing is left to find: not by a like name,
        // and not by the same name once the id is known.
        let without = gone.replace(UDID, "00000000-0000-0000-0000-000000000000").replace("k3f9qa", "zzzzzz");
        let list: List = serde_json::from_str(&without).unwrap();
        assert!(list.devices.values().flatten().any(|d| d.udid == USERS && d.name == "iPhone 17"));
        assert_eq!(list.made(MADE, UDID), None);
        assert_eq!(list.made(MADE, ""), None);
        assert_eq!(list.made("iPhone 17", UDID), None);
    }

    #[test]
    fn a_run_is_told_by_its_own_launchd() {
        let udid = "C46E1F94-E3E8-4A07-9106-05A74C8BC902";
        let ps = format!(
            "  501 Tue Dec 29 18:50:14 2026     tail -f /x/Devices/{udid}/data/log\n\
             41927 Tue Dec 29 18:50:15 2026     launchd_sim /x/Devices/{udid}/data/var/run/launchd_bootstrap.plist\n\
             41999 Tue Dec 29 18:51:00 2026     launchd_sim /x/Devices/OTHER/data/var/run/launchd_bootstrap.plist\n"
        );
        assert_eq!(find_run(&ps, udid).as_deref(), Some("41927 Tue Dec 29 18:50:15 2026"));
        assert_eq!(find_run(&ps, "B242D77A-28E8-4CEE-A188-7166317ED53F"), None);
    }

    #[test]
    fn only_a_device_id_is_ever_deleted() {
        assert!(is_udid("C46E1F94-E3E8-4A07-9106-05A74C8BC902"));
        for not in ["", "all", "unavailable", "booted", "../../x", "C46E1F94-E3E8-4A07-9106-05A74C8BC90Z"] {
            assert!(!is_udid(not), "{not}");
        }
    }

    #[test]
    fn what_simctl_launch_prints_gives_the_process_id() {
        assert_eq!(launched_pid("com.example.app: 4242\n"), Some(4242));
        assert_eq!(launched_pid("nothing to see"), None);
    }

    #[test]
    fn an_apps_log_goes_by_its_program_and_its_id() {
        assert_eq!(
            log_predicate("com.example.app", "App"),
            r#"subsystem == "com.example.app" OR (process == "App" AND NOT subsystem BEGINSWITH "com.apple.")"#
        );
        assert!(log_predicate("a\"b", "c\\d").starts_with(r#"subsystem == "a\"b" OR (process == "c\\d" AND"#));
    }

    #[test]
    fn a_state_simctl_refuses_over_is_read_from_what_it_says() {
        let e = anyhow!("`xcrun simctl boot X` failed: Unable to boot device in current state: Booted");
        assert!(in_state(&e, &["Booted"]) && !in_state(&e, &["Shutdown"]));
    }
}
