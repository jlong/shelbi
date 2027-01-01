# Release Runbook

This is the operational runbook for publishing a Shelbi release. Shelbi is a
single-maintainer project; there is no release rota, maintainer channel, or
separate signing-key owner. The maintainer performs the steps below.

Shelbi releases are **tag-driven and published by CI**. Pushing a tag that
matches `vMAJOR.MINOR.PATCH` to `jlong/shelbi` runs
[`.github/workflows/release.yml`](../.github/workflows/release.yml), which builds,
verifies, and publishes every artifact. **You do not run `goreleaser release
--clean` by hand** — GoReleaser only runs locally for snapshot dry runs
(`--snapshot`). The tag version must equal the Cargo workspace version for the
`shelbi` binary; `scripts/release/check-version.sh` enforces this in CI and you
can run it locally. `desktop/Cargo.toml` and `sim/Cargo.toml` are workspaces of
their own, so each carries the version as a literal that the script checks too.

The latest release is `v0.18.0` (2026-12-27). Read the current version from
`Cargo.toml` and use it wherever a version appears below:

```bash
VERSION="$(cargo metadata --no-deps --format-version 1 \
  | jq -r '.packages[] | select(.name == "shelbi") | .version')"
echo "$VERSION"   # e.g. 0.9.0
```

## The release pipeline

A tag push runs these jobs in `release.yml`:

1. **`validate`** — checks out the repo, validates the tag against the Cargo
   version (`scripts/release/check-version.sh`), captures release metadata, builds
   the tests, runs them with `scripts/ci/test-with-limit.sh cargo test
   --workspace` (a limit per attempt and one retry, as `app-ci.yml` does), and
   runs `goreleaser check`.
2. **`smoke`**: natively builds and runs `shelbi --version` for
   `x86_64-unknown-linux-gnu` and, on GitHub's native ARM runner
   (`ubuntu-24.04-arm`), `aarch64-unknown-linux-gnu`. (macOS runners queue too
   long to gate releases;
   the shipped darwin binaries are cross-compiled in the build job and the
   maintainer verifies them on real hardware.)
