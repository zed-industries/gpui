gpui_platform_android: `gpui_platform::current_platform` now selects an experimental
Android backend with one window per NativeActivity, wgpu rendering, CosmicText,
and touch and hardware keyboard input. Apps are `cdylib`s exporting `android_main`
for `android-activity`'s NativeActivity glue; see
`crates/gpui_platform_android/examples/android-app`.
