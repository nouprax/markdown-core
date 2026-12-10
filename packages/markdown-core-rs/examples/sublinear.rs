//! Incremental single-edit workloads across top-level, nested-container,
//! table, fenced-code, and remote-reference document shapes, for
//! `scripts/correctness/check-rust-sublinear.mjs`, which counts the
//! instructions of [`run`][] at `N` and `4 * N` under callgrind: single-edit
//! incremental cost is sublinear (`O(log B)`) in document size.
//!
//! `sublinear` lists the shapes, one per line, with base size `N`;
//! `sublinear <shape> <size>` opens a session on `<size>` and runs one edit.
//!
//! The `text-*` shapes run the text layer alone (`TextStore`): one commit,
//! and every unit conversion and line lookup, on `<size>` bytes. Their base
//! sizes step from 64 KiB to 16 MiB, so the gate covers 64 KiB up to 64 MiB.

use markdown_core::ast::Bounds;
use markdown_core::session::{DialectProfile, Edit, EditDiff, Revision, Session, Snapshot, Unit};
use markdown_core::text::TextStore;
use std::env;
use std::hint::black_box;

#[path = "../tests/shapes/mod.rs"]
mod shapes;
use shapes::{
    edit_at, spread, AROUND, BATCH, CASCADE_CASES, CASES, FIXED, LINES, LISTED, NEXT_CASES,
    NEXT_FIXED, NEXT_SPREAD, SCRIPT, SPREAD,
};

/// Every reader of the tile at byte `at`: what is counted.
#[inline(never)]
fn run_read(snapshot: &Snapshot, at: usize) -> usize {
    let tile = snapshot
        .tile_at_byte(black_box(at))
        .expect("expected a tile");
    let nodes = snapshot.tile_nodes(tile).expect("expected a tile");
    let tokens = snapshot.tile_tokens(tile).expect("expected a tile");
    let mut sum = nodes.nodes.len() + tokens.len();
    for depth in 0..nodes.path.len() {
        let bounds = snapshot
            .container_bounds(tile, u16::try_from(depth).expect("expected a depth"))
            .expect("expected a container");
        sum += bounds.end - bounds.start;
    }
    for index in 0..tokens.len() {
        if let Some((far, _)) =
            snapshot.partner_of(tile, u32::try_from(index).expect("expected a token"))
        {
            sum += far;
        }
    }
    let owner = snapshot.tile_owner_at(tile).expect("expected a tile");
    sum += snapshot.tile_index_of(owner).expect("expected a tile");
    for found in snapshot.unresolved_in(tile) {
        sum += found.whole.end - found.whole.start + found.key.len();
    }
    black_box(sum)
}

/// The readers of the part of a tile around byte `at`, and the partner of
/// its token `token`: what is counted in each shape, and all that is in a
/// shape of one long line, where a tile is as long as its line.
#[inline(never)]
fn run_read_part(snapshot: &Snapshot, at: usize, token: u32) -> usize {
    let tile = snapshot
        .tile_at_byte(black_box(at))
        .expect("expected a tile");
    let part = Bounds::new(at, at + 1);
    let nodes = snapshot.tile_nodes_in(tile, part).expect("expected a part");
    let tokens = snapshot
        .tile_tokens_in(tile, part)
        .expect("expected a part");
    let mut sum = nodes.nodes.len() + nodes.path.len() + tokens.len();
    // The containers of the tile: a part has the nodes of its tile that
    // it is cut in after them.
    for depth in 0.. {
        let Some(bounds) = snapshot.container_bounds(tile, depth) else {
            break;
        };
        sum += bounds.end - bounds.start;
    }
    if let Some((far, _)) = snapshot.partner_of(tile, black_box(token)) {
        sum += far;
    }
    if let Some((far, _)) = snapshot.partner_at(tile, black_box(at)) {
        sum += far;
    }
    for found in snapshot.unresolved_at(tile, part) {
        sum += found.whole.end - found.whole.start + found.key.len();
    }
    let owner = snapshot.tile_owner_at(tile).expect("expected a tile");
    sum += snapshot.tile_index_of(owner).expect("expected a tile");
    black_box(sum)
}

/// The unresolved references of the run of tiles around the tile at
/// `at`: what the diagnostics of a document ask of each tile with a
/// bracket of no construct.
#[inline(never)]
fn run_read_around(snapshot: &Snapshot, at: usize) -> usize {
    let tile = snapshot
        .tile_at_byte(black_box(at))
        .expect("expected a tile");
    let (run, found) = snapshot.unresolved_around(tile);
    let mut sum = run.end - run.start;
    for found in found {
        sum += found.whole.end - found.whole.start + found.key.len();
    }
    black_box(sum)
}

