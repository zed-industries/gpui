//! Single-allocation local task representation, waker vtable, and output channel.

#[cfg(doc)]
use crate::LocalSession;
use crate::{
    LocalDispatch, RunnableMeta,
    local_session::{Host, SessionState, inbox::Inbox},
};
use futures::task::AtomicWaker;
use std::{
    cell::UnsafeCell,
    future::Future,
    marker::PhantomData,
    mem,
    panic::{self, AssertUnwindSafe},
    pin::Pin,
    ptr::NonNull,
    rc::Rc,
    sync::{
        Arc,
        atomic::{
            AtomicU32, AtomicU64,
            Ordering::{AcqRel, Acquire, Relaxed, Release},
            fence,
        },
    },
    task::{Context, Poll, RawWaker, RawWakerVTable, Waker},
    thread,
};

/// `Stage` holds a `Send` factory closure and has not been adopted by `SessionState` yet.
const UNSTARTED: u32 = 1 << 0;
/// A `TaskRef` is currently in `Inbox` (or held by an unrun `Turn`).
const QUEUED: u32 = 1 << 1;
/// Cancelled by `SessionTask` drop, abandonment, or session close.
const CANCELLED: u32 = 1 << 2;
/// `SessionTask` has detached or dropped; no awaiter will read the output.
const DETACHED: u32 = 1 << 3;
/// `Stage` is being torn down; suppresses further wakes before `FUTURE_GONE` becomes visible.
const CLOSING_STAGE: u32 = 1 << 4;
/// `Stage` holds `Stage::Output` waiting for `SessionTask` to take or drop it.
const OUTPUT_READY: u32 = 1 << 5;
/// `Stage::Output` has been claimed by `poll_output`, `detach`, `cancel`, or completion cleanup.
const OUTPUT_TAKEN: u32 = 1 << 6;
/// The future (or unstarted factory) has finished dropping; `is_finished()` is now true.
const FUTURE_GONE: u32 = 1 << 7;

/// Packed reference counts: low 32 bits count allocation pointers (`raw_refs`),
/// high 32 bits count reachability handles (`active_refs`: `SessionTask` + `Waker`s + queued/running turn).
const RAW_REF: u64 = 1;
const ACTIVE_SHIFT: u32 = 32;
const ACTIVE_REF: u64 = 1 << ACTIVE_SHIFT;
const ACTIVE_AND_RAW: u64 = ACTIVE_REF | RAW_REF;
const RAW_MASK: u64 = 0xFFFF_FFFF;

#[inline]
const fn raw_count(refs: u64) -> u64 {
    refs & RAW_MASK
}

#[inline]
const fn active_count(refs: u64) -> u64 {
    refs >> ACTIVE_SHIFT
}

/// Re-entrancy state of a task's poll frame, accessed exclusively on the session's thread.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PollState {
    Idle,
    Running,
    RunningWoken,
}

enum NeverStart {}

#[repr(transparent)]
struct Factory<S>(S);

trait StartFuture<F> {
    fn start(self, session: &Rc<SessionState>) -> F;
}

impl<F> StartFuture<F> for NeverStart {
    fn start(self, _session: &Rc<SessionState>) -> F {
        match self {}
    }
}

impl<S, F> StartFuture<F> for Factory<S>
where
    S: FnOnce(&Rc<SessionState>) -> F,
{
    fn start(self, session: &Rc<SessionState>) -> F {
        (self.0)(session)
    }
}

/// Where a panic in a task goes on a real thread. In a test it always unwinds
/// through the `TestDriver`, so that it fails the test even if nobody awaits
/// the task.
#[derive(Clone, Copy)]
pub(crate) enum PanicTarget {
    /// To whoever awaits the task. The session keeps running.
    Awaiter,
    /// Out of [`LocalSession::turn`].
    Session,
}

enum Stage<S, F, T> {
    Unstarted {
        start: S,
        panic_target: PanicTarget,
    },
    Running {
        future: F,
        panic_target: PanicTarget,
    },
    Output(thread::Result<T>),
    Empty,
}

