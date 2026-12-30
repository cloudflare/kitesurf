// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::wave_doc::WaveDoc;
use wave_dom::{Document, NodeId, Viewport};

const PAGE_URL: &str = "https://test.example/page.html";
const MAIN_URL: &str = "https://test.example/main.css";

fn open(markup: &str, width: f32) -> WaveDoc {
    crate::style::cssom::init_style_prefs();
    let base = url::Url::parse(PAGE_URL).expect("base url parses");
    let dom = Document::parse_html_parts_deferred(
        &[markup],
        base,
        Viewport {
            width,
            height: 600.0,
            hidpi_scale: 1.0,
        },
        true,
    );
    WaveDoc::from_document(dom, wave_text::fonts::FontRegistry::new())
}

fn sand_color(doc: &WaveDoc, node: NodeId) -> String {
    let styles = doc.dom.styles();
    let style = styles.style_for(node.index() as usize);
    styles
        .pool
        .serialize_property(style, "color")
        .unwrap_or_default()
}

fn paragraph(doc: &WaveDoc) -> NodeId {
    doc.query_selector(doc.root(), "#p")
        .expect("selector parses")
        .expect("paragraph exists")
}

fn deliver_link(doc: &mut WaveDoc, css: &str) {
    let link = doc
        .query_selector(doc.root(), "link")
        .expect("selector parses")
        .expect("link exists");
    doc.deliver_stylesheet(Some(link), MAIN_URL, css);
}

fn resolve_color(doc: &mut WaveDoc) -> String {
    let _ = doc.resolve_style_only(0.0);
    sand_color(doc, paragraph(doc))
}

#[test]
fn imports_follow_media_supports_and_layer_conditions() {
    let mut doc = open(
        "<!doctype html><link rel=stylesheet href=main.css><p id=p>x</p>",
        800.0,
    );
    deliver_link(
        &mut doc,
        "@import url(print.css) print;\
         @import url(grid.css) supports(display: grid);\
         @import url(layered.css) layer(base);\
         @import url(wide.css) (min-width: 1000px);\
         p { color: rgb(1, 1, 1) }",
    );
    doc.deliver_stylesheet(
        None,
        "https://test.example/print.css",
        "p { color: rgb(255, 0, 0) }",
    );
    doc.deliver_stylesheet(
        None,
        "https://test.example/grid.css",
        "p { background-color: rgb(0, 128, 0) }",
    );
    doc.deliver_stylesheet(
        None,
        "https://test.example/layered.css",
        "p { color: rgb(0, 0, 255) }",
    );
    doc.deliver_stylesheet(
        None,
        "https://test.example/wide.css",
        "p { background-color: rgb(9, 9, 9) }",
    );
    let _ = doc.resolve_style_only(0.0);
    let p = paragraph(&doc);
    let styles = doc.dom.styles();
    let style = styles.style_for(p.index() as usize);
    let background = styles
        .pool
        .serialize_property(style, "background-color")
        .unwrap_or_default();
    drop(styles);
    assert_eq!(sand_color(&doc, p), "rgb(1, 1, 1)");
    assert_eq!(background, "rgb(0, 128, 0)");

    doc.dom.set_media_type(true);
    assert_eq!(resolve_color(&mut doc), "rgb(255, 0, 0)");
    doc.dom.set_media_type(false);
    assert_eq!(resolve_color(&mut doc), "rgb(1, 1, 1)");

    doc.dom.set_viewport(Viewport {
        width: 1200.0,
        height: 600.0,
        hidpi_scale: 1.0,
    });
    let _ = doc.resolve_style_only(0.0);
    let styles = doc.dom.styles();
    let style = styles.style_for(p.index() as usize);
    let background = styles
        .pool
        .serialize_property(style, "background-color")
        .unwrap_or_default();
    assert_eq!(background, "rgb(9, 9, 9)");
}

fn sand_property(doc: &WaveDoc, node: NodeId, name: &str) -> String {
    let styles = doc.dom.styles();
    let style = styles.style_for(node.index() as usize);
    styles
        .pool
        .serialize_property(style, name)
        .unwrap_or_default()
}

fn by_id(doc: &WaveDoc, id: &str) -> NodeId {
    doc.query_selector(doc.root(), &format!("#{id}"))
        .expect("selector parses")
        .expect("element exists")
}

fn resolve_property(doc: &mut WaveDoc, id: &str, name: &str) -> String {
    let _ = doc.resolve_style_only(0.0);
    sand_property(doc, by_id(doc, id), name)
}

#[test]
fn an_import_stands_before_the_rules_of_the_sheet_that_imports_it() {
    let mut doc = open(
        "<!doctype html><link rel=stylesheet href=main.css><p id=p>x</p>",
        800.0,
    );
    deliver_link(&mut doc, "@import url(a.css); p { color: rgb(0, 0, 255) }");
    doc.deliver_stylesheet(
        None,
        "https://test.example/a.css",
        "p { color: rgb(255, 0, 0) }",
    );
    assert_eq!(resolve_property(&mut doc, "p", "color"), "rgb(0, 0, 255)");
}

