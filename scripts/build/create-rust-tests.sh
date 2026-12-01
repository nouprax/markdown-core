#!/usr/bin/env bash
# Builds the Rust core's test executables without running them: the lib, bin
# and integration-test harnesses that `cargo test` would build, packed with a
# manifest that scripts/shared/run-rust-test-artifact.sh consumes.
#
# The tests locate repository fixtures through env!("CARGO_MANIFEST_DIR"),
# which is fixed at compile time, so the manifest records the crate directory
# and the consumer refuses a checkout at any other path. Doc tests compile at
# run time and cannot be prebuilt; the crate has none that run (they are
# `markdown` or `ignore` blocks).
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
. "$root/scripts/shared/artifact.sh"
output=${1:-"$root/build/ci-artifacts/rust"}
crate="$root/packages/markdown-core-rs"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

mkdir -p "$work/bin"
# Line tables keep panic locations and drop the rest of the debug info, which
# would otherwise make most of the artifact.
(cd "$crate" && CARGO_PROFILE_DEV_DEBUG=line-tables-only cargo test --locked --no-run --message-format=json) >"$work/cargo.json"
jq -r 'select(.reason == "compiler-artifact" and .profile.test and .executable != null)
    | "\(.target.kind[0])-\(.target.name)\t\(.executable)"' "$work/cargo.json" | sort >"$work/targets.tsv"
[ -s "$work/targets.tsv" ] || { echo "cargo built no test executables" >&2; exit 1; }
while IFS=$'\t' read -r name executable; do
    cp "$executable" "$work/bin/$name"
    echo "$name" >>"$work/bin/tests.txt"
done <"$work/targets.tsv"

rm -rf "$output"
mkdir -p "$output"
tar -czf "$output/rust-test-binaries.tar.gz" -C "$work/bin" .
cat >"$output/manifest.txt" <<MANIFEST
schema=1
kind=rust-test-binaries
source_sha=$(artifact_source_sha "$root")
crate_dir=$crate
MANIFEST
artifact_sha256_write "$output" rust-test-binaries.tar.gz manifest.txt
