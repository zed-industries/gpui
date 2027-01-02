use crate::{
    AnyElement, AnyImageCache, App, Bounds, DefiniteLength, Display, Element, ElementId, Entity,
    GlobalElementId, Hitbox, ImageCache, ImageSource, InspectorElementId, InteractiveElement,
    Interactivity, LayoutId, Length, ObjectFit, Pixels, Stateful, StatefulInteractiveElement,
    StyleRefinement, Styled, Window, assets::PlaybackMode, element::ElementBox, px,
};
use gpui_scheduler::Instant;
use gpui_util::ResultExt;
use std::{
    ops::{Deref, DerefMut},
    time::Duration,
};

/// The delay before showing the loading state.
pub const LOADING_DELAY: Duration = Duration::from_millis(200);

/// The style of an image element.
pub struct ImageStyle {
    grayscale: bool,
    object_fit: ObjectFit,
    loading: Option<Box<dyn Fn() -> AnyElement>>,
    fallback: Option<Box<dyn Fn() -> AnyElement>>,
}

impl Default for ImageStyle {
    fn default() -> Self {
        Self {
            grayscale: false,
            object_fit: ObjectFit::Contain,
            loading: None,
            fallback: None,
        }
    }
}

/// Style an image element.
pub trait StyledImage: Sized {
    /// Get a mutable [ImageStyle] from the element.
    fn image_style(&mut self) -> &mut ImageStyle;

    /// Set the image to be displayed in grayscale.
    fn grayscale(mut self, grayscale: bool) -> Self {
        self.image_style().grayscale = grayscale;
        self
    }

    /// Set the object fit for the image.
    fn object_fit(mut self, object_fit: ObjectFit) -> Self {
        self.image_style().object_fit = object_fit;
        self
    }

    /// Set a fallback function that will be invoked to render an error view should
    /// the image fail to load.
    fn with_fallback(mut self, fallback: impl Fn() -> AnyElement + 'static) -> Self {
        self.image_style().fallback = Some(Box::new(fallback));
        self
    }

    /// Set a fallback function that will be invoked to render a view while the image
    /// is still being loaded.
    fn with_loading(mut self, loading: impl Fn() -> AnyElement + 'static) -> Self {
        self.image_style().loading = Some(Box::new(loading));
        self
    }
}

impl StyledImage for Img {
    fn image_style(&mut self) -> &mut ImageStyle {
        &mut self.style
    }
}

impl StyledImage for Stateful<Img> {
    fn image_style(&mut self) -> &mut ImageStyle {
        &mut self.element.style
    }
}

/// An image element.
pub struct Img {
    interactivity: ElementBox<Interactivity>,
    source: ImageSource,
    style: ImageStyle,
    image_cache: Option<AnyImageCache>,
}

/// Create a new image element. Give it an [`id`](InteractiveElement::id) to play animations.
///
/// Animations too large to keep in memory are decoded while they are on screen. Currently, all
/// elements that show the same one of these images play in sync.
#[track_caller]
pub fn img(source: impl Into<ImageSource>) -> Img {
    Img {
        interactivity: Interactivity::boxed(),
        source: source.into(),
        style: ImageStyle::default(),
        image_cache: None,
    }
}

impl Img {
    /// Extensions supported by this application's decoder and SVG renderer.
    pub fn extensions_for(cx: &App) -> impl Iterator<Item = &'static str> {
        cx.image_decoder()
            .extensions()
            .iter()
            .copied()
            .chain(std::iter::once("svg"))
    }

    /// Legacy extension list for the built-in decoder.
    #[deprecated(since = "0.4.0", note = "use Img::extensions_for instead")]
    pub fn extensions() -> &'static [&'static str] {
        use crate::ImageDecoder as _;
        static EXTENSIONS: std::sync::LazyLock<Vec<&str>> = std::sync::LazyLock::new(|| {
            let mut extensions = crate::DefaultImageDecoder.extensions().to_vec();
            extensions.push("svg");
            extensions
        });
        &EXTENSIONS
    }

    /// Sets the image cache for the current node.
    ///
    /// If the `image_cache` is not explicitly provided, the function will determine the image cache by:
    ///
    /// 1. Checking if any ancestor node of the current node contains an `ImageCacheElement`, If such a node exists, the image cache specified by that ancestor will be used.
    /// 2. If no ancestor node contains an `ImageCacheElement`, the global image cache will be used as a fallback.
    ///
    /// This mechanism provides a flexible way to manage image caching, allowing precise control when needed,
    /// while ensuring a default behavior when no cache is explicitly specified.
    #[inline]
    pub fn image_cache<I: ImageCache>(self, image_cache: &Entity<I>) -> Self {
        Self {
            image_cache: Some(image_cache.clone().into()),
            ..self
        }
    }
}

impl Deref for Stateful<Img> {
    type Target = Img;

    fn deref(&self) -> &Self::Target {
        &self.element
    }
}

impl DerefMut for Stateful<Img> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.element
    }
}

/// The image state between frames
#[derive(Default)]
struct ImgState {
    frame_index: usize,
    last_frame_time: Option<Instant>,
    started_loading: Option<Instant>,
}

/// The image layout state between frames
pub struct ImgLayoutState {
    frame_index: usize,
    /// When to show the next frame, if the image has one and is playing.
    frame_end: Option<Instant>,
    replacement: Option<AnyElement>,
}

impl Element for Img {
    type RequestLayoutState = ImgLayoutState;
    type PrepaintState = Option<Hitbox>;

