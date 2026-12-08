//! Live model catalogs for runners whose available models depend on the
//! installed CLI and the user's configured accounts/providers: OpenCode
//! (delegated to [`crate::opencode_models`]), Grok (`grok models`),
//! Antigravity (`agy models`), and Pi (`pi --list-models`).
//!
//! Each runner's probe runs at most once per process, off the UI thread, the
//! first time a picker asks ([`ids`], [`efforts`], or [`catalog_settled`]).
//! Until it answers the catalog is [`Catalog::Probing`]; when it can't answer
//! (CLI missing, not logged in, or timed out) it settles to
//! [`Catalog::Unavailable`] and pickers offer "Use runner default" plus
//! "Custom model…". A client that draws a picker calls [`wait`] on a
//! background executor and redraws when it returns.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use shelbi_core::{ReasoningEffort, RunnerKind};

use crate::prereqs::{resolve, Binary, Platform, Probe, SystemProbe};

/// How long a single runner's model-list CLI probe may take.
pub const DEADLINE: Duration = Duration::from_secs(10);

/// One model discovered from a runner CLI, plus its exact supported reasoning
/// efforts when the CLI reports per-model effort capabilities (Antigravity's
/// `<base>-<tier>` variants, Pi's `thinking: yes|no` column). `None` means the
/// CLI does not report per-model effort limits, so the runner's full scale
/// applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelEntry {
    pub id: String,
    pub efforts: Option<Vec<ReasoningEffort>>,
}

/// State of a dynamic runner's model catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Catalog {
    /// The probe is still running.
    Probing,
    /// The models reported by the runner CLI.
    Listed(Arc<[ModelEntry]>),
    /// No list available: pickers fall back to "Use runner default" and
    /// "Custom model…".
    Unavailable,
}

impl Catalog {
    /// Listed model ids (empty while probing or unavailable).
    pub fn ids(&self) -> Vec<String> {
        match self {
            Catalog::Listed(models) => models.iter().map(|m| m.id.clone()).collect(),
            _ => Vec::new(),
        }
    }

    /// Look up `model` in the listed catalog. For Antigravity, a legacy
    /// effort-suffixed id such as `gemini-4-neon-high` also matches its base
    /// `gemini-4-neon` entry.
    pub fn entry(&self, kind: RunnerKind, model: &str) -> Option<&ModelEntry> {
        let Catalog::Listed(models) = self else {
            return None;
        };
        if let Some(found) = models.iter().find(|m| m.id == model) {
            return Some(found);
        }
        if kind == RunnerKind::Antigravity {
            let base = shelbi_core::split_antigravity_effort_suffix(model).0;
            if base != model {
                return models.iter().find(|m| m.id == base);
            }
        }
        None
    }

    /// Whether the probe has finished (either listed or unavailable).
    pub fn settled(&self) -> bool {
        !matches!(self, Catalog::Probing)
    }
}

/// Whether `kind` discovers its model list dynamically by probing the
/// installed runner CLI.
pub fn has_dynamic_catalog(kind: RunnerKind) -> bool {
    matches!(
        kind,
        RunnerKind::OpenCode | RunnerKind::Grok | RunnerKind::Antigravity | RunnerKind::Pi
    )
}

/// Whether `kind`'s model catalog has settled (always `true` for runners with
/// static/no suggestions). Starts the background probe on first call for a
/// dynamic runner.
pub fn catalog_settled(kind: RunnerKind) -> bool {
    match kind {
        RunnerKind::OpenCode => crate::opencode_models::catalog().settled(),
        RunnerKind::Grok | RunnerKind::Antigravity | RunnerKind::Pi => catalog(kind).settled(),
        RunnerKind::Claude | RunnerKind::Codex | RunnerKind::Generic => true,
    }
}

