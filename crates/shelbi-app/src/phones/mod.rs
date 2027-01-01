//! Phones paired with this machine (Shelbi Remote): pairing one by a code,
//! listing them, and removing one. `Plans/shelbi-remote.md`, "Adding a
//! machine".
//!
//! **Pairing.** [`Phones::start_pairing`] makes a one-time key and adds it
//! to `authorized_keys`, limited to the pairing command and to the code's 10
//! minutes (`expiry-time`, so sshd itself refuses it afterward, even if
//! Shelbi never runs again). The [`PairingCode`] shown holds it with the
//! machine's addresses and host keys. The phone signs in with it once and
//! sends its own public key; the pairing command ([`Phones::accept`]) takes
//! the one-time key's line out of `authorized_keys`, puts the phone's in its
//! place, limited to `shelbi relay --device <name>`, and records the phone. A
//! code works once: its line is gone, and the pairing says it was used.
//!
//! sshd uses the first line with a key, so a phone whose key already has a
//! line can't just get another one after it. Shelbi's own old lines for it
//! (comment `shelbi-phone:`, left by a remove that couldn't edit the file or
//! by a Shelbi home that was replaced) are replaced in the same edit. A line
//! of the user's with that key stops the pairing: nothing changes, the code
//! keeps working, and the phone is told the key is already there.
//!
//! **On Tailscale SSH** there is no key to add: Tailscale SSH doesn't read
//! `authorized_keys`. The code holds the tailnet address and host keys, the
//! phone signs in with its tailnet identity, and nothing is written
//! ([`Started::tailscale_ssh`]).
//!
//! **Removing** a phone ([`Phones::remove`]) takes its record away first,
//! then Shelbi's own line for its key (never a line of the user's). A relay serving it checks for its record twice a
//! second and ends when it is gone ([`Phones::watch`]), so its open
//! connections end at once; and a relay for a phone with no record refuses
//! to start, so a key line left behind by a failed edit opens nothing.
//!
//! The records live in `<shelbi home>/phones/`: `paired.json`, one file per
//! pairing in `pairings/`, and when each phone last connected in `used/`.
//! Every change takes `phones/.lock` first.

pub mod authorized_keys;
pub mod keys;
pub mod qr;
pub mod reach;

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Local, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use shelbi_remote_api::pairing::{HostKey, PairAnswer, PairRequest, PairingCode, CODE_LIFETIME_SECS, CODE_VERSION};

use keys::{OneTimeKey, PublicKey};
pub use reach::Reach;

/// The comment on a one-time key's line.
const PAIRING_COMMENT: &str = "shelbi-pairing";
/// The comment on a phone's line starts with this, then its device name.
const PHONE_COMMENT: &str = "shelbi-phone:";
/// How often a relay looks for its phone's record.
pub const WATCH_EVERY: Duration = Duration::from_millis(500);
/// How long a finished pairing's file is kept.
const KEEP_FINISHED: chrono::TimeDelta = chrono::TimeDelta::days(1);

/// A paired phone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Phone {
    /// The name this machine knows it by: its relay's `--device`, and its key
    /// in `remote.yaml`'s `devices:`.
    pub id: String,
    /// The name it gave itself ("John's iPhone").
    pub name: String,
    /// Its public key, `<type> <base64>`.
    pub key: String,
    /// `SHA256:...`.
    pub fingerprint: String,
    pub paired_at: DateTime<Utc>,
    /// The file its line is in.
    pub authorized_keys: PathBuf,
    /// The line, as written.
    pub line: String,
    /// When it last connected. Not stored here (`used/`).
    #[serde(skip)]
    pub last_used: Option<DateTime<Utc>>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Paired {
    #[serde(default)]
    phones: Vec<Phone>,
}

/// One code shown, and what became of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pairing {
    pub id: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    /// The file the one-time key's line went in, and where the phone's goes.
    pub authorized_keys: PathBuf,
    /// The one-time key, `<type> <base64>`.
    pub key: String,
    /// The one-time key's line, as written.
    pub line: String,
    /// What a phone's line runs: this `shelbi`, and the home it serves.
    relay: Vec<String>,
    pub state: PairingState,
}

/// Where a pairing stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum PairingState {
    /// Its code is shown and works.
    Waiting,
    /// A phone used it.
    Paired { device: String, name: String, line: String },
    /// Someone closed it before a phone used it.
    Cancelled,
    /// Nobody used it in time.
    Expired,
}

