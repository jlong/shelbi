//! `shelbi remote pair` and `shelbi remote phones`: phones paired with this
//! machine (Shelbi Remote). The work is `shelbi_app::phones`'; this prints it.
//!
//! - `pair` shows a code for the phone to scan and waits, for up to its 10
//!   minutes, until a phone uses it. Ctrl-C, SIGTERM or closing the terminal
//!   (SIGHUP) closes it, taking its one-time key out of `authorized_keys`; so
//!   does any error on the way, a failed write to a closed terminal included.
//! - `pair-accept <id>` (hidden) is what the one-time key runs: sshd starts it
//!   when the phone signs in with the code. It reads the phone's one-line
//!   request on stdin and answers one line on stdout.
//! - `phones` lists the paired phones; `phones remove <name>` removes one:
//!   its key, and its open connections.

use std::io::{BufRead, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use chrono::Utc;
use clap::{Args, Subcommand};
use shelbi_app::phones::reach::{Ask, Reach};
use shelbi_app::phones::{authorized_keys, qr::Qr, PairingState, Phones, Runner};
use shelbi_remote_api::pairing::{PairAnswer, PairRequest, MAX_REQUEST_LEN};

/// `shelbi remote pair`.
#[derive(Debug, Args)]
pub struct PairArgs {
    /// The SSH port the phone connects to (22 when not given).
    #[arg(long)]
    pub port: Option<u16>,
    /// An address the phone should reach this machine at, instead of the
    /// ones Shelbi finds. Repeat for more than one, best first.
    #[arg(long = "address", value_name = "ADDRESS")]
    pub addresses: Vec<String>,
    /// Also print the code as text (a `shelbi-remote://` link), to paste
    /// instead of scanning. It holds the one-time key: keep it to yourself.
    #[arg(long)]
    pub url: bool,
    /// Pair with a key even when this machine is on Tailscale SSH.
    #[arg(long, hide = true)]
    pub no_tailscale: bool,
}

/// `shelbi remote phones`.
#[derive(Debug, Subcommand)]
pub enum PhonesCmd {
    /// Remove a paired phone: its key comes out of `authorized_keys` and its
    /// open connections end.
    Remove {
        /// The phone, by its id or its name.
        phone: String,
    },
}

/// Show a code and wait for a phone to use it.
pub fn pair(args: PairArgs) -> Result<()> {
    let ask = Ask { port: args.port, addresses: args.addresses, no_tailscale: args.no_tailscale };
    let reach = Reach::discover(&ask).map_err(|e| match e.link {
        Some(link) => anyhow!("{}\nOpen the setting: open \"{link}\"", e.message),
        None => anyhow!(e.message),
    })?;
    let home = shelbi_state::shelbi_home()?;
    let phones = Phones::in_home(&home);
    let keys = authorized_keys::default_path().ok_or_else(|| anyhow!("HOME isn't set, so there's no authorized_keys"))?;
    let runner = Runner::new(shelbi_app::phones::this_shelbi(), &home);
    // Before the key goes in, so no signal finds it there unhandled.
    let stop = stop_on_signals()?;
    let started = phones.start_pairing(&reach, &runner, &keys, Utc::now()).map_err(|e| anyhow!(e))?;
    // From here on any way out but a phone using the code takes the key out.
    let _open = started.pairing.as_ref().map(|p| Open { phones: &phones, id: p.id.clone() });
    let url = started.url();
    let qr = Qr::new(&url).map_err(|e| anyhow!(e))?;

    let mut out = std::io::stdout().lock();
    writeln!(out, "Scan this with Shelbi Remote.")?;
    // Dark on light whatever the terminal's colors, so every scanner reads it.
    let (ink, plain) = if std::io::IsTerminal::is_terminal(&std::io::stdout()) {
        ("\x1b[38;5;16;48;5;231m", "\x1b[0m")
    } else {
        ("", "")
    };
    for line in qr.lines() {
        writeln!(out, "  {ink}{line}{plain}")?;
    }
    writeln!(out, "{}", reach.summary())?;
    if args.url {
        writeln!(out, "{url}")?;
    }
    let Some(pairing) = started.pairing else {
        writeln!(
            out,
            "This machine is on Tailscale SSH, which doesn't read authorized_keys, so there's no key to add: the \
             phone signs in with your tailnet identity, and Tailscale's rules decide what it can run."
        )?;
        return Ok(());
    };
    writeln!(out, "This lets the phone control Shelbi and its shells on this machine. Works for 10 min.")?;
    writeln!(out, "\nAdded to {} until a phone uses it or it expires:\n  {}\n", keys.display(), pairing.line)?;
    writeln!(out, "Waiting for the phone… (Ctrl-C to close)")?;
    out.flush()?;
    drop(out);
    // `_open` closing it afterward does nothing: a finished pairing stays
    // as it ended.
    wait_for_phone(&phones, &pairing.id, &keys, &stop, &mut std::io::stdout())
}

/// Closes a pairing when dropped, taking its one-time key out if no phone
/// used it: on an error, a panic, or a failed write to a closed terminal.
struct Open<'a> {
    phones: &'a Phones,
    id: String,
}

