#!/bin/sh
set -eu

ROOT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
cd "$ROOT_DIR"

fail() {
    echo "Public surface audit failed: $1" >&2
    exit 1
}

# THE PARSER, SESSION AND SNAPSHOT C ABI IS THESE FUNCTIONS. The header every
# binding links and the Rust exports name the same set; another is an
# unreviewed surface.
abi_header=packages/markdown-core-rs/include/markdown_core_wire.h
abi_source=packages/markdown-core-rs/src/ffi.rs
declared=$(sed -n -E 's/^[a-z_0-9]+ \*?(markdown_core_[a-z_0-9]+)\(.*/\1/p' "$abi_header" | LC_ALL=C sort)
exported=$(sed -n -E 's/^pub (unsafe )?extern "C" fn (markdown_core_[a-z_0-9]+)\(.*/\2/p' "$abi_source" | LC_ALL=C sort)
expected=$(printf '%s\n' \
    markdown_core_alloc \
    markdown_core_release \
    markdown_core_session_close \
    markdown_core_session_document \
    markdown_core_session_edit \
    markdown_core_session_open \
    markdown_core_session_open_with_profile \
    markdown_core_session_revision \
    markdown_core_session_set_profile \
    markdown_core_session_snapshot \
    markdown_core_session_text \
    markdown_core_snapshot_cell_column_at \
    markdown_core_snapshot_close \
    markdown_core_snapshot_container_bounds \
    markdown_core_snapshot_document \
    markdown_core_snapshot_part_table_columns \
    markdown_core_snapshot_partner_of \
    markdown_core_snapshot_revision \
    markdown_core_snapshot_table_columns \
    markdown_core_snapshot_text \
    markdown_core_snapshot_tile_at \
    markdown_core_snapshot_tile_count \
    markdown_core_snapshot_tile_nodes \
    markdown_core_snapshot_tile_nodes_in \
    markdown_core_snapshot_tile_of \
    markdown_core_snapshot_tile_tokens \
    markdown_core_snapshot_tile_tokens_in \
    markdown_core_snapshot_unit_at \
    markdown_core_wire_free \
    markdown_core_wire_parse)
test "$declared" = "$expected" || fail "the C ABI header declares: $(echo $declared)"
test "$exported" = "$expected" || fail "the Rust parser exports: $(echo $exported)"
# THE FEATURE LISTS ARE ONE LIST. Rust, Swift, Kotlin and ES are written from
# docs/specs/features.json; a list that differs from it is stale or edited.
node scripts/tools/generate-features.mjs --check >/dev/null \
    || fail "a feature list differs from docs/specs/features.json"
if grep -n -E 'parse_options|smart_punctuation|strip_html_comments' "$abi_header" "$abi_source"; then
    fail "the C ABI publishes a parse option"
fi
if grep -R -n -E 'ParseOptions|parseOptions|smartPunctuation|stripHTMLComments' \
    packages/swift-markdown-core/Sources packages/kotlin-markdown-core/src/commonMain \
    packages/kotlin-markdown-core/src/jvmMain packages/kotlin-markdown-core/src/androidMain \
    packages/kotlin-markdown-core/src/nativePlatformMain packages/es-markdown-core/src; then
    fail "a binding still publishes a parse option"
fi
if grep -n 'parseOptions' specs/canonical-ast/manifest.json; then
    fail "the canonical manifest still names a parse option"
fi

# ONLY THE TRANSACTION DRIVER BUILDS A SNAPSHOT'S STATE. `DriverState` is
# crate-private, its fields are crate-private, and its `_sealed` field is
# private to `session/driver.rs`, so no reader or binding can assemble one.
rust_session=packages/markdown-core-rs/src/session
grep -q '^pub(crate) struct DriverState {$' "$rust_session/driver.rs" \
    || fail "DriverState is not crate-private"
grep -q '^    _sealed: (),$' "$rust_session/driver.rs" \
    || fail "DriverState has no field private to the driver"
if sed -n '/^pub(crate) struct DriverState {$/,/^}$/p' "$rust_session/driver.rs" | grep -n -E '^    pub [a-z_]+:'; then
    fail "DriverState has a public field"
fi
if grep -R -n -E 'DriverState \{' packages/markdown-core-rs/src | grep -v "^$rust_session/driver.rs:"; then
    fail "DriverState is constructed outside the transaction driver"
