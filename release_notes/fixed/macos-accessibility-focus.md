gpui_platform_macos: VoiceOver, Voice Control and dictation apps now find the
focused control and the control at a point, instead of the window. Native
views embedded in a window are now part of its accessibility tree. Asking for
either control turns on the window's accessibility tree, as reading its
children already did.
