use crate::test;

use futures::FutureExt as _;
use gpui::AsyncApp;
use std::time::Duration;

#[test]
async fn a_timer_too_long_for_the_clock_stays_pending(cx: &mut AsyncApp) {
    let executor = cx.background_executor().clone();
    let never = executor.timer(Duration::MAX);
    executor.timer(Duration::from_millis(100)).await;
    assert!(never.now_or_never().is_none());
}

#[test]
async fn dropping_timers_leaves_the_others_running(cx: &mut AsyncApp) {
    let executor = cx.background_executor().clone();
    let soon = executor.timer(Duration::from_millis(50));
    let later = executor.timer(Duration::from_secs(60 * 60));
    for millis in 0..1000 {
        // Some fire while they are dropped.
        drop(executor.timer(Duration::from_millis(millis % 3)));
        drop(executor.timer(Duration::from_secs(60 * 60)));
    }
    soon.await;
    executor.timer(Duration::from_millis(1)).await;
    assert!(later.now_or_never().is_none());
}
