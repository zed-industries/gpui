#![cfg(feature = "test-support")]

use gpui::{AppAccessError, Empty, TestAppContext, WindowContext as _};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

#[gpui::test]
fn scheduler_can_drive_an_independent_client_session(cx: &mut TestAppContext) {
    let scheduler: Arc<gpui_scheduler::TestScheduler> = cx.scheduler().clone();
    let client = scheduler.foreground();
    let child = cx.new_app();
    let peer = TestAppContext::builder()
        .with_scheduler(scheduler.clone())
        .build();
    assert!(Arc::ptr_eq(&scheduler, child.scheduler()));
    assert!(Arc::ptr_eq(&scheduler, peer.scheduler()));
    assert_ne!(
        peer.foreground_executor().as_ref().session_id(),
        child.foreground_executor().as_ref().session_id()
    );
    assert_ne!(
        client.session_id(),
        child.foreground_executor().as_ref().session_id()
    );
    let ready = Rc::new(Cell::new(false));
    let flag = ready.clone();
    client.spawn(async move { flag.set(true) }).detach();
    peer.run_until_parked();
    assert!(ready.get());
}

#[test]
fn text_is_literal_and_key_sequences_ignore_extra_whitespace() {
    let mut cx = TestAppContext::single();
    let mut window = cx.add_empty_window();
    let keys = Rc::new(RefCell::new(Vec::new()));
    let _subscription = cx.update(|app| {
        let keys = keys.clone();
        app.observe_keystrokes(move |event, _, _| keys.borrow_mut().push(event.keystroke.clone()))
    });

    window.simulate_input("A -é");
    let typed = keys.take();
    assert_eq!(typed.len(), 4);
    for (stroke, character) in typed.iter().zip(["A", " ", "-", "é"]) {
        assert_eq!(stroke.key_char.as_deref(), Some(character));
    }

    window.simulate_keystrokes("  left\t  right ");
    let sequence = keys.take();
    assert_eq!(sequence.len(), 2);
    assert_eq!(sequence[0].key, "left");
    assert_eq!(sequence[1].key, "right");
}

#[test]
fn visual_contexts_share_the_app_without_borrowing_the_parent() {
    let mut cx = TestAppContext::single();
    let (root, mut first) = cx.add_window_view(|_, _| Empty);
    let mut second = cx.add_empty_window();
    let window = first.window_handle().downcast::<Empty>().unwrap();
    let app = cx.application_handle();

    let weak = first.update(|_, cx| {
        let weak = app.to_async();
        assert!(window.entity(cx).is_err());
        assert!(matches!(
            weak.try_read(|_| ()),
            Err(AppAccessError::Borrowed { .. })
        ));
        weak
    });
    second.update(|_, cx| assert_eq!(window.entity(cx).unwrap(), root));
    drop(first);
    drop(second);
    drop(root);
    drop(cx);
    assert!(matches!(
        weak.try_read(|_| ()),
        Err(AppAccessError::Released)
    ));
}
