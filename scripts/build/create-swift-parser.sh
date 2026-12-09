#!/usr/bin/env bash
# Builds the Rust parser as MarkdownCoreWire.xcframework, the binary target
# the Swift package links: one stripped static library per Apple platform,
# each with the C ABI header (packages/markdown-core-rs/include) and the
# module map that names it MarkdownCoreWire.
#
# The framework is tracked at packages/swift-markdown-core, so a SwiftPM
# consumer of the Git repository resolves it. The build is reproducible and
# needs no Apple SDK: the repository's pinned toolchain cross-compiles each Apple
# target, source paths are remapped, the deployment targets are fixed, and
# scripts/build/xcframework.mjs assembles the archives and the Info.plist.
# `--check` builds into a temporary folder and fails unless the tracked
# framework is that build; CI runs it on Linux for every change.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
tracked="$root/packages/swift-markdown-core/MarkdownCoreWire.xcframework"
check=0
output=$tracked
case "${1:-}" in
    --check) check=1 ;;
    "") ;;
    *) output=$1 ;;
esac
crate="$root/packages/markdown-core-rs"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
triples=(aarch64-apple-darwin x86_64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim x86_64-apple-ios)

# The root rust-toolchain.toml picks the toolchain and its llvm-tools; each
# target is added to it.
cd "$crate"
rustup target add "${triples[@]}" >/dev/null
base=$(rustc --print sysroot)
strip="$base/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/llvm-strip"
[ -x "$strip" ] || { echo "llvm-strip is missing: rustup component add llvm-tools" >&2; exit 1; }

# The package's minimum platforms (Package.swift).
export MACOSX_DEPLOYMENT_TARGET=26.0 IPHONEOS_DEPLOYMENT_TARGET=26.0
# Cargo runs rustc from the workspace root, so remapping the root keeps the
# checkout path out of the libraries.
export RUSTFLAGS="--remap-path-prefix=$root=markdown-core"
export CARGO_PROFILE_RELEASE_LTO=true CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1
mkdir -p "$work/libraries" "$work/headers"
for triple in "${triples[@]}"; do
    cargo rustc --quiet --locked --release --lib --crate-type staticlib \
        --target "$triple" --target-dir "$work/target"
    cp "$work/target/$triple/release/libmarkdown_core.a" "$work/libraries/$triple.a"
    "$strip" -S "$work/libraries/$triple.a"
done
cp "$crate/include/markdown_core_wire.h" "$work/headers/"
cat >"$work/headers/module.modulemap" <<'MAP'
module MarkdownCoreWire {
    header "markdown_core_wire.h"
    export *
}
MAP

if [ "$check" = 1 ]; then
    node "$root/scripts/build/xcframework.mjs" "$work/MarkdownCoreWire.xcframework" "$work/headers" "$work/libraries"
    if ! diff -r "$work/MarkdownCoreWire.xcframework" "$tracked" >/dev/null; then
        echo "packages/swift-markdown-core/MarkdownCoreWire.xcframework is not the build of the Rust parser;" >&2
        echo "run scripts/build/create-swift-parser.sh and commit the framework" >&2
        exit 1
    fi
    echo "ok: the tracked MarkdownCoreWire.xcframework is the build of the Rust parser"
else
    node "$root/scripts/build/xcframework.mjs" "$output" "$work/headers" "$work/libraries"
fi
