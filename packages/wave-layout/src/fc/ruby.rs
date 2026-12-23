// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Ruby container layout: base and annotation containers on one line.

use std::cell::Cell;

use crate::box_tree::{BoxKind, BoxTree};
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentTree, RubyExtents, FragmentGlyph, FragmentInit, FragmentPayload, LineBox, LineItem};
use crate::geometry::{Direction, IntrinsicSizes, PhysicalRect, WritingMode};
use crate::style_extract::{BoxStyle, RubyAlign, RubyOverhang};
use crate::{BoxId, FragmentId};

thread_local! {
    static TAB_ORIGIN: Cell<f32> = Cell::new(0.0);
}

pub(super) fn current_tab_origin() -> f32 {
    TAB_ORIGIN.with(Cell::get)
}

struct TabOriginGuard(f32);

impl TabOriginGuard {
    fn new(origin: f32) -> Self {
        Self(TAB_ORIGIN.with(|cell| cell.replace(origin)))
    }
}

impl Drop for TabOriginGuard {
    fn drop(&mut self) {
        TAB_ORIGIN.with(|cell| cell.set(self.0));
    }
}

/// The base and the annotation of a ruby column.
fn column_parts(boxes: &BoxTree, column: BoxId) -> Option<(BoxId, BoxId)> {
    let mut parts = boxes.children(column);
    Some((parts.next()?, parts.next()?))
}

/// How the text of a ruby base starts and ends.
pub(super) struct BaseTextEnds {
    pub(super) first: char,
    pub(super) last: char,
    pub(super) single: bool,
    pub(super) space_after: bool,
    pub(super) content: BaseContent,
}

/// What a ruby base holds after its white space collapsed.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum BaseContent {
    Nothing,
    Spaces,
    Visible,
}

/// Whether the annotation of a column has text or a box in it.
pub(super) fn has_annotation(ctx: &LayoutCtx<'_>, column: BoxId) -> bool {
    let mut stack: Vec<BoxId> = column_parts(ctx.boxes, column).map(|(_, note)| note).into_iter().collect();
    while let Some(id) = stack.pop() {
        for child in ctx.boxes.children(id) {
            match ctx.boxes.get(child).map(|node| node.kind) {
                Some(BoxKind::Text) => {
                    if ctx.box_text(child).chars().any(|ch| !ch.is_ascii_whitespace()) {
                        return true;
                    }
                }
                Some(BoxKind::Inline) => stack.push(child),
                Some(_) => return true,
                None => {}
            }
        }
    }
    false
}

/// The characters that stand for a column's base in the text around it. A box in the base, or a
/// base without content, counts as an object character.
pub(super) fn base_text_ends(ctx: &LayoutCtx<'_>, column: BoxId, keeps_space: bool) -> BaseTextEnds {
    let mut ends = BaseTextEnds { first: OBJECT, last: OBJECT, single: true, space_after: false, content: BaseContent::Nothing };
    let mut count = 0usize;
    let mut stack: Vec<BoxId> = column_parts(ctx.boxes, column).map(|(base, _)| base).into_iter().collect();
    while let Some(id) = stack.pop() {
        let Some(node) = ctx.boxes.get(id) else {
            continue;
        };
        if node.kind == BoxKind::Inline {
            let from = stack.len();
            stack.extend(ctx.boxes.children(id));
            stack[from..].reverse();
            continue;
        }
        if node.kind != BoxKind::Text {
            note_base_char(&mut ends, &mut count, OBJECT, false);
            continue;
        }
        let collapses = ctx.boxes.style_by_id(node.style_id).white_space.collapses_spaces();
        for ch in ctx.box_text(id).chars() {
            let space = collapses && matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0c');
            let dropped = space && if count == 0 { !keeps_space } else { ends.space_after };
            if !dropped {
                note_base_char(&mut ends, &mut count, if space { ' ' } else { ch }, space);
            }
        }
    }
    ends.single = count <= 1;
    ends
}

fn note_base_char(ends: &mut BaseTextEnds, count: &mut usize, ch: char, space: bool) {
    if *count == 0 {
        ends.first = ch;
    }
    *count += 1;
    ends.last = ch;
    ends.space_after = space;
    if !space {
        ends.content = BaseContent::Visible;
    } else if ends.content == BaseContent::Nothing {
        ends.content = BaseContent::Spaces;
    }
}

/// Border, padding and margin of an annotation, in the order over, end, under, start.
fn annotation_edges(ctx: &LayoutCtx<'_>, id: BoxId, space: &ConstraintSpace) -> ([f32; 4], [f32; 4]) {
    let Some(style) = ctx.boxes.style(id) else {
        return ([0.0; 4], [0.0; 4]);
    };
    let sides = Sides::new(style);
    let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    let margin = style.margin.map(|value| value.resolve(Some(basis)).unwrap_or(0.0));
    let mut inner = style.padding.map(|value| value.resolve_or_zero(Some(basis)).max(0.0));
    for (side, border) in inner.iter_mut().zip(style.border) {
        *side += border.max(0.0);
    }
    (sides.logical(margin), sides.logical(inner))
}

