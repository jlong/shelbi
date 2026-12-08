//! The models OpenCode lists, with each one's reasoning variants: what the
//! Default model pickers and the agent editor's Model and Reasoning effort
//! pickers offer for an OpenCode runner. Its `provider/model` ids depend on
//! the providers the user configured, so there's no fixed list
//! ([`shelbi_core::model_suggestions`] has none for it); this asks the
//! installed OpenCode.
//!
//! The probe runs once per process, off the UI thread, the first time a
//! picker asks ([`catalog`]), within [`DEADLINE`]. Until it answers the
//! catalog is [`Catalog::Probing`]; when it can't answer (OpenCode isn't
//! installed, too old, or no answer in time) it's [`Catalog::Unavailable`]
//! and the pickers take a typed model only. A client that draws a picker
//! waits on [`wait`] off its UI thread and redraws when it returns.
//!
//! How it asks: `opencode models` prints the `provider/model` ids but not
//! their variants, so the probe starts a private `opencode serve` (an
//! ephemeral loopback port, a one-off password, its own process group) and
//! reads `GET /api/model`, each model with its variants, then stops it.
//! Nothing in the user's OpenCode config or background service is touched.
//! If the server doesn't answer, `opencode models --standalone` gives the
//! ids alone (no effort is offered then).

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use shelbi_core::{OpenCodeModel, ReasoningEffort};

/// How long the probe may take, end to end.
pub const DEADLINE: Duration = Duration::from_secs(5);

/// What OpenCode lists, as the pickers see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Catalog {
    /// The probe is still running.
    Probing,
    /// The models, sorted by id.
    Listed(Arc<[OpenCodeModel]>),
    /// No list: the pickers take a typed model only.
    Unavailable,
}

impl Catalog {
    /// The listed ids (none while probing or unavailable).
    pub fn ids(&self) -> Vec<String> {
        match self {
            Catalog::Listed(models) => models.iter().map(|m| m.id.clone()).collect(),
            _ => Vec::new(),
        }
    }

    /// `model`'s entry, when listed.
    pub fn model(&self, model: &str) -> Option<&OpenCodeModel> {
        match self {
            Catalog::Listed(models) => models.iter().find(|m| m.id == model),
            _ => None,
        }
    }

    /// The efforts `model` takes: the ones it reports a same-named variant
    /// for. Empty for no model, an unlisted one, or one without them.
    pub fn efforts(&self, model: Option<&str>) -> Vec<ReasoningEffort> {
        model
            .and_then(|m| self.model(m))
            .map(|m| shelbi_core::efforts_for_variants(&m.variants))
            .unwrap_or_default()
    }

    /// The probe has answered (either way).
    pub fn settled(&self) -> bool {
        !matches!(self, Catalog::Probing)
    }
}

/// The catalog, starting the probe on the first call. Never blocks.
///
/// A test binary never probes the machine: it sees [`Catalog::Unavailable`]
/// unless its thread installed one ([`set_for_this_thread`]).
pub fn catalog() -> Catalog {
    if let Some(c) = OVERRIDE.with(|o| o.borrow().clone()) {
        return c;
    }
    if shelbi_state::in_test_binary() {
        return Catalog::Unavailable;
    }
    let cell = cell();
    let mut state = cell.state.lock().unwrap_or_else(|e| e.into_inner());
    if !cell.started.swap(true, std::sync::atomic::Ordering::SeqCst) {
        *state = Catalog::Probing;
        std::thread::Builder::new()
            .name("opencode-models".into())
            .spawn(|| {
                let result = probe();
                let cell = self::cell();
                *cell.state.lock().unwrap_or_else(|e| e.into_inner()) = result;
                cell.ready.notify_all();
            })
            .ok();
    }
    state.clone()
}

