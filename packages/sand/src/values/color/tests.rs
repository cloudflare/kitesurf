// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::limits::StyleLimits;
use crate::values::calc::EvalContext;

fn spec(input: &str, dark: bool) -> Option<SpecifiedColor> {
    parse_specified_color(
        input,
        dark,
        &EvalContext::default(),
        &StyleLimits::default(),
    )
}

fn plain(input: &str) -> Option<ColorValue> {
    parse_color(
        input,
        false,
        &EvalContext::default(),
        &StyleLimits::default(),
    )
}

fn text(input: &str, dark: bool) -> Option<String> {
    let eval = EvalContext::default();
    let limits = StyleLimits::default();
    let resolved = spec(input, dark)?.resolve(Color::BLACK, &|_| Color::BLACK, &eval, &limits);
    let mut out = String::new();
    resolved.write(&mut out);
    Some(out)
}

fn text_eval(input: &str, eval: &EvalContext) -> Option<String> {
    let limits = StyleLimits::default();
    let resolved = parse_specified_color(input, false, eval, &limits)?.resolve(
        Color::BLACK,
        &|_| Color::BLACK,
        eval,
        &limits,
    );
    let mut out = String::new();
    resolved.write(&mut out);
    Some(out)
}

fn assert_opt_table(table: &str, eval: &EvalContext) {
    for line in table.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let (input, expected) = line.split_once(" => ").expect("case line");
        let expected = (expected != "invalid").then_some(expected);
        assert_eq!(
            text_eval(input, eval).as_deref(),
            expected,
            "input: {input}"
        );
    }
}

fn assert_table(table: &str, dark: bool) {
    for line in table.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let (input, expected) = line.split_once(" => ").expect("case line");
        assert_eq!(
            text(input, dark).as_deref(),
            Some(expected),
            "input: {input}"
        );
    }
}

#[test]
fn keywords_hex_named_rgb_hsl_hwb() {
    // WPT CSS2/syntax/colors-007.html, css-color/parsing/color-computed-rgb.html,
    // hsl.html and hwb.html.
    assert_table("#000 => rgb(0, 0, 0)\n#000000 => rgb(0, 0, 0)\n#ff0000 => rgb(255, 0, 0)\n#ffffff => rgb(255, 255, 255)\n#00000080 => rgba(0, 0, 0, 0.5)\nblack => rgb(0, 0, 0)\nwhite => rgb(255, 255, 255)\nred => rgb(255, 0, 0)\ngreen => rgb(0, 128, 0)\nrebeccapurple => rgb(102, 51, 153)\ntransparent => rgba(0, 0, 0, 0)\ncurrentcolor => rgb(0, 0, 0)\nrgb(0, 0, 0) => rgb(0, 0, 0)\nr\\gb(00, 51, 102) => rgb(0, 51, 102)\nr\\67 b(00, 51, 102) => rgb(0, 51, 102)\nrgb(/* R */0, /* G */51, /* B */255) => rgb(0, 51, 255)\nrgb(0, calc(infinity), 0) => rgb(0, 255, 0)\nrgb(calc(-infinity), 0, 0) => rgb(0, 0, 0)\nrgb(calc(NaN), 0, 0) => rgb(0, 0, 0)\nrgb(calc(50% + (sign(1em - 10px) * 10%)), 0%, 0%, 50%) => rgba(153, 0, 0, 0.5)\nrgb(none none none) => color(srgb none none none)\nrgb(0 none 0) => color(srgb 0 none 0)\nrgb(clamp(none, 30, 33) 0 0) => rgb(30, 0, 0)\nhsl(120, 100%, 50%) => rgb(0, 255, 0)\nhsla(120, 100%, 50%, 0.5) => rgba(0, 255, 0, 0.5)\nhsl(0.5turn 100% 50%) => rgb(0, 255, 255)\nhsl(120 100% 50%) => rgb(0, 255, 0)\nhsl(none 100% 50%) => hsl(none 100% 50%)\nhsl(calc(infinity) 100% 50%) => rgb(255, 0, 0)\nhwb(0 0% 0%) => rgb(255, 0, 0)\nhwb(0 50% 50%) => rgb(128, 128, 128)\nhwb(calc(110deg + (sign(1em - 10px) * 10deg)) 30% 50% / 50%) => rgba(77, 128, 77, 0.5)\nhwb(120 30 50 / calc(0.75 + (sign(1em - 10px) * 0.1))) => rgba(77, 128, 77, 0.85)\nhwb(none 0% 100%) => hwb(none 0% 100%)", false);
}

