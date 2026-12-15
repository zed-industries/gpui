#!/usr/bin/env bash
# Builds the GPUI Android example into a signed debug APK without Gradle and,
# with --install, installs and launches it on the device `adb` sees.
#
# Needs: ANDROID_HOME (SDK with platforms/android-* and build-tools/*), an NDK
# (ANDROID_NDK_HOME or $ANDROID_HOME/ndk/*), cargo-ndk and a JDK (javac, jar, keytool).
set -euo pipefail

usage() {
    cat <<'USAGE'
Usage: build-emulator.sh [--abi x86_64|arm64-v8a]... [--release] [--install] [--output-dir DIR] [-- <cargo args>]

  --abi      ABI to build; repeat for several. Default: the host's (arm64-v8a or x86_64).
  --release  Build the native library with Cargo's release profile.
  --install  Install with `adb install -r` and launch the example.
  --output-dir  Where the APK and debug key go. Default: target/gpui-android-example.

Cargo args after -- go to `cargo build`. Only the dev and release profiles are
supported, and the target directory comes from CARGO_TARGET_DIR, since the script
must find the built library.
USAGE
}

abis=()
profile_args=()
install=false
output_directory_arg=''
cargo_args=()
while (( $# > 0 )); do
    case "$1" in
        --abi)
            [[ $# -ge 2 ]] || { usage >&2; exit 2; }
            case "$2" in
                x86_64 | arm64-v8a) abis+=("$2") ;;
                *) echo "Unsupported ABI: $2 (use x86_64 or arm64-v8a)" >&2; exit 2 ;;
            esac
            shift 2
            ;;
        --release) profile_args=(--release); shift ;;
        --install) install=true; shift ;;
        --output-dir)
            [[ $# -ge 2 ]] || { usage >&2; exit 2; }
            output_directory_arg="$2"
            shift 2
            ;;
        -h | --help) usage; exit 0 ;;
        --) shift; cargo_args=("$@"); break ;;
        *) cargo_args+=("$1"); shift ;;
    esac
done
# The library is looked up in the profile's directory under the target directory,
# so both must be ones the script knows: --release or -r among the Cargo args
# counts as the script's own --release.
remaining_cargo_args=()
for argument in ${cargo_args[@]+"${cargo_args[@]}"}; do
    case "$argument" in
        --release | -r) profile_args=(--release) ;;
        --profile | --profile=*)
            echo 'build-emulator.sh: custom Cargo profiles are not supported; use --release' >&2
            exit 2
            ;;
        --target-dir | --target-dir=*)
            echo 'build-emulator.sh: set CARGO_TARGET_DIR instead of passing --target-dir' >&2
            exit 2
            ;;
        *) remaining_cargo_args+=("$argument") ;;
    esac
