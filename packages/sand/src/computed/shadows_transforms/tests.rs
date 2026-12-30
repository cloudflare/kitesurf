use super::*;
use crate::computed::Rgba8;

fn pool() -> StylePool {
    StylePool::new()
}

fn ctx() -> EvalContext {
    EvalContext::default()
}

fn limits() -> StyleLimits {
    StyleLimits::default()
}

#[test]
fn parses_multiple_box_shadows() {
    let input = "1px 2px 3px 4px red, inset 0 0 5px rgba(0, 0, 0, 0.5)";
    let shadows = parse_box_shadows(input, &ctx(), false, &limits(), &mut pool()).unwrap();
    assert_eq!(shadows.len(), 2);
    assert_eq!(shadows[0].offset_x, 1.0);
    assert_eq!(shadows[0].spread, 4.0);
    assert_eq!(
        shadows[0].color,
        ColorRef::from_rgba8(Rgba8::rgba(255, 0, 0, 255))
    );
    assert!(!shadows[0].inset);
    assert!(shadows[1].inset);
    assert_eq!(shadows[1].blur, 5.0);
}

#[test]
fn accepts_inset_before_or_after_lengths() {
    let shadows =
        parse_box_shadows("red 1px 2px inset", &ctx(), false, &limits(), &mut pool()).unwrap();
    assert_eq!(shadows.len(), 1);
    assert!(shadows[0].inset);
    let shadows = parse_box_shadows(
        "inset red 1px 2px 3px",
        &ctx(),
        false,
        &limits(),
        &mut pool(),
    )
    .unwrap();
    assert!(shadows[0].inset);
    assert_eq!(shadows[0].blur, 3.0);
}

#[test]
fn rejects_repeated_or_misordered_shadow_parts() {
    for input in [
        "red 1px 2px blue",
        "-4px red 4px",
        "-4px 4px inset inset",
        "inset 1px 1px inset",
        "4px red inset -4px",
        "4px -4px red 0",
        "red -4px 4px green",
    ] {
        assert!(
            parse_box_shadows(input, &ctx(), false, &limits(), &mut pool()).is_none(),
            "{input}"
        );
    }
    assert!(
        parse_text_shadows("red 10px 20px blue", &ctx(), false, &limits(), &mut pool()).is_none()
    );
}

#[test]
fn rejects_negative_blur_and_clamps_calc_blur() {
    assert!(parse_box_shadows("0 0 -1px red", &ctx(), false, &limits(), &mut pool()).is_none());
    assert!(parse_text_shadows("0 0 -2px red", &ctx(), false, &limits(), &mut pool()).is_none());
    let shadow =
        parse_box_shadows("1px 1px calc(-1px)", &ctx(), false, &limits(), &mut pool()).unwrap();
    assert_eq!(shadow[0].blur, 0.0);
    let mut context = ctx();
    context.font_size = 40.0;
    let text = parse_text_shadows(
        "calc(-0.5em + 10px) calc(-0.5em + 10px) calc(-0.5em + 10px)",
        &context,
        false,
        &limits(),
        &mut pool(),
    )
    .unwrap();
    assert_eq!(
        (text[0].offset_x, text[0].offset_y, text[0].blur),
        (-10.0, -10.0, 0.0)
    );
}

#[test]
fn parses_3d_and_calc_transforms() {
    let ops = parse_transform_list(
            "scale3d(50%, 250%, 300%) scaleZ(25%) matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1) translate(1px, 0%) rotate3d(1, 0, 0, calc(45deg)) translate3d(1px, 2px, 3px) skew(calc(45deg), 0) perspective(none)",
            &ctx(),
            &limits(),
        )
        .unwrap();
    assert_eq!(ops[0], TransformOp::Scale3D(0.5, 2.5, 3.0));
    assert_eq!(ops[1], TransformOp::ScaleZ(0.25));
    assert!(matches!(ops[2], TransformOp::Matrix3D(_)));
    assert_eq!(
        ops[3],
        TransformOp::Translate(
            TransformLength::Lp(LengthPct::Px(1.0)),
            TransformLength::Lp(LengthPct::Pct(0.0))
        )
    );
    assert_eq!(ops[4], TransformOp::Rotate3D(1.0, 0.0, 0.0, 45.0));
    assert_eq!(
        ops[5],
        TransformOp::Translate3D(
            TransformLength::Lp(LengthPct::Px(1.0)),
            TransformLength::Lp(LengthPct::Px(2.0)),
            3.0
        )
    );
    assert_eq!(ops[6], TransformOp::Skew(45.0, 0.0));
    assert_eq!(ops[7], TransformOp::Perspective(f32::INFINITY));
    assert_eq!(
        write_transform(&ops[..2]),
        "scale3d(0.5, 2.5, 3) scaleZ(0.25)"
    );
    assert_eq!(write_transform(&ops[3..4]), "translate(1px, 0%)");
    assert_eq!(write_transform(&ops[7..8]), "matrix(1, 0, 0, 1, 0, 0)");
    let perspective = parse_transform_list("perspective(10px)", &ctx(), &limits()).unwrap();
    assert_eq!(
        write_transform(&perspective),
        "matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, -0.1, 0, 0, 0, 1)"
    );
    let combined =
        parse_transform_list("translate(10px) perspective(10px)", &ctx(), &limits()).unwrap();
    assert_eq!(
        write_transform(&combined),
        "matrix3d(1, 0, 0, 0, 0, 1, 0, 0, -1, 0, 1, -0.1, 10, 0, 0, 1)"
    );
    for (input, expected) in [
        (
            "matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 3, 4, 0, 1)",
            "matrix(1, 0, 0, 1, 3, 4)",
        ),
        (
            "translateX(10%) perspective(10px)",
            "translateX(10%) perspective(10px)",
        ),
    ] {
        let ops = parse_transform_list(input, &ctx(), &limits()).unwrap();
        assert_eq!(write_transform(&ops), expected, "{input}");
    }
    let mixed = parse_transform_list("translateX(min(100%, 20px))", &ctx(), &limits()).unwrap();
    assert_eq!(write_transform(&mixed), "translateX(min(100%, 20px))");
    assert_eq!(
        compose_2d_matrix(&mixed, 200.0, 100.0),
        [1.0, 0.0, 0.0, 1.0, 20.0, 0.0]
    );
}

