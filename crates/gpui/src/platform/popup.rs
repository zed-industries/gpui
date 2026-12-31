use std::{
    fmt::Debug,
    ops::{Add, Sub},
};

use bitflags::bitflags;
use thiserror::Error;

use crate::{AnyWindowHandle, Bounds, Half, Pixels, Point, Size, px};

/// Options for a parent-anchored popup window such as a menu, dropdown, context menu or tooltip.
///
/// A popup is placed relative to an anchor rectangle on its parent window rather than at an
/// absolute screen position. The platform resolves the final position, so this works both on
/// systems where the compositor owns window placement (Wayland) and on platforms with absolute
/// coordinates.
///
/// The popup's size comes from [`WindowOptions::window_bounds`](crate::WindowOptions), whose
/// origin is ignored. All coordinates are in logical pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PopupOptions {
    /// The window the popup is anchored to.
    pub parent: AnyWindowHandle,

    /// The rectangle the popup is positioned relative to, in the parent window's coordinate
    /// space (the same space element bounds are in). For example, a dropdown menu uses the
    /// bounds of the button that opened it.
    pub anchor_rect: Bounds<Pixels>,

    /// Which point of [`Self::anchor_rect`] the popup is anchored to.
    pub anchor: PopupAnchor,

    /// The direction in which the popup extends away from the anchor point. A dropdown that
    /// drops below its button anchors to [`PopupAnchor::BottomLeft`] with a gravity of
    /// [`PopupGravity::BottomRight`] so it grows down and to the right.
    pub gravity: PopupGravity,

    /// How the platform may adjust the popup if the requested placement would put it off-screen.
    pub constraint_adjustment: PopupConstraintAdjustment,

    /// An additional offset applied to the popup after anchoring.
    pub offset: Point<Pixels>,

    /// Whether the popup should take an explicit input grab.
    ///
    /// Grabbing popups behave like menus: they take keyboard focus and are dismissed when the
    /// user clicks outside of them or presses a dismissing key. Use it for menus and comboboxes,
    /// not for tooltips or other passive popups.
    ///
    /// A grab must be requested while the triggering input is still active, in practice the
    /// press of the mouse button that opens the popup. Open grabbing popups from a mouse-down
    /// handler rather than a click handler, otherwise the grab is refused.
    ///
    /// Automatic dismissal only covers input aimed at other applications. A click elsewhere in
    /// your own application still reaches it as usual, so closing the popup in that case is up
    /// to you. Nested grabbing popups must be closed in the reverse order they were opened.
    pub grab: bool,
}

/// The point of the anchor rectangle that a popup is anchored to.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum PopupAnchor {
    /// Anchor to the center of the anchor rectangle.
    #[default]
    Center,
    /// Anchor to the center of the top edge.
    Top,
    /// Anchor to the center of the bottom edge.
    Bottom,
    /// Anchor to the center of the left edge.
    Left,
    /// Anchor to the center of the right edge.
    Right,
    /// Anchor to the top-left corner.
    TopLeft,
    /// Anchor to the bottom-left corner.
    BottomLeft,
    /// Anchor to the top-right corner.
    TopRight,
    /// Anchor to the bottom-right corner.
    BottomRight,
}

/// The direction in which a popup extends away from its anchor point.
///
/// For instance, a gravity of [`PopupGravity::BottomRight`] places the popup below and to the
/// right of the anchor point.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum PopupGravity {
    /// The popup is centered over the anchor point.
    #[default]
    Center,
    /// The popup extends upwards from the anchor point.
    Top,
    /// The popup extends downwards from the anchor point.
    Bottom,
    /// The popup extends to the left of the anchor point.
    Left,
    /// The popup extends to the right of the anchor point.
    Right,
    /// The popup extends up and to the left of the anchor point.
    TopLeft,
    /// The popup extends down and to the left of the anchor point.
    BottomLeft,
    /// The popup extends up and to the right of the anchor point.
    TopRight,
    /// The popup extends down and to the right of the anchor point.
    BottomRight,
}

