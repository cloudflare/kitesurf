// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::{ElementState, NamespaceId, ShadowRootMode};
use markup5ever::LocalName;
use sand::dom::ElementState as SandState;

fn set_class(doc: &mut Document, node: WaveNodeId, name: &str) {
    doc.set_attr(
        node,
        LocalName::from("class"),
        NamespaceId::None,
        None,
        name,
    );
}

fn by_id(doc: &Document, id: &str) -> WaveNodeId {
    doc.get_element_by_id(id).expect(id)
}

fn stylo_prop(doc: &Document, node: WaveNodeId, property: &str) -> Option<String> {
    use style::properties::{PropertyDeclarationId, PropertyId};
    let cv = doc.computed_style(node)?;
    let Ok(PropertyId::NonCustom(id)) = PropertyId::parse_unchecked_for_testing(property) else {
        return None;
    };
    let longhand = id.unaliased().as_longhand()?;
    Some(cv.computed_value_to_string(PropertyDeclarationId::Longhand(longhand)))
}

fn sand_prop(sand: &SandStyles, node: WaveNodeId, property: &str) -> Option<String> {
    sand.styles
        .pool
        .serialize_property(sand.style_of(node), property)
}

fn assert_same(doc_s: &Document, doc_n: &Document, sand: &SandStyles, id: &str, props: &[&str]) {
    let a = by_id(doc_s, id);
    let b = by_id(doc_n, id);
    for &prop in props {
        assert_eq!(
            stylo_prop(doc_s, a, prop),
            sand_prop(sand, b, prop),
            "#{id} {prop}"
        );
    }
}

fn both(html: &str) -> (Document, Document, SandStyles) {
    let mut doc_s = Document::from_html(html);
    let doc_n = Document::from_html(html);
    doc_s.resolve_styles();
    let mut sand = SandStyles::new(&doc_n);
    sand.resolve(&doc_n, 0.0);
    (doc_s, doc_n, sand)
}

#[test]
fn class_id_attr_and_hover_match() {
    let html = "<style>#t{color:blue}.a{color:red}.b{color:green}\
        #x{color:red}#y{color:blue}[data-k=\"1\"]{color:red}[data-k=\"2\"]{color:blue}\
        #h:hover{color:red} #h{color:blue}</style>\
        <div id=t class=a></div><div id=x></div><div id=k data-k=1></div><div id=h></div>";
    let (mut doc_s, mut doc_n, mut sand) = both(html);
    let (t_s, t_n) = (by_id(&doc_s, "t"), by_id(&doc_n, "t"));
    set_class(&mut doc_s, t_s, "b");
    set_class(&mut doc_n, t_n, "b");
    sand.note_class_change(&doc_n, t_n, Some("a"), Some("b"));
    doc_s.resolve_styles();
    sand.resolve(&doc_n, 0.0);
    assert_same(&doc_s, &doc_n, &sand, "t", &["color"]);
    let (x_s, x_n) = (by_id(&doc_s, "x"), by_id(&doc_n, "x"));
    doc_s.set_attr(x_s, LocalName::from("id"), NamespaceId::None, None, "y");
    doc_n.set_attr(x_n, LocalName::from("id"), NamespaceId::None, None, "y");
    sand.note_id_change(&doc_n, x_n, Some("x"), Some("y"));
    doc_s.resolve_styles();
    sand.resolve(&doc_n, 0.0);
    assert_same(&doc_s, &doc_n, &sand, "y", &["color"]);
    let (k_s, k_n) = (by_id(&doc_s, "k"), by_id(&doc_n, "k"));
    doc_s.set_attr(k_s, LocalName::from("data-k"), NamespaceId::None, None, "2");
    doc_n.set_attr(k_n, LocalName::from("data-k"), NamespaceId::None, None, "2");
    sand.note_attr_change(&doc_n, k_n, "data-k");
    doc_s.resolve_styles();
    sand.resolve(&doc_n, 0.0);
    assert_same(&doc_s, &doc_n, &sand, "k", &["color"]);
    let (h_s, h_n) = (by_id(&doc_s, "h"), by_id(&doc_n, "h"));
    doc_s.set_element_state(h_s, ElementState::HOVER, true);
    doc_n.set_element_state(h_n, ElementState::HOVER, true);
    sand.note_state_change(&doc_n, h_n, SandState::HOVER);
    doc_s.resolve_styles();
    sand.resolve(&doc_n, 0.0);
    assert_same(&doc_s, &doc_n, &sand, "h", &["color"]);
}

