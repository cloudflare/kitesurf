// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Rects of the part of a text node between two DOM offsets. They come from its shaped glyphs,
//! because only those know kerning, ligatures and the order of mixed directions.

use std::ops::Range;

use wave_dom::flat_tree::flat_parent;
use wave_dom::{Document, NodeId};
use wave_text::bidi_segment::{
    collapse_whitespace_into, grapheme_boundaries, utf16_to_utf8_offset, utf8_to_utf16_offset,
    WhiteSpaceMode,
};
use wave_text::fonts::FontRegistry;
use wave_text::TextContext;

use super::{
    fragment_to_viewport_for_rect, fragments_with_lines_for, rect, transform_client_rect,
    union_rects,
};
use crate::fc::inline::run_font_box;
use crate::fragment::{FragmentGlyph, FragmentTree, LineBox, LineItem, SpanView};
use crate::geometry::PhysicalRect;
use crate::round_grid::LAYOUT_UNIT;
use crate::style_extract::{extract_box_style, text_white_space, BoxStyle};
use crate::{BoxId, LayoutEngine};

#[cfg(test)]
mod tests;

/// The text of a node with its white space collapsed, which is what text runs count in, and the
/// byte of the node that each byte of it comes from.
pub struct RunText<'a> {
    raw: &'a str,
    text: String,
    source_map: Vec<u32>,
}

impl<'a> RunText<'a> {
    fn new(raw: &'a str, white_space: WhiteSpaceMode) -> Self {
        let (mut text, mut source_map) = (String::new(), Vec::new());
        collapse_whitespace_into(raw, white_space, false, &mut text, Some(&mut source_map));
        Self {
            raw,
            text,
            source_map,
        }
    }

    pub fn of_node(doc: &'a Document, node: NodeId) -> Option<Self> {
        let raw = doc.text(node)?;
        let white_space = doc.with_computed_style(flat_parent(doc, node)?, text_white_space)?;
        Some(Self::new(raw, white_space))
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// How far the letters in `range` of the runs reach along one of them, from its left or top.
    /// A highlight gets the same ends as the rects of a DOM range over the same text.
    pub fn span_in_run(
        &self,
        tree: &FragmentTree,
        item: &LineItem,
        range: &Range<usize>,
    ) -> Option<Range<f32>> {
        let run = Run::new(tree.glyphs(), item)?;
        let start = range.start.max(run.source.start);
        let end = range.end.min(run.source.end);
        if start >= end {
            return None;
        }
        let (from, length) = run.extent(&self.text, &(start..end));
        Some(from..from + length)
    }

    fn run_offset(&self, byte: usize) -> usize {
        self.source_map
            .partition_point(|&source| (source as usize) < byte)
    }

    /// The offsets in the runs for UTF-16 offsets in the node. A range that begins or ends inside
    /// a surrogate pair covers all of it, as half a character has no width.
    pub fn run_range(&self, offsets: Range<usize>) -> Range<usize> {
        let start = utf16_to_utf8_offset(self.raw, offsets.start);
        if offsets.end <= offsets.start {
            let start = self.run_offset(start);
            return start..start;
        }
        let last = utf16_to_utf8_offset(self.raw, offsets.end - 1);
        let width = self.raw[last..].chars().next().map_or(0, char::len_utf8);
        self.run_offset(start)..self.run_offset(last + width)
    }

    /// The UTF-16 offset in the node of a caret at `offset` in its runs. A zero-width mark starts
    /// at the same x as the letter after it, so a caret inside a grapheme moves on to its end.
    pub(crate) fn caret_offset(&self, offset: usize) -> usize {
        let boundaries = grapheme_boundaries(&self.text);
        let next = boundaries.partition_point(|&boundary| (boundary as usize) < offset);
        let caret = boundaries.get(next).map(|&boundary| boundary as usize);
        let byte = caret.and_then(|caret| self.source_map.get(caret));
        let byte = byte.map_or(self.raw.len(), |&byte| byte as usize);
        utf8_to_utf16_offset(self.raw, byte)
    }
}

/// The style that the text of `node` takes its font from. A `<br>` is no text node, and its rect
/// comes from its own font.
fn text_style(doc: &Document, node: NodeId) -> Option<BoxStyle> {
    let is_text = doc.text(node).is_some();
    let styled = if is_text {
        flat_parent(doc, node)?
    } else {
        node
    };
    doc.with_computed_style(styled, extract_box_style)
}

/// The offsets that the caret nearest to a click can have. The spaces at which a line wraps have no
/// width, so all carets from `first` to `last` are at one place.
pub(crate) struct NearCaret {
    pub(crate) first: usize,
    pub(crate) last: usize,
    /// Whether the click was on that place or behind it, in reading order.
    pub(crate) is_after: bool,
}

trait GlyphSlice<'a> {
    fn slice(self, range: Range<usize>) -> Option<&'a [FragmentGlyph]>;
}

