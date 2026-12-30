// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Counter scopes, list markers, form control baselines, and quirks percentage heights.

#![cfg(test)]

use style::selector_parser::PseudoElement;
use wave_layout::box_tree::{BoxKind, BoxTree};
use wave_layout::BoxId;

use crate::test_support::query_selector_id;
use crate::DomHandle;

fn setup(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn rect(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    dom.test_get_inline_aware_rect(query_selector_id(dom, selector))
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() <= 0.5
}

fn bracketed_texts(dom: &DomHandle) -> Vec<String> {
    let dump = dom.debug_dump_inline_layouts();
    let mut out = Vec::new();
    let mut rest = dump.as_str();
    while let Some(open) = rest.find('[') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find(']') else {
            break;
        };
        out.push(after_open[..close].to_string());
        rest = &after_open[close + 1..];
    }
    out
}

fn marker_text_box(tree: &BoxTree, text: &str) -> BoxId {
    let root = tree.root().expect("root box");
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if let Some(node) = tree.get(id) {
            if node.kind == BoxKind::Text && tree.synthetic_text_of(id, node) == Some(text) {
                return id;
            }
        }
        stack.extend(tree.children(id));
    }
    panic!("no synthetic text box {text:?}");
}

#[test]
fn counter_scopes_drop_on_element_exit() {
    let dom = setup(
        r#"<!DOCTYPE html><html><head><style>
          li::before { content: "[" counters(list-item, ".") "]"; }
        </style></head><body>
          <ol start="-6"><ol start="3"><li style="counter-increment:list-item 3"></li></ol>
          <li style="counter-increment:list-item 3"></li></ol>
        </body></html>"#,
    );
    assert_eq!(bracketed_texts(&dom), ["-7.5", "-4"]);

    let dom = setup(
        r#"<!DOCTYPE html><html><head><style>
          #a { counter-reset: n 10; }
          #b { counter-reset: n 20; }
          .x::before { content: "[" counter(n) "]"; }
        </style></head><body>
          <div id=a><span class=x></span><div id=b><span class=x></span></div>
          <span class=x></span></div>
        </body></html>"#,
    );
    assert_eq!(bracketed_texts(&dom), ["10", "20", "10"]);
}

/// Expected values are those of Chrome 159.
#[test]
fn counters_of_elements_without_a_box_have_no_effect() {
    let dom = setup(
        r#"<!DOCTYPE html><html><head><style>
          body { counter-reset: n 7; }
          .c, .p::before { display: contents; }
          .p::before { content: "p"; counter-increment: n 5; }
          .x::after { content: "[" counter(n) "]"; }
        </style></head><body>
          <span class=c style="counter-reset:n 666"></span>
          <span class=c style="counter-increment:n"></span>
          <span class=c style="counter-set:n 666"></span>
          <span class=p></span><span class=x></span>
          <span class=c style="counter-reset:n 3"><span class=x style="counter-increment:n"></span></span>
          <span class=x></span>
        </body></html>"#,
    );
    assert_eq!(bracketed_texts(&dom), ["7", "8", "8"]);
}

#[test]
fn reversed_auto_start_scans_only_the_list_subtree() {
    let dom = setup(
        r#"<!DOCTYPE html><html><head><style>
          ol::before, li::before { content: "[" counters(list-item, ".") "]"; }
        </style></head><body>
          <ol reversed>
            <ol reversed><li style="counter-increment:list-item 3"></li>
                          <li style="counter-increment:list-item 1"></li>
                          <li style="counter-increment:list-item 8"></li></ol>
            <li style="counter-increment:list-item 3"></li>
            <li style="counter-increment:list-item 1"></li>
            <li style="counter-increment:list-item 8"></li>
          </ol>
        </body></html>"#,
    );
    assert_eq!(
        bracketed_texts(&dom),
        ["1", "1.1", "1.4", "1.5", "1.13", "4", "5", "13"]
    );
}

