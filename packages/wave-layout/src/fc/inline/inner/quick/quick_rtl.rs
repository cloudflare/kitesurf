// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Right-to-left and mixed text in the quick path. The bidi runs of a paragraph decide the
//! direction that each shaped segment takes, as `shape_items` shapes the parts of a text item.

use smallvec::SmallVec;
use wave_text::bidi_segment::{resolve_bidi_runs_known_ascii, BidiRun};
use wave_text::shape::ShapeContext;
use wave_text::TextContext;

use super::super::{choose_font, grapheme_boundaries, is_bidi_control_char};
use super::{measure_segment, resolve_pick, Quick, WordWidths};
use crate::box_tree::{BoxTree, StyleId};

/// A segment that holds right-to-left or mixed text: where it starts in the paragraph's flow and
/// the flow's bidi runs.
pub(super) struct Bidi<'a> {
    pub(super) text: &'a str,
    pub(super) trim: usize,
    pub(super) context: ShapeContext<'a>,
    pub(super) base: u32,
    pub(super) runs: &'a [BidiRun],
}

/// One shaped piece of a segment: a range of the segment, its bidi level and its font.
#[derive(Clone, Copy)]
struct Piece {
    start: usize,
    stop: usize,
    level: u8,
    face: (i32, f32),
}

/// Whether `ch` can start a right-to-left run, which makes the paragraph need bidi runs.
pub(super) fn strong_rtl(ch: char) -> bool {
    let code = ch as u32;
    matches!(
        code,
        0x0590..=0x08FF
            | 0x200E..=0x200F
            | 0xFB1D..=0xFEFE
            | 0x10800..=0x10FFF
            | 0x1E800..=0x1EFFF
    )
}

/// The bidi runs of a paragraph whose collapsed text is `flow`, as `resolve_paragraph_bidi`
/// finds them for the block's base direction.
pub(super) fn runs(flow: &str, base_rtl: bool, out: &mut Vec<BidiRun>) {
    resolve_bidi_runs_known_ascii(flow, base_rtl, flow.is_ascii(), out);
}

impl WordWidths {
    /// Drop cached paragraph items once they outgrow `limit`, so a long page does not keep them.
    pub(crate) fn trim_paragraphs(&mut self, limit: usize) {
        if self.para_bytes() <= limit {
            return;
        }
        self.para_cut(0, 0);
        self.para_items.chunks.shrink_to_fit();
        self.para_variants.shrink_to_fit();
        self.para_variant_map = Default::default();
        self.para_align = Default::default();
        self.para_rare = Default::default();
        self.para_atomics = Default::default();
        self.para_map = Default::default();
        self.para_id = Default::default();
    }
}

/// The font of a piece, as `resolve_piece_font` picks one for a grapheme cluster.
fn cluster_face(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &BoxTree,
    style_id: StyleId,
    qs_index: u32,
    cluster: &str,
) -> (i32, f32) {
    let mut chars = cluster.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) => resolve_pick(quick, text, boxes, style_id, qs_index, ch),
        _ => {
            let style = boxes.style_by_id(style_id);
            let key = quick.style_list[qs_index as usize].font_key;
            let weight = style.font_weight;
            match choose_font(
                &mut text.font_choices,
                &text.fonts,
                key,
                style,
                cluster,
                None,
            ) {
                Some((id, weight)) => (id.index() as i32, weight),
                None => (-1, weight),
            }
        }
    }
}

/// Shape a bidi segment piece by piece: a piece ends where the bidi level or the font changes, as
/// `shape_items` and `shape_piece` split a text item.
pub(super) fn measure(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &BoxTree,
    style_id: StyleId,
    qs_index: u32,
    input: &Bidi<'_>,
) -> Option<(f32, f32, f32, f32, f32)> {
    let (base, runs) = (input.base, input.runs);
    let end = base.checked_add(u32::try_from(input.text.len()).ok()?)?;
    let mut pieces: SmallVec<[Piece; 6]> = SmallVec::new();
    for run in runs {
        let (a, b) = (run.start.max(base), run.end.min(end));
        if a >= b {
            continue;
        }
        let (start, stop) = ((a - base) as usize, (b - base) as usize);
        let slice = input.text.get(start..stop)?;
        let first = slice.chars().next()?;
        if text.fonts.len() <= 1 || slice.is_ascii() {
            let face = resolve_pick(quick, text, boxes, style_id, qs_index, first);
            pieces.push(Piece {
                start,
                stop,
                level: run.level,
                face,
            });
            continue;
        }
        let mut open: Option<(usize, usize, (i32, f32))> = None;
        for cluster in grapheme_boundaries(slice).windows(2) {
            let (from, to) = (start + cluster[0] as usize, start + cluster[1] as usize);
            let text_cluster = input.text.get(from..to)?;
            let mut chars = text_cluster.chars();
            if matches!((chars.next(), chars.next()), (Some(ch), None) if is_bidi_control_char(ch))
            {
                continue;
            }
            let face = cluster_face(quick, text, boxes, style_id, qs_index, text_cluster);
            match open {
                Some((run_start, _, prev))
                    if prev.0 == face.0 && prev.1.to_bits() == face.1.to_bits() =>
                {
                    open = Some((run_start, to, prev));
                }
                Some((run_start, run_end, prev)) => {
                    pieces.push(Piece {
                        start: run_start,
                        stop: run_end,
                        level: run.level,
                        face: prev,
                    });
                    open = Some((from, to, face));
                }
                None => open = Some((from, to, face)),
            }
        }
        if let Some((run_start, run_end, face)) = open {
            pieces.push(Piece {
                start: run_start,
                stop: run_end,
                level: run.level,
                face,
            });
        }
    }
    if pieces.is_empty() {
        return Some((0.0, 0.0, 0.0, 0.0, 0.0));
    }
    let (mut width, mut trailing) = (0.0f32, 0.0f32);
    let mut extents: Option<(f32, f32, f32)> = None;
    let count = pieces.len();
    for (index, piece) in pieces.iter().copied().enumerate() {
        let slice = input.text.get(piece.start..piece.stop)?;
        let trim_local = input
            .trim
            .saturating_sub(piece.start)
            .min(piece.stop - piece.start);
        let run_context = ShapeContext {
            before: if index == 0 { input.context.before } else { "" },
            after: if index + 1 == count {
                input.context.after
            } else {
                ""
            },
        };
        quick.piece_level = piece.level;
        quick.piece_face = Some(piece.face);
        let shaped = measure_segment(
            quick,
            text,
            boxes,
            (style_id, qs_index),
            slice,
            trim_local,
            run_context,
            false,
        );
        quick.piece_level = 0;
        quick.piece_face = None;
        let (w, t, over, under, line_height) = shaped?;
        width += w;
        trailing += t;
        extents = Some(match extents {
            Some((o, u, h)) => (o.max(over), u.max(under), h.max(line_height)),
            None => (over, under, line_height),
        });
    }
    let (over, under, line_height) = extents?;
    Some((width, trailing, over, under, line_height))
}
