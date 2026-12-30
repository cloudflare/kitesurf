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
        ("<table><colgroup></colgroup></table>", "colgroup"),
        (
            "<table><tr style=\"visibility: collapse\"><td></td></tr></table>",
            "tr",
        ),
        ("<table dir=\"rtl\"><tr><td></td></tr></table>", "td"),
        (
            "<table><tr><td><table><tr><td></td></tr></table></td></tr></table>",
            "td",
        ),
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
        let expected = bs::table_borders::border_edges_from_cv(&cv);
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
        let label = css;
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
