#!/bin/sh
# Test coverage and corpus audit.
#
# Verifies externally meaningful coverage boundaries: the dialect modules and
# plans exist, every binding consumes the shared conformance contract, and
# tests do not fetch mutable inputs at runtime.
set -eu

failures=0
fail() {
    echo "FAIL: $1" >&2
    failures=$((failures + 1))
}
note() {
    echo "ok: $1"
}

# 1. The normative dialect modules and the implementation plans exist.
target_specs_missing=0
for target_spec in \
    docs/specs/README.md \
    docs/architecture/testing.md \
    docs/architecture/syntax-conformance.md \
    docs/specs/dialect/code.md \
    docs/specs/dialect/emphasis.md \
    docs/specs/dialect/headings.md \
    docs/specs/dialect/html.md \
    docs/specs/dialect/line-breaks.md \
    docs/specs/dialect/thematic-breaks.md \
    docs/specs/dialect.md \
    docs/specs/dialect/anchors.md \
    docs/specs/dialect/attributes.md \
    docs/specs/dialect/base.md \
    docs/specs/dialect/block-identifiers.md \
    docs/specs/dialect/bracketed-spans.md \
    docs/specs/dialect/callouts.md \
    docs/specs/dialect/citations.md \
    docs/specs/dialect/comments.md \
    docs/specs/dialect/conflicts.md \
    docs/specs/dialect/cross-links.md \
    docs/specs/dialect/definition-lists.md \
    docs/specs/dialect/directives.md \
    docs/specs/dialect/footnotes.md \
    docs/specs/dialect/formulas.md \
    docs/specs/dialect/insertion.md \
    docs/specs/dialect/links-and-images.md \
    docs/specs/dialect/lists.md \
    docs/specs/dialect/marks.md \
    docs/specs/dialect/properties.md \
    docs/specs/dialect/strikethrough.md \
    docs/specs/dialect/superscript-and-subscript.md \
    docs/specs/dialect/tables.md \
    docs/specs/dialect/task-lists.md \
    docs/plans/2026-09-02-obsidian-flavored-markdown.md \
    docs/plans/2026-09-03-pandoc-markdown-extensions.md \
    docs/plans/2026-09-04-canonical-vnext-landing-plan.md; do
    if [ ! -f "$target_spec" ]; then
        fail "normative dialect module or plan is missing: $target_spec"
        target_specs_missing=1
    fi
done
if [ "$target_specs_missing" -eq 0 ]; then
    note "the dialect index, every dialect module, and the implementation plans are present"
fi

for plan_file in docs/plans/*.md; do
    if ! grep -Eq '^- \[[ xX]\] ' "$plan_file"; then
        fail "plan has no task-list work items: $plan_file"
    fi
    if grep -Eq '^[0-9]+\. ' "$plan_file"; then
        fail "plan uses a top-level ordered list instead of task-list work items: $plan_file"
    fi
done
note "all implementation plans use task-list work items"

# 2. Every platform consumes the shared conformance contract.
if [ ! -f specs/canonical-ast/manifest.json ]; then
    fail "root shared canonical AST manifest is missing"
fi
if ! grep -q 'specs/fixtures' packages/markdown-core-rs/tests/fixtures.rs \
    || ! grep -q 'plugins: \[.plugin(name: "GenerateCanonicalASTResources")\]' Package.swift \
    || ! grep -q 'specs/canonical-ast' packages/swift-markdown-core/Plugins/GenerateCanonicalASTResources/plugin.swift \
    || ! grep -q 'GenerateCanonicalAstFixtures' packages/kotlin-markdown-core/build.gradle.kts \
    || ! grep -q 'bundle:conformance-fixtures' packages/es-markdown-core/package.json \
    || ! grep -q 'specs/canonical-ast' packages/es-markdown-core/scripts/bundle-conformance-fixtures.mjs; then
    fail "one or more native conformance targets do not consume the shared canonical AST spec"
else
    note "the Rust fixture suite, SwiftPM plugin, Gradle task, and ES package lifecycle consume the shared spec"
fi

# 3. No runtime network dependency in build/test plumbing.
if grep -n -E 'git clone|curl|wget' package.json; then
    fail "network fetch in build/test plumbing"
else
    note "build/test plumbing has no network fetch"
fi

# 4. The Swift producer performs toolchain-backed discovery after building.
# The repository-only audit checks that both owned test targets declare tests.
if grep -R -q '@Test' packages/swift-markdown-core/Tests/MarkdownCoreTests \
    && grep -R -q '@Test' packages/swift-markdown-core/Tests/MarkdownCoreConformanceTests; then
    note "Swift correctness and conformance targets declare Swift Testing tests"
else
    fail "Swift correctness or conformance target declares no Swift Testing tests"
fi

if [ "$failures" -gt 0 ]; then
    echo "$failures test topology violation(s)" >&2
    exit 1
fi
echo "test topology audit passed"
