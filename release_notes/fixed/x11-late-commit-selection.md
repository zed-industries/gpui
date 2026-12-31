gpui_platform_linux: On X11, don't insert composed text a second time when a
click ends the composition, as happened with IBus. After a Shift-click, the
second copy also replaced the selected text.
