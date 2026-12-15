//! `gpui::Platform` for Android. The Java host owns the main loop, so `run`
//! stores the launch callback and calls it once the host view has a surface.

use super::{
    dispatcher::AndroidDispatcher,
    display::AndroidDisplay,
    surface::{Destroyed, SurfaceOwner, ViewId},
    touch::Phase,
    window::{AndroidWindow, NativeWindow, WindowInner},
};
use anyhow::{Result, anyhow};
use futures::channel::oneshot;
use gpui::{
    AnyWindowHandle, ClipboardItem, CursorStyle, ForegroundExecutor, PathPromptOptions, Pixels,
    Platform, PlatformDisplay, PlatformKeyboardLayout, PlatformTextSystem, PlatformWindow, Size,
    Task, WindowAppearance, WindowParams, px,
};
use gpui_renderer_wgpu::{CosmicTextSystem, GpuContext};
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::Arc,
};

thread_local! {
    /// The process's platform, reachable from JNI callbacks on the main thread. Held
    /// for the life of the process, like the window: its looper registration and
    /// threads are never torn down, so it is created once and shared.
    // Already `const`; clippy misreads the os-key `thread_local!` expansion used on
    // Android, which has no native TLS.
    #[allow(clippy::missing_const_for_thread_local)]
    static CURRENT: RefCell<Option<Rc<PlatformState>>> = const { RefCell::new(None) };
}

/// Runs `f` with the current platform, if one has been created on this thread.
pub(crate) fn with_current(f: impl FnOnce(&Rc<PlatformState>)) {
    if let Some(state) = CURRENT.with(|current| current.borrow().clone()) {
        f(&state);
    }
}

pub struct AndroidPlatform(Rc<PlatformState>);

pub(crate) struct PlatformState {
    foreground_executor: ForegroundExecutor,
    text_system: Arc<dyn PlatformTextSystem>,
    gpu_context: GpuContext,
    display_size: Rc<Cell<Size<Pixels>>>,
    display: Rc<AndroidDisplay>,
    scale_factor: Cell<f32>,
    /// Views with a live surface, each with its surface and scale factor.
    surface_owner: RefCell<SurfaceOwner<(NativeWindow, f32)>>,
    launch: RefCell<Option<Box<dyn FnOnce()>>>,
    window: RefCell<Weak<WindowInner>>,
}

impl AndroidPlatform {
    /// Returns the process's platform, creating it on the first call. Must be called
    /// on the Android main thread. Later calls share the first platform, so they
    /// neither take the host view's callbacks over nor start more threads.
    pub fn new(scale_factor: f32) -> Result<Self> {
        if let Some(state) = CURRENT.with(|current| current.borrow().clone()) {
            return Ok(Self(state));
        }
        let dispatcher = Arc::new(AndroidDispatcher::new()?);
        let display_size = Rc::new(Cell::new(Size::default()));
        let state = Rc::new(PlatformState {
            foreground_executor: ForegroundExecutor::new(dispatcher),
            text_system: Arc::new(system_text_system()),
            gpu_context: GpuContext::default(),
            display: Rc::new(AndroidDisplay::new(display_size.clone())),
            display_size,
            scale_factor: Cell::new(scale_factor),
            surface_owner: RefCell::new(SurfaceOwner::default()),
            launch: RefCell::new(None),
            window: RefCell::new(Weak::new()),
        });
        CURRENT.with(|current| *current.borrow_mut() = Some(state.clone()));
        Ok(Self(state))
    }
}

/// Android has no fontconfig; load Roboto from the system font directory.
fn system_text_system() -> CosmicTextSystem {
    let started = std::time::Instant::now();
    let text_system = CosmicTextSystem::new_without_system_fonts("Roboto");
    let fonts: Vec<Cow<'static, [u8]>> = std::fs::read_dir("/system/fonts")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("Roboto") && name.ends_with(".ttf")
        })
        .filter_map(|entry| std::fs::read(entry.path()).ok())
        .map(Cow::Owned)
        .collect();
    log::info!(
        "loaded {} Roboto font files in {:?}",
        fonts.len(),
        started.elapsed()
    );
    if let Err(error) = text_system.add_fonts(fonts) {
        log::error!("could not load system fonts: {error:#}");
    }
    text_system
}

