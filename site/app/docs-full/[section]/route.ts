import { notFound } from "next/navigation"
import { getFullTextSections, renderSectionFullTxt, TEXT_HEADERS } from "@/lib/llms"

// Per-section full-text bundle. Reached as `/docs/<section>/llms-full.txt` via
// the rewrite in `next.config.ts`, so an agent can load one section (the CLI
// reference, say) without the whole ~900 KB `/llms-full.txt`. Prerendered at
// build for every named docs section.
export const dynamic = "force-static"
export const dynamicParams = false

export function generateStaticParams() {
  return getFullTextSections().map(({ section }) => ({ section }))
}

type RouteProps = {
  params: Promise<{ section: string }>
}

export async function GET(_request: Request, { params }: RouteProps) {
  const { section } = await params
  const text = renderSectionFullTxt(section)
  if (!text) notFound()
  return new Response(text, { headers: TEXT_HEADERS })
}