/// Widths of a column's base and of its annotation with its margins.
fn natural_widths(ctx: &mut LayoutCtx<'_>, base: BoxId, text: BoxId, space: &ConstraintSpace) -> (f32, f32) {
    let (margin, _) = annotation_edges(ctx, text, space);
    let base_width = ctx.measure_intrinsic(base, space).max_content;
    let text_width = ctx.measure_intrinsic(text, space).max_content + margin[1] + margin[3];
    (base_width.max(0.0), text_width.max(0.0))
}

/// Text beside a ruby column: its width, and the part of it next to the column that is blank.
#[derive(Clone, Copy, Default)]
pub(super) struct Neighbour {
    pub(super) run: f32,
    pub(super) blank: f32,
}

/// How far a column's annotation reaches over the text before and after the column: the space it
/// leaves beside the base, up to what `ruby-overhang` lets the text there give.
pub(super) fn overhang(ctx: &mut LayoutCtx<'_>, column: BoxId, space: &ConstraintSpace, before: Neighbour, after: Neighbour) -> (f32, f32) {
    let _tab_guard = TabOriginGuard::new(space.tab_origin);
    let Some((base, text)) = column_parts(ctx.boxes, column) else {
        return (0.0, 0.0);
    };
    let (base_width, text_width) = natural_widths(ctx, base, text, space);
    let extra = text_width - base_width;
    if base_width <= 0.0 || extra <= 0.0 {
        return (0.0, 0.0);
    }
    let half = ctx.boxes.style(text).map_or(0.0, |style| (style.font_size * 0.5).floor());
    let (align, over_text) = ctx.boxes.style(column).map_or((RubyAlign::SpaceAround, true), |style| {
        (style.ruby_align, style.ruby_overhang == RubyOverhang::Auto)
    });
    let limit = |side: Neighbour| if over_text { half.min(side.run * 0.5) } else { side.blank };
    let (start, end) = match align {
        RubyAlign::Start => (0.0, extra),
        RubyAlign::Center => (extra * 0.5, extra * 0.5),
        RubyAlign::SpaceBetween | RubyAlign::SpaceAround => {
            let gaps = base_gaps(ctx, base, space);
            if align == RubyAlign::SpaceBetween && gaps > 0 {
                (0.0, 0.0)
            } else {
                let inset = extra / (gaps as f32 + 1.0) * 0.5;
                (inset, inset)
            }
        }
    };
    (start.min(limit(before)), end.min(limit(after)))
}

/// The number of places in a column's base that grow when its line is justified. A base under a
/// wider annotation is spread already and keeps its size.
pub(super) fn justified_gaps(ctx: &mut LayoutCtx<'_>, column: BoxId, space: &ConstraintSpace) -> usize {
    let _tab_guard = TabOriginGuard::new(space.tab_origin);
    let Some((base, text)) = column_parts(ctx.boxes, column) else {
        return 0;
    };
    let gaps = base_gaps(ctx, base, space);
    if gaps == 0 {
        return 0;
    }
    let (base_width, text_width) = natural_widths(ctx, base, text, space);
    if base_width >= text_width { gaps } else { 0 }
}

/// Stands for a box among the characters around it.
const OBJECT: char = '\u{FFFC}';

fn push_base_char(text: &mut Vec<char>, ch: char, collapses: bool, keeps_first_space: bool) {
    let is_space = collapses && matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0c');
    let is_dropped = text.last().map_or(!keeps_first_space, |&last| last == ' ');
    if !is_space || !is_dropped {
        text.push(if is_space { ' ' } else { ch });
    }
}

/// The number of places in a base's text that can take extra space.
fn base_gaps(ctx: &LayoutCtx<'_>, base: BoxId, space: &ConstraintSpace) -> usize {
    let mut text: Vec<char> = Vec::new();
    let mut stack = vec![base];
    while let Some(id) = stack.pop() {
        let Some(node) = ctx.boxes.get(id) else {
            continue;
        };
        if node.kind == BoxKind::Text {
            let collapses = ctx.boxes.style_by_id(node.style_id).white_space.collapses_spaces();
            for ch in ctx.box_text(id).chars() {
                push_base_char(&mut text, ch, collapses, space.ruby_keeps_space);
            }
        } else if node.kind == BoxKind::Inline {
            let from = stack.len();
            stack.extend(ctx.boxes.children(id));
            stack[from..].reverse();
        } else {
            text.push(OBJECT);
        }
    }
    if space.ruby_ends_line && text.last() == Some(&' ') {
        text.pop();
    }
    (0..text.len()).filter(|&index| takes_space(&text, index)).count()
}

fn is_ideographic(ch: char) -> bool {
    matches!(u32::from(ch), 0x2E80..=0x312F | 0x3190..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x3FFFF)
}

/// Whether justification can add space after the character at `index`: after a space, and on
/// both sides of an ideograph, but not at the end of the text.
fn takes_space(text: &[char], index: usize) -> bool {
    let Some(&next) = text.get(index + 1) else {
        return false;
    };
    let ch = text[index];
    if ch == OBJECT {
        return false;
    }
    ch.is_whitespace() || is_ideographic(ch) || (is_ideographic(next) && !next.is_whitespace())
}