impl PlatformState {
    pub(crate) fn surface_changed(&self, view: ViewId, native: NativeWindow, scale_factor: f32) {
        let owner_changed = !self.surface_owner.borrow().owns(view);
        self.surface_owner
            .borrow_mut()
            .changed(view, (native.clone(), scale_factor));
        self.scale_factor.set(scale_factor);
        let size = native.size();
        log::debug!(
            "{view:?} surface {}x{} at scale {scale_factor}",
            size.width.0,
            size.height.0
        );
        self.display_size.set(Size {
            width: px(size.width.0 as f32 / scale_factor),
            height: px(size.height.0 as f32 / scale_factor),
        });
        let window = self.window.borrow().upgrade();
        if let Some(window) = window {
            if owner_changed {
                window.cancel_touches();
            }
            window.surface_changed(native, scale_factor);
            return;
        }
        // Take the callback out first: launching opens a window, which re-enters
        // this platform, and must not find `launch` still borrowed.
        let launch = self.launch.borrow_mut().take();
        if let Some(launch) = launch {
            launch();
        }
    }

    pub(crate) fn surface_destroyed(&self, view: ViewId) {
        let destroyed = self.surface_owner.borrow_mut().destroyed(view);
        let Destroyed::Owner { next } = destroyed else {
            log::debug!("ignoring surface loss of {view:?}, which no longer owns the window");
            return;
        };
        // Upgrade into a local first: the window runs app callbacks, which may
        // re-enter the platform and must not find `window` still borrowed.
        let window = self.window.borrow().upgrade();
        if let Some(window) = window {
            // The view no longer drives the window, so its later UP or CANCEL is
            // dropped: end its touches now.
            window.cancel_touches();
            window.surface_destroyed();
        }
        // Another view still shows a live surface, and Android will not report it
        // again: move the window there.
        if let Some((next_view, (native, scale_factor))) = next {
            log::debug!("{next_view:?} takes the window over from {view:?}");
            self.surface_changed(next_view, native, scale_factor);
        }
    }

    pub(crate) fn frame(&self, view: ViewId) {
        if !self.surface_owner.borrow().owns(view) {
            return;
        }
        let window = self.window.borrow().upgrade();
        if let Some(window) = window {
            window.request_frame();
        }
    }

    pub(crate) fn touch(&self, view: ViewId, phase: Phase, pointer_id: i32, x: f32, y: f32) {
        if !self.surface_owner.borrow().owns(view) {
            return;
        }
        let window = self.window.borrow().upgrade();
        if let Some(window) = window {
            window.touch(phase, pointer_id, x, y);
        }
    }
}

struct AndroidKeyboardLayout;

impl PlatformKeyboardLayout for AndroidKeyboardLayout {
    fn id(&self) -> &str {
        "android-default"
    }

    fn name(&self) -> &str {
        "Android Default"
    }
}

impl Platform for AndroidPlatform {
    fn platform_info(&self) -> gpui::PlatformInfo {
        gpui::PlatformInfo {
            os: gpui::OperatingSystem::Android,
            target: gpui::PlatformTarget::Native,
        }
    }

    fn foreground_executor(&self) -> ForegroundExecutor {
        self.0.foreground_executor.clone()
    }

    fn text_system(&self) -> Arc<dyn PlatformTextSystem> {
        self.0.text_system.clone()
    }

    fn run(&self, on_finish_launching: Box<dyn 'static + FnOnce()>) {
        if self.0.surface_owner.borrow().current().is_some() {
            on_finish_launching();
        } else {
            *self.0.launch.borrow_mut() = Some(on_finish_launching);
        }
    }

    fn quit(&self) {
        log::warn!("Android apps cannot quit themselves");
    }

    fn restart(&self, _binary_path: Option<PathBuf>, _arguments: Vec<std::ffi::OsString>) {}

    fn activate(&self, _ignoring_other_apps: bool) {}

