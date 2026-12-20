use super::CursorStyle;
use crate::{DevicePixels, Pixels, Point, Size, point, size};
use anyhow::{Context as _, Result, ensure};
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{
    borrow::Cow,
    fmt,
    hash::{Hash, Hasher},
    ptr,
};

/// The mouse cursor to show: one of the system's, or one the application drew.
///
/// Methods that set a cursor take `impl Into<Cursor>`, so you can pass a [`CursorStyle`] or a
/// [`CustomCursor`] directly.
///
/// A custom cursor only exists in the running process. It serializes as its fallback
/// [`CursorStyle`], and deserializing always gives a [`Cursor::Style`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Cursor {
    /// A cursor provided by the system.
    Style(CursorStyle),
    /// A cursor drawn by the application.
    Custom(CustomCursor),
}

impl Cursor {
    /// The system cursor for this cursor: the style itself, or a custom cursor's fallback.
    pub fn system_style(self) -> CursorStyle {
        match self {
            Self::Style(style) => style,
            Self::Custom(cursor) => cursor.fallback(),
        }
    }
}

impl Default for Cursor {
    fn default() -> Self {
        Self::Style(CursorStyle::default())
    }
}

impl From<CursorStyle> for Cursor {
    fn from(style: CursorStyle) -> Self {
        Self::Style(style)
    }
}

impl From<CustomCursor> for Cursor {
    fn from(cursor: CustomCursor) -> Self {
        Self::Custom(cursor)
    }
}

impl Serialize for Cursor {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.system_style().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Cursor {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        CursorStyle::deserialize(deserializer).map(Self::Style)
    }
}

impl JsonSchema for Cursor {
    fn inline_schema() -> bool {
        CursorStyle::inline_schema()
    }

    fn schema_name() -> Cow<'static, str> {
        CursorStyle::schema_name()
    }

    fn schema_id() -> Cow<'static, str> {
        CursorStyle::schema_id()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        CursorStyle::json_schema(generator)
    }
}

/// Describes a cursor drawn by the application. See [`CustomCursor::register`].
#[derive(Clone, Debug)]
pub struct CustomCursorSpec {
    /// The size the cursor is shown at.
    pub size: Size<Pixels>,
    /// The point of the cursor that is at the mouse position, from its top left.
    pub hotspot: Point<Pixels>,
    /// The same picture at one or more scales, such as 1x and 2x. The platform uses the one that
    /// best fits the display.
    pub images: Vec<CursorImage>,
    /// The system cursor to show where the custom one can't be.
    pub fallback: CursorStyle,
}

/// The pixels of a [`CustomCursor`] at one scale.
#[derive(Clone, PartialEq, Eq)]
pub struct CursorImage {
    /// The size of the image.
    pub size: Size<DevicePixels>,
    /// The pixels in rows from the top, as RGBA bytes with straight (not premultiplied) alpha.
    pub rgba: Vec<u8>,
}

impl fmt::Debug for CursorImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { size, rgba } = self;
        f.debug_struct("CursorImage")
            .field("size", size)
            .field("rgba", &format_args!("[{} bytes]", rgba.len()))
            .finish()
    }
}