/// The model ids currently known for `kind` (starting the background probe on
/// first call for a dynamic runner). Never blocks.
pub fn ids(kind: RunnerKind) -> Vec<String> {
    match kind {
        RunnerKind::OpenCode => crate::opencode_models::catalog().ids(),
        RunnerKind::Grok | RunnerKind::Antigravity | RunnerKind::Pi => catalog(kind).ids(),
        _ => Vec::new(),
    }
}

/// The reasoning efforts available for `kind` and `model`.
///
/// - OpenCode delegates to [`crate::opencode_models`] (only variants reported
///   for the chosen model).
/// - Antigravity and Pi narrow to the model's reported effort capabilities when
///   `model` is present in a settled catalog; otherwise (no model chosen,
///   custom/unlisted model, or probe unavailable) they offer the runner's full
///   scale so nothing is blocked.
/// - All other runners return [`shelbi_core::reasoning_efforts`].
pub fn efforts(kind: RunnerKind, model: Option<&str>) -> Vec<ReasoningEffort> {
    if kind == RunnerKind::OpenCode {
        return crate::opencode_models::catalog().efforts(model);
    }
    if matches!(kind, RunnerKind::Antigravity | RunnerKind::Pi) {
        if let Some(model) = model {
            let cat = catalog(kind);
            if let Some(entry) = cat.entry(kind, model) {
                if let Some(supported) = &entry.efforts {
                    return supported.clone();
                }
            }
        }
    }
    shelbi_core::reasoning_efforts(kind).to_vec()
}

/// The catalog for a non-OpenCode dynamic runner, starting its background
/// probe on first call. Never blocks.
///
/// A test binary never probes the machine: it sees [`Catalog::Unavailable`]
/// unless its thread installed an override ([`set_for_this_thread`]).
pub fn catalog(kind: RunnerKind) -> Catalog {
    if let Some(c) = OVERRIDE.with(|o| o.borrow().get(&kind).cloned()) {
        return c;
    }
    let Some(cell) = cell_for(kind) else {
        return Catalog::Unavailable;
    };
    if shelbi_state::in_test_binary() {
        return Catalog::Unavailable;
    }
    let mut state = cell.state.lock().unwrap_or_else(|e| e.into_inner());
    if !cell.started.swap(true, std::sync::atomic::Ordering::SeqCst) {
        *state = Catalog::Probing;
        let thread_name = format!("{}-models", kind.as_str());
        std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                let result = probe(kind);
                if let Some(cell) = cell_for(kind) {
                    *cell.state.lock().unwrap_or_else(|e| e.into_inner()) = result;
                    cell.ready.notify_all();
                }
            })
            .ok();
    }
    state.clone()
}

/// Wait up to `timeout` for `kind`'s catalog probe to settle (starting it if
/// needed). Blocking: call off the UI thread.
pub fn wait(kind: RunnerKind, timeout: Duration) {
    match kind {
        RunnerKind::OpenCode => {
            let _ = crate::opencode_models::wait(timeout);
        }
        RunnerKind::Grok | RunnerKind::Antigravity | RunnerKind::Pi => {
            let now = catalog(kind);
            if now.settled() || OVERRIDE.with(|o| o.borrow().contains_key(&kind)) {
                return;
            }
            let Some(cell) = cell_for(kind) else {
                return;
            };
            let state = cell.state.lock().unwrap_or_else(|e| e.into_inner());
            let _ = cell
                .ready
                .wait_timeout_while(state, timeout, |s| !s.settled())
                .unwrap_or_else(|e| e.into_inner());
        }
        RunnerKind::Claude | RunnerKind::Codex | RunnerKind::Generic => {}
    }
}

/// Install a test catalog for `kind` on this thread (`None` clears it).
pub fn set_for_this_thread(kind: RunnerKind, catalog: Option<Catalog>) {
    OVERRIDE.with(|o| {
        let mut map = o.borrow_mut();
        match catalog {
            Some(c) => {
                map.insert(kind, c);
            }
            None => {
                map.remove(&kind);
            }
        }
    });
}

