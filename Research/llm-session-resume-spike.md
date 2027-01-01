# LLM session resume spike

Spike for [`Plans/llm-session-resume.md`](../Plans/llm-session-resume.md), task `resume-spike`, run 2026-12-23 on the hub (macOS).

## What changes for the plan

Resume by ID works in all four harnesses, including after `kill -9`. Five things differ from the plan or were missing from it:

1. **OpenCode doesn't send `--prompt` when the session already has a conversation.** It leaves the text in the composer until someone presses Enter. Shelbi resumes OpenCode this way today, so a resumed OpenCode slot probably sits idle with its note unsent. This is from reading Shelbi's code plus testing OpenCode alone; it wasn't run through Shelbi.
2. **Grok doesn't exit on an unknown ID.** It stays open on a session picker, so "exited with code 1" never fires. Check that the session exists before launching.
3. **Interactive Codex words the unknown-ID error differently** from `codex exec`: `No saved session found with ID <id>`, not `no rollout found`.
4. **`/new` in Codex and Grok changes the ID**, as `/clear` does in Claude. The plan only covered Claude.
5. **Claude has a second resume dialog**, "Resume this conversation?", which `ready.rs` doesn't recognize.

**Not answered:** whether Claude's resume dialogs show for `--resume` as they do for `--continue`. Neither appeared for either flag here, so there is nothing to compare. See "Resume dialogs" below.

## How it was tested

| Harness | Version |
|---|---|
| Claude Code | 2.1.358 |
| Codex | codex-cli 0.180.0 |
| Grok Build | 2.0.25 |
| OpenCode | v2.6.6 |

- Each ran interactively in a real terminal (a private tmux server), in a throwaway `HOME` with no logins and no global `AGENTS.md` or `CLAUDE.md`.
- All of them talked to a small fake model server on localhost. It answers `I see N user messages. The word is X`, and knows the word only if the request contains it. A right answer after a resume means the harness really sent the old conversation.
- Real models, logins and conversations weren't used. Two OpenCode launches did reach a real service with test lines such as "Remember the word MAGIC-GULL": one went to Anthropic with the dummy key, one to OpenCode's free hosted model before its config had loaded. Both services refused them.
- The limit of this method: it shows what the CLIs do, not what depends on a real account.

## Claude Code

### Resume by ID after a crash: works

```
$ claude --permission-mode auto --plugin-dir <plug> --settings <file> --session-id 070eaf1f-… 'Remember the word MAGIC-PELICAN.'
⏺ I see 1 user messages. The word is PELICAN.
$ kill -9 <pid>
$ claude --permission-mode auto --plugin-dir <plug> --settings <file> --resume 070eaf1f-… 'You were restarted. What word?'
⏺ I see 2 user messages. The word is PELICAN.
```

A SessionStart hook in the project, in the plugin and in the `--settings` file all ran, each with `source=resume` and the same `session_id`.

With only `claude --resume <id>`, the plugin and `--settings` hooks did not run and the plugin's command was gone (`No commands match "/spikecmd"`). Auto permission mode was restored. So the plan is right that the flags must be passed every time.

### `/clear` changes the ID, compaction keeps it

SessionStart payloads, shortened:

```
source=startup session_id=b777f516-…   first launch
source=compact session_id=b777f516-…   auto-compaction (trigger "auto", 970,015 tokens before)
source=resume  session_id=070eaf1f-…   resumed
source=clear   session_id=9b4ea629-…   /clear in that session: a new ID and a new transcript
```

Both IDs work after a `/clear`: the old one reopens the old conversation, the new one the new conversation. The new ID can be resumed even if Claude is killed before the next prompt. So `session-start.sh` has to record the ID on `clear`, or a relaunch brings back the conversation the agent had cleared.

### Resume dialogs: not reproduced

The test session was 5 hours old with 240,000 tokens, close to the case that showed the dialog in September.