    fn hide(&self) {}

    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        vec![self.0.display.clone()]
    }

    fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        Some(self.0.display.clone())
    }

    fn on_displays_changed(&self, _callback: Box<dyn FnMut()>) {}

    fn active_window(&self) -> Option<AnyWindowHandle> {
        None
    }

    fn open_window(
        &self,
        handle: AnyWindowHandle,
        _options: WindowParams,
    ) -> Result<Box<dyn PlatformWindow>> {
        anyhow::ensure!(
            self.0.window.borrow().upgrade().is_none(),
            "Android supports one window"
        );
        let native = self
            .0
            .surface_owner
            .borrow()
            .current()
            .map(|(native, _)| native.clone())
            .ok_or_else(|| anyhow!("the host view has no surface yet"))?;
        let window = AndroidWindow::new(
            handle,
            native,
            self.0.scale_factor.get(),
            self.0.display.clone(),
            self.0.gpu_context.clone(),
        )?;
        *self.0.window.borrow_mut() = Rc::downgrade(&window.0);
        Ok(Box::new(window))
    }

    fn window_appearance(&self) -> WindowAppearance {
        WindowAppearance::Light
    }

    fn open_url(&self, url: &str) {
        // Only the scheme: URLs can carry tokens, and logcat is readable by others.
        let scheme = url.split_once(':').map_or("", |(scheme, _)| scheme);
        log::warn!("open_url is not implemented on Android (scheme {scheme:?})");
    }

    fn on_open_urls(&self, _callback: Box<dyn FnMut(Vec<String>)>) {}

    fn register_url_scheme(&self, _url: &str) -> Task<Result<()>> {
        Task::ready(Ok(()))
    }

    fn prompt_for_paths(
        &self,
        _options: PathPromptOptions,
    ) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>> {
        let (tx, rx) = oneshot::channel();
        tx.send(Err(anyhow!("File picker not yet implemented for Android")))
            .ok();
        rx
    }

    fn prompt_for_new_path(
        &self,
        _directory: &Path,
        _suggested_name: Option<&str>,
    ) -> oneshot::Receiver<Result<Option<PathBuf>>> {
        let (tx, rx) = oneshot::channel();
        tx.send(Err(anyhow!("Save dialog not yet implemented for Android")))
            .ok();
        rx
    }

    fn reveal_path(&self, _path: &Path) {}

    fn open_with_system(&self, _path: &Path) {}

    fn on_quit(&self, _callback: Box<dyn FnMut() -> bool>) {}

    fn on_reopen(&self, _callback: Box<dyn FnMut()>) {}

    fn prevent_idle_sleep(&self, _reason: &str) -> Task<Result<gpui::ActivityGuard>> {
        Task::ready(Err(anyhow!(
            "Idle sleep prevention is not implemented for Android"
        )))
    }

    fn app_path(&self) -> Result<PathBuf> {
        Err(anyhow!("app_path is not available on Android"))
    }

    fn path_for_auxiliary_executable(&self, name: &str) -> Result<PathBuf> {
        Err(anyhow!(
            "auxiliary executables are not available on Android: {name}"
        ))
    }

    fn set_cursor_style(&self, _style: CursorStyle) {}

    fn hide_cursor_until_mouse_moves(&self) {}

    fn is_cursor_visible(&self) -> bool {
        false
    }

    fn should_auto_hide_scrollbars(&self) -> bool {
        true
    }

    fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        None
    }

    fn write_to_clipboard(&self, _item: ClipboardItem) {}

    fn write_credentials(&self, _url: &str, _username: &str, _password: &[u8]) -> Task<Result<()>> {
        Task::ready(Err(anyhow!("credentials are not implemented for Android")))
    }

    fn read_credentials(&self, _url: &str) -> Task<Result<Option<(String, Vec<u8>)>>> {
        Task::ready(Ok(None))
    }

    fn delete_credentials(&self, _url: &str) -> Task<Result<()>> {
        Task::ready(Ok(()))
    }

    fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
        Box::new(AndroidKeyboardLayout)
    }

    fn on_keyboard_layout_change(&self, _callback: Box<dyn FnMut()>) {}
}
