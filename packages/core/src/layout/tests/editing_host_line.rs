// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! An empty editing host is one line high.

#![cfg(test)]

use crate::DomHandle;

fn rect(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    let id = dom.query_selector(selector).expect("query parses");
    assert!(id > 0, "{selector} must exist");
    dom.test_get_inline_aware_rect(id as u32)
}

fn height(dom: &DomHandle, selector: &str) -> f32 {
    rect(dom, selector).3
}

fn assert_near(got: f32, want: f32, what: &str) {
    assert!((got - want).abs() < 0.02, "{what}: got {got}, want {want}");
}

#[test]
fn editing_hosts_without_content_are_one_line_high() {
    let html = r##"<!DOCTYPE html><style>
        body{margin:0;font:16px/30px monospace}
    </style>
    <div id=empty contenteditable></div>
    <div id=false contenteditable="false"></div>
    <div id=true contenteditable="true"></div>
    <div id=upper contenteditable="TRUE"></div>
    <div id=plain contenteditable="plaintext-only"></div>
    <div id=spaced contenteditable=" true "></div>
    <div id=padded contenteditable style="padding:5px;min-height:10px"></div>
    <div id=space contenteditable> </div>
    <div id=span contenteditable><span></span></div>
    <div id=flex contenteditable style="display:flex"></div>
    <div id=grid contenteditable style="display:grid"></div>
    <div style="display:table"><div id=cell contenteditable style="display:table-cell"></div></div>
    <div id=ib contenteditable style="display:inline-block"></div>
    <div id=abs contenteditable><div style="position:absolute">a</div></div>
    <div id=float contenteditable><div style="float:left;width:9px;height:9px"></div></div>
    <div id=vertical contenteditable style="writing-mode:vertical-rl"></div>
    <div id=outer><span id=inner contenteditable></span></div>
    <div id=blockchild contenteditable><div></div></div>
    <div id=zero contenteditable style="height:0"></div>
    "##;
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();

    assert_near(height(&dom, "#empty"), 30.0, "empty host");
    assert_near(height(&dom, "#false"), 0.0, "contenteditable=false");
    assert_near(height(&dom, "#true"), 30.0, "contenteditable=true");
    assert_near(height(&dom, "#upper"), 30.0, "contenteditable=TRUE");
    assert_near(
        height(&dom, "#plain"),
        30.0,
        "contenteditable=plaintext-only",
    );
    assert_near(
        height(&dom, "#spaced"),
        0.0,
        "untrimmed contenteditable value",
    );
    assert_near(height(&dom, "#padded"), 40.0, "padding and min-height");
    assert_near(height(&dom, "#space"), 30.0, "only white space");
    assert_near(height(&dom, "#span"), 30.0, "only an empty span");
    assert_near(height(&dom, "#flex"), 30.0, "display:flex");
    assert_near(height(&dom, "#grid"), 30.0, "display:grid");
    assert_near(height(&dom, "#cell"), 30.0, "display:table-cell");
    let (_, _, ib_width, ib_height) = rect(&dom, "#ib");
    assert_near(ib_height, 30.0, "display:inline-block height");
    assert_near(ib_width, 0.0, "display:inline-block width");
    assert_near(height(&dom, "#abs"), 30.0, "only an absolute child");
    assert_near(height(&dom, "#float"), 30.0, "only a float child");
    let (_, _, vertical_width, vertical_height) = rect(&dom, "#vertical");
    assert_near(vertical_width, 30.0, "vertical writing-mode width");
    assert_near(vertical_height, 0.0, "vertical writing-mode height");
    assert_near(
        height(&dom, "#outer"),
        0.0,
        "non-editable div around empty host",
    );
    assert_near(height(&dom, "#inner"), 0.0, "empty inline editing host");
    assert_near(height(&dom, "#blockchild"), 0.0, "host with a block child");
    assert_near(height(&dom, "#zero"), 0.0, "height:0 host");

    let empty_id = dom.query_selector("#empty").expect("query parses");
    assert_eq!(
        dom.element_from_point(4.0, 15.0),
        empty_id,
        "a hit in an empty host targets the host, not the placeholder"
    );
    let node = dom.resolve_node_id(empty_id as u32).expect("live node");
    let doc = dom.doc_for_test().borrow();
    assert_eq!(
        crate::dom::inner_text::inner_text(&doc.dom, node, Some(&doc.layout)).as_deref(),
        Some(""),
        "the placeholder adds no innerText"
    );
}

