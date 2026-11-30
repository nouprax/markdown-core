//! Gate E benchmark: for documents of N short paragraphs (default 10 000),
//! the time of a new full parse (`Session::open` and its document), of the
//! legacy continuous parse, and of one-byte incremental edits at random
//! paragraphs; prints p50 and p95 of each and the incremental / full ratio.
//!
//! `cargo run --release --example bench -- [paragraphs] [edits]`

use markdown_core::session::{Edit, Profile, Session};
use std::time::{Duration, Instant};

fn percentile(list: &mut [Duration], p: f64) -> Duration {
    list.sort();
    list[((list.len() as f64 - 1.0) * p).round() as usize]
}

fn main() {
    let count: usize = std::env::args()
        .nth(1)
        .map_or(10_000, |a| a.parse().unwrap());
    let edits: usize = std::env::args().nth(2).map_or(500, |a| a.parse().unwrap());
    let mut text = String::new();
    let mut starts = vec![];
    for index in 0..count {
        starts.push(text.len());
        text.push_str(&format!("p{index:06} *words* words [link](/u) words\n\n"));
    }
    let profile = Profile::dialect();
    let runs = 15;
    let mut full = vec![];
    let mut once = vec![];
    let mut oracle = vec![];
    for _ in 0..runs {
        let start = Instant::now();
        let session = Session::open(&text, &profile);
        let document = session.snapshot().document();
        full.push(start.elapsed());
        drop(document);
        let start = Instant::now();
        let document = markdown_core::parse(&text);
        once.push(start.elapsed());
        drop(document);
        let start = Instant::now();
        let document = markdown_core::oracle::parse(&text);
        oracle.push(start.elapsed());
        drop(document);
    }
    let mut session = Session::open(&text, &profile);
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut incremental = vec![];
    for _ in 0..edits {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let at = starts[(seed % count as u64) as usize] + 8;
        let snapshot = session.snapshot();
        let start = Instant::now();
        let applied = session
            .edit(
                snapshot.revision(),
                &[Edit::new(
                    at..at + 1,
                    if seed.is_multiple_of(2) { "W" } else { "w" },
                )],
            )
            .unwrap();
        incremental.push(start.elapsed());
        assert_eq!(applied.work.full_parses, 0);
    }
    let (f50, f95) = (percentile(&mut full, 0.5), percentile(&mut full, 0.95));
    let (o50, o95) = (percentile(&mut once, 0.5), percentile(&mut once, 0.95));
    let (l50, l95) = (percentile(&mut oracle, 0.5), percentile(&mut oracle, 0.95));
    let (i50, i95) = (
        percentile(&mut incremental, 0.5),
        percentile(&mut incremental, 0.95),
    );
    println!(
        "paragraphs {count}, bytes {}, edits {edits}, full runs {runs}",
        text.len()
    );
    println!("new full (open + document): p50 {f50:?} p95 {f95:?}");
    println!("one-shot parse():           p50 {o50:?} p95 {o95:?}");
    println!("legacy continuous parse:    p50 {l50:?} p95 {l95:?}");
    println!("incremental edit:           p50 {i50:?} p95 {i95:?}");
    println!(
        "incremental p95 / new full p95 = {:.4} (gate: <= 0.20)",
        i95.as_secs_f64() / f95.as_secs_f64()
    );
}
