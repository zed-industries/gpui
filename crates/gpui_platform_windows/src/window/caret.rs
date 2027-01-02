use std::cell::Cell;

use gpui::{Bounds, DevicePixels, FocusId, Pixels, Size};
use gpui_util::ResultExt;
use windows::{
    Win32::{
        Foundation::HWND,
        Graphics::Gdi::{CreateBitmap, HBITMAP},
        System::Threading::GetCurrentThreadId,
        UI::{
            Accessibility::NotifyWinEvent,
            WindowsAndMessaging::{
                CHILDID_SELF, CreateCaret, DestroyCaret, EVENT_OBJECT_LOCATIONCHANGE,
                GUITHREADINFO, GetGUIThreadInfo, OBJID_CARET, SetCaretPos, ShowCaret,
            },
        },
    },
    core::Owned,
};

/// Stack-backed zero buffer for 1-bpp monochrome caret bitmaps up to 16x256 px,
/// avoiding heap allocation on the common path.
static INVISIBLE_CARET_BITS: [u8; 512] = [0; 512];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CaretRect {
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) width: i32,
    pub(super) height: i32,
}

/// Converts logical GPUI caret bounds to physical client coordinates for Win32 caret APIs.
///
/// Returns `None` if any coordinate is non-finite or the caret lies outside the
/// window's client viewport (for example, scrolled out of view).
pub(super) fn physical_caret_rect(
    bounds: Bounds<Pixels>,
    scale_factor: f32,
    client_size: Size<DevicePixels>,
) -> Option<CaretRect> {
    let cw = client_size.width.0;
    let ch = client_size.height.0;
    if cw <= 0 || ch <= 0 {
        return None;
    }
    let ox = bounds.origin.x.as_f32();
    let oy = bounds.origin.y.as_f32();
    let sw = bounds.size.width.as_f32();
    let sh = bounds.size.height.as_f32();
    if !scale_factor.is_finite()
        || scale_factor <= 0.0
        || !ox.is_finite()
        || !oy.is_finite()
        || !sw.is_finite()
        || !sh.is_finite()
    {
        return None;
    }

    let x = (f64::from(ox) * f64::from(scale_factor)).round();
    let y = (f64::from(oy) * f64::from(scale_factor)).round();
    let w = (f64::from(sw) * f64::from(scale_factor))
        .round()
        .clamp(1.0, f64::from(cw));
    let h = (f64::from(sh) * f64::from(scale_factor))
        .round()
        .clamp(2.0, f64::from(ch.max(2)));

    let in_viewport = x + w > 0.0 && x <= f64::from(cw) && y + h > 0.0 && y <= f64::from(ch);
    if !in_viewport {
        return None;
    }

    Some(CaretRect {
        x: x as i32,
        y: y as i32,
        width: w as i32,
        height: h as i32,
    })
}

/// Creates a 1-bpp all-zero monochrome GDI bitmap for `CreateCaret`.
///
/// Windows paints monochrome caret bitmaps with `SRCINVERT` (XOR), so all-zero
/// bits leave every destination pixel unchanged on both DirectComposition and
/// non-DirectComposition surfaces while allowing `ShowCaret` to activate native
/// `oleacc.dll` `OBJID_CARET` support and standard WinEvents without custom COM.
fn create_invisible_caret_bitmap(width: i32, height: i32) -> Option<Owned<HBITMAP>> {
    let w = usize::try_from(width).ok().filter(|&v| v > 0)?;
    let h = usize::try_from(height).ok().filter(|&v| v > 0)?;
    // `CreateBitmap` requires WORD-aligned (2-byte) scanlines for 1-bpp bitmaps.
    let stride = w.div_ceil(16).checked_mul(2)?;
    let byte_len = stride.checked_mul(h)?;

    let heap_bits;
    let bits = if byte_len <= INVISIBLE_CARET_BITS.len() {
        INVISIBLE_CARET_BITS.as_slice()
    } else {
        heap_bits = vec![0u8; byte_len];
        heap_bits.as_slice()
    };

    // SAFETY: `bits` contains at least `stride * h` zeroed bytes matching the
    // WORD-aligned 1-bpp monochrome layout expected by `CreateBitmap`, and a
    // valid returned `HBITMAP` is uniquely owned until dropped after `DestroyCaret`
    // or a replacement `CreateCaret`.
    unsafe {
        let handle = CreateBitmap(width, height, 1, 1, Some(bits.as_ptr().cast()));
        (!handle.is_invalid()).then(|| Owned::new(handle))
    }
}

