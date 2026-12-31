//! `WindowKind::AnchoredPopup`: a borderless panel that is a child window of its parent.
//!
//! AppKit moves child windows with their parent and keeps them above it. The panel is transparent,
//! and the application draws the popup's shape. The system draws the shadow from the content's
//! alpha.

// Adapted from https://github.com/longbridge/gpui-fast/blob/b1e7ad51e41173c6a7919c71bf0c7179395629e1/crates/gpui_platform_macos/src/fast/anchored_popup.rs
// Copyright 2026 Longbridge.
// Licensed under the Apache License, Version 2.0.

use super::{
    MacWindow, MacWindowState, PANEL_CLASS, bounds_from_ns_rect, if_window_not_closed,
    is_gpui_window, no, ns_rect_from_bounds, window_state_if_set, yes,
};
use anyhow::{Context as _, Result, ensure};
use block2::RcBlock;
use gpui::{
    Bounds, ForegroundExecutor, Pixels, Point, Size,
    popup::{PopupOptions, clamp_popup_anchor_rect, place_popup},
    px,
};
use objc2::{
    class, msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel},
    sel,
};
use objc2_app_kit::{
    NSEventMask, NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowOrderingMode,
    NSWindowStyleMask,
};
use objc2_foundation::{NSInteger, NSPoint, NSRect, NSString, NSUInteger};
use parking_lot::Mutex;
use std::{
    ffi::CStr,
    ptr,
    rc::Rc,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

pub(super) struct Popup {
    sequence: usize,
    parent: Retained<AnyObject>,
    options: PopupOptions,
    requested_size: Size<Pixels>,
    offset_in_parent: Point<Pixels>,
    shadow_size: Option<Size<Pixels>>,
    shown: bool,
    _grab: Option<Grab>,
}

static NEXT_SEQUENCE: AtomicUsize = AtomicUsize::new(0);

fn window_state(window: &AnyObject) -> Option<Rc<Mutex<MacWindowState>>> {
    // SAFETY: `window` is a live object, and a GPUI window has the state ivar.
    unsafe {
        is_gpui_window(ptr::from_ref(window).cast_mut())
            .then(|| window_state_if_set(window))
            .flatten()
    }
}

fn with_popup<R>(window: &AnyObject, f: impl FnOnce(&mut Popup) -> R) -> Option<R> {
    window_state(window)?.lock().popup.as_mut().map(f)
}

fn gpui_windows() -> Vec<Retained<AnyObject>> {
    // SAFETY: This runs on the main thread, and every window AppKit lists is live.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let windows: *mut AnyObject = msg_send![app, windows];
        let count: NSUInteger = if windows.is_null() {
            0
        } else {
            msg_send![windows, count]
        };
        (0..count)
            .filter_map(|index| {
                let window: *mut AnyObject = msg_send![windows, objectAtIndex: index];
                Retained::retain(window)
            })
            .filter(|window| window_state(window).is_some())
            .collect()
    }
}

/// Finds a popup's parent before its panel is created.
pub(super) fn parent(options: &PopupOptions) -> Result<Retained<AnyObject>> {
    let parent = gpui_windows()
        .into_iter()
        .find(|window| {
            window_state(window).is_some_and(|state| state.lock().handle == options.parent)
        })
        .context("popup parent window not found")?;
    ensure!(
        !options.grab || with_popup(&parent, |popup| popup.options.grab).unwrap_or(true),
        "a grabbing popup can't be the child of a popup without a grab"
    );
    Ok(parent)
}

