use super::{interpolate_rotate, interpolate_scale, interpolate_transform, interpolate_translate};
use crate::limits::StyleLimits;

fn at(from: &str, to: &str, progress: f64) -> Option<String> {
    interpolate_transform(from, to, progress, &StyleLimits::default())
}

#[test]
fn interpolates_same_functions_at_every_progress() {
    let cases = [
        (0.0, "translateX(10px)"),
        (0.25, "translateX(15px)"),
        (1.0, "translateX(30px)"),
        (-0.5, "translateX(0px)"),
        (1.5, "translateX(40px)"),
    ];
    for (progress, expected) in cases {
        let out = at("translateX(10px)", "translateX(30px)", progress);
        assert_eq!(out.as_deref(), Some(expected));
    }
    assert_eq!(
        at("rotate(0deg)", "rotate(90deg)", 0.25).as_deref(),
        Some("rotate(22.5deg)")
    );
    assert_eq!(at("scale(1)", "scale(3)", 0.5).as_deref(), Some("scale(2)"));
}

#[test]
fn none_uses_identity_functions() {
    assert_eq!(
        at("none", "translateX(20px) rotate(40deg)", 0.25).as_deref(),
        Some("translateX(5px) rotate(10deg)")
    );
    assert_eq!(at("scale(3)", "none", 0.5).as_deref(), Some("scale(2)"));
    assert_eq!(
        at("none", "translate(10px, 20px)", 0.5).as_deref(),
        Some("translate(5px, 10px)")
    );
}

#[test]
fn related_functions_use_common_form() {
    assert_eq!(
        at("translateX(10px)", "translate(30px, 20px)", 0.5).as_deref(),
        Some("translate3d(20px, 10px, 0px)")
    );
    assert_eq!(
        at("scaleX(2)", "scale(4, 6)", 0.5).as_deref(),
        Some("scale3d(3, 3.5, 1)")
    );
    assert_eq!(
        at("rotate(0deg)", "rotateZ(90deg)", 0.5).as_deref(),
        Some("rotate(45deg)")
    );
}

#[test]
fn unrelated_functions_fall_back_to_matrix() {
    assert_eq!(
        at("translateX(10px)", "rotate(90deg)", 0.5).as_deref(),
        Some("matrix(0.707107, 0.707107, -0.707107, 0.707107, 5, 0)")
    );
    assert_eq!(
        at("translateX(10px)", "rotate(90deg)", 0.0).as_deref(),
        Some("matrix(1, 0, 0, 1, 10, 0)")
    );
}

#[test]
fn percentage_or_singular_matrix_is_discrete() {
    assert_eq!(at("none", "none", 0.5).as_deref(), Some("none"));
    assert_eq!(at("translateX(10%)", "rotate(90deg)", 0.5), None);
    assert_eq!(at("scale(0)", "rotate(90deg)", 0.5), None);
}

#[test]
fn interpolates_individual_properties() {
    let limits = StyleLimits::default();
    let t = |from: &str, to: &str, p: f64| interpolate_translate(from, to, p, &limits);
    let r = |from: &str, to: &str, p: f64| interpolate_rotate(from, to, p, &limits);
    let s = |from: &str, to: &str, p: f64| interpolate_scale(from, to, p, &limits);
    assert_eq!(t("none", "10px 20px", 0.5).as_deref(), Some("5px 10px"));
    assert_eq!(t("10px", "30px 20px", 1.5).as_deref(), Some("40px 30px"));
    assert_eq!(r("none", "90deg", 0.25).as_deref(), Some("22.5deg"));
    assert_eq!(r("x 0deg", "x 90deg", 0.5).as_deref(), Some("x 45deg"));
    assert_eq!(s("none", "3", 0.5).as_deref(), Some("2"));
    assert_eq!(s("1 2", "1 4", 0.5).as_deref(), Some("1 3"));
}

#[test]
fn none_pads_with_identity_matrix_and_perspective() {
    assert_eq!(
        at("none", "matrix(1, 0, 0, 1, 10, 20)", 0.5).as_deref(),
        Some("matrix(1, 0, 0, 1, 5, 10)")
    );
    assert_eq!(
        at(
            "matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 10, 20, 30, 1)",
            "none",
            0.5
        )
        .as_deref(),
        Some("matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 5, 10, 15, 1)")
    );
    assert_eq!(
        at("none", "perspective(400px)", 0.5).as_deref(),
        Some("perspective(800px)")
    );
    assert_eq!(
        at("perspective(100px)", "perspective(400px)", 0.5).as_deref(),
        Some("perspective(160px)")
    );
}

#[test]
fn interpolates_3d_matrix_tails() {
    assert_eq!(
        at("rotateY(0deg)", "rotateX(90deg)", 0.5).as_deref(),
        Some(
            "matrix3d(1, 0, 0, 0, 0, 0.707107, 0.707107, 0, 0, -0.707107, 0.707107, 0, 0, 0, 0, 1)"
        )
    );
    assert_eq!(
        at("rotateY(0deg)", "rotateX(90deg)", 0.0).as_deref(),
        Some("matrix(1, 0, 0, 1, 0, 0)")
    );
}

#[test]
fn singular_3d_and_percentage_tails_stay_discrete() {
    assert_eq!(
        at(
            "none",
            "matrix3d(0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1)",
            0.5
        ),
        None
    );
    assert_eq!(at("translateX(10%)", "rotateY(90deg)", 0.5), None);
}
