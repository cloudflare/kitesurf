// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Line breaking and line plan construction.

use crate::BoxId;
use crate::context::ExclusionSpace;
use crate::fc::block::clear_flags;
use crate::fc::LayoutCtx;
use crate::geometry::{Direction, PhysicalSize};
use crate::style_extract::{BoxStyle, DisplayMode};
use super::{
    Atomic, Edge, Edges, FIT_SLACK, is_out_of_flow, ITEM_BIDI, ITEM_BREAK_CHANCE, ITEM_EDGE,
    ITEM_VISIBLE, item_width_soa, Item, Part, Plan, PlanInput, short_paths,
};
#[cfg(test)]
use super::FAST_PLAN_HITS;
use super::geometry::{central_split, logical_rect};
use super::line_metrics::{item_line_height, line_base, line_metrics, strut_line_height};
use super::ruby::ruby_line_extents;
use super::scratch::InlineScratch;
use super::super::baseline::{Alignment, BaselineShift};
use super::super::floats::{FloatFrame, LineFloat};
use wave_text::bidi_segment::WhiteSpaceMode;

/// A free band as offsets in the box that starts at `origin` and is `inline` wide. An end that no
/// float moved is exactly the one of the box, or a rounding error would move text aligned to it.
pub(in crate::fc::inline) fn local_band(band: (f32, f32), origin: f32, inline: f32) -> (f32, f32) {
    let start = (band.0 - origin).clamp(0.0, inline);
    let end = if band.1 < origin + inline {
        (band.1 - origin).clamp(start, inline)
    } else {
        inline
    };
    (start, end)
}
/// The part of a box as wide as `inline` that a line at `at` can use. Only floats beside it narrow
/// it: a negative margin moves the box out of its context, and text that just fits must not wrap.
fn line_band(
    exclusions: &ExclusionSpace,
    at: f32,
    step: f32,
    origin: f32,
    inline: f32,
) -> (f32, f32) {
    if exclusions.ends_above(at) {
        return (0.0, inline);
    }
    local_band(
        exclusions.available_band(at, step, (origin, origin + inline)),
        origin,
        inline,
    )
}
/// How far a line has to move down for its first item to fit in `within`, the box around it. One
/// that is wider than the box only has to get past the floats beside it.
fn first_item_retry(
    exclusions: &ExclusionSpace,
    at: f32,
    width: f32,
    band_width: f32,
    first_indent: f32,
    step: f32,
    within: (f32, f32),
) -> Option<f32> {
    let inline = within.1 - within.0;
    let over_band = width > band_width - first_indent + FIT_SLACK;
    if !over_band {
        return None;
    }
    let needed = (width + first_indent).min(inline) - FIT_SLACK;
    let (next, _, _) = exclusions.find_band_for_box(at, needed, step, within);
    (next > at + FIT_SLACK).then_some(next - at)
}
fn wrap_at_previous_break(
    last_break: Option<(usize, f32, f32, f32, bool)>,
    start: usize,
    index: usize,
) -> Option<(usize, f32, f32, f32, bool)> {
    let (brk_index, used, tail, height, shown) = last_break?;
    (brk_index > start && brk_index <= index).then_some((brk_index, used, tail, height, shown))
}

/// Whether anything on the line that starts at `from` takes up width. A line without it fits
/// beside floats that leave no room.
#[allow(clippy::too_many_arguments)]
fn needs_width(
    items: &[Item],
    pool: &[Part],
    atomics: &[Atomic],
    edges: &[Edge],
    advances: &[f32],
    flags: &[u8],
    from: usize,
) -> bool {
    let (mut used, mut tail) = (0.0f32, 0.0f32);
    for (index, item) in items.iter().enumerate().skip(from) {
        let width = item_width_soa(item, used, pool, atomics, edges, index, advances, flags);
        used += width;
        let flag = flags.get(index).copied().unwrap_or(0);
        if flag & ITEM_EDGE == 0 && flag & ITEM_BIDI == 0 && !item.keeps_trailing(width) {
            tail = item.tail_after(width, tail);
        }
        if used - tail > FIT_SLACK {
            return true;
        }
        if item.mandatory() {
            return false;
        }
    }
    false
}

