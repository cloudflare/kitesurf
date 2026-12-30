// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::{ElementState, NamespaceId, ShadowRootMode};
use markup5ever::LocalName;
use sand::dom::ElementState as SandState;
use sand::properties::PropertyId;

fn set_class(doc: &mut Document, node: WaveNodeId, name: &str) {
    doc.set_attr(
        node,
        LocalName::from("class"),
        NamespaceId::None,
        None,
        name,
    );
}

fn set_attr(doc: &mut Document, node: WaveNodeId, name: &str, value: &str) {
    doc.set_attr(node, LocalName::from(name), NamespaceId::None, None, value);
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
        doc.settle_style_elements();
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

fn assert_props(sand: &SandStyles, doc: &Document, node: WaveNodeId, wants: &[(&str, &str)]) {
    let mut fresh = SandStyles::new(doc);
    fresh.resolve(doc, 0.0);
    for &(prop, want) in wants {
        let got = sand_prop(sand, node, prop);
        assert_eq!(got, sand_prop(&fresh, node, prop), "{prop}");
        assert_eq!(got.as_deref(), Some(want), "{prop}");
    }
}

#[test]
fn host_state_and_empty_restyle_shadow_content() {
    let mut doc = Document::from_html("<!doctype html><div id=wrap><div id=host></div></div>");
    let (wrap, host) = (by_id(&doc, "wrap"), by_id(&doc, "host"));
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow");
    doc.set_inner_html(
        shadow,
        "<style>:host{color:rgb(0,0,255)}:host(:hover){color:rgb(255,0,0)}\
         :host(:hover) .inner{margin-left:40px}:host(:empty) .inner{width:40px}\
         :host-context(:hover) .inner{height:40px}\
         :host-context(.theme) .inner{background-color:rgb(255,0,0)}\
         ::slotted(.a:hover){background-color:rgb(255,0,0)}\
         .inner{margin-left:10px;width:10px;height:10px}</style>\
         <span class=inner id=i>x</span><slot name=s></slot>",
    );
    doc.settle_style_elements();
    let mut sand = SandStyles::new(&doc);
    sand.resolve(&doc, 0.0);
    let inner = doc
        .query_selector(shadow, "#i")
        .expect("sel")
        .expect("inner");
    assert_props(&sand, &doc, inner, &[("width", "40px")]);
    doc.set_element_state(host, ElementState::HOVER, true);
    sand.note_state_change(&doc, host, SandState::HOVER);
    sand.resolve(&doc, 0.0);
    assert_props(&sand, &doc, host, &[("color", "rgb(255, 0, 0)")]);
    assert_props(&sand, &doc, inner, &[("margin-left", "40px")]);
    assert_props(&sand, &doc, inner, &[("height", "40px")]);
    let slotted = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
    set_attr(&mut doc, slotted, "class", "a");
    set_attr(&mut doc, slotted, "slot", "s");
    doc.append_child(host, slotted);
    doc.flush_slot_assignments();
    sand.note_child_inserted(&doc, host, slotted);
    sand.resolve(&doc, 0.0);
    assert_props(&sand, &doc, inner, &[("width", "10px")]);
    doc.set_element_state(slotted, ElementState::HOVER, true);
    sand.note_state_change(&doc, slotted, SandState::HOVER);
    sand.resolve(&doc, 0.0);
    assert_props(
        &sand,
        &doc,
        slotted,
        &[("background-color", "rgb(255, 0, 0)")],
    );
    set_class(&mut doc, wrap, "theme");
    sand.note_class_change(&doc, wrap, None, Some("theme"));
    sand.resolve(&doc, 0.0);
    assert_props(
        &sand,
        &doc,
        inner,
        &[("background-color", "rgb(255, 0, 0)")],
    );
}

#[test]
fn host_first_child_restyles_shadow_content() {
    let mut doc = Document::from_html(
        "<!doctype html><div id=wrap><div id=first></div><div id=host></div></div>",
    );
    let (wrap, first, host) = (
        by_id(&doc, "wrap"),
        by_id(&doc, "first"),
        by_id(&doc, "host"),
    );
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow");
    doc.set_inner_html(
        shadow,
        "<style>:host{width:10px}:host(:first-child){width:40px}\
         .inner{width:10px}:host(:first-child) .inner{width:40px}</style>\
         <span class=inner id=i>x</span>",
    );
    doc.settle_style_elements();
    let mut sand = SandStyles::new(&doc);
    sand.resolve(&doc, 0.0);
    let inner = doc
        .query_selector(shadow, "#i")
        .expect("sel")
        .expect("inner");
    assert_props(&sand, &doc, host, &[("width", "10px")]);
    doc.remove_node(first);
    sand.note_child_removed(&doc, wrap, first);
    sand.resolve(&doc, 0.0);
    assert_props(&sand, &doc, host, &[("width", "40px")]);
    assert_props(&sand, &doc, inner, &[("width", "40px")]);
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
        assert!(
            !report.iter().any(|r| r.node == SandNodeId(node.index())),
            "{id}"
        );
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

fn sampled_opacity(animations: &AnimationSet, key: SandNodeId, now_ms: f64) -> Option<String> {
    let samples = animations.sample(now_ms, |_, _| Some("1"));
    let sample = samples.iter().find(|sample| sample.key.0 == key)?;
    sample
        .animations
        .iter()
        .chain(sample.transitions.iter())
        .find(|(property, _)| *property == PropertyId::Opacity)
        .map(|(_, value)| value.clone())
}

#[test]
fn transitions_and_keyframes_follow_page_time_in_seconds() {
    let html = "<style>#t{opacity:0;transition:opacity 1s linear} #t.on{opacity:1}\
        @keyframes k{from{opacity:0}to{opacity:1}} #a.on{animation:k 1s linear}</style>\
        <div id=t></div><div id=a></div>";
    let mut doc = Document::from_html(html);
    doc.resolve_styles_at(0.0);
    let t = by_id(&doc, "t");
    let a = by_id(&doc, "a");
    set_class(&mut doc, t, "on");
    set_class(&mut doc, a, "on");
    doc.resolve_styles_at(0.5);
    doc.resolve_styles_at(1.0);
    let animations = doc.sand_animations();
    let at = SandNodeId(t.index());
    assert_eq!(
        sampled_opacity(&animations, at, 1000.0),
        Some("0.5".to_owned()),
        "transition starts at 0.5 s and is half done at 1 s"
    );
    let at = SandNodeId(a.index());
    assert_eq!(
        sampled_opacity(&animations, at, 1000.0),
        Some("0.5".to_owned()),
        "keyframes start at 0.5 s and are half done at 1 s"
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
    let (doc_s, doc_n, mut sand) = both(html);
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

#[test]
fn elements_without_transitions_serialize_nothing() {
    let mut html = String::from("<style>span{color:red}</style>");
    for index in 0..2000 {
        html.push_str(&format!("<span id=n{index}></span>"));
    }
    let doc = Document::from_html(&html);
    COUNTERS.with(|counts| counts[0].set(0));
    let mut sand = SandStyles::new(&doc);
    sand.resolve(&doc, 0.0);
    let count = COUNTERS.with(|counts| counts[0].get());
    assert_eq!(count, 0);
}

#[test]
fn transition_starts_only_named_property_and_not_on_first_style() {
    let html = "<style>#t{opacity:0.5;color:blue;transition:opacity 1s linear}\
        #t.hot{opacity:1;color:red}</style><div id=t></div>";
    let (mut doc_s, mut doc_n, mut sand) = both(html);
    assert_eq!(sand.animations.transitions().count(), 0);
    let (t_s, t_n) = (by_id(&doc_s, "t"), by_id(&doc_n, "t"));
    set_class(&mut doc_s, t_s, "hot");
    set_class(&mut doc_n, t_n, "hot");
    sand.note_class_change(&doc_n, t_n, None, Some("hot"));
    doc_s.resolve_styles();
    sand.resolve(&doc_n, 0.0);
    let key = SandNodeId(t_n.index());
    let properties: Vec<PropertyId> = sand
        .animations
        .transitions()
        .filter(|((node, _), _)| *node == key)
        .map(|(_, transition)| transition.property)
        .collect();
    assert_eq!(properties, vec![PropertyId::Opacity]);
}

#[test]
fn many_marks_and_releases_merge_linearly() {
    let mut html = String::from("<style>span{color:red}</style><div id=root>");
    for index in 0..2000 {
        html.push_str(&format!("<span id=n{index}></span>"));
    }
    html.push_str("</div>");
    let doc = Document::from_html(&html);
    let mut sand = SandStyles::new(&doc);
    sand.resolve(&doc, 0.0);
    COUNTERS.with(|counts| counts[1].set(0));
    let nodes: Vec<WaveNodeId> = (0..2000)
        .map(|index| by_id(&doc, &format!("n{index}")))
        .collect();
    for &node in &nodes {
        sand.mark(node, Reach::SelfOnly);
    }
    for &node in &nodes {
        sand.release_node(node);
    }
    sand.resolve(&doc, 0.0);
    let steps = COUNTERS.with(|counts| counts[1].get());
    assert!(steps <= 20_000, "merge steps {steps}");
    assert!(sand.pending_marks().is_empty());
}

#[test]
fn released_id_reused_in_same_pass_is_styled() {
    let html = "<style>.hit{color:red}</style><div id=p></div>";
    let mut doc = Document::from_html(html);
    let mut sand = SandStyles::new(&doc);
    sand.resolve(&doc, 0.0);
    let parent = by_id(&doc, "p");
    let old = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
    doc.append_child(parent, old);
    sand.note_child_inserted(&doc, parent, old);
    sand.resolve(&doc, 0.0);
    doc.remove_node(old);
    sand.release_node(old);
    let new = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
    assert_eq!(new.index(), old.index());
    set_class(&mut doc, new, "hit");
    doc.append_child(parent, new);
    sand.mark(new, Reach::SelfOnly);
    sand.resolve(&doc, 0.0);
    assert_eq!(
        sand_prop(&sand, new, "color"),
        Some("rgb(255, 0, 0)".to_owned())
    );
}

fn animated_opacity_at(sand: &SandStyles, key: SandNodeId, at: f64) -> Option<String> {
    let samples = sand.animations.sample(at, |_, _| Some("0.5"));
    let sample = samples.iter().find(|sample| sample.key.0 == key)?;
    sample
        .animations
        .iter()
        .find(|(property, _)| *property == PropertyId::Opacity)
        .map(|(_, value)| value.clone())
}

fn animated_opacity(sand: &SandStyles, key: SandNodeId) -> Option<String> {
    animated_opacity_at(sand, key, 500.0)
}

#[test]
fn keyframes_animation_runs_and_follows_rule_changes() {
    let html = "<style id=s>@keyframes k{from{opacity:0}to{opacity:1}}\
        #t{animation:k 1s linear}</style><div id=t></div>";
    let mut doc = Document::from_html(html);
    let mut sand = SandStyles::new(&doc);
    sand.resolve(&doc, 0.0);
    let t = by_id(&doc, "t");
    let key = SandNodeId(t.index());
    assert_eq!(animated_opacity(&sand, key), Some("0.5".to_owned()));
    let style = by_id(&doc, "s");
    doc.set_inner_html(
        style,
        "@keyframes k{from{opacity:0}to{opacity:0.2}} #t{animation:k 1s linear}",
    );
    sand.note_style_changed(&doc, style);
    sand.resolve(&doc, 0.0);
    assert_eq!(animated_opacity(&sand, key), Some("0.1".to_owned()));
}

#[test]
fn added_keyframes_start_animation_at_rule_arrival() {
    let html = "<style id=s>#t{animation:k 1s linear}</style><div id=t></div>";
    let mut doc = Document::from_html(html);
    let mut sand = SandStyles::new(&doc);
    sand.resolve(&doc, 0.0);
    let t = by_id(&doc, "t");
    let key = SandNodeId(t.index());
    assert_eq!(animated_opacity_at(&sand, key, 500.0), None);
    let style = by_id(&doc, "s");
    doc.set_inner_html(
        style,
        "@keyframes k{from{opacity:0}to{opacity:1}} #t{animation:k 1s linear}",
    );
    sand.note_style_changed(&doc, style);
    sand.resolve(&doc, 500.0);
    assert_eq!(
        animated_opacity_at(&sand, key, 750.0),
        Some("0.25".to_owned())
    );
}

#[test]
fn removed_keyframes_cancel_animation() {
    let html = "<style id=s>@keyframes k{from{opacity:0}to{opacity:1}}\
        #t{animation:k 1s linear}</style><div id=t></div>";
    let mut doc = Document::from_html(html);
    let mut sand = SandStyles::new(&doc);
    sand.resolve(&doc, 0.0);
    let t = by_id(&doc, "t");
    let key = SandNodeId(t.index());
    let style = by_id(&doc, "s");
    doc.set_inner_html(style, "#t{animation:k 1s linear}");
    sand.note_style_changed(&doc, style);
    sand.resolve(&doc, 500.0);
    assert_eq!(animated_opacity_at(&sand, key, 750.0), None);
}

#[test]
fn shadow_tree_uses_its_own_keyframes() {
    let html = "<!doctype html><html><head><style>@keyframes k{from{opacity:0.2}\
        to{opacity:0.2}}</style></head><body><div id=host></div></body></html>";
    let mut doc = Document::from_html(html);
    let host = by_id(&doc, "host");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow");
    doc.set_inner_html(
        shadow,
        "<style>@keyframes k{from{opacity:0}to{opacity:1}} #t{animation:k 1s linear}</style>\
            <div id=t></div>",
    );
    doc.settle_style_elements();
    let mut sand = SandStyles::new(&doc);
    sand.resolve(&doc, 0.0);
    let t = doc
        .query_selector(shadow, "#t")
        .expect("selector")
        .expect("t");
    let key = SandNodeId(t.index());
    assert_eq!(animated_opacity(&sand, key), Some("0.5".to_owned()));
}

fn transitions_for(sand: &SandStyles, node: WaveNodeId) -> Vec<PropertyId> {
    let key = SandNodeId(node.index());
    sand.animations
        .transitions()
        .filter(|((node_id, _), _)| *node_id == key)
        .map(|(_, transition)| transition.property)
        .collect()
}

#[test]
fn initial_style_element_starts_transition_but_inserted_element_does_not() {
    let html = "<style>.on{opacity:0;transition:opacity 1s linear}</style>\
        <div id=p><span id=t></span></div>";
    let mut doc = Document::from_html(html);
    let mut sand = SandStyles::new(&doc);
    sand.resolve(&doc, 0.0);
    let t = by_id(&doc, "t");
    set_class(&mut doc, t, "on");
    sand.note_class_change(&doc, t, None, Some("on"));
    sand.resolve(&doc, 0.0);
    assert_eq!(transitions_for(&sand, t), vec![PropertyId::Opacity]);
    let p = by_id(&doc, "p");
    let inserted = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
    set_class(&mut doc, inserted, "on");
    doc.append_child(p, inserted);
    sand.note_child_inserted(&doc, p, inserted);
    sand.resolve(&doc, 0.0);
    assert!(transitions_for(&sand, inserted).is_empty());
}

#[test]
fn display_none_elements_and_subtrees_start_no_transition() {
    let html = "<style>#t{display:none;transition:opacity 1s linear}\
        #t.on{display:block;opacity:0} #p{display:none} #p.on{display:block}\
        #c.on{transition:opacity 1s linear;opacity:0}</style>\
        <div id=t></div><div id=p><span id=c></span></div>";
    let mut doc = Document::from_html(html);
    let mut sand = SandStyles::new(&doc);
    sand.resolve(&doc, 0.0);
    let t = by_id(&doc, "t");
    let p = by_id(&doc, "p");
    let c = by_id(&doc, "c");
    set_class(&mut doc, t, "on");
    set_class(&mut doc, p, "on");
    set_class(&mut doc, c, "on");
    sand.note_class_change(&doc, t, None, Some("on"));
    sand.note_class_change(&doc, p, None, Some("on"));
    sand.note_class_change(&doc, c, None, Some("on"));
    sand.resolve(&doc, 0.0);
    assert!(transitions_for(&sand, t).is_empty());
    assert!(transitions_for(&sand, c).is_empty());
}

#[test]
fn released_and_reused_id_starts_no_transition() {
    let html = "<style>.on{opacity:0;transition:opacity 1s linear;color:red}</style>\
        <div id=p></div>";
    let mut doc = Document::from_html(html);
    let mut sand = SandStyles::new(&doc);
    sand.resolve(&doc, 0.0);
    let p = by_id(&doc, "p");
    let old = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
    doc.append_child(p, old);
    sand.note_child_inserted(&doc, p, old);
    sand.resolve(&doc, 0.0);
    doc.remove_node(old);
    sand.release_node(old);
    let new = doc.create_element(LocalName::from("span"), NamespaceId::Html, None);
    assert_eq!(new.index(), old.index());
    set_class(&mut doc, new, "on");
    doc.append_child(p, new);
    sand.mark(new, Reach::SelfOnly);
    sand.resolve(&doc, 0.0);
    assert_eq!(
        sand_prop(&sand, new, "color"),
        Some("rgb(255, 0, 0)".to_owned())
    );
    assert!(transitions_for(&sand, new).is_empty());
}

fn cv_prop(cv: &style::properties::ComputedValues, property: &str) -> Option<String> {
    use style::properties::{PropertyDeclarationId, PropertyId};
    let Ok(PropertyId::NonCustom(id)) = PropertyId::parse_unchecked_for_testing(property) else {
        return None;
    };
    let longhand = id.unaliased().as_longhand()?;
    Some(cv.computed_value_to_string(PropertyDeclarationId::Longhand(longhand)))
}

#[test]
fn attr_reads_restyle_and_match_stylo() {
    for (rules, inline, pseudo) in [
        ("#t{width:attr(data-w px)}", "", false),
        ("", "width:attr(data-w px)", false),
        ("#t::before{content:\"\";width:attr(data-w px)}", "", true),
    ] {
        let html = format!(
            "<!doctype html><style>{rules}</style><div id=t data-w=10 style='{inline}'></div>"
        );
        let (mut doc_s, mut doc_n, mut sand) = both(&html);
        let (t_s, t_n) = (by_id(&doc_s, "t"), by_id(&doc_n, "t"));
        set_attr(&mut doc_s, t_s, "data-w", "20");
        set_attr(&mut doc_n, t_n, "data-w", "20");
        sand.note_attr_change(&doc_n, t_n, "data-w");
        doc_s.resolve_styles();
        sand.resolve(&doc_n, 0.0);
        let case = format!("{rules} {inline}");
        if pseudo {
            let cv = doc_s.probe_pseudo_style(t_s, style::selector_parser::PseudoElement::Before);
            let style = sand.pseudo_style_of(&doc_n, t_n, sand::selectors::PseudoElement::Before);
            let width = sand
                .styles
                .pool
                .serialize_property(style.expect("style"), "width");
            assert_eq!(width, cv_prop(&cv.expect("cv"), "width"), "{case}");
        } else {
            let width = (
                stylo_prop(&doc_s, t_s, "width"),
                sand_prop(&sand, t_n, "width"),
            );
            assert_eq!(width.0, width.1, "{case}");
        }
        set_attr(&mut doc_n, t_n, "data-z", "x");
        sand.note_attr_change(&doc_n, t_n, "data-z");
        sand.resolve(&doc_n, 0.0);
        assert!(sand.take_restyled().is_empty(), "{case} unread attr");
    }
}

#[test]
fn changed_fixed_cbs_match_stylo() {
    let html = "<style>#t{color:blue}#t.hot{transform:rotate(1deg)}\
        #u{contain:paint}#u.hot{color:red}</style><div id=t></div><div id=u></div>";
    let (mut doc_s, mut doc_n, mut sand) = both(html);
    let (t_s, t_n) = (by_id(&doc_s, "t"), by_id(&doc_n, "t"));
    let (u_s, u_n) = (by_id(&doc_s, "u"), by_id(&doc_n, "u"));
    let old = doc_s.computed_style(t_s).expect("style");
    for (s, n) in [(t_s, t_n), (u_s, u_n)] {
        set_class(&mut doc_s, s, "hot");
        set_class(&mut doc_n, n, "hot");
        sand.note_class_change(&doc_n, n, None, Some("hot"));
    }
    doc_s.resolve_styles();
    sand.resolve(&doc_n, 0.0);
    let report = sand.take_restyled();
    let changed = crate::sand_damage::changed_fixed_cbs(&doc_n, &sand.styles.pool, &report);
    let new = doc_s.computed_style(t_s).expect("style");
    let t_changed = crate::establishes_fixed_cb(&old) != crate::establishes_fixed_cb(&new);
    assert_eq!(changed, if t_changed { vec![t_n] } else { Vec::new() });
}

#[test]
fn animation_continues_after_move_and_restarts_after_remove_and_insert() {
    let html = "<style>@keyframes k{from{opacity:0}to{opacity:1}}\
        #t{animation:k 1s linear}</style>\
        <div id=a><span id=t></span></div><div id=b></div>";
    let mut doc = Document::from_html(html);
    doc.resolve_styles_at(0.0);
    let (a, b, t) = (by_id(&doc, "a"), by_id(&doc, "b"), by_id(&doc, "t"));
    let key = SandNodeId(t.index());
    assert_eq!(
        animated_opacity(&doc.styles.borrow(), key),
        Some("0.5".to_owned())
    );
    doc.resolve_styles_at(400.0);
    assert!(doc.append_child(b, t));
    doc.resolve_styles_at(500.0);
    assert_eq!(
        animated_opacity(&doc.styles.borrow(), key),
        Some("0.5".to_owned()),
        "a moved node keeps its animation"
    );
    doc.detach_node(t);
    doc.resolve_styles_at(500.0);
    assert!(doc.append_child(a, t));
    doc.resolve_styles_at(500.0);
    assert_eq!(
        animated_opacity_at(&doc.styles.borrow(), key, 750.0),
        Some("0.25".to_owned()),
        "remove and insert starts the animation again"
    );
}
