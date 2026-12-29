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

use markdown_core::ast::{Bounds, Node};
use markdown_core::session::{
    Class, DialectProfile, Edit, EditDiff, Revision, Session, Snapshot, Unit,
};
use markdown_core::text::TextStore;
use std::env;
use std::hint::black_box;

#[path = "../tests/diffs/mod.rs"]
mod diffs;
#[path = "../tests/shapes/mod.rs"]
mod shapes;
use shapes::{
    edit_at, spread, AROUND, BATCH, CASCADE_CASES, CASES, DEEP_READ, FIXED, LINES, SCRIPT, SPREAD,
};

fn count_tree_nodes(roots: &[Node]) -> usize {
    let mut total = 0usize;
    let mut stack: Vec<&Node> = roots.iter().collect();
    while let Some(cur) = stack.pop() {
        total += 1;
        stack.extend(cur.owned());
    }
    total
}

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
    if let Some(cols) = snapshot.table_columns(tile) {
        sum += cols.len();
    }
    black_box(sum)
}

/// The readers of the part of a tile around byte `at`, and the partner of
/// its token `token`: what is counted in each shape, and all that is in a
/// shape of one long line, where a tile is as long as its line.
#[inline(never)]
fn run_read_part(snapshot: &Snapshot, at: usize, token: u32) -> (usize, usize) {
    let tile = snapshot
        .tile_at_byte(black_box(at))
        .expect("expected a tile");
    let part = Bounds::new(at, at + 1);
    let nodes = snapshot.tile_nodes_in(tile, part).expect("expected a part");
    let tokens = snapshot
        .tile_tokens_in(tile, part)
        .expect("expected a part");
    let node_count = count_tree_nodes(&nodes.nodes) + nodes.path.len();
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
    if let Some(col) = snapshot.cell_column_at(tile, black_box(at)) {
        sum += col as usize;
    }
    if let Some((start_col, cols)) = snapshot.part_table_columns(tile, part) {
        sum += start_col as usize + cols.len();
    }
    for found in snapshot.unresolved_at(tile, part) {
        sum += found.whole.end - found.whole.start + found.key.len();
    }
    let owner = snapshot.tile_owner_at(tile).expect("expected a tile");
    sum += snapshot.tile_index_of(owner).expect("expected a tile");
    (black_box(sum), node_count)
}

