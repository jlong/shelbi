"use client"

import type { CSSProperties, ReactNode } from "react"
import { ArrowLeftIcon, ChevronRightIcon, EllipsisVerticalIcon, PlusIcon, XMarkIcon } from "@heroicons/react/24/outline"
import { REVIEW_INSTRUCTIONS_SOURCE } from "../KanbanMockup"
import { FigmaIcon, StatusGlyph, type StatusKind } from "./DesktopIcons"
import { C, DesktopWindow, SmallButton, type, u } from "./DesktopMockup"

/**
 * The Desktop variants of the value-prop editors: where the TUI shows an
 * agent's `instructions.md` and a workflow's YAML open in vim, the desktop
 * edits the same files in Settings, so these draw Settings ▸ Agents' agent
 * editor (`views/agent_editor.rs`) and Settings ▸ Workflows' Builder
 * (`views/workflow_builder.rs`), with the same content as the TUI mockups:
 * the Adversarial Review agent and the `feature` workflow.
 *
 * Both editors take the whole window (the app hides the sidebar column and
 * the tab bar while one is open, `app.rs` `editing_workflow`, so the
 * header's back button sits beside the traffic lights)
 * and are fluid, as the app's layouts are: the window fills its slot, and
 * one point scales with the slot's width through a container query unit, so
 * the edge-bleeding value-prop panels stay proportioned at any viewport.
 */

/** One point for an editor window in a slot `container-type: inline-size` wide. */
const EDITOR_SCALE = { ["--u" as string]: "clamp(0.3px, calc(100cqw / 900), 0.8px)" } as CSSProperties
const EDITOR_H = 860

/** The editor's header band: back (beside the traffic lights), the name and its badge, `center`, Save changes and ⋮. */
function EditorHeader({ name, badge, center }: { name: string; badge?: string; center?: ReactNode }) {
  return (
    <div style={{ position: "relative", display: "flex", flex: "none", alignItems: "center", height: u(52), padding: `0 ${u(12)} 0 ${u(91)}`, background: C.toolbar, gap: u(8) }}>
      <span style={{ display: "flex", alignItems: "center", justifyContent: "center", width: u(32), height: u(32), color: C.buttonIcon }}>
        <ArrowLeftIcon aria-hidden="true" style={{ width: u(20), height: u(20) }} />
      </span>
      <span style={{ ...type("baseSemibold"), color: C.loud }}>{name}</span>
      {badge ? <span style={{ padding: `0 ${u(4)}`, borderRadius: u(2), background: C.fill, ...type("xsmallMedium"), color: C.fg }}>{badge}</span> : null}
      {center ? <div style={{ position: "absolute", left: "50%", transform: "translateX(-50%)" }}>{center}</div> : null}
      <span style={{ flex: 1 }} />
      <SmallButton select style={{ opacity: 0.4 }}>
        Save changes
      </SmallButton>
      <EllipsisVerticalIcon aria-hidden="true" style={{ width: u(20), height: u(20), color: C.buttonIcon, flex: "none" }} />
    </div>
  )
}

function Field({ label, children, style }: { label: string; children: ReactNode; style?: CSSProperties }) {
  return (
    <div style={{ display: "flex", flexDirection: "column", gap: u(8), ...style }}>
      <span style={{ ...type("base"), color: C.fg }}>{label}</span>
      {children}
    </div>
  )
}

/** A text field: the textbox well (`surface/depth-0`) with its `stroke/dark` edge. */
function TextBox({ value }: { value: string }) {
  return (
    <div style={{ display: "flex", alignItems: "center", height: u(32), padding: `0 ${u(8)}`, borderRadius: u(6), background: C.card, border: `${u(1)} solid ${C.inputBorder}`, ...type("base"), color: C.loud, whiteSpace: "nowrap", overflow: "hidden" }}>
      {value}
    </div>
  )
}

/** A dropdown: the overlay fill, the value, the chevron. */
function Select({ value }: { value: string }) {
  return (
    <div style={{ display: "flex", alignItems: "center", height: u(32), padding: `0 ${u(8)} 0 ${u(12)}`, borderRadius: u(6), background: C.fill, ...type("smallMedium"), color: C.loud }}>
      <span style={{ flex: 1 }}>{value}</span>
      <FigmaIcon kind="chevron-down-small" size={u(20)} color={C.buttonIcon} />
    </div>
  )
}

