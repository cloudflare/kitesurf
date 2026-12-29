// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Replaced content, form controls and main-walk reads from a Sand computed style.

use sand::computed::{
    BorderCollapse, Direction as SandDirection, DisplayMode, LengthPct, StyleId, StylePool,
    Visibility,
};
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use wave_dom::NodeId;
use wave_layout::geometry::PhysicalRect;

use super::resolve_length;
use crate::effects_replaced::ObjectFit;
use crate::{ClipShape, PaintPartKind, PaintSink};

/// Whether `style` computes a visibility other than `visible`.
pub fn visibility_hidden(pool: &StylePool, style: StyleId) -> bool {
    !matches!(
        pool.paint(pool.get(style).paint).visibility,
        Visibility::Visible
    )
}

/// Whether `style` is a table cell.
pub fn is_table_cell_style(pool: &StylePool, style: StyleId) -> bool {
    matches!(pool.get(style).display, DisplayMode::TableCell)
}

/// Whether `style` has a non-empty `box-shadow` list.
pub fn has_box_shadow(pool: &StylePool, style: StyleId) -> bool {
    let box_ = pool.get(style);
    let effects = pool.effects(pool.paint(box_.paint).effects);
    !effects.box_shadows.is_empty()
}

/// Whether `style` is a separated-model table row or row group.
pub fn is_separated_table_part(pool: &StylePool, style: StyleId) -> bool {
    let box_ = pool.get(style);
    let is_row = matches!(
        box_.display,
        DisplayMode::TableRow
            | DisplayMode::TableRowGroup
            | DisplayMode::TableHeaderGroup
            | DisplayMode::TableFooterGroup
    );
    is_row
        && matches!(
            pool.rare_layout(box_.rare_layout).border_collapse,
            BorderCollapse::Separate
        )
}

/// Whether `style` has right-to-left direction.
pub fn is_rtl(pool: &StylePool, style: StyleId) -> bool {
    matches!(pool.get(style).direction, SandDirection::Rtl)
}

/// Whether `style` computes `appearance: none`; `None` style has no author appearance.
pub fn appearance_is_none(pool: &StylePool, style: Option<StyleId>) -> bool {
    let Some(style) = style else {
        return false;
    };
    matches!(
        pool.ext_value(pool.get(style).ext, PropertyId::Appearance),
        None | Some(ExtValue::Keyword("none"))
    )
}

/// Default `object-position` of 50% 50%.
pub fn default_object_position() -> [LengthPct; 2] {
    [LengthPct::Pct(50.0), LengthPct::Pct(50.0)]
}

/// `object-position` of `style`, or 50% 50% when absent or not two lengths.
pub fn extract_object_position(pool: &StylePool, style: StyleId) -> [LengthPct; 2] {
    let box_ = pool.get(style);
    match pool.ext_value(box_.ext, PropertyId::ObjectPosition) {
        Some(ExtValue::List { items, .. }) => match items.as_ref() {
            [ExtValue::LengthPct(x), ExtValue::LengthPct(y)] => [*x, *y],
            _ => default_object_position(),
        },
        _ => default_object_position(),
    }
}

fn resolve_object_axis(pool: &StylePool, position: LengthPct, basis: f32) -> f32 {
    let value = resolve_length(pool, position, basis);
    if value.is_finite() {
        value
    } else {
        basis * 0.5
    }
}

/// Object rect for `object-fit` and `object-position` inside `content_box`.
#[must_use]
pub fn compute_object_fit_rect_with_position(
    pool: &StylePool,
    content_box: PhysicalRect,
    natural_w: f32,
    natural_h: f32,
    fit: ObjectFit,
    object_position: [LengthPct; 2],
) -> PhysicalRect {
    if !natural_w.is_finite() || !natural_h.is_finite() || natural_w <= 0.0 || natural_h <= 0.0 {
        return content_box;
    }
    let scale_x = content_box.width / natural_w;
    let scale_y = content_box.height / natural_h;
    let contain_scale = scale_x.min(scale_y);
    let scale = match fit {
        ObjectFit::Fill => 0.0,
        ObjectFit::Contain => contain_scale,
        ObjectFit::Cover => scale_x.max(scale_y),
        ObjectFit::None => 1.0,
        ObjectFit::ScaleDown => contain_scale.min(1.0),
    };
    let (width, height) = match fit {
        ObjectFit::Fill => (content_box.width, content_box.height),
        _ => (natural_w * scale, natural_h * scale),
    };
    let free_x = content_box.width - width;
    let free_y = content_box.height - height;
    PhysicalRect {
        x: content_box.x + resolve_object_axis(pool, object_position[0], free_x),
        y: content_box.y + resolve_object_axis(pool, object_position[1], free_y),
        width,
        height,
    }
}

