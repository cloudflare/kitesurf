use markup5ever::LocalName;
use style::color::AbsoluteColor;

use crate::{Document, NamespaceId, NodeId, ShadowRootMode};

fn page(head: &str) -> Document {
    let html = format!("<!doctype html><head>{head}</head><body><p id=t>text</p></body>");
    Document::from_html(&html)
}

fn rgb(red: u8, green: u8, blue: u8) -> AbsoluteColor {
    AbsoluteColor::srgb_legacy(red, green, blue, 1.0)
}

fn color(doc: &mut Document) -> AbsoluteColor {
    doc.resolve_styles();
    let node = doc.get_element_by_id("t").expect("target paragraph");
    let style = doc.computed_style(node).expect("computed style");
    *style.get_color()
}

fn by_id(doc: &Document, id: &str) -> NodeId {
    doc.get_element_by_id(id).expect("element by id")
}

fn new_default_style_meta(doc: &mut Document, content: &str) -> NodeId {
    let meta = doc.create_element(LocalName::from("meta"), NamespaceId::Html, None);
    let equiv = LocalName::from("http-equiv");
    assert!(doc.set_attr(meta, equiv, NamespaceId::None, None, "default-style"));
    let attr = LocalName::from("content");
    assert!(doc.set_attr(meta, attr, NamespaceId::None, None, content));
    meta
}

#[test]
fn meta_default_style_selects_preferred_set_and_is_case_sensitive() {
    let mut doc = page(
        "<meta http-equiv='Default-Style' content='Dark'>\
             <style id=a title=light>p { color: rgb(255, 0, 0) }</style>\
             <style id=b title=dark>p { color: rgb(0, 0, 255) }</style>\
             <style id=c title=Dark>p { color: rgb(0, 255, 0) }</style>\
             <style id=p>p { font-weight: bold }</style>",
    );
    assert_eq!(color(&mut doc), rgb(0, 255, 0));
    assert_eq!(doc.stylesheet_disabled(by_id(&doc, "a")), Some(true));
    assert_eq!(doc.stylesheet_disabled(by_id(&doc, "b")), Some(true));
    assert_eq!(doc.stylesheet_disabled(by_id(&doc, "c")), Some(false));
    assert_eq!(doc.stylesheet_disabled(by_id(&doc, "p")), Some(false));
}

#[test]
fn last_non_empty_meta_default_style_wins() {
    let mut doc = page(
        "<meta http-equiv='default-style' content='a'>\
             <meta http-equiv='default-style' content='b'>\
             <meta http-equiv='default-style' content=''>\
             <meta http-equiv='default-style'>\
             <style id=a title=a>p { color: rgb(255, 0, 0) }</style>\
             <style id=b title=b>p { color: rgb(0, 255, 0) }</style>",
    );
    assert_eq!(color(&mut doc), rgb(0, 255, 0));
    assert_eq!(doc.stylesheet_disabled(by_id(&doc, "a")), Some(true));
    assert_eq!(doc.stylesheet_disabled(by_id(&doc, "b")), Some(false));
}

#[test]
fn template_and_shadow_meta_default_style_are_ignored() {
    let mut doc = page(
        "<template><meta http-equiv='default-style' content='b'></template>\
             <style id=a title=a>p { color: rgb(255, 0, 0) }</style>\
             <style id=b title=b>p { color: rgb(0, 255, 0) }</style>",
    );
    assert_eq!(color(&mut doc), rgb(255, 0, 0));

    let host = by_id(&doc, "t");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let meta = new_default_style_meta(&mut doc, "b");
    assert!(doc.append_child(shadow, meta));
    doc.note_inserted_meta(meta);
    assert_eq!(color(&mut doc), rgb(255, 0, 0));
}

#[test]
fn http_default_style_header_selects_set_and_meta_overrides_header() {
    let mut doc = page(
        "<style id=a title=light>p { color: rgb(255, 0, 0) }</style>\
             <style id=b title=dark>p { color: rgb(0, 255, 0) }</style>\
             <link id=alt rel='alternate stylesheet' title=dark href='dark.css'>",
    );
    doc.apply_initial_default_style(Some("dark"));
    assert_eq!(color(&mut doc), rgb(0, 255, 0));
    assert_eq!(doc.stylesheet_disabled(by_id(&doc, "a")), Some(true));
    assert_eq!(doc.stylesheet_disabled(by_id(&doc, "b")), Some(false));
    let alt = by_id(&doc, "alt");
    assert!(!doc.starts_disabled(alt));

    let mut with_meta = page(
        "<meta http-equiv='default-style' content='light'>\
             <style id=a title=light>p { color: rgb(255, 0, 0) }</style>\
             <style id=b title=dark>p { color: rgb(0, 255, 0) }</style>",
    );
    with_meta.apply_initial_default_style(Some("dark"));
    assert_eq!(color(&mut with_meta), rgb(255, 0, 0));
    assert_eq!(
        with_meta.stylesheet_disabled(by_id(&with_meta, "a")),
        Some(false)
    );
    assert_eq!(
        with_meta.stylesheet_disabled(by_id(&with_meta, "b")),
        Some(true)
    );
}

#[test]
fn unmatched_default_style_disables_titled_sheets_but_keeps_persistent() {
    let mut doc = page(
        "<style id=p>p { color: rgb(0, 0, 255) }</style>\
             <style id=a title=light>p { color: rgb(255, 0, 0) }</style>",
    );
    doc.apply_initial_default_style(Some("missing"));
    assert_eq!(color(&mut doc), rgb(0, 0, 255));
    assert_eq!(doc.stylesheet_disabled(by_id(&doc, "p")), Some(false));
    assert_eq!(doc.stylesheet_disabled(by_id(&doc, "a")), Some(true));
}

#[test]
fn inserted_meta_switches_set_and_same_name_is_a_noop() {
    let mut doc = page(
        "<style id=a title=a>p { color: rgb(255, 0, 0) }</style>\
             <style id=b title=b>p { color: rgb(0, 255, 0) }</style>",
    );
    assert_eq!(color(&mut doc), rgb(255, 0, 0));

    let head = doc
        .query_selector_all(doc.root(), "head")
        .expect("head query")[0];
    let meta = new_default_style_meta(&mut doc, "b");
    assert!(doc.append_child(head, meta));
    doc.note_inserted_meta(meta);
    assert_eq!(color(&mut doc), rgb(0, 255, 0));

    let sheet_b = by_id(&doc, "b");
    assert!(doc.set_stylesheet_disabled(sheet_b, true));
    let same = new_default_style_meta(&mut doc, "b");
    assert!(doc.append_child(head, same));
    doc.note_inserted_meta(same);
    assert_eq!(doc.stylesheet_disabled(sheet_b), Some(true));
}
