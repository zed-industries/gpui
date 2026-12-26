use std::ptr;

use anyhow::{Context as _, Result};
use gpui::{CursorBitmap, CursorImage};
use objc2::{AnyThread as _, rc::Retained};
use objc2_app_kit::{
    NSBitmapFormat, NSBitmapImageRep, NSCalibratedRGBColorSpace, NSColorSpace, NSCursor, NSImage,
};
use objc2_foundation::{NSPoint, NSSize};

const BACKING_SCALE_FACTORS: [f32; 2] = [1., 2.];

pub(crate) fn image_cursor(image: &CursorImage) -> Result<Retained<NSCursor>> {
    let size = image.size();
    let size = NSSize::new(size.width.as_f32().into(), size.height.as_f32().into());
    let native_image = NSImage::initWithSize(NSImage::alloc(), size);
    for scale_factor in BACKING_SCALE_FACTORS {
        let representation = bitmap_representation(&image.rasterize(scale_factor)?)?;
        representation.setSize(size);
        native_image.addRepresentation(&representation);
    }
    let hotspot = NSPoint::new(
        image.hotspot.x.as_f32().into(),
        image.hotspot.y.as_f32().into(),
    );
    Ok(NSCursor::initWithImage_hotSpot(
        NSCursor::alloc(),
        &native_image,
        hotspot,
    ))
}

fn bitmap_representation(bitmap: &CursorBitmap) -> Result<Retained<NSBitmapImageRep>> {
    let size = bitmap.image.size();
    let (width, height) = (size.width.0 as isize, size.height.0 as isize);
    // SAFETY: Null planes make AppKit allocate the pixels, and the color space name is
    // a constant that AppKit provides.
    let representation = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            ptr::null_mut(),
            width,
            height,
            8,
            4,
            true,
            false,
            NSCalibratedRGBColorSpace,
            NSBitmapFormat::AlphaNonpremultiplied,
            width * 4,
            32,
        )
    }
    .context("failed to allocate a cursor bitmap")?;
    let pixels = representation.bitmapData().cast::<[u8; 4]>();
    anyhow::ensure!(!pixels.is_null(), "cursor bitmap has no pixels");
    for (index, [b, g, r, a]) in bitmap.image.pixels().iter().enumerate() {
        // SAFETY: AppKit allocated `width * height` tightly packed four-byte pixels.
        unsafe { pixels.add(index).write([*r, *g, *b, *a]) };
    }
    representation
        .bitmapImageRepByRetaggingWithColorSpace(&NSColorSpace::sRGBColorSpace())
        .context("failed to tag a cursor bitmap as sRGB")
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{ImageFrame, RenderImage, point, px};
    use std::{slice, sync::Arc, time::Duration};

    #[test]
    fn image_cursors_keep_their_pixels_and_hotspot() {
        let pixels = vec![200, 100, 50, 255, 0, 0, 255, 128];
        let frame = ImageFrame::from_bgra(2, 1, pixels, Duration::ZERO).unwrap();
        let image = CursorImage {
            image: Arc::new(RenderImage::from_frames([frame])),
            hotspot: point(px(1.), px(0.)),
        };

        let representation = bitmap_representation(&image.rasterize(1.).unwrap()).unwrap();
        // SAFETY: The representation is live and holds two four-byte pixels.
        let pixels = unsafe { slice::from_raw_parts(representation.bitmapData(), 8) };
        assert_eq!(pixels, [50, 100, 200, 255, 255, 0, 0, 128]);

        let cursor = image_cursor(&image).unwrap();
        assert_eq!(cursor.hotSpot(), NSPoint::new(1., 0.));
        assert_eq!(cursor.image().size(), NSSize::new(2., 1.));
    }
}
