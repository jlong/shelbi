//! `adb`: apps, logs and settings.
//!
//! `adb` is a server that its commands talk to, and there is one on port 5037
//! that Android Studio and the user's own commands share. Shelbi never talks to
//! that one, and so can't stop it or disturb what is on it. It runs its own, on a
//! port of its own, which knows only the emulators Shelbi starts.

use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};

use super::avd::Own;
use super::run::environment;
use super::sdk::Sdk;
use crate::backend::{LogAsk, Ui};

/// The ports its server may have. Not one of them is Android Studio's.
const PORTS: std::ops::Range<u16> = 15137..15337;
const QUICK: Duration = Duration::from_secs(60);
/// A big app takes a while, and Android looks through it.
const INSTALL: Duration = Duration::from_secs(600);

/// The `adb` of Shelbi's own, for one device.
#[derive(Debug, Clone)]
pub struct Adb {
    own: Own,
    sdk: Sdk,
    port: u16,
    serial: String,
}

impl Adb {
    pub fn new(own: &Own, sdk: &Sdk, serial: String) -> Adb {
        Adb { own: own.clone(), sdk: sdk.clone(), port: saved_port(own).unwrap_or(PORTS.start), serial }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Start the server, unless it runs. Called with starts held off.
    pub fn start_server(own: &Own, sdk: &Sdk) -> Result<Adb> {
        let mut why = String::new();
        // The one it had, which emulators that are running call on. Another only
        // when that one doesn't work, being someone else's now.
        let others = PORTS.filter(|port| TcpListener::bind((Ipv4Addr::LOCALHOST, *port)).is_ok());
        for port in saved_port(own).into_iter().chain(others.take(3)) {
            let adb = Adb { own: own.clone(), sdk: sdk.clone(), port, serial: String::new() };
            let out = adb.std_command(&["start-server"]).output().with_context(|| format!("can't run {}", sdk.adb().display()))?;
            if out.status.success() {
                shelbi_state::atomic_write(&own.root.join("adb-port"), port.to_string().as_bytes())?;
                return Ok(adb);
            }
            why = String::from_utf8_lossy(&out.stderr).trim().to_string();
        }
        bail!("`adb` didn't start: {why}")
    }

    /// Stop the server. Shelbi's own: the port is what says so.
    pub fn stop_server(own: &Own, sdk: &Sdk) {
        let Some(port) = saved_port(own) else { return };
        let adb = Adb { own: own.clone(), sdk: sdk.clone(), port, serial: String::new() };
        let _ = adb.std_command(&["kill-server"]).output();
    }

    fn std_command(&self, args: &[&str]) -> std::process::Command {
        let mut command = std::process::Command::new(self.sdk.adb());
        command
            .env_clear()
            .envs(environment(&self.own, &self.sdk, self.port))
            // By its option too, which goes over whatever else might say it.
            .args(["-P", &self.port.to_string()])
            .args(args)
            .stdin(Stdio::null());
        command
    }

    /// `adb <args>` for this device.
    fn command(&self, args: &[&str]) -> tokio::process::Command {
        let mut all = vec!["-s", self.serial.as_str()];
        all.extend(args);
        self.std_command(&all).into()
    }

    async fn run(&self, args: &[&str], limit: Duration) -> Result<String> {
        let mut command = self.command(args);
        let what = args.first().copied().unwrap_or_default();
        let out = tokio::time::timeout(limit, command.kill_on_drop(true).output()).await;
        let out = out.map_err(|_| anyhow!("`adb {what}` didn't finish within {} s", limit.as_secs()))??;
        let said = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !out.status.success() {
            let complaint = String::from_utf8_lossy(&out.stderr).trim().to_string();
            bail!("{}", if complaint.is_empty() { format!("`adb {what}` failed: {said}") } else { complaint });
        }
        Ok(said)
    }

    /// Run `words` on the device, each as it is.
    pub async fn shell(&self, words: &[&str]) -> Result<String> {
        self.run(&["shell", &quoted(words)], QUICK).await
    }

    /// Whether Android has finished starting.
    pub async fn booted(&self) -> bool {
        self.shell(&["getprop", "sys.boot_completed"]).await.is_ok_and(|said| said == "1")
    }

    /// Have the device stay on, unlocked, and turn when it is turned.
    pub async fn prepare(&self) {
        let steps: [&[&str]; 4] = [
            &["settings", "put", "global", "stay_on_while_plugged_in", "7"],
            &["settings", "put", "system", "screen_off_timeout", "2147483647"],
            &["settings", "put", "system", "accelerometer_rotation", "1"],
            &["wm", "dismiss-keyguard"],
        ];
        for step in steps {
            if let Err(e) = self.shell(step).await {
                crate::log!("`{}`: {e:#}", step.join(" "));
            }
        }
    }

    pub async fn set_ui(&self, ui: Ui) -> Result<()> {
        match ui {
            Ui::Appearance { dark } => self.shell(&["cmd", "uimode", "night", if dark { "yes" } else { "no" }]).await,
            Ui::TextSize(size) => self.shell(&["settings", "put", "system", "font_scale", size.android()]).await,
        }?;
        Ok(())
    }

    /// Install the APK at `app`. Returns its id.
    pub async fn install(&self, app: &Path) -> Result<Option<String>> {
        let kind = app.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
        if kind != "apk" {
            let hint = if kind == "aab" { " An app bundle (`.aab`) is for the Play Store: build an APK." } else { "" };
            bail!("{} isn't an Android app, an `.apk` file.{hint}", app.display());
        }
        if !app.is_file() {
            bail!("there is no app at {}", app.display());
        }
        let id = super::apk::id(app).await;
        let app = app.to_str().context("the app's path isn't text")?;
        // `-t`: what a debug build gives may be marked as only for tests.
        if let Err(e) = self.run(&["install", "-r", "-t", app], INSTALL).await {
            // `adb: failed to install x.apk: Failure [INSTALL_FAILED_…: why]`
            let said = format!("{e:#}");
            let why = said.split_once("Failure [").and_then(|(_, rest)| rest.split_once(']'));
            bail!("{}", why.map_or(said.clone(), |(why, _)| format!("the device refused the app: {why}")));
        }
        match id {
            Ok(id) => Ok(Some(id)),
            Err(e) => {
                crate::log!("the app's id: {e:#}");
                Ok(None)
            }
        }
    }

    /// Open the app `id`, quitting it first. `args` go to `am start`, which is
    /// how an Android app is passed anything: `--es name value`, `-d <url>`.
    pub async fn launch(&self, id: &str, args: &[String]) -> Result<Option<u32>> {
        check_id(id)?;
        let find = ["cmd", "package", "resolve-activity", "--brief", "-a", "android.intent.action.MAIN"];
        let find = [&find[..], &["-c", "android.intent.category.LAUNCHER", id]].concat();
        let found = self.shell(&find).await?;
        let Some(screen) = found.lines().last().map(str::trim).filter(|l| l.starts_with(&format!("{id}/"))) else {
            if self.uid(id).await.is_ok() {
                bail!("{id} has no screen to open");
            }
            bail!("{id} isn't installed on the device");
        };
        let mut start = vec!["am", "start", "-S", "-W", "-n", screen];
        start.extend(args.iter().map(String::as_str));
        let said = self.shell(&start).await?;
        if let Some(error) = said.lines().find(|l| l.starts_with("Error")) {
            bail!("{id} didn't open: {error}");
        }
        let pid = self.shell(&["pidof", id]).await.unwrap_or_default();
        Ok(pid.split_whitespace().next().and_then(|pid| pid.parse().ok()))
    }

    /// The number Android runs the app `id` under, whatever process it is in.
    async fn uid(&self, id: &str) -> Result<String> {
        check_id(id)?;
        let said = self.shell(&["cmd", "package", "list", "packages", "-U", id]).await?;
        // `package:com.example.app uid:10190`, and others that start the same.
        let line = said.lines().find_map(|l| l.strip_prefix("package:")?.strip_prefix(id)?.trim().strip_prefix("uid:"));
        let uid = line.and_then(|uid| uid.split(',').next()).map(str::to_string);
        uid.ok_or_else(|| anyhow!("{id} isn't installed on the device"))
    }

    pub async fn logs(&self, ask: &LogAsk) -> Result<tokio::process::Command> {
        let mut args = vec!["logcat".to_string(), "-v".into(), "time".into()];
        if ask.follow {
            // From here on. `-T 1` is the one line it can't be asked to leave out.
            args.extend(["-T".into(), "1".into()]);
        } else {
            let now: u64 = self.shell(&["date", "+%s"]).await?.parse().context("the device's clock")?;
            args.extend(["-d".into(), "-T".into(), format!("{}.000", now.saturating_sub(ask.last.as_secs()))]);
        }
        if let Some(app) = &ask.app {
            args.push(format!("--uid={}", self.uid(app).await?));
        }
        Ok(self.command(&args.iter().map(String::as_str).collect::<Vec<_>>()))
    }
}

fn saved_port(own: &Own) -> Option<u16> {
    let port = std::fs::read_to_string(own.root.join("adb-port")).ok()?.trim().parse().ok()?;
    PORTS.contains(&port).then_some(port)
}

/// `words` as the device's shell takes them for just those words.
fn quoted(words: &[&str]) -> String {
    let plain = |w: &str| !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || "_-+./:=,@%".contains(c));
    let quote = |w: &&str| if plain(w) { w.to_string() } else { format!("'{}'", w.replace('\'', r"'\''")) };
    words.iter().map(quote).collect::<Vec<_>>().join(" ")
}

fn check_id(id: &str) -> Result<()> {
    let fine = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '.';
    if id.is_empty() || !id.chars().all(fine) {
        bail!("`{id}` isn't an app's id (they look like `com.example.app`)");
    }
    Ok(())
}

#[cfg(test)]
#[path = "adb_tests.rs"]
mod tests;
