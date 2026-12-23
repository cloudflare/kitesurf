// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `text-box-trim` and `text-box-edge` in block, inline and float layout.

#![cfg(test)]

use crate::test_support::query_selector_id;
use crate::DomHandle;

const BASE: &str = "display:flow-root;width:200px;font:20px/40px Ahem;text-box-trim:trim-both";

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    super::form_control_baseline::deliver_ahem(&dom);
    dom.resolve_layout();
    dom
}

fn rect(dom: &DomHandle, selector: &str) -> [f32; 4] {
    let id = dom.query_selector(selector).expect("valid selector");
    assert!(id > 0, "{selector} must match");
    let node = dom.resolve_node_id(id as u32).expect("live element");
    let doc = dom.doc_for_test();
    let rect = crate::layout::geometry::bounding_rect_for_node(&doc.borrow(), node);
    [rect.x, rect.y, rect.width, rect.height]
}

fn near(got: f32, want: f32, what: &str) {
    assert!((got - want).abs() < 0.05, "{what}: got {got}, want {want}");
}

fn trimmed(t_style: &str, body: &str) -> DomHandle {
    let html = format!(
        "<!DOCTYPE html><style>html,body{{margin:0}}.T{{{BASE};{t_style}}}</style>\
         <div id=t class=T>{body}</div>"
    );
    laid_out(&html)
}

#[test]
fn trimmed_line_heights_and_edges() {
    for lh in ["10px", "24px", "50px", "normal"] {
        let dom = trimmed(&format!("line-height:{lh}"), "xx");
        near(rect(&dom, "#t")[3], 20.0, &format!("line-height {lh}"));
    }
    // The font of the page has a cap height of 0.714 and an x-height of 0.536.
    let sans = "font-family:sans-serif;text-box-edge";
    let dom = trimmed(&format!("{sans}:cap alphabetic"), "xx");
    near(rect(&dom, "#t")[3], 14.28, "cap alphabetic");
    let dom = trimmed(&format!("{sans}:ex alphabetic"), "xx");
    near(rect(&dom, "#t")[3], 10.72, "ex alphabetic");
    let dom = trimmed("text-box-edge:text alphabetic", "xx");
    near(rect(&dom, "#t")[3], 16.0, "text alphabetic");
}

#[test]
fn three_lines_trim_start_and_end() {
    let body = "xx<br>xx<br>xx";
    let dom = trimmed("line-height:50px", body);
    near(rect(&dom, "#t")[3], 120.0, "50px both");
    let dom = trimmed("line-height:50px;text-box-trim:trim-start", body);
    near(rect(&dom, "#t")[3], 135.0, "50px start");
    let dom = trimmed("line-height:50px;text-box-trim:trim-end", body);
    near(rect(&dom, "#t")[3], 135.0, "50px end");
    let dom = trimmed("line-height:10px", body);
    near(rect(&dom, "#t")[3], 40.0, "10px both");
    let dom = trimmed("line-height:10px;text-box-trim:trim-start", body);
    near(rect(&dom, "#t")[3], 35.0, "10px start");
}

#[test]
fn trim_passes_to_block_children() {
    let dom = trimmed("", "<div id=a>aa</div><div id=b>bb</div>");
    near(rect(&dom, "#t")[3], 60.0, "container");
    let a = rect(&dom, "#a");
    near(a[1], 0.0, "first top");
    near(a[3], 30.0, "first height");
    let b = rect(&dom, "#b");
    near(b[1], 30.0, "second top");
    near(b[3], 30.0, "second height");
}

#[test]
fn padding_and_margin_on_trimmed_boxes() {
    let dom = trimmed("", "<div id=c style=\"padding:7px 0\">aa</div>");
    near(rect(&dom, "#c")[3], 34.0, "child padding");
    let dom = trimmed("margin:6px 0", "aa");
    let t = rect(&dom, "#t");
    near(t[1], 6.0, "margin top");
    near(t[3], 20.0, "margin height");
}

#[test]
fn empty_blocks_take_the_request() {
    let dom = trimmed("", "<div></div><div>aa</div><div></div>");
    near(rect(&dom, "#t")[3], 40.0, "empty blocks");
}

