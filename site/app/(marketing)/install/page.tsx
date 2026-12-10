import type { Metadata } from "next"
import Link from "next/link"
import type { ReactNode } from "react"
import {
  ArrowDownTrayIcon,
  ArrowRightIcon,
  SparklesIcon,
} from "@heroicons/react/24/outline"
import { ClientSwitch } from "@/components/ClientSwitch"
import { ClientVariant } from "@/components/ClientVariant"
import { CodeBlock } from "@/components/CodeBlock"
import { CopyButton } from "@/components/CopyButton"
import { OsSwitch } from "@/components/OsSwitch"
import {
  INSTALL_AGENT_PROMPT,
  INSTALL_METHODS,
  type InstallMethod,
} from "@/lib/install-methods"
import { OPERATING_SYSTEMS, type OsKind } from "@/lib/os-preference"

const DESCRIPTION =
  "Install Shelbi on macOS, Ubuntu, Debian, Arch or Omarchy: pick your system and the terminal (TUI) or desktop app, and copy the commands."

export const metadata: Metadata = {
  title: "Install Shelbi",
  description: DESCRIPTION,
  alternates: { canonical: "/install" },
  openGraph: { title: "Install Shelbi", description: DESCRIPTION, url: "/install" },
  twitter: { title: "Install Shelbi", description: DESCRIPTION },
}

const DOCS_INSTALL_HREF = "/docs/guides/getting-started/install"
const FIRST_PROJECT_HREF = "/docs/guides/getting-started/first-project"

// Each system's panel shows only while `<html data-os>` names it (see
// lib/os-preference.ts). Spelled out so Tailwind sees every class.
const SHOW_OS: Record<OsKind, string> = {
  macos: "hidden os-macos:block",
  debian: "hidden os-debian:block",
  arch: "hidden os-arch:block",
  omarchy: "hidden os-omarchy:block",
}

/** A note's `code` spans, written with backticks in lib/install-methods.ts. */
function Note({ text }: { text: string }) {
  return (
    <p className="text-sm leading-relaxed text-gray-7">
      {text.split(/(`[^`]+`)/).map((part, i) =>
        part.startsWith("`") ? (
          <code key={i} className="font-mono text-[0.9em] text-fg">
            {part.slice(1, -1)}
          </code>
        ) : (
          part
        ),
      )}
    </p>
  )
}

function Method({ title, method }: { title: string; method: InstallMethod }) {
  return (
    <div className="flex flex-col gap-2">
      {/* Names the combination for screen readers and for agents reading the
          page as text, where every panel is present. */}
      <h3 className="sr-only">{title}</h3>
      {method.blocks.map((block) => (
        <div key={block.code} className="flex flex-col gap-1">
          {(block.label || block.download) && (
            <div className="flex flex-wrap items-center justify-between gap-1">
              {block.label && <p className="text-sm font-medium text-fg">{block.label}</p>}
              {block.download && (
                <a
                  href={block.download.href}
                  className="inline-flex items-center gap-1 rounded-sm border border-gray-5 px-1.5 py-0.5 font-mono text-xs text-fg transition-colors hover:border-fg hover:bg-gray-2"
                >
                  <ArrowDownTrayIcon className="h-2 w-2" aria-hidden="true" />
                  {block.download.label}
                </a>
              )}
            </div>
          )}
          <CodeBlock code={block.code} lang="bash" />
        </div>
      ))}
      <Note text={method.note} />
    </div>
  )
}

function Step({ n, title, children }: { n: number; title: string; children: ReactNode }) {
  return (
    <section className="flex flex-col gap-2">
      <h2 className="flex items-center gap-1.5 text-lg font-semibold text-fg">
        <span
          aria-hidden="true"
          className="inline-flex h-3 w-3 items-center justify-center rounded-full border border-gray-5 font-mono text-xs text-gray-7"
        >
          {n}
        </span>
        {title}
      </h2>
      {children}
    </section>
  )
}

function AgentPrompt() {
  return (
    <div className="flex flex-col gap-1">
      <div className="flex flex-col gap-2 rounded-md border border-copy-prompt-border bg-copy-prompt-bg p-2 sm:flex-row sm:items-center">
        <div className="flex min-w-0 flex-1 items-start gap-1.5">
          <SparklesIcon
            className="mt-0.5 h-2.5 w-2.5 shrink-0 text-copy-prompt-icon"
            aria-hidden="true"
          />
          <p className="line-clamp-2 text-sm leading-relaxed text-gray-7">
            {INSTALL_AGENT_PROMPT}
          </p>
        </div>
        <CopyButton
          text={INSTALL_AGENT_PROMPT}
          label="Copy prompt"
          copiedLabel="Copied"
          ariaLabel="Copy the install prompt"
          tone="violet"
          className="shrink-0 self-start px-2 sm:self-auto"
        />
      </div>
      <p className="text-center text-xs text-gray-6 sm:text-sm">
        Paste it into Claude Code, Codex or any coding agent.
      </p>
    </div>
  )
}

export default function InstallPage() {
  return (
    <main className="mx-auto flex w-full max-w-3xl flex-col gap-5 px-2 pb-8 pt-6 sm:px-3 md:pt-8">
      <h1 className="text-center text-4xl font-semibold tracking-tight text-fg sm:text-5xl">
        Install Shelbi
      </h1>

      <AgentPrompt />

      <div className="flex flex-col gap-4">
        <Step n={1} title="Your system">
          <OsSwitch />
        </Step>

        <Step n={2} title="Client">
          <div>
            <ClientSwitch label="Install the" />
          </div>
        </Step>

        <Step n={3} title="Run">
          {OPERATING_SYSTEMS.map(({ value, label }) => (
            <div key={value} data-os-panel={value} className={SHOW_OS[value]}>
              <ClientVariant
                tui={<Method title={`${label}, TUI`} method={INSTALL_METHODS[value].tui} />}
                desktop={
                  <Method title={`${label}, Desktop`} method={INSTALL_METHODS[value].desktop} />
                }
              />
            </div>
          ))}
        </Step>
      </div>

      <div className="flex flex-col gap-1 border-t border-gray-4 pt-3 sm:flex-row sm:items-center sm:justify-between">
        <Link
          href={FIRST_PROJECT_HREF}
          className="inline-flex items-center gap-1 font-medium text-fg transition-colors hover:text-gray-7"
        >
          Next: Set up your first project
          <ArrowRightIcon className="h-2 w-2" aria-hidden="true" />
        </Link>
        <Link
          href={DOCS_INSTALL_HREF}
          className="text-sm text-gray-6 transition-colors hover:text-fg"
        >
          Details and troubleshooting
        </Link>
      </div>
    </main>
  )
}
