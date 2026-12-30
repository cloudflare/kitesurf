// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline-block padding and borders must paint once, through the block path, not again as
//! inline decoration.

#![cfg(test)]

use crate::wave_doc::WaveDoc;
use crate::DomHandle;
use wave_dom::NodeId;
use wave_layout::fragment::LineItem;

fn decoration_count(doc: &WaveDoc, target: NodeId) -> usize {
    let tree = doc.layout.fragments();
    let fragments = doc
        .iter_nodes()
        .flat_map(|(node, _)| tree.fragments_for_node(node).iter().copied());
    let lines = fragments
        .filter_map(|frag_id| tree.get(frag_id))
        .flat_map(|fragment| tree.lines_for(fragment));
    lines
        .flat_map(|line| tree.line_items(line))
        .filter_map(|item| match item {
            LineItem::InlineBoxDecoration {
                node_id: Some(id), ..
            } if *id == target => Some(()),
            _ => None,
        })
        .count()
}

#[test]
fn inline_block_anchor_emits_no_fragment_for_its_own_box() {
    let html = r##"<!DOCTYPE html>
<html><head><style>
* { box-sizing: border-box; margin: 0; padding: 0; }
nav a.btn {
  display: inline-block;
  padding: 6px 10px;
  border: 1px solid #777;
  border-radius: 3px;
  text-decoration: none;
}
</style></head>
<body>
<nav>
<a class="btn" href="#">Download</a>
<a class="btn" href="#">View</a>
</nav>
</body></html>"##;

    let dom = DomHandle::new(html, "https://test.example/");
    dom.resolve_layout();
    let doc = dom.doc_for_test().borrow();
    let anchors = doc
        .query_selector_all(doc.root(), "a.btn")
        .expect("selector parses");
    assert!(!anchors.is_empty(), "the fixture has inline-block anchors");
    for anchor in anchors {
        let count = decoration_count(&doc, anchor);
        assert_eq!(
            count, 0,
            "display:inline-block <a> should not emit an inline box decoration for itself; \
             a second decoration draws a second border over the block border"
        );
    }
}

#[test]
fn true_inline_anchor_still_emits_fragment() {
    let html = r##"<!DOCTYPE html>
<html><head><style>
* { box-sizing: border-box; margin: 0; padding: 0; }
p { padding: 0; }
a.pill {
  /* display: inline by default */
  padding: 3px 7px;
  border: 1px solid rgba(175, 47, 47, 0.4);
  border-radius: 3px;
  text-decoration: none;
}
</style></head>
<body>
<p>before <a class="pill" href="#">All</a> after</p>
</body></html>"##;

    let dom = DomHandle::new(html, "https://test.example/");
    dom.resolve_layout();
    let doc = dom.doc_for_test().borrow();
    let anchor = doc
        .query_selector(doc.root(), "a.pill")
        .expect("selector parses")
        .expect("the inline anchor exists");
    assert_eq!(
        decoration_count(&doc, anchor),
        1,
        "a true inline <a class=pill> with border should emit exactly one decoration"
    );
}

#[test]
fn inline_flex_anchor_emits_no_fragment_for_its_own_box() {
    let html = r##"<!DOCTYPE html>
<html><head><style>
* { box-sizing: border-box; margin: 0; padding: 0; }
nav a.btn {
  display: inline-flex;
  padding: 6px 10px;
  border: 1px solid #777;
  text-decoration: none;
}
</style></head>
<body>
<nav>
<a class="btn" href="#">Hello</a>
</nav>
</body></html>"##;

    let dom = DomHandle::new(html, "https://test.example/");
    dom.resolve_layout();
    let doc = dom.doc_for_test().borrow();
    let anchors = doc
        .query_selector_all(doc.root(), "a.btn")
        .expect("selector parses");
    assert!(!anchors.is_empty(), "the fixture has inline-flex anchors");
    for anchor in anchors {
        let count = decoration_count(&doc, anchor);
        assert_eq!(
            count, 0,
            "display:inline-flex <a> should not emit an inline box decoration for itself"
        );
    }
}
