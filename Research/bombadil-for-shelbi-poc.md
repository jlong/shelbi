# Bombadil PoC harness and specs

The harness and specs used in [Bombadil for Shelbi](bombadil-for-shelbi.md), as they ran on 2026-12-12 against Bombadil v0.8.1 and `shelbi` 0.17.0 (a debug build of `main` at 2f470b2c). Copy them into a scratch folder to rerun; they are not in the repo.

## Layout and usage

```
poc/
  sandbox-env.sh          # `sb`: run a command in the scrubbed sandbox env
  setup.sh                # build a sandbox: HOME, SHELBI_ROOT, stubs, repo, project `bb`
  run.sh                  # bombadil terminal test against the sandboxed TUI
  teardown.sh             # stop the sandbox's daemon and sessions by recorded pid
  stubs/                  # claude, gh, ssh, scp, curl, security, osascript, open,
                          # xdg-open, pbcopy, pbpaste, launchctl, brew, loginsh
  shelbi.spec.ts          # TUI spec (properties + one weighted generator)
  site.spec.ts            # site spec (browser driver)
dl/bombadil               # the release binary (bombadil-aarch64-darwin v0.8.1)
```

```sh
curl -L -o dl/bombadil https://github.com/antithesishq/bombadil/releases/download/v0.8.1/bombadil-aarch64-darwin
chmod +x dl/bombadil
cargo build -p shelbi                       # in the repo
poc/setup.sh /short/path/sb1 "$REPO/target/debug/shelbi"
SB=/short/path/sb1; source poc/sandbox-env.sh; (cd $SB/repo/bb && sb shelbi issue add "Alpha card")
poc/run.sh /short/path/sb1 traces/tui-60s --time-limit 60s
dl/bombadil trace traces/tui-60s --screen --state 1390..   # inspect the end
poc/teardown.sh /short/path/sb1
```

Use a fresh sandbox for each run: the sandbox daemon and its sessions survive the TUI, so state carries over between runs. For a site run, `npm run build && npx next start -p 4317 -H 127.0.0.1` in `site/`, then
`CHROME="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" dl/bombadil browser test --headless --time-limit 2m http://127.0.0.1:4317/ poc/site.spec.ts`.

Bombadil's own Chrome profile is temporary; it does not touch the user's browser profile.

## sandbox-env.sh

```sh
# Source with SB set to a sandbox dir. Defines `sb`, which runs a command in a
# scrubbed environment: no hub/control socket, no tmux/ssh agent, no tokens,
# HOME and SHELBI_ROOT inside the sandbox, the stub dir first on PATH, and a fake
# login shell so Shelbi's login-env capture can't pull the real ~/.zshrc PATH.
: "${SB:?set SB to the sandbox directory}"
POC_DIR="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" && pwd)"
sb() {
  env -u SHELBI_HUB_SOCK -u SHELBI_CONTROL_SOCK -i \
    HOME="$SB/home" \
    SHELBI_ROOT="$SB/root" \
    BOMBADIL_SB="$SB" \
    PATH="$SB/bin:/usr/bin:/bin:/usr/sbin:/sbin" \
    SHELL="$SB/bin/loginsh" \
    TERM="${TERM:-xterm-256color}" \
    LANG=en_US.UTF-8 \
    EDITOR=true VISUAL=true BROWSER=true \
    GIT_CONFIG_NOSYSTEM=1 \
    ${RUST_BACKTRACE:+RUST_BACKTRACE=$RUST_BACKTRACE} \
    "$@"
}
```

## setup.sh

```sh
#!/usr/bin/env bash
# Usage: setup.sh <sandbox-dir> <shelbi-binary>
# Builds a disposable Shelbi world: its own HOME, SHELBI_ROOT, stub tools, a
# scratch git repo registered as project `bb`, and a few seeded issues.
set -euo pipefail
SB="$1"; SHELBI="$2"
[ -e "$SB" ] && { echo "refusing: $SB exists"; exit 1; }
mkdir -p "$SB"/{home,root,bin,repo/bb}
source "$(dirname "$0")/sandbox-env.sh"
cp "$POC_DIR"/stubs/* "$SB/bin/"
ln -s "$SHELBI" "$SB/bin/shelbi"
printf '[user]\n\tname = Bombadil\n\temail = bombadil@example.invalid\n[init]\n\tdefaultBranch = main\n' > "$SB/home/.gitconfig"
cd "$SB/repo/bb"
sb git init -q && sb git commit -q --allow-empty -m init
sb shelbi init -y --runner claude > "$SB/init.log" 2>&1 || { cat "$SB/init.log"; exit 1; }
echo "sandbox ready: $SB"
```

