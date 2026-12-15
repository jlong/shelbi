# Tailnet machines: status, picker, setup and Tailscale SSH

Status: plan, ready for John's review (2026-12-15). Nothing is built yet.

## Summary

For people whose remotes are on a tailnet:

1. **Offline status.** When Tailscale says a machine is offline, Shelbi says so at once ("devbox is offline · last seen 2h ago"). An unreachable relay reads as Shelbi's problem only when the machine is online. When it comes back, Shelbi reconnects promptly.
2. **Machine picker.** Add Machine, the Connect dialog and the New tab offer the tailnet's machines. Typing a host by hand stays.
3. **Remote setup.** Pick a machine and Shelbi installs itself there. This works for any SSH host.
4. **Diagnostics.** When a machine is online but Shelbi can't connect, `tailscale ping` says whether the network or the machine is at fault.
5. **Tailscale SSH**, off by default: sign in with the tailnet identity instead of SSH keys.

The daemon runs `tailscale status --json` every 20 seconds, works out which configured hosts are tailnet peers, and publishes one small file that the CLI, the TUI and the desktop app read. There is no new dependency and no API key.

**People who don't use Tailscale see nothing new**, apart from one quiet line in Settings and the better remote setup, which isn't about Tailscale.

**Worth knowing before you approve it:** Tailscale SSH helps less here than it sounds. devbox already uses it, mac2 can't, and only ohmacky would change (section 10).

## Decisions already made (John, 2026-12-15)

- **Invisible without Tailscale.** With no `tailscale` CLI, with Tailscale stopped or logged out, or for a host that isn't a peer: no Tailscale UI (no empty "Tailnet" section, no "not on tailnet" label, no install nag). Machine state shows exactly as today.
- **On by default when detected.**
- **Read-only, with one exception.** The only change Shelbi may make is `tailscale set --ssh` on a remote, with explicit consent for each machine. It never edits the tailnet policy.
- **Every Tailscale setting is global**, never in a project's YAML. The choice for each machine is keyed by host, so a host used by several projects behaves the same in all of them.
- **Tailscale SSH is off by default**, and plain SSH keeps working.
- **A setting, "Use Tailscale for machine status"**, whose main job is turning it off. Off means Shelbi never runs `tailscale`. Without Tailscale it shows at most one quiet line with the toggle disabled.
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

When nothing is found, look again every 5 minutes and whenever Settings opens. Installing Tailscale needs no restart of Shelbi.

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

## 2. Mapping a host to a peer

Input: the host string Shelbi gives to `ssh` (`mac2`, `devbox`, `jlong@devbox`, `100.94.14.119`, a MagicDNS name).

1. **Ask ssh.** Run `ssh -G <host>` (about 4 ms, opens no connection) and read `hostname`, `proxyjump` and `proxycommand`. This resolves aliases, `Include` and `Match` exactly as the real connection will.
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

**Cache:** the mapping is kept in memory. It is worked out again when a host is new, when `~/.ssh/config` changes, when the tailnet changes, and every 10 minutes. If a lookup fails or times out, the last good mapping is kept, so a DNS hiccup doesn't drop a machine's status.

## 3. Where it runs

```
 tailscale status --json            ssh -G, resolver
          │ every 20 s                    │ cached
          ▼                               ▼
 ┌──────────────────── shelbi daemon ───────────────────┐
 │ tailnet thread: parse, map, weigh evidence           │
 │   ├─► relay cache and poller (in process)            │
 │   ├─► events.log: machine went offline / came back   │
 │   └─► ~/.shelbi/tailnet.json (0600, atomic write)    │
 └──────────────────────────┬───────────────────────────┘
          ┌─────────────────┼──────────────────┐
          ▼                 ▼                  ▼
    CLI (one read)   TUI (its refresh)   desktop (its registry watch)
```