struct TaskVTable {
    run: unsafe fn(NonNull<TaskHeader>, &Rc<SessionState>),
    drop_in_session: unsafe fn(NonNull<TaskHeader>),
    drop_queued: unsafe fn(NonNull<TaskHeader>),
    poll_output: unsafe fn(NonNull<TaskHeader>, &mut Context<'_>, *mut ()),
    detach_task: unsafe fn(NonNull<TaskHeader>),
    cancel_task: unsafe fn(NonNull<TaskHeader>),
    dealloc: unsafe fn(NonNull<TaskHeader>),
}

/// The type-erased prefix of every [`TaskCell`], stored at offset 0.
pub(super) struct TaskHeader {
    vtable: &'static TaskVTable,
    inbox: Arc<Inbox>,
    pub(super) metadata: RunnableMeta,
    dispatch: LocalDispatch,
    state: AtomicU32,
    refs: AtomicU64,
    awaiter: AtomicWaker,
    poll_state: UnsafeCell<PollState>,
    pub(super) prev: UnsafeCell<Option<NonNull<TaskHeader>>>,
    pub(super) next: UnsafeCell<Option<NonNull<TaskHeader>>>,
    pub(super) linked: UnsafeCell<bool>,
}

#[repr(C)]
struct TaskCell<S, F, T> {
    header: TaskHeader,
    stage: UnsafeCell<Stage<S, F, T>>,
}

impl TaskHeader {
    #[track_caller]
    pub(super) fn spawn_local<F>(
        session: &SessionState,
        future: F,
        dispatch: LocalDispatch,
    ) -> SessionTask<F::Output>
    where
        F: Future + 'static,
        F::Output: 'static,
    {
        if session.is_closed() {
            drop(future);
            return SessionTask::cancelled();
        }
        let cell = Box::new(TaskCell::<NeverStart, F, F::Output> {
            header: TaskHeader {
                vtable: TaskCell::<NeverStart, F, F::Output>::VTABLE,
                inbox: session.inbox().clone(),
                metadata: RunnableMeta::new_with_callers_location(),
                dispatch,
                state: AtomicU32::new(QUEUED),
                refs: AtomicU64::new(RAW_REF + 2 * ACTIVE_AND_RAW),
                awaiter: AtomicWaker::new(),
                poll_state: UnsafeCell::new(PollState::Idle),
                prev: UnsafeCell::new(None),
                next: UnsafeCell::new(None),
                linked: UnsafeCell::new(false),
            },
            stage: UnsafeCell::new(Stage::Running {
                future,
                panic_target: PanicTarget::Session,
            }),
        });
        let cell_ptr = Box::into_raw(cell);
        // SAFETY: `Box::into_raw` is non-null, and `header` is at offset 0 of `#[repr(C)] TaskCell`.
        let raw = unsafe { NonNull::new_unchecked(cell_ptr.cast::<TaskHeader>()) };
        session.link_with_existing_ref(raw);
        session.inbox().push(TaskRef(raw), dispatch);
        SessionTask {
            raw: Some(raw),
            _marker: PhantomData,
        }
    }

    #[track_caller]
    pub(super) fn spawn_remote<S, F>(
        inbox: &Arc<Inbox>,
        panic_target: PanicTarget,
        start: S,
    ) -> SessionTask<F::Output>
    where
        S: FnOnce(&Rc<SessionState>) -> F + Send + 'static,
        F: Future + 'static,
        F::Output: Send + 'static,
    {
        if inbox.is_closed() {
            drop(start);
            return SessionTask::cancelled();
        }
        let cell = Box::new(TaskCell::<Factory<S>, F, F::Output> {
            header: TaskHeader {
                vtable: TaskCell::<Factory<S>, F, F::Output>::VTABLE,
                inbox: inbox.clone(),
                metadata: RunnableMeta::new_with_callers_location(),
                dispatch: LocalDispatch::Normal,
                state: AtomicU32::new(UNSTARTED | QUEUED),
                refs: AtomicU64::new(2 * ACTIVE_AND_RAW),
                awaiter: AtomicWaker::new(),
                poll_state: UnsafeCell::new(PollState::Idle),
                prev: UnsafeCell::new(None),
                next: UnsafeCell::new(None),
                linked: UnsafeCell::new(false),
            },
            stage: UnsafeCell::new(Stage::Unstarted {
                start: Factory(start),
                panic_target,
            }),
        });
        let cell_ptr = Box::into_raw(cell);
        // SAFETY: `Box::into_raw` is non-null, and `header` is at offset 0 of `#[repr(C)] TaskCell`.
        let raw = unsafe { NonNull::new_unchecked(cell_ptr.cast::<TaskHeader>()) };
        inbox.push(TaskRef(raw), LocalDispatch::Normal);
        SessionTask {
            raw: Some(raw),
            _marker: PhantomData,
        }
    }