    fn id(&self) -> Option<ElementId> {
        self.interactivity.element_id.clone()
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        self.interactivity.source_location()
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut layout_state = ImgLayoutState {
            frame_index: 0,
            frame_end: None,
            replacement: None,
        };

        window.with_optional_state_mut::<ImgState, _>(global_id, |mut state, window| {
            let mut frame_index = state.as_ref().map(|state| state.frame_index).unwrap_or(0);

            let layout_id = self.interactivity.request_layout(
                global_id,
                inspector_id,
                window,
                cx,
                |mut style, window, cx| {
                    let mut replacement_id = None;

                    let cache = window.resolve_image_cache(self.image_cache.as_ref());
                    match self.source.use_data(cache, window, cx) {
                        Some(Ok(data)) => {
                            let frame_count = data.retained_frames().len();
                            let max_frame_index = frame_count.saturating_sub(1);

                            if let Some(state) = &mut state {
                                state.frame_index = state.frame_index.min(max_frame_index);
                                if frame_count > 1 && !cx.reduce_motion() {
                                    if window.is_window_active() {
                                        let current_time = cx.background_executor().now();
                                        if let Some(last_frame_time) = state.last_frame_time {
                                            let elapsed = current_time - last_frame_time;
                                            let frame_duration =
                                                data.frame_duration(state.frame_index);

                                            if elapsed >= frame_duration {
                                                state.frame_index =
                                                    (state.frame_index + 1) % frame_count;
                                                // Resume from here after a long pause instead of
                                                // rushing through the missed frames.
                                                let late = elapsed - frame_duration;
                                                let next_duration =
                                                    data.frame_duration(state.frame_index);
                                                let start = if late < next_duration {
                                                    current_time - late
                                                } else {
                                                    current_time
                                                };
                                                state.last_frame_time = Some(start);
                                            }
                                        } else {
                                            state.last_frame_time = Some(current_time);
                                        }
                                    } else {
                                        state.last_frame_time = None;
                                    }
                                } else {
                                    state.last_frame_time = None;
                                }
                                state.started_loading = None;
                                frame_index = state.frame_index;
                                layout_state.frame_end = state.last_frame_time.and_then(|start| {
                                    start.checked_add(data.frame_duration(frame_index))
                                });
                            }

                            let image_size = data.render_size(frame_index);
                            // An image without frames is 0x0, so the divisions below would give
                            // NaN. A NaN ratio misses the layout cache on every draw. A NaN length
                            // fills the element's maximum size, if it has one.
                            let has_ratio = image_size.width > px(0.) && image_size.height > px(0.);

                            // With one dimension and an explicit ratio, leave the other
                            // dimension automatic so layout can resolve it against the parent.
                            let use_intrinsic_size = style.aspect_ratio.is_none()
                                || (style.size.width == Length::Auto
                                    && style.size.height == Length::Auto);
                            if style.aspect_ratio.is_none() && has_ratio {
                                style.aspect_ratio = Some(image_size.width / image_size.height);
                            }

                            if use_intrinsic_size && style.size.width == Length::Auto {
                                style.size.width = match style.size.height {
                                    Length::Definite(DefiniteLength::Absolute(abs_length))
                                        if has_ratio =>
                                    {
                                        let height_px = abs_length.to_pixels(window.rem_size());
                                        Length::Definite(
                                            px(image_size.width.0 * height_px.0
                                                / image_size.height.0)
                                            .into(),
                                        )
                                    }
                                    Length::Definite(
                                        DefiniteLength::Absolute(_) | DefiniteLength::Fraction(_),
                                    )
                                    | Length::Auto => Length::Definite(image_size.width.into()),
                                };
                            }

                            if use_intrinsic_size && style.size.height == Length::Auto {
                                style.size.height = match style.size.width {
                                    Length::Definite(DefiniteLength::Absolute(abs_length))
                                        if has_ratio =>
                                    {
                                        let width_px = abs_length.to_pixels(window.rem_size());
                                        Length::Definite(
                                            px(image_size.height.0 * width_px.0
                                                / image_size.width.0)
                                            .into(),
                                        )
                                    }
                                    Length::Definite(
                                        DefiniteLength::Absolute(_) | DefiniteLength::Fraction(_),
                                    )
                                    | Length::Auto => Length::Definite(image_size.height.into()),
                                };
                            }
                        }
                        Some(_err) => {
                            if let Some(fallback) = self.style.fallback.as_ref() {
                                let mut element = fallback();
                                replacement_id = Some(element.request_layout(window, cx));
                                layout_state.replacement = Some(element);
                            }
                            if let Some(state) = &mut state {
                                state.started_loading = None;
                            }
                        }
                        None => {
                            if let Some(state) = &mut state
                                && let Some(loading) = self.style.loading.as_ref()
                            {
                                let now = cx.background_executor().now();
                                let started_loading = *state.started_loading.get_or_insert(now);
                                let show_at = started_loading + LOADING_DELAY;
                                if now >= show_at {
                                    let mut element = loading();
                                    replacement_id = Some(element.request_layout(window, cx));
                                    layout_state.replacement = Some(element);
                                } else {
                                    window.request_animation_frame_at(show_at);
                                }
                            }
                        }
                    }

                    window.request_layout(style, replacement_id, cx)
                },
            );

            layout_state.frame_index = frame_index;

            (layout_id, layout_state)
        })
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.interactivity.prepaint(
            global_id,
            inspector_id,
            bounds,
            // Scroll clamping adds the padding, and an image has no children to scroll.
            Default::default(),
            window,
            cx,
            |style, _, hitbox, window, cx| {
                // Group styles need the group's hitbox, which is known only while painting, so they
                // can show the image after this. Drop the replacement so that it isn't painted
                // without prepaint.
                if style.display == Display::None {
                    request_layout.replacement = None;
                    return hitbox;
                }

                if let Some(replacement) = &mut request_layout.replacement {
                    replacement.prepaint(window, cx);
                }

                hitbox
            },
        )
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout_state: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let source = self.source.clone();
        self.interactivity.paint(
            global_id,
            inspector_id,
            bounds,
            hitbox.as_ref(),
            window,
            cx,
            |style, window, cx| {
                // skip the image and its replacement
                if style.display == Display::None {
                    return;
                }

                let cache = window.resolve_image_cache(self.image_cache.as_ref());
                if let Some(Ok(data)) = source.use_data(cache, window, cx) {
                    if data.retained_frames().is_empty() {
                        return;
                    }
                    let new_bounds = self
                        .style
                        .object_fit
                        .fit(bounds, data.render_size(layout_state.frame_index));
                    let corner_radii = style.corner_radii.to_pixels(window.rem_size());
                    let painted = if global_id.is_some() && data.stream().is_some() {
                        let mode = if window.is_window_active() && !cx.reduce_motion() {
                            PlaybackMode::Playing
                        } else {
                            PlaybackMode::Paused
                        };
                        window.paint_streamed_image(
                            bounds,
                            new_bounds,
                            corner_radii,
                            &data,
                            mode,
                            self.style.grayscale,
                            cx,
                        )
                    } else {
                        window.paint_retained_image(
                            bounds,
                            new_bounds,
                            corner_radii,
                            &data,
                            layout_state.frame_index,
                            layout_state.frame_end,
                            self.style.grayscale,
                        )
                    };
                    painted.log_err();
                } else if let Some(replacement) = &mut layout_state.replacement {
                    replacement.paint(window, cx);
                }
            },
        )
    }
}