**The daemon is the only thing that polls.** Clients read the file on ticks they already have: 500 ms in the TUI, 3 s in the desktop's machine registry, once per CLI command. No control protocol change is needed.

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
    "devbox":  { "peer": "nA1", "state": "online" },
    "ohmacky": { "peer": "nC3", "state": "offline", "last_seen": "2026-12-15T14:50:00Z" }
  }
}
```

**Freshness.** A file older than three intervals (`checked_at + 3 × every_secs`) is ignored, as if it weren't there. A dead daemon or a laptop just out of sleep can never leave a stale "offline" on screen. The daemon polls at once after a wake, using the same clock-jump check as `WakeWatch`.

**Cadence and cost**

| Situation | Poll | Cost |
|---|---|---|
| At least one SSH machine or recent remote | 20 s | About 40 ms of CPU per poll, or 0.2% of one core. 10 KB of JSON with 4 peers. |
| Tailscale running, no remotes | 60 s | Keeps the picker ready. |
| Stopped, logged out or failing | 60 s | |
| CLI not found | never run | A few file checks every 5 minutes. |
| Setting off | never run | The file is deleted. |

It also removes cost. Today each workspace on a down machine waits out its own SSH timeout on every poll.

## 4. States and words

### What Tailscale tells us

| State | When | What the user sees |
|---|---|---|
| **Online** | `Online: true` | Nothing extra. A failure now reads as Shelbi's or SSH's. |
| **Offline** | `Online: false` with a real `LastSeen`, or `Expired: true` | "offline · last seen 2h ago" |
| **Unknown** | everything else | Exactly today's behavior |

Unknown covers all of these, and Shelbi never tells them apart in the UI: CLI missing, setting off, stopped, logged out, starting up, host isn't a peer, behind a jump host, `Self.Online` false, stale file, and `Online: false` without a `LastSeen`. The reason goes to the debug log.

### Combining it with what Shelbi sees

The strongest evidence wins:

1. **A live link** (a relay or session that is up). The machine is connected, whatever Tailscale says. Shelbi never drops a working link because of Tailscale.
2. **An SSH success after Tailscale's `LastSeen`**, within the last 60 seconds. Reachable.
3. **Tailscale says offline.** Offline, at once, with no SSH attempt first.
4. **An SSH or relay failure.** Unreachable, as today.

Because Tailscale can be wrong about a peer that only lost its route to the control plane, the daemon still makes one real SSH attempt every 5 minutes to an offline machine. If it works, rule 2 and then rule 1 apply.

**What the user asks for always runs for real.** Try Now, Try Again, Connect, Test connection, `shelbi machine check` and `shelbi machine setup` all use SSH, and only their failure text mentions Tailscale. Dispatch is the exception: it refuses (below), because a half-started dispatch costs more than a wrong refusal.

### Wording

- Long: **devbox is offline · last seen 2h ago**. Short: **offline · last seen 2h ago**. No usable time: **devbox is offline**.
- Ages: `just now`, `4m ago`, `2h ago`, `3d ago`, then a date after 30 days. One shared function, `shelbi_app::launch::machines::last_seen`.
- Tailscale is named only where the user might ask "says who?": the machine screen, the dispatch refusal and tooltips.
- Expired key: **devbox is offline · its Tailscale key has expired**.
- Online, but Shelbi can't get through: **devbox is online, but Shelbi's connection to it failed: \<ssh's last line\>**.

### Surface by surface

| Surface | Offline | Online, connection failed | Tailscale unknown (no Tailscale) |
|---|---|---|---|
| `shelbi workspace list`, STATE | `offline (devbox last seen 2h ago)` | `unreachable (devbox is online; relay failed: <reason>)` | ``unreachable (relay to `devbox` is unreachable)``, as today |
| Same, for a busy workspace | `in_progress: fix-login (devbox offline, last seen 2h ago)` | `in_progress: fix-login` | as today |
| `shelbi status` | `workspaces: 5 idle, 1 busy, 3 offline (devbox, last seen 2h ago)` | as today | as today |
| `shelbi machine status`, REACHABLE | `offline (2h ago)` | `unreachable`, as today | as today |
| Dispatch (`shelbi issue start`, board, supervisor) | Refused before anything is changed | Today's error, plus "devbox is online" | as today |
| TUI Machines view and Settings | `● offline · last seen 2h ago` | `● unreachable: <reason>` | as today |
| Desktop Machines view and Settings | "Offline", with "Last seen 2h ago" under it | "Unreachable" with the reason | as today |
| Desktop switcher, New tab, machine screen | "Offline" and its screen (section 5) | Today's screen, "It's online on your tailnet." added | as today |
| Add Machine, Connect dialog | Tailnet button; failed tests say "offline" | "It's online, but…" added to the failure | No button, as today |

Two side effects to handle:

- **Idle counts.** `shelbi status` said "8 idle, 1 busy" while devbox's three workspaces were unreachable. Offline workspaces leave the idle count there and in the heartbeat's `idle_workspaces=`, so Zen isn't woken for capacity that doesn't exist.
- **Remote projects.** A native window on another machine's project shows that hub's own view of its machines. The probe runs there (`ProjectSource::machine_reachability`), so it reads that hub's file.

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
error: devbox is offline (Tailscale last saw it 2h ago), so delta can't start fix-login.
       Nothing was changed. Pick another workspace, or start it when devbox is back.
```

Without Tailscale: today's output.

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
        It's online on your tailnet, but Shelbi couldn't connect:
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

There is no Settings ▸ Machines page. Machines are a section of **Settings ▸ Workspaces**, in both clients, and the row goes under that section's table.

```
 Machines                                                     [ + Add machine ]
 ┌────────────────────────────────────────────────────────────────────────────┐
 │ hub       This Mac           ~/Workspaces/shelbi        6   ● Local         │
 │ devbox    ssh devbox         ~/Workspaces/shelbi        3   ● Offline       │
 │                                                             Last seen 2h ago│
 └────────────────────────────────────────────────────────────────────────────┘
 Use Tailscale for machine status                                         [ on ]
 … the rest of the Tailscale group, drawn in section 10

 When there is no CLI:
 Tailscale not found · machine status uses SSH                   [ off, dimmed ]

 When it is stopped or logged out:
 Tailscale isn't running · machine status uses SSH                        [ on ]
```

