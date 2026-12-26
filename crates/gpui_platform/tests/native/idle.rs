//! Cases that need real time to pass, which `gpui`'s simulated windows don't have.

use std::{cell::RefCell, rc::Rc, time::Duration};

use crate::{desktop::window_options, test};
use futures::channel::oneshot;
use gpui::{AppContext, AsyncApp, Context, Empty, IntoElement, Render, Window, WindowOptions};

struct SignalRender(Rc<RefCell<Option<oneshot::Sender<()>>>>);

impl Render for SignalRender {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        if let Some(send) = self.0.borrow_mut().take() {
            let _ = send.send(());
        }
        Empty
    }
}

#[test]
async fn an_idle_window_draws_when_its_view_is_notified(cx: &mut AsyncApp) {
    let signal = Rc::new(RefCell::new(None));
    let next_render = || {
        let (send, render) = oneshot::channel();
        *signal.borrow_mut() = Some(send);
        render
    };
    let first = next_render();
    // Use a non-focusing popup so other windows don't occlude the frame source.
    let options = WindowOptions {
        show: true,
        kind: gpui::WindowKind::PopUp,
        ..window_options()
    };
    let handle = cx
        .open_window(options, {
            let signal = signal.clone();
            move |_, cx| cx.new(|_| SignalRender(signal))
        })
        .await
        .unwrap();
    first.await.unwrap();
    // A backend may stop its frame source while nothing changes, as X11 does
    // after a few idle refresh ticks. Elapsed time is what makes it idle.
    cx.background_executor()
        .timer(Duration::from_millis(250))
        .await;
    let redrawn = next_render();
    handle.update(cx, |_, _, cx| cx.notify()).unwrap();
    redrawn.await.unwrap();
    handle
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
}
