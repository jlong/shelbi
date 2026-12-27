import type { CSSProperties, ReactNode } from "react"
import {
  ArrowLeftIcon,
  ArrowsRightLeftIcon,
  ChatBubbleOvalLeftEllipsisIcon,
  CheckIcon,
  CommandLineIcon,
  EllipsisVerticalIcon,
  FolderIcon,
  GlobeAltIcon,
  PencilSquareIcon,
  PlusIcon,
  XMarkIcon,
} from "@heroicons/react/24/outline"
import type { Category } from "../KanbanMockup"
import { FigmaIcon, StatusGlyph } from "./DesktopIcons"
import {
  C,
  CARD,
  EDGE,
  MachineHead,
  NavItem,
  PANE_HEADER_H,
  PaneHeader,
  SectionHead,
  SIDEBAR_W,
  SmallButton,
  StatusHeading,
  STATUS,
  TabBar,
  TrafficLights,
  type,
  u,
  WorkspaceRow,
} from "./DesktopMockup"

/**
 * The Desktop variants of the feature grid's vignettes: small slices of the
 * desktop app, each telling the same story as its TUI vignette (same tasks,
 * workspaces and hover beat) in the app's own UI, built from the same parts
 * as the big desktop mockups (`DesktopMockup.tsx`) at a smaller scale. Every
 * vignette is decorative (`aria-hidden`); hover motion is CSS `group-hover:`
 * gated behind `motion-safe:`, as the TUI vignettes are.
 */

// One point at 0.62px: a ~240px picture shows a ~390pt slice of the app. The
// wider slices (the board, a page split in two, the panel beside a terminal)
// draw at 0.52px, so ~470pt fits, and the switcher's menu beside a shell at
// 0.46px.
const SCALE = 0.62
const WIDE = 0.52
const WIDER = 0.46
const SANS = "var(--font-sans)"

/** A slice of a desktop window, on the window's own color; `titlebar` draws its tab bar over the traffic lights. */
function MiniWindow({
  children,
  titlebar,
  background = C.sidebar,
  scale = SCALE,
}: {
  children: ReactNode
  titlebar?: ReactNode
  background?: string
  scale?: number
}) {
  return (
    <div
      aria-hidden="true"
      className="overflow-hidden shadow-sm transition-shadow duration-200 group-hover:shadow-md"
      style={{ ["--u" as string]: `${scale}px`, position: "relative", borderRadius: u(12), background, color: C.fg, fontFamily: SANS, ...type("base"), boxShadow: "0 0 0 1px var(--dt-window-edge)" }}
    >
      {titlebar}
      {children}
      {titlebar ? <TrafficLights /> : null}
    </div>
  )
}

const hi = (Icon: typeof CheckIcon, color: string, size = 20) => (
  <Icon aria-hidden="true" style={{ width: u(size), height: u(size), flex: "none", color }} />
)

// ── Kanban board ──────────────────────────────────────────────────────

/**
 * The Issues board on its inset pane: To Do / In Progress / Review / Done under
 * their status headings (the last past the pane's edge, as the board scrolls), cards with the workflow badge and (once dispatched) the branch.
 * On hover the top To Do card slides one column right, the way a task is
 * pulled into In Progress.
 */