/// The catalog once the probe has answered, or as it stands after
/// `timeout`. Blocking: for a client's background task that redraws its
/// picker when this returns. Starts the probe if nothing has.
pub fn wait(timeout: Duration) -> Catalog {
    let now = catalog();
    if now.settled() || OVERRIDE.with(|o| o.borrow().is_some()) {
        return now;
    }
    let cell = cell();
    let state = cell.state.lock().unwrap_or_else(|e| e.into_inner());
    let (state, _) = cell
        .ready
        .wait_timeout_while(state, timeout, |s| !s.settled())
        .unwrap_or_else(|e| e.into_inner());
    state.clone()
}

struct Cell {
    started: std::sync::atomic::AtomicBool,
    state: Mutex<Catalog>,
    ready: Condvar,
}

fn cell() -> &'static Cell {
    static CELL: OnceLock<Cell> = OnceLock::new();
    CELL.get_or_init(|| Cell {
        started: std::sync::atomic::AtomicBool::new(false),
        state: Mutex::new(Catalog::Probing),
        ready: Condvar::new(),
    })
}

thread_local! {
    static OVERRIDE: std::cell::RefCell<Option<Catalog>> = const { std::cell::RefCell::new(None) };
}

/// Make [`catalog`] answer `catalog` on this thread (`None` puts the probe
/// back): a test's, or the visual check's, stand-in for a real OpenCode.
pub fn set_for_this_thread(catalog: Option<Catalog>) {
    OVERRIDE.with(|o| *o.borrow_mut() = catalog);
}

