//! Mapping a host to a machine on the tailnet.

use std::collections::BTreeSet;

use super::super::hosts::{includes, read_route, Ask};
use super::*;

/// What `ssh -G` and the resolver say, and every question they were asked.
#[derive(Default)]
struct World {
    /// Where ssh connects, when that isn't the host itself. `None` is a jump.
    ssh: BTreeMap<&'static str, Option<&'static str>>,
    names: BTreeMap<&'static str, &'static str>,
    ssh_hangs: bool,
    asked: Mutex<Vec<String>>,
}

impl World {
    /// The setup in plan section 2, with the fixtures' addresses.
    fn plan() -> World {
        World {
            ssh: BTreeMap::from([
                ("devbox", Some("100.64.0.3")),
                ("jlong@devbox", Some("100.64.0.3")),
                ("github.com", Some("ssh.github.com")),
                ("inside", None),
            ]),
            names: BTreeMap::from([("mac2", "100.64.0.2"), ("ohmacky", "100.64.0.4"), ("ssh.github.com", "192.0.2.7")]),
            ..World::default()
        }
    }

    /// The next routes for `hosts`, and what was asked to get them.
    fn map(&self, before: &Routes, hosts: &[&str], status: &Status, now: DateTime<Utc>) -> (Routes, Vec<String>) {
        self.map_with_config(before, hosts, status, now, "config")
    }

    fn map_with_config(
        &self,
        before: &Routes,
        hosts: &[&str],
        status: &Status,
        now: DateTime<Utc>,
        config: &str,
    ) -> (Routes, Vec<String>) {
        let ssh = |host: &str| {
            self.asked.lock().unwrap().push(format!("ssh {host}"));
            if self.ssh_hangs {
                return Err("hung".to_string());
            }
            let to = self.ssh.get(host).copied().unwrap_or(Some(host.rsplit('@').next().unwrap()));
            Ok(to.map(str::to_string))
        };
        let lookup = |name: &str| {
            self.asked.lock().unwrap().push(format!("dns {name}"));
            let ip = self.names.get(name).ok_or("no such name")?;
            Ok(vec![ip.parse().unwrap()])
        };
        let hosts: BTreeSet<String> = hosts.iter().map(|h| h.to_string()).collect();
        let ask = Ask { ssh: &ssh, lookup: &lookup };
        let routes = before.clone().refreshed(hosts, status, config.into(), now, &ask);
        let mut asked = std::mem::take(&mut *self.asked.lock().unwrap());
        asked.sort();
        (routes, asked)
    }
}

/// The peer a host was found to be, by id.
fn peer<'a>(routes: &'a Routes, host: &str) -> Option<&'a str> {
    routes.hosts[host].peer.as_deref()
}

#[test]
fn hosts_map_as_in_the_plan() {
    let table = [
        ("mac2", Some("nMac2")),
        ("devbox", Some("nDevbox")),
        ("jlong@devbox", Some("nDevbox")),
        ("ohmacky", Some("nOhmacky")),
        ("100.64.0.3", Some("nDevbox")),
        ("mac2.tail0000.ts.net", Some("nMac2")),
        ("Mac2.TAIL0000.ts.net.", Some("nMac2")),
        ("192.168.1.20", None),
        ("github.com", None),
        ("no-such-host", None),
    ];
    let hosts = table.map(|(host, _)| host);
    let (routes, asked) = World::plan().map(&Routes::default(), &hosts, &status("running"), at("15:00:00"));
    for (host, expected) in table {
        assert_eq!(peer(&routes, host), expected, "{host}");
    }
    let looked_up: Vec<_> = asked.iter().filter_map(|a| a.strip_prefix("dns ")).collect();
    assert_eq!(looked_up, ["mac2", "no-such-host", "ohmacky", "ssh.github.com"], "only what an address doesn't settle");

    let file = TailnetFile::after(None, &status("running"), routes, at("15:00:00"), Duration::ZERO);
    let mapped: Vec<_> = file.hosts.keys().collect();
    assert_eq!(
        mapped,
        ["100.64.0.3", "Mac2.TAIL0000.ts.net.", "devbox", "jlong@devbox", "mac2", "mac2.tail0000.ts.net", "ohmacky"],
        "the rest have no status"
    );
    assert_eq!(file.hosts["ohmacky"].tailscale, PeerState::Offline);
}

