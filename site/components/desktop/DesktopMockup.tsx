import type { CSSProperties, ReactNode } from "react"
import {
  ArrowLeftIcon,
  ArrowsRightLeftIcon,
  BoltIcon,
  BookOpenIcon,
  BoltSlashIcon,
  ChatBubbleOvalLeftEllipsisIcon,
  CheckIcon,
  ChevronUpDownIcon,
  Cog6ToothIcon,
  CommandLineIcon,
  EllipsisVerticalIcon,
  FolderIcon,
  FunnelIcon,
  MagnifyingGlassIcon,
  MegaphoneIcon,
  PencilSquareIcon,
  PlusIcon,
  RectangleStackIcon,
  RocketLaunchIcon,
  ServerStackIcon,
  UserIcon,
  XMarkIcon,
} from "@heroicons/react/24/outline"
import {
  branchUser,
  ClaudeCodePane,
  type AppState,
  type Card,
  type Category,
  type ChatLine,
  type Column,
  type ShellLine,
} from "../KanbanMockup"
import { Sliding, type Rect } from "./slide"
import { FigmaIcon, SmallGlyph, StatusGlyph, type FigmaIconKind, type StatusKind } from "./DesktopIcons"

/**
 * The Shelbi desktop app (`desktop/`, gpui) redrawn in HTML for the site's
 * Desktop illustrations. It renders the same `AppState` scenarios the TUI
 * mockups take (`KanbanMockup`), so one story drives both clients, and draws
 * them the way the desktop app does. Every label, glyph, shortcut, size and
 * color here comes from `desktop/src` (and was checked against its
 * `--visual-figma` reference frames):
 *
 * - the window (`theme/card.rs`): one color, the sidebar's, from edge to
 *   edge, and the pane that has the keyboard lifted off it as a rounded card
 *   in the canvas color, 8pt in from the window's sides and bottom;
 * - its tab bar (`views/tab_bar.rs`), 52pt with no fill or rule of its own:
 *   the traffic lights, the machine switcher (`views/machine_switcher.rs`,
 *   once a remote machine is connected), a fully rounded pill per open
 *   project (its green dot and name, the shown one on the canvas color), a
 *   shell's tab (the terminal mark for its dot), then the `+`;
 * - the sidebar (`views/sidebar.rs`) under it: the 58pt header row (the
 *   project's name, then the Search / Toggle sidebar buttons), the nav
 *   (Orchestrator ⌘O, Issues ⌘I, Documentation ⌘D, Changelog ⌘L),
 *   Workspaces (grouped by machine when there are several), Ready for
 *   review / Queued for review (each numbered row ⌃1 to ⌃9), and the
 *   footer's Settings and Send Feedback buttons over the Zen pill;
 * - the panes (`panes/`): each with the same 52pt header (icon, title,
 *   details, buttons, ⋮), 8pt apart when a page is split, the one with the
 *   keyboard on the card ({@link DesktopPanes});
 * - the Issues board (`views/issues.rs`): `Filter:` and the workflow and
 *   workspace chips, Search and New issue in its header, 272pt columns under
 *   status headings, cards with a title, the first paragraph, the workflow
 *   badge and branch, and the key-hint footer;
 * - the Orchestrator and Workspace terminals (`views/session_view.rs`): the
 *   Claude Code session inset 16 / 12pt under the runner's name (the
 *   provider switcher), in the desktop terminal's colors;
 * - the Workspace task panel in the sidebar's place (`views/task_panel.rs`);
 * - the command palette (`views/palette.rs`).
 *
 * Sizes are the app's points, scaled by the `--u` custom property (one
 * point, as a length) that each embedding sets with {@link desktopScale}, so
 * a whole window shrinks to fit its slot with pure CSS: no layout pass, no
 * hydration mismatch. Colors are the `--dt-*` variables in `app/globals.css`
 * (the app's dark and light palettes, swapped by the site's theme).
 */

// ── Units, type, color ────────────────────────────────────────────────

/** `n` desktop points, as a CSS length scaled by the embedding's `--u`. */
export const u = (n: number) => `calc(${n} * var(--u))`

/**
 * The `--u` custom property for a window `width` points wide: one point is
 * `max` px when there is room, shrinking to fit the viewport (less `gutter`
 * px) down to `min` px, below which the embedding scrolls or crops.
 */
export function desktopScale({
  width,
  max,
  min = max,
  gutter = 48,
}: {
  width: number
  max: number
  min?: number
  gutter?: number
}): CSSProperties {
  const fit = `calc((100vw - ${gutter}px) / ${width})`
  return { ["--u" as string]: min === max ? `${max}px` : `clamp(${min}px, ${fit}, ${max}px)` }
}

/** The desktop's text styles (`theme/style.rs` `Type`, Geist): size / line / weight. */
const TYPES = {
  heading: [20, 28, 700],
  base: [14, 18, 400],
  baseMedium: [14, 18, 500],
  baseSemibold: [14, 18, 600],
  small: [13, 18, 400],
  smallMedium: [13, 18, 500],
  xsmall: [12, 16, 400],
  xsmallMedium: [12, 16, 500],
  xsmallSemibold: [12, 16, 600],
} as const
export type DesktopType = keyof typeof TYPES

export function type(name: DesktopType): CSSProperties {
  const [size, line, weight] = TYPES[name]
  return { fontSize: u(size), lineHeight: u(line), fontWeight: weight }
}

/** The palette roles (`theme/palette.rs`), as `--dt-*` variables. */
export const C = {
  canvas: "var(--dt-canvas)",
  sidebar: "var(--dt-sidebar)",
  card: "var(--dt-card)",
  raised: "var(--dt-raised)",
  toolbar: "var(--dt-toolbar)",
  fill: "var(--dt-fill)",
  fillActive: "var(--dt-fill-active)",
  selection: "var(--dt-selection)",
  search: "var(--dt-search)",
  divider: "var(--dt-divider)",
  dividerStrong: "var(--dt-divider-strong)",
  inputBorder: "var(--dt-input-border)",
  fg: "var(--dt-fg)",
  loud: "var(--dt-loud)",
  muted: "var(--dt-muted)",
  icon: "var(--dt-icon)",
  buttonIcon: "var(--dt-button-icon)",
  accent: "var(--dt-accent)",
  cyan: "var(--dt-icon-cyan)",
  green: "var(--dt-icon-green)",
  yellow: "var(--dt-icon-yellow)",
  purple: "var(--dt-icon-purple)",
  success: "var(--dt-success)",
  zen: "var(--dt-zen)",
  successLabel: "var(--dt-success-label)",
  dangerFill: "var(--dt-danger-fill)",
  dangerLabel: "var(--dt-danger-label)",
  selectFill: "var(--dt-select-fill)",
  selectLabel: "var(--dt-select-label)",
  link: "var(--dt-link)",
  focusRing: "var(--dt-focus-ring)",
  focusGlow: "var(--dt-focus-glow)",
  badgeBg: "var(--dt-badge-bg)",
  badgeFg: "var(--dt-badge-fg)",
  scrim: "var(--dt-scrim)",
} as const

/** The quiet glyph color: `icon/primary` at 60% (`sidebar.rs` `quiet_glyph`). */
const QUIET = "color-mix(in srgb, var(--dt-icon) 60%, transparent)"

/** `shadow/raised card` (cards; the light nav chip). */
const RAISED_SHADOW =
  "0 4px 2px var(--dt-shadow), 0 11px 0 -8px var(--dt-shadow), 0 3px 0 -1px var(--dt-shadow), 0 0 0 1px var(--dt-shadow-ring)"
/** The keyboard's board card: the 1pt focus ring and its 4pt glow. */
const FOCUS_SHADOW = `0 0 0 ${u(1)} ${C.focusRing}, 0 0 0 ${u(4)} ${C.focusGlow}`

const SANS = "var(--font-sans)"

/** A Heroicon (24/outline, drawn at 20pt as the app's are). */
type HeroIcon = typeof PlusIcon
function Hi({ icon: Icon, size = 20, color }: { icon: HeroIcon; size?: number; color?: string }) {
  return <Icon aria-hidden="true" style={{ width: u(size), height: u(size), flex: "none", color }} />
}