#[test]
fn skew_two_args_serializes_both_units_and_reparses() {
    let ops = parse_transform_list("skew(10deg, 20deg)", &ctx(), &limits()).unwrap();
    let serialized = write_transform(&ops);
    assert_eq!(serialized, "skew(10deg, 20deg)");
    assert_eq!(
        parse_transform_list(&serialized, &ctx(), &limits()),
        Some(ops)
    );
}

#[test]
fn writes_box_and_text_shadows_like_stylo() {
    let shadow = parse_box_shadows("1px 2px", &ctx(), false, &limits(), &mut pool()).unwrap();
    assert_eq!(
        write_box_shadows(
            &shadow,
            ColorRef::from_rgba8(Rgba8::rgba(0, 0, 255, 255)),
            &pool()
        ),
        "rgb(0, 0, 255) 1px 2px 0px 0px"
    );
    let text =
        parse_text_shadows("red 10px 20px 30px", &ctx(), false, &limits(), &mut pool()).unwrap();
    assert_eq!(
        write_text_shadows(&text, ColorRef::BLACK, &pool()),
        "rgb(255, 0, 0) 10px 20px 30px"
    );
}

#[test]
fn compose_2d_matrix_stays_finite_on_extreme_scales() {
    let ops = parse_transform_list("scale(1e25) scale(1e25) scale(0)", &ctx(), &limits()).unwrap();
    let matrix = compose_2d_matrix(&ops, 100.0, 100.0);
    assert!(matrix.iter().all(|v| v.is_finite()), "{matrix:?}");
    let ok = parse_transform_list("scale(2)", &ctx(), &limits()).unwrap();
    assert_eq!(
        compose_2d_matrix(&ok, 100.0, 100.0),
        [2.0, 0.0, 0.0, 2.0, 0.0, 0.0]
    );
}

#[test]
fn composes_translate_scale_rotate() {
    let ops = parse_transform_list(
        "translate(10px, 20px) scale(2) rotate(90deg)",
        &ctx(),
        &limits(),
    )
    .unwrap();
    let matrix = compose_2d_matrix(&ops, 100.0, 100.0);
    let expected = [0.0, 2.0, -2.0, 0.0, 10.0, 20.0];
    for (actual, wanted) in matrix.iter().zip(expected.iter()) {
        assert!((actual - wanted).abs() < 1e-4);
    }
}

#[test]
fn splits_transform_args_with_nested_and_unbalanced_parens() {
    let ops = parse_transform_list(
        "matrix(1, 2, 3, 4, 5, calc(6)) rotate3d(1, 0, 0, calc(45deg))",
        &ctx(),
        &limits(),
    )
    .unwrap();
    assert_eq!(ops[0], TransformOp::Matrix([1.0, 2.0, 3.0, 4.0, 5.0, 6.0]));
    assert_eq!(ops[1], TransformOp::Rotate3D(1.0, 0.0, 0.0, 45.0));
    for input in [
        "matrix(1, 2, 3, 4, 5, 6,)",
        "matrix(1, 2, 3, 4, 5)",
        "matrix(1, 2, 3, 4, 5, 6))",
        "matrix(calc(1, 2, 3, 4, 5, 6",
        "matrix(1, 2, 3, 4, 5, 6",
    ] {
        assert!(
            parse_transform_list(input, &ctx(), &limits()).is_none(),
            "{input}"
        );
    }
}

#[test]
fn shadow_and_transform_lists_keep_items_above_the_old_cap() {
    let count = 16_385;
    let shadows = vec!["0 0"; count].join(",");
    assert_eq!(
        parse_box_shadows(&shadows, &ctx(), false, &limits(), &mut StylePool::new())
            .map(|v| v.len()),
        Some(count)
    );
    let transforms = vec!["scale(1)"; count].join(" ");
    assert_eq!(
        parse_transform_list(&transforms, &ctx(), &limits()).map(|v| v.len()),
        Some(count)
    );
}
