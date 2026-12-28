# Shelbi automatic updates

## Goal

Shelbi checks for updates once a day and when it restarts. Desktop and TUI share one update coordinator, one notification state, and one upgrade transaction for the installed Shelbi components on a machine. Package installs check their package source. Source builds check GitHub for new commits. After a successful local upgrade, Shelbi offers to upgrade remote machines.

## Starting point

- Desktop has a background GitHub release check in desktop/src/platform/update.rs with a 24-hour cache. Its notice shows a package-manager command. It does not install anything or check that the package has been published.
- Homebrew ships the shelbi formula for CLI, TUI, and hub, and the shelbi-desktop cask. APT ships the Linux CLI/TUI package. The AUR ships shelbi-bin and shelbi-desktop-bin. Verify current ownership and installed components before constructing a plan. Desktop and the hub currently expect compatible, normally matching, versions.
- The existing reload and relaunch code can preserve conversations and reattach clients. Its daemon restart is hub-wide. Audit which pieces can be reused in an installation-wide transaction instead of calling a project-scoped reload for every project.
- Machine setup can install a matching managed CLI beside an existing remote binary, verifies the artifact before replacing the managed copy, and already knows remote OS and architecture. Remote rollout should build on that path.

## Modes and controls

| Setting | Behavior |
| --- | --- |
| Notify, proposed default | Check automatically and show Upgrade now and Later when an installable update is available. |
| Automatically update when idle | Show the available update and apply it when the hub verifies that all agents and jobs are idle. |
| Off | Disable scheduled checks and notifications. Keep Check for updates available on demand. |

Store the setting per local installation or hub, with the same value in Desktop and TUI. Show the detected source, installed components, current version or commit, last check, and any pending upgrade in Settings. Give the TUI equivalent keyboard actions. Send one logical notice per candidate across both clients, even when several windows or clients are attached.

    Shelbi 0.19.0 is available
    Updates Desktop, TUI and the hub.
    [ Upgrade now ] [ Later ]

Upgrade now starts when eligible. If work is active, show what is blocking and offer to apply when it becomes idle. Later dismisses the notice and postpones automatic application of that candidate until the next daily check, even if the client restarts. A newer candidate can be offered immediately. Keep any deferred update visible in Settings.

## Checks and install sources

The hub owns a single off-UI-thread scheduler. Request a fresh check when Shelbi starts or restarts and every 24 hours while it runs, including after wake if a check was missed. Coalesce simultaneous Desktop, TUI, and daemon startup requests and debounce immediate crash-loop restarts. A normal one-shot CLI invocation should not trigger a check. Persist the latest successful observation separately from errors and retry with backoff. A failed or stale check cannot authorize an unattended install. Revalidate the effective candidate at apply time.

Detect the selected Shelbi binaries and app bundle, then verify ownership using the package manager's installed records or build provenance. Record package IDs, source or tap, installed versions, and release channel. When an executable is shadowed on PATH or components come from incompatible sources, show the mismatch and require a deliberate repair. Provide a source override for ambiguous installations.

| Source | Check | Apply |
| --- | --- | --- |
| Homebrew | Refresh source metadata as needed and query the installed Shelbi formula and cask for available versions. A GitHub tag alone is not an offer. | Upgrade the installed Shelbi components in one coordinated operation. Wait for a compatible formula and cask pair if their publication is staggered. Formula-only installs stay formula-only. |
| APT | Use candidates from the installed package's configured source and respect holds and pinning. Distinguish fresh metadata from stale lists. | Use APT's supported transaction and permission model. If credentials, approval, or system configuration are needed, surface that through the interactive flow. |
| Arch / AUR | Resolve the installed package pair through pacman and the configured AUR helper, when available. | Use a supported Arch upgrade flow with confirmation if wider system changes are required. Do not initiate a partial upgrade or an unattended system-wide upgrade. |
| Source build | Embed GitHub repository, ref, full build commit, and dirty-build provenance. Compare the installed commit against its configured GitHub upstream. Show newer commits and a comparison link for a true forward update. Distinguish divergence, missing provenance, and unsupported remotes. | Start with notification and rebuild instructions. Keep automatic source rebuilding out of the first release. Never change the current source checkout or overwrite local edits during a check. |
| Other verified package managers | Add adapters with the same detect, check, plan, apply, and verify contract as support is added. | Use the owning manager. Provide a manual path if the manager cannot run a safe unattended transaction. |

