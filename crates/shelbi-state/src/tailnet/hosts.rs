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
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

use super::status::{Node, Status};
use super::{cli, TailnetFile};
use crate::expand_tilde_path;

/// How long `ssh -G`, or one name lookup, may take.
pub(super) const DEADLINE: Duration = Duration::from_secs(2);
/// How long an answer from `ssh -G` is kept, while nothing it depends on
/// changes.
const ASK_SSH_AGAIN: TimeDelta = TimeDelta::hours(1);
/// How long a name lookup is kept, and the wait after either one failed.
const LOOK_UP_AGAIN: TimeDelta = TimeDelta::minutes(10);
/// How many questions of a kind are asked at once. The picker can have a few
/// hundred, and each one to `ssh` is a process.
const AT_ONCE: usize = 32;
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
    pub(super) tailnet: Option<String>,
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) own_server: bool,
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

/// Where `ssh` connects for a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Destination {
    pub name: String,
    /// The user's config gives it a port or a host key name of its own, so
    /// what answers there isn't Tailscale's SSH server.
    pub own_server: bool,
}

/// What mapping asks outside this process. Tests answer it themselves.
pub(super) struct Ask<'a> {
    /// Where `ssh` connects for a host. `None` when it goes through another.
    pub ssh: &'a (dyn Fn(&str) -> Result<Option<Destination>, String> + Sync),
    pub lookup: &'a (dyn Fn(&str) -> Result<Vec<IpAddr>, String> + Sync),
    /// Whether a name has to resolve now to count, a machine's own full
    /// MagicDNS name included. So it is for a host the picker would fill in.
    /// One in use keeps its machine when the resolver doesn't answer.
    pub must_resolve: bool,
}

impl Ask<'static> {
    pub(super) const REAL: Ask<'static> = Ask { ssh: &ask_ssh, lookup: &look_up, must_resolve: false };
    pub(super) const FOR_PICKER: Ask<'static> = Ask { must_resolve: true, ..Ask::REAL };
}

/// Which of `file`'s machines each of `hosts` is, by [`super::Peer::id`], and
/// what was asked to know it. A host in use is already in the file, so only
/// the others are asked about. Blocks like [`Routes::refreshed`].
pub(super) fn peers_of(
    file: &TailnetFile,
    hosts: BTreeSet<String>,
    ssh_config: String,
    now: DateTime<Utc>,
    ask: &Ask,
) -> (BTreeMap<String, String>, Routes) {
    let peers = file.peers.iter().map(|p| Node {
        id: p.id.clone(),
        dns_name: p.dns_name.clone(),
        ips: p.ips.clone(),
        ..Node::default()
    });
    let status = Status {
        backend: file.backend,
        tailnet: file.tailnet.clone(),
        me: None,
        allows_ssh: false,
        peers: peers.collect(),
        logins: BTreeMap::new(),
    };
    let (in_use, others): (BTreeSet<_>, _) = hosts.into_iter().partition(|h| file.routes.hosts.contains_key(h));
    let asked = file.asked.clone().refreshed(others, &status, ssh_config, now, ask);
    let in_use = in_use.into_iter().filter_map(|h| Some((file.hosts.get(&h)?.peer.clone(), h)));
    let others = asked.hosts.iter().filter_map(|(h, r)| Some((r.peer.clone()?, h.clone())));
    (in_use.chain(others).map(|(peer, host)| (host, peer)).collect(), asked)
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
    /// about a name every ten minutes. Blocks for two [`DEADLINE`]s at most, or
    /// four when there are more than [`AT_ONCE`] hosts.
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
                Ok(destination) => {
                    let own_server = destination.as_ref().is_some_and(|d| d.own_server);
                    let connects_to = destination.map(|d| d.name.trim_end_matches('.').to_ascii_lowercase());
                    if route.connects_to != connects_to {
                        // What was known is about another machine.
                        *route = Route { connects_to, ..Route::default() };
                    }
                    (route.own_server, route.ask_ssh_at) = (own_server, Some(now + ASK_SSH_AGAIN));
                }
                Err(why) => {
                    tracing::debug!("where ssh connects for {host} isn't known: {why}");
                    route.ask_ssh_at = Some(now + LOOK_UP_AGAIN);
                }
            }
        }

        let mut names = BTreeSet::new();
        for route in routes.values_mut() {
            if !route.find_without_lookup(status, ask.must_resolve) && is_due(route.look_up_at, now) {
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
                Some(Err(why)) => {
                    tracing::debug!("{name} doesn't resolve: {why}");
                    if ask.must_resolve {
                        route.peer = None;
                    }
                }
                None => continue,
            }
            route.look_up_at = Some(now + LOOK_UP_AGAIN);
        }
        Routes { tailnet: status.tailnet.clone(), ssh_config, hosts: routes }
    }
}

