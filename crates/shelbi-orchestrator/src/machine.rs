//! `shelbi machine setup|status`: find or install a compatible `shelbi`
//! binary on a remote machine (Phase 5 of the remove-tmux plan — see
//! `docs/removing-tmux/README.md` and the plan's "Remote machines" section).
//!
//! The hub needs each remote to carry a `shelbi` binary it can drive over
//! `ssh <host> shelbi relay` (wired by the sibling `rt-relay` subtask). This
//! module answers two questions without touching dispatch:
//!
//! * **Finding the binary** — probe the remote through its *interactive login
//!   shell* (`$SHELL -l -i -c 'command -v shelbi'`), because a plain SSH
//!   command does not load the user's PATH. A compatible binary found there is
//!   used as-is; otherwise the resolved path is `~/.shelbi/bin/shelbi`. The
//!   answer is recorded per machine ([`shelbi_state::machine_state`]).
//! * **Installing** — detect the remote's OS/arch, fetch the matching release
//!   artifact for the hub's version, verify its checksum, and install it to
//!   `~/.shelbi/bin/shelbi`. A `shelbi` on the login PATH is never overwritten;
//!   the managed copy sits alongside it and the output says so. An older
//!   managed copy is updated; a newer one is left alone
//!   ([`SetupError::ManagedNewer`]).
//!
//! A new binary must run before it replaces anything: each install script
//! stages it beside the target, asks it for its `--version`, and only then
//! renames it into place. One that doesn't run (glibc too old) never displaces
//! the copy that was there, and a connection lost part way leaves that copy
//! whole.
//!
//! A Mac's release also holds `shelbi-sim`, which runs simulators. It goes in
//! beside `shelbi`, in the same way.
//!
//! When the hub runs a version that was never released, there is nothing to
//! download: the hub's own binary is copied to a machine with the same OS and
//! CPU, and any other machine gets [`SetupError::NoRelease`].
//!
//! ## Seams
//!
//! Every remote interaction goes through [`RemoteExec`] and every hub-side
//! download through [`HubFetch`], so the whole flow is unit-testable with fakes
//! and needs no real remote or network. The real implementations ([`SshExec`],
//! [`CurlHubFetch`]) shell out to the host's `ssh`/`curl`/`shasum`, matching
//! the rest of Shelbi's "drive the host's own tools" design.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use shelbi_core::Host;
use shelbi_ssh::failure::{classify_failure, tailscale_line, ConnectionFailure, FailedPart};
use shelbi_state::tailnet::ssh::{self, ApprovalLink};
use shelbi_state::tailnet::{self, MachineState};
use shelbi_state::machine_state::{MachineRecord, SOURCE_PATH, SOURCE_SHELBI_BIN};

// ===========================================================================
// Platform + release-artifact selection (pure)
// ===========================================================================

/// The operating systems Shelbi publishes release artifacts for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Darwin,
    Linux,
}

/// The CPU architectures Shelbi publishes release artifacts for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arch {
    X86_64,
    Arm64,
}

/// A resolved remote platform. Every `(os, arch)` pair has a published
/// artifact; see [`Platform::artifact`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Platform {
    pub os: Os,
    pub arch: Arch,
}

/// Why a remote's reported platform has no installable artifact. Carries the
/// raw `uname` tokens so the error message can name exactly what was seen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformError {
    /// `uname -s` was not `Darwin` or `Linux`.
    UnsupportedOs(String),
    /// `uname -m` was not an x86_64/arm64 synonym.
    UnsupportedArch(String),
}

impl Os {
    /// The token Shelbi's release artifacts use (`shelbi_<Os>_<arch>.tar.gz`).
    fn artifact_token(self) -> &'static str {
        match self {
            Os::Darwin => "Darwin",
            Os::Linux => "Linux",
        }
    }
}

impl Os {
    /// The OS a name from elsewhere means (Tailscale's `macOS` / `linux`, or
    /// `uname -s`). Only a hint, for the help shown before SSH first answers:
    /// `uname` decides once it does.
    pub fn from_hint(name: &str) -> Option<Os> {
        match name.trim().to_ascii_lowercase().as_str() {
            "macos" | "darwin" => Some(Os::Darwin),
            "linux" => Some(Os::Linux),
            _ => None,
        }
    }
}

impl Arch {
    fn artifact_token(self) -> &'static str {
        match self {
            Arch::X86_64 => "x86_64",
            Arch::Arm64 => "arm64",
        }
    }
}

impl std::fmt::Display for Os {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.artifact_token())
    }
}

impl std::fmt::Display for Arch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.artifact_token())
    }
}

/// Map raw `uname -s` / `uname -m` output to a [`Platform`]. Case- and
/// whitespace-insensitive; accepts the common arch synonyms (`amd64` for
/// x86_64, `aarch64` for arm64) so detection works across Linux distros and
/// macOS. Errors name the exact token so the CLI can print what it saw.
pub fn detect_platform(uname_s: &str, uname_m: &str) -> Result<Platform, PlatformError> {
    let s = uname_s.trim();
    let m = uname_m.trim();
    let os = match s.to_ascii_lowercase().as_str() {
        "darwin" => Os::Darwin,
        "linux" => Os::Linux,
        _ => return Err(PlatformError::UnsupportedOs(s.to_string())),
    };
    let arch = match m.to_ascii_lowercase().as_str() {
        "x86_64" | "amd64" => Arch::X86_64,
        "arm64" | "aarch64" => Arch::Arm64,
        _ => return Err(PlatformError::UnsupportedArch(m.to_string())),
    };
    Ok(Platform { os, arch })
}

impl Platform {
    /// The platform this process was built for, so the one its `shelbi` runs
    /// on. `None` on an OS or CPU Shelbi doesn't support.
    pub fn current() -> Option<Platform> {
        let os = Os::from_hint(std::env::consts::OS)?;
        let arch = match std::env::consts::ARCH {
            "x86_64" => Arch::X86_64,
            "aarch64" => Arch::Arm64,
            _ => return None,
        };
        Some(Platform { os, arch })
    }

    /// The release-artifact filename for this platform. The name matches
    /// `.goreleaser.yaml`'s template:
    /// `shelbi_<Darwin|Linux>_<x86_64|arm64>.tar.gz`.
    pub fn artifact(self) -> String {
        format!(
            "shelbi_{}_{}.tar.gz",
            self.os.artifact_token(),
            self.arch.artifact_token()
        )
    }
}

/// The GitHub `owner/repo` the release artifacts live in. Overridable via
/// `$SHELBI_RELEASE_REPO` for forks and tests.
fn release_repo() -> String {
    std::env::var("SHELBI_RELEASE_REPO")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "jlong/shelbi".to_string())
}

/// Base URL for a version's release assets. `$SHELBI_RELEASE_BASE_URL`, when
/// set, replaces the whole base (used by the no-network fallback tests and by
/// anyone mirroring releases); otherwise it is the GitHub releases download
/// path for tag `v<version>`.
pub fn release_base_url(version: &Version) -> String {
    if let Ok(base) = std::env::var("SHELBI_RELEASE_BASE_URL") {
        let base = base.trim().trim_end_matches('/');
        if !base.is_empty() {
            return base.to_string();
        }
    }
    format!(
        "https://github.com/{}/releases/download/v{}",
        release_repo(),
        version
    )
}

// ===========================================================================
// Version parse + hub-compatibility policy (pure)
// ===========================================================================

/// A parsed `major.minor.patch` version. Pre-release / build metadata (`-rc1`,
/// `+meta`) is ignored for the compatibility decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl Version {
    /// Its `major.minor`, the part compatibility is decided on.
    pub fn line(&self) -> String {
        format!("{}.{}", self.major, self.minor)
    }
}

/// The hub's own version — every Shelbi crate ships with one workspace
/// version, so the orchestrator's `CARGO_PKG_VERSION` is the hub's.
pub fn hub_version() -> Version {
    parse_version(env!("CARGO_PKG_VERSION")).unwrap_or(Version {
        major: 0,
        minor: 0,
        patch: 0,
    })
}

/// Parse a semver-ish string (`0.9.0`, `v0.9`, `0.9.0-rc1`). Returns `None`
/// when there is no leading `major.minor` to read. A missing patch defaults to
/// `0`.
pub fn parse_version(s: &str) -> Option<Version> {
    let s = s.trim().trim_start_matches(['v', 'V']);
    // Cut off pre-release / build metadata.
    let core = s
        .split(['-', '+', ' ', '\t', '\n'])
        .next()
        .unwrap_or("")
        .trim();
    let mut parts = core.split('.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = parts.next().unwrap_or("0").parse().ok()?;
    let patch: u64 = parts.next().unwrap_or("0").parse().ok()?;
    Some(Version {
        major,
        minor,
        patch,
    })
}

/// Parse the version out of `shelbi --version` output (`shelbi 0.9.0\n`).
/// Scans tokens for the first that parses as a version so a differently
/// formatted banner still resolves.
pub fn parse_version_output(output: &str) -> Option<Version> {
    output.split_whitespace().find_map(parse_version)
}

/// How a remote binary's version relates to the hub's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compat {
    /// Same `major.minor` as the hub — usable.
    Compatible,
    /// An older `major.minor` than the hub. The "too old" case the plan calls
    /// out: never overwrite it, install alongside.
    TooOld,
    /// A newer `major.minor` than the hub. Not used, to avoid a remote
    /// speaking a protocol the hub doesn't.
    TooNew,
}

impl Compat {
    pub fn is_compatible(self) -> bool {
        matches!(self, Compat::Compatible)
    }
}

/// Decide whether a remote `shelbi` is compatible with the hub.
///
/// The rule is **same `major.minor`** (patch may differ). The daemon version
/// handshake ([`shelbi_state`]'s `hub_version`) demands an *exact* match
/// because the daemon and CLI share the same on-disk state shape on one host; a
/// remote relay only has to speak the frozen *wire* protocol, which is stable
/// across patch releases within a `major.minor`. Keeping the remote rule at
/// `major.minor` therefore tolerates harmless patch drift while still refusing
/// a binary old (or new) enough to have a different protocol.
pub fn classify_compat(remote: &Version, hub: &Version) -> Compat {
    use std::cmp::Ordering;
    match (remote.major, remote.minor).cmp(&(hub.major, hub.minor)) {
        Ordering::Equal => Compat::Compatible,
        Ordering::Less => Compat::TooOld,
        Ordering::Greater => Compat::TooNew,
    }
}

// ===========================================================================
// Remote-exec seam
// ===========================================================================

/// Result of running a script on a remote: the shell's exit code plus its
/// captured streams. `success` is `code == Some(0)`.
#[derive(Debug, Clone)]
pub struct ExecOutput {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl ExecOutput {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

/// The seam for everything run on a remote machine. One method runs a POSIX
/// shell script (`sh -c`), the other feeds it bytes on stdin (used to stream a
/// hub-fetched tarball to a remote with no outbound network). An `Err` means
/// the script could not be run *at all* — the transport failed or timed out,
/// i.e. the host is unreachable — as distinct from an `Ok` whose `code` is
/// non-zero (the script ran and reported a failure).
pub trait RemoteExec {
    /// A human label for the target (hostname), for messages.
    fn label(&self) -> &str;
    fn run_script(&self, script: &str) -> io::Result<ExecOutput>;
    fn run_script_with_stdin(&self, script: &str, stdin: &[u8]) -> io::Result<ExecOutput>;
}

/// Default wall-clock bound for a single remote probe/install step. Long
/// enough for an install's download, short enough that a wedged
/// (Tailscale-SSH-style) host fails fast into the Unreachable state instead of
/// hanging. Overridable via `$SHELBI_MACHINE_SSH_TIMEOUT_SECS`.
const DEFAULT_SSH_DEADLINE: Duration = Duration::from_secs(120);

pub(crate) fn ssh_deadline() -> Duration {
    std::env::var("SHELBI_MACHINE_SSH_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&s| s > 0)
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_SSH_DEADLINE)
}

/// Real [`RemoteExec`] over the host's `ssh`, via [`shelbi_ssh`].
pub struct SshExec {
    host: Host,
    label: String,
    deadline: Duration,
    /// Trips to kill an in-flight script (and refuse new ones), for a caller
    /// whose result no one will read any more (a closed form).
    cancel: Option<Arc<AtomicBool>>,
    /// Over a connection of its own ([`SshExec::fresh`]).
    fresh: bool,
}

impl SshExec {
    /// Build an exec for a machine's [`Host`], labelled for messages.
    pub fn new(host: Host, label: impl Into<String>) -> Self {
        Self {
            host,
            label: label.into(),
            deadline: ssh_deadline(),
            cancel: None,
            fresh: false,
        }
    }

    /// Build an exec with an explicit per-call wall-clock deadline, for callers
    /// that want a tighter bound than the install-sized [`ssh_deadline`]
    /// default — e.g. the machines view's reachability probe, which should fail
    /// fast into [`Reachability::Unreachable`] rather than hang on a wedged host.
    pub fn with_deadline(host: Host, label: impl Into<String>, deadline: Duration) -> Self {
        Self {
            host,
            label: label.into(),
            deadline,
            cancel: None,
            fresh: false,
        }
    }

    /// An exec for `host` whose scripts run as a plain `ssh` typed in a terminal
    /// would: over a connection of their own, never Shelbi's shared one. What
    /// says whether SSH itself works there.
    pub fn fresh(host: &str, deadline: Duration) -> Self {
        let ssh = Host::Ssh { host: host.to_string() };
        SshExec { fresh: true, ..Self::with_deadline(ssh, host, deadline) }
    }

    /// Kill the in-flight script when `cancel` trips (the call returns
    /// `Interrupted`), and refuse to start one after it has.
    pub fn with_cancel(mut self, cancel: Arc<AtomicBool>) -> Self {
        self.cancel = Some(cancel);
        self
    }

    fn cancelled(&self) -> io::Result<()> {
        match &self.cancel {
            Some(c) if c.load(Ordering::Acquire) => {
                Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"))
            }
            _ => Ok(()),
        }
    }
}

impl RemoteExec for SshExec {
    fn label(&self) -> &str {
        &self.label
    }

