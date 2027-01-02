use crate::{
    AnyElement, AnyView, App, AppContext, AvailableSpace, Context, CursorStyle, Empty,
    ExternalDragPayload, ExternalPaths, IntoElement, Pixels, Point, Render, Window, WindowId,
};
use std::{any::Any, mem, sync::Arc};

/// Contains state associated with an active drag operation, started by dragging an element
/// within the window or by dragging into the app from the underlying platform.
pub struct AnyDrag {
    /// The view used to render this drag
    pub view: AnyView,

    /// The value of the dragged item, to be dropped
    pub value: Arc<dyn Any>,

    /// This is used to render the dragged item in the same place
    /// on the original element that the drag was initiated
    pub cursor_offset: Point<Pixels>,

    /// The cursor style to use while dragging
    pub cursor_style: Option<CursorStyle>,

    /// Resolves the payload to offer the platform if the drag leaves the window.
    /// Invoked at most once per drag gesture, at promotion time.
    pub external_payload_source: Option<ExternalDragPayloadSource>,
}

/// Lazily resolves the payload handed to the platform when an internal drag is
/// promoted to a native drag session.
pub type ExternalDragPayloadSource =
    Box<dyn FnOnce(&mut Window, &mut App) -> Option<ExternalDragPayload> + 'static>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DragSessionId(u64);

#[derive(Clone, Copy)]
enum DragPayloadKind {
    Local,
    ExternalPaths,
}

struct ActiveDrag {
    session: DragSessionId,
    window: WindowId,
    kind: DragPayloadKind,
    // The callback temporarily owns the payload while its session remains cancellable.
    payload: Option<AnyDrag>,
}

#[derive(Default)]
pub(super) struct DragState {
    active: Option<ActiveDrag>,
    platform: Option<PlatformDrag>,
    next_session: u64,
}

impl DragState {
    fn new_session(&mut self) -> DragSessionId {
        self.next_session += 1;
        DragSessionId(self.next_session)
    }

    fn active_payload(&self) -> Option<&AnyDrag> {
        self.active.as_ref()?.payload.as_ref()
    }

    fn active_payload_mut(&mut self) -> Option<&mut AnyDrag> {
        self.active.as_mut()?.payload.as_mut()
    }

    fn consume_active(&mut self) -> Option<ActiveDrag> {
        let active = self.active.take()?;
        if let Some(platform) = self.platform.as_mut()
            && platform.session == active.session
        {
            platform.state = PlatformDragState::Consumed;
        }
        Some(active)
    }
}

struct PlatformDrag {
    session: DragSessionId,
    source_window: WindowId,
    state: PlatformDragState,
}

enum PlatformDragState {
    Suspended(AnyDrag),
    RestoredInSourceWindow,
    // The payload was consumed, but the native session has not reported Ended yet.
    Consumed,
}

impl Render for ExternalPaths {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // the platform will render icons for the dragged files
        Empty
    }
}

impl App {
    /// Is there currently something being dragged?
    pub fn has_active_drag(&self) -> bool {
        self.drag.active_payload().is_some()
    }

    /// Gets the cursor style of the currently active drag operation.
    pub fn active_drag_cursor_style(&self) -> Option<CursorStyle> {
        self.drag
            .active_payload()
            .and_then(|drag| drag.cursor_style)
    }

    /// Stops active drag and clears any related effects.
    pub fn stop_active_drag(&mut self, window: &mut Window) -> bool {
        let Some(active) = self.drag.active.as_ref() else {
            return false;
        };
        if active.payload.is_none() {
            return false;
        }
        let session = active.session;
        drop(self.drag.consume_active());
        if self.drag.platform.as_ref().is_some_and(|drag| {
            drag.session == session && drag.source_window == window.window_handle().window_id()
        }) {
            self.drag.platform = None;
        }
        window.refresh();
        true
    }

    /// Sets the cursor style for the currently active drag operation.
    pub fn set_active_drag_cursor_style(
        &mut self,
        cursor_style: CursorStyle,
        window: &mut Window,
    ) -> bool {
        let Some(drag) = self.drag.active_payload_mut() else {
            return false;
        };
        drag.cursor_style = Some(cursor_style);
        window.refresh();
        true
    }

