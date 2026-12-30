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
fn display_none_and_hidden_attr_parity() {
    let css = r#"
.off { display: none; }
.off .child { color: rgb(1, 2, 3); font-size: 21px; }
.shown { display: block; }
"#;
    let body = r#"
<div class="off"><span class="child">hidden text</span></div>
<div hidden><p>hidden attr</p></div>
<div hidden="until-found"><p>until found</p></div>
<p hidden="UNTIL-FOUND">case insensitive</p>
<span hidden>span hidden</span>
<div class="shown">shown</div>
"#;
    check(css, body);
}

#[test]
fn calc_nested_units_and_negative_clamping() {
    let css = r#"
.wrap { font-size: 10px; }
.nested { width: calc((10px + 2em) * 2); height: calc(50% + 2 * (10px - 4px)); }
.clamped { width: clamp(0px, 2vw - 100px, 80px); height: max(10px, -5px); }
.neg-pad { font-size: 10px; padding-left: max(-8px, 0px); padding-right: clamp(0px, -1em, 4px); padding-top: calc(4px - 10px + 6px); }
.neg-margin { margin-left: calc(-2em + 1vw); margin-top: min(-4px, 2px); }
"#;
    let body = r#"
<div class="wrap">
  <div class="nested">nested</div>
  <div class="clamped">clamped</div>
  <div class="neg-pad">neg pad</div>
  <div class="neg-margin">neg margin</div>
</div>
"#;
    check(css, body);
}

#[test]
fn css_parse_error_recovery_and_escaped_identifiers() {
    let css = r#"
} .bad { color: ; width: 30px; }
..bogus { color: rgb(255, 0, 0); }
.ok { color: rgb(1, 2, 3); padding-left: 6px; }
.a\:b { height: 40px; }
#\31 23 { width: 50px; }
.x\+y { margin-left: 7px; }
.unknown { bogus-prop: 1px; display: flex; }
"#;
    let body = r#"
<div class="bad">bad</div>
<div class="ok">ok</div>
<div class="a:b">colon</div>
<div class="x+y">plus</div>
<div id="123">digits</div>
<div class="unknown">unknown</div>
"#;
    check(css, body);
}

