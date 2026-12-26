#[cfg(debug_assertions)]
use crate::BorderStyle;
use crate::{App, Bounds, Edges, Fill, Hsla, Pixels, Style, Window, color::BackgroundTag, quad};

/// Use this struct for interfacing with the 'debug_below' styling from your own elements.
/// If a parent element has this style set on it, then this struct will be set as a global in
/// GPUI.
#[cfg(debug_assertions)]
pub struct DebugBelow;

#[cfg(debug_assertions)]
impl crate::Global for DebugBelow {}

impl Style {
    /// Paints the background of an element styled with this style.
    pub fn paint(
        &self,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
        continuation: impl FnOnce(&mut Window, &mut App),
    ) {
        #[cfg(debug_assertions)]
        if self.debug_below {
            cx.set_global(DebugBelow)
        }

        #[cfg(debug_assertions)]
        if self.debug || cx.has_global::<DebugBelow>() {
            window.paint_quad(crate::outline(bounds, crate::red(), BorderStyle::default()));
        }

        let rem_size = window.rem_size();
        let corner_radii = self
            .corner_radii
            .to_pixels(rem_size)
            .clamp_radii_for_quad_size(bounds.size);

        window.paint_drop_shadows(bounds, corner_radii, &self.box_shadow);

        if let Some(radius) = self.backdrop_blur {
            window.paint_backdrop_blur(bounds, corner_radii, radius);
        }

        let background_color = self.background.as_ref().and_then(Fill::color);
        if background_color.is_some_and(|color| !color.is_transparent()) {
            let mut border_color = match background_color {
                Some(color) => match color.tag {
                    BackgroundTag::Solid
                    | BackgroundTag::PatternSlash
                    | BackgroundTag::Checkerboard => color.solid,

                    BackgroundTag::LinearGradient => color
                        .colors
                        .first()
                        .map(|stop| stop.color)
                        .unwrap_or_default(),
                },
                None => Hsla::default(),
            };
            border_color.a = 0.;
            window.paint_quad(quad(
                bounds,
                corner_radii,
                background_color.unwrap_or_default(),
                Edges::default(),
                border_color,
                self.border_style,
            ));
        }

        window.paint_inset_shadows(bounds, corner_radii, &self.box_shadow);

        continuation(window, cx);

        if self.is_border_visible() {
            let border_widths = self.border_widths.to_pixels(rem_size);
            let mut background = self.border_color.unwrap_or_default();
            background.a = 0.;
            window.paint_quad(quad(
                bounds,
                corner_radii,
                background,
                border_widths,
                self.border_color.unwrap_or_default(),
                self.border_style,
            ));
        }

        #[cfg(debug_assertions)]
        if self.debug_below {
            cx.remove_global::<DebugBelow>();
        }
    }

    fn is_border_visible(&self) -> bool {
        self.border_color
            .is_some_and(|color| !color.is_transparent())
            && self.border_widths.any(|length| !length.is_zero())
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        self as gpui, Context, Corners, IntoElement, ParentElement as _, Render, ScaledPixels,
        Styled as _, TestAppContext, Window, div, px, red, white,
    };

    struct BlurredPanel;

    impl Render for BlurredPanel {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .bg(red())
                .child(
                    div()
                        .size(px(40.))
                        .rounded(px(8.))
                        .bg(white().opacity(0.5))
                        .backdrop_blur(px(6.))
                        .opacity(0.5),
                )
                .child(div().size(px(40.)).backdrop_blur(px(0.)))
        }
    }

    #[gpui::test]
    fn backdrop_blur_is_painted_under_the_background_of_its_element(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| BlurredPanel);
        cx.run_frame();
        window
            .update(cx, |_, window, _| {
                let scale = window.scale_factor();
                let scene = &window.rendered_frame.scene;
                // A rounded background can be painted as several quads.
                let [root, panel @ ..] = scene.quads.as_slice() else {
                    panic!("nothing was painted");
                };
                assert!(!panel.is_empty());
                // The second child has no radius, so it paints no blur.
                let [blur] = scene.backdrop_blurs.as_slice() else {
                    panic!("expected one blur, got {:?}", scene.backdrop_blurs);
                };
                assert!(root.order <= blur.order);
                for quad in panel {
                    assert!(blur.order < quad.order);
                    assert_eq!(blur.bounds, quad.bounds);
                }
                assert_eq!(blur.corner_radii, Corners::all(ScaledPixels(8. * scale)));
                assert_eq!(blur.sigma, ScaledPixels(6. * scale));
                assert_eq!(blur.opacity, 0.5);
            })
            .unwrap();
    }
}
