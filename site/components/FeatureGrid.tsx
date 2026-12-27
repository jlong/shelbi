import Link from "next/link"
import type { CSSProperties, ReactNode } from "react"
import { ClientVariant } from "./ClientVariant"
import {
  DesktopKanbanVignette,
  DesktopMachinesVignette,
  DesktopPanesVignette,
  DesktopRemoteVignette,
  DesktopReviewVignette,
  DesktopTaskFileVignette,
} from "./desktop/DesktopVignettes"

/**
 * The home page's closing features area: a Clerk-style masonry of bordered
 * cards, each pairing one of the Shelbi features with a small UI vignette
 * built entirely from HTML/CSS primitives (no images). The masonry is CSS-only
 * — `columns-1 sm:columns-2 lg:columns-3` with `break-inside-avoid` on each
 * card — so the cards flow top-to-bottom in FEATURES order (the mobile
 * single-column reading order) and interlock at varying heights on wider
 * viewports. Every vignette is `aria-hidden` decoration; the `dl`/`dt`/`dd`
 * carries the accessible feature list. Cards alternate vignette-top vs
 * vignette-bottom so the columns stagger rather than align in rows.
 *
 * Most vignettes share the site's mockup design language (see
 * `KanbanMockup.tsx`): a compact macOS-Terminal frame — traffic-light dots, a
 * `shelbi · <view>` / `you@hub — <cmd>` title bar, and a `--tui-bg` canvas —
 * wrapping a full-color slice of the real Shelbi TUI. Color comes from the same
 * theme-aware `--tui-*` ANSI palette the big mockups use, so the category
 * columns read blue / yellow / magenta / green (TO DO / IN PROGRESS / REVIEW /
 * DONE — `category_color()` in the crate), the working `⏵` badge is green, the
 * project/review accents are cyan, and everything inverts with the light/dark
 * toggle for free. The "Open source" card is the one exception: it drops the
 * terminal chrome for a plain centered frame holding a single open-source mark
 * (see `OpenSourceVignette`). Details stay grounded in `crates/shelbi-tui` and
 * the CLI: the real board columns, the sidebar's `— Workspaces —` section with
 * `▾ hub` / `▾ devbox` groups and `⏵`/`·` badges, a split's cyan divider,
 * another machine's dashboard under `shelbi remote connect`, the `⎇ <branch>`
 * meta, real `shelbi` commands, and `tasks/*.md` + `workflows/*.yaml` paths.
 *
 * Motion is entirely CSS: the card lifts on hover (`hover:` on the `group`
 * card) and each vignette does one tasteful, feature-appropriate thing via
 * `group-hover:` — a shell's test run finishes, an agent's next line prints, a
 * card slides one column right, an idle worker picks up a task, the review panel's Approve button presses
 * and the PR merges, the file cursor steps down, the open-source mark
 * brightens. Ambient
 * life (the working dot,
 * the prompt cursor) uses `motion-safe:animate-pulse`. Every transform / loop
 * is gated behind `motion-safe:` (or reset with `motion-reduce:`) so
 * `prefers-reduced-motion: reduce` gets a still, legible section.
 *
 * Each feature also carries a Desktop vignette (`desktop/DesktopVignettes`):
 * the same story in the desktop app's UI, shown instead of the terminal one
 * when the TUI | Desktop switch is on Desktop (`ClientVariant`). The open
 * source mark isn't an app illustration, so both clients share it.
 */