#[test]
fn border_shorthand_and_style_none_width_zeroing() {
    let css = r#"
.a { border: 4px solid #333; }
.b { border: solid; }
.c { border: 2px; }
.d { border-width: 5px; border-style: solid none dashed hidden; }
.e { border-left: 0 solid; border-right-width: 8px; border-right-style: none; }
.f { border: 6px dashed; border-bottom-style: none; }
"#;
    let body = r#"
<div class="a">a</div>
<div class="b">b</div>
<div class="c">c</div>
<div class="d">d</div>
<div class="e">e</div>
<div class="f">f</div>
"#;
    check(css, body);
}

#[test]
fn font_weight_bolder_lighter_and_em_compounding() {
    let css = r#"
.root { font-size: 20px; font-weight: 400; }
.em-1 { font-size: 1.5em; font-weight: bolder; }
.em-2 { font-size: 2em; font-weight: lighter; }
.b300 { font-weight: 300; }
.b300 .up { font-weight: bolder; }
.b600 { font-weight: 600; }
.b600 .up { font-weight: bolder; }
.b600 .down { font-weight: lighter; }
.b800 { font-weight: 800; }
.b800 .down { font-weight: lighter; }
.b400 .down { font-weight: lighter; }
"#;
    let body = r#"
<div class="root">
  <div class="em-1"><span class="em-2">compound</span></div>
</div>
<div class="b300"><span class="up">up</span></div>
<div class="b600"><span class="up">up</span><span class="down">down</span></div>
<div class="b800"><span class="down">down</span></div>
<div class="b400"><span class="down">down</span></div>
"#;
    check(css, body);
}

#[test]
fn has_and_nth_child_of_selector_parity() {
    let css = r#"
.card:has(> .badge) { width: 60px; }
.card:has(+ .tail) { color: rgb(0, 0, 255); }
div:has(.deep .leaf) { margin-left: 5px; }
li:nth-child(2 of .pick) { padding-left: 9px; }
li:nth-child(2n+1 of .pick) { height: 12px; }
"#;
    let body = r#"
<div class="card"><span class="badge">badge</span></div>
<div class="card"></div><div class="tail">tail</div>
<div class="deep"><span class="leaf">leaf</span></div>
<ul>
  <li class="pick">one</li>
  <li>skip</li>
  <li class="pick">two</li>
  <li class="pick">three</li>
</ul>
"#;
    check(css, body);
}

#[test]
fn abspos_fixed_and_float_display_blockification() {
    let css = r#"
.inline-abs { display: inline; position: absolute; }
.inline-fixed { display: inline; position: fixed; }
.inline-float { display: inline; float: left; }
.inline-block-float { display: inline-block; float: right; }
.inline-flex-abs { display: inline-flex; position: absolute; }
.inline-table-float { display: inline-table; float: left; }
.flex-parent { display: flex; }
.flex-parent .child { display: inline; }
.flex-parent .child-block { display: inline-block; }
"#;
    let body = r#"
<div class="inline-abs">abs</div>
<div class="inline-fixed">fixed</div>
<div class="inline-float">float</div>
<div class="inline-block-float">float</div>
<div class="inline-flex-abs">flex</div>
<div class="inline-table-float">table</div>
<div class="flex-parent"><span class="child">child</span><span class="child-block">child</span></div>
"#;
    check(css, body);
}

#[test]
fn css_nesting_and_scope_proximity_parity() {
    let css = r#"
.outer {
  color: rgb(10, 20, 30);
  & .inner { width: 40px; }
  &.active { height: 20px; }
  & > span { padding-left: 6px; }
}
@scope (.scope-outer) { span { width: 30px; } }
@scope (.scope-inner) { span { width: 50px; } }
@scope (.limit-outer) to (.limit-inner) { span { width: 70px; } }
"#;
    let body = r#"
<div class="outer active"><div class="inner">inner</div><span>direct</span></div>
<div class="scope-outer"><div class="scope-inner"><span>proximity</span></div></div>
<div class="limit-outer"><div class="limit-inner"><span>limited</span></div></div>
"#;
    check(css, body);
}

#[test]
fn css_wide_keywords_initial_inherit_unset_parity() {
    let css = r#"
.base { color: rgb(10, 20, 30); font-size: 20px; margin-left: 12px; background-color: rgb(200, 100, 50); }
.init { color: initial; font-size: initial; display: initial; margin-left: initial; background-color: initial; }
.inherit { color: inherit; font-size: inherit; display: inherit; margin-left: inherit; background-color: inherit; }
.unset { color: unset; font-size: unset; margin-left: unset; background-color: unset; border-left-style: solid; border-left-width: unset; }
"#;
    let body = r#"
<div class="base">
  <div class="init">init</div>
  <div class="inherit">inherit</div>
  <div class="unset">unset</div>
</div>
"#;
    check(css, body);
}

#[test]
fn table_and_form_ua_defaults_parity() {
    let css = r#"
form { margin: 0; }
td { color: rgb(10, 20, 30); }
"#;
    let body = r#"
<table><tr><td>cell one</td><td>cell two</td></tr></table>
<form>
  <fieldset>
    <legend>legend</legend>
    <input type="text" value="text">
    <textarea>area</textarea>
    <select><option>one</option><option>two</option></select>
  </fieldset>
</form>
"#;
    check(css, body);
}

#[test]
fn color_system_and_transparent_currentcolor_parity() {
    let css = r#"
.sys-canvas { color: CanvasText; background-color: Canvas; }
.sys-field { color: FieldText; background-color: Field; }
.sys-link { color: LinkText; background-color: VisitedText; }
.sys-gray { color: GrayText; background-color: ButtonText; }
.trans { color: transparent; background-color: transparent; opacity: 0.5; }
.cur { color: rgb(12, 34, 56); background-color: currentColor; }
.cur-child { color: currentColor; background-color: rgba(0, 0, 0, 0); }
"#;
    let body = r#"
<div class="sys-canvas">canvas</div>
<div class="sys-field">field</div>
<div class="sys-link">link</div>
<div class="sys-gray">gray</div>
<div class="trans">transparent</div>
<div class="cur"><span class="cur-child">current</span></div>
"#;
    check(css, body);
}

#[test]
fn overflow_visibility_zindex_and_outline_parity() {
    let css = r#"
.ov1 { overflow: hidden auto; }
.ov2 { overflow-x: scroll; overflow-y: hidden; }
.vis-parent { visibility: hidden; }
.vis-child { visibility: visible; }
.vis-collapse { visibility: collapse; }
.zi-pos { position: relative; z-index: 5; }
.zi-neg { position: absolute; z-index: -1; }
.zi-auto { position: fixed; z-index: auto; }
.out-solid { outline: 2px solid rgb(1, 2, 3); }
.out-none { outline: none; }
.out-thick { outline: thick dashed; }
.out-zero { outline: 0 solid; }
.out-hidden { outline: 4px solid; outline-style: hidden; }
"#;
    let body = r#"
<div class="ov1">one</div>
<div class="ov2">two</div>
<div class="vis-parent"><span class="vis-child">visible</span></div>
<div class="vis-collapse">collapse</div>
<div class="zi-pos">pos</div>
<div class="zi-neg">neg</div>
<div class="zi-auto">auto</div>
<div class="out-solid">solid</div>
<div class="out-none">none</div>
<div class="out-thick">thick</div>
<div class="out-zero">zero</div>
<div class="out-hidden">hidden</div>
"#;
    check(css, body);
}