const sectionTitle = (text: string) => <span style={{ ...type("baseSemibold"), color: C.loud }}>{text}</span>
const footnote = (text: string) => <span style={{ ...type("small"), color: C.muted }}>{text}</span>

/** "Agents provide specialization": the Adversarial Review agent open in Settings ▸ Agents. */
export function DesktopAgentEditorMockup() {
  return (
    <div style={{ containerType: "inline-size" }}>
      <div style={EDITOR_SCALE}>
        <DesktopWindow height={EDITOR_H} label="The Shelbi desktop app's agent editor, showing the adversarial review agent's instructions">
          <EditorHeader name="adversarial" badge="Default" />
          <div style={{ display: "flex", flexDirection: "column", flex: 1, minHeight: 0, gap: u(32), padding: `${u(32)} ${u(32)} 0`, overflow: "hidden" }}>
            <div style={{ display: "flex", gap: u(16) }}>
              <Field label="Name" style={{ width: u(240), flex: "none" }}>
                <TextBox value="adversarial" />
              </Field>
              <Field label="Description" style={{ flex: 1, minWidth: 0 }}>
                <TextBox value="Adversarial code review before a human sees the branch" />
              </Field>
            </div>
            <div style={{ display: "flex", flexWrap: "wrap", gap: u(32), flex: 1, minHeight: 0 }}>
              <div style={{ display: "flex", flexDirection: "column", gap: u(12), flex: `1 1 ${u(360)}`, minWidth: 0 }}>
                <div style={{ display: "flex", alignItems: "baseline" }}>
                  {sectionTitle("Instructions")}
                  <span style={{ flex: 1 }} />
                  <span style={{ ...type("small"), color: C.muted }}>Markdown</span>
                </div>
                {footnote("Define how this agent approaches a task and when its work is complete.")}
                <div
                  style={{
                    height: u(330),
                    padding: u(16),
                    borderRadius: u(8),
                    background: C.card,
                    border: `${u(1)} solid ${C.inputBorder}`,
                    overflow: "hidden",
                    fontFamily: "var(--font-mono)",
                    fontSize: u(14),
                    lineHeight: u(18),
                    color: C.fg,
                    whiteSpace: "pre-wrap",
                  }}
                >
                  {REVIEW_INSTRUCTIONS_SOURCE.join("\n")}
                </div>
                {footnote("Shared project instructions are included before these instructions.")}
                <div style={{ display: "flex", alignItems: "center", gap: u(8), marginTop: u(16) }}>
                  {sectionTitle("Skills")}
                  <span style={{ ...type("small"), color: C.muted }}>0</span>
                  <span style={{ flex: 1 }} />
                  <SmallButton style={{ paddingLeft: u(8) }}>
                    <PlusIcon aria-hidden="true" style={{ width: u(18), height: u(18), color: C.buttonIcon }} />
                    Add skill
                  </SmallButton>
                </div>
                <div style={{ display: "flex", flexDirection: "column", gap: u(8), padding: u(16), borderRadius: u(8), border: `${u(1)} solid ${C.inputBorder}` }}>
                  <span style={{ ...type("baseMedium"), color: C.fg }}>No skills added</span>
                  {footnote("Add reusable instructions for tasks this agent performs often.")}
                </div>
              </div>
              <div style={{ display: "flex", flexDirection: "column", gap: u(12), flex: `0 1 ${u(380)}`, minWidth: 0 }}>
                {sectionTitle("Runner preferences")}
                {footnote("Choose the runner and defaults recommended for this role.")}
                <Field label="Preferred runner">
                  <Select value="Claude Code" />
                </Field>
                <Field label="Model">
                  <Select value="Use runner default" />
                </Field>
                <Field label="Reasoning effort">
                  <Select value="Use runner default" />
                </Field>
                <Field label="Permissions">
                  <Select value="Use project settings" />
                </Field>
                {footnote("Model and effort apply to Claude Code. Project settings can override these preferences.")}
                <div style={{ height: u(1), background: C.divider, margin: `${u(12)} 0` }} />
                {sectionTitle("Workflow assignments")}
                {footnote("This agent runs when a task enters the assigned status.")}
                <div style={{ display: "flex", alignItems: "center", gap: u(6), height: u(32), padding: `0 ${u(8)} 0 ${u(6)}`, borderRadius: u(6), background: C.fill, ...type("smallMedium"), color: C.loud }}>
                  <StatusGlyph kind="in-progress" size={u(20)} color={C.accent} />
                  <span style={{ flex: 1 }}>feature / Agent Review</span>
                  <ChevronRightIcon aria-hidden="true" style={{ width: u(20), height: u(20), color: C.buttonIcon }} />
                </div>
                {footnote("Manage assignments in Workflows.")}
              </div>
            </div>
          </div>
        </DesktopWindow>
      </div>
    </div>
  )
}

