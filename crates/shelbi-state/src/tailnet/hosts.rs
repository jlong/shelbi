//! Which tailnet machine each host Shelbi connects to is.
//!
//! `ssh -G <host>` says where `ssh` would really connect, and Tailscale says
//! which of its machines has that address. The addresses decide, never a
//! look-alike name: if `mac2` resolves to a LAN address, SSH goes over the LAN
//! and Tailscale's opinion of its own `mac2` doesn't matter. Behind a jump host
//! or a proxy command there is no match either, since this machine doesn't
//! reach that one itself.
//!
//! **`ssh -G` runs any `Match exec` command in the user's SSH config**, as
//! every `ssh` does. So the answers are kept in the file, for every process,
//! and asked for again only when they could have changed ([`Routes`]). An
//! answer that doesn't come keeps the last one.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

use super::cli;
use super::status::{Node, Status};
use crate::expand_tilde_path;

/// How long `ssh -G`, or one name lookup, may take.
pub(super) const DEADLINE: Duration = Duration::from_secs(2);
/// How long an answer from `ssh -G` is kept, while nothing it depends on
/// changes.
const ASK_SSH_AGAIN: TimeDelta = TimeDelta::hours(1);
/// How long a name lookup is kept, and the wait after either one failed.
const LOOK_UP_AGAIN: TimeDelta = TimeDelta::minutes(10);
/// The recent remotes' file under the Shelbi home. `shelbi_app::launch` owns
/// it. Only its hosts are read here.
pub const RECENT_REMOTES_FILE: &str = "recent-remotes.json";

/// Every host Shelbi may connect to over SSH, by the exact string it gives
/// `ssh`: the machines of every registered project, and the recent remotes.
pub fn hosts_in_use() -> BTreeSet<String> {
    let projects = crate::hub_config::registered_projects().unwrap_or_default();
    let machines = projects.values().flat_map(|p| &p.machines).filter_map(|m| match m.host() {
        shelbi_core::Host::Ssh { host } => Some(host),
        shelbi_core::Host::Local => None,
    });
    machines.chain(recent_hosts()).filter(|host| !host.is_empty()).collect()
}

fn recent_hosts() -> Vec<String> {
    #[derive(Deserialize)]
    struct Entry {
        host: String,
    }
    #[derive(Default, Deserialize)]
    struct Recent {
        #[serde(default)]
        sessions: Vec<Entry>,
        #[serde(default)]
        machines: Vec<Entry>,
    }
    let read = || {
        let bytes = std::fs::read(crate::shelbi_home().ok()?.join(RECENT_REMOTES_FILE)).ok()?;
        serde_json::from_slice::<Recent>(&bytes).ok()
    };
    let recent = read().unwrap_or_default();
    recent.sessions.into_iter().chain(recent.machines).map(|e| e.host).collect()
}

/// How `ssh` reaches each host in use, whether or not that is a tailnet
/// machine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Routes {
    /// The tailnet they were worked out on. On another one nothing is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tailnet: Option<String>,
    /// What the user's SSH config looked like ([`config_stamp`]).
    #[serde(default)]
    ssh_config: String,
    #[serde(default)]
    pub(super) hosts: BTreeMap<String, Route>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Route {
    /// The address or name `ssh` connects to, lowercase. `None` behind a jump
    /// host or proxy command, and while `ssh -G` has never answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connects_to: Option<String>,
    /// When to run `ssh -G` again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ask_ssh_at: Option<DateTime<Utc>>,
    /// When to look the name up again. `None` when it never was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    look_up_at: Option<DateTime<Utc>>,
    /// The [`Node::id`] it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) peer: Option<String>,
    /// It was found under the machine's own MagicDNS name, so that name
    /// changing is what would break it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    by_own_name: bool,
}

/// What mapping asks outside this process. Tests answer it themselves.
pub(super) struct Ask<'a> {
    /// Where `ssh` connects for a host. `None` when it goes through another.
    pub ssh: &'a (dyn Fn(&str) -> Result<Option<String>, String> + Sync),
    pub lookup: &'a (dyn Fn(&str) -> Result<Vec<IpAddr>, String> + Sync),
}

impl Ask<'static> {
    pub(super) const REAL: Ask<'static> = Ask { ssh: &ask_ssh, lookup: &look_up };
}

impl Routes {
    /// Ask everything again at the next chance, such as after a sleep. Until
    /// there's an answer, what is known stays.
    pub(super) fn expire(&mut self) {
        for route in self.hosts.values_mut() {
            (route.ask_ssh_at, route.look_up_at) = (None, None);
        }
    }

