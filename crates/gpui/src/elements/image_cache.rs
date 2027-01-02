use crate::{
    AnyElement, AnyImageCache, App, Bounds, Display, Element, ElementId, GlobalElementId,
    ImageCacheProvider, InspectorElementId, LayoutId, ParentElement, Pixels, Style,
    StyleRefinement, Styled, Window,
};
use refineable::Refineable;
use smallvec::SmallVec;

/// An image cache element, all its child img elements will use the cache specified by this element.
/// Note that this could as simple as passing an `Entity<T: ImageCache>`
pub fn image_cache(image_cache_provider: impl ImageCacheProvider) -> ImageCacheElement {
    ImageCacheElement {
        image_cache: Box::new(ImageCacheScope::new(image_cache_provider)),
        style: StyleRefinement::default(),
        children: SmallVec::default(),
    }
}

// A provider can create a new cache on each call. Keep the cache from layout
// alongside the provider so divs without a cache don't need extra storage.
pub(super) struct ImageCacheScope<P: ?Sized> {
    pub(super) cache: Option<AnyImageCache>,
    provider: P,
}

impl<P: ImageCacheProvider> ImageCacheScope<P> {
    pub(super) fn new(provider: P) -> Self {
        Self {
            cache: None,
            provider,
        }
    }
}

impl<P: ImageCacheProvider + ?Sized> ImageCacheScope<P> {
    pub(super) fn resolve(&mut self, window: &mut Window, cx: &mut App) -> AnyImageCache {
        let cache = self.provider.provide(window, cx);
        self.cache = Some(cache.clone());
        cache
    }
}

/// An image cache element.
pub struct ImageCacheElement {
    image_cache: Box<ImageCacheScope<dyn ImageCacheProvider>>,
    style: StyleRefinement,
    children: SmallVec<[AnyElement; 2]>,
}

impl ParentElement for ImageCacheElement {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements)
    }
}

impl Styled for ImageCacheElement {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl Element for ImageCacheElement {
    type RequestLayoutState = SmallVec<[LayoutId; 4]>;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let image_cache = self.image_cache.resolve(window, cx);
        window.with_image_cache(Some(image_cache), |window| {
            let child_layout_ids = self
                .children
                .iter_mut()
                .map(|child| child.request_layout(window, cx))
                .collect::<SmallVec<_>>();
            let mut style = Style::default();
            style.refine(&self.style);
            let layout_id = window.request_layout(style, child_layout_ids.iter().copied(), cx);
            (layout_id, child_layout_ids)
        })
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        // skip children
        if self.style.display == Some(Display::None) {
            return;
        }

        window.with_image_cache(self.image_cache.cache.clone(), |window| {
            for child in &mut self.children {
                child.prepaint(window, cx);
            }
        });
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        // skip children
        if self.style.display == Some(Display::None) {
            return;
        }

        window.with_image_cache(self.image_cache.cache.take(), |window| {
            for child in &mut self.children {
                child.paint(window, cx);
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AppContext, Context, Entity, ImageCache, ImageCacheError, IntoElement, Render, RenderImage,
        Resource, RetainAllImageCache, TestAppContext, container_query, deferred, div, img, point,
        px, size,
    };
    use std::sync::Arc;

    struct CountingCache(usize);

    impl ImageCache for CountingCache {
        fn load(
            &mut self,
            _: &Resource,
            _: &mut Window,
            _: &mut App,
        ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
            self.0 += 1;
            None
        }
    }

    #[gpui::test]
    fn image_cache_provider_resolves_once_per_element(cx: &mut TestAppContext) {
        struct Provider(Option<Entity<CountingCache>>);

        impl ImageCacheProvider for Provider {
            fn provide(&mut self, _: &mut Window, cx: &mut App) -> crate::AnyImageCache {
                self.0
                    .take()
                    .unwrap_or_else(|| cx.new(|_| CountingCache(0)))
                    .into()
            }
        }

        let outer = cx.new(|_| CountingCache(0));
        let inner = cx.new(|_| CountingCache(0));
        cx.add_empty_window()
            .draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
                image_cache(Provider(Some(outer.clone())))
                    .child(img("outer.png").size(px(16.)))
                    .child(
                        div()
                            .image_cache(Provider(Some(inner.clone())))
                            .child(img("inner.png").size(px(16.))),
                    )
            });
        let loads = |cache: &Entity<CountingCache>| cache.read_with(cx, |cache, _| cache.0);
        assert_eq!((loads(&outer), loads(&inner)), (2, 2));
    }