/// Object rect for `object-fit` with the default `object-position`.
#[must_use]
pub fn compute_object_fit_rect(
    pool: &StylePool,
    content_box: PhysicalRect,
    natural_w: f32,
    natural_h: f32,
    fit: ObjectFit,
) -> PhysicalRect {
    compute_object_fit_rect_with_position(
        pool,
        content_box,
        natural_w,
        natural_h,
        fit,
        default_object_position(),
    )
}

fn rect_overflows(rect: PhysicalRect, bounds: PhysicalRect) -> bool {
    rect.x < bounds.x
        || rect.y < bounds.y
        || rect.x + rect.width > bounds.x + bounds.width
        || rect.y + rect.height > bounds.y + bounds.height
}

/// Paint a replaced image with `object-fit` and `object-position` geometry.
#[allow(clippy::too_many_arguments)]
pub fn paint_replaced_image_with_position<S: PaintSink>(
    pool: &StylePool,
    sink: &mut S,
    node: Option<NodeId>,
    content_box: PhysicalRect,
    natural_w: f32,
    natural_h: f32,
    fit: ObjectFit,
    object_position: [LengthPct; 2],
    image_hash: u64,
) {
    let dest_rect = compute_object_fit_rect_with_position(
        pool,
        content_box,
        natural_w,
        natural_h,
        fit,
        object_position,
    );
    let needs_clip =
        matches!(fit, ObjectFit::Cover | ObjectFit::None) && rect_overflows(dest_rect, content_box);
    if needs_clip {
        sink.push_clip(ClipShape::Rect(content_box));
    }
    if let Some(node) = node {
        sink.begin_part(node, PaintPartKind::Image);
    }
    sink.draw_image_ref(dest_rect, image_hash);
    if node.is_some() {
        sink.end_part();
    }
    if needs_clip {
        sink.pop_clip();
    }
}