    fn run_script(&self, script: &str) -> io::Result<ExecOutput> {
        // A deadline is the only reliable bound on a Tailscale-SSH web-auth
        // wedge (see `shelbi_ssh::run_with_deadline`): on timeout it returns
        // `TimedOut`, which we surface as Unreachable rather than "no binary".
        self.cancelled()?;
        let argv = ["sh", "-c", script];
        let cancel = self.cancel.as_deref();
        let out = match &self.host {
            Host::Ssh { host } if self.fresh => {
                shelbi_ssh::run_fresh_with_deadline(host, argv, self.deadline, cancel)?
            }
            host => shelbi_ssh::run_with_deadline_cancellable(host, argv, self.deadline, cancel)?,
        };
        Ok(ExecOutput {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }

    fn run_script_with_stdin(&self, script: &str, stdin: &[u8]) -> io::Result<ExecOutput> {
        // No wall-clock deadline here: the stdin payload is a release tarball
        // and a slow link must not look like an unreachable host. Transport
        // death still surfaces as a non-zero exit, which the caller classifies.
        if let Some(failed) = shelbi_ssh::not_ready(&self.host, self.deadline)? {
            return Ok(ExecOutput {
                code: failed.status.code(),
                stdout: String::new(),
                stderr: String::from_utf8_lossy(&failed.stderr).into_owned(),
            });
        }
        let mut cmd = shelbi_ssh::build_command(&self.host, ["sh", "-c", script]);
        let never = AtomicBool::new(false);
        let out = shelbi_ssh::askpass::run_until_fed(
            &mut cmd,
            None,
            Duration::MAX,
            Some(stdin),
            Some(self.cancel.as_deref().unwrap_or(&never)),
        )?;
        Ok(ExecOutput {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

// ===========================================================================
// Hub-side fetch seam (no-network-on-remote fallback)
// ===========================================================================

/// Why a hub-side fetch failed.
#[derive(Debug, Clone)]
pub enum HubFetchError {
    /// The hub itself has no outbound network.
    NoNetwork(String),
    /// The server answered that there is no such release.
    NotPublished,
    /// The downloaded artifact's checksum did not match.
    Checksum(String),
    /// Anything else (no `curl`, no sha tool, ...).
    Other(String),
}

/// The seam for what the **hub** supplies over SSH: a release artifact it
/// downloads and verifies when the remote can't, or its own binary when its
/// version was never released.
pub trait HubFetch {
    /// Download and verify a release artifact: its raw `.tar.gz` bytes.
    fn fetch_verified(
        &self,
        artifact_url: &str,
        checksums_url: &str,
        artifact_name: &str,
    ) -> Result<Vec<u8>, HubFetchError>;

    /// The hub's own `shelbi`, gzipped, for a machine on `platform`. `None`
    /// when the hub's OS or CPU is another one.
    fn own_binary(&self, platform: Platform) -> Result<Option<Vec<u8>>, HubFetchError>;
}

/// Real [`HubFetch`] shelling out to `curl` + `shasum`/`sha256sum`, and to
/// `gzip` for the hub's own binary.
pub struct CurlHubFetch;

impl HubFetch for CurlHubFetch {
    fn fetch_verified(
        &self,
        artifact_url: &str,
        checksums_url: &str,
        artifact_name: &str,
    ) -> Result<Vec<u8>, HubFetchError> {
        let tarball = curl_bytes(artifact_url)?;
        let checksums = match curl_bytes(checksums_url) {
            Ok(body) => String::from_utf8_lossy(&body).into_owned(),
            // The release is there without its checksums: not unpublished.
            Err(HubFetchError::NotPublished) => {
                return Err(HubFetchError::Checksum("the release has no checksums.txt".into()))
            }
            Err(e) => return Err(e),
        };
        let expected = expected_sha(&checksums, artifact_name).ok_or_else(|| {
            HubFetchError::Checksum(format!(
                "no checksum entry for {artifact_name} in {checksums_url}"
            ))
        })?;
        let got = sha256_hex(&tarball)?;
        if got != expected {
            return Err(HubFetchError::Checksum(format!(
                "checksum mismatch for {artifact_name}: expected {expected}, got {got}"
            )));
        }
        Ok(tarball)
    }

    fn own_binary(&self, platform: Platform) -> Result<Option<Vec<u8>>, HubFetchError> {
        if Platform::current() != Some(platform) {
            return Ok(None);
        }
        // Not `current_exe`: in the desktop app that's the app, not the CLI.
        let exe = shelbi_state::hub_cli()
            .ok_or_else(|| HubFetchError::Other("couldn’t find this computer’s own shelbi to copy".into()))?;
        let file = std::fs::File::open(&exe)
            .map_err(|e| HubFetchError::Other(format!("couldn’t read {}: {e}", exe.display())))?;
        let out = shelbi_core::platform::command("gzip")
            .arg("-c")
            .stdin(file)
            .output()
            .map_err(|e| HubFetchError::Other(format!("couldn’t run gzip: {e}")))?;
        if !out.status.success() {
            return Err(HubFetchError::Other(format!(
                "couldn’t read {}: {}",
                exe.display(),
                last_nonempty_line(&String::from_utf8_lossy(&out.stderr))
            )));
        }
        Ok(Some(out.stdout))
    }
}

/// `curl -fsSL <url>` on the hub, bytes or a [`HubFetchError`].
fn curl_bytes(url: &str) -> Result<Vec<u8>, HubFetchError> {
    let out = shelbi_core::platform::command("curl")
        .args(["-fsSL", "--connect-timeout", "10", url])
        .output()
        .map_err(|e| HubFetchError::Other(format!("spawning curl: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        if is_curl_404(&stderr) {
            return Err(HubFetchError::NotPublished);
        }
        return Err(HubFetchError::NoNetwork(last_nonempty_line(&stderr)));
    }
    Ok(out.stdout)
}

/// Whether `curl -f` failed because the server has no such file. Read from its
/// message, not its exit code: 22 is the documented one, but macOS's curl
/// exits 56 for a 404 over HTTP/2.
fn is_curl_404(stderr: &str) -> bool {
    stderr.contains("The requested URL returned error: 404")
}

/// Compute a tarball's sha256 on the hub via `shasum`/`sha256sum`.
fn sha256_hex(bytes: &[u8]) -> Result<String, HubFetchError> {
    use std::io::Write;
    for (prog, args) in [("sha256sum", &["-"][..]), ("shasum", &["-a", "256", "-"][..])] {
        let mut child = match shelbi_core::platform::command(prog)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(_) => continue,
        };
        if let Some(mut si) = child.stdin.take() {
            let _ = si.write_all(bytes);
        }
        if let Ok(out) = child.wait_with_output() {
            if out.status.success() {
                if let Some(hex) = String::from_utf8_lossy(&out.stdout)
                    .split_whitespace()
                    .next()
                {
                    return Ok(hex.to_string());
                }
            }
        }
    }
    Err(HubFetchError::Other(
        "no sha256 tool on the hub (need `sha256sum` or `shasum`)".to_string(),
    ))
}

/// The expected hex sha for `artifact_name` from a `checksums.txt` body
/// (`<hex>  <filename>` lines).
fn expected_sha(checksums: &str, artifact_name: &str) -> Option<String> {
    checksums.lines().find_map(|line| {
        let mut it = line.split_whitespace();
        let hex = it.next()?;
        let name = it.next()?;
        (name == artifact_name).then(|| hex.to_string())
    })
}

// ===========================================================================
// Probe (find the binary + platform)
// ===========================================================================

/// Live reachability + resolution of a machine's `shelbi` binaries.
#[derive(Debug, Clone)]
pub enum MachineProbe {
    /// The transport failed or timed out — the host is unreachable. Its own
    /// state, never reported as a missing binary.
    Unreachable { detail: String },
    /// SSH connected but authentication/authorization was refused (locked-down
    /// host). Distinct from Unreachable so the message can point at access.
    AuthDenied { detail: String },
    /// Tailscale holds the sign-in until someone approves it at `link`.
    NeedsApproval { link: ApprovalLink },
    /// SSH refused the host's key: unknown to `known_hosts` under
    /// `BatchMode`, or changed since it was recorded. Neither unreachable nor
    /// an auth refusal: the fix is verifying the key, by hand.
    HostKey { detail: String },
    /// SSH ran our probe. Carries the platform (or why it is unusable) and the
    /// binaries found on the PATH and under `~/.shelbi/bin`.
    Reachable(ReachableProbe),
}

/// Live reachability of a remote machine. Defined in `shelbi-core` so the
/// toolkit-free machines model (`shelbi-app`) can carry it; re-exported here
/// beside [`probe_reachability`], which produces it.
pub use shelbi_core::Reachability;

/// What a successful probe found on a reachable machine.
#[derive(Debug, Clone)]
pub struct ReachableProbe {
    pub platform: Result<Platform, PlatformError>,
    /// The `shelbi` found on the user's interactive-login PATH, if any.
    pub path_binary: Option<ResolvedBinary>,
    /// `~/.shelbi/bin/shelbi`, if present and executable.
    pub shelbi_bin: Option<ResolvedBinary>,
}

/// A `shelbi` binary found on a remote: where it is and what version it
/// reports. `version` is `None` when `--version` produced nothing parseable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedBinary {
    pub path: String,
    pub version: Option<Version>,
}

impl ResolvedBinary {
    /// Compatibility against the hub, or `None` when the version is unknown.
    pub fn compat(&self, hub: &Version) -> Option<Compat> {
        self.version.as_ref().map(|v| classify_compat(v, hub))
    }

    pub fn is_compatible(&self, hub: &Version) -> bool {
        self.compat(hub).is_some_and(Compat::is_compatible)
    }
}

// Marker strings framing each field in the probe output. Unique so an
// interactive shell's banners/prompts around the answer are discarded.
const M_OS: (&str, &str) = ("\u{1}OSB\u{1}", "\u{1}OSE\u{1}");
const M_OS_SEP: &str = "\u{1}OSM\u{1}";
const M_PATHBIN: (&str, &str) = ("\u{1}PBB\u{1}", "\u{1}PBE\u{1}");
const M_PATHVER: (&str, &str) = ("\u{1}PVB\u{1}", "\u{1}PVE\u{1}");
const M_HOMEBIN: (&str, &str) = ("\u{1}HBB\u{1}", "\u{1}HBE\u{1}");
const M_HOMEVER: (&str, &str) = ("\u{1}HVB\u{1}", "\u{1}HVE\u{1}");

/// Substrings ssh/sh emit when the host could not be reached (connect-level
/// failure, not an auth refusal), matched case-insensitively.
const UNREACHABLE_MARKERS: &[&str] = &[
    "connection refused",
    "connection timed out",
    "could not resolve",
    "name or service not known",
    "no route to host",
    "network is unreachable",
    "connection closed",
    "operation timed out",
    "host is down",
    "broken pipe",
];

/// Substrings that mean SSH refused the host's key (unknown under `BatchMode`,
/// or changed), matched before the auth and connect markers.
const HOST_KEY_MARKERS: &[&str] = &[
    "host key verification failed",
    "remote host identification has changed",
    "no matching host key",
];

/// Substrings that mean SSH reached the host but refused access (locked-down).
const AUTH_MARKERS: &[&str] = &[
    "permission denied",
    "publickey",
    "authentication failed",
    "too many authentication failures",
];

/// The one-shot probe script: prints the platform and the two candidate
/// binaries (+ their versions) framed in unique markers. It is pure text so it
/// can be snapshot-tested.
pub fn probe_script() -> String {
    let (osb, ose) = M_OS;
    let osm = M_OS_SEP;
    let (pbb, pbe) = M_PATHBIN;
    let (pvb, pve) = M_PATHVER;
    let (hbb, hbe) = M_HOMEBIN;
    let (hvb, hve) = M_HOMEVER;
    // `$SHELL -l -i -c 'command -v shelbi'` loads the user's PATH the way the
    // plan requires; `</dev/null` keeps an interactive shell from blocking on
    // input, and stderr is dropped so shell banners never reach stdout.
    format!(
        r#"printf '{osb}%s{osm}%s{ose}\n' "$(uname -s)" "$(uname -m)"
SH=${{SHELL:-/bin/sh}}
P=$("$SH" -l -i -c 'command -v shelbi' 2>/dev/null </dev/null)
printf '{pbb}%s{pbe}\n' "$P"
if [ -n "$P" ]; then
  printf '{pvb}%s{pve}\n' "$("$P" --version 2>/dev/null)"
fi
HB="$HOME/.shelbi/bin/shelbi"
if [ -x "$HB" ]; then
  printf '{hbb}%s{hbe}\n' "$HB"
  printf '{hvb}%s{hve}\n' "$("$HB" --version 2>/dev/null)"
fi
"#
    )
}

/// Slice the text between the first `begin` and the next `end` after it.
pub(crate) fn between<'a>(text: &'a str, begin: &str, end: &str) -> Option<&'a str> {
    let start = text.find(begin)? + begin.len();
    let rest = &text[start..];
    let stop = rest.find(end)?;
    Some(&rest[..stop])
}

/// Parse the probe script's stdout into a [`ReachableProbe`]. Pure, so the
/// marker framing and login-shell-noise stripping are directly testable.
pub fn parse_probe_output(stdout: &str, hub: &Version) -> ReachableProbe {
    let _ = hub; // compatibility is derived lazily by callers via ResolvedBinary
    let platform = match between(stdout, M_OS.0, M_OS.1) {
        Some(os_block) => {
            let mut halves = os_block.splitn(2, M_OS_SEP);
            let s = halves.next().unwrap_or("").trim();
            let m = halves.next().unwrap_or("").trim();
            detect_platform(s, m)
        }
        // No OS marker at all: treat as an unusable OS so setup refuses
        // rather than guessing.
        None => Err(PlatformError::UnsupportedOs(String::new())),
    };

    let path_binary = between(stdout, M_PATHBIN.0, M_PATHBIN.1)
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| ResolvedBinary {
            path: p.to_string(),
            version: between(stdout, M_PATHVER.0, M_PATHVER.1).and_then(parse_version_output),
        });

    let shelbi_bin = between(stdout, M_HOMEBIN.0, M_HOMEBIN.1)
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| ResolvedBinary {
            path: p.to_string(),
            version: between(stdout, M_HOMEVER.0, M_HOMEVER.1).and_then(parse_version_output),
        });

    ReachableProbe {
        platform,
        path_binary,
        shelbi_bin,
    }
}

/// Classify a failed probe `ExecOutput` as unreachable vs auth-denied vs a
/// ran-but-failed script. Returns `None` when it is not a transport/auth
/// failure (the script ran). Pure for testability.
pub fn classify_probe_failure(out: &ExecOutput) -> Option<MachineProbe> {
    if out.success() {
        return None;
    }
    // Its SSH server answered, whatever `ssh` says about the connection after.
    if let Some(detail) = tailscale_line(&out.stderr).filter(|_| out.code == Some(255)) {
        return Some(MachineProbe::AuthDenied { detail });
    }
    let text = format!("{}\n{}", out.stdout, out.stderr).to_ascii_lowercase();
    if HOST_KEY_MARKERS.iter().any(|m| text.contains(m)) {
        // A changed key comes with a box of `@`s around it.
        let detail = match text.contains("remote host identification has changed") {
            true => "it isn’t the key SSH has on record".into(),
            false => first_nonempty_line(&out.stderr),
        };
        return Some(MachineProbe::HostKey { detail });
    }
    if AUTH_MARKERS.iter().any(|m| text.contains(m)) {
        return Some(MachineProbe::AuthDenied {
            detail: first_nonempty_line(&out.stderr),
        });
    }
    if out.code == Some(255) || UNREACHABLE_MARKERS.iter().any(|m| text.contains(m)) {
        return Some(MachineProbe::Unreachable {
            detail: first_nonempty_line(&out.stderr),
        });
    }
    None
}

/// What to do when Tailscale waits for someone to approve the sign-in.
pub(crate) fn approval_message(host: &str, link: &ApprovalLink) -> String {
    format!("{}: {link}", ssh::needs_approval(host))
}

/// What to do when `detail` is Tailscale's own refusal ([`tailscale_line`]), as
/// no SSH key helps then. `again` is how the sentence about trying again starts.
pub(crate) fn tailscale_message(host: &str, detail: &str, again: &str) -> Option<String> {
    let why = detail.strip_prefix("tailscale:")?.trim().trim_end_matches('.');
    Some(format!(
        "SSH reached {host}, but Tailscale refused the sign-in: {why}. Your tailnet policy has to allow it. {again}"
    ))
}

/// Stands in for a failed command's own words when it said nothing.
pub(crate) const NO_DIAGNOSTIC: &str = "(no diagnostic)";

pub(crate) fn first_nonempty_line(s: &str) -> String {
    s.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or(NO_DIAGNOSTIC)
        .to_string()
}

/// The last line with anything on it: what a tool that failed ends with,
/// under any login banner SSH printed first. Empty when there is none.
fn last_nonempty_line(s: &str) -> String {
    s.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("").to_string()
}

/// Run the probe against a remote and classify the result. `Err` from the exec
/// (timeout) becomes [`MachineProbe::Unreachable`].
pub fn probe_machine(exec: &dyn RemoteExec, hub: &Version) -> MachineProbe {
    match exec.run_script(&probe_script()) {
        Err(e) => match shelbi_ssh::approval_of(&e) {
            Some(link) => MachineProbe::NeedsApproval { link: link.clone() },
            None => MachineProbe::Unreachable { detail: e.to_string() },
        },
        Ok(out) => {
            if let Some(failure) = classify_probe_failure(&out) {
                return failure;
            }
            MachineProbe::Reachable(parse_probe_output(&out.stdout, hub))
        }
    }
}

/// Wall-clock bound on one machines-view reachability probe. Short so a wedged
/// host fails fast into [`Reachability::Unreachable`] rather than holding the
/// prober thread for the install-sized default `SshExec` deadline.
pub const REACHABILITY_PROBE_DEADLINE: Duration = Duration::from_secs(10);

/// The machines views' live probe of `host`: what Tailscale already says about
/// it, else an SSH `true` with a [`REACHABILITY_PROBE_DEADLINE`], over the
/// shared `shelbi_ssh` transport (the same ControlMaster and reverse forward
/// the poller uses). Blocking: run it on a reachability prober's thread
/// (`shelbi_app::reachability`), never a UI thread. Shared by the TUI and the
/// desktop app.
pub fn probe_host_reachability(host: &str) -> Reachability {
    let target = Host::Ssh {
        host: host.to_string(),
    };
    let exec = SshExec::with_deadline(target, host.to_string(), REACHABILITY_PROBE_DEADLINE);
    probe_tailnet_host(&exec, host)
}

/// [`probe_reachability`], for a host that may be a tailnet machine. One
/// Tailscale says is offline isn't tried at all, and an answer is noted for
/// every other process ([`tailnet::note_answer`]). For any other host, and
/// without Tailscale, this is [`probe_reachability`].
fn probe_tailnet_host(exec: &dyn RemoteExec, host: &str) -> Reachability {
    let known = |failure| {
        let now = Utc::now();
        match tailnet::machine_state(tailnet::read().as_deref(), host, failure, now) {
            MachineState::Offline(offline) => Some(Reachability::Unreachable {
                // What a Shelbi that doesn't know `offline` shows.
                error: offline.short(now),
                offline: Some(offline.into()),
            }),
            // It was renamed: the new name is the whole answer.
            MachineState::Unreachable(u)
                if u.renamed_to.is_some() && u.failure.part != tailnet::FailedPart::Shelbi =>
            {
                u.sentence(host).map(Reachability::unreachable)
            }
            _ => None,
        }
    };
    if let Some(offline) = known(None) {
        return offline;
    }
    match try_ssh(exec) {
        Ok(()) => {
            tailnet::note_answer(host);
            Reachability::Reachable
        }
        // It may have gone offline while SSH was waiting for it.
        Err(failure) => known(Some(tailnet_failure(&failure))).unwrap_or_else(|| unreachable_because(failure)),
    }
}

/// An SSH failure as `shelbi_state::tailnet`, which can't see `shelbi_ssh`,
/// takes it.
pub fn tailnet_failure(failure: &ConnectionFailure) -> tailnet::Failure {
    tailnet::Failure {
        part: match failure.part {
            FailedPart::Ssh => tailnet::FailedPart::Ssh,
            FailedPart::SignIn => tailnet::FailedPart::SignIn,
            FailedPart::Shelbi => tailnet::FailedPart::Shelbi,
        },
        line: failure.line.clone(),
        approval: failure.approval.clone(),
    }
}

/// A lightweight "is this host answering right now" probe for the machines
/// view's background prober. It runs a trivial `true` over the remote through
/// the [`RemoteExec`] seam — the same SSH host-routing (ControlMaster + reverse
/// forward) the poller uses — and classifies the result into a [`Reachability`].
///
/// Deliberately much cheaper than [`probe_machine`]: it does *not* load the
/// interactive login shell or resolve binaries, because reachability is a
/// liveness question, not a resolution one, and it runs on a short cadence. For
/// the view's purposes an auth refusal and a connect-level failure are both
/// "not reachable" (each keeps its own diagnostic); only a clean exit is
/// [`Reachability::Reachable`]. Pure over the seam, so it is testable with a
/// fake and needs no real host.
pub fn probe_reachability(exec: &dyn RemoteExec) -> Reachability {
    try_ssh(exec).map_or_else(unreachable_because, |()| Reachability::Reachable)
}

fn unreachable_because(failure: ConnectionFailure) -> Reachability {
    Reachability::unreachable(failure.line.unwrap_or_else(|| NO_DIAGNOSTIC.to_string()))
}

/// Run `true` over there, and say what failed when it doesn't exit 0.
pub fn try_ssh(exec: &dyn RemoteExec) -> Result<(), ConnectionFailure> {
    match exec.run_script("true") {
        // The transport itself failed or timed out (an unreachable host, or a
        // Tailscale-SSH wedge the deadline killed): unreachable, IO error as the
        // reason.
        Err(e) if shelbi_ssh::approval_of(&e).is_some() => Err(e.into()),
        Err(e) => Err(ConnectionFailure {
            part: FailedPart::Ssh,
            code: None,
            line: Some(first_nonempty_line(&e.to_string())),
            approval: None,
        }),
        Ok(out) if out.success() => Ok(()),
        // `ssh`'s last line, the same one a dead relay reports. Any failure
        // counts, even a bare `true` that ran and didn't exit 0: the host
        // isn't usably answering.
        Ok(out) => Err(classify_failure(out.code, &out.stderr)),
    }
}

// ===========================================================================
// Status view
// ===========================================================================

/// The resolved `shelbi` a machine would run: a compatible PATH binary if one
/// exists, else the managed `~/.shelbi/bin/shelbi` (whether or not it is
/// installed yet). This is what `shelbi machine status` reports.
#[derive(Debug, Clone)]
pub struct EffectiveBinary {
    pub path: String,
    pub version: Option<Version>,
    pub compatible: bool,
    pub source: &'static str,
    /// True when the chosen binary is not actually present yet (the managed
    /// path, no install done). Status shows this as "not installed".
    pub needs_install: bool,
}

impl ReachableProbe {
    /// The `shelbi` on the login PATH that an install leaves alone: one this
    /// hub can't use, and not the managed copy found through the PATH.
    fn left_alone(&self, hub: &Version) -> Option<&ResolvedBinary> {
        let managed = self.shelbi_bin.as_ref().map(|b| b.path.as_str());
        self.path_binary
            .as_ref()
            .filter(|b| !b.is_compatible(hub) && Some(b.path.as_str()) != managed)
    }

