// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `ruby-align`: spreads the content of a base or an annotation over the width of its column.
//! The text of the columns nested in a base takes its part of the space.

use super::{count_gaps, fragment_items, PartAlign, Sides};
use crate::fc::expansion::{gaps_in, OBJECT};
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentGlyph, FragmentPayload, FragmentTree, LineBox, LineItem};
use crate::geometry::Direction;
use crate::style_extract::RubyAlign;
use crate::FragmentId;

const SLACK: f32 = 0.01;

/// Whether extra space goes before and after each glyph of a line item.
type ItemGaps = Vec<(bool, bool)>;

/// A column inside a base.
struct NestedColumn {
    base: FragmentId,
    note: FragmentId,
    is_spread: bool,
}

fn nested_column(fragments: &FragmentTree, id: FragmentId) -> Option<NestedColumn> {
    let is_spread = fragments.ruby_extents(id)?.is_spread;
    let mut parts = fragments.children(id);
    Some(NestedColumn {
        base: parts.next()?,
        note: parts.next()?,
        is_spread,
    })
}

fn run_glyphs(fragments: &FragmentTree, start: u32, len: u32) -> &[FragmentGlyph] {
    let glyphs = fragments.glyphs();
    let from = (start as usize).min(glyphs.len());
    let to = from.saturating_add(len as usize).min(glyphs.len());
    &glyphs[from..to]
}

/// The characters of a part and which of them belong to each line item. The items of a nested
/// column follow the column.
#[derive(Default)]
struct PartChars {
    chars: Vec<char>,
    runs: Vec<(usize, usize)>,
}

impl PartChars {
    fn add(&mut self, ctx: &LayoutCtx<'_>, frag: FragmentId, in_object: bool) {
        for item in fragment_items(ctx, frag) {
            let from = self.chars.len();
            match item {
                LineItem::TextRun {
                    node_id,
                    glyph_start,
                    glyph_len,
                    ..
                } if !in_object => {
                    let text = node_id.and_then(|node| ctx.doc.and_then(|doc| doc.text(node)));
                    let glyphs = run_glyphs(ctx.fragments, glyph_start, glyph_len);
                    self.chars.extend(glyphs.iter().map(|glyph| {
                        text.and_then(|text| text.get(glyph.cluster as usize..))
                            .and_then(|rest| rest.chars().next())
                            .unwrap_or(OBJECT)
                    }));
                    self.runs.push((from, self.chars.len()));
                }
                LineItem::AtomicBox { fragment_id, .. } => {
                    self.runs.push((from, from));
                    let column = nested_column(ctx.fragments, fragment_id);
                    let is_object = !column.as_ref().is_some_and(|column| !column.is_spread);
                    if is_object && !in_object {
                        self.chars.push(OBJECT);
                    }
                    if let Some(column) = column {
                        self.add(ctx, column.base, in_object || is_object);
                    }
                }
                _ => self.runs.push((from, from)),
            }
        }
    }

    /// The gaps of each line item, and how many there are in all.
    fn gaps(&self) -> (Vec<ItemGaps>, usize) {
        let gaps = gaps_in(&self.chars);
        let count = count_gaps(&gaps);
        (
            self.runs
                .iter()
                .map(|&(from, to)| gaps[from..to].to_vec())
                .collect(),
            count,
        )
    }
}

/// Where the edges of an aligned part's content move to. The outer edges of the content take
/// the space beside it, so the boxes there fill the whole line.
struct StretchMarks {
    points: Vec<(f32, f32)>,
    offset: f32,
    per_gap: f32,
    target: f32,
    vertical: bool,
}

