use dispatch2::{DispatchQueue, DispatchQueueGlobalPriority, DispatchTime, GlobalQueueIdentifier};
use gpui::{
    ActivityGuard, BackgroundExecutor, ForegroundExecutor, ForegroundSession, PlatformDispatcher,
    Priority, RunnableVariant, ThreadPriority,
};
use gpui_util::ResultExt;
use mach2::{
    kern_return::KERN_SUCCESS,
    mach_time::mach_timebase_info_data_t,
    thread_policy::{
        THREAD_EXTENDED_POLICY, THREAD_EXTENDED_POLICY_COUNT, THREAD_PRECEDENCE_POLICY,
        THREAD_PRECEDENCE_POLICY_COUNT, THREAD_TIME_CONSTRAINT_POLICY,
        THREAD_TIME_CONSTRAINT_POLICY_COUNT, thread_extended_policy_data_t,
        thread_precedence_policy_data_t, thread_time_constraint_policy_data_t,
    },
};

use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_foundation::{NSActivityOptions, NSObjectProtocol, NSProcessInfo, NSString, NSThread};
use std::{
    cell::UnsafeCell,
    ffi::c_void,
    ptr::NonNull,
    rc::{Rc, Weak},
    sync::Arc,
    time::Duration,
};

struct AppleSessionSlot {
    session: UnsafeCell<Weak<ForegroundSession>>,
}

// SAFETY: `session` is initialized, read, and reset to `Weak::new()` exclusively
// on the main thread (`NSThread::isMainThread_class()`). Background threads only
// clone and drop `Arc<AppleSessionSlot>` without accessing `session`, and `!Send`
// `AppleForegroundSession` holds `Arc<AppleSessionSlot>` and resets `session` to
// `Weak::new()` (whose `Drop` touches no `Rc` allocation) on the main thread before
// any background thread can drop the final `Arc`.
unsafe impl Send for AppleSessionSlot {}
// SAFETY: See `Send` impl above.
unsafe impl Sync for AppleSessionSlot {}

/// Owns the main thread's foreground task session on macOS and iOS.
pub struct AppleForegroundSession {
    session: Rc<ForegroundSession>,
    slot: Arc<AppleSessionSlot>,
    executor: ForegroundExecutor,
}

impl AppleForegroundSession {
    pub fn new() -> Self {
        assert!(
            NSThread::isMainThread_class(),
            "AppleForegroundSession must be created on the main thread"
        );
        let dispatcher = Arc::new(AppleDispatcher::new());
        let slot = Arc::new(AppleSessionSlot {
            session: UnsafeCell::new(Weak::new()),
        });
        let session = Rc::new(ForegroundSession::new(dispatcher, {
            let slot = Arc::downgrade(&slot);
            move |_dispatch| {
                if let Some(slot) = slot.upgrade() {
                    let context = Arc::into_raw(slot) as *mut c_void;
                    // SAFETY: `context` came from `Arc::into_raw` and is reclaimed
                    // once by `turn_trampoline` on the main queue.
                    unsafe {
                        DispatchQueue::main().exec_async_f(context, turn_trampoline);
                    }
                }
            }
        }));
        // SAFETY: We asserted `NSThread::isMainThread_class()` above, and no
        // main-queue block can run concurrently while we are on the main thread.
        unsafe {
            *slot.session.get() = Rc::downgrade(&session);
        }
        let executor = session.executor();
        Self {
            session,
            slot,
            executor,
        }
    }

    pub fn executor(&self) -> &ForegroundExecutor {
        &self.executor
    }
}

impl Default for AppleForegroundSession {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AppleForegroundSession {
    fn drop(&mut self) {
        debug_assert!(NSThread::isMainThread_class());
        // SAFETY: `AppleForegroundSession` is `!Send` (owns `Rc<ForegroundSession>`)
        // and constructed on the main thread, so `Drop` runs on the main thread.
        // Resetting to `Weak::new()` releases the non-atomic weak count here before
        // `self.slot` drops.
        unsafe {
            *self.slot.session.get() = Weak::new();
        }
        self.session.close();
    }
}

#[doc(hidden)]
pub struct AppleDispatcher;

impl AppleDispatcher {
    #[doc(hidden)]
    pub fn new() -> Self {
        Self
    }

