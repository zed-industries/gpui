# gpui_platform_android

The experimental Android backend for [GPUI](https://gpui.rs). The app runs in a
`NativeActivity`, and [android-activity](https://crates.io/crates/android-activity)
delivers the activity's events. The window is drawn with wgpu on the activity's
surface.

The backend provides:

- The app's main loop, which runs GPUI's main-thread tasks, the activity's
  events and the window's frames.
- One window that fills the activity's surface. wgpu renders with Vulkan or
  OpenGL ES.
- The system fonts in `/system/fonts`, such as Roboto and Noto Sans.
- Touch input, hardware keys, and the Back key. Back goes to the app's back
  action when one is set, and to the system otherwise.
- The clipboard, opening URLs, the system light or dark appearance and displays.
- Insets and the soft keyboard, with the `GpuiActivity` described below.

The minimum API level is 26 (Android 8.0).

## GpuiActivity

`dev.zed.gpui.GpuiActivity`, in `java/`, is a small activity. It reports the
insets, shows and hides the soft keyboard, and applies the keyboard's text
edits to the focused field. It is the only Java code in the backend.

- Insets: the system bars, display cutouts and the keyboard's height. Without
  the activity the app gets no insets.
- The soft keyboard: showing and hiding it. Without the activity it does not
  show.
- Text typed with the soft keyboard. Without the activity the text never
  reaches the app.

A plain `NativeActivity` still renders, takes touch, hardware keys and the Back
key. The backend logs one warning at startup when the activity has no
`GpuiActivity` natives.

## Use the backend in an app

Build the app as a `cdylib`, and depend on `gpui_platform`,
`gpui_platform_android`, and `android-activity` with the `native-activity`
feature. The example also uses `log` and `android_logger` to write to logcat.
Export `android_main`, which calls `init` before it creates the platform. This
is the example's entry point. Only the log tag and the root view differ:

```rust
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_tag("gpui_android_example"),
    );
    gpui_platform_android::init(app);
    gpui_platform::application().run(|cx| {
        cx.open_window(WindowOptions::default(), |_, cx| {
            cx.new(|cx| RootView::new(cx))
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
```

In the app's manifest, name `dev.zed.gpui.GpuiActivity` as the activity, or a
subclass of it. Set `android.app.lib_name` to the library's name without `lib`
and `.so`, such as `android_example` for `libandroid_example.so`. Add
`java/dev/zed/gpui/GpuiActivity.java` to the app's Java sources, as the build
script does for the example.

## Build and run the example

`examples/android.rs` shows the insets, counts taps, toggles the soft keyboard
and has a text field that the keyboard edits. `examples/android/build-apk.sh`
builds it into a signed APK without Gradle. The script needs cargo-ndk, the
Android NDK, build-tools 31 or later, the `android-35` platform and a JDK 11 or
later. Its header lists the details.

```sh
rustup target add aarch64-linux-android
crates/gpui_platform_android/examples/android/build-apk.sh
adb install -r target/gpui-android-example/GPUIAndroidExample.apk
adb shell am start -n dev.zed.gpui.android_example/dev.zed.gpui.GpuiActivity
```

For an x86_64 emulator image, set `ANDROID_ABI=x86_64`, add the
`x86_64-linux-android` target, and pass `--release`. The emulator's Vulkan
driver crashes on the debug object names that wgpu sets in debug builds. Use
`adb -s <serial>` when more than one device is connected.

## Run the unit tests

Build the test binary with cargo-ndk. Then, with the NDK environment from
`cargo ndk-env`, ask cargo for the binary's path: it finds the build fresh and
prints it on the `Executable` line. Run the binary through the test runner,
which pushes it to the device and returns its exit status. The unit tests build
in debug, because they create no GPU device:

```sh
cargo ndk -t arm64-v8a -P 26 test -p gpui_platform_android --no-run
source <(cargo ndk-env -t arm64-v8a -P 26)
cargo test -p gpui_platform_android --target aarch64-linux-android --no-run
crates/gpui_platform_android/examples/android/test-runner.sh <path from the Executable line>
```

Set `ANDROID_SERIAL` to choose a device when more than one is connected.
`.github/scripts/android-emulator-smoke.sh` runs the example and these tests on
an emulator. The daily CI job runs it.

## Not supported yet

- Accessibility: no accessibility tree reaches TalkBack.
- File open and save dialogs.
- Credentials.
- Registering URL schemes at runtime. Declare the scheme in the manifest. The
  app does not receive opened URLs yet.
- More than one window. The activity has one window.
- Restarting the app, revealing a path, opening a file with another app, and
  keeping the screen awake.
- The keyboard inset on API 26 to 29. The window resizes for the keyboard there,
  so the keyboard reports no inset.

Parts of this backend are adapted from gpui-mobile by Balamurali Pandranki (https://github.com/itsbalamurali/gpui-mobile), used under its Apache-2.0 license option.