#[test]
fn empty_text_rule_matches() {
    let html = "<style>#t:empty{color:red} #t{color:blue}</style><div id=t></div>";
    let (mut doc_s, mut doc_n, mut sand) = both(html);
    let (t_s, t_n) = (by_id(&doc_s, "t"), by_id(&doc_n, "t"));
    doc_s.set_inner_html(t_s, "x");
    doc_n.set_inner_html(t_n, "x");
    sand.note_text_change(&doc_n, t_n);
    doc_s.resolve_styles();
    sand.resolve(&doc_n, 0.0);
    assert_same(&doc_s, &doc_n, &sand, "t", &["color"]);
}

#[test]
fn insert_remove_and_move_match() {
    let html = "<style>.p > span{color:blue} .p > span:first-child{color:red}\
        .a > span{color:red} .b > span{color:blue}</style>\
        <div id=p><span id=one></span></div><div id=pa><span id=m></span></div><div id=pb></div>";
    let (mut doc_s, mut doc_n, mut sand) = both(html);
    let (p_s, p_n) = (by_id(&doc_s, "p"), by_id(&doc_n, "p"));
    let child_s = doc_s.create_element(LocalName::from("span"), NamespaceId::Html, None);
    let child_n = doc_n.create_element(LocalName::from("span"), NamespaceId::Html, None);
    doc_s.set_attr(
        child_s,
        LocalName::from("id"),
        NamespaceId::None,
        None,
        "two",
    );
    doc_n.set_attr(
        child_n,
        LocalName::from("id"),
        NamespaceId::None,
        None,
        "two",
    );
    doc_s.append_child(p_s, child_s);
    doc_n.append_child(p_n, child_n);
    sand.note_child_inserted(&doc_n, p_n, child_n);
    doc_s.resolve_styles();
    sand.resolve(&doc_n, 0.0);
    assert_same(&doc_s, &doc_n, &sand, "two", &["color"]);
    let (one_s, one_n) = (by_id(&doc_s, "one"), by_id(&doc_n, "one"));
    doc_s.remove_node(one_s);
    doc_n.remove_node(one_n);
    sand.note_child_removed(&doc_n, p_n, one_n);
    doc_s.resolve_styles();
    sand.resolve(&doc_n, 0.0);
    assert_same(&doc_s, &doc_n, &sand, "two", &["color"]);
    assert_eq!(sand.style_of(one_n), StyleId::INITIAL);
    let (pa_s, pa_n) = (by_id(&doc_s, "pa"), by_id(&doc_n, "pa"));
    let (pb_s, pb_n) = (by_id(&doc_s, "pb"), by_id(&doc_n, "pb"));
    let (m_s, m_n) = (by_id(&doc_s, "m"), by_id(&doc_n, "m"));
    set_class(&mut doc_s, pa_s, "a");
    set_class(&mut doc_n, pa_n, "a");
    set_class(&mut doc_s, pb_s, "b");
    set_class(&mut doc_n, pb_n, "b");
    sand.note_class_change(&doc_n, pa_n, None, Some("a"));
    sand.note_class_change(&doc_n, pb_n, None, Some("b"));
    doc_s.append_child(pb_s, m_s);
    doc_n.append_child(pb_n, m_n);
    sand.note_move(&doc_n, pa_n, pb_n, m_n);
    doc_s.resolve_styles();
    sand.resolve(&doc_n, 0.0);
    assert_same(&doc_s, &doc_n, &sand, "m", &["color"]);
}

