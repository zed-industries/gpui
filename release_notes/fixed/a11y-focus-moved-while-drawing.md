gpui: A cached view can take the focus while it is drawn when a screen reader
is running. In debug builds this panicked if the element that had the focus was
drawn before it.