    /// The binary this machine would run against `hub`. Prefers a compatible
    /// PATH binary; otherwise a compatible managed copy; otherwise names the
    /// managed path as the install target.
    pub fn effective(&self, hub: &Version) -> EffectiveBinary {
        if let Some(b) = &self.path_binary {
            if b.is_compatible(hub) {
                return EffectiveBinary {
                    path: b.path.clone(),
                    version: b.version,
                    compatible: true,
                    source: SOURCE_PATH,
                    needs_install: false,
                };
            }
        }
        if let Some(b) = &self.shelbi_bin {
            return EffectiveBinary {
                path: b.path.clone(),
                version: b.version,
                compatible: b.is_compatible(hub),
                source: SOURCE_SHELBI_BIN,
                needs_install: false,
            };
        }
        // Nothing usable yet: the managed path is where setup will install.
        EffectiveBinary {
            path: MANAGED_BIN_DISPLAY.to_string(),
            version: None,
            compatible: false,
            source: SOURCE_SHELBI_BIN,
            needs_install: true,
        }
    }
}

/// Display form of the managed install path (the remote's `$HOME` is not known
/// hub-side, so show it tilde-relative).
pub const MANAGED_BIN_DISPLAY: &str = "~/.shelbi/bin/shelbi";

/// Build the durable [`MachineRecord`] for a resolved effective binary on
/// SSH destination `host`. Only written when the binary actually exists (a
/// resolved version is present).
pub fn record_for(effective: &EffectiveBinary, host: &str) -> Option<MachineRecord> {
    let version = effective.version?;
    Some(MachineRecord {
        path: effective.path.clone(),
        version: version.to_string(),
        compatible: effective.compatible,
        source: effective.source.to_string(),
        checked_at: chrono::Utc::now(),
        host: Some(host.to_string()),
    })
}

/// [`record_for`] the `shelbi` the machine has now, with its full path. `None`
/// when there isn't one or the machine can't be asked.
pub fn probe_record(exec: &dyn RemoteExec, hub: &Version, host: &str) -> Option<MachineRecord> {
    match probe_machine(exec, hub) {
        MachineProbe::Reachable(reachable) => record_for(&reachable.effective(hub), host),
        _ => None,
    }
}

// ===========================================================================
// Setup (install)
// ===========================================================================

/// Where an installed binary came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallSource {
    /// The machine downloaded the release itself.
    Release,
    /// The machine couldn't download it, so the hub did and copied it over.
    ReleaseViaHub,
    /// The hub's version has no release, so its own binary was copied.
    HubBinary,
}

/// What `shelbi machine setup` did.
#[derive(Debug, Clone)]
pub enum SetupAction {
    /// A compatible binary was already in place; nothing changed (idempotent).
    AlreadyCompatible {
        path: String,
        version: Version,
        source: &'static str,
    },
    /// A matching binary was installed to `~/.shelbi/bin/shelbi`.
    Installed {
        path: String,
        version: Version,
        /// The older managed copy this replaced, when there was one.
        updated_from: Option<Version>,
        /// An unusable `shelbi` found on the PATH and left untouched; the
        /// managed copy was installed alongside it.
        alongside: Option<ResolvedBinary>,
        from: InstallSource,
    },
}

/// A setup failure. Every one leaves the machine's `shelbi` as it was
/// (a lost connection may have finished the install; repeating it is safe).
/// [`SetupError::message`] says what failed, what changed, and what to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupError {
    Unreachable(String),
    AuthDenied(String),
    NeedsApproval(ApprovalLink),
    HostKey(String),
    UnsupportedPlatform(PlatformError),
    ReadOnlyHome(String),
    /// Neither the remote nor the hub could reach `site` for the artifact;
    /// `detail` is the hub's error.
    NoNetwork { site: String, detail: String },
    /// The download didn't match its published checksum.
    Checksum(String),
    /// The hub runs a version with no release, and its own binary doesn't fit
    /// the machine.
    NoRelease,
    /// The new binary didn't run there, so it wasn't put in place. `detail` is
    /// the first line of its error; `kept` says a previous copy is still there.
    WontRun { version: Version, detail: String, kept: bool },
    /// The managed copy is newer than the hub, so setup won't replace it.
    ManagedNewer { installed: Version, hub: Version },
    /// The machine runs a `shelbi` someone installed another way, which Shelbi
    /// never touches, and the hub needs exactly its own version there.
    PathInstall { path: String, installed: Option<Version>, hub: Version },
    /// The connection dropped after the machine had answered.
    ConnectionLost(String),
    /// The install outlasted its deadline and was stopped.
    TimedOut(String),
    InstallFailed(String),
}

impl std::fmt::Display for SetupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message("the machine"))
    }
}

impl std::error::Error for SetupError {}

impl PlatformError {
    /// What was seen, and the way forward.
    pub fn message(&self) -> String {
        let what = match self {
            PlatformError::UnsupportedOs(os) if os.is_empty() => "this machine’s OS".to_string(),
            PlatformError::UnsupportedOs(os) => format!("this machine’s OS ({os})"),
            PlatformError::UnsupportedArch(arch) => arch.clone(),
        };
        format!("Shelbi doesn’t publish a CLI for {what}. Build Shelbi there from source, then try again.")
    }
}

impl SetupError {
    /// [`Self::message`] about the machine `name`, after what Tailscale says about
    /// `host` when that is that it's offline.
    pub fn failure_message(&self, host: &str, name: &str) -> String {
        match self {
            SetupError::Unreachable(_) => crate::machine_readiness::after_offline(host, name, self.message(name)),
            SetupError::HostKey(_) if ssh::in_force(host).is_tailscale() => ssh::wrong_tailnet_key(name),
            _ => self.message(name),
        }
    }

