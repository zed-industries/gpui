#!/usr/bin/env bash
# Drives the GPUI Android example through its lifecycle on a running emulator or
# device and checks that it draws and responds to touch after each transition.
#
# Usage: android-emulator-smoke.sh [--no-build] [build-emulator.sh args...]
#
# Needs exactly one device visible to adb. Checks pixels on screen, not only logs,
# so a window that is alive but no longer drawing fails.
set -euo pipefail

repository_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
build_script="$repository_root/crates/gpui_platform_android/examples/android/build-emulator.sh"
package='dev.zed.gpui.example'
activity="$package/dev.zed.gpui.GpuiActivity"
background_rgb='10 16 22'
button_rgb='24 6b fd'

build=true
if [[ "${1:-}" == --no-build ]]; then
    build=false
    shift
fi

adb_path="$(command -v adb || true)"
if [[ -z "$adb_path" ]]; then
    sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
    [[ -n "$sdk" && -x "$sdk/platform-tools/adb" ]] && adb_path="$sdk/platform-tools/adb"
fi
if [[ -z "$adb_path" ]]; then
    echo 'android-emulator-smoke.sh: adb not found on PATH or in $ANDROID_HOME/platform-tools' >&2
    exit 1
fi
adb() { "$adb_path" "$@"; }

device_count="$(adb devices | awk 'NR > 1 && $2 == "device"' | wc -l | tr -d ' ')"
if [[ "$device_count" != 1 ]]; then
    echo "android-emulator-smoke.sh: need exactly one device for adb, found $device_count" >&2
    exit 1
fi

scratch="$(mktemp -d "${TMPDIR:-/tmp}/gpui-android-smoke.XXXXXX")"
original_auto_rotate="$(adb shell settings get system accelerometer_rotation | tr -d '\r')"
original_rotation="$(adb shell settings get system user_rotation | tr -d '\r')"
# `wm density` prints "Override density: N" only when one is set.
original_density="$(adb shell wm density | tr -d '\r' | sed -n 's/^Override density: //p')"
restore_density() {
    if [[ -n "$original_density" ]]; then
        adb shell wm density "$original_density" > /dev/null
    else
        adb shell wm density reset > /dev/null
    fi
}
cleanup() {
    local status=$?
    trap - EXIT
    adb shell settings put system accelerometer_rotation "$original_auto_rotate" > /dev/null || true
    adb shell settings put system user_rotation "$original_rotation" > /dev/null || true
    restore_density || true
    if (( status != 0 )); then
        echo '--- logcat (gpui, crashes) ---' >&2
        adb logcat -d -s 'gpui:*' 'AndroidRuntime:E' 'DEBUG:*' | tail -60 >&2 || true
        adb exec-out screencap -p > "$scratch/failure.png" 2> /dev/null \
            && echo "Screen at failure: $scratch/failure.png" >&2
    else
        rm -rf "$scratch"
    fi
    exit "$status"
}
trap cleanup EXIT

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

pass() {
    echo "ok - $*"
}

# Waits up to $2 seconds for a gpui log line matching the ERE $1.
wait_for_log() {
    local pattern="$1" timeout="${2:-30}" deadline=$((SECONDS + ${2:-30}))
    while (( SECONDS < deadline )); do
        if adb logcat -d -s 'gpui:*' | grep -Eq "$pattern"; then
            return 0
        fi
        sleep 0.5
    done
    fail "no log line matching '$pattern' within ${timeout}s"
}

# The id of the host view whose surface GPUI last attached, from the platform log.
last_view_id() {
    adb logcat -d -s 'gpui:*' | grep -oE 'ViewId\([0-9]+\) surface' | tail -1 | tr -dc '0-9'
}

app_pid() {
    adb shell pidof "$package" | tr -d '\r'
}

# Prints "r g b" (hex) of the pixel at fractions ($1, $2) of the screen.
pixel_at() {
    adb exec-out screencap > "$scratch/screen.raw"
    python3 -I - "$scratch/screen.raw" "$1" "$2" <<'PY'
import struct, sys
data = open(sys.argv[1], "rb").read()
width, height, pixel_format = struct.unpack_from("<III", data)
if pixel_format != 1:  # RGBA_8888
    sys.exit(f"unexpected screencap pixel format {pixel_format}")
header = len(data) - width * height * 4
x = int(float(sys.argv[2]) * (width - 1))
y = int(float(sys.argv[3]) * (height - 1))
offset = header + (y * width + x) * 4
print(" ".join(f"{value:02x}" for value in data[offset:offset + 3]))
PY
}

# Polls until the pixel at ($2, $3) has colour $1, allowing a frame or two to land.
expect_pixel() {
    local expected="$1" x="$2" y="$3" what="$4" actual=''
    for _ in $(seq 1 20); do
        actual="$(pixel_at "$x" "$y")"
        [[ "$actual" == "$expected" ]] && return 0
        sleep 0.25
    done
    fail "$what: pixel at ($x, $y) is '$actual', expected '$expected'"
}

# GPUI is drawing: background near the top, the counter button at the centre.
expect_drawn() {
    expect_pixel "$background_rgb" 0.5 0.25 "$1 (background)"
    expect_pixel "$button_rgb" 0.5 0.5 "$1 (button)"
    pass "$1: GPUI is drawing"
}

