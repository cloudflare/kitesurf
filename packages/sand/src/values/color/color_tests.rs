use super::mix::HueMethod;
use super::{Color, ColorSpace};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
fn hash(color: Color) -> u64 {
    let mut hasher = DefaultHasher::new();
    color.hash(&mut hasher);
    hasher.finish()
}
#[test]
fn color_eq_and_hash_canonicalize_nan_and_signed_zero() {
    let a = Color::from_options(
        ColorSpace::Srgb,
        [Some(f32::NAN), Some(0.0), Some(-0.0)],
        Some(f32::NAN),
    );
    let b = Color::from_options(
        ColorSpace::Srgb,
        [Some(f32::from_bits(0x7fc0_0001)), Some(-0.0), Some(0.0)],
        Some(f32::from_bits(0x7fc0_0002)),
    );
    assert_eq!(a, b);
    assert_eq!(hash(a), hash(b));
    let other_space = Color::from_options(
        ColorSpace::Oklab,
        [Some(f32::NAN), Some(0.0), Some(-0.0)],
        Some(f32::NAN),
    );
    assert_ne!(a, other_space);
    let finite = Color::from_options(
        ColorSpace::Srgb,
        [Some(1.0), Some(0.0), Some(-0.0)],
        Some(f32::NAN),
    );
    assert_ne!(a, finite);
}
#[test]
fn hue_method_names_round_trip() {
    let expected = [
        (HueMethod::Shorter, "shorter"),
        (HueMethod::Longer, "longer"),
        (HueMethod::Increasing, "increasing"),
        (HueMethod::Decreasing, "decreasing"),
        (HueMethod::Specified, "specified"),
    ];
    for (method, name) in expected {
        assert_eq!(method.name(), name);
        assert_eq!(HueMethod::parse(name), Some(method));
        assert_eq!(HueMethod::parse(&name.to_ascii_uppercase()), Some(method));
    }
    assert_eq!(HueMethod::parse("unknown"), None);
    assert_eq!(HueMethod::parse(""), None);
}
