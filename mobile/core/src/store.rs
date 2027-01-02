//! The machines this phone knows, and its few settings.
//!
//! Two small JSON files in a folder the app gives the core. On an iPhone
//! that folder is in Application Support with complete file protection (it
//! can't be read while the phone is locked) and is left out of backups: the
//! keys these records name live in the Secure Enclave and don't travel, so a
//! restored record would be no use anyway.
//!
//! What is kept, per machine: how to reach it (name, user, port, addresses,
//! host keys), the name the machine knows this phone by, the tag of its key
//! in the keystore, when it last answered, and **its last summary**: the
//! machine's counts and its projects' names and counts, so the app can show
//! something while it reconnects. Nothing else from a project is kept: no
//! issue, session, message or error text.
//!
//! Writes go to a temporary file renamed over the old one, so a crash never
//! leaves half a file.
//!
//! A file that was read but doesn't parse is set aside (renamed with
//! `.unreadable`) and the store starts without it. A file that can't be read
//! at all (the phone is locked, so complete file protection keeps it shut) is
//! left alone: the store starts without it, refuses to write over it, and
//! [`Store::reload`] reads it again once the app is in front. Settings that
//! can't be read mean the app lock is on.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::hostkey::KnownKey;

const MACHINES: &str = "machines.json";
const SETTINGS: &str = "settings.json";
/// The format of `machines.json`. A newer one than this build reads is read
/// as far as it can be and left alone, never set aside or overwritten.
const FORMAT: u32 = 1;

/// One machine, as the phone keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    /// The phone's own id for it.
    pub id: String,
    /// Its name, to show (from the code, or the machine's own answer).
    pub name: String,
    /// Who to sign in as.
    pub user: String,
    pub port: u16,
    /// Where it can be reached, best first.
    pub addresses: Vec<String>,
    /// The only host keys it may present.
    pub host_keys: Vec<KnownKey>,
    /// On Tailscale SSH: sign in with no key, by tailnet identity.
    #[serde(default)]
    pub tailscale_ssh: bool,
    /// The name the machine knows this phone by (its `--device`). Empty on
    /// Tailscale SSH.
    #[serde(default)]
    pub device: String,
    /// This machine's key in the keystore. Empty on Tailscale SSH.
    #[serde(default)]
    pub key_tag: String,
    /// That key's public half, as an OpenSSH line.
    #[serde(default)]
    pub public_key: String,
    /// When it was added, Unix seconds.
    #[serde(default)]
    pub added_at: i64,
    /// When it last answered, Unix seconds.
    #[serde(default)]
    pub last_answered: Option<i64>,
    /// The address it last answered at.
    #[serde(default)]
    pub last_address: Option<String>,
    /// Its Shelbi version, as it last said.
    #[serde(default)]
    pub shelbi_version: Option<String>,
    /// Its last summary.
    #[serde(default)]
    pub summary: Option<Summary>,
}

/// A machine's last summary: counts and project names, nothing more.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Summary {
    /// When it was read, Unix seconds.
    pub at: i64,
    #[serde(default)]
    pub daemon_running: bool,
    #[serde(default)]
    pub working: u32,
    #[serde(default)]
    pub needs_you: u32,
    #[serde(default)]
    pub projects: Vec<ProjectSummary>,
}

/// One project in a summary.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProjectSummary {
    pub name: String,
    #[serde(default)]
    pub label: String,
    /// `off`, `on` or `paused`.
    #[serde(default)]
    pub zen: String,
    #[serde(default)]
    pub working: u32,
    #[serde(default)]
    pub needs_you: u32,
    #[serde(default)]
    pub in_review: u32,
    #[serde(default)]
    pub running_jobs: u32,
    /// The project couldn't be read on the machine. Only that it happened is
    /// kept, not why.
    #[serde(default)]
    pub unreadable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct MachinesFile {
    format: u32,
    #[serde(default)]
    machines: Vec<Machine>,
}

/// The phone's settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// Ask for Face ID, Touch ID or the passcode when the app opens. On by
    /// default.
    #[serde(default = "yes")]
    pub app_lock: bool,
}

fn yes() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Settings { app_lock: true }
    }
}

/// The store.
#[derive(Debug)]
pub struct Store {
    dir: PathBuf,
    machines: Vec<Machine>,
    settings: Settings,
    /// `machines.json` is from a newer app: read it, never write it.
    read_only: bool,
    /// `machines.json` is there but couldn't be read (the phone was locked):
    /// don't write over it, and read it again in [`Store::reload`].
    machines_unread: bool,
    /// The same for `settings.json`.
    settings_unread: bool,
}

