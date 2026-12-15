//! `shelbi machine <subcommand>` — find or install a compatible `shelbi`
//! binary on the project's declared remote machines (Phase 5 of the
//! remove-tmux plan). The reusable logic lives in
//! [`shelbi_orchestrator::machine`]; this module is the CLI surface: it maps a
//! project's [`shelbi_core::Machine`] to the SSH exec seam, runs the
//! probe/install, persists the per-machine record, and prints the result.
//!
//! Nothing here touches dispatch — the recorded path is consumed later by the
//! `rt-remote-spawn` subtask.

use anyhow::{anyhow, Result};
use clap::Subcommand;
use shelbi_core::{Machine, MachineKind};
use shelbi_orchestrator::diagnosis;
use shelbi_orchestrator::machine as m;
use shelbi_orchestrator::machine_readiness as r;
use shelbi_state::tailnet::{self, MachineState};
use shelbi_state::machine_state::{self, MachineRecord, SOURCE_PATH, SOURCE_SHELBI_BIN};

use super::require_project;

#[derive(Debug, Subcommand)]
pub enum MachineCmd {
    /// Find or install a compatible `shelbi` on a remote machine. Probes the
    /// machine's interactive-login PATH for a compatible binary; otherwise
    /// installs the matching release to `~/.shelbi/bin/shelbi`. Idempotent: a
    /// second run with a compatible binary in place changes nothing.
    Setup {
        /// Machine name, as declared under `machines:` in the project YAML.
        name: String,
    },
    /// Check that a machine is ready for this project: SSH connects, a
    /// compatible `shelbi` is there, Git is usable, and the project directory
    /// is a writable checkout root. Reads only; installs and creates nothing.
    /// Records the verified binary when everything checks out.
    Check {
        /// Machine name, as declared under `machines:` in the project YAML.
        name: String,
    },
    /// Show each machine's reachability, resolved `shelbi` path, version, and
    /// whether it is compatible with this hub. With NAME, shows just that one.
    Status {
        /// Machine to inspect. Omit to show every declared machine.
        name: Option<String>,
    },
}

pub fn run(project_opt: Option<String>, cmd: MachineCmd) -> Result<()> {
    let project = require_project(project_opt)?;
    let p = shelbi_state::load_project(&project).map_err(|e| anyhow!(e))?;
    match cmd {
        MachineCmd::Setup { name } => {
            let machine = p
                .machine(&name)
                .ok_or_else(|| anyhow!("no machine named `{name}` in project `{project}`"))?;
            setup(machine)
        }
        MachineCmd::Check { name } => {
            let machine = p
                .machine(&name)
                .ok_or_else(|| anyhow!("no machine named `{name}` in project `{project}`"))?;
            check(machine)
        }
        MachineCmd::Status { name } => match name {
            Some(n) => {
                let machine = p
                    .machine(&n)
                    .ok_or_else(|| anyhow!("no machine named `{n}` in project `{project}`"))?;
                status(std::slice::from_ref(machine))
            }
            None => status(&p.machines),
        },
    }
}

// ---------------------------------------------------------------------------
// setup

fn setup(machine: &Machine) -> Result<()> {
    if matches!(machine.kind, MachineKind::Local) {
        println!(
            "{}: local machine — it runs the hub's own `shelbi` binary; no remote setup needed.",
            machine.name
        );
        return Ok(());
    }

    let hub = m::hub_version();
    let exec = m::SshExec::new(machine.host(), machine.name.clone());
    let fetch = m::CurlHubFetch;

    match m::setup(&exec, &fetch, &hub) {
        Ok(action) => {
            report_action(&machine.name, &action);
            // Persist the resolved binary so `status` can show it even when a
            // later reachability probe is slow.
            if let Some(rec) = record_from_action(&action, &ssh_host(machine)) {
                let _ = machine_state::save_machine_record(&machine.name, Some(rec));
            }
            Ok(())
        }
        Err(e) => Err(anyhow!("{}: {}", machine.name, e.failure_message(&ssh_host(machine), &machine.name))),
    }
}

