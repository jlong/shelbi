# LLM session resume after restarts

Status: draft 2026-12-18, written by the `charlie` developer for task `llm-session-resume`. Awaiting John's review before implementation issues are filed.

## Goal

A restart should not cost an agent its conversation. After a Shelbi quit and reopen, a reboot, a supervisor relaunch after a crash, or `shelbi issue resume`, every Shelbi-managed LLM session (workspace workers first, then the orchestrator) comes back in the same conversation it was in, with a short note saying it was restarted. A cold start is the fallback, not the default.

The mechanism is the one the user named: give or capture each session's ID when it starts, store it hub-side, and pass it back with the harness's resume-by-ID flag on relaunch.

Related docs: [`Plans/resumable-task-sessions.md`](resumable-task-sessions.md) (2026-10-14 draft, the rework-and-bounce side of the same idea; see "Relation to resumable-task-sessions" below) and [`Plans/codex-parity-with-claude.md`](codex-parity-with-claude.md) (the Codex cold-start gap).

## Summary

- **Claude workers** move from `--continue` to an ID Shelbi mints: `--session-id <uuid>` on a fresh launch, `--resume <uuid>` on every relaunch of the same session. No capture step, no race.
- **Codex workers** can't be given an ID. Shelbi finds it after launch from the rollout Codex writes for the worktree, and relaunches with `codex resume <id> -C <worktree>`.
- **OpenCode workers** already run on a named session. The gap is that a crash relaunch starts a new generation. It should reopen the same one.
- **Crash relaunch** is the biggest gap: today it re-dispatches cold (`start_workspace_on_task`). It becomes a resume.
- **The orchestrator**: Codex (bridge thread) and OpenCode (fixed session ID) already resume. Claude cold-starts on every launch and moves to a stored ID, with the reload handoff as its first prompt.
- **Storage** is one runner-neutral ledger per workspace, generalized from today's `opencode-sessions.yaml`, plus one file for the orchestrator. Never under `.claude/`, never on the tracker.
- **Fallback**: if there's no ID, the runner changed, the transcript is gone, or the harness refuses the ID, Shelbi logs why and launches cold with today's resume prompt. It never blocks a dispatch.

## Per-harness research

Versions checked locally: Claude Code 2.1.352 and codex-cli 0.174.0 (both on the hub). Gemini, Amp, aider and cursor-agent are not installed on the hub, so their rows rely on the docs alone. **Updated 2026-12-23** from the spike ([`Research/llm-session-resume-spike.md`](../Research/llm-session-resume-spike.md)), which ran Claude Code 2.1.358, codex-cli 0.180.0, Grok 2.0.25 and OpenCode 2.6.6 interactively. Docs were read 2026-12-18. Note that `developers.openai.com/codex/*` now redirects to `learn.chatgpt.com/docs/*`.

### Main table

