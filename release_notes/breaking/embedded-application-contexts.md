gpui: Test and benchmark contexts now use `ApplicationHandle` instead of
exposing `AppCell`, `AppRef` and `AppRefMut`. [Use scoped application
access](#migration) to read app state and flush effects after updates.

## Replace raw application borrows in tests

`TestAppContext`, `HeadlessAppContext` and `VisualTestAppContext` no longer
expose `.app`. Replace `cx.app.borrow()` and `cx.app.borrow_mut()` with
`cx.read(|app| ...)` and `cx.update(|app| ...)`. To retain a strong handle
across callbacks, use `cx.application_handle().clone()`. Use
`cx.application_handle().to_async()` for a weak handle.

The test macros now run tests taking `&App` or `&mut App` in a scoped
application update. Synchronous effects flush when the outermost update
returns. Take `&mut TestAppContext` instead if you need separate update
boundaries within the same test.
