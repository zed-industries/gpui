//! GPUI's browser platform uses one document-owned canvas and supports one top-level window.
//! Browser WebGPU is preferred by default, with an automatic WebGL2 fallback. Applications can
//! force either backend with `WebBackendPreference`. Opening a second top-level window, or
//! reopening one after it closes, returns `WebWindowError`.

pub mod canvas_fallback;

pub use canvas_fallback::CanvasFontFallback;

#[cfg(target_family = "wasm")]
mod canvas_text;
#[cfg(any(target_family = "wasm", test))]
mod clipboard_image;
#[cfg(target_family = "wasm")]
mod dispatcher;
#[cfg(target_family = "wasm")]
mod display;
#[cfg(any(target_family = "wasm", test))]
mod event_translation;
#[cfg(target_family = "wasm")]
mod events;
#[cfg(any(target_family = "wasm", test))]
mod glyph_cache;
#[cfg(target_family = "wasm")]
mod http_client;
#[cfg(target_family = "wasm")]
mod ime_mirror;
#[cfg(target_family = "wasm")]
mod keyboard;
#[cfg(target_family = "wasm")]
mod logging;
#[cfg(target_family = "wasm")]
mod platform;
#[cfg(any(target_family = "wasm", test))]
mod run_replacements;
#[cfg(target_family = "wasm")]
mod text_system;
#[cfg(target_family = "wasm")]
mod viewport;
#[cfg(target_family = "wasm")]
mod window;

#[cfg(target_family = "wasm")]
pub use dispatcher::WebDispatcher;
#[cfg(target_family = "wasm")]
pub use display::WebDisplay;
#[cfg(target_family = "wasm")]
pub use gpui_renderer_wgpu::WebBackendPreference;
#[cfg(target_family = "wasm")]
pub use http_client::{FetchCredentials, FetchHttpClient};
#[cfg(target_family = "wasm")]
pub use keyboard::WebKeyboardLayout;
#[cfg(target_family = "wasm")]
pub use logging::init_logging;
#[cfg(target_family = "wasm")]
pub use platform::{WebPlatform, WebWindowError};
#[cfg(target_family = "wasm")]
pub use window::WebWindow;

/// Embeds a detached HTML element beneath the GPUI canvas.
///
/// Size the element to fill its host with CSS (`width:100%; height:100%`).
/// The browser targets it directly, including its descendants. Use `occlude()`
/// on GPUI overlays to intercept input. Only reserved key bindings run before
/// the browser handles keyboard input.
///
/// Give text over the element an opaque GPUI background or use grayscale
/// antialiasing. See [`gpui::NativeView::new`] for details.
///
/// # Errors
///
/// Fails if the window isn't a web window, the element already has a parent,
/// or the browser cannot mount it.
#[cfg(target_family = "wasm")]
pub fn native_view(
    element: web_sys::HtmlElement,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) -> anyhow::Result<gpui::NativeView> {
    anyhow::ensure!(
        window.is_platform_window::<WebWindow>(),
        "expected a web window"
    );
    anyhow::ensure!(
        element.parent_node().is_none(),
        "HTML element already has a parent"
    );
    // SAFETY: We checked the backend and the detached element lives through
    // the synchronous call. WebWindow clones the handle, not the pointer.
    unsafe { gpui::NativeView::new(std::ptr::NonNull::from(&element).cast(), window, cx) }
}