#[test]
fn lab_lch_oklab_oklch() {
    // WPT css-color/parsing/color-computed-lab.html and color-valid-lab.html.
    assert_table("lab(0 0 0) => lab(0 0 0)\nlab(calc(50 * 3) calc(0.5 - 1) calc(1.5) / calc(-0.5 + 1)) => lab(100 -0.5 1.5 / 0.5)\nlab(calc(50%) 50% 0.5) => lab(50 62.5 0.5)\nlab(none 20 calc(0.5)) => lab(none 20 0.5)\nlab(50 calc(infinity) 0) => lab(50 calc(infinity) 0)\nlab(calc(NaN) 0 0) => lab(0 0 0)\nlab(-40 0 0) => lab(0 0 0)\nlch(0 0 0deg) => lch(0 0 0)\nlch(calc(50 * 3) calc(0.5 - 1) calc(20deg * 2) / calc(-0.5 + 1)) => lch(100 0 40 / 0.5)\nlch(calc(-50 * 3) calc(0.5 + 1) calc(-20deg * 2) / calc(-0.5 * 2)) => lch(0 1.5 320 / 0)\nlch(50 10 calc(infinity)) => lch(50 10 0)\nlch(50 10 calc(NaN)) => lch(50 10 0)\noklab(0 0 0) => oklab(0 0 0)\noklab(calc(0.5 * 3) calc(0.5 - 1) calc(1.5) / calc(-0.5 + 1)) => oklab(1 -0.5 1.5 / 0.5)\noklab(calc(50%) 50% 0.5) => oklab(0.5 0.2 0.5)\noklab(none 0.2 calc(0.5)) => oklab(none 0.2 0.5)\noklab(0.5 calc(infinity) 0) => oklab(0.5 calc(infinity) 0)\noklch(0 0 0deg) => oklch(0 0 0)\noklch(calc(0.5 * 3) calc(0.5 - 1) calc(20deg * 2) / calc(-0.5 + 1)) => oklch(1 0 40 / 0.5)\noklch(calc(50%) 50% 0.5) => oklch(0.5 0.2 0.5)\noklch(none 0.2 calc(0.5)) => oklch(none 0.2 0.5)\noklch(0.5 0.1 calc(infinity)) => oklch(0.5 0.1 0)", false);
}

#[test]
fn color_function_spaces() {
    // WPT css-color/parsing/color-computed-color-function.html.
    for space in
        "srgb-linear a98-rgb rec2020 prophoto-rgb display-p3 display-p3-linear xyz-d50 xyz-d65"
            .split_ascii_whitespace()
    {
        let table = format!("color({space} 0% 0% 0%) => color({space} 0 0 0)\ncolor({space} 0 0 0 / 110%) => color({space} 0 0 0)\ncolor({space} -200 -200 -200) => color({space} -200 -200 -200)\ncolor({space} none none none) => color({space} none none none)\ncolor({space} calc(50% * 3) calc(-150% / 3) calc(50%) / calc(-50% * 3)) => color({space} 1.5 -0.5 0.5 / 0)\ncolor({space} 0 calc(infinity) 0) => color({space} 0 calc(infinity) 0)\ncolor({space} calc(NaN) 0 0) => color({space} 0 0 0)");
        assert_table(&table, false);
    }
    assert_table("color(xyz 0 0 0) => color(xyz-d65 0 0 0)\ncolor(srgb 0% 0% 0%) => color(srgb 0 0 0)\ncolor(srgb 0 0 0 / 300%) => color(srgb 0 0 0)\ncolor(srgb none none none) => color(srgb none none none)\ncolor(srgb calc(0.5 + 1) calc(0.5 - 1) calc(0.5) / calc(-0.5 + 1)) => color(srgb 1.5 -0.5 0.5 / 0.5)", false);
}

