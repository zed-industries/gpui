gpui: `img()` rasterizes vector-only SVGs at their painted size for sharper
edges. SVGs containing bitmaps keep using the image loaded initially.
GPUI prepares vector rasters in background batches and uses the better fit
of the initial bitmap and the previous raster while waiting or if an upload
fails. Retain the image returned by `render_single_frame()` across renders
to use the sharper raster. Recreating it on every render shows the initial
bitmap without triggering continuous redraws.
GPUI scales down rasters larger than 16,777,216 pixels without changing layout.
Fractional clipping stays within the image's atlas tile.