    /// What failed on `host`, whether anything there changed, and what to do
    /// next: the one wording the CLI and the forms show.
    pub fn message(&self, host: &str) -> String {
        let here = shelbi_app::settings::workspaces::LOCAL_PHRASE;
        // A tool's own words, in parentheses, when there are any.
        let why = |d: &str| match d.trim().trim_end_matches('.') {
            "" => String::new(),
            d => format!(" ({d})"),
        };
        let unchanged = format!("Nothing on {host} was changed.");
        match self {
            SetupError::Unreachable(d) => format!("SSH couldn’t reach {host}{}. Check it’s on, then try again.", why(d)),
            SetupError::AuthDenied(d) => tailscale_message(host, d, "Then try again.").unwrap_or_else(|| {
                format!(
                    "SSH couldn’t log in to {host}{}. Make sure your keys log in without a prompt, then try again.",
                    why(d)
                )
            }),
            SetupError::NeedsApproval(link) => approval_message(host, link),
            SetupError::HostKey(d) => format!(
                "SSH doesn’t trust {host}’s host key{}. Verify it with `ssh` in a terminal, then try again.",
                why(d)
            ),
            SetupError::UnsupportedPlatform(p) => p.message(),
            SetupError::ReadOnlyHome(d) => format!(
                "Shelbi can’t write to ~/.shelbi/bin on {host}{}. {unchanged} Make it writable, then try again.",
                why(d)
            ),
            SetupError::NoNetwork { site, detail } => format!(
                "{host} couldn’t reach {site}, and neither could {here}{}. {unchanged} Check the network, then \
                 try again.",
                why(detail)
            ),
            SetupError::Checksum(d) => format!(
                "The download didn’t match its checksum, so it wasn’t installed{}. {unchanged} Try again.",
                why(d)
            ),
            SetupError::NoRelease => format!(
                "This is a development build of Shelbi, and there’s no release to install on {host}. {unchanged} \
                 Build Shelbi there from source, then try again."
            ),
            SetupError::WontRun { version, detail, kept } => format!(
                "Shelbi {version} doesn’t run on {host}: {}. {}",
                detail.trim().trim_end_matches('.'),
                if *kept { "The previous version was kept.".to_string() } else { unchanged }
            ),
            SetupError::ManagedNewer { installed, hub } => newer_managed_message(host, installed, hub),
            SetupError::PathInstall { path, installed, hub } => format!(
                "{host} runs {} at {path}, which Shelbi didn’t install. {unchanged} Update it there to {hub}, then \
                 try again.",
                installed.map_or("a shelbi with no version".to_string(), |v| format!("Shelbi {v}"))
            ),
            SetupError::ConnectionLost(d) => {
                format!("The connection dropped{}. Try again, it’s safe to repeat.", why(d))
            }
            SetupError::TimedOut(d) => {
                format!("{host} didn’t finish installing in time{}. Try again, it’s safe to repeat.", why(d))
            }
            SetupError::InstallFailed(d) => format!("The install on {host} failed{}. {unchanged} Try again.", why(d)),
        }
    }

    /// Whether running setup again could help without anything else changing
    /// first. A connection failure is retried by checking again instead.
    pub fn retry_helps(&self) -> bool {
        !matches!(
            self,
            SetupError::Unreachable(_)
                | SetupError::AuthDenied(_)
                | SetupError::NeedsApproval(_)
                | SetupError::HostKey(_)
                | SetupError::UnsupportedPlatform(_)
                | SetupError::NoRelease
                | SetupError::ManagedNewer { .. }
        )
    }
}

/// `host`'s managed copy is newer than this hub: updating the hub is the fix,
/// since replacing that copy would be a downgrade.
pub(crate) fn newer_managed_message(host: &str, installed: &Version, hub: &Version) -> String {
    let here = shelbi_app::settings::workspaces::LOCAL_PHRASE;
    let (theirs, ours) = if installed.line() == hub.line() {
        (installed.to_string(), hub.to_string())
    } else {
        (installed.line(), hub.line())
    };
    format!("{host} has Shelbi {theirs} in ~/.shelbi/bin, newer than {here}’s {ours}. Update {here}.")
}

// Sentinel exit codes the install scripts use so failure classification is
// deterministic (and testable through the fake exec).
const EXIT_HOME_UNWRITABLE: i32 = 10;
const EXIT_DOWNLOAD_FAILED: i32 = 20;
/// The server answered that the artifact doesn't exist (an unreleased hub).
const EXIT_NOT_PUBLISHED: i32 = 21;
const EXIT_CHECKSUM_FAILED: i32 = 30;
const EXIT_EXTRACT_FAILED: i32 = 40;
/// The staged binary didn't run, so it was never put in place.
const EXIT_WONT_RUN: i32 = 50;

const M_INSTALLED: (&str, &str) = ("\u{1}INSB\u{1}", "\u{1}INSE\u{1}");
/// The first line of a staged binary's error.
const M_RUNERR: (&str, &str) = ("\u{1}REB\u{1}", "\u{1}REE\u{1}");
/// Printed with [`M_RUNERR`] when a previous copy is still in place.
const M_KEPT: &str = "\u{1}KEPT\u{1}";

/// The opening every install script shares: a scratch directory inside
/// `~/.shelbi/bin`, which proves it's writable and keeps the final rename on
/// one filesystem. It's removed however the script ends, and so are the folders
/// it made, when nothing was installed in them.
fn script_open() -> String {
    format!(
        r#"set -u
BIN_DIR="$HOME/.shelbi/bin"
TARGET="$BIN_DIR/shelbi"
MADE_HOME=; [ -d "$HOME/.shelbi" ] || MADE_HOME=1
MADE_BIN=; [ -d "$BIN_DIR" ] || MADE_BIN=1
mkdir -p "$BIN_DIR" || exit {home}
WORK=$(mktemp -d "$BIN_DIR/.shelbi-setup.XXXXXX") || exit {home}
trap 'rm -rf "$WORK"; [ -z "$MADE_BIN" ] || rmdir "$BIN_DIR" 2>/dev/null; [ -z "$MADE_HOME" ] || rmdir "$HOME/.shelbi" 2>/dev/null' EXIT
trap 'exit 1' HUP INT TERM
"#,
        home = EXIT_HOME_UNWRITABLE,
    )
}

/// The ending every install script shares: run the staged `$WORK/shelbi`, and
/// only if it reports a version this hub can use, rename it over the target.
/// A binary that doesn't run never displaces the one that's there. A
/// `shelbi-sim` that came along goes in first; a simulator that is running
/// keeps the file it was started from.
fn script_place(hub: &Version) -> String {
    let (ib, ie) = M_INSTALLED;
    let (rb, re) = M_RUNERR;
    format!(
        r#"chmod +x "$WORK/shelbi" || exit {ex}
OUT=$("$WORK/shelbi" --version 2>"$WORK/run.err" </dev/null)
CODE=$?
case "$CODE $OUT" in
  "0 shelbi {line}."*) ;;
  *)
    ERR=$(sed -n '/[^[:space:]]/{{p;q;}}' "$WORK/run.err")
    [ -n "$ERR" ] || [ "$CODE" = 0 ] || ERR="it exited with status $CODE"
    [ -n "$ERR" ] || ERR="it reported the version \"$OUT\""
    printf '{rb}%s{re}\n' "$ERR"
    [ ! -e "$TARGET" ] || printf '{kept}\n'
    exit {run}
    ;;
esac
if [ -d "$TARGET" ]; then
  echo "$TARGET is a directory" >&2
  exit {ex}
fi
if [ -f "$WORK/shelbi-sim" ]; then
  chmod +x "$WORK/shelbi-sim" && mv -f "$WORK/shelbi-sim" "$BIN_DIR/shelbi-sim" || exit {ex}
fi
mv -f "$WORK/shelbi" "$TARGET" || exit {ex}
printf '{ib}%s{ie}\n' "$OUT"
"#,
        ex = EXIT_EXTRACT_FAILED,
        run = EXIT_WONT_RUN,
        kept = M_KEPT,
        line = hub.line(),
    )
}

/// Unpack the release tarball at `$WORK/release.tar.gz` to `$WORK/shelbi`, and
/// to `$WORK/shelbi-sim` when it holds one (a Mac's does).
fn script_untar() -> String {
    format!(
        r#"tar -xzf "$WORK/release.tar.gz" -C "$WORK" shelbi 2>/dev/null || tar -xzf "$WORK/release.tar.gz" -C "$WORK" || exit {ex}
[ -f "$WORK/shelbi" ] || exit {ex}
[ -f "$WORK/shelbi-sim" ] || tar -xzf "$WORK/release.tar.gz" -C "$WORK" shelbi-sim 2>/dev/null || true
"#,
        ex = EXIT_EXTRACT_FAILED,
    )
}

/// The remote install script: download the artifact + checksums for the hub's
/// version, verify sha256, and install the `shelbi` in it to
/// `~/.shelbi/bin/shelbi`. Pure text (snapshot-testable). Exit codes are the
/// `EXIT_*` sentinels above.
pub fn install_script(artifact: &str, base_url: &str, hub: &Version) -> String {
    format!(
        r#"{open}ART='{artifact}'
BASE='{base_url}'
dl() {{
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL --connect-timeout 10 -o "$2" "$1" 2>"$WORK/dl.err" && return 0
  elif command -v wget >/dev/null 2>&1; then
    LC_ALL=C wget -O "$2" "$1" 2>"$WORK/dl.err" && return 0
  else
    echo "curl and wget are both missing" >"$WORK/dl.err"
  fi
  cat "$WORK/dl.err" >&2
  grep -Eq 'error: 404|ERROR 404|HTTP/[0-9.]+ 404' "$WORK/dl.err" && return 4
  return 1
}}
dl "$BASE/$ART" "$WORK/release.tar.gz" || {{ [ $? = 4 ] && exit {missing}; exit {dl}; }}
dl "$BASE/checksums.txt" "$WORK/checksums.txt" || {{ [ $? = 4 ] && exit {sum}; exit {dl}; }}
EXP=$(awk -v a="$ART" '$2==a {{print $1}}' "$WORK/checksums.txt" | head -n1)
[ -n "$EXP" ] || exit {sum}
if command -v sha256sum >/dev/null 2>&1; then
  GOT=$(sha256sum "$WORK/release.tar.gz" | awk '{{print $1}}')
elif command -v shasum >/dev/null 2>&1; then
  GOT=$(shasum -a 256 "$WORK/release.tar.gz" | awk '{{print $1}}')
else
  echo "sha256sum and shasum are both missing" >&2
  exit {sum}
fi
[ "$EXP" = "$GOT" ] || exit {sum}
{untar}{place}"#,
        open = script_open(),
        untar = script_untar(),
        place = script_place(hub),
        dl = EXIT_DOWNLOAD_FAILED,
        missing = EXIT_NOT_PUBLISHED,
        sum = EXIT_CHECKSUM_FAILED,
    )
}

/// The script for a release the hub fetched: the verified tarball arrives on
/// stdin (checksum already checked hub-side) and is installed the same way.
pub fn install_from_stdin_script(hub: &Version) -> String {
    format!(
        r#"{open}cat >"$WORK/release.tar.gz" || exit {ex}
{untar}{place}"#,
        open = script_open(),
        untar = script_untar(),
        place = script_place(hub),
        ex = EXIT_EXTRACT_FAILED,
    )
}

/// The script for the hub's own binary: it arrives gzipped on stdin. A copy
/// cut short fails to unpack rather than installing part of a binary.
pub fn install_binary_script(hub: &Version) -> String {
    format!(
        r#"{open}gzip -dc >"$WORK/shelbi" || exit {ex}
{place}"#,
        open = script_open(),
        place = script_place(hub),
        ex = EXIT_EXTRACT_FAILED,
    )
}

/// Parse the installed version out of an install script's stdout.
fn parse_installed_version(stdout: &str) -> Option<Version> {
    between(stdout, M_INSTALLED.0, M_INSTALLED.1).and_then(parse_version_output)
}

/// A staged binary's error without the scratch path the loader puts around it:
/// `/home/me/.shelbi/bin/.shelbi-setup.x1/shelbi: libc.so.6: version ... not
/// found (required by /home/me/...)`.
fn clean_run_error(line: &str) -> String {
    const STAGED: &str = "/shelbi: ";
    let line = match (line.find(".shelbi-setup."), line.find(STAGED)) {
        (Some(dir), Some(end)) if dir < end => &line[end + STAGED.len()..],
        _ => line,
    };
    let line = match line.find(" (required by ") {
        Some(i) if line[i..].contains(".shelbi-setup.") => &line[..i],
        _ => line,
    };
    line.trim().to_string()
}

/// How an install script ended, when it didn't install.
#[derive(Debug, Clone, PartialEq, Eq)]
enum InstallFailure {
    /// The machine couldn't download the release: the hub can supply it.
    /// `published: false` when the server said there is no such release.
    Download { published: bool },
    Failed(SetupError),
}

/// Map an install script's end to its failure, or `None` if it succeeded.
/// Pure. `hub` is the version it was installing.
fn classify_install_exit(out: &ExecOutput, hub: &Version) -> Option<InstallFailure> {
    if out.success() {
        return None;
    }
    let detail = last_nonempty_line(&out.stderr);
    let failed = InstallFailure::Failed;
    Some(match out.code {
        Some(EXIT_HOME_UNWRITABLE) => failed(SetupError::ReadOnlyHome(detail)),
        Some(EXIT_DOWNLOAD_FAILED) => InstallFailure::Download { published: true },
        Some(EXIT_NOT_PUBLISHED) => InstallFailure::Download { published: false },
        Some(EXIT_CHECKSUM_FAILED) => failed(SetupError::Checksum(detail)),
        Some(EXIT_EXTRACT_FAILED) => failed(SetupError::InstallFailed(if detail.is_empty() {
            "it couldn’t be unpacked".into()
        } else {
            detail
        })),
        Some(EXIT_WONT_RUN) => failed(SetupError::WontRun {
            version: *hub,
            detail: between(&out.stdout, M_RUNERR.0, M_RUNERR.1).map(clean_run_error).unwrap_or(detail),
            kept: out.stdout.contains(M_KEPT),
        }),
        // ssh's own exit (or ssh killed): the machine had already answered.
        Some(255) | None => failed(SetupError::ConnectionLost(detail)),
        Some(c) => failed(SetupError::InstallFailed(if detail.is_empty() {
            format!("exit {c}")
        } else {
            detail
        })),
    })
}

/// An install step that couldn't run to its end, on a machine that had
/// answered.
fn install_io_error(e: io::Error) -> SetupError {
    match e.kind() {
        io::ErrorKind::TimedOut => SetupError::TimedOut(e.to_string()),
        _ => SetupError::ConnectionLost(e.to_string()),
    }
}

/// The server in a release base URL, for messages.
fn site_of(base_url: &str) -> String {
    let rest = base_url.split_once("://").map_or(base_url, |(_, r)| r);
    rest.split('/').next().unwrap_or(rest).to_string()
}

/// Run `shelbi machine setup` against a remote.
///
/// Idempotent: if a compatible `shelbi` is already on the PATH, or a compatible
/// managed copy is already in `~/.shelbi/bin`, nothing is installed. Otherwise
/// the matching release is fetched and installed to `~/.shelbi/bin/shelbi`:
/// alongside (never over) an unusable `shelbi` on the PATH, and over an older
/// managed copy. A newer managed copy is never replaced. When the remote can't
/// download the release, it is fetched and verified on the hub and copied over
/// SSH; when the hub's version was never released, the hub's own binary is
/// copied if the OS and CPU match.
pub fn setup(
    exec: &dyn RemoteExec,
    fetch: &dyn HubFetch,
    hub: &Version,
) -> Result<SetupAction, SetupError> {
    setup_watched(exec, fetch, hub, Match::Line, &|_| {})
}

