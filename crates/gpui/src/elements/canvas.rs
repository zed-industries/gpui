use refineable::Refineable as _;

use crate::{
    App, Bounds, Display, Element, ElementId, GlobalElementId, InspectorElementId, Pixels, Style,
    StyleRefinement, Styled, Visibility, Window,
    element::{ElementBox, element_box},
};

/// Construct a canvas element with the given paint callback.
/// Useful for adding short term custom drawing to a view.
pub fn canvas<T>(
    prepaint: impl 'static + FnOnce(Bounds<Pixels>, &mut Window, &mut App) -> T,
    paint: impl 'static + FnOnce(Bounds<Pixels>, T, &mut Window, &mut App),
) -> Canvas<T> {
    Canvas {
        callbacks: element_box!((Some(prepaint), Some(paint)), dyn CanvasCallbacks<T>),
        style: StyleRefinement::default(),
    }
}

/// A canvas element, meant for accessing the low level paint API without defining a whole
/// custom element
pub struct Canvas<T> {
    callbacks: ElementBox<dyn CanvasCallbacks<T>>,
    style: StyleRefinement,
}

trait CanvasCallbacks<T> {
    fn prepaint(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) -> T;
    fn paint(&mut self, bounds: Bounds<Pixels>, state: T, window: &mut Window, cx: &mut App);
}

impl<T, P, F> CanvasCallbacks<T> for (Option<P>, Option<F>)
where
    P: FnOnce(Bounds<Pixels>, &mut Window, &mut App) -> T,
    F: FnOnce(Bounds<Pixels>, T, &mut Window, &mut App),
{
    fn prepaint(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) -> T {
        self.0.take().unwrap()(bounds, window, cx)
    }

    fn paint(&mut self, bounds: Bounds<Pixels>, state: T, window: &mut Window, cx: &mut App) {
        self.1.take().unwrap()(bounds, state, window, cx)
    }
}

impl<T: 'static> Element for Canvas<T> {
    type RequestLayoutState = Style;
    type PrepaintState = Option<T>;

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
    ) -> (crate::LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.refine(&self.style);
        let layout_id = window.request_layout(style.clone(), [], cx);
        (layout_id, style)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Style,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<T> {
        let style = request_layout;
        if style.display == Display::None {
            return None;
        }
        window.with_text_style(style.text_style().cloned(), |window| {
            window.with_content_mask(style.overflow_mask(bounds, window.rem_size()), |window| {
                window.with_element_opacity(style.opacity, |window| {
                    Some(self.callbacks.prepaint(bounds, window, cx))
                })
            })
        })
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        style: &mut Style,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if style.visibility == Visibility::Hidden || style.display == Display::None {
            return;
        }
        let Some(prepaint) = prepaint.take() else {
            return;
        };
        window.with_element_opacity(style.opacity, |window| {
            style.paint(bounds, window, cx, |window, cx| {
                window.with_text_style(style.text_style().cloned(), |window| {
                    window.with_content_mask(
                        style.overflow_mask(bounds, window.rem_size()),
                        |window| {
                            self.callbacks.paint(bounds, prepaint, window, cx);
                        },
                    );
                });
            });
        });
    }
}

impl<T> Styled for Canvas<T> {
    fn style(&mut self) -> &mut crate::StyleRefinement {
        &mut self.style
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TestAppContext, point, px, size};
    use std::{cell::Cell, rc::Rc};

