# Tailnet machines: status, picker, setup and Tailscale SSH

Status: plan, revision 2, ready for John's review (2026-12-15). Nothing is built yet.

## Changes in revision 2

John's decision: Part C (Tailscale SSH) stays in full, built after A and B.

- **One answer in every process.** The daemon, the CLI and the apps each hold their own connections, so the shared file now carries when a machine last answered, and one function decides from that file (sections 3 and 4).
- **No daemon, no problem.** The daemon exits when no local project is open. An app that needs the status then reads it itself, under the same lock. With no remotes, nothing polls (section 3).
- **The ping line no longer blames SSH for Shelbi's own failures** (section 9).
- **Tailscale SSH is never switched under running workers,** and its undo waits for a browser approval. Where the undo can't run, Shelbi only guides (section 10).
- **The suggested policy rule is narrow:** from the hub only, not from every device with a tag (section 10).
- **Settings move to Settings ▸ General** (section 6).
- **No protocol bump,** so nobody loses native remote windows (section 4).
- **The relay's real error becomes its own change,** for everyone, with or without Tailscale (`tn-relay-reason`).
- **Dispatch to an offline machine:** refused at once when Shelbi starts it, one real attempt when you do (section 4).
- **Breakdown:** 19 smaller subtasks. Setup no longer waits for the pickers.

Two review notes didn't match Tailscale's code, so the plan says what the code does:

- `tailscale set --ssh` counted down 5 seconds in 1.80. From 1.90 on it asks `[y/N]`, and **without a terminal it changes nothing**. Either way Shelbi passes `--accept-risk=lose-ssh`.
- `tailscale ssh`, the client command, is refused only by the App Store build. It runs in the standalone build on mac1. It is the Tailscale SSH **server** that both Mac apps refuse.

## Summary

For people whose remotes are on a tailnet:

1. **Offline status.** When Tailscale says a machine is offline, Shelbi says so at once ("devbox is offline · last seen 2h ago"). An unreachable relay reads as Shelbi's problem only when the machine is online. When it comes back, Shelbi reconnects promptly.
2. **Machine picker.** Add Machine, the Connect dialog and the New tab offer the tailnet's machines. Typing a host by hand stays.
3. **Remote setup.** Pick a machine and Shelbi installs itself there. This works for any SSH host.
4. **Diagnostics.** When a machine is online but Shelbi can't connect, `tailscale ping` says whether the network or the machine is at fault.
5. **Tailscale SSH**, off by default: sign in with the tailnet identity instead of SSH keys.

While there are remotes to watch, the daemon runs `tailscale status --json` every 20 seconds, works out which configured hosts are tailnet peers, and publishes one small file that the CLI, the TUI and the desktop app read. There is no new dependency and no API key.

**People who don't use Tailscale see no Tailscale**, apart from one quiet line in Settings. Two improvements here aren't about Tailscale and reach everyone: an unreachable machine shows its real SSH error (`tn-relay-reason`), and remote setup is better (Part B).

**Worth knowing before you approve it:** Tailscale SSH helps less here than it sounds. devbox already uses it, mac2 can't, and only ohmacky would change (section 10).

## Decisions already made (John, 2026-12-15)

- **Invisible without Tailscale.** With no `tailscale` CLI, with Tailscale stopped or logged out, or for a host that isn't a peer: no Tailscale UI (no empty "Tailnet" section, no "not on tailnet" label, no install nag). Machine state shows exactly as it does for everyone else.
- **On by default when detected.**
- **Read-only, with one exception.** The only change Shelbi may make is `tailscale set --ssh` on a remote, with explicit consent for each machine. It never edits the tailnet policy.
- **Every Tailscale setting is global**, never in a project's YAML. The choice for each machine is keyed by host, so a host used by several projects behaves the same in all of them.
- **Tailscale SSH is off by default**, and plain SSH keeps working. It is in this plan in full, built after A and B.
- **A setting, "Use Tailscale for machine status"**, whose main job is turning it off. Off means Shelbi never runs `tailscale`. Without Tailscale it shows at most one quiet line with the toggle disabled. It is on **Settings ▸ General**, so people with only remote projects, or none, can reach it.
- **Integration: the `tailscale` CLI**, polled every 15 to 30 seconds with a cache. It works for the App Store and standalone macOS installs and for Linux, needs no keys, and has every field we need.

| Not now | Why |
|---|---|
| LocalAPI socket | It could push peer changes, but the only client is in Go, it is hard to reach from the App Store build's sandbox, and it isn't a stable contract. A possible later upgrade. |
| Cloud admin API (`api.tailscale.com`) | Needs stored API keys and adds nothing the local status lacks. |
| `tsnet` / libtailscale | Only useful as a transport, which is out of scope. |

One caveat to design for: `tailscale status --help` warns that the JSON "has changed between releases and might change more in the future". So the parser reads only the fields listed below, ignores the rest, and treats anything it can't read as "no Tailscale".

## What this setup looks like today

Captured on mac1 on 2026-12-15 with Tailscale 1.106.4 (standalone macOS build). ohmacky was really offline at the time.

| Machine | `HostName` | `DNSName` | IP | `OS` | `Online` | `LastSeen` |
|---|---|---|---|---|---|---|
| mac1 (`Self`) | `MacBook Air (4)` | `mac1.<tailnet>.ts.net.` | 100.x | macOS | true | zero |
| mac2 | `John’s MacBook Air (2)` | `mac2.<tailnet>.ts.net.` | 100.118.110.94 | macOS | true | zero |
| devbox | `devbox` | `devbox.<tailnet>.ts.net.` | 100.94.14.119 | linux | true | zero |
| ohmacky | `ohmacky` | `ohmacky.<tailnet>.ts.net.` | 100.98.82.122 | linux | **false** | 2026-12-15T14:50:00.1Z |
| John's iPhone | **`localhost`** | `iphone-14-pro.<tailnet>.ts.net.` | 100.x | iOS | true | zero |

What that teaches us:

- **Never match or show `HostName`.** mac2's is "John’s MacBook Air (2)". The iPhone's is `localhost`, so matching on it would map an SSH host called `localhost` to a phone. The name we use is the first label of `DNSName`.
- **`LastSeen` is `0001-01-01T00:00:00Z` while a peer is online.** Treat the zero time as "none".
- **`Active` is not a status.** It was `true` for ohmacky while offline.
- **The gain is real.** `ssh ohmacky` took the full 10 second connect timeout to fail. `tailscale status --json` answered in 0.03 s.
- **Online does not mean Shelbi works.** For about two minutes the same morning, `shelbi workspace list` said ``relay to `devbox` is unreachable`` while devbox was online and plain `ssh devbox` answered in 0.7 s. It then cleared on its own. The cause can't be recovered, because the hub throws away the relay's stderr (`remote_session.rs:155-163`). This plan keeps it.

Facts read from Tailscale's source at v1.106.4, because checking them live would have meant stopping Tailscale:

- With `--json`, the CLI prints the status and exits 0 in every backend state, including `Stopped` and `NeedsLogin`. It exits 1 only when it can't reach the local service. (That last case was confirmed live: "failed to connect to local Tailscale service; is Tailscale running?")
- `Peer[].Online` means "connected to the control plane". It is not a reachability test. A peer can read offline and still answer over the LAN, or read online and refuse SSH.
- `Self.Online` means this machine is receiving the tailnet map. When it is false, everything said about peers may be out of date.
- A peer whose online state is unknown also reports `Online: false`, with no `LastSeen`.

## 1. Detection

### Finding the CLI

First match wins. This checks for files and runs nothing:

1. `tools.tailscale` in `~/.shelbi/config.yaml`. A new key in the existing `tools:` block, config file only.
2. `tailscale` on the login shell's `PATH` (`shelbi_core::login_shell_env`), which covers Homebrew, NixOS and Linux packages.
3. `/usr/local/bin`, `/opt/homebrew/bin`, `/usr/bin`, `/run/current-system/sw/bin`.
4. macOS: `/Applications/Tailscale.app/Contents/MacOS/Tailscale`. It is both the app and the CLI, so it is always run with `TAILSCALE_BE_CLI=1`.

On mac1, `/usr/local/bin/tailscale` is a small script that runs the app's binary. It works with a minimal `PATH` and from processes the daemon starts, both checked.

When nothing is found, look again every 5 minutes while there are remotes, and whenever Settings or a picker opens. Installing Tailscale needs no restart of Shelbi.

### Gate: does reading the status launch a stopped Mac app?

**Result (2026-12-15, `tn-probe`): the standalone app fails the plain read, and passes with the port check below.** The check is built in.

If John quits Tailscale, a poll must not bring it back. Tailscale's source can't settle this, because on a Mac the CLI is the app's own binary and that part is closed. So it was tested before any polling is merged:

| Case | What was done | Result |
|---|---|---|
| Standalone app 1.106.4, quit (mac2) | 20 plain status reads over 5 minutes, half through `/usr/local/bin/tailscale` and half through the app's binary | **Fails.** The app doesn't reopen, but the first read turns the VPN connection back on within a second. Tailscale itself stays `Stopped`, so no traffic moves, but macOS shows the VPN as connected. |
| Same, with nothing run | 1 minute after quitting | The VPN stays off. |
| Same, with the port check | 10 checks over 5 minutes | **Passes.** The VPN stays off and no Tailscale process appears. One plain read right after turned it on again, so the read is the cause. |
| App Store app, quit | Not tested (decided 2026-12-15: skip it for now) | Shelbi doesn't use Tailscale with this build. |
| Linux hub, `tailscaled` stopped | Not tested live | Expected to pass: the Linux CLI only connects to the service's socket and exits 1 without it. `tn-qa` can confirm it. |

In the run with the port check, the app ignored the request to quit, so its process was stopped and its VPN disconnected by hand. That left the same state as the first run's normal quit: no app, VPN off, port refused.

So Shelbi checks that Tailscale is running, without its CLI, and runs the CLI only when it is:

- **Standalone:** `/Library/Tailscale/ipnport` is a link, readable by anyone, that names the app's local port. Connect to that port and close. Refused or missing means not running. The link stays behind when the app quits, so the port has to answer.
- **App Store:** recognized by its `_MASReceipt`, and read as "no Tailscale" until it's tested. The check to try is its network extension, `io.tailscale.ipn.macos.network-extension`, in the process list.
- **Every other CLI** (Linux, or the open-source one on a Mac) is run directly.

"Not running" is the same as stopped: one check a minute, and every machine unknown.

### Running it

`tailscale status --json`, with stdin closed, a 5 second deadline and a 16 MB output cap. A non-zero exit, a timeout or output that doesn't parse all mean the same thing: no Tailscale right now. After three failures in a row, poll every 60 seconds until one succeeds. Failures go to the daemon's debug log only.

### Fields read

| Field | Used for |
|---|---|
| `BackendState` | Only `Running` counts. Every other value is "no Tailscale right now". |
| `Self.Online` | Whether the peer data can be trusted. |
| `Self.DNSName`, `Self.TailscaleIPs` | Leaving this machine out of the picker. |
| `CurrentTailnet.StableID` (else `.Name`) | Noticing an account or tailnet switch. |
| `Peer[].ID` | A stable identity that survives a rename. |
| `Peer[].DNSName` | Name and full address. Drop the trailing dot. |
| `Peer[].TailscaleIPs` | Matching. |
| `Peer[].Online`, `LastSeen`, `Expired` | State. |
| `Peer[].OS`, `ShareeNode`, `Location`, `Tags` | Filtering and ordering the picker. |
| `Peer[].sshHostKeys` | Whether it offers Tailscale SSH, and the keys to check. |
| `Self.CapMap`, `Self.Tags` | Whether the tailnet allows Tailscale SSH, and which rule to suggest. |

