// swift-tools-version: 6.3
import PackageDescription

let package = Package(
    name: "swift-markdown-core",
    platforms: [
        .iOS(.v26),
        .macOS(.v26),
    ],
    products: [.library(name: "MarkdownCore", targets: ["MarkdownCore"])],
    targets: [
        // The Rust parser behind its C ABI: the tracked build of
        // scripts/build/create-swift-parser.sh, which CI checks is the build
        // of the Rust sources at every commit.
        .binaryTarget(
            name: "MarkdownCoreWire",
            path: "packages/swift-markdown-core/MarkdownCoreWire.xcframework"
        ),
        .target(
            name: "MarkdownCore",
            dependencies: ["MarkdownCoreWire"],
            path: "packages/swift-markdown-core/Sources/MarkdownCore"
        ),
        .testTarget(
            name: "MarkdownCoreTests",
            dependencies: ["MarkdownCore"],
            path: "packages/swift-markdown-core/Tests/MarkdownCoreTests"
        ),
        .testTarget(
            name: "MarkdownCoreConformanceTests",
            dependencies: ["MarkdownCore"],
            path: "packages/swift-markdown-core/Tests/MarkdownCoreConformanceTests",
            plugins: [.plugin(name: "GenerateCanonicalASTResources")]
        ),
        .executableTarget(
            name: "CanonicalASTResourceGenerator",
            path: "packages/swift-markdown-core/Tools/CanonicalASTResourceGenerator"
        ),
        .plugin(
            name: "GenerateCanonicalASTResources",
            capability: .buildTool(),
            dependencies: ["CanonicalASTResourceGenerator"],
            path: "packages/swift-markdown-core/Plugins/GenerateCanonicalASTResources"
        ),
    ]
)