    /// Drops an idle task's future in-place on the session's thread during `SessionState::close`,
    /// or marks an actively running task `CANCELLED` so its poll frame drops it on exit.
    pub(super) fn close_in_session(raw: NonNull<Self>) {
        let release_list = mem::DropGuard::new(raw, release_raw_ref);
        let header = header_ref(raw);
        let prev = header.state.fetch_or(CANCELLED, AcqRel);
        // SAFETY: `poll_state` is accessed exclusively on this session's thread.
        let is_running = unsafe { *header.poll_state.get() != PollState::Idle };
        if !is_running && prev & (CLOSING_STAGE | FUTURE_GONE) == 0 {
            // SAFETY: Called on the session's thread while `poll_state` is `Idle`, so `Stage` is unborrowed.
            unsafe { (header.vtable.drop_in_session)(raw) };
        }
        drop(release_list);
    }
}

/// An owned `QUEUED` token stored in [`Inbox`] or an unrun [`crate::Turn`].
///
/// Dropping it without calling [`Self::run`] clears `QUEUED`, drops any
/// unstarted `Send` factory, and releases the queued reference.
pub(super) struct TaskRef(NonNull<TaskHeader>);

// SAFETY: `TaskRef` never touches `Stage::Running` off-thread; dropping `TaskRef`
// on any thread only drops `Stage::Unstarted` (`S: Send`) or releases atomic refcounts.
unsafe impl Send for TaskRef {}

impl TaskRef {
    pub(super) fn metadata(&self) -> &RunnableMeta {
        &header_ref(self.0).metadata
    }