/// A listed catalog of `(id, variants)`, for tests and the visual check.
pub fn listed(models: &[(&str, &[&str])]) -> Catalog {
    Catalog::Listed(
        models
            .iter()
            .map(|(id, variants)| OpenCodeModel {
                id: id.to_string(),
                variants: variants.iter().map(|v| v.to_string()).collect(),
            })
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// The probe

/// How often [`poll_models`] checks the private server.
const POLL_STEP: Duration = Duration::from_millis(50);

/// When `/api/plugin` isn't available, how long `/api/model` must stay
/// unchanged before we assume async provider plugins have finished loading.
const MODEL_STABLE_FOR: Duration = Duration::from_millis(300);

/// Ask the installed OpenCode, within [`DEADLINE`].
fn probe() -> Catalog {
    let Some((binary, env)) = locate() else {
        return Catalog::Unavailable;
    };
    let dir = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let started = Instant::now();
    probe_with(&binary, Some(&env), &dir, started + DEADLINE)
}

/// Ask `binary`, run in `dir`, by `deadline`: the server's models with
/// their variants, else `opencode models`' ids.
fn probe_with(binary: &Path, env: Option<&BTreeMap<String, String>>, dir: &Path, deadline: Instant) -> Catalog {
    let listed = serve_models(binary, env, dir, deadline)
        .or_else(|| models_command(binary, env, dir, Instant::now() + DEADLINE));
    match listed {
        Some(models) if !models.is_empty() => Catalog::Listed(sorted(models).into()),
        _ => Catalog::Unavailable,
    }
}

fn sorted(mut models: Vec<OpenCodeModel>) -> Vec<OpenCodeModel> {
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    models
}

/// The `opencode` the requirements check finds (a located one, else the
/// login `PATH`'s), when it's one Shelbi drives, and the login-shell
/// environment for it (so providers configured via shell-exported API keys
/// are visible even when launched from a GUI launcher).
fn locate() -> Option<(PathBuf, BTreeMap<String, String>)> {
    use crate::prereqs::{resolve, Binary, Platform, Probe, SystemProbe};
    let probe = SystemProbe::login();
    let located = shelbi_state::tool_paths::located();
    let (path, _) = resolve(Binary::OpenCode, &located, Platform::current(), &probe)?;
    let version = probe.version(&path).ok()?;
    if shelbi_core::opencode_version_supported(&version) == Some(false) {
        return None;
    }
    let mut env = BTreeMap::new();
    for (k, v) in shelbi_core::login_shell_env() {
        if std::env::var_os(&k).is_none() {
            env.insert(k, v);
        }
    }
    if let Ok(path_env) = std::env::join_paths(probe.path_dirs()) {
        if let Some(s) = path_env.to_str() {
            env.insert("PATH".to_string(), s.to_string());
        }
    }
    Some((path, env))
}

/// A command for `binary` with the login environment, autoupdate off, no
/// input, in its own process group (so stopping it stops its children).
///
/// Autoupdate is forced after the login environment is laid on, so a login
/// shell exporting `OPENCODE_DISABLE_AUTOUPDATE=0` can't turn a model probe
/// into an update of the user's installed OpenCode.
fn command(binary: &Path, env: Option<&BTreeMap<String, String>>, dir: &Path) -> Command {
    let mut cmd = Command::new(binary);
    cmd.current_dir(dir).stdin(Stdio::null());
    if let Some(env) = env {
        for (k, v) in env {
            cmd.env(k, v);
        }
    }
    cmd.env("OPENCODE_DISABLE_AUTOUPDATE", "1");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd
}

/// Stop a child started by [`command`]: its whole process group, asked
/// first and then made to.
fn stop(mut child: Child) {
    let pgid = child.id();
    shelbi_core::signal_process_group(pgid, false);
    let until = Instant::now() + Duration::from_millis(500);
    while Instant::now() < until {
        if let Ok(Some(_)) = child.try_wait() {
            // The leader is gone; a helper it started may not be.
            shelbi_core::signal_process_group(pgid, true);
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    shelbi_core::signal_process_group(pgid, true);
    let _ = child.kill();
    let _ = child.wait();
}

/// Start a private `opencode serve`, read its models with their variants,
/// stop it. `None` when it doesn't answer by `deadline`.
fn serve_models(
    binary: &Path,
    env: Option<&BTreeMap<String, String>>,
    dir: &Path,
    deadline: Instant,
) -> Option<Vec<OpenCodeModel>> {
    let password = one_off_password();
    let mut cmd = command(binary, env, dir);
    cmd.args(["serve", "--hostname", "127.0.0.1", "--port", "0"])
        .env("OPENCODE_PASSWORD", &password)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let stdout = child.stdout.take();
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(stdout) = stdout {
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(addr) = listening_addr(&line) {
                    let _ = tx.send(addr);
                    break;
                }
            }
        });
    }
    let found = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()
        .and_then(|addr| poll_models(&addr, &password, dir, deadline));
    stop(child);
    found
}

/// `host:port` in `server listening on http://127.0.0.1:50807`.
fn listening_addr(line: &str) -> Option<String> {
    let rest = line.split("http://").nth(1)?;
    let addr: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == ':').collect();
    addr.contains(':').then_some(addr)
}

