use std::{
    collections::{HashMap, VecDeque},
    rc::Rc,
    sync::OnceLock,
    time::{Duration, Instant},
};

use gpui::{Pixels, PlatformInput, Point, TouchEvent, TouchId, TouchPhase};
use smallvec::SmallVec;
use windows::Win32::{
    Foundation::{HWND, LPARAM, POINT, WPARAM},
    Graphics::Gdi::ScreenToClient,
    System::{
        Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
        SystemInformation::GetTickCount,
    },
    UI::{
        Input::Pointer::{GetPointerInfo, GetPointerInfoHistory, POINTER_INFO},
        WindowsAndMessaging::{
            POINTER_MESSAGE_FLAG_CANCELED, PT_TOUCH, WM_POINTERCAPTURECHANGED, WM_POINTERDOWN,
            WM_POINTERENTER, WM_POINTERLEAVE, WM_POINTERUP, WM_POINTERUPDATE,
        },
    },
};

use super::WindowsWindowInner;
use crate::util::{HiLoWord, logical_point};

/// Queues touch events captured synchronously inside the window procedure for
/// ordered delivery on GPUI's foreground executor.
#[derive(Default)]
pub(super) struct TouchDispatchQueue {
    events: VecDeque<TouchEvent>,
    scheduled: bool,
}

/// Maps Win32 `WM_POINTER*` touchscreen contacts onto GPUI's `TouchEvent` stream.
///
/// Windows recycles 16-bit pointer IDs once a contact ends, whereas GPUI expects
/// each contact to have a distinct [`TouchId`]. Tracking pointer sequences here
/// also keeps consumption vs. `DefWindowProcW` delegation consistent across an
/// entire pointer lifecycle and retains the last known logical position and
/// timestamp policy for messages like `WM_POINTERCAPTURECHANGED` that carry no
/// coordinates or sample times.
#[derive(Default)]
pub(super) struct TouchTracker {
    next_id: u64,
    pointers: HashMap<u16, TrackedPointer>,
}

#[derive(Clone, Copy)]
enum TrackedPointer {
    /// Consumed `WM_POINTERENTER` for a touch pointer; keep consuming until the
    /// contact starts or leaves.
    Entered,
    /// Active touch contact with a live `TouchId` in GPUI.
    Active(ActiveTouch),
    /// Ended or cancelled touch contact waiting for its trailing `WM_POINTERLEAVE`
    /// so the whole sequence stays consumed consistently.
    Ended,
    /// Pointer sequence was left to `DefWindowProcW` because `GetPointerInfo`
    /// failed on `WM_POINTERENTER`; keep passing through until it ends.
    Passthrough,
}

