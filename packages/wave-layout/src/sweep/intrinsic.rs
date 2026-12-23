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
use crate::geometry::{Direction, IntrinsicSizes, WritingMode};
use crate::style_extract::{BoxStyle, DisplayMode, FloatSide, LengthPctAuto};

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
    Unsupported,
    Missing,
}

pub(super) const REASONS: [(Reason, &str); 16] = [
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
    (Reason::Unsupported, "unsupported"),
    (Reason::Missing, "missing"),
];

/// The parts of a constraint space that intrinsic widths read.
pub(super) type SpaceKey = [u32; 8];

pub(super) fn space_key(space: &ConstraintSpace) -> SpaceKey {
    let bits = |value: Option<f32>| value.map_or(u32::MAX, f32::to_bits);
    [
        bits(space.pct_inline),
        space.available.inline.to_bits(),
        bits(space.pct_block),
        bits(space.fixed_block),
        u32::from(space.definite_block) | (u32::from(space.ignore_preferred_inline) << 1),
        space.writing_mode as u32,
        u32::from(space.direction == Direction::Rtl),
        u32::from(space.quirks_mode),
    ]
}

/// Results by block and constraint space. The caller keeps it, so no block is asked twice.
pub(super) type Cache = FxHashMap<(NodeId, SpaceKey), Result<IntrinsicSizes, Reason>>;

struct Block<'a> {
    style: &'a BoxStyle,
    address: usize,
    basis: f32,
    mode: WritingMode,
    dir: Direction,
    child_space: &'a ConstraintSpace,
}

/// Content-box min-content and max-content inline widths of the block `node`.
pub(super) fn widths<'a>(
    doc: &'a Document,
    styles: &mut Styles<'a>,
    finder: &mut LineFinder<'_>,
    cache: &mut Cache,
    node: NodeId,
    space: &ConstraintSpace,
) -> Result<IntrinsicSizes, Reason> {
    let mut run = Vec::new();
    widths_at(doc, styles, finder, cache, node, space, 0, &mut run)
}

fn widths_at<'a>(
    doc: &'a Document,
    styles: &mut Styles<'a>,
    finder: &mut LineFinder<'_>,
    cache: &mut Cache,
    node: NodeId,
    space: &ConstraintSpace,
    depth: u32,
    run: &mut Vec<NodeId>,
) -> Result<IntrinsicSizes, Reason> {
    if depth >= MAX_DEPTH {
        return Err(Reason::Depth);
    }
    let key = (node, space_key(space));
    if let Some(&cached) = cache.get(&key) {
        return cached;
    }
    let result = compute(doc, styles, finder, cache, node, space, depth, run);
    cache.insert(key, result);
    result
}

fn plain_width(value: LengthPctAuto) -> bool {
    matches!(
        value,
        LengthPctAuto::Auto
            | LengthPctAuto::Px(_)
            | LengthPctAuto::Percent(_)
            | LengthPctAuto::Calc { .. }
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
    let newlines = if ws.preserves_newlines() {
        &b" \t\x0c"[..]
    } else {
        &b" \t\n\r\x0c"[..]
    };
    text.bytes().all(|byte| newlines.contains(&byte))
}

fn has_pseudos(styles: &mut Styles<'_>, node: NodeId) -> bool {
    styles.pseudo(node, PseudoElement::Before).is_some()
        || styles.pseudo(node, PseudoElement::After).is_some()
}

/// What the quick path cannot see in an inline element: generated content, replaced boxes and
/// out-of-flow boxes. Everything else, including text, it decides itself.
fn check_inline(doc: &Document, styles: &mut Styles<'_>, node: NodeId) -> Result<(), Reason> {
    let Some(el) = doc.element(node) else {
        return Ok(());
    };
    let style_id = styles.of(el).ok_or(Reason::Missing)?;
    let (display, oof) = {
        let style = &styles.get(style_id).style;
        (style.display, is_oof(style))
    };
    if display == DisplayMode::None {
        return Ok(());
    }
    if oof {
        return Err(Reason::Unsupported);
    }
    if is_special(el) {
        return Err(special_reason(el));
    }
    if has_pseudos(styles, node) || styles.has_first_styles(node) {
        return Err(Reason::Generated);
    }
    let mut next = doc.links(node).and_then(|links| links.first_child());
    while let Some(child) = next {
        check_inline(doc, styles, child)?;
        next = doc.links(child).and_then(|links| links.next_sibling);
    }
    Ok(())
}

fn flush_run(
    doc: &Document,
    finder: &mut LineFinder<'_>,
    block: &Block<'_>,
    run: &mut Vec<NodeId>,
    has_block: bool,
    accum: &mut IntrinsicAccum,
) -> Result<(), Reason> {
    if run.is_empty() {
        return Ok(());
    }
    let only_ws = run.iter().all(|&child| {
        doc.text(child)
            .is_some_and(|text| is_collapsible_ws(text, block.style))
    });
    if has_block && only_ws {
        run.clear();
        return Ok(());
    }
    let text_style = finder.text_style(block.style);
    let sizes = finder
        .widths(
            doc,
            block.style,
            block.address,
            text_style,
            run,
            inline_basis(block.child_space),
            block.child_space.pct_inline,
        )
        .ok_or(Reason::Paragraph)?;
    run.clear();
    let anon = BoxStyle::inherited_for_anonymous(block.style, DisplayMode::Block);
    let edges = resolve_edges(&anon, block.basis, block.mode, block.dir);
    let outer_pb = logical_inline_extent(&edges);
    let margin = edges.logical.margin;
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
        block.dir,
    );
    Ok(())
}

