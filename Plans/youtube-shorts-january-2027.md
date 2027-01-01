# YouTube Shorts: January 2027

A month of daily YouTube Shorts about Shelbi, January 1 to 31, 2027. About a third make the case for Shelbi (**P**, persuasive) and two thirds show it working (**D**, demo). The order builds a story week by week: the problem, the orchestrator, the quality bar, your own machines, then trust and Zen.

Grounded in [`Product/positioning.md`](../Product/positioning.md) and [`Product/vision.md`](../Product/vision.md). Every claim below is a shipped feature; see "Claims to keep honest" before scripting.

## Format

- **Length:** 30 to 50 seconds. One idea per short.
- **Hook:** the first spoken line, said in the first 2 seconds, over the most visual moment.
- **Picture:** vertical 1080×1920, real screen recordings of the macOS app or TUI, cropped and zoomed so text reads on a phone. Burned-in captions (most viewers watch muted).
- **Voice:** developer-flat, per the positioning copy rules. Clear over clever, first-order benefits only, every claim backed by a mechanism you can see on screen. No em dashes in captions or titles.
- **End card (2 seconds):** "One agent to talk to. Workers do the rest." plus shelbi.dev and the GitHub link.
- **Demos run for real.** Record on a real project (Crown & Keep, Zest Icons or Shelbi itself) so the board and tasks look lived in. Speed up waits, and say so on screen ("4 minutes later").

## The calendar

### Week 1: the mess of tabs (Jan 1 to 7)

| Day | Type | Title | Hook | On screen |
|---|---|---|---|---|
| Fri 1 | P | Count your agent tabs | "How many agent tabs do you have open right now?" | Six terminal tabs, each a busy agent, cycling fast. Cut to one Shelbi window with the same work on a board. |
| Sat 2 | D | The wrong tab | "I just gave my database migration instructions to the agent fixing CSS." | Reenact the wrong-tab reply. Then the fix: you only ever type to the orchestrator, and it routes. |
| Sun 3 | P | The agent that's been waiting two hours | "This agent asked me a question at 10 a.m. It's noon." | A forgotten tab with a waiting prompt. Then Shelbi: a worker's question or blocking dialog lands with the orchestrator, which tells you. |
| Mon 4 | D | Install to first task | "From nothing to an agent working on a task. Let's time it." | `brew install`, `shelbi init`, the orchestrator's first-boot questions (how many workspaces, what to name them), first task dispatched. A timer in the corner. |
| Tue 5 | P | You are not a scheduler | "Who's done? Who's stuck? Who needs you? That's a job, and it shouldn't be yours." | A worker finishes and goes to review, and the orchestrator hands that workspace the next ready task on its own. Nobody touched anything. |
| Wed 6 | D | A lazy request becomes a real task | "Watch me ask for something badly." | Type "the events log rotation thing from yesterday, fix it." The orchestrator writes a scoped issue with acceptance criteria. Slow down on the result. The positioning doc calls this the single most convincing moment. |
| Thu 7 | P | Inbox Zero, for agent work | "New idea while all your agents are busy? Don't hold it in your head." | Mid-flight, dump three ideas on the orchestrator. Workers keep going undisturbed and the backlog grows. "It doesn't do the work, so there's nothing to derail." |

### Week 2: one agent to talk to (Jan 8 to 14)

| Day | Type | Title | Hook | On screen |
|---|---|---|---|---|
| Fri 8 | D | Five ideas in thirty seconds | "Five things I want done. Thirty seconds. Go." | Rapid-fire requests to the orchestrator; five cards appear in backlog, each written up. |
| Sat 9 | D | One task, backlog to done | "This is the whole life of a task in Shelbi." | Follow one card: backlog, todo, in progress on a worker, review, done, then its changelog entry. |
| Sun 10 | P | Why tasks beat giant prompts | "Agents are good. They're better with a smaller job." | Side by side: one huge prompt drifting vs. the same feature as four focused tasks finishing cleanly. |
| Mon 11 | D | From plan to tasks | "I write the plan. The orchestrator writes the tasks." | A markdown plan in Shelbi's docs; "break this into tasks"; cards appear, each linking back to the plan. Items get checked off the plan as they land. |
| Tue 12 | D | Workers ask, the orchestrator answers | "My worker had a question. I never saw it." | A worker asks the orchestrator over the message channel, gets an answer back and keeps working. You only hear about it if it needs your call. |
| Wed 13 | P | Big features and one-line fixes, same system | "A typo fix and a three-week feature walk into a board." | Both flow through the same columns. Big ones split into tasks, small ones are one task. Nothing special-cased. |
| Thu 14 | D | The orchestrator doesn't forget | "Tell it to check back in an hour. It will." | `shelbi remind in 1h`, a long test suite as a `shelbi job`, the result arriving as an event. The Jobs & Reminders page in the app. |

### Week 3: the quality bar (Jan 15 to 21)