// ── Palette ───────────────────────────────────────────────────────────
// The same theme-aware `--tui-*` variables the big mockups read (resolved in
// site/app/globals.css: `.dark` holds the terminal hex, `:root` a light-canvas
// variant). Fed to inline `color`/`background` styles, so the vignettes invert
// with the site's `.dark` class the same way `KanbanMockup` does.
const TUI_BG = "var(--tui-bg)"
const TUI_FG = "var(--tui-fg)"
const TUI_GRAY = "var(--tui-gray)" // column headers, nav labels
const TUI_DARK_GRAY = "var(--tui-dark-gray)" // dim chrome — ids, branches, footers
const TUI_DIVIDER = "var(--tui-divider)" // card / rule borders on the canvas
const TUI_BLUE = "var(--tui-blue)" // TO DO category
const TUI_YELLOW = "var(--tui-yellow)" // IN PROGRESS category + commit hashes
const TUI_MAGENTA = "var(--tui-magenta)" // REVIEW category
const TUI_GREEN = "var(--tui-green)" // DONE category + working badge
const TUI_CYAN = "var(--tui-cyan)" // project name + review branch accent
const TUI_SEL_BG = "var(--tui-sel-bg)" // selection / focus fill
// `--tui-sel-fg` (text on the selection fill) is used directly as an arbitrary
// Tailwind class (`text-[color:var(--tui-sel-fg)]`) in the review nav block.
const TUI_RED = "var(--tui-light-red)" // Reject action (ANSI red)
const CHROME_BAR_BG = "var(--tui-chrome-bar-bg)"
const CHROME_BAR_BORDER = "var(--tui-chrome-bar-border)"
const CHROME_TITLE = "var(--tui-chrome-title)"
// Traffic lights read the same on a light or dark title bar, so they stay
// literal (not theme-driven) — matching `TrafficLight` in `KanbanMockup`.
const TRAFFIC = ["#ff5f57", "#febc2e", "#28c840"]

type Feature = {
  label: string
  body: string
  vignette: ReactNode
  /** The Desktop client's vignette; omitted, both clients share `vignette`. */
  desktop?: ReactNode
  /** Desktop wording, where the TUI copy names the terminal. */
  desktopLabel?: string
  desktopBody?: string
  /** The feature's docs page; the label links to it. */
  href?: string
  /** Where the vignette sits relative to the copy — staggers the masonry. */
  place: "top" | "bottom"
}

// ── Shared frame ──────────────────────────────────────────────────────

/**
 * A compact macOS-Terminal frame — the same chrome the site's big mockups use
 * (`TerminalFrame` in `KanbanMockup.tsx`), scaled down to vignette size:
 * traffic-light dots tucked left, a centered title, a `--tui-bg` canvas. The
 * whole thing is decorative (`aria-hidden`); the border tint and shadow lift
 * a touch on card hover.
 */
function MiniTerminal({
  title,
  children,
  bodyClassName = "p-2.5",
  bodyStyle,
}: {
  title: string
  children: ReactNode
  bodyClassName?: string
  bodyStyle?: CSSProperties
}) {
  return (
    <div
      aria-hidden="true"
      className="overflow-hidden rounded-md border shadow-sm transition-shadow duration-200 group-hover:shadow-md"
      style={{ borderColor: CHROME_BAR_BORDER }}
    >
      {/* Title bar — traffic lights left, title centered. */}
      <div
        className="relative flex items-center justify-center px-2"
        style={{ background: CHROME_BAR_BG, borderBottom: `1px solid ${CHROME_BAR_BORDER}`, height: 18 }}
      >
        <div className="absolute flex items-center" style={{ left: 6, gap: 4 }}>
          {TRAFFIC.map((c) => (
            <span
              key={c}
              className="inline-block rounded-full"
              style={{ width: 7, height: 7, background: c, boxShadow: "inset 0 0 0 0.5px rgba(0,0,0,0.25)" }}
            />
          ))}
        </div>
        <span className="font-mono text-[9px] font-medium" style={{ color: CHROME_TITLE }}>
          {title}
        </span>
      </div>
      <div className={`font-mono ${bodyClassName}`} style={{ background: TUI_BG, color: TUI_FG, ...bodyStyle }}>
        {children}
      </div>
    </div>
  )
}

// ── Vignettes ─────────────────────────────────────────────────────────
// Each is a self-contained, decorative CSS mockup echoing a real Shelbi TUI
// surface, in the shared terminal frame and full `--tui-*` color.

