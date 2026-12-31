//! `WindowKind::AnchoredPopup`: an owned `WS_POPUP` tool window positioned relative to its parent.
//!
//! Owned windows stay above their owner and hide with it, but don't move with it. A window moves
//! its popups when it moves. Popups use their parent's scale factor. Windows 11 draws a popup's
//! rounded corners, border, and shadow.

use std::{cell::Cell, rc::Rc};

use anyhow::{Context as _, Result, ensure};
use gpui::{
    AnyWindowHandle, Bounds, Decorations, DevicePixels, Pixels, Point, Size, Tiling, point,
    popup::{PopupOptions, clamp_popup_anchor_rect, place_popup},
    px,
};
use gpui_util::ResultExt;
use smallvec::SmallVec;
use windows::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::{ClientToScreen, MONITOR_DEFAULTTONEAREST, MonitorFromRect, MonitorFromWindow},
    UI::WindowsAndMessaging::{
        GetForegroundWindow, IsIconic, MA_ACTIVATE, MA_NOACTIVATE, SET_WINDOW_POS_FLAGS,
        SHOW_WINDOW_CMD, SW_SHOW, SW_SHOWNA, SWP_NOSIZE, WINDOW_EX_STYLE, WINDOW_STYLE,
        WS_CLIPSIBLINGS, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
    },
};

use super::{WindowRegistry, WindowsWindowInner, rect_bounds, screen_rect};
use crate::display::{WindowsDisplay, get_monitor_info};

pub(super) struct Popup {
    parent: HWND,
    options: PopupOptions,
    /// Placed popup bounds, relative to the origin of its parent's client area.
    frame: Cell<Bounds<Pixels>>,
    /// Set while showing the popup, which can activate it.
    activating: Cell<bool>,
}

impl Popup {
    pub(super) fn new(
        registry: &WindowRegistry,
        options: &PopupOptions,
        size: Size<Pixels>,
    ) -> Result<(Self, (WindowsDisplay, Bounds<DevicePixels>))> {
        let parent = find(registry, options.parent).context("popup parent window not found")?;
        ensure!(
            !options.grab || parent.popup.as_ref().is_none_or(Popup::grabs),
            "a grabbing popup can't be the child of a popup without a grab"
        );
        let popup = Self {
            parent: parent.hwnd,
            options: options.clone(),
            frame: Cell::default(),
            activating: Cell::new(false),
        };
        let frame = popup.place(&parent, size)?;
        // SAFETY: The rectangle is valid for this call.
        let monitor = unsafe { MonitorFromRect(&screen_rect(frame), MONITOR_DEFAULTTONEAREST) };
        let display = WindowsDisplay::new(WindowsDisplay::display_id_for_monitor(monitor))
            .context("failed to find the popup's monitor")?;
        Ok((popup, (display, frame)))
    }

    pub(super) fn parent(&self) -> HWND {
        self.parent
    }

    pub(super) fn grabs(&self) -> bool {
        self.options.grab
    }

    pub(super) fn window_styles(options: &PopupOptions) -> (WINDOW_EX_STYLE, WINDOW_STYLE) {
        let ex_style = if options.grab {
            WS_EX_TOOLWINDOW
        } else {
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
        };
        (ex_style, WS_POPUP | WS_CLIPSIBLINGS)
    }

    /// A grabbing popup takes activation only from its parent, so it doesn't steal the keyboard
    /// while the user works in another window.
    pub(super) fn may_activate(&self) -> bool {
        // SAFETY: GetForegroundWindow takes no arguments.
        self.options.grab && unsafe { GetForegroundWindow() } == self.parent
    }

    pub(super) fn show_command(&self) -> SHOW_WINDOW_CMD {
        if self.may_activate() {
            SW_SHOW
        } else {
            SW_SHOWNA
        }
    }

    pub(super) fn activating(&self) -> impl Drop + '_ {
        self.activating.set(true);
        gpui_util::defer(|| self.activating.set(false))
    }

    fn place(
        &self,
        parent: &WindowsWindowInner,
        size: Size<Pixels>,
    ) -> Result<Bounds<DevicePixels>> {
        let scale_factor = parent.state.scale_factor.get();
        let origin = client_origin(parent.hwnd)?;
        // SAFETY: The parent is a live window on this thread.
        let monitor = unsafe { MonitorFromWindow(parent.hwnd, MONITOR_DEFAULTTONEAREST) };
        let info = get_monitor_info(monitor)?.monitorInfo;
        let area = if parent.state.is_fullscreen() {
            info.rcMonitor
        } else {
            info.rcWork
        };
        let anchor_rect =
            clamp_popup_anchor_rect(self.options.anchor_rect, parent.state.content_size())
                .map(truncate)
                .to_device_pixels(scale_factor);
        let request = Bounds::new(
            self.options.offset.map(truncate),
            size.map(|length| truncate(length).max(px(1.))),
        )
        .to_device_pixels(scale_factor);
        let frame = place_popup(
            self.options.anchor,
            self.options.gravity,
            self.options.constraint_adjustment,
            Bounds::new(origin + anchor_rect.origin, anchor_rect.size),
            request.origin,
            request.size,
            rect_bounds(area),
        );
        self.frame
            .set(Bounds::new(frame.origin - origin, frame.size).to_pixels(scale_factor));
        Ok(frame)
    }
}

impl WindowsWindowInner {
    pub(super) fn use_parent_scale_factor(&self) {
        if let Some(parent) = self.popup_parent() {
            self.set_scale_factor(parent.state.scale_factor.get());
        }
    }

