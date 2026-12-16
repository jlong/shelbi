import { DESKTOP_INSTALL_COMMAND, INSTALL_COMMAND } from "@/components/InstallCommand"
import { CLIENTS, type ClientKind } from "@/lib/client-preference"
import { visibleComparisons, type Comparison } from "@/lib/comparisons"
import { getSections, humanizeSection, sortedDocs, type Doc } from "@/lib/docs"
import { INSTALL_METHODS, type InstallMethod } from "@/lib/install-methods"
import { OPERATING_SYSTEMS } from "@/lib/os-preference"

// Canonical origin for absolute links in the agent-facing artifacts. Kept in
// step with the `SITE_URL` in `app/layout.tsx`; both point at production.
export const SITE_URL = "https://shelbi.dev"
const REPO_URL = "https://github.com/jlong/shelbi"

/**
 * The one-paragraph summary every agent-facing file opens with (the llms.txt
 * blockquote). Matches the homepage hero's positioning: open source, terminal
 * multiplexer, agent orchestrator.
 */
export const SITE_TAGLINE =
  "Shelbi is an open source terminal multiplexer and agent orchestrator for coding agents, with a terminal UI (TUI) and a native desktop app. You talk to one orchestrator agent; it dispatches issues from a Kanban board to agents working in parallel workspaces, each with its own git worktree, on this machine or on others over SSH."

/** Headers shared by every agent-facing text route (statically generated). */
export const TEXT_HEADERS = {
  "content-type": "text/plain; charset=utf-8",
  "cache-control": "public, max-age=0, must-revalidate",
} as const

const CLIENT_LABELS = { Tui: "TUI", Desktop: "Desktop app" } as const

const CALLOUT_LABELS: Record<string, string> = {
  note: "Note",
  info: "Note",
  tip: "Tip",
  warning: "Warning",
  danger: "Warning",
  error: "Warning",
}

/** Read one `name="value"` attribute out of a JSX tag's attribute string. */
function attr(attrs: string, name: string): string | undefined {
  return new RegExp(`\\b${name}="([^"]*)"`).exec(attrs)?.[1]
}

/**
 * Turn an MDX body into plain markdown an agent can read: every JSX component
 * the docs embed is converted to its markdown equivalent or dropped, MDX
 * comments are removed, and site-relative links become absolute so a page
 * still resolves when it's read outside shelbi.dev.
 *
 * - `<CopyPromptBanner prompt=… />` → the prompt as a fenced block.
 * - `<InstallCommand />` → both install commands, each under its client label.
 * - `<Tui>…</Tui>` / `<Desktop>…</Desktop>` → both variants, labeled. See
 *   {@link labelClientVariants}.
 * - `<Callout type title>…</Callout>` → a blockquote led by `**Note: title**`.
 * - `<Steps><Step title>…</Step></Steps>` → `**Step N: title**` leads.
 * - `<CodeTabs><CodeTab label>…</CodeTab></CodeTabs>` → `**label:**` leads.
 * - `{/* … *\/}` MDX comments → removed.
 * - any other self-closing PascalCase component (`<AppMockup … />`,
 *   `<ClientMockup … />`) is a visual mockup and is dropped.
 *
 * All-caps placeholder tokens like `<ID>` or `<NAME>` live inside code and are
 * *not* JSX; every component pattern below needs a lowercase letter in the tag
 * name, so those are left untouched. {@link findMarkupLeaks} guards the result.
 */