impl<'a> GlyphSlice<'a> for SpanView<'a, FragmentGlyph> {
    fn slice(self, range: Range<usize>) -> Option<&'a [FragmentGlyph]> {
        self.get(range)
    }
}

impl<'a> GlyphSlice<'a> for &'a [FragmentGlyph] {
    fn slice(self, range: Range<usize>) -> Option<&'a [FragmentGlyph]> {
        self.get(range)
    }
}

pub(crate) struct Run<'a> {
    glyphs: &'a [FragmentGlyph],
    pub(crate) source: Range<usize>,
    font: Option<u32>,
    font_size: f32,
    styled_by: Option<BoxId>,
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) width: f32,
    is_rtl: bool,
}

impl<'a> Run<'a> {
    pub(crate) fn new(glyphs: impl GlyphSlice<'a>, item: &LineItem) -> Option<Self> {
        let LineItem::TextRun {
            generated_by,
            font_id,
            font_size_px,
            glyph_start,
            glyph_len,
            source_start,
            source_end,
            x,
            y,
            width,
            is_rtl,
            ..
        } = item
        else {
            return None;
        };
        let first = *glyph_start as usize;
        let glyphs = glyphs.slice(first..first.saturating_add(*glyph_len as usize));
        Some(Self {
            glyphs: glyphs.unwrap_or_default(),
            source: *source_start as usize..*source_end as usize,
            font: (!item.is_newline()).then_some(*font_id),
            font_size: *font_size_px,
            styled_by: *generated_by,
            x: *x,
            y: *y,
            width: *width,
            is_rtl: *is_rtl,
        })
    }

    /// What a run has in common with the next one of the same rect. A kept newline shares its rect
    /// with nothing, even beside the text it ends.
    fn kind(&self) -> Option<(bool, Option<BoxId>)> {
        self.font.map(|_| (self.is_rtl, self.styled_by))
    }

    /// The direction that the letters run in. A kept newline has none, so it does not make a line
    /// of right-to-left text a mixed one.
    pub(crate) fn is_rtl(&self) -> Option<bool> {
        self.font.map(|_| self.is_rtl)
    }

    fn glyph(&self, index: usize) -> Option<&FragmentGlyph> {
        let index = if self.is_rtl {
            self.glyphs.len().checked_sub(index + 1)?
        } else {
            index
        };
        self.glyphs.get(index)
    }

    /// The cluster that starts at the glyph `index`, in reading order, and its length. This moves
    /// `index` to the cluster after it.
    fn take_cluster(&self, index: &mut usize) -> Option<(Range<usize>, f32)> {
        let first = self.glyph(*index)?.cluster;
        let mut length = 0.0;
        while let Some(glyph) = self.glyph(*index).filter(|glyph| glyph.cluster == first) {
            length += glyph.advance;
            *index += 1;
        }
        let next = self.glyph(*index).map(|glyph| glyph.cluster as usize);
        Some((first as usize..next.unwrap_or(self.source.end), length))
    }

    /// The length of the clusters before `offset`, in reading order. Letters that share a glyph
    /// share its length evenly, and `round_up` says which end of a letter an offset in it means.
    fn length_before(&self, text: &str, offset: usize, round_up: bool) -> f32 {
        let (mut before, mut index) = (0.0, 0);
        while let Some((cluster, length)) = self.take_cluster(&mut index) {
            if offset < cluster.end {
                return before + length * share_before(text, cluster, offset, round_up);
            }
            before += length;
        }
        before
    }