    #[gpui::test]
    fn test_canvas_hidden_skips_prepaint_and_paint(cx: &mut TestAppContext) {
        let prepaint_called = Rc::new(Cell::new(false));
        let paint_called = Rc::new(Cell::new(false));

        let prepaint_flag = prepaint_called.clone();
        let paint_flag = paint_called.clone();

        let mut cx = cx.add_empty_window();
        cx.draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
            canvas(
                move |_, _, _| {
                    prepaint_flag.set(true);
                },
                move |_, _, _, _| {
                    paint_flag.set(true);
                },
            )
            .size_full()
            .hidden()
        });

        assert!(
            !prepaint_called.get(),
            "prepaint callback should not be called when .hidden() is set"
        );
        assert!(
            !paint_called.get(),
            "paint callback should not be called when .hidden() is set"
        );
    }

    #[gpui::test]
    fn test_canvas_invisible_skips_paint(cx: &mut TestAppContext) {
        let paint_called = Rc::new(Cell::new(false));
        let paint_flag = paint_called.clone();

        let mut cx = cx.add_empty_window();
        cx.draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
            canvas(
                |_, _, _| {},
                move |_, _, _, _| {
                    paint_flag.set(true);
                },
            )
            .size_full()
            .invisible()
        });

        assert!(
            !paint_called.get(),
            "paint callback should not be called when .invisible() is set"
        );
    }

    #[gpui::test]
    fn test_canvas_opacity_applied_during_paint(cx: &mut TestAppContext) {
        let observed_opacity = Rc::new(Cell::new(1.0f32));
        let opacity_ref = observed_opacity.clone();

        let mut cx = cx.add_empty_window();
        cx.draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
            canvas(
                |_, _, _| {},
                move |_, _, window, _| {
                    opacity_ref.set(window.element_opacity());
                },
            )
            .size_full()
            .opacity(0.5)
        });

        assert_eq!(
            observed_opacity.get(),
            0.5,
            "element opacity should be 0.5 during paint when .opacity(0.5) is set"
        );
    }

    #[gpui::test]
    fn test_canvas_opacity_applied_during_prepaint(cx: &mut TestAppContext) {
        let observed_opacity = Rc::new(Cell::new(1.0f32));
        let opacity_ref = observed_opacity.clone();

        let mut cx = cx.add_empty_window();
        cx.draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
            canvas(
                move |_, window, _| {
                    opacity_ref.set(window.element_opacity());
                },
                |_, _, _, _| {},
            )
            .size_full()
            .opacity(0.5)
        });

        assert_eq!(
            observed_opacity.get(),
            0.5,
            "element opacity should be 0.5 during prepaint when .opacity(0.5) is set"
        );
    }

    #[gpui::test]
    fn test_canvas_overflow_hidden_applies_content_mask(cx: &mut TestAppContext) {
        let observed_mask_bounds = Rc::new(Cell::new(None));
        let mask_ref = observed_mask_bounds.clone();

        let mut cx = cx.add_empty_window();
        cx.draw(point(px(10.), px(20.)), size(px(100.), px(100.)), |_, _| {
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let mask = window.content_mask();
                    mask_ref.set(Some((mask.bounds, bounds)));
                },
            )
            .size_full()
            .overflow_hidden()
        });

        let (mask_bounds, element_bounds) = observed_mask_bounds
            .get()
            .expect("paint callback should have been called");
        assert_eq!(
            mask_bounds, element_bounds,
            "content mask should match element bounds when .overflow_hidden() is set"
        );
    }

    #[gpui::test]
    fn test_canvas_text_style_propagated_to_prepaint(cx: &mut TestAppContext) {
        let observed_font_size = Rc::new(Cell::new(None));
        let font_size_ref = observed_font_size.clone();

        let mut cx = cx.add_empty_window();
        cx.draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
            canvas(
                move |_, window, _| {
                    let text_style = window.text_style();
                    font_size_ref.set(Some(text_style.font_size));
                },
                |_, _, _, _| {},
            )
            .size_full()
            .text_size(px(24.))
        });

        let font_size = observed_font_size
            .get()
            .expect("prepaint callback should have been called");
        assert_eq!(
            font_size,
            px(24.).into(),
            "text style font size should be propagated to prepaint"
        );
    }

    #[gpui::test]
    fn test_canvas_text_style_propagated_to_paint(cx: &mut TestAppContext) {
        let observed_font_size = Rc::new(Cell::new(None));
        let font_size_ref = observed_font_size.clone();

        let mut cx = cx.add_empty_window();
        cx.draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
            canvas(
                |_, _, _| {},
                move |_, _, window, _| {
                    let text_style = window.text_style();
                    font_size_ref.set(Some(text_style.font_size));
                },
            )
            .size_full()
            .text_size(px(24.))
        });

        let font_size = observed_font_size
            .get()
            .expect("paint callback should have been called");
        assert_eq!(
            font_size,
            px(24.).into(),
            "text style font size should be propagated to paint"
        );
    }

    #[gpui::test]
    fn test_canvas_visible_runs_callbacks_normally(cx: &mut TestAppContext) {
        let prepaint_called = Rc::new(Cell::new(false));
        let paint_called = Rc::new(Cell::new(false));

        let prepaint_flag = prepaint_called.clone();
        let paint_flag = paint_called.clone();

        let mut cx = cx.add_empty_window();
        cx.draw(point(px(0.), px(0.)), size(px(100.), px(100.)), |_, _| {
            canvas(
                move |_, _, _| {
                    prepaint_flag.set(true);
                },
                move |_, _, _, _| {
                    paint_flag.set(true);
                },
            )
            .size_full()
        });

        assert!(
            prepaint_called.get(),
            "prepaint callback should be called for a visible canvas"
        );
        assert!(
            paint_called.get(),
            "paint callback should be called for a visible canvas"
        );
    }
}