Node keys, user profiles, endpoints and traffic counters are never stored or logged. The SSH host keys are public, and go only into the known-hosts file (section 10).

**As built in `tn-probe`**, where it differs from the plan or the data surprised us:

- **`LastSeen` is first rounded to the nearest 10 minutes, so it can be up to 5 in the future.** mac2 dropped at 16:15:39 and read 16:20, then dropped at 16:33 and read 16:30. The exact time comes later: ohmacky read 14:50:00, and 14:48:46 within two hours. Taken as is, "answered after `LastSeen`" (section 4, rule 1) could call a machine that still answers offline for up to 5 minutes. So the file's `last_seen` is never later than the first check that found the machine offline, and stays put while it's offline.
- **In the file, each peer has `tailscale` (online, offline, unknown) and `last_seen`,** not `online: true`. A yes or no can't say unknown.
- **The file also has `tailnet` and `failures`,** for noticing a switch and for slowing down after three failures. A tailnet with no `StableID` is stored as a hash of its name, because that name can be an email address.
- **Two locks.** `tailnet.lock` is held only for a write. The run of `tailscale`, up to 5 seconds, is under `tailnet-refresh.lock`, so noting that a machine answered never waits for it.
- **`tools.tailscale`'s folder doesn't join the `PATH`,** unlike the other tools. It can be the Mac app's own.
- **A `config.yaml` that doesn't read counts as off.** It might say off.

## 2. Mapping a host to a peer

Input: the host string Shelbi gives to `ssh` (`mac2`, `devbox`, `jlong@devbox`, `100.94.14.119`, a MagicDNS name).

1. **Ask ssh.** Run `ssh -G <host>` (about 4 ms, opens no connection) and read `hostname`, `proxyjump` and `proxycommand`. This resolves aliases, `Include` and `Match` exactly as the real connection will. **It also runs any `Match exec` command in the user's config**, as every `ssh` does, so it runs as rarely as the cache below allows, with a 2 second deadline and stdin closed.
2. **A jump host or proxy command means no match.** The hub doesn't reach that machine directly, so the peer's state wouldn't explain a failure. Such hosts behave as today.
3. **Match `hostname`:**
   1. an IP literal: the peer whose `TailscaleIPs` has it;
   2. a full MagicDNS name: the peer whose `DNSName` equals it, ignoring case;
   3. anything else: look the name up with the system resolver, with a 2 second deadline, and take the peer that has one of the returned IPs. MagicDNS answers for offline peers too (checked with ohmacky).
4. **No match** means the machine isn't reached over the tailnet. Behave as today.

Rule 3.3 compares addresses, not labels, on purpose. If `mac2` resolves to a LAN address, SSH goes over the LAN and Tailscale's opinion doesn't matter, even though a peer named `mac2` exists.

| Host in Shelbi | `ssh -G` `hostname` | Rule | Peer |
|---|---|---|---|
| `mac2` (project YAML) | `mac2` | resolver gives 100.118.110.94 | mac2 |
| `devbox` (alias in `~/.ssh/config`) | `100.94.14.119` | IP | devbox |
| `jlong@devbox` | `100.94.14.119` | IP | devbox |
| `ohmacky` (recent remote) | `ohmacky` | resolver gives 100.98.82.122 | ohmacky |
| `100.94.14.119` | itself | IP | devbox |
| `mac2.<tailnet>.ts.net` | itself | MagicDNS name | mac2 |
| `192.168.1.20` (a LAN address) | itself | none | none, as today |
| `github.com` | `ssh.github.com` | resolver gives a public IP | none, as today |

**Which hosts get mapped:** the SSH machines of every registered project, plus the machines in `recent-remotes.json` (ohmacky is only there).

**Cache:** the two steps age differently.

- **`ssh -G`** runs again when a host is new, when `~/.ssh/config` or a file it includes changes, when the tailnet changes, after a wake, and once an hour.
- **The name lookup** (rule 3.3) runs again every 10 minutes.
- If either fails or times out, the last good mapping is kept, so a DNS hiccup doesn't drop a machine's status.

**As built in `tn-map`:**

- **The answers are cached in `tailnet.json`,** under `routes`, so a second process doesn't run `Match exec` again. It holds where each host in use connects, tailnet or not.
- **A failed `ssh -G` or lookup is tried again after 10 minutes,** not on the next poll.
- **`hosts.<host>.renamed_to`** has the new name after a rename (row 11).
- **`last_ssh_ok` is also rewritten inside the 20 seconds when the stored one is older than `last_seen`.** Otherwise a machine that just answered would read as offline.

## 3. Where it runs

```
 tailscale status --json            ssh -G, resolver
          │ every 20 s                    │ cached
          ▼                               ▼
 ┌──────────────────── shelbi daemon ───────────────────┐
 │ tailnet thread: parse, map, publish                  │
 │   ├─► its relays and poller                          │
 │   └─► events.log: machine went offline / came back   │
 └──────────────────────────┬───────────────────────────┘
                            ▼
              ~/.shelbi/tailnet.json   (one lock, atomic writes)
              Tailscale's view + when each machine last answered
                            ▲
          ┌─────────────────┼──────────────────┐
         CLI               TUI              desktop
     read it, stamp "it answered", and refresh it if no daemon does
```

**Why a file and not the daemon's memory.** Relays are cached per process (`RELAYS` in `remote_session.rs`). The daemon, each `shelbi` command, the TUI and the desktop app all hold their own, and the TUI and the app run their own reachability probes. The daemon can't see that the app's link is up. A CLI command lives for a second and can't remember when anything is due. So everything two processes must agree on is in the file.

```json
{
  "version": 1,
  "checked_at": "2026-12-15T14:55:20Z",
  "every_secs": 20,
  "backend": "running",
  "self": { "name": "mac1", "online": true },
  "peers": [
    { "id": "nA1", "name": "devbox", "dns_name": "devbox.tail0000.ts.net",
      "ips": ["100.64.0.12"], "os": "linux", "online": true,
      "tags": ["tag:shelbi"], "offers_ssh": true }
  ],
  "hosts": {
    "devbox":  { "peer": "nA1", "tailscale": "online",
                 "last_ssh_ok": "2026-12-15T14:55:11Z" },
    "ohmacky": { "peer": "nC3", "tailscale": "offline",
                 "last_seen": "2026-12-15T14:50:00Z",
                 "last_ssh_ok": "2026-12-15T14:49:40Z",
                 "next_real_attempt": "2026-12-15T14:58:20Z" }
  }
}
```

It holds **facts, not a verdict**. The verdict comes from one function (section 4).

| Field | Who writes it |
|---|---|
| `checked_at` to `peers`, and each host's `peer`, `tailscale`, `last_seen` | Whoever ran `tailscale` (next table) |
| `last_ssh_ok` | Any process that got an answer from the machine: an SSH command that ran, or a relay that replied. A relay that is merely open doesn't count. Rewritten only when the stored value is 20 seconds old, so a busy link costs 3 small writes a minute. |
| `next_real_attempt` | The daemon only |

Every write takes `tailnet.lock`, reads the file, changes only its own fields, and replaces the file atomically. A host that isn't a tailnet peer is never stamped, and without Tailscale there is no file.

**Who runs `tailscale`**

| Situation | Who | How often |
|---|---|---|
| The daemon is up, and there is an SSH machine or a recent remote | The daemon | Every 20 s |
| Same, but Tailscale is stopped, logged out or failing | The daemon | Every 60 s |
| The daemon is up, with no remotes at all | Nobody on a schedule | Once when a picker, the New tab or Settings opens, then every 20 s while it stays open |
| No daemon (it exits when no local project is open) | The app that needs it: the desktop app while it shows a remote machine, or a picker | Same 20 s, only while it's needed |
| CLI not found | Nobody | A few file checks (section 1) |
| Setting off | Nobody, ever | The file is deleted |

Every case uses one function, `tailnet::refresh_if_older_than`. It takes the lock and checks the file's age again before running anything, so two windows and a daemon starting together still run `tailscale` once. One-shot CLI commands only read. The exceptions are `shelbi tailscale` and `shelbi doctor`, which refresh.

**Freshness.** A file older than three intervals (`checked_at + 3 × every_secs`) is ignored, as if it weren't there. A dead daemon or a laptop just out of sleep can never leave a stale "offline" on screen. The daemon polls at once after a wake, using the same clock-jump check as `WakeWatch`.

**Cost**

- With 4 peers, a poll reads 10 KB of JSON and takes about 40 ms of CPU: 0.2% of one core.
- **Large tailnets.** 1,000 peers is about 2.5 MB. The daemon waits at least 100 times as long as the last read took, between 20 seconds and 2 minutes, so it never spends more than about 1% of its time here. `every_secs` carries the interval in use, so freshness follows it.
- **Clients don't re-parse on every tick.** The TUI ticks every 500 ms and the desktop's machine registry every 3 s. They check the file's modification time and identity first, and parse only when it changed.
- `peers` has only the machines the picker could offer (section 7), so phones and shared nodes don't fill it.
- It also removes cost. Today each workspace on a down machine waits out its own SSH timeout on every poll.

## 4. States and words

### What Tailscale tells us

| State | When | What the user sees |
|---|---|---|
| **Online** | `Online: true` | Nothing extra. A failure now reads as Shelbi's or SSH's. |
| **Offline** | `Online: false` with a real `LastSeen`, or `Expired: true` | "offline · last seen 2h ago" |
| **Unknown** | everything else | What someone without Tailscale sees |

Unknown covers all of these, and no machine's status tells them apart: CLI missing, setting off, stopped, logged out, starting up, host isn't a peer, behind a jump host, `Self.Online` false, stale file, and `Online: false` without a `LastSeen`. The reason goes to the debug log.

### Combining it with what Shelbi sees

One pure function, `tailnet::machine_state(file, host, failure, now)`, used by the daemon, the CLI, the TUI and the desktop app. The first rule that fits wins:

1. **It answered in the last 60 seconds, and after Tailscale's `LastSeen`:** reachable, whatever Tailscale says.
2. **Tailscale says offline:** offline, at once, with no SSH attempt first.
3. **The caller's own attempt just failed:** unreachable, with the reason.
4. **Otherwise:** unknown.

**Why processes agree.** Rules 1 and 2 read only the file. A process that just got an answer stamps the file first and then asks the function, so it can't hold a private opinion. A live link keeps stamping, so it keeps its machine reachable everywhere, and Shelbi never drops a working link because of Tailscale. Only rule 3 is local: one process may have tried while another hasn't, as today.

**The check that Tailscale is right.** A peer that only lost its route to the control plane reads offline but still answers. So **the daemon, and only the daemon, makes one real SSH attempt every 5 minutes** to an offline machine. It writes `next_real_attempt` before it tries, so a restart doesn't repeat it. A success stamps `last_ssh_ok`, and every process sees the machine as reachable.

**What the user asks for always runs for real:** Try Now, Try Again, Connect, Test connection, `shelbi machine check`, `shelbi machine setup`, and starting an issue yourself. Only the text of a failure mentions Tailscale.

**Dispatch**

| Who starts it | Machine is offline |
|---|---|
| Shelbi itself: the supervisor's relaunch, an active gate, the review auto-loader, Zen (its `zen:` and `orchestrator:zen-` reasons) | Refused at once, before anything changes. It isn't a crash and doesn't count toward giving up. It's tried again when the machine is back. |
| You: Start on the board in either client, or `shelbi issue start` | One real SSH attempt, 10 seconds at most, before the issue moves. If it answers, the dispatch goes ahead. If not, it's refused and nothing changed. |

