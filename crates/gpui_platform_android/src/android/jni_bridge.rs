//! Native methods of `dev.zed.gpui.GpuiView`, registered from `JNI_OnLoad`.
//! Every method is called by the Java host on the Android main thread.

use super::{logging, platform, surface::ViewId, touch::Phase, window::NativeWindow};
use gpui::ApplicationHandle;
use jni::{
    JNIEnv, JavaVM, NativeMethod,
    objects::JObject,
    sys::{JNI_ERR, JNI_VERSION_1_6, jfloat, jint, jlong},
};
use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    sync::OnceLock,
};

const VIEW_CLASS: &str = "dev/zed/gpui/GpuiView";

static MAIN: OnceLock<fn() -> ApplicationHandle> = OnceLock::new();

thread_local! {
    // Already `const`; clippy misreads the os-key `thread_local!` expansion used on
    // Android, which has no native TLS.
    #[allow(clippy::missing_const_for_thread_local)]
    static SCALE_FACTOR: Cell<f32> = const { Cell::new(1.0) };
    // Already `const`; clippy misreads the os-key `thread_local!` expansion used on
    // Android, which has no native TLS.
    #[allow(clippy::missing_const_for_thread_local)]
    static APP: RefCell<Option<ApplicationHandle>> = const { RefCell::new(None) };
}

/// The display density the host view reported, as GPUI's scale factor.
pub(crate) fn scale_factor() -> f32 {
    SCALE_FACTOR.with(Cell::get)
}

/// Body of the `JNI_OnLoad` that [`crate::android_main`] generates.
///
/// # Safety
///
/// `vm` must be the `JavaVM` pointer that the Android runtime passed to this
/// library's `JNI_OnLoad`.
#[doc(hidden)]
pub unsafe fn on_load(vm: *mut c_void, main: fn() -> ApplicationHandle) -> i32 {
    logging::init_panic_hook();
    MAIN.set(main).ok();
    // SAFETY: the caller passes the runtime's JavaVM pointer.
    match unsafe { register(vm) } {
        Ok(()) => JNI_VERSION_1_6,
        Err(error) => {
            // No logger is installed yet (that happens after `main`), so write directly.
            logging::write(
                ndk_sys::android_LogPriority::ANDROID_LOG_ERROR.0 as std::ffi::c_int,
                &format!("could not register {VIEW_CLASS} native methods: {error:#}"),
            );
            JNI_ERR
        }
    }
}

/// # Safety
///
/// `vm` must be the runtime's `JavaVM` pointer, as for [`on_load`].
unsafe fn register(vm: *mut c_void) -> anyhow::Result<()> {
    // SAFETY: the caller passes the runtime's JavaVM pointer.
    let vm = unsafe { JavaVM::from_raw(vm.cast()) }?;
    let mut env = vm.get_env()?;
    let method = |name: &str, sig: &str, fn_ptr: *mut c_void| NativeMethod {
        name: name.into(),
        sig: sig.into(),
        fn_ptr,
    };
    env.register_native_methods(
        VIEW_CLASS,
        &[
            method("nativeInit", "(F)V", native_init as *mut c_void),
            method(
                "nativeSurfaceChanged",
                "(Landroid/view/Surface;FI)V",
                native_surface_changed as *mut c_void,
            ),
            method(
                "nativeSurfaceDestroyed",
                "(I)V",
                native_surface_destroyed as *mut c_void,
            ),
            method("nativeFrame", "(JI)V", native_frame as *mut c_void),
            method("nativeTouch", "(IIFFI)V", native_touch as *mut c_void),
        ],
    )?;
    Ok(())
}

extern "system" fn native_init(_env: JNIEnv<'_>, _view: JObject<'_>, scale_factor: jfloat) {
    SCALE_FACTOR.with(|cell| cell.set(scale_factor));
    if APP.with(|app| app.borrow().is_some()) {
        return; // Activity recreated: keep the running app.
    }
    let Some(main) = MAIN.get() else {
        logging::init_logger_unless_set();
        log::error!("nativeInit before JNI_OnLoad");
        return;
    };
    let handle = main();
    logging::init_logger_unless_set();
    APP.with(|app| *app.borrow_mut() = Some(handle));
}

extern "system" fn native_surface_changed(
    env: JNIEnv<'_>,
    _view: JObject<'_>,
    surface: JObject<'_>,
    scale_factor: jfloat,
    view_id: jint,
) {
    SCALE_FACTOR.with(|cell| cell.set(scale_factor));
    // SAFETY: `env` and `surface` are valid for this call; the result is an owned reference.
    let window = unsafe {
        ndk_sys::ANativeWindow_fromSurface(env.get_raw().cast(), surface.as_raw().cast())
    };
    let Some(window) = NativeWindow::from_owned(window) else {
        log::error!("ANativeWindow_fromSurface returned null");
        return;
    };
    platform::with_current(|state| state.surface_changed(ViewId(view_id), window, scale_factor));
}

extern "system" fn native_surface_destroyed(_env: JNIEnv<'_>, _view: JObject<'_>, view_id: jint) {
    platform::with_current(|state| state.surface_destroyed(ViewId(view_id)));
}

extern "system" fn native_frame(
    _env: JNIEnv<'_>,
    _view: JObject<'_>,
    _frame_time_nanos: jlong,
    view_id: jint,
) {
    platform::with_current(|state| state.frame(ViewId(view_id)));
}

extern "system" fn native_touch(
    _env: JNIEnv<'_>,
    _view: JObject<'_>,
    phase: jint,
    pointer_id: jint,
    x: jfloat,
    y: jfloat,
    view_id: jint,
) {
    let phase = Phase::from_code(phase);
    platform::with_current(|state| state.touch(ViewId(view_id), phase, pointer_id, x, y));
}