export function DesktopKanbanVignette() {
  const columns: { label: string; category: Category; cards: { title: string; branch?: string }[] }[] = [
    { label: "To Do", category: "blue", cards: [{ title: "API ratelimit" }, { title: "Mobile nav" }, { title: "Search paging" }] },
    { label: "In Progress", category: "yellow", cards: [{ title: "Deploy staging", branch: "you/deploy-staging" }] },
    { label: "Review", category: "magenta", cards: [{ title: "OAuth flow", branch: "you/oauth-flow" }] },
    { label: "Done", category: "green", cards: [{ title: "Dark mode" }] },
  ]
  return (
    <MiniWindow scale={WIDE}>
      <div style={{ ...CARD, display: "flex", gap: u(10), overflow: "hidden", margin: u(EDGE), padding: `${u(4)} ${u(12)} ${u(14)}` }}>
        {columns.map((col, ci) => (
          <div key={col.label} style={{ flex: `1 0 ${u(136)}`, minWidth: 0 }}>
            <div style={{ display: "flex", alignItems: "center", height: u(40), overflow: "hidden" }}>
              <StatusHeading category={col.category} label={col.label} count={col.cards.length} current={ci === 0} />
            </div>
            <div style={{ display: "flex", flexDirection: "column", gap: u(8) }}>
              {col.cards.map((card, i) => (
                <div
                  key={card.title}
                  className={
                    ci === 0 && i === 0
                      ? "relative z-10 transition-transform duration-300 ease-out motion-safe:group-hover:translate-x-[calc(100%_+_10*var(--u))]"
                      : undefined
                  }
                  style={{ display: "flex", flexDirection: "column", gap: u(6), padding: u(10), borderRadius: u(10), background: C.card, boxShadow: "0 0 0 1px var(--dt-shadow-ring)" }}
                >
                  <span style={{ ...type("smallMedium"), color: C.loud, whiteSpace: "nowrap", overflow: "hidden", textOverflow: "ellipsis" }}>{card.title}</span>
                  <span style={{ display: "flex", gap: u(4), ...type("xsmall"), color: C.muted, overflow: "hidden", whiteSpace: "nowrap" }}>
                    <span style={{ padding: `0 ${u(4)}`, borderRadius: u(2), background: C.badgeBg, color: C.badgeFg, flex: "none" }}>app</span>
                    {card.branch ? <span style={{ overflow: "hidden", textOverflow: "ellipsis" }}>{card.branch}</span> : null}
                  </span>
                </div>
              ))}
            </div>
          </div>
        ))}
      </div>
    </MiniWindow>
  )
}

// ── Workers on any machine ────────────────────────────────────────────

/** The sidebar's Workspaces, both machines; a working row's chord counts top to bottom. */
function WorkspaceList({ bravo }: { bravo: boolean }) {
  return (
    <div>
      <SectionHead label="Workspaces" />
      <MachineHead name="hub" />
      <WorkspaceRow name="alpha" agent="Developer" chord={1} pulse />
      <WorkspaceRow name="bravo" agent={bravo ? "Developer" : undefined} chord={bravo ? 2 : undefined} pulse />
      <MachineHead name="devbox" />
      <WorkspaceRow name="charlie" agent="Reviewer" chord={bravo ? 3 : 2} pulse />
      <WorkspaceRow name="delta" />
    </div>
  )
}

/**
 * The sidebar's Workspaces grouped by machine (`hub`, `devbox`), each row
 * with its state glyph, its agent or Idle, and a working row's chord. On
 * hover bravo picks up a task: its dot turns to the green play glyph,
 * Idle to Developer, and it takes ⌃2.
 */
export function DesktopMachinesVignette() {
  return (
    <MiniWindow>
      <div style={{ display: "grid", padding: `${u(8)} ${u(12)} ${u(12)}` }}>
        <div className="transition-opacity duration-300 ease-out motion-safe:group-hover:opacity-0" style={{ gridArea: "1 / 1" }}>
          <WorkspaceList bravo={false} />
        </div>
        <div className="opacity-0 transition-opacity duration-300 ease-out motion-safe:group-hover:opacity-100" style={{ gridArea: "1 / 1" }}>
          <WorkspaceList bravo />
        </div>
      </div>
    </MiniWindow>
  )
}

// ── Panes ─────────────────────────────────────────────────────────────

const TERM: CSSProperties = { fontFamily: "var(--font-mono)", fontSize: u(14), lineHeight: u(18), whiteSpace: "pre", overflow: "hidden", color: "var(--dt-term-fg)" }
const GREEN = "var(--dt-term-green)"
const DIM = "var(--dt-term-dim)"

/** The terminal's cursor; it pulses in the pane with the keyboard. */
const cursor = (
  <span className="motion-safe:animate-pulse" style={{ display: "inline-block", width: u(8), height: u(16), verticalAlign: "top", marginTop: u(1), background: "var(--dt-term-fg)" }} />
)

