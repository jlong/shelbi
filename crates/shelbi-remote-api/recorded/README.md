# Recorded remote API answers

What a hub answered on the remote API, one folder per release, so later clients
are tested against every hub still out there.

- `current/` is this build. `shelbi-orchestrator`'s `remote_api_recorded` test
  fails when it is out of date; record it again with
  `SHELBI_RECORD_REMOTE=1 cargo test -p shelbi-orchestrator --test remote_api_recorded`.
- `<version>/` is a release's copy, made on its version bump by
  `scripts/release/record-remote-api.sh`. Once that version is tagged, its
  folder never changes: a diff there means an old client would read this build
  differently. `scripts/release/check-version.sh` refuses a tag without one.
- `shelbi-client-core`'s `remote_recorded` test reads every folder's answers
  with the current client: the welcome must agree, each reply must read, each
  error must say why.
- `shelbi-orchestrator`'s `remote_api_recorded` test sends every folder's
  requests to the current hub: each must read as the method it was and be
  answered, not refused as unknown or unreadable. Once the app is in a store,
  an older phone talks to newer hubs.
- Reading isn't enough, since every field has a default: each message is
  decoded by the current build and encoded again, and must still hold every
  value it was recorded with (`shelbi_remote_api::replay::lost`). A renamed
  field fails; an added one passes.

Each hub message is one file of JSON: `welcome.json` (and
`welcome.unsettled.json`, a hub whose settings don't read),
`reply.<method>.json`, `error.<case>.json`, `features.json` (the list sent
again), `changed.json` and `refused.json`. Each client message is one too:
`hello.json` and `request.<method>.json`.