// ── Workflow Builder ──────────────────────────────────────────────────

/** A status category, as `shelbi_core::StatusCategory` names them. */
type Category = "backlog" | "ready" | "active" | "handoff" | "done" | "archived"

/** A category's glyph and color (`style.rs` `status_glyph_for`). */
const CATEGORY: Record<Category, { kind: StatusKind; color: string; label: string }> = {
  backlog: { kind: "backlog", color: C.icon, label: "Backlog" },
  ready: { kind: "todo", color: C.icon, label: "Ready" },
  active: { kind: "in-progress", color: C.accent, label: "Active" },
  handoff: { kind: "review", color: C.purple, label: "Handoff" },
  done: { kind: "done", color: C.green, label: "Done" },
  archived: { kind: "canceled", color: C.muted, label: "Archived" },
}

type Pt = [number, number]
type GraphNode = { id: string; name: string; category: Category; owner: "User" | "Agent"; agent?: string; x: number; y: number }
type GraphLabel = { lines: string[]; above?: { x: number; bottom: number }; beside?: { left: number; y: number } }
type GraphEdge = { order?: boolean; points: Pt[]; label?: GraphLabel }

// The `feature` workflow the TUI mockup opens in vim (`feature.yaml`):
// backlog → in-progress → agent-review → qa → security → review → done, the
// developer, adversarial, QA and security agents owning the agent stages
// (Agent Review, QA and Security are Active statuses the project adds to its
// `statuses.yaml`). Every position, route and label below is what
// `shelbi_app::settings::workflow_graph::Graph::of` lays out for it, in graph
// points at 100%: the statuses in flight down the left column, Review and
// Done to the right.
const NODE_W = 216
const NODE_H = 88
const GRAPH_W = 776
const GRAPH_H = 1144
const INITIAL = "backlog"
const NODES: GraphNode[] = [
  { id: "backlog", name: "Backlog", category: "backlog", owner: "User", x: 48, y: 64 },
  { id: "in-progress", name: "In Progress", category: "active", owner: "Agent", agent: "developer", x: 48, y: 240 },
  { id: "agent-review", name: "Agent Review", category: "active", owner: "Agent", agent: "adversarial", x: 48, y: 448 },
  { id: "qa", name: "QA", category: "active", owner: "Agent", agent: "qa", x: 48, y: 624 },
  { id: "security", name: "Security", category: "active", owner: "Agent", agent: "security", x: 48, y: 800 },
  { id: "review", name: "Review", category: "handoff", owner: "User", x: 432, y: 800 },
  { id: "done", name: "Done", category: "done", owner: "User", x: 432, y: 1008 },
]
// The transitions, with their actions (`action_label`). Each already joins
// two consecutive statuses, so no dashed status-order edge is drawn.
const TRANSITIONS: { from: string; to: string; actions: string[] }[] = [
  { from: "backlog", to: "in-progress", actions: [] },
  { from: "in-progress", to: "agent-review", actions: ["Push branch", "Open PR"] },
  { from: "agent-review", to: "qa", actions: [] },
  { from: "qa", to: "security", actions: [] },
  { from: "security", to: "review", actions: [] },
  { from: "review", to: "done", actions: ["Merge", "Delete branch"] },
]
const EDGES: GraphEdge[] = [
  { points: [[156, 152], [156, 240]] },
  { points: [[156, 328], [156, 448]], label: { lines: ["Push branch", "Open PR"], beside: { left: 168, y: 388 } } },
  { points: [[156, 536], [156, 624]] },
  { points: [[156, 712], [156, 800]] },
  { points: [[264, 844], [432, 844]] },
  { points: [[540, 888], [540, 1008]], label: { lines: ["Merge", "Delete branch"], beside: { left: 552, y: 948 } } },
]