    fn mirrored(&self, length: f32) -> f32 {
        if self.is_rtl {
            self.width - length
        } else {
            length
        }
    }

    /// The distance of `offset` from the left or top of the run. Offsets outside the run stop at
    /// its ends, which no glyph has to be measured for.
    pub(crate) fn position(&self, text: &str, offset: usize, round_up: bool) -> f32 {
        let length = if offset <= self.source.start {
            0.0
        } else if offset >= self.source.end {
            self.width
        } else {
            self.length_before(text, offset, round_up)
        };
        self.mirrored(length)
    }

    /// Where the letters in `range` start, from the left or top of the run, and how long they are.
    /// An empty range has no length, even between letters that share a glyph.
    pub(crate) fn extent(&self, text: &str, range: &Range<usize>) -> (f32, f32) {
        let from = self.position(text, range.start, false);
        let to = if range.is_empty() {
            from
        } else {
            self.position(text, range.end, true)
        };
        (from.min(to), (to - from).abs())
    }

    /// Every offset in the run that a caret can have, with what `position` gives for it. Asking
    /// for them one by one would walk the glyphs of a long line once for each letter.
    pub(crate) fn carets(&self, text: &str) -> Vec<(usize, f32)> {
        if self.font.is_none() {
            return vec![(self.source.start, 0.0)];
        }
        let letters = grapheme_boundaries(text.get(self.source.clone()).unwrap_or_default());
        let (mut before, mut index) = (0.0, 0);
        let mut cluster = self.take_cluster(&mut index);
        let mut carets = Vec::with_capacity(letters.len());
        for letter in letters {
            let offset = self.source.start + letter as usize;
            while let Some((_, length)) = cluster.take_if(|(range, _)| offset >= range.end) {
                before += length;
                cluster = self.take_cluster(&mut index);
            }
            let share = cluster.as_ref().map_or(0.0, |(range, length)| {
                length * share_before(text, range.clone(), offset, false)
            });
            carets.push((offset, self.mirrored(before + share)));
        }
        carets
    }

    /// How far `place` is from the run, both from the left or top of it. Where the direction of
    /// the text changes, two runs have an end at one place, and the nearest run says which counts.
    pub(crate) fn distance_to(&self, place: f32) -> f32 {
        (-place).max(place - self.width).max(0.0)
    }

    /// The carets nearest to `place`. A click in a field and one on the page both come here, so
    /// they agree on what is between two letters.
    pub(crate) fn caret_near(&self, text: &str, place: f32) -> NearCaret {
        let carets = self.carets(text);
        let distance = |at: f32| (at - place).abs();
        let places = carets.iter().map(|&(_, at)| at);
        let nearest = places.min_by(|&a, &b| distance(a).total_cmp(&distance(b)));
        let nearest = nearest.unwrap_or(0.0);
        let is_here = |&&(_, at): &&(usize, f32)| (at - nearest).abs() < LAYOUT_UNIT.0;
        let mut here = carets.iter().filter(is_here).map(|&(offset, _)| offset);
        let first = here.next().unwrap_or(self.source.start);
        NearCaret {
            first,
            last: here.next_back().unwrap_or(first),
            is_after: (place > nearest - LAYOUT_UNIT.0) != (self.is_rtl() == Some(true)),
        }
    }
}

fn share_before(text: &str, cluster: Range<usize>, offset: usize, round_up: bool) -> f32 {
    if offset <= cluster.start {
        return 0.0;
    }
    // A soft hyphen that is not shown has no glyph, so it seems to be part of the letter before it.
    // It must not take half of the width of that letter.
    let text = text.get(cluster.clone()).unwrap_or_default();
    let letters = grapheme_boundaries(text.trim_end_matches('\u{ad}'));
    let offset = offset - cluster.start;
    let before = if round_up {
        letters.partition_point(|&letter| (letter as usize) < offset)
    } else {
        letters.partition_point(|&letter| letter as usize <= offset) - 1
    };
    let count = letters.len().saturating_sub(1).max(1);
    before.min(count) as f32 / count as f32
}

#[derive(Default)]
struct Found {
    rects: Vec<PhysicalRect>,
    caret: Option<PhysicalRect>,
}