#[test]
fn nested_imports_keep_their_source_order() {
    let mut doc = open(
        "<!doctype html><link rel=stylesheet href=main.css><p id=p>x</p><p id=q>y</p>",
        800.0,
    );
    deliver_link(&mut doc, "@import url(b.css); p { color: rgb(0, 0, 255) }");
    doc.deliver_stylesheet(
        None,
        "https://test.example/b.css",
        "@import url(c.css); p { color: rgb(255, 0, 0) }",
    );
    doc.deliver_stylesheet(
        None,
        "https://test.example/c.css",
        "p { color: rgb(0, 128, 0) } q { color: rgb(0, 128, 0) }",
    );
    // b's own red rule wins over c's green, and main's blue wins over b's red.
    let _ = doc.resolve_style_only(0.0);
    assert_eq!(
        sand_property(&doc, by_id(&doc, "p"), "color"),
        "rgb(0, 0, 255)"
    );
    assert_eq!(
        sand_property(&doc, by_id(&doc, "q"), "color"),
        "rgb(255, 0, 0)"
    );
}

#[test]
fn an_import_that_arrives_late_still_stands_before_the_importing_sheet() {
    let mut doc = open(
        "<!doctype html><link rel=stylesheet href=main.css><p id=p>x</p>",
        800.0,
    );
    deliver_link(&mut doc, "@import url(a.css); p { color: rgb(0, 0, 255) }");
    assert_eq!(resolve_property(&mut doc, "p", "color"), "rgb(0, 0, 255)");
    doc.deliver_stylesheet(
        None,
        "https://test.example/a.css",
        "p { color: rgb(255, 0, 0) }",
    );
    assert_eq!(resolve_property(&mut doc, "p", "color"), "rgb(0, 0, 255)");
}

#[test]
fn an_import_keeps_its_namespace_under_a_media_condition() {
    let mut doc = open(
        "<!doctype html><link rel=stylesheet href=main.css><p id=p>x</p>",
        800.0,
    );
    deliver_link(&mut doc, "@import url(ns.css) screen;");
    doc.deliver_stylesheet(
        None,
        "https://test.example/ns.css",
        "@charset \"utf-8\";\
         @namespace h url(http://www.w3.org/1999/xhtml);\
         h|p { color: rgb(255, 0, 0) }",
    );
    assert_eq!(resolve_property(&mut doc, "p", "color"), "rgb(255, 0, 0)");
}

#[test]
fn layer_order_follows_the_import_place() {
    let mut doc = open(
        "<!doctype html><link rel=stylesheet href=one.css><link rel=stylesheet href=two.css>\
         <p id=a>x</p><p id=b>y</p>",
        800.0,
    );
    let links: Vec<NodeId> = doc
        .query_selector_all(doc.root(), "link")
        .expect("selector parses");
    doc.deliver_stylesheet(
        Some(links[0]),
        "https://test.example/one.css",
        "@layer a; @import url(x.css) layer(b); @layer a { #a { color: rgb(255, 0, 0) } }",
    );
    doc.deliver_stylesheet(
        Some(links[1]),
        "https://test.example/two.css",
        "@import url(x.css) layer(b); @layer a; @layer a { #b { color: rgb(255, 0, 0) } }",
    );
    doc.deliver_stylesheet(
        None,
        "https://test.example/x.css",
        "#a, #b { color: rgb(0, 128, 0) }",
    );
    let _ = doc.resolve_style_only(0.0);
    // In one.css, layer a is declared before layer b, so b wins.
    assert_eq!(
        sand_property(&doc, by_id(&doc, "a"), "color"),
        "rgb(0, 128, 0)"
    );
    // In two.css, layer b comes from the import before layer a, so a wins.
    assert_eq!(
        sand_property(&doc, by_id(&doc, "b"), "color"),
        "rgb(255, 0, 0)"
    );
}

#[test]
fn two_imports_of_one_url_each_apply() {
    let mut doc = open(
        "<!doctype html><link rel=stylesheet href=main.css><p id=q>x</p>",
        800.0,
    );
    deliver_link(
        &mut doc,
        "@import url(a.css) print; @import url(a.css) screen;",
    );
    doc.deliver_stylesheet(
        None,
        "https://test.example/a.css",
        "q { color: rgb(255, 0, 0) }",
    );
    assert_eq!(resolve_property(&mut doc, "q", "color"), "rgb(255, 0, 0)");
    doc.dom.set_media_type(true);
    assert_eq!(resolve_property(&mut doc, "q", "color"), "rgb(255, 0, 0)");
}

