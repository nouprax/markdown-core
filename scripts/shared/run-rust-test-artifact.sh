#!/usr/bin/env bash
# Runs the Rust core's prebuilt test executables (scripts/build/create-rust-tests.sh)
# from the crate directory, every target even after a failure, without a
# Rust toolchain. Arguments after the artifact directory go to every harness.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
. "$root/scripts/shared/artifact.sh"
artifact_dir=${1:-}
[ -n "$artifact_dir" ] || { echo "usage: $0 <artifact-dir> [harness-args...]" >&2; exit 2; }
shift
crate="$root/packages/markdown-core-rs"

artifact_verify "$artifact_dir" rust-test-binaries
if ! grep -Fxq "crate_dir=$crate" "$artifact_dir/manifest.txt"; then
    echo "the Rust test executables were built for another checkout path; fixtures resolve from it:" >&2
    grep '^crate_dir=' "$artifact_dir/manifest.txt" >&2
    exit 1
fi
binaries="$root/build/ci-rust-tests"
rm -rf "$binaries"
mkdir -p "$binaries"
artifact_extract "$artifact_dir" rust-test-binaries.tar.gz "$binaries"

cd "$crate"
failed=()
while read -r name; do
    echo "Running $name"
    chmod +x "$binaries/$name"
    CARGO_MANIFEST_DIR="$crate" "$binaries/$name" "$@" || failed+=("$name")
done <"$binaries/tests.txt"
if [ "${#failed[@]}" -ne 0 ]; then
    echo "failed Rust test targets: ${failed[*]}" >&2
    exit 1
fi