/** The terminal's block cursor, blinking where the keyboard is. */
function BlockCursor() {
  return (
    <span
      className="inline-block h-[1.1em] w-[0.6em] translate-y-[0.15em] align-baseline motion-safe:animate-pulse"
      style={{ background: TUI_FG }}
    />
  )
}

/** One line of a mini terminal; it clips rather than wraps. */
function Line({ color = TUI_FG, className = "", children }: { color?: string; className?: string; children?: ReactNode }) {
  return (
    <div className={`h-[1.5em] overflow-hidden whitespace-pre ${className}`} style={{ color }}>
      {children}
    </div>
  )
}

/** A line of agent output that prints on hover; its room is kept, so nothing moves. */
const PRINTS = "opacity-0 transition-opacity duration-300 ease-out motion-safe:group-hover:opacity-100"

/** A Claude Code tool call. */
function Call({ name, args }: { name: string; args: string }) {
  return (
    <Line>
      <span style={{ color: TUI_GREEN }}>⏺ </span>
      <span className="font-semibold">{name}</span>({args})
    </Line>
  )
}

/**
 * Panes: a page split right in the TUI (`crates/shelbi-tui/src/panes`), an
 * agent's session with a shell beside it. The TUI's panes have no headers: a
 * divider separates them, cyan beside the pane with the keyboard. On hover the
 * shell's test run prints its result.
 */
function PanesVignette() {
  return (
    <MiniTerminal title="shelbi · alpha" bodyClassName="text-[9px]">
      <div className="flex h-[136px]">
        <div className="min-w-0 flex-1 p-[6px]">
          <Line>
            <span className="font-semibold">❯ Deploy staging</span>
          </Line>
          <Line />
          <Call name="Edit" args="deploy.yml" />
          <Line color={TUI_DARK_GRAY}>{"  ⎿ +18 -4"}</Line>
          <Call name="Bash" args="migrate.sh" />
          <Line color={TUI_DARK_GRAY}>{"  ⎿ 4 applied"}</Line>
        </div>
        <div className="w-px flex-none" style={{ background: TUI_CYAN }} />
        <div className="min-w-0 flex-1 p-[6px]">
          <Line>
            <span style={{ color: TUI_CYAN }}>alpha</span> <span style={{ color: TUI_GREEN }}>❯</span> npm test
          </Line>
          <div className="grid">
            <div className="transition-opacity duration-300 ease-out [grid-area:1/1] motion-safe:group-hover:opacity-0">
              <Line color={TUI_DARK_GRAY}>running 48…</Line>
              <Line>
                <BlockCursor />
              </Line>
            </div>
            <div className={`[grid-area:1/1] ${PRINTS}`}>
              <Line color={TUI_GREEN}>✓ 48 passed</Line>
              <Line>
                <span style={{ color: TUI_CYAN }}>alpha</span> <span style={{ color: TUI_GREEN }}>❯</span> <BlockCursor />
              </Line>
            </div>
          </div>
        </div>
      </div>
    </MiniTerminal>
  )
}

/**
 * Remote sessions: `shelbi remote connect devbox` gives this terminal to the
 * other machine's Shelbi, so the picture is that machine's own dashboard (its
 * project, pages and workspaces beside its orchestrator) in a terminal titled
 * with the command. On hover the orchestrator's next line prints.
 */
