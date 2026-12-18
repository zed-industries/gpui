gpui: Add `ExternalDragPayload::DraggedValue` for a drag whose dragged value
stays in the application. The platform gets a drag without data, and other
windows of the application can take the value. Code that matches on
`ExternalDragPayload` and only covers `Files` needs to handle `DraggedValue`
too.
