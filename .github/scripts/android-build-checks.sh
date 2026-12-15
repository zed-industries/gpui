#!/usr/bin/env bash
# Checks the APK that the Android example's build-emulator.sh produces and how
# the script behaves with unusual environments. Needs the same tools as
# build-emulator.sh.
set -euo pipefail

repository_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
example_path='crates/gpui_platform_android/examples/android'
build_script="$repository_root/$example_path/build-emulator.sh"
: "${ANDROID_HOME:?Set ANDROID_HOME to the Android SDK}"

scratch="$(mktemp -d "${TMPDIR:-/tmp}/gpui-android-test.XXXXXXXX")"
trap 'rm -rf "$scratch"' EXIT

failures=0
pass() { printf 'ok   %s\n' "$1"; }
fail() { printf 'FAIL %s\n' "$1"; failures=$((failures + 1)); }
check() {
    local name="$1"
    shift
    if "$@" > "$scratch/check.log" 2>&1; then pass "$name"; else fail "$name"; sed 's/^/     /' "$scratch/check.log"; fi
}

build_tools="$(find "$ANDROID_HOME/build-tools" -mindepth 1 -maxdepth 1 -type d | sort -V | tail -1)"
lib_entry='lib/x86_64/libgpui_android_example.so'

# One cargo target directory, itself under a path with a space, shared by every
# build so the workspace's dependencies compile once.
shared_target="$scratch/with space/target"

# Builds with the given script, writing the APK and debug key under the given
# output directory. Prints the APK path.
build() {
    local output_directory="$1" script="$2"
    CARGO_TARGET_DIR="$shared_target" bash "$script" --abi x86_64 --output-dir "$output_directory" \
        > "$scratch/build.log" 2>&1 || { sed 's/^/     /' "$scratch/build.log" >&2; return 1; }
    tail -1 "$scratch/build.log" | sed -n 's/^Built Android app: //p'
}

certificate() { "$build_tools/apksigner" verify --print-certs "$1" | grep 'SHA-256'; }

check_apk() {
    local label="$1" apk="$2"
    check "$label: APK exists" test -f "$apk"
    check "$label: contains classes.dex, manifest and $lib_entry" \
        bash -c 'entries="$(unzip -Z1 "$1")" && grep -Fxq classes.dex <<<"$entries" && grep -Fxq AndroidManifest.xml <<<"$entries" && grep -Fxq "$2" <<<"$entries"' _ "$apk" "$lib_entry"
    check "$label: native library is stored uncompressed" \
        bash -c 'zipinfo -v "$1" "$2" | grep -Eq "compression method: +none \(stored\)"' _ "$apk" "$lib_entry"
    check "$label: aligned for 16 KiB pages" "$build_tools/zipalign" -c -P 16 4 "$apk"
    check "$label: signature verifies" "$build_tools/apksigner" verify "$apk"
    check "$label: package id and minimum SDK" \
        bash -c 'badging="$("$1" dump badging "$2")" && grep -Fq "package: name='"'"'dev.zed.gpui.example'"'"'" <<<"$badging" && grep -Fxq "minSdkVersion:'"'"'26'"'"'" <<<"$badging"' _ "$build_tools/aapt2" "$apk"
}

# 1. A normal build.
if apk="$(build "$scratch/out default" "$build_script")"; then
    check_apk 'default build' "$apk"
    first_certificate="$(certificate "$apk")"
    # 2. A second build reuses the debug key, so `adb install -r` can upgrade in place.
    if apk="$(build "$scratch/out default" "$build_script")"; then
        check 'rebuild reuses the debug signing key' test "$first_certificate" = "$(certificate "$apk")"
    else
        fail 'rebuild succeeds'
    fi
else
    fail 'default build succeeds'
fi

# 3. A checkout under a path with a space (the target directory already is one).
spaced_repository="$scratch/with space/gpui"
rsync -a --exclude /target --exclude .git "$repository_root/" "$spaced_repository/"
if apk="$(build "$scratch/out spaced" \
    "$spaced_repository/$example_path/build-emulator.sh")"; then
    check_apk 'paths with spaces' "$apk"
else
    fail 'build from a path with spaces succeeds'
fi

