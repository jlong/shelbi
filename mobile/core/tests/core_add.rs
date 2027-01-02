//! `Core::add` around what it saves and when it connects, with Tailscale SSH
//! codes (no pairing exchange) at a port nothing listens on.

mod support;

use std::sync::Arc;

use shelbi_mobile_core::code;
use shelbi_mobile_core::hostkey::KnownKey;
use shelbi_mobile_core::state::ConnectionState;
use shelbi_mobile_core::PhoneKeys;
use support::*;

fn host_key() -> KnownKey {
    KnownKey {
        kind: "ssh-ed25519".into(),
        fingerprint: data_encoding::BASE64URL_NOPAD.encode(&[7u8; 32]),
    }
}

fn tailnet(port: u16) -> String {
    code::tailnet_code("127.0.0.1", "sam", port, &host_key())
}

/// A paired machine already on the phone, with its key in `keys`: same user
/// and host key as [`tailnet`]'s, so a code from there replaces it.
fn paired_machine_on_disk(dir: &std::path::Path, keys: &SoftKeys, port: u16) {
    let public = keys.create("k-old".into()).unwrap();
    let file = serde_json::json!({
        "format": 1,
        "machines": [{
            "id": "studio",
            "name": "studio",
            "user": "sam",
            "port": port,
            "addresses": ["127.0.0.1"],
            "host_keys": [host_key()],
            "device": "test-phone",
            "key_tag": "k-old",
            "public_key": public,
        }],
    });
    std::fs::write(dir.join("machines.json"), file.to_string()).unwrap();
}

#[cfg(unix)]
#[test]
fn a_replacement_that_cant_be_saved_keeps_the_machine_it_replaces() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let port = free_port();
    let keys = Arc::new(SoftKeys::default());
    paired_machine_on_disk(dir.path(), &keys, port);
    let core = core(dir.path(), keys.clone());

    let offer = core.read_code(tailnet(port)).unwrap();
    assert_eq!(offer.replaces.as_deref(), Some("studio"));

    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    let failed = core.add(offer.clone());
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    if failed.is_ok() {
        return; // running as root, which writes anyway
    }
    let machines = core.machines();
    assert_eq!(machines.len(), 1);
    assert_eq!(machines[0].id, "studio");
    assert!(!machines[0].tailscale_ssh, "still the paired one");
    assert_eq!(keys.held(), 1, "its key is kept");
    let on_disk = std::fs::read_to_string(dir.path().join("machines.json")).unwrap();
    assert!(on_disk.contains("k-old"));

    // Saved, it takes the old one's place and the old key goes.
    let id = core.add(offer).unwrap();
    let machines = core.machines();
    assert_eq!(machines.len(), 1);
    assert_eq!(machines[0].id, id);
    assert!(machines[0].tailscale_ssh);
    assert_eq!(keys.held(), 0, "the replaced machine's key is deleted");
}

#[test]
fn a_machine_added_while_the_app_is_away_waits_to_connect() {
    let dir = tempfile::tempdir().unwrap();
    let keys = Arc::new(SoftKeys::default());
    let core = core(dir.path(), keys);

    // In front, then gone (the app left while pairing).
    core.connect_all();
    core.disconnect_all();
    let id = core
        .add(core.read_code(tailnet(free_port())).unwrap())
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert_eq!(
        core.machine(id.clone()).unwrap().state,
        ConnectionState::Idle
    );

    // Back in front, it connects with the rest.
    core.connect_all();
    assert_ne!(core.machine(id).unwrap().state, ConnectionState::Idle);
}

#[test]
fn a_machine_added_in_front_connects() {
    let dir = tempfile::tempdir().unwrap();
    let core = core(dir.path(), Arc::new(SoftKeys::default()));
    core.connect_all();
    let id = core
        .add(core.read_code(tailnet(free_port())).unwrap())
        .unwrap();
    assert_ne!(core.machine(id).unwrap().state, ConnectionState::Idle);
}

#[cfg(unix)]
#[test]
fn machines_the_core_couldnt_read_at_start_are_read_when_it_comes_to_the_front() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let keys = Arc::new(SoftKeys::default());
    paired_machine_on_disk(dir.path(), &keys, free_port());
    let file = dir.path().join("machines.json");
    let before = std::fs::read(&file).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&file).is_ok() {
        return; // root
    }
    let core = core(dir.path(), keys);
    assert!(core.machines().is_empty());
    assert!(core.app_lock());
    assert!(core
        .add(core.read_code(tailnet(free_port())).unwrap())
        .is_err());
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), before, "left as it was");

    assert!(core.reload());
    assert_eq!(core.machines().len(), 1);
}
