use gpui::{Bounds, NativeViewHitbox, NativeViewId, PaintNativeView, Rgba, ScaledPixels, point};
use smallvec::SmallVec;
use std::cell::RefCell;
use std::fmt::Write as _;
use std::rc::{Rc, Weak};
use wasm_bindgen::JsCast;
use web_sys::{Document, HtmlCanvasElement, HtmlElement};

pub(crate) struct NativeViews {
    pub(crate) container: HtmlElement,
    pub(crate) pointer_layer: HtmlElement,
    state: RefCell<NativeViewsState>,
}

struct NativeViewsState {
    hitboxes: Vec<NativeViewHitbox>,
    resized: bool,
    path: String,
    css_scale: (f32, f32),
    views: Vec<AttachedView>,
}

struct AttachedView {
    attachment: Weak<Attachment>,
    placement: Option<Placement>,
}

struct Attachment {
    id: NativeViewId,
    host: HtmlElement,
    element: HtmlElement,
}

#[derive(Copy, Clone, PartialEq)]
struct Placement {
    bounds: Bounds<ScaledPixels>,
    clip: Bounds<ScaledPixels>,
    css_scale: (f32, f32),
    order: usize,
    background: Rgba,
}

impl NativeViews {
    pub(super) fn new(document: &Document, canvas: &HtmlCanvasElement) -> anyhow::Result<Self> {
        // A shared containing block keeps canvas and views aligned through safe
        // area changes and lets the browser fullscreen both layers together.
        let container = div(document)?;
        container
            .style()
            .set_css_text("position:relative;isolation:isolate;width:100%;height:100%");
        canvas
            .style()
            .set_property("position", "relative")
            .map_err(dom_error)?;
        canvas
            .replace_with_with_node_1(&container)
            .map_err(dom_error)?;
        container.append_child(canvas).map_err(dom_error)?;
        // Clip a transparent hit target, never the canvas: a translucent
        // GPUI overlay must remain visible even where clicks pass through.
        let pointer_layer = div(document)?;
        pointer_layer.style().set_css_text("display:none;position:absolute;inset:0;touch-action:none;user-select:none;-webkit-user-select:none");
        container.append_child(&pointer_layer).map_err(dom_error)?;
        Ok(Self {
            container,
            pointer_layer,
            state: RefCell::new(NativeViewsState {
                hitboxes: Vec::new(),
                resized: false,
                path: String::new(),
                css_scale: (1., 1.),
                views: Vec::new(),
            }),
        })
    }

    pub(super) fn attach(
        &self,
        id: NativeViewId,
        element: HtmlElement,
    ) -> anyhow::Result<Box<dyn std::any::Any>> {
        let document = self
            .container
            .owner_document()
            .ok_or_else(|| anyhow::anyhow!("window has no document"))?;
        let host = div(&document)?;
        host.style().set_css_text("display:none");
        host.append_child(&element).map_err(dom_error)?;
        self.container
            .insert_before(&host, self.container.last_child().as_ref())
            .map_err(dom_error)?;
        let view = Rc::new(Attachment { id, host, element });
        self.state.borrow_mut().views.push(AttachedView {
            attachment: Rc::downgrade(&view),
            placement: None,
        });
        Ok(Box::new(view))
    }

    // Device pixel ratio alone does not account for rounding, browser
    // emulation, or a backing texture clamped to the device's maximum size.
    pub(super) fn set_canvas_scale(&self, x: f32, y: f32) {
        let mut state = self.state.borrow_mut();
        state.css_scale = (x, y);
        // The outer contour also depends on canvas size, even at the same scale.
        state.resized = true;
    }

    pub(crate) fn focused(&self) -> Option<NativeViewId> {
        let active = self.container.owner_document()?.active_element()?;
        self.state
            .borrow()
            .views
            .iter()
            .filter_map(|view| view.attachment.upgrade())
            .find(|view| view.host.contains(Some(&active)))
            .map(|view| view.id)
    }

    pub(super) fn focus(&self, id: NativeViewId) {
        let view = self
            .state
            .borrow()
            .views
            .iter()
            .filter_map(|view| view.attachment.upgrade())
            .find(|view| view.id == id);
        if let Some(view) = view
            && self.focused() != Some(id)
        {
            let options = web_sys::FocusOptions::new();
            options.set_prevent_scroll(true);
            let _ = view.element.focus_with_options(&options);
        }
    }

    pub(super) fn place(&self, visible: &[PaintNativeView]) {
        let mut changes = SmallVec::<[_; 2]>::new();
        let mut state = self.state.borrow_mut();
        let css_scale = state.css_scale;
        state.views.retain_mut(|entry| {
            let Some(view) = entry.attachment.upgrade() else {
                return false;
            };
            let paint = visible
                .iter()
                .enumerate()
                .find(|(_, paint)| paint.id == view.id);
            let placement = paint.map(|(order, paint)| Placement {
                bounds: paint.bounds,
                clip: paint.bounds.intersect(&paint.content_mask.bounds),
                css_scale,
                order: visible.len() - order,
                background: paint.background.into(),
            });
            if entry.placement != placement {
                entry.placement = placement;
                changes.push((view, placement));
            }
            true
        });
        // Hiding a focused element can dispatch events synchronously.
        drop(state);
        for (view, placement) in changes {
            view.place(placement);
        }
    }

