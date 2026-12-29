// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

fn check(css: &str, body: &str) {
    let html =
        format!("<!doctype html><html><head><style>{css}</style></head><body>{body}</body></html>");
    let report = crate::compare_html(&html);
    assert!(
        report.elements_compared > 0,
        "no elements compared\n{}",
        crate::format_report(&report)
    );
    assert_eq!(
        report.unknown_mismatches(),
        0,
        "Stylo vs Sand mismatches:\n{}",
        crate::format_report(&report)
    );
}

#[test]
fn ua_defaults_and_typography_inheritance() {
    let css = r#"
body { color: rgb(20, 30, 40); font-size: 16px; line-height: 24px; }
.inherit { text-align: center; white-space: pre-wrap; }
"#;
    let body = r#"
<div class="inherit">
  <p>para <span>text</span></p>
  <h1>head</h1>
  <ul><li>one</li></ul>
  <p><strong>bold</strong> <em>ital</em></p>
</div>
"#;
    check(css, body);
}

#[test]
fn box_model_sizing_and_border_none_zeroing() {
    let css = r#"
.box { width: 200px; height: 100px; padding: 10px 20px; border: 4px solid #333; margin: 5px 10px 15px 20px; }
.border-box { box-sizing: border-box; width: 50%; height: 30%; padding: 1em; border: 2px solid; }
.none { width: 120px; border-width: 8px; border-style: none; }
.hidden { border: 6px solid; border-left-style: hidden; border-right-width: 0; }
"#;
    let body = r#"
<div class="box">box</div>
<div class="border-box">border box</div>
<div class="none">none</div>
<div class="hidden">hidden</div>
"#;
    check(css, body);
}

#[test]
fn flexbox_properties() {
    let css = r#"
.row { display: flex; flex-direction: row-reverse; flex-wrap: wrap; }
.col { display: inline-flex; flex-direction: column; flex-wrap: nowrap; }
.grow { flex-grow: 2; flex-shrink: 0.5; order: 3; }
.shrink { flex-grow: 0; flex-shrink: 0; order: -1; }
"#;
    let body = r#"
<div class="row"><span class="grow">a</span><span class="shrink">b</span></div>
<div class="col"><div class="grow">c</div><div class="shrink">d</div></div>
"#;
    check(css, body);
}

#[test]
fn origins_specificity_important_and_inline() {
    let css = r#"
p { color: rgb(255, 0, 0); width: 10px; }
.card { color: rgb(0, 0, 255); width: 20px; }
p.card { width: 25px; }
#hero { color: rgb(0, 128, 0); width: 30px; }
.imp { color: rgb(128, 0, 128) !important; }
.later { margin-top: 1px; }
.later { margin-top: 2px; }
"#;
    let body = r#"
<p class="card" id="hero">id wins</p>
<p class="card" style="color: rgb(255, 165, 0)">inline wins</p>
<p class="card imp" style="color: rgb(255, 165, 0)">important wins</p>
<p class="card imp" style="color: rgb(255, 165, 0) !important">inline important wins</p>
<p class="card later">order</p>
"#;
    check(css, body);
}

#[test]
fn cascade_layers_normal_and_important() {
    let css = r#"
@layer base, theme;
@layer base { .normal { color: rgb(255, 0, 0); } .imp { color: rgb(255, 0, 0) !important; } }
@layer theme { .normal { color: rgb(0, 0, 255); } .imp { color: rgb(0, 0, 255) !important; } }
.normal { color: rgb(0, 128, 0); }
.imp { color: rgb(0, 128, 0) !important; }
"#;
    let body = r#"
<p class="normal">unlayered normal wins</p>
<p class="imp">first layer important wins</p>
"#;
    check(css, body);
}

#[test]
fn media_queries_and_supports_conditions() {
    let css = r#"
@media screen { .a { color: rgb(255, 0, 0); } }
@media print { .a { color: rgb(0, 0, 255); } }
@media (min-width: 800px) { .b { width: 100px; } }
@media (max-width: 400px) { .b { width: 200px; } }
@supports (display: flex) { .c { display: flex; } }
@supports not (display: flex) { .c { display: block; } }
@supports (unknown-prop: 1px) { .d { color: rgb(255, 0, 0); } }
.d { color: rgb(0, 128, 0); }
"#;
    let body = r#"
<div class="a">screen</div>
<div class="b">wide</div>
<div class="c">supports</div>
<div class="d">unknown</div>
"#;
    check(css, body);
}

#[test]
fn color4_current_color_and_opacity() {
    let css = r#"
.a { color: rgb(10 20 30 / 50%); background-color: hsl(120 100% 50% / 75%); }
.b { color: #112233cc; background-color: hwb(120 0% 0%); }
.c { color: rgb(255 0 0); background-color: currentColor; }
.d { color: rgba(0, 128, 255, 0.5); background-color: transparent; opacity: 0.25; }
"#;
    let body = r#"
<div class="a">a</div>
<div class="b">b</div>
<div class="c">c</div>
<div class="d">d</div>
"#;
    check(css, body);
}

#[test]
fn values4_units_and_math_functions() {
    let css = r#"
.em { font-size: 10px; width: 4em; height: 2em; }
.rem { width: 2rem; height: 1rem; }
.viewport { width: 50vw; height: 25vh; padding: 5vw 2vh; }
.calc { font-size: 10px; width: calc(10px + 2em); height: calc(50% + 10px); }
.min { width: min(100px, 10em); }
.max { width: max(50px, 5vw); }
.clamp { width: clamp(30px, 10vw, 80px); }
"#;
    let body = r#"
<div class="em">em</div>
<div class="rem">rem</div>
<div class="viewport">vw</div>
<div class="calc">calc</div>
<div class="min">min</div>
<div class="max">max</div>
<div class="clamp">clamp</div>
"#;
    check(css, body);
}

#[test]
fn custom_properties_var_fallbacks_and_cycle_iacvt() {
    let css = r#"
:root { --space: 8px; --pad: var(--space); --accent: rgb(200 30 40); }
.a { padding: var(--pad) var(--space); color: var(--accent); }
.b { width: var(--missing, 50px); margin-top: var(--missing, var(--space)); }
.cycle { --x: var(--y); --y: var(--x); color: var(--x); }
.parent { color: rgb(10, 20, 30); }
"#;
    let body = r#"
<div class="a">a</div>
<div class="b">b</div>
<div class="parent"><p class="cycle">cycle</p></div>
"#;
    check(css, body);
}

#[test]
fn presentational_hints_table_img_and_dir() {
    let css = r#"
table { border-collapse: separate; }
td { color: rgb(10, 20, 30); }
"#;
    let body = r##"
<table border="2" cellpadding="4" bgcolor="#ffeecc">
  <tr><td>cell</td></tr>
</table>
<img width="120" height="60" hspace="5" vspace="3" alt="pic">
<div dir="rtl"><p>rtl text</p></div>
"##;
    check(css, body);
}

#[test]
fn logical_properties_ltr_and_rtl() {
    let css = r#"
.ltr { direction: ltr; inline-size: 120px; block-size: 40px;
  margin-inline-start: 10px; margin-inline-end: 20px;
  margin-block-start: 5px; margin-block-end: 7px;
  padding-inline-start: 3px; padding-inline-end: 4px;
  border-inline-start-width: 2px; border-inline-start-style: solid;
  border-inline-end-width: 1px; border-inline-end-style: solid; }
.rtl { direction: rtl; inline-size: 90px; block-size: 30px;
  margin-inline-start: 11px; margin-inline-end: 21px;
  margin-block-start: 6px; margin-block-end: 8px;
  padding-inline-start: 5px; padding-inline-end: 6px;
  border-inline-start-width: 3px; border-inline-start-style: solid;
  border-inline-end-width: 2px; border-inline-end-style: solid; }
"#;
    let body = r#"
<div class="ltr">ltr</div>
<div class="rtl">rtl</div>
"#;
    check(css, body);
}

#[test]
fn complex_selectors_is_where_not_nth_attr_combinators() {
    let css = r#"
ul > li:nth-child(2n+1) { color: rgb(255, 0, 0); }
li:not(.skip) { margin-top: 2px; }
:is(.a, .b) { width: 30px; }
:where(.a) { width: 40px; }
[data-kind^="x"] { background-color: rgb(17, 34, 51); }
li + li { padding-top: 3px; }
p ~ span { color: rgb(0, 0, 255); }
[data-kind="V v" i] { height: 12px; }
ul li { margin-bottom: 4px; }
"#;
    let body = r#"
<div class="a">a</div>
<ul>
  <li class="a" data-kind="x-ray">one</li>
  <li class="skip" data-kind="v v">two</li>
  <li class="b">three</li>
</ul>
<p>p</p><span>span</span>
"#;
    check(css, body);
}

#[test]
fn grid_tracks_lines_areas_and_auto_flow() {
    let css = r#"
.grid {
  display: grid;
  grid-template-columns: 100px 1fr repeat(2, 50px);
  grid-template-rows: auto minmax(40px, 1fr);
  grid-auto-flow: column dense;
  grid-column: 1 / 3;
  grid-row: 2 / span 2;
  grid-template-areas: "hd hd" "nav main";
}
"#;
    let body = r#"<div class="grid">grid</div>"#;
    check(css, body);
}

#[test]
fn shadows_transforms_filters_and_clip_path() {
    let css = r#"
.fx {
  box-shadow: 2px 4px 6px 1px rgb(10, 20, 30), inset 0 1px 2px rgb(0, 0, 0);
  text-shadow: 1px 2px 3px rgb(255, 0, 0);
  transform: translate(10px, 20px) scale(2) rotate(45deg);
  filter: blur(4px) opacity(0.5);
}
"#;
    let body = r#"<div class="fx">effects</div>"#;
    check(css, body);
}

#[test]
fn outline_width_uses_computed_width_for_transparent_and_none() {
    let css = r#"
.a { outline: 2px solid transparent; }
.b { outline: 3px solid rgb(10, 20, 30); }
.c { outline-width: 8px; outline-style: none; }
.d { outline: 1px solid red; outline-style: none; }
"#;
    let body = r#"
<div class="a">a</div>
<div class="b">b</div>
<div class="c">c</div>
<div class="d">d</div>
"#;
    check(css, body);
}

#[test]
fn font_size_reports_computed_size_with_size_adjust() {
    let css = r#"
.a { font-size: 16px; font-size-adjust: 0.52; }
.b { font-size: 20px; font-size-adjust: 0.52; }
.c { font-size: 16px; }
"#;
    let body = r#"
<div class="a">a</div>
<div class="b">b</div>
<div class="c">c</div>
"#;
    check(css, body);
}

#[test]
fn translate_calc_matches_linear_px_percent() {
    let css = r#"
.a { transform: translateX(calc(-16px + -100%)); }
.b { transform: translate(calc(10px + 50%), 4px); }
"#;
    let body = r#"
<div class="a">a</div>
<div class="b">b</div>
"#;
    check(css, body);
}