pub(super) fn attach(
    window: &MacWindow,
    parent: Retained<AnyObject>,
    options: PopupOptions,
    show: bool,
) {
    let (panel, executor, requested_size) = {
        let state = window.0.lock();
        (
            state.native_window,
            state.foreground_executor.clone(),
            state.content_size(),
        )
    };
    // SAFETY: `MacWindow::open` just initialized the panel, which the window keeps alive.
    let Some(panel) = (unsafe { Retained::retain(panel) }) else {
        return;
    };
    // SAFETY: Both windows are live and this runs on the main thread.
    unsafe {
        let _: () = msg_send![&*panel, setHasShadow: Bool::YES];
        let _: () = msg_send![&*panel, setOpaque: Bool::NO];
        let _: () = msg_send![&*panel, setHidesOnDeactivate: Bool::NO];
        let _: () = msg_send![&*panel, setAcceptsMouseMovedEvents: Bool::YES];
        let _: () = msg_send![&*panel, setAnimationBehavior: NSWindowAnimationBehavior::None];
        let _: () = msg_send![
            &*panel,
            setCollectionBehavior: NSWindowCollectionBehavior::FullScreenAuxiliary
        ];
        let level: NSInteger = msg_send![&*parent, level];
        let _: () = msg_send![&*panel, setLevel: level];
    }

    let grab = options.grab.then(|| Grab::new(&panel, &executor));
    window.0.lock().popup = Some(Popup {
        sequence: NEXT_SEQUENCE.fetch_add(1, Ordering::Relaxed),
        parent,
        options,
        requested_size,
        offset_in_parent: Point::default(),
        shadow_size: None,
        shown: false,
        _grab: grab,
    });
    place(&panel);
    if show {
        self::show(&panel);
    }
}

pub(super) fn show(window: &AnyObject) -> bool {
    let Some((parent, grab, shown)) = with_popup(window, |popup| {
        let shown = std::mem::replace(&mut popup.shown, true);
        (popup.parent.clone(), popup.options.grab, shown)
    }) else {
        return false;
    };
    if !shown {
        place(window);
    }
    // SAFETY: Both windows are live and this runs on the main thread.
    unsafe {
        if !shown {
            let _: () =
                msg_send![&*parent, addChildWindow: window, ordered: NSWindowOrderingMode::Above];
        }
        if grab {
            let _: () = msg_send![window, makeKeyAndOrderFront: ptr::null_mut::<AnyObject>()];
        }
    }
    true
}

pub(super) fn resize(window: &AnyObject, size: Size<Pixels>) -> bool {
    let resized = with_popup(window, |popup| popup.requested_size = size);
    if resized.is_some() {
        place(window);
    }
    resized.is_some()
}

/// Recomputes a popup's shadow after drawing a frame at a new size.
pub(super) fn drawn(state: &mut MacWindowState) {
    let size = state.content_size();
    let Some(popup) = &mut state.popup else {
        return;
    };
    if popup.shadow_size == Some(size) {
        return;
    }
    popup.shadow_size = Some(size);
    let window = state.native_window;
    let closed = state.closed.clone();
    state
        .foreground_executor
        .spawn(async move {
            // SAFETY: The window isn't closed, so it is live, and this runs on the main thread.
            if_window_not_closed(closed, || unsafe {
                let _: () = msg_send![window, invalidateShadow];
            })
        })
        .detach();
}

pub(super) fn close_popups(parent: &AnyObject) {
    for panel in popups(parent).into_iter().rev() {
        // SAFETY: The panel is live and this runs on the main thread.
        let _: () = unsafe { msg_send![&*panel, close] };
    }
}

/// Restores popups to their placed position within `parent` after it resizes.
pub(super) fn move_popups(parent: &AnyObject) {
    for panel in popups(parent) {
        let Some(offset) = with_popup(&panel, |popup| popup.offset_in_parent) else {
            continue;
        };
        let Some(parent_bounds) = content_bounds_on_screen(parent) else {
            continue;
        };
        // SAFETY: `panel` is a live window and this runs on the main thread.
        let frame: NSRect = unsafe { msg_send![&*panel, frame] };
        set_frame(
            &panel,
            Bounds::new(parent_bounds.origin + offset, from_cocoa(frame).size),
        );
    }
}

fn popups(parent: &AnyObject) -> Vec<Retained<AnyObject>> {
    let mut popups = gpui_windows()
        .into_iter()
        .filter_map(|window| {
            let sequence = with_popup(&window, |popup| {
                ptr::eq(&*popup.parent, parent).then_some(popup.sequence)
            })??;
            Some((sequence, window))
        })
        .collect::<Vec<_>>();
    popups.sort_by_key(|(sequence, _)| *sequence);
    popups.into_iter().map(|(_, window)| window).collect()
}

fn truncate(value: Pixels) -> Pixels {
    px(value.as_f32().trunc())
}

fn place(panel: &AnyObject) {
    let Some((parent, options, requested_size)) = with_popup(panel, |popup| {
        (
            popup.parent.clone(),
            popup.options.clone(),
            popup.requested_size,
        )
    }) else {
        return;
    };
    let Some(parent_bounds) = content_bounds_on_screen(&parent) else {
        return;
    };
    let Some(area) = placement_area(&parent) else {
        return;
    };
    let anchor_rect = clamp_popup_anchor_rect(options.anchor_rect, parent_bounds.size);
    let frame = place_popup(
        options.anchor,
        options.gravity,
        options.constraint_adjustment,
        Bounds::new(
            parent_bounds.origin + anchor_rect.origin.map(truncate),
            anchor_rect.size.map(truncate),
        ),
        options.offset.map(truncate),
        requested_size.map(|length| truncate(length).max(px(1.))),
        area,
    );
    with_popup(panel, |popup| {
        popup.offset_in_parent = frame.origin - parent_bounds.origin
    });
    set_frame(panel, frame);
}

fn set_frame(panel: &AnyObject, frame: Bounds<Pixels>) {
    let target = ns_rect_from_bounds(frame, NSRect::default());
    // SAFETY: `panel` is a live window and this runs on the main thread.
    let current: NSRect = unsafe { msg_send![panel, frame] };
    if current != target {
        // SAFETY: As above.
        let _: () = unsafe { msg_send![panel, setFrame: target, display: Bool::NO] };
    }
}

fn content_bounds_on_screen(parent: &AnyObject) -> Option<Bounds<Pixels>> {
    let view = window_state(parent)?.lock().native_view;
    // SAFETY: The view belongs to the live window and this runs on the main thread.
    let on_screen: NSRect = unsafe {
        let bounds: NSRect = msg_send![view.as_ptr(), bounds];
        let in_window: NSRect =
            msg_send![view.as_ptr(), convertRect: bounds, toView: ptr::null_mut::<AnyObject>()];
        msg_send![parent, convertRectToScreen: in_window]
    };
    Some(from_cocoa(on_screen))
}

fn placement_area(parent: &AnyObject) -> Option<Bounds<Pixels>> {
    // SAFETY: `parent` is a live window and this runs on the main thread.
    unsafe {
        let mut screen: *mut AnyObject = msg_send![parent, screen];
        if screen.is_null() {
            screen = msg_send![class!(NSScreen), mainScreen];
        }
        if screen.is_null() {
            return None;
        }
        let style_mask: NSWindowStyleMask = msg_send![parent, styleMask];
        let area: NSRect = if style_mask.contains(NSWindowStyleMask::FullScreen) {
            msg_send![screen, frame]
        } else {
            msg_send![screen, visibleFrame]
        };
        Some(from_cocoa(area))
    }
}

/// Converts from AppKit screen coordinates to coordinates where y grows downwards.
fn from_cocoa(rect: NSRect) -> Bounds<Pixels> {
    bounds_from_ns_rect(rect, NSRect::default())
}

struct Observer {
    center: Retained<AnyObject>,
    token: Retained<AnyObject>,
}

impl Observer {
    fn new(
        center: Option<Retained<AnyObject>>,
        name: &str,
        handler: impl Fn(*mut AnyObject) + 'static,
    ) -> Option<Self> {
        let center = center?;
        let block = RcBlock::new(handler);
        let name = NSString::from_str(name);
        // SAFETY: The center copies the block, and this runs on the main thread.
        let token: Option<Retained<AnyObject>> = unsafe {
            msg_send![
                &*center,
                addObserverForName: &*name,
                object: ptr::null_mut::<AnyObject>(),
                queue: ptr::null_mut::<AnyObject>(),
                usingBlock: &*block
            ]
        };
        Some(Self {
            center,
            token: token?,
        })
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        // SAFETY: The center returned this token.
        let _: () = unsafe { msg_send![&*self.center, removeObserver: &*self.token] };
    }
}

/// Closes a popup on a later turn of the main loop, outside AppKit's event delivery.
fn close_later(panel: &Retained<AnyObject>, executor: &ForegroundExecutor) {
    let panel = panel.clone();
    executor
        .spawn(async move {
            if with_popup(&panel, |_| ()).is_some() {
                // SAFETY: The retained panel is live and this runs on the main thread.
                let _: () = unsafe { msg_send![&*panel, close] };
            }
        })
        .detach();
}

pub(super) struct Grab {
    monitors: Vec<Retained<AnyObject>>,
    _observers: Vec<Observer>,
}

impl Grab {
    fn new(panel: &Retained<AnyObject>, executor: &ForegroundExecutor) -> Self {
        let mask =
            NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown | NSEventMask::OtherMouseDown;
        let local_handler = {
            let (panel, executor) = (panel.clone(), executor.clone());
            RcBlock::new(move |event: *mut AnyObject| -> *mut AnyObject {
                if !press_reaches_gpui(event) {
                    close_later(&panel, &executor);
                }
                event
            })
        };
        let global_handler = {
            let (panel, executor) = (panel.clone(), executor.clone());
            RcBlock::new(move |_event: *mut AnyObject| close_later(&panel, &executor))
        };
        // SAFETY: AppKit copies the blocks, and this runs on the main thread.
        let (local, global): (Option<Retained<AnyObject>>, Option<Retained<AnyObject>>) = unsafe {
            (
                msg_send![
                    class!(NSEvent),
                    addLocalMonitorForEventsMatchingMask: mask,
                    handler: &*local_handler
                ],
                msg_send![
                    class!(NSEvent),
                    addGlobalMonitorForEventsMatchingMask: mask,
                    handler: &*global_handler
                ],
            )
        };
        // SAFETY: These class methods take no arguments, and this runs on the main thread.
        let (default_center, workspace_center): (
            Option<Retained<AnyObject>>,
            Option<Retained<AnyObject>>,
        ) = unsafe {
            let workspace: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
            (
                msg_send![class!(NSNotificationCenter), defaultCenter],
                if workspace.is_null() {
                    None
                } else {
                    msg_send![workspace, notificationCenter]
                },
            )
        };
        let resigned = {
            let (panel, executor) = (panel.clone(), executor.clone());
            Observer::new(
                default_center,
                "NSApplicationDidResignActiveNotification",
                move |_| close_later(&panel, &executor),
            )
        };
        // An inactive application doesn't resign active when the user switches between other
        // applications.
        let other_activated = {
            let (panel, executor) = (panel.clone(), executor.clone());
            Observer::new(
                workspace_center,
                "NSWorkspaceDidActivateApplicationNotification",
                move |notification| {
                    if !activates_this_application(notification) {
                        close_later(&panel, &executor);
                    }
                },
            )
        };
        Self {
            monitors: local.into_iter().chain(global).collect(),
            _observers: resigned.into_iter().chain(other_activated).collect(),
        }
    }
}

fn activates_this_application(notification: *mut AnyObject) -> bool {
    if notification.is_null() {
        return false;
    }
    let key = NSString::from_str("NSWorkspaceApplicationKey");
    // SAFETY: The workspace passes a live notification to the observer on the main thread.
    unsafe {
        let user_info: *mut AnyObject = msg_send![notification, userInfo];
        if user_info.is_null() {
            return false;
        }
        let activated: *mut AnyObject = msg_send![user_info, objectForKey: &*key];
        let current: *mut AnyObject = msg_send![class!(NSRunningApplication), currentApplication];
        !activated.is_null() && msg_send![activated, isEqual: current]
    }
}

