// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Intrinsic inline widths of a block container from the DOM and its styles, without boxes.

use rustc_hash::FxHashMap;
use style::selector_parser::PseudoElement;
use wave_dom::{Document, NodeId};

use super::styles::{is_special, Styles};
use crate::box_tree::BoxKind;
use crate::context::ConstraintSpace;
use crate::fc::block::{
    beside_floats, explicit_block_size, finalize_intrinsic, inline_basis, intrinsic_block_basis,
    is_oof, logical_block_extent, logical_inline_extent, ratio_border_box, ratio_inline_from_block,
    reproject_space, resolve_edges, IntrinsicAccum,
};
use crate::fc::inline::LineFinder;
use crate::geometry::IntrinsicSizes;
use crate::style_extract::{BoxStyle, DisplayMode, FloatSide};

const MAX_DEPTH: u32 = 64;

/// Why a block's intrinsic widths are not computed.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum Reason {
    Float,
    Flex,
    Grid,
    Table,
    Replaced,
    Control,
    Generated,
    Vertical,
    InlineBlock,
    Contents,
    Multicol,
    Paragraph,
    Depth,
    Width,
    InlineText,
    Unsupported,
    Missing,
}

pub(super) const REASONS: [(Reason, &str); 17] = [
    (Reason::Float, "float"),
    (Reason::Flex, "flex"),
    (Reason::Grid, "grid"),
    (Reason::Table, "table"),
    (Reason::Replaced, "replaced"),
    (Reason::Control, "control"),
    (Reason::Generated, "generated"),
    (Reason::Vertical, "vertical"),
    (Reason::InlineBlock, "inline-block"),
    (Reason::Contents, "contents"),
    (Reason::Multicol, "multicol"),
    (Reason::Paragraph, "paragraph"),
    (Reason::Depth, "depth"),
    (Reason::Width, "width"),
    (Reason::InlineText, "inline-text"),
    (Reason::Unsupported, "unsupported"),
    (Reason::Missing, "missing"),
];

/// The parts of a constraint space that intrinsic widths read.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub(super) struct SpaceKey {
    pct_inline: Option<u32>,
    available_inline: u32,
    pct_block: Option<u32>,
    fixed_block: Option<u32>,
    definite_block: bool,
    ignore_preferred_inline: bool,
    writing_mode: u8,
    direction: bool,
    quirks_mode: bool,
}

pub(super) fn space_key(space: &ConstraintSpace) -> SpaceKey {
    let bits = |value: Option<f32>| value.map(f32::to_bits);
    SpaceKey {
        pct_inline: bits(space.pct_inline),
        available_inline: space.available.inline.to_bits(),
        pct_block: bits(space.pct_block),
        fixed_block: bits(space.fixed_block),
        definite_block: space.definite_block,
        ignore_preferred_inline: space.ignore_preferred_inline,
        writing_mode: space.writing_mode as u8,
        direction: space.direction == crate::geometry::Direction::Rtl,
        quirks_mode: space.quirks_mode,
    }
}

/// Results by block and constraint space. The caller keeps it, so no block is asked twice.
pub(super) type Cache = FxHashMap<(NodeId, SpaceKey), Result<IntrinsicSizes, Reason>>;

/// Content-box min-content and max-content inline widths of the block `node`.
pub(super) fn widths(
    doc: &Document,
    styles: &mut Styles<'_>,
    finder: &mut LineFinder<'_>,
    cache: &mut Cache,
    node: NodeId,
    space: &ConstraintSpace,
) -> Result<IntrinsicSizes, Reason> {
    widths_at(doc, styles, finder, cache, node, space, 0)
}

fn widths_at(
    doc: &Document,
    styles: &mut Styles<'_>,
    finder: &mut LineFinder<'_>,
    cache: &mut Cache,
    node: NodeId,
    space: &ConstraintSpace,
    depth: u32,
) -> Result<IntrinsicSizes, Reason> {
    if depth >= MAX_DEPTH {
        return Err(Reason::Depth);
    }
    let key = (node, space_key(space));
    if let Some(&cached) = cache.get(&key) {
        return cached;
    }
    let result = compute(doc, styles, finder, cache, node, space, depth);
    cache.insert(key, result);
    result
}

