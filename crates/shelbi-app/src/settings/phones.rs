//! Settings ▸ Phones: the phones paired with this computer (Shelbi Remote),
//! Add Phone's code, and Remove. Both clients draw this model; the work is
//! [`crate::phones`]'.
//!
//! ```text
//!  Phones
//!  Phones paired with this Mac, for Shelbi Remote.        [ Add Phone ]
//!  John's iPhone   last used 5m ago    SHA256:aVMc…       [ Remove ]
//!
//! +--------------------------------------+
//! | Add Phone                            |
//! |   ##### # ####    Scan this with     |
//! |   # ### # # ##    Shelbi Remote.     |
//! |   ### # #### #    Works for 10 min   |
//! |  you@devbox · port 22                |
//! |  This lets the phone control Shelbi  |
//! |  and its shells on this machine.     |
//! |                          [ Cancel ]  |
//! +--------------------------------------+
//! ```
//!
//! The page's reads and writes block (they run `tailscale`, `ssh-keyscan`,
//! `ssh-keygen` and edit `authorized_keys`), so the page queues
//! [`PhonesWork`] and a client runs it off its UI thread
//! ([`PhonesWork::run`]), handing each [`PhonesDone`] back. While a code is
//! shown, [`PhonesPage::tick`] asks about it every second until a phone uses
//! it or it expires. Closing the dialog before then takes the code's key out
//! again.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};

use crate::phones::qr::Qr;
use crate::phones::reach::{Ask, Reach, ReachError};
use crate::phones::{authorized_keys, Pairing, PairingState, Phone, Phones, Removed, Runner, Started};

/// The page's intro.
pub const INTRO: &str = if cfg!(target_os = "macos") {
    "Phones paired with this Mac, for Shelbi Remote. A paired phone can control Shelbi and its shells here."
} else {
    "Phones paired with this computer, for Shelbi Remote. A paired phone can control Shelbi and its shells here."
};
/// The button that shows a code.
pub const ADD: &str = "Add Phone";
/// With no phone paired.
pub const NONE: &str = "No phones are paired.";
/// The dialog's title.
pub const DIALOG_TITLE: &str = "Add Phone";
/// What to do with the code.
pub const SCAN: &str = "Scan this with Shelbi Remote.";
/// What pairing allows.
pub const POWER: &str = "This lets the phone control Shelbi and its shells on this machine.";
/// While the code is being made.
pub const STARTING: &str = "Making a code…";
/// The dialog's buttons.
pub const CANCEL: &str = "Cancel";
pub const DONE: &str = "Done";
/// A row's button, and its confirmation.
pub const REMOVE: &str = "Remove";
pub const CONFIRM_REMOVE: &str = "Remove it";
pub const KEEP: &str = "Keep";
/// Under a Tailscale SSH code.
pub const TAILSCALE_SSH: &str = "This machine is on Tailscale SSH, which doesn't read authorized_keys, so there's no \
     key to add: the phone signs in with your tailnet identity, and Tailscale's rules decide what it can run.";
/// How often a shown code is asked about.
pub const POLL_EVERY: Duration = Duration::from_secs(1);

/// Where the page's work runs: this computer's phones, its `shelbi`, and
/// its `authorized_keys`.
#[derive(Debug, Clone)]
pub struct PhonesEnv {
    pub phones: Phones,
    pub runner: Runner,
    pub authorized_keys: PathBuf,
    /// What a code looks for.
    pub ask: Ask,
}

impl PhonesEnv {
    /// This computer's, with `shelbi` the binary a phone's line runs (the
    /// CLI, not the desktop app).
    pub fn live(shelbi: PathBuf) -> Result<PhonesEnv, String> {
        let home = shelbi_state::shelbi_home().map_err(|e| e.to_string())?;
        Ok(PhonesEnv {
            phones: Phones::in_home(&home),
            runner: Runner::new(shelbi, &home),
            authorized_keys: authorized_keys::default_path().ok_or("HOME isn't set, so there's no authorized_keys")?,
            ask: Ask::default(),
        })
    }
}

/// A read or write the page asked for, to run off the UI thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhonesWork {
    /// Read the paired phones.
    List,
    /// Look at this machine and show a code.
    Start,
    /// How the code of pairing `id` stands.
    Poll(String),
    /// Close the code of pairing `id`.
    Cancel(String),
    /// Remove the phone `id`.
    Remove(String),
}

/// What a piece of [`PhonesWork`] came back with.
#[derive(Debug, Clone)]
pub enum PhonesDone {
    Listed(Result<Vec<Phone>, String>),
    Started(Result<Box<Started>, ReachError>),
    Polled(String, Option<Pairing>),
    Cancelled(Result<(), String>),
    Removed(Result<Removed, String>),
}

