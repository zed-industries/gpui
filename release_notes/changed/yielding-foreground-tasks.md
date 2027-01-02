gpui, gpui_scheduler: A foreground task that yields by waking itself while it is
polled, such as with `yield_now`, now lets the platform's event loop run before
its next poll. On macOS, iOS and Windows, it could be polled again until the end
of the time slice. Windows and Linux now return to their event loops after 4 ms
of foreground work. Before, the limit on Windows was 10 ms and Linux had none.
