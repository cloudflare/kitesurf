// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::declaring_tree;
use sand::cascade::rule_index::RuleIndex;
use sand::cascade::{build_rule_index_with_owners, resolve_env, AuthorSheet};
use sand::dom::{DefaultFontMetrics, DefaultMediaEnv};
use sand::limits::StyleLimits;
use sand::properties::{property_meta, PropertyId};
use sand::selectors::PseudoElement;
use style::properties::PropertyId as StyloPropertyId;
use style::selector_parser::PseudoElement as StyloPseudo;
use wave_dom::sand_dom::{collect_author_sheets, OwnedAuthorSheet, SandDom};
use wave_dom::ua_css::HTML_UA_CSS;
use wave_dom::{Document, NodeId};

fn by_id(doc: &Document, id: &str) -> NodeId {
    let name = markup5ever::LocalName::from("id");
    doc.iter_nodes()
        .map(|(node, _)| node)
        .find(|&node| doc.attr(node, &name) == Some(id))
        .expect("element with the id")
}

fn both(html: &str) -> (Document, RuleIndex) {
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let dom = SandDom::new(&doc);
    let owned = collect_author_sheets(&doc);
    let sheets: Vec<_> = owned.iter().map(OwnedAuthorSheet::as_sheet).collect();
    let limits = StyleLimits::default();
    let index = build_rule_index_with_owners(HTML_UA_CSS, &sheets, &dom, &limits);
    (doc, index)
}

fn check(
    doc: &Document,
    index: &RuleIndex,
    node: NodeId,
    pseudo: Option<PseudoElement>,
    stylo_pseudo: Option<StyloPseudo>,
    property: PropertyId,
) -> NodeId {
    let name = property_meta(property).name();
    let env = resolve_env(&DefaultMediaEnv::default(), &DefaultFontMetrics);
    let limits = StyleLimits::default();
    let actual = declaring_tree(doc, index, node, pseudo, property, env, &limits);
    let Ok(StyloPropertyId::NonCustom(id)) = StyloPropertyId::parse_unchecked_for_testing(name)
    else {
        panic!("{name} is a property of its own");
    };
    let longhand = id.unaliased().as_longhand().expect("longhand");
    let expected = doc.declaring_tree(node, stylo_pseudo, longhand);
    assert_eq!(actual, expected, "{name} node={node:?}");
    actual
}

fn list(doc: &Document, index: &RuleIndex, node: NodeId) -> NodeId {
    check(doc, index, node, None, None, PropertyId::ListStyleType)
}

#[test]
fn document_shadow_host_and_pseudo_rules_match_stylo() {
    let html = "<!doctype html><style>#doc{list-style-type:upper-roman}\
        #doc::before{content:'a'}</style>\
        <div id=host><template shadowrootmode=open>\
        <style>:host{list-style-type:lower-roman}span{list-style-type:square}\
        span::before{content:'b'}</style><span id=inner></span></template></div>\
        <p id=doc></p>";
    let (doc, index) = both(html);
    let host = doc.get_element_by_id("host").unwrap();
    let inner = by_id(&doc, "inner");
    let doc_node = doc.get_element_by_id("doc").unwrap();
    let shadow = doc.element(host).and_then(|el| el.shadow_root()).unwrap();
    assert_eq!(list(&doc, &index, doc_node), doc.root());
    assert_eq!(list(&doc, &index, inner), shadow);
    assert_eq!(list(&doc, &index, host), shadow);
    let pseudo = Some(PseudoElement::Before);
    let spseudo = Some(StyloPseudo::Before);
    let content = |node| check(&doc, &index, node, pseudo, spseudo, PropertyId::Content);
    assert_eq!(content(doc_node), doc.root());
    assert_eq!(content(inner), shadow);
}

#[test]
fn slotted_part_inline_inherited_importance_and_layers_match_stylo() {
    let html = "<!doctype html><style>#host::part(label){list-style-type:upper-roman}\
        .parent{list-style-type:lower-roman}</style>\
        <div id=host><p id=slotted></p>\
        <template shadowrootmode=open><style>::slotted(p){list-style-type:square}\
        u{list-style-type:disc}</style><slot></slot><u id=part part=label></u></template></div>\
        <div class=parent><p id=inherited></p></div>\
        <p id=inline style='list-style-type:upper-roman'></p>";
    let (doc, index) = both(html);
    let host = doc.get_element_by_id("host").unwrap();
    let shadow = doc.element(host).and_then(|el| el.shadow_root()).unwrap();
    let cases = [
        ("slotted", shadow),
        ("part", doc.root()),
        ("inherited", doc.root()),
        ("inline", doc.root()),
    ];
    for (id, expected) in cases {
        let node = by_id(&doc, id);
        assert_eq!(list(&doc, &index, node), expected, "{id}");
    }
    let html = "<!doctype html><style>@layer a, b;\
        @layer a { #x { list-style-type: lower-roman } }\
        @layer b { #x { list-style-type: inherit } }\
        #imp { list-style-type: upper-roman }</style>\
        <div id=host><template shadowrootmode=open><style>:host{list-style-type:square}\
        ::slotted(#imp){list-style-type:disc !important}</style><slot></slot></template>\
        <p id=x></p><p id=imp></p></div>";
    let (doc, index) = both(html);
    let host = doc.get_element_by_id("host").unwrap();
    let shadow = doc.element(host).and_then(|el| el.shadow_root()).unwrap();
    for id in ["x", "imp"] {
        let node = by_id(&doc, id);
        assert_eq!(list(&doc, &index, node), shadow, "{id}");
    }
}