struct FlexItems<'a, 's, 'f, 'c> {
    doc: &'a Document,
    styles: &'s mut Styles<'a>,
    finder: &'f mut LineFinder<'c>,
    cache: &'f mut Cache,
    nodes: Vec<NodeId>,
    item_styles: Vec<BoxStyle>,
    kinds: Vec<BoxKind>,
    depth: u32,
    run: &'f mut Vec<NodeId>,
}

impl super::flex_intrinsic::Items for FlexItems<'_, '_, '_, '_> {
    fn len(&self) -> usize {
        self.nodes.len()
    }

    fn style(&self, item: usize) -> &BoxStyle {
        &self.item_styles[item]
    }

    fn kind(&self, item: usize) -> BoxKind {
        self.kinds[item]
    }

    fn intrinsic(&mut self, item: usize, space: &ConstraintSpace) -> Result<(f32, f32), Reason> {
        let node = self.nodes[item];
        let FlexItems {
            doc,
            styles,
            finder,
            cache,
            depth,
            run,
            ..
        } = self;
        let sizes = widths_at(doc, styles, finder, cache, node, space, *depth + 1, run)?;
        Ok((sizes.min_content, sizes.max_content))
    }
}

fn flex_kind(style: &BoxStyle) -> Result<BoxKind, Reason> {
    match style.display {
        DisplayMode::Block
        | DisplayMode::FlowRoot
        | DisplayMode::ListItem
        | DisplayMode::Inline
        | DisplayMode::InlineBlock => Ok(BoxKind::Block),
        DisplayMode::Flex | DisplayMode::InlineFlex => Ok(BoxKind::Flex),
        DisplayMode::Grid | DisplayMode::InlineGrid => Ok(BoxKind::Grid),
        DisplayMode::Table | DisplayMode::InlineTable => Ok(BoxKind::Table),
        DisplayMode::Contents => Err(Reason::Contents),
        DisplayMode::None => Err(Reason::Missing),
        _ => Err(Reason::Unsupported),
    }
}

