//! Executor behavior that every native platform must share.
//!
//! These tests run against [`gpui_platform::background_executor`]: Grand Central Dispatch on
//! macOS, the system thread pool on Windows and GPUI's own worker threads on Linux.

use anyhow::{Context as _, Result};
use std::{sync::mpsc, thread, time::Duration};

#[test]
fn background_executor_runs_tasks_when_created_off_the_main_thread() -> Result<()> {
    // A thread of its own, so the test doesn't depend on which thread the harness runs it on.
    let executor = thread::spawn(gpui_platform::background_executor)
        .join()
        .expect("creating the executor must not need the main thread");
    let (done, is_done) = mpsc::channel();
    executor
        .spawn(async move {
            done.send(()).ok();
        })
        .detach();
    is_done
        .recv_timeout(Duration::from_secs(30))
        .context("the background task didn't run")
}
