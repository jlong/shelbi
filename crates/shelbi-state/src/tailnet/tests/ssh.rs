//! Which machines Shelbi signs in to with Tailscale SSH.

use super::super::ssh::*;
use super::*;

const TAILSCALE_SSH: &str = "tailscale:\n  ssh: true\n";

fn over(host_name: &str) -> Connection {
    Connection::Tailscale { host_name: host_name.into() }
}

/// What Tailscale says now, from `fixture`: `devbox` and `jlong@devbox` are one
/// machine that offers Tailscale SSH, and `mac2` doesn't.
fn now_with(fixture: &str) -> TailnetFile {
    let hosts = routes(&[("devbox", "nDevbox"), ("jlong@devbox", "nDevbox"), ("mac2", "nMac2")]);
    TailnetFile::after(None, &status(fixture), hosts, Utc::now(), Duration::ZERO)
}

/// [`next`] for a host, with the machine it would go to.
fn next_for(host: &str) -> String {
    match next(host) {
        Next::Stay => "stay".into(),
        Next::Plain => "plain".into(),
        Next::Tailscale(peer) => format!("tailscale {}", peer.name),
    }
}

#[test]
fn two_writers_keep_both_changes() {
    let home = Home::with("offers_ssh");
    std::thread::scope(|s| {
        for writer in 0..8 {
            s.spawn(move || {
                for n in 0..10 {
                    set_choice(&format!("host-{writer}-{n}"), Some(Use::On)).unwrap();
                    set_connection("devbox", &over("devbox.tail0000.ts.net"), false).unwrap();
                }
            });
        }
    });
    let machines = machines();
    assert_eq!(machines.len(), 81);
    assert!(machines.iter().all(|(host, m)| host == "devbox" || m.choice == Some(Use::On)));
    assert!(in_force("devbox").is_tailscale());
    drop(home);
}

#[test]
fn the_file_is_the_planned_one_and_keeps_what_it_doesnt_know() {
    let home = Home::with("offers_ssh");
    let path = home.dir.join("tailscale-ssh.json");
    let text = r#"{
      "devbox":  { "use": "on",  "peer": "nA1", "connected_with": "tailscale", "host_name": "devbox.ts.net" },
      "ohmacky": { "use": "on",  "peer": "nC3", "connected_with": "plain", "turned_on_by_shelbi": "2026-12-16T15:00:00Z" },
      "mac2":    { "use": "off", "peer": "nB2", "cannot_serve": { "why": "app", "checked": "2026-12-16T15:02:00Z" } }
    }"#;
    std::fs::write(&path, text).unwrap();
    assert_eq!([in_force("devbox"), in_force("ohmacky"), in_force("mac2")], [over("devbox.ts.net"), Connection::Plain, Connection::Plain]);
    assert_eq!(["devbox", "mac2", "other"].map(choice), [Some(Use::On), Some(Use::Off), None]);

    set_choice("ohmacky", Some(Use::Off)).unwrap();
    let mut expected: serde_json::Value = serde_json::from_str(text).unwrap();
    expected["ohmacky"]["use"] = "off".into();
    let written = std::fs::read(&path).unwrap();
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&written).unwrap(), expected);

    // One entry that doesn't read costs only itself, and a broken file is none.
    std::fs::write(&path, r#"{ "devbox": { "use": "sometimes" }, "mac2": { "use": "off" } }"#).unwrap();
    assert_eq!(["devbox", "mac2"].map(choice), [None, Some(Use::Off)]);
    std::fs::write(&path, "{ \"devbox\"").unwrap();
    assert!(machines().is_empty());
}

#[test]
fn nothing_is_written_for_someone_without_a_choice() {
    let home = Home::with("offers_ssh");
    set_choice("devbox", None).unwrap();
    clear_cut_off("devbox").unwrap();
    assert!(!home.has("tailscale-ssh.json"));
    set_choice("devbox", Some(Use::On)).unwrap();
    set_choice("devbox", None).unwrap();
    assert!(machines().is_empty());
}