# 4. Several platform and build-tools versions: the script must pick the highest by
# version, not by string order ("9.0.0" sorts after "35.0.0" as a string).
fake_sdk="$scratch/sdk"
mkdir -p "$fake_sdk/platforms" "$fake_sdk/build-tools" "$fake_sdk/platforms/android-9" "$fake_sdk/build-tools/9.0.0"
for platform in "$ANDROID_HOME"/platforms/*; do ln -s "$platform" "$fake_sdk/platforms/"; done
for tools in "$ANDROID_HOME"/build-tools/*; do ln -s "$tools" "$fake_sdk/build-tools/"; done
# Give the fake SDK the NDK the build would use, wherever it lives.
if [[ -n "${ANDROID_NDK_HOME:-}" ]]; then
    mkdir -p "$fake_sdk/ndk"
    ln -s "$ANDROID_NDK_HOME" "$fake_sdk/ndk/$(basename "$ANDROID_NDK_HOME")"
else
    ln -s "$ANDROID_HOME/ndk" "$fake_sdk/ndk"
fi
if apk="$(ANDROID_HOME="$fake_sdk" ANDROID_NDK_HOME='' build "$scratch/out versions" "$build_script")"; then
    check 'picks the highest platform and build-tools version' test -f "$apk"
else
    fail 'picks the highest platform and build-tools version'
fi

# 5. A missing tool fails up front with its name and builds nothing.
if PATH=/usr/bin:/bin CARGO_TARGET_DIR="$scratch/target-missing" bash "$build_script" --abi x86_64 \
    > "$scratch/missing.log" 2>&1; then
    fail 'missing cargo-ndk makes the build fail'
else
    check 'missing tool error names cargo-ndk' grep -q cargo-ndk "$scratch/missing.log"
    check 'missing tool fails before building' test ! -e "$scratch/target-missing"
fi

# 6. Without a JDK the build fails up front. On macOS, /usr/bin keeps placeholder
# javac/keytool that fail when run; they must count as missing, so the check uses
# /usr/bin as is. Where /usr/bin has a working JDK (Linux with a system JDK), the
# check uses a copy of /usr/bin and /bin without the JDK tools instead.
system_path='/usr/bin:/bin'
if /usr/bin/javac -version > /dev/null 2>&1; then
    no_jdk_bin="$scratch/no-jdk-bin"
    mkdir "$no_jdk_bin"
    for tool in /bin/* /usr/bin/*; do
        case "${tool##*/}" in
            java | javac | jar | keytool | jarsigner) continue ;;
        esac
        [[ -e "$no_jdk_bin/${tool##*/}" ]] || ln -s "$tool" "$no_jdk_bin/"
    done
    system_path="$no_jdk_bin"
fi
if PATH="$system_path:$(dirname "$(command -v cargo-ndk)")" JAVA_HOME='' \
    CARGO_TARGET_DIR="$scratch/target-nojdk" bash "$build_script" --abi x86_64 > "$scratch/nojdk.log" 2>&1; then
    fail 'missing JDK makes the build fail'
else
    check 'missing JDK error names javac' grep -q javac "$scratch/nojdk.log"
    check 'missing JDK fails before building' test ! -e "$scratch/target-nojdk"
fi

# A JDK named only by JAVA_HOME, with none on PATH, is enough to build.
jdk_home="${JAVA_HOME:-}"
if [[ -z "$jdk_home" ]]; then
    javac_path="$(command -v javac)"
    jdk_home="$(dirname "$(dirname "$(readlink -f "$javac_path")")")"
fi
if apk="$(PATH="$system_path:$(dirname "$(command -v cargo-ndk)")" JAVA_HOME="$jdk_home" \
    build "$scratch/out java-home" "$build_script")"; then
    check 'a JDK from JAVA_HOME alone builds the APK' test -f "$apk"
else
    fail 'a JDK from JAVA_HOME alone builds the APK'
fi

# An SDK whose platforms, build-tools and ndk directories are empty is reported, not
# a silent exit.
empty_sdk="$scratch/empty-sdk"
mkdir -p "$empty_sdk/platforms" "$empty_sdk/build-tools" "$empty_sdk/ndk"
if ANDROID_HOME="$empty_sdk" ANDROID_NDK_HOME='' CARGO_TARGET_DIR="$scratch/target-empty" \
    bash "$build_script" --abi x86_64 > "$scratch/empty.log" 2>&1; then
    fail 'an empty SDK makes the build fail'
