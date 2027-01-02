//! What the end-to-end tests share: a software keystore standing in for the
//! Secure Enclave, a listener, the `shelbi` binary under test, and waiting.

#![allow(dead_code)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use shelbi_mobile_core::core::MachineView;
use shelbi_mobile_core::{Core, CoreListener, KeyError, PhoneKeys};

/// P-256 keys in memory, counting every signature made.
#[derive(Default)]
pub struct SoftKeys {
    keys: Mutex<HashMap<String, SigningKey>>,
    made: AtomicUsize,
    pub signed: AtomicUsize,
}

impl SoftKeys {
    pub fn signed(&self) -> usize {
        self.signed.load(Ordering::SeqCst)
    }
    pub fn held(&self) -> usize {
        self.keys.lock().unwrap().len()
    }
}

impl PhoneKeys for SoftKeys {
    fn create(&self, tag: String) -> Result<String, KeyError> {
        let n = self.made.fetch_add(1, Ordering::SeqCst) as u8;
        let key =
            SigningKey::from_slice(&[n.wrapping_add(7); 32]).map_err(|e| KeyError::Failed {
                message: e.to_string(),
            })?;
        let point = key.verifying_key().to_sec1_point(false);
        let mut blob = Vec::new();
        for part in [
            &b"ecdsa-sha2-nistp256"[..],
            &b"nistp256"[..],
            point.as_bytes(),
        ] {
            blob.extend_from_slice(&(part.len() as u32).to_be_bytes());
            blob.extend_from_slice(part);
        }
        self.keys.lock().unwrap().insert(tag, key);
        Ok(format!(
            "ecdsa-sha2-nistp256 {}",
            data_encoding::BASE64.encode(&blob)
        ))
    }

    fn sign(&self, tag: String, data: Vec<u8>) -> Result<Vec<u8>, KeyError> {
        let keys = self.keys.lock().unwrap();
        let key = keys.get(&tag).ok_or(KeyError::Failed {
            message: "no such key".into(),
        })?;
        self.signed.fetch_add(1, Ordering::SeqCst);
        let sig: Signature = key.sign(&data);
        Ok(sig.to_bytes().to_vec())
    }

    fn delete(&self, tag: String) {
        self.keys.lock().unwrap().remove(&tag);
    }

    fn hardware_backed(&self) -> bool {
        false
    }
}

pub struct Quiet;
impl CoreListener for Quiet {
    fn machines_changed(&self) {}
}

/// A listener that keeps every state each machine passes through.
#[derive(Default)]
pub struct Recorder {
    core: std::sync::OnceLock<std::sync::Weak<Core>>,
    pub states: Mutex<Vec<shelbi_mobile_core::state::ConnectionState>>,
}

impl CoreListener for Recorder {
    fn machines_changed(&self) {
        let Some(core) = self.core.get().and_then(|c| c.upgrade()) else {
            return;
        };
        let mut states = self.states.lock().unwrap();
        for m in core.machines() {
            if states.last() != Some(&m.state) {
                states.push(m.state);
            }
        }
    }
}

/// A core whose listener records states, in front (the app calls
/// `connect_all` once it is in front and unlocked, and the core connects only
/// then).
pub fn recording_core(dir: &std::path::Path, keys: Arc<SoftKeys>) -> (Arc<Core>, Arc<Recorder>) {
    let recorder = Arc::new(Recorder::default());
    let core = Core::new(
        dir.display().to_string(),
        "Test Phone".into(),
        "Shelbi Remote tests".into(),
        "0.1.0".into(),
        keys,
        recorder.clone(),
    )
    .unwrap();
    let _ = recorder.core.set(Arc::downgrade(&core));
    core.connect_all();
    (core, recorder)
}

/// A core in front, as [`recording_core`].
pub fn core(dir: &std::path::Path, keys: Arc<SoftKeys>) -> Arc<Core> {
    let core = Core::new(
        dir.display().to_string(),
        "Test Phone".into(),
        "Shelbi Remote tests".into(),
        "0.1.0".into(),
        keys,
        Arc::new(Quiet),
    )
    .unwrap();
    core.connect_all();
    core
}

/// The `shelbi` binary to run as the machine's: `SHELBI_TEST_BIN`, or this
/// checkout's debug build. `None` when neither is there.
pub fn shelbi_bin() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("SHELBI_TEST_BIN").map(PathBuf::from) {
        return p.exists().then_some(p);
    }
    let built = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/shelbi");
    built.exists().then(|| built.canonicalize().unwrap())
}

/// Wait up to `secs` for machine `id` to satisfy `done`, answering its view.
pub fn wait_for(
    core: &Core,
    id: &str,
    secs: u64,
    what: &str,
    done: impl Fn(&MachineView) -> bool,
) -> MachineView {
    let until = Instant::now() + Duration::from_secs(secs);
    loop {
        let m = core.machine(id.to_string()).expect("the machine is there");
        if done(&m) {
            return m;
        }
        assert!(
            Instant::now() < until,
            "timed out waiting for {what}; last state {:?}",
            m.state
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}
