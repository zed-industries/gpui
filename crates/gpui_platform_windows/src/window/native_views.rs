//! Shows child windows beneath a window's GPUI content.
//!
//! A native view is a child window. Once a window has one, its content is
//! composed above its child windows, and the renderer leaves that content
//! transparent wherever a scene shows a native view. Each view is moved to
//! where its element is when a scene is drawn.
//!
//! GPUI's focus decides which window has keyboard input: the native view
//! whose handle GPUI has focused, and the GPUI window otherwise.

use std::{
    any::Any,
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

use gpui::{Bounds, KeyDownEvent, NativeViewId, Pixels, Point, ScaledPixels, Scene};
use gpui_util::ResultExt;
use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::Threading::GetCurrentThreadId,
    UI::{Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};

use super::WindowsWindowInner;
use crate::messages::WM_GPUI_HIT_TEST_NATIVE_VIEW;
use crate::util::{get_window_long, logical_point, set_window_long};

/// The window's timer that runs [`NativeViews::sync_mouse`].
pub(super) const MOUSE_TIMER_ID: usize = 2;
const MOUSE_TIMER_INTERVAL_MS: u32 = 16;

type HitTestCallback = Box<dyn FnMut(Point<Pixels>) -> Option<NativeViewId>>;

/// Identifies [`native_view_procedure`] among a native view's subclasses.
const SUBCLASS_ID: usize = 1;

#[derive(Default)]
pub(crate) struct NativeViews {
    views: RefCell<Vec<AttachedView>>,
    /// The views the last scene showed, from back to front.
    shown: RefCell<Vec<(NativeViewId, Placement)>>,
    /// The view GPUI has focused, which is the one that should have keyboard input.
    focused: Cell<Option<NativeViewId>>,
    /// A view that is disabled to keep the mouse from a window inside it.
    disabled: Cell<Option<HWND>>,
    pub(crate) hit_test_callback: Cell<Option<HitTestCallback>>,
    pub(crate) focused_callback: Cell<Option<Box<dyn FnMut(NativeViewId)>>>,
    pub(crate) key_down_before_callback: Cell<Option<Box<dyn FnMut(KeyDownEvent) -> bool>>>,
}

struct AttachedView {
    id: NativeViewId,
    hwnd: HWND,
}

/// Where a native view is shown, in device pixels from the top left of the
/// window's client area.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Placement {
    /// The whole view.
    bounds: RECT,
    /// The part of the view that its element's content mask leaves visible.
    visible: RECT,
}

impl Placement {
    /// Returns `None` if the clip leaves none of the view visible.
    fn new(bounds: Bounds<ScaledPixels>, content_mask: Bounds<ScaledPixels>) -> Option<Self> {
        let visible = bounds.intersect(&content_mask);
        if visible.is_empty() {
            return None;
        }
        let to_rect = |bounds: Bounds<ScaledPixels>| RECT {
            left: bounds.left().0.round() as i32,
            top: bounds.top().0.round() as i32,
            right: bounds.right().0.round() as i32,
            bottom: bounds.bottom().0.round() as i32,
        };
        Some(Self {
            bounds: to_rect(bounds),
            visible: to_rect(visible),
        })
    }

    /// Whether the view shows at a position in the window's client area.
    fn shows_at(&self, position: POINT) -> bool {
        let visible = self.visible;
        (visible.left..visible.right).contains(&position.x)
            && (visible.top..visible.bottom).contains(&position.y)
    }
}

impl NativeViews {
    fn hwnd(&self, id: NativeViewId) -> Option<HWND> {
        let views = self.views.borrow();
        views
            .iter()
            .find(|view| view.id == id)
            .map(|view| view.hwnd)
    }

    /// Whether `hwnd` is a native view or a window inside one.
    pub(crate) fn contains(&self, hwnd: HWND) -> bool {
        self.views.borrow().iter().any(|view| {
            // SAFETY: `IsChild` only reads the two handles, and fails for a dead one.
            view.hwnd == hwnd || unsafe { IsChild(view.hwnd, hwnd) }.as_bool()
        })
    }