impl Drop for Open<'_> {
    fn drop(&mut self) {
        let _ = self.phones.cancel_pairing(&self.id);
    }
}

/// A flag the signals that close `shelbi remote pair` set: Ctrl-C, SIGTERM,
/// and on Unix SIGHUP (its terminal was closed), which would otherwise end
/// the process with the code's key still in `authorized_keys`.
fn stop_on_signals() -> Result<Arc<AtomicBool>> {
    stop_on(STOP_SIGNALS)
}

#[cfg(unix)]
const STOP_SIGNALS: &[i32] = &[signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM, signal_hook::consts::SIGHUP];
#[cfg(not(unix))]
const STOP_SIGNALS: &[i32] = &[signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM];

fn stop_on(signals: &[i32]) -> Result<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    for &sig in signals {
        signal_hook::flag::register(sig, Arc::clone(&stop))?;
    }
    Ok(stop)
}

/// Wait until a phone uses pairing `id`, its time runs out, or `stop` is set
/// (which closes it). What it says goes to `out`, and a write that fails
/// (the terminal is gone) changes nothing: the key comes out first.
fn wait_for_phone(phones: &Phones, id: &str, keys: &Path, stop: &AtomicBool, out: &mut dyn Write) -> Result<()> {
    loop {
        if stop.load(Ordering::Relaxed) {
            phones.cancel_pairing(id).map_err(|e| anyhow!(e))?;
            let _ = writeln!(out, "Closed. The code's key is out of {} again.", keys.display());
            return Ok(());
        }
        match phones.pairing(id, Utc::now()).map(|p| p.state) {
            Some(PairingState::Waiting) => {}
            Some(PairingState::Paired { device, name, line }) => {
                let _ = writeln!(out, "Paired {name}. Its line in {}:\n  {line}", keys.display());
                let _ = writeln!(
                    out,
                    "It can run only `shelbi relay`. Remove it with `shelbi remote phones remove {device}`."
                );
                return Ok(());
            }
            Some(PairingState::Expired) => bail!("The code expired, and its key is out of {} again.", keys.display()),
            Some(PairingState::Cancelled) | None => bail!("The code was closed."),
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// The pairing command: sshd runs it for a phone signed in with the one-time
/// key of pairing `id`.
pub fn pair_accept(id: &str) -> Result<()> {
    let answer = match read_request() {
        Ok(request) => match Phones::live() {
            Ok(phones) => phones.accept(id, &request, &shelbi_app::launch::ssh::local_user_name(), Utc::now()),
            Err(e) => refused(e),
        },
        Err(e) => refused(e),
    };
    println!("{}", serde_json::to_string(&answer)?);
    if answer.ok {
        Ok(())
    } else {
        bail!(answer.error)
    }
}

fn refused(error: String) -> PairAnswer {
    PairAnswer { error, shelbi_version: env!("CARGO_PKG_VERSION").into(), ..PairAnswer::default() }
}

/// One line of JSON on stdin, no longer than [`MAX_REQUEST_LEN`].
fn read_request() -> Result<PairRequest, String> {
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .take(MAX_REQUEST_LEN as u64 + 1)
        .read_line(&mut line)
        .map_err(|e| format!("couldn't read the phone's request: {e}"))?;
    if line.len() > MAX_REQUEST_LEN {
        return Err("The phone's request is too long.".into());
    }
    serde_json::from_str(line.trim()).map_err(|_| "The phone's request doesn't read.".into())
}

/// `shelbi remote phones [remove <phone>]`.
pub fn phones(cmd: Option<PhonesCmd>) -> Result<()> {
    let phones = Phones::live().map_err(|e| anyhow!(e))?;
    match cmd {
        None => {
            phones.sweep(Utc::now());
            print!("{}", listing(&phones.list().map_err(|e| anyhow!(e))?));
            Ok(())
        }
        Some(PhonesCmd::Remove { phone }) => {
            let removed = phones.remove(&phone).map_err(|e| anyhow!(e))?;
            println!("Removed {}. Its open connections end now.", removed.phone.name);
            if removed.lines.is_empty() {
                println!("Its key wasn't in {} any more.", removed.phone.authorized_keys.display());
            } else {
                println!("Taken out of {}:", removed.phone.authorized_keys.display());
                for line in &removed.lines {
                    println!("  {line}");
                }
            }
            Ok(())
        }
    }
}

/// The plain-text list of phones.
fn listing(phones: &[shelbi_app::phones::Phone]) -> String {
    if phones.is_empty() {
        return "No phones are paired. Pair one with `shelbi remote pair`.\n".into();
    }
    let width = phones.iter().map(|p| p.name.chars().count()).max().unwrap_or(0);
    let id_width = phones.iter().map(|p| p.id.len()).max().unwrap_or(0);
    let mut out = String::new();
    for p in phones {
        let used = p.last_used.map_or("never used".to_string(), |t| format!("last used {}", ago(t)));
        out.push_str(&format!(
            "{:width$}  {:id_width$}  paired {}  {used}  {}\n",
            p.name,
            p.id,
            p.paired_at.with_timezone(&chrono::Local).format("%Y-%m-%d"),
            p.fingerprint
        ));
    }
    out
}

fn ago(t: chrono::DateTime<Utc>) -> String {
    let secs = (Utc::now() - t).num_seconds().max(0);
    match secs {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", secs / 60),
        3600..86400 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86400),
    }
}

/// A relay started for `device` serves it only while it is paired: it
/// refuses to start for a phone that isn't, and ends as soon as the phone is
/// removed.
pub fn guard_relay(device: &str) -> Result<()> {
    let phones = Phones::live().map_err(|e| anyhow!(e))?;
    if !phones.is_paired(device) {
        let machine = shelbi_core::platform::hostname().unwrap_or_else(|| "this machine".into());
        bail!("This phone isn't paired with {machine} any more. Pair it again to connect.");
    }
    phones.note_use(device, Utc::now());
    let device = device.to_string();
    std::thread::spawn(move || {
        phones.watch(&device, shelbi_app::phones::WATCH_EVERY);
        eprintln!("This phone was removed on this machine.");
        std::process::exit(0);
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A code shown from a throwaway Shelbi home, its key in a throwaway
    /// `authorized_keys`. `None` without `ssh-keygen`.
    fn shown(dir: &Path) -> Option<(Phones, std::path::PathBuf, String)> {
        if shelbi_core::platform::command("ssh-keygen").arg("-?").output().is_err() {
            eprintln!("no ssh-keygen here; skipped");
            return None;
        }
        let home = dir.join("shelbi");
        let keys = dir.join("ssh").join("authorized_keys");
        let phones = Phones::in_home(&home);
        let reach = Reach {
            machine: "devbox".into(),
            user: "me".into(),
            port: 22,
            addresses: vec!["127.0.0.1".into()],
            host_keys: Vec::new(),
            tailscale_ssh: false,
        };
        let runner = Runner { shelbi: "/bin/shelbi".into(), home: Some(home) };
        let started = phones.start_pairing(&reach, &runner, &keys, Utc::now()).unwrap();
        assert!(std::fs::read_to_string(&keys).unwrap().contains("shelbi-pairing"));
        Some((phones, keys, started.pairing.unwrap().id))
    }

    /// A terminal that was closed: every write fails.
    struct Closed;

    impl Write for Closed {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("the terminal is gone"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::other("the terminal is gone"))
        }
    }

    #[test]
    fn a_stop_takes_the_key_out_even_when_the_terminal_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let Some((phones, keys, id)) = shown(dir.path()) else { return };
        let stop = AtomicBool::new(true);
        wait_for_phone(&phones, &id, &keys, &stop, &mut Closed).unwrap();
        assert_eq!(std::fs::read_to_string(&keys).unwrap(), "");
        assert_eq!(phones.pairing(&id, Utc::now()).unwrap().state, PairingState::Cancelled);
    }

    #[test]
    fn any_other_way_out_closes_the_code_too() {
        let dir = tempfile::tempdir().unwrap();
        let Some((phones, keys, id)) = shown(dir.path()) else { return };
        drop(Open { phones: &phones, id: id.clone() });
        assert_eq!(std::fs::read_to_string(&keys).unwrap(), "");
        assert_eq!(phones.pairing(&id, Utc::now()).unwrap().state, PairingState::Cancelled);
    }

    #[cfg(unix)]
    #[test]
    fn closing_the_terminal_stops_the_wait_instead_of_ending_the_process() {
        assert!(STOP_SIGNALS.contains(&signal_hook::consts::SIGHUP));
        // Only SIGHUP here, so Ctrl-C still ends the test run.
        let stop = stop_on(&[signal_hook::consts::SIGHUP]).unwrap();
        // Without the handler SIGHUP would end this test binary here.
        signal_hook::low_level::raise(signal_hook::consts::SIGHUP).unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while !stop.load(Ordering::Relaxed) {
            assert!(std::time::Instant::now() < until, "SIGHUP didn't set the flag");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn the_listing_names_each_phone_and_says_when_none_are_paired() {
        assert!(listing(&[]).starts_with("No phones are paired."));
        let phone = shelbi_app::phones::Phone {
            id: "johns-iphone".into(),
            name: "John's iPhone".into(),
            key: "k".into(),
            fingerprint: "SHA256:abc".into(),
            paired_at: Utc::now(),
            authorized_keys: "/x".into(),
            line: "l".into(),
            last_used: None,
        };
        let text = listing(&[phone]);
        assert!(text.starts_with("John's iPhone  johns-iphone  paired "), "{text}");
        assert!(text.contains("never used  SHA256:abc"), "{text}");
    }
}