#[test]
fn an_inherited_editable_element_gets_no_line() {
    let html = r##"<!DOCTYPE html><style>
        body{margin:0;font:16px/30px monospace}
    </style>
    <div contenteditable><div id=child></div></div>
    <div contenteditable><span id=inline></span></div><span id=ref>x</span>
    "##;
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();

    assert_near(height(&dom, "#child"), 0.0, "inherited editable block");
    let inline = height(&dom, "#inline");
    let reference = height(&dom, "#ref");
    assert!(
        (inline - reference).abs() <= 0.5,
        "inherited editable inline: got {inline}, reference {reference}"
    );
}

#[test]
fn the_line_goes_away_with_content_and_returns() {
    let html = r##"<!DOCTYPE html><style>
        body{margin:0;font:16px/30px monospace}
    </style>
    <div id=host contenteditable></div>
    "##;
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    assert_near(height(&dom, "#host"), 30.0, "empty host");

    let host = dom.query_selector("#host").expect("query parses") as u32;
    let text = dom.create_text_node("x");
    assert!(dom.append_child_node(host, text));
    dom.resolve_layout();
    assert_near(
        height(&dom, "#host"),
        30.0,
        "real content replaces the placeholder line",
    );

    assert!(dom.remove_node(text));
    assert!(dom.drop_node(text));
    dom.resolve_layout();
    assert_near(
        height(&dom, "#host"),
        30.0,
        "placeholder returns after removal",
    );

    let space = dom.create_text_node(" ");
    assert!(dom.append_child_node(host, space));
    dom.resolve_layout();
    assert_near(height(&dom, "#host"), 30.0, "white space keeps one line");

    assert!(dom.remove_node(space));
    assert!(dom.drop_node(space));
    dom.resolve_layout();
    assert_near(height(&dom, "#host"), 30.0, "placeholder returns again");

    let block = dom.create_element("div");
    assert!(dom.append_child_node(host, block));
    dom.resolve_layout();
    assert_near(
        height(&dom, "#host"),
        0.0,
        "an in-flow block child keeps it empty",
    );

    assert!(dom.remove_node(block));
    assert!(dom.drop_node(block));
    dom.resolve_layout();
    assert_near(
        height(&dom, "#host"),
        30.0,
        "placeholder returns after block removal",
    );
}

#[test]
fn an_empty_host_does_not_let_margins_through() {
    let html = r##"<!DOCTYPE html><style>
        body{margin:8px;font:16px/22px monospace}p{margin:16px 0}
    </style><div id=t><div id=c contenteditable></div><p>x</p></div>"##;
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();

    let (_, top, _, total_height) = rect(&dom, "#t");
    assert_near(top, 8.0, "#t top");
    assert_near(total_height, 60.0, "#t height");
    assert_near(height(&dom, "#c"), 22.0, "#c height");
}

#[test]
fn tables_and_fieldsets_get_no_line() {
    for host in [
        "<table id=host contenteditable></table>",
        "<div id=host contenteditable style='display:table'></div>",
        "<div id=host contenteditable style='display:table-row'></div>",
        "<fieldset id=host contenteditable style='border:0;padding:0'></fieldset>",
    ] {
        let html = format!(
            "<!DOCTYPE html><style>body{{margin:0;font:16px/30px monospace}}</style>{host}"
        );
        let dom = DomHandle::new(&html, "https://test.example/");
        dom.set_viewport(800, 600);
        dom.resolve_layout();
        assert_near(height(&dom, "#host"), 0.0, host);
    }
}

#[test]
fn the_line_follows_a_changed_attribute() {
    let html =
        "<!DOCTYPE html><style>body{margin:0;font:16px/30px monospace}</style><p id=host></p>";
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let host = dom.query_selector("#host").expect("selector") as u32;
    for (value, expected) in [("", 30.0), ("false", 0.0), ("true", 30.0)] {
        dom.set_attribute(host, "contenteditable", value);
        dom.resolve_layout();
        assert_near(height(&dom, "#host"), expected, value);
    }
}
