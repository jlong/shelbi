# Print samples

Pages from the desktop app's Print (`print-documents`, PR #3185), made without a printer. The shared page builder (`crates/shelbi-app/src/print/`) built each page, and headless Chrome printed it to PDF. These pictures are that PDF's pages. Every input is made up for the samples.

- **Long document**: every kind of block, then enough paragraphs to run past ten pages.
- **Issue**: title and details over the body. It names `<select>` and `<video>` without backticks, and everything after them still prints. Its collapsed `<details>` prints open.
- **HTML file**: a hostile report, rendered. Its script, iframe, form, SVG, `javascript:` link, outside URLs and CSS loads (including an escaped `url()`, `image-set()` and a split `@import`) are gone. Its styles stay, its collapsed `<details>` prints open, and pictures by an unquoted path and by a tag over three lines both print.
