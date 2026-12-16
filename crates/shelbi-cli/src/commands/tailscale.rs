//! `shelbi tailscale`: how Shelbi uses Tailscale on this computer, the CLI's
//! side of Settings ▸ General ▸ Tailscale (`Plans/tailnet-machines.md`,
//! section 6). Both write `~/.shelbi/config.yaml` through
//! [`shelbi_state::update_user_config`], which keeps keys it doesn't know.
//!
//! `shelbi tailscale ssh` is in [`ssh`].
//!
//! It's left out of `shelbi --help` for everyone, so help never has to look
//! for Tailscale. With the setting off nothing here runs `tailscale`.

use std::collections::BTreeSet;
use std::fmt::Write;
use std::time::Duration;

use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use clap::Subcommand;

use shelbi_app::settings::tailscale::{Tailscale, NOT_FOUND, NOT_RUNNING, STATUS_LABEL, TAG_LABEL};
use shelbi_app::settings::tailscale_ssh::{read_machines, SSH_LABEL};
use shelbi_state::tailnet::{self, MachineState, Offline, PeerState, Refresh, TailnetFile};
use shelbi_state::TailscaleConfig;

mod ssh;

#[derive(Debug, Subcommand)]
pub enum TailscaleCmd {
    /// Use Tailscale for machine status, for every project on this computer.
    On,
    /// Don't use Tailscale. Shelbi never runs `tailscale` while this is off.
    Off,
    /// List machines with this tag first when you add one.
    Tag {
        /// Such as `tag:shelbi` (the default). `tag:` can be left out.
        tag: String,
    },
    /// Connect with Tailscale SSH: `shelbi tailscale ssh on` for every machine
    /// that offers it, or `shelbi tailscale ssh devbox on` for one.
    ///
    /// Turning it on for a machine that doesn't offer it runs `tailscale set
    /// --ssh` there, so it asks first. `--yes` agrees to that without being
    /// asked, and is needed without a terminal. `auto` has the machine
    /// follow the setting for all of them. Off means that Shelbi doesn't rely
    /// on it.
    Ssh {
        /// `on` or `off`. For one machine, its name and then `on`, `off` or
        /// `auto`.
        #[arg(required = true, num_args = 1..=2, value_name = "MACHINE> <ON|OFF|AUTO")]
        what: Vec<String>,
    },
}

/// `yes` is the flag itself. The environment can't agree to a change at a
/// machine.
pub fn run(cmd: Option<TailscaleCmd>, yes: bool) -> Result<()> {
    if let Some(TailscaleCmd::Ssh { what }) = &cmd {
        if !ssh::run(what, yes)? {
            return Ok(());
        }
    } else if let Some(cmd) = cmd {
        // Checked before anything is written.
        let tag = match &cmd {
            TailscaleCmd::Tag { tag } => Some(shelbi_state::parse_tailscale_tag(tag).map_err(|e| anyhow!(e))?),
            TailscaleCmd::On | TailscaleCmd::Off | TailscaleCmd::Ssh { .. } => None,
        };
        shelbi_state::update_user_config(|c| match (&cmd, &tag) {
            (TailscaleCmd::On, _) => c.tailscale.set_enabled(true),
            (TailscaleCmd::Off, _) => c.tailscale.set_enabled(false),
            (TailscaleCmd::Tag { .. }, tag) => c.tailscale.set_tag(tag.as_deref().unwrap_or_default()),
            (TailscaleCmd::Ssh { .. }, _) => {}
        })?;
        shelbi_orchestrator::tailscale_ssh::settle_without_daemon();
    }
    let settings = shelbi_state::load_user_config()?.tailscale;
    let hosts = tailnet::hosts_in_use();
    let mut refresh = tailnet::refresh_if_older_than(tailnet::POLL)?;
    if let Refresh::Recent(file) = &refresh {
        // A machine added since then isn't in it.
        if Tailscale::from(file) == Tailscale::Running && !hosts.iter().all(|host| file.looked_for(host)) {
            refresh = tailnet::refresh_if_older_than(Duration::ZERO)?;
        }
    }
    print!("{}", report(&settings, &refresh, &hosts, tailnet::find_cli().is_some(), Utc::now()));
    Ok(())
}