tap_counter() {
    # The display's current size, already rotated (`cur=2400x1080` in landscape).
    local size width height
    size="$(adb shell dumpsys window displays | grep -m1 -oE ' cur=[0-9]+x[0-9]+' | cut -d= -f2)"
    [[ "$size" =~ ^[0-9]+x[0-9]+$ ]] || fail "could not read the display size (got '$size')"
    width="${size%x*}"
    height="${size#*x}"
    adb shell input tap $((width / 2)) $((height / 2))
}

# Prints a hash of the pixels around the screen centre, where the counter button is.
button_pixels() {
    adb exec-out screencap > "$scratch/button.raw"
    python3 -I - "$scratch/button.raw" <<'PY'
import hashlib, struct, sys
data = open(sys.argv[1], "rb").read()
width, height, _ = struct.unpack_from("<III", data)
header = len(data) - width * height * 4
rows = (
    data[header + (y * width + width // 2 - 150) * 4 : header + (y * width + width // 2 + 150) * 4]
    for y in range(height // 2 - 60, height // 2 + 60)
)
print(hashlib.sha1(b"".join(rows)).hexdigest())
PY
}

# Taps the counter, then checks the tap was counted and the new count reached the
# screen. A window that handles input but no longer presents frames fails here.
expect_taps() {
    local before
    before="$(button_pixels)"
    tap_counter
    wait_for_log "GPUI_ANDROID_TAPS $1\$" 10
    for _ in $(seq 1 20); do
        if [[ "$(button_pixels)" != "$before" ]]; then
            pass "$2: tap counted and drawn ($1)"
            return 0
        fi
        sleep 0.25
    done
    fail "$2: tap $1 was counted but the screen did not update"
}

launch() {
    adb shell am start -W -n "$activity" > /dev/null
}

if $build; then
    bash "$build_script" --install "$@"
fi

adb shell am force-stop "$package"
adb logcat -c
adb shell settings put system accelerometer_rotation 0 > /dev/null
adb shell settings put system user_rotation 0 > /dev/null

launch
wait_for_log 'GPUI_ANDROID_FIRST_FRAME' 60
pid="$(app_pid)"
[[ -n "$pid" ]] || fail 'app is not running after launch'
expect_drawn 'cold start'
expect_taps 1 'cold start'
expect_taps 2 'second tap'

adb shell input keyevent KEYCODE_HOME
sleep 1
launch
expect_drawn 'resume from Home'
expect_taps 3 'resume from Home'

adb shell settings put system user_rotation 1 > /dev/null
sleep 2
expect_drawn 'landscape'
expect_taps 4 'landscape'
adb shell settings put system user_rotation 0 > /dev/null
sleep 2
expect_drawn 'back to portrait'

# A display density change must reach GPUI as a new scale factor, even though the
# surface keeps its pixel size. 320 dpi is scale 2.
adb logcat -c
adb shell wm density 320 > /dev/null
wait_for_log 'surface [0-9]+x[0-9]+ at scale 2$' 15
pass 'density change: GPUI got the new scale factor'
expect_drawn 'density change'
expect_taps 5 'density change'
restore_density
sleep 2
expect_drawn 'density restored'

# A new activity in the same process must attach a new view's surface to the
# still-running GPUI window. Back alone may only background the task (Android 12+
# keeps root launcher activities), so relaunch into a cleared task, which always
# creates a new activity, and check that a new view took over.
view_before="$(last_view_id)"
[[ -n "$view_before" ]] || fail 'no view id logged before the relaunch'
adb shell input keyevent KEYCODE_BACK
sleep 1
adb shell am start -W -f 0x10008000 -n "$activity" > /dev/null # NEW_TASK | CLEAR_TASK
wait_for_log 'ViewId\([0-9]+\) surface' 15
for _ in $(seq 1 20); do
    view_after="$(last_view_id)"
    [[ -n "$view_after" && "$view_after" != "$view_before" ]] && break
    sleep 0.25
done
[[ "$view_after" != "$view_before" ]] || fail "relaunch reused view $view_before instead of creating a new activity"
pass "relaunch after Back: a new view ($view_after) attached to the running window"
expect_drawn 'relaunch after Back'
expect_taps 6 'relaunch after Back'

# A second activity instance starts before the first one stops, so the first one's
# surface is reported destroyed after the second one's is live. That late report must
# not tear down the live surface.
adb shell am start -W -f 0x08080000 -n "$activity" > /dev/null # NEW_DOCUMENT | MULTIPLE_TASK
sleep 2
expect_drawn 'second activity instance'
expect_taps 7 'second activity instance'

# Closing the second instance brings the first one back; its view must take the
# window over again, drawing and taking input.
adb shell input keyevent KEYCODE_BACK
sleep 2
expect_drawn 'back to the first instance'
expect_taps 8 'back to the first instance'

[[ "$(app_pid)" == "$pid" ]] || fail "app process changed ($pid -> $(app_pid)): it crashed or was restarted"
if adb logcat -d -s 'gpui:*' 'AndroidRuntime:E' | grep -Eq 'panic:|FATAL EXCEPTION'; then
    fail 'a panic or fatal exception was logged'
fi
pass 'same process throughout, no panics'
echo 'Android smoke test passed.'