fn fragment_items(ctx: &LayoutCtx<'_>, frag: FragmentId) -> Vec<LineItem> {
    let Some(fragment) = ctx.fragments.get(frag) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for line in ctx.fragments.lines_for(fragment) {
        items.extend(ctx.fragments.line_items(line).iter().cloned());
    }
    items
}

/// Where a column's over, under and inline sides are.
#[derive(Clone, Copy)]
struct Sides {
    vertical: bool,
    over_is_right: bool,
    starts_over: bool,
    central: bool,
    mode: WritingMode,
}

impl Sides {
    fn new(style: &BoxStyle) -> Self {
        let mode = style.writing_mode;
        Self {
            vertical: mode.is_vertical(),
            over_is_right: mode.over_is_right(),
            starts_over: mode.block_start_is_over(),
            central: style.uses_central_baseline(),
            mode,
        }
    }

    fn block(self, rect: PhysicalRect) -> f32 {
        if self.vertical { rect.width } else { rect.height }
    }

    fn set_block(self, rect: &mut PhysicalRect, size: f32) {
        if self.vertical { rect.width = size } else { rect.height = size }
    }

    /// Turns a distance from the physical start into one from the over side, and back.
    fn from_over(self, start: f32, size: f32, total: f32) -> f32 {
        if self.over_is_right { total - start - size } else { start }
    }

    /// Turns a baseline measured from the block-start side into one from the over side, and back.
    fn flip_baseline(self, baseline: f32, total: f32) -> f32 {
        if self.starts_over { baseline } else { total - baseline }
    }

    /// Distance of a fragment's baseline from its over side.
    fn baseline(self, ctx: &LayoutCtx<'_>, frag: FragmentId, total: f32) -> Option<f32> {
        let baseline = ctx.fragments.get(frag)?.first_baseline()?;
        Some(self.flip_baseline(baseline, total))
    }

    /// The extents of a font around the baseline that lines in this mode use.
    fn split(self, (over, under): (f32, f32)) -> (f32, f32) {
        if self.central { crate::fc::inline::central_split(over, under) } else { (over, under) }
    }

    /// The over, inline-end, under and inline-start side of `[top, right, bottom, left]`.
    fn logical(self, [top, right, bottom, left]: [f32; 4]) -> [f32; 4] {
        match (self.vertical, self.over_is_right) {
            (false, _) => [top, right, bottom, left],
            (true, true) => [right, bottom, left, top],
            (true, false) => [left, top, right, bottom],
        }
    }

    fn place(self, rect: &mut PhysicalRect, inline: f32, over: f32, total: f32) {
        let block = self.from_over(over, self.block(*rect), total);
        (rect.x, rect.y) = if self.vertical { (block, inline) } else { (inline, block) };
    }
}

/// How far the em box of a font reaches over and under its baseline, at most as far as the
/// font's own ascent and descent. The central baseline is
/// halfway, so there the two halves need no rounding.
pub(super) fn em_box(fonts: &wave_text::fonts::FontRegistry, font: wave_text::fonts::FontId, size: f32, central: bool) -> (f32, f32) {
    if central {
        return (size * 0.5, size * 0.5);
    }
    let (over, under) = fonts.em_box(font, size);
    let metrics = super::inline::rounded_metrics(fonts, Some(font), size);
    (over.min(metrics.ascent), under.min(metrics.descent))
}

/// Em box of a laid out box: the tallest text em box and the tallest atomic box around the
/// fragment's baseline. A box without content has no em box, and one that holds only boxes
/// without a height has an empty one.
fn content_em_box(ctx: &LayoutCtx<'_>, frag: FragmentId, sides: Sides) -> Option<(f32, f32)> {
    let items = fragment_items(ctx, frag);
    if items.is_empty() {
        return None;
    }
    let rect = ctx.fragments.get(frag)?.border_rect;
    let total = sides.block(rect);
    let baseline = sides.baseline(ctx, frag, total).unwrap_or(0.0);
    let mut ascent = 0.0f32;
    let mut descent = 0.0f32;
    let mut found = false;
    for item in &items {
        match item {
            LineItem::TextRun { font_id, font_size_px, .. } => {
                if is_blank_run(ctx, item) {
                    continue;
                }
                let Some(font) = wave_text::fonts::FontId::from_index(*font_id) else {
                    continue;
                };
                let (over, under) = em_box(&ctx.text.fonts, font, *font_size_px, sides.central);
                ascent = ascent.max(over);
                descent = descent.max(under);
                found = true;
            }
            LineItem::AtomicBox { fragment_id, x, y } => {
                found = true;
                if let Some(ruby) = ctx.fragments.ruby_extents(*fragment_id) {
                    let (over, under) = ruby.reach();
                    ascent = ascent.max(over);
                    descent = descent.max(under);
                    continue;
                }
                let size = ctx.fragments.get(*fragment_id).map_or(0.0, |f| sides.block(f.border_rect));
                let start = if sides.vertical { *x } else { *y };
                let over = sides.from_over(start, size, total);
                ascent = ascent.max((baseline - over).max(0.0));
                descent = descent.max((over + size - baseline).max(0.0));
            }
            LineItem::InlineBoxDecoration { .. } => {}
        }
    }
    found.then_some((ascent, descent))
}