/// A handle to a cursor drawn by the application.
///
/// ```
/// use gpui::{CursorImage, CursorStyle, CustomCursor, CustomCursorSpec, DevicePixels, point, px, size};
///
/// let square = CustomCursor::register(CustomCursorSpec {
///     size: size(px(16.), px(16.)),
///     hotspot: point(px(8.), px(8.)),
///     images: vec![CursorImage {
///         size: size(DevicePixels(32), DevicePixels(32)),
///         rgba: [0xff, 0x40, 0x40, 0xff].repeat(32 * 32),
///     }],
///     fallback: CursorStyle::Crosshair,
/// })?;
/// # anyhow::Ok(())
/// ```
#[derive(Copy, Clone)]
pub struct CustomCursor(&'static CustomCursorSpec);

impl CustomCursor {
    const MAX_SIZE: u16 = 2048;

    /// Registers a cursor for the rest of the process.
    ///
    /// The cursor is never freed, which is what makes the handle `Copy`. Register each cursor once
    /// and keep the handle, rather than registering in `render`.
    ///
    /// Returns an error if the size or hotspot is out of range, or if an image's bytes don't match
    /// its size.
    pub fn register(spec: CustomCursorSpec) -> Result<Self> {
        let CustomCursorSpec {
            size,
            hotspot,
            images,
            fallback: _,
        } = &spec;
        let max = f32::from(Self::MAX_SIZE);
        for length in [size.width, size.height] {
            ensure!(
                (1.0..=max).contains(&length.as_f32()),
                "a custom cursor must be between 1 and {max} pixels on each side, got {size:?}"
            );
        }
        ensure!(
            (0.0..=size.width.as_f32()).contains(&hotspot.x.as_f32())
                && (0.0..=size.height.as_f32()).contains(&hotspot.y.as_f32()),
            "the hotspot {hotspot:?} is outside of the cursor's size {size:?}"
        );
        ensure!(!images.is_empty(), "a custom cursor needs an image");
        for image in images {
            let (width, height) = image.dimensions()?;
            let expected = width * height * 4;
            ensure!(
                image.rgba.len() == expected,
                "a {width}x{height} cursor image needs {expected} bytes, got {}",
                image.rgba.len()
            );
        }
        Ok(Self(Box::leak(Box::new(spec))))
    }

    /// The description the cursor was registered with.
    pub fn spec(self) -> &'static CustomCursorSpec {
        self.0
    }

    /// The system cursor to show where this one can't be.
    pub fn fallback(self) -> CursorStyle {
        self.0.fallback
    }

    /// The cursor's image and hotspot at `scale` device pixels per pixel, for platforms that take
    /// a single image. Resizes the closest larger image, or the largest one.
    pub fn image_at_scale(self, scale: f32) -> (CursorImage, Point<DevicePixels>) {
        let spec = self.0;
        // Wayland needs a multiple of its integer scale, so round before scaling too.
        let target = spec
            .size
            .map(|length| DevicePixels((length.as_f32().round() * scale).round().max(1.0) as i32));
        let image = spec
            .images
            .iter()
            .filter(|image| image.size.width >= target.width && image.size.height >= target.height)
            .min_by_key(|image| image.size.width)
            .or_else(|| spec.images.iter().max_by_key(|image| image.size.width))
            .expect("registered cursors have an image");
        let device_hotspot = |hotspot: Pixels, length: DevicePixels| {
            DevicePixels(((hotspot.as_f32() * scale).round() as i32).clamp(0, length.0 - 1))
        };
        let hotspot = point(
            device_hotspot(spec.hotspot.x, target.width),
            device_hotspot(spec.hotspot.y, target.height),
        );
        (image.resized(target), hotspot)
    }
}

impl fmt::Debug for CustomCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("CustomCursor").field(self.0).finish()
    }
}

// Each registration is its own cursor, so handles compare by address.
impl PartialEq for CustomCursor {
    fn eq(&self, other: &Self) -> bool {
        ptr::eq(self.0, other.0)
    }
}

impl Eq for CustomCursor {}

impl Hash for CustomCursor {
    fn hash<H: Hasher>(&self, state: &mut H) {
        ptr::hash(self.0, state);
    }
}

impl CursorImage {
    fn dimensions(&self) -> Result<(usize, usize)> {
        let dimension = |length: DevicePixels| {
            usize::try_from(length.0)
                .ok()
                .filter(|length| (1..=usize::from(CustomCursor::MAX_SIZE)).contains(length))
                .with_context(|| {
                    format!(
                        "a cursor image must be between 1 and {} pixels on each side, got {:?}",
                        CustomCursor::MAX_SIZE,
                        self.size
                    )
                })
        };
        Ok((dimension(self.size.width)?, dimension(self.size.height)?))
    }

    /// The pixels as BGRA bytes with premultiplied alpha, which is what X11 and Wayland take on
    /// little-endian machines.
    pub fn premultiplied_bgra(&self) -> Vec<u8> {
        self.rgba
            .as_chunks()
            .0
            .iter()
            .flat_map(|&[r, g, b, a]| {
                let premultiply =
                    |channel: u8| ((u16::from(channel) * u16::from(a) + 127) / 255) as u8;
                [premultiply(b), premultiply(g), premultiply(r), a]
            })
            .collect()
    }

    /// Averages the pixels each new pixel covers, weighted by alpha so that transparent ones don't
    /// darken the edges. Enlarging repeats the nearest pixel.
    fn resized(&self, target: Size<DevicePixels>) -> Self {
        if self.size == target {
            return self.clone();
        }
        let length = |length: DevicePixels| length.0 as usize;
        let source = size(length(self.size.width), length(self.size.height));
        let covered = |index: usize, source: usize, target: usize| {
            let start = index * source / target;
            let end = ((index + 1) * source).div_ceil(target);
            start..end.max(start + 1)
        };
        let mut rgba = Vec::with_capacity(length(target.width) * length(target.height) * 4);
        for y in 0..length(target.height) {
            let rows = covered(y, source.height, length(target.height));
            for x in 0..length(target.width) {
                let columns = covered(x, source.width, length(target.width));
                let mut color = [0u64; 3];
                let mut alpha = 0u64;
                for row in rows.clone() {
                    for column in columns.clone() {
                        let start = (row * source.width + column) * 4;
                        let pixel = &self.rgba[start..start + 4];
                        let pixel_alpha = u64::from(pixel[3]);
                        for (sum, channel) in color.iter_mut().zip(pixel) {
                            *sum += u64::from(*channel) * pixel_alpha;
                        }
                        alpha += pixel_alpha;
                    }
                }
                let count = (rows.len() * columns.len()) as u64;
                rgba.extend(
                    color.map(|sum| (sum + alpha / 2).checked_div(alpha).unwrap_or(0) as u8),
                );
                rgba.push(((alpha + count / 2) / count) as u8);
            }
        }
        Self { size: target, rgba }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::px;

    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];

