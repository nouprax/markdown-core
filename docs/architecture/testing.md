# Testing architecture

[Documentation](../specs/README.md) · [Syntax conformance](syntax-conformance.md)

The repository separates platform correctness tests and public-contract
conformance. Each platform's native
runner owns its suite graph, discovery, filters, timeouts, and expectations.
Root package scripts route to those runners without defining another test graph.

## Run tests

Install the [pinned toolchain](../toolchains.md) and dependencies,
then select a platform available on the current host:

| Platform | Correctness | Conformance |
| --- | --- | --- |
| Rust parser | `pnpm test:rust` | Shared fixtures in the same `cargo test` run |
| Swift macOS | `pnpm test:swift-macos` | `pnpm conformance:swift-macos` |
| Swift iOS Simulator | `pnpm test:swift-ios-simulator` | `pnpm conformance:swift-ios-simulator` |
| Kotlin JVM | `pnpm test:kotlin-jvm` | `pnpm conformance:kotlin-jvm` |
| Kotlin Android host | `pnpm test:kotlin-android-host` | `pnpm conformance:kotlin-android-host` |
| Kotlin Android emulator | `pnpm test:kotlin-android-emulator` | `pnpm conformance:kotlin-android-emulator` |
| Kotlin macOS arm64 | `pnpm test:kotlin-macos-arm64` | `pnpm conformance:kotlin-macos-arm64` |
| Kotlin Linux x64 | `pnpm test:kotlin-linux-x64` | `pnpm conformance:kotlin-linux-x64` |
| ECMAScript Node | `pnpm test:es-node` | `pnpm conformance:es-node` |
| ECMAScript browser | `pnpm test:es-browser` | Shared ES contract checked by the Node conformance target |

Each target runs its complete declared family; it must not silently become a
build-only or empty task. Missing required tools and unsupported hosts fail
explicitly. There is no cross-host aggregate and no public stress task.
`pnpm verify` collects repository checks, not platform correctness runs.

## Native runner ownership

| Platform | Owner | Discovery and focused runs |
| --- | --- | --- |
| Rust | Cargo test targets in `packages/markdown-core-rs/tests` | `cargo test -- --list`; `cargo test --test fixtures` |
| Swift | SwiftPM correctness and conformance test targets; xcodebuild on iOS | `swift test list`; `swift test --filter`; xcodebuild `-only-testing` |
| Kotlin | Gradle/KMP named platform tasks; instrumentation class selection on Android | `scripts/tools/run-gradle.sh :packages:kotlin-markdown-core:tasks --group verification`; native `--tests` or runner arguments |
| ECMAScript | Package-native Node/browser correctness runner and separate conformance runner | `node packages/es-markdown-core/scripts/run-tests.mjs --list`; `--target` and `--suite`; Node `--test-name-pattern` |

Root `pnpm` tasks map task families to execution platforms in one step. Do not
add suite-specific aliases, `:full` variants, a second case registry, or a general
family router. Diagnostic sharding uses the native filters.

## Correctness and conformance

Correctness verifies behavior, failure boundaries, ownership, Unicode,
robustness, consumers, packaging, and adversarial inputs. Shared concepts keep
consistent suite names across platforms: `api`, `ast`, `consumer`, `errors`,
`ownership`, `unicode`, `robustness`, `pathological`, and `packaging`, with
platform-specific categories where needed.

Swift's `MarkdownCoreConformanceTests` target is separate from
`MarkdownCoreTests`. Kotlin's named conformance tasks select `AstTest`
independently of correctness. ES has a separate `run-conformance.mjs` entry.
Conformance checks field shapes, nullability, scopes, binding mappings, and
reviewed canonical dumps. It is required even when correctness passes.

Each binding tests its public API and native ownership boundary. JVM/Android
JNI decoder tests stay in the applicable source sets; they do not become
Kotlin/Native payload tests. ES type and runtime consumers install the actual
`npm pack` tarball and resolve declarations through package exports. Browser
checks use real headless Chrome/Chromium over HTTP ESM/Wasm loading, rather than
substituting a Node run. The Swift consumer package exercises its actual public
integration path.

The parser and every binding correctness suite parse and inspects a 10,000-level list
nest to protect stack-safe parser finalization, transport, and materialization.
Stress is an input shape, not a separate task family. Tests assert semantics,
lifecycle, and bounded resource behavior; timings do not substitute for those
assertions. See [syntax conformance](syntax-conformance.md) for fixture and
size-doubling rules.

## Shared fixture ownership

The [canonical manifest](../../specs/canonical-ast/manifest.json) is the only
cross-platform case list. Each native conformance runner parses its inputs
through the public API and dumps the resulting typed AST independently.
Bindings never call another dumper, read another binding's output, or construct
production AST values from dump text. Walking visitors are checked separately.

Swift generates test resources in its plugin work directory. Kotlin generates
build-only data with a cacheable Gradle task. ES generates package-local build
output through its conformance lifecycle. Tests consume these artifacts without
depending on repository working directories, runtime network access, external
symlinks, or tracked platform fixture copies.

All other correctness fixtures, consumers, compile contracts, and packaging
checks belong to their owning package. There is no root `tests/` harness or
cross-language test bridge. The [syntax conformance guide](syntax-conformance.md)
distinguishes package goldens from external oracle inputs and policies.

## Platform and IDE execution

