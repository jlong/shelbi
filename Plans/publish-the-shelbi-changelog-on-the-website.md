# Publish the Shelbi changelog on the website

## Goal

Show Shelbi's shipped changes on shelbi.dev with the in-app changelog's reading layout and interactive timeline. Keep the public site and the in-app feed connected to the same approved entries.

## Current state

- The site's navigation points to /docs/changelog, a hand-curated MDX release page.
- Shelbi Desktop presents dated entries in a reading column with search and a left-hand minimap. The minimap highlights the current entry, shows the nearby title and date on hover, jumps on click, and inserts labeled release markers between entries.
- The Shelbi project currently stores 453 changelog entries and attachments in local project state. On 2026-12-27 GitHub returned 404 for docs/changelog in the public jlong/shelbi repository. Shelbi supports an orphan changelog branch, but moving the whole local collection would publish its history and attachments.

## Data and publishing

1. Establish docs/changelog as the public source for approved entry Markdown and attachments. Review a bounded initial backfill and publish only the approved files. Agree how future entries and attachments are approved before automatically writing them to a public branch. The site can be developed from fixtures before then.
2. Start with one server-side fetch of a compact feed derived from a single branch revision. Generate the feed from the existing changelog Markdown and attachment metadata as a publishing step, and build or cache it as a unit with its revision. Include stable entry IDs, dates, titles, descriptions, outbound links, attachment metadata, and published release markers. Serve assets from the same pinned revision.
3. Give the site a time-based refresh using its Next.js cache so a content update does not need an app release or full site deployment. Preserve the last good snapshot if the source is unavailable or invalid. Keep the existing curated release notes available, including on initial deploy while the public feed is empty. See [Next.js incremental static regeneration](https://nextjs.org/docs/app/guides/incremental-static-regeneration).
4. Render the feed as safe Markdown and serve only attachments under the published asset root. Carry existing issue and PR links through as public URLs when they resolve. Leave private files, paths, and references out of the published data.

## Website design

Keep /docs/changelog as the public address and preserve existing release anchors when moving the release summary into the new presentation. Use the site's type and theme with the in-app interaction model.

    Changelog                                     [ Search entries ]
    ─────────────────────────────────────────────────────────────────
    ━ v0.18.0      Dec 27, 2026
    ━              Project tabs can show their own icons
    ─              Set a project icon in Desktop Project Settings…
    ─              [Pull request]  [Issue]
    ━ v0.17.0

Use a sticky left rail on wide screens. Draw a tick per matching entry and distinct labeled release marks. Highlight the entry in view and update the visible month during scrolling. Pointer hover and keyboard focus reveal a tick's title and date. Clicking or activating a tick jumps to its entry. Give entries stable anchors for sharing. Use a compact entry/date picker on narrow screens and keep search, navigation, and reduced-motion behavior available there.

## Ready to ship when

- Approved entries and assets appear on the public site after a branch update without a full site redeploy.
- The desktop timeline and mobile picker navigate long histories. Search updates the entries and navigation together. A direct entry URL and old release anchors still work.
- Good cached data and the existing release notes remain available when the source is down. An empty or malformed feed does not break the page.
- The initial backfill and future publication policy are reviewed before any local history or attachments are pushed to the public repository.
