gpui_platform_linux: A drag with `ExternalDragPayload::DraggedValue` can be
dropped on another window of the same application on Wayland. On Wayland,
`FileDropEvent::Ended` reports `NotDroppedReason::NoTarget` when the compositor
reports that the drag was released and nothing had accepted it.