#[test]
fn a_choice_counts_for_every_name_of_the_machine() {
    let home = Home::with("offers_ssh");
    home.store(&now_with("offers_ssh"));
    assert!(is_same_machine("devbox", "jlong@devbox") && !is_same_machine("devbox", "mac2"));
    set_choice("devbox", Some(Use::On)).unwrap();
    assert_eq!(choice("jlong@devbox"), Some(Use::On));
    assert_eq!(next_for("jlong@devbox"), "tailscale devbox");
    // Chosen again under the other name, it's still one choice.
    set_choice("jlong@devbox", Some(Use::Off)).unwrap();
    assert_eq!(["devbox", "jlong@devbox"].map(choice), [Some(Use::Off); 2]);
    set_choice("devbox", None).unwrap();
    assert_eq!(["devbox", "jlong@devbox"].map(choice), [None; 2]);
}

#[test]
fn a_machines_own_choice_wins_over_the_switch() {
    let home = Home::with("offers_ssh");
    home.store(&now_with("offers_ssh"));
    assert_eq!(next_for("devbox"), "stay", "off until someone turns it on");
    set_choice("devbox", Some(Use::On)).unwrap();
    assert_eq!(next_for("devbox"), "tailscale devbox");
    home.config(TAILSCALE_SSH);
    set_choice("devbox", Some(Use::Off)).unwrap();
    assert_eq!(next_for("devbox"), "stay");
    set_choice("devbox", None).unwrap();
    assert_eq!(next_for("devbox"), "tailscale devbox");
    // Only where it's offered.
    set_choice("mac2", Some(Use::On)).unwrap();
    assert_eq!([next_for("mac2"), next_for("github.com")], ["stay", "stay"]);
    assert_eq!(unsettled(), ["devbox", "jlong@devbox"]);
}

#[test]
fn a_connection_in_use_goes_back_when_tailscale_is_out_of_it() {
    let home = Home::with("offers_ssh");
    home.config(TAILSCALE_SSH);
    home.store(&now_with("offers_ssh"));
    set_connection("devbox", &over("devbox.tail0000.ts.net"), false).unwrap();
    assert_eq!(next_for("devbox"), "stay");

    // It stopped offering it, and then Tailscale stopped.
    for fixture in ["stopped", "needs_login"] {
        home.store(&now_with(fixture));
        assert_eq!(next_for("devbox"), "plain", "{fixture}");
    }
    let mut none_offer = now_with("offers_ssh");
    none_offer.peers.iter_mut().for_each(|p| p.offers_ssh = false);
    home.store(&none_offer);
    assert_eq!(next_for("devbox"), "plain");
    // Each changes what's next, and none what is in force.
    assert!(in_force("devbox").is_tailscale());

    // Turned off altogether, which also removes the file.
    home.config("tailscale:\n  enabled: false\n  ssh: true\n");
    refresh_if_due().unwrap();
    assert!(!home.has("tailnet.json"));
    assert_eq!(next_for("devbox"), "plain");
    assert_eq!(unsettled(), ["devbox"]);
    assert!(in_force("devbox").is_tailscale());
}

#[test]
fn what_tailscale_cant_say_changes_nothing() {
    let home = Home::with("offers_ssh");
    home.config(TAILSCALE_SSH);
    let file = now_with("offers_ssh");
    let failed = |times| (0..times).fold(file.clone(), |f, _| TailnetFile::after_failure(Some(&f), f.routes.clone(), Utc::now()));
    let offline = {
        let mut file = file.clone();
        file.hosts.get_mut("devbox").unwrap().tailscale = PeerState::Offline;
        file
    };
    let stale = TailnetFile { checked_at: Utc::now() - TimeDelta::minutes(10), ..file.clone() };
    for connection in [Connection::Plain, over("devbox.tail0000.ts.net")] {
        set_connection("devbox", &connection, false).unwrap();
        for file in [&stale, &offline, &now_with("self_offline"), &failed(1), &failed(FAILURES_BEFORE_IDLE - 1)] {
            home.store(file);
            assert_eq!(next_for("devbox"), "stay", "{connection:?} {:?}", file.backend);
        }
    }
    home.store(&failed(FAILURES_BEFORE_IDLE));
    assert_eq!(next_for("devbox"), "plain", "it isn't coming back soon");
}

