// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Edits of `@counter-style` rules after a layout. A script edit of a sheet arrives as a new text
//! of its `<style>` element, or as an addition to it, and it gives no element another style.

use crate::test_support::query_selector_id;
use crate::DomHandle;

const LIST: &str = "<ol><li>one</li><li>two</li></ol><p>text</p>";
const LIST_RULE: &str = "ol { list-style-type: x }";

fn rule(symbol: &str) -> String {
    format!("@counter-style x {{ system: cyclic; symbols: {symbol}; suffix: ')'; }}")
}

struct Page {
    dom: DomHandle,
    style_text: u32,
    paragraph: u32,
}

impl Page {
    /// The list and its sheet are in the document or in a shadow tree, which keeps its sheets apart
    /// and is styled again in another way.
    fn new(css: &str, in_shadow: bool) -> Self {
        let html = "<!DOCTYPE html><div id=host></div>";
        let dom = DomHandle::new(html, "https://test.example/");
        dom.set_viewport(800, 600);
        let host = query_selector_id(&dom, "#host");
        let root = if in_shadow {
            dom.attach_shadow(host, "open") as u32
        } else {
            host
        };
        let ops = format!(
            r#"[{{"kind":"setInnerHtml","node":{root},"html":"<style>{css}</style>{LIST}"}}]"#
        );
        dom.apply_ops(&ops).expect("content parsed");
        let find = |selector: &str| {
            let found = dom.query_selector_in_subtree(root, selector);
            u32::try_from(found.expect("valid selector")).expect("element found")
        };
        let style_text = dom.child_ids(find("style"))[0];
        let paragraph = find("p");
        Self {
            dom,
            style_text,
            paragraph,
        }
    }

    fn markers(&self) -> Vec<String> {
        self.dom.resolve_layout();
        let doc = self.dom.doc_for_test().borrow();
        let boxes = doc.layout.boxes();
        let mut texts = Vec::new();
        let mut stack = vec![boxes.root().expect("root box")];
        while let Some(id) = stack.pop() {
            let item = boxes.get(id).expect("linked box");
            texts.extend(boxes.synthetic_text_of(item).map(str::to_owned));
            let children: Vec<_> = boxes.children(id).collect();
            stack.extend(children.into_iter().rev());
        }
        texts
    }

    /// Whether the next frame draws the whole page. A list of repainted elements could not cover
    /// the markers, because none of their elements changed.
    fn repaints_everything(&self) -> bool {
        let summary = self.dom.take_damage_summary();
        let damage: serde_json::Value = serde_json::from_str(&summary).expect("damage summary");
        let layout = damage["layout"].as_array().expect("layout damage");
        !layout.is_empty() || damage["layoutOverflow"] == true
    }
}

#[test]
fn an_edited_rule_reaches_every_marker_that_uses_it() {
    let edits = [
        (false, format!("{LIST_RULE}{}", rule("q")), ["q)", "q)"]),
        (true, rule("r"), ["r)", "r)"]),
        (false, LIST_RULE.to_owned(), ["1. ", "2. "]),
    ];
    for in_shadow in [false, true] {
        let page = Page::new(&format!("{LIST_RULE}{}", rule("p")), in_shadow);
        assert_eq!(page.markers(), ["p)", "p)"]);
        for (step, (is_added, css, expected)) in edits.iter().enumerate() {
            page.dom.take_damage_summary();
            let edited = if *is_added {
                page.dom.append_node_text(page.style_text, css)
            } else {
                page.dom.set_node_text(page.style_text, css)
            };
            assert!(edited);
            // Another element gets a new color in the same frame. If the frame drew only that one
            // again, the markers would stay on the screen as they were.
            let color = format!("color: rgb({}, 0, 0)", step + 1);
            assert!(page.dom.set_attribute(page.paragraph, "style", &color));
            assert_eq!(page.markers(), *expected, "in shadow: {in_shadow}");
            assert!(page.repaints_everything(), "in shadow: {in_shadow}");
        }
    }
}
