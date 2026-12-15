import type { ClientKind } from "./client-preference"
import type { OsKind } from "./os-preference"

/**
 * What `/install` shows for each system and client. Every command here is
 * taken from the release and install scripts, not written for the page:
 *
 * - macOS: the Homebrew formula and cask the `release` workflow publishes to
 *   the `jlong/shelbi` tap (`scripts/release/update-homebrew-*.rb`; the cask
 *   needs arm64 and macOS 15, `depends_on macos: :sequoia`).
 * - Ubuntu / Debian: the signed APT repository (`build-apt-repo.sh`, amd64,
 *   `stable` suite), on ARM the `shelbi_Linux_arm64.tar.gz` release asset
 *   (`.goreleaser.yaml`), and for the desktop app the
 *   `shelbi-desktop_Linux_x86_64.tar.gz` release asset
 *   (`desktop/scripts/linux-archive.sh`, built on Ubuntu 24.04), installed
 *   the way the AUR package's `package()` does, under `/usr/local`.
 * - Arch and Omarchy: built from source with `scripts/install.sh` and
 *   `scripts/install/desktop.sh`, with the build libraries
 *   `desktop/docs/gpui.md` lists.
 *
 * Inline code in `note` is written with backticks.
 */

export type InstallBlock = {
  /** A short label above the block, when a method has more than one. */
  label?: string
  code: string
  /** A download link shown beside the block's label. */
  download?: { href: string; label: string }
}

export type InstallMethod = {
  blocks: InstallBlock[]
  /** One or two sentences: what happens next, and what it needs. */
  note: string
}

const REPO = "https://github.com/jlong/shelbi"

/** The Linux desktop archive from the newest release. */
export const LINUX_DESKTOP_ARCHIVE_URL = `${REPO}/releases/latest/download/shelbi-desktop_Linux_x86_64.tar.gz`

const APT = `sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://apt.shelbi.dev/shelbi-archive-keyring.gpg \\
  | sudo tee /etc/apt/keyrings/shelbi-archive-keyring.gpg >/dev/null

echo "deb [arch=amd64 signed-by=/etc/apt/keyrings/shelbi-archive-keyring.gpg] https://apt.shelbi.dev stable main" \\
  | sudo tee /etc/apt/sources.list.d/shelbi.list >/dev/null

sudo apt update
sudo apt install shelbi`

/** The ARM Linux CLI archive from the newest release. */
export const LINUX_ARM_ARCHIVE_URL = `${REPO}/releases/latest/download/shelbi_Linux_arm64.tar.gz`

const LINUX_ARM_ARCHIVE = `curl -fsSLO ${LINUX_ARM_ARCHIVE_URL}
mkdir -p shelbi-cli
tar -xzf shelbi_Linux_arm64.tar.gz -C shelbi-cli

sudo install -Dm755 shelbi-cli/shelbi /usr/local/bin/shelbi
sudo mkdir -p /usr/local/share/shelbi
sudo cp -r shelbi-cli/plugins /usr/local/share/shelbi/
shelbi`

const LINUX_DESKTOP_ARCHIVE = `curl -fsSLO ${LINUX_DESKTOP_ARCHIVE_URL}
mkdir -p shelbi-desktop
tar -xzf shelbi-desktop_Linux_x86_64.tar.gz -C shelbi-desktop
cd shelbi-desktop

sudo install -Dm755 shelbi-desktop /usr/local/bin/shelbi-desktop
sudo install -Dm644 dev.shelbi.Desktop.desktop /usr/local/share/applications/dev.shelbi.Desktop.desktop
sudo cp -r icons /usr/local/share/`

const SOURCE_TUI = `sudo pacman -S --needed git base-devel rustup
rustup default stable

git clone ${REPO}.git
cd shelbi
./scripts/install.sh`

const SOURCE_DESKTOP = `sudo pacman -S --needed git base-devel rustup \\
  wayland libxkbcommon libxkbcommon-x11 libxcb vulkan-icd-loader fontconfig freetype2
rustup default stable

git clone ${REPO}.git
cd shelbi
./scripts/install.sh
./scripts/install/desktop.sh`

