---
title: Migration Guide
description: Update your app for breaking changes in GPUI, with before and after examples.
---

# Migration Guide

Start with the [release notes](./release-notes.md) for each version
you're upgrading through. They cover simple fixes such as renames. For changes
that need more work, follow the steps below in release order, oldest first.

## Unreleased {#unreleased}

### Replace scoped background tasks {#scoped-background-tasks}

If you use `BackgroundExecutor::scoped` or `scoped_priority`, move owned
inputs into each task and await the task handles together. GPUI removes
`Scope` because forgetting the scope future could let tasks outlive data
they borrowed.

Before, each task could borrow a path from a `Vec<PathBuf>` and write its
result into a borrowed slot:

```rust
let mut sizes = vec![0; paths.len()];
executor
    .scoped(|scope| {
        for (path, size) in paths.iter().zip(&mut sizes) {
            scope.spawn(async move {
                *size = std::fs::metadata(path).expect("read file metadata").len();
            });
        }
    })
    .await;
```

After, return each size from the task. `join_all` from the `futures` crate
collects the results in input order, even if the tasks finish out of order:

```rust
let tasks = paths.into_iter().map(|path| {
    executor.spawn(async move {
        std::fs::metadata(path).expect("read file metadata").len()
    })
});
let sizes = futures::future::join_all(tasks).await;
```

If you still need `paths`, use `paths.iter().cloned()` instead of
`paths.into_iter()`. For `scoped_priority`, pass the priority to each task
with `executor.spawn_with_priority(priority, future)`.

Dropping the `join_all` future requests cancellation of its tasks but doesn't
wait for them to stop. If you need to know that all work has finished before
you release a resource, await the handles before releasing it.

### Parse font feature tags {#font-feature-tags}

If you build `FontFeatures` from settings, validate each tag when you read
the settings. Previously, invalid tags could prevent fonts from loading on
Linux and the web but pass unchecked on macOS and Windows.

Before, you could store a `String` directly:

```rust
let features = gpui::FontFeatures(std::sync::Arc::new(vec![(name, 1)]));
```

After, parse the name and report the error to the caller if it isn't four
ASCII letters or digits:

```rust
let tag = name.parse::<gpui::FontFeatureTag>()?;
let features = gpui::FontFeatures::new([(tag, 1)]);
```

For a fixed tag, use a constant such as `gpui::FontFeatureTag::CALT` or
`const LIGA: gpui::FontFeatureTag = gpui::FontFeatureTag::expect_valid(*b"liga");`.
Replace reads of `features.0` with `features.tag_value_list()`. Each pair
now contains a `FontFeatureTag` and a `u32`. Use `tag.as_ref()` for a `&str`
or format the tag with `Display`.

### Move screen capture into your app {#screen-capture}

GPUI no longer lists capture sources or streams frames. If you enabled
`screen-capture` but never used it, remove the feature from your dependencies.
For example, change this workspace dependency:

```toml
gpui = { workspace = true, features = ["screen-capture"] }
```

to:

```toml
gpui = { workspace = true }
```

Remove the feature from `gpui_platform`, `gpui_platform_macos`,
`gpui_platform_windows` and `gpui_platform_linux` wherever you enable it.
If you share screens, you also need to replace the capture implementation:

1. Choose a capture API for each platform you support, such as ScreenCaptureKit
   on macOS, `windows-capture` on Windows or `scap` on Linux.
2. Replace `App::is_screen_capture_supported` and `App::screen_capture_sources`
   with your provider's support check and source picker. Use its source and
   metadata types instead of `ScreenCaptureSource` and `SourceMetadata`.
3. Keep the provider's stream in your app and stop it when sharing ends.
   Replace `ScreenCaptureStream` and `ScreenCaptureFrame` with the provider's
   types. On macOS, you can still draw a `CVPixelBuffer` with `gpui::surface()`.
4. In tests, inject a fake provider instead of calling
   `TestAppContext::set_screen_capture_sources`. Supply your own test sources
   and streams in place of `TestScreenCaptureSource` and `TestScreenCaptureStream`.

For an example that keeps the previous implementation, see
[how Zed moved screen capture out of GPUI](https://github.com/zed-industries/zed/pull/68151).

### Apply the initial window state in your backend {#initial-window-state}

If you implement `Platform::open_window`, your backend now opens the window
in the requested state. Apps that use GPUI's built-in backends need no changes.

Before, your backend read `params.bounds` and `Window::new` applied the state
after `open_window` returned:

```rust
let window = create_window(params.bounds)?;
```

After, pass the restore bounds to your window constructor and apply the state
before returning the window. Here `create_window` stands for your backend's
constructor:

```rust
let window = create_window(params.window_bounds.get_bounds())?;
match params.window_bounds {
    gpui::WindowBounds::Windowed(_) => {}
    gpui::WindowBounds::Maximized(_) => window.zoom(),
    gpui::WindowBounds::Fullscreen(_) => window.toggle_fullscreen(),
}
```

If your native constructor already applies the requested state, skip the
toggle or you'll undo it. Check that leaving fullscreen or restoring a
maximized window returns it to the supplied bounds.
