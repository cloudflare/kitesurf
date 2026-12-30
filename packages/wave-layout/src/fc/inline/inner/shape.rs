// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shaping of inline text pieces and atomics.

use crate::box_tree::{BoxKind, BoxTree, StyleId};
use crate::BoxId;
use crate::context::ConstraintSpace;
use crate::fc::block::{ratio_block_from_inline, ratio_border_box, ratio_inline_from_block};
use crate::fc::LayoutCtx;
use crate::geometry::{Direction, LogicalSize, PhysicalEdges, PhysicalSize, WritingMode};
use crate::style_extract::{
    BoxStyle, ClearSide, FontVariantCapsMode, LengthPctAuto, ListStyleType, OverflowMode,
    OverflowWrap, VerticalAlign,
};
use std::cell::Cell;
use super::{
    Atomic, bidi_part, content, find_language, is_bidi_control_char, Item, JoinFace, Joins,
    JoinSpan, lang_is_ja_zh_text, mandatory_char, Part, push_text_split, Raw, RawText, RubyMark,
    ShapeInput, style_by_id, Tab, TextAtom,
};
use super::bidi::{clip_bidi_runs, push_bidi_marker_parts, resolve_paragraph_bidi};
use super::collect::relative_inline_offset;
use super::fonts::{
    choose_font, parent_metrics, resolve_style_font, rounded_metrics, style_font_box, style_metrics,
};
use super::geometry::{axis_spec, margins, padding, phys_extent, phys};
use super::measure::Clusters;
use super::root_sizing::transfer_ratio_bounds;
use super::ruby::{boundary_break_after, marker_ends_with_break};
use super::scratch::InlineScratch;
use super::spacing_trim;
use super::super::baseline::{BaselineShift, BoxExtents, ParentMetrics};
use super::word_pieces;
use super::word_pieces::WordPieces;
use wave_text::bidi_segment::{
    BidiRun, BreakOpportunity, edge_grapheme, grapheme_boundaries,
    line_break_opportunities_configured, LineBreakConfig, WhiteSpaceMode,
};
use wave_text::font_choice::FontChoices;
use wave_text::fonts::FontId;
use wave_text::shape::{
    ShapeContext, ShapeFeatures, ShapedBuffer, ShapedGlyph, ShapedRun, ShapeRunOptions,
    ShapeRunParams,
};
#[cfg(test)]
std::thread_local! { static SHAPE_CALLS: Cell<u32> = const { Cell::new(0) }; }
#[cfg(test)]
pub(crate) fn shape_calls() -> u32 {
    SHAPE_CALLS.with(Cell::get)
}
#[cfg(test)]
pub(crate) fn reset_shape_calls() {
    SHAPE_CALLS.with(|count| count.set(0));
}

