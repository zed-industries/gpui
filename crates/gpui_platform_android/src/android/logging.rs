//! Sends `log` records and panics to logcat under the tag `gpui`.

use super::log_chunks::{MAX_ENTRY, chunks};
use std::ffi::{CString, c_int};

const TAG: &std::ffi::CStr = c"gpui";

struct Logcat;

impl log::Log for Logcat {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Info || metadata.target().starts_with("gpui")
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let priority = match record.level() {
            log::Level::Error => ndk_sys::android_LogPriority::ANDROID_LOG_ERROR,
            log::Level::Warn => ndk_sys::android_LogPriority::ANDROID_LOG_WARN,
            log::Level::Info => ndk_sys::android_LogPriority::ANDROID_LOG_INFO,
            log::Level::Debug => ndk_sys::android_LogPriority::ANDROID_LOG_DEBUG,
            log::Level::Trace => ndk_sys::android_LogPriority::ANDROID_LOG_VERBOSE,
        };
        // Logcat cuts each entry at about 4 KB; long records (an error chain, say)
        // go out in pieces rather than losing their end.
        let message = record.args().to_string();
        for chunk in chunks(&message, MAX_ENTRY) {
            write(priority.0 as c_int, chunk);
        }
    }

    fn flush(&self) {}
}

/// Writes one line to logcat, replacing interior NULs so the message is never dropped.
pub(crate) fn write(priority: c_int, message: &str) {
    let message = CString::new(message.replace('\0', "\\0")).unwrap_or_default();
    // SAFETY: both pointers are valid NUL-terminated strings for the duration of the call.
    unsafe { ndk_sys::__android_log_write(priority, TAG.as_ptr(), message.as_ptr()) };
}

/// Sends panics, with their whole backtrace, to logcat, then runs the previous hook.
/// Called from `JNI_OnLoad`, so a panic anywhere in the app is visible.
pub(crate) fn init_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = format!(
            "panic: {info}\n{}",
            std::backtrace::Backtrace::force_capture()
        );
        // One entry per line: logcat would cut a single entry at about 4 KB.
        for chunk in chunks(&message, MAX_ENTRY) {
            write(
                ndk_sys::android_LogPriority::ANDROID_LOG_FATAL.0 as c_int,
                chunk,
            );
        }
        previous(info);
    }));
}

/// Installs the logcat logger unless the app's `main` installed its own. Called
/// after `main` returns, so an app that sets up logging the way it does on other
/// platforms keeps its logger instead of failing with "logger already initialized".
pub(crate) fn init_logger_unless_set() {
    static LOGGER: Logcat = Logcat;
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(log::LevelFilter::Debug);
    }
}
