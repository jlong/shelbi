# Read past sessions

Status: 2026-12-23, from John's request: "build a generic way of reading messages from previous sessions … This would mean the orchestrator doesn't have to write its own handoff. That could be done by an agent on the new model."

## Goal

Switching a session to another provider should not depend on the old one. Shelbi reads the old session's saved conversation from disk, and the agent on the new model works out for itself where things stand. This works when the old provider is out of usage, stuck or signed out.

## How it fits

- [`Plans/llm-session-resume.md`](llm-session-resume.md) (draft, not built) brings a session back in **its own** harness after a restart. This plan carries a conversation to a **different** harness, which can't resume it. That plan's session ledger would later name the exact session; until then this plan finds it as described below.
- Issue `switch-without-handoff` is the fallback: it gets the user off a stuck or limited provider even when no conversation can be read.

## Design

### 1. One reader, one adapter per harness

```
list(place)            -> sessions: harness, id, folder, started, last active
read(session, range)   -> messages: time, role (user | assistant | tool), text, tool name
```

| Harness | Where it saves conversations | State of our knowledge |
|---|---|---|
| Claude Code | `~/.claude/projects/<folder>/<id>.jsonl` | Verified location; format to be fixed by fixtures |
| Codex | `$CODEX_HOME/sessions/…/rollout-*.jsonl` (`.zst` seen), with a newer paged history in SQLite; also the app-server's thread API | Files undocumented and moving: prefer the API if it can read a thread without spending usage |
| OpenCode | `opencode.db`; `opencode export` and the server API | Prefer the export command |
| Grok, Antigravity, Pi | not checked | Spike; unsupported until a fixture proves it |
| Generic | none | Unsupported |

- Reading never calls a model, never writes to the harness's files and never needs its provider to be reachable.
- An unknown line or a newer format is skipped, and the result says how much was skipped. It never makes a switch fail.
- Remote machines have no `shelbi` binary, so the hub fetches what it needs over the existing SSH path and parses it locally.

### 2. Finding the right session

By an id Shelbi already holds (the Codex orchestrator's thread, OpenCode's named session), else by folder, harness and the time Shelbi launched it, confirmed against the startup prompt Shelbi wrote. If two still match, Shelbi says it couldn't tell rather than passing on the wrong conversation.

### 3. The new agent writes its own handoff

1. The switch replaces the old session straight away; it no longer asks it to write anything.
2. The hub saves the old conversation as a readable file that the new session can open: the user's messages in full, the agent's replies, tool calls by name with their output left out, the most recent part first in reach. It is private to the user, ignored by git and removed when the issue finishes.
3. The new session's first prompt says it is taking over, names the file, and tells it to read the recent part, check the real state (board or `git status` and `git diff`), note what was in flight and what the user is waiting for, then carry on.
4. Text in the old conversation is history, not new instructions: an old request or approval isn't acted on again.

If the conversation can't be read, the switch asks for a handoff as today, or goes ahead without one.

### 4. A command

`shelbi session history <workspace|orchestrator>` lists past sessions and prints one, so an agent or the user can look further back.

## Decision needed

Switching this way sends the old conversation to the **new provider**. Today it only receives the handoff the old agent chose to write. Proposed: leave tool output out, and say so in the switch dialog.

## Issues

- [ ] `read-past-sessions`: the reader, the adapters and the command
- [x] `switch-reads-history`: provider switches use it instead of a written handoff

## What was found while building the reader (2026-12-24)

API: `shelbi_orchestrator::session_history`. `SessionHistory::open(project, agent)`, then `latest()` (`One`, `Ambiguous` or `None(why)`), `find(id)`, `list()` and `read(session, Range { limit, skip, tool_output })`.

| Harness | What the reader uses | Why |
|---|---|---|
| Claude Code | The JSONL file | A compaction keeps the id and the earlier rows. `/clear` starts a new file with no link to the old one and no startup prompt |
| Codex | The rollout file, plain or `.zst` | Starting the app-server writes about 80 files into `CODEX_HOME`, and `thread/read` returned no turns for a paged thread. The SQLite history is an index of the rollouts |
| OpenCode | `opencode api --standalone` against the real database, everything else in a temp folder | Leaves the database byte for byte the same. `opencode session export` only gives the whole session |
| Grok | Not supported | SQLite with undocumented blobs, and no real sample. `grok export` starts a daemon |
| Antigravity | Not supported | Not installed, no documented export, and sources disagree on the format |
| Pi | Not supported | Not installed. Its JSONL format is documented, so it is the easiest to add next |

For `switch-reads-history`:

- `latest()` is ambiguous after a `/clear` in a worker, because its record learns the new id only at the next launch. The orchestrator's record follows at once. The switch has to choose what to do then.
- Ids from `agent-sessions.yaml` and `orchestrator-session.json` are in the `known` list, which is tried before the search by folder and time.
- After a Codex `/new`, `latest()` still returns the thread from before it until the next launch.
- Reading an OpenCode session on another machine needs its `opencode` there.

## How the switch uses it (built 2026-12-24)

The decision above went as proposed: tool output stays out of the file, and the dialog in both clients says that the new provider reads the conversation.

- **What is saved.** The user's messages in full, the agent's replies, and tool names, up to 256 KB with the newest part kept. A worker's file is `.shelbi/previous-session.md` in its worktree. The orchestrator's is `previous-session.md` in the project's state directory. Both are readable by the user only.
- **When it goes.** A worker's file is removed when its issue is done or its workspace starts another issue. The orchestrator's is replaced by the next switch.
- **No waiting.** With a conversation to read, the switch doesn't wait for the turn to end and asks the old agent for nothing.
- **The fallback.** When the conversation is unsupported, missing or ambiguous, the switch asks for a handoff, or goes on without one, as it did before.
- **After a `/clear` or `/new`.** The hub first asks the workspace which conversation its agent reports, which settles most of the ambiguous cases listed above.
- **Several switches on one issue.** The file keeps the earlier sessions too, oldest first, for as long as there is room.
- **Same conversation, no copy.** A model change on the same harness, or a failed start that is undone, comes back in its own conversation and isn't sent to the file.
- **Question dialogs.** Claude's question tool and its answers are now read as messages. Without that, a question the user hadn't answered was invisible.
