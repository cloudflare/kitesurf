use super::*;
use crate::effects_replaced;
use crate::style_extract;
use sand::cascade::DocumentStyles;
use style::properties::ComputedValues;
use style::servo_arc::Arc as ServoArc;
use style::values::computed::{
    Appearance, BorderCollapse as StyloCollapse, DirectionProperty, Display, Length as StyloLength,
    Visibility as StyloVisibility,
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