impl PhonesWork {
    /// Do it. Blocks: `Start` runs `tailscale`, `ssh-keyscan` and
    /// `ssh-keygen`.
    pub fn run(self, env: &PhonesEnv) -> PhonesDone {
        self.run_at(env, Utc::now(), || Reach::discover(&env.ask))
    }

    /// [`PhonesWork::run`] at `now`, with `reach` looking at the machine.
    pub fn run_at(
        self,
        env: &PhonesEnv,
        now: DateTime<Utc>,
        reach: impl FnOnce() -> Result<Reach, ReachError>,
    ) -> PhonesDone {
        match self {
            PhonesWork::List => {
                env.phones.sweep(now);
                PhonesDone::Listed(env.phones.list())
            }
            PhonesWork::Start => PhonesDone::Started(reach().and_then(|reach| {
                env.phones
                    .start_pairing(&reach, &env.runner, &env.authorized_keys, now)
                    .map(Box::new)
                    .map_err(|message| ReachError { message, link: None })
            })),
            PhonesWork::Poll(id) => {
                let pairing = env.phones.pairing(&id, now);
                PhonesDone::Polled(id, pairing)
            }
            PhonesWork::Cancel(id) => PhonesDone::Cancelled(env.phones.cancel_pairing(&id)),
            PhonesWork::Remove(id) => PhonesDone::Removed(env.phones.remove(&id)),
        }
    }
}

/// The paired phones, as last read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum List {
    #[default]
    Loading,
    Shown(Vec<Phone>),
    Failed(String),
}

/// The Add Phone dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dialog {
    /// Looking at the machine and making the code.
    Starting,
    /// The code, shown.
    Showing(Box<Code>),
    /// A phone used it.
    Paired { name: String, line: String, authorized_keys: PathBuf },
    /// No code: why, and where to fix it.
    Failed { message: String, link: Option<String> },
    /// The code expired, and its key is out again.
    Expired,
}

/// A code on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Code {
    pub qr: Qr,
    /// The code's text (a `shelbi-remote://` link), for Copy.
    pub url: String,
    /// "you@devbox · port 22".
    pub summary: String,
    /// The pairing it waits on. `None` on Tailscale SSH.
    pub pairing: Option<String>,
    /// The one-time key's line in `authorized_keys`, shown.
    pub line: Option<String>,
    pub authorized_keys: PathBuf,
    pub expires_at: Option<DateTime<Utc>>,
    pub tailscale_ssh: bool,
}

impl Code {
    /// "Works for 10 min", counting down. `None` without an expiry.
    pub fn remaining(&self, now: DateTime<Utc>) -> Option<String> {
        let left = (self.expires_at? - now).num_seconds().max(0);
        Some(if left >= 60 { format!("Works for {} min", (left + 59) / 60) } else { format!("Works for {left} s") })
    }

    /// Where the one-time key's line went, and the line: "Added to
    /// ~/.ssh/authorized_keys until a phone uses it or it expires:".
    pub fn line_note(&self) -> Option<String> {
        self.line.as_ref()?;
        Some(format!("Added to {} until a phone uses it or it expires:", tilde(&self.authorized_keys)))
    }
}

/// `path` with the home folder as `~`.
pub fn tilde(path: &std::path::Path) -> String {
    match std::env::var_os("HOME").map(PathBuf::from) {
        Some(home) if !home.as_os_str().is_empty() => match path.strip_prefix(&home) {
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => path.display().to_string(),
        },
        _ => path.display().to_string(),
    }
}

/// What a row of the page is, in order: Add Phone, then each phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    Add,
    Phone(usize),
}

/// Settings ▸ Phones.
#[derive(Debug, Default)]
pub struct PhonesPage {
    list: List,
    cursor: usize,
    /// The phone whose Remove waits for a yes.
    confirm: Option<String>,
    dialog: Option<Dialog>,
    work: Vec<PhonesWork>,
    /// A read of the list is out.
    listing: bool,
    last_poll: Option<Instant>,
    /// Said after a removal, or why one failed.
    notice: Option<String>,
}

impl PhonesPage {
    /// The page is shown: read the list again.
    pub fn visit(&mut self) {
        if !self.listing {
            self.listing = true;
            self.work.push(PhonesWork::List);
        }
    }

    pub fn list(&self) -> &List {
        &self.list
    }

    pub fn phones(&self) -> &[Phone] {
        match &self.list {
            List::Shown(phones) => phones,
            _ => &[],
        }
    }