/// Skip the edges at a break up to the last end edge: they stay on the line of the content before
/// them, and so do the empty boxes among them.
pub(super) fn after_end_edges(
    items: &[Item],
    pool: &[Part],
    edges: &[Edge],
    from: usize,
) -> (usize, f32) {
    let gap = EdgeGap::after(items, pool, edges, from);
    (gap.last, gap.width)
}
/// The edges between the content before an item and the content after it.
#[derive(Clone, Copy, Default)]
struct EdgeGap {
    /// The item behind the last end edge, where a line that breaks in this gap starts.
    last: usize,
    /// The item that ends the gap.
    end: usize,
    /// Width of the edges before `last`.
    width: f32,
}
impl EdgeGap {
    fn after(items: &[Item], pool: &[Part], edges: &[Edge], from: usize) -> Self {
        let (mut last, mut width, mut opened, mut has_opened) = (from, 0.0f32, 0.0f32, false);
        for (at, item) in items.iter().enumerate().skip(from) {
            match item {
                Item::Edge(index) => match edges.get(*index as usize) {
                    Some(edge) if edge.start => {
                        opened += edge.width;
                        has_opened = true;
                    }
                    Some(edge) => {
                        width += opened + edge.width;
                        (last, opened, has_opened) = (at + 1, 0.0, false);
                    }
                    None => {
                        return Self {
                            last,
                            end: at,
                            width,
                        }
                    }
                },
                // A float right after a break opportunity stays with the line before it.
                Item::Float(_) if !has_opened => last = at + 1,
                item if item.is_bidi_marker(pool) => {}
                _ => {
                    return Self {
                        last,
                        end: at,
                        width,
                    }
                }
            }
        }
        Self {
            last,
            end: items.len(),
            width,
        }
    }
}

/// Widths of the clone edges open at each position between items: `start[p]` opens a line that
/// starts at p, `end[p]` closes a line that ends at p.
pub(super) fn clone_edge_widths_into(
    items: &[Item],
    edges: &[Edge],
    start: &mut Vec<f32>,
    end: &mut Vec<f32>,
) {
    start.clear();
    end.clear();
    if !items.iter().any(|item| matches!(item, Item::Edge(index) if edges.get(*index as usize).is_some_and(|edge| edge.clone))) {
        return;
    }
    start.resize(items.len() + 1, 0.0);
    end.resize(items.len() + 1, 0.0);
    let mut open: Vec<(usize, f32, f32)> = Vec::new();
    for (at, item) in items.iter().enumerate() {
        let Item::Edge(index) = item else { continue };
        let Some(edge) = edges.get(*index as usize) else {
            continue;
        };
        if !edge.clone {
            continue;
        }
        if edge.start {
            open.push((at, edge.width, edge.other_width));
        } else if let Some((from, start_w, end_w)) = open.pop() {
            start[from + 1] += start_w;
            start[at + 1] -= start_w;
            end[from + 1] += end_w;
            end[at + 1] -= end_w;
        }
    }
    for at in 1..start.len() {
        start[at] += start[at - 1];
        end[at] += end[at - 1];
    }
}

/// The collapsed-buffer offset of the first glyph an item carries.
fn item_bidi_offset(item: &Item, pool: &[Part], atomics: &[Atomic]) -> Option<u32> {
    match item {
        Item::Text(text) => text
            .parts(pool)
            .first()
            .map(|part| part.text_base.saturating_add(part.run.source_start)),
        Item::Atomic(index) => atomics.get(*index as usize).map(|atom| atom.bidi_offset),
        _ => None,
    }
}

fn para_base_rtl(para_base: &[(u32, bool)], offset: u32) -> bool {
    let index = para_base.partition_point(|(start, _)| *start <= offset);
    para_base
        .get(index.saturating_sub(1))
        .is_some_and(|(_, rtl)| *rtl)
}
/// The spaces at the end of a line, which can stand on both sides of an inline edge.
#[derive(Default)]
struct TailSpaces {
    split: bool,
    /// Where the spaces before the first edge end.
    first_end: f32,
    edge_since: bool,
}