#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub(super) fn shape_items(
    ctx: &mut LayoutCtx<'_>,
    s: &mut InlineScratch,
    advance_only: bool,
    available: Option<f32>,
    root_plaintext: bool,
    base_rtl: bool,
) {
    let boxes = ctx.boxes;
    let doc = ctx.doc;
    let fonts = &ctx.text.fonts;
    resolve_paragraph_bidi(s, root_plaintext, base_rtl);
    // One run per byte at most, so the paragraph's text bounds the glyph buffer: reserve it
    // once instead of growing and copying it run by run.
    s.shaped.glyphs.reserve(s.collapsed_buf.len());
    let choices = &mut ctx.text.font_choices;
    choices.sync(fonts);
    let shaper = &mut ctx.text.shaper;
    let lang = markup5ever::LocalName::from("lang");
    let (mut carried, mut next_language) = (None, None);
    let mut open_inset = 0.0f32;
    let mut markers = false;
    s.open_edges.clear();
    let raw_len = s.raw.len();
    s.next_break_text.clear();
    s.next_break_text.resize(raw_len, u32::MAX);
    s.prev_break_text.clear();
    s.prev_break_text.resize(raw_len, u32::MAX);
    let (mut prev, mut gap_start) = (u32::MAX, 0usize);
    for index in 0..raw_len {
        s.prev_break_text[index] = prev;
        if takes_part_in_breaking(&s.raw[index]) {
            let at = u32::try_from(index).unwrap_or(u32::MAX);
            s.next_break_text[gap_start..index].fill(at);
            gap_start = index;
            prev = at;
        }
    }
    let mut metrics_memo: FontMetricsMemo = None;
    for ri in 0..s.raw.len() {
        let Some(raw) = s.raw.get(ri).copied() else {
            continue;
        };
        match raw {
            Raw::Text(text) => {
                markers |= text.symbol_marker;
                let style_index = text.style_id.0 as usize;
                let fallback = if style_index >= boxes.style_count() {
                    s.dom_styles.get(style_index - boxes.style_count()).cloned()
                } else {
                    None
                };
                let style = fallback
                    .as_ref()
                    .unwrap_or_else(|| boxes.style_by_id(text.style_id));
                let language = next_language.take().unwrap_or_else(|| {
                    find_language(doc, text.node_id, &lang, &mut s.language_cache)
                });
                let ja_zh_locale = lang_is_ja_zh_text(language);
                let cfg = LineBreakConfig {
                    word_break: style.word_break,
                    overflow_wrap: style.overflow_wrap,
                    line_break: style.line_break,
                    white_space: style.white_space,
                    ja_zh_locale,
                };
                let boundary_break = if text.symbol_marker {
                    marker_ends_with_break(boxes, s, ri)
                } else {
                    boundary_break_after(s, ri, cfg)
                };
                let next = if boundary_break {
                    None
                } else {
                    joinable_text(boxes, s, ri, || {
                        item_kerns_across_space(shaper, fonts, choices, style, s, text, language)
                    })
                };
                let next = next.map(|next| {
                    let language = find_language(doc, next.node_id, &lang, &mut s.language_cache);
                    (next, language)
                });
                next_language = next.map(|(_, language)| language);
                let room = available.map(|a| (a - open_inset).max(0.0));
                carried = shape_text(
                    text,
                    style,
                    boxes,
                    fonts,
                    choices,
                    shaper,
                    s,
                    advance_only,
                    room,
                    open_inset,
                    ja_zh_locale,
                    language,
                    boundary_break,
                    carried,
                    next,
                    &mut metrics_memo,
                );
            }
            Raw::Bidi {
                start,
                len,
                style_id,
            } => {
                let is_vertical = style_by_id(boxes, &s.dom_styles, style_id)
                    .writing_mode
                    .is_vertical();
                let part_start = push_bidi_marker_parts(s, start, len, is_vertical);
                let part_end = u32::try_from(s.parts_pool.len()).unwrap_or(u32::MAX);
                push_text_split(
                    &mut s.items,
                    &mut s.item_advances,
                    &mut s.item_flags,
                    &s.parts_pool,
                    TextAtom {
                        part_start: 0,
                        part_len: 0,
                        trailing_width: 0.0,
                        trailing_space: 0.0,
                        kept_space: 0.0,
                        starts_space: false,
                        visible: false,
                        break_after: false,
                        is_cut: false,
                        mandatory: false,
                        forced_break: false,
                        conditional_hyphen: false,
                        clear: ClearSide::None,
                        break_metrics: (0.0, 0.0),
                        newline: None,
                    },
                    part_start,
                    part_end,
                );
            }
            Raw::Edge(edge, start) => {
                if !edge.is_ruby {
                    if start {
                        let total = edge.width + edge.other_width;
                        s.open_edges.push(total);
                        open_inset += total;
                    } else if let Some(total) = s.open_edges.pop() {
                        open_inset -= total;
                    }
                }
                let index = s.push_edge(edge);
                s.push_item(Item::Edge(index));
                if let Some(owner) = edge
                    .node_id
                    .filter(|_| start)
                    .and_then(|node| s.relative_owners.get_mut(&node))
                {
                    (owner.offset_y, owner.base) = (edge.offset_y, edge.base);
                }
            }
            Raw::Atomic(id, owner, base, bidi_offset, shift) => {
                s.push_item(Item::Pending(id, owner, base, bidi_offset, shift))
            }
            Raw::Ruby(id, owner, base, mark) => {
                s.push_item(Item::Pending(id, owner, base, mark.start, (0.0, 0.0)))
            }
            Raw::Float(id, offset_x, offset_y) => {
                s.push_item(Item::PendingFloat(id, offset_x, offset_y))
            }
            Raw::Oof(id, fixed, owner, offset) => s.push_item(Item::Oof(id, fixed, owner, offset)),
            Raw::OofBlock(id, fixed, owner, offset) => {
                s.push_item(Item::OofBlock(id, fixed, owner, offset))
            }
            Raw::BreakChance => s.push_item(Item::Text(TextAtom {
                part_start: u32::try_from(s.parts_pool.len()).unwrap_or(u32::MAX),
                part_len: 0,
                trailing_width: 0.0,
                trailing_space: 0.0,
                kept_space: 0.0,
                starts_space: false,
                visible: true,
                break_after: true,
                is_cut: false,
                mandatory: false,
                forced_break: false,
                conditional_hyphen: false,
                clear: ClearSide::None,
                break_metrics: (0.0, 0.0),
                newline: None,
            })),
            Raw::Break(style_id, _) | Raw::FirstLineBreak(style_id) => {
                let forced_break = matches!(raw, Raw::FirstLineBreak(_));
                let node = if let Raw::Break(_, node) = raw {
                    node
                } else {
                    None
                };
                let part_start = u32::try_from(s.parts_pool.len()).unwrap_or(u32::MAX);
                let (ba, bd, clear) = {
                    let st = style_by_id(boxes, &s.dom_styles, style_id);
                    let (a, d, _) = style_metrics(fonts, st);
                    (a, d, st.clear)
                };
                s.push_item(Item::Text(TextAtom {
                    part_start,
                    part_len: 0,
                    trailing_width: 0.0,
                    trailing_space: 0.0,
                    kept_space: 0.0,
                    starts_space: false,
                    visible: false,
                    break_after: false,
                    is_cut: false,
                    mandatory: true,
                    forced_break,
                    conditional_hyphen: false,
                    clear,
                    break_metrics: (ba, bd),
                    newline: node.map(|node| (node, 0)),
                }));
            }
        }
    }
    let trimmed = spacing_trim::apply(s);
    if trimmed || markers {
        s.sync_item_soa();
    }
    s.refresh_pass_flags(base_rtl);
    if s.has_clone {
        s.refresh_clone_widths();
    }
}
fn ruby_raw_text(mark: RubyMark) -> RawText {
    RawText {
        node_id: None,
        start: mark.start,
        len: mark.len,
        style_id: StyleId(0),
        is_ascii: false,
        offset_x: 0.0,
        offset_y: 0.0,
        span_owner: None,
        base: BaselineShift::default(),
        first_line: None,
        symbol_marker: false,
    }
}
/// Edges, bidi controls and out-of-flow boxes neither allow nor prevent a break around them.
pub(super) fn takes_part_in_breaking(item: &Raw) -> bool {
    !matches!(
        item,
        Raw::Edge(..) | Raw::Bidi { .. } | Raw::Float(..) | Raw::Oof(..) | Raw::OofBlock(..)
    )
}
pub(super) fn breaking_text(item: Option<&Raw>) -> Option<RawText> {
    match *item? {
        Raw::Text(text) => Some(text),
        Raw::Ruby(_, _, _, mark) => Some(ruby_raw_text(mark)),
        _ => None,
    }
}
/// The next text item if this one may shape across to it: CSS Text allows that over box edges
/// with no margin, border or padding. White space on either side rules it out before any scan.
fn joinable_text(
    boxes: &BoxTree,
    s: &InlineScratch,
    ri: usize,
    space_kerning: impl FnOnce() -> bool,
) -> Option<RawText> {
    let Raw::Text(own) = s.raw[ri] else {
        return None;
    };
    let end = own.start as usize + own.len as usize;
    let (left, right) = (s.collapsed_buf.get(..end)?, s.collapsed_buf.get(end..)?);
    let (Some(l), Some(r)) = (left.chars().next_back(), right.chars().next()) else {
        return None;
    };
    let beside_space = (l == ' ' && joins_across(r)) || (r == ' ' && joins_across(l));
    if !beside_space && !(joins_across(l) && joins_across(r)) {
        return None;
    }
    let opaque = |item: &&Raw| match item {
        Raw::Edge(edge, _) => edge.width != 0.0 || edge.margin != 0.0,
        Raw::Float(..) => false,
        _ => true,
    };
    let Raw::Text(next) = *s.raw[ri + 1..].iter().find(opaque)? else {
        return None;
    };
    let style = |text: RawText| style_by_id(boxes, &s.dom_styles, text.style_id);
    let alike = next.start as usize == end && shapes_alike(style(own), style(next));
    (alike && (!beside_space || space_kerning())).then_some(next)
}
/// Whether the font of a text item kerns across a space, asked only where a space meets a join.
fn item_kerns_across_space(
    shaper: &mut wave_text::shape::Shaper,
    fonts: &wave_text::fonts::FontRegistry,
    choices: &mut FontChoices,
    style: &BoxStyle,
    s: &InlineScratch,
    text: RawText,
    language: Option<&str>,
) -> bool {
    let start = text.start as usize;
    let source = s
        .collapsed_buf
        .get(start..start + text.len as usize)
        .unwrap_or("");
    let Some(ch) = source.chars().next() else {
        return false;
    };
    let mut buf = [0u8; 4];
    let base: &str = ch.encode_utf8(&mut buf);
    let Some((font, weight)) = choose_font(
        choices,
        fonts,
        style.font_choice_key(),
        style,
        base,
        language,
    ) else {
        return false;
    };
    let (bytes, face) = fonts.font_data(font).unwrap_or((&[], 0));
    let params = ShapeRunParams {
        font_id: FontId::index(font),
        font_generation: fonts.generation(),
        font_bytes: bytes,
        font_blob: fonts.font_blob(font).map(|(blob, _)| blob),
        face_index: face,
        font_size_px: style.font_size,
        text: source,
        source_offset: 0,
        is_rtl: false,
        is_vertical: style.writing_mode.is_vertical(),
        letter_spacing: style.letter_spacing(),
        word_spacing: style.word_spacing(),
        options: shape_options(style, weight),
    };
    shaper.kerns_across_space(params, &shape_features_for(style))
}
fn shapes_alike(a: &BoxStyle, b: &BoxStyle) -> bool {
    !has_case_transform(a)
        && !has_case_transform(b)
        && a.font_size.to_bits() == b.font_size.to_bits()
        && a.font_style == b.font_style
        && a.letter_spacing().to_bits() == b.letter_spacing().to_bits()
        && a.word_spacing().to_bits() == b.word_spacing().to_bits()
        && (a.font_kerning(), a.font_ligatures(), a.writing_mode)
            == (b.font_kerning(), b.font_ligatures(), b.writing_mode)
        && a.font_variant_caps() == b.font_variant_caps()
        && a.font_feature_settings() == b.font_feature_settings()
}
fn joins_across(ch: char) -> bool {
    !ch.is_whitespace() && !is_bidi_control_char(ch) && ch != '\u{00AD}'
}
fn piece_context<'a>(
    input: &mut ShapeInput<'a, '_>,
    joins: &'a Joins<'a>,
    params: ShapeRunParams<'_>,
    font: Option<FontId>,
) -> ShapeContext<'a> {
    let start = params.source_offset as usize;
    let face = (font, params.options.weight.to_bits(), input.level);
    let before = joins
        .before
        .filter(|join| start == 0 && join.face == face)
        .and_then(|join| joins.flow.get(join.start..join.start + join.len));
    let at_end = start + params.text.len() == input.source.len();
    let after = if at_end {
        next_context(input, joins, params, face)
    } else {
        None
    };
    ShapeContext {
        before: before.unwrap_or(""),
        after: after.unwrap_or(""),
    }
}
/// The next item's first grapheme, if it interacts with the last one here. The cached verdict
/// comes first, so a pair that does not interact needs no font resolution or bidi search.
fn next_context<'a>(
    input: &mut ShapeInput<'a, '_>,
    joins: &'a Joins<'a>,
    params: ShapeRunParams<'_>,
    face: JoinFace,
) -> Option<&'a str> {
    let (next, style, language) = joins.next?;
    let own = edge_grapheme(input.source, false);
    let next_start = next.start as usize;
    let other = edge_grapheme(
        joins.flow.get(next_start..next_start + next.len as usize)?,
        true,
    );
    if !own.chars().next_back().is_some_and(joins_across)
        || !other.chars().next().is_some_and(joins_across)
    {
        return None;
    }
    if !input.shaper.graphemes_interact(params, own, other) {
        return None;
    }
    let resolved = choose_font(
        input.font_choices,
        input.fonts,
        style.font_choice_key(),
        style,
        other,
        language,
    );
    let (font, weight) = resolved.map_or((None, style.font_weight), |(font, weight)| {
        (Some(font), weight)
    });
    let run = joins.levels.partition_point(|run| run.end <= next.start);
    let level = joins.levels.get(run).map_or(0, |run| run.level);
    if (font, weight.to_bits(), level) != face {
        return None;
    }
    let start = input.text_base as usize + input.source.len() - own.len();
    joins.carry.set(Some(JoinSpan {
        start,
        len: own.len(),
        face,
    }));
    Some(other)
}
/// Advance of an inside disclosure triangle, which only the font size sets.
const DISCLOSURE_ADVANCE: f32 = 1.06;

