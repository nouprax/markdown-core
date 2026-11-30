const PIECES: &[&str] = &[
    "para", "- a", "-", "* b", "1. x", "2) y", "> q", "> [!note] t", "#id#", "# H", "## H #", "Title", "---", "===", "***",
    "    code", "```", "~~~", ":::note", ":::", "Term", ": def", "~ def", "[^1]: note", "[id]: /x", "[id]", "[^1]", "| a | b |", "| - | - |",
    "$$", "%%", "<div>", "</div>", "<!--", "-->", "  indented", "\t", "^[n]", "{#a .b}", "+++", "Table: cap", "+ c", "  - nested", "  : body",
    "[[w]]", "@cite", "#topic", "***x***", "`code`", "\\", "&amp;", "<https://x>", "www.x.com", "a@b.co", "  ", "",
];
fn main() {
    let mut seed: u64 = std::env::args().nth(1).map_or(1, |a| a.parse().unwrap());
    let rounds: usize = std::env::args().nth(2).map_or(20000, |a| a.parse().unwrap());
    let mut next = move |n: usize| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; (seed % n as u64) as usize };
    let mut bad = 0;
    for round in 0..rounds {
        let mut s = String::new();
        let count = 1 + next(12);
        for _ in 0..count {
            s.push_str(PIECES[next(PIECES.len())]);
            s.push_str(["\n", "\n\n", "\n\n\n", "\r\n", "\n  \n"][next(5)]);
        }
        if next(3) == 0 { s.pop(); }
        let legacy = markdown_core::dump::dump(&markdown_core::parse(&s), &s);
        let (doc, spans) = markdown_core::session::parse_segmented(&s);
        let new = markdown_core::dump::dump(&doc, &s);
        if legacy != new {
            bad += 1;
            if bad <= 5 { println!("round {round}: {s:?}\nsegments {spans:?}\n--- legacy\n{legacy}--- new\n{new}"); }
        }
    }
    println!("{bad}/{rounds} differ");
}