bitflags! {
    /// How a popup may be adjusted by the platform if the requested placement would put it
    /// off-screen. If no flags are set, the popup is placed exactly as requested and may be
    /// clipped.
    #[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
    pub struct PopupConstraintAdjustment: u32 {
        /// The popup may be slid horizontally to stay on-screen.
        const SLIDE_X = 1;
        /// The popup may be slid vertically to stay on-screen.
        const SLIDE_Y = 2;
        /// The popup's anchor and gravity may be flipped horizontally to stay on-screen.
        const FLIP_X = 4;
        /// The popup's anchor and gravity may be flipped vertically to stay on-screen.
        const FLIP_Y = 8;
        /// The popup may be shrunk horizontally to stay on-screen.
        const RESIZE_X = 16;
        /// The popup may be shrunk vertically to stay on-screen.
        const RESIZE_Y = 32;
    }
}

/// Returned when the current platform has no native popup implementation yet.
///
/// Native popups are separate from gpui's in-window popovers, which are drawn as elements inside
/// an existing window. A caller that wants a popup on every platform should treat this error as
/// a cue to fall back to that in-window rendering.
#[derive(Debug, Error)]
#[error("popups are not supported on this platform")]
pub struct PopupNotSupportedError;

/// Clamps a popup's anchor rectangle to its parent, keeping at least one pixel inside.
///
/// `anchor_rect` is relative to the top-left corner of the area of size `parent_size`.
pub fn clamp_popup_anchor_rect(
    anchor_rect: Bounds<Pixels>,
    parent_size: Size<Pixels>,
) -> Bounds<Pixels> {
    let one = Point::new(px(1.0), px(1.0));
    let parent_bottom_right: Point<Pixels> = parent_size.into();
    let top_left = anchor_rect
        .origin
        .min(&(parent_bottom_right - one))
        .max(&Point::default());
    let bottom_right = anchor_rect
        .bottom_right()
        .min(&parent_bottom_right)
        .max(&(top_left + one));
    Bounds::from_corners(top_left, bottom_right)
}