/// What [`Phones::start_pairing`] made.
#[derive(Debug, Clone)]
pub struct Started {
    /// What to show.
    pub code: PairingCode,
    /// The pairing to wait on. `None` on Tailscale SSH, where nothing waits.
    pub pairing: Option<Pairing>,
    /// The machine is on Tailscale SSH: the code has no key and nothing was
    /// written.
    pub tailscale_ssh: bool,
}

impl Started {
    /// The code as the QR code holds it.
    pub fn url(&self) -> String {
        self.code.to_url()
    }
}

/// What [`Phones::remove`] did.
#[derive(Debug, Clone)]
pub struct Removed {
    pub phone: Phone,
    /// The lines taken out of `authorized_keys`.
    pub lines: Vec<String>,
}

/// How a phone's relay and its pairing command are run: this `shelbi`, and
/// the Shelbi home when it isn't the default, so sshd starts them against the
/// home that made the pairing.
#[derive(Debug, Clone)]
pub struct Runner {
    pub shelbi: PathBuf,
    /// `SHELBI_ROOT` for the commands, when not `~/.shelbi`.
    pub home: Option<PathBuf>,
}

impl Runner {
    /// `shelbi` at `shelbi`, serving `home` when it isn't `$HOME/.shelbi`.
    pub fn new(shelbi: PathBuf, home: &Path) -> Runner {
        let default = std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".shelbi"));
        let home = (default.as_deref() != Some(home)).then(|| home.to_path_buf());
        Runner { shelbi, home }
    }

    fn argv(&self, args: &[&str]) -> Vec<String> {
        let mut argv = Vec::new();
        if let Some(home) = &self.home {
            argv.push("/usr/bin/env".to_string());
            argv.push(format!("SHELBI_ROOT={}", home.display()));
        }
        argv.push(self.shelbi.display().to_string());
        argv.extend(args.iter().map(|a| a.to_string()));
        argv
    }
}

/// This `shelbi`, by the path on `PATH` when that is the same file (a
/// Homebrew link survives an upgrade; the versioned file it points at
/// doesn't). For the CLI and the TUI, which run in it; the desktop app passes
/// the CLI it found.
pub fn this_shelbi() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("shelbi"));
    let real = std::fs::canonicalize(&exe).ok();
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .map(|dir| dir.join("shelbi"))
        .find(|candidate| real.is_some() && std::fs::canonicalize(candidate).ok() == real)
        .unwrap_or(exe)
}

/// The phones paired with this machine, in `<home>/phones`.
#[derive(Debug, Clone)]
pub struct Phones {
    dir: PathBuf,
}

impl Phones {
    /// This machine's: `<shelbi home>/phones`.
    pub fn live() -> Result<Phones, String> {
        let home = shelbi_state::shelbi_home().map_err(|e| e.to_string())?;
        Ok(Phones::in_home(&home))
    }

    /// The phones of the Shelbi home `home`.
    pub fn in_home(home: &Path) -> Phones {
        Phones { dir: home.join("phones") }
    }

    fn paired_file(&self) -> PathBuf {
        self.dir.join("paired.json")
    }

    fn pairing_file(&self, id: &str) -> PathBuf {
        self.dir.join("pairings").join(format!("{id}.json"))
    }

    fn used_file(&self, device: &str) -> PathBuf {
        self.dir.join("used").join(device)
    }

