#!/bin/sh
set -eu

# Shared Android SDK command-line tool resolution and emulator hardware
# envelope query tool used by `scripts/tools/setup-environment.sh` and
# `scripts/shared/run-kotlin-android-test-artifact.sh`.

usage() {
    echo "usage: $0 cmdline-tool <sdk-dir> <tool-name> | emulator-memory-mb <api-level>" >&2
    exit 2
}

revision_prefers() {
    awk -v cand="$1" -v cand_latest="$2" -v best="$3" -v best_latest="$4" 'BEGIN {
        n1 = split(cand, a, /[^0-9]+/)
        n2 = split(best, b, /[^0-9]+/)
        n = n1 > n2 ? n1 : n2
        for (i = 1; i <= n; i++) {
            v1 = (i <= n1 && a[i] != "") ? a[i] + 0 : 0
            v2 = (i <= n2 && b[i] != "") ? b[i] + 0 : 0
            if (v1 > v2) exit 0
            if (v1 < v2) exit 1
        }
        if (cand_latest + 0 > best_latest + 0) exit 0
        exit 1
    }'
}

# cmdline-tool <sdk-dir> <tool-name>
# Resolve <tool-name> (for example `sdkmanager` or `avdmanager`) to the newest
# Command-line Tools revision installed under <sdk-dir>/cmdline-tools, reading
# `Pkg.Revision` from each package's `source.properties`. GitHub-hosted runners
# preinstall an older package at `cmdline-tools/latest` while `setup-android`
# installs a newer package alongside it at `cmdline-tools/<version>` without
# replacing `latest`; comparing `Pkg.Revision` selects the newer package in
# both layouts instead of mixing SDK XML schema versions. Falls back to `PATH`
# only when <sdk-dir>/cmdline-tools has no executable <tool-name>.
resolve_cmdline_tool() {
    [ "$#" -eq 2 ] || usage
    sdk=$1
    tool=$2
    [ -n "$tool" ] || usage

    best_path=
    best_revision=
    best_is_latest=0

    if [ -n "$sdk" ] && [ -d "$sdk/cmdline-tools" ]; then
        for package_dir in "$sdk/cmdline-tools"/* "$sdk/cmdline-tools"; do
            candidate="$package_dir/bin/$tool"
            [ -f "$candidate" ] && [ -x "$candidate" ] || continue
            revision=0
            if [ -f "$package_dir/source.properties" ]; then
                parsed=$(sed -n 's/^[[:space:]]*Pkg\.Revision[[:space:]]*=[[:space:]]*//p' \
                    "$package_dir/source.properties" | tr -d '\r ' | head -n 1)
                if [ -n "$parsed" ]; then
                    revision=$parsed
                fi
            fi
            is_latest=0
            if [ "$(basename "$package_dir")" = latest ]; then
                is_latest=1
            fi
            if [ -z "$best_path" ] || revision_prefers \
                "$revision" "$is_latest" "$best_revision" "$best_is_latest"; then
                best_path=$candidate
                best_revision=$revision
                best_is_latest=$is_latest
            fi
        done
    fi

    if [ -n "$best_path" ]; then
        printf '%s\n' "$best_path"
        return 0
    fi

    resolved=$(command -v "$tool" 2>/dev/null || true)
    if [ -n "$resolved" ] && [ -x "$resolved" ]; then
        printf '%s\n' "$resolved"
        return 0
    fi
    return 1
}

# emulator-memory-mb <api-level>
# Guest RAM size in MiB for an Android Emulator instance at <api-level>.
#
# QEMU's x86 `pc` (i440fx) machine starts its 32-bit PCI MMIO hole at 3072 MiB
# (0xc0000000..0xffffffff), so any guest RAM above 3072 MiB splits physical
# memory and maps the remainder at 0x100000000+ (`above 4g size`). Pre-API-28
# ranchu kernels (API 24 runs Linux 3.10 with goldfish_pipe v1) pass 32-bit
# physical page addresses across MMIO registers; allocations from Zone Normal
# (>= 4 GiB) truncate the upper bits and wedge goldfish_pipe/adbd during boot.
# Keeping API < 28 at 2048 MiB keeps all guest RAM below the PCI hole while
# giving modern 64-bit images (such as API 36 16 KB) 4096 MiB so lmkd does not
# kill large-document correctness suites.
emulator_memory_mb() {
    [ "$#" -eq 1 ] || usage
    api=$1
    case "$api" in
        '' | *[!0-9]*)
            echo "invalid Android API level: $api" >&2
            return 2
            ;;
    esac
    if [ "$api" -lt 28 ]; then
        printf '2048\n'
    else
        printf '4096\n'
    fi
}

[ "$#" -ge 1 ] || usage
subcommand=$1
shift
case "$subcommand" in
    cmdline-tool)
        resolve_cmdline_tool "$@"
        ;;
    emulator-memory-mb)
        emulator_memory_mb "$@"
        ;;
    *)
        usage
        ;;
esac