/** A sidebar hotkey (`style::hotkey`): each key 2pt apart, X-Small, in the icon color, 4pt either side. */
export function Hotkey({ chord }: { chord: string }) {
  const keys = [...chord]
  return (
    <span
      style={{ display: "inline-flex", flex: "none", alignItems: "center", gap: u(2), padding: `0 ${u(4)}`, ...type("xsmall"), color: C.icon }}
    >
      {keys.map((k, i) => (
        <span key={i}>{k}</span>
      ))}
    </span>
  )
}

/** A board category as the desktop draws it: its glyph and color (`style::status_glyph_for`). */
export const STATUS: Record<Category, { kind: StatusKind; color: string; panelColor: string; label: string }> = {
  gray: { kind: "backlog", color: C.icon, panelColor: C.icon, label: "backlog" },
  blue: { kind: "todo", color: C.icon, panelColor: C.icon, label: "to do" },
  // In progress is `icon/select` on the board, `icon/cyan` in the task panels.
  yellow: { kind: "in-progress", color: C.accent, panelColor: C.cyan, label: "in progress" },
  magenta: { kind: "review", color: C.purple, panelColor: C.purple, label: "review" },
  green: { kind: "done", color: C.green, panelColor: C.green, label: "done" },
  darkgray: { kind: "canceled", color: C.muted, panelColor: C.muted, label: "canceled" },
}

// ── Window ────────────────────────────────────────────────────────────

const TRAFFIC = ["#ff5f57", "#febc2e", "#28c840"]

// ── Tab bar ───────────────────────────────────────────────────────────

/**
 * One tab in the window's tab bar (`tab_bar.rs` `Tab`): a project's (its
 * green dot, `icon_green`, since a tab's project is always loaded) or, with
 * `shell`, a login shell's (the terminal mark in the dot's place, the
 * shell's name for its label).
 */
export type WindowTab = { label: string; shell?: boolean }

/** The bar's height (`TITLEBAR_H`); the traffic lights and pills center 28pt down. */
const TITLEBAR_H = 52
/** Where the bar's contents start, past the traffic lights (`LEAD_X`). */
const LEAD_X = 101
/** The panes' room from the window's edges and from each other (`theme/card.rs` `EDGE`, `GAP`). */
export const EDGE = 8
/** The panes' top: the bar, then 4pt (`card.rs` `TOP`). */
export const PANE_TOP = TITLEBAR_H + 4
/** The sidebar's (or a task panel's) width. */
export const SIDEBAR_W = 280
/** The main area's left edge: the window's edge, the sidebar, the gap. */
export const MAIN_X = EDGE + SIDEBAR_W + EDGE
/** Every pane's header (`panes/header.rs`). */
export const PANE_HEADER_H = 52

/** `desktop/assets/icons/menu/circle-solid.svg`: a project tab's 16pt dot. */
function TabDot() {
  return (
    <svg viewBox="0 0 16 16" aria-hidden="true" style={{ width: u(16), height: u(16), flex: "none", color: C.green }}>
      <circle cx="8" cy="8" r="5.3" fill="currentColor" />
    </svg>
  )
}

/** `desktop/assets/icons/menu/command-line.svg`: a shell tab's 16pt mark, in `gray`. */
function TabShellMark() {
  return (
    <svg viewBox="0 0 16 16" aria-hidden="true" style={{ width: u(16), height: u(16), flex: "none", color: C.icon }}>
      <g transform="scale(0.666667)">
        <path
          fill="none"
          stroke="currentColor"
          strokeWidth={1.875}
          strokeLinecap="round"
          strokeLinejoin="round"
          d="m6.75 7.5 3 2.25-3 2.25m4.5 0h3m-9 8.25h13.5A2.25 2.25 0 0 0 21 18V6a2.25 2.25 0 0 0-2.25-2.25H5.25A2.25 2.25 0 0 0 3 6v12a2.25 2.25 0 0 0 2.25 2.25Z"
        />
      </g>
    </svg>
  )
}

/**
 * The machine switcher's button (`machine_switcher.rs`): 28pt, the machine's
 * status dot, its name, `chevron-up-down`; filled only while `open`.
 */
export function MachineSwitcher({ name, open }: { name: string; open?: boolean }) {
  return (
    <span
      style={{
        display: "flex",
        flex: "none",
        alignItems: "center",
        gap: u(4),
        height: u(28),
        marginTop: u(10),
        padding: `0 ${u(4)}`,
        borderRadius: u(6),
        background: open ? "var(--dt-depth-20)" : undefined,
        ...type("baseMedium"),
        color: C.fg,
      }}
    >
      <span style={{ display: "flex", justifyContent: "center", width: u(20) }}>
        <TabDot />
      </span>
      {name}
      <Hi icon={ChevronUpDownIcon} color={C.icon} />
    </span>
  )
}

/**
 * The window's tab bar (`tab_bar.rs` `render`): on the window's own color,
 * past the traffic lights' room, the machine switcher (with `machine`), then
 * each tab's 40pt pill 8pt from the next (12pt in, its 16pt dot, 8pt, its
 * name in Base Medium, 16pt out), the selected one on the canvas color, then
 * the `+`.
 */