    /// Hold `phones/.lock` while `f` runs.
    fn locked<T>(&self, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("couldn't make {}: {e}", self.dir.display()))?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join(".lock"))
            .map_err(|e| format!("couldn't open the phones lock: {e}"))?;
        shelbi_core::platform::lock_file(&lock, shelbi_core::platform::LockKind::Exclusive)
            .map_err(|e| format!("couldn't lock the phones: {e}"))?;
        let out = f();
        drop(lock);
        out
    }

    fn read_paired(&self) -> Result<Paired, String> {
        match std::fs::read(self.paired_file()) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| format!("{} doesn't read: {e}", self.paired_file().display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Paired::default()),
            Err(e) => Err(format!("couldn't read {}: {e}", self.paired_file().display())),
        }
    }

    fn write_paired(&self, paired: &Paired) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(paired).map_err(|e| e.to_string())?;
        shelbi_state::atomic_write_private(&self.paired_file(), &bytes).map_err(|e| e.to_string())
    }

    fn write_pairing(&self, pairing: &Pairing) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(pairing).map_err(|e| e.to_string())?;
        shelbi_state::atomic_write_private(&self.pairing_file(&pairing.id), &bytes).map_err(|e| e.to_string())
    }

    /// The paired phones, with when each last connected, by name.
    pub fn list(&self) -> Result<Vec<Phone>, String> {
        let mut phones = self.read_paired()?.phones;
        for phone in &mut phones {
            phone.last_used = std::fs::read_to_string(self.used_file(&phone.id))
                .ok()
                .and_then(|t| DateTime::parse_from_rfc3339(t.trim()).ok())
                .map(|t| t.with_timezone(&Utc));
        }
        phones.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.id.cmp(&b.id)));
        Ok(phones)
    }

    /// Whether `device` is paired. A store that doesn't read counts as no.
    pub fn is_paired(&self, device: &str) -> bool {
        self.read_paired().is_ok_and(|p| p.phones.iter().any(|ph| ph.id == device))
    }

    /// Note that `device` connected now.
    pub fn note_use(&self, device: &str, now: DateTime<Utc>) {
        let _ = shelbi_state::atomic_write_private(&self.used_file(device), now.to_rfc3339().as_bytes());
    }

    /// Block until `device` is no longer paired, looking every `every`.
    pub fn watch(&self, device: &str, every: Duration) {
        while self.is_paired(device) {
            std::thread::sleep(every);
        }
    }

    /// Remove the phone `which` names (its id, or its name ignoring case):
    /// its record, then its key's lines in `authorized_keys`.
    pub fn remove(&self, which: &str) -> Result<Removed, String> {
        self.locked(|| {
            let mut paired = self.read_paired()?;
            let at = find(&paired.phones, which)?;
            let phone = paired.phones.remove(at);
            self.write_paired(&paired)?;
            let _ = std::fs::remove_file(self.used_file(&phone.id));
            let key = PublicKey::parse(&phone.key)?;
            let edit = authorized_keys::edit(&phone.authorized_keys, &[phone_line(&key)], None).map_err(|e| {
                format!(
                    "{} is no longer paired and can't connect, but its key is still in {}: {e}",
                    phone.name,
                    phone.authorized_keys.display()
                )
            })?;
            Ok(Removed { phone, lines: edit.removed })
        })
    }

    /// Show a new code: on Tailscale SSH just the address; otherwise a
    /// one-time key, added to `authorized_keys`.
    pub fn start_pairing(
        &self,
        reach: &Reach,
        runner: &Runner,
        authorized_keys: &Path,
        now: DateTime<Utc>,
    ) -> Result<Started, String> {
        let mut code = PairingCode {
            version: CODE_VERSION,
            machine: reach.machine.clone(),
            user: reach.user.clone(),
            port: reach.port,
            addresses: reach.addresses.clone(),
            host_keys: reach
                .host_keys
                .iter()
                .map(|k| HostKey { kind: k.kind.clone(), fingerprint: k.code_fingerprint() })
                .collect(),
            ..PairingCode::default()
        };
        if reach.tailscale_ssh {
            code.tailscale_ssh = true;
            return Ok(Started { code, pairing: None, tailscale_ssh: true });
        }
        self.sweep(now);
        let id = new_id();
        let key = OneTimeKey::generate(&self.dir.join("keygen").join(&id))?;
        let expires_at = now + chrono::TimeDelta::seconds(CODE_LIFETIME_SECS as i64);
        let accept = runner.argv(&["remote", "pair-accept", &id]);
        let accept: Vec<&str> = accept.iter().map(String::as_str).collect();
        let line = format!(
            "restrict,expiry-time=\"{}\",{} {} {PAIRING_COMMENT}",
            expiry_time(expires_at),
            authorized_keys::command_option(&accept),
            key.public.line()
        );
        let pairing = Pairing {
            id,
            created_at: now,
            expires_at,
            authorized_keys: authorized_keys.to_path_buf(),
            key: key.public.line(),
            line: line.clone(),
            relay: runner.argv(&["relay"]),
            state: PairingState::Waiting,
        };
        self.locked(|| {
            self.write_pairing(&pairing)?;
            authorized_keys::edit(authorized_keys, &[], Some(&line))
                .map_err(|e| format!("couldn't add the code's key to {}: {e}", authorized_keys.display()))?;
            Ok(())
        })?;
        code.one_time_key = Some(key.seed);
        code.expires = expires_at.timestamp().max(0) as u64;
        Ok(Started { code, pairing: Some(pairing), tailscale_ssh: false })
    }

    /// The pairing `id`, as it stands now. One whose time ran out reads as
    /// [`PairingState::Expired`] (and its line is taken out).
    pub fn pairing(&self, id: &str, now: DateTime<Utc>) -> Option<Pairing> {
        let pairing = self.read_pairing(id)?;
        if pairing.state == PairingState::Waiting && now >= pairing.expires_at {
            let _ = self.locked(|| self.finish(id, PairingState::Expired));
            return self.read_pairing(id);
        }
        Some(pairing)
    }

    fn read_pairing(&self, id: &str) -> Option<Pairing> {
        if !valid_id(id) {
            return None;
        }
        serde_json::from_slice(&std::fs::read(self.pairing_file(id)).ok()?).ok()
    }

    /// Close the pairing `id` if a phone hasn't used it: its line comes out.
    pub fn cancel_pairing(&self, id: &str) -> Result<(), String> {
        self.locked(|| self.finish(id, PairingState::Cancelled))
    }

    /// End a waiting pairing as `state`, taking its line out. Under the lock.
    fn finish(&self, id: &str, state: PairingState) -> Result<(), String> {
        let Some(mut pairing) = self.read_pairing(id) else { return Ok(()) };
        if pairing.state != PairingState::Waiting {
            return Ok(());
        }
        let key = PublicKey::parse(&pairing.key)?;
        authorized_keys::edit(&pairing.authorized_keys, &[pairing_line(&key)], None)
            .map_err(|e| format!("couldn't take the code's key out of {}: {e}", pairing.authorized_keys.display()))?;
        pairing.state = state;
        self.write_pairing(&pairing)
    }

    /// End every waiting pairing whose time ran out, and forget finished
    /// ones after a day.
    pub fn sweep(&self, now: DateTime<Utc>) {
        let Ok(entries) = std::fs::read_dir(self.dir.join("pairings")) else { return };
        let ids: Vec<String> = entries
            .filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".json").map(str::to_string))
            .collect();
        let _ = self.locked(|| {
            for id in ids {
                let Some(pairing) = self.read_pairing(&id) else { continue };
                if pairing.state == PairingState::Waiting && now >= pairing.expires_at {
                    let _ = self.finish(&id, PairingState::Expired);
                } else if pairing.state != PairingState::Waiting && now >= pairing.expires_at + KEEP_FINISHED {
                    let _ = std::fs::remove_file(self.pairing_file(&id));
                }
            }
            Ok(())
        });
    }

    /// The pairing command: a phone signed in with the one-time key of
    /// pairing `id` and sent `request`. Puts its key in place of the one-time
    /// key's and records it, or says why not.
    pub fn accept(&self, id: &str, request: &PairRequest, user: &str, now: DateTime<Utc>) -> PairAnswer {
        let answer = self.locked(|| {
            let Some(pairing) = self.read_pairing(id) else {
                return Err("This machine doesn't know this code. Show a new one and scan it.".into());
            };
            match pairing.state {
                PairingState::Waiting if now >= pairing.expires_at => {
                    self.finish(id, PairingState::Expired)?;
                    return Err("This code expired. Show a new one and scan it.".into());
                }
                PairingState::Waiting => {}
                PairingState::Paired { .. } => return Err("This code was already used. Show a new one and scan it.".into()),
                PairingState::Cancelled => return Err("This code was closed on the machine. Show a new one and scan it.".into()),
                PairingState::Expired => return Err("This code expired. Show a new one and scan it.".into()),
            }
            let key = PublicKey::parse_phone_key(&request.key)?;
            let mut paired = self.read_paired()?;
            if let Some(same) = paired.phones.iter().find(|p| PublicKey::parse(&p.key).is_ok_and(|k| k.blob == key.blob)) {
                return Err(format!("This phone is already paired here, as {}.", same.name));
            }
            // sshd uses the first line with a key, so a line added after
            // another one for it would do nothing. Shelbi's own old lines
            // (a remove that couldn't edit the file, a replaced Shelbi home)
            // go in the same edit; a line of the user's stops the pairing,
            // and the code keeps working.
            let present = authorized_keys::lines_of(&pairing.authorized_keys, &key)
                .map_err(|e| format!("Shelbi couldn't read {}: {e}", pairing.authorized_keys.display()))?;
            if present.iter().any(|l| !phone_line(&key).matches(l)) {
                return Err(format!(
                    "This phone's key is already in {} on this machine, in a line Shelbi didn't add. Take that \
                     line out and scan the code again.",
                    pairing.authorized_keys.display()
                ));
            }
            let name = display_name(&request.name);
            let device = unique_id(&name, &paired.phones);
            let relay: Vec<&str> = pairing.relay.iter().map(String::as_str).chain(["--device", &device]).collect();
            let line = format!(
                "restrict,{} {} {PHONE_COMMENT}{device}",
                authorized_keys::command_option(&relay),
                key.line()
            );
            let one_time = PublicKey::parse(&pairing.key)?;
            authorized_keys::edit(&pairing.authorized_keys, &[pairing_line(&one_time), phone_line(&key)], Some(&line))
                .map_err(|e| format!("Shelbi couldn't add this phone's key: {e}"))?;
            paired.phones.push(Phone {
                id: device.clone(),
                name: name.clone(),
                key: key.line(),
                fingerprint: key.fingerprint(),
                paired_at: now,
                authorized_keys: pairing.authorized_keys.clone(),
                line: line.clone(),
                last_used: None,
            });
            if let Err(e) = self.write_paired(&paired) {
                // Without its record the key would open nothing; take it out.
                let _ = authorized_keys::edit(&pairing.authorized_keys, &[phone_line(&key)], None);
                return Err(format!("Shelbi couldn't record this phone: {e}"));
            }
            let mut pairing = pairing;
            pairing.state = PairingState::Paired { device: device.clone(), name, line };
            self.write_pairing(&pairing)?;
            Ok(device)
        });
        match answer {
            Ok(device) => PairAnswer {
                ok: true,
                device,
                user: user.to_string(),
                shelbi_version: env!("CARGO_PKG_VERSION").to_string(),
                ..PairAnswer::default()
            },
            Err(error) => PairAnswer {
                error,
                shelbi_version: env!("CARGO_PKG_VERSION").to_string(),
                ..PairAnswer::default()
            },
        }
    }
}

