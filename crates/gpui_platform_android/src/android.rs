//! The Android backend. The JNI glue only builds for Android; the
//! platform-independent pieces build everywhere so their tests run on the host.

#[cfg(target_os = "android")]
mod dispatcher;
#[cfg(target_os = "android")]
mod display;
#[cfg(target_os = "android")]
mod jni_bridge;
#[cfg(target_os = "android")]
mod logging;
#[cfg(target_os = "android")]
mod platform;
#[cfg(target_os = "android")]
mod window;

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod backoff;
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod log_chunks;
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod main_pass;
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod surface;
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod timer_queue;
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod touch;

#[cfg(target_os = "android")]
pub use jni_bridge::on_load;
#[cfg(target_os = "android")]
pub use platform::AndroidPlatform;

/// Returns the native platform implementation for Android. Call it on the
/// main thread, from the function passed to [`crate::android_main!`].
///
/// There is one platform per process, because the host view's JNI callbacks
/// reach it through the main thread. Later calls, such as
/// `gpui_platform::background_executor()`, share it rather than creating a
/// second platform that would take those callbacks over.
#[cfg(target_os = "android")]
pub fn current_platform(_headless: bool) -> std::rc::Rc<dyn gpui::Platform> {
    std::rc::Rc::new(
        AndroidPlatform::new(jni_bridge::scale_factor())
            .expect("failed to initialize the Android platform (call it on the main thread)"),
    )
}