function RemoteVignette() {
  const nav = [
    { glyph: "💬", label: "Orchestrator" },
    { glyph: "📋", label: "Issues" },
    { glyph: "📖", label: "Documentation" },
    { glyph: "🚀", label: "Changelog" },
  ]
  return (
    <MiniTerminal title="shelbi remote connect devbox" bodyClassName="text-[9px]">
      <div className="flex">
        <div className="w-[44%] flex-none py-[6px]" style={{ borderRight: `1px solid ${TUI_DIVIDER}` }}>
          <Line color={TUI_CYAN} className="mb-[4px] px-[7px] font-semibold">
            api
          </Line>
          {nav.map((item, i) => (
            <Line
              key={item.label}
              color={i === 0 ? "var(--tui-sel-fg)" : TUI_GRAY}
              className={`mx-[3px] px-[4px] ${i === 0 ? "bg-[var(--tui-sel-bg)] font-semibold" : ""}`}
            >
              {item.glyph} {item.label}
            </Line>
          ))}
          <Line color={TUI_DARK_GRAY} className="mt-[8px] px-[7px]">
            — Workspaces —
          </Line>
          {["alpha", "bravo"].map((name) => (
            <Line key={name} color={TUI_GRAY} className="flex gap-[1ch] px-[7px]">
              <span className="motion-safe:animate-pulse" style={{ color: TUI_GREEN }}>
                ⏵
              </span>
              {name}
              <span className="ml-auto" style={{ color: TUI_DARK_GRAY }}>
                Developer
              </span>
            </Line>
          ))}
        </div>
        <div className="flex min-w-0 flex-1 flex-col justify-end p-[6px]">
          <Line>
            <span className="font-semibold">❯ How is it going?</span>
          </Line>
          <Line />
          <Line>
            <span style={{ color: TUI_GREEN }}>⏺ </span>Two agents are on it:
          </Line>
          <Line>{"  alpha: rate limits"}</Line>
          <Line>{"  bravo: audit log"}</Line>
          <Line color={TUI_GREEN} className={PRINTS}>
            {"  ✓ alpha is ready"}
          </Line>
          <Line />
          <Line>
            <span style={{ color: TUI_CYAN }}>❯ </span>
            <BlockCursor />
          </Line>
        </div>
      </div>
    </MiniTerminal>
  )
}

/**
 * Kanban TUI: the board (TO DO / IN PROGRESS / REVIEW, and DONE folded to a
 * strip — the real category labels, each in its `category_color()` accent) with
 * a few cards, TO DO visibly the fullest: a bold title over the workflow badge and,
 * once dispatched, the branch. On hover the top TO DO card, selected, slides
 * one column right, the way a task is pulled into IN PROGRESS.
 */
function KanbanVignette() {
  const columns: { label: string; color: string; cards: { title: string; branch?: string }[] }[] = [
    { label: "TO DO", color: TUI_BLUE, cards: [{ title: "API ratelimit" }, { title: "Mobile nav" }, { title: "Search paging" }] },
    { label: "IN PROGRESS", color: TUI_YELLOW, cards: [{ title: "Deploy staging", branch: "you/deploy-staging" }] },
    { label: "REVIEW", color: TUI_MAGENTA, cards: [{ title: "OAuth flow", branch: "you/oauth-flow" }] },
  ]
  return (
    <MiniTerminal title="shelbi · issues" bodyClassName="p-[8px]">
      <div className="flex gap-[6px] text-[8px] leading-tight">
        {columns.map((col, ci) => (
          <div key={col.label} className="min-w-0 flex-1">
            <div className="truncate font-semibold tracking-tight" style={{ color: col.color }}>
              {col.label} <span className="font-normal" style={{ color: TUI_DARK_GRAY }}>({col.cards.length})</span>
            </div>
            <div className="flex flex-col gap-[8px]">
              {col.cards.map((card, i) => {
                const selected = ci === 0 && i === 0
                return (
                  <div
                    key={card.title}
                    className={`overflow-hidden ${
                      selected
                        ? "relative z-10 transition-transform duration-300 ease-out motion-safe:group-hover:translate-x-[calc(100%_+_6px)]"
                        : ""
                    }`}
                    style={{ background: selected ? TUI_SEL_BG : undefined }}
                  >
                    <div className="truncate font-semibold" style={{ color: selected ? "var(--tui-sel-fg)" : TUI_FG }}>
                      {card.title}
                    </div>
                    <div className="truncate" style={{ color: TUI_DARK_GRAY }}>
                      <span className="px-[0.6em]" style={{ background: "var(--tui-workflow-badge-bg)", color: "var(--tui-workflow-badge-fg)" }}>
                        app
                      </span>
                      {card.branch ? ` ⎇ ${card.branch}` : null}
                    </div>
                  </div>
                )
              })}
            </div>
          </div>
        ))}
        <div className="w-[3ch] flex-none text-center font-semibold" style={{ color: TUI_GREEN }}>
          {[..."DONE"].map((letter) => (
            <div key={letter}>{letter}</div>
          ))}
          <div className="mt-[1.25em] font-normal" style={{ color: TUI_DARK_GRAY }}>
            (6)
          </div>
        </div>
      </div>
    </MiniTerminal>
  )
}

