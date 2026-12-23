# Shelbi

```
   ▄▀▀▀▀▀▄   ▀▀    ▀▀  ▀▀▀▀▀▀▀   ▀▀   ▀▀▀▀▀▀▀▀▀▀▄   ▀▀▀▀▀
  ▀▀        ▀▀    ▀▀  ▀▀        ▀▀        ▀▀    ▀▀   ▀▀
  ▀▀▀▀▄    ▀▀▀▀▀▀▀▀  ▀▀▀▀▀▀    ▀▀      ▀▀▀▀▀▀▀▀▄    ▀▀
▄     ▀▀  ▀▀    ▀▀  ▀▀        ▀▀        ▀▀     ▀▀  ▀▀
 ▀▀▀▀▀▀  ▀▀    ▀▀  ▀▀▀▀▀▀▀▀  ▀▀▀▀▀▀▀▀  ▀▀▀▀▀▀▀▀  ▀▀▀▀▀
```

> An open-source, personal agent orchestrator for the terminal.

[GitHub](https://github.com/jlong/shelbi) · [Docs](https://shelbi.dev)

## What is Shelbi

You talk to one agent, the orchestrator. It writes your work up as tasks,
dispatches them to worker agents (Claude Code, Codex, OpenCode, aider, anything with a
CLI) running in parallel across your machines, locally or over SSH, and brings
finished work back for you to review. Each workspace is a persistent Shelbi
session with its own git worktree; Shelbi switches that worktree to each task's
branch so tasks can be reviewed and merged independently. Attach to any session
from any terminal with `shelbi attach <workspace>`. A workspace machine needs
`git` and its configured agent CLI, and nothing else: Shelbi runs its own
sessions, so there is no dependency beyond the binary.

## Install

Shelbi publishes prebuilt releases for macOS (Apple silicon and Intel), Ubuntu
amd64, and Linux on x86_64 and ARM (aarch64).

### macOS: Homebrew

```bash
brew tap jlong/shelbi
brew trust jlong/shelbi
brew install shelbi
```

### macOS: the desktop app

Shelbi also has a native macOS app (Apple silicon, macOS 15 or later), a
second client over the same daemon and sessions as the TUI. It needs the CLI
above; the cask depends on it.

```bash
brew install --cask shelbi-desktop
```

### Ubuntu: APT

```bash
sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://apt.shelbi.dev/shelbi-archive-keyring.gpg \
  | sudo tee /etc/apt/keyrings/shelbi-archive-keyring.gpg >/dev/null

echo "deb [arch=amd64 signed-by=/etc/apt/keyrings/shelbi-archive-keyring.gpg] https://apt.shelbi.dev stable main" \
  | sudo tee /etc/apt/sources.list.d/shelbi.list >/dev/null

sudo apt update
sudo apt install shelbi
```

### Linux on ARM

The APT repository is amd64 only. On ARM, install the archive from the
[latest release](https://github.com/jlong/shelbi/releases/latest), which has an
ARM Linux build from the first release after 0.17.0:

```bash
curl -fsSLO https://github.com/jlong/shelbi/releases/latest/download/shelbi_Linux_arm64.tar.gz
mkdir -p shelbi-cli
tar -xzf shelbi_Linux_arm64.tar.gz -C shelbi-cli
sudo install -Dm755 shelbi-cli/shelbi /usr/local/bin/shelbi
sudo mkdir -p /usr/local/share/shelbi
sudo cp -r shelbi-cli/plugins /usr/local/share/shelbi/
```

To build and install the desktop app from a checkout (macOS, Linux with a
launcher entry, or Windows with a Start menu shortcut), run
`scripts/install/desktop.sh`. On Omarchy it also adds a
Hyprland window rule to `~/.config/hypr/hyprland.lua` so Super+C / Super+V
copy and paste in Shelbi.

For build-from-source, manual artifact verification, and the full walkthrough,
see the [install guide](https://shelbi.dev/docs/guides/getting-started/install).

## First run

Run `shelbi` in your repo. With no projects configured it drops you into a
setup wizard, then launches the TUI. See
[getting started](https://shelbi.dev/docs/guides/getting-started) for the walkthrough.

## Requirements

An agent CLI such as `claude` or `codex` on the hub and every remote workspace
machine, and `git` on them for projects that use Git. Projects on GitHub also
need the GitHub CLI, `gh`. Shelbi asks for each when you open a project that
uses it. Shelbi runs its own sessions, so no terminal multiplexer is
required; it also runs fine inside tmux or Screen if you prefer one.

### Windows

The CLI and TUI run on Windows 10 version 1803 or later, for local workspaces
only for now: SSH remotes from a Windows hub aren't supported yet. There are no
prebuilt Windows packages yet, so build from source (see
[Contributing](#contributing)). From Git Bash, `scripts/install.sh` builds and
installs `shelbi.exe` to `%USERPROFILE%\bin` and adds that folder to your user
`PATH`; open a new terminal afterwards.

- [Git for Windows](https://gitforwindows.org) is required. Shelbi runs agent
  launch lines, workflow actions and hooks with its `sh.exe`; set `SHELBI_SH`
  to use a different POSIX shell.
- The shell tab opens `SHELBI_SHELL` when set, else PowerShell 7 (`pwsh`), else
  Windows PowerShell.

## Documentation

The docs at [shelbi.dev](https://shelbi.dev) are the source of truth.

- [Getting started](https://shelbi.dev/docs/guides/getting-started): install, first project, first task
- [Concepts](https://shelbi.dev/docs/concepts/orchestrator): orchestrator, workspaces, agents, workflows
- [Workflows](https://shelbi.dev/docs/guides/understanding-workflows): feature-branch, trunk-based, forking, git-flow
- [Configuration](https://shelbi.dev/docs/configuration/project): project and task config reference

## Contributing

Shelbi is a Cargo workspace under `crates/`, a separate Cargo workspace for
the desktop app (macOS, Linux and Windows) under `desktop/`, and a Next.js
site under `site/`.

```bash
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cd site && npm ci && npm run lint && npm run build
```

The desktop app builds and tests from its own directory, on its own pinned
toolchain (`desktop/rust-toolchain.toml`); the root `--workspace` commands
don't see it:

```bash
cd desktop
cargo build
cargo clippy --all-targets -- -D warnings
cargo test
```

On Windows, build with the MSVC Rust toolchain (`x86_64-pc-windows-msvc`, the
rustup default there, plus the Visual Studio C++ build tools) and Git for
Windows installed. The same root commands apply, and the desktop app builds
there too (see [desktop/README.md](desktop/README.md#on-windows)).

See [AGENTS.md](AGENTS.md) for the crate layout and contributor conventions,
and [desktop/README.md](desktop/README.md) for the desktop app.
Bugs and feature requests: <https://github.com/jlong/shelbi/issues>.

## License

MIT. See [LICENSE](LICENSE).
