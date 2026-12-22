gpui: Cloning `TestAppContext` preserves its foreground session. Use
`cx.new_app()` or `cx.new_app_builder().build()` for another application
with its own session on the same scheduler. `TestAppContext::single()` and
`TestAppContext::builder().build()` now use `SEED` or default to zero, as
does `TestApp::new()`. Use `.with_seed(0)` on the builder or
`TestApp::with_seed(0)` to ignore `SEED`.
