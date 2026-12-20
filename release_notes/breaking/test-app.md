gpui: `TestApp` and `TestAppWindow` have been removed. [Migrate to
`TestAppContext` and `VisualTestContext`](#migration) and drive queued work
and frames explicitly.

## Migrate standalone simulated app and window tests

Replace `TestApp::new()` with `TestAppContext::single()`. It reads `SEED`
and defaults to zero. To keep seed zero even when `SEED` is set, use
`TestAppContext::builder().with_seed(0).build()`. For a custom scheduler
seed, assets or text system, use `TestAppContext::builder()`
with `.with_seed(seed)`, `.with_assets(assets)` or
`.with_text_system(text_system)` before `.build()`.

Before:

```rust
let mut app = TestApp::new();
let mut window = app.open_window(MyView::new);
window.update(|view, _, cx| view.refresh(cx));
assert_eq!(window.title().as_deref(), Some("Ready"));
```

After:

```rust
let mut app = TestAppContext::single();
let window = app.add_window(MyView::new);
let mut cx = VisualTestContext::from_window(window.into(), &app);

window.update(&mut cx, |view, _, cx| view.refresh(cx)).unwrap();
cx.run_frame();
assert_eq!(cx.window_title().as_deref(), Some("Ready"));
```

Use the typed `WindowHandle` to update or read a root view (`update`,
`read_with`) or get its entity (`entity`). Use `VisualTestContext` for
input, resize and window inspection. Pass `Modifiers::none()` to mouse
helpers for unmodified input. Mouse moves also take the pressed button:
use `cx.simulate_mouse_move(position, None, Modifiers::none())` for a hover
or pass `Some(MouseButton::Left)` instead of `None` for a drag.
`simulate_click` sends a primary click; to
click another button, call `simulate_mouse_down` and `simulate_mouse_up`
with that button. Use `cx.new(...)` from `AppContext` to create an entity
and `Entity::update` or `Entity::read_with` to access it.

App and window updates still flush synchronous effects, but they no longer
drain ready tasks or deliver a display tick. On the app or visual context,
call `run_until_parked()` to drain ready tasks and `run_frame()` to deliver
one tick to each scheduled window. Neither advances virtual time.
Platform input simulation still delivers a pending frame before hit testing.
`simulate_keystrokes` and `simulate_input` drain tasks after the sequence,
not between keys. If each key needs its own frame, simulate one key at a
time and call `run_frame()` after each one.

For custom window options, `ApplicationHandle::open_window` takes a builder
that returns an entity, not a view, and returns a `Result`:

```rust
use gpui::AppContext as _;

let window = app
    .application_handle()
    .open_window(options, |window, cx| {
        cx.new(|cx| MyView::new(window, cx))
    })
    .expect("open test window");
let mut cx = VisualTestContext::from_window(window.into(), &app);
```

Replace `TestAppWindow::draw()` with
`cx.platform_window().force_frame()` on the visual context to request a
redraw and presentation even when there is no pending frame. This does not
drain tasks or advance virtual time.

An owned `VisualTestContext` keeps the app alive after you drop the parent
`TestAppContext`. A `WindowHandle` alone does not keep the app alive.
