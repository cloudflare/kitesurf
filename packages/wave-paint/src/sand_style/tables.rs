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
    doc: &Document,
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
pub fn border_edges_from_cv(pool: &StylePool, style: StyleId) -> [CollapsedEdge; 4] {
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
mod tests {
    use super::*;
    use crate::borders_shadows as bs;
    use sand::cascade::DocumentStyles;
    use style::properties::ComputedValues;
    use style::servo_arc::Arc as ServoArc;

    fn styled(html: &str, selector: &str) -> (DocumentStyles, StyleId, ServoArc<ComputedValues>) {
        let (doc, styles) = wave_dom::sand_dom::styled_by_both(html);
        let node = doc
            .query_selector(doc.root(), selector)
            .expect("selector")
            .expect("node");
        let cv = doc.computed_style(node).expect("stylo style");
        let style = styles.style_for(node.index() as usize);
        (styles, style, cv)
    }

    #[test]
    fn table_part_predicates_match_stylo() {
        let cases = [
            ("<div></div>", "div"),
            ("<table></table>", "table"),
            ("<table style=\"display: inline-table\"></table>", "table"),
            ("<table><tr><td></td></tr></table>", "tr"),
            ("<table><tbody><tr><td></td></tr></tbody></table>", "tbody"),
            ("<table><tr><td></td></tr></table>", "td"),
            (
                "<table style=\"border-collapse: collapse\"><tr><td></td></tr></table>",
                "table",
            ),
            (
                "<table style=\"border-collapse: collapse\"><tr><td></td></tr></table>",
                "tr",
            ),
            (
                "<table style=\"border-collapse: collapse\"><tr><td></td></tr></table>",
                "td",
            ),
            ("<table><colgroup><col></colgroup></table>", "col"),
        ];
        for (html, selector) in cases {
            let (styles, style, cv) = styled(html, selector);
            let pool = &styles.pool;
            let label = format!("{html} {selector}");
            assert_eq!(
                is_separated_borderless_table_part(pool, style),
                bs::is_separated_borderless_table_part(&cv),
                "{label}"
            );
            assert_eq!(
                is_table_style(pool, style),
                bs::is_table_style(&cv),
                "{label}"
            );
            assert_eq!(
                is_collapsed_table_style(pool, style),
                bs::is_collapsed_table_style(&cv),
                "{label}"
            );
            assert_eq!(
                is_collapsed_border_cell_style(pool, style),
                bs::is_collapsed_border_cell_style(&cv),
                "{label}"
            );
        }
    }

    #[test]
    fn border_edges_match_stylo() {
        let cases = [
            "",
            "border: 2px solid red;",
            "border: 1px hidden blue;",
            "border-style: solid none dashed double; border-width: 2px 4px 6px 8px;",
            "color: rgb(1, 2, 3); border: 3px solid currentcolor;",
            "border: 0px solid red;",
            "border-top: 2px groove #0f0; border-left: 5px inset currentcolor;",
        ];
        for css in cases {
            let html = format!("<div style=\"{css}\"></div>");
            let (styles, style, cv) = styled(&html, "div");
            let actual = border_edges_from_cv(&styles.pool, style);
            let expected = bs::border_edges_from_cv(&cv);
            for (index, (a, e)) in actual.iter().zip(expected.iter()).enumerate() {
                let label = format!("{css} side {index}");
                assert_eq!(a.side, e.side, "{label}");
                assert_eq!(a.hidden, e.hidden, "{label}");
                assert_eq!(a.style, e.style, "{label}");
                assert_eq!(a.color, e.color, "{label}");
                assert!(
                    (a.width - e.width).abs() <= 1e-3,
                    "{label}: {} != {}",
                    a.width,
                    e.width
                );
            }
        }
    }

    #[test]
    fn text_field_style_reads_match_stylo() {
        let (absent, _, _) = styled("<input>", "input");
        assert!(!draws_native_box(&absent.pool, None));
        assert_eq!(control_text_color(&absent.pool, None), Rgba8::BLACK);
        let cases = [
            "",
            "color: rgb(1, 2, 3);",
            "border: 1px solid red;",
            "background: white;",
            "appearance: none;",
            "appearance: auto;",
            "font-style: italic; font-weight: 700;",
            "color: blue; caret-color: red;",
        ];
        for css in cases {
            let html = format!("<input style=\"{css}\">");
            let (styles, style, cv) = styled(&html, "input");
            let pool = &styles.pool;
            let label = format!("{css}");
            assert_eq!(
                draws_native_box(pool, Some(style)),
                crate::draws_native_box(Some(&cv)),
                "{label}"
            );
            assert_eq!(
                control_text_color(pool, Some(style)),
                crate::control_text_color(Some(&cv)),
                "{label}"
            );
            let actual = glyph_run_style(None, pool, style, &[]);
            let expected = crate::backgrounds_text::glyph_run_style(None, &cv);
            assert_eq!(actual.weight, expected.weight, "{label}");
            assert_eq!(actual.italic, expected.italic, "{label}");
            assert_eq!(
                actual.synthetic_oblique, expected.synthetic_oblique,
                "{label}"
            );
        }
    }

    #[test]
    fn empty_table_part_suppression_matches_stylo() {
        macro_rules! hide {
            () => {
                r#"<table style="empty-cells: hide"><tr><td>"#
            };
        }
        let cases = [
            ("<table><tr></tr></table>", "tr"),
            ("<table><tr><td></td></tr></table>", "tr"),
            ("<table><tr><td></td></tr></table>", "td"),
            (concat!(hide!(), "</td></tr></table>"), "td"),
            (concat!(hide!(), " </td></tr></table>"), "td"),
            (concat!(hide!(), "x</td></tr></table>"), "td"),
            (concat!(hide!(), "<span></span></td></tr></table>"), "td"),
            (
                concat!(
                    hide!(),
                    "<div style=\"position:absolute\"></div></td></tr></table>"
                ),
                "td",
            ),
            (
                concat!(
                    hide!(),
                    "<div style=\"display:contents\">x</div></td></tr></table>"
                ),
                "td",
            ),
            (
                concat!(
                    hide!(),
                    "<span style=\"white-space:pre\"> </span></td></tr></table>"
                ),
                "td",
            ),
        ];
        let check = |html: &str, selector: &str| {
            let (doc, styles) = wave_dom::sand_dom::styled_by_both(html);
            let mut text = wave_text::TextContext::new();
            let mut layout = wave_layout::LayoutEngine::new();
            layout.layout_document(&doc, &mut text);
            let view = wave_layout::view::LayoutView::for_paint(layout.fragments());
            let node = doc
                .query_selector(doc.root(), selector)
                .expect("selector")
                .expect("node");
            let piece = view.first_piece(node).expect("piece");
            let cv = doc.computed_style(node).expect("stylo style");
            let style = styles.style_for(node.index() as usize);
            let label = format!("{html} {selector}");
            let expected = bs::should_suppress_empty_table_part(&doc, view, piece, &cv, false);
            let actual = should_suppress_empty_table_part(&doc, view, piece, &styles, style, false);
            assert_eq!(actual, expected, "{label}");
        };
        for (html, selector) in cases {
            check(html, selector);
        }
        let contents = [
            "<b style=\"visibility:hidden\">x</b>",
            "<div style=\"float:left\"></div>",
            "<img>",
            "<table><tr><td></td></tr></table>",
        ];
        for content in contents {
            check(&format!("{}{content}</td></tr></table>", hide!()), "td");
        }
    }
}
