// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::limits::StyleLimits;
use crate::values::calc::EvalContext;

fn spec(input: &str) -> Option<SpecifiedColor> {
    parse_specified_color(input, &EvalContext::default(), &StyleLimits::default())
}

fn plain(input: &str) -> Option<ColorValue> {
    parse_color(input, &EvalContext::default(), &StyleLimits::default())
}

fn text(input: &str) -> Option<String> {
    let resolved = spec(input)?.resolve(Color::BLACK, &|_| Color::BLACK);
    let mut out = String::new();
    resolved.write(&mut out);
    Some(out)
}

fn text_eval(input: &str, eval: &EvalContext) -> Option<String> {
    let limits = StyleLimits::default();
    let resolved =
        parse_specified_color(input, eval, &limits)?.resolve(Color::BLACK, &|_| Color::BLACK);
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

fn assert_table(table: &str) {
    for line in table.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let (input, expected) = line.split_once(" => ").expect("case line");
        assert_eq!(text(input).as_deref(), Some(expected), "input: {input}");
    }
}

#[test]
fn keywords_hex_named_rgb_hsl_hwb() {
    // WPT CSS2/syntax/colors-007.html, css-color/parsing/color-computed-rgb.html,
    // hsl.html and hwb.html.
    assert_table("#000 => rgb(0, 0, 0)\n#000000 => rgb(0, 0, 0)\n#ff0000 => rgb(255, 0, 0)\n#ffffff => rgb(255, 255, 255)\n#00000080 => rgba(0, 0, 0, 0.5)\nblack => rgb(0, 0, 0)\nwhite => rgb(255, 255, 255)\nred => rgb(255, 0, 0)\ngreen => rgb(0, 128, 0)\nrebeccapurple => rgb(102, 51, 153)\ntransparent => rgba(0, 0, 0, 0)\ncurrentcolor => rgb(0, 0, 0)\nrgb(0, 0, 0) => rgb(0, 0, 0)\nr\\gb(00, 51, 102) => rgb(0, 51, 102)\nr\\67 b(00, 51, 102) => rgb(0, 51, 102)\nrgb(/* R */0, /* G */51, /* B */255) => rgb(0, 51, 255)\nrgb(0, calc(infinity), 0) => rgb(0, 255, 0)\nrgb(calc(-infinity), 0, 0) => rgb(0, 0, 0)\nrgb(calc(NaN), 0, 0) => rgb(0, 0, 0)\nrgb(calc(50% + (sign(1em - 10px) * 10%)), 0%, 0%, 50%) => rgba(153, 0, 0, 0.5)\nrgb(none none none) => color(srgb none none none)\nrgb(0 none 0) => color(srgb 0 none 0)\nrgb(clamp(none, 30, 33) 0 0) => rgb(30, 0, 0)\nhsl(120, 100%, 50%) => rgb(0, 255, 0)\nhsla(120, 100%, 50%, 0.5) => rgba(0, 255, 0, 0.5)\nhsl(0.5turn 100% 50%) => rgb(0, 255, 255)\nhsl(120 100% 50%) => rgb(0, 255, 0)\nhsl(none 100% 50%) => hsl(none 100% 50%)\nhsl(calc(infinity) 100% 50%) => rgb(255, 0, 0)\nhwb(0 0% 0%) => rgb(255, 0, 0)\nhwb(0 50% 50%) => rgb(128, 128, 128)\nhwb(calc(110deg + (sign(1em - 10px) * 10deg)) 30% 50% / 50%) => rgba(77, 128, 77, 0.5)\nhwb(120 30 50 / calc(0.75 + (sign(1em - 10px) * 0.1))) => rgba(77, 128, 77, 0.85)\nhwb(none 0% 100%) => hwb(none 0% 100%)");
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
    assert_opt_table("rgb(calc(1px * sibling-index()) 0 0) => invalid\nrgb(calc(1em / 1px) 0 0) => rgb(16, 0, 0)\nrgb(calc(1px / 1px) 0 0) => rgb(1, 0, 0)\nrgb(calc(50% * 2) 0 0) => rgb(255, 0, 0)", &EvalContext::default());
}

#[test]
fn color_parse_respects_caller_depth() {
    let eval = EvalContext::default();
    let limits = StyleLimits::default();
    assert!(parse_specified_color_at_depth("red", &eval, &limits, 33).is_some());
    assert!(parse_specified_color_at_depth("red", &eval, &limits, 129).is_none());
}