Each of the last two lines replaces the whole group. When Tailscale is installed but not running, the toggle stays usable so it can still be turned off.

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
  "devbox":  { "use": "on",  "peer": "nA1" },
  "ohmacky": { "use": "on",  "peer": "nC3", "turned_on_by_shelbi": "2026-12-16T15:00:00Z" },
  "mac2":    { "use": "off", "peer": "nB2" }
}
```

- **`tailscale-ssh.json`** works like `forward-modes.json`: a flat map keyed by the host string, written atomically. Updates take a lock, because two apps can write it. A missing or broken file means automatic for every machine. A host that isn't listed but is the same `peer` as one that is uses that entry, so `devbox` and `100.94.14.119` agree.
- **Which wins:** the machine's own `on` or `off`, then the global switch. Either way it only applies to a machine that offers Tailscale SSH.
- **Enabled off** takes effect on the daemon's next tick, and it checks the file at least every 5 seconds. It deletes `tailnet.json`, runs nothing, and turns the other settings off with it. Clients check the setting before they read the file.

**How each client reads and changes them**

| | Reads | Changes |
|---|---|---|
| Desktop, TUI | Settings ▸ Workspaces, the Tailscale group under Machines, over one shared model in `shelbi_app::settings::tailscale` | The same rows: `update_user_config`, which keeps unknown keys, and the per-host file |
| CLI | `shelbi tailscale`: what was found, each setting, and each machine's state | `shelbi tailscale on\|off`, `shelbi tailscale tag <tag>`, `shelbi tailscale ssh on\|off`, `shelbi tailscale ssh <host> on\|off\|auto` |
| Config file | | Edit `config.yaml`. `shelbi config lint` checks the block. |

- `shelbi tailscale` is new, because there is no `shelbi config set`. It's left out of `shelbi --help` when no Tailscale CLI is found, and says "Tailscale not found · machine status uses SSH" if run anyway.
- **On a remote project** the group is hidden. That hub's own settings apply, and they are changed on that machine.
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
- **Add Machine:** the project's hub. For a remote project that is the other machine's tailnet view, so `ProjectSource` gains `tailnet_peers()`, which travels over the relay like its other reads.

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
| Linux on ARM | "No published Shelbi binary" | Same message. Publishing that build is open question 13 |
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

When a machine is online but Shelbi can't connect, this answers "is it the network or the machine?"

**Command:** `tailscale ping --c 3 --timeout 2s <peer IPv4>`, killed after 6 seconds. Real output, from this setup:

```
pong from devbox (100.94.14.119) via <LAN address>:41641 in 6ms      direct
pong from mac2 (100.118.110.94) via <LAN address>:41641 in 8ms      direct
ping "100.98.82.122" timed out                                      ohmacky, offline; "no reply", exit 1
```

`via DERP(iad)` means a Tailscale relay, and `via peer-relay(…)` another peer. A peer that only answers through DERP still exits 1 ("direct connection not established"), so **read the pong lines, not the exit code**. There's no JSON form. If the text doesn't match, leave the diagnosis out and show the plain error.

| Result | Added to the error |
|---|---|
| Direct | "The network to devbox is fine (direct, 6 ms), so the problem is SSH on devbox." |
| Relayed | "devbox is reachable only through Tailscale's relay in iad (48 ms). That's slower, but it should work, so the problem is probably SSH on devbox." |
| No reply | "Tailscale lists devbox as online, but it didn't answer. It may have just gone to sleep." |

- **When:** only after a failed connection to a peer that reads online. At most once per machine every 5 minutes, or again on Try Again. Never on a schedule, and never with the setting off.
- **It never delays the error.** The error shows at once and this line is added when it arrives.
- **Where:** the machine screen, Test connection, `shelbi machine check`, and the reason in `shelbi workspace list` when a recent result exists. It is kept in `tailnet.json` as `hosts.<host>.ping`.

**`shelbi doctor`.** `Plans/shelbi-doctor.md` has a Remote section, but it's a draft and today's command only reports API budgets. So this adds a small Remotes section to today's command, shaped like that plan's `Finding`, which moves into it later:

```
Remotes
  ✓ mac2       online · direct, 8 ms · ssh ok · shelbi 0.17.0
  ✗ devbox     online · direct, 6 ms · ssh: Connection refused
      → The network is fine. Check SSH on devbox: sudo systemctl status ssh
  ✗ ohmacky    offline · last seen 2h ago
```

Without Tailscale the same rows show only the `ssh` and `shelbi` parts.

## 10. Tailscale SSH

With Tailscale SSH, the tailnet identity signs you in. There are no keys and no agent, so a dead `SSH_AUTH_SOCK` or "Permission denied (publickey)" can't happen at login.

### Where this setup stands

| Machine | Tailscale SSH server |
|---|---|
| devbox | **Already on.** It answers as `Tailscale` and accepts the login with no key. Shelbi uses it today without knowing. |
| ohmacky | Off, as far as its status shows. Linux, so it can be turned on. **The one machine this would change.** |
| mac2 | **Can't run it.** It has the standalone Tailscale app, and both macOS app builds refuse to be a Tailscale SSH server. Only the open-source `tailscaled` can on a Mac. mac2 keeps needing SSH keys. |

A live test against devbox, with keys disabled and `SSH_AUTH_SOCK` pointing nowhere, logged in fine.

### Detecting it

- **A peer offers it** when its status has `sshHostKeys`. Tailscale publishes them only while its SSH server is on (devbox has 3, the others none).
- **This tailnet allows it** when `Self.CapMap` has `https://tailscale.com/cap/ssh`. John's does.
- The version and macOS build of a peer aren't in the status. They're read over SSH when the user asks to turn it on.

### How Shelbi connects: plain `ssh`, not `tailscale ssh`

