gpui: `Application::with_image_decoder` lets applications replace the built-in raster decoder. The new `image` feature is on by default. [Configure image support](#migration) if you disable defaults, set window icons, or use `image` crate types directly.

## Configure image support

With default features, ordinary `img(...)` calls need no changes. If you already disable defaults, enable `image` on `gpui_platform` to keep the built-in decoder and Windows clipboard PNG conversion. This also enables `gpui/image`. If you depend only on `gpui`, enable `image` there.

To omit the built-in decoder, disable default features on both crates, retaining any other features your application needs. Without a decoder, GPUI still renders SVGs and predecoded frames. The `headless-renderer` feature still uses `image` for pixel readback but does not enable its codecs.

To install a custom decoder, pass an `Arc<dyn ImageDecoder>` to `Application::with_image_decoder`. `ImageDecoder::decode` receives `Option<&ImageFormat>`: `Some` for a declared raster format, `None` when the decoder should identify the bytes. Enforce `ImageDecodeLimits` before allocating frames. Return `Ok(None)` for unrecognized bytes so GPUI can try SVG, and an error for invalid data in a recognized format. For direct decoding use `image.to_image_data_with(cx.svg_renderer(), cx.image_decoder().as_ref())`; `to_image_data` uses the built-in decoder.

In headless, visual test, and benchmark contexts, call `cx.update(|app| app.set_image_decoder(decoder))` before loading images. Replace `Img::extensions()` with `Img::extensions_for(cx)` to query the installed decoder's filename extensions plus SVG. The built-in decoder no longer lists TGA because it cannot identify TGA from resource bytes.

`WindowOptions::icon` and `WindowParams::icon` now take `Option<Arc<ImageFrame>>`. With `gpui/image`, replace `Some(Arc::new(icon))` for an owned `image::RgbaImage` with `Some(Arc::new(ImageFrame::from_rgba(icon, Duration::ZERO)?))`.

For BGRA bytes use `ImageFrame::from_bgra` and `RenderImage::from_frames`. Replace `Duration::from(image.delay(index))` with `image.frame_duration(index)`. `RenderImage::new` and the deprecated `RenderImage::delay` require `gpui/image`.

Match `ImageCacheError::Other` for raster decoder errors. Converting an `image::ImageError` now preserves the cause there instead of producing the deprecated `ImageCacheError::Image` variant. Use `error.downcast_ref::<image::ImageError>()` on the `Other` payload if you need the concrete error. The old variant remains available with `gpui/image` for one release.

Raster content inside SVGs uses `resvg` rather than the application decoder and requires `gpui/image`. The Windows backend writes the original clipboard bytes even when its `image` feature is off, but omits the additional PNG conversion.