fn report_action(name: &str, action: &m::SetupAction) {
    match action {
        m::SetupAction::AlreadyCompatible {
            path,
            version,
            source,
        } => {
            println!(
                "{name}: already set up — compatible shelbi {version} at {path} ({}).",
                source_label(source)
            );
        }
        m::SetupAction::Installed {
            path,
            version,
            updated_from,
            alongside,
            from,
        } => {
            let how = match from {
                m::InstallSource::Release => "",
                m::InstallSource::ReleaseViaHub => {
                    " (fetched on the hub and copied over SSH; the machine couldn't download it)"
                }
                m::InstallSource::HubBinary => {
                    " (the hub's own binary, copied over SSH; its version has no release)"
                }
            };
            match updated_from {
                Some(old) => println!("{name}: updated shelbi {old} to {version} at {path}{how}."),
                None => println!("{name}: installed shelbi {version} to {path}{how}."),
            }
            if let Some(old) = alongside {
                let old_v = old
                    .version
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "unknown".into());
                println!(
                    "{name}: left the existing shelbi {old_v} at {} untouched (this hub can't use \
                     it); the managed copy sits alongside it.",
                    old.path
                );
            }
        }
    }
}

/// The SSH destination a machine connects to (its host, else its name).
fn ssh_host(machine: &Machine) -> String {
    match machine.host() {
        shelbi_core::Host::Ssh { host } => host,
        shelbi_core::Host::Local => machine.name.clone(),
    }
}

fn record_from_action(action: &m::SetupAction, host: &str) -> Option<MachineRecord> {
    let (path, version, compatible, source) = match action {
        m::SetupAction::AlreadyCompatible {
            path,
            version,
            source,
        } => (path.clone(), *version, true, *source),
        m::SetupAction::Installed { path, version, .. } => {
            (path.clone(), *version, true, SOURCE_SHELBI_BIN)
        }
    };
    Some(MachineRecord {
        path,
        version: version.to_string(),
        compatible,
        source: source.to_string(),
        checked_at: chrono::Utc::now(),
        host: Some(host.to_string()),
    })
}

// ---------------------------------------------------------------------------
// check

fn check(machine: &Machine) -> Result<()> {
    if matches!(machine.kind, MachineKind::Local) {
        println!("{}: local machine — nothing to check over SSH.", machine.name);
        return Ok(());
    }
    let host = ssh_host(machine);
    let target = r::ReadinessTarget {
        host: host.clone(),
        work_dir: machine.work_dir.display().to_string(),
    };
    let readiness = r::check_host(&target, Default::default());
    if let Some(message) = readiness.failure_message(&host, &machine.name) {
        let Some(failure) = readiness.unexplained() else {
            return Err(anyhow!("{}: {message}", machine.name));
        };
        // As `main` would print it, but before the seconds that finding out
        // more can take.
        eprintln!("Error: {}: {message}", machine.name);
        if let Some(more) = diagnosis::explain_failure(&host, &machine.name, &failure, false) {
            eprintln!("\n{more}");
        }
        std::process::exit(1);
    }
    let report = readiness.report().expect("reached");
    let issues = report.issues();
    for note in report.notes(&host) {
        println!("{}: {note}", machine.name);
    }
    if issues.is_empty() {
        let _ = r::save_verified_record(&machine.name, &host, &readiness);
        println!("{}: ready. {}", machine.name, report.ready_summary());
        return Ok(());
    }
    for issue in &issues {
        println!("{}: {}", machine.name, report.message(issue, &host, &target.work_dir));
    }
    if let Some(kind) = report.install_kind() {
        let what = match kind {
            r::InstallKind::Install => "install a compatible CLI".to_string(),
            r::InstallKind::Update { from } => format!("update its shelbi {from}"),
        };
        println!("{}: run `shelbi machine setup {}` to {what}.", machine.name, machine.name);
    }
    Err(anyhow!("{}: not ready", machine.name))
}

// ---------------------------------------------------------------------------
// status

