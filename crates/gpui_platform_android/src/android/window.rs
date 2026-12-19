//! Android Window implementation using `NativeWindow` and `WgpuRenderer`.

use super::{AndroidDisplay, CallbackSlot, platform::AndroidPlatformState};
use crate::frame::FrameState;
use android_activity::AndroidApp;
use anyhow::anyhow;
use gpui::{
    AnyWindowHandle, Bounds, Capslock, DevicePixels, DispatchEventResult, Edges, GpuSpecs,
    Modifiers, Pixels, PlatformAtlas, PlatformDisplay, PlatformInput, PlatformInputHandler,
    PlatformWindow, Point, PromptButton, PromptLevel, RequestFrameOptions, Scene, Size,
    TextInputStateChange, WindowAppearance, WindowBackgroundAppearance, WindowBounds,
    WindowControlArea, WindowInsets, WindowParams, WindowVisibility, px, size,
};
use gpui_renderer_wgpu::{GpuContext, WgpuRenderer, WgpuSurfaceConfig};
use ndk::native_window::NativeWindow;
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle,
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
struct RawAndroidWindow(NativeWindow);

impl HasWindowHandle for RawAndroidWindow {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        self.0.window_handle()
    }
}

impl HasDisplayHandle for RawAndroidWindow {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Ok(DisplayHandle::android())
    }
}

pub(crate) struct AndroidWindowState {
    handle: AnyWindowHandle,
    app: AndroidApp,
    gpu_context: GpuContext,
    renderer: RefCell<WgpuRenderer>,
    native_window: RefCell<Option<NativeWindow>>,
    display: RefCell<AndroidDisplay>,
    scale_factor: Cell<f32>,
    bounds: Cell<Bounds<Pixels>>,
    insets: RefCell<WindowInsets>,
    appearance: Cell<WindowAppearance>,
    active: Cell<bool>,
    visible: Cell<bool>,
    frames: RefCell<FrameState>,
    input_handler: CallbackSlot<PlatformInputHandler>,
    request_frame: CallbackSlot<Box<dyn FnMut(RequestFrameOptions)>>,
    input: CallbackSlot<Box<dyn FnMut(PlatformInput) -> DispatchEventResult>>,
    active_status_change: CallbackSlot<Box<dyn FnMut(bool)>>,
    visibility_change: CallbackSlot<Box<dyn FnMut(WindowVisibility)>>,
    hover_status_change: CallbackSlot<Box<dyn FnMut(bool)>>,
    resize: CallbackSlot<Box<dyn FnMut(Size<Pixels>, f32)>>,
    moved: CallbackSlot<Box<dyn FnMut()>>,
    display_changed: CallbackSlot<Box<dyn FnMut()>>,
    should_close: CallbackSlot<Box<dyn FnMut() -> bool>>,
    close: CallbackSlot<Box<dyn FnOnce()>>,
    appearance_changed: CallbackSlot<Box<dyn FnMut()>>,
    insets_changed: CallbackSlot<Box<dyn FnMut(WindowInsets)>>,
    platform: Weak<AndroidPlatformState>,
}

pub(crate) struct AndroidWindow(Rc<AndroidWindowState>);