// Adapted from https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/a4eec81e06dec52e26d3d4f7d823a34bd1b340bb/types/xdg_shell/wlr_xdg_positioner.c
// Copyright (c) 2017, 2018 Drew DeVault
// Copyright (c) 2014 Jari Vetoniemi
// Copyright (c) 2023 The wlroots contributors
// Licensed under the MIT license.
/// Places a popup as a Wayland compositor resolves an `xdg_positioner`.
///
/// Positions the popup from `anchor`, `gravity`, and `offset`. If it doesn't fit in `area`, it is
/// flipped, then slid, then resized on each axis `adjustment` allows. All arguments share a
/// coordinate space with y growing downwards.
pub fn place_popup<T>(
    anchor: PopupAnchor,
    gravity: PopupGravity,
    adjustment: PopupConstraintAdjustment,
    anchor_rect: Bounds<T>,
    offset: Point<T>,
    size: Size<T>,
    area: Bounds<T>,
) -> Bounds<T>
where
    T: Copy + Debug + Default + PartialOrd + Add<Output = T> + Sub<Output = T> + Half,
{
    let (anchor_x, anchor_y) = anchor.sides();
    let (gravity_x, gravity_y) = gravity.sides();
    let mut x = Axis {
        anchor_start: anchor_rect.origin.x,
        anchor_length: anchor_rect.size.width,
        anchor: anchor_x,
        gravity: gravity_x,
        offset: offset.x,
        start: T::default(),
        length: size.width,
        area_start: area.origin.x,
        area_length: area.size.width,
    };
    let mut y = Axis {
        anchor_start: anchor_rect.origin.y,
        anchor_length: anchor_rect.size.height,
        anchor: anchor_y,
        gravity: gravity_y,
        offset: offset.y,
        start: T::default(),
        length: size.height,
        area_start: area.origin.y,
        area_length: area.size.height,
    };
    x.start = x.position(x.anchor, x.gravity);
    y.start = y.position(y.anchor, y.gravity);

    if adjustment.contains(PopupConstraintAdjustment::FLIP_X) {
        x.flip();
    }
    if adjustment.contains(PopupConstraintAdjustment::FLIP_Y) {
        y.flip();
    }
    if adjustment.contains(PopupConstraintAdjustment::SLIDE_X) {
        x.slide();
    }
    if adjustment.contains(PopupConstraintAdjustment::SLIDE_Y) {
        y.slide();
    }

    let zero = T::default();
    let resize_x = adjustment.contains(PopupConstraintAdjustment::RESIZE_X);
    let resize_y = adjustment.contains(PopupConstraintAdjustment::RESIZE_Y);
    let (resized_x, resized_y) = (x.resized(resize_x), y.resized(resize_y));
    if ((x.is_constrained() && resize_x) || (y.is_constrained() && resize_y))
        && resized_x.1 > zero
        && resized_y.1 > zero
    {
        (x.start, x.length) = resized_x;
        (y.start, y.length) = resized_y;
    }

    Bounds {
        origin: Point::new(x.start, y.start),
        size: Size {
            width: x.length,
            height: y.length,
        },
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Side {
    Start,
    Center,
    End,
}

impl Side {
    fn flipped(self) -> Self {
        match self {
            Side::Start => Side::End,
            Side::Center => Side::Center,
            Side::End => Side::Start,
        }
    }
}

impl PopupAnchor {
    fn sides(self) -> (Side, Side) {
        match self {
            PopupAnchor::Center => (Side::Center, Side::Center),
            PopupAnchor::Top => (Side::Center, Side::Start),
            PopupAnchor::Bottom => (Side::Center, Side::End),
            PopupAnchor::Left => (Side::Start, Side::Center),
            PopupAnchor::Right => (Side::End, Side::Center),
            PopupAnchor::TopLeft => (Side::Start, Side::Start),
            PopupAnchor::BottomLeft => (Side::Start, Side::End),
            PopupAnchor::TopRight => (Side::End, Side::Start),
            PopupAnchor::BottomRight => (Side::End, Side::End),
        }
    }
}

impl PopupGravity {
    fn sides(self) -> (Side, Side) {
        match self {
            PopupGravity::Center => (Side::Center, Side::Center),
            PopupGravity::Top => (Side::Center, Side::Start),
            PopupGravity::Bottom => (Side::Center, Side::End),
            PopupGravity::Left => (Side::Start, Side::Center),
            PopupGravity::Right => (Side::End, Side::Center),
            PopupGravity::TopLeft => (Side::Start, Side::Start),
            PopupGravity::BottomLeft => (Side::Start, Side::End),
            PopupGravity::TopRight => (Side::End, Side::Start),
            PopupGravity::BottomRight => (Side::End, Side::End),
        }
    }
}

struct Axis<T> {
    anchor_start: T,
    anchor_length: T,
    anchor: Side,
    gravity: Side,
    offset: T,
    start: T,
    length: T,
    area_start: T,
    area_length: T,
}

impl<T> Axis<T>
where
    T: Copy + Default + PartialOrd + Add<Output = T> + Sub<Output = T> + Half,
{
    fn position(&self, anchor: Side, gravity: Side) -> T {
        let anchor_point = match anchor {
            Side::Start => self.anchor_start,
            Side::Center => self.anchor_start + self.anchor_length.half(),
            Side::End => self.anchor_start + self.anchor_length,
        };
        let start = self.offset + anchor_point;
        match gravity {
            Side::Start => start - self.length,
            Side::Center => start - self.length.half(),
            Side::End => start,
        }
    }

    fn overflow(&self, start: T, length: T) -> (T, T) {
        (
            self.area_start - start,
            start + length - self.area_start - self.area_length,
        )
    }

    fn is_constrained(&self) -> bool {
        let zero = T::default();
        let (before, after) = self.overflow(self.start, self.length);
        before > zero || after > zero
    }

    fn flip(&mut self) {
        let zero = T::default();
        let (before, after) = self.overflow(self.start, self.length);
        if (before > zero) == (after > zero) {
            return;
        }
        let flipped = self.position(self.anchor.flipped(), self.gravity.flipped());
        let (before, after) = self.overflow(flipped, self.length);
        if before <= zero && after <= zero {
            self.start = flipped;
        }
    }

    fn slide(&mut self) {
        let zero = T::default();
        let (before, after) = self.overflow(self.start, self.length);
        let distance = |overflow: T| {
            if overflow > zero {
                overflow
            } else {
                zero - overflow
            }
        };
        if before > zero && after > zero {
            if self.gravity == Side::Start {
                self.start = self.start - after;
            } else {
                self.start = self.start + before;
            }
        } else if before > zero || after > zero {
            if distance(before) < distance(after) {
                self.start = self.start + before;
            } else {
                self.start = self.start - after;
            }
        }
    }

    fn resized(&self, resize: bool) -> (T, T) {
        if !resize {
            return (self.start, self.length);
        }
        let zero = T::default();
        let (before, after) = self.overflow(self.start, self.length);
        let before = if before > zero { before } else { zero };
        let after = if after > zero { after } else { zero };
        (self.start + before, self.length - before - after)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DevicePixels, bounds, point, size};

    const AREA: Bounds<i32> = Bounds {
        origin: Point { x: 0, y: 0 },
        size: Size {
            width: 1000,
            height: 800,
        },
    };
    const NONE: PopupConstraintAdjustment = PopupConstraintAdjustment::empty();
    const FLIP_X: PopupConstraintAdjustment = PopupConstraintAdjustment::FLIP_X;
    const FLIP_Y: PopupConstraintAdjustment = PopupConstraintAdjustment::FLIP_Y;
    const SLIDE_X: PopupConstraintAdjustment = PopupConstraintAdjustment::SLIDE_X;
    const SLIDE_Y: PopupConstraintAdjustment = PopupConstraintAdjustment::SLIDE_Y;
    const RESIZE_X: PopupConstraintAdjustment = PopupConstraintAdjustment::RESIZE_X;
    const RESIZE_Y: PopupConstraintAdjustment = PopupConstraintAdjustment::RESIZE_Y;

    fn rect(x: i32, y: i32, width: i32, height: i32) -> Bounds<i32> {
        bounds(point(x, y), size(width, height))
    }

    fn dropdown(
        adjustment: PopupConstraintAdjustment,
        anchor_rect: Bounds<i32>,
        offset: Point<i32>,
        size: Size<i32>,
        area: Bounds<i32>,
    ) -> Bounds<i32> {
        place_popup(
            PopupAnchor::BottomLeft,
            PopupGravity::BottomRight,
            adjustment,
            anchor_rect,
            offset,
            size,
            area,
        )
    }

    #[test]
    fn places_from_anchor_gravity_and_offset() {
        assert_eq!(
            dropdown(
                NONE,
                rect(100, 100, 80, 20),
                point(0, 4),
                size(200, 300),
                AREA
            ),
            rect(100, 124, 200, 300)
        );
        assert_eq!(
            place_popup(
                PopupAnchor::Right,
                PopupGravity::TopLeft,
                NONE,
                rect(100, 100, 80, 20),
                point(3, 0),
                size(50, 30),
                AREA,
            ),
            rect(133, 80, 50, 30)
        );
        assert_eq!(
            dropdown(
                NONE,
                rect(900, 700, 50, 20),
                point(0, 0),
                size(200, 300),
                AREA
            ),
            rect(900, 720, 200, 300)
        );
    }

    #[test]
    fn keeps_a_popup_that_fits() {
        assert_eq!(
            dropdown(
                FLIP_X | FLIP_Y | SLIDE_X | SLIDE_Y | RESIZE_X | RESIZE_Y,
                rect(100, 400, 80, 20),
                point(0, 4),
                size(200, 300),
                AREA
            ),
            rect(100, 424, 200, 300)
        );
    }

    #[test]
    fn centers_odd_lengths_rounding_down() {
        let device = |x, y, width, height| {
            bounds(
                point(DevicePixels(x), DevicePixels(y)),
                size(DevicePixels(width), DevicePixels(height)),
            )
        };
        assert_eq!(
            place_popup(
                PopupAnchor::Bottom,
                PopupGravity::Bottom,
                NONE,
                device(10, 10, 5, 5),
                point(DevicePixels(0), DevicePixels(0)),
                size(DevicePixels(7), DevicePixels(3)),
                device(0, 0, 1000, 800),
            ),
            device(9, 15, 7, 3)
        );
    }

    #[test]
    fn flips_without_flipping_the_offset() {
        assert_eq!(
            dropdown(
                FLIP_Y,
                rect(100, 700, 80, 20),
                point(0, 4),
                size(200, 300),
                AREA
            ),
            rect(100, 404, 200, 300)
        );
    }

    #[test]
    fn flips_each_axis_on_its_own() {
        assert_eq!(
            dropdown(
                FLIP_X | FLIP_Y,
                rect(950, 700, 40, 20),
                point(0, 0),
                size(200, 300),
                AREA
            ),
            rect(790, 400, 200, 300)
        );
        assert_eq!(
            dropdown(
                FLIP_X | FLIP_Y,
                rect(950, 300, 40, 20),
                point(0, 0),
                size(200, 600),
                AREA
            ),
            rect(790, 320, 200, 600)
        );
    }

    #[test]
    fn slides_when_the_flipped_popup_does_not_fit() {
        assert_eq!(
            dropdown(
                FLIP_Y | SLIDE_Y,
                rect(100, 300, 80, 20),
                point(0, 0),
                size(200, 600),
                AREA
            ),
            rect(100, 200, 200, 600)
        );
    }

    #[test]
    fn slides_the_shorter_distance() {
        assert_eq!(
            dropdown(
                SLIDE_X,
                rect(950, 100, 40, 20),
                point(0, 0),
                size(200, 100),
                AREA
            ),
            rect(800, 120, 200, 100)
        );
        assert_eq!(
            dropdown(
                SLIDE_X,
                rect(0, 100, 10, 10),
                point(-10, 0),
                size(1005, 100),
                AREA
            ),
            rect(-5, 110, 1005, 100)
        );
    }

    #[test]
    fn slides_an_oversized_popup_towards_its_gravity() {
        let place = |anchor, gravity, anchor_rect, offset| {
            place_popup(
                anchor,
                gravity,
                SLIDE_Y,
                anchor_rect,
                offset,
                size(200, 1000),
                AREA,
            )
            .origin
            .y
        };
        assert_eq!(
            place(
                PopupAnchor::TopLeft,
                PopupGravity::BottomRight,
                rect(100, 100, 80, 20),
                point(0, -150)
            ),
            0
        );
        assert_eq!(
            place(
                PopupAnchor::TopLeft,
                PopupGravity::TopRight,
                rect(100, 900, 80, 20),
                point(0, 0)
            ),
            -200
        );
        assert_eq!(
            place(
                PopupAnchor::Left,
                PopupGravity::Right,
                rect(100, 390, 80, 20),
                point(0, 0)
            ),
            0
        );
    }

    #[test]
    fn resizes_to_the_area() {
        assert_eq!(
            dropdown(
                RESIZE_X | RESIZE_Y,
                rect(900, 700, 50, 20),
                point(0, 0),
                size(200, 300),
                AREA
            ),
            rect(900, 720, 100, 80)
        );
        assert_eq!(
            dropdown(
                RESIZE_Y,
                rect(900, 700, 50, 20),
                point(0, 0),
                size(200, 300),
                AREA
            ),
            rect(900, 720, 200, 80)
        );
    }

    #[test]
    fn keeps_the_size_when_resizing_would_leave_nothing() {
        assert_eq!(
            place_popup(
                PopupAnchor::TopRight,
                PopupGravity::BottomRight,
                RESIZE_X | RESIZE_Y,
                rect(950, 700, 50, 20),
                point(0, 0),
                size(200, 300),
                AREA,
            ),
            rect(1000, 700, 200, 300)
        );
    }

    #[test]
    fn clamps_the_anchor_rect_to_the_parent() {
        let clamp = |x: f32, y: f32, width: f32, height: f32| {
            let clamped = clamp_popup_anchor_rect(
                bounds(point(px(x), px(y)), size(px(width), px(height))),
                size(px(800.), px(600.)),
            );
            (
                f32::from(clamped.origin.x),
                f32::from(clamped.origin.y),
                f32::from(clamped.size.width),
                f32::from(clamped.size.height),
            )
        };
        assert_eq!(clamp(300., 200., 40., 20.), (300., 200., 40., 20.));
        assert_eq!(clamp(300., 200., 0., 0.), (300., 200., 1., 1.));
        assert_eq!(clamp(790., 590., 50., 50.), (790., 590., 10., 10.));
        assert_eq!(clamp(-20., -20., 10., 10.), (0., 0., 1., 1.));
        assert_eq!(clamp(900., 100., 0., 0.), (799., 100., 1., 1.));
    }
}