/// Give a part a baseline and a size counted from its over side. Its lines move along.
fn resize_part(ctx: &mut LayoutCtx<'_>, frag: FragmentId, baseline: f32, block: f32, sides: Sides) {
    let Some(fragment) = ctx.fragments.get(frag) else {
        return;
    };
    let from_start = sides.flip_baseline(baseline, block);
    let old = fragment.first_baseline().unwrap_or(0.0);
    // The lines keep their distance from the block-start side when the box changes its size.
    let resized = if sides.mode.starts_right() { sides.block(fragment.border_rect) - block } else { 0.0 };
    ctx.fragments.shift_lines_and_items(frag, from_start - old + resized, sides.mode);
    if let Some(fragment) = ctx.fragments.get_mut(frag) {
        sides.set_block(&mut fragment.border_rect, block);
        fragment.set_first_baseline(Some(from_start));
        fragment.set_last_baseline(Some(from_start));
    }
}

fn is_blank_run(ctx: &LayoutCtx<'_>, item: &LineItem) -> bool {
    let LineItem::TextRun { node_id: Some(node), source_start, source_end, .. } = item else {
        return false;
    };
    let range = *source_start as usize..*source_end as usize;
    ctx.doc
        .and_then(|doc| doc.text(*node)?.get(range))
        .is_some_and(|text| text.chars().all(char::is_whitespace))
}

/// Where the edges of an aligned line's content move to. The outer edges of the content take
/// the space beside it, so the boxes there fill the whole line.
struct StretchMarks {
    points: Vec<(f32, f32)>,
    offset: f32,
    target: f32,
}

impl StretchMarks {
    fn new(fragments: &FragmentTree, lines: &[Vec<LineItem>], glyphs: &[FragmentGlyph], gaps: &[Vec<bool>], (offset, per_glyph, per_gap): (f32, f32, f32), target: f32, vertical: bool) -> Self {
        let mut points = Vec::new();
        let mut added = 0.0f32;
        for (item, gaps) in lines.iter().flatten().zip(gaps) {
            match item {
                LineItem::TextRun { x, y, glyph_start, glyph_len, .. } => {
                    let mut pen = if vertical { *y } else { *x };
                    points.push((pen, added));
                    let start = (*glyph_start as usize).min(glyphs.len());
                    let end = start.saturating_add(*glyph_len as usize).min(glyphs.len());
                    for (index, glyph) in glyphs[start..end].iter().enumerate() {
                        pen += glyph.advance;
                        let gap = gaps.get(index).copied().unwrap_or(false);
                        added += if per_glyph != 0.0 { per_glyph } else if gap { per_gap } else { 0.0 };
                        points.push((pen, added));
                    }
                }
                LineItem::AtomicBox { fragment_id, x, y } => {
                    let size = fragments.get(*fragment_id).map_or(0.0, |f| if vertical { f.border_rect.height } else { f.border_rect.width });
                    let start = if vertical { *y } else { *x };
                    points.push((start, added));
                    points.push((start + size, added));
                }
                LineItem::InlineBoxDecoration { .. } => {}
            }
        }
        Self { points, offset, target }
    }

    /// Whether the content is a box without a width, so that every box around it fills the line.
    fn is_flat(&self) -> bool {
        matches!((self.points.first(), self.points.last()), (Some(first), Some(last)) if first.0 == last.0)
    }

    fn at(&self, x: f32, end: bool) -> f32 {
        const SLACK: f32 = 0.01;
        let first = self.points.first().map_or(0.0, |point| point.0);
        let last = self.points.last().map_or(0.0, |point| point.0);
        if !end && x <= first + SLACK {
            return 0.0;
        }
        if end && x >= last - SLACK {
            return self.target;
        }
        let index = self.points.partition_point(|point| point.0 <= x + SLACK);
        x + self.offset + index.checked_sub(1).map_or(0.0, |index| self.points[index].1)
    }
}

fn stretch_glyphs(glyphs: &mut [FragmentGlyph], per_glyph: f32, per_gap: f32, gaps: &[bool]) -> f32 {
    let mut added = 0.0f32;
    for (index, glyph) in glyphs.iter_mut().enumerate() {
        let extra = if per_glyph != 0.0 {
            per_glyph
        } else if gaps.get(index).copied().unwrap_or(false) {
            per_gap
        } else {
            0.0
        };
        glyph.advance += extra;
        added += extra;
    }
    added
}

