use super::{
    CallbackSlot, events::dispatch_event, platform::AndroidPlatformState,
    window::AndroidWindowState,
};
use crate::lifecycle::{ActivityEvent, Lifecycle};
use android_activity::{AndroidApp, InputStatus, MainEvent, PollEvent};
use gpui::{AppLifecyclePhase, WindowVisibility};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

// NativeActivity can recreate the activity on a new android_main thread. Never
// expose a previous activity's looper to a different thread or retain it globally.
thread_local! {
    static CURRENT_ANDROID_APP: RefCell<Option<AndroidApp>> = RefCell::default();
}

/// Registers this thread's activity before calling `gpui_platform::application()`.
pub fn init_android_app(app: AndroidApp) {
    CURRENT_ANDROID_APP.set(Some(app));
}

/// Initializes the Android platform handle and runs a GPUI application entry point.
pub fn run_android_app(app: AndroidApp, entry: impl FnOnce()) {
    init_android_app(app);
    entry();
    CURRENT_ANDROID_APP.set(None);
}

pub(super) fn current_android_app() -> Option<AndroidApp> {
    CURRENT_ANDROID_APP.with_borrow(Clone::clone)
}

#[derive(Default)]
pub(super) struct AndroidApplicationState {
    app: Option<AndroidApp>,
    running: Cell<bool>,
    should_quit: Cell<bool>,
    pub(super) quit: CallbackSlot<Box<dyn FnMut()>>,
    pub(super) open_urls: CallbackSlot<Box<dyn FnMut(Vec<String>)>>,
    pub(super) app_lifecycle: CallbackSlot<Box<dyn FnMut(AppLifecyclePhase)>>,
    pub(super) memory_warning: CallbackSlot<Box<dyn FnMut()>>,
    pub(super) displays_changed: CallbackSlot<Box<dyn FnMut()>>,
    window: RefCell<Weak<AndroidWindowState>>,
    pub(super) lifecycle: Cell<Lifecycle>,
}

impl AndroidApplicationState {
    pub(super) fn new(app: Option<AndroidApp>) -> Self {
        Self {
            app,
            ..Default::default()
        }
    }

    pub(super) fn android_app(&self) -> Option<AndroidApp> {
        self.app.clone()
    }

    pub(super) fn register_window(&self, window: &Rc<AndroidWindowState>) {
        self.window.replace(Rc::downgrade(window));
    }

    pub(super) fn unregister_window(&self) {
        self.window.take();
    }

    pub(super) fn window(&self) -> Option<Rc<AndroidWindowState>> {
        self.window.borrow().upgrade()
    }

    pub(super) fn request_quit(&self) {
        self.should_quit.set(true);
    }

    fn notify_app_lifecycle(&self, event: ActivityEvent) {
        let mut lifecycle = self.lifecycle.get();
        let phase = lifecycle.apply(event);
        self.lifecycle.set(lifecycle);
        if let Some(window) = self.window() {
            window.notify_active_status_change(lifecycle.active());
            window.notify_visibility_change(if lifecycle.visible {
                WindowVisibility::Visible
            } else {
                WindowVisibility::Hidden
            });
        }
        if let Some(phase) = phase {
            self.app_lifecycle.with(|callback| callback(phase));
        }
    }
}

enum Event {
    InitWindow,
    Redraw,
    Metrics,
    Config,
    Lifecycle(ActivityEvent),
    LowMemory,
    Input,
}

pub(super) fn run(platform: &Rc<AndroidPlatformState>, on_finish_launching: Box<dyn FnOnce()>) {
    let state = &platform.application;
    let app = state
        .app
        .as_ref()
        .expect("init_android_app must be called before Application::run on Android");
    assert!(
        !state.running.replace(true),
        "the Android application is already running"
    );
    let mut launch = Some(on_finish_launching);
    if app.native_window().is_some()
        && let Some(callback) = launch.take()
    {
        callback();
    }

    while !state.should_quit.get() {
        let timeout = state.window().and_then(|window| window.frame_timeout());
        // Only surface teardown must happen inside poll_events. Dispatch GPUI
        // callbacks after android-activity releases its locks and acknowledges
        // the command. Resume borrows a state loader, so retain only its phase.
        let mut event = None;
        app.poll_events(timeout, |poll| {
            let PollEvent::Main(main) = poll else { return };
            event = match main {
                MainEvent::InitWindow { .. } => Some(Event::InitWindow),
                MainEvent::TerminateWindow { .. } => {
                    if let Some(window) = state.window() {
                        window.detach_native_window();
                    }
                    None
                }
                MainEvent::RedrawNeeded { .. } => Some(Event::Redraw),
                MainEvent::WindowResized { .. }
                | MainEvent::ContentRectChanged { .. }
                | MainEvent::InsetsChanged { .. } => Some(Event::Metrics),
                MainEvent::ConfigChanged { .. } => Some(Event::Config),
                MainEvent::GainedFocus => Some(Event::Lifecycle(ActivityEvent::Focus(true))),
                MainEvent::LostFocus => Some(Event::Lifecycle(ActivityEvent::Focus(false))),
                MainEvent::Start => Some(Event::Lifecycle(ActivityEvent::Start)),
                MainEvent::Resume { .. } => Some(Event::Lifecycle(ActivityEvent::Resume)),
                MainEvent::Pause => Some(Event::Lifecycle(ActivityEvent::Pause)),
                MainEvent::Stop => Some(Event::Lifecycle(ActivityEvent::Stop)),
                MainEvent::LowMemory => Some(Event::LowMemory),
                MainEvent::Destroy => Some(Event::Lifecycle(ActivityEvent::Destroy)),
                MainEvent::InputAvailable => Some(Event::Input),
                _ => None,
            };
        });
        match event {
            Some(Event::InitWindow) => {
                if let Some(native_window) = app.native_window() {
                    if let Some(callback) = launch.take() {
                        callback();
                    } else if let Some(window) = state.window() {
                        window.attach_native_window(native_window);
                    }
                }
            }
            Some(Event::Redraw) => {
                if let Some(window) = state.window() {
                    window.redraw();
                }
            }
            Some(Event::Metrics | Event::Config) => {
                if let Some(window) = state.window() {
                    window.update_metrics();
                    if matches!(event, Some(Event::Config)) {
                        window.notify_appearance_changed(platform.window_appearance_from_app());
                    }
                }
                state.displays_changed.with(|callback| callback());
            }
            Some(Event::Lifecycle(event)) => {
                state.notify_app_lifecycle(event);
                if matches!(event, ActivityEvent::Destroy) {
                    break;
                }
            }
            Some(Event::LowMemory) => {
                state.memory_warning.with(|callback| callback());
            }
            Some(Event::Input) => drain_input_events(app, state),
            None => {}
        }
        if !state.should_quit.get() {
            platform.dispatcher.run_ready_main_tasks();
        }
        if !state.should_quit.get()
            && let Some(window) = state.window()
        {
            window.request_frame();
        }
    }
    // Both App::quit and Activity destruction must run GPUI shutdown, outside
    // the application borrow held by the callback which requested the quit.
    if let Some(mut callback) = state.quit.take() {
        callback();
    }
}

fn drain_input_events(app: &AndroidApp, state: &AndroidApplicationState) {
    let Ok(mut iter) = app.input_events_iter() else {
        return;
    };
    while !state.should_quit.get()
        && iter.next(|event| {
            if let Some(window) = state.window()
                && window.is_active()
                && dispatch_event(app, event, window.scale_factor(), |input| {
                    window.deliver_input(input)
                })
            {
                InputStatus::Handled
            } else {
                InputStatus::Unhandled
            }
        })
    {}
}
