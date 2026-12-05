#!/bin/sh
set -eu

temp_dir=$(mktemp -d)
trap 'rm -rf "$temp_dir"' EXIT
export npm_config_cache="${npm_config_cache:-$temp_dir/npm-cache}"
release_version=$(tr -d '\r\n' <VERSION)

legacy_ms_pattern='MS_''COPILOT|MS_''FORMULA|ms_''copilot|ms-''copilot|ms-''formula'
if grep -R -I -n -E "$legacy_ms_pattern" \
    packages/markdown-core-rs/src packages/swift-markdown-core \
    packages/kotlin-markdown-core packages/es-markdown-core scripts; then
    echo "MS-specific surface remains in repository source" >&2
    exit 1
fi

retired_parser_api_pattern='markdown_core_parser_(new|new_with_mem|feed|feed_reentrant|finish|free|retain_concrete)|markdown_core_parse_file|markdown_core_document_(source|line_count|line_start|diagnostic_(count|at))|markdown_core_concrete|markdown_core_diagnostic_code_name'
if grep -R -I -n -E "$retired_parser_api_pattern" \
    packages/markdown-core-rs/src packages/markdown-core-rs/include packages/swift-markdown-core/Sources \
    packages/kotlin-markdown-core/src/commonMain packages/es-markdown-core/src; then
    echo "Retired parser, feed, or diagnostic API remains in active source" >&2
    exit 1
fi

cmp LICENSE packages/es-markdown-core/LICENSE
# A session's snapshots and their tokens are the editor surface
# (docs/architecture/editor-integration.md §6), so those two words are not
# retired ones.
node packages/es-markdown-core/scripts/build.mjs >/dev/null
find packages/es-markdown-core/dist -type f -name '*.d.ts' \
    ! -path '*/runtime/*' ! -path '*/wire/*' -exec grep -H -n -E \
    '\b(render|feed|stream|delta|diagnostic|CST|Concrete|ConcreteSyntax|Trivia|Recovery|set[A-Z]|insert|append|prepend|replace|unlink|nativeHandle|pointer|memory|wasm)\b' \
    {} + | grep -v -E '/session\.d\.ts:[0-9]+:[[:space:]]*append\(' >"$temp_dir/es-retired-declarations.txt" || true
if [ -s "$temp_dir/es-retired-declarations.txt" ]; then
    cat "$temp_dir/es-retired-declarations.txt"
    echo "ES declaration package exposes a retired or mutable API" >&2
    exit 1
fi
npm pack ./packages/es-markdown-core --dry-run --json >"$temp_dir/npm-pack.json"
node - "$temp_dir/npm-pack.json" <<'NODE'
import fs from "node:fs";

const report = JSON.parse(fs.readFileSync(process.argv[2], "utf8"));
const files = report.flatMap((entry) => entry.files.map((file) => file.path));
const unexpected = files.filter(
    (file) =>
        !["LICENSE", "README.md", "package.json", "dist/markdown-core.wasm"].includes(file) &&
        !/^dist\/.+\.(?:js|d\.ts)$/.test(file)
);
for (const required of [
    "LICENSE",
    "README.md",
    "package.json",
    "dist/index.js",
    "dist/index.d.ts",
    "dist/markdown-core.wasm"
]) {
    if (!files.includes(required)) {
        throw new Error(`npm package is missing ${required}`);
    }
}
if (unexpected.length > 0) {
    throw new Error(`Unexpected npm package files: ${unexpected.join(", ")}`);
}
const manifest = JSON.parse(fs.readFileSync("packages/es-markdown-core/package.json", "utf8"));
if (manifest.private !== false) {
    throw new Error("ES package must be publishable");
}
NODE

CLANG_MODULE_CACHE_PATH="$temp_dir/swift-module-cache" \
    swift package --disable-sandbox dump-package >"$temp_dir/swift-package.json"
node - "$temp_dir/swift-package.json" <<'NODE'
import fs from "node:fs";