#[derive(Clone, Copy)]
struct ActiveTouch {
    id: TouchId,
    last_position: Point<Pixels>,
    /// `Some` iff this contact started with hardware sample timestamps.
    /// Per `TouchEvent::timestamp`, a contact either carries sample times on every
    /// event or on none.
    last_timestamp: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PointerMessage {
    Enter,
    Down,
    Update,
    Up,
    CaptureChanged,
    Leave,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PointerDevice {
    /// `GetPointerInfo` succeeded with `PT_TOUCH`.
    Touch,
    /// `GetPointerInfo` succeeded with a non-touch pointer type (mouse, pen, touchpad).
    NonTouch,
    /// `GetPointerInfo` failed.
    Unknown,
}

#[derive(Clone, Copy, Debug)]
struct TouchSample {
    position: Point<Pixels>,
    predicted_position: Option<Point<Pixels>>,
    timestamp: Option<Instant>,
}

#[derive(Debug)]
struct PointerHandling {
    consume: bool,
    events: SmallVec<[TouchEvent; 4]>,
}

impl PointerHandling {
    fn passthrough(events: SmallVec<[TouchEvent; 4]>) -> Self {
        Self {
            consume: false,
            events,
        }
    }

    fn consumed(events: SmallVec<[TouchEvent; 4]>) -> Self {
        Self {
            consume: true,
            events,
        }
    }
}

fn cancelled_event(contact: ActiveTouch) -> TouchEvent {
    TouchEvent {
        id: contact.id,
        phase: TouchPhase::Cancelled,
        position: contact.last_position,
        predicted_position: None,
        force: None,
        timestamp: contact.last_timestamp,
    }
}

impl TouchTracker {
    fn start_contact(
        &mut self,
        pointer_id: u16,
        position: Point<Pixels>,
        timestamp: Option<Instant>,
    ) -> TouchEvent {
        self.next_id += 1;
        let id = TouchId(self.next_id);
        self.pointers.insert(
            pointer_id,
            TrackedPointer::Active(ActiveTouch {
                id,
                last_position: position,
                last_timestamp: timestamp,
            }),
        );
        TouchEvent {
            id,
            phase: TouchPhase::Started,
            position,
            predicted_position: None,
            force: None,
            timestamp,
        }
    }

    fn update_active(
        &mut self,
        pointer_id: u16,
        position: Point<Pixels>,
        predicted_position: Option<Point<Pixels>>,
        timestamp: Instant,
    ) -> Option<TouchEvent> {
        let Some(TrackedPointer::Active(contact)) = self.pointers.get_mut(&pointer_id) else {
            return None;
        };
        contact.last_position = position;
        contact.last_timestamp = contact
            .last_timestamp
            .map(|previous| timestamp.max(previous));
        Some(TouchEvent {
            id: contact.id,
            phase: TouchPhase::Moved,
            position,
            predicted_position,
            force: None,
            timestamp: contact.last_timestamp,
        })
    }

    fn finish_active(
        &mut self,
        pointer_id: u16,
        phase: TouchPhase,
        position: Option<Point<Pixels>>,
        timestamp: Instant,
        next_state: Option<TrackedPointer>,
    ) -> Option<TouchEvent> {
        let previous = match next_state {
            Some(state) => self.pointers.insert(pointer_id, state),
            None => self.pointers.remove(&pointer_id),
        };
        let Some(TrackedPointer::Active(contact)) = previous else {
            return None;
        };
        let event_timestamp = contact
            .last_timestamp
            .map(|previous| timestamp.max(previous));
        Some(TouchEvent {
            id: contact.id,
            phase,
            position: position.unwrap_or(contact.last_position),
            predicted_position: None,
            force: None,
            timestamp: event_timestamp,
        })
    }

    /// Processes a Win32 pointer message, deciding both whether to consume the
    /// message (`Some(0)`) or leave it to `DefWindowProcW` (`None`), and which
    /// GPUI `TouchEvent`s to emit.
    ///
    /// `collect_samples` is invoked only when contact coordinates are needed and
    /// must return samples in oldest-first order.
    ///
    /// `received_at` stands in for a sample time Windows did not report. Repeating
    /// the previous sample's time instead would hide a pause before the release,
    /// and the recognizer would fling a finger that had already stopped.
    fn handle_message(
        &mut self,
        pointer_id: u16,
        message: PointerMessage,
        canceled: bool,
        device: PointerDevice,
        received_at: Instant,
        collect_samples: impl FnOnce() -> SmallVec<[TouchSample; 8]>,
    ) -> PointerHandling {
        let mut events = SmallVec::new();

        if device == PointerDevice::NonTouch {
            // If Windows reused a pointer ID whose touch termination was missed
            // for a non-touch device (pen, mouse, touchpad), cancel the stale
            // touch and let default handling process the new device's message.
            if let Some(TrackedPointer::Active(stale)) = self.pointers.remove(&pointer_id) {
                events.push(cancelled_event(stale));
            }
            return PointerHandling::passthrough(events);
        }

        match message {
            PointerMessage::Enter => {
                if let Some(TrackedPointer::Active(stale)) = self.pointers.remove(&pointer_id) {
                    events.push(cancelled_event(stale));
                }
                if canceled {
                    return if device == PointerDevice::Touch {
                        PointerHandling::consumed(events)
                    } else {
                        PointerHandling::passthrough(events)
                    };
                }
                match device {
                    PointerDevice::Touch => {
                        self.pointers.insert(pointer_id, TrackedPointer::Entered);
                        PointerHandling::consumed(events)
                    }
                    PointerDevice::Unknown => {
                        self.pointers
                            .insert(pointer_id, TrackedPointer::Passthrough);
                        PointerHandling::passthrough(events)
                    }
                    PointerDevice::NonTouch => unreachable!(),
                }
            }
            PointerMessage::Down => {
                let state = self.pointers.get(&pointer_id).copied();
                match state {
                    Some(TrackedPointer::Passthrough) => {
                        return PointerHandling::passthrough(events);
                    }
                    None if device == PointerDevice::Unknown => {
                        return PointerHandling::passthrough(events);
                    }
                    _ => {}
                }

                if canceled {
                    if let Some(event) = self.finish_active(
                        pointer_id,
                        TouchPhase::Cancelled,
                        None,
                        received_at,
                        Some(TrackedPointer::Ended),
                    ) {
                        events.push(event);
                    } else {
                        self.pointers.insert(pointer_id, TrackedPointer::Ended);
                    }
                    return PointerHandling::consumed(events);
                }

                let samples = collect_samples();
                let Some((first, rest)) = samples.split_first() else {
                    return match state {
                        Some(TrackedPointer::Active(stale)) => {
                            events.push(cancelled_event(stale));
                            self.pointers.insert(pointer_id, TrackedPointer::Entered);
                            PointerHandling::consumed(events)
                        }
                        Some(TrackedPointer::Entered | TrackedPointer::Ended) => {
                            self.pointers.insert(pointer_id, TrackedPointer::Entered);
                            PointerHandling::consumed(events)
                        }
                        None => PointerHandling::passthrough(events),
                        Some(TrackedPointer::Passthrough) => unreachable!(),
                    };
                };

                // If Windows reused a pointer ID whose terminal message was missed,
                // close the stale contact first so GPUI's recognizer drops it.
                if let Some(TrackedPointer::Active(stale)) = state {
                    events.push(cancelled_event(stale));
                }
                events.push(self.start_contact(pointer_id, first.position, first.timestamp));
                for (index, sample) in rest.iter().enumerate() {
                    let predicted = if index + 1 == rest.len() {
                        sample.predicted_position
                    } else {
                        None
                    };
                    if let Some(event) = self.update_active(
                        pointer_id,
                        sample.position,
                        predicted,
                        sample.timestamp.unwrap_or(received_at),
                    ) {
                        events.push(event);
                    }
                }
                PointerHandling::consumed(events)
            }
            PointerMessage::Update => match self.pointers.get(&pointer_id).copied() {
                None | Some(TrackedPointer::Passthrough) => PointerHandling::passthrough(events),
                Some(TrackedPointer::Entered) => {
                    if canceled {
                        self.pointers.insert(pointer_id, TrackedPointer::Ended);
                    }
                    PointerHandling::consumed(events)
                }
                Some(TrackedPointer::Ended) => PointerHandling::consumed(events),
                Some(TrackedPointer::Active(_)) => {
                    if canceled {
                        if let Some(event) = self.finish_active(
                            pointer_id,
                            TouchPhase::Cancelled,
                            None,
                            received_at,
                            Some(TrackedPointer::Ended),
                        ) {
                            events.push(event);
                        }
                    } else {
                        let samples = collect_samples();
                        for (index, sample) in samples.iter().enumerate() {
                            let predicted = if index + 1 == samples.len() {
                                sample.predicted_position
                            } else {
                                None
                            };
                            if let Some(event) = self.update_active(
                                pointer_id,
                                sample.position,
                                predicted,
                                sample.timestamp.unwrap_or(received_at),
                            ) {
                                events.push(event);
                            }
                        }
                    }
                    PointerHandling::consumed(events)
                }
            },
            PointerMessage::Up => match self.pointers.get(&pointer_id).copied() {
                None | Some(TrackedPointer::Passthrough) => PointerHandling::passthrough(events),
                Some(TrackedPointer::Entered | TrackedPointer::Ended) => {
                    self.pointers.insert(pointer_id, TrackedPointer::Ended);
                    PointerHandling::consumed(events)
                }
                Some(TrackedPointer::Active(_)) => {
                    if canceled {
                        if let Some(event) = self.finish_active(
                            pointer_id,
                            TouchPhase::Cancelled,
                            None,
                            received_at,
                            Some(TrackedPointer::Ended),
                        ) {
                            events.push(event);
                        }
                    } else {
                        let samples = collect_samples();
                        if let Some((last, preceding)) = samples.split_last() {
                            for sample in preceding {
                                if let Some(event) = self.update_active(
                                    pointer_id,
                                    sample.position,
                                    None,
                                    sample.timestamp.unwrap_or(received_at),
                                ) {
                                    events.push(event);
                                }
                            }
                            if let Some(event) = self.finish_active(
                                pointer_id,
                                TouchPhase::Ended,
                                Some(last.position),
                                last.timestamp.unwrap_or(received_at),
                                Some(TrackedPointer::Ended),
                            ) {
                                events.push(event);
                            }
                        } else if let Some(event) = self.finish_active(
                            pointer_id,
                            TouchPhase::Ended,
                            None,
                            received_at,
                            Some(TrackedPointer::Ended),
                        ) {
                            events.push(event);
                        }
                    }
                    PointerHandling::consumed(events)
                }
            },
            PointerMessage::CaptureChanged | PointerMessage::Leave => {
                match self.pointers.remove(&pointer_id) {
                    None | Some(TrackedPointer::Passthrough) => {
                        PointerHandling::passthrough(events)
                    }
                    Some(TrackedPointer::Entered | TrackedPointer::Ended) => {
                        PointerHandling::consumed(events)
                    }
                    Some(TrackedPointer::Active(contact)) => {
                        events.push(cancelled_event(contact));
                        PointerHandling::consumed(events)
                    }
                }
            }
        }
    }
}

fn qpc_frequency() -> u64 {
    static FREQ: OnceLock<u64> = OnceLock::new();
    *FREQ.get_or_init(|| {
        let mut freq = 0i64;
        // SAFETY: `freq` is a writable local.
        if unsafe { QueryPerformanceFrequency(&mut freq) }.is_ok() && freq > 0 {
            freq as u64
        } else {
            0
        }
    })
}

fn current_qpc() -> u64 {
    let mut counter = 0i64;
    // SAFETY: `counter` is a writable local.
    if unsafe { QueryPerformanceCounter(&mut counter) }.is_ok() && counter > 0 {
        counter as u64
    } else {
        0
    }
}

fn timestamp_from_qpc(sample_qpc: u64, now_qpc: u64, freq: u64, now: Instant) -> Option<Instant> {
    if sample_qpc == 0 || now_qpc == 0 || freq == 0 {
        return None;
    }
    let delta_ticks = now_qpc.saturating_sub(sample_qpc);
    let nanos = (u128::from(delta_ticks) * 1_000_000_000u128) / u128::from(freq);
    let age = Duration::from_nanos(u64::try_from(nanos).ok()?);
    now.checked_sub(age)
}

fn timestamp_from_tick_ms(sample_ms: u32, now_ms: u32, now: Instant) -> Option<Instant> {
    if sample_ms == 0 {
        return None;
    }
    let delta_ms = now_ms.wrapping_sub(sample_ms);
    // Treat wrap-around differences above half the 32-bit range as samples stamped
    // slightly ahead of `now_ms`, clamped to `now`.
    let age_ms = if delta_ms > i32::MAX as u32 {
        0
    } else {
        delta_ms
    };
    now.checked_sub(Duration::from_millis(u64::from(age_ms)))
}

fn collect_pointer_history_newest_first(
    pointer_id: u32,
    latest: &POINTER_INFO,
) -> SmallVec<[POINTER_INFO; 8]> {
    if latest.historyCount <= 1 {
        return SmallVec::from_slice(&[*latest]);
    }
    let mut count = latest.historyCount;
    let mut history: SmallVec<[POINTER_INFO; 8]> =
        smallvec::smallvec![POINTER_INFO::default(); count as usize];
    // SAFETY: `history` is initialized with `count` entries. On a smaller buffer,
    // `GetPointerInfoHistory` writes up to the provided capacity and sets `count`
    // to the total available count, so `truncate` (never `set_len`) keeps the
    // slice within initialized bounds.
    let result =
        unsafe { GetPointerInfoHistory(pointer_id, &mut count, Some(history.as_mut_ptr())) };
    if result.is_ok() && count > 0 {
        history.truncate(count as usize);
        history
    } else {
        SmallVec::from_slice(&[*latest])
    }
}

/// Converts a newest-first `GetPointerInfoHistory` slice into oldest-first
/// logical `TouchSample`s.
fn samples_from_newest_first_history(
    entries_newest_first: &[POINTER_INFO],
    now_qpc: u64,
    freq: u64,
    now_ms: u32,
    now: Instant,
    mut to_logical: impl FnMut(POINT) -> Option<Point<Pixels>>,
) -> SmallVec<[TouchSample; 8]> {
    entries_newest_first
        .iter()
        .rev()
        .filter_map(|entry| {
            let position = to_logical(entry.ptPixelLocationRaw)?;
            let predicted_position = if entry.ptPixelLocation != entry.ptPixelLocationRaw {
                to_logical(entry.ptPixelLocation)
            } else {
                None
            };
            let timestamp = timestamp_from_qpc(entry.PerformanceCount, now_qpc, freq, now)
                .or_else(|| timestamp_from_tick_ms(entry.dwTime, now_ms, now));
            Some(TouchSample {
                position,
                predicted_position,
                timestamp,
            })
        })
        .collect()
}

fn screen_to_logical(hwnd: HWND, mut screen_pt: POINT, scale_factor: f32) -> Option<Point<Pixels>> {
    // SAFETY: `hwnd` is the window receiving the pointer message and `screen_pt` is a writable local.
    unsafe { ScreenToClient(hwnd, &mut screen_pt) }
        .as_bool()
        .then(|| logical_point(screen_pt.x as f32, screen_pt.y as f32, scale_factor))
}

impl WindowsWindowInner {
    pub(super) fn enqueue_touch_events(
        self: &Rc<Self>,
        events: impl IntoIterator<Item = TouchEvent>,
    ) {
        let should_spawn = {
            let mut queue = self.state.touch_dispatch.borrow_mut();
            let before = queue.events.len();
            queue.events.extend(events);
            if queue.events.len() == before || queue.scheduled {
                false
            } else {
                queue.scheduled = true;
                true
            }
        };
        if !should_spawn {
            return;
        }
        // Defer GPUI window updates out of the synchronous Win32 window procedure
        // so re-entrant pointer messages (such as `WM_POINTERCAPTURECHANGED`) do
        // not double-borrow `App` or drop events.
        let window = Rc::downgrade(self);
        self.resources
            .executor
            .spawn(async move {
                if let Some(window) = window.upgrade() {
                    window.state.touch_dispatch.borrow_mut().scheduled = false;
                    window.drain_touch_events();
                }
            })
            .detach();
    }

    /// Delivers queued touches in order.
    ///
    /// Keyboard and mouse messages reach GPUI synchronously, so their handlers
    /// call this first: otherwise a key pressed after a tap could overtake it and
    /// go to the previously focused element.
    pub(super) fn drain_touch_events(&self) {
        loop {
            if self.destroyed.get() {
                self.state.touch_dispatch.borrow_mut().events.clear();
                return;
            }
            // While another event is being delivered, leave the touches queued for
            // the delivery in progress or the next drain.
            let Some(mut func) = self.state.callbacks.input.take() else {
                return;
            };
            let event = self.state.touch_dispatch.borrow_mut().events.pop_front();
            let drained = event.is_none();
            if let Some(event) = event {
                func(PlatformInput::Touch(event));
            }
            self.state.callbacks.input.set(Some(func));
            if drained {
                return;
            }
        }
    }

    pub(super) fn handle_pointer_msg(
        self: &Rc<Self>,
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Option<isize> {
        let pointer_id = wparam.loword();
        let message = match msg {
            WM_POINTERENTER => PointerMessage::Enter,
            WM_POINTERDOWN => PointerMessage::Down,
            WM_POINTERUPDATE => PointerMessage::Update,
            WM_POINTERUP => PointerMessage::Up,
            WM_POINTERCAPTURECHANGED => PointerMessage::CaptureChanged,
            WM_POINTERLEAVE => PointerMessage::Leave,
            _ => return None,
        };
        let received_at = Instant::now();
        let canceled = (u32::from(wparam.hiword()) & POINTER_MESSAGE_FLAG_CANCELED) != 0;

        let mut info = POINTER_INFO::default();
        // SAFETY: `info` is a writable local for the duration of this call.
        let has_info = unsafe { GetPointerInfo(u32::from(pointer_id), &mut info) }.is_ok();
        let device = if !has_info {
            PointerDevice::Unknown
        } else if info.pointerType == PT_TOUCH {
            PointerDevice::Touch
        } else {
            PointerDevice::NonTouch
        };

        let scale_factor = self.state.scale_factor.get();
        let handling = self.state.touch_tracker.borrow_mut().handle_message(
            pointer_id,
            message,
            canceled,
            device,
            received_at,
            || {
                if has_info {
                    let history =
                        collect_pointer_history_newest_first(u32::from(pointer_id), &info);
                    let now = Instant::now();
                    let freq = qpc_frequency();
                    let now_qpc = current_qpc();
                    // SAFETY: `GetTickCount` has no preconditions.
                    let now_ms = unsafe { GetTickCount() };
                    samples_from_newest_first_history(&history, now_qpc, freq, now_ms, now, |pt| {
                        screen_to_logical(hwnd, pt, scale_factor)
                    })
                } else {
                    let screen_pt = POINT {
                        x: lparam.signed_loword().into(),
                        y: lparam.signed_hiword().into(),
                    };
                    screen_to_logical(hwnd, screen_pt, scale_factor)
                        .map(|position| TouchSample {
                            position,
                            predicted_position: None,
                            timestamp: None,
                        })
                        .into_iter()
                        .collect()
                }
            },
        );

        if !handling.events.is_empty() {
            self.enqueue_touch_events(handling.events);
        }

        // Consume handled touch pointer messages so `DefWindowProcW` does not promote
        // them into duplicate compatibility mouse input.
        handling.consume.then_some(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px};

    fn sample(x: f32, y: f32, timestamp: Option<Instant>) -> TouchSample {
        TouchSample {
            position: point(px(x), px(y)),
            predicted_position: None,
            timestamp,
        }
    }

    fn send(
        tracker: &mut TouchTracker,
        pointer_id: u16,
        message: PointerMessage,
        device: PointerDevice,
        samples: &[TouchSample],
    ) -> PointerHandling {
        send_at(
            tracker,
            pointer_id,
            message,
            device,
            Instant::now(),
            samples,
        )
    }

    fn send_at(
        tracker: &mut TouchTracker,
        pointer_id: u16,
        message: PointerMessage,
        device: PointerDevice,
        received_at: Instant,
        samples: &[TouchSample],
    ) -> PointerHandling {
        tracker.handle_message(pointer_id, message, false, device, received_at, || {
            SmallVec::from_slice(samples)
        })
    }

    #[test]
    fn contact_lifecycle_and_reused_pointer_ids() {
        let mut tracker = TouchTracker::default();
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(8);
        let t2 = t1 + Duration::from_millis(8);

        let enter = send(
            &mut tracker,
            10,
            PointerMessage::Enter,
            PointerDevice::Touch,
            &[],
        );
        assert!(enter.consume);
        assert!(enter.events.is_empty());

        let down = send(
            &mut tracker,
            10,
            PointerMessage::Down,
            PointerDevice::Touch,
            &[sample(10., 20., Some(t0))],
        );
        assert!(down.consume);
        assert_eq!(down.events.len(), 1);
        assert_eq!(down.events[0].phase, TouchPhase::Started);
        assert_eq!(down.events[0].position, point(px(10.), px(20.)));
        assert_eq!(down.events[0].timestamp, Some(t0));
        let first_id = down.events[0].id;

        let moved = send(
            &mut tracker,
            10,
            PointerMessage::Update,
            PointerDevice::Touch,
            &[sample(12., 40., Some(t1))],
        );
        assert!(moved.consume);
        assert_eq!(moved.events.len(), 1);
        assert_eq!(
            (moved.events[0].id, moved.events[0].phase),
            (first_id, TouchPhase::Moved)
        );

        let up = send(
            &mut tracker,
            10,
            PointerMessage::Up,
            PointerDevice::Touch,
            &[sample(12., 50., Some(t2))],
        );
        assert!(up.consume);
        assert_eq!(up.events.len(), 1);
        assert_eq!(
            (up.events[0].id, up.events[0].phase),
            (first_id, TouchPhase::Ended)
        );

        // Trailing leave stays consumed consistently and clears the sequence.
        let leave = send(
            &mut tracker,
            10,
            PointerMessage::Leave,
            PointerDevice::Touch,
            &[],
        );
        assert!(leave.consume);
        assert!(leave.events.is_empty());

        // Stray follow-up messages after leave are not consumed and produce no events.
        let stray = send(
            &mut tracker,
            10,
            PointerMessage::Update,
            PointerDevice::Touch,
            &[sample(12., 60., Some(t2))],
        );
        assert!(!stray.consume);
        assert!(stray.events.is_empty());

        // Reusing the same Win32 pointer ID allocates a fresh GPUI TouchId.
        let next = send(
            &mut tracker,
            10,
            PointerMessage::Down,
            PointerDevice::Touch,
            &[sample(1., 2., Some(t2))],
        );
        assert!(next.consume);
        assert_eq!(next.events.len(), 1);
        assert_ne!(next.events[0].id, first_id);
        assert_eq!(next.events[0].phase, TouchPhase::Started);
    }

    #[test]
    fn coalesced_history_replays_oldest_first_and_predicts_only_latest() {
        let mut tracker = TouchTracker::default();
        let now = Instant::now();
        let freq = 10_000_000u64;
        let now_qpc = 1_200_000u64;
        let now_ms = 500u32;

        // Win32 `GetPointerInfoHistory` returns newest first: 4 ms ago, then 8 ms ago.
        let mut newest = POINTER_INFO::default();
        newest.ptPixelLocationRaw = POINT { x: 200, y: 350 };
        newest.ptPixelLocation = POINT { x: 200, y: 336 };
        newest.PerformanceCount = now_qpc - 40_000;

        let mut older = POINTER_INFO::default();
        older.ptPixelLocationRaw = POINT { x: 200, y: 380 };
        older.ptPixelLocation = POINT { x: 200, y: 370 };
        older.PerformanceCount = now_qpc - 80_000;

        let samples =
            samples_from_newest_first_history(&[newest, older], now_qpc, freq, now_ms, now, |pt| {
                Some(logical_point(pt.x as f32, pt.y as f32, 2.0))
            });
        assert_eq!(samples.len(), 2);
        assert_eq!(samples[0].position, point(px(100.), px(190.)));
        assert_eq!(samples[1].position, point(px(100.), px(175.)));

        let t0 = now - Duration::from_millis(12);
        let down = send(
            &mut tracker,
            3,
            PointerMessage::Down,
            PointerDevice::Touch,
            &[sample(100., 200., Some(t0))],
        );
        let id = down.events[0].id;

        let updates = send(
            &mut tracker,
            3,
            PointerMessage::Update,
            PointerDevice::Touch,
            &samples,
        );
        assert!(updates.consume);
        assert_eq!(updates.events.len(), 2);
        assert_eq!(updates.events[0].id, id);
        assert_eq!(updates.events[0].position, point(px(100.), px(190.)));
        assert_eq!(updates.events[0].predicted_position, None);
        assert_eq!(
            updates.events[0].timestamp,
            Some(now - Duration::from_millis(8))
        );

        assert_eq!(updates.events[1].id, id);
        assert_eq!(updates.events[1].position, point(px(100.), px(175.)));
        assert_eq!(
            updates.events[1].predicted_position,
            Some(point(px(100.), px(168.)))
        );
        assert_eq!(
            updates.events[1].timestamp,
            Some(now - Duration::from_millis(4))
        );

        let up = send(
            &mut tracker,
            3,
            PointerMessage::Up,
            PointerDevice::Touch,
            &[
                sample(100., 160., Some(now - Duration::from_millis(2))),
                sample(100., 150., Some(now)),
            ],
        );
        assert!(up.consume);
        assert_eq!(up.events.len(), 2);
        assert_eq!(
            (up.events[0].phase, up.events[0].position),
            (TouchPhase::Moved, point(px(100.), px(160.)))
        );
        assert_eq!(
            (up.events[1].phase, up.events[1].position),
            (TouchPhase::Ended, point(px(100.), px(150.)))
        );
    }

    #[test]
    fn cancel_uses_last_position_without_affecting_other_contacts() {
        let mut tracker = TouchTracker::default();
        let first = send(
            &mut tracker,
            1,
            PointerMessage::Down,
            PointerDevice::Touch,
            &[sample(20., 30., None)],
        );
        let second = send(
            &mut tracker,
            2,
            PointerMessage::Down,
            PointerDevice::Touch,
            &[sample(80., 90., None)],
        );
        send(
            &mut tracker,
            1,
            PointerMessage::Update,
            PointerDevice::Touch,
            &[sample(25., 60., None)],
        );

        let cancelled = send(
            &mut tracker,
            1,
            PointerMessage::CaptureChanged,
            PointerDevice::Unknown,
            &[],
        );
        assert!(cancelled.consume);
        assert_eq!(cancelled.events.len(), 1);
        assert_eq!(cancelled.events[0].id, first.events[0].id);
        assert_eq!(cancelled.events[0].phase, TouchPhase::Cancelled);
        assert_eq!(cancelled.events[0].position, point(px(25.), px(60.)));

        let ended = send(
            &mut tracker,
            2,
            PointerMessage::Up,
            PointerDevice::Unknown,
            &[],
        );
        assert!(ended.consume);
        assert_eq!(ended.events.len(), 1);
        assert_eq!(ended.events[0].id, second.events[0].id);
        assert_eq!(ended.events[0].phase, TouchPhase::Ended);
        assert_eq!(ended.events[0].position, point(px(80.), px(90.)));
    }

    #[test]
    fn duplicate_down_and_non_touch_reuse_cancel_stale_contact() {
        let mut tracker = TouchTracker::default();
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(10);

        let first = send(
            &mut tracker,
            4,
            PointerMessage::Down,
            PointerDevice::Touch,
            &[sample(10., 10., Some(t0))],
        );
        let second = send(
            &mut tracker,
            4,
            PointerMessage::Down,
            PointerDevice::Touch,
            &[sample(50., 60., Some(t1))],
        );
        assert!(second.consume);
        assert_eq!(second.events.len(), 2);
        assert_eq!(
            (
                second.events[0].id,
                second.events[0].phase,
                second.events[0].position,
                second.events[0].timestamp
            ),
            (
                first.events[0].id,
                TouchPhase::Cancelled,
                point(px(10.), px(10.)),
                Some(t0)
            )
        );
        assert_ne!(second.events[1].id, first.events[0].id);
        assert_eq!(
            (
                second.events[1].phase,
                second.events[1].position,
                second.events[1].timestamp
            ),
            (TouchPhase::Started, point(px(50.), px(60.)), Some(t1))
        );

        // If a non-touch pointer reuses ID 4, cancel the stale touch and fall through.
        let stale = send(
            &mut tracker,
            4,
            PointerMessage::Down,
            PointerDevice::NonTouch,
            &[],
        );
        assert!(!stale.consume);
        assert_eq!(stale.events.len(), 1);
        assert_eq!(
            (
                stale.events[0].id,
                stale.events[0].phase,
                stale.events[0].position,
                stale.events[0].timestamp
            ),
            (
                second.events[1].id,
                TouchPhase::Cancelled,
                point(px(50.), px(60.)),
                Some(t1)
            )
        );

        let follow_up = send(
            &mut tracker,
            4,
            PointerMessage::Up,
            PointerDevice::NonTouch,
            &[],
        );
        assert!(!follow_up.consume);
        assert!(follow_up.events.is_empty());
    }

    #[test]
    fn pointer_info_failures_keep_sequence_handling_consistent() {
        let mut tracker = TouchTracker::default();

        // Case 1: `GetPointerInfo` fails on an untracked `DOWN`, then succeeds on
        // `UPDATE` / `UP` / `LEAVE`. The entire sequence must stay passed through
        // to `DefWindowProcW` so compatibility mouse input is never left stuck down.
        let down = send(
            &mut tracker,
            20,
            PointerMessage::Down,
            PointerDevice::Unknown,
            &[sample(10., 10., None)],
        );
        assert!(!down.consume);
        assert!(down.events.is_empty());

        let update = send(
            &mut tracker,
            20,
            PointerMessage::Update,
            PointerDevice::Touch,
            &[sample(15., 20., None)],
        );
        assert!(!update.consume);
        assert!(update.events.is_empty());

        let up = send(
            &mut tracker,
            20,
            PointerMessage::Up,
            PointerDevice::Touch,
            &[sample(15., 20., None)],
        );
        assert!(!up.consume);
        assert!(up.events.is_empty());

        let leave = send(
            &mut tracker,
            20,
            PointerMessage::Leave,
            PointerDevice::Touch,
            &[],
        );
        assert!(!leave.consume);
        assert!(leave.events.is_empty());

        // Case 2: `GetPointerInfo` fails on `ENTER`, then succeeds on `DOWN`..`LEAVE`.
        // The entire sequence stays passed through until `LEAVE` clears it.
        assert!(
            !send(
                &mut tracker,
                21,
                PointerMessage::Enter,
                PointerDevice::Unknown,
                &[]
            )
            .consume
        );
        assert!(
            !send(
                &mut tracker,
                21,
                PointerMessage::Down,
                PointerDevice::Touch,
                &[sample(10., 10., None)],
            )
            .consume
        );
        assert!(
            !send(
                &mut tracker,
                21,
                PointerMessage::Update,
                PointerDevice::Touch,
                &[sample(20., 20., None)],
            )
            .consume
        );
        assert!(
            !send(
                &mut tracker,
                21,
                PointerMessage::Up,
                PointerDevice::Touch,
                &[sample(20., 20., None)],
            )
            .consume
        );
        assert!(
            !send(
                &mut tracker,
                21,
                PointerMessage::Leave,
                PointerDevice::Touch,
                &[]
            )
            .consume
        );

        // Once cleared, a new touch sequence on the same pointer ID is consumed normally.
        assert!(
            send(
                &mut tracker,
                21,
                PointerMessage::Enter,
                PointerDevice::Touch,
                &[]
            )
            .consume
        );

        // Case 3: `ENTER` succeeded as `PT_TOUCH`, then `GetPointerInfo` fails on `DOWN`.
        // Because the sequence is already claimed, `DOWN` falls back to `lParam` coordinates
        // and keeps consuming through `UP` and `LEAVE`.
        let down_fallback = send(
            &mut tracker,
            21,
            PointerMessage::Down,
            PointerDevice::Unknown,
            &[sample(30., 40., None)],
        );
        assert!(down_fallback.consume);
        assert_eq!(down_fallback.events.len(), 1);
        assert_eq!(down_fallback.events[0].phase, TouchPhase::Started);
        assert_eq!(down_fallback.events[0].position, point(px(30.), px(40.)));

        let canceled_update = tracker.handle_message(
            21,
            PointerMessage::Update,
            true,
            PointerDevice::Unknown,
            Instant::now(),
            SmallVec::new,
        );
        assert!(canceled_update.consume);
        assert_eq!(canceled_update.events.len(), 1);
        assert_eq!(canceled_update.events[0].phase, TouchPhase::Cancelled);

        // Trailing leave after a cancelled update is still consumed without a duplicate cancel.
        let trailing_leave = send(
            &mut tracker,
            21,
            PointerMessage::Leave,
            PointerDevice::Unknown,
            &[],
        );
        assert!(trailing_leave.consume);
        assert!(trailing_leave.events.is_empty());
    }

    #[test]
    fn timestamps_stay_consistent_per_contact() {
        let mut tracker = TouchTracker::default();
        let t0 = Instant::now();
        let received_at = t0 + Duration::from_millis(4);
        let t1 = t0 + Duration::from_millis(8);

        // Contact started with a timestamp keeps `Some` through fallback moves and cancel.
        let down = send(
            &mut tracker,
            1,
            PointerMessage::Down,
            PointerDevice::Touch,
            &[sample(10., 10., Some(t0))],
        );
        assert_eq!(down.events[0].timestamp, Some(t0));

        let moved_missing_ts = send_at(
            &mut tracker,
            1,
            PointerMessage::Update,
            PointerDevice::Touch,
            received_at,
            &[sample(15., 20., None)],
        );
        assert_eq!(moved_missing_ts.events[0].timestamp, Some(received_at));

        let moved_later = send(
            &mut tracker,
            1,
            PointerMessage::Update,
            PointerDevice::Touch,
            &[sample(20., 30., Some(t1))],
        );
        assert_eq!(moved_later.events[0].timestamp, Some(t1));

        let cancelled = send(
            &mut tracker,
            1,
            PointerMessage::CaptureChanged,
            PointerDevice::Unknown,
            &[],
        );
        assert_eq!(cancelled.events[0].timestamp, Some(t1));

        // Contact started without a timestamp stays `None` even if later samples have one.
        let down_none = send(
            &mut tracker,
            2,
            PointerMessage::Down,
            PointerDevice::Touch,
            &[sample(10., 10., None)],
        );
        assert_eq!(down_none.events[0].timestamp, None);

        let moved_some = send(
            &mut tracker,
            2,
            PointerMessage::Update,
            PointerDevice::Touch,
            &[sample(15., 20., Some(t1))],
        );
        assert_eq!(moved_some.events[0].timestamp, None);

        let ended = send(
            &mut tracker,
            2,
            PointerMessage::Up,
            PointerDevice::Touch,
            &[sample(20., 30., Some(t1))],
        );
        assert_eq!(ended.events[0].timestamp, None);
    }

    #[test]
    fn release_without_a_sample_time_keeps_the_pause_before_it() {
        let moved_at = Instant::now();
        let released_at = moved_at + Duration::from_millis(200);
        // `GetPointerInfo` failed: the release has either only the `lParam`
        // position or, if that could not be converted, no sample at all.
        for release in [&[sample(10., 90., None)][..], &[]] {
            let mut tracker = TouchTracker::default();
            for (message, y) in [(PointerMessage::Down, 10.), (PointerMessage::Update, 90.)] {
                send(
                    &mut tracker,
                    1,
                    message,
                    PointerDevice::Touch,
                    &[sample(10., y, Some(moved_at))],
                );
            }
            let up = send_at(
                &mut tracker,
                1,
                PointerMessage::Up,
                PointerDevice::Unknown,
                released_at,
                release,
            );
            assert_eq!(up.events.len(), 1);
            assert_eq!(up.events[0].phase, TouchPhase::Ended);
            assert_eq!(up.events[0].timestamp, Some(released_at));
        }
    }

    #[test]
    fn qpc_and_tick_timestamp_conversion() {
        let now = Instant::now();
        // 10 MHz clock, 15 ms ago = 150_000 ticks.
        let qpc = timestamp_from_qpc(1_000_000, 1_150_000, 10_000_000, now).unwrap();
        assert_eq!(now.duration_since(qpc), Duration::from_millis(15));
        assert_eq!(timestamp_from_qpc(0, 1_150_000, 10_000_000, now), None);
        assert_eq!(timestamp_from_qpc(1_000_000, 1_150_000, 0, now), None);
        // Future QPC timestamp clamps to `now`.
        assert_eq!(
            timestamp_from_qpc(1_200_000, 1_150_000, 10_000_000, now),
            Some(now)
        );

        // 32-bit GetTickCount wrap-around: sample at u32::MAX - 9, now at 10 => 20 ms ago.
        let wrapped = timestamp_from_tick_ms(u32::MAX - 9, 10, now).unwrap();
        assert_eq!(now.duration_since(wrapped), Duration::from_millis(20));
        assert_eq!(timestamp_from_tick_ms(0, 10, now), None);
        // Sample slightly ahead of `now_ms` clamps to `now`.
        assert_eq!(timestamp_from_tick_ms(15, 10, now), Some(now));
    }
}
