// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Paint for `<input>` and `<textarea>`. Every place comes from the lines that layout made, which
//! a click reads too, so the caret is never painted beside the letter that it is at.

use std::ops::Range;

use style::properties::ComputedValues;
use wave_dom::{Document, NodeId};
use wave_layout::field_text::{FieldText, CARET_WIDTH};
use wave_layout::fragment::{FragmentGlyph, LineItem};
use wave_layout::geometry::{snap_to_pixel, PhysicalPoint, PhysicalRect};
use wave_layout::view::{LayoutView, Piece, Rounded};

use crate::backgrounds_text::{glyph_run_style, paint_control_box};
use crate::selected_text::{split_selected, Highlight};
use crate::style_extract::{accent_color, caret_color};
use crate::{
    control_text_color, draws_native_box, local_to_abs, placeholder_color, shift_rect, ClipShape,
    PaintGlyph, PaintGlyphRun, PaintPartKind, PaintResourceProvider, PaintSink, Rgba8,
};

pub(crate) struct TextField<'a> {
    pub doc: &'a Document,
    pub node: NodeId,
    pub style: Option<&'a ComputedValues>,
    pub text: &'a FieldText,
    pub view: LayoutView<'a>,
    pub piece: Piece,
    pub abs_origin: PhysicalPoint,
    pub scroll: PhysicalPoint,
    pub bounds: PhysicalRect,
    pub provider: Option<&'a dyn PaintResourceProvider>,
}

struct Letters {
    color: Rgba8,
    selected: Range<usize>,
    selected_color: Rgba8,
}

impl TextField<'_> {
    pub(crate) fn paint<S: PaintSink>(&self, sink: &mut S) {
        sink.begin_part(self.node, PaintPartKind::FormControl);
        if let Some(cv) = self.style.filter(|_| draws_native_box(self.style)) {
            paint_control_box(sink, self.bounds, accent_color(cv));
        }
        let clip = self.clip();
        if clip.width > 0.0 && clip.height > 0.0 {
            sink.push_clip(ClipShape::Rect(clip));
            self.paint_text(sink, clip);
            sink.pop_clip();
        }
        sink.end_part();
    }

    /// The part of the field that shows text. A long line must not run over an icon that a page
    /// puts in the padding of an input, while a textarea scrolls its padding too.
    fn clip(&self) -> PhysicalRect {
        let (view, piece) = (self.view, self.piece);
        let Some(Rounded(border)) = view.border_box(piece) else {
            return PhysicalRect::default();
        };
        let place = |rect| local_to_abs(rect, border, self.abs_origin);
        let padding = view
            .padding_box(piece)
            .map_or(PhysicalRect::default(), |Rounded(rect)| place(rect));
        if self.text.is_multiline() {
            return padding;
        }
        let content = view
            .content_box(piece)
            .map_or(PhysicalRect::default(), |Rounded(rect)| place(rect));
        PhysicalRect {
            x: content.x,
            width: content.width,
            ..padding
        }
    }

    fn paint_text<S: PaintSink>(&self, sink: &mut S, clip: PhysicalRect) {
        let Some(start) = self
            .view
            .field_text_origin(self.text, self.piece, self.scroll)
        else {
            return;
        };
        let origin = PhysicalPoint {
            x: self.abs_origin.x + start.x,
            y: self.abs_origin.y + start.y,
        };
        let (anchor, caret) = self.text.selection(self.doc, self.node);
        let selected = anchor.min(caret.offset)..anchor.max(caret.offset);
        let highlight = (!selected.is_empty()).then(|| Highlight::of(self.doc, self.node));
        let background = highlight.map_or(Rgba8::TRANSPARENT, |highlight| highlight.background);
        let top = clip.y - origin.y;
        let rows = top..top + clip.height;
        for letters in self.text.letter_rects(&selected, rows.clone()) {
            let letters = shift_rect(letters, origin.x, origin.y).pixel_snapped();
            if !background.is_transparent() {
                sink.fill_rect(letters, background);
            }
        }
        let color = if self.text.shows_placeholder() {
            placeholder_color(self.doc, self.node)
        } else {
            control_text_color(self.style)
        };
        let letters = Letters {
            color,
            selected: selected.clone(),
            selected_color: highlight.and_then(|own| own.color).unwrap_or(color),
        };
        self.paint_lines(sink, origin, rows, &letters);
        let has_focus = self.doc.get_focussed_node_id() == Some(self.node);
        if has_focus && selected.is_empty() {
            let caret = self.text.caret_rect(caret);
            let last = (clip.x + clip.width - CARET_WIDTH).max(clip.x);
            let caret = PhysicalRect {
                x: (origin.x + caret.x).round().clamp(clip.x, last),
                y: origin.y + caret.y,
                width: CARET_WIDTH,
                height: caret.height,
            };
            let color = self.style.map_or(Rgba8::BLACK, caret_color);
            sink.fill_rect(caret.pixel_snapped(), color);
        }
    }

    fn paint_lines<S: PaintSink>(
        &self,
        sink: &mut S,
        origin: PhysicalPoint,
        rows: Range<f32>,
        letters: &Letters,
    ) {
        let mut glyphs = Vec::new();
        sink.set_glyph_run_style(self.style.map(|cv| glyph_run_style(self.provider, cv)));
        for line in self.text.shown_lines(rows) {
            let letters = Letters {
                selected: line.own_range(&letters.selected),
                ..*letters
            };
            let start = PhysicalPoint {
                x: origin.x,
                y: snap_to_pixel(origin.y + line.top() + line.baseline()),
            };
            for item in line.items() {
                paint_run(sink, line.glyphs(), item, start, &letters, &mut glyphs);
            }
        }
        sink.set_glyph_run_style(None);
    }
}

fn paint_run<S: PaintSink>(
    sink: &mut S,
    line_glyphs: &[FragmentGlyph],
    item: &LineItem,
    start: PhysicalPoint,
    letters: &Letters,
    glyphs: &mut Vec<PaintGlyph>,
) {
    let LineItem::TextRun {
        font_id,
        font_size_px,
        glyph_start,
        glyph_len,
        x,
        ..
    } = item
    else {
        return;
    };
    let first = *glyph_start as usize;
    let run = line_glyphs.get(first..first + *glyph_len as usize);
    let mut pen = start.x + *x;
    glyphs.clear();
    for glyph in run.unwrap_or_default() {
        glyphs.push(PaintGlyph {
            glyph_id: glyph.glyph_id,
            x: pen + glyph.x_offset,
            y: start.y + glyph.y_offset,
            source_start: glyph.cluster,
            source_end: glyph.cluster,
        });
        pen += glyph.advance;
    }
    let parts = split_selected(glyphs, &letters.selected).into_iter();
    for (glyphs, is_selected) in parts.filter(|(part, _)| !part.is_empty()) {
        sink.draw_glyph_run(PaintGlyphRun {
            font_id: *font_id,
            font_size_px: *font_size_px,
            color: if is_selected {
                letters.selected_color
            } else {
                letters.color
            },
            baseline_y: start.y,
            is_vertical: false,
            glyphs,
        });
    }
}