`tailscale ssh` is a wrapper that runs the system `ssh`. It is **refused in the App Store build**, and it picks its own options, which would get in the way of Shelbi's shared connection, reverse forward and sign-in dialog. Plain `ssh` to the tailnet address reaches the same server. Shelbi adds these to the `ssh <host>` it already runs:

```
-o HostName=<full MagicDNS name>          the peer's IPv4 when MagicDNS is off
-o PubkeyAuthentication=no                never touches keys or the agent
-o UserKnownHostsFile=~/.shelbi/ssh/tailnet_known_hosts
-o GlobalKnownHostsFile=/dev/null
-o StrictHostKeyChecking=yes  -o UpdateHostKeys=no
```

- The host string stays `devbox`, so `User`, `ForwardAgent` and the rest of the alias still apply.
- The known-hosts file is written by the daemon from the peers' `sshHostKeys`, the way `tailscale ssh` writes its own. A first connection needs no host-key prompt, and a wrong key is still refused.
- **Don't use `IdentityAgent=none`.** It would also turn off agent forwarding.
- One function in `shelbi-ssh` supplies these, used by the hub's commands and relays and by the apps' own connections (`launch/ssh.rs`), so they can't disagree.

When Tailscale is unknown, its setting is off, or the peer stops offering it, Shelbi uses today's arguments exactly.

**What "off" means.** Tailscale takes over port 22 on the machine's tailnet address. With this setting off, devbox still signs in through Tailscale SSH, as today. The setting controls whether Shelbi *relies* on it and skips keys. The Settings text says so.

### Turning it on for a machine

Two things are needed: `tailscale set --ssh` on that machine, and an `ssh` rule in the tailnet policy.

**Recommended: Shelbi offers to run `tailscale set --ssh`,** per machine, after explicit consent, and can undo it. The alternative is guidance only. See open question 11.

```
 ┌ Turn on Tailscale SSH on ohmacky? ─────────────────────────────┐
 │ Shelbi will run this on ohmacky:                               │
 │   tailscale set --ssh                                          │
 │                                                                │
 │ • Anyone your tailnet policy allows can then sign in to        │
 │   ohmacky without an SSH key.                                  │
 │ • SSH connections open to ohmacky over Tailscale will hang,    │
 │   yours included. Running agents keep going.                   │
 │ • If Shelbi can't sign in within 60 seconds, ohmacky turns     │
 │   it back off by itself.                                       │
 │                                                                │
 │                        [ Cancel ]  [ Turn On Tailscale SSH ]   │
 └────────────────────────────────────────────────────────────────┘
```

**The undo matters.** If the policy has no matching rule, turning this on takes over port 22 and **locks the user out over the tailnet**. So the script:

1. runs detached on the remote, since its own connection is about to hang;
2. runs `tailscale set --ssh --accept-risk=lose-ssh` (without that flag it stops to ask a question);
3. waits 60 seconds for Shelbi to sign in again with the options above and leave a confirmation file;
4. otherwise runs `tailscale set --ssh=false --accept-risk=lose-ssh`.

It is refused while a dispatch to that machine is starting.

| Situation | What Shelbi does |
|---|---|
| Linux, and the user is Tailscale's operator (devbox is set up this way) | Runs it. |
| Linux, needs sudo | Tries `sudo -n`. If that asks for a password, shows `ssh -t ohmacky 'sudo tailscale set --ssh'` to run in a terminal, and says there's no automatic undo. |
| macOS with a Tailscale app | Never offered. "mac2 uses the Tailscale app, which can't accept Tailscale SSH. Shelbi keeps using your SSH keys." |
| Synology, QNAP | Not supported by Tailscale. Its own message is shown. |

**Turning it off on the machine** (`tailscale set --ssh=false`) is offered only where Shelbi turned it on, uses the same undo, and first checks that the machine's own SSH server is running.

### The policy rule

**Shelbi never edits the tailnet policy.** When sign-in is refused, it shows the rule to add, filled in from both machines, with a Copy button and a link to the admin console's access controls page. On this setup every machine is tagged `tag:thirty-two-pixels`, so:

```json
{
  "action": "accept",
  "src":    ["tag:thirty-two-pixels"],
  "dst":    ["tag:thirty-two-pixels"],
  "users":  ["jlong"]
}
```

| This machine → remote | `src` / `dst` | Note |
|---|---|---|
| Tagged → tagged | the two tags | `accept` only. Tailscale doesn't allow `check` from a tagged device. |
| Yours → yours, untagged | `autogroup:member` / `autogroup:self` | Tailscale's default policy has this rule with `check`. |
| Yours → tagged | your login / the tag | |
| Tagged → untagged | none works | "A tagged machine can only use Tailscale SSH to reach other tagged machines." |

- It names the one user, not `autogroup:nonroot`, which with a tag would let that source sign in as anyone.
- It also says that access to port 22 must be allowed by the policy's network rules.

### Approval prompts (check mode)

A `check` rule makes Tailscale ask for approval in a browser every 12 hours by default. The connection waits, and `BatchMode` doesn't stop it.

