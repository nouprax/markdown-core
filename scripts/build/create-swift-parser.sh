#!/usr/bin/env bash
# Builds the Rust parser as MarkdownCoreWire.xcframework, the binary target
# the Swift package links: one static library per Apple platform, each with
# the C ABI header (packages/markdown-core-rs/include) and the module map
# that names it MarkdownCoreWire.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
output=${1:-"$root/build/swift/MarkdownCoreWire.xcframework"}
crate="$root/packages/markdown-core-rs"
out="$root/build/rust"
work="$root/build/swift/parser"
triples=(aarch64-apple-darwin x86_64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim x86_64-apple-ios)

# The crate's rust-toolchain.toml picks the toolchain; each target is added
# to it.
(cd "$crate" && rustup target add "${triples[@]}")
for triple in "${triples[@]}"; do
    (cd "$crate" && cargo rustc --locked --release --lib --crate-type staticlib \
        --target "$triple" --target-dir "$out")
done
lib() { echo "$out/$1/release/libmarkdown_core.a"; }

rm -rf "$work" "$output"
mkdir -p "$work/macos" "$work/ios-simulator" "$work/headers"
lipo -create "$(lib aarch64-apple-darwin)" "$(lib x86_64-apple-darwin)" \
    -output "$work/macos/libmarkdown_core.a"
lipo -create "$(lib aarch64-apple-ios-sim)" "$(lib x86_64-apple-ios)" \
    -output "$work/ios-simulator/libmarkdown_core.a"
cp "$crate/include/markdown_core_wire.h" "$work/headers/"
cat >"$work/headers/module.modulemap" <<'MAP'
module MarkdownCoreWire {
    header "markdown_core_wire.h"
    export *
}
MAP
xcodebuild -create-xcframework \
    -library "$work/macos/libmarkdown_core.a" -headers "$work/headers" \
    -library "$(lib aarch64-apple-ios)" -headers "$work/headers" \
    -library "$work/ios-simulator/libmarkdown_core.a" -headers "$work/headers" \
    -output "$output"
