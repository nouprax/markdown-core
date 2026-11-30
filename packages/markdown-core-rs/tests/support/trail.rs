//! Random edit histories, checked three ways after every batch.

use markdown_core::dump::dump;
use markdown_core::session::{Edit, Profile, Session};

const PIECES: &[&str] = &[
    "para",
    "- a",
    "-",
    "* b",
    "1. x",
    "2) y",
    "> q",
    "> [!note] t",
    "#id#",
    "# H",
    "## H #",
    "Title",
    "---",
    "===",
    "***",
    "    code",
    "```",
    "~~~",
    ":::note",
    ":::",
    "Term",
    ": def",
    "~ def",
    "[^1]: note",
    "[id]: /x",
    "[id]: /y",
    "[id]",
    "[^1]",
    "[x][id]",
    "| a | b |",
    "| - | - |",
    "$$",
    "%%",
    "<div>",
    "</div>",
    "<!--",
    "-->",
    "  indented",
    "\t",
    "^[n]",
    "{#a .b}",
    "+++",
    "Table: cap",
    "+ c",
    "  - nested",
    "  : body",
    "[[w]]",
    "@cite",
    "#topic",
    "***x***",
    "*a",
    "b*",
    "`code`",
    "\\",
    "&amp;",
    "<https://x>",
    "www.x.com",
    "a@b.co",
    "  ",
    "",
    "猫",
    "😀",
];
const BREAKS: &[&str] = &["\n", "\n\n", "\n\n\n", "\r\n", "\n  \n", "\r", " "];

struct Random(u64);

impl Random {
    fn next(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

fn piece(random: &mut Random) -> String {
    let mut out = String::new();
    for _ in 0..1 + random.next(3) {
        out.push_str(PIECES[random.next(PIECES.len())]);
        out.push_str(BREAKS[random.next(BREAKS.len())]);
    }
    out
}

/// `at`, moved back to the start of the character it is in.
fn char_start(text: &str, mut at: usize) -> usize {
    while at < text.len() && text.as_bytes()[at] & 0xC0 == 0x80 {
        at -= 1;
    }
    at
}

fn batch(random: &mut Random, text: &str) -> Vec<Edit> {
    let count = 1 + random.next(3) * random.next(2);
    let mut cuts: Vec<usize> = (0..count * 2)
        .map(|_| char_start(text, random.next(text.len() + 1)))
        .collect();
    cuts.sort_unstable();
    let mut edits = vec![];
    let mut last: Option<usize> = None;
    for pair in cuts.chunks(2) {
        let (from, mut to) = (pair[0], pair[1]);
        if random.next(2) == 0 {
            to = from;
        }
        if to - from > 40 {
            to = char_start(text, from + 40);
        }
        let insert = match random.next(4) {
            0 => String::new(),
            1 => ["\n", "\n\n", "x", "-", "*", "[", "]", "#", ">", "`", " "][random.next(11)]
                .to_string(),
            _ => piece(random),
        };
        // Keep edits disjoint, and never two at one point.
        if last.is_some_and(|end| from <= end) {
            continue;
        }
        if from == to && insert.is_empty() {
            continue;
        }
        last = Some(to);
        edits.push(Edit::new(from..to, insert));
    }
    edits
}

/// Run one random history; the first difference, if any.
pub fn trail(seed: u64, steps: usize) -> Result<(), String> {
    let mut random = Random(seed * 0x9E37_79B9 + 1);
    let mut source = String::new();
    for _ in 0..random.next(12) {
        source.push_str(&piece(&mut random));
    }
    let profile = Profile::dialect();
    let mut session = Session::open(&source, &profile);
    let mut model = source.clone();
    for step in 0..steps {
        let edits = batch(&mut random, &model);
        if edits.is_empty() {
            continue;
        }
        let base = session.snapshot().revision();
        let before = model.clone();
        let applied = session
            .edit(base, &edits)
            .map_err(|error| format!("seed {seed} step {step}: {error:?} {edits:?}"))?;
        for edit in edits.iter().rev() {
            model.replace_range(edit.range.clone(), &edit.text);
        }
        let snapshot = applied.snapshot;
        let text = snapshot.text();
        if text != model {
            return Err(format!("seed {seed} step {step}: text"));
        }
        if applied.work.full_parses != 0 {
            return Err(format!("seed {seed} step {step}: a full parse"));
        }
        let fresh = Session::open(&text, &profile).snapshot();
        if let Err(difference) = snapshot.same_structure(&fresh) {
            return Err(format!(
                "seed {seed} step {step}: {difference}\nbefore {before:?}\nedits {edits:?}\ntext {text:?}"
            ));
        }
        let have = dump(&snapshot.document(), &text);
        if have != dump(&fresh.document(), &text) {
            return Err(format!(
                "seed {seed} step {step}: dump differs from a fresh open"
            ));
        }
        if have != dump(&markdown_core::oracle::parse(&text), &text) {
            return Err(format!(
                "seed {seed} step {step}: dump differs from legacy\ntext {text:?}"
            ));
        }
    }
    Ok(())
}
