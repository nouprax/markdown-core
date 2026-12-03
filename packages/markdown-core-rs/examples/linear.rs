//! Sources that nest or repeat one construct, for
//! `scripts/correctness/check-rust-linear.mjs`, which counts the
//! instructions of [`run`][], which parses and drops, on each at two sizes with
//! callgrind: parse cost is linear in the size of the source.
//!
//! `linear` lists the shapes, one per line, with the size each is counted
//! at; `linear <shape> <size>` parses that shape of that size.
//!
//! A `read:` shape is one tile that grows with its size: what is counted is
//! the tile reading of a session on it (`tile_nodes`, `tile_tokens`), whose
//! cost is linear in what it returns
//! (`docs/architecture/editor-integration.md` A2.3a).

use markdown_core::session::{DialectProfile, Session, Snapshot};
use std::env;
use std::hint::black_box;

/// A shape: its name, the size it is counted at, and its source of a size.
type Shape = (&'static str, usize, fn(usize) -> String);

const SHAPES: &[Shape] = &[
    ("emphasis", 2_000, |n| {
        format!("{}a{}\n", "*".repeat(n), "*".repeat(n))
    }),
    ("emphasis-in-brackets", 2_000, |n| {
        format!("{}a{}\n", "*[".repeat(n), "]*".repeat(n))
    }),
    ("mixed-emphasis", 2_000, |n| {
        format!("{}a{}\n", "*_".repeat(n), "_*".repeat(n))
    }),
    ("insertions-in-brackets", 2_000, |n| {
        format!("{}a{}\n", "++[".repeat(n), "]++".repeat(n))
    }),
    ("links", 2_000, |n| {
        format!("{}a{}\n", "[".repeat(n), "](u)".repeat(n))
    }),
    ("brackets", 8_000, |n| {
        format!("{}a{}\n", "[".repeat(n), "]".repeat(n))
    }),
    ("images", 2_000, |n| {
        format!("{}a{}\n", "![".repeat(n), "](u)".repeat(n))
    }),
    ("keys", 8_000, |n| {
        format!("{}@a{}\n", "[".repeat(n), "]".repeat(n))
    }),
    ("tails", 2_000, |n| {
        format!("{}b{}\n", "@a [".repeat(n), "]".repeat(n))
    }),
    ("notes", 2_000, |n| {
        format!("{}a{}\n", "^[".repeat(n), "]".repeat(n))
    }),
    ("spans", 2_000, |n| {
        format!("{}a{}\n", "[".repeat(n), "]{.c}".repeat(n))
    }),
    ("quotes", 2_000, |n| format!("{}a\n", ">".repeat(n))),
    ("lists", 2_000, |n| format!("{}a\n", "- ".repeat(n))),
    // The source is square in the depth: a depth twice as deep is four
    // times the size.
    ("indented-lists", 40_000, |n| {
        let depth = n.isqrt();
        (0..depth)
            .map(|level| format!("{}- a\n", "  ".repeat(level)))
            .collect()
    }),
    ("ordered-lists", 40_000, |n| {
        let depth = n.isqrt();
        (0..depth)
            .map(|level| format!("{}1. a\n", "   ".repeat(level)))
            .collect()
    }),
    ("closers", 2_000, |n| "a* ".repeat(n)),
    ("strong-openers", 2_000, |n| {
        format!("{}{}", "**a ".repeat(n), "b*".repeat(n))
    }),
    ("dollars", 2_000, |n| "$a ".repeat(n)),
    ("round-formulas", 2_000, |n| "\\\\(a ".repeat(n)),
    ("square-formulas", 2_000, |n| "\\\\[a ".repeat(n)),
    ("ticked-dollars", 2_000, |n| "$`a ".repeat(n)),
    ("code", 2_000, |n| "`a ".repeat(n)),
    ("shortcut-references", 2_000, |n| {
        format!("[a]: /u\n\n{}", "[a] ".repeat(n))
    }),
];

/// Shapes of one tile of a size.
const TILES: &[Shape] = &[
    ("read:long-paragraph", 1_000, |n| {
        "line of one *long* paragraph\n".repeat(n)
    }),
    ("read:wide-table", 1_000, |n| {
        format!(
            "{}|\n{}|\n{}|\n",
            "| h ".repeat(n),
            "| - ".repeat(n),
            "| *c* ".repeat(n)
        )
    }),
    ("read:html-block", 1_000, |n| {
        format!("<div>\n{}</div>\n", "<b>line</b>\n".repeat(n))
    }),
    ("read:code-indented", 1_000, |n| "    code line\n".repeat(n)),
    ("read:comment-block", 1_000, |n| {
        format!("%%\n{}%%\n", "comment line\n".repeat(n))
    }),
    ("read:metadata", 1_000, |n| {
        format!("---\n{}---\n", "- item\n".repeat(n))
    }),
];

/// What is counted: `source` parsed and dropped, or the tile at the middle
/// of `snapshot` read.
#[inline(never)]
fn run(source: &str, snapshot: Option<&Snapshot>) {
    match snapshot {
        None => drop(black_box(markdown_core::parse(black_box(source)))),
        Some(snapshot) => {
            let tile = snapshot
                .tile_at_byte(source.len() / 2)
                .expect("expected a tile");
            let bounds = snapshot.tile_bounds_at(tile).expect("expected a tile");
            assert!(
                (bounds.end - bounds.start) * 4 > source.len(),
                "expected one tile to hold the lines"
            );
            drop(black_box(snapshot.tile_nodes(black_box(tile))));
            drop(black_box(snapshot.tile_tokens(black_box(tile))));
        }
    }
}

fn main() {
    let arguments: Vec<String> = env::args().skip(1).collect();
    match arguments.as_slice() {
        [] => {
            for (name, size, _) in SHAPES {
                println!("{name} {size}");
            }
            for (name, size, _) in TILES {
                println!("{name} {size}");
            }
        }
        [name, size] if name.starts_with("read:") => {
            let (_, _, shape) = TILES
                .iter()
                .find(|(each, _, _)| each == name)
                .expect("expected a shape");
            let source = shape(size.parse().expect("expected a size"));
            let session =
                Session::open(&source, DialectProfile::core()).expect("expected a session");
            run(&source, Some(&session.snapshot()));
        }
        [name, size] => {
            let (_, _, shape) = SHAPES
                .iter()
                .find(|(each, _, _)| each == name)
                .expect("expected a shape");
            let source = shape(size.parse().expect("expected a size"));
            run(&source, None);
        }
        _ => panic!("expected no arguments, or a shape and a size"),
    }
}