impl AndroidWindow {
    pub(crate) fn new(
        handle: AnyWindowHandle,
        _options: WindowParams,
        platform: &Rc<AndroidPlatformState>,
    ) -> anyhow::Result<Self> {
        let app = platform
            .application
            .android_app()
            .ok_or_else(|| anyhow!("Android activity is unavailable"))?;
        let display = AndroidDisplay::from_app(Some(&app));
        let scale_factor = display.scale_factor();
        let bounds = display.bounds();
        let appearance = platform.window_appearance_from_app();

        let native_window = app
            .native_window()
            .ok_or_else(|| anyhow!("Android native window is unavailable"))?;
        let renderer = WgpuRenderer::new(
            platform.gpu_context.clone(),
            &RawAndroidWindow(native_window.clone()),
            Self::surface_config(&native_window),
            None,
        )?;
        let insets = compute_insets(&app, &native_window, scale_factor);

        let state = Rc::new(AndroidWindowState {
            handle,
            app,
            gpu_context: platform.gpu_context.clone(),
            renderer: RefCell::new(renderer),
            native_window: RefCell::new(Some(native_window)),
            display: RefCell::new(display),
            scale_factor: Cell::new(scale_factor),
            bounds: Cell::new(bounds),
            insets: RefCell::new(insets),
            appearance: Cell::new(appearance),
            active: Cell::new(platform.application.lifecycle.get().active()),
            visible: Cell::new(platform.application.lifecycle.get().visible),
            frames: RefCell::new(FrameState::default()),
            input_handler: CallbackSlot::default(),
            request_frame: CallbackSlot::default(),
            input: CallbackSlot::default(),
            active_status_change: CallbackSlot::default(),
            visibility_change: CallbackSlot::default(),
            hover_status_change: CallbackSlot::default(),
            resize: CallbackSlot::default(),
            moved: CallbackSlot::default(),
            display_changed: CallbackSlot::default(),
            should_close: CallbackSlot::default(),
            close: CallbackSlot::default(),
            appearance_changed: CallbackSlot::default(),
            insets_changed: CallbackSlot::default(),
            platform: Rc::downgrade(platform),
        });

        Ok(Self(state))
    }

    fn surface_config(native_window: &NativeWindow) -> WgpuSurfaceConfig {
        WgpuSurfaceConfig {
            size: size(
                DevicePixels(native_window.width().max(1)),
                DevicePixels(native_window.height().max(1)),
            ),
            transparent: false,
            // FIFO is supported even when a replacement surface lacks Mailbox.
            preferred_present_mode: None,
        }
    }

    pub(crate) fn register(&self) {
        if let Some(platform) = self.0.platform.upgrade() {
            platform.application.register_window(&self.0);
            self.0.redraw();
        }
    }
}

impl Drop for AndroidWindow {
    fn drop(&mut self) {
        if let Some(platform) = self.0.platform.upgrade() {
            platform.application.unregister_window();
        }
        if let Some(callback) = self.0.close.take() {
            callback();
        }
        self.0.detach_native_window();
    }
}

impl AndroidWindowState {
    pub(crate) fn handle(&self) -> AnyWindowHandle {
        self.handle
    }

    pub(crate) fn attach_native_window(&self, native_window: NativeWindow) {
        self.detach_native_window();
        let Some(instance) = self
            .gpu_context
            .borrow()
            .as_ref()
            .map(|ctx| ctx.instance.clone())
        else {
            log::error!("Cannot attach Android surface without a GPU context");
            return;
        };
        if let Err(err) = self.renderer.borrow_mut().replace_surface(
            &native_window,
            AndroidWindow::surface_config(&native_window),
            &instance,
        ) {
            log::error!("Failed to replace Android wgpu surface: {err:?}");
            return;
        }

        *self.native_window.borrow_mut() = Some(native_window);
        self.update_metrics();
        self.redraw();
    }

    pub(crate) fn detach_native_window(&self) {
        self.renderer.borrow_mut().unconfigure_surface();
        *self.native_window.borrow_mut() = None;
    }

    pub(crate) fn update_metrics(&self) {
        let Some(native_window) = self.native_window.borrow().clone() else {
            return;
        };
        let display = AndroidDisplay::from_app(Some(&self.app));
        let scale_factor = display.scale_factor();
        *self.display.borrow_mut() = display;
        let previous_scale = self.scale_factor.replace(scale_factor);

        let physical_width = native_window.width().max(1);
        let physical_height = native_window.height().max(1);
        let logical_size = size(
            px(physical_width as f32 / scale_factor),
            px(physical_height as f32 / scale_factor),
        );
        let new_bounds = Bounds {
            origin: Default::default(),
            size: logical_size,
        };

        self.renderer.borrow_mut().update_drawable_size(size(
            DevicePixels(physical_width),
            DevicePixels(physical_height),
        ));

        if self.bounds.get() != new_bounds || previous_scale != scale_factor {
            self.redraw();
            self.bounds.set(new_bounds);
            self.resize
                .with(|callback| callback(logical_size, scale_factor));
        }

        let new_insets = compute_insets(&self.app, &native_window, scale_factor);
        if *self.insets.borrow() != new_insets {
            *self.insets.borrow_mut() = new_insets.clone();
            self.insets_changed.with(|callback| callback(new_insets));
        }
    }

