//! Native Android platform support for GPUI.
//!
//! This crate connects GPUI to Android's `NativeActivity` (via `android-activity`)
//! and renders through `gpui_renderer_wgpu` (Vulkan/GLES) and `CosmicTextSystem`. It owns
//! Android application lifecycle, a single native window, content insets,
//! soft-keyboard visibility, and touch/key input delivery.

#[cfg(target_os = "android")]
pub mod android;

#[cfg(all(test, not(target_os = "android")))]
#[path = "android/dispatcher.rs"]
mod dispatcher;

#[cfg(any(test, target_os = "android"))]
mod frame;
#[cfg(any(test, target_os = "android"))]
mod input;
#[cfg(any(test, target_os = "android"))]
mod lifecycle;
#[cfg(any(test, target_os = "android"))]
mod metrics;
#[cfg(any(test, target_os = "android"))]
mod paths;

#[cfg(target_os = "android")]
pub use android::{
    AndroidApp, AndroidPlatform, current_platform, init_android_app, run_android_app,
};
