#!/usr/bin/env bash
# Compiles the Android Java host and checks that every `native` method it declares
# is registered by the Rust side with the same JNI signature, and the reverse.
#
# A mismatch compiles on both sides but makes JNI_OnLoad fail at runtime, so the
# app would not start. Needs a JDK and an SDK platform (ANDROID_HOME); no NDK.
set -euo pipefail

repository_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
crate_directory="$repository_root/crates/gpui_platform_android"
bridge="$crate_directory/src/android/jni_bridge.rs"
view_class='dev.zed.gpui.GpuiView'

sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
android_jar=''
if [[ -n "$sdk" ]]; then
    android_jar="$(find "$sdk/platforms" -maxdepth 2 -name android.jar 2> /dev/null | sort -V | tail -1 || true)"
fi
if [[ -z "$android_jar" ]]; then
    echo 'android-jni-check.sh: no SDK platform found; set ANDROID_HOME' >&2
    exit 1
fi

scratch="$(mktemp -d "${TMPDIR:-/tmp}/gpui-android-jni.XXXXXX")"
trap 'rm -rf "$scratch"' EXIT

java_sources=()
while IFS= read -r -d '' source; do java_sources+=("$source"); done \
    < <(find "$crate_directory/java" -name '*.java' -print0)
javac --release 11 -Xlint:all -Werror -classpath "$android_jar" -d "$scratch/classes" \
    "${java_sources[@]}"

# `javap -s` prints each method followed by its descriptor:
#   private native void nativeFrame(long, int);
#     descriptor: (JI)V
javap -s -p -classpath "$scratch/classes" "$view_class" | awk '
    / native / {
        name = $0
        sub(/\(.*/, "", name)
        sub(/.* /, "", name)
        native = 1
        next
    }
    native && /descriptor:/ { print name, $2; native = 0 }
' | sort > "$scratch/java.txt"

# The Rust table: method("name", "signature", ...), possibly split over lines by rustfmt.
tr '\n' ' ' < "$bridge" \
    | grep -oE 'method\([[:space:]]*"[A-Za-z0-9_]+",[[:space:]]*"[^"]+"' \
    | sed -E 's/method\([[:space:]]*"([^"]+)",[[:space:]]*"([^"]+)"/\1 \2/' \
    | sort > "$scratch/rust.txt"

if [[ ! -s "$scratch/java.txt" ]]; then
    echo "android-jni-check.sh: found no native methods in $view_class" >&2
    exit 1
fi
if ! diff -u --label 'GpuiView.java (native declarations)' --label 'jni_bridge.rs (registered)' \
    "$scratch/java.txt" "$scratch/rust.txt"; then
    echo 'android-jni-check.sh: the Java native methods and the Rust registrations differ' >&2
    exit 1
fi
echo "JNI signatures match ($(wc -l < "$scratch/java.txt" | tr -d ' ') native methods)"