export function TabBar({
  tabs,
  selected,
  machine,
  switcherOpen,
}: {
  tabs: WindowTab[]
  selected: number
  machine?: string
  switcherOpen?: boolean
}) {
  return (
    <div
      aria-hidden="true"
      style={{ display: "flex", flex: "none", alignItems: "flex-start", height: u(TITLEBAR_H), paddingLeft: u(LEAD_X), boxSizing: "border-box" }}
    >
      {machine ? (
        <span style={{ display: "flex", flex: "none", marginRight: u(4) }}>
          <MachineSwitcher name={machine} open={switcherOpen} />
        </span>
      ) : null}
      {tabs.map((tab, i) => (
        <span
          key={tab.label}
          style={{
            display: "flex",
            alignItems: "center",
            flex: "0 1 auto",
            gap: u(8),
            height: u(40),
            minWidth: 0,
            maxWidth: u(240),
            margin: `${u(8)} ${u(4)} 0`,
            padding: `0 ${u(16)} 0 ${u(12)}`,
            boxSizing: "border-box",
            borderRadius: u(20),
            background: i === selected ? C.canvas : undefined,
            boxShadow: i === selected ? "var(--dt-chip-shadow)" : undefined,
            ...type("baseMedium"),
            color: i === selected ? C.loud : C.fg,
          }}
        >
          {tab.shell ? <TabShellMark /> : <TabDot />}
          <span style={{ minWidth: 0, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>{tab.label}</span>
        </span>
      ))}
      <span style={{ display: "flex", flex: "none", alignItems: "center", justifyContent: "center", width: u(48), height: u(48), marginTop: u(4) }}>
        <Hi icon={PlusIcon} color={C.icon} />
      </span>
    </div>
  )
}

/**
 * The tabs a full window shows: the window's project (selected, its name
 * the sidebar's header says), another open project, and a login shell's
 * tab (`zsh`, which the New tab's Open Shell opens).
 */
export function windowTabs(project: string): WindowTab[] {
  return [{ label: project }, { label: "website" }, { label: "zsh", shell: true }]
}

/** The macOS traffic lights: 14pt each, 9pt apart, centered 28pt down. */
export function TrafficLights() {
  return (
    <div aria-hidden="true" style={{ position: "absolute", top: u(21), left: u(21), display: "flex", gap: u(9) }}>
      {TRAFFIC.map((c) => (
        <span
          key={c}
          style={{ width: u(14), height: u(14), borderRadius: "50%", background: c, boxShadow: "inset 0 0 0 0.5px rgba(0,0,0,0.25)" }}
        />
      ))}
    </div>
  )
}

/**
 * The window: rounded corners, one color, the `titlebar` across its top (a
 * {@link TabBar}, or an editor's own header, which takes the bar's place),
 * then the leading column (the sidebar or a task panel) and the main area,
 * 8pt in from the window's sides and bottom and 8pt apart. `width` omitted
 * fills the slot (the editor mockups are fluid, as the app's layouts are).
 */
export function DesktopWindow({
  width,
  height,
  titlebar,
  leading,
  children,
  overlay,
  label,
}: {
  width?: number
  height: number
  titlebar: ReactNode
  leading?: ReactNode
  children: ReactNode
  overlay?: ReactNode
  label: string
}) {
  return (
    <div
      role="img"
      aria-label={label}
      style={{
        position: "relative",
        display: "flex",
        flexDirection: "column",
        width: width === undefined ? "100%" : u(width),
        height: u(height),
        borderRadius: u(16),
        overflow: "hidden",
        background: C.sidebar,
        color: C.fg,
        fontFamily: SANS,
        ...type("base"),
        boxShadow: "0 24px 48px rgba(0,0,0,0.35), 0 0 0 1px var(--dt-window-edge)",
        WebkitFontSmoothing: "antialiased",
      }}
    >
      {titlebar}
      <div style={{ display: "flex", flex: 1, minHeight: 0, gap: u(EDGE), padding: `${u(PANE_TOP - TITLEBAR_H)} ${u(EDGE)} ${u(EDGE)}` }}>
        {leading}
        <div style={{ position: "relative", display: "flex", flexDirection: "column", flex: 1, minWidth: 0 }}>{children}</div>
      </div>
      {overlay}
      <TrafficLights />
    </div>
  )
}

// ── Panes ─────────────────────────────────────────────────────────────

/** The card the keyboard's pane is (`theme/card.rs`): the canvas, 12pt corners, the raised drops. */
export const CARD: CSSProperties = { borderRadius: u(12), background: C.canvas, boxShadow: "var(--dt-chip-shadow)" }

/** A pane's ⋮ (Split Right, Split Down, Zoom, Equalize, Close). */
export function PaneMenuButton() {
  return (
    <span style={{ display: "flex", flex: "none", alignItems: "center", justifyContent: "center", width: u(28), height: u(28) }}>
      <Hi icon={EllipsisVerticalIcon} color={C.buttonIcon} />
    </span>
  )
}

/**
 * The header every pane has (`panes/header.rs`): 52pt, the view's icon and
 * title from 16pt in, its details, then its buttons and the ⋮. An agent's
 * pane leads with `runner` instead, the provider switcher.
 */
export function PaneHeader({
  icon,
  title,
  runner,
  details,
  buttons,
}: {
  icon?: HeroIcon
  title?: string
  runner?: string
  details?: ReactNode
  buttons?: ReactNode
}) {
  return (
    <div style={{ display: "flex", flex: "none", alignItems: "center", gap: u(8), height: u(PANE_HEADER_H), padding: `0 ${u(12)} 0 ${u(runner ? 20 : 16)}`, boxSizing: "border-box", whiteSpace: "nowrap" }}>
      {icon ? <Hi icon={icon} color={C.icon} /> : null}
      {title ? <span style={{ ...type("baseSemibold"), color: C.loud }}>{title}</span> : null}
      {runner ? (
        <span style={{ display: "flex", alignItems: "center", gap: u(7), ...type("baseMedium"), color: C.loud }}>
          {runner}
          <Hi icon={ChevronUpDownIcon} color={C.icon} />
        </span>
      ) : null}
      {details}
      <span style={{ flex: 1 }} />
      {buttons}
      <PaneMenuButton />
    </div>
  )
}

/** One pane in the main area: where it is (in points, from the area's corner), its header and its body. */
export type DesktopPane = { key: string; rect: Rect; header: ReactNode; body: ReactNode }

/** `width` × `height` split right in two, 8pt apart, as Split Right lays a page out. */
export function splitRight(width: number, height: number): [Rect, Rect] {
  const w = (width - EDGE) / 2
  return [
    { x: 0, y: 0, w, h: height },
    { x: w + EDGE, y: 0, w, h: height },
  ]
}

/**
 * The main area's panes. One card stands behind the pane at `focused` (the
 * one with the keyboard) and slides there when the focus moves, in half a
 * selection's time (`card.rs` `SLIDE_SHARE`); the others lie flat on the
 * window's color. The line under the header is on the card alone.
 */
export function DesktopPanes({ panes, focused = 0 }: { panes: DesktopPane[]; focused?: number }) {
  return (
    <div style={{ position: "relative", flex: 1, minHeight: 0 }}>
      <Sliding rect={panes[focused].rect} share={0.5} style={CARD}>
        <div style={{ position: "absolute", left: 0, right: 0, top: u(PANE_HEADER_H - 1), height: u(1), background: C.sidebar }} />
      </Sliding>
      {panes.map((pane) => (
        <div
          key={pane.key}
          style={{ position: "absolute", left: u(pane.rect.x), top: u(pane.rect.y), width: u(pane.rect.w), height: u(pane.rect.h), display: "flex", flexDirection: "column", overflow: "hidden", borderRadius: u(12) }}
        >
          {pane.header}
          {pane.body}
        </div>
      ))}
    </div>
  )
}

/** An opacity layer for the hero's loop-boundary fade: the contents fade, the surfaces stay. */
function fadeStyle(opacity?: number): CSSProperties {
  return opacity === undefined ? {} : { opacity, transition: "opacity 500ms ease" }
}

// ── Sidebar ───────────────────────────────────────────────────────────

/** A 32pt toolbar button (the header row's and the footer's). */
function ToolbarButton({ children }: { children: ReactNode }) {
  return (
    <span
      style={{ display: "flex", alignItems: "center", justifyContent: "center", width: u(32), height: u(32), borderRadius: u(8), color: C.buttonIcon, flex: "none" }}
    >
      {children}
    </span>
  )
}

/**
 * A leading column's 58pt header row (`sidebar.rs` `header_row`): `lead` from
 * `padLeft`, then Search (where the column has it) and Toggle sidebar, 4pt
 * apart, 8pt from the right edge.
 */
function HeaderRow({ lead, padLeft, search = true }: { lead: ReactNode; padLeft: number; search?: boolean }) {
  return (
    <div style={{ display: "flex", flex: "none", alignItems: "center", gap: u(4), height: u(58), paddingLeft: u(padLeft), paddingRight: u(8) }}>
      <div style={{ display: "flex", alignItems: "center", flex: 1, minWidth: 0 }}>{lead}</div>
      {search ? (
        <ToolbarButton>
          <Hi icon={MagnifyingGlassIcon} />
        </ToolbarButton>
      ) : null}
      <ToolbarButton>
        <FigmaIcon kind="sidebar" size={u(20)} />
      </ToolbarButton>
    </div>
  )
}

/** The footer: Settings and Send Feedback, then the Zen pill (always drawn; on or off). */
function SidebarFooter({ zen }: { zen: boolean }) {
  return (
    <div style={{ display: "flex", flexDirection: "column", flex: "none", gap: u(8), padding: u(8) }}>
      <div style={{ display: "flex", alignItems: "center", gap: u(4) }}>
        <ToolbarButton>
          <Hi icon={Cog6ToothIcon} />
        </ToolbarButton>
        <ToolbarButton>
          <Hi icon={MegaphoneIcon} />
        </ToolbarButton>
      </div>
      <div
        style={{
          display: "flex",
          alignItems: "center",
          justifyContent: "center",
          height: u(24),
          borderRadius: u(8),
          background: zen ? C.zen : C.fill,
          ...type("smallMedium"),
          color: zen ? C.success : C.fg,
        }}
      >
        {zen ? "Zen mode on" : "Zen mode off"}
      </div>
    </div>
  )
}

/**
 * The Navigation component's nav item: a fully rounded 34pt row, the icon,
 * the label, the hotkey; `current` wears the chip (`chip: false` leaves it to
 * a sliding one, {@link NavList}).
 */
export function NavItem({
  icon,
  label,
  chord,
  current,
  chip = true,
}: {
  icon: ReactNode
  label: string
  chord?: string
  current?: boolean
  chip?: boolean
}) {
  return (
    <div
      style={{
        position: "relative",
        display: "flex",
        flex: "none",
        alignItems: "center",
        gap: u(6),
        padding: `0 ${u(8)}`,
        height: u(NAV_ROW),
        borderRadius: u(NAV_ROW / 2),
        ...(current && chip ? CHIP : undefined),
        color: current ? C.loud : C.fg,
        fontWeight: current ? 500 : 400,
      }}
    >
      {icon}
      <span style={{ flex: 1, minWidth: 0, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>{label}</span>
      {chord ? <Hotkey chord={chord} /> : null}
    </div>
  )
}

/** A nav row's height, and the room between two. */
const NAV_ROW = 34
const NAV_GAP = 4
/** The selected row's chip (`style::nav_chip`). */
const CHIP: CSSProperties = { background: C.canvas, boxShadow: "var(--dt-chip-shadow)" }

type NavEntry = { icon: HeroIcon; label: string; chord: string }

/** Nav rows with the one chip that slides to the `current` row (-1: none). */
function NavList({ entries, current, width }: { entries: NavEntry[]; current: number; width: number }) {
  const chip = current < 0 ? null : { x: 0, y: current * (NAV_ROW + NAV_GAP), w: width, h: NAV_ROW }
  return (
    <div style={{ position: "relative", display: "flex", flexDirection: "column", flex: "none", gap: u(NAV_GAP) }}>
      <Sliding rect={chip} style={{ borderRadius: u(NAV_ROW / 2), ...CHIP }} />
      {entries.map((e, i) => (
        <NavItem key={e.label} icon={<Hi icon={e.icon} color={i === current ? C.accent : C.icon} />} label={e.label} chord={e.chord} current={i === current} chip={false} />
      ))}
    </div>
  )
}

/** The sidebar's pages, in their default order (`shelbi_core::nav`). */
const NAV: NavEntry[] = [
  { icon: ChatBubbleOvalLeftEllipsisIcon, label: "Orchestrator", chord: "⌘O" },
  { icon: RectangleStackIcon, label: "Issues", chord: "⌘I" },
  { icon: BookOpenIcon, label: "Documentation", chord: "⌘D" },
  { icon: RocketLaunchIcon, label: "Changelog", chord: "⌘L" },
]

/** A section header: the label, its count badge (review sections), the chevron. */
export function SectionHead({ label, count }: { label: string; count?: number }) {
  return (
    <div style={{ display: "flex", alignItems: "center", gap: u(4), padding: `${u(8)} ${u(8)} ${u(4)}` }}>
      <span style={{ ...type("smallMedium"), color: C.muted }}>{label}</span>
      {count !== undefined && (
        <span
          style={{ display: "flex", alignItems: "center", justifyContent: "center", height: u(16), minWidth: u(16), padding: `0 ${u(4)}`, borderRadius: u(4), background: C.fill, ...type("xsmallMedium"), color: C.fg }}
        >
          {count}
        </span>
      )}
      <SmallGlyph kind="chevron-down" size={u(12)} color={QUIET} />
    </div>
  )
}

export function WorkspaceRow({ name, agent, chord, pulse }: { name: string; agent?: string; chord?: number; pulse?: boolean }) {
  const busy = agent !== undefined
  return (
    <div style={{ display: "flex", alignItems: "center", gap: u(8), padding: `${u(4)} ${u(12)}` }}>
      <span className={pulse && busy ? "motion-safe:animate-pulse" : undefined} style={{ display: "flex", flex: "none" }}>
        {busy ? <SmallGlyph kind="play" size={u(12)} color={C.green} /> : <SmallGlyph kind="dot" size={u(12)} color={QUIET} />}
      </span>
      <span style={{ ...type(busy ? "smallMedium" : "small"), color: busy ? C.loud : C.fg, whiteSpace: "nowrap" }}>{name}</span>
      <span style={{ flex: 1 }} />
      <span style={{ ...type(busy ? "xsmallSemibold" : "xsmall"), color: busy ? C.fg : C.muted }}>{busy ? agent : "Idle"}</span>
      {chord !== undefined && (
        <span style={{ display: "flex", marginRight: u(-4) }}>
          <Hotkey chord={`⌃${chord}`} />
        </span>
      )}
    </div>
  )
}

function ReviewRow({ title, second, ready, chord }: { title: string; second: string; ready: boolean; chord: number }) {
  return (
    <div style={{ display: "flex", alignItems: "flex-start", gap: u(4), padding: `${u(4)} ${u(12)}` }}>
      <span style={{ display: "flex", alignItems: "center", height: u(16), flex: "none" }}>
        {ready ? <SmallGlyph kind="check" size={u(12)} color={C.cyan} /> : <SmallGlyph kind="dot" size={u(12)} color={QUIET} />}
      </span>
      <div style={{ display: "flex", flexDirection: "column", flex: 1, minWidth: 0, gap: u(2) }}>
        <div style={{ display: "flex", alignItems: "center", gap: u(8) }}>
          <span style={{ flex: 1, minWidth: 0, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap", ...type("xsmallMedium"), color: C.fg }}>
            {title}
          </span>
          <span style={{ display: "flex", marginRight: u(-4) }}>
            <Hotkey chord={`⌃${chord}`} />
          </span>
        </div>
        <span style={{ ...type("xsmall"), color: C.muted, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>{second}</span>
      </div>
    </div>
  )
}

/** A machine's heading over its workspaces, when the project has several machines. */
export function MachineHead({ name }: { name: string }) {
  return (
    <div style={{ display: "flex", alignItems: "center", gap: u(4), padding: `${u(4)} ${u(8)}` }}>
      <span style={{ ...type("smallMedium"), color: C.muted }}>{name}</span>
      <SmallGlyph kind="chevron-down" size={u(12)} color={QUIET} />
    </div>
  )
}

/** An agent name as the app shows it: first letter uppercased (`view.rs` `title_case`). */
function titleCase(name: string): string {
  return name.charAt(0).toUpperCase() + name.slice(1)
}

/** The sidebar body under the nav: Workspaces, then Ready for review, then Queued for review. */
function SidebarSections({ state }: { state: AppState }) {
  let chord = 1
  const multi = state.machines.length > 1
  const workspaceRows: ReactNode[] = []
  for (const m of state.machines) {
    if (multi) {
      workspaceRows.push(
        <MachineHead key={`m-${m.name}`} name={m.name} />,
      )
    }
    for (const w of m.workspaces) {
      const working = w.state === "working"
      workspaceRows.push(
        <WorkspaceRow key={w.name} name={w.name} agent={working ? titleCase(w.agent ?? "developer") : undefined} chord={working ? chord++ : undefined} />,
      )
    }
  }
  const review = (label: string, entries: AppState["readyReview"], ready: boolean) =>
    entries.length === 0 ? null : (
      <div key={label} style={{ display: "flex", flexDirection: "column" }}>
        <div style={{ height: u(16) }} />
        <SectionHead label={label} count={entries.length} />
        {entries.map((e) => (
          <ReviewRow key={e.title} title={e.title} second={e.branch} ready={ready} chord={chord++} />
        ))}
      </div>
    )
  return (
    <div style={{ display: "flex", flexDirection: "column", flex: 1, minHeight: 0, overflow: "hidden", padding: `0 ${u(8)} ${u(8)}` }}>
      <div style={{ height: u(8) }} />
      <SectionHead label="Workspaces" />
      {workspaceRows}
      {review("Ready for review", state.readyReview, true)}
      {review("Queued for review", state.queuedReview, false)}
    </div>
  )
}

/** The sidebar: the header row (the project's name), nav, sections, footer. `current` is the main area's view. */
export function DesktopSidebar({
  state,
  current,
  contentOpacity,
}: {
  state: AppState
  current: "orchestrator" | "issues" | null
  contentOpacity?: number
}) {
  return (
    <div style={{ display: "flex", flexDirection: "column", flex: "none", width: u(SIDEBAR_W), height: "100%", color: C.fg }}>
      {/* The header row: the shown project's name, as its tab says it (Large Semibold in a 28pt row, 8pt in). */}
      <HeaderRow
        padLeft={8}
        lead={
          <span
            style={{ display: "flex", alignItems: "center", height: u(28), padding: `0 ${u(8)}`, minWidth: 0, fontSize: u(16), lineHeight: u(24), fontWeight: 600, color: C.fg, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}
          >
            {state.project}
          </span>
        }
      />
      <div style={{ display: "flex", flexDirection: "column", flex: 1, minHeight: 0, ...fadeStyle(contentOpacity) }}>
        <div style={{ flex: "none", padding: u(8) }}>
          <NavList entries={NAV} current={current === "orchestrator" ? 0 : current === "issues" ? 1 : -1} width={SIDEBAR_W - 16} />
        </div>
        <SidebarSections state={state} />
      </div>
      <SidebarFooter zen={state.zenMode ?? false} />
    </div>
  )
}

// ── Issues board ──────────────────────────────────────────────────────

/** A Small button (28pt, 12pt in, SmallMedium): the filter chips, New issue. */
export function SmallButton({
  children,
  select,
  style,
}: {
  children: ReactNode
  select?: boolean
  style?: CSSProperties
}) {
  return (
    <span
      style={{
        display: "inline-flex",
        flex: "none",
        alignItems: "center",
        justifyContent: "center",
        gap: u(4),
        height: u(28),
        padding: `0 ${u(12)}`,
        borderRadius: u(6),
        background: select ? C.selectFill : C.fill,
        color: select ? C.selectLabel : C.loud,
        whiteSpace: "nowrap",
        ...type("smallMedium"),
        ...style,
      }}
    >
      {children}
    </span>
  )
}

function FilterChip({ label, set }: { label: string; set?: boolean }) {
  return (
    <SmallButton select={set} style={{ paddingRight: u(8) }}>
      {label}
      <FigmaIcon kind="chevron-down-small" size={u(18)} color={set ? C.selectLabel : C.buttonIcon} />
    </SmallButton>
  )
}

/** The Issues pane's header: its icon and title, `Filter:` and the chips, then Search and New issue. */
function BoardHeader() {
  return (
    <PaneHeader
      icon={RectangleStackIcon}
      title="Issues"
      details={
        <>
          <span style={{ ...type("smallMedium"), color: C.muted, flex: "none" }}>Filter:</span>
          <FilterChip label="Workflows" />
          <FilterChip label="Workspaces" />
        </>
      }
      buttons={
        <>
          <span
            style={{ display: "flex", flex: "none", alignItems: "center", gap: u(6), width: u(180), height: u(28), padding: `0 ${u(6)}`, boxSizing: "border-box", borderRadius: u(6), background: C.fill }}
          >
            <Hi icon={MagnifyingGlassIcon} color={C.icon} />
            <span style={{ ...type("small"), color: C.muted }}>Search</span>
          </span>
          <SmallButton style={{ paddingLeft: u(4) }}>
            <Hi icon={PlusIcon} color={C.buttonIcon} />
            New issue
          </SmallButton>
        </>
      }
    />
  )
}

/** The branch a dispatched card shows (`<user>/<id>`, as dispatch cuts them); none before dispatch. */
function branchFor(card: Card, category: Category, user: string): string | undefined {
  return category === "yellow" || category === "magenta" ? `${user}/${card.id}` : undefined
}

export function BoardCard({
  card,
  category,
  workflow,
  user,
}: {
  card: Card
  category: Category
  workflow?: string
  /** The branches' user (`<user>/<id>`): the scenario's `terminalTitle` user. */
  user: string
}) {
  const branch = branchFor(card, category, user)
  return (
    <div
      style={{
        display: "flex",
        flexDirection: "column",
        flex: "none",
        gap: u(6),
        padding: u(12),
        borderRadius: u(12),
        background: C.card,
        boxShadow: card.selected ? FOCUS_SHADOW : RAISED_SHADOW,
        overflow: "hidden",
      }}
    >
      <div
        style={{ ...type("baseMedium"), color: C.loud, display: "-webkit-box", WebkitLineClamp: 2, WebkitBoxOrient: "vertical", overflow: "hidden", marginRight: u(-6) }}
      >
        {card.title}
      </div>
      {card.summary ? (
        <div
          style={{ ...type("xsmall"), lineHeight: u(18), color: C.fg, display: "-webkit-box", WebkitLineClamp: 4, WebkitBoxOrient: "vertical", overflow: "hidden" }}
        >
          {card.summary}
        </div>
      ) : null}
      <div style={{ display: "flex", alignItems: "center", gap: u(4), ...type("xsmall"), color: C.muted, overflow: "hidden" }}>
        {workflow ? (
          <span style={{ flex: "none", padding: `0 ${u(4)}`, borderRadius: u(2), background: C.badgeBg, color: C.badgeFg }}>{workflow}</span>
        ) : null}
        {branch ? <span style={{ minWidth: 0, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>{branch}</span> : null}
      </div>
    </div>
  )
}

/** A column's heading: the status glyph, the label in caps (loud on the keyboard's column), the count. */
export function StatusHeading({ category, label, count, current }: { category: Category; label: string; count?: number; current?: boolean }) {
  const s = STATUS[category]
  return (
    <div style={{ display: "flex", alignItems: "center", gap: u(8), whiteSpace: "nowrap" }}>
      <StatusGlyph kind={s.kind} size={u(16)} color={s.color} />
      <span style={{ ...type("xsmallSemibold"), color: current ? C.loud : C.muted }}>{label.toUpperCase()}</span>
      {count !== undefined ? <span style={{ ...type("xsmall"), color: C.muted }}>{count}</span> : null}
    </div>
  )
}

function BoardColumn({ column, workflow, current, user }: { column: Column; workflow?: string; current: boolean; user: string }) {
  if (column.collapsed) {
    const s = STATUS[column.category]
    return (
      <div style={{ display: "flex", flexDirection: "column", alignItems: "center", flex: "none", width: u(24), gap: u(8), paddingTop: u(14) }}>
        <StatusGlyph kind={s.kind} size={u(16)} color={s.color} />
        <span style={{ writingMode: "vertical-rl", ...type("xsmallSemibold"), color: C.muted, whiteSpace: "nowrap" }}>
          {column.label.toUpperCase()}
          <span style={{ fontWeight: 400, marginTop: u(8), display: "inline-block" }}>{column.cards.length}</span>
        </span>
      </div>
    )
  }
  return (
    <div style={{ display: "flex", flexDirection: "column", flex: "none", width: u(272) }}>
      <div style={{ display: "flex", flex: "none", alignItems: "center", height: u(44), paddingLeft: u(4) }}>
        <StatusHeading category={column.category} label={column.label} count={column.cards.length} current={current} />
      </div>
      <div style={{ display: "flex", flexDirection: "column", gap: u(8) }}>
        {column.cards.map((card) => (
          <BoardCard key={card.id} card={card} category={column.category} workflow={workflow} user={user} />
        ))}
        {column.cards.length === 0 ? (
          // An empty column: what goes here and how to put it there.
          <div
            style={{ display: "flex", alignItems: "center", justifyContent: "center", height: u(72), padding: `0 ${u(12)}`, borderRadius: u(12), border: `${u(1)} dashed ${C.dividerStrong}`, ...type("xsmall"), color: C.muted, textAlign: "center" }}
          >
            No issues. Drag a card here.
          </div>
        ) : null}
      </div>
    </div>
  )
}

const BOARD_HINTS =
  "h/l column   k/j card   ↵ open   ⇧h/⇧l move   ⇧k/⇧j reorder   drag to move or reorder   s start   a assign   e edit   E editor   n new"

/** The Issues page under its header: the columns, then the key-hint footer. */
export function DesktopBoard({ state, contentOpacity }: { state: AppState; contentOpacity?: number }) {
  // The keyboard's column: the one holding the selected card, else TO DO.
  const currentIndex = Math.max(
    state.columns.findIndex((c) => c.cards.some((card) => card.selected)),
    state.columns.findIndex((c) => c.category === "blue"),
  )
  return (
    <div style={{ display: "flex", flexDirection: "column", flex: 1, minHeight: 0 }}>
      <div style={{ display: "flex", flex: 1, minHeight: 0, gap: u(12), padding: `0 ${u(12)}`, overflow: "hidden", ...fadeStyle(contentOpacity) }}>
        {state.columns.map((column, i) => (
          <BoardColumn key={column.label} column={column} workflow={state.workflow} current={i === currentIndex} user={branchUser(state)} />
        ))}
      </div>
      <div
        style={{ display: "flex", flex: "none", alignItems: "center", height: u(29), padding: `0 ${u(16)}`, borderTop: `${u(1)} solid ${C.divider}`, ...type("xsmall"), color: C.muted, whiteSpace: "pre", overflow: "hidden" }}
      >
        {BOARD_HINTS}
      </div>
    </div>
  )
}

// ── Activity ──────────────────────────────────────────────────────────

/**
 * One Activity feed row as the desktop words it (`views/activity_labels.rs`):
 * the actor (colored by kind, no brackets), the muted verb, the title, the
 * X-Small second line, and the status tag (where the task is now) and time
 * pinned right.
 */
type ActivityLine = { actor: string; color: string; verb: string; title?: string; tag?: [string, string]; time: string; secondary?: string }

/** The same `Today` feed the TUI's Activity mockup shows (`KanbanMockup` `activityRows`). */
const activityLines = (user: string): ActivityLine[] => [
  { actor: "charlie", color: "var(--dt-term-green)", verb: "finished", title: "Cold-start cache", tag: ["review", "var(--dt-term-magenta)"], time: "12m", secondary: `⎇ ${user}/t-011` },
  { actor: "alpha", color: "var(--dt-term-cyan)", verb: "is building", title: "Deploy staging env", tag: ["in progress", "var(--dt-term-yellow)"], time: "18m", secondary: `⎇ ${user}/t-009` },
  { actor: "bravo", color: C.muted, verb: "awaiting input", time: "25m" },
  { actor: "echo", color: "var(--dt-term-blue)", verb: "is building", title: "Backfill order index", tag: ["in progress", "var(--dt-term-yellow)"], time: "40m", secondary: `⎇ ${user}/t-017` },
  { actor: "you", color: C.fg, verb: "merged", title: "Ship dark mode", tag: ["done", "var(--dt-term-green)"], time: "1h", secondary: "moved to done" },
]

/** The footer's key hints at the default activity keymap (`render_footer`). */
const ACTIVITY_HINTS = "j/k select   enter open   ⇞/⇟ page   g top   ⇧g bottom   r refresh   a/z/w filter"

/**
 * The Activity page under its header (`views/activity.rs`): the kind filter
 * (All · Tasks · Zen · Workspaces · System) and the project and workspace
 * pickers, the day-bucketed feed, and the key hints.
 */
export function DesktopActivity({ state }: { state: AppState }) {
  const segment = (label: string, on: boolean) => (
    <span key={label} style={{ display: "flex", alignItems: "center", height: u(24), padding: `0 ${u(8)}`, borderRadius: u(6), background: on ? C.selection : "transparent", ...type("xsmall"), color: on ? C.loud : C.fg }}>
      {label}
    </span>
  )
  const picker = (icon: HeroIcon, label: string) => (
    <span style={{ display: "flex", alignItems: "center", gap: u(8), height: u(24), padding: `0 ${u(8)}`, borderRadius: u(6), background: C.fillActive, ...type("xsmall"), color: C.muted }}>
      <Hi icon={icon} size={14} color={C.icon} />
      {label}
    </span>
  )
  return (
    <div style={{ display: "flex", flexDirection: "column", flex: 1, minHeight: 0 }}>
      <div style={{ display: "flex", flex: "none", alignItems: "center", gap: u(4), height: u(41), padding: `0 ${u(16)}`, borderBottom: `${u(1)} solid ${C.divider}`, boxSizing: "border-box" }}>
        {["All", "Tasks", "Zen", "Workspaces", "System"].map((label) => segment(label, label === "All"))}
        <span style={{ width: u(9) }} />
        {picker(FunnelIcon, "All projects")}
        {picker(UserIcon, "All workspaces")}
      </div>
      <div style={{ display: "flex", flexDirection: "column", flex: 1, minHeight: 0, overflow: "hidden", padding: `0 ${u(16)}` }}>
        <div style={{ display: "flex", alignItems: "center", gap: u(8), height: u(40), flex: "none", ...type("xsmall"), color: C.muted }}>
          <span style={{ width: u(12), height: u(1), background: C.divider }} />
          Today
          <span style={{ flex: 1, height: u(1), background: C.divider }} />
        </div>
        {activityLines(branchUser(state)).map((line, i) => (
          <div key={i} style={{ display: "flex", alignItems: "flex-start", flex: "none", padding: `${u(4)} ${u(8)}`, borderRadius: u(6), }}>
            <span style={{ flex: "none", minWidth: u(84), paddingRight: u(8), color: line.color }}>{line.actor}</span>
            <span style={{ flex: "none", paddingRight: u(8), color: C.muted }}>{line.verb}</span>
            <span style={{ display: "flex", flexDirection: "column", flex: 1, minWidth: 0, gap: u(2) }}>
              <span style={{ color: C.fg }}>{line.title}</span>
              {line.secondary ? <span style={{ ...type("xsmall"), color: C.muted }}>{line.secondary}</span> : null}
            </span>
            <span style={{ display: "flex", alignItems: "center", flex: "none", gap: u(8), paddingLeft: u(8) }}>
              {line.tag ? <span style={{ ...type("baseMedium"), color: line.tag[1] }}>[{line.tag[0]}]</span> : null}
              <span style={{ color: C.muted }}>{line.time}</span>
            </span>
          </div>
        ))}
      </div>
      <div style={{ display: "flex", flex: "none", alignItems: "center", height: u(27), padding: `0 ${u(16)}`, borderTop: `${u(1)} solid ${C.divider}`, ...type("xsmall"), color: C.muted, whiteSpace: "pre", overflow: "hidden" }}>
        {ACTIVITY_HINTS}
      </div>
    </div>
  )
}

// ── Terminals ─────────────────────────────────────────────────────────

/**
 * The desktop terminal's colors over the shared Claude Code engine: the
 * `--tui-*` names it paints with, redefined to the desktop terminal palette
 * (no fill of its own: the pane's shows, the composited foreground and dim
 * text, the ANSI slots). See `theme/mod.rs` `TerminalPalette`.
 */
const TERMINAL_VARS = {
  "--tui-bg": "transparent",
  "--tui-fg": "var(--dt-term-fg)",
  "--tui-gray": "var(--dt-term-fg)",
  "--tui-dark-gray": "var(--dt-term-dim)",
  "--tui-divider": "var(--dt-term-dim)",
  "--tui-cyan": "var(--dt-term-cyan)",
  "--tui-green": "var(--dt-term-green)",
  "--tui-magenta": "var(--dt-term-magenta)",
  "--tui-yellow": "var(--dt-term-yellow)",
  "--tui-blue": "var(--dt-term-blue)",
  "--tui-light-red": "var(--dt-term-red)",
  "--tui-sel-fg": "var(--dt-term-bold)",
  "--tui-task-box-bg": "var(--dt-term-box)",
} as CSSProperties

/** The terminal font: Source Code Pro 14 on 18pt rows, a cell 0.6em wide. */
const TERM_SIZE = 14
const TERM_LINE = 18
const TERM_CELL = TERM_SIZE * 0.6

/**
 * A Claude Code session in a desktop terminal, `width` × `height` points:
 * the grid inset 16pt across and 12pt down, filling as many rows and cells
 * as fit.
 */
export function DesktopTerminal({
  state,
  lines,
  width,
  height,
  contentOpacity,
}: {
  state: AppState
  lines: ChatLine[]
  width: number
  height: number
  contentOpacity?: number
}) {
  const rows = Math.floor((height - 24) / TERM_LINE)
  const cells = Math.floor((width - 32) / TERM_CELL)
  return (
    <div style={{ flex: 1, minHeight: 0, padding: `${u(12)} ${u(16)}`, overflow: "hidden", ...TERMINAL_VARS }}>
      <div className="dt-terminal" style={fadeStyle(contentOpacity)}>
        <ClaudeCodePane
          state={state}
          lines={lines}
          rows={rows}
          width={cells}
          style={{ background: "transparent", fontSize: u(TERM_SIZE), lineHeight: u(TERM_LINE), fontFamily: "var(--font-mono)" }}
        />
      </div>
    </div>
  )
}

const SHELL_TONE = { dim: "var(--dt-term-dim)", green: "var(--dt-term-green)", red: "var(--dt-term-red)" } as const

/** A shell in a pane: each prompt its folder and `❯` in green, the cursor on the last line. */
export function DesktopShell({ lines, contentOpacity }: { lines: ShellLine[]; contentOpacity?: number }) {
  return (
    <div style={{ flex: 1, minHeight: 0, padding: `${u(12)} ${u(16)}`, overflow: "hidden", fontFamily: "var(--font-mono)", fontSize: u(TERM_SIZE), lineHeight: u(TERM_LINE), color: "var(--dt-term-fg)", whiteSpace: "pre", ...fadeStyle(contentOpacity) }}>
      {lines.map((line, i) => (
        <div key={i} style={{ height: u(TERM_LINE), color: line.tone ? SHELL_TONE[line.tone] : undefined }}>
          {line.cwd ? <span style={{ color: SHELL_TONE.green }}>{line.cwd} ❯ </span> : null}
          {line.text}
          {i === lines.length - 1 && line.cwd ? (
            <span style={{ display: "inline-block", width: u(TERM_CELL), height: u(16), verticalAlign: "top", marginTop: u(1), background: "var(--dt-term-fg)" }} />
          ) : null}
        </div>
      ))}
    </div>
  )
}

// ── Workspace task panel ──────────────────────────────────────────────

/** A task panel's status heading: In progress's glyph is `icon/cyan` here, the label `foreground`. */
function PanelStatus({ category }: { category: Category }) {
  const s = STATUS[category]
  return (
    <div style={{ display: "flex", alignItems: "center", gap: u(8) }}>
      <StatusGlyph kind={s.kind} size={u(16)} color={s.panelColor} />
      <span style={{ ...type("xsmallSemibold"), color: C.fg }}>{s.label.toUpperCase()}</span>
    </div>
  )
}

/** A workspace's views after its agent's session. */
const WORKSPACE_VIEWS: NavEntry[] = [
  { icon: ArrowsRightLeftIcon, label: "View Diff", chord: "⌃2" },
  { icon: PencilSquareIcon, label: "Edit in Vi", chord: "⌃3" },
  { icon: CommandLineIcon, label: "Shell", chord: "⌃4" },
]

/**
 * The Workspace view's leading column (the Navigation component's
 * State=Workspace): back, the task's status, title and summary with More,
 * the worktree folder with Open, the branch, then the views (the agent ⌃1, View Diff ⌃2,
 * Edit in Vi ⌃3, Shell ⌃4) over the sidebar's footer.
 */
export function WorkspacePanel({
  state,
  workspace,
  contentOpacity,
}: {
  state: AppState
  workspace: string
  contentOpacity?: number
}) {
  let task: { card: Card; category: Category } | undefined
  for (const col of state.columns) {
    const card = col.cards.find((c) => c.workspace === workspace)
    if (card) task = { card, category: col.category }
  }
  const agent =
    titleCase(state.machines.flatMap((m) => m.workspaces).find((w) => w.name === workspace)?.agent ?? "developer")
  return (
    <div style={{ display: "flex", flexDirection: "column", flex: "none", width: u(SIDEBAR_W), height: "100%", color: C.fg }}>
      {/* The header row (`task_panel.rs` `status_row`): back, the status 12pt past it, 16pt in; Toggle sidebar (the Workspace frame hides Search). */}
      <HeaderRow
        padLeft={16}
        search={false}
        lead={
          <div style={{ display: "flex", alignItems: "center", gap: u(12), minWidth: 0 }}>
            <span style={{ display: "flex", alignItems: "center", justifyContent: "center", flex: "none", width: u(28), height: u(28), borderRadius: u(6), background: C.fill, color: C.buttonIcon }}>
              <Hi icon={ArrowLeftIcon} />
            </span>
            {task ? (
              <span style={{ display: "flex", alignItems: "center", height: u(24), padding: `0 ${u(4)}` }}>
                <PanelStatus category={task.category} />
              </span>
            ) : null}
          </div>
        }
      />
      <div style={{ display: "flex", flexDirection: "column", flex: 1, minHeight: 0, ...fadeStyle(contentOpacity) }}>
        <div style={{ display: "flex", flexDirection: "column", gap: u(12), padding: `${u(8)} ${u(18)} 0` }}>
          {task ? (
            <div style={{ display: "flex", flexDirection: "column", gap: u(8) }}>
              <span style={{ ...type("baseMedium"), color: C.loud }}>{task.card.title}</span>
              {task.card.summary ? (
                <span style={{ ...type("xsmall"), lineHeight: u(18), color: C.fg, display: "-webkit-box", WebkitLineClamp: 5, WebkitBoxOrient: "vertical", overflow: "hidden" }}>
                  {task.card.summary}
                </span>
              ) : null}
              <span style={{ ...type("xsmallMedium"), color: C.link }}>More</span>
            </div>
          ) : null}
          <div style={{ display: "flex", alignItems: "center", gap: u(8), height: u(24), marginTop: u(8) }}>
            <Hi icon={FolderIcon} color={C.icon} />
            <span style={{ flex: 1, minWidth: 0, ...type("xsmall"), color: C.fg, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
              …/{state.project}/.shelbi/wt/{workspace}
            </span>
            <span style={{ display: "flex", alignItems: "center", height: u(24), padding: `0 ${u(8)}`, borderRadius: u(6), background: C.fill, ...type("xsmallMedium"), color: C.loud }}>
              Open
            </span>
          </div>
          {task ? (
            <div style={{ display: "flex", alignItems: "center", gap: u(8), height: u(24) }}>
              <FigmaIcon kind="git-branch" size={u(20)} color={C.icon} />
              <span style={{ minWidth: 0, ...type("xsmall"), color: C.fg, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
                {branchUser(state)}/{task.card.id}
              </span>
            </div>
          ) : null}
        </div>
        <div style={{ padding: `${u(36)} ${u(12)} ${u(8)}` }}>
          <NavList entries={[{ icon: ChatBubbleOvalLeftEllipsisIcon, label: agent, chord: "⌃1" }, ...WORKSPACE_VIEWS]} current={0} width={SIDEBAR_W - 24} />
        </div>
      </div>
      <SidebarFooter zen={state.zenMode ?? false} />
    </div>
  )
}

// ── Command palette ───────────────────────────────────────────────────

type PaletteRow = { icon: ReactNode; name: string; detail: string }

/** The commands an empty query lists, in the frame's order and copy (`palette.rs` `DEFAULT_LIST`). */
function defaultCommands(zen: boolean): PaletteRow[] {
  const icon = (i: HeroIcon) => <Hi icon={i} color={C.icon} />
  const figma = (k: FigmaIconKind) => <FigmaIcon kind={k} size={u(20)} color={C.icon} />
  return [
    { icon: icon(ChatBubbleOvalLeftEllipsisIcon), name: "Orchestrator", detail: "Chat with your Orchestrator agent" },
    { icon: icon(RectangleStackIcon), name: "Issues", detail: "Manage what Shelbi is working on here" },
    { icon: icon(RocketLaunchIcon), name: "Changelog", detail: "Review what your agents have finished" },
    { icon: icon(BoltIcon), name: "Activity", detail: "See what’s happened recently" },
    { icon: icon(ServerStackIcon), name: "Machines", detail: "See the machines running your agents" },
    {
      icon: figma(zen ? "toggle-on" : "toggle-off"),
      name: zen ? "Turn Zen Mode off" : "Turn Zen Mode on",
      detail: "Let Shelbi handle your entire workflow",
    },
    { icon: figma("page-curl"), name: "Error log", detail: "Review recent errors and warnings" },
    { icon: icon(BoltSlashIcon), name: "Detach", detail: "Leave Shelbi running in the background" },
    { icon: icon(XMarkIcon), name: "Close project", detail: "Stop this project’s agents and close it" },
    { icon: figma("flag-finish"), name: "Quit Shelbi", detail: "Shut down Shelbi" },
  ]
}

/** A case-insensitive subsequence match, the palette's fuzzy filter. */
function fuzzy(query: string, text: string): boolean {
  const q = query.toLowerCase()
  const t = text.toLowerCase()
  let i = 0
  for (const ch of t) if (ch === q[i]) i += 1
  return i >= q.length
}

function PaletteResult({ row, selected }: { row: PaletteRow; selected: boolean }) {
  return (
    <div
      style={{ display: "flex", alignItems: "center", gap: u(6), height: u(32), padding: `0 ${u(6)}`, borderRadius: u(6), background: selected ? C.fill : undefined, ...type("base") }}
    >
      <span style={{ display: "flex", alignItems: "center", justifyContent: "center", width: u(20), flex: "none" }}>{row.icon}</span>
      <span style={{ width: u(220), flex: "none", ...type(selected ? "baseSemibold" : "baseMedium"), color: selected ? C.loud : C.fg, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
        {row.name}
      </span>
      <span style={{ flex: 1, minWidth: 0, color: C.fg, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>{row.detail}</span>
    </div>
  )
}

/**
 * The command palette (⌘K) over the window's scrim: the `❯` query line,
 * then on an empty query the frame's commands beside the Projects column,
 * or, once something is typed, the result filter tabs (All, Issues,
 * Documentation, Changelog Entries, Commands, each with its count) over the matching
 * commands, workspaces included (`command.rs` lists every workspace,
 * waiting for a query, with its current task as the detail).
 */
export function DesktopPalette({ state, windowHeight }: { state: AppState; windowHeight: number }) {
  const palette = state.palette
  if (!palette) return null
  // `palette_top`: a fifth of the way down the window.
  const top = Math.round(Math.min(200, Math.max(40, windowHeight * 0.2)))
  const query = palette.query
  const workspaces: PaletteRow[] = state.machines.flatMap((m) =>
    m.workspaces.map((w) => {
      const task = state.columns.flatMap((c) => c.cards).find((c) => c.workspace === w.name)
      return {
        icon: <Hi icon={CommandLineIcon} color={w.state === "working" ? C.green : C.icon} />,
        name: w.name,
        detail: task?.id ?? "",
      }
    }),
  )
  const commands = query
    ? [...defaultCommands(state.zenMode ?? false), ...workspaces].filter((r) => fuzzy(query, r.name))
    : defaultCommands(state.zenMode ?? false)
  const footer = query
    ? "↑↓ navigate · Tab filter · Enter open · Esc / ⌘K close"
    : "↑↓ navigate · Enter activate · Tab projects · Esc / ⌘K close"
  const tabs: [string, number][] = [
    ["All", commands.length],
    ["Issues", 0],
    ["Documentation", 0],
    ["Changelog Entries", 0],
    ["Commands", commands.length],
  ]
  return (
    <div style={{ position: "absolute", inset: 0, background: C.scrim, display: "flex", justifyContent: "center", alignItems: "flex-start" }}>
      <div
        style={{
          marginTop: u(top),
          width: u(788),
          maxWidth: `calc(100% - ${u(32)})`,
          borderRadius: u(12),
          background: C.raised,
          boxShadow: `0 ${u(10)} ${u(15)} ${u(-3)} rgba(0,0,0,0.25), 0 0 0 ${u(1)} var(--dt-ring)`,
          color: C.fg,
          overflow: "hidden",
        }}
      >
        <div style={{ display: "flex", alignItems: "center", gap: u(8), height: u(44), padding: `0 ${u(16)}`, ...type("base") }}>
          <span style={{ color: C.loud, fontWeight: 600 }}>❯</span>
          <span style={{ display: "flex", alignItems: "center", color: query ? C.loud : C.muted }}>
            {query}
            <span style={{ width: u(2), height: u(18), background: C.link }} />
            {query ? null : "Type a command or search"}
          </span>
        </div>
        {query ? (
          <div style={{ padding: `0 ${u(16)} ${u(8)}` }}>
            <div style={{ display: "inline-flex", gap: u(2), padding: u(4), borderRadius: u(10), background: C.search }}>
              {tabs.map(([label, count], i) => (
                <span
                  key={label}
                  style={{ display: "flex", alignItems: "center", gap: u(6), height: u(24), padding: `0 ${u(12)}`, borderRadius: u(6), background: i === 0 ? C.canvas : undefined, ...type(i === 0 ? "baseMedium" : "base"), color: i === 0 ? C.loud : C.fg }}
                >
                  {label}
                  <span style={{ ...type("small"), color: C.muted }}>{count}</span>
                </span>
              ))}
            </div>
          </div>
        ) : null}
        <div style={{ display: "flex", gap: u(16), padding: `0 ${u(16)}` }}>
          <div style={{ display: "flex", flexDirection: "column", flex: 1, minWidth: 0 }}>
            {query ? (
              <div style={{ display: "flex", alignItems: "flex-end", height: u(28), padding: `0 ${u(6)} ${u(4)}`, ...type("smallMedium"), color: C.muted }}>
                Commands
              </div>
            ) : null}
            {commands.map((row, i) => (
              <PaletteResult key={row.name} row={row} selected={i === 0} />
            ))}
          </div>
          {query ? null : (
            <div style={{ display: "flex", flexDirection: "column", flex: "none", width: u(160), gap: u(2) }}>
              <div style={{ display: "flex", alignItems: "center", height: u(28), padding: `0 ${u(6)}`, ...type("smallMedium"), color: C.muted }}>Projects</div>
              <div style={{ display: "flex", alignItems: "center", gap: u(8), height: u(26), padding: `0 ${u(6)}`, color: C.fg }}>
                <span style={{ width: u(10), height: u(10), borderRadius: "50%", background: C.green, flex: "none" }} />
                <span style={{ flex: 1 }}>{state.project}</span>
                <Hi icon={CheckIcon} size={16} color={C.icon} />
              </div>
              <div style={{ height: u(1), background: C.divider, margin: `${u(8)} ${u(6)}` }} />
              <div style={{ display: "flex", alignItems: "center", gap: u(6), height: u(26), padding: `0 ${u(6)}`, color: C.fg }}>
                <Hi icon={PlusIcon} size={16} color={C.icon} />
                Add project
              </div>
            </div>
          )}
        </div>
        <div style={{ padding: `${u(8)} ${u(16)} ${u(12)}`, ...type("xsmall"), color: C.muted }}>{footer}</div>
      </div>
    </div>
  )
}

// ── The whole app ─────────────────────────────────────────────────────

/**
 * One `AppState` scenario as the desktop app shows it: the Orchestrator
 * (`chat`), the Issues board (`tasks`), the Activity view (`activity`, which
 * the desktop keeps off the sidebar), or the Workspace view (`workspace`: the
 * task panel in the sidebar's place, the agent's terminal beside it, and the
 * page's `split` pane beside that), with the command palette over it while
 * `palette` is set. `contentOpacity` fades the contents (not the surfaces)
 * for the hero's loop.
 */
export function DesktopAppMockup({
  state,
  width,
  height,
  contentOpacity,
  label = "The Shelbi desktop app",
}: {
  state: AppState
  width: number
  height: number
  contentOpacity?: number
  label?: string
}) {
  const view = state.activeView
  const workspace = view === "workspace" ? state.focusedWorkspace : undefined
  const mainW = width - MAIN_X - EDGE
  const mainH = height - PANE_TOP - EDGE
  const split = state.split
  const [main, side] = split ? splitRight(mainW, mainH) : [{ x: 0, y: 0, w: mainW, h: mainH }]
  const session = (lines: ChatLine[]) => ({
    header: <PaneHeader runner="Claude Code" />,
    body: <DesktopTerminal state={state} lines={lines} width={main.w} height={main.h - PANE_HEADER_H} contentOpacity={contentOpacity} />,
  })
  const page = workspace
    ? session(state.workspaceLines ?? [])
    : view === "chat"
      ? session(state.chatLines ?? [])
      : view === "activity"
        ? {
            header: <PaneHeader icon={BoltIcon} title="Activity" details={<span style={{ ...type("xsmall"), color: C.muted }}>{state.project}</span>} />,
            body: <DesktopActivity state={state} />,
          }
        : { header: <BoardHeader />, body: <DesktopBoard state={state} contentOpacity={contentOpacity} /> }
  const panes: DesktopPane[] = [{ key: "page", rect: main, ...page }]
  if (split && side) {
    panes.push({
      key: "split",
      rect: side,
      header: <PaneHeader icon={CommandLineIcon} title="Shell" />,
      body: <DesktopShell lines={split.lines} contentOpacity={contentOpacity} />,
    })
  }
  return (
    <DesktopWindow
      width={width}
      height={height}
      label={label}
      titlebar={<TabBar tabs={windowTabs(state.project)} selected={0} />}
      leading={
        workspace ? (
          <WorkspacePanel state={state} workspace={workspace} contentOpacity={contentOpacity} />
        ) : (
          <DesktopSidebar state={state} current={view === "chat" ? "orchestrator" : view === "activity" ? null : "issues"} contentOpacity={contentOpacity} />
        )
      }
      overlay={<DesktopPalette state={state} windowHeight={height} />}
    >
      <DesktopPanes panes={panes} focused={split?.focused ? 1 : 0} />
    </DesktopWindow>
  )
}