impl TailSpaces {
    /// Note an item that ends at `used`. `follows` is set when spaces end the line before it.
    fn add(&mut self, item: &Item, width: f32, used: f32, follows: bool) {
        let is_space = width > 0.0 && item.kept_space() >= width;
        if is_space && follows {
            self.split |= self.edge_since;
            if !self.split {
                self.first_end = used;
            }
            return;
        }
        (self.split, self.edge_since) = (false, false);
        if is_space || item.trailing() > 0.0 {
            self.first_end = used;
        }
    }
}
fn single_line_plan(
    input: PlanInput<'_>,
    alignment: &mut Alignment,
    exclusions: &ExclusionSpace,
    plans: &mut Vec<Plan>,
) -> Option<f32> {
    let PlanInput {
        items,
        parts_pool,
        atomics,
        edges,
        advances,
        flags,
        clone_start,
        clone_end,
        fonts,
        style,
        inline,
        block_origin,
        exclusion_inline_origin,
        indent,
        strut_height,
        first_line_style,
        quirks,
        para_base,
        annotation_space,
        track_ruby,
        line_ends,
        trim_start,
        ..
    } = input;
    if quirks
        || (track_ruby && atomics.iter().any(|atom| atom.ruby.is_some()))
        || !line_ends.is_empty()
        || items.is_empty()
    {
        return None;
    }
    let strut_style = first_line_style.unwrap_or(style);
    let first_indent = if style.indented_lines().is_hanging() {
        0.0
    } else {
        indent
    };
    let step = strut_height.max(FIT_SLACK);
    let band = line_band(
        exclusions,
        block_origin,
        step,
        exclusion_inline_origin,
        inline,
    );
    let band_width = band.1 - band.0;
    if band_width <= FIT_SLACK && inline > FIT_SLACK {
        return None;
    }
    let limit = band_width - first_indent + FIT_SLACK;
    let mut used = clone_start.first().copied().unwrap_or(0.0);
    let (mut tail, mut tail_spaces, mut visible, base) = (
        0.0f32,
        TailSpaces::default(),
        false,
        line_base(fonts, strut_style, false),
    );
    let mut plan_height = base.line_height.max(0.0);
    alignment.start_line(Some((base.ascent, base.descent)));
    for (index, item) in items.iter().enumerate() {
        let flag = flags.get(index).copied().unwrap_or(0);
        if flag & (ITEM_BIDI | ITEM_BREAK_CHANCE) != 0 {
            return None;
        }
        let width = item_width_soa(
            item,
            first_indent + used,
            parts_pool,
            atomics,
            edges,
            index,
            advances,
            flags,
        );
        used += width;
        if used + clone_end.get(index + 1).copied().unwrap_or(0.0) > limit {
            return None;
        }
        if flag & ITEM_VISIBLE != 0 {
            visible = true;
        }
        match item {
            Item::Text(text) => {
                if text.mandatory || text.forced_break {
                    return None;
                }
                for part in text.parts(parts_pool) {
                    if part.bidi_only {
                        continue;
                    }
                    if !text.conditional_hyphen {
                        plan_height = plan_height.max(part.line_height);
                    }
                    let (over, under) = if base.central {
                        central_split(part.ascent, part.descent)
                    } else {
                        (part.ascent, part.descent)
                    };
                    let fits = part.line_height <= base.line_height + FIT_SLACK
                        && (base.has_line_height
                            || (over <= base.ascent + FIT_SLACK
                                && under <= base.descent + FIT_SLACK));
                    if !(part.base == BaselineShift::default() && fits) {
                        alignment.add(part.base, over, under);
                    }
                }
                tail_spaces.add(item, width, used, tail > 0.0);
                tail = item.tail_after(width, tail);
            }
            Item::Atomic(index) => {
                if let Some(atom) = atomics.get(*index as usize) {
                    plan_height = plan_height.max(match &atom.ruby {
                        Some(ruby) => ruby.line.0 + ruby.line.1,
                        None => atom.margin_before + atom.block + atom.margin_after,
                    });
                    let (over, under) = atom
                        .ruby
                        .map_or_else(|| atom.over_under(style.writing_mode), |ruby| ruby.line);
                    alignment.add(atom.shift(style.writing_mode), over, under);
                }
                tail_spaces.add(item, width, used, tail > 0.0);
                tail = item.tail_after(width, tail);
            }
            Item::Edge(index) => {
                if tail > 0.0 {
                    tail_spaces.edge_since = true;
                }
                if let Some(edge) = edges.get(*index as usize) {
                    if edge.start {
                        alignment.add(edge.base, edge.extents.over, edge.extents.under);
                    }
                }
            }
            _ => return None,
        }
    }
    used += clone_end.get(items.len()).copied().unwrap_or(0.0);
    let base_rtl = items
        .iter()
        .find_map(|item| item_bidi_offset(item, parts_pool, atomics))
        .map_or(style.direction == Direction::Rtl, |offset| {
            para_base_rtl(para_base, offset)
        });
    let (ascent, descent) = alignment.finish_line();
    let extra = (plan_height - (ascent + descent)).max(0.0) * 0.5;
    let (ascent, descent) = (ascent + extra, descent + extra);
    let own_extents = (ascent, descent);
    let (mut ascent, mut descent, mut bottom_gap) = (ascent, descent, 0.0);
    if track_ruby {
        alignment.place(ascent, descent);
        let (over, under, gap) = ruby_line_extents(
            fonts,
            items,
            parts_pool,
            atomics,
            alignment,
            style,
            (ascent, descent),
            annotation_space,
            false,
        );
        (ascent, descent, bottom_gap) = (over, under, gap);
    }
    let mut plan = Plan {
        start: 0,
        end: items.len(),
        block: 0.0,
        height: (ascent + descent).max(plan_height),
        ascent,
        descent,
        band,
        indent: first_indent,
        used,
        trailing: tail,
        tail_first_end: tail_spaces.first_end,
        start_pad: clone_start.first().copied().unwrap_or(0.0),
        visible,
        wrapped: false,
        truncated: false,
        hidden: false,
        tail_split: tail_spaces.split,
        base_rtl,
        bottom_gap,
        own_extents,
    };
    let mut line_end = plan.height.max(FIT_SLACK);
    if visible && trim_start {
        let trim = crate::fc::text_box::line_trim(
            fonts,
            strut_style,
            plan.ascent,
            plan.descent,
            true,
            true,
        );
        plan.block -= trim;
        line_end -= trim;
    }
    plans.push(plan);
    #[cfg(test)]
    FAST_PLAN_HITS.with(|count| count.set(count.get() + 1));
    Some(if visible { line_end } else { 0.0 })
}
#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub(super) fn make_plans(
    input: PlanInput<'_>,
    alignment: &mut Alignment,
    floats: &mut [LineFloat],
    exclusions: &mut ExclusionSpace,
    plans: &mut Vec<Plan>,
) -> f32 {
    let PlanInput {
        items,
        parts_pool,
        atomics,
        edges,
        advances,
        flags,
        clone_start,
        clone_end,
        fonts,
        style,
        inline,
        block_origin,
        exclusion_inline_origin,
        indent,
        strut_height,
        first_line_style,
        wrap,
        quirks,
        para_base,
        annotation_space,
        track_ruby,
        holds_annotations,
        line_ends,
        trim_start,
    } = input;
    plans.clear();
    if short_paths() {
        if let Some(block) = single_line_plan(input, alignment, exclusions, plans) {
            return block;
        }
    }
    // From here on there are only the ends of boxes, floats and chances to break.
    let closing_start = items
        .iter()
        .rposition(|item| {
            !matches!(item, Item::Edge(index) if edges.get(*index as usize).is_some_and(|edge| !edge.start))
                && !matches!(item, Item::Float(_))
                && !item.is_bidi_marker(parts_pool)
                && !item.is_break_chance()
        })
        .map_or(0, |at| at + 1);
    let is_break_spaces = style.white_space == WhiteSpaceMode::BreakSpaces;
    // The gap under the last line and the end of that line without the annotations under it.
    let (mut previous_gap, mut previous_end) = (0.0f32, 0.0f32);
    let mut held_below = 0.0f32;
    let within = (exclusion_inline_origin, exclusion_inline_origin + inline);
    let first_line_strut = first_line_style.map(|line| strut_line_height(line, fonts));
    let line_quirks = quirks && style.display != DisplayMode::ListItem;
    let style_base = line_base(fonts, style, line_quirks);
    let first_base = first_line_style.map(|line| line_base(fonts, line, line_quirks));
    let frame = FloatFrame {
        inline_origin: exclusion_inline_origin,
        block_origin,
        inline,
        direction: style.direction,
    };
    // Floats that did not fit on their line, as a range of `items` that also covers other items.
    let mut waiting: Option<(usize, usize)> = None;
    let (mut index, mut block, mut count) = (0usize, 0.0f32, 0usize);
    // The last run of out-of-flow boxes, so that a long run is only searched once.
    let mut out_of_flow = 0..0usize;
    let items_len = items.len();
    while index < items_len {
        if let Some((from, to)) = waiting.take() {
            place_floats(&items[from..to], floats, frame, exclusions, block);
        }
        let step = strut_height.max(FIT_SLACK);
        let at = block_origin + block;
        let mut band = line_band(exclusions, at, step, exclusion_inline_origin, inline);
        if band.1 - band.0 <= FIT_SLACK
            && inline > FIT_SLACK
            && needs_width(items, parts_pool, atomics, edges, advances, flags, index)
        {
            let (next, _, _) = exclusions.find_band_for_box(at, FIT_SLACK, step, within);
            if next > at + FIT_SLACK {
                block += next - at;
                continue;
            }
        }
        let (start, mut used, mut tail) = (
            index,
            clone_start.get(index).copied().unwrap_or(0.0),
            0.0f32,
        );
        let mut tail_spaces = TailSpaces::default();
        let (mut last_space_starts, mut last_space_nonhang) = (false, 0.0f32);
        let (mut first_content, mut reached) = (index, index);
        let (mut shown, mut wrapped, mut forced) = (false, false, false);
        let (mut prev_break_after, mut after_box, mut after_ruby) = (false, false, false);
        let mut last_break: Option<(usize, f32, f32, f32, bool)> = None;
        // The last break that cuts no word, and whether the item before this one ends in a cut.
        let (mut last_whole_break, mut prev_is_cut) = (None, false);
        // The first start edge after a break moves to the next line with the content it opens.
        let mut open_edge: Option<(usize, f32, f32)> = None;
        let mut gap = EdgeGap::default();
        // The last break before the content at hand, and whether a box has opened after it.
        let (mut content_break, mut has_opened) = (None, false);
        let strut_style = if count == 0 {
            first_line_style.unwrap_or(style)
        } else {
            style
        };
        let line_strut = if quirks && style.display != DisplayMode::ListItem {
            0.0
        } else if count == 0 {
            first_line_strut.unwrap_or(strut_height)
        } else {
            strut_height
        };
        let mut plan_height = line_strut.max(0.0);
        let is_indented = count == 0
            || (style.indented_lines().is_each_line() && start > 0 && items[start - 1].mandatory());
        let first_indent = if is_indented != style.indented_lines().is_hanging() {
            indent
        } else {
            0.0
        };
        let mut retry_advance = None;
        let line_end = line_ends.get(plans.len()).copied();
        while index < items_len {
            if line_end == Some(index) && index > start {
                wrapped = true;
                break;
            }
            let item = &items[index];
            if let Item::Float(float) = item {
                first_content += usize::from(first_content == index);
                let free = band.1 - band.0 - first_indent - (used - tail).max(0.0);
                let outer = floats
                    .get(*float as usize)
                    .filter(|float| !float.is_placed())
                    .map(LineFloat::outer_inline);
                if outer
                    .is_some_and(|outer| waiting.is_none() && (!shown || outer <= free + FIT_SLACK))
                {
                    place_floats(&items[index..=index], floats, frame, exclusions, block);
                    band = line_band(exclusions, at, step, exclusion_inline_origin, inline);
                } else if outer.is_some() {
                    waiting = Some((waiting.map_or(index, |(from, _)| from), index + 1));
                }
                index += 1;
                reached = index;
                continue;
            }
            let flag = flags.get(index).copied().unwrap_or(0);
            let width = item_width_soa(
                item,
                first_indent + used,
                parts_pool,
                atomics,
                edges,
                index,
                advances,
                flags,
            );
            let band_width = band.1 - band.0;
            let is_edge = flag & ITEM_EDGE != 0;
            let is_break_chance = flag & ITEM_BREAK_CHANCE != 0;
            let bidi_marker = !is_edge && flag & ITEM_BIDI != 0;
            if index == first_content && !shown {
                if let Some(delta) = first_item_retry(
                    exclusions,
                    at,
                    width,
                    band_width,
                    first_indent,
                    step,
                    within,
                ) {
                    retry_advance = Some(delta);
                    break;
                }
            }
            // A break chance after a space in its own item wraps a line that the space overflows.
            if is_break_chance && shown && index > start {
                let limit = band_width - first_indent + FIT_SLACK;
                let by_space = last_space_starts && used - tail - last_space_nonhang <= limit;
                if used - tail > limit && by_space {
                    wrapped = true;
                    break;
                }
            }
            if is_edge && index >= gap.end {
                gap = EdgeGap::after(items, parts_pool, edges, index);
            }
            // A space before an end edge or an empty box hangs, so that edge never starts a line.
            // It is only measured when nothing comes after it.
            let hangs = tail > 0.0 && is_edge && index < gap.last;
            let trailing_break = if hangs || item.keeps_trailing(width) || is_break_chance {
                tail
            } else {
                item.tail_after(width, tail)
            };
            if is_out_of_flow(item) && !out_of_flow.contains(&index) {
                out_of_flow = index
                    ..items[index..]
                        .iter()
                        .position(|item| !is_out_of_flow(item))
                        .map_or(items_len, |run| index + run);
            }
            // Spaces and a forced break stay on the line of the box before them, even when that
            // overflows. So does an out-of-flow box with only a forced break or the end behind it.
            let ends_line = item.is_forced_break()
                || (after_box && (width > 0.0 || item.mandatory()) && width <= trailing_break)
                || (is_out_of_flow(item)
                    && items.get(out_of_flow.end).is_none_or(Item::is_forced_break));
            // The end edges of a ruby, and of the boxes that end with it, stay beside its content.
            let closes_ruby = matches!(item, Item::Edge(index) if edges.get(*index as usize).is_some_and(|edge| !edge.start && (edge.is_ruby || after_ruby)));
            after_ruby = match item {
                Item::Atomic(index) => atomics
                    .get(*index as usize)
                    .is_some_and(|atom| atom.ruby.is_some()),
                _ if bidi_marker => after_ruby,
                _ => closes_ruby,
            };
            let over = !ends_line
                && !closes_ruby
                && !is_break_chance
                && !(width == 0.0 && item.mandatory())
                && !(hangs && gap.last < items_len)
                && !(is_break_spaces && is_edge)
                && used + width - trailing_break.max(item.kept_space())
                    + clone_end.get(index + 1).copied().unwrap_or(0.0)
                    > band_width - first_indent + FIT_SLACK;
            if shown && index > start && over {
                let before_word = wrap_at_previous_break(last_whole_break, start, index)
                    .filter(|found| prev_is_cut && found.4);
                // An end edge that does not fit takes the content before it along.
                let closes_content = matches!(item, Item::Edge(index) if edges.get(*index as usize).is_some_and(|edge| !edge.start))
                    && !has_opened;
                if prev_break_after && before_word.is_none() && !closes_content {
                    let (at, at_used, at_height) = open_edge.unwrap_or((index, used, plan_height));
                    let (after, close_width) = after_end_edges(items, parts_pool, edges, at);
                    (index, used, plan_height) = (after, at_used + close_width, at_height);
                    wrapped = true;
                    break;
                }
                if let Some((brk_index, brk_used, brk_tail, brk_height, brk_shown)) = before_word
                    .or_else(|| {
                        wrap_at_previous_break(
                            if closes_content {
                                content_break
                            } else {
                                last_break
                            },
                            start,
                            index,
                        )
                    })
                {
                    let (brk_index, close_width) =
                        after_end_edges(items, parts_pool, edges, brk_index);
                    index = brk_index;
                    used = brk_used + close_width;
                    tail = brk_tail;
                    plan_height = brk_height;
                    shown = brk_shown;
                    wrapped = true;
                    break;
                }
                let retry = (!prev_break_after && last_break.is_none())
                    .then(|| {
                        first_item_retry(
                            exclusions,
                            at,
                            used + width,
                            band_width,
                            first_indent,
                            step,
                            within,
                        )
                    })
                    .flatten();
                if retry.is_some() {
                    retry_advance = retry;
                    break;
                }
            }
            has_opened |= matches!(item, Item::Edge(index) if edges.get(*index as usize).is_some_and(|edge| edge.start));
            match item {
                Item::Edge(edge_index)
                    if edges
                        .get(*edge_index as usize)
                        .is_some_and(|edge| edge.start)
                        && prev_break_after =>
                {
                    open_edge.get_or_insert((index, used, plan_height));
                }
                Item::Edge(_) => {}
                _ if bidi_marker => {}
                _ => open_edge = None,
            }
            if is_edge && tail > 0.0 {
                tail_spaces.edge_since = true;
            }
            used += width;
            plan_height = plan_height.max(item_line_height(item, parts_pool, atomics, 0.0, quirks));
            shown |= flag & ITEM_VISIBLE != 0;
            if !is_edge && !bidi_marker {
                let is_empty =
                    matches!(item, Item::Oof(..) | Item::OofBlock(..)) || item.is_break_chance();
                if !is_empty && !item.keeps_trailing(width) {
                    tail_spaces.add(item, width, used, tail > 0.0);
                    tail = item.tail_after(width, tail);
                }
                if !is_empty {
                    last_space_starts = item.starts_space() && item.trailing_space() > 0.0;
                    let stays = (item.trailing_space() - item.trailing()).max(0.0);
                    last_space_nonhang = Some(stays).filter(|_| last_space_starts).unwrap_or(0.0);
                }
                // After the last space only end edges may follow, and none of them starts a line.
                let closes = tail > 0.0 && index + 1 < items_len && index + 1 >= closing_start;
                if !is_empty && !(item.trailing() > 0.0 && item.trailing() >= width) {
                    (content_break, has_opened) = (last_break, false);
                }
                // An out-of-flow box leaves the break before it where it is.
                if !matches!(item, Item::Oof(..) | Item::OofBlock(..)) {
                    // A soft hyphen without room for its hyphen is only used when nothing else is.
                    let lacks_room = last_break.is_some()
                        && item.is_conditional_hyphen()
                        && used + item.hyphen_width(first_indent + used, parts_pool)
                            > band_width - first_indent + FIT_SLACK;
                    prev_break_after =
                        item.break_after(wrap, atomics, edges) && !closes && !lacks_room;
                    prev_is_cut = item.is_cut();
                    let blank = item.trailing() > 0.0 && item.trailing() >= width;
                    after_box = matches!(item, Item::Atomic(_)) || (after_box && blank);
                }
                if prev_break_after && !item.mandatory() {
                    last_break = Some((index + 1, used, tail, plan_height, shown));
                    last_whole_break = last_break.filter(|_| !item.is_cut()).or(last_whole_break);
                }
            }
            index += 1;
            if item.mandatory() {
                forced = true;
                break;
            }
        }
        if let Some(delta) = retry_advance {
            index = start;
            block += delta.max(FIT_SLACK);
            continue;
        }
        if wrapped && !floats.is_empty() {
            if withdraw_floats(&items[index..reached.max(index)], floats, exclusions) {
                band = line_band(exclusions, at, step, exclusion_inline_origin, inline);
            }
            waiting = waiting
                .filter(|&(from, _)| from < index)
                .map(|(from, to)| (from, to.min(index)));
        }
        if index > start
            && items[index - 1].is_conditional_hyphen()
            && (index < items_len || wrapped)
        {
            used += items[index - 1].hyphen_width(first_indent + used, parts_pool);
        }
        used += clone_end.get(index).copied().unwrap_or(0.0);
        let visible = shown || forced;
        let base_rtl = items[start..index]
            .iter()
            .find_map(|item| item_bidi_offset(item, parts_pool, atomics))
            .map_or(style.direction == Direction::Rtl, |offset| {
                para_base_rtl(para_base, offset)
            });
        let mut plan = Plan {
            start,
            end: index,
            block,
            height: plan_height,
            ascent: 0.0,
            descent: 0.0,
            band,
            indent: first_indent,
            used,
            trailing: tail,
            tail_first_end: tail_spaces.first_end,
            start_pad: clone_start.get(start).copied().unwrap_or(0.0),
            visible,
            wrapped,
            truncated: false,
            hidden: false,
            tail_split: tail_spaces.split,
            base_rtl,
            bottom_gap: 0.0,
            own_extents: (0.0, 0.0),
        };
        let base = if count == 0 {
            first_base.unwrap_or(style_base)
        } else {
            style_base
        };
        let (ascent, descent) = line_metrics(
            items,
            parts_pool,
            atomics,
            edges,
            alignment,
            plan,
            style,
            base,
            plan_height,
            line_quirks,
        );
        plan.height = (ascent + descent).max(plan_height);
        plan.ascent = ascent;
        plan.descent = descent;
        plan.own_extents = (ascent, descent);
        let mut line_end = block + plan.height.max(FIT_SLACK);
        if track_ruby {
            alignment.place(ascent, descent);
            let space_before = if count == 0 {
                annotation_space
            } else if previous_gap < 0.0 {
                (previous_gap + block - previous_end).min(0.0)
            } else {
                previous_gap
            };
            let (over, under, gap) = ruby_line_extents(
                fonts,
                &items[plan.start..plan.end],
                parts_pool,
                atomics,
                alignment,
                style,
                (ascent, descent),
                space_before,
                true,
            );
            plan.ascent = over;
            plan.descent = under;
            plan.height = (over + under).max(plan_height);
            plan.bottom_gap = gap;
            // The next line starts here and makes room for the annotations with its own ascent.
            let below = if holds_annotations {
                0.0
            } else {
                (-gap).max(0.0)
            };
            line_end = block + (over + under - below).max(plan_height).max(FIT_SLACK);
            if visible {
                previous_gap = if holds_annotations { gap.max(0.0) } else { gap };
                previous_end = line_end;
                held_below = if holds_annotations {
                    (-gap).max(0.0)
                } else {
                    0.0
                };
            }
        }
        if visible && count == 0 && trim_start {
            let trim = crate::fc::text_box::line_trim(
                fonts,
                strut_style,
                plan.ascent,
                plan.descent,
                true,
                true,
            );
            plan.block -= trim;
            line_end -= trim;
            if track_ruby && visible {
                previous_end -= trim;
            }
            // Floats at the start of the line come before the first item of its plan.
            raise_floats(&items[..plan.end], floats, trim);
        }
        plans.push(plan);
        if visible {
            count += 1;
            block = line_end;
        }
        if forced && index > 0 {
            if let Some((from, to)) = waiting.take() {
                place_floats(&items[from..to], floats, frame, exclusions, block);
            }
            block = clear_after_forced_break(
                items,
                index - 1,
                exclusions,
                block,
                block_origin,
                style.direction,
            );
        }
    }
    if let Some((from, to)) = waiting {
        place_floats(&items[from..to], floats, frame, exclusions, block);
    }
    if block > previous_end {
        block
    } else {
        block - held_below
    }
}
/// Where the content of a block ends. The annotations after the last line may reach into the
/// padding there.
pub(super) fn lines_end(plans: &[Plan], padding: f32) -> f32 {
    let mut shown = plans
        .iter()
        .rev()
        .filter(|plan| plan.visible && !plan.hidden);
    let Some(last) = shown.next() else { return 0.0 };
    let in_padding = (-last.bottom_gap).clamp(0.0, padding.max(0.0));
    shown
        .map(|plan| plan.block + plan.height)
        .fold(last.block + last.height - in_padding, f32::max)
}
/// Place the floats among `items` in order. One that is already in place stays there.
fn place_floats(
    items: &[Item],
    floats: &mut [LineFloat],
    frame: FloatFrame,
    exclusions: &mut ExclusionSpace,
    block: f32,
) {
    for item in items {
        let Item::Float(index) = item else { continue };
        let Some(float) = floats
            .get_mut(*index as usize)
            .filter(|float| !float.is_placed())
        else {
            continue;
        };
        float.place(frame, exclusions, block);
    }
}
/// Draw the floats among `items` higher, with their line.
fn raise_floats(items: &[Item], floats: &mut [LineFloat], amount: f32) {
    for item in items {
        let Item::Float(index) = item else { continue };
        if let Some(float) = floats.get_mut(*index as usize) {
            float.raise(amount);
        }
    }
}
/// Take the floats among `items` off a line that broke before them, last one first. Returns
/// whether any was on it.
fn withdraw_floats(
    items: &[Item],
    floats: &mut [LineFloat],
    exclusions: &mut ExclusionSpace,
) -> bool {
    let mut withdrawn = false;
    for item in items.iter().rev() {
        let Item::Float(index) = item else { continue };
        let Some(float) = floats
            .get_mut(*index as usize)
            .filter(|float| float.is_placed())
        else {
            continue;
        };
        float.withdraw(exclusions);
        withdrawn = true;
    }
    withdrawn
}
/// Move the laid out floats to the positions that breaking the lines gave them.
pub(super) fn place_line_floats(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    style: &BoxStyle,
    edges: Edges,
    container: PhysicalSize,
    scroll: &mut PhysicalSize,
) {
    for index in 0..s.floats.len() {
        let atom = s.float_atoms[index];
        let (Some(origin), Some(id)) = (s.floats[index].border_origin(), atom.fragment) else {
            continue;
        };
        let inline = edges.logical.inline_start + origin.inline;
        let block = edges.logical.block_start + origin.block;
        let mut rect = logical_rect(
            inline,
            block,
            atom.inline,
            atom.block,
            container,
            style.writing_mode,
            style.direction,
        );
        let (dx, dy) = if style.writing_mode.is_vertical() {
            (atom.offset_y, atom.offset_x)
        } else {
            (atom.offset_x, atom.offset_y)
        };
        rect.x += dx;
        rect.y += dy;
        if let Some(fragment) = ctx.fragments.get_mut(id) {
            fragment.border_rect.x = rect.x;
            fragment.border_rect.y = rect.y;
        }
        s.children.push(id);
        *scroll = PhysicalSize {
            width: scroll.width.max(rect.x + rect.width),
            height: scroll.height.max(rect.y + rect.height),
        };
    }
}
fn clear_after_forced_break(
    items: &[Item],
    index: usize,
    exclusions: &ExclusionSpace,
    block: f32,
    block_origin: f32,
    direction: Direction,
) -> f32 {
    let Some(Item::Text(atom)) = items.get(index) else {
        return block;
    };
    let (clear_start, clear_end) = clear_flags(atom.clear, direction);
    if !clear_start && !clear_end {
        return block;
    }
    let cleared =
        exclusions.clearance_offset(clear_start, clear_end, block_origin + block) - block_origin;
    if cleared > block {
        cleared
    } else {
        block
    }
}
/// Hide the lines after `limit`, and report whether there were any.
pub(super) fn clamp(plans: &mut Vec<Plan>, limit: Option<std::num::NonZeroU32>) -> bool {
    let Some(limit) = limit else { return false };
    let limit = usize::try_from(limit.get()).unwrap_or(usize::MAX);
    if plans.iter().filter(|p| p.visible).count() <= limit {
        return false;
    }
    let end = plans
        .iter()
        .enumerate()
        .filter(|(_, p)| p.visible)
        .nth(limit - 1)
        .map_or(plans.len(), |(i, _)| i + 1);
    // The lines after the limit still lay out, so inner boxes keep their full box; only the
    // height and the scroll of the box stop at the clamped line.
    for plan in &mut plans[end..] {
        plan.hidden = true;
    }
    if let Some(last) = plans.iter_mut().rev().find(|p| p.visible && !p.hidden) {
        last.truncated = true;
    }
    true
}
/// Move the lines of a list item down until the line of its outside marker fits above the first
/// baseline. Returns the block size that the marker gives to an item without a line.
pub(super) fn make_room_for_marker(
    ctx: &LayoutCtx<'_>,
    item: BoxId,
    s: &mut InlineScratch,
    style: &BoxStyle,
) -> f32 {
    let Some(marker) = ctx.line_marker(item) else {
        return 0.0;
    };
    let Some(first) = s
        .plans
        .iter()
        .find(|plan| plan.visible && !plan.hidden)
        .copied()
    else {
        return ctx.marker_line_size(marker);
    };
    if ctx.shares_strut(marker, item) {
        return 0.0;
    }
    let (ascent, descent) = (first.ascent, first.descent);
    let ascent = if style.writing_mode.is_vertical() {
        (ascent + descent).max(first.height) * 0.5
    } else {
        ascent
    };
    let push = (ctx.marker_strut(marker).ascent - ascent).max(0.0);
    for plan in &mut s.plans {
        plan.block += push;
    }
    0.0
}