/// Paint a replaced image with `object-fit` and the default `object-position`.
pub fn paint_replaced_image<S: PaintSink>(
    pool: &StylePool,
    sink: &mut S,
    node: Option<NodeId>,
    content_box: PhysicalRect,
    natural_w: f32,
    natural_h: f32,
    fit: ObjectFit,
    image_hash: u64,
) {
    paint_replaced_image_with_position(
        pool,
        sink,
        node,
        content_box,
        natural_w,
        natural_h,
        fit,
        default_object_position(),
        image_hash,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects_replaced;
    use crate::style_extract;
    use sand::cascade::DocumentStyles;
    use style::properties::ComputedValues;
    use style::servo_arc::Arc as ServoArc;
    use style::values::computed::{
        Appearance, BorderCollapse as StyloCollapse, DirectionProperty, Display,
        Length as StyloLength, Visibility as StyloVisibility,
    };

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
    fn predicates_match_stylo() {
        let cases = [
            ("<div></div>", "div"),
            ("<div style='visibility: hidden'></div>", "div"),
            ("<div style='visibility: collapse'></div>", "div"),
            ("<div style='box-shadow: 1px 2px red'></div>", "div"),
            ("<div style='box-shadow: none'></div>", "div"),
            ("<div style='direction: rtl'></div>", "div"),
            ("<input>", "input"),
            ("<input style='appearance: none'>", "input"),
            ("<table><tr><td>x</td></tr></table>", "td"),
            ("<table><tr><td>x</td></tr></table>", "tr"),
            (
                "<table style='border-collapse: collapse'><tr><td>x</td></tr></table>",
                "tr",
            ),
            (
                "<table style='border-collapse: collapse'><tr><td>x</td></tr></table>",
                "td",
            ),
            ("<table><colgroup><col></colgroup></table>", "col"),
        ];
        for (html, selector) in cases {
            let (styles, style, cv) = styled(html, selector);
            let pool = &styles.pool;
            let label = format!("{html} {selector}");
            assert_eq!(
                visibility_hidden(pool, style),
                !matches!(cv.get_inherited_box().visibility, StyloVisibility::Visible),
                "{label}"
            );
            assert_eq!(
                is_table_cell_style(pool, style),
                matches!(*cv.get_box().get_display(), Display::TableCell),
                "{label}"
            );
            assert_eq!(
                has_box_shadow(pool, style),
                !cv.get_effects().box_shadow.0.is_empty(),
                "{label}"
            );
            let is_row = matches!(
                *cv.get_box().get_display(),
                Display::TableRow
                    | Display::TableRowGroup
                    | Display::TableHeaderGroup
                    | Display::TableFooterGroup
            );
            let separate = matches!(
                cv.get_inherited_table().border_collapse,
                StyloCollapse::Separate
            );
            assert_eq!(
                is_separated_table_part(pool, style),
                is_row && separate,
                "{label}"
            );
            assert_eq!(
                is_rtl(pool, style),
                matches!(
                    *cv.get_inherited_box().get_direction(),
                    DirectionProperty::Rtl
                ),
                "{label}"
            );
            assert_eq!(
                appearance_is_none(pool, Some(style)),
                matches!(cv.get_box().appearance, Appearance::None),
                "{label}"
            );
        }
        let (styles, _, _) = styled("<div></div>", "div");
        assert!(!appearance_is_none(&styles.pool, None));
    }

    #[test]
    fn object_position_matches_stylo() {
        let basis = 100.0;
        let (styles, _, _) = styled("<div></div>", "div");
        let defaults = default_object_position();
        let expected = effects_replaced::default_object_position();
        for axis in 0..2 {
            let actual = resolve_length(&styles.pool, defaults[axis], basis);
            let expected = expected[axis].resolve(StyloLength::new(basis)).px();
            assert!((actual - expected).abs() <= 1e-3, "default axis {axis}");
        }
        let cases = [
            "",
            "object-position: 10px 20px;",
            "object-position: 25% 75%;",
            "object-position: right bottom;",
            "object-position: calc(10px + 5%) -3px;",
            "object-position: center;",
        ];
        for css in cases {
            let html = format!("<img style=\"{css}\">");
            let (styles, style, cv) = styled(&html, "img");
            let pool = &styles.pool;
            let actual = extract_object_position(pool, style);
            let expected = style_extract::extract_object_position(&cv);
            for axis in 0..2 {
                let a = resolve_length(pool, actual[axis], basis);
                let e = expected[axis].resolve(StyloLength::new(basis)).px();
                assert!((a - e).abs() <= 1e-3, "{css} axis {axis}: {a} != {e}");
            }
        }
    }

    #[test]
    fn object_fit_rect_matches_stylo() {
        let rect = PhysicalRect {
            x: 10.0,
            y: 20.0,
            width: 200.0,
            height: 100.0,
        };
        let fits = [
            (ObjectFit::Fill, "fill"),
            (ObjectFit::Contain, "contain"),
            (ObjectFit::Cover, "cover"),
            (ObjectFit::None, "none"),
            (ObjectFit::ScaleDown, "scale-down"),
        ];
        let positions = [
            "",
            "object-position: 10px 20px;",
            "object-position: 25% 75%;",
        ];
        for (fit, fit_css) in fits {
            let html = format!("<img style=\"object-fit: {fit_css}\">");
            let (styles, _, _) = styled(&html, "img");
            let actual = compute_object_fit_rect(&styles.pool, rect, 40.0, 60.0, fit);
            let expected = effects_replaced::compute_object_fit_rect(rect, 40.0, 60.0, fit);
            assert_rect_close(actual, expected, fit_css, "default");
            for position in positions {
                let html = format!("<img style=\"object-fit: {fit_css}; {position}\">");
                let (styles, style, cv) = styled(&html, "img");
                let pool = &styles.pool;
                let actual = compute_object_fit_rect_with_position(
                    pool,
                    rect,
                    40.0,
                    60.0,
                    fit,
                    extract_object_position(pool, style),
                );
                let expected = effects_replaced::compute_object_fit_rect_with_position(
                    rect,
                    40.0,
                    60.0,
                    fit,
                    style_extract::extract_object_position(&cv),
                );
                assert_rect_close(actual, expected, fit_css, position);
            }
        }
    }

    fn assert_rect_close(actual: PhysicalRect, expected: PhysicalRect, fit: &str, position: &str) {
        let close = |a: f32, b: f32| (a - b).abs() <= 1e-3;
        assert!(
            close(actual.x, expected.x)
                && close(actual.y, expected.y)
                && close(actual.width, expected.width)
                && close(actual.height, expected.height),
            "{fit} {position}: {actual:?} != {expected:?}"
        );
    }
}
