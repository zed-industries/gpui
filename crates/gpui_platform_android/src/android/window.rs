//! A single full-screen GPUI window drawn with wgpu into the host view's
//! `ANativeWindow`.

use super::{
    backoff::Backoff,
    display::AndroidDisplay,
    surface::{Attach, SurfaceState},
    touch::{Phase, Position, TouchIds},
};
use futures::channel::oneshot;
use gpui::{
    AnyWindowHandle, Bounds, Capslock, DevicePixels, DispatchEventResult, Modifiers, Pixels,
    PlatformAtlas, PlatformDisplay, PlatformInput, PlatformInputHandler, PlatformWindow, Point,
    PromptButton, PromptLevel, RequestFrameOptions, Scene, Size, TouchEvent, TouchId, TouchPhase,
    WindowAppearance, WindowBackgroundAppearance, WindowBounds, WindowControlArea,
    WindowVisibility, px,
};
use gpui_renderer_wgpu::{GpuContext, WgpuRenderer, WgpuSurfaceConfig, wgpu};
use raw_window_handle as rwh;
use std::{
    cell::{Cell, RefCell},
    ptr::NonNull,
    rc::Rc,
    sync::Arc,
    time::Instant,
};

/// An owned reference to an `ANativeWindow`.
#[derive(Debug)]
pub(crate) struct NativeWindow(NonNull<ndk_sys::ANativeWindow>);

// SAFETY: ANativeWindow is reference counted and safe to use from any thread.
unsafe impl Send for NativeWindow {}
// SAFETY: as above.
unsafe impl Sync for NativeWindow {}

impl NativeWindow {
    /// Takes ownership of a reference returned by `ANativeWindow_fromSurface`.
    pub(crate) fn from_owned(window: *mut ndk_sys::ANativeWindow) -> Option<Self> {
        NonNull::new(window).map(Self)
    }

    pub(crate) fn ptr(&self) -> *mut ndk_sys::ANativeWindow {
        self.0.as_ptr()
    }

    /// The buffer size in physical pixels.
    pub(crate) fn size(&self) -> Size<DevicePixels> {
        // SAFETY: the window is valid while we hold a reference.
        unsafe {
            Size {
                width: DevicePixels(ndk_sys::ANativeWindow_getWidth(self.ptr())),
                height: DevicePixels(ndk_sys::ANativeWindow_getHeight(self.ptr())),
            }
        }
    }
}

impl Clone for NativeWindow {
    fn clone(&self) -> Self {
        // SAFETY: the window is valid; acquire takes a new reference for the clone.
        unsafe { ndk_sys::ANativeWindow_acquire(self.ptr()) };
        Self(self.0)
    }
}

impl Drop for NativeWindow {
    fn drop(&mut self) {
        // SAFETY: releases the reference this value owns.
        unsafe { ndk_sys::ANativeWindow_release(self.ptr()) };
    }
}

impl rwh::HasWindowHandle for NativeWindow {
    fn window_handle(&self) -> Result<rwh::WindowHandle<'_>, rwh::HandleError> {
        let raw = rwh::AndroidNdkWindowHandle::new(self.0.cast());
        // SAFETY: the handle borrows `self`, which keeps the window alive.
        Ok(unsafe { rwh::WindowHandle::borrow_raw(raw.into()) })
    }
}

impl rwh::HasDisplayHandle for NativeWindow {
    fn display_handle(&self) -> Result<rwh::DisplayHandle<'_>, rwh::HandleError> {
        Ok(rwh::DisplayHandle::android())
    }
}

#[derive(Default)]
struct Callbacks {
    request_frame: Option<Box<dyn FnMut(RequestFrameOptions)>>,
    input: Option<Box<dyn FnMut(PlatformInput) -> DispatchEventResult>>,
    active_status_change: Option<Box<dyn FnMut(bool)>>,
    visibility_change: Option<Box<dyn FnMut(WindowVisibility)>>,
    resize: Option<Box<dyn FnMut(Size<Pixels>, f32)>>,
}

pub(crate) struct WindowInner {
    _handle: AnyWindowHandle,
    display: Rc<AndroidDisplay>,
    gpu_context: GpuContext,
    native: RefCell<NativeWindow>,
    /// The size of the surface last attached, read when Android reported it.
    /// Kept rather than queried, because a destroyed surface reports a negative
    /// error code as its size.
    size: Cell<Size<DevicePixels>>,
    renderer: RefCell<WgpuRenderer>,
    scale_factor: Cell<f32>,
    visibility: Cell<WindowVisibility>,
    surface: RefCell<SurfaceState>,
    /// GPU state was rebuilt (device loss) or cleared; the next frame must repaint everything.
    force_render: Cell<bool>,
    recovery: RefCell<Backoff>,
    /// Spaces out attempts to attach a surface after attaching it failed.
    attach_retry: RefCell<Backoff>,
    input_handler: RefCell<Option<PlatformInputHandler>>,
    callbacks: RefCell<Callbacks>,
    touches: RefCell<TouchIds>,
}

