use super::interpolate;
use crate::limits::StyleLimits;
use crate::properties::PropertyId;

fn at(property: PropertyId, from: &str, to: &str, progress: f64) -> Option<String> {
    interpolate(property, from, to, progress, &StyleLimits::default())
}

#[test]
fn interpolates_lengths_and_percentages() {
    assert_eq!(
        at(PropertyId::Width, "0px", "100px", 0.25).as_deref(),
        Some("25px")
    );
    assert_eq!(
        at(PropertyId::Width, "0px", "100px", 1.5).as_deref(),
        Some("150px")
    );
    assert_eq!(
        at(PropertyId::Width, "0px", "50%", 0.5).as_deref(),
        Some("25%")
    );
}

#[test]
fn clamps_opacity_and_rounds_integers() {
    assert_eq!(at(PropertyId::Opacity, "0", "1", 1.5).as_deref(), Some("1"));
    assert_eq!(at(PropertyId::ZIndex, "0", "5", 0.5).as_deref(), Some("3"));
}

#[test]
fn interpolates_colors() {
    let rgb = at(PropertyId::Color, "rgb(0, 0, 0)", "rgb(255, 255, 255)", 0.5);
    assert_eq!(rgb.as_deref(), Some("rgb(128, 128, 128)"));
    let rgba = at(
        PropertyId::Color,
        "rgba(255, 0, 0, 0)",
        "rgb(0, 0, 255)",
        0.5,
    );
    assert_eq!(rgba.as_deref(), Some("rgba(0, 0, 255, 0.5)"));
}

#[test]
fn visibility_and_discrete_values() {
    let v = at(PropertyId::Visibility, "hidden", "visible", 0.1);
    assert_eq!(v.as_deref(), Some("visible"));
    assert_eq!(
        at(PropertyId::Visibility, "hidden", "visible", 0.0).as_deref(),
        Some("hidden")
    );
    assert_eq!(
        at(PropertyId::Display, "block", "flex", 0.4).as_deref(),
        Some("block")
    );
    assert_eq!(
        at(PropertyId::Display, "block", "flex", 0.5).as_deref(),
        Some("flex")
    );
}

#[test]
fn rejects_animation_properties() {
    assert_eq!(at(PropertyId::AnimationName, "a", "b", 0.5), None);
}
