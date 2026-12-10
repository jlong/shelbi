"use client"

import { OPERATING_SYSTEMS, type OsKind } from "@/lib/os-preference"
import { useOsPreference } from "./OsPreference"

// The selected segment's look, keyed off `<html data-os>` so the stored or
// detected system is drawn right before hydration. Spelled out per system so
// Tailwind sees every class.
const SELECTED: Record<OsKind, string> = {
  macos: "os-macos:bg-fg os-macos:text-bg os-macos:hover:bg-fg os-macos:hover:text-bg",
  debian: "os-debian:bg-fg os-debian:text-bg os-debian:hover:bg-fg os-debian:hover:text-bg",
  arch: "os-arch:bg-fg os-arch:text-bg os-arch:hover:bg-fg os-arch:hover:text-bg",
  omarchy:
    "os-omarchy:bg-fg os-omarchy:text-bg os-omarchy:hover:bg-fg os-omarchy:hover:text-bg",
}

/**
 * The install page's system picker: a segmented control styled like
 * `ClientSwitch`. Two by two on a phone, one row from `sm` up.
 */
export function OsSwitch({ label = "Your system" }: { label?: string }) {
  const [os, setOs] = useOsPreference()
  return (
    <div
      role="group"
      aria-label={label}
      className="grid w-full grid-cols-2 gap-0.5 rounded-md border border-gray-4 bg-gray-1 p-0.5 sm:inline-flex sm:w-auto sm:items-center sm:self-start"
    >
      {OPERATING_SYSTEMS.map(({ value, label: text }) => (
        <button
          key={value}
          type="button"
          aria-pressed={os === value}
          onClick={() => setOs(value)}
          className={`inline-flex items-center justify-center rounded-sm px-2 py-0.5 font-mono text-xs font-medium whitespace-nowrap text-gray-6 outline-none transition-colors hover:bg-gray-3 hover:text-fg focus-visible:[outline-style:solid] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-fg sm:text-sm ${SELECTED[value]}`}
        >
          {text}
        </button>
      ))}
    </div>
  )
}