    fn drawable(&self) -> bool {
        self.visible.get() && self.native_window.borrow().is_some()
    }

    pub(super) fn is_active(&self) -> bool {
        self.active.get() && self.drawable()
    }

    pub(super) fn frame_timeout(&self) -> Option<Duration> {
        self.frames
            .borrow()
            .timeout(Instant::now(), self.drawable())
    }

    pub(super) fn redraw(&self) {
        self.frames.borrow_mut().redraw();
    }

    pub(super) fn request_frame(&self) {
        let options = self
            .frames
            .borrow_mut()
            .take(Instant::now(), self.drawable());
        if let Some(options) = options {
            self.request_frame.with(|callback| callback(options));
        }
    }

    pub(super) fn deliver_input(&self, input: PlatformInput) -> bool {
        self.input
            .with(|callback| {
                crate::input::dispatch(input, callback, |text| {
                    self.input_handler
                        .with(|handler| handler.replace_text_in_range(None, text))
                        .is_some()
                })
            })
            .unwrap_or(false)
    }

    pub(crate) fn notify_active_status_change(&self, active: bool) {
        if self.active.replace(active) == active {
            return;
        }
        self.active_status_change.with(|callback| callback(active));
    }

    pub(crate) fn notify_visibility_change(&self, visibility: WindowVisibility) {
        let visible = matches!(visibility, WindowVisibility::Visible);
        if self.visible.replace(visible) == visible {
            return;
        }
        if visible {
            self.redraw();
        }
        self.visibility_change.with(|callback| callback(visibility));
    }

    pub(crate) fn notify_appearance_changed(&self, appearance: WindowAppearance) {
        if self.appearance.get() != appearance {
            self.appearance.set(appearance);
            self.appearance_changed.with(|callback| callback());
        }
    }

    pub(crate) fn scale_factor(&self) -> f32 {
        self.scale_factor.get()
    }
}

fn compute_insets(
    app: &AndroidApp,
    native_window: &NativeWindow,
    scale_factor: f32,
) -> WindowInsets {
    let rect = app.content_rect();
    crate::metrics::content_insets(
        native_window.width().max(1),
        native_window.height().max(1),
        Edges {
            top: rect.top,
            left: rect.left,
            bottom: rect.bottom,
            right: rect.right,
        },
        scale_factor,
    )
}

impl HasWindowHandle for AndroidWindow {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let borrow = self.0.native_window.borrow();
        let Some(native_window) = borrow.as_ref() else {
            return Err(HandleError::Unavailable);
        };
        let raw = native_window.window_handle()?.as_raw();
        // SAFETY: the window owns the NDK reference. Detachment is confined to
        // the android_main poll loop, outside synchronous GPUI window updates.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

impl HasDisplayHandle for AndroidWindow {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Ok(DisplayHandle::android())
    }
}

impl PlatformWindow for AndroidWindow {
    fn bounds(&self) -> Bounds<Pixels> {
        self.0.bounds.get()
    }

    fn is_maximized(&self) -> bool {
        true
    }

    fn window_bounds(&self) -> WindowBounds {
        WindowBounds::Fullscreen(self.0.bounds.get())
    }

    fn content_size(&self) -> Size<Pixels> {
        self.0.bounds.get().size
    }

    fn resize(&mut self, _size: Size<Pixels>) {
        // Android windows are managed by the system and cannot be resized programmatically.
    }

    fn scale_factor(&self) -> f32 {
        self.0.scale_factor.get()
    }

