gpui: A handler set with `ListState::set_scroll_handler` can now use the `ListState` it was set on. Previously, reading or changing the state there panicked with "RefCell already mutably borrowed".
