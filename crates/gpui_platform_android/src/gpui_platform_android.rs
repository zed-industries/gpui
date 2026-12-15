//! Native Android platform support for GPUI.
//!
//! This crate connects GPUI to an Android app. The Java host in `java/`
//! (`GpuiActivity` and `GpuiView`) owns the main loop and forwards surface,
//! frame and touch events over JNI; GPUI draws with wgpu into the view's
//! surface.
//!
//! An app library calls [`android_main!`] with a function that starts the app
//! through `gpui_platform::application()`, as on every other platform.

pub mod android;

#[cfg(target_os = "android")]
pub use android::{AndroidPlatform, current_platform, on_load};

/// Defines `JNI_OnLoad` for an app library. `$main` runs on the main thread
/// when the host view is created and returns the running application's handle.
///
/// Panics always go to logcat under the tag `gpui`. `$main` may install its own
/// `log` logger; if it does not, GPUI installs one that writes to logcat once
/// `$main` returns, so records logged while `$main` runs are not kept.
#[cfg(target_os = "android")]
#[macro_export]
macro_rules! android_main {
    ($main:path) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "system" fn JNI_OnLoad(
            vm: *mut ::std::ffi::c_void,
            _reserved: *mut ::std::ffi::c_void,
        ) -> i32 {
            // SAFETY: `vm` is the JavaVM pointer the runtime passes to JNI_OnLoad.
            unsafe { $crate::on_load(vm, $main) }
        }
    };
}