    /// The routes of `hosts` on `status`'s tailnet. What these still know is
    /// kept, and the rest is asked: `ssh` about a host that is new or an hour
    /// old, or when the SSH config or the tailnet changed, and the resolver
    /// about a name every ten minutes. Blocks for two [`DEADLINE`]s at most,
    /// however many hosts there are.
    pub(super) fn refreshed(
        mut self,
        hosts: BTreeSet<String>,
        status: &Status,
        ssh_config: String,
        now: DateTime<Utc>,
        ask: &Ask,
    ) -> Routes {
        if self.tailnet != status.tailnet {
            self.hosts.clear();
        }
        if self.ssh_config != ssh_config {
            self.expire();
        }
        let mut routes: BTreeMap<String, Route> =
            hosts.into_iter().map(|host| (host.clone(), self.hosts.remove(&host).unwrap_or_default())).collect();

        let unasked = routes.iter().filter(|(_, r)| is_due(r.ask_ssh_at, now)).map(|(host, _)| host.clone());
        for (host, answer) in ask_each(unasked.collect(), ask.ssh) {
            let route = routes.get_mut(&host).expect("asked about these");
            match answer {
                Ok(connects_to) => {
                    let connects_to = connects_to.map(|name| name.trim_end_matches('.').to_ascii_lowercase());
                    if route.connects_to != connects_to {
                        // What was known is about another machine.
                        *route = Route { connects_to, ..Route::default() };
                    }
                    route.ask_ssh_at = Some(now + ASK_SSH_AGAIN);
                }
                Err(why) => {
                    tracing::debug!("where ssh connects for {host} isn't known: {why}");
                    route.ask_ssh_at = Some(now + LOOK_UP_AGAIN);
                }
            }
        }

        let mut names = BTreeSet::new();
        for route in routes.values_mut() {
            if !route.find_without_lookup(status) && is_due(route.look_up_at, now) {
                names.extend(route.connects_to.clone());
            }
        }
        let answers = ask_each(names, ask.lookup);
        for route in routes.values_mut() {
            let Some(name) = &route.connects_to else { continue };
            match answers.get(name) {
                Some(Ok(addresses)) => {
                    let node = status.peers.iter().find(|p| p.ips.iter().any(|ip| addresses.contains(ip)));
                    let peer = node.map(|n| n.id.clone());
                    // After a rename the old name can resolve for a while yet.
                    let still = route.by_own_name && route.peer == peer;
                    route.by_own_name = node.is_some_and(|n| still || own_name(n, name) == name);
                    route.peer = peer;
                }
                Some(Err(why)) => tracing::debug!("{name} doesn't resolve: {why}"),
                None => continue,
            }
            route.look_up_at = Some(now + LOOK_UP_AGAIN);
        }
        Routes { tailnet: status.tailnet.clone(), ssh_config, hosts: routes }
    }
}

impl Route {
    /// Match what needs no lookup: an address, a machine's full MagicDNS name,
    /// or nothing to match at all. `false` when the resolver has to say.
    fn find_without_lookup(&mut self, status: &Status) -> bool {
        let Some(name) = &self.connects_to else {
            self.peer = None;
            return true;
        };
        let address = name.parse::<IpAddr>().ok();
        let node = status.peers.iter().find(|p| match &address {
            Some(ip) => p.ips.contains(ip),
            None => p.dns_name == *name,
        });
        if node.is_some() || address.is_some() {
            self.peer = node.map(|n| n.id.clone());
            self.by_own_name = node.is_some() && address.is_none();
            return true;
        }
        false
    }

    /// The name to connect to now, when the machine was renamed since it was
    /// found: the short or the full one, as the old one was.
    pub(super) fn renamed_to(&self, node: &Node) -> Option<String> {
        let name = self.connects_to.as_deref().filter(|_| self.by_own_name)?;
        let current = own_name(node, name);
        (current != name && !current.is_empty()).then(|| current.to_string())
    }
}

/// `node`'s MagicDNS name, short or full as `like` is.
fn own_name<'a>(node: &'a Node, like: &str) -> &'a str {
    match like.contains('.') {
        true => &node.dns_name,
        false => node.name(),
    }
}

/// `at` has come. A time further off than any wait was set by another clock.
fn is_due(at: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    at.is_none_or(|at| at <= now || at > now + ASK_SSH_AGAIN)
}

/// Ask about every item at once, so one that hangs doesn't hold up the rest.
fn ask_each<T: Send>(items: BTreeSet<String>, ask: &(dyn Fn(&str) -> T + Sync)) -> BTreeMap<String, T> {
    std::thread::scope(|s| {
        let asked: Vec<_> = items.iter().map(|item| s.spawn(move || ask(item))).collect();
        let answers = asked.into_iter().map(|a| a.join().unwrap_or_else(|e| std::panic::resume_unwind(e)));
        items.iter().cloned().zip(answers).collect()
    })
}

// ---------------------------------------------------------------------------
// Asking