/** One pane: the shared header over its content. The one with the keyboard is the card, a line under its header; the others lie flat. */
function MiniPane({ focused, header, children, style }: { focused?: boolean; header: ReactNode; children: ReactNode; style?: CSSProperties }) {
  return (
    <div style={{ position: "relative", flex: "1 1 0", minWidth: 0, overflow: "hidden", borderRadius: u(12), ...(focused ? CARD : undefined), ...style }}>
      {header}
      {focused ? <div style={{ position: "absolute", left: 0, right: 0, top: u(PANE_HEADER_H - 1), height: u(1), background: C.sidebar }} /> : null}
      <div style={{ ...TERM, padding: `${u(12)} ${u(16)} ${u(16)}` }}>{children}</div>
    </div>
  )
}

const shellHeader = <PaneHeader icon={CommandLineIcon} title="Shell" />

/**
 * A split page: an agent's session, and beside it a shell in the same worktree
 * with the keyboard, so it is the dark card. On hover the shell's test run
 * prints its result.
 */
export function DesktopPanesVignette() {
  return (
    <MiniWindow scale={WIDE} titlebar={<TabBar tabs={[{ label: "my-project" }, { label: "website" }]} selected={0} />}>
      <div style={{ display: "flex", gap: u(EDGE), height: u(268), padding: `${u(4)} ${u(EDGE)} ${u(EDGE)}` }}>
        <MiniPane header={<PaneHeader runner="Claude Code" />}>
          <div style={{ fontWeight: 700, color: "var(--dt-term-bold)" }}>❯ Deploy staging env</div>
          <div> </div>
          <div>
            <span style={{ color: GREEN }}>⏺ </span>
            <span style={{ fontWeight: 700 }}>Edit</span>(deploy.yml)
          </div>
          <div style={{ color: DIM }}>  ⎿ +18 -4</div>
          <div>
            <span style={{ color: GREEN }}>⏺ </span>
            <span style={{ fontWeight: 700 }}>Bash</span>(npm run migrate)
          </div>
          <div style={{ color: DIM }}>  ⎿ 4 migrations applied</div>
        </MiniPane>
        <MiniPane focused header={shellHeader}>
          <div>
            <span style={{ color: GREEN }}>alpha ❯ </span>npm test
          </div>
          <div style={{ display: "grid" }}>
            <div className="transition-opacity duration-300 ease-out motion-safe:group-hover:opacity-0" style={{ gridArea: "1 / 1" }}>
              <div style={{ color: DIM }}>running 48 tests…</div>
              {cursor}
            </div>
            <div className="opacity-0 transition-opacity duration-300 ease-out motion-safe:group-hover:opacity-100" style={{ gridArea: "1 / 1" }}>
              <div style={{ color: GREEN }}>✓ 48 passed</div>
              <span style={{ color: GREEN }}>alpha ❯ </span>
              {cursor}
            </div>
          </div>
        </MiniPane>
      </div>
    </MiniWindow>
  )
}

// ── Remote sessions ───────────────────────────────────────────────────

/** The switcher's dot: solid green for a machine that is up, a gray ring for one that isn't connected. */
function MachineDot({ up }: { up?: boolean }) {
  return (
    <span style={{ display: "flex", justifyContent: "center", width: u(20), flex: "none" }}>
      <span style={{ width: u(10), height: u(10), boxSizing: "border-box", borderRadius: "50%", ...(up ? { background: C.green } : { border: `${u(1.5)} solid ${C.icon}` }) }} />
    </span>
  )
}

function MachineRow({ children, icon, checked, className }: { children: ReactNode; icon: ReactNode; checked?: boolean; className?: string }) {
  return (
    <div className={className} style={{ display: "flex", alignItems: "center", gap: u(8), height: u(36), padding: `0 ${u(16)}`, ...type("baseMedium"), color: C.fg }}>
      {icon}
      <span style={{ flex: 1 }}>{children}</span>
      {checked ? hi(CheckIcon, C.icon, 16) : null}
    </div>
  )
}

const menuHead = (label: string) => <div style={{ padding: `${u(4)} ${u(16)}`, ...type("baseMedium"), color: C.muted }}>{label}</div>
const menuRule = <div style={{ height: u(1), margin: u(8), background: C.divider }} />

/**
 * A window on another machine: the machine switcher (`machine_switcher.rs`)
 * open at the left of the tab bar with `devbox` checked, that machine's
 * project and shell tabs beside it, and a shell running there. On hover the
 * pointer rests on another machine's row.
 */
