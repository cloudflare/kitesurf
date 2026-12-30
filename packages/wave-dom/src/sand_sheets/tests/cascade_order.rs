// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Origin and order of document, shadow and adopted sheets, checked against Chrome's values.

use std::sync::Arc;

use markup5ever::LocalName;

use crate::sand_dom::SandDom;
use crate::sand_sheets::{SheetKey, SheetSpec, SheetTree};
use crate::{Document, NodeId, ShadowRootMode};

fn by_id(doc: &Document, id: &str) -> NodeId {
    doc.get_element_by_id(id).expect(id)
}

fn sand_value(doc: &Document, node: NodeId, property: &str) -> Option<String> {
    let style = doc.style_id(node)?;
    doc.styles().pool.serialize_property(style, property)
}

fn resolved(mut doc: Document) -> Document {
    doc.resolve_styles();
    doc
}

fn spec(css: &str, owner: Option<NodeId>, tree: SheetTree) -> SheetSpec<'_> {
    SheetSpec {
        css: Arc::from(css),
        owner,
        tree,
        media: None,
        media_conditions: &[],
        layer: None,
        supports: None,
        import_parent: None,
        disabled: false,
        base: None,
    }
}

fn adopt_in_document(doc: &Document, css: &str) -> SheetKey {
    let dom = SandDom::new(doc);
    doc.sheets_mut()
        .adopt_constructable(spec(css, None, SheetTree::Document), &dom)
}

fn shadow_child(doc: &Document, shadow: NodeId, id: &str) -> NodeId {
    doc.query_selector(shadow, &format!("#{id}"))
        .expect("selector")
        .expect("element")
}

#[test]
fn author_rules_cannot_show_hidden_inputs() {
    // Chrome 159: none for all three; a hidden div and a text input take the author's value.
    let doc = resolved(Document::from_html(
        "<!doctype html><style>input,audio,div{display:block}</style>\
         <input type=hidden id=a><audio id=b></audio>\
         <input type=HIDDEN id=c style='display:block!important'>\
         <div hidden id=d></div><input id=e>",
    ));
    for (id, expected) in [
        ("a", "none"),
        ("b", "none"),
        ("c", "none"),
        ("d", "block"),
        ("e", "block"),
    ] {
        let shown = sand_value(&doc, by_id(&doc, id), "display");
        assert_eq!(shown.as_deref(), Some(expected), "{id}");
    }
}

#[test]
fn user_agent_normal_rules_lose_to_author_rules() {
    // Chrome: hidden div display block, p display inline.
    let doc = resolved(Document::from_html(
        "<!doctype html><div id=x hidden style='display:block'>x</div>\
         <p id=y style='display:inline'>y</p>",
    ));
    assert_eq!(
        sand_value(&doc, by_id(&doc, "x"), "display").as_deref(),
        Some("block")
    );
    assert_eq!(
        sand_value(&doc, by_id(&doc, "y"), "display").as_deref(),
        Some("inline")
    );
}

#[test]
fn user_agent_important_rules_beat_author_important_rules() {
    // Chrome keeps input[type=hidden] at display none even with an important author rule.
    let mut doc = resolved(Document::from_html(
        "<!doctype html><input id=x type=hidden style='display:block !important'>",
    ));
    {
        let dom = SandDom::new(&doc);
        let css = "input[type=\"hidden\" i] { display: none !important }";
        assert!(doc.sheets_mut().add_ua_sheet(Arc::from(css), &dom));
    }
    doc.resolve_styles();
    assert_eq!(
        sand_value(&doc, by_id(&doc, "x"), "display").as_deref(),
        Some("none")
    );
}

#[test]
fn author_layers_and_their_reverse_important_order_match_chrome() {
    // Chrome values: l1 blue, l2 unlayered, l3 earlier layer important, l4 layered important,
    // y1 blue.
    let html = "<!doctype html><html><head><style>\
        @layer la, lb;\
        @layer la { #l1 { color: rgb(1, 0, 0) } }\
        @layer lb { #l1 { color: rgb(2, 0, 0) } }\
        #l2 { color: rgb(3, 0, 0) }\
        @layer lc { #l2 { color: rgb(4, 0, 0) } }\
        @layer ld, le;\
        @layer ld { #l3 { color: rgb(5, 0, 0) !important } }\
        @layer le { #l3 { color: rgb(6, 0, 0) !important } }\
        @layer lf { #l4 { color: rgb(7, 0, 0) !important } }\
        #l4 { color: rgb(8, 0, 0) !important }\
        </style><style>@layer x1, x2;</style>\
        <style>@layer x1 { #y1 { color: rgb(1, 0, 0) } }</style>\
        <style>@layer x2 { #y1 { color: rgb(2, 0, 0) } }</style></head><body>\
        <div id=l1>1</div><div id=l2>2</div><div id=l3>3</div><div id=l4>4</div>\
        <div id=y1>y</div></body></html>";
    let doc = resolved(Document::from_html(html));
    for (id, expected) in [
        ("l1", "rgb(2, 0, 0)"),
        ("l2", "rgb(3, 0, 0)"),
        ("l3", "rgb(5, 0, 0)"),
        ("l4", "rgb(7, 0, 0)"),
        ("y1", "rgb(2, 0, 0)"),
    ] {
        assert_eq!(
            sand_value(&doc, by_id(&doc, id), "color").as_deref(),
            Some(expected),
            "#{id}"
        );
    }
}

#[test]
fn shadow_tree_sheets_style_only_their_own_tree() {
    // Chrome: light #s red, shadow #s black, shadow #x blue from its own sheet.
    let mut doc = resolved(Document::from_html(
        "<!doctype html><html><body><div id=host></div><div id=s>light</div>\
         <div id=x>light</div><style>#s { color: rgb(255, 0, 0) }</style></body></html>",
    ));
    let host = by_id(&doc, "host");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow");
    doc.set_inner_html(
        shadow,
        "<style>#x { color: rgb(0, 0, 255) }</style>\
         <div id=s>shadow</div><div id=x>shadow</div>",
    );
    doc.resolve_styles();
    assert_eq!(
        sand_value(&doc, by_id(&doc, "s"), "color").as_deref(),
        Some("rgb(255, 0, 0)")
    );
    assert_eq!(
        sand_value(&doc, by_id(&doc, "x"), "color").as_deref(),
        Some("rgb(0, 0, 0)")
    );
    let shadow_s = shadow_child(&doc, shadow, "s");
    let shadow_x = shadow_child(&doc, shadow, "x");
    assert_eq!(
        sand_value(&doc, shadow_s, "color").as_deref(),
        Some("rgb(0, 0, 0)")
    );
    assert_eq!(
        sand_value(&doc, shadow_x, "color").as_deref(),
        Some("rgb(0, 0, 255)")
    );
}

#[test]
fn adopted_sheets_win_after_document_and_shadow_style_sheets() {
    // Chrome: adopted sheet after style red gives blue in document and shadow root.
    let mut doc = resolved(Document::from_html(
        "<!doctype html><html><head><style>#a1 { color: rgb(255, 0, 0) }</style></head>\
         <body><div id=a1>a</div><div id=host></div></body></html>",
    ));
    adopt_in_document(&doc, "#a1 { color: rgb(0, 0, 255) }");
    doc.resolve_styles();
    assert_eq!(
        sand_value(&doc, by_id(&doc, "a1"), "color").as_deref(),
        Some("rgb(0, 0, 255)")
    );

    let host = by_id(&doc, "host");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow");
    doc.set_inner_html(
        shadow,
        "<style>#x1 { color: rgb(0, 128, 0) }</style><div id=x1>x</div>",
    );
    doc.resolve_styles();
    let dom = SandDom::new(&doc);
    let adopted = doc.sheets_mut().adopt_constructable(
        spec(
            "#x1 { color: rgb(0, 0, 255) }",
            Some(shadow),
            SheetTree::Shadow(host),
        ),
        &dom,
    );
    assert!(matches!(adopted, SheetKey(_)));
    doc.resolve_styles();
    let shadow_x = shadow_child(&doc, shadow, "x1");
    assert_eq!(
        sand_value(&doc, shadow_x, "color").as_deref(),
        Some("rgb(0, 0, 255)")
    );
}

#[test]
fn one_adopted_sheet_in_two_roots_styles_both_after_their_own_sheets() {
    // Chrome: the same constructed sheet adopted in the document and a shadow root wins in both.
    let mut doc = resolved(Document::from_html(
        "<!doctype html><html><head><style>#o3 { color: rgb(255, 0, 0) }</style></head>\
         <body><div id=o3>o</div><div id=host></div></body></html>",
    ));
    let host = by_id(&doc, "host");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow");
    doc.set_inner_html(
        shadow,
        "<style>#x3 { color: rgb(0, 128, 0) }</style><div id=x3>x</div>",
    );
    doc.resolve_styles();
    let css = "#o3 { color: rgb(0, 0, 255) } #x3 { color: rgb(0, 0, 255) }";
    let source = adopt_in_document(&doc, css);
    let dom = SandDom::new(&doc);
    let shared = doc
        .sheets_mut()
        .share_constructable(source, 1, Some(shadow), SheetTree::Shadow(host), &dom)
        .expect("shared");
    assert!(matches!(shared, SheetKey(_)));
    doc.resolve_styles();
    assert_eq!(
        sand_value(&doc, by_id(&doc, "o3"), "color").as_deref(),
        Some("rgb(0, 0, 255)")
    );
    let shadow_x = shadow_child(&doc, shadow, "x3");
    assert_eq!(
        sand_value(&doc, shadow_x, "color").as_deref(),
        Some("rgb(0, 0, 255)")
    );
}

#[test]
fn a_sheet_inserted_in_the_middle_keeps_its_place_in_tree_order() {
    // Chrome: inserting rgb(3,0,0) before the blue sheet leaves blue; appending rgb(4,0,0) wins.
    let mut doc = resolved(Document::from_html(
        "<!doctype html><html><body>\
         <style id=a>#m1 { color: rgb(1, 0, 0) }</style>\
         <style id=b>#m1 { color: rgb(2, 0, 0) }</style>\
         <div id=m1>m</div></body></html>",
    ));
    let body = doc
        .query_selector(doc.root(), "body")
        .expect("body")
        .expect("body");
    let b = by_id(&doc, "b");
    let mid = doc.create_element(LocalName::from("style"), crate::NamespaceId::Html, None);
    let text = doc.create_text("#m1 { color: rgb(3, 0, 0) }");
    assert!(doc.append_child(mid, text));
    assert!(doc.insert_before(b, mid));
    doc.resolve_styles();
    assert_eq!(
        sand_value(&doc, by_id(&doc, "m1"), "color").as_deref(),
        Some("rgb(2, 0, 0)")
    );
    let last = doc.create_element(LocalName::from("style"), crate::NamespaceId::Html, None);
    let text = doc.create_text("#m1 { color: rgb(4, 0, 0) }");
    assert!(doc.append_child(last, text));
    assert!(doc.append_child(body, last));
    doc.resolve_styles();
    assert_eq!(
        sand_value(&doc, by_id(&doc, "m1"), "color").as_deref(),
        Some("rgb(4, 0, 0)")
    );
}