References: [Homebrew commands](https://docs.brew.sh/Manpage#outdated-options-formulacask-), [Debian APT commands](https://manpages.debian.org/trixie/apt/apt-get.8.en.html), [Arch system maintenance](https://wiki.archlinux.org/title/partial_upgrade), [GitHub commit comparisons](https://docs.github.com/en/pull-requests/how-tos/commit-changes/comparing-commits).

## Safe application and recovery

1. Prepare the candidate and identify all affected installed components. Only pass the intended packages and necessary dependencies to the owning manager. Preserve package verification, trust, holds, and pinning. Record the old versions, target versions, and transaction stage.
2. The hub owns the idle decision across all open projects. Treat active or awaiting-input agents, active reviews or workflow transitions, and running jobs or watches as blockers. Include remote sessions and jobs that the hub knows about. An unreachable machine with unresolved activity is unknown and blocks unattended application. A resting orchestrator prompt is idle. Show blockers in both clients.
3. Acquire a shared maintenance lock that gates new dispatches, session launches, job starts, and workflow transitions. Recheck activity while holding the gate, after any preparation. If something started in the meantime, defer. Existing work keeps its place.
4. Hand off to a supervised updater process that can complete while the Desktop, TUI, and hub are being restarted. Use the existing handoff and restore logic to preserve windows, projects, and conversations. Verify the binaries on disk and the restarted hub's build and protocol before reconnecting or relaunching clients. Record success only after the expected components are healthy.
5. If package installation partially succeeds, the updater is interrupted, or the restart fails, persist a resumable recovery state and retain logs. Report the exact mismatched components and supported repair steps. Use the package manager's recovery mechanisms. Only offer rollback where the adapter supports and verifies it. Make retry idempotent and preserve access to existing session state.

## Remote machines

After the local install and hub restart have been verified, present an Upgrade remote machines action in both clients. Group physical hosts that are shared across projects. Show each machine's current and target version, reachability, managed or package-owned status, and any work blocking a restart. Let the user choose hosts and retry individually.

Use machine setup for Shelbi-managed remote binaries and the owning package manager where the user elects to upgrade a package-owned install. Respect active remote work, defer busy or unreachable hosts, and verify the binary and protocol before marking a host upgraded. Resume or reconnect affected clients and workers through the supported existing path. A remote failure remains local to that host and does not undo the local upgrade.

## Implementation sequence

1. Build the shared coordinator, persisted state, scheduling and install-source detection. Migrate the desktop GitHub release alert to the shared state. Ship notify-only with Homebrew detection and a source-build GitHub comparison.
2. Add Desktop and TUI settings, actionable notifications, the Homebrew transaction, idle gate, and recovery. Exercise CLI-only and Desktop-plus-CLI installations.
3. Add APT and Arch/AUR adapters, with a foreground or manual path when privilege or broader package changes require it. Test delayed publication and mixed ownership.
4. Add the post-upgrade remote flow on top of machine setup and compatibility checks.

## Validate before release

- A fake clock and package fixtures cover startup, daily checks, sleep or wake, simultaneous launch, offline or stale results, Later across restart, and no duplicate transaction.
- An isolated hub verifies busy agents and jobs across projects, waiting agents, a start-versus-upgrade race, and state restoration. Tests use their own state, locks, and sockets. macOS package tests run locally.
- Exercise a missing cask or formula counterpart, a held or pinned package, permission and lock failures, partial installation, interrupted restart, and a newer external package-manager upgrade racing the Shelbi updater.
- Exercise source builds that are behind, equal, ahead, diverged, dirty, or missing build provenance. Confirm ordinary source checks leave the checkout untouched.
- In a sandbox, upgrade Desktop and TUI together and verify their shared hub. Offer remote upgrades only after that local success, with busy, unreachable, unsupported, and compatible hosts all represented.