#[test]
fn a_connection_follows_its_machine_to_a_new_name() {
    let home = Home::with("offers_ssh");
    home.config(TAILSCALE_SSH);
    home.store(&now_with("offers_ssh"));
    for (host_name, then) in [
        ("devbox.tail0000.ts.net", "stay"),
        ("100.64.0.3", "stay"),
        ("old-name.tail0000.ts.net", "tailscale devbox"),
    ] {
        set_connection("devbox", &over(host_name), false).unwrap();
        assert_eq!(next_for("devbox"), then, "{host_name}");
    }
}

#[test]
fn an_alias_with_its_own_server_isnt_tailscales() {
    let own = |printed: &str| crate::tailnet::hosts::read_route(printed).unwrap().unwrap().own_server;
    assert!(!own("hostname devbox\nport 22\n"));
    assert!(own("hostname devbox\nport 2222\n") && own("hostname devbox\nport 22\nhostkeyalias box\n"));

    let home = Home::with("offers_ssh");
    home.config(TAILSCALE_SSH);
    let mut file = now_with("offers_ssh");
    file.hosts.get_mut("devbox").unwrap().own_server = true;
    home.store(&file);
    assert_eq!([next_for("devbox"), next_for("jlong@devbox")], ["stay", "tailscale devbox"]);
}

#[test]
fn the_name_to_connect_to_has_to_resolve() {
    let home = Home::with("offers_ssh");
    let peer = now_with("offers_ssh").peers.into_iter().find(|p| p.name == "devbox").unwrap();
    assert_eq!(host_name_for(&peer).as_deref(), Some("100.64.0.3"), "no MagicDNS");
    std::fs::write(home.dir.join("names"), "devbox.tail0000.ts.net 192.0.2.1\n").unwrap();
    assert_eq!(host_name_for(&peer).as_deref(), Some("100.64.0.3"), "someone else's");
    std::fs::write(home.dir.join("names"), "devbox.tail0000.ts.net 100.64.0.3\n").unwrap();
    assert_eq!(host_name_for(&peer).as_deref(), Some("devbox.tail0000.ts.net"));
}

#[test]
fn a_refresh_writes_the_tailnets_host_keys() {
    let home = Home::with("offers_ssh");
    ran(refresh_if_due().unwrap());
    let path = known_hosts_path().unwrap();
    let written = std::fs::read_to_string(&path).unwrap();
    let devbox: Vec<&str> = written.lines().filter(|l| l.starts_with("devbox.")).collect();
    assert_eq!(devbox.len(), 3);
    assert_eq!(
        devbox[2],
        "devbox.tail0000.ts.net,100.64.0.3,fd7a:115c:a1e0::3 ssh-ed25519 AAAAAAAAAAAAAAAAAAAA2"
    );
    assert!(!written.contains("mac2") && written.lines().count() == 4);

    // Tailscale stopping doesn't take away the keys of a connection in use.
    home.prints(&fixture("stopped"));
    ran(refresh_if_older_than(Duration::ZERO).unwrap());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), written);
    // A machine that stops offering it does.
    home.prints(&fixture("derp_only"));
    ran(refresh_if_older_than(Duration::ZERO).unwrap());
    let left = std::fs::read_to_string(&path).unwrap();
    assert!(!left.contains("ohmacky"), "{left}");
}