Cargo owns the parser's builds and tests. SwiftPM links the parser as the
`MarkdownCoreWire` binary target, the tracked
`packages/swift-markdown-core/MarkdownCoreWire.xcframework`, so a SwiftPM
consumer of the Git repository resolves it with no Rust toolchain. Its build is
reproducible: `scripts/build/create-swift-parser.sh` cross-compiles the Apple
targets with the pinned toolchain from any host, and the
`Build - Rust / Swift Parser` job runs it with `--check`, which fails unless the
tracked framework is byte for byte the build of the commit's Rust sources. A
change to the parser therefore commits the rebuilt framework with it (`pnpm build:swift-parser`). SwiftPM indexes only the
binding's sources. Gradle imports actual
Kotlin/KMP and Android runtime modules.

Kotlin/Native IDE import can generate cinterop declarations from the wire header
without building the parser. Actual product/test KLIB tasks build and embed its
static library. The developer-only `allKotlinTests` Gradle task runs applicable
host tasks and managed-device tests, but does not replace platform-specific
CI gates or duplicate native suite discovery. Personal IDE state is not required.

Android instrumentation uses Gradle Managed Devices for fixed Pixel 10 Pro XL
API 36 Google APIs images with 4 KB and 16 KB page sizes. Correctness and
conformance use mutually exclusive native selection and run the two devices
sequentially through separate Gradle invocations. Gradle owns provisioning,
startup, snapshots, and shutdown; existing developer AVDs are not selected.
Gradle Managed Devices do not support API 26 or lower, so the minSdk floor
(API 24, `android-min-sdk` in the version catalog) runs only in CI, through
`scripts/shared/run-kotlin-android-test-artifact.sh` with its API argument; the
toolchain audit requires a CI leg at that level.

Reusable managed-device caches remain after tests. Use
`pnpm clean:kotlin-android-emulator` explicitly to delegate cleanup to
`cleanManagedDevices`; tests do not automatically delete caches or SDK images.
Local and CI entries are the same and require a supported SDK and hardware
virtualization.

Kotlin Linux x64 acceptance runs on the supported Linux CI host. A macOS
container or translated local run is not replacement evidence. macOS arm64 and
Linux x64 native jobs together cover the published native runtimes.

## Deterministic failures

Tests must not silently skip. Swift time limits belong to Swift Testing traits;
other timeouts belong to their native runner declarations.

Golden comparisons are exact UTF-8 bytes with localizable diffs. Text artifacts
use LF and one final newline. Diagnostics exclude unstable pointers, timestamps,
locale effects, and wall-clock measurements. Temporary files stay in build
output, and runners clean up their processes. Allocation-failure tests verify
that failed parses publish no partial document.

Build-once/run-elsewhere CI artifacts come from clean staging/build trees, so
deleted targets cannot leak stale executables into an archive. Swift uses
`build/ci-swift-tests` and Kotlin cleans its test-artifact staging.

## CI and repository audits

Pull requests and merge-group snapshots must produce the fail-closed
`Required gates`, `CodeQL gate`, and `Release Dry Run - Ready` contexts.
Release readiness includes coordinated versions and all Swift, npm, and
cross-host Maven artifact producers. When full validation is required, a
failed, cancelled, skipped, or missing producer blocks readiness; a manual
dry run has a different context.

Every CI, CodeQL, and release dry-run run first uses the
shared `changes.yml` preflight.
Repository integrity, documentation contracts, test
topology, and documented release coordinates are checked even for
documentation-only changes. Required workflows and their final gates always
run. The gates share `scripts/shared/ci-gate.mjs`: a successful preflight with an
explicit `false` accepts successful or skipped dependencies and reports success.
An explicit `true` requires every dependency to succeed. Failed or cancelled
dependencies, failed preflight, and missing or invalid decisions always fail;
an unexpected skip is never treated as successful full validation.

`scripts/shared/ci-changes.mjs` identifies prose through a conservative path allowlist.
Markdown fixtures, machine-readable specifications, source, build configuration,
lockfiles, and workflows remain execution inputs. The fingerprint covers Git
paths, modes, and blob identities; executable Markdown, symlinks, and submodules
also remain inputs. Renaming source into a documentation path changes the
fingerprint because the original source disappears.

A PR or merge-group snapshot containing only documentation relative to its
integration base skips the build, test, security scan, and release artifact jobs. A documentation follow-up on a PR containing code may instead
reuse validation from the immediately preceding push, provided the latest CI,
CodeQL, and Release Dry Run runs all completed successfully with identical
execution inputs and the same tested merge base. Main-branch pushes apply the
same rule to CI and CodeQL. Older successes cannot bypass a newer failure or
unfinished run. Code-changing merge groups always run fully.

Each preflight records its actual inputs and execution decision in a small
version-2 `ci-inputs` artifact retained for 30 days. Reused validation records
each required workflow's original full-validation run and attempt. Successive
documentation pushes carry these direct references forward, keeping provenance
bounded without walking a chain of skipped runs. A wholly documentation-only
snapshot has no validation source. Missing or invalid provenance, including
older schema versions, requires full validation before reuse.

PR bases come from the tested merge's parents, because historical
run API responses can contain updated PR metadata. Evidence is accepted only
from a successful run for the same repository, event, ref, and PR. Re-running a
workflow replaces its record; failed-job retries can retain the original record
for that fixed snapshot. Missing, expired, incomplete, or unreadable evidence
falls back to full validation. Manual, scheduled, and formal release runs always
execute fully.

`pnpm audit:tests` checks contracts without compiling. Audits must not rebuild
a platform just to inspect its topology.

CI policy audits enforce required execution and release/test artifact
boundaries. Source layout, router implementation text,
managed-device orchestration details, and Action major versions are not CI
contracts to enforce through static string matching. Contract projections,
source manifests, public surfaces, and package contents are checked separately.
