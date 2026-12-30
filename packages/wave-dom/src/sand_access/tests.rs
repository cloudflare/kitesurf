// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::{NamespaceId, ShadowRootMode};
use markup5ever::LocalName;
use sand::selectors::PseudoElement as SandPseudo;

fn set_attr(doc: &mut Document, node: NodeId, name: &str, value: &str) {
    doc.set_attr(node, LocalName::from(name), NamespaceId::None, None, value);
}

fn by_id(doc: &Document, id: &str) -> NodeId {
    doc.get_element_by_id(id).expect(id)
}

fn stylo_prop(cv: &style::properties::ComputedValues, property: &str) -> Option<String> {
    use style::properties::{PropertyDeclarationId, PropertyId};
    let Ok(PropertyId::NonCustom(id)) = PropertyId::parse_unchecked_for_testing(property) else {
        return None;
    };
    let longhand = id.unaliased().as_longhand()?;
    Some(cv.computed_value_to_string(PropertyDeclarationId::Longhand(longhand)))
}

fn sand_prop(doc: &Document, node: NodeId, property: &str) -> Option<String> {
    let style = doc.style_id(node)?;
    doc.styles().pool.serialize_property(style, property)
}

fn assert_pseudo_same(doc: &Document, node: NodeId) {
    let stylo = doc.probe_pseudo_style(node, style::selector_parser::PseudoElement::Before);
    let sand = doc.pseudo_id(node, SandPseudo::Before);
    match (stylo, sand) {
        (None, None) => {}
        (Some(cv), Some(probed)) => {
            let styles = doc.styles();
            for property in ["color", "display"] {
                let expected = stylo_prop(&cv, property);
                let actual = styles.pool.serialize_property(probed.style, property);
                assert_eq!(actual, expected, "pseudo {node:?} {property}");
            }
        }
        (stylo, sand) => panic!(
            "pseudo mismatch {node:?}: stylo {} sand {}",
            stylo.is_some(),
            sand.is_some()
        ),
    }
}

fn assert_props_same(doc: &Document, properties: &[&str]) {
    let mut count = 0;
    for (node, _) in doc.iter_nodes() {
        if doc.element(node).is_none() {
            continue;
        }
        // Stylo keeps no style below an element that is not displayed.
        let Some(cv) = doc.computed_style(node) else {
            continue;
        };
        count += 1;
        for &property in properties {
            let expected = stylo_prop(&cv, property);
            let actual = sand_prop(doc, node, property);
            assert_eq!(actual, expected, "node {node:?} {property}");
        }
    }
    assert!(count > 0);
}

fn assert_all_same(doc: &Document) {
    assert_props_same(doc, &["color", "display", "width"]);
    for (node, _) in doc.iter_nodes() {
        if doc.element(node).is_some() {
            assert_pseudo_same(doc, node);
        }
    }
}

#[test]
fn document_keeps_sand_in_step_with_stylo() {
    let html = r#"<!doctype html><html><head>
    <style id=sheet>
      .a { color: rgb(255, 0, 0); display: block; width: 100px; }
      #target { color: rgb(0, 0, 255); }
      [data-k="1"] { color: rgb(0, 128, 0); }
      #parent { color: rgb(10, 20, 30); }
      .a::before { content: "x"; color: rgb(255, 0, 0); display: inline; }
      #h:hover { color: rgb(255, 0, 0); }
      #h { color: rgb(0, 0, 255); }
      #list > li:nth-child(2) { color: rgb(255, 0, 0); width: 20px; display: block; }
      #t { color: rgb(255, 0, 0); display: block; width: 30px; }
      #host { display: block; width: 200px; }
      .w { width: 50px; }
    </style></head><body>
      <div id=target class=a data-k=1></div>
      <div id=parent><span id=child>x</span></div>
      <div id=h>hover</div>
      <ul id=list><li>one</li><li id=second>two</li></ul>
      <div id=t>text</div>
      <div id=host></div>
      <div id=insert></div>
    </body></html>"#;
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    assert_all_same(&doc);

    let host = by_id(&doc, "host");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow");
    doc.set_inner_html(
        shadow,
        "<style>#in{color:rgb(255,0,0);display:block;width:40px}</style>\
            <span id=in>in</span>",
    );
    doc.resolve_styles();
    assert_all_same(&doc);

    let target = by_id(&doc, "target");
    set_attr(&mut doc, target, "class", "b w");
    doc.resolve_styles();
    assert_all_same(&doc);

    set_attr(&mut doc, target, "id", "target2");
    doc.resolve_styles();
    assert_all_same(&doc);

    set_attr(&mut doc, target, "data-k", "2");
    doc.resolve_styles();
    assert_all_same(&doc);

    let h = by_id(&doc, "h");
    doc.set_element_state(h, ElementState::HOVER, true);
    doc.resolve_styles();
    assert_all_same(&doc);

    let sheet = by_id(&doc, "sheet");
    doc.set_inner_html(sheet, "#t{color:rgb(0,128,0);display:block;width:60px}");
    doc.resolve_styles();
    assert_all_same(&doc);

    let insert = by_id(&doc, "insert");
    let child = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
    set_attr(&mut doc, child, "class", "w");
    doc.append_child(insert, child);
    doc.resolve_styles();
    assert_all_same(&doc);

    doc.remove_node(child);
    doc.resolve_styles();
    assert_all_same(&doc);
}