/** The graph's lines: `gray` at 60% (`graph_line`). */
const GRAPH_LINE = "color-mix(in srgb, var(--dt-icon) 66.7%, transparent)"
/** A bend's corner radius, an arrowhead's length and half width. */
const BEND = 12
const ARROW_LEN = 6
const ARROW_HALF = 4

/** An edge as `paint_stroke` draws it: rounded bends, then an open arrowhead at its tip. */
function edgePath(points: Pt[]): string {
  const len = (a: Pt, b: Pt) => Math.hypot(a[0] - b[0], a[1] - b[1])
  const toward = (from: Pt, to: Pt, d: number): Pt => {
    const l = Math.max(len(from, to), 0.001)
    return [from[0] + ((to[0] - from[0]) / l) * d, from[1] + ((to[1] - from[1]) / l) * d]
  }
  let d = `M${points[0][0]} ${points[0][1]}`
  for (let i = 1; i < points.length - 1; i++) {
    const [a, c, n] = [points[i - 1], points[i], points[i + 1]]
    const r = Math.min(BEND, len(a, c) / 2, len(c, n) / 2)
    const p = toward(c, a, r)
    const q = toward(c, n, r)
    d += ` L${p[0]} ${p[1]} Q${c[0]} ${c[1]} ${q[0]} ${q[1]}`
  }
  const tip = points[points.length - 1]
  const prev = points[points.length - 2]
  d += ` L${tip[0]} ${tip[1]}`
  const l = Math.max(len(prev, tip), 0.001)
  const [dx, dy] = [(tip[0] - prev[0]) / l, (tip[1] - prev[1]) / l]
  const back: Pt = [tip[0] - dx * ARROW_LEN, tip[1] - dy * ARROW_LEN]
  d += ` M${back[0] - dy * ARROW_HALF} ${back[1] + dx * ARROW_HALF} L${tip[0]} ${tip[1]} L${back[0] + dy * ARROW_HALF} ${back[1] - dx * ARROW_HALF}`
  return d
}

/** X-Small (12/16) at the canvas's zoom, as `zoomed` scales it. */
const xsmallAt = (z: number): CSSProperties => ({ fontSize: u(12 * z), lineHeight: u(16 * z) })

/**
 * The graph frame at zoom `z` (`render_graph`): the edges (status order
 * dashed, transitions solid, each with its arrowhead), the actions' labels on
 * the canvas's color, the nodes (the selected one ringed), and the legend.
 */