/// How close an installed `shelbi` must be for [`setup_watched`] to keep it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Match {
    /// The same `major.minor`: enough for the hub to run workers through it.
    Line,
    /// Exactly the hub's version: what the desktop's full window needs. Judged
    /// on the `shelbi` a connection finds first (the PATH's, then the managed
    /// copy), since putting another beside that one changes nothing.
    Exact,
}

/// What [`setup_watched`] got to, for a checklist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupProgress {
    /// SSH connected and the machine said what it is.
    Probed(Result<Platform, PlatformError>),
    /// About to put the hub's version there.
    Installing,
}

/// [`setup`], keeping only a `shelbi` that matches as `wants` says, and calling
/// `progress` as it goes.
pub fn setup_watched(
    exec: &dyn RemoteExec,
    fetch: &dyn HubFetch,
    hub: &Version,
    wants: Match,
    progress: &dyn Fn(SetupProgress),
) -> Result<SetupAction, SetupError> {
    let reachable = match probe_machine(exec, hub) {
        MachineProbe::Unreachable { detail } => return Err(SetupError::Unreachable(detail)),
        MachineProbe::AuthDenied { detail } => return Err(SetupError::AuthDenied(detail)),
        MachineProbe::NeedsApproval { link } => return Err(SetupError::NeedsApproval(link)),
        MachineProbe::HostKey { detail } => return Err(SetupError::HostKey(detail)),
        MachineProbe::Reachable(r) => r,
    };
    progress(SetupProgress::Probed(reachable.platform.clone()));

    // Idempotency: a usable binary is kept, whatever the platform publishes.
    match wants {
        Match::Line => {
            for (binary, source) in [
                (&reachable.path_binary, SOURCE_PATH),
                (&reachable.shelbi_bin, SOURCE_SHELBI_BIN),
            ] {
                if let Some(b) = binary {
                    if let (true, Some(version)) = (b.is_compatible(hub), b.version) {
                        return Ok(SetupAction::AlreadyCompatible {
                            path: b.path.clone(),
                            version,
                            source,
                        });
                    }
                }
            }
        }
        Match::Exact => {
            let managed = reachable.shelbi_bin.as_ref().map(|b| b.path.as_str());
            let theirs = reachable.path_binary.as_ref().filter(|b| Some(b.path.as_str()) != managed);
            let found = theirs.or(reachable.shelbi_bin.as_ref());
            if let Some((b, version)) = found.and_then(|b| b.version.filter(|v| v == hub).map(|v| (b, v))) {
                return Ok(SetupAction::AlreadyCompatible {
                    path: b.path.clone(),
                    version,
                    source: if theirs.is_some() { SOURCE_PATH } else { SOURCE_SHELBI_BIN },
                });
            }
            if let Some(theirs) = theirs {
                return Err(SetupError::PathInstall {
                    path: theirs.path.clone(),
                    installed: theirs.version,
                    hub: *hub,
                });
            }
        }
    }

    let managed = reachable.shelbi_bin.as_ref().and_then(|b| b.version);
    let newer = |v: &Version| match wants {
        Match::Line => classify_compat(v, hub) == Compat::TooNew,
        Match::Exact => (v.major, v.minor, v.patch) > (hub.major, hub.minor, hub.patch),
    };
    if let Some(installed) = managed.filter(newer) {
        return Err(SetupError::ManagedNewer { installed, hub: *hub });
    }

    let alongside = reachable.left_alone(hub).cloned();
    let platform = reachable.platform.map_err(SetupError::UnsupportedPlatform)?;
    let artifact = platform.artifact();

    progress(SetupProgress::Installing);
    let base_url = release_base_url(hub);
    let out = exec
        .run_script(&install_script(&artifact, &base_url, hub))
        .map_err(install_io_error)?;
    let (out, from) = match classify_install_exit(&out, hub) {
        None => (out, InstallSource::Release),
        Some(InstallFailure::Failed(e)) => return Err(e),
        Some(InstallFailure::Download { published }) => {
            let (script, bytes, from) = hub_supply(fetch, platform, &artifact, &base_url, published, hub)?;
            let copy = exec.run_script_with_stdin(&script, &bytes).map_err(install_io_error)?;
            match classify_install_exit(&copy, hub) {
                None => (copy, from),
                Some(InstallFailure::Failed(e)) => return Err(e),
                Some(InstallFailure::Download { .. }) => {
                    return Err(SetupError::InstallFailed(last_nonempty_line(&copy.stderr)))
                }
            }
        }
    };
    let version = parse_installed_version(&out.stdout)
        // It ended well but its answer didn't arrive.
        .ok_or_else(|| SetupError::ConnectionLost(String::new()))?;
    Ok(SetupAction::Installed {
        path: MANAGED_BIN_DISPLAY.to_string(),
        version,
        updated_from: managed,
        alongside,
        from,
    })
}