/// The lines Shelbi wrote for the phone key `key`.
fn phone_line(key: &PublicKey) -> authorized_keys::Ours<'_> {
    authorized_keys::Ours { key, comment: PHONE_COMMENT }
}

/// The lines Shelbi wrote for the one-time key `key`.
fn pairing_line(key: &PublicKey) -> authorized_keys::Ours<'_> {
    authorized_keys::Ours { key, comment: PAIRING_COMMENT }
}

/// The phone `which` names: its id, else its name ignoring case.
fn find(phones: &[Phone], which: &str) -> Result<usize, String> {
    if let Some(at) = phones.iter().position(|p| p.id == which) {
        return Ok(at);
    }
    let named: Vec<usize> = (0..phones.len()).filter(|&i| phones[i].name.eq_ignore_ascii_case(which)).collect();
    match named.as_slice() {
        [at] => Ok(*at),
        [] => Err(format!("No phone named {which} is paired here.")),
        _ => Err(format!("More than one phone is named {which}. Name it by its id.")),
    }
}

/// The name a phone gave, tidied for showing: one line, at most 64 letters.
fn display_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() { "Phone".to_string() } else { name }
}

/// A device id from `name` no other phone has: lowercase letters, digits and
/// dashes ("John's iPhone" is `johns-iphone`, then `johns-iphone-2`).
fn unique_id(name: &str, phones: &[Phone]) -> String {
    let mut base = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            base.push(c);
        } else if c != '\'' && c != '’' && !base.ends_with('-') {
            base.push('-');
        }
    }
    let mut base = base.trim_matches('-').chars().take(32).collect::<String>().trim_end_matches('-').to_string();
    if base.is_empty() {
        base = "phone".into();
    }
    let taken = |id: &str| phones.iter().any(|p| p.id == id);
    if !taken(&base) {
        return base;
    }
    (2..).map(|n| format!("{base}-{n}")).find(|id| !taken(id)).expect("some number is free")
}

/// A pairing's id: 16 hex digits from the clock and the process, which no
/// other pairing here had.
fn new_id() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut h = RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
    h.write_u32(std::process::id());
    format!("{:016x}", h.finish())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// `expiry-time` as sshd reads it: `YYYYMMDDHHMM`, local time (OpenSSH
/// before 8.6 doesn't know the `Z` for UTC). Rounded up to the next minute,
/// so sshd never refuses before Shelbi does.
fn expiry_time(at: DateTime<Utc>) -> String {
    let up = at + chrono::TimeDelta::seconds(59);
    let local = Local.from_utc_datetime(&up.naive_utc());
    local.format("%Y%m%d%H%M").to_string()
}

#[cfg(test)]
mod tests;