/// Advance of an inside `disc`, `circle` or `square` marker, which no font's glyphs set: the
/// glyph sits at the start of a box sized from the font ascent and the font size.
pub(super) fn symbol_marker_advance(ascent: f32, font_size: f32) -> f32 {
    let ascent = ascent.round() as i64;
    let symbol = (ascent.saturating_mul(2) / 3 + 1) / 2 + 2;
    (symbol - 1) as f32 + font_size
}

/// Give a symbol marker text run that advance. The whitespace after the glyph, which is the last
/// glyph of a left-to-right run and the first of a right-to-left one, takes up the difference.
fn apply_symbol_marker_advance(parts: &mut [Part], glyphs: &mut [ShapedGlyph], advance: f32) {
    let total: f32 = parts.iter().map(|part| part.run.advance).sum();
    let delta = advance - total;
    let Some(part) = parts.last_mut() else { return };
    part.run.advance += delta;
    let start = part.run.glyph_start as usize;
    let end = start.saturating_add(part.run.glyph_len as usize);
    let Some(span) = glyphs.get_mut(start..end) else {
        return;
    };
    let index = if part.run.is_rtl {
        0
    } else {
        span.len().saturating_sub(1)
    };
    if let Some(glyph) = span.get_mut(index) {
        if part.run.is_vertical {
            glyph.y_advance += delta;
        } else {
            glyph.x_advance += delta;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn shape_text(
    text: RawText,
    style: &BoxStyle,
    boxes: &BoxTree,
    fonts: &wave_text::fonts::FontRegistry,
    choices: &mut FontChoices,
    shaper: &mut wave_text::shape::Shaper,
    s: &mut InlineScratch,
    advance_only: bool,
    available: Option<f32>,
    open_inset: f32,
    ja_zh_locale: bool,
    language: Option<&str>,
    boundary_break: bool,
    before: Option<JoinSpan>,
    next: Option<(RawText, Option<&str>)>,
    metrics_memo: &mut FontMetricsMemo,
) -> Option<JoinSpan> {
    #[cfg(test)]
    SHAPE_CALLS.with(|count| count.set(count.get() + 1));
    let source_start = text.start as usize;
    let source_end = source_start + text.len as usize;
    let font_generation = fonts.generation();
    let font_key = style.font_choice_key();
    let is_vertical = style.writing_mode.is_vertical();
    let continues_word = s
        .text_piece(text.node_id, text.start)
        .is_some_and(|piece| piece.continues_word);
    let source_offset = s.source_offset(text.start);
    let features = shape_features_for(style);
    let mut font_data_memo: FontDataMemo<'_> = None;
    let InlineScratch {
        collapsed_buf,
        bidi,
        para_bidi,
        breaks,
        parts_pool,
        shaped,
        items,
        item_advances,
        item_flags,
        dom_styles,
        size_use,
        breakable,
        ..
    } = s;
    let source = collapsed_buf.get(source_start..source_end).unwrap_or("");
    clip_bidi_runs(para_bidi.as_slice(), source_start, source_end, bidi);
    let joins = if before.is_some() || next.is_some() {
        let next = next.map(|(item, language)| {
            (
                item,
                style_by_id(boxes, dom_styles.as_slice(), item.style_id),
                language,
            )
        });
        Some(Joins {
            flow: collapsed_buf.as_str(),
            levels: para_bidi.as_slice(),
            before,
            next,
            carry: Cell::new(None),
        })
    } else {
        None
    };
    let cfg = LineBreakConfig {
        word_break: style.word_break,
        overflow_wrap: style.overflow_wrap,
        line_break: style.line_break,
        white_space: style.white_space,
        ja_zh_locale,
    };
    line_break_opportunities_configured(source, text.is_ascii, cfg, breaks);
    if style.hyphens_none() && !text.is_ascii {
        breaks.retain(|found| !found.soft_hyphen);
    }
    let final_mandatory = source.as_bytes().last().is_some_and(|&b| b == b'\n')
        || (!text.is_ascii && source.chars().next_back().is_some_and(mandatory_char));
    breaks.push(BreakOpportunity::new(
        u32::try_from(source.len()).unwrap_or(u32::MAX),
        final_mandatory,
    ));
    let last_break_index = breaks.len() - 1;
    let mut start = 0usize;
    let mut bidi_idx = 0usize;
    let single_level = match bidi.as_slice() {
        [only] => Some(only.level),
        _ => None,
    };
    let base_level = if style.direction == Direction::Rtl {
        1u8
    } else {
        0u8
    };
    for (br_idx, br) in breaks.iter().copied().enumerate() {
        let is_sentinel = br_idx == last_break_index;
        let text_break_after = if is_sentinel {
            (style.white_space.allows_wrap() || text.symbol_marker)
                && !br.mandatory
                && boundary_break
        } else {
            style.white_space.allows_wrap() && !br.mandatory && !br.soft_hyphen
        };
        let end = usize::try_from(br.byte_offset).unwrap_or(source.len());
        if end < start {
            continue;
        }
        let Some(head) = source.get(..end) else {
            continue;
        };
        let mut visible_end = end;
        if br.mandatory {
            visible_end = head
                .char_indices()
                .next_back()
                .map_or(end, |(offset, _)| offset);
        }
        let soft_hyphen = br.soft_hyphen
            && visible_end >= 2
            && head.as_bytes().get(visible_end - 2..visible_end) == Some(&b"\xC2\xAD"[..]);
        if soft_hyphen {
            visible_end -= 2;
        }
        let trim = if style.white_space.collapses_spaces()
            || (style.white_space.allows_wrap()
                && (style.white_space != WhiteSpaceMode::BreakSpaces || !advance_only))
        {
            trim_end_ws_len(head.get(..visible_end).unwrap_or(head))
        } else {
            visible_end
        };
        let is_kept = style.white_space == WhiteSpaceMode::PreWrap;
        // Kept spaces before a newline are part of the line, unless its word was cut.
        let mut hangs = !(is_kept && br.mandatory);
        let mut part_start = u32::try_from(parts_pool.len()).unwrap_or(u32::MAX);
        let shaped_runs_mark = shaped.runs.len();
        let mut trailing = 0.0;
        macro_rules! make_input {
            ($level:expr) => {
                ShapeInput {
                    source,
                    node_id: text.node_id,
                    style,
                    features: &features,
                    font_key,
                    level: $level,
                    trim,
                    fonts,
                    font_choices: &mut *choices,
                    font_generation,
                    is_vertical,
                    metrics_memo: &mut *metrics_memo,
                    font_data_memo: &mut font_data_memo,
                    shaper: &mut *shaper,
                    out: &mut *shaped,
                    parts_pool: &mut *parts_pool,
                    trailing: &mut trailing,
                    advance_only,
                    text_base: text.start,
                    offset_x: text.offset_x,
                    offset_y: text.offset_y,
                    span_owner: text.span_owner,
                    language,
                    base: text.base,
                    joins: joins.as_ref(),
                    continues_word,
                    first_line: text.first_line,
                }
            };
        }
        if let Some(level) = single_level {
            if start < visible_end {
                let mut input = make_input!(level);
                shape_range_with_bidi(&mut input, start, visible_end);
            }
        } else {
            while let Some(run) = bidi.get(bidi_idx) {
                if usize::try_from(run.end).unwrap_or(source.len()) > start {
                    break;
                }
                bidi_idx += 1;
            }
            let mut cur = bidi_idx;
            while let Some(&run) = bidi.get(cur) {
                let run_start = usize::try_from(run.start).unwrap_or(0);
                if run_start >= visible_end {
                    break;
                }
                let a = run_start.max(start);
                let b = usize::try_from(run.end)
                    .unwrap_or(source.len())
                    .min(visible_end);
                if a < b {
                    let mut input = make_input!(run.level);
                    shape_range_with_bidi(&mut input, a, b);
                }
                cur += 1;
            }
        }
        let mut segment = head.get(start..visible_end).unwrap_or("");
        let segment_chars = if style.overflow_wrap == OverflowWrap::Normal {
            0
        } else {
            segment.chars().count()
        };
        let produced = parts_pool.get(part_start as usize..).unwrap_or(&[]);
        let total_advance: f32 = produced.iter().map(|part| part.run.advance).sum();
        // A collapsible space at the end of a line takes no advance, so the word before it is
        // measured without that space.
        let word_end = trim.max(start);
        let word_advance = (total_advance - trailing).max(0.0);
        let split_overflow = match style.overflow_wrap {
            OverflowWrap::Anywhere => available.map_or(advance_only, |avail| word_advance > avail),
            OverflowWrap::BreakWord => available.is_some_and(|avail| word_advance > avail),
            OverflowWrap::Normal => false,
        };
        if style.overflow_wrap != OverflowWrap::Normal && segment_chars > 1 {
            size_use.widest_word = size_use.widest_word.max(word_advance + open_inset);
            size_use.split |= split_overflow;
            if style.overflow_wrap == OverflowWrap::Anywhere
                && !split_overflow
                && style.white_space.allows_wrap()
            {
                let clusters = Clusters::of(produced, &shaped.glyphs);
                breakable.push((u32::try_from(items.len()).unwrap_or(u32::MAX), clusters));
            }
        }
        if split_overflow && segment_chars > 1 && !segment.chars().all(char::is_whitespace) {
            let mut pieces = WordPieces::new(if advance_only {
                Vec::new()
            } else {
                produced.to_vec()
            });
            parts_pool.truncate(part_start as usize);
            shaped.runs.truncate(shaped_runs_mark);
            let mut run_idx = 0usize;
            let boundaries = grapheme_boundaries(head.get(start..word_end).unwrap_or(""));
            let last_piece = boundaries.len().saturating_sub(2);
            for (piece_index, window) in boundaries.windows(2).enumerate() {
                let char_start = start + window[0] as usize;
                let char_end = start + window[1] as usize;
                let attach_trailing = piece_index == last_piece && !br.mandatory;
                let slice_end = if attach_trailing {
                    visible_end
                } else {
                    char_end
                };
                let level = if let Some(level) = single_level {
                    level
                } else {
                    run_level_at(bidi, &mut run_idx, char_start, source.len(), base_level)
                };
                let piece_start = u32::try_from(parts_pool.len()).unwrap_or(u32::MAX);
                let mut piece_trailing = 0.0f32;
                let piece_trim = if attach_trailing { trim } else { slice_end };
                if advance_only {
                    let mut input = make_input!(level);
                    input.trim = piece_trim;
                    input.trailing = &mut piece_trailing;
                    shape_range_with_bidi(&mut input, char_start, slice_end);
                } else {
                    let piece = word_pieces::Piece {
                        start: char_start,
                        word_end: char_end,
                        trim: piece_trim,
                        end: slice_end,
                    };
                    piece_trailing = pieces.push(piece, &shaped.glyphs, parts_pool);
                }
                let piece_end = u32::try_from(parts_pool.len()).unwrap_or(u32::MAX);
                let piece_text = head.get(char_start..char_end).unwrap_or("");
                let visible = content(piece_text, style.white_space);
                let breaks_after_word = !br.mandatory && (!is_sentinel || boundary_break);
                push_text_split(
                    items,
                    item_advances,
                    item_flags,
                    parts_pool.as_slice(),
                    TextAtom {
                        part_start: 0,
                        part_len: 0,
                        trailing_width: if attach_trailing
                            && hangs
                            && style.white_space != WhiteSpaceMode::BreakSpaces
                        {
                            piece_trailing
                        } else {
                            0.0
                        },
                        trailing_space: if attach_trailing { piece_trailing } else { 0.0 },
                        kept_space: if attach_trailing && is_kept {
                            piece_trailing
                        } else {
                            0.0
                        },
                        starts_space: piece_text.chars().next().is_some_and(is_collapsible_space),
                        visible,
                        break_after: style.white_space.allows_wrap()
                            && (char_end < word_end || breaks_after_word),
                        is_cut: char_end < word_end || !breaks_after_word,
                        mandatory: false,
                        forced_break: false,
                        conditional_hyphen: false,
                        clear: ClearSide::None,
                        break_metrics: (0.0, 0.0),
                        newline: None,
                    },
                    piece_start,
                    piece_end,
                );
            }
            if !br.mandatory {
                start = end;
                continue;
            }
            // The newline after the word still needs its own item. Without one the text behind it
            // would go on in the same line.
            hangs = true;
            start = word_end;
            segment = head.get(start..visible_end).unwrap_or("");
            part_start = u32::try_from(parts_pool.len()).unwrap_or(u32::MAX);
            trailing = 0.0;
            if word_end < visible_end {
                let level = single_level.unwrap_or_else(|| {
                    run_level_at(bidi, &mut run_idx, word_end, source.len(), base_level)
                });
                let mut input = make_input!(level);
                input.trim = word_end;
                shape_range_with_bidi(&mut input, word_end, visible_end);
            }
        }
        if text.symbol_marker {
            let is_disclosure = matches!(
                style.list_style_type(),
                ListStyleType::DisclosureOpen | ListStyleType::DisclosureClosed
            );
            let advance = if is_disclosure {
                style.font_size * DISCLOSURE_ADVANCE
            } else {
                symbol_marker_advance(style_font_box(fonts, style).0, style.font_size)
            };
            if let Some(marked) = parts_pool.get_mut(part_start as usize..) {
                apply_symbol_marker_advance(marked, &mut shaped.glyphs, advance);
            }
            // A symbol marker's line box comes from its own font, never the fallback that draws it.
            let (ascent, descent, line_height) = style_metrics(fonts, style);
            if let Some(marked) = parts_pool.get_mut(part_start as usize..) {
                for part in marked {
                    part.ascent = ascent;
                    part.descent = descent;
                    part.line_height = line_height;
                }
            }
        }
        if visible_end > start || br.mandatory {
            let visible = visible_end > start && content(segment, style.white_space);
            let break_metrics = if br.mandatory {
                let (a, d, _) = style_metrics(fonts, style);
                (a, d)
            } else {
                (0.0, 0.0)
            };
            let break_spaces = style.white_space == WhiteSpaceMode::BreakSpaces;
            let part_end = u32::try_from(parts_pool.len()).unwrap_or(u32::MAX);
            push_text_split(
                items,
                item_advances,
                item_flags,
                parts_pool.as_slice(),
                TextAtom {
                    part_start: 0,
                    part_len: 0,
                    trailing_width: if hangs && !break_spaces {
                        trailing
                    } else {
                        0.0
                    },
                    trailing_space: trailing,
                    kept_space: if is_kept { trailing } else { 0.0 },
                    starts_space: segment.chars().next().is_some_and(is_collapsible_space),
                    visible,
                    break_after: text_break_after,
                    is_cut: false,
                    mandatory: br.mandatory,
                    forced_break: false,
                    conditional_hyphen: false,
                    clear: ClearSide::None,
                    break_metrics,
                    newline: text.node_id.filter(|_| br.mandatory).map(|node| {
                        (
                            node,
                            source_offset
                                .saturating_add(u32::try_from(visible_end).unwrap_or(u32::MAX)),
                        )
                    }),
                },
                part_start,
                part_end,
            );
        }
        if soft_hyphen {
            let hyphen_part_start = u32::try_from(parts_pool.len()).unwrap_or(u32::MAX);
            let level = single_level.unwrap_or(base_level);
            if let Some((font, weight)) =
                choose_font(choices, fonts, font_key, style, "-", language)
            {
                let (bytes, face) = fonts.font_data(font).unwrap_or((&[], 0));
                let params = ShapeRunParams {
                    font_id: FontId::index(font),
                    font_generation,
                    font_bytes: bytes,
                    font_blob: fonts.font_blob(font).map(|(blob, _)| blob),
                    face_index: face,
                    font_size_px: style.font_size,
                    text: "-",
                    source_offset: u32::try_from(visible_end).unwrap_or(0),
                    is_rtl: level & 1 == 1,
                    is_vertical,
                    letter_spacing: style.letter_spacing(),
                    word_spacing: style.word_spacing(),
                    options: shape_options(style, weight),
                };
                let run = shaper.shape_hyphen_with_features(params, &features, shaped);
                let (ascent, descent, line_height) =
                    part_metrics_memo(fonts, Some(font), style, metrics_memo);
                parts_pool.push(Part {
                    run,
                    node_id: text.node_id,
                    level,
                    tab: None,
                    trailing_start: u16::MAX,
                    trailing_len: 0,
                    trailing_width: 0.0,
                    line_height,
                    ascent,
                    descent,
                    base: text.base,
                    offset_x: text.offset_x,
                    offset_y: text.offset_y,
                    soft_hyphen: true,
                    text_base: text.start,
                    span_owner: text.span_owner,
                    bidi_only: false,
                    hidden: style.visibility_hidden(),
                    first_line: text.first_line,
                    spacing_trim: false,
                    trim_leading: 0.0,
                    trim_trailing: 0.0,
                });
            }
            let hyphen_part_end = u32::try_from(parts_pool.len()).unwrap_or(u32::MAX);
            push_text_split(
                items,
                item_advances,
                item_flags,
                parts_pool.as_slice(),
                TextAtom {
                    part_start: 0,
                    part_len: 0,
                    trailing_width: 0.0,
                    trailing_space: 0.0,
                    kept_space: 0.0,
                    starts_space: false,
                    visible: false,
                    break_after: style.white_space.allows_wrap() && !br.mandatory,
                    is_cut: false,
                    mandatory: false,
                    forced_break: false,
                    conditional_hyphen: true,
                    clear: ClearSide::None,
                    break_metrics: (0.0, 0.0),
                    newline: None,
                },
                hyphen_part_start,
                hyphen_part_end,
            );
        }
        start = end;
    }
    joins.and_then(|joins| joins.carry.get())
}
#[inline]
fn run_level_at(
    bidi: &[BidiRun],
    run_idx: &mut usize,
    offset: usize,
    source_len: usize,
    base_level: u8,
) -> u8 {
    while let Some(run) = bidi.get(*run_idx) {
        if *run_idx + 1 >= bidi.len() || usize::try_from(run.end).unwrap_or(source_len) > offset {
            break;
        }
        *run_idx += 1;
    }
    bidi.get(*run_idx).map_or(base_level, |run| run.level)
}
pub(super) fn shape_options(style: &BoxStyle, weight: f32) -> ShapeRunOptions {
    ShapeRunOptions {
        weight,
        optical_size: true,
        kerning: style.font_kerning(),
        ligatures: style.font_ligatures(),
    }
}
pub(super) fn part_metrics(
    fonts: &wave_text::fonts::FontRegistry,
    font: Option<FontId>,
    style: &BoxStyle,
) -> (f32, f32, f32) {
    let BoxExtents {
        over,
        under,
        line_height,
    } = leading_extents(&rounded_metrics(fonts, font, style.font_size), style);
    (over, under, line_height)
}
/// The font, size and line height of the last metrics asked for in one `shape_items` call,
/// with the extents they give that style.
pub(super) type FontMetricsMemo = Option<(u32, u32, u32, f32, f32, f32)>;
/// The font the last piece of one `shape_text` call shaped with, as the font fields of its
/// shaping parameters.
pub(super) type FontDataMemo<'a> = Option<(Option<FontId>, ShapeRunParams<'a>)>;
/// `part_metrics` of a word, with the font metrics remembered for the rest of the call.
#[inline]
fn part_metrics_memo(
    fonts: &wave_text::fonts::FontRegistry,
    font: Option<FontId>,
    style: &BoxStyle,
    memo: &mut FontMetricsMemo,
) -> (f32, f32, f32) {
    let key = (
        font.map_or(u32::MAX, FontId::index),
        style.font_size.to_bits(),
        style.line_height.map_or(u32::MAX, f32::to_bits),
    );
    if let Some((id, size, height, over, under, line_height)) = *memo {
        if (id, size, height) == key {
            return (over, under, line_height);
        }
    }
    let metrics = rounded_metrics(fonts, font, style.font_size);
    let BoxExtents {
        over,
        under,
        line_height,
    } = leading_extents(&metrics, style);
    *memo = Some((key.0, key.1, key.2, over, under, line_height));
    (over, under, line_height)
}
pub(crate) fn leading_extents(
    metrics: &wave_text::fonts::FontMetrics,
    style: &BoxStyle,
) -> BoxExtents {
    let (ascent, descent) = (metrics.ascent, metrics.descent);
    let normal = (ascent + descent + metrics.line_gap.round()).max(0.0);
    let line_height = style.line_height.unwrap_or(normal);
    let lead = ((line_height - (ascent + descent)) * 0.5).floor();
    let over = ascent + lead;
    BoxExtents {
        over,
        under: line_height - over,
        line_height,
    }
}
/// The characters CSS collapses. NBSP and the other Unicode spaces are ordinary glyphs.
pub(super) fn is_collapsible_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{000C}')
}
#[inline]
fn trim_end_ws_len(s: &str) -> usize {
    s.trim_end_matches(is_collapsible_space).len()
}
fn shape_range_with_bidi(input: &mut ShapeInput<'_, '_>, start: usize, end: usize) {
    let has_control = input
        .source
        .get(start..end)
        .is_some_and(|slice| !slice.is_ascii() && slice.chars().any(is_bidi_control_char));
    if !has_control {
        shape_range(input, start, end);
        return;
    }
    let mut cursor = start;
    while cursor < end {
        let Some(ch) = input
            .source
            .get(cursor..end)
            .and_then(|rest| rest.chars().next())
        else {
            break;
        };
        if is_bidi_control_char(ch) {
            let seg_end = cursor + ch.len_utf8();
            let part = bidi_part(
                u32::try_from(cursor).unwrap_or(u32::MAX),
                u32::try_from(seg_end).unwrap_or(u32::MAX),
                input.level,
                input.is_vertical,
                input.text_base,
                input.offset_x,
                input.offset_y,
            );
            input.parts_pool.push(part);
            cursor = seg_end;
            continue;
        }
        let mut next = cursor + ch.len_utf8();
        while next < end {
            let Some(next_ch) = input
                .source
                .get(next..end)
                .and_then(|rest| rest.chars().next())
            else {
                break;
            };
            if is_bidi_control_char(next_ch) {
                break;
            }
            next += next_ch.len_utf8();
        }
        shape_range(input, cursor, next);
        cursor = next;
    }
}

fn shape_range(input: &mut ShapeInput<'_, '_>, start: usize, end: usize) {
    if input.style.white_space.collapses_spaces() {
        shape_piece(input, start, end, None);
        return;
    }
    let mut cursor = start;
    while cursor < end {
        let Some(rest) = input.source.get(cursor..end) else {
            break;
        };
        if let Some(tab) = rest.find('\t') {
            let stop = cursor + tab;
            if stop > cursor {
                shape_piece(input, cursor, stop, None);
            }
            let count = input.parts_pool.len();
            shape_piece(
                input,
                stop,
                stop + 1,
                Some(Tab {
                    space: 0.0,
                    size: input.style.tab_size(),
                    length: input.style.tab_size_is_length(),
                    seen: 0.0,
                    fixed: false,
                }),
            );
            if input.parts_pool.len() > count {
                set_tab_space(input.parts_pool, count);
            }
            cursor = stop + 1;
        } else {
            shape_piece(input, cursor, end, None);
            break;
        }
    }
}
fn set_tab_space(parts: &mut [Part], index: usize) {
    if let Some(part) = parts.get_mut(index) {
        if let Some(tab) = part.tab.as_mut() {
            tab.space = part.run.advance;
        }
    }
}
#[inline]
fn has_case_transform(style: &BoxStyle) -> bool {
    style.text_transform_uppercase()
        || style.text_transform_lowercase()
        || style.text_transform_capitalize()
}
fn previous_is_word_boundary(input: &ShapeInput<'_, '_>, start: usize) -> bool {
    if !has_case_transform(input.style) {
        return false;
    }
    let bytes = input.source.as_bytes();
    if start > bytes.len() {
        return !input.continues_word;
    }
    match start.checked_sub(1).and_then(|at| bytes.get(at)) {
        None => !input.continues_word,
        Some(&byte) if byte < 0x80 => !byte.is_ascii_alphanumeric(),
        Some(_) => input
            .source
            .get(..start)
            .and_then(|prefix| prefix.chars().next_back())
            .is_some_and(|ch| !ch.is_alphanumeric()),
    }
}
#[inline]
fn transform_text_for_style(
    text: &str,
    style: &BoxStyle,
    word_start: bool,
) -> Option<(String, Option<Vec<(u32, u32)>>)> {
    if !has_case_transform(style) {
        return None;
    }
    transform_text_cold(
        text,
        style.text_transform_uppercase(),
        style.text_transform_lowercase(),
        style.text_transform_capitalize(),
        word_start,
    )
}
#[cold]
#[inline(never)]
fn transform_text_cold(
    text: &str,
    uppercase: bool,
    lowercase: bool,
    capitalize: bool,
    word_start: bool,
) -> Option<(String, Option<Vec<(u32, u32)>>)> {
    let mut out = String::with_capacity(text.len());
    let mut map = Vec::with_capacity(text.len() + 1);
    let mut same_offsets = true;
    let mut next_word_start = word_start;
    for (orig_off, ch) in text.char_indices() {
        let transformed_start = out.len();
        if transformed_start != orig_off {
            same_offsets = false;
        }
        map.push((transformed_start as u32, orig_off as u32));
        let use_upper = uppercase || (capitalize && next_word_start);
        if use_upper {
            out.extend(ch.to_uppercase());
        } else if lowercase {
            out.extend(ch.to_lowercase());
        } else {
            out.push(ch);
        }
        // One letter can become two that are together as long as it was.
        let is_one_letter = out[transformed_start..].chars().nth(1).is_none();
        if !is_one_letter || out.len() - transformed_start != ch.len_utf8() {
            same_offsets = false;
        }
        next_word_start = !ch.is_alphanumeric();
    }
    if out.len() != text.len() {
        same_offsets = false;
    }
    map.push((out.len() as u32, text.len() as u32));
    Some((out, (!same_offsets).then_some(map)))
}
fn map_transformed_to_original(map: &[(u32, u32)], transformed: u32) -> u32 {
    let index = map.partition_point(|(start, _)| *start <= transformed);
    if index == 0 {
        0
    } else {
        map[index - 1].1
    }
}
fn map_original_to_transformed(
    map: Option<&[(u32, u32)]>,
    original: usize,
    fallback_len: usize,
) -> usize {
    let Some(map) = map else { return original };
    let target = u32::try_from(original).unwrap_or(u32::MAX);
    map.iter()
        .find(|(_, orig)| *orig == target)
        .map(|(transformed, _)| *transformed as usize)
        .or_else(|| {
            map.iter()
                .rev()
                .find(|(_, orig)| *orig <= target)
                .map(|(transformed, _)| *transformed as usize)
        })
        .unwrap_or(fallback_len)
}
fn remap_glyph_clusters(glyphs: &mut [ShapedGlyph], source_offset: u32, map: &[(u32, u32)]) {
    for glyph in glyphs {
        let local = glyph.cluster.saturating_sub(source_offset);
        let original = map_transformed_to_original(map, local);
        glyph.cluster = source_offset.saturating_add(original);
    }
}
fn resolve_piece_font(
    input: &mut ShapeInput<'_, '_>,
    text: &str,
    word_start: bool,
) -> (Option<FontId>, f32) {
    let transformed = transform_text_for_style(text, input.style, word_start);
    let resolve_text = transformed
        .as_ref()
        .map_or(text, |(value, _)| value.as_str());
    let resolved = choose_font(
        input.font_choices,
        input.fonts,
        input.font_key,
        input.style,
        resolve_text,
        input.language,
    );
    (
        resolved.map(|(font, _)| font),
        resolved.map_or(input.style.font_weight, |(_, weight)| weight),
    )
}
#[inline]
fn shape_piece(input: &mut ShapeInput<'_, '_>, start: usize, end: usize, tab: Option<Tab>) {
    let source = input.source;
    let is_ascii = source.get(start..end).is_some_and(str::is_ascii);
    if tab.is_some() || input.fonts.is_empty() || input.fonts.len() == 1 || is_ascii {
        let base = if tab.is_some() {
            " "
        } else {
            source
                .get(start..end)
                .and_then(|value| value.chars().next())
                .map(|ch| &source[start..start + ch.len_utf8()])
                .unwrap_or("")
        };
        let word_start = previous_is_word_boundary(input, start);
        let (font, weight) = resolve_piece_font(input, base, word_start);
        let covers = !(is_ascii && tab.is_none() && input.fonts.len() > 1)
            || font.is_some_and(|id| {
                source
                    .get(start..end)
                    .is_some_and(|text| input.fonts.covers_ascii_text(id, text))
            });
        if covers {
            shape_piece_with_font(input, start, end, tab, font, weight, word_start);
            return;
        }
    }
    let Some(slice) = source.get(start..end) else {
        return;
    };
    // A face that covers the whole piece draws the merged run the cluster loop would build,
    // so resolve no face per cluster.
    if !slice.is_ascii() {
        let word_start = previous_is_word_boundary(input, start);
        let transformed = transform_text_for_style(slice, input.style, word_start);
        let text = transformed
            .as_ref()
            .map_or(slice, |(value, _)| value.as_str());
        let resolved = resolve_style_font(input.fonts, input.style, None)
            .filter(|resolved| input.fonts.covers_text(resolved.id, text));
        if let Some(resolved) = resolved {
            shape_piece_with_font(
                input,
                start,
                end,
                None,
                Some(resolved.id),
                resolved.weight,
                word_start,
            );
            return;
        }
    }
    let boundaries = grapheme_boundaries(slice);
    let mut run: Option<(usize, usize, Option<FontId>, f32)> = None;
    for window in boundaries.windows(2) {
        let cluster_start = start + window[0] as usize;
        let cluster_end = start + window[1] as usize;
        let cluster = &slice[window[0] as usize..window[1] as usize];
        let word_start = previous_is_word_boundary(input, cluster_start);
        let (font, weight) = resolve_piece_font(input, cluster, word_start);
        match run {
            Some((run_start, _, prev_font, prev_weight))
                if prev_font == font && prev_weight.to_bits() == weight.to_bits() =>
            {
                run = Some((run_start, cluster_end, prev_font, prev_weight));
            }
            Some((run_start, run_end, prev_font, prev_weight)) => {
                let word_start = previous_is_word_boundary(input, run_start);
                shape_piece_with_font(
                    input,
                    run_start,
                    run_end,
                    None,
                    prev_font,
                    prev_weight,
                    word_start,
                );
                run = Some((cluster_start, cluster_end, font, weight));
            }
            None => run = Some((cluster_start, cluster_end, font, weight)),
        }
    }
    if let Some((run_start, run_end, font, weight)) = run {
        let word_start = previous_is_word_boundary(input, run_start);
        shape_piece_with_font(input, run_start, run_end, None, font, weight, word_start);
    }
}
pub(super) fn shape_features_for(style: &BoxStyle) -> wave_text::shape::ShapeFeatures {
    use wave_text::shape::{CapsMode, ShapeFeatures};
    let caps = match style.font_variant_caps() {
        FontVariantCapsMode::Normal => CapsMode::Normal,
        FontVariantCapsMode::SmallCaps => CapsMode::SmallCaps,
        FontVariantCapsMode::AllSmallCaps => CapsMode::AllSmallCaps,
        FontVariantCapsMode::PetiteCaps => CapsMode::PetiteCaps,
        FontVariantCapsMode::AllPetiteCaps => CapsMode::AllPetiteCaps,
        FontVariantCapsMode::Unicase => CapsMode::Unicase,
        FontVariantCapsMode::TitlingCaps => CapsMode::TitlingCaps,
    };
    let extra_features: Box<[([u8; 4], u32)]> = if style.font_feature_settings().is_empty() {
        Box::default()
    } else {
        style
            .font_feature_settings()
            .iter()
            .copied()
            .collect::<Vec<_>>()
            .into_boxed_slice()
    };
    ShapeFeatures {
        small_caps: false,
        caps,
        unicase_small_caps: false,
        synthetic_caps: false,
        extra_features,
        language: None,
    }
}
fn trailing_glyph_metrics(
    glyphs: &[ShapedGlyph],
    is_vertical: bool,
    trim: usize,
    end: usize,
    trailing: &mut f32,
) -> (u16, u16, f32) {
    let mut start = u16::MAX;
    let mut len = 0u16;
    let mut width = 0.0f32;
    for (rel_idx, glyph) in glyphs.iter().enumerate() {
        let cluster = usize::try_from(glyph.cluster).unwrap_or(usize::MAX);
        let advance = if is_vertical {
            glyph.y_advance
        } else {
            glyph.x_advance
        };
        if trim < end && cluster >= trim && cluster < end {
            let rel = u16::try_from(rel_idx).unwrap_or(u16::MAX);
            start = start.min(rel);
            len = len.saturating_add(1);
            *trailing += advance;
            width += advance;
        }
    }
    (start, len, width)
}
fn shape_piece_with_font(
    input: &mut ShapeInput<'_, '_>,
    start: usize,
    end: usize,
    tab: Option<Tab>,
    font: Option<FontId>,
    weight: f32,
    word_start: bool,
) {
    let style = input.style;
    let level = input.level;
    let source = input.source;
    let value = if tab.is_some() {
        " "
    } else {
        &source[start..end]
    };
    let Some(offset) = u32::try_from(start).ok() else {
        return;
    };
    let transformed = if tab.is_none() {
        transform_text_for_style(value, style, word_start)
    } else {
        None
    };
    let (shaped_text, cluster_map): (std::borrow::Cow<'_, str>, Option<Vec<(u32, u32)>>) =
        match transformed {
            Some((text, map)) => (std::borrow::Cow::Owned(text), map),
            None => (std::borrow::Cow::Borrowed(value), None),
        };
    let base = match *input.font_data_memo {
        Some((id, params)) if id == font => params,
        _ => {
            let font_id = if input.fonts.is_empty() {
                0
            } else {
                font.map_or(0, FontId::index)
            };
            let (bytes, face) = font
                .and_then(|id| input.fonts.font_data(id))
                .unwrap_or((&[], 0));
            let font_blob = font
                .and_then(|id| input.fonts.font_blob(id))
                .map(|(blob, _)| blob);
            let params = ShapeRunParams {
                font_id,
                font_generation: input.font_generation,
                font_bytes: bytes,
                font_blob,
                face_index: face,
                font_size_px: 0.0,
                text: "",
                source_offset: 0,
                is_rtl: false,
                is_vertical: false,
                letter_spacing: 0.0,
                word_spacing: 0.0,
                options: shape_options(style, weight),
            };
            *input.font_data_memo = Some((font, params));
            params
        }
    };
    let font_id = base.font_id;
    let params = ShapeRunParams {
        font_size_px: style.font_size,
        text: shaped_text.as_ref(),
        source_offset: offset,
        is_rtl: level & 1 == 1,
        is_vertical: input.is_vertical,
        letter_spacing: style.letter_spacing(),
        word_spacing: style.word_spacing(),
        options: shape_options(style, weight),
        ..base
    };
    let context = match input.joins {
        Some(joins) => piece_context(input, joins, params, font),
        None => ShapeContext::default(),
    };
    let (ascent, descent, line_height) =
        part_metrics_memo(input.fonts, font, style, &mut *input.metrics_memo);
    let features = input.features;
    let pair = if input.shaper.kerns_across_space(params, features) {
        space_pair(input, params, features, shaped_text.as_ref(), end, style)
    } else {
        None
    };
    if input.advance_only {
        let trim_local = if tab.is_none() && input.trim < end {
            map_original_to_transformed(
                cluster_map.as_deref(),
                input.trim.saturating_sub(start),
                shaped_text.len(),
            )
        } else {
            shaped_text.len()
        };
        let known_single_word =
            shaped_text.is_ascii() && tab.is_none() && style.white_space.collapses_spaces();
        let (mut advance, mut trailing_width) =
            input.shaper.measure_run_advance_in_context_with_features(
                params,
                context,
                trim_local,
                known_single_word,
                features,
                input.out,
            );
        if let Some((delta, is_trailing)) = pair {
            advance += delta;
            if is_trailing {
                trailing_width += delta;
            }
        }
        *input.trailing += trailing_width;
        let run = ShapedRun {
            font_id,
            font_size_px: style.font_size,
            glyph_start: 0,
            glyph_len: 0,
            source_start: u32::try_from(start).unwrap_or(u32::MAX),
            source_end: u32::try_from(end).unwrap_or(u32::MAX),
            advance,
            is_rtl: level & 1 == 1,
            is_vertical: input.is_vertical,
        };
        input.parts_pool.push(Part {
            run,
            node_id: input.node_id,
            level,
            tab,
            trailing_start: u16::MAX,
            trailing_len: 0,
            trailing_width,
            line_height,
            ascent,
            descent,
            base: input.base,
            offset_x: input.offset_x,
            offset_y: input.offset_y,
            soft_hyphen: false,
            text_base: input.text_base,
            span_owner: input.span_owner,
            bidi_only: false,
            hidden: style.visibility_hidden(),
            first_line: input.first_line,
            spacing_trim: style.text_spacing_trim(),
            trim_leading: 0.0,
            trim_trailing: 0.0,
        });
        return;
    }
    let run_index = input.out.runs.len();
    let glyph_start = input.out.glyphs.len();
    input
        .shaper
        .shape_run_in_context_with_features(params, context, features, input.out);
    if run_index == input.out.runs.len() {
        return;
    }
    if let Some(map) = cluster_map.as_deref() {
        remap_glyph_clusters(&mut input.out.glyphs[glyph_start..], offset, map);
    }
    let run_end = input.out.runs.len();
    let ShapedBuffer { runs, glyphs, .. } = &mut *input.out;
    let Some(records) = runs.get_mut(run_index..run_end) else {
        return;
    };
    for record in records {
        let mut run = *record;
        if let Some(map) = cluster_map.as_deref() {
            let local_start = run.source_start.saturating_sub(offset);
            let local_end = run.source_end.saturating_sub(offset);
            run.source_start = offset.saturating_add(map_transformed_to_original(map, local_start));
            run.source_end = offset.saturating_add(map_transformed_to_original(map, local_end));
        }
        let mut trailing_start = u16::MAX;
        let mut trailing_len = 0u16;
        let mut trailing_width = 0.0;
        if tab.is_none() && input.trim < end {
            let run_glyph_start = run.glyph_start as usize;
            let run_glyph_end = run_glyph_start
                .saturating_add(run.glyph_len as usize)
                .min(glyphs.len());
            if let Some(slice) = glyphs.get(run_glyph_start..run_glyph_end) {
                (trailing_start, trailing_len, trailing_width) = trailing_glyph_metrics(
                    slice,
                    input.is_vertical,
                    input.trim,
                    end,
                    &mut *input.trailing,
                );
            }
        }
        *record = run;
        input.parts_pool.push(Part {
            run,
            node_id: input.node_id,
            level,
            tab,
            trailing_start,
            trailing_len,
            trailing_width,
            line_height,
            ascent,
            descent,
            base: input.base,
            offset_x: input.offset_x,
            offset_y: input.offset_y,
            soft_hyphen: false,
            text_base: input.text_base,
            span_owner: input.span_owner,
            bidi_only: false,
            hidden: style.visibility_hidden(),
            first_line: input.first_line,
            spacing_trim: style.text_spacing_trim(),
            trim_leading: 0.0,
            trim_trailing: 0.0,
        });
    }
    if let Some((delta, is_trailing)) = pair {
        if let Some(part) = input.parts_pool.last_mut() {
            part.run.advance += delta;
            if is_trailing {
                part.trailing_width += delta;
                *input.trailing += delta;
            }
            if part.run.glyph_len > 0 {
                let last = (part.run.glyph_start + part.run.glyph_len) as usize - 1;
                if let Some(glyph) = input.out.glyphs.get_mut(last) {
                    glyph.x_advance += delta;
                }
            }
        }
    }
}
/// Kerning delta in px for an ASCII pair beside a space at a piece boundary.
fn space_pair(
    input: &mut ShapeInput<'_, '_>,
    params: ShapeRunParams<'_>,
    features: &ShapeFeatures,
    text: &str,
    end: usize,
    style: &BoxStyle,
) -> Option<(f32, bool)> {
    let prev = text.chars().next_back()?;
    let (next, next_style) = match input.source.get(end..).and_then(|rest| rest.chars().next()) {
        Some(ch) => (ch, style),
        None => {
            let (item, next_style, _) = input.joins?.next?;
            let start = item.start as usize;
            let flow = input.joins?.flow.get(start..start + item.len as usize)?;
            (flow.chars().next()?, next_style)
        }
    };
    if prev != ' ' && next != ' ' {
        return None;
    }
    let next = if next_style.text_transform_uppercase() || next_style.text_transform_capitalize() {
        next.to_ascii_uppercase()
    } else if next_style.text_transform_lowercase() {
        next.to_ascii_lowercase()
    } else {
        next
    };
    let (a, b) = (u8::try_from(prev).ok()?, u8::try_from(next).ok()?);
    if !(0x20..=0x7e).contains(&a) || !(0x20..=0x7e).contains(&b) {
        return None;
    }
    let delta = input.shaper.space_pair_advance(params, features, a, b)?;
    Some((delta, prev == ' ' && input.trim < end))
}
/// The size of an atomic inline in its container, whose own size may still be unknown.
pub(super) fn atomic_dimensions(
    ctx: &mut LayoutCtx<'_>,
    id: BoxId,
    space: &ConstraintSpace,
    parent_mode: WritingMode,
    measuring: bool,
) -> Atomic {
    let boxes = ctx.boxes;
    let Some(node) = boxes.get(id) else {
        return Atomic {
            saved: 0.0,
            fragment: None,
            size: PhysicalSize::default(),
            padding: PhysicalEdges::default(),
            border: PhysicalEdges::default(),
            margin: PhysicalEdges::default(),
            inline: 0.0,
            block: 0.0,
            margin_start: 0.0,
            margin_end: 0.0,
            margin_before: 0.0,
            margin_after: 0.0,
            baseline: 0.0,
            level: 0,
            bidi_offset: 0,
            break_after: true,
            valign: VerticalAlign::Baseline,
            line_height: 0.0,
            offset_x: 0.0,
            offset_y: 0.0,
            span_owner: None,
            parent: ParentMetrics::default(),
            base: BaselineShift::default(),
            ruby: None,
            over_end: 0.0,
            grows: false,
        };
    };
    let (style, kind) = (boxes.style_by_id(node.style_id), node.kind);
    let meta = crate::fc::replaced_oof::control_metadata(ctx, id, node, space);
    let parent_style = node
        .parent
        .and_then(|parent| boxes.get(parent))
        .map(|parent| boxes.style_by_id(parent.style_id))
        .unwrap_or(style);
    let break_after = parent_style.white_space.allows_wrap();
    let parent = parent_metrics(&ctx.text.fonts, parent_style);
    let line_height = style
        .line_height
        .unwrap_or_else(|| style_metrics(&ctx.text.fonts, style).2);
    let local_space;
    let space = if measuring {
        local_space = ConstraintSpace {
            pct_inline: None,
            available: LogicalSize {
                inline: f32::INFINITY,
                ..space.available
            },
            ..space.clone()
        };
        &local_space
    } else {
        space
    };
    let limited = ctx.has_keyword_limits(id, style).then(|| {
        let room = ConstraintSpace {
            fixed_inline: None,
            ..space.clone()
        };
        ctx.with_inline_limits(id, style, &room)
    });
    let style = limited.as_deref().unwrap_or(style);
    let percent_basis = if measuring {
        None
    } else {
        Some(space.pct_inline.unwrap_or(space.available.inline).max(0.0))
    };
    let basis = percent_basis.unwrap_or(0.0);
    let mut least_inline = None;
    let block_basis = if space.quirks_mode {
        space.pct_block.or(space.fixed_block)
    } else {
        space.pct_block
    };
    let padding = padding(style, Some(basis));
    let border = phys(style.border);
    let margin = margins(style, Some(basis));
    let margin_logical = margin.to_logical(parent_mode, space.direction);
    let size = if kind == BoxKind::Replaced && measuring {
        if crate::fc::replaced_oof::has_percent_inline_size(style, parent_mode) {
            let edges = phys_extent(padding, border, parent_mode, space.direction);
            least_inline = Some(edges.inline_start + edges.inline_end);
        }
        crate::fc::replaced_oof::natural_size_in(style, &meta, space)
    } else if kind == BoxKind::Replaced {
        crate::fc::replaced_oof::resolve_replaced_size(style, &meta, space)
    } else {
        let mode = style.writing_mode;
        let vertical = mode.is_vertical();
        let (inline_value, inline_min_value, inline_max_value) = if vertical {
            (style.height, style.min_height(), style.max_height())
        } else {
            (style.width, style.min_width(), style.max_width())
        };
        let intrinsic = ctx.measure_for_width(id, space, inline_value);
        let logical = phys_extent(padding, border, mode, style.direction);
        let (pi, pb) = (
            logical.inline_start + logical.inline_end,
            logical.block_start + logical.block_end,
        );
        let room = if measuring { f32::INFINITY } else { basis };
        let available =
            (room - margin_logical.inline_start - margin_logical.inline_end - pi).max(0.0);
        let shrink = if mode.is_vertical() != parent_mode.is_vertical() {
            let margin = margin.to_logical(mode, style.direction);
            let outer = pi + margin.inline_start + margin.inline_end;
            let room = if measuring {
                None
            } else {
                space.pct_block.or(space.fixed_block)
            };
            crate::fc::block::orthogonal_fit(ctx, intrinsic, vertical, room, outer)
        } else {
            intrinsic
                .min_content
                .max(intrinsic.max_content.min(available))
                .max(0.0)
        };
        let (block_value, block_min_value, block_max_value) = if vertical {
            (style.width, style.min_width(), style.max_width())
        } else {
            (style.height, style.min_height(), style.max_height())
        };
        let (inline_spec, mut inline_min, mut inline_max) = axis_spec(
            inline_value,
            inline_min_value,
            inline_max_value,
            percent_basis,
            pi,
            style.box_sizing,
        );
        inline_min = inline_min.max(inline_min_value.calc_size_auto_limit(
            0.0,
            pi,
            style.box_sizing,
            percent_basis,
        ));
        inline_max = inline_max.min(inline_max_value.calc_size_auto_limit(
            f32::INFINITY,
            pi,
            style.box_sizing,
            percent_basis,
        ));
        let (block_spec, mut block_min, mut block_max) = axis_spec(
            block_value,
            block_min_value,
            block_max_value,
            block_basis,
            pb,
            style.box_sizing,
        );
        block_min = block_min.max(block_min_value.calc_size_auto_limit(
            0.0,
            pb,
            style.box_sizing,
            block_basis,
        ));
        block_max = block_max.min(block_max_value.calc_size_auto_limit(
            f32::INFINITY,
            pb,
            style.box_sizing,
            block_basis,
        ));
        let inline_auto_or_intrinsic = inline_spec.is_none();
        let inline_intrinsic = if inline_value.has_stretch_basis() {
            room.is_finite()
                .then(|| inline_value.stretch_size(available, percent_basis))
                .flatten()
        } else if inline_value.is_auto_basis_calc() {
            Some(inline_value.calc_size_auto(shrink, pi, style.box_sizing, percent_basis))
        } else {
            match inline_value {
                LengthPctAuto::MinContent => Some(intrinsic.min_content),
                LengthPctAuto::MaxContent => Some(intrinsic.max_content),
                LengthPctAuto::FitContent => Some(shrink),
                LengthPctAuto::CalcSize { .. } => inline_value.calc_size_basis(
                    intrinsic.min_content,
                    intrinsic.max_content,
                    available,
                    percent_basis,
                ),
                _ => None,
            }
        };
        if measuring
            && inline_auto_or_intrinsic
            && inline_intrinsic.is_none()
            && mode.is_vertical() == parent_mode.is_vertical()
        {
            least_inline = Some(intrinsic.min_content.max(inline_min).min(inline_max) + pi);
        }
        let mut inline = inline_spec
            .or(inline_intrinsic)
            .unwrap_or(shrink)
            .max(inline_min)
            .min(inline_max);
        let mut block = block_spec.unwrap_or(0.0).max(block_min).min(block_max);
        if let Some(ratio) = style.aspect_ratio().filter(|r| r.is_finite() && *r > 0.0) {
            let border_box = ratio_border_box(style);
            if block_spec.is_none() {
                if inline_auto_or_intrinsic {
                    let (min_inline, max_inline) = transfer_ratio_bounds(
                        ratio, block_min, block_max, pi, pb, vertical, border_box,
                    );
                    inline = inline
                        .min(max_inline)
                        .max(min_inline)
                        .max(inline_min)
                        .min(inline_max);
                }
                block = ratio_block_from_inline(ratio, inline, pi, pb, vertical, border_box)
                    .max(block_min)
                    .min(block_max);
            } else if inline_value.is_auto_sizing() {
                let inline_overflow = if vertical {
                    style.overflow_y
                } else {
                    style.overflow_x
                };
                let auto_min = if inline_min_value.is_auto_sizing()
                    && matches!(inline_overflow, OverflowMode::Visible | OverflowMode::Clip)
                {
                    intrinsic.min_content
                } else {
                    0.0
                };
                inline = ratio_inline_from_block(ratio, block, pi, pb, vertical, border_box)
                    .max(auto_min)
                    .max(inline_min)
                    .min(inline_max);
            }
        }
        LogicalSize {
            inline: inline + pi,
            block: block + pb,
        }
        .to_physical(mode)
    };
    let logical = size.to_logical(parent_mode);
    let (rx, ry) = relative_inline_offset(style, basis, block_basis);
    let (ox, oy) = if parent_mode.is_vertical() {
        (ry, rx)
    } else {
        (rx, ry)
    };
    let baseline = logical.block + margin_logical.block_end;
    let saved = least_inline.map_or(0.0, |least| (logical.inline - least).max(0.0));
    Atomic {
        saved,
        fragment: None,
        size,
        padding,
        border,
        margin,
        inline: logical.inline,
        block: logical.block,
        margin_start: margin_logical.inline_start,
        margin_end: margin_logical.inline_end,
        margin_before: margin_logical.block_start,
        margin_after: margin_logical.block_end,
        baseline,
        level: 0,
        bidi_offset: 0,
        break_after,
        valign: style.vertical_align,
        line_height,
        offset_x: ox,
        offset_y: oy,
        span_owner: None,
        parent,
        base: BaselineShift::default(),
        ruby: None,
        over_end: 0.0,
        grows: false,
    }
}
#[cfg(test)]
mod tests;