/// For each line item in order, which of its glyphs can take extra space after them.
fn glyph_gaps(lines: &[Vec<LineItem>], texts: &[Vec<Option<String>>], glyphs: &[FragmentGlyph]) -> Vec<Vec<bool>> {
    let mut chars = Vec::new();
    let mut runs = Vec::new();
    for (item, text) in lines.iter().flatten().zip(texts.iter().flatten()) {
        let from = chars.len();
        if let LineItem::TextRun { glyph_start, glyph_len, .. } = item {
            let start = (*glyph_start as usize).min(glyphs.len());
            let end = start.saturating_add(*glyph_len as usize).min(glyphs.len());
            chars.extend(glyphs[start..end].iter().map(|glyph| {
                text.as_deref()
                    .and_then(|text| text.get(glyph.cluster as usize..))
                    .and_then(|rest| rest.chars().next())
                    .unwrap_or(OBJECT)
            }));
        }
        runs.push((from, chars.len()));
        if matches!(item, LineItem::AtomicBox { .. }) {
            chars.push(OBJECT);
        }
    }
    runs.into_iter()
        .map(|(from, to)| (from..to).map(|index| takes_space(&chars, index)).collect())
        .collect()
}

fn shift_along_line(ctx: &mut LayoutCtx<'_>, id: FragmentId, shift: f32, vertical: bool) {
    if let Some(fragment) = ctx.fragments.get_mut(id) {
        let rect = &mut fragment.border_rect;
        *if vertical { &mut rect.y } else { &mut rect.x } += shift;
    }
}

fn align_fragment(
    ctx: &mut LayoutCtx<'_>,
    frag: FragmentId,
    target: f32,
    natural: f32,
    align: RubyAlign,
    sides: Sides,
) {
    let vertical = sides.vertical;
    let Some(fragment) = ctx.fragments.get(frag) else {
        return;
    };
    let lines: Vec<LineBox> = ctx.fragments.lines_for(fragment).to_vec();
    if lines.is_empty() {
        return;
    }
    let line_items: Vec<Vec<LineItem>> = lines
        .iter()
        .map(|line| ctx.fragments.line_items(line).to_vec())
        .collect();
    let all_glyphs = ctx.fragments.glyphs().to_vec();
    let texts: Vec<Vec<Option<String>>> = line_items
        .iter()
        .map(|items| {
            items
                .iter()
                .map(|item| match item {
                    LineItem::TextRun {
                        node_id: Some(node),
                        ..
                    } => ctx.doc.and_then(|doc| doc.text(*node)).map(str::to_owned),
                    _ => None,
                })
                .collect()
        })
        .collect();
    let extra = (target - natural).max(0.0);
    let total_glyphs: usize = line_items
        .iter()
        .flatten()
        .map(|item| match item {
            LineItem::TextRun { glyph_len, .. } => *glyph_len as usize,
            _ => 0,
        })
        .sum();
    let gaps = glyph_gaps(&line_items, &texts, &all_glyphs);
    let whitespace_count = gaps.iter().flatten().filter(|&&gap| gap).count();
    let box_id = ctx.fragments.get(frag).map(|fragment| fragment.box_id);
    let rtl = box_id
        .and_then(|box_id| ctx.boxes.style(box_id))
        .is_some_and(|style| style.direction == Direction::Rtl);
    let (mut offset, per_glyph, per_space) = match align {
        RubyAlign::Start => (0.0, 0.0, 0.0),
        RubyAlign::Center => (extra * 0.5, 0.0, 0.0),
        RubyAlign::SpaceBetween => {
            if whitespace_count > 0 {
                (0.0, 0.0, extra / whitespace_count as f32)
            } else if total_glyphs > 0 {
                (0.0, extra / total_glyphs as f32, 0.0)
            } else {
                (extra * 0.5, 0.0, 0.0)
            }
        }
        RubyAlign::SpaceAround => {
            if whitespace_count > 0 {
                let inner = extra / (whitespace_count as f32 + 1.0);
                (inner * 0.5, 0.0, inner)
            } else {
                (extra * 0.5, 0.0, 0.0)
            }
        }
    };
    // The content of a right-to-left part starts at the inline end, so the space beside it
    // moves it back toward the start instead of forward.
    if rtl {
        offset = match align {
            RubyAlign::Start => 0.0,
            RubyAlign::Center => -extra * 0.5,
            RubyAlign::SpaceBetween if whitespace_count > 0 || total_glyphs > 0 => -extra,
            RubyAlign::SpaceBetween => -extra * 0.5,
            RubyAlign::SpaceAround if whitespace_count > 0 => {
                let inner = extra / (whitespace_count as f32 + 1.0);
                inner * 0.5 - extra
            }
            RubyAlign::SpaceAround => -extra * 0.5,
        };
    }
    let marks = StretchMarks::new(ctx.fragments, &line_items, &all_glyphs, &gaps, (offset, per_glyph, per_space), target, vertical);
    let mut runs = gaps.into_iter();
    let mut new_items = Vec::new();
    let mut new_lines = Vec::with_capacity(lines.len());
    for (mut line, items) in lines.into_iter().zip(line_items) {
        let start = new_items.len();
        let mut cursor_extra = 0.0f32;
        for mut item in items {
            let gaps = runs.next().unwrap_or_default();
            match &mut item {
                LineItem::InlineBoxDecoration { rect, .. } => {
                    let (pos, size) = if vertical { (&mut rect.y, &mut rect.height) } else { (&mut rect.x, &mut rect.width) };
                    let start = marks.at(*pos, false);
                    let end = if *size > 0.0 || marks.is_flat() { marks.at(*pos + *size, true) } else { start };
                    *pos = start;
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
                    *if vertical { y } else { x } += offset + cursor_extra;
                    let glyph_from = *glyph_start as usize;
                    let glyph_to = glyph_from
                        .saturating_add(*glyph_len as usize)
                        .min(all_glyphs.len());
                    let mut glyphs = all_glyphs[glyph_from..glyph_to].to_vec();
                    let added = stretch_glyphs(&mut glyphs, per_glyph, per_space, &gaps);
                    *width += added;
                    if added != 0.0 {
                        let (new_start, new_len) = ctx.fragments.push_glyphs(&glyphs);
                        *glyph_start = new_start;
                        *glyph_len = new_len;
                    }
                    cursor_extra += added;
                }
                LineItem::AtomicBox { fragment_id, x, y } => {
                    let shift = offset + cursor_extra;
                    *if vertical { y } else { x } += shift;
                    shift_along_line(ctx, *fragment_id, shift, vertical);
                }
            }
            new_items.push(item);
        }
        line.item_start = u32::try_from(start).unwrap_or(u32::MAX);
        line.item_len = u32::try_from(new_items.len() - start).unwrap_or(u32::MAX);
        new_lines.push(line);
    }
    let (item_base, _) = ctx.fragments.push_line_items(&new_items);
    for line in &mut new_lines {
        line.item_start = line.item_start.saturating_add(item_base);
    }
    let (line_start, line_len) = ctx.fragments.push_lines(new_lines);
    if let Some(fragment) = ctx.fragments.get_mut(frag) {
        fragment.set_payload(FragmentPayload::LineRange {
            start: line_start,
            len: line_len,
        });
    }
}