/// Convenience helper for building a [`Catalog::Listed`] in tests without
/// per-model effort restrictions.
pub fn listed(models: &[&str]) -> Catalog {
    Catalog::Listed(
        models
            .iter()
            .map(|id| ModelEntry {
                id: id.to_string(),
                efforts: None,
            })
            .collect(),
    )
}

/// Convenience helper for building a [`Catalog::Listed`] with explicit
/// per-model effort lists in tests.
pub fn listed_with_efforts(models: &[(&str, &[ReasoningEffort])]) -> Catalog {
    Catalog::Listed(
        models
            .iter()
            .map(|(id, efforts)| ModelEntry {
                id: id.to_string(),
                efforts: Some(efforts.to_vec()),
            })
            .collect(),
    )
}

struct Cell {
    started: std::sync::atomic::AtomicBool,
    state: Mutex<Catalog>,
    ready: Condvar,
}

impl Cell {
    fn new() -> Self {
        Cell {
            started: std::sync::atomic::AtomicBool::new(false),
            state: Mutex::new(Catalog::Probing),
            ready: Condvar::new(),
        }
    }
}

fn cell_for(kind: RunnerKind) -> Option<&'static Cell> {
    match kind {
        RunnerKind::Grok => {
            static GROK: OnceLock<Cell> = OnceLock::new();
            Some(GROK.get_or_init(Cell::new))
        }
        RunnerKind::Antigravity => {
            static AGY: OnceLock<Cell> = OnceLock::new();
            Some(AGY.get_or_init(Cell::new))
        }
        RunnerKind::Pi => {
            static PI: OnceLock<Cell> = OnceLock::new();
            Some(PI.get_or_init(Cell::new))
        }
        _ => None,
    }
}

thread_local! {
    static OVERRIDE: std::cell::RefCell<HashMap<RunnerKind, Catalog>> =
        std::cell::RefCell::new(HashMap::new());
}

// ---------------------------------------------------------------------------
// Subprocess probing

fn binary_for(kind: RunnerKind) -> Option<Binary> {
    match kind {
        RunnerKind::Grok => Some(Binary::Grok),
        RunnerKind::Antigravity => Some(Binary::Antigravity),
        RunnerKind::Pi => Some(Binary::Pi),
        _ => None,
    }
}

fn args_for(kind: RunnerKind) -> &'static [&'static str] {
    match kind {
        RunnerKind::Grok => &["models"],
        RunnerKind::Antigravity => &["models"],
        RunnerKind::Pi => &["--list-models"],
        _ => &[],
    }
}

