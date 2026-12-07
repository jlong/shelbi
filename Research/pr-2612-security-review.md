# PR 2612 security and correctness review

Date: December 7, 2026.

PR: https://github.com/jlong/shelbi/pull/2612
Reviewed head: ab6d2665b04720d0aafad4e6829257e4e31d4875.
Merge commit: bb51560040fbd15f09c1b423158296eb304eeb7b.

## Conclusion

The changes implement the three stated goals: more complete OpenCode model discovery, saving custom model inputs, and applying configured models at session launch. No evidence of a malicious payload, credential exfiltration, concealed execution, or unrelated changes was found. Two reproducible defects were identified and filed as opencode-model-followups. John authorized merging the contribution and fixing those issues separately. PR #2612 was squash-merged and the requested literal "Thanks!" comment was posted from jlong.

## Scope and method

Reviewed every added/deleted line across all 10 files (635 additions, 65 deletions), surrounding callers and state transitions, all added tests, and the unchanged execution/network helpers used by the new logic. The PR is one commit against merge base 4eb1b01d0b370005d3908b49d9647e4699dcab0a. Its older base does not revert the intervening main changes when merged; the three-way merge against main 429c5721 was clean.

| Area | Review |
| --- | --- |
| crates/shelbi-app/src/opencode_models.rs | Plugin readiness, fallback stabilization, deadlines, HTTP status parsing, environment capture, child process creation/cleanup, mock-server tests. |
| crates/shelbi-app/src/settings/agent_editor.rs | Normalized model comparison in differs(), including its effects on Save and dirty state. |
| crates/shelbi-orchestrator/src/opencode_plugin.js | Model parsing, configured model lookup, model comparison, new/resumed session detection, session creation/switching, event subscription ordering and retry behavior. |
| crates/shelbi-orchestrator/tests/opencode-plugin/plugin.test.mjs | Mock API additions and all new model-enforcement cases; checked what the mocks do and do not prove. |
| crates/shelbi-tui/src/shell/settings/agent_editor.rs | Custom model trigger-label change and surrounding input handling. |
| desktop/src/app_settings_tests.rs | Added custom-selection/save tests, including the searchable picker. |
| desktop/src/views/add_project.rs | Commit on Continue/Enter, clearing on runner change, preserving/refocusing the input, test coverage. |
| desktop/src/views/agent_editor.rs | Picker selection, dirty state, saving, leave prompt, reset/discard and runner-switch behavior. |
| desktop/src/views/harness_picker.rs | Input events/value normalization and shared picker rendering. |
| desktop/src/views/onboarding.rs | Custom input lifecycle and commit before Continue. |

## Security assessment

The merge diff changes no dependencies or lockfiles, package/build scripts, CI, install paths, file modes, symlinks, or binary assets. No unexpected control/bidirectional characters were found in added lines. There are no new external destinations, downloads, eval calls, shell interpolation of model names, credential-file reads, or persistent background startup changes.

The environment expansion is intentional and security-relevant: absent parent variables from the user's cached login-shell environment are passed to the locally resolved OpenCode child, with PATH replaced by the login search path. This includes exported provider keys. It does not print those values or send them to a new recipient in Shelbi code. OpenCode and its configured plugins remain a trusted boundary, as they are during ordinary agent launches. The private discovery server still binds loopback, uses a one-off password, and runs in a separately managed process group. The inherited-environment precedence defect below weakens the no-auto-update invariant.

Validated the newly used session.create and session.switchModel APIs, model reference schema, and plugin/model inventory behavior against official OpenCode v2.4.1 source, tag commit 6f0514052a3c859894ad01bb14cc14dda1e44b96:
- https://github.com/anomalyco/opencode/blob/v2.4.1/packages/core/src/plugin/host.ts
- https://github.com/anomalyco/opencode/blob/v2.4.1/packages/core/src/session/session.ts
- https://github.com/anomalyco/opencode/blob/v2.4.1/packages/schema/src/model.ts
- https://github.com/anomalyco/opencode/blob/v2.4.1/packages/core/src/plugin.ts

This is a source review and isolated test result, not a guarantee about author intent or every possible third-party OpenCode plugin.

## Reproduced findings

1. **P2: changing reasoning effort back to default keeps a stale explicit variant.** In opencode_plugin.js lines 292-296 at the reviewed head, sameModelRef treats missing target.variant as a wildcard. With stored provider/model#high and configured provider/model, setup records no switchModel call. Upstream compares both variants normalized with ?? "default". The follow-up should compare normalized variants and test high-to-default, default-equivalent, and matching-explicit cases.
2. **P2: login environment can override the forced no-auto-update setting.** In opencode_models.rs lines 228-234, command() forces OPENCODE_DISABLE_AUTOUPDATE=1 before applying inherited variables. If that map contains 0, the final command contains 0. Reproduced by extracting the exact function and inspecting Command::get_envs(), without launching OpenCode. Force the guard after applying the inherited map and add an environment-inspection regression test.

## Verification

Tests ran from a detached checkout under /private/tmp with a temporary SHELBI_HOME, cleared live hub/control variables and provider credentials, an OS sandbox denying live Shelbi state and credential directories, and offline Cargo/external HTTP blocked. No live OpenCode/provider integration was run, since OpenCode was not installed on this hub and real credentials were intentionally excluded.

- Node plugin tests: 10 passed.
- Model-discovery/related tests: 10 passed, live test ignored.
- Agent-editor model/state tests: 22 passed.
- OpenCode orchestrator tests: 41 passed.
- TUI: 1,244 passed, one ignored.
- Desktop OpenCode tests: 3 passed.
- Desktop add-project tests: 24 passed.
- Desktop onboarding tests: 4 passed.
- Desktop application smoke tests: 11 passed.
- git diff --check passed; clean three-way merge against current main.

The first harness accidentally set SHELBI_ROOT as well as SHELBI_HOME, preventing a fixture from selecting its own temporary home; that was corrected. The initial TUI run then failed 18 Git-fixture tests because the sandbox blocked John's SSH signing key. Rerunning with commit.gpgsign=false only in the test subprocess made all 1,244 TUI tests pass. No global Git configuration was changed. GitHub's sole reported Vercel failure was the normal external-contributor deployment authorization gate, not a code/build failure; no deployment authorization was granted.
