use std::ops::Range;

use gpui::{FontId, GlyphId, Pixels};
use gpui_util::collections::FxHashMap;

/// Pieces of the lines that Core Text has shaped, for composing other lines. See
/// [`CharInteractions`](crate::char_interactions::CharInteractions) for where a line can be cut.
#[derive(Default)]
pub(crate) struct ShapedPieces {
    by_font: FxHashMap<(FontId, u32), GlyphRanges>,
    glyphs: Vec<PieceGlyph>,
}

type GlyphRanges = FxHashMap<PieceText, Range<u32>>;

/// All pieces are cleared at this limit, so that animated font sizes or unusual text can't use up
/// memory. In one font and size, a few hundred glyphs cover nearly every line of a source file.
const MAX_GLYPHS: usize = 32 * 1024;

/// The pieces shaped so far in one font and size.
pub(crate) struct PiecesInFont<'a> {
    glyph_ranges: &'a GlyphRanges,
    glyphs: &'a [PieceGlyph],
}

/// A glyph, placed where the one before it ends.
#[derive(Clone, Copy)]
pub(crate) struct PieceGlyph {
    pub(crate) id: GlyphId,
    /// Where the glyph's text starts in the piece, in bytes.
    pub(crate) index: u8,
    pub(crate) is_emoji: bool,
    /// In full precision, since Core Text adds up advances before GPUI rounds the positions.
    pub(crate) advance: f64,
}

/// A piece's text, padded with zeros, and its length in the last byte.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct PieceText(u128);

impl PieceText {
    /// Returns `None` if `text` is too long. Long pieces seldom repeat.
    pub(crate) fn new(text: &str) -> Option<Self> {
        const MAX_LEN: usize = size_of::<u128>() - 1;
        let mut bytes = [0; MAX_LEN + 1];
        bytes[..MAX_LEN]
            .get_mut(..text.len())?
            .copy_from_slice(text.as_bytes());
        bytes[MAX_LEN] = text.len() as u8;
        Some(Self(u128::from_ne_bytes(bytes)))
    }
}

impl ShapedPieces {
    pub(crate) fn in_font(&self, font_id: FontId, size: Pixels) -> Option<PiecesInFont<'_>> {
        Some(PiecesInFont {
            glyph_ranges: self.by_font.get(&(font_id, f32::from(size).to_bits()))?,
            glyphs: &self.glyphs,
        })
    }

    /// Does nothing if the piece is already known, since its glyphs are the same in every line.
    pub(crate) fn insert(
        &mut self,
        font_id: FontId,
        size: Pixels,
        text: PieceText,
        glyphs: &[PieceGlyph],
    ) {
        if self.glyphs.len() >= MAX_GLYPHS {
            *self = Self::default();
        }
        self.by_font
            .entry((font_id, f32::from(size).to_bits()))
            .or_default()
            .entry(text)
            .or_insert_with(|| {
                let start = self.glyphs.len() as u32;
                self.glyphs.extend_from_slice(glyphs);
                start..self.glyphs.len() as u32
            });
    }
}

impl<'a> PiecesInFont<'a> {
    pub(crate) fn get(&self, text: PieceText) -> Option<&'a [PieceGlyph]> {
        let range = self.glyph_ranges.get(&text)?;
        self.glyphs.get(range.start as usize..range.end as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_GLYPHS, PieceGlyph, PieceText, ShapedPieces};
    use gpui::{FontId, GlyphId, px};

    #[test]
    fn piece_texts_differ_when_the_text_does() {
        let texts = [
            "",
            "\0",
            "a",
            "a\0",
            "a\0\0",
            "\0a",
            "ab",
            "fifteen letters",
        ];
        for (ix, text) in texts.iter().enumerate() {
            assert!(PieceText::new(text).is_some(), "{text:?}");
            for other in &texts[ix + 1..] {
                assert_ne!(PieceText::new(text), PieceText::new(other));
            }
        }
        assert_eq!(PieceText::new("sixteen letters."), None);
    }

    #[test]
    fn pieces_are_cleared_at_the_limit() {
        let font_id = FontId(0);
        let text = PieceText::new("a").unwrap();
        let glyph = PieceGlyph {
            id: GlyphId(1),
            index: 0,
            is_emoji: false,
            advance: 7.,
        };
        let mut pieces = ShapedPieces::default();
        // One piece at each of many sizes, as in an animation.
        for size in 0..=MAX_GLYPHS {
            pieces.insert(font_id, px(size as f32), text, &[glyph]);
        }
        let is_known = |size: usize| {
            let pieces = pieces.in_font(font_id, px(size as f32));
            pieces.is_some_and(|pieces| pieces.get(text).is_some())
        };
        assert!(is_known(MAX_GLYPHS));
        assert!(!is_known(0));
        assert_eq!(pieces.glyphs.len(), 1);
    }
}