fn plain_width(value: crate::style_extract::LengthPctAuto) -> bool {
    matches!(
        value,
        crate::style_extract::LengthPctAuto::Auto
            | crate::style_extract::LengthPctAuto::Px(_)
            | crate::style_extract::LengthPctAuto::Percent(_)
            | crate::style_extract::LengthPctAuto::Calc { .. }
    )
}

fn kind_of(style: &BoxStyle) -> Result<BoxKind, Reason> {
    match style.display {
        DisplayMode::Block | DisplayMode::FlowRoot | DisplayMode::ListItem => Ok(BoxKind::Block),
        DisplayMode::InlineBlock => Ok(BoxKind::InlineBlock),
        DisplayMode::TableCell => Ok(BoxKind::TableCell),
        DisplayMode::Flex | DisplayMode::InlineFlex => Err(Reason::Flex),
        DisplayMode::Grid | DisplayMode::InlineGrid => Err(Reason::Grid),
        DisplayMode::Table
        | DisplayMode::InlineTable
        | DisplayMode::TableRowGroup
        | DisplayMode::TableHeaderGroup
        | DisplayMode::TableFooterGroup
        | DisplayMode::TableRow
        | DisplayMode::TableColumn
        | DisplayMode::TableColumnGroup
        | DisplayMode::TableCaption => Err(Reason::Table),
        DisplayMode::Inline => Err(Reason::Unsupported),
        DisplayMode::Contents => Err(Reason::Contents),
        DisplayMode::None => Err(Reason::Unsupported),
        _ => Err(Reason::Unsupported),
    }
}

fn special_reason(el: &wave_dom::element::ElementData) -> Reason {
    let name = &*el.local_name;
    if matches!(
        name,
        "input"
            | "textarea"
            | "select"
            | "button"
            | "option"
            | "optgroup"
            | "details"
            | "fieldset"
            | "slot"
    ) {
        Reason::Control
    } else {
        Reason::Replaced
    }
}

fn is_collapsible_ws(text: &str, style: &BoxStyle) -> bool {
    let ws = style.white_space;
    if !ws.collapses_spaces() {
        return false;
    }
    if ws.preserves_newlines() {
        text.bytes().all(|byte| matches!(byte, b' ' | b'\t' | 0x0C))
    } else {
        text.bytes()
            .all(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0C))
    }
}

fn has_pseudos(styles: &mut Styles<'_>, node: NodeId) -> bool {
    styles.pseudo(node, PseudoElement::Before).is_some()
        || styles.pseudo(node, PseudoElement::After).is_some()
}

fn check_inline(
    doc: &Document,
    styles: &mut Styles<'_>,
    node: NodeId,
    block_ws: wave_text::bidi_segment::WhiteSpaceMode,
) -> Result<bool, Reason> {
    let Some(el) = doc.element(node) else {
        let Some(text) = doc.text(node) else {
            return Ok(false);
        };
        if !text.is_ascii() {
            return Err(Reason::Paragraph);
        }
        return Ok(text.bytes().any(|byte| !byte.is_ascii_whitespace()));
    };
    let style_id = styles.of(el).ok_or(Reason::Missing)?;
    let style = styles.get(style_id).style.clone();
    if style.display == DisplayMode::None || is_oof(&style) {
        return Ok(false);
    }
    if is_special(el) {
        return Err(special_reason(el));
    }
    if has_pseudos(styles, node) || styles.has_first_styles(node) {
        return Err(Reason::Generated);
    }
    if style.display != DisplayMode::Inline || style.white_space != block_ws {
        return Err(Reason::Paragraph);
    }
    let mut has_text = false;
    let mut next = doc.links(node).and_then(|links| links.first_child());
    while let Some(child) = next {
        has_text |= check_inline(doc, styles, child, block_ws)?;
        next = doc.links(child).and_then(|links| links.next_sibling);
    }
    Ok(has_text)
}

