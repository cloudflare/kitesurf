// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Table-part suppression, collapsed border edges and form-control style reads from a Sand style.

use sand::cascade::DocumentStyles;
use sand::computed::{
    BorderCollapse, BorderStyle, ColorRef, DisplayMode, PositionKind, StyleId, StylePool,
    Visibility, WhiteSpaceCollapse,
};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use wave_dom::{Document, NodeId, NodeKind};
use wave_layout::query::RunText;
use wave_layout::style_extract::FontFamilyEntry;
use wave_layout::view::{LayoutView, Piece, ViewItem};
use wave_text::fonts::FontStyle;

use super::{current_color, resolve_color};
use crate::borders_shadows::{BorderStyleKind, CollapsedEdge};
use crate::sand_style::backgrounds::has_background;
use crate::sand_style::borders::{border_style_kind, computed_border_widths};
use crate::sand_style::filters_text::text_run_font;
use crate::style_extract::resolve_element_node;
use crate::{GlyphRunStyle, PaintResourceProvider, Rgba8};

/// Whether a Sand style is a separated-model table part that cannot paint individual borders.
pub fn is_separated_borderless_table_part(pool: &StylePool, style: StyleId) -> bool {
    matches!(
        pool.get(style).display,
        DisplayMode::TableRow
            | DisplayMode::TableRowGroup
            | DisplayMode::TableHeaderGroup
            | DisplayMode::TableFooterGroup
            | DisplayMode::TableColumn
            | DisplayMode::TableColumnGroup
    )
}

/// Whether a Sand style is a table box.
pub fn is_table_style(pool: &StylePool, style: StyleId) -> bool {
    matches!(
        pool.get(style).display,
        DisplayMode::Table | DisplayMode::InlineTable
    )
}

/// Whether a Sand style is a table or collapsed-model cell.
pub fn is_collapsed_table_style(pool: &StylePool, style: StyleId) -> bool {
    matches!(
        pool.get(style).display,
        DisplayMode::Table | DisplayMode::InlineTable | DisplayMode::TableCell
    ) && is_collapsed(pool, style)
}

/// Whether a Sand style is a collapsed-model table part.
pub fn is_collapsed_border_cell_style(pool: &StylePool, style: StyleId) -> bool {
    matches!(
        pool.get(style).display,
        DisplayMode::TableCell
            | DisplayMode::TableRow
            | DisplayMode::TableRowGroup
            | DisplayMode::TableHeaderGroup
            | DisplayMode::TableFooterGroup
            | DisplayMode::TableColumn
            | DisplayMode::TableColumnGroup
    ) && is_collapsed(pool, style)
}

fn is_collapsed(pool: &StylePool, style: StyleId) -> bool {
    let box_ = pool.get(style);
    matches!(
        pool.rare_layout(box_.rare_layout).border_collapse,
        BorderCollapse::Collapse
    )
}

/// Whether a table part or cell must suppress its background and borders.
pub fn should_suppress_empty_table_part(
    doc: &Document,
    view: LayoutView,
    piece: Piece,
    styles: &DocumentStyles,
    style: StyleId,
    collapsed_ancestor: bool,
) -> bool {
    let pool = &styles.pool;
    let box_ = pool.get(style);
    match box_.display {
        DisplayMode::TableColumn | DisplayMode::TableColumnGroup => true,
        DisplayMode::TableRow
        | DisplayMode::TableRowGroup
        | DisplayMode::TableHeaderGroup
        | DisplayMode::TableFooterGroup => !table_part_has_cell_fragment(doc, view, piece, styles),
        DisplayMode::TableCell => {
            let collapse = pool.rare_layout(box_.rare_layout).border_collapse;
            let empty_hidden = matches!(
                pool.ext_value(box_.ext, PropertyId::EmptyCells),
                Some(ExtValue::Keyword("hide"))
            );
            if collapsed_ancestor || !matches!(collapse, BorderCollapse::Separate) || !empty_hidden
            {
                return false;
            }
            is_empty_table_cell(doc, view, piece, styles)
        }
        _ => false,
    }
}

fn table_part_has_cell_fragment(
    _doc: &Document,
    view: LayoutView,
    root: Piece,
    styles: &DocumentStyles,
) -> bool {
    let mut stack: Vec<Piece> = view.children(root).collect();
    while let Some(child) = stack.pop() {
        let is_container = view.node(child).is_some_and(|node| {
            is_separated_borderless_table_part(
                &styles.pool,
                styles.style_for(node.index() as usize),
            )
        });
        if is_container {
            stack.extend(view.children(child));
        } else {
            return true;
        }
    }
    false
}

