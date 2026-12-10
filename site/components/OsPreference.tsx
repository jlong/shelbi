"use client"

import { useCallback, useSyncExternalStore } from "react"
import {
  DEFAULT_OS,
  OS_ATTRIBUTE,
  OS_STORAGE_KEY,
  parseOs,
  type OsKind,
} from "@/lib/os-preference"

/**
 * The install page's system choice as a React hook. Like
 * `useClientPreference`, the source of truth after boot is the `<html
 * data-os>` attribute (set before paint by `OS_BOOT_SCRIPT`); `setOs` stores
 * the choice, flips the attribute and notifies this tab, and another tab's
 * change arrives as a `storage` event. Visuals key off the `os-*:` CSS
 * variants; the hook is for behavior and ARIA state.
 */

const CHANGE_EVENT = "shelbi-os-change"

function readOs(): OsKind {
  return parseOs(document.documentElement.getAttribute(OS_ATTRIBUTE))
}

function subscribe(onChange: () => void): () => void {
  const onStorage = (event: StorageEvent) => {
    if (event.key !== OS_STORAGE_KEY || event.newValue === null) return
    document.documentElement.setAttribute(OS_ATTRIBUTE, parseOs(event.newValue))
    onChange()
  }
  window.addEventListener(CHANGE_EVENT, onChange)
  window.addEventListener("storage", onStorage)
  return () => {
    window.removeEventListener(CHANGE_EVENT, onChange)
    window.removeEventListener("storage", onStorage)
  }
}

function setOsPreference(os: OsKind) {
  try {
    localStorage.setItem(OS_STORAGE_KEY, os)
  } catch {
    // Storage blocked: the choice applies to this page, it just won't persist.
  }
  document.documentElement.setAttribute(OS_ATTRIBUTE, os)
  window.dispatchEvent(new Event(CHANGE_EVENT))
}

/** `[os, setOs]` for the install page's system choice. */
export function useOsPreference(): [OsKind, (os: OsKind) => void] {
  const os = useSyncExternalStore(subscribe, readOs, () => DEFAULT_OS)
  const set = useCallback((next: OsKind) => setOsPreference(next), [])
  return [os, set]
}