## run.sh

```sh
#!/usr/bin/env bash
# Usage: run.sh <sandbox-dir> <trace-file> [bombadil terminal test options...]
# Runs Bombadil against the Shelbi TUI inside the sandbox made by setup.sh.
set -uo pipefail
SB="$1"; TRACE="$2"; shift 2
source "$(dirname "$0")/sandbox-env.sh"
BOMBADIL="${BOMBADIL:-$POC_DIR/../dl/bombadil}"
[ -f "$SB/root/projects/bb.yaml" ] || [ -d "$SB/root/projects/bb" ] || { echo "no sandbox project in $SB"; exit 1; }
cd "$SB/repo/bb"
# Bombadil itself runs in the scrubbed env too, so the TUI it spawns inherits
# nothing from this pane (the PTY child gets Bombadil's env plus TERM).
sb "$BOMBADIL" terminal test \
  --specification "${SPEC:-$POC_DIR/shelbi.spec.ts}" \
  --output-path "$TRACE" --output-path-overwrite \
  "$@" \
  -- "$SB/bin/${SHELBI_CMD:-shelbi}" --project bb
```

## teardown.sh

```sh
#!/usr/bin/env bash
# Usage: teardown.sh <sandbox-dir>
# Stops only processes this sandbox started, by the pids its own root recorded
# (daemon pid file, session meta.json), after checking each one still belongs
# to the sandbox. Never matches by name.
set -uo pipefail
SB="$1"
pids=()
[ -f "$SB/root/shelbi.pid" ] && pids+=("$(awk '{print $1}' "$SB/root/shelbi.pid")")
for m in "$SB"/root/sessions/*/meta.json; do
  [ -f "$m" ] || continue
  while read -r p; do [ -n "$p" ] && pids+=("$p"); done < <(python3 -I -c '
import json,sys
m=json.load(open(sys.argv[1]))
for k,v in m.items():
    if "pid" in k and isinstance(v,int): print(v)
' "$m")
done
for p in "${pids[@]}"; do
  # Belongs to the sandbox if its environment names the sandbox root.
  if ps -E -o command= -p "$p" 2>/dev/null | grep -qF "SHELBI_ROOT=$SB/root"; then
    echo "stopping $p: $(ps -o command= -p "$p" | cut -c1-80)"; kill "$p"
  elif ps -p "$p" >/dev/null 2>&1; then
    echo "skipping $p: alive but not tagged with this sandbox's SHELBI_ROOT"
  fi
done
```

## stubs

`claude` (the coding-agent stub):

```sh
#!/bin/sh
case "$1" in --version) echo "claude 0.0.0 (bombadil-stub)"; exit 0;; esac
exec sleep 3600
```

`gh` (the same shape for ssh, scp, curl, security, osascript, open, xdg-open, pbcopy, pbpaste, launchctl): logs the call into the sandbox and fails.

```sh
#!/bin/sh
case "$1" in --version|-V) echo "gh 0.0.0 (bombadil-stub)"; exit 0;; esac
echo "$(date +%s) gh $*" >> "${BOMBADIL_SB:-/dev/null}/stub-calls.log"
exit 1
```

`loginsh` (the fake `$SHELL`; Shelbi runs `$SHELL -l -i -c env` and `$SHELL -lc ...`):

```sh
#!/bin/sh
while [ $# -gt 0 ]; do case "$1" in -l|-i|--login) shift;; *) break;; esac; done
exec /bin/sh "$@"
```

`brew` answers `--version` (the macOS prereq gate) and fails otherwise.

## shelbi.spec.ts