    pub fn dialog(&self) -> Option<&Dialog> {
        self.dialog.as_ref()
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// The phone whose Remove waits for a yes.
    pub fn confirming(&self) -> Option<&str> {
        self.confirm.as_deref()
    }

    /// The page's rows, in order.
    pub fn items(&self) -> Vec<Item> {
        std::iter::once(Item::Add).chain((0..self.phones().len()).map(Item::Phone)).collect()
    }

    pub fn cursor(&self) -> usize {
        self.cursor.min(self.items().len().saturating_sub(1))
    }

    pub fn item(&self) -> Item {
        self.items()[self.cursor()]
    }

    /// Move the selection one row.
    pub fn step(&mut self, down: bool) {
        let last = self.items().len().saturating_sub(1);
        self.cursor = if down { (self.cursor() + 1).min(last) } else { self.cursor().saturating_sub(1) };
        self.confirm = None;
    }

    /// Select row `at`.
    pub fn select(&mut self, at: usize) {
        self.cursor = at.min(self.items().len().saturating_sub(1));
    }

    /// Enter on the selected row: Add Phone, or a phone's Remove (asked
    /// first, then done).
    pub fn activate(&mut self) {
        match self.item() {
            Item::Add => self.add_phone(),
            Item::Phone(i) => {
                let id = self.phones()[i].id.clone();
                if self.confirm.as_deref() == Some(id.as_str()) {
                    self.confirm_remove();
                } else {
                    self.ask_remove(&id);
                }
            }
        }
    }

    /// Open Add Phone: a code is made.
    pub fn add_phone(&mut self) {
        if self.dialog.is_some() {
            return;
        }
        self.notice = None;
        self.confirm = None;
        self.dialog = Some(Dialog::Starting);
        self.work.push(PhonesWork::Start);
    }

    /// Close the dialog (Cancel, Done, Esc). A code no phone used is closed:
    /// its key comes out again.
    pub fn close_dialog(&mut self) {
        if let Some(Dialog::Showing(code)) = self.dialog.take() {
            if let Some(id) = code.pairing {
                self.work.push(PhonesWork::Cancel(id));
            }
        }
        self.last_poll = None;
        self.visit();
    }

    /// Ask before removing phone `id`.
    pub fn ask_remove(&mut self, id: &str) {
        self.notice = None;
        self.confirm = Some(id.to_string());
        if let Some(at) = self.phones().iter().position(|p| p.id == id) {
            self.cursor = at + 1;
        }
    }

    /// Remove the phone asked about.
    pub fn confirm_remove(&mut self) {
        if let Some(id) = self.confirm.take() {
            self.work.push(PhonesWork::Remove(id));
        }
    }

    /// Don't remove it.
    pub fn keep(&mut self) {
        self.confirm = None;
    }

    /// Esc: the question, else the dialog, goes. Whether it took it.
    pub fn back(&mut self) -> bool {
        if self.confirm.take().is_some() {
            return true;
        }
        if self.dialog.is_some() {
            self.close_dialog();
            return true;
        }
        false
    }

    /// Time passes: ask about a shown code once a second. Whether work is
    /// due now.
    pub fn tick(&mut self, now: Instant) -> bool {
        if let Some(Dialog::Showing(code)) = &self.dialog {
            if let Some(id) = &code.pairing {
                let queued = self.work.iter().any(|w| matches!(w, PhonesWork::Poll(_)));
                if !queued && self.last_poll.is_none_or(|at| now.duration_since(at) >= POLL_EVERY) {
                    self.last_poll = Some(now);
                    self.work.push(PhonesWork::Poll(id.clone()));
                }
            }
        }
        self.work_due()
    }

    /// Whether the dialog waits on a phone (a client keeps ticking).
    pub fn waiting(&self) -> bool {
        matches!(&self.dialog, Some(Dialog::Showing(code)) if code.pairing.is_some())
    }

    pub fn work_due(&self) -> bool {
        !self.work.is_empty()
    }

    pub fn take_work(&mut self) -> Vec<PhonesWork> {
        std::mem::take(&mut self.work)
    }

    /// A piece of work came back.
    pub fn done(&mut self, done: PhonesDone) {
        match done {
            PhonesDone::Listed(read) => {
                self.listing = false;
                self.list = match read {
                    Ok(phones) => List::Shown(phones),
                    Err(e) => List::Failed(e),
                };
                if self.confirm.as_ref().is_some_and(|id| !self.phones().iter().any(|p| &p.id == id)) {
                    self.confirm = None;
                }
            }
            PhonesDone::Started(started) => {
                if self.dialog != Some(Dialog::Starting) {
                    // Closed while it was made: close the code too.
                    if let Ok(started) = started {
                        if let Some(pairing) = started.pairing {
                            self.work.push(PhonesWork::Cancel(pairing.id));
                        }
                    }
                    return;
                }
                self.dialog = Some(match started {
                    Ok(started) => match Qr::new(&started.url()) {
                        Ok(qr) => Dialog::Showing(Box::new(Code {
                            qr,
                            url: started.url(),
                            summary: format!(
                                "{}@{} · port {}",
                                started.code.user, started.code.machine, started.code.port
                            ),
                            pairing: started.pairing.as_ref().map(|p| p.id.clone()),
                            line: started.pairing.as_ref().map(|p| p.line.clone()),
                            authorized_keys: started
                                .pairing
                                .as_ref()
                                .map(|p| p.authorized_keys.clone())
                                .unwrap_or_default(),
                            expires_at: started.pairing.as_ref().map(|p| p.expires_at),
                            tailscale_ssh: started.tailscale_ssh,
                        })),
                        Err(message) => {
                            if let Some(pairing) = started.pairing {
                                self.work.push(PhonesWork::Cancel(pairing.id));
                            }
                            Dialog::Failed { message, link: None }
                        }
                    },
                    Err(e) => Dialog::Failed { message: e.message, link: e.link },
                });
            }
            PhonesDone::Polled(id, pairing) => {
                let Some(Dialog::Showing(code)) = &self.dialog else { return };
                if code.pairing.as_deref() != Some(id.as_str()) {
                    return;
                }
                match pairing.map(|p| p.state) {
                    Some(PairingState::Waiting) => {}
                    Some(PairingState::Paired { name, line, .. }) => {
                        let authorized_keys = code.authorized_keys.clone();
                        self.dialog = Some(Dialog::Paired { name, line, authorized_keys });
                        self.visit();
                    }
                    Some(PairingState::Expired) => self.dialog = Some(Dialog::Expired),
                    Some(PairingState::Cancelled) | None => self.dialog = None,
                }
            }
            PhonesDone::Cancelled(result) => {
                if let Err(e) = result {
                    self.notice = Some(e);
                }
            }
            PhonesDone::Removed(result) => {
                self.notice = Some(match result {
                    Ok(removed) => format!("Removed {}. Its open connections have ended.", removed.phone.name),
                    Err(e) => e,
                });
                self.visit();
            }
        }
    }
}

/// "last used 5m ago", "never used".
pub fn last_used(phone: &Phone, now: DateTime<Utc>) -> String {
    let Some(at) = phone.last_used else { return "never used".into() };
    let secs = (now - at).num_seconds().max(0);
    match secs {
        0..60 => "last used just now".into(),
        60..3600 => format!("last used {}m ago", secs / 60),
        3600..86400 => format!("last used {}h ago", secs / 3600),
        _ => format!("last used {}d ago", secs / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phones::keys::PublicKey;

    const HOST: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHiAbzKNxF6x7MyV7msAbTEysb9hlnTAGx0Bq5N6xYPH";

    fn env(dir: &std::path::Path) -> PhonesEnv {
        PhonesEnv {
            phones: Phones::in_home(&dir.join("shelbi")),
            runner: Runner { shelbi: "/bin/shelbi".into(), home: Some(dir.join("shelbi")) },
            authorized_keys: dir.join("authorized_keys"),
            ask: Ask::default(),
        }
    }

    fn reach(tailscale_ssh: bool) -> Result<Reach, ReachError> {
        Ok(Reach {
            machine: "devbox".into(),
            user: "jlong".into(),
            port: 22,
            addresses: vec!["10.0.0.2".into()],
            host_keys: vec![PublicKey::parse(HOST).unwrap()],
            tailscale_ssh,
        })
    }

    fn have_ssh_keygen() -> bool {
        shelbi_core::platform::command("ssh-keygen").arg("-?").output().is_ok()
    }

    /// Run the page's work until it has none.
    fn drain(page: &mut PhonesPage, env: &PhonesEnv, now: DateTime<Utc>) {
        while page.work_due() {
            for work in page.take_work() {
                page.done(work.run_at(env, now, || reach(false)));
            }
        }
    }

    #[test]
    fn add_phone_shows_a_code_and_closing_it_takes_the_key_out() {
        if !have_ssh_keygen() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let env = env(dir.path());
        let now = Utc::now();
        let mut page = PhonesPage::default();
        page.visit();
        drain(&mut page, &env, now);
        assert_eq!(page.list(), &List::Shown(vec![]));
        assert_eq!(page.items(), vec![Item::Add]);

        page.activate();
        assert_eq!(page.dialog(), Some(&Dialog::Starting));
        drain(&mut page, &env, now);
        let Some(Dialog::Showing(code)) = page.dialog() else { panic!("{:?}", page.dialog()) };
        assert_eq!(code.summary, "jlong@devbox · port 22");
        assert_eq!(code.remaining(now).as_deref(), Some("Works for 10 min"));
        assert!(code.line.as_ref().unwrap().ends_with("shelbi-pairing"));
        assert!(std::fs::read_to_string(&env.authorized_keys).unwrap().contains("shelbi-pairing"));

        // Asked about once a second while shown.
        let t = Instant::now();
        assert!(page.tick(t));
        assert!(matches!(page.take_work().as_slice(), [PhonesWork::Poll(_)]));
        assert!(!page.tick(t + Duration::from_millis(500)));
        assert!(page.tick(t + Duration::from_secs(1)));
        page.take_work();

        assert!(page.back());
        assert!(page.dialog().is_none());
        drain(&mut page, &env, now);
        assert_eq!(std::fs::read_to_string(&env.authorized_keys).unwrap(), "");
    }

    #[test]
    fn a_used_code_says_who_paired_and_a_phone_is_removed_after_a_yes() {
        if !have_ssh_keygen() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let env = env(dir.path());
        let now = Utc::now();
        let mut page = PhonesPage::default();
        page.add_phone();
        drain(&mut page, &env, now);
        let Some(Dialog::Showing(code)) = page.dialog().cloned() else { panic!() };
        let id = code.pairing.clone().unwrap();
        let request =
            shelbi_remote_api::pairing::PairRequest { name: "Test Phone".into(), key: HOST.replace("xYPH", "xYPA") };
        assert!(env.phones.accept(&id, &request, "jlong", now).ok);
        page.tick(Instant::now());
        drain(&mut page, &env, now);
        assert!(matches!(page.dialog(), Some(Dialog::Paired { name, .. }) if name == "Test Phone"));
        assert_eq!(page.items(), vec![Item::Add, Item::Phone(0)]);
        page.close_dialog();
        drain(&mut page, &env, now);

        page.step(true);
        page.activate();
        assert_eq!(page.confirming(), Some("test-phone"));
        assert!(page.back(), "Esc keeps it");
        assert_eq!(page.confirming(), None);
        page.activate();
        page.activate();
        drain(&mut page, &env, now);
        assert_eq!(page.notice(), Some("Removed Test Phone. Its open connections have ended."));
        assert_eq!(page.items(), vec![Item::Add]);
        assert!(!std::fs::read_to_string(&env.authorized_keys).unwrap().contains("shelbi-phone"));
    }

    #[test]
    fn what_stands_in_the_way_is_said_with_its_link() {
        let dir = tempfile::tempdir().unwrap();
        let env = env(dir.path());
        let mut page = PhonesPage::default();
        page.add_phone();
        for work in page.take_work() {
            page.done(work.run_at(&env, Utc::now(), || {
                Err(ReachError { message: "Remote Login is off.".into(), link: Some("x-apple:sharing".into()) })
            }));
        }
        assert_eq!(
            page.dialog(),
            Some(&Dialog::Failed { message: "Remote Login is off.".into(), link: Some("x-apple:sharing".into()) })
        );
    }

    #[test]
    fn a_tailscale_ssh_code_waits_on_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let env = env(dir.path());
        let mut page = PhonesPage::default();
        page.add_phone();
        for work in page.take_work() {
            page.done(work.run_at(&env, Utc::now(), || reach(true)));
        }
        let Some(Dialog::Showing(code)) = page.dialog() else { panic!() };
        assert!(code.tailscale_ssh && code.pairing.is_none() && code.line_note().is_none());
        assert!(!page.waiting() && !page.tick(Instant::now()));
        assert!(!env.authorized_keys.exists());
    }

    #[test]
    fn last_use_reads_as_how_long_ago() {
        let now = Utc::now();
        let mut phone = Phone {
            id: "p".into(),
            name: "P".into(),
            key: String::new(),
            fingerprint: String::new(),
            paired_at: now,
            authorized_keys: PathBuf::new(),
            line: String::new(),
            last_used: None,
        };
        assert_eq!(last_used(&phone, now), "never used");
        phone.last_used = Some(now - chrono::TimeDelta::minutes(5));
        assert_eq!(last_used(&phone, now), "last used 5m ago");
    }
}