export function mdxToMarkdown(raw: string): string {
  let body = raw

  // MDX comments carry notes for maintainers, never content.
  body = body.replace(/\{\/\*[\s\S]*?\*\/\}/g, "")

  // `<CopyPromptBanner … />` → blockquote lead (title: description) plus the
  // prompt as a fenced block. Attributes may span several lines because the
  // prompt is a multi-line template literal, so match across newlines. Both
  // authoring forms are supported: a `prompt={`…`}` template literal and a
  // `prompt="…"` double-quoted string (which may itself contain backticks,
  // harmless inside the fence).
  body = body.replace(
    /<CopyPromptBanner\b([\s\S]*?)\/>/g,
    (_match, attrs: string) => {
      const prompt = (
        /prompt=\{`([\s\S]*?)`\}/.exec(attrs)?.[1] ??
        /prompt="([^"]*)"/.exec(attrs)?.[1]
      )?.trim()
      if (!prompt) return ""
      const title = attr(attrs, "title")
      const description = attr(attrs, "description")
      const lead = [title && `**${title}**`, description]
        .filter(Boolean)
        .join(": ")
      const heading = lead ? `> ${lead}\n\n` : ""
      return `${heading}\`\`\`text\n${prompt}\n\`\`\``
    },
  )

  // `<InstallCommand />` → both install commands, labeled like the other
  // per-client content; single source of truth shared with the rendered page.
  body = body.replace(
    /<InstallCommand\b[^>]*\/>/g,
    () =>
      [
        `**${CLIENT_LABELS.Tui}:**\n\n\`\`\`bash\n${INSTALL_COMMAND}\n\`\`\``,
        `**${CLIENT_LABELS.Desktop}:**\n\n\`\`\`bash\n${DESKTOP_INSTALL_COMMAND}\n\`\`\``,
      ].join("\n\n"),
  )

  body = labelClientVariants(body)

  // `<Callout>` → blockquote. The tags sit alone on their lines; the content
  // may hold paragraphs, lists or code fences, all of which nest in `>`.
  body = body.replace(
    /^[ \t]*<Callout\b([^>]*)>[ \t]*\n([\s\S]*?)\n[ \t]*<\/Callout>[ \t]*$/gm,
    (_match, attrs: string, content: string) => {
      const kind = CALLOUT_LABELS[attr(attrs, "type") ?? "note"] ?? "Note"
      const title = attr(attrs, "title")
      const lead = `**${title ? `${kind}: ${title}` : kind}**`
      const quoted = content
        .replace(/^\s*\n|\n\s*$/g, "")
        .split("\n")
        .map((line) => (line.trim() ? `> ${line}` : ">"))
      return [`> ${lead}`, ">", ...quoted].join("\n")
    },
  )

  // `<Steps>` → numbered bold leads, one per `<Step title>`.
  body = body.replace(/<Steps>([\s\S]*?)<\/Steps>/g, (_match, inner: string) => {
    let n = 0
    return inner
      .replace(/^[ \t]*<Step\b([^>]*)>[ \t]*$/gm, (_m, attrs: string) => {
        n += 1
        const title = attr(attrs, "title")
        return title ? `**Step ${n}: ${title}**` : `**Step ${n}**`
      })
      .replace(/^[ \t]*<\/Step>[ \t]*$/gm, "")
  })

  // `<CodeTabs>` → each tab's code under a bold `**label:**` lead.
  body = body
    .replace(/^[ \t]*<\/?CodeTabs\b[^>]*>[ \t]*$/gm, "")
    .replace(
      /^([ \t]*)<CodeTab\b([^>]*)>[ \t]*$/gm,
      (_m, indent: string, attrs: string) => `${indent}**${attr(attrs, "label") ?? "Code"}:**`,
    )
    .replace(/^[ \t]*<\/CodeTab>[ \t]*$/gm, "")

  // Any remaining self-closing PascalCase component on its own line (the tag
  // name must contain a lowercase letter, which excludes all-caps code
  // placeholders like `<ID>`). These are visual-only, so drop the line.
  body = body.replace(
    /^[ \t]*<[A-Z][A-Za-z0-9]*[a-z][A-Za-z0-9]*\b[^>]*\/>[ \t]*$/gm,
    "",
  )

  // Site-relative links → absolute, so they resolve wherever the text is read.
  body = body.replace(/\]\((\/[^)\s]*)\)/g, `](${SITE_URL}$1)`)

  // Collapse the blank runs left behind by removed components.
  return body.replace(/\n{3,}/g, "\n\n").trim()
}

/**
 * Markup that survived {@link mdxToMarkdown}: a JSX component tag (PascalCase
 * with a lowercase letter, so `<ID>` placeholders don't count) or an MDX
 * comment, found outside code fences and inline code. An empty list means the
 * markdown is clean.
 */
