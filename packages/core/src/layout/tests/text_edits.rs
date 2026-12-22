// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Edits of text that change the size of other boxes. No style changes and no box comes or goes,
//! so only the dirty text shows that the page needs a layout.

use crate::DomHandle;

type Rect = (f32, f32, f32, f32);

fn page(text: &str) -> DomHandle {
    let html = format!(
        "<!doctype html><style>body,p{{margin:0;font:10px/10px monospace}}td{{padding:0}}</style>\
         <table><tr><td id=cell>{text}</td><td id=next>next</td></tr></table>\
         <p id=box style='width:60px'><i id=inner>{text}</i><br></p><p id=after>after</p>"
    );
    let dom = DomHandle::new(&html, "https://example.test/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn id(dom: &DomHandle, selector: &str) -> u32 {
    dom.query_selector(selector).unwrap_or(-1) as u32
}

fn text_in(dom: &DomHandle, selector: &str) -> u32 {
    dom.child_ids(id(dom, selector))[0]
}

fn rects(dom: &DomHandle) -> Vec<Rect> {
    let selectors = ["#cell", "#next", "#box", "#inner", "#after"];
    let rect = |selector: &str| dom.test_get_inline_aware_rect(id(dom, selector));
    selectors.map(rect).to_vec()
}

/// What the page's scripts call for `nodeValue`, `appendData` and `textContent`. The last one
/// frees the old text, or keeps it when a script still holds it.
const EDITS: [fn(&DomHandle, &str); 5] = [
    |dom, selector| assert!(dom.set_node_text(text_in(dom, selector), "one two three")),
    |dom, selector| assert!(dom.append_node_text(text_in(dom, selector), " two three")),
    |dom, selector| assert!(dom.set_node_text(id(dom, selector), "one two three")),
    |dom, selector| {
        assert!(dom.drop_node(text_in(dom, selector)));
        let text = dom.create_text_node("one two three");
        assert!(dom.append_child_node(id(dom, selector), text));
    },
    |dom, selector| {
        dom.remove_node(text_in(dom, selector));
        let text = dom.create_text_node("one two three");
        assert!(dom.append_child_node(id(dom, selector), text));
    },
];

#[test]
fn an_edited_text_moves_the_boxes_around_it() {
    let expected = rects(&page("one two three"));
    for (index, edit) in EDITS.iter().enumerate() {
        let dom = page("one");
        let before = rects(&dom);
        for selector in ["#cell", "#inner"] {
            edit(&dom, selector);
        }
        let after = rects(&dom);
        assert_ne!(before, after, "edit {index}");
        assert_eq!(after, expected, "edit {index}");
    }
}

#[test]
fn a_read_between_taking_a_text_out_and_putting_one_in_sees_no_text() {
    let expected = rects(&page("one two three"));
    let dom = page("one");
    for selector in ["#cell", "#inner"] {
        assert!(dom.drop_node(text_in(&dom, selector)));
    }
    assert_eq!(rects(&dom), rects(&page("")));
    for selector in ["#cell", "#inner"] {
        let text = dom.create_text_node("one two three");
        assert!(dom.append_child_node(id(&dom, selector), text));
    }
    assert_eq!(rects(&dom), expected);
}
