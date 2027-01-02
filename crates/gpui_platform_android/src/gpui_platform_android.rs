#![cfg(target_os = "android")]
//! Native Android platform support for GPUI.
//!
//! This crate connects GPUI to Android through the NDK. It provides the app
//! entry point and main loop, the platform with its clipboard, URL and
//! appearance access, the task dispatcher that drives GPUI's executors on the
//! main thread and on background threads, the display model, and the mapping
//! from Android key codes to GPUI keystrokes.

mod android;

pub use android::{current_platform, init};