#[test]
fn a_jump_host_is_never_mapped() {
    let (routes, asked) = World::plan().map(&Routes::default(), &["inside"], &status("running"), at("15:00:00"));
    assert_eq!((peer(&routes, "inside"), asked), (None, vec!["ssh inside".to_string()]));

    assert_eq!(read_route("user jlong\nhostname mac2\nport 22\n"), Some(Some("mac2".into())));
    for proxy in ["proxyjump devbox", "proxycommand nc %h %p"] {
        assert_eq!(read_route(&format!("hostname mac2\nproxyusefdpass no\n{proxy}\n")), Some(None));
    }
    assert_eq!(read_route("usage: ssh [-46AaCf]\n"), None);
}

#[test]
fn a_lan_address_is_not_a_peer() {
    let mut world = World::plan();
    world.names.insert("mac2", "192.168.1.20");
    let (routes, _) = world.map(&Routes::default(), &["mac2"], &status("running"), at("15:00:00"));
    assert_eq!(peer(&routes, "mac2"), None, "though the tailnet has a mac2");
}

#[test]
fn hostname_is_never_matched() {
    // `localhost` is the phone's `HostName`.
    let mut world = World::plan();
    world.names.insert("localhost", "127.0.0.1");
    let hosts = ["localhost", "Someone’s MacBook Air (2)"];
    let (routes, _) = world.map(&Routes::default(), &hosts, &status("running"), at("15:00:00"));
    assert!(hosts.iter().all(|host| peer(&routes, host).is_none()));
}

#[test]
fn two_aliases_share_one_peer() {
    let hosts = ["devbox", "100.64.0.3"];
    let (routes, _) = World::plan().map(&Routes::default(), &hosts, &status("running"), at("15:00:00"));
    let file = TailnetFile::after(None, &status("running"), routes, at("15:00:00"), Duration::ZERO);
    for host in hosts {
        assert_eq!((file.hosts[host].peer.as_str(), file.hosts[host].tailscale), ("nDevbox", PeerState::Online));
    }
}

#[test]
fn nothing_is_asked_before_its_time() {
    let world = World::plan();
    let running = status("running");
    let hosts = ["mac2", "devbox"];
    let (mut routes, asked) = world.map(&Routes::default(), &hosts, &running, at("15:00:00"));
    assert_eq!(asked, ["dns mac2", "ssh devbox", "ssh mac2"]);
    let mut asked_at = |time: &str, hosts: &[&str]| {
        let (next, asked) = world.map(&routes, hosts, &running, at(time));
        routes = next;
        asked
    };
    assert!(asked_at("15:00:20", &hosts).is_empty());
    assert!(asked_at("15:09:59", &hosts).is_empty());
    assert_eq!(asked_at("15:10:00", &hosts), ["dns mac2"], "a name, every ten minutes");
    assert_eq!(asked_at("15:10:20", &["mac2", "devbox", "ohmacky"]), ["dns ohmacky", "ssh ohmacky"], "a new host alone");
    assert!(asked_at("15:15:00", &hosts).is_empty(), "and it's dropped when nothing uses it");
    assert_eq!(asked_at("16:00:00", &hosts), ["dns mac2", "ssh devbox", "ssh mac2"], "everything, every hour");
    assert_eq!(asked_at("12:00:00", &hosts), ["dns mac2", "ssh devbox", "ssh mac2"], "the clock was set back");

    let (_, asked) = world.map_with_config(&routes, &hosts, &running, at("12:00:20"), "edited");
    assert_eq!(asked, ["dns mac2", "ssh devbox", "ssh mac2"], "the SSH config changed");
    routes.expire();
    let (_, asked) = world.map(&routes, &hosts, &running, at("12:00:20"));
    assert_eq!(asked.len(), 3, "after a sleep");
}

#[test]
fn no_answer_keeps_the_last_one() {
    let mut world = World::plan();
    let running = status("running");
    let hosts = ["mac2", "devbox", "new"];
    let (routes, _) = world.map(&Routes::default(), &hosts[..2], &running, at("15:00:00"));
    world.ssh_hangs = true;
    world.names.clear();
    let (routes, asked) = world.map(&routes, &hosts, &running, at("16:00:00"));
    assert_eq!(asked.len(), 4);
    let found = hosts.map(|host| peer(&routes, host));
    assert_eq!(found, [Some("nMac2"), Some("nDevbox"), None]);
    let (routes, asked) = world.map(&routes, &hosts, &running, at("16:09:00"));
    assert!(asked.is_empty(), "a failure waits too: {asked:?}");

    // An answer that says it's elsewhere now is believed, resolved or not.
    (world.ssh_hangs, world.ssh) = (false, BTreeMap::from([("mac2", Some("elsewhere"))]));
    let (routes, _) = world.map(&routes, &hosts, &running, at("16:10:00"));
    assert_eq!(peer(&routes, "mac2"), None);
}