| Setup | `--continue` | `--resume <id>` |
|---|---|---|
| API key | no dialog | no dialog |
| API key, `CLAUDE_CODE_RESUME_THRESHOLD_MINUTES=1` and `CLAUDE_CODE_RESUME_TOKEN_THRESHOLD=1000` | no dialog | no dialog |
| Made-up subscription token | no dialog | no dialog |
| Made-up Max plan login | no dialog | no dialog |

Because `--continue` never showed it either, this says nothing about whether `--resume` differs. A likely reason is that the dialog needs a price served for a real plan: text in the binary says the price is absent with "no subscription plan, no rate served for the model or plan".

What the docs and binary do say:

- [The sessions page](https://code.claude.com/docs/en/sessions) describes a dialog titled "Resume this conversation?" on Pro, Max and Ultra plans, for a long conversation after a long break or on a different model. It offers **Resume** and **Start a new conversation**. It talks about resuming in general and doesn't limit it to `--continue`.
- It says a different dialog with **Resume from summary** can also appear.
- In 2.1.358 that option reads `Resume from summary (instant, recommended)`, above `Resuming the full session uses a lot of your usage limits.` Both phrases `is_resume_summary_dialog` looks for are still there.
- Neither phrase is in "Resume this conversation?", so that dialog would run into the readiness timeout.

**Recommendation:** handle both dialogs for `--resume` as well as `--continue`. Capture the real screen of the new one before writing its matcher, from the first long worker that shows it. Don't answer it with a bare Enter until its default option is known.

### Unknown and reused IDs

```
$ claude … --resume <unknown uuid> 'hello'
No conversation found with session ID: 82937768-…        [exit 1, about 1 s]
$ claude … --session-id 070eaf1f-… 'hello'               same folder
Error: Session ID 070eaf1f-… is already in use.          [exit 1]
```

- The reuse check is per folder. The same `--session-id` from another folder was accepted and made a second transcript with the same ID.
- The transcript appeared 1.5 s after launch, before the model had answered (the reply took 5 s). A session killed with no prompt sent has no transcript: `--resume` fails as above, and the same ID can be used again with `--session-id`.

## Codex

### Resume by ID after a crash: works, no folder prompt

```
$ codex --no-daemon -c 'model_reasoning_effort="high"' 'Remember the word MAGIC-CRANE.'
• I see 2 user messages. The word is CRANE.
$ kill -9 <pid>
$ codex resume 01a2a646-4dda-… -C <wt> --no-daemon -c 'model_reasoning_effort="high"' 'You were restarted. What word?'
• I see 3 user messages. The word is CRANE.
```

- The note was sent without a key press, and the resumed session kept writing to the same rollout file.
- It also works without `--no-daemon` (the shared server), which is how Shelbi launches Codex on this branch.
- Options before the subcommand parse too: `codex --no-daemon -c … resume <id>`.
- Without `-C`, from another folder, Codex stops on a menu: `Working directory · resume`, with `1. Use session directory` and `2. Use current directory`. With `-C`, no menu.

### Rollout file

`~/.codex/sessions/2026/12/23/rollout-2026-12-23T23-19-15-01a2a646-4dda-7eb3-9bd5-32cc71b709ca.jsonl`

- **Extension:** plain `.jsonl` for all of them. `codex features list` shows `local_thread_store_compression` as `under development, false`, so `.jsonl.zst` isn't written by default.
- **First line**, shortened: `{"type":"session_meta","payload":{"id":"01a2a646-…","cwd":"…/wt/cx","originator":"codex-tui","source":"cli","thread_source":"user","history_mode":"paginated"}}`
- **`source`:** `cli` for an interactive session, with or without the shared server. `exec` for `codex exec`.
- **`cwd` is the real path.** Launched through a symlink, it recorded the target. Compare it with the resolved worktree path.
- **The first `user` message isn't the prompt.** It is `<environment_context>…`. The prompt is a later `user` line (index 7 here, counting from 0).

### When it appears

| Launch | Rollout appears |
|---|---|
| With a prompt | 0.6 to 1.0 s after launch. With a model that took 5 s to answer, it appeared at 1.0 s and the reply at 6.2 s |
| With no prompt | Not at all while idle; right after the first prompt is sent |

So it follows the prompt, not the reply. The 60 s retry in the plan is ample.

### Other behavior

- **`/new` starts a new thread** with its own rollout, same `cwd` and `source`. Matching on the startup prompt would find the thread from before `/new`.
- **Unknown ID:** ``ERROR: No saved session found with ID 01a2a646-0000-…. Run `codex resume` without an ID to choose from existing sessions.`` [exit 1]
- **Second process on a live thread:** it stays open and shows `This conversation is open in another app`, with `r retry  f fork`. After `kill -9` the thread is free again, so ending the old process first is enough.

## Grok Build

`-s/--session-id` and `-r/--resume` work as in Claude, except for an unknown ID.

```
$ grok --permission-mode auto --model fake --session-id 5e1ba8ae-… 'Remember the word MAGIC-IBIS.'
$ kill -9 <pid>
$ grok --permission-mode auto --model fake --resume 5e1ba8ae-… 'What word?'
I see 3 user messages. The word is IBIS.
```

- **From another folder:** resume works and reopens in the session's own folder.
- **Unknown ID, interactive:** Grok says `No session found with ID: …`, opens a `Resume session` picker and keeps running, with the note unsent.
- **Unknown ID, `grok -p`:** `Error: No session found with ID: …` [exit 1].
- **Reused `--session-id`:** interactive shows `Session creation failed: Session ID … is already in use.` on the welcome screen and keeps running. `grok -p` exits 1.
- **Where the session is:** `~/.grok/agent-host/sessions/<id>/session.sqlite`. The bundled docs describe `~/.grok/sessions/<folder>/<id>/`, but only `prompt_history.jsonl` was written there. Check both places before a resume.
- **`/new` (alias `/clear`) mints a new ID.** SessionStart hooks report it: `source` is `new` for a launch and for `/new`, and `load` for a resume.
- **Folder trust:** Grok asked `Do you trust the contents of this directory?` in a new folder once a global hook was configured. It will hold up a launch until answered.

Tested with an API-key model, not a Grok login.

## OpenCode

**Supported version:** 2.x only, 2.3 or later (`OPENCODE_MIN_VERSION` in `crates/shelbi-core/src/opencode.rs`). An older one is refused with "Shelbi needs OpenCode 2.3 or later". The hub has 2.6.6.

### Unknown ID: creates a session

```
$ opencode --standalone --session ses_shelbi0123456789abcdef9999 --prompt 'Remember the word MAGIC-ROBIN.'
I see 1 user messages. The word is ROBIN.
$ opencode api --standalone session.get --param sessionID=ses_shelbi0123456789abcdef9999
{"data":{"id":"ses_shelbi0123456789abcdef9999", …
$ opencode api --standalone session.get --param sessionID=ses_shelbi00000000000000000000
{"_tag":"SessionNotFoundError", …}   HTTP 404 Not Found   [exit 1]
```

There is no warning, so the plan's `session.get` check is needed, and it works. IDs must start with `ses`: `--session foo` gives `Expected a string starting with "ses"`.

### `--prompt` on an existing session isn't sent

```
$ opencode --standalone --session <existing id> --prompt 'Second note'
submitted by itself?   not in 25 s, 0 requests reached the model
after pressing Enter   1 request
```

- Same result in four separate sessions, after `kill -9` and after a hangup.
- Without `--prompt`, typing the note and pressing Enter works.
- `opencode run --session <id> '<note>'` (headless) sends it.
- One exception: a session whose only earlier turn had failed did send its `--prompt`. The rule OpenCode uses wasn't found.

**What this means for Shelbi today:** `with_startup_prompt` in `crates/shelbi-orchestrator/src/workspace.rs` adds `--prompt` on a resume too. OpenCode has no screen check there, so the launch is logged as `unverified` and reported as fine. Shelbi's plugin wasn't loaded in these tests, so confirm with a real slot.

**Recommendation:** on a resume, leave `--prompt` out and send the note through the plugin's inbox (`send_through_opencode_inbox`), as `shelbi message` does.

One more trap: `opencode models` and similar commands try the shared background service unless given `--standalone`.
