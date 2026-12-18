gpui_scheduler: `SharedRng::lock` now returns a `parking_lot` 0.13 guard.
`gpui_renderer_metal` also uses 0.13 for its instance buffer pool. If you
name the guard type or pass a mutex to the Metal renderer, update your
`parking_lot` dependency to `0.13`.