/// Manages the Win32 system caret and its sync scheduling state for a single GPUI window.
///
/// Uses an invisible all-zero monochrome bitmap with `ShowCaret` so `GetGUIThreadInfo`,
/// native `oleacc.dll` MSAA (`OBJID_CARET`), Windows Magnifier, and screen readers
/// all observe accurate caret bounds and standard WinEvents without painting a native
/// blinking bar over GPUI's rendered cursor or intercepting `WM_GETOBJECT`.
pub(super) struct SystemCaret {
    rect: Cell<Option<CaretRect>>,
    bitmap: Cell<Option<Owned<HBITMAP>>>,
    dirty: Cell<bool>,
    sync_scheduled: Cell<bool>,
    in_draw: Cell<bool>,
    last_focus_id: Cell<Option<FocusId>>,
}

impl Default for SystemCaret {
    fn default() -> Self {
        Self {
            rect: Cell::new(None),
            bitmap: Cell::new(None),
            dirty: Cell::new(true),
            sync_scheduled: Cell::new(false),
            in_draw: Cell::new(false),
            last_focus_id: Cell::new(None),
        }
    }
}

impl SystemCaret {
    pub(super) fn mark_dirty(&self) {
        self.dirty.set(true);
    }

    pub(super) fn take_dirty(&self) -> bool {
        self.dirty.replace(false)
    }

    pub(super) fn clear_dirty(&self) {
        self.dirty.set(false);
    }

    pub(super) fn enter_draw(&self) -> impl Drop + '_ {
        self.in_draw.set(true);
        gpui_util::defer(|| self.in_draw.set(false))
    }

    pub(super) fn is_in_draw(&self) -> bool {
        self.in_draw.get()
    }

    pub(super) fn begin_sync(&self) -> bool {
        !self.sync_scheduled.replace(true)
    }

    pub(super) fn finish_sync(&self) {
        self.sync_scheduled.set(false);
    }

    #[cfg(test)]
    pub(super) fn is_sync_scheduled(&self) -> bool {
        self.sync_scheduled.get()
    }

    pub(super) fn note_focus_id(&self, focus_id: Option<FocusId>) {
        if self.last_focus_id.replace(focus_id) != focus_id {
            self.dirty.set(true);
        }
    }

    pub(super) fn clear_focus_id(&self) {
        self.last_focus_id.set(None);
    }

    pub(super) fn update(&self, hwnd: HWND, rect: CaretRect) {
        let prev = self.rect.get();
        let owns_caret = prev.is_some() && owns_system_caret(hwnd);
        if prev == Some(rect) && owns_caret {
            return;
        }

        let size_changed = prev.is_none_or(|p| p.width != rect.width || p.height != rect.height);

        if !owns_caret || size_changed {
            // Never fall back to `HBITMAP(None)` + `ShowCaret`, which would draw a visible XOR bar.
            let Some(next_bitmap) = create_invisible_caret_bitmap(rect.width, rect.height) else {
                self.clear(hwnd);
                return;
            };
            // SAFETY: `hwnd` is the live focused window on this UI thread, and
            // `next_bitmap` remains alive in `self.bitmap` until replaced or cleared.
            if unsafe { CreateCaret(hwnd, Some(*next_bitmap), 0, 0) }
                .log_err()
                .is_none()
            {
                self.clear(hwnd);
                return;
            }
            // Replace only after `CreateCaret` succeeds so the previous bitmap outlives
            // Windows' use of it.
            self.bitmap.set(Some(next_bitmap));
            self.rect.set(Some(rect));
            // SAFETY: `hwnd` now owns this UI thread's Win32 system caret.
            unsafe {
                SetCaretPos(rect.x, rect.y).log_err();
                ShowCaret(Some(hwnd)).log_err();
            }
        } else {
            self.rect.set(Some(rect));
            // SAFETY: Verified above that `hwnd` owns this thread's Win32 system caret.
            unsafe { SetCaretPos(rect.x, rect.y) }.log_err();
        }
    }

    pub(super) fn clear(&self, hwnd: HWND) {
        self.dirty.set(false);
        if self.rect.replace(None).is_some() {
            if owns_system_caret(hwnd) {
                // SAFETY: Verified this thread's system caret is still owned by `hwnd`;
                // `DestroyCaret` releases the bitmap reference before `self.bitmap` drops.
                unsafe { DestroyCaret() }.log_err();
            }
            self.bitmap.take();
        }
    }

    pub(super) fn notify_window_moved(&self, hwnd: HWND) {
        if self.rect.get().is_some() && owns_system_caret(hwnd) {
            // SAFETY: `hwnd` is live on this UI thread and owns the Win32 system caret;
            // moving the window changes the caret's screen location without changing its
            // client-relative position.
            unsafe {
                NotifyWinEvent(
                    EVENT_OBJECT_LOCATIONCHANGE,
                    hwnd,
                    OBJID_CARET.0,
                    CHILDID_SELF as i32,
                );
            }
        }
    }
}