#[test]
fn relative_colors_and_alpha() {
    // WPT css-color/parsing/alpha-color-computed.html, color-computed-relative-color.html.
    assert_table("rgb(from currentcolor r g b / 1) => color(srgb 0 0 0)\nhsl(from currentcolor h s l / 1) => hsl(none 0% 0%)\nhwb(from currentcolor h w b / 1) => hwb(none 0% 100%)\nlab(from currentcolor l a b / 1) => lab(0 0 0)\noklab(from currentcolor l a b / 1) => oklab(0 0 0)\nlch(from currentcolor l c h / 1) => lch(0 0 0)\noklch(from currentcolor l c h / 1) => oklch(0 0 0)\ncolor(from currentcolor srgb r g b / 1) => color(srgb 0 0 0)\nrgb(from alpha(from red / 0.5) r g b / alpha) => color(srgb 1 0 0 / 0.5)\nhsl(from alpha(from currentcolor / 0.5) h s l / alpha) => hsl(none 0% 0% / 0.5)\ncolor(from alpha(from currentcolor / 0.5) display-p3 r g b / alpha) => color(display-p3 0 0 0 / 0.5)\nrgb(from contrast-color(blue) r g b) => color(srgb 1 1 1)\nrgb(from red clamp(r, 30, 300) g b) => color(srgb 1 0 0)\nrgb(from red clamp(none, r, 300) g b) => color(srgb 1 0 0)\nalpha(from red / 0.5) => color(srgb 1 0 0 / 0.5)\nalpha(from red / none) => color(srgb 1 0 0 / none)\nalpha(from green / 0) => color(srgb 0 0.501961 0 / 0)\nalpha(from rebeccapurple / 1) => color(srgb 0.4 0.2 0.6)\nalpha(from color(display-p3 1 0 0) / 0.5) => color(display-p3 1 0 0 / 0.5)\nalpha(from currentcolor / calc(alpha * 0.5)) => color(srgb 0 0 0 / 0.5)\nalpha(from lab(50 20 -30) / 0.5) => lab(50 20 -30 / 0.5)", false);
    let eval = EvalContext::default();
    let limits = StyleLimits::default();
    let system = spec("alpha(from ActiveText / 0.5)", false).unwrap();
    let red = Color::srgb_legacy(238, 0, 0, 1.0);
    let resolved = system.resolve(
        Color::BLACK,
        &|name| {
            if name == "activetext" {
                red
            } else {
                Color::BLACK
            }
        },
        &eval,
        &limits,
    );
    let mut out = String::new();
    resolved.write(&mut out);
    assert_eq!(out, "color(srgb 0.933333 0 0 / 0.5)");
}

#[test]
fn color_mix_contrast_and_light_dark() {
    // WPT css-color/parsing/color-computed-color-mix-function.html,
    // color-computed-contrast-color-function.html, color-computed-light-dark.html.
    assert_table("color-mix(in srgb, currentcolor, white) => color(srgb 0.5 0.5 0.5)\ncolor-mix(in srgb, rgb(255 0 0 / 0.5), alpha(from red / none)) => color(srgb 1 0 0 / 0.5)\ncolor-mix(in srgb, alpha(from red / 0.5), blue) => color(srgb 0.333333 0 0.666667 / 0.75)\ncolor-mix(contrast-color(blue) 100%, purple 0%) => oklab(1 0 5.96046e-8)\ncolor-mix(in srgb, red, green, blue) => color(srgb 0.333333 0.16732 0.333333)\ncolor-mix(in srgb, red 100%, blue 100%, green) => color(srgb 0.5 0 0.5)\ncolor-mix(in srgb, red calc(100%), blue 100%, green) => color(srgb 0.5 0 0.5)\ncolor-mix(in srgb, red, blue) => color(srgb 0.5 0 0.5)\ncolor-mix(in hsl longer hue, red, blue) => color(srgb 0 1 0)\ncolor-mix(in lab, lab(50 20 30), lab(50 20 30)) => lab(50 20 30)\ncontrast-color(white) => rgb(0, 0, 0)\ncontrast-color(black) => rgb(255, 255, 255)\ncontrast-color(transparent) => rgb(255, 255, 255)\ncontrast-color(pink) => rgb(0, 0, 0)\ncontrast-color(color(srgb 10 10 10)) => rgb(0, 0, 0)\ncontrast-color(lab(0.2 0.5 0.2)) => rgb(255, 255, 255)\nlight-dark(white, black) => rgb(255, 255, 255)\nlight-dark(transparent, red) => rgba(0, 0, 0, 0)\nlight-dark(currentcolor, white) => rgb(0, 0, 0)", false);
    assert_table("light-dark(white, black) => rgb(0, 0, 0)\nlight-dark(white, transparent) => rgba(0, 0, 0, 0)", true);
}

#[test]
fn space_round_trips() {
    // Round trips follow Stylo color/convert.rs within 1e-4.
    let eval = EvalContext::default();
    let limits = StyleLimits::default();
    for input in "red;color(display-p3 1 0.5 0.2);lab(50 20 -30);oklch(0.6 0.2 120);color(xyz-d50 0.2 0.3 0.4)".split(';') {
        let color = spec(input, false).unwrap().resolve(Color::BLACK, &|_| Color::BLACK, &eval, &limits);
        for space in "srgb hsl hwb lab lch oklab oklch srgb-linear display-p3 display-p3-linear a98-rgb prophoto-rgb rec2020 xyz-d50 xyz-d65".split_ascii_whitespace() {
            let space = ColorSpace::parse(space).unwrap();
            let back = color.convert(space).convert(color.space);
            for i in 0..3 {
                assert!((back.components[i] - color.components[i]).abs() < 1e-4);
            }
            assert!((back.alpha - color.alpha).abs() < 1e-4);
        }
    }
}