    fn image(length: i32, color: [u8; 4]) -> CursorImage {
        CursorImage {
            size: size(DevicePixels(length), DevicePixels(length)),
            rgba: color.repeat((length * length) as usize),
        }
    }

    fn spec(images: Vec<CursorImage>) -> CustomCursorSpec {
        CustomCursorSpec {
            size: size(px(4.), px(4.)),
            hotspot: point(px(1.), px(3.)),
            images,
            fallback: CursorStyle::Crosshair,
        }
    }

    #[test]
    fn register_rejects_invalid_cursors() {
        let valid = spec(vec![image(4, RED)]);
        assert!(CustomCursor::register(valid.clone()).is_ok());

        let short = CursorImage {
            rgba: vec![0; 4 * 4 * 4 - 1],
            ..image(4, RED)
        };
        for invalid in [
            spec(Vec::new()),
            spec(vec![image(4, RED), short]),
            spec(vec![image(0, RED)]),
            CustomCursorSpec {
                size: size(px(0.), px(4.)),
                ..valid.clone()
            },
            CustomCursorSpec {
                size: size(px(f32::NAN), px(4.)),
                ..valid.clone()
            },
            CustomCursorSpec {
                hotspot: point(px(5.), px(0.)),
                ..valid
            },
        ] {
            assert!(
                CustomCursor::register(invalid.clone()).is_err(),
                "{invalid:?}"
            );
        }
    }

    #[test]
    fn each_registration_is_a_distinct_cursor() {
        let first = CustomCursor::register(spec(vec![image(4, RED)])).unwrap();
        let second = CustomCursor::register(spec(vec![image(4, RED)])).unwrap();
        assert_eq!(first, first);
        assert_ne!(first, second);
    }

    #[test]
    fn image_at_scale_picks_the_closest_image_and_scales_the_hotspot() {
        let cursor = CustomCursor::register(spec(vec![image(8, BLUE), image(4, RED)])).unwrap();
        let hotspot = |x, y| point(DevicePixels(x), DevicePixels(y));

        assert_eq!(cursor.image_at_scale(1.), (image(4, RED), hotspot(1, 3)));
        assert_eq!(cursor.image_at_scale(1.5), (image(6, BLUE), hotspot(2, 5)));
        assert_eq!(cursor.image_at_scale(2.), (image(8, BLUE), hotspot(2, 6)));
        assert_eq!(cursor.image_at_scale(3.), (image(12, BLUE), hotspot(3, 9)));
    }

    #[test]
    fn a_hotspot_on_the_far_edge_stays_inside_the_image() {
        let cursor = CustomCursor::register(CustomCursorSpec {
            hotspot: point(px(4.), px(4.)),
            ..spec(vec![image(4, RED)])
        })
        .unwrap();
        let (_, hotspot) = cursor.image_at_scale(1.);
        assert_eq!(hotspot, point(DevicePixels(3), DevicePixels(3)));
    }

    #[test]
    fn shrinking_ignores_the_color_of_transparent_pixels() {
        let half_transparent = CursorImage {
            size: size(DevicePixels(2), DevicePixels(1)),
            rgba: [RED, [0, 255, 0, 0]].concat(),
        };
        let shrunk = half_transparent.resized(size(DevicePixels(1), DevicePixels(1)));
        assert_eq!(shrunk.rgba, [255, 0, 0, 128]);
    }

    #[test]
    fn premultiplied_bgra_swaps_and_scales_channels() {
        assert_eq!(
            image(1, [255, 128, 0, 128]).premultiplied_bgra(),
            [0, 64, 128, 128]
        );
    }

    #[test]
    fn cursors_serialize_as_system_styles() {
        let custom = CustomCursor::register(spec(vec![image(4, RED)])).unwrap();
        for (cursor, style) in [
            (Cursor::from(CursorStyle::IBeam), CursorStyle::IBeam),
            (Cursor::from(custom), CursorStyle::Crosshair),
        ] {
            let json = serde_json::to_value(cursor).unwrap();
            assert_eq!(json, serde_json::to_value(style).unwrap());
            assert_eq!(
                serde_json::from_value::<Cursor>(json).unwrap(),
                Cursor::Style(style)
            );
        }
    }
}