export function findMarkupLeaks(markdown: string): string[] {
  const prose = markdown
    .replace(/^([ \t]*>?[ \t]*)(`{3,}|~{3,})[^\n]*\n[\s\S]*?^\1\2[ \t]*$/gm, "")
    .replace(/`[^`\n]*`/g, "")
  const leaks = prose.match(/<\/?[A-Z][A-Za-z0-9]*[a-z][A-Za-z0-9]*(?=[\s/>])|\{\/\*/g)
  return [...new Set(leaks ?? [])]
}

/** Fail the build when a page's markdown still carries JSX or MDX syntax. */
function assertClean(markdown: string, source: string): string {
  const leaks = findMarkupLeaks(markdown)
  if (leaks.length > 0) {
    throw new Error(
      `${source}: MDX markup leaked into the agent-facing markdown (${leaks.join(", ")}). ` +
        "Teach mdxToMarkdown in lib/llms.ts how to render it.",
    )
  }
  return markdown
}

/**
 * One contentlayer doc as clean, agent-ready markdown: `# Title`, the summary
 * lead, then the converted body. Frontmatter is already split off by
 * contentlayer (`body.raw` is the body only). Served at `<docs-url>.md`.
 */
export function docToMarkdown(doc: Doc): string {
  const body = mdxToMarkdown(doc.body.raw)
  return assertClean(`# ${doc.title}\n\n${doc.summary}\n\n${body}\n`, doc._raw.sourceFilePath)
}

/** One comparison page as clean markdown, served at `/vs/<slug>.md`. */
export function comparisonToMarkdown(comparison: Comparison): string {
  const links = [
    comparison.researchUrl && `- Research summary: ${comparison.researchUrl}`,
    `- ${comparison.competitor}: ${comparison.competitorUrl}`,
    `- All comparisons: ${SITE_URL}/vs`,
  ].filter(Boolean)
  const body = mdxToMarkdown(comparison.body.raw)
  return assertClean(
    `# Shelbi vs ${comparison.competitor}\n\n${comparison.summary}\n\n${body}\n\n${links.join("\n")}\n`,
    comparison._raw.sourceFilePath,
  )
}

/**
 * Print the docs' per-client content with both variants kept and labeled.
 *
 * - A block (the tag alone on its line, around paragraphs or lists) gets a
 *   bold lead line: `**TUI:**` / `**Desktop app:**`, then its content.
 * - Inline variants inside a sentence (which may wrap across source lines;
 *   blocks are converted first, so what's left is inline) become
 *   `X (TUI) / Y (Desktop app)` for an adjacent pair, or `X (TUI)` alone.
 */
export function labelClientVariants(body: string): string {
  for (const [tag, label] of Object.entries(CLIENT_LABELS)) {
    body = body.replace(
      new RegExp(`^([ \\t]*)<${tag}>[ \\t]*\\n([\\s\\S]*?)\\n[ \\t]*</${tag}>[ \\t]*$`, "gm"),
      (_match, indent: string, content: string) => `${indent}**${label}:**\n${content}`,
    )
  }
  body = body.replace(
    /<Tui>([\s\S]*?)<\/Tui>[ \t]*<Desktop>([\s\S]*?)<\/Desktop>/g,
    `$1 (${CLIENT_LABELS.Tui}) / $2 (${CLIENT_LABELS.Desktop})`,
  )
  return body.replace(
    /<(Tui|Desktop)>([\s\S]*?)<\/\1>/g,
    (_match, tag: keyof typeof CLIENT_LABELS, content: string) => `${content} (${CLIENT_LABELS[tag]})`,
  )
}

// ---------------------------------------------------------------------------
// Full-text bundles
// ---------------------------------------------------------------------------

/** The `.md` URL of a docs page. */
function mdUrl(doc: Doc): string {
  return `${SITE_URL}${doc.url}.md`
}

/** A docs section with its own full-text bundle at `/docs/<section>/llms-full.txt`. */
export type FullTextSection = { section: string; label: string; docs: Doc[] }

/**
 * The sections that get a per-section bundle: every named top-level docs
 * directory (guides, concepts, configuration, cli). The few sectionless pages
 * (the changelog, AI prompts) are single files and are linked directly.
 */
export function getFullTextSections(): FullTextSection[] {
  return getSections()
    .filter(({ section }) => section !== "")
    .map(({ section, docs }) => ({ section, label: humanizeSection(section), docs }))
}

/** The public URL of a section's full-text bundle. */
export function sectionFullTextUrl(section: string): string {
  return `${SITE_URL}/docs/${section}/llms-full.txt`
}

function renderBundle(title: string, docs: Doc[]): string {
  const preamble = [
    `# ${title}`,
    `> ${SITE_TAGLINE}`,
    `Generated from ${SITE_URL}/docs. The index of every page, with install commands and an overview, is ${SITE_URL}/llms.txt. Each page below is also served alone at its URL plus \`.md\`.`,
  ].join("\n\n")
  const blocks = docs.map((doc) => `${docToMarkdown(doc)}\n[Source](${SITE_URL}${doc.url})`)
  return `${[preamble, ...blocks].join("\n\n---\n\n")}\n`
}

/**
 * The `/llms-full.txt` corpus: every doc's clean markdown concatenated in
 * sidebar reading order, one `---`-delimited block each, for RAG ingestion or
 * loading the whole knowledge base into an agent.
 */
export function renderLlmsFullTxt(): string {
  return renderBundle("Shelbi: full documentation", sortedDocs)
}

/** One section's bundle, served at `/docs/<section>/llms-full.txt`. */
export function renderSectionFullTxt(section: string): string | undefined {
  const found = getFullTextSections().find((s) => s.section === section)
  if (!found) return undefined
  return renderBundle(`Shelbi docs: ${found.label}`, found.docs)
}

/** `905 KB, about 230k tokens`: size in bytes, plus a rough token estimate. */
function describeSize(text: string): string {
  const bytes = new TextEncoder().encode(text).length
  const kb = Math.max(1, Math.round(bytes / 1000))
  const tokens = Math.max(1, Math.round(bytes / 4 / 1000))
  return `${kb} KB, about ${tokens}k tokens`
}

// ---------------------------------------------------------------------------
// /llms.txt
// ---------------------------------------------------------------------------

/** The page that shows the install commands for one system and client. */
export const INSTALL_PAGE_URL = `${SITE_URL}/install`

/** One install method as markdown: its code blocks, then its note. */
function renderInstallMethod(method: InstallMethod): string {
  const blocks = method.blocks.map((block) => {
    const download = block.download ? ` (or download: ${block.download.href})` : ""
    const lead = block.label ? `${block.label}${download}:\n\n` : ""
    return `${lead}\`\`\`bash\n${block.code}\n\`\`\``
  })
  return [...blocks, method.note].join("\n\n")
}

/**
 * The commands `/install` shows, one per system and client, read from the same
 * `lib/install-methods.ts` the page renders so the two can't drift. Systems
 * that share a method (Arch and Omarchy, while both build from source) are
 * printed once under a joint heading.
 */
function renderInstallCommands(): string {
  const groups: { labels: string[]; methods: Record<ClientKind, InstallMethod> }[] = []
  for (const { value, label } of OPERATING_SYSTEMS) {
    const methods = INSTALL_METHODS[value]
    const same = groups.find((g) => g.methods === methods)
    if (same) same.labels.push(label)
    else groups.push({ labels: [label], methods })
  }
  return groups
    .flatMap(({ labels, methods }) =>
      CLIENTS.map(
        ({ value, label }) =>
          `**${labels.join(" and ")}, ${label}:**\n\n${renderInstallMethod(methods[value])}`,
      ),
    )
    .join("\n\n")
}

/**
 * The free-form overview between the blockquote and the link lists: the facts
 * an agent needs when it reads nothing else. The spec reserves H1 and H2 for
 * the title and the link sections, so this part uses H3 headings.
 */
function renderOverview(fullSize: string): string {
  const doc = (path: string) => `${SITE_URL}/docs/${path}.md`
  return `Shelbi runs each coding agent in its own session (a small detached process that owns one PTY), so it needs no tmux or Screen; it also runs fine inside them. A hub daemon starts on demand when you open a project and exits when none is open. Both clients, the TUI (\`shelbi\`) and the desktop app, drive the same daemon and sessions, and you can attach to any session from any terminal.

### At a glance

- **Clients:** a terminal UI (run \`shelbi\`) and a native desktop app (\`Shelbi.app\`). Same projects, sessions and commands in both.
- **Platforms:** macOS (Apple silicon and Intel) and Ubuntu amd64 have prebuilt packages. The desktop app is packaged for macOS 15 or later on Apple silicon. GitHub Releases also carry Linux archives: the CLI for x86_64 and ARM (aarch64, in every release after 0.17.0), and the desktop app for x86_64. Arch, Omarchy and everything else build from source (needs Rust).
- **Coding agent CLIs it runs:** Claude Code (\`claude\`), Codex (\`codex\`), OpenCode 2.3 or later (\`opencode\`), Grok (\`grok\`), Antigravity (\`agy\`) and Pi (\`pi\`). Install and sign in to at least one.
- **Requirements:** \`git\`, \`gh\` and at least one agent CLI (plus \`brew\` on macOS); Shelbi checks for them on every start. A remote machine needs \`ssh\` access without a password prompt, plus \`git\`, the agent CLI and a compatible \`shelbi\` binary (\`shelbi machine setup\` installs one).
- **License and source:** MIT, ${REPO_URL}. Issues: ${REPO_URL}/issues.

### Install

Pick a system (macOS, Ubuntu / Debian, Arch, Omarchy) and a client (TUI or desktop app) at ${INSTALL_PAGE_URL}. It shows exactly the commands below.

${renderInstallCommands()}

Any other platform with a Rust toolchain builds from source:

\`\`\`bash
curl -fsSL ${SITE_URL}/install.sh | sh
\`\`\`

Then run \`shelbi\` inside a git repository to set it up as a project. Details, verification and troubleshooting: ${doc("guides/getting-started/install")}

### Core concepts

- **Project:** a git repository registered with Shelbi. Its config lives under \`~/.shelbi/projects/\` or is committed at \`<repo>/.shelbi/\`.
- **Workspace:** a persistent slot pinned to a machine (local or SSH), made of one Shelbi session and one git worktree. Issues are dispatched to it; the agent the issue calls for runs inside it.
- **Orchestrator:** the one agent you talk to. It writes up issues, dispatches them to workspaces, watches the events log, and reports back.
- **Agents:** roles, a system prompt plus skills. Six ship: orchestrator, developer, review, and the qa, security and adversarial reviewers. Each is a directory you can edit.
- **Issues:** cards on the project's Kanban board, kept by Shelbi or synced with GitHub Issues or Linear.
- **Workflows:** per-project YAML that declares the statuses an issue moves through (by default Backlog, Todo, In Progress, Review, Done, plus Canceled), who owns each, and what runs on each transition, such as opening or merging a pull request.
- **Zen Mode:** the orchestrator takes the lead: it promotes eligible backlog on its own and lands finished work that clears a high-confidence bar.
- **Review workspaces:** workspaces tagged for review boot a branch on a live server so you can click through it, then accept or reject it.
- **Docs:** each project's folder of Markdown plans, designs and decisions, shared by every agent and both apps.

### Key commands

- \`shelbi\`: open the project for the current directory, or the launch screen.
- \`shelbi project add\`: register the current repository as a project (four setup steps).
- \`shelbi issue add "<title>"\`, \`shelbi issue list\`, \`shelbi issue show <id>\`, \`shelbi issue move --to <status> <id>\`, \`shelbi issue start <id>\`: manage the board.
- \`shelbi status\`: a summary of the board, workspaces and Zen state.
- \`shelbi workspace list\` / \`shelbi workspace add <name>\`: see or grow the workspace pool.
- \`shelbi attach <workspace>\`: attach this terminal to a workspace's session (detach with \`Ctrl+]\`).
- \`shelbi zen on\` / \`shelbi zen off\` / \`shelbi zen status\`: Zen Mode.
- \`shelbi remote connect <host>\`: open Shelbi running on another machine, over SSH.
- \`shelbi docs search "<topic>"\`: search the project's docs.
- \`shelbi job run --label "<label>" -- <command>\`: run a long command detached and get an event when it ends.
- \`shelbi quit\` / \`shelbi quit --all\`: quit the project, or Shelbi entirely.

### Using these docs

Every docs page has a Markdown version at its URL plus \`.md\` (for example ${doc("concepts/orchestrator")}); the links below point at those. For the whole docs in one file, use ${SITE_URL}/llms-full.txt (${fullSize}), or a smaller per-section file, listed with sizes under Optional.`
}

/** A `- [Title](url.md): summary` line for one doc. */
function docLink(doc: Doc): string {
  return `- [${doc.title}](${mdUrl(doc)}): ${doc.summary}`
}

/**
 * The `/llms.txt` index, in the https://llmstxt.org shape: `# Shelbi`, a
 * blockquote summary, a free-form overview (what Shelbi is, platforms,
 * install, concepts, key commands, agent CLIs), then `## ` sections of
 * `.md` links ordered by what an agent needs first (getting started, guides,
 * concepts, configuration, CLI reference), ending in `## Optional`.
 */
export function renderLlmsTxt(): string {
  const sections = getSections()
  const docsIn = (section: string) => sections.find((s) => s.section === section)?.docs ?? []
  const isGettingStarted = (doc: Doc) =>
    doc._raw.flattenedPath.startsWith("docs/guides/getting-started")

  const guides = docsIn("guides")
  const fullSize = describeSize(renderLlmsFullTxt())
  const linked = new Set<Doc>()
  const out: string[] = [`# Shelbi`, `> ${SITE_TAGLINE}`, renderOverview(fullSize)]

  const addSection = (heading: string, intro: string, docs: Doc[], lead: string[] = []) => {
    if (docs.length === 0) return
    docs.forEach((doc) => linked.add(doc))
    out.push(`## ${heading}\n\n${intro}\n\n${[...lead, ...docs.map(docLink)].join("\n")}`)
  }

  addSection(
    "Getting started",
    "Install Shelbi, set up a project, run a first issue, then scale to a pool of workspaces.",
    guides.filter(isGettingStarted),
    [
      `- [Install Shelbi](${INSTALL_PAGE_URL}): pick a system and a client (TUI or desktop app) and copy its commands. The install guide below has verification and troubleshooting.`,
    ],
  )
  addSection(
    "Guides",
    "Custom agents, and mapping well-known git branching models onto Shelbi workflows.",
    guides.filter((doc) => !isGettingStarted(doc)),
  )
  addSection(
    "Concepts",
    "How Shelbi works: the orchestrator, workspaces, agents, issue trackers, Zen Mode and the rest.",
    docsIn("concepts"),
  )
  addSection(
    "Configuration",
    "Field-by-field reference for every YAML file Shelbi reads.",
    docsIn("configuration"),
  )
  addSection(
    "CLI reference",
    "One page per `shelbi` subcommand, with flags and examples.",
    docsIn("cli"),
  )

  // Optional: what an agent can skip when its context is short. Any page not
  // linked above (the changelog, the AI prompts page, a new top-level doc)
  // lands here, so every doc is always reachable from the index.
  const rest = sortedDocs.filter((doc) => !linked.has(doc))
  const optional: string[] = [
    ...rest.map(docLink),
    `- [Full documentation](${SITE_URL}/llms-full.txt): every docs page in one file (${fullSize}).`,
    ...getFullTextSections().map(
      ({ section, label }) =>
        `- [${label}, full text](${sectionFullTextUrl(section)}): every ${label} page in one file (${describeSize(renderSectionFullTxt(section) ?? "")}).`,
    ),
    ...visibleComparisons.map(
      (c) => `- [Shelbi vs ${c.competitor}](${SITE_URL}${c.url}.md): ${c.summary}`,
    ),
  ]
  out.push(`## Optional\n\n${optional.join("\n")}`)

  return `${out.join("\n\n")}\n`
}