/// Text-layer shapes: base sizes in bytes.
const TEXT_CASES: &[(&str, usize)] = &[
    ("text-64k", 64 << 10),
    ("text-256k", 256 << 10),
    ("text-1m", 1 << 20),
    ("text-4m", 4 << 20),
    ("text-16m", 16 << 20),
];

/// Text of about `size` bytes with every scalar width and line ending.
fn text_of(size: usize) -> String {
    let line = "plain words, é, 中文 and 😀 on one line\r\nnext line\nlast\r";
    line.repeat(size / line.len() + 1)
}

/// One commit in the middle and each conversion at spread offsets: what is counted.
#[inline(never)]
fn run_text(store: &TextStore, edit: &Edit) -> (TextStore, usize) {
    let (next, _) = store
        .commit_batch(Revision(1), black_box(std::slice::from_ref(edit)))
        .expect("expected valid edit")
        .expect("expected a change");
    let mut sum = 0usize;
    let len = next.len_bytes();
    let lines = next.line_count();
    let units = next.len(Unit::Utf16);
    // Enough spread offsets that where each lands inside its leaf averages out.
    const STEPS: usize = 61;
    for step in 1..STEPS {
        let line = lines / STEPS * step;
        let start = next.line_start(black_box(line)).expect("expected a line");
        sum += next.line_at(black_box(start)).expect("expected a border");
        sum += next
            .to_unit(black_box(start), Unit::Utf16)
            .expect("expected a border");
        // A unit offset inside a surrogate pair is an error, which costs the same walk.
        sum += next
            .to_byte(black_box(units / STEPS * step), Unit::Utf16)
            .unwrap_or(0);
    }
    black_box(len);
    (next, sum)
}

/// Submit one localized edit and probe top-level block metadata: what is counted.
#[inline(never)]
fn run(session: &mut Session, edits: &[Edit]) -> (Snapshot, EditDiff) {
    let rev = session.snapshot().revision();
    let (snap, diff) = session
        .submit_edits(rev, black_box(edits))
        .expect("expected valid edit");
    black_box(snap.block_count());
    black_box(snap.block_bounds_at(0));
    (snap, diff)
}

