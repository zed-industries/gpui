//! The mapping behind [`Window::with_paint_scale`](crate::Window::with_paint_scale): a uniform
//! scale about a point, applied to every primitive as it is painted.

use crate::{Bounds, BoxShadow, ContentMask, Pixels, Point, point, px, size};

/// `p -> scale * p + offset`, in logical window pixels. Nested scopes compose into one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PaintTransform {
    pub(crate) scale: f32,
    pub(crate) offset: Point<Pixels>,
}

impl PaintTransform {
    pub(crate) const IDENTITY: Self = Self {
        scale: 1.0,
        offset: Point {
            x: Pixels(0.0),
            y: Pixels(0.0),
        },
    };

    #[inline]
    pub(crate) fn is_identity(&self) -> bool {
        *self == Self::IDENTITY
    }

    /// The transform that scales by `scale` about `origin` and then applies `self`.
    pub(crate) fn then_scale_about(&self, scale: f32, origin: Point<Pixels>) -> Self {
        let fixed = point(origin.x * (1.0 - scale), origin.y * (1.0 - scale));
        Self {
            scale: self.scale * scale,
            offset: point(
                fixed.x * self.scale + self.offset.x,
                fixed.y * self.scale + self.offset.y,
            ),
        }
    }

    #[inline]
    pub(crate) fn point(&self, p: Point<Pixels>) -> Point<Pixels> {
        point(
            p.x * self.scale + self.offset.x,
            p.y * self.scale + self.offset.y,
        )
    }

    #[inline]
    pub(crate) fn len(&self, length: Pixels) -> Pixels {
        length * self.scale
    }

    #[inline]
    pub(crate) fn bounds(&self, bounds: Bounds<Pixels>) -> Bounds<Pixels> {
        Bounds {
            origin: self.point(bounds.origin),
            size: size(
                bounds.size.width * self.scale,
                bounds.size.height * self.scale,
            ),
        }
    }

    pub(crate) fn shadow(&self, shadow: &BoxShadow) -> BoxShadow {
        BoxShadow {
            offset: point(self.len(shadow.offset.x), self.len(shadow.offset.y)),
            blur_radius: self.len(shadow.blur_radius),
            spread_radius: self.len(shadow.spread_radius),
            color: shadow.color,
            inset: shadow.inset,
        }
    }

    /// The size to rasterize a glyph at: the scaled font size in whole quarters of a logical
    /// pixel. An animation that moves the scale a little then asks the glyph cache for a few
    /// sizes instead of a new one every frame. Glyphs are still placed at the exact scale.
    pub(crate) fn font_size(&self, font_size: Pixels) -> Pixels {
        px(((font_size.0 * self.scale * 4.0).round() / 4.0).max(0.25))
    }
}

/// What [`Window::with_paint_scale`](crate::Window::with_paint_scale) keeps while its closure runs.
#[derive(Clone, Copy)]
pub(crate) struct PaintScaleState {
    pub(crate) transform: PaintTransform,
    /// The content mask, in window coordinates, when the innermost scope began. It is not scaled.
    pub(crate) outer_mask: ContentMask<Pixels>,
    /// The masks pushed since then, intersected. They are scaled with the content they clip.
    pub(crate) inner_mask: Option<ContentMask<Pixels>>,
}

impl Default for PaintScaleState {
    fn default() -> Self {
        Self {
            transform: PaintTransform::IDENTITY,
            outer_mask: ContentMask::default(),
            inner_mask: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Pixels, b: f32) -> bool {
        (a.0 - b).abs() < 1e-4
    }

    #[test]
    fn scaling_about_a_point_keeps_that_point_fixed() {
        let t = PaintTransform::IDENTITY.then_scale_about(0.5, point(px(100.), px(50.)));
        let fixed = t.point(point(px(100.), px(50.)));
        assert!(close(fixed.x, 100.) && close(fixed.y, 50.));
        let corner = t.point(point(px(0.), px(0.)));
        assert!(close(corner.x, 50.) && close(corner.y, 25.));
        let b = t.bounds(Bounds::new(point(px(0.), px(0.)), size(px(200.), px(100.))));
        assert!(close(b.origin.x, 50.) && close(b.size.width, 100.) && close(b.size.height, 50.));
        assert!(close(t.len(px(10.)), 5.));
    }

    #[test]
    fn nested_scopes_apply_the_inner_scale_first() {
        let outer = PaintTransform::IDENTITY.then_scale_about(0.5, point(px(10.), px(10.)));
        let nested = outer.then_scale_about(0.25, point(px(30.), px(0.)));
        let inner = PaintTransform::IDENTITY.then_scale_about(0.25, point(px(30.), px(0.)));
        let p = point(px(70.), px(20.));
        let expected = outer.point(inner.point(p));
        let got = nested.point(p);
        assert!(close(got.x, expected.x.0) && close(got.y, expected.y.0));
        assert!(close(px(nested.scale), 0.125));
    }

    #[test]
    fn a_scale_of_one_is_the_identity() {
        assert!(PaintTransform::IDENTITY.is_identity());
        let t = PaintTransform::IDENTITY.then_scale_about(1.0, point(px(33.), px(7.)));
        assert!(t.is_identity());
        let t = PaintTransform::IDENTITY.then_scale_about(0.98, point(px(33.), px(7.)));
        assert!(!t.is_identity());
    }

    #[test]
    fn shadows_scale_offset_blur_and_spread() {
        let t = PaintTransform::IDENTITY.then_scale_about(0.5, point(px(0.), px(0.)));
        let shadow = t.shadow(&BoxShadow {
            color: Default::default(),
            offset: point(px(4.), px(8.)),
            blur_radius: px(10.),
            spread_radius: px(2.),
            inset: false,
        });
        assert_eq!(shadow.offset, point(px(2.), px(4.)));
        assert_eq!((shadow.blur_radius, shadow.spread_radius), (px(5.), px(1.)));
    }

    #[test]
    fn glyph_font_size_rounds_to_quarter_pixels() {
        let t = PaintTransform::IDENTITY.then_scale_about(0.98, point(px(0.), px(0.)));
        assert_eq!(t.font_size(px(14.)), px(13.75));
        assert_eq!(t.font_size(px(16.)), px(15.75));
        let tiny = PaintTransform::IDENTITY.then_scale_about(0.01, point(px(0.), px(0.)));
        assert_eq!(tiny.font_size(px(10.)), px(0.25));
    }
}