fn is_empty_table_cell(
    doc: &Document,
    view: LayoutView,
    piece: Piece,
    styles: &DocumentStyles,
) -> bool {
    if cell_has_visible_line_content(doc, view, piece, styles) {
        return false;
    }
    if cell_has_visible_child_fragment(doc, view, piece, styles) {
        return false;
    }
    if let Some(cell_node) = view.node(piece) {
        if cell_dom_has_visible_content(doc, cell_node, styles) {
            return false;
        }
    }
    true
}

fn style_visible(pool: &StylePool, style: StyleId) -> bool {
    pool.paint(pool.get(style).paint).visibility == Visibility::Visible
}

fn is_abs_positioned(pool: &StylePool, style: StyleId) -> bool {
    matches!(
        pool.get(style).position,
        PositionKind::Absolute | PositionKind::Fixed
    )
}

fn element_visibility_visible(doc: &Document, node: NodeId, styles: &DocumentStyles) -> bool {
    resolve_element_node(doc, node)
        .is_none_or(|owner| style_visible(&styles.pool, styles.style_for(owner.index() as usize)))
}

fn text_is_non_empty_for_empty_cells(text: &str, collapse: WhiteSpaceCollapse) -> bool {
    let skip: &[char] = match collapse {
        WhiteSpaceCollapse::Preserve
        | WhiteSpaceCollapse::BreakSpaces
        | WhiteSpaceCollapse::PreserveSpaces => return !text.is_empty(),
        WhiteSpaceCollapse::PreserveBreaks => &[' ', '\t', '\r', '\x0C'],
        WhiteSpaceCollapse::Collapse => &[' ', '\t', '\n', '\r', '\x0C'],
    };
    text.chars().any(|ch| !skip.contains(&ch))
}

fn text_node_is_visible_non_empty(
    doc: &Document,
    text_node: NodeId,
    range: Option<(usize, usize)>,
    styles: &DocumentStyles,
) -> bool {
    let Some(owner) = resolve_element_node(doc, text_node) else {
        return false;
    };
    let style = styles.style_for(owner.index() as usize);
    if !style_visible(&styles.pool, style) {
        return false;
    }
    let Some(full) = doc.text(text_node) else {
        return false;
    };
    let collapse = WhiteSpaceCollapse::from_flags(styles.pool.get(style).flags);
    let text = range.and_then(|_| RunText::of_node(doc, text_node));
    let part = text.as_ref().zip(range);
    let part = part.and_then(|(text, (start, end))| text.text().get(start..end));
    text_is_non_empty_for_empty_cells(part.unwrap_or(full), collapse)
}

fn line_item_is_visible_content(doc: &Document, item: ViewItem, styles: &DocumentStyles) -> bool {
    match item {
        ViewItem::TextRun {
            node,
            glyph_len,
            source_start,
            source_end,
            ..
        } => {
            if glyph_len == 0 {
                return false;
            }
            let range = Some((source_start as usize, source_end as usize));
            match node {
                Some(node) if doc.text(node).is_some() => {
                    text_node_is_visible_non_empty(doc, node, range, styles)
                }
                Some(node) => element_visibility_visible(doc, node, styles),
                None => true,
            }
        }
        ViewItem::Decoration { node, .. } => {
            node.is_none_or(|node| element_visibility_visible(doc, node, styles))
        }
        ViewItem::Atomic { .. } => false,
    }
}

fn cell_has_visible_line_content(
    doc: &Document,
    view: LayoutView,
    piece: Piece,
    styles: &DocumentStyles,
) -> bool {
    view.lines(piece).any(|line| {
        line.items()
            .any(|item| line_item_is_visible_content(doc, item, styles))
    })
}

fn cell_has_visible_child_fragment(
    doc: &Document,
    view: LayoutView,
    root: Piece,
    styles: &DocumentStyles,
) -> bool {
    let mut stack: Vec<Piece> = view.children(root).collect();
    while let Some(child) = stack.pop() {
        let Some(node) = view.node(child) else {
            if cell_has_visible_line_content(doc, view, child, styles) {
                return true;
            }
            stack.extend(view.children(child));
            continue;
        };
        if is_abs_positioned(&styles.pool, styles.style_for(node.index() as usize)) {
            continue;
        }
        if !view.visibility_hidden(child) && element_visibility_visible(doc, node, styles) {
            return true;
        }
        stack.extend(view.children(child));
    }
    false
}

