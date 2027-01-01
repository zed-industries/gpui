gpui_platform_linux: On Wayland, reading the clipboard or a file drop now gives up
after four seconds in total and accepts at most 512 MiB, as another application
controls the data. Previously, each chunk and each image format restarted the
four seconds, so a slow application could freeze GPUI or exhaust its memory.