pub(crate) struct AndroidWindow(pub(crate) Rc<WindowInner>);

/// The first surface's configuration. Mailbox keeps `get_current_texture` from
/// blocking across lifecycle changes; `WgpuRenderer::new` falls back to Fifo where
/// the device lacks it.
fn surface_config(size: Size<DevicePixels>) -> WgpuSurfaceConfig {
    WgpuSurfaceConfig {
        size,
        transparent: false,
        preferred_present_mode: Some(wgpu::PresentMode::Mailbox),
    }
}

/// A later surface's configuration. `replace_surface` applies a preferred present
/// mode without checking the device supports it, so none is given and the renderer
/// keeps the mode `WgpuRenderer::new` negotiated for the first surface.
fn replacement_surface_config(size: Size<DevicePixels>) -> WgpuSurfaceConfig {
    WgpuSurfaceConfig {
        preferred_present_mode: None,
        ..surface_config(size)
    }
}

impl AndroidWindow {
    pub(crate) fn new(
        handle: AnyWindowHandle,
        native: NativeWindow,
        scale_factor: f32,
        display: Rc<AndroidDisplay>,
        gpu_context: GpuContext,
    ) -> anyhow::Result<Self> {
        let renderer = WgpuRenderer::new(
            gpu_context.clone(),
            &native,
            surface_config(native.size()),
            None,
        )?;
        Ok(Self(Rc::new(WindowInner {
            _handle: handle,
            display,
            gpu_context,
            size: Cell::new(native.size()),
            native: RefCell::new(native),
            renderer: RefCell::new(renderer),
            scale_factor: Cell::new(scale_factor),
            visibility: Cell::new(WindowVisibility::Visible),
            surface: RefCell::new(SurfaceState::default()),
            force_render: Cell::new(false),
            recovery: RefCell::new(Backoff::default()),
            attach_retry: RefCell::new(Backoff::default()),
            input_handler: RefCell::new(None),
            callbacks: RefCell::new(Callbacks::default()),
            touches: RefCell::new(TouchIds::default()),
        })))
    }
}

/// Takes a callback out of its slot, calls it, and puts it back unless it was replaced,
/// so a callback that re-enters the window does not hit a borrowed `RefCell`.
macro_rules! with_callback {
    ($inner:expr, $field:ident, |$callback:ident| $body:expr) => {{
        let taken = $inner.callbacks.borrow_mut().$field.take();
        taken.map(|mut $callback| {
            let result = $body;
            let mut callbacks = $inner.callbacks.borrow_mut();
            if callbacks.$field.is_none() {
                callbacks.$field = Some($callback);
            }
            result
        })
    }};
}

impl WindowInner {
    fn logical_size(&self) -> Size<Pixels> {
        let size = self.size.get();
        let scale = self.scale_factor.get();
        Size {
            width: px(size.width.0 as f32 / scale),
            height: px(size.height.0 as f32 / scale),
        }
    }

    /// The host view has a (possibly new) surface of the given size.
    pub(crate) fn surface_changed(&self, native: NativeWindow, scale_factor: f32) {
        self.scale_factor.set(scale_factor);
        let size = native.size();
        self.size.set(size);
        let same_window = self.native.borrow().ptr() == native.ptr();
        let attach = self.surface.borrow().attach(same_window);
        if attach == Attach::Resize {
            self.renderer.borrow_mut().update_drawable_size(size);
        } else {
            *self.native.borrow_mut() = native;
            *self.attach_retry.borrow_mut() = Backoff::default();
            self.attach_surface(Instant::now());
        }
        let logical = self.logical_size();
        with_callback!(self, resize, |callback| callback(logical, scale_factor));
        let visibility = if self.surface.borrow().is_live() {
            WindowVisibility::Visible
        } else {
            WindowVisibility::Hidden
        };
        self.set_visibility(visibility);
    }

