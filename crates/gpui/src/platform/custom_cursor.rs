use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering::SeqCst},
};

use anyhow::Context as _;
use gpui_util::{ResultExt as _, collections::FxHashMap};
use resvg::tiny_skia;
use smallvec::SmallVec;

use crate::{BgraImage, Bounds, DevicePixels, Pixels, Point, RenderImage, Result, Size};

/// Identifies a cursor registered with [`App::register_cursor`](crate::App::register_cursor).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CursorId(usize);

impl CursorId {
    pub(crate) fn next() -> Self {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
        Self(NEXT_ID.fetch_add(1, SeqCst))
    }
}

/// An image to show as the mouse cursor.
///
/// One image pixel, or one SVG unit, covers one logical pixel. An SVG loaded with
/// [`SvgRenderer::render_single_frame`](crate::SvgRenderer::render_single_frame) is
/// rasterized again for each scale factor, so it stays sharp on high-density displays.
/// Its scale factor argument changes the size of the cursor. Raster images are resampled.
/// Animations show their first frame.
///
/// Browsers show the arrow instead of a cursor larger than 128 pixels, or of one larger
/// than 32 pixels that would extend past the edge of the page.
#[derive(Clone, Debug)]
pub struct CursorImage {
    /// The image to show.
    pub image: Arc<RenderImage>,
    /// The point in the image that marks the mouse position, from its top-left corner.
    pub hotspot: Point<Pixels>,
}

/// The pixels of a [`CursorImage`] at one scale factor.
#[derive(Clone, Debug)]
pub struct CursorBitmap {
    /// The cursor's pixels.
    pub image: BgraImage,
    /// The pixel that marks the mouse position.
    pub hotspot: Point<DevicePixels>,
}

impl CursorImage {
    /// The size of the cursor in logical pixels.
    pub fn size(&self) -> Size<Pixels> {
        self.image.render_size(0)
    }

    pub(crate) fn validate(&self) -> Result<()> {
        let bounds = Bounds {
            origin: Point::default(),
            size: self.size(),
        };
        anyhow::ensure!(!bounds.is_empty(), "cursor image is empty");
        anyhow::ensure!(
            bounds.contains(&self.hotspot),
            "cursor hotspot {:?} is outside the {:?} image",
            self.hotspot,
            bounds.size
        );
        Ok(())
    }

    /// Rasterizes the cursor for a display. The dimensions are multiples of a whole
    /// `scale_factor`, as Wayland requires.
    pub fn rasterize(&self, scale_factor: f32) -> Result<CursorBitmap> {
        let logical_size = self.size();
        let size =
            logical_size.map(|length| DevicePixels((length.0.ceil() * scale_factor).ceil() as i32));
        let image = match &self.image.svg {
            Some(svg) => {
                let (size, pixels) = svg.rasterize_for_paint(size)?;
                BgraImage::from_bgra(size.width.into(), size.height.into(), pixels)?
            }
            None => {
                let pixels = self.image.as_bytes(0).context("image has no frames")?;
                resample(pixels, self.image.size(0), size)?
            }
        };
        let hotspot = |position: Pixels, length: Pixels, pixels: DevicePixels| {
            let position = (position.0 * pixels.0 as f32 / length.0) as i32;
            DevicePixels(position.clamp(0, pixels.0 - 1))
        };
        Ok(CursorBitmap {
            hotspot: Point {
                x: hotspot(self.hotspot.x, logical_size.width, image.size().width),
                y: hotspot(self.hotspot.y, logical_size.height, image.size().height),
            },
            image,
        })
    }
}

fn resample(pixels: &[u8], from: Size<DevicePixels>, to: Size<DevicePixels>) -> Result<BgraImage> {
    if from == to {
        return BgraImage::from_bgra(to.width.into(), to.height.into(), pixels.to_vec());
    }
    let new_pixmap = |size: Size<DevicePixels>| {
        tiny_skia::Pixmap::new(size.width.into(), size.height.into())
            .context("invalid cursor image size")
    };
    let mut source = new_pixmap(from)?;
    for (pixel, premultiplied) in pixels.as_chunks().0.iter().zip(source.pixels_mut()) {
        let [b, g, r, a] = *pixel;
        *premultiplied = tiny_skia::ColorU8::from_rgba(b, g, r, a).premultiply();
    }
    let mut resampled = new_pixmap(to)?;
    resampled.draw_pixmap(
        0,
        0,
        source.as_ref(),
        &tiny_skia::PixmapPaint {
            quality: tiny_skia::FilterQuality::Bicubic,
            ..Default::default()
        },
        tiny_skia::Transform::from_scale(
            to.width.0 as f32 / from.width.0 as f32,
            to.height.0 as f32 / from.height.0 as f32,
        ),
        None,
    );
    BgraImage::from_premultiplied_bgra(to.width.into(), to.height.into(), resampled.take())
}