const manifest = JSON.parse(fs.readFileSync(process.argv[2], "utf8"));
if (manifest.name !== "swift-markdown-core") {
    throw new Error(`Unexpected SwiftPM package name: ${manifest.name}`);
}
const product = manifest.products.find((candidate) => candidate.name === "MarkdownCore");
if (!product) {
    throw new Error("SwiftPM MarkdownCore product is missing");
}
const target = manifest.targets.find((candidate) => candidate.name === "MarkdownCore");
if (!target || target.path !== "packages/swift-markdown-core/Sources/MarkdownCore") {
    throw new Error("SwiftPM MarkdownCore target path changed unexpectedly");
}
if (target.resources.length !== 0) {
    throw new Error("SwiftPM public product must not package canonical AST spec data");
}
const wireTarget = manifest.targets.find((candidate) => candidate.name === "MarkdownCoreWire");
if (!wireTarget || wireTarget.type !== "binary") {
    throw new Error("SwiftPM MarkdownCoreWire must be the Rust parser's binary target");
}
const conformanceTarget = manifest.targets.find(
    (candidate) => candidate.name === "MarkdownCoreConformanceTests"
);
if (
    !conformanceTarget ||
    conformanceTarget.resources.length !== 0 ||
    conformanceTarget.pluginUsages?.length !== 1 ||
    conformanceTarget.pluginUsages[0].plugin?.[0] !== "GenerateCanonicalASTResources"
) {
    throw new Error("Swift conformance test bundle must derive resources through its build-tool plugin");
}
const generatorTarget = manifest.targets.find(
    (candidate) => candidate.name === "CanonicalASTResourceGenerator"
);
if (
    !generatorTarget ||
    generatorTarget.type !== "executable" ||
    generatorTarget.path !== "packages/swift-markdown-core/Tools/CanonicalASTResourceGenerator"
) {
    throw new Error("Swift canonical AST resource generator target is missing or misplaced");
}
const pluginTarget = manifest.targets.find(
    (candidate) => candidate.name === "GenerateCanonicalASTResources"
);
if (
    !pluginTarget ||
    pluginTarget.type !== "plugin" ||
    !("buildTool" in pluginTarget.pluginCapability) ||
    pluginTarget.path !== "packages/swift-markdown-core/Plugins/GenerateCanonicalASTResources"
) {
    throw new Error("Swift canonical AST build-tool plugin target is missing or invalid");
}
NODE

nm_tool=$(command -v llvm-nm || true)
if [ -z "$nm_tool" ] && command -v xcrun >/dev/null 2>&1; then
    nm_tool=$(xcrun -f llvm-nm 2>/dev/null || true)
fi
if [ -z "$nm_tool" ]; then
    nm_tool=$(command -v nm || true)
fi
if [ -z "$nm_tool" ]; then
    echo "No nm implementation is available for the JNI export audit" >&2
    exit 1
fi
scripts/tools/run-gradle.sh \
    :packages:kotlin-markdown-core:verifyKotlinJniPackaging \
    :packages:kotlin-markdown-core:jvmSourcesJar >/dev/null
kotlin_jni_library=$(find packages/kotlin-markdown-core/build/generated/jvmResources -type f \
    \( -name 'libmarkdown_core_kotlin.dylib' -o -name 'libmarkdown_core_kotlin.so' \) | head -n 1)
if [ -z "$kotlin_jni_library" ]; then
    echo "Kotlin desktop JNI library is missing" >&2
    exit 1
fi
case "$kotlin_jni_library" in
    *.dylib)
        "$nm_tool" -gU "$kotlin_jni_library" | awk '{ print $NF }' | sed 's/^_//' ;;
    *)
        "$nm_tool" -D --defined-only "$kotlin_jni_library" | awk '{ print $NF }' | sed 's/@.*//' ;;
esac | sort -u >"$temp_dir/kotlin-jni-actual-exports.txt"
printf 'JNI_OnLoad\n' >"$temp_dir/kotlin-jni-expected-exports.txt"
if ! cmp "$temp_dir/kotlin-jni-expected-exports.txt" "$temp_dir/kotlin-jni-actual-exports.txt"; then
    echo "Kotlin JNI library must export only JNI_OnLoad" >&2
    diff -u "$temp_dir/kotlin-jni-expected-exports.txt" "$temp_dir/kotlin-jni-actual-exports.txt" >&2 || true
    exit 1