else
    check 'an empty SDK reports the platform' grep -q 'an SDK platform in' "$scratch/empty.log"
    check 'an empty SDK reports build-tools' grep -q 'SDK build-tools in' "$scratch/empty.log"
    check 'an empty SDK reports the NDK' grep -q 'an NDK' "$scratch/empty.log"
    check 'an empty SDK fails before building' test ! -e "$scratch/target-empty"
fi

# 7. Incomplete build-tools and an NDK without llvm-strip fail up front, naming each
# missing tool, rather than after the cargo build.
partial_sdk="$scratch/partial-sdk"
partial_tools="$partial_sdk/build-tools/99.0.0"
mkdir -p "$partial_sdk/platforms" "$partial_tools" "$scratch/empty-ndk"
for platform in "$ANDROID_HOME"/platforms/*; do ln -s "$platform" "$partial_sdk/platforms/"; done
ln -s "$build_tools/aapt2" "$build_tools/d8" "$partial_tools/"
if ANDROID_HOME="$partial_sdk" ANDROID_NDK_HOME="$scratch/empty-ndk" \
    CARGO_TARGET_DIR="$scratch/target-partial" bash "$build_script" --abi x86_64 > "$scratch/partial.log" 2>&1; then
    fail 'incomplete build-tools make the build fail'
else
    for tool in zipalign apksigner llvm-strip; do
        check "incomplete toolchain error names $tool" grep -q "$tool" "$scratch/partial.log"
    done
    check 'incomplete toolchain fails before building' test ! -e "$scratch/target-partial"
fi

# 8. Build-tools whose zipalign predates 16 KiB page alignment fail up front.
old_sdk="$scratch/old-sdk"
old_tools="$old_sdk/build-tools/34.0.0"
mkdir -p "$old_sdk/platforms" "$old_tools"
for platform in "$ANDROID_HOME"/platforms/*; do ln -s "$platform" "$old_sdk/platforms/"; done
ln -s "$build_tools/aapt2" "$build_tools/d8" "$build_tools/apksigner" "$old_tools/"
printf '#!/bin/sh\necho "Usage: zipalign [-f] [-p] [-v] [-z] <align> infile.zip outfile.zip" >&2\nexit 1\n' \
    > "$old_tools/zipalign"
chmod +x "$old_tools/zipalign"
if ANDROID_HOME="$old_sdk" CARGO_TARGET_DIR="$scratch/target-old" \
    bash "$build_script" --abi x86_64 > "$scratch/old.log" 2>&1; then
    fail 'zipalign without -P makes the build fail'
else
    check 'zipalign without -P is reported' grep -q 'zipalign with -P (build-tools 35' "$scratch/old.log"
    check 'zipalign without -P fails before building' test ! -e "$scratch/target-old"
fi

# 9. Cargo args choose only profiles whose library the script can find.
if CARGO_TARGET_DIR="$scratch/target-profile" bash "$build_script" --abi x86_64 \
    -- --profile release-lto > "$scratch/profile.log" 2>&1; then
    fail 'a custom profile is rejected'
else
    check 'a custom profile is rejected with a reason' grep -q 'custom Cargo profiles are not supported' "$scratch/profile.log"
    check 'a custom profile fails before building' test ! -e "$scratch/target-profile"
fi

# 10. Cargo's -r counts as --release, so the release library is the one packaged;
# a target directory passed to Cargo is rejected. Without cargo-ndk on PATH the
# script stops right after reporting the profile, before building.
if PATH=/usr/bin:/bin bash "$build_script" --abi x86_64 -- -r > "$scratch/short-release.log" 2>&1; then
    fail 'the -r run stops at the missing cargo-ndk'
else
    check 'Cargo -r selects the release library' grep -q '(release) for x86_64' "$scratch/short-release.log"
fi
if CARGO_TARGET_DIR="$scratch/target-dir-arg" bash "$build_script" --abi x86_64 \
    -- --target-dir "$scratch/elsewhere" > "$scratch/target-dir.log" 2>&1; then
    fail 'a Cargo --target-dir is rejected'
else
    check 'a Cargo --target-dir is rejected with a reason' grep -q 'set CARGO_TARGET_DIR instead' "$scratch/target-dir.log"
    check 'a Cargo --target-dir fails before building' test ! -e "$scratch/elsewhere"
fi

if (( failures > 0 )); then
    printf '%d check(s) failed\n' "$failures"
    exit 1
fi
echo 'All Android build checks passed'
