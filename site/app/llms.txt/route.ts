import { renderLlmsTxt, TEXT_HEADERS } from "@/lib/llms"

// `/llms.txt`: the agent-facing index of Shelbi (an overview with install
// commands, concepts and key commands, then a `.md` link per docs page grouped
// by section, ending in `## Optional`). Generated from contentlayer at build
// and served static as text/plain. See https://llmstxt.org and `lib/llms.ts`.
export const dynamic = "force-static"

export function GET() {
  return new Response(renderLlmsTxt(), { headers: TEXT_HEADERS })
}