    pub(crate) fn active_drag_value(&self) -> Option<&Arc<dyn Any>> {
        self.drag.active_payload().map(|drag| &drag.value)
    }

    pub(crate) fn start_local_drag(&mut self, window: WindowId, drag: AnyDrag) {
        drop(self.drag.consume_active());
        let session = self.drag.new_session();
        self.drag.active = Some(ActiveDrag {
            session,
            window,
            kind: DragPayloadKind::Local,
            payload: Some(drag),
        });
    }

    pub(crate) fn prepaint_drag_preview(&mut self, window: &mut Window) -> Option<AnyElement> {
        self.with_active_drag_hidden(|drag, cx| {
            let mut element = drag.view.clone().into_any_element();
            let offset = window.mouse_position() - drag.cursor_offset;
            element.prepaint_as_root(offset, AvailableSpace::min_size(), window, cx);
            element
        })
    }

    /// Evaluates drag-over styles with the drag hidden from callbacks, then restores it.
    pub(crate) fn style_drag_over(
        &mut self,
        style: impl FnOnce(&dyn Any, &mut App),
    ) -> Option<Option<CursorStyle>> {
        self.with_active_drag_hidden(|drag, cx| {
            style(drag.value.as_ref(), cx);
            drag.cursor_style
        })
    }

    fn with_active_drag_hidden<R>(
        &mut self,
        callback: impl FnOnce(&AnyDrag, &mut Self) -> R,
    ) -> Option<R> {
        let active = self.drag.active.as_mut()?;
        let session = active.session;
        let payload = active.payload.take()?;
        let result = callback(&payload, self);
        if let Some(active) = self.drag.active.as_mut()
            && active.session == session
            && active.payload.is_none()
        {
            active.payload = Some(payload);
        }
        Some(result)
    }

    /// Consumes the drag before dispatching drop predicates and listeners, even if they reject it.
    /// The platform session, if any, remains until the platform ends it.
    pub(crate) fn dispatch_drag_drop(
        &mut self,
        dispatch: impl FnOnce(&dyn Any, &mut Self),
    ) -> Option<()> {
        let drag = self.drag.consume_active()?.payload?;
        dispatch(drag.value.as_ref(), self);
        Some(())
    }

    pub(crate) fn finish_mouse_drag(&mut self, window: &mut Window) {
        if self.has_active_drag() {
            drop(self.drag.consume_active());
            window.refresh();
        }
    }

    pub(crate) fn promote_active_drag(
        &mut self,
        window: &mut Window,
        start_platform_drag: impl FnOnce(&mut Window, &ExternalDragPayload) -> bool,
    ) {
        let Some(active) = self.drag.active.as_mut() else {
            return;
        };
        let session = active.session;
        let Some(payload_source) = active
            .payload
            .as_mut()
            .and_then(|drag| drag.external_payload_source.take())
        else {
            return;
        };
        let Some(payload) = payload_source(window, self) else {
            return;
        };
        if !self
            .drag
            .active
            .as_ref()
            .is_some_and(|active| active.session == session && active.payload.is_some())
            || !start_platform_drag(window, &payload)
        {
            return;
        }
        let active = self
            .drag
            .active
            .take()
            .expect("the promoted drag was checked before platform handoff");
        let drag = active
            .payload
            .expect("the promoted payload was checked before platform handoff");
        self.drag.platform = Some(PlatformDrag {
            session,
            source_window: window.window_handle().window_id(),
            state: PlatformDragState::Suspended(drag),
        });
        window.refresh();
    }

