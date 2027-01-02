use crate::{
    App, Bounds, DevicePixels, Half, Hsla, LineLayout, Pixels, PlacedLine, Point,
    RenderGlyphParams, Result, ShapedGlyph, ShapedRun, SharedString, StrikethroughStyle, TextAlign,
    TextDirection, UnderlineStyle, Window, WrapAffinity, WrappedLineLayout, black, fill, point, px,
    size, underline_y_offset,
};
use derive_more::{Deref, DerefMut};
use smallvec::{SmallVec, smallvec};
use std::{ops::Range, sync::Arc};
use unicode_bidi::{BidiInfo, Level};
use unicode_segmentation::UnicodeSegmentation as _;

/// Pre-computed glyph data for efficient painting without per-glyph cache lookups.
///
/// This is produced by `ShapedLine::compute_glyph_raster_data` during prepaint
/// and consumed by `ShapedLine::paint_with_raster_data` during paint.
#[derive(Clone, Debug)]
pub struct GlyphRasterData {
    /// The raster bounds for each glyph, in paint order.
    pub bounds: Vec<Bounds<DevicePixels>>,
    /// The render params for each glyph (needed for sprite atlas lookup).
    pub params: Vec<RenderGlyphParams>,
}

/// Set the text decoration for a run of text.
#[derive(Debug, Clone)]
pub struct DecorationRun {
    /// The length of the run in utf-8 bytes.
    pub len: u32,

    /// The color for this run
    pub color: Hsla,

    /// The background color for this run
    pub background_color: Option<Hsla>,

    /// The underline style for this run
    pub underline: Option<UnderlineStyle>,

    /// The strikethrough style for this run
    pub strikethrough: Option<StrikethroughStyle>,
}

/// A line of text that has been shaped and decorated.
#[derive(Clone, Default, Debug, Deref, DerefMut)]
pub struct ShapedLine {
    #[deref]
    #[deref_mut]
    pub(crate) layout: Arc<LineLayout>,
    /// The text that was shaped for this line.
    pub text: SharedString,
    pub(crate) decoration_runs: SmallVec<[DecorationRun; 32]>,
}