- **Shelbi can't see the prompt today.** It runs `ssh` at `LogLevel=ERROR`, which hides it. Confirmed on devbox: a refused login printed "tailnet policy does not permit you to SSH as user …" at `INFO` and **nothing at all** at `ERROR`. Connections to a machine that offers Tailscale SSH therefore open at `INFO`, with only the `tailscale:` lines and the sign-in link kept.
- **Before a dispatch,** Shelbi makes sure the shared connection is up. If Tailscale wants approval, the dispatch is refused before anything changes: "devbox needs you to approve the sign-in on Tailscale", with an **Open Link** button. The link is opened only on a click.
- **Mid-dispatch,** work rides the connection already open. If it must be reopened and wants approval, the machine shows "Needs approval", the worker keeps running on its machine, and the orchestrator gets one event.
- Settings recommends an `accept` rule for machines that run agents unattended.

### What still needs keys

This replaces keys for **signing in to the machine**, and nothing else:

- **`git push` and `git fetch` from the remote** over SSH still need a key there or a forwarded agent. devbox uses `git@github.com`, and has both.
- **Signed commits** still need the signing key or agent.
- **Agent forwarding** still works if the policy allows it (tested on devbox), but it forwards this computer's agent, so a dead agent still breaks pushes from the remote. A key on the remote, or HTTPS with `gh`, avoids that.

### Reverse forwards

`architecture.md` says Tailscale SSH makes the landing socket root-owned, which is why Shelbi falls back to TCP ports. That is true of older versions. Tailscale 1.106 creates it as the signed-in user, and devbox (1.106.4) runs on the Unix forward with no TCP record. Version 1.104 doesn't have that code.

**Keep the fallback as it is.** It tests whether the socket is writable rather than guessing from the version. When a machine's mode changes, close the old shared connection, redial, and recheck the forward. `tn-qa` updates the architecture doc.

### Settings

```
 Tailscale                                              (under the Machines table)
 Use Tailscale for machine status                                         [ on ]
 Shows when a machine is offline and offers your tailnet's machines.

 Connect with Tailscale SSH                                              [ off ]
 Signs in with your tailnet identity instead of SSH keys, on machines
 that offer it. Pushing to Git from a machine can still need a key.

 Shelbi tag                                              [ tag:shelbi          ]
 Machines with this tag are listed first when you add one.

 Machine     Offers it                                   Use it
 devbox      Yes                                         [ Automatic ▾ ]
 mac2        No · the Tailscale app can't accept it
 ohmacky     No                                          [ Turn On… ]

 These settings apply to every project on this Mac.
```

Off by default. Hidden without Tailscale, like everything else.

## 11. Relays, forwards and the switcher

### The hub's relays (`remote_session.rs`)

- `get_relay` uses a cached live relay as today. Before it opens a **new** one to an offline machine it returns at once with "devbox is offline · last seen 2h ago", unless the 5 minute attempt is due.
- That is still `Liveness::Unreachable`, with a better `reason`. There is **no new liveness state**, so "never read as dead" holds: no restarts, no redispatch, no orphan cleanup, and a worker's pane keeps its state.
- The relay's stderr is kept (last 4 KB), and its last line becomes the reason when a relay to an online or unknown machine fails.

### Reverse forwards (`forward-modes.json`)

- While a machine is offline, skip `recheck_reverse_forward`. Every probe would time out, and a failed repair could start a pointless TCP port sweep.
- Offline **never changes** the stored Unix or TCP choice. A machine that fell back to TCP because of Tailscale SSH comes back on TCP.
- On return, recheck the forward right away instead of waiting out the 120 second gate. The machine may have rebooted and lost its `/tmp` socket.

### Coming back online

When a host goes from offline to online, the daemon, within one poll: drops the dead relay and opens a new one, rechecks the forward, polls its workspaces, and logs the event. Each step happens once per return. If SSH isn't up yet, the normal retry takes over.

### The desktop switcher (`Plans/desktop-machine-switcher.md`)

The app keeps its own links, apart from the hub's. `MachineLife` stays the one state machine:

- New `MachineError::Offline { last_seen }`. It is used when a connect fails, or a link is down, while Tailscale says offline. The dot is red.
- A dropped link **skips the 60 second yellow grace** when Tailscale already says offline. The grace exists because we didn't know. Now we do.
- While offline, retries slow from 30 seconds to 5 minutes. When the machine is back, `probe_now` runs at once with a fresh back-off, as after a wake.
- **One change to that plan:** a first connect that failed never retries by itself today. If it failed because the machine was offline and a window is still on its screen, Shelbi tries **once** when it comes back. The screen says so.
- A link that is up stays green whatever Tailscale says.

### Events

```
2026-12-15T14:50:20Z project=shelbi machine=devbox state=offline source=tailscale last_seen=2026-12-15T14:50:00Z workspaces=3 active=1
2026-12-15T17:04:40Z project=shelbi machine=devbox state=online source=tailscale
```

Logged per project that declares the machine, after two polls agree, so a flapping peer doesn't fill the log. It wakes the orchestrator only when `active` is above zero, meaning a worker there has an issue in progress. The line explains itself, so the orchestrator's instructions don't change. If QA shows they must, that change ships with a `NeedsJudgment` sniffer.

## 12. Failure catalog