    /// Attaches `self.native` to the renderer as a new surface, recording the outcome.
    fn attach_surface(&self, now: Instant) {
        let native = self.native.borrow().clone();
        let size = self.size.get();
        let replaced = if self.renderer.borrow().device_lost() {
            // A failed recovery released the renderer and the shared context, so
            // `replace_surface` cannot work: recover onto the new surface instead.
            let mut renderer = self.renderer.borrow_mut();
            renderer.recover(&native).map(|()| {
                renderer.update_drawable_size(size);
                self.recovery.borrow_mut().succeeded();
                self.force_render.set(true);
            })
        } else {
            let instance = self
                .gpu_context
                .borrow()
                .as_ref()
                .map(|context| context.instance.clone());
            instance
                .ok_or_else(|| anyhow::anyhow!("no wgpu context"))
                .and_then(|instance| {
                    self.renderer.borrow_mut().replace_surface(
                        &native,
                        replacement_surface_config(size),
                        &instance,
                    )
                })
        };
        let mut retry = self.attach_retry.borrow_mut();
        match &replaced {
            Ok(()) => retry.succeeded(),
            Err(error) => {
                // The renderer may still hold the previous view's surface, which
                // Android is about to destroy: stop drawing into it.
                self.renderer.borrow_mut().unconfigure_surface();
                retry.failed(now);
                log::error!("could not attach the Android surface, will retry: {error:#}");
            }
        }
        self.surface.borrow_mut().replaced(replaced.is_ok());
    }

    /// Retries a failed attach on the frame path, so the window recovers without
    /// waiting for Android's next surface change.
    fn retry_attach(&self) {
        let now = Instant::now();
        if !self.surface.borrow().needs_retry() || !self.attach_retry.borrow().ready(now) {
            return;
        }
        self.attach_surface(now);
        if self.surface.borrow().is_live() {
            self.force_render.set(true);
            self.set_visibility(WindowVisibility::Visible);
        }
    }

    /// The host view's surface is gone (backgrounded or rotating).
    pub(crate) fn surface_destroyed(&self) {
        self.renderer.borrow_mut().unconfigure_surface();
        self.surface.borrow_mut().lost();
        self.set_visibility(WindowVisibility::Hidden);
    }

    fn set_visibility(&self, visibility: WindowVisibility) {
        if self.visibility.replace(visibility) != visibility {
            with_callback!(self, visibility_change, |callback| callback(visibility));
            let active = visibility == WindowVisibility::Visible;
            with_callback!(self, active_status_change, |callback| callback(active));
        }
    }

    pub(crate) fn request_frame(&self) {
        self.retry_attach();
        if self.visibility.get() != WindowVisibility::Visible {
            return;
        }
        let options = RequestFrameOptions {
            force_render: self.force_render.replace(false),
            ..RequestFrameOptions::default()
        };
        with_callback!(self, request_frame, |callback| callback(options));
    }

    /// One pointer of an Android `MotionEvent`, in physical pixels.
    pub(crate) fn touch(&self, phase: Phase, pointer_id: i32, x: f32, y: f32) {
        let resolved = self.touches.borrow_mut().resolve(phase, pointer_id, (x, y));
        let Some(resolved) = resolved else {
            return;
        };
        if let Some((displaced, last_position)) = resolved.displaced {
            self.send_touch(displaced, TouchPhase::Cancelled, last_position);
        }
        let phase = match phase {
            Phase::Started => TouchPhase::Started,
            Phase::Moved => TouchPhase::Moved,
            Phase::Ended => TouchPhase::Ended,
            Phase::Cancelled => TouchPhase::Cancelled,
        };
        self.send_touch(resolved.id, phase, (x, y));
    }

    /// Cancels every touch in progress: another view now drives the window, so
    /// the old view's UP or CANCEL will not reach it.
    pub(crate) fn cancel_touches(&self) {
        let touches = self.touches.borrow_mut().cancel_all();
        for (id, last_position) in touches {
            self.send_touch(id, TouchPhase::Cancelled, last_position);
        }
    }

    fn send_touch(&self, id: u64, phase: TouchPhase, (x, y): Position) {
        let scale = self.scale_factor.get();
        let event = TouchEvent {
            id: TouchId(id),
            phase,
            position: Point::new(px(x / scale), px(y / scale)),
            ..TouchEvent::default()
        };
        with_callback!(self, input, |callback| callback(PlatformInput::Touch(
            event
        )));
    }
}

impl rwh::HasWindowHandle for AndroidWindow {
    /// Android can destroy or replace the window's surface at any time. While it is
    /// gone this returns `HandleError::Unavailable`, as raw-window-handle specifies
    /// for Android, and a handle must not be kept across a surface change: get a new
    /// one after each.
    fn window_handle(&self) -> Result<rwh::WindowHandle<'_>, rwh::HandleError> {
        if !self.0.surface.borrow().is_live() {
            return Err(rwh::HandleError::Unavailable);
        }
        let raw = rwh::AndroidNdkWindowHandle::new(self.0.native.borrow().0.cast());
        // SAFETY: the surface is live, and the window holds its ANativeWindow until
        // Android replaces it.
        Ok(unsafe { rwh::WindowHandle::borrow_raw(raw.into()) })
    }
}

impl rwh::HasDisplayHandle for AndroidWindow {
    fn display_handle(&self) -> Result<rwh::DisplayHandle<'_>, rwh::HandleError> {
        Ok(rwh::DisplayHandle::android())
    }
}