/// Delimiter partner lookup across fixed-count token ordinals (`O(log B + piece)`
/// independent of inline AST nesting depth `d`).
#[inline(never)]
fn run_partner(snapshot: &Snapshot, tile: usize, ords: &[u32]) -> usize {
    let mut sum = 0usize;
    for &ord in ords {
        if let Some((far_tile, far_ord)) = snapshot.partner_of(tile, black_box(ord)) {
            sum += far_tile + far_ord as usize;
        }
    }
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

/// Shapes additionally exercised under BOF `*`/`[` insert/delete flips.
const BOF_MARKER_SHAPES: &[&str] = &[
    "loose-end-paragraph",
    "nested-cross-pairs",
    "deferred-closers-single",
    "deferred-closers-nested",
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

fn count_altered_parts(after_snap: &Snapshot, diff: &EditDiff) -> usize {
    let mut altered_parts = 0usize;
    for tile_item in &diff.tiles {
        if let Some(after_bounds) = tile_item.after {
            let tile_idx = after_snap
                .tile_index_of(tile_item.owner)
                .expect("expected surviving or added tile");
            if tile_item.touched_parts.is_empty() {
                let mut at = after_bounds.start;
                if at == after_bounds.end {
                    altered_parts += 1;
                } else {
                    while at < after_bounds.end {
                        let part_bounds = after_snap
                            .tile_part_bounds(tile_idx, Bounds::new(at, at))
                            .expect("expected part");
                        altered_parts += 1;
                        at = part_bounds.end.max(at + 1);
                    }
                }
            } else {
                for &part_span in &tile_item.touched_parts {
                    let mut at = part_span.start;
                    if at >= part_span.end {
                        altered_parts += 1;
                    } else {
                        while at < part_span.end {
                            let part_bounds = after_snap
                                .tile_part_bounds(tile_idx, Bounds::new(at, at))
                                .expect("expected part");
                            altered_parts += 1;
                            at = part_bounds.end.max(at + 1);
                        }
                    }
                }
            }
        } else {
            altered_parts += 1;
        }
    }
    altered_parts
}

#[allow(clippy::too_many_lines)]
fn main() {
    let arguments: Vec<String> = env::args().skip(1).collect();
    match arguments.as_slice() {
        [] => {
            for (name, size, _) in CASES {
                let read_sort = if DEEP_READ.contains(name) {
                    " deep-read"
                } else {
                    ""
                };
                let write_sort = if DEEP_READ.contains(name) || *name == "quoted-inline-paragraph" {
                    " cascade"
                } else {
                    ""
                };
                if SPREAD.contains(name) {
                    println!("{name} {size} spread");
                    for kind in ["write", "flip"] {
                        println!("{kind}:{name} {size}{write_sort}");
                    }
                    println!("read:{name} {size}{read_sort}");
                } else if !FIXED.contains(name) {
                    println!("{name} {size}");
                    for place in ["start", "end"] {
                        println!("{name}@{place} {size}");
                    }
                    println!("write:{name} {size}{write_sort}");
                    println!("read:{name} {size}{read_sort}");
                } else {
                    println!("{name} {size}");
                }
                if DEEP_READ.contains(name) {
                    println!("partner:{name} {size}");
                }
                if BOF_MARKER_SHAPES.contains(name) {
                    println!("bof-markers:{name} {size}");
                }
                if *name == "long-paragraph-with-email" {
                    println!("seam:{name} {size}");
                }
            }
            for (name, size, _) in CASCADE_CASES {
                println!("{name} {size} cascade");
            }
            println!("{} {}", BATCH.0, BATCH.1);
            for (name, size) in TEXT_CASES {
                println!("{name} {size}");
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
            let (partner_mode, name) = match name.strip_prefix("partner:") {
                Some(rest) => (true, rest),
                None => (false, name.as_str()),
            };
            let (bof_markers, name) = match name.strip_prefix("bof-markers:") {
                Some(rest) => (true, rest),
                None => (false, name),
            };
            let (email_seam, name) = match name.strip_prefix("seam:") {
                Some(rest) => (true, rest),
                None => (false, name),
            };
            let (flip, name) = match name.strip_prefix("flip:") {
                Some(rest) => (true, rest),
                None => (false, name),
            };
            let (write, name) = match name.strip_prefix("write:") {
                Some(rest) => (true, rest),
                None => (flip, name),
            };
            let (read, name) = match name.strip_prefix("read:") {
                Some(rest) => (true, rest),
                None => (false, name),
            };
            let (name, place) = name.split_once('@').unwrap_or((name, "middle"));
            let is_cascade = CASCADE_CASES.iter().any(|(each, _, _)| *each == name);
            let (_, _, builder) = CASES
                .iter()
                .chain(CASCADE_CASES.iter())
                .find(|(each, _, _)| *each == name)
                .expect("expected a shape");
            let parsed_size: usize = size.parse().expect("expected a size");
            let (source, edit) = builder(parsed_size);
            let is_spread = SPREAD.contains(&name);
            let mut session =
                Session::open(&source, DialectProfile::core()).expect("expected open session");

            if partner_mode {
                let snapshot = session.snapshot();
                let mid = edit_at(&source, edit, "middle").range.start;
                let tile = snapshot.tile_at_byte(mid).expect("expected a tile");
                let tokens = snapshot.tile_tokens(tile).expect("expected tokens");
                let all_delims: Vec<u32> = tokens
                    .iter()
                    .enumerate()
                    .filter(|(_, tok)| matches!(tok.class, Class::Delimiter(_)))
                    .map(|(tok_idx, _)| u32::try_from(tok_idx).expect("expected u32"))
                    .collect();
                assert!(!all_delims.is_empty(), "expected delimiters in {name}");
                let chosen: Vec<u32> = (0..16)
                    .map(|slot| all_delims[(all_delims.len() - 1) * slot / 15])
                    .collect();
                let sum = run_partner(black_box(&snapshot), tile, black_box(&chosen));
                black_box(sum);
                return;
            }

            if bof_markers {
                for step_edit in [
                    Edit::insert(0, "*"),
                    Edit::delete(0, 1),
                    Edit::insert(0, "["),
                    Edit::delete(0, 1),
                ] {
                    let out = run(
                        black_box(&mut session),
                        black_box(std::slice::from_ref(&step_edit)),
                    );
                    drop(black_box(out));
                }
                if name == "deferred-closers-single" {
                    let line_end = source.find("\n\nafter\n").expect("expected tail");
                    for step_edit in [
                        Edit::insert(line_end, "](/url)"),
                        Edit::delete(line_end, line_end + 7),
                    ] {
                        let out = run(
                            black_box(&mut session),
                            black_box(std::slice::from_ref(&step_edit)),
                        );
                        drop(black_box(out));
                    }
                }
                return;
            }

            if email_seam {
                let at_mark = source.find("@example.com").expect("expected email");
                for step_edit in [
                    Edit::insert(at_mark, " "),
                    Edit::delete(at_mark, at_mark + 1),
                ] {
                    let out = run(
                        black_box(&mut session),
                        black_box(std::slice::from_ref(&step_edit)),
                    );
                    drop(black_box(out));
                }
                return;
            }

            if name == "repeated-bof-insert" && !write && !read {
                for step_idx in 0..32 {
                    let step_edit = Edit::insert(0, format!("Head {step_idx:05} paragraph.\n\n"));
                    let out = run(
                        black_box(&mut session),
                        black_box(std::slice::from_ref(&step_edit)),
                    );
                    drop(black_box(out));
                }
                println!("1");
                return;
            }

            if name == "repeated-midpoint-insert" && !write && !read {
                let needle = format!("Paragraph {:05}", parsed_size / 2);
                let mid_pos = source.find(&needle).expect("expected midpoint paragraph");
                for step_idx in 0..32 {
                    let step_edit =
                        Edit::insert(mid_pos, format!("Mid {step_idx:05} paragraph.\n\n"));
                    let out = run(
                        black_box(&mut session),
                        black_box(std::slice::from_ref(&step_edit)),
                    );
                    drop(black_box(out));
                }
                println!("1");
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
                let is_write_cascade =
                    DEEP_READ.contains(&name) || name == "quoted-inline-paragraph";
                let mut total_parts = 0usize;
                for at in places {
                    for count in 0..SCRIPT.len() {
                        let step_edit = Edit::insert(at + count, &SCRIPT[count..=count]);
                        let (after_snap, diff) = run(
                            black_box(&mut session),
                            black_box(std::slice::from_ref(&step_edit)),
                        );
                        if is_write_cascade {
                            total_parts += count_altered_parts(&after_snap, &diff);
                        }
                        drop(black_box((after_snap, diff)));
                    }
                }
                if is_write_cascade {
                    println!("{total_parts}");
                }
                return;
            }
            if is_spread && !read {
                for step_edit in spread(&source) {
                    let out = run(
                        black_box(&mut session),
                        black_box(std::slice::from_ref(&step_edit)),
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
                        .map(|step_edit| step_edit.range.start)
                        .collect()
                } else {
                    ["start", "middle", "end"]
                        .iter()
                        .map(|p| edit_at(&source, edit.clone(), p).range.start)
                        .collect()
                };
                let mut sum = 0;
                let mut returned_nodes = 0usize;
                for (step, at) in places.iter().enumerate() {
                    let tile = snapshot.tile_at_byte(*at).expect("expected a tile");
                    let count = snapshot.tile_tokens(tile).expect("expected a tile").len();
                    let token =
                        u32::try_from(count * step / places.len()).expect("expected a token");
                    let (part_sum, part_nodes) = run_read_part(black_box(&snapshot), *at, token);
                    sum += part_sum;
                    returned_nodes += part_nodes;
                    if !LINES.contains(&name) {
                        sum += run_read(black_box(&snapshot), *at);
                    }
                    if AROUND.contains(&name) {
                        sum += run_read_around(black_box(&snapshot), *at);
                    }
                }
                if DEEP_READ.contains(&name) {
                    println!("{returned_nodes}");
                }
                black_box(sum);
            } else if is_cascade {
                let before_snap = session.snapshot();
                let (after_snap, diff) = run(
                    black_box(&mut session),
                    black_box(std::slice::from_ref(&edit)),
                );
                let after_text = after_snap.text();
                diffs::check_diff(&after_text, &before_snap, &after_snap, &diff);
                let fresh_sess = Session::open(&after_text, DialectProfile::core())
                    .expect("expected open session");
                assert_eq!(
                    after_snap.materialize_ast(),
                    fresh_sess.snapshot().materialize_ast()
                );
                let altered_parts = count_altered_parts(&after_snap, &diff);
                println!("{altered_parts}");
            } else {
                let step_edit = edit_at(&source, edit, place);
                let out = run(
                    black_box(&mut session),
                    black_box(std::slice::from_ref(&step_edit)),
                );
                println!("{}", out.1.tiles.len());
                drop(black_box(out));
            }
        }
        _ => panic!("expected no arguments or a shape and a size"),
    }
}