/// What reading one file found.
enum Found<T> {
    /// It isn't there.
    Missing,
    Read(T),
    /// It was read and doesn't parse: it was set aside.
    Damaged,
    /// It couldn't be read. It is left as it is.
    Unreadable,
}

impl Store {
    /// Open the store in `dir`, making the folder if it isn't there.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Store, CoreError> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir).map_err(CoreError::storage)?;
        let mut store = Store {
            dir,
            machines: Vec::new(),
            settings: Settings::default(),
            read_only: false,
            machines_unread: false,
            settings_unread: false,
        };
        store.read_machines();
        store.read_settings();
        Ok(store)
    }

    /// Read again whatever couldn't be read before (the app is in front, so
    /// the phone is unlocked). Answers whether anything was read.
    pub fn reload(&mut self) -> bool {
        let mut read = false;
        if self.machines_unread {
            self.read_machines();
            read |= !self.machines_unread;
        }
        if self.settings_unread {
            self.read_settings();
            read |= !self.settings_unread;
        }
        read
    }

    /// Something couldn't be read yet.
    pub fn is_partly_unread(&self) -> bool {
        self.machines_unread || self.settings_unread
    }

    fn read_machines(&mut self) {
        let path = self.dir.join(MACHINES);
        self.machines_unread = false;
        self.read_only = false;
        self.machines = match read_machines_file(&path) {
            Found::Missing | Found::Damaged => Vec::new(),
            Found::Unreadable => {
                self.machines_unread = true;
                Vec::new()
            }
            Found::Read((format, machines)) => {
                self.read_only = format > FORMAT;
                machines
            }
        };
    }

    fn read_settings(&mut self) {
        let path = self.dir.join(SETTINGS);
        self.settings_unread = false;
        self.settings = match read_file(&path) {
            Found::Read(bytes) => match serde_json::from_slice(&bytes) {
                Ok(settings) => settings,
                Err(_) => {
                    set_aside(&path);
                    Settings::default()
                }
            },
            Found::Unreadable => {
                self.settings_unread = true;
                Settings::default()
            }
            Found::Missing | Found::Damaged => Settings::default(),
        };
    }

    pub fn machines(&self) -> &[Machine] {
        &self.machines
    }

    pub fn get(&self, id: &str) -> Option<&Machine> {
        self.machines.iter().find(|m| m.id == id)
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Change a machine and save.
    pub fn update(&mut self, id: &str, change: impl FnOnce(&mut Machine)) -> Result<(), CoreError> {
        let Some(m) = self.machines.iter_mut().find(|m| m.id == id) else {
            return Err(CoreError::NoSuchMachine);
        };
        change(m);
        self.save_machines()
    }

    /// Add a machine and save. Its id is made unique first.
    pub fn add(&mut self, machine: Machine) -> Result<String, CoreError> {
        self.add_replacing(machine, None).map(|(id, _)| id)
    }

    /// Add a machine in place of `old` (when it is there), in one write: if
    /// the write fails, neither changes. Answers the new machine's id and the
    /// one it replaced.
    pub fn add_replacing(
        &mut self,
        mut machine: Machine,
        old: Option<&str>,
    ) -> Result<(String, Option<Machine>), CoreError> {
        let before = self.machines.clone();
        let at = old.and_then(|id| self.machines.iter().position(|m| m.id == id));
        let replaced = at.map(|at| self.machines.remove(at));
        machine.id = self.new_id(&machine.name);
        let id = machine.id.clone();
        match at {
            Some(at) => self.machines.insert(at, machine),
            None => self.machines.push(machine),
        }
        if let Err(e) = self.save_machines() {
            self.machines = before;
            return Err(e);
        }
        Ok((id, replaced))
    }

    /// Take a machine out and save. Answers what it was.
    pub fn remove(&mut self, id: &str) -> Result<Machine, CoreError> {
        let at = self
            .machines
            .iter()
            .position(|m| m.id == id)
            .ok_or(CoreError::NoSuchMachine)?;
        let machine = self.machines.remove(at);
        if let Err(e) = self.save_machines() {
            self.machines.insert(at, machine);
            return Err(e);
        }
        Ok(machine)
    }

    pub fn set_app_lock(&mut self, on: bool) -> Result<(), CoreError> {
        if self.settings_unread {
            return Err(unread_error());
        }
        let mut settings = self.settings.clone();
        settings.app_lock = on;
        write_json(&self.dir.join(SETTINGS), &settings)?;
        self.settings = settings;
        Ok(())
    }

    fn save_machines(&self) -> Result<(), CoreError> {
        if self.machines_unread {
            return Err(unread_error());
        }
        if self.read_only {
            return Err(CoreError::Storage {
                message: "A newer Shelbi Remote saved this phone's machines. Update the app to change them.".into(),
            });
        }
        write_json(
            &self.dir.join(MACHINES),
            &MachinesFile {
                format: FORMAT,
                machines: self.machines.clone(),
            },
        )
    }

    /// A lowercase id from `name`, unique among the machines.
    fn new_id(&self, name: &str) -> String {
        let mut base: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect::<String>()
            .split('-')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        if base.is_empty() {
            base = "machine".into();
        }
        let mut id = base.clone();
        let mut n = 2;
        while self.machines.iter().any(|m| m.id == id) {
            id = format!("{base}-{n}");
            n += 1;
        }
        id
    }
}

