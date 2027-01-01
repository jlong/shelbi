# Recorded remote window answers

What a Shelbi answers a desktop window open on another machine, one folder per
release, so a later window is tested against every Shelbi still out there.

- `current/` is this build. `shelbi-orchestrator`'s `remote_window_recorded`
  test fails when its shape is out of date; record it again with
  `SHELBI_RECORD_REMOTE=1 cargo test -p shelbi-orchestrator --test remote_window_recorded`.
- `<version>/` is a release's copy, made on its version bump by
  `scripts/release/record-remote-api.sh`. Once that version is tagged, its
  folder never changes. `scripts/release/check-version.sh` refuses a tag without
  one.
- `0.18.0/` was recorded from the v0.18.0 source with this same recorder (it has
  no jobs, which came later). That release lists no features, so its projects
  open in the terminal view; its answers still have to read.

`listing.json` is what `shelbi remote list --json` prints, which decides how a
project opens. Each `query.<name>.json` is a question a window asks and the
answer. The test reads every folder's answers with today's window (each must hold
every value it was recorded with, `shelbi_remote_api::replay::lost`, and the
settings files must build with today's loader), and asks today's Shelbi every
folder's questions.

Times and the fixture's folder are replaced, and a file's bytes cut short.