function Graph({ z, selected }: { z: number; selected: string }) {
  return (
    <div style={{ position: "relative", flex: "none", width: u(GRAPH_W * z), height: u(GRAPH_H * z) }}>
      <svg aria-hidden="true" viewBox={`0 0 ${GRAPH_W} ${GRAPH_H}`} style={{ position: "absolute", inset: 0, width: "100%", height: "100%", overflow: "visible" }}>
        {EDGES.map((e, i) => (
          <path
            key={i}
            d={edgePath(e.points)}
            fill="none"
            stroke={GRAPH_LINE}
            strokeWidth={1.5}
            strokeDasharray={e.order ? "5.5 2.5" : undefined}
          />
        ))}
      </svg>
      {EDGES.filter((e) => e.label).map((e, i) => {
        const label = e.label!
        const h = label.lines.length * 16 + 8
        const chip = (
          <div style={{ display: "flex", flexDirection: "column", flex: "none", padding: u(4 * z), background: C.canvas, ...xsmallAt(z), color: C.muted, whiteSpace: "nowrap" }}>
            {label.lines.map((line) => (
              <span key={line}>{line}</span>
            ))}
          </div>
        )
        return label.above ? (
          // A wide, empty holder centers the chip on its line.
          <div
            key={i}
            style={{ position: "absolute", left: u((label.above.x - 200) * z), top: u((label.above.bottom - h) * z), width: u(400 * z), display: "flex", justifyContent: "center" }}
          >
            {chip}
          </div>
        ) : (
          <div key={i} style={{ position: "absolute", left: u(label.beside!.left * z), top: u((label.beside!.y - h / 2) * z) }}>
            {chip}
          </div>
        )
      })}
      {NODES.map((n) => {
        const cat = CATEGORY[n.category]
        const ringed = n.id === selected
        const border = ringed ? 2 : 1
        return (
          <div
            key={n.id}
            style={{
              position: "absolute",
              left: u(n.x * z),
              top: u(n.y * z),
              width: u(NODE_W * z),
              height: u(NODE_H * z),
              boxSizing: "border-box",
              display: "flex",
              flexDirection: "column",
              justifyContent: "center",
              gap: u(8 * z),
              padding: `0 calc(${u(16 * z)} - ${border}px)`,
              borderRadius: u(6 * z),
              border: `${border}px solid ${ringed ? C.focusRing : C.divider}`,
              background: C.search,
            }}
          >
            <div style={{ display: "flex", alignItems: "center", gap: u(8 * z), overflow: "hidden" }}>
              <StatusGlyph kind={cat.kind} size={u(20 * z)} color={cat.color} />
              <span style={{ fontSize: u(14 * z), lineHeight: u(18 * z), fontWeight: 600, color: C.loud, whiteSpace: "nowrap" }}>{n.name}</span>
            </div>
            <div style={{ display: "flex", alignItems: "center", gap: u(8 * z), overflow: "hidden", ...xsmallAt(z), whiteSpace: "nowrap" }}>
              <span style={{ color: C.muted }}>
                {n.owner} · {n.agent ?? "None"}
              </span>
              {n.id === INITIAL ? <span style={{ fontWeight: 500, color: C.link }}>Initial</span> : null}
            </div>
          </div>
        )
      })}
      {/* The legend under the graph: Status order dashed, Transition actions solid. */}
      <div style={{ position: "absolute", left: u(24 * z), top: u((GRAPH_H - 26) * z), width: u(300 * z), height: u(16 * z), ...xsmallAt(z), color: C.muted }}>
        <svg aria-hidden="true" viewBox="0 0 300 16" style={{ position: "absolute", inset: 0, width: "100%", height: "100%", overflow: "visible" }}>
          <g stroke={GRAPH_LINE} strokeWidth={1.5} strokeLinecap="round">
            <path d="M-0.75 8H2.75M5.25 8H10.75M13.25 8H16.75M131 8H147" />
          </g>
        </svg>
        <span style={{ position: "absolute", left: u(24 * z), top: 0, whiteSpace: "nowrap" }}>Status order</span>
        <span style={{ position: "absolute", left: u(155 * z), top: 0, whiteSpace: "nowrap" }}>Transition actions</span>
      </div>
    </div>
  )
}

/** A Button (`style::content_button`) at Small or Base: the overlay fill, an optional 20pt left icon hanging into its slot. */
function Button({ children, icon, size = "small", tone = "secondary", style }: { children: ReactNode; icon?: ReactNode; size?: "small" | "base"; tone?: "secondary" | "danger"; style?: CSSProperties }) {
  const base = size === "base"
  // The slot (14pt at Base, 12pt at Small) is narrower than the 20pt glyph, which hangs past its outer edge.
  const slot = base ? 14 : 12
  return (
    <span
      style={{
        display: "inline-flex",
        flex: "none",
        alignItems: "center",
        justifyContent: "center",
        gap: u(base ? 6 : 4),
        height: u(base ? 32 : 28),
        padding: `0 ${u(12)} 0 ${u(icon ? 12 + slot - 20 : 12)}`,
        borderRadius: u(6),
        background: tone === "danger" ? C.dangerFill : C.fill,
        color: tone === "danger" ? C.dangerLabel : C.loud,
        whiteSpace: "nowrap",
        ...type(base ? "baseMedium" : "smallMedium"),
        ...style,
      }}
    >
      {icon}
      {children}
    </span>
  )
}