/// Measure a ruby column. It never breaks, so both sizes are the wider of base and annotation.
pub fn measure_ruby(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    space: &ConstraintSpace,
) -> IntrinsicSizes {
    let _tab_guard = TabOriginGuard::new(space.tab_origin);
    let Some((base, text)) = column_parts(ctx.boxes, box_id) else {
        return IntrinsicSizes::default();
    };
    let (base_width, text_width) = natural_widths(ctx, base, text, space);
    let width = base_width.max(text_width);
    IntrinsicSizes {
        min_content: width,
        max_content: width,
    }
}

/// A laid out part of a column: its fragment, and its extent over and under its baseline.
struct Part {
    fragment: FragmentId,
    baseline: f32,
    em: (f32, f32),
    line: (f32, f32),
    has_content: bool,
}

#[inline(never)]
fn part_space(space: &ConstraintSpace, inline: f32) -> ConstraintSpace {
    let mut space = space.clone();
    space.used_inline = Some(inline);
    space.used_block = None;
    space.definite_block = false;
    space.annotation_space = 0.0;
    space.ruby_extra = 0.0;
    // The parts are placed by their glyphs, so far from the screen they keep them as well.
    space.keep_inline_band = (f32::NEG_INFINITY, f32::INFINITY);
    space.available.inline = inline;
    space.pct_inline = Some(inline);
    space.fixed_inline = Some(inline);
    space
}

fn layout_base(ctx: &mut LayoutCtx<'_>, base: BoxId, width: f32, natural: f32, align: RubyAlign, sides: Sides, space: &ConstraintSpace, exclusions: &mut ExclusionSpace) -> Part {
    let fragment = ctx.layout_child(base, &part_space(space, width), exclusions);
    let Some(em) = content_em_box(ctx, fragment, sides) else {
        align_fragment(ctx, fragment, width, natural, align, sides);
        return empty_base(ctx, base, fragment, width, align, sides);
    };
    let block = ctx.fragments.get(fragment).map_or(0.0, |f| sides.block(f.border_rect));
    let baseline = sides.baseline(ctx, fragment, block).unwrap_or(block);
    let line = (baseline, block - baseline);
    let mut part = Part { fragment, baseline, em, line, has_content: true };
    // Boxes without a height leave the base as empty as no content at all.
    if em.0.max(em.1) < 1e-3 {
        let font_box = base_font_box(ctx, base, sides);
        resize_part(ctx, fragment, font_box.0, font_box.0 + font_box.1, sides);
        part = Part { fragment, baseline: font_box.0, em: font_box, line, has_content: false };
    }
    align_fragment(ctx, fragment, width, natural, align, sides);
    part
}

fn base_font_box(ctx: &LayoutCtx<'_>, base: BoxId, sides: Sides) -> (f32, f32) {
    ctx.boxes.style(base).map_or((0.0, 0.0), |style| sides.split(crate::fc::inline::style_font_box(&ctx.text.fonts, style)))
}