    #[doc(hidden)]
    pub fn background_executor() -> BackgroundExecutor {
        #[expect(
            deprecated,
            reason = "constructs a standalone background executor without a main-thread session"
        )]
        BackgroundExecutor::new(Arc::new(Self::new()))
    }
}

impl PlatformDispatcher for AppleDispatcher {
    fn is_main_thread(&self) -> bool {
        NSThread::isMainThread_class()
    }

    fn dispatch(&self, runnable: RunnableVariant, priority: Priority) {
        let context = runnable.into_raw().as_ptr() as *mut c_void;

        let queue_priority = match priority {
            #[allow(deprecated)]
            Priority::RealtimeAudio => unreachable!("realtime work uses a dedicated thread"),
            Priority::High => DispatchQueueGlobalPriority::High,
            Priority::Medium => DispatchQueueGlobalPriority::Default,
            Priority::Low => DispatchQueueGlobalPriority::Low,
        };

        unsafe {
            DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(queue_priority))
                .exec_async_f(context, trampoline);
        }
    }

    fn dispatch_after(&self, duration: Duration, runnable: RunnableVariant) {
        let context = runnable.into_raw().as_ptr() as *mut c_void;
        let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(
            DispatchQueueGlobalPriority::High,
        ));
        let when = DispatchTime::NOW.time(duration.as_nanos() as i64);
        unsafe {
            DispatchQueue::exec_after_f(when, &queue, context, trampoline);
        }
    }

    fn spawn_dedicated_thread(
        &self,
        name: String,
        priority: ThreadPriority,
        body: Box<dyn FnOnce() + Send>,
    ) -> anyhow::Result<()> {
        std::thread::Builder::new().name(name).spawn(move || {
            match priority {
                ThreadPriority::Normal => {}
                ThreadPriority::High => {
                    set_audio_thread_priority().log_err();
                }
                ThreadPriority::UserInteractive => {
                    set_qos(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE)
                }
                ThreadPriority::Utility => set_qos(libc::qos_class_t::QOS_CLASS_UTILITY),
            }
            body();
        })?;
        Ok(())
    }
}

pub struct AppleActivity {
    activity: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

// The activity token returned by NSProcessInfo is thread-safe
unsafe impl Send for AppleActivity {}

impl AppleActivity {
    /// Begin user-initiated work while allowing the system to sleep when idle.
    pub fn prevent_app_nap(reason: &str) -> ActivityGuard {
        Self::begin(
            reason,
            NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
        )
    }

