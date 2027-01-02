use std::{thread, time::Duration};

use gpui::{
    PlatformDispatcher, Priority, PriorityQueueReceiver, PriorityQueueSender, RunnableVariant,
    ThreadPriority, TimerQueue, profiler, scheduler::TimerGuard,
};

pub(crate) struct LinuxDispatcher {
    timers: TimerQueue,
    background_sender: PriorityQueueSender<RunnableVariant>,
    _background_threads: Vec<thread::JoinHandle<()>>,
    main_thread_id: thread::ThreadId,
}

const MIN_THREADS: usize = 2;

impl LinuxDispatcher {
    pub(crate) fn new() -> Self {
        let (background_sender, background_receiver) = PriorityQueueReceiver::new();
        let thread_count =
            std::thread::available_parallelism().map_or(MIN_THREADS, |i| i.get().max(MIN_THREADS));

        let background_threads = (0..thread_count)
            .map(|i| {
                let receiver: PriorityQueueReceiver<RunnableVariant> = background_receiver.clone();
                std::thread::Builder::new()
                    .name(format!("Worker-{i}"))
                    .spawn(move || {
                        for runnable in receiver.iter() {
                            run_profiled(runnable);
                        }
                    })
                    .unwrap()
            })
            .collect::<Vec<_>>();

        let timers = TimerQueue::new("Timer", |runnable| move || run_profiled(runnable));

        Self {
            timers,
            background_sender,
            _background_threads: background_threads,
            main_thread_id: thread::current().id(),
        }
    }
}

fn run_profiled(runnable: RunnableVariant) {
    profiler::update_running_task(runnable.metadata());
    runnable.run();
    profiler::save_task_timing();
}

impl PlatformDispatcher for LinuxDispatcher {
    fn is_main_thread(&self) -> bool {
        thread::current().id() == self.main_thread_id
    }

    fn dispatch(&self, runnable: RunnableVariant, priority: Priority) {
        self.background_sender
            .send(priority, runnable)
            .unwrap_or_else(|_| panic!("blocking sender returned without value"));
    }

    fn dispatch_after(&self, duration: Duration, runnable: RunnableVariant) -> TimerGuard {
        self.timers.schedule(duration, runnable)
    }

    fn spawn_dedicated_thread(
        &self,
        name: String,
        priority: ThreadPriority,
        body: Box<dyn FnOnce() + Send>,
    ) -> anyhow::Result<()> {
        thread::Builder::new().name(name).spawn(move || {
            match priority {
                ThreadPriority::Normal
                | ThreadPriority::UserInteractive
                | ThreadPriority::Utility => {}
                ThreadPriority::High => set_high_thread_priority(),
            }
            body();
        })?;
        Ok(())
    }
}

// libc does not expose pthread_setschedparam on illumos.
#[cfg(target_os = "illumos")]
fn set_high_thread_priority() {}

#[cfg(not(target_os = "illumos"))]
fn set_high_thread_priority() {
    use std::mem::MaybeUninit;

    // SAFETY: All sched_param members are valid when initialized to zero.
    let mut param = unsafe { MaybeUninit::<libc::sched_param>::zeroed().assume_init() };
    param.sched_priority = 65;
    // SAFETY: The current thread is live and param is initialized for SCHED_FIFO.
    let result =
        unsafe { libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_FIFO, &param) };
    if result != 0 {
        log::warn!(
            "failed to set realtime thread priority: {}",
            std::io::Error::from_raw_os_error(result)
        );
    }
}