fn unread_error() -> CoreError {
    CoreError::Storage {
        message: "Shelbi Remote can't read what it keeps on this phone while the phone is locked. Unlock it and try \
                  again."
            .into(),
    }
}

fn read_file(path: &Path) -> Found<Vec<u8>> {
    match std::fs::read(path) {
        Ok(bytes) => Found::Read(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Found::Missing,
        Err(_) => Found::Unreadable,
    }
}

/// `machines.json`: its format, read first, then its machines. One from a
/// newer app keeps whichever machines read here and is never set aside.
fn read_machines_file(path: &Path) -> Found<(u32, Vec<Machine>)> {
    #[derive(Deserialize)]
    struct Head {
        format: u32,
    }
    #[derive(Deserialize)]
    struct Loose {
        #[serde(default)]
        machines: Vec<serde_json::Value>,
    }
    let bytes = match read_file(path) {
        Found::Read(bytes) => bytes,
        Found::Missing => return Found::Missing,
        Found::Unreadable | Found::Damaged => return Found::Unreadable,
    };
    match serde_json::from_slice::<Head>(&bytes) {
        Ok(head) if head.format > FORMAT => {
            let machines = serde_json::from_slice::<Loose>(&bytes)
                .map(|l| {
                    l.machines
                        .into_iter()
                        .filter_map(|m| serde_json::from_value(m).ok())
                        .collect()
                })
                .unwrap_or_default();
            Found::Read((head.format, machines))
        }
        Ok(head) => match serde_json::from_slice::<MachinesFile>(&bytes) {
            Ok(file) => Found::Read((head.format, file.machines)),
            Err(_) => {
                set_aside(path);
                Found::Damaged
            }
        },
        Err(_) => {
            set_aside(path);
            Found::Damaged
        }
    }
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), CoreError> {
    let bytes = serde_json::to_vec_pretty(value).map_err(CoreError::storage)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes).map_err(CoreError::storage)?;
    std::fs::rename(&tmp, path).map_err(CoreError::storage)
}