fi
if grep -R -n -E 'fn [a-z_]+\([^)]*\) -> (Self|DriverState)' "$rust_session/driver.rs" | grep -E 'pub fn'; then
    fail "DriverState has a public constructor"
fi

# These are API identifier checks, not prose checks.
# A held revision (`Snapshot`) and the tokens of a tile (`Token`) are the
# editor surface of docs/architecture/editor-integration.md, not the retired
# streaming API of those names.
retired_surface_terms='render|feed|stream|delta|diagnostic|concrete|Concrete|CST|ConcreteSyntax|Trivia|Recovery|Walker|WalkEvent'
# Mutation verbs end at an identifier or camel/snake-case word boundary;
# AST Markup nodes remain strictly immutable, while Edit value factories live in Session.
mutation_surface_terms='set[A-Z]|(insert|append|prepend|replace|unlink|edit)([A-Z_]|\b)'

temp_dir=$(mktemp -d)
trap 'rm -rf "$temp_dir"' EXIT

CLANG_MODULE_CACHE_PATH="$temp_dir/swift-module-cache" \
    swift package --disable-sandbox dump-package >"$temp_dir/swift-package.json"
node - "$temp_dir/swift-package.json" <<'NODE'
import fs from "node:fs";

const manifest = JSON.parse(fs.readFileSync(process.argv[2], "utf8"));
const products = manifest.products.map((product) => `${product.name}:${product.targets.join(",")}`);
if (products.join("\n") !== "MarkdownCore:MarkdownCore") {
    throw new Error(`Unexpected SwiftPM products: ${products.join(", ")}`);
}
NODE

if grep -R -n -E \
    "public (final class|class|struct|enum|protocol|typealias|func|var|let|static func).*\\b(${retired_surface_terms}|nativeHandle|pointer|memory|wasm)" \
    packages/swift-markdown-core/Sources/MarkdownCore; then
    fail "Swift exports a retired API or native implementation detail"
fi
if find packages/swift-markdown-core/Sources/MarkdownCore -type f -name '*.swift' ! -name 'Session.swift' \
    -exec grep -H -n -E "public (class|struct|enum|protocol|typealias|func|var|let|static func).*\\b(${mutation_surface_terms})" {} + | grep -q .; then
    fail "Swift exports a mutating API outside Session"
fi
grep -q '^public final class Session {' packages/swift-markdown-core/Sources/MarkdownCore/Session.swift \
    || fail "Swift does not expose the reviewed Session API"
grep -q 'public func dump(in source: String)' packages/swift-markdown-core/Sources/MarkdownCore/DocumentScope.swift \
    && grep -q 'public func dump(_ node: some Markup, in source: String)' packages/swift-markdown-core/Sources/MarkdownCore/DocumentScope.swift \
    || fail "Swift does not expose the reviewed document debug dump API"
grep -q 'public struct TableRow: Markup' packages/swift-markdown-core/Sources/MarkdownCore/Markup/Table.swift \
    && grep -q 'public struct TableCell: Markup' packages/swift-markdown-core/Sources/MarkdownCore/Markup/Table.swift \
    && grep -q 'visit(_ node: TableRow, phase: MarkupVisitPhase)' packages/swift-markdown-core/Sources/MarkdownCore/Visitor/MarkupVisitor.swift \
    && grep -q 'visit(_ node: TableCell, phase: MarkupVisitPhase)' packages/swift-markdown-core/Sources/MarkdownCore/Visitor/MarkupVisitor.swift \
    || fail "Swift table rows and cells are not first-class Markup visitor nodes"
# The kind count is the CONTRACT's, not a number written here. It was 28 in
# three places until Step 7 added a 29th kind and all three said the same wrong
# thing at once.
kind_count=$(node -e 'process.stdout.write(String(JSON.parse(require("node:fs").readFileSync("docs/specs/canonical-ast.json", "utf8")).kinds.length))')

if grep -R -n 'defaultVisit' packages/swift-markdown-core/Sources/MarkdownCore; then
    fail "Swift MarkupVisitor exposes a catch-all fallback"
fi
test "$(awk '/public protocol MarkupVisitor/{inside=1; next} inside && /^}/{exit} inside && /mutating func visit/{count++} END{print count+0}' packages/swift-markdown-core/Sources/MarkdownCore/Visitor/MarkupVisitor.swift)" -eq "$kind_count" \
    || fail "Swift MarkupVisitor is not exhaustive over all $kind_count Markup kinds"
