// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS parsing and computed values for properties that used to be gated out
//! of the servo build: `orphans`/`widows`, `text-indent` keywords,
//! `text-autospace`, `text-wrap-style: pretty`, `color-interpolation-filters`,
//! `filter`/`backdrop-filter` URLs, and the CSS Text/Display 4 additions.

#![cfg(test)]

use crate::DomHandle;
use crate::test_support::query_selector_id;

fn document(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn computed(dom: &DomHandle, selector: &str, property: &str) -> String {
    let id = query_selector_id(dom, selector);
    dom.computed_style_value(id, property)
        .unwrap_or_else(|| panic!("{property} has no computed value for {selector}"))
}

/// Computed value of `property` on `#target` with the given declarations.
fn value_on(element: &str, declarations: &str, property: &str) -> String {
    let dom = document(&format!(
        "<!DOCTYPE html><html><head><style>#target {{ {declarations} }}</style></head>\
         <body><{element} id=\"target\"></{element}></body></html>"
    ));
    computed(&dom, "#target", property)
}

/// Computed value of `property` on a `div#target` with the given declarations.
fn value(declarations: &str, property: &str) -> String {
    value_on("div", declarations, property)
}

#[test]
fn orphans_and_widows_accept_positive_integers_only() {
    assert_eq!(value("orphans: 1", "orphans"), "1");
    assert_eq!(value("widows: 234", "widows"), "234");
    // A resolvable calc() is a valid <integer>.
    assert_eq!(value("orphans: calc(1 + 234)", "orphans"), "235");

    // Zero, negatives and keywords are invalid, so the declaration is dropped
    // and the initial value (2) applies.
    assert_eq!(value("orphans: 0", "orphans"), "2");
    assert_eq!(value("widows: -1", "widows"), "2");
    assert_eq!(value("widows: auto", "widows"), "2");
}

#[test]
fn orphans_widows_and_color_interpolation_filters_inherit() {
    let dom = document(
        "<!DOCTYPE html><html><head><style>\
         #parent { orphans: 3; widows: 4; color-interpolation-filters: sRGB; }\
         </style></head><body><div id=\"parent\"><span id=\"child\"></span></div></body></html>",
    );
    assert_eq!(computed(&dom, "#child", "orphans"), "3");
    assert_eq!(computed(&dom, "#child", "widows"), "4");
    assert_eq!(
        computed(&dom, "#child", "color-interpolation-filters"),
        "srgb"
    );
}

#[test]
fn column_height_and_column_wrap_compute() {
    assert_eq!(value("", "column-height"), "auto");
    assert_eq!(value("", "column-wrap"), "auto");
    assert_eq!(
        value("column-height: 45px; column-wrap: wrap", "column-height"),
        "45px"
    );
    assert_eq!(
        value("column-height: 45px; column-wrap: wrap", "column-wrap"),
        "wrap"
    );
}

#[test]
fn text_indent_parses_hanging_and_each_line() {
    assert_eq!(
        value("text-indent: 10px hanging each-line", "text-indent"),
        "10px hanging each-line"
    );
    // The keywords may come before the length.
    assert_eq!(
        value("text-indent: each-line 12px", "text-indent"),
        "12px each-line"
    );
    assert_eq!(
        value("text-indent: hanging 20px", "text-indent"),
        "20px hanging"
    );
    // Negative control: the plain length still works.
    assert_eq!(value("text-indent: 10px", "text-indent"), "10px");
}

#[test]
fn text_autospace_supports_punctuation_and_replace() {
    assert_eq!(
        value("text-autospace: punctuation", "text-autospace"),
        "punctuation"
    );
    assert_eq!(
        value("text-autospace: replace punctuation", "text-autospace"),
        "punctuation replace"
    );
    assert_eq!(
        value(
            "text-autospace: insert punctuation ideograph-alpha",
            "text-autospace"
        ),
        "ideograph-alpha punctuation insert"
    );
    // Negative control: `insert` and `replace` are mutually exclusive, so the
    // whole declaration is rejected and the initial value applies.
    assert_eq!(
        value("text-autospace: insert replace", "text-autospace"),
        "normal"
    );
}

#[test]
fn text_wrap_style_accepts_pretty() {
    assert_eq!(
        value("text-wrap-style: pretty", "text-wrap-style"),
        "pretty"
    );
    assert_eq!(
        value("text-wrap-style: balance", "text-wrap-style"),
        "balance"
    );
    // Negative control: unknown keywords still fall back to the initial value.
    assert_eq!(
        value("text-wrap-style: delicious", "text-wrap-style"),
        "auto"
    );
}

#[test]
fn color_interpolation_filters_keywords() {
    assert_eq!(
        value(
            "color-interpolation-filters: linearRGB",
            "color-interpolation-filters"
        ),
        "linearrgb"
    );
    assert_eq!(
        value(
            "color-interpolation-filters: sRGB",
            "color-interpolation-filters"
        ),
        "srgb"
    );
    assert_eq!(
        value(
            "color-interpolation-filters: auto",
            "color-interpolation-filters"
        ),
        "auto"
    );
    // Negative control: the initial value is linearrgb.
    assert_eq!(
        value(
            "color-interpolation-filters: nonsense",
            "color-interpolation-filters"
        ),
        "linearrgb"
    );
}

#[test]
fn display_flow_root_list_item_parses() {
    // A span has no UA `display` rule, so an invalid value falls back to the
    // property's initial value (`inline`).
    let display = |declarations: &str| value_on("span", declarations, "display");

    assert_eq!(
        display("display: flow-root list-item"),
        "flow-root list-item"
    );
    assert_eq!(
        display("display: list-item flow-root"),
        "flow-root list-item"
    );
    assert_eq!(
        display("display: inline flow-root list-item"),
        "inline flow-root list-item"
    );
    assert_eq!(
        display("display: block flow-root list-item"),
        "flow-root list-item"
    );

    // Negative controls: `list-item` only combines with flow/flow-root, and
    // two inside values are invalid.
    assert_eq!(display("display: ruby list-item"), "inline");
    assert_eq!(display("display: flow flow-root"), "inline");
}

#[test]
fn filter_and_backdrop_filter_accept_urls() {
    assert_eq!(
        value(
            "filter: blur(2px) url(\"https://test.example/f.svg#f\")",
            "filter"
        ),
        "blur(2px) url(\"https://test.example/f.svg#f\")"
    );
    assert_eq!(
        value(
            "backdrop-filter: url(\"https://test.example/b.svg#f\")",
            "backdrop-filter"
        ),
        "url(\"https://test.example/b.svg#f\")"
    );

    // Negative control: an unknown function is still rejected.
    assert_eq!(value("filter: nonsense", "filter"), "none");
}

#[test]
fn css_text_4_and_reading_flow_longhands_parse() {
    assert_eq!(
        value("text-align-all: match-parent", "text-align-all"),
        "match-parent"
    );
    assert_eq!(
        value("text-group-align: center", "text-group-align"),
        "center"
    );
    assert_eq!(
        value("reading-flow: flex-visual", "reading-flow"),
        "flex-visual"
    );

    assert_eq!(value("reading-order: -45", "reading-order"), "-45");
    assert_eq!(value("reading-order: calc(34.1)", "reading-order"), "34");

    // Negative controls: `reading-order` is an <integer>, and `reading-flow`
    // only accepts its keyword set.
    assert_eq!(value("reading-order: 1.5", "reading-order"), "0");
    assert_eq!(value("reading-flow: auto", "reading-flow"), "normal");
}

#[test]
fn border_side_radius_shorthand_splits_corner_radii() {
    assert_eq!(
        value("border-top-radius: 10px 20px", "border-top-left-radius"),
        "10px"
    );
    assert_eq!(
        value("border-top-radius: 10px 20px", "border-top-right-radius"),
        "20px"
    );

    // The horizontal values come before the slash, the vertical ones after.
    assert_eq!(
        value(
            "border-top-radius: 10px 20px / 30px 40px",
            "border-top-left-radius"
        ),
        "10px 30px"
    );
    assert_eq!(
        value(
            "border-top-radius: 10px 20px / 30px 40px",
            "border-top-right-radius"
        ),
        "20px 40px"
    );

    // Negative control: the shorthand takes at most two horizontal values, so a
    // third one rejects the declaration and both corners keep the initial
    // radius.
    assert_eq!(
        value(
            "border-top-radius: 10px 20px 30px",
            "border-top-left-radius"
        ),
        "0px"
    );
    assert_eq!(
        value(
            "border-top-radius: 10px 20px 30px",
            "border-top-right-radius"
        ),
        "0px"
    );
}

#[test]
fn box_shadow_offset_is_none_or_a_length_pair() {
    assert_eq!(value("", "box-shadow-offset"), "none");
    assert_eq!(
        value("box-shadow-offset: none", "box-shadow-offset"),
        "none"
    );
    assert_eq!(
        value("box-shadow-offset: 2px 4px", "box-shadow-offset"),
        "2px 4px"
    );

    // Negative control: only `none` is a keyword here, so an unrelated one
    // rejects the declaration and the initial value applies.
    assert_eq!(
        value("box-shadow-offset: inset", "box-shadow-offset"),
        "none"
    );
}

#[test]
fn a_font_size_relative_to_a_keyword_stays_at_the_smallest_keyword() {
    let nested = |parent: &str, child: &str| {
        let dom = document(&format!(
            "<!DOCTYPE html><html><body><b style=\"{parent}\">\
             <i id=\"target\" style=\"font-size:{child}\">x</i></b></body></html>"
        ));
        computed(&dom, "#target", "font-size")
    };
    for child in [".5em", "20%", ".01em", "1ex"] {
        assert_eq!(nested("", child), "9px", "{child}");
    }
    assert_eq!(nested("font-size: xx-small", "smaller"), "9px");
    assert_eq!(nested("font-family: monospace", ".5em"), "9px");
    assert_eq!(nested("font-size: 200%", ".5em"), "16px");
    // Zero, absolute, root-relative and calc() sizes are exact.
    assert_eq!(nested("", "0em"), "0px");
    assert_eq!(nested("", "5px"), "5px");
    assert_eq!(nested("", ".5rem"), "8px");
    assert_eq!(nested("", "calc(.5em + 0px)"), "8px");
    // So are sizes relative to a length.
    assert_eq!(nested("font-size: 16px", ".5em"), "8px");
    assert_eq!(nested("font-size: 1rem", "25%"), "4px");
}

#[test]
fn lengths_relative_to_a_raised_font_size_use_the_size_before_the_minimum() {
    let dom = document(
        "<!DOCTYPE html><html style=\"font-size:25%\"><body>\
         <div id=\"rem\" style=\"width:25rem\"></div>\
         <b style=\"font-size:medium\"><i id=\"small\" style=\"font-size:.3em;line-height:2\">\
         <u id=\"em\" style=\"font-size:2em\">x</u></i></b></body></html>",
    );
    assert_eq!(computed(&dom, "html", "font-size"), "9px");
    assert_eq!(computed(&dom, "#rem", "width"), "100px");
    assert_eq!(computed(&dom, "#small", "font-size"), "9px");
    assert_eq!(computed(&dom, "#small", "line-height"), "18px");
    assert_eq!(computed(&dom, "#em", "font-size"), "9.6px");
}