    /// Moves, shows, hides and restacks the attached views to match the scene.
    pub(crate) fn layout(&self, scene: &Scene) {
        if self.views.borrow().is_empty() {
            return;
        }
        let shown = scene
            .native_views
            .iter()
            .filter_map(|native_view| {
                let placement =
                    Placement::new(native_view.bounds, native_view.content_mask.bounds)?;
                Some((native_view.id, placement))
            })
            .collect::<Vec<_>>();
        if *self.shown.borrow() == shown {
            return;
        }
        let was_shown = self.shown.replace(shown.clone());

        // Windows calls a view's window procedure while the view is moved, and
        // that procedure can call back into this window, so nothing is borrowed
        // from here on.
        for (id, _) in &was_shown {
            if !shown.iter().any(|(shown_id, _)| shown_id == id)
                && let Some(hwnd) = self.hwnd(*id)
            {
                // SAFETY: Hiding fails harmlessly if the window has been destroyed.
                _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
            }
        }
        for (id, placement) in &shown {
            let Some(hwnd) = self.hwnd(*id) else {
                continue;
            };
            let Placement { bounds, visible } = *placement;
            // SAFETY: These fail harmlessly if the window has been destroyed.
            // The system owns a region once a window has taken it, so the
            // region is only deleted here when it wasn't taken.
            unsafe {
                let region = (visible != bounds).then(|| {
                    CreateRectRgn(
                        visible.left - bounds.left,
                        visible.top - bounds.top,
                        visible.right - bounds.left,
                        visible.bottom - bounds.top,
                    )
                });
                if SetWindowRgn(hwnd, region, false) == 0
                    && let Some(region) = region
                {
                    _ = DeleteObject(region.into());
                }
                // Each view goes in front of the ones placed before it.
                SetWindowPos(
                    hwnd,
                    Some(HWND_TOP),
                    bounds.left,
                    bounds.top,
                    bounds.right - bounds.left,
                    bounds.bottom - bounds.top,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                )
                .log_err();
            }
        }
    }

    /// Whether GPUI routes a mouse event at `position` to the view `hwnd`.
    pub(crate) fn hit_test(&self, hwnd: HWND, position: Point<Pixels>) -> bool {
        let Some(mut callback) = self.hit_test_callback.take() else {
            return false;
        };
        let hit = callback(position);
        self.hit_test_callback.set(Some(callback));
        hit.is_some_and(|id| self.hwnd(id) == Some(hwnd))
    }

    /// The frontmost view shown at a position in the window's client area.
    pub(crate) fn shown_at(&self, position: POINT) -> Option<NativeViewId> {
        let shown = self.shown.borrow();
        let (id, _) = shown
            .iter()
            .rev()
            .find(|(_, placement)| placement.shows_at(position))?;
        Some(*id)
    }

    /// Keeps the mouse from a window inside a view that another thread owns,
    /// such as a WebView2's, wherever GPUI doesn't route the mouse to the view.
    ///
    /// Such a window answers hit tests itself, so the view is disabled while
    /// the cursor is there, which sends the mouse input to `window` instead.
    /// Called on a timer, as the mouse doesn't reach `window` in the meantime.
    pub(crate) fn sync_mouse(&self, window: HWND, scale_factor: f32) {
        if self.views.borrow().is_empty() {
            return;
        }
        let mut on_screen = POINT::default();
        // SAFETY: This writes the cursor's position to a live `POINT`.
        let has_cursor = unsafe { GetCursorPos(&mut on_screen) }.is_ok();
        let mut cursor = on_screen;
        // SAFETY: As above.
        let has_cursor = has_cursor && unsafe { ScreenToClient(window, &mut cursor) }.as_bool();
        let under_cursor = has_cursor
            .then(|| self.shown_at(cursor))
            .flatten()
            .and_then(|id| self.hwnd(id));

        let disabled = self.disabled.get();
        if let Some(disabled) = disabled
            && under_cursor != Some(disabled)
        {
            self.disabled.set(None);
            // SAFETY: Enabling fails harmlessly if the window has been destroyed.
            _ = unsafe { EnableWindow(disabled, true) };
        }
        let Some(view) = under_cursor else {
            return;
        };
        let is_disabled = self.disabled.get() == Some(view);
        // SAFETY: These only read window handles, and fail for a dead one.
        let has_other_threads_window = || unsafe {
            let inside = WindowFromPoint(on_screen);
            IsChild(view, inside).as_bool()
                && GetWindowThreadProcessId(inside, None) != GetCurrentThreadId()
        };
        if !is_disabled && !has_other_threads_window() {
            return;
        }
        let position = logical_point(cursor.x as f32, cursor.y as f32, scale_factor);
        let reaches_view = self.hit_test(view, position);
        if reaches_view == is_disabled {
            self.disabled.set((!reaches_view).then_some(view));
            // SAFETY: As above.
            _ = unsafe { EnableWindow(view, reaches_view) };
        }
    }

