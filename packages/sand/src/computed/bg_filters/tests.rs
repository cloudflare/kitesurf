use super::*;

fn filters(input: &str) -> Option<Vec<FilterOp>> {
    parse_filter_list(
        input,
        &EvalContext::default(),
        false,
        &StyleLimits::default(),
        &mut StylePool::new(),
    )
}

fn images(input: &str) -> Option<Vec<BgImage>> {
    parse_background_images(
        input,
        &EvalContext::default(),
        false,
        &StyleLimits::default(),
        &mut StylePool::new(),
    )
}

#[test]
fn gradients_reject_conic_lengths_and_keep_one_stop() {
    assert_eq!(images("conic-gradient(red 10px, blue 20px)"), None);
    assert!(images("linear-gradient(red)").is_some());
    assert!(images("linear-gradient(red min(10px, 50%), blue)").is_some());
    assert!(images("radial-gradient(circle at min(10px, 50%) 20px, red, blue)").is_some());
}

#[test]
fn parses_filter_list() {
    assert_eq!(filters("none"), Some(vec![]));
    let ops = filters("blur(2px) brightness(150%) hue-rotate(90deg) drop-shadow(1px 2px 3px red)")
        .unwrap();
    assert_eq!(ops[0], FilterOp::Blur(2.0));
    assert_eq!(ops[1], FilterOp::Brightness(1.5));
    assert_eq!(ops[2], FilterOp::HueRotate(90.0));
    assert!(matches!(
        ops[3],
        FilterOp::DropShadow {
            offset_x: 1.0,
            offset_y: 2.0,
            blur: 3.0,
            ..
        }
    ));
    assert_eq!(filters("blur(-2px)"), None);
    assert_eq!(filters("brightness(-1)"), None);
    assert_eq!(filters("contrast(-10%)"), None);
    assert_eq!(filters("saturate(-0.5)"), None);
}

#[test]
fn parses_filter_calc_clamps_and_urls() {
    assert_eq!(filters("blur()"), Some(vec![FilterOp::Blur(0.0)]));
    assert_eq!(
        filters("brightness() brightness(300%) brightness(calc(-10))"),
        Some(vec![
            FilterOp::Brightness(1.0),
            FilterOp::Brightness(3.0),
            FilterOp::Brightness(0.0),
        ])
    );
    assert_eq!(
        filters("grayscale(calc(50%)) grayscale(calc(2)) grayscale(calc(-10))"),
        Some(vec![
            FilterOp::Grayscale(0.5),
            FilterOp::Grayscale(1.0),
            FilterOp::Grayscale(0.0),
        ])
    );
    assert_eq!(
        filters("hue-rotate() hue-rotate(calc(90deg))"),
        Some(vec![FilterOp::HueRotate(0.0), FilterOp::HueRotate(90.0)])
    );
    assert_eq!(
        filters("url(#a) blur(2px) url('#b')"),
        Some(vec![
            FilterOp::Url("#a".to_owned()),
            FilterOp::Blur(2.0),
            FilterOp::Url("#b".to_owned()),
        ])
    );
    assert_eq!(
        write_filter_list(
            &[FilterOp::Url("#a".to_owned()), FilterOp::Brightness(0.5)],
            ColorRef::BLACK,
            &StylePool::new()
        ),
        "url(\"#a\") brightness(0.5)"
    );
}

#[test]
fn filter_factors_resolve_sign_inside_calc() {
    let ctx = EvalContext {
        container_width: 100.0,
        ..EvalContext::default()
    };
    let limits = StyleLimits::default();
    for (input, expected) in [
        (
            "brightness(calc(100% + (sign(2cqw - 10px) * 50%)))",
            Some(FilterOp::Brightness(0.5)),
        ),
        (
            "contrast(calc(100% + (sign(2cqw - 10px) * 50%)))",
            Some(FilterOp::Contrast(0.5)),
        ),
        (
            "grayscale(calc(100% + (sign(2cqw - 10px) * 50%)))",
            Some(FilterOp::Grayscale(0.5)),
        ),
        (
            "invert(calc(100% + (sign(2cqw - 10px) * 50%)))",
            Some(FilterOp::Invert(0.5)),
        ),
        (
            "opacity(calc(100% + (sign(2cqw - 10px) * 50%)))",
            Some(FilterOp::Opacity(0.5)),
        ),
        (
            "saturate(calc(100% + (sign(2cqw - 10px) * 50%)))",
            Some(FilterOp::Saturate(0.5)),
        ),
        (
            "sepia(calc(100% + (sign(2cqw - 10px) * 50%)))",
            Some(FilterOp::Sepia(0.5)),
        ),
        (
            "brightness(calc(100% + (50% * sign(2cqw - 10px))))",
            Some(FilterOp::Brightness(0.5)),
        ),
        (
            "grayscale(calc(101% * sign(1em - 1px)))",
            Some(FilterOp::Grayscale(1.0)),
        ),
        ("brightness(calc(100% + sign(10px)))", None),
    ] {
        let got =
            parse_filter_list(input, &ctx, false, &limits, &mut StylePool::new()).map(|mut ops| {
                assert_eq!(ops.len(), 1, "{input}");
                ops.remove(0)
            });
        assert_eq!(got, expected, "{input}");
    }
}

