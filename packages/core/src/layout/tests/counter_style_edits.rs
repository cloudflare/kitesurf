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
    root: u32,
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
            root,
            style_text,
            paragraph,
        }
    }

    /// Give an element besides the list a new color. If the next frame drew only that one again,
    /// the markers would stay on the screen as they were.
    fn recolor_paragraph(&self, red: usize) {
        let color = format!("color: rgb({red}, 0, 0)");
        assert!(self.dom.set_attribute(self.paragraph, "style", &color));
    }

    fn markers(&self) -> Vec<String> {
        self.dom.resolve_layout();
        let doc = self.dom.doc_for_test().borrow();
        let boxes = doc.layout.boxes();
        let mut texts = Vec::new();
        let mut stack = vec![boxes.root().expect("root box")];
        while let Some(id) = stack.pop() {
            let item = boxes.get(id).expect("linked box");
            texts.extend(boxes.synthetic_text_of(id, item).map(str::to_owned));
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
            page.recolor_paragraph(step + 1);
            assert_eq!(page.markers(), *expected, "in shadow: {in_shadow}");
            assert!(page.repaints_everything(), "in shadow: {in_shadow}");
        }
    }
}

/// The ways for a list to use the symbol `$` of a style: by name, through other styles, in
/// generated content, and without any rule.
const USES: [&str; 8] = [
    "@counter-style y { system: extends x } ol { list-style-type: y }",
    "@counter-style y { system: fixed; symbols: a; fallback: x } ol { list-style-type: y }",
    "@counter-style y { system: fixed; symbols: a; fallback: z }\
     @counter-style z { system: extends x } ol { list-style-type: y }",
    "ol { counter-reset: n; list-style-type: none } li { counter-increment: n }\
     li::before { content: counter(n, x) }",
    "ol { counter-reset: n; list-style-type: none } li { counter-increment: n }\
     li::before { content: counters(n, '.', x) }",
    "li::marker { content: counter(list-item, x) }",
    "ol { list-style-type: symbols(cyclic '$') }",
    "li::before { content: counter(list-item, symbols(cyclic '$')) }",
];

#[test]
fn an_edit_reaches_what_uses_the_style_in_another_way() {
    for in_shadow in [false, true] {
        for uses in USES {
            let css = |symbol: &str| format!("{}{}", uses.replace('$', symbol), rule(symbol));
            let page = Page::new(&css("p"), in_shadow);
            let before = page.markers();
            for (step, reads_style) in [true, false].into_iter().enumerate() {
                let symbol = ["q", "r"][step];
                page.dom.take_damage_summary();
                assert!(page.dom.set_node_text(page.style_text, &css(symbol)));
                page.recolor_paragraph(step + 1);
                if reads_style {
                    // This resolves styles alone. The layout comes later, and has to learn of the
                    // rule as well.
                    let color = page.dom.computed_style_value(page.paragraph, "color");
                    assert_eq!(color.as_deref(), Some("rgb(1, 0, 0)"));
                }
                let case = format!("{uses}, in shadow: {in_shadow}, read: {reads_style}");
                let after = page.markers();
                assert_eq!(
                    after,
                    Page::new(&css(symbol), in_shadow).markers(),
                    "{case}"
                );
                assert_ne!(after, before, "{case}");
                assert!(page.repaints_everything(), "{case}");
            }
        }
    }
}

#[test]
fn a_sheet_of_counter_styles_that_goes_out_of_use_repaints_the_markers() {
    type Way = fn(&DomHandle, u32);
    let ways: [(&str, Way); 3] = [
        ("disabled", |dom, sheet| {
            assert!(dom.set_style_sheet_disabled(sheet, true));
        }),
        ("another medium", |dom, sheet| {
            assert!(dom.set_attribute(sheet, "media", "print"));
        }),
        ("removed", |dom, sheet| assert!(dom.remove_node(sheet))),
    ];
    for in_shadow in [false, true] {
        for (way, take_away) in ways {
            // The list keeps the name in its style, so nothing about an element tells that the
            // rule is gone.
            let sheets = format!("{LIST_RULE}</style><style id=own>{}", rule("p"));
            let page = Page::new(&sheets, in_shadow);
            assert_eq!(page.markers(), ["p)", "p)"]);
            page.dom.take_damage_summary();
            let own = page.dom.query_selector_in_subtree(page.root, "#own");
            let own = u32::try_from(own.expect("valid selector")).expect("second sheet");
            take_away(&page.dom, own);
            page.recolor_paragraph(1);
            assert_eq!(
                page.markers(),
                ["1. ", "2. "],
                "{way}, in shadow: {in_shadow}"
            );
            assert!(page.repaints_everything(), "{way}, in shadow: {in_shadow}");
        }
    }
}