    pub(super) fn run(self, session: &Rc<SessionState>) {
        let this = mem::ManuallyDrop::new(self);
        let raw = this.0;
        // SAFETY: `Turn::run` executes on `session`'s thread and transfers ownership of the queued ref.
        unsafe { (header_ref(raw).vtable.run)(raw, session) };
    }
}

impl Drop for TaskRef {
    fn drop(&mut self) {
        let raw = self.0;
        // SAFETY: `self` owns the `QUEUED` token and 1 active/raw ref to `raw`.
        unsafe { (header_ref(raw).vtable.drop_queued)(raw) };
    }
}

#[inline]
fn header_ref<'a>(raw: NonNull<TaskHeader>) -> &'a TaskHeader {
    // SAFETY: Caller holds at least one `raw_ref` keeping `TaskHeader` alive, and `TaskHeader`
    // fields are only mutated through atomics or `UnsafeCell`.
    unsafe { &*raw.as_ptr() }
}

#[inline]
fn update_state(state: &AtomicU32, set: u32, clear: u32) -> u32 {
    let mut current = state.load(Relaxed);
    loop {
        let next = (current | set) & !clear;
        match state.compare_exchange_weak(current, next, AcqRel, Acquire) {
            Ok(prev) => return prev,
            Err(actual) => current = actual,
        }
    }
}

#[inline]
pub(super) fn increment_raw_ref(raw: NonNull<TaskHeader>) {
    let prev = header_ref(raw).refs.fetch_add(RAW_REF, Relaxed);
    debug_assert!(raw_count(prev) < RAW_MASK);
}

#[inline]
pub(super) fn release_raw_ref(raw: NonNull<TaskHeader>) {
    let prev = header_ref(raw).refs.fetch_sub(RAW_REF, Release);
    debug_assert!(raw_count(prev) >= 1);
    if prev == RAW_REF {
        fence(Acquire);
        // SAFETY: Both `active_refs` and `raw_refs` hit 0 after an `Acquire` fence, so all
        // accesses across threads have completed and `Stage` is guaranteed to be `Stage::Empty`.
        unsafe { (header_ref(raw).vtable.dealloc)(raw) };
    }
}

#[inline]
fn release_finished_active_ref(raw: NonNull<TaskHeader>) {
    let prev = header_ref(raw).refs.fetch_sub(ACTIVE_AND_RAW, Release);
    debug_assert!(active_count(prev) >= 1 && raw_count(prev) >= 1);
    if prev == ACTIVE_AND_RAW {
        fence(Acquire);
        // SAFETY: Both `active_refs` and `raw_refs` hit 0 after an `Acquire` fence, and `Stage` is `Empty`.
        unsafe { (header_ref(raw).vtable.dealloc)(raw) };
    }
}

fn release_active_ref(raw: NonNull<TaskHeader>) {
    let header = header_ref(raw);
    if header.state.load(Acquire) & (CLOSING_STAGE | FUTURE_GONE) != 0 {
        release_finished_active_ref(raw);
        return;
    }

    let mut current = header.refs.load(Relaxed);
    while active_count(current) >= 2 {
        match header
            .refs
            .compare_exchange_weak(current, current - ACTIVE_AND_RAW, AcqRel, Relaxed)
        {
            Ok(_) => return,
            Err(actual) => current = actual,
        }
    }

    // Slow path (`active_count` may reach 0): keep our `RAW_REF` alive while checking abandonment.
    let prev_refs = header.refs.fetch_sub(ACTIVE_REF, AcqRel);
    debug_assert!(active_count(prev_refs) >= 1 && raw_count(prev_refs) >= 1);
    if active_count(prev_refs) == 1 {
        let prev_state = header.state.fetch_or(CANCELLED, AcqRel);
        if prev_state & (CLOSING_STAGE | FUTURE_GONE | QUEUED) == 0 {
            let prev_q = header.state.fetch_or(QUEUED, AcqRel);
            if prev_q & (CLOSING_STAGE | FUTURE_GONE | QUEUED) == 0 {
                header.refs.fetch_add(ACTIVE_REF, Release);
                let inbox = header.inbox.clone();
                let dispatch = header.dispatch;
                inbox.push(TaskRef(raw), dispatch);
                return;
            }
            if prev_q & QUEUED == 0 {
                header.state.fetch_and(!QUEUED, Release);
            }
        }
    }
    release_raw_ref(raw);
}

fn schedule_by_ref(raw: NonNull<TaskHeader>) {
    let header = header_ref(raw);
    let state = header.state.load(Acquire);
    if state & (CLOSING_STAGE | FUTURE_GONE | QUEUED) != 0 {
        return;
    }
    let prev = header.state.fetch_or(QUEUED, AcqRel);
    if prev & (CLOSING_STAGE | FUTURE_GONE | QUEUED) == 0 {
        header.refs.fetch_add(ACTIVE_AND_RAW, Relaxed);
        // Caller holds a live `RAW_REF` on `raw` throughout `schedule_by_ref`, keeping `header.inbox` alive.
        header.inbox.push(TaskRef(raw), header.dispatch);
    } else if prev & QUEUED == 0 {
        header.state.fetch_and(!QUEUED, Release);
    }
}

fn schedule_consuming_ref(raw: NonNull<TaskHeader>) {
    let header = header_ref(raw);
    let state = header.state.load(Acquire);
    if state & (CLOSING_STAGE | FUTURE_GONE | QUEUED) == 0 {
        let prev = header.state.fetch_or(QUEUED, AcqRel);
        if prev & (CLOSING_STAGE | FUTURE_GONE | QUEUED) == 0 {
            let inbox = header.inbox.clone();
            let dispatch = header.dispatch;
            inbox.push(TaskRef(raw), dispatch);
            return;
        }
        if prev & QUEUED == 0 {
            header.state.fetch_and(!QUEUED, Release);
        }
    }
    release_active_ref(raw);
}

const WAKER_VTABLE: RawWakerVTable =
    RawWakerVTable::new(waker_clone, waker_wake, waker_wake_by_ref, waker_drop);

unsafe fn waker_clone(ptr: *const ()) -> RawWaker {
    // SAFETY: `ptr` was created from `NonNull<TaskHeader>` with a live `raw_ref` and `active_ref`.
    let raw = unsafe { NonNull::new_unchecked(ptr.cast_mut().cast::<TaskHeader>()) };
    header_ref(raw).refs.fetch_add(ACTIVE_AND_RAW, Relaxed);
    RawWaker::new(ptr, &WAKER_VTABLE)
}

unsafe fn waker_wake(ptr: *const ()) {
    // SAFETY: `ptr` is an owned `RawWaker` holding 1 `active_ref` and 1 `raw_ref`.
    let raw = unsafe { NonNull::new_unchecked(ptr.cast_mut().cast::<TaskHeader>()) };
    schedule_consuming_ref(raw);
}

unsafe fn waker_wake_by_ref(ptr: *const ()) {
    // SAFETY: `ptr` is a borrowed `RawWaker` whose owner holds a live ref for this call.
    let raw = unsafe { NonNull::new_unchecked(ptr.cast_mut().cast::<TaskHeader>()) };
    schedule_by_ref(raw);
}

unsafe fn waker_drop(ptr: *const ()) {
    // SAFETY: `ptr` is an owned `RawWaker` holding 1 `active_ref` and 1 `raw_ref`.
    let raw = unsafe { NonNull::new_unchecked(ptr.cast_mut().cast::<TaskHeader>()) };
    release_active_ref(raw);
}

impl<S, F, T> TaskCell<S, F, T>
where
    S: StartFuture<F> + 'static,
    F: Future<Output = T> + 'static,
    T: 'static,
{
    const VTABLE: &'static TaskVTable = &TaskVTable {
        run: Self::run,
        drop_in_session: Self::drop_in_session,
        drop_queued: Self::drop_queued,
        poll_output: Self::poll_output,
        detach_task: Self::detach_task,
        cancel_task: Self::cancel_task,
        dealloc: Self::dealloc,
    };