done
cargo_args=(${remaining_cargo_args[@]+"${remaining_cargo_args[@]}"})
profile_directory=debug
(( ${#profile_args[@]} > 0 )) && profile_directory=release
# Emulators run the host's architecture, so default to it.
if (( ${#abis[@]} == 0 )); then
    case "$(uname -m)" in
        arm64 | aarch64) abis=(arm64-v8a) ;;
        *) abis=(x86_64) ;;
    esac
fi

min_sdk=26
library_name='gpui_android_example'
package_id='dev.zed.gpui.example'
activity='dev.zed.gpui.GpuiActivity'

example_directory="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
# The Java host ships with the crate; the manifest is this example app's own.
crate_directory="$(cd "$example_directory/../.." && pwd -P)"
repository_root="$(cd "$crate_directory/../.." && pwd -P)"
manifest="$example_directory/app/AndroidManifest.xml"
target_directory="${CARGO_TARGET_DIR:-"$repository_root/target"}"
if [[ "$target_directory" != /* ]]; then
    target_directory="$repository_root/$target_directory"
fi
output_directory="${output_directory_arg:-"$target_directory/gpui-android-example"}"

echo "Building $library_name ($profile_directory) for ${abis[*]}"

# Check every tool before building anything, and name all that are missing.
sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
missing=()
for tool in cargo cargo-ndk zip; do
    command -v "$tool" > /dev/null 2>&1 || missing+=("$tool")
done
# macOS puts placeholder JDK tools in /usr/bin that fail without a JDK, so run them.
# A JDK named by JAVA_HOME wins over whatever is on PATH.
if [[ -n "${JAVA_HOME:-}" && -x "$JAVA_HOME/bin/javac" ]]; then
    PATH="$JAVA_HOME/bin:$PATH"
fi
javac -version > /dev/null 2>&1 || missing+=('javac (a JDK; set JAVA_HOME or put its bin on PATH)')
for tool in jar keytool; do
    command -v "$tool" > /dev/null 2>&1 && "$tool" --help > /dev/null 2>&1 || missing+=("$tool")
done
# Highest-versioned subdirectory, following symlinks; empty if there is none.
# Prints nothing, successfully, for an empty or missing directory, so the missing
# requirement is reported below rather than ending the script under `set -e`.
highest_version() {
    local entry
    for entry in "$1"/*/; do
        if [[ -d "$entry" ]]; then printf '%s\n' "${entry%/}"; fi
    done | sort -V | tail -1
}
platform='' build_tools='' ndk="${ANDROID_NDK_HOME:-}"
if [[ -z "$sdk" ]]; then
    missing+=('ANDROID_HOME (Android SDK)')
else
    platform="$(highest_version "$sdk/platforms")"
    build_tools="$(highest_version "$sdk/build-tools")"
    [[ -f "$platform/android.jar" ]] || missing+=("an SDK platform in $sdk/platforms")
    if [[ -z "$build_tools" ]]; then
        missing+=("SDK build-tools in $sdk/build-tools")
    else
        for tool in aapt2 d8 zipalign apksigner; do
            [[ -x "$build_tools/$tool" ]] || missing+=("$tool (in $build_tools)")
        done
        # 16 KiB page alignment (-P) arrived in build-tools 35.
        if [[ -x "$build_tools/zipalign" ]]; then
            zipalign_usage="$("$build_tools/zipalign" 2>&1 || true)"
            [[ "$zipalign_usage" == *'-P <pagesize_kb>'* ]] ||
                missing+=("zipalign with -P (build-tools 35 or later; found $build_tools)")
        fi
    fi
    [[ -n "$ndk" ]] || ndk="$(highest_version "$sdk/ndk")"
fi
llvm_strip=''
if [[ -n "$ndk" && -d "$ndk" ]]; then
    # A missing toolchain directory means llvm-strip is missing, not a script error.
    llvm_strip="$(find "$ndk/toolchains/llvm/prebuilt" -path '*/bin/llvm-strip' 2> /dev/null | head -1 || true)"
    [[ -n "$llvm_strip" ]] || missing+=("llvm-strip (in $ndk/toolchains/llvm/prebuilt)")
else
    missing+=('an NDK (ANDROID_NDK_HOME or $ANDROID_HOME/ndk)')
fi
if $install; then
    command -v adb > /dev/null 2>&1 || [[ -x "$sdk/platform-tools/adb" ]] || missing+=(adb)
fi
if (( ${#missing[@]} > 0 )); then
    printf 'Missing Android build requirements:\n' >&2
    printf '  - %s\n' "${missing[@]}" >&2
    exit 1
fi

android_jar="$platform/android.jar"

mkdir -p "$output_directory"
staging="$(mktemp -d "$output_directory/staging.XXXXXX")"
trap 'rm -rf "$staging"' EXIT

# 1. Native library, one directory per ABI under lib/. The APK gets a copy without
# DWARF; the unstripped library stays in target/ for symbolication.
target_args=()
for abi in "${abis[@]}"; do target_args+=(-t "$abi"); done
ANDROID_NDK_HOME="$ndk" CARGO_TARGET_DIR="$target_directory" \
    cargo ndk "${target_args[@]}" -P "$min_sdk" \
    build --manifest-path "$repository_root/Cargo.toml" -p gpui_platform_android \
    --example "$library_name" ${profile_args[@]+"${profile_args[@]}"} ${cargo_args[@]+"${cargo_args[@]}"}
for abi in "${abis[@]}"; do
    case "$abi" in
        x86_64) triple=x86_64-linux-android ;;
        arm64-v8a) triple=aarch64-linux-android ;;
    esac
    mkdir -p "$staging/lib/$abi"
    "$llvm_strip" --strip-debug -o "$staging/lib/$abi/lib$library_name.so" \
        "$target_directory/$triple/$profile_directory/examples/lib$library_name.so"
done

# 2. Java host to DEX. The JDK's --release 11 API is a subset of what d8 desugars
# for API 26; Android classes come from android.jar.
java_sources=()
while IFS= read -r -d '' source; do java_sources+=("$source"); done \
    < <(find "$crate_directory/java" -name '*.java' -print0)
mkdir "$staging/classes" "$staging/dex"
javac --release 11 -Xlint:all -Werror -classpath "$android_jar" -d "$staging/classes" "${java_sources[@]}"
jar --create --file "$staging/classes.jar" -C "$staging/classes" .
"$build_tools/d8" --release --min-api "$min_sdk" --lib "$android_jar" --output "$staging/dex" \
    "$staging/classes.jar"

# 3. Manifest and resources, then DEX (compressed) and native libraries (stored,
# so Android can map them straight from the APK).
"$build_tools/aapt2" link -I "$android_jar" --manifest "$manifest" \
    -o "$staging/unaligned.apk"
(cd "$staging/dex" && zip -q "$staging/unaligned.apk" classes*.dex)
(cd "$staging" && zip -q -0 -r "$staging/unaligned.apk" lib)

# 4. Align native libraries to 16 KiB pages (Android 15+), then sign with a debug key
# that is kept between builds so `adb install -r` can upgrade in place.
"$build_tools/zipalign" -P 16 -f 4 "$staging/unaligned.apk" "$staging/aligned.apk"
keystore="$output_directory/debug.keystore"
if [[ ! -f "$keystore" ]]; then
    keytool -genkeypair -keystore "$keystore" -storepass android -keypass android \
        -alias androiddebugkey -keyalg RSA -keysize 2048 -validity 10000 \
        -dname 'CN=Android Debug,O=Android,C=US' > /dev/null 2>&1
fi
apk="$output_directory/GPUIAndroidExample.apk"
"$build_tools/apksigner" sign --ks "$keystore" --ks-pass pass:android --key-pass pass:android \
    --out "$apk" "$staging/aligned.apk"
rm -f "$apk.idsig"

if $install; then
    adb_tool="$(command -v adb || echo "$sdk/platform-tools/adb")"
    "$adb_tool" install -r "$apk"
    "$adb_tool" shell am start -n "$package_id/$activity"
fi
printf 'Built Android app: %s\n' "$apk"