struct TextReader<'a> {
    engine: &'a LayoutEngine,
    fonts: &'a FontRegistry,
    node: NodeId,
    style: BoxStyle,
    text: &'a str,
    range: Range<usize>,
}

impl TextReader<'_> {
    fn run(&self, item: &LineItem) -> Option<Run<'_>> {
        match item {
            LineItem::TextRun { node_id, .. } if *node_id == Some(self.node) => {
                Run::new(self.engine.fragments.glyphs(), item)
            }
            _ => None,
        }
    }

    fn run_rect(&self, line: &LineBox, run: &Run<'_>, range: &Range<usize>) -> PhysicalRect {
        let (start, length) = run.extent(self.text, range);
        // `::first-line` styles also text whose element has a font of its own, which then wins.
        // The size tells, because the box of the pseudo-element is all that the run names.
        let pseudo = run.styled_by.and_then(|id| self.engine.boxes.style(id));
        let pseudo = pseudo.filter(|style| style.font_size.to_bits() == run.font_size.to_bits());
        let style = pseudo.unwrap_or(&self.style);
        let (before, size) = run_font_box(self.fonts, run.font, style, line.central_baseline);
        let mode = style.writing_mode;
        if !mode.is_vertical() {
            return rect(run.x + start, run.y + before, length, size);
        }
        let x = if mode.starts_right() {
            run.x + line.rect.width - before - size
        } else {
            run.x + before
        };
        rect(x, run.y + start, size, length)
    }

    /// The rects on one line, with one for each direction. The caret is for a range that only
    /// touches text here, which counts if it covers none on any line.
    fn read_line(&self, line: &LineBox) -> Found {
        let mut caret = None;
        let mut pieces: Vec<(Option<(bool, Option<BoxId>)>, PhysicalRect)> = Vec::new();
        for item in self.engine.fragments.line_items(line) {
            let Some(run) = self.run(item) else {
                continue;
            };
            let start = self.range.start.max(run.source.start);
            let end = self.range.end.min(run.source.end);
            if start > end {
                continue;
            }
            let next = self.run_rect(line, &run, &(start..end));
            let kind = run.kind();
            match pieces.last_mut() {
                _ if start == end => caret = Some(next),
                Some((last, bounds)) if kind.is_some() && *last == kind => {
                    *bounds = union_rects([*bounds, next].into_iter()).unwrap_or(next);
                }
                _ => pieces.push((kind, next)),
            }
        }
        Found {
            rects: pieces.into_iter().map(|(_, bounds)| bounds).collect(),
            caret,
        }
    }
}

impl LayoutEngine {
    /// The viewport rects of a text node between two UTF-16 offsets, or of a `<br>`. A range that
    /// covers no text has one empty rect, in the later place if it fits at two ends.
    pub fn text_rects(
        &self,
        doc: &Document,
        text: &TextContext,
        node: NodeId,
        offsets: Range<usize>,
    ) -> Vec<PhysicalRect> {
        let holders = fragments_with_lines_for(&self.fragments, node);
        let style = (!holders.is_empty()).then(|| text_style(doc, node));
        let Some(style) = style.flatten() else {
            return Vec::new();
        };
        let source = RunText::new(doc.text(node).unwrap_or_default(), style.white_space);
        let reader = TextReader {
            engine: self,
            fonts: &text.fonts,
            node,
            style,
            range: source.run_range(offsets),
            text: &source.text,
        };
        let (tree, scroll) = (&self.fragments, Some(&self.scroll));
        let mut all = Found::default();
        for id in holders {
            let transform = fragment_to_viewport_for_rect(tree, id, scroll);
            let (Some(fragment), Some(transform)) = (tree.get(id), transform) else {
                continue;
            };
            let own = super::own_line_scroll(tree, id, &self.scroll);
            let shift = |r: PhysicalRect| rect(r.x - own.x, r.y - own.y, r.width, r.height);
            let place = |local| transform_client_rect(tree, id, scroll, transform, shift(local));
            for line in tree.lines_for(fragment) {
                let found = reader.read_line(line);
                all.rects.extend(found.rects.into_iter().filter_map(&place));
                all.caret = found.caret.and_then(&place).or(all.caret);
            }
        }
        if all.rects.is_empty() {
            all.rects.extend(all.caret);
        }
        all.rects
    }
}
