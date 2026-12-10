# GPUI Android example app

A `cdylib` smoke app: `NativeActivity` loads `libgpui_android_example.so`
and calls `android_main` (in `src/lib.rs`) via `android-activity`'s glue.

This is a standalone crate (its own `[workspace]`, like `hello_web`) because
`android-activity` apps must be built as `cdylib`s, which an `[[example]]`
binary target cannot be.

## Build

```sh
# NDK via: android sdk install ndk/29.0.14206865
cargo ndk -t aarch64-linux-android -o /tmp/gpui-android-arm64 build \
    --manifest-path crates/gpui_platform_android/examples/android-app/Cargo.toml
# -> /tmp/gpui-android-arm64/arm64-v8a/libgpui_android_example.so
```

## Package and run

Package the `.so` as `lib/<abi>/libgpui_android_example.so` in an APK whose
manifest declares `android.app.NativeActivity` with
`android.app.lib_name = "gpui_android_example"`, plus a stub `classes.dex`
(modern Android rejects APKs with no dex as "code is missing"). Then:

```sh
android install gpui-example.apk
adb shell am start -n org.gpui.example/android.app.NativeActivity
```