#[test]
fn pseudo_list_item_marker_uses_its_own_pseudo_style() {
    let dom = setup(
        r#"<!DOCTYPE html><html><head><style>
          li::marker { color: blue; }
          li::after { display: list-item; content: "Y"; }
        </style></head><body>
          <ol><li id=item>X</li></ol>
        </body></html>"#,
    );
    let doc = dom.doc_for_test().borrow();
    let boxes = doc.layout.boxes();
    let own_marker = marker_text_box(boxes, "1. ");
    assert_eq!(
        boxes
            .generating_pseudo(own_marker)
            .map(|source| source.pseudo),
        Some(PseudoElement::Marker),
        "the li's own marker keeps its ::marker source"
    );
    let after_marker = marker_text_box(boxes, "2. ");
    assert_eq!(
        boxes
            .generating_pseudo(after_marker)
            .map(|source| source.pseudo),
        Some(PseudoElement::After),
        "a pseudo-element list item's marker keeps the pseudo-element's source"
    );
}

#[test]
fn inline_flow_root_list_item_is_an_inline_block() {
    let dom = setup(
        r#"<!DOCTYPE html><style>
          html, body { margin: 0 }
          body { font: 16px/20px monospace }
          b { display: inline-block; width: 20px; height: 10px }
          #c { width: 200px }
        </style><div id=c><b id=b1></b><span id=s style="display:inline flow-root list-item;list-style:decimal"><b id=bi></b><div id=d style="width:30px;height:15px"></div></span><b id=b2></b></div>"#,
    );
    let c = rect(&dom, "#c");
    let s = rect(&dom, "#s");
    let d = rect(&dom, "#d");
    let b2 = rect(&dom, "#b2");
    assert!(
        close(s.0 - c.0, 20.0) && close(s.2, 30.0) && close(s.3, 35.0),
        "span {s:?}, container {c:?}"
    );
    assert!(
        close(d.0 - c.0, 20.0) && close(d.1 - s.1, 20.0),
        "div {d:?}, span {s:?}"
    );
    assert!(close(b2.0 - c.0, 50.0), "last b {b2:?}, container {c:?}");

    let dom = setup(
        r#"<!DOCTYPE html><style>
          html, body { margin: 0 }
          body { font: 16px/20px monospace }
          b { display: inline-block; width: 20px; height: 10px }
          #c { width: 200px }
        </style><div id=c><span id=s style="display:inline flow-root list-item;list-style:none"><b></b></span></div>"#,
    );
    let s = rect(&dom, "#s");
    assert!(
        close(s.2, 20.0) && close(s.3, 20.0),
        "span without a marker {s:?}"
    );
}

#[test]
fn empty_form_control_baseline_is_content_box_bottom() {
    let dom = setup(
        r#"<!DOCTYPE html><style>
          body { margin: 0 }
          div { font: 16px/22px monospace }
        </style><div id=row><button id=b></button><i id=m style="display:inline-block;width:4px;height:4px"></i></div>"#,
    );
    let b = rect(&dom, "#b");
    let m = rect(&dom, "#m");
    assert!(close(b.3, 6.0), "button height {b:?}");
    assert!(close(m.3, 4.0), "marker height {m:?}");
    assert!(
        close(b.1, m.1 + m.3 - 3.0),
        "button {b:?} must sit 3px above the line baseline at {:?}",
        m.1 + m.3
    );
}

#[test]
fn quirks_percentage_height_stops_at_table_cell() {
    let dom = setup(
        r#"<style>body { margin: 0 }</style><div style="display:table-cell;height:500px"><div id=mid><div id=a style="height:100%"></div></div></div>"#,
    );
    assert!(close(rect(&dom, "#mid").3, 0.0), "mid height");
    assert!(close(rect(&dom, "#a").3, 0.0), "nested percentage height");

    let dom = setup(
        r#"<style>body { margin: 0 }</style><div style="display:table-cell;height:500px"><div id=b style="height:100%"></div></div>"#,
    );
    assert!(
        close(rect(&dom, "#b").3, 500.0),
        "direct child percentage height"
    );
}