An `issue start` the orchestrator runs counts as yours, because Shelbi can't tell them apart. The cost is at most 10 seconds.

### Wording

- Long: **devbox is offline · last seen 2h ago**. Short: **offline · last seen 2h ago**. No usable time: **devbox is offline**.
- Ages: `just now`, `4m ago`, `2h ago`, `3d ago`, then a date after 30 days. One shared function, beside `machine_state`, so the CLI, the hub and both apps say the same.
- Tailscale is named only where the user might ask "says who?": the machine screen, the dispatch refusal and tooltips.
- Expired key: **devbox is offline · its Tailscale key has expired**.
- Online, but Shelbi can't get through: **devbox is online, but \<what failed\>: \<its last line\>**. "What failed" is either **SSH didn't connect** or **Shelbi's connection didn't start**; section 9 says how they're told apart.
- Not tailnet, or unknown: **unreachable (relay to `devbox`: \<its last line\>)**. This is new for everyone, because today the reason is thrown away. It is `tn-relay-reason`, and not part of the Tailscale feature.

### Surface by surface

| Surface | Offline | Online, connection failed | Tailscale unknown (no Tailscale) |
|---|---|---|---|
| `shelbi workspace list`, STATE | `offline (devbox last seen 2h ago)` | `unreachable (devbox is online; relay: <reason>)` | ``unreachable (relay to `devbox`: <reason>)`` |
| Same, for a busy workspace | `in_progress: fix-login (devbox offline, last seen 2h ago)` | `in_progress: fix-login` | as today |
| `shelbi status` | `workspaces: 5 idle, 1 busy, 3 offline (devbox, last seen 2h ago)` | as today | as today |
| `shelbi machine status`, REACHABLE | `offline (2h ago)` | `unreachable`, as today | as today |
| Dispatch (`shelbi issue start`, board, supervisor) | Refused (table above) | Today's error, plus "devbox is online" | as today |
| TUI Machines view and Settings | `● offline · last seen 2h ago` | `● unreachable: <reason>` | as today |
| Desktop Machines view and Settings | "Offline", with "Last seen 2h ago" under it | "Unreachable" with the reason | as today |
| Desktop switcher, New tab, machine screen | "Offline" and its screen (section 5) | Today's screen, "It's online on your tailnet." added | as today |
| Activity feed, both apps | "devbox went offline", "devbox is back" | nothing | nothing |
| Add Machine, Connect dialog | Tailnet button; failed tests say "offline" | "It's online, but…" added to the failure | No button, as today |

"As today" in the last column means the same output as a build with `tn-relay-reason` and no Tailscale code. The tests compare against exactly that.

**On the wire.** A native window opens only when both Shelbis speak the same `QUERY_PROTOCOL_VERSION`, so raising it would push people who have never heard of Tailscale into the terminal view. It stays at 1:

- `Reachability::Unreachable` gains an optional `offline` field with `#[serde(default)]`. A new `Offline` variant would break an older reader. An older Shelbi ignores the field and shows "unreachable" with the reason.
- The picker's list is a new query, `tailnet_peers`. An older far Shelbi already answers a query it doesn't know with `Unsupported`, which is read as "no tailnet machines".
- The note in `wire.rs` that says a new query bumps the version is changed to allow a query whose absence the asker tolerates.

Two side effects to handle:

- **Idle counts.** `shelbi status` said "8 idle, 1 busy" while devbox's three workspaces were unreachable. Offline workspaces leave the idle count there and in the heartbeat's `idle_workspaces=`, so Zen isn't woken for capacity that doesn't exist.
- **Remote projects.** A native window on another machine's project shows that hub's own view of its machines. The probe runs there (`ProjectSource::machine_reachability`), so it reads that hub's file.
- **Activity feed.** The two new events (section 11) need their own row in the shared feed. Without one they'd show as raw text. `tn-client-words` owns it.

## 5. Wireframes

### CLI

```
$ shelbi workspace list
NAME         HOST     AGENT          INTEG         STATE
alpha        hub      developer      conventional in_progress: tailnet-machines-plan
bravo        hub      -              conventional idle
delta        devbox   -              conventional offline (devbox last seen 2h ago)
echo         devbox   -              conventional offline (devbox last seen 2h ago)

$ shelbi issue start fix-login --workspace delta
devbox looks offline (Tailscale last saw it 2h ago). Trying it anyway…
error: devbox didn't answer, so delta can't start fix-login.
       Nothing was changed. Pick another workspace, or start it when devbox is back.
```

Without Tailscale: no "offline", no extra attempt, and an unreachable workspace reads ``unreachable (relay to `devbox`: Connection refused)``.

### Desktop: machine switcher

```
  With Tailscale                        Without Tailscale (today)
 ┌──────────────────────────────┐      ┌──────────────────────────────┐
 │ Local                        │      │ Local                        │
 │  ●  mac1                  ✓  │      │  ●  mac1                  ✓  │
 │ ──────────────────────────── │      │ ──────────────────────────── │
 │ Remote machines              │      │ Remote machines              │
 │  ●  mac2          (green)    │      │  ●  mac2          (green)    │
 │  ●  devbox  Offline  (red)   │      │  ●  devbox        (red)      │
 │  ○  ohmacky Offline  (hollow)│      │  ○  ohmacky       (hollow)   │
 │ ──────────────────────────── │      │ ──────────────────────────── │
 │  +  Connect to remote        │      │  +  Connect to remote        │
 └──────────────────────────────┘      └──────────────────────────────┘
```

- "Offline" is right-aligned, in the `muted` color. The tooltip says "Last seen 2h ago on Tailscale".
- The dot keeps its meaning: red is a held machine that can't be used, hollow is one that isn't connected.
- Picking an offline machine still works: it switches and tries, as today.

### Desktop: machine screen

```
                    ⚠  devbox is offline
        Tailscale last saw it 2h ago. Check that it's on and
        awake. Shelbi reconnects when it comes back.

              [ ↻ Try Now ]   [ Switch to This Mac ]
```

Online, but the connection failed:

```
                    ⚠  Can't reach devbox
        It's online on your tailnet, but SSH didn't connect:
        Connection refused.

              [ ↻ Try Again ]   [ Switch to This Mac ]
```

Without Tailscale: today's "Can't reach devbox" screen.

### Desktop: New tab

```
 Remote machines
 ┌───────────────────────────────────────────────┐
 │ ●  mac2                            Connected  │
 │    jlong@mac2 · Shaft                         │
 ├───────────────────────────────────────────────┤
 │ ○  ohmacky                       [ Connect ]  │
 │    jlong@ohmacky · offline · last seen 2h ago │
 └───────────────────────────────────────────────┘
 On your tailnet
 ┌───────────────────────────────────────────────┐
 │ ○  devbox                        [ Connect ]  │
 │    Linux · online                             │
 └───────────────────────────────────────────────┘
```

- "On your tailnet" lists peers that aren't already above, at most 5, online first, then **Show all**.
- With no such peers, or no Tailscale, the heading isn't there at all.
- Connect goes through the registry's `connect_machine`, so every failure lands on an existing machine screen ("Shelbi isn't installed on devbox", and so on).

### Desktop: Add Machine

The Connect dialog's host field gets the same button and menu.

```
 ┌ Add machine ─────────────────────────────────┐
 │ Name                                         │
 │ [ devbox                                   ] │
 │ SSH host                                     │
 │ [ devbox                       | Tailnet ▾ ] │
 │ Uses your SSH config and keys.               │
 │   ┌────────────────────────────────────────┐ │
 │   │ ●  devbox    Linux   devbox        SSH │ │
 │   │ ●  mac2      macOS   mac2        Added │ │
 │   │ ○  ohmacky   Linux   ohmacky           │ │
 │   │              offline · last seen 2h ago│ │
 │   └────────────────────────────────────────┘ │
 │ Project directory                            │
 │ [                                          ] │
 └──────────────────────────────────────────────┘
```

- Machines with the Shelbi tag come first, with no label. The third column is what will be typed into SSH host. `SSH` marks one of the user's own aliases. `Added` marks a machine this project already has; it is dimmed and can't be picked.
- A pick fills SSH host, and Name when it is empty. Nothing is tested, installed or saved until the user asks, with **Set Up** (section 8).
- Keys: Tab reaches the button, Space or ↓ opens it, ↑↓ move, Return picks, Esc closes only the menu.
- Without Tailscale the button isn't there and the form is today's.

### TUI

```
 Machines view
  devbox   ssh devbox  ● offline · last seen 2h ago   ~/.shelbi/bin/shelbi v0.17.0
     delta     offline
     echo      offline

 Add machine                                     (Connect to remote is the same)
 │ SSH host                                                     │
 │ ▌devbox                                                      │
 │ Ctrl+T: pick from your tailnet                               │
 │   ● devbox     Linux   devbox                                │
 │   ● mac2       macOS   mac2                        Added     │
 │   ○ ohmacky    Linux   ohmacky    offline · last seen 2h ago │
```

Without Tailscale there is no Ctrl+T hint, the chord does nothing, and the Machines view reads `● unreachable: <reason>` as today. Check Ctrl+T against the form's keys in `tn-picker-tui`.

### Settings

On **Settings ▸ General**, in both clients. General is global and opens whatever the window shows, so someone with only remote projects, or none, can still turn this off.

```
 General
   Tools            Editor · Diff tool · Shelbi CLI
   Notifications    …
   Tailscale
   ┌──────────────────────────────────────────────────────────────────────┐
   │ Use Tailscale for machine status                              [ on ] │
   │ Shows when a machine is offline and offers your tailnet's machines.  │
   │ … the rest of the group, drawn in section 10                         │
   └──────────────────────────────────────────────────────────────────────┘

 No CLI found:
   Tailscale not found · machine status uses SSH             [ off, dimmed ]

 Stopped or logged out:
   Tailscale isn't running · machine status uses SSH                  [ on ]
```

Each of the last two lines replaces the whole group. When Tailscale is installed but not running, the toggle stays usable so it can still be turned off.

Settings ▸ Workspaces keeps its Machines table, with the new status and a one-line pointer under it:

```
 Machines                                                     [ + Add machine ]
 ┌────────────────────────────────────────────────────────────────────────────┐
 │ hub       This Mac           ~/Workspaces/shelbi        6   ● Local         │
 │ devbox    ssh devbox         ~/Workspaces/shelbi        3   ● Offline       │
 │                                                             Last seen 2h ago│
 └────────────────────────────────────────────────────────────────────────────┘
 Tailscale settings are in General ›
```

The pointer shows only when Tailscale is in use on this computer, and not on a remote project, whose machines follow that hub's own settings.

## 6. Settings and where they live

Everything is global, on the computer whose daemon makes the connections. Nothing goes in a project's YAML, and a `tailscale:` block there is an unknown key, as any other.

| Setting | Stored in | Default |
|---|---|---|
| Use Tailscale for machine status | `~/.shelbi/config.yaml`, `tailscale.enabled` | unset: on when detected |
| Connect with Tailscale SSH | `~/.shelbi/config.yaml`, `tailscale.ssh` | off |
| Shelbi tag | `~/.shelbi/config.yaml`, `tailscale.tag` | `tag:shelbi` |
| Path to the CLI | `~/.shelbi/config.yaml`, `tools.tailscale` | found by itself |
| Use Tailscale SSH for one machine | `~/.shelbi/tailscale-ssh.json`, keyed by host | automatic |