fn owns_system_caret(handle: HWND) -> bool {
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: Queries the current UI thread's Win32 caret ownership into a valid stack struct.
    unsafe { GetGUIThreadInfo(GetCurrentThreadId(), &mut info).is_ok() && info.hwndCaret == handle }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size};

    #[test]
    fn physical_caret_rect_scales_and_clamps_minimum_dimensions() {
        let viewport = size(DevicePixels(800), DevicePixels(600));
        let rect = physical_caret_rect(
            Bounds::new(point(px(10.4), px(20.6)), size(px(0.0), px(22.0))),
            1.5,
            viewport,
        )
        .expect("in-viewport caret");
        assert_eq!(rect.x, 16);
        assert_eq!(rect.y, 31);
        assert_eq!(rect.width, 1);
        assert_eq!(rect.height, 33);

        // Extremely large finite dimensions clamp to the viewport without overflowing `i32`.
        let clamped = physical_caret_rect(
            Bounds::new(point(px(10.0), px(20.0)), size(px(1e10), px(1e10))),
            1.0,
            viewport,
        )
        .expect("clamped caret");
        assert_eq!(clamped.width, 800);
        assert_eq!(clamped.height, 600);
    }

    #[test]
    fn physical_caret_rect_rejects_non_finite_and_offscreen_bounds() {
        let viewport = size(DevicePixels(400), DevicePixels(300));
        for bounds in [
            Bounds::new(point(px(f32::NAN), px(10.0)), size(px(2.0), px(20.0))),
            Bounds::new(point(px(10.0), px(f32::INFINITY)), size(px(2.0), px(20.0))),
            Bounds::new(point(px(f32::MAX), px(10.0)), size(px(2.0), px(20.0))),
            Bounds::new(point(px(-f32::MAX), px(10.0)), size(px(2.0), px(20.0))),
            Bounds::new(point(px(10.0), px(-40.0)), size(px(2.0), px(20.0))),
            Bounds::new(point(px(405.0), px(10.0)), size(px(10.0), px(20.0))),
            Bounds::new(point(px(500.0), px(10.0)), size(px(2.0), px(20.0))),
        ] {
            assert!(physical_caret_rect(bounds, 1.0, viewport).is_none());
        }
    }

    #[test]
    fn invisible_caret_bitmap_handles_stack_and_heap_sizes() {
        assert!(create_invisible_caret_bitmap(0, 20).is_none());
        assert!(create_invisible_caret_bitmap(2, 0).is_none());
        assert!(create_invisible_caret_bitmap(1, 24).is_some());
        assert!(create_invisible_caret_bitmap(64, 128).is_some());
    }

    #[test]
    fn invisible_caret_bitmap_is_noop_under_srcinvert() {
        use windows::Win32::{
            Foundation::COLORREF,
            Graphics::Gdi::{
                BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
                GetPixel, ReleaseDC, SRCINVERT, SelectObject, SetPixel,
            },
        };

        let bitmap = create_invisible_caret_bitmap(4, 16).expect("caret bitmap");
        // SAFETY: Allocates temporary in-memory DCs and bitmaps for GDI pixel verification
        // and releases every handle before returning.
        unsafe {
            let screen_dc = GetDC(None);
            assert!(!screen_dc.is_invalid());
            let dst_dc = CreateCompatibleDC(Some(screen_dc));
            let src_dc = CreateCompatibleDC(Some(screen_dc));
            let dst_bmp = CreateCompatibleBitmap(screen_dc, 4, 16);
            let _ = ReleaseDC(None, screen_dc);
            assert!(!dst_dc.is_invalid() && !src_dc.is_invalid() && !dst_bmp.is_invalid());

            let old_dst = SelectObject(dst_dc, dst_bmp.into());
            let old_src = SelectObject(src_dc, (*bitmap).into());

            let colors = [
                COLORREF(0x0000_0000),
                COLORREF(0x00FF_FFFF),
                COLORREF(0x00E1_6941),
            ];
            for (y, color) in colors.into_iter().enumerate() {
                for x in 0..4 {
                    SetPixel(dst_dc, x, y as i32, color);
                }
            }

            BitBlt(dst_dc, 0, 0, 4, 16, Some(src_dc), 0, 0, SRCINVERT).unwrap();

            for (y, expected) in colors.into_iter().enumerate() {
                for x in 0..4 {
                    assert_eq!(GetPixel(dst_dc, x, y as i32), expected);
                }
            }

            let _ = SelectObject(src_dc, old_src);
            let _ = SelectObject(dst_dc, old_dst);
            let _ = DeleteObject(dst_bmp.into());
            let _ = DeleteDC(src_dc);
            let _ = DeleteDC(dst_dc);
        }
    }
}
