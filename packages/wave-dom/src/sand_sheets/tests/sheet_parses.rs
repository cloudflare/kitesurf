// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Editing one sheet re-parses only that sheet in Sand.

use markup5ever::LocalName;

use crate::{Document, NamespaceId, NodeId, SAND_SHEET_PARSES};

fn by_id(doc: &Document, id: &str) -> NodeId {
    doc.get_element_by_id(id).expect(id)
}

fn sand_parses(run: impl FnOnce()) -> usize {
    let before = SAND_SHEET_PARSES.get();
    run();
    SAND_SHEET_PARSES.get() - before
}

fn ten_styles() -> Document {
    let mut head = String::new();
    for i in 0..10 {
        head.push_str(&format!(
            "<style id=s{i}>#x {{ color: rgb({i}, 0, 0) }}</style>"
        ));
    }
    let html =
        format!("<!doctype html><html><head>{head}</head><body><div id=x>x</div></body></html>");
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    doc
}

#[test]
fn editing_one_of_ten_style_elements_parses_only_that_sheet_in_sand() {
    let mut doc = ten_styles();
    let style = by_id(&doc, "s5");
    let text = doc.last_child(style).expect("style text");
    let count = sand_parses(|| {
        assert!(doc.set_text(text, "#x { color: rgb(99, 0, 0) }"));
        doc.resolve_styles();
    });
    assert_eq!(count, 1, "one changed sheet");
}

#[test]
fn editing_one_of_ten_linked_sheets_parses_only_that_sheet_in_sand() {
    let mut doc = Document::from_html(
        "<!doctype html><html><head></head><body><div id=x>x</div></body></html>",
    );
    let head = doc
        .query_selector(doc.root(), "head")
        .expect("head")
        .expect("head");
    let mut links = Vec::new();
    for i in 0..10 {
        let link = doc.create_element(LocalName::from("link"), NamespaceId::Html, None);
        assert!(doc.append_child(head, link));
        doc.add_linked_stylesheet(link, &format!("#x {{ color: rgb({i}, 0, 0) }}"), None);
        links.push(link);
    }
    doc.resolve_styles();
    let count = sand_parses(|| {
        assert!(doc.set_linked_rules(links[5], vec!["#x { color: rgb(99, 0, 0) }".to_owned()]));
        doc.resolve_styles();
    });
    assert_eq!(count, 1, "one changed linked sheet");
}
