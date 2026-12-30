// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::DomHandle;
use sand::properties::PropertyId;
use wave_dom::sand_dom::styled_by_both;

const HTML: &str = "<!DOCTYPE html><style>#t{color:red;margin-left:4px;width:10px;opacity:0.5;\
--gap:4px} #t::before{content:\"x\";color:blue}</style>\
<div id=t style=\"position:relative;transform:translateX(1px);display:block\">hi</div>\
<div id=plain>plain</div>";

fn setup() -> (DomHandle, NodeId) {
    let dom = DomHandle::new(HTML, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    let (sand_doc, _styles) = styled_by_both(HTML);
    let external = dom.query_selector("#t").unwrap() as u32;
    let node = dom.resolve_node_id(external).unwrap();
    let sand_node = sand_doc
        .query_selector(sand_doc.root(), "#t")
        .unwrap()
        .unwrap();
    assert_eq!(sand_node.index(), node.index());
    (dom, node)
}

fn entry<'a>(props: &'a serde_json::Value, name: &str) -> Option<&'a serde_json::Value> {
    props
        .as_array()?
        .iter()
        .find(|prop| prop.get("name").and_then(|n| n.as_str()) == Some(name))
}

#[test]
fn computed_style_value_matches_styled_by_both() {
    let (dom, node) = setup();
    let external = dom.query_selector("#t").unwrap() as u32;
    let doc = dom.doc.borrow();
    let styles = doc.dom.styles();
    let cases = [
        "color",
        "display",
        "position",
        "margin-left",
        "width",
        "opacity",
        "transform",
        "--gap",
        "--missing",
    ];
    for name in cases {
        let stylo = dom.computed_style_value(external, name);
        let sand = computed_style_value(&doc, node, &styles, name, None);
        assert_eq!(sand, stylo, "{name}");
    }
    assert_eq!(
        computed_style_value(&doc, node, &styles, "COLOR", None),
        None
    );
    assert_eq!(
        computed_style_value(&doc, node, &styles, "bogus", None),
        None
    );
}

#[test]
fn computed_props_match_styled_by_both() {
    let (dom, node) = setup();
    let external = dom.query_selector("#t").unwrap() as u32;
    let doc = dom.doc.borrow();
    let styles = doc.dom.styles();
    let stylo = serde_json::to_value(dom.computed_props(external).unwrap()).unwrap();
    let sand = serde_json::to_value(computed_props(&doc, node, &styles, None)).unwrap();
    let names = [
        "color",
        "display",
        "position",
        "margin-left",
        "width",
        "opacity",
        "transform",
    ];
    for name in names {
        let (stylo_prop, sand_prop) = (entry(&stylo, name), entry(&sand, name));
        assert!(stylo_prop.is_some(), "stylo {name}");
        assert!(sand_prop.is_some(), "sand {name}");
        assert_eq!(
            sand_prop.unwrap().get("value"),
            stylo_prop.unwrap().get("value"),
            "{name}"
        );
    }
}

#[test]
fn computed_pseudo_props_match_styled_by_both() {
    let (dom, node) = setup();
    let external = dom.query_selector("#t").unwrap() as u32;
    let doc = dom.doc.borrow();
    let stylo =
        serde_json::to_value(dom.computed_pseudo_props(external, "before").unwrap()).unwrap();
    let sand = serde_json::to_value(computed_pseudo_props(&doc.dom, node, "before")).unwrap();
    for name in ["color", "content"] {
        let (stylo_prop, sand_prop) = (entry(&stylo, name), entry(&sand, name));
        assert!(stylo_prop.is_some(), "stylo {name}");
        assert!(sand_prop.is_some(), "sand {name}");
        assert_eq!(
            sand_prop.unwrap().get("value"),
            stylo_prop.unwrap().get("value"),
            "{name}"
        );
    }
    assert!(computed_pseudo_props(&doc.dom, node, "bogus").is_empty());
    assert_eq!(pseudo_element("::Before"), Some(PseudoElement::Before));
}

#[test]
fn for_each_longhand_skips_custom() {
    let mut count = 0usize;
    let mut has_color = false;
    for_each_longhand(|id| {
        count += 1;
        assert_ne!(id, PropertyId::Custom);
        has_color |= property_meta(id).name() == "color";
    });
    assert!(count > 100, "{count}");
    assert!(has_color);
}
