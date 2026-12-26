use bench_metrics::{BenchMeasurement, CountingAllocator, MetricReport};
use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use futures::FutureExt;
use gpui_scheduler::{
    Clock, DedicatedExecutor, DedicatedOptions, Instant, LocalSession, Priority, Runnable,
    RunnableMeta, Scheduler, SystemTime, Timer,
};
use std::{
    cell::Cell,
    future,
    hint::black_box,
    rc::Rc,
    sync::Arc,
    task::{Poll, Waker},
    time::Duration,
};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator::new(std::alloc::System);

struct BenchClock;

impl Clock for BenchClock {
    fn utc_now(&self) -> SystemTime {
        SystemTime::now()
    }

    fn now(&self) -> Instant {
        Instant::now()
    }
}

struct BenchScheduler {
    clock: Arc<BenchClock>,
}

impl BenchScheduler {
    fn new() -> Arc<dyn Scheduler> {
        Arc::new(Self {
            clock: Arc::new(BenchClock),
        })
    }
}

impl Scheduler for BenchScheduler {
    fn is_main_thread(&self) -> bool {
        true
    }

    fn num_cpus(&self) -> usize {
        1
    }

    fn schedule_background_with_priority(&self, _: Runnable<RunnableMeta>, _: Priority) {
        unimplemented!("local_session benchmark only exercises local tasks")
    }

    fn schedule_blocking(&self, _: Runnable<RunnableMeta>) {
        unimplemented!("local_session benchmark only exercises local tasks")
    }

    fn timer(&self, _: Duration) -> Timer {
        unimplemented!("local_session benchmark does not use timers")
    }

    fn clock(&self) -> Arc<dyn Clock> {
        self.clock.clone()
    }

    fn start_dedicated_session(self: Arc<Self>, _: DedicatedOptions) -> DedicatedExecutor {
        unimplemented!("local_session benchmark drives sessions on the benchmark thread")
    }
}

fn bench_spawn_and_finish(c: &mut Criterion<BenchMeasurement>) {
    let mut group = c.benchmark_group("spawn_and_finish");
    group.warm_up_time(Duration::from_millis(500));
    group.measurement_time(Duration::from_secs(2));

    {
        let session = LocalSession::new(BenchScheduler::new(), |_| {});
        let executor = session.executor();
        let local_value = Rc::new(42usize);
        let warmup = executor.spawn(async { 0usize });
        session.turn();
        assert_eq!(warmup.now_or_never(), Some(0));

        let report = MetricReport::new();
        group.bench_function("local", |b| {
            report.iter(b, || {
                let value = local_value.clone();
                let task = executor.spawn(async move { black_box(*value) });
                session.turn();
                assert_eq!(task.now_or_never(), Some(42));
            });
        });
        println!("spawn_and_finish/local:");
        report.print("  ");
    }

    {
        let session = LocalSession::new(BenchScheduler::new(), |_| {});
        let send_executor = session.executor().to_send();
        let warmup = send_executor.spawn(async { 0usize });
        session.turn();
        assert_eq!(warmup.now_or_never(), Some(0));

        let report = MetricReport::new();
        group.bench_function("send_local", |b| {
            report.iter(b, || {
                let input = black_box(42usize);
                let task = send_executor.spawn(async move { black_box(input) });
                session.turn();
                assert_eq!(task.now_or_never(), Some(42));
            });
        });
        println!("spawn_and_finish/send_local:");
        report.print("  ");
    }

    group.finish();
}

fn bench_wake_and_poll(c: &mut Criterion<BenchMeasurement>) {
    let mut group = c.benchmark_group("wake_and_poll");
    group.warm_up_time(Duration::from_millis(500));
    group.measurement_time(Duration::from_secs(2));

    for live_tasks in [1usize, 100, 10_000] {
        let session = LocalSession::new(BenchScheduler::new(), |_| {});
        let executor = session.executor();

        let mut parked = Vec::with_capacity(live_tasks.saturating_sub(1));
        for _ in 0..live_tasks.saturating_sub(1) {
            parked.push(executor.spawn(future::pending::<()>()));
            session.turn();
        }

        let polls = Rc::new(Cell::new(0u64));
        let polls_for_task = polls.clone();
        let (waker_tx, waker_rx) = std::sync::mpsc::channel();
        let mut waker_tx = Some(waker_tx);
        let _active = executor.spawn(future::poll_fn(move |cx| {
            polls_for_task.set(polls_for_task.get() + 1);
            if let Some(tx) = waker_tx.take() {
                tx.send(cx.waker().clone()).unwrap();
            }
            Poll::<()>::Pending
        }));
        session.turn();
        let waker = waker_rx.recv().unwrap();
        drop(waker_rx);

        let report = MetricReport::new();
        group.bench_with_input(
            BenchmarkId::new("wake_by_ref", live_tasks),
            &live_tasks,
            |b, _| {
                report.iter(b, || {
                    let before = polls.get();
                    waker.wake_by_ref();
                    session.turn();
                    debug_assert_eq!(polls.get(), before + 1);
                });
            },
        );
        assert!(polls.get() > 1);
        println!("wake_and_poll/wake_by_ref/{live_tasks}:");
        report.print("  ");
        drop((_active, waker));
        session.turn();

        let polls = Rc::new(Cell::new(0u64));
        let slot: Rc<Cell<Option<Waker>>> = Rc::new(Cell::new(None));
        let polls_for_task = polls.clone();
        let slot_for_task = slot.clone();
        let _rearm = executor.spawn(future::poll_fn(move |cx| {
            polls_for_task.set(polls_for_task.get() + 1);
            slot_for_task.set(Some(cx.waker().clone()));
            Poll::<()>::Pending
        }));
        session.turn();

        let report = MetricReport::new();
        group.bench_with_input(
            BenchmarkId::new("rearm_and_wake", live_tasks),
            &live_tasks,
            |b, _| {
                report.iter(b, || {
                    let before = polls.get();
                    slot.take()
                        .expect("poll must have stored a fresh waker")
                        .wake();
                    session.turn();
                    debug_assert_eq!(polls.get(), before + 1);
                });
            },
        );
        assert!(polls.get() > 1);
        println!("wake_and_poll/rearm_and_wake/{live_tasks}:");
        report.print("  ");
        drop((_rearm, slot, parked));
    }

    group.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default()
        .with_measurement(BenchMeasurement::from_env_or_exit());
    targets = bench_spawn_and_finish, bench_wake_and_poll
}
criterion_main!(benches);
