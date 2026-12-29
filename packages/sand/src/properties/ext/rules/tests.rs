use super::*;
use crate::properties::ext::check_cases;

#[test]
fn rule_longhands_match_chromium() {
    let cases = [
        ("column-rule-color", "red", Some("rgb(255, 0, 0)")),
        ("column-rule-color", "blue", Some("rgb(0, 0, 255)")),
        ("column-rule-color", "rgb(1, 2, 3)", Some("rgb(1, 2, 3)")),
        ("column-rule-color", "currentColor", Some("currentcolor")),
        (
            "column-rule-color",
            "red, blue",
            Some("rgb(255, 0, 0), rgb(0, 0, 255)"),
        ),
        (
            "column-rule-color",
            "repeat(2, red)",
            Some("repeat(2, rgb(255, 0, 0))"),
        ),
        (
            "column-rule-color",
            "repeat(calc(2), red)",
            Some("repeat(2, rgb(255, 0, 0))"),
        ),
        (
            "column-rule-color",
            "repeat(auto, red)",
            Some("repeat(auto, rgb(255, 0, 0))"),
        ),
        (
            "column-rule-color",
            "repeat(2, red, blue)",
            Some("repeat(2, rgb(255, 0, 0), rgb(0, 0, 255))"),
        ),
        (
            "column-rule-color",
            "red, repeat(2, blue)",
            Some("rgb(255, 0, 0), repeat(2, rgb(0, 0, 255))"),
        ),
        (
            "column-rule-color",
            "repeat(2, red), repeat(auto, blue)",
            Some("repeat(2, rgb(255, 0, 0)), repeat(auto, rgb(0, 0, 255))"),
        ),
        ("column-rule-color", "red blue", None),
        ("column-rule-color", "red, blue green", None),
        ("column-rule-color", "repeat(0, red)", None),
        ("column-rule-color", "repeat(-1, red)", None),
        ("column-rule-color", "repeat(2.5, red)", None),
        ("column-rule-color", "repeat(2, red) repeat(2, blue)", None),
        (
            "column-rule-color",
            "repeat(auto, red), repeat(auto, blue)",
            None,
        ),
        ("column-rule-color", "repeat(2, repeat(2, red))", None),
        ("column-rule-color", "repeat(2,)", None),
        ("column-rule-color", "notacolor", None),
        ("column-rule-color", "10px", None),
        ("column-rule-style", "hidden", Some("hidden")),
        ("column-rule-style", "dashed", Some("dashed")),
        ("column-rule-style", "double", Some("double")),
        ("column-rule-style", "inset", Some("inset")),
        ("column-rule-style", "solid, dashed", Some("solid, dashed")),
        (
            "column-rule-style",
            "repeat(2, solid)",
            Some("repeat(2, solid)"),
        ),
        ("column-rule-style", "solid dotted", None),
        ("column-rule-style", "bold", None),
        ("column-rule-width", "thin", Some("1px")),
        ("column-rule-width", "medium", Some("3px")),
        ("column-rule-width", "thick", Some("5px")),
        ("column-rule-width", "0", Some("0px")),
        ("column-rule-width", "10px", Some("10px")),
        ("column-rule-width", "2em", Some("32px")),
        ("column-rule-width", "calc(10px - 20px)", Some("0px")),
        ("column-rule-width", "0.5px", Some("1px")),
        ("column-rule-width", "10.5px", Some("10px")),
        ("column-rule-width", "thin, 2px", Some("1px, 2px")),
        (
            "column-rule-width",
            "repeat(auto, thin)",
            Some("repeat(auto, 1px)"),
        ),
        (
            "column-rule-width",
            "repeat(2, 1px, 2px)",
            Some("repeat(2, 1px, 2px)"),
        ),
        ("column-rule-width", "1px 2px", None),
        ("column-rule-width", "repeat(2, thin medium)", None),
        ("column-rule-width", "-1px", None),
        ("column-rule-width", "10", None),
        ("column-rule-break", "normal", Some("normal")),
        ("column-rule-break", "none", Some("none")),
        ("column-rule-break", "intersection", Some("intersection")),
        ("column-rule-break", "none intersection", None),
        ("column-rule-visibility-items", "normal", Some("normal")),
        ("column-rule-visibility-items", "all", Some("all")),
        ("column-rule-visibility-items", "around", Some("around")),
        ("column-rule-visibility-items", "between", Some("between")),
        ("column-rule-visibility-items", "around between", None),
        ("column-rule-inset-cap-start", "1px", Some("1px")),
        ("column-rule-inset-cap-start", "10%", Some("10%")),
        ("column-rule-inset-cap-start", "-1px", Some("-1px")),
        (
            "column-rule-inset-cap-start",
            "overlap-join",
            Some("overlap-join"),
        ),
        (
            "column-rule-inset-cap-start",
            "calc(1px + 2%)",
            Some("calc(2% + 1px)"),
        ),
        ("column-rule-inset-cap-start", "1px 2px", None),
        ("column-rule-inset-cap-start", "repeat(2, 1px)", None),
        ("column-rule-inset-cap-start", "auto", None),
        (
            "row-rule-color",
            "red, blue",
            Some("rgb(255, 0, 0), rgb(0, 0, 255)"),
        ),
        (
            "row-rule-color",
            "repeat(2, red)",
            Some("repeat(2, rgb(255, 0, 0))"),
        ),
        ("row-rule-color", "currentcolor", Some("currentcolor")),
        ("row-rule-style", "solid, dashed", Some("solid, dashed")),
        ("row-rule-style", "solid dashed", None),
        ("row-rule-width", "thin", Some("1px")),
        ("row-rule-width", "thin, 2px", Some("1px, 2px")),
        ("row-rule-width", "-1px", None),
        ("row-rule-break", "intersection", Some("intersection")),
        ("row-rule-break", "bogus", None),
        ("row-rule-visibility-items", "between", Some("between")),
        ("row-rule-visibility-items", "none", None),
        (
            "row-rule-inset-junction-end",
            "overlap-join",
            Some("overlap-join"),
        ),
        ("row-rule-inset-junction-end", "5%", Some("5%")),
        ("row-rule-inset-junction-end", "1px 2px", None),
        (
            "column-rule-inset-junction-start",
            "calc(1px + 2%)",
            Some("calc(2% + 1px)"),
        ),
        ("row-rule-break", "normal", Some("normal")),
        ("row-rule-visibility-items", "all", Some("all")),
        ("row-rule-inset-cap-end", "1px 2px", None),
        ("row-rule-width", "repeat(2, 1px)", Some("repeat(2, 1px)")),
        ("rule-overlap", "row-over-column", Some("row-over-column")),
        ("rule-overlap", "column-over-row", Some("column-over-row")),
        ("rule-overlap", "auto", None),
    ];
    check_cases(ROWS, &cases);
}

#[test]
fn column_rule_width_snapping_stays_finite() {
    use crate::properties::ext::{render_text, row};
    use crate::properties::PropertyId;
    let row = row(PropertyId::ColumnRuleWidth).expect("row");
    let text = render_text(row, "1e38px").expect("finite width");
    let value = text
        .strip_suffix("px")
        .and_then(crate::ascii::parse_css_f32)
        .unwrap_or_else(|| panic!("not a px length: {text}"));
    assert!(value.is_finite() && value > 0.0, "{text}");
    assert_eq!(render_text(row, "3px").as_deref(), Some("3px"));
}