export function DesktopRemoteVignette() {
  return (
    <MiniWindow
      scale={WIDER}
      titlebar={<TabBar machine="devbox" switcherOpen tabs={[{ label: "api" }, { label: "zsh", shell: true }]} selected={1} />}
    >
      <div style={{ display: "flex", height: u(296), padding: `${u(4)} ${u(EDGE)} ${u(EDGE)}` }}>
        <MiniPane focused header={shellHeader}>
          {/* Past the menu, which covers the pane's left. */}
          <div style={{ marginLeft: u(330) }}>
            <div>
              <span style={{ color: GREEN }}>~/api ❯ </span>uptime
            </div>
            <div>up 41 days</div>
            <div>
              <span style={{ color: GREEN }}>~/api ❯ </span>
              {cursor}
            </div>
          </div>
        </MiniPane>
      </div>
      <div
        style={{ position: "absolute", top: u(46), left: u(101), width: u(236), padding: `${u(8)} 0`, borderRadius: u(12), background: C.canvas, boxShadow: `0 0 0 1px ${C.divider}, var(--dt-chip-shadow)` }}
      >
        {menuHead("Local")}
        <MachineRow icon={<MachineDot up />}>laptop</MachineRow>
        {menuRule}
        {menuHead("Remote machines")}
        <MachineRow icon={<MachineDot up />} checked>
          devbox
        </MachineRow>
        <MachineRow className="transition-colors duration-200 motion-safe:group-hover:bg-[var(--dt-fill)]" icon={<MachineDot />}>
          build-server
        </MachineRow>
        {menuRule}
        <MachineRow icon={hi(PlusIcon, C.icon)}>Connect to remote</MachineRow>
      </div>
    </MiniWindow>
  )
}

// ── Review flow ───────────────────────────────────────────────────────

/** A row of the panel's nav. The panel is the card, so its current row's chip is the window's color. */
function PanelNav({ icon: Icon, label, chord, current }: { icon: typeof CheckIcon; label: string; chord: string; current?: boolean }) {
  return (
    <div style={{ borderRadius: u(17), background: current ? C.sidebar : undefined }}>
      <NavItem icon={hi(Icon, current ? C.accent : C.icon)} label={label} chord={chord} current={current} chip={false} />
    </div>
  )
}

/** One of the panel's info rows: the worktree, the branch, the pull request. */
function InfoRow({ icon, children }: { icon: ReactNode; children: ReactNode }) {
  return (
    <div style={{ display: "flex", alignItems: "center", gap: u(8), height: u(24), ...type("xsmall"), color: C.fg }}>
      {icon}
      <span style={{ display: "flex", flex: 1, alignItems: "center", gap: u(10), minWidth: 0, whiteSpace: "nowrap" }}>{children}</span>
    </div>
  )
}

/**
 * The Review view: its panel in the sidebar's column, with the keyboard, so it
 * is the card (back and the REVIEW status, the task, its worktree, branch and
 * pull request, its views, then Approve and Reject), beside the reviewer's
 * session. On hover Approve presses, then the actions give way to the
 * "Merging the PR…" line the panel shows while the gated merge runs (the
 * same two-beat timeline as the TUI vignette).
 */