grep -q 'public enum MarkupVisitPhase' \
    packages/swift-markdown-core/Sources/MarkdownCore/Visitor/MarkupVisitor.swift \
    && grep -q 'public func walk<V: MarkupVisitor>(with visitor: inout V)' \
        packages/swift-markdown-core/Sources/MarkdownCore/Visitor/MarkupVisitor.swift \
    || fail "Swift does not use the unified visitor for no-result walks"
if grep -R -n 'public protocol MarkupWalkingVisitor' packages/swift-markdown-core/Sources; then
    fail "Swift retains a separate walking visitor protocol"
fi

# Single-node dispatch is private to the walker; public visitors are callbacks only.
if grep -R -n -E 'public func (accept|dispatch)|associatedtype Result' packages/swift-markdown-core/Sources; then
    fail "Swift exposes independent visitor dispatch or return values"
fi
if grep -R -n -E 'fun (<Result> )?accept|interface MarkupVisitor<' packages/kotlin-markdown-core/src/commonMain; then
    fail "Kotlin exposes independent visitor dispatch or return values"
fi
if grep -R -n -E 'export function (visit|dispatch)|export type MarkupVisitor<' packages/es-markdown-core/src; then
    fail "ES exposes independent visitor dispatch or return values"
fi

grep -q 'explicitApi()' packages/kotlin-markdown-core/build.gradle.kts \
    || fail "Kotlin explicit API mode is disabled"
if grep -R -n -E \
    "public (class|data class|sealed class|enum class|object|interface|typealias|fun|val|var).*\\b(${retired_surface_terms}|nativeHandle|pointer|memory|wasm)" \
    packages/kotlin-markdown-core/src/commonMain; then
    fail "Kotlin exports a retired API or native implementation detail"
fi
if find packages/kotlin-markdown-core/src/commonMain -type f -name '*.kt' ! -name 'Session.kt' \
    -exec grep -H -n -E "public (class|data class|sealed class|enum class|object|interface|typealias|fun|val|var).*\\b(${mutation_surface_terms})" {} + | grep -q .; then
    fail "Kotlin exports a mutating API outside Session"
fi
grep -q '^public class Session' \
    packages/kotlin-markdown-core/src/commonMain/kotlin/com/nouprax/markdown/core/Session.kt \
    || fail "Kotlin does not expose the reviewed Session API"
grep -q 'public fun dump(source: String): String' \
    packages/kotlin-markdown-core/src/commonMain/kotlin/com/nouprax/markdown/core/markup/Document.kt \
    && tr -s ' \n' ' ' <packages/kotlin-markdown-core/src/commonMain/kotlin/com/nouprax/markdown/core/markup/Document.kt \
        | grep -q 'public fun dump( node: Markup, source: String, ): String' \
    || fail "Kotlin does not expose the reviewed document debug dump API"
# Overloads are identified by their concrete Markup parameter types.
node --input-type=module <<'NODE'
import assert from "node:assert/strict";
import fs from "node:fs";

const contract = JSON.parse(fs.readFileSync("docs/specs/canonical-ast.json", "utf8"));
const kinds = contract.kinds.map(({ name }) => name);
const directory = "packages/kotlin-markdown-core/src/commonMain/kotlin/com/nouprax/markdown/core/visitor";
for (const [name, types] of [["MarkupVisitor", kinds]]) {
    const source = fs.readFileSync(`${directory}/${name}.kt`, "utf8");
    const body = source.match(new RegExp(`public interface ${name}(?:<Result>)? \\{([\\s\\S]*?)^\\}`, "m"))?.[1];
    assert.ok(body, `missing Kotlin ${name} interface`);
    assert.ok(!body.includes("{"), `${name} must have no default implementations`);
    const methods = [...body.matchAll(/public fun (\w+)\(\s*(\w+): (\w+)([^)]*)\)(?:: (\w+))?/g)];
    assert.equal(methods.length, types.length, `${name} must have one overload per type`);
    assert.deepEqual(methods.map((method) => method[3]).sort(), [...types].sort(), `${name} parameter types`);
    for (const [, method, parameter, type, remaining, result] of methods) {
        assert.equal(method, "visit", `${name}.${method} must use the overloaded visit name`);
        const expected = type.replace(/^[A-Z]+(?=[A-Z][a-z]|$)|^[A-Z]/, (prefix) => prefix.toLowerCase());
        assert.equal(parameter, expected, `${name}.visit(${type}) parameter name`);
        assert.match(remaining, /^,\s*phase: MarkupVisitPhase,?\s*$/, `${name}.visit(${type}) phase`);
        assert.equal(result, "Unit", `${name}.visit(${type}) return type`);
    }
}
NODE
grep -q 'public enum class MarkupVisitPhase' \
    packages/kotlin-markdown-core/src/commonMain/kotlin/com/nouprax/markdown/core/visitor/MarkupVisitor.kt \
    && grep -q 'public fun Markup.walk(visitor: MarkupVisitor)' \
        packages/kotlin-markdown-core/src/commonMain/kotlin/com/nouprax/markdown/core/visitor/MarkupVisitor.kt \
    || fail "Kotlin does not use the unified visitor for no-result walks"
