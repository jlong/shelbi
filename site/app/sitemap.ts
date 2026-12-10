import type { MetadataRoute } from "next"
import { visibleComparisons } from "@/lib/comparisons"
import { sortedDocs } from "@/lib/docs"
import { SITE_URL } from "@/lib/llms"

// `/sitemap.xml`: every public page, plus the agent-facing `/llms.txt` index
// and its full-text corpus. Generated at build from the same contentlayer
// collections the pages render from, so a new doc or comparison is listed
// without touching this file.
export default function sitemap(): MetadataRoute.Sitemap {
  const paths = [
    "/",
    "/install",
    "/docs",
    ...sortedDocs.map((doc) => doc.url),
    "/vs",
    ...visibleComparisons.map((comparison) => comparison.url),
    "/discord",
    "/llms.txt",
    "/llms-full.txt",
  ]
  return paths.map((path) => ({ url: `${SITE_URL}${path === "/" ? "" : path}` }))
}
