use super::*;
fn limits() -> StyleLimits {
    StyleLimits::default()
}
fn style(property: &str, css: &str) -> TypedStyleValueList {
    parse_typed_style_value(property, css, &limits()).unwrap()
}
fn numeric(css: &str) -> TypedValue {
    parse_typed_numeric_value(css, &limits()).unwrap()
}
fn unit(value: f32, unit: &str) -> TypedValue {
    TypedValue::Unit(value, unit.to_string())
}
#[test]
fn reifies_keyword_unit_and_math_values() {
    assert_eq!(
        style("display", "block").0,
        vec![TypedValue::Keyword("block".into())]
    );
    assert_eq!(style("margin-left", "12px").0, vec![unit(12.0, "px")]);
    let sum = style("width", "calc(10px + 2em)");
    let TypedValue::Sum(values) = &sum.0[0] else {
        panic!("expected sum")
    };
    assert!(values.contains(&unit(10.0, "px")));
    assert!(values.contains(&unit(2.0, "em")));
    assert!(matches!(
        &style("width", "min(10px, 20%)").0[0],
        TypedValue::Min(_)
    ));
    assert!(matches!(
        &style("width", "max(10px, 20%)").0[0],
        TypedValue::Max(_)
    ));
    assert!(matches!(
        &style("width", "clamp(10px, 20%, 30px)").0[0],
        TypedValue::Clamp(..)
    ));
}
#[test]
fn reifies_unparsed_and_transform_values() {
    let unparsed = style("width", "var(--base, 10px)");
    let TypedValue::Unparsed(segments) = &unparsed.0[0] else {
        panic!("expected unparsed")
    };
    assert!(matches!(&segments[0], UnparsedSegment::Variable(name, _) if name == "--base"));
    let transform = style("transform", "translate(10px, 20%) rotate(30deg)");
    let TypedValue::Transform(components) = &transform.0[0] else {
        panic!("expected transform")
    };
    assert_eq!(components[0].0, "translate");
    assert_eq!(components[1].0, "rotate");
}
#[test]
fn uses_generic_fallback_and_rejects_invalid_input() {
    assert_eq!(
        style("color", "rgb(1 2 3)").0,
        vec![TypedValue::Generic("rgb(1, 2, 3)".into())]
    );
    assert!(parse_typed_style_value("not-a-property", "1px", &limits()).is_none());
    assert!(parse_typed_style_value("width", "not-a-width", &limits()).is_none());
    assert!(parse_typed_style_value("width", "1px !important", &limits()).is_none());
}
#[test]
fn parses_standalone_typed_numeric_values() {
    assert_eq!(numeric("12px"), unit(12.0, "px"));
    assert!(matches!(numeric("calc(10px + 2em)"), TypedValue::Sum(_)));
    let TypedValue::Sum(product) = numeric("calc(10px * 2)") else {
        panic!("expected sum")
    };
    assert_eq!(product[0], unit(20.0, "px"));
    assert!(matches!(numeric("min(10px, 20%)"), TypedValue::Min(_)));
    assert!(matches!(numeric("max(10px, 20%)"), TypedValue::Max(_)));
    assert!(matches!(
        numeric("clamp(10px, 20%, 30px)"),
        TypedValue::Clamp(..)
    ));
    assert!(parse_typed_numeric_value("red", &limits()).is_none());
    assert!(parse_typed_numeric_value("12px trailing", &limits()).is_none());
}
#[test]
fn parses_typed_numeric_math_functions_of_any_type() {
    let TypedValue::Sum(number) = numeric("calc(1 + 4)") else {
        panic!("expected sum")
    };
    assert_eq!(number[0], unit(5.0, "number"));
    assert!(matches!(
        numeric("calc(2 * min(10px, 20%))"),
        TypedValue::Product(_)
    ));
    assert!(parse_typed_numeric_value("calc(calc(1px * 2s) + 3%)", &limits()).is_none());
    assert!(parse_typed_numeric_value("calc(sign(10em - 10rem))", &limits()).is_none());
    assert!(parse_typed_numeric_value("calc(1 / sign(10em - 10rem))", &limits()).is_none());
}