    pub fn begin(reason: &str, options: NSActivityOptions) -> ActivityGuard {
        let activity = Self {
            activity: NSProcessInfo::processInfo()
                .beginActivityWithOptions_reason(options, &NSString::from_str(reason)),
        };
        ActivityGuard::new(move || drop(activity))
    }
}

impl Drop for AppleActivity {
    fn drop(&mut self) {
        unsafe { NSProcessInfo::processInfo().endActivity(&self.activity) };
    }
}

fn set_qos(qos: libc::qos_class_t) {
    // SAFETY: This changes only the calling thread's QoS with a valid relative priority.
    unsafe { libc::pthread_set_qos_class_self_np(qos, 0) };
}

fn set_audio_thread_priority() -> anyhow::Result<()> {
    // https://chromium.googlesource.com/chromium/chromium/+/master/base/threading/platform_thread_mac.mm#93

    // SAFETY: always safe to call
    let thread_id = unsafe { libc::pthread_self() };

    // SAFETY: thread_id is a valid thread id
    let thread_id = unsafe { libc::pthread_mach_thread_np(thread_id) };

    // Fixed priority thread
    let mut policy = thread_extended_policy_data_t { timeshare: 0 };

    // SAFETY: thread_id is a valid thread id
    // SAFETY: thread_extended_policy_data_t is passed as THREAD_EXTENDED_POLICY
    let result = unsafe {
        mach2::thread_policy::thread_policy_set(
            thread_id,
            THREAD_EXTENDED_POLICY,
            &mut policy as *mut _ as *mut _,
            THREAD_EXTENDED_POLICY_COUNT,
        )
    };

    if result != KERN_SUCCESS {
        anyhow::bail!("failed to set thread extended policy");
    }

    // relatively high priority
    let mut precedence = thread_precedence_policy_data_t { importance: 63 };

    // SAFETY: thread_id is a valid thread id
    // SAFETY: thread_precedence_policy_data_t is passed as THREAD_PRECEDENCE_POLICY
    let result = unsafe {
        mach2::thread_policy::thread_policy_set(
            thread_id,
            THREAD_PRECEDENCE_POLICY,
            &mut precedence as *mut _ as *mut _,
            THREAD_PRECEDENCE_POLICY_COUNT,
        )
    };

    if result != KERN_SUCCESS {
        anyhow::bail!("failed to set thread precedence policy");
    }

    const GUARANTEED_AUDIO_DUTY_CYCLE: f32 = 0.75;
    const MAX_AUDIO_DUTY_CYCLE: f32 = 0.85;

    // ~128 frames @ 44.1KHz
    const TIME_QUANTUM: f32 = 2.9;

    const AUDIO_TIME_NEEDED: f32 = GUARANTEED_AUDIO_DUTY_CYCLE * TIME_QUANTUM;
    const MAX_TIME_ALLOWED: f32 = MAX_AUDIO_DUTY_CYCLE * TIME_QUANTUM;

    let mut timebase_info = mach_timebase_info_data_t { numer: 0, denom: 0 };
    // SAFETY: timebase_info is a valid pointer to a mach_timebase_info_data_t struct
    unsafe { mach2::mach_time::mach_timebase_info(&mut timebase_info) };

    let ms_to_abs_time = ((timebase_info.denom as f32) / (timebase_info.numer as f32)) * 1000000f32;

    let mut time_constraints = thread_time_constraint_policy_data_t {
        period: (TIME_QUANTUM * ms_to_abs_time) as u32,
        computation: (AUDIO_TIME_NEEDED * ms_to_abs_time) as u32,
        constraint: (MAX_TIME_ALLOWED * ms_to_abs_time) as u32,
        preemptible: 0,
    };

    // SAFETY: thread_id is a valid thread id
    // SAFETY: thread_precedence_pthread_time_constraint_policy_data_t is passed as THREAD_TIME_CONSTRAINT_POLICY
    let result = unsafe {
        mach2::thread_policy::thread_policy_set(
            thread_id,
            THREAD_TIME_CONSTRAINT_POLICY,
            &mut time_constraints as *mut _ as *mut _,
            THREAD_TIME_CONSTRAINT_POLICY_COUNT,
        )
    };

    if result != KERN_SUCCESS {
        anyhow::bail!("failed to set thread time constraint policy");
    }

    Ok(())
}

extern "C" fn turn_trampoline(context: *mut c_void) {
    // SAFETY: `context` was created by `Arc::into_raw` in `AppleForegroundSession::new`,
    // and `DispatchQueue::main()` invokes this trampoline on the main thread.
    let slot = unsafe { Arc::from_raw(context as *const AppleSessionSlot) };
    debug_assert!(NSThread::isMainThread_class());
    // SAFETY: Running on the main thread; upgrading `Weak` avoids holding a
    // reference into `slot.session` while user code runs inside `session.turn()`.
    let session = unsafe { (*slot.session.get()).upgrade() };
    if let Some(session) = session {
        session.turn();
    }
}

extern "C" fn trampoline(context: *mut c_void) {
    // SAFETY: `context` came from `RunnableVariant::into_raw` in `dispatch` or `dispatch_after`.
    let runnable = unsafe { RunnableVariant::from_raw(NonNull::new_unchecked(context as *mut ())) };

    let location = runnable.metadata().location();
    let spawned = runnable.metadata().spawned();
    gpui::profiler::update_running_task(spawned, location);
    runnable.run();
    gpui::profiler::save_task_timing();
}

#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;

    #[test]
    fn dedicated_thread_sets_user_interactive_qos() {
        let background = AppleDispatcher::background_executor();
        let task =
            background.spawn_dedicated_with_priority(ThreadPriority::UserInteractive, |_| async {
                let mut qos = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
                let mut relative = 0;
                // SAFETY: Queries the current thread's own QoS class into valid locals.
                let status = unsafe {
                    libc::pthread_get_qos_class_np(libc::pthread_self(), &mut qos, &mut relative)
                };
                assert_eq!(status, 0);
                qos
            });
        let qos = futures::executor::block_on(task);
        assert!(matches!(qos, libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE));
    }
}
