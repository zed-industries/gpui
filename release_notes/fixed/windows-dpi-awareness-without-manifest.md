gpui_platform_windows: Apps built without the `windows-manifest` feature are
now per-monitor DPI aware, so Windows no longer stretches their windows on
scaled displays. An app whose own manifest sets a DPI awareness keeps it.
Headless apps also require Windows 10 1703 or later.
