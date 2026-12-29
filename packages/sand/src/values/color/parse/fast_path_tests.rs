use super::*;

fn spec(input: &str) -> Option<SpecifiedColor> {
    let eval = EvalContext::default();
    let limits = StyleLimits::default();
    parse_specified_color(input, false, &eval, &limits)
}

fn assert_parity(input: &str) {
    let eval = EvalContext::default();
    let limits = StyleLimits::default();
    let fast = parse_specified_color(input, false, &eval, &limits);
    let slow = parse_with_tokenizer(input, false, &eval, &limits, 0);
    assert_eq!(format!("{fast:?}"), format!("{slow:?}"), "input: {input:?}");
}

fn resolved(input: &str) -> Color {
    let eval = EvalContext::default();
    let limits = StyleLimits::default();
    spec(input)
        .expect("color")
        .resolve(Color::BLACK, &|_| Color::BLACK, &eval, &limits)
}

fn mixed_case(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

#[test]
fn ascii_fast_path_matches_tokenizer() {
    for input in [
        "#f0a",
        "#f0a8",
        "#112233",
        "#11223344",
        "red",
        "RebeccaPurple",
        "transparent",
        "currentColor",
        "Canvas",
        "CanvasText",
        "ButtonFace",
        "  red\t",
        "\n#112233 ",
        "",
        "   ",
        "notacolor",
        "/*c*/red",
        "#ff",
        "#ggg",
        "rgb(1 2 3)",
        "red blue",
        "\\72 ed",
        "#FFF",
        "RED",
    ] {
        assert_parity(input);
    }
}

#[test]
fn ascii_fast_path_results() {
    for input in [
        "#f0a",
        "#f0a8",
        "#112233",
        "#11223344",
        "red",
        "RebeccaPurple",
        "transparent",
        "  #112233\n",
        "/*c*/red",
    ] {
        assert!(matches!(spec(input), Some(SpecifiedColor::Absolute(_))));
    }
    assert!(matches!(
        spec("currentColor"),
        Some(SpecifiedColor::CurrentColor)
    ));
    assert!(matches!(
        spec("Canvas"),
        Some(SpecifiedColor::System("canvas"))
    ));
    assert!(spec("-webkit-focus-ring-color").is_some());
    assert!(spec("notacolor").is_none());
    assert!(spec("   ").is_none());
}

#[test]
fn system_colors_lower_sorted_and_complete() {
    const SYSTEMS: &str = "accentcolor accentcolortext activeborder activecaption activetext appworkspace background buttonborder buttonface buttonhighlight buttonshadow buttontext canvas canvastext captiontext field fieldtext graytext highlight highlighttext inactiveborder inactivecaption inactivecaptiontext infobackground infotext linktext mark marktext menu menutext scrollbar selecteditem selecteditemtext threeddarkshadow threedface threedhighlight threedlightshadow threedshadow visitedtext window windowframe windowtext";
    assert!(SYSTEM_COLORS.windows(2).all(|w| w[0] < w[1]));
    let mut expected: Vec<&str> = SYSTEMS.split_ascii_whitespace().collect();
    expected.sort_unstable();
    assert_eq!(&expected[..], &SYSTEM_COLORS[..]);
}

#[test]
fn every_named_color_resolves_like_table_value() {
    for entry in crate::values::named_colors::NAMED_COLOR_TABLE.iter() {
        let name = entry.name();
        let [r, g, b] = entry.rgb();
        let hex = format!("#{r:02x}{g:02x}{b:02x}");
        let expected = resolved(&hex);
        for variant in [name.to_owned(), name.to_ascii_uppercase(), mixed_case(name)] {
            assert_eq!(resolved(&variant), expected, "input {variant}");
        }
    }
}

#[test]
fn every_system_color_resolves_case_insensitively() {
    for entry in SYSTEM_COLORS {
        for variant in [
            entry.to_owned(),
            entry.to_ascii_uppercase(),
            mixed_case(entry),
        ] {
            assert!(
                matches!(spec(&variant), Some(SpecifiedColor::System(name)) if name == entry),
                "input {variant}"
            );
        }
    }
}

#[test]
fn every_system_color_has_a_palette_entry() {
    let palette = super::super::SYSTEM_PALETTE;
    assert_eq!(palette.len(), SYSTEM_COLORS.len());
    for name in SYSTEM_COLORS {
        assert!(
            palette.iter().any(|(key, _, _)| *key == name),
            "no palette entry for {name}"
        );
    }
    let eval = EvalContext::default();
    let limits = StyleLimits::default();
    for (name, dark, expected) in [
        ("canvas", false, "rgb(255, 255, 255)"),
        ("canvas", true, "rgb(18, 18, 18)"),
        ("buttonface", false, "rgb(239, 239, 239)"),
        ("accentcolor", false, "rgb(0, 117, 255)"),
        ("threedface", true, "rgb(107, 107, 107)"),
        ("highlight", false, "rgb(0, 120, 215)"),
    ] {
        let color = SpecifiedColor::System(name).resolve_with_palette(
            Color::BLACK,
            dark,
            Color::BLACK,
            &eval,
            &limits,
        );
        let mut out = String::new();
        color.write(&mut out);
        assert_eq!(out, expected, "{name} dark={dark}");
    }
}

#[test]
fn non_finite_calc_text() {
    for (value, expected) in [
        (f32::NAN, "nan"),
        (f32::INFINITY, "infinity"),
        (f32::NEG_INFINITY, "-infinity"),
        (-0.0, "-0"),
        (0.0, "0"),
        (1.5, "1.5"),
    ] {
        let mut out = String::new();
        push_calc_number(&mut out, value);
        assert_eq!(out, expected, "value {value}");
    }
    let mut out = String::new();
    push_calc_subst(&mut out, Some(f32::NAN));
    assert_eq!(out, "(nan)");
    out.clear();
    push_calc_subst(&mut out, None);
    assert_eq!(out, "(0)");
}

#[test]
fn color_mix_rejects_one_color_and_zero_percent_sum() {
    assert!(spec("color-mix(in srgb, red)").is_none());
    assert!(spec("color-mix(in srgb, red 0%, blue 0%)").is_none());
    assert!(spec("color-mix(in srgb, red, blue)").is_some());
}
