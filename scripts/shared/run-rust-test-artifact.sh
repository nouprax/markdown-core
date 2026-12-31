#!/usr/bin/env bash
# Runs the Rust workspace's prebuilt test executables and release Callgrind
# complexity harnesses (scripts/build/create-rust-tests.sh) without a Rust
# toolchain. Arguments after the artifact directory go to every test harness.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
. "$root/scripts/shared/artifact.sh"
artifact_dir=${1:-}
[ -n "$artifact_dir" ] || { echo "usage: $0 <artifact-dir> [harness-args...]" >&2; exit 2; }
shift

artifact_verify "$artifact_dir" rust-test-binaries
if ! grep -Fxq "root_dir=$root" "$artifact_dir/manifest.txt"; then
    echo "the Rust test executables were built for another checkout path; fixtures resolve from it:" >&2
    grep '^root_dir=' "$artifact_dir/manifest.txt" >&2
    exit 1
fi
binaries="$root/build/ci-rust-tests"
rm -rf "$binaries"
mkdir -p "$binaries"
artifact_extract "$artifact_dir" rust-test-binaries.tar.gz "$binaries"

failed=()
while IFS=$'\t' read -r name rel_dir; do
    echo "Running $name ($rel_dir)"
    chmod +x "$binaries/$name"
    (cd "$root/$rel_dir" && CARGO_MANIFEST_DIR="$root/$rel_dir" "$binaries/$name" "$@") || failed+=("$name")
done <"$binaries/tests.tsv"
if [ "$#" -eq 0 ]; then
    chmod +x "$binaries/example-linear" "$binaries/example-sublinear"
    MARKDOWN_CORE_LINEAR_BINARY="$binaries/example-linear" \
        node "$root/scripts/correctness/check-rust-linear.mjs" || failed+=("example-linear")
    MARKDOWN_CORE_SUBLINEAR_BINARY="$binaries/example-sublinear" \
        node "$root/scripts/correctness/check-rust-sublinear.mjs" || failed+=("example-sublinear")
fi

if [ "${#failed[@]}" -ne 0 ]; then
    echo "failed Rust test targets: ${failed[*]}" >&2
    exit 1
fi
