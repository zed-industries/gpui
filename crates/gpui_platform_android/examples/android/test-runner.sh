#!/bin/sh
# Cargo runner for Android test binaries.
#
# Cargo runs a test binary through this script when
# CARGO_TARGET_AARCH64_LINUX_ANDROID_RUNNER points at it. The script pushes the
# binary to /data/local/tmp/gpui-tests, runs it there with the same arguments,
# removes the binary and the directory again, and exits with the binary's exit
# status.
#
# Usage, with the binary from a cargo-ndk build:
#   sh examples/android/test-runner.sh path/to/test-binary [TEST_ARGS...]
#
# `cargo ndk test` installs its own runner and ignores
# CARGO_TARGET_AARCH64_LINUX_ANDROID_RUNNER, so it does not use this script.
# It also exits with status 0 when the tests fail.
#
# Set ANDROID_SERIAL to choose a device when more than one is connected.

set -eu

if [ "$#" -lt 1 ]; then
    echo "usage: $0 TEST_BINARY [TEST_ARGS...]" >&2
    exit 2
fi

binary=$1
shift

remote_dir=/data/local/tmp/gpui-tests
remote_binary="$remote_dir/$(basename "$binary")"
# Older adb does not forward the exit status of `adb shell`, so the device
# shell prints it after the test output and this script reads it back.
marker="gpui-test-exit="

adb_device() {
    if [ -n "${ANDROID_SERIAL:-}" ]; then
        adb -s "$ANDROID_SERIAL" "$@"
    else
        adb "$@"
    fi
}

adb_device shell mkdir -p "$remote_dir"
adb_device push "$binary" "$remote_binary" >/dev/null
adb_device shell chmod 755 "$remote_binary"

# Quote each argument for the device shell: wrap it in single quotes and
# write each embedded single quote as '\''.
remote_command="cd $remote_dir && $remote_binary"
for arg in "$@"; do
    quoted=$(printf '%s' "$arg" | sed "s/'/'\\\\''/g")
    remote_command="$remote_command '$quoted'"
done
remote_command="$remote_command; echo $marker\$?"

status_file=$(mktemp)
# Runs on every exit. It leaves the exit status alone: `exit` sets it before
# the trap runs.
cleanup() {
    rm -f "$status_file"
    adb_device shell rm -f "$remote_binary" >/dev/null 2>&1 || true
    adb_device shell rmdir "$remote_dir" >/dev/null 2>&1 || true
}
trap cleanup EXIT

adb_device shell "$remote_command" | tr -d '\r' | while IFS= read -r line; do
    case "$line" in
        "$marker"*) printf '%s\n' "${line#"$marker"}" >"$status_file" ;;
        *) printf '%s\n' "$line" ;;
    esac
done

status=$(cat "$status_file")
case "$status" in
    '' | *[!0-9]*)
        echo "error: no exit status from the device; the test binary may have been killed" >&2
        exit 1
        ;;
esac
exit "$status"
