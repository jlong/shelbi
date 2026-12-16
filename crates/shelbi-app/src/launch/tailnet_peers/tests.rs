use std::cell::RefCell;

use shelbi_state::test_support::write_executable;

use super::*;
use crate::launch::test_support::Sandbox;

const PROJECT: &str = "demo";

fn fixture(name: &str) -> String {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../shelbi-state/tests/fixtures/tailnet");
    std::fs::read_to_string(format!("{dir}/{name}.json")).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// A Shelbi home of its own, with a `tailscale`, an SSH config and names that
/// resolve. `ssh -G` is the real one, over that config.
struct World(Sandbox);

impl World {
    /// With a `tailscale` that prints `status`, and nothing else set up.
    fn bare(status: &str) -> World {
        let world = World(Sandbox::new("tailnet-peers"));
        world.write("status.json", status);
        let cli = world.0.home().join("tailscale");
        write_executable(&cli, format!("#!/bin/sh\ncat '{}/status.json'\n", world.0.home().display()));
        world.config("");
        world.names(&["mac2", "devbox", "ohmacky"]);
        world.0.register_project(PROJECT);
        world
    }

    /// The setup the plan was written on (section 7): devbox is an alias,
    /// mac2 a machine of the project, and ohmacky a recent remote.
    fn plan(name: &str) -> World {
        let world = World::bare(&fixture(name));
        world.write("ssh_config", "Host *\n  User someone\nHost devbox\n  HostName 100.64.0.3\n");
        world.machines(&["mac2"]);
        world.recent("ohmacky");
        world
    }

    fn write(&self, file: &str, text: &str) {
        std::fs::write(self.0.home().join(file), text).unwrap();
    }

    fn config(&self, more: &str) {
        let cli = self.0.home().join("tailscale");
        self.write("config.yaml", &format!("tools:\n  tailscale: {}\n{more}", cli.display()));
    }

    /// These of the tailnet's names resolve, and each in its full form too.
    fn names(&self, names: &[&str]) {
        let address = |name: &&str| match name.split('.').next().unwrap() {
            "mac2" => "100.64.0.2",
            "devbox" => "100.64.0.3",
            _ => "100.64.0.4",
        };
        let lines = names.iter().map(|n| format!("{n} {ip}\n{n}.tail0000.ts.net {ip}\n", ip = address(n)));
        self.write("names", &lines.collect::<String>());
    }

    /// The project's SSH machines.
    fn machines(&self, hosts: &[&str]) {
        let path = shelbi_state::projects_dir().unwrap().join(format!("{PROJECT}.yaml"));
        let machine = |(i, host): (usize, &&str)| format!("  - {{ name: m{i}, kind: ssh, host: {host}, work_dir: /tmp }}\n");
        let yaml = format!(
            "name: {PROJECT}\nrepo: /tmp\nmachines:\n  - {{ name: hub, kind: local, work_dir: /tmp }}\n{}\
             orchestrator: {{ runner: claude }}\nagent_runners:\n  claude: {{ command: claude, flags: [] }}\nworkspaces: []\n",
            hosts.iter().enumerate().map(machine).collect::<String>()
        );
        std::fs::write(path, yaml).unwrap();
    }

    fn recent(&self, host: &str) {
        RecentRemotes::live().remember_machine(host, Utc::now()).unwrap();
    }
}

/// The offered machines as `name host`.
fn hosts(peers: &[TailnetPeer]) -> Vec<String> {
    peers.iter().map(|p| format!("{} {}", p.name, p.host)).collect()
}

fn names(peers: &[TailnetPeer]) -> Vec<&str> {
    peers.iter().map(|p| p.name.as_str()).collect()
}

#[test]
fn each_machine_fills_the_host_the_plan_says() {
    let _world = World::plan("running");
    let peers = tailnet_peers(Some(PROJECT));
    assert_eq!(hosts(&peers), ["devbox devbox", "mac2 mac2", "ohmacky ohmacky"], "and not the iPhone, or this machine");
    let marks: Vec<_> = peers.iter().map(|p| (p.os_label(), p.alias, p.added)).collect();
    assert_eq!(marks, [("Linux", true, false), ("macOS", false, true), ("Linux", false, false)]);

    let states: Vec<_> = peers.iter().map(|p| p.state).collect();
    assert_eq!(states, [PeerState::Online, PeerState::Online, PeerState::Offline]);
    assert!(peers[0].offline().is_none());
    let offline = peers[2].offline().unwrap();
    assert_eq!(offline.last_seen, peers[2].last_seen);
    assert!(offline.short(Utc::now()).starts_with("offline · last seen "));

    // The Connect dialog and the New tab add to no project.
    let peers = tailnet_peers(None);
    assert_eq!(hosts(&peers), ["devbox devbox", "mac2 mac2", "ohmacky ohmacky"]);
    assert!(peers.iter().all(|p| !p.added));
}

#[test]
fn without_tailscale_the_list_is_empty() {
    let world = World::plan("running");
    assert_eq!(tailnet_peers(None).len(), 3);
    world.config("tailscale:\n  enabled: false\n");
    assert!(tailnet_peers(Some(PROJECT)).is_empty(), "it's turned off");

    world.write("config.yaml", "");
    assert!(tailnet_peers(Some(PROJECT)).is_empty(), "there's no CLI");
    assert!(!world.0.home().join("tailnet.json").exists());

    world.config("");
    for status in ["stopped", "stopped_with_peers", "needs_login", "garbage"] {
        world.write("status.json", &fixture(status));
        let _ = std::fs::remove_file(world.0.home().join("tailnet.json"));
        assert!(tailnet_peers(Some(PROJECT)).is_empty(), "{status}");
    }
}

#[test]
fn tagged_machines_come_first_and_hide_nothing() {
    let world = World::plan("tagged");
    let peers = tailnet_peers(None);
    assert_eq!(names(&peers), ["devbox", "mac2", "ohmacky"]);
    assert_eq!(others_start(&peers), Some(1));

    // Another tag, set in Settings. Offline comes after online in each part.
    world.config("tailscale:\n  tag: tag:my-devices\n");
    let peers = tailnet_peers(None);
    assert_eq!(names(&peers), ["devbox", "ohmacky", "mac2"]);
    assert_eq!(others_start(&peers), Some(2));

    world.config("tailscale:\n  tag: tag:nobody\n");
    let peers = tailnet_peers(None);
    assert_eq!(names(&peers), ["devbox", "mac2", "ohmacky"]);
    assert_eq!(others_start(&peers), None, "one plain list");

    // A tailnet with no tags at all.
    let mut status: serde_json::Value = serde_json::from_str(&fixture("tagged")).unwrap();
    status["Self"].as_object_mut().unwrap().remove("Tags");
    for peer in status["Peer"].as_object_mut().unwrap().values_mut() {
        peer.as_object_mut().unwrap().remove("Tags");
    }
    world.write("status.json", &status.to_string());
    world.config("");
    std::fs::remove_file(world.0.home().join("tailnet.json")).unwrap();
    let peers = tailnet_peers(None);
    assert_eq!(names(&peers), ["devbox", "mac2", "ohmacky"]);
    assert!(peers.iter().all(|p| !p.tagged));
    assert_eq!(others_start(&peers), None, "one plain list, no heading");

    let all = [(); 2].map(|_| TailnetPeer { tagged: true, ..TailnetPeer::default() });
    assert_eq!(others_start(&all), None, "also when they all have it");
    assert_eq!(others_start(&[]), None);
}

#[test]
fn a_name_that_does_not_resolve_is_not_filled_in() {
    let world = World::bare(&fixture("running"));
    assert_eq!(hosts(&tailnet_peers(None)), ["devbox devbox", "mac2 mac2", "ohmacky ohmacky"]);
    let again = |names: &str| {
        world.write("names", names);
        std::fs::remove_file(world.0.home().join("tailnet.json")).unwrap();
        hosts(&tailnet_peers(None))
    };
    let full = "devbox.tail0000.ts.net 100.64.0.3\nmac2 192.168.1.20\nmac2.tail0000.ts.net 100.64.0.2\n";
    assert_eq!(
        again(full),
        ["devbox devbox.tail0000.ts.net", "mac2 mac2.tail0000.ts.net", "ohmacky 100.64.0.4"],
        "the short name is another machine's here"
    );
    // MagicDNS is off.
    assert_eq!(again(""), ["devbox 100.64.0.3", "mac2 100.64.0.2", "ohmacky 100.64.0.4"]);
}

#[test]
fn a_host_in_use_comes_before_any_other_spelling() {
    let world = World::plan("running");
    world.write(
        "ssh_config",
        "Host box box2\n  HostName 100.64.0.3\nHost jump\n  HostName 100.64.0.4\n  ProxyJump box\nHost air\n  HostName 100.64.0.2\n",
    );
    let peers = tailnet_peers(None);
    assert_eq!(hosts(&peers), ["devbox box", "mac2 mac2", "ohmacky ohmacky"], "an alias, and not one behind a jump host");
    assert!(peers[0].alias && !peers[1].alias);

    world.recent("100.64.0.3");
    world.recent("someone@box2");
    let peers = tailnet_peers(Some(PROJECT));
    assert_eq!(peers[0].host, "someone@box2", "the newest recent");
    assert!(peers[0].alias && !peers[0].added);

    // Added just now, so the last refresh knows nothing of it.
    world.machines(&["mac2", "devbox.tail0000.ts.net"]);
    let peers = tailnet_peers(Some(PROJECT));
    assert_eq!(peers[0].host, "devbox.tail0000.ts.net", "the project's own comes before that");
    assert!(peers[0].added && peers[1].added && !peers[2].added);
}

#[test]
fn aliases_come_from_included_files_and_stop_at_a_hundred() {
    let world = World::bare(&fixture("running"));
    let dir = world.0.home().display().to_string();
    let filler = |n: usize| (0..n).map(|i| format!("Host other{i}\n  HostName 192.0.2.1\n")).collect::<String>();
    let config = format!("Include {dir}/more\nHost mac* !x\n  HostName 192.0.2.1\nHost late\n  HostName 100.64.0.2\n");
    world.write("ssh_config", &config);
    world.write("more", &format!("{}Host *dev?\n  User x\nHost dev\n  HostName 100.64.0.3\n", filler(98)));
    let peers = tailnet_peers(None);
    assert_eq!(hosts(&peers[..2]), ["devbox dev", "mac2 late"], "98 others, then these two");

    world.write("more", &format!("{}Host dev\n  HostName 100.64.0.3\n", filler(99)));
    let peers = tailnet_peers(None);
    // `mac*` sends every form of the name elsewhere, which leaves the address.
    assert_eq!(hosts(&peers[..2]), ["devbox dev", "mac2 100.64.0.2"], "`late` is the 101st");
}

#[test]
fn a_machine_that_just_answered_is_not_called_offline() {
    let _world = World::plan("running");
    assert_eq!(names(&tailnet_peers(None)), ["devbox", "mac2", "ohmacky"]);
    tailnet::note_answer("ohmacky");
    let peers = tailnet_peers(None);
    let ohmacky = peers.iter().find(|p| p.name == "ohmacky").unwrap();
    assert_eq!((ohmacky.state, ohmacky.last_seen), (PeerState::Online, None));
    assert!(ohmacky.offline().is_none());
}

#[test]
fn a_large_tailnet_checks_only_the_first_names() {
    let mut status: serde_json::Value = serde_json::from_str(&fixture("running")).unwrap();
    let devbox = status["Peer"].as_object().unwrap().values().find(|p| p["ID"] == "nDevbox").unwrap().clone();
    let peers = (0..1200).map(|i| {
        let mut peer = devbox.clone();
        peer["ID"] = format!("n{i}").into();
        peer["DNSName"] = format!("box{i:04}.tail0000.ts.net.").into();
        peer["TailscaleIPs"] = serde_json::json!([format!("100.64.{}.{}", 1 + i / 250, 1 + i % 250)]);
        (format!("key{i}"), peer)
    });
    status["Peer"] = serde_json::Value::Object(peers.collect());
    let _world = World::bare(&status.to_string());
    tailnet::refresh_if_older_than(tailnet::POLL).unwrap();
    let file = tailnet::read().unwrap();

    let no_hosts = Hosts { machines: vec![], recents: vec![], aliases: vec![] };
    let listed = |resolves: &dyn Fn(&str) -> bool| {
        let asked = RefCell::new(0);
        let peers_of = |hosts: BTreeSet<String>| {
            *asked.borrow_mut() = hosts.len();
            let id = |host: &str| format!("n{}", host[3..7].parse::<u32>().unwrap());
            hosts.into_iter().filter(|h| resolves(h)).map(|h| (h.clone(), id(&h))).collect()
        };
        let peers = list(&file, &no_hosts, "tag:shelbi", &peers_of, Utc::now());
        assert_eq!((peers.len(), asked.into_inner()), (1200, 200), "two names each, for the first hundred");
        [0, 99, 100, 1199].map(|i: usize| peers[i].host.clone())
    };
    let all = listed(&|_| true);
    assert_eq!(all, ["box0000", "box0099", "box0100.tail0000.ts.net", "box1199.tail0000.ts.net"]);
    assert_eq!(listed(&|_| false), ["100.64.1.1", "100.64.1.100", "100.64.1.101", "100.64.5.200"]);
}

#[test]
fn the_wire_shape_is_pinned_and_tolerates_missing_fields() {
    let peer = TailnetPeer {
        name: "ohmacky".into(),
        os: "linux".into(),
        host: "ohmacky".into(),
        state: PeerState::Offline,
        last_seen: Some("2026-12-15T14:50:00Z".parse().unwrap()),
        ..TailnetPeer::default()
    };
    let json = r#"{"name":"ohmacky","os":"linux","host":"ohmacky","alias":false,"added":false,"tagged":false,"state":"offline","last_seen":"2026-12-15T14:50:00Z"}"#;
    assert_eq!(serde_json::to_string(&peer).unwrap(), json);
    let newer = r#"{"name":"box","host":"box","state":"asleep","later":1}"#;
    let expected = TailnetPeer { name: "box".into(), host: "box".into(), ..TailnetPeer::default() };
    assert_eq!(serde_json::from_str::<TailnetPeer>(newer).unwrap(), expected);
}