    #[inline]
    fn stage_ptr(raw: NonNull<TaskHeader>) -> *mut Stage<S, F, T> {
        let cell_ptr = raw.as_ptr().cast::<Self>();
        // SAFETY: `raw` points to `header` at offset 0 of a valid `TaskCell<S, F, T>` with full
        // allocation provenance; `&raw const` projects to `stage` without borrowing `TaskCell`.
        unsafe { UnsafeCell::raw_get(&raw const (*cell_ptr).stage) }
    }

    fn cancel_on_session(raw: NonNull<TaskHeader>, session: &SessionState) {
        // SAFETY: `poll_state` is accessed exclusively on this session's thread.
        unsafe { *header_ref(raw).poll_state.get() = PollState::Idle };
        let was_linked = session.unlink(raw);
        let release_list = mem::DropGuard::new((raw, was_linked), |(raw, was_linked)| {
            if was_linked {
                release_raw_ref(raw);
            }
        });
        // SAFETY: Called on `session`'s thread when no borrow of `Stage` is active.
        unsafe { Self::drop_in_session(raw) };
        drop(release_list);
    }

    fn complete_on_session(
        raw: NonNull<TaskHeader>,
        session: &SessionState,
        result: thread::Result<T>,
    ) {
        let header = header_ref(raw);
        // SAFETY: `poll_state` is accessed exclusively on this session's thread.
        unsafe { *header.poll_state.get() = PollState::Idle };
        let was_linked = session.unlink(raw);
        let release_list = mem::DropGuard::new((raw, was_linked), |(raw, was_linked)| {
            if was_linked {
                release_raw_ref(raw);
            }
        });
        header.state.fetch_or(CLOSING_STAGE, AcqRel);
        // SAFETY: Called on `session`'s thread after `start`/`poll` finished, so `Stage` is unborrowed.
        let old_stage = unsafe { mem::replace(&mut *Self::stage_ptr(raw), Stage::Empty) };

        let unwind_during_drop = mem::DropGuard::new(raw, |raw| {
            let header = header_ref(raw);
            update_state(&header.state, FUTURE_GONE, UNSTARTED);
            header.awaiter.wake();
        });
        drop(old_stage);
        mem::DropGuard::dismiss(unwind_during_drop);

        let state = header.state.load(Acquire);
        let can_publish = state & (CANCELLED | DETACHED) == 0
            && !session.is_closed()
            && session.inbox().accepts_output();
        if can_publish {
            // SAFETY: `Stage` is `Empty` and `OUTPUT_READY` is not yet set, giving exclusive access.
            unsafe { *Self::stage_ptr(raw) = Stage::Output(result) };
            let prev = update_state(&header.state, OUTPUT_READY | FUTURE_GONE, UNSTARTED);
            if prev & (CANCELLED | DETACHED) != 0
                && header.state.fetch_or(OUTPUT_TAKEN, AcqRel) & OUTPUT_TAKEN == 0
            {
                // SAFETY: `SessionTask` detached/cancelled before `OUTPUT_READY` and we claimed `OUTPUT_TAKEN`.
                let abandoned = unsafe { mem::replace(&mut *Self::stage_ptr(raw), Stage::Empty) };
                header.awaiter.wake();
                drop(abandoned);
                drop(release_list);
                return;
            }
            header.awaiter.wake();
        } else {
            let finish = mem::DropGuard::new(raw, |raw| {
                let header = header_ref(raw);
                update_state(&header.state, FUTURE_GONE, UNSTARTED);
                header.awaiter.wake();
            });
            drop(result);
            drop(finish);
        }
        drop(release_list);
    }

