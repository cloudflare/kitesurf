// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! HTML `cellspacing` and `cellpadding` presentational hints on tables.
//! https://html.spec.whatwg.org/multipage/rendering.html#tables-2

use crate::DomHandle;

fn document(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn computed(dom: &DomHandle, selector: &str, property: &str) -> String {
    let id = crate::test_support::query_selector_id(dom, selector);
    dom.computed_style_value(id, property)
        .unwrap_or_else(|| panic!("{property} has no computed value for {selector}"))
}

fn padding(dom: &DomHandle, selector: &str) -> [String; 4] {
    [
        computed(dom, selector, "padding-top"),
        computed(dom, selector, "padding-right"),
        computed(dom, selector, "padding-bottom"),
        computed(dom, selector, "padding-left"),
    ]
}

// Control: without the attributes the UA sheet supplies these, so the
// hints below are what changes them.
#[test]
fn without_the_attributes_the_ua_defaults_apply() {
    let dom = document(r#"<!DOCTYPE html><table id="t"><tr><td id="cell">a</td></tr></table>"#);

    assert_eq!(computed(&dom, "#t", "border-spacing"), "2px");
    assert_eq!(padding(&dom, "#cell"), ["1px", "1px", "1px", "1px"]);
}

#[test]
fn zero_cellspacing_and_cellpadding_override_the_ua_defaults() {
    let dom = document(
        r#"<!DOCTYPE html><table id="t" cellspacing="0" cellpadding="0">
             <tr><td id="a">a</td><td id="b">b</td></tr>
           </table>"#,
    );

    assert_eq!(computed(&dom, "#t", "border-spacing"), "0px");
    assert_eq!(padding(&dom, "#a"), ["0px", "0px", "0px", "0px"]);
    assert_eq!(padding(&dom, "#b"), ["0px", "0px", "0px", "0px"]);
}

#[test]
fn cellspacing_and_cellpadding_map_their_pixel_values() {
    let dom = document(
        r#"<!DOCTYPE html><table id="t" cellspacing="6" cellpadding="4">
             <tr><td id="a">a</td><th id="b">b</th></tr>
           </table>"#,
    );

    assert_eq!(computed(&dom, "#t", "border-spacing"), "6px");
    assert_eq!(padding(&dom, "#a"), ["4px", "4px", "4px", "4px"]);
    assert_eq!(padding(&dom, "#b"), ["4px", "4px", "4px", "4px"]);
}

#[test]
fn author_padding_overrides_cellpadding() {
    let dom = document(
        r#"<!DOCTYPE html><style>td { padding: 10px }</style>
           <table id="t" cellpadding="0"><tr><td id="a">a</td></tr></table>"#,
    );

    assert_eq!(padding(&dom, "#a"), ["10px", "10px", "10px", "10px"]);
}

#[test]
fn a_nested_table_uses_its_own_cellpadding() {
    let dom = document(
        r#"<!DOCTYPE html>
           <table cellpadding="10"><tr><td id="outer">
             <table cellpadding="0"><tr><td id="inner">x</td></tr></table>
           </td></tr></table>"#,
    );

    assert_eq!(padding(&dom, "#outer"), ["10px", "10px", "10px", "10px"]);
    assert_eq!(padding(&dom, "#inner"), ["0px", "0px", "0px", "0px"]);
}