/// What the hub copies over when the machine couldn't download the release
/// itself: the release it fetches, or, when there is no such release, its own
/// binary. Returns the script to run, its stdin, and the source.
fn hub_supply(
    fetch: &dyn HubFetch,
    platform: Platform,
    artifact: &str,
    base_url: &str,
    published: bool,
    hub: &Version,
) -> Result<(String, Vec<u8>, InstallSource), SetupError> {
    if published {
        match fetch.fetch_verified(
            &format!("{base_url}/{artifact}"),
            &format!("{base_url}/checksums.txt"),
            artifact,
        ) {
            Ok(bytes) => return Ok((install_from_stdin_script(hub), bytes, InstallSource::ReleaseViaHub)),
            Err(HubFetchError::NotPublished) => {}
            Err(HubFetchError::NoNetwork(detail)) => {
                return Err(SetupError::NoNetwork {
                    site: site_of(base_url),
                    detail,
                })
            }
            Err(HubFetchError::Checksum(d)) => return Err(SetupError::Checksum(d)),
            Err(HubFetchError::Other(d)) => return Err(SetupError::InstallFailed(d)),
        }
    }
    match fetch.own_binary(platform) {
        Ok(Some(bytes)) => Ok((install_binary_script(hub), bytes, InstallSource::HubBinary)),
        Ok(None) => Err(SetupError::NoRelease),
        Err(HubFetchError::Other(d) | HubFetchError::NoNetwork(d) | HubFetchError::Checksum(d)) => {
            Err(SetupError::InstallFailed(d))
        }
        Err(HubFetchError::NotPublished) => Err(SetupError::NoRelease),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    // ---- platform / artifact ------------------------------------------

    #[test]
    fn detect_platform_maps_uname_synonyms() {
        assert_eq!(
            detect_platform("Darwin", "arm64").unwrap(),
            Platform {
                os: Os::Darwin,
                arch: Arch::Arm64
            }
        );
        assert_eq!(
            detect_platform("Linux\n", " x86_64 ").unwrap(),
            Platform {
                os: Os::Linux,
                arch: Arch::X86_64
            }
        );
        // synonyms
        assert_eq!(detect_platform("linux", "amd64").unwrap().arch, Arch::X86_64);
        assert_eq!(detect_platform("Linux", "aarch64").unwrap().arch, Arch::Arm64);
    }

    #[test]
    fn detect_platform_rejects_unknowns() {
        assert_eq!(
            detect_platform("FreeBSD", "x86_64"),
            Err(PlatformError::UnsupportedOs("FreeBSD".into()))
        );
        assert_eq!(
            detect_platform("Linux", "riscv64"),
            Err(PlatformError::UnsupportedArch("riscv64".into()))
        );
    }

    #[test]
    fn artifact_names_match_goreleaser() {
        let cases = [
            (Os::Darwin, Arch::Arm64, "shelbi_Darwin_arm64.tar.gz"),
            (Os::Darwin, Arch::X86_64, "shelbi_Darwin_x86_64.tar.gz"),
            (Os::Linux, Arch::X86_64, "shelbi_Linux_x86_64.tar.gz"),
            (Os::Linux, Arch::Arm64, "shelbi_Linux_arm64.tar.gz"),
        ];
        for (os, arch, want) in cases {
            assert_eq!(Platform { os, arch }.artifact(), want);
        }
    }

    // ---- version / compat ---------------------------------------------

    #[test]
    fn parse_version_handles_prefix_and_metadata() {
        assert_eq!(parse_version("0.9.0").unwrap(), v(0, 9, 0));
        assert_eq!(parse_version("v1.2.3").unwrap(), v(1, 2, 3));
        assert_eq!(parse_version("0.9").unwrap(), v(0, 9, 0));
        assert_eq!(parse_version("0.9.0-rc1").unwrap(), v(0, 9, 0));
        assert_eq!(parse_version("0.10.4+meta").unwrap(), v(0, 10, 4));
        assert!(parse_version("not-a-version").is_none());
    }

    #[test]
    fn parse_version_output_reads_shelbi_banner() {
        assert_eq!(parse_version_output("shelbi 0.9.0\n").unwrap(), v(0, 9, 0));
        assert_eq!(parse_version_output("shelbi 1.0.0").unwrap(), v(1, 0, 0));
        assert!(parse_version_output("command not found").is_none());
    }

    #[test]
    fn compat_is_major_minor() {
        let hub = v(0, 9, 0);
        assert_eq!(classify_compat(&v(0, 9, 5), &hub), Compat::Compatible);
        assert_eq!(classify_compat(&v(0, 9, 0), &hub), Compat::Compatible);
        assert_eq!(classify_compat(&v(0, 8, 9), &hub), Compat::TooOld);
        assert_eq!(classify_compat(&v(0, 10, 0), &hub), Compat::TooNew);
        assert_eq!(classify_compat(&v(1, 0, 0), &hub), Compat::TooNew);
    }

    // ---- probe parsing -------------------------------------------------

    fn v(major: u64, minor: u64, patch: u64) -> Version {
        Version {
            major,
            minor,
            patch,
        }
    }

    /// Build a probe-script stdout as the remote would print it, optionally
    /// surrounded by interactive-shell banner noise.
    fn probe_stdout(
        uname_s: &str,
        uname_m: &str,
        path_bin: Option<(&str, &str)>,
        home_bin: Option<(&str, &str)>,
    ) -> String {
        let mut s = String::new();
        s.push_str("Welcome to the machine!\n"); // banner noise before
        s.push_str(&format!("{}{}{}{}{}\n", M_OS.0, uname_s, M_OS_SEP, uname_m, M_OS.1));
        if let Some((p, ver)) = path_bin {
            s.push_str(&format!("{}{}{}\n", M_PATHBIN.0, p, M_PATHBIN.1));
            s.push_str(&format!("{}{}{}\n", M_PATHVER.0, ver, M_PATHVER.1));
        } else {
            s.push_str(&format!("{}{}\n", M_PATHBIN.0, M_PATHBIN.1));
        }
        if let Some((p, ver)) = home_bin {
            s.push_str(&format!("{}{}{}\n", M_HOMEBIN.0, p, M_HOMEBIN.1));
            s.push_str(&format!("{}{}{}\n", M_HOMEVER.0, ver, M_HOMEVER.1));
        }
        s.push_str("you have mail\n"); // banner noise after
        s
    }

    #[test]
    fn parse_probe_finds_path_binary_despite_banner_noise() {
        let hub = v(0, 9, 0);
        let out = probe_stdout(
            "Darwin",
            "arm64",
            Some(("/opt/homebrew/bin/shelbi", "shelbi 0.9.0")),
            None,
        );
        let r = parse_probe_output(&out, &hub);
        assert_eq!(r.platform.unwrap().arch, Arch::Arm64);
        let pb = r.path_binary.unwrap();
        assert_eq!(pb.path, "/opt/homebrew/bin/shelbi");
        assert_eq!(pb.version.unwrap(), v(0, 9, 0));
        assert!(r.shelbi_bin.is_none());
    }

    #[test]
    fn parse_probe_no_binary_when_path_empty() {
        let hub = v(0, 9, 0);
        let out = probe_stdout("Linux", "x86_64", None, None);
        let r = parse_probe_output(&out, &hub);
        assert!(r.path_binary.is_none());
        assert!(r.shelbi_bin.is_none());
    }

    #[test]
    fn parse_probe_reads_managed_copy() {
        let hub = v(0, 9, 0);
        let out = probe_stdout(
            "Linux",
            "x86_64",
            None,
            Some(("/home/u/.shelbi/bin/shelbi", "shelbi 0.9.1")),
        );
        let r = parse_probe_output(&out, &hub);
        let hb = r.shelbi_bin.unwrap();
        assert_eq!(hb.path, "/home/u/.shelbi/bin/shelbi");
        assert!(hb.is_compatible(&hub));
    }

    // ---- failure classification ---------------------------------------

    fn out(code: i32, stdout: &str, stderr: &str) -> ExecOutput {
        ExecOutput {
            code: Some(code),
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
        }
    }

    #[test]
    fn probe_failure_classification() {
        assert!(matches!(
            classify_probe_failure(&out(255, "", "ssh: connect to host x port 22: Connection refused")),
            Some(MachineProbe::Unreachable { .. })
        ));
        assert!(matches!(
            classify_probe_failure(&out(255, "", "Permission denied (publickey).")),
            Some(MachineProbe::AuthDenied { .. })
        ));
        // A refused host key is its own failure, not an unreachable host.
        assert!(matches!(
            classify_probe_failure(&out(255, "", "Host key verification failed.\r\nConnection closed")),
            Some(MachineProbe::HostKey { .. })
        ));
        // Tailscale's server turned the sign-in down, so the machine is there.
        let refusal = "tailscale: tailnet policy does not permit you to SSH as user \"me\"";
        let closed = format!("{refusal}\r\nConnection closed by 100.64.0.3 port 22\r\n");
        let Some(MachineProbe::AuthDenied { detail }) = classify_probe_failure(&out(255, "", &closed)) else { panic!() };
        assert_eq!(detail, refusal);
        // What a machine prints is never an approval. Shelbi's own error is.
        let link = ApprovalLink::read("https://login.tailscale.com/a/1").unwrap();
        let needs = shelbi_ssh::NeedsApproval(link.clone());
        let said = classify_probe_failure(&out(255, "", &needs.to_string()));
        assert!(matches!(said, Some(MachineProbe::Unreachable { .. })), "{said:?}");
        let waits = FakeExec::new(vec![Err(needs.into())]);
        let MachineProbe::NeedsApproval { link: found } = probe_machine(&waits, &hub_version()) else { panic!() };
        assert_eq!(found, link);
        // The box of `@`s around a changed key isn't the reason.
        let changed = "@@@@@@@@@@@\n@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @\n@@@@@@@@@@@\n\
                       Host key verification failed.";
        let Some(MachineProbe::HostKey { detail }) = classify_probe_failure(&out(255, "", changed)) else { panic!() };
        assert_eq!(detail, "it isn’t the key SSH has on record");
        // A clean run is not a failure.
        assert!(classify_probe_failure(&out(0, "ok", "")).is_none());
    }

    #[test]
    fn reachability_probe_classifies() {
        // A clean `true` is reachable.
        let up = FakeExec::new(vec![Ok(out(0, "", ""))]);
        assert_eq!(probe_reachability(&up), Reachability::Reachable);

        // A connect-level failure is unreachable, keeping its diagnostic.
        let down = FakeExec::new(vec![Ok(out(
            255,
            "",
            "ssh: connect to host gpu port 22: Connection refused",
        ))]);
        match probe_reachability(&down) {
            Reachability::Unreachable { error, .. } => assert_eq!(error, "Connection refused"),
            other => panic!("expected Unreachable, got {other:?}"),
        }

        // The last line is the reason, as it is for a relay; silence says so.
        for (stderr, said) in [
            ("a warning first\nssh: connect to host gpu port 22: Operation timed out\r\n", "Operation timed out"),
            ("", "(no diagnostic)"),
        ] {
            let exec = FakeExec::new(vec![Ok(out(255, "", stderr))]);
            assert_eq!(probe_reachability(&exec), Reachability::unreachable(said));
        }

        // An auth refusal also reads as unreachable (the view only cares whether
        // the host is usably answering).
        let auth = FakeExec::new(vec![Ok(out(255, "", "Permission denied (publickey)."))]);
        assert!(matches!(
            probe_reachability(&auth),
            Reachability::Unreachable { .. }
        ));

        // A transport error (timeout) surfaces as unreachable, not a panic.
        let timeout = FakeExec::new(vec![Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "command did not finish within 10s",
        ))]);
        assert!(matches!(
            probe_reachability(&timeout),
            Reachability::Unreachable { .. }
        ));
    }

    /// `tailnet.json`, read `age_secs` ago, with `host`'s entry. Each host's
    /// times are in seconds before now.
    fn write_tailnet(age_secs: i64, backend: &str, host: serde_json::Value) {
        let file = serde_json::json!({
            "version": 1,
            "checked_at": Utc::now() - chrono::TimeDelta::seconds(age_secs),
            "every_secs": 20,
            "backend": backend,
            "hosts": { "devbox": host },
        });
        std::fs::write(shelbi_state::shelbi_home().unwrap().join("tailnet.json"), file.to_string()).unwrap();
    }

    fn offline_peer() -> serde_json::Value {
        let last_seen = Utc::now() - chrono::TimeDelta::hours(2);
        serde_json::json!({ "peer": "nA1", "tailscale": "offline", "last_seen": last_seen })
    }

    /// Replies for one attempt each, with what they read as without Tailscale.
    fn outcomes() -> Vec<(io::Result<ExecOutput>, Reachability)> {
        vec![
            (Ok(out(0, "", "")), Reachability::Reachable),
            (
                Ok(out(255, "", "ssh: connect to host devbox port 22: Connection refused")),
                Reachability::unreachable("Connection refused"),
            ),
            (Ok(out(255, "", "")), Reachability::unreachable("(no diagnostic)")),
            (
                Err(io::Error::new(io::ErrorKind::TimedOut, "command did not finish within 10s")),
                Reachability::unreachable("command did not finish within 10s"),
            ),
        ]
    }

    #[test]
    fn an_offline_machine_is_not_tried() {
        let _home = crate::test_lock::isolated_home();
        write_tailnet(5, "running", offline_peer());
        let exec = FakeExec::new(vec![Err(io::Error::other("SSH must not run"))]);
        let Reachability::Unreachable { error, offline: Some(offline) } = probe_tailnet_host(&exec, "devbox") else {
            panic!("not offline");
        };
        assert_eq!(exec.replies.borrow().len(), 1, "no SSH");
        assert!(offline.last_seen.is_some() && !offline.expired);
        // What an older Shelbi shows after "unreachable: ".
        assert_eq!(error, "offline · last seen 2h ago");
    }

    /// Row 1: nothing to go on from Tailscale, so the probe is exactly the
    /// plain one, and nothing is written.
    #[test]
    fn no_tailscale_changes_nothing() {
        type Setup = fn();
        let setups: [(&str, Setup); 6] = [
            ("no file", || {}),
            ("setting off", || {
                write_tailnet(5, "running", offline_peer());
                let config = shelbi_state::user_config_path().unwrap();
                std::fs::write(config, "tailscale:\n  enabled: false\n").unwrap();
            }),
            ("stopped", || write_tailnet(5, "stopped", serde_json::json!({ "peer": "nA1", "tailscale": "unknown" }))),
            ("logged out", || write_tailnet(5, "needs-login", serde_json::json!({ "peer": "nA1" }))),
            ("an old file", || write_tailnet(600, "running", offline_peer())),
            ("another host", || {
                let path = shelbi_state::shelbi_home().unwrap().join("tailnet.json");
                write_tailnet(5, "running", offline_peer());
                let text = std::fs::read_to_string(&path).unwrap();
                std::fs::write(&path, text.replace("devbox", "gpu")).unwrap();
            }),
        ];
        for (what, setup) in setups {
            for (reply, want) in outcomes() {
                let _home = crate::test_lock::isolated_home();
                setup();
                let exec = FakeExec::new(vec![reply]);
                assert_eq!(probe_tailnet_host(&exec, "devbox"), want, "{what}");
                assert!(exec.replies.borrow().is_empty(), "{what}: SSH was tried");
                if what == "no file" {
                    let home = shelbi_state::shelbi_home().unwrap();
                    assert_eq!(std::fs::read_dir(home).unwrap().count(), 0, "nothing is written");
                }
            }
        }
    }

    #[test]
    fn an_online_machine_fails_with_its_own_error() {
        for (reply, want) in outcomes() {
            let _home = crate::test_lock::isolated_home();
            write_tailnet(5, "running", serde_json::json!({ "peer": "nA1", "tailscale": "online" }));
            assert_eq!(probe_tailnet_host(&FakeExec::new(vec![reply]), "devbox"), want);
        }
    }

    /// The answer is there for every other process, which then believes it
    /// over Tailscale.
    #[test]
    fn an_answer_is_noted_for_everyone() {
        let _home = crate::test_lock::isolated_home();
        write_tailnet(5, "running", serde_json::json!({ "peer": "nA1", "tailscale": "online" }));
        assert_eq!(probe_tailnet_host(&FakeExec::new(vec![]), "devbox"), Reachability::Reachable);
        let state = tailnet::machine_state(tailnet::read().as_deref(), "devbox", None, Utc::now());
        assert_eq!(state, MachineState::Reachable);
    }

    /// Tailscale says offline, but it answered seconds ago: it's tried, and a
    /// failure is SSH's.
    #[test]
    fn a_recent_answer_beats_an_offline_peer() {
        let _home = crate::test_lock::isolated_home();
        let mut host = offline_peer();
        host["last_ssh_ok"] = serde_json::json!(Utc::now() - chrono::TimeDelta::seconds(30));
        write_tailnet(5, "running", host);
        for (reply, want) in outcomes().into_iter().skip(1) {
            assert_eq!(probe_tailnet_host(&FakeExec::new(vec![reply]), "devbox"), want);
        }
        assert_eq!(probe_tailnet_host(&FakeExec::new(vec![]), "devbox"), Reachability::Reachable);
    }

    #[test]
    fn a_machine_that_went_offline_during_the_attempt_is_offline() {
        struct GoesOffline;
        impl RemoteExec for GoesOffline {
            fn label(&self) -> &str {
                "devbox"
            }
            fn run_script(&self, _: &str) -> io::Result<ExecOutput> {
                write_tailnet(0, "running", offline_peer());
                Err(io::Error::new(io::ErrorKind::TimedOut, "command did not finish within 10s"))
            }
            fn run_script_with_stdin(&self, _: &str, _: &[u8]) -> io::Result<ExecOutput> {
                unreachable!()
            }
        }
        let _home = crate::test_lock::isolated_home();
        write_tailnet(5, "running", serde_json::json!({ "peer": "nA1", "tailscale": "online" }));
        let got = probe_tailnet_host(&GoesOffline, "devbox");
        assert!(matches!(got, Reachability::Unreachable { offline: Some(_), .. }), "{got:?}");
    }

    #[test]
    fn a_renamed_machine_says_its_new_name() {
        let _home = crate::test_lock::isolated_home();
        write_tailnet(5, "running", serde_json::json!({ "peer": "nA1", "tailscale": "online", "renamed_to": "studio" }));
        let exec = FakeExec::new(vec![Ok(out(255, "", "ssh: Could not resolve hostname devbox: nodename nor servname provided"))]);
        assert_eq!(
            probe_tailnet_host(&exec, "devbox"),
            Reachability::unreachable("devbox is now called studio on your tailnet. Change its SSH host to studio.")
        );
    }

    #[test]
    fn install_exit_classification() {
        let hub = v(0, 9, 0);
        let classify = |o: ExecOutput| classify_install_exit(&o, &hub);
        let failed = |o: ExecOutput| match classify(o) {
            Some(InstallFailure::Failed(e)) => e,
            other => panic!("expected a failure, got {other:?}"),
        };
        assert_eq!(classify(out(0, "", "")), None);
        assert_eq!(
            classify(out(EXIT_DOWNLOAD_FAILED, "", "Could not resolve host")),
            Some(InstallFailure::Download { published: true })
        );
        assert_eq!(
            classify(out(EXIT_NOT_PUBLISHED, "", "curl: (22) The requested URL returned error: 404")),
            Some(InstallFailure::Download { published: false })
        );
        // A login banner before the tool's error isn't the reason.
        assert_eq!(
            failed(out(EXIT_HOME_UNWRITABLE, "", "Welcome!\nmkdir: Read-only file system\n")),
            SetupError::ReadOnlyHome("mkdir: Read-only file system".into())
        );
        assert_eq!(failed(out(EXIT_CHECKSUM_FAILED, "", "")), SetupError::Checksum(String::new()));
        assert!(matches!(failed(out(EXIT_EXTRACT_FAILED, "", "tar: short read")), SetupError::InstallFailed(_)));
        // ssh's own exit, or ssh killed: the connection, never the install.
        assert_eq!(
            failed(out(255, "", "client_loop: send disconnect: Broken pipe")),
            SetupError::ConnectionLost("client_loop: send disconnect: Broken pipe".into())
        );
        let killed = ExecOutput { code: None, stdout: String::new(), stderr: String::new() };
        assert_eq!(failed(killed), SetupError::ConnectionLost(String::new()));
    }

    #[test]
    fn a_404_is_unpublished_and_nothing_else_is() {
        assert!(is_curl_404("curl: (22) The requested URL returned error: 404"));
        assert!(is_curl_404("curl: (56) The requested URL returned error: 404"), "macOS's, over HTTP/2");
        assert!(!is_curl_404("curl: (22) The requested URL returned error: 503"));
        assert!(!is_curl_404("curl: (6) Could not resolve host: github.com"));
    }

    #[test]
    fn a_loaders_error_is_shown_without_the_scratch_path() {
        assert_eq!(
            clean_run_error(
                "/home/me/.shelbi/bin/.shelbi-setup.aB12/shelbi: /lib/x86_64-linux-gnu/libc.so.6: version \
                 `GLIBC_2.34' not found (required by /home/me/.shelbi/bin/.shelbi-setup.aB12/shelbi)"
            ),
            "/lib/x86_64-linux-gnu/libc.so.6: version `GLIBC_2.34' not found"
        );
        assert_eq!(clean_run_error("Illegal instruction"), "Illegal instruction");
    }

    #[test]
    fn every_failure_says_what_failed_what_changed_and_what_next() {
        let here = shelbi_app::settings::workspaces::LOCAL_PHRASE;
        let hub = v(0, 17, 0);
        let line = |e: SetupError| e.message("devbox");
        assert_eq!(
            line(SetupError::ReadOnlyHome(String::new())),
            "Shelbi can’t write to ~/.shelbi/bin on devbox. Nothing on devbox was changed. Make it writable, \
             then try again."
        );
        assert_eq!(
            line(SetupError::Checksum(String::new())),
            "The download didn’t match its checksum, so it wasn’t installed. Nothing on devbox was changed. \
             Try again."
        );
        let wont_run = |kept| SetupError::WontRun { version: hub, detail: "GLIBC_2.34 not found".into(), kept };
        assert_eq!(
            line(wont_run(true)),
            "Shelbi 0.17.0 doesn’t run on devbox: GLIBC_2.34 not found. The previous version was kept."
        );
        assert_eq!(
            line(wont_run(false)),
            "Shelbi 0.17.0 doesn’t run on devbox: GLIBC_2.34 not found. Nothing on devbox was changed."
        );
        assert_eq!(
            line(SetupError::ManagedNewer { installed: v(0, 18, 2), hub }),
            format!("devbox has Shelbi 0.18 in ~/.shelbi/bin, newer than {here}’s 0.17. Update {here}.")
        );
        assert_eq!(
            line(SetupError::ConnectionLost(String::new())),
            "The connection dropped. Try again, it’s safe to repeat."
        );
        assert_eq!(
            line(SetupError::NoNetwork { site: "github.com".into(), detail: String::new() }),
            format!(
                "devbox couldn’t reach github.com, and neither could {here}. Nothing on devbox was changed. \
                 Check the network, then try again."
            )
        );
        assert!(line(SetupError::NoRelease).starts_with(
            "This is a development build of Shelbi, and there’s no release to install on devbox."
        ));
        // Trying again can't change these.
        for e in [
            SetupError::NoRelease,
            SetupError::ManagedNewer { installed: v(0, 18, 0), hub },
            SetupError::Unreachable("down".into()),
        ] {
            assert!(!e.retry_helps(), "{e:?}");
        }
        assert!(SetupError::ConnectionLost(String::new()).retry_helps() && wont_run(true).retry_helps());
    }

    // ---- setup orchestration via a fake exec --------------------------

    /// A scripted fake: each `run_script` call pops the next canned reply. The
    /// stdin variant shares the same queue.
    struct FakeExec {
        replies: RefCell<Vec<io::Result<ExecOutput>>>,
        stdin_seen: RefCell<Vec<Vec<u8>>>,
    }
    impl FakeExec {
        fn new(replies: Vec<io::Result<ExecOutput>>) -> Self {
            Self {
                replies: RefCell::new(replies.into_iter().rev().collect()),
                stdin_seen: RefCell::new(Vec::new()),
            }
        }
    }
    impl RemoteExec for FakeExec {
        fn label(&self) -> &str {
            "fake"
        }
        fn run_script(&self, _s: &str) -> io::Result<ExecOutput> {
            self.replies
                .borrow_mut()
                .pop()
                .unwrap_or_else(|| Ok(out(0, "", "")))
        }
        fn run_script_with_stdin(&self, _s: &str, stdin: &[u8]) -> io::Result<ExecOutput> {
            self.stdin_seen.borrow_mut().push(stdin.to_vec());
            self.replies
                .borrow_mut()
                .pop()
                .unwrap_or_else(|| Ok(out(0, "", "")))
        }
    }

    struct FakeFetch {
        result: RefCell<Option<Result<Vec<u8>, HubFetchError>>>,
        own: Option<(Platform, Vec<u8>)>,
    }
    impl HubFetch for FakeFetch {
        fn fetch_verified(&self, _a: &str, _c: &str, _n: &str) -> Result<Vec<u8>, HubFetchError> {
            self.result
                .borrow_mut()
                .take()
                .unwrap_or(Err(HubFetchError::Other("no canned result".into())))
        }
        fn own_binary(&self, platform: Platform) -> Result<Option<Vec<u8>>, HubFetchError> {
            Ok(self.own.as_ref().filter(|(p, _)| *p == platform).map(|(_, b)| b.clone()))
        }
    }
    fn fetching(result: Result<Vec<u8>, HubFetchError>) -> FakeFetch {
        FakeFetch {
            result: RefCell::new(Some(result)),
            own: None,
        }
    }
    fn no_fetch() -> FakeFetch {
        FakeFetch {
            result: RefCell::new(None),
            own: None,
        }
    }
    const LINUX: Platform = Platform { os: Os::Linux, arch: Arch::X86_64 };
    const MAC: Platform = Platform { os: Os::Darwin, arch: Arch::Arm64 };

    #[test]
    fn setup_unreachable_says_what_to_do() {
        let hub = v(0, 9, 0);
        let exec = FakeExec::new(vec![Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "did not finish",
        ))]);
        let err = setup(&exec, &no_fetch(), &hub).unwrap_err();
        assert!(matches!(err, SetupError::Unreachable(_)));
        assert!(err.message("devbox").contains("Check it’s on"));
    }

    #[test]
    fn setup_is_idempotent_when_path_binary_compatible() {
        let hub = v(0, 9, 0);
        let probe = probe_stdout("Linux", "x86_64", Some(("/usr/bin/shelbi", "shelbi 0.9.2")), None);
        let exec = FakeExec::new(vec![Ok(out(0, &probe, ""))]);
        let action = setup(&exec, &no_fetch(), &hub).unwrap();
        match action {
            SetupAction::AlreadyCompatible { source, path, .. } => {
                assert_eq!(source, SOURCE_PATH);
                assert_eq!(path, "/usr/bin/shelbi");
            }
            other => panic!("expected AlreadyCompatible, got {other:?}"),
        }
    }

    #[test]
    fn setup_installs_alongside_too_old_pkg_binary() {
        let hub = v(0, 9, 0);
        // probe: an old 0.8.0 on PATH, nothing in ~/.shelbi/bin
        let probe = probe_stdout("Linux", "x86_64", Some(("/usr/bin/shelbi", "shelbi 0.8.0")), None);
        let installed = format!("{}shelbi 0.9.0{}\n", M_INSTALLED.0, M_INSTALLED.1);
        let exec = FakeExec::new(vec![Ok(out(0, &probe, "")), Ok(out(0, &installed, ""))]);
        let action = setup(&exec, &no_fetch(), &hub).unwrap();
        match action {
            SetupAction::Installed {
                alongside,
                updated_from,
                from,
                version,
                ..
            } => {
                assert_eq!((from, updated_from), (InstallSource::Release, None));
                assert_eq!(version, v(0, 9, 0));
                let old = alongside.expect("the too-old pkg binary is reported");
                assert_eq!(old.path, "/usr/bin/shelbi");
                assert_eq!(old.version.unwrap(), v(0, 8, 0));
            }
            other => panic!("expected Installed, got {other:?}"),
        }
    }

    #[test]
    fn setup_read_only_home_errors() {
        let hub = v(0, 9, 0);
        let probe = probe_stdout("Linux", "x86_64", None, None);
        let exec = FakeExec::new(vec![
            Ok(out(0, &probe, "")),
            Ok(out(EXIT_HOME_UNWRITABLE, "", "mkdir: Read-only file system")),
        ]);
        let err = setup(&exec, &no_fetch(), &hub).unwrap_err();
        assert!(matches!(err, SetupError::ReadOnlyHome(_)));
        assert!(err.message("devbox").contains("~/.shelbi/bin on devbox"));
    }

    #[test]
    fn the_record_after_an_install_has_the_binarys_full_path() {
        let hub = v(0, 9, 0);
        let installed = format!("{}shelbi 0.9.0{}\n", M_INSTALLED.0, M_INSTALLED.1);
        let after = probe_stdout("Linux", "x86_64", None, Some(("/home/me/.shelbi/bin/shelbi", "shelbi 0.9.0")));
        let exec = FakeExec::new(vec![
            Ok(out(0, &probe_stdout("Linux", "x86_64", None, None), "")),
            Ok(out(0, &installed, "")),
            Ok(out(0, &after, "")),
        ]);
        assert!(matches!(setup(&exec, &no_fetch(), &hub), Ok(SetupAction::Installed { .. })));
        let record = probe_record(&exec, &hub, "devbox").unwrap();
        assert_eq!(record.path, "/home/me/.shelbi/bin/shelbi", "a connection can't run `~/…`");
        assert!(record.compatible && record.is_for_host("devbox"));
        let gone = FakeExec::new(vec![Ok(out(255, "", "ssh: connect to host devbox port 22: Connection refused"))]);
        assert!(probe_record(&gone, &hub, "devbox").is_none());
    }

    #[test]
    fn setup_unsupported_arch_errors_before_install() {
        let hub = v(0, 9, 0);
        let probe = probe_stdout("Linux", "riscv64", None, None);
        let exec = FakeExec::new(vec![Ok(out(0, &probe, ""))]);
        let err = setup(&exec, &no_fetch(), &hub).unwrap_err();
        assert!(matches!(
            err,
            SetupError::UnsupportedPlatform(PlatformError::UnsupportedArch(_))
        ));
    }

    #[test]
    fn setup_falls_back_to_hub_copy_when_remote_has_no_network() {
        let hub = v(0, 9, 0);
        let probe = probe_stdout("Linux", "x86_64", None, None);
        let installed = format!("{}shelbi 0.9.0{}\n", M_INSTALLED.0, M_INSTALLED.1);
        let exec = FakeExec::new(vec![
            Ok(out(0, &probe, "")),                                  // probe
            Ok(out(EXIT_DOWNLOAD_FAILED, "", "curl: (6) could not resolve")), // remote download fails
            Ok(out(0, &installed, "")),                              // stdin copy succeeds
        ]);
        let fetch = fetching(Ok(b"fake-tarball-bytes".to_vec()));
        let action = setup(&exec, &fetch, &hub).unwrap();
        match action {
            SetupAction::Installed { from, .. } => assert_eq!(from, InstallSource::ReleaseViaHub),
            other => panic!("expected Installed via hub copy, got {other:?}"),
        }
        assert_eq!(exec.stdin_seen.borrow().len(), 1);
        assert_eq!(exec.stdin_seen.borrow()[0], b"fake-tarball-bytes");
    }

    #[test]
    fn setup_no_network_anywhere_errors() {
        let hub = v(0, 9, 0);
        let probe = probe_stdout("Linux", "x86_64", None, None);
        let exec = FakeExec::new(vec![
            Ok(out(0, &probe, "")),
            Ok(out(EXIT_DOWNLOAD_FAILED, "", "curl: (6) could not resolve")),
        ]);
        let fetch = fetching(Err(HubFetchError::NoNetwork("hub offline".into())));
        let err = setup(&exec, &fetch, &hub).unwrap_err();
        assert!(matches!(err, SetupError::NoNetwork { ref detail, .. } if detail == "hub offline"), "{err:?}");
    }

    #[test]
    fn a_dev_hub_copies_itself() {
        let hub = v(0, 9, 0);
        let probe = || Ok(out(0, &probe_stdout("Linux", "x86_64", None, None), ""));
        let missing = || Ok(out(EXIT_NOT_PUBLISHED, "", "curl: (22) The requested URL returned error: 404"));
        let offline = || Ok(out(EXIT_DOWNLOAD_FAILED, "", "curl: (6) Could not resolve host: github.com"));
        let installed = || Ok(out(0, &format!("{}shelbi 0.9.0{}\n", M_INSTALLED.0, M_INSTALLED.1), ""));
        let hub_on = |platform, release| FakeFetch {
            result: RefCell::new(release),
            own: Some((platform, b"own-gz".to_vec())),
        };
        // The machine heard there's no release, or the hub did for a machine
        // with no network.
        for (reply, release) in [(missing(), None), (offline(), Some(Err(HubFetchError::NotPublished)))] {
            let exec = FakeExec::new(vec![probe(), reply, installed()]);
            let action = setup(&exec, &hub_on(LINUX, release), &hub).unwrap();
            assert!(matches!(action, SetupAction::Installed { from: InstallSource::HubBinary, .. }), "{action:?}");
            assert_eq!(exec.stdin_seen.borrow().as_slice(), [b"own-gz".to_vec()]);
        }
        // Another OS or CPU: it says so, and sends nothing.
        for (reply, release) in [(missing(), None), (offline(), Some(Err(HubFetchError::NotPublished)))] {
            let exec = FakeExec::new(vec![probe(), reply]);
            let err = setup(&exec, &hub_on(MAC, release), &hub).unwrap_err();
            assert_eq!(err, SetupError::NoRelease);
            assert!(exec.stdin_seen.borrow().is_empty());
        }
        // A network failure is never read as a development build.
        let exec = FakeExec::new(vec![probe(), offline()]);
        let err = setup(&exec, &hub_on(LINUX, Some(Err(HubFetchError::NoNetwork("down".into())))), &hub).unwrap_err();
        assert!(matches!(err, SetupError::NoNetwork { .. }));
    }

    #[test]
    fn the_hubs_own_binary_only_goes_to_its_own_platform() {
        let other = Platform {
            os: match Platform::current().map(|p| p.os) {
                Some(Os::Linux) => Os::Darwin,
                _ => Os::Linux,
            },
            arch: Arch::X86_64,
        };
        assert!(matches!(CurlHubFetch.own_binary(other), Ok(None)));
    }

    #[test]
    fn a_newer_managed_copy_is_never_downgraded() {
        let hub = v(0, 9, 0);
        let newer = Some(("/home/u/.shelbi/bin/shelbi", "shelbi 0.10.0"));
        // Whatever is on the PATH, and nothing runs after the probe.
        for on_path in [None, Some(("/usr/bin/shelbi", "shelbi 0.8.0"))] {
            let probe = probe_stdout("Linux", "x86_64", on_path, newer);
            let exec = FakeExec::new(vec![Ok(out(0, &probe, "")), Err(io::Error::other("nothing more is run"))]);
            assert_eq!(
                setup(&exec, &no_fetch(), &hub).unwrap_err(),
                SetupError::ManagedNewer { installed: v(0, 10, 0), hub }
            );
            assert_eq!(exec.replies.borrow().len(), 1);
        }
        // A usable one on the PATH is used, so the managed copy doesn't matter.
        let probe = probe_stdout("Linux", "x86_64", Some(("/usr/bin/shelbi", "shelbi 0.9.4")), newer);
        let exec = FakeExec::new(vec![Ok(out(0, &probe, ""))]);
        assert!(matches!(setup(&exec, &no_fetch(), &hub), Ok(SetupAction::AlreadyCompatible { .. })));
    }

    #[test]
    fn a_connection_lost_during_the_install_is_not_an_unreachable_machine() {
        let hub = v(0, 9, 0);
        let run = |reply: io::Result<ExecOutput>| {
            let probe = probe_stdout("Linux", "x86_64", None, None);
            setup(&FakeExec::new(vec![Ok(out(0, &probe, "")), reply]), &no_fetch(), &hub).unwrap_err()
        };
        assert!(matches!(
            run(Ok(out(255, "", "Connection to devbox closed by remote host."))),
            SetupError::ConnectionLost(_)
        ));
        assert!(matches!(run(Err(io::Error::other("ssh went away"))), SetupError::ConnectionLost(_)));
        let slow = io::Error::new(io::ErrorKind::TimedOut, "did not finish within 120s");
        assert!(matches!(run(Err(slow)), SetupError::TimedOut(_)));
    }

    // ---- the install scripts against a real shell ----------------------

    /// A machine made of a temp home and `/bin/sh`: `uname` says Linux x86_64,
    /// and `curl` serves the files in `release/` (404 for any other), so the
    /// scripts run for real and nothing leaves the sandbox.
    #[cfg(unix)]
    struct Sandbox {
        dir: tempfile::TempDir,
        hub: Version,
    }

    #[cfg(unix)]
    impl RemoteExec for Sandbox {
        fn label(&self) -> &str {
            "sandbox"
        }
        fn run_script(&self, script: &str) -> io::Result<ExecOutput> {
            self.run_script_with_stdin(script, b"")
        }
        fn run_script_with_stdin(&self, script: &str, stdin: &[u8]) -> io::Result<ExecOutput> {
            use std::io::Write;
            use std::process::{Command, Stdio};
            let mut child = Command::new("/bin/sh")
                .args(["-c", script])
                .env_clear()
                .env("HOME", self.dir.path().join("home"))
                .env("SHELL", "/bin/sh")
                .env("PATH", format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", self.dir.path().join("stubs").display()))
                .env("RELEASE", self.dir.path().join("release"))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?;
            let _ = child.stdin.take().unwrap().write_all(stdin);
            let done = child.wait_with_output()?;
            Ok(ExecOutput {
                code: done.status.code(),
                stdout: String::from_utf8_lossy(&done.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&done.stderr).into_owned(),
            })
        }
    }

    #[cfg(unix)]
    impl Sandbox {
        const ARTIFACT: &'static str = "shelbi_Linux_x86_64.tar.gz";

        fn new() -> Self {
            use shelbi_state::test_support::write_executable;
            let dir = tempfile::tempdir().unwrap();
            for d in ["home", "stubs", "release"] {
                std::fs::create_dir(dir.path().join(d)).unwrap();
            }
            write_executable(
                dir.path().join("stubs/uname"),
                "#!/bin/sh\n[ \"$1\" = -m ] && echo x86_64 || echo Linux\n",
            );
            write_executable(
                dir.path().join("stubs/curl"),
                "#!/bin/sh\nwhile [ $# -gt 1 ]; do [ \"$1\" = -o ] && OUT=$2; shift; done\n\
                 F=\"$RELEASE/${1##*/}\"\n\
                 [ -f \"$F\" ] && exec cp \"$F\" \"$OUT\"\n\
                 echo 'curl: (22) The requested URL returned error: 404' >&2\nexit 22\n",
            );
            Sandbox { dir, hub: v(0, 9, 0) }
        }

        /// A `shelbi` that's a script printing `version`.
        fn shelbi(version: &str) -> String {
            format!("#!/bin/sh\necho 'shelbi {version}'\n")
        }

        fn managed(&self) -> std::path::PathBuf {
            self.dir.path().join("home/.shelbi/bin/shelbi")
        }

        fn put_managed(&self, body: &str) {
            std::fs::create_dir_all(self.managed().parent().unwrap()).unwrap();
            shelbi_state::test_support::write_executable(self.managed(), body);
        }

        /// The release tarball holding `body` as its `shelbi`.
        fn tarball(&self, body: &str) -> Vec<u8> {
            let src = self.dir.path().join("src");
            std::fs::create_dir_all(&src).unwrap();
            std::fs::write(src.join("shelbi"), body).unwrap();
            let sim = src.join("shelbi-sim").exists().then_some("shelbi-sim");
            let done = std::process::Command::new("tar")
                .arg("-czf")
                .arg(self.dir.path().join("made.tar.gz"))
                .arg("-C")
                .arg(&src)
                .arg("shelbi")
                .args(sim)
                .status()
                .unwrap();
            assert!(done.success());
            std::fs::read(self.dir.path().join("made.tar.gz")).unwrap()
        }

        /// Publish a release holding `body`, with its checksum.
        fn publish(&self, body: &str) {
            let bytes = self.tarball(body);
            let sha = sha256_hex(&bytes).unwrap();
            let release = self.dir.path().join("release");
            std::fs::write(release.join(Self::ARTIFACT), bytes).unwrap();
            std::fs::write(release.join("checksums.txt"), format!("{sha}  {}\n", Self::ARTIFACT)).unwrap();
        }

        fn setup(&self, fetch: &FakeFetch) -> Result<SetupAction, SetupError> {
            setup(self, fetch, &self.hub)
        }

        /// What's in `~/.shelbi/bin`: no scratch directory may outlive a run.
        fn bin(&self) -> Vec<String> {
            std::fs::read_dir(self.managed().parent().unwrap())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        }
    }

    #[cfg(unix)]
    fn gzip(bytes: &[u8]) -> Vec<u8> {
        use std::io::{Seek, Write};
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(bytes).unwrap();
        file.rewind().unwrap();
        std::process::Command::new("gzip").arg("-c").stdin(file).output().unwrap().stdout
    }

    #[cfg(unix)]
    #[test]
    fn a_release_installs_and_updates_the_managed_copy() {
        let m = Sandbox::new();
        m.publish(&Sandbox::shelbi("0.9.0"));
        let SetupAction::Installed { version, updated_from, from, .. } = m.setup(&no_fetch()).unwrap() else {
            panic!("expected an install")
        };
        assert_eq!((version, updated_from, from), (v(0, 9, 0), None, InstallSource::Release));
        assert_eq!(std::fs::read_to_string(m.managed()).unwrap(), Sandbox::shelbi("0.9.0"));
        assert_eq!(m.bin(), ["shelbi"]);
        // Again: nothing to do.
        assert!(matches!(m.setup(&no_fetch()), Ok(SetupAction::AlreadyCompatible { .. })));
        // The hub was upgraded: its older copy is updated.
        m.put_managed(&Sandbox::shelbi("0.8.3"));
        let action = m.setup(&no_fetch()).unwrap();
        assert!(matches!(action, SetupAction::Installed { updated_from: Some(old), .. } if old == v(0, 8, 3)));
        assert_eq!(std::fs::read_to_string(m.managed()).unwrap(), Sandbox::shelbi("0.9.0"));
    }

    #[cfg(unix)]
    #[test]
    fn a_release_with_shelbi_sim_puts_it_beside_and_leaves_a_running_one_its_file() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let m = Sandbox::new();
        let src = m.dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("shelbi-sim"), "new").unwrap();
        let release = m.tarball(&Sandbox::shelbi("0.9.0"));
        m.publish(&Sandbox::shelbi("0.9.0"));
        let sim = m.managed().with_file_name("shelbi-sim");
        // Downloaded there, then copied over by the hub.
        for fetch in [no_fetch(), fetching(Ok(release))] {
            m.put_managed(&Sandbox::shelbi("0.8.0"));
            std::fs::write(&sim, "old").unwrap();
            let running = std::fs::File::open(&sim).unwrap();
            assert!(matches!(m.setup(&fetch), Ok(SetupAction::Installed { .. })));
            assert_eq!(std::fs::read_to_string(&sim).unwrap(), "new");
            let now = std::fs::metadata(&sim).unwrap();
            assert_eq!(now.permissions().mode() & 0o111, 0o111, "it can be run");
            assert_ne!(now.ino(), running.metadata().unwrap().ino(), "another file, not the old one rewritten");
            let mut bin = m.bin();
            bin.sort();
            assert_eq!(bin, ["shelbi", "shelbi-sim"]);
            // The next one can't download it there.
            std::fs::write(
                m.dir.path().join("stubs/curl"),
                "#!/bin/sh\necho 'curl: (6) Could not resolve host' >&2\nexit 6\n",
            )
            .unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_path_install_is_never_touched() {
        for (on_path, installs) in [("0.8.0", true), ("0.10.0", true), ("0.9.7", false)] {
            let m = Sandbox::new();
            m.publish(&Sandbox::shelbi("0.9.0"));
            let path = m.dir.path().join("stubs/shelbi");
            shelbi_state::test_support::write_executable(&path, Sandbox::shelbi(on_path));
            let action = m.setup(&no_fetch()).unwrap();
            assert_eq!(matches!(action, SetupAction::Installed { .. }), installs, "{on_path}");
            if let SetupAction::Installed { alongside, .. } = action {
                assert_eq!(alongside.unwrap().path, path.to_string_lossy(), "{on_path}");
            }
            assert_eq!(std::fs::read_to_string(&path).unwrap(), Sandbox::shelbi(on_path), "left as it was");
            assert_eq!(m.managed().exists(), installs);
        }
    }

    #[test]
    fn the_managed_copy_found_through_the_path_is_not_another_install() {
        let hub = v(0, 9, 0);
        let managed = Some(("/home/u/.shelbi/bin/shelbi", "shelbi 0.8.0"));
        let probe = probe_stdout("Linux", "x86_64", managed, managed);
        let installed = format!("{}shelbi 0.9.0{}\n", M_INSTALLED.0, M_INSTALLED.1);
        let exec = FakeExec::new(vec![Ok(out(0, &probe, "")), Ok(out(0, &installed, ""))]);
        let action = setup(&exec, &no_fetch(), &hub).unwrap();
        assert!(
            matches!(action, SetupAction::Installed { alongside: None, updated_from: Some(_), .. }),
            "{action:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_install_that_cannot_run_is_rolled_back() {
        let glibc = "#!/bin/sh\necho \"$0: version 'GLIBC_2.34' not found (required by $0)\" >&2\nexit 1\n";
        let cases = [
            (glibc.to_string(), "version 'GLIBC_2.34' not found"),
            ("#!/bin/sh\nexit 3\n".into(), "it exited with status 3"),
            // Runs, but isn't the version it was published as.
            (Sandbox::shelbi("0.7.0"), "it reported the version \"shelbi 0.7.0\""),
        ];
        for (body, why) in cases {
            let m = Sandbox::new();
            m.publish(&body);
            // Nothing there before: nothing there after, not even the folders
            // it would have gone in (found live on an Ubuntu 18.04).
            let err = m.setup(&no_fetch()).unwrap_err();
            assert_eq!(err, SetupError::WontRun { version: m.hub, detail: why.into(), kept: false });
            assert!(!m.dir.path().join("home/.shelbi").exists(), "{why}");
            // An older copy there: still there, and it still runs.
            let old = Sandbox::shelbi("0.8.0");
            m.put_managed(&old);
            let err = m.setup(&no_fetch()).unwrap_err();
            assert_eq!(err, SetupError::WontRun { version: m.hub, detail: why.into(), kept: true });
            assert_eq!(std::fs::read_to_string(m.managed()).unwrap(), old);
            assert_eq!(m.bin(), ["shelbi"]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_hubs_copies_install_through_stdin() {
        // Nothing published: the hub's own binary.
        let m = Sandbox::new();
        let body = Sandbox::shelbi("0.9.1");
        let hub = FakeFetch { result: RefCell::new(None), own: Some((LINUX, gzip(body.as_bytes()))) };
        let action = m.setup(&hub).unwrap();
        assert!(matches!(action, SetupAction::Installed { from: InstallSource::HubBinary, .. }), "{action:?}");
        assert_eq!(std::fs::read_to_string(m.managed()).unwrap(), body);

        // A copy cut short never replaces what's there.
        let old = Sandbox::shelbi("0.8.0");
        m.put_managed(&old);
        let mut cut = gzip(&body.as_bytes().repeat(2000));
        cut.truncate(cut.len() / 2);
        let hub = FakeFetch { result: RefCell::new(None), own: Some((LINUX, cut)) };
        assert!(matches!(m.setup(&hub), Err(SetupError::InstallFailed(_))));
        assert_eq!(std::fs::read_to_string(m.managed()).unwrap(), old);
        assert_eq!(m.bin(), ["shelbi"]);

        // The machine can't download, the hub can: the release's tarball.
        shelbi_state::test_support::write_executable(
            m.dir.path().join("stubs/curl"),
            "#!/bin/sh\necho 'curl: (6) Could not resolve host: github.com' >&2\nexit 6\n",
        );
        let action = m.setup(&fetching(Ok(m.tarball(&Sandbox::shelbi("0.9.0"))))).unwrap();
        assert!(matches!(action, SetupAction::Installed { from: InstallSource::ReleaseViaHub, .. }), "{action:?}");
        assert_eq!(std::fs::read_to_string(m.managed()).unwrap(), Sandbox::shelbi("0.9.0"));
    }

    #[cfg(unix)]
    #[test]
    fn a_bad_checksum_or_an_unwritable_home_changes_nothing() {
        let m = Sandbox::new();
        m.publish(&Sandbox::shelbi("0.9.0"));
        let old = Sandbox::shelbi("0.8.0");
        m.put_managed(&old);
        let sums = m.dir.path().join("release/checksums.txt");
        std::fs::write(&sums, format!("0000  {}\n", Sandbox::ARTIFACT)).unwrap();
        assert!(matches!(m.setup(&no_fetch()), Err(SetupError::Checksum(_))));
        // A release without its checksums isn't an unreleased one.
        std::fs::remove_file(&sums).unwrap();
        assert!(matches!(m.setup(&no_fetch()), Err(SetupError::Checksum(_))));
        assert_eq!(std::fs::read_to_string(m.managed()).unwrap(), old);
        assert_eq!(m.bin(), ["shelbi"]);

        let m = Sandbox::new();
        m.publish(&Sandbox::shelbi("0.9.0"));
        std::fs::write(m.dir.path().join("home/.shelbi"), "in the way").unwrap();
        match m.setup(&no_fetch()) {
            Err(SetupError::ReadOnlyHome(why)) => assert!(why.contains("mkdir"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    // ---- hub-fetch helpers --------------------------------------------

    #[test]
    fn expected_sha_reads_checksums_line() {
        let body = "abc123  shelbi_Linux_x86_64.tar.gz\ndef456  shelbi_Darwin_arm64.tar.gz\n";
        assert_eq!(
            expected_sha(body, "shelbi_Darwin_arm64.tar.gz").as_deref(),
            Some("def456")
        );
        assert_eq!(expected_sha(body, "shelbi_nope.tar.gz"), None);
    }

    #[test]
    fn install_script_embeds_sentinels_and_artifact() {
        let s = install_script("shelbi_Linux_x86_64.tar.gz", "https://example/v0.9.0", &v(0, 9, 0));
        assert!(s.contains("shelbi_Linux_x86_64.tar.gz"));
        assert!(s.contains("https://example/v0.9.0"));
        assert!(s.contains(&format!("exit {EXIT_HOME_UNWRITABLE}")));
        assert!(s.contains(&format!("exit {EXIT_DOWNLOAD_FAILED}")));
    }

    // ---- end-to-end PATH probe against a real stub login shell --------

    /// Acceptance: the probe finds a `shelbi` that is only on the PATH the
    /// user's rc file (`.zshrc`/`.bashrc`) sets up — i.e. it goes through
    /// `$SHELL -l -i -c`, not the bare non-login environment.
    ///
    /// Rather than depend on a specific real shell, this builds a tiny POSIX
    /// stub that stands in for the login shell: it sources a fake rc file
    /// (which prepends a dir to PATH, exactly as `.zshrc`/`.bashrc` would) and
    /// then runs the `-c` command. The base environment the probe script runs
    /// in deliberately does NOT contain that dir, so a pass proves the PATH
    /// came from the login-shell step.
    #[cfg(unix)]
    #[test]
    fn probe_finds_shelbi_only_on_login_shell_path() {

        let hub = v(0, 9, 0);
        let dir = std::env::temp_dir().join(format!(
            "shelbi-probe-stub-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let bindir = dir.join("rcpath");
        std::fs::create_dir_all(&bindir).unwrap();

        let write_exec = |path: &std::path::Path, body: &str| {
            shelbi_state::test_support::write_executable(path, body);
        };

        // Stub `shelbi` reachable only via the rc-file PATH.
        let stub_shelbi = bindir.join("shelbi");
        write_exec(
            &stub_shelbi,
            "#!/bin/sh\n[ \"$1\" = \"--version\" ] && echo 'shelbi 0.9.3'\nexit 0\n",
        );

        // Fake rc file that extends PATH, like a real .zshrc/.bashrc.
        let rc = dir.join("fake_rc");
        std::fs::write(&rc, format!("export PATH=\"{}:$PATH\"\n", crate::test_lock::sh_path(&bindir))).unwrap();

        // Stub login shell: source the rc file, then run the `-c` command.
        let stub_shell = dir.join("login_shell");
        write_exec(
            &stub_shell,
            "#!/bin/sh\n. \"$FAKE_RC\"\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-c\" ]; then shift; exec /bin/sh -c \"$1\"; fi\n  shift\ndone\n",
        );

        // Run the probe script with SHELL pointed at the stub, and a PATH that
        // does NOT include `bindir`, so only the login-shell step can find it.
        let out = std::process::Command::new(shelbi_core::platform::posix_shell())
            .arg("-c")
            .arg(probe_script())
            .env("SHELL", &stub_shell)
            .env("FAKE_RC", &rc)
            .env("HOME", &dir) // no ~/.shelbi/bin here
            .env("PATH", "/usr/bin:/bin")
            .output()
            .unwrap();
        assert!(out.status.success(), "probe script failed: {out:?}");

        let stdout = String::from_utf8_lossy(&out.stdout);
        let probe = parse_probe_output(&stdout, &hub);
        let found = probe
            .path_binary
            .expect("probe must find the rc-file-PATH shelbi");
        assert_eq!(found.path, stub_shelbi.to_string_lossy());
        assert_eq!(found.version.unwrap(), v(0, 9, 3));
        assert!(probe.shelbi_bin.is_none(), "no managed copy was installed");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