#[test]
fn inserted_style_element_matches() {
    let html = "<!doctype html><html><body><div id=t>x</div></body></html>";
    let (mut doc_s, mut doc_n, mut sand) = both(html);
    let style_s = doc_s.create_element(LocalName::from("style"), NamespaceId::Html, None);
    let style_n = doc_n.create_element(LocalName::from("style"), NamespaceId::Html, None);
    doc_s.set_inner_html(style_s, "div{color:red}");
    doc_n.set_inner_html(style_n, "div{color:red}");
    let root_s = doc_s.document_element().expect("root");
    let root_n = doc_n.document_element().expect("root");
    doc_s.append_child(root_s, style_s);
    doc_n.append_child(root_n, style_n);
    sand.note_style_element(&doc_n, style_n);
    doc_s.resolve_styles();
    sand.resolve(&doc_n, 0.0);
    assert_same(&doc_s, &doc_n, &sand, "t", &["color"]);
}

#[test]
fn media_change_matches() {
    let html =
        "<style>@media (max-width:500px){#t{color:red}} #t{color:blue}</style><div id=t></div>";
    let (mut doc_s, mut doc_n, mut sand) = both(html);
    let narrow = Viewport {
        width: 400.0,
        height: 600.0,
        hidpi_scale: 1.0,
    };
    doc_s.set_viewport(narrow);
    doc_n.set_viewport(narrow);
    doc_s.resolve_styles();
    sand.resolve(&doc_n, 0.0);
    assert_same(&doc_s, &doc_n, &sand, "t", &["color"]);
}

#[test]
fn shadow_slots_and_pseudo_match() {
    let html =
        "<!doctype html><html><body><div id=host><span id=s slot=s>x</span></div></body></html>";
    let mut doc_s = Document::from_html(html);
    let mut doc_n = Document::from_html(html);
    let mut shadows = Vec::new();
    for doc in [&mut doc_s, &mut doc_n] {
        let host = by_id(doc, "host");
        let shadow = doc
            .attach_shadow(host, ShadowRootMode::Open)
            .expect("shadow");
        doc.set_inner_html(
            shadow,
            "<style>::slotted(span){color:red} slot{display:block}</style><slot id=sl name=s></slot>",
        );
        doc.flush_slot_assignments();
        shadows.push(shadow);
    }
    doc_s.resolve_styles();
    let mut sand = SandStyles::new(&doc_n);
    sand.resolve(&doc_n, 0.0);
    assert_same(&doc_s, &doc_n, &sand, "s", &["color"]);
    let sl_s = doc_s
        .query_selector(shadows[0], "#sl")
        .expect("selector")
        .expect("slot");
    let sl_n = doc_n
        .query_selector(shadows[1], "#sl")
        .expect("selector")
        .expect("slot");
    assert_eq!(
        stylo_prop(&doc_s, sl_s, "display"),
        sand_prop(&sand, sl_n, "display")
    );
}

#[test]
fn container_query_matches() {
    let html = "<style>#box{container-type:inline-size;width:100px} #child{color:blue}\
        @container (min-width:50px){#child{color:red}}</style>\
        <div id=box><span id=child>x</span></div>";
    let (mut doc_s, mut doc_n, mut sand) = both(html);
    let (box_s, box_n) = (by_id(&doc_s, "box"), by_id(&doc_n, "box"));
    let changed_s = doc_s.set_container_sizes(&[(box_s, 100.0, 100.0)]);
    let changed_n = doc_n.set_container_sizes(&[(box_n, 100.0, 100.0)]);
    doc_s.restyle_for_container_sizes(&changed_s);
    sand.note_container_sizes_changed(&changed_n);
    doc_s.resolve_styles();
    sand.resolve(&doc_n, 0.0);
    assert_same(&doc_s, &doc_n, &sand, "child", &["color"]);
}

#[test]
fn inherited_color_and_child_override_match() {
    let html = "<style>.a{color:red}.g{color:green}.b{color:blue}</style>\
        <div id=p class=a><span id=c class=b>x</span><span id=d>y</span></div>";
    let (mut doc_s, mut doc_n, mut sand) = both(html);
    let (p_s, p_n) = (by_id(&doc_s, "p"), by_id(&doc_n, "p"));
    set_class(&mut doc_s, p_s, "g");
    set_class(&mut doc_n, p_n, "g");
    sand.note_class_change(&doc_n, p_n, Some("a"), Some("g"));
    doc_s.resolve_styles();
    sand.resolve(&doc_n, 0.0);
    assert_same(&doc_s, &doc_n, &sand, "p", &["color"]);
    assert_same(&doc_s, &doc_n, &sand, "c", &["color"]);
    assert_same(&doc_s, &doc_n, &sand, "d", &["color"]);
    let report = sand.take_restyled();
    let c = by_id(&doc_n, "c");
    assert!(!report.iter().any(|r| r.node == SandNodeId(c.index())));
}

