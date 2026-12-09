#!/bin/sh
set -eu

# Clippy (each crate denies clippy::pedantic in src/lib.rs) and rustdoc, with
# warnings as errors, from the toolchain packages/markdown-core-rs/
# rust-toolchain.toml pins: the Rust core, then the language server, which is
# a workspace of its own.
cd packages/markdown-core-rs
cargo clippy --all-targets --locked -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked
cd ../markdown-core-lsp
cargo clippy --all-targets --locked -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked
