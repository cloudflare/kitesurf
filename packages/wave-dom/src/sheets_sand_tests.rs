// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sand holds the sheets of the entry lists in the same order, with the same owner, disabled
//! state, media and import parent, after every change to them.

use markup5ever::LocalName;

use crate::sand_sheets::SheetTree;
use crate::{Arc, Document, NamespaceId, NodeId, ShadowRootMode, SheetConditions};

const PAGE: &str = "<!doctype html><html><head><link id=l rel=stylesheet href=a.css>\
    <style id=s>p { color: rgb(1, 1, 1) }</style></head>\
    <body><p id=p>x</p><div id=host></div></body></html>";

fn page() -> Document {
    let mut doc = Document::from_html(PAGE);
    doc.resolve_styles();
    doc
}

fn by_id(doc: &Document, id: &str) -> NodeId {
    doc.get_element_by_id(id).expect("element with the id")
}

fn new_style(doc: &mut Document, css: &str) -> (NodeId, NodeId) {
    let style = doc.create_element(LocalName::from("style"), NamespaceId::Html, None);
    let text = doc.create_text(css);
    assert!(doc.append_child(style, text));
    (style, text)
}

/// Sand's entries of every tree equal that tree's entry list, in order.
fn assert_sheets_match(doc: &Document) {
    let styles = doc.styles.borrow();
    let sand = styles.sheets().entry_views();
    let of_tree = |tree: SheetTree| -> Vec<_> {
        sand.iter()
            .filter(|(entry_tree, ..)| *entry_tree == tree)
            .map(|(_, owner, disabled, media, parent)| (*owner, *disabled, media.clone(), *parent))
            .collect()
    };
    let document: Vec<_> = doc
        .author_stylesheets
        .iter()
        .map(|entry| {
            let parent = entry.import_parent;
            (entry.owner, entry.disabled, entry.media.clone(), parent)
        })
        .collect();
    assert_eq!(of_tree(SheetTree::Document), document, "document sheets");
    let mut counted = doc.author_stylesheets.len();
    for (shadow, list) in &doc.shadow_sheet_entries {
        let data = doc.shadow_root_data(*shadow).expect("shadow data");
        let expected: Vec<_> = list
            .iter()
            .zip(&data.sheet_owners)
            .map(|(text, (owner, sheet))| {
                let parent = text.import_parent;
                (
                    owner.or(Some(*shadow)),
                    sheet.0.disabled(),
                    text.media.clone(),
                    parent,
                )
            })
            .collect();
        assert_eq!(
            of_tree(SheetTree::Shadow(data.host)),
            expected,
            "shadow sheets"
        );
        counted += list.len();
    }
    assert_eq!(sand.len(), counted, "Sand holds no sheet of its own");
}

fn import_into(doc: &mut Document, owner: NodeId) -> u32 {
    let key = doc.sheet_key_of_owner(owner).expect("owner has a sheet");
    let css: Arc<str> = Arc::from("p { color: rgb(2, 2, 2) }");
    doc.insert_imported_sheet(key, css, None, SheetConditions::default(), 0)
        .expect("import inserts")
}

#[test]
fn sand_follows_the_document_sheet_list() {
    let mut doc = page();
    assert_sheets_match(&doc);
    let style = by_id(&doc, "s");
    import_into(&mut doc, style);
    assert_sheets_match(&doc);

    assert!(doc.set_stylesheet_disabled(style, true));
    assert_sheets_match(&doc);
    assert_eq!(doc.stylesheet_disabled(style), Some(true));
    assert!(doc.set_stylesheet_disabled(style, false));
    assert_sheets_match(&doc);

    let link = by_id(&doc, "l");
    doc.add_linked_stylesheet(link, "p { color: rgb(3, 3, 3) }", Some("screen"));
    assert_sheets_match(&doc);
    assert!(doc.set_linked_stylesheet_media(link, Some("print")));
    assert_sheets_match(&doc);

    let text = doc.last_child(style).expect("style text");
    assert!(doc.append_text_in_place(text, " div { color: rgb(4, 4, 4) }"));
    doc.resolve_styles();
    assert_sheets_match(&doc);

    assert!(doc.remove_stylesheet_for_node(style));
    assert_sheets_match(&doc);
    assert_eq!(doc.sheet_key_of_owner(style), None);
}

#[test]
fn sand_follows_the_shadow_sheet_list() {
    let mut doc = page();
    let host = by_id(&doc, "host");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let (style, text) = new_style(&mut doc, "p { color: rgb(1, 1, 1) }");
    assert!(doc.append_child(shadow, style));
    doc.resolve_styles();
    assert_sheets_match(&doc);

    import_into(&mut doc, style);
    assert_sheets_match(&doc);
    assert!(doc.set_stylesheet_disabled(style, true));
    assert_sheets_match(&doc);
    assert!(doc.set_stylesheet_disabled(style, false));
    assert_sheets_match(&doc);

    let link = doc.create_element(LocalName::from("link"), NamespaceId::Html, None);
    assert!(doc.append_child(shadow, link));
    doc.add_linked_stylesheet(link, "p { color: rgb(3, 3, 3) }", Some("screen"));
    assert_sheets_match(&doc);
    assert!(doc.set_linked_stylesheet_media(link, Some("print")));
    assert_sheets_match(&doc);

    assert!(doc.append_text_in_place(text, " div { color: rgb(4, 4, 4) }"));
    doc.resolve_styles();
    assert_sheets_match(&doc);

    assert!(doc.remove_stylesheet_for_node(style));
    assert_sheets_match(&doc);
    assert_eq!(doc.sheet_key_of_owner(style), None);
}