#[test]
fn class_change_styles_only_reached_elements() {
    let mut html = String::from("<style>.hit{color:red}.miss{color:blue}</style><div id=page>");
    for index in 0..1000 {
        if index == 500 {
            html.push_str("<div id=t class=miss></div>");
        } else {
            html.push_str("<div class=miss></div>");
        }
    }
    html.push_str("</div>");
    let mut doc = Document::from_html(&html);
    let mut sand = SandStyles::new(&doc);
    sand.resolve(&doc, 0.0);
    let target = by_id(&doc, "t");
    set_class(&mut doc, target, "hit");
    sand.note_class_change(&doc, target, Some("miss"), Some("hit"));
    sand.resolve(&doc, 0.0);
    let report = sand.take_restyled();
    assert_eq!(report.len(), 1, "restyled {:?}", report);
    assert_eq!(report[0].node, SandNodeId(target.index()));
    assert!(sand.pending_marks().is_empty());
    assert_eq!(
        sand_prop(&sand, target, "color"),
        Some("rgb(255, 0, 0)".to_owned())
    );
}

#[test]
fn changed_style_restyles_only_matches() {
    let old = "#a{color:blue} #b{color:blue}";
    let new = "#a{color:red} #b{color:blue}";
    let html = format!("<style id=s>{old}</style><div id=a></div><div id=b></div><div id=c></div>");
    let (mut doc_s, mut doc_n, mut sand) = both(&html);
    let (s_s, s_n) = (by_id(&doc_s, "s"), by_id(&doc_n, "s"));
    doc_s.set_inner_html(s_s, new);
    doc_n.set_inner_html(s_n, new);
    sand.note_style_changed(&doc_n, s_n);
    doc_s.resolve_styles();
    sand.resolve(&doc_n, 0.0);
    let report = sand.take_restyled();
    let a_n = by_id(&doc_n, "a");
    assert!(report.iter().any(|r| r.node == SandNodeId(a_n.index())));
    for id in ["b", "c"] {
        let node = by_id(&doc_n, id);
        assert!(!report.iter().any(|r| r.node == SandNodeId(node.index())), "{id}");
    }
    assert_same(&doc_s, &doc_n, &sand, "a", &["color"]);
    assert_same(&doc_s, &doc_n, &sand, "b", &["color"]);
}

#[test]
fn inserted_style_restyles_only_matches() {
    let html = "<style>.a{color:blue}</style><div id=a class=a></div><div id=b></div>";
    let (mut doc_s, mut doc_n, mut sand) = both(html);
    let style_s = doc_s.create_element(LocalName::from("style"), NamespaceId::Html, None);
    let style_n = doc_n.create_element(LocalName::from("style"), NamespaceId::Html, None);
    doc_s.set_inner_html(style_s, ".a{color:red}");
    doc_n.set_inner_html(style_n, ".a{color:red}");
    let root_s = doc_s.document_element().expect("root");
    let root_n = doc_n.document_element().expect("root");
    doc_s.append_child(root_s, style_s);
    doc_n.append_child(root_n, style_n);
    sand.note_style_element(&doc_n, style_n);
    doc_s.resolve_styles();
    sand.resolve(&doc_n, 0.0);
    let report = sand.take_restyled();
    let a_n = by_id(&doc_n, "a");
    assert!(report.iter().any(|r| r.node == SandNodeId(a_n.index())));
    let b_n = by_id(&doc_n, "b");
    assert!(!report.iter().any(|r| r.node == SandNodeId(b_n.index())));
    assert_same(&doc_s, &doc_n, &sand, "a", &["color"]);
    assert_same(&doc_s, &doc_n, &sand, "b", &["color"]);
}

