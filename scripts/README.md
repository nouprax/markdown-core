# Repository scripts

Scripts are grouped by responsibility. Public `pnpm` commands remain the stable
entry points; CI and Gradle invoke the same implementations directly.

| Directory | Responsibility |
| --- | --- |
| `audit/` | Repository, source, ownership, packaging and pipeline policy checks. |
| `build/` | Produce immutable product/test artifacts and check deployment builds. |
| `conformance/` | Canonical contracts, consumer compatibility and build-model contracts. |
| `correctness/` | Parser complexity checks. |
| `release/` | Validate, stage, sign and publish release artifacts. |
| `shared/` | Modules and artifact runners used by multiple responsibilities. |
| `tools/` | Toolchain setup, generators, formatting and linting. |

Executable names use an action followed by its object in lowercase kebab-case:
`audit/check-ci-policy.sh`, `build/create-swift-parser.sh`,
`correctness/check-rust-linear.mjs`. A directory's sole main operation can
use a short action name, such as `release/dry-run.sh`. Reusable modules use
object names: `shared/fixture-corpus.mjs`. Directory responsibilities are not
repeated as `audit-` or `build-` filename prefixes.

Tests live in the owning directory's `tests/` folder and use the corresponding
module or entry-point basename plus `.test.mjs`. Shared helpers move to `shared/`
only when callers cross responsibility boundaries. Java support classes retain
Java's required class/file naming convention.

The artifact test runners in `shared/` accept correctness or conformance suite
selection; both pipelines use that one execution mechanism. Historical script
paths have no forwarding wrappers; update callers when relocating an
implementation.
