//! Gate G, fault injection: each kind of mistake an incremental engine can
//! make is injected in turn, and the random edit histories must catch it
//! (a difference from a fresh open or from the legacy oracle) within a few
//! seeds; without a fault, the same seeds pass.

mod support;

use markdown_core::session::fault::{self, Fault};
use support::trail::trail;

/// The first seed of `seeds` whose history differs, under `fault`.
fn detect(fault_kind: Fault, seeds: core::ops::Range<u64>) -> Option<(u64, String)> {
    fault::set(fault_kind);
    let found = seeds
        .into_iter()
        .find_map(|seed| trail(seed, 100).err().map(|error| (seed, error)));
    fault::set(Fault::None);
    found
}

fn check(fault_kind: Fault) {
    let (seed, error) = detect(fault_kind, 1..41)
        .unwrap_or_else(|| panic!("{fault_kind:?} went unnoticed in 40 seeds"));
    let first = error.lines().next().unwrap_or_default();
    println!("{fault_kind:?}: caught at seed {seed}: {first}");
}

#[test]
fn short_reach() {
    check(Fault::ShortReach);
}

#[test]
fn stale_answers() {
    check(Fault::StaleAnswers);
}

#[test]
fn no_remote_owners() {
    check(Fault::NoRemoteOwners);
}

#[test]
fn reuse_on_events() {
    check(Fault::ReuseOnEvents);
}

#[test]
fn no_fault() {
    assert_eq!(detect(Fault::None, 1..41).map(|(seed, _)| seed), None);
}