    fn set_scale_factor(&self, scale_factor: f32) {
        self.state.scale_factor.set(scale_factor);
        self.state
            .direct_manipulation
            .set_scale_factor(scale_factor);
    }

    pub(super) fn decorations(&self) -> Decorations {
        match &self.popup {
            Some(_) if self.resources.windows_build_number < 22000 => Decorations::Client {
                tiling: Tiling::default(),
            },
            Some(_) | None => Decorations::Server,
        }
    }

    pub(super) fn mouse_activation(&self) -> u32 {
        match &self.popup {
            Some(popup) if !popup.grabs() => MA_NOACTIVATE,
            Some(_) | None => MA_ACTIVATE,
        }
    }

    pub(super) fn resize_popup(&self, size: Size<Pixels>) -> bool {
        let Some(popup) = &self.popup else {
            return false;
        };
        if let Some(parent) = self.popup_parent()
            && let Some(frame) = popup.place(&parent, size).log_err()
        {
            self.state
                .place_rect(screen_rect(frame), SET_WINDOW_POS_FLAGS::default())
                .log_err();
            self.state.sync_after_placement();
        }
        true
    }

    pub(super) fn move_popups(&self) {
        // SAFETY: This window's HWND is live on the UI thread.
        if unsafe { IsIconic(self.hwnd) }.as_bool() {
            return;
        }
        self.place_popups(|window, frame| {
            window.state.place_rect(frame, SWP_NOSIZE).log_err();
        });
    }

    pub(super) fn rescale_popups(&self) {
        let scale_factor = self.state.scale_factor.get();
        self.place_popups(|window, frame| {
            window.set_scale_factor(scale_factor);
            window
                .state
                .place_rect(frame, SET_WINDOW_POS_FLAGS::default())
                .log_err();
            window.handle_size_change(true);
            window.rescale_popups();
        });
    }

    /// Calls `place` with each popup and its target rect in this window's client area.
    fn place_popups(&self, mut place: impl FnMut(&WindowsWindowInner, RECT)) {
        let Some(origin) = client_origin(self.hwnd).log_err() else {
            return;
        };
        let scale_factor = self.state.scale_factor.get();
        for window in self.popups() {
            if let Some(popup) = &window.popup {
                let frame = popup.frame.get().to_device_pixels(scale_factor);
                place(
                    &window,
                    screen_rect(Bounds::new(origin + frame.origin, frame.size)),
                );
            }
        }
    }

    pub(super) fn close_popups(&self) {
        for popup in self.popups().into_iter().rev() {
            popup.close_popups();
            if let Some(callback) = popup.state.callbacks.close.take() {
                callback();
            }
        }
    }

    /// The window a popup belongs to, or this window if it isn't a popup.
    pub(super) fn popup_owner(self: &Rc<Self>) -> Rc<Self> {
        let mut window = self.clone();
        while let Some(parent) = window.popup_parent() {
            window = parent;
        }
        window
    }

    pub(super) fn is_activating_a_popup(&self) -> bool {
        self.popups().iter().any(|window| {
            window
                .popup
                .as_ref()
                .is_some_and(|popup| popup.activating.get())
        })
    }

    pub(super) fn close_grabbing_popups(&self) {
        let registry = &self.resources.registry;
        let mut roots = SmallVec::<[Rc<WindowsWindowInner>; 4]>::new();
        registry.for_each_live_inner(|window| {
            if window.is_grab_root() {
                roots.extend(registry.get(window.hwnd));
            }
        });
        for root in roots.into_iter().rev() {
            root.close_later();
        }
    }

    pub(super) fn is_grab_root(&self) -> bool {
        self.popup.as_ref().is_some_and(Popup::grabs)
            && self
                .popup_parent()
                .is_none_or(|parent| parent.popup.is_none())
    }

    fn popup_parent(&self) -> Option<Rc<WindowsWindowInner>> {
        self.resources.registry.get(self.popup.as_ref()?.parent)
    }

    fn popups(&self) -> SmallVec<[Rc<WindowsWindowInner>; 4]> {
        let registry = &self.resources.registry;
        let mut popups = SmallVec::new();
        registry.for_each_live_inner(|window| {
            if window
                .popup
                .as_ref()
                .is_some_and(|popup| popup.parent == self.hwnd)
            {
                popups.extend(registry.get(window.hwnd));
            }
        });
        popups
    }

    pub(super) fn close_later(self: &Rc<Self>) {
        let this = self.clone();
        self.resources
            .executor
            .spawn(async move {
                if !this.is_registered() {
                    return;
                }
                this.close_popups();
                if let Some(callback) = this.state.callbacks.close.take() {
                    callback();
                }
            })
            .detach();
    }
}

fn find(registry: &WindowRegistry, handle: AnyWindowHandle) -> Option<Rc<WindowsWindowInner>> {
    let mut found = None;
    registry.for_each_live_inner(|window| {
        if found.is_none() && window.handle == handle {
            found = registry.get(window.hwnd);
        }
    });
    found
}

fn client_origin(hwnd: HWND) -> Result<Point<DevicePixels>> {
    let mut origin = POINT::default();
    // SAFETY: The HWND is live on this thread and `origin` is writable.
    unsafe { ClientToScreen(hwnd, &mut origin) }
        .ok()
        .context("failed to find the client area on screen")?;
    Ok(point(DevicePixels(origin.x), DevicePixels(origin.y)))
}

fn truncate(value: Pixels) -> Pixels {
    px(value.as_f32().trunc())
}
