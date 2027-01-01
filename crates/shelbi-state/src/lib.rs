//! State IO: load/save projects, sessions, and per-agent markdown files.
//!
//! Agent files use YAML frontmatter (`---` fenced) with a free-form markdown
//! body. We don't depend on `gray_matter` to keep the dep tree small;
//! splitting the file at the second `---` is good enough for our format.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use chrono::{DateTime, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use shelbi_core::platform::{self, LockKind};
use shelbi_core::{
    validate_agent_id, validate_branch, validate_project_name, validate_task_id, Agent, Column,
    Project, Result, Session, Issue,
};

mod agent_workspaces;
pub mod agent_sessions;
pub mod awareness;
mod awareness_variants;
pub mod board_index;
pub mod board_rules;
pub mod change_bus;
pub mod changelog;
pub mod config_write;
mod daemon_lifecycle;
mod daemon_poller;
pub mod disk;
pub mod done_history;
mod done_refresh;
pub mod error_log;
mod event_log;
mod file_time;
pub mod gh_budget;
pub mod gh_requests;
mod gh_retry;
pub use gh_retry::{
    clear_retry_notice_sink, set_retry_notice_sink, NoticeSink, RetryKind, RetryNotice,
};
#[cfg(any(test, feature = "test-support"))]
pub use gh_retry::notify_retry_for_test;
pub mod folder_listing;
pub mod git_host;
pub mod github_search;
pub mod github_store;
pub mod linear_store;
mod hub_config;
pub mod hub_link;
mod hub_version;
mod issue_cache;
pub mod machine_state;
pub mod migration;
pub mod occupancy;
pub mod orchestrator_setup;
pub mod ownership;
pub mod issue_rules;
pub mod questions;
pub mod runner_state;
pub use migration::{
    all_workspace_migration_states, set_workspace_migration_state, workspace_migrated,
    workspace_migration_state, migration_unreachable_machines, set_migration_machine_unreachable,
    MigrationState,
};
pub use issue_cache::BOARD_CACHE_TTL;
#[cfg(any(test, feature = "test-support"))]
pub use issue_cache::seed_board_snapshot_for_test;
pub mod agents_config;
pub mod issue_auth;
pub mod issue_migrate;
pub mod issue_move;
pub mod issue_store;
pub mod issue_why;
pub mod split_store;
pub mod migrated_leftovers;
pub mod keymap;
pub mod linear_client;
pub mod linear_statuses;
pub mod pool_config;
pub mod pr_status;
pub mod poll_stalls;
pub mod results;
pub mod review_bumps;
pub mod review_serve_setup;
pub mod project_properties;
pub mod zen_flow;
pub mod workflow_config;
pub mod yaml_edit;
mod migrate;
mod pr_template;
mod project_paths;
mod resolve;
mod root;
pub mod session_identity;
pub mod session_lost;
pub mod session_runner;
mod ssh_control;
pub mod supervision_relaunch;
pub mod supervision_status;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod tailnet;
pub mod shells;
pub mod simulators;
pub mod tools;
pub mod tool_paths;
pub mod tracker_config;
#[cfg(any(test, feature = "test-support"))]
pub mod tracker_sim;
mod user_config;
mod worker_identity;
mod workflows;
mod workspace_state_migration;
mod workspace_status;
mod zen_demotions;
mod zenmode;

pub use migrate::{
    append_gitignore_snippet, apply_migration_plan, gitignore_already_has_snippet,
    plan_in_repo_migration, MigrationAction, MigrationPlan, IN_REPO_CONFIG_DIRS,
    IN_REPO_CONFIG_FILES, IN_REPO_GITIGNORE_SNIPPET,
};
pub use file_time::FileTime;
pub use issue_auth::{
    invalidate_all_cached_tokens, invalidate_cached_token, resolve_github_token,
    resolve_github_token_by_name, token_file_path, SecretToken, TokenSource,
};
pub use github_store::GitHubStore;
pub use linear_store::LinearStore;
pub use github_store::{
    gh_failure_reason, graphql_governed, graphql_read, graphql_retry, graphql_write, GraphqlRetry, search_issues, IssueSearchError, IssueSearchPage, ISSUE_SEARCH_MAX_RESULTS,
    ISSUE_SEARCH_PAGE_SIZE,
};
#[cfg(any(test, feature = "test-support"))]
pub use github_store::{clear_test_gh_runner, set_test_gh_runner, set_test_park_side_effects};
pub use issue_migrate::{
    apply_issue_migration, default_pace, plan_issue_migration, plan_issue_migration_mapped,
    plan_project_migration, IssueMigrationPlan, MigrationControls, PartialMigration, StatusRemap,
    DEFAULT_GITHUB_PACE_SECS, DEFAULT_LINEAR_PACE_SECS,
};
pub use occupancy::{project_is_working, slot_reads_working, BoardOccupancy, SlotOccupancy};
pub use review_bumps::ReviewBump;
pub use results::{latest_result, list_results, save_result, SavedResult};
pub use board_index::{
    board_index_path, board_refresh_error_path, clear_board_refresh_error, expected_board_repo,
    linear_board_repo,
    fold_assignment_overlay, github_board_repo, indexed_issue, mark_board_index_stale,
    patch_board_index_issue, read_board, read_board_index, read_board_index_numbers,
    read_board_index_viewer_login,
    read_board_refresh_error, read_board_report, read_board_report_with_cfg,
    read_board_with_cfg, read_valid_board_index, record_board_index_number,
    record_board_refresh_error, remove_board_index_issue, update_board_index, write_board_index,
    BoardFreshness, BoardIndex, BoardRefreshError, BoardReport, BoardSource, ReadPath,
    BOARD_INDEX_FILE, BOARD_INDEX_SCHEMA_VERSION, BOARD_REFRESH_ERROR_FILE,
};
pub use done_history::{
    done_history_path, patch_done_history_issue, read_done_history, remove_done_history_issue,
    update_done_history, write_done_history, DoneHistory, StaleHistory, DONE_HISTORY_FILE,
    DONE_HISTORY_TTL,
};
pub use error_log::{
    append_error, clear_errors, error_log_path, mark_errors_read, read_errors,
    read_errors_with_unread, unread_error_count, ErrorLogEntry, ERROR_LOG_CAP,
};
pub use issue_store::{
    cached_tracker_store, is_terminal_column, issue_store_for, issue_store_for_project, raw_issue_store_for,
    raw_issue_store, resolve_issue_store, BoardRead, BoardState, ClosedPage, Cursor, FileSystemStore, IssueChange,
    Added, IssueComment, IssueFields, IssueStore, NewIssue, PrioMove, RuleAsk, StatusMove,
};
pub use issue_move::{
    issue_workflow_tracked, local_issues_staying, move_issue_home, move_issue_home_with, move_refusal, workflow_move_candidates, HomeTarget,
    MovedHome,
};
pub use migrated_leftovers::{archive_local_issues, heal_migrated_leftovers, leftover_ids, ArchivedLeftovers};
pub use split_store::{issue_is_local, issue_matches_search, moved_away, new_issue_tracked, SplitStore};
pub use orchestrator_setup::{mark_orchestrator_onboarded, orchestrator_onboarded};
pub use issue_rules::{StartPolicy, StartRules};
pub use ownership::{OwnershipGate, TrackerOwner};
pub use project_paths::ProjectPaths;
pub use supervision_status::{
    clear_orchestrator_event_stall, clear_orchestrator_supervision_status,
    read_orchestrator_event_stall, read_orchestrator_supervision_status,
    write_orchestrator_event_stall, write_orchestrator_supervision_status,
};
pub use session_lost::{
    clear_session_lost, read_session_lost, session_lost_active, session_lost_path,
    write_session_lost, OutsideCause, RecoveryState, SessionLostRecord,
};
pub use root::{
    ensure_root_subdirs, expand_tilde_path, expand_tilde_str, mount_shared_test_home,
    in_test_binary, resolve as resolve_root, root, set_root_override, RootSource, STANDARD_SUBDIRS,
};

pub use agent_workspaces::{
    agent_divergence, agent_instructions_path, agent_manifest_path, agent_settings_path,
    agent_shared_preamble_path, scaffold_shared_preamble, SharedPreambleOutcome,
    DEFAULT_SHARED_PREAMBLE, HUB_SAFETY_MARKERS,
    agent_skills_dir, agent_workspace_dir, bundled_agent_manifest_yaml, classify_agent_divergence,
    compose_agent_prompt,
    content_hash, count_agent_skills, default_agent_body, default_agent_settings, is_default_agent,
    legacy_claude_md_path, list_agents, load_agent_manifest, load_agent_settings,
    load_shared_preamble,
    materialize_default_agents, maybe_emit_claude_md_migration_hint, recommend_runner_for_new_agents, orchestrator_handoff_path,
    reset_claude_md_migration_hint, self_heal_default_agents, self_heal_orchestrator_agent,
    append_orchestrator_handoff_carryover, orchestrator_handoff_carryover_path,
    ORCHESTRATOR_HANDOFF_CARRYOVER_REL,
    claim_orchestrator_handoff, discard_orchestrator_handoff, migrate_legacy_orchestrator_handoff, OrchestratorHandoffClaim, AgentDivergence, AgentMaterializeOutcome, BundledAgent, BundledSkill,
    ADVERSARIAL_AGENT,
    DEFAULT_ADVERSARIAL_INSTRUCTIONS, DEFAULT_AGENTS, DEFAULT_DEVELOPER_INSTRUCTIONS,
    DEFAULT_ORCHESTRATOR_INSTRUCTIONS, DEFAULT_QA_INSTRUCTIONS, DEFAULT_REVIEW_INSTRUCTIONS,
    DEFAULT_REVIEW_LOAD_RUN_SKILL, DEFAULT_SECURITY_INSTRUCTIONS, DEVELOPER_AGENT, HANDOFF_FILE,
    ORCHESTRATOR_AGENT, ORCHESTRATOR_HANDOFF_REL, QA_AGENT, REVIEW_AGENT, SECURITY_AGENT,
    SHARED_AGENT_DIR, SHARED_PREAMBLE_FILE, STALE_HOOK_COMMAND_MARKER,
};
pub use awareness_variants::{
    awareness_close_marker, awareness_marked_spans, awareness_open_marker, awareness_variant_groups,
    has_awareness_variants, select_awareness_variant, VariantGroup,
};
pub use hub_config::{
    hub_config_path, list_projects, load_hub_config, registered_projects, save_hub_config, touch_project_launched,
    HubConfig, ProjectMeta, ProjectSummary,
};
pub use daemon_lifecycle::{
    current_exe_daemon_refusal, daemon_lock_held, ensure_daemon_running, ensure_daemon_running_with,
    hub_cli, hub_lock_path, login_session_in_use, refuse_current_exe_daemon, refuse_daemon_starts, set_daemon_launcher, stop_daemon,
    stop_daemon_with, DaemonLauncher, DaemonStartError,
    StopOutcome, DAEMON_JOB_DRAIN, DAEMON_RESTART_WINDOW,
};
pub use change_bus::{
    publish_change, publish_layout, subscribe_changes, ChangeNotification, ChangeSubscription, DocsMove,
    LayoutEvent,
};
pub use daemon_poller::{acquire_poller_lock, poller_lock_path, PollerLock};
pub use hub_version::{
    classify_daemon_version, daemon_version_status, ensure_daemon_matches_for_mutation,
    probe_daemon_hello, read_daemon_ack, DaemonHello, DaemonProbe, DaemonVersionStatus,
    CLIENT_VERSION, HUB_PROTOCOL_VERSION,
};
pub use resolve::{
    cleanup_legacy_markers, project_roots, resolve_project_for_cwd, MarkerCleanup, ProjectRoot,
};
pub use worker_identity::{identity_conflict, identity_conflict_in, IdentityConflict, WorkerEnv};
pub use ssh_control::{
    cleanup_stale_control_masters, daemon_pid_file_path, ensure_ssh_control_dir,
    effective_forward, forward_state_path, is_process_alive, load_forward_state, load_host_forward, read_daemon_pid,
    read_daemon_pid_record, recorded_daemon_is_same_process, reconcile_forward_state,
    remote_hub_endpoint, remote_hub_socket_path,
    remove_daemon_pid_file, reverse_forward_spec, reverse_forward_spec_tcp, save_host_forward,
    ssh_control_dir, ssh_control_path_template, tcp_forward_port_base, tcp_forward_port_span,
    write_daemon_pid,
    CmCleanupOutcome, DaemonPidRecord, EffectiveForward, HostForward, HubEndpoint, TCP_FORWARD_BIND_ADDR,
    TCP_FORWARD_PORT_BASE, TCP_FORWARD_PORT_SPAN,
};
pub use tools::{AppTools, ToolChoice, ToolKind};
pub use user_config::{
    editor_display_name, load_user_config, parse_tailscale_tag, resolve_diff_tool, resolve_editor, resolve_editor_choice,
    resolve_editor_choice_from, resolve_editor_source, resolved_editor_name, save_user_config,
    scaffold_user_config_if_missing, update_user_config, user_config_path, AnsiPair, AppIcon, DesktopConfig,
    DesktopNotifications, EditorSource, Keymap, OptionAsMeta, SimulatorsConfig, TerminalColors, TerminalScrollbar, ThemeClient, ThemePreference, ThemeSetting, ToolPaths, TailscaleConfig, TuiConfig, UserConfig, ZenToggleChord,
    DEFAULT_EDITOR, DEFAULT_TAILSCALE_TAG,
};
pub use workflows::{
    list_workflows, load_project_statuses, load_task_workflow, load_workflow,
    resolve_task_workflow_name, save_project_statuses, scaffold_project_statuses,
    scaffold_new_project_workflows, scaffold_project_workflow, statuses_path, workflow_path,
    workflows_dir,
};
pub use event_log::{
    append_board_rate_limited_event,
    append_actions_skipped_event, append_branch_kept_event,
    append_board_unreachable_event,
    append_daemon_event,
    append_ci_event, append_clarification_event, append_job_event, append_reminder_event,
    append_job_overdue_event, append_machine_event, append_task_overdue_event, machine_event_wakes, MachineEvent, MachineWork, quote_event_text, split_event_words, unquote_event_value, JobEvent, append_dispatch_event, append_external_event,
    append_handoff_action_failed_event, append_handoff_refused_event, append_result_event, append_session_event,
    append_orchestrator_session_event,
    append_orphan_reap_failed_event, append_orphan_reaped_event, OrphanReapRead,
    append_handoff_event, append_handoff_launch_event, append_orchestrator_switch_event, append_agent_switch_event, append_heartbeat_event, append_integration_event, append_issue_comment_event,
    append_limit_resume_event, append_marker_deferred_event, append_marker_skipped_event,
    append_transition_marker_event,
    append_github_merge_reconcile_event, append_merge_conflict_event, append_merge_event,
    append_message_ack_event, MERGE_REBASE_CONFLICT_REASON,
    append_message_event, append_message_undeliverable_event, append_migration_event, append_project_event,
    append_push_event, last_pushed_tip_from_events,
    append_rebase_event, append_review_ready_event, append_review_slot_override_event,
    append_send_degraded_event, append_send_event, append_settings_selfheal_event, append_supervision_event,
    append_task_edit_event, append_task_event, append_task_event_actions_skipped,
    append_workspace_dialog_event,
    append_runner_pause_event, append_workspace_event, append_workspace_pane_event,
    append_workspace_pause_event,
    append_worktree_detach_event, append_worktree_detach_skipped_event, append_zen_dryrun_event,
    append_zen_mode_event, delivery_id,
    acquire_event_delivery_lock, advance_event_cursor, append_event_queue_event, CursorAdvance,
    claim_event_follower, emit_event_body, event_cursor_path,
    event_follower_owner, live_event_follower, EventDeliveryLock,
    event_follower_path, event_log_current_base, event_log_head, event_log_rotation_status,
    events_log_path,
    format_gib, is_awareness_digest_trigger, latest_task_transition_targets,
    message_delivery_status, read_event_log_from, read_event_log_from_deadline,
    read_event_log_last_lines, read_event_log_recent, read_event_log_retained,
    read_event_log_since, read_event_log_tail,
    read_or_initialize_event_cursor, read_or_initialize_event_cursor_deadline, recent_dispatch_active,
    release_event_follower, task_event_body, write_event_cursor,
    EventEnvelope, EventKind, EventLogBlocker, EventLogRead, EventLogRotationStatus, FeedRead, HandoffCause, MessageDelivery, UndeliverableReason, ReviewReadyEvent, ZenHeartbeatCue, ACTIONS_SKIPPED_MARKER, DAEMON_ACK,
    EXTERNAL_ISSUE_COMMENT_CAUSE, EXTERNAL_ISSUE_RECONCILE_CAUSE,
    GITHUB_MERGE_RECONCILE_CAUSE, ISSUE_ADOPTION_CAUSE, ORCH_EVENT_CALLBACK_SOCK_ENV,
    READY_MARKER_HANDOFF_ALIASES, READY_MARKER_HANDOFF_CAUSE,
};
pub use agent_sessions::{
    adopt_agent_session, agent_sessions_path, begin_agent_session, begin_orchestrator_session,
    capture_agent_session, confirm_agent_session, current_agent_session, end_orchestrator_session, forget_orchestrator_session,
    is_session_uuid, load_agent_sessions, load_orchestrator_session, orchestrator_session_path,
    report_orchestrator_session, resume_orchestrator_session, update_agent_sessions, update_orchestrator_session,
    AgentSession, AgentSessions, IdSource, OrchestratorSession, ResumeReason,
    SessionLaunch, SessionPlan,
};
pub use runner_state::{
    clear_runner_state, read_runner_state, runner_state_path, sanitize_runner_reason,
    write_runner_state, RunnerState, RunnerStateReport,
};
pub use workspace_state_migration::{
    legacy_workspace_state_dirs, migrate_legacy_workspace_state_dir, LegacyStateDisposition,
};
pub use workspace_status::{
    clear_observation_degraded, mark_observation_degraded, observation_degraded,
    observation_degraded_path, clear_review_serve_pgid, clear_workspace_status, control_socket_path, hub_socket_path,
    load_workspace_status, parse_orchestrator_title_state, parse_pane_title_marker,
    parse_pane_title_state, read_review_serve_pgid, read_review_serve_record, rehome_review_serve_pgid_path,
    review_serve_pgid_path, save_workspace_status, workspace_status_path, workspaces_dir,
    read_turn_end_wake, waiting_jobs, PaneMarker, PauseDetail, TurnEndWake, WorkspaceState, WorkspaceStatus,
    JOB_REPORT_GRACE, REVIEW_SERVE_PGID_FILE_ENV, WORKSPACE_ENV,
};
pub use changelog::{
    changelog_template_path, scaffold_changelog_template, ChangelogTemplateOutcome,
    CHANGELOG_TEMPLATE_FILE, DEFAULT_CHANGELOG_TEMPLATE,
};
pub use pr_template::{
    pr_template_path, scaffold_pr_template, PrTemplateOutcome, DEFAULT_PR_TEMPLATE,
    PR_TEMPLATE_FILE,
};
pub use zen_demotions::{clear_zen_demotion, record_zen_user_move, zen_demoted_task_ids};
pub use zenmode::{
    read_zenmode_summary, scaffold_zenmode, zenmode_path, ZenmodeOutcome, DEFAULT_ZENMODE,
    ZENMODE_FILE,
};

/// How long a test waits for real background work (a thread, a process, `git init`)
/// before it gives up. Long, so a slow machine doesn't fail the test. A passing one takes
/// no longer for it: each wait ends as soon as the thing happens. A test that always runs
/// into its limit needs a short one of its own.
#[cfg(any(test, feature = "test-support"))]
pub(crate) const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

#[cfg(test)]
pub(crate) mod test_lock {
    //! Shared mutex for all tests that mutate the process-wide
    //! `SHELBI_HOME` env var. Per-module locks would race because the
    //! env var is global.
    //!
    //! [`LOCK`] is a thin **poison-immune** facade over a private
    //! `Mutex<()>`. A test that panics while holding the guard poisons the
    //! inner mutex; a plain `std::sync::Mutex` would then hand every *other*
    //! test that acquires the lock a `PoisonError`, so a single real failure
    //! turns into a cascade of hundreds of unrelated `PoisonError` failures
    //! and the CI signal for the PR that tripped it becomes useless. `lock()`
    //! recovers the guard from a poisoned inner mutex ([`PoisonError::into_inner`]),
    //! so one failing test reports exactly one failure. It returns a
    //! `Result` (always `Ok`) so the existing `.lock().unwrap()` /
    //! `.lock().unwrap_or_else(|p| p.into_inner())` call sites all keep
    //! compiling unchanged.
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, MutexGuard, PoisonError};

    const HUB_SOCK: &str = "SHELBI_HUB_SOCK";

    static INNER: Mutex<()> = Mutex::new(());

    /// The shared test lock. Poison-immune — see the module docs.
    pub static LOCK: TestLock = TestLock;

    /// Poison-immune facade over the shared env mutex.
    pub struct TestLock;

    /// The result [`TestLock::lock`] hands back. Always `Ok`; the `Err` arm
    /// exists only so `.lock().unwrap_or_else(|p| p.into_inner())` call sites
    /// still type-check. Aliased to keep the (never-triggered) `type_complexity`
    /// lint off the public signature.
    type Acquired = Result<MutexGuard<'static, ()>, PoisonError<MutexGuard<'static, ()>>>;

    impl TestLock {
        /// Acquire the shared lock, recovering from a prior panic's poison so
        /// one failing test can never cascade `PoisonError` into the rest.
        pub fn lock(&self) -> Acquired {
            Ok(INNER.lock().unwrap_or_else(PoisonError::into_inner))
        }
    }

    /// Holds `SHELBI_HUB_SOCK` at a test's own value, or unset, and puts back
    /// what was there on drop, so a test that panics can't leave its dead
    /// socket to every later test in the process. Callers hold [`LOCK`] for
    /// the guard's lifetime (take the lock first), so the process-wide env var
    /// isn't changed under a parallel test.
    pub struct SockGuard {
        prev: Option<OsString>,
        path: Option<PathBuf>,
    }

    impl SockGuard {
        /// Point the variable at a short, unique path with nothing at it. The
        /// socket and its `.lock` are removed on drop. macOS caps Unix-socket
        /// paths at ~104 bytes, so the path stays under `/tmp` (the temp dir
        /// on Windows, which has no `/tmp`).
        pub fn new(tag: &str) -> Self {
            #[cfg(unix)]
            let tmp = PathBuf::from("/tmp");
            #[cfg(not(unix))]
            let tmp = std::env::temp_dir();
            let path = tmp.join(format!("shb-{tag}-{}.sock", std::process::id()));
            let guard = Self { prev: std::env::var_os(HUB_SOCK), path: Some(path) };
            guard.remove_files();
            std::env::set_var(HUB_SOCK, guard.path());
            guard
        }

        /// Unset the variable, so the hub socket is the one in the test's home.
        pub fn unset() -> Self {
            let guard = Self { prev: std::env::var_os(HUB_SOCK), path: None };
            std::env::remove_var(HUB_SOCK);
            guard
        }

        /// The path [`SockGuard::new`] picked.
        pub fn path(&self) -> &Path {
            self.path.as_deref().expect("an unset guard has no socket path")
        }

        fn remove_files(&self) {
            let Some(path) = &self.path else { return };
            let _ = std::fs::remove_file(path);
            let mut lock = path.clone().into_os_string();
            lock.push(".lock");
            let _ = std::fs::remove_file(lock);
        }
    }

    impl Drop for SockGuard {
        fn drop(&mut self) {
            self.remove_files();
            match &self.prev {
                Some(v) => std::env::set_var(HUB_SOCK, v),
                None => std::env::remove_var(HUB_SOCK),
            }
        }
    }

    #[test]
    fn a_panic_puts_the_hub_socket_variable_back() {
        let _lock = LOCK.lock().unwrap();
        let _outer = SockGuard::new("guard-outer");
        let before = std::env::var_os(HUB_SOCK);
        let guards: [fn() -> SockGuard; 2] = [|| SockGuard::new("guard-inner"), SockGuard::unset];
        for guard in guards {
            let unwound = std::panic::catch_unwind(|| {
                let _guard = guard();
                assert_ne!(std::env::var_os(HUB_SOCK), before);
                // Unwinds as a panic does, without printing one.
                std::panic::resume_unwind(Box::new("the test failed"));
            });
            assert_eq!(unwound.unwrap_err().downcast_ref(), Some(&"the test failed"));
            assert_eq!(std::env::var_os(HUB_SOCK), before);
        }
    }
}

/// Default contents of the per-project workspace settings template. Lives at
/// `~/.shelbi/projects/<name>/workspace-settings.json.template` after
/// `shelbi init --project <name>` runs. The `.template` suffix is retained
/// because user-authored templates may still contain
/// `{{workspace_permissions_mode}}` — see [`render_workspace_settings`]. The
/// embedded default no longer needs that placeholder: the workspace spawn path
/// passes `--permission-mode` directly on claude's command line, so the
/// rendered `settings.json` is purely the title-state hooks.
pub const DEFAULT_WORKSPACE_SETTINGS_TEMPLATE: &str =
    include_str!("default_workspace_settings.json.template");

/// Workspace settings the **review** agent scaffolds: the same pane-state /
/// message hooks as [`DEFAULT_WORKSPACE_SETTINGS_TEMPLATE`], plus a
/// `permissions.deny` block on `Edit`/`Write`/`NotebookEdit`.
///
/// The review agent loads, builds, and serves a finished branch for a human to
/// inspect — it must never modify the code under review. That no-edit posture
/// is enforced here, in a deny block Claude actually honors while still
/// allowing the read/exec tools the agent needs, rather than in a launch mode
/// (`plan`) that would disable all tool use and stall the agent on an
/// ExitPlanMode prompt. See [`crate::agent_workspaces::DEFAULT_AGENTS`].
pub const DEFAULT_REVIEW_WORKSPACE_SETTINGS_TEMPLATE: &str =
    include_str!("default_review_settings.json.template");

/// Default shelbi root directory.
///
/// Resolves via [`root::resolve`] — see that function for the full
/// precedence chain. This name is kept for the many in-flight callers
/// that pre-date the `--root` flag; new code should call
/// [`root::root`] directly.
pub fn shelbi_home() -> Result<PathBuf> {
    root::root()
}

pub fn projects_dir() -> Result<PathBuf> {
    Ok(projects_dir_in(&shelbi_home()?))
}

/// [`projects_dir`] under an explicit Shelbi `home` instead of the resolved
/// one, for callers (and fixtures) that hand a home to a child `shelbi`
/// rather than setting `SHELBI_HOME` in-process.
pub fn projects_dir_in(home: &Path) -> PathBuf {
    home.join("projects")
}

/// Whether `project` already has a discoverable local registration in either
/// supported config shape.
pub fn has_project_registration(project: &str) -> Result<bool> {
    validate_project_name(project)?;
    let dir = projects_dir()?;
    Ok(dir.join(format!("{project}.yaml")).is_file()
        || dir.join(project).join("local.yaml").is_file())
}

/// Whether this machine already has any locally registered project.
/// Recognizes both the flat global `<name>.yaml` shape and the split
/// in-repo `<name>/local.yaml` shape without loading or migrating either.
/// Incomplete per-project directories do not count as registrations.
pub fn has_any_project_registration() -> Result<bool> {
    let dir = projects_dir()?;
    if !dir.exists() {
        return Ok(false);
    }
    for entry in fs::read_dir(&dir)? {
        let path = entry?.path();
        if (path.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("yaml"))
            || (path.is_dir() && path.join("local.yaml").is_file())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn sessions_dir() -> Result<PathBuf> {
    Ok(shelbi_home()?.join("sessions"))
}

pub fn project_dir(project: &str) -> Result<PathBuf> {
    // Storage-layer chokepoint: every per-project *state* path (tasks/,
    // state.json, workspaces/) derives from here, so validating the name
    // once keeps a `../`-style project from escaping the projects dir.
    // Config paths (agents/, workflows/, …) route through
    // [`config_project_dir`] instead, which is config-mode-aware.
    validate_project_name(project)?;
    Ok(projects_dir()?.join(project))
}

/// Config-half base directory for `project`, resolved config-mode-aware.
///
/// * **Global mode** (the default): the config half lives alongside the
///   state half at `~/.shelbi/projects/<name>/`, so this returns exactly
///   [`project_dir`].
/// * **In-repo mode**: the config half is committed to the repo, so this
///   returns `<repo>/.shelbi/` — where the project's `agents/`,
///   `workflows/`, `statuses.yaml`, and workspace-settings template live
///   and are read from.
///
/// This is the config-path counterpart to [`project_dir`] (the state-path
/// base): every mode-aware config helper — [`agents_dir`],
/// [`workflows_dir`](crate::workflows_dir), [`statuses_path`](crate::statuses_path),
/// the agent instruction/log path helpers — derives from here so reads and
/// writes agree and follow the mode.
///
/// The project is loaded to learn its [`ConfigMode`](shelbi_core::ConfigMode).
/// When it can't be loaded yet — mid-`shelbi init`, before any config file
/// exists — this degrades to the global [`project_dir`], mirroring how
/// [`workspace_settings_template_path`]'s mode-aware wrapper falls back to
/// the default path for a not-yet-created project. The load is the
/// migration-free [`load_project_bare`], so calling a config helper never
/// re-enters the one-shot migrations [`load_project`] runs (which would
/// recurse) and never has heavy side effects.
///
/// The global branch keys on `project` (the registry alias / filename), not
/// the loaded `name:`, so a pick-up-suffixed alias resolves its config half
/// under the same directory as its state half. Only the in-repo branch is
/// name-independent (it keys on the repo path).
pub fn config_project_dir(project: &str) -> Result<PathBuf> {
    match load_project_bare(project) {
        Ok(p) if p.config_mode == Some(shelbi_core::ConfigMode::InRepo) => {
            <Project as ProjectPaths>::config_root(&p)
        }
        // Global mode, or a project that can't be loaded yet — both resolve
        // to the global per-project directory, keyed on the alias.
        _ => project_dir(project),
    }
}

/// Reject a name that isn't exactly one *normal* path component, closing
/// `..` / absolute / separator traversal at the path chokepoints that
/// `join` a caller-influenced name. Mirrors
/// [`shelbi_core::validate_project_name`]'s security-critical invariant for
/// the workspace/agent chokepoints #137's hardening didn't cover
/// (Shelbi ContextStore docs/planning:reviews/adversarial-2026-07/state-runtime.md
/// F14): a hostile or synced workspace/agent name could
/// otherwise escape a project's `workspaces/` or `~/.shelbi/projects/<p>/agents/`.
pub fn ensure_flat_path_component(kind: &str, name: &str) -> Result<()> {
    use std::path::{Component, Path};
    let mut comps = Path::new(name).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(c)), None) if c.to_str() == Some(name) => Ok(()),
        _ => Err(shelbi_core::Error::Other(format!(
            "invalid {kind} name (must be a single path component — no `/`, `..`, \
             or absolute path): {name:?}"
        ))),
    }
}

/// Resolve the workspace settings template path for a project: the override
/// in [`Project::workspace_settings_template`] (with `~` expansion) if set,
/// otherwise the mode-aware default resolved through [`ProjectPaths`].
///
/// As a one-shot migration, if the legacy `workspace-settings.json` (no
/// `.template` suffix) exists in the project dir and the new path doesn't,
/// the legacy file is renamed in place — see [`migrate_workspace_settings_template`].
pub fn workspace_settings_template_path(project: &Project) -> Result<PathBuf> {
    let resolved = <Project as ProjectPaths>::workspace_settings_template_path(project)?;
    // Legacy-file migration only makes sense when we're pointing at the
    // per-project directory: if `workspace_settings_template` overrides
    // the path entirely, the caller owns the file.
    if project.workspace_settings_template.is_none() {
        if let Some(parent) = resolved.parent() {
            migrate_workspace_settings_template(parent);
        }
    }
    Ok(resolved)
}

/// One-shot rename of a legacy `workspace-settings.json` to the new
/// `.json.template` name, plus the older `worker-settings.json[.template]`
/// path that pre-dates the worker→workspace rename. Idempotent: skips
/// when the new file already exists or the legacy file is missing.
/// Best-effort — any IO error is swallowed so a permissions hiccup
/// doesn't break workspace deploy; the caller will fall back to
/// [`DEFAULT_WORKSPACE_SETTINGS_TEMPLATE`] just like any other
/// missing-template case.
fn migrate_workspace_settings_template(project_dir: &Path) {
    let renamed = project_dir.join("workspace-settings.json.template");
    if renamed.exists() {
        return;
    }
    // Try each legacy name in turn, newest first. First hit wins.
    for legacy_name in [
        "workspace-settings.json",
        "worker-settings.json.template",
        "worker-settings.json",
    ] {
        let legacy = project_dir.join(legacy_name);
        if legacy.exists() {
            let _ = fs::rename(&legacy, &renamed);
            return;
        }
    }
}

/// One-shot migration companion: write `workflows/statuses.yaml` if
/// missing. The file is the project-wide source of truth for status
/// identity (id, name, category, ordering); workflow YAMLs reference
/// ids declared here and add per-workflow owner/agent.
///
/// Idempotent and best-effort, same semantics as
/// [`scaffold_project_workflow`]. The workflow loader requires
/// `statuses.yaml` to be present whenever workflow files exist — this
/// helper is what `shelbi init` / `shelbi reload` call to satisfy that
/// contract for existing projects that pre-date the file.
fn migrate_default_statuses(project_dir: &Path) {
    let path = project_dir.join("workflows").join("statuses.yaml");
    if path.exists() {
        return;
    }
    let Ok(yaml) = shelbi_core::scaffold::default_statuses_yaml() else {
        return;
    };
    let _ = atomic_write(&path, yaml.as_bytes());
}

/// One-shot rename of a legacy `workflows/statuses.yml` to the canonical
/// `workflows/statuses.yaml`. Shelbi standardized every config file on the
/// `.yaml` extension; this converts a project written by a
/// pre-standardization binary in place, so the loader reads and writes
/// only `.yaml` afterward.
///
/// Safety: renames only when the legacy `.yml` exists **and** the
/// canonical `.yaml` does not — it never clobbers a `.yaml` a newer binary
/// already wrote, and `fs::rename` is atomic so user data is never dropped.
/// When both files are present the legacy `.yml` is left untouched and a
/// warning is logged so the user can reconcile by hand. Best-effort and
/// idempotent, mirroring [`migrate_default_statuses`]; runs before it in
/// [`load_project`] so a freshly renamed `.yaml` short-circuits the
/// default-materialization step.
fn migrate_statuses_extension(project_dir: &Path) {
    let workflows = project_dir.join("workflows");
    let legacy = workflows.join("statuses.yml");
    if !legacy.exists() {
        return;
    }
    let canonical = workflows.join("statuses.yaml");
    if canonical.exists() {
        tracing::warn!(
            "both {} and {} exist — leaving the legacy `.yml` in place; \
             shelbi reads `statuses.yaml`. Remove the stale `.yml` to silence this.",
            legacy.display(),
            canonical.display(),
        );
        return;
    }
    if let Err(e) = fs::rename(&legacy, &canonical) {
        tracing::warn!(
            "failed to migrate {} to {}: {e}",
            legacy.display(),
            canonical.display(),
        );
    }
}

/// Outcome of [`migrate_default_workflow_to_task`], so callers can report
/// exactly what the migration touched.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DefaultWorkflowMigration {
    /// The `task.yaml` / `subtask.yaml` files that were created because
    /// they were missing. Empty when the scaffold already existed.
    pub created_workflows: Vec<PathBuf>,
    /// `true` when the project's `default_workflow:` was rewritten to
    /// `task` (it was previously unset or the legacy `default`).
    pub default_workflow_set_to_task: bool,
}

/// One-time migration that brings a project created before the
/// `task`/`subtask` scaffold onto the new default shape:
///
/// 1. Materialize `workflows/task.yaml` and `workflows/subtask.yaml` when
///    absent (via [`scaffold_project_workflow`] — self-guarding per file,
///    so user edits and a half-scaffolded state are preserved).
/// 2. Point the project's `default_workflow:` at `task` when it is unset
///    or still the legacy `default`. A project that already declares some
///    other workflow (a deliberate user choice) is left untouched.
///
/// The migration **does not** rewrite user task frontmatter and **does
/// not** delete a `workflows/default.yaml` — existing tasks that carry
/// `workflow: default` keep resolving, either against a still-present
/// `default.yaml` or, once that file is gone, through the load-time alias
/// (`default` → `task`; see [`workflows::load_workflow`]). So nothing a
/// task still references is stranded.
///
/// Idempotent: a second run finds the scaffold present and
/// `default_workflow: task` already set, so it reports an empty outcome.
/// This is the explicit repair path `shelbi reload` runs; ordinary
/// project loads stay read-only with respect to the project YAML.
pub fn migrate_default_workflow_to_task(project: &str) -> Result<DefaultWorkflowMigration> {
    let created_workflows = scaffold_project_workflow(project)?;

    // Reload after scaffolding so `load_project`'s `default_workflow:`
    // validation resolves against the freshly written `task.yaml` (the
    // alias maps a lingering `default_workflow: default` onto it).
    let mut project_config = load_project(project)?;
    let should_set = matches!(
        project_config.default_workflow.as_deref(),
        None | Some(shelbi_core::DEFAULT_WORKFLOW_NAME)
    );
    let mut default_workflow_set_to_task = false;
    if should_set {
        project_config.default_workflow = Some(shelbi_core::TASK_WORKFLOW_NAME.to_string());
        save_project_config(&project_config)?;
        default_workflow_set_to_task = true;
    }

    Ok(DefaultWorkflowMigration {
        created_workflows,
        default_workflow_set_to_task,
    })
}

/// Persist a loaded [`Project`]'s config to the right on-disk location for
/// its [`ConfigMode`](shelbi_core::ConfigMode). Global projects round-trip
/// through the flat `~/.shelbi/projects/<name>.yaml` ([`save_project`]);
/// in-repo projects rewrite only the *shared* half at
/// `<repo>/.shelbi/project.yaml`, leaving the user-local half untouched.
/// `default_workflow` is a shared field ([`shelbi_core::SHARED_PROJECT_FIELDS`]),
/// so the shared write is the correct target for this migration.
fn save_project_config(project: &Project) -> Result<()> {
    if project.config_mode == Some(shelbi_core::ConfigMode::InRepo) {
        let shared_path = <Project as ProjectPaths>::config_root(project)?.join("project.yaml");
        return atomic_write(&shared_path, project.to_shared_yaml_string()?.as_bytes());
    }
    save_project(project)
}

/// The placeholder a user-authored workspace-settings template may still carry
/// to have shelbi stamp the project's permission mode into
/// `permissions.defaultMode`. The shipped default no longer uses it.
const WORKSPACE_PERMISSIONS_MODE_PLACEHOLDER: &str = "{{workspace_permissions_mode}}";

/// Render the workspace settings JSON for `project`: read the template file
/// resolved by [`workspace_settings_template_path`] (falling back to
/// [`DEFAULT_WORKSPACE_SETTINGS_TEMPLATE`] when the file is missing — a fresh
/// project that hasn't run `shelbi init --project` yet) and substitute
/// `{{workspace_permissions_mode}}` with `project.workspace_permissions_mode`.
///
/// The placeholder substitution is kept for backward compatibility with
/// user-authored templates that still reference it. The shipped default no
/// longer uses the placeholder: claude's permission mode is now passed on
/// the CLI by the workspace spawn path, which is authoritative and immune to
/// the settings.json races that motivated this change.
///
/// When `workspace_permissions_mode` is **unset** (`None`), shelbi must not
/// write a `defaultMode` the user never chose — doing so would override the
/// user's own `~/.claude/settings.json` `permissions.defaultMode`. So the
/// placeholder is not filled with a value; instead the `defaultMode` entry
/// carrying it is dropped from the rendered JSON (see
/// [`drop_placeholder_default_mode`]). A template that doesn't reference the
/// placeholder — including the shipped default — renders unchanged.
pub fn render_workspace_settings(project: &Project) -> Result<String> {
    let path = workspace_settings_template_path(project)?;
    let template = match read_to_string_at(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            DEFAULT_WORKSPACE_SETTINGS_TEMPLATE.to_string()
        }
        Err(e) => return Err(shelbi_core::Error::Io(e)),
    };
    Ok(apply_workspace_permissions_mode(
        &template,
        project.workspace_permissions_mode.as_deref(),
    ))
}

/// Whether a Claude `settings.json` body denies the edit tools: `Edit`,
/// `Write` or `NotebookEdit` in `permissions.deny`, bare or with a pattern
/// (`Edit(src/**)`). That is how an agent declares a no-edit posture (the
/// review agent's `settings.json`): Claude enforces it itself, and dispatch
/// carries it to runners that don't read the file
/// (`shelbi_agent::with_edits_denied`). An unparseable body denies nothing.
pub fn settings_deny_edits(settings_json: &str) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(settings_json) else {
        return false;
    };
    v.pointer("/permissions/deny")
        .and_then(|d| d.as_array())
        .is_some_and(|deny| {
            deny.iter().filter_map(|e| e.as_str()).any(|entry| {
                let tool = entry.split('(').next().unwrap_or(entry).trim();
                matches!(tool, "Edit" | "Write" | "NotebookEdit")
            })
        })
}

/// Substitute the `{{workspace_permissions_mode}}` placeholder in a
/// workspace-settings template. `Some(mode)` fills it verbatim; `None` (the
/// user configured no ceiling) drops the `defaultMode` entry entirely so no
/// value the user never chose is written and claude falls back to the user's
/// own `permissions.defaultMode` (see [`drop_placeholder_default_mode`]).
///
/// Public so both settings sources that carry the placeholder route through the
/// same logic: the project-wide template ([`render_workspace_settings`]) and a
/// per-agent `settings.json` substituted at deploy time.
pub fn apply_workspace_permissions_mode(template: &str, mode: Option<&str>) -> String {
    match mode {
        Some(mode) => template.replace(WORKSPACE_PERMISSIONS_MODE_PLACEHOLDER, mode),
        None => drop_placeholder_default_mode(template),
    }
}

/// Render a workspace-settings template for the **unset** permission mode:
/// remove any `permissions.defaultMode` whose value is the
/// `{{workspace_permissions_mode}}` placeholder so no `defaultMode` the user
/// never chose is written, letting claude fall back to the user's own
/// `permissions.defaultMode`.
///
/// A template that doesn't reference the placeholder is returned verbatim (the
/// common case — the shipped default and any template that hard-codes its own
/// mode). When the placeholder is present the template is parsed as JSON, the
/// `defaultMode` key is dropped (and an emptied `permissions` object with it),
/// and the result is re-serialized. If the template can't be parsed as JSON
/// (a hand-authored template with comments, say), the placeholder is replaced
/// with `default` as a last-resort fallback — claude's baseline, the closest
/// non-panicking behavior when the structured drop isn't possible.
fn drop_placeholder_default_mode(template: &str) -> String {
    if !template.contains(WORKSPACE_PERMISSIONS_MODE_PLACEHOLDER) {
        return template.to_string();
    }
    let Ok(mut value) = serde_json::from_str::<serde_json::Value>(template) else {
        return template.replace(WORKSPACE_PERMISSIONS_MODE_PLACEHOLDER, "default");
    };
    if let Some(permissions) = value.get_mut("permissions").and_then(|p| p.as_object_mut()) {
        let is_placeholder = permissions
            .get("defaultMode")
            .and_then(|m| m.as_str())
            .map(|m| m.contains(WORKSPACE_PERMISSIONS_MODE_PLACEHOLDER))
            .unwrap_or(false);
        if is_placeholder {
            permissions.remove("defaultMode");
        }
        if permissions.is_empty() {
            value.as_object_mut().map(|o| o.remove("permissions"));
        }
    }
    serde_json::to_string_pretty(&value)
        .unwrap_or_else(|_| template.replace(WORKSPACE_PERMISSIONS_MODE_PLACEHOLDER, "default"))
}

/// Outcome of [`self_heal_workspace_settings_template`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceSettingsTemplateOutcome {
    /// Project YAML points at a custom `workspace_settings_template` path —
    /// the shipped default is not in play, so the user owns that file
    /// and self-heal stays out of the way.
    SkippedOverride,
    /// Template was missing; the bundled default has been written.
    Created,
    /// On-disk template byte-matches the bundled default. Nothing changed.
    Unchanged,
    /// On-disk template diverged from the bundled default and has been
    /// overwritten. `had_legacy_placeholder` is set when the prior
    /// contents carried a `{{worker_*}}` placeholder — the broken state
    /// left by binaries from before the agents-workspaces rename, which
    /// would render an invalid `defaultMode` into `.claude/settings.json`
    /// and put claude into plan mode.
    Overwritten { had_legacy_placeholder: bool },
}

/// `shelbi reload`'s self-heal pass for the workspace-settings template.
/// The shipped default is a fixed asset the binary owns — claude's
/// permission mode is set via `--permission-mode` on the CLI, not via
/// the JSON, so there's no per-project knob the template needs to carry
/// and no reason for users to hand-edit the file at the default path.
/// When a stale template is found (notably the pre-rename
/// `{{worker_permissions_mode}}` placeholder that leaks through the
/// substituter and breaks claude's settings.json), we overwrite with
/// the shipped default.
///
/// Users who deliberately want a custom template can point
/// [`Project::workspace_settings_template`] at their own file — in that
/// case we return [`WorkspaceSettingsTemplateOutcome::SkippedOverride`]
/// without touching disk.
pub fn self_heal_workspace_settings_template(
    project: &Project,
) -> Result<WorkspaceSettingsTemplateOutcome> {
    if project.workspace_settings_template.is_some() {
        return Ok(WorkspaceSettingsTemplateOutcome::SkippedOverride);
    }
    let path = workspace_settings_template_path(project)?;
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    match read_to_string_at(&path) {
        Ok(s) if s == DEFAULT_WORKSPACE_SETTINGS_TEMPLATE => {
            Ok(WorkspaceSettingsTemplateOutcome::Unchanged)
        }
        Ok(s) => {
            let had_legacy_placeholder = s.contains("{{worker_");
            atomic_write(&path, DEFAULT_WORKSPACE_SETTINGS_TEMPLATE.as_bytes())?;
            Ok(WorkspaceSettingsTemplateOutcome::Overwritten {
                had_legacy_placeholder,
            })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            atomic_write(&path, DEFAULT_WORKSPACE_SETTINGS_TEMPLATE.as_bytes())?;
            Ok(WorkspaceSettingsTemplateOutcome::Created)
        }
        Err(e) => Err(shelbi_core::Error::Io(e)),
    }
}

pub fn agents_dir(project: &str) -> Result<PathBuf> {
    // Config path — mode-aware. In-repo projects resolve to
    // `<repo>/.shelbi/agents/`; global projects to
    // `~/.shelbi/projects/<name>/agents/`.
    Ok(config_project_dir(project)?.join("agents"))
}

pub fn tasks_dir(project: &str) -> Result<PathBuf> {
    Ok(project_dir(project)?.join("tasks"))
}

/// Path to a project's default workflow YAML (`<workflows_dir>/default.yaml`).
pub fn default_workflow_path(project: &str) -> Result<PathBuf> {
    Ok(workflows_dir(project)?.join("default.yaml"))
}

/// Ensure a directory exists.
pub fn ensure_dir(p: &Path) -> Result<()> {
    fs::create_dir_all(p).map_err(|e| shelbi_core::Error::Io(annotate_io_error(p, e)))?;
    Ok(())
}

/// Stamp `path` into an io error's message while preserving its
/// [`std::io::ErrorKind`], so `kind() == NotFound` matchers keep working
/// but the error no longer surfaces as the undiagnosable bare
/// `io: No such file or directory (os error 2)` with no hint of *which*
/// file was involved (the CLI-transition ENOENT bug).
pub(crate) fn annotate_io_error(path: &Path, e: std::io::Error) -> std::io::Error {
    std::io::Error::new(e.kind(), format!("{}: {e}", path.display()))
}

/// [`fs::read_to_string`] that names the failing path in the error.
/// Every read on the task-transition path must go through here (or
/// otherwise annotate) so a transient ENOENT is diagnosable in the field.
pub(crate) fn read_to_string_at(path: &Path) -> std::io::Result<String> {
    fs::read_to_string(path).map_err(|e| annotate_io_error(path, e))
}

// ---------------------------------------------------------------------------
// Advisory file locking

/// RAII guard for an exclusive advisory `flock` on a lock file. The lock
/// is released when the guard drops (closing the descriptor releases the
/// flock), so holding a guard across a read-modify-write serializes that
/// whole sequence against every other process — and every other thread of
/// this process — that locks the same path.
#[must_use = "the lock is released as soon as the guard is dropped"]
#[derive(Debug)]
pub(crate) struct FileLockGuard {
    _file: fs::File,
}

/// Block until an exclusive advisory lock on `lock_path` is acquired. The
/// lock file is created (empty) when missing; it carries no data — its only
/// job is to be a stable inode for `flock`. Each caller opens its own
/// descriptor, so two threads of one process exclude each other just like
/// two processes do.
/// Open (creating if missing) the lock file backing a `flock`. The file
/// carries no data; its only job is to be a stable inode. Each caller opens
/// its own descriptor, so two threads of one process exclude each other just
/// like two processes do.
fn open_lock_file(lock_path: &Path) -> Result<fs::File> {
    if let Some(parent) = lock_path.parent() {
        ensure_dir(parent)?;
    }
    fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)
        .map_err(|e| shelbi_core::Error::Io(annotate_io_error(lock_path, e)))
}

pub(crate) fn acquire_file_lock(lock_path: &Path) -> Result<FileLockGuard> {
    let file = open_lock_file(lock_path)?;
    loop {
        match platform::lock_file(&file, LockKind::Exclusive) {
            Ok(()) => break,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => return Err(shelbi_core::Error::Io(err)),
        }
    }
    Ok(FileLockGuard { _file: file })
}

/// Poll interval between non-blocking `flock` attempts in
/// [`acquire_file_lock_deadline`]. Small enough that an elapsed deadline or a
/// delivered termination signal is honored promptly, large enough not to spin
/// the CPU while a slow reader holds the lock.
const FILE_LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(20);

/// Acquire an exclusive advisory lock, honoring a `deadline` and a
/// `cancelled` predicate instead of blocking indefinitely like
/// [`acquire_file_lock`].
///
/// Returns `Ok(Some(guard))` on success, or `Ok(None)` if `deadline` passed or
/// `cancelled()` returned true before the lock could be taken. Unlike the
/// blocking primitive — whose `flock(LOCK_EX)` can only be broken by SIGKILL,
/// and whose `EINTR` retry loop swallows a delivered SIGTERM — this loops on
/// `LOCK_EX | LOCK_NB` and re-checks the deadline and cancel flag between
/// attempts. That is what lets the consuming event drain meet its
/// `--max-lifetime` and react to SIGTERM even while the hub-global
/// `events.log.lock` is held by a slow reader.
pub(crate) fn acquire_file_lock_deadline(
    lock_path: &Path,
    deadline: Option<Instant>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<FileLockGuard>> {
    let file = open_lock_file(lock_path)?;
    loop {
        if cancelled() {
            return Ok(None);
        }
        if let Some(deadline) = deadline {
            if Instant::now() >= deadline {
                return Ok(None);
            }
        }
        match platform::try_lock_file(&file, LockKind::Exclusive) {
            Ok(true) => break,
            // Held by another descriptor — wait a beat, then re-check.
            Ok(false) => {}
            // A signal interrupted the syscall. Deliberately do NOT
            // silently re-issue: fall through to the cancel/deadline
            // re-check so a delivered SIGTERM ends the wait.
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => return Err(shelbi_core::Error::Io(err)),
        }
        // Never overshoot the deadline by a full interval.
        let nap = match deadline {
            Some(deadline) => {
                FILE_LOCK_RETRY_INTERVAL.min(deadline.saturating_duration_since(Instant::now()))
            }
            None => FILE_LOCK_RETRY_INTERVAL,
        };
        if !nap.is_zero() {
            std::thread::sleep(nap);
        }
    }
    Ok(Some(FileLockGuard { _file: file }))
}

/// Acquire a *shared* (reader) advisory lock on `lock_path`, blocking until it
/// is held. Any number of shared holders coexist, but a shared lock excludes
/// an exclusive one — so a reader that holds this blocks a would-be exclusive
/// writer. Used by Zen probe builds, which may run concurrently into one shared
/// cargo target while excluding the exclusive cap-cleanup that would clear it.
pub(crate) fn acquire_file_lock_shared(lock_path: &Path) -> Result<FileLockGuard> {
    let file = open_lock_file(lock_path)?;
    loop {
        match platform::lock_file(&file, LockKind::Shared) {
            Ok(()) => break,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => return Err(shelbi_core::Error::Io(err)),
        }
    }
    Ok(FileLockGuard { _file: file })
}

/// Try to take an *exclusive* advisory lock on `lock_path` without blocking.
///
/// Returns `Ok(Some(guard))` when no other descriptor — shared or exclusive —
/// holds the lock, and `Ok(None)` when one does (so the caller can skip rather
/// than wait). This is the writer side of the reader/writer pair with
/// [`acquire_file_lock_shared`]: the Zen cap-cleanup takes it to prove no probe
/// is building into the shared target before it clears the target.
pub(crate) fn try_acquire_file_lock_exclusive(
    lock_path: &Path,
) -> Result<Option<FileLockGuard>> {
    let file = open_lock_file(lock_path)?;
    loop {
        match platform::try_lock_file(&file, LockKind::Exclusive) {
            Ok(true) => break,
            // Held by another descriptor — report "in use" to the caller.
            Ok(false) => return Ok(None),
            // A signal interrupted the non-blocking syscall; just retry it.
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => return Err(shelbi_core::Error::Io(err)),
        }
    }
    Ok(Some(FileLockGuard { _file: file }))
}

/// Public RAII handle for the per-workspace dispatch lock. Wraps a
/// [`FileLockGuard`] so callers outside this crate can serialize the
/// sync-worktree + spawn sequence without gaining access to the internal
/// lock primitive. Released when dropped.
#[must_use = "the workspace lock is released as soon as the guard is dropped"]
pub struct WorkspaceLock(#[allow(dead_code)] FileLockGuard);

/// Block until the exclusive per-workspace dispatch lock is held.
///
/// Two concurrent `task start`s targeting the same workspace would
/// otherwise interleave their sync-worktree / checkout / pane-recreate
/// steps and leave the pane running one branch while the worktree sits on
/// another. Holding this guard across the whole dispatch serializes them:
/// the second start blocks here until the first finishes and drops it.
/// The lock file is a sibling of the project's other locks under
/// `<project_dir>/`.
pub fn lock_workspace(project: &str, workspace: &str) -> Result<WorkspaceLock> {
    Ok(WorkspaceLock(acquire_file_lock(&workspace_lock_path(project, workspace)?)?))
}

/// [`lock_workspace`] without the wait: `None` while a dispatch, or anything
/// else that takes it, holds the lock.
pub fn try_lock_workspace(project: &str, workspace: &str) -> Result<Option<WorkspaceLock>> {
    Ok(try_acquire_file_lock_exclusive(&workspace_lock_path(project, workspace)?)?.map(WorkspaceLock))
}

fn workspace_lock_path(project: &str, workspace: &str) -> Result<PathBuf> {
    // `validate_project_name` runs inside `project_dir`; the workspace name
    // comes from trusted project config, but keep the lock file name flat by
    // rejecting a name that would introduce a path separator.
    if workspace.contains('/') || workspace.contains('\\') || workspace.is_empty() {
        return Err(shelbi_core::Error::Other(format!(
            "invalid workspace name for lock: {workspace:?}"
        )));
    }
    Ok(project_dir(project)?.join(format!("workspace-{workspace}.lock")))
}

/// Public RAII handle for the project-scoped review-load lock. Released when
/// dropped.
#[must_use = "the review-load lock is released as soon as the guard is dropped"]
pub struct ReviewLoadLock(#[allow(dead_code)] FileLockGuard);

/// Block until the exclusive project-scoped review-load lock is held.
///
/// Serializes the "pick a free review slot and claim it for a queued task"
/// critical section across every party that loads onto a review slot: the
/// daemon's auto-loader and any manual sidebar / palette load. Without it, two
/// concurrent evaluations (a poller tick and a human pressing Enter) could each
/// read the same slot as free and both persist an assignment onto it — loading
/// two tasks onto one slot, or the same task onto two. One project-wide lock
/// (rather than a per-workspace one) is what makes the multi-slot slot-selection
/// step atomic. The lock file is a sibling of the project's other locks under
/// `<project_dir>/`.
pub fn lock_review_load(project: &str) -> Result<ReviewLoadLock> {
    let path = project_dir(project)?.join("review-load.lock");
    Ok(ReviewLoadLock(acquire_file_lock(&path)?))
}

/// Public RAII handle for the lock on one task's stored diff review state.
#[must_use = "the lock is released as soon as the guard is dropped"]
pub struct DiffStateLock(#[allow(dead_code)] FileLockGuard);

/// Block until the lock at `path` is held: the read-modify-write of a task's
/// comments and viewed marks (`shelbi_app::diff::store`), across every client
/// and the agents replying from the CLI.
pub fn lock_diff_state(path: &Path) -> Result<DiffStateLock> {
    Ok(DiffStateLock(acquire_file_lock(path)?))
}

/// Public RAII handle for the per-project Git worktree/ref lock.
///
/// This lock coordinates named-branch checkout with ref rewrites across all
/// of a project's workspace slots. It is intentionally project-wide: two
/// machine aliases may identify the same repository, while briefly
/// serializing distinct repositories is safe.
#[must_use = "the Git worktree lock is released as soon as the guard is dropped"]
pub struct GitWorktreeLock(#[allow(dead_code)] FileLockGuard);

/// Block until the project's Git worktree/ref lock is held.
///
/// Callers that also need a [`WorkspaceLock`] must acquire that workspace
/// lock first and this lock second. No code may acquire a workspace lock while
/// holding this guard. Keeping that order prevents two dispatch/probe paths
/// from deadlocking while still making a named checkout atomic with a Zen
/// probe's worktree scan and compare-and-swap ref update.
pub fn lock_git_worktrees(project: &str) -> Result<GitWorktreeLock> {
    let path = project_dir(project)?.join("git-worktrees.lock");
    Ok(GitWorktreeLock(acquire_file_lock(&path)?))
}

/// Public RAII handle for the per-project pool-config lock. Released when
/// dropped.
#[must_use = "the pool-config lock is released as soon as the guard is dropped"]
pub struct PoolConfigLock(#[allow(dead_code)] FileLockGuard);

/// Block until the exclusive per-project pool-config lock is held.
///
/// Serializes the machine/workspace lifecycle operations
/// (`shelbi_orchestrator::pool_admin`): each one reads the pool, checks it
/// against the live state, provisions, and writes the config back, and two of
/// them interleaving (a CLI `workspace add` and a desktop edit) could each
/// pass validation against the same pool. Take it before any
/// [`WorkspaceLock`] and the [`GitWorktreeLock`]; nothing takes it while
/// holding either. [`pool_config::PoolConfig::save`] doesn't take it (an
/// `flock` isn't reentrant across descriptors); it re-reads the file
/// instead, which also catches hand edits.
pub fn lock_pool_config(project: &str) -> Result<PoolConfigLock> {
    let path = project_dir(project)?.join("pool-config.lock");
    Ok(PoolConfigLock(acquire_file_lock(&path)?))
}

/// Public RAII handle for the per-project dashboard-bootstrap lock. Wraps a
/// [`FileLockGuard`] so `shelbi-orchestrator` can serialize `ensure_dashboard`
/// without reaching the internal lock primitive. Released when dropped.
#[must_use = "the dashboard lock is released as soon as the guard is dropped"]
pub struct DashboardLock(#[allow(dead_code)] FileLockGuard);

/// Block until the exclusive per-project dashboard-bootstrap lock is held.
///
/// `ensure_dashboard` is a check-then-act sequence (count the dashboard's
/// panes, then split if there are fewer than two). Two callers racing it —
/// the `shelbi orchestrate` CLI and the TUI launcher firing at once, say —
/// would each observe a single-pane window and each perform the split,
/// producing a double-split or an orphaned orchestrator pane. Holding this
/// guard across the whole bootstrap serializes them: the loser blocks here
/// until the winner finishes and drops it, then finds the layout already
/// present and heals rather than re-creates. The lock file is a sibling of
/// the project's other locks under `<project_dir>/`.
pub fn lock_dashboard(project: &str) -> Result<DashboardLock> {
    let path = project_dir(project)?.join("dashboard.lock");
    Ok(DashboardLock(acquire_file_lock(&path)?))
}

/// Public RAII handle for the global project-registration scaffold lock.
/// Released when dropped.
#[must_use = "the project scaffold lock is released as soon as the guard is dropped"]
pub struct ProjectScaffoldLock(#[allow(dead_code)] FileLockGuard);

/// Block until the exclusive project-registration scaffold lock is held.
///
/// Creating a project spans several files, while the flat or split project
/// registration is its discoverable commit point. Every fresh-init and
/// pick-up path holds this global guard from its collision check through that
/// commit point. This prevents a losing scaffold from seeding onboarding into
/// a registration concurrently claimed by another path, and also makes the
/// machine-wide "first project" decision deterministic.
pub fn lock_project_scaffold() -> Result<ProjectScaffoldLock> {
    let path = projects_dir()?.join("scaffold.lock");
    Ok(ProjectScaffoldLock(acquire_file_lock(&path)?))
}

/// Public RAII handle for the per-host SSH ControlMaster creation lock.
/// Released when dropped.
#[must_use = "the ssh-master lock is released as soon as the guard is dropped"]
pub struct SshMasterLock(#[allow(dead_code)] FileLockGuard);

/// Block until the exclusive per-host SSH ControlMaster lock is held.
///
/// The hub daemon, TUI, and CLI all open `ControlMaster=auto` against the same
/// `%C` `ControlPath` for a given remote host. Left uncoordinated, one process
/// can drop-and-reopen (or the startup prune can sweep) the master while another
/// has an in-flight command multiplexed over it — surfacing as the
/// `read from master failed: Broken pipe` / `Control socket connect(...): No
/// such file` failures this lock prevents. Holding this guard across a
/// master (re)creation serializes it against every other process — and thread —
/// that touches the same host's master.
///
/// The lock file lives under `$SHELBI_HOME/ssh/` (a sibling of the sockets
/// themselves) so it travels with them; it is a regular file, so the socket-only
/// startup prune never touches it. `host` is sanitized to a flat filename token
/// — two distinct hosts that sanitize alike merely serialize with each other,
/// which is harmless.
pub fn lock_ssh_master(host: &str) -> Result<SshMasterLock> {
    let token: String = host
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let path = shelbi_home()?.join("ssh").join(format!("master-{token}.lock"));
    Ok(SshMasterLock(acquire_file_lock(&path)?))
}

/// Public RAII handle for a Zen shared-cargo-target lock. Released when
/// dropped. Carries no behavior beyond holding the `flock`.
#[must_use = "the zen-target lock is released as soon as the guard is dropped"]
pub struct ZenTargetLock(#[allow(dead_code)] FileLockGuard);

/// Local lock-file path coordinating access to a shared Zen cargo target.
///
/// `key` identifies the logical target (the orchestrator passes a
/// host-plus-path string). The lock lives under `$SHELBI_HOME/locks/`, *not*
/// inside the target it guards — the cap-cleanup clears the target wholesale,
/// which would otherwise delete the lock inode out from under a holder. Every
/// Zen probe process runs on the hub, so a local `flock` serializes them even
/// when the target itself is on a remote machine.
fn zen_target_lock_path(key: &str) -> Result<PathBuf> {
    // Hash the key to a flat, bounded filename: a target path can be long and
    // carry separators, and two distinct keys hashing alike merely serialize
    // with each other, which is harmless for an advisory lock.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325; // FNV-1a offset basis
    for b in key.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    Ok(shelbi_home()?
        .join("locks")
        .join(format!("zen-target-{hash:016x}.lock")))
}

/// Take a *shared* lock on a Zen shared-cargo-target, blocking until held.
///
/// Held by a probe for the duration of its build so that any number of probes
/// can build into the one shared target concurrently while excluding the
/// exclusive cap-cleanup ([`try_lock_zen_target_cleanup`]) that would clear it
/// mid-build.
pub fn lock_zen_target_build(key: &str) -> Result<ZenTargetLock> {
    let path = zen_target_lock_path(key)?;
    Ok(ZenTargetLock(acquire_file_lock_shared(&path)?))
}

/// Try to take the *exclusive* cap-cleanup lock on a Zen shared-cargo-target
/// without blocking.
///
/// Returns `Ok(Some(guard))` only when no probe build holds the shared lock, so
/// the caller may safely clear the target; `Ok(None)` when a build holds it, so
/// the caller skips the cleanup this time.
pub fn try_lock_zen_target_cleanup(key: &str) -> Result<Option<ZenTargetLock>> {
    let path = zen_target_lock_path(key)?;
    Ok(try_acquire_file_lock_exclusive(&path)?.map(ZenTargetLock))
}

/// Sibling lock-file path for `path` (`state.json` → `state.json.lock`).
/// The suffix is appended to the full file name — never `with_extension`,
/// which would collide `a.json` and `a.yaml` onto the same lock.
pub(crate) fn sibling_lock_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".lock");
    path.with_file_name(name)
}

// ---------------------------------------------------------------------------
// Project / Session YAML

/// Load a project's config, mode-aware.
///
/// * **Global mode** (the pre-split layout): a single flat YAML at
///   `~/.shelbi/projects/<name>.yaml`. Loaded directly.
/// * **In-repo mode** (post `migrate-to-in-repo`): the global YAML is
///   gone, so we fall back to the two-file split —
///   `~/.shelbi/projects/<name>/local.yaml` (the per-user half, which
///   carries `repo:`) plus `<repo>/.shelbi/project.yaml` (the committed
///   shared half) — merged via [`Project::from_split_yaml_str`]. This is
///   the loader half of the in-repo chain: the migration writes both
///   halves and retires the global YAML, so every runtime caller reaches
///   the migrated config through here without a mode flag.
pub fn load_project(project: &str) -> Result<Project> {
    let global_path = projects_dir()?.join(format!("{project}.yaml"));
    // The in-repo split is authoritative: once
    // `~/.shelbi/projects/<name>/local.yaml` exists, the committed shared half
    // plus that local half ARE the project's config. A stale flat
    // `<name>.yaml` left behind (a pre-migration global registration, a hand
    // copy) must never shadow it — `local.yaml`-present ⟺ in-repo mode. Only
    // when there is no split do we read the flat global file.
    let split_present = projects_dir()?.join(project).join("local.yaml").is_file();
    let mut p = if split_present {
        load_project_split(project)?
    } else {
        match read_to_string_at(&global_path) {
            Ok(text) => {
                warn_legacy_workers_key(project, &text);
                warn_project_name_is_now_a_label(project, &text);
                Project::from_yaml_str(&text)?
            }
            // No global YAML and no split — a genuinely missing project.
            // `load_project_split` produces the both-paths-named error.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => load_project_split(project)?,
            Err(e) => return Err(shelbi_core::Error::Io(e)),
        }
    };
    // The project **id** is the config file's basename (`shelbi.yaml` → `shelbi`),
    // not any YAML key — the on-disk `name:` is now a free-form display label.
    // Stamp the id from the filename stem the loader was handed (for the split
    // in-repo layout it is the local registry dir name), so every downstream
    // consumer reading `p.name` gets the machine id.
    p.name = project.to_string();
    // Defense-in-depth: the id is interpolated into shell command strings
    // (tmux pane loops, `--project` args) all over the orchestrator, and
    // dashboard setup derives an agent id from it. Onboarding normalizes the
    // filename into a kebab/snake slug, but a file scaffolded by a
    // pre-normalization shelbi, or hand-renamed, could carry an
    // uppercase/space/metacharacter stem. Reject it here — the single load
    // chokepoint every dashboard/orchestrator path funnels through — so such
    // an id can never reach a shell or `validate_agent_id` deep in
    // `ensure_dashboard`, and the user gets an actionable rename hint instead
    // of the bare invalid-agent-id crash.
    validate_loaded_project_name(project)?;
    p.validate_workspaces()?;
    let repo = p.repo.clone();
    p.detect_shapes(repo);
    // Best-effort, on first load: rename a legacy `workflows/statuses.yml`
    // to the canonical `.yaml`, then drop workflows/statuses.yaml into the
    // project directory. Idempotent — see migrate_statuses_extension /
    // migrate_default_statuses. `workflows/default.yaml` is materialized only
    // by explicit init/reload paths so a project can intentionally remove it
    // after switching `default_workflow:` to another workflow.
    // Materialize the workflow/statuses defaults under the project's
    // *config* root — `<repo>/.shelbi/` for in-repo projects, the global
    // per-project dir otherwise — so an in-repo project's committed config
    // picks them up rather than stranding them in the global state dir.
    if let Ok(dir) = <Project as ProjectPaths>::config_root(&p) {
        migrate_statuses_extension(&dir);
        migrate_default_statuses(&dir);
    }
    if let Some(name) = &p.default_workflow {
        workflows::load_workflow(project, name).map_err(|e| {
            shelbi_core::Error::InvalidWorkflow(format!(
                "project `{}` declares default_workflow: `{name}`, but that workflow could not be loaded: {e}",
                p.name
            ))
        })?;
    }
    Ok(p)
}

/// A project's issue-tracker connection, read without loading its
/// workflows or running [`load_project`]'s migrations. For the tracker paths
/// that must work while the default workflow fails to load: a status sync is
/// how a workflow naming a status the Linear team lacks gets repaired.
pub fn load_project_tracker(project: &str) -> Result<shelbi_core::IssueTrackerConfig> {
    Ok(load_project_bare(project)?.issue_tracker)
}

/// Load a project's config *without* running the one-shot migrations that
/// [`load_project`] performs. This is the loader [`config_project_dir`]
/// uses to learn a project's [`ConfigMode`](shelbi_core::ConfigMode): the
/// config-path helpers must resolve a mode without the heavier IO and
/// re-entrancy that the full [`load_project`] (which itself calls
/// [`config_project_dir`] via the migration materialize) would introduce.
///
/// Resolution mirrors [`load_project`]: the flat global YAML first, falling
/// back to the two-file in-repo split. Both branches are read-only.
fn load_project_bare(project: &str) -> Result<Project> {
    let global_path = projects_dir()?.join(format!("{project}.yaml"));
    // Same precedence as [`load_project`]: a present `local.yaml` (the in-repo
    // split) wins over any stale flat `<name>.yaml`, so config-path resolution
    // learns the real mode instead of a shadowing global registration.
    let split_present = projects_dir()?.join(project).join("local.yaml").is_file();
    let mut p = if split_present {
        load_project_split(project)?
    } else {
        match read_to_string_at(&global_path) {
            Ok(text) => Project::from_yaml_str(&text)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => load_project_split(project)?,
            Err(e) => return Err(shelbi_core::Error::Io(e)),
        }
    };
    // The id is the filename stem — see [`load_project`].
    p.name = project.to_string();
    validate_loaded_project_name(project)?;
    Ok(p)
}

/// Guard a project's **id** — the config file's basename stem — at the
/// storage chokepoint.
///
/// Every dashboard/orchestrator entry point loads the project through
/// [`load_project`] before deriving agent ids and tmux session names from the
/// id, so this is the single place an un-normalized filename stem can be
/// stopped before it reaches [`shelbi_core::validate_agent_id`] deep in
/// `ensure_dashboard` — where it would otherwise surface as the bare, cryptic
/// `invalid agent id` error (the capitalized-directory launch crash).
///
/// A valid stem passes straight through. An invalid one becomes an actionable
/// error naming the offending file and, when the stem can be slugified, the
/// normalized id to rename the file to. The id now lives in the filename, so
/// the fix is always to **rename the file** (never to edit a field).
/// Onboarding normalizes filenames into this charset up front (see
/// [`shelbi_core::normalize_project_name`]), so this only ever fires for a
/// file scaffolded by a pre-normalization shelbi or hand-renamed.
fn validate_loaded_project_name(stem: &str) -> Result<()> {
    if shelbi_core::validate_agent_id(stem).is_ok() {
        return Ok(());
    }
    let rename_hint = match shelbi_core::normalize_project_name(stem) {
        Ok(suggestion) => format!(
            "rename the file to `{suggestion}.yaml`: move ~/.shelbi/projects/{stem}.yaml to \
             ~/.shelbi/projects/{suggestion}.yaml (the id comes from the filename now — the \
             `name:` key inside is a free-form display label)"
        ),
        Err(_) => "rename the file to a valid id — lowercase ASCII letters, digits, `-`, and \
                   `_`, starting with a letter or digit (e.g. `my-app.yaml`)"
            .to_string(),
    };
    Err(shelbi_core::Error::Other(format!(
        "project config ~/.shelbi/projects/{stem}.yaml has an invalid id `{stem}` (the id is the \
         filename stem; only lowercase ASCII letters, digits, `-`, and `_` are allowed, starting \
         with a letter or digit). Dashboard setup derives an agent id from it and can't launch \
         as-is — {rename_hint}."
    )))
}

/// One-time-per-process advisory when a global project YAML's `name:` key is
/// no longer the id. The id is now the filename stem; `name:` is a free-form
/// display label. Two cases warrant a nudge:
///
/// * A legacy `display_name:` key is present — deprecated, now folded into
///   `name:` — so tell the user to migrate it (dropped next release).
/// * A `name:` value that *looks like an id* (passes the id charset) but
///   differs from the filename stem. That is almost certainly a pre-change
///   file where `name:` meant the id; the stem now wins, so warn that the
///   value is only a label. A free-form label (`My Project`) or a `name:`
///   equal to the stem (the universal legacy convention) is silent.
///
/// Best-effort: a YAML that doesn't parse as a mapping is left to the real
/// loader to reject, and no warning fires. Routed through `tracing::warn!`
/// (not `eprintln!`) for the same TUI-safety reason as
/// [`warn_legacy_workers_key`].
fn warn_project_name_is_now_a_label(stem: &str, yaml: &str) {
    use std::sync::Mutex;
    static WARNED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

    #[derive(serde::Deserialize)]
    struct Head {
        name: Option<String>,
        display_name: Option<String>,
    }
    let Ok(head) = yaml_serde::from_str::<Head>(yaml) else {
        return;
    };
    let has_display_name = head
        .display_name
        .as_deref()
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    let name_looks_like_stray_id = head
        .name
        .as_deref()
        .map(|n| n != stem && shelbi_core::validate_agent_id(n).is_ok())
        .unwrap_or(false);
    if !has_display_name && !name_looks_like_stray_id {
        return;
    }
    let mut guard = WARNED.lock().unwrap();
    let seen = guard.get_or_insert_with(HashSet::new);
    if !seen.insert(stem.to_string()) {
        return;
    }
    if has_display_name {
        tracing::warn!(
            project = stem,
            "shelbi: project `{stem}` uses the deprecated `display_name:` key; it now serves as \
             the display label — move its value to `name:` and delete `display_name:` \
             (the alias will be removed in a future release)"
        );
    } else {
        let name = head.name.as_deref().unwrap_or_default();
        tracing::warn!(
            project = stem,
            "shelbi: project `{stem}`'s `name: {name}` no longer sets the id — the id `{stem}` \
             comes from the filename now, and `name:` is a free-form display label. Rename the \
             file if you meant to change the id"
        );
    }
}

/// In-repo fallback for [`load_project`]: read
/// `~/.shelbi/projects/<name>/local.yaml`, recover `repo:` from it, open
/// `<repo>/.shelbi/project.yaml`, and merge the two halves. Mirrors the
/// resolution `migrate.rs` performs, so a migrated project loads
/// identically to how it was written.
///
/// A missing `local.yaml` means the project simply doesn't exist (neither
/// layout is present) — reported with both candidate paths so the error
/// is actionable. A present `local.yaml` whose shared half is missing is a
/// half-broken state we surface distinctly rather than as a bare
/// file-not-found.
fn load_project_split(project: &str) -> Result<Project> {
    let global_path = projects_dir()?.join(format!("{project}.yaml"));
    let local_path = project_dir(project)?.join("local.yaml");
    let local_text = match read_to_string_at(&local_path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(shelbi_core::Error::Other(format!(
                "project `{project}` not found — no {} and no {}",
                global_path.display(),
                local_path.display(),
            )));
        }
        Err(e) => return Err(shelbi_core::Error::Io(e)),
    };
    let repo = migrate::extract_repo_from_local_yaml(&local_text, &local_path)?;
    let shared_path = expand_tilde_str(&repo).join(".shelbi").join("project.yaml");
    let shared_text = match read_to_string_at(&shared_path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(shelbi_core::Error::Other(format!(
                "project `{project}` has a local.yaml at {} pointing at repo `{repo}`, \
                 but no shared config at {} — restore the repo's `.shelbi/project.yaml` \
                 (e.g. from git) to open it",
                local_path.display(),
                shared_path.display(),
            )));
        }
        Err(e) => return Err(shelbi_core::Error::Io(e)),
    };
    Project::from_split_yaml_str(&shared_text, &local_text)
}

/// One-time-per-process nag when a legacy `workers:` top-level key is
/// observed in a project YAML. Detection is line-prefix only — we scan for
/// an unindented `workers:` to avoid tripping on nested keys or substrings.
///
/// Routed through `tracing::warn!` (not `eprintln!`) so the TUI subcommands
/// — which init tracing with a file writer at `~/.shelbi/logs/tui.log` —
/// don't paint the warning straight onto the alt-screen pane the sidebar /
/// tasks / review TUIs are drawing on. CLI invocations from a real shell
/// keep the default stderr writer, so the warning still surfaces there.
fn warn_legacy_workers_key(project: &str, yaml: &str) {
    use std::sync::Mutex;
    static WARNED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

    let has_legacy = yaml.lines().any(|line| {
        let stripped = line.trim_end();
        stripped.starts_with("workers:")
            && (stripped.len() == "workers:".len()
                || stripped[("workers:".len())..]
                    .chars()
                    .next()
                    .map(|c| c.is_whitespace())
                    .unwrap_or(false))
    });
    if !has_legacy {
        return;
    }
    let mut guard = WARNED.lock().unwrap();
    let seen = guard.get_or_insert_with(HashSet::new);
    if seen.insert(project.to_string()) {
        tracing::warn!(
            project,
            "shelbi: project `{project}` uses the legacy `workers:` key; \
             rename it to `workspaces:` (the alias will be removed in a future release)"
        );
    }
}

pub fn save_project(p: &Project) -> Result<()> {
    ensure_dir(&projects_dir()?)?;
    let path = projects_dir()?.join(format!("{}.yaml", p.name));
    atomic_write(&path, yaml_serde::to_string(p)?.as_bytes())
}

pub fn load_session(name: &str) -> Result<Session> {
    let p = sessions_dir()?.join(format!("{name}.yaml"));
    let text = read_to_string_at(&p)?;
    Ok(yaml_serde::from_str(&text)?)
}

pub fn save_session(s: &Session) -> Result<()> {
    ensure_dir(&sessions_dir()?)?;
    let path = sessions_dir()?.join(format!("{}.yaml", s.name));
    atomic_write(&path, yaml_serde::to_string(s)?.as_bytes())
}

// ---------------------------------------------------------------------------
// Per-project runtime state (state.json)

/// Per-project runtime state persisted at
/// `~/.shelbi/projects/<project>/state.json`. Tracks Zen Mode toggles and
/// the timestamp of the most recent Zen-Mode auto-promote crash so the
/// orchestrator can keep the user from re-arming a flapping pipeline.
/// ## Forward-compatibility contract
///
/// The `extra` catch-all (Shelbi ContextStore
/// docs/planning:reviews/adversarial-2026-07/state-persistence.md F6) keeps an *older* binary
/// from destroying fields a *newer* binary wrote. Without it, every field
/// serde doesn't recognize is dropped on read, so any read-modify-write
/// mutator (`zen_heartbeat`, `set_workspace_filter`, …) run by an old
/// binary permanently deletes every field a newer schema added — the exact
/// mixed-version deployment `ZenModeState::deserialize_lenient` exists to
/// tolerate. `#[serde(flatten)]` routes unknown keys into `extra`, and they
/// serialize back out verbatim on the next write.
///
/// The contract is *field preservation, not field understanding*: an old
/// binary round-trips a new field untouched but never acts on it. Two
/// consequences of holding raw [`serde_json::Value`]s: `State` can no longer
/// derive `Eq` (JSON numbers are `f64`), only `PartialEq` — which is all the
/// `update_state` change-detection needs; and a new field's semantics must
/// stay back-compatible enough that a blind carry-through by an old binary
/// is safe (the same discipline `deserialize_lenient` already assumes).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    #[serde(default, deserialize_with = "ZenModeState::deserialize_lenient")]
    pub zen_mode: ZenModeState,
    /// Liveness heartbeat, *not* a crash time: the orchestrator pane
    /// wrapper refreshes this to "now" every 60s via `shelbi __zen-heartbeat`
    /// ([`zen_heartbeat`]) and clears it on graceful exit ([`zen_clear_crash`]).
    /// Only a timestamp that is *still recent at the next orchestrator start*
    /// is read as a crash signal ([`zen_check_crash_recovery`]). So watching
    /// this field advance roughly once a minute while an orchestrator pane is
    /// open is normal operation — it does not indicate that anything (a CLI
    /// transition, a Zen re-eval, …) crashed. The Rust field was formerly
    /// (mis)named `zen_last_crashed_at`, which led status renderers to print a
    /// live heartbeat as a `last crash` time. For the *actual* last-crash time,
    /// see [`State::orchestrator_last_crashed_at`].
    ///
    /// The on-disk key deliberately stays `zen_last_crashed_at` (via `rename`),
    /// **not** the Rust field name: `State` carries `#[serde(flatten)] extra`,
    /// so a mixed-version fleet (an old binary still running mid-upgrade, a
    /// downgrade, a remote hub) round-trips this key. If a new binary wrote a
    /// second key name, an old binary would preserve it in `extra` and keep
    /// writing the legacy one, leaving *both* keys in the file — which a
    /// `rename`+`alias` pair would then reject as a duplicate field, breaking
    /// every state read for the project. One stable key name avoids that.
    #[serde(
        rename = "zen_last_crashed_at",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub zen_orchestrator_alive_at: Option<DateTime<Utc>>,
    /// Filesystem pointer to the most recent orchestrator crash record
    /// ([`record_orchestrator_crash`]). Unlike [`zen_orchestrator_alive_at`] — a
    /// bare liveness heartbeat — this points at a persisted post-mortem
    /// carrying the exit code/signal, a tail of the dead pane's output, and
    /// whether a config self-heal ran that boot. Set the moment an
    /// unexpected orchestrator exit is captured; kept (not cleared on a clean
    /// start) as the last-known-crash pointer until the next crash overwrites
    /// it, so `shelbi status` / `shelbi zen status` can surface it for the
    /// next orchestrator instance and the user to diagnose from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_last_crash_record: Option<String>,
    /// Wall-clock time of the most recent captured orchestrator crash, set
    /// alongside [`orchestrator_last_crash_record`] by
    /// [`record_orchestrator_crash`]. This is a *real* crash time — unlike the
    /// [`zen_orchestrator_alive_at`] liveness heartbeat — so `shelbi status`
    /// and `shelbi zen status` can report `last crash` honestly. Kept (not
    /// cleared on a clean start) until the next crash overwrites it. For an
    /// install whose crash record predates this field, the displayed time
    /// falls back to the record's own filename stamp
    /// ([`orchestrator_crash_display_time`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_last_crashed_at: Option<DateTime<Utc>>,
    /// Persisted Kanban workspace filter — `None` means "All workspaces". The
    /// Tasks TUI restores this on each launch so the user's last view
    /// survives a respawn or project switch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_filter: Option<String>,
    /// Default-agent names whose `instructions.md` we've already
    /// observed to differ from the bundled template. `shelbi reload`'s
    /// self-heal path uses this to fire its "you've customized this
    /// agent's prompt" notice exactly once per divergence — re-aligning
    /// with the default clears the agent's entry so a future edit
    /// re-notifies.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub notified_diverged_agents: BTreeSet<String>,
    /// Provenance of each default agent's `instructions.md`: the content
    /// hash ([`agent_workspaces::content_hash`]) of the *bundled default
    /// that was last deployed to disk*, keyed by agent name. Recorded at
    /// materialize / self-heal time; consulted by the divergence
    /// classifier so a later `shelbi` upgrade — which changes the
    /// *compiled* default — doesn't misread an untouched agent as
    /// user-customized. An untouched file still matches its recorded
    /// deployed hash even though it no longer matches the newer compiled
    /// default (pristine-stale, auto-upgradable), while a genuine edit no
    /// longer matches the recorded hash (customized). Absent entry → no
    /// provenance yet (an agent materialized by a pre-provenance binary);
    /// the classifier falls back to a byte-compare against the current
    /// compiled default and backfills the entry the next time it observes
    /// the file matching that default.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub deployed_agent_defaults: BTreeMap<String, String>,
    /// Per-orchestrator-session latch for the legacy `CLAUDE.md`
    /// migration hint. Set the first time
    /// [`maybe_emit_claude_md_migration_hint`] sees a leftover
    /// `~/.shelbi/projects/<project>/CLAUDE.md` and emits its stderr
    /// hint, so subsequent workspace dispatches inside the same session
    /// don't re-fire it. Cleared at orchestrator startup via
    /// [`reset_claude_md_migration_hint`] so a fresh session re-checks
    /// the disk. v2 drops the file entirely; v1 keeps it as a one-shot
    /// guidepost.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub claude_md_migration_hinted: bool,
    /// One-shot latch armed while a new project's scaffold is published.
    /// The first orchestrator launch atomically claims it before injecting
    /// the contextual greeting; legacy projects default to `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub contextual_greeting_pending: bool,
    /// The project's orchestrator was set up through the Orchestrator view's
    /// onboarding (its Launch Orchestrator). One of the signals
    /// [`orchestrator_onboarded`] reads; an orchestrator that ran before
    /// this existed counts without it. Skipped when `false`, so an untouched
    /// `state.json` stays byte-identical.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub orchestrator_onboarded: bool,
    /// Explicit Kanban-column collapse overrides keyed by
    /// `"<workflow_name>:<status_id>"`. Only deviations from the
    /// auto-default are persisted — an empty / non-existent entry means
    /// the column is in `Auto` mode (empty columns render collapsed,
    /// non-empty render expanded). See
    /// [`shelbi_tui::kanban::ColumnExpansion`] for the in-memory model.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub kanban_column_overrides: BTreeMap<String, KanbanColumnOverride>,
    /// Whether the project is currently open. Set when the project is opened
    /// (`ensure_dashboard`) and cleared when it is quit, this is the single
    /// source of truth for "open" in Phase 3 of the remove-tmux effort
    /// (`docs/removing-tmux/phase3-daemon.md`): the on-demand daemon's idle
    /// exit and its per-project poller manager both key off the open set.
    /// Deliberately *not* derived from the orchestrator session existing, so
    /// supervision can restart a dead orchestrator in a project that is still
    /// open. Defaults to `false` and is skipped when `false`, so a closed
    /// project's `state.json` stays byte-identical to before this field
    /// existed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub open: bool,
    /// Per-workspace tmux → session-backend migration state for the Phase 6
    /// cutover (`rt-cutover-migration`), keyed by workspace name. A workspace is
    /// [`MigrationState::Pending`] until its legacy tmux session is proven gone,
    /// then [`MigrationState::Migrated`]; dispatch to a pending workspace is
    /// refused so the new backend never starts a second agent in a worktree a
    /// surviving tmux agent still holds. Empty (and omitted from the file) on
    /// the tmux runtime and for a freshly-migrated install, so an untouched
    /// `state.json` stays byte-identical to before this field existed. See
    /// [`crate::migration`]; `rt-cutover-delete` removes it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub workspace_migration: BTreeMap<String, MigrationState>,
    /// Remote machines whose last migration probe didn't answer
    /// (`cli-startup-speed`). The open doesn't wait on these in the foreground:
    /// they're probed in the background and dropped from the set once one
    /// answers. Omitted from the file when empty; `rt-cutover-delete` removes
    /// it with the rest of the migration state.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub migration_unreachable_machines: std::collections::BTreeSet<String>,
    /// Cards the user moved by hand from a ready status back to the backlog,
    /// keyed by task id, with when. The Zen scan leaves these alone until the
    /// user moves the card out of the backlog again. See
    /// [`record_zen_user_move`]. Omitted from the file when empty.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub zen_demotions: BTreeMap<String, DateTime<Utc>>,
    /// Forward-compat catch-all: any `state.json` key this binary doesn't
    /// recognize (a field a newer binary added) is captured here and written
    /// back verbatim, instead of being silently dropped on the next
    /// read-modify-write. See the struct-level forward-compatibility
    /// contract. Empty on the happy path — `#[serde(flatten)]` of an empty
    /// map contributes no keys, so a fresh `state.json` stays byte-identical
    /// to before this field existed.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Persisted form of an explicit user override on a Kanban column's
/// collapse state. Serialized as a lowercase string (`"collapsed"` /
/// `"expanded"`) so the on-disk shape stays human-readable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KanbanColumnOverride {
    Collapsed,
    Expanded,
}

/// Tri-state Zen Mode toggle persisted in `state.json::zen_mode`.
///
/// - [`ZenModeState::Off`] — orchestrator never auto-promotes; humans
///   review every merge.
/// - [`ZenModeState::Paused`] — no *new* auto-promotions, but tasks
///   already on the Zen track may still complete their merge.
/// - [`ZenModeState::On`] — orchestrator may run checks and auto-merge.
///
/// Serialized as a lowercase string (`"off"` / `"paused"` / `"on"`). The
/// custom `deserialize_lenient` adapter also accepts the legacy boolean
/// representation (`true`/`false`) so older `state.json` files keep
/// loading after the schema widens.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ZenModeState {
    #[default]
    Off,
    Paused,
    On,
}

impl ZenModeState {
    pub fn as_str(self) -> &'static str {
        match self {
            ZenModeState::Off => "off",
            ZenModeState::Paused => "paused",
            ZenModeState::On => "on",
        }
    }

    /// Accept the new lowercase-string form *or* the legacy boolean form
    /// (`true` → On, `false` → Off). The bool branch only matters for
    /// existing on-disk files written before the tri-state landed.
    fn deserialize_lenient<'de, D>(d: D) -> std::result::Result<ZenModeState, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::{Error, Unexpected};
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Str(String),
            Bool(bool),
        }
        match Repr::deserialize(d)? {
            Repr::Bool(true) => Ok(ZenModeState::On),
            Repr::Bool(false) => Ok(ZenModeState::Off),
            Repr::Str(s) => match s.to_ascii_lowercase().as_str() {
                "off" => Ok(ZenModeState::Off),
                "paused" => Ok(ZenModeState::Paused),
                "on" => Ok(ZenModeState::On),
                other => Err(D::Error::invalid_value(
                    Unexpected::Str(other),
                    &"\"off\", \"paused\", or \"on\"",
                )),
            },
        }
    }
}

impl std::fmt::Display for ZenModeState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Path to a project's `state.json`.
pub fn state_path(project: &str) -> Result<PathBuf> {
    Ok(project_dir(project)?.join("state.json"))
}

// ---------------------------------------------------------------------------
// Global runtime state (~/.shelbi/state.json)

/// Global cross-project runtime state at `~/.shelbi/state.json`. Tracks
/// preferences that follow the user across every project: the one-shot
/// acknowledgement
/// of the Zen Mode intro popover (so the explanation doesn't re-fire in
/// every project the user opens), the one-shot getting-started hint, and
/// the sidebar's per-machine collapse state (a UI preference that follows
/// the user across projects sharing a machine name).
/// See [`State`]'s forward-compatibility contract — `GlobalState` carries
/// the same `extra` catch-all for the same reason (an older binary must not
/// drop `~/.shelbi/state.json` fields a newer one wrote), and likewise drops
/// `Eq` for it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GlobalState {
    /// Set to `true` once the user has dismissed the Zen Mode intro
    /// popover with "Don't show this again" checked. The popover gates
    /// on this flag before rendering on every `off → on` toggle.
    /// Defaults to `false` (or absent on older `state.json` files) so a
    /// fresh install gets the explanation on the first enable.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub zen_intro_seen: bool,
    /// Gates the one-time getting-started hint in the dashboard sidebar.
    /// Missing fields deserialize as `true` so upgrading an existing
    /// installation cannot re-run onboarding. A genuinely fresh project
    /// scaffold explicitly arms the hint by persisting `false`; the first
    /// sidebar process atomically claims it and writes `true`.
    #[serde(default = "default_first_run_seen")]
    pub first_run_seen: bool,
    /// Sidebar UI preferences — currently just the per-machine collapse
    /// state for the Workspaces tree. Skipped when default so a fresh
    /// state.json doesn't carry the empty `"sidebar":{}` block.
    #[serde(default, skip_serializing_if = "SidebarPrefs::is_default")]
    pub sidebar: SidebarPrefs,
    /// Forward-compat catch-all for unknown `~/.shelbi/state.json` keys —
    /// see [`State::extra`] and the forward-compatibility contract on
    /// [`State`].
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

fn default_first_run_seen() -> bool {
    true
}

impl Default for GlobalState {
    fn default() -> Self {
        Self {
            zen_intro_seen: false,
            first_run_seen: true,
            sidebar: SidebarPrefs::default(),
            extra: BTreeMap::new(),
        }
    }
}

/// User-level sidebar preferences persisted under
/// [`GlobalState::sidebar`]. Currently only carries the set of machine
/// names the user has collapsed in the Workspaces tree; a missing entry
/// means "expanded" (today's default). Machine names that don't exist in
/// the current project are silently ignored at render time — the entry
/// is left in place so re-adding the machine restores the prior state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarPrefs {
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub collapsed_machines: BTreeSet<String>,
    /// The sidebar width in columns the user last dragged the divider to.
    /// `None` (absent on an older `state.json`) means "never resized" — the
    /// client falls back to its default width. The value is the user's raw
    /// choice; the client clamps it to the current window at render time
    /// without overwriting what's on disk, so a stint in a narrow window
    /// doesn't shrink the remembered width.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_width: Option<u16>,
}

impl SidebarPrefs {
    pub fn is_default(&self) -> bool {
        self.collapsed_machines.is_empty() && self.sidebar_width.is_none()
    }
}

/// Persist the user's chosen sidebar width to `~/.shelbi/state.json`.
/// Routed through [`update_global_state`] so the other fields (Zen intro,
/// first-run hint, collapsed machines) are preserved against concurrent
/// writers. Idempotent — a no-op when the width is already stored.
pub fn set_sidebar_width(width: u16) -> Result<()> {
    update_global_state(|state| {
        state.sidebar.sidebar_width = Some(width);
        Ok(())
    })
}

/// The user's saved sidebar width, or `None` if the divider has never been
/// dragged. Read once at TUI startup to seed the client's width. Missing
/// file → `None` (today's default — the client uses its built-in width).
pub fn sidebar_width() -> Result<Option<u16>> {
    Ok(read_global_state()?.sidebar.sidebar_width)
}

/// Flip the collapse state for `machine` in `~/.shelbi/state.json` and
/// return whether the machine is now collapsed. Reads the current
/// [`GlobalState`], mutates the set, and writes it back — the rest of
/// the file is preserved (no overwriting `zen_intro_seen` or
/// `first_run_seen`). Used by the sidebar's Space/Enter
/// handler when focus is on a `MachineGroup` row.
pub fn toggle_sidebar_machine_collapsed(machine: &str) -> Result<bool> {
    update_global_state(|state| {
        Ok(if state.sidebar.collapsed_machines.contains(machine) {
            state.sidebar.collapsed_machines.remove(machine);
            false
        } else {
            state.sidebar.collapsed_machines.insert(machine.to_string());
            true
        })
    })
}

/// Snapshot of the user's currently-collapsed machine names. The TUI
/// reads this once per refresh tick instead of doing a fresh disk read
/// per render. Missing file → empty set (today's default — every
/// machine expanded).
pub fn sidebar_collapsed_machines() -> Result<BTreeSet<String>> {
    Ok(read_global_state()?.sidebar.collapsed_machines)
}

/// Path to the global `state.json` (`~/.shelbi/state.json`).
pub fn global_state_path() -> Result<PathBuf> {
    Ok(shelbi_home()?.join("state.json"))
}

/// Read `~/.shelbi/state.json`. Missing file → `GlobalState::default()`.
/// Only `NotFound` maps to the default — any other read error (EACCES,
/// ELOOP, …) propagates, so a transiently unreadable file can't be
/// mistaken for a missing one and clobbered by the next mutator write.
pub fn read_global_state() -> Result<GlobalState> {
    let path = global_state_path()?;
    let text = match read_to_string_at(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(GlobalState::default());
        }
        Err(e) => return Err(shelbi_core::Error::Io(e)),
    };
    serde_json::from_str(&text).map_err(|e| shelbi_core::Error::Other(format!("state.json: {e}")))
}

/// Atomically write `state` to `~/.shelbi/state.json`, holding the state
/// lock for the duration of the write.
///
/// This is a full-snapshot, last-writer-wins write: any field another
/// process changed since `state` was read is silently reverted. Mutators
/// must go through [`update_global_state`] instead — reserve this for
/// writing a state you constructed from scratch (tests, seeding).
pub fn write_global_state(state: &GlobalState) -> Result<()> {
    let path = global_state_path()?;
    let _lock = acquire_file_lock(&sibling_lock_path(&path))?;
    write_global_state_to(&path, state)
}

/// Serialize and atomically write `state` at `path`. Callers must hold the
/// global-state lock.
fn write_global_state_to(path: &Path, state: &GlobalState) -> Result<()> {
    let body = serde_json::to_vec_pretty(state)
        .map_err(|e| shelbi_core::Error::Other(format!("state.json: {e}")))?;
    atomic_write(path, &body)
}

/// Locked read-modify-write on `~/.shelbi/state.json`. Takes an exclusive
/// advisory lock on the sibling `state.json.lock`, reads the current
/// [`GlobalState`], applies `f`, and writes the result back — so two
/// concurrent mutators can never lose each other's field updates. The
/// write is skipped when `f` leaves the state unchanged (idempotent
/// callers stay no-ops), and an `Err` from `f` aborts without writing.
pub fn update_global_state<R>(f: impl FnOnce(&mut GlobalState) -> Result<R>) -> Result<R> {
    let path = global_state_path()?;
    let _lock = acquire_file_lock(&sibling_lock_path(&path))?;
    let mut state = read_global_state()?;
    let before = state.clone();
    let out = f(&mut state)?;
    if state != before {
        write_global_state_to(&path, &state)?;
    }
    Ok(out)
}

/// Mark the Zen Mode intro popover as acknowledged. Routed through
/// [`update_global_state`] so the other fields are preserved even against
/// concurrent writers. Idempotent — a no-op when already set.
pub fn mark_zen_intro_seen() -> Result<()> {
    update_global_state(|state| {
        state.zen_intro_seen = true;
        Ok(())
    })
}

/// Arm the one-time dashboard hint for a genuinely fresh installation.
///
/// Initialization is deliberately one-way: only a missing global state file
/// is written with `first_run_seen: false`. Any existing file represents an
/// older installation, an already-armed scaffold, or a claimed first launch
/// and is left untouched. This second guard prevents concurrent/later project
/// scaffolds from turning onboarding back on even if a caller misclassifies
/// itself as the first registration.
pub fn arm_first_run_hint() -> Result<()> {
    let path = global_state_path()?;
    let _lock = acquire_file_lock(&sibling_lock_path(&path))?;
    match read_to_string_at(&path) {
        Ok(_) => {
            // Validate rather than silently accepting a corrupt existing
            // file. There is nothing to arm, but callers should still learn
            // that their global state needs repair.
            let _ = read_global_state()?;
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let state = GlobalState {
                first_run_seen: false,
                ..GlobalState::default()
            };
            write_global_state_to(&path, &state)
        }
        Err(error) => Err(shelbi_core::Error::Io(error)),
    }
}

/// Atomically claim the one-time dashboard hint.
///
/// Returns `true` to exactly one sidebar launch after
/// [`arm_first_run_hint`] persisted `first_run_seen: false`, and writes the
/// flag back to `true` before returning. Legacy state without the field
/// defaults to already seen, so upgrades and ordinary project reopens do not
/// acquire a new hint.
pub fn claim_first_run_hint() -> Result<bool> {
    update_global_state(|state| {
        if state.first_run_seen {
            return Ok(false);
        }
        state.first_run_seen = true;
        Ok(true)
    })
}

#[cfg(test)]
mod open_record_tests {
    use super::*;
    use crate::test_lock::LOCK;

    fn fresh_home() -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shelbi-open-record-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(p.join("projects")).unwrap();
        p
    }

    #[test]
    fn open_flag_defaults_closed_and_round_trips() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // A project with no state.json reads as closed, and the missing-file
        // default write stays byte-identical to "no open key".
        assert!(!is_project_open("p").unwrap(), "missing state → closed");

        set_project_open("p", true).unwrap();
        assert!(is_project_open("p").unwrap(), "set open → open");

        set_project_open("p", false).unwrap();
        assert!(!is_project_open("p").unwrap(), "cleared → closed");
        // The cleared state serializes without the `open` key (skip-if-false).
        let text = fs::read_to_string(state_path("p").unwrap()).unwrap();
        assert!(!text.contains("\"open\""), "closed state omits the key: {text}");

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn list_open_projects_reports_only_registered_open_ones() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // Register three projects (the *.yaml stem is the id) and open two.
        for name in ["alpha", "beta", "gamma"] {
            fs::write(home.join("projects").join(format!("{name}.yaml")), b"").unwrap();
        }
        set_project_open("alpha", true).unwrap();
        set_project_open("gamma", true).unwrap();
        // beta stays closed; an unregistered-but-open project is ignored because
        // it has no *.yaml registration.
        set_project_open("ghost", true).unwrap();

        let open = list_open_projects().unwrap();
        assert_eq!(open, vec!["alpha".to_string(), "gamma".to_string()]);

        std::env::remove_var("SHELBI_HOME");
    }

    /// An in-repo project is registered by `<id>/local.yaml`, with no flat
    /// `<id>.yaml`: open, it is in the open set like a global one, or the
    /// desktop's tabs dropped it and the daemon never polled it. Its config
    /// isn't read: one whose committed half is missing still counts.
    #[test]
    fn list_open_projects_counts_in_repo_registrations() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let projects = home.join("projects");

        fs::write(projects.join("global.yaml"), b"").unwrap();
        for name in ["inrepo", "closedrepo"] {
            fs::create_dir_all(projects.join(name)).unwrap();
            fs::write(
                projects.join(name).join("local.yaml"),
                "repo: /nowhere/with spaces/Repo\nmachines: []\n",
            )
            .unwrap();
        }
        // Both shapes for one id (a stale flat file beside the split): once.
        fs::write(projects.join("both.yaml"), b"").unwrap();
        fs::create_dir_all(projects.join("both")).unwrap();
        fs::write(projects.join("both").join("local.yaml"), b"").unwrap();
        for name in ["global", "inrepo", "both"] {
            set_project_open(name, true).unwrap();
        }
        // A state directory with no registration (a global project's, or a
        // leftover) is no project, open record or not.
        set_project_open("leftover", true).unwrap();

        let open = list_open_projects().unwrap();
        assert_eq!(open, ["both", "global", "inrepo"].map(String::from).to_vec());

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn open_flag_preserves_other_state_fields() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        set_zen_mode_direct("p", ZenModeState::On);
        set_project_open("p", true).unwrap();
        let s = read_state("p").unwrap();
        assert_eq!(s.zen_mode, ZenModeState::On, "open write must not clobber zen_mode");
        assert!(s.open);

        std::env::remove_var("SHELBI_HOME");
    }

    /// Set zen_mode without the daemon-version gate `set_zen_mode` applies.
    fn set_zen_mode_direct(project: &str, mode: ZenModeState) {
        update_state(project, |st| {
            st.zen_mode = mode;
            Ok(())
        })
        .unwrap();
    }
}

#[cfg(test)]
mod global_state_tests {
    use super::*;
    use crate::test_lock::LOCK;

    fn fresh_home() -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shelbi-global-state-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn missing_state_file_returns_default() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let s = read_global_state().unwrap();
        assert_eq!(s, GlobalState::default());
        assert!(
            s.first_run_seen,
            "an unarmed/missing state file must not onboard an existing project"
        );
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn unreadable_state_file_is_an_error_not_default() {
        // F13: only NotFound maps to the default. Any other read error
        // (here: EISDIR via a directory squatting on the path) must
        // propagate, or a transiently unreadable state.json would be
        // silently replaced with defaults by the next mutator write.
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        fs::create_dir_all(global_state_path().unwrap()).unwrap();
        assert!(read_global_state().is_err());
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn global_state_read_modify_write_preserves_unknown_fields() {
        // Forward-compat (Shelbi ContextStore
        // docs/planning:reviews/adversarial-2026-07/state-persistence.md F6), global half: an older
        // binary toggling a field it knows about must not drop a field a
        // newer binary added to `~/.shelbi/state.json`.
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = global_state_path().unwrap();
        fs::write(
            &path,
            r#"{"tmux_palette_key":"M-z","telemetry_opt_in":false,"future":[1,2]}"#,
        )
        .unwrap();

        let state = read_global_state().unwrap();
        // A removed field (`tmux_palette_key`) an older binary wrote is now an
        // unknown key: it must survive in `extra`, not be dropped.
        assert_eq!(
            state.extra.get("tmux_palette_key"),
            Some(&serde_json::json!("M-z"))
        );
        assert_eq!(
            state.extra.get("telemetry_opt_in"),
            Some(&serde_json::json!(false))
        );

        // Old binary flips a known field.
        mark_zen_intro_seen().unwrap();

        let raw = fs::read_to_string(&path).unwrap();
        let disk: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(disk["zen_intro_seen"], serde_json::json!(true));
        assert_eq!(disk["first_run_seen"], serde_json::json!(true));
        assert_eq!(disk["tmux_palette_key"], serde_json::json!("M-z"));
        assert_eq!(disk["telemetry_opt_in"], serde_json::json!(false));
        assert_eq!(disk["future"], serde_json::json!([1, 2]));

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn zen_intro_seen_defaults_to_false_and_omits_when_unset() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let s = read_global_state().unwrap();
        assert!(!s.zen_intro_seen);
        // Empty (default) state must not carry a `zen_intro_seen` line —
        // the flag is opt-in for users who've actually dismissed the
        // popover, so default state.json files stay compact.
        write_global_state(&s).unwrap();
        let body = fs::read_to_string(global_state_path().unwrap()).unwrap();
        assert!(
            !body.contains("zen_intro_seen"),
            "default state must omit zen_intro_seen; got {body}",
        );
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn mark_zen_intro_seen_sets_flag_and_is_idempotent() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        mark_zen_intro_seen().unwrap();
        assert!(read_global_state().unwrap().zen_intro_seen);
        // Second call is a no-op (still true, no panic).
        mark_zen_intro_seen().unwrap();
        assert!(read_global_state().unwrap().zen_intro_seen);
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn zen_intro_seen_round_trips_through_disk() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let mut s = read_global_state().unwrap();
        s.zen_intro_seen = true;
        write_global_state(&s).unwrap();
        let read_back = read_global_state().unwrap();
        assert!(read_back.zen_intro_seen);
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn first_run_hint_is_explicitly_armed_and_claimed_once() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // A legacy state file has no first_run_seen field. Treat it as
        // already seen so installing a newer Shelbi cannot replay onboarding
        // in an existing project.
        fs::write(
            global_state_path().unwrap(),
            r#"{"tmux_palette_key":"C-p","legacy_setting":7}"#,
        )
        .unwrap();
        assert!(read_global_state().unwrap().first_run_seen);
        assert!(!claim_first_run_hint().unwrap());
        arm_first_run_hint().unwrap();
        assert!(
            read_global_state().unwrap().first_run_seen,
            "an existing legacy state file must never be re-armed"
        );

        // Only a genuinely fresh scaffold with no global state file arms the
        // hint. The first sidebar claims it and persists true before
        // rendering; reloads and later sessions receive false.
        let fresh = home.join("fresh");
        fs::create_dir_all(&fresh).unwrap();
        std::env::set_var("SHELBI_HOME", &fresh);
        arm_first_run_hint().unwrap();
        assert!(!read_global_state().unwrap().first_run_seen);
        arm_first_run_hint().unwrap();
        assert!(
            !read_global_state().unwrap().first_run_seen,
            "a second arm before launch must stay pending, not claim the hint"
        );

        let mut armed = read_global_state().unwrap();
        armed
            .extra
            .insert("tmux_palette_key".to_string(), serde_json::json!("C-p"));
        armed
            .extra
            .insert("legacy_setting".to_string(), serde_json::json!(7));
        write_global_state(&armed).unwrap();
        let armed_disk: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(global_state_path().unwrap()).unwrap())
                .unwrap();
        assert_eq!(armed_disk["first_run_seen"], serde_json::json!(false));

        assert!(claim_first_run_hint().unwrap());
        assert!(read_global_state().unwrap().first_run_seen);
        assert!(!claim_first_run_hint().unwrap());

        let claimed_disk: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(global_state_path().unwrap()).unwrap())
                .unwrap();
        assert_eq!(claimed_disk["first_run_seen"], serde_json::json!(true));
        assert_eq!(claimed_disk["tmux_palette_key"], serde_json::json!("C-p"));
        assert_eq!(claimed_disk["legacy_setting"], serde_json::json!(7));

        // Once claimed, even an erroneous later arm call is monotonic: the
        // persisted true survives and the hint cannot return.
        arm_first_run_hint().unwrap();
        assert!(read_global_state().unwrap().first_run_seen);

        std::env::remove_var("SHELBI_HOME");
    }

    /// `toggle_sidebar_machine_collapsed` flips set membership in
    /// `~/.shelbi/state.json::sidebar.collapsed_machines` and returns
    /// the new state. A round-trip read sees the same set, so the
    /// sidebar collapse state survives a TUI respawn.
    #[test]
    fn sidebar_collapse_toggle_round_trips_through_state_file() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // First toggle inserts.
        assert!(toggle_sidebar_machine_collapsed("hub").unwrap());
        let collapsed = sidebar_collapsed_machines().unwrap();
        assert!(collapsed.contains("hub"));
        assert_eq!(collapsed.len(), 1);

        // Second toggle removes.
        assert!(!toggle_sidebar_machine_collapsed("hub").unwrap());
        assert!(sidebar_collapsed_machines().unwrap().is_empty());

        // Multiple machines can coexist.
        toggle_sidebar_machine_collapsed("hub").unwrap();
        toggle_sidebar_machine_collapsed("devbox").unwrap();
        let collapsed = sidebar_collapsed_machines().unwrap();
        assert!(collapsed.contains("hub"));
        assert!(collapsed.contains("devbox"));

        std::env::remove_var("SHELBI_HOME");
    }

    /// Toggling sidebar collapse must not clobber unrelated fields in
    /// `state.json`. A `tmux_palette_key`, `zen_intro_seen`, and
    /// `first_run_seen` set
    /// first must survive a subsequent collapse toggle.
    #[test]
    fn sidebar_collapse_toggle_preserves_other_global_fields() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let mut s = read_global_state().unwrap();
        s.extra
            .insert("tmux_palette_key".to_string(), serde_json::json!("M-z"));
        s.zen_intro_seen = true;
        s.first_run_seen = true;
        write_global_state(&s).unwrap();

        toggle_sidebar_machine_collapsed("hub").unwrap();
        let after = read_global_state().unwrap();
        assert_eq!(after.extra.get("tmux_palette_key"), Some(&serde_json::json!("M-z")));
        assert!(after.zen_intro_seen);
        assert!(after.first_run_seen);
        assert!(after.sidebar.collapsed_machines.contains("hub"));

        std::env::remove_var("SHELBI_HOME");
    }

    /// A fresh `state.json` (no `sidebar` key) loads without error and
    /// reports an empty set — the "today's default" path.
    #[test]
    fn sidebar_collapse_missing_field_loads_as_empty() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        // Hand-write a state.json that lacks the `sidebar` field so we
        // exercise the `#[serde(default)]` fallback rather than a clean
        // default-constructed state.
        fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("state.json"), r#"{"tmux_palette_key":"C-p"}"#).unwrap();
        let s = read_global_state().unwrap();
        assert!(s.sidebar.collapsed_machines.is_empty());
        assert_eq!(s.extra.get("tmux_palette_key"), Some(&serde_json::json!("C-p")));
        std::env::remove_var("SHELBI_HOME");
    }

    /// `set_sidebar_width` persists the chosen width to
    /// `~/.shelbi/state.json::sidebar.sidebar_width`, and `sidebar_width`
    /// reads it back — so the dragged divider survives a TUI respawn. An
    /// unset width reads back as `None` (the client's default-width path).
    #[test]
    fn sidebar_width_round_trips_through_state_file() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // Never set → None (the default-width path).
        assert_eq!(sidebar_width().unwrap(), None);

        // A set value round-trips through disk.
        set_sidebar_width(34).unwrap();
        assert_eq!(sidebar_width().unwrap(), Some(34));

        // A later change overwrites it.
        set_sidebar_width(26).unwrap();
        assert_eq!(sidebar_width().unwrap(), Some(26));

        std::env::remove_var("SHELBI_HOME");
    }

    /// Saving a sidebar width must not clobber unrelated global fields —
    /// the collapse set, Zen intro flag, and catch-all `extra` survive.
    #[test]
    fn set_sidebar_width_preserves_other_global_fields() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        toggle_sidebar_machine_collapsed("hub").unwrap();
        let mut s = read_global_state().unwrap();
        s.extra
            .insert("tmux_palette_key".to_string(), serde_json::json!("M-z"));
        s.zen_intro_seen = true;
        write_global_state(&s).unwrap();

        set_sidebar_width(30).unwrap();
        let after = read_global_state().unwrap();
        assert_eq!(after.sidebar.sidebar_width, Some(30));
        assert!(after.sidebar.collapsed_machines.contains("hub"));
        assert!(after.zen_intro_seen);
        assert_eq!(after.extra.get("tmux_palette_key"), Some(&serde_json::json!("M-z")));

        std::env::remove_var("SHELBI_HOME");
    }
}

/// Window during which a `zen_orchestrator_alive_at` heartbeat counts as a
/// recent-crash signal. Sized to catch a same-session crash without
/// sandbagging a fresh Zen run hours after an unrelated abort.
pub const ZEN_CRASH_RECOVERY_WINDOW_SECS: i64 = 3600;

/// Outcome of [`zen_check_crash_recovery`] — the start-of-orchestrator
/// crash detector. Returned (rather than logged inline) so the caller
/// can surface the warning where it makes sense for it: the orchestrator
/// pane writes a `zen=off reason=crash-recovery` line to `events.log`
/// and a tracing warning so it shows up in `~/.shelbi/logs/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZenCrashRecovery {
    /// No recent crash signal; nothing was changed.
    NoCrash,
    /// `zen_orchestrator_alive_at` was within the recovery window AND
    /// `zen_mode == On`. The mode has been forced to `Off` on disk;
    /// the caller should emit the warning event + log line.
    AutoDisabled { crashed_at: DateTime<Utc> },
}

/// Heartbeat tick — refresh `zen_orchestrator_alive_at = now`. The intent is
/// "the orchestrator was alive at this moment"; if the pane subsequently
/// dies without [`zen_clear_crash`], the recent timestamp lets the next
/// [`zen_check_crash_recovery`] detect the crash. Writes only to
/// `state.json` — keeps the events log clean.
pub fn zen_heartbeat(project: &str) -> Result<()> {
    hub_version::ensure_daemon_matches_for_mutation()?;
    update_state(project, |state| {
        state.zen_orchestrator_alive_at = Some(Utc::now());
        Ok(())
    })
}

/// Clear `zen_orchestrator_alive_at`. Called from the orchestrator's graceful
/// exit path and from `quit_project` so a clean shutdown doesn't leave
/// a stale timestamp on disk that the next start would misread as a
/// crash. Idempotent — a no-op when nothing is set.
pub fn zen_clear_crash(project: &str) -> Result<()> {
    hub_version::ensure_daemon_matches_for_mutation()?;
    update_state(project, |state| {
        state.zen_orchestrator_alive_at = None;
        Ok(())
    })
}

/// Run at orchestrator start. If `zen_orchestrator_alive_at` is within the
/// recovery window AND `zen_mode == On`, force the mode to `Off` and
/// report `AutoDisabled`. Either way the stale timestamp is cleared so
/// the new heartbeat starts from a fresh state. The signal has been
/// consumed once read — calling this a second time on the same disk
/// state returns `NoCrash`.
pub fn zen_check_crash_recovery(project: &str) -> Result<ZenCrashRecovery> {
    hub_version::ensure_daemon_matches_for_mutation()?;
    update_state(project, |state| {
        let Some(crashed_at) = state.zen_orchestrator_alive_at else {
            return Ok(ZenCrashRecovery::NoCrash);
        };
        let age = Utc::now() - crashed_at;
        let recent = age <= chrono::Duration::seconds(ZEN_CRASH_RECOVERY_WINDOW_SECS);
        let should_disable = recent && state.zen_mode == ZenModeState::On;
        state.zen_orchestrator_alive_at = None;
        if should_disable {
            state.zen_mode = ZenModeState::Off;
            Ok(ZenCrashRecovery::AutoDisabled { crashed_at })
        } else {
            Ok(ZenCrashRecovery::NoCrash)
        }
    })
}

/// Directory holding this project's orchestrator crash records — one file
/// per captured unexpected exit, newest surfaced via
/// [`State::orchestrator_last_crash_record`]. Lives under the project's
/// state dir (not the config half) so it travels with `state.json`.
pub fn crash_records_dir(project: &str) -> Result<PathBuf> {
    Ok(project_dir(project)?.join("crashes"))
}

/// A captured orchestrator-pane crash, ready to persist via
/// [`record_orchestrator_crash`].
#[derive(Debug, Clone, Default)]
pub struct OrchestratorCrash {
    /// Short exit token, mirroring the pane-wrapper vocabulary:
    /// `exit:<code>` for a non-zero agent exit, `signal:SIG<NAME>` for a
    /// signal-driven death.
    pub reason: String,
    /// Tail of the dead pane's output (stderr + stdout), best-effort. Empty
    /// when the pane was already gone by capture time (e.g. an abrupt
    /// whole-session teardown) — the record is still worth writing for the
    /// reason + boot context.
    pub output_tail: String,
    /// Whether a config self-heal / validate-and-upgrade pass ran during the
    /// same boot (scanned from `events.log`). The refuted 2026-08-15
    /// ordering hypothesis was about self-heal, so keep recording it: it lets
    /// a future post-mortem confirm or rule that class out at a glance.
    pub self_heal_ran: bool,
}

/// Persist an orchestrator crash record and stamp the state pointer.
///
/// Writes a human-readable markdown file under [`crash_records_dir`] named
/// by capture time, sets [`State::orchestrator_last_crash_record`] to its
/// path, and returns that path. The caller (the dying orchestrator pane's
/// `__orch-record-exit` hook) invokes this best-effort — every failure mode
/// is surfaced as an `Err` for the caller to swallow, so a write hiccup
/// never blocks pane teardown or respawn.
pub fn record_orchestrator_crash(project: &str, crash: &OrchestratorCrash) -> Result<PathBuf> {
    let dir = crash_records_dir(project)?;
    ensure_dir(&dir)?;
    let now = Utc::now();
    // Filesystem-safe stamp (no colons); nanoseconds disambiguate two
    // crashes inside the same second.
    let stamp = now.format("%Y%m%dT%H%M%S").to_string();
    let file = dir.join(format!("{stamp}-{:09}.md", now.timestamp_subsec_nanos()));
    let tail = if crash.output_tail.trim().is_empty() {
        "(unavailable — pane was already gone at capture time)".to_string()
    } else {
        crash.output_tail.clone()
    };
    let body = format!(
        "# Orchestrator crash record\n\
         \n\
         - project: {project}\n\
         - recorded_at: {recorded_at}\n\
         - reason: {reason}\n\
         - config_self_heal_this_boot: {self_heal}\n\
         \n\
         ## Pane output tail\n\
         \n\
         ```\n{tail}\n```\n",
        recorded_at = now.to_rfc3339(),
        reason = crash.reason,
        self_heal = crash.self_heal_ran,
    );
    atomic_write(&file, body.as_bytes())?;
    let path_str = file.to_string_lossy().into_owned();
    update_state(project, |state| {
        state.orchestrator_last_crash_record = Some(path_str.clone());
        state.orchestrator_last_crashed_at = Some(now);
        Ok(())
    })?;
    Ok(file)
}

/// The wall-clock time to display as the last orchestrator crash, or `None`
/// when no crash has ever been recorded (renderers show `never`).
///
/// Prefers the explicit [`State::orchestrator_last_crashed_at`]. Falls back to
/// the timestamp encoded in the crash-record filename — [`record_orchestrator_crash`]
/// names its files `%Y%m%dT%H%M%S-<nanos>.md` — so an install whose record
/// predates the dedicated field still reports a real crash time. Deliberately
/// ignores [`State::zen_orchestrator_alive_at`]: that is a liveness heartbeat,
/// not a crash time, and treating it as one is the bug this guards against.
pub fn orchestrator_crash_display_time(state: &State) -> Option<DateTime<Utc>> {
    if let Some(ts) = state.orchestrator_last_crashed_at {
        return Some(ts);
    }
    let record = state.orchestrator_last_crash_record.as_deref()?;
    crash_time_from_record_path(record)
}

/// Parse the `%Y%m%dT%H%M%S` stamp out of a crash-record path's filename
/// (`.../crashes/20260915T052015-092995000.md`). Returns `None` for any name
/// that doesn't match the shape [`record_orchestrator_crash`] writes.
fn crash_time_from_record_path(path: &str) -> Option<DateTime<Utc>> {
    let stem = std::path::Path::new(path).file_stem()?.to_str()?;
    // Drop the "-<nanos>" suffix; keep the leading second-granularity stamp.
    let stamp = stem.split_once('-').map(|(s, _)| s).unwrap_or(stem);
    let naive = NaiveDateTime::parse_from_str(stamp, "%Y%m%dT%H%M%S").ok()?;
    Some(DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc))
}

/// Read `state.json` for `project`. Returns `State::default()` when the
/// file is missing — the first call after creating a project shouldn't
/// require a separate seeding step. Only `NotFound` maps to the default;
/// other read errors (EACCES, ELOOP, …) propagate so a transiently
/// unreadable file isn't replaced with defaults by the next write.
pub fn read_state(project: &str) -> Result<State> {
    let path = state_path(project)?;
    let text = match read_to_string_at(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(State::default());
        }
        Err(e) => return Err(shelbi_core::Error::Io(e)),
    };
    serde_json::from_str(&text).map_err(|e| shelbi_core::Error::Other(format!("state.json: {e}")))
}

/// Atomically write `state` to `~/.shelbi/projects/<project>/state.json`,
/// holding the state lock for the duration of the write.
///
/// This is a full-snapshot, last-writer-wins write: any field another
/// process changed since `state` was read is silently reverted. Mutators
/// must go through [`update_state`] instead — reserve this for writing a
/// state you constructed from scratch (tests, seeding).
pub fn write_state(project: &str, state: &State) -> Result<()> {
    let path = state_path(project)?;
    let _lock = acquire_file_lock(&sibling_lock_path(&path))?;
    write_state_to(&path, state)
}

/// Serialize and atomically write `state` at `path`. Callers must hold the
/// project's state lock.
fn write_state_to(path: &Path, state: &State) -> Result<()> {
    let body = serde_json::to_vec_pretty(state)
        .map_err(|e| shelbi_core::Error::Other(format!("state.json: {e}")))?;
    atomic_write(path, &body)
}

/// Locked read-modify-write on a project's `state.json`. Takes an
/// exclusive advisory lock on the sibling `state.json.lock`, reads the
/// current [`State`], applies `f`, and writes the result back — so two
/// concurrent mutators (a heartbeat tick vs `shelbi zen off`, a filter
/// change vs a toggle, …) can never lose each other's field updates. The
/// write is skipped when `f` leaves the state unchanged (idempotent
/// callers stay no-ops), and an `Err` from `f` aborts without writing.
///
/// Every `State` mutator must route through here; an ad-hoc `read_state` →
/// mutate → `write_state` sequence reintroduces the lost-update race this
/// exists to prevent. `f` must not call another state mutator for the same
/// project — the flock is not reentrant and the nested acquire would
/// deadlock.
pub fn update_state<R>(project: &str, f: impl FnOnce(&mut State) -> Result<R>) -> Result<R> {
    let path = state_path(project)?;
    let _lock = acquire_file_lock(&sibling_lock_path(&path))?;
    let mut state = read_state(project)?;
    let before = state.clone();
    let out = f(&mut state)?;
    if state != before {
        write_state_to(&path, &state)?;
    }
    Ok(out)
}

/// Mark a newly scaffolded project for a contextual greeting on its first
/// orchestrator launch. Re-arming an already-pending project is a no-op.
pub fn arm_contextual_greeting(project: &str) -> Result<()> {
    update_state(project, |state| {
        state.contextual_greeting_pending = true;
        Ok(())
    })
}

/// Atomically claim a project's pending contextual greeting.
///
/// Returns `true` for exactly one claimant after the latch is armed and
/// `false` for legacy projects, reloads, resumes, and subsequent launches.
pub fn claim_contextual_greeting(project: &str) -> Result<bool> {
    update_state(project, |state| {
        let pending = state.contextual_greeting_pending;
        state.contextual_greeting_pending = false;
        Ok(pending)
    })
}

/// Persist `target` as the project's `zen_mode` and append a
/// `project=<project> mode=zen <prev> -> <target> reason=<source>` line to
/// `events.log`. The `project=` scope keeps a toggle from broadcasting to
/// every project's orchestrator across the hub-global log.
/// Single source of truth shared by `shelbi zen on|off|pause` (CLI),
/// the TUI's Alt+Z handler, and the palette's toggle entry — each
/// caller picks its own `source` token (`user:cli`, `user:hotkey`,
/// `user:palette`) so the activity feed can distinguish them. Returns
/// the prior mode for callers that want to render a diff without a
/// follow-up read.
pub fn set_zen_mode(project: &str, target: ZenModeState, source: &str) -> Result<ZenModeState> {
    hub_version::ensure_daemon_matches_for_mutation()?;
    let prev = update_state(project, |state| {
        let prev = state.zen_mode;
        state.zen_mode = target;
        Ok(prev)
    })?;
    let _ = append_zen_mode_event(project, prev.as_str(), target.as_str(), source);
    Ok(prev)
}

/// Persist the Kanban workspace filter for `project`. `None` clears it
/// back to "All workspaces". Reads, mutates, and re-writes `state.json` so
/// the other fields (Zen mode, crash timestamp) are preserved. No event
/// log entry — view-state changes are noise in the activity feed.
pub fn set_workspace_filter(project: &str, filter: Option<&str>) -> Result<()> {
    update_state(project, |state| {
        state.workspace_filter = filter.map(|s| s.to_string());
        Ok(())
    })
}

/// Record (`true`) or clear (`false`) a project's open flag in its
/// `state.json`. Routed through [`update_state`] so concurrent writers (a
/// heartbeat tick, a filter change) don't lose the change, and idempotent — a
/// no-op when already in the requested state. See [`State::open`].
pub fn set_project_open(project: &str, open: bool) -> Result<()> {
    update_state(project, |state| {
        state.open = open;
        Ok(())
    })
}

/// Whether `project` is currently marked open. A missing `state.json` reads as
/// closed (the [`State::default`] has `open: false`).
pub fn is_project_open(project: &str) -> Result<bool> {
    Ok(read_state(project)?.open)
}

/// Every registered project currently marked open, sorted by name.
///
/// Scans `~/.shelbi/projects/` for registered project ids in both
/// registration shapes (the same ones [`crate::list_projects`] and
/// [`has_project_registration`] recognize): the flat global `<id>.yaml`, and
/// the in-repo split's `<id>/local.yaml`. It keeps the ones whose
/// `state.json` has `open: true`. Neither shape's config is read, so a
/// project whose config can't be read (or is slow to, on a network drive)
/// still counts by its open record. A project whose state can't be read is
/// treated as closed rather than aborting the scan, so one unreadable file
/// never hides the rest of the open set. The daemon's idle-exit monitor and
/// per-project poller manager both consume this, and so do the clients' tabs.
pub fn list_open_projects() -> Result<Vec<String>> {
    let dir = projects_dir()?;
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut registered = std::collections::BTreeSet::new();
    for entry in std::fs::read_dir(&dir).map_err(shelbi_core::Error::Io)? {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        let path = entry.path();
        // An in-repo registration: its directory, holding `local.yaml`. A
        // global project's state directory has none, and its `<id>.yaml`
        // counts it below.
        let name = if path.is_dir() {
            if !path.join("local.yaml").is_file() {
                continue;
            }
            path.file_name().and_then(|s| s.to_str())
        } else if path.extension().and_then(|e| e.to_str()) == Some("yaml") {
            path.file_stem().and_then(|s| s.to_str())
        } else {
            continue;
        };
        match name {
            Some(name) if !name.is_empty() => {
                registered.insert(name.to_string());
            }
            _ => continue,
        }
    }
    // A `BTreeSet`: sorted, and one entry for an id registered both ways (a
    // stale flat file beside the split).
    Ok(registered
        .into_iter()
        .filter(|name| is_project_open(name).unwrap_or(false))
        .collect())
}

/// Compose the persistence key for a Kanban column override. The key
/// combines `workflow_name` and `status_id` so a column override scoped
/// to one workflow's view never bleeds into another workflow that
/// happens to share the same status id.
pub fn kanban_column_override_key(workflow: &str, status_id: &str) -> String {
    format!("{workflow}:{status_id}")
}

/// Persist (or clear) an explicit collapse override for one Kanban
/// column. Passing `None` removes the entry, returning that column to
/// its auto default. Reads, mutates, and re-writes `state.json` so
/// unrelated fields stay intact. No event-log entry — view-state
/// changes are noise in the activity feed.
pub fn set_kanban_column_override(
    project: &str,
    workflow: &str,
    status_id: &str,
    override_state: Option<KanbanColumnOverride>,
) -> Result<()> {
    update_state(project, |state| {
        let key = kanban_column_override_key(workflow, status_id);
        match override_state {
            Some(v) => {
                state.kanban_column_overrides.insert(key, v);
            }
            None => {
                state.kanban_column_overrides.remove(&key);
            }
        }
        Ok(())
    })
}

/// Binary toggle with [`set_zen_mode`]'s semantics: On flips to Off,
/// anything else (Off, Paused) flips to On. Paused collapses to On here
/// because the toggle is intentionally a two-state hop — the CLI is still
/// the path that can land on Paused. Returns the new mode so callers can
/// update their cached state without a re-read.
///
/// The read and the flip happen inside one [`update_state`] critical
/// section (not read-then-`set_zen_mode`) so a concurrent mutator can't
/// slip between the two and get its write flipped on a stale snapshot.
pub fn toggle_zen_mode(project: &str, source: &str) -> Result<ZenModeState> {
    hub_version::ensure_daemon_matches_for_mutation()?;
    let (prev, target) = update_state(project, |state| {
        let prev = state.zen_mode;
        let target = match prev {
            ZenModeState::On => ZenModeState::Off,
            ZenModeState::Off | ZenModeState::Paused => ZenModeState::On,
        };
        state.zen_mode = target;
        Ok((prev, target))
    })?;
    let _ = append_zen_mode_event(project, prev.as_str(), target.as_str(), source);
    Ok(target)
}

/// What [`set_zen_mode_expecting`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZenSet {
    /// It was `expected`, and is now the target.
    Changed,
    /// It was already the target: nothing to do.
    Already,
    /// It was neither `expected` nor the target, so nothing changed: it is
    /// this.
    Stale(ZenModeState),
}

/// Set `project`'s Zen Mode to `target` if it is `expected` now, in one step
/// under `state.json`'s lock, so two writers at once can't undo each other
/// (as two toggles can). Already at `target` is a success. Logs the change as
/// [`set_zen_mode`] does, with `source` as its actor.
pub fn set_zen_mode_expecting(
    project: &str,
    expected: ZenModeState,
    target: ZenModeState,
    source: &str,
) -> Result<ZenSet> {
    hub_version::ensure_daemon_matches_for_mutation()?;
    let outcome = update_state(project, |state| {
        let now = state.zen_mode;
        Ok(if now == target {
            ZenSet::Already
        } else if now != expected {
            ZenSet::Stale(now)
        } else {
            state.zen_mode = target;
            ZenSet::Changed
        })
    })?;
    if outcome == ZenSet::Changed {
        let _ = append_zen_mode_event(project, expected.as_str(), target.as_str(), source);
    }
    Ok(outcome)
}

// ---------------------------------------------------------------------------
// Agent markdown files

pub fn agent_path(project: &str, id: &str) -> Result<PathBuf> {
    validate_agent_id(id)?;
    Ok(agents_dir(project)?.join(format!("{id}.md")))
}

pub fn agent_log_path(project: &str, id: &str) -> Result<PathBuf> {
    validate_agent_id(id)?;
    Ok(agents_dir(project)?.join(format!("{id}.log.md")))
}

/// Write an agent file with YAML frontmatter + markdown body.
pub fn save_agent(project: &str, agent: &Agent, body_md: &str) -> Result<()> {
    ensure_dir(&agents_dir(project)?)?;
    let path = agent_path(project, &agent.id)?;
    write_frontmatter_file(&path, agent, body_md)
}

/// Render a `---\n<yaml>\n---\n<body>` file. Caller owns the path/dir.
/// Render `front` (serialized as YAML) plus `body` into the frontmatter-file
/// text — `---\n<yaml>\n---\n<body>\n` — the exact bytes [`write_frontmatter_file`]
/// persists. Factored out so display paths can produce the on-disk
/// representation without touching the filesystem (see [`render_task_file`]).
fn render_frontmatter<T: serde::Serialize>(front: &T, body: &str) -> Result<String> {
    let yaml = yaml_serde::to_string(front)?;
    let mut buf = String::with_capacity(yaml.len() + body.len() + 32);
    buf.push_str("---\n");
    buf.push_str(&yaml);
    if !yaml.ends_with('\n') {
        buf.push('\n');
    }
    buf.push_str("---\n");
    buf.push_str(body);
    if !body.ends_with('\n') {
        buf.push('\n');
    }
    Ok(buf)
}

fn write_frontmatter_file<T: serde::Serialize>(path: &Path, front: &T, body: &str) -> Result<()> {
    let buf = render_frontmatter(front, body)?;
    atomic_write(path, buf.as_bytes())
}

/// Render an [`IssueFile`] to its markdown-with-frontmatter representation —
/// the same bytes [`save_task`] writes to disk. Display paths (e.g.
/// `shelbi issue show`) use this to render an issue fetched from *any* backend
/// through the [`crate::IssueStore`] seam, rather than reading the local task
/// file directly (which a `github` backend never writes).
pub fn render_task_file(tf: &IssueFile) -> Result<String> {
    render_frontmatter(&tf.task, &tf.body)
}

/// Parsed result of an agent file.
pub struct AgentFile {
    pub agent: Agent,
    pub body: String,
}

/// Read an agent file from disk and split frontmatter from body.
pub fn load_agent(project: &str, id: &str) -> Result<AgentFile> {
    let path = agent_path(project, id)?;
    let text = read_to_string_at(&path)?;
    parse_agent_file(&text)
}

pub fn parse_agent_file(text: &str) -> Result<AgentFile> {
    let (front, body) = split_frontmatter(text)
        .ok_or_else(|| shelbi_core::Error::Other("missing frontmatter".into()))?;
    let agent: Agent = yaml_serde::from_str(front)?;
    Ok(AgentFile {
        agent,
        body: body.to_string(),
    })
}

#[cfg(test)]
mod agent_tmux_addr_load_tests {
    use super::*;

    /// Cutover: a persisted agent record written by the old tmux runtime carries
    /// a `tmux:` address. After the cutover the `tmux` field is gone, but such a
    /// record must still *load without error* — `Agent` has no
    /// `deny_unknown_fields`, so an unknown `tmux:` key is simply dropped rather
    /// than failing the parse.
    #[test]
    fn agent_record_with_tmux_address_loads() {
        let text = "\
---
id: feat-x
project: demo
machine: hub
runner: claude
branch: jlong/feat-x
worktree: /tmp/wt/feat-x
status: running
created: 2026-01-01T00:00:00Z
updated: 2026-01-01T00:00:00Z
tmux:
  session: shelbi-w-feat-x
  window: agent
legacy_backend_field: whatever
---
body
";
        let parsed = parse_agent_file(text).expect("legacy tmux-addr agent record must load");
        assert_eq!(parsed.agent.id, "feat-x");
        // The `tmux:` key (and any other legacy field) is ignored on load, not a
        // parse error.
        assert_eq!(parsed.agent.machine, "hub");
        assert_eq!(parsed.body.trim(), "body");
    }
}

/// Append a line to the agent's `.log.md`. Each line is timestamped.
pub fn append_log(project: &str, id: &str, line: &str) -> Result<()> {
    use std::fs::OpenOptions;
    ensure_dir(&agents_dir(project)?)?;
    let path = agent_log_path(project, id)?;
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| shelbi_core::Error::Io(annotate_io_error(&path, e)))?;
    let ts = chrono::Utc::now().to_rfc3339();
    writeln!(f, "[{ts}] {line}")?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Issue markdown files

/// Stable identity and copy for the self-demonstrating card seeded into a
/// newly-created project. Creation paths call [`scaffold_welcome_task`]
/// explicitly; ordinary loads and repair/migration paths deliberately do not,
/// so deleting the card is permanent and existing projects never acquire it.
pub const WELCOME_TASK_ID: &str = "welcome-to-shelbi";
pub const WELCOME_TASK_TITLE: &str = "Welcome to Shelbi";
pub const WELCOME_TASK_BODY: &str = "\
# Welcome to Shelbi

Promote this card from Backlog to Todo when you're ready.
Shelbi automatically dispatches it to an available workspace.
Watch the workspace pick it up in the sidebar.

Press Ctrl+P to open the command palette.
Type E there to find project and agent settings.

This card is only a guide and is safe to delete.
";

pub fn task_path(project: &str, id: &str) -> Result<PathBuf> {
    validate_task_id(id)?;
    Ok(tasks_dir(project)?.join(format!("{id}.md")))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IssueFile {
    pub task: Issue,
    pub body: String,
    /// Logins of the accounts the issue is assigned to **on the external
    /// tracker** (GitHub's native `assignees`), populated from the tracker on
    /// read. This is deliberately distinct from [`Issue::assigned_to`], which is
    /// Shelbi's local workspace-routing overlay and is never sent to or read from
    /// the tracker. `tracker_assignees` is read-only board data: it is the
    /// ownership signal Zen auto-promotion gates on (an external-tracker backlog
    /// issue is mechanically eligible only when assigned to the authenticated
    /// user), so it lives on the read wrapper rather than the authored [`Issue`]
    /// and is never written into a task's YAML frontmatter or the GitHub body
    /// metadata block — the tracker's native assignees are the source of truth.
    /// Empty on the filesystem backend (which has no tracker-side ownership) and
    /// on any issue the tracker reports with no assignees. Carried through
    /// `board-index.json` and the done-history cache (both serialize `IssueFile`);
    /// a stale cache written before this field existed reads back empty, which the
    /// board-index schema-version bump forces cold so it is refetched.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tracker_assignees: Vec<String>,
    /// Where the issue lives: on Shelbi's own board ([`IssueHome::Local`], a
    /// `tasks/<id>.md` file) or in the connected tracker. Set by every store on
    /// read, from where it read the issue. Read-side truth like
    /// `tracker_assignees`: never written into a task's frontmatter or the
    /// tracker's metadata. It rides `board-index.json` and the done-history
    /// cache; a cache written before the field existed reads `Local`, which the
    /// board-index schema bump forces cold.
    #[serde(default, skip_serializing_if = "IssueHome::is_local")]
    pub home: IssueHome,
}

/// Where an issue lives (plan `Plans/tracker-per-workflow.md` D5).
///
/// Equality is where the issue lives: a tracker issue's [`rank`](Self::rank)
/// is ordering data (the board compares order through `priority`), so it is
/// left out.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IssueHome {
    /// On Shelbi's board only: the filesystem store's `tasks/<id>.md`.
    #[default]
    Local,
    /// In the project's tracker.
    Tracker {
        backend: shelbi_core::IssueTrackerBackend,
        /// The tracker's own name for the issue: `ENG-123` on Linear, `#123` on
        /// GitHub.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        identifier: Option<String>,
        /// The issue's page on the tracker.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        /// The tracker's own order value, when it has one apart from
        /// `priority`: Linear's `sortOrder`. A column shared with local issues
        /// is ordered in this space (plan D7), which stays put when another
        /// card leaves the column, where `priority` (a 0-based rank) shifts.
        /// `None` on GitHub, whose stored `priority` is its order value.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rank: Option<f64>,
    },
}

impl PartialEq for IssueHome {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (IssueHome::Local, IssueHome::Local) => true,
            (
                IssueHome::Tracker { backend: b1, identifier: i1, url: u1, .. },
                IssueHome::Tracker { backend: b2, identifier: i2, url: u2, .. },
            ) => b1 == b2 && i1 == i2 && u1 == u2,
            _ => false,
        }
    }
}

impl Eq for IssueHome {}

impl IssueHome {
    pub fn is_local(&self) -> bool {
        matches!(self, IssueHome::Local)
    }

    /// The tracker it lives in, or `None` for a local issue.
    pub fn backend(&self) -> Option<shelbi_core::IssueTrackerBackend> {
        match self {
            IssueHome::Local => None,
            IssueHome::Tracker { backend, .. } => Some(*backend),
        }
    }

    /// The tracker's identifier (`ENG-123`, `#123`), when it has one.
    pub fn identifier(&self) -> Option<&str> {
        match self {
            IssueHome::Local => None,
            IssueHome::Tracker { identifier, .. } => identifier.as_deref(),
        }
    }

    /// The tracker link, when it has one.
    pub fn url(&self) -> Option<&str> {
        match self {
            IssueHome::Local => None,
            IssueHome::Tracker { url, .. } => url.as_deref(),
        }
    }

    /// The tracker's own order value ([`IssueHome::Tracker::rank`]).
    pub fn rank(&self) -> Option<f64> {
        match self {
            IssueHome::Local => None,
            IssueHome::Tracker { rank, .. } => *rank,
        }
    }
}

/// Path of the per-project task lock: `<project_dir>/tasks.lock`, a
/// sibling of the `tasks/` directory (so `list_tasks`' `*.md` scan never
/// sees it). Serializes multi-file column mutations — move, reprioritize,
/// renumber, create — so two concurrent moves can't both compute the same
/// destination priority, and a renumber can't interleave with a save.
fn tasks_lock_path(project: &str) -> Result<PathBuf> {
    Ok(project_dir(project)?.join("tasks.lock"))
}

pub(crate) fn lock_tasks(project: &str) -> Result<FileLockGuard> {
    acquire_file_lock(&tasks_lock_path(project)?)
}

pub fn save_task(project: &str, task: &Issue, body_md: &str) -> Result<()> {
    let _lock = lock_tasks(project)?;
    save_task_unlocked(project, task, body_md)
}

/// [`save_task`] body without the task lock — for callers that already
/// hold it (nested `flock` acquisition would deadlock).
fn save_task_unlocked(project: &str, task: &Issue, body_md: &str) -> Result<()> {
    ensure_dir(&tasks_dir(project)?)?;
    let path = task_path(project, &task.id)?;
    // Gate the `branch:` override at the write chokepoint so a value with a
    // leading `-` (git flag injection) or shell metacharacters can never be
    // persisted and later handed to `git checkout` / `git worktree add` on a
    // (possibly remote) worker. `task_path` already validated the id above.
    if let Some(branch) = &task.branch {
        validate_branch(branch)?;
    }
    write_frontmatter_file(&path, task, body_md)
}

/// Seed the Welcome card for a project that is still being created.
///
/// The fixed id plus the per-project task lock make retries and concurrent
/// scaffold attempts idempotent. An existing file is user-owned and is never
/// rewritten, even if its body has since been edited. Callers are responsible
/// for invoking this only from a fresh-project path, never from reload/open.
pub fn scaffold_welcome_task(project: &str) -> Result<bool> {
    let _lock = lock_tasks(project)?;
    let path = task_path(project, WELCOME_TASK_ID)?;
    if path.exists() {
        return Ok(false);
    }

    let now = Utc::now();
    let task = Issue {
        id: WELCOME_TASK_ID.to_string(),
        title: WELCOME_TASK_TITLE.to_string(),
        column: Column::backlog(),
        priority: 0,
        assigned_to: None,
        workflow: None,
        branch: None,
        pr: None,
        depends_on: Vec::new(),
        prefers_machine: None,
        zen: None,
        launch: None,
        created_at: now,
        updated_at: now,
        params: BTreeMap::new(),
    };
    save_task_unlocked(project, &task, WELCOME_TASK_BODY)?;
    Ok(true)
}

/// Create-exclusive variant of [`save_task`]: fails when a task with the
/// same id already exists instead of silently overwriting it. The
/// existence check and the write happen under the per-project task lock,
/// closing the check-then-save TOCTOU in id generation.
pub fn create_task(project: &str, task: &Issue, body_md: &str) -> Result<()> {
    let _lock = lock_tasks(project)?;
    let path = task_path(project, &task.id)?;
    if path.exists() {
        return Err(shelbi_core::Error::Other(format!(
            "task `{}` already exists",
            task.id
        )));
    }
    save_task_unlocked(project, task, body_md)
}

pub fn load_task(project: &str, id: &str) -> Result<IssueFile> {
    let path = task_path(project, id)?;
    let text = read_to_string_at(&path)?;
    let tf = parse_task_file(&text)?;
    // Reads address the file by its `<id>.md` name; writes address it by
    // the parsed frontmatter id (`save_task`). If a hand-edit lets those
    // diverge, a subsequent load→save (e.g. `move_task`) would write a
    // *second* file and fork the card onto the board. Reject the mismatch
    // loudly instead so the task can never split in two.
    if tf.task.id != id {
        return Err(shelbi_core::Error::IssueIdMismatch {
            requested: id.to_string(),
            found: tf.task.id.clone(),
        });
    }
    Ok(tf)
}

pub fn parse_task_file(text: &str) -> Result<IssueFile> {
    let (front, body) = split_frontmatter(text)
        .ok_or_else(|| shelbi_core::Error::Other("missing frontmatter".into()))?;
    let task: Issue = yaml_serde::from_str(front)?;
    Ok(IssueFile {
        task,
        body: body.to_string(),
        // Filesystem issues have no external-tracker assignees; this field is
        // populated only by the remote-tracker read path.
        tracker_assignees: Vec::new(),
        home: crate::IssueHome::Local,
    })
}

pub fn delete_task(project: &str, id: &str) -> Result<()> {
    let path = task_path(project, id)?;
    if path.exists() {
        fs::remove_file(&path)?;
    }
    Ok(())
}

/// `(mtime, message)` cached per malformed task path. Lazily allocated
/// because `HashMap::new()` isn't `const`, so the outer `Mutex` wraps an
/// `Option` that's populated on first write.
type ParseWarnCache = HashMap<PathBuf, (Option<SystemTime>, String)>;

/// Per-file dedupe cache for the parse/read warnings emitted by
/// [`list_tasks`]. A warning fires only when the cached entry is absent or
/// its `(mtime, message)` differs from what we just observed — so a sidebar
/// that calls `list_tasks` on every refresh tick stops flooding stderr with
/// the same error.
///
/// Entries are removed when a file parses cleanly, when its mtime advances
/// (the user edited it and the warning fires fresh), and when the file
/// disappears from its tasks directory.
static PARSE_WARN_CACHE: Mutex<Option<ParseWarnCache>> = Mutex::new(None);

/// Returns `true` if `(path, mtime, msg)` differs from the cached entry —
/// the caller should emit. Updates the cache to the new tuple as a
/// side-effect so subsequent identical observations are suppressed.
fn should_warn_about_parse(path: &Path, mtime: Option<SystemTime>, msg: &str) -> bool {
    let mut guard = PARSE_WARN_CACHE.lock().unwrap();
    let cache = guard.get_or_insert_with(HashMap::new);
    if let Some((prev_mtime, prev_msg)) = cache.get(path) {
        if *prev_mtime == mtime && prev_msg == msg {
            return false;
        }
    }
    cache.insert(path.to_path_buf(), (mtime, msg.to_string()));
    true
}

/// Drop the cache entry for `path` — used after a successful parse so a
/// future regression on the same file is treated as a fresh warning.
fn forget_parse_warn(path: &Path) {
    if let Ok(mut guard) = PARSE_WARN_CACHE.lock() {
        if let Some(cache) = guard.as_mut() {
            cache.remove(path);
        }
    }
}

/// Prune cache entries inside `dir` whose path wasn't observed in the most
/// recent scan — covers the "file was deleted" recovery so a freshly
/// re-created file with the same error path emits cleanly. Other projects'
/// directories are left untouched.
fn prune_parse_warn(dir: &Path, seen: &HashSet<PathBuf>) {
    if let Ok(mut guard) = PARSE_WARN_CACHE.lock() {
        if let Some(cache) = guard.as_mut() {
            cache.retain(|p, _| p.parent() != Some(dir) || seen.contains(p));
        }
    }
}

/// Every task in the project. Order: column (in [`Column::ALL`] order) then
/// priority ASC. Files that fail to parse are skipped — each per-file
/// warning is deduped via [`PARSE_WARN_CACHE`] so a refresh loop that calls
/// `list_tasks` repeatedly only sees a malformed file's warning once per
/// unchanged state.
pub fn list_tasks(project: &str) -> Result<Vec<IssueFile>> {
    let dir = tasks_dir(project)?;
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        seen.insert(path.clone());
        let mtime = entry.metadata().and_then(|m| m.modified()).ok();
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                let msg = format!(
                    "shelbi: skipping unreadable task file {}: {e}",
                    path.display()
                );
                if should_warn_about_parse(&path, mtime, &msg) {
                    eprintln!("{msg}");
                }
                continue;
            }
        };
        match parse_task_file(&text) {
            Ok(tf) => {
                // Parse succeeded, but the flattened `params` catch-all may
                // hold a misspelled optional field or a non-string extra that
                // silently did nothing. Surface those by name — never drop the
                // card (that would undo the forward-compat tolerance the raw
                // `yaml_serde::Value` params were built for). Deduped through
                // the same per-file cache so a refresh loop doesn't re-flood.
                let diags = tf.task.validate_params();
                if diags.is_empty() {
                    forget_parse_warn(&path);
                } else {
                    let joined = diags
                        .iter()
                        .map(|d| d.to_string())
                        .collect::<Vec<_>>()
                        .join("; ");
                    let msg = format!(
                        "shelbi: task file {} has param issue(s): {joined}",
                        path.display()
                    );
                    if should_warn_about_parse(&path, mtime, &msg) {
                        eprintln!("{msg}");
                    }
                }
                out.push(tf);
            }
            Err(e) => {
                let msg = format!(
                    "shelbi: skipping malformed task file {}: {e}",
                    path.display()
                );
                if should_warn_about_parse(&path, mtime, &msg) {
                    eprintln!("{msg}");
                }
            }
        }
    }
    prune_parse_warn(&dir, &seen);
    // The id tiebreak keeps board order deterministic when priorities
    // collide — without it, ties resolve by `read_dir` order, which the
    // filesystem is free to flap between scans.
    out.sort_by(|a, b| {
        let col_idx = |tf: &IssueFile| tf.task.column.board_order();
        (col_idx(a), a.task.priority, a.task.id.as_str()).cmp(&(
            col_idx(b),
            b.task.priority,
            b.task.id.as_str(),
        ))
    });
    Ok(out)
}

/// Tasks in one column, sorted by priority.
pub fn list_column(project: &str, column: Column) -> Result<Vec<IssueFile>> {
    Ok(list_tasks(project)?
        .into_iter()
        .filter(|tf| tf.task.column == column)
        .collect())
}

/// Map of every task id in `project` to its current column. Used to derive
/// the [blocked](Issue::is_blocked) state without reloading individual files.
pub fn task_columns(project: &str) -> Result<HashMap<String, Column>> {
    Ok(list_tasks(project)?
        .into_iter()
        .map(|tf| (tf.task.id, tf.task.column))
        .collect())
}

/// Tasks ready to start: in [`Column::todo()`], not blocked by any unfinished
/// dependency. Returned in priority order. Both views — the id→column map
/// and the Todo subset — derive from a single [`list_tasks`] pass, so a
/// concurrent task move can't make them disagree mid-call.
pub fn list_ready(project: &str) -> Result<Vec<IssueFile>> {
    let tasks = list_tasks(project)?;
    let columns: HashMap<String, Column> = tasks
        .iter()
        .map(|tf| (tf.task.id.clone(), tf.task.column.clone()))
        .collect();
    Ok(tasks
        .into_iter()
        .filter(|tf| tf.task.column == Column::todo() && !tf.task.is_blocked(&columns))
        .collect())
}

/// Count the **dev-dispatch** workspaces that can absorb a fresh dispatch:
/// declared workspaces that are not `review`-tagged and hold no
/// `active`-category task. A workspace holds a task when a card on the open
/// board names it in `assigned_to`; it counts as occupied only when that card's
/// *workflow-resolved* status category is [`StatusCategory::Active`]
/// ([`BoardOccupancy`]). `review`-tagged slots are excluded from
/// the pool entirely — they never take dev dispatch, so an idle review slot is
/// not spare capacity and a review slot serving a handoff task is not a busy
/// *dev* slot. Neither are workspaces on a machine that is offline
/// ([`tailnet::offline_machines`]). This keeps the heartbeat's `idle_workspaces=` equal to the
/// dev-slot view of `shelbi workspace list`. Surfaced in the heartbeat payload
/// so the orchestrator can tell, at emit time, whether there's spare dev
/// capacity to absorb eligible backlog work.
pub fn idle_workspace_count(project: &Project) -> Result<usize> {
    let busy = BoardOccupancy::read(project)?.busy_slots(None);
    Ok(idle_dev_workspaces(project, &busy))
}

/// The idle dev workspaces of `project` that could start something now: a
/// machine that is offline has none.
fn idle_dev_workspaces(project: &Project, busy: &HashSet<String>) -> usize {
    let offline = tailnet::offline_machines(project);
    idle_dev_workspace_count_from(
        &project.workspaces,
        |w| project.effective_tags(w).contains("review") || offline.contains_key(&w.machine),
        busy,
    )
}

/// Like [`idle_workspace_count`], but read from the daemon-published board
/// index (`read_board_with_cfg`) and **gated on board freshness**. Returns
/// `Some(count)` only when the whole-board read is [`BoardState::Warm`]; `None`
/// when it is stale, cold, or the read failed — the heartbeat then reuses its
/// last warm count rather than trusting a board it can't vouch for. Emitting a
/// `None` here (surfaced as the last-known count, not a fresh 0) is how the
/// count stays *accurate or last-known* through a rate-limit outage instead of
/// silently claiming every worker is free while work is in flight.
///
/// Reads the same source every other poller path uses — the daemon-owned
/// `board-index.json` — rather than this process's per-pane `CachedIssueStore`.
/// In a `shelbi __sidebar` pane nothing else drives that per-process cache, so
/// its in-memory snapshot is perpetually cold/stale and the warm gate never
/// opened (each heartbeat also kicked a pointless background GraphQL refresh
/// into a cache nobody read). The index the daemon keeps warm is the trusted
/// board. A `file_system` board's read is always warm (its snapshot is
/// authoritative), so this returns `Some` for it exactly as before.
pub fn idle_workspace_count_warm(project: &Project) -> Result<Option<usize>> {
    let mut board = match read_board_with_cfg(&project.name, &project.issue_tracker)? {
        BoardState::Warm(board) => board,
        BoardState::Stale(_) | BoardState::Cold => return Ok(None),
    };
    fold_assignment_overlay(&project.name, &project.issue_tracker, &mut board);
    let busy = BoardOccupancy::from_board(project, board).busy_slots(None);
    Ok(Some(idle_dev_workspaces(project, &busy)))
}

/// Pure core of [`idle_workspace_count`]: the dev-pool arithmetic once
/// occupancy is known. Counts declared workspaces that are in the pool
/// (`out_of_pool` reports a `review` tag, via the project's effective tags, or
/// an offline machine) and whose name is not in `busy` (the active-task set
/// from [`BoardOccupancy::busy_slots`]). Split out so unit tests can drive it
/// with in-memory fixtures without touching disk or `SHELBI_HOME`.
///
/// `review`-tagged slots are filtered out of the pool here, not merely out of
/// `busy`: a review slot never takes dev dispatch, so an idle one is not spare
/// capacity (it must not inflate the count) and a serving one is not a busy dev
/// slot (it must not be charged against the dev pool). The result is the
/// dev-slot `N - K` the heartbeat reports and `shelbi workspace list` agrees
/// with, and it stays consistent whether the review slot is idle or serving.
pub fn idle_dev_workspace_count_from(
    workspaces: &[shelbi_core::WorkspaceSpec],
    out_of_pool: impl Fn(&shelbi_core::WorkspaceSpec) -> bool,
    busy: &HashSet<String>,
) -> usize {
    workspaces
        .iter()
        .filter(|w| !out_of_pool(w))
        .filter(|w| !busy.contains(w.name.as_str()))
        .count()
}

/// Validate `depends_on` for a task that is about to be saved. Rejects:
///
/// 1. Self-references.
/// 2. IDs that don't exist in the project.
/// 3. Changes that would introduce a cycle.
///
/// `existing_tasks` should be the full task list before the save. The
/// candidate's own id is taken from `task.id` and excluded from existence
/// checks (allowing this fn to be used for both add and modification).
pub fn validate_depends_on(task: &Issue, existing_tasks: &[IssueFile]) -> Result<()> {
    if task.depends_on.is_empty() {
        return Ok(());
    }

    // Self-reference rejection.
    if task.depends_on.iter().any(|d| d == &task.id) {
        return Err(shelbi_core::Error::DependencyCycle(format!(
            "{} → {}",
            task.id, task.id
        )));
    }

    // Existence check (every dep must already be a task, EXCEPT the candidate
    // itself — which may or may not be in `existing_tasks` depending on whether
    // this is an add or an edit).
    let known: HashSet<&str> = existing_tasks
        .iter()
        .map(|tf| tf.task.id.as_str())
        .collect();
    let missing: Vec<&str> = task
        .depends_on
        .iter()
        .filter(|d| d.as_str() != task.id && !known.contains(d.as_str()))
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        return Err(shelbi_core::Error::UnknownDepends(missing.join(", ")));
    }

    // Cycle detection. Build the dep graph from `existing_tasks` with the
    // candidate's depends_on substituted in (so we catch cycles introduced
    // by this change, not just pre-existing ones). DFS from the candidate.
    let mut graph: HashMap<&str, &[String]> = existing_tasks
        .iter()
        .map(|tf| (tf.task.id.as_str(), tf.task.depends_on.as_slice()))
        .collect();
    graph.insert(task.id.as_str(), task.depends_on.as_slice());

    if let Some(chain) = find_cycle(&graph, task.id.as_str()) {
        return Err(shelbi_core::Error::DependencyCycle(chain.join(" → ")));
    }
    Ok(())
}

/// DFS that returns the offending chain (e.g. `["a", "b", "c", "a"]`) if a
/// cycle is reachable from `start`, otherwise `None`. Iterative to avoid
/// blowing the stack on pathological graphs.
fn find_cycle(graph: &HashMap<&str, &[String]>, start: &str) -> Option<Vec<String>> {
    // Visiting stack with an iteration index so we can backtrack on pop.
    let mut path: Vec<&str> = vec![start];
    let mut on_path: HashSet<&str> = [start].into_iter().collect();
    let mut visited: HashSet<&str> = HashSet::new();
    let mut iter_stack: Vec<usize> = vec![0];

    while let Some(&node) = path.last() {
        let i = *iter_stack.last().unwrap();
        let deps = graph.get(node).copied().unwrap_or(&[]);
        if i < deps.len() {
            let next = deps[i].as_str();
            *iter_stack.last_mut().unwrap() += 1;
            if on_path.contains(next) {
                // Found a cycle. Build the offending chain starting from
                // the first occurrence of `next` in the path.
                let pos = path.iter().position(|p| *p == next).unwrap();
                let mut chain: Vec<String> = path[pos..].iter().map(|s| s.to_string()).collect();
                chain.push(next.to_string());
                return Some(chain);
            }
            if visited.contains(next) {
                continue;
            }
            // Resolve to a stable key in the graph (so &str borrows survive).
            let key = graph.get_key_value(next).map(|(k, _)| *k).unwrap_or(next);
            path.push(key);
            on_path.insert(key);
            iter_stack.push(0);
        } else {
            on_path.remove(node);
            visited.insert(node);
            path.pop();
            iter_stack.pop();
        }
    }
    None
}

/// Move `id` to `new_column`. The task lands at the bottom (priority = N)
/// and the old column gets renumbered contiguous from 0.
///
/// Returns `Some((from, to, workflow))` when the move happened, or `None`
/// when the task was already in `new_column`. The workflow name is the
/// project-aware resolved workflow so callers can hand it straight to
/// [`append_task_event`] without re-reading the task file just to fill the
/// events log line.
pub fn move_task(
    project: &str,
    id: &str,
    new_column: Column,
) -> Result<Option<(Column, Column, String)>> {
    hub_version::ensure_daemon_matches_for_mutation()?;
    // The whole load → count → save → renumber sequence runs under the
    // task lock: two concurrent moves into one column would otherwise
    // both read the same `len()` and land on duplicate priorities.
    let _lock = lock_tasks(project)?;
    let IssueFile { mut task, body, .. } = load_task(project, id)?;
    if task.column == new_column {
        return Ok(None);
    }
    let old_column = task.column.clone();
    let workflow = resolved_task_workflow_name_for_project(project, &task)?;
    let new_priority = list_column(project, new_column.clone())?.len() as u32;
    task.column = new_column.clone();
    task.priority = new_priority;
    task.updated_at = chrono::Utc::now();
    save_task_unlocked(project, &task, &body)?;
    renumber_column_unlocked(project, old_column.clone())?;
    // Renumber the destination too — it repairs duplicate priorities or
    // gaps left behind by older builds (or a crash between the save and
    // the renumber) instead of letting them skew the column forever.
    renumber_column_unlocked(project, new_column.clone())?;
    Ok(Some((old_column, new_column, workflow)))
}

/// Move `id` to `new_column` **and** clear its `assigned_to` in a single
/// locked write. The agent-transition sibling of [`move_task`]: where the
/// forward review handoff leaves the card in `Review` (out of `in_progress`, so
/// the finished workspace's supervisor sees no active task on it), an
/// agent-initiated transition can land the card in an *active* status. If the
/// card kept its stale `assigned_to == <gate-workspace>` there, the poller's
/// pane supervisor would find an in-progress task still owned by the just-closed
/// workspace and relaunch it *on the gate workspace* — exactly the mis-dispatch
/// we must avoid. Clearing the owner as part of the move makes
/// `current_task_for(<gate-workspace>)` return `None`, so the closed pane is
/// left alone and the orchestrator re-dispatches the card fresh onto an
/// appropriate workspace.
///
/// Returns `Some((from, to, workflow))` when the column actually changed (same
/// shape as [`move_task`], so the caller can append a move event), or `None`
/// when the task was already in `new_column` (the owner is still cleared in that
/// case — an idempotent recovery for a card wedged with a stale owner).
pub fn move_task_and_unassign(
    project: &str,
    id: &str,
    new_column: Column,
) -> Result<Option<(Column, Column, String)>> {
    hub_version::ensure_daemon_matches_for_mutation()?;
    let _lock = lock_tasks(project)?;
    let IssueFile { mut task, body, .. } = load_task(project, id)?;
    let old_column = task.column.clone();
    let workflow = resolved_task_workflow_name_for_project(project, &task)?;
    let already_there = old_column == new_column;
    if already_there && task.assigned_to.is_none() {
        return Ok(None);
    }
    task.assigned_to = None;
    if !already_there {
        task.column = new_column.clone();
        task.priority = list_column(project, new_column.clone())?.len() as u32;
    }
    task.updated_at = chrono::Utc::now();
    save_task_unlocked(project, &task, &body)?;
    if already_there {
        // Only the owner was cleared — no column move to renumber or log.
        return Ok(None);
    }
    renumber_column_unlocked(project, old_column.clone())?;
    renumber_column_unlocked(project, new_column.clone())?;
    Ok(Some((old_column, new_column, workflow)))
}

/// Release task `id` back to [`Column::todo()`] and clear its `assigned_to`
/// in a **single** locked write.
///
/// The workspace-teardown path used to unassign (`save_task`) and then move
/// (`move_task`) as two separate writes; a crash between them left the card
/// unowned but still in `in_progress`, and because the recovery scan keys off
/// `assigned_to == <workspace>`, the now-unassigned card was skipped forever
/// (Shelbi ContextStore docs/planning:reviews/adversarial-2026-07/cli-daemon-board.md
/// F18). Folding both mutations into one save closes that
/// window, and clearing the owner even when the card is already in Todo makes
/// the operation an idempotent recovery for a card wedged by the old path.
///
/// Returns the `(from, to, workflow)` triple (as [`move_task`] does) when the
/// column actually changed so the caller can append a move event, or `None`
/// when nothing needed moving.
pub fn release_task_to_todo(project: &str, id: &str) -> Result<Option<(Column, Column, String)>> {
    hub_version::ensure_daemon_matches_for_mutation()?;
    let _lock = lock_tasks(project)?;
    let IssueFile { mut task, body, .. } = load_task(project, id)?;
    let old_column = task.column.clone();
    let workflow = resolved_task_workflow_name_for_project(project, &task)?;
    let already_todo = old_column == Column::todo();
    if already_todo && task.assigned_to.is_none() {
        return Ok(None);
    }
    task.assigned_to = None;
    if !already_todo {
        task.column = Column::todo();
        task.priority = list_column(project, Column::todo())?.len() as u32;
    }
    task.updated_at = chrono::Utc::now();
    save_task_unlocked(project, &task, &body)?;
    if already_todo {
        // Only the owner was cleared — no column move to renumber or log.
        return Ok(None);
    }
    renumber_column_unlocked(project, old_column.clone())?;
    renumber_column_unlocked(project, Column::todo())?;
    Ok(Some((old_column, Column::todo(), workflow)))
}

fn resolved_task_workflow_name_for_project(project: &str, task: &Issue) -> Result<String> {
    Ok(load_project(project)
        .map(|p| resolve_task_workflow_name(&p, task).to_string())
        .unwrap_or_else(|_| task.workflow_or_default().to_string()))
}

// -- parked review tasks -------------------------------------------------------
//
// The "park" marker is how an operator (or the orchestrator) unloads a
// review-column task from its slot and has it STAY unloaded. A review slot is
// re-served on every poll tick by two independent paths — the auto-loader
// ([`shelbi_orchestrator::load::autoload_review_queue`]) fills an idle slot
// from the queued review column, and the stranded-slot resume relaunches a slot
// whose task is still assigned on disk but whose pane died. Without a durable
// "leave this one alone" signal those two paths re-grab a task the moment it is
// cleared, which is the resume+autoload churn loop this whole subsystem fights.
//
// Parking is a per-task marker file under `<project_dir>/parked-review/`. It is
// SET by the deliberate-unload paths (`shelbi workspace stop <review-slot>` and
// `shelbi task unassign` on a review-column task, both via [`park_review_task`])
// and CLEARED by any fresh dispatch/assignment of the task (so a re-served or
// reworked-then-re-handed-off task is never wrongly skipped). A crash or a
// `shelbi quit`+restart sets NO marker, so a genuinely stranded slot still
// resumes — the park marker is exactly what tells an intentional unload apart
// from an unexpected death.

/// Directory of parked-review markers for `project`
/// (`<project_dir>/parked-review/`). Each empty file named `<task-id>` marks a
/// review-column task the operator deliberately unloaded from its slot.
fn parked_review_dir(project: &str) -> Result<PathBuf> {
    Ok(project_dir(project)?.join("parked-review"))
}

/// Marker path for a single parked task. Validates the id so a hostile/synced
/// id can't escape the project's `parked-review/` directory.
fn parked_review_marker_path(project: &str, id: &str) -> Result<PathBuf> {
    validate_task_id(id)?;
    Ok(parked_review_dir(project)?.join(id))
}

/// Mark `id` as parked — the review auto-loader and the stranded-slot resume
/// will leave it alone until it is loaded again. Idempotent.
pub fn set_task_parked(project: &str, id: &str) -> Result<()> {
    let path = parked_review_marker_path(project, id)?;
    ensure_dir(&parked_review_dir(project)?)?;
    atomic_write(&path, b"")
}

/// Clear `id`'s parked marker if present. Idempotent (no marker → `Ok`).
/// Called on any fresh dispatch/assignment so a re-served or reworked task
/// stops being skipped by the auto-loader.
pub fn clear_task_parked(project: &str, id: &str) -> Result<()> {
    let path = parked_review_marker_path(project, id)?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(shelbi_core::Error::Io(e)),
    }
}

/// Is `id` currently parked? A missing marker (or missing directory) → `false`.
pub fn is_task_parked(project: &str, id: &str) -> Result<bool> {
    Ok(parked_review_marker_path(project, id)?.exists())
}

/// The set of parked task ids for `project`. A missing directory → empty set.
/// The auto-loader reads this once per batch to skip parked queued tasks.
pub fn parked_review_tasks(project: &str) -> Result<BTreeSet<String>> {
    let dir = parked_review_dir(project)?;
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(e) => return Err(shelbi_core::Error::Io(e)),
    };
    let mut out = BTreeSet::new();
    for entry in entries {
        let entry = entry.map_err(shelbi_core::Error::Io)?;
        if let Some(name) = entry.file_name().to_str() {
            out.insert(name.to_string());
        }
    }
    Ok(out)
}

/// Unload a review-column task from its slot at the operator's request: clear
/// its `assigned_to` and set its parked marker in one locked write, so the
/// auto-loader and the stranded-slot resume both leave it alone until it is
/// explicitly loaded again. Returns the workspace it was unassigned from (if
/// any) for the caller's message. Safe (and still parks) on an already
/// unassigned task.
pub fn park_review_task(project: &str, id: &str) -> Result<Option<String>> {
    hub_version::ensure_daemon_matches_for_mutation()?;
    let _lock = lock_tasks(project)?;
    let IssueFile { mut task, body, .. } = load_task(project, id)?;
    let was = task.assigned_to.take();
    task.updated_at = Utc::now();
    save_task_unlocked(project, &task, &body)?;
    set_task_parked(project, id)?;
    Ok(was)
}

// -- review-load failure ledger -----------------------------------------------
//
// The review auto-loader ([`shelbi_orchestrator::load::autoload_review_queue`])
// re-derives its whole plan from disk every poll tick — it holds no in-memory
// crash-loop bookkeeping the way the pane supervisor does. So a review-load that
// fails for a durable reason (its branch is checked out in another worktree, say)
// would be re-planned and re-attempted, identically, on every tick forever.
//
// This ledger is the disk-persisted memory that lets the stateless loader back
// off and eventually give up, exactly as the in-memory
// [`shelbi_orchestrator::supervision::SupervisionState`] does for panes. It keys
// per `(task, review-slot)` pair: a per-task JSON file under
// `<project_dir>/review-load-failures/` holds a `{ workspace -> record }` map, so
// one file survives `shelbi reload` / `quit`+restart and the loader reads it back
// on the next fresh tick. The pure backoff/give-up decisions live in
// `shelbi-orchestrator` (which owns the crash-loop constants); this module only
// stores the counters. Records are CLEARED wholesale for a task on any successful
// dispatch/assignment (see [`clear_review_load_failures_for_task`], called beside
// [`clear_task_parked`] from the dispatch primitive), so a slot that recovers is
// never permanently poisoned.

/// One `(task, review-slot)` autoload failure record. Plain counters — the
/// backoff/give-up policy that reads them lives in `shelbi-orchestrator`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewLoadFailure {
    /// Consecutive failed autoload attempts inside the current crash-loop
    /// window. Reset to a fresh count once an attempt lands outside the window.
    pub attempts: u32,
    /// Unix seconds of the most recent failed attempt — the anchor the backoff
    /// and window-pruning are measured from.
    pub last_attempt: i64,
    /// Latched once the give-up line has been emitted for this pair, so the
    /// loader neither re-attempts it nor re-emits the event. Cleared only when
    /// the task loads successfully (which drops the whole per-task file).
    pub gave_up: bool,
}

/// Directory of per-task review-load failure files for `project`
/// (`<project_dir>/review-load-failures/`). Each file is named `<task-id>` and
/// holds the `{ workspace -> `[`ReviewLoadFailure`]` }` map for that task.
fn review_load_failures_dir(project: &str) -> Result<PathBuf> {
    Ok(project_dir(project)?.join("review-load-failures"))
}

/// The failure file for a single task. Validates the id so a hostile/synced id
/// can't escape the project's `review-load-failures/` directory.
fn review_load_failures_file(project: &str, id: &str) -> Result<PathBuf> {
    validate_task_id(id)?;
    Ok(review_load_failures_dir(project)?.join(id))
}

/// Read one task's `{ workspace -> record }` failure map. A missing file (never
/// failed, or cleared on success) → empty map.
fn read_review_load_failures_for(
    project: &str,
    id: &str,
) -> Result<BTreeMap<String, ReviewLoadFailure>> {
    let path = review_load_failures_file(project, id)?;
    match fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| {
            shelbi_core::Error::Other(format!("review-load-failures/{id}: {e}"))
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(shelbi_core::Error::Io(e)),
    }
}

/// The whole ledger: `task-id -> { workspace -> record }`. A missing directory
/// (no failures recorded yet) → empty map. The auto-loader reads this once per
/// batch to suppress pairs still inside their backoff or already given up.
pub fn review_load_failures(
    project: &str,
) -> Result<BTreeMap<String, BTreeMap<String, ReviewLoadFailure>>> {
    let dir = review_load_failures_dir(project)?;
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(shelbi_core::Error::Io(e)),
    };
    let mut out = BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(shelbi_core::Error::Io)?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        // Skip any stray non-task-id file rather than failing the whole read.
        if validate_task_id(&name).is_err() {
            continue;
        }
        let map = read_review_load_failures_for(project, &name)?;
        if !map.is_empty() {
            out.insert(name, map);
        }
    }
    Ok(out)
}

/// Record `rec` for the `(id, workspace)` pair, folding it into the task's
/// failure file (creating it if absent). Overwrites any prior record for that
/// workspace; leaves other workspaces' records for the task untouched.
pub fn record_review_load_failure(
    project: &str,
    id: &str,
    workspace: &str,
    rec: &ReviewLoadFailure,
) -> Result<()> {
    let mut map = read_review_load_failures_for(project, id)?;
    map.insert(workspace.to_string(), rec.clone());
    let path = review_load_failures_file(project, id)?;
    ensure_dir(&review_load_failures_dir(project)?)?;
    let bytes = serde_json::to_vec_pretty(&map)
        .map_err(|e| shelbi_core::Error::Other(format!("review-load-failures/{id}: {e}")))?;
    atomic_write(&path, &bytes)
}

/// Drop every failure record for `id` (removes the task's file). Idempotent
/// (no file → `Ok`). Called on any fresh dispatch/assignment of the task, so a
/// slot that recovers — or a task re-loaded manually — starts from a clean
/// slate and is never permanently suppressed.
pub fn clear_review_load_failures_for_task(project: &str, id: &str) -> Result<()> {
    let path = review_load_failures_file(project, id)?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(shelbi_core::Error::Io(e)),
    }
}

// ---------------------------------------------------------------------------
// Local workspace-assignment overlay
//
// `assigned_to` is ephemeral local routing — which workspace currently owns an
// issue — not durable board state. The filesystem backend stores it inline in
// the task frontmatter, but a remote backend (GitHub) deliberately does NOT
// push assignment to the tracker (plan §3): it is a shelbi-daemon concern, not
// something a github.com viewer should see. So a backend that can't (or won't)
// persist assignment on the remote keeps it here instead — a per-task marker
// file under `<project_dir>/assignments/<id>` holding the workspace name.
//
// This keeps board state on the remote while the active-workspace, conflict,
// and supervision scans (which all read `assigned_to` off a stored issue) still
// recover which workspace owns a card. The filesystem backend never touches
// these — its assignment lives in the frontmatter — so the overlay is exercised
// only by the GitHub (and future remote) backends.

/// Directory of workspace-assignment markers for `project`
/// (`<project_dir>/assignments/`). Each file named `<task-id>` holds the name
/// of the workspace that currently owns the issue.
fn assignments_dir(project: &str) -> Result<PathBuf> {
    Ok(project_dir(project)?.join("assignments"))
}

/// Marker path for a single issue's assignment. Validates the id so a
/// hostile/synced id can't escape the project's `assignments/` directory.
fn assignment_marker_path(project: &str, id: &str) -> Result<PathBuf> {
    validate_task_id(id)?;
    Ok(assignments_dir(project)?.join(id))
}

/// Set (or clear) the local workspace assignment for `id`. `Some(ws)` records
/// the owning workspace; `None` (or an empty name) removes the marker. Used by
/// backends that don't persist `assigned_to` on the remote (GitHub). Idempotent.
pub fn set_task_assignment(project: &str, id: &str, workspace: Option<&str>) -> Result<()> {
    let path = assignment_marker_path(project, id)?;
    match workspace.map(str::trim).filter(|w| !w.is_empty()) {
        Some(ws) => {
            ensure_dir(&assignments_dir(project)?)?;
            atomic_write(&path, ws.as_bytes())
        }
        None => match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(shelbi_core::Error::Io(e)),
        },
    }
}

/// The workspace `id` is assigned to in the local overlay, or `None` when the
/// marker is absent or empty. The single-issue read backends apply on `get`.
pub fn get_task_assignment(project: &str, id: &str) -> Result<Option<String>> {
    let path = assignment_marker_path(project, id)?;
    match fs::read_to_string(&path) {
        Ok(s) => {
            let s = s.trim();
            Ok((!s.is_empty()).then(|| s.to_string()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(shelbi_core::Error::Io(e)),
    }
}

/// Every local assignment for `project` as an `id -> workspace` map. A missing
/// directory → empty map. Backends apply this once per board `list` so a
/// whole-board read doesn't stat a marker file per issue.
pub fn task_assignments(project: &str) -> Result<BTreeMap<String, String>> {
    let dir = assignments_dir(project)?;
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(shelbi_core::Error::Io(e)),
    };
    let mut out = BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(shelbi_core::Error::Io)?;
        let Some(id) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        // The directory is enumerated concurrently with `atomic_write`, which
        // stages each marker under a `<id>.tmp.<pid>.<seq>` sibling before the
        // rename. A bulk read that hands those transient names (or any other
        // stray file) to `get_task_assignment` would fail `validate_task_id`
        // with `InvalidAgentId` mid-write — a spurious, racy error. Only names
        // that are valid task ids can be real markers, so skip everything else.
        if validate_task_id(&id).is_err() {
            continue;
        }
        if let Some(ws) = get_task_assignment(project, &id)? {
            out.insert(id, ws);
        }
    }
    Ok(out)
}

/// Marked-up header the review interface's **Reject** action appends to a
/// task body before bouncing it back for rework. Kept as a `##` section so
/// the next worker reads the feedback as part of the task requirements, not
/// as a mid-task message. `date` is the pre-formatted date the caller
/// stamps (e.g. `2026-07-18`); passed in rather than read from the clock so
/// the formatting is unit-testable.
pub fn format_review_feedback_section(reason: &str, date: &str) -> String {
    format!(
        "\n\n## Review feedback (rejected {date})\n\n{}\n",
        reason.trim()
    )
}

/// **Reject** a task under review: append the reviewer's `reason` to the
/// task body as a [`format_review_feedback_section`] block, then move the
/// card back to the workflow's ready status (`todo` in the default
/// workflow) and clear its `assigned_to` — all in one locked write, so a
/// crash can't leave the card edited-but-not-moved or unowned-but-still-in-
/// review. The freed review workspace is picked up by the poller exactly as
/// on any move out of the review status.
///
/// `date` is the pre-formatted rejection date stamped into the section
/// header (passed in for testability). Returns `Some((from, to, workflow))`
/// when the column changed so the caller can append a move event, mirroring
/// [`move_task`]; `None` only if the task was somehow already in the ready
/// status (the body edit and owner-clear still land).
pub fn reject_review_task(
    project: &str,
    id: &str,
    reason: &str,
    date: &str,
) -> Result<Option<(Column, Column, String)>> {
    // Resolve the ready status the card bounces to from the task's workflow;
    // fall back to the stock `todo` column if the workflow can't be loaded or
    // declares no ready status, so a config hiccup still frees the slot. This
    // read happens outside the write lock — the parametrized helper below takes
    // it — but a racing workflow-config edit only ever moves the target column,
    // which the locked helper then applies atomically.
    let task = load_task(project, id)?.task;
    let ready_column = load_project(project)
        .ok()
        .and_then(|p| load_task_workflow(project, &p, &task).ok())
        .and_then(|wf| wf.ready_status().map(|s| Column::from_status_id(&s.id)))
        .unwrap_or_else(Column::todo);
    reject_review_task_to(project, id, &ready_column, reason, date)
}

/// The lock-holding core of [`reject_review_task`], with the `ready` column
/// resolved by the caller rather than re-derived from the workflow. This is the
/// backend-agnostic shape [`crate::FileSystemStore::reject_review`] delegates to:
/// the [`IssueStore`] seam resolves `ready` from the issue's workflow (mirroring
/// how the accept path resolves its forward target) and hands it in, so the
/// store never has to load the workflow config itself.
pub fn reject_review_task_to(
    project: &str,
    id: &str,
    ready: &Column,
    reason: &str,
    date: &str,
) -> Result<Option<(Column, Column, String)>> {
    hub_version::ensure_daemon_matches_for_mutation()?;
    let _lock = lock_tasks(project)?;
    let IssueFile { mut task, body, .. } = load_task(project, id)?;
    let old_column = task.column.clone();
    let workflow = resolved_task_workflow_name_for_project(project, &task)?;

    let new_body = format!("{}{}", body, format_review_feedback_section(reason, date));

    let already_ready = old_column == *ready;
    task.assigned_to = None;
    if !already_ready {
        task.column = ready.clone();
        task.priority = list_column(project, ready.clone())?.len() as u32;
    }
    task.updated_at = chrono::Utc::now();
    save_task_unlocked(project, &task, &new_body)?;
    if already_ready {
        return Ok(None);
    }
    renumber_column_unlocked(project, old_column.clone())?;
    renumber_column_unlocked(project, ready.clone())?;
    Ok(Some((old_column, ready.clone(), workflow)))
}

/// Re-position `id` to slot `new_priority` within its current column. Other
/// tasks shift to keep the column contiguous from 0.
pub fn set_task_priority(project: &str, id: &str, new_priority: u32) -> Result<()> {
    hub_version::ensure_daemon_matches_for_mutation()?;
    let _lock = lock_tasks(project)?;
    let target = load_task(project, id)?;
    let column = target.task.column;
    let mut col = list_column(project, column)?;
    let from = col
        .iter()
        .position(|tf| tf.task.id == id)
        .ok_or_else(|| shelbi_core::Error::Other(format!("task `{id}` not in its own column?")))?;
    let to = (new_priority as usize).min(col.len().saturating_sub(1));
    if from == to {
        return Ok(());
    }
    let item = col.remove(from);
    col.insert(to, item);
    write_column_order(project, &col)
}

/// Set (or clear) a local issue's merged-column rank ([`Issue::rank`]) under
/// the task lock, bumping `updated_at` like any reorder. A no-op when it is
/// already `rank`. Only a [`SplitStore`] ranks local issues.
pub(crate) fn set_task_rank(project: &str, id: &str, rank: Option<f64>) -> Result<()> {
    hub_version::ensure_daemon_matches_for_mutation()?;
    let _lock = lock_tasks(project)?;
    let mut tf = load_task(project, id)?;
    if !tf.task.set_rank(rank) {
        return Ok(());
    }
    tf.task.updated_at = chrono::Utc::now();
    save_task_unlocked(project, &tf.task, &tf.body)
}

/// Persist only the `branch:` field on task `id`, under the per-project
/// task lock.
///
/// The lock spans the load→mutate→save so a concurrent writer touching a
/// *different* field on the same task can't be clobbered by a stale
/// whole-task write — the lost-update the caller's unlocked
/// `load_task` → mutate → `save_task` would otherwise cause. No-op (and no
/// mtime bump) when the branch already matches, so re-running a dispatch on
/// an already-branched task doesn't churn `updated_at`.
pub fn set_task_branch(project: &str, id: &str, branch: &str) -> Result<()> {
    hub_version::ensure_daemon_matches_for_mutation()?;
    let _lock = lock_tasks(project)?;
    let mut tf = load_task(project, id)?;
    if tf.task.branch.as_deref() == Some(branch) {
        return Ok(());
    }
    tf.task.branch = Some(branch.to_string());
    tf.task.updated_at = chrono::Utc::now();
    save_task_unlocked(project, &tf.task, &tf.body)
}

/// Stamp 0..N priorities onto the ordered slice and persist only the
/// tasks whose priority actually changed. Callers must hold the task
/// lock — the slice is a snapshot, and an unserialized concurrent writer
/// would be clobbered by these saves.
fn write_column_order(project: &str, ordered: &[IssueFile]) -> Result<()> {
    let now = chrono::Utc::now();
    for (i, tf) in ordered.iter().enumerate() {
        let want = i as u32;
        if tf.task.priority == want {
            continue;
        }
        let mut task = tf.task.clone();
        task.priority = want;
        task.updated_at = now;
        save_task_unlocked(project, &task, &tf.body)?;
    }
    Ok(())
}

/// Reload `column`'s tasks, sort by current priority, and renumber 0..N.
pub fn renumber_column(project: &str, column: Column) -> Result<()> {
    let _lock = lock_tasks(project)?;
    renumber_column_unlocked(project, column)
}

/// [`renumber_column`] body without the task lock — for callers that
/// already hold it.
fn renumber_column_unlocked(project: &str, column: Column) -> Result<()> {
    let col = list_column(project, column)?;
    write_column_order(project, &col)
}

// ---------------------------------------------------------------------------
// Helpers

/// Split a string on `^---\n` … `^---\n`. Returns (frontmatter, body).
fn split_frontmatter(s: &str) -> Option<(&str, &str)> {
    let rest = s
        .strip_prefix("---\n")
        .or_else(|| s.strip_prefix("---\r\n"))?;
    // Find closing `---` on its own line.
    let mut search_from = 0usize;
    while let Some(idx) = rest[search_from..].find("\n---") {
        let abs = search_from + idx + 1; // points at the line starting "---"
        let after_dashes = abs + 3;
        let after_byte = rest.as_bytes().get(after_dashes).copied();
        if matches!(after_byte, Some(b'\n') | Some(b'\r') | None) {
            let front = &rest[..abs - 1]; // strip the trailing \n before the closing dashes
                                          // Skip the closing line and its terminator.
            let body_start = match after_byte {
                Some(b'\r') => after_dashes + 2, // \r\n
                Some(b'\n') => after_dashes + 1,
                None => rest.len(),
                _ => after_dashes,
            };
            let body = &rest[body_start.min(rest.len())..];
            return Some((front, body));
        }
        search_from = abs + 3;
    }
    None
}

/// Atomic write: write to a uniquely named temp file in the same dir,
/// then rename over `path`.
///
/// The temp suffix is appended to the full file name — never
/// `with_extension`, which replaces the final extension and collides
/// same-stem files (`a.json` and `a.yaml` would share one temp path). It
/// carries the pid AND a per-process counter so two threads of one
/// process writing the same target (TUI input thread + poller) can't
/// scribble on each other's temp file. A failed write or rename removes
/// its temp file instead of leaving litter.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    atomic_write_as(path, bytes, false)
}

/// [`atomic_write`], to a file only the user can read.
pub fn atomic_write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    atomic_write_as(path, bytes, true)
}

fn atomic_write_as(path: &Path, bytes: &[u8], private: bool) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);

    let dir = path
        .parent()
        .ok_or_else(|| shelbi_core::Error::Other(format!("no parent dir for {path:?}")))?;
    ensure_dir(dir)?;
    let mut tmp_name = path
        .file_name()
        .ok_or_else(|| shelbi_core::Error::Other(format!("no file name in {path:?}")))?
        .to_os_string();
    tmp_name.push(format!(
        ".tmp.{}.{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let tmp = dir.join(tmp_name);
    // Every step names the file it failed on: a bare ENOENT out of a
    // state write is undiagnosable once it bubbles up through a
    // transition's error chain.
    let write_and_rename = || -> Result<()> {
        let mut open = fs::OpenOptions::new();
        open.write(true);
        if private {
            // One left behind keeps the mode it was made with.
            let _ = fs::remove_file(&tmp);
            open.create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
        } else {
            open.create(true).truncate(true);
        }
        let mut f = open.open(&tmp).map_err(|e| annotate_io_error(&tmp, e))?;
        f.write_all(bytes).map_err(|e| annotate_io_error(&tmp, e))?;
        f.sync_all().map_err(|e| annotate_io_error(&tmp, e))?;
        fs::rename(&tmp, path).map_err(|e| annotate_io_error(path, e))?;
        Ok(())
    };
    let result = write_and_rename();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_core::default_project_statuses;

    fn fixture_project(name: &str, override_template: Option<PathBuf>) -> shelbi_core::Project {
        use shelbi_core::*;
        let mut runners = std::collections::BTreeMap::new();
        runners.insert(
            "claude".to_string(),
            AgentRunnerSpec {
                command: "claude".into(),
                flags: vec![],
                prompt_injection: None,
                dialog_signatures: vec![],
                integration: None,
            },
        );
        Project { session: Default::default(),
            name: name.into(),
            label: None,
            display_name: None,
            repo: "r".into(),
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: None,
            machines: vec![Machine {
                name: "hub".into(),
                kind: MachineKind::Local,
                work_dir: "/tmp".into(),
                host: None,
                tags: Vec::new(),
                forward: None,
            }],
            orchestrator: OrchestratorSpec::new("claude"),
            agent_runners: runners,
            editor: None,
            github_url: None,
            workspaces: vec![],
            workspace_poll_interval_secs: 5,
            github_reconcile_interval_secs: 900,
            workspace_permissions_mode: Some("auto".into()),
            workspace_settings_template: override_template,
            zen: ZenConfig::default(),
            heartbeat: HeartbeatConfig::default(),
            git: GitConfig::default(),
            review: ReviewConfig::default(),
            issue_tracker: Default::default(),
            runners: Default::default(),
            agents: Default::default(),
            disk: shelbi_core::DiskConfig::default(),
            detected_shapes: Vec::new(),
            releases: None,
            docs: None,
            changelog: None,
            icon: None,
        }
    }

    /// The review agent's shipped settings deny the edit tools, which is what
    /// carries its no-edit posture to runners that don't read the file; the
    /// developer's don't.
    #[test]
    fn settings_deny_edits_reads_the_review_agents_posture() {
        assert!(settings_deny_edits(DEFAULT_REVIEW_WORKSPACE_SETTINGS_TEMPLATE));
        assert!(!settings_deny_edits(DEFAULT_WORKSPACE_SETTINGS_TEMPLATE));
        assert!(settings_deny_edits(r#"{"permissions":{"deny":["Bash(rm:*)","Write(src/**)"]}}"#));
        assert!(!settings_deny_edits(r#"{"permissions":{"deny":["Bash(rm:*)"],"allow":["Edit"]}}"#));
        assert!(!settings_deny_edits("not json"));
    }

    #[test]
    fn review_load_failures_round_trip_per_pair_and_clear_by_task() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // No failures recorded yet → empty ledger.
        assert!(review_load_failures("p").unwrap().is_empty());

        // Record two pairs for one task and one for another.
        let rec = |attempts, last, gave_up| ReviewLoadFailure {
            attempts,
            last_attempt: last,
            gave_up,
        };
        record_review_load_failure("p", "t-1", "review-1", &rec(2, 100, false)).unwrap();
        record_review_load_failure("p", "t-1", "review-2", &rec(3, 200, true)).unwrap();
        record_review_load_failure("p", "t-2", "review-1", &rec(1, 300, false)).unwrap();

        let all = review_load_failures("p").unwrap();
        assert_eq!(all.get("t-1").unwrap().len(), 2);
        assert_eq!(all["t-1"]["review-1"], rec(2, 100, false));
        assert_eq!(all["t-1"]["review-2"], rec(3, 200, true));
        assert_eq!(all["t-2"]["review-1"], rec(1, 300, false));

        // Re-recording a pair overwrites just that pair, leaving the task's
        // other pair intact.
        record_review_load_failure("p", "t-1", "review-1", &rec(3, 400, true)).unwrap();
        let all = review_load_failures("p").unwrap();
        assert_eq!(all["t-1"]["review-1"], rec(3, 400, true));
        assert_eq!(all["t-1"]["review-2"], rec(3, 200, true));

        // Clearing a task drops all its pairs but leaves other tasks alone.
        clear_review_load_failures_for_task("p", "t-1").unwrap();
        let all = review_load_failures("p").unwrap();
        assert!(!all.contains_key("t-1"));
        assert_eq!(all["t-2"]["review-1"], rec(1, 300, false));

        // Clearing again is idempotent.
        clear_review_load_failures_for_task("p", "t-1").unwrap();

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn workspace_settings_template_path_defaults_under_project_dir() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let p = fixture_project("myapp", None);
        let path = workspace_settings_template_path(&p).unwrap();
        assert_eq!(
            path,
            home.join("projects/myapp/workspace-settings.json.template")
        );
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn workspace_settings_template_path_renames_legacy_file_in_project_dir() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let p = fixture_project("myapp", None);
        let legacy = home.join("projects/myapp/workspace-settings.json");
        ensure_dir(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, r#"{"custom":true}"#).unwrap();
        let path = workspace_settings_template_path(&p).unwrap();
        assert!(!legacy.exists(), "legacy file should be renamed away");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"{"custom":true}"#
        );
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn workspace_settings_template_path_leaves_legacy_when_new_already_exists() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let p = fixture_project("myapp", None);
        let dir = home.join("projects/myapp");
        ensure_dir(&dir).unwrap();
        let legacy = dir.join("workspace-settings.json");
        let renamed = dir.join("workspace-settings.json.template");
        std::fs::write(&legacy, "legacy").unwrap();
        std::fs::write(&renamed, "new").unwrap();
        let _ = workspace_settings_template_path(&p).unwrap();
        // Both files survive; we never overwrite the new one.
        assert_eq!(std::fs::read_to_string(&legacy).unwrap(), "legacy");
        assert_eq!(std::fs::read_to_string(&renamed).unwrap(), "new");
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn state_read_modify_write_preserves_unknown_fields() {
        // Forward-compat (Shelbi ContextStore
        // docs/planning:reviews/adversarial-2026-07/state-persistence.md F6): an *older* binary doing a
        // read-modify-write on `state.json` must not destroy a field a
        // *newer* binary wrote. Here the newer field is `review_rounds`; the
        // old binary flips `workspace_filter` (a known field) and the
        // unknown field has to survive the rewrite.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = state_path("myapp").unwrap();
        ensure_dir(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"zen_mode":"on","review_rounds":3,"future":{"nested":true}}"#,
        )
        .unwrap();

        // A known field is read back correctly, and the unknown ones are
        // parked in `extra`.
        let state = read_state("myapp").unwrap();
        assert_eq!(state.zen_mode, ZenModeState::On);
        assert_eq!(
            state.extra.get("review_rounds"),
            Some(&serde_json::json!(3))
        );

        // Old binary mutates a field it *does* know about.
        set_workspace_filter("myapp", Some("backend")).unwrap();

        // On disk: the mutation landed AND the unknown fields are intact.
        let raw = std::fs::read_to_string(&path).unwrap();
        let disk: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(disk["workspace_filter"], serde_json::json!("backend"));
        assert_eq!(disk["review_rounds"], serde_json::json!(3));
        assert_eq!(disk["future"], serde_json::json!({"nested": true}));
        assert_eq!(disk["zen_mode"], serde_json::json!("on"));

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn default_state_serializes_without_an_extra_block() {
        // The empty catch-all must contribute no keys — a fresh `state.json`
        // stays byte-compatible with the pre-`extra` schema.
        let json = serde_json::to_string(&State::default()).unwrap();
        assert_eq!(json, "{\"zen_mode\":\"off\"}");

        let legacy: State = serde_json::from_str("{\"zen_mode\":\"off\"}").unwrap();
        assert!(!legacy.contextual_greeting_pending);
    }

    #[test]
    fn workspace_settings_template_path_honors_override() {
        let p = fixture_project("myapp", Some(PathBuf::from("/etc/shelbi/p.json")));
        let path = workspace_settings_template_path(&p).unwrap();
        assert_eq!(path, PathBuf::from("/etc/shelbi/p.json"));
    }

    #[test]
    fn workspace_settings_template_path_expands_tilde_in_override() {
        let p = fixture_project("myapp", Some(PathBuf::from("~/custom/p.json")));
        let path = workspace_settings_template_path(&p).unwrap();
        let expected = shelbi_core::home_dir().unwrap().join("custom/p.json");
        assert_eq!(path, expected);
    }

    #[test]
    fn render_workspace_settings_uses_embedded_default_when_file_missing() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        // No template at ~/.shelbi/projects/myapp/workspace-settings.json.template yet.
        let p = fixture_project("myapp", None);
        let rendered = render_workspace_settings(&p).unwrap();
        // The default no longer ships a permissions block — claude's
        // permission mode is passed on the CLI by the spawn path now. What
        // the default DOES ship is the title-state hooks the sidebar
        // poller depends on, as script references under .shelbi/hooks.
        assert!(!rendered.contains("\"permissions\""));
        assert!(!rendered.contains("{{workspace_permissions_mode}}"));
        assert!(rendered.contains(".shelbi/hooks/pane-idle.sh"));
        assert!(rendered.contains(".shelbi/hooks/pane-working.sh"));
        let _: serde_json::Value = serde_json::from_str(&rendered).unwrap();
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn render_workspace_settings_reads_project_template_when_present() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let p = fixture_project("myapp", None);
        let tpl_path = workspace_settings_template_path(&p).unwrap();
        ensure_dir(tpl_path.parent().unwrap()).unwrap();
        std::fs::write(
            &tpl_path,
            r#"{"permissions":{"defaultMode":"{{workspace_permissions_mode}}"},"custom":true}"#,
        )
        .unwrap();
        let rendered = render_workspace_settings(&p).unwrap();
        assert!(rendered.contains("\"custom\":true"));
        assert!(rendered.contains("\"defaultMode\":\"auto\""));
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn render_workspace_settings_substitutes_placeholder_in_custom_template() {
        // Backward compatibility: user-authored templates that still carry
        // the {{workspace_permissions_mode}} placeholder must continue to be
        // substituted, even though the shipped default no longer uses it.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let mut p = fixture_project("myapp", None);
        p.workspace_permissions_mode = Some("bypassPermissions".into());
        let tpl_path = workspace_settings_template_path(&p).unwrap();
        ensure_dir(tpl_path.parent().unwrap()).unwrap();
        std::fs::write(
            &tpl_path,
            r#"{"permissions":{"defaultMode":"{{workspace_permissions_mode}}"}}"#,
        )
        .unwrap();
        let rendered = render_workspace_settings(&p).unwrap();
        assert!(rendered.contains("\"defaultMode\":\"bypassPermissions\""));
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn render_workspace_settings_unset_drops_placeholder_default_mode() {
        // With no `workspace_permissions_mode` configured, a template that still
        // carries the placeholder must NOT write a `defaultMode` the user never
        // chose — the key is dropped so claude falls back to the user's own
        // permissions.defaultMode.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let mut p = fixture_project("myapp", None);
        p.workspace_permissions_mode = None;
        let tpl_path = workspace_settings_template_path(&p).unwrap();
        ensure_dir(tpl_path.parent().unwrap()).unwrap();
        std::fs::write(
            &tpl_path,
            r#"{"permissions":{"defaultMode":"{{workspace_permissions_mode}}"},"custom":true}"#,
        )
        .unwrap();
        let rendered = render_workspace_settings(&p).unwrap();
        assert!(!rendered.contains("{{"), "placeholder must be resolved: {rendered}");
        assert!(!rendered.contains("defaultMode"), "no defaultMode may be written: {rendered}");
        assert!(rendered.contains("\"custom\""), "rest of the template survives: {rendered}");
        // Result must still parse as valid JSON for claude.
        let _: serde_json::Value = serde_json::from_str(&rendered).unwrap();
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn apply_workspace_permissions_mode_leaves_placeholderless_template_untouched() {
        // The shipped default carries no placeholder, so the unset path must
        // return it byte-for-byte (no spurious JSON reserialization).
        let out = apply_workspace_permissions_mode(DEFAULT_WORKSPACE_SETTINGS_TEMPLATE, None);
        assert_eq!(out, DEFAULT_WORKSPACE_SETTINGS_TEMPLATE);
    }

    #[test]
    fn default_workspace_settings_template_contains_hooks_and_is_valid_json() {
        let s = DEFAULT_WORKSPACE_SETTINGS_TEMPLATE;
        // The default no longer carries the {{workspace_permissions_mode}}
        // placeholder — claude's mode is set on the CLI by the spawn path.
        assert!(!s.contains("{{workspace_permissions_mode}}"));
        assert!(!s.contains("defaultMode"));
        assert!(s.contains("Stop"));
        assert!(s.contains("Notification"));
        assert!(s.contains("UserPromptSubmit"));
        assert!(s.contains("PreToolUse"));
        assert!(s.contains(".shelbi/hooks/session-start.sh"));
        assert!(s.contains(".shelbi/hooks/stop.sh"));
        assert!(s.contains(".shelbi/hooks/pane-idle.sh"));
        assert!(s.contains(".shelbi/hooks/pane-blocked.sh"));
        assert!(s.contains(".shelbi/hooks/pane-working.sh"));
        assert!(
            !s.contains(".shelbi/messages/$TASK_ID.tail.d"),
            "hook bodies must live under .shelbi/hooks, not inline in settings.json",
        );
        // The default ships ready to use — no substitution required.
        let _: serde_json::Value =
            serde_json::from_str(s).expect("default template is valid JSON as-shipped");
    }

    /// The bug this self-heal exists for: the agents-workspaces rename
    /// renamed every `{{worker_*}}` placeholder to `{{workspace_*}}`. A
    /// pre-rename template binary materialized into a project still
    /// referenced `{{worker_permissions_mode}}`, which slipped through
    /// the substituter and left an invalid `"defaultMode"` in claude's
    /// settings.json. Verify the shipped default has no surviving
    /// `{{worker_*}}` strings.
    #[test]
    fn default_workspace_settings_template_has_no_legacy_worker_placeholder() {
        assert!(
            !DEFAULT_WORKSPACE_SETTINGS_TEMPLATE.contains("{{worker_"),
            "shipped template carries a pre-rename `{{{{worker_*}}}}` placeholder: {DEFAULT_WORKSPACE_SETTINGS_TEMPLATE}",
        );
    }

    #[test]
    fn default_workspace_settings_template_is_thin_claude_adapter() {
        let v: serde_json::Value =
            serde_json::from_str(DEFAULT_WORKSPACE_SETTINGS_TEMPLATE).unwrap();
        // Commands anchor the hook path with $CLAUDE_PROJECT_DIR so they
        // resolve from any CWD, not just the worktree root, and wrap it in
        // shell double-quotes so a worktree path containing a space survives
        // `/bin/sh` word-splitting. The quotes are literal characters inside
        // the JSON string value, so the parsed command carries them.
        assert_eq!(
            v["hooks"]["SessionStart"][0]["hooks"][0]["command"],
            "\"$CLAUDE_PROJECT_DIR/.shelbi/hooks/session-start.sh\"",
        );
        assert_eq!(
            v["hooks"]["Stop"][0]["hooks"][0]["command"],
            "\"$CLAUDE_PROJECT_DIR/.shelbi/hooks/pane-idle.sh\"",
        );
        assert_eq!(
            v["hooks"]["Stop"][1]["hooks"][0]["command"],
            "\"$CLAUDE_PROJECT_DIR/.shelbi/hooks/stop.sh\"",
        );
    }

    /// Acceptance criterion (a): the shipped default flows through the
    /// substituter without leaving any unresolved `{{…}}` placeholders.
    /// Renders against every `workspace_permissions_mode` value that
    /// could plausibly be configured.
    #[test]
    fn render_workspace_settings_default_has_no_unresolved_placeholders() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        for mode in [
            "auto",
            "acceptEdits",
            "bypassPermissions",
            "default",
            "plan",
        ] {
            let mut p = fixture_project("myapp", None);
            p.workspace_permissions_mode = Some(mode.into());
            let rendered = render_workspace_settings(&p).unwrap();
            assert!(
                !rendered.contains("{{"),
                "mode `{mode}` left an unresolved placeholder: {rendered}",
            );
            // The output must still parse as valid JSON for claude.
            let _: serde_json::Value = serde_json::from_str(&rendered).unwrap();
        }
        std::env::remove_var("SHELBI_HOME");
    }

    /// `shelbi reload` self-heal — file missing → bundled default lands
    /// on disk; outcome reports `Created`.
    #[test]
    fn self_heal_workspace_settings_template_creates_when_missing() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let p = fixture_project("myapp", None);
        let path = workspace_settings_template_path(&p).unwrap();
        assert!(!path.exists());

        let outcome = self_heal_workspace_settings_template(&p).unwrap();
        assert_eq!(outcome, WorkspaceSettingsTemplateOutcome::Created);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            DEFAULT_WORKSPACE_SETTINGS_TEMPLATE
        );
        std::env::remove_var("SHELBI_HOME");
    }

    /// `shelbi reload` self-heal — on-disk template byte-matches the
    /// shipped default → outcome reports `Unchanged` and disk is not
    /// touched.
    #[test]
    fn self_heal_workspace_settings_template_is_noop_when_aligned() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let p = fixture_project("myapp", None);
        let path = workspace_settings_template_path(&p).unwrap();
        ensure_dir(path.parent().unwrap()).unwrap();
        std::fs::write(&path, DEFAULT_WORKSPACE_SETTINGS_TEMPLATE).unwrap();

        let outcome = self_heal_workspace_settings_template(&p).unwrap();
        assert_eq!(outcome, WorkspaceSettingsTemplateOutcome::Unchanged);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            DEFAULT_WORKSPACE_SETTINGS_TEMPLATE
        );
        std::env::remove_var("SHELBI_HOME");
    }

    /// Acceptance criterion (c): the bug-specific case. A project whose
    /// on-disk template still has the pre-rename
    /// `{{worker_permissions_mode}}` placeholder is healed back to the
    /// shipped default, with `had_legacy_placeholder` set so reload can
    /// surface a "we fixed your stale template" line.
    #[test]
    fn self_heal_workspace_settings_template_overwrites_stale_worker_placeholder() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let p = fixture_project("myapp", None);
        let path = workspace_settings_template_path(&p).unwrap();
        ensure_dir(path.parent().unwrap()).unwrap();
        // Mimic the broken on-disk template a pre-rename binary would
        // have materialized into the project.
        std::fs::write(
            &path,
            r#"{"permissions":{"defaultMode":"{{worker_permissions_mode}}"}}"#,
        )
        .unwrap();

        let outcome = self_heal_workspace_settings_template(&p).unwrap();
        assert_eq!(
            outcome,
            WorkspaceSettingsTemplateOutcome::Overwritten {
                had_legacy_placeholder: true
            }
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            DEFAULT_WORKSPACE_SETTINGS_TEMPLATE
        );
        // And the renderer now produces a clean settings.json for claude.
        let rendered = render_workspace_settings(&p).unwrap();
        assert!(!rendered.contains("{{worker_"));
        assert!(!rendered.contains("{{workspace_"));
        std::env::remove_var("SHELBI_HOME");
    }

    /// Divergent on-disk content with no legacy placeholder is still
    /// overwritten by the shipped default — the template is a managed
    /// asset; users who want a custom one use the
    /// `workspace_settings_template` override field. The outcome
    /// reflects that no legacy placeholder was found.
    #[test]
    fn self_heal_workspace_settings_template_overwrites_divergent_content() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let p = fixture_project("myapp", None);
        let path = workspace_settings_template_path(&p).unwrap();
        ensure_dir(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"custom":true}"#).unwrap();

        let outcome = self_heal_workspace_settings_template(&p).unwrap();
        assert_eq!(
            outcome,
            WorkspaceSettingsTemplateOutcome::Overwritten {
                had_legacy_placeholder: false
            }
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            DEFAULT_WORKSPACE_SETTINGS_TEMPLATE
        );
        std::env::remove_var("SHELBI_HOME");
    }

    /// Self-heal must respect the per-project
    /// `workspace_settings_template` override — that path belongs to the
    /// user, not the binary, and we never touch it on reload.
    #[test]
    fn self_heal_workspace_settings_template_skips_when_project_overrides_path() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let custom = home.join("etc/custom-settings.json.template");
        ensure_dir(custom.parent().unwrap()).unwrap();
        std::fs::write(&custom, r#"{"user":"owns this"}"#).unwrap();
        let p = fixture_project("myapp", Some(custom.clone()));

        let outcome = self_heal_workspace_settings_template(&p).unwrap();
        assert_eq!(outcome, WorkspaceSettingsTemplateOutcome::SkippedOverride);
        // User's custom file is untouched.
        assert_eq!(
            std::fs::read_to_string(&custom).unwrap(),
            r#"{"user":"owns this"}"#
        );
        // The default-path location was never created — we stayed out of
        // the way entirely.
        let default_path = home.join("projects/myapp/workspace-settings.json.template");
        assert!(!default_path.exists());
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn frontmatter_split_basic() {
        let s = "---\nfoo: 1\nbar: 2\n---\nhello body\n";
        let (front, body) = split_frontmatter(s).unwrap();
        assert_eq!(front, "foo: 1\nbar: 2");
        assert_eq!(body, "hello body\n");
    }

    /// A body that opens with `---` rules (or holds them) is body text: the
    /// file's own fence ends the frontmatter, and the body round-trips byte for
    /// byte through render and parse.
    #[test]
    fn a_body_of_rules_round_trips_through_the_task_file() {
        let now = chrono::Utc::now();
        let task = Issue {
            id: "t".into(),
            title: "T".into(),
            column: Column::backlog(),
            priority: 0,
            assigned_to: None,
            workflow: None,
            branch: Some("feat/x".into()),
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: now,
            updated_at: now,
            params: Default::default(),
        };
        for body in [
            "---\n\n**Hold in review**\n\n---\n\nUmbrella.\n",
            "---\nlooks: like yaml\n---\nmore\n",
            "---\n",
            "Prose.\n\n---\n\nMore prose.\n---\n",
        ] {
            let tf = IssueFile {
                task: task.clone(),
                body: body.to_string(),
                tracker_assignees: Vec::new(),
                home: crate::IssueHome::Local,
            };
            let back = parse_task_file(&render_task_file(&tf).unwrap()).unwrap();
            assert_eq!(back.body, body);
            assert_eq!(back.task, task, "{body:?}");
        }
    }

    #[test]
    fn frontmatter_no_frontmatter_returns_none() {
        let s = "just a markdown file\n";
        assert!(split_frontmatter(s).is_none());
    }

    // ---- Storage tests ------------------------------------------------
    //
    // These exercise the on-disk task layout via $SHELBI_HOME. The env var
    // is process-wide so tests must serialize on it.

    use crate::test_lock::LOCK as TEST_LOCK;

    fn fresh_home() -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shelbi-state-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn make_task(id: &str, column: Column, priority: u32) -> shelbi_core::Issue {
        let now = chrono::Utc::now();
        shelbi_core::Issue {
            id: id.to_string(),
            title: id.replace('-', " "),
            column,
            priority,
            assigned_to: None,
            workflow: None,
            branch: None,
            pr: None,
            depends_on: Vec::new(),
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: now,
            updated_at: now,
            params: std::collections::BTreeMap::new(),
        }
    }

    fn workspace(name: &str) -> shelbi_core::WorkspaceSpec {
        shelbi_core::WorkspaceSpec {
            name: name.to_string(),
            machine: "local".to_string(),
            tags: Vec::new(),
            slot: None,
        }
    }

    fn busy_set(names: &[&str]) -> HashSet<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn idle_workspace_count_excludes_only_occupied_workspaces() {
        // Four dev workspaces, two of which hold an active-category task. The
        // other two are idle. An occupied name with no matching workspace
        // (a stale assignment to `ghost`) doesn't suppress any real workspace.
        let workspaces = [
            workspace("alpha"),
            workspace("bravo"),
            workspace("charlie"),
            workspace("delta"),
        ];
        let busy = busy_set(&["alpha", "charlie", "ghost"]);
        assert_eq!(
            idle_dev_workspace_count_from(&workspaces, |_| false, &busy),
            2
        );
    }

    #[test]
    fn idle_workspace_count_all_idle_when_nothing_occupied() {
        let workspaces = [workspace("alpha"), workspace("bravo")];
        assert_eq!(
            idle_dev_workspace_count_from(&workspaces, |_| false, &HashSet::new()),
            2
        );
    }

    #[test]
    fn idle_workspace_count_excludes_review_slots_from_the_pool() {
        // A `review`-tagged slot never takes dev dispatch, so it is filtered out
        // of the pool whether it is idle or serving — it neither inflates the
        // count when idle nor is charged against the dev pool when busy. Pool is
        // the two dev slots; `alpha` active → one idle dev slot (`bravo`). The
        // review slot is absent from `busy` (idle) yet still not counted.
        let workspaces = [
            workspace("alpha"),
            workspace("bravo"),
            workspace("review"),
        ];
        let is_review = |w: &shelbi_core::WorkspaceSpec| w.name == "review";
        assert_eq!(
            idle_dev_workspace_count_from(&workspaces, is_review, &busy_set(&["alpha"])),
            1,
            "idle review slot is excluded, not counted idle"
        );
        // Now the review slot is serving (in `busy`): still excluded, and the
        // count is unchanged — no double-charge against the dev pool.
        assert_eq!(
            idle_dev_workspace_count_from(&workspaces, is_review, &busy_set(&["alpha", "review"])),
            1,
            "serving review slot is excluded, not charged against the dev pool"
        );
    }

    #[test]
    fn task_save_load_roundtrip() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let task = make_task("fix-login", Column::todo(), 3);
        save_task("proj", &task, "# Description\n").unwrap();
        let back = load_task("proj", "fix-login").unwrap();
        assert_eq!(back.task.id, "fix-login");
        assert_eq!(back.task.column, Column::todo());
        assert_eq!(back.task.priority, 3);
        assert!(back.body.contains("Description"));
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn welcome_task_scaffold_is_exact_and_idempotent() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        assert!(scaffold_welcome_task("proj").unwrap());
        assert!(!scaffold_welcome_task("proj").unwrap());

        let tasks = list_tasks("proj").unwrap();
        assert_eq!(tasks.len(), 1, "retry must not duplicate the Welcome card");
        let welcome = &tasks[0];
        assert_eq!(welcome.task.id, WELCOME_TASK_ID);
        assert_eq!(welcome.task.title, WELCOME_TASK_TITLE);
        assert_eq!(welcome.task.column, Column::backlog());
        assert_eq!(welcome.task.priority, 0);
        assert_eq!(welcome.body, WELCOME_TASK_BODY);
        assert_eq!(welcome.body.lines().count(), 10);
        for concept in [
            "Backlog to Todo",
            "automatically dispatches",
            "Ctrl+P",
            "safe to delete",
        ] {
            assert!(
                welcome.body.contains(concept),
                "Welcome body must teach `{concept}`: {}",
                welcome.body
            );
        }

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn save_task_rejects_dangerous_branch_override() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // A `branch:` that would inject a git flag or shell metacharacters
        // must be rejected at the write chokepoint — never persisted, so it
        // can never reach `git checkout` / `git worktree add` on a worker.
        let mut task = make_task("evil", Column::todo(), 0);
        task.branch = Some("--upload-pack=touch /tmp/pwn".into());
        assert!(matches!(
            save_task("proj", &task, ""),
            Err(shelbi_core::Error::InvalidBranch(_))
        ));
        // And it truly didn't land on disk.
        assert!(load_task("proj", "evil").is_err());

        // A well-formed namespaced branch still saves fine.
        let mut ok = make_task("good", Column::todo(), 0);
        ok.branch = Some("shelbi/good".into());
        save_task("proj", &ok, "").unwrap();
        assert_eq!(
            load_task("proj", "good").unwrap().task.branch.as_deref(),
            Some("shelbi/good")
        );
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn move_task_renumbers_old_column() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        for (i, id) in ["a", "b", "c"].iter().enumerate() {
            save_task("p", &make_task(id, Column::todo(), i as u32), "").unwrap();
        }
        move_task("p", "b", Column::in_progress()).unwrap();

        let todo = list_column("p", Column::todo()).unwrap();
        let ids: Vec<_> = todo.iter().map(|tf| tf.task.id.as_str()).collect();
        let prios: Vec<_> = todo.iter().map(|tf| tf.task.priority).collect();
        assert_eq!(ids, vec!["a", "c"]);
        assert_eq!(prios, vec![0, 1]); // renumbered

        let wip = list_column("p", Column::in_progress()).unwrap();
        assert_eq!(wip.len(), 1);
        assert_eq!(wip[0].task.id, "b");
        assert_eq!(wip[0].task.priority, 0);
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn release_task_to_todo_clears_owner_and_moves_in_one_write() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let mut task = make_task("t", Column::in_progress(), 0);
        task.assigned_to = Some("worker-1".to_string());
        save_task("p", &task, "").unwrap();

        let moved = release_task_to_todo("p", "t").unwrap();
        assert_eq!(
            moved,
            Some((Column::in_progress(), Column::todo(), "default".into()))
        );

        // Single resulting state: in Todo AND unowned. No window where one
        // mutation landed without the other.
        let after = load_task("p", "t").unwrap().task;
        assert_eq!(after.column, Column::todo());
        assert_eq!(after.assigned_to, None);
        assert!(list_column("p", Column::in_progress()).unwrap().is_empty());

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn release_task_to_todo_is_idempotent_recovery() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // A card already in Todo but still owned (the exact wedge the old
        // unassign-then-move split could leave behind): clear the owner with
        // no move event, and report `None` since the column didn't change.
        let mut task = make_task("t", Column::todo(), 0);
        task.assigned_to = Some("worker-1".to_string());
        save_task("p", &task, "").unwrap();

        assert_eq!(release_task_to_todo("p", "t").unwrap(), None);
        assert_eq!(load_task("p", "t").unwrap().task.assigned_to, None);

        // Fully clean (Todo + unowned) → genuine no-op.
        assert_eq!(release_task_to_todo("p", "t").unwrap(), None);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn park_marker_round_trips_and_clears() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // No marker yet, and no directory → not parked, empty set.
        assert!(!is_task_parked("p", "t").unwrap());
        assert!(parked_review_tasks("p").unwrap().is_empty());

        // Set → present in both the per-task check and the batch listing.
        set_task_parked("p", "t").unwrap();
        assert!(is_task_parked("p", "t").unwrap());
        assert_eq!(
            parked_review_tasks("p").unwrap(),
            std::iter::once("t".to_string()).collect()
        );
        // Idempotent set.
        set_task_parked("p", "t").unwrap();
        assert!(is_task_parked("p", "t").unwrap());

        // Clear → gone; clearing again is a no-op.
        clear_task_parked("p", "t").unwrap();
        assert!(!is_task_parked("p", "t").unwrap());
        clear_task_parked("p", "t").unwrap();
        assert!(parked_review_tasks("p").unwrap().is_empty());

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn park_review_task_unassigns_and_marks_in_one_step() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // A review-column card still pinned to the slot that served it.
        let mut task = make_task("fix-docs", Column::review(), 0);
        task.assigned_to = Some("review".to_string());
        save_task("p", &task, "body").unwrap();

        // Park it: reports the slot it was on, clears the owner, sets the marker
        // — all so neither the auto-loader nor the resume re-grabs it. The card
        // stays in the review column.
        let was = park_review_task("p", "fix-docs").unwrap();
        assert_eq!(was.as_deref(), Some("review"));
        let after = load_task("p", "fix-docs").unwrap().task;
        assert_eq!(after.assigned_to, None);
        assert_eq!(after.column, Column::review());
        assert!(is_task_parked("p", "fix-docs").unwrap());

        // Parking an already-unassigned task still sets the marker (idempotent
        // recovery) and reports no prior slot.
        clear_task_parked("p", "fix-docs").unwrap();
        assert_eq!(park_review_task("p", "fix-docs").unwrap(), None);
        assert!(is_task_parked("p", "fix-docs").unwrap());

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn assignment_overlay_sets_reads_clears_and_lists() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // Absent marker reads as unassigned.
        assert_eq!(get_task_assignment("p", "a").unwrap(), None);
        assert!(task_assignments("p").unwrap().is_empty());

        // Set two, read them back, and see them in the bulk map.
        set_task_assignment("p", "a", Some("alpha")).unwrap();
        set_task_assignment("p", "b", Some("beta")).unwrap();
        assert_eq!(get_task_assignment("p", "a").unwrap().as_deref(), Some("alpha"));
        let all = task_assignments("p").unwrap();
        assert_eq!(all.get("a").map(String::as_str), Some("alpha"));
        assert_eq!(all.get("b").map(String::as_str), Some("beta"));

        // An empty/whitespace workspace clears the marker rather than storing it.
        set_task_assignment("p", "a", Some("   ")).unwrap();
        assert_eq!(get_task_assignment("p", "a").unwrap(), None);

        // Explicit clear is idempotent.
        set_task_assignment("p", "b", None).unwrap();
        set_task_assignment("p", "b", None).unwrap();
        assert_eq!(get_task_assignment("p", "b").unwrap(), None);
        assert!(task_assignments("p").unwrap().is_empty());

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn task_assignments_skips_atomic_write_temp_markers() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // One real marker plus a stray temp sibling shaped exactly like the one
        // `atomic_write` stages mid-rename (`<id>.tmp.<pid>.<seq>`). The temp
        // name is not a valid task id, so a naive bulk read would blow up with
        // `InvalidAgentId`; the enumeration must skip it instead.
        set_task_assignment("p", "real-task", Some("alpha")).unwrap();
        let dir = assignments_dir("p").unwrap();
        atomic_write(&dir.join("real-task.tmp.12345.0"), b"beta").unwrap();
        // A leftover temp for an id that has no committed marker at all.
        atomic_write(&dir.join("ghost.tmp.99999.7"), b"gamma").unwrap();

        let all = task_assignments("p").unwrap();
        assert_eq!(all.get("real-task").map(String::as_str), Some("alpha"));
        assert_eq!(all.len(), 1, "only the valid marker is returned: {all:?}");

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn task_assignments_is_race_safe_against_concurrent_atomic_writes() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // Seed a marker so the directory exists and the bulk read has real work.
        set_task_assignment("p", "seed", Some("alpha")).unwrap();
        ensure_dir(&assignments_dir("p").unwrap()).unwrap();

        // A writer thread hammers `set_task_assignment`, which stages temp files
        // under `assignments/` before each rename. `SHELBI_HOME` is already set
        // process-wide, so the thread inherits it without touching the env.
        // Concurrently the main thread enumerates the overlay; every read must
        // succeed regardless of which transient temp files are visible mid-write.
        let writer = std::thread::spawn(move || {
            for i in 0..200 {
                let id = format!("t{}", i % 8);
                set_task_assignment("p", &id, Some("beta")).unwrap();
            }
        });

        for _ in 0..400 {
            // Must never return Err(InvalidAgentId) even while temps exist.
            task_assignments("p").expect("bulk read stays valid mid-write");
        }
        writer.join().unwrap();

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn render_task_file_matches_the_on_disk_representation() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // A normally-saved task's `render_task_file` output is byte-identical to
        // the file `save_task` wrote — so `shelbi issue show` renders the same
        // text from the store as it used to read from disk, for any backend.
        let mut task = make_task("do-thing", Column::todo(), 0);
        task.branch = Some("jlong/do-thing".to_string());
        let body = "# Do the thing\n\nSome prose.\n";
        save_task("p", &task, body).unwrap();

        let on_disk = read_to_string_at(&task_path("p", "do-thing").unwrap()).unwrap();
        let tf = load_task("p", "do-thing").unwrap();
        assert_eq!(render_task_file(&tf).unwrap(), on_disk);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn format_review_feedback_section_is_a_marked_block() {
        let section = format_review_feedback_section("  fix the null deref  ", "2026-07-18");
        assert!(section.contains("## Review feedback (rejected 2026-07-18)"));
        assert!(section.contains("fix the null deref"));
        // The reason is trimmed and the header is separated from prior body.
        assert!(section.starts_with("\n\n## Review feedback"));
        assert!(!section.contains("  fix"), "reason trimmed: {section:?}");
    }

    #[test]
    fn reject_review_task_appends_feedback_moves_to_todo_and_unassigns() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let mut task = make_task("fix-login", Column::review(), 0);
        task.assigned_to = Some("rev-1".to_string());
        save_task("p", &task, "Original task body.").unwrap();

        let moved =
            reject_review_task("p", "fix-login", "restore the disconnect handler", "2026-07-18")
                .unwrap();
        // No project YAML in this harness → workflow resolves to the default
        // and the ready column falls back to `todo`.
        assert_eq!(
            moved,
            Some((Column::review(), Column::todo(), "default".into()))
        );

        let after = load_task("p", "fix-login").unwrap();
        assert_eq!(after.task.column, Column::todo());
        assert_eq!(after.task.assigned_to, None, "review slot freed");
        // The feedback is baked into the body so the next dispatch sees it as
        // part of the task requirements.
        assert!(after.body.contains("Original task body."));
        assert!(after.body.contains("## Review feedback (rejected 2026-07-18)"));
        assert!(after.body.contains("restore the disconnect handler"));

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn move_task_and_unassign_moves_and_clears_owner_in_one_write() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // A review-gate agent bounces its task from Review back to InProgress:
        // the card must land in the active column AND lose its owner so the
        // just-closed gate workspace isn't seen as still holding active work.
        let mut task = make_task("t", Column::review(), 0);
        task.assigned_to = Some("review-1".to_string());
        save_task("p", &task, "").unwrap();

        let moved = move_task_and_unassign("p", "t", Column::in_progress()).unwrap();
        assert_eq!(
            moved,
            Some((Column::review(), Column::in_progress(), "default".into()))
        );

        let after = load_task("p", "t").unwrap().task;
        assert_eq!(after.column, Column::in_progress());
        assert_eq!(after.assigned_to, None);
        assert!(list_column("p", Column::review()).unwrap().is_empty());

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn move_task_and_unassign_is_idempotent_when_already_there() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // Already in the target column but still owned: clear the owner with no
        // move event, reporting `None` since the column didn't change.
        let mut task = make_task("t", Column::in_progress(), 0);
        task.assigned_to = Some("review-1".to_string());
        save_task("p", &task, "").unwrap();

        assert_eq!(
            move_task_and_unassign("p", "t", Column::in_progress()).unwrap(),
            None
        );
        assert_eq!(load_task("p", "t").unwrap().task.assigned_to, None);

        // Fully clean (already there + unowned) → genuine no-op.
        assert_eq!(
            move_task_and_unassign("p", "t", Column::in_progress()).unwrap(),
            None
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn traversal_task_ids_are_rejected_and_touch_nothing_outside_tasks_dir() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // A real task (so the tasks dir exists) plus a sentinel one level up
        // in the project dir — exactly what `../handoff` would resolve onto.
        save_task("p", &make_task("keep", Column::todo(), 0), "").unwrap();
        let sentinel = project_dir("p").unwrap().join("handoff.md");
        std::fs::write(&sentinel, "precious").unwrap();

        for bad in ["../handoff", "../../other/tasks/foo", "a/b", "..", "x/../y"] {
            // The chokepoint itself refuses to build the path.
            assert!(
                matches!(
                    task_path("p", bad),
                    Err(shelbi_core::Error::InvalidAgentId(_))
                ),
                "task_path should reject `{bad}`"
            );
            // Every read/move/delete handler inherits the rejection.
            assert!(
                load_task("p", bad).is_err(),
                "load_task should reject `{bad}`"
            );
            assert!(
                delete_task("p", bad).is_err(),
                "delete_task should reject `{bad}`"
            );
            assert!(
                move_task("p", bad, Column::in_progress()).is_err(),
                "move_task should reject `{bad}`"
            );
        }

        // Nothing outside the tasks dir was read, moved, or removed.
        assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "precious");
        assert!(task_path("p", "keep").unwrap().exists());
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn traversal_project_names_are_rejected_at_chokepoint() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        for bad in ["../evil", "..", "a/b", ""] {
            assert!(
                matches!(
                    project_dir(bad),
                    Err(shelbi_core::Error::InvalidProjectName(_))
                ),
                "project_dir should reject `{bad}`"
            );
            assert!(tasks_dir(bad).is_err(), "tasks_dir should reject `{bad}`");
            assert!(state_path(bad).is_err(), "state_path should reject `{bad}`");
        }
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn frontmatter_id_mismatch_cannot_fork_into_two_cards() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // Hand-edit the frontmatter id so it no longer matches the filename
        // (`fix-login.md`) — the F8 fork trigger.
        save_task("p", &make_task("fix-login", Column::todo(), 0), "").unwrap();
        let path = task_path("p", "fix-login").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let forged = text.replace("id: fix-login", "id: fix-auth");
        assert!(
            forged.contains("id: fix-auth"),
            "sanity: id line was rewritten"
        );
        std::fs::write(&path, &forged).unwrap();

        // Loading by the filename stem is rejected rather than silently
        // accepted, so a following save can't write a second `fix-auth.md`.
        assert!(matches!(
            load_task("p", "fix-login"),
            Err(shelbi_core::Error::IssueIdMismatch { .. })
        ));
        assert!(
            move_task("p", "fix-login", Column::in_progress()).is_err(),
            "move must not fork the card"
        );

        // Exactly one task file remains — the board can't show two cards.
        let md_count = std::fs::read_dir(tasks_dir("p").unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("md"))
            .count();
        assert_eq!(md_count, 1, "no fork: still one task file on disk");
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn set_priority_reorders_within_column() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        for (i, id) in ["a", "b", "c", "d"].iter().enumerate() {
            save_task("p", &make_task(id, Column::backlog(), i as u32), "").unwrap();
        }
        // Move 'd' to slot 1 → expected order: a, d, b, c
        set_task_priority("p", "d", 1).unwrap();
        let col = list_column("p", Column::backlog()).unwrap();
        let ids: Vec<_> = col.iter().map(|tf| tf.task.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "d", "b", "c"]);
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn set_task_branch_persists_only_the_branch_field() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        save_task("p", &make_task("t", Column::todo(), 0), "# body\n").unwrap();

        set_task_branch("p", "t", "shelbi/t").unwrap();
        let back = load_task("p", "t").unwrap();
        assert_eq!(back.task.branch.as_deref(), Some("shelbi/t"));
        // Body and other fields survive the targeted write.
        assert_eq!(back.body, "# body\n");
        assert_eq!(back.task.column, Column::todo());
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn set_task_branch_is_a_noop_when_unchanged() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let mut task = make_task("t", Column::todo(), 0);
        task.branch = Some("shelbi/t".into());
        save_task("p", &task, "").unwrap();

        let before = std::fs::metadata(task_path("p", "t").unwrap())
            .unwrap()
            .modified()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        set_task_branch("p", "t", "shelbi/t").unwrap();
        let after = std::fs::metadata(task_path("p", "t").unwrap())
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(before, after, "no-op set-branch must not rewrite the file");
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn set_task_branch_does_not_clobber_a_concurrent_field_change() {
        // Models the lost-update F6 fixes: another writer moved the task to
        // a new column *after* a caller loaded it. A targeted set-branch
        // must re-read under the lock and preserve that column rather than
        // writing back a stale whole-task snapshot.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        save_task("p", &make_task("t", Column::todo(), 0), "").unwrap();

        // Concurrent writer flips the column.
        move_task("p", "t", Column::in_progress()).unwrap();

        // Targeted set-branch (as if from a caller holding a pre-move read).
        set_task_branch("p", "t", "shelbi/t").unwrap();

        let back = load_task("p", "t").unwrap();
        assert_eq!(back.task.branch.as_deref(), Some("shelbi/t"));
        assert_eq!(
            back.task.column,
            Column::in_progress(),
            "the concurrent column change must survive the set-branch"
        );
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn lock_dashboard_serializes_concurrent_holders() {
        // A lock-contention fixture for the `ensure_dashboard` race (F11):
        // two threads that each grab `lock_dashboard` for the same project
        // must never hold the guard at the same instant. We detect overlap
        // with a shared "in critical section" flag — if the flock didn't
        // serialize, both threads would observe it set.
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;

        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        // Materialize the project dir so both threads lock the same inode.
        std::fs::create_dir_all(project_dir("proj").unwrap()).unwrap();

        let in_cs = Arc::new(AtomicBool::new(false));
        let overlaps = Arc::new(AtomicUsize::new(0));
        let acquisitions = Arc::new(AtomicUsize::new(0));

        let handles: Vec<_> = (0..2)
            .map(|_| {
                let in_cs = Arc::clone(&in_cs);
                let overlaps = Arc::clone(&overlaps);
                let acquisitions = Arc::clone(&acquisitions);
                std::thread::spawn(move || {
                    for _ in 0..20 {
                        let _guard = lock_dashboard("proj").unwrap();
                        acquisitions.fetch_add(1, Ordering::SeqCst);
                        // If another holder is already inside, the lock failed.
                        if in_cs.swap(true, Ordering::SeqCst) {
                            overlaps.fetch_add(1, Ordering::SeqCst);
                        }
                        // Widen the window so an unserialized race is caught.
                        std::thread::yield_now();
                        in_cs.store(false, Ordering::SeqCst);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }

        assert_eq!(
            overlaps.load(Ordering::SeqCst),
            0,
            "two lock_dashboard holders were inside the critical section at once"
        );
        assert_eq!(acquisitions.load(Ordering::SeqCst), 40);
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn lock_project_scaffold_serializes_registration_transactions() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::Arc;

        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let in_cs = Arc::new(AtomicBool::new(false));
        let overlaps = Arc::new(AtomicUsize::new(0));
        let acquisitions = Arc::new(AtomicUsize::new(0));
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let in_cs = Arc::clone(&in_cs);
                let overlaps = Arc::clone(&overlaps);
                let acquisitions = Arc::clone(&acquisitions);
                std::thread::spawn(move || {
                    for _ in 0..20 {
                        let _guard = lock_project_scaffold().unwrap();
                        acquisitions.fetch_add(1, Ordering::SeqCst);
                        if in_cs.swap(true, Ordering::SeqCst) {
                            overlaps.fetch_add(1, Ordering::SeqCst);
                        }
                        std::thread::yield_now();
                        in_cs.store(false, Ordering::SeqCst);
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }

        assert_eq!(
            overlaps.load(Ordering::SeqCst),
            0,
            "two project scaffold transactions overlapped"
        );
        assert_eq!(acquisitions.load(Ordering::SeqCst), 40);
        assert!(projects_dir().unwrap().join("scaffold.lock").is_file());
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn lock_workspace_rejects_names_with_separators() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        assert!(lock_workspace("p", "../evil").is_err());
        assert!(lock_workspace("p", "a/b").is_err());
        assert!(lock_workspace("p", "").is_err());
        // A well-formed name yields a guard (dropped immediately here).
        assert!(lock_workspace("p", "alice").is_ok());
        std::env::remove_var("SHELBI_HOME");
    }

    fn make_task_with_deps(
        id: &str,
        column: Column,
        priority: u32,
        deps: &[&str],
    ) -> shelbi_core::Issue {
        let mut t = make_task(id, column, priority);
        t.depends_on = deps.iter().map(|s| s.to_string()).collect();
        t
    }

    #[test]
    fn validate_depends_on_rejects_missing_id() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        save_task("p", &make_task("a", Column::todo(), 0), "").unwrap();
        let existing = list_tasks("p").unwrap();
        let candidate = make_task_with_deps("b", Column::todo(), 1, &["a", "ghost"]);
        let err = validate_depends_on(&candidate, &existing).unwrap_err();
        assert!(matches!(err, shelbi_core::Error::UnknownDepends(_)));
        assert!(err.to_string().contains("ghost"));
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn validate_depends_on_accepts_valid_chain() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        save_task("p", &make_task("a", Column::done(), 0), "").unwrap();
        save_task(
            "p",
            &make_task_with_deps("b", Column::todo(), 0, &["a"]),
            "",
        )
        .unwrap();
        let existing = list_tasks("p").unwrap();
        let candidate = make_task_with_deps("c", Column::todo(), 1, &["b"]);
        validate_depends_on(&candidate, &existing).unwrap();
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn list_tasks_surfaces_param_issues_without_dropping_the_card() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // A clean task and a hand-edited one carrying a numeric extra
        // (`retries: 2`). save_task creates the tasks dir; we then write the
        // suspect file's frontmatter directly, the way a human edit would.
        save_task("p", &make_task("clean", Column::todo(), 0), "").unwrap();
        let dir = tasks_dir("p").unwrap();
        let now = "2026-06-19T00:00:00Z";
        let suspect = format!(
            "---\nid: numeric\ntitle: Numeric\ncolumn: todo\npriority: 1\n\
             created_at: {now}\nupdated_at: {now}\nretries: 2\n---\nbody\n"
        );
        std::fs::write(dir.join("numeric.md"), suspect).unwrap();

        // Both cards load — the numeric extra is a diagnostic, not a drop.
        let ids: Vec<String> = list_tasks("p")
            .unwrap()
            .into_iter()
            .map(|tf| tf.task.id)
            .collect();
        assert!(ids.contains(&"clean".to_string()));
        assert!(
            ids.contains(&"numeric".to_string()),
            "the numeric-extra card must still load; forward-compat, not a drop"
        );

        // And the offending field is nameable via the public lint.
        let tf = load_task("p", "numeric").unwrap();
        let diags = tf.task.validate_params();
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].field(), "retries");
        assert!(diags[0].is_error());

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn validate_depends_on_rejects_self_reference() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        save_task("p", &make_task("a", Column::todo(), 0), "").unwrap();
        let existing = list_tasks("p").unwrap();
        let candidate = make_task_with_deps("a", Column::todo(), 0, &["a"]);
        let err = validate_depends_on(&candidate, &existing).unwrap_err();
        assert!(matches!(err, shelbi_core::Error::DependencyCycle(_)));
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn validate_depends_on_detects_cycle() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        // Existing chain: c → b → a (c depends on b, b depends on a).
        // Closing the loop with a → c should be rejected.
        save_task("p", &make_task("a", Column::todo(), 0), "").unwrap();
        save_task(
            "p",
            &make_task_with_deps("b", Column::todo(), 1, &["a"]),
            "",
        )
        .unwrap();
        save_task(
            "p",
            &make_task_with_deps("c", Column::todo(), 2, &["b"]),
            "",
        )
        .unwrap();
        let existing = list_tasks("p").unwrap();
        let candidate = make_task_with_deps("a", Column::todo(), 0, &["c"]);
        let err = validate_depends_on(&candidate, &existing).unwrap_err();
        match err {
            shelbi_core::Error::DependencyCycle(chain) => {
                // Chain should mention a, b, c.
                for id in ["a", "b", "c"] {
                    assert!(chain.contains(id), "chain={chain} missing {id}");
                }
            }
            other => panic!("expected cycle, got {other:?}"),
        }
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn list_ready_filters_blocked_todos() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        save_task("p", &make_task("done-a", Column::done(), 0), "").unwrap();
        save_task("p", &make_task("inprog-b", Column::in_progress(), 0), "").unwrap();
        save_task(
            "p",
            &make_task_with_deps("free", Column::todo(), 0, &["done-a"]),
            "",
        )
        .unwrap();
        save_task(
            "p",
            &make_task_with_deps("blocked", Column::todo(), 1, &["inprog-b"]),
            "",
        )
        .unwrap();
        save_task("p", &make_task("no-deps", Column::todo(), 2), "").unwrap();
        let ready = list_ready("p").unwrap();
        let ids: Vec<_> = ready.iter().map(|tf| tf.task.id.as_str()).collect();
        assert_eq!(ids, vec!["free", "no-deps"]);
        std::env::remove_var("SHELBI_HOME");
    }

    // ---- state.json --------------------------------------------------------

    #[test]
    fn state_defaults_when_file_is_missing() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let s = read_state("p").unwrap();
        assert_eq!(s, State::default());
        assert_eq!(s.zen_mode, ZenModeState::Off);
        assert!(s.zen_orchestrator_alive_at.is_none());
        assert!(!s.contextual_greeting_pending);
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn contextual_greeting_claim_is_one_shot_and_project_scoped() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        assert!(!claim_contextual_greeting("alpha").unwrap());
        arm_contextual_greeting("alpha").unwrap();
        arm_contextual_greeting("bravo").unwrap();

        assert!(claim_contextual_greeting("alpha").unwrap());
        assert!(!claim_contextual_greeting("alpha").unwrap());
        assert!(read_state("bravo").unwrap().contextual_greeting_pending);
        assert!(claim_contextual_greeting("bravo").unwrap());
        assert!(!claim_contextual_greeting("bravo").unwrap());

        assert!(!read_state("alpha").unwrap().contextual_greeting_pending);
        assert!(!read_state("bravo").unwrap().contextual_greeting_pending);
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn state_round_trips_through_disk() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let original = State {
            zen_mode: ZenModeState::On,
            zen_orchestrator_alive_at: Some("2026-06-19T12:34:56Z".parse::<DateTime<Utc>>().unwrap()),
            ..State::default()
        };
        write_state("p", &original).unwrap();
        let back = read_state("p").unwrap();
        assert_eq!(back, original);
        // The heartbeat serializes under its stable legacy on-disk key —
        // NOT the Rust field name — for mixed-version safety (see the field's
        // doc comment). The renderers read it as a liveness time, not a crash.
        let on_disk = std::fs::read_to_string(state_path("p").unwrap()).unwrap();
        assert!(
            on_disk.contains("\"zen_last_crashed_at\""),
            "on-disk key must stay `zen_last_crashed_at`: {on_disk}"
        );
        assert!(
            !on_disk.contains("zen_orchestrator_alive_at"),
            "Rust field name must never leak to disk: {on_disk}"
        );
        // Second round-trip is byte-stable.
        let first = std::fs::read(state_path("p").unwrap()).unwrap();
        write_state("p", &back).unwrap();
        let second = std::fs::read(state_path("p").unwrap()).unwrap();
        assert_eq!(first, second);
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn state_omits_missing_crashed_at() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let s = State {
            zen_mode: ZenModeState::On,
            zen_orchestrator_alive_at: None,
            ..State::default()
        };
        write_state("p", &s).unwrap();
        let on_disk = std::fs::read_to_string(state_path("p").unwrap()).unwrap();
        // The real on-disk key is `zen_last_crashed_at` (the Rust field renames
        // to it); `skip_serializing_if` must omit it entirely when `None`.
        assert!(!on_disk.contains("zen_last_crashed_at"));
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn state_zen_mode_serializes_as_lowercase_string() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        for (mode, expect) in [
            (ZenModeState::Off, "\"off\""),
            (ZenModeState::Paused, "\"paused\""),
            (ZenModeState::On, "\"on\""),
        ] {
            let s = State {
                zen_mode: mode,
                zen_orchestrator_alive_at: None,
                ..State::default()
            };
            write_state("p", &s).unwrap();
            let on_disk = std::fs::read_to_string(state_path("p").unwrap()).unwrap();
            assert!(on_disk.contains(expect), "{mode:?} → {on_disk}");
            let back = read_state("p").unwrap();
            assert_eq!(back.zen_mode, mode);
        }
        std::env::remove_var("SHELBI_HOME");
    }

    // ---- kanban column overrides -----------------------------------------

    #[test]
    fn set_kanban_column_override_round_trips_and_clears() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // Setting an override persists under the composed
        // workflow:status_id key so two workflows with the same status
        // id stay distinct.
        set_kanban_column_override(
            "p",
            "default",
            "in-progress",
            Some(KanbanColumnOverride::Collapsed),
        )
        .unwrap();
        set_kanban_column_override(
            "p",
            "design-review",
            "in-progress",
            Some(KanbanColumnOverride::Expanded),
        )
        .unwrap();
        let s = read_state("p").unwrap();
        assert_eq!(
            s.kanban_column_overrides
                .get("default:in-progress")
                .copied(),
            Some(KanbanColumnOverride::Collapsed)
        );
        assert_eq!(
            s.kanban_column_overrides
                .get("design-review:in-progress")
                .copied(),
            Some(KanbanColumnOverride::Expanded)
        );

        // Clearing removes the entry without touching siblings.
        set_kanban_column_override("p", "default", "in-progress", None).unwrap();
        let s = read_state("p").unwrap();
        assert!(!s
            .kanban_column_overrides
            .contains_key("default:in-progress"));
        assert!(s
            .kanban_column_overrides
            .contains_key("design-review:in-progress"));

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn state_omits_empty_kanban_column_overrides() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        write_state("p", &State::default()).unwrap();
        let on_disk = std::fs::read_to_string(state_path("p").unwrap()).unwrap();
        assert!(
            !on_disk.contains("kanban_column_overrides"),
            "empty overrides map must be skipped; got {on_disk}",
        );
        std::env::remove_var("SHELBI_HOME");
    }

    // ---- crash recovery ---------------------------------------------------

    #[test]
    fn zen_heartbeat_writes_timestamp_into_state() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        zen_heartbeat("p").unwrap();
        let s = read_state("p").unwrap();
        let ts = s
            .zen_orchestrator_alive_at
            .expect("heartbeat should set the timestamp");
        // Newly written timestamp should be within the last few seconds.
        let age = (Utc::now() - ts).num_seconds().abs();
        assert!(age < 5, "heartbeat timestamp suspiciously old: {age}s");
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn zen_clear_crash_removes_timestamp_idempotently() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        zen_heartbeat("p").unwrap();
        assert!(read_state("p").unwrap().zen_orchestrator_alive_at.is_some());
        zen_clear_crash("p").unwrap();
        assert!(read_state("p").unwrap().zen_orchestrator_alive_at.is_none());
        // Second call on an already-clean state is a no-op.
        zen_clear_crash("p").unwrap();
        assert!(read_state("p").unwrap().zen_orchestrator_alive_at.is_none());
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn record_orchestrator_crash_writes_file_and_stamps_pointer() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let crash = OrchestratorCrash {
            reason: "signal:SIGHUP".into(),
            output_tail: "panic: boom\nat frame 1\n".into(),
            self_heal_ran: true,
        };
        let path = record_orchestrator_crash("p", &crash).unwrap();

        // File exists under the project's crashes/ dir and carries the fields.
        assert!(path.starts_with(crash_records_dir("p").unwrap()));
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("reason: signal:SIGHUP"), "body: {body}");
        assert!(
            body.contains("config_self_heal_this_boot: true"),
            "body: {body}"
        );
        assert!(body.contains("panic: boom"), "body: {body}");

        // State pointer now names the record, and a real crash time is
        // stamped alongside it (distinct from the liveness heartbeat).
        let s = read_state("p").unwrap();
        let ptr = s
            .orchestrator_last_crash_record
            .as_deref()
            .expect("pointer must be set");
        assert_eq!(ptr, path.to_string_lossy());
        let crashed_at = s
            .orchestrator_last_crashed_at
            .expect("crash time must be stamped");
        assert!(
            (Utc::now() - crashed_at).num_seconds().abs() < 5,
            "crash time should be ~now: {crashed_at}"
        );
        // The display time honors the explicit field.
        assert_eq!(orchestrator_crash_display_time(&s), Some(crashed_at));

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn crash_display_time_falls_back_to_record_filename() {
        // An install whose crash record predates the dedicated
        // `orchestrator_last_crashed_at` field still reports a real crash
        // time, parsed from the record's filename stamp.
        let state = State {
            orchestrator_last_crash_record: Some(
                "/x/.shelbi/projects/p/crashes/20260915T052015-092995000.md".into(),
            ),
            orchestrator_last_crashed_at: None,
            ..State::default()
        };
        let got = orchestrator_crash_display_time(&state).expect("should parse filename stamp");
        assert_eq!(got.to_rfc3339(), "2026-09-15T05:20:15+00:00");
    }

    #[test]
    fn crash_display_time_is_none_without_a_record() {
        // A live heartbeat must NOT surface as a crash time — this is the
        // bug the field split fixes.
        let state = State {
            zen_orchestrator_alive_at: Some(Utc::now()),
            orchestrator_last_crash_record: None,
            orchestrator_last_crashed_at: None,
            ..State::default()
        };
        assert_eq!(orchestrator_crash_display_time(&state), None);
    }

    #[test]
    fn crash_display_time_ignores_unparseable_record_name() {
        let state = State {
            orchestrator_last_crash_record: Some("/x/crashes/not-a-stamp.md".into()),
            orchestrator_last_crashed_at: None,
            ..State::default()
        };
        assert_eq!(orchestrator_crash_display_time(&state), None);
    }

    #[test]
    fn on_disk_heartbeat_key_loads_into_renamed_field() {
        // The heartbeat lives on disk under `zen_last_crashed_at` (the stable
        // legacy key). The renamed Rust field must load it — and crucially,
        // a state.json that ALSO carries unrelated unknown keys (the shape a
        // mixed-version fleet produces via `#[serde(flatten)] extra`) must
        // load without error: no duplicate-field rejection, and the unknown
        // keys survive in `extra` for an old binary to round-trip.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let path = state_path("p").unwrap();
        ensure_dir(path.parent().unwrap()).unwrap();
        atomic_write(
            &path,
            br#"{"zen_mode":"on","zen_last_crashed_at":"2026-06-19T12:34:56Z","some_future_key":{"nested":true},"another_unknown":42}"#,
        )
        .unwrap();
        let s = read_state("p").unwrap();
        assert_eq!(
            s.zen_orchestrator_alive_at,
            Some("2026-06-19T12:34:56Z".parse::<DateTime<Utc>>().unwrap())
        );
        // Unknown keys are preserved untouched for cross-version round-trips.
        assert_eq!(
            s.extra.get("some_future_key"),
            Some(&serde_json::json!({"nested": true}))
        );
        assert_eq!(
            s.extra.get("another_unknown"),
            Some(&serde_json::json!(42))
        );
        // And the known heartbeat key must NOT land in `extra`.
        assert!(!s.extra.contains_key("zen_last_crashed_at"));
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn record_orchestrator_crash_notes_missing_output_tail() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let crash = OrchestratorCrash {
            reason: "exit:139".into(),
            output_tail: "   \n".into(), // whitespace-only == unavailable
            self_heal_ran: false,
        };
        let path = record_orchestrator_crash("p", &crash).unwrap();
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("(unavailable"), "body: {body}");

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn crash_recovery_reports_no_crash_when_timestamp_unset() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        write_state(
            "p",
            &State {
                zen_mode: ZenModeState::On,
                zen_orchestrator_alive_at: None,
                ..State::default()
            },
        )
        .unwrap();
        assert_eq!(
            zen_check_crash_recovery("p").unwrap(),
            ZenCrashRecovery::NoCrash
        );
        // Mode untouched.
        assert_eq!(read_state("p").unwrap().zen_mode, ZenModeState::On);
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn crash_recovery_auto_disables_when_recent_crash_and_zen_on() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let crashed_at = Utc::now() - chrono::Duration::minutes(5);
        write_state(
            "p",
            &State {
                zen_mode: ZenModeState::On,
                zen_orchestrator_alive_at: Some(crashed_at),
                ..State::default()
            },
        )
        .unwrap();
        match zen_check_crash_recovery("p").unwrap() {
            ZenCrashRecovery::AutoDisabled { crashed_at: got } => {
                assert_eq!(got, crashed_at);
            }
            other => panic!("expected AutoDisabled, got {other:?}"),
        }
        let s = read_state("p").unwrap();
        assert_eq!(s.zen_mode, ZenModeState::Off);
        assert!(
            s.zen_orchestrator_alive_at.is_none(),
            "signal must be cleared after consumption"
        );
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn crash_recovery_skips_when_timestamp_is_outside_window() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        // Two hours ago — outside the 1h window.
        let stale = Utc::now() - chrono::Duration::hours(2);
        write_state(
            "p",
            &State {
                zen_mode: ZenModeState::On,
                zen_orchestrator_alive_at: Some(stale),
                ..State::default()
            },
        )
        .unwrap();
        assert_eq!(
            zen_check_crash_recovery("p").unwrap(),
            ZenCrashRecovery::NoCrash
        );
        let s = read_state("p").unwrap();
        // Mode left alone; stale timestamp cleared so the next heartbeat
        // starts fresh.
        assert_eq!(s.zen_mode, ZenModeState::On);
        assert!(s.zen_orchestrator_alive_at.is_none());
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn crash_recovery_does_not_change_mode_when_zen_was_off() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let recent = Utc::now() - chrono::Duration::minutes(5);
        write_state(
            "p",
            &State {
                zen_mode: ZenModeState::Off,
                zen_orchestrator_alive_at: Some(recent),
                ..State::default()
            },
        )
        .unwrap();
        // Recent crash but Zen wasn't on — nothing to disable, just
        // clean up the signal.
        assert_eq!(
            zen_check_crash_recovery("p").unwrap(),
            ZenCrashRecovery::NoCrash
        );
        let s = read_state("p").unwrap();
        assert_eq!(s.zen_mode, ZenModeState::Off);
        assert!(s.zen_orchestrator_alive_at.is_none());
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn crash_recovery_does_not_change_mode_when_zen_was_paused() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let recent = Utc::now() - chrono::Duration::minutes(5);
        write_state(
            "p",
            &State {
                zen_mode: ZenModeState::Paused,
                zen_orchestrator_alive_at: Some(recent),
                ..State::default()
            },
        )
        .unwrap();
        assert_eq!(
            zen_check_crash_recovery("p").unwrap(),
            ZenCrashRecovery::NoCrash
        );
        assert_eq!(read_state("p").unwrap().zen_mode, ZenModeState::Paused);
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn crash_recovery_is_idempotent_on_repeat_calls() {
        // Second call returns NoCrash even when the first auto-disabled,
        // because the signal was consumed (cleared) by the first call.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let recent = Utc::now() - chrono::Duration::minutes(5);
        write_state(
            "p",
            &State {
                zen_mode: ZenModeState::On,
                zen_orchestrator_alive_at: Some(recent),
                ..State::default()
            },
        )
        .unwrap();
        assert!(matches!(
            zen_check_crash_recovery("p").unwrap(),
            ZenCrashRecovery::AutoDisabled { .. }
        ));
        assert_eq!(
            zen_check_crash_recovery("p").unwrap(),
            ZenCrashRecovery::NoCrash
        );
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn state_accepts_legacy_bool_zen_mode() {
        // Older state.json files used a bare boolean for zen_mode. The
        // tri-state widening keeps deserialization tolerant of that form
        // so existing projects don't crash on first read after upgrade.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let path = state_path("p").unwrap();
        ensure_dir(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"zen_mode": true}"#).unwrap();
        assert_eq!(read_state("p").unwrap().zen_mode, ZenModeState::On);
        std::fs::write(&path, r#"{"zen_mode": false}"#).unwrap();
        assert_eq!(read_state("p").unwrap().zen_mode, ZenModeState::Off);
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn toggle_zen_mode_flips_state_and_logs_under_source() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // From defaults (Off) → On.
        let new = toggle_zen_mode("p", "user:palette").unwrap();
        assert_eq!(new, ZenModeState::On);
        assert_eq!(read_state("p").unwrap().zen_mode, ZenModeState::On);

        // Toggle again → Off.
        let new = toggle_zen_mode("p", "user:palette").unwrap();
        assert_eq!(new, ZenModeState::Off);

        // Both transitions appear in the events log, scoped to the project
        // and tagged with the supplied source.
        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        assert!(
            log.contains("project=p mode=zen off -> on reason=user:palette"),
            "missing on transition in: {log}"
        );
        assert!(
            log.contains("project=p mode=zen on -> off reason=user:palette"),
            "missing off transition in: {log}"
        );
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn toggling_zen_in_one_project_leaves_others_untouched() {
        // Regression: toggling Zen in project A must not change project B's
        // `zen_mode`, and the emitted event line must carry A's project scope
        // so a hub-global tail can tell the two apart (the broadcast bug).
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // Both projects start from defaults (Off).
        assert_eq!(read_state("alpha").unwrap().zen_mode, ZenModeState::Off);
        assert_eq!(read_state("bravo").unwrap().zen_mode, ZenModeState::Off);

        // Flip alpha on via the palette path.
        let new = toggle_zen_mode("alpha", "user:palette").unwrap();
        assert_eq!(new, ZenModeState::On);

        // alpha changed; bravo did not.
        assert_eq!(read_state("alpha").unwrap().zen_mode, ZenModeState::On);
        assert_eq!(
            read_state("bravo").unwrap().zen_mode,
            ZenModeState::Off,
            "toggling alpha must not touch bravo's zen_mode"
        );

        // The event line is scoped to alpha, and no bravo-scoped line exists.
        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        assert!(
            log.contains("project=alpha mode=zen off -> on reason=user:palette"),
            "missing alpha-scoped toggle in: {log}"
        );
        assert!(
            !log.contains("project=bravo mode=zen"),
            "no bravo-scoped zen line should exist; got: {log}"
        );
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn set_zen_mode_expecting_sets_only_from_what_was_seen() {
        use ZenModeState::{Off, On, Paused};
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let at = |mode| {
            write_state("p", &State { zen_mode: mode, ..State::default() }).unwrap();
        };

        // Off from each mode, seen as it is.
        for from in [On, Paused] {
            at(from);
            assert_eq!(set_zen_mode_expecting("p", from, Off, "user:remote").unwrap(), ZenSet::Changed);
            assert_eq!(read_state("p").unwrap().zen_mode, Off, "off from {from:?}");
        }
        assert_eq!(set_zen_mode_expecting("p", On, Off, "user:remote").unwrap(), ZenSet::Already);

        // Paused seen as on is stale: nothing changes.
        at(Paused);
        assert_eq!(set_zen_mode_expecting("p", On, Off, "user:remote").unwrap(), ZenSet::Stale(Paused));
        assert_eq!(read_state("p").unwrap().zen_mode, Paused);

        // Two writers at once, both turning it off: off, whatever the order.
        at(On);
        let writers: Vec<_> = (0..8)
            .map(|_| std::thread::spawn(|| set_zen_mode_expecting("p", On, Off, "user:remote").unwrap()))
            .collect();
        let outcomes: Vec<ZenSet> = writers.into_iter().map(|w| w.join().unwrap()).collect();
        assert_eq!(outcomes.iter().filter(|o| **o == ZenSet::Changed).count(), 1, "{outcomes:?}");
        assert!(outcomes.iter().all(|o| matches!(o, ZenSet::Changed | ZenSet::Already)), "{outcomes:?}");
        assert_eq!(read_state("p").unwrap().zen_mode, Off);

        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        assert_eq!(log.matches("project=p mode=zen on -> off reason=user:remote").count(), 2, "{log}");
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn toggle_zen_mode_from_paused_collapses_to_on() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        write_state(
            "p",
            &State {
                zen_mode: ZenModeState::Paused,
                zen_orchestrator_alive_at: None,
                ..State::default()
            },
        )
        .unwrap();
        let new = toggle_zen_mode("p", "user:hotkey").unwrap();
        assert_eq!(new, ZenModeState::On);
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn set_zen_mode_returns_prev_and_writes_event() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let prev = set_zen_mode("p", ZenModeState::Paused, "user:cli").unwrap();
        assert_eq!(prev, ZenModeState::Off);
        assert_eq!(read_state("p").unwrap().zen_mode, ZenModeState::Paused);
        let log = std::fs::read_to_string(events_log_path().unwrap()).unwrap();
        assert!(
            log.contains("project=p mode=zen off -> paused reason=user:cli"),
            "got: {log}"
        );
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn list_tasks_sorts_by_column_then_priority() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        save_task("p", &make_task("z", Column::done(), 0), "").unwrap();
        save_task("p", &make_task("a", Column::backlog(), 1), "").unwrap();
        save_task("p", &make_task("b", Column::backlog(), 0), "").unwrap();
        save_task("p", &make_task("c", Column::in_progress(), 0), "").unwrap();
        let all = list_tasks("p").unwrap();
        let ids: Vec<_> = all.iter().map(|tf| tf.task.id.as_str()).collect();
        // Column::ALL ordering: backlog, todo, in_progress, review, done
        assert_eq!(ids, vec!["b", "a", "c", "z"]);
        std::env::remove_var("SHELBI_HOME");
    }

    // ---- list_tasks parse-warning dedupe ---------------------------------
    //
    // Regression: pre-fix, every refresh tick re-emitted "skipping malformed
    // task file …" for the same broken file, drowning the sidebar in
    // duplicates. The dedupe is keyed by (path, mtime, message) — these
    // tests pin the four state-transition rules listed in the bug.

    fn cached_parse_warn(path: &Path) -> Option<(Option<SystemTime>, String)> {
        PARSE_WARN_CACHE
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|c| c.get(path).cloned())
    }

    #[test]
    fn should_warn_about_parse_suppresses_identical_observation() {
        let path = std::env::temp_dir().join(format!(
            "shelbi-dedupe-{}-{}.md",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mtime = Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1));
        let msg = format!(
            "shelbi: skipping malformed task file {}: missing field `created_at`",
            path.display()
        );
        assert!(should_warn_about_parse(&path, mtime, &msg));
        assert!(!should_warn_about_parse(&path, mtime, &msg));
    }

    #[test]
    fn should_warn_about_parse_fires_when_mtime_advances() {
        let path = std::env::temp_dir().join(format!(
            "shelbi-dedupe-mtime-{}-{}.md",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let earlier = Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1));
        let later = Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(2));
        let msg = "shelbi: skipping malformed task file: missing field `created_at`".to_string();
        assert!(should_warn_about_parse(&path, earlier, &msg));
        assert!(!should_warn_about_parse(&path, earlier, &msg));
        assert!(should_warn_about_parse(&path, later, &msg));
    }

    #[test]
    fn should_warn_about_parse_fires_when_error_signature_changes() {
        let path = std::env::temp_dir().join(format!(
            "shelbi-dedupe-msg-{}-{}.md",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mtime = Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1));
        let missing_created =
            "shelbi: skipping malformed task file: missing field `created_at`".to_string();
        let missing_title =
            "shelbi: skipping malformed task file: missing field `title`".to_string();
        assert!(should_warn_about_parse(&path, mtime, &missing_created));
        assert!(should_warn_about_parse(&path, mtime, &missing_title));
        // Latest signature is now cached — same args suppress.
        assert!(!should_warn_about_parse(&path, mtime, &missing_title));
    }

    #[test]
    fn forget_parse_warn_lets_next_emit_through() {
        let path = std::env::temp_dir().join(format!(
            "shelbi-dedupe-forget-{}-{}.md",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mtime = Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1));
        let msg = "shelbi: skipping malformed task file: missing field `created_at`".to_string();
        assert!(should_warn_about_parse(&path, mtime, &msg));
        forget_parse_warn(&path);
        // After forget, an identical observation emits again — covers the
        // "file was fixed, then broke again with the same error" recovery.
        assert!(should_warn_about_parse(&path, mtime, &msg));
    }

    #[test]
    fn list_tasks_caches_malformed_warning_across_repeat_calls() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let path = tasks_dir("p").unwrap().join("broken.md");
        ensure_dir(path.parent().unwrap()).unwrap();
        // Missing `created_at` — the bug-report exemplar.
        std::fs::write(
            &path,
            "---\nid: broken\ntitle: t\ncolumn: todo\npriority: 0\n---\nbody\n",
        )
        .unwrap();

        let _ = list_tasks("p").unwrap();
        let first = cached_parse_warn(&path).expect("cache entry after first scan");
        assert!(first.1.contains("skipping malformed task file"));

        // Second scan — same file, same mtime, same error: cache unchanged.
        let _ = list_tasks("p").unwrap();
        let second = cached_parse_warn(&path).expect("cache entry preserved");
        assert_eq!(first, second);

        // The dedupe predicate also reports "suppress" for this exact tuple.
        assert!(!should_warn_about_parse(&path, second.0, &second.1));
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn list_tasks_clears_cache_when_file_becomes_valid() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let path = tasks_dir("p").unwrap().join("fixme.md");
        ensure_dir(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "---\nid: fixme\ntitle: t\ncolumn: todo\npriority: 0\n---\n",
        )
        .unwrap();

        let _ = list_tasks("p").unwrap();
        assert!(
            cached_parse_warn(&path).is_some(),
            "broken file should populate cache"
        );

        // User fixes the file (a full valid frontmatter via save_task).
        save_task("p", &make_task("fixme", Column::todo(), 0), "body\n").unwrap();
        let _ = list_tasks("p").unwrap();
        assert!(
            cached_parse_warn(&path).is_none(),
            "valid file should drop its cache entry so a later regression emits cleanly"
        );
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn list_tasks_prunes_cache_when_file_deleted() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let path = tasks_dir("p").unwrap().join("ghost.md");
        ensure_dir(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "---\nid: ghost\n---\nbody\n").unwrap();

        let _ = list_tasks("p").unwrap();
        assert!(cached_parse_warn(&path).is_some());

        std::fs::remove_file(&path).unwrap();
        let _ = list_tasks("p").unwrap();
        assert!(
            cached_parse_warn(&path).is_none(),
            "deleted file should be pruned so a re-create emits fresh"
        );
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn load_task_missing_file_error_names_the_path() {
        // A bare `io: No such file or directory (os error 2)` with no path
        // is undiagnosable in the field (the CLI-transition ENOENT bug):
        // every read on the transition path must name the file it failed
        // on, while preserving the ErrorKind for NotFound matchers.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let err = match load_task("p", "ghost") {
            Ok(_) => panic!("load_task must fail for a missing file"),
            Err(e) => e,
        };
        assert!(
            matches!(&err, shelbi_core::Error::Io(e) if e.kind() == std::io::ErrorKind::NotFound),
            "kind must survive annotation, got: {err}"
        );
        assert!(
            err.to_string().contains("ghost.md"),
            "error must name the missing file, got: {err}"
        );

        std::env::remove_var("SHELBI_HOME");
    }

    // ---- workflows/default.yaml scaffold ---------------------------------

    #[test]
    fn migrate_default_statuses_writes_yaml_when_directory_missing() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let dir = home.join("projects/myapp");
        migrate_default_statuses(&dir);
        let path = dir.join("workflows/statuses.yaml");
        assert!(path.exists(), "statuses.yaml should be created");
        let text = std::fs::read_to_string(&path).unwrap();
        let parsed =
            shelbi_core::ProjectStatuses::from_yaml_str(&text).expect("statuses.yaml should parse");
        assert_eq!(parsed, default_project_statuses());
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn migrate_default_statuses_is_noop_when_file_already_exists() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let dir = home.join("projects/myapp");
        let path = dir.join("workflows/statuses.yaml");
        ensure_dir(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "statuses: []\n").unwrap();
        migrate_default_statuses(&dir);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "statuses: []\n");
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn migrate_statuses_extension_renames_legacy_yml_to_yaml() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let dir = home.join("projects/myapp");
        let legacy = dir.join("workflows/statuses.yml");
        ensure_dir(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, "statuses: []\n").unwrap();

        migrate_statuses_extension(&dir);

        let canonical = dir.join("workflows/statuses.yaml");
        assert!(!legacy.exists(), "legacy .yml should be gone after rename");
        assert!(canonical.exists(), ".yaml should exist after rename");
        assert_eq!(
            std::fs::read_to_string(&canonical).unwrap(),
            "statuses: []\n",
            "content preserved verbatim across the rename"
        );
        // Idempotent: a second pass with no legacy file is a clean no-op.
        migrate_statuses_extension(&dir);
        assert!(canonical.exists());
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn migrate_statuses_extension_leaves_legacy_yml_when_yaml_exists() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let dir = home.join("projects/myapp");
        let workflows = dir.join("workflows");
        ensure_dir(&workflows).unwrap();
        let legacy = workflows.join("statuses.yml");
        let canonical = workflows.join("statuses.yaml");
        std::fs::write(&legacy, "statuses: [legacy]\n").unwrap();
        std::fs::write(&canonical, "statuses: [canonical]\n").unwrap();

        // Both present: never delete user data — leave both untouched (logged).
        migrate_statuses_extension(&dir);

        assert_eq!(
            std::fs::read_to_string(&legacy).unwrap(),
            "statuses: [legacy]\n",
            "legacy .yml must be left untouched when .yaml already exists"
        );
        assert_eq!(
            std::fs::read_to_string(&canonical).unwrap(),
            "statuses: [canonical]\n",
            "existing .yaml must not be clobbered"
        );
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn load_project_migrates_legacy_statuses_yml_and_loads() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let p = fixture_project("myapp", None);
        save_project(&p).unwrap();
        // Seed a pre-standardization project: statuses under the legacy .yml.
        let workflows = home.join("projects/myapp/workflows");
        ensure_dir(&workflows).unwrap();
        let legacy = workflows.join("statuses.yml");
        let yaml = shelbi_core::scaffold::default_statuses_yaml().unwrap();
        std::fs::write(&legacy, &yaml).unwrap();

        load_project("myapp").unwrap();

        let canonical = workflows.join("statuses.yaml");
        assert!(
            !legacy.exists(),
            "legacy .yml should be renamed away on load"
        );
        assert!(
            canonical.exists(),
            "canonical .yaml should exist after load"
        );
        // The renamed file is the loadable status catalogue (not the
        // default-materializer's fresh copy — same content, verified via load).
        let statuses = load_project_statuses("myapp").unwrap();
        assert_eq!(statuses, default_project_statuses());
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn scaffold_project_workflow_creates_task_and_subtask() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let p = fixture_project("myapp", None);
        save_project(&p).unwrap();
        let task_path = workflow_path("myapp", shelbi_core::TASK_WORKFLOW_NAME).unwrap();
        let subtask_path = workflow_path("myapp", shelbi_core::SUBTASK_WORKFLOW_NAME).unwrap();
        assert!(!task_path.exists() && !subtask_path.exists());

        // First run creates both files and reports them.
        let created = scaffold_project_workflow("myapp").unwrap();
        assert_eq!(created.len(), 2, "both task.yaml and subtask.yaml written");
        assert!(task_path.exists() && subtask_path.exists());

        // Idempotent: a repeat writes nothing and preserves the bytes.
        let first_bytes = std::fs::read(&task_path).unwrap();
        let created = scaffold_project_workflow("myapp").unwrap();
        assert!(created.is_empty(), "re-run creates nothing when both exist");
        assert_eq!(std::fs::read(&task_path).unwrap(), first_bytes);

        // Half-init: only the missing file is (re)created, user edits kept.
        std::fs::remove_file(&subtask_path).unwrap();
        std::fs::write(&task_path, "name: task\nstatuses:\n  - { id: done, owner: user }\n")
            .unwrap();
        let created = scaffold_project_workflow("myapp").unwrap();
        assert_eq!(created, vec![subtask_path.clone()]);
        assert!(std::fs::read_to_string(&task_path).unwrap().contains("id: done"));
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn only_a_project_with_no_workflows_yet_gets_research() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let path = |name: &str| workflow_path("myapp", name).unwrap();
        let (task, subtask, research) = (
            path(shelbi_core::TASK_WORKFLOW_NAME),
            path(shelbi_core::SUBTASK_WORKFLOW_NAME),
            path(shelbi_core::RESEARCH_WORKFLOW_NAME),
        );
        save_project(&fixture_project("myapp", None)).unwrap();

        // A new project gets all three, and they load.
        let created = scaffold_new_project_workflows("myapp").unwrap();
        assert_eq!(created, [task.clone(), subtask.clone(), research.clone()]);
        scaffold_project_statuses("myapp").unwrap();
        assert!(load_workflow("myapp", "research").unwrap().produces_no_branch());

        // A creation stopped after its first write is finished by the next try.
        std::fs::remove_file(&task).unwrap();
        std::fs::remove_file(&subtask).unwrap();
        assert_eq!(scaffold_new_project_workflows("myapp").unwrap(), [task.clone(), subtask.clone()]);
        assert!(research.exists());

        // An existing project is left as it is: by a second creation run, and
        // by the `shelbi reload` repair, which does put `subtask` back.
        std::fs::remove_file(&research).unwrap();
        std::fs::remove_file(&subtask).unwrap();
        assert_eq!(migrate_default_workflow_to_task("myapp").unwrap().created_workflows, std::slice::from_ref(&subtask));
        assert!(scaffold_new_project_workflows("myapp").unwrap().is_empty());
        assert!(!research.exists());
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn migrate_default_workflow_to_task_migrates_pre_existing_project() {
        // A project created before the task/subtask scaffold: it declares
        // `default_workflow: default`, carries a legacy `default.yaml`, and
        // has a task whose frontmatter references `workflow: default`. The
        // migration adds task.yaml/subtask.yaml and flips the project
        // default to `task` — without touching the task file or deleting
        // the referenced `default.yaml`.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let mut p = fixture_project("myapp", None);
        p.default_workflow = Some(shelbi_core::DEFAULT_WORKFLOW_NAME.into());
        save_project(&p).unwrap();

        // Legacy on-disk workflow files: statuses + a real `default.yaml`.
        scaffold_project_statuses("myapp").unwrap();
        let default_path = default_workflow_path("myapp").unwrap();
        atomic_write(
            &default_path,
            shelbi_core::scaffold::default_workflow_yaml()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();

        // A pre-existing task pinned to the legacy `default` workflow.
        let task_file = task_path("myapp", "t1").unwrap();
        let task_body = "---\nid: t1\ntitle: Legacy\nworkflow: default\n---\n\nBody\n";
        ensure_dir(task_file.parent().unwrap()).unwrap();
        std::fs::write(&task_file, task_body).unwrap();

        let outcome = migrate_default_workflow_to_task("myapp").unwrap();

        // task.yaml + subtask.yaml were materialized.
        let task_wf = workflow_path("myapp", shelbi_core::TASK_WORKFLOW_NAME).unwrap();
        let subtask_wf = workflow_path("myapp", shelbi_core::SUBTASK_WORKFLOW_NAME).unwrap();
        assert!(task_wf.exists() && subtask_wf.exists());
        assert_eq!(outcome.created_workflows.len(), 2);
        assert!(outcome.default_workflow_set_to_task);

        // The project default now points at `task`.
        let reloaded = load_project("myapp").unwrap();
        assert_eq!(
            reloaded.default_workflow_name(),
            shelbi_core::TASK_WORKFLOW_NAME
        );

        // The referenced `default.yaml` is not stranded, and the task
        // frontmatter is byte-for-byte intact.
        assert!(default_path.exists(), "default.yaml must not be deleted");
        assert_eq!(std::fs::read_to_string(&task_file).unwrap(), task_body);
        assert!(
            !task_path("myapp", WELCOME_TASK_ID).unwrap().exists(),
            "an upgrade migration must not seed onboarding into an existing project"
        );
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn migrate_default_workflow_to_task_is_idempotent() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let p = fixture_project("myapp", None);
        save_project(&p).unwrap();

        let first = migrate_default_workflow_to_task("myapp").unwrap();
        assert_eq!(first.created_workflows.len(), 2);
        assert!(first.default_workflow_set_to_task);

        // Second run: scaffold present, default already `task` → no-op.
        let second = migrate_default_workflow_to_task("myapp").unwrap();
        assert!(second.created_workflows.is_empty());
        assert!(!second.default_workflow_set_to_task);
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn migrate_default_workflow_to_task_leaves_custom_default_untouched() {
        // A project that deliberately declares a non-default workflow keeps
        // it — the migration only rewrites an unset or legacy `default`.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let mut p = fixture_project("myapp", None);
        p.default_workflow = Some("app".into());
        save_project(&p).unwrap();
        scaffold_project_statuses("myapp").unwrap();
        let app_yaml = shelbi_core::scaffold::default_workflow_yaml()
            .unwrap()
            .replacen("name: default", "name: app", 1);
        atomic_write(
            &workflow_path("myapp", "app").unwrap(),
            app_yaml.as_bytes(),
        )
        .unwrap();

        let outcome = migrate_default_workflow_to_task("myapp").unwrap();
        assert_eq!(outcome.created_workflows.len(), 2, "scaffold still runs");
        assert!(!outcome.default_workflow_set_to_task);
        assert_eq!(load_project("myapp").unwrap().default_workflow_name(), "app");
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn load_project_does_not_recreate_default_workflow_for_non_default_project() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let mut p = fixture_project("myapp", None);
        p.default_workflow = Some("app".into());
        save_project(&p).unwrap();

        scaffold_project_statuses("myapp").unwrap();
        let app_path = workflow_path("myapp", "app").unwrap();
        let app_yaml = shelbi_core::scaffold::default_workflow_yaml()
            .unwrap()
            .replacen("name: default", "name: app", 1);
        atomic_write(&app_path, app_yaml.as_bytes()).unwrap();

        let default_path = default_workflow_path("myapp").unwrap();
        assert!(
            !default_path.exists(),
            "precondition: default workflow file absent"
        );

        let loaded = load_project("myapp").unwrap();
        assert_eq!(loaded.default_workflow_name(), "app");
        assert!(
            !default_path.exists(),
            "load_project should not recreate workflows/default.yaml"
        );
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn load_project_preserves_user_edits_to_default_workflow() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let p = fixture_project("myapp", None);
        save_project(&p).unwrap();
        let workflow_path = default_workflow_path("myapp").unwrap();
        ensure_dir(workflow_path.parent().unwrap()).unwrap();
        let user_yaml =
            "name: default\nstatuses:\n  - { name: Inbox, category: backlog, owner: user }\n";
        std::fs::write(&workflow_path, user_yaml).unwrap();
        let _ = load_project("myapp").unwrap();
        assert_eq!(std::fs::read_to_string(&workflow_path).unwrap(), user_yaml);
        std::env::remove_var("SHELBI_HOME");
    }

    /// One-release back-compat: a project YAML that still uses the legacy
    /// `workers:` key parses into `Project::workspaces` via the serde alias.
    /// New projects emit `workspaces:`; this test guards the inbound path.
    #[test]
    fn load_project_accepts_legacy_workers_key_as_workspaces() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let dir = home.join("projects");
        std::fs::create_dir_all(&dir).unwrap();
        let repo = home.join("legacy-repo");
        std::fs::create_dir_all(&repo).unwrap();
        let yaml = format!(
            "name: legacy\n\
             repo: {}\n\
             default_branch: main\n\
             machines:\n\
             \x20\x20- {{ name: hub, kind: local, work_dir: {} }}\n\
             orchestrator: {{ runner: claude }}\n\
             agent_runners:\n\
             \x20\x20claude: {{ command: claude, flags: [] }}\n\
             workers:\n\
             \x20\x20- {{ name: alpha, machine: hub, runner: claude }}\n\
             \x20\x20- {{ name: bravo, machine: hub, runner: claude }}\n",
            repo.display(),
            repo.display(),
        );
        std::fs::write(dir.join("legacy.yaml"), yaml).unwrap();
        let loaded = load_project("legacy").unwrap();
        assert_eq!(loaded.workspaces.len(), 2);
        assert_eq!(loaded.workspaces[0].name, "alpha");
        assert_eq!(loaded.workspaces[1].name, "bravo");
        std::env::remove_var("SHELBI_HOME");
    }

    /// New projects: `workspaces:` is the canonical key and parses into
    /// `Project::workspaces` directly (no alias path).
    #[test]
    fn load_project_accepts_new_workspaces_key() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let dir = home.join("projects");
        std::fs::create_dir_all(&dir).unwrap();
        let repo = home.join("modern-repo");
        std::fs::create_dir_all(&repo).unwrap();
        let yaml = format!(
            "name: modern\n\
             repo: {}\n\
             default_branch: main\n\
             machines:\n\
             \x20\x20- {{ name: hub, kind: local, work_dir: {} }}\n\
             orchestrator: {{ runner: claude }}\n\
             agent_runners:\n\
             \x20\x20claude: {{ command: claude, flags: [] }}\n\
             workspaces:\n\
             \x20\x20- {{ name: alpha, machine: hub, runner: claude }}\n",
            repo.display(),
            repo.display(),
        );
        std::fs::write(dir.join("modern.yaml"), yaml).unwrap();
        let loaded = load_project("modern").unwrap();
        assert_eq!(loaded.workspaces.len(), 1);
        assert_eq!(loaded.workspaces[0].name, "alpha");
        std::env::remove_var("SHELBI_HOME");
    }

    // ---- write serialization (F3/F7/F9) -----------------------------------

    /// The F3 lost-update scenario: one thread heartbeats (touches only
    /// `zen_orchestrator_alive_at`) while another sets the workspace filter and
    /// zen mode. Pre-locking, whichever write landed last reverted the
    /// other's fields from its stale snapshot — a heartbeat could silently
    /// re-arm Zen Mode after the user opted out. With `update_state`, every
    /// field update survives.
    #[test]
    fn concurrent_state_mutators_preserve_both_updates() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        write_state("p", &State::default()).unwrap();

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let b1 = barrier.clone();
        let heartbeats = std::thread::spawn(move || {
            b1.wait();
            for _ in 0..25 {
                zen_heartbeat("p").unwrap();
            }
        });
        let b2 = barrier.clone();
        let toggles = std::thread::spawn(move || {
            b2.wait();
            for _ in 0..25 {
                set_workspace_filter("p", Some("alpha")).unwrap();
                set_zen_mode("p", ZenModeState::On, "test").unwrap();
            }
        });
        heartbeats.join().unwrap();
        toggles.join().unwrap();

        let s = read_state("p").unwrap();
        assert_eq!(
            s.zen_mode,
            ZenModeState::On,
            "zen mode reverted by a concurrent heartbeat's stale snapshot"
        );
        assert_eq!(
            s.workspace_filter.as_deref(),
            Some("alpha"),
            "workspace filter lost to a concurrent mutator"
        );
        assert!(
            s.zen_orchestrator_alive_at.is_some(),
            "heartbeat timestamp lost to a concurrent mutator"
        );
        std::env::remove_var("SHELBI_HOME");
    }

    /// F7: two concurrent moves into the same column must not both compute
    /// `len()` before either saves — the destination ends up with
    /// contiguous, duplicate-free priorities.
    #[test]
    fn concurrent_moves_into_one_column_never_duplicate_priorities() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        save_task("p", &make_task("a", Column::todo(), 0), "").unwrap();
        save_task("p", &make_task("b", Column::todo(), 1), "").unwrap();

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let b1 = barrier.clone();
        let t1 = std::thread::spawn(move || {
            b1.wait();
            move_task("p", "a", Column::in_progress()).unwrap();
        });
        let b2 = barrier.clone();
        let t2 = std::thread::spawn(move || {
            b2.wait();
            move_task("p", "b", Column::in_progress()).unwrap();
        });
        t1.join().unwrap();
        t2.join().unwrap();

        let col = list_column("p", Column::in_progress()).unwrap();
        let mut prios: Vec<_> = col.iter().map(|tf| tf.task.priority).collect();
        prios.sort_unstable();
        assert_eq!(
            prios,
            vec![0, 1],
            "destination priorities must be contiguous 0..N"
        );
        std::env::remove_var("SHELBI_HOME");
    }

    /// Moving into a column that already carries duplicate priorities
    /// (older builds could produce them) repairs the destination instead
    /// of preserving the skew forever.
    #[test]
    fn move_task_renumbers_destination_and_repairs_duplicates() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        save_task("p", &make_task("a", Column::in_progress(), 0), "").unwrap();
        save_task("p", &make_task("b", Column::in_progress(), 0), "").unwrap(); // duplicate
        save_task("p", &make_task("c", Column::todo(), 0), "").unwrap();

        move_task("p", "c", Column::in_progress()).unwrap();

        let col = list_column("p", Column::in_progress()).unwrap();
        let prios: Vec<_> = col.iter().map(|tf| tf.task.priority).collect();
        assert_eq!(
            prios,
            vec![0, 1, 2],
            "destination must be renumbered contiguous"
        );
        std::env::remove_var("SHELBI_HOME");
    }

    /// Priority ties order by id, not by whatever order `read_dir`
    /// happened to return — the board must render the same way on every
    /// scan.
    #[test]
    fn list_tasks_breaks_priority_ties_by_id() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        // Created in reverse-alphabetical order so read_dir order (often
        // creation order) disagrees with the id tiebreak.
        save_task("p", &make_task("zeta", Column::todo(), 0), "").unwrap();
        save_task("p", &make_task("alpha", Column::todo(), 0), "").unwrap();
        let col = list_column("p", Column::todo()).unwrap();
        let ids: Vec<_> = col.iter().map(|tf| tf.task.id.as_str()).collect();
        assert_eq!(ids, vec!["alpha", "zeta"]);
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn create_task_refuses_to_overwrite_existing() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        create_task("p", &make_task("dup", Column::todo(), 0), "original\n").unwrap();
        let err = create_task("p", &make_task("dup", Column::todo(), 1), "clobber\n").unwrap_err();
        assert!(err.to_string().contains("already exists"), "got: {err}");
        // Original body untouched.
        assert!(load_task("p", "dup").unwrap().body.contains("original"));
        std::env::remove_var("SHELBI_HOME");
    }

    /// F9(a): two threads of one process writing the same target used to
    /// share a pid-only temp path and corrupt each other. Every surviving
    /// file content must be one writer's bytes, intact.
    #[test]
    fn atomic_write_same_path_from_two_threads_stays_intact() {
        let dir = fresh_home();
        let path = dir.join("contended.json");
        let a = vec![b'A'; 64 * 1024];
        let b = vec![b'B'; 64 * 1024];

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mk = |bytes: Vec<u8>, barrier: std::sync::Arc<std::sync::Barrier>, path: PathBuf| {
            std::thread::spawn(move || {
                barrier.wait();
                for _ in 0..50 {
                    atomic_write(&path, &bytes).unwrap();
                }
            })
        };
        let t1 = mk(a, barrier.clone(), path.clone());
        let t2 = mk(b, barrier.clone(), path.clone());
        t1.join().unwrap();
        t2.join().unwrap();

        let got = std::fs::read(&path).unwrap();
        assert_eq!(got.len(), 64 * 1024);
        assert!(
            got.iter().all(|&c| c == got[0]),
            "file is a mix of two writers' bytes"
        );
    }

    /// F9(b): the temp suffix must append to the file name, not replace
    /// the extension — `x.json` and `x.yaml` written concurrently used to
    /// collide on one `x.tmp.<pid>` path.
    #[test]
    fn atomic_write_same_stem_different_extension_do_not_collide() {
        let dir = fresh_home();
        let json = dir.join("x.json");
        let yaml = dir.join("x.yaml");

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mk = |path: PathBuf, byte: u8, barrier: std::sync::Arc<std::sync::Barrier>| {
            std::thread::spawn(move || {
                barrier.wait();
                for _ in 0..50 {
                    atomic_write(&path, &vec![byte; 4096]).unwrap();
                }
            })
        };
        let t1 = mk(json.clone(), b'J', barrier.clone());
        let t2 = mk(yaml.clone(), b'Y', barrier.clone());
        t1.join().unwrap();
        t2.join().unwrap();

        assert_eq!(std::fs::read(&json).unwrap(), vec![b'J'; 4096]);
        assert_eq!(std::fs::read(&yaml).unwrap(), vec![b'Y'; 4096]);
        // No temp litter left behind on the happy path.
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp."))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp files left behind: {leftovers:?}"
        );
    }

    /// `update_state` skips the disk write when the closure leaves the
    /// state unchanged, and propagates the closure's error without
    /// writing a partially mutated state.
    #[test]
    fn update_state_skips_noop_writes_and_aborts_on_closure_error() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        write_state(
            "p",
            &State {
                zen_mode: ZenModeState::On,
                ..State::default()
            },
        )
        .unwrap();
        let mtime_before = std::fs::metadata(state_path("p").unwrap())
            .unwrap()
            .modified()
            .unwrap();

        // No-op closure → file untouched.
        update_state("p", |_state| Ok(())).unwrap();
        let mtime_after = std::fs::metadata(state_path("p").unwrap())
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(
            mtime_before, mtime_after,
            "no-op update must not rewrite the file"
        );

        // Failing closure → mutation not persisted.
        let err = update_state("p", |state| {
            state.zen_mode = ZenModeState::Off;
            Err::<(), _>(shelbi_core::Error::Other("boom".into()))
        })
        .unwrap_err();
        assert!(err.to_string().contains("boom"));
        assert_eq!(read_state("p").unwrap().zen_mode, ZenModeState::On);

        std::env::remove_var("SHELBI_HOME");
    }

    // -----------------------------------------------------------------
    // Mode-aware `load_project` (F1: migrated projects must stay loadable)

    /// A distinct temp dir to stand in for a project's repo root.
    fn fresh_repo() -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shelbi-state-repo-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    /// A pre-split project registered at `~/.shelbi/projects/<name>.yaml`
    /// loads through the flat parser exactly as before — the global-mode
    /// path is untouched by the split fallback.
    #[test]
    fn load_project_reads_global_yaml() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        save_project(&fixture_project("myapp", None)).unwrap();

        let loaded = load_project("myapp").unwrap();
        assert_eq!(loaded.name, "myapp");
        // Pre-split YAMLs carry no `config_mode:` → global mode.
        assert_eq!(loaded.config_mode, None);
        std::env::remove_var("SHELBI_HOME");
    }

    /// Write a minimal valid global project YAML at `<stem>.yaml`, prefixing
    /// the given raw `name:`/`display_name:` lines. Bypasses `save_project`
    /// so a test controls exactly which naming keys land on disk.
    fn write_raw_project(home: &Path, stem: &str, naming_lines: &str) {
        let dir = home.join("projects");
        std::fs::create_dir_all(&dir).unwrap();
        let body = format!(
            "{naming_lines}repo: /tmp/{stem}\n\
             machines:\n\
             \x20\x20- {{ name: hub, kind: local, work_dir: /tmp }}\n\
             orchestrator: {{ runner: claude }}\n\
             agent_runners:\n\
             \x20\x20claude: {{ command: claude, flags: [] }}\n"
        );
        std::fs::write(dir.join(format!("{stem}.yaml")), body).unwrap();
    }

    /// The id is the filename stem; the free-form `name:` key is a display
    /// label. A file `shelbi.yaml` carrying `name: My Project` loads with id
    /// `shelbi` (every machine-facing key) and label "My Project".
    #[test]
    fn load_project_id_from_filename_name_is_label() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        write_raw_project(&home, "shelbi", "name: My Project\n");
        let loaded = load_project("shelbi").unwrap();
        assert_eq!(loaded.name, "shelbi", "id comes from the filename");
        assert_eq!(loaded.label.as_deref(), Some("My Project"));
        assert_eq!(loaded.display_label(), "My Project");
        std::env::remove_var("SHELBI_HOME");
    }

    /// A YAML with no `name:` key loads and displays the id as its label.
    #[test]
    fn load_project_missing_name_labels_as_id() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        write_raw_project(&home, "shelbi", "");
        let loaded = load_project("shelbi").unwrap();
        assert_eq!(loaded.name, "shelbi");
        assert_eq!(loaded.label, None);
        assert_eq!(loaded.display_label(), "shelbi");
        std::env::remove_var("SHELBI_HOME");
    }

    /// Legacy convention: `name:` equals the filename stem. Loads with the id
    /// unchanged; the value now just serves as the (id-equal) label.
    #[test]
    fn load_project_legacy_name_equals_stem_loads() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        write_raw_project(&home, "shelbi", "name: shelbi\n");
        let loaded = load_project("shelbi").unwrap();
        assert_eq!(loaded.name, "shelbi");
        assert_eq!(loaded.label.as_deref(), Some("shelbi"));
        assert_eq!(loaded.display_label(), "shelbi");
        std::env::remove_var("SHELBI_HOME");
    }

    /// A legacy `name:` that is a valid id but differs from the stem: the stem
    /// still wins as the id, and the value degrades to a display label.
    #[test]
    fn load_project_name_differs_from_stem_stem_wins_as_id() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        write_raw_project(&home, "shelbi", "name: legacy-id\n");
        let loaded = load_project("shelbi").unwrap();
        // Machine-facing id is the filename, not the stray `name:` value.
        assert_eq!(loaded.name, "shelbi");
        assert_eq!(loaded.label.as_deref(), Some("legacy-id"));
        std::env::remove_var("SHELBI_HOME");
    }

    /// The deprecated `display_name:` alias is still honored this release and
    /// wins over `name:` as the label when both are present.
    #[test]
    fn load_project_display_name_alias_wins_as_label() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        write_raw_project(
            &home,
            "shelbi",
            "name: My Project\ndisplay_name: The Real Label\n",
        );
        let loaded = load_project("shelbi").unwrap();
        assert_eq!(loaded.name, "shelbi");
        assert_eq!(loaded.label.as_deref(), Some("My Project"));
        assert_eq!(loaded.display_name.as_deref(), Some("The Real Label"));
        assert_eq!(loaded.display_label(), "The Real Label");
        std::env::remove_var("SHELBI_HOME");
    }

    /// An invalid filename stem (e.g. a space) fails at load with an actionable
    /// error that names the file — even when the inner `name:` label is fine.
    #[test]
    fn load_project_invalid_stem_fails_even_with_valid_label() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        write_raw_project(&home, "my project", "name: My Project\n");
        let err = load_project("my project").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("my project.yaml"), "should name the file: {msg}");
        assert!(
            !matches!(err, shelbi_core::Error::InvalidAgentId(_)),
            "chokepoint should return an actionable error, not InvalidAgentId"
        );
        std::env::remove_var("SHELBI_HOME");
    }

    /// The defensive chokepoint: a project whose config **filename stem** is
    /// not a valid agent id (a capitalized file that a pre-normalization
    /// shelbi scaffolded, or a hand-renamed YAML) must fail `load_project`
    /// with an actionable rename hint — NOT the bare `invalid agent id` crash
    /// that `ensure_dashboard` would otherwise surface. This guards the launch
    /// path even if some future ingress forgets to normalize. The id is the
    /// filename now, so the fix names the file, not a field.
    #[test]
    fn load_project_rejects_uppercase_stem_with_actionable_error() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // Plant an on-disk YAML at `Shaft.yaml` — an invalid stem — bypassing
        // `save_project` (which normalizes/validates on write) so we exercise
        // the loader's own guard.
        std::fs::create_dir_all(home.join("projects")).unwrap();
        let p = fixture_project("shaft", None);
        let yaml = yaml_serde::to_string(&p).unwrap();
        std::fs::write(home.join("projects/Shaft.yaml"), yaml).unwrap();

        let err = load_project("Shaft").unwrap_err();
        let msg = err.to_string();
        // Names the offending file and suggests the normalized id...
        assert!(msg.contains("Shaft.yaml"), "should name the file: {msg}");
        assert!(
            msg.contains("shaft.yaml"),
            "should suggest renaming the file to `shaft.yaml`: {msg}"
        );
        // ...and is NOT the cryptic bare invalid-agent-id error.
        assert!(
            !msg.contains("invalid agent id"),
            "should not surface the bare invalid-agent-id error: {msg}"
        );
        assert!(
            !matches!(err, shelbi_core::Error::InvalidAgentId(_)),
            "chokepoint should return an actionable error, not InvalidAgentId"
        );
        std::env::remove_var("SHELBI_HOME");
    }

    /// F1: once `migrate-to-in-repo` retires the global YAML,
    /// `load_project` must fall back to the split layout
    /// (`<name>/local.yaml` + `<repo>/.shelbi/project.yaml`) and return
    /// the same project in in-repo mode. This is the loader half every
    /// runtime caller (board, workspaces, review pane) depends on — a
    /// migrated project that this can't open is bricked.
    #[test]
    fn load_project_falls_back_to_split_after_migration() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        let repo = fresh_repo();
        std::env::set_var("SHELBI_HOME", &home);

        let mut p = fixture_project("myapp", None);
        p.repo = repo.to_string_lossy().into_owned();
        p.machines[0].work_dir = repo.clone();
        save_project(&p).unwrap();

        // Migrate: writes both halves, retires (renames) the global YAML.
        apply_migration_plan(&plan_in_repo_migration("myapp").unwrap()).unwrap();
        assert!(
            !home.join("projects/myapp.yaml").exists(),
            "global YAML should be retired after migration"
        );
        assert!(
            home.join("projects/myapp.yaml.migrated").is_file(),
            "retired copy should remain as a rollback path"
        );

        // With the global YAML gone, the loader resolves the config
        // through the two-file split.
        let loaded = load_project("myapp").unwrap();
        assert_eq!(loaded.name, "myapp");
        assert_eq!(loaded.config_mode, Some(shelbi_core::ConfigMode::InRepo));
        assert_eq!(loaded.repo, repo.to_string_lossy());
        std::env::remove_var("SHELBI_HOME");
    }

    /// The switcher's list (`list_projects`) includes an in-repo project,
    /// registered only by its split `<name>/local.yaml`, once, with the
    /// split's own repo even when a stale flat file names another.
    #[test]
    fn list_projects_includes_in_repo_registrations() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        let repo = fresh_repo();
        std::env::set_var("SHELBI_HOME", &home);

        let mut p = fixture_project("myapp", None);
        p.repo = repo.to_string_lossy().into_owned();
        p.machines[0].work_dir = repo.clone();
        save_project(&p).unwrap();
        save_global_project("flat", &fresh_repo());
        apply_migration_plan(&plan_in_repo_migration("myapp").unwrap()).unwrap();
        assert!(!home.join("projects/myapp.yaml").exists());

        let names = |list: Vec<ProjectSummary>| -> Vec<(String, String)> {
            list.into_iter().map(|p| (p.name, p.repo_path)).collect()
        };
        let repo_path = repo.to_string_lossy().into_owned();
        let listed = names(list_projects().unwrap());
        assert!(listed.contains(&("myapp".to_string(), repo_path.clone())), "{listed:?}");
        assert!(listed.iter().any(|(n, _)| n == "flat"), "{listed:?}");

        std::fs::write(
            home.join("projects/myapp.yaml"),
            "name: myapp\nrepo: /stale/wrong/path\nmachines: []\n",
        )
        .unwrap();
        let listed = names(list_projects().unwrap());
        let mine: Vec<_> = listed.iter().filter(|(n, _)| n == "myapp").collect();
        assert_eq!(mine, [&("myapp".to_string(), repo_path)], "the split, once");
        std::env::remove_var("SHELBI_HOME");
    }

    /// A stale flat `<name>.yaml` sitting alongside an in-repo split must NOT
    /// shadow it: once `local.yaml` exists, the committed shared + local halves
    /// are authoritative. Guards the "stale flat file cannot shadow the split"
    /// invariant fresh in-repo init and migration both depend on.
    #[test]
    fn stale_flat_yaml_does_not_shadow_in_repo_split() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        let repo = fresh_repo();
        std::env::set_var("SHELBI_HOME", &home);

        let mut p = fixture_project("myapp", None);
        p.repo = repo.to_string_lossy().into_owned();
        p.machines[0].work_dir = repo.clone();
        save_project(&p).unwrap();
        // Produce the split (writes both halves, retires the global YAML).
        apply_migration_plan(&plan_in_repo_migration("myapp").unwrap()).unwrap();
        assert!(home.join("projects/myapp/local.yaml").is_file());

        // Resurrect a STALE flat file pointing somewhere else, as if an old
        // global registration were left behind next to the split.
        std::fs::write(
            home.join("projects/myapp.yaml"),
            "name: myapp\nrepo: /stale/wrong/path\nmachines: []\n\
             orchestrator: {runner: claude}\n\
             agent_runners: {claude: {command: claude, flags: []}}\n",
        )
        .unwrap();

        // The split wins in both the full and the bare (config-mode) loaders.
        let loaded = load_project("myapp").unwrap();
        assert_eq!(loaded.config_mode, Some(shelbi_core::ConfigMode::InRepo));
        assert_eq!(
            loaded.repo,
            repo.to_string_lossy(),
            "the committed+local split must win over the stale flat file"
        );
        assert_eq!(
            config_project_dir("myapp").unwrap(),
            repo.join(".shelbi"),
            "config-path resolution must route through the split, not the stale flat"
        );
        std::env::remove_var("SHELBI_HOME");
    }

    /// Neither layout present → an error that names both candidate paths
    /// so the failure is debuggable (not a bare file-not-found on just
    /// the global YAML).
    #[test]
    fn load_project_missing_reports_both_candidate_paths() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let err = load_project("ghost").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("ghost.yaml"), "missing global path: {msg}");
        assert!(msg.contains("local.yaml"), "missing local path: {msg}");
        std::env::remove_var("SHELBI_HOME");
    }

    /// A `local.yaml` whose referenced shared half is absent is a
    /// half-broken state — surfaced with both paths rather than a raw
    /// NotFound, so the user knows to restore `<repo>/.shelbi/project.yaml`.
    #[test]
    fn load_project_split_missing_shared_half_errors_clearly() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        let repo = fresh_repo();
        std::env::set_var("SHELBI_HOME", &home);

        let state = home.join("projects/myapp");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(
            state.join("local.yaml"),
            format!("repo: {}\nmachines: []\n", repo.display()),
        )
        .unwrap();
        // Note: no <repo>/.shelbi/project.yaml, and no global YAML.

        let err = load_project("myapp").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("no shared config"), "unexpected err: {msg}");
        assert!(
            msg.contains("project.yaml"),
            "should name shared path: {msg}"
        );
        std::env::remove_var("SHELBI_HOME");
    }

    // ---- Config-mode-aware free-function resolution ------------------
    //
    // The name-based config helpers (`agents_dir`, `workflows_dir`,
    // `statuses_path`, the agent instruction/log paths) resolve their base
    // config-mode-aware: an in-repo project routes config to
    // `<repo>/.shelbi/…`, a global project keeps everything under
    // `~/.shelbi/projects/<name>/…`. State paths (`tasks_dir`,
    // `state_path`) stay global in BOTH modes.

    /// Register a global-mode project at `~/.shelbi/projects/<name>.yaml`.
    fn save_global_project(name: &str, repo: &std::path::Path) {
        let mut p = fixture_project(name, None);
        p.config_mode = Some(shelbi_core::ConfigMode::Global);
        p.repo = repo.to_string_lossy().into_owned();
        p.machines[0].work_dir = repo.to_path_buf();
        save_project(&p).unwrap();
    }

    /// Register an in-repo-mode project: the global YAML carries
    /// `config_mode: in-repo` and `repo:` pointing at `repo`, exactly the
    /// shape `shelbi init --mode in-repo` writes.
    fn save_in_repo_project(name: &str, repo: &std::path::Path) {
        let mut p = fixture_project(name, None);
        p.config_mode = Some(shelbi_core::ConfigMode::InRepo);
        p.repo = repo.to_string_lossy().into_owned();
        p.machines[0].work_dir = repo.to_path_buf();
        save_project(&p).unwrap();
    }

    #[test]
    fn config_helpers_resolve_under_home_for_a_global_project() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        let repo = fresh_repo();
        std::env::set_var("SHELBI_HOME", &home);

        save_global_project("myapp", &repo);
        let base = home.join("projects/myapp");
        assert_eq!(config_project_dir("myapp").unwrap(), base);
        assert_eq!(agents_dir("myapp").unwrap(), base.join("agents"));
        assert_eq!(workflows_dir("myapp").unwrap(), base.join("workflows"));
        assert_eq!(
            statuses_path("myapp").unwrap(),
            base.join("workflows/statuses.yaml"),
        );
        assert_eq!(
            agent_instructions_path("myapp", "developer").unwrap(),
            base.join("agents/developer/instructions.md"),
        );
        assert_eq!(
            agent_log_path("myapp", "developer").unwrap(),
            base.join("agents/developer.log.md"),
        );
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn config_helpers_resolve_under_repo_for_an_in_repo_project() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        let repo = fresh_repo();
        std::env::set_var("SHELBI_HOME", &home);

        save_in_repo_project("myapp", &repo);
        let cfg = repo.join(".shelbi");
        assert_eq!(config_project_dir("myapp").unwrap(), cfg);
        assert_eq!(agents_dir("myapp").unwrap(), cfg.join("agents"));
        assert_eq!(workflows_dir("myapp").unwrap(), cfg.join("workflows"));
        assert_eq!(
            statuses_path("myapp").unwrap(),
            cfg.join("workflows/statuses.yaml"),
        );
        assert_eq!(
            agent_instructions_path("myapp", "developer").unwrap(),
            cfg.join("agents/developer/instructions.md"),
        );
        assert_eq!(
            agent_log_path("myapp", "developer").unwrap(),
            cfg.join("agents/developer.log.md"),
        );
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn state_helpers_stay_global_in_both_modes() {
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        let repo = fresh_repo();
        std::env::set_var("SHELBI_HOME", &home);

        let base = home.join("projects/myapp");
        for save in [
            save_global_project as fn(&str, &std::path::Path),
            save_in_repo_project,
        ] {
            // Re-register the project in the target mode; the state paths
            // must not move regardless of which mode is on disk.
            let _ = std::fs::remove_file(home.join("projects/myapp.yaml"));
            save("myapp", &repo);
            assert_eq!(tasks_dir("myapp").unwrap(), base.join("tasks"));
            assert_eq!(state_path("myapp").unwrap(), base.join("state.json"));
            // The orchestrator handoff is a state artifact — stays under the
            // state root (workdir), never the repo, in both modes.
            assert_eq!(
                orchestrator_handoff_path("myapp").unwrap(),
                base.join("handoff.md"),
            );
        }
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn config_helpers_fall_back_to_global_before_the_project_exists() {
        // Mid-`shelbi init`, before any project YAML is on disk, the config
        // helpers must not fail or loop — they degrade to the global path.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let base = home.join("projects/fresh");
        assert_eq!(config_project_dir("fresh").unwrap(), base);
        assert_eq!(agents_dir("fresh").unwrap(), base.join("agents"));
        assert_eq!(workflows_dir("fresh").unwrap(), base.join("workflows"));
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn in_repo_init_materializes_agents_and_statuses_under_the_repo() {
        // Acceptance: after an in-repo project is registered, materializing
        // the defaults and the statuses catalogue lands them under
        // `<repo>/.shelbi/…`, and a follow-up read finds them there — the
        // reads-and-writes-agree guarantee.
        let _g = TEST_LOCK.lock().unwrap();
        let home = fresh_home();
        let repo = fresh_repo();
        std::env::set_var("SHELBI_HOME", &home);

        save_in_repo_project("myapp", &repo);
        materialize_default_agents("myapp").unwrap();
        scaffold_project_statuses("myapp").unwrap();

        let cfg = repo.join(".shelbi");
        assert!(
            cfg.join("agents/developer/instructions.md").is_file(),
            "default agents should materialize under the repo",
        );
        assert!(
            cfg.join("workflows/statuses.yaml").is_file(),
            "statuses catalogue should materialize under the repo",
        );
        // Nothing leaked into the global config half.
        assert!(
            !home.join("projects/myapp/agents").exists(),
            "in-repo agents must not be written to the global dir",
        );
        // A read comes back from the repo.
        let listed = list_agents("myapp").unwrap();
        assert!(listed.iter().any(|a| a == "developer"), "got: {listed:?}");
        std::env::remove_var("SHELBI_HOME");
    }
}

#[cfg(test)]
mod gh_freshness_guard_tests {
    //! Freshness gating for the destructive/heartbeat paths against a `github`
    //! board (plan Phase 0): a stale, cold, or failed read must never drive a
    //! destructive action or a wrong heartbeat count. These cover the two guards
    //! that live in this crate — the heartbeat's `idle_workspace_count_warm` and
    //! the ready-marker path's reliance on `get` erroring (not returning
    //! `Ok(None)`) on a failed read. The poller's reaper guards and the review
    //! auto-load guard are covered in their own crates.
    use super::*;
    use crate::test_lock::LOCK;

    fn fresh_home() -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shelbi-gh-guard-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&p).unwrap();
        p
    }

    /// A `github`-backed project with one plain `dev` workspace. No `tasks/`
    /// directory is created — the board lives (notionally) on GitHub, reached
    /// through the fake `gh` runner the caller installs.
    fn write_gh_project(home: &std::path::Path, name: &str) {
        fs::create_dir_all(home.join("projects")).unwrap();
        fs::write(
            home.join(format!("projects/{name}.yaml")),
            format!(
                r#"name: {name}
repo: /tmp/{name}
default_branch: main
issue_tracker:
  backend: github
  github:
    repo: owner/repo
orchestrator:
  runner: claude
agent_runners:
  claude:
    command: claude
    flags: []
machines:
  - name: local
    kind: local
    work_dir: /tmp/{name}
workspaces:
  - {{ name: dev, machine: local, runner: claude }}
"#
            ),
        )
        .unwrap();
    }

    /// A `github`-backed project with `workspaces` named workspaces, so the
    /// warm-index idle count can be checked against a pool larger than one.
    fn write_gh_project_ws(home: &std::path::Path, name: &str, workspaces: &[&str]) {
        fs::create_dir_all(home.join("projects")).unwrap();
        let ws_lines: String = workspaces
            .iter()
            .map(|w| format!("  - {{ name: {w}, machine: local, runner: claude }}\n"))
            .collect();
        fs::write(
            home.join(format!("projects/{name}.yaml")),
            format!(
                r#"name: {name}
repo: /tmp/{name}
default_branch: main
issue_tracker:
  backend: github
  github:
    repo: owner/repo
orchestrator:
  runner: claude
agent_runners:
  claude:
    command: claude
    flags: []
machines:
  - name: local
    kind: local
    work_dir: /tmp/{name}
workspaces:
{ws_lines}"#
            ),
        )
        .unwrap();
    }

    /// An `in_progress` [`IssueFile`] optionally assigned to a workspace, for
    /// seeding a published board index.
    fn in_progress_card(id: &str, assigned_to: Option<&str>) -> IssueFile {
        card_in(id, Column::in_progress(), assigned_to, None)
    }

    /// An [`IssueFile`] parked in an arbitrary status/column, optionally
    /// assigned to a workspace and optionally carrying an explicit `workflow:`,
    /// for seeding a published board index with active gates and handoff cards.
    fn card_in(
        id: &str,
        column: Column,
        assigned_to: Option<&str>,
        workflow: Option<&str>,
    ) -> IssueFile {
        let now = chrono::Utc::now();
        IssueFile {
            task: shelbi_core::Issue {
                id: id.to_string(),
                title: id.to_string(),
                column,
                priority: 0,
                assigned_to: assigned_to.map(str::to_string),
                workflow: workflow.map(str::to_string),
                branch: None,
                pr: None,
                depends_on: Vec::new(),
                prefers_machine: None,
                zen: None,
                launch: None,
                created_at: now,
                updated_at: now,
                params: std::collections::BTreeMap::new(),
            },
            body: String::new(),
            tracker_assignees: Vec::new(),
            home: crate::IssueHome::Local,
        }
    }

    /// A `github`-backed project whose workspaces carry `tags:`, so a
    /// `review`-tagged slot can be placed in the pool. Each `(name, tags)`
    /// renders a `workspaces:` entry; an empty tag list renders a plain slot.
    fn write_gh_project_ws_tagged(
        home: &std::path::Path,
        name: &str,
        workspaces: &[(&str, &[&str])],
    ) {
        fs::create_dir_all(home.join("projects")).unwrap();
        let ws_lines: String = workspaces
            .iter()
            .map(|(w, tags)| {
                let tags = if tags.is_empty() {
                    String::new()
                } else {
                    format!(", tags: [{}]", tags.join(", "))
                };
                format!("  - {{ name: {w}, machine: local, runner: claude{tags} }}\n")
            })
            .collect();
        fs::write(
            home.join(format!("projects/{name}.yaml")),
            format!(
                r#"name: {name}
repo: /tmp/{name}
default_branch: main
issue_tracker:
  backend: github
  github:
    repo: owner/repo
orchestrator:
  runner: claude
agent_runners:
  claude:
    command: claude
    flags: []
machines:
  - name: local
    kind: local
    work_dir: /tmp/{name}
workspaces:
{ws_lines}"#
            ),
        )
        .unwrap();
    }

    /// Scaffold a minimal but valid `app` workflow with a custom agent-owned
    /// active **gate** (`review-app`, `category: active`) so the warm-index
    /// count can be checked against an active status whose id is *not* the stock
    /// `in-progress`. Every status is `owner: user` here purely to keep the
    /// fixture free of the agents-directory existence check — the count keys off
    /// the resolved `category`, which comes from `statuses.yaml`, not `owner`.
    fn write_app_gate_workflow(name: &str) {
        let dir = workflows_dir(name).unwrap();
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            statuses_path(name).unwrap(),
            r#"statuses:
- { id: backlog,     name: Backlog,     category: backlog  }
- { id: in-progress, name: In Progress, category: active   }
- { id: review-app,  name: Review App,  category: active   }
- { id: review,      name: Review,      category: handoff  }
- { id: done,        name: Done,        category: done     }
"#,
        )
        .unwrap();
        fs::write(
            workflow_path(name, "app").unwrap(),
            r#"name: app
statuses:
- { id: backlog,     owner: user }
- { id: in-progress, owner: user }
- { id: review-app,  owner: user }
- { id: review,      owner: user }
- { id: done,        owner: user }
"#,
        )
        .unwrap();
    }

    /// Write each card's owner to the assignment overlay, as a dispatch does. The
    /// overlay is the record of who owns a card on a remote board; the published
    /// index only folds it in.
    fn seed_assignment_overlay(project: &str, board: &[IssueFile]) {
        for tf in board {
            set_task_assignment(project, &tf.task.id, tf.task.assigned_to.as_deref()).unwrap();
        }
    }

    #[test]
    fn idle_workspace_count_warm_is_none_on_a_stale_or_cold_index() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let name = "ghguard-idle-stale";
        write_gh_project(&home, name);
        let project = load_project(name).unwrap();
        // No index published yet → Cold → the heartbeat must not report an
        // (all-idle, off a directory that is empty for a github board) count.
        assert_eq!(
            idle_workspace_count_warm(&project).unwrap(),
            None,
            "a cold board (no index yet) must not yield an idle count"
        );
        // Publish an index the daemon flagged stale (a carried-forward board
        // during a refresh failure). A stale index is still not trusted, so the
        // gate stays closed and the poller reuses its last warm count instead.
        let mut idx = BoardIndex::fresh(vec![in_progress_card("t", None)]);
        idx.stale = true;
        idx.repo = Some(github_board_repo("owner/repo"));
        write_board_index(name, &idx).unwrap();
        assert_eq!(
            idle_workspace_count_warm(&project).unwrap(),
            None,
            "a stale index must not yield an idle count"
        );
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Neither the heartbeat's count nor the one read off disk offers a
    /// workspace whose machine is offline, so nothing wakes Zen for it.
    #[test]
    fn idle_workspace_counts_leave_out_offline_machines() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let name = "ghguard-idle-offline";
        write_gh_project_ws(&home, name, &["alpha", "bravo", "charlie"]);
        let mut idx = BoardIndex::fresh(vec![in_progress_card("t", Some("alpha"))]);
        idx.repo = Some(github_board_repo("owner/repo"));
        seed_assignment_overlay(name, &idx.board);
        write_board_index(name, &idx).unwrap();
        // `alpha` (busy) and `bravo` are on devbox, `charlie` is here.
        let mut project = load_project(name).unwrap();
        let mut devbox = project.machines[0].clone();
        devbox.name = "devbox".into();
        devbox.kind = shelbi_core::MachineKind::Ssh;
        devbox.host = Some("devbox".into());
        project.machines.push(devbox);
        for workspace in &mut project.workspaces[..2] {
            workspace.machine = "devbox".into();
        }
        let counts = || {
            (idle_workspace_count_warm(&project).unwrap(), idle_workspace_count(&project).unwrap())
        };
        assert_eq!(counts(), (Some(2), 2), "no Tailscale");
        test_support::write_tailnet_file(&home, 7200, "devbox", test_support::tailscale_offline(10));
        assert_eq!(counts(), (Some(2), 2), "an old file");
        test_support::write_tailnet_file(&home, 1, "devbox", serde_json::json!({ "tailscale": "online" }));
        assert_eq!(counts(), (Some(2), 2), "online");
        test_support::write_tailnet_file(&home, 1, "devbox", test_support::tailscale_offline(10));
        assert_eq!(counts(), (Some(1), 1), "offline: only `charlie` can take work");
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn idle_workspace_count_warm_counts_from_a_warm_index() {
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let name = "ghguard-idle-warm";
        // A three-workspace pool with one in-progress card assigned to `alpha`.
        write_gh_project_ws(&home, name, &["alpha", "bravo", "charlie"]);
        // Publish a fresh (warm) index the daemon owns; the heartbeat reads this,
        // not this process's per-pane cache. `alpha` is busy → two idle.
        let mut idx = BoardIndex::fresh(vec![in_progress_card("t", Some("alpha"))]);
        idx.repo = Some(github_board_repo("owner/repo"));
        seed_assignment_overlay(name, &idx.board);
        write_board_index(name, &idx).unwrap();
        let project = load_project(name).unwrap();
        assert_eq!(
            idle_workspace_count_warm(&project).unwrap(),
            Some(2),
            "warm index: `bravo` and `charlie` are idle, `alpha` is busy"
        );
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn idle_workspace_count_warm_tracks_a_pool_from_busy_to_idle() {
        // Regression for the heartbeat counting a busy pool as fully idle, and
        // for the review slot muddying the count. Drive a four-slot pool (three
        // dev slots + one `review`-tagged slot) through busy -> idle. The count
        // is the *dev-slot* `N - K`: the three dev slots minus those holding an
        // active-category task. The `review`-tagged slot is excluded from the
        // pool throughout — serving or idle — so the count tops out at 3, never
        // 4, and never dips for the review slot's own occupancy.
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let name = "ghguard-idle-busy-to-idle";
        write_gh_project_ws_tagged(
            &home,
            name,
            &[
                ("alpha", &[]),
                ("bravo", &[]),
                ("charlie", &[]),
                ("review", &["review"]),
            ],
        );
        let project = load_project(name).unwrap();

        let publish = |board: Vec<IssueFile>| {
            let mut idx = BoardIndex::fresh(board);
            idx.repo = Some(github_board_repo("owner/repo"));
            seed_assignment_overlay(name, &idx.board);
            write_board_index(name, &idx).unwrap();
        };

        // Step 1: `alpha` holds an in-progress (active) task and the `review`
        // slot is serving a review (handoff) task. Of the three dev slots only
        // `alpha` is busy → 2 idle; the review slot doesn't count.
        publish(vec![
            in_progress_card("a", Some("alpha")),
            card_in("r", Column::review(), Some("review"), None),
        ]);
        assert_eq!(
            idle_workspace_count_warm(&project).unwrap(),
            Some(2),
            "alpha (active) busy → bravo, charlie idle; review slot excluded"
        );

        // Step 2: `a` reaches done and drops off the open board; the review
        // slot is still serving. No dev slot is busy → all 3 dev slots idle.
        publish(vec![card_in("r", Column::review(), Some("review"), None)]);
        assert_eq!(
            idle_workspace_count_warm(&project).unwrap(),
            Some(3),
            "no dev slot busy → three dev slots idle; serving review slot still excluded"
        );

        // Step 3: the review task is accepted and leaves the open board. The
        // review slot is now idle, but it stays out of the pool — the count
        // holds at 3 dev slots, it does not climb to 4.
        publish(vec![]);
        assert_eq!(
            idle_workspace_count_warm(&project).unwrap(),
            Some(3),
            "fully idle pool counts the three dev slots only, review slot excluded"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn idle_workspace_count_warm_ignores_a_handoff_task_still_on_a_dev_slot() {
        // The reported bug: a dev slot whose finished task moved to the
        // `handoff` category (review) kept counting busy because the card still
        // named it in `assigned_to`. A handoff card does not occupy the slot it
        // names — the dev pane is torn down at handoff and `workspace list`
        // probes it free. So the dev slot counts idle; the `review`-tagged slot
        // is excluded from the dev pool entirely.
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let name = "ghguard-idle-handoff-dev";
        write_gh_project_ws_tagged(
            &home,
            name,
            &[("alpha", &[]), ("bravo", &[]), ("review", &["review"])],
        );
        let project = load_project(name).unwrap();
        // `alpha` (a dev slot) still holds the review-column card. The handoff
        // card doesn't occupy it, and the review slot isn't in the dev pool →
        // both dev slots (`alpha`, `bravo`) idle.
        let mut idx = BoardIndex::fresh(vec![card_in(
            "r",
            Column::review(),
            Some("alpha"),
            None,
        )]);
        idx.repo = Some(github_board_repo("owner/repo"));
        seed_assignment_overlay(name, &idx.board);
        write_board_index(name, &idx).unwrap();
        assert_eq!(
            idle_workspace_count_warm(&project).unwrap(),
            Some(2),
            "handoff card on a dev slot leaves both dev slots idle; review slot excluded"
        );
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn idle_workspace_count_warm_matches_the_reported_multi_handoff_scenario() {
        // The exact scenario in the bug report: five dev slots, two holding an
        // in-progress (active) task (alpha, hotel) and three whose task handed
        // off to review while still named in `assigned_to` (bravo, charlie,
        // golf), plus an idle `review`-tagged slot. The heartbeat must report 3
        // idle dev slots — the three handed-off slots — matching what
        // `shelbi workspace list` shows, not undercount them as busy.
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let name = "ghguard-idle-reported";
        write_gh_project_ws_tagged(
            &home,
            name,
            &[
                ("alpha", &[]),
                ("bravo", &[]),
                ("charlie", &[]),
                ("golf", &[]),
                ("hotel", &[]),
                ("review", &["review"]),
            ],
        );
        let project = load_project(name).unwrap();
        let mut idx = BoardIndex::fresh(vec![
            in_progress_card("a", Some("alpha")),
            in_progress_card("h", Some("hotel")),
            card_in("b", Column::review(), Some("bravo"), None),
            card_in("c", Column::review(), Some("charlie"), None),
            card_in("g", Column::review(), Some("golf"), None),
        ]);
        idx.repo = Some(github_board_repo("owner/repo"));
        seed_assignment_overlay(name, &idx.board);
        write_board_index(name, &idx).unwrap();
        assert_eq!(
            idle_workspace_count_warm(&project).unwrap(),
            Some(3),
            "bravo, charlie, golf handed off → idle; alpha, hotel active; review excluded"
        );
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn idle_workspace_count_warm_counts_a_custom_active_gate_holder_as_busy() {
        // The core defect: an active-category status whose id is not the stock
        // `in-progress` (here an agent-owned `review-app` gate) was invisible to
        // the old `column == Column::in_progress()` check, so its holder was
        // miscounted idle. Resolving the category through the task's workflow
        // fixes it — `bravo`, parked in the gate, counts as busy.
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let name = "ghguard-idle-gate";
        write_gh_project_ws(&home, name, &["alpha", "bravo", "charlie"]);
        write_app_gate_workflow(name);
        let project = load_project(name).unwrap();

        let mut idx = BoardIndex::fresh(vec![card_in(
            "g",
            Column::from_status_id("review-app"),
            Some("bravo"),
            Some("app"),
        )]);
        idx.repo = Some(github_board_repo("owner/repo"));
        seed_assignment_overlay(name, &idx.board);
        write_board_index(name, &idx).unwrap();

        assert_eq!(
            idle_workspace_count_warm(&project).unwrap(),
            Some(2),
            "bravo holds the custom active gate → alpha, charlie idle"
        );

        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn get_errors_rather_than_returning_none_on_a_failed_read() {
        // The ready-marker path clears a marker on `Ok(None)` (task genuinely
        // gone) but defers on `Err`. A failed / rate-limit-parked read must be
        // `Err`, never `Ok(None)`, so a finished task is not stranded by a
        // cleared marker during an outage — the "no destructive action on a
        // failed read" guard for the ready-marker path.
        let _g = LOCK.lock().unwrap();
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let name = "ghguard-get-fail";
        write_gh_project(&home, name);
        set_test_gh_runner(|_| Err(shelbi_core::Error::Other("API rate limit exceeded".into())));
        let store = issue_store_for(name).unwrap();
        assert!(
            store.get("t").is_err(),
            "a failed single-issue read must be Err, not Ok(None)"
        );
        clear_test_gh_runner();
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&home);
    }
}
