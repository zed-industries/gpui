gpui: Use your own images as mouse cursors. `App::register_cursor` takes an SVG
or raster image and a hotspot, and returns an ID for the new
`CursorStyle::Custom`. SVG cursors are redrawn for each display's scale factor.
Exhaustive matches on `CursorStyle` need a new arm, and custom `Platform`
implementations must [add two methods](#migration).

## Support custom cursors in platform backends

If you implement `Platform`, add `register_cursor` and `remove_cursor`. If your
backend can't show images as cursors, leave them empty and treat
`CursorStyle::Custom` as `CursorStyle::Arrow`:

```rust
fn register_cursor(&self, _id: CursorId, _image: CursorImage) {}

fn remove_cursor(&self, _id: CursorId) {}
```

Otherwise, store the images in a `CustomCursors`, which caches the native cursor
you create for each scale factor. `CursorImage::rasterize` returns the pixels.
