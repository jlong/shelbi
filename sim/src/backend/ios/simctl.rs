//! Apple's `simctl`: listing, making, starting and stopping devices.

use std::collections::HashMap;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use shelbi_state::simulators::{ListedDevice, SimDevice, SimModel, SimPlatform};
use tokio::process::Command;

use crate::backend::Boot;

/// How long a command may take on a busy machine before it counts as stuck.
const COMMAND: Duration = Duration::from_secs(120);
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
                });
            }
        }
        out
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
    fn a_state_simctl_refuses_over_is_read_from_what_it_says() {
        let e = anyhow!("`xcrun simctl boot X` failed: Unable to boot device in current state: Booted");
        assert!(in_state(&e, &["Booted"]) && !in_state(&e, &["Shutdown"]));
    }
}