fn cell_dom_has_visible_content(doc: &Document, cell: NodeId, styles: &DocumentStyles) -> bool {
    let mut stack: Vec<NodeId> = doc.children(cell);
    while let Some(id) = stack.pop() {
        let Some(links) = doc.links(id) else {
            continue;
        };
        match links.kind {
            NodeKind::Text if text_node_is_visible_non_empty(doc, id, None, styles) => return true,
            NodeKind::Element if check_cell_element_child(doc, id, &mut stack, styles) => {
                return true;
            }
            _ => {}
        }
    }
    false
}

fn check_cell_element_child(
    doc: &Document,
    node: NodeId,
    stack: &mut Vec<NodeId>,
    styles: &DocumentStyles,
) -> bool {
    let style = styles.style_for(node.index() as usize);
    let box_ = styles.pool.get(style);
    if box_.display == DisplayMode::None || is_abs_positioned(&styles.pool, style) {
        return false;
    }
    if box_.display == DisplayMode::Contents || !style_visible(&styles.pool, style) {
        stack.extend(doc.children(node));
        return false;
    }
    true
}

/// Collapsed-model border edges of a Sand style, in top, right, bottom, left order.
pub(crate) fn border_edges_from_cv(pool: &StylePool, style: StyleId) -> [CollapsedEdge; 4] {
    let box_ = pool.get(style);
    let paint = pool.paint(box_.paint);
    std::array::from_fn(|index| {
        collapsed_edge_from_side(
            pool,
            style,
            box_.border_width[index],
            paint.border_style[index],
            paint.border_color[index],
            index as u8,
        )
    })
}

fn collapsed_edge_from_side(
    pool: &StylePool,
    style: StyleId,
    width: f32,
    border_style: BorderStyle,
    color: ColorRef,
    side: u8,
) -> CollapsedEdge {
    if border_style == BorderStyle::Hidden {
        return CollapsedEdge {
            width: 0.0,
            style: BorderStyleKind::None,
            hidden: true,
            color: Rgba8::TRANSPARENT,
            side,
        };
    }
    let kind = border_style_kind(border_style);
    if kind == BorderStyleKind::None {
        return CollapsedEdge {
            width: 0.0,
            style: BorderStyleKind::None,
            hidden: false,
            color: Rgba8::TRANSPARENT,
            side,
        };
    }
    CollapsedEdge {
        width: width.max(0.0),
        style: kind,
        hidden: false,
        color: resolve_color(pool, style, color),
        side,
    }
}

/// Whether a Sand form control style paints its native box.
pub fn draws_native_box(pool: &StylePool, style: Option<StyleId>) -> bool {
    let Some(style) = style else {
        return false;
    };
    let borders = computed_border_widths(pool, style);
    let has_author_box = has_background(pool, style)
        || borders.top > 0.0
        || borders.right > 0.0
        || borders.bottom > 0.0
        || borders.left > 0.0;
    if has_author_box {
        return false;
    }
    let appearance = pool.ext_value(pool.get(style).ext, PropertyId::Appearance);
    !matches!(
        appearance,
        None | Some(ExtValue::Keyword("none")) | Some(ExtValue::Keyword("base-select"))
    )
}

/// Text color of a Sand form control style.
pub fn control_text_color(pool: &StylePool, style: Option<StyleId>) -> Rgba8 {
    style.map_or(Rgba8::BLACK, |style| {
        resolve_color(pool, style, current_color(pool, style))
    })
}

/// Glyph run style of text painted with a Sand style, with its resolved `font_families`.
pub fn glyph_run_style(
    provider: Option<&dyn PaintResourceProvider>,
    pool: &StylePool,
    style: StyleId,
    font_families: &[FontFamilyEntry],
) -> GlyphRunStyle {
    let (weight, font_style, stretch) = text_run_font(pool, style);
    let italic = font_style != FontStyle::Normal;
    let synthetic_oblique = italic
        && provider.is_some_and(|provider| {
            provider.synthetic_oblique(font_families, weight, font_style, stretch)
        });
    GlyphRunStyle {
        weight,
        italic,
        synthetic_oblique,
    }
}

#[cfg(test)]
mod tests;