/** A sidebar workspace row: `⏵` and its agent while it works, `·` and `idle` while it doesn't. */
function WorkspaceLine({ name, agent, className = "" }: { name: string; agent?: string; className?: string }) {
  return (
    <div className={`flex items-center gap-1.5 pl-2 ${className}`}>
      {agent ? (
        <span className="w-[1ch] motion-safe:animate-pulse" style={{ color: TUI_GREEN }}>
          ⏵
        </span>
      ) : (
        <span className="w-[1ch] text-center" style={{ color: TUI_DARK_GRAY }}>
          ·
        </span>
      )}
      <span style={{ color: TUI_GRAY }}>{name}</span>
      <span className="ml-auto" style={{ color: TUI_DARK_GRAY }}>
        {agent ?? "idle"}
      </span>
    </div>
  )
}

/**
 * Workers on any machine: the sidebar's `— Workspaces —` section with `▾ hub`
 * / `▾ devbox` groups, each holding workspace rows with the real `⏵` (working,
 * green) / `·` (idle) badge. A working worker's badge pulses; on hover bravo
 * picks up a task, idle to Developer.
 */
function MachinesVignette() {
  const layer = "transition-opacity duration-300 ease-out [grid-area:1/1]"
  return (
    <MiniTerminal title="shelbi · workspaces">
      <div className="text-[11px] leading-tight">
        <div className="mb-1.5" style={{ color: TUI_DARK_GRAY }}>
          — Workspaces —
        </div>
        <div style={{ color: TUI_GRAY }}>▾ hub</div>
        <WorkspaceLine name="alpha" agent="Developer" />
        <div className="grid">
          <WorkspaceLine name="bravo" className={`${layer} motion-safe:group-hover:opacity-0`} />
          <WorkspaceLine name="bravo" agent="Developer" className={`${layer} opacity-0 motion-safe:group-hover:opacity-100`} />
        </div>
        <div style={{ color: TUI_GRAY }}>▾ devbox</div>
        <WorkspaceLine name="charlie" agent="Reviewer" />
        <WorkspaceLine name="delta" />
      </div>
    </MiniTerminal>
  )
}

/**
 * Review flow: the review panel that takes the sidebar's place
 * (`crates/shelbi-tui/src/review_panel.rs`) — a square back button with the
 * `Ready for review` status (cyan) beside it, the task, its worktree folder and
 * branch, the views (🤓 Reviewer active, 🔀 View Diff, ✍️ Edit in Vim, 🌐 Open
 * Browser), then green Approve and red Reject on one line. At rest Reviewer
 * holds the nav selection (white on the selection fill). On hover the selection
 * moves to Approve, which fills green (reverse-video, the panel's selected
 * action) and then the line flips to the yellow `⠋ merging PR…` spinner the
 * panel shows while the gated PR merge runs — only states the real panel has.
 * Every animated layer is `motion-safe:` gated, so `prefers-reduced-motion` gets
 * the still resting panel.
 */