#[test]
fn a_name_or_a_key_cant_add_a_line_of_its_own() {
    let mut status = status("offers_ssh");
    let devbox = status.peers.iter_mut().find(|p| p.name() == "devbox").unwrap();
    devbox.ssh_host_keys =
        vec!["ssh-ed25519 AAAA a comment".into(), "@cert-authority * AAAA".into(), "ssh-rsa AA\n* AA".into()];
    let dir = |lines: String| lines.lines().filter(|l| l.contains("devbox")).map(str::to_string).collect::<Vec<_>>();
    assert_eq!(
        dir(known_hosts(&status)),
        [
            "devbox.tail0000.ts.net,100.64.0.3,fd7a:115c:a1e0::3 ssh-ed25519 AAAA",
            "devbox.tail0000.ts.net,100.64.0.3,fd7a:115c:a1e0::3 ssh-rsa AA",
        ]
    );
    let devbox = status.peers.iter_mut().find(|p| p.name() == "devbox").unwrap();
    devbox.dns_name = "*,github.com".into();
    assert!(!known_hosts(&status).contains('*'));
}

#[test]
fn an_approval_waits_as_long_as_its_ssh_does() {
    let home = Home::with("offers_ssh");
    home.store(&now_with("offers_ssh"));
    let link = &ApprovalLink::read("https://login.tailscale.com/a/123").unwrap();
    let mut ssh = std::process::Command::new("sleep").arg("30").spawn().unwrap();
    set_approval("devbox", Some(Approval::now(link, ssh.id())));
    assert_eq!(waiting_approval("devbox").unwrap().link, *link);
    // A refresh keeps it.
    let before = read().unwrap();
    let after = TailnetFile::after(Some(&before), &status("offers_ssh"), before.routes.clone(), Utc::now(), Duration::ZERO);
    assert_eq!(after.hosts["devbox"].approval, before.hosts["devbox"].approval);

    let old = Approval { asked: Utc::now() - APPROVAL_WAIT, ..Approval::now(link, ssh.id()) };
    assert!(!old.is_waiting(), "Tailscale has given up on it");
    let ended = Approval::now(link, ssh.id());
    ssh.kill().unwrap();
    ssh.wait().unwrap();
    assert!(!ended.is_waiting());
    set_approval("github.com", Some(ended));
    assert_eq!(waiting_approval("github.com"), None, "not on the tailnet");
}

#[test]
fn a_failure_that_waits_for_approval_says_so_with_the_link() {
    let link = ApprovalLink::read("https://login.tailscale.com/a/123");
    let line = Some("approve the sign-in on Tailscale: https://login.tailscale.com/a/123".to_string());
    let failure = Failure { part: FailedPart::SignIn, line, approval: link };
    let unreachable = Unreachable { failure, online: true, renamed_to: None };
    assert_eq!(
        unreachable.sentence("devbox").unwrap(),
        "devbox needs you to approve the sign-in on Tailscale: https://login.tailscale.com/a/123"
    );
    // The same words without a link that was checked are only words.
    let failure = Failure { approval: None, ..unreachable.failure };
    let unreachable = Unreachable { failure, ..unreachable };
    assert!(unreachable.sentence("devbox").unwrap().starts_with("devbox is online, but SSH didn't connect: "));
}