impl ShapedLine {
    /// Returns a forward-only cursor for this shaped line.
    pub fn cursor(&self) -> ShapedLineCursor<'_> {
        assert_eq!(
            self.len(),
            self.text.len(),
            "cannot split a shaped line with an adjusted length"
        );
        let byte_ordered = self.layout.is_byte_ordered();
        ShapedLineCursor {
            line: self,
            unordered_remainder: (!byte_ordered).then(|| self.clone()),
            byte_index: 0,
            run_index: 0,
            glyph_index: 0,
            decoration_index: 0,
            decoration_offset: 0,
            x_offset: px(0.),
        }
    }

    /// The length of the line in utf-8 bytes.
    pub fn len(&self) -> usize {
        self.layout.len
    }

    /// The width of the shaped line in pixels.
    ///
    /// This is the glyph advance width computed by the text shaping system and is useful for
    /// incrementally advancing a "pen" when painting multiple fragments on the same row.
    pub fn width(&self) -> Pixels {
        self.layout.width
    }

    /// Override the len, useful if you're rendering text a
    /// as text b (e.g. rendering invisibles).
    pub fn with_len(mut self, len: usize) -> Self {
        let layout = self.layout.as_ref();
        self.layout = Arc::new(LineLayout {
            font_size: layout.font_size,
            width: layout.width,
            ascent: layout.ascent,
            descent: layout.descent,
            runs: layout.runs.clone(),
            len,
        });
        self
    }

    /// Returns the caret's visual x coordinate for a UTF-8 byte boundary.
    ///
    /// In right-to-left runs, logical byte order is opposite visual order. A
    /// ligature spanning multiple graphemes is divided evenly between them.
    pub fn caret_x_for_index(&self, index: usize) -> Pixels {
        let Some(cells) = self.bidi_cells() else {
            return self.x_for_index(index);
        };
        if let Some(cell) = cells.iter().find(|cell| cell.bytes.contains(&index)) {
            return cell.leading_x();
        }
        cells
            .iter()
            .max_by_key(|cell| cell.bytes.end)
            .map_or(Pixels::ZERO, BidiCell::trailing_x)
    }

    /// Returns the next grapheme caret stop in visual order.
    ///
    /// `toward_right` follows increasing screen-space x. For mixed-direction
    /// text, a byte boundary can have two visual positions; callers that need
    /// to preserve that distinction must also track caret affinity.
    pub fn visual_neighbor_index(&self, index: usize, toward_right: bool) -> usize {
        if let Some((neighbor, _)) =
            self.visual_neighbor_for_caret(index, self.caret_x_for_index(index), toward_right)
        {
            return neighbor;
        }
        if self.bidi_cells().is_some() {
            return index;
        }
        let mut boundaries = self.text.grapheme_indices(true).map(|(start, _)| start);
        if toward_right {
            boundaries
                .chain(std::iter::once(self.text.len()))
                .find(|&boundary| boundary > index)
                .unwrap_or(index)
        } else {
            boundaries
                .rfind(|&boundary| boundary < index)
                .unwrap_or(index)
        }
    }

    /// Returns the byte boundary and visual x coordinate of the caret closest to `x`.
    ///
    /// Use this instead of `closest_index_for_x` for text that may be right-to-left.
    pub fn closest_caret_stop_for_x(&self, x: Pixels) -> (usize, Pixels) {
        let Some(cells) = self.bidi_cells() else {
            let index = self.layout.closest_index_for_x(x);
            return (index, self.x_for_index(index));
        };
        let distance = |cell: &BidiCell| {
            if x < cell.x.start {
                cell.x.start - x
            } else {
                (x - cell.x.end).max(Pixels::ZERO)
            }
        };
        let Some(cell) = cells.iter().min_by(|a, b| {
            distance(a)
                .partial_cmp(&distance(b))
                .unwrap_or(std::cmp::Ordering::Equal)
        }) else {
            return (0, Pixels::ZERO);
        };
        if (x - cell.leading_x()).abs() <= (x - cell.trailing_x()).abs() {
            (cell.bytes.start, cell.leading_x())
        } else {
            (cell.bytes.end, cell.trailing_x())
        }
    }

    /// Returns the byte boundary whose caret is closest to `x`.
    pub fn closest_caret_index_for_x(&self, x: Pixels) -> usize {
        self.closest_caret_stop_for_x(x).0
    }

    /// Returns the next visual caret stop from an explicit (byte index, x) position.
    ///
    /// Keeping the x coordinate is important at bidirectional run boundaries, where
    /// one logical byte boundary can have distinct visual positions. Returns `None`
    /// for lines without right-to-left text or when the current stop cannot be resolved.
    pub fn visual_neighbor_for_caret(
        &self,
        index: usize,
        current_x: Pixels,
        toward_right: bool,
    ) -> Option<(usize, Pixels)> {
        let cells = self.bidi_cells()?;
        let mut stops: Vec<(Pixels, usize)> = cells
            .iter()
            .flat_map(|cell| {
                [
                    (cell.leading_x(), cell.bytes.start),
                    (cell.trailing_x(), cell.bytes.end),
                ]
            })
            .collect();
        stops.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

        stops.dedup();
        let current = stops
            .iter()
            .position(|(x, stop)| *stop == index && *x == current_x)?;
        if toward_right {
            stops.get(current + 1).map(|(x, index)| (*index, *x))
        } else {
            current
                .checked_sub(1)
                .and_then(|previous| stops.get(previous))
                .map(|(x, index)| (*index, *x))
        }
    }

    /// Returns the logical byte range of the grapheme adjacent to a visual caret.
    ///
    /// Affinity-only transitions at a bidi run boundary are skipped, so the range
    /// always covers one adjacent grapheme rather than an entire directional run.
    /// Returns `None` for lines without RTL text or when no adjacent grapheme exists.
    pub fn adjacent_grapheme_range_for_caret(
        &self,
        index: usize,
        current_x: Pixels,
        toward_right: bool,
    ) -> Option<Range<usize>> {
        let mut caret = (index, current_x);
        loop {
            let next = self.visual_neighbor_for_caret(caret.0, caret.1, toward_right)?;
            if next.0 != caret.0 && next.1 != caret.1 {
                return Some(next.0.min(caret.0)..next.0.max(caret.0));
            }
            caret = next;
        }
    }

    /// One visual cluster per grapheme, or `None` for lines with no right-to-left text.
    fn bidi_cells(&self) -> Option<Vec<BidiCell>> {
        let clusters = self.bidi_clusters()?;
        let levels = line_bidi_levels(&self.text);
        let mut cells = Vec::new();
        let mut hidden_start = None;
        for cluster in clusters {
            let text = self.text.get(cluster.bytes.clone())?;
            let graphemes: Vec<(usize, &str)> = text
                .grapheme_indices(true)
                .filter(|(_, grapheme)| !grapheme.chars().all(is_invisible_format))
                .collect();
            if graphemes.is_empty() {
                hidden_start.get_or_insert(cluster.bytes.start);
                continue;
            }
            let rtl = graphemes
                .first()
                .and_then(|(offset, _)| levels.get(cluster.bytes.start + offset))
                .is_some_and(|level| level.is_rtl());
            let advance = (cluster.x.end - cluster.x.start) / graphemes.len() as f32;
            for ix in 0..graphemes.len() {
                let own_start = if ix == 0 {
                    cluster.bytes.start
                } else {
                    cluster.bytes.start + graphemes[ix].0
                };
                let end = graphemes
                    .get(ix + 1)
                    .map_or(cluster.bytes.end, |(offset, _)| {
                        cluster.bytes.start + offset
                    });
                let x = if rtl {
                    cluster.x.end - advance * (ix + 1) as f32
                } else {
                    cluster.x.start + advance * ix as f32
                };
                cells.push(BidiCell {
                    bytes: hidden_start.take().unwrap_or(own_start)..end,
                    x: x..x + advance,
                    rtl,
                });
            }
        }
        if hidden_start.is_some()
            && let Some(last) = cells.last_mut()
        {
            last.bytes.end = self.len();
        }
        Some(cells)
    }

    /// Returns shaped clusters in visual order, preserving shaping order when
    /// multiple clusters share the same x coordinate.
    fn bidi_clusters(&self) -> Option<Vec<BidiCluster>> {
        if self.len() != self.text.len() || self.text.is_ascii() {
            return None;
        }
        let levels = line_bidi_levels(&self.text);
        if !levels.iter().any(|level| level.is_rtl()) {
            return None;
        }

        let mut starts = Vec::new();
        for glyph in self.grapheme_start_glyphs() {
            if !starts.contains(&glyph.index) {
                starts.push(glyph.index);
            }
        }
        // Use the layout's canonical caret anchor for each cluster. Taking the
        // minimum glyph x can mistake an overhanging combining mark for the
        // cluster advance and shift the cell away from its base glyph.
        let mut clusters: Vec<(usize, Pixels)> = starts
            .into_iter()
            .map(|index| (index, self.layout.x_for_index(index)))
            .collect();

        // Stable sorting by visual x keeps the shaper's glyph order for ties.
        clusters.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        let mut logical_starts: Vec<usize> = clusters.iter().map(|(index, _)| *index).collect();
        logical_starts.sort_unstable();
        logical_starts.dedup();

        let mut visual = Vec::with_capacity(clusters.len());
        for (position, &(start, x_start)) in clusters.iter().enumerate() {
            let logical_position = logical_starts.binary_search(&start).ok()?;
            let end = logical_starts
                .get(logical_position + 1)
                .copied()
                .unwrap_or(self.len());

            // In visual order, the first cluster at a shared x has zero
            // advance; the last cluster at that x owns the following interval.
            let next_x = clusters.get(position + 1).map(|&(_, x)| x);
            let x_end = if next_x == Some(x_start) {
                x_start
            } else {
                clusters
                    .iter()
                    .skip(position + 1)
                    .map(|&(_, x)| x)
                    .find(|&x| x > x_start)
                    .unwrap_or(self.width)
            };

            visual.push(BidiCluster {
                bytes: start..end,
                x: x_start..x_end,
                rtl: levels.get(start).is_some_and(|level| level.is_rtl()),
            });
        }
        if let Some(first) = visual.iter_mut().min_by_key(|cluster| cluster.bytes.start) {
            first.bytes.start = 0;
        }
        for cluster in &mut visual {
            if let Some((offset, _)) = self.text[cluster.bytes.clone()]
                .grapheme_indices(true)
                .find(|(_, grapheme)| !grapheme.chars().all(is_invisible_format))
            {
                cluster.rtl = levels
                    .get(cluster.bytes.start + offset)
                    .is_some_and(|level| level.is_rtl());
            }
        }
        Some(visual)
    }

    /// Returns visual x spans for a logical byte range in bidirectional text.
    /// A mixed-direction selection may consist of multiple disjoint spans.
    /// Returns no spans when the line contains no right-to-left text.
    pub fn bidi_x_ranges_for_range(&self, range: Range<usize>) -> Option<Vec<Range<Pixels>>> {
        let mut spans: Vec<Range<Pixels>> = self
            .bidi_cells()?
            .into_iter()
            .filter(|cell| {
                range.start < range.end
                    && cell.bytes.start < range.end
                    && range.start < cell.bytes.end
                    && cell.x.start < cell.x.end
            })
            .map(|cell| cell.x)
            .collect();

        spans.sort_by(|a, b| {
            a.start
                .partial_cmp(&b.start)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mut merged: Vec<Range<Pixels>> = Vec::new();
        for span in spans {
            match merged.last_mut() {
                Some(last) if span.start <= last.end + px(0.5) => last.end = last.end.max(span.end),
                _ => merged.push(span),
            }
        }
        Some(merged)
    }

    /// Returns the visual cell occupied by a right-to-left glyph cluster and a
    /// copy of the line recolored for painting that cell.
    ///
    /// Repainting the original shaped line under a clip preserves contextual
    /// Arabic joining and ink that overhangs the cluster's advance.
    pub fn right_to_left_cell_for_index(
        &self,
        index: usize,
        color: Hsla,
        window: &Window,
    ) -> Option<(Range<Pixels>, ShapedLine)> {
        let (cluster, advance) = self.right_to_left_cluster_for_index(index)?;
        let scale_factor = window.scale_factor();
        let span = self
            .layout
            .runs
            .iter()
            .flat_map(|run| run.glyphs.iter().map(move |glyph| (run.font_id, glyph)))
            .filter(|(_, glyph)| cluster.contains(&glyph.index))
            .filter_map(|(font_id, glyph)| {
                let ink = window
                    .text_system()
                    .raster_bounds(&RenderGlyphParams {
                        font_id,
                        glyph_id: glyph.id,
                        font_size: self.layout.font_size,
                        subpixel_variant: Point::default(),
                        scale_factor,
                        is_emoji: glyph.is_emoji,
                        subpixel_rendering: false,
                        dilation: 0,
                    })
                    .ok()?;
                let ink_start = glyph.position.x + px(ink.origin.x.0 as f32 / scale_factor);
                let ink_end = ink_start + px(ink.size.width.0 as f32 / scale_factor);
                (ink.size.width.0 > 0).then_some(ink_start..ink_end)
            })
            .fold(advance, |span, ink| {
                span.start.min(ink.start)..span.end.max(ink.end)
            });

        let runs = self
            .layout
            .runs
            .iter()
            .map(|run| ShapedRun {
                font_id: run.font_id,
                glyphs: run
                    .glyphs
                    .iter()
                    .map(|glyph| ShapedGlyph {
                        position: point(glyph.position.x - span.start, glyph.position.y),
                        ..glyph.clone()
                    })
                    .collect(),
            })
            .collect();
        let line = ShapedLine {
            layout: Arc::new(LineLayout {
                font_size: self.layout.font_size,
                width: span.end - span.start,
                ascent: self.layout.ascent,
                descent: self.layout.descent,
                runs,
                len: self.len(),
            }),
            text: self.text.clone(),
            decoration_runs: smallvec![DecorationRun {
                len: self.len() as u32,
                color,
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
        };
        Some((span, line))
    }

    fn right_to_left_cluster_for_index(
        &self,
        index: usize,
    ) -> Option<(Range<usize>, Range<Pixels>)> {
        let cluster = self
            .bidi_clusters()?
            .into_iter()
            .find(|cluster| cluster.bytes.contains(&index) && cluster.rtl)?;
        Some((cluster.bytes, cluster.x))
    }

    fn grapheme_start_glyphs(&self) -> Vec<&ShapedGlyph> {
        let starts: Vec<usize> = self
            .text
            .grapheme_indices(true)
            .map(|(start, _)| start)
            .collect();
        self.layout
            .runs
            .iter()
            .flat_map(|run| run.glyphs.iter())
            .filter(|glyph| starts.binary_search(&glyph.index).is_ok())
            .collect()
    }

    /// Paint the line of text to the window.
    pub fn paint(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        align_width: Option<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<()> {
        self.paint_with_underline_handler(
            origin,
            line_height,
            align,
            align_width,
            window,
            cx,
            |_, origin, width, style, window| window.paint_underline(origin, width, style),
        )
    }

    /// Paint the line with a handler for each underline.
    pub fn paint_with_underline_handler(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        align_width: Option<Pixels>,
        window: &mut Window,
        _cx: &mut App,
        mut paint_underline: impl FnMut(
            Range<usize>,
            Point<Pixels>,
            Pixels,
            &UnderlineStyle,
            &mut Window,
        ),
    ) -> Result<()> {
        paint_line(
            self.layout
                .placement(origin, line_height, align, align_width),
            &self.decoration_runs,
            window,
            &mut paint_underline,
        )
    }

    /// Paint the background of the line to the window.
    pub fn paint_background(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        align_width: Option<Pixels>,
        window: &mut Window,
        _cx: &mut App,
    ) -> Result<()> {
        if !has_background(&self.decoration_runs) {
            return Ok(());
        }
        paint_line_background(
            self.layout
                .placement(origin, line_height, align, align_width),
            &self.decoration_runs,
            window,
        )
    }

    /// Split this shaped line at a byte index, returning `(prefix, suffix)`.
    ///
    /// - `prefix` contains glyphs for bytes `[0, byte_index)` with original positions.
    ///   Its width equals the x-advance up to the split point.
    /// - `suffix` contains glyphs for bytes `[byte_index, len)` with positions
    ///   shifted left so the first glyph starts at x=0, and byte indices rebased to 0.
    /// - Decoration runs are partitioned at the boundary; a run that straddles it is
    ///   split into two with adjusted lengths.
    /// - `font_size`, `ascent`, and `descent` are copied to both halves.
    pub fn split_at(&self, byte_index: usize) -> (ShapedLine, ShapedLine) {
        let (left_layout, right_layout) = self.layout.split_at(byte_index);

        // Partition decoration runs. A run straddling the boundary is split into two.
        let mut left_decorations = SmallVec::new();
        let mut right_decorations = SmallVec::new();
        let mut decoration_offset = 0u32;
        let split_point = byte_index as u32;

        for decoration in &self.decoration_runs {
            let run_end = decoration_offset + decoration.len;

            if run_end <= split_point {
                left_decorations.push(decoration.clone());
            } else if decoration_offset >= split_point {
                right_decorations.push(decoration.clone());
            } else {
                let left_len = split_point - decoration_offset;
                let right_len = run_end - split_point;
                left_decorations.push(DecorationRun {
                    len: left_len,
                    color: decoration.color,
                    background_color: decoration.background_color,
                    underline: decoration.underline,
                    strikethrough: decoration.strikethrough,
                });
                right_decorations.push(DecorationRun {
                    len: right_len,
                    color: decoration.color,
                    background_color: decoration.background_color,
                    underline: decoration.underline,
                    strikethrough: decoration.strikethrough,
                });
            }

            decoration_offset = run_end;
        }

        // Split text
        let left_text = if byte_index == self.text.len() {
            self.text.clone()
        } else {
            SharedString::new(&self.text[..byte_index])
        };
        let right_text = if byte_index == 0 {
            self.text.clone()
        } else {
            SharedString::new(&self.text[byte_index..])
        };

        let left = ShapedLine {
            layout: Arc::new(left_layout),
            text: left_text,
            decoration_runs: left_decorations,
        };

        let right = ShapedLine {
            layout: Arc::new(right_layout),
            text: right_text,
            decoration_runs: right_decorations,
        };

        (left, right)
    }
}

/// Incrementally splits a [`ShapedLine`] at increasing UTF-8 byte boundaries.
///
/// Each piece preserves the original glyphs and decorations, rebased as in
/// [`ShapedLine::split_at`]. Byte-ordered glyphs are advanced in linear time,
/// copying each glyph and byte at most once; visually reordered glyphs fall
/// back to the existing split operation.
pub struct ShapedLineCursor<'a> {
    line: &'a ShapedLine,
    /// Bidirectional shaping can put glyphs out of byte order.
    unordered_remainder: Option<ShapedLine>,
    byte_index: usize,
    run_index: usize,
    glyph_index: usize,
    decoration_index: usize,
    decoration_offset: u32,
    x_offset: Pixels,
}

impl<'a> ShapedLineCursor<'a> {
    /// Takes the bytes since the previous boundary.
    ///
    /// Panics if the boundary precedes the previous one, exceeds the line's
    /// length, or falls inside a UTF-8 character.
    pub fn take_until(&mut self, byte_index: usize) -> ShapedLine {
        assert!(
            byte_index >= self.byte_index,
            "split boundary moved backwards"
        );
        assert!(
            byte_index <= self.line.len(),
            "split boundary exceeds line length"
        );
        assert!(
            self.line.text.is_char_boundary(byte_index),
            "split boundary is not a UTF-8 character boundary"
        );
        let previous_index = self.byte_index;
        let previous_x = self.x_offset;
        if let Some(remainder) = &mut self.unordered_remainder {
            let (piece, rest) = remainder.split_at(byte_index - previous_index);
            *remainder = rest;
            self.byte_index = byte_index;
            self.x_offset = self.line.layout.x_for_index(byte_index);
            return piece;
        }
        let mut runs = Vec::new();
        let mut next_x = self.line.layout.width;
        while let Some(run) = self.line.layout.runs.get(self.run_index) {
            let start = self.glyph_index;
            while let Some(glyph) = run.glyphs.get(self.glyph_index) {
                if glyph.index >= byte_index {
                    break;
                }
                self.glyph_index += 1;
            }
            let end = self.glyph_index;
            if start < end {
                runs.push(crate::ShapedRun {
                    font_id: run.font_id,
                    glyphs: run.glyphs[start..end]
                        .iter()
                        .map(|glyph| crate::ShapedGlyph {
                            id: glyph.id,
                            position: point(glyph.position.x - previous_x, glyph.position.y),
                            index: glyph.index - previous_index,
                            is_emoji: glyph.is_emoji,
                        })
                        .collect(),
                });
            }
            if let Some(glyph) = run.glyphs.get(self.glyph_index) {
                next_x = glyph.position.x;
                break;
            }
            self.run_index += 1;
            self.glyph_index = 0;
        }
        let mut decorations = SmallVec::new();
        while let Some(decoration) = self.line.decoration_runs.get(self.decoration_index)
            && (self.decoration_offset < byte_index as u32
                || (decoration.len == 0 && self.decoration_offset == byte_index as u32))
        {
            let end = self.decoration_offset + decoration.len;
            let start = self.decoration_offset.max(previous_index as u32);
            let len = end.min(byte_index as u32) - start;
            if len > 0 || decoration.len == 0 {
                decorations.push(DecorationRun {
                    len,
                    color: decoration.color,
                    background_color: decoration.background_color,
                    underline: decoration.underline,
                    strikethrough: decoration.strikethrough,
                });
            }
            if end <= byte_index as u32 {
                self.decoration_index += 1;
                self.decoration_offset = end;
            } else {
                break;
            }
        }
        self.byte_index = byte_index;
        self.x_offset = next_x;
        ShapedLine {
            layout: Arc::new(LineLayout {
                font_size: self.line.layout.font_size,
                width: next_x - previous_x,
                ascent: self.line.layout.ascent,
                descent: self.line.layout.descent,
                runs,
                len: byte_index - previous_index,
            }),
            text: SharedString::new(&self.line.text[previous_index..byte_index]),
            decoration_runs: decorations,
        }
    }

    /// Returns the original line's x position at the current boundary.
    pub fn x_offset(&self) -> Pixels {
        self.x_offset
    }
}

impl LineLayout {
    fn placement(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        align_width: Option<Pixels>,
    ) -> PlacedLine<'_> {
        PlacedLine::new(
            self,
            &[],
            line_height,
            align,
            align_width.unwrap_or(self.width),
        )
        .at(origin)
    }

    /// Paint this layout to the window, using the given decoration runs to color
    /// glyphs and draw underlines and strikethroughs.
    ///
    /// This is a lower-level alternative to [`ShapedLine::paint`] for callers that
    /// hold a bare layout and track decorations themselves.
    pub fn paint(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        align_width: Option<Pixels>,
        decoration_runs: &[DecorationRun],
        window: &mut Window,
        _cx: &mut App,
    ) -> Result<()> {
        paint_line(
            self.placement(origin, line_height, align, align_width),
            decoration_runs,
            window,
            &mut |_, origin, width, style, window| window.paint_underline(origin, width, style),
        )
    }

    /// Paint the background of this layout to the window, using the given
    /// decoration runs to determine background colors.
    ///
    /// This is a lower-level alternative to [`ShapedLine::paint_background`] for
    /// callers that hold a bare layout and track decorations themselves.
    pub fn paint_background(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        align_width: Option<Pixels>,
        decoration_runs: &[DecorationRun],
        window: &mut Window,
        _cx: &mut App,
    ) -> Result<()> {
        if !has_background(decoration_runs) {
            return Ok(());
        }
        paint_line_background(
            self.placement(origin, line_height, align, align_width),
            decoration_runs,
            window,
        )
    }
}

/// A line of text that has been shaped, decorated, and wrapped by the text layout system.
#[derive(Default, Debug, Deref, DerefMut)]
pub struct WrappedLine {
    #[deref]
    #[deref_mut]
    pub(crate) layout: Arc<WrappedLineLayout>,
    /// The text that was shaped for this line.
    pub text: SharedString,
    pub(crate) decoration_runs: Vec<DecorationRun>,
}

impl WrappedLine {
    fn placement(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        bounds: Option<Bounds<Pixels>>,
    ) -> PlacedLine<'_> {
        let width = bounds
            .map(|b| b.size.width)
            .or(self.wrap_width)
            .unwrap_or(self.unwrapped_layout.width);
        self.placed(line_height, align, width).at(origin)
    }

    /// The length of the underlying, unwrapped layout, in utf-8 bytes.
    pub fn len(&self) -> usize {
        self.layout.len()
    }

    fn shaped_geometry(&self) -> ShapedLine {
        ShapedLine {
            layout: self.layout.unwrapped_layout.clone(),
            text: self.text.clone(),
            decoration_runs: SmallVec::new(),
        }
    }

    /// Returns the visual caret position for a UTF-8 byte boundary, accounting for bidi and wrapping.
    pub fn caret_position_for_index(
        &self,
        index: usize,
        line_height: Pixels,
        align: TextAlign,
        available_width: Pixels,
        affinity: WrapAffinity,
    ) -> Option<Point<Pixels>> {
        let placed = self.layout.placed(line_height, align, available_width);
        let position = placed.position_for_index(index, affinity)?;
        let shaped = self.shaped_geometry();
        let Some(cells) = shaped.bidi_cells() else {
            return Some(position);
        };
        let row = placed.rows().find(|row| row.origin.y == position.y)?;
        let row_glyph_indices: Vec<_> = row
            .row
            .runs()
            .flat_map(|(_, glyphs)| glyphs.iter().map(|glyph| glyph.index))
            .collect();
        let row_cells: Vec<_> = cells
            .iter()
            .filter(|cell| {
                row_glyph_indices
                    .iter()
                    .any(|index| cell.bytes.contains(index))
            })
            .collect();
        let x = row_cells
            .iter()
            .find_map(|cell| {
                if index == cell.bytes.start {
                    Some(cell.leading_x())
                } else if index == cell.bytes.end {
                    Some(cell.trailing_x())
                } else {
                    None
                }
            })
            .or_else(|| match affinity {
                WrapAffinity::Upstream => Some(row.end_x() - row.origin.x + row.row.start_x()),
                WrapAffinity::Downstream => row_cells.first().map(|cell| cell.leading_x()),
            })
            .unwrap_or(position.x - row.origin.x + row.row.start_x());
        Some(point(row.origin.x + (x - row.row.start_x()), position.y))
    }

    /// Returns the closest caret stop and its exact visual position in this wrapped line.
    ///
    /// Keeping the returned position alongside the byte index preserves bidi affinity when a
    /// logical byte boundary has two distinct visual caret positions.
    /// The input and returned positions are relative to the wrapped line's alignment container.
    pub fn closest_caret_stop_for_position(
        &self,
        position: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        available_width: Pixels,
    ) -> Option<(usize, Point<Pixels>)> {
        let placed = self.layout.placed(line_height, align, available_width);
        let rows: Vec<_> = placed.rows().collect();
        let row = rows.iter().min_by(|a, b| {
            (position.y - a.origin.y)
                .abs()
                .partial_cmp(&(position.y - b.origin.y).abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        })?;
        let shaped = self.shaped_geometry();
        let Some(cells) = shaped.bidi_cells() else {
            let index = placed
                .closest_index_for_position(position)
                .unwrap_or_else(|index| index);
            let x = shaped.caret_x_for_index(index);
            return Some((
                index,
                point(row.origin.x + (x - row.row.start_x()), row.origin.y),
            ));
        };
        let row_glyph_indices: Vec<_> = row
            .row
            .runs()
            .flat_map(|(_, glyphs)| glyphs.iter().map(|glyph| glyph.index))
            .collect();
        let local_x = position.x - row.origin.x + row.row.start_x();
        let (index, x) = cells
            .iter()
            .filter(|cell| {
                row_glyph_indices
                    .iter()
                    .any(|index| cell.bytes.contains(index))
            })
            .flat_map(|cell| {
                [
                    (cell.bytes.start, cell.leading_x()),
                    (cell.bytes.end, cell.trailing_x()),
                ]
            })
            .min_by(|a, b| {
                (a.1 - local_x)
                    .abs()
                    .partial_cmp(&(b.1 - local_x).abs())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })?;
        Some((
            index,
            point(row.origin.x + (x - row.row.start_x()), row.origin.y),
        ))
    }

    /// Returns the closest logical caret stop to a point in this wrapped line.
    /// Use closest_caret_stop_for_position when bidi affinity must be preserved.
    pub fn closest_caret_index_for_position(
        &self,
        position: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        available_width: Pixels,
    ) -> Option<usize> {
        self.closest_caret_stop_for_position(position, line_height, align, available_width)
            .map(|(index, _)| index)
    }

    /// Returns the next visual caret stop while preserving its exact position within a wrapped row.
    ///
    /// This does not cross soft-wrap boundaries; callers can handle the adjacent row when no
    /// visual stop remains in the current row.
    pub fn visual_neighbor_for_position(
        &self,
        index: usize,
        position: Point<Pixels>,
        toward_right: bool,
        line_height: Pixels,
        align: TextAlign,
        available_width: Pixels,
    ) -> Option<(usize, Point<Pixels>)> {
        let placed = self.layout.placed(line_height, align, available_width);
        let row = placed.rows().min_by(|a, b| {
            (position.y - a.origin.y)
                .abs()
                .partial_cmp(&(position.y - b.origin.y).abs())
                .unwrap_or(std::cmp::Ordering::Equal)
        })?;
        let shaped = self.shaped_geometry();
        let local_x = position.x - row.origin.x + row.row.start_x();
        let (next_index, next_x) = if shaped.bidi_cells().is_some() {
            shaped.visual_neighbor_for_caret(index, local_x, toward_right)?
        } else {
            let next_index = if toward_right {
                self.text
                    .get(index..)?
                    .grapheme_indices(true)
                    .next()
                    .map(|(_, grapheme)| index + grapheme.len())?
            } else {
                self.text
                    .get(..index)?
                    .grapheme_indices(true)
                    .next_back()
                    .map(|(start, _)| start)?
            };
            (next_index, shaped.caret_x_for_index(next_index))
        };
        Some((
            next_index,
            point(row.origin.x + (next_x - row.row.start_x()), row.origin.y),
        ))
    }

    /// Returns bidi selection spans as (visual row, x range) pairs.
    /// Each x range is relative to the alignment container and paired with its visual row.
    pub fn bidi_x_ranges_for_range(
        &self,
        range: Range<usize>,
        line_height: Pixels,
        align: TextAlign,
        available_width: Pixels,
    ) -> Option<Vec<(usize, Range<Pixels>)>> {
        let shaped = self.shaped_geometry();
        let cells = shaped.bidi_cells()?;
        let placed = self.layout.placed(line_height, align, available_width);
        let mut result = Vec::new();
        for (row_index, row) in placed.rows().enumerate() {
            let row_glyph_indices: Vec<_> = row
                .row
                .runs()
                .flat_map(|(_, glyphs)| glyphs.iter().map(|glyph| glyph.index))
                .collect();
            let mut spans: Vec<Range<Pixels>> = cells
                .iter()
                .filter(|cell| {
                    row_glyph_indices
                        .iter()
                        .any(|index| cell.bytes.contains(index))
                        && range.start < cell.bytes.end
                        && range.end > cell.bytes.start
                })
                .map(|cell| {
                    row.origin.x + (cell.x.start - row.row.start_x())
                        ..row.origin.x + (cell.x.end - row.row.start_x())
                })
                .collect();
            spans.sort_by(|a, b| {
                a.start
                    .partial_cmp(&b.start)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            let mut merged: Vec<Range<Pixels>> = Vec::new();
            for span in spans {
                match merged.last_mut() {
                    Some(last) if span.start <= last.end + px(0.5) => {
                        last.end = last.end.max(span.end);
                    }
                    _ => merged.push(span),
                }
            }
            result.extend(merged.into_iter().map(|span| (row_index, span)));
        }
        Some(result)
    }
    /// Paint this line of text to the window.
    pub fn paint(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        bounds: Option<Bounds<Pixels>>,
        window: &mut Window,
        _cx: &mut App,
    ) -> Result<()> {
        paint_line(
            self.placement(origin, line_height, align, bounds),
            &self.decoration_runs,
            window,
            &mut |_, origin, width, style, window| window.paint_underline(origin, width, style),
        )
    }

    /// Paint the background of line of text to the window.
    pub fn paint_background(
        &self,
        origin: Point<Pixels>,
        line_height: Pixels,
        align: TextAlign,
        bounds: Option<Bounds<Pixels>>,
        window: &mut Window,
        _cx: &mut App,
    ) -> Result<()> {
        if !has_background(&self.decoration_runs) {
            return Ok(());
        }
        paint_line_background(
            self.placement(origin, line_height, align, bounds),
            &self.decoration_runs,
            window,
        )
    }
}

struct BidiCluster {
    bytes: Range<usize>,
    x: Range<Pixels>,
    rtl: bool,
}

struct BidiCell {
    bytes: Range<usize>,
    x: Range<Pixels>,
    rtl: bool,
}

impl BidiCell {
    fn leading_x(&self) -> Pixels {
        if self.rtl { self.x.end } else { self.x.start }
    }

    fn trailing_x(&self) -> Pixels {
        if self.rtl { self.x.start } else { self.x.end }
    }
}

#[derive(Default)]
struct DecorationCursor {
    ix: usize,
    start: usize,
}

impl DecorationCursor {
    fn seek<'a>(
        &mut self,
        runs: &'a [DecorationRun],
        index: usize,
    ) -> (Range<usize>, Option<&'a DecorationRun>) {
        while index < self.start {
            self.ix -= 1;
            self.start -= runs[self.ix].len as usize;
        }
        while let Some(run) = runs.get(self.ix) {
            let end = self.start + run.len as usize;
            if index < end {
                return (self.start..end, Some(run));
            }
            self.start = end;
            self.ix += 1;
        }
        (self.start..usize::MAX, None)
    }
}

/// Characters that do not produce visible glyphs or occupy layout space.
fn is_invisible_format(character: char) -> bool {
    matches!(
        character,
        '\u{061c}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'
            | '\u{2066}'..='\u{2069}'
            | '\u{feff}'
    )
}

/// The bidi embedding level of each byte, with trailing whitespace resolved
/// according to the paragraph direction used by the line shaper.
fn line_bidi_levels(text: &str) -> Vec<Level> {
    let bidi = BidiInfo::new(text, None);
    let mut levels = bidi.levels.clone();
    for paragraph in &bidi.paragraphs {
        let range = paragraph.range.clone();
        let reordered = bidi.reordered_levels(paragraph, range.clone());
        if let (Some(target), Some(source)) = (levels.get_mut(range.clone()), reordered.get(range))
        {
            target.copy_from_slice(source);
        }
    }
    levels
}

/// Returns the resolved bidi direction at a UTF-8 byte index.
///
/// Unlike natural_text_direction, this reports the direction of the run containing the
/// requested index, so mixed-direction lines can be navigated without treating the whole
/// paragraph as if it had one direction.
pub fn text_direction_at_index(text: &str, index: usize) -> TextDirection {
    let levels = line_bidi_levels(text);
    let byte_index = if index < text.len() {
        index
    } else {
        text.len().saturating_sub(1)
    };
    if levels.get(byte_index).is_some_and(|level| level.is_rtl()) {
        TextDirection::RightToLeft
    } else {
        TextDirection::LeftToRight
    }
}

#[cfg(test)]
mod bidi_direction_at_index_tests {
    use super::*;

    #[test]
    fn direction_is_resolved_per_run_in_mixed_text() {
        let text = "Hello مرحبا World";
        let arabic_start = text.find("مرحبا").unwrap();
        let english_start = text.rfind("World").unwrap();

        assert_eq!(text_direction_at_index(text, 0), TextDirection::LeftToRight);
        assert_eq!(
            text_direction_at_index(text, arabic_start),
            TextDirection::RightToLeft
        );
        assert_eq!(
            text_direction_at_index(text, english_start),
            TextDirection::LeftToRight
        );
    }

    #[test]
    fn direction_at_end_uses_the_previous_character() {
        assert_eq!(
            text_direction_at_index("مرحبا", "مرحبا".len()),
            TextDirection::RightToLeft
        );
        assert_eq!(text_direction_at_index("", 0), TextDirection::LeftToRight);
    }
}

fn paint_line(
    line: PlacedLine<'_>,
    decoration_runs: &[DecorationRun],
    window: &mut Window,
    paint_underline: &mut dyn FnMut(
        Range<usize>,
        Point<Pixels>,
        Pixels,
        &UnderlineStyle,
        &mut Window,
    ),
) -> Result<()> {
    window.invalidator.debug_assert_paint();
    window.paint_layer(|window| {
        let layout = line.layout;
        let line_height = line.line_height;
        let baseline_offset = layout.baseline_offset(line_height);
        let underline_y_offset = underline_y_offset(line_height, layout.ascent, layout.descent);
        let mut decorations = DecorationCursor::default();
        let mut glyph_state = window.glyph_paint_state();
        // Each glyph is placed from an anchor, not by adding up the steps from the start of
        // the line: in f32 the sum drifts by whole pixels over thousands of glyphs.
        for placed in line.rows() {
            let row_y = placed.origin.y;
            let mut active = 0..0;
            let mut color = black();
            let mut current_underline: Option<(Pixels, UnderlineStyle, Range<usize>)> = None;
            let mut current_strikethrough: Option<(Pixels, StrikethroughStyle)> = None;
            let underline_y = row_y + underline_y_offset;
            let strikethrough_y = row_y + (((layout.ascent * 0.5) + baseline_offset) * 0.5);

            for (font_id, mut glyphs) in placed.row.runs() {
                while let Some(glyph) = glyphs.first() {
                    if !active.contains(&glyph.index) {
                        let glyph_x = placed.glyph_x(glyph);
                        let mut finished_underline = None;
                        let mut finished_strikethrough = None;
                        let (range, style_run) = decorations.seek(decoration_runs, glyph.index);
                        active = range;

                        if let Some(style_run) = style_run {
                            // Resolve decoration colors against the run's text color
                            // before comparing, so that an inherited color (`None`)
                            // matches an explicit color that resolves to the same value.
                            let resolved_underline =
                                style_run.underline.map(|underline| UnderlineStyle {
                                    color: Some(underline.color.unwrap_or(style_run.color)),
                                    thickness: underline.thickness,
                                    wavy: underline.wavy,
                                });
                            let resolved_strikethrough =
                                style_run
                                    .strikethrough
                                    .map(|strikethrough| StrikethroughStyle {
                                        color: Some(strikethrough.color.unwrap_or(style_run.color)),
                                        thickness: strikethrough.thickness,
                                    });

                            if let Some((_, underline_style, underline_range)) =
                                &mut current_underline
                            {
                                if resolved_underline.as_ref() != Some(underline_style)
                                    || active.start > underline_range.end
                                    || active.end < underline_range.start
                                {
                                    finished_underline = current_underline.take();
                                } else {
                                    underline_range.start = underline_range.start.min(active.start);
                                    underline_range.end = underline_range.end.max(active.end);
                                }
                            }
                            if let Some(resolved) = resolved_underline {
                                current_underline.get_or_insert((
                                    glyph_x,
                                    resolved,
                                    active.clone(),
                                ));
                            }
                            if let Some((_, strikethrough_style)) = &mut current_strikethrough
                                && resolved_strikethrough.as_ref() != Some(strikethrough_style)
                            {
                                finished_strikethrough = current_strikethrough.take();
                            }
                            if let Some(resolved) = resolved_strikethrough {
                                current_strikethrough.get_or_insert((glyph_x, resolved));
                            }

                            color = style_run.color;
                        } else {
                            color = black();
                            finished_underline = current_underline.take();
                            finished_strikethrough = current_strikethrough.take();
                        }

                        if let Some((start, underline_style, underline_range)) = finished_underline
                        {
                            let start = decoration_start(start, glyph_x, layout.font_size);
                            paint_underline(
                                underline_range,
                                point(start, underline_y),
                                glyph_x - start,
                                &underline_style,
                                window,
                            );
                        }

                        if let Some((start, strikethrough_style)) = finished_strikethrough {
                            let start = decoration_start(start, glyph_x, layout.font_size);
                            window.paint_strikethrough(
                                point(start, strikethrough_y),
                                glyph_x - start,
                                &strikethrough_style,
                            );
                        }
                    }

                    let count = glyphs[1..]
                        .iter()
                        .position(|g| !active.contains(&g.index))
                        .map_or(glyphs.len(), |i| i + 1);
                    let (span, rest) = glyphs.split_at(count);
                    glyphs = rest;
                    let run = window.prepare_glyph_run(
                        &mut glyph_state,
                        font_id,
                        layout.font_size,
                        color,
                    );
                    for glyph in span {
                        let origin = point(
                            placed.glyph_x(glyph),
                            row_y + baseline_offset + glyph.position.y,
                        );
                        if glyph.is_emoji {
                            window.paint_emoji_with_state(
                                &glyph_state,
                                origin,
                                font_id,
                                glyph.id,
                                layout.font_size,
                            )?;
                        } else {
                            window.paint_glyph_with_state(&run, origin, glyph.id)?;
                        }
                    }
                }
            }

            if current_underline.is_none() && current_strikethrough.is_none() {
                continue;
            }

            let end = placed.end_x();
            if let Some((start, style, range)) = current_underline {
                let start = decoration_start(start, end, layout.font_size);
                paint_underline(
                    range,
                    point(start, underline_y),
                    end - start,
                    &style,
                    window,
                );
            }
            if let Some((start, style)) = current_strikethrough {
                let start = decoration_start(start, end, layout.font_size);
                window.paint_strikethrough(point(start, strikethrough_y), end - start, &style);
            }
        }

        Ok(())
    })
}

/// Painting backgrounds walks every glyph and opens a layer, so callers skip it when there's
/// nothing to paint.
fn has_background(decoration_runs: &[DecorationRun]) -> bool {
    decoration_runs
        .iter()
        .any(|run| run.background_color.is_some())
}

/// For zero-advance text, extend the decoration half an em to the left so it
/// stays visible. This fallback scales with the font size without depending
/// on how far unrelated glyphs in the font overhang.
fn decoration_start(start: Pixels, end: Pixels, font_size: Pixels) -> Pixels {
    if start == end {
        start - font_size.half()
    } else {
        start
    }
}

fn background_bounds(
    mut origin: Point<Pixels>,
    end_x: Pixels,
    glyph_width: Pixels,
) -> (Point<Pixels>, Pixels) {
    if origin.x == end_x {
        origin.x -= glyph_width.half();
    }
    (origin, end_x - origin.x)
}

fn paint_line_background(
    line: PlacedLine<'_>,
    decoration_runs: &[DecorationRun],
    window: &mut Window,
) -> Result<()> {
    window.paint_layer(|window| {
        let line_height = line.line_height;
        for placed in line.rows() {
            let row_y = placed.origin.y;
            let mut current_background: Option<(Pixels, Hsla)> = None;
            let mut decorations = DecorationCursor::default();
            for (_, glyphs) in placed.row.runs() {
                for glyph in glyphs {
                    let glyph_x = placed.glyph_x(glyph);
                    let (_, decoration) = decorations.seek(decoration_runs, glyph.index);
                    let glyph_background = decoration.and_then(|run| run.background_color);
                    if current_background
                        .as_ref()
                        .is_some_and(|(_, current)| Some(*current) != glyph_background)
                    {
                        if let Some((start, color)) = current_background.take() {
                            let (origin, width) = background_bounds(
                                point(start, row_y),
                                glyph_x,
                                line.layout.font_size,
                            );
                            window.paint_quad(fill(
                                Bounds {
                                    origin,
                                    size: size(width, line_height),
                                },
                                color,
                            ));
                        }
                    }
                    if current_background.is_none()
                        && let Some(color) = glyph_background
                    {
                        current_background = Some((glyph_x, color));
                    }
                }
            }

            if let Some((start, color)) = current_background {
                let (origin, width) =
                    background_bounds(point(start, row_y), placed.end_x(), line.layout.font_size);
                window.paint_quad(fill(
                    Bounds {
                        origin,
                        size: size(width, line_height),
                    },
                    color,
                ));
            }
        }

        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AppContext as _, Context, FontId, GlyphId, IntoElement, Render, ScaledPixels, Scene,
        ShapedGlyph, ShapedGlyphs, ShapedRun, Styled, TestAppContext, TextRun, Underline,
        WrapBoundary, canvas, font, hsla,
    };
    use proptest::prelude::{Strategy, any, prop};
    use std::rc::Rc;

    /// Helper: build a ShapedLine from glyph descriptors without the platform text system.
    /// Each glyph is described as (byte_index, x_position).
    fn make_shaped_line(
        text: &str,
        glyphs: &[(usize, f32)],
        width: f32,
        decorations: &[DecorationRun],
    ) -> ShapedLine {
        let shaped_glyphs = glyphs
            .iter()
            .map(|&(index, x)| ShapedGlyph {
                id: GlyphId(0),
                position: point(px(x), px(0.0)),
                index,
                is_emoji: false,
            })
            .collect();

        ShapedLine {
            layout: Arc::new(LineLayout {
                font_size: px(16.0),
                width: px(width),
                ascent: px(12.0),
                descent: px(4.0),
                runs: vec![ShapedRun {
                    font_id: FontId(0),
                    glyphs: shaped_glyphs,
                }],
                len: text.len(),
            }),
            text: SharedString::new(text),
            decoration_runs: SmallVec::from(decorations.to_vec()),
        }
    }

    #[test]
    fn wrapped_rtl_caret_hit_testing_and_selection_respect_soft_wraps() {
        let shaped = make_shaped_line("אבג", &[(4, 0.), (2, 10.), (0, 20.)], 30., &[]);
        let wrapped = WrappedLine {
            layout: Arc::new(WrappedLineLayout {
                unwrapped_layout: shaped.layout.clone(),
                wrap_boundaries: SmallVec::from_buf([WrapBoundary {
                    run_ix: 0,
                    glyph_ix: 2,
                }]),
                wrap_width: Some(px(20.)),
            }),
            text: shaped.text,
            decoration_runs: Vec::new(),
        };
        let upstream = wrapped
            .caret_position_for_index(0, px(20.), TextAlign::Left, px(20.), WrapAffinity::Upstream)
            .unwrap();
        let downstream = wrapped
            .caret_position_for_index(
                0,
                px(20.),
                TextAlign::Left,
                px(20.),
                WrapAffinity::Downstream,
            )
            .unwrap();
        assert_eq!(upstream, point(px(20.), px(0.)));
        assert_eq!(downstream, point(px(10.), px(20.)));

        let centered_upstream = wrapped
            .caret_position_for_index(
                0,
                px(20.),
                TextAlign::Center,
                px(40.),
                WrapAffinity::Upstream,
            )
            .unwrap();
        let centered_downstream = wrapped
            .caret_position_for_index(
                0,
                px(20.),
                TextAlign::Center,
                px(40.),
                WrapAffinity::Downstream,
            )
            .unwrap();
        assert_eq!(centered_upstream, point(px(30.), px(0.)));
        assert_eq!(centered_downstream, point(px(25.), px(20.)));

        assert_eq!(
            wrapped.closest_caret_index_for_position(
                point(px(9.), px(25.)),
                px(20.),
                TextAlign::Left,
                px(20.),
            ),
            Some(0)
        );
        assert_eq!(
            wrapped.closest_caret_index_for_position(
                point(px(1.), px(25.)),
                px(20.),
                TextAlign::Left,
                px(20.),
            ),
            Some(2)
        );
        assert_eq!(
            wrapped.closest_caret_stop_for_position(
                point(px(9.), px(5.)),
                px(20.),
                TextAlign::Left,
                px(20.),
            ),
            Some((4, point(px(10.), px(0.))))
        );
        assert_eq!(
            wrapped.visual_neighbor_for_position(
                6,
                point(px(0.), px(0.)),
                true,
                px(20.),
                TextAlign::Left,
                px(20.),
            ),
            Some((4, point(px(10.), px(0.))))
        );
        assert_eq!(
            wrapped.bidi_x_ranges_for_range(0..2, px(20.), TextAlign::Left, px(20.)),
            Some(vec![(1, px(0.)..px(10.))])
        );
        assert_eq!(
            wrapped.bidi_x_ranges_for_range(2..6, px(20.), TextAlign::Left, px(20.)),
            Some(vec![(0, px(0.)..px(20.))])
        );
    }

    #[test]
    fn wrapped_ltr_hit_testing_preserves_soft_wrap_affinity() {
        let shaped = make_shaped_line("abcd", &[(0, 0.), (1, 10.), (2, 20.), (3, 30.)], 40., &[]);
        let wrapped = WrappedLine {
            layout: Arc::new(WrappedLineLayout {
                unwrapped_layout: shaped.layout.clone(),
                wrap_boundaries: SmallVec::from_buf([WrapBoundary {
                    run_ix: 0,
                    glyph_ix: 2,
                }]),
                wrap_width: Some(px(20.)),
            }),
            text: shaped.text,
            decoration_runs: Vec::new(),
        };

        assert_eq!(
            wrapped.closest_caret_stop_for_position(
                point(px(19.), px(0.)),
                px(20.),
                TextAlign::Left,
                px(20.),
            ),
            Some((2, point(px(20.), px(0.))))
        );
        assert_eq!(
            wrapped.closest_caret_stop_for_position(
                point(px(1.), px(20.)),
                px(20.),
                TextAlign::Left,
                px(20.),
            ),
            Some((2, point(px(0.), px(20.))))
        );
    }

    #[test]
    fn wrapped_ltr_visual_navigation_uses_grapheme_stops() {
        let shaped = make_shaped_line("abc", &[(0, 0.), (1, 10.), (2, 20.)], 30., &[]);
        let wrapped = WrappedLine {
            layout: Arc::new(WrappedLineLayout {
                unwrapped_layout: shaped.layout.clone(),
                wrap_boundaries: SmallVec::new(),
                wrap_width: None,
            }),
            text: shaped.text,
            decoration_runs: Vec::new(),
        };

        assert_eq!(
            wrapped.visual_neighbor_for_position(
                0,
                point(px(0.), px(0.)),
                true,
                px(20.),
                TextAlign::Left,
                px(30.),
            ),
            Some((1, point(px(10.), px(0.))))
        );
    }

    #[test]
    fn wrapped_rtl_geometry_includes_leading_direction_marks() {
        let shaped = make_shaped_line("\u{200f}אב", &[(5, 0.), (3, 10.)], 20., &[]);
        let wrapped = WrappedLine {
            layout: Arc::new(WrappedLineLayout {
                unwrapped_layout: shaped.layout.clone(),
                wrap_boundaries: SmallVec::from_buf([WrapBoundary {
                    run_ix: 0,
                    glyph_ix: 1,
                }]),
                wrap_width: Some(px(10.)),
            }),
            text: shaped.text,
            decoration_runs: Vec::new(),
        };

        let spans = wrapped
            .bidi_x_ranges_for_range(0..5, px(20.), TextAlign::Left, px(10.))
            .expect("wrapped RTL text should expose selection geometry");
        assert!(
            spans
                .iter()
                .any(|(row, span)| *row == 1 && span.start < span.end)
        );
    }

    #[test]
    fn decoration_cursor_supports_visual_glyph_order() {
        let first = Hsla::white();
        let second = Hsla {
            h: 0.,
            s: 0.,
            l: 0.,
            a: 1.,
        };
        let runs = [
            DecorationRun {
                len: 2,
                color: second,
                background_color: Some(first),
                underline: None,
                strikethrough: None,
            },
            DecorationRun {
                len: 3,
                color: second,
                background_color: Some(second),
                underline: None,
                strikethrough: None,
            },
        ];
        let mut cursor = DecorationCursor::default();
        assert_eq!(
            cursor.seek(&runs, 4).1.and_then(|run| run.background_color),
            Some(second)
        );
        assert_eq!(
            cursor.seek(&runs, 0).1.and_then(|run| run.background_color),
            Some(first)
        );
        assert_eq!(
            cursor.seek(&runs, 5).1.and_then(|run| run.background_color),
            None
        );
    }

    #[test]
    fn zero_advance_background_has_visible_bounds() {
        let origin = point(px(12.), px(4.));
        let (adjusted, width) = background_bounds(origin, px(12.), px(8.));
        assert_eq!(adjusted, point(px(8.), px(4.)));
        assert_eq!(width, px(4.));
    }

    #[test]
    fn bidi_selection_ranges_follow_visual_order() {
        let line = make_shaped_line(
            "\u{5d0}\u{5d1}\u{5d2}",
            &[(0, 20.), (2, 10.), (4, 0.)],
            30.,
            &[],
        );
        assert_eq!(
            line.bidi_x_ranges_for_range(0..2),
            Some(vec![px(20.)..px(30.)])
        );
        assert_eq!(
            line.bidi_x_ranges_for_range(2..6),
            Some(vec![px(0.)..px(20.)])
        );
        assert_eq!(
            line.bidi_x_ranges_for_range(0..6),
            Some(vec![px(0.)..px(30.)])
        );
        assert_eq!(line.caret_x_for_index(0), px(30.));
        assert_eq!(line.caret_x_for_index(2), px(20.));
        assert_eq!(line.caret_x_for_index(4), px(10.));
        assert_eq!(line.caret_x_for_index(6), px(0.));
    }

    #[test]
    fn closest_caret_index_in_right_to_left_text() {
        let line = make_shaped_line(
            "\u{5d0}\u{5d1}\u{5d2}",
            &[(4, 0.), (2, 10.), (0, 20.)],
            30.,
            &[],
        );
        for (x, index) in [(0., 6), (9., 4), (21., 2), (30., 0), (-5., 6), (40., 0)] {
            assert_eq!(line.closest_caret_index_for_x(px(x)), index, "x={x}");
        }
    }

    #[test]
    fn visual_caret_navigation_skips_leading_direction_marks() {
        let line = make_shaped_line("\u{200f}אב", &[(5, 0.), (3, 10.)], 20., &[]);
        assert_eq!(line.visual_neighbor_index(0, false), 5);
        assert_eq!(line.visual_neighbor_index(5, true), 0);
    }

    #[test]
    fn visual_caret_navigation_follows_rtl_order() {
        let line = make_shaped_line("אבג", &[(4, 0.), (2, 10.), (0, 20.)], 30., &[]);
        assert_eq!(line.visual_neighbor_index(0, true), 0);
        assert_eq!(line.visual_neighbor_index(0, false), 2);
        assert_eq!(line.visual_neighbor_index(2, true), 0);
        assert_eq!(line.visual_neighbor_index(2, false), 4);
        assert_eq!(line.visual_neighbor_index(4, true), 2);
        assert_eq!(line.visual_neighbor_index(4, false), 6);
        assert_eq!(line.visual_neighbor_index(6, true), 4);
        assert_eq!(line.visual_neighbor_index(6, false), 6);
    }

    #[test]
    fn rtl_caret_geometry_respects_variable_cluster_advances() {
        let line = make_shaped_line("אבג", &[(4, 0.), (2, 7.), (0, 25.)], 40., &[]);

        assert_eq!(line.caret_x_for_index(0), px(40.));
        assert_eq!(line.caret_x_for_index(2), px(25.));
        assert_eq!(line.caret_x_for_index(4), px(7.));
        assert_eq!(line.caret_x_for_index(6), px(0.));
        assert_eq!(line.closest_caret_index_for_x(px(35.)), 0);
        assert_eq!(line.closest_caret_index_for_x(px(16.)), 2);
        assert_eq!(line.closest_caret_index_for_x(px(3.)), 6);
    }

    #[test]
    fn rtl_cluster_anchor_ignores_combining_mark_overhang() {
        // The second glyph belongs to the same grapheme but overhangs to the
        // left. The cluster anchor must remain the layout's base-glyph caret.
        let line = make_shaped_line("אְב", &[(4, 0.), (0, 10.), (0, 8.)], 20., &[]);
        assert_eq!(
            line.right_to_left_cluster_for_index(0),
            Some((0..4, px(10.)..px(20.)))
        );
        assert_eq!(line.caret_x_for_index(0), px(20.));
    }

    #[test]
    fn rtl_caret_geometry_keeps_combining_marks_in_one_grapheme() {
        let line = make_shaped_line("אְב", &[(0, 10.), (4, 0.)], 20., &[]);

        assert_eq!(line.caret_x_for_index(0), px(20.));
        assert_eq!(line.caret_x_for_index(4), px(10.));
        assert_eq!(line.caret_x_for_index(6), px(0.));
        assert_eq!(
            line.bidi_x_ranges_for_range(0..4),
            Some(vec![px(10.)..px(20.)])
        );
    }

    #[test]
    fn rtl_zero_advance_clusters_do_not_overlap_the_next_cluster() {
        // Shaping order is visual: index 4, then 2, then 0. Of the two
        // clusters at x=20, index 2 is zero-advance and index 0 owns 20..30.
        let line = make_shaped_line("אבג", &[(4, 10.), (2, 20.), (0, 20.)], 30., &[]);

        assert_eq!(
            line.right_to_left_cluster_for_index(0),
            Some((0..2, px(20.)..px(30.)))
        );
        assert_eq!(
            line.right_to_left_cluster_for_index(2),
            Some((2..4, px(20.)..px(20.)))
        );
        assert_eq!(
            line.right_to_left_cluster_for_index(4),
            Some((4..6, px(10.)..px(20.)))
        );
        assert_eq!(line.caret_x_for_index(0), px(30.));
        assert_eq!(line.caret_x_for_index(2), px(20.));
        assert_eq!(line.caret_x_for_index(4), px(20.));
        assert_eq!(line.caret_x_for_index(6), px(10.));
        assert_eq!(line.closest_caret_index_for_x(px(19.)), 4);
        assert_eq!(
            line.bidi_x_ranges_for_range(0..2),
            Some(vec![px(20.)..px(30.)])
        );
        assert_eq!(line.bidi_x_ranges_for_range(2..4), Some(vec![]));
        assert_eq!(
            line.bidi_x_ranges_for_range(4..6),
            Some(vec![px(10.)..px(20.)])
        );
    }

    #[test]
    fn leading_direction_mark_uses_the_first_visible_cluster_direction() {
        let line = make_shaped_line("\u{200f}אב", &[(5, 0.), (3, 10.)], 20., &[]);
        let cluster = line.right_to_left_cluster_for_index(0);
        assert!(cluster.is_some_and(|(bytes, _)| bytes == (0..5)));
        assert!(
            line.bidi_x_ranges_for_range(0..3)
                .is_some_and(|spans| !spans.is_empty())
        );
    }

    #[test]
    fn arabic_with_diacritics_and_latin_digits_has_logical_caret_geometry() {
        let line = make_shaped_line(
            "مَرْحَبًا 123",
            &[
                (0, 80.),
                (4, 70.),
                (8, 60.),
                (12, 50.),
                (16, 40.),
                (18, 30.),
                (19, 0.),
                (20, 10.),
                (21, 20.),
            ],
            90.,
            &[],
        );

        assert_eq!(line.caret_x_for_index(0), px(90.));
        assert_eq!(line.caret_x_for_index(18), px(40.));
        assert_eq!(line.caret_x_for_index(19), px(0.));
        assert_eq!(line.caret_x_for_index(20), px(10.));
        assert_eq!(line.caret_x_for_index(21), px(20.));
        assert_eq!(line.caret_x_for_index(22), px(30.));
        assert_eq!(
            line.bidi_x_ranges_for_range(0..18),
            Some(vec![px(40.)..px(90.)])
        );
        assert_eq!(
            line.bidi_x_ranges_for_range(19..22),
            Some(vec![px(0.)..px(30.)])
        );
    }

    #[test]
    fn digits_inside_right_to_left_text_run_left_to_right() {
        // Two Hebrew letters, a space, then "12": drawn as 1 2 space bet alef.
        let line = make_shaped_line(
            "\u{5d0}\u{5d1} 12",
            &[(5, 0.), (6, 10.), (4, 20.), (2, 30.), (0, 40.)],
            50.,
            &[],
        );
        assert_eq!(line.caret_x_for_index(5), px(0.));
        assert_eq!(line.caret_x_for_index(6), px(10.));
        assert_eq!(line.closest_caret_index_for_x(px(9.)), 6);
    }

    #[test]
    fn mixed_direction_visual_navigation_preserves_caret_affinity() {
        let line = make_shaped_line(
            "a \u{5d0}\u{5d1} b",
            &[(0, 0.), (1, 10.), (4, 20.), (2, 30.), (6, 40.), (7, 50.)],
            60.,
            &[],
        );
        assert_eq!(line.closest_caret_stop_for_x(px(20.)), (2, px(20.)));
        assert_eq!(line.closest_caret_stop_for_x(px(40.)), (2, px(40.)));
        assert_eq!(
            line.adjacent_grapheme_range_for_caret(2, px(20.), true),
            Some(4..6)
        );
        assert_eq!(
            line.adjacent_grapheme_range_for_caret(2, px(40.), false),
            Some(2..4)
        );
        assert_eq!(
            line.adjacent_grapheme_range_for_caret(6, px(20.), false),
            Some(1..2)
        );
        assert_eq!(
            line.adjacent_grapheme_range_for_caret(2, px(40.), true),
            Some(6..7)
        );
        let mut caret = (0, px(0.));
        for expected in [
            (1, 10.),
            (2, 20.),
            (6, 20.),
            (4, 30.),
            (2, 40.),
            (6, 40.),
            (7, 50.),
            (8, 60.),
        ] {
            caret = line
                .visual_neighbor_for_caret(caret.0, caret.1, true)
                .expect("a visual caret stop exists");
            assert_eq!(caret, (expected.0, px(expected.1)));
        }
        for expected in [
            (7, 50.),
            (6, 40.),
            (2, 40.),
            (4, 30.),
            (6, 20.),
            (2, 20.),
            (1, 10.),
            (0, 0.),
        ] {
            caret = line
                .visual_neighbor_for_caret(caret.0, caret.1, false)
                .expect("a visual caret stop exists");
            assert_eq!(caret, (expected.0, px(expected.1)));
        }
    }

    #[test]
    fn mixed_direction_selection_returns_disjoint_visual_spans() {
        let line = make_shaped_line(
            "a \u{5d0}\u{5d1} b",
            &[(0, 0.), (1, 10.), (4, 20.), (2, 30.), (6, 40.), (7, 50.)],
            60.,
            &[],
        );
        assert_eq!(
            line.bidi_x_ranges_for_range(0..4),
            Some(vec![px(0.)..px(20.), px(30.)..px(40.)])
        );
    }

    #[gpui::test]
    fn right_to_left_cell_preserves_context_and_cluster_width(cx: &mut TestAppContext) {
        let mut cx = cx.add_empty_window();
        let color = hsla(0., 0., 0., 1.);
        let line = make_shaped_line(
            "a \u{5d0}\u{5d1} b",
            &[(0, 0.), (1, 10.), (4, 20.), (2, 30.), (6, 40.), (7, 50.)],
            60.,
            &[],
        );

        cx.update(|window, _| {
            let (span, cell) = line
                .right_to_left_cell_for_index(2, color, window)
                .expect("RTL glyph cluster exists");
            assert_eq!(span, px(30.)..px(40.));
            assert_eq!(cell.width(), px(10.));
            assert_eq!(cell.text, line.text);
            assert!(
                line.right_to_left_cell_for_index(0, color, window)
                    .is_none()
            );
            assert!(
                line.right_to_left_cell_for_index(line.len(), color, window)
                    .is_none()
            );
            assert!(
                line.with_len(4)
                    .right_to_left_cell_for_index(2, color, window)
                    .is_none()
            );
        });
    }

    #[gpui::test]
    fn arabic_shaping_produces_valid_visual_caret_and_selection_geometry(cx: &mut TestAppContext) {
        let mut cx = cx.add_empty_window();
        cx.update(|window, _| {
            let text = "مَرْحَبًا 123";
            let line = window.text_system().shape_line(
                SharedString::new(text),
                px(16.),
                &[TextRun {
                    len: text.len(),
                    font: font("Lilex"),
                    color: black(),
                    ..TextRun::default()
                }],
                None,
            );
            assert_eq!(line.len(), text.len());
            for (index, _) in text.grapheme_indices(true) {
                let caret = line.caret_x_for_index(index);
                assert!(
                    caret >= px(-100.) && caret <= line.width() + px(100.),
                    "caret at byte {index} is outside the shaped line: {caret:?}"
                );
            }
            let spans = line
                .bidi_x_ranges_for_range(0..text.len())
                .expect("Arabic text should expose bidi selection geometry");
            assert!(!spans.is_empty());
            for span in spans {
                assert!(span.start <= span.end);
                assert!(span.start >= px(-100.));
                assert!(span.end <= line.width() + px(100.));
            }
        });
    }

    #[gpui::test]
    fn test_underline_handler_matches_default_paint(cx: &mut TestAppContext) {
        test_underline_handler_at_scales(cx, |window, cx| {
            let first_style = UnderlineStyle {
                thickness: px(1.),
                color: Some(hsla(0., 1., 0.5, 1.)),
                wavy: true,
            };
            let last_style = UnderlineStyle {
                color: Some(hsla(0.5, 1., 0.5, 1.)),
                wavy: false,
                ..first_style
            };
            let fallback_style = UnderlineStyle {
                color: Some(black()),
                ..first_style
            };
            let decoration = DecorationRun {
                len: 1,
                color: black(),
                background_color: None,
                underline: Some(first_style),
                strikethrough: None,
            };
            let line = underline_test_line(
                "aébcde",
                &[
                    decoration.clone(),
                    DecorationRun {
                        len: 2,
                        ..decoration.clone()
                    },
                    DecorationRun {
                        underline: None,
                        ..decoration.clone()
                    },
                    DecorationRun {
                        underline: Some(UnderlineStyle {
                            color: None,
                            ..first_style
                        }),
                        ..decoration.clone()
                    },
                    DecorationRun {
                        underline: Some(last_style),
                        ..decoration.clone()
                    },
                    DecorationRun {
                        underline: Some(last_style),
                        ..decoration
                    },
                ],
                false,
                window,
            );
            assert_eq!(line.width(), px(48.));
            for origin_x in [-3.25, 0., 4.25] {
                for (align, align_width, offset) in [
                    (TextAlign::Left, None, 0.),
                    (TextAlign::Center, None, 0.),
                    (TextAlign::Right, None, 0.),
                    (TextAlign::Left, Some(px(96.)), 0.),
                    (TextAlign::Center, Some(px(96.)), 24.),
                    (TextAlign::Right, Some(px(96.)), 48.),
                ] {
                    let origin = point(px(origin_x), px(12.25));
                    let line_height = px(20.);
                    window.clear_painted_scene();
                    line.paint(origin, line_height, align, align_width, window, cx)
                        .unwrap();
                    let original = window.flatten_painted_scene().underlines.clone();
                    window.clear_painted_scene();
                    line.layout
                        .paint(
                            origin,
                            line_height,
                            align,
                            align_width,
                            &line.decoration_runs,
                            window,
                            cx,
                        )
                        .unwrap();
                    assert_underline_primitives_eq(
                        &window.flatten_painted_scene().underlines,
                        &original,
                    );

                    window.clear_painted_scene();
                    let mut strokes = Vec::new();
                    line.paint_with_underline_handler(
                        origin,
                        line_height,
                        align,
                        align_width,
                        window,
                        cx,
                        |range, origin, width, style, window| {
                            strokes.push((range, origin, width, *style));
                            window.paint_underline(origin, width, style);
                        },
                    )
                    .unwrap();
                    let start = px(origin_x + offset);
                    let y = origin.y + underline_y_offset(line_height, line.ascent, line.descent);
                    assert_eq!(
                        strokes,
                        [
                            (0..3, point(start, y), px(16.), first_style),
                            (4..5, point(start + px(24.), y), px(8.), fallback_style),
                            (5..7, point(start + px(32.), y), px(16.), last_style),
                        ]
                    );
                    assert_underline_primitives_eq(
                        &window.flatten_painted_scene().underlines,
                        &original,
                    );

                    window.clear_painted_scene();
                    let mut captured = Vec::new();
                    line.paint_with_underline_handler(
                        origin,
                        line_height,
                        align,
                        align_width,
                        window,
                        cx,
                        |range, origin, width, style, _| {
                            captured.push((range, origin, width, *style))
                        },
                    )
                    .unwrap();
                    assert_eq!(captured, strokes);
                    assert_eq!(window.flatten_painted_scene().underlines.len(), 0);
                }
            }
            for text in ["", "abc"] {
                let line = underline_test_line(text, &[], false, window);
                let mut calls = 0;
                line.paint_with_underline_handler(
                    point(px(4.), px(10.)),
                    px(20.),
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                    |_, _, _, _, _| calls += 1,
                )
                .unwrap();
                assert_eq!(calls, 0);
            }
        });
    }

    #[gpui::test]
    fn test_underline_handler_reports_zero_advance_geometry(cx: &mut TestAppContext) {
        test_underline_handler_at_scales(cx, |window, cx| {
            let first_style = UnderlineStyle {
                thickness: px(1.),
                color: Some(black()),
                wavy: true,
            };
            let last_style = UnderlineStyle {
                wavy: false,
                ..first_style
            };
            let decoration = DecorationRun {
                len: 1,
                color: black(),
                background_color: None,
                underline: Some(first_style),
                strikethrough: None,
            };
            let line = underline_test_line(
                "ab",
                &[
                    decoration.clone(),
                    DecorationRun {
                        underline: Some(last_style),
                        ..decoration
                    },
                ],
                true,
                window,
            );
            let half_width = line.font_size / 2.;
            let origin = point(px(40.25), px(10.25));
            let line_height = px(20.);
            let y = origin.y + underline_y_offset(line_height, line.ascent, line.descent);
            for (align, offset) in [
                (TextAlign::Left, 0.),
                (TextAlign::Center, 16.),
                (TextAlign::Right, 32.),
            ] {
                window.clear_painted_scene();
                line.paint(origin, line_height, align, Some(px(32.)), window, cx)
                    .unwrap();
                let original = window.flatten_painted_scene().underlines.clone();
                window.clear_painted_scene();
                let mut strokes = Vec::new();
                line.paint_with_underline_handler(
                    origin,
                    line_height,
                    align,
                    Some(px(32.)),
                    window,
                    cx,
                    |range, origin, width, style, window| {
                        strokes.push((range, origin, width, *style));
                        window.paint_underline(origin, width, style);
                    },
                )
                .unwrap();
                let end = origin.x + px(offset);
                let start = point(end - half_width, y);
                let width = end - start.x;
                assert_eq!(
                    strokes,
                    [
                        (0..1, start, width, first_style),
                        (1..2, start, width, last_style),
                    ]
                );
                assert_underline_primitives_eq(
                    &window.flatten_painted_scene().underlines,
                    &original,
                );
            }
        });
    }

    #[gpui::test]
    fn test_underline_handler_matches_wrapped_paint(cx: &mut TestAppContext) {
        test_underline_handler_at_scales(cx, |window, cx| {
            let style = UnderlineStyle {
                thickness: px(1.),
                color: Some(black()),
                wavy: true,
            };
            for zero_advance in [false, true] {
                let line = underline_test_line(
                    "abcd",
                    &[DecorationRun {
                        len: 4,
                        color: black(),
                        background_color: None,
                        underline: Some(style),
                        strikethrough: None,
                    }],
                    zero_advance,
                    window,
                );
                let half_width = line.font_size / 2.;
                let origin = point(px(40.25), px(10.25));
                let line_height = px(20.);
                let y = origin.y + underline_y_offset(line_height, line.ascent, line.descent);
                let wrapped = WrappedLine {
                    layout: Arc::new(WrappedLineLayout {
                        unwrapped_layout: line.layout,
                        wrap_boundaries: SmallVec::from_buf([WrapBoundary {
                            run_ix: 0,
                            glyph_ix: 2,
                        }]),
                        wrap_width: Some(px(16.)),
                    }),
                    text: line.text,
                    decoration_runs: line.decoration_runs.into_vec(),
                };
                window.clear_painted_scene();
                wrapped
                    .paint(origin, line_height, TextAlign::Left, None, window, cx)
                    .unwrap();
                let original = window.flatten_painted_scene().underlines.clone();
                window.clear_painted_scene();
                let mut strokes = Vec::new();
                paint_line(
                    wrapped
                        .placed(line_height, TextAlign::Left, px(16.))
                        .at(origin),
                    &wrapped.decoration_runs,
                    window,
                    &mut |range, origin, width, style, window| {
                        strokes.push((range, origin, width, *style));
                        window.paint_underline(origin, width, style);
                    },
                )
                .unwrap();
                let (start, width) = if zero_advance {
                    let start = origin.x - half_width;
                    (start, origin.x - start)
                } else {
                    (origin.x, px(16.))
                };
                assert_eq!(
                    strokes,
                    [
                        (0..4, point(start, y), width, style),
                        (0..4, point(start, y + line_height), width, style),
                    ]
                );
                assert_underline_primitives_eq(
                    &window.flatten_painted_scene().underlines,
                    &original,
                );
            }
        });
    }

    #[gpui::test]
    fn wrapped_paint_uses_fractional_row_origins(cx: &mut TestAppContext) {
        test_underline_handler_at_scales(cx, |window, _| {
            let line = underline_test_line(
                "abcdefghijkl",
                &[DecorationRun {
                    len: 12,
                    color: black(),
                    background_color: None,
                    underline: Some(UnderlineStyle::default()),
                    strikethrough: None,
                }],
                false,
                window,
            );
            let wraps: Vec<_> = (1..12)
                .map(|glyph_ix| WrapBoundary {
                    run_ix: 0,
                    glyph_ix,
                })
                .collect();
            let origin = point(px(0.), px(10.25));
            let height = px(10.3);
            let offset = underline_y_offset(height, line.ascent, line.descent);
            let mut observed = Vec::new();
            paint_line(
                PlacedLine::new(&line.layout, &wraps, height, TextAlign::Left, line.width())
                    .at(origin),
                &line.decoration_runs,
                window,
                &mut |_, pos, _, _, _| observed.push(pos.y),
            )
            .unwrap();
            let expected: Vec<_> = (0usize..12)
                .map(|i| origin.y + height * i + offset)
                .collect();
            assert_eq!(observed, expected);
        });
    }

    #[gpui::test]
    fn test_aligned_wrapped_decorations(cx: &mut TestAppContext) {
        test_underline_handler_at_scales(cx, |window, cx| {
            let underline = UnderlineStyle {
                thickness: px(1.),
                color: Some(black()),
                wavy: true,
            };
            let strikethrough = StrikethroughStyle {
                thickness: px(1.),
                color: Some(black()),
            };
            let origin = point(px(40.25), px(10.25));
            let line_height = px(20.);
            for decorated_len in [3, 5] {
                let line = underline_test_line(
                    "abcde",
                    &[DecorationRun {
                        len: decorated_len,
                        color: black(),
                        background_color: Some(black()),
                        underline: Some(underline),
                        strikethrough: Some(strikethrough),
                    }],
                    false,
                    window,
                );
                let underline_y = underline_y_offset(line_height, line.ascent, line.descent);
                let baseline_y = (line_height - line.ascent - line.descent) / 2. + line.ascent;
                let strikethrough_y = (line.ascent * 0.5 + baseline_y) * 0.5;
                let wrapped = WrappedLine {
                    layout: Arc::new(WrappedLineLayout {
                        unwrapped_layout: line.layout,
                        wrap_boundaries: SmallVec::from_buf([WrapBoundary {
                            run_ix: 0,
                            glyph_ix: 3,
                        }]),
                        wrap_width: Some(px(32.)),
                    }),
                    text: line.text,
                    decoration_runs: line.decoration_runs.into_vec(),
                };
                for (align, offsets) in [
                    (TextAlign::Center, [px(4.), px(8.)]),
                    (TextAlign::Right, [px(8.), px(16.)]),
                ] {
                    window.clear_painted_scene();
                    wrapped
                        .paint_background(origin, line_height, align, None, window, cx)
                        .unwrap();
                    wrapped
                        .paint(origin, line_height, align, None, window, cx)
                        .unwrap();
                    let scene = window.flatten_painted_scene();
                    let backgrounds = scene.quads.clone();
                    let strokes = scene.underlines.clone();

                    window.clear_painted_scene();
                    let row_count = if decorated_len == 3 { 1 } else { 2 };
                    for row in 0..row_count {
                        let x = origin.x + offsets[row];
                        let y = origin.y + line_height * row as f32;
                        let width = [px(24.), px(16.)][row];
                        window.paint_quad(fill(
                            Bounds {
                                origin: point(x, y),
                                size: size(width, line_height),
                            },
                            black(),
                        ));
                        window.paint_underline(point(x, y + underline_y), width, &underline);
                        window.paint_strikethrough(
                            point(x, y + strikethrough_y),
                            width,
                            &strikethrough,
                        );
                    }
                    let scene = window.flatten_painted_scene();
                    assert_eq!(backgrounds.len(), scene.quads.len());
                    for (actual, expected) in backgrounds.iter().zip(&scene.quads) {
                        assert_eq!(actual.bounds, expected.bounds, "{align:?}, {decorated_len}");
                    }
                    assert_eq!(strokes.len(), scene.underlines.len());
                    for (actual, expected) in strokes.iter().zip(&scene.underlines) {
                        assert_eq!(actual.bounds, expected.bounds, "{align:?}, {decorated_len}");
                        assert_eq!(actual.wavy, expected.wavy);
                    }
                }
            }
        });
    }

    #[gpui::test]
    fn test_underline_coalesces_adjacent_runs_with_resolved_color(cx: &mut TestAppContext) {
        test_underline_handler_at_scales(cx, |window, cx| {
            let origin = point(px(0.), px(0.));
            let line_height = px(20.);
            let text_color = hsla(0.5, 1., 0.5, 1.);
            let other_color = hsla(0.8, 1., 0.5, 1.);
            let inherited_underline = UnderlineStyle {
                thickness: px(1.),
                color: None,
                wavy: false,
            };

            // Case 1: Adjacent runs with `color: None` underline and the same
            // `style_run.color`, differing only in `background_color`.
            // The resolved underline color is the same, so they should coalesce.
            let line = underline_test_line(
                "abcdef",
                &[
                    DecorationRun {
                        len: 3,
                        color: text_color,
                        background_color: Some(black()),
                        underline: Some(inherited_underline),
                        strikethrough: None,
                    },
                    DecorationRun {
                        len: 3,
                        color: text_color,
                        background_color: None,
                        underline: Some(inherited_underline),
                        strikethrough: None,
                    },
                ],
                false,
                window,
            );
            let mut ranges = Vec::new();
            window.clear_painted_scene();
            line.paint_with_underline_handler(
                origin,
                line_height,
                TextAlign::Left,
                None,
                window,
                cx,
                |range, _, _, _, _| ranges.push(range),
            )
            .unwrap();
            assert_eq!(
                ranges,
                [0..6],
                "adjacent runs with inherited underline color and same text color should coalesce"
            );

            // Case 2: `color: None` followed by explicit `color: Some(same_color)`.
            // Both resolve to the same effective color, so they should coalesce.
            let line = underline_test_line(
                "abcdef",
                &[
                    DecorationRun {
                        len: 3,
                        color: text_color,
                        background_color: None,
                        underline: Some(UnderlineStyle {
                            color: None,
                            ..inherited_underline
                        }),
                        strikethrough: None,
                    },
                    DecorationRun {
                        len: 3,
                        color: text_color,
                        background_color: None,
                        underline: Some(UnderlineStyle {
                            color: Some(text_color),
                            ..inherited_underline
                        }),
                        strikethrough: None,
                    },
                ],
                false,
                window,
            );
            let mut ranges = Vec::new();
            window.clear_painted_scene();
            line.paint_with_underline_handler(
                origin,
                line_height,
                TextAlign::Left,
                None,
                window,
                cx,
                |range, _, _, _, _| ranges.push(range),
            )
            .unwrap();
            assert_eq!(
                ranges,
                [0..6],
                "underline color: None and Some(same_color) should coalesce"
            );

            // Case 3: `color: None` underline with different `style_run.color`.
            // The resolved colors differ, so they should split.
            let line = underline_test_line(
                "abcdef",
                &[
                    DecorationRun {
                        len: 3,
                        color: text_color,
                        background_color: None,
                        underline: Some(inherited_underline),
                        strikethrough: None,
                    },
                    DecorationRun {
                        len: 3,
                        color: other_color,
                        background_color: None,
                        underline: Some(inherited_underline),
                        strikethrough: None,
                    },
                ],
                false,
                window,
            );
            let mut ranges = Vec::new();
            window.clear_painted_scene();
            line.paint_with_underline_handler(
                origin,
                line_height,
                TextAlign::Left,
                None,
                window,
                cx,
                |range, _, _, _, _| ranges.push(range),
            )
            .unwrap();
            assert_eq!(
                ranges,
                [0..3, 3..6],
                "adjacent runs with different effective underline colors should split"
            );
        });
    }

    #[gpui::test]
    fn test_strikethrough_coalesces_adjacent_runs_with_resolved_color(cx: &mut TestAppContext) {
        test_underline_handler_at_scales(cx, |window, cx| {
            let origin = point(px(0.), px(0.));
            let line_height = px(20.);
            let text_color = hsla(0.5, 1., 0.5, 1.);
            let other_color = hsla(0.8, 1., 0.5, 1.);
            let inherited_strikethrough = StrikethroughStyle {
                thickness: px(1.),
                color: None,
            };

            // Case 1: Adjacent runs with `color: None` strikethrough and the same
            // `style_run.color`, differing only in `background_color`.
            // The resolved strikethrough color is the same, so they should coalesce
            // into a single primitive.
            let line = underline_test_line(
                "abcdef",
                &[
                    DecorationRun {
                        len: 3,
                        color: text_color,
                        background_color: Some(black()),
                        underline: None,
                        strikethrough: Some(inherited_strikethrough),
                    },
                    DecorationRun {
                        len: 3,
                        color: text_color,
                        background_color: None,
                        underline: None,
                        strikethrough: Some(inherited_strikethrough),
                    },
                ],
                false,
                window,
            );
            window.clear_painted_scene();
            line.paint(origin, line_height, TextAlign::Left, None, window, cx)
                .unwrap();
            let scene = window.flatten_painted_scene();
            assert_eq!(
                scene.underlines.len(),
                1,
                "adjacent runs with inherited strikethrough color and same text color should coalesce into one primitive"
            );

            // Case 2: `color: None` followed by explicit `color: Some(same_color)`.
            // Both resolve to the same effective color, so they should coalesce.
            let line = underline_test_line(
                "abcdef",
                &[
                    DecorationRun {
                        len: 3,
                        color: text_color,
                        background_color: None,
                        underline: None,
                        strikethrough: Some(StrikethroughStyle {
                            color: None,
                            ..inherited_strikethrough
                        }),
                    },
                    DecorationRun {
                        len: 3,
                        color: text_color,
                        background_color: None,
                        underline: None,
                        strikethrough: Some(StrikethroughStyle {
                            color: Some(text_color),
                            ..inherited_strikethrough
                        }),
                    },
                ],
                false,
                window,
            );
            window.clear_painted_scene();
            line.paint(origin, line_height, TextAlign::Left, None, window, cx)
                .unwrap();
            let scene = window.flatten_painted_scene();
            assert_eq!(
                scene.underlines.len(),
                1,
                "strikethrough color: None and Some(same_color) should coalesce into one primitive"
            );

            // Case 3: `color: None` strikethrough with different `style_run.color`.
            // The resolved colors differ, so they should split into two primitives.
            let line = underline_test_line(
                "abcdef",
                &[
                    DecorationRun {
                        len: 3,
                        color: text_color,
                        background_color: None,
                        underline: None,
                        strikethrough: Some(inherited_strikethrough),
                    },
                    DecorationRun {
                        len: 3,
                        color: other_color,
                        background_color: None,
                        underline: None,
                        strikethrough: Some(inherited_strikethrough),
                    },
                ],
                false,
                window,
            );
            window.clear_painted_scene();
            line.paint(origin, line_height, TextAlign::Left, None, window, cx)
                .unwrap();
            let scene = window.flatten_painted_scene();
            assert_eq!(
                scene.underlines.len(),
                2,
                "adjacent runs with different effective strikethrough colors should split into two primitives"
            );
        });
    }

    #[gpui::test]
    fn reordered_decorations_follow_source_clusters(cx: &mut TestAppContext) {
        test_underline_handler_at_scales(cx, |window, cx| {
            let line = make_shaped_line(
                "אב",
                &[(2, 0.), (0, 10.)],
                20.,
                &[
                    DecorationRun {
                        len: 2,
                        color: black(),
                        background_color: Some(black()),
                        underline: Some(UnderlineStyle::default()),
                        strikethrough: None,
                    },
                    DecorationRun {
                        len: 2,
                        color: black(),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    },
                ],
            );
            window.clear_painted_scene();
            let origin = point(px(4.), px(4.));
            line.paint_background(origin, px(20.), TextAlign::Left, None, window, cx)
                .unwrap();
            let mut segments = Vec::new();
            paint_line(
                line.layout
                    .placement(origin, px(20.), TextAlign::Left, None),
                &line.decoration_runs,
                window,
                &mut |range, pos, width, _, _| {
                    segments.push((range, pos.x, width));
                },
            )
            .unwrap();
            assert_eq!(segments, [(0..2, px(14.), px(10.))]);
            assert_eq!(window.flatten_painted_scene().quads.len(), 1);
        });
    }

    #[test]
    fn test_split_at_invariants() {
        // Split "abcdef" at every possible byte index and verify structural invariants.
        let line = make_shaped_line(
            "abcdef",
            &[
                (0, 0.0),
                (1, 10.0),
                (2, 20.0),
                (3, 30.0),
                (4, 40.0),
                (5, 50.0),
            ],
            60.0,
            &[],
        );

        for i in 0..=6 {
            let (left, right) = line.split_at(i);

            assert_eq!(
                left.width() + right.width(),
                line.width(),
                "widths must sum at split={i}"
            );
            assert_eq!(
                left.len() + right.len(),
                line.len(),
                "lengths must sum at split={i}"
            );
            assert_eq!(
                format!("{}{}", left.text.as_ref(), right.text.as_ref()),
                "abcdef",
                "text must concatenate at split={i}"
            );
            assert_eq!(left.font_size, line.font_size, "font_size at split={i}");
            assert_eq!(right.ascent, line.ascent, "ascent at split={i}");
            assert_eq!(right.descent, line.descent, "descent at split={i}");
        }

        // Edge: split at 0 produces no left runs, full content on right
        let (left, right) = line.split_at(0);
        assert_eq!(left.runs.len(), 0);
        assert_eq!(right.runs[0].glyphs.len(), 6);

        // Edge: split at end produces full content on left, no right runs
        let (left, right) = line.split_at(6);
        assert_eq!(left.runs[0].glyphs.len(), 6);
        assert_eq!(right.runs.len(), 0);
    }

    #[test]
    fn test_split_at_glyph_rebasing() {
        // Two font runs (simulating a font fallback boundary at byte 3):
        //   run A (FontId 0): glyphs at bytes 0,1,2  positions 0,10,20
        //   run B (FontId 1): glyphs at bytes 3,4,5  positions 30,40,50
        // Successive splits simulate the incremental splitting done during wrap.
        let line = ShapedLine {
            layout: Arc::new(LineLayout {
                font_size: px(16.0),
                width: px(60.0),
                ascent: px(12.0),
                descent: px(4.0),
                runs: vec![
                    ShapedRun {
                        font_id: FontId(0),
                        glyphs: ShapedGlyphs::from_vec(vec![
                            ShapedGlyph {
                                id: GlyphId(0),
                                position: point(px(0.0), px(0.0)),
                                index: 0,
                                is_emoji: false,
                            },
                            ShapedGlyph {
                                id: GlyphId(0),
                                position: point(px(10.0), px(0.0)),
                                index: 1,
                                is_emoji: false,
                            },
                            ShapedGlyph {
                                id: GlyphId(0),
                                position: point(px(20.0), px(0.0)),
                                index: 2,
                                is_emoji: false,
                            },
                        ]),
                    },
                    ShapedRun {
                        font_id: FontId(1),
                        glyphs: ShapedGlyphs::from_vec(vec![
                            ShapedGlyph {
                                id: GlyphId(0),
                                position: point(px(30.0), px(0.0)),
                                index: 3,
                                is_emoji: false,
                            },
                            ShapedGlyph {
                                id: GlyphId(0),
                                position: point(px(40.0), px(0.0)),
                                index: 4,
                                is_emoji: false,
                            },
                            ShapedGlyph {
                                id: GlyphId(0),
                                position: point(px(50.0), px(0.0)),
                                index: 5,
                                is_emoji: false,
                            },
                        ]),
                    },
                ],
                len: 6,
            }),
            text: "abcdef".into(),
            decoration_runs: SmallVec::new(),
        };

        // First split at byte 2 — mid-run in run A
        let (first, remainder) = line.split_at(2);
        assert_eq!(first.text.as_ref(), "ab");
        assert_eq!(first.runs.len(), 1);
        assert_eq!(first.runs[0].font_id, FontId(0));

        // Remainder "cdef" should have two runs: tail of A (1 glyph) + all of B (3 glyphs)
        assert_eq!(remainder.text.as_ref(), "cdef");
        assert_eq!(remainder.runs.len(), 2);
        assert_eq!(remainder.runs[0].font_id, FontId(0));
        assert_eq!(remainder.runs[0].glyphs.len(), 1);
        assert_eq!(remainder.runs[0].glyphs[0].index, 0);
        assert_eq!(remainder.runs[0].glyphs[0].position.x, px(0.0));
        assert_eq!(remainder.runs[1].font_id, FontId(1));
        assert_eq!(remainder.runs[1].glyphs[0].index, 1);
        assert_eq!(remainder.runs[1].glyphs[0].position.x, px(10.0));

        // Second split at byte 2 within remainder — crosses the run boundary
        let (second, final_part) = remainder.split_at(2);
        assert_eq!(second.text.as_ref(), "cd");
        assert_eq!(final_part.text.as_ref(), "ef");
        assert_eq!(final_part.runs[0].glyphs[0].index, 0);
        assert_eq!(final_part.runs[0].glyphs[0].position.x, px(0.0));

        // Widths must sum across all three pieces
        assert_eq!(
            first.width() + second.width() + final_part.width(),
            line.width()
        );
    }

    #[test]
    fn test_split_at_decorations() {
        // Three decoration runs: red [0..2), green [2..5), blue [5..6).
        // Split at byte 3 — red goes entirely left, green straddles, blue goes entirely right.
        let red = Hsla {
            h: 0.0,
            s: 1.0,
            l: 0.5,
            a: 1.0,
        };
        let green = Hsla {
            h: 0.3,
            s: 1.0,
            l: 0.5,
            a: 1.0,
        };
        let blue = Hsla {
            h: 0.6,
            s: 1.0,
            l: 0.5,
            a: 1.0,
        };

        let line = make_shaped_line(
            "abcdef",
            &[
                (0, 0.0),
                (1, 10.0),
                (2, 20.0),
                (3, 30.0),
                (4, 40.0),
                (5, 50.0),
            ],
            60.0,
            &[
                DecorationRun {
                    len: 2,
                    color: red,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                },
                DecorationRun {
                    len: 3,
                    color: green,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                },
                DecorationRun {
                    len: 1,
                    color: blue,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                },
            ],
        );

        let (left, right) = line.split_at(3);

        // Left: red(2) + green(1) — green straddled, left portion has len 1
        assert_eq!(left.decoration_runs.len(), 2);
        assert_eq!(left.decoration_runs[0].len, 2);
        assert_eq!(left.decoration_runs[0].color, red);
        assert_eq!(left.decoration_runs[1].len, 1);
        assert_eq!(left.decoration_runs[1].color, green);

        // Right: green(2) + blue(1) — green straddled, right portion has len 2
        assert_eq!(right.decoration_runs.len(), 2);
        assert_eq!(right.decoration_runs[0].len, 2);
        assert_eq!(right.decoration_runs[0].color, green);
        assert_eq!(right.decoration_runs[1].len, 1);
        assert_eq!(right.decoration_runs[1].color, blue);
    }

    struct UnderlineHandlerTestView(Rc<dyn Fn(&mut Window, &mut App)>);

    impl Render for UnderlineHandlerTestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let paint = self.0.clone();
            canvas(
                |_, _, _| {},
                move |_, _, window, cx| {
                    window.with_element_opacity(Some(0.5), |window| paint(window, cx));
                },
            )
            .size_full()
        }
    }

    fn test_underline_handler_at_scales(
        cx: &mut TestAppContext,
        paint: impl Fn(&mut Window, &mut App) + 'static,
    ) {
        let window = cx.add_window(move |_, _| UnderlineHandlerTestView(Rc::new(paint)));
        for scale in [1., 1.25, 1.5, 2., 3.] {
            cx.platform()
                .expect_window(window.into())
                .simulate_scale_factor_change(scale);
            cx.update_window(window.into(), |_, window, cx| window.draw(cx))
                .unwrap();
        }
    }

    fn underline_test_line(
        text: &str,
        decorations: &[DecorationRun],
        zero_advance: bool,
        window: &Window,
    ) -> ShapedLine {
        let mut line = window.text_system().shape_line(
            SharedString::new(text),
            px(16.),
            &[TextRun {
                len: text.len(),
                font: font("Lilex"),
                color: black(),
                ..TextRun::default()
            }],
            None,
        );
        line.decoration_runs = SmallVec::from(decorations.to_vec());
        with_glyph_advance(line, if zero_advance { px(0.) } else { px(8.) })
    }

    fn with_glyph_advance(mut line: ShapedLine, advance: Pixels) -> ShapedLine {
        let layout = &line.layout;
        let mut runs = layout.runs.clone();
        // Multiplied, not summed, like the shaper positions glyphs exactly.
        let mut glyph_count = 0;
        for position in runs.iter_mut().flat_map(|run| run.glyphs.positions_mut()) {
            position.x = advance * glyph_count as f32;
            glyph_count += 1;
        }
        let width = advance * glyph_count as f32;
        line.layout = Arc::new(LineLayout {
            font_size: layout.font_size,
            width,
            ascent: layout.ascent,
            descent: layout.descent,
            runs,
            len: layout.len,
        });
        line
    }

    fn assert_underline_primitives_eq(actual: &[Underline], expected: &[Underline]) {
        assert_eq!(actual.len(), expected.len());
        for (actual, expected) in actual.iter().zip(expected) {
            assert_eq!(actual.bounds, expected.bounds);
            assert_eq!(actual.content_mask, expected.content_mask);
            assert_eq!(actual.color, expected.color);
            assert_eq!(actual.thickness, expected.thickness);
            assert_eq!(actual.wavy, expected.wavy);
            assert_eq!(actual.order, expected.order);
            assert_eq!(actual.wave_thickness, expected.wave_thickness);
        }
    }

    #[gpui::test]
    fn test_underline_stays_on_its_glyph_on_long_lines(cx: &mut TestAppContext) {
        const GLYPHS: usize = 20_000;
        let advance = px(8.1);
        // Scrolled far right, where an f32 steps by 1/64 px: summing the glyph steps drifts.
        let origin = point(px(100_000.), px(0.));
        test_underline_handler_at_scales(cx, move |window, cx| {
            let style = UnderlineStyle {
                thickness: px(1.),
                color: Some(black()),
                wavy: false,
            };
            let plain = DecorationRun {
                len: GLYPHS as u32 - 1,
                color: black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let underlined = DecorationRun {
                len: 1,
                underline: Some(style),
                ..plain
            };
            let line =
                underline_test_line(&"a".repeat(GLYPHS), &[plain, underlined], false, window);
            let line = with_glyph_advance(line, advance);
            let last_glyph_x = line.layout.runs[0].glyphs[GLYPHS - 1].position.x;

            let mut underline_x = None;
            line.paint_with_underline_handler(
                origin,
                px(20.),
                TextAlign::Left,
                None,
                window,
                cx,
                |_, start, _, _, _| underline_x = Some(start.x),
            )
            .unwrap();

            assert_eq!(underline_x, Some(origin.x + last_glyph_x));
        });
    }

    fn test_glyph_scenes(cx: &TestAppContext, paint: impl Fn(&mut Window, &mut App) + 'static) {
        let mut cx = cx
            .new_app_builder()
            .with_text_system(Arc::new(
                crate::text_system::font_resolution_tests::CountingTextSystem::new(1),
            ))
            .build();
        test_underline_handler_at_scales(&mut cx, paint);
        cx.quit();
        cx.run_until_parked();
    }

    fn decoration_columns(scene: &Scene) -> Vec<(i32, i32, ScaledPixels, Hsla, Option<bool>)> {
        let backgrounds = scene
            .quads
            .iter()
            .map(|quad| (quad.bounds, quad.background.solid, None));
        let strokes = scene
            .underlines
            .iter()
            .map(|stroke| (stroke.bounds, stroke.color, Some(stroke.wavy.as_bool())));
        let mut columns = Vec::new();
        for (bounds, color, wavy) in backgrounds.chain(strokes) {
            assert!(bounds.size.width.0 > 0. && bounds.size.height.0 > 0.);
            for x in bounds.left().0 as i32..bounds.right().0 as i32 {
                columns.push((x, bounds.top().0 as i32, bounds.size.height, color, wavy));
            }
        }
        columns.sort_unstable_by_key(|&(x, y, _, _, _)| (y, x));
        columns
    }

    #[derive(Debug)]
    struct StyledSpan {
        paint_order: u8,
        new_run: bool,
        style: DecorationRun,
    }

    fn styled_span() -> impl Strategy<Value = StyledSpan> {
        (any::<u8>(), any::<[bool; 5]>(), 1u32..=3).prop_map(
            |(paint_order, [new_run, tinted, background, underline, strike], length)| {
                let color = if tinted {
                    hsla(0.5, 1., 0.5, 1.)
                } else {
                    black()
                };
                StyledSpan {
                    paint_order,
                    new_run,
                    style: DecorationRun {
                        len: 2 * length,
                        color,
                        background_color: background.then_some(color),
                        underline: underline.then_some(UnderlineStyle {
                            thickness: px(1.),
                            color: None,
                            wavy: true,
                        }),
                        strikethrough: strike.then_some(StrikethroughStyle {
                            thickness: px(1.),
                            color: Some(color),
                        }),
                    },
                }
            },
        )
    }

    #[gpui::property_test]
    fn decoration_coverage_matches_source_cells(
        cx: &mut TestAppContext,
        #[strategy = prop::collection::vec(styled_span(), 1..9)] spans: Vec<StyledSpan>,
        #[strategy = 1usize..9] columns: usize,
    ) {
        let cells: Vec<_> = spans
            .iter()
            .enumerate()
            .flat_map(|(i, span)| std::iter::repeat_n(i, span.style.len as usize / 2))
            .collect();
        let mut order: Vec<_> = (0..cells.len()).collect();
        order.sort_by_key(|&i| spans[cells[i]].paint_order);
        let mut layout = LineLayout {
            font_size: px(16.),
            ascent: px(12.),
            descent: px(4.),
            width: px(8.) * cells.len(),
            len: cells.len() * 2,
            runs: Vec::new(),
        };
        let mut wraps = SmallVec::new();
        for (i, &source) in order.iter().enumerate() {
            if i == 0 || spans[cells[source]].new_run {
                layout.runs.push(ShapedRun {
                    font_id: FontId(1),
                    glyphs: ShapedGlyphs::default(),
                });
            }
            if i > 0 && i % columns == 0 {
                wraps.push(WrapBoundary {
                    run_ix: layout.runs.len() - 1,
                    glyph_ix: layout.runs.last().unwrap().glyphs.len(),
                });
            }
            layout.runs.last_mut().unwrap().glyphs.push(ShapedGlyph {
                id: GlyphId(source as u32 + 1),
                index: 2 * source,
                position: point(px(8.) * i, px(0.)),
                is_emoji: false,
            });
        }
        let width = px(80.);
        let line = WrappedLine {
            layout: Arc::new(WrappedLineLayout {
                unwrapped_layout: Arc::new(layout),
                wrap_boundaries: wraps,
                wrap_width: Some(width),
            }),
            text: "é".repeat(cells.len()).into(),
            decoration_runs: spans.into_iter().map(|span| span.style).collect(),
        };
        test_glyph_scenes(cx, move |window, cx| {
            let origin = point(px(8.), px(8.));
            let height = px(20.);
            for (align, fraction) in [
                (TextAlign::Left, 0.),
                (TextAlign::Center, 0.5),
                (TextAlign::Right, 1.),
            ] {
                window.clear_painted_scene();
                line.paint_background(origin, height, align, None, window, cx)
                    .unwrap();
                line.paint(origin, height, align, None, window, cx).unwrap();
                let scene = window.flatten_painted_scene();
                let actual = decoration_columns(scene);
                let sprites = scene.monochrome_sprites.clone();
                assert_eq!(sprites.len(), cells.len());
                window.clear_painted_scene();
                for (row, chunk) in order.chunks(columns).enumerate() {
                    let left = origin.x + (width - px(8.) * chunk.len()) * fraction;
                    let y = origin.y + height * row;
                    for (col, &source) in chunk.iter().enumerate() {
                        let x = left + px(8.) * col;
                        let style = &line.decoration_runs[cells[source]];
                        if let Some(color) = style.background_color {
                            window.paint_quad(fill(
                                Bounds::new(point(x, y), size(px(8.), height)),
                                color,
                            ));
                        }
                        if let Some(underline) = style.underline {
                            window.paint_underline(
                                point(x, y + underline_y_offset(height, px(12.), px(4.))),
                                px(8.),
                                &UnderlineStyle {
                                    color: Some(style.color),
                                    ..underline
                                },
                            );
                        }
                        if let Some(strike) = style.strikethrough {
                            window.paint_strikethrough(point(x, y + px(10.)), px(8.), &strike);
                        }
                        window
                            .paint_glyph(
                                point(x, y + px(14.)),
                                FontId(1),
                                GlyphId(source as u32 + 1),
                                px(16.),
                                style.color,
                            )
                            .unwrap();
                    }
                }
                let scene = window.flatten_painted_scene();
                assert_eq!(actual, decoration_columns(scene), "{align:?}");
                assert_eq!(sprites.len(), scene.monochrome_sprites.len());
                for (actual, expected) in sprites.iter().zip(&scene.monochrome_sprites) {
                    assert_eq!(
                        (actual.bounds, actual.color, actual.tile),
                        (expected.bounds, expected.color, expected.tile)
                    );
                }
            }
        });
    }

    #[gpui::test]
    fn test_glyphs_left_of_the_window_keep_their_subpixel_position(cx: &mut TestAppContext) {
        test_glyph_scenes(cx, |window, _| {
            let scale = window.scale_factor();
            for quarter in 0..4 {
                let device_x = quarter as f32 / 4. - 2.;
                window.clear_painted_scene();
                for x in [device_x, device_x + 10.] {
                    window
                        .paint_glyph(
                            point(px(x / scale), px(14.)),
                            FontId(1),
                            GlyphId(1),
                            px(16.),
                            black(),
                        )
                        .unwrap();
                }
                let sprites = &window.flatten_painted_scene().monochrome_sprites;
                assert_eq!(sprites.len(), 2);
                let (left, right) = (&sprites[0], &sprites[1]);
                assert_eq!(left.tile, right.tile, "device_x={device_x}");
                assert_eq!(
                    right.bounds.origin.x.0 - left.bounds.origin.x.0,
                    10.,
                    "device_x={device_x}"
                );
            }
        });
    }

    #[gpui::property_test]
    fn row_culling_preserves_masked_sprites(
        cx: &mut TestAppContext,
        #[strategy = 2usize..10] rows: usize,
        #[strategy = 1usize..6] columns: usize,
        #[strategy = 100u16..250] tenths: u16,
        #[strategy = -5i8..=5] offset: i8,
    ) {
        check_row_culling(
            cx,
            rows,
            columns,
            px(f32::from(tenths) / 10.),
            px(f32::from(offset)),
            Vec::new(),
        );
    }

    #[gpui::test]
    fn test_lines_outside_the_content_mask_paint_the_same_glyphs(cx: &mut TestAppContext) {
        let origins: Vec<_> = (-40..=40)
            .map(|step| px(100. + step as f32 * 1.75))
            .collect();
        check_row_culling(cx, 2, 3, px(20.), px(0.), origins);
    }

    fn check_row_culling(
        cx: &TestAppContext,
        rows: usize,
        columns: usize,
        height: Pixels,
        offset: Pixels,
        origins: Vec<Pixels>,
    ) {
        test_glyph_scenes(cx, move |window, _| {
            let len = rows * columns;
            let mut layout = LineLayout {
                font_size: px(16.),
                ascent: px(12.),
                descent: px(4.),
                width: px(8.) * len,
                len,
                runs: Vec::new(),
            };
            let split = len / 2;
            for (range, font_id) in [(0..split, FontId(500)), (split..len, FontId(1))] {
                layout.runs.push(ShapedRun {
                    font_id,
                    glyphs: range
                        .map(|index| ShapedGlyph {
                            id: GlyphId(index as u32 + 1),
                            index,
                            is_emoji: false,
                            position: point(px(8.) * index, offset),
                        })
                        .collect(),
                });
            }
            let wraps: Vec<_> = (1..rows)
                .map(|i| {
                    let start = i * columns;
                    let run_ix = usize::from(start >= split);
                    WrapBoundary {
                        run_ix,
                        glyph_ix: start - run_ix * split,
                    }
                })
                .collect();
            let plain = DecorationRun {
                len: layout.len as u32,
                color: black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let bounds = Bounds::new(point(px(0.), px(100.)), size(px(200.), px(30.)));
            window.with_content_mask(Some(crate::ContentMask { bounds }), |window| {
                let mask = window.content_mask().bounds;
                let last = height * (rows - 1);
                let placed =
                    PlacedLine::new(&layout, &wraps, height, TextAlign::Left, layout.width);
                let sprites = |window: &mut Window| {
                    window
                        .flatten_painted_scene()
                        .monochrome_sprites
                        .iter()
                        .map(|glyph| (glyph.bounds, glyph.tile, glyph.color, glyph.content_mask))
                        .collect::<Vec<_>>()
                };
                let baseline = layout.baseline_offset(height);
                let edges = [
                    mask.top() - last - baseline - offset - px(10.),
                    mask.top() - last - baseline - offset,
                    mask.top() - last,
                    mask.top(),
                    mask.bottom(),
                ];
                let mut visible = false;
                for y in edges
                    .into_iter()
                    .flat_map(|edge| [px(edge.0.next_down()), edge, px(edge.0.next_up())])
                    .chain(origins.iter().copied())
                {
                    window.clear_painted_scene();
                    paint_line(
                        placed.at(point(px(4.), y)),
                        std::slice::from_ref(&plain),
                        window,
                        &mut |_, _, _, _, _| {},
                    )
                    .unwrap();
                    let actual = sprites(window);
                    window.clear_painted_scene();
                    for index in 0..len {
                        let origin = point(
                            px(4.) + px(8.) * (index % columns),
                            y + height * (index / columns) + baseline + offset,
                        );
                        window
                            .paint_glyph(
                                origin,
                                if index < split {
                                    FontId(500)
                                } else {
                                    FontId(1)
                                },
                                GlyphId(index as u32 + 1),
                                layout.font_size,
                                black(),
                            )
                            .unwrap();
                    }
                    let expected = sprites(window);
                    assert_eq!(actual, expected, "y={y:?}");
                    visible |= !expected.is_empty();
                }
                assert!(visible);
            });
        });
    }

    #[test]
    fn test_cursor_preserves_shaping_metadata_across_runs() {
        let line = ShapedLine {
            layout: Arc::new(LineLayout {
                font_size: px(16.0),
                width: px(50.0),
                ascent: px(12.0),
                descent: px(4.0),
                runs: vec![
                    ShapedRun {
                        font_id: FontId(3),
                        glyphs: ShapedGlyphs::from_vec(vec![
                            ShapedGlyph {
                                id: GlyphId(11),
                                position: point(px(0.0), px(1.0)),
                                index: 0,
                                is_emoji: true,
                            },
                            ShapedGlyph {
                                id: GlyphId(12),
                                position: point(px(17.0), px(1.0)),
                                index: 1,
                                is_emoji: false,
                            },
                            ShapedGlyph {
                                id: GlyphId(13),
                                position: point(px(19.0), px(-1.0)),
                                index: 1,
                                is_emoji: false,
                            },
                        ]),
                    },
                    ShapedRun {
                        font_id: FontId(8),
                        glyphs: ShapedGlyphs::from_vec(vec![
                            ShapedGlyph {
                                id: GlyphId(21),
                                position: point(px(25.0), px(1.0)),
                                index: 5,
                                is_emoji: true,
                            },
                            ShapedGlyph {
                                id: GlyphId(22),
                                position: point(px(41.0), px(1.0)),
                                index: 7,
                                is_emoji: false,
                            },
                        ]),
                    },
                ],
                len: 10,
            }),
            text: "a😀bcdef".into(),
            decoration_runs: SmallVec::new(),
        };
        let mut cursor = line.cursor();
        let first = cursor.take_until(5);
        assert_eq!(first.text.as_ref(), "a😀");
        assert_eq!(first.runs[0].font_id, FontId(3));
        assert_eq!(first.runs[0].glyphs[0].id, GlyphId(11));
        assert!(first.runs[0].glyphs[0].is_emoji);
        assert_eq!(first.runs[0].glyphs[1].index, 1);
        assert_eq!(first.runs[0].glyphs[1].position, point(px(17.0), px(1.0)));
        assert_eq!(first.runs[0].glyphs.len(), 3);
        assert_eq!(first.runs[0].glyphs[2].index, 1);
        assert_eq!(first.runs[0].glyphs[2].position, point(px(19.0), px(-1.0)));
        assert_eq!(cursor.x_offset(), px(25.0));

        let second = cursor.take_until(7);
        assert_eq!(second.text.as_ref(), "bc");
        assert_eq!(second.runs[0].font_id, FontId(8));
        assert_eq!(second.runs[0].glyphs[0].id, GlyphId(21));
        assert_eq!(second.runs[0].glyphs[0].index, 0);
        assert_eq!(second.runs[0].glyphs[0].position, point(px(0.0), px(1.0)));
        assert_eq!(cursor.x_offset(), px(41.0));

        let final_part = cursor.take_until(10);
        assert_eq!(final_part.text.as_ref(), "def");
        assert_eq!(final_part.runs[0].font_id, FontId(8));
        assert_eq!(final_part.runs[0].glyphs[0].id, GlyphId(22));
        assert_eq!(final_part.runs[0].glyphs[0].index, 0);
        assert_eq!(
            final_part.runs[0].glyphs[0].position,
            point(px(0.0), px(1.0))
        );
    }

    #[test]
    fn test_split_at_descending_glyph_indices() {
        // A right-to-left run is shaped in visual order, so its byte indices descend.
        let line = make_shaped_line(
            "abcdef",
            &[
                (5, 0.0),
                (4, 10.0),
                (3, 20.0),
                (2, 30.0),
                (1, 40.0),
                (0, 50.0),
            ],
            60.0,
            &[],
        );

        for split in 0..=6 {
            let (left, right) = line.split_at(split);

            let left_indices: Vec<usize> = left
                .runs
                .iter()
                .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.index))
                .collect();
            let right_indices: Vec<usize> = right
                .runs
                .iter()
                .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.index))
                .collect();

            assert!(
                left_indices.iter().all(|index| *index < split),
                "left glyphs must precede split={split}: {left_indices:?}"
            );
            assert!(
                right_indices.iter().all(|index| *index < 6 - split),
                "right glyphs must be rebased below {} at split={split}: {right_indices:?}",
                6 - split
            );
            assert_eq!(
                left_indices.len() + right_indices.len(),
                6,
                "every glyph must land in exactly one half at split={split}"
            );
            assert_eq!(left.width() + right.width(), line.width());
        }
    }

    #[test]
    fn test_cursor_preserves_existing_visual_order_splitting() {
        let line = make_shaped_line("abc", &[(0, 0.0), (2, 10.0), (1, 20.0)], 30.0, &[]);
        let mut cursor = line.cursor();
        let mut remainder = line.clone();
        let mut previous_boundary = 0;
        for boundary in [0, 1, 2, 3] {
            let (expected, rest) = remainder.split_at(boundary - previous_boundary);
            let actual = cursor.take_until(boundary);
            assert_eq!(actual.text, expected.text);
            assert_eq!(actual.width(), expected.width());
            assert_eq!(actual.runs.len(), expected.runs.len());
            for (actual, expected) in actual.runs.iter().zip(&expected.runs) {
                assert_eq!(actual.font_id, expected.font_id);
                assert_eq!(actual.glyphs.len(), expected.glyphs.len());
                for (actual, expected) in actual.glyphs.iter().zip(&expected.glyphs) {
                    assert_eq!(actual.id, expected.id);
                    assert_eq!(actual.index, expected.index);
                    assert_eq!(actual.position, expected.position);
                }
            }
            assert_eq!(cursor.x_offset(), line.x_for_index(boundary));
            remainder = rest;
            previous_boundary = boundary;
        }
    }

    #[test]
    fn test_cursor_partitions_one_decoration_across_three_chunks() {
        let line = make_shaped_line(
            "abcdef",
            &[
                (0, 0.0),
                (1, 10.0),
                (2, 20.0),
                (3, 30.0),
                (4, 40.0),
                (5, 50.0),
            ],
            60.0,
            &[DecorationRun {
                len: 6,
                color: Hsla {
                    h: 0.2,
                    s: 0.4,
                    l: 0.6,
                    a: 1.0,
                },
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
        );
        let mut cursor = line.cursor();
        assert_eq!(cursor.take_until(2).decoration_runs[0].len, 2);
        assert_eq!(cursor.take_until(4).decoration_runs[0].len, 2);
        assert_eq!(cursor.take_until(6).decoration_runs[0].len, 2);
    }

    #[test]
    fn test_cursor_matches_successive_splits_at_ordered_boundaries() {
        let decorations: Vec<_> = [2, 0, 3, 1]
            .into_iter()
            .map(|len| DecorationRun {
                len,
                color: Hsla {
                    h: len as f32 / 10.0,
                    s: 0.5,
                    l: 0.5,
                    a: 1.0,
                },
                background_color: Some(black()),
                underline: None,
                strikethrough: None,
            })
            .collect();
        let line = make_shaped_line(
            "abcdef",
            &[(0, 5.0), (0, 5.0), (2, 15.0), (4, 25.0), (5, 35.0)],
            45.0,
            &decorations,
        );
        for first in 0..=line.len() {
            for second in first..=line.len() {
                let mut cursor = line.cursor();
                let mut remainder = line.clone();
                let mut previous_boundary = 0;
                let mut total_width = px(0.0);
                let mut text = String::new();
                for boundary in [first, second, line.len(), line.len()] {
                    let (expected, rest) = remainder.split_at(boundary - previous_boundary);
                    let actual = cursor.take_until(boundary);
                    assert_eq!(actual.text, expected.text);
                    assert_eq!(actual.len(), expected.len());
                    assert_eq!(actual.width(), expected.width());
                    assert_eq!(actual.runs.len(), expected.runs.len());
                    for (actual, expected) in actual.runs.iter().zip(&expected.runs) {
                        assert_eq!(actual.font_id, expected.font_id);
                        assert_eq!(actual.glyphs.len(), expected.glyphs.len());
                        for (actual, expected) in actual.glyphs.iter().zip(&expected.glyphs) {
                            assert_eq!(actual.id, expected.id);
                            assert_eq!(actual.index, expected.index);
                            assert_eq!(actual.position, expected.position);
                        }
                    }
                    assert_eq!(actual.decoration_runs.len(), expected.decoration_runs.len());
                    for (actual, expected) in
                        actual.decoration_runs.iter().zip(&expected.decoration_runs)
                    {
                        assert_eq!(actual.len, expected.len);
                        assert_eq!(actual.color, expected.color);
                        assert_eq!(actual.background_color, expected.background_color);
                    }
                    total_width += actual.width();
                    text.push_str(&actual.text);
                    remainder = rest;
                    previous_boundary = boundary;
                }
                assert_eq!(total_width, line.width());
                assert_eq!(text, line.text.as_ref());
            }
        }
    }

    proptest::proptest! {
        #[test]
        fn cursor_matches_compacted_source_spans(
            clusters in proptest::collection::vec((0u8..16, 1u8..16, 1usize..4), 1..20),
            cuts in proptest::collection::vec(proptest::prelude::any::<proptest::sample::Index>(), 2..7),
        ) {
            let text = "é".repeat(clusters.len());
            let mut order: Vec<_> = (0..clusters.len()).collect();
            order.sort_by_key(|&i| clusters[i].0);
            let mut x = 0.;
            let mut glyphs = Vec::new();
            for &i in &order {
                let (_, advance, count) = clusters[i];
                glyphs.extend(std::iter::repeat_n((2 * i, x), count));
                x += f32::from(advance);
            }
            let line = make_shaped_line(&text, &glyphs, x, &[]);
            let mut cursor = line.cursor();
            let mut ends: Vec<_> = cuts.iter().map(|cut| cut.index(clusters.len() + 1)).collect();
            ends.sort_unstable();
            ends.push(clusters.len());
            let mut start = 0;
            for end in ends {
                let piece = cursor.take_until(2 * end);
                let mut expected = Vec::new();
                let mut width = Pixels::ZERO;
                for &i in &order {
                    if (start..end).contains(&i) {
                        let (_, advance, count) = clusters[i];
                        expected.extend(std::iter::repeat_n((2 * (i - start), width), count));
                        width += px(f32::from(advance));
                    }
                }
                let actual: Vec<_> = piece.runs.iter().flat_map(|run| &run.glyphs)
                    .map(|glyph| (glyph.index, glyph.position.x)).collect();
                proptest::prop_assert_eq!(piece.text.as_ref(), &text[2 * start..2 * end]);
                proptest::prop_assert_eq!(piece.width(), width);
                proptest::prop_assert_eq!(actual, expected);
                start = end;
            }
        }
    }

    #[test]
    fn test_cursor_empty_chunks_and_repeated_boundaries() {
        let line = make_shaped_line("ab", &[(0, 5.0), (1, 15.0)], 20.0, &[]);
        let mut cursor = line.cursor();
        assert_eq!(cursor.take_until(0).text.as_ref(), "");
        assert_eq!(cursor.take_until(0).text.as_ref(), "");
        assert_eq!(cursor.take_until(1).text.as_ref(), "a");
        assert_eq!(cursor.take_until(2).text.as_ref(), "b");
        assert_eq!(cursor.take_until(2).text.as_ref(), "");
        let empty = make_shaped_line("", &[], 0.0, &[]);
        let piece = empty.cursor().take_until(0);
        assert!(piece.text.is_empty());
        assert!(piece.runs.is_empty());
        assert_eq!(piece.width(), px(0.0));
    }

    #[test]
    fn test_cursor_rejects_invalid_boundaries() {
        let line = make_shaped_line("é", &[(0, 0.0)], 10.0, &[]);
        let mut cursor = line.cursor();
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                cursor.take_until(1);
            }))
            .is_err()
        );
        let mut cursor = line.cursor();
        cursor.take_until(2);
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                cursor.take_until(0);
            }))
            .is_err()
        );
        let mut cursor = line.cursor();
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                cursor.take_until(3);
            }))
            .is_err()
        );
    }
}
