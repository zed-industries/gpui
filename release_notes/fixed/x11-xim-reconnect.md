gpui_platform_linux: Reconnect the XIM input method connection after protocol
errors and input method server restarts instead of leaving IME input broken
until the app restarts. Protocol-error reconnects are bounded per focus session
and retried when the handshake stalls.
