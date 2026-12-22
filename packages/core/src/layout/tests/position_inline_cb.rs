// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

//! Wave 9: out-of-flow positioning against an inline containing block and the
//! static position of inline-level out-of-flow boxes. A relative inline's
//! padding box is the containing block, and an inline box's height is its
//! font's ascent plus descent, not its `line-height` (CSS 2.1 §10.6.1).

use crate::DomHandle;

fn rect_of(html: &str, selector: &str) -> (f32, f32, f32, f32) {
    let dom = DomHandle::new(html, "https://example.test/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let id = dom.query_selector(selector).unwrap_or(-1);
    assert!(id > 0, "selector must match: {selector}");
    dom.test_get_inline_aware_rect(id as u32)
}

fn assert_close(got: f32, want: f32, label: &str) {
    assert!((got - want).abs() < 0.5, "{label}: got {got}, want {want}");
}

fn assert_rect(got: (f32, f32, f32, f32), want: (f32, f32, f32, f32), label: &str) {
    assert_close(got.0, want.0, &format!("{label} x"));
    assert_close(got.1, want.1, &format!("{label} y"));
    assert_close(got.2, want.2, &format!("{label} width"));
    assert_close(got.3, want.3, &format!("{label} height"));
}

/// The ascent and descent, in px, of the harness's default `serif` face (Noto Serif) at
/// `font_size`: 1069 and 293 units per 1000. An inline box's height is this content area plus
/// its vertical padding, not its `line-height` (CSS 2.1 §10.6.1).
fn noto_metrics(font_size: f32) -> (f32, f32) {
    (font_size * 1069.0 / 1000.0, font_size * 293.0 / 1000.0)
}

/// The y of a `top: -20px` box inside a relative span on the second line of a 20px/20px block:
/// the line starts at y=20, its baseline sits the ascent plus the negative half-leading below
/// that, and the span's content box starts one ascent above its baseline.
fn second_line_inset_top() -> f32 {
    let (ascent, descent) = noto_metrics(20.0);
    let baseline = 20.0 + ascent + (20.0 - (ascent + descent)) / 2.0;
    baseline - ascent - 20.0
}

/// Two lines of 20px text; the relative span sits on the second line, whose
/// line starts at y=20. A `top` inset of -20px measures from the span's content
/// box, one ascent above the baseline, so the box lands a little above the
/// container's top rather than exactly on it.
const RELATIVE_SPAN_ON_SECOND_LINE: &str = r#"<!DOCTYPE html><body style="margin:0">
  <div style="width:200px;font-size:20px;line-height:20px">
    xxxxx<br>
    <span style="position:relative">AA<b id="t" style="display:inline;position:absolute;width:10px;height:10px;top:-20px"></b></span>
  </div>"#;

#[test]
fn inline_level_abspos_measures_top_from_the_relative_span() {
    let (_, y, _, _) = rect_of(RELATIVE_SPAN_ON_SECOND_LINE, "#t");
    assert_close(
        y,
        second_line_inset_top(),
        "the box's containing block is the span's second-line fragment",
    );
}

#[test]
fn block_level_abspos_measures_top_from_the_relative_span() {
    // An out-of-flow block child of an inline does not break up the inline
    // flow, so it reaches the inline root through the missing-candidate pass.
    let html = r#"<!DOCTYPE html><body style="margin:0">
      <div style="width:200px;font-size:20px;line-height:20px">
        xxxxx<br>
        <span style="position:relative">AA<div id="t" style="position:absolute;width:10px;height:10px;top:-20px"></div></span>
      </div>"#;
    let (_, y, _, _) = rect_of(html, "#t");
    assert_close(
        y,
        second_line_inset_top(),
        "block-level abspos in a relative inline",
    );
}

#[test]
fn rtl_abspos_measures_top_from_the_relative_span() {
    let html = r#"<!DOCTYPE html><body style="margin:0">
      <div dir="rtl" style="width:200px;font-size:20px;line-height:20px">
        xxxxx<br>
        <span style="position:relative">AA<b id="t" style="display:inline;position:absolute;width:10px;height:10px;top:-20px"></b></span>
      </div>"#;
    let (_, y, _, _) = rect_of(html, "#t");
    assert_close(
        y,
        second_line_inset_top(),
        "RTL relative inline containing block",
    );
}

#[test]
fn abspos_in_a_static_span_stays_with_the_inline_root() {
    // Negative control: an unpositioned span is not a containing block, so the
    // box still measures `top` from the inline root's top.
    let html = r#"<!DOCTYPE html><body style="margin:0">
      <div style="width:200px;font-size:20px;line-height:20px">
        xxxxx<br>
        <span>AA<b id="t" style="display:inline;position:absolute;width:10px;height:10px;top:-20px"></b></span>
      </div>"#;
    let (_, y, _, _) = rect_of(html, "#t");
    assert_close(y, -20.0, "static span must not become a containing block");
}

#[test]
fn abspos_outside_the_span_is_untouched() {
    // Negative control: only descendants of the relative span use its rectangle.
    let html = r#"<!DOCTYPE html><body style="margin:0">
      <div style="width:200px;font-size:20px;line-height:20px">
        xxxxx<br>
        <span style="position:relative">AA</span><b id="t" style="display:inline;position:absolute;width:10px;height:10px;top:-20px"></b>
      </div>"#;
    let (_, y, _, _) = rect_of(html, "#t");
    assert_close(y, -20.0, "a sibling of the span keeps the root's area");
}

#[test]
fn fixed_abspos_in_a_relative_span_is_not_claimed_by_it() {
    // Negative control: a plain relative inline span does not establish a fixed
    // containing block, so the box stays at the viewport's (10, 10).
    let html = r#"<!DOCTYPE html><body style="margin:0">
      <div style="width:200px;font-size:20px;line-height:20px">
        xxxxx<br>
        <span style="position:relative">AA<b id="t" style="display:inline;position:fixed;width:10px;height:10px;top:10px;left:10px"></b></span>
      </div>"#;
    let (x, y, _, _) = rect_of(html, "#t");
    assert_close(x, 10.0, "fixed box x");
    assert_close(y, 10.0, "fixed box y");
}

// --- Inline-level static position in a block container -------------------

fn inline_abspos_rect(container_style: &str, extra: &str) -> (f32, f32, f32, f32) {
    let html = format!(
        r#"<!DOCTYPE html><body style="margin:0">
          <div style="position:relative;width:100px;height:100px;{container_style}">
            {extra}
            <div id="t" style="display:inline;position:absolute;width:50px;height:50px"></div>
          </div>"#
    );
    rect_of(&html, "#t")
}

#[test]
fn inline_level_abspos_static_x_avoids_a_leading_float() {
    let (x, y, _, _) = inline_abspos_rect(
        "",
        r#"<div style="height:50px"></div><div style="float:left;width:50px;height:50px"></div>"#,
    );
    assert_close(x, 50.0, "static x must clear the leading float");
    assert_close(y, 50.0, "static y is the line below the inflow block");
}

#[test]
fn inline_level_abspos_static_x_honours_text_align() {
    for (align, want_x) in [("left", 50.0), ("right", 100.0), ("center", 75.0)] {
        let (x, y, _, _) = inline_abspos_rect(
            &format!("text-align:{align}"),
            r#"<div style="height:50px"></div><div style="float:left;width:50px;height:50px"></div>"#,
        );
        assert_close(x, want_x, &format!("text-align:{align} static x"));
        assert_close(y, 50.0, &format!("text-align:{align} static y"));
    }
}

#[test]
fn inline_level_abspos_static_x_honours_first_line_text_indent() {
    let (x, y, _, _) = inline_abspos_rect("text-indent:30px", "");
    assert_close(x, 30.0, "first line is indented");
    assert_close(y, 0.0, "box sits on the first line");
}

#[test]
fn text_indent_does_not_apply_after_the_first_line() {
    // Negative control: `text-indent` only shifts the first line.
    let (x, y, _, _) = inline_abspos_rect("text-indent:30px", r#"<div style="height:10px"></div>"#);
    assert_close(x, 0.0, "second line is not indented");
    assert_close(y, 10.0, "box sits below the inflow block");
}

#[test]
fn block_level_abspos_ignores_float_text_align_and_text_indent() {
    // Negative control: block-level out-of-flow boxes keep the container's
    // content edge and are not moved by inline static-position rules.
    let html = r#"<!DOCTYPE html><body style="margin:0">
      <div style="position:relative;width:100px;height:100px;text-align:center;text-indent:30px">
        <div style="float:left;width:50px;height:50px"></div>
        <div id="t" style="position:absolute;width:50px;height:50px"></div>
      </div>"#;
    let (x, y, _, _) = rect_of(html, "#t");
    assert_close(x, 0.0, "block-level static x is the content edge");
    assert_close(y, 0.0, "block-level static y is the container top");
}

// --- The inline containing-block rectangle --------------------------------

/// A single-line relative span whose in-flow content is one 80px inline-block.
fn single_line_span(dir: &str) -> String {
    format!(
        r#"<!DOCTYPE html><body style="margin:0;line-height:20px">
          <div style="position:relative;width:200px;height:100px;{dir}">
            <span style="position:relative">
              <span style="display:inline-block;width:80px;height:20px"></span>
              <div id="t" style="position:absolute;inset:0"></div>
            </span>
          </div>"#
    )
}

#[test]
fn a_relative_span_is_the_containing_block_of_an_inset_zero_child() {
    // The 20px inline-block sits on the baseline, so the span's fragment has its baseline at
    // y=20. Its content area starts one ascent above that and is ascent + descent tall; the
    // 20px line height does not size the inline box.
    let (ascent, descent) = noto_metrics(16.0);
    assert_rect(
        rect_of(&single_line_span(""), "#t"),
        (0.0, 20.0 - ascent, 80.0, ascent + descent),
        "single-line span",
    );
}

#[test]
fn an_rtl_relative_span_uses_its_first_right_and_last_left_edges() {
    let (ascent, descent) = noto_metrics(16.0);
    assert_rect(
        rect_of(&single_line_span("direction:rtl"), "#t"),
        (120.0, 20.0 - ascent, 80.0, ascent + descent),
        "RTL single-line span",
    );
}

#[test]
fn a_fragmented_relative_span_bounds_its_child_across_lines() {
    let ltr = r#"<!DOCTYPE html><body style="margin:0;line-height:20px">
      <div style="position:relative;width:100px;height:100px">
        <span style="position:relative">
          <span style="display:inline-block;width:60px;height:20px"></span><br>
          <span style="display:inline-block;width:40px;height:20px"></span>
          <div id="t" style="position:absolute;inset:0"></div>
        </span>
      </div>"#;
    // Each line's baseline sits at the bottom of its 20px inline-block, so the first is at
    // y=20 and the second one line box lower. The first line box is 24px: 20px above the
    // baseline plus the strut's 3.792px descent, quantized to whole pixels.
    let (ascent, descent) = noto_metrics(16.0);
    assert_rect(
        rect_of(ltr, "#t"),
        (0.0, 20.0 - ascent, 40.0, 24.0 + ascent + descent),
        "LTR fragmented span",
    );

    let rtl = r#"<!DOCTYPE html><body style="margin:0;line-height:20px">
      <div style="position:relative;width:100px;height:100px;direction:rtl">
        <span style="position:relative">
          <span style="display:inline-block;width:60px;height:20px"></span><br>
          <span style="display:inline-block;width:40px;height:20px"></span>
          <div id="t" style="position:absolute;inset:0"></div>
        </span>
      </div>"#;
    assert_rect(
        rect_of(rtl, "#t"),
        (60.0, 20.0 - ascent, 40.0, 24.0 + ascent + descent),
        "RTL fragmented span",
    );
}

#[test]
fn percentage_width_resolves_against_the_inline_containing_block() {
    let ltr = r#"<!DOCTYPE html><body style="margin:0;line-height:20px">
      <div style="position:relative;width:200px;height:100px">
        <span style="position:relative">
          <span style="display:inline-block;width:80px;height:20px"></span>
          <div id="t" style="position:absolute;top:0;left:0;width:80%;height:10px"></div>
        </span>
      </div>"#;
    let (ascent, _) = noto_metrics(16.0);
    assert_rect(
        rect_of(ltr, "#t"),
        (0.0, 20.0 - ascent, 64.0, 10.0),
        "LTR percentage width",
    );

    let rtl = r#"<!DOCTYPE html><body style="margin:0;line-height:20px">
      <div style="position:relative;width:200px;height:100px;direction:rtl">
        <span style="position:relative">
          <span style="display:inline-block;width:80px;height:20px"></span>
          <div id="t" style="position:absolute;top:0;right:0;width:80%;height:10px"></div>
        </span>
      </div>"#;
    assert_rect(
        rect_of(rtl, "#t"),
        (136.0, 20.0 - ascent, 64.0, 10.0),
        "RTL percentage width",
    );
}

// --- `calc()` text-indent must not dangle ---------------------------------

/// A `calc()` `text-indent` used to be converted from a temporary `TextIndent`
/// clone. `convert::length_percentage` keeps a raw pointer into the source value
/// for `calc()`, which dangled after the clone dropped and Taffy dereferenced.
/// These regressions put `calc()` `text-indent` and `margin-left` together.
#[test]
fn calc_text_indent_and_margin_resolve_together() {
    for (value, want) in [("min(20px, 10%)", "10px"), ("max(20px, 10%)", "20px")] {
        let html = format!(
            r#"<!DOCTYPE html><body style="margin:0">
              <div style="width:100px">
                <div id="target" style="text-indent:{value};margin-left:{value}"></div>
              </div></body>"#
        );
        let dom = DomHandle::new(&html, "https://example.test/");
        dom.set_viewport(800, 600);
        dom.resolve_layout();
        let id = crate::test_support::query_selector_id(&dom, "#target");
        assert_eq!(
            dom.computed_style_value(id, "margin-left").as_deref(),
            Some(want),
            "text-indent:{value} used margin-left"
        );
        let want_px: f32 = want.trim_end_matches("px").parse().unwrap();
        let (x, _, _, _) = dom.test_get_inline_aware_rect(id);
        assert_close(x, want_px, &format!("text-indent:{value} target x"));

        // The indent itself must resolve from the same borrowed value, not just the margin.
        let (indent_x, _, _, _) = inline_abspos_rect(&format!("text-indent:{value}"), "");
        assert_close(
            indent_x,
            want_px,
            &format!("text-indent:{value} inline-level static x"),
        );
    }
}

#[test]
fn plain_text_indent_still_offsets_an_inline_level_abspos() {
    // Negative control: the borrowed, non-`calc` path keeps working.
    let (x, y, _, _) = inline_abspos_rect("text-indent:15px", "");
    assert_close(x, 15.0, "first line is indented by 15px");
    assert_close(y, 0.0, "box sits on the first line");
}

#[test]
fn inline_abspos_static_position_includes_the_relative_inline_offset() {
    let html = |span_style: &str| {
        format!(
            r#"<!DOCTYPE html><style>body{{margin:0}}b{{display:inline-block;width:20px;height:20px}}i{{position:absolute;width:5px;height:5px}}</style><div style="position:relative;font:20px/20px Ahem;width:200px"><b></b><span style="{span_style}"><b></b><i id=i></i><b id=b2></b></span></div>"#
        )
    };
    let relative = html("position:relative;left:3px;top:4px");
    let i = rect_of(&relative, "#i");
    let b2 = rect_of(&relative, "#b2");
    assert_close(i.0, 43.0, "relative inline static x");
    assert_close(i.1, b2.1, "relative inline static y");
    let plain = html("");
    let i = rect_of(&plain, "#i");
    let b2 = rect_of(&plain, "#b2");
    assert_close(i.0, 40.0, "plain inline static x");
    assert_close(i.1, b2.1, "plain inline static y");
}

#[test]
fn a_right_float_narrows_the_line_from_the_other_side() {
    let html = r#"<!DOCTYPE html><body style="margin:0;line-height:20px">
      <div style="position:relative;width:100px;height:100px;text-align:center">
        <div style="height:50px"></div>
        <div style="float:right;width:50px;height:50px"></div>
        <div id="t" style="display:inline;position:absolute;width:10px;height:10px"></div>
      </div>"#;
    assert_rect(
        rect_of(html, "#t"),
        (25.0, 50.0, 10.0, 10.0),
        "right-float band",
    );
}