export function DesktopReviewVignette() {
  return (
    <MiniWindow scale={WIDE} titlebar={<TabBar tabs={[{ label: "my-project" }]} selected={0} />}>
      <div style={{ display: "flex", gap: u(EDGE), padding: `${u(4)} ${u(EDGE)} ${u(EDGE)}` }}>
        <div style={{ ...CARD, display: "flex", flexDirection: "column", flex: "none", width: u(SIDEBAR_W), boxSizing: "border-box", padding: `${u(15)} ${u(12)} ${u(8)}` }}>
          <div style={{ display: "flex", alignItems: "center", gap: u(16), padding: `0 ${u(4)}` }}>
            <span style={{ display: "flex", alignItems: "center", justifyContent: "center", width: u(28), height: u(28), borderRadius: u(6), background: C.fill }}>
              {hi(ArrowLeftIcon, C.buttonIcon)}
            </span>
            <span style={{ display: "flex", alignItems: "center", gap: u(8) }}>
              <StatusGlyph kind="review" size={u(16)} color={C.purple} />
              <span style={{ ...type("xsmallSemibold"), color: C.fg }}>REVIEW</span>
            </span>
          </div>
          <div style={{ display: "flex", flexDirection: "column", gap: u(8), padding: `${u(20)} ${u(6)} ${u(20)}` }}>
            <span style={{ ...type("baseMedium"), color: C.loud }}>Wire up OAuth</span>
            <InfoRow icon={hi(FolderIcon, C.icon)}>…/my-project/.shelbi/wt/review</InfoRow>
            <InfoRow icon={<FigmaIcon kind="git-branch" size={u(20)} color={C.icon} />}>you/oauth-flow</InfoRow>
          </div>
          <div style={{ display: "flex", flexDirection: "column", gap: u(4) }}>
            <PanelNav icon={ChatBubbleOvalLeftEllipsisIcon} label="Reviewer" chord="⌃1" current />
            <PanelNav icon={ArrowsRightLeftIcon} label="View Diff" chord="⌃2" />
            <PanelNav icon={PencilSquareIcon} label="Edit in Vi" chord="⌃3" />
            <PanelNav icon={GlobeAltIcon} label="Web Browser" chord="⌃4" />
            <PanelNav icon={CommandLineIcon} label="Shell" chord="⌃5" />
          </div>
          <div style={{ ...type("smallMedium"), color: C.muted, padding: `${u(20)} ${u(8)} ${u(2)}` }}>Actions</div>
          <div style={{ display: "grid" }}>
            <div className="motion-safe:group-hover:[animation:desktopApproveLeave_2.4s_ease-in-out_forwards]" style={{ gridArea: "1 / 1", display: "flex", gap: u(12), padding: `${u(8)} 0` }}>
              <span style={{ position: "relative", display: "inline-flex" }}>
                <SmallButton style={{ background: "var(--dt-success-fill)", color: C.successLabel, paddingLeft: u(8) }}>
                  {hi(CheckIcon, C.successLabel, 18)}
                  Approve
                </SmallButton>
                {/* The press: Approve's pressed fill fades in over its rest fill. */}
                <span
                  className="opacity-0 motion-safe:group-hover:[animation:reviewApprovePress_2.4s_ease-in-out_forwards]"
                  style={{ position: "absolute", inset: 0, borderRadius: u(6), background: "color-mix(in srgb, var(--dt-icon-green) 30%, transparent)" }}
                />
              </span>
              <SmallButton style={{ background: C.dangerFill, color: C.dangerLabel, paddingLeft: u(8) }}>
                {hi(XMarkIcon, C.dangerLabel, 18)}
                Reject
              </SmallButton>
            </div>
            <div
              className="opacity-0 motion-safe:group-hover:[animation:reviewMerging_2.4s_ease-in-out_forwards]"
              style={{ gridArea: "1 / 1", alignSelf: "center", padding: `${u(8)} ${u(8)}`, ...type("smallMedium"), color: "var(--dt-warning)" }}
            >
              Merging the PR…
            </div>
          </div>
        </div>
        <MiniPane header={<PaneHeader runner="Claude Code" />}>
          <div>
            <span style={{ color: GREEN }}>⏺ </span>
            <span style={{ fontWeight: 700 }}>Bash</span>(test)
          </div>
          <div style={{ color: DIM }}>  ⎿ 31 passed</div>
          <div> </div>
          <div style={{ fontWeight: 700 }}>  Verification</div>
          <div style={{ color: GREEN }}>  ✓ Sign in</div>
          <div style={{ color: GREEN }}>  ✓ Sign out</div>
          <div style={{ color: GREEN }}>  ✓ Expiry</div>
          <div> </div>
          <div style={{ color: "var(--dt-term-cyan)" }}>  Ready for you.</div>
        </MiniPane>
      </div>
    </MiniWindow>
  )
}

// ── Plain-file state ──────────────────────────────────────────────────