#[test]
fn parses_gradients() {
    let linear = images("linear-gradient(to right, red, blue)").unwrap();
    assert!(matches!(
        &linear[0],
        BgImage::LinearGradient { dir: LineDir::Side(SideDir::Right), stops, .. }
            if stops.len() == 2
    ));
    let radial = images("repeating-radial-gradient(circle at center, red, blue)").unwrap();
    assert!(matches!(
        &radial[0],
        BgImage::RadialGradient {
            repeating: true,
            ..
        }
    ));
    let conic = images("conic-gradient(from 45deg at center, red, blue)").unwrap();
    assert!(matches!(
        &conic[0],
        BgImage::ConicGradient { from_deg, .. } if (*from_deg - 45.0).abs() < 1e-3
    ));
    let layers = images("url(a.png), linear-gradient(0.25turn, red 0%, blue 100%)").unwrap();
    assert_eq!(layers[0], BgImage::Url("a.png".to_string()));
    assert!(matches!(
        &layers[1],
        BgImage::LinearGradient { dir: LineDir::Angle(angle), .. } if (*angle - 90.0).abs() < 1e-3
    ));
}

#[test]
fn bg_layer_depth_reaches_calc_parser() {
    let mut s = format!("linear-gradient(red calc({}1px), blue)", "+".repeat(120));
    for _ in 0..120 {
        s = format!("light-dark(none, {s})");
    }
    assert_eq!(images(&s), None);
    assert!(images("light-dark(none, linear-gradient(red calc(10px + 5%), blue))").is_some());
}

#[test]
fn accepts_stops_above_the_old_cap() {
    let count = 257;
    let stops = ["red"; 257].join(", ");
    let mut input = String::from("linear-gradient(");
    input.push_str(&stops);
    input.push(')');
    let images = images(&input).expect("gradient with many stops");
    let BgImage::LinearGradient { stops, .. } = &images[0] else {
        panic!("expected a linear gradient");
    };
    assert_eq!(stops.len(), count);
}

#[test]
fn paint_raw_keeps_a_trailing_escaped_space() {
    let kept = images("paint(foo, x\\ )").unwrap();
    assert_eq!(kept, vec![BgImage::Raw("paint(foo, x\\ )".to_string())]);
    let trimmed = images("paint(foo, x )").unwrap();
    assert_eq!(trimmed, vec![BgImage::Raw("paint(foo, x)".to_string())]);
}

#[test]
fn raw_images_reject_unbalanced_brackets_and_nul() {
    for bad in [
        "paint(foo, [)",
        "paint(foo, ])",
        "paint(foo, {)",
        "paint(foo, })",
        "image-set(\"a.png\" calc(1dppx[))",
        "image-set(\"a.png\" calc(1dppx}))",
        "paint(foo, a\0b)",
        "image(\"a\0b\")",
        "image-set(\"a\0b\" 1x)",
    ] {
        assert_eq!(images(bad), None, "{bad}");
    }
    assert!(images("paint(foo, [1])").is_some());
    assert!(images("image-set(\"a.png\" 1x)").is_some());
}

#[test]
fn gradient_stop_color_uses_element_context() {
    let limits = StyleLimits::default();
    let default_ctx = EvalContext::default();
    let large = EvalContext {
        font_size: 30.0,
        ..EvalContext::default()
    };
    let input = "linear-gradient(rgb(calc(sign(1em - 20px) * 255) 0 0), blue)";
    let cases = [
        (&large, input, Some([255, 0, 0, 255])),
        (&default_ctx, input, Some([0, 0, 0, 255])),
        (&large, "linear-gradient(red, blue)", Some([255, 0, 0, 255])),
    ];
    for (ctx, text, expected) in cases {
        let images =
            parse_background_images(text, ctx, false, &limits, &mut StylePool::new()).unwrap();
        let BgImage::LinearGradient { stops, .. } = &images[0] else {
            panic!("expected linear gradient: {text}");
        };
        let Some(GradientStop::Stop { color, .. }) = stops.first() else {
            panic!("expected stop: {text}");
        };
        assert_eq!((*color).map(Color::to_rgba8), expected, "{text}");
    }
}

