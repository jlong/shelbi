# Shelbi Remote API

How a phone (and later a remote window) reads and acts on a hub. Built in rm-api; the plan is [Shelbi Remote](../Plans/shelbi-remote.md).

## Where it lives

- `shelbi-remote-api`: the messages, types only (sans-IO), and `replay::lost`, the check the recordings use.
- `shelbi-client-core::remote`: the blocking client a phone runs (`RemoteClient`).
- `shelbi-client`'s relay: the `remote` service (`RelayService::Remote { project }`).
- `shelbi-orchestrator::remote_api`: the hub's end (`serve`, the `Gate`, the local backend, the policy file).

## The contract

- One protocol number, for the first message and the framing only (`PROTOCOLS`). The two sides pick the highest they share. With none shared, the hub answers `refused` naming the side to update (the older one).
- Features are the contract. Each call names one feature; the client declares what it knows in its hello, and the hub answers with every feature it knows, each available or missing with a reason: `unsupported` (this Shelbi doesn't know it), `turned_off` (turned off on this hub), `not_allowed` (not for this device) or `unsettled` (the hub's `remote.yaml` doesn't read, so it offers nothing; the welcome's `notice` says why).
- The Shelbi version travels both ways but only to show and explain, never to decide what works.
- Within a feature, only add. Unknown fields, kinds, methods and features are ignored. A change that can't be additive is a new feature name. `plugin.<name>.<feature>` is reserved for plugins.
- A feature isn't a permission: the hub checks every request (`Gate`). It refuses an unlisted or missing feature, a feature the client didn't declare, and, on a connection opened for one project, another project or a machine-wide call. Quitting Shelbi or detaching clients aren't methods at all.
- A method the hub doesn't know is `unknown_method`; a method it knows whose arguments don't read is `bad_request`.
- The hub resends its list (`features`, with its `notice`) when the policy changes; the client follows it. The client agrees with the welcome on its reader thread before it reads anything after it, so a list sent right after the welcome is never lost.
- Change notes (`changed`, with topics) come only to a client that declared `changes.notify`, and only for its project on a scoped connection. The client reads again.
- No message goes past `MAX_MESSAGE_LEN` (32 MiB, the relay's limit too). A review's diff past it is cut short: files are left off the end, named in `omitted`, and `note` says so. Any other answer that large is `too_large`, so the client is answered at once rather than waiting out its timeout.

## Writes

Every write except `add` names the state it expects (`IssueRevision`: status plus updated_at, the daemon's expected-state gate). A stale write is refused with kind `stale` and a sentence like "web-12 moved to review since you last looked (you saw it in in-progress). Nothing was changed: refresh and try again."

- **Edit** names the text it replaces (`expect_title` with `title`, `expect_body` with `body`; one without the other is `bad_request`). The daemon refuses the edit when the stored text differs. This is what protects a GitHub or Linear board, where a same-status revision bump reads as Shelbi's own write.
- **Accept** names the commit reviewed: `head`, as `Review.head` and `ReviewDiff.head` gave it (the review slot's `HEAD`; empty when the changes can't be read). For an issue with a branch:
  - The hub re-reads the slot's head and refuses as stale when it moved. When the head can't be read, the accept is refused with why (`failed`): nothing could hold the merge to what was reviewed.
  - Otherwise the daemon is sent `MutationKind::ApproveReviewed { head }` (control protocol v17), and its merge lands that commit and nothing else. A pull request merges with `gh pr merge --match-head-commit <head>`, so GitHub refuses it if the head moved, however late. A branch merged with git (through origin, or in a repo with none) is read once, refused unless it is at `head` ("branch `x` moved after it was reviewed ..."), and merged by that commit. A branch that doesn't descend from the target is rebased for the merge only. Under Zen, the commit CI graded and the reviewed one must be the same.
  - An issue with no branch (it hands off a result) has nothing to merge, and is accepted as a plain `Approve`.
  - A person's own accept (TUI, desktop app, CLI) still sends `Approve`, unpinned.
  - What's left: a `push_branch` before `merge` on the accept edge still pushes the local branch first. If that publishes a commit nobody reviewed, the merge is refused, but the commit stays pushed.
- **Zen** is `set_zen { to, expected }`: set to `to` when it is `expected`, in one step under `state.json`'s lock (the daemon's `StateWrite::SetZen`, control protocol v17). Already at `to` is a success, so two phones turning it off at once both end off. Paused is its own mode, not "on".

The hub's writes go through a `HubDaemon`: this machine's daemon (`LiveDaemon`) in a real relay, and the daemon's own code run in-process in `local.rs`'s tests (`mutate::apply_expecting`, the gate the daemon's control socket runs too).

## Policy

`<shelbi home>/remote.yaml`, re-read every 5s:

```yaml
turned_off: [review.diff]
devices:
  phone:
    not_allowed: [review.accept]
# A device not listed above. Absent: no limits. "*" is every feature.
other_devices:
  not_allowed: ["*"]
```

- No file: everything is offered.
- A file that can't be read or parsed, or is empty, fails closed. That includes a key it doesn't know, so a typo can't grant anything, and a save that truncates first, caught between. The relay keeps the last policy that read, and with none offers nothing, as `unsettled`, with the reason in the welcome's `notice`. The notice names the file (`remote.yaml`), never its path.
- A file that read and then vanishes (an editor saving by deleting and writing again) keeps its last policy for one recheck (5 s, by time, as a relay's connections share the reader) before it counts as removed. A file that was never there means the defaults at once.
- The device is the relay's hidden `--device <name>` argument, set by the phone's line in `authorized_keys` ([Phone pairing](phone-pairing.md)), never by the client's own hello. A relay whose device isn't paired refuses to start, and one whose device is removed exits.
- A relay started with `--device` offers only what a phone needs: `remote`, and `session` for the orchestrator's and the workspaces' agents (what the API's `attach` names). `query`, `control`, `changes`, `pane`, `drop`, `simulator` and `session`'s other targets are refused, so device limits can't be gone around through `control`. The relay's own session list and `Open` by short id are refused too (`RelayServices::refuse_local_sessions`): the list is empty and an `Open` answers an `OpenError`. Without `--device`, both work as before.

## Older hubs

A relay without the `remote` service answers `unknown relay service` (or is a v1 relay). The client turns both into `HubTooOld { needs: FIRST_SHELBI_VERSION }`: "Shelbi on devbox needs 0.19.0 or later for this. Update Shelbi on devbox."

## Recorded answers and requests

`crates/shelbi-remote-api/recorded/current/` holds what this build's hub answers and what its client sends: the hello and one request per method (a test fails when it is out of date; `SHELBI_RECORD_REMOTE=1` rewrites it). Each release copies it to `recorded/<version>/` (`scripts/release/record-remote-api.sh`; `check-version.sh` refuses a tag without it).

- `shelbi-client-core`'s `remote_recorded` replays every folder's answers against the current client.
- `shelbi-orchestrator`'s `remote_api_recorded` sends every folder's requests to the current hub: each must read as its method and not be refused as unknown or unreadable. An older phone from the store talks to newer hubs.
- Both decode each message, encode it again, and require every recorded value to survive (`replay::lost`). Every field has a default, so without this a renamed field would read as an empty one and pass.

## Needs you

The desktop's notification rules moved to `shelbi_app::notify`; `needs_you()` gives the same items the desktop notifies about, and the remote API's `needs_you` call uses it. Across every project, one that can't be read is listed in `unread` with why, rather than left out quietly.
## Remote windows on the desktop

A desktop window on another machine agrees on features by the same rules, with its own list (`shelbi_remote_api::window`, names `window.<what>`). `shelbi remote list --json` carries the far list, and each side decides from the two lists; versions only pick which machine a sentence says to update.

- **Needed:** `window.read`, `window.command`, `window.changes`, `window.sessions`. Without one, or from a Shelbi that lists nothing, the project opens in the terminal view.
- **Optional:** everything else. The window opens in full, one line says what is missing, and each command, screen or request gives the same reason.
- **A new query, request, service or command** needs its feature in `shelbi_app::window_features`, whose matches have no wildcard arm. Use a new feature name when an older side could not serve it.
- **Unknown kinds** cost only themselves. An answer the window saves back (workflow, agent and key files) is read strictly instead.
- **Saves** merge over the file, so a key this build does not know stays. A hub refuses a settings request with a field it can not read.
- **Recordings:** `crates/shelbi-app/recorded/window/<version>/`, made by the same release script as the phone recordings.
