//! Div is the central, reusable element that most GPUI trees will be built from.
//! It functions as a container for other elements, and provides a number of
//! useful features for laying out and styling its children as well as binding
//! mouse events and action handlers. It is meant to be similar to the HTML `<div>`
//! element, but for GPUI.
//!
//! # Build your own div
//!
//! GPUI does not directly provide APIs for stateful, multi step events like `click`
//! and `drag`. We want GPUI users to be able to build their own abstractions for
//! their own needs. However, as a UI framework, we're also obliged to provide some
//! building blocks to make the process of building your own elements easier.
//! For this we have the [`Interactivity`] and the [`StyleRefinement`] structs, as well
//! as several associated traits. Together, these provide the full suite of Dom-like events
//! and Tailwind-like styling that you can use to build your own custom elements. Div is
//! constructed by combining these two systems into an all-in-one element.

use crate::{
    AnyElement, App, Bounds, Display, Edges, Element, ElementId, GlobalElementId, Hitbox,
    ImageCacheProvider, InspectorElementId, InteractiveElement, Interactivity, LayoutId, Overflow,
    ParentElement, Pixels, Point, StyleRefinement, Styled, Visibility, Window,
    element::{ElementBox, element_box},
    point,
};
use smallvec::SmallVec;

#[cfg(feature = "stacker")]
type StackSafe<T> = stacksafe::StackSafe<T>;
#[cfg(not(feature = "stacker"))]
type StackSafe<T> = T;

/// Construct a new [`Div`] element
#[track_caller]
pub fn div() -> Div {
    Div {
        interactivity: Interactivity::boxed(),
        children: SmallVec::default(),
        prepaint_listener: None,
        image_cache: None,
        prepaint_order_fn: None,
    }
}

type PrepaintListener = dyn Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App);
type PrepaintOrder = dyn Fn(&mut Window, &mut App) -> SmallVec<[usize; 8]>;

/// A [`Div`] element, the all-in-one element for building complex UIs in GPUI
pub struct Div {
    // Kept out of line because builder methods move the `Div` by value on every call,
    // and `Interactivity` is over a kilobyte.
    interactivity: ElementBox<Interactivity>,
    children: SmallVec<[StackSafe<AnyElement>; 2]>,
    prepaint_listener: Option<ElementBox<PrepaintListener>>,
    image_cache: Option<ElementBox<dyn ImageCacheProvider>>,
    prepaint_order_fn: Option<ElementBox<PrepaintOrder>>,
}

impl Div {
    /// Add a listener to be called when the children of this `Div` are prepainted.
    /// This allows you to store the [`Bounds`] of the children for later use.
    pub fn on_children_prepainted(
        mut self,
        listener: impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.prepaint_listener = Some(element_box!(listener, PrepaintListener));
        self
    }

    /// Add an image cache at the location of this div in the element tree.
    pub fn image_cache(mut self, cache: impl ImageCacheProvider) -> Self {
        self.image_cache = Some(element_box!(cache, dyn ImageCacheProvider));
        self
    }

    /// Specify a function that determines the order in which children are prepainted.
    ///
    /// The function is called at prepaint time and should return a vector of child indices
    /// in the desired prepaint order. Each index should appear exactly once.
    ///
    /// This is useful when the prepaint of one child affects state that another child reads.
    /// For example, in split editor views, the editor with an autoscroll request should
    /// be prepainted first so its scroll position update is visible to the other editor.
    pub fn with_dynamic_prepaint_order(
        mut self,
        order_fn: impl Fn(&mut Window, &mut App) -> SmallVec<[usize; 8]> + 'static,
    ) -> Self {
        self.prepaint_order_fn = Some(element_box!(order_fn, PrepaintOrder));
        self
    }
}

/// A frame state for a `Div` element, which contains layout IDs for its children.
///
/// This struct is used internally by the `Div` element to manage the layout state of its children
/// during the UI update cycle. It holds a small vector of `LayoutId` values, each corresponding to
/// a child element of the `Div`. These IDs are used to query the layout engine for the computed
/// bounds of the children after the layout phase is complete.
pub struct DivFrameState {
    child_layout_ids: SmallVec<[LayoutId; 2]>,
}

impl Styled for Div {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.interactivity.base_style
    }
}

impl InteractiveElement for Div {
    fn interactivity(&mut self) -> &mut Interactivity {
        &mut self.interactivity
    }
}

impl ParentElement for Div {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        #[cfg(feature = "stacker")]
        self.children
            .extend(elements.into_iter().map(StackSafe::new));
        #[cfg(not(feature = "stacker"))]
        self.children.extend(elements);
    }
}

impl Element for Div {
    type RequestLayoutState = DivFrameState;
    type PrepaintState = Option<Hitbox>;

    fn id(&self) -> Option<ElementId> {
        self.interactivity.element_id.clone()
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        self.interactivity.source_location()
    }

    fn a11y_role(&self) -> Option<accesskit::Role> {
        // Nodes with `GenericContainer` should never be reported to accesskit.
        // Equivalent to an HTML div with no role.
        self.interactivity
            .override_role
            .filter(|role| *role != accesskit::Role::GenericContainer)
    }

    fn write_a11y_info(&self, node: &mut accesskit::Node) {
        self.interactivity.write_a11y_info(node);
    }

    fn a11y_synthetic_children(
        &mut self,
        _prepaint: &mut Self::PrepaintState,
        builder: &mut crate::A11ySubtreeBuilder,
    ) {
        if let Some(f) = self.interactivity.a11y_synthetic_children.take() {
            f(builder);
        }
    }

