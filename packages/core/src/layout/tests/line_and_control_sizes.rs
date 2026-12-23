// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sizes of controls in flex containers, inline buttons, baselines and lines that avoid an orphan.

use super::sizing_rules::assert_page;
use crate::DomHandle;

const STYLE: &str = "<!DOCTYPE html><style>*{box-sizing:border-box}\
    body{margin:0;font:16px/20px sans-serif}input,select,button{padding:0;border:0;margin:0}\
    s{display:block;width:60px;height:10px;flex:none}b{display:inline-block;height:9px}\
    .r{display:flex;height:20px}.z{font-size:0;line-height:0}</style>";

fn assert_boxes(html: &str, want: &str) {
    assert_page(&format!("{STYLE}{html}"), want);
}

#[test]
fn a_percentage_width_lets_a_text_control_shrink_but_not_a_check_box() {
    assert_boxes(
        "<div class=r style='width:100px'><input id=a style='width:100%'><s id=as></s></div>\
         <div class=r style='width:40px'><input id=b style='width:100%'></div>\
         <div class=r style='width:min-content'><select id=c style='width:100%'></select>\
         <s id=cs></s></div>\
         <div class=r style='width:min-content'><input id=d type=checkbox style='width:100%'>\
         <s id=ds></s></div>",
        "a: 0 0 40 20
         as: 40 0 60 10
         b: 0 20 40 20
         c: 0 40 0 20
         cs: 0 40 60 10
         d: 0 60 13 20
         ds: 13 60 60 10",
    );
}

#[test]
fn negative_margins_of_a_flex_container_make_its_parent_narrower() {
    assert_boxes(
        "<div class=z><span style='display:inline-block' id=a>\
         <div class=r style='margin-left:-26px'><s></s></div></span></div>\
         <div class=z><span style='display:inline-block' id=c>\
         <div class=r style='margin:0 -10px'><s></s></div></span></div>",
        "a: 0 0 34 20
         c: 0 20 40 20",
    );
}

#[test]
fn an_inline_block_ending_in_a_grid_takes_the_first_baseline_of_the_grid() {
    assert_boxes(
        "<div class=z><span style='display:inline-block'><div style='display:grid'>\
         <p style='margin:0'><b style='width:5px'></b></p>\
         <p style='margin:0'><b style='width:5px'></b></p></div></span>\
         <b id=a style='width:9px'></b></div>",
        "a: 5 0 9 9",
    );
}

#[test]
fn an_inline_button_or_fieldset_is_one_box_on_the_line() {
    assert_boxes(
        "<div class=z style='width:100px'><b style='width:40px'></b>\
         <button id=a style='display:inline;font:inherit'>\
         <b style='width:50px'></b> <b style='width:40px'></b></button></div>\
         <div class=z><fieldset id=f style='display:inline;margin:0;padding:0;border:0'>\
         <b style='width:30px'></b></fieldset></div>",
        "a: 0 9 90 9
         f: 0 18 30 9",
    );
}

#[test]
fn a_calc_size_of_a_plain_size_is_its_keyword() {
    assert_boxes(
        "<div style='display:grid;width:300px'>\
         <p id=a style='margin:0;height:5px;width:calc-size(auto,size)'></p></div>\
         <p id=c style='margin:0;height:5px;width:calc-size(min-content,size)'><s></s></p>",
        "a: 0 0 300 5
         c: 0 5 60 5",
    );
}

#[test]
fn a_child_with_a_margin_does_not_grow_the_rect_of_its_span() {
    let dom = DomHandle::new(
        &format!(
            "{STYLE}<style>a{{padding:1px 3px}}</style><div><span id=a><a>hello</a></span></div>\
             <div><span id=b><a>hello</a><i>k</i></span></div>\
             <div><span id=c><a>hello</a><i style='margin-left:4px'>k</i></span></div>"
        ),
        "https://example.com/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let [a, b, c] = ["#a", "#b", "#c"].map(|id| {
        let node = dom.query_selector(id).expect("query");
        dom.test_get_inline_aware_rect(node as u32).3
    });
    assert_eq!(
        (a, b),
        (c + 2.0, c + 2.0),
        "the padding of the link counts without a margin"
    );
}

/// The box before the last one goes down with it when that leaves less than about 224px more free
/// on its line, and only when the last box is narrower than a third of the line.
#[test]
fn a_short_last_word_gets_company_unless_the_line_before_becomes_too_short() {
    let row = |id: u32, before: f32, last: f32| {
        let lead = (752.0 - 20.0 - before) / 3.0;
        format!(
            "<div class=z style='text-wrap:pretty;width:752px'>{}\
             <b id=b{id} style='width:{before}px'></b> <b id=c{id} style='width:{last}px'></b></div>",
            format!("<b style='width:{lead}px'></b> ").repeat(3),
        )
    };
    let page = [(204.0, 50.0), (205.0, 50.0), (100.0, 250.0), (100.0, 252.0)];
    let page: String = (0..)
        .zip(page)
        .map(|(id, (before, last))| row(id, before, last))
        .collect();
    assert_boxes(
        &page,
        "b0: 0 9 204 9
         c0: 204 9 50 9
         b1: 527 18 205 9
         c1: 0 27 50 9
         b2: 0 45 100 9
         c2: 100 45 250 9
         b3: 632 54 100 9
         c3: 0 63 252 9",
    );
}