| # | Situation | What Shelbi does | Test |
|---|---|---|---|
| 1 | No CLI, setting off, stopped or logged out | Every surface is exactly as today. One quiet Settings line. | `no_tailscale_changes_nothing` (each surface), `stopped_and_logged_out_read_as_unknown` |
| 2 | Status is stale (daemon dead or hung) | The file is ignored after 3 intervals. | `an_old_snapshot_is_ignored` |
| 3 | Machine just died, Tailscale still says online | Today's failure for a poll or two, then "offline". QA measures the lag. | `unreachable_becomes_offline_when_the_peer_drops` |
| 4 | Peer reads offline but answers (it lost only the control plane) | A live link stays up. Otherwise the 5 minute attempt finds it. Try Now works at once. | `a_live_link_beats_an_offline_peer`, `an_ssh_success_beats_an_older_last_seen` |
| 5 | Peer online, SSH refused | "devbox is online, but Shelbi's connection to it failed: Connection refused." | `online_and_refused_blames_the_connection` |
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
| 20 | Dispatch races the machine going offline | Refused if already known. Otherwise today's launch error, reworded. | `dispatch_to_an_offline_machine_changes_nothing` |
| 21 | Two spellings for one machine | Both get the right status. The picker shows the peer once. | `two_aliases_share_one_peer` |
| 22 | Online, SSH fails, ping direct / relayed / no reply | The matching line from section 9, added after the error. | `ping_text_becomes_a_verdict` |
| 23 | `tailscale ping` output changes | The plain error, with no diagnosis. | `unreadable_ping_adds_nothing` |
| 24 | Installed binary doesn't run | Reported as failed, and the previous one is put back. | `an_install_that_cannot_run_is_rolled_back` |
| 25 | Install from an unreleased hub | Copies the hub's binary, or says there's no release. | `a_dev_hub_copies_itself` |
| 26 | The policy has no SSH rule | Shows the rule to add. After Turn On, the machine turns itself back off in 60 seconds. | `a_refused_sign_in_shows_the_rule`, `turning_on_without_a_rule_undoes_itself` |
| 27 | Approval needed during a dispatch | Refused before anything changes. A running worker is left alone. | `a_dispatch_needing_approval_changes_nothing` |
| 28 | A peer stops offering Tailscale SSH | Back to plain SSH. Settings says it no longer offers it. | `a_peer_that_stops_offering_uses_plain_ssh` |
| 29 | Tailscale stops while SSH is set to use it | Plain SSH arguments, as today. | `unknown_tailscale_uses_todays_arguments` |
| 30 | One host in two projects | One entry, the same behavior in both. | `the_ssh_choice_is_shared_across_projects` |

## 13. Breakdown

Fifteen subtasks on an integration branch, `jlong/tailnet-machines`, in three parts that can each ship alone: **A** status and picker, **B** setup and diagnostics, **C** Tailscale SSH. Sizes are relative.

**Fixtures.** Real `tailscale status --json` output, sanitized: names like `*.tail0000.ts.net`, IPs in `100.64.0.0/24`, and keys, users, endpoints and account names removed. The odd parts stay: the curly apostrophe in a `HostName`, `localhost` as a `HostName`, the zero `LastSeen`, and `Active: true` on an offline peer. Needed: `running` (one offline), `derp_only`, `expired`, `self_offline`, `stopped`, `needs_login`, `mullvad`, `renamed`, `other_tailnet`, `offers_ssh`, `tagged`, `garbage`. Also `tailscale ping` text: direct, DERP, peer relay, no reply. Capture `stopped` and `needs_login` from a throwaway `tailscaled` in a container, not by stopping Tailscale on one of John's machines.

**No test may run the real `tailscale`.** The runner refuses inside a test binary, like the `SHELBI_HOME` guard. Tests inject output, or point `tools.tailscale` at a script in their own home.

### Part A: status and picker

#### tn-probe: find, read and map (M)
- **Scope:** `shelbi-state/src/tailnet.rs` (the snapshot type, read, write, freshness), the `tailscale:` config block and `tools.tailscale`. `shelbi-ssh/src/tailnet.rs` (find the CLI, run it, parse, `ssh -G`, resolver, mapping). The evidence rules as a pure function. The `last_seen` wording. The fixtures.
- **Depends on:** nothing.
- **Tests:** rows 1, 2, 4, 5, 7, 8, 10 to 17 and 21 as unit tests. A table test of section 2's examples with a fake `ssh -G` and resolver. Config round trip.

#### tn-daemon: the poll, relays and reconnecting (L)
- **Scope:** the tailnet thread, the published file, live-link evidence, the two events and their wake rule. In `remote_session.rs`, the fast answer, the 5 minute attempt, and keeping stderr, including the `tailscale:` messages that `LogLevel=ERROR` hides today (section 10). The skipped and immediate forward recheck. Reconnecting on return.
- **Depends on:** `tn-probe`.
- **Tests:** rows 3, 9, 18 and 19 with an injected clock and the `RemoteSsh` test seam. A stored TCP mode survives offline and online. Turning the setting off deletes the file and runs nothing, shown by a script that counts its runs.

#### tn-words: CLI, dispatch and the Machines views (M)
- **Scope:** `Reachability::Offline { last_seen }`, with no wildcard arms, so each client must handle it. `probe_host_reachability` checks the file first, and the prober keeps its 30 second cadence for offline hosts. `workspace list`, `status`, `machine status`, idle counts and the heartbeat. The refusal at the top of `start_workspace_on_task`. The Machines views and Settings status in both clients. `QUERY_PROTOCOL_VERSION` goes to 2, covering this and `tn-picker-model`.
- **Depends on:** `tn-probe`. Works from a fixture file, so it doesn't wait for `tn-daemon`.
- **Tests:** rows 1, 5, 6 and 20. Golden output for each command with and without the file. Dispatch leaves the worktree, the board and the events untouched.

