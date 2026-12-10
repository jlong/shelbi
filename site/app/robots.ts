import type { MetadataRoute } from "next"
import { SITE_URL } from "@/lib/llms"

// `/robots.txt`: everything is crawlable. Points crawlers at the sitemap, which
// also lists the agent-facing `/llms.txt` index.
export default function robots(): MetadataRoute.Robots {
  return {
    rules: { userAgent: "*", allow: "/" },
    sitemap: `${SITE_URL}/sitemap.xml`,
  }
}
