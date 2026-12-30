use super::push_f32_css;
fn css(v: f32) -> String {
    let mut out = String::new();
    push_f32_css(&mut out, v);
    out
}
#[test]
fn css_float_matches_expected() {
    for (value, expected) in [
        (0.0, "0"),
        (-0.0, "0"),
        (0.5, "0.5"),
        (0.29411766, "0.294118"),
        (1.0, "1"),
        (1e-5, "0.00001"),
        (1e-7, "1e-7"),
        (123456.0, "123456"),
        (1e7, "10000000"),
        (-42.25, "-42.25"),
    ] {
        assert_eq!(css(value), expected, "value: {value}");
    }
}
