import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const repositoryRoot = fileURLToPath(new URL("../../..", import.meta.url));
const systemPath = "/usr/bin:/bin";

function withTempDir(callback) {
    const directory = fs.mkdtempSync(path.join(os.tmpdir(), "markdown-core-android-sdk-"));
    try {
        return callback(directory);
    } finally {
        fs.rmSync(directory, { recursive: true, force: true });
    }
}

function writeExecutable(target, content = "#!/bin/sh\nexit 0\n") {
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, content, { mode: 0o755 });
    return target;
}

function installCmdlinePackage(sdkRoot, slot, revision, tools = ["sdkmanager", "avdmanager"]) {
    const packageDir = slot === "" ? path.join(sdkRoot, "cmdline-tools") : path.join(sdkRoot, "cmdline-tools", slot);
    fs.mkdirSync(packageDir, { recursive: true });
    if (revision !== null) {
        fs.writeFileSync(
            path.join(packageDir, "source.properties"),
            `Pkg.Desc=Android SDK Command-line Tools\r\nPkg.Revision=${revision}\r\n`
        );
    }
    for (const tool of tools) {
        writeExecutable(path.join(packageDir, "bin", tool));
    }
    return packageDir;
}

function queryAndroidSdk(args, env = { PATH: systemPath }) {
    return spawnSync("./scripts/shared/android-sdk.sh", args, {
        cwd: repositoryRoot,
        encoding: "utf8",
        env
    });
}

function createStagedAndroidArtifact(directory, sourceSha) {
    const artifactDir = path.join(directory, "artifact");
    fs.mkdirSync(artifactDir, { recursive: true });
    const apkName = "kotlin-markdown-core-androidTest.apk";
    const apkBytes = "fake-apk-payload\n";
    const manifestBytes = [
        "schema=1",
        "kind=android-instrumentation-apk",
        `source_sha=${sourceSha}`,
        "abi=x86_64",
        `apk=${apkName}`,
        "package=com.nouprax.markdown.core.test",
        "runner=androidx.test.runner.AndroidJUnitRunner",
        ""
    ].join("\n");
    fs.writeFileSync(path.join(artifactDir, apkName), apkBytes);
    fs.writeFileSync(path.join(artifactDir, "manifest.txt"), manifestBytes);
    const sha256 = (text) => crypto.createHash("sha256").update(text).digest("hex");
    fs.writeFileSync(
        path.join(artifactDir, "SHA256SUMS"),
        `${sha256(apkBytes)}  ${apkName}\n${sha256(manifestBytes)}  manifest.txt\n`
    );
    return artifactDir;
}

