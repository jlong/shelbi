//! `shelbi __review-serve -- <cmd...>` — the thin launch wrapper the Review
//! agent runs in place of the raw serve command from a workflow `review:`
//! recipe (the orchestrator renders the serve line wrapped in this; see
//! `render_review_recipe_section`).
//!
//! Why it exists: the review dev server is started by the *agent* inside its
//! tmux pane and promptly detaches itself into the background, so when the pane
//! is torn down the server's whole process tree (`next-server`, `esbuild`,
//! `contentlayer2`, …) is orphaned to launchd, keeps running, and holds the
//! review port — leftovers pile up across loads. Shelbi never spawned it, so it
//! had nothing to kill.
//!
//! This wrapper fixes that by owning the launch topology without owning the
//! command (the `review:` recipe stays project-customizable):
//!
//! - It starts the serve command in its **own session** via `setsid`, so the
//!   new session's leader is the serve process and its process-group id equals
//!   that pid. Every grandchild the server forks inherits that group.
//! - It records the pgid to `$SHELBI_REVIEW_PGID_FILE` (hub-side, set by the
//!   orchestrator) so any teardown path can `kill(-pgid, …)` the whole tree
//!   later — even after a hub/daemon restart, since the record is on disk.
//! - On a clean child exit it removes the record. If the wrapper is itself
//!   killed first (the pane's SIGHUP), the record is deliberately left in place:
//!   that is exactly the orphaned-server case teardown must still reap.

/// Env var naming the file this wrapper writes the launched server's
/// process-group id into. The orchestrator injects it into the review pane
/// (see `local_pane_tmux_argv`); its value is
/// `shelbi_state::review_serve_pgid_path(project, workspace)`. Absent on a manual
/// invocation, in which case the server still runs but isn't orchestrator
/// -tracked. Spelled once in `shelbi_state` so producer and consumer can't
/// drift.
use shelbi_state::REVIEW_SERVE_PGID_FILE_ENV as PGID_FILE_ENV;

/// Run `cmd` (the serve command and its args, everything after `--`) in its own
/// session, record its pgid, wait for it, and propagate its exit status.
pub fn run(cmd: Vec<String>) -> anyhow::Result<()> {
    let mut parts = cmd.into_iter();
    let program = parts
        .next()
        .ok_or_else(|| anyhow::anyhow!("shelbi __review-serve: no command given after `--`"))?;
    let args: Vec<String> = parts.collect();

    let mut command = std::process::Command::new(&program);
    command.args(&args);

    // Start the server as a session leader: a new session implies a new process
    // group whose id is the child's pid, so a single `kill(-pgid)` from any
    // teardown path reaps the server and every grandchild at once. setsid also
    // drops the controlling tty; inherited stdio (the pane) is kept, so the
    // agent still sees the server's output while it polls the ready probe.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Safety: the closure runs in the forked child before exec and only
        // calls async-signal-safe `setsid`/`errno` — no allocation, no shared
        // state. Returning the error aborts the exec (surfaced as spawn error).
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    // Windows: its own process group, out of the pane's Ctrl+C. Teardown's group
    // signal there is `taskkill /T` on this pid, which takes the whole tree.
    #[cfg(not(unix))]
    shelbi_core::platform::new_process_group(&mut command);

    let mut child = command
        .spawn()
        .map_err(|e| anyhow::anyhow!("shelbi __review-serve: failed to start `{program}`: {e}"))?;

    // setsid made the child a session + group leader, so pgid == pid. On
    // Windows the start time rides along so teardown can tell this server from
    // a later process that reuses its pid (always `None` on Unix, which keeps
    // the one-line record).
    let pid = child.id();
    record_pgid(pid as i32, shelbi_core::platform::process_start_time(pid));

    let status = child.wait()?;
    // Clean exit: drop the record so a later teardown doesn't chase a dead
    // (possibly recycled) pgid.
    clear_pgid_record();
    std::process::exit(status.code().unwrap_or(1));
}

/// Persist the launched server's pgid (and start time, when known) to
/// `$SHELBI_REVIEW_PGID_FILE`, in the format
/// [`shelbi_state::read_review_serve_record`] reads.
/// Best-effort: a write failure just means this server won't be auto-reaped on
/// teardown (the pre-fix behavior), so it must never abort the launch.
fn record_pgid(pgid: i32, start_time: Option<u64>) {
    let Some(path) = pgid_file() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let body = match start_time {
        Some(start) => format!("{pgid}\n{start}\n"),
        None => format!("{pgid}\n"),
    };
    let _ = std::fs::write(&path, body);
}

/// Remove the pgid record on a clean exit. Best-effort and idempotent.
fn clear_pgid_record() {
    if let Some(path) = pgid_file() {
        let _ = std::fs::remove_file(path);
    }
}

/// The pgid record's path: what `$SHELBI_REVIEW_PGID_FILE` names, with the
/// hub-global path a pane launched before an upgrade still carries rehomed under
/// the pane's `$PROJECT`, where teardown looks.
fn pgid_file() -> Option<std::path::PathBuf> {
    let path = std::env::var_os(PGID_FILE_ENV)?;
    let project = std::env::var("PROJECT").ok();
    Some(shelbi_state::rehome_review_serve_pgid_path(
        std::path::Path::new(&path),
        project.as_deref(),
    ))
}