#[test]
fn switching_tailnets_remaps_every_host() {
    let world = World::plan();
    let hosts = ["mac2", "devbox"];
    let (routes, _) = world.map(&Routes::default(), &hosts, &status("running"), at("15:00:00"));
    let before = TailnetFile::after(None, &status("running"), routes.clone(), at("15:00:00"), Duration::ZERO);
    assert_eq!(before.hosts.len(), 2);

    let other = status("other_tailnet");
    let (routes, asked) = world.map(&routes, &hosts, &other, at("15:00:20"));
    assert_eq!(asked, ["dns mac2", "ssh devbox", "ssh mac2"]);
    let file = TailnetFile::after(Some(&before), &other, routes.clone(), at("15:00:20"), Duration::ZERO);
    assert!(file.hosts.is_empty());
    for host in hosts {
        assert_eq!(machine_state(Some(&file), host, None, at("15:00:21")), MachineState::Unknown);
    }
    // And back, with no name resolving: nothing is left over to keep.
    let (routes, _) = World::default().map(&routes, &["mac2"], &status("running"), at("15:00:40"));
    assert_eq!(peer(&routes, "mac2"), None);
}

#[test]
fn a_renamed_peer_is_named_in_the_error() {
    let mut world = World::plan();
    let hosts = ["mac2", "mac2.tail0000.ts.net", "100.64.0.2"];
    let (routes, _) = world.map(&Routes::default(), &hosts, &status("running"), at("15:00:00"));
    let file = TailnetFile::after(None, &status("running"), routes.clone(), at("15:00:00"), Duration::ZERO);
    assert!(file.hosts.values().all(|h| h.renamed_to.is_none()));

    let renamed = status("renamed");
    let failure = || Some(Failure { part: FailedPart::Ssh, line: Some("Could not resolve hostname mac2".into()) });
    let says = |routes: &Routes, host: &str| {
        let file = TailnetFile::after(None, &renamed, routes.clone(), at("15:00:20"), Duration::ZERO);
        match machine_state(Some(&file), host, failure(), at("15:00:21")) {
            MachineState::Unreachable(it) => it.sentence("mac2").unwrap(),
            other => panic!("{other:?}"),
        }
    };
    // The old name resolves for a while, and then no more.
    let (routes, _) = world.map(&routes, &hosts, &renamed, at("15:10:00"));
    world.names.clear();
    let (routes, _) = world.map(&routes, &hosts, &renamed, at("15:20:00"));
    assert_eq!(
        says(&routes, "mac2"),
        "mac2 is now called studio on your tailnet. Change its SSH host to studio."
    );
    assert_eq!(
        says(&routes, "mac2.tail0000.ts.net"),
        "mac2 is now called studio on your tailnet. Change its SSH host to studio.tail0000.ts.net."
    );
    assert_eq!(
        says(&routes, "100.64.0.2"),
        "mac2 is online, but SSH didn't connect: Could not resolve hostname mac2",
        "an address keeps working"
    );
}

#[test]
fn the_hosts_in_use_are_every_projects_and_the_recent_ones() {
    let home = Home::empty();
    assert!(hosts_in_use().is_empty());
    let projects = crate::projects_dir().unwrap();
    std::fs::create_dir_all(&projects).unwrap();
    let project = |name: &str, machines: &str| {
        let yaml = format!(
            "name: {name}\nrepo: /tmp/{name}\nmachines:\n  - {{ name: hub, kind: local, work_dir: /tmp }}\n{machines}\
             orchestrator: {{ runner: claude }}\nagent_runners:\n  claude: {{ command: claude, flags: [] }}\n"
        );
        std::fs::write(projects.join(format!("{name}.yaml")), yaml).unwrap();
    };
    project("one", "  - { name: box, kind: ssh, host: jlong@devbox, work_dir: /tmp }\n");
    let two = "  - { name: mac2, kind: ssh, work_dir: /tmp }\n  - { name: b, kind: ssh, host: jlong@devbox, work_dir: /tmp }\n";
    project("two", two);
    std::fs::write(projects.join("broken.yaml"), "machines: [").unwrap();
    let recent = r#"{ "sessions": [{ "host": "ohmacky", "path": "~/x", "name": "x" }],
                      "machines": [{ "host": "devbox" }], "later": 1 }"#;
    std::fs::write(home.dir.join(RECENT_REMOTES_FILE), recent).unwrap();
    assert_eq!(Vec::from_iter(hosts_in_use()), ["devbox", "jlong@devbox", "mac2", "ohmacky"]);
}

