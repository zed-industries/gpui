//! Text shaping behavior that every platform's text system must share.
//!
//! These tests run against [`gpui_platform::current_text_system`]: CoreText on macOS,
//! DirectWrite on Windows and cosmic-text on Linux. They load only fonts bundled in the
//! repository, because system fonts differ between machines.

use anyhow::{Context as _, Result};
use gpui::{
    Font, FontId, FontRun, FontWeight, LineLayout, Pixels, PlatformTextSystem, RenderGlyphParams,
    SharedString, TextRun, TextSystem, WindowTextSystem, font, px,
};
use std::{borrow::Cow, sync::Arc};

const VARIABLE_FONT: &[u8] = include_bytes!("../../gpui/test_fonts/GpuiTestVariable.ttf");
const IBM_PLEX: &[u8] =
    include_bytes!("../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf");

/// Every character with Bidi_Class=B, which starts a new bidirectional paragraph.
const PARAGRAPH_SEPARATORS: &[char] = &[
    '\u{000a}', '\u{000d}', '\u{001c}', '\u{001d}', '\u{001e}', '\u{0085}', '\u{2029}',
];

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

#[test]
fn combining_marks_are_positioned_over_their_base() -> Result<()> {
    let text_system = text_system_with_ibm_plex()?;
    let layout = layout_text(&*text_system, "v\u{0304}v")?;
    let glyphs = layout
        .runs
        .iter()
        .flat_map(|run| run.glyphs.iter())
        .collect::<Vec<_>>();
    assert_eq!(glyphs.len(), 3);
    let base = glyphs[0].position;
    let mark = glyphs[1].position;
    let next = glyphs[2].position;
    assert!(mark.x > base.x);
    assert!(
        mark.x < next.x,
        "combining mark positioned after its base: mark.x={:?}, next.x={:?}",
        mark.x,
        next.x
    );
    Ok(())
}

/// Mixed-direction text reaching the shaper through `shape_text`, which only splits lines on
/// `\n`, once crashed cosmic-text.
#[test]
fn shape_text_with_mixed_direction_paragraphs() -> Result<()> {
    let text_system = Arc::new(TextSystem::new(text_system_with_ibm_plex()?));
    let window_text_system = WindowTextSystem::new(text_system);

    let text: SharedString = "first line\n\u{05d0}\u{001c}A".into();
    let runs = [TextRun {
        len: text.len(),
        font: font("IBM Plex Sans"),
        ..Default::default()
    }];

    let lines = window_text_system.shape_text(text, px(14.), &runs, None, None)?;

    assert_eq!(lines.len(), 2);
    assert_eq!(lines[1].len(), "\u{05d0}\u{001c}A".len());
    assert!(lines[1].width() > Pixels::ZERO);
    Ok(())
}

#[test]
fn layout_line_with_mixed_direction_paragraphs() -> Result<()> {
    let text_system = text_system_with_ibm_plex()?;

    for separator in PARAGRAPH_SEPARATORS {
        for text in [
            format!("\u{05d0}{separator}A"),
            format!("A{separator}\u{05d0}"),
        ] {
            let layout = layout_text(&*text_system, &text)?;

            assert_eq!(layout.len, text.len(), "{text:?}");
            assert!(layout.width > Pixels::ZERO, "{text:?}");
            assert!(
                layout.runs.iter().any(|run| !run.glyphs.is_empty()),
                "{text:?}"
            );
        }
    }

    Ok(())
}

#[test]
fn layout_line_with_separators_at_line_edges() -> Result<()> {
    let text_system = text_system_with_ibm_plex()?;

    for text in [
        "\u{001c}",
        "\u{001c}\u{001c}",
        "\u{001c}\u{05d0}",
        "\u{05d0}\u{001c}",
        "\u{05d0}\u{001c}\u{001c}A",
        "\u{001c}\u{05d0}\u{001c}A\u{001c}",
    ] {
        let layout = layout_text(&*text_system, text)?;
        assert_eq!(layout.len, text.len(), "{text:?}");
    }

    Ok(())
}

/// Glyph indices must stay absolute and positions ordered across paragraph boundaries, otherwise
/// cursor placement and hit testing desync. Uses single-direction text so visual order matches
/// logical order.
#[test]
fn layout_line_keeps_indices_and_positions_ordered_across_paragraphs() -> Result<()> {
    let text_system = text_system_with_ibm_plex()?;
    let text = "ab\u{001c}cd\u{2029}ef";
    let layout = layout_text(&*text_system, text)?;

    let glyphs: Vec<_> = layout.runs.iter().flat_map(|run| &run.glyphs).collect();
    assert!(!glyphs.is_empty());

    for glyph in &glyphs {
        assert!(glyph.index < text.len(), "{:?}", glyph.index);
        assert!(text.is_char_boundary(glyph.index), "{:?}", glyph.index);
    }
    for pair in glyphs.windows(2) {
        assert!(pair[0].index < pair[1].index);
        assert!(pair[0].position.x <= pair[1].position.x);
    }

    // Every paragraph contributes width, so the whole line is wider than its leading paragraph
    // alone.
    assert!(layout.width > layout_text(&*text_system, "ab")?.width);
    Ok(())
}

/// A font run boundary that does not line up with a paragraph boundary must still be laid out.
#[test]
fn layout_line_with_font_run_straddling_a_separator() -> Result<()> {
    let text_system = text_system_with_ibm_plex()?;
    let font_id = text_system.font_id(&font("IBM Plex Sans"))?;
    let text = "ab\u{001c}\u{05d0}\u{05d1}";

    // The run boundary falls inside the trailing right-to-left paragraph.
    let runs = [
        FontRun {
            len: "ab\u{001c}\u{05d0}".len(),
            font_id,
        },
        FontRun {
            len: "\u{05d1}".len(),
            font_id,
        },
    ];
    let layout = text_system.layout_line(text, px(14.), &runs);

    assert_eq!(layout.len, text.len());
    assert!(layout.width > Pixels::ZERO);
    Ok(())
}

fn text_system_with_ibm_plex() -> Result<Arc<dyn PlatformTextSystem>> {
    let text_system = gpui_platform::current_text_system();
    text_system.add_fonts(vec![Cow::Borrowed(IBM_PLEX)])?;
    Ok(text_system)
}

/// Lays `text` out in a single IBM Plex Sans run at 14px.
fn layout_text(text_system: &dyn PlatformTextSystem, text: &str) -> Result<LineLayout> {
    let font_id = text_system.font_id(&font("IBM Plex Sans"))?;
    let runs = [FontRun {
        len: text.len(),
        font_id,
    }];
    Ok(text_system.layout_line(text, px(14.), &runs))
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