#[test]
fn transitions_update_on_restyle() {
    let html = "<style>#t{color:blue;transition-property:color;transition-duration:1s;\
        transition-timing-function:linear} #t.hot{color:red}</style><div id=t></div>";
    let (mut doc_s, mut doc_n, mut sand) = both(html);
    let (t_s, t_n) = (by_id(&doc_s, "t"), by_id(&doc_n, "t"));
    set_class(&mut doc_s, t_s, "hot");
    set_class(&mut doc_n, t_n, "hot");
    sand.note_class_change(&doc_n, t_n, None, Some("hot"));
    doc_s.resolve_styles();
    sand.resolve(&doc_n, 0.0);
    assert_eq!(
        sand_prop(&sand, t_n, "color"),
        Some("rgb(255, 0, 0)".to_owned())
    );
    let key = SandNodeId(t_n.index());
    let samples = sand.animations.sample(500.0, |_, _| None);
    assert!(
        samples.iter().any(|s| {
            s.key.0 == key
                && s.transitions
                    .iter()
                    .any(|(prop, _)| *prop == PropertyId::Color)
        }),
        "{samples:?}"
    );
}

#[test]
fn container_restyle_only_marks_changed_containers() {
    let html = "<style>#a,#b{container-type:inline-size;width:100px}\
        @container (min-width:50px){.hit{color:red}}</style>\
        <div id=a><span id=x class=hit></span></div>\
        <div id=b><span id=y class=hit></span></div>";
    let (mut doc_s, mut doc_n, mut sand) = both(html);
    let (a_s, a_n) = (by_id(&doc_s, "a"), by_id(&doc_n, "a"));
    let (b_s, b_n) = (by_id(&doc_s, "b"), by_id(&doc_n, "b"));
    let initial_s = doc_s.set_container_sizes(&[(a_s, 0.0, 0.0), (b_s, 0.0, 0.0)]);
    let initial_n = doc_n.set_container_sizes(&[(a_n, 0.0, 0.0), (b_n, 0.0, 0.0)]);
    doc_s.restyle_for_container_sizes(&initial_s);
    sand.note_container_sizes_changed(&initial_n);
    doc_s.resolve_styles();
    sand.resolve(&doc_n, 0.0);
    sand.take_restyled();
    let changed_s = doc_s.set_container_sizes(&[(a_s, 100.0, 0.0), (b_s, 0.0, 0.0)]);
    let changed_n = doc_n.set_container_sizes(&[(a_n, 100.0, 0.0), (b_n, 0.0, 0.0)]);
    assert_eq!(changed_n, vec![a_n]);
    doc_s.restyle_for_container_sizes(&changed_s);
    sand.note_container_sizes_changed(&changed_n);
    assert_eq!(
        sand.pending_marks(),
        &[(SandNodeId(a_n.index()), Reach::Subtree)]
    );
    doc_s.resolve_styles();
    sand.resolve(&doc_n, 0.0);
    assert_same(&doc_s, &doc_n, &sand, "x", &["color"]);
    assert_same(&doc_s, &doc_n, &sand, "y", &["color"]);
}

#[test]
fn lazy_pseudo_style_resolves_on_demand() {
    let html = "<style>.a::before{content:\"x\";color:red}</style><div id=t class=a></div>";
    let (mut doc_s, mut doc_n, mut sand) = both(html);
    let t_s = by_id(&doc_s, "t");
    let t_n = by_id(&doc_n, "t");
    let pseudo = sand::selectors::PseudoElement::Before;
    let stylo = doc_s
        .probe_pseudo_style(t_s, style::selector_parser::PseudoElement::Before)
        .expect("stylo pseudo");
    let sand_style = sand
        .pseudo_style_of(&doc_n, t_n, pseudo)
        .expect("sand pseudo");
    let stylo_color = {
        use style::properties::{PropertyDeclarationId, PropertyId};
        let id = match PropertyId::parse_unchecked_for_testing("color").ok() {
            Some(PropertyId::NonCustom(id)) => id.unaliased().as_longhand(),
            _ => None,
        }
        .expect("color");
        stylo.computed_value_to_string(PropertyDeclarationId::Longhand(id))
    };
    assert_eq!(
        sand.styles.pool.serialize_property(sand_style, "color"),
        Some(stylo_color)
    );
}
