gpui: On macOS, iOS and `ThreadedDispatcher`, `ForegroundExecutor::spawn_when_idle`
now yields to ordinary foreground tasks as it does on Linux and Windows, where
it ran them in spawn order before. While both kinds are queued, idle tasks get
one poll for every three ordinary ones.