    unsafe fn run(raw: NonNull<TaskHeader>, session: &Rc<SessionState>) {
        let active_guard = mem::DropGuard::new(raw, release_active_ref);
        let header = header_ref(raw);

        let state = header.state.fetch_and(!QUEUED, AcqRel);
        if state & (CLOSING_STAGE | FUTURE_GONE) != 0 {
            return;
        }
        // SAFETY: `poll_state` is accessed exclusively on `session`'s thread.
        let current_poll = unsafe { *header.poll_state.get() };
        match current_poll {
            PollState::Idle => {}
            PollState::Running | PollState::RunningWoken => {
                // SAFETY: Exclusively on `session`'s thread.
                unsafe { *header.poll_state.get() = PollState::RunningWoken };
                return;
            }
        }
        if state & CANCELLED != 0 || session.is_closed() {
            Self::cancel_on_session(raw, session);
            return;
        }

        // SAFETY: Exclusively on `session`'s thread; reset to `Idle` on every exit below.
        unsafe { *header.poll_state.get() = PollState::Running };

        if state & UNSTARTED != 0 {
            session.link(raw);
            header.state.fetch_and(!UNSTARTED, AcqRel);
            // SAFETY: On `session`'s thread with `poll_state == Running` and `UNSTARTED` observed.
            let old_stage = unsafe { mem::replace(&mut *Self::stage_ptr(raw), Stage::Empty) };
            let Stage::Unstarted {
                start,
                panic_target,
            } = old_stage
            else {
                unreachable!("UNSTARTED implies Stage::Unstarted");
            };
            let panic_target = match session.host() {
                Host::Thread => panic_target,
                #[cfg(any(test, feature = "test-support"))]
                Host::Test(_) => PanicTarget::Session,
            };

            let unwind_guard = mem::DropGuard::new((raw, session), |(raw, session)| {
                Self::cancel_on_session(raw, session);
            });
            let started = match panic_target {
                PanicTarget::Session => Ok(start.start(session)),
                PanicTarget::Awaiter => {
                    panic::catch_unwind(AssertUnwindSafe(|| start.start(session)))
                }
            };
            mem::DropGuard::dismiss(unwind_guard);

            let future = match started {
                Ok(future) => future,
                Err(payload) => {
                    Self::complete_on_session(raw, session, Err(payload));
                    return;
                }
            };

            // SAFETY: Still on `session`'s thread with `poll_state == Running` and `Stage` `Empty`.
            unsafe {
                *Self::stage_ptr(raw) = Stage::Running {
                    future,
                    panic_target,
                };
            }

            if header.state.load(Acquire) & CANCELLED != 0 || session.is_closed() {
                Self::cancel_on_session(raw, session);
                return;
            }
        }

        let unwind_guard = mem::DropGuard::new((raw, session), |(raw, session)| {
            Self::cancel_on_session(raw, session);
        });
        let raw_waker = RawWaker::new(raw.as_ptr().cast::<()>(), &WAKER_VTABLE);
        // SAFETY: `WAKER_VTABLE` upholds the `RawWaker` contract; `active_guard` keeps `raw` live
        // throughout `poll`, and `ManuallyDrop` avoids releasing the borrowed ref.
        let waker = mem::ManuallyDrop::new(unsafe { Waker::from_raw(raw_waker) });
        let mut cx = Context::from_waker(&waker);

        // SAFETY: We hold `poll_state == Running` on `session`'s thread; no re-entrant operation
        // touches `Stage` while `Running`, and `future` remains pinned inside `stage` until dropped.
        let poll_outcome = unsafe {
            let Stage::Running {
                future,
                panic_target,
            } = &mut *Self::stage_ptr(raw)
            else {
                unreachable!("started task must be in Stage::Running");
            };
            let panic_target = *panic_target;
            let future = Pin::new_unchecked(future);
            match panic_target {
                PanicTarget::Session => Ok(future.poll(&mut cx)),
                PanicTarget::Awaiter => {
                    panic::catch_unwind(AssertUnwindSafe(|| future.poll(&mut cx)))
                }
            }
        };
        mem::DropGuard::dismiss(unwind_guard);

        match poll_outcome {
            Ok(Poll::Ready(output)) => {
                Self::complete_on_session(raw, session, Ok(output));
            }
            Err(payload) => {
                Self::complete_on_session(raw, session, Err(payload));
            }
            Ok(Poll::Pending) => {
                // SAFETY: `poll_state` is accessed exclusively on `session`'s thread.
                let after_poll =
                    unsafe { mem::replace(&mut *header.poll_state.get(), PollState::Idle) };
                if header.state.load(Acquire) & CANCELLED != 0 || session.is_closed() {
                    Self::cancel_on_session(raw, session);
                } else if after_poll == PollState::RunningWoken {
                    schedule_by_ref(raw);
                } else if active_count(header.refs.load(Acquire)) == 1 {
                    Self::cancel_on_session(raw, session);
                }
            }
        }
        drop(active_guard);
    }