fn main() {
    let arguments: Vec<String> = env::args().skip(1).collect();
    match arguments.as_slice() {
        [] => {
            for (name, size, _) in CASES {
                let sort = |name: &str| {
                    if LISTED.contains(&name) {
                        " listed"
                    } else {
                        ""
                    }
                };
                println!("{name} {size}{}", sort(name));
                if SPREAD.contains(name) {
                    for kind in ["write", "flip"] {
                        let each = format!("{kind}:{name}");
                        println!("{each} {size}{}", sort(&each));
                    }
                    println!("read:{name} {size}");
                } else if !FIXED.contains(name) {
                    for place in ["start", "end"] {
                        let each = format!("{name}@{place}");
                        println!("{each} {size}{}", sort(&each));
                    }
                    println!("write:{name} {size}{}", sort(name));
                    println!("read:{name} {size}");
                }
            }
            println!("{} {}", BATCH.0, BATCH.1);
            for (name, size) in TEXT_CASES {
                println!("{name} {size}");
            }
        }
        [flag] if flag == "--report-pending" => {
            for (name, size, _) in NEXT_CASES {
                println!("{name} {size} constant-output");
                if NEXT_SPREAD.contains(name) {
                    println!("max-spread:{name} {size} constant-output");
                } else if !NEXT_FIXED.contains(name) {
                    for place in ["start", "end"] {
                        println!("{name}@{place} {size} constant-output");
                    }
                }
            }
            for (name, size, _) in CASCADE_CASES {
                println!("{name} {size} cascade");
            }
        }
        [name, size] if name.starts_with("text-") => {
            let source = text_of(size.parse().expect("expected a size"));
            let store = TextStore::from_text(&source);
            let at = source.as_bytes()[..source.len() / 2]
                .windows(5)
                .rposition(|part| part == b"plain")
                .expect("expected a line");
            let edit = Edit::replace(at, at + 5, "edited words");
            let out = run_text(black_box(&store), black_box(&edit));
            drop(black_box(out));
        }
        [name, size] if name == BATCH.0 => {
            let size: usize = size.parse().expect("expected a size");
            let (source, _) = (CASES[0].2)(size);
            let edits: Vec<Edit> = (0..16)
                .map(|step| {
                    let needle = format!("Paragraph {:05}", size / 16 * step);
                    let at = source.find(&needle).expect("expected a paragraph");
                    Edit::replace(at, at + 15, "Paragraph XXXXX")
                })
                .collect();
            let mut session =
                Session::open(&source, DialectProfile::core()).expect("expected open session");
            let out = run(black_box(&mut session), black_box(&edits));
            drop(black_box(out));
        }
        [name, size] => {
            let (max_spread, name) = match name.strip_prefix("max-spread:") {
                Some(name) => (true, name),
                None => (false, name.as_str()),
            };
            let (flip, name) = match name.strip_prefix("flip:") {
                Some(name) => (true, name),
                None => (false, name),
            };
            let (write, name) = match name.strip_prefix("write:") {
                Some(name) => (true, name),
                None => (flip, name),
            };
            let (read, name) = match name.strip_prefix("read:") {
                Some(name) => (true, name),
                None => (false, name),
            };
            let (name, place) = name.split_once('@').unwrap_or((name, "middle"));
            let (_, _, builder) = CASES
                .iter()
                .chain(NEXT_CASES.iter())
                .chain(CASCADE_CASES.iter())
                .find(|(each, _, _)| *each == name)
                .expect("expected a shape");
            let (source, edit) = builder(size.parse().expect("expected a size"));
            let is_spread = SPREAD.contains(&name) || NEXT_SPREAD.contains(&name);
            let mut session =
                Session::open(&source, DialectProfile::core()).expect("expected open session");
            if max_spread {
                let mut worst = 0usize;
                for edit in spread(&source) {
                    let mut one = Session::open(&source, DialectProfile::core())
                        .expect("expected open session");
                    let out = run(black_box(&mut one), black_box(std::slice::from_ref(&edit)));
                    worst = worst.max(out.1.tiles.len());
                    drop(black_box(out));
                }
                println!("{worst}");
                return;
            }
            if write {
                let places: Vec<usize> = if is_spread {
                    let all = spread(&source);
                    let place = |step: usize| all[(all.len() - 1) * step / 3].range.start;
                    if flip {
                        (0..4).rev().map(place).collect()
                    } else {
                        (0..4)
                            .map(|step| place(step) + step * SCRIPT.len())
                            .collect()
                    }
                } else {
                    vec![edit_at(&source, edit, "middle").range.start]
                };
                for at in places {
                    for count in 0..SCRIPT.len() {
                        let edit = Edit::insert(at + count, &SCRIPT[count..=count]);
                        let out = run(
                            black_box(&mut session),
                            black_box(std::slice::from_ref(&edit)),
                        );
                        drop(black_box(out));
                    }
                }
                return;
            }
            if is_spread && !read {
                for edit in spread(&source) {
                    let out = run(
                        black_box(&mut session),
                        black_box(std::slice::from_ref(&edit)),
                    );
                    drop(black_box(out));
                }
                println!("1");
                return;
            }
            if read {
                let snapshot = session.snapshot();
                let places: Vec<usize> = if is_spread {
                    spread(&source)
                        .iter()
                        .map(|edit| edit.range.start)
                        .collect()
                } else {
                    ["start", "middle", "end"]
                        .iter()
                        .map(|place| edit_at(&source, edit.clone(), place).range.start)
                        .collect()
                };
                let mut sum = 0;
                for (step, at) in places.iter().enumerate() {
                    let tile = snapshot.tile_at_byte(*at).expect("expected a tile");
                    let count = snapshot.tile_tokens(tile).expect("expected a tile").len();
                    let token =
                        u32::try_from(count * step / places.len()).expect("expected a token");
                    sum += run_read_part(black_box(&snapshot), *at, token);
                    if !LINES.contains(&name) && !NEXT_SPREAD.contains(&name) {
                        sum += run_read(black_box(&snapshot), *at);
                    }
                    if AROUND.contains(&name) {
                        sum += run_read_around(black_box(&snapshot), *at);
                    }
                }
                black_box(sum);
            } else {
                let edit = edit_at(&source, edit, place);
                let out = run(
                    black_box(&mut session),
                    black_box(std::slice::from_ref(&edit)),
                );
                println!("{}", out.1.tiles.len());
                drop(black_box(out));
            }
        }
        _ => panic!("expected no arguments, --report-pending, or a shape and a size"),
    }
}