    #[cfg_attr(feature = "stacker", stacksafe::stacksafe)]
    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut child_layout_ids = SmallVec::new();
        let image_cache = self
            .image_cache
            .as_mut()
            .map(|provider| provider.provide(window, cx));

        let layout_id = window.with_image_cache(image_cache, |window| {
            self.interactivity.request_layout(
                global_id,
                inspector_id,
                window,
                cx,
                |style, window, cx| {
                    window.with_text_style(style.text_style().cloned(), |window| {
                        child_layout_ids = self
                            .children
                            .iter_mut()
                            .map(|child| child.request_layout(window, cx))
                            .collect::<SmallVec<_>>();
                        window.request_layout(style, child_layout_ids.iter().copied(), cx)
                    })
                },
            )
        });

        (layout_id, DivFrameState { child_layout_ids })
    }

    #[cfg_attr(feature = "stacker", stacksafe::stacksafe)]
    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Hitbox> {
        let image_cache = self
            .image_cache
            .as_mut()
            .map(|provider| provider.provide(window, cx));

        let has_prepaint_listener = self.prepaint_listener.is_some();
        let mut children_bounds = Vec::with_capacity(if has_prepaint_listener {
            request_layout.child_layout_ids.len()
        } else {
            0
        });

        let mut child_min = point(Pixels::MAX, Pixels::MAX);
        let mut child_max = Point::default();
        self.interactivity
            .update_scroll_anchor(bounds.origin, window);
        self.interactivity.has_div_children = !request_layout.child_layout_ids.is_empty();
        let content_size = if !self.interactivity.has_div_children {
            if let Some(handle) = &self.interactivity.tracked_scroll_handle {
                handle.set_children(Vec::new());
            }
            // Scroll clamping adds the container's padding to the child extent.
            Default::default()
        } else if let Some(scroll_handle) = self.interactivity.tracked_scroll_handle.as_ref() {
            let mut children = Vec::with_capacity(request_layout.child_layout_ids.len());
            for child_layout_id in &request_layout.child_layout_ids {
                let child_bounds = window.layout_bounds(*child_layout_id);
                child_min = child_min.min(&child_bounds.origin);
                child_max = child_max.max(&child_bounds.bottom_right());
                children.push(child_bounds);

                if has_prepaint_listener {
                    children_bounds.push(child_bounds);
                }
            }
            scroll_handle.set_children(children);
            (child_max - child_min).into()
        } else {
            for child_layout_id in &request_layout.child_layout_ids {
                let child_bounds = window.layout_bounds(*child_layout_id);
                child_min = child_min.min(&child_bounds.origin);
                child_max = child_max.max(&child_bounds.bottom_right());

                if has_prepaint_listener {
                    children_bounds.push(child_bounds);
                }
            }
            (child_max - child_min).into()
        };

        let mut reveal_viewport = None;
        let hitbox = self.interactivity.prepaint(
            global_id,
            inspector_id,
            bounds,
            content_size,
            window,
            cx,
            |style, scroll_offset, hitbox, window, cx| {
                // skip children
                if style.display == Display::None {
                    return hitbox;
                }

                // Only react to focus discovered in these children, matching
                // the dispatch tree's last-match-wins behavior for shared handles.
                let reveal_generation = window.tab_reveal_mut().map(|reveal| reveal.generation());
                window.with_image_cache(image_cache, |window| {
                    window.with_element_offset(scroll_offset, |window| {
                        if let Some(order_fn) = &self.prepaint_order_fn {
                            let order = order_fn(window, cx);
                            for idx in order {
                                if let Some(child) = self.children.get_mut(idx) {
                                    child.prepaint(window, cx);
                                }
                            }
                        } else {
                            for child in &mut self.children {
                                child.prepaint(window, cx);
                            }
                        }
                    });

                    if let Some(listener) = self.prepaint_listener.as_ref() {
                        listener(children_bounds, window, cx);
                    }
                });

                if let Some(before) = reveal_generation
                    && let Some(reveal) = window.tab_reveal_mut()
                    && reveal.generation() != before
                {
                    if style.visibility == Visibility::Hidden {
                        reveal.clear_match();
                    } else if style.overflow.x == Overflow::Scroll
                        || style.overflow.y == Overflow::Scroll
                    {
                        let viewport = scroll_viewport(bounds, window.element_border());
                        reveal_viewport = Some((style.overflow, viewport));
                    }
                }
                hitbox
            },
        );

        if let Some((overflow, viewport)) = reveal_viewport
            && let Some(offset) = &self.interactivity.scroll_offset
            && let Some(reveal) = window.tab_reveal_mut()
        {
            reveal.scroll_into_view(viewport, overflow, offset, self.interactivity.scroll_max);
        }
        hitbox
    }

    #[cfg_attr(feature = "stacker", stacksafe::stacksafe)]
    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        hitbox: &mut Option<Hitbox>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let image_cache = self
            .image_cache
            .as_mut()
            .map(|provider| provider.provide(window, cx));

        window.with_image_cache(image_cache, |window| {
            self.interactivity.paint(
                global_id,
                inspector_id,
                bounds,
                hitbox.as_ref(),
                window,
                cx,
                |style, window, cx| {
                    // skip children
                    if style.display == Display::None {
                        return;
                    }

                    for child in &mut self.children {
                        child.paint(window, cx);
                    }
                },
            )
        });
    }
}

