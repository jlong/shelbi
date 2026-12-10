import { notFound } from "next/navigation"
import { getComparisonBySlug, visibleComparisons } from "@/lib/comparisons"
import { comparisonToMarkdown } from "@/lib/llms"

// Per-comparison markdown endpoint. Reached as `/vs/<slug>.md` via the rewrite
// in `next.config.ts`, the same way docs pages serve `<docs-url>.md`, so the
// comparisons `/llms.txt` lists under Optional resolve to clean markdown.
export const dynamic = "force-static"
export const dynamicParams = false

export function generateStaticParams() {
  return visibleComparisons.map((comparison) => ({ slug: comparison.slug }))
}

type RouteProps = {
  params: Promise<{ slug: string }>
}

export async function GET(_request: Request, { params }: RouteProps) {
  const { slug } = await params
  const comparison = getComparisonBySlug(slug)
  if (!comparison) notFound()

  return new Response(comparisonToMarkdown(comparison), {
    headers: {
      "content-type": "text/markdown; charset=utf-8",
      "cache-control": "public, max-age=0, must-revalidate",
    },
  })
}