const FROM_SOURCE: Record<ClientKind, InstallMethod> = {
  tui: {
    blocks: [{ code: SOURCE_TUI }],
    note: "`install.sh` builds Shelbi, asks where to keep its state (default `~/.shelbi`) and installs `shelbi` to `~/bin`. Add `~/bin` to your `PATH` if it isn't there, then run `shelbi`.",
  },
  desktop: {
    blocks: [{ code: SOURCE_DESKTOP }],
    note: "This builds and installs the CLI, then the desktop app, which shows up in your app launcher as Shelbi. The first build takes a few minutes.",
  },
}

export const INSTALL_METHODS: Record<OsKind, Record<ClientKind, InstallMethod>> = {
  macos: {
    tui: {
      blocks: [{ code: "brew install jlong/shelbi/shelbi && shelbi" }],
      note: "Needs Homebrew. On its first start Shelbi checks for `git`, `gh` and a coding agent, and gives you the command for any that's missing.",
    },
    desktop: {
      blocks: [{ code: "brew install jlong/shelbi/shelbi jlong/shelbi/shelbi-desktop" }],
      note: "Then open Shelbi from Applications. The app needs Apple silicon and macOS 15 or later, and the command installs the CLI it runs on.",
    },
  },
  debian: {
    tui: {
      blocks: [
        { label: "On amd64, from APT", code: `${APT}\nshelbi` },
        {
          label: "On ARM (aarch64), from the latest release",
          code: LINUX_ARM_ARCHIVE,
          download: { href: LINUX_ARM_ARCHIVE_URL, label: "Download .tar.gz" },
        },
      ],
      note: "`uname -m` tells you which you have. The APT repository is signed, so `apt update` verifies it before anything installs. The ARM archive comes with every release after 0.17.0, and runs on any distro with glibc 2.30 or later.",
    },
    desktop: {
      blocks: [
        { label: "The CLI, from APT", code: APT },
        {
          label: "The app, from the latest release",
          code: LINUX_DESKTOP_ARCHIVE,
          download: { href: LINUX_DESKTOP_ARCHIVE_URL, label: "Download .tar.gz" },
        },
      ],
      note: "Then open Shelbi from your app menu. The app needs x86_64, Ubuntu 24.04 or later and a Wayland session. It runs only with a CLI of its own version, so upgrade the two together.",
    },
  },
  // The AUR packages (`yay -S shelbi-bin`, `yay -S shelbi-desktop-bin`) are
  // built by release.yml's aur-publish job but not pushed until the
  // AUR_SSH_PRIVATE_KEY secret is set, so they don't exist yet. Until they
  // do, Arch builds from source like Omarchy. Once they're live, swap this
  // entry for the two `yay -S` commands.
  arch: FROM_SOURCE,
  omarchy: FROM_SOURCE,
}

/**
 * The copyable prompt at the top of `/install`: hands the whole job to a
 * coding agent, on any system.
 */
export const INSTALL_AGENT_PROMPT =
  "Install Shelbi, the open-source agent orchestrator, on this machine. The exact commands for each system are at https://shelbi.dev/install. " +
  "Detect the OS and distro: on macOS use Homebrew (`brew install jlong/shelbi/shelbi`, adding `jlong/shelbi/shelbi-desktop` for the desktop app); " +
  "on Ubuntu or Debian (amd64) use the APT repository at https://apt.shelbi.dev; " +
  "on ARM Linux (aarch64) use `shelbi_Linux_arm64.tar.gz` from the latest GitHub release; " +
  "on Arch or Omarchy clone https://github.com/jlong/shelbi and run `scripts/install.sh` (then `scripts/install/desktop.sh` for the desktop app). " +
  "If I haven't said, ask whether I want the terminal app (TUI) or the desktop app. " +
  "Finally, make sure at least one coding agent CLI (claude, codex or opencode) is installed and logged in, and run `shelbi --version` to confirm."