#[test]
fn replacing_the_importing_sheet_drops_its_imports() {
    let mut doc = open(
        "<!doctype html><link rel=stylesheet href=main.css><p id=q>x</p>",
        800.0,
    );
    deliver_link(&mut doc, "@import url(a.css);");
    doc.deliver_stylesheet(
        None,
        "https://test.example/a.css",
        "q { color: rgb(255, 0, 0) }",
    );
    assert_eq!(resolve_property(&mut doc, "q", "color"), "rgb(255, 0, 0)");
    deliver_link(&mut doc, "q { color: rgb(0, 0, 255) }");
    assert_eq!(resolve_property(&mut doc, "q", "color"), "rgb(0, 0, 255)");
}

#[test]
fn a_failed_import_leaves_the_importing_sheet_rules() {
    let mut doc = open(
        "<!doctype html><link rel=stylesheet href=main.css><p id=p>x</p>",
        800.0,
    );
    deliver_link(
        &mut doc,
        "@import url(missing.css); p { color: rgb(0, 0, 255) }",
    );
    assert_eq!(resolve_property(&mut doc, "p", "color"), "rgb(0, 0, 255)");
}

#[test]
fn an_import_cycle_keeps_the_source_order_of_the_importing_sheet() {
    let mut doc = open(
        "<!doctype html><link rel=stylesheet href=main.css><p id=p>x</p>",
        800.0,
    );
    deliver_link(&mut doc, "@import url(a.css);");
    doc.deliver_stylesheet(
        None,
        "https://test.example/a.css",
        "@import url(b.css); p { color: rgb(255, 0, 0) }",
    );
    doc.deliver_stylesheet(
        None,
        "https://test.example/b.css",
        "@import url(a.css); p { color: rgb(0, 128, 0) }",
    );
    // Chrome gives rgb(255, 0, 0): a's own rule follows the sheet b imports.
    assert_eq!(resolve_property(&mut doc, "p", "color"), "rgb(255, 0, 0)");
}

#[test]
fn one_url_imported_by_two_sheets_applies_at_each_place() {
    let mut doc = open(
        "<!doctype html><link rel=stylesheet href=one.css>\
         <link rel=stylesheet href=two.css><p id=p>x</p>",
        800.0,
    );
    let links: Vec<NodeId> = doc
        .query_selector_all(doc.root(), "link")
        .expect("selector parses");
    doc.deliver_stylesheet(
        Some(links[0]),
        "https://test.example/one.css",
        "@import url(x.css); p { color: rgb(255, 0, 0) }",
    );
    doc.deliver_stylesheet(
        Some(links[1]),
        "https://test.example/two.css",
        "@import url(x.css);",
    );
    doc.deliver_stylesheet(
        None,
        "https://test.example/x.css",
        "p { color: rgb(0, 128, 0) }",
    );
    // Chrome gives rgb(0, 128, 0): the second copy follows one.css's own rule.
    assert_eq!(resolve_property(&mut doc, "p", "color"), "rgb(0, 128, 0)");
}

#[test]
fn disabling_and_enabling_a_link_takes_its_imports_with_it() {
    let mut doc = open(
        "<!doctype html><link rel=stylesheet href=main.css><p id=p>x</p>",
        800.0,
    );
    deliver_link(&mut doc, "@import url(a.css); p { color: rgb(0, 0, 255) }");
    doc.deliver_stylesheet(
        None,
        "https://test.example/a.css",
        "p { color: rgb(255, 0, 0) }",
    );
    let link = doc
        .query_selector(doc.root(), "link")
        .expect("selector parses")
        .expect("link exists");
    assert_eq!(resolve_property(&mut doc, "p", "color"), "rgb(0, 0, 255)");
    assert!(doc.dom.set_stylesheet_disabled(link, true));
    assert_eq!(resolve_property(&mut doc, "p", "color"), "rgb(0, 0, 0)");
    assert!(doc.dom.set_stylesheet_disabled(link, false));
    assert_eq!(resolve_property(&mut doc, "p", "color"), "rgb(0, 0, 255)");
}

#[test]
fn an_import_media_condition_follows_the_viewport_both_ways() {
    let mut doc = open(
        "<!doctype html><link rel=stylesheet href=main.css><p id=p>x</p>",
        800.0,
    );
    deliver_link(
        &mut doc,
        "@import url(wide.css) (min-width: 1000px);\
         @import url(narrow.css) (max-width: 999px);",
    );
    doc.deliver_stylesheet(
        None,
        "https://test.example/wide.css",
        "p { color: rgb(255, 0, 0) }",
    );
    doc.deliver_stylesheet(
        None,
        "https://test.example/narrow.css",
        "p { color: rgb(0, 128, 0) }",
    );
    assert_eq!(resolve_property(&mut doc, "p", "color"), "rgb(0, 128, 0)");
    doc.dom.set_viewport(Viewport {
        width: 1200.0,
        height: 600.0,
        hidpi_scale: 1.0,
    });
    assert_eq!(resolve_property(&mut doc, "p", "color"), "rgb(255, 0, 0)");
    doc.dom.set_viewport(Viewport {
        width: 800.0,
        height: 600.0,
        hidpi_scale: 1.0,
    });
    assert_eq!(resolve_property(&mut doc, "p", "color"), "rgb(0, 128, 0)");
}