/// Wait for OpenCode's provider plugins to settle, then read `GET /api/model`.
///
/// OpenCode's `/api/model` snapshot can precede initial plugin settlement:
/// polling it immediately after startup can return only a partial built-in
/// subset while plugins (such as `claude-agent`, `lmstudio`, `opencode`, and
/// OAuth provider plugins) are still initializing. `/api/plugin` stays empty
/// until initial plugin settlement finishes. When `/api/plugin` is unavailable,
/// we fall back to waiting for `/api/model` to stabilize for [`MODEL_STABLE_FOR`].
fn poll_models(addr: &str, password: &str, dir: &Path, deadline: Instant) -> Option<Vec<OpenCodeModel>> {
    let query = format!("location%5Bdirectory%5D={}", percent_encode(&dir.to_string_lossy()));
    let plugin_path = format!("/api/plugin?{query}");
    let model_path = format!("/api/model?{query}");
    let auth = format!("Basic {}", base64(format!("opencode:{password}").as_bytes()));
    let mut plugin_check = true;
    let mut plugins_ready = false;
    let mut stable: Option<(Vec<OpenCodeModel>, Instant)> = None;
    let mut last_non_empty: Option<Vec<OpenCodeModel>> = None;

    loop {
        if plugin_check && !plugins_ready {
            match http_get_response(addr, &plugin_path, &auth, deadline) {
                Some((200, body)) => match parse_plugins_settled(&body) {
                    Some(true) => plugins_ready = true,
                    Some(false) => {}
                    None => plugin_check = false,
                },
                Some(_) => plugin_check = false,
                None => {}
            }
        }

        if plugins_ready || !plugin_check {
            if let Some((status, body)) = http_get_response(addr, &model_path, &auth, deadline) {
                if status == 200 {
                    match parse_model_list(&body) {
                        Some(models) if !models.is_empty() => {
                            if plugins_ready {
                                return Some(models);
                            }
                            let normalized = sorted(models.clone());
                            match &stable {
                                Some((prev, since)) if *prev == normalized && since.elapsed() >= MODEL_STABLE_FOR => {
                                    return Some(models);
                                }
                                Some((prev, _)) if *prev == normalized => {}
                                _ => stable = Some((normalized, Instant::now())),
                            }
                            last_non_empty = Some(models);
                        }
                        Some(_) => stable = None,
                        // Not the shape Shelbi reads: ask `opencode models` instead.
                        None => return None,
                    }
                } else if status == 404 {
                    return None;
                }
            }
        }

        if Instant::now() + POLL_STEP >= deadline {
            if plugin_check && !plugins_ready {
                if let Some((200, body)) = http_get_response(addr, &model_path, &auth, deadline) {
                    if let Some(models) = parse_model_list(&body) {
                        if !models.is_empty() {
                            return Some(models);
                        }
                    }
                }
            }
            return last_non_empty;
        }
        std::thread::sleep(POLL_STEP);
    }
}

/// Whether `GET /api/plugin` reports that initial plugin settlement has
/// completed (`{"data":[...]}` non-empty with every plugin settled). `None`
/// when the body isn't that shape.
fn parse_plugins_settled(body: &str) -> Option<bool> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let data = value.get("data")?.as_array()?;
    if data.is_empty() {
        return Some(false);
    }
    let settled = data.iter().all(|p| {
        matches!(
            p.pointer("/state/status").and_then(|s| s.as_str()),
            None | Some("active" | "failed")
        )
    });
    Some(settled)
}

/// `opencode models --standalone`'s ids, without variants.
fn models_command(
    binary: &Path,
    env: Option<&BTreeMap<String, String>>,
    dir: &Path,
    deadline: Instant,
) -> Option<Vec<OpenCodeModel>> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return None;
    }
    let mut cmd = command(binary, env, dir);
    cmd.args(["models", "--standalone"]).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = String::new();
        let _ = stdout.read_to_string(&mut out);
        let _ = tx.send(out);
    });
    let out = rx.recv_timeout(left).ok();
    stop(child);
    let ids = shelbi_core::parse_opencode_models(&out?);
    Some(ids.into_iter().map(|id| OpenCodeModel { id, variants: Vec::new() }).collect())
}

/// The models in a `GET /api/model` answer (`{"data":[{"providerID",
/// "id", "variants":[{"id"}], "enabled"}]}`): each enabled chat model as
/// `provider/id` with its variants' ids. `None` when it isn't that shape.
pub fn parse_model_list(body: &str) -> Option<Vec<OpenCodeModel>> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let data = value.get("data")?.as_array()?;
    Some(
        data.iter()
            .filter(|m| m.get("enabled").and_then(|e| e.as_bool()).unwrap_or(true))
            .filter_map(|m| {
                let provider = m.get("providerID")?.as_str()?;
                let id = m.get("id")?.as_str()?;
                let variants = m
                    .get("variants")
                    .and_then(|v| v.as_array())
                    .map(|vs| vs.iter().filter_map(|v| v.get("id")?.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                Some(OpenCodeModel { id: format!("{provider}/{id}"), variants })
            })
            .collect(),
    )
}

/// One `GET` over HTTP/1.1 on loopback: `(status, body)`.
fn http_get_response(addr: &str, path: &str, auth: &str, deadline: Instant) -> Option<(u16, String)> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return None;
    }
    let socket = addr.parse().ok()?;
    let mut stream = TcpStream::connect_timeout(&socket, left).ok()?;
    stream.set_read_timeout(Some(left)).ok()?;
    stream.set_write_timeout(Some(left)).ok()?;
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {auth}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).ok()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).ok()?;
    http_response(&raw)
}

