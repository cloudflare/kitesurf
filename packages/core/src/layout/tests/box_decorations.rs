// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

use crate::DomHandle;
use wave_dom::NodeId;
use wave_layout::fragment::LineItem;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Deco {
    line: usize,
    x: f32,
    w: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Run {
    node: NodeId,
    line: usize,
    x: f32,
    w: f32,
}

fn layout(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://example.test/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn query_node(dom: &DomHandle, selector: &str) -> NodeId {
    let doc = dom.doc_for_test().borrow();
    doc.dom
        .query_selector(doc.dom.root(), selector)
        .expect("selector parses")
        .expect("element exists")
}

fn decorations(dom: &DomHandle, selector: &str) -> Vec<Deco> {
    let node = query_node(dom, selector);
    let doc = dom.doc_for_test().borrow();
    let tree = doc.layout.fragments();
    let frag_id = tree
        .fragments_for_node(node)
        .first()
        .copied()
        .or_else(|| tree.inline_fragment_for_node(node))
        .expect("fragment exists");
    let fragment = tree.get(frag_id).expect("fragment exists");
    let mut out = Vec::new();
    for (line_index, line) in tree.lines_for(fragment).iter().enumerate() {
        for item in tree.line_items(line) {
            let LineItem::InlineBoxDecoration {
                node_id: Some(id),
                rect,
                ..
            } = item
            else {
                continue;
            };
            if *id != node {
                continue;
            }
            out.push(Deco {
                line: line_index,
                x: rect.x,
                w: rect.width,
            });
        }
    }
    out
}

fn decoration_count(dom: &DomHandle, selector: &str) -> usize {
    let node = query_node(dom, selector);
    let doc = dom.doc_for_test().borrow();
    let tree = doc.layout.fragments();
    let frag_id = tree
        .fragments_for_node(node)
        .first()
        .copied()
        .or_else(|| tree.inline_fragment_for_node(node))
        .expect("fragment exists");
    let fragment = tree.get(frag_id).expect("fragment exists");
    tree.lines_for(fragment)
        .iter()
        .map(|line| {
            tree.line_items(line)
                .iter()
                .filter(|item| matches!(item, LineItem::InlineBoxDecoration { .. }))
                .count()
        })
        .sum()
}

fn runs(dom: &DomHandle, selector: &str) -> Vec<Run> {
    let node = query_node(dom, selector);
    let doc = dom.doc_for_test().borrow();
    let tree = doc.layout.fragments();
    let frag_id = tree
        .fragments_for_node(node)
        .first()
        .copied()
        .or_else(|| tree.inline_fragment_for_node(node))
        .expect("fragment exists");
    let fragment = tree.get(frag_id).expect("fragment exists");
    let mut out = Vec::new();
    for (line_index, line) in tree.lines_for(fragment).iter().enumerate() {
        for item in tree.line_items(line) {
            if let LineItem::TextRun {
                node_id: Some(node),
                x,
                width,
                ..
            } = item
            {
                out.push(Run {
                    node: *node,
                    line: line_index,
                    x: *x,
                    w: *width,
                });
            }
        }
    }
    out
}

fn line_stats(dom: &DomHandle, selector: &str) -> (usize, f32, f32) {
    let node = query_node(dom, selector);
    let doc = dom.doc_for_test().borrow();
    let tree = doc.layout.fragments();
    let frag_id = tree
        .fragments_for_node(node)
        .first()
        .copied()
        .or_else(|| tree.inline_fragment_for_node(node))
        .expect("fragment exists");
    let fragment = tree.get(frag_id).expect("fragment exists");
    let lines = tree.lines_for(fragment);
    let height: f32 = lines.iter().map(|line| line.rect.height).sum();
    let width = lines
        .iter()
        .flat_map(|line| tree.line_items(line))
        .filter_map(|item| match item {
            LineItem::TextRun { x, width, .. } => Some(*x + *width),
            _ => None,
        })
        .fold(0.0_f32, f32::max);
    (lines.len(), width, height)
}

fn bare_width(text: &str) -> f32 {
    let html = format!("<div id=root style='width:800px;font:16px sans-serif'>{text}</div>");
    let dom = layout(&html);
    let runs = runs(&dom, "#root");
    let left = runs.iter().map(|run| run.x).fold(f32::INFINITY, f32::min);
    let right = runs.iter().map(|run| run.x + run.w).fold(0.0_f32, f32::max);
    right - left
}

fn child_text_node(dom: &DomHandle, selector: &str) -> NodeId {
    let span = query_node(dom, selector);
    let doc = dom.doc_for_test().borrow();
    doc.dom
        .children(span)
        .into_iter()
        .find(|&child| doc.dom.is_text_node(child))
        .expect("text child exists")
}

fn last_child_node(dom: &DomHandle, selector: &str) -> NodeId {
    let root = query_node(dom, selector);
    let doc = dom.doc_for_test().borrow();
    doc.dom
        .children(root)
        .last()
        .copied()
        .expect("child exists")
}

fn extent_on_line(runs: &[Run], line: usize) -> (f32, f32) {
    let mut left = f32::INFINITY;
    let mut right = f32::NEG_INFINITY;
    for run in runs.iter().filter(|run| run.line == line) {
        left = left.min(run.x);
        right = right.max(run.x + run.w);
    }
    (left, right)
}

#[test]
fn no_decorations_emits_no_fragments() {
    let dom = layout("<div id=root style='width:800px;font:16px sans-serif'>Hello world</div>");
    assert_eq!(
        decoration_count(&dom, "#root"),
        0,
        "no decorations should produce no inline box decorations"
    );
}

#[test]
fn background_only_span_emits_single_line_fragment() {
    let dom = layout(
        "<div id=root style='width:800px;font:16px sans-serif'>\
         <span id=sp style='background-color:rgb(1,2,3)'>text</span></div>",
    );
    let decos = decorations(&dom, "#sp");
    assert_eq!(
        decos.len(),
        1,
        "background-only span must emit a decoration"
    );
    assert_eq!(decos[0].line, 0);
    assert!(decos[0].w > 0.0);
}

#[test]
fn bidi_reordered_spans_each_emit_a_fragment() {
    let ltr = layout(
        "<div id=root style='width:800px;font:16px sans-serif'>before \
         <span id=h style='background-color:rgb(1,0,0)'>שלום</span> after</div>",
    );
    let hebrew = decorations(&ltr, "#h");
    assert_eq!(hebrew.len(), 1, "LTR Hebrew span must emit a decoration");
    assert!(hebrew[0].w > 0.0);

    let rtl = layout(
        "<div id=root style='width:800px;font:16px sans-serif;direction:rtl'>\
         <span id=h style='background-color:rgb(1,0,0)'>שלום</span> \
         <span id=l style='background-color:rgb(0,1,0)'>abc</span></div>",
    );
    let hebrew = decorations(&rtl, "#h");
    let latin = decorations(&rtl, "#l");
    assert_eq!(hebrew.len(), 1, "RTL Hebrew span must emit a decoration");
    assert_eq!(latin.len(), 1, "RTL Latin span must emit a decoration");
    assert!(
        latin[0].x < hebrew[0].x,
        "the Latin span must appear left of the Hebrew span in the RTL visual order"
    );
}

#[test]
fn rtl_reordered_spans_and_later_ltr_line_keep_fragments() {
    let dom = layout(
        "<div id=root style='width:80px;font:16px sans-serif;direction:rtl'>\
         <span id=h style='background-color:rgb(1,0,0)'>שלום</span> \
         <span id=l style='background-color:rgb(0,1,0)'>abc</span> \
         <span id=later style='background-color:rgb(0,0,1)'>later</span></div>",
    );
    let hebrew = decorations(&dom, "#h");
    let latin = decorations(&dom, "#l");
    let later = decorations(&dom, "#later");
    assert_eq!(hebrew.len(), 1);
    assert_eq!(latin.len(), 1);
    assert_eq!(later.len(), 1);
    assert_eq!(hebrew[0].line, 0);
    assert_eq!(latin[0].line, 0);
    assert!(
        latin[0].x < hebrew[0].x,
        "the Latin span must appear left of the Hebrew span on the first RTL line"
    );
    assert!(
        later[0].line > latin[0].line,
        "the later pure-LTR span should survive on its wrapped line"
    );
}

#[test]
fn decorated_parent_starts_at_leading_child_text() {
    let dom = layout(
        "<div id=root style='width:800px;font:16px sans-serif'>\
         <span id=parent style='background-color:rgb(1,0,0)'>\
         <span id=child>x</span> y</span></div>",
    );
    let parent = decorations(&dom, "#parent");
    assert_eq!(parent.len(), 1);
    let runs = runs(&dom, "#root");
    let (left, right) = extent_on_line(&runs, 0);
    assert!((parent[0].x - left).abs() < 0.5, "parent left");
    assert!(
        (parent[0].x + parent[0].w - right).abs() < 0.5,
        "parent right"
    );
}

#[test]
fn decorated_parent_closes_after_trailing_child_text() {
    let dom = layout(
        "<div id=root style='width:800px;font:16px sans-serif'>\
         <span id=parent style='background-color:rgb(1,0,0)'>a \
         <span id=child>b</span></span></div>",
    );
    let parent = decorations(&dom, "#parent");
    assert_eq!(parent.len(), 1);
    let runs = runs(&dom, "#root");
    let (left, right) = extent_on_line(&runs, 0);
    assert!((parent[0].x - left).abs() < 0.5, "parent left");
    assert!(
        (parent[0].x + parent[0].w - right).abs() < 0.5,
        "parent right"
    );
}

#[test]
fn padded_parent_closes_around_background_span_with_trailing_child() {
    let dom = layout(
        "<div id=root style='width:800px;font:16px sans-serif'>\
         <span id=outer style='padding:0 4px 0 3px;border-left:1px solid;\
         border-right:2px solid'>before \
         <span id=bg style='background-color:rgb(0,1,0)'>a \
         <span id=child>b</span></span> after</span></div>",
    );
    let outer = decorations(&dom, "#outer");
    let background = decorations(&dom, "#bg");
    assert_eq!(outer.len(), 1);
    assert_eq!(background.len(), 1);
    assert!(outer[0].x.abs() < 0.5, "outer starts at the line origin");
    assert!(
        background[0].w > 0.0,
        "the nested background span should close after its child"
    );
    assert!(
        outer[0].x + outer[0].w >= background[0].x + background[0].w,
        "outer decoration must cover its nested span"
    );
}

#[test]
fn styled_span_emits_single_line_fragment() {
    let dom = layout(
        "<div id=root style='width:800px;font:16px sans-serif'>\
         <span id=sp style='padding:0 7px;border:1px solid;border-radius:3px'>All</span></div>",
    );
    let decos = decorations(&dom, "#sp");
    assert_eq!(
        decos.len(),
        1,
        "expected exactly one decoration for the span"
    );
    assert_eq!(decos[0].line, 0);
    assert!(decos[0].w > 0.0);
    let delta = decos[0].w - bare_width("All");
    assert!(
        (delta - 16.0).abs() < 1.5,
        "span should grow by 16px (lead 8 + trail 8), got delta {delta}"
    );
}

#[test]
fn nested_styled_spans_emit_separate_fragments() {
    let dom = layout(
        "<div id=root style='width:800px;font:16px sans-serif'>\
         <span id=outer style='padding:0 5px'>foo\
         <span id=inner style='padding:0 2px'>bar</span>baz</span></div>",
    );
    let outer = decorations(&dom, "#outer");
    let inner = decorations(&dom, "#inner");
    assert_eq!(outer.len(), 1, "expected one outer decoration");
    assert_eq!(inner.len(), 1, "expected one inner decoration");
    assert!(
        outer[0].w != inner[0].w || outer[0].x != inner[0].x,
        "decorations should be distinguishable by geometry"
    );
    assert!(outer[0].w > inner[0].w, "outer span is wider than inner");
}

#[test]
fn pill_topology_emits_fragment() {
    let dom = layout(
        "<div id=root style='width:800px;font:16px sans-serif'>\
         <span id=pill style='padding:0 7px;border:1px solid;border-radius:3px'>All</span></div>",
    );
    let decos = decorations(&dom, "#pill");
    assert_eq!(decos.len(), 1, "expected exactly one pill decoration");
    assert!(decos[0].w > 0.0);
    let delta = decos[0].w - bare_width("All");
    assert!(
        (delta - 16.0).abs() < 1.5,
        "pill should be 16px wider than bare text, got delta {delta}"
    );
}

#[test]
fn pill_in_paragraph_aligns_with_following_text() {
    let dom = layout(
        "<div id=root style='width:800px;font:16px sans-serif'>Before \
         <span id=pill style='padding:0 12px;border:2px solid;border-radius:6px'>PILL</span> \
         after.</div>",
    );
    let decos = decorations(&dom, "#pill");
    assert_eq!(decos.len(), 1, "expected one pill decoration");
    let pill = decos[0];
    assert!(
        pill.w > 45.0 && pill.w < 85.0,
        "pill width should be padding plus text: {}",
        pill.w
    );
    let after_node = last_child_node(&dom, "#root");
    let runs = runs(&dom, "#root");
    let after = runs
        .iter()
        .find(|run| run.node == after_node)
        .expect("post-pill text run");
    assert!(
        after.x >= pill.x + pill.w - 0.5,
        "post-pill text should start at or after the pill's right edge ({})",
        pill.x + pill.w
    );
}

#[test]
fn one_pill_with_text_around_aligns_correctly() {
    let dom = layout(
        "<div id=root style='width:800px;font:14px sans-serif'>1 item left! \
         <span id=pill style='padding:0 7px;border:1px solid'>All</span> rest</div>",
    );
    let decos = decorations(&dom, "#pill");
    assert_eq!(decos.len(), 1, "expected one pill decoration");
    let pill = decos[0];
    assert!(
        pill.w > 28.0 && pill.w < 48.0,
        "pill width should include lead and trail edges: {}",
        pill.w
    );
    let after_node = last_child_node(&dom, "#root");
    let runs = runs(&dom, "#root");
    let after = runs
        .iter()
        .find(|run| run.node == after_node)
        .expect("post-pill text run");
    assert!(
        (after.x - (pill.x + pill.w)).abs() < 1.0,
        "post-pill text should start at the decoration right edge: {} vs {}",
        after.x,
        pill.x + pill.w
    );
}

#[test]
fn todomvc_footer_topology_emits_three_correctly_positioned_fragments() {
    let dom = layout(
        "<div id=root style='width:800px;font:14px sans-serif'>1 item left! \
         <span id=a1 style='padding:3px 7px;border:1px solid;border-radius:3px'>All</span> \
         <span id=a2 style='padding:3px 7px;border:1px solid;border-radius:3px'>Active</span> \
         <span id=a3 style='padding:3px 7px;border:1px solid;border-radius:3px'>Completed</span> \
         Clear completed</div>",
    );
    let decos: Vec<_> = ["#a1", "#a2", "#a3"]
        .into_iter()
        .map(|selector| {
            let found = decorations(&dom, selector);
            assert_eq!(found.len(), 1, "expected one decoration for {selector}");
            assert_eq!(found[0].line, 0, "decoration for {selector} is on line 0");
            (selector, found[0])
        })
        .collect();
    for (selector, deco) in &decos {
        let text_node = child_text_node(&dom, *selector);
        let line_runs = runs(&dom, "#root");
        let run = line_runs
            .iter()
            .find(|run| run.node == text_node)
            .expect("pill text run");
        assert!(
            deco.x <= run.x + 0.5 && deco.x + deco.w >= run.x + run.w - 0.5,
            "decoration for {selector} must contain its text run"
        );
    }
    assert!(
        decos[0].1.x + decos[0].1.w <= decos[1].1.x + 0.5,
        "first pill must precede the second"
    );
    assert!(
        decos[1].1.x + decos[1].1.w <= decos[2].1.x + 0.5,
        "second pill must precede the third"
    );
    assert!(
        decos[0].1.x > 50.0,
        "first pill should follow the leading text; got x={}",
        decos[0].1.x
    );
}

#[test]
fn cloned_inline_box_keeps_both_edges_on_every_line() {
    let html = "<!DOCTYPE html><style>body{margin:0;font:16px/20px monospace}</style>\
         <div style='width:160px'><span id=sp style='padding:2px 8px;box-decoration-break:clone'>\
         one two three four five</span></div>";
    let dom = layout(html);
    let decos = decorations(&dom, "#sp");
    assert_eq!(decos.len(), 2, "the span spans two lines: {decos:?}");
    assert!(
        (decos[0].x - 0.0).abs() < 0.05 && (decos[0].w - 140.8).abs() < 0.05,
        "first line: {:?}",
        decos[0]
    );
    assert!(
        (decos[1].x - 0.0).abs() < 0.05 && (decos[1].w - 102.4).abs() < 0.05,
        "second line: {:?}",
        decos[1]
    );
    let sliced = layout(&html.replace("box-decoration-break:clone", "box-decoration-break:slice"));
    let sliced_decos = decorations(&sliced, "#sp");
    assert_eq!(sliced_decos.len(), 2);
    assert!(
        (sliced_decos[0].w - 132.8).abs() < 0.05,
        "slice first line: {:?}",
        sliced_decos[0]
    );
    assert!(
        (sliced_decos[1].w - 94.4).abs() < 0.05,
        "slice second line: {:?}",
        sliced_decos[1]
    );
}

#[test]
fn block_only_padding_does_not_change_line_metrics() {
    let padded = layout(
        "<div id=root style='width:800px;font:16px/20px sans-serif'>\
         <span id=sp style='padding-top:10px;padding-bottom:10px'>Hello</span></div>",
    );
    let bare = layout("<div id=root style='width:800px;font:16px/20px sans-serif'>Hello</div>");
    let with_padding = line_stats(&padded, "#root");
    let without_padding = line_stats(&bare, "#root");
    assert_eq!(
        with_padding.0, without_padding.0,
        "block-only padding changed the line count"
    );
    assert!(
        (with_padding.1 - without_padding.1).abs() < 0.01,
        "block-only padding changed the line width: {with_padding:?} vs {without_padding:?}"
    );
    assert!(
        (with_padding.2 - without_padding.2).abs() < 0.01,
        "block-only padding changed the line height: {with_padding:?} vs {without_padding:?}"
    );
    assert!(
        padded.query_selector("#sp").expect("selector parses") > 0,
        "span exists"
    );
}
