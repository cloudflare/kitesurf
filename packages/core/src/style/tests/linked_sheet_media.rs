// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A loaded `<link>` sheet follows its `media` attribute without its text, which nothing keeps
//! after the parse. Pages load a sheet with `media="print"` and switch it on when it arrives.

use crate::test_support::query_selector_id;
use crate::DomHandle;

fn loaded_page() -> (DomHandle, u32) {
    let html = r#"<!DOCTYPE html><html><head><link rel="stylesheet" href="a.css" media="print">
</head><body><p>text</p></body></html>"#;
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    let css = b"p { color: rgb(1, 2, 3); }".to_vec();
    assert!(dom.deliver_resource(1, css), "the link requested its sheet");
    let link = query_selector_id(&dom, "link");
    (dom, link)
}

fn color(dom: &DomHandle) -> String {
    dom.resolve_layout();
    let paragraph = query_selector_id(dom, "p");
    dom.computed_style_value(paragraph, "color")
        .unwrap_or_default()
}

#[test]
fn a_media_attribute_written_after_the_load_applies() {
    let (dom, link) = loaded_page();
    assert_eq!(color(&dom), "rgb(0, 0, 0)");
    dom.set_attribute(link, "media", "all");
    assert_eq!(color(&dom), "rgb(1, 2, 3)");
    dom.set_attribute(link, "media", "print");
    assert_eq!(color(&dom), "rgb(0, 0, 0)");
    dom.remove_attribute(link, "media");
    assert_eq!(color(&dom), "rgb(1, 2, 3)");
    assert!(
        !dom.has_pending_critical_resources(),
        "the sheet is not requested again"
    );
}

#[test]
fn a_removed_link_frees_its_sheet() {
    let (dom, link) = loaded_page();
    dom.set_attribute(link, "media", "all");
    assert_eq!(color(&dom), "rgb(1, 2, 3)");
    let sheet = {
        let doc = dom.doc_for_test().borrow();
        let sheet = doc.author_stylesheets().next().cloned();
        sheet.expect("the link has a sheet")
    };
    assert!(!sheet.is_unique());
    assert!(dom.remove_node(link));
    assert_eq!(color(&dom), "rgb(0, 0, 0)");
    assert!(sheet.is_unique());
}
