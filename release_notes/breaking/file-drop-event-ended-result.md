gpui: Add `ExternalDragResult` to `FileDropEvent::Ended` so the window that
started a platform drag can see whether the drag was dropped on a drop target.
For a drag that ended without a drop, `NotDroppedReason` has the reason on
platforms that report it. Code that matches on `FileDropEvent::Ended` needs to
write `FileDropEvent::Ended { .. }`. Code that builds one needs to pass a
`result`.