#[test]
fn user_agent_and_counter_style_trees_match_stylo() {
    let html = "<!doctype html><div id=host><ul id=x></ul>\
        <template shadowrootmode=open><style>slot{list-style-type:upper-roman}</style>\
        <slot></slot></template></div>";
    let (doc, index) = both(html);
    let x = doc.get_element_by_id("x").unwrap();
    assert_eq!(list(&doc, &index, x), doc.root());
    let html = "<!doctype html><style>\
        @counter-style x { system: cyclic; symbols: D; }\
        .doc { list-style-type: x; }</style>\
        <div id=host><template shadowrootmode=open><style>\
        @counter-style x { system: cyclic; symbols: S; }\
        .inner { list-style-type: x; }</style>\
        <p id=inner class=inner></p></template>\
        <p id=doc class=doc></p></div>";
    let (doc, index) = both(html);
    let host = doc.get_element_by_id("host").unwrap();
    let shadow = doc.element(host).and_then(|el| el.shadow_root()).unwrap();
    let inner = by_id(&doc, "inner");
    let doc_node = doc.get_element_by_id("doc").unwrap();
    assert_eq!(list(&doc, &index, inner), shadow);
    assert_eq!(list(&doc, &index, doc_node), doc.root());
}

#[test]
fn container_rules_apply_only_in_a_matching_container() {
    let html = "<!doctype html><div id=host><template shadowrootmode=open><style>\
        @container (min-width: 999999px) { #inner { list-style-type: upper-roman } }\
        #applied { list-style-type: disc }</style>\
        <p id=inner></p><p id=applied></p></template></div>";
    let (doc, index) = both(html);
    let host = doc.get_element_by_id("host").unwrap();
    let shadow = doc.element(host).and_then(|el| el.shadow_root()).unwrap();
    assert_eq!(list(&doc, &index, by_id(&doc, "inner")), doc.root());
    assert_eq!(list(&doc, &index, by_id(&doc, "applied")), shadow);
}

#[test]
fn scope_rules_apply_only_inside_their_scope() {
    let html = "<!doctype html><div id=host><template shadowrootmode=open><style>\
        @scope (#missing) { #inner { list-style-type: upper-roman } }\
        #applied { list-style-type: disc }</style>\
        <p id=inner></p><p id=applied></p></template></div>";
    let (doc, index) = both(html);
    let host = doc.get_element_by_id("host").unwrap();
    let shadow = doc.element(host).and_then(|el| el.shadow_root()).unwrap();
    assert_eq!(list(&doc, &index, by_id(&doc, "inner")), doc.root());
    assert_eq!(list(&doc, &index, by_id(&doc, "applied")), shadow);
}

#[test]
fn revert_goes_to_the_next_weaker_rule() {
    for keyword in ["revert", "revert-layer"] {
        let html = format!(
            "<!doctype html><style>#x{{list-style-type:upper-roman}}</style>\
             <div id=host><template shadowrootmode=open><style>\
             ::slotted(#x){{list-style-type:{keyword} !important}}</style>\
             <slot></slot></template><p id=x></p></div>"
        );
        let (doc, index) = both(&html);
        let x = doc.get_element_by_id("x").unwrap();
        assert_eq!(list(&doc, &index, x), doc.root(), "{keyword}");
    }
}

#[test]
fn quirks_inline_style_tree_matches_stylo() {
    let html = "<style>#x{width:1px}</style>\
        <div id=host><template shadowrootmode=open><style></style>\
        <p id=inner style='width:10'></p></template></div>";
    let (doc, index) = both(html);
    let host = doc.get_element_by_id("host").unwrap();
    let shadow = doc.element(host).and_then(|el| el.shadow_root()).unwrap();
    let inner = by_id(&doc, "inner");
    assert_eq!(
        check(&doc, &index, inner, None, None, PropertyId::Width),
        shadow
    );
}
