// swift-tools-version: 6.3
import PackageDescription

// THE RELEASE MANIFEST: the same two product targets the root `Package.swift`
// declares, and NOTHING ELSE. `scripts/release/check-swift-source-archive.sh` copies
// this file in as the archive's `Package.swift`, and
// `scripts/audit/check-ci-policy.sh` refuses it if it names a test target, the
// benchmarks, the conformance suite, a plugin or a tool -- so the product
// build cannot reach any of them even by accident.
//
// It is a SECOND FILE rather than a conditional in the root manifest because
// SwiftPM evaluates a manifest with no arguments of its own: there is nowhere
// to put "and not the tests" that a `swift build` of the archive would see.
//
// The paths are the archive's layout: `Sources/MarkdownCore` where this
// repository keeps it, and the parser's XCFramework at the archive's root
// rather than under `build`, which the archive must not hold.
let package = Package(
    name: "swift-markdown-core",
    platforms: [
        .iOS(.v26),
        .macOS(.v26),
    ],
    products: [.library(name: "MarkdownCore", targets: ["MarkdownCore"])],
    targets: [
        // The Rust parser behind its C ABI: the tracked
        // packages/swift-markdown-core/MarkdownCoreWire.xcframework, copied
        // into the archive.
        .binaryTarget(name: "MarkdownCoreWire", path: "MarkdownCoreWire.xcframework"),
        .target(
            name: "MarkdownCore",
            dependencies: ["MarkdownCoreWire"],
            path: "packages/swift-markdown-core/Sources/MarkdownCore"
        ),
    ]
)
