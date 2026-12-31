#!/usr/bin/env bash
# Builds every Rust workspace test executable plus the release `linear` and
# `sublinear` Callgrind harnesses without running them, packed with a manifest
# that scripts/shared/run-rust-test-artifact.sh consumes.
#
# Integration tests locate repository fixtures through env!("CARGO_MANIFEST_DIR"),
# which is fixed at compile time, so the manifest records the checkout root and
# tests.tsv records each target's relative crate directory. Doc tests compile at
# run time and cannot be prebuilt; workspace crates have none that run.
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
(cd "$root" && CARGO_PROFILE_DEV_DEBUG=line-tables-only cargo test --locked --workspace --no-run --message-format=json) >"$work/cargo.json"
jq -r --arg root "$root/" '
    select(.reason == "compiler-artifact" and .profile.test and .executable != null)
    | (.manifest_path | sub("/Cargo\\.toml$"; "") | ltrimstr($root)) as $rel_dir
    | ($rel_dir | split("/") | last) as $pkg
    | "\($pkg)-\(.target.kind[0])-\(.target.name)\t\($rel_dir)\t\(.executable)"
' "$work/cargo.json" | sort >"$work/targets.tsv"
[ -s "$work/targets.tsv" ] || { echo "cargo built no test executables" >&2; exit 1; }
while IFS=$'\t' read -r name rel_dir executable; do
    cp "$executable" "$work/bin/$name"
    printf '%s\t%s\n' "$name" "$rel_dir" >>"$work/bin/tests.tsv"
done <"$work/targets.tsv"

(cd "$crate" && cargo build --locked --release --example linear --example sublinear --message-format=json) >"$work/examples.json"
for example_name in linear sublinear; do
    example_bin=$(jq -r --arg ex "$example_name" '
        select(.reason == "compiler-artifact" and (.target.kind | index("example")) and .target.name == $ex and .executable != null)
        | .executable
    ' "$work/examples.json" | tail -n 1)
    [ -n "$example_bin" ] && [ -f "$example_bin" ] || { echo "missing release example executable: $example_name" >&2; exit 1; }
    cp "$example_bin" "$work/bin/example-$example_name"
done

rm -rf "$output"
mkdir -p "$output"
tar -czf "$output/rust-test-binaries.tar.gz" -C "$work/bin" .
cat >"$output/manifest.txt" <<MANIFEST
schema=2
kind=rust-test-binaries
source_sha=$(artifact_source_sha "$root")
root_dir=$root
MANIFEST
artifact_sha256_write "$output" rust-test-binaries.tar.gz manifest.txt