    unsafe fn drop_in_session(raw: NonNull<TaskHeader>) {
        let header = header_ref(raw);
        let prev = header.state.fetch_or(CLOSING_STAGE, AcqRel);
        if prev & (CLOSING_STAGE | FUTURE_GONE) != 0 {
            return;
        }
        // SAFETY: Caller is on the session's thread with no active borrow of `Stage`, and we won `CLOSING_STAGE`.
        let old_stage = unsafe { mem::replace(&mut *Self::stage_ptr(raw), Stage::Empty) };
        let finish = mem::DropGuard::new(raw, |raw| {
            let header = header_ref(raw);
            update_state(&header.state, FUTURE_GONE, UNSTARTED);
            header.awaiter.wake();
        });
        drop(old_stage);
        drop(finish);
    }

    unsafe fn drop_queued(raw: NonNull<TaskHeader>) {
        let header = header_ref(raw);
        let state = header.state.load(Acquire);
        if state & UNSTARTED != 0 && state & (CLOSING_STAGE | FUTURE_GONE) == 0 {
            let prev = header.state.fetch_or(CLOSING_STAGE, AcqRel);
            if prev & UNSTARTED != 0 && prev & (CLOSING_STAGE | FUTURE_GONE) == 0 {
                // SAFETY: While `UNSTARTED` and `QUEUED` were both set, this `TaskRef` held exclusive
                // ownership of `Stage::Unstarted`, whose factory `S` is `Send`.
                let old_stage = unsafe { mem::replace(&mut *Self::stage_ptr(raw), Stage::Empty) };
                let finish = mem::DropGuard::new(raw, |raw| {
                    let header = header_ref(raw);
                    update_state(&header.state, FUTURE_GONE, QUEUED | UNSTARTED);
                    header.awaiter.wake();
                    release_finished_active_ref(raw);
                });
                match old_stage {
                    Stage::Unstarted {
                        start,
                        panic_target: _,
                    } => drop(start),
                    Stage::Running { .. } | Stage::Output(_) | Stage::Empty => {
                        unreachable!("UNSTARTED is only set while Stage holds Unstarted")
                    }
                }
                drop(finish);
                return;
            }
        }
        header.state.fetch_and(!QUEUED, AcqRel);
        release_active_ref(raw);
    }

    unsafe fn poll_output(raw: NonNull<TaskHeader>, cx: &mut Context<'_>, out_ptr: *mut ()) {
        let out_ptr = out_ptr.cast::<Poll<Option<thread::Result<T>>>>();
        let header = header_ref(raw);

        let mut state = header.state.load(Acquire);
        if state & (OUTPUT_READY | FUTURE_GONE) == 0 {
            header.awaiter.register(cx.waker());
            state = header.state.load(Acquire);
            if state & (OUTPUT_READY | FUTURE_GONE) == 0 {
                return;
            }
            header.awaiter.take();
        }

        let prev = header.state.fetch_or(DETACHED | OUTPUT_TAKEN, AcqRel);
        let result = if prev & OUTPUT_READY != 0 && prev & OUTPUT_TAKEN == 0 {
            // SAFETY: We claimed `OUTPUT_TAKEN` after observing `OUTPUT_READY` (`AcqRel`).
            let old_stage = unsafe { mem::replace(&mut *Self::stage_ptr(raw), Stage::Empty) };
            match old_stage {
                Stage::Output(result) => Some(result),
                Stage::Unstarted { .. } | Stage::Running { .. } | Stage::Empty => {
                    unreachable!("OUTPUT_READY guarantees Stage::Output")
                }
            }
        } else {
            None
        };
        // SAFETY: `out_ptr` points to `SessionTask::poll_output`'s stack `Poll` slot.
        unsafe { *out_ptr = Poll::Ready(result) };
    }

    unsafe fn detach_task(raw: NonNull<TaskHeader>) {
        let header = header_ref(raw);
        let prev = header.state.fetch_or(DETACHED, AcqRel);
        if prev & OUTPUT_READY != 0 {
            let release = mem::DropGuard::new(raw, release_finished_active_ref);
            if header.state.fetch_or(OUTPUT_TAKEN, AcqRel) & OUTPUT_TAKEN == 0 {
                // SAFETY: We claimed `OUTPUT_TAKEN` after observing `OUTPUT_READY` (`AcqRel`), and
                // `SessionTask<T>` is on the session thread whenever `T: !Send`.
                let old_stage = unsafe { mem::replace(&mut *Self::stage_ptr(raw), Stage::Empty) };
                drop(old_stage);
            }
            drop(release);
            return;
        }
        release_active_ref(raw);
    }