# ONE WIRE. Every Kotlin target reads a parse the same way: the Rust parser's
# MCB4 encoder writes it and the one commonMain decoder reads it
# (docs/architecture/wire-format.md). No target keeps its own encoder or walks
# a native tree itself.
kotlin_src=packages/kotlin-markdown-core/src
grep -q '^headers = markdown_core_wire.h$' "$kotlin_src/nativeInterop/cinterop/markdown_core_kotlin.def" \
    && grep -q '^package = com.nouprax.markdown.core.internal.capi$' \
        "$kotlin_src/nativeInterop/cinterop/markdown_core_kotlin.def" \
    && grep -q '^staticLibraries = libmarkdown_core.a$' \
        "$kotlin_src/nativeInterop/cinterop/markdown_core_kotlin.def" \
    && grep -q 'markdown_core_wire_parse' "$kotlin_src/nativePlatformMain/kotlin/com/nouprax/markdown/core/PlatformParser.native.kt" \
    && grep -q 'markdown_core_wire_parse' "$kotlin_src/native/markdown_core_kotlin_jni.c" \
    && test "$(grep -l 'WireDecoder.decode(' \
        "$kotlin_src/jvmMain/kotlin/com/nouprax/markdown/core/PlatformParser.jvm.kt" \
        "$kotlin_src/androidMain/kotlin/com/nouprax/markdown/core/PlatformParser.android.kt" \
        "$kotlin_src/nativePlatformMain/kotlin/com/nouprax/markdown/core/PlatformParser.native.kt" | wc -l)" -eq 3 \
    || fail "every Kotlin target must read the parser's MCB4 message through the one commonMain decoder"
if grep -R -q -E 'markdown_core_(node|document|attribute|resource|metadata)_' "$kotlin_src/nativePlatformMain" \
    || find "$kotlin_src" -type f \( -name '*payload*' -o -name 'Jni*Decoder.kt' -o -name 'JniNodeKind.kt' \) | grep -q .; then
    fail "a Kotlin target keeps its own AST encoder, decoder or native tree walk beside MCB4"
fi
if find packages/kotlin-markdown-core/src -type f -name 'NativeBridge*' | grep -q . \
    || grep -R -q -E '\bnativeParse\b|internal\.nativebridge' packages/kotlin-markdown-core/src; then
    fail "the retired cross-target NativeBridge abstraction still exists"
fi
grep -qx '_JNI_OnLoad' packages/kotlin-markdown-core/src/native/markdown_core_kotlin.exports \
    && grep -qx '    JNI_OnLoad' packages/kotlin-markdown-core/src/native/markdown_core_kotlin.def \
    && test "$(grep -cE '^        [A-Za-z0-9_]+;' packages/kotlin-markdown-core/src/native/markdown_core_kotlin.map)" -eq 1 \
    && grep -q '^        JNI_OnLoad;$' packages/kotlin-markdown-core/src/native/markdown_core_kotlin.map \
    || fail "Kotlin JNI export allowlists must contain only JNI_OnLoad"

if grep -R -E -n 'readonly children' packages/es-markdown-core/src/markup; then
    fail "ES exposes generic children"
fi
if grep -R -n -E \
    "^export (declare )?(class|interface|type|enum|function|const).*\\b(${retired_surface_terms}|nativeHandle|pointer|memory|wasm)" \
    packages/es-markdown-core/src; then
    fail "ES exports a retired API or native implementation detail"
