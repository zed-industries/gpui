gpui: Report a window closed from an `App::on_window_closed` callback to all
`on_window_closed` callbacks, instead of skipping them. Callbacks now run at the
end of the update that closed the window, so they can also update the entity that
closed it.