#[test]
fn only_https_on_tailscales_login_site_is_a_link_to_approve_at() {
    let _home = Home::with("offers_ssh");
    for link in ["https://login.tailscale.com/a/123", "https://Login.Tailscale.com:443/a/1?b=c#d"] {
        assert_eq!(ApprovalLink::read(link).unwrap().to_open(), Some(link));
    }
    for other in [
        "",
        "login.tailscale.com/a/1",
        "http://login.tailscale.com/a/1",
        "HTTPS://login.tailscale.com/a/1",
        "file:///etc/hosts",
        "javascript://login.tailscale.com/a/1",
        "https:login.tailscale.com/a/1",
        "https:///login.tailscale.com/a/1",
        "https://login.tailscale.com:8443/a/1",
        "https://login.tailscale.com:+443/a/1",
        "https://login.tailscale.com:/a/1",
        "https://login.tailscale.com./a/1",
        "https://login.tailscale.com.example.com/a/1",
        "https://login-tailscale.com/a/1",
        "https://tailscale.com/a/1",
        "https://x.login.tailscale.com/a/1",
        "https://example.com/login.tailscale.com/a/1",
        "https://example.com/?https://login.tailscale.com/a/1",
        "https://login.tailscale.com@example.com/a/1",
        "https://me@login.tailscale.com/a/1",
        "https://example.com\\@login.tailscale.com/a/1",
        "https://login.tailscale.com\\.example.com/a/1",
        "https://login.tailscale%2ecom/a/1",
        "https://login.tail\u{455}cale.com/a/1",
        "https://login.tailscale.com/a/1 https://example.com",
        "https://login.tailscale.com/a/1\n",
        "https://login.tailscale.com/\u{202e}1",
    ] {
        assert_eq!(ApprovalLink::read(other), None, "{other:?}");
        // As one from a file is.
        let kept: ApprovalLink = serde_json::from_value(serde_json::json!(other)).unwrap();
        assert_eq!(kept.to_open(), None, "{other:?}");
    }
}

/// A `tailscale` whose preferences name `server`.
#[cfg(unix)]
fn signed_in_to(home: &Home, server: &str) {
    let prefs = serde_json::json!({ "ControlURL": server });
    home.script(&format!("[ \"$*\" = 'debug prefs' ] && echo '{prefs}'"));
}

#[cfg(unix)]
#[test]
fn a_tailnets_own_control_server_is_where_it_approves() {
    let home = Home::with("offers_ssh");
    home.store(&now_with("offers_ssh"));
    let link = "https://hs.example.com:8443/ssh/check/1";
    let kept: ApprovalLink = serde_json::from_value(serde_json::json!(link)).unwrap();
    for other in [
        "https://controlplane.tailscale.com",
        "https://hs.example.com",
        "http://hs.example.com:8443",
        "https://example.com:8443",
        "",
    ] {
        signed_in_to(&home, other);
        assert_eq!((ApprovalLink::read(link), kept.to_open()), (None, None), "{other}");
    }
    signed_in_to(&home, "https://controlplane.tailscale.com");
    assert_eq!(ApprovalLink::read("https://controlplane.tailscale.com/a/1"), None);

    signed_in_to(&home, "https://HS.example.com:8443/");
    assert_eq!(ApprovalLink::read(link), Some(kept.clone()));
    assert_eq!(kept.to_open(), Some(link), "in every process from now on");
    assert_eq!(ApprovalLink::read("https://hs.example.com.example.net:8443/1"), None);
    assert!(ApprovalLink::read("https://login.tailscale.com/a/1").is_some());

    // A refresh keeps it, on the same tailnet.
    let before = read().unwrap();
    let status = status("offers_ssh");
    let after = |before: &TailnetFile| {
        TailnetFile::after(Some(before), &status, before.routes.clone(), Utc::now(), Duration::ZERO)
    };
    let same = after(&TailnetFile { tailnet: status.tailnet.clone(), ..TailnetFile::clone(&before) });
    assert_eq!(same.control_server, before.control_server);
    let other = after(&TailnetFile { tailnet: Some("another".into()), ..TailnetFile::clone(&before) });
    assert_eq!(other.control_server, None);
}

#[test]
fn a_waiting_approval_with_another_link_isnt_one() {
    let home = Home::with("offers_ssh");
    let mut file = now_with("offers_ssh");
    let link: ApprovalLink = serde_json::from_value(serde_json::json!("https://example.com/a/1")).unwrap();
    file.hosts.get_mut("devbox").unwrap().approval = Some(Approval::now(&link, std::process::id()));
    home.store(&file);
    assert_eq!(waiting_approval("devbox"), None);
    assert_eq!(needing_approval(), BTreeMap::new());
}
