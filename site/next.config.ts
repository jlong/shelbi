import type { NextConfig } from "next";

const nextConfig: NextConfig = {
  turbopack: {
    root: import.meta.dirname,
  },
  // The OG image routes read the Source Code Pro TTF from `public/fonts` at
  // request time (Satori needs the raw font bytes). Trace it into each route's
  // serverless bundle so the file is present in production.
  outputFileTracingIncludes: {
    "/opengraph-image": ["./public/fonts/SourceCodePro-Regular.ttf"],
    "/og/vs/[[...slug]]": ["./public/fonts/SourceCodePro-Regular.ttf"],
    "/og/docs/[[...slug]]": ["./public/fonts/SourceCodePro-Regular.ttf"],
  },
  async rewrites() {
    return [
      // Per-page markdown: appending `.md` to any docs URL serves the page's
      // clean markdown source. `:slug(.*)` captures the full multi-segment
      // path (including slashes) before the literal `.md`, mapping to the
      // `app/docs-md/[...slug]` route handler. See `lib/llms.ts`.
      {
        source: "/docs/:slug(.*).md",
        destination: "/docs-md/:slug",
      },
      // The same for comparison pages: `/vs/<slug>.md`.
      {
        source: "/vs/:slug([^/]+).md",
        destination: "/vs-md/:slug",
      },
      // Per-section full-text bundles for agents, e.g.
      // `/docs/cli/llms-full.txt` (see `app/docs-full/[section]`).
      {
        source: "/docs/:section/llms-full.txt",
        destination: "/docs-full/:section",
      },
    ];
  },
  async redirects() {
    // Getting Started moved under Guides and the Workflows overview moved out
    // of Concepts into that guide. Redirect the old public URLs so bookmarks,
    // external links, and the `.md` variants keep resolving.
    const gettingStartedPages = [
      "install",
      "first-project",
      "first-task",
      "multi-workspace",
      "enable-zen-mode",
      "custom-workflow",
    ];
    return [
      {
        // `shelbi task` was renamed to `shelbi issue`; keep the old CLI
        // reference URL (and its `.md` variant) resolving for bookmarks.
        source: "/docs/cli/task",
        destination: "/docs/cli/issue",
        permanent: true,
      },
      {
        // The Wiki was renamed Documentation (`shelbi wiki` is `shelbi docs`).
        source: "/docs/concepts/wiki",
        destination: "/docs/concepts/docs",
        permanent: true,
      },
      {
        source: "/docs/cli/wiki",
        destination: "/docs/cli/docs",
        permanent: true,
      },
      {
        source: "/docs/concepts/columns",
        destination: "/docs/guides/getting-started/workflows",
        permanent: true,
      },
      {
        source: "/docs/concepts/workflows",
        destination: "/docs/guides/getting-started/workflows",
        permanent: true,
      },
      ...gettingStartedPages.map((page) => ({
        source: `/docs/getting-started/${page}`,
        destination: `/docs/guides/getting-started/${page}`,
        permanent: true,
      })),
      {
        source: "/docs/getting-started",
        destination: "/docs/guides/getting-started",
        permanent: true,
      },
      {
        source: "/docs/features/zen-mode",
        destination: "/docs/concepts/zen-mode",
        permanent: true,
      },
      {
        source: "/docs/features/events-log",
        destination: "/docs/concepts/events-log",
        permanent: true,
      },
      // Maintainer docs moved off the public site into the repo under `docs/`.
      // Redirect the old published URLs to their GitHub homes so bookmarks and
      // external links keep resolving instead of 404ing.
      {
        source: "/docs/maintainers/release",
        destination:
          "https://github.com/jlong/shelbi/blob/main/docs/release.md",
        permanent: true,
      },
      {
        source: "/docs/maintainers/system-configuration",
        destination:
          "https://github.com/jlong/shelbi/blob/main/docs/maintainers/system-configuration.md",
        permanent: true,
      },
    ];
  },
};

export default nextConfig;