#### tn-switcher: the desktop's machine states (M)
- **Scope:** `MachineError::Offline`, the skipped grace, slower retries and the reconnect cue in `MachineLife` and `machine_registry.rs`. The switcher's "Offline", the machine screens, the New tab's recent rows, the palette lines and the VoiceOver labels.
- **Depends on:** `tn-probe`. Desktop only.
- **Tests:** `MachineLife` units with the injected clock. `a_machine_back_online_reconnects_at_once`, `a_first_connect_that_failed_offline_retries_once`, and `a_live_link_beats_an_offline_peer` in `app_machine_tests.rs`. Visual scenes in Light and Dark, with and without Tailscale.

#### tn-setting: the Tailscale group (M)
- **Scope:** the status toggle and the Shelbi tag in Settings ▸ Workspaces ▸ Machines in both clients, over one shared model, hidden on remote projects. `shelbi tailscale`, with `on`, `off` and `tag`. `config lint`. The global configuration page on the site.
- **Depends on:** `tn-probe`.
- **Tests:** each of the four row states in both clients. A write keeps unknown keys. A failed write puts the toggle back.

#### tn-picker-model: the list and the host to fill (M)
- **Scope:** `shelbi_app::launch::tailnet_peers`: filtering, tag order, `Added`, and the host choice, including reading aliases from SSH config. `ProjectSource::tailnet_peers()`, local and remote.
- **Depends on:** `tn-probe`, and `tn-words` for the protocol bump.
- **Tests:** devbox, mac2 and ohmacky fill the hosts in section 7, and the iPhone isn't offered. No tags, some tagged, and a custom tag. MagicDNS off. `Include`, patterns and the 100 alias cap. An empty list without Tailscale.

#### tn-picker-desktop (M)
- **Scope:** the Tailnet button and menu in Add Machine and the Connect dialog. The New tab's "On your tailnet" group.
- **Depends on:** `tn-picker-model`, `tn-switcher` (both change `launch.rs`).
- **Tests:** pick by mouse and by keyboard. Esc closes only the menu. An edited Name is kept. A scene without Tailscale matches today's.

#### tn-picker-tui (S)
- **Scope:** the Ctrl+T list in the TUI's Add machine form and its Connect dialog.
- **Depends on:** `tn-picker-model`.
- **Tests:** open, move, pick, Esc. Without Tailscale there is no hint and the chord does nothing. Narrow terminals.

### Part B: setup and diagnostics

#### tn-setup-core: finish the installer (M)
- **Scope:** `machine::setup` and `machine_readiness`: check the installed binary runs and put the old one back if not, copy from an unreleased hub, update the managed copy, and the per-OS help text. Plain SSH only, no Tailscale.
- **Depends on:** nothing. Can start on day one.
- **Tests:** rows 24 and 25. Each failure line. A `PATH` install is never touched. macOS without the command line tools. The fake `RemoteExec` covers all of it.

#### tn-setup-ui: one button (M)
- **Scope:** Set Up with the checklist in Add Machine, and Install Shelbi and Update on the machine screen and in the Connect dialog, in both clients.
- **Depends on:** `tn-setup-core`, `tn-picker-desktop`, `tn-picker-tui` (same files).
- **Tests:** nothing installs without a click. Cancel, retry, and a dropped connection. A typed host gets the same flow.

#### tn-ping: is it the network or the machine? (M)
- **Scope:** run and read `tailscale ping`, the rate limit, the added lines, and the Remotes section in `shelbi doctor`.
- **Depends on:** `tn-daemon`, `tn-words`, `tn-switcher`.
- **Tests:** rows 22 and 23. The error isn't delayed. Never runs when off, offline or unknown. Doctor with and without Tailscale.

### Part C: Tailscale SSH

#### tn-ssh-connect: use it where it's offered (M)
- **Scope:** `tailscale-ssh.json` and `tailscale.ssh`, the one function that supplies the arguments, the known-hosts file, the hub and app connections, closing the old connection on a change, reading Tailscale's messages, and the approval check before a dispatch.
- **Depends on:** `tn-daemon`.
- **Tests:** rows 27 to 30. Exact arguments for each mode, with today's arguments unchanged when it's off. A wrong host key is refused. Agent forwarding survives.

#### tn-ssh-enable: turn it on for a machine (M)
- **Scope:** the remote script with its undo, operator and sudo, the macOS and NAS refusals, turning it off again, and the suggested rule.
- **Depends on:** `tn-ssh-connect`.
- **Tests:** row 26. A fake `tailscale` script on a fake remote covers success, refusal, no confirmation within 60 seconds, sudo, and the Tailscale app. The four rule shapes.

#### tn-ssh-ui: settings and consent (M)
- **Scope:** the global switch, the per-machine list and the consent dialog in both clients, the rule with Copy, Open Link for approvals, and `shelbi tailscale ssh`.
- **Depends on:** `tn-ssh-enable`, `tn-setting`.
- **Tests:** nothing runs without consent. Each row state in both clients. The CLI asks before turning it on, and needs `--yes` without a terminal.