    /// Asks the shown views to paint. Windows doesn't ask a layered child
    /// window that was shown while its parent was hidden.
    pub(crate) fn repaint(&self) {
        let shown = self.shown.borrow().clone();
        for (id, _) in shown {
            if let Some(hwnd) = self.hwnd(id) {
                // SAFETY: This fails harmlessly if the window has been destroyed.
                _ = unsafe {
                    RedrawWindow(
                        Some(hwnd),
                        None,
                        None,
                        RDW_INVALIDATE | RDW_ERASE | RDW_FRAME | RDW_ALLCHILDREN,
                    )
                };
            }
        }
    }

    /// Tells GPUI that the user moved keyboard input to a view.
    pub(crate) fn notify_focused(&self, id: NativeViewId) {
        if let Some(mut callback) = self.focused_callback.take() {
            callback(id);
            self.focused_callback.set(Some(callback));
        }
    }

    /// Offers GPUI a key press ahead of the view that is about to receive it,
    /// and returns whether GPUI used it.
    pub(crate) fn key_down_before_view(&self, event: KeyDownEvent) -> bool {
        let Some(mut callback) = self.key_down_before_callback.take() else {
            return false;
        };
        let handled = callback(event);
        self.key_down_before_callback.set(Some(callback));
        handled
    }

    /// Records the view GPUI has focused and gives it keyboard input.
    pub(crate) fn set_focused(&self, window: HWND, id: Option<NativeViewId>) {
        self.focused.set(id);
        self.sync_keyboard_input(window);
    }

    /// Moves keyboard input to the view GPUI has focused, or back to `window`
    /// from a view GPUI has not focused.
    ///
    /// Keyboard input in another window is left there, as it is in a child
    /// window that isn't a native view. GPUI's focus says nothing about those.
    pub(crate) fn sync_keyboard_input(&self, window: HWND) {
        // SAFETY: These only read window handles, and fail for a dead one.
        let (holder, is_in_window) = unsafe {
            let holder = GetFocus();
            (
                holder,
                holder == window || IsChild(window, holder).as_bool(),
            )
        };
        if !is_in_window {
            return;
        }
        let target = match self.focused.get() {
            Some(id) => match self.hwnd(id) {
                Some(view) => view,
                None => return,
            },
            None if self.contains(holder) => window,
            None => return,
        };
        // SAFETY: As above.
        if holder == target || (target != window && unsafe { IsChild(target, holder) }.as_bool()) {
            return;
        }
        // SAFETY: `target` is this window or a view attached to it, both of
        // which are on this thread.
        unsafe { SetFocus(Some(target)) }.log_err();
    }
}

struct Attachment {
    window: Weak<WindowsWindowInner>,
    id: NativeViewId,
    hwnd: HWND,
}

