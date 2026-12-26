gpui: Hidden elements styled with `invisible()` and `group_active` now register
their group press and release listeners before the `Visibility::Hidden` early
return, so descendants using `group_active(..., |s| s.visible())` appear while
the parent group is pressed and hide again on release.