impl PlatformWindow for AndroidWindow {
    fn bounds(&self) -> Bounds<Pixels> {
        Bounds {
            origin: Point::default(),
            size: self.0.logical_size(),
        }
    }

    fn is_maximized(&self) -> bool {
        true
    }

    fn window_bounds(&self) -> WindowBounds {
        WindowBounds::Fullscreen(self.bounds())
    }

    fn content_size(&self) -> Size<Pixels> {
        self.0.logical_size()
    }

    fn resize(&mut self, _size: Size<Pixels>) {}

    fn scale_factor(&self) -> f32 {
        self.0.scale_factor.get()
    }

    fn appearance(&self) -> WindowAppearance {
        WindowAppearance::Light
    }

    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        Some(self.0.display.clone())
    }

    fn mouse_position(&self) -> Point<Pixels> {
        Point::default()
    }

    fn modifiers(&self) -> Modifiers {
        Modifiers::default()
    }

    fn capslock(&self) -> Capslock {
        Capslock::default()
    }

    fn set_input_handler(&mut self, input_handler: PlatformInputHandler) {
        *self.0.input_handler.borrow_mut() = Some(input_handler);
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.0.input_handler.borrow_mut().take()
    }

    fn prompt(
        &self,
        _level: PromptLevel,
        _msg: &str,
        _detail: Option<&str>,
        _answers: &[PromptButton],
    ) -> Option<oneshot::Receiver<usize>> {
        None
    }

    fn activate(&self) {}

    fn is_active(&self) -> bool {
        self.0.visibility.get() == WindowVisibility::Visible
    }

    fn visibility(&self) -> WindowVisibility {
        self.0.visibility.get()
    }

    fn is_hovered(&self) -> bool {
        false
    }

    fn background_appearance(&self) -> WindowBackgroundAppearance {
        WindowBackgroundAppearance::Opaque
    }

    fn set_title(&mut self, _title: &str) {}

    fn set_background_appearance(&self, _background_appearance: WindowBackgroundAppearance) {}

    fn minimize(&self) {}

    fn zoom(&self) {}

    fn toggle_fullscreen(&self) {}

    fn is_fullscreen(&self) -> bool {
        true
    }

    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        self.0.callbacks.borrow_mut().request_frame = Some(callback);
    }

    fn on_input(&self, callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {
        self.0.callbacks.borrow_mut().input = Some(callback);
    }

    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.0.callbacks.borrow_mut().active_status_change = Some(callback);
    }

    fn on_visibility_change(&self, callback: Box<dyn FnMut(WindowVisibility)>) {
        self.0.callbacks.borrow_mut().visibility_change = Some(callback);
    }

    fn on_hover_status_change(&self, _callback: Box<dyn FnMut(bool)>) {}

    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>) {
        self.0.callbacks.borrow_mut().resize = Some(callback);
    }

    fn on_moved(&self, _callback: Box<dyn FnMut()>) {}

    fn on_display_changed(&self, _callback: Box<dyn FnMut()>) {}

    fn on_should_close(&self, _callback: Box<dyn FnMut() -> bool>) {}

    fn on_hit_test_window_control(&self, _callback: Box<dyn FnMut() -> Option<WindowControlArea>>) {
    }

    /// The window lives as long as the process, so it never closes.
    fn on_close(&self, _callback: Box<dyn FnOnce()>) {}

    fn on_appearance_changed(&self, _callback: Box<dyn FnMut()>) {}

    fn draw(&self, scene: &Scene) {
        let mut renderer = self.0.renderer.borrow_mut();
        // Android loses the GPU device more often than desktops (GLES context loss, a
        // driver reset in the background). Rebuild it, as the Wayland backend does,
        // and repaint everything on the next frame. Failed attempts are spaced out,
        // since each one can block the main thread.
        if renderer.device_lost() {
            let now = Instant::now();
            let mut backoff = self.0.recovery.borrow_mut();
            if backoff.ready(now) {
                let native = self.0.native.borrow().clone();
                match renderer.recover(&native) {
                    Ok(()) => backoff.succeeded(),
                    Err(error) => {
                        backoff.failed(now);
                        log::warn!("GPU recovery failed, will retry: {error:#}");
                    }
                }
            }
            self.0.force_render.set(true);
            return;
        }
        renderer.draw(scene);
        if renderer.needs_redraw() {
            self.0.force_render.set(true);
        }
    }

    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.0.renderer.borrow().sprite_atlas().clone()
    }

    fn is_subpixel_rendering_supported(&self) -> bool {
        false
    }

    fn gpu_specs(&self) -> Option<gpui::GpuSpecs> {
        self.0.renderer.borrow().gpu_specs()
    }

    fn update_ime_position(&self, _bounds: Bounds<Pixels>) {}
}