impl Drop for Attachment {
    fn drop(&mut self) {
        if let Some(window) = self.window.upgrade() {
            let native_views = &window.state.native_views;
            native_views
                .views
                .borrow_mut()
                .retain(|view| view.id != self.id);
            native_views
                .shown
                .borrow_mut()
                .retain(|(id, _)| *id != self.id);
            if native_views.focused.get() == Some(self.id) {
                native_views.set_focused(window.hwnd, None);
            }
            if native_views.views.borrow().is_empty() {
                // SAFETY: The window is live while its state can be reached.
                _ = unsafe { KillTimer(Some(window.hwnd), MOUSE_TIMER_ID) };
            }
            if native_views.disabled.get() == Some(self.hwnd) {
                native_views.disabled.set(None);
                // SAFETY: Enabling fails harmlessly if the window has been destroyed.
                _ = unsafe { EnableWindow(self.hwnd, true) };
            }
        }
        // SAFETY: Windows destroys a view with the GPUI window it is a child
        // of, so the handle is checked before it is used.
        unsafe {
            if IsWindow(Some(self.hwnd)).as_bool() {
                _ = RemoveWindowSubclass(self.hwnd, Some(native_view_procedure), SUBCLASS_ID);
                _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }
}

/// Makes `view` a child of the window, hidden until a scene shows it.
///
/// # Safety
///
/// `view` must be the handle of a live window.
pub(super) unsafe fn attach(
    window: &Rc<WindowsWindowInner>,
    id: NativeViewId,
    view: HWND,
) -> Option<Box<dyn Any>> {
    // SAFETY: The caller passes a live window.
    let is_on_this_thread = unsafe { GetWindowThreadProcessId(view, None) == GetCurrentThreadId() };
    if !is_on_this_thread {
        log::error!("a native view must be a window of the thread that runs its GPUI window");
        return None;
    }
    window
        .state
        .renderer
        .borrow_mut()
        .compose_above_child_windows()
        .log_err()?;
    // SAFETY: `view` is a live window of this thread, and so is the GPUI window.
    unsafe {
        // The window invalidates itself for each frame and validates itself
        // once it has drawn. Unless its child windows are clipped out of that,
        // a view that paints when it is invalid never gets to.
        let window_style = get_window_long(window.hwnd, GWL_STYLE);
        set_window_long(
            window.hwnd,
            GWL_STYLE,
            window_style | WS_CLIPCHILDREN.0 as isize,
        );
        _ = ShowWindow(view, SW_HIDE);
        let style = get_window_long(view, GWL_STYLE) as u32;
        set_window_long(
            view,
            GWL_STYLE,
            ((style & !WS_POPUP.0) | WS_CHILD.0) as isize,
        );
        SetParent(view, Some(window.hwnd)).log_err()?;
        SetWindowSubclass(view, Some(native_view_procedure), SUBCLASS_ID, 0)
            .ok()
            .log_err()?;
        SetTimer(
            Some(window.hwnd),
            MOUSE_TIMER_ID,
            MOUSE_TIMER_INTERVAL_MS,
            None,
        );
    }
    window
        .state
        .native_views
        .views
        .borrow_mut()
        .push(AttachedView { id, hwnd: view });
    Some(Box::new(Attachment {
        window: Rc::downgrade(window),
        id,
        hwnd: view,
    }))
}

/// Leaves the mouse to the GPUI window wherever GPUI doesn't route it to the
/// view, such as where an element painted over the view blocks the mouse.
unsafe extern "system" fn native_view_procedure(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _subclass_id: usize,
    _data: usize,
) -> LRESULT {
    // SAFETY: `hwnd` is the live window this message was sent to, and the
    // message sent to its parent carries no pointers.
    unsafe {
        match msg {
            WM_NCHITTEST => {
                let reaches_view = GetParent(hwnd).is_ok_and(|window| {
                    let view = WPARAM(hwnd.0 as usize);
                    SendMessageW(
                        window,
                        WM_GPUI_HIT_TEST_NATIVE_VIEW,
                        Some(view),
                        Some(lparam),
                    )
                    .0 != 0
                });
                if !reaches_view {
                    return LRESULT(HTTRANSPARENT as isize);
                }
            }
            WM_NCDESTROY => {
                _ = RemoveWindowSubclass(hwnd, Some(native_view_procedure), SUBCLASS_ID);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
        Bounds::new(
            point(ScaledPixels(x), ScaledPixels(y)),
            size(ScaledPixels(width), ScaledPixels(height)),
        )
    }

    #[test]
    fn placement_clips_a_view_to_its_content_mask() {
        let placement =
            Placement::new(bounds(10., 20., 100., 50.), bounds(0., 0., 60., 200.)).unwrap();
        assert_eq!(
            placement.bounds,
            RECT {
                left: 10,
                top: 20,
                right: 110,
                bottom: 70
            }
        );
        assert_eq!(
            placement.visible,
            RECT {
                left: 10,
                top: 20,
                right: 60,
                bottom: 70
            }
        );
    }

    #[test]
    fn placement_is_none_for_a_view_that_is_clipped_away() {
        assert_eq!(
            Placement::new(bounds(10., 20., 100., 50.), bounds(200., 0., 60., 200.)),
            None
        );
    }

    #[test]
    fn a_view_shows_only_where_its_content_mask_leaves_it_visible() {
        let placement =
            Placement::new(bounds(50., 50., 100., 100.), bounds(0., 0., 120., 120.)).unwrap();
        assert!(placement.shows_at(POINT { x: 60, y: 60 }));
        assert!(!placement.shows_at(POINT { x: 130, y: 130 }));
        assert!(!placement.shows_at(POINT { x: 10, y: 10 }));
    }
}