3. **`build`**: on `macos-15` (darwin targets need a real macOS SDK; Linux
   cross-compiles from macOS via `cargo-zigbuild`). It runs `goreleaser release
   --clean --skip=publish`, verifies `checksums.txt` (with the Linux ARM archive
   in it) and both `.deb`s exist, runs
   `scripts/release/verify-system-plugin-packages.sh` and
   `scripts/release/check-shelbi-sim.sh` (see [`shelbi-sim`](#shelbi-sim)), and
   keeps the archives, `.deb`s, checksums and changelog as a workflow artifact.
   It publishes nothing.
4. **`check-artifacts`**: on `ubuntu-24.04-arm`, takes that artifact and starts
   the ARM Linux program in it (`scripts/release/check-linux-arm.sh`): the
   archive and `.deb` match `checksums.txt`, both carry the same program, and
   `shelbi --version` reports the release's version. Then it prints the files and
   notes `release` would publish.
5. **`release`**: runs in the **`release`** environment, only once
   `check-artifacts` has passed. It takes the same artifact (nothing is built
   again), attests the files with `actions/attest@v4` over `checksums.txt`, and
   creates the GitHub release with
   `scripts/release/publish-github-release.sh`. The notes are `release.header`
   from `.goreleaser.yaml`, then GoReleaser's changelog; the rest of the
   `release:` block there has no effect in CI.
6. **`homebrew-pr`** and **`apt-publish`** — run in the
   **`release-downstream`** environment, each gated on a repository variable (see
   [Downstream publication](#downstream-publication)).
7. **`apt-verify-install`** — waits for the hosted APT repository to settle,
   then installs Shelbi from it and asserts the binary and the three
   system-plugin files are present. Because `apt.shelbi.dev` is served by Vercel,
   the edge can briefly serve a new `InRelease` alongside a stale `Packages.gz`
   (or the reverse) while a deploy propagates, which apt reports as `File has
   unexpected size (...). Mirror sync in progress?`. The job first runs
   `scripts/release/wait-for-apt-consistency.sh`, which polls (up to ~5 minutes)
   until the signed `InRelease` and the index files it references agree before
   running `apt-get update`. A mismatch that clears within the window no longer
   fails the release; one that persists past the deadline still fails the job
   and logs the observed vs. expected sizes. Within the same deadline it also
   waits for the release itself (`--expect-version`): the edge can keep serving
   the previous release's `InRelease` and `Packages`, which agree with each
   other, so the script polls until `Packages` lists `Version: <tag without v>`.
   A release that never appears fails the job with the expected version and
   the newest one `Packages` lists. After installing, the job asserts that
   `shelbi --version` reports the release's version.
8. **`desktop-release`**: after `release`, on `macos-15` in the **`release`**
   environment: runs `desktop/scripts/bundle.sh` to build `Shelbi.app`, sign it
   with the Developer ID certificate (imported into a temporary keychain),
   notarize and staple it, then zip it as `Shelbi-<version>-arm64.zip` plus a
   `.sha256`. The zip is always kept as a workflow artifact, and attached to the
   GitHub release only when notarized. Without the five signing secrets (see
   [Secrets](#secrets)) it builds an unsigned app with a warning annotation and
   stays green; with them, anything short of notarized fails the job.
   `macos-15`, like the darwin jobs, because the app's floor is macOS 15 and the
   script runs the bundled binary as a smoke check.
   The app also depends on this release's CLI assets: when a Mac has no
   `shelbi` (the zip without the cask), its first launch downloads
   `shelbi_Darwin_arm64.tar.gz` and `checksums.txt` from the release tagged
   with **its own version** and installs them under `~/bin` and
   `~/share/shelbi/plugins` (`desktop/src/platform/install.rs`). Renaming the
   archive, its checksum file, either program in it, or the plugin's path inside
   it breaks that install.
9. **`homebrew-pr`** also writes `Casks/shelbi-desktop.rb`
   (`scripts/release/update-homebrew-cask.rb`) into the same tap PR when
   `desktop-release` notarized the app; a failed or unsigned desktop build never
   holds back the formula.
10. **`desktop-verify-install`**: on a clean `macos-15` runner after the tap PR
    merges (notarized builds only): taps, installs the `shelbi` formula and the
    `shelbi-desktop` cask (both named, for Homebrew's tap trust), checks
    Gatekeeper accepts the app, and launches it through LaunchServices with
    `open -W ... --args --print-version`, asserting the app's version and that
    it found a matching `shelbi`.
11. **`desktop-linux-release`**: after `release`, on `ubuntu-24.04` (gpui's
    Linux backend can't be cross-built from the macOS goreleaser job): runs
    `desktop/scripts/linux-archive.sh` to build
    `shelbi-desktop_Linux_x86_64.tar.gz` (the app binary, its desktop entry and
    hicolor icons) plus a `.sha256`, keeps both as a workflow artifact, and
    attaches them to the GitHub release.
12. **`aur-publish`**: after both, in an `archlinux:base-devel` container in
    the **`release-downstream`** environment: renders the `shelbi-bin` and
    `shelbi-desktop-bin` packages (`packaging/aur/`,
    `scripts/release/render-aur-package.sh`) from the release's
    `checksums.txt` and the desktop archive's `.sha256`, builds them with
    `makepkg`, installs both with `pacman -U`, and checks the CLI, the
    plugins, the desktop entry, the icons and `shelbi-desktop
    --print-version` (the app finds `/usr/bin/shelbi` at its own version).
    Then it pushes each `PKGBUILD` and `.SRCINFO` to the AUR, `shelbi-bin`
    first, when `AUR_SSH_PRIVATE_KEY` is set (otherwise a warning). It runs
    only when the Linux archive was built: the app pins `shelbi-bin` to its own
    version, so publishing the CLI alone would block `yay -Syu` for app users.
13. **`downstream-publication`** — always runs after the above and records the
    downstream result in the job log.

The jobs on macOS (`build`, `desktop-release`, `desktop-verify-install`, and the
tap's `test`) depend on GitHub having a free macOS runner. See
[No free macOS runner](#no-free-macos-runner) for what happens when it has none.

The `workflow_dispatch` path (a manual run with a synthetic `ref_name` such as
`v0.9.0`) is the **dry-run path**. It runs `validate`, `smoke`, `build` (as a
snapshot, `goreleaser release --snapshot --clean`) and `check-artifacts`, which
starts the snapshot's ARM Linux program and prints the files that would be
published. Then come `desktop-release`, which bundles the app (signed and
notarized when the secrets are present) and reports what it would attach without
touching any release, and `desktop-linux-release`, which builds the Linux archive
and keeps it as a workflow artifact.

A dry run does not cover:

- `release` (the attestation and creating the GitHub release), or anything
  downstream of it: Homebrew, APT, the AUR and their install checks.
- The changelog part of the release notes, which a snapshot doesn't have.
- The files of the later tag run, which builds again from the same commit.
  `check-artifacts` starts that build's ARM program too, before it is published.
- Starting the Intel macOS programs (`build` starts the Apple silicon ones), or
  the x86_64 Linux one that ships (`smoke` starts a native build of it).
- ARM Linux with a glibc older than the runner's (Ubuntu 24.04, glibc 2.39).

## Permissions and environments

The workflow defaults to `contents: read`. Only the `release` job holds
`contents: write`, `id-token: write`, `attestations: write`, and
`artifact-metadata: write`. `desktop-release` holds `contents: write` too, to
attach the notarized zip to the release.

Two GitHub Actions environments scope the publishing jobs and hold their
secrets and variables. Both exist in repository settings:

- **`release`** — the GitHub Release publish job and `desktop-release` (which
  reads the desktop signing secrets).
- **`release-downstream`** — the Homebrew tap PR, APT publish, and
  downstream-publication jobs.

Neither environment has a protection rule today, so CI runs these jobs without
pausing for a manual gate. If you want a manual gate, add a required-reviewer
rule to either environment in repository settings (Settings → Environments);
the run will then wait for your approval before that job starts.

## Secrets

No long-lived secret is required for GitHub Release creation or artifact
attestation. The `release` job uses the repository `GITHUB_TOKEN` plus
OIDC-backed GitHub artifact attestations. No cosign/Sigstore signing is
configured.

Downstream publication (already provisioned) needs:

- `TAP_GITHUB_TOKEN` — fine-scoped token or GitHub App token that can write to
  and merge PRs on the Homebrew tap (`contents: write` + `pull-requests: write`
  on the tap).
- `APT_REPO_TOKEN` — fine-scoped token or GitHub App token that can write to the
  APT hosting repository.
- `APT_GPG_PRIVATE_KEY` — ASCII-armored private key for signing APT metadata.
- `APT_GPG_PASSPHRASE` — passphrase for the APT private key.
- `AUR_SSH_PRIVATE_KEY` — the private half of an SSH key registered on the AUR
  account that maintains `shelbi-bin` and `shelbi-desktop-bin` (My Account ▸
  SSH Public Key on aur.archlinux.org). Without it `aur-publish` still builds
  and checks both packages but pushes neither, with a warning. The first push
  creates each package on the AUR.

The desktop app's signing and notarization (`desktop-release`) needs these five,
on the `release` environment or the repository. The names are fixed; until all
five exist the job builds an unsigned app and skips the cask:

- `MACOS_CERTIFICATE_P12`: the `Developer ID Application: 32pixels, LLC
  (6L5M94R7K7)` certificate and its private key, exported from Keychain Access
  as a `.p12`, base64-encoded (`base64 -i cert.p12 | pbcopy`).
- `MACOS_CERTIFICATE_PASSWORD`: the password set on that `.p12` export.
- `NOTARY_KEY_P8`: an App Store Connect API key (`AuthKey_<id>.p8`),
  base64-encoded. It must be a **Team** key with the **Developer** role
  (Individual keys can't reach the notary API).
- `NOTARY_KEY_ID`: that key's ID (the `<id>` in its file name).
- `NOTARY_ISSUER_ID`: the team's Issuer ID (a UUID on the App Store Connect
  keys page; not the Team ID).

The APT signing fingerprint is **derived** in CI from the imported key by
`scripts/release/export-apt-public-key.sh`; it is not a stored secret. Keep the
APT signing key separate from the Git tag-signing key. Rotate publishing tokens
and the APT key immediately after any suspected exposure or a failed release that
may have printed a secret to logs.

## Local dry run

Before cutting a release, reproduce the CI validation path locally. GoReleaser
snapshot builds need `zig` and `cargo-zigbuild` on your `PATH` for the
cross-compiled targets:

```bash
(cd sim && rustup target add aarch64-apple-darwin x86_64-apple-darwin)   # once
cargo test --workspace
cargo build --release --bin shelbi
./target/release/shelbi --version
RELEASE_TAG="v$VERSION" scripts/release/check-version.sh
goreleaser check
goreleaser release --snapshot --clean
```

Use a zig newer than 0.17.0, as CI does (it takes the latest development build).
0.17.0 links a framework once for each crate that asks for it, and macOS then
refuses to start the program: `duplicate linked dylib`.

You can also trigger the `release` workflow manually (`workflow_dispatch`) with a
synthetic `ref_name` such as `v$VERSION` to run the same validation and snapshot
build in CI without publishing.

Expected snapshot output under `dist/`:

- `shelbi_Darwin_arm64.tar.gz`
- `shelbi_Darwin_x86_64.tar.gz`
- `shelbi_Linux_x86_64.tar.gz`
- `shelbi_Linux_arm64.tar.gz`
- `shelbi_${VERSION}_amd64.deb`
- `shelbi_${VERSION}_arm64.deb`
- `checksums.txt`

`shelbi machine setup` builds the archive name from the remote's `uname`
(`Platform::artifact` in `crates/shelbi-orchestrator/src/machine.rs`), so
renaming an archive breaks remote installs. The APT repository serves only the
`amd64` package; the `arm64` one is a download from the release.

Each archive and `.deb` carries the system-plugin bundle; CI asserts this with
`scripts/release/verify-system-plugin-packages.sh dist`, which you can run
locally too.

### `shelbi-sim`

The two Darwin archives also carry `shelbi-sim`, the program that runs
simulators, beside `shelbi`. `shelbi` looks for it in its own folder, so whatever
installs one installs the other: the Homebrew formula, `scripts/install.sh`, the
desktop app's CLI install, and `shelbi machine setup` for another Mac.

- It is built from `sim/`, its own Cargo workspace with its own pinned toolchain
  (`sim/rust-toolchain.toml`), as a second build in `.goreleaser.yaml`. Its
  signature is the one the linker makes, as `shelbi`'s is.
- The Linux archives, the `.deb`s and the AUR package leave it out, and
  `install.sh` skips it on Linux and Windows: simulators need a Mac, and
  `shelbi sim` says so there.
- The licenses of what it is built from, the protocol files of idb and the Android
  emulator included, are inside the program: `shelbi-sim licenses` prints them.
  The build generates them, so there is no file to keep up to date.

`scripts/release/check-shelbi-sim.sh dist "$VERSION"` checks all of this. On a
Mac it also starts the programs built for it.

An upgrade replaces both files. A simulator that is running keeps the program it
was started from until it stops, and the new `shelbi` can still use it (either
side of `shelbi_proto::sim` may be the newer one).

## Local artifact verification

Verify archive contents and checksums from a snapshot build:

```bash
shasum -a 256 -c dist/checksums.txt
tar -tzf dist/shelbi_Linux_x86_64.tar.gz | grep '^shelbi$'
tar -xzf dist/shelbi_Linux_x86_64.tar.gz -C /tmp
/tmp/shelbi --version
rm /tmp/shelbi
```

That runs the x86_64 binary, so it needs an x86_64 Linux machine. For
`shelbi_Linux_arm64.tar.gz`, use an ARM Linux machine, or Docker on an Apple
silicon Mac:

```bash
docker run --rm --platform linux/arm64 -v "$PWD/dist:/dist:ro" debian:bullseye \
  bash -euxc 'tar -xzf /dist/shelbi_Linux_arm64.tar.gz -C /tmp && /tmp/shelbi --version'
```

Verify the Debian package:

```bash
DEB=$(find dist -name 'shelbi_*_amd64.deb' | head -n 1)
dpkg-deb --info "$DEB"
dpkg-deb --contents "$DEB"
dpkg-deb --field "$DEB" Package | grep '^shelbi$'
dpkg-deb --field "$DEB" Version | grep "^$VERSION"
dpkg-deb --field "$DEB" Architecture | grep '^amd64$'
```

Install and run the package in a clean Debian container:

```bash
docker run --rm -v "$PWD/dist:/dist:ro" debian:bookworm bash -euxo pipefail -c '
  apt-get update
  apt-get install -y /dist/shelbi_*_amd64.deb
  shelbi --version
  command -v shelbi
  test -f /usr/share/shelbi/plugins/update-shelbi-configuration/.claude-plugin/plugin.json
  test -f /usr/share/shelbi/plugins/shelbi-awareness/.claude-plugin/plugin.json
  test -f /usr/share/shelbi/plugins/shelbi-docs/skills/shelbi-docs/SKILL.md
'
```

## Cutting a release

`main` is protected by a PR-only ruleset, so the version bump lands through a
squash-merged pull request, not a direct push.

1. Curate the changelog. `site/content/docs/changelog.mdx` is hand-maintained and
   updates nowhere else: add or finish this version's entry (a feature-level,
   newest-first note dated to when the work landed on `main`, folding internal
   refactors into the capability they enabled).
2. On a branch, bump the Cargo workspace version to the new `VERSION` and include
   the changelog entry. Then keep what this release answers other machines with
   `scripts/release/record-remote-api.sh`, and commit the two folders it makes:
   `crates/shelbi-remote-api/recorded/<VERSION>/` (phones) and
   `crates/shelbi-app/recorded/window/<VERSION>/` (remote windows). Later
   clients are tested against them, and `check-version.sh` refuses a tag without
   them. Open a PR and squash-merge it into `main`.
3. Sync `main` and confirm the version:

   ```bash
   git fetch origin main --tags
   git checkout main
   git pull --ff-only origin main
   git status --short   # must print nothing
   VERSION="$(cargo metadata --no-deps --format-version 1 \
     | jq -r '.packages[] | select(.name == "shelbi") | .version')"
   ```

4. Run the [local dry run](#local-dry-run) and
   [artifact verification](#local-artifact-verification).
5. On a Mac, with the screen unlocked and nothing else running, run the
   performance check: `scripts/perf/check.sh` (about 30 minutes; see
   `scripts/perf/README.md`). Release only on `PASS` (exit 0). `REGRESSION`
   (exit 1) names the budget that was exceeded. `INCONCLUSIVE` (exit 3)
   means a run was too noisy or incomplete to judge, so rerun it.
6. Tag the merged commit and push. Only tags matching `v*.*.*` start the
   publishing path, and the `release` job asserts the tag points at the commit it
   checks out, so tag the exact commit on `main`:

   ```bash
   git tag -a "v$VERSION" -m "Shelbi v$VERSION"
   git push origin "v$VERSION"
   ```

7. Watch the run. No environment approval is configured, so the jobs proceed
   without a manual gate (unless you have added a required-reviewer rule as
   described under [Permissions and environments](#permissions-and-environments)).
   If a macOS job is cancelled after 15 minutes without a step, see
   [No free macOS runner](#no-free-macos-runner).

## No free macOS runner

GitHub cancels a job that no runner picked up within 15 minutes. The run page
says "The job was not acquired by Runner of type hosted even after multiple
attempts", and the job has no steps. Such a job has done nothing, so starting it
again can't publish anything twice. During v0.18.0 this happened three times.

**What happens by itself.** When a tag's release run ends unfinished,
[`release-retry.yml`](../.github/workflows/release-retry.yml) runs
`scripts/release/retry-without-runner.sh` on it. If missing runners are all that
went wrong, it starts the unfinished jobs again, until the run is on its fourth
attempt. If any job failed, or a person cancelled one, it starts nothing. Dry
runs are never retried. The tap's `test` is retried inside `homebrew-pr`
instead, up to three times.

To see which kind of failure a run has, without starting anything:

```bash
scripts/release/retry-without-runner.sh --dry-run <run>
```

It lists each unsuccessful job as `never got a runner`, `failure` or
`cancelled`.

**What to run when the retries are used up.** The same command at every stage,
once runners are free again
([githubstatus.com](https://www.githubstatus.com) may say when):

```bash
gh run rerun <run> --repo jlong/shelbi --failed
```

It runs the unsuccessful jobs and the jobs that depend on them; the others keep
their results. Don't use a plain `gh run rerun <run>`, which also runs `release`
again and fails because the release exists. Don't delete the release or move the
tag either.

| Job without a runner | Published by then | What the rerun does |
| --- | --- | --- |
| `build` | Nothing. Everything after it was skipped. | Builds, then runs the rest of the release for the first time. |
| `desktop-release` | The GitHub release without `Shelbi.app`, APT, the AUR packages, and the Homebrew formula. The cask still has the previous version. | Builds and attaches the app, then runs `homebrew-pr` again for the cask. See the note below. |
| The tap's `test` (in `homebrew-pr`) | Everything except Homebrew. The tap's pull request is open and not merged, so `brew` still installs the previous version. | Pushes the pull request's branch again, which starts a new `test`, and merges when it passes. |
| `desktop-verify-install` | Everything. Only the check of the installed cask is missing. | Installs the cask on a clean Mac and checks it. It publishes nothing. |

After `desktop-release` is retried, the tap's pull request changes only
`Casks/shelbi-desktop.rb`, because the formula is already merged. The tap's CI
starts only for `Formula/**`, so no `test` appears and `homebrew-pr` fails
without merging. Until the tap's CI covers `Casks/**`
([how](release/homebrew-tap.md#desktop-app-cask)), check that the pull request
has this release's version and the `sha256` from `Shelbi-<version>-arm64.zip.sha256`,
merge it by hand, and use the rerun command above. `homebrew-pr` then finds
nothing left to change, and `desktop-verify-install` checks the installed cask.

The tap also runs `test` on its `main` after each merge. No release job waits
for that one. If it got no runner, run it again in the tap with
`gh run rerun <run> --repo jlong/homebrew-shelbi --failed`.

## Verifying a published release

After the run completes:

```bash
gh release view "v$VERSION" --repo jlong/shelbi
gh release download "v$VERSION" --repo jlong/shelbi --dir "/tmp/shelbi-v$VERSION"
cd "/tmp/shelbi-v$VERSION"
shasum -a 256 -c checksums.txt
```

Published GitHub Release artifacts:

- Darwin `arm64` archive
- Darwin `x86_64` archive
- Linux `x86_64` archive
- Linux `arm64` archive
- Debian `amd64` package
- Debian `arm64` package (not in the APT repository)
- `shelbi-desktop_Linux_x86_64.tar.gz` and its `.sha256` (the Linux desktop
  app; not in `checksums.txt`, which goreleaser writes before it is built)
- `checksums.txt`
- GitHub artifact attestation over `checksums.txt`

Verify the installable paths:

```bash
# Homebrew
brew update
brew install jlong/shelbi/shelbi   # after `brew tap jlong/shelbi`
shelbi --version
brew uninstall shelbi

# APT (the apt-verify-install job runs this in CI; re-run to confirm by hand)
docker run --rm debian:bookworm bash -euxo pipefail -c '
  apt-get update
  apt-get install -y ca-certificates curl gnupg
  install -d -m 0755 /etc/apt/keyrings
  curl -fsSL https://apt.shelbi.dev/shelbi-archive-keyring.gpg \
    -o /etc/apt/keyrings/shelbi-archive-keyring.gpg
  echo "deb [arch=amd64 signed-by=/etc/apt/keyrings/shelbi-archive-keyring.gpg] https://apt.shelbi.dev stable main" \
    > /etc/apt/sources.list.d/shelbi.list
  apt-get update
  apt-get install -y shelbi
  shelbi --version
'
```

If `apt-get update` complains that a file has an unexpected size ("Mirror sync
in progress?"), the Vercel deploy serving `apt.shelbi.dev` is still propagating.
Wait for it to settle before retrying, the same way CI does:

```bash
scripts/release/wait-for-apt-consistency.sh --base-url https://apt.shelbi.dev \
  --expect-version "$VERSION"
```

The installed version must match `VERSION`.

On Arch (the `aur-publish` job checks the same packages before pushing them):

```bash
yay -S shelbi-desktop-bin            # pulls in shelbi-bin
shelbi --version
shelbi-desktop --print-version       # "shelbi CLI: /usr/bin/shelbi $VERSION (matches)"
```

## Downstream publication

Homebrew and APT publication run as jobs in the release workflow, each gated on a
repository variable so they skip cleanly if unset. Both downstream repositories
are provisioned:

- **Homebrew:** the `homebrew-pr` job runs when the `HOMEBREW_TAP_REPOSITORY`
  variable is set (`jlong/homebrew-shelbi`; users run `brew tap jlong/shelbi`).
  It bumps `Formula/shelbi.rb` with `scripts/release/update-homebrew-formula.rb`,
  opens a PR on the tap, and squash-merges it (deleting the branch) once the
  tap's `test` check has concluded with success
  (`scripts/release/merge-tap-pr.sh`). If the check fails, is skipped or
  cancelled, or never starts, or the merge is blocked, the job fails and leaves
  the PR open. A `test` that never got a runner is started again first (see
  [No free macOS runner](#no-free-macos-runner)). The tap must
  run a check named `test` on PRs and `TAP_GITHUB_TOKEN` must be allowed to
  merge. See [docs/release/homebrew-tap.md](release/homebrew-tap.md).
- **APT:** the `apt-publish` job runs when the `APT_REPO` variable names the
  hosting repository (`jlong/shelbi-apt`). It downloads the `.deb`, imports the
  signing key, builds a signed static repository with
  `scripts/release/build-apt-repo.sh`, asserts the required layout, and pushes to
  the hosting repo. `apt.shelbi.dev` (the `APT_BASE_URL` variable, default
  `https://apt.shelbi.dev`) is served by Vercel from that repository. The
  published layout is:

  ```text
  pool/main/s/shelbi/shelbi_VERSION_amd64.deb
  dists/stable/InRelease
  dists/stable/Release
  dists/stable/Release.gpg
  dists/stable/main/binary-amd64/Packages
  dists/stable/main/binary-amd64/Packages.gz
  shelbi-archive-keyring.gpg
  shelbi-archive-keyring.fingerprint
  ```

  See [docs/release-apt.md](release-apt.md) for the full APT runbook.
- **AUR:** the `aur-publish` job pushes `shelbi-bin` and `shelbi-desktop-bin`
  over SSH (`ssh://aur@aur.archlinux.org/<package>.git`) once it has built,
  installed and checked both in an Arch container. It needs the
  `AUR_SSH_PRIVATE_KEY` secret on `release-downstream`. A bad package is
  rolled back by pushing a fixed `PKGBUILD` with `pkgrel` bumped (render it
  with `scripts/release/render-aur-package.sh`, then edit `pkgrel`). See
  [packaging/aur/README.md](../packaging/aur/README.md).

## Rollback

### Bad GitHub artifacts

If an artifact is bad **before** the release is announced or a package manager
has consumed it, delete the release and re-run from a corrected tag. Since
publishing is tag-driven, deleting the release and re-pushing the tag re-runs
`release.yml`:

```bash
gh release delete "v$VERSION" --repo jlong/shelbi --yes
git push origin ":refs/tags/v$VERSION"
git tag -d "v$VERSION"
# retag the correct commit on main, then:
git tag -a "v$VERSION" -m "Shelbi v$VERSION"
git push origin "v$VERSION"
```

After public announcement or package-manager publication, do **not** replace or
delete GitHub release assets and never move a published tag. Ship a patch
version instead: bump the Cargo version via a PR, then tag the new version.

### Bad Homebrew formula

Revert the formula commit in the tap and push the revert:

```bash
cd homebrew-tap   # a checkout of jlong/homebrew-shelbi
git pull --ff-only
git log --oneline -- Formula/shelbi.rb
git revert BAD_FORMULA_COMMIT_SHA
brew audit --strict --online Formula/shelbi.rb
git push origin HEAD
```

If the formula points at a bad GitHub artifact, complete the GitHub artifact
rollback first, then re-run or re-trigger the formula bump.

### Bad APT package

Republish APT metadata so the repository no longer advertises the bad version.
Leave the bad `.deb` in `pool/` for auditability unless it is actively harmful.
APT does not automatically downgrade an installed package; once two versions
exist, document the manual downgrade for users:

```bash
apt-cache madison shelbi
sudo apt install shelbi=PREVIOUS_GOOD_VERSION
sudo apt-mark hold shelbi
```

Then publish a fixed patch version through the normal tag-driven flow.

### APT key compromise

Treat a suspected signing-key exposure as a release incident:

1. Freeze APT publication and remove the repository write credentials
   (`APT_REPO_TOKEN`, `APT_GPG_PRIVATE_KEY`, `APT_GPG_PASSPHRASE`) from the
   `release-downstream` environment.
2. Revoke the compromised key if a revocation certificate exists.
3. Generate a new offline signing key and store its revocation certificate
   securely.
4. Export the new public key as `shelbi-archive-keyring.gpg`.
5. Replace `APT_GPG_PRIVATE_KEY` and `APT_GPG_PASSPHRASE` (and any deployment
   secret that could have accessed the old private key).
6. Re-sign the repository metadata with the new key.
7. Publish the new keyring at `apt.shelbi.dev`.
8. Publish user-facing migration instructions that replace the old keyring file
   before running `sudo apt update`.

New key material:

```bash
gpg --batch --full-generate-key
gpg --list-secret-keys --keyid-format LONG
NEW_APT_SIGNING_KEY_ID=...   # the new fingerprint
gpg --output shelbi-archive-keyring.gpg --export "$NEW_APT_SIGNING_KEY_ID"
gpg --output shelbi-archive-revocation.asc --gen-revoke "$NEW_APT_SIGNING_KEY_ID"
```

Do not delete the old public key from public history. Users need a clear
migration path from the old key to the new one.
