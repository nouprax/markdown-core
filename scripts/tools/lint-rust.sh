#!/bin/sh
set -eu

# Clippy (the crate denies clippy::pedantic in src/lib.rs) and rustdoc, with
# warnings as errors, over every crate of the root Cargo workspace, from the
# toolchain the root rust-toolchain.toml pins.
cargo clippy --workspace --all-targets --locked -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
