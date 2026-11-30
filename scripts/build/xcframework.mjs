#!/usr/bin/env node
// Assembles MarkdownCoreWire.xcframework from the stripped static libraries
// of the Rust parser, byte for byte the same on every host: the universal
// (fat) archives and the Info.plist are written here rather than by lipo and
// xcodebuild, which exist only on macOS.
//
// node scripts/build/xcframework.mjs OUTPUT HEADERS LIBRARIES
// LIBRARIES holds one static library per triple, LIBRARIES/<triple>.a.
import fs from "node:fs";
import path from "node:path";

const [output, headers, libraries] = process.argv.slice(2);
if (!output || !headers || !libraries) {
    console.error("usage: xcframework.mjs OUTPUT HEADERS LIBRARIES");
    process.exit(2);
}

// Mach-O CPU types and subtypes (<mach/machine.h>).
const ARM64 = { name: "arm64", type: 0x0100000c, subtype: 0 };
const X86_64 = { name: "x86_64", type: 0x01000007, subtype: 3 };
// Each slice starts on a 16 KiB boundary, the largest page size.
const SHIFT = 14;

// The slices of each library of the framework.
const slices = [
    { id: "ios-arm64", platform: "ios", parts: [["aarch64-apple-ios", ARM64]] },
    {
        id: "ios-arm64_x86_64-simulator",
        platform: "ios",
        variant: "simulator",
        parts: [
            ["aarch64-apple-ios-sim", ARM64],
            ["x86_64-apple-ios", X86_64]
        ]
    },
    {
        id: "macos-arm64_x86_64",
        platform: "macos",
        parts: [
            ["aarch64-apple-darwin", ARM64],
            ["x86_64-apple-darwin", X86_64]
        ]
    }
];

/** A universal archive of one library per architecture (`<mach-o/fat.h>`). */
function fat(parts) {
    const bodies = parts.map(([triple]) => fs.readFileSync(path.join(libraries, `${triple}.a`)));
    if (bodies.length === 1) return bodies[0];
    const header = Buffer.alloc(8 + 20 * bodies.length);
    header.writeUInt32BE(0xcafebabe, 0);
    header.writeUInt32BE(bodies.length, 4);
    const chunks = [header];
    let offset = header.length;
    bodies.forEach((body, index) => {
        const start = Math.ceil(offset / 2 ** SHIFT) * 2 ** SHIFT;
        chunks.push(Buffer.alloc(start - offset), body);
        const cpu = parts[index][1];
        const at = 8 + 20 * index;
        header.writeUInt32BE(cpu.type, at);
        header.writeUInt32BE(cpu.subtype, at + 4);
        header.writeUInt32BE(start, at + 8);
        header.writeUInt32BE(body.length, at + 12);
        header.writeUInt32BE(SHIFT, at + 16);
        offset = start + body.length;
    });
    return Buffer.concat(chunks);
}

function plist() {
    const entries = slices.map((slice) =>
        [
            "\t\t<dict>",
            "\t\t\t<key>BinaryPath</key>",
            "\t\t\t<string>libmarkdown_core.a</string>",
            "\t\t\t<key>HeadersPath</key>",
            "\t\t\t<string>Headers</string>",
            "\t\t\t<key>LibraryIdentifier</key>",
            `\t\t\t<string>${slice.id}</string>`,
            "\t\t\t<key>LibraryPath</key>",
            "\t\t\t<string>libmarkdown_core.a</string>",
            "\t\t\t<key>SupportedArchitectures</key>",
            "\t\t\t<array>",
            ...slice.parts.map(([, cpu]) => `\t\t\t\t<string>${cpu.name}</string>`),
            "\t\t\t</array>",
            "\t\t\t<key>SupportedPlatform</key>",
            `\t\t\t<string>${slice.platform}</string>`,
            ...(slice.variant
                ? ["\t\t\t<key>SupportedPlatformVariant</key>", `\t\t\t<string>${slice.variant}</string>`]
                : []),
            "\t\t</dict>"
        ].join("\n")
    );
    return [
        '<?xml version="1.0" encoding="UTF-8"?>',
        '<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">',
        '<plist version="1.0">',
        "<dict>",
        "\t<key>AvailableLibraries</key>",
        "\t<array>",
        ...entries,
        "\t</array>",
        "\t<key>CFBundlePackageType</key>",
        "\t<string>XFWK</string>",
        "\t<key>XCFrameworkFormatVersion</key>",
        "\t<string>1.0</string>",
        "</dict>",
        "</plist>",
        ""
    ].join("\n");
}

fs.rmSync(output, { recursive: true, force: true });
for (const slice of slices) {
    const folder = path.join(output, slice.id);
    fs.mkdirSync(path.join(folder, "Headers"), { recursive: true });
    fs.writeFileSync(path.join(folder, "libmarkdown_core.a"), fat(slice.parts));
    for (const name of fs.readdirSync(headers).sort()) {
        fs.copyFileSync(path.join(headers, name), path.join(folder, "Headers", name));
    }
}
fs.writeFileSync(path.join(output, "Info.plist"), plist());