fn flex_widths<'a, 's, 'f, 'c>(
    doc: &'a Document,
    styles: &'s mut Styles<'a>,
    finder: &'f mut LineFinder<'c>,
    cache: &'f mut Cache,
    node: NodeId,
    style_id: u32,
    space: &ConstraintSpace,
    depth: u32,
    run: &'f mut Vec<NodeId>,
) -> Result<IntrinsicSizes, Reason> {
    let style = styles.get(style_id).style.clone();
    let mut nodes = Vec::new();
    let mut item_styles = Vec::new();
    let mut kinds = Vec::new();
    let mut next = doc.links(node).and_then(|links| links.first_child());
    while let Some(child) = next {
        next = doc.links(child).and_then(|links| links.next_sibling);
        if let Some(text) = doc.text(child) {
            if is_collapsible_ws(text, &style) {
                continue;
            }
            return Err(Reason::Flex);
        }
        let Some(el) = doc.element(child) else {
            continue;
        };
        let child_id = styles.of(el).ok_or(Reason::Missing)?;
        let child_style = styles.get(child_id).style.clone();
        if child_style.display == DisplayMode::None || is_oof(&child_style) {
            continue;
        }
        if is_special(el) {
            return Err(special_reason(el));
        }
        let kind = flex_kind(&child_style)?;
        nodes.push(child);
        item_styles.push(child_style);
        kinds.push(kind);
    }
    let container = super::flex::Container {
        style: &style,
        inline: inline_basis(space),
        block: None,
        resolved_limits: None,
        origin: (0.0, 0.0),
        edges: 0.0,
        physical: crate::geometry::PhysicalSize::default(),
        main_reverse: false,
        cross_reverse: false,
    };
    let mut items = FlexItems {
        doc,
        styles,
        finder,
        cache,
        nodes,
        item_styles,
        kinds,
        depth,
        run,
    };
    let (min, max) = container.intrinsic(&mut items, space)?;
    Ok(IntrinsicSizes {
        min_content: min,
        max_content: max,
    })
}