/// Where `ssh` would connect for `host`, from `ssh -G`. It opens no
/// connection.
fn ask_ssh(host: &str) -> Result<Option<String>, String> {
    let mut command = Command::new("ssh");
    if cli::confined_to().is_some() {
        // A test's own config, and never the user's with its `Match exec`.
        let config = config_path().filter(|p| p.is_file());
        command.arg("-F").arg(config.unwrap_or_else(|| "none".into()));
    }
    command.args(["-G", "--", host]);
    let printed = cli::output(command, DEADLINE, 1 << 20).map_err(|e| format!("ssh -G {e}"))?;
    read_route(&String::from_utf8_lossy(&printed)).ok_or_else(|| "ssh -G names no hostname".into())
}

/// The outer `None`: this isn't `ssh -G`'s output.
pub(super) fn read_route(printed: &str) -> Option<Option<String>> {
    let value = |key: &str| printed.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(' ')).map(str::trim);
    let hostname = value("hostname").filter(|name| !name.is_empty())?;
    let direct = ["proxyjump", "proxycommand"].iter().all(|key| value(key).is_none_or(|v| v == "none"));
    Some(direct.then(|| hostname.to_string()))
}

/// The system resolver's addresses for `name`. It can't be interrupted, so one
/// that hangs is left behind on its own thread.
fn look_up(name: &str) -> Result<Vec<IpAddr>, String> {
    let (tx, rx) = mpsc::channel();
    let asked = name.to_string();
    std::thread::spawn(move || {
        let found = (asked.as_str(), 0u16).to_socket_addrs();
        let _ = tx.send(found.map(|addrs| addrs.map(|a| a.ip()).collect()).map_err(|e| e.to_string()));
    });
    rx.recv_timeout(DEADLINE).unwrap_or_else(|_| Err(format!("no answer within {DEADLINE:?}")))
}

// ---------------------------------------------------------------------------
// The user's SSH config

/// The SSH config `ssh -G` reads: the user's, or in a test `ssh_config` in the
/// test's own home.
fn config_path() -> Option<PathBuf> {
    match cli::confined_to() {
        Some(home) => Some(home.join("ssh_config")),
        None => Some(expand_tilde_path(Path::new("~/.ssh/config"))),
    }
}

/// What the SSH config and every file it includes look like now. It changes
/// when any of them does, and when an `Include` pattern starts or stops
/// matching a file.
pub(super) fn config_stamp() -> String {
    let mut seen = BTreeMap::new();
    if let Some(path) = config_path() {
        stamp_config(path, &mut seen);
    }
    crate::gh_budget::token_key(&format!("{seen:?}"))
}

fn stamp_config(path: PathBuf, seen: &mut BTreeMap<PathBuf, Option<super::Stamp>>) {
    if seen.contains_key(&path) {
        return;
    }
    seen.insert(path.clone(), super::stamp(&path));
    let text = std::fs::read(&path).unwrap_or_default();
    for pattern in includes(&String::from_utf8_lossy(&text)) {
        // Relative ones are under ~/.ssh, wherever the including file is.
        let pattern = expand_tilde_path(Path::new(&pattern));
        for file in matching(&expand_tilde_path(Path::new("~/.ssh")).join(pattern)) {
            stamp_config(file, seen);
        }
    }
}

/// The patterns on a config's `Include` lines.
pub(super) fn includes(config: &str) -> Vec<String> {
    let mut patterns = Vec::new();
    for line in config.lines() {
        let line = line.trim();
        let end = line.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(line.len());
        if !line[..end].eq_ignore_ascii_case("include") {
            continue;
        }
        let rest = line[end..].trim_start().trim_start_matches('=');
        // Every other piece is inside double quotes.
        for (i, piece) in rest.split('"').enumerate() {
            match i % 2 {
                0 => patterns.extend(piece.split_whitespace().map(str::to_string)),
                _ => patterns.push(piece.to_string()),
            }
        }
    }
    patterns
}

/// The files a shell pattern matches, as `ssh` expands one.
fn matching(pattern: &Path) -> Vec<PathBuf> {
    use std::ffi::{CStr, CString, OsStr};
    use std::os::unix::ffi::OsStrExt;

    let Ok(pattern) = CString::new(pattern.as_os_str().as_bytes()) else {
        return Vec::new();
    };
    // SAFETY: `found` is plain data that `glob` fills in, and it's read and
    // freed only here. After a failure its count is zero.
    unsafe {
        let mut found: libc::glob_t = std::mem::zeroed();
        let mut files = Vec::new();
        if libc::glob(pattern.as_ptr(), 0, None, &mut found) == 0 {
            for i in 0..found.gl_pathc {
                let path = CStr::from_ptr(*found.gl_pathv.add(i));
                files.push(PathBuf::from(OsStr::from_bytes(path.to_bytes())));
            }
        }
        libc::globfree(&mut found);
        files
    }
}