fn status(machines: &[Machine]) -> Result<()> {
    let hub = m::hub_version();
    println!("hub version: {hub}");
    println!();

    let mut rows: Vec<[String; 5]> = vec![[
        "MACHINE".into(),
        "REACHABLE".into(),
        "PATH".into(),
        "VERSION".into(),
        "COMPATIBLE".into(),
    ]];

    for machine in machines {
        rows.push(status_row(machine, &hub));
    }
    print_table(&rows);
    Ok(())
}

/// Resolve one machine's display row, probing it live. Persists a fresh record
/// on a reachable probe.
fn status_row(machine: &Machine, hub: &m::Version) -> [String; 5] {
    let name = machine.name.clone();

    if matches!(machine.kind, MachineKind::Local) {
        let path = std::env::current_exe()
            .ok()
            .and_then(|p| p.to_str().map(str::to_string))
            .unwrap_or_else(|| "(this shelbi)".into());
        return [name, "local".into(), path, hub.to_string(), "yes".into()];
    }

    if let Some(offline) = offline_cell(machine) {
        return unreachable_row(machine, &offline);
    }
    let exec = m::SshExec::new(machine.host(), machine.name.clone());
    match m::probe_machine(&exec, hub) {
        // It may have dropped while that ran.
        m::MachineProbe::Unreachable { .. } => {
            unreachable_row(machine, offline_cell(machine).as_deref().unwrap_or("unreachable"))
        }
        m::MachineProbe::AuthDenied { .. } => unreachable_row(machine, "auth-denied"),
        m::MachineProbe::HostKey { .. } => unreachable_row(machine, "host-key"),
        m::MachineProbe::Reachable(r) => {
            tailnet::note_answer(&ssh_host(machine));
            let eff = r.effective(hub);
            // Refresh the durable record for a resolved, present binary.
            if let Some(rec) = m::record_for(&eff, &ssh_host(machine)) {
                let _ = machine_state::save_machine_record(&machine.name, Some(rec));
            }
            let version = eff
                .version
                .map(|v| v.to_string())
                .unwrap_or_else(|| "-".into());
            let compatible = if eff.needs_install {
                "not installed".into()
            } else if eff.compatible {
                "yes".into()
            } else {
                "no".into()
            };
            [name, "yes".into(), eff.path, version, compatible]
        }
    }
}

/// REACHABLE for a machine Tailscale says is offline, which isn't probed.
fn offline_cell(machine: &Machine) -> Option<String> {
    let Some(MachineState::Offline(it)) = tailnet::host_state(&machine.host(), None) else { return None };
    Some(match it.last_seen {
        _ if it.expired => "offline (Tailscale key expired)".into(),
        Some(seen) => format!("offline ({})", tailnet::ago(seen, chrono::Utc::now())),
        None => "offline".into(),
    })
}

/// Row for an unreachable/auth-denied machine, falling back to the last
/// recorded resolution for context (never "missing").
fn unreachable_row(machine: &Machine, reach: &str) -> [String; 5] {
    let record = machine_state::load_machine_record(&machine.name).filter(|rec| rec.is_for_host(&ssh_host(machine)));
    match record {
        Some(rec) => [
            machine.name.clone(),
            reach.into(),
            format!("{} (last known)", rec.path),
            rec.version,
            if rec.compatible { "yes".into() } else { "no".into() },
        ],
        None => [
            machine.name.clone(),
            reach.into(),
            "-".into(),
            "-".into(),
            "-".into(),
        ],
    }
}

fn source_label(source: &str) -> &str {
    match source {
        SOURCE_PATH => "on PATH",
        SOURCE_SHELBI_BIN => "shelbi-managed",
        other => other,
    }
}

/// Minimal left-aligned column printer.
fn print_table(rows: &[[String; 5]]) {
    let mut widths = [0usize; 5];
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }
    for row in rows {
        let mut line = String::new();
        for (i, cell) in row.iter().enumerate() {
            if i + 1 == row.len() {
                line.push_str(cell);
            } else {
                line.push_str(&format!("{cell:<width$}  ", width = widths[i]));
            }
        }
        println!("{}", line.trim_end());
    }
}
