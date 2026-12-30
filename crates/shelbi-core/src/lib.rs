pub mod agent_manifest;
pub mod child_output;
pub mod duration;
pub mod error;
pub mod file_limit;
pub mod gh_cli;
pub mod github;
pub mod home;
pub mod icon;
pub mod integration;
pub mod login_env;
pub mod login_session;
pub mod matching;
pub mod model;
pub mod nav;
pub mod opencode;
pub mod platform;
pub mod process_group;
pub mod placeholders;
pub mod runner_models;
pub mod pool;
pub mod releases;
pub mod result;
pub mod review_path;
pub mod docs;
pub mod changelog;
pub mod scaffold;
pub mod session_health;
pub mod shell;
pub mod statuses;
pub mod system_appearance;
pub mod system_memory;
pub mod tracker_text;
pub mod workflow;
pub mod workspace_names;

pub use agent_manifest::{
    clamp_permission_mode, conversation_readable, is_known_permission_mode, model_suggestions, orchestrator_model,
    orchestrator_reasoning_effort, permission_mode_rank,
    reasoning_efforts, takes_model,
    resolve_agent_launch, AgentManifest, AgentRequires, ReasoningEffort, ResolvedAgentLaunch,
    RunnerManifestConfig, PERMISSION_MODES,
};
pub use duration::{display_duration, format_duration, parse_duration};
pub use error::{Error, GhTokenProbeFailure, Result};
pub use file_limit::raise_file_limit;
pub use home::{account_home_dir, home_dir};
pub use icon::{IconSetting, ProjectIcon};
pub use integration::{CapabilityLadder, IntegrationMode};
pub use login_env::{
    build_session_env, capture_env_bounded, current_shelbi_exe, login_shell_env,
    pin_shelbi_binary, scrub_project_scoped, session_child_env, session_child_env_for, PROJECT_SCOPED_VARS, SESSION_SOCK_VAR,
    SCRUBBED_TERMINAL_VARS, SHELBI_BIN_VAR,
};
pub use model::{
    checks_for_task, checks_for_task_in_workflow, ci_timeout_for_workflow,
    danger_paths_for_project, danger_paths_for_workflow, default_dialog_signatures,
    default_prompt_injection, detect_project_shapes, normalize_project_name, validate_agent_id,
    validate_branch, validate_branch_prefix, validate_project_name, validate_task_id,
    validate_workflow_name, Agent, AgentDefaults, EditDeny,
    AgentRules, AgentRunnerSpec, AwarenessMode, BudgetConfig, Column, ConfigMode, DialogSignature, DiskConfig, ForwardMode,
    GitConfig,
    HeartbeatConfig, GithubConnection, Host, IssueTrackerBackend, IssueTrackerConfig, JiraConnection,
    LinearConnection, Machine, MachineKind, MergeStrategy, GitHost, OrchestratorSpec, ParamDiagnostic,
    Project, ProjectAgentConfig, ProjectRunnerConfig, ProjectShape, ProjectTreeKey,
    MachineOffline, PromptInjectionKind, PromptInjectionSpec, Reachability, ReviewConfig, RunnerKind, Session, SessionConfig, SessionProject, Status, Issue, IssuePr, PrCi, PrState, deserialize_issue_pr, pr_number_from_url,
    IssueLaunchConfig, IssueZenConfig,
    WorkspaceSpec, ZenChecks, ZenConfig, ZenDangerPaths, BUILTIN_DANGER_PATHS,
    DEFAULT_BUDGET_GRAPHQL_HIGH, DEFAULT_BUDGET_GRAPHQL_LOW, DEFAULT_BUDGET_GRAPHQL_MEDIUM,
    DEFAULT_BUDGET_REST_RESERVE, DEFAULT_BUDGET_SLOW_REFRESH_SECS,
    DEFAULT_DISK_LOW_FREE_GIB, DEFAULT_DISK_TARGET_CAP_GIB,
    DEFAULT_ISSUE_REFRESH_SECS, DEFAULT_LINEAR_REFRESH_SECS, DEFAULT_WORKFLOW_NAME, GIB, HEARTBEAT_DEFAULT, ISSUE_MOVED_KEY, ISSUE_MOVED_LOCAL, ISSUE_RANK_KEY, KNOWN_OPTIONAL_TASK_FIELDS,
    local_git_host_only, LOCAL_PROJECT_FIELDS,
    MAX_TASK_ID_LEN, RESEARCH_WORKFLOW_NAME, SHARED_PROJECT_FIELDS, SUBTASK_WORKFLOW_NAME, TASK_WORKFLOW_NAME,
};
pub use opencode::{
    efforts_for_variants, opencode_fallback_dialog_signatures, opencode_orchestrator_session_id,
    opencode_orchestrator_session_title, opencode_session_id, opencode_session_title, opencode_unsupported_message, opencode_version_supported,
    parse_opencode_models, parse_opencode_version, OpenCodeModel, OPENCODE_DISCLOSURE,
    OPENCODE_INSTALL, OPENCODE_MIN_VERSION, OPENCODE_NO_CEILING_NOTE, OPENCODE_UPGRADE,
};
pub use runner_models::{
    parse_antigravity_model_entries, parse_antigravity_models, parse_grok_models, parse_pi_models,
    split_antigravity_effort_suffix, AntigravityModel, PiModel,
};
pub use process_group::signal_process_group;
pub use releases::{ReleasesConfig, TagGlob};
pub use result::{IssueResult, ResultOutcome, RESULT_ENV_VAR, RESULT_WORKTREE_PATH};
pub use docs::{DocsConfig, DocsSource, DocsSyncMode};
pub use changelog::{ChangelogConfig, ChangelogSource};
pub use nav::{NavConfig, NavView};
pub use placeholders::{extract_placeholders, substitute_placeholders};
pub use session_health::{
    classify as classify_session, HealthTransition, RealSessionProbe, SessionHealthTracker,
    SessionProbe, SessionReading, TickVerdict, DEFAULT_LOST_THRESHOLD,
};
pub use review_path::{
    join_review_url, normalize_review_path, review_url_for_issue, ReviewPathError,
    ISSUE_REVIEW_PATH_KEY,
};
pub use shell::shell_escape;
pub use statuses::{default_project_statuses, ProjectStatus, ProjectStatuses, TrackerName};
pub use system_memory::{format_bytes_short, recommended_workspace_count, total_memory_bytes};
pub use workflow::{
    default_workflow, research_workflow, substitute_review_url, subtask_workflow, task_workflow, InlineIdentityField,
    Owner, Produces, Requirement, ResolvedReviewRecipe, ReviewServe, Status as WorkflowStatus, StatusCategory, Transition,
    TransitionAction, Workflow, WorkflowZenConfig,
};
pub use workspace_names::WorkspaceNamePreset;

/// How long a test waits for real background work (a thread, a process, `git init`)
/// before it gives up. Long, so a slow machine doesn't fail the test. A passing one takes
/// no longer for it: each wait ends as soon as the thing happens. A test that always runs
/// into its limit needs a short one of its own.
#[cfg(test)]
pub(crate) const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);