/// The cursors registered with a platform backend, and the native cursors `T` created
/// from them for each scale factor.
pub struct CustomCursors<T>(FxHashMap<CursorId, CustomCursor<T>>);

struct CustomCursor<T> {
    image: CursorImage,
    native: SmallVec<[(f32, Option<T>); 1]>,
}

impl<T> Default for CustomCursors<T> {
    fn default() -> Self {
        Self(FxHashMap::default())
    }
}

impl<T> CustomCursors<T> {
    /// Adds a registered cursor.
    pub fn insert(&mut self, id: CursorId, image: CursorImage) {
        let native = SmallVec::new();
        self.0.insert(id, CustomCursor { image, native });
    }

    /// Removes a cursor and returns the native cursors created from it.
    pub fn remove(&mut self, id: CursorId) -> impl Iterator<Item = T> + use<T> {
        self.0
            .remove(&id)
            .into_iter()
            .flat_map(|cursor| cursor.native)
            .filter_map(|(_, native)| native)
    }

    /// Returns the native cursor for a scale factor, calling `create` the first time.
    /// Returns `None` if the cursor isn't registered or `create` failed.
    pub fn get_or_create(
        &mut self,
        id: CursorId,
        scale_factor: f32,
        create: impl FnOnce(&CursorImage) -> Result<T>,
    ) -> Option<&T> {
        let CustomCursor { image, native } = self.0.get_mut(&id)?;
        let index = native
            .iter()
            .position(|(scale, _)| *scale == scale_factor)
            .unwrap_or_else(|| {
                let cursor = create(image)
                    .context("failed to create a custom cursor")
                    .log_err();
                native.push((scale_factor, cursor));
                native.len() - 1
            });
        native[index].1.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        App, Context, CursorStyle, ImageFrame, Modifiers, Platform as _, TestAppContext, Window,
        div, point, prelude::*, px, size,
    };
    use std::{cell::Cell, time::Duration};
    use strum::IntoEnumIterator as _;

    const RED: [u8; 4] = [0, 0, 255, 255];
    const BLUE: [u8; 4] = [255, 0, 0, 255];

    fn raster(width: u32, pixels: &[[u8; 4]]) -> Arc<RenderImage> {
        let height = pixels.len() as u32 / width;
        let pixels = pixels.as_flattened().to_vec();
        let frame = ImageFrame::from_bgra(width, height, pixels, Duration::ZERO).unwrap();
        Arc::new(RenderImage::from_frames([frame]))
    }

    #[gpui::test]
    fn svg_cursors_are_redrawn_for_each_scale_factor(cx: &mut TestAppContext) {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="2">
            <rect width="2" height="2" fill="#f00"/><rect x="2" width="2" height="2" fill="#00f"/>
        </svg>"##;
        let renderer = cx.update(|cx| cx.svg_renderer());
        let cursor = CursorImage {
            image: renderer.render_single_frame(svg, 1.).unwrap(),
            hotspot: point(px(2.), px(1.)),
        };
        assert_eq!(cursor.size(), size(px(4.), px(2.)));

        for (scale_factor, half_width, hotspot) in
            [(1., 2, (2, 1)), (1.5, 3, (3, 1)), (3., 6, (6, 3))]
        {
            let bitmap = cursor.rasterize(scale_factor).unwrap();
            let rows = bitmap.image.pixels().chunks(half_width * 2);
            assert_eq!(rows.len(), (2. * scale_factor) as usize);
            for row in rows {
                let (left, right) = row.split_at(half_width);
                assert!(left.iter().all(|pixel| *pixel == RED), "{row:?}");
                assert!(right.iter().all(|pixel| *pixel == BLUE), "{row:?}");
            }
            assert_eq!(
                bitmap.hotspot,
                point(DevicePixels(hotspot.0), DevicePixels(hotspot.1))
            );
        }
    }

