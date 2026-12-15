//! Maps Android pointer ids to GPUI touch ids.
//!
//! Android reuses a pointer id as soon as its finger lifts, but GPUI tracks each
//! touch by id from start to end, so every new touch gets a fresh, never-reused id.

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Started,
    Moved,
    Ended,
    Cancelled,
}

impl Phase {
    /// Decodes the phase codes `GpuiView.java` sends. Unknown codes cancel, so a
    /// host/library mismatch never leaves a touch stuck down.
    pub(crate) fn from_code(code: i32) -> Self {
        match code {
            0 => Self::Started,
            1 => Self::Moved,
            2 => Self::Ended,
            _ => Self::Cancelled,
        }
    }
}

/// A position in the host view's physical pixels.
pub(crate) type Position = (f32, f32);

#[derive(Debug)]
pub(crate) struct TouchIds {
    /// Active touches by Android pointer id: the GPUI id and the last position.
    active: HashMap<i32, (u64, Position)>,
    next: u64,
}

impl Default for TouchIds {
    fn default() -> Self {
        Self {
            active: HashMap::new(),
            next: 1,
        }
    }
}

/// The GPUI touch ids for one pointer event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Resolved {
    pub(crate) id: u64,
    /// A touch this event replaced without it ending, at its last position:
    /// Android dropped its UP, for example when a gesture was stolen. GPUI must
    /// see it cancelled first, or pressed elements and gesture tracking keep a
    /// touch that never ends.
    pub(crate) displaced: Option<(u64, Position)>,
}

impl TouchIds {
    /// The GPUI ids for this pointer event, or `None` for a move or end of a
    /// pointer that never started (the event should be dropped).
    pub(crate) fn resolve(
        &mut self,
        phase: Phase,
        pointer_id: i32,
        position: Position,
    ) -> Option<Resolved> {
        match phase {
            Phase::Started => {
                let id = self.next;
                self.next += 1;
                let displaced = self.active.insert(pointer_id, (id, position));
                Some(Resolved { id, displaced })
            }
            Phase::Moved => self.active.get_mut(&pointer_id).map(|touch| {
                touch.1 = position;
                Resolved {
                    id: touch.0,
                    displaced: None,
                }
            }),
            Phase::Ended | Phase::Cancelled => {
                self.active.remove(&pointer_id).map(|(id, _)| Resolved {
                    id,
                    displaced: None,
                })
            }
        }
    }

    /// Ends every active touch, returning each with its last position, oldest
    /// first: they are to be cancelled, since their view no longer drives the
    /// window and its later events will not arrive.
    pub(crate) fn cancel_all(&mut self) -> Vec<(u64, Position)> {
        let mut touches: Vec<_> = self.active.drain().map(|(_, touch)| touch).collect();
        touches.sort_by_key(|(id, _)| *id);
        touches
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(ids: &mut TouchIds, phase: Phase, pointer_id: i32) -> Option<u64> {
        ids.resolve(phase, pointer_id, (0.0, 0.0))
            .map(|resolved| resolved.id)
    }

    #[test]
    fn a_touch_keeps_its_id_from_start_to_end() {
        let mut ids = TouchIds::default();
        let started = id(&mut ids, Phase::Started, 0);
        assert_eq!(id(&mut ids, Phase::Moved, 0), started);
        assert_eq!(id(&mut ids, Phase::Ended, 0), started);
    }

    #[test]
    fn a_reused_pointer_id_gets_a_new_touch_id() {
        let mut ids = TouchIds::default();
        let first = id(&mut ids, Phase::Started, 0);
        id(&mut ids, Phase::Ended, 0);
        let second = ids.resolve(Phase::Started, 0, (0.0, 0.0)).unwrap();
        assert_ne!(first, Some(second.id));
        assert_eq!(second.displaced, None, "the first touch ended normally");
    }

    #[test]
    fn simultaneous_pointers_are_tracked_separately() {
        let mut ids = TouchIds::default();
        let a = id(&mut ids, Phase::Started, 0);
        let b = ids.resolve(Phase::Started, 1, (0.0, 0.0)).unwrap();
        assert_ne!(a, Some(b.id));
        assert_eq!(b.displaced, None, "a second finger displaces nothing");
        assert_eq!(id(&mut ids, Phase::Ended, 0), a);
        assert_eq!(id(&mut ids, Phase::Moved, 1), Some(b.id));
        assert_eq!(id(&mut ids, Phase::Cancelled, 1), Some(b.id));
    }

    #[test]
    fn events_for_a_pointer_that_never_started_are_dropped() {
        let mut ids = TouchIds::default();
        assert_eq!(ids.resolve(Phase::Moved, 3, (0.0, 0.0)), None);
        assert_eq!(ids.resolve(Phase::Ended, 3, (0.0, 0.0)), None);
    }

    #[test]
    fn a_touch_ends_only_once() {
        let mut ids = TouchIds::default();
        id(&mut ids, Phase::Started, 0);
        assert!(ids.resolve(Phase::Ended, 0, (0.0, 0.0)).is_some());
        assert_eq!(ids.resolve(Phase::Cancelled, 0, (0.0, 0.0)), None);
        assert_eq!(ids.resolve(Phase::Moved, 0, (0.0, 0.0)), None);
    }

    #[test]
    fn a_repeated_start_without_an_end_displaces_the_old_touch() {
        // Android can drop an UP when a gesture is stolen. The next DOWN must start
        // a new touch and report the old one, so GPUI can cancel it.
        let mut ids = TouchIds::default();
        let stale = ids.resolve(Phase::Started, 0, (10.0, 20.0)).unwrap().id;
        ids.resolve(Phase::Moved, 0, (15.0, 25.0));
        let fresh = ids.resolve(Phase::Started, 0, (300.0, 400.0)).unwrap();
        assert_ne!(fresh.id, stale);
        assert_eq!(
            fresh.displaced,
            Some((stale, (15.0, 25.0))),
            "the old touch is cancelled where it last was, not at the new touch"
        );
        assert_eq!(id(&mut ids, Phase::Ended, 0), Some(fresh.id));
    }

    #[test]
    fn cancelling_all_ends_every_active_touch_at_its_last_position() {
        let mut ids = TouchIds::default();
        let a = ids.resolve(Phase::Started, 0, (1.0, 1.0)).unwrap().id;
        let b = ids.resolve(Phase::Started, 1, (2.0, 2.0)).unwrap().id;
        ids.resolve(Phase::Moved, 0, (5.0, 6.0));
        let ended = ids.resolve(Phase::Started, 2, (9.0, 9.0)).unwrap().id;
        ids.resolve(Phase::Ended, 2, (9.0, 9.0));
        assert_eq!(ids.cancel_all(), [(a, (5.0, 6.0)), (b, (2.0, 2.0))]);
        assert!(ids.cancel_all().is_empty(), "each touch is cancelled once");
        assert_eq!(
            ids.resolve(Phase::Ended, 0, (0.0, 0.0)),
            None,
            "a late UP for a cancelled touch is dropped"
        );
        assert_ne!(ended, a);
    }

    #[test]
    fn host_phase_codes_decode() {
        assert_eq!(Phase::from_code(0), Phase::Started);
        assert_eq!(Phase::from_code(1), Phase::Moved);
        assert_eq!(Phase::from_code(2), Phase::Ended);
        assert_eq!(Phase::from_code(3), Phase::Cancelled);
        assert_eq!(Phase::from_code(-1), Phase::Cancelled);
        assert_eq!(Phase::from_code(42), Phase::Cancelled);
    }
}
