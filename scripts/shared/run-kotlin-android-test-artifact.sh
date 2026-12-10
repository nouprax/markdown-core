#!/usr/bin/env bash
set -euo pipefail

script_dir=$(dirname "${BASH_SOURCE[0]}")
. "$script_dir/artifact.sh"
artifact_dir=${1:-}
suite=${2:-}
page_size=${3:-}
# The API level defaults to the newest platform; the minSdk floor leg passes
# its own level (16 KB page images exist only at the newest level).
api=${4:-36}

case "$suite" in
    correctness)
        runner_arguments=(-e notClass com.nouprax.markdown.core.AstTest)
        ;;
    conformance)
        runner_arguments=(-e class com.nouprax.markdown.core.AstTest)
        ;;
    *)
        echo "usage: $0 <artifact-dir> correctness|conformance 4k|16k [api]" >&2
        exit 2
        ;;
esac

case "$page_size" in
    4k) system_image_source=google_apis ;;
    16k) system_image_source=google_apis_ps16k ;;
    *)
        echo "usage: $0 <artifact-dir> correctness|conformance 4k|16k [api]" >&2
        exit 2
        ;;
esac

case "$api" in
    '' | *[!0-9]*)
        echo "usage: $0 <artifact-dir> correctness|conformance 4k|16k [api]" >&2
        exit 2
        ;;
esac
if [ "$page_size" = 16k ] && [ "$api" != 36 ]; then
    echo "16 KB page images are only pinned at API 36" >&2
    exit 2
fi

artifact_verify "$artifact_dir" android-instrumentation-apk

apk="$artifact_dir/kotlin-markdown-core-androidTest.apk"
test -f "$apk"

: "${ANDROID_HOME:?ANDROID_HOME must point to the Android SDK}"
avdmanager=$("$script_dir/android-sdk.sh" cmdline-tool "$ANDROID_HOME" avdmanager || true)
if [ -z "$avdmanager" ]; then
    echo "avdmanager is not available under $ANDROID_HOME" >&2
    exit 1
fi
emulator="$ANDROID_HOME/emulator/emulator"
adb="$ANDROID_HOME/platform-tools/adb"
for tool in "$avdmanager" "$emulator" "$adb"; do
    test -x "$tool"
done

avd_name="markdown-core-api${api}-${page_size}-${GITHUB_RUN_ID:-local}-${GITHUB_RUN_ATTEMPT:-1}"
system_image="system-images;android-${api};${system_image_source};x86_64"
serial="emulator-5554"
diagnostic_dir=${RUNNER_TEMP:-/tmp}/android-test-api${api}-${page_size}-${suite}
mkdir -p "$diagnostic_dir"
export ANDROID_AVD_HOME="$diagnostic_dir/avd"
mkdir -p "$ANDROID_AVD_HOME"

# Each call to the device is bounded: a device that is half up can hold
# an `adb` call for as long as the job lasts, inside a loop that bounds
# only how often it asks. What a call that ran out of time leaves is a
# failed attempt, which names its phase in the job log.
device() {
    local limit=$1
    shift
    timeout "$limit" "$adb" -s "$serial" "$@"
}

cleanup() {
    status=$?
    set +e
    device 10s logcat -d >"$diagnostic_dir/logcat.txt" 2>&1
    if [ "$status" != 0 ]; then
        # The crash buffer names a crashed process's signal or exception
        # in the job log itself, without the evidence download; lmkd SIGKILLs
        # write to the main/system buffers instead of the crash buffer.
        echo "Android emulator log, its end:" >&2
        tail -n 60 "$diagnostic_dir/emulator.txt" >&2
        echo "Android crash log:" >&2
        device 10s logcat -d -b crash >&2
        grep -E 'lowmemorykiller|am_kill|Process com\.nouprax\.markdown\.core\.test.*died|Zygote.*exited due to signal' \
            "$diagnostic_dir/logcat.txt" | tail -n 40 >&2 || true
    fi
    device 10s shell getprop >"$diagnostic_dir/getprop.txt" 2>&1
    device 10s emu kill >/dev/null 2>&1
    if [ -n "${emulator_pid:-}" ]; then
        # A wedged qemu can survive both the console kill and SIGTERM (the
        # netsim/bluetooth threads are known to hang shutdown), and an
        # unbounded `wait` here once outlived a fully green test run until
        # the job timeout killed everything. Escalate on a deadline and
        # never block on reaping — the runner sweeps stragglers after the
        # step.
        kill "$emulator_pid" 2>/dev/null
        for _ in $(seq 1 10); do
            if ! kill -0 "$emulator_pid" 2>/dev/null; then
                break
            fi
            sleep 1
        done
        kill -9 "$emulator_pid" 2>/dev/null
    fi
    rm -rf "$ANDROID_AVD_HOME/$avd_name.avd" "$ANDROID_AVD_HOME/$avd_name.ini"
}
trap cleanup EXIT