/// What was found, each setting, and the tailnet's machines.
fn report(
    settings: &TailscaleConfig,
    refresh: &Refresh,
    hosts: &BTreeSet<String>,
    found: bool,
    now: DateTime<Utc>,
) -> String {
    let file = match refresh {
        Refresh::Recent(file) | Refresh::Ran(file) => Some(file),
        Refresh::Off | Refresh::NotFound => None,
    };
    let running = file.filter(|f| Tailscale::from(*f) == Tailscale::Running);
    let status = match (found, file, running) {
        (false, ..) => NOT_FOUND,
        (true, None, _) => "Tailscale is off in Shelbi · machine status uses SSH",
        (true, Some(_), None) => NOT_RUNNING,
        (true, Some(_), Some(_)) => "Tailscale is running",
    };
    let on = if settings.enabled() { "on" } else { "off" };
    let ssh = if settings.ssh() { "on" } else { "off" };
    let mut out = format!("{status}\n\n{STATUS_LABEL}: {on}\n{SSH_LABEL}: {ssh}\n{TAG_LABEL}: {}\n", settings.tag());
    if let Some(file) = running {
        machines(&mut out, file, hosts, settings.tag(), now);
        section(&mut out, "Tailscale SSH", ssh::rows(&read_machines(file, &ssh::busy)));
    }
    out
}

/// Each machine Shelbi connects to, then the tailnet's others it could use,
/// tagged ones first.
fn machines(out: &mut String, file: &TailnetFile, hosts: &BTreeSet<String>, tag: &str, now: DateTime<Utc>) {
    let state = |says, offline: Offline| match says {
        PeerState::Online => "online".to_string(),
        PeerState::Offline => offline.short(now),
        PeerState::Unknown => "unknown".to_string(),
    };
    let mine = hosts.iter().map(|host| {
        let known = file.hosts.get(host);
        let says = match (tailnet::machine_state(Some(file), host, None, now), known) {
            (MachineState::Reachable, _) => "reachable".to_string(),
            (MachineState::Offline(offline), _) => offline.short(now),
            (_, Some(known)) => state(known.tailscale, Offline { last_seen: known.last_seen, expired: known.expired }),
            (_, None) => "not on your tailnet".to_string(),
        };
        (host.clone(), says)
    });
    section(out, "Machines you connect to", mine.collect());

    let other = |peer: &&tailnet::Peer| !file.hosts.values().any(|h| h.peer == peer.id);
    let tagged = |peer: &&tailnet::Peer| peer.tags.iter().any(|t| t == tag);
    let (first, rest): (Vec<_>, Vec<_>) = file.peers.iter().filter(other).partition(tagged);
    let row = |peer: &tailnet::Peer, after: &str| {
        let says = state(peer.tailscale, Offline { last_seen: peer.last_seen, expired: false });
        (peer.name.clone(), format!("{says}{after}"))
    };
    let mark = format!(" · {tag}");
    let others = first.into_iter().map(|p| row(p, &mark)).chain(rest.into_iter().map(|p| row(p, "")));
    section(out, "Also on your tailnet", others.collect());
}

fn section(out: &mut String, title: &str, rows: Vec<(String, String)>) {
    let Some(width) = rows.iter().map(|(name, _)| name.chars().count()).max() else {
        return;
    };
    let _ = writeln!(out, "\n{title}:");
    for (name, state) in rows {
        let _ = writeln!(out, "  {name:width$}  {state}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_lists_the_machines_in_use_then_the_tailnets_others() {
        let now: DateTime<Utc> = "2026-12-15T15:00:00Z".parse().unwrap();
        let peer = |id: &str, name: &str, state: &str, tags: &str| {
            format!(r#"{{"id":"{id}","name":"{name}","dns_name":"{name}.t.ts.net","tailscale":"{state}","last_seen":"2026-12-15T13:00:00Z","tags":[{tags}]}}"#)
        };
        let peers = [
            peer("n1", "devbox", "online", ""),
            peer("n2", "mac2", "online", ""),
            peer("n3", "mini", "offline", r#""tag:shelbi""#),
        ];
        let file: TailnetFile = serde_json::from_str(&format!(
            r#"{{"version":1,"checked_at":"{}","every_secs":20,"backend":"running","peers":[{}],
                "hosts":{{"me@devbox":{{"peer":"n1","tailscale":"offline","last_seen":"2026-12-15T12:00:00Z"}}}}}}"#,
            now.to_rfc3339(),
            peers.join(",")
        ))
        .unwrap();
        let hosts = ["gpu.lan", "me@devbox"].map(String::from).into();
        let mut out = String::new();
        machines(&mut out, &file, &hosts, "tag:shelbi", now);
        assert_eq!(
            out,
            "\nMachines you connect to:\n  gpu.lan    not on your tailnet\n  me@devbox  offline · last seen 3h ago\n\
             \nAlso on your tailnet:\n  mini  offline · last seen 2h ago · tag:shelbi\n  mac2  online\n"
        );
    }
}