fi
if find packages/es-markdown-core/src -type f -name '*.ts' ! -name 'session.ts' \
    -exec grep -H -n -E "^export (declare )?(class|interface|type|enum|function|const).*\\b(${mutation_surface_terms})" {} + | grep -q .; then
    fail "ES exports a mutating API outside Session"
fi
grep -q 'TableRow extends MarkupBase<"tableRow">' packages/es-markdown-core/src/markup/table.ts \
    && grep -q 'TableCell extends MarkupBase<"tableCell">' packages/es-markdown-core/src/markup/table.ts \
    || fail "ES table rows and cells are not first-class Markup nodes"
if grep -R -E -n 'defaultVisit|visit[A-Z][A-Za-z]+' packages/es-markdown-core/src; then
    fail "ES retains a catch-all or a retired visitor callback name"
fi
# Each mapping derives all required node callbacks from the already-audited Markup union.
node --input-type=module <<'NODE'
import assert from "node:assert/strict";
import fs from "node:fs";

const read = (name) => fs.readFileSync(`packages/es-markdown-core/src/${name}.ts`, "utf8");
assert.match(read("visitor/markup-visitor"), /export type MarkupVisitor = \{\s*\[Kind in Markup\["kind"\]\]: \(\s*this: void,\s*node: Extract<Markup, \{ kind: Kind \}>,\s*phase: MarkupVisitPhase\s*\) => undefined;\s*\};/);

NODE
grep -q 'export type MarkupVisitPhase = "enter" | "exit"' \
    packages/es-markdown-core/src/visitor/markup-visitor.ts \
    && grep -q 'export function walk(root: Markup, visitor: MarkupVisitor): void' \
        packages/es-markdown-core/src/visitor/markup-walker.ts \
    || fail "ES does not use the unified visitor for no-result walks"

node - packages/es-markdown-core/package.json packages/es-markdown-core/src/index.ts <<'NODE'
import fs from "node:fs";

const [, , manifestPath, runtimePath] = process.argv;
const manifest = JSON.parse(fs.readFileSync(manifestPath, "utf8"));
const rootExport = manifest.exports?.["."];
const exportKeys = Object.keys(manifest.exports ?? {}).sort();
if (exportKeys.join("\n") !== ".\n./markdown-core.wasm") {
    throw new Error(`Unexpected npm export paths: ${exportKeys.join(", ")}`);
}
if (rootExport?.types !== "./dist/index.d.ts" || rootExport?.import !== "./dist/index.js") {
    throw new Error("npm root export does not point at the reviewed ESM and declaration files");
}
const runtime = fs.readFileSync(runtimePath, "utf8");
const runtimeExports = [
    ...[...runtime.matchAll(/^export (?:class|const) ([A-Za-z0-9_]+)/gm)].map(
        (match) => match[1]
    ),
    ...[...runtime.matchAll(/^export \{ ([^}]+) \} from /gm)].flatMap((match) =>
        match[1].split(",").map((name) => name.trim())
    )
].sort();
const expectedRuntime = ["Attributes", "Document", "MarkdownCoreError", "MarkupDumper", "Profile", "Session", "Snapshot", "markupEquals", "walk"].sort();
if (runtimeExports.join("\n") !== expectedRuntime.join("\n")) {
    throw new Error(`Unexpected ES runtime exports: ${runtimeExports.join(", ")}`);
}
NODE

if grep -q '"paths"' packages/es-markdown-core/tests/types/tsconfig.json \
    || grep -R -n -E '(\.\./)+dist/index\.d\.ts' packages/es-markdown-core/tests/types; then
    fail "ES type consumer bypasses installed-package exports.types resolution"
fi

grep -q '^group = "com.nouprax"$' packages/kotlin-markdown-core/build.gradle.kts \
    || fail "Kotlin group coordinate drifted"
grep -q 'artifactId = "kotlin-markdown-core-android-runtime"' \
    packages/kotlin-markdown-core/android-runtime/build.gradle.kts \
    || fail "internal Android runtime coordinate drifted"

cmp LICENSE packages/es-markdown-core/LICENSE >/dev/null \
    || fail "npm package license attribution differs from the repository license"

echo "Public surface audit passed."
