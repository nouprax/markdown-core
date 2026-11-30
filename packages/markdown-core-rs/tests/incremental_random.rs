//! Random edit histories: after every accepted batch the session's
//! snapshot equals a fresh open of its text (segmentation, events, nodes,
//! dependency index) and the one-shot legacy oracle (the AST dump).
//!
//! `cargo test --release --test incremental_random` runs 20 seeds × 100
//! steps; `-- --ignored` adds the long run, 100 seeds × 500 steps.

mod support;

use support::trail::trail;

#[test]
fn trails() {
    for seed in 1..=20 {
        trail(seed, 100).unwrap_or_else(|error| panic!("{error}"));
    }
}

#[test]
#[ignore = "long: 100 seeds × 500 steps"]
fn trails_more() {
    // `HISTORY_SEEDS=a..b` runs other seeds.
    let range = std::env::var("HISTORY_SEEDS")
        .ok()
        .map_or(1000..1100, |value| {
            let (a, b) = value.split_once("..").expect("a..b");
            a.parse().unwrap()..b.parse().unwrap()
        });
    for seed in range {
        trail(seed, 500).unwrap_or_else(|error| panic!("{error}"));
    }
}