fn set_aside(path: &Path) {
    let _ = std::fs::rename(path, path.with_extension("json.unreadable"));
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn machine(name: &str) -> Machine {
        Machine {
            id: String::new(),
            name: name.into(),
            user: "sam".into(),
            port: 22,
            addresses: vec!["studio.local".into()],
            host_keys: vec![KnownKey {
                kind: "ssh-ed25519".into(),
                fingerprint: "abc".into(),
            }],
            tailscale_ssh: false,
            device: "iphone".into(),
            key_tag: "k1".into(),
            public_key: String::new(),
            added_at: 1,
            last_answered: None,
            last_address: None,
            shelbi_version: None,
            summary: None,
        }
    }

    #[test]
    fn machines_and_settings_survive_a_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        assert!(store.settings().app_lock, "the lock is on by default");
        let a = store.add(machine("Studio")).unwrap();
        let b = store.add(machine("studio")).unwrap();
        assert_eq!((a.as_str(), b.as_str()), ("studio", "studio-2"));
        store.update(&a, |m| m.last_answered = Some(42)).unwrap();
        store.set_app_lock(false).unwrap();

        let again = Store::open(dir.path()).unwrap();
        assert_eq!(again.machines().len(), 2);
        assert_eq!(again.get("studio").unwrap().last_answered, Some(42));
        assert!(!again.settings().app_lock);

        let mut again = again;
        assert_eq!(again.remove("studio").unwrap().name, "Studio");
        assert_eq!(Store::open(dir.path()).unwrap().machines().len(), 1);
    }

    #[test]
    fn a_file_that_doesnt_read_is_set_aside_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(MACHINES), "{not json").unwrap();
        let store = Store::open(dir.path()).unwrap();
        assert!(store.machines().is_empty());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("machines.json.unreadable")).unwrap(),
            "{not json"
        );
    }

    #[test]
    fn a_newer_apps_file_is_read_but_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let newer =
            serde_json::json!({ "format": 99, "machines": [machine("devbox")], "later": true });
        std::fs::write(dir.path().join(MACHINES), newer.to_string()).unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        assert_eq!(store.machines().len(), 1);
        assert!(matches!(
            store.add(machine("other")),
            Err(CoreError::Storage { .. })
        ));
        let kept: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.path().join(MACHINES)).unwrap()).unwrap();
        assert_eq!(kept["format"], 99);
    }

    #[test]
    fn a_newer_apps_file_whose_machines_dont_read_here_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut later = serde_json::to_value(machine("devbox")).unwrap();
        later["port"] = serde_json::json!("twenty-two");
        let newer = serde_json::json!({
            "format": 99,
            "machines": [later, machine("studio")],
        })
        .to_string();
        std::fs::write(dir.path().join(MACHINES), &newer).unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let names: Vec<_> = store.machines().iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["studio"], "what reads here is shown");
        assert!(store.add(machine("other")).is_err());
        assert!(!dir.path().join("machines.json.unreadable").exists());
        assert_eq!(
            std::fs::read_to_string(dir.path().join(MACHINES)).unwrap(),
            newer
        );

        // Not even machines that parse at all: still left alone.
        std::fs::write(dir.path().join(MACHINES), r#"{"format":99,"machines":{}}"#).unwrap();
        assert!(Store::open(dir.path()).unwrap().machines().is_empty());
        assert!(!dir.path().join("machines.json.unreadable").exists());
    }

    #[test]
    fn settings_that_dont_parse_are_set_aside_and_the_lock_is_on() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(SETTINGS), "app_lock: no").unwrap();
        let store = Store::open(dir.path()).unwrap();
        assert!(store.settings().app_lock);
        assert!(dir.path().join("settings.json.unreadable").exists());
    }

    /// Makes `path` unreadable for the rest of its scope, as complete file
    /// protection does while the phone is locked. `None` when it stays
    /// readable anyway (running as root).
    #[cfg(unix)]
    fn shut(path: &Path) -> Option<impl Drop> {
        use std::os::unix::fs::PermissionsExt;
        struct Reopen(PathBuf);
        impl Drop for Reopen {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o600));
            }
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let guard = Reopen(path.to_path_buf());
        std::fs::read(path).is_err().then_some(guard)
    }

    #[cfg(unix)]
    #[test]
    fn files_that_cant_be_read_while_locked_are_kept_and_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        store.add(machine("Studio")).unwrap();
        store.set_app_lock(false).unwrap();
        let machines = std::fs::read(dir.path().join(MACHINES)).unwrap();
        let settings = std::fs::read(dir.path().join(SETTINGS)).unwrap();

        let Some(m) = shut(&dir.path().join(MACHINES)) else {
            return;
        };
        let Some(s) = shut(&dir.path().join(SETTINGS)) else {
            return;
        };
        let mut locked = Store::open(dir.path()).unwrap();
        assert!(locked.machines().is_empty());
        assert!(
            locked.settings().app_lock,
            "settings that can't be read mean the lock is on"
        );
        assert!(locked.is_partly_unread());
        assert!(!locked.reload(), "still shut");
        assert!(matches!(
            locked.add(machine("devbox")),
            Err(CoreError::Storage { .. })
        ));
        assert!(locked.set_app_lock(true).is_err());
        drop((m, s));
        assert!(!dir.path().join("machines.json.unreadable").exists());
        assert!(!dir.path().join("settings.json.unreadable").exists());
        assert_eq!(std::fs::read(dir.path().join(MACHINES)).unwrap(), machines);
        assert_eq!(std::fs::read(dir.path().join(SETTINGS)).unwrap(), settings);

        assert!(locked.reload(), "in front, the files read");
        assert!(!locked.is_partly_unread());
        assert_eq!(locked.machines().len(), 1);
        assert!(!locked.settings().app_lock);
        locked.add(machine("devbox")).unwrap();
        assert!(!locked.reload(), "nothing left to read");
    }

    #[test]
    fn a_replacement_takes_the_old_ones_place_in_one_write() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        store.add(machine("Studio")).unwrap();
        store.add(machine("devbox")).unwrap();
        let (id, old) = store
            .add_replacing(machine("Studio"), Some("studio"))
            .unwrap();
        assert_eq!(id, "studio");
        assert_eq!(old.unwrap().id, "studio");
        let ids: Vec<_> = Store::open(dir.path())
            .unwrap()
            .machines()
            .iter()
            .map(|m| m.id.clone())
            .collect();
        assert_eq!(ids, ["studio", "devbox"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_replacement_that_cant_be_saved_keeps_the_old_one() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        store.add(machine("Studio")).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        let failed = store.add_replacing(machine("Studio Two"), Some("studio"));
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        if failed.is_ok() {
            return; // root writes anyway
        }
        let ids: Vec<_> = store.machines().iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["studio"]);
        assert_eq!(Store::open(dir.path()).unwrap().machines().len(), 1);
    }
}