impl StretchMarks {
    /// Add the content of `frag`, which starts at `origin`. `added` is the space before it.
    fn add(
        &mut self,
        fragments: &FragmentTree,
        frag: FragmentId,
        origin: f32,
        gaps: &mut std::slice::Iter<'_, ItemGaps>,
        added: &mut f32,
    ) {
        let Some(fragment) = fragments.get(frag) else {
            return;
        };
        for item in fragments
            .lines_for(fragment)
            .iter()
            .flat_map(|line| fragments.line_items(line))
        {
            let Some(gaps_here) = gaps.next() else {
                return;
            };
            match item {
                LineItem::TextRun {
                    x,
                    y,
                    glyph_start,
                    glyph_len,
                    ..
                } => {
                    let mut pen = origin + if self.vertical { *y } else { *x };
                    self.points.push((pen, *added));
                    for (glyph, &gap) in run_glyphs(fragments, *glyph_start, *glyph_len)
                        .iter()
                        .zip(gaps_here)
                    {
                        pen += glyph.advance;
                        *added += self.per_gap * count_gaps(&[gap]) as f32;
                        self.points.push((pen, *added));
                    }
                }
                LineItem::AtomicBox { fragment_id, x, y } => {
                    let start = origin + if self.vertical { *y } else { *x };
                    self.points.push((start, *added));
                    if let Some(column) = nested_column(fragments, *fragment_id) {
                        self.add(fragments, column.base, start, gaps, added);
                    }
                    let size = line_size(fragments, *fragment_id, self.vertical);
                    self.points.push((start + size, *added));
                }
                LineItem::InlineBoxDecoration { .. } => {}
            }
        }
    }

    /// Whether the content is a box without a width, so that every box around it fills the line.
    fn is_flat(&self) -> bool {
        matches!((self.points.first(), self.points.last()), (Some(first), Some(last)) if first.0 == last.0)
    }

    /// Where a point between the boxes moves to: with the content before it, if there is any.
    fn place_of(&self, x: f32) -> f32 {
        match self.points.first() {
            Some(first) => self.at(x, x > first.0 + SLACK),
            None => x + self.offset,
        }
    }

    fn at(&self, x: f32, end: bool) -> f32 {
        let first = self.points.first().map_or(0.0, |point| point.0);
        let last = self.points.last().map_or(0.0, |point| point.0);
        if !end && x <= first + SLACK {
            return 0.0;
        }
        if end && x >= last - SLACK {
            return self.target;
        }
        let index = self.points.partition_point(|point| point.0 <= x + SLACK);
        x + self.offset
            + index
                .checked_sub(1)
                .map_or(0.0, |index| self.points[index].1)
    }
}

/// The size of a fragment along the line.
fn line_size(fragments: &FragmentTree, id: FragmentId, vertical: bool) -> f32 {
    fragments.get(id).map_or(0.0, |fragment| {
        if vertical {
            fragment.border_rect.height
        } else {
            fragment.border_rect.width
        }
    })
}

fn set_line_size(fragments: &mut FragmentTree, id: FragmentId, size: f32, vertical: bool) {
    if let Some(fragment) = fragments.get_mut(id) {
        let rect = &mut fragment.border_rect;
        *if vertical {
            &mut rect.height
        } else {
            &mut rect.width
        } = size;
    }
}

fn shift_along_line(fragments: &mut FragmentTree, id: FragmentId, shift: f32, vertical: bool) {
    if let Some(fragment) = fragments.get_mut(id) {
        let rect = &mut fragment.border_rect;
        *if vertical { &mut rect.y } else { &mut rect.x } += shift;
    }
}

/// Moves the line items of a part, and of the columns nested in it, to their marks.
struct Stretch {
    marks: StretchMarks,
    gaps: std::vec::IntoIter<ItemGaps>,
    /// Space added so far, and the part of it after the last glyph.
    added: f32,
    trailing: f32,
}

