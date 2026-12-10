import { renderLlmsFullTxt, TEXT_HEADERS } from "@/lib/llms"

// `/llms-full.txt`: the entire docs corpus concatenated into one clean
// markdown file for RAG ingestion or loading a whole knowledge base into an
// agent. Generated from contentlayer at build and served static as text/plain.
// Smaller per-section bundles live at `/docs/<section>/llms-full.txt`.
export const dynamic = "force-static"

export function GET() {
  return new Response(renderLlmsFullTxt(), { headers: TEXT_HEADERS })
}