/// A base without content: its box is its font's box, and its line is an empty line.
fn empty_base(ctx: &mut LayoutCtx<'_>, base: BoxId, fragment: FragmentId, width: f32, align: RubyAlign, sides: Sides) -> Part {
    let line = ctx.boxes.style(base).map_or((0.0, 0.0), |style| {
        let metrics = crate::fc::inline::style_font_metrics(&ctx.text.fonts, style);
        let extents = crate::fc::inline::leading_extents(&metrics, style);
        sides.split((extents.over, extents.under))
    });
    let em = base_font_box(ctx, base, sides);
    resize_part(ctx, fragment, em.0, em.0 + em.1, sides);
    let inline = if align == RubyAlign::Start { 0.0 } else { width * 0.5 };
    synthesize_empty_base_line(ctx, base, fragment, em, inline, sides);
    Part { fragment, baseline: em.0, em, line, has_content: false }
}

/// Lay out an annotation. Its border box is its font's box with its own padding and border, and
/// its extent is its em box with its padding, border and margin.
fn layout_annotation(ctx: &mut LayoutCtx<'_>, text: BoxId, width: f32, natural: f32, align: RubyAlign, sides: Sides, space: &ConstraintSpace, exclusions: &mut ExclusionSpace) -> Part {
    let (margin, inner) = annotation_edges(ctx, text, space);
    let around = margin[1] + margin[3] + inner[1] + inner[3];
    let content = (width - around).max(0.0);
    let fragment = ctx.layout_child(text, &part_space(space, content), exclusions);
    let em = content_em_box(ctx, fragment, sides);
    let font_box = em.and_then(|_| ctx.boxes.style(text)).map_or((0.0, 0.0), |style| sides.split(crate::fc::inline::style_font_box(&ctx.text.fonts, style)));
    let baseline = inner[0] + font_box.0;
    let block = baseline + font_box.1 + inner[2];
    resize_part(ctx, fragment, baseline, block, sides);
    align_fragment(ctx, fragment, content, (natural - around).max(0.0), align, sides);
    // With space of its own in the block axis an annotation takes its whole font box.
    let has_space = [margin[0], margin[2], inner[0], inner[2]].iter().any(|&size| size != 0.0);
    let em = if has_space { font_box } else { em.unwrap_or((0.0, 0.0)) };
    let extent = (margin[0] + inner[0] + em.0, em.1 + inner[2] + margin[2]);
    Part { fragment, baseline, em: extent, line: extent, has_content: true }
}

/// Lay out a ruby column: a base with its annotation over or under it, on the base's baseline.
pub fn layout_ruby(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    space: &ConstraintSpace,
) -> FragmentId {
    let _tab_guard = TabOriginGuard::new(space.tab_origin);
    let (Some(style), Some((base, text))) = (ctx.boxes.style(box_id), column_parts(ctx.boxes, box_id)) else {
        return ctx.alloc_empty_fragment(box_id);
    };
    let (align, under, sides) = (style.ruby_align, space.ruby_under.unwrap_or(style.ruby_under), Sides::new(style));
    let own = sides.split(crate::fc::inline::style_font_box(&ctx.text.fonts, style));
    let (base_natural, text_natural) = natural_widths(ctx, base, text, space);
    let width = base_natural.max(text_natural) + space.ruby_extra;
    let base_align = if space.ruby_extra > 0.0 { RubyAlign::SpaceBetween } else { align };
    // The column already stands clear of the floats on its line.
    let floats = &mut ExclusionSpace::new();
    let base = layout_base(ctx, base, width, base_natural, base_align, sides, space, floats);
    let margin_start = annotation_edges(ctx, text, space).0[3];
    let note = layout_annotation(ctx, text, width, text_natural, align, sides, space, floats);
    let baseline = own.0;
    let block = own.0 + own.1;
    let (rect_width, rect_height) = if sides.vertical { (block, width) } else { (width, block) };
    let rect = PhysicalRect { x: 0.0, y: 0.0, width: rect_width, height: rect_height };
    let from_start = Some(sides.flip_baseline(baseline, block));
    let column = ctx.fragments.alloc_fragment(
        FragmentInit::new(box_id, None, rect).baselines(from_start, from_start),
    );
    let note_baseline = if under { baseline + base.em.1 + note.em.0 } else { baseline - base.em.0 - note.em.1 };
    for (part, inline, over) in [(&base, 0.0, baseline - base.baseline), (&note, margin_start, note_baseline - note.baseline)] {
        if let Some(fragment) = ctx.fragments.get_mut(part.fragment) {
            sides.place(&mut fragment.border_rect, inline, over, block);
        }
        ctx.fragments.append_child(column, part.fragment);
    }
    ctx.fragments.set_ruby_extents(column, RubyExtents {
        line: base.line,
        base: base.em,
        note: note.em,
        note_distance: (note_baseline - baseline).abs(),
        has_base: base.has_content,
        is_under: under,
    });
    column
}

/// The annotations on one side of a line. They share a baseline, over the tallest base.
#[derive(Clone, Copy, Default)]
struct Level {
    base: Option<f32>,
    note: (f32, f32),
}

impl Level {
    fn add(&mut self, base: Option<f32>, note: (f32, f32)) {
        self.base = match (self.base, base) {
            (Some(tallest), Some(base)) => Some(tallest.max(base)),
            (tallest, base) => tallest.or(base),
        };
        self.note = (self.note.0.max(note.0), self.note.1.max(note.1));
    }