#[test]
fn floats_on_the_first_line() {
    let dom = trimmed(
        "",
        "<div id=f style=\"float:left;width:10px;height:10px\"></div>aa",
    );
    near(rect(&dom, "#t")[3], 20.0, "block float height");
    near(rect(&dom, "#f")[1], -10.0, "block float top");
    let dom = trimmed(
        "",
        "<div id=f style=\"float:left;width:10px;height:10px\"></div><div>aa</div>",
    );
    near(rect(&dom, "#f")[1], 0.0, "float before a block");
    let dom = trimmed(
        "",
        "<span><span id=f style=\"float:left;width:10px;height:10px\"></span>aa</span>",
    );
    near(rect(&dom, "#t")[3], 20.0, "inline float height");
    near(rect(&dom, "#f")[1], -10.0, "inline float top");
}

#[test]
fn passing_through_and_stopping() {
    for (style, want, name) in [
        ("display:flow-root", 20.0, "flow-root"),
        ("overflow:hidden", 20.0, "overflow hidden"),
        ("display:flex", 40.0, "flex"),
        ("display:grid", 40.0, "grid"),
        ("font-size:10px;line-height:30px", 10.0, "small font"),
        ("text-box-edge:text alphabetic", 16.0, "text alphabetic"),
    ] {
        let dom = trimmed("", &format!("<div style=\"{style}\">aa</div>"));
        near(rect(&dom, "#t")[3], want, name);
    }
    let dom = trimmed(
        "",
        "<div style=\"display:table\"><div style=\"display:table-cell\">aa</div></div>",
    );
    near(rect(&dom, "#t")[3], 40.0, "table");
}

#[test]
fn containers_that_never_trim() {
    let dom = trimmed("display:flex", "aa");
    near(rect(&dom, "#t")[3], 40.0, "flex container");
    let dom = trimmed("display:grid", "aa");
    near(rect(&dom, "#t")[3], 40.0, "grid container");
    let html = format!(
        "<!DOCTYPE html><style>html,body{{margin:0}}.T{{{BASE}}} .F{{display:flex}}</style>\
         <div class=F><div id=t class=T>aa</div></div>"
    );
    let dom = laid_out(&html);
    near(rect(&dom, "#t")[3], 20.0, "flex item");
}

#[test]
fn height_limits_win_over_the_trim() {
    let dom = trimmed("height:40px", "aa");
    near(rect(&dom, "#t")[3], 40.0, "height");
    let dom = trimmed("max-height:12px", "aa");
    near(rect(&dom, "#t")[3], 12.0, "max-height");
    let dom = trimmed("", "<div style=\"min-height:40px\">aa</div>");
    near(rect(&dom, "#t")[3], 40.0, "child min-height");
}

#[test]
fn mixed_block_and_inline_content() {
    let dom = trimmed("", "aa<div id=d>bb</div>cc");
    near(rect(&dom, "#t")[3], 100.0, "container");
    near(rect(&dom, "#d")[1], 30.0, "inner div top");
}

#[test]
fn replaced_image_on_the_first_line() {
    let dom = trimmed("", "<img id=img style=\"width:20px;height:50px\">aa");
    near(rect(&dom, "#t")[3], 20.0, "container");
    near(rect(&dom, "#img")[1], -34.0, "image top");
}

#[test]
fn inline_block_after_text_uses_its_trimmed_baseline() {
    let html = "<!DOCTYPE html><style>html,body{margin:0}\
        .C{display:flow-root;width:200px;font:20px/40px Ahem}</style>\
        <div id=c class=C>xx<div id=t style=\"display:inline-block;text-box-trim:trim-both\">aa</div></div>";
    let dom = laid_out(html);
    near(rect(&dom, "#c")[3], 40.0, "container");
    let t = rect(&dom, "#t");
    near(t[1], 10.0, "inline-block top");
    near(t[3], 20.0, "inline-block height");
}

#[test]
fn list_items_trim_their_marker_line() {
    let html = format!(
        "<!DOCTYPE html><style>html,body{{margin:0}}ul{{margin:0}}.T{{{BASE};margin:0}}</style>\
         <ul id=t class=T><li id=a></li><li id=b>aa</li></ul>"
    );
    let dom = laid_out(&html);
    near(rect(&dom, "#t")[3], 60.0, "list");
    let a = rect(&dom, "#a");
    near(a[1], 0.0, "first item top");
    near(a[3], 30.0, "first item height");
    let b = rect(&dom, "#b");
    near(b[1], 30.0, "second item top");
    near(b[3], 30.0, "second item height");
}

