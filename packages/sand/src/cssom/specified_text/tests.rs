use super::specified_text;
use crate::limits::StyleLimits;
use crate::properties::PropertyId;

fn text(property: PropertyId, value: &str) -> String {
    specified_text(property, value, &StyleLimits::default())
}

#[test]
fn serializes_colors_and_numbers() {
    assert_eq!(text(PropertyId::Color, "RED"), "red");
    assert_eq!(text(PropertyId::Color, "#F00"), "rgb(255, 0, 0)");
    assert_eq!(
        text(PropertyId::Color, "#ff000080"),
        "rgba(255, 0, 0, 0.502)"
    );
    assert_eq!(text(PropertyId::PaddingTop, "0"), "0px");
    assert_eq!(text(PropertyId::Width, "010.50PX"), "10.5px");
    assert_eq!(text(PropertyId::LineHeight, "0"), "0");
    assert_eq!(text(PropertyId::Opacity, ".5"), "0.5");
    assert_eq!(text(PropertyId::ZIndex, "+3"), "3");
}

#[test]
fn serializes_authors_lists_and_functions() {
    assert_eq!(
        text(PropertyId::FontFamily, "Arial,  \"My Font\""),
        "Arial, \"My Font\""
    );
    assert_eq!(
        text(PropertyId::BackgroundImage, "url(a.png)"),
        "url(\"a.png\")"
    );
    assert_eq!(text(PropertyId::AnimationName, "MyAnim"), "MyAnim");
    assert_eq!(text(PropertyId::MarginLeft, "var( --X )"), "var( --X )");
    assert_eq!(
        text(PropertyId::Transform, "translate(1px,2px)"),
        "translate(1px, 2px)"
    );
}