/// Padding scrolls with the content. The border stays fixed. Using the
/// inherited content mask here would also include clips from outer scrollers.
fn scroll_viewport(bounds: Bounds<Pixels>, border: Edges<Pixels>) -> Bounds<Pixels> {
    let origin = bounds.origin + point(border.left, border.top);
    let bottom_right = (bounds.bottom_right() - point(border.right, border.bottom)).max(&origin);
    Bounds::from_corners(origin, bottom_right)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AnyView, AppContext as _, Context, FocusHandle, IntoElement, Modifiers, Render,
        ScrollHandle, StatefulInteractiveElement as _, TestAppContext, canvas, px, size,
        util::FluentBuilder as _,
    };
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
    };

    struct TabRows {
        scroll: ScrollHandle,
        rows: Vec<FocusHandle>,
    }

    impl Render for TabRows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                div()
                    .id("rows")
                    .on_key_down(|event, window, cx| {
                        if event.keystroke.key == "tab" {
                            if event.keystroke.modifiers.shift {
                                window.focus_prev(cx);
                            } else {
                                window.focus_next(cx);
                            }
                        }
                    })
                    .size(px(200.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(self.rows.iter().enumerate().map(|(ix, handle)| {
                        div()
                            .id(("row", ix))
                            .role(accesskit::Role::Button)
                            .track_focus(handle)
                            .debug_selector(move || format!("row-{ix}"))
                            .w_full()
                            .h(px(40.))
                    })),
            )
        }
    }

    #[gpui::test]
    fn tab_reveals_rows_in_both_directions(cx: &mut TestAppContext) {
        let (view, mut cx) = cx.add_window_view(|_, cx| TabRows {
            scroll: ScrollHandle::new(),
            rows: (0..24).map(|_| cx.focus_handle().tab_stop(true)).collect(),
        });
        cx.simulate_accessibility_activation();
        cx.update(|window, cx| {
            let scroll = view.read(cx).scroll.clone();
            let rows = view.read(cx).rows.clone();
            window.draw(cx);
            let nodes = window.layout_node_count();
            for (ix, row) in rows.iter().enumerate() {
                window.focus_next(cx);
                window.draw(cx);
                // Retrying the same tree should reuse its layout nodes.
                assert_eq!(window.layout_node_count(), nodes);
                assert!(row.is_focused(window));
                assert_eq!(scroll.offset().y, -px(40.) * ix.saturating_sub(4) as f32);
            }
            assert_eq!(scroll.offset().y, px(-760.));
            let bounds = window.rendered_frame.debug_bounds["row-23"];
            assert_eq!(bounds.top(), px(160.));
            assert_eq!(bounds.bottom(), px(200.));
            let update = window.last_a11y_tree_update().unwrap();
            let (_, focused) = update
                .nodes
                .iter()
                .find(|(id, _)| *id == update.focus)
                .unwrap();
            assert_eq!(window.a11y.node_bounds[&update.focus], bounds);
            let scale = f64::from(window.scale_factor());
            assert_eq!(focused.bounds().unwrap().y0, 160. * scale);
            assert_eq!(focused.bounds().unwrap().y1, 200. * scale);

            window.focus_next(cx);
            window.draw(cx);
            assert!(rows[0].is_focused(window));
            assert_eq!(scroll.offset().y, px(0.));
            window.focus_prev(cx);
            window.draw(cx);
            assert!(rows[23].is_focused(window));
            assert_eq!(scroll.offset().y, px(-760.));
            window.focus_next(cx);
            window.draw(cx);
            assert_eq!(scroll.offset().y, px(0.));
        });
    }

    struct TabScene<F>(F);

    impl<F: Fn() -> Div + 'static> Render for TabScene<F> {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            (self.0)()
        }
    }

    #[gpui::test]
    fn tab_reveals_only_on_scrollable_axes(cx: &mut TestAppContext) {
        for (x, y) in [(true, false), (false, true), (true, true)] {
            let scroll = ScrollHandle::new();
            let (_, mut cx) = cx.add_window_view(|_, cx| {
                let scroll = scroll.clone();
                let target = cx.focus_handle().tab_stop(true);
                TabScene(move || {
                    let container = div().id("scroll").size(px(100.)).track_scroll(&scroll);
                    let container = match (x, y) {
                        (true, true) => container.overflow_scroll(),
                        (true, false) => container.overflow_x_scroll(),
                        (false, true) => container.overflow_y_scroll(),
                        _ => unreachable!(),
                    };
                    div().child(
                        container.child(
                            div().size(px(300.)).child(
                                div()
                                    .ml(px(160.))
                                    .mt(px(120.))
                                    .size(px(20.))
                                    .track_focus(&target),
                            ),
                        ),
                    )
                })
            });
            cx.update(|window, cx| {
                window.draw(cx);
                window.focus_next(cx);
                window.draw(cx);
                assert_eq!(scroll.offset().x, if x { px(-80.) } else { px(0.) });
                assert_eq!(scroll.offset().y, if y { px(-40.) } else { px(0.) });
            });
        }
    }

    #[gpui::test]
    fn tab_reveals_oversized_target_at_its_leading_edges(cx: &mut TestAppContext) {
        let scroll = ScrollHandle::new();
        let (_, mut cx) = cx.add_window_view(|_, cx| {
            let scroll = scroll.clone();
            let target = cx.focus_handle().tab_stop(true);
            TabScene(move || {
                div().child(
                    div()
                        .id("scroll")
                        .size(px(100.))
                        .overflow_scroll()
                        .track_scroll(&scroll)
                        .child(
                            div().size(px(300.)).child(
                                div()
                                    .ml(px(40.))
                                    .mt(px(60.))
                                    .size(px(200.))
                                    .track_focus(&target),
                            ),
                        ),
                )
            })
        });
        cx.update(|window, cx| {
            window.draw(cx);
            window.focus_next(cx);
            window.draw(cx);
            assert_eq!(scroll.offset(), point(px(-40.), px(-60.)));
            scroll.set_offset(point(px(-100.), px(-100.)));
            window.focus_next(cx);
            window.draw(cx);
            assert_eq!(scroll.offset(), point(px(-100.), px(-100.)));
        });
    }

    #[gpui::test]
    fn tab_reveals_innermost_first(cx: &mut TestAppContext) {
        for (top, horizontal) in [(px(0.), false), (px(120.), false), (px(120.), true)] {
            let outer = ScrollHandle::new();
            let inner = ScrollHandle::new();
            let (_, mut cx) = cx.add_window_view(|_, cx| {
                let outer = outer.clone();
                let inner = inner.clone();
                let target = cx.focus_handle().tab_stop(true);
                TabScene(move || {
                    let inner = div().id("inner").size(px(80.)).track_scroll(&inner);
                    let inner = if horizontal {
                        inner
                            .overflow_x_scroll()
                            .flex()
                            .child(div().flex_none().w(px(200.)))
                    } else {
                        inner.overflow_y_scroll().child(div().h(px(200.)))
                    };
                    div().child(
                        div()
                            .id("outer")
                            .size(px(100.))
                            .overflow_y_scroll()
                            .track_scroll(&outer)
                            .child(div().h(top))
                            .child(
                                inner.child(
                                    div()
                                        .flex_none()
                                        .size(px(20.))
                                        .track_focus(&target)
                                        .debug_selector(|| "target".into()),
                                ),
                            )
                            .child(div().h(px(200.))),
                    )
                })
            });
            cx.update(|window, cx| {
                window.draw(cx);
                window.focus_next(cx);
                window.draw(cx);
                let bounds = window.rendered_frame.debug_bounds["target"];
                if horizontal {
                    assert_eq!(inner.offset(), point(px(-140.), px(0.)));
                    assert_eq!(outer.offset().y, px(-40.));
                    assert_eq!(bounds.origin, point(px(60.), px(80.)));
                } else {
                    assert_eq!(inner.offset(), point(px(0.), px(-140.)));
                    assert_eq!(outer.offset().y, (px(20.) - top).min(px(0.)));
                    assert_eq!(bounds.top(), (top + px(60.)).min(px(80.)));
                }
            });
        }
    }

    #[gpui::test]
    fn tab_reveals_cached_target_without_scroll_handle(cx: &mut TestAppContext) {
        let target = cx.new(|cx| {
            let handle = cx.focus_handle().tab_stop(true);
            TabScene(move || {
                div()
                    .size(px(20.))
                    .track_focus(&handle)
                    .debug_selector(|| "target".into())
            })
        });
        let (_, mut cx) = cx.add_window_view(|_, _| {
            let target = AnyView::from(target);
            TabScene(move || {
                div().child(
                    div()
                        .id("scroll")
                        .size(px(100.))
                        .overflow_y_scroll()
                        .child(div().h(px(200.)))
                        .child(
                            target
                                .clone()
                                .cached(StyleRefinement::default().size(px(20.))),
                        ),
                )
            })
        });
        cx.update(|window, cx| {
            window.draw(cx);
            window.draw(cx);
            assert_eq!(window.rendered_frame.debug_bounds["target"].top(), px(200.));
            window.focus_next(cx);
            let mut frames = Vec::new();
            for _ in 0..2 {
                window.draw(cx);
                let bounds = window.rendered_frame.debug_bounds["target"];
                assert_eq!(bounds.top(), px(80.));
                let hitboxes = window.rendered_frame.records.hitboxes();
                assert_eq!(hitboxes.len(), 2);
                assert_eq!(hitboxes[1].bounds, bounds);
                assert_eq!(bounds.intersect(&hitboxes[1].content_mask.bounds), bounds);
                frames.push(window.rendered_frame.oracle_snapshot());
            }
            // Discarding the first pass leaves the same frame as drawing once.
            assert_eq!(frames[0], frames[1]);
        });
    }

    #[gpui::test]
    fn only_a_change_of_tab_stop_reveals_focus(cx: &mut TestAppContext) {
        let (view, mut cx) = cx.add_window_view(|_, cx| TabRows {
            scroll: ScrollHandle::new(),
            rows: (0..8).map(|_| cx.focus_handle().tab_stop(true)).collect(),
        });
        cx.update(|window, cx| {
            let scroll = view.read(cx).scroll.clone();
            let rows = view.read(cx).rows.clone();
            scroll.set_offset(point(px(0.), px(-10.)));
            window.draw(cx);
            window.focus(&rows[7], cx);
            window.draw(cx);
            assert_eq!(scroll.offset().y, px(-10.));

            window.focus_prev(cx);
            window.focus(&rows[5], cx);
            window.draw(cx);
            assert_eq!(scroll.offset().y, px(-10.));

            window.focus_next(cx);
            window.blur(cx);
            window.draw(cx);
            assert_eq!(scroll.offset().y, px(-10.));
        });

        // The first row is partially clipped. Clicking it should still focus it in place.
        cx.simulate_click(point(px(10.), px(10.)), Modifiers::default());
        cx.update(|window, cx| {
            window.draw(cx);
            assert!(view.read(cx).rows[0].is_focused(window));
            assert_eq!(view.read(cx).scroll.offset().y, px(-10.));
            window.focus_next(cx);
            window.draw(cx);
            assert_eq!(view.read(cx).scroll.offset().y, px(-10.));
        });
        cx.simulate_keystrokes("shift-tab shift-tab");
        cx.update(|window, cx| {
            window.draw(cx);
            assert!(view.read(cx).rows[7].is_focused(window));
            assert_eq!(view.read(cx).scroll.offset().y, px(-120.));
        });
        cx.simulate_keystrokes("tab");
        cx.update(|window, cx| {
            window.draw(cx);
            assert!(view.read(cx).rows[0].is_focused(window));
            assert_eq!(view.read(cx).scroll.offset().y, px(0.));
        });
    }

    #[gpui::test]
    fn tab_reveal_expires_when_target_is_missing(cx: &mut TestAppContext) {
        let hidden = Rc::new(Cell::new(false));
        let scroll = ScrollHandle::new();
        let (_, mut cx) = cx.add_window_view(|_, cx| {
            let scroll = scroll.clone();
            let hidden = hidden.clone();
            let target = cx.focus_handle().tab_stop(true);
            TabScene(move || {
                div().child(
                    div()
                        .id("scroll")
                        .size(px(100.))
                        .overflow_y_scroll()
                        .track_scroll(&scroll)
                        .child(div().h(px(200.)))
                        .child(
                            div()
                                .when(hidden.get(), |el| el.hidden())
                                .child(div().size(px(20.)).track_focus(&target)),
                        ),
                )
            })
        });
        cx.update(|window, cx| {
            window.draw(cx);
            window.focus_next(cx);
            hidden.set(true);
            window.draw(cx);
            hidden.set(false);
            window.draw(cx);
            assert_eq!(scroll.offset().y, px(0.));
        });
    }

    #[gpui::test]
    fn tab_reveals_to_the_inside_of_the_border(cx: &mut TestAppContext) {
        let scroll = ScrollHandle::new();
        let empty = ScrollHandle::new();
        let icon = ScrollHandle::new();
        let (_, mut cx) = cx.add_window_view(|_, cx| {
            let scroll = scroll.clone();
            let empty = empty.clone();
            let icon = icon.clone();
            let target = cx.focus_handle().tab_stop(true);
            TabScene(move || {
                div()
                    .child(
                        div()
                            .id("scroll")
                            .size(px(100.))
                            .border_2()
                            .border_color(crate::black())
                            .pt(px(10.))
                            .overflow_y_scroll()
                            .track_scroll(&scroll)
                            .child(div().h(px(100.)))
                            .child(
                                div()
                                    .size(px(20.))
                                    .track_focus(&target)
                                    .debug_selector(|| "target".into()),
                            ),
                    )
                    .child(
                        div()
                            .id("empty")
                            .size(px(100.))
                            .border_2()
                            .overflow_y_scroll()
                            .track_scroll(&empty),
                    )
                    .child(
                        crate::svg()
                            .id("icon")
                            .size(px(100.))
                            .border_2()
                            .overflow_y_scroll()
                            .track_scroll(&icon),
                    )
            })
        });
        cx.update(|window, cx| {
            window.draw(cx);
            assert_eq!(empty.max_offset(), Point::default());
            assert_eq!(icon.max_offset(), Point::default());
            window.focus_next(cx);
            window.draw(cx);
            assert_eq!(
                window.rendered_frame.debug_bounds["target"].bottom(),
                px(98.)
            );
            assert_eq!(scroll.offset().y, px(-34.));
        });
    }

    #[gpui::test]
    fn tab_reveal_discards_unconsumed_autoscroll(cx: &mut TestAppContext) {
        let (_, mut cx) = cx.add_window_view(|_, cx| {
            let target = cx.focus_handle().tab_stop(true);
            TabScene(move || {
                div().child(
                    div()
                        .on_children_prepainted(|bounds, window, _| {
                            assert!(window.take_autoscroll().is_none());
                            window.request_autoscroll(bounds[1]);
                        })
                        .id("scroll")
                        .size(px(100.))
                        .overflow_y_scroll()
                        .child(div().h(px(200.)))
                        .child(div().size(px(20.)).track_focus(&target)),
                )
            })
        });
        cx.update(|window, cx| {
            window.draw(cx);
            window.focus_next(cx);
            window.draw(cx);
        });
    }

    #[gpui::test]
    fn tab_reveal_preserves_list_autoscroll(cx: &mut TestAppContext) {
        let state = crate::ListState::new(10, crate::ListAlignment::Top, px(0.));
        let scroll = ScrollHandle::new();
        let (_, mut cx) = cx.add_window_view(|_, cx| {
            let target = cx.focus_handle().tab_stop(true);
            let state = state.clone();
            let scroll = scroll.clone();
            TabScene(move || {
                let target = target.clone();
                div().child(
                    div()
                        .id("scroll")
                        .size(px(100.))
                        .overflow_y_scroll()
                        .track_scroll(&scroll)
                        .child(div().h(px(120.)))
                        .child(
                            crate::list(state.clone(), move |ix, _, _| {
                                let row = div()
                                    .id(("row", ix))
                                    .overflow_y_scroll()
                                    .h(px(40.))
                                    .w_full();
                                if ix != 2 {
                                    return row.into_any();
                                }
                                row.track_focus(&target)
                                    .child(
                                        canvas(
                                            |bounds, window, _| {
                                                window.request_autoscroll(bounds);
                                            },
                                            |_, _, _, _| {},
                                        )
                                        .size_full(),
                                    )
                                    .into_any()
                            })
                            .size(px(100.)),
                        ),
                )
            })
        });
        cx.update(|window, cx| {
            state.scroll_to(crate::ListOffset {
                item_ix: 2,
                offset_in_item: px(0.),
            });
            window.draw(cx);
            state.scroll_to(crate::ListOffset {
                item_ix: 2,
                offset_in_item: px(10.),
            });
            window.focus_next(cx);
            window.draw(cx);
            // The list first exposes the full row. The div then reveals its final position.
            assert_eq!(state.logical_scroll_top().offset_in_item, px(0.));
            assert_eq!(scroll.offset().y, px(-60.));
        });
    }

    #[gpui::test]
    fn tab_reveal_paints_deferred_target_once_and_keeps_one_shot_callbacks(
        cx: &mut TestAppContext,
    ) {
        let painted_positions = Rc::new(RefCell::new(Vec::new()));
        let one_shot_runs = Rc::new(Cell::new(0usize));
        let sibling = ScrollHandle::new();
        let (_, mut cx) = cx.add_window_view(|_, cx| {
            let painted_positions = painted_positions.clone();
            let one_shot_runs = one_shot_runs.clone();
            let sibling = sibling.clone();
            let target = cx.focus_handle().tab_stop(true);
            struct DeferredView {
                painted_positions: Rc<RefCell<Vec<Pixels>>>,
                one_shot_runs: Rc<Cell<usize>>,
                sibling: ScrollHandle,
                target: FocusHandle,
            }
            impl Render for DeferredView {
                fn render(
                    &mut self,
                    window: &mut Window,
                    cx: &mut Context<Self>,
                ) -> impl IntoElement {
                    if self.target.is_focused(window) {
                        let one_shot_runs = self.one_shot_runs.clone();
                        let _ = window.use_keyed_state("once", cx, move |window, _| {
                            window.on_next_frame(move |_, _| {
                                one_shot_runs.set(one_shot_runs.get() + 1);
                            });
                        });
                    }
                    let painted_positions = self.painted_positions.clone();
                    let scroller = div()
                        .id("scroll")
                        .size(px(100.))
                        .overflow_y_scroll()
                        .child(div().h(px(200.)))
                        .child(
                            div().size(px(20.)).track_focus(&self.target).child(
                                canvas(
                                    |bounds, _, _| bounds.top(),
                                    move |_, top, _, _| {
                                        painted_positions.borrow_mut().push(top);
                                    },
                                )
                                .size_full(),
                            ),
                        );
                    div().child(crate::deferred(
                        div()
                            .with_dynamic_prepaint_order(|_, _| smallvec::smallvec![1, 0])
                            .child(
                                div()
                                    .id("sibling")
                                    .size(px(100.))
                                    .overflow_y_scroll()
                                    .track_scroll(&self.sibling)
                                    .child(div().h(px(300.))),
                            )
                            .child(scroller),
                    ))
                }
            }
            DeferredView {
                painted_positions,
                one_shot_runs,
                sibling,
                target,
            }
        });
        cx.update(|window, cx| {
            window.draw(cx);
            painted_positions.borrow_mut().clear();
            window.focus_next(cx);
            window.draw(cx);
            window.run_next_frame_callbacks(cx);
            assert_eq!(*painted_positions.borrow(), [px(180.)]);
            assert_eq!(one_shot_runs.get(), 1);
            assert_eq!(sibling.offset().y, px(0.));

            // Discarding the first pass leaves the same frame as drawing once.
            let revealed = window.rendered_frame.oracle_snapshot();
            window.refresh();
            window.draw(cx);
            assert_eq!(revealed, window.rendered_frame.oracle_snapshot());
        });
    }

    #[gpui::test]
    fn tab_reveal_drops_cached_sibling_omitted_on_retry(cx: &mut TestAppContext) {
        let cached_sibling = cx.new(|_| {
            TabScene(|| {
                div().children((0..4usize).map(|ix| {
                    div()
                        .id(("cached-child", ix))
                        .size(px(5.))
                        .on_mouse_down(crate::MouseButton::Left, |_, _, _| {})
                }))
            })
        });
        let scroll = ScrollHandle::new();
        let sibling_id = cached_sibling.entity_id();
        let (root, mut cx) = cx.add_window_view(|_, cx| {
            let target = cx.focus_handle().tab_stop(true);
            struct ConditionalView {
                scroll: ScrollHandle,
                target: FocusHandle,
                cached_sibling: AnyView,
            }
            impl Render for ConditionalView {
                fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                    div()
                        .when(self.scroll.offset().y == px(0.), |el| {
                            el.child(
                                self.cached_sibling
                                    .clone()
                                    .cached(StyleRefinement::default().size(px(20.))),
                            )
                        })
                        .child(
                            div()
                                .id("scroll")
                                .size(px(100.))
                                .overflow_y_scroll()
                                .track_scroll(&self.scroll)
                                .child(div().h(px(200.)))
                                .child(div().size(px(20.)).track_focus(&self.target)),
                        )
                }
            }
            ConditionalView {
                scroll: scroll.clone(),
                target,
                cached_sibling: AnyView::from(cached_sibling),
            }
        });
        cx.update(|window, cx| {
            window.draw(cx);
            // Tab scrolls the container so the cached sibling is prepainted in pass 1
            // and omitted in pass 2.
            window.focus_next(cx);
            window.draw(cx);
            assert_eq!(scroll.offset().y, px(-120.));

            // A read in the discarded pass must not subscribe the window.
            cx.notify(sibling_id);
            assert!(!window.invalidator.is_dirty());

            // Restoring the offset brings the cached sibling back; its discarded
            // pass-1 cache entry must not survive to be reused out of bounds.
            scroll.set_offset(Point::default());
            cx.notify(root.entity_id());
            window.draw(cx);
        });
    }

    #[gpui::test]
    fn tab_reveal_shared_focus_handle_matches_last_scroller(cx: &mut TestAppContext) {
        let first = ScrollHandle::new();
        let second = ScrollHandle::new();
        let (_, mut cx) = cx.add_window_view(|_, cx| {
            let first = first.clone();
            let second = second.clone();
            let shared = cx.focus_handle().tab_stop(true);
            TabScene(move || {
                div()
                    .child(
                        div()
                            .id("first")
                            .size(px(100.))
                            .overflow_y_scroll()
                            .track_scroll(&first)
                            .child(div().h(px(200.)))
                            .child(div().size(px(20.)).track_focus(&shared)),
                    )
                    .child(
                        div()
                            .id("second")
                            .size(px(100.))
                            .overflow_y_scroll()
                            .track_scroll(&second)
                            .child(div().h(px(200.)))
                            .child(div().size(px(20.)).track_focus(&shared)),
                    )
            })
        });
        cx.update(|window, cx| {
            window.draw(cx);
            window.focus_next(cx);
            window.draw(cx);
            assert_eq!(first.offset().y, px(0.));
            assert_eq!(second.offset().y, px(-120.));
        });
    }

    #[gpui::test]
    fn tab_reveal_preserves_prior_match_when_list_rolls_back(cx: &mut TestAppContext) {
        let first = ScrollHandle::new();
        let state = crate::ListState::new(10, crate::ListAlignment::Top, px(0.));
        let (_, mut cx) = cx.add_window_view(|_, cx| {
            let first = first.clone();
            let state = state.clone();
            let shared = cx.focus_handle().tab_stop(true);
            TabScene(move || {
                let shared_in_list = shared.clone();
                div()
                    .child(
                        div()
                            .id("first")
                            .size(px(100.))
                            .overflow_y_scroll()
                            .track_scroll(&first)
                            .child(div().h(px(200.)))
                            .child(div().size(px(20.)).track_focus(&shared)),
                    )
                    .child(
                        crate::list(state.clone(), move |ix, _, _| {
                            let row = div().id(("row", ix)).h(px(40.)).w_full();
                            if ix == 2 {
                                // Request autoscroll above the viewport so the list
                                // rolls back and scrolls up to item 0, omitting item 2
                                // on the retry.
                                return row
                                    .track_focus(&shared_in_list)
                                    .child(
                                        canvas(
                                            |bounds, window, _| {
                                                let above = Bounds::new(
                                                    bounds.origin - point(px(0.), px(90.)),
                                                    size(px(10.), px(10.)),
                                                );
                                                window.request_autoscroll(above);
                                            },
                                            |_, _, _, _| {},
                                        )
                                        .size_full(),
                                    )
                                    .into_any();
                            }
                            row.into_any()
                        })
                        .size(px(60.)),
                    )
            })
        });
        cx.update(|window, cx| {
            state.scroll_to(crate::ListOffset {
                item_ix: 2,
                offset_in_item: px(0.),
            });
            window.draw(cx);
            state.scroll_to(crate::ListOffset {
                item_ix: 2,
                offset_in_item: px(10.),
            });
            window.focus_next(cx);
            window.draw(cx);
            assert_eq!(first.offset().y, px(-120.));
        });
    }

    #[gpui::test]
    fn uniform_list_fractional_border_reaches_end(cx: &mut TestAppContext) {
        let handle = crate::UniformListScrollHandle::new();
        let (_, mut cx) = cx.add_window_view(|_, _| {
            let handle = handle.clone();
            TabScene(move || {
                div().child(
                    crate::uniform_list("list", 2500, |range, _, _| {
                        range.map(|ix| div().id(ix).h(px(20.)).w_full()).collect()
                    })
                    .size(px(100.))
                    .border(px(0.5))
                    .py(px(0.75))
                    .track_scroll(&handle),
                )
            })
        });
        for scale_factor in [1.0, 1.25, 1.5, 2.0] {
            cx.simulate_scale_factor_change(scale_factor);
            cx.update(|window, cx| {
                handle.0.borrow().base_handle.set_offset(Point::default());
                window.draw(cx);
                handle.scroll_to_bottom();
                window.draw(cx);
                assert_eq!(
                    handle.is_scrolled_to_end(),
                    Some(true),
                    "scale_factor={scale_factor}"
                );
                assert_eq!(handle.0.borrow().base_handle.max_offset().x, px(0.));

                // Starting just shy of the rounded maximum (where the last row
                // already appears within the unrounded viewport) must still reach
                // the authoritative end.
                let max_y = handle.0.borrow().base_handle.max_offset().y;
                handle
                    .0
                    .borrow()
                    .base_handle
                    .set_offset(point(px(0.), -(max_y - px(0.005))));
                handle.scroll_to_bottom();
                window.draw(cx);
                assert_eq!(
                    handle.is_scrolled_to_end(),
                    Some(true),
                    "near-end scale_factor={scale_factor}"
                );
            });
        }
    }

    struct ScrollContainer {
        scroll_handle: Option<ScrollHandle>,
        reported: Rc<RefCell<Vec<Bounds<Pixels>>>>,
    }

    impl Render for ScrollContainer {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let reported = self.reported.clone();
            let container = div()
                .on_children_prepainted(move |bounds, _, _| *reported.borrow_mut() = bounds)
                .id("container")
                .w(px(100.))
                .h(px(30.))
                .overflow_y_scroll()
                .children((0..3).map(|_| div().w(px(10.)).h(px(20.))));
            match &self.scroll_handle {
                Some(scroll_handle) => container.track_scroll(scroll_handle),
                None => container,
            }
        }
    }

    #[crate::test]
    fn children_prepainted_reports_children_of_a_tracked_scroll_container(cx: &mut TestAppContext) {
        let expected = [px(0.), px(20.), px(40.)]
            .map(|top| Bounds::new(point(px(0.), top), size(px(10.), px(20.))));

        for scroll_handle in [None, Some(ScrollHandle::new())] {
            let reported = Rc::new(RefCell::new(Vec::new()));
            cx.add_window_view(|_, _| ScrollContainer {
                scroll_handle: scroll_handle.clone(),
                reported: reported.clone(),
            });
            assert_eq!(
                *reported.borrow(),
                expected,
                "tracked: {}",
                scroll_handle.is_some()
            );
            if let Some(scroll_handle) = scroll_handle {
                assert_eq!(scroll_handle.bounds_for_item(2), Some(expected[2]));
            }
        }
    }

    #[gpui::test]
    fn tab_reveal_updates_on_children_prepainted_and_scroll_handle_bounds(cx: &mut TestAppContext) {
        let expected_at = |offset_y: Pixels| {
            [px(100.), px(120.), px(140.)]
                .map(|top| Bounds::new(point(px(0.), top + offset_y), size(px(80.), px(20.))))
        };

        for inner_handle in [None, Some(ScrollHandle::new())] {
            let outer_handle = ScrollHandle::new();
            let reported = Rc::new(RefCell::new(Vec::new()));
            let prepaint_calls = Rc::new(Cell::new(0));
            let (_, mut cx) = cx.add_window_view(|_, cx| {
                let outer_handle = outer_handle.clone();
                let inner_handle = inner_handle.clone();
                let reported = reported.clone();
                let prepaint_calls = prepaint_calls.clone();
                let top = cx.focus_handle().tab_stop(true);
                let rows: Vec<_> = (0..3).map(|_| cx.focus_handle().tab_stop(true)).collect();
                TabScene(move || {
                    let reported = reported.clone();
                    let prepaint_calls = prepaint_calls.clone();
                    let inner = div()
                        .on_children_prepainted(move |bounds, _, _| {
                            prepaint_calls.set(prepaint_calls.get() + 1);
                            *reported.borrow_mut() = bounds;
                        })
                        .id("inner")
                        .w(px(100.))
                        .h(px(40.))
                        .overflow_y_scroll()
                        .children(rows.iter().enumerate().map(|(ix, handle)| {
                            div()
                                .id(("row", ix))
                                .track_focus(handle)
                                .debug_selector(move || format!("row-{ix}"))
                                .w(px(80.))
                                .h(px(20.))
                        }));
                    let inner = match &inner_handle {
                        Some(handle) => inner.track_scroll(handle),
                        None => inner,
                    };
                    div().child(
                        div()
                            .id("outer")
                            .size(px(120.))
                            .overflow_y_scroll()
                            .track_scroll(&outer_handle)
                            .child(div().id("top").track_focus(&top).w(px(80.)).h(px(20.)))
                            .child(div().h(px(80.)))
                            .child(inner),
                    )
                })
            });

            cx.update(|window, cx| {
                prepaint_calls.set(0);
                window.draw(cx);
                let initial = expected_at(px(0.));
                assert_eq!(prepaint_calls.get(), 1);
                assert_eq!(*reported.borrow(), initial);
                if let Some(handle) = &inner_handle {
                    assert_eq!(
                        handle.bounds(),
                        Bounds::new(point(px(0.), px(100.)), size(px(100.), px(40.)))
                    );
                    for (ix, bounds) in initial.iter().enumerate() {
                        assert_eq!(handle.bounds_for_item(ix), Some(*bounds));
                    }
                }

                // Shift+Tab wraps to the last row inside `inner`, scrolling both
                // `inner` and `outer` and retrying prepaint with updated bounds.
                window.focus_prev(cx);
                window.draw(cx);
                let shifted = expected_at(px(-20.));
                assert_eq!(prepaint_calls.get(), 3);
                assert_eq!(outer_handle.offset().y, px(-20.));
                assert_eq!(*reported.borrow(), shifted);
                assert_eq!(
                    window.rendered_frame.debug_bounds["row-2"],
                    Bounds::new(point(px(0.), px(100.)), size(px(80.), px(20.)))
                );
                if let Some(handle) = &inner_handle {
                    assert_eq!(handle.offset().y, px(-20.));
                    assert_eq!(
                        handle.bounds(),
                        Bounds::new(point(px(0.), px(80.)), size(px(100.), px(40.)))
                    );
                    for (ix, bounds) in shifted.iter().enumerate() {
                        assert_eq!(handle.bounds_for_item(ix), Some(*bounds));
                    }
                }

                // Tab wraps to `top`, scrolling `outer` back and shifting `inner`'s
                // reported child bounds and scroll-handle bounds back on retry.
                window.focus_next(cx);
                window.draw(cx);
                assert_eq!(prepaint_calls.get(), 5);
                assert_eq!(outer_handle.offset().y, px(0.));
                assert_eq!(*reported.borrow(), initial);
                if let Some(handle) = &inner_handle {
                    assert_eq!(handle.offset().y, px(-20.));
                    assert_eq!(
                        handle.bounds(),
                        Bounds::new(point(px(0.), px(100.)), size(px(100.), px(40.)))
                    );
                    for (ix, bounds) in initial.iter().enumerate() {
                        assert_eq!(handle.bounds_for_item(ix), Some(*bounds));
                    }
                }

                // Tab moves to `row-0`, scrolling `inner` back to the top on retry.
                window.focus_next(cx);
                window.draw(cx);
                assert_eq!(prepaint_calls.get(), 7);
                assert_eq!(outer_handle.offset().y, px(0.));
                assert_eq!(*reported.borrow(), initial);
                assert_eq!(
                    window.rendered_frame.debug_bounds["row-0"],
                    Bounds::new(point(px(0.), px(100.)), size(px(80.), px(20.)))
                );
                if let Some(handle) = &inner_handle {
                    assert_eq!(handle.offset().y, px(0.));
                    assert_eq!(
                        handle.bounds(),
                        Bounds::new(point(px(0.), px(100.)), size(px(100.), px(40.)))
                    );
                    for (ix, bounds) in initial.iter().enumerate() {
                        assert_eq!(handle.bounds_for_item(ix), Some(*bounds));
                    }
                }
            });
        }
    }
}