function ReviewVignette() {
  // The view-switcher entries, in the real panel's order. The reviewer's session
  // is the active (and initially selected) view.
  const nav = [
    { glyph: "🤓", label: "Reviewer" },
    { glyph: "🔀", label: "View Diff" },
    { glyph: "✍️", label: "Edit in Vim" },
    { glyph: "🌐", label: "Open Browser" },
  ]
  return (
    <MiniTerminal title="shelbi · review">
      <div className="text-[11px] leading-tight">
        <div className="mb-[10px] flex items-center gap-[2ch]">
          {/* Square back button — arrow only, no label. */}
          <span className="inline-flex h-[24px] w-[5ch] items-center justify-center" style={{ background: TUI_SEL_BG, color: TUI_GRAY }}>
            ←
          </span>
          <span className="font-semibold" style={{ color: TUI_CYAN }}>
            Ready for review
          </span>
        </div>
        <div className="truncate font-semibold" style={{ color: "var(--tui-sel-fg)" }}>
          Wire up OAuth
        </div>
        <div className="mt-1.5 truncate" style={{ color: TUI_GRAY }}>
          📁 .../.shelbi/wt/review
        </div>
        <div className="mb-2 truncate" style={{ color: TUI_GRAY }}>
          <span className="inline-block w-[2ch]">⎇</span> you/oauth-flow
        </div>
        {/* View-switcher nav block: the selection fill on the active row, one
            cell in from the panel's edges. */}
        <div className="-mx-1.5 flex flex-col">
          {nav.map((item, i) => {
            const active = i === 0
            return (
              <div key={item.label} className="relative px-1.5 py-0.5">
                {active && (
                  <span
                    className="absolute inset-0 transition-opacity duration-300 ease-out motion-safe:group-hover:opacity-0"
                    style={{ background: TUI_SEL_BG }}
                  />
                )}
                {active ? (
                  <span className="relative whitespace-nowrap font-semibold text-[color:var(--tui-sel-fg)] transition-colors duration-300 ease-out motion-safe:group-hover:text-[color:var(--tui-cyan)]">
                    {item.glyph} {item.label}
                  </span>
                ) : (
                  <span className="relative whitespace-nowrap" style={{ color: TUI_GRAY }}>
                    {item.glyph} {item.label}
                  </span>
                )}
              </div>
            )
          })}
        </div>
        {/* The actions, one line. Approve: rest (flat green) → selected (green
            reverse-video) → the yellow "merging PR…" spinner in the whole
            line's place, layered and crossfaded on hover. Each overlay is
            opaque so it fully covers the beat beneath it. */}
        <div className="relative mt-2.5 flex gap-[4ch] whitespace-nowrap">
          <span className="relative" style={{ color: TUI_GREEN }}>
            ✅ Approve
            <span
              className="absolute inset-0 font-semibold opacity-0 motion-safe:group-hover:[animation:reviewApprovePress_2.4s_ease-in-out_forwards]"
              style={{ background: TUI_GREEN, color: TUI_BG }}
            >
              ✅ Approve
            </span>
          </span>
          <span style={{ color: TUI_RED }}>❌ Reject</span>
          <span
            className="absolute inset-0 font-semibold opacity-0 motion-safe:group-hover:[animation:reviewMerging_2.4s_ease-in-out_forwards]"
            style={{ background: TUI_BG, color: TUI_YELLOW }}
          >
            ⠋ merging PR…
          </span>
        </div>
      </div>
    </MiniTerminal>
  )
}

/**
 * Plain-file state: the on-disk tree — `tasks/*.md` and `workflows/*.yaml`
 * under `.shelbi/`, drawn with box-drawing connectors. A faint selection bar
 * sits on the first task and steps down a row on hover.
 */
function FileTreeVignette() {
  const ROW = 16 // px per row; the selection bar and translate step use it
  const selIndex = 2 // the first task file
  const lines = [
    { text: ".shelbi/", dir: true },
    { text: "├ tasks/", dir: true },
    { text: "│ ├ deploy-staging-env.md", dir: false },
    { text: "│ └ wire-up-oauth-flow.md", dir: false },
    { text: "└ workflows/", dir: true },
    { text: "  ├ site.yaml", dir: false },
    { text: "  └ app.yaml", dir: false },
  ]
  return (
    <MiniTerminal title="you@hub — .shelbi">
      <div className="relative text-[11px]">
        <div
          className="absolute inset-x-0 rounded-[3px] transition-transform duration-300 ease-out motion-safe:group-hover:translate-y-[16px]"
          style={{ height: ROW, top: selIndex * ROW, background: TUI_SEL_BG }}
        />
        <div className="relative">
          {lines.map((l) => (
            <div
              key={l.text}
              className="overflow-hidden whitespace-nowrap"
              style={{ height: ROW, lineHeight: `${ROW}px`, color: l.dir ? TUI_DARK_GRAY : TUI_FG }}
            >
              {l.text}
            </div>
          ))}
        </div>
      </div>
    </MiniTerminal>
  )
}