    #[gpui::test]
    fn deferred_image_uses_scoped_cache_for_late_layout_and_paint(cx: &mut TestAppContext) {
        struct Overlay;

        impl Render for Overlay {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                deferred(container_query(|_, _, _| img("icon.png").size(px(16.))))
            }
        }

        let cache = cx.new(|_| CountingCache(0));
        let overlay = cx.new(|_| Overlay);
        cx.add_empty_window()
            .draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
                image_cache(cache.clone()).size_full().child(overlay)
            });
        assert_eq!(cache.read_with(cx, |cache, _| cache.0), 2);
    }

    struct Icon;

    impl Render for Icon {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            img("icon.png").size(px(16.))
        }
    }

    #[gpui::test]
    fn pending_retained_image_notifies_a_second_view(cx: &mut TestAppContext) {
        use futures::{FutureExt, StreamExt};

        let cache = cx.update(RetainAllImageCache::new);
        let first = cx.new(|_| Icon);
        let second = cx.new(|_| Icon);
        let mut notifications = cx.notifications(&second);
        let mut window = cx.add_empty_window();
        let draw = |window: &mut crate::VisualTestContext| {
            window.draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
                image_cache(cache.clone())
                    .child(first.clone())
                    .child(second.clone())
            });
            assert_eq!(cache.read_with(cx, |cache, _| cache.len()), 1);
            cx.run_until_parked();
        };

        draw(&mut window);
        assert_eq!(notifications.next().now_or_never(), Some(Some(())));
        draw(&mut window);
        assert_eq!(notifications.next().now_or_never(), None);

        window.update(|window, cx| cache.update(cx, |cache, cx| cache.clear(window, cx)));
        draw(&mut window);
        assert_eq!(notifications.next().now_or_never(), Some(Some(())));
    }

    #[gpui::test]
    fn cached_view_redraws_when_inherited_image_cache_changes(cx: &mut TestAppContext) {
        struct Root {
            cache: Entity<CountingCache>,
            icon: Entity<Icon>,
        }

        impl Render for Root {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().image_cache(self.cache.clone()).child(
                    self.icon
                        .clone()
                        .cached(StyleRefinement::default().size(px(16.))),
                )
            }
        }

        let first = cx.new(|_| CountingCache(0));
        let second = cx.new(|_| CountingCache(0));
        let window = cx.add_window(|_, cx| Root {
            cache: first.clone(),
            icon: cx.new(|_| Icon),
        });
        cx.run_frame();
        let loads = first.read_with(cx, |cache, _| cache.0);
        assert!(loads > 0);
        window.update(cx, |_, _, cx| cx.notify()).unwrap();
        cx.run_frame();
        assert_eq!(first.read_with(cx, |cache, _| cache.0), loads);
        window
            .update(cx, |root, _, cx| {
                root.cache = second.clone();
                cx.notify();
            })
            .unwrap();
        cx.run_frame();
        assert!(second.read_with(cx, |cache, _| cache.0) > 0);
    }

    #[gpui::test]
    fn hidden_image_cache_skips_its_children(cx: &mut TestAppContext) {
        cx.add_empty_window()
            .draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, cx| {
                image_cache(RetainAllImageCache::new(cx))
                    .hidden()
                    .child("child")
                    .into_any_element()
            });
    }
}
