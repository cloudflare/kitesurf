// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Ruby annotation metrics and line handling.

use crate::{BoxId, FragmentId};
use crate::box_tree::{BoxKind, BoxTree};
use crate::context::ConstraintSpace;
use crate::fc::LayoutCtx;
use crate::fc::ruby::BaseContent;
use crate::geometry::WritingMode;
use crate::style_extract::BoxStyle;
use super::{Atomic, is_bidi_control_char, Item, Part, Raw, RubyMark, style_by_id};
use super::scratch::InlineScratch;
use super::shape::{breaking_text, takes_part_in_breaking};
use super::super::baseline::Alignment;
use super::super::first_line::first_line_style_at;
use wave_text::bidi_segment::{line_break_opportunities_configured, LineBreakConfig};
use wave_text::fonts::FontId;

pub(super) fn ruby_mark(s: &InlineScratch, start: u32) -> Option<RubyMark> {
    s.rubies
        .binary_search_by_key(&start, |mark| mark.start)
        .ok()
        .map(|index| s.rubies[index])
}
/// The space a ruby column is laid out in: its line's tab origin and its leading space.
#[inline(never)]
pub(super) fn ruby_column_space(
    ctx: &LayoutCtx<'_>,
    s: &mut InlineScratch,
    id: BoxId,
    start: u32,
    advance: f32,
    space: &ConstraintSpace,
) -> Option<Box<ConstraintSpace>> {
    let node = ctx
        .boxes
        .get(id)
        .filter(|node| node.kind == BoxKind::Ruby)?;
    let mut space = Box::new(space.clone());
    space.set_tab_origin(space.tab_origin + advance);
    let mark = ruby_mark(s, start);
    space.set_ruby_keeps_space(mark.is_some_and(|mark| mark.keeps_space));
    space.set_ruby_ends_line(mark.is_some_and(|mark| mark.ends_line));
    if let Some(mark) = mark {
        // The column has no element, so it takes the first-line style of the ruby around it.
        let element = node
            .parent
            .and_then(|parent| ctx.boxes.get(parent)?.node_id);
        let line_style = first_line_style_at(ctx, s, element, node.style_id, mark.start);
        if line_style != node.style_id {
            let under = style_by_id(ctx.boxes, &s.dom_styles, line_style).ruby_under();
            space.set_ruby_under(Some(under));
        }
    }
    Some(space)
}
/// How far the annotation of column `idx` reaches over the text before and after it. Only text
/// in a font no larger than the base's gives way, and only by its own width.
#[inline(never)]
pub(super) fn ruby_overhang(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    idx: usize,
    id: BoxId,
    space: &ConstraintSpace,
    column_end: f32,
) -> (f32, f32) {
    let font_size = ctx.boxes.style(id).map_or(0.0, |style| style.font_size);
    let is_text = |item: &Item, pool: &[Part]| matches!(item, Item::Text(text) if text.mandatory || text.parts(pool).iter().any(|part| !part.bidi_only));
    let opaque = |item: &Item, pool: &[Part]| match item {
        Item::Edge(_) | Item::Float(_) | Item::PendingFloat(..) => false,
        Item::Text(_) => is_text(item, pool),
        _ => true,
    };
    let before = ruby_neighbour(
        s,
        s.items[..idx]
            .iter()
            .rev()
            .filter(|item| opaque(item, &s.parts_pool)),
        font_size,
        true,
    );
    let (start, _) = crate::fc::ruby::overhang(
        ctx,
        id,
        space,
        before,
        crate::fc::ruby::Neighbour::default(),
    );
    let tabs_end = s.items[idx + 1..]
        .iter()
        .position(|item| matches!(item, Item::Atomic(_) | Item::Pending(..)))
        .map_or(s.items.len(), |at| idx + 1 + at);
    see_tabs(s, idx + 1..tabs_end, column_end - start);
    let mut after = ruby_neighbour(
        s,
        s.items[idx + 1..]
            .iter()
            .filter(|item| opaque(item, &s.parts_pool)),
        font_size,
        false,
    );
    let mut following = s.items[idx + 1..]
        .iter()
        .filter(|item| opaque(item, &s.parts_pool));
    let next = following.next();
    // A space at the end of the line is not there to reach over.
    if let (Some(Item::Text(text)), true) = (next, following.next().is_none_or(Item::mandatory)) {
        after.run = (after.run - text.trailing_width).max(0.0);
        after.blank = after.blank.min(after.run);
    }
    if before.run <= 0.0 && after.run <= 0.0 {
        return (0.0, 0.0);
    }
    let (start, end) = crate::fc::ruby::overhang(ctx, id, space, before, after);
    if end > 0.0 {
        fix_tabs(s, idx + 1..tabs_end);
    }
    (start, end)
}
/// Move `advance` past the items in `range` and note the width each tab has there.
pub(super) fn see_tabs(
    s: &mut InlineScratch,
    range: std::ops::Range<usize>,
    mut advance: f32,
) -> f32 {
    for item in &s.items[range] {
        let Item::Text(text) = item else {
            advance += item.width(advance, &s.parts_pool, &s.atomics_pool, &s.edges_pool);
            continue;
        };
        let parts = text.part_start as usize..text.part_start as usize + text.part_len as usize;
        for part in &mut s.parts_pool[parts] {
            let width = part.width(advance);
            if let Some(tab) = &mut part.tab {
                tab.seen = width;
            }
            advance += width;
        }
    }
    advance
}
fn fix_tabs(s: &mut InlineScratch, range: std::ops::Range<usize>) {
    for item in &s.items[range] {
        let Item::Text(text) = item else { continue };
        let parts = text.part_start as usize..text.part_start as usize + text.part_len as usize;
        for tab in s.parts_pool[parts]
            .iter_mut()
            .filter_map(|part| part.tab.as_mut())
        {
            tab.fixed = true;
        }
    }
}
/// The text next to a ruby column. `items` runs outwards from the column and starts with the
/// item beside it. Text in a font larger than the base's never gives way.
fn ruby_neighbour<'a>(
    s: &InlineScratch,
    items: impl Iterator<Item = &'a Item>,
    font_size: f32,
    before: bool,
) -> crate::fc::ruby::Neighbour {
    let mut found = crate::fc::ruby::Neighbour::default();
    let mut blank_open = true;
    for item in items {
        let text = match item {
            Item::Text(text) => text,
            // The annotation of the column before may already reach over the same room.
            Item::Atomic(index) if before && blank_open => {
                if let Some(atom) = s.atomics_pool.get(*index as usize) {
                    found.blank = (found.blank - atom.over_end).max(0.0);
                }
                break;
            }
            _ => break,
        };
        let parts = text.parts(&s.parts_pool);
        let mut parts: Vec<&Part> = parts.iter().filter(|part| !part.bidi_only).collect();
        if before {
            parts.reverse();
        }
        if parts
            .first()
            .is_none_or(|part| part.run.font_size_px > font_size)
        {
            break;
        }
        found.run += text.width(0.0, &s.parts_pool);
        for part in parts {
            if !blank_open {
                break;
            }
            blank_open = add_blank_room(s, part, before, &mut found.blank);
        }
    }
    found
}
/// Add the blank room at the end of `part` that faces the column, and report whether more text
/// behind it can add to it: spaces do, and the blank half of a fullwidth bracket is the last.
fn add_blank_room(s: &InlineScratch, part: &Part, before: bool, blank: &mut f32) -> bool {
    let glyphs = s.shaped.glyphs_for_run(&part.run);
    let mut index = 0;
    while index < glyphs.len() {
        let glyph = &glyphs[if before != part.run.is_rtl {
            glyphs.len() - 1 - index
        } else {
            index
        }];
        let at = (part.text_base as usize).saturating_add(glyph.cluster as usize);
        let ch = s
            .collapsed_buf
            .get(at..)
            .and_then(|rest| rest.chars().next())
            .unwrap_or('\u{FFFC}');
        let advance = match part.tab {
            Some(tab) => tab.seen,
            None if part.run.is_vertical => glyph.y_advance.abs(),
            None => glyph.x_advance,
        };
        if !ch.is_whitespace() {
            let em = part.run.font_size_px;
            if is_fullwidth_bracket(ch, before) && advance > em * 0.75 {
                *blank += advance * 0.5;
            } else if matches!(ch, '\u{B7}' | '\u{30FB}') {
                *blank += em * 0.25;
            }
            return false;
        }
        *blank += advance;
        index += 1;
    }
    true
}
/// Fullwidth brackets whose blank half is on the side after them (`closing`) or before them.
fn is_fullwidth_bracket(ch: char, closing: bool) -> bool {
    match ch {
        '\u{3008}'..='\u{3011}' | '\u{3014}'..='\u{301B}' => (u32::from(ch) % 2 == 1) == closing,
        '\u{FF08}' | '\u{FF3B}' | '\u{FF5B}' | '\u{FF5F}' | '\u{301D}' => !closing,
        '\u{FF09}' | '\u{FF3D}' | '\u{FF5D}' | '\u{FF60}' | '\u{301E}' | '\u{301F}' => closing,
        _ => false,
    }
}
#[inline(never)]
pub(super) fn apply_ruby_overhang(
    ctx: &mut LayoutCtx<'_>,
    fragment: FragmentId,
    atom: &mut Atomic,
    start: f32,
    end: f32,
    vertical: bool,
) {
    let total = start + end;
    if total <= 0.0 {
        return;
    }
    if let Some(column) = ctx.fragments.get_mut(fragment) {
        let inline = if vertical {
            &mut column.border_rect.height
        } else {
            &mut column.border_rect.width
        };
        *inline = (*inline - total).max(0.0);
    }
    let children: Vec<FragmentId> = ctx.fragments.children(fragment).collect();
    for child in children {
        let Some(child) = ctx.fragments.get_mut(child) else {
            continue;
        };
        if vertical {
            child.border_rect.y -= start;
        } else {
            child.border_rect.x -= start;
        }
    }
    atom.inline = (atom.inline - total).max(0.0);
    let inline = if vertical {
        &mut atom.size.height
    } else {
        &mut atom.size.width
    };
    *inline = (*inline - total).max(0.0);
}
pub(super) fn ruby_break_after(
    s: &InlineScratch,
    mark: Option<RubyMark>,
    cfg: LineBreakConfig,
) -> bool {
    if !cfg.white_space.allows_wrap() {
        return false;
    }
    let Some(mark) = mark else { return false };
    let end = (mark.start + mark.len) as usize;
    let (Some(base), Some(rest)) = (
        s.collapsed_buf.get(mark.start as usize..end),
        s.collapsed_buf.get(end..),
    ) else {
        return false;
    };
    let is_empty = |mark: RubyMark| mark.content == BaseContent::Nothing;
    let first = if is_empty(mark) {
        Some(AFTER_EMPTY_BASE)
    } else {
        base.chars().next_back()
    };
    let Some(first) = first else {
        return false;
    };
    let mut probe = String::with_capacity(16);
    probe.push(first);
    let mut following = rest
        .char_indices()
        .filter(|&(_, ch)| !is_bidi_control_char(ch))
        .take(2);
    if let Some((at, ch)) = following.next() {
        let next = u32::try_from(end + at)
            .ok()
            .and_then(|start| ruby_mark(s, start));
        probe.push(if next.is_some_and(is_empty) {
            BEFORE_EMPTY_BASE
        } else {
            ch
        });
    }
    probe.extend(following.map(|(_, ch)| ch));
    let boundary = first.len_utf8();
    let mut breaks = Vec::new();
    line_break_opportunities_configured(&probe, probe.is_ascii(), cfg, &mut breaks);
    breaks
        .iter()
        .any(|b| b.byte_offset as usize == boundary && !b.mandatory && !b.soft_hyphen)
}
/// Stand-ins for a ruby base without content: a line breaks before it as before an opening mark,
/// and never right after it.
const BEFORE_EMPTY_BASE: char = '(';
const AFTER_EMPTY_BASE: char = '\u{2060}';
/// Whether the text at `ri` is all that a ruby holds after its last annotation.
fn is_ruby_tail(raw: &[Raw], ri: usize) -> bool {
    let ends_ruby = raw[ri + 1..]
        .iter()
        .take_while(|item| !takes_part_in_breaking(item))
        .any(|item| matches!(item, Raw::Edge(edge, false) if edge.is_ruby));
    let starts_ruby = |item: &&Raw| matches!(item, Raw::Edge(edge, true) if edge.is_ruby);
    let before = raw[..ri]
        .iter()
        .rev()
        .find(|item| takes_part_in_breaking(item) || starts_ruby(item));
    ends_ruby && matches!(before, Some(Raw::Ruby(..) | Raw::Edge(..)))
}
/// A symbol marker inside the item is a box of its own, so the line may break after it. Its own
/// style never wraps, so the content behind it says whether lines do.
pub(super) fn marker_ends_with_break(boxes: &BoxTree, s: &InlineScratch, marker: usize) -> bool {
    let next = s.raw[marker + 1..]
        .iter()
        .find(|item| takes_part_in_breaking(item));
    let Some(Raw::Text(text)) = next else {
        return true;
    };
    style_by_id(boxes, &s.dom_styles, text.style_id)
        .white_space
        .allows_wrap()
}
pub(super) fn boundary_break_after(s: &mut InlineScratch, ri: usize, cfg: LineBreakConfig) -> bool {
    let InlineScratch {
        raw,
        collapsed_buf,
        next_break_text,
        prev_break_text,
        probe,
        probe_breaks,
        ..
    } = s;
    if !cfg.white_space.allows_wrap() {
        return false;
    }
    let Some(Raw::Text(text)) = raw.get(ri).copied() else {
        return false;
    };
    let start = text.start as usize;
    let end = start
        .saturating_add(text.len as usize)
        .min(collapsed_buf.len());
    let source = &collapsed_buf[start..end];
    if source.is_empty() {
        return false;
    }
    // A line may break before a box on it whatever character comes first, even a no-break space.
    let after_at = next_break_text.get(ri).copied().unwrap_or(u32::MAX);
    let after = usize::try_from(after_at)
        .ok()
        .and_then(|index| raw.get(index));
    if matches!(after, Some(Raw::Atomic(..))) {
        return true;
    }
    let Some(next) = breaking_text(after) else {
        return source
            .chars()
            .next_back()
            .is_some_and(|c| matches!(c, ' ' | '\t'));
    };
    let next_start = next.start as usize;
    let next_end = next_start
        .saturating_add(next.len as usize)
        .min(collapsed_buf.len());
    let next_source = &collapsed_buf[next_start..next_end];
    if next_source.is_empty() {
        return source
            .chars()
            .next_back()
            .is_some_and(|c| matches!(c, ' ' | '\t'));
    }
    probe.clear();
    let mut tail_chars = source.chars().rev();
    let last_ch = tail_chars.next();
    let prev_ch = tail_chars.next().or_else(|| {
        let prev_at = prev_break_text.get(ri).copied().unwrap_or(u32::MAX);
        let prev = usize::try_from(prev_at)
            .ok()
            .and_then(|index| raw.get(index));
        let prev = breaking_text(prev)?;
        let ps = prev.start as usize;
        let pe = ps
            .saturating_add(prev.len as usize)
            .min(collapsed_buf.len());
        collapsed_buf[ps..pe].chars().next_back()
    });
    if let Some(ch) = prev_ch {
        probe.push(ch);
    }
    // White space alone at the end of a ruby breaks like a letter.
    let is_tail = source.chars().all(|ch| ch == ' ') && is_ruby_tail(raw.as_slice(), ri);
    if let Some(ch) = last_ch {
        probe.push(if is_tail { 'a' } else { ch });
    }
    let boundary = probe.len();
    if matches!(after, Some(Raw::Ruby(_, _, _, mark)) if mark.content == BaseContent::Nothing) {
        probe.push(BEFORE_EMPTY_BASE);
    } else {
        probe.extend(next_source.chars().take(2));
    }
    probe_breaks.clear();
    let ascii = probe.is_ascii();
    line_break_opportunities_configured(probe.as_str(), ascii, cfg, probe_breaks);
    probe_breaks
        .iter()
        .any(|b| b.byte_offset as usize == boundary && !b.mandatory && !b.soft_hyphen)
}
/// Grow a line so its ruby annotations fit, and report the empty space at its end, or how far its
/// annotations reach past that end as a negative number. `ascent` and `descent` are those of the
/// line without annotations. A negative `space_before` belongs to annotations of the line before.
pub(super) fn ruby_line_extents(
    fonts: &wave_text::fonts::FontRegistry,
    items: &[Item],
    parts_pool: &[Part],
    atomics: &[Atomic],
    alignment: &Alignment,
    style: &BoxStyle,
    (ascent, descent): (f32, f32),
    space_before: f32,
    has_ruby: bool,
) -> (f32, f32, f32) {
    let levels = if has_ruby {
        ruby_levels(items, atomics, (ascent, descent))
    } else {
        crate::fc::ruby::Levels::new((ascent, descent))
    };
    let filled = if levels.has_ruby() {
        levels.filled()
    } else {
        (0.0, 0.0)
    };
    let (mut highest, mut lowest) = (filled.0.max(0.0), filled.1.max(0.0));
    for item in items {
        match item {
            Item::Atomic(index) => {
                if let Some(atom) = atomics
                    .get(*index as usize)
                    .filter(|atom| atom.ruby.is_none())
                {
                    let shift = alignment.resolve(atom.shift(style.writing_mode));
                    let (over, under) = atom.filled(style.writing_mode);
                    (highest, lowest) = (highest.max(over - shift), lowest.max(under + shift));
                }
            }
            Item::Text(text) => {
                for part in text.parts(parts_pool) {
                    if part.bidi_only || part.is_blank() {
                        continue;
                    }
                    if let Some(id) = FontId::from_index(part.run.font_id) {
                        let (over, under) = crate::fc::ruby::em_box(
                            fonts,
                            id,
                            part.run.font_size_px,
                            style.uses_central_baseline(),
                        );
                        (highest, lowest) = (highest.max(over), lowest.max(under));
                    }
                }
            }
            _ => {}
        }
    }
    let starts_over = style.writing_mode.block_start_is_over();
    let from_start = |(over, under): (f32, f32)| {
        if starts_over {
            (over, under)
        } else {
            (under, over)
        }
    };
    let reach = if levels.has_ruby() {
        levels.reach()
    } else {
        (f32::NEG_INFINITY, f32::NEG_INFINITY)
    };
    let (own, reach, filled) = (
        from_start((ascent, descent)),
        from_start(reach),
        from_start((highest, lowest)),
    );
    let pushed = -space_before - (own.0 - filled.0).max(0.0);
    let grow_start = if space_before < 0.0 {
        pushed.max(reach.0 - own.0 - space_before)
    } else {
        reach.0 - own.0 - space_before
    };
    let grow_start = grow_start.max(0.0);
    let grow_end = (reach.1 - own.1).max(0.0);
    let gap = if grow_end > 0.0 {
        -grow_end
    } else {
        (own.1 - filled.1).max(0.0)
    };
    let (over, under) = from_start((own.0 + grow_start, own.1 + grow_end));
    (over, under, gap)
}
pub(super) fn align_annotations(
    ctx: &mut LayoutCtx<'_>,
    items: &[Item],
    atomics: &[Atomic],
    mode: WritingMode,
    line: (f32, f32),
) {
    let levels = ruby_levels(items, atomics, line);
    if !levels.has_ruby() {
        return;
    }
    for item in items {
        if let Item::Atomic(index) = item {
            if let Some(atom) = atomics.get(*index as usize) {
                if let (Some(_), Some(column)) = (atom.ruby, atom.fragment) {
                    levels.align(ctx, column, mode);
                }
            }
        }
    }
}
fn ruby_levels(items: &[Item], atomics: &[Atomic], line: (f32, f32)) -> crate::fc::ruby::Levels {
    let mut levels = crate::fc::ruby::Levels::new(line);
    for item in items {
        if let Item::Atomic(index) = item {
            if let Some(ruby) = atomics
                .get(*index as usize)
                .and_then(|atom| atom.ruby.as_ref())
            {
                levels.add(ruby);
            }
        }
    }
    levels
}