    unsafe fn cancel_task(raw: NonNull<TaskHeader>) {
        let header = header_ref(raw);
        let prev = header.state.fetch_or(CANCELLED | DETACHED, AcqRel);
        if prev & OUTPUT_READY != 0 {
            let release = mem::DropGuard::new(raw, release_finished_active_ref);
            if header.state.fetch_or(OUTPUT_TAKEN, AcqRel) & OUTPUT_TAKEN == 0 {
                // SAFETY: We claimed `OUTPUT_TAKEN` after observing `OUTPUT_READY` (`AcqRel`), and
                // `SessionTask<T>` is on the session thread whenever `T: !Send`.
                let old_stage = unsafe { mem::replace(&mut *Self::stage_ptr(raw), Stage::Empty) };
                drop(old_stage);
            }
            drop(release);
            return;
        }
        if prev & (CLOSING_STAGE | FUTURE_GONE) == 0 {
            schedule_consuming_ref(raw);
            return;
        }
        release_finished_active_ref(raw);
    }

    unsafe fn dealloc(raw: NonNull<TaskHeader>) {
        // SAFETY: `refs` reached 0 after an `Acquire` fence, so no other references exist.
        debug_assert!(matches!(unsafe { &*Self::stage_ptr(raw) }, Stage::Empty));
        let cell_ptr = raw.as_ptr().cast::<Self>();
        // SAFETY: `cell_ptr` was allocated via `Box::into_raw`, `Stage` is `Stage::Empty`,
        // and no live references to `cell_ptr` remain.
        drop(unsafe { Box::from_raw(cell_ptr) });
    }
}

/// Awaits a task that runs on a session. Dropping it cancels the task.
pub(crate) struct SessionTask<T> {
    raw: Option<NonNull<TaskHeader>>,
    _marker: PhantomData<T>,
}

// SAFETY: `SessionTask<T>` only exposes `T` (never `F`, which stays on the session thread),
// so moving `SessionTask<T>` across threads is sound whenever `T: Send`.
unsafe impl<T: Send> Send for SessionTask<T> {}
// SAFETY: `&SessionTask<T>` only reads atomic state (`is_finished`), matching `async_task::Task`.
unsafe impl<T: Sync> Sync for SessionTask<T> {}

impl<T> Unpin for SessionTask<T> {}

impl<T> SessionTask<T> {
    fn cancelled() -> Self {
        Self {
            raw: None,
            _marker: PhantomData,
        }
    }

    pub(crate) fn is_finished(&self) -> bool {
        match self.raw {
            Some(raw) => header_ref(raw).state.load(Acquire) & FUTURE_GONE != 0,
            None => true,
        }
    }

    pub(crate) fn detach(mut self) {
        if let Some(raw) = self.raw.take() {
            // SAFETY: `self` owns the unique `SessionTask` handle and its active/raw ref.
            unsafe { (header_ref(raw).vtable.detach_task)(raw) };
        }
    }

    /// Resolves to `None` if the task was cancelled. Resumes the task's panic, if any.
    pub(crate) fn poll_output(&mut self, cx: &mut Context<'_>) -> Poll<Option<T>> {
        let Some(raw) = self.raw else {
            return Poll::Ready(None);
        };
        let mut out = Poll::<Option<thread::Result<T>>>::Pending;
        // SAFETY: `raw` was created for `TaskCell<_, _, T>` and `out` has matching `T`.
        unsafe { (header_ref(raw).vtable.poll_output)(raw, cx, (&raw mut out).cast::<()>()) };
        match out {
            Poll::Pending => Poll::Pending,
            Poll::Ready(result) => {
                self.raw = None;
                release_finished_active_ref(raw);
                match result {
                    Some(Ok(output)) => Poll::Ready(Some(output)),
                    Some(Err(payload)) => panic::resume_unwind(payload),
                    None => Poll::Ready(None),
                }
            }
        }
    }
}

impl<T> Drop for SessionTask<T> {
    fn drop(&mut self) {
        if let Some(raw) = self.raw.take() {
            // SAFETY: `self` owns the unique `SessionTask` handle and its active/raw ref.
            unsafe { (header_ref(raw).vtable.cancel_task)(raw) };
        }
    }
}