function createStubbedAndroidSdk(directory) {
    const sdkRoot = path.join(directory, "android sdk");
    const hostBin = path.join(directory, "host-bin");
    const logFile = path.join(directory, "invocations.log");

    // Stock macOS does not ship GNU coreutils `timeout`; provide a hermetic
    // test-local shim so `run-kotlin-android-test-artifact.sh` runs identically
    // on macOS and Linux without inheriting ambient host PATH entries.
    writeExecutable(path.join(hostBin, "timeout"), '#!/bin/sh\nshift\nexec "$@"\n');

    // Preinstalled stale `latest` (12.0) that fails closed if selected over `22.0`.
    const staleDir = installCmdlinePackage(sdkRoot, "latest", "12.0", []);
    writeExecutable(
        path.join(staleDir, "bin/avdmanager"),
        '#!/bin/sh\necho "stale cmdline-tools/latest selected" >&2\nexit 99\n'
    );

    // Side-by-side newer revision installed by `android-actions/setup-android`.
    const modernDir = installCmdlinePackage(sdkRoot, "22.0", "22.0", []);
    writeExecutable(
        path.join(modernDir, "bin/avdmanager"),
        `#!/usr/bin/env bash
set -euo pipefail
printf 'avdmanager %s\\n' "$*" >>"$STUB_LOG"
name=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        --name)
            name=$2
            shift 2
            ;;
        --path)
            mkdir -p "$2"
            shift 2
            ;;
        *)
            shift
            ;;
    esac
done
printf '%s\\n' "$name" >"$ANDROID_AVD_HOME/created-avd.txt"
`
    );

    writeExecutable(
        path.join(sdkRoot, "emulator/emulator"),
        `#!/usr/bin/env bash
set -euo pipefail
if [ "\${1:-}" = "-list-avds" ]; then
    if [ -f "$ANDROID_AVD_HOME/created-avd.txt" ]; then
        cat "$ANDROID_AVD_HOME/created-avd.txt"
    fi
    exit 0
fi
printf 'emulator %s\\n' "$*" >>"$STUB_LOG"
trap 'exit 0' TERM INT
while :; do
    sleep 1
done
`
    );

    writeExecutable(
        path.join(sdkRoot, "platform-tools/adb"),
        `#!/usr/bin/env bash
set -euo pipefail
printf 'adb %s\\n' "$*" >>"$STUB_LOG"
if [ "\${1:-}" = "-s" ]; then
    shift 2
fi
case "\${1:-}" in
    get-state)
        printf 'device\\n'
        ;;
    shell)
        shift
        case "\${1:-}" in
            getprop)
                if [ "\${2:-}" = "sys.boot_completed" ]; then
                    printf '1\\r\\n'
                else
                    printf '[sys.boot_completed]: [1]\\n'
                fi
                ;;
            pm)
                printf 'instrumentation:com.nouprax.markdown.core.test/androidx.test.runner.AndroidJUnitRunner\\n'
                ;;
            am)
                printf 'INSTRUMENTATION_STATUS: numtests=1\\nINSTRUMENTATION_CODE: -1\\n'
                ;;
        esac
        ;;
esac
`
    );

    return { sdkRoot, hostBin, logFile };
}

test("cmdline-tool selects the highest Pkg.Revision across side-by-side SDK layouts", () => {
    withTempDir((directory) => {
        const sdkRoot = path.join(directory, "sdk with spaces");
        installCmdlinePackage(sdkRoot, "latest", "12.0");
        installCmdlinePackage(sdkRoot, "9.0", "9.0");
        installCmdlinePackage(sdkRoot, "unversioned", null);
        const newest = installCmdlinePackage(sdkRoot, "22.0", "22.0");

        const result = queryAndroidSdk(["cmdline-tool", sdkRoot, "avdmanager"]);
        assert.equal(result.status, 0, result.stderr);
        assert.equal(result.stdout.trim(), path.join(newest, "bin/avdmanager"));
    });
});

test("cmdline-tool prefers latest when latest holds a newer or equal revision", () => {
    withTempDir((directory) => {
        const sdkRoot = path.join(directory, "sdk");
        installCmdlinePackage(sdkRoot, "22.0", "22.0");
        const latestEqual = installCmdlinePackage(sdkRoot, "latest", "22.0");

        const tieResult = queryAndroidSdk(["cmdline-tool", sdkRoot, "sdkmanager"]);
        assert.equal(tieResult.status, 0, tieResult.stderr);
        assert.equal(tieResult.stdout.trim(), path.join(latestEqual, "bin/sdkmanager"));

        installCmdlinePackage(sdkRoot, "latest", "24.0.1");
        const newerResult = queryAndroidSdk(["cmdline-tool", sdkRoot, "sdkmanager"]);
        assert.equal(newerResult.status, 0, newerResult.stderr);
        assert.equal(newerResult.stdout.trim(), path.join(latestEqual, "bin/sdkmanager"));
    });
});

test("cmdline-tool falls back to PATH only when cmdline-tools lacks the binary and fails closed when absent", () => {
    withTempDir((directory) => {
        const emptySdk = path.join(directory, "empty-sdk");
        fs.mkdirSync(emptySdk, { recursive: true });
        const pathBin = path.join(directory, "path-bin");
        const pathTool = writeExecutable(path.join(pathBin, "sdkmanager"));
        const isolatedPath = [pathBin, systemPath].join(path.delimiter);

        const fallback = queryAndroidSdk(["cmdline-tool", emptySdk, "sdkmanager"], {
            PATH: isolatedPath
        });
        assert.equal(fallback.status, 0, fallback.stderr);
        assert.equal(fallback.stdout.trim(), pathTool);

        const missing = queryAndroidSdk(["cmdline-tool", emptySdk, "avdmanager"], {
            PATH: isolatedPath
        });
        assert.equal(missing.status, 1);
        assert.equal(missing.stdout, "");
    });
});