impl Stretch {
    /// `from` and `to` are where `frag` starts in the whole part, before and after the change.
    fn apply(&mut self, ctx: &mut LayoutCtx<'_>, frag: FragmentId, (from, to): (f32, f32)) {
        let Some(fragment) = ctx.fragments.get(frag) else {
            return;
        };
        let mut lines: Vec<LineBox> = ctx.fragments.lines_for(fragment).to_vec();
        let mut new_items = Vec::new();
        for line in &mut lines {
            let start = new_items.len();
            for mut item in ctx.fragments.line_items(line).to_vec() {
                self.move_item(ctx, &mut item, (from, to));
                new_items.push(item);
            }
            line.item_start = u32::try_from(start).unwrap_or(u32::MAX);
            line.item_len = u32::try_from(new_items.len() - start).unwrap_or(u32::MAX);
        }
        if lines.is_empty() {
            return;
        }
        let (item_base, _) = ctx.fragments.push_line_items(&new_items);
        for line in &mut lines {
            line.item_start = line.item_start.saturating_add(item_base);
        }
        let (start, len) = ctx.fragments.push_lines(lines);
        if let Some(fragment) = ctx.fragments.get_mut(frag) {
            fragment.set_payload(FragmentPayload::LineRange { start, len });
        }
    }

    fn move_item(&mut self, ctx: &mut LayoutCtx<'_>, item: &mut LineItem, (from, to): (f32, f32)) {
        let vertical = self.marks.vertical;
        let gaps = self.gaps.next().unwrap_or_default();
        match item {
            LineItem::InlineBoxDecoration { rect, .. } => {
                let (pos, size) = if vertical {
                    (&mut rect.y, &mut rect.height)
                } else {
                    (&mut rect.x, &mut rect.width)
                };
                let old = from + *pos;
                let start = self.marks.at(old, false);
                let end = if *size > 0.0 || self.marks.is_flat() {
                    self.marks.at(old + *size, true)
                } else {
                    start
                };
                *pos = start - to;
                *size = end - start;
            }
            LineItem::TextRun {
                x,
                y,
                width,
                glyph_start,
                glyph_len,
                ..
            } => {
                *if vertical { y } else { x } += from - to + self.marks.offset + self.added;
                self.trailing = if gaps.last().is_some_and(|gap| gap.1) {
                    self.marks.per_gap
                } else {
                    0.0
                };
                let count = count_gaps(&gaps);
                if count == 0 || self.marks.per_gap == 0.0 {
                    return;
                }
                let mut glyphs = run_glyphs(ctx.fragments, *glyph_start, *glyph_len).to_vec();
                for (glyph, &(before, after)) in glyphs.iter_mut().zip(&gaps) {
                    // A vertical run is drawn turned, so its x offset goes along the line as well.
                    glyph.x_offset += if before { self.marks.per_gap } else { 0.0 };
                    glyph.advance += self.marks.per_gap * count_gaps(&[(before, after)]) as f32;
                }
                let added = self.marks.per_gap * count as f32;
                *width += added;
                self.added += added;
                (*glyph_start, *glyph_len) = ctx.fragments.push_glyphs(&glyphs);
            }
            LineItem::AtomicBox { fragment_id, x, y } => {
                let pos = if vertical { y } else { x };
                self.trailing = 0.0;
                let shift = match nested_column(ctx.fragments, *fragment_id) {
                    Some(column) => {
                        self.move_column(ctx, *fragment_id, &column, from + *pos) - to - *pos
                    }
                    None => from - to + self.marks.offset + self.added,
                };
                *pos += shift;
                shift_along_line(ctx.fragments, *fragment_id, shift, vertical);
            }
        }
    }

    /// Stretch the column that starts at `old` and return where it starts now. Its annotation
    /// takes the space inside the base's text, but not the space around that text.
    #[inline(never)]
    fn move_column(
        &mut self,
        ctx: &mut LayoutCtx<'_>,
        id: FragmentId,
        column: &NestedColumn,
        old: f32,
    ) -> f32 {
        let vertical = self.marks.vertical;
        let start = self.marks.at(old, false);
        let end = self
            .marks
            .at(old + line_size(ctx.fragments, id, vertical), true);
        let before = self.added;
        self.apply(ctx, column.base, (old, start));
        let inside = self.added - before - self.trailing;
        for part in [id, column.base] {
            set_line_size(ctx.fragments, part, (end - start).max(0.0), vertical);
        }
        let boxes = ctx.boxes;
        let style = ctx
            .fragments
            .get(id)
            .and_then(|fragment| boxes.style(fragment.box_id));
        if let Some(style) = style.filter(|_| inside > 0.0) {
            let natural = line_size(ctx.fragments, column.note, vertical);
            let limit = font_size(ctx, column.note);
            align_fragment(
                ctx,
                column.note,
                (natural + inside, natural),
                PartAlign::Ruby(style.ruby_align()),
                limit,
                Sides::new(style),
            );
            set_line_size(ctx.fragments, column.note, natural + inside, vertical);
        }
        start
    }
}