/**
 * Open source: a single centered mark on a plain `--tui-bg` frame (no terminal
 * title bar or traffic lights), with a small "MIT licensed" caption in the mono
 * style beneath it. The mark is the OSI "keyhole" logo (pulled from the
 * project's Figma file, node `2054:2`), drawn in the neutral `--tui-gray`/
 * `--tui-fg` palette via `currentColor` so it inverts with the light/dark
 * toggle for free. On hover the mark brightens from gray to full foreground;
 * the effect is gated behind `motion-safe:` so `prefers-reduced-motion` gets a
 * still, legible mark.
 */
function OpenSourceVignette() {
  return (
    <div
      aria-hidden="true"
      className="flex min-h-[132px] flex-col items-center justify-center gap-1.5 overflow-hidden rounded-md border shadow-sm transition-shadow duration-200 group-hover:shadow-md"
      style={{ borderColor: CHROME_BAR_BORDER, background: TUI_BG }}
    >
      <span className="text-[color:var(--tui-gray)] transition-colors duration-200 motion-safe:group-hover:text-[color:var(--tui-fg)]">
        <svg width={36} height={36} viewBox="0 0 32 32" fill="none" stroke="currentColor" strokeWidth={1.5}>
          <path d="M2.80591 23.1355C4.37734 26.0412 6.86154 28.3427 9.86785 29.6893C10.1199 29.8022 10.4122 29.6789 10.5166 29.4232L13.9432 21.0351C14.0476 20.7794 13.9235 20.4897 13.6797 20.36C12.8252 19.9053 12.1196 19.2074 11.6557 18.3495C11.1121 17.3444 10.9339 16.1819 11.1513 15.0601C11.3687 13.9384 11.9684 12.9267 12.8481 12.1975C13.7279 11.4683 14.8332 11.0667 15.9759 11.0611C17.1185 11.0555 18.2277 11.4463 19.1145 12.1669C20.0014 12.8874 20.6109 13.8932 20.8393 15.0128C21.0677 16.1324 20.9008 17.2965 20.3671 18.3069C19.9116 19.1693 19.2128 19.8741 18.3628 20.3371C18.1203 20.4692 17.999 20.7601 18.1059 21.0147L21.6143 29.369C21.7213 29.6236 22.0148 29.744 22.2657 29.6287C25.2587 28.2527 27.7203 25.9271 29.2632 23.0062C30.8842 19.9377 31.391 16.402 30.6973 13.0018C30.0036 9.60146 28.1524 6.54687 25.4591 4.35846C22.7658 2.17005 19.397 0.983213 15.9267 1.00018C12.4564 1.01715 9.09933 2.23686 6.42753 4.4515C3.75572 6.66614 1.93447 9.73868 1.27409 13.1456C0.61371 16.5525 1.15506 20.083 2.80591 23.1355Z" />
        </svg>
      </span>
      <span className="font-mono text-[10px] tracking-wide" style={{ color: TUI_GRAY }}>
        MIT licensed
      </span>
    </div>
  )
}