test("emulator-memory-mb keeps pre-API-28 kernels below the 3072 MiB x86 PCI hole and gives modern images 4096 MiB", () => {
    for (const [api, expectedMb] of [
        ["24", "2048"],
        ["27", "2048"],
        ["28", "4096"],
        ["36", "4096"]
    ]) {
        const result = queryAndroidSdk(["emulator-memory-mb", api]);
        assert.equal(result.status, 0, result.stderr);
        assert.equal(result.stdout.trim(), expectedMb);
        if (Number(api) < 28) {
            assert.ok(Number(result.stdout.trim()) <= 3072, "pre-API-28 RAM must remain below the 3072 MiB PCI hole");
        }
    }

    for (const invalidArgs of [
        [],
        ["unknown"],
        ["cmdline-tool"],
        ["cmdline-tool", "/tmp", ""],
        ["emulator-memory-mb"],
        ["emulator-memory-mb", ""],
        ["emulator-memory-mb", "abc"],
        ["emulator-memory-mb", "24x"]
    ]) {
        const result = queryAndroidSdk(invalidArgs);
        assert.equal(result.status, 2);
    }
});

test("run-kotlin-android-test-artifact selects newer avdmanager and sizes RAM per API envelope", () => {
    const sourceSha = execFileSync("git", ["rev-parse", "HEAD"], {
        cwd: repositoryRoot,
        encoding: "utf8",
        env: { PATH: systemPath, GIT_CONFIG_NOSYSTEM: "1" }
    }).trim();

    withTempDir((directory) => {
        const artifactDir = createStagedAndroidArtifact(directory, sourceSha);
        const { sdkRoot, hostBin, logFile } = createStubbedAndroidSdk(directory);
        const runnerTemp = path.join(directory, "runner-temp");
        const runnerEnv = {
            PATH: [hostBin, systemPath].join(path.delimiter),
            ANDROID_HOME: sdkRoot,
            GITHUB_SHA: sourceSha,
            RUNNER_TEMP: runnerTemp,
            STUB_LOG: logFile
        };

        const api24Run = spawnSync(
            "./scripts/shared/run-kotlin-android-test-artifact.sh",
            [artifactDir, "correctness", "4k", "24"],
            {
                cwd: repositoryRoot,
                encoding: "utf8",
                env: runnerEnv
            }
        );
        assert.equal(api24Run.status, 0, api24Run.stderr);
        const api24Log = fs.readFileSync(logFile, "utf8");
        assert.match(api24Log, /avdmanager create avd .* --package system-images;android-24;google_apis;x86_64 /);
        assert.match(api24Log, /emulator @markdown-core-api24-4k-.* -port 5554 -memory 2048 -accel on/);
        assert.match(api24Log, /-e notClass com\.nouprax\.markdown\.core\.AstTest/);

        fs.writeFileSync(logFile, "");
        const api36Run = spawnSync(
            "./scripts/shared/run-kotlin-android-test-artifact.sh",
            [artifactDir, "conformance", "16k", "36"],
            {
                cwd: repositoryRoot,
                encoding: "utf8",
                env: runnerEnv
            }
        );
        assert.equal(api36Run.status, 0, api36Run.stderr);
        const api36Log = fs.readFileSync(logFile, "utf8");
        assert.match(api36Log, /avdmanager create avd .* --package system-images;android-36;google_apis_ps16k;x86_64 /);
        assert.match(api36Log, /emulator @markdown-core-api36-16k-.* -port 5554 -memory 4096 -accel on/);
        assert.match(api36Log, /-e class com\.nouprax\.markdown\.core\.AstTest/);

        const rejected16k = spawnSync(
            "./scripts/shared/run-kotlin-android-test-artifact.sh",
            [artifactDir, "correctness", "16k", "24"],
            {
                cwd: repositoryRoot,
                encoding: "utf8",
                env: runnerEnv
            }
        );
        assert.equal(rejected16k.status, 2);
    });
});
