gpui: Focus changes, clicks, active styles and tooltips now leave unrelated
cached views alone. Calling `Window::blur` without focus no longer requests a redraw.