#[test]
fn ua_sheet_origin_keeps_author_rules_on_top() {
    let html = r#"<!doctype html><html><head>
      <style>a { color: rgb(0, 128, 0); }</style></head>
    <body><a id=link href="https://example.com/">x</a></body></html>"#;
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let link = by_id(&doc, "link");
    assert_eq!(
        sand_prop(&doc, link, "color").as_deref(),
        Some("rgb(0, 128, 0)")
    );
    assert_props_same(&doc, &["color", "display", "width"]);
}

#[test]
fn quirks_ua_sheet_follows_the_document_mode() {
    let style = "<style>body { color: rgb(10, 20, 30); font-size: 20px; }</style>";
    let standards = format!(
        "<!doctype html><html><head>{style}</head><body>\
         <table id=table><tr><td id=cell>x</td></tr></table></body></html>"
    );
    let quirks = format!(
        "<html><head>{style}</head><body>\
         <table id=table><tr><td id=cell>x</td></tr></table></body></html>"
    );
    let mut sizes = Vec::new();
    for html in [standards, quirks] {
        let mut doc = Document::from_html(&html);
        doc.resolve_styles();
        assert_props_same(&doc, &["color", "font-size", "display", "width"]);
        let table = by_id(&doc, "table");
        sizes.push(sand_prop(&doc, table, "font-size"));
    }
    assert_ne!(sizes[0], sizes[1]);
}

#[test]
fn added_author_sheet_overrides_style_element() {
    let html = r#"<!doctype html><html><head>
      <style id=first>#x { color: rgb(255, 0, 0); }</style>
    </head><body><div id=x>x</div></body></html>"#;
    let mut doc = Document::from_html(html);
    doc.add_author_stylesheet("#x { color: rgb(0, 0, 255); }");
    doc.resolve_styles();
    assert_props_same(&doc, &["color", "display", "width"]);
}

#[test]
fn shadow_added_sheet_styles_its_tree() {
    let html = r#"<!doctype html><html><head></head>
    <body><div id=host></div></body></html>"#;
    let mut doc = Document::from_html(html);
    let host = by_id(&doc, "host");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow");
    doc.set_inner_html(shadow, "<span id=in>in</span>");
    doc.add_shadow_stylesheet(shadow, "#in { color: rgb(255, 0, 0); display: block; }");
    doc.resolve_styles();
    assert_props_same(&doc, &["color", "display", "width"]);
}

#[test]
fn disabled_sheet_leaves_the_sand_cascade() {
    let html = r#"<!doctype html><html><head>
      <style id=on>#x { color: rgb(255, 0, 0); }</style>
      <style id=off>#x { color: rgb(0, 0, 255); }</style>
    </head><body><div id=x>x</div></body></html>"#;
    let mut doc = Document::from_html(html);
    let off = by_id(&doc, "off");
    assert!(doc.set_stylesheet_disabled(off, true));
    doc.resolve_styles();
    assert_props_same(&doc, &["color", "display", "width"]);
}

#[test]
fn print_media_sheet_stays_out_of_the_screen_cascade() {
    let html = r#"<!doctype html><html><head>
      <style>#x { color: rgb(0, 128, 0); }</style>
      <style media="print">#x { color: rgb(255, 0, 0); }</style>
    </head><body><div id=x>x</div></body></html>"#;
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    assert_props_same(&doc, &["color", "display", "width"]);
}

#[test]
fn linked_sheet_resolves_relative_urls_against_its_address() {
    let html = r#"<!doctype html><html><head>
      <link id=link rel=stylesheet href="x.css">
    </head><body><div id=x>x</div></body></html>"#;
    let mut doc = Document::from_html(html);
    let link = by_id(&doc, "link");
    doc.set_linked_stylesheet_url(link, "https://a.test/css/x.css");
    doc.add_linked_stylesheet(link, "#x { background-image: url(i.png); }", None);
    doc.resolve_styles();
    assert_props_same(&doc, &["background-image"]);
    let bg = sand_prop(&doc, by_id(&doc, "x"), "background-image");
    assert!(
        bg.as_deref()
            .is_some_and(|value| value.contains("https://a.test/css/i.png")),
        "got {bg:?}"
    );
}

