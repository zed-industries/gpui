//! Runs GPUI's foreground tasks on the Android main thread's `ALooper` and
//! background tasks on a thread pool.

use super::{
    main_pass::{needs_wake, run_pass},
    timer_queue::{TimerQueue, deadline_after},
};
use gpui::{
    PlatformDispatcher, Priority, PriorityQueueReceiver, PriorityQueueSender, RunnableVariant,
    profiler,
};
use std::{
    ffi::{c_int, c_void},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

pub(crate) struct AndroidDispatcher {
    main_sender: PriorityQueueSender<RunnableVariant>,
    wake_write_fd: c_int,
    background_sender: PriorityQueueSender<RunnableVariant>,
    timers: Arc<Timers>,
    main_thread_id: thread::ThreadId,
}

/// Owned by the looper callback for the life of the process.
struct MainQueue {
    receiver: PriorityQueueReceiver<RunnableVariant>,
    wake_read_fd: c_int,
    wake_write_fd: c_int,
}

impl AndroidDispatcher {
    /// Must be called on the Android main thread, which has a looper.
    pub(crate) fn new() -> anyhow::Result<Self> {
        // SAFETY: returns the calling thread's looper or null.
        let looper = unsafe { ndk_sys::ALooper_forThread() };
        anyhow::ensure!(!looper.is_null(), "the calling thread has no ALooper");

        let mut fds = [0 as c_int; 2];
        // SAFETY: `fds` has room for the two descriptors pipe2 writes.
        let result = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) };
        anyhow::ensure!(
            result == 0,
            "pipe2 failed: {}",
            std::io::Error::last_os_error()
        );
        let [wake_read_fd, wake_write_fd] = fds;

        let (main_sender, receiver) = PriorityQueueReceiver::new();
        let queue = Box::into_raw(Box::new(MainQueue {
            receiver,
            wake_read_fd,
            wake_write_fd,
        }));
        // SAFETY: the looper is valid on this thread; `queue` is leaked so it outlives the
        // registration, which lasts for the life of the process.
        let added = unsafe {
            ndk_sys::ALooper_addFd(
                looper,
                wake_read_fd,
                ndk_sys::ALOOPER_POLL_CALLBACK,
                ndk_sys::ALOOPER_EVENT_INPUT as c_int,
                Some(run_main_queue),
                queue.cast::<c_void>(),
            )
        };
        anyhow::ensure!(added == 1, "ALooper_addFd failed");

        let (background_sender, background_receiver) = PriorityQueueReceiver::new();
        let threads = thread::available_parallelism().map_or(2, |count| count.get().max(2));
        for index in 0..threads {
            let receiver: PriorityQueueReceiver<RunnableVariant> = background_receiver.clone();
            thread::Builder::new()
                .name(format!("gpui-worker-{index}"))
                .spawn(move || receiver.iter().for_each(run))?;
        }

        let timers = Arc::new(Timers::default());
        let timer_state = timers.clone();
        thread::Builder::new()
            .name("gpui-timer".into())
            .spawn(move || timer_state.run())?;

        Ok(Self {
            main_sender,
            wake_write_fd,
            background_sender,
            timers,
            main_thread_id: thread::current().id(),
        })
    }
}

fn run(runnable: RunnableVariant) {
    let metadata = runnable.metadata();
    profiler::update_running_task(metadata.spawned, metadata.location);
    runnable.run();
    profiler::save_task_timing();
}

unsafe extern "C" fn run_main_queue(_fd: c_int, _events: c_int, data: *mut c_void) -> c_int {
    // SAFETY: `data` is the leaked `MainQueue`, only touched on the main thread.
    let queue = unsafe { &mut *data.cast::<MainQueue>() };
    // Each dispatch wrote one byte, so the bytes waiting now count the tasks queued
    // before this pass. Running only that many lets the looper handle frames, input
    // and lifecycle callbacks before tasks queued during the pass (as GPUI's own
    // `run_ready_main_tasks` does), so a task that requeues itself cannot cause an ANR.
    let mut budget = 0;
    let mut buffer = [0u8; 64];
    loop {
        // SAFETY: reads into a stack buffer of the given length from our own non-blocking fd.
        let read =
            unsafe { libc::read(queue.wake_read_fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        if read <= 0 {
            break;
        }
        budget += read as usize;
    }
    run_pass(budget, || queue.receiver.try_pop().ok().flatten(), run);
    let mut bytes_waiting: c_int = 0;
    // SAFETY: FIONREAD writes the readable byte count into the given `c_int`.
    unsafe { libc::ioctl(queue.wake_read_fd, libc::FIONREAD, &mut bytes_waiting) };
    if needs_wake(!queue.receiver.is_empty(), bytes_waiting.max(0) as usize) {
        wake(queue.wake_write_fd);
    }
    1 // Keep the callback registered.
}

/// Makes the main looper's queue callback run. A full pipe is already readable, so a
/// failed write still wakes it.
fn wake(fd: c_int) {
    // SAFETY: writes one byte from a valid buffer to our own non-blocking fd.
    unsafe { libc::write(fd, [1u8].as_ptr().cast(), 1) };
}

impl PlatformDispatcher for AndroidDispatcher {
    fn is_main_thread(&self) -> bool {
        thread::current().id() == self.main_thread_id
    }

    fn dispatch(&self, runnable: RunnableVariant, priority: Priority) {
        if let Err(error) = self.background_sender.send(priority, runnable) {
            std::mem::forget(error);
        }
    }

    fn dispatch_on_main_thread(&self, runnable: RunnableVariant, priority: Priority) {
        if let Err(error) = self.main_sender.send(priority, runnable) {
            // The runnable may hold !Send state; never drop it off the main thread.
            std::mem::forget(error);
            return;
        }
        wake(self.wake_write_fd);
    }

    fn dispatch_after(&self, duration: Duration, runnable: RunnableVariant) {
        self.timers
            .add(deadline_after(Instant::now(), duration), runnable);
    }

    fn spawn_realtime(&self, f: Box<dyn FnOnce() + Send>) {
        thread::spawn(f);
    }
}

#[derive(Default)]
struct Timers {
    queue: Mutex<TimerQueue<RunnableVariant>>,
    changed: Condvar,
}

impl Timers {
    fn add(&self, deadline: Instant, runnable: RunnableVariant) {
        self.lock().push(deadline, runnable);
        self.changed.notify_one();
    }

    fn lock(&self) -> MutexGuard<'_, TimerQueue<RunnableVariant>> {
        self.queue
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn run(&self) {
        let mut queue = self.lock();
        loop {
            let now = Instant::now();
            if let Some(runnable) = queue.pop_due(now) {
                drop(queue);
                run(runnable);
                queue = self.lock();
                continue;
            }
            queue = match queue.next_deadline() {
                Some(deadline) => {
                    self.changed
                        .wait_timeout(queue, deadline - now)
                        .unwrap_or_else(|poison| poison.into_inner())
                        .0
                }
                None => self
                    .changed
                    .wait(queue)
                    .unwrap_or_else(|poison| poison.into_inner()),
            };
        }
    }
}