fi
kotlin_jvm_jar="packages/kotlin-markdown-core/build/libs/kotlin-markdown-core-jvm-$release_version.jar"
kotlin_jvm_sources="packages/kotlin-markdown-core/build/libs/kotlin-markdown-core-jvm-$release_version-sources.jar"
if [ ! -f "$kotlin_jvm_jar" ]; then
    echo "Kotlin JVM publication JAR is missing" >&2
    exit 1
fi
if unzip -Z1 "$kotlin_jvm_jar" | grep -E '(^|/)(canonical-ast|manifest\.json)|\.ast$'; then
    echo "Kotlin JVM publication contains shared conformance spec data" >&2
    exit 1
fi
if unzip -Z1 "$kotlin_jvm_jar" | grep -E '(^|/)(NativeBridge[^/]*|JvmNative|Walker|Visitor|VisitorKt|WalkingVisitor|WalkingVisitorKt)(\$[^/]*)?\.class$'; then
    echo "Kotlin JVM publication contains a retired bridge or legacy walker class" >&2
    exit 1
fi
for required_class in MarkupVisitPhase MarkupVisitor MarkupVisitorKt MarkupWalker; do
    if ! unzip -Z1 "$kotlin_jvm_jar" \
        | grep -qx "com/nouprax/markdown/core/$required_class.class"; then
        echo "Kotlin JVM publication is missing $required_class" >&2
        exit 1
    fi
done
if [ ! -f "$kotlin_jvm_sources" ]; then
    echo "Kotlin JVM source publication JAR is missing" >&2
    exit 1
fi
if unzip -Z1 "$kotlin_jvm_sources" | grep -E '(^|/)(NativeBridge[^/]*|Walker|Visitor|WalkingVisitor|WireKind|WireMarkupDecoder|Jni[A-Za-z]*Decoder|JniNodeKind)[^/]*\.kt$|^commonMain/.*/walker/|(^|/)native-bridge(/|$)'; then
    echo "Kotlin JVM source publication contains a retired bridge, legacy walker, or JNI-only wire source" >&2
    exit 1
fi
for required_source in \
    commonMain/com/nouprax/markdown/core/common/Constraints.kt \
    commonMain/com/nouprax/markdown/core/markup/Markup.kt \
    commonMain/com/nouprax/markdown/core/visitor/MarkupVisitor.kt \
    commonMain/com/nouprax/markdown/core/visitor/MarkupWalker.kt \
    commonMain/com/nouprax/markdown/core/wire/WireDecoder.kt \
    commonMain/com/nouprax/markdown/core/markup/NodeKind.kt \
    jvmMain/com/nouprax/markdown/core/PlatformParser.jvm.kt; do
    if ! unzip -Z1 "$kotlin_jvm_sources" | grep -qx "$required_source"; then
        echo "Kotlin JVM source publication is missing $required_source" >&2
        exit 1
    fi
done
kotlin_aar="packages/kotlin-markdown-core/android-runtime/build/outputs/aar/android-runtime-release.aar"
unzip -Z1 "$kotlin_aar" | while IFS= read -r artifact; do
    case "$artifact" in
        */ | \
        AndroidManifest.xml | \
        R.txt | \
        classes.jar | \
        META-INF/com/android/build/gradle/aar-metadata.properties | \
        jni/arm64-v8a/libmarkdown_core_kotlin.so | \
        jni/armeabi-v7a/libmarkdown_core_kotlin.so | \
        jni/x86/libmarkdown_core_kotlin.so | \
        jni/x86_64/libmarkdown_core_kotlin.so)
            ;;
        *)
            echo "Unexpected Kotlin Android runtime AAR entry: $artifact" >&2
            exit 1
            ;;
    esac
done

echo "Package content audits passed."
