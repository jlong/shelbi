/**
 * Which system the install page (`/install`) shows commands for. Same pattern
 * as the TUI / Desktop choice (`lib/client-preference.ts`): one choice, stored
 * in localStorage and mirrored onto `<html data-os="…">` so CSS shows the
 * matching commands before React hydrates (no flash of the wrong system, no
 * hydration mismatch).
 *
 * The root layout server-renders `data-os="macos"`; the boot script rewrites it
 * before first paint to the stored choice or, with none, to the visitor's
 * system as the user agent tells it. The user agent can tell macOS from Linux
 * but not one distro from another, so Linux starts on Ubuntu / Debian. Only an
 * explicit pick is stored; a detected default is not.
 *
 * Server-safe (no hooks, no `window` at import time). The React side is
 * `components/OsPreference.tsx` (the hook) and `components/OsSwitch.tsx`.
 */

export type OsKind = "macos" | "debian" | "arch" | "omarchy"

/** Every system, in the switch's order. */
export const OPERATING_SYSTEMS: { value: OsKind; label: string }[] = [
  { value: "macos", label: "macOS" },
  { value: "debian", label: "Ubuntu / Debian" },
  { value: "arch", label: "Arch" },
  { value: "omarchy", label: "Omarchy" },
]

/** The system shown when nothing is stored and nothing is detected. */
export const DEFAULT_OS: OsKind = "macos"

/** The localStorage key holding an explicit choice. */
export const OS_STORAGE_KEY = "shelbi-os"

/** The `<html>` attribute CSS keys off. Always set. */
export const OS_ATTRIBUTE = "data-os"

const KINDS: readonly string[] = OPERATING_SYSTEMS.map(({ value }) => value)

/** Read a stored value back as a system, falling back to the default. */
export function parseOs(value: string | null | undefined): OsKind {
  return value && KINDS.includes(value) ? (value as OsKind) : DEFAULT_OS
}

/**
 * Inline boot script for `<head>`: a stored choice wins, then Linux (not
 * Android) maps to Ubuntu / Debian. Anything else keeps the server's macOS.
 */
export const OS_BOOT_SCRIPT = `(function(){var d=document.documentElement,a=${JSON.stringify(
  OS_ATTRIBUTE,
)};try{var s=localStorage.getItem(${JSON.stringify(OS_STORAGE_KEY)});if(${JSON.stringify(
  KINDS,
)}.indexOf(s)>=0){d.setAttribute(a,s);return}}catch(e){}var u=navigator.userAgent||'';if(/Linux|X11/.test(u)&&!/Android/.test(u)){d.setAttribute(a,'debian')}})()`