    pub(super) fn update_pointer_layer(
        &self,
        hitboxes: &[NativeViewHitbox],
        canvas: &HtmlCanvasElement,
    ) {
        let mut state = self.state.borrow_mut();
        if !state.resized && state.hitboxes == hitboxes {
            return;
        }
        state.resized = false;
        hitboxes.clone_into(&mut state.hitboxes);
        let mut holes = Vec::new();
        for (index, hitbox) in hitboxes.iter().enumerate() {
            let NativeViewHitbox::View(bounds) = hitbox else {
                continue;
            };
            let mut regions = vec![*bounds];
            for blocker in &hitboxes[..index] {
                let (NativeViewHitbox::View(rect) | NativeViewHitbox::Blocker(rect)) = blocker;
                subtract(&mut regions, *rect);
                if regions.is_empty() {
                    break;
                }
            }
            holes.extend(regions);
        }
        let mut path = String::new();
        if !holes.is_empty() {
            let (x, y) = state.css_scale;
            write!(
                &mut path,
                "path(evenodd, 'M0 0H{}V{}H0Z",
                canvas.width() as f32 * x,
                canvas.height() as f32 * y
            )
            .unwrap();
            for rect in holes {
                write!(
                    &mut path,
                    "M{} {}H{}V{}H{}Z",
                    rect.left().as_f32() * x,
                    rect.top().as_f32() * y,
                    rect.right().as_f32() * x,
                    rect.bottom().as_f32() * y,
                    rect.left().as_f32() * x
                )
                .unwrap();
            }
            path.push_str("')");
        }
        if state.path == path {
            return;
        }
        drop(state);
        let style = self.pointer_layer.style();
        if path.is_empty() {
            let _ = style.set_property("display", "none");
            let _ = canvas.style().remove_property("pointer-events");
        } else {
            let _ = style.set_property("clip-path", &path);
            let _ = style.set_property("display", "block");
            let _ = canvas.style().set_property("pointer-events", "none");
        }
        self.state.borrow_mut().path = path;
    }
}

impl Attachment {
    fn place(&self, placement: Option<Placement>) {
        let Some(Placement {
            bounds,
            clip,
            css_scale: (x, y),
            order,
            background,
        }) = placement
        else {
            self.host.style().set_css_text("display:none");
            return;
        };
        // Clip rather than resize the element when it scrolls out of view.
        self.host.style().set_css_text(&format!(
            "position:absolute;contain:strict;z-index:-{};\
             left:{}px;top:{}px;width:{}px;height:{}px;\
             clip-path:inset({}px {}px {}px {}px);background:#{:08x}",
            order,
            bounds.left().as_f32() * x,
            bounds.top().as_f32() * y,
            bounds.size.width.as_f32() * x,
            bounds.size.height.as_f32() * y,
            (clip.top() - bounds.top()).as_f32() * y,
            (bounds.right() - clip.right()).as_f32() * x,
            (bounds.bottom() - clip.bottom()).as_f32() * y,
            (clip.left() - bounds.left()).as_f32() * x,
            u32::from(background),
        ));
    }
}

// Keep the holes disjoint: overlapping cuts would cancel in an even-odd path.
fn subtract(regions: &mut Vec<Bounds<ScaledPixels>>, blocker: Bounds<ScaledPixels>) {
    for i in (0..regions.len()).rev() {
        let rect = regions[i];
        let clip = rect.intersect(&blocker);
        if clip.is_empty() {
            continue;
        }
        regions.swap_remove(i);
        for piece in [
            Bounds::from_corners(rect.origin, point(rect.right(), clip.top())),
            Bounds::from_corners(point(rect.left(), clip.bottom()), rect.bottom_right()),
            Bounds::from_corners(
                point(rect.left(), clip.top()),
                point(clip.left(), clip.bottom()),
            ),
            Bounds::from_corners(
                point(clip.right(), clip.top()),
                point(rect.right(), clip.bottom()),
            ),
        ] {
            if !piece.is_empty() {
                regions.push(piece);
            }
        }
    }
}

impl Drop for Attachment {
    fn drop(&mut self) {
        self.host.remove();
        self.element.remove();
    }
}

fn div(document: &Document) -> anyhow::Result<HtmlElement> {
    document
        .create_element("div")
        .map(|element| element.unchecked_into())
        .map_err(dom_error)
}

fn dom_error(error: wasm_bindgen::JsValue) -> anyhow::Error {
    anyhow::anyhow!("could not mount HTML element: {error:?}")
}
