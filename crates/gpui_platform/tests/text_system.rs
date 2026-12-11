//! Text shaping behavior that every platform's text system must share.
//!
//! These tests run against [`gpui_platform::current_text_system`]: CoreText on macOS,
//! DirectWrite on Windows and cosmic-text on Linux. They load only fonts bundled in the
//! repository, because system fonts differ between machines.

use anyhow::{Context as _, Result};
use gpui::{Font, FontId, FontRun, FontWeight, PlatformTextSystem, RenderGlyphParams, font, px};
use std::borrow::Cow;

const VARIABLE_FONT: &[u8] = include_bytes!("../../gpui/test_fonts/GpuiTestVariable.ttf");

#[test]
fn variable_font_draws_bold_with_its_bold_instance() -> Result<()> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![Cow::Borrowed(VARIABLE_FONT)])?;
    let family = "GpuiTestVariable";
    let regular = text_system.font_id(&font(family))?;
    let bold = text_system.font_id(&Font {
        weight: FontWeight::BOLD,
        ..font(family)
    })?;
    assert_ne!(regular, bold);

    let (regular_width, bold_width) = (
        ink_width(&*text_system, regular, 'l')?,
        ink_width(&*text_system, bold, 'l')?,
    );
    assert!(
        bold_width > regular_width,
        "bold stem {bold_width} should be wider than regular stem {regular_width}"
    );

    let layout = text_system.layout_line(
        "thin bold",
        px(16.),
        &[
            FontRun {
                font_id: regular,
                len: 5,
            },
            FontRun {
                font_id: bold,
                len: 4,
            },
        ],
    );
    let font_ids = layout
        .runs
        .iter()
        .flat_map(|run| run.glyphs.iter().map(|_| run.font_id))
        .collect::<Vec<_>>();
    assert_eq!(font_ids[..5], [regular; 5]);
    assert_eq!(font_ids[5..], [bold; 4]);
    Ok(())
}

/// The width of the ink `character` draws at 64px.
fn ink_width(
    text_system: &dyn PlatformTextSystem,
    font_id: FontId,
    character: char,
) -> Result<i32> {
    let glyph_id = text_system
        .glyph_for_char(font_id, character)
        .with_context(|| format!("no glyph for {character:?}"))?;
    let bounds = text_system.glyph_raster_bounds(&RenderGlyphParams {
        font_id,
        glyph_id,
        font_size: px(64.),
        subpixel_variant: Default::default(),
        scale_factor: 1.,
        is_emoji: false,
        subpixel_rendering: false,
        dilation: 0,
    })?;
    Ok(bounds.size.width.0)
}