#[test]
fn compatibility_layer() {
    let cases = [
        ("#f00", [255, 0, 0, 255]),
        ("#ff000080", [255, 0, 0, 128]),
        ("rebeccapurple", [102, 51, 153, 255]),
    ];
    for (input, rgba) in cases {
        assert_eq!(plain(input), Some(ColorValue::Rgba(rgba)));
    }
    assert_eq!(plain("currentColor"), Some(ColorValue::CurrentColor));
    assert_eq!(
        plain("CanvasText"),
        Some(ColorValue::SystemColor("canvastext"))
    );
    assert_eq!(plain("notacolor"), None);
}

#[test]
fn channel_calc_rejects_lengths() {
    // WPT css-values/tree-counting/calc-sibling-function-parsing.html.
    assert_opt_table("color(srgb calc(1px * sibling-index()) 0 0) => invalid\noklch(calc(1px * sibling-index()) 0 0) => invalid\ncolor(srgb calc(1em / 1px) 0 0) => color(srgb 16 0 0)\ncolor(srgb calc(1px / 1px) 0 0) => color(srgb 1 0 0)\ncolor(srgb calc(50% * 2) 0 0) => color(srgb 1 0 0)\nrgb(calc(1em / 1px) 0 0) => rgb(16, 0, 0)", &EvalContext::default());
}

#[test]
fn alpha_channel_calc_only_allows_alpha() {
    // WPT css-color/parsing/alpha-color-parsing-invalid.html.
    assert_opt_table("alpha(from red / calc(r * 0.5)) => invalid\nalpha(from red / calc(g * 0.5)) => invalid\nalpha(from currentcolor / calc(r * 0.5)) => invalid\nalpha(from red / calc(alpha * 0.5)) => color(srgb 1 0 0 / 0.5)\nalpha(from red / calc(0.25 * 2)) => color(srgb 1 0 0 / 0.5)\nrgb(from red calc(r * 0.5) 0 0) => color(srgb 0.5 0 0)", &EvalContext::default());
}

#[test]
fn empty_mix_returns_transparent_without_panicking() {
    let mixed = super::mix::mix_many(
        super::mix::Interpolation::default_oklab(),
        &[],
        super::mix::NORMALIZE_WEIGHTS | super::mix::RESULT_MODERN,
    );
    assert_eq!(mixed.to_rgba8()[3], 0);
    let one = super::mix::mix_many(
        super::mix::Interpolation::default_oklab(),
        &[(Color::from_rgba8([10, 20, 30, 255]), 1.0)],
        super::mix::NORMALIZE_WEIGHTS | super::mix::RESULT_MODERN,
    );
    assert_eq!(one.to_rgba8()[0], 10);
}

#[test]
fn color_parse_respects_caller_depth() {
    let eval = EvalContext::default();
    let limits = StyleLimits::default();
    assert!(parse_specified_color_at_depth("red", false, &eval, &limits, 33).is_some());
    assert!(parse_specified_color_at_depth("red", false, &eval, &limits, 129).is_none());
    assert!(
        parse_specified_color_at_depth("light-dark(red, blue)", false, &eval, &limits, 0).is_some()
    );
    assert!(
        parse_specified_color_at_depth("light-dark(red, blue)", false, &eval, &limits, 32)
            .is_some()
    );
    assert!(
        parse_specified_color_at_depth("light-dark(red, blue)", false, &eval, &limits, 128)
            .is_none()
    );
}

#[test]
fn color_container_units_fall_back_to_viewport() {
    let wide = EvalContext::default();
    let narrow = EvalContext {
        container_width: 100.0,
        ..EvalContext::default()
    };
    assert_opt_table("color(srgb calc(sign(2cqw - 10px)) 0 0) => color(srgb 1 0 0)\ncolor(srgb calc(sign(2svw - 10px)) 0 0) => color(srgb 1 0 0)\ncolor(srgb calc(sign(2cqw - 30px)) 0 0) => color(srgb -1 0 0)", &wide);
    assert_opt_table(
        "color(srgb calc(sign(2cqw - 10px)) 0 0) => color(srgb -1 0 0)",
        &narrow,
    );
}

#[test]
fn nested_mixes_are_tokenized_once() {
    let tokens = |depth: usize| {
        let nested = (0..depth).fold("red".to_owned(), |inner, _| {
            format!("color-mix(in srgb, {inner}, blue)")
        });
        let before = crate::test_support::work();
        assert!(plain(&nested).is_some(), "{depth}");
        crate::test_support::work() - before
    };
    let (short, long) = (tokens(8), tokens(16));
    assert!(short > 0 && long < short * 5 / 2, "{short} -> {long}");
}
