"use client"

import { useState, type CSSProperties, type ReactNode } from "react"

/**
 * How the desktop app moves a selection (`desktop/src/theme/motion.rs`): it
 * slides to its new place, a longer way taking longer, and passes it by a
 * point or two before it settles. The mockups move theirs the same way, with
 * a CSS transition whose time and curve come from the distance.
 */

/** A rectangle in the app's points. */
export type Rect = { x: number; y: number; w: number; h: number }

/** `slide_time`: milliseconds for a slide of `distance` points (40pt 170ms, 300pt 280ms, 1200pt 455ms). */
function slideTime(distance: number): number {
  return 1000 * Math.min(0.48, Math.max(0.166, 0.105 + 0.0101 * Math.sqrt(distance)))
}

/** `slide_spring`'s distance: how far the corner with the farthest to go travels. */
function travel(from: Rect, to: Rect): number {
  const across = Math.max(Math.abs(to.x - from.x), Math.abs(to.x + to.w - from.x - from.w))
  const down = Math.max(Math.abs(to.y - from.y), Math.abs(to.y + to.h - from.y - from.h))
  return Math.hypot(across, down)
}

/** Whether two places are the same one. */
const same = (a: Rect | null, b: Rect | null) => a === b || (a !== null && b !== null && a.x === b.x && a.y === b.y && a.w === b.w && a.h === b.h)

/** One of the app's points, as a CSS length (`DesktopMockup` `u`). */
const pt = (n: number) => `calc(${n} * var(--u))`

/**
 * A shape at `rect` in its positioned parent, which slides there from the
 * last place it had. `share` scales the time (the window's focus card takes
 * half of it). Shown for the first time (`null` before) it appears in place;
 * under reduced motion it always does (`dt-slide` in `globals.css`).
 */
export function Sliding({ rect, share = 1, style, children }: { rect: Rect | null; share?: number; style?: CSSProperties; children?: ReactNode }) {
  const [last, setLast] = useState<{ rect: Rect | null; ms: number; rise: number }>({ rect, ms: 0, rise: 0 })
  if (!same(last.rect, rect)) {
    const distance = last.rect && rect ? travel(last.rect, rect) : 0
    setLast({
      rect,
      ms: distance === 0 ? 0 : Math.round(share * slideTime(distance)),
      // The curve's rise past its end: about 2% on a short slide, less on a long one.
      rise: 0.28 * Math.min(1, Math.sqrt(170 / Math.max(distance, 1))),
    })
  }
  if (rect === null) return null
  return (
    <div
      className="dt-slide"
      style={{
        position: "absolute",
        left: pt(rect.x),
        top: pt(rect.y),
        width: pt(rect.w),
        height: pt(rect.h),
        transitionProperty: "left, top, width, height",
        transitionDuration: `${last.ms}ms`,
        transitionTimingFunction: `cubic-bezier(0.3, ${(1 + last.rise).toFixed(3)}, 0.4, 1)`,
        ...style,
      }}
    >
      {children}
    </div>
  )
}