// --- With the real `ssh -G` -------------------------------------------------

impl Home {
    /// The SSH config `ssh -G` reads in this home. Every reading of it runs a
    /// `Match exec` that adds a line to `execs`, and then does `then`.
    fn ssh_config(&self, then: &str) {
        let dir = self.dir.display();
        let config = format!(
            "Include {dir}/included/*\nMatch exec \"echo x >> {dir}/execs; {then}\"\n  User someone\n\
             Host box\n  HostName 100.64.0.3\nHost inside\n  HostName 100.64.0.2\n  ProxyJump box\n"
        );
        std::fs::write(self.dir.join("ssh_config"), config).unwrap();
    }

    fn execs(&self) -> usize {
        self.lines("execs")
    }
}

fn refreshed() -> TailnetFile {
    ran(refresh_if_older_than(Duration::ZERO).unwrap())
}

#[test]
fn match_exec_runs_once_per_remap() {
    let home = Home::with("running");
    home.ssh_config("true");
    home.uses(&["box", "inside"]);
    let file = refreshed();
    assert_eq!(file.hosts.keys().collect::<Vec<_>>(), ["box"], "and not the one behind it");
    assert_eq!(file.hosts["box"].peer, "nDevbox");
    assert_eq!(home.execs(), 2, "once for each host");
    for _ in 0..5 {
        refreshed();
    }
    assert_eq!(home.execs(), 2);

    home.uses(&["box", "inside", "100.64.0.4"]);
    refreshed();
    assert_eq!(home.execs(), 3, "only the new host");

    // A file the config includes appears.
    std::fs::create_dir_all(home.dir.join("included")).unwrap();
    std::fs::write(home.dir.join("included/more"), "Host other\n  HostName 100.64.0.4\n").unwrap();
    home.uses(&["box", "other"]);
    assert_eq!(refreshed().hosts["other"].peer, "nOhmacky");
    assert_eq!(home.execs(), 5);
    refreshed();
    assert_eq!(home.execs(), 5);

    home.prints(&fixture("other_tailnet"));
    assert!(refreshed().hosts.is_empty());
    assert_eq!(home.execs(), 7);

    // Nobody to map them to.
    home.prints(&fixture("stopped"));
    ran(refresh_after_wake().unwrap());
    home.script("exit 1");
    ran(refresh_after_wake().unwrap());
    assert_eq!(home.execs(), 7);
    home.prints(&fixture("other_tailnet"));
    refreshed();
    assert_eq!(home.execs(), 9, "the wake is made up for once Tailscale is back");
}

#[test]
fn a_hung_match_exec_keeps_the_mapping() {
    let home = Home::with("running");
    home.ssh_config("true");
    home.uses(&["box", "100.64.0.4"]);
    let before = refreshed();
    assert_eq!(before.hosts.len(), 2);

    home.ssh_config("sleep 60");
    let started = Instant::now();
    let after = refreshed();
    assert!(started.elapsed() < Duration::from_secs(10), "took {:?}", started.elapsed());
    assert_eq!(after.hosts, before.hosts);
    assert_eq!(home.execs(), 4);
    refreshed();
    assert_eq!(home.execs(), 4, "it isn't tried again on the next poll");
}

#[test]
fn include_lines_are_read_as_ssh_reads_them() {
    let config = "Include ~/.orbstack/ssh/config\n  include = a/* \"with space/b\" c\n\
                  Host x\n\tINCLUDE\td\n# Include no\nIncluded e\n";
    assert_eq!(includes(config), ["~/.orbstack/ssh/config", "a/*", "with space/b", "c", "d"]);
}
