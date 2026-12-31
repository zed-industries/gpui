//! Check that the clipboard survives dragging a file over a window. The window is also the source
//! of the drag, so it keeps the keyboard focus and the compositor doesn't renew the clipboard offer.
use super::{LinuxPlatform, TEXT, open_window, paste};
use async_process::{Command, Stdio};
use futures::{StreamExt, channel::mpsc};
use gpui::{
    AsyncApp, ClipboardItem, ClipboardKind, EmptyView, ExternalDragPayload, FileDragPaths,
    FocusHandle, MouseButton, MouseExitEvent, MouseMoveEvent, Pixels, Point, Window, canvas, div,
    point, prelude::*, px,
};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_pointer, wl_registry},
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1, zwlr_virtual_pointer_v1,
};

const BTN_LEFT: u32 = 0x110;
// Percentages of the output because clients can't know where their windows are. The window must
// cover the center of the output and leave its corner free.
const INSIDE: Point<u32> = Point { x: 50, y: 50 };
const OUTSIDE: Point<u32> = Point { x: 1, y: 1 };

struct PointerState;

delegate_noop!(PointerState: ignore zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1);
delegate_noop!(PointerState: ignore zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for PointerState {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

struct VirtualPointer {
    pointer: zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
    queue: EventQueue<PointerState>,
}

impl VirtualPointer {
    fn new() -> Self {
        let connection = Connection::connect_to_env().unwrap();
        let (globals, queue) = registry_queue_init::<PointerState>(&connection).unwrap();
        let manager: zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1 =
            globals.bind(&queue.handle(), 1..=1, ()).unwrap();
        let pointer = manager.create_virtual_pointer(None, &queue.handle(), ());
        Self { pointer, queue }
    }

    fn move_to(&mut self, percent: Point<u32>) {
        self.pointer
            .motion_absolute(0, percent.x, percent.y, 100, 100);
        self.submit();
    }

    fn button(&mut self, state: wl_pointer::ButtonState) {
        self.pointer.button(0, BTN_LEFT, state);
        self.submit();
    }

    // Wait till the compositor has handled the input before GPUI sends it anything else.
    fn submit(&mut self) {
        self.pointer.frame();
        self.queue.roundtrip(&mut PointerState).unwrap();
    }
}

#[derive(Debug, PartialEq)]
enum Event {
    Move(Point<Pixels>, Option<MouseButton>),
    Exit,
}

struct DraggedFile;

struct DragSource {
    focus: FocusHandle,
    events: mpsc::UnboundedSender<Event>,
}

impl Render for DragSource {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let events = self.events.clone();
        div()
            .id("source")
            .size_full()
            .track_focus(&self.focus)
            .on_drag(DraggedFile, |_, _, _, cx| cx.new(|_| EmptyView))
            .external_drag_payload(|_: &DraggedFile, _, _| {
                let files = FileDragPaths::new([("/photos/holiday/IMG_0000.jpg".into(), false)]);
                Some(ExternalDragPayload::Files(files))
            })
            // The pointer also moves outside the window, where no element is hovered.
            .child(canvas(
                |_, _, _| (),
                move |_, _, window, _| {
                    let moves = events.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, _| {
                        if phase.bubble() {
                            let _ = moves
                                .unbounded_send(Event::Move(event.position, event.pressed_button));
                        }
                    });
                    window.on_mouse_event(move |_: &MouseExitEvent, phase, _, _| {
                        if phase.bubble() {
                            let _ = events.unbounded_send(Event::Exit);
                        }
                    });
                },
            ))
    }
}

pub(super) async fn check(platform: &LinuxPlatform, cx: &mut AsyncApp) {
    let (send, mut events) = mpsc::unbounded();
    let handle = open_window(cx, point(px(40.), px(40.)), |focus| DragSource {
        focus,
        events: send,
    })
    .await;

    let status = Command::new("wl-copy")
        .arg(TEXT)
        // It keeps running in the background. Don't let it hold the test's stdout open.
        .stdout(Stdio::null())
        .status()
        .await
        .unwrap();
    assert!(status.success());
    assert_eq!(paste("Wayland", "UTF8_STRING").await, TEXT.as_bytes());

    let mut pointer = VirtualPointer::new();
    pointer.move_to(INSIDE);
    let Some(Event::Move(position, None)) = events.next().await else {
        panic!("expected the pointer to enter the window");
    };
    pointer.button(wl_pointer::ButtonState::Pressed);
    pointer.move_to(INSIDE + point(2, 0));
    // GPUI hands the drag to the compositor once the pointer is outside the window. The compositor
    // takes the pointer from the window when it starts the drag.
    pointer.move_to(OUTSIDE);
    while events.next().await.unwrap() != Event::Exit {}

    // Each entry offers the file again. GPUI reports a move with the button held after reading the
    // offer. Without a drag, entering the window reports no button.
    for _ in 0..3 {
        pointer.move_to(INSIDE);
        assert_eq!(
            events.next().await,
            Some(Event::Move(position, Some(MouseButton::Left)))
        );
        pointer.move_to(OUTSIDE);
    }

    {
        let connection = platform.connection.borrow();
        let super::super::DisplayConnection::Wayland(connection) = &*connection else {
            panic!("expected a Wayland connection");
        };
        assert!(connection.0.borrow().pending_data_offers.is_empty());
    }

    // Read before the drag ends, when the compositor can focus the window again and renew the
    // clipboard offer. Reading any earlier would cache the text.
    assert_eq!(
        cx.update(|cx| cx.read_clipboard(ClipboardKind::Standard)),
        Some(ClipboardItem::new_string(TEXT.into()))
    );
    pointer.button(wl_pointer::ButtonState::Released);
    handle
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
}