const plus = <PlusIcon aria-hidden="true" style={{ width: u(20), height: u(20), color: C.buttonIcon, flex: "none" }} />

/** A picker (`picker`): a Base Secondary button filling its row, an optional status glyph, the choice, the chevron. */
function Picker({ value, category }: { value: string; category?: Category }) {
  return (
    <div style={{ display: "flex", alignItems: "center", gap: u(6), height: u(32), padding: `0 ${u(6)} 0 ${u(category ? 6 : 12)}`, borderRadius: u(6), background: C.fill, ...type("baseMedium"), color: C.loud }}>
      {category ? <StatusGlyph kind={CATEGORY[category].kind} size={u(20)} color={CATEGORY[category].color} /> : null}
      <span style={{ flex: 1, minWidth: 0, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>{value}</span>
      <FigmaIcon kind="chevron-down-small" size={u(20)} color={C.buttonIcon} />
    </div>
  )
}

/** A labeled control in the inspector (`labeled`): the Base label, 6pt, the control, the X-Small helper. */
function Labeled({ label, help, children }: { label: string; help?: string; children: ReactNode }) {
  return (
    <div style={{ display: "flex", flexDirection: "column", gap: u(6) }}>
      <span style={{ ...type("base"), color: C.loud }}>{label}</span>
      {children}
      {help ? <span style={{ ...type("xsmall"), color: C.muted }}>{help}</span> : null}
    </div>
  )
}

const rule = <div style={{ flex: "none", height: u(1), background: C.divider }} />

/**
 * The inspector with a status selected (`status_panel`): the Status heading
 * and its close, the status picker, its category, Owner, Agent, Workspace
 * tags, Initial status, its outgoing transitions, and Remove from workflow.
 */
function StatusInspector({ id }: { id: string }) {
  const node = NODES.find((n) => n.id === id)!
  const outgoing = TRANSITIONS.filter((t) => t.from === id).map((t) => {
    const to = NODES.find((n) => n.id === t.to)!.name
    return t.actions.length ? `${to} · ${t.actions.join(", ")}` : to
  })
  return (
    <div style={{ display: "flex", flexDirection: "column", flex: "none", gap: u(16), width: u(320), padding: u(16), borderRadius: u(6), border: `${u(1)} solid ${C.divider}`, background: C.search, overflow: "hidden" }}>
      <div style={{ display: "flex", alignItems: "center", gap: u(8) }}>
        <span style={{ ...type("baseSemibold"), color: C.loud }}>Status</span>
        <span style={{ flex: 1 }} />
        <span style={{ display: "flex", alignItems: "center", justifyContent: "center", width: u(24), height: u(24), borderRadius: u(6), background: C.fill }}>
          <XMarkIcon aria-hidden="true" style={{ width: u(18), height: u(18), color: C.icon }} />
        </span>
      </div>
      <Labeled label="Status">
        <Picker value={node.name} category={node.category} />
      </Labeled>
      <div style={{ display: "flex", flexDirection: "column", gap: u(4) }}>
        <span style={{ ...type("small"), color: C.muted }}>Category</span>
        <span style={{ ...type("baseMedium"), color: C.fg }}>{CATEGORY[node.category].label}</span>
      </div>
      {rule}
      <Labeled label="Owner">
        <Picker value={node.owner} />
      </Labeled>
      <Labeled label="Agent">
        <Picker value={node.agent ?? "None"} />
      </Labeled>
      <Labeled label="Workspace tags" help="Only workspaces with these tags.">
        <div style={{ display: "flex", alignItems: "center", height: u(32), padding: `0 ${u(8)}`, borderRadius: u(6), background: C.card, border: `${u(1)} solid ${C.inputBorder}`, ...type("base"), color: C.muted }}>
          Any workspace
        </div>
      </Labeled>
      <div style={{ display: "flex", alignItems: "center", gap: u(8) }}>
        <span style={{ ...type("small"), color: C.fg }}>Initial status</span>
        <span style={{ flex: 1 }} />
        <Button>Set as initial</Button>
      </div>
      {rule}
      <div style={{ display: "flex", flexDirection: "column", gap: u(8) }}>
        <span style={{ ...type("smallMedium"), fontWeight: 600, color: C.loud }}>Outgoing transitions</span>
        {outgoing.map((label) => (
          <Button key={label} style={{ width: "100%", boxSizing: "border-box" }}>
            {label}
          </Button>
        ))}
        <div style={{ display: "flex" }}>
          <Button icon={plus}>Add transition</Button>
        </div>
      </div>
      <span style={{ flex: 1 }} />
      <div style={{ display: "flex" }}>
        <Button tone="danger">Remove from workflow</Button>
      </div>
    </div>
  )
}

/** The Builder | Form segmented control (`controls::segmented_track`), Builder chosen. */
function ModeSwitch() {
  return (
    <div style={{ display: "flex", gap: u(2), padding: u(3), borderRadius: u(8), background: C.search }}>
      {["Builder", "Form"].map((m, i) => (
        <span key={m} style={{ display: "flex", alignItems: "center", height: u(26), padding: `0 ${u(12)}`, borderRadius: u(6), background: i === 0 ? C.canvas : undefined, ...type("baseMedium"), color: i === 0 ? C.loud : C.fg }}>
          {m}
        </span>
      ))}
    </div>
  )
}

const HINT = "Hover over a status, then drag a handle to add a transition."
/**
 * The canvas after Fit (`Viewport::fit`): the canvas is 710pt tall inside
 * its edge (the 860pt window less the 52pt titlebar, the 24pt insets, the
 * 32pt toolbar and its 16pt gap), so the 1144pt graph fits at 62%, its top
 * at the canvas's (the pan centers what's left over, none here).
 */
const ZOOM = 710 / GRAPH_H
/** The status the inspector shows: the adversarial agent's stage, which the agent editor assigns. */
const SELECTED = "agent-review"

/**
 * "Workflows provide boundaries": the `feature` workflow open in the Workflow
 * Builder (`workflow_builder.rs` `render_builder`): the titlebar, then 24pt
 * in, the toolbar (Add status, Add transition, the hint; Fit and the zoom
 * picker) over the canvas and, with a status selected, the 320pt inspector
 * beside it, 16pt apart.
 */
export function DesktopWorkflowBuilderMockup() {
  return (
    <div style={{ containerType: "inline-size" }}>
      <div style={EDITOR_SCALE}>
        <DesktopWindow height={EDITOR_H} label="The Shelbi desktop app's workflow builder, showing the feature workflow's statuses and transitions">
          <EditorHeader name="feature" center={<ModeSwitch />} />
          <div style={{ display: "flex", flexDirection: "column", flex: 1, minHeight: 0, gap: u(16), padding: u(24) }}>
            <div style={{ display: "flex", alignItems: "center", flex: "none", gap: u(12), height: u(32), minWidth: 0 }}>
              <div style={{ display: "flex", flex: "none", gap: u(8) }}>
                <Button size="base" icon={plus}>
                  Add status
                </Button>
                <Button size="base" icon={plus}>
                  Add transition
                </Button>
              </div>
              <span style={{ flex: "0 1 auto", minWidth: 0, ...type("small"), color: C.muted, whiteSpace: "nowrap", overflow: "hidden", textOverflow: "ellipsis" }}>{HINT}</span>
              <span style={{ flex: 1 }} />
              <div style={{ display: "flex", flex: "none", alignItems: "center", gap: u(8) }}>
                <Button>Fit</Button>
                <Button style={{ paddingRight: u(6) }}>
                  {Math.round(ZOOM * 100)}%
                  <FigmaIcon kind="chevron-down-small" size={u(20)} color={C.buttonIcon} />
                </Button>
              </div>
            </div>
            <div style={{ display: "flex", flex: 1, minHeight: 0, gap: u(16) }}>
              <div
                style={{ display: "flex", flexDirection: "column", alignItems: "center", flex: 1, minWidth: 0, overflow: "hidden", borderRadius: u(6), border: `${u(1)} solid ${C.divider}`, background: C.canvas }}
              >
                <Graph z={ZOOM} selected={SELECTED} />
              </div>
              <StatusInspector id={SELECTED} />
            </div>
          </div>
        </DesktopWindow>
      </div>
    </div>
  )
}
