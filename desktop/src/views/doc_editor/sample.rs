//! Long documents made up for `--bench-docs` and the tests that count what
//! the editor does with one (`long-docs-slow`): headings, paragraphs that
//! wrap, lists and checklists, quotes, a table, a code block and an image in
//! every section, the same text for the same size every time.

/// The image section `n` shows, by its path in the docs space.
pub fn image(n: usize) -> String {
    format!("picture-{n}.png")
}

/// How many lines a section takes.
const SECTION: usize = 37;

/// How many sections a document of about `lines` lines has.
pub fn sections(lines: usize) -> usize {
    ((lines + SECTION / 2) / SECTION).max(1)
}

/// A document of about `lines` lines (at least one section).
pub fn document(lines: usize) -> String {
    let mut out = String::from("# A long document\n\nWhat it is about, in a line.\n");
    for n in 1..=sections(lines) {
        out.push_str(&section(n));
    }
    out
}

/// Section `n`, which no other section reads the same as.
fn section(n: usize) -> String {
    format!(
        "\n## Section {n}\n\
        \n\
        Section {n} starts with a paragraph that is long enough to wrap at any width a window is likely to have, with **bold text**, *emphasis*, `code_{n}()` and [a link](https://example.com/{n}) in it, as a plan's paragraphs do.\n\
        \n\
        - A point about {n}, short\n\
        - Another that runs on for long enough that it wraps onto a second line in a column of an ordinary width, {n} times over\n\
        \x20 - Nested under it, number {n}\n\
        - [ ] Something to do for {n}\n\
        - [x] Something done for {n}\n\
        \n\
        ### Details of {n}\n\
        \n\
        1. First of {n}\n\
        2. Second of {n}\n\
        3. Third of {n}\n\
        \n\
        > A quote that belongs to {n}, and goes on a little.\n\
        \n\
        | Name | What it does | Count |\n\
        | --- | --- | ---: |\n\
        | alpha {n} | Reads the board and says what changed since the last time it was read, in full | {n} |\n\
        | bravo {n} | Short | 2{n} |\n\
        | charlie {n} | `code` in a cell, and **bold** | 3{n} |\n\
        \n\
        ```rust\n\
        fn section_{n}(count: usize) -> Result<String, Error> {{\n\
        \x20   // What section {n} does.\n\
        \x20   let total = count * {n};\n\
        \x20   if total > 100 {{\n\
        \x20       return Err(Error::new(\"too many for {n}\"));\n\
        \x20   }}\n\
        \x20   Ok(format!(\"{{total}} of {n}\"))\n\
        }}\n\
        ```\n\
        \n\
        ![Picture {n}]({})\n",
        image(n)
    )
}