#[test]
fn first_line_style_sets_the_trim_metrics() {
    let html = format!(
        "<!DOCTYPE html><style>html,body{{margin:0}}.T{{{BASE}}} \
         .T::first-line{{font-size:30px;line-height:60px}}</style><div id=t class=T>aa</div>"
    );
    let dom = laid_out(&html);
    near(rect(&dom, "#t")[3], 30.0, "one line");
    let html = format!(
        "<!DOCTYPE html><style>html,body{{margin:0}}.T{{{BASE}}} \
         .T::first-line{{font-size:30px;line-height:60px}}</style>\
         <div id=t class=T>aa<br>bb</div>"
    );
    let dom = laid_out(&html);
    near(rect(&dom, "#t")[3], 75.0, "two lines");
}

#[test]
fn line_clamp_counts_the_last_visible_line() {
    let html = format!(
        "<!DOCTYPE html><style>html,body{{margin:0}}.T{{{BASE};-webkit-line-clamp:2;overflow:hidden}} \
         .B{{display:-webkit-box;-webkit-box-orient:vertical}}</style>\
         <div id=t class='T B'>aa<br>bb<br>cc</div><div id=u class=T>aa<br>bb<br>cc</div>"
    );
    let dom = laid_out(&html);
    near(rect(&dom, "#t")[3], 60.0, "clamped");
    near(rect(&dom, "#u")[3], 100.0, "no box that clamps");
}

#[test]
fn empty_editing_host_keeps_its_placeholder_line() {
    let html = format!(
        "<!DOCTYPE html><style>html,body{{margin:0}}.T{{{BASE}}}</style>\
         <div id=t class=T contenteditable></div>"
    );
    let dom = laid_out(&html);
    near(rect(&dom, "#t")[3], 40.0, "editing host");
}

#[test]
fn wrapped_text_beside_a_float() {
    let dom = trimmed(
        "",
        "<span style=\"float:left;width:80px;height:35px\"></span>aa bb cc dd ee",
    );
    near(rect(&dom, "#t")[3], 100.0, "container");
}

#[test]
fn vertical_text_trims_the_block_size() {
    let dom = trimmed("writing-mode:vertical-rl;height:100px;width:auto", "aa");
    near(rect(&dom, "#t")[2], 20.0, "vertical-rl width");
    let dom = trimmed(
        "writing-mode:vertical-rl;height:100px;width:auto;text-box-edge:text alphabetic",
        "aa",
    );
    near(rect(&dom, "#t")[2], 16.0, "vertical-rl alphabetic width");
}

#[test]
fn inline_box_trim_changes_only_its_own_box() {
    let html = "<!DOCTYPE html><style>html,body{margin:0}\
        .C{display:flow-root;width:200px;font:20px/40px Ahem}</style>\
        <div id=c class=C>xx<span id=s style=\"text-box:trim-both text alphabetic;\
        padding:3px;border:2px solid\">aa</span></div>";
    let dom = laid_out(html);
    near(rect(&dom, "#c")[3], 40.0, "container");
    let s = rect(&dom, "#s");
    near(s[1], 5.0, "span top");
    near(s[3], 26.0, "span height");
}

#[test]
fn edge_without_trim_is_a_negative_control() {
    let dom = trimmed("text-box-trim:none;text-box-edge:cap alphabetic", "xx");
    near(rect(&dom, "#t")[3], 40.0, "no trim");
}

#[test]
fn adding_a_child_after_layout_matches_a_fresh_layout() {
    let html = format!(
        "<!DOCTYPE html><style>html,body{{margin:0}}.T{{{BASE}}}</style>\
         <div id=t class=T><div>aa</div></div>"
    );
    let dom = laid_out(&html);
    near(rect(&dom, "#t")[3], 20.0, "one child");
    let t = query_selector_id(&dom, "#t");
    let child = dom.create_element("div");
    let ops = format!(r#"[{{"kind":"setInnerHtml","node":{child},"html":"bb"}}]"#);
    dom.apply_ops(&ops).expect("set child text");
    assert!(dom.append_child_node(t, child));
    dom.resolve_layout();
    near(rect(&dom, "#t")[3], 60.0, "after append");
    let fresh = laid_out(&html.replace("<div>aa</div>", "<div>aa</div><div>bb</div>"));
    near(rect(&fresh, "#t")[3], 60.0, "fresh");
}