fn compute<'a>(
    doc: &'a Document,
    styles: &mut Styles<'a>,
    finder: &mut LineFinder<'_>,
    cache: &mut Cache,
    node: NodeId,
    space: &ConstraintSpace,
    depth: u32,
    run: &mut Vec<NodeId>,
) -> Result<IntrinsicSizes, Reason> {
    let el = doc.element(node).ok_or(Reason::Unsupported)?;
    let style_id = styles.of(el).ok_or(Reason::Missing)?;
    if has_pseudos(styles, node) || styles.has_first_styles(node) {
        return Err(Reason::Generated);
    }
    if matches!(
        styles.get(style_id).style.display,
        DisplayMode::Flex | DisplayMode::InlineFlex
    ) {
        return flex_widths(
            doc, styles, finder, cache, node, style_id, space, depth, run,
        );
    }
    let (mode, dir, address) = {
        let style = &styles.get(style_id).style;
        if style.writing_mode.is_vertical() {
            return Err(Reason::Vertical);
        }
        if style.is_multicol() {
            return Err(Reason::Multicol);
        }
        if !plain_width(style.width)
            || !plain_width(style.min_width)
            || !plain_width(style.max_width)
        {
            return Err(Reason::Width);
        }
        kind_of(style)?;
        (
            style.writing_mode,
            style.direction,
            styles.get(style_id).address,
        )
    };
    let local_space;
    let space = if space.writing_mode != mode || space.direction != dir {
        local_space = reproject_space(space, mode, dir);
        &local_space
    } else {
        space
    };
    let (kind, basis, pb_inline, pb_block, explicit_block, containment) = {
        let style = &styles.get(style_id).style;
        let kind = kind_of(style)?;
        let basis = inline_basis(space);
        let edges = resolve_edges(style, basis, mode, dir);
        let pb_block = logical_block_extent(&edges);
        (
            kind,
            basis,
            logical_inline_extent(&edges),
            pb_block,
            explicit_block_size(style, space, pb_block, mode),
            style
                .has_inline_size_containment()
                .then(|| style.contain_intrinsic_inline(mode)),
        )
    };
    let mut child_space = space.clone();
    child_space.pct_block =
        intrinsic_block_basis(kind, &styles.get(style_id).style, space, pb_block, mode);
    child_space.definite_block = false;
    child_space.orthogonal = false;
    child_space.ignore_preferred_inline = false;
    let mut accum = IntrinsicAccum::default();
    let (mut has_block, mut has_inline, mut has_atomic) = (false, false, false);
    if let Some(intrinsic) = containment {
        accum.min = intrinsic;
        accum.max = intrinsic;
    } else {
        let mut next = doc.links(node).and_then(|links| links.first_child());
        while let Some(child) = next {
            next = doc.links(child).and_then(|links| links.next_sibling);
            if let Some(text) = doc.text(child) {
                if has_atomic {
                    if is_collapsible_ws(text, &styles.get(style_id).style) {
                        continue;
                    }
                    return Err(Reason::InlineBlock);
                }
                run.push(child);
                has_inline = true;
                continue;
            }
            let Some(el) = doc.element(child) else {
                continue;
            };
            let child_id = styles.of(el).ok_or(Reason::Missing)?;
            let (display, float, oof) = {
                let style = &styles.get(child_id).style;
                (style.display, style.float, is_oof(style))
            };
            if display == DisplayMode::None || oof {
                continue;
            }
            if float != FloatSide::None {
                return Err(Reason::Float);
            }
            if is_special(el) {
                return Err(special_reason(el));
            }
            match display {
                DisplayMode::Inline => {
                    if has_atomic {
                        return Err(Reason::InlineBlock);
                    }
                    check_inline(doc, styles, child)?;
                    run.push(child);
                    has_inline = true;
                }
                DisplayMode::Block
                | DisplayMode::FlowRoot
                | DisplayMode::ListItem
                | DisplayMode::Flex => {
                    if has_atomic {
                        return Err(Reason::InlineBlock);
                    }
                    has_block = true;
                    let block = Block {
                        style: &styles.get(style_id).style,
                        address,
                        basis,
                        mode,
                        dir,
                        child_space: &child_space,
                    };
                    flush_run(doc, finder, &block, run, has_block, &mut accum)?;
                    let intrinsic = widths_at(
                        doc,
                        styles,
                        finder,
                        cache,
                        child,
                        &child_space,
                        depth + 1,
                        run,
                    )?;
                    let style = &styles.get(child_id).style;
                    let child_edges = resolve_edges(style, basis, mode, dir);
                    let outer_pb = logical_inline_extent(&child_edges);
                    let margin = child_edges.logical.margin;
                    let margins = [
                        margin.inline_start.unwrap_or(0.0),
                        margin.inline_end.unwrap_or(0.0),
                    ];
                    let min = intrinsic.min_content.max(0.0) + outer_pb;
                    let max = intrinsic.max_content.max(intrinsic.min_content).max(0.0) + outer_pb;
                    accum.add(
                        style,
                        margins,
                        min,
                        max,
                        beside_floats(BoxKind::Block, style),
                        dir,
                    );
                }
                DisplayMode::InlineBlock => {
                    if has_block || has_inline || has_atomic || !run.is_empty() {
                        return Err(Reason::InlineBlock);
                    }
                    let mut atomic_space = child_space.clone();
                    atomic_space.pct_inline = None;
                    atomic_space.available.inline = f32::INFINITY;
                    let intrinsic = widths_at(
                        doc,
                        styles,
                        finder,
                        cache,
                        child,
                        &atomic_space,
                        depth + 1,
                        run,
                    )?;
                    let style = &styles.get(child_id).style;
                    let child_edges = resolve_edges(style, 0.0, mode, dir);
                    let outer_pb = logical_inline_extent(&child_edges);
                    let margin = child_edges.logical.margin;
                    let outer_m =
                        margin.inline_start.unwrap_or(0.0) + margin.inline_end.unwrap_or(0.0);
                    let min = intrinsic.min_content.max(0.0) + outer_pb + outer_m;
                    let max = intrinsic.max_content.max(intrinsic.min_content).max(0.0)
                        + outer_pb
                        + outer_m;
                    accum.add(
                        style,
                        [0.0, 0.0],
                        min,
                        max,
                        beside_floats(BoxKind::InlineBlock, style),
                        dir,
                    );
                    has_atomic = true;
                    has_inline = true;
                }
                DisplayMode::InlineFlex => return Err(Reason::Flex),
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
        let block = Block {
            style: &styles.get(style_id).style,
            address,
            basis,
            mode,
            dir,
            child_space: &child_space,
        };
        flush_run(doc, finder, &block, run, has_block, &mut accum)?;
    }
    let style = &styles.get(style_id).style;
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
            let inline = ratio_inline_from_block(
                ratio,
                block,
                pb_inline,
                pb_block,
                mode.is_vertical(),
                ratio_border_box(style),
            );
            accum.min = inline;
            accum.max = inline;
        }
    }
    Ok(finalize_intrinsic(
        style,
        space.pct_inline,
        pb_inline,
        accum,
        mode,
        space.ignore_preferred_inline,
    ))
}