```ts
// Bombadil starter spec for the Shelbi TUI (terminal driver, v0.8.1).
//
// Run only inside a disposable sandbox (see run.sh): its own HOME and
// SHELBI_ROOT, stub agent and stub network/desktop tools, no hub sockets.
import { always, eventually, now } from "@antithesishq/bombadil";
import {
  actions,
  extract,
  weighted,
  type ActionTemplate,
} from "@antithesishq/bombadil/terminal";
import { CharSet } from "@antithesishq/bombadil/actions";
import { noReplacementChars } from "@antithesishq/bombadil/terminal/defaults";

export { noReplacementChars };

// ---------------------------------------------------------------- extractors

const exitStatus = extract((s) => s.exitStatus);
const size = extract((s) => s.grid.size);
const lastAction = extract((s) => s.lastAction);

const rows = extract((s) => {
  const out: string[] = [];
  for (let i = 0; i < s.grid.size.rows; i++) out.push(s.grid.rowText(i));
  return out;
});

const screenText = rows.map((r) => r.join("\n"));
const nonBlank = rows.map((r) => r.some((line) => line.trim() !== ""));

// ---------------------------------------------------------------- properties

// The generators below never send a quit key (q, Ctrl+C) or Ctrl+Z, so the
// TUI has no reason to exit at all: any exit is a crash, a panic, or a bug.
export const neverExits = always(() => exitStatus.current === null);

// A panic hook that prints into the alternate screen, or a Rust panic message
// leaking through, must never be visible.
export const noPanicText = always(
  () => !/panicked at|RUST_BACKTRACE|stack backtrace:/.test(screenText.current),
);

// Whatever happened (a resize, a tiny terminal, a dismissed overlay), the
// screen is never left blank for long: the TUI repaints within 2 seconds.
export const repaintsAfterAnything = always(
  eventually(() => nonBlank.current).within(2, "seconds"),
);

// After a resize, the frame is redrawn for the new size: within 2 seconds
// the bottom row (the status/footer line) has content again, unless the
// terminal is too small to show one.
export const redrawsForNewSize = always(
  now(() => {
    const a = lastAction.current;
    return a !== null && typeof a === "object" && "Resize" in a;
  }).implies(
    eventually(() => {
      const r = rows.current;
      return size.current.rows < 3 || r[r.length - 1].trim() !== "";
    }).within(2, "seconds"),
  ),
);

// ---------------------------------------------------------------- actions

const lit = (...s: string[]) => CharSet.fromLiterals(...s);
const key = (...s: string[]): ActionTemplate => ({ TypeText: { CharSet: lit(...s) } });

// Shelbi's default keymap (crates/shelbi-state/src/keymap/actions.rs), minus
// the quit keys (q, Ctrl+C) so a run never ends by design.
const shelbiKeys = weighted([
  [6, key("\x10")],                       // Ctrl+P: command palette
  [4, key("\x1b")],                       // Esc: close overlays
  [4, key("\r", " ")],                    // Enter/Space: activate
  [3, key("\t", "\x1b[Z")],               // Tab / Shift+Tab
  [6, key("\x1b[A", "\x1b[B", "\x1b[C", "\x1b[D", "h", "j", "k", "l")],
  [2, key("H", "L", "J", "K", "\x1b[1;2A", "\x1b[1;2B")], // move/reorder cards
  [2, key("\x08", "\x0c")],               // Ctrl+H sidebar, Ctrl+L main+redraw
  [1, key("\x1bz", "\x1bs")],             // Alt+Z zen, Alt+S switch provider
  [2, key("r", ",", "g", "G", "u", "d", "a", "z", "w", "o", "p", "?", "/")],
  [1, key("\x1b[5~", "\x1b[6~", "\x1b[H", "\x1b[F")],
]);

// Text for the palette filter and forms: short ASCII words, no q.
const typeWords = actions(() => [
  { TypeText: { Regexp: "[a-pr-z ]{1,8}" } },
]);

// Mouse. Bombadil's own Click is a left press+release (SGR 1006); Shelbi also
// handles the wheel, motion, drags and right clicks, which the driver has no
// action for, so those are typed as raw SGR mouse sequences.
const mouse = actions(() => {
  const { columns, rows } = size.current;
  // 1-based SGR coordinates; up to 99, so some land past the edge on purpose.
  const sgr = (b: string) => ({
    TypeText: { Regexp: `\\x1b\\[<${b};([1-9]|[1-9][0-9]);([1-9]|[1-9][0-9])M` },
  });
  return [
    { Click: { row: [0, rows - 1], column: [0, columns - 1] } },
    sgr("64"),                 // wheel up
    sgr("65"),                 // wheel down
    sgr("35"),                 // motion (hover)
    sgr("32"),                 // left drag
    sgr("2"),                  // right press
  ] as ActionTemplate[];
});

// Resizes, biased toward small and odd sizes where layouts break.
const resizes = weighted([
  [3, { Resize: { columns: [40, 200], rows: [12, 60] } }],
  [2, { Resize: { columns: [1, 39], rows: [1, 11] } }],
  [1, { Resize: { columns: [100, 100], rows: [40, 40] } }],
]);

// One exported generator, so the mix is explicit.
export const explore = weighted([
  [12, shelbiKeys],
  [3, typeWords],
  [4, mouse],
  [1, resizes],
]);

```

## resize-only spec (bug 3 isolation)

The same shape with `columns: [21, 21], rows: [2, 2]` for the tiny variant. Both sizes ended in exit 1 within 7 to 9 seconds of back-to-back resizes.

```ts
import { always } from "@antithesishq/bombadil";
import { actions, extract } from "@antithesishq/bombadil/terminal";
const exitStatus = extract((s) => s.exitStatus);
export const neverExits = always(() => exitStatus.current === null);
// Only ever resize to 80x24 (and back to 100x40), nothing else.
export const resize = actions(() => [
  { Resize: { columns: [80, 80], rows: [24, 24] } },
  { Resize: { columns: [100, 100], rows: [40, 40] } },
]);
```

## site.spec.ts

```ts
// Bombadil browser spec for the Shelbi site (run against a local `next start`).
import { always, extract } from "@antithesishq/bombadil";
import { actions, weighted } from "@antithesishq/bombadil/browser";
import {
  clicks,
  inputs,
  scroll,
  back,
  forward,
} from "@antithesishq/bombadil/browser/defaults/actions";

// Uncaught exceptions, unhandled rejections, console errors, HTTP 4xx/5xx.
export * from "@antithesishq/bombadil/browser/defaults/properties";

const page = extract((s) => ({
  url: s.window.location.pathname,
  h1: s.document.querySelectorAll("h1").length,
  overflow: s.document.documentElement.scrollWidth - s.window.innerWidth,
  title: s.document.title,
  html: s.document.contentType === "text/html",
}));

// Every HTML page has a title and exactly one h1. The .md routes serve raw
// Markdown as text, so they are exempt (the first run flagged them).
export const hasTitle = always(() => !page.current.html || page.current.title.trim() !== "");
export const oneH1 = always(() => !page.current.html || page.current.h1 === 1);

// Nothing pushes the page sideways at any viewport width.
export const noHorizontalOverflow = always(() => page.current.overflow <= 1);

const viewports = actions(() => [
  { SetViewport: { width: [320, 1600], height: [480, 1000] } },
]);

export const explore = weighted([
  [10, clicks],
  [2, inputs],
  [3, scroll],
  [1, back],
  [1, forward],
  [1, viewports],
]);
```

## tmux resize burst (bug 1, outside Bombadil)

Runs in the sandbox env with `tmux` linked into the sandbox `bin/`. Its own `-L` server, never the user's.

```sh
#!/bin/sh
# Runs inside the sandbox env. Private tmux server; never the user's.
S=bbres$$
command -v tmux >/dev/null || { echo "no tmux on PATH"; exit 1; }
tmux -L $S -f /dev/null new-session -d -s t -x 100 -y 40 "$SB/bin/shelbi --project bb; echo EXIT=\$? > $SB/tmux-exit"
tmux -L $S set-option -t t remain-on-exit on >/dev/null
tmux -L $S set-option -g window-size manual >/dev/null
rm -f $SB/tmux-exit
sleep 6
i=0
while [ $i -lt ${N:-300} ] && [ ! -f $SB/tmux-exit ]; do
  if [ $((i % 2)) = 0 ]; then tmux -L $S resize-window -t t -x 80 -y 24; else tmux -L $S resize-window -t t -x 100 -y 40; fi
  sleep ${GAP:-0.01}; i=$((i+1))
done
sleep 3
echo "resizes=$i $(cat $SB/tmux-exit 2>/dev/null || echo still-running)"
tmux -L $S capture-pane -p -J -S -300 -t t > $SB/tmux-pane.txt; grep -v "^\s*$" $SB/tmux-pane.txt | tail -40
tmux -L $S kill-server
```

Run as `sb env SB=$SB N=1000 GAP=0 RUST_BACKTRACE=1 sh tmux-resize-burst.sh`; the backtrace lands in `$SB/tmux-pane.txt`.