impl Styled for Img {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.interactivity.base_style
    }
}

impl InteractiveElement for Img {
    fn interactivity(&mut self) -> &mut Interactivity {
        &mut self.interactivity
    }
}

impl StatefulInteractiveElement for Img {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RenderImage;
    use crate::{
        AppContext as _, Context, Corners, DevicePixels, Empty, ImageCacheError, ImageFrame,
        IntoElement, Modifiers, ParentElement as _, Render, RequestFrameOptions, Size,
        TestAppContext, VisualTestContext, canvas, div, point, px, relative, size,
    };
    use std::{cell::Cell, rc::Rc, sync::Arc};

    const TEST_IMG_ID: &str = "test-img";

    fn test_image(frame_count: usize) -> Arc<RenderImage> {
        Arc::new(RenderImage::for_test(frame_count, 1, 1))
    }

    fn test_image_with_size(width: u32, height: u32) -> Arc<RenderImage> {
        Arc::new(RenderImage::for_test(1, width, height))
    }

    /// Overwrites the cached `frame_index` of the sibling `img` during paint.
    fn seed_frame_index(frame_index: usize) -> impl IntoElement {
        canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                window.with_global_id(TEST_IMG_ID.into(), |id, window| {
                    window.with_element_state::<ImgState, _>(id, |state, _| {
                        let mut state = state.expect("img state should be initialized");
                        state.frame_index = frame_index;
                        ((), state)
                    });
                });
            },
        )
    }

    #[gpui::test]
    fn zero_frame_image_does_not_panic_on_paint(cx: &mut TestAppContext) {
        cx.add_empty_window()
            .draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
                img(ImageSource::Render(test_image(0))).into_any_element()
            });
    }

    #[gpui::test]
    fn hidden_image_skips_its_fallback(cx: &mut TestAppContext) {
        cx.add_empty_window()
            .draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
                img(|_: &mut Window, _: &mut App| {
                    Some(Err(ImageCacheError::Asset("missing".into())))
                })
                .hidden()
                .with_fallback(|| "fallback".into_any_element())
                .into_any_element()
            });
    }

    #[gpui::test]
    fn fallback_hidden_in_prepaint_is_not_painted_by_a_group_style(cx: &mut TestAppContext) {
        struct HiddenUntilGroupHover {
            fallback_painted: Rc<Cell<bool>>,
        }

        impl Render for HiddenUntilGroupHover {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let fallback_painted = self.fallback_painted.clone();
                div().group("row").size(px(100.)).child(
                    img(|_: &mut Window, _: &mut App| {
                        Some(Err(ImageCacheError::Asset("missing".into())))
                    })
                    .hidden()
                    .group_hover("row", |style| style.flex())
                    .with_fallback(move || {
                        let fallback_painted = fallback_painted.clone();
                        canvas(|_, _, _| {}, move |_, _, _, _| fallback_painted.set(true))
                            .into_any_element()
                    }),
                )
            }
        }

        let fallback_painted = Rc::new(Cell::new(false));
        let (_, mut cx) = cx.add_window_view(|_, _| HiddenUntilGroupHover {
            fallback_painted: fallback_painted.clone(),
        });
        cx.simulate_mouse_move(point(px(10.), px(10.)), None, Modifiers::default());
        cx.update(|window, _| window.refresh());
        cx.run_until_parked_with_frame();
        assert!(!fallback_painted.get());
    }

    fn test_svg_image(cx: &TestAppContext) -> Arc<RenderImage> {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><rect x="4" y="4" width="16" height="16" fill="#f00"/></svg>"##;
        cx.read(App::svg_renderer)
            .render_single_frame(svg, 1.0)
            .expect("test SVG should render")
    }

    #[gpui::test]
    fn svg_with_embedded_bitmap_reuses_the_loaded_frame(cx: &mut TestAppContext) {
        let bitmap = r#"<image width="8" height="8" href="data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw=="/>"#;
        for content in [
            format!(r#"<g opacity=".8">{bitmap}</g>"#),
            format!(
                r#"<defs>
                <mask id="a" mask="url(#b)"><rect width="8" height="8" fill="white"/></mask>
                <mask id="b" mask="url(#c)"><rect width="8" height="8" fill="white"/></mask>
                <mask id="c">{bitmap}</mask>
            </defs><rect width="8" height="8" mask="url(#a)"/>"#
            ),
        ] {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">{content}</svg>"#
            );
            let image = cx
                .read(App::svg_renderer)
                .render_single_frame(svg.as_bytes(), 1.)
                .unwrap();
            let mut window = cx.add_empty_window();
            window.simulate_scale_factor_change(1.);
            window.update(|window, cx| {
                window.replace_root(cx, |_, _| SvgImageView {
                    image: image.clone(),
                    sizes: vec![size(px(32.), px(32.)), size(px(64.), px(64.))],
                });
                window.draw(cx);
                let sprites = &window.rendered_frame.scene.polychrome_sprites;
                assert_eq!(sprites.len(), 2);
                assert_eq!(sprites[0].tile.bounds.size, image.size(0));
                assert_eq!(sprites[0].tile, sprites[1].tile);
                assert!(image.svg.is_none());
            });
        }
    }

    struct SvgImageView {
        image: Arc<RenderImage>,
        sizes: Vec<Size<Pixels>>,
    }

    impl Render for SvgImageView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().flex().children(self.sizes.iter().map(|&size| {
                img(ImageSource::Render(self.image.clone()))
                    .w(size.width)
                    .h(size.height)
                    .object_fit(ObjectFit::Fill)
            }))
        }
    }

    #[gpui::test]
    fn large_svg_raster_caps_pixels_without_changing_layout(cx: &mut TestAppContext) {
        let image = test_svg_image(cx);
        let mut window = cx.add_empty_window();
        window.simulate_scale_factor_change(4.);
        window.update(|window, cx| {
            window.replace_root(cx, |_, _| SvgImageView {
                image,
                sizes: vec![size(px(1280.), px(1280.))],
            });
            window.draw(cx);
        });
        window.run_until_parked();
        window.update(|window, _| {
            let sprite = window.rendered_frame.scene.polychrome_sprites[0];
            assert_eq!(
                sprite.bounds.size.map(DevicePixels::from),
                size(DevicePixels(5120), DevicePixels(5120))
            );
            assert_eq!(
                sprite.tile.bounds.size,
                size(DevicePixels(4096), DevicePixels(4096))
            );
        });
    }

    #[gpui::test]
    fn thin_svg_image_still_paints_when_capped(cx: &mut TestAppContext) {
        let image = test_svg_image(cx);
        let (_, mut window) = cx.add_window_view(|_, _| SvgImageView {
            image: image.clone(),
            sizes: vec![size(px(1.), px(10_000.))],
        });
        window.run_until_parked();
        window.update(|window, cx| {
            window.draw(cx);
            let tile = window.rendered_frame.scene.polychrome_sprites[0].tile;
            assert_eq!(tile.bounds.size, size(DevicePixels(1), DevicePixels(8192)));
        });
    }

    #[gpui::test]
    fn svg_image_reuses_nine_sizes_per_window(cx: &mut TestAppContext) {
        let image = test_svg_image(cx);
        let sizes: Vec<_> = (12..21)
            .map(|width| size(px(width as f32), px(width as f32)))
            .collect();
        for scale in [1., 2.] {
            let (_, mut window) = cx.add_window_view(|_, _| SvgImageView {
                image: image.clone(),
                sizes: sizes.clone(),
            });
            window.simulate_scale_factor_change(scale);
            window.run_until_parked();
            let mut tiles = || {
                window.update(|window, cx| {
                    window.draw(cx);
                    window
                        .rendered_frame
                        .scene
                        .polychrome_sprites
                        .iter()
                        .map(|sprite| {
                            assert_eq!(
                                sprite.tile.bounds.size,
                                sprite.bounds.size.map(DevicePixels::from)
                            );
                            (sprite.tile.texture_id, sprite.tile.bounds)
                        })
                        .collect::<Vec<_>>()
                })
            };
            let first = tiles();
            assert_eq!(first.len(), sizes.len());
            assert_eq!(tiles(), first);
        }
    }

    #[gpui::test]
    fn dropping_svg_image_drops_its_painted_rasters(cx: &mut TestAppContext) {
        let image = test_svg_image(cx);
        let (view, mut window) = cx.add_window_view(|_, _| SvgImageView {
            image: image.clone(),
            sizes: vec![size(px(40.), px(40.))],
        });
        window.run_until_parked();
        window.update(|window, cx| {
            window.draw(cx);
            assert!(window.has_image_atlas_entry(&image));
            window.drop_image(image.clone()).unwrap();
            assert!(window.has_image_atlas_entry(&image));
            view.update(cx, |view, cx| {
                view.sizes.clear();
                cx.notify();
            });
            window.draw(cx);
            assert!(!window.has_image_atlas_entry(&image));
        });
    }

    #[gpui::test]
    fn clipped_svg_image_is_cropped_at_its_snapped_edges(cx: &mut TestAppContext) {
        let image = test_svg_image(cx);
        let window = &mut cx.add_empty_window();
        let snap = |bounds: Bounds<Pixels>, scale_factor: f32| {
            [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()]
                .map(|edge| crate::util::round_to_device_pixel(edge.0, scale_factor) as i32)
        };
        let mut misaligned = Vec::new();
        for scale_factor in [1.25, 1.5] {
            window.simulate_scale_factor_change(scale_factor);
            for (x, y, width) in [(0.3, 0.7, 20.4), (1.5, 0.5, 17.3), (2.7, 3.3, 21.1)] {
                // A square image centered in and clipped by a shorter box, as `ObjectFit::Cover` does.
                let bounds = Bounds::new(point(px(x), px(y)), size(px(width), px(13.)));
                let image_bounds = ObjectFit::Cover.get_bounds(bounds, image.size(0));
                let paint = |window: &mut crate::VisualTestContext| {
                    window.draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
                        let image = image.clone();
                        canvas(
                            |_, _, _| (),
                            move |_, _, window, _| {
                                for clip in [image_bounds, bounds] {
                                    window
                                        .paint_image(
                                            clip,
                                            image_bounds,
                                            Corners::default(),
                                            image.clone(),
                                            0,
                                            false,
                                        )
                                        .unwrap();
                                }
                            },
                        )
                        .size_full()
                        .into_any_element()
                    })
                };
                paint(window);
                window.run_until_parked();
                paint(window);
                let (full_tile, clipped) = window.update(|window, _| {
                    let sprites = &window.rendered_frame.scene.polychrome_sprites;
                    let [.., full, clipped] = sprites.as_slice() else {
                        panic!("both paints should insert a sprite");
                    };
                    (full.tile.bounds, *clipped)
                });

                let [image_left, image_top, ..] = snap(image_bounds, scale_factor);
                let [left, top, right, bottom] = snap(bounds, scale_factor);
                assert_eq!(
                    clipped.bounds.origin.map(|value| value.0 as i32),
                    point(left, top),
                );
                let crop = (
                    clipped.tile.bounds.origin.x.0 - full_tile.origin.x.0,
                    clipped.tile.bounds.origin.y.0 - full_tile.origin.y.0,
                    clipped.tile.bounds.size.width.0,
                    clipped.tile.bounds.size.height.0,
                );
                let expected = (
                    left - image_left,
                    top - image_top,
                    right - left,
                    bottom - top,
                );
                if crop != expected {
                    misaligned.push((scale_factor, x, y, width, crop, expected));
                }
            }
        }
        assert!(
            misaligned.is_empty(),
            "(scale, x, y, width, crop, expected) not texel for texel: {misaligned:?}"
        );
    }

    #[gpui::test]
    fn image_object_fit_cover_crops_to_element_bounds(cx: &mut TestAppContext) {
        let mut window = cx.add_empty_window();
        let image = test_image_with_size(200, 100);
        window.draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
            img(ImageSource::Render(image.clone()))
                .size_full()
                .object_fit(ObjectFit::Fill)
                .into_any_element()
        });
        let full_tile_bounds = window.update(|window, _| {
            window
                .rendered_frame
                .scene
                .polychrome_sprites
                .last()
                .expect("fill image should paint a sprite")
                .tile
                .bounds
        });

        window.draw(point(px(10.), px(20.)), size(px(100.), px(100.)), |_, _| {
            img(ImageSource::Render(image))
                .size_full()
                .object_fit(ObjectFit::Cover)
                .into_any_element()
        });

        let (rendered_bounds, rendered_tile_bounds, scale_factor) = window.update(|window, _| {
            let sprite = window
                .rendered_frame
                .scene
                .polychrome_sprites
                .last()
                .expect("cover image should paint a sprite");
            (sprite.bounds, sprite.tile.bounds, window.scale_factor())
        });
        assert_eq!(
            rendered_bounds,
            Bounds {
                origin: point(px(10.).scale(scale_factor), px(20.).scale(scale_factor)),
                size: size(px(100.).scale(scale_factor), px(100.).scale(scale_factor)),
            }
        );
        assert_eq!(
            (
                rendered_tile_bounds.origin.x.0 - full_tile_bounds.origin.x.0,
                rendered_tile_bounds.origin.y.0 - full_tile_bounds.origin.y.0,
                rendered_tile_bounds.size.width.0,
                rendered_tile_bounds.size.height.0,
            ),
            (50, 0, 100, 100),
        );
    }

    #[gpui::test]
    fn image_crop_narrower_than_half_a_texel_keeps_one_texel(cx: &mut TestAppContext) {
        let mut window = cx.add_empty_window();
        window.draw(point(px(0.), px(0.)), size(px(2.), px(32.)), |_, _| {
            img(ImageSource::Render(test_image_with_size(1, 4)))
                .size_full()
                .object_fit(ObjectFit::Cover)
                .into_any_element()
        });

        window.update(|window, _| {
            let sprite = window
                .rendered_frame
                .scene
                .polychrome_sprites
                .last()
                .expect("narrow image should paint a sprite");
            assert_eq!(
                sprite.tile.bounds.size,
                size(DevicePixels(1), DevicePixels(4))
            );
        });
    }

    #[gpui::test]
    fn image_crop_at_far_edge_stays_inside_source_tile(cx: &mut TestAppContext) {
        let mut window = cx.add_empty_window();
        let image = test_image_with_size(4, 4);
        window.draw(point(px(0.), px(0.)), size(px(16.), px(16.)), |_, _| {
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let image_bounds = Bounds::new(bounds.origin, size(px(16.), px(16.)));
                    let crop = Bounds::new(
                        bounds.origin + point(px(14.), px(14.)),
                        size(px(2.), px(2.)),
                    );
                    for bounds in [image_bounds, crop] {
                        window
                            .paint_image(
                                bounds,
                                image_bounds,
                                Corners::default(),
                                image.clone(),
                                0,
                                false,
                            )
                            .unwrap();
                    }
                },
            )
            .size_full()
        });

        window.update(|window, _| {
            let [full, cropped] = window.rendered_frame.scene.polychrome_sprites.as_slice() else {
                panic!("expected full and cropped sprites");
            };
            assert_eq!(
                cropped.tile.bounds,
                Bounds::new(
                    full.tile.bounds.origin + point(DevicePixels(3), DevicePixels(3)),
                    size(DevicePixels(1), DevicePixels(1)),
                )
            );
        });
    }

    #[gpui::test]
    fn explicit_aspect_ratio_sizes_the_auto_axis(cx: &mut TestAppContext) {
        let mut window = cx.add_empty_window();
        let image = test_image_with_size(40, 80);
        for element in [
            img(ImageSource::Render(image.clone())).w(relative(0.5)),
            img(ImageSource::Render(image.clone())).h(relative(0.5)),
            img(ImageSource::Render(image.clone())).w(px(120.)),
            img(ImageSource::Render(image)).h(px(90.)),
        ] {
            let container = size(px(240.), px(180.));
            window.draw(point(px(0.), px(0.)), container, |_, _| {
                div()
                    .w(container.width)
                    .h(container.height)
                    .child(element.aspect_ratio(4. / 3.).object_fit(ObjectFit::Fill))
                    .into_any_element()
            });
            window.update(|window, _| {
                let sprite = window
                    .rendered_frame
                    .scene
                    .polychrome_sprites
                    .last()
                    .expect("loaded image should paint a sprite");
                assert_eq!(
                    sprite.bounds.size,
                    size(px(120.), px(90.)).scale(window.scale_factor())
                );
            });
        }
    }

    #[gpui::test]
    fn explicit_aspect_ratio_is_not_overridden_by_intrinsic_ratio(cx: &mut TestAppContext) {
        let mut window = cx.add_empty_window();

        // A portrait image in a square container
        window.draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
            div()
                .size(px(100.))
                .overflow_hidden()
                .child(
                    img(ImageSource::Render(test_image_with_size(100, 200)))
                        .size_full()
                        .aspect_square()
                        .object_fit(ObjectFit::Contain),
                )
                .into_any_element()
        });

        let (rendered_bounds, scale_factor) = window.update(|window, _| {
            let sprite = window
                .rendered_frame
                .scene
                .polychrome_sprites
                .last()
                .expect("contained image should paint a sprite");
            (sprite.bounds, window.scale_factor())
        });

        // The element stays 100x100, so the image is letterboxed horizontally
        assert_eq!(
            rendered_bounds,
            Bounds {
                origin: point(px(25.).scale(scale_factor), px(0.).scale(scale_factor)),
                size: size(px(50.).scale(scale_factor), px(100.).scale(scale_factor)),
            }
        );
    }

    #[gpui::test]
    fn svg_image_object_fit_uses_the_display_size(cx: &mut TestAppContext) {
        // The SVG is 24x24, and is rasterized at twice that size.
        let image = test_svg_image(cx);
        let window = &mut cx.add_empty_window();
        let cases: [(&str, fn() -> ObjectFit, Bounds<Pixels>); 2] = [
            (
                "none",
                || ObjectFit::None,
                Bounds::new(point(px(0.), px(0.)), size(px(24.), px(24.))),
            ),
            (
                "scale down",
                || ObjectFit::ScaleDown,
                Bounds::new(point(px(3.), px(3.)), size(px(24.), px(24.))),
            ),
        ];
        for (name, object_fit, expected) in cases {
            let paint = |window: &mut crate::VisualTestContext| {
                window.draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
                    img(ImageSource::Render(image.clone()))
                        .size(px(30.))
                        .object_fit(object_fit())
                        .into_any_element()
                })
            };
            paint(window);
            window.run_until_parked();
            paint(window);
            window.update(|window, _| {
                let sprites = &window.rendered_frame.scene.polychrome_sprites;
                let sprite = sprites.last().expect("the image should paint a sprite");
                assert_eq!(
                    sprite.bounds,
                    expected.scale(window.scale_factor()),
                    "{name}"
                );
            });
        }
    }

    #[gpui::test]
    fn image_object_fit_cover_clamps_corner_radii_to_visible_bounds(cx: &mut TestAppContext) {
        let mut window = cx.add_empty_window();
        window.draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
            img(ImageSource::Render(test_image_with_size(200, 100)))
                .size_full()
                .rounded(px(100.))
                .object_fit(ObjectFit::Cover)
                .into_any_element()
        });

        let (corner_radius, expected_corner_radius) = window.update(|window, _| {
            (
                window
                    .rendered_frame
                    .scene
                    .polychrome_sprites
                    .last()
                    .map(|sprite| sprite.corner_radii.top_left),
                px(50.).scale(window.scale_factor()),
            )
        });
        assert_eq!(corner_radius, Some(expected_corner_radius));
    }

    #[gpui::test]
    fn rounded_image_radii_fit_snapped_bounds(cx: &mut TestAppContext) {
        struct RoundedImages {
            wide: Arc<RenderImage>,
            tall: Arc<RenderImage>,
        }

        impl Render for RoundedImages {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let sides = [17., 18., 19., 21., 23., 25., 29., 31.];
                div().size_full().children(
                    [self.wide.clone(), self.tall.clone()]
                        .into_iter()
                        .enumerate()
                        .flat_map(|(row, image)| {
                            sides.into_iter().enumerate().map(move |(column, side)| {
                                img(ImageSource::Render(image.clone()))
                                    .absolute()
                                    .left(px(column as f32 * 40.))
                                    .top(px(row as f32 * 40.))
                                    .size(px(side))
                                    .rounded_full()
                            })
                        }),
                )
            }
        }

        let window = cx.add_window(|_, _| RoundedImages {
            wide: test_image_with_size(16, 11),
            tall: test_image_with_size(11, 16),
        });
        for scale_factor in [1., 1.25, 1.5, 1.75, 2., 2.5, 3.] {
            cx.platform()
                .expect_window(window.into())
                .simulate_scale_factor_change(scale_factor);
            cx.update_window(window.into(), |_, window, cx| {
                window.draw(cx);
                let sprites = &window.rendered_frame.scene.polychrome_sprites;
                assert_eq!(sprites.len(), 16);
                for sprite in sprites {
                    assert_eq!(
                        sprite.corner_radii,
                        sprite
                            .corner_radii
                            .clamp_radii_for_quad_size(sprite.bounds.size),
                        "scale={scale_factor}, bounds={:?}",
                        sprite.bounds,
                    );
                }
            })
            .unwrap();
        }
    }

    #[gpui::test]
    fn stale_frame_index_is_clamped_when_image_changes(cx: &mut TestAppContext) {
        let mut window = cx.add_empty_window();

        // Assert that a cached frame_index from a previous multi-frame image
        // does not cause an out-of-bounds panic when the image is replaced
        // with one that has fewer frames.
        window.draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
            div()
                .child(img(ImageSource::Render(test_image(5))).id(TEST_IMG_ID))
                .child(seed_frame_index(4))
                .into_any_element()
        });
        window.draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
            img(ImageSource::Render(test_image(1)))
                .id(TEST_IMG_ID)
                .into_any_element()
        });
    }

    #[gpui::test]
    fn image_without_frames_reuses_its_layout(cx: &mut TestAppContext) {
        for (name, image) in [("1x1", test_image(1)), ("empty", test_image(0))] {
            // Each image has its own window, so only its first draw creates the layout node.
            let mut window = cx.add_empty_window();
            let space = size(px(200.), px(200.));
            let needs_layout = [(); 3].map(|()| {
                let mut needs_layout = false;
                window.draw(point(px(0.), px(0.)), space, |window, cx| {
                    let mut image = img(ImageSource::Render(image.clone())).into_any_element();
                    let layout_id = image.request_layout(window, cx);
                    needs_layout = window.is_layout_dirty(layout_id);
                    image.layout_as_root(space.into(), window, cx);
                    Empty
                });
                needs_layout
            });
            assert_eq!(needs_layout, [true, false, false], "{name} image");
        }
    }

    #[gpui::test]
    fn image_without_frames_takes_no_space_on_automatic_axes(cx: &mut TestAppContext) {
        let mut window = cx.add_empty_window();
        let cases: [(fn(Img) -> Img, Size<Pixels>); 3] = [
            (|image| image, size(px(0.), px(0.))),
            (
                |image| image.w(px(100.)).max_h(px(30.)),
                size(px(100.), px(0.)),
            ),
            (
                |image| image.h(px(100.)).max_w(px(30.)),
                size(px(0.), px(100.)),
            ),
        ];
        for (index, (sizing, expected)) in cases.into_iter().enumerate() {
            window.draw(point(px(0.), px(0.)), size(px(200.), px(200.)), |_, _| {
                div()
                    .size_full()
                    .child(
                        sizing(img(ImageSource::Render(test_image(0))))
                            .debug_selector(|| "image".into()),
                    )
                    .into_any_element()
            });
            let bounds = window
                .debug_bounds("image")
                .expect("the image should be laid out");
            assert_eq!(bounds.size, expected, "sizing {index}");
        }
    }

    /// Runs what is due and delivers a vsync. Returns whether the window drew.
    fn draws(cx: &mut VisualTestContext) -> bool {
        cx.run_until_parked();
        let draw_count = cx.platform_window().draw_count();
        cx.run_frame();
        cx.platform_window().draw_count() > draw_count
    }

    struct AnimatedImageView {
        image: Arc<RenderImage>,
    }

    impl Render for AnimatedImageView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            img(ImageSource::Render(self.image.clone())).id(TEST_IMG_ID)
        }
    }

    #[gpui::test]
    fn animated_image_redraws_only_when_its_frame_ends(cx: &mut TestAppContext) {
        let frame = |colour: [u8; 4]| {
            ImageFrame::from_bgra(1, 1, colour.to_vec(), Duration::from_millis(100)).unwrap()
        };
        let image = Arc::new(RenderImage::from_frames([
            frame([0, 0, 255, 255]),
            frame([255, 0, 0, 255]),
        ]));
        let window = cx.add_window(|_, _| AnimatedImageView { image });
        let platform_window = cx.platform().expect_window(window.into());
        platform_window.simulate_active_status_change(true);
        window.update(cx, |_, window, _| window.refresh()).unwrap();
        platform_window.simulate_frame_request(RequestFrameOptions::default());
        // The tile the window drew last: each frame of the picture has its own.
        let shown = |cx: &mut TestAppContext| {
            window
                .update(cx, |_, window, _| {
                    window
                        .rendered_frame
                        .scene
                        .polychrome_sprites
                        .last()
                        .unwrap()
                        .tile
                        .tile_id
                })
                .unwrap()
        };
        let first_frame = shown(cx);
        let drawn = platform_window.draw_count();

        // 50 ms into frame 0 (100 ms): a vsync draws nothing.
        cx.advance_clock(Duration::from_millis(50));
        platform_window.simulate_frame_request(RequestFrameOptions::default());
        assert_eq!(platform_window.draw_count(), drawn);

        // Frame 0 ends at 100 ms: its wake redraws the window, and frame 1 is shown.
        cx.advance_clock(Duration::from_millis(60));
        cx.run_until_parked();
        platform_window.simulate_frame_request(RequestFrameOptions::default());
        assert_eq!(platform_window.draw_count(), drawn + 1);
        let second_frame = shown(cx);
        assert_ne!(second_frame, first_frame);

        // Frame 1 ends at 200 ms, and frame 0 comes back.
        cx.advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        platform_window.simulate_frame_request(RequestFrameOptions::default());
        assert_eq!(platform_window.draw_count(), drawn + 2);
        assert_eq!(shown(cx), first_frame);
    }

    type Placement = fn(Stateful<Img>) -> Stateful<Img>;

    struct PlacedImageView {
        image: Arc<RenderImage>,
        placement: Option<Placement>,
    }

    impl Render for PlacedImageView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let image = img(ImageSource::Render(self.image.clone())).id(TEST_IMG_ID);
            div()
                .size(px(50.))
                .overflow_hidden()
                .child(match self.placement {
                    Some(placement) => placement(image),
                    None => image,
                })
        }
    }

    #[gpui::test]
    fn animated_image_redraws_only_while_it_is_visible(cx: &mut TestAppContext) {
        const DELAY: Duration = Duration::from_millis(100);
        let hidden: [(&str, Placement); 3] = [
            ("invisible", |image| image.invisible()),
            ("not displayed", |image| image.hidden()),
            ("clipped", |image| image.absolute().top(px(100.))),
        ];
        for (name, hide) in hidden {
            let frame =
                |value| ImageFrame::from_bgra(1, 1, vec![value; 4], DELAY).expect("valid frame");
            let image = Arc::new(RenderImage::from_frames([0, 1, 2, 3].map(frame)));
            let (view, mut cx) = cx.add_window_view(|_, _| PlacedImageView {
                image: image.clone(),
                placement: None,
            });
            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
            cx.run_frame();
            let place = |placement: Option<Placement>, cx: &mut VisualTestContext| {
                view.update(cx, |view, cx| {
                    view.placement = placement;
                    cx.notify();
                });
                assert!(draws(cx));
            };
            let redraws = |cx: &mut VisualTestContext| {
                let redraws = (0..10).filter(|_| {
                    cx.advance_clock(DELAY);
                    draws(cx)
                });
                redraws.count()
            };
            assert_eq!(redraws(&mut cx), 10, "{name}");
            place(Some(hide), &mut cx);
            assert_eq!(redraws(&mut cx), 0, "{name}");

            // It continues at its own pace instead of rushing through the time it missed.
            place(None, &mut cx);
            assert!(!draws(&mut cx), "{name}");
            assert_eq!(redraws(&mut cx), 10, "{name}");
        }
    }

    #[gpui::test]
    fn loading_placeholder_appears_after_the_delay(cx: &mut TestAppContext) {
        struct LoadingView(Rc<Cell<bool>>);

        impl Render for LoadingView {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let shown = self.0.clone();
                img(|_: &mut Window, _: &mut App| None)
                    .id(TEST_IMG_ID)
                    .with_loading(move || {
                        shown.set(true);
                        div().into_any_element()
                    })
            }
        }

        let shown = Rc::new(Cell::new(false));
        let (view, mut cx) = cx.add_window_view(|_, _| LoadingView(shown.clone()));
        draws(&mut cx);
        cx.advance_clock(LOADING_DELAY / 2);
        // Drawing again while the image loads doesn't restart the delay.
        view.update(&mut cx, |_, cx| cx.notify());
        assert!(draws(&mut cx));
        assert!(!shown.get());
        cx.advance_clock(LOADING_DELAY / 2);
        assert!(draws(&mut cx));
        assert!(shown.get());
        cx.advance_clock(LOADING_DELAY * 2);
        assert!(!draws(&mut cx));
    }

    #[gpui::test]
    fn animated_image_with_the_longest_delay_does_not_overflow(cx: &mut TestAppContext) {
        let frame = || ImageFrame::from_bgra(1, 1, vec![0; 4], Duration::MAX).unwrap();
        let image = Arc::new(RenderImage::from_frames([frame(), frame()]));
        let window = cx.add_window(|_, _| AnimatedImageView { image });
        let platform_window = cx.platform().expect_window(window.into());
        platform_window.simulate_active_status_change(true);
        window.update(cx, |_, window, _| window.refresh()).unwrap();
        assert!(platform_window.simulate_frame_request(RequestFrameOptions::default()));
    }

    #[gpui::test]
    fn animated_images_can_be_drawn_without_a_view(cx: &mut TestAppContext) {
        let frame = || ImageFrame::from_bgra(1, 1, vec![0; 4], Duration::from_millis(100));
        let retained = RenderImage::from_frames([frame().unwrap(), frame().unwrap()]);
        let streamed =
            RenderImage::from_animation(0, move || Ok([frame(), frame()].into_iter())).unwrap();
        for image in [retained, streamed].map(Arc::new) {
            let mut cx = cx.add_empty_window();
            cx.update(|window, _| window.activate_window());
            cx.run_until_parked();
            let bounds = size(px(10.), px(10.));
            cx.draw(point(px(0.), px(0.)), bounds, |_, _| {
                img(ImageSource::Render(image)).id(TEST_IMG_ID).size_full()
            });
            cx.run_until_parked();

            let draw_count = cx.platform_window().draw_count();
            cx.advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
            cx.run_frame();
            assert!(cx.platform_window().draw_count() > draw_count);
        }
    }
}
