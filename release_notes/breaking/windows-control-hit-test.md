gpui: On Windows, custom title bars now hit-test the point Windows requests
instead of the last mouse position. Windows `PlatformWindow` implementations
must pass the requested logical client `Point<Pixels>` to the
`on_hit_test_window_control` callback. Tests calling
`TestWindow::simulate_window_control_hit_test` must also supply this point.