| Day | Type | Title | Hook | On screen |
|---|---|---|---|---|
| Fri 15 | P | Put the quality bar in the system | "More agents usually means you trust the code less. It doesn't have to." | The review pile growing with each new tab, vs. a board where every task passes the same gates before it reaches you. |
| Sat 16 | D | An agent whose job is to break your PR | "This reviewer's only job is to prove the change wrong." | The adversarial review preset on a column, catching a real bug and bouncing the task back with findings. |
| Sun 17 | D | QA against the acceptance criteria | "Did it do what the task asked? Something should check." | The QA preset checking acceptance criteria against the running change. |
| Mon 18 | D | A security pass on every diff | "Every change gets a security review. Not just the ones you remember." | The security preset (defensive diff review) flagging an issue. |
| Tue 19 | D | Review the running app, not the diff | "I don't review this PR by reading it. I click through it." | A review workspace boots the branch's dev server; click around the actual change, then accept or bounce. |
| Wed 20 | D | Your workflow is a YAML file | "These columns are mine. Here's the file." | Open `workflows/task.yaml`, add a column with an agent on it, and watch the board change. |
| Thu 21 | P | Boundaries make autonomy safe | "You don't give agents more freedom by trusting harder. You add gates." | Recap of the week: the gates are what let you step back. Sets up Zen. |

### Week 4: your machines, your files (Jan 22 to 28)

| Day | Type | Title | Hook | On screen |
|---|---|---|---|---|
| Fri 22 | D | Workers on your other computer | "My laptop is writing the plan. My desktop is doing the work." | Add a machine over SSH; tasks dispatch to workspaces on it. Tap ⌘ twice to switch machines. |
| Sat 23 | D | Close the laptop, the agents keep going | "I'm closing my laptop mid-task. Watch." | Close the lid, reopen later. The remote agents kept working and the session is right where it was. |
| Sun 24 | P | Nothing hosted | "Where does your code go when an agent orchestrator runs it?" | No cloud, no control plane, no account: a daemon on your machines, over SSH you already trust. |
| Mon 25 | D | Your board is just files | "I'm going to grep my kanban board." | `cat` a task's markdown, `grep` the board, `git diff` a workflow. No database. |
| Tue 26 | D | Same agent, terminal and Mac app | "Two windows. One agent. Same keystrokes." | The TUI and the macOS app attached to the same session, showing the same agent typing at once. |
| Wed 27 | D | Pick the agent CLI per role | "Claude for this, Codex for that." | Set runners per agent; switch providers when a session runs out of usage, without losing the work. |
| Thu 28 | D | Agents come back after a crash | "I just rebooted mid-task. Let's see what happened to my agents." | Reboot or kill a pane. Workers come back to their own conversation and carry on. |

### Days 29 to 31: trust (Jan 29 to 31)

| Day | Type | Title | Hook | On screen |
|---|---|---|---|---|
| Fri 29 | D | Zen Mode | "I turned this on and went to lunch." | `shelbi zen on`. The orchestrator promotes backlog work, merges what clears your gates, and tells you what landed and what needs you. Make the point that it's a choice you make, once your gates catch what you would. |
| Sat 30 | D | The changelog writes itself | "I didn't write any of these release notes." | The Changelog page filling as work merges: plain-language entries, screenshots, PR links. |
| Sun 31 | P | One agent to talk to | "A month ago I had eleven tabs open." | Montage of the month's best moments. Before and after: the tab mess vs. one conversation and a board. Install CTA. |

## Alternates

Swap these in if a day's demo isn't ready or a new feature deserves a slot:

- **Running agents follow light and dark.** Flip macOS appearance and watch every pane re-theme live (shipped Dec 24).
- **Read an agent's earlier conversations**, whichever tool ran them.
- **Projects without Git.** The Research workflow, for work that isn't code.
- **Split shells in a workspace** with the Shell button, on a local or remote machine.
- **Docs inside Shelbi:** plans and decisions shared by you and every agent.

## Claims to keep honest

From the positioning doc's fact-check. Check each script against these:

- Say "coding agents" in titles and hooks. Naming Claude Code, Codex and others inside a demo is fine (Jan 27).
- The QA, security and adversarial reviewers **come in the box, but you put them on a column yourself**. Don't imply they gate every board by default.
- Zen's report is the orchestrator telling you what happened, plus check and CI output. It isn't a formatted digest feature.
- The desktop app is macOS only (Apple silicon, macOS 15 or later). No Linux desktop claim.
- Remote machines run the `shelbi` binary, installed once. Don't say "zero install."
- Don't lead with table stakes (parallel agents, worktrees, auto-PRs, "has a desktop app"). Lead with the orchestrator, tasks, the gates, your own machines and plain files.
- Default column names are backlog, todo, in progress, review, done, canceled.
- Time the Jan 4 install on a clean machine before putting a number in its title.

## Production plan

- **Batch-record by setup.** One session per setup: the tab-mess reenactments (days 1 to 3), a fresh-machine install (4), a busy real project board (5 to 14), reviewer presets wired onto a test workflow (15 to 21), a two-machine setup (22 to 28), a Zen run (29 and 30).
- **Bank a week ahead.** Have days 1 to 7 cut and scheduled before Jan 1.
- **Cross-post** each one to X, LinkedIn and Facebook. At 50 seconds, all fit X's 2:20 limit.
- **Track** views, average watch time, and GitHub stars and installs the day after each post. After week 2, compare persuasive against demo.

## Open questions

- Voiceover, or captions and music only?
- On camera for the hook, or screen only?
- Which project to demo on: something public like Crown & Keep, or Shelbi itself?
- Posting time, and which short to pin as "start here." Jan 6, the lazy-request beat, is the strongest candidate.