#[test]
fn background_images_accept_deep_light_dark_and_reject_nested_image_set() {
    let nested = "image-set(light-dark(image-set(url(a) 1x), none) 1x)";
    assert!(images(nested).is_none());
    let mut deep = String::from("none");
    for _ in 0..40 {
        deep = format!("light-dark(none, {deep})");
    }
    let transparent = Some(vec![BgImage::Raw("image(rgba(0, 0, 0, 0))".to_owned())]);
    assert_eq!(images(&deep), transparent);
    assert_eq!(images("light-dark(none, none)"), transparent);
    assert_eq!(images("none"), Some(vec![BgImage::None]));
    assert_eq!(
        images("light-dark(url(a), none)"),
        Some(vec![BgImage::Url("a".to_owned())])
    );
    assert!(images("image-set(url(a) 1x)").is_some());
}

#[test]
fn filter_and_background_lists_keep_items_above_the_old_cap() {
    let count = 16_385;
    let filters_input = vec!["blur(1px)"; count].join(" ");
    assert_eq!(filters(&filters_input).map(|v| v.len()), Some(count));
    let bgs_input = vec!["none"; count].join(",");
    assert_eq!(images(&bgs_input).map(|v| v.len()), Some(count));
}

#[test]
fn raw_images_reject_bad_strings_urls_and_unbalanced_text() {
    for bad in [
        "image(\"a\\\"\n)",
        "image(\"a\\\")",
        "image-set(\"a\\\" 1x)",
        "image-set(paint(foo, \"\n) 1x)",
        "paint(foo, \"bar)",
        "paint(foo, url(a b))",
        "paint(foo, x) } .b { color: red ()",
    ] {
        assert_eq!(images(bad), None, "{bad}");
    }
    // Complete raw images keep their text.
    assert_eq!(
        images("image(\"a\")"),
        Some(vec![BgImage::Raw("image(\"a\")".into())])
    );
    let red = crate::computed::serialize::fmt_color(crate::computed::Rgba8::rgba(255, 0, 0, 255));
    assert_eq!(
        images("image(rgb(255, 0, 0))"),
        Some(vec![BgImage::Raw(format!("image({red})"))])
    );
    assert_eq!(
        images("image(currentcolor)"),
        Some(vec![BgImage::Raw("image(currentcolor)".into())])
    );
    assert_eq!(
        images("image-set(\"a\" 1x)"),
        Some(vec![BgImage::ImageSet(vec![ImageSetItem {
            image: BgImage::Url("a".into()),
            resolution: Some("1dppx".into()),
            type_fn: None,
        }])])
    );
    assert_eq!(
        images("paint(foo, x)"),
        Some(vec![BgImage::Raw("paint(foo, x)".into())])
    );
}

#[test]
fn gradient_at_position_keeps_one_component_per_axis() {
    let pool = StylePool::new();
    let radial = images("radial-gradient(at left 10px top 20px, red, blue)").unwrap();
    let BgImage::RadialGradient {
        shape, position, ..
    } = &radial[0]
    else {
        panic!("expected radial gradient");
    };
    assert_eq!(*shape, RadialShape::default());
    assert_eq!(*position, Some((LengthPct::Px(10.0), LengthPct::Px(20.0))));
    let mut prelude = String::new();
    write_radial_shape(*shape, &pool, &mut prelude);
    write_gradient_position(*position, &pool, &mut prelude);
    assert_eq!(prelude, "at 10px 20px");
    let again = images(&format!("radial-gradient({prelude}, red, blue)")).unwrap();
    assert_eq!(again[0], radial[0]);
    let conic = images("conic-gradient(from 45deg at right 30% bottom 10px, red, blue)").unwrap();
    let BgImage::ConicGradient { position, .. } = &conic[0] else {
        panic!("expected conic gradient");
    };
    assert_eq!(
        *position,
        Some((
            LengthPct::Pct(70.0),
            LengthPct::Calc {
                px: -10.0,
                pct: 100.0
            }
        ))
    );
    let mut pos = String::new();
    write_gradient_position(*position, &pool, &mut pos);
    assert_eq!(pos, "at 70% calc(100% - 10px)");
    let centered = images("radial-gradient(at center, red, blue)").unwrap();
    let BgImage::RadialGradient { position, .. } = &centered[0] else {
        panic!("expected radial gradient");
    };
    assert_eq!(*position, None);
    let mut centered_head = String::new();
    write_gradient_position(*position, &pool, &mut centered_head);
    assert_eq!(centered_head, "");
}

#[test]
fn filter_url_serialization_escapes_css_string_controls() {
    let out = write_filter_list(
        &[FilterOp::Url("x\\\n); } .b { color: red }".into())],
        ColorRef::BLACK,
        &StylePool::new(),
    );
    assert!(!out.contains('\n'));
    let plain = write_filter_list(
        &[FilterOp::Url("#a".into())],
        ColorRef::BLACK,
        &StylePool::new(),
    );
    assert_eq!(plain, "url(\"#a\")");
}