    #[test]
    fn raster_cursors_are_resampled_without_bleeding_transparent_colors() {
        let clear_blue = [255, 0, 0, 0];
        let cursor = CursorImage {
            image: raster(2, &[RED, clear_blue]),
            hotspot: point(px(1.), px(0.)),
        };

        let unscaled = cursor.rasterize(1.).unwrap();
        assert_eq!(unscaled.image.pixels(), [RED, clear_blue]);

        let scaled = cursor.rasterize(4.).unwrap();
        assert_eq!(scaled.image.size(), size(DevicePixels(8), DevicePixels(4)));
        assert_eq!(scaled.hotspot, point(DevicePixels(4), DevicePixels(0)));
        assert_eq!(scaled.image.pixels()[0], RED);
        assert_eq!(scaled.image.pixels()[7][3], 0);
        assert!(scaled.image.pixels().iter().all(|[blue, ..]| *blue == 0));
    }

    #[gpui::test]
    fn registering_rejects_images_without_a_usable_hotspot(cx: &mut TestAppContext) {
        let register = |image, x, y| {
            let hotspot = point(px(x), px(y));
            cx.update(|cx| cx.register_cursor(CursorImage { image, hotspot }))
        };
        let image = raster(2, &[RED, BLUE]);
        let first = register(image.clone(), 1.5, 0.).unwrap();
        assert_ne!(register(image.clone(), 1.5, 0.).unwrap(), first);
        for (x, y) in [(2., 0.), (0., 1.), (-1., 0.), (f32::NAN, 0.)] {
            assert!(register(image.clone(), x, y).is_err(), "({x}, {y})");
        }
        assert!(register(Arc::new(RenderImage::from_frames([])), 0., 0.).is_err());
    }

    struct CursorView(CursorId);

    impl Render for CursorView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().cursor(CursorStyle::Custom(self.0))
        }
    }

    #[gpui::test]
    fn replacing_the_shown_cursor_never_shows_the_arrow(cx: &mut TestAppContext) {
        let mut register = |cx: &mut App| {
            let hotspot = Point::default();
            let image = raster(1, &[RED]);
            cx.register_cursor(CursorImage { image, hotspot }).unwrap()
        };
        let old = cx.update(&mut register);
        let (view, mut cx) = cx.add_window_view(|_, _| CursorView(old));
        let position = point(px(10.), px(10.));
        cx.simulate_mouse_move(position, None, Modifiers::default());
        assert_eq!(cx.platform().cursor_style(), CursorStyle::Custom(old));

        let observer = cx.clone();
        let platform = observer.platform();
        let new = view.update_in(&mut cx, |view, window, cx| {
            let new = register(cx);
            cx.remove_cursor(old);
            view.0 = new;
            cx.notify();
            assert_eq!(platform.cursor_style(), CursorStyle::Custom(old));
            window.reset_cursor_style(cx);
            assert_eq!(platform.cursor_style(), CursorStyle::Custom(old));
            new
        });
        cx.run_until_parked();
        assert_eq!(platform.cursor_style(), CursorStyle::Custom(old));
        cx.run_until_parked_with_frame();
        assert_eq!(platform.cursor_style(), CursorStyle::Custom(new));

        platform.set_cursor_style(CursorStyle::Custom(old));
        assert_eq!(platform.cursor_style(), CursorStyle::Arrow);
    }

    #[test]
    fn native_cursors_are_created_once_per_scale_factor() {
        let image = CursorImage {
            image: raster(1, &[RED]),
            hotspot: Point::default(),
        };
        let (id, failing) = (CursorId::next(), CursorId::next());
        let mut cursors = CustomCursors::default();
        cursors.insert(id, image.clone());
        cursors.insert(failing, image);

        let created = Cell::new(0);
        let create = |_: &CursorImage| {
            created.set(created.get() + 1);
            Ok(created.get())
        };
        assert_eq!(cursors.get_or_create(id, 1., create), Some(&1));
        assert_eq!(cursors.get_or_create(id, 2., create), Some(&2));
        assert_eq!(cursors.get_or_create(id, 1., create), Some(&1));

        let fail = |_: &CursorImage| anyhow::bail!("unsupported");
        assert_eq!(cursors.get_or_create(failing, 1., fail), None);
        assert_eq!(cursors.get_or_create(failing, 1., create), None);
        assert_eq!(created.get(), 2);

        assert_eq!(cursors.remove(id).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(cursors.get_or_create(id, 1., create), None);
    }

    #[test]
    fn custom_styles_serialize_as_the_arrow() {
        let custom = CursorStyle::Custom(CursorId::next());
        assert_eq!(serde_json::to_value(custom).unwrap(), "Arrow");
        for style in CursorStyle::iter() {
            let json = serde_json::to_value(style).unwrap();
            assert_eq!(json, format!("{style:?}"));
            assert_eq!(serde_json::from_value::<CursorStyle>(json).unwrap(), style);
        }
    }
}