impl Drop for Grab {
    fn drop(&mut self) {
        for monitor in &self.monitors {
            // SAFETY: AppKit returned this monitor.
            let _: () = unsafe { msg_send![class!(NSEvent), removeMonitor: &**monitor] };
        }
    }
}

fn press_reaches_gpui(event: *mut AnyObject) -> bool {
    if event.is_null() {
        return true;
    }
    // SAFETY: AppKit passes a live event to the monitor on the main thread.
    unsafe {
        let window: *mut AnyObject = msg_send![event, window];
        if window.is_null() {
            return false;
        }
        let Some(state) = window_state(&*window) else {
            return false;
        };
        let gpui_view = state.lock().native_view.as_ptr();
        let content_view: *mut AnyObject = msg_send![window, contentView];
        if content_view.is_null() {
            return false;
        }
        let frame_view: *mut AnyObject = msg_send![content_view, superview];
        let root = if frame_view.is_null() {
            content_view
        } else {
            frame_view
        };
        let location: NSPoint = msg_send![event, locationInWindow];
        let hit: *mut AnyObject = msg_send![root, hitTest: location];
        if hit.is_null() {
            return false;
        }
        let reaches: Bool = msg_send![hit, isDescendantOf: gpui_view];
        reaches.as_bool()
    }
}

pub(super) fn class(grab: bool) -> &'static AnyClass {
    static GRABBING: OnceLock<&'static AnyClass> = OnceLock::new();
    static PASSIVE: OnceLock<&'static AnyClass> = OnceLock::new();
    let (class, name): (_, &CStr) = if grab {
        (&GRABBING, c"GPUIGrabbingPopupPanel")
    } else {
        (&PASSIVE, c"GPUIPassivePopupPanel")
    };
    class.get_or_init(|| {
        // SAFETY: `PANEL_CLASS` is registered before any window is opened.
        let panel_class = unsafe { &*PANEL_CLASS };
        let Some(mut decl) = ClassBuilder::new(name, panel_class) else {
            // Another copy of GPUI in this process has registered the class.
            return AnyClass::get(name).unwrap_or(panel_class);
        };
        // SAFETY: The function signatures match the selectors' Objective-C signatures.
        unsafe {
            decl.add_method(
                sel!(canBecomeKeyWindow),
                if grab { yes } else { no } as extern "C" fn(_, _) -> _,
            );
            decl.add_method(sel!(canBecomeMainWindow), no as extern "C" fn(_, _) -> _);
            decl.add_method(sel!(close), close_popup as extern "C" fn(_, _));
        }
        decl.register()
    })
}

fn is_grabbing(window: &AnyObject) -> bool {
    // SAFETY: `window` is a live object.
    unsafe { msg_send![window, isKindOfClass: class(true)] }
}

extern "C" fn close_popup(this: &AnyObject, _: Sel) {
    close_popups(this);
    let popup = window_state(this).and_then(|state| state.lock().popup.take());
    // SAFETY: `this` is a live popup panel, and AppKit calls this function on the main thread.
    unsafe {
        let was_key: bool = msg_send![this, isKeyWindow];
        let parent: *mut AnyObject = msg_send![this, parentWindow];
        if !parent.is_null() {
            let _: () = msg_send![parent, removeChildWindow: this];
        }
        let _: () = msg_send![super(this, &*PANEL_CLASS), close];

        if let Some(popup) = &popup
            && was_key
            && is_grabbing(&popup.parent)
            && msg_send![&*popup.parent, isVisible]
        {
            let _: () = msg_send![&*popup.parent, makeKeyWindow];
        }
    }
}