    pub(crate) fn enter_platform_file_drag(
        &mut self,
        window_id: WindowId,
        position: Point<Pixels>,
        paths: ExternalPaths,
    ) {
        let source_to_exit = self.drag.platform.as_ref().and_then(|platform| {
            let restored = match &platform.state {
                PlatformDragState::RestoredInSourceWindow => true,
                PlatformDragState::Suspended(_) | PlatformDragState::Consumed => false,
            };
            if restored
                && platform.source_window != window_id
                && self.drag.active.as_ref().is_some_and(|active| {
                    active.session == platform.session && active.window == platform.source_window
                })
            {
                Some(platform.source_window)
            } else {
                None
            }
        });
        if let Some(source) = source_to_exit {
            self.exit_platform_file_drag(source);
        }

        if let Some(active) = self.restore_platform_drag(window_id) {
            self.drag.active = Some(active);
        } else if !self.has_active_drag() {
            drop(self.drag.consume_active());
            let session = self
                .drag
                .platform
                .as_ref()
                .and_then(|platform| match &platform.state {
                    PlatformDragState::Suspended(_) => Some(platform.session),
                    PlatformDragState::RestoredInSourceWindow | PlatformDragState::Consumed => None,
                })
                .unwrap_or_else(|| self.drag.new_session());
            self.drag.active = Some(ActiveDrag {
                session,
                window: window_id,
                kind: DragPayloadKind::ExternalPaths,
                payload: Some(AnyDrag {
                    value: Arc::new(paths.clone()),
                    view: self.new(|_| paths).into(),
                    cursor_offset: position,
                    cursor_style: None,
                    external_payload_source: None,
                }),
            });
        } else if let Some(active) = self.drag.active.as_mut() {
            match active.kind {
                DragPayloadKind::ExternalPaths => active.window = window_id,
                DragPayloadKind::Local => {}
            }
        }
    }

    fn restore_platform_drag(&mut self, window_id: WindowId) -> Option<ActiveDrag> {
        let platform_drag = self
            .drag
            .platform
            .as_mut()
            .filter(|drag| drag.source_window == window_id)?;
        if self
            .drag
            .active
            .as_ref()
            .is_some_and(|active| active.session != platform_drag.session)
        {
            return None;
        }
        match mem::replace(&mut platform_drag.state, PlatformDragState::Consumed) {
            PlatformDragState::Suspended(drag) => {
                platform_drag.state = PlatformDragState::RestoredInSourceWindow;
                Some(ActiveDrag {
                    session: platform_drag.session,
                    window: window_id,
                    kind: DragPayloadKind::Local,
                    payload: Some(drag),
                })
            }
            PlatformDragState::RestoredInSourceWindow => {
                platform_drag.state = PlatformDragState::RestoredInSourceWindow;
                None
            }
            PlatformDragState::Consumed => None,
        }
    }

    pub(crate) fn exit_platform_file_drag(&mut self, window_id: WindowId) {
        if self
            .drag
            .active
            .as_ref()
            .is_some_and(|active| active.window != window_id)
        {
            return;
        }
        let Some(active) = self.drag.active.take() else {
            return;
        };
        let Some(drag) = active.payload else {
            if let Some(platform) = self.drag.platform.as_mut()
                && platform.session == active.session
            {
                platform.state = PlatformDragState::Consumed;
            }
            return;
        };
        if let Some(platform_drag) = self.drag.platform.as_mut().filter(|platform| {
            platform.session == active.session && platform.source_window == window_id
        }) {
            match &platform_drag.state {
                PlatformDragState::RestoredInSourceWindow => {
                    platform_drag.state = PlatformDragState::Suspended(drag);
                }
                PlatformDragState::Suspended(_) | PlatformDragState::Consumed => {}
            }
        }
    }

    pub(crate) fn end_platform_drag(&mut self, source_window: WindowId) -> bool {
        if !self
            .drag
            .platform
            .as_ref()
            .is_some_and(|drag| drag.source_window == source_window)
        {
            return false;
        }
        let platform = self.drag.platform.take().unwrap();
        if self
            .drag
            .active
            .as_ref()
            .is_some_and(|active| active.session == platform.session)
        {
            self.drag.active = None;
        }
        true
    }

    pub(super) fn remove_window_drag(&mut self, window_id: WindowId) -> bool {
        let ended_platform = self.end_platform_drag(window_id);
        if self
            .drag
            .active
            .as_ref()
            .is_some_and(|active| active.window == window_id)
        {
            self.drag.active = None;
            true
        } else {
            ended_platform
        }
    }
}