fn font_size(ctx: &LayoutCtx<'_>, id: FragmentId) -> f32 {
    let fragment = ctx.fragments.get(id);
    fragment
        .and_then(|fragment| ctx.boxes.style(fragment.box_id))
        .map_or(0.0, |style| style.font_size)
}

/// Spread the content of a part over `target`. It is `natural` wide. Around content that takes
/// space inside, `space-around` leaves at most `edge_limit` on each side.
pub(super) fn align_fragment(
    ctx: &mut LayoutCtx<'_>,
    frag: FragmentId,
    (target, natural): (f32, f32),
    align: PartAlign,
    edge_limit: f32,
    sides: Sides,
) {
    align_with_oofs(
        ctx,
        frag,
        (target, natural),
        align,
        edge_limit,
        sides,
        usize::MAX,
    );
}

/// The same, and move the out-of-flow boxes of the part along. They are the ones from
/// `first_oof` on that count from `frag`.
pub(super) fn align_with_oofs(
    ctx: &mut LayoutCtx<'_>,
    frag: FragmentId,
    (target, natural): (f32, f32),
    align: PartAlign,
    edge_limit: f32,
    sides: Sides,
    first_oof: usize,
) {
    let extra = (target - natural).max(0.0);
    let mut chars = PartChars::default();
    chars.add(ctx, frag, false);
    let (gaps, gap_count) = chars.gaps();
    let count = gap_count as f32;
    let is_rtl = ctx
        .fragments
        .get(frag)
        .and_then(|fragment| ctx.boxes.style(fragment.box_id))
        .is_some_and(|style| style.direction == Direction::Rtl);
    let (inset, per_gap) = match align {
        PartAlign::Justified((before, after)) => {
            let share = extra / (gap_count + count_gaps(&[(before, after)])).max(1) as f32;
            // The space of a right-to-left base starts at its other end.
            let is_first = if is_rtl { after } else { before };
            (if is_first { share } else { 0.0 }, share)
        }
        PartAlign::Ruby(RubyAlign::Start) => (0.0, 0.0),
        PartAlign::Ruby(RubyAlign::SpaceBetween) if count > 0.0 => (0.0, extra / count),
        PartAlign::Ruby(RubyAlign::SpaceAround) if count > 0.0 => {
            let inset = (extra / (count + 1.0) * 0.5).min(edge_limit);
            (inset, (extra - inset * 2.0) / count)
        }
        PartAlign::Ruby(_) => (extra * 0.5, 0.0),
    };
    // The content of a right-to-left part starts at the inline end, so the space beside it
    // moves it back toward the start instead of forward.
    let offset = if is_rtl && !matches!(align, PartAlign::Ruby(RubyAlign::Start)) {
        inset - extra
    } else {
        inset
    };
    let mut marks = StretchMarks {
        points: Vec::new(),
        offset,
        per_gap,
        target,
        vertical: sides.vertical,
    };
    marks.add(ctx.fragments, frag, 0.0, &mut gaps.iter(), &mut 0.0);
    for candidate in ctx
        .oof_candidates
        .iter_mut()
        .skip(first_oof)
        .filter(|candidate| candidate.origin == Some(frag))
    {
        let place = &mut candidate.static_pos;
        let pos = if sides.vertical {
            &mut place.y
        } else {
            &mut place.x
        };
        *pos = marks.place_of(*pos);
    }
    let mut stretch = Stretch {
        marks,
        gaps: gaps.into_iter(),
        added: 0.0,
        trailing: 0.0,
    };
    stretch.apply(ctx, frag, (0.0, 0.0));
}