### Finish

#### tn-qa: end to end and docs (L)
- **Scope:** the whole catalog on real machines. Sleep ohmacky and time how long until Tailscale and then Shelbi notice, wake it and time the reconnect. Stop sshd on a test machine. Check that a stopped macOS Tailscale app isn't launched by our poll. Set up a clean Linux box and a clean Mac. **Turn Tailscale SSH on and test its undo on a throwaway machine or container first, not on ohmacky.** A pass on a computer with no Tailscale. Update `Engineering/architecture.md`, `desktop/docs/parity.md`, a status doc, and the site's remote sessions and configuration pages.
- **Depends on:** everything above. Run it per part if the parts ship separately.

### Order

| Wave | Can run in parallel | Waits for |
|---|---|---|
| 1 | `tn-probe`, `tn-setup-core` | nothing |
| 2 | `tn-daemon`, `tn-words`, `tn-switcher`, `tn-setting` | `tn-probe` |
| 3 | `tn-picker-model`, `tn-ping`, `tn-ssh-connect` | `tn-words`; `tn-daemon`, `tn-words` and `tn-switcher`; `tn-daemon` |
| 4 | `tn-picker-desktop`, `tn-picker-tui`, `tn-ssh-enable` | `tn-picker-model`; `tn-ssh-connect` |
| 5 | `tn-setup-ui`, `tn-ssh-ui` | both pickers and `tn-setup-core`; `tn-ssh-enable` and `tn-setting` |
| 6 | `tn-qa` | everything |

- **Overlaps:** `tn-words` and `tn-setting` both touch the two Workspaces pages (the status cell, and a new group), so expect a small rebase. `tn-ping` and `tn-ssh-connect` both read SSH's error output: `tn-daemon` lands that helper first. `tn-setup-ui` and `tn-ssh-ui` both change the machine screen.
- **By area:** CLI and hub are `tn-probe`, `tn-daemon`, `tn-setup-core`, `tn-ssh-connect` and `tn-ssh-enable`. Desktop only: `tn-switcher` and `tn-picker-desktop`. TUI only: `tn-picker-tui`. The rest touch both clients.
- **Useful early:** `tn-probe`, `tn-daemon` and `tn-words` deliver offline status in the CLI, the TUI and dispatch without any of the picker.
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

1. **Where do the Tailscale settings go?** You said Settings ▸ Machines, but machines are a section of Settings ▸ Workspaces, which is a per-project page, and these cover the whole computer. *Recommended: a Tailscale group under the Machines table there, with "These settings apply to every project on this Mac". The alternative is General.*
2. **Is red right for an offline machine?** *Recommended: yes, red plus the word "Offline". The dot says whether you can use the machine, and the word says why.*
3. **May the switcher's rows show a word?** Figma has only a dot and a name. *Recommended: yes, a muted "Offline" on the right, and nothing for any other state.*
4. **Should Shelbi connect by itself when a machine you're waiting for comes back?** *Recommended: yes, one attempt, and only while a window is on that machine's screen.*
5. **Which name should the picker fill for a machine with no alias?** *Recommended: the short name (`mac2`) when it resolves, since that's what your projects already use. The full MagicDNS name otherwise.*
6. **Should the New tab list tailnet machines you've never connected to?** *Recommended: yes, at most 5, under "On your tailnet". If it feels noisy, keep it to the Connect dialog.*
7. **Should a machine going offline wake the orchestrator?** *Recommended: only when a worker there has an issue in progress.*
8. **Should dispatch to an offline machine be refused, with no override?** *Recommended: yes. If Tailscale is wrong, the 5 minute attempt or Try Now clears it, and turning the setting off always works.*
9. **Does the CLI need its own picker?** There's no `shelbi machine add` to pick for. *Recommended: no. The CLI gets the status words and `shelbi tailscale` for the settings.*
10. **Should Shelbi mention it when Tailscale is installed but stopped and a `100.x` machine can't be reached?** It would help, but your rule says a stopped Tailscale shows nothing. *Recommended: keep the rule, and let the Settings line be the only mention.*
11. **May Shelbi run `tailscale set --ssh` on a remote?** This is the one change it would make to Tailscale. *Recommended: yes, with the consent dialog for each machine and the 60 second undo. The undo is the main reason: a person following instructions by hand can lock themselves out. The alternative is to only show the command, which is simpler and drops most of `tn-ssh-enable`.*
12. **Is Tailscale SSH worth building now?** On your machines it would change only ohmacky. *Recommended: ship A and B first, then decide on C. One piece is worth doing anyway, in `tn-daemon`: showing Tailscale's refusal messages, which are hidden today.*
13. **Should we publish a Linux ARM build?** Setup stops on ARM Linux without one. *Recommended: yes, as its own small release task.*
14. **Is `tag:shelbi` the right default tag?** *Recommended: yes. You can set yours to `tag:thirty-two-pixels` today and skip changing the tailnet policy.*
15. **Should Shelbi update its own copy on a remote by itself after you upgrade?** *Recommended: no, one click. Agents may be running there.*
16. **Should setup clone the project too?** "Pick it and done" stops short of that when adding a machine to a project. *Recommended: not in this plan. Say where to clone it, and follow up.*