fn parse_for(kind: RunnerKind, output: &str) -> Vec<ModelEntry> {
    match kind {
        RunnerKind::Grok => shelbi_core::parse_grok_models(output)
            .into_iter()
            .map(|id| ModelEntry { id, efforts: None })
            .collect(),
        RunnerKind::Antigravity => shelbi_core::parse_antigravity_model_entries(output)
            .into_iter()
            .map(|m| ModelEntry {
                id: m.id,
                efforts: Some(m.efforts),
            })
            .collect(),
        RunnerKind::Pi => shelbi_core::parse_pi_models(output)
            .into_iter()
            .map(|m| ModelEntry {
                id: m.id,
                efforts: Some(if m.thinking {
                    shelbi_core::reasoning_efforts(RunnerKind::Pi).to_vec()
                } else {
                    Vec::new()
                }),
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn probe(kind: RunnerKind) -> Catalog {
    let Some(binary_kind) = binary_for(kind) else {
        return Catalog::Unavailable;
    };
    let Some((binary, path_env)) = locate(binary_kind) else {
        return Catalog::Unavailable;
    };
    let dir = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let started = Instant::now();
    probe_with(kind, &binary, path_env.as_deref(), &dir, started + DEADLINE)
}

fn locate(binary: Binary) -> Option<(PathBuf, Option<std::ffi::OsString>)> {
    let probe = SystemProbe::login();
    let located = shelbi_state::tool_paths::located();
    let (path, _) = resolve(binary, &located, Platform::current(), &probe)?;
    Some((path, std::env::join_paths(probe.path_dirs()).ok()))
}

fn probe_with(
    kind: RunnerKind,
    binary: &Path,
    path_env: Option<&std::ffi::OsStr>,
    dir: &Path,
    deadline: Instant,
) -> Catalog {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Catalog::Unavailable;
    }
    let mut cmd = Command::new(binary);
    cmd.args(args_for(kind))
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (k, v) in shelbi_core::login_shell_env() {
        cmd.env(k, v);
    }
    if let Some(path) = path_env {
        cmd.env("PATH", path);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let Ok(mut child) = cmd.spawn() else {
        return Catalog::Unavailable;
    };
    let Some(mut stdout) = child.stdout.take() else {
        stop(child);
        return Catalog::Unavailable;
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = String::new();
        let _ = stdout.read_to_string(&mut out);
        let _ = tx.send(out);
    });
    let out = rx.recv_timeout(left).ok();
    stop(child);
    let Some(out) = out else {
        return Catalog::Unavailable;
    };
    let models = parse_for(kind, &out);
    if models.is_empty() {
        Catalog::Unavailable
    } else {
        Catalog::Listed(models.into())
    }
}

fn stop(mut child: Child) {
    let pgid = child.id();
    shelbi_core::signal_process_group(pgid, false);
    let until = Instant::now() + Duration::from_millis(500);
    while Instant::now() < until {
        if let Ok(Some(_)) = child.try_wait() {
            shelbi_core::signal_process_group(pgid, true);
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    shelbi_core::signal_process_group(pgid, true);
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_override_controls_catalog_without_touching_machine() {
        assert_eq!(ids(RunnerKind::Grok), Vec::<String>::new());
        set_for_this_thread(RunnerKind::Grok, Some(listed(&["grok-4.7", "grok-4.6"])));
        assert_eq!(ids(RunnerKind::Grok), vec!["grok-4.7", "grok-4.6"]);
        assert!(catalog_settled(RunnerKind::Grok));
        set_for_this_thread(RunnerKind::Grok, None);
        assert_eq!(ids(RunnerKind::Grok), Vec::<String>::new());
    }

    #[test]
    fn antigravity_and_pi_narrow_efforts_per_model_when_listed() {
        set_for_this_thread(
            RunnerKind::Antigravity,
            Some(listed_with_efforts(&[
                ("claude-opus-5-5", &[ReasoningEffort::Low, ReasoningEffort::Medium, ReasoningEffort::High]),
                ("gemini-pro-orchestrator", &[]),
            ])),
        );
        assert_eq!(
            efforts(RunnerKind::Antigravity, Some("claude-opus-5-5")),
            vec![ReasoningEffort::Low, ReasoningEffort::Medium, ReasoningEffort::High]
        );
        assert_eq!(
            efforts(RunnerKind::Antigravity, Some("claude-opus-5-5-high")),
            vec![ReasoningEffort::Low, ReasoningEffort::Medium, ReasoningEffort::High]
        );
        assert!(efforts(RunnerKind::Antigravity, Some("gemini-pro-orchestrator")).is_empty());
        // Unlisted/custom or unset model keeps the full scale.
        assert_eq!(efforts(RunnerKind::Antigravity, None).len(), 4);
        assert_eq!(efforts(RunnerKind::Antigravity, Some("custom-model")).len(), 4);
        set_for_this_thread(RunnerKind::Antigravity, None);
    }

    #[test]
    fn has_dynamic_catalog_matches_expected_runners() {
        assert!(has_dynamic_catalog(RunnerKind::OpenCode));
        assert!(has_dynamic_catalog(RunnerKind::Grok));
        assert!(has_dynamic_catalog(RunnerKind::Antigravity));
        assert!(has_dynamic_catalog(RunnerKind::Pi));
        assert!(!has_dynamic_catalog(RunnerKind::Claude));
        assert!(!has_dynamic_catalog(RunnerKind::Codex));
        assert!(!has_dynamic_catalog(RunnerKind::Generic));
    }
}