| | Claude Code | Codex CLI | OpenCode |
|---|---|---|---|
| **Resume by ID** | `claude --resume <id>` (`-r`; also takes a name or a `.jsonl` path; no value opens a picker) | `codex resume <id> [PROMPT]` (interactive), `codex exec resume <id>` (headless); app-server `thread/resume {threadId}` | `opencode --session <id>` (`-s`); reopens the session, or creates it with that ID if it doesn't exist |
| **"Most recent" instead** | `-c/--continue`: newest conversation in the cwd | `--last` (cwd-filtered unless `--all`) | `-c/--continue`: newest session in the directory |
| **Set the ID up front** | Yes: `--session-id <uuid>` (must be a UUID; a second launch with the same ID in the same folder fails "Session ID … is already in use"; from another folder it is accepted and makes a second transcript) | No. Codex mints a UUIDv7, and `/new` mints another | Yes in practice: Shelbi passes its own `ses_shelbi…` ID to `--session` and OpenCode creates it |
| **Learn the ID** | Not needed when minted. Also: every hook payload carries `session_id`, `transcript_path` and `cwd`; SessionStart `source` is `startup`, `resume`, `clear`, `compact` or `fork`. `/clear` changes the ID, a compaction keeps it (verified); `-p --output-format json` returns it; the file name is the ID | `exec --json` first event `{"type":"thread.started","thread_id":…}`; app-server `thread/start` result `thread.id`; hook payloads carry `session_id` (hooks need trust, and Shelbi wires none for Codex); the rollout's first line is `session_meta` with `id`, `cwd` (the real path, symlinks resolved) and `source` (`cli` for interactive, `exec` for `codex exec`); `CODEX_THREAD_ID` is exported to commands the agent runs (seen in the 0.174 binary) | Shelbi names it. Also `opencode session list --format json`, `opencode export`, and the server API (`GET /api/session?directory=…`) |
| **Transcript location** | `~/.claude/projects/<cwd with non-alphanumerics as ->/<id>.jsonl` (`CLAUDE_CONFIG_DIR` moves the root). Deleted after 30 days by default (`cleanupPeriodDays`) | `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-<ts>-<id>.jsonl` (`.jsonl.zst` also seen, but compression is off by default in 0.180). Written within about 1 s of the first prompt, before the reply, and not at all while idle; plus SQLite indexes (`state_5.sqlite`, `thread_history_1.sqlite`, `session_index.jsonl`). The path isn't documented and `codex migrate-rollouts` shows the format is moving | `~/.local/share/opencode/opencode.db` (`OPENCODE_DB`) |
| **Tied to the cwd?** | Stored by cwd, but resume by ID searches every project folder since v2.1.223. Verified: a session made in folder `a` resumed from folder `b`, and the transcript stayed in `a` | The ID lookup isn't filtered by cwd (only the picker and `--last` are). The session keeps its recorded cwd: verified that `exec resume` from `b` ran in `a`. Interactive resume asks when the cwds differ unless `-C` is passed (`tui.resume_cwd`) | Sessions carry their own directory; the list defaults to the current one |
| **Remote (devbox, mac2)** | Local files only ("same machine only"). Works over SSH because Shelbi runs `claude` on the remote host, so its `~/.claude` is there. The relaunch must land on the same machine | Same: local files, so resume on the machine that ran it | Same: a local DB on the machine running the server |
| **Missing or stale ID** | `No conversation found with session ID: <id>`, exit 1, no new session (verified) | Interactive: `No saved session found with ID <id>`, exit 1. `exec resume`: `thread/resume failed: no rollout found for thread id <id>`, exit 1. No new session from either (both verified) | `--session` creates a new empty session under that ID, so a stale ID silently becomes a cold start (verified). The ID must start with `ses` |
| **Caveats** | Restored on resume: history, model, and permission mode (terminal only, and never `bypassPermissions`). **Not** restored: `--plugin-dir`, `--mcp-config`, `--settings`, `--add-dir`, `--allowedTools`/`--disallowedTools`, so every relaunch must pass them again. The system prompt (including `--append-system-prompt[-file]`) is recorded on the first request and reused on resume until a compaction, unless `--system-prompt-snapshot off` (v2.1.257+). Two processes on one ID corrupt the transcript; `--fork-session` gives a copy a new ID. A big old session can show a "Resume from summary" dialog (`ready.rs` answers it for `--continue`) or, on paid plans, a newer "Resume this conversation?" one that `ready.rs` doesn't recognize. The spike couldn't make either appear, so whether `--resume` shows them is still open | Pass `-C <worktree>` so the TUI doesn't stop to ask about the cwd. Resume takes `-m`, `-s`, `-a`, `-c key=value` and the bypass flags, but not `--worktree`. A different model gets a one-time model-switch note; a different provider fails (`modelProviderMismatch`). `codex resume <id> <flags> [prompt]`; flags before `resume` also parse. A second process on a live thread stays open on "This conversation is open in another app" | **`--prompt` on a session that already has a conversation is left unsent in the composer** (verified on 2.6.6). Shelbi needs OpenCode 2.3 or later. Shelbi runs `--standalone` (a private server per pane). OpenCode V2 (shipped 2026-10-12) runs a shared background service, and V1 and V2 can't be installed side by side. Whether V1 session IDs migrate to V2 is unconfirmed |
| **Evidence** | `claude --help` (2.1.352); local probe (below); [CLI reference](https://code.claude.com/docs/en/cli-reference), [sessions](https://code.claude.com/docs/en/sessions), [hooks](https://code.claude.com/docs/en/hooks), [SDK sessions](https://code.claude.com/docs/en/agent-sdk/sessions) | `codex resume --help`, `codex exec resume --help`, `codex fork --help`, `codex features list` (`hooks stable`), 0.174.0; local probe; [CLI commands](https://learn.chatgpt.com/docs/developer-commands?surface=cli), [non-interactive](https://learn.chatgpt.com/docs/non-interactive-mode), [hooks](https://learn.chatgpt.com/docs/hooks), [app-server](https://learn.chatgpt.com/docs/app-server) | Spike on 2.6.6. [V1 CLI](https://opencode.ai/docs/en/cli), [V2 commands](https://opencode.ai/docs/cli/commands/), [server API](https://opencode.ai/docs/server/), [storage](https://opencode.ai/docs/troubleshooting/); Shelbi's own use in `crates/shelbi-agent/src/lib.rs` (`with_opencode_session`) |

### Local probes (2026-12-18, scratch folders `a` and `b`)

```
claude --model haiku --session-id $ID -p "Remember the word PELICAN…"   (in a)  -> ok
claude --session-id $ID -p …                                            (in a)  -> Error: Session ID … is already in use.
claude --resume $ID -p "What word…?"                                     (in b)  -> PELICAN   (transcript still only in a's folder)
claude --resume <unknown uuid> -p …                                              -> No conversation found with session ID: …  (exit 1)

codex exec --json "Remember the word HERON…"   (in a) -> first event {"type":"thread.started","thread_id":"01a2893a-…"}
codex exec resume <that id> "What word…?"      (in b) -> HERON; the rollout's turn_context cwd stayed a
codex exec resume <unknown uuid> …                    -> thread/resume failed: no rollout found for thread id … (exit 1)
```

Lesson for the spike: run harness probes from a home with no global `AGENTS.md` or `CLAUDE.md`. The Codex probe followed the user's global instructions and wrote a stray document to their ContextStore (since removed).

### Other runners Shelbi knows (`RunnerKind`)

`RunnerKind` (`crates/shelbi-core/src/model.rs:2061`) also has Grok, Antigravity, Pi and Generic. Antigravity and Pi resume with `--continue`, and Grok by ID since `resume-show-session` (`ResumeStrategy::Transcript`), and Generic cold-starts.

- **Grok Build** (`grok` 2.0.25, verified by the spike): `-s/--session-id <uuid>` names a new session and `-r/--resume <id>` reopens it, after a crash and from any folder. It takes the minted-ID path, with these differences from Claude:
  - An unknown ID doesn't exit in the interactive TUI. It opens a session picker and waits, so the transcript probe must run first.
  - The session is in `~/.grok/agent-host/sessions/<id>/session.sqlite`, not the documented `~/.grok/sessions/<folder>/<id>/`.
  - `/new` (alias `/clear`) mints a new ID, reported by a SessionStart hook. Shelbi deploys no hook to Grok workers (one brings up Grok's folder-trust question), so a relaunch after `/new` returns to the conversation from before it.
  - Tested with an API-key model, not a Grok login. [Sessions docs](https://docs.grok.com/build/features/sessions)
- **Antigravity (`agy`) and Pi**: not checked. Keep `--continue` until someone checks their resume-by-ID support.

### Appendix: other common CLIs

| CLI | Resume by ID | Getting the ID | Storage | Notes |
|---|---|---|---|---|
| Gemini CLI | `gemini -r <uuid>` (also `latest`, an index) | Hooks carry `session_id`; `--list-sessions` (current project only); no `--session-id` | `~/.gemini/tmp/<project_hash>/chats/`, per project, kept 30 days | Docs banner says it is being replaced by the Antigravity CLI for some plans. [CLI reference](https://geminicli.com/docs/cli/cli-reference/), [sessions](https://geminicli.com/docs/cli/session-management/), [hooks](https://geminicli.com/docs/hooks/reference/) |
| Amp | `amp threads continue T-…` | `amp threads list` | Server side ("a thread is not tied to the device") | Would resume across machines. [Threads](https://ampcode.com/docs/threads) |
| Aider | none | none | `.aider.chat.history.md` in the cwd | `--restore-chat-history` replays the file; nothing to capture. [Options](https://aider.chat/docs/config/options.html) |
| Cursor CLI | `cursor-agent --resume=<chatId>` (unconfirmed live: the CLI docs now redirect to Grok Build) | `cursor-agent ls` is interactive only, per forum reports | unknown | [Forum](https://forum.cursor.com/t/cli-headless-doesnt-work-with-ls-no-way-to-get-a-list-of-chat-ids/151821) |

## Current state in Shelbi

### How each runner resumes today

`RunnerAdapter::resume_strategy` (`crates/shelbi-agent/src/lib.rs:859`, enum at `:742`):

| Runner | Strategy | What a resume launches | Problem |
|---|---|---|---|
| Claude, Grok, Antigravity, Pi | `Transcript` | `--continue` appended by `with_continue` (`lib.rs:1184`, wrapper `:1249`), called from `workspace_launch_command_with_layer` (`crates/shelbi-orchestrator/src/workspace.rs:6447`) | Picks the newest conversation in the worktree. That's the wrong one if the slot has run another task, a review, or the user's own `claude` since. It's also why a provider switch has to turn resume off (`resume_workspace_on_task_with(…, false)`, `workspace.rs:3148`, called from `switch.rs:584`) |
| OpenCode | `NamedSession` | `--session ses_shelbi<hash(project, ws, task, generation)>` (`shelbi-core/src/opencode.rs:141`). The generation lives in `~/.shelbi/projects/<p>/workspaces/<ws>/opencode-sessions.yaml` (`shelbi-state/src/opencode_sessions.rs`). `begin_opencode_session` (`:112`) reuses it on a resume and bumps it otherwise (`workspace.rs:4264`) | The crash relaunch isn't a "resume", so it bumps the generation and starts a new conversation |
| Codex | `NativeThread` | For a worker, nothing: `resume_workspace_on_task_with` only resumes `Transcript`/`NamedSession` (`workspace.rs:3244`), so a Codex worker cold-starts with the "Resumed" banner | The cold-start gap called out in [`Plans/codex-parity-with-claude.md`](codex-parity-with-claude.md) ("Shelbi persists no Codex session/thread id") |
| Generic | `ColdBanner` | Task prompt again | Expected |

### Restart paths

| Path | Code | What it does now |
|---|---|---|
| Supervisor crash relaunch (worker) | `poller.rs:5416` → `redispatch_workspace` (`poller.rs:5553`) → `start_workspace_on_task` with `fresh_dispatch: false` | **Cold.** Re-sends the full task prompt in a new conversation, though `fresh_dispatch: false` already says "the same session coming back" (`workspace.rs:2618`) |
| Stranded slot after quit/reopen or reboot | `maybe_resume_stranded_dev_slots` (`poller.rs:6505`) → `resume_dev_workspace` (`:6724`) → `resume_workspace_on_task` (`workspace.rs:3138`) | `--continue` for Claude and the other `Transcript` runners, the same generation for OpenCode, cold for Codex. **Local slots only** (`poller.rs:6519`): a remote dead pane can't be told apart from a teardown |
| User reopens a pane that went down on purpose | `resume_stood_down_workspace` (`poller.rs:5492`) | Same as the stranded resume |
| `shelbi issue resume` | `crates/shelbi-orchestrator/src/mutate/resume.rs` → `resume_workspace_on_task` | Same as the stranded resume |
| Provider switch | `switch.rs:584` → `resume_workspace_on_task_with(spec, same_kind)` | Resumes only if the runner kind is unchanged; the switch handoff carries context otherwise |
| Review slot stranded or crashed | `maybe_resume_stranded_review_slots` (`poller.rs:6042`) → `load::resume_review_task` | A fresh Review agent load (cold) |
| Daemon restart alone | none | Sessions are their own detached processes and outlive the daemon, so there is nothing to resume. It matters only when the sessions died too (reboot, quit) |
| Orchestrator crash relaunch | `maybe_supervise_orchestrator` (`poller.rs:5605`) → `relaunch_orchestrator_session` (`lib.rs:665`) | Claude: cold, with `--append-system-prompt-file` plus the bootstrap prompt (`launch_with_bootstrap`, `lib.rs:1365`) and whatever `handoff.md` is on disk (`handoff.rs`). Codex: the bridge resumes its persisted thread (`codex-thread.json`, `wake.rs:69`). OpenCode: its fixed per-project session (`opencode.rs:154`). Grok, Antigravity, Pi: cold |
| Orchestrator quit/reopen, `shelbi reload`, Settings ▸ Restart orchestrator | `handoff.rs` asks the live orchestrator to write `handoff.md`; the next launch splices it into the prompt | Same per-runner split as the crash relaunch. The handoff is the only continuity a Claude orchestrator has |

The supervision rules (cap, backoff, deliberate versus crash) are in `crates/shelbi-app/src/supervision.rs`. On a resume, Claude gets its prompt pasted rather than as an argument (`effective_prompt_injection_for_spawn`, `workspace.rs:6467`), and `compose_resume_prompt` (`workspace.rs:7092`) writes the "**Resumed.**" banner. `ready.rs` answers Claude's resume-from-summary dialog and grants `RESUME_COMPACTION_GRACE`.

Already hub-side state that this plan extends:
- `opencode-sessions.yaml`, kept beside `status.yaml` rather than in it, because `status.yaml` is deleted when a slot is reaped and a reset generation would reopen an old conversation.
- `session-runner.json` / `session-handoff.md` (`shelbi-state/src/session_runner.rs`), which already define "the same session coming back" (crash relaunch, switch relaunch, stranded resume) versus a fresh dispatch.

## Design

### 1. One runner-neutral session ledger

Generalize `opencode-sessions.yaml` into `~/.shelbi/projects/<project>/workspaces/<ws>/agent-sessions.yaml`, keyed by task:

```yaml
current: fix-login            # task the slot's pane was last launched on
tasks:
  fix-login:
    runner: claude            # RunnerKind of the launch
    id: 7d2c6c1e-…            # the harness's own session/thread id
    id_source: minted         # minted | captured | derived (OpenCode) | none
    generation: 2             # bumped on every fresh (non-resume) launch
    machine: devbox           # where the transcript lives
    cwd: /home/jlong/src/shelbi/.shelbi/wt/golf
    command: claude           # the runner command (OpenCode's archive pass uses it)
    launched_at: 2026-12-18T14:02:11Z
    confirmed_at: 2026-12-18T14:02:40Z   # set once the pane was seen ready / the id was captured
    archived: false           # OpenCode archive pass, unchanged
```

- One write path: `begin_agent_session(project, ws, task, plan)` replaces `begin_opencode_session`, and returns a `SessionPlan` (below). The OpenCode archive pass reads the same file.
- Migration: read `opencode-sessions.yaml` when `agent-sessions.yaml` is missing, write the new file, and leave the old one in place for one release. This is Shelbi's own state, not a user-forked template, so no config-upgrade sniffer is needed.
- `status.yaml` mirrors the current ID, as it does for OpenCode today (`WorkspaceStatus::opencode_session` becomes `agent_session`), so `shelbi status`, the TUI and the desktop can show it.
- The orchestrator gets `~/.shelbi/projects/<project>/orchestrator-session.json`: `{runner, id, id_source, generation, instructions_hash, launched_at, confirmed_at}`. Codex keeps `codex-thread.json` (the bridge owns it) and OpenCode keeps its derived ID. This file is for Claude only: a Grok orchestrator starts a new conversation on every launch, with its handoff in the instructions.
- Never under `.claude/`, never in the worktree as the source of truth, never on the tracker. The ID is only meaningful on one machine, and a tracker write per dispatch costs GitHub budget.

### 2. Launch plan

`deploy_and_spawn` and the launch builder take a `SessionPlan` instead of a `resume: bool`:

```rust
pub enum SessionPlan {
    /// New conversation. `id` is Some when Shelbi can choose it (Claude, Grok, OpenCode).
    Fresh { id: Option<String> },
    /// Same conversation coming back.
    Resume { id: String, note: ResumeReason },
    /// No usable id: today's behavior (`--continue` for slots from before
    /// this change, the cold "Resumed" banner otherwise).
    Legacy,
}
```

It is decided in one place (`plan_session`) from `fresh_dispatch`, the ledger entry, the runner kind and a transcript probe. Per runner:

| Runner | Fresh | Resume |
|---|---|---|
| Claude | `claude <flags> --session-id <uuid>` + startup prompt as today | `claude <flags> --resume <uuid>` + the resume note pasted (`PromptInjectionSpec::paste()`, as `--continue` does today). `--permission-mode`, `--plugin-dir` and `--settings` are passed again on every launch, as Shelbi already does |
| Codex | `codex <flags> "<prompt>"` as today; capture the ID afterwards (§3) | `codex resume <id> -C <worktree> <flags> "<note>"`. |
| OpenCode | `--session <next generation id>` | `--session <same generation id>` **without `--prompt`**, then the resume note through the plugin's inbox (`send_through_opencode_inbox`). `--prompt` isn't sent on an existing conversation |
| Grok (confirmed by the spike) | `--session-id <uuid>` | `--resume <uuid>` + the resume note, only after the transcript probe passes |
| Antigravity, Pi | unchanged | `--continue` (unchanged) |
| Generic | unchanged | cold banner (unchanged) |

`with_continue` stays for `Legacy` only and is removed one release later.

### 3. Capture

- **Claude, Grok**: Shelbi mints a UUIDv4 before spawning and writes the ledger entry (`confirmed_at` empty). It sets `confirmed_at` when the readiness probe sees the pane up. Writing before the spawn means a launch that crashes in its first seconds still has an ID to probe for. A probe that finds no transcript just falls back (§5).
- **Claude `/clear`**: a `/clear` starts a new session ID mid-task. Shelbi's deployed `session-start.sh` (`MESSAGE_SESSION_START_SH`, `workspace.rs:5106`) already runs on every SessionStart, so it also writes the payload's `session_id` and `source` to `<worktree>/.shelbi/agent-session` (one line: `<id> <source>`). `plan_session` prefers that file over the ledger when it is newer and the runner is Claude, and copies it into the ledger. The hook script is rewritten on every dispatch, so this needs no sniffer. The payload is JSON on stdin, so read it with `sed`, the same way the Stop hook reads `msg_id` without `jq`.
- **Codex**: no up-front ID and no hooks Shelbi may wire (the only hook layers are user-owned `~/.codex` and `<repo>/.codex`; see `deploy_runner_hooks`, `workspace.rs:5298`). After the pane is ready, the hub runs a discovery script on the workspace's host:
  - List rollouts under `${CODEX_HOME:-~/.codex}/sessions` modified since `launched_at`.
  - Read each one's first line (`session_meta`) and keep those whose `cwd` is the worktree (compare real paths: Codex resolves symlinks) and whose `source` is `cli`.
  - If more than one remains, pick the one whose user messages include the startup prompt Shelbi wrote. The first `user` line is Codex's own `<environment_context>`, not the prompt.
  - A `/new` in the pane starts another thread that this match won't find; `CODEX_THREAD_ID` (below) is the only signal for it.
  - Record it as `id_source: captured`.

  The script is plain `sh` + `head` + `sed`, because remote hosts have no `shelbi`. It handles `.jsonl.zst` with `zstd -dc` when present. Retry for up to 60 s, since the rollout appears within about 1 s of the first prompt. If nothing matches, the entry stays `id_source: none` and the next relaunch cold-starts as today.
  - `CODEX_THREAD_ID` (exported to every command Codex runs) is a second signal worth taking for free: any `shelbi` CLI call from inside a Codex pane that finds it set can report it to the hub alongside `TASK_ID`.
  - The durable answer is running Codex workers on the app-server bridge the orchestrator already uses (`thread/start` returns the ID), which [`Plans/codex-parity-with-claude.md`](codex-parity-with-claude.md) proposes. Discovery is the bridge until that lands.
- **OpenCode**: derived, as today.
- **Orchestrator (Claude)**: minted the same way into `orchestrator-session.json`.

### 4. Relaunch: which paths resume

The rule is the one `session_runner.rs` already uses: **a launch with `fresh_dispatch: false` is the same session coming back, and resumes.** `fresh_dispatch: true` starts a new conversation.

| Path | Plan |
|---|---|
| Supervisor crash relaunch (worker) | `redispatch_workspace` calls the resume path instead of `start_workspace_on_task`, with reason `crash`. It still kills and respawns the pane and keeps the supervision budget. With no resumable ID it falls back to today's cold redispatch with the full prompt |
| Stranded slot after quit/reopen or reboot | `resume_dev_workspace` resumes by ID, with reason `quit` or `reboot` (taken from the slot's death record: a quit kill record versus no record and no `exit.json`) |
| Reopen of a stood-down pane | resume by ID, with reason `reopen` |
| `shelbi issue resume` | resume by ID, with reason `manual`. New `--fresh` flag forces a cold relaunch on the same worktree |
| Provider switch | same runner kind: resume by ID (model and effort flags apply on resume). Different kind: `Fresh`, with the switch handoff, as today. No more "turn resume off so `--continue` can't grab the wrong conversation" special case |
| Daemon restart (sessions alive) | nothing to do |
| Review slots | unchanged in this plan (cold Review load); listed as a follow-up |
| Orchestrator crash relaunch, quit/reopen, reboot, `shelbi reload` | Claude: `--resume <id>` with `--append-system-prompt-file` and `--plugin-dir` passed again, and the handoff (if any) plus the restart note as the first prompt instead of the full bootstrap prompt. If the composed instructions' hash differs from `instructions_hash`, add `--system-prompt-snapshot off` so the new instructions take effect (needs Claude ≥ 2.1.257; on older versions start fresh with the handoff). Codex and OpenCode: unchanged (already resume) |
| Settings ▸ Restart orchestrator | starts a **fresh** conversation (new ID) with the handoff. It is the user's "start over" lever (open question 1) |

**The resume note** replaces the full prompt on a real resume. It is short, because the conversation already holds the task:

```
Shelbi restarted this session (<reason: a crash | a Shelbi quit and reopen | a reboot | `shelbi issue resume`>).
Your conversation is intact and you are still on task `<id>`, branch `<branch>`, in the same worktree.
Background commands, monitors and jobs you started before the restart are gone: check `git status`
and `shelbi job list`, re-arm anything you need, then carry on. <undelivered messages / session handoff, if any>
```

For the orchestrator it also says to redo its first-reply steps (the template's "First reply of the session, or right after a `shelbi reload`" block), since its Monitor and drain loop died with the process. The cold fallback keeps `compose_resume_prompt` unchanged.

### 5. When not to resume, and the fallback

`plan_session` returns `Fresh` or `Legacy`, and logs `session task=<id> workspace=<ws> runner=<r> status=<fresh|resumed|unresumable> reason=<why>`, when:

1. **New work on the slot**: `fresh_dispatch: true` (`issue start`, an auto-dispatch, a load, an active gate's dispatch, a bounced issue's re-dispatch). A new generation and a new ID. The old entry stays for archiving.
2. **The task left the slot or left active**: already caught by `redispatch_superseded` and the stranded-slot checks. Nothing relaunches.
3. **The user asked for fresh**: `issue resume --fresh`, `issue start`, Settings ▸ Restart orchestrator, a provider switch to another runner kind.
4. **The ledger's runner differs** from the runner this launch resolves to (agent config edited in between).
5. **The transcript is gone**. A cheap probe on the workspace's host before the launch:
   - Claude: `ls "${CLAUDE_CONFIG_DIR:-$HOME/.claude}"/projects/*/<id>.jsonl`.
   - Codex: `ls "${CODEX_HOME:-$HOME/.codex}"/sessions/*/*/*/rollout-*-<id>.jsonl*`.
   - Grok: `ls -d "${GROK_HOME:-$HOME/.grok}"/agent-host/sessions/<id> "${GROK_HOME:-$HOME/.grok}"/sessions/*/<id>`. Required, not just cheap: Grok doesn't exit on an unknown ID.
   - OpenCode: `opencode api --standalone session.get --param sessionID=<id>` (the archive pass's call), because `--session` would silently create an empty session.
   - Missing transcript: reason `transcript-missing`. A probe that errors (host unreachable) is not "missing": the launch fails the way it does today.
6. **The harness refuses the ID anyway**: the pane exits within a few seconds with exit 1 and `No conversation found` (Claude), or `No saved session found` or `no rollout found` (Codex), in its final output. Grok never gets here: it stays open on a picker. The session's `exit.json` and `final.txt` hold both. That records `unresumable`, clears the ID, and relaunches cold **once**, without spending the crash budget.
7. **No ID recorded**: slots launched before this ships, or a Codex capture that failed. Claude and the other `Transcript` runners take `Legacy` (`--continue`) for this one launch; Codex takes the cold banner. Both match today's behavior.

A resume never blocks or fails a dispatch for a reason the cold path wouldn't also hit.

### 6. Remote machines

Every workspace is bound to one machine, and the transcript is on that machine, so resuming by ID on devbox or mac2 needs nothing new beyond the probe running over the existing SSH path. The ledger records `machine`. If a slot's machine changes (the user edits the project), the entry's machine no longer matches, and that counts as rule 4.

Two gaps stay out of scope:
- **Remote stranded slots are never auto-resumed after a reopen** (`poller.rs:6519`). That's a supervision decision, not a resume one (open question 2).
- **Moving a transcript between machines or hubs.** [`Plans/resumable-task-sessions.md`](resumable-task-sessions.md) covers it (export/import, the handoff summary).

### 7. Relation to `resumable-task-sessions`

That plan is about rework: a bounced task resumes its original conversation, possibly on another workspace, and the ID rides on the task (`session:` frontmatter). This plan is about restarts of a session that never left its slot, and keeps the ID hub-side per workspace.

They fit together. The ledger here becomes the source of truth that `issue rework` reads. Moving a session to another workspace (Claude `--fork-session`, Codex `-C`) and copying the ID onto the task are that plan's later phases. Recommendation: build this plan's Phases 1 to 3 first, and revise that plan's Phase 1 to read and write this ledger instead of adding a separate `session:` block (open question 3).

### 8. Desktop `restore-session` (#2827) and split panes

- `restore-session` (in progress on `hotel`) restores windows, project tabs and shell tabs after a quit or reboot, and adds a General setting "Restore previous session on launch". Reopening a project tab starts the project, and the hub's stranded-slot and orchestrator paths run from there. So that work decides *whether* a project reopens, and this plan decides *how* its agents come back. No shared code, no ordering dependency.
- The desktop toggle governs the client's windows and tabs. It should not turn hub-side agent resume off: workers resume when their project opens, whichever client opened it (open question 5).
- **Split-pane Runner › and Agent › panes** ([`Plans/split-panes.md`](split-panes.md) §2.5) are LLM sessions too. Their Ended card's **Relaunch** re-resolves the launch cold. A follow-up can save a session ID per pane in `panes.json` (Claude: mint with `--session-id` at pane launch) and offer **Resume** beside **Relaunch**. It isn't filed now because nothing relaunches a pane by itself, so it isn't a restart path.

## Implementation issues

Sized to file directly. 1 → 2 → 3 is the critical path. 4 and 5 can run in parallel after 1. 6 can follow any time.

### 0. Spike: verify interactive resume behavior (small, research only)

In an isolated folder with a home that has no global `AGENTS.md` or `CLAUDE.md`:
- **Claude interactive**: `--session-id` then `--resume <id>` with `--permission-mode`, `--plugin-dir` and `--settings`. Confirm that `/clear` and an auto-compaction change or keep the ID (read the SessionStart payload). Check whether the resume-from-summary dialog shows for `--resume` as it does for `--continue`.
- **Codex interactive**: `codex resume <id> -C <wt> <Shelbi's usual flags> "<note>"` shows no cwd prompt. Confirm the rollout file name and extension, the `session_meta` `source` for an interactive session, and how long until the rollout appears.
- **Grok**: `-s/--session-id` and `-r/--resume` (if it can be installed).
- **OpenCode**: check `opencode --session <unknown id>`, and which OpenCode major version Shelbi supports today.

Write the findings to [`Research/llm-session-resume-spike.md`](../Research/llm-session-resume-spike.md), and update this plan's tables where they differ.

- [ ] The findings doc exists and answers each question with a command and its output. (Exists: [`Research/llm-session-resume-spike.md`](../Research/llm-session-resume-spike.md). One answer is missing: whether the resume dialogs show for `--resume`.)
- [x] The tables in this plan are updated wherever the spike disagreed.

### 1. Runner-neutral session ledger (`shelbi-state`)

`agent-sessions.yaml` per workspace and `orchestrator-session.json` per project, as in §1, with locking (`update_agent_sessions`, the same read-modify-write under a lock as today). Migrate from `opencode-sessions.yaml`. Move the OpenCode archive pass and the `status.yaml` mirror over to it. No behavior change.

- [ ] A workspace with an `opencode-sessions.yaml` and no `agent-sessions.yaml` reads the same generations and IDs, and the archive pass still archives done tasks (existing tests pass against the new file).
- [ ] Round-trip tests for every field. `id_source` and `machine` are optional on read.
- [ ] Every test runs under its own `SHELBI_HOME`.

### 2. Claude workers resume by ID

`SessionPlan` in the launch builder (`workspace_launch_command_with_layer`, `deploy_and_spawn`).
- A fresh Claude launch gets `--session-id <minted uuid>`, written to the ledger before the spawn and confirmed on ready.
- A resume gets `--resume <id>` plus the pasted resume note.
- The transcript probe runs over the host's shell.
- `Legacy` falls back to `--continue` when there is no ID.
- `ready.rs` handles "Resume this conversation?" as well as "Resume from summary". The spike couldn't reproduce either, so capture the real screen first.
- `session-start.sh` records `session_id` and `source` for `/clear`.
- Event lines as in §5.
- Golden fixtures for the new argv (`golden.rs`).

- [ ] Dispatch a Claude task, kill its session process, then run `shelbi issue resume <id>`: the pane comes back with `--resume <that id>`, and the agent can answer a question about something said before the kill.
- [ ] Run another task on the same slot in between: resuming the first task still lands in the first task's conversation (the `--continue` failure this fixes).
- [ ] Delete the transcript file: the resume logs `status=unresumable reason=transcript-missing` and launches cold with today's banner.
- [ ] A slot whose task was dispatched before the upgrade resumes with `--continue` once and gets an ID on its next fresh dispatch.
- [ ] The same on a remote machine (devbox): the probe runs there and the resume works.

### 3. Crash relaunch and reopen resume the same session (all runners with an ID)

- `redispatch_workspace` (`poller.rs:5553`) goes through the resume path with reason `crash`.
- `resume_dev_workspace` and `resume_stood_down_workspace` pass `quit`, `reboot` or `reopen`.
- An OpenCode crash relaunch reuses the generation, and its resume note goes through the plugin's inbox, not `--prompt`.
- Early-exit detection (rule 6) relaunches cold once without spending the supervision budget.
- `issue resume --fresh` forces a cold relaunch.

- [ ] Kill a Claude worker's session process (a crash): the supervisor relaunches it with `--resume`, and the first prompt is the resume note naming the crash, not the full task body.
- [ ] Quit the project and reopen it (and separately, reboot the machine): every in-progress local Claude or OpenCode worker comes back in its own conversation.
- [ ] An OpenCode worker's crash relaunch keeps its `ses_shelbi…` ID (its generation is unchanged in the ledger).
- [ ] A resume refused by the harness causes one cold relaunch and a `status=unresumable` line, and doesn't count toward `supervision=gave-up`.
- [ ] `shelbi issue resume --fresh <id>` relaunches cold on the same worktree with a new ID.
- [ ] The `shelbi-app` supervision scenarios and both clients' smoke tests still pass.

### 4. Codex workers capture and resume their thread

- Rollout discovery on the workspace's host after ready (§3), recorded as `captured`.
- `CODEX_THREAD_ID` reported by `shelbi` calls from inside the pane, when present.
- A resume launches `codex resume <id> -C <worktree> <flags> "<note>"`.
- With no ID, the cold banner as today.
- Update [`Plans/codex-parity-with-claude.md`](codex-parity-with-claude.md)'s resume row.

- [ ] A Codex worker's ledger entry gets its real thread ID within a minute of its first turn, locally and on devbox.
- [ ] Kill the session process: the crash relaunch runs `codex resume <that id> -C <worktree>`, no cwd prompt appears, and the agent remembers earlier turns.
- [ ] A user's own `codex` session in the same worktree is never picked (discovery matches the startup prompt).
- [ ] A failed capture leaves `id_source: none` and the relaunch is today's cold start.

### 5. Claude orchestrator resumes by ID

- Mint the ID into `orchestrator-session.json`.
- A crash relaunch, quit/reopen, reboot and `shelbi reload` launch `--resume <id>`, passing `--append-system-prompt-file` and `--plugin-dir` again.
- The first prompt is the handoff plus the restart note, which tells it to redo its first-reply steps.
- `--system-prompt-snapshot off` when the instructions hash changed (fresh with the handoff on Claude older than 2.1.257).
- Settings ▸ Restart orchestrator starts fresh.
- Check `default_orchestrator.md.template` for wording that assumes every launch is a new conversation. If it changes, ship a `NeedsJudgment` config-upgrade sniffer with it.

- [ ] Kill the orchestrator's session process: it comes back in the same conversation (it can say what it was doing before), re-arms its event delivery, and `supervision=restart` is logged.
- [ ] Quit Shelbi and reopen it: same conversation, and the handoff still arrives once.
- [ ] Edit the orchestrator instructions, then `shelbi reload`: the resumed orchestrator follows the new text.
- [ ] Settings ▸ Restart orchestrator gives a new conversation.
- [ ] Codex and OpenCode orchestrators behave exactly as before (golden tests).

### 6. Show it, and Grok (small, after 2)

- `shelbi issue show` and `shelbi status` print the slot's session ID and whether the next relaunch will resume. A new `view` field needs its row in `desktop/docs/parity.md` and both clients.
- Grok takes the Claude path (the spike confirmed its flags), with the transcript probe required before every resume.

Built 2026-12-24 (`resume-show-session`):

- The line is `Claude Code 7d2c6c1e-… · resumes on relaunch`, while a slot holds the issue. The other answers are `continues the newest conversation on relaunch` (no ID, `--continue`) and `starts over on relaunch` (review slots, a changed runner or machine, a runner Shelbi can't resume).
- `working_sessions` in `workspace/session_plan.rs` decides it, by the checks `plan_resume` makes before it asks the machine. It doesn't look for the conversation itself, so a deleted one still shows as resuming.
- It travels on the board read (`BoardRead.sessions`), so a remote project shows it too. A Codex worker's line says `resumes` as soon as `resume-codex-workers` records an ID for it, with no change here.
- One probe looks in Claude's and in both of Grok's session folders.

- [x] Both clients show the session line, and `parity_doc` passes.
- [x] A Grok worker resumes by ID.

Follow-ups, not filed now: review slots resume their Review conversation; auto-resume of remote stranded slots (open question 2); Resume on split-pane Ended cards; `resumable-task-sessions` rework on top of the ledger; Codex workers on the app-server bridge.

## Open questions

1. **`shelbi reload` and Settings ▸ Restart orchestrator.** The proposal: reload resumes (it's a restart for new binaries or config), and Restart orchestrator starts a fresh conversation as the user's "start over" lever. Or should both resume, with a separate "Start a new conversation" action?
2. **Remote stranded slots.** After a reopen, only local slots auto-resume today, because a dead remote pane can't be told apart from a teardown. Keep that, or resume remote slots that have a recorded ID and a kill record that isn't deliberate?
3. **`resumable-task-sessions`.** Adopt this hub-side ledger as the source of truth and revise that plan's `session:` frontmatter block to read from it (recommended)? Or keep both?
4. **Codex workers.** Ship rollout discovery now (works today, depends on an undocumented file layout), or wait for workers on the app-server bridge (documented API, bigger change)? The recommendation is discovery now, replaced later.
5. **Desktop "Restore previous session on launch" off.** Should that also make agents cold-start when a project is opened? The recommendation is no: that setting is about windows and tabs.

## Decisions and issues (2026-12-23)

John asked to start this work. The open questions take the recommended answers:

1. `shelbi reload` resumes; Settings ▸ Restart orchestrator starts a new conversation.
2. Only local slots resume by themselves after a reopen, as today.
3. The hub-side ledger is the source of truth; [`Plans/resumable-task-sessions.md`](resumable-task-sessions.md) will read from it.
4. Codex workers use rollout discovery now.
5. The desktop's "Restore previous session on launch" setting doesn't change how agents come back.

Carrying a conversation to a different harness is separate: [`Plans/read-past-sessions.md`](read-past-sessions.md).

- [x] `resume-spike`
- [ ] `resume-session-ids`
- [ ] `resume-claude-workers`
- [ ] `resume-after-crash`
- [ ] `resume-codex-workers`
- [ ] `resume-orchestrator`
- [x] `resume-show-session`