#[test]
fn quirks_mode_rewrites_width_in_author_sheets() {
    let style = "<style>#x { width: 100 }</style>";
    let standards =
        format!("<!doctype html><html><head>{style}</head><body><div id=x>x</div></body></html>");
    let quirks = format!("<html><head>{style}</head><body><div id=x>x</div></body></html>");
    let mut widths = Vec::new();
    for html in [standards, quirks] {
        let mut doc = Document::from_html(&html);
        doc.resolve_styles();
        assert_props_same(&doc, &["width"]);
        widths.push(sand_prop(&doc, by_id(&doc, "x"), "width"));
    }
    assert_ne!(widths[0], widths[1]);
}

#[test]
fn edited_link_sheet_reaches_sand() {
    let html = r#"<!doctype html><html><head>
      <link id=link rel=stylesheet href="a.css">
    </head><body><div id=x>x</div></body></html>"#;
    let mut doc = Document::from_html(html);
    let link = by_id(&doc, "link");
    doc.add_linked_stylesheet(link, "#x { color: rgb(255, 0, 0); }", None);
    doc.set_linked_rules(link, vec!["#x { color: rgb(0, 0, 255); }".to_owned()]);
    doc.resolve_styles();
    assert_props_same(&doc, &["color", "display", "width"]);
}

fn elements_under(doc: &Document, root: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if doc.element(node).is_some() {
            out.push(node);
            stack.extend(doc.children(node));
        }
    }
    out
}

fn text_nodes_under(doc: &Document, root: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        for child in doc.children(node) {
            if doc.text(child).is_some() {
                out.push(child);
            } else {
                stack.push(child);
            }
        }
    }
    out
}

#[test]
fn random_child_and_text_changes_match_stylo() {
    let html = r#"<!doctype html><html><head><style>
      .a + p { color: rgb(255, 0, 0); }
      .a ~ p { width: 30px; }
      div:nth-child(2) { color: rgb(0, 128, 0); }
      p:only-child { color: rgb(0, 0, 255); }
      span:empty { display: none; }
      div:has(> p) { width: 50px; }
      #d { unicode-bidi: isolate; }
    </style></head><body>
      <div id=root><div class=a>a</div><p>p</p><span></span><div>abc</div></div>
      <div id=d dir=auto>abc</div>
    </body></html>"#;
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let root = by_id(&doc, "root");
    let d = by_id(&doc, "d");
    let tags = ["div", "p", "span"];
    let texts = ["", "abc", "\u{5d0}\u{5d1}\u{5d2}"];
    let mut state = 0x2545_f491u32;
    let mut next = |below: usize| -> usize {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state as usize % below
    };
    for step in 0..40 {
        match next(4) {
            0 => {
                let parents = elements_under(&doc, root);
                let parent = parents[next(parents.len())];
                let tag = tags[next(tags.len())];
                let node = doc.create_element(LocalName::from(tag), NamespaceId::Html, None);
                if next(2) == 0 {
                    set_attr(&mut doc, node, "class", "a");
                }
                let children = doc.children(parent);
                let at = next(children.len() + 1);
                if let Some(&before) = children.get(at) {
                    doc.insert_before(before, node);
                } else {
                    doc.append_child(parent, node);
                }
            }
            1 => {
                let elements = elements_under(&doc, root);
                if elements.len() > 1 {
                    let pick = 1 + next(elements.len() - 1);
                    doc.remove_node(elements[pick]);
                }
            }
            2 => {
                let elements = elements_under(&doc, root);
                if elements.len() > 1 {
                    let pick = 1 + next(elements.len() - 1);
                    let node = elements[pick];
                    let parents = elements_under(&doc, root);
                    let parent = parents[next(parents.len())];
                    let children = doc.children(parent);
                    let at = next(children.len() + 1);
                    if let Some(&before) = children.get(at) {
                        doc.insert_before(before, node);
                    } else {
                        doc.append_child(parent, node);
                    }
                }
            }
            _ => {
                let value = texts[next(texts.len())];
                let texts = text_nodes_under(&doc, root);
                if texts.is_empty() {
                    let parents = elements_under(&doc, root);
                    let parent = parents[next(parents.len())];
                    let text = doc.create_text(value);
                    doc.append_child(parent, text);
                } else {
                    let text = texts[next(texts.len())];
                    doc.set_text(text, value);
                }
            }
        }
        if step % 3 == 0 {
            let value = texts[next(texts.len())];
            let child = doc
                .children(d)
                .into_iter()
                .find(|&child| doc.text(child).is_some())
                .expect("the dir element keeps its text");
            doc.set_text(child, value);
        }
        doc.resolve_styles();
        assert_props_same(&doc, &["color", "display", "width", "direction"]);
    }
}