printf 'no\n' | "$avdmanager" create avd \
    --force \
    --name "$avd_name" \
    --package "$system_image" \
    --device pixel \
    --path "$ANDROID_AVD_HOME/$avd_name.avd" \
    | tee "$diagnostic_dir/avdmanager.txt"
if ! "$emulator" -list-avds | grep -Fxq "$avd_name"; then
    echo "avdmanager did not create the requested AVD: $avd_name" >&2
    "$emulator" -list-avds >&2
    exit 1
fi

memory_mb=$("$script_dir/android-sdk.sh" emulator-memory-mb "$api")
"$emulator" "@$avd_name" \
    -port 5554 \
    -memory "$memory_mb" \
    -accel on \
    -gpu swiftshader \
    -no-audio \
    -no-boot-anim \
    -no-metrics \
    -no-snapshot \
    -no-window \
    -wipe-data \
    >"$diagnostic_dir/emulator.txt" 2>&1 &
emulator_pid=$!

# The phases that wait for the device end at a time, not after a count of
# calls: a call that runs out its own time each round would make a count
# outlast the job.
deadline=$((SECONDS + 180))
while [ "$SECONDS" -lt "$deadline" ]; do
    if ! kill -0 "$emulator_pid" 2>/dev/null; then
        echo "Android emulator exited before adb connected" >&2
        sed -n '1,320p' "$diagnostic_dir/emulator.txt" >&2
        exit 1
    fi
    if [ "$(device 10s get-state 2>/dev/null || true)" = device ]; then
        break
    fi
    sleep 1
done
if [ "$(device 10s get-state 2>/dev/null || true)" != device ]; then
    echo "Android emulator did not connect to adb within three minutes" >&2
    exit 1
fi
deadline=$((SECONDS + 360))
while [ "$SECONDS" -lt "$deadline" ]; do
    if ! kill -0 "$emulator_pid" 2>/dev/null; then
        echo "Android emulator exited before boot completed" >&2
        sed -n '1,320p' "$diagnostic_dir/emulator.txt" >&2
        exit 1
    fi
    if [ "$(device 10s shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ]; then
        break
    fi
    sleep 2
done
if [ "$(device 10s shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" != 1 ]; then
    echo "Android emulator did not boot within six minutes" >&2
    exit 1
fi

echo "Android emulator booted: setting it up" >&2
device 60s shell settings put global window_animation_scale 0
device 60s shell settings put global transition_animation_scale 0
device 60s shell settings put global animator_duration_scale 0
device 60s logcat -c
echo "Installing the instrumentation APK" >&2
device 300s install -r -t "$apk"
device 60s shell pm list instrumentation | tee "$diagnostic_dir/instrumentation.txt"

instrumentation_output="$diagnostic_dir/instrumentation-${suite}.txt"
# Bounded like the boot phases: a wedged emulator stack can hang
# `am instrument -w` indefinitely, which the caller's fresh-AVD retry can
# only absorb as a failure, never as a hang riding out the job timeout.
# The suites finish in well under two minutes on a healthy emulator.
device 360s shell am instrument -w -r \
    "${runner_arguments[@]}" \
    com.nouprax.markdown.core.test/androidx.test.runner.AndroidJUnitRunner \
    | tee "$instrumentation_output"

grep -Fq 'INSTRUMENTATION_CODE: -1' "$instrumentation_output"
if grep -Eq 'FAILURES!!!|INSTRUMENTATION_FAILED|Process crashed' "$instrumentation_output"; then
    echo "Android instrumentation reported a test failure" >&2
    exit 1
fi