/// The status code and body of a raw HTTP/1.1 response (chunked or not).
fn http_response(raw: &[u8]) -> Option<(u16, String)> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&raw[..split]).to_ascii_lowercase();
    let body = &raw[split + 4..];
    let status: u16 = head.lines().next()?.split_whitespace().nth(1)?.parse().ok()?;
    let chunked = head.lines().any(|l| l.starts_with("transfer-encoding:") && l.contains("chunked"));
    let bytes = if chunked { dechunk(body)? } else { body.to_vec() };
    Some((status, String::from_utf8(bytes).ok()?))
}

/// The body of a raw HTTP/1.1 200 response (chunked or not).
#[cfg(test)]
fn http_body(raw: &[u8]) -> Option<String> {
    let (status, body) = http_response(raw)?;
    (status == 200).then_some(body)
}

/// A chunked body's bytes.
fn dechunk(mut body: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let eol = body.windows(2).position(|w| w == b"\r\n")?;
        let size_line = std::str::from_utf8(&body[..eol]).ok()?;
        let size = usize::from_str_radix(size_line.split(';').next()?.trim(), 16).ok()?;
        body = &body[eol + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(body.get(..size)?);
        body = body.get(size + 2..)?;
    }
}

fn percent_encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A password for one probe's server: never written anywhere, gone with it.
fn one_off_password() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    (0..2)
        .map(|_| {
            let mut h = RandomState::new().build_hasher();
            h.write_u128(Instant::now().elapsed().as_nanos() ^ u128::from(std::process::id()));
            format!("{:016x}", h.finish())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_model_list_reads_ids_and_variants() {
        let body = r#"{"location":{"directory":"/x"},"data":[
            {"providerID":"opencode","id":"deepseek-v4.1-flash-free","enabled":true,
             "variants":[{"id":"low"},{"id":"high"},{"id":"max","settings":{}}]},
            {"providerID":"opencode","id":"big-pickle","enabled":true,"variants":[]},
            {"providerID":"anthropic","id":"off","enabled":false,"variants":[]}]}"#;
        let models = parse_model_list(body).unwrap();
        assert_eq!(
            models,
            [
                OpenCodeModel { id: "opencode/deepseek-v4.1-flash-free".into(), variants: vec!["low".into(), "high".into(), "max".into()] },
                OpenCodeModel { id: "opencode/big-pickle".into(), variants: vec![] },
            ]
        );
        assert_eq!(parse_model_list(r#"{"data":[]}"#), Some(vec![]));
        assert_eq!(parse_model_list("<html>"), None);
        assert_eq!(parse_model_list(r#"{"error":"x"}"#), None);
    }

    #[test]
    fn efforts_are_the_chosen_models_variants() {
        let c = listed(&[("p/a", &["minimal", "low", "high"]), ("p/b", &[])]);
        assert_eq!(c.efforts(Some("p/a")), [ReasoningEffort::Low, ReasoningEffort::High]);
        assert!(c.efforts(Some("p/b")).is_empty());
        assert!(c.efforts(Some("p/unlisted")).is_empty());
        assert!(c.efforts(None).is_empty());
        assert_eq!(c.ids(), ["p/a", "p/b"]);
        assert!(Catalog::Unavailable.ids().is_empty() && Catalog::Probing.efforts(Some("p/a")).is_empty());
    }

    #[test]
    fn a_test_binary_never_probes_and_a_thread_can_stand_in() {
        assert_eq!(catalog(), Catalog::Unavailable);
        set_for_this_thread(Some(listed(&[("p/a", &[])])));
        assert_eq!(catalog().ids(), ["p/a"]);
        assert_eq!(wait(Duration::from_millis(1)).ids(), ["p/a"]);
        set_for_this_thread(None);
        assert_eq!(catalog(), Catalog::Unavailable);
    }

    #[test]
    fn the_listening_line_gives_the_address() {
        assert_eq!(listening_addr("server listening on http://127.0.0.1:50807").as_deref(), Some("127.0.0.1:50807"));
        assert_eq!(listening_addr("server password abc"), None);
    }

    #[test]
    fn http_bodies_read_plain_and_chunked() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}";
        assert_eq!(http_body(plain).as_deref(), Some("{}"));
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"\r\n3\r\n:1}\r\n0\r\n\r\n";
        assert_eq!(http_body(chunked).as_deref(), Some("{\"a\":1}"));
        assert_eq!(http_body(b"HTTP/1.1 401 Unauthorized\r\n\r\nno"), None);
        assert_eq!(http_response(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n"), Some((404, String::new())));
    }

    #[test]
    fn plugins_settled_distinguishes_empty_active_and_loading() {
        assert_eq!(parse_plugins_settled(r#"{"data":[]}"#), Some(false));
        assert_eq!(parse_plugins_settled(r#"{"data":[{"id":"a","state":{"status":"active"}}]}"#), Some(true));
        assert_eq!(
            parse_plugins_settled(r#"{"data":[{"id":"a","state":{"status":"active"}},{"id":"b","state":{"status":"failed"}}]}"#),
            Some(true)
        );
        assert_eq!(parse_plugins_settled(r#"{"data":[{"id":"a","state":{"status":"loading"}}]}"#), Some(false));
        assert_eq!(parse_plugins_settled("<html>"), None);
    }

    #[test]
    fn poll_models_waits_for_plugin_settlement_before_taking_snapshot() {
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let plugin_polls = Arc::new(AtomicUsize::new(0));
        let polls = plugin_polls.clone();
        let server = std::thread::spawn(move || {
            for stream in listener.incoming().take(6) {
                let Ok(mut stream) = stream else { break };
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("");
                let (status, body) = if path.starts_with("/api/plugin") {
                    let count = polls.fetch_add(1, Ordering::SeqCst);
                    if count < 2 {
                        ("200 OK", r#"{"data":[]}"#)
                    } else {
                        ("200 OK", r#"{"data":[{"id":"opencode.provider.claude-agent","state":{"status":"active"}}]}"#)
                    }
                } else if path.starts_with("/api/model") {
                    if polls.load(Ordering::SeqCst) < 3 {
                        ("200 OK", r#"{"data":[{"providerID":"openai","id":"partial","enabled":true,"variants":[]}]}"#)
                    } else {
                        (
                            "200 OK",
                            r#"{"data":[
                                {"providerID":"claude-agent","id":"opus","enabled":true,"variants":[{"id":"high"}]},
                                {"providerID":"lmstudio","id":"local","enabled":true,"variants":[]}
                            ]}"#,
                        )
                    }
                } else {
                    ("404 Not Found", "")
                };
                let resp = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = stream.write_all(resp.as_bytes());
                if path.starts_with("/api/model") && polls.load(Ordering::SeqCst) >= 3 {
                    break;
                }
            }
        });

        let models = poll_models(&addr, "pw", Path::new("/tmp"), Instant::now() + Duration::from_secs(3)).unwrap();
        let _ = server.join();
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["claude-agent/opus", "lmstudio/local"]);
    }

    #[test]
    fn poll_models_falls_back_to_stability_when_plugin_endpoint_is_absent() {
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let model_polls = Arc::new(AtomicUsize::new(0));
        let polls = model_polls.clone();
        let server = std::thread::spawn(move || {
            for stream in listener.incoming().take(30) {
                let Ok(mut stream) = stream else { break };
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("");
                let (status, body) = if path.starts_with("/api/plugin") {
                    ("404 Not Found", "")
                } else if path.starts_with("/api/model") {
                    let count = polls.fetch_add(1, Ordering::SeqCst);
                    if count == 0 {
                        ("200 OK", r#"{"data":[{"providerID":"openai","id":"partial","enabled":true,"variants":[]}]}"#)
                    } else {
                        (
                            "200 OK",
                            r#"{"data":[
                                {"providerID":"claude-agent","id":"opus","enabled":true,"variants":[]},
                                {"providerID":"openai","id":"full","enabled":true,"variants":[]}
                            ]}"#,
                        )
                    }
                } else {
                    ("404 Not Found", "")
                };
                let resp = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let models = poll_models(&addr, "pw", Path::new("/tmp"), Instant::now() + Duration::from_secs(3)).unwrap();
        drop(server);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["claude-agent/opus", "openai/full"]);
    }

    /// The value `cmd` sets for `key`, if it sets one.
    fn env_of(cmd: &Command, key: &str) -> Option<String> {
        cmd.get_envs()
            .find(|(k, _)| *k == std::ffi::OsStr::new(key))
            .and_then(|(_, v)| v)
            .map(|v| v.to_string_lossy().into_owned())
    }

    #[test]
    fn every_probe_command_forces_autoupdate_off_over_the_login_environment() {
        let dir = std::env::temp_dir();
        let login: BTreeMap<String, String> = [
            ("OPENCODE_DISABLE_AUTOUPDATE", "0"),
            ("PATH", "/login/bin:/usr/bin"),
            ("OPENAI_API_KEY", "key-from-login-shell"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let binary = Path::new("/nonexistent/opencode");
        for env in [Some(&login), None] {
            let cmd = command(binary, env, &dir);
            assert_eq!(env_of(&cmd, "OPENCODE_DISABLE_AUTOUPDATE").as_deref(), Some("1"));
        }
        // The rest of the login environment still reaches OpenCode.
        let cmd = command(binary, Some(&login), &dir);
        assert_eq!(env_of(&cmd, "PATH").as_deref(), Some("/login/bin:/usr/bin"));
        assert_eq!(env_of(&cmd, "OPENAI_API_KEY").as_deref(), Some("key-from-login-shell"));
        assert_eq!(cmd.get_current_dir(), Some(dir.as_path()));
    }

    #[test]
    fn basic_auth_and_query_encoding() {
        assert_eq!(base64(b"opencode:pw"), "b3BlbmNvZGU6cHc=");
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b"abc"), "YWJj");
        assert_eq!(percent_encode("/Users/a b/x"), "/Users/a%20b/x");
    }

    /// The real probe against an installed OpenCode 2.x. Run it inside a
    /// sandbox (`HOME` and the `XDG_*` dirs pointed at scratch dirs):
    /// `SHELBI_OPENCODE_LIVE_BIN=<path to opencode> cargo test -p shelbi-app
    /// --lib opencode_models::tests::live -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_probe_lists_models_with_variants() {
        let binary = PathBuf::from(std::env::var("SHELBI_OPENCODE_LIVE_BIN").expect("SHELBI_OPENCODE_LIVE_BIN"));
        let dir = std::env::temp_dir();
        let started = Instant::now();
        let catalog = probe_with(&binary, None, &dir, started + DEADLINE);
        println!("{:?} in {:?}", catalog, started.elapsed());
        let Catalog::Listed(models) = &catalog else { panic!("{catalog:?}") };
        assert!(models.iter().any(|m| !m.variants.is_empty()), "{models:?}");
        assert!(started.elapsed() < DEADLINE + Duration::from_secs(1));
        let fallback = models_command(&binary, None, &dir, Instant::now() + DEADLINE).unwrap();
        println!("opencode models: {:?}", fallback.iter().map(|m| &m.id).collect::<Vec<_>>());
        assert!(!fallback.is_empty());
    }
}