    fn appearance(&self) -> WindowAppearance {
        self.0.appearance.get()
    }

    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        Some(Rc::new(self.0.display.borrow().clone()))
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
        self.0.input_handler.set(input_handler);
    }

    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.0.input_handler.take()
    }

    fn text_input_state_changed(&self, change: TextInputStateChange) {
        let app = &self.0.app;
        match change {
            TextInputStateChange::FocusGained => {
                app.show_soft_input(false);
            }
            TextInputStateChange::FocusLost => {
                app.hide_soft_input(false);
            }
            TextInputStateChange::SelectionChanged | TextInputStateChange::ContentChanged => {}
        }
    }

    fn prompt(
        &self,
        _level: PromptLevel,
        _msg: &str,
        _detail: Option<&str>,
        _answers: &[PromptButton],
    ) -> Option<futures::channel::oneshot::Receiver<usize>> {
        None
    }

    fn activate(&self) {
        // Only NativeActivity focus events can grant focus.
    }

    fn is_active(&self) -> bool {
        self.0.is_active()
    }

    fn is_hovered(&self) -> bool {
        false
    }

    fn set_title(&mut self, _title: &str) {}

    fn set_background_appearance(&self, _background_appearance: WindowBackgroundAppearance) {}

    fn minimize(&self) {}

    fn zoom(&self) {}

    fn toggle_fullscreen(&self) {}

    fn is_fullscreen(&self) -> bool {
        true
    }

    fn visibility(&self) -> WindowVisibility {
        if self.0.visible.get() {
            WindowVisibility::Visible
        } else {
            WindowVisibility::Hidden
        }
    }

    fn background_appearance(&self) -> WindowBackgroundAppearance {
        WindowBackgroundAppearance::Opaque
    }

    fn is_subpixel_rendering_supported(&self) -> bool {
        false
    }

    fn update_ime_position(&self, _bounds: Bounds<Pixels>) {}

    fn set_edited(&mut self, _edited: bool) {}

    fn show_character_palette(&self) {}

    fn on_request_frame(&self, callback: Box<dyn FnMut(RequestFrameOptions)>) {
        self.0.request_frame.set(callback);
    }

    fn schedule_frame(&self) {
        self.0.frames.borrow_mut().schedule();
    }

    fn frame_waker(&self) -> Option<Rc<dyn Fn()>> {
        let window = Rc::downgrade(&self.0);
        Some(Rc::new(move || {
            if let Some(window) = window.upgrade() {
                window.frames.borrow_mut().schedule();
            }
        }))
    }

    fn on_input(&self, callback: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {
        self.0.input.set(callback);
    }

    fn on_active_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.0.active_status_change.set(callback);
    }

    fn on_hover_status_change(&self, callback: Box<dyn FnMut(bool)>) {
        self.0.hover_status_change.set(callback);
    }

    fn on_visibility_change(&self, callback: Box<dyn FnMut(WindowVisibility)>) {
        self.0.visibility_change.set(callback);
    }

    fn on_resize(&self, callback: Box<dyn FnMut(Size<Pixels>, f32)>) {
        self.0.resize.set(callback);
    }

    fn on_moved(&self, callback: Box<dyn FnMut()>) {
        self.0.moved.set(callback);
    }

    fn on_should_close(&self, callback: Box<dyn FnMut() -> bool>) {
        self.0.should_close.set(callback);
    }

    fn on_hit_test_window_control(&self, _callback: Box<dyn FnMut() -> Option<WindowControlArea>>) {
    }

    fn on_close(&self, callback: Box<dyn FnOnce()>) {
        self.0.close.set(callback);
    }

    fn on_appearance_changed(&self, callback: Box<dyn FnMut()>) {
        self.0.appearance_changed.set(callback);
    }

    fn on_display_changed(&self, callback: Box<dyn FnMut()>) {
        self.0.display_changed.set(callback);
    }

    fn insets(&self) -> WindowInsets {
        self.0.insets.borrow().clone()
    }

    fn on_insets_changed(&self, callback: Box<dyn FnMut(WindowInsets)>) {
        self.0.insets_changed.set(callback);
    }

    fn draw(&self, scene: &Scene) {
        if self.0.drawable() {
            let mut renderer = self.0.renderer.borrow_mut();
            let presented = renderer.draw(scene);
            self.0
                .frames
                .borrow_mut()
                .presented(presented, renderer.needs_redraw());
        }
    }

    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.0.renderer.borrow().sprite_atlas().clone()
    }

    fn gpu_specs(&self) -> Option<GpuSpecs> {
        self.0.renderer.borrow().gpu_specs()
    }
}