impl Route {
    /// Match what needs no lookup: an address, a machine's full MagicDNS name,
    /// or nothing to match at all. `false` when the resolver has to say, as it
    /// does about every name that `must_resolve`.
    fn find_without_lookup(&mut self, status: &Status, must_resolve: bool) -> bool {
        let Some(name) = &self.connects_to else {
            self.peer = None;
            return true;
        };
        let address = name.parse::<IpAddr>().ok();
        let node = status.peers.iter().find(|p| match &address {
            Some(ip) => p.ips.contains(ip),
            None => !must_resolve && p.dns_name == *name,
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

/// Ask about the items, [`AT_ONCE`] at a time so one that hangs doesn't hold up
/// the rest. What hasn't been asked after a [`DEADLINE`] isn't.
fn ask_each<T: Send>(
    items: BTreeSet<String>,
    ask: &(dyn Fn(&str) -> Result<T, String> + Sync),
) -> BTreeMap<String, Result<T, String>> {
    let started = Instant::now();
    let workers = items.len().min(AT_ONCE);
    let (items, answers) = (Mutex::new(items.into_iter()), Mutex::new(BTreeMap::new()));
    let work = || loop {
        let next = items.lock().unwrap_or_else(|e| e.into_inner()).next();
        let Some(item) = next else { return };
        let answer = match started.elapsed() < DEADLINE {
            true => ask(&item),
            false => Err("too many others were slow to answer".into()),
        };
        answers.lock().unwrap_or_else(|e| e.into_inner()).insert(item, answer);
    };
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(work);
        }
    });
    answers.into_inner().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------
// Asking

/// Where `ssh` would connect for `host`, from `ssh -G`. It opens no
/// connection.
fn ask_ssh(host: &str) -> Result<Option<Destination>, String> {
    let mut command = shelbi_core::platform::command("ssh");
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
pub(super) fn read_route(printed: &str) -> Option<Option<Destination>> {
    let value = |key: &str| printed.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(' ')).map(str::trim);
    let hostname = value("hostname").filter(|name| !name.is_empty())?;
    let direct = ["proxyjump", "proxycommand"].iter().all(|key| value(key).is_none_or(|v| v == "none"));
    let own_server = value("port").is_some_and(|port| port != "22") || value("hostkeyalias").is_some();
    Some(direct.then(|| Destination { name: hostname.to_string(), own_server }))
}

/// The system resolver's addresses for `name`. It can't be interrupted, so one
/// that hangs is left behind on its own thread.
pub(super) fn look_up(name: &str) -> Result<Vec<IpAddr>, String> {
    if let Some(home) = cli::confined_to() {
        // A test's own names, one `name address` a line, and never the network's.
        let names = std::fs::read_to_string(home.join("names")).unwrap_or_default();
        let found = names.lines().filter_map(|l| l.split_once(' ')).find(|(n, _)| *n == name);
        return found.and_then(|(_, ip)| Some(vec![ip.parse().ok()?])).ok_or_else(|| "no such name".into());
    }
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
    crate::gh_budget::token_key(&format!("{:?}", Config::read().files))
}

/// The hosts the user's SSH config names, files it includes too, in its order:
/// every name on a `Host` line that isn't a pattern.
pub fn ssh_aliases() -> Vec<String> {
    Config::read().aliases
}

/// The user's SSH config, with every file it includes.
#[derive(Default)]
struct Config {
    files: BTreeMap<PathBuf, Option<super::Stamp>>,
    aliases: Vec<String>,
}

impl Config {
    fn read() -> Config {
        let mut config = Config::default();
        if let Some(path) = config_path() {
            config.add(path);
        }
        config
    }

    fn add(&mut self, path: PathBuf) {
        if self.files.contains_key(&path) {
            return;
        }
        self.files.insert(path.clone(), super::stamp(&path));
        let text = std::fs::read(&path).unwrap_or_default();
        for (keyword, arguments) in directives(&String::from_utf8_lossy(&text)) {
            match keyword.as_str() {
                "include" => {
                    for pattern in arguments {
                        // Relative ones are under ~/.ssh, wherever the including file is.
                        let pattern = expand_tilde_path(Path::new(&pattern));
                        for file in matching(&expand_tilde_path(Path::new("~/.ssh")).join(pattern)) {
                            self.add(file);
                        }
                    }
                }
                "host" => {
                    for name in arguments {
                        if !name.contains(['*', '?', '!']) && !self.aliases.contains(&name) {
                            self.aliases.push(name);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// A config's lines, each as its keyword in lowercase and its arguments.
pub(super) fn directives(config: &str) -> Vec<(String, Vec<String>)> {
    let line = |line: &str| {
        let line = line.trim();
        let end = line.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(line.len());
        let rest = line[end..].trim_start().trim_start_matches('=');
        let mut arguments = Vec::new();
        // Every other piece is inside double quotes.
        for (i, piece) in rest.split('"').enumerate() {
            if i % 2 == 1 {
                arguments.push(piece.to_string());
                continue;
            }
            for word in piece.split_whitespace() {
                // The rest of the line is a comment.
                if word.starts_with('#') {
                    return (line[..end].to_ascii_lowercase(), arguments);
                }
                arguments.push(word.to_string());
            }
        }
        (line[..end].to_ascii_lowercase(), arguments)
    };
    config.lines().map(line).filter(|(keyword, _)| !keyword.is_empty() && !keyword.starts_with('#')).collect()
}

/// The files a shell pattern matches, as `ssh` expands one.
#[cfg(unix)]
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

/// The files a pattern matches, `*` and `?` in its last part only (Windows
/// has no `glob`). SSH isn't run from a Windows hub, but the machine screens
/// still read the config.
#[cfg(windows)]
pub(super) fn matching(pattern: &Path) -> Vec<PathBuf> {
    let Some(name) = pattern.file_name().and_then(|n| n.to_str()) else {
        return Vec::new();
    };
    if !name.contains(['*', '?']) {
        return if pattern.is_file() { vec![pattern.to_path_buf()] } else { Vec::new() };
    }
    let Some(dir) = pattern.parent() else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| wildcard(name.as_bytes(), n.as_bytes())))
        .map(|e| e.path())
        .collect();
    files.sort();
    files
}

#[cfg(windows)]
fn wildcard(pattern: &[u8], name: &[u8]) -> bool {
    match (pattern.first(), name.first()) {
        (None, None) => true,
        (Some(b'*'), _) => wildcard(&pattern[1..], name) || (!name.is_empty() && wildcard(pattern, &name[1..])),
        (Some(b'?'), Some(_)) => wildcard(&pattern[1..], &name[1..]),
        (Some(p), Some(n)) if p.eq_ignore_ascii_case(n) => wildcard(&pattern[1..], &name[1..]),
        _ => false,
    }
}