function Checkbox({ checked }: { checked: boolean }) {
  return (
    <span
      style={{
        display: "flex",
        alignItems: "center",
        justifyContent: "center",
        width: u(16),
        height: u(16),
        borderRadius: u(4),
        flex: "none",
        background: checked ? "var(--dt-check-fill)" : C.card,
        boxShadow: checked ? undefined : `inset 0 0 0 ${u(1)} var(--dt-input-border)`,
        color: "#fff",
      }}
    >
      {checked ? (
        <svg viewBox="0 0 12 12" fill="none" stroke="currentColor" strokeWidth={1.75} strokeLinecap="round" strokeLinejoin="round" style={{ width: u(12), height: u(12) }}>
          <path d="M2.5 6.2L5 8.5L9.5 3.5" />
        </svg>
      ) : null}
    </span>
  )
}

function Prop({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div style={{ display: "flex", alignItems: "center", minHeight: u(30) }}>
      <span style={{ width: u(110), flex: "none", ...type("small"), color: C.muted }}>{label}</span>
      {children}
    </div>
  )
}

/**
 * A task open in the task pane (`views/task_detail.rs`): the task's
 * markdown file drawn as a document, its frontmatter as properties (status,
 * workflow, branch) over the Description and Acceptance criteria sections.
 * On hover the next acceptance item checks off, the way an edit lands back
 * in the file.
 */
export function DesktopTaskFileVignette() {
  const status = STATUS.yellow
  return (
    <MiniWindow background={C.canvas}>
      <div style={{ display: "flex", alignItems: "center", gap: u(8), height: u(52), padding: `0 ${u(12)}`, background: C.toolbar }}>
        <span style={{ ...type("baseSemibold"), color: C.loud, flex: 1 }}>Task / metrics-api-endpoint</span>
        {hi(EllipsisVerticalIcon, C.buttonIcon)}
        {hi(XMarkIcon, C.buttonIcon)}
      </div>
      <div style={{ display: "flex", flexDirection: "column", padding: `${u(16)} ${u(20)} ${u(18)}` }}>
        <div style={{ fontSize: u(24), lineHeight: u(32), fontWeight: 600, color: C.loud, marginBottom: u(12) }}>Metrics API endpoint</div>
        <Prop label="Status">
          <span style={{ display: "flex", alignItems: "center", gap: u(6), ...type("smallMedium"), color: C.loud }}>
            <StatusGlyph kind={status.kind} size={u(16)} color={status.panelColor} />
            In Progress
            <FigmaIcon kind="chevron-down-small" size={u(18)} color={C.buttonIcon} />
          </span>
        </Prop>
        <Prop label="Workflow">
          <span style={{ display: "flex", alignItems: "center", gap: u(6), ...type("smallMedium"), color: C.loud }}>
            App
            <FigmaIcon kind="chevron-down-small" size={u(18)} color={C.buttonIcon} />
          </span>
        </Prop>
        <Prop label="Priority">
          <span style={{ display: "flex", alignItems: "center", gap: u(6), ...type("smallMedium"), color: C.loud }}>
            1 in queue
            <FigmaIcon kind="chevron-down-small" size={u(18)} color={C.buttonIcon} />
          </span>
        </Prop>
        <Prop label="Branch">
          <span style={{ fontFamily: "var(--font-mono)", fontSize: u(13), color: C.fg }}>you/metrics-api-endpoint</span>
        </Prop>
        <div style={{ height: u(1), background: C.divider, margin: `${u(12)} 0` }} />
        <div style={{ ...type("baseSemibold"), color: C.loud, marginBottom: u(6) }}>Acceptance criteria</div>
        {["Returns signups, active users, and revenue", "Respects from/to; defaults to 30 days"].map((t) => (
          <div key={t} style={{ display: "flex", alignItems: "center", gap: u(10), height: u(28), ...type("base"), color: C.fg }}>
            <Checkbox checked />
            {t}
          </div>
        ))}
        <div style={{ display: "flex", alignItems: "center", gap: u(10), height: u(28), ...type("base"), color: C.fg }}>
          <span style={{ display: "grid" }}>
            <span className="transition-opacity duration-300 motion-safe:group-hover:opacity-0" style={{ gridArea: "1 / 1" }}>
              <Checkbox checked={false} />
            </span>
            <span className="opacity-0 transition-opacity duration-300 motion-safe:group-hover:opacity-100" style={{ gridArea: "1 / 1" }}>
              <Checkbox checked />
            </span>
          </span>
          Empty ranges read 0, not null
        </div>
      </div>
    </MiniWindow>
  )
}