```yaml
tailscale:
  enabled: false       # only written when turned off
  ssh: true            # only written when turned on
  tag: tag:my-devices  # only written when changed
```

```json
{
  "devbox":  { "use": "on",  "peer": "nA1", "connected_with": "tailscale" },
  "ohmacky": { "use": "on",  "peer": "nC3", "connected_with": "plain",
               "turned_on_by_shelbi": "2026-12-16T15:00:00Z" },
  "mac2":    { "use": "off", "peer": "nB2",
               "cannot_serve": { "why": "app", "checked": "2026-12-16T15:02:00Z" } }
}
```

- **`tailscale-ssh.json`** works like `forward-modes.json`: a flat map keyed by the host string, written atomically. Every update takes a lock and re-reads the file first, because two apps and the daemon can write it at once. A missing or broken file means automatic for every machine. A host that isn't listed but is the same `peer` as one that is uses that entry, so `devbox` and `100.94.14.119` agree.
- **`use` is the choice, `connected_with` is what connections use now.** They differ while a machine is busy, since the switch waits for its workers (section 10). Only the daemon changes `connected_with`.
- **Which wins:** the machine's own `on` or `off`, then the global switch. Either way it only applies to a machine that offers Tailscale SSH.
- **Enabled off** takes effect on the daemon's next tick, and it checks the file at least every 5 seconds. It deletes `tailnet.json`, runs nothing, and turns the other settings off with it. Clients check the setting before they read the file or refresh it. A machine already connected with Tailscale SSH keeps that connection until its workers finish. Keeping it doesn't run `tailscale`.

**How each client reads and changes them**

| | Reads | Changes |
|---|---|---|
| Desktop, TUI | Settings ▸ General, the Tailscale group, over one shared model in `shelbi_app::settings::tailscale` | The same rows: `update_user_config`, which keeps unknown keys, and the per-host file |
| CLI | `shelbi tailscale`: what was found, each setting, and each machine's state | `shelbi tailscale on\|off`, `shelbi tailscale tag <tag>`, `shelbi tailscale ssh on\|off`, `shelbi tailscale ssh <host> on\|off\|auto` |
| Config file | | Edit `config.yaml`. `shelbi config lint` checks the block. |

- `shelbi tailscale` is new, because there is no `shelbi config set`. It is **always left out of `shelbi --help`**, so help never looks for a CLI and reads the same for everyone. The docs and the Settings group name it. With no CLI it says "Tailscale not found · machine status uses SSH".
- **In a window on another machine's project**, General still shows this computer's settings. The other hub's are changed on that machine.
- No config-upgrade sniffer is needed: unset already means the right thing for existing installs.

## 7. The picker

### Which peers are offered

Offer a peer when its `OS` is `macOS` or `linux`, and it isn't this machine, a `ShareeNode`, a Mullvad exit node (`Location` set or tag `tag:mullvad-exit-node`), or expired. Phones, TVs and Windows machines are left out, since Shelbi can't run on them yet. Offline peers can be picked.

**Order:** machines with the Shelbi tag, then the rest. Within each, online before offline, then by name.

**The Shelbi tag** is `tag:shelbi` unless changed in Settings. It orders the list and hides nothing:

- **No machine has it, or there are no tags at all:** one plain list. No heading, no hint to add a tag.
- **Some have it:** they come first. The rest follow under "Other machines". The New tab's five places go to tagged ones first.
- **On this setup** every device has `tag:thirty-two-pixels`, the iPhone included. Setting that as the Shelbi tag works today. The phone stays hidden because of its OS.

Don't suggest tagging a machine just for this. A tag has to be allowed in the tailnet policy, and adding one to an untagged machine removes its user identity and changes which rules apply to it.

### Which host is filled in

In order, the first that maps to this peer by section 2's rules:

1. a host Shelbi already uses for it (this project's machines, then recents). Links, windows and recents are keyed by that exact string, so a second spelling would become a second machine in the switcher;
2. an alias from `~/.ssh/config`: concrete `Host` names, following `Include`, skipping patterns, each checked with `ssh -G`, at most 100;
3. the short MagicDNS name, when it resolves to the peer;
4. the full MagicDNS name;
5. the peer's IPv4 address, when MagicDNS is off.

On this setup: devbox fills `devbox` (alias), mac2 fills `mac2` (already used), ohmacky fills `ohmacky` (recent).

The user name is left to SSH config. If sign-in fails, today's message covers it.

### Where the list comes from

- **Connect dialog and New tab:** this machine's file, since the connection starts here.
- **Add Machine:** the project's hub. For a remote project that is the other machine's tailnet view, so `ProjectSource` gains `tailnet_peers()`, which travels over the relay like its other reads. An older far Shelbi doesn't know it, and then the button isn't there (section 4).

## 8. Setting up a remote: pick it, Shelbi installs itself

### What exists

Most of this is built. `shelbi machine setup` and Add Machine's **Install CLI** run `machine::setup`, which:

- reads the OS and CPU with `uname`, over plain SSH;
- keeps any `shelbi` on the login `PATH` with the hub's major.minor version, and never overwrites one that doesn't match;
- otherwise downloads the hub's exact version, checks its sha256, and puts it at `~/.shelbi/bin/shelbi` on both macOS and Linux, with no sudo;
- fetches the release on the hub and copies it over SSH when the remote has no internet.

devbox's hand-made `~/.shelbi/bin/shelbi` (0.17.0) is exactly where this puts it, so it is found and kept.

### What's missing

| Gap | Today | Plan |
|---|---|---|
| Connecting to a machine without Shelbi | A link to the website | An **Install Shelbi** button on that screen, in the Connect dialog and in the TUI |
| Adding a machine | Pick, test, read, install, test again | One **Set Up** button: check, install, check again, as one checklist |
| The hub is upgraded | The remote's copy becomes "too old" | **Update Shelbi on devbox**, one click. Only for the copy Shelbi manages |
| The hub runs an unreleased build | The download 404s and reads as "no network" | Copy the hub's own binary when OS and CPU match. Otherwise: "This is a development build of Shelbi, and there's no release to install on devbox." |
| Linux on ARM | "No published Shelbi binary" | Same message. Publishing that build is open question 6 |
| Old Linux (glibc too old) | The binary lands but doesn't run, and setup reports success, because a missing version falls back to the hub's | Run `shelbi --version` after installing. No answer is a failure, and the previous binary is put back |

**Consent.** Shelbi installs only after a click on Install Shelbi, Set Up or Update, or `shelbi machine setup`. Picking a peer never installs anything.

**The peer's `OS` is a hint, and `uname` decides.** The hint chooses the help text before the first connection works. This isn't Tailscale-only: a typed host gets the same buttons and checklist, with the OS known once `uname` answers.

### What still needs the person

Shelbi can't do these over SSH, so it says exactly what to run. Nothing here is run for the user.

| Need | macOS | Linux |
|---|---|---|
| SSH turned on | "Turn on Remote Login on mac2: System Settings ▸ General ▸ Sharing." | `sudo systemctl enable --now ssh` (`sshd` on Fedora and Arch) |
| Git | `xcode-select --install`, run on the Mac itself because it opens a dialog. `/usr/bin/git` exists without the tools, so check `xcode-select -p` instead. | The distro's command from `/etc/os-release`, such as `sudo apt install git` |
| Git only on the login shell's `PATH` | Today's message, plus the file to edit (`~/.zshenv` for zsh) | Same |
| An agent CLI (`claude`, `codex`), signed in | Named when missing, not installed | Same |
| The project's checkout | "Clone it to ~/Workspaces/shelbi on mac2, then test again." | Same |

The checkout is needed only to run workspaces there. Opening the machine's own projects doesn't need it.

### The checklist

```
 Set up ohmacky                                   Set up ohmacky
  ✓ Connected        jlong@ohmacky                 ✓ Connected        jlong@ohmacky
  ✓ Linux x86_64                                   ✓ Linux x86_64
  ◐ Installing Shelbi 0.17.0…                      ✗ Shelbi didn't install
  ○ Git                                               ohmacky couldn't reach github.com, and
  ○ Project directory                                 neither could this Mac.
                                                      Nothing on ohmacky was changed.
                       [ Cancel ]                              [ Try Again ]  [ Copy Details ]
```

Every failure says what failed, whether anything changed, and the next step:

| Failure | Line |
|---|---|
| Home not writable | "Shelbi can't write to ~/.shelbi/bin on devbox." |
| Checksum | "The download didn't match its checksum, so it wasn't installed." |
| Installed but won't run | "Shelbi 0.17.0 doesn't run on devbox: \<first line of the error\>. The previous version was put back." |
| Newer than this one | "devbox has Shelbi 0.18 in ~/.shelbi/bin, newer than this Mac's 0.17. Update this Mac." Setup would replace it with the older version today. |
| Connection lost | "The connection dropped. Try again, it's safe to repeat." |

## 9. `tailscale ping` diagnostics

When a machine is online but Shelbi can't connect, this says which part failed. **It sorts the failure first and pings second.** The outage in "What this setup looks like today" is why: the relay was unreachable while `ssh devbox` answered in 0.7 s, so "the problem is SSH on devbox" would have been wrong.

### Step 1: what failed?

| Kind | How Shelbi knows | Ping? |
|---|---|---|
| **SSH didn't connect** | `ssh` exits 255 with its own connection error: refused, timed out, no route | Yes |
| **SSH answered and refused the sign-in** | The existing `AuthDenied` and `HostKey` results, or a `tailscale:` refusal | No. The network is clearly up, and the sign-in message already says what to do. |
| **Shelbi's connection** | SSH works, but the relay, the reverse forward or `shelbi relay` failed. Also a blank 255 or a `mux_client` error, which is Shelbi's shared connection breaking (`classify_mux_failure`). | No. SSH working proves the network. |

When a relay dies without saying why, one plain `ssh <host> true` settles it, over a fresh connection that doesn't use the shared one, 10 seconds at most. If it works, the failure is Shelbi's.

Shelbi's own failures read: **"SSH to devbox works, but Shelbi's connection to it didn't start: \<the relay's last error line\>."** The kept error output comes from `tn-relay-reason`.

### Step 2: ping, only when SSH didn't connect

**Command:** `tailscale ping --c 3 --timeout 2s <peer IPv4>`, killed after 6 seconds. Real output, from this setup:

```
pong from devbox (100.94.14.119) via <LAN address>:41641 in 6ms      direct
pong from mac2 (100.118.110.94) via <LAN address>:41641 in 8ms      direct
ping "100.98.82.122" timed out                                      ohmacky, offline; "no reply", exit 1
```

`via DERP(iad)` means a Tailscale relay, and `via peer-relay(…)` another peer. A peer that only answers through DERP still exits 1 ("direct connection not established"), so **read the pong lines, not the exit code**. There's no JSON form. If the text doesn't match, leave the diagnosis out and show the plain error.

**A pong proves less than it seems.** It is answered by Tailscale itself, below the machine's firewall and outside the tailnet's access rules. It doesn't show that port 22 is allowed or that SSH is running. So the text never says "the network is fine".

| Result | Added to the error |
|---|---|
| Direct, SSH refused | "Tailscale reaches devbox directly (6 ms), but nothing accepted SSH there. Check that its SSH server is running." |
| Direct, SSH timed out | "Tailscale reaches devbox directly (6 ms), but SSH got no answer. Check its SSH server, its firewall, and that your tailnet policy allows port 22." |
| Relayed | The same line, starting "Tailscale reaches devbox through its relay in iad (48 ms)". |
| No reply | "Tailscale lists devbox as online, but it didn't answer. It may have just gone to sleep." |

- **When:** only after "SSH didn't connect", to a peer that reads online. At most once per machine every 5 minutes across all processes, or again on Try Again. Never on a schedule, and never with the setting off.
- **It never delays the error.** The error shows at once and this line is added when it arrives.
- **Where:** the machine screen, Test connection, `shelbi machine check`, and the reason in `shelbi workspace list` when a recent result exists. It is kept in `tailnet.json` as `hosts.<host>.ping`, with its time.

**`shelbi doctor`.** [`Plans/shelbi-doctor.md`](shelbi-doctor.md) has a Remote section, but it's a draft and today's command only reports API budgets. So this adds a small Remotes section to today's command, shaped like that plan's `Finding`, which moves into it later:

```
Remotes
  ✓ mac2       online · direct, 8 ms · ssh ok · relay ok · shelbi 0.17.0
  ✗ devbox     online · direct, 6 ms · ssh: Connection refused
      → Nothing accepted SSH on devbox: sudo systemctl status ssh
  ✗ studio     online · ssh ok · relay: shelbi: command not found
      → SSH works. Shelbi's connection didn't start: shelbi machine setup studio
  ✗ ohmacky    offline · last seen 2h ago
```

Without Tailscale the same rows show only the `ssh`, `relay` and `shelbi` parts.

## 10. Tailscale SSH

With Tailscale SSH, the tailnet identity signs you in. There are no keys and no agent, so a dead `SSH_AUTH_SOCK` or "Permission denied (publickey)" can't happen at login.

### Where this setup stands

| Machine | Tailscale SSH server |
|---|---|
| devbox | **Already on.** It answers as `Tailscale` and accepts the login with no key. Shelbi uses it today without knowing. |
| ohmacky | Off, as far as its status shows. Linux, so it can be turned on. **The one machine this would change.** |
| mac2 | **Can't run it.** It has the standalone Tailscale app, and both Mac apps refuse to be a Tailscale SSH server. Only the open-source `tailscaled` can on a Mac. mac2 keeps needing SSH keys. |

A live test against devbox, with keys disabled and `SSH_AUTH_SOCK` pointing nowhere, logged in fine.

### Detecting it

- **A peer offers it** when its status has `sshHostKeys`. Tailscale publishes them only while its SSH server is on (devbox has 3, the others none).
- **This tailnet allows it** when `Self.CapMap` has `https://tailscale.com/cap/ssh`. John's does.
- **Whether a Mac could offer it isn't in the status,** because the status doesn't say which Tailscale build a peer runs. Shelbi reads that over SSH when the user presses **Turn On…**, and remembers a "no" in `tailscale-ssh.json` (`cannot_serve`). Until then Settings says only what it knows: the machine doesn't offer it. The note is dropped if the peer starts offering it.

### How Shelbi connects: plain `ssh`, not `tailscale ssh`

`tailscale ssh` is a wrapper that runs the system `ssh`. The App Store build refuses to run it (the standalone build does, checked on mac1), and it picks its own options, which would get in the way of Shelbi's shared connection, reverse forward and sign-in dialog. Plain `ssh` to the tailnet address reaches the same server. Shelbi adds these to the `ssh <host>` it already runs:

```
-o HostName=<full MagicDNS name>          the peer's IPv4 when MagicDNS is off
-o PubkeyAuthentication=no                never touches keys or the agent
-o UserKnownHostsFile=~/.shelbi/ssh/tailnet_known_hosts
-o GlobalKnownHostsFile=/dev/null
-o StrictHostKeyChecking=yes  -o UpdateHostKeys=no
```

- The host string stays `devbox`, so `User`, `ForwardAgent` and the rest of the alias still apply.
- The known-hosts file is written from the peers' `sshHostKeys` by whoever refreshes the status (section 3), the way `tailscale ssh` writes its own. A first connection needs no host-key prompt, and a wrong key is still refused.
- **Don't use `IdentityAgent=none`.** It would also turn off agent forwarding.
- One function in `shelbi-ssh` supplies these, used by the hub's commands and relays and by the apps' own connections (`launch/ssh.rs`), so they can't disagree.
- **These options change which shared connection is used.** Its path is a hash that includes `HostName`. So every command that checks, closes or reuses the shared connection must pass them too, or it looks at the wrong one.

When a machine's mode is plain, Shelbi uses today's arguments exactly.

### Changing a machine's mode

Turning Tailscale SSH on or off **drops the shared connection and the reverse forward**, and workers on that machine can't follow it. A worker gets its hub address, `SHELBI_HUB_ADDR`, once, at launch. A new connection can land elsewhere:

- The forward can change from a Unix socket to a TCP port, or to another port.
- Even socket to socket, the name is built from the process id and start time of the process that opened it (`remote_hub_socket_token` in `ssh_control.rs`), so another process's connection gets another path.

So nothing here can promise that the address survives, and **a mode never changes under a running worker:**

| What | While a workspace on that machine, in any project, has an issue in progress or a dispatch is starting |
|---|---|
| **Turn On…** and **Turn Off…** | Refused: "fix-login is running on ohmacky (delta). Turn this on when it's done." |
| The machine's own choice (Automatic, On, Off) | Refused, with the same line |
| The global switch, or turning Tailscale off | Saved at once. Busy machines keep the connection they have, and Settings says "Switches when its workers finish". The daemon switches each one when it goes idle. |
| The machine stops offering Tailscale SSH, or Tailscale stops | Keep the working connection. If it drops and can't be reopened that way, use plain SSH rather than lose the machine. Its workers keep running, but their messages may not arrive, so the machine says "Workers here can't report back. Restart them when you can", and the orchestrator gets one event. |

"Busy" is read under the same lock a dispatch takes, and Turn On and Turn Off hold it until they finish, so the two can't cross. Open shells on that machine also drop, and the dialog says how many there are.

**Workers from another computer.** Turning it on or off at the machine also cuts off any other hub that runs workers there. This hub's board can't show those, so the check also asks the machine itself for live worker sessions, whichever hub started them, and refuses if there are any.

With no daemon there are no local projects open and nothing to protect, so the app applies a choice to its own links at once.

**What "off" means.** Tailscale takes over port 22 on the machine's tailnet address. With this setting off, devbox still signs in through Tailscale SSH, as today. The setting controls whether Shelbi *relies* on it and skips keys. The Settings text says so.

### Turning it on for a machine

Two things are needed: `tailscale set --ssh` on that machine, and an `ssh` rule in the tailnet policy.

**Recommended: Shelbi offers to run `tailscale set --ssh`,** per machine, after explicit consent, **and only where it can also undo it.** Everywhere else it shows the steps. The alternative is steps only. See open question 1.

```
 ┌ Turn on Tailscale SSH on ohmacky? ─────────────────────────────┐
 │ Shelbi will run this on ohmacky:                               │
 │   tailscale set --ssh                                          │
 │                                                                │
 │ • Anyone your tailnet policy allows can then sign in to        │
 │   ohmacky without an SSH key.                                  │
 │ • SSH connections open to ohmacky over Tailscale will hang,    │
 │   yours included. 1 shell is open there.                       │
 │ • Tailscale may ask you to approve the sign-in in a browser.   │
 │ • If Shelbi can't sign in, ohmacky turns it back off by        │
 │   itself within a minute.                                      │
 │                                                                │
 │                        [ Cancel ]  [ Turn On Tailscale SSH ]   │
 └────────────────────────────────────────────────────────────────┘
```

**The undo matters.** If the policy has no matching rule, turning this on takes over port 22 and **locks the user out over the tailnet**. The machine must undo it alone, because Shelbi can no longer sign in to do it.

**The undo and a browser approval.** The default policy uses `check`, so the first sign-in can wait for a person, and Tailscale holds that sign-in open for up to 30 minutes. A fixed 60 seconds would undo it while John is still clicking. The approval prompt appears on the hub, and port 22 is closed to the hub until it's approved, so the hub needs another way to say "keep waiting". The undo is therefore a lease that the hub renews:

1. **Check, over the old connection.** The machine is idle, for this hub and any other. The user may change Tailscale settings there, proved by running `tailscale set --ssh=false`, which changes nothing while it is already off. Its `sshd` is running.
2. **Start the lease holder** on the remote, detached: `shelbi __tailnet-lease`. It listens on one random port of the machine's tailnet address, with a one-time token sent over SSH. It accepts three words: `keep`, `undo`, `done`. The hub says hello to it after the SSH command that started it has ended. **If the hello doesn't arrive, nothing is changed** and Shelbi shows the steps instead.
3. **Turn it on:** `tailscale set --ssh --accept-risk=lose-ssh`. The lease is 60 seconds. (Without the flag, current versions ask `[y/N]`, and with no terminal they change nothing.)
4. **Sign in again**, with the options above:

| What the hub sees | What it does |
|---|---|
| Signed in | Sends `done` through the new SSH connection, which proves it works. The lease ends. |
| An approval link | Shows "Approve the sign-in on Tailscale" with **Open Link**, and sends `keep` every 15 seconds while it waits. Each one resets the 60 seconds, up to 10 minutes in all. |
| Refused by the policy | Sends `undo` now, instead of leaving the machine shut for a minute, and shows the rule to add. |
| Cancel, the app closing, or the hub going away | `undo`, or silence, which undoes it within 60 seconds |

5. **No word for 60 seconds:** the holder runs `tailscale set --ssh=false --accept-risk=lose-ssh`.

One gap stays: if the machine restarts inside that window, the holder dies with it and Tailscale SSH stays on. The steps for turning it off at the machine are shown when it doesn't answer afterwards.

| Situation | What Shelbi does |
|---|---|
| Linux, and the user is root or Tailscale's operator (devbox is set up this way) | Offers to run it, as above. |
| Linux, and it needs sudo | **Steps only.** The undo would need sudo too, with nobody there to type a password. |
| The hello can't reach the machine (a firewall, or a policy that allows only port 22) | Steps only. |
| Shelbi isn't installed there | Steps only, after offering Set Up (section 8). |
| macOS with a Tailscale app | Found when the user presses **Turn On…**: "mac2 uses the Tailscale app, which can't accept Tailscale SSH. Shelbi keeps using your SSH keys." Nothing is changed, and the Settings row remembers it. |
| Synology, QNAP | Not supported by Tailscale. Its own message is shown. |

**The steps**, in the safe order, each with Copy:

1. Add the policy rule below first.
2. At the machine itself, or over a connection that isn't Tailscale, run `sudo tailscale set --ssh`.
3. Press **Check Again**. If it can't sign in, run `sudo tailscale set --ssh=false` at the machine. "There's no automatic undo this way, so don't do it from far away."

**Turning it off on the machine** is offered only where Shelbi turned it on. It uses the same idle check and the same lease, and first checks that the machine's own SSH server is running. The lease's test sign-in is then with the user's SSH key. If that fails, the holder turns Tailscale SSH back on.

### The policy rule

**Shelbi never edits the tailnet policy.** When sign-in is refused, it shows the rule to add, filled in from both machines, with a Copy button and a link to the admin console's access controls page.

**Don't reuse the tag every device has.** On this setup all five devices have `tag:thirty-two-pixels`, the iPhone included. A rule from that tag to that tag with `accept` would let **every one of them, a lost phone too, sign in as `jlong` on every tagged machine with no key**. So Shelbi never suggests a rule whose source is a tag that other devices share. It suggests a tag that only the hub has:

```json
"tagOwners": { "tag:shelbi-hub": ["autogroup:admin"] },

"ssh": [{
  "action": "accept",
  "src":    ["tag:shelbi-hub"],
  "dst":    ["tag:thirty-two-pixels"],
  "users":  ["jlong"]
}]
```

```
 Add this rule to your tailnet policy                     [ Copy ]
   1. Add tag:shelbi-hub to the policy, then to mac1 only.
   2. Add the rule.

 mac1 can then sign in as jlong, with no key, on every machine that
 has tag:thirty-two-pixels and accepts Tailscale SSH: devbox, ohmacky.
 A rule from tag:thirty-two-pixels itself would also let
 iphone-14-pro sign in to both.
```

The names come from the tailnet status, so the text always lists the real devices. mac1 keeps its other tag. A second tag on a machine that is already tagged doesn't change its identity.

| This machine → remote | `src` / `dst` | Note |
|---|---|---|
| Tagged → tagged (this setup) | `tag:shelbi-hub` / the remote's tag | `accept` only. Tailscale doesn't allow `check` from a tagged device. |
| Yours → tagged | your login / the remote's tag | Covers every device signed in as you, your phone included. The text says so. |
| Yours → yours, untagged | `autogroup:member` / `autogroup:self` | Tailscale's default policy already has this rule, with `check`. |
| Tagged → untagged | none works | "A tagged machine can only use Tailscale SSH to reach other tagged machines." |

- It names the one user, not `autogroup:nonroot`, which with a tag would let that source sign in as anyone.
- It suggests `tag:shelbi-hub` only when the hub is already tagged. Tagging an untagged computer removes its user identity and changes its other rules.
- It also says that access to port 22 must be allowed by the policy's network rules.

### Approval prompts (check mode)

A `check` rule makes Tailscale ask for approval in a browser every 12 hours by default. The connection waits, and `BatchMode` doesn't stop it.

- **Shelbi can't see the prompt today.** It runs `ssh` at `LogLevel=ERROR`, which hides it. Confirmed on devbox: a refused login printed "tailnet policy does not permit you to SSH as user …" at `INFO` and **nothing at all** at `ERROR`. Connections to a machine that offers Tailscale SSH therefore open at `INFO`, with only the `tailscale:` lines and the sign-in link kept.
- **Before a dispatch,** Shelbi makes sure the shared connection is up. If Tailscale wants approval, the dispatch is refused before anything changes: "devbox needs you to approve the sign-in on Tailscale", with an **Open Link** button. The link is opened only on a click.
- **Mid-dispatch,** work rides the connection already open. If it must be reopened and wants approval, the machine shows "Needs approval", the worker keeps running on its machine, and the orchestrator gets one event.
- Settings recommends an `accept` rule for machines that run agents unattended, from the hub only (above).

### What still needs keys

This replaces keys for **signing in to the machine**, and nothing else:

- **`git push` and `git fetch` from the remote** over SSH still need a key there or a forwarded agent. devbox uses `git@github.com`, and has both.
- **Signed commits** still need the signing key or agent.
- **Agent forwarding** still works if the policy allows it (tested on devbox), but it forwards this computer's agent, so a dead agent still breaks pushes from the remote. A key on the remote, or HTTPS with `gh`, avoids that.

### Reverse forwards

`architecture.md` says Tailscale SSH makes the landing socket root-owned, which is why Shelbi falls back to TCP ports. That is true of older versions. Tailscale 1.106 creates it as the signed-in user, and devbox (1.106.4) runs on the Unix forward with no TCP record. Version 1.104 doesn't have that code.

**Keep the fallback as it is.** It tests whether the socket is writable rather than guessing from the version. When an idle machine's mode changes, the daemon closes the old shared connection, redials, and rechecks the forward before the next dispatch there. `tn-qa` updates the architecture doc.

### Settings

```
 Tailscale                                                (Settings ▸ General)
 Use Tailscale for machine status                                         [ on ]
 Shows when a machine is offline and offers your tailnet's machines.

 Connect with Tailscale SSH                                              [ off ]
 Signs in with your tailnet identity instead of SSH keys, on machines
 that offer it. Pushing to Git from a machine can still need a key.

 Shelbi tag                                              [ tag:shelbi          ]
 Machines with this tag are listed first when you add one.

 Machine     Offers it                                   Use it
 devbox      Yes                                         [ Automatic ▾ ]
 mac2        No                                          [ Turn On… ]
 ohmacky     No                                          [ Turn On… ]

 These settings apply to every project on this Mac.
```

After **Turn On…** on mac2, its row says what was found, and keeps saying it:

```
 mac2        No · uses the Tailscale app, which can't accept it
```

While a machine is busy:

```
 devbox      Yes · switches when its workers finish      [ Automatic ▾ ] (dimmed)
```

Off by default. Hidden without Tailscale, like everything else. The table lists machines in any project on this computer, and recent remotes, that are tailnet peers.

## 11. Relays, forwards and the switcher

### The hub's relays (`remote_session.rs`)

- `get_relay` uses a cached live relay as today. Before it opens a **new** one, it asks `machine_state`. For an offline machine it returns at once with "devbox is offline · last seen 2h ago". Two callers pass through: the daemon's own attempt when `next_real_attempt` is due, and anything the user asked to run for real.
- This cache is per process, so a relay that answers also stamps `last_ssh_ok`. That is how the daemon's live relay keeps a CLI command from saying "offline".
- That is still `Liveness::Unreachable`, with a better `reason`. There is **no new liveness state**, so "never read as dead" holds: no restarts, no redispatch, no orphan cleanup, and a worker's pane keeps its state.
- The relay's stderr is thrown away today. `tn-relay-reason` keeps the last 4 KB and its last line becomes the reason. **That change is for everyone and has nothing to do with Tailscale.**
- `LogLevel` goes up to `INFO` only for a peer that offers Tailscale SSH (section 10). Everyone else's SSH runs exactly as today.

### Reverse forwards (`forward-modes.json`)

- While a machine is offline, skip `recheck_reverse_forward`. Every probe would time out, and a failed repair could start a pointless TCP port sweep.
- Offline **never changes** the stored Unix or TCP choice. A machine that fell back to TCP because of Tailscale SSH comes back on TCP.
- On return, recheck the forward right away instead of waiting out the 120 second gate. The machine may have rebooted and lost its `/tmp` socket.

### Coming back online

When a host goes from offline to online, the daemon, within one poll: drops the dead relay and opens a new one, rechecks the forward, polls its workspaces, and logs the event. Each step happens once per return. If SSH isn't up yet, the normal retry takes over.

### The desktop switcher ([`Plans/desktop-machine-switcher.md`](desktop-machine-switcher.md))

The app keeps its own links, apart from the hub's. `MachineLife` stays the one state machine:

- New `MachineError::Offline { last_seen }`. It is used when a connect fails, or a link is down, while Tailscale says offline. The dot is red.
- A dropped link **skips the 60 second yellow grace** when Tailscale already says offline. The grace exists because we didn't know. Now we do.
- While offline, the app **stops its own retries** and waits for `machine_state` to change, or for Try Now. The daemon's 5 minute attempt covers a wrong Tailscale for both. With no daemon running, the app keeps its retry timer, slowed to 5 minutes. When the machine is back, `probe_now` runs at once with a fresh back-off, as after a wake.
- **One change to that plan:** a first connect that failed never retries by itself today. If it failed because the machine was offline and a window is still on its screen, Shelbi tries **once** when it comes back. The screen says so.
- A link that is up stays green whatever Tailscale says, and stamps `last_ssh_ok`, so the CLI and the TUI agree with it.

### Events

```
2026-12-15T14:50:20Z project=shelbi machine=devbox state=offline source=tailscale last_seen=2026-12-15T14:50:00Z workspaces=3 active=1
2026-12-15T17:04:40Z project=shelbi machine=devbox state=online source=tailscale
```

Logged per project that declares the machine, after two polls agree, so a flapping peer doesn't fill the log. It wakes the orchestrator only when `active` is above zero, meaning a worker there has an issue in progress. The line explains itself, so the orchestrator's instructions don't change. If QA shows they must, that change ships with a `NeedsJudgment` sniffer.

With no daemon there are no events, and nothing to wake. Both activity feeds show these as "devbox went offline · 1 issue in progress" and "devbox is back", from one row in `shelbi_app::activity`.

## 12. Failure catalog

| # | Situation | What Shelbi does | Test |
|---|---|---|---|
| 1 | No CLI, setting off, stopped or logged out | Every surface matches a build with no Tailscale code (which has `tn-relay-reason`). One quiet Settings line. | `no_tailscale_changes_nothing` (each surface), `stopped_and_logged_out_read_as_unknown` |
| 2 | Status is stale (daemon dead or hung) | The file is ignored after 3 intervals. | `an_old_snapshot_is_ignored` |
| 3 | Machine just died, Tailscale still says online | Today's failure for a poll or two, then "offline". QA measures the lag. | `unreachable_becomes_offline_when_the_peer_drops` |
| 4 | Peer reads offline but answers (it lost only the control plane) | A live link stays up. Otherwise the 5 minute attempt finds it. Try Now works at once. | `a_live_link_beats_an_offline_peer`, `an_ssh_success_beats_an_older_last_seen` |
| 5 | Peer online, SSH refused | "devbox is online, but SSH didn't connect: Connection refused." | `online_and_refused_blames_ssh` |
| 6 | Peer online, SSH hangs (Tailscale SSH waiting for approval, or an ACL blocks port 22) | As 5, plus the ping result. If Tailscale sent a sign-in link, "devbox needs you to approve the sign-in" with Open Link. | `a_check_prompt_is_shown_not_hung` |
| 7 | Reached only through DERP, or an exit node is in use | Nothing. Online is online, and `Relay`, `CurAddr` and `ExitNode` are not read. | `a_derp_only_peer_is_online` |
| 8 | This hub is offline | `Self.Online` is false, so peers are unknown: as today, and no machine is called offline. | `an_offline_hub_trusts_no_peer` |
| 9 | Laptop wakes from sleep | The old file is ignored and the daemon polls at once. | `a_wake_polls_at_once` |
| 10 | Another tailnet or account is selected | The mapping is dropped and redone. Machines not on this tailnet are unknown. | `switching_tailnets_remaps_every_host` |
| 11 | A peer is renamed in the admin console | An IP or IP alias keeps working. A bare name stops resolving; while the daemon remembers its peer `ID`, the error says "mac2 is now called studio on your tailnet. Change its SSH host to studio." | `a_renamed_peer_is_named_in_the_error` |
| 12 | Reached through a jump host or proxy command | Not mapped, as today. | `a_jump_host_is_never_mapped` |
| 13 | Name resolves to a LAN address | Not mapped, even if a peer has that name. | `a_lan_address_is_not_a_peer` |
| 14 | A peer's `HostName` is `localhost` or the same as another's | Never used. | `hostname_is_never_matched` |
| 15 | Node key expired | Offline, with the expired wording. Left out of the picker. | `an_expired_peer_is_offline` |
| 16 | Tailscale changes its JSON | Missing or retyped optional fields are ignored. If nothing usable is left: unknown. | `unknown_fields_and_types_are_tolerated` |
| 17 | `tailscale` hangs or prints megabytes | Killed at 5 s or 16 MB. The daemon's other work isn't held up. | `a_hung_cli_is_killed` |
| 18 | Peer flaps | Status follows each poll. Events need two polls to agree. | `a_flapping_peer_logs_once` |
| 19 | Machine goes offline with a worker on it | The issue stays in progress, nothing restarts, the orchestrator gets one event, and the worker is picked up again on return. | `an_offline_machine_never_loses_its_worker` |
| 20 | Dispatch to an offline machine | Started by Shelbi: refused at once. Started by you: one real attempt, then refused. If it goes offline mid-launch: today's launch error, reworded. | `an_automatic_dispatch_refuses_at_once`, `a_users_dispatch_tries_once`, `a_refused_dispatch_changes_nothing` |
| 21 | Two spellings for one machine | Both get the right status. The picker shows the peer once. | `two_aliases_share_one_peer` |
| 22 | Online, SSH fails, ping direct / relayed / no reply | The matching line from section 9, added after the error. | `ping_text_becomes_a_line` |
| 23 | `tailscale ping` output changes | The plain error, with no diagnosis. | `unreadable_ping_adds_nothing` |
| 24 | Installed binary doesn't run | Reported as failed, and the previous one is put back. | `an_install_that_cannot_run_is_rolled_back` |
| 25 | Install from an unreleased hub | Copies the hub's binary, or says there's no release. | `a_dev_hub_copies_itself` |
| 26 | The policy has no SSH rule | Shows the rule to add. After Turn On, the hub tells the machine to undo at once. If that doesn't arrive, it undoes itself in 60 seconds. | `a_refused_sign_in_shows_the_rule`, `turning_on_without_a_rule_undoes_itself` |
| 27 | Approval needed during a dispatch | Refused before anything changes. A running worker is left alone. | `a_dispatch_needing_approval_changes_nothing` |
| 28 | A peer stops offering Tailscale SSH | Back to plain SSH once idle, or when the connection drops. Settings says it no longer offers it. | `a_peer_that_stops_offering_uses_plain_ssh` |
| 29 | Tailscale stops while SSH is set to use it | Plain SSH arguments, as today, with row 28's timing. | `unknown_tailscale_uses_todays_arguments` |
| 30 | One host in two projects | One entry, the same behavior in both. | `the_ssh_choice_is_shared_across_projects` |
| 31 | The app's link is up, and the CLI or daemon has none | All say the same. The link's stamp is in the file. | `every_process_agrees_on_a_machine` |
| 32 | No daemon, only remote projects open | The app reads the status itself. Two windows still run `tailscale` once. | `without_a_daemon_one_window_polls` |
| 33 | No remotes | Nothing runs until a picker, the New tab or Settings opens. | `no_remotes_means_no_polling` |
| 34 | SSH works, but the relay doesn't start | "SSH to devbox works, but Shelbi's connection to it didn't start: …". No ping. | `a_relay_failure_never_blames_ssh` |
| 35 | The shared connection breaks (blank 255, `mux_client`) | Counted as Shelbi's, not SSH's. | `a_broken_master_is_shelbis_failure` |
| 36 | Tailnet with 1,000+ peers | Polls slow with the time a read takes. Clients parse once per change. | `a_large_tailnet_backs_off`, `an_unchanged_file_is_not_parsed` |
| 37 | Mode change while a worker runs there | Refused, or put off until it's idle. Nothing is dropped. | `a_busy_machine_keeps_its_connection` |
| 38 | Approval takes 5 minutes after Turn On | The lease is renewed while it waits, up to 10 minutes. | `a_pending_approval_holds_the_undo` |
| 39 | The hub dies while waiting for approval | The machine undoes it within 60 seconds. | `silence_undoes_it` |
| 40 | Turning it on needs sudo, or the lease can't be reached | Steps only. Nothing is changed. | `without_an_undo_nothing_is_run` |
| 41 | Two processes write `tailscale-ssh.json` at once | Both changes are kept. | `two_writers_keep_both_changes` |
| 42 | `Match exec` in the user's SSH config is slow or has effects | It runs only when the mapping is redone. Killed at 2 s, and the last mapping stays. | `match_exec_runs_once_per_remap`, `a_hung_match_exec_keeps_the_mapping` |
| 43 | The other hub runs an older Shelbi | The native window still opens. No Tailnet button, and "unreachable" in place of "offline". | `an_older_hub_still_opens_natively` |

## 13. Breakdown

Nineteen subtasks on an integration branch, `jlong/tailnet-machines`, in three parts: **A** status and picker, **B** setup and diagnostics, **C** Tailscale SSH, built last. Sizes are relative.

**Two subtasks aren't about Tailscale** and can go straight to `main`: `tn-relay-reason` and `tn-setup-core`.

**Fixtures.** Real `tailscale status --json` output, sanitized: names like `*.tail0000.ts.net`, IPs in `100.64.0.0/24`, and keys, users, endpoints and account names removed. The odd parts stay: the curly apostrophe in a `HostName`, `localhost` as a `HostName`, the zero `LastSeen`, and `Active: true` on an offline peer. Needed: `running` (one offline), `derp_only`, `expired`, `self_offline`, `stopped`, `needs_login`, `mullvad`, `renamed`, `other_tailnet`, `offers_ssh`, `tagged`, `garbage`, and `large` (1,200 peers, generated from the real shape by a test helper, not checked in). Also `tailscale ping` text: direct, DERP, peer relay, no reply. Capture `stopped` and `needs_login` from a throwaway `tailscaled` in a container, not by stopping Tailscale on one of John's machines.

**No test may run the real `tailscale`.** The runner refuses inside a test binary, like the `SHELBI_HOME` guard. Tests inject output, or point `tools.tailscale` at a script in their own home.

**Off means off, proved in every client.** `tn-setting` adds a counting script as `tools.tailscale` to the existing smoke runs: every CLI command, the TUI's `every_registry_command_runs_from_the_palette`, the desktop's `app_smoke.rs`, and a daemon left running. With the setting off, the count must be zero. Later subtasks are covered without adding their own.

### Part A: status and picker

#### tn-relay-reason: say why a machine is unreachable (S, not Tailscale)
- **Scope:** keep the last 4 KB of the relay's stderr in `remote_session.rs`, and show its last line in `Liveness::Unreachable`, `shelbi workspace list` and the Machines views. Sort a failure into SSH or Shelbi's connection (section 9, step 1), as a pure function `tn-ping` reuses. **Everyone gets this.** It ships first, so the "no Tailscale" comparisons start from it.
- **Depends on:** nothing.
- **Tests:** rows 34 and 35. Refused, timed out, exit 127, blank 255, and a relay that prints a lot. A silent relay still reads as it does today.

#### tn-probe: find, run and read (M)
- **Scope:** **first, the launch gate in section 1**, with its result written there, before any other code is merged. Then: find the CLI, run it, parse it. `shelbi-state/src/tailnet.rs`: the file's type, read, write, lock and freshness, and the check that skips an unchanged file. `refresh_if_older_than`. The `tailscale:` config block and `tools.tailscale`. The test guard. The fixtures.
- **Depends on:** nothing. The gate needs a Mac where Tailscale can be quit for a few minutes (open question 4).
- **Tests:** rows 1, 2, 7, 8, 15, 16, 17 and 36. Two processes refreshing together run the script once. Config round trip.

#### tn-map: hosts, evidence and words (M)
- **Scope:** `ssh -G`, the resolver and the mapping cache. `last_ssh_ok`, with its throttle. `machine_state`, and the `last_seen` wording beside it.
- **Depends on:** `tn-probe`.
- **Tests:** rows 4, 5, 10 to 14, 21 and 42. A table test of section 2's examples with a fake `ssh -G` and resolver. `machine_state` for every combination of evidence. `Match exec` runs counted through a real `ssh -G` with a config in the test's home.

#### tn-daemon: the poll and the events (M)
- **Scope:** the tailnet thread, its cadence and back-off, the two events and their wake rule. The event in the state, CLI drain, awareness and wake classifiers. The setting taking effect.
- **Depends on:** `tn-map`.
- **Tests:** rows 3, 9, 18 and 33 with an injected clock. Turning the setting off deletes the file.

#### tn-relays: the hub's connections (M)
- **Scope:** the fast answer in `get_relay`, stamping when a relay answers, the daemon's 5 minute attempt, the skipped and immediate forward recheck, and reconnecting on return. `LogLevel=INFO` for peers that offer Tailscale SSH, keeping only its `tailscale:` lines, so a refusal on devbox is readable today.
- **Depends on:** `tn-daemon`, `tn-relay-reason`.
- **Tests:** row 19, with the `RemoteSsh` seam. A stored TCP mode survives offline and online. **Cross-process:** a real daemon and a real `shelbi` command in one test home give the same answer for a machine, in each of: live relay and Tailscale offline, attempt due, attempt just failed (row 31's CLI half). A CLI command never makes the 5 minute attempt.

#### tn-cli-words: CLI and dispatch (M)
- **Scope:** `workspace list`, `status`, `machine status`, idle counts and the heartbeat. The dispatch rule in section 4: your start at the top of `mutate::start`, Shelbi's own at the top of `start_workspace_on_task`.
- **Depends on:** `tn-map`, `tn-relay-reason`. Works from a fixture file, so it doesn't wait for `tn-daemon`.
- **Tests:** rows 1 and 20. Golden output for each command with no file, an old file and a current one. A refused dispatch leaves the worktree, the board and the events untouched. A refused relaunch doesn't count toward giving up.

#### tn-client-words: the views and the activity feed (M)
- **Scope:** the optional `offline` field on `Reachability::Unreachable`, and the prober asking `machine_state` before it runs SSH. The Machines views and the Settings status in both clients. **The activity feed's row for the two machine events**, in `shelbi_app::activity` and both clients.
- **Depends on:** `tn-map`, `tn-relay-reason`.
- **Tests:** rows 1 and 43: an answer with the field is read by the old type, and one without it by the new. `QUERY_PROTOCOL_VERSION` is still 1. The feed row in both clients, and an event for an unknown machine.

#### tn-switcher: the desktop's machine states (M)
- **Scope:** `MachineError::Offline`, the skipped grace, the retries and the reconnect cue in `MachineLife` and `machine_registry.rs`. The app's links stamping the file. Reading the status itself when no daemon runs. The switcher's "Offline", the machine screens, the New tab's recent rows, the palette lines and the VoiceOver labels.
- **Depends on:** `tn-map`. Desktop only.
- **Tests:** rows 31 (the app's half) and 32. `MachineLife` units with the injected clock. `a_machine_back_online_reconnects_at_once`, `a_first_connect_that_failed_offline_retries_once`, and `a_live_link_beats_an_offline_peer` in `app_machine_tests.rs`. Visual scenes in Light and Dark, with and without Tailscale.

#### tn-setting: the Tailscale group (M)
- **Scope:** the status toggle and the Shelbi tag on Settings ▸ General in both clients, over one shared model, and the pointer in the Machines section. `shelbi tailscale`, with `on`, `off` and `tag`, hidden from `--help`. `config lint`. The global configuration page on the site. The "off means off" runs above.
- **Depends on:** `tn-probe`.
- **Tests:** each of the four group states in both clients. It opens with no project, and in a window with only a remote project. A write keeps unknown keys. A failed write puts the toggle back. `shelbi --help` is the same with and without a CLI, and looks for none.

#### tn-picker-model: the list and the host to fill (M)
- **Scope:** `shelbi_app::launch::tailnet_peers`: filtering, tag order, `Added`, and the host choice, including reading aliases from SSH config. `ProjectSource::tailnet_peers()` and its query, local and remote, with `Unsupported` read as none.
- **Depends on:** `tn-map`.
- **Tests:** devbox, mac2 and ohmacky fill the hosts in section 7, and the iPhone isn't offered. No tags, some tagged, and a custom tag. MagicDNS off. `Include`, patterns and the 100 alias cap. An empty list without Tailscale, and from an older hub.

#### tn-picker-desktop (M)
- **Scope:** the Tailnet button and menu in Add Machine and the Connect dialog. The New tab's "On your tailnet" group. Both refresh when they open.
- **Depends on:** `tn-picker-model`, `tn-switcher` (both change `launch.rs`).
- **Tests:** pick by mouse and by keyboard. Esc closes only the menu. An edited Name is kept. A scene without Tailscale matches today's.

#### tn-picker-tui (S)
- **Scope:** the Ctrl+T list in the TUI's Add machine form and its Connect dialog.
- **Depends on:** `tn-picker-model`.
- **Tests:** open, move, pick, Esc. Without Tailscale there is no hint and the chord does nothing. Narrow terminals.

### Part B: setup and diagnostics

#### tn-setup-core: finish the installer (M, not Tailscale)
- **Scope:** `machine::setup` and `machine_readiness`: check the installed binary runs and put the old one back if not, copy from an unreleased hub, update the managed copy, and the per-OS help text. Plain SSH only.
- **Depends on:** nothing. Can start on day one.
- **Tests:** rows 24 and 25. Each failure line. A `PATH` install is never touched. macOS without the command line tools. The fake `RemoteExec` covers all of it.

#### tn-setup-ui: one button (M)
- **Scope:** Set Up with the checklist in Add Machine, and Install Shelbi and Update on the machine screen and in the Connect dialog, in both clients. It works for a typed host, so **it doesn't wait for the pickers**. Whichever lands second in those forms rebases.
- **Depends on:** `tn-setup-core` only.
- **Tests:** nothing installs without a click. Cancel, retry, and a dropped connection. A typed host and, once the pickers exist, a picked one get the same flow.

#### tn-ping: which part failed? (M)
- **Scope:** run and read `tailscale ping`, the shared rate limit, the added lines, and the Remotes section in `shelbi doctor`. It uses `tn-relay-reason`'s sorting of failures.
- **Depends on:** `tn-cli-words`, `tn-client-words`, `tn-switcher`, the three places its line shows.
- **Tests:** rows 22 and 23. The error isn't delayed. Never runs when off, offline or unknown, after a refused sign-in, or when SSH works and the relay doesn't. No line says the network is fine. Doctor with and without Tailscale.

### Part C: Tailscale SSH

#### tn-ssh-connect: use it where it's offered (L)
- **Scope:** `tailscale-ssh.json` with its lock, and `tailscale.ssh`. The one function that supplies the arguments, used by every command that opens, checks or closes the shared connection. The known-hosts file, and the hub and app connections. **The idle check, and the daemon switching a machine when its workers finish.** Reading Tailscale's messages, and the approval check before a dispatch.
- **Depends on:** `tn-relays`, `tn-cli-words` (both it and the approval check change the same dispatch refusal).
- **Tests:** rows 6, 27 to 30, 37 and 41. Exact arguments for each mode, with today's arguments unchanged when it's plain. A mode change with a worker running is refused, for each way to ask, and a worker that another hub started counts. The global switch waits, and then switches once. A dispatch and a mode change racing for the lock. A wrong host key is refused. Agent forwarding survives.

#### tn-ssh-enable: turn it on for a machine (L)
- **Scope:** `shelbi __tailnet-lease` and the hub's side of it, the checks before it, steps for every case that can't undo, the macOS and NAS answers, turning it off again, and the suggested rule with its list of devices.
- **Depends on:** `tn-ssh-connect`.
- **Tests:** rows 26 and 38 to 40. **Turning it on with a worker running is refused.** A fake `tailscale` script and a fake remote cover success, refusal, an approval after 5 minutes, an approval that never comes, the hub dying, the hello not arriving, sudo, and the Tailscale app. The rule for this setup never has the shared tag as its source, and its text names the iPhone. The no-op `--ssh=false` fails for a user who isn't the operator, checked against a real `tailscaled` in a container.

#### tn-ssh-ui: settings and consent (M)
- **Scope:** the global switch, the per-machine table and the consent dialog in both clients, the steps and the rule with Copy, Open Link for approvals, and `shelbi tailscale ssh`.
- **Depends on:** `tn-ssh-enable`, `tn-setting`.
- **Tests:** nothing runs without consent. Each row state in both clients, including mac2 before and after Turn On… is pressed. A busy machine's row. The CLI asks before turning it on, and needs `--yes` without a terminal.

### Finish

#### tn-qa: end to end and docs (L)
- **Scope:** the whole catalog on real machines, **once for A and B and again for C**. Sleep ohmacky and time how long until Tailscale and then Shelbi notice, wake it and time the reconnect. Stop sshd on a test machine. Set up a clean Linux box and a clean Mac. **Turn Tailscale SSH on and test its undo, with and without an approval, on a throwaway machine or container first, not on ohmacky.** A pass on a computer with no Tailscale, and one with only remote projects. Update [`Engineering/architecture.md`](../Engineering/architecture.md), `desktop/docs/parity.md`, a status doc, and the site's remote sessions and configuration pages.
- **Depends on:** everything in the parts it covers.

### Order

| Wave | Can run in parallel | Waits for |
|---|---|---|
| 1 | `tn-relay-reason`, `tn-probe`, `tn-setup-core` | nothing |
| 2 | `tn-map`, `tn-setting`, `tn-setup-ui` | `tn-probe`; `tn-probe`; `tn-setup-core` |
| 3 | `tn-daemon`, `tn-cli-words`, `tn-client-words`, `tn-switcher`, `tn-picker-model` | `tn-map` (and `tn-relay-reason` for the two `words`) |
| 4 | `tn-relays`, `tn-picker-desktop`, `tn-picker-tui`, `tn-ping` | `tn-daemon`; `tn-picker-model` and `tn-switcher`; `tn-picker-model`; the two `words` and `tn-switcher` |
| 5 | `tn-qa` for A and B | waves 1 to 4 |
| 6 | `tn-ssh-connect`, then `tn-ssh-enable`, then `tn-ssh-ui` | `tn-relays` and `tn-cli-words`; each other |
| 7 | `tn-qa` for C | wave 6 |

- **Each part ships alone.** Setup (`tn-setup-core`, `tn-setup-ui`) needs nothing from A. `tn-ping` needs A's status. C needs A's.
- **Overlaps:** `tn-client-words` and `tn-setting` both touch the two Workspaces pages (the status cell, and the pointer). `tn-setup-ui` edits the same forms as the pickers, and the same machine screen as `tn-switcher`. Expect small rebases.
- **By area:** CLI and hub are `tn-relay-reason`, `tn-probe`, `tn-map`, `tn-daemon`, `tn-relays`, `tn-cli-words`, `tn-setup-core`, `tn-ssh-connect` and `tn-ssh-enable`. Desktop only: `tn-switcher` and `tn-picker-desktop`. TUI only: `tn-picker-tui`. The rest touch both clients.
- **Useful early:** `tn-relay-reason` alone would have explained this morning's devbox outage. Adding `tn-probe`, `tn-map`, `tn-daemon` and `tn-cli-words` delivers offline status in the CLI and dispatch.
- Anything under `desktop/` also runs the desktop build, clippy and tests.

## 14. Follow-ups, not in this plan

- `tailscale serve` for review servers.
- A Tailscale transport (`tsnet`).
- Cloning the project's checkout during setup.
- Installing agent CLIs or Git.
- LocalAPI push updates instead of polling.
- Using the peer's `ID` to merge two aliases for one machine in the switcher (open question 8 in that plan).
- Windows peers, once Shelbi runs there.
- **A separate leak to file:** devbox's `/tmp` held about 100 old `shelbi-hub-501-*.sock` files on 2026-12-15, and one `shelbi workspace list` took the count from 96 to 97.

## 15. Open questions for John

### These need you

1. **May Shelbi run `tailscale set --ssh` on a remote?** This is the one change it would make to Tailscale. *Recommended: yes, with the consent dialog for each machine, only where the machine can undo it by itself, and never while a worker runs there. A person doing it by hand can lock themselves out. The alternative is steps only, which drops most of `tn-ssh-enable`.*
2. **Would you add a `tag:shelbi-hub` tag to mac1 only?** Tailscale SSH to ohmacky needs a policy rule, and one built on `tag:thirty-two-pixels` would let your iPhone sign in to every machine with no key. Shelbi never edits the policy, so you'd add the tag and the rule. *Recommended: yes, when you turn it on for ohmacky.*
3. **May everyone see the real SSH error on an unreachable machine?** It changes ``relay to `devbox` is unreachable`` to ``relay to `devbox`: Connection refused`` for people without Tailscale too. *Recommended: yes, as its own change (`tn-relay-reason`), first.*
4. **Which Mac can have Tailscale quit for a few minutes?** `tn-probe` must learn whether our status read launches a stopped app, on the standalone and App Store builds, before any polling is merged. The Mac drops off the tailnet while it runs. *Recommended: mac2 when no workers are on it, or a spare Mac. The App Store build needs an Apple ID signed in.*
5. **Is red plus the word "Offline" right in the switcher?** Figma has only a dot and a name. *Recommended: yes. The dot says whether you can use the machine, and a muted word on the right says why. Other states show no word.*
6. **Should we publish a Linux ARM build?** Setup stops on ARM Linux without one. *Recommended: yes, as its own small release task.*

### We'll go with these unless you object

7. **No remotes means no polling.** Shelbi reads the tailnet only while a picker, the New tab or Settings is open, so a list can take a moment to appear the first time.
8. **A machine you're waiting for connects by itself when it comes back:** one attempt, only while a window is on its screen.
9. **The picker fills the short name** (`mac2`) when it resolves, as your projects do, and the full MagicDNS name otherwise.
10. **The New tab lists tailnet machines you've never connected to,** at most 5, under "On your tailnet".
11. **A machine going offline wakes the orchestrator** only when a worker there has an issue in progress.
12. **A stopped Tailscale is mentioned only in Settings,** even when a `100.x` machine can't be reached. That follows your rule.
13. **`tag:shelbi` is the default tag** for the picker's order. You can set yours to `tag:thirty-two-pixels` today.
14. **Updating Shelbi on a remote takes one click.** It never happens by itself, since agents may be running there.
15. **Setup doesn't clone the project.** It says where to clone it. A follow-up can do more.
16. **The CLI has no picker,** because there's no `shelbi machine add` to pick for.

### Decided in revision 2

- Settings go on Settings ▸ General.
- Dispatch to an offline machine is refused at once when Shelbi starts it, and tries once for real when you do.
- Tailscale SSH (Part C) stays in full, after A and B.
### John's answers (2026-12-15)

1. **Yes**, Shelbi may run `tailscale set --ssh`: consent per machine, only where the machine can undo it by itself, never while a worker runs there.
2. **The shared tag is fine.** No `tag:shelbi-hub`. The suggested rule may use `tag:thirty-two-pixels` (the user's own tag) as its source. Shelbi still states the breadth plainly next to the rule ("every device with this tag, your iPhone included, can sign in without a key"), and offers the hub-only form as the narrower alternative. `tn-ssh-enable`'s test "the rule never has the shared tag as its source" becomes "the rule's text names the devices it lets in".
3. **Yes**, the real SSH error for everyone, shipped first as `tn-relay-reason`.
4. **mac2, when no workers are on it**, for `tn-probe`'s launch gate. The App Store build test needs an Apple ID signed in there.
5. **Yes**, red dot plus a muted "Offline" in the switcher.
6. **Yes**, publish a Linux ARM build, as its own small release task.

Questions 7 to 16 take the recommended answers.