// The section leads with the two headline features. "Attach from anywhere" had a
// card of its own until they said the same: a worker's session from any page, and
// from any machine. The rest are in the order that keeps two and three columns
// about the same height.
const FEATURES: Feature[] = [
  {
    label: "Panes",
    body: "Split any page right or down and put a shell, your editor, a coding CLI or another agent beside it. Each page keeps its own splits, and they come back still running after a restart.",
    href: "/docs/concepts/panes",
    vignette: <PanesVignette />,
    desktop: <DesktopPanesVignette />,
    place: "top",
  },
  {
    label: "Remote sessions",
    body: "Open a project on another machine over SSH and work in it from this terminal. Its agents keep running when the connection drops, and you land back where you were. Tailscale can find the machine for you.",
    desktopBody:
      "Connect to another machine over SSH and its projects open as tabs, as if they were here. Shells open there too and survive a dropped connection. The app can install Shelbi for you, and Tailscale can find the machine.",
    href: "/docs/concepts/remote-sessions",
    vignette: <RemoteVignette />,
    desktop: <DesktopRemoteVignette />,
    place: "top",
  },
  {
    label: "Review flow",
    body: "Finished tasks land in the review column and wait for you. Assign a review agent to any column to hold every task to the same bar.",
    vignette: <ReviewVignette />,
    desktop: <DesktopReviewVignette />,
    place: "bottom",
  },
  {
    label: "Plain-file state",
    body: "Tasks are markdown and workflows are YAML, stored in your repo. No database, no cloud, just files you can read, grep, and commit.",
    vignette: <FileTreeVignette />,
    desktop: <DesktopTaskFileVignette />,
    place: "top",
  },
  {
    label: "Kanban TUI",
    body: "Every task is a card on a board in your terminal, so status is on screen instead of in your head.",
    vignette: <KanbanVignette />,
    desktop: <DesktopKanbanVignette />,
    desktopLabel: "Kanban board",
    desktopBody: "Every task is a card on a board, so status is on screen instead of in your head.",
    place: "top",
  },
  {
    label: "Workers on any machine",
    body: "Any box you can SSH into can take tasks. If it has git and an agent CLI, it's a worker.",
    vignette: <MachinesVignette />,
    desktop: <DesktopMachinesVignette />,
    place: "bottom",
  },
  {
    label: "Open source",
    body: "The whole system is MIT licensed on GitHub. You can read every line that runs on your machines.",
    vignette: <OpenSourceVignette />,
    place: "bottom",
  },
]

export function FeatureGrid() {
  return (
    <section aria-labelledby="feature-grid-heading" className="border-t border-gray-4">
      <div className="mx-auto w-full max-w-6xl px-4 py-6 lg:px-6 lg:py-8">
        <h2
          id="feature-grid-heading"
          className="font-sans text-4xl font-semibold tracking-tight text-fg"
        >
          Features
        </h2>
        <dl className="mt-5 gap-5 columns-1 sm:columns-2 lg:columns-3">
          {FEATURES.map((feature) => {
            // A per-client string or vignette swaps with the switch; one both
            // clients share renders once.
            const pick = (tui: ReactNode, desktop: ReactNode | undefined) =>
              desktop === undefined ? tui : <ClientVariant tui={tui} desktop={desktop} />
            const label = pick(feature.label, feature.desktopLabel)
            const copy = (
              <>
                <dt className="font-semibold text-fg">
                  {feature.href ? (
                    <Link href={feature.href} className="hover:underline">
                      {label}
                    </Link>
                  ) : (
                    label
                  )}
                </dt>
                <dd className="mt-1 leading-relaxed text-gray-7">{pick(feature.body, feature.desktopBody)}</dd>
              </>
            )
            const vignette = pick(feature.vignette, feature.desktop)
            return (
              <div
                key={feature.label}
                className="group mb-5 break-inside-avoid rounded-xl border border-gray-4 bg-gray-1 p-5 transition duration-200 ease-out hover:border-gray-5 hover:shadow-md motion-safe:hover:-translate-y-1"
              >
                {feature.place === "top" ? (
                  <>
                    <div className="mb-4">{vignette}</div>
                    {copy}
                  </>
                ) : (
                  <>
                    {copy}
                    <div className="mt-4">{vignette}</div>
                  </>
                )}
              </div>
            )
          })}
        </dl>
      </div>
    </section>
  )
}