fn compute(
    doc: &Document,
    styles: &mut Styles<'_>,
    finder: &mut LineFinder<'_>,
    cache: &mut Cache,
    node: NodeId,
    space: &ConstraintSpace,
    depth: u32,
) -> Result<IntrinsicSizes, Reason> {
    let el = doc.element(node).ok_or(Reason::Unsupported)?;
    let style_id = styles.of(el).ok_or(Reason::Missing)?;
    let (address, style) = {
        let entry = styles.get(style_id);
        (entry.address, entry.style.clone())
    };
    if style.writing_mode.is_vertical() {
        return Err(Reason::Vertical);
    }
    if style.is_multicol() {
        return Err(Reason::Multicol);
    }
    if has_pseudos(styles, node) || styles.has_first_styles(node) {
        return Err(Reason::Generated);
    }
    if !plain_width(style.width) || !plain_width(style.min_width) || !plain_width(style.max_width) {
        return Err(Reason::Width);
    }
    let kind = kind_of(&style)?;
    let (mode, dir) = (style.writing_mode, style.direction);
    let local_space;
    let space = if space.writing_mode != mode || space.direction != dir {
        local_space = reproject_space(space, mode, dir);
        &local_space
    } else {
        space
    };
    let basis = inline_basis(space);
    let edges = resolve_edges(&style, basis, mode, dir);
    let pb_inline = logical_inline_extent(&edges);
    let pb_block = logical_block_extent(&edges);
    let explicit_block = explicit_block_size(&style, space, pb_block, mode);
    let mut child_space = space.clone();
    child_space.pct_block = intrinsic_block_basis(kind, &style, space, pb_block, mode);
    child_space.definite_block = false;
    child_space.orthogonal = false;
    child_space.ignore_preferred_inline = false;
    let mut accum = IntrinsicAccum::default();
    let mut has_block = false;
    let mut has_inline = false;
    if style.has_inline_size_containment() {
        let intrinsic = style.contain_intrinsic_inline(mode);
        accum.min = intrinsic;
        accum.max = intrinsic;
    } else {
        let mut children = Vec::new();
        let mut next = doc.links(node).and_then(|links| links.first_child());
        while let Some(child) = next {
            children.push(child);
            next = doc.links(child).and_then(|links| links.next_sibling);
        }
        for &child in &children {
            if doc.text(child).is_some() {
                has_inline = true;
                continue;
            }
            let Some(el) = doc.element(child) else {
                continue;
            };
            let child_id = styles.of(el).ok_or(Reason::Missing)?;
            let child_style = &styles.get(child_id).style;
            if child_style.display == DisplayMode::None || is_oof(child_style) {
                continue;
            }
            if child_style.float != FloatSide::None {
                return Err(Reason::Float);
            }
            if is_special(el) {
                return Err(special_reason(el));
            }
            match child_style.display {
                DisplayMode::Inline => {
                    has_inline = true;
                }
                DisplayMode::Block | DisplayMode::FlowRoot | DisplayMode::ListItem => {
                    has_block = true;
                }
                DisplayMode::InlineBlock => return Err(Reason::InlineBlock),
                DisplayMode::Flex | DisplayMode::InlineFlex => return Err(Reason::Flex),
                DisplayMode::Grid | DisplayMode::InlineGrid => return Err(Reason::Grid),
                DisplayMode::Table
                | DisplayMode::InlineTable
                | DisplayMode::TableRowGroup
                | DisplayMode::TableHeaderGroup
                | DisplayMode::TableFooterGroup
                | DisplayMode::TableRow
                | DisplayMode::TableCell
                | DisplayMode::TableColumn
                | DisplayMode::TableColumnGroup
                | DisplayMode::TableCaption => return Err(Reason::Table),
                DisplayMode::Contents => return Err(Reason::Contents),
                _ => return Err(Reason::Unsupported),
            }
        }
        let mut run: Vec<NodeId> = Vec::new();
        let flush = |run: &mut Vec<NodeId>,
                     finder: &mut LineFinder<'_>,
                     accum: &mut IntrinsicAccum|
         -> Result<(), Reason> {
            if run.is_empty() {
                return Ok(());
            }
            let only_ws = run.iter().all(|&child| {
                doc.text(child)
                    .is_some_and(|text| is_collapsible_ws(text, &style))
            });
            if has_block && only_ws {
                run.clear();
                return Ok(());
            }
            let text_style = finder.text_style(&style);
            let inline = inline_basis(&child_space);
            let sizes = finder
                .widths(doc, &style, address, text_style, run, inline)
                .ok_or(Reason::Paragraph)?;
            run.clear();
            let anon = BoxStyle::inherited_for_anonymous(&style, DisplayMode::Block);
            let anon_edges = resolve_edges(&anon, basis, mode, dir);
            let outer_pb = logical_inline_extent(&anon_edges);
            let margin = anon_edges.logical.margin;
            let margins = [
                margin.inline_start.unwrap_or(0.0),
                margin.inline_end.unwrap_or(0.0),
            ];
            let min = sizes.min_content.max(0.0) + outer_pb;
            let max = sizes.max_content.max(sizes.min_content).max(0.0) + outer_pb;
            accum.add(
                &anon,
                margins,
                min,
                max,
                beside_floats(BoxKind::AnonymousBlock, &anon),
                dir,
            );
            Ok(())
        };
        for &child in &children {
            if let Some(text) = doc.text(child) {
                if !text.is_ascii() {
                    return Err(Reason::Paragraph);
                }
                run.push(child);
                continue;
            }
            let Some(el) = doc.element(child) else {
                continue;
            };
            let child_id = styles.of(el).ok_or(Reason::Missing)?;
            let child_style = styles.get(child_id).style.clone();
            if child_style.display == DisplayMode::None || is_oof(&child_style) {
                continue;
            }
            match child_style.display {
                DisplayMode::Inline => {
                    if check_inline(doc, styles, child, style.white_space)? {
                        return Err(Reason::InlineText);
                    }
                    run.push(child);
                }
                _ => {
                    flush(&mut run, finder, &mut accum)?;
                    let intrinsic =
                        widths_at(doc, styles, finder, cache, child, &child_space, depth + 1)?;
                    let child_edges = resolve_edges(&child_style, basis, mode, dir);
                    let outer_pb = logical_inline_extent(&child_edges);
                    let margin = child_edges.logical.margin;
                    let margins = [
                        margin.inline_start.unwrap_or(0.0),
                        margin.inline_end.unwrap_or(0.0),
                    ];
                    let min = intrinsic.min_content.max(0.0) + outer_pb;
                    let max = intrinsic.max_content.max(intrinsic.min_content).max(0.0) + outer_pb;
                    accum.add(
                        &child_style,
                        margins,
                        min,
                        max,
                        beside_floats(BoxKind::Block, &child_style),
                        dir,
                    );
                }
            }
        }
        flush(&mut run, finder, &mut accum)?;
    }
    let inline_only = !has_block && has_inline;
    if !inline_only {
        let inline_style = if mode.is_vertical() {
            style.height
        } else {
            style.width
        };
        if let (true, Some(ratio), Some(block)) =
            (inline_style.is_auto(), style.aspect_ratio, explicit_block)
        {
            let border_box = ratio_border_box(&style);
            let inline = ratio_inline_from_block(
                ratio,
                block,
                pb_inline,
                pb_block,
                mode.is_vertical(),
                border_box,
            );
            accum.min = inline;
            accum.max = inline;
        }
    }
    Ok(finalize_intrinsic(
        &style,
        space.pct_inline,
        pb_inline,
        accum,
        mode,
        space.ignore_preferred_inline,
    ))
}
