# Shelbi Remote API

How a phone (and later a remote window) reads and acts on a hub. Built in rm-api; the plan is Plans/shelbi-remote.md.

## Where it lives

- `shelbi-remote-api`: the messages, types only (sans-IO).
- `shelbi-client-core::remote`: the blocking client a phone runs (`RemoteClient`).
- `shelbi-client`'s relay: the `remote` service (`RelayService::Remote { project }`).
- `shelbi-orchestrator::remote_api`: the hub's end (`serve`, the `Gate`, the local backend, the policy file).

## The contract

- One protocol number, for the first message and the framing only (`PROTOCOLS`). The two sides pick the highest they share. With none shared, the hub answers `refused` naming the side to update (the older one).
- Features are the contract. Each call names one feature; the client declares what it knows in its hello, and the hub answers with every feature it knows, each available or missing with a reason: `unsupported` (this Shelbi doesn't know it), `turned_off` (turned off on this hub) or `not_allowed` (not for this device).
- The Shelbi version travels both ways but only to show and explain, never to decide what works.
- Within a feature, only add. Unknown fields, kinds, methods and features are ignored. A change that can't be additive is a new feature name. `plugin.<name>.<feature>` is reserved for plugins.
- A feature isn't a permission: the hub checks every request (`Gate`). It refuses an unlisted or missing feature, a feature the client didn't declare, and, on a connection opened for one project, another project or a machine-wide call. Quitting Shelbi or detaching clients aren't methods at all.
- The hub resends its list (`features`) when the policy changes; the client follows it.
- Change notes (`changed`, with topics) come only to a client that declared `changes.notify`, and only for its project on a scoped connection. The client reads again.

## Writes

Every write except `add` names the state it expects (`IssueRevision`: status plus updated_at, the daemon's expected-state gate). A stale write is refused with kind `stale`, both revisions, and a sentence like "web-12 moved to review since you last looked (you saw it in in-progress). Nothing was changed: refresh and try again." Zen names `was_on`.

## Policy

`<shelbi home>/remote.yaml`, re-read every 5s:

```yaml
turned_off: [review.diff]
devices:
  phone:
    not_allowed: [review.accept]
```

The device is the relay's hidden `--device <name>` argument, to be set by pairing's authorized_keys line (rm-pairing), never by the client's own hello.

## Older hubs

A relay without the `remote` service answers `unknown relay service` (or is a v1 relay). The client turns both into `HubTooOld { needs: FIRST_SHELBI_VERSION }`: "Shelbi on devbox needs 0.19.0 or later for this. Update Shelbi on devbox."

## Recorded answers

`crates/shelbi-remote-api/recorded/current/` holds what this build's hub answers (a test fails when it is out of date; `SHELBI_RECORD_REMOTE=1` rewrites it). Each release copies it to `recorded/<version>/` (`scripts/release/record-remote-api.sh`; `check-version.sh` refuses a tag without it), and `shelbi-client-core`'s `remote_recorded` test replays every folder against the current client.

## Needs you

The desktop's notification rules moved to `shelbi_app::notify`; `needs_you()` gives the same items the desktop notifies about, and the remote API's `needs_you` call uses it.
