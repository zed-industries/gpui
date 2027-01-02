gpui, gpui_scheduler: A foreground task that yields by waking itself while it is
polled, such as with `yield_now`, now lets the platform's event loop run before
its next poll. On macOS, iOS and Windows, it could be polled again until the end
of the time slice, which is now 4 ms on Windows instead of 10 ms.