    /// Where every base is empty, the annotations stand clear of the line itself.
    fn base(self, line: f32) -> f32 {
        self.base.unwrap_or(line)
    }

    fn reach(self, line: f32) -> f32 {
        if self.note == (0.0, 0.0) && self.base.is_none() { return f32::NEG_INFINITY; }
        self.base(line) + self.note.0 + self.note.1
    }
}

/// The annotations over and under a line.
#[derive(Clone, Copy, Default)]
pub(super) struct Levels {
    over: Level,
    under: Level,
    has_ruby: bool,
    lowest_base: f32,
    /// Ascent and descent of the line without the annotations.
    line: (f32, f32),
}

impl Levels {
    pub(super) fn new(line: (f32, f32)) -> Self {
        Self { line, ..Self::default() }
    }

    pub(super) fn add(&mut self, column: &RubyExtents) {
        self.has_ruby = true;
        let (over, under) = if column.has_base { column.base } else { self.line };
        self.lowest_base = self.lowest_base.max(under);
        if column.is_under {
            self.under.add(column.has_base.then_some(under), column.note);
        } else {
            self.over.add(column.has_base.then_some(over), column.note);
        }
    }

    pub(super) fn has_ruby(&self) -> bool {
        self.has_ruby
    }

    /// How far bases and annotations reach over and under the baseline of the line.
    pub(super) fn reach(&self) -> (f32, f32) {
        (self.over.reach(self.line.0), self.under.reach(self.line.1))
    }

    pub(super) fn lowest(&self) -> f32 {
        self.lowest_base.max(self.under.reach(self.line.1))
    }

    /// Move the annotation of `column` onto the baseline it shares with the others.
    pub(super) fn align(&self, ctx: &mut LayoutCtx<'_>, column: FragmentId, mode: WritingMode) {
        let Some(mut extents) = ctx.fragments.ruby_extents(column) else {
            return;
        };
        let distance = if extents.is_under {
            self.under.base(self.line.1) + self.under.note.0
        } else {
            self.over.base(self.line.0) + self.over.note.1
        };
        let mut shift = distance - extents.note_distance;
        if shift.abs() < 1e-3 {
            return;
        }
        extents.note_distance = distance;
        ctx.fragments.set_ruby_extents(column, extents);
        let note = ctx.fragments.children(column).nth(1);
        let Some(note) = note.and_then(|note| ctx.fragments.get_mut(note)) else {
            return;
        };
        if extents.is_under != mode.over_is_right() {
            shift = -shift;
        }
        let rect = &mut note.border_rect;
        *if mode.is_vertical() { &mut rect.x } else { &mut rect.y } -= shift;
    }
}

fn synthesize_empty_base_line(
    ctx: &mut LayoutCtx<'_>,
    base: BoxId,
    frag: FragmentId,
    (ascent, descent): (f32, f32),
    inline: f32,
    sides: Sides,
) {
    let block = ascent + descent;
    let mut entries: Vec<(wave_dom::NodeId, f32, f32)> = Vec::new();
    let mut stack: Vec<BoxId> = ctx.boxes.children(base).collect();
    while let Some(id) = stack.pop() {
        let Some(node) = ctx.boxes.get(id) else {
            continue;
        };
        if node.kind == BoxKind::Inline {
            if let Some(node_id) = node.node_id {
                let style = ctx.boxes.style_by_id(node.style_id);
                let metrics = crate::fc::inline::style_font_metrics(&ctx.text.fonts, style);
                let (over, under) = sides.split((metrics.ascent, metrics.descent));
                entries.push((node_id, over, under));
            }
        }
        stack.extend(ctx.boxes.children(id));
    }
    if entries.is_empty() {
        return;
    }
    let mut items = Vec::with_capacity(entries.len());
    for (node_id, ascent_part, descent_part) in entries {
        let mut rect = PhysicalRect::default();
        sides.set_block(&mut rect, ascent_part + descent_part);
        sides.place(&mut rect, inline, ascent - ascent_part, block);
        items.push(LineItem::InlineBoxDecoration {
            node_id: Some(node_id),
            generated_by: None,
            rect,
            margin_offset_x: 0.0,
            opacity: 1.0,
            cut_start: false,
            cut_end: false,
            before: 0.0,
        });
        ctx.fragments.register_inline_node(node_id, frag);
    }
    let (item_start, item_len) = ctx.fragments.push_line_items(&items);
    let mut rect = PhysicalRect::default();
    sides.set_block(&mut rect, block);
    let line = LineBox {
        rect,
        baseline: ascent,
        ascent,
        descent,
        item_start,
        item_len,
        truncated_by_line_clamp: false,
        central_baseline: false,
    };
    let (line_start, line_len) = ctx.fragments.push_lines(std::iter::once(line));
    if let Some(fragment) = ctx.fragments.get_mut(frag) {
        fragment.set_payload(FragmentPayload::LineRange {
            start: line_start,
            len: line_len,
        });
    }
}
