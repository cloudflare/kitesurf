use super::{
    computed_style, matches_selector, query_selector, query_selector_all, reset_restyle_count,
    resolve_styles, restyle_count,
};
use crate::element::{NamespaceId, ShadowRootMode};
use crate::{Damage, Document, NodeId, NodeKind, Viewport};
use markup5ever::{local_name, LocalName};
use selectors::matching::ElementSelectorFlags;
use servo_arc::Arc as ServoArc;
use style::color::AbsoluteColor;
use style::dom::{TDocument, TNode, TShadowRoot};
use style::properties::PropertyDeclarationBlock;
use style::selector_parser::PseudoElement;
use style::shared_lock::Locked;
use style::values::computed::length_percentage::Unpacked;
use style::values::computed::{BoxSizing, DirectionProperty, Display, Size, TextAlign};
use style::values::AtomIdent;
use stylo_dom::ElementState;

fn hint_css_for(doc: &Document, node: NodeId) -> Option<String> {
    super::with_doc(doc, |scope| scope.node(node).hint_css())
}

fn create(doc: &mut Document, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
    let id = doc.create_element(LocalName::from(tag), NamespaceId::Html, None);
    for (name, value) in attrs {
        doc.set_attr(id, LocalName::from(*name), NamespaceId::None, None, value);
    }
    id
}

#[test]
fn selector_flag_mutations_during_style_resolution_are_exact() {
    let mut doc = Document::from_html(
        "<!doctype html><html><body id=body><section id=s></section><p id=p></p>\
             <i id=i></i><b id=b></b><div id=host></div></body></html>",
    );
    let body = doc.get_element_by_id("body").expect("body");
    let section = doc.get_element_by_id("s").expect("section");
    let empty = doc.get_element_by_id("p").expect("empty");
    let host = doc.get_element_by_id("host").expect("host");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let shadow_child = create(&mut doc, "span", &[]);
    doc.append_child(shadow, shadow_child);
    doc.add_author_stylesheet("html:first-child {} p:empty {} section:has(+ p) {} i + b {}");
    doc.add_shadow_stylesheet(shadow, "span:first-child {}");
    let flags_of =
        |doc: &Document, node: NodeId| doc.element(node).expect("element").selector_flags().bits();
    let doc_flags = |doc: &Document| {
        doc.rare_doc
            .as_deref()
            .expect("rare document data")
            .document_selector_flags
            .get()
    };
    let shadow_flags = |doc: &Document| {
        doc.shadow_root_data(shadow)
            .expect("shadow root data")
            .selector_flags
            .get()
            .bits()
    };
    assert_eq!(flags_of(&doc, empty), 0);
    assert_eq!(flags_of(&doc, section), 0);
    assert_eq!(flags_of(&doc, body), 0);
    assert_eq!(shadow_flags(&doc), 0);
    assert_eq!(doc_flags(&doc), 0);
    doc.resolve_styles();
    assert_eq!(
        doc_flags(&doc),
        ElementSelectorFlags::HAS_EDGE_CHILD_SELECTOR.bits()
    );
    assert_eq!(
        shadow_flags(&doc),
        ElementSelectorFlags::HAS_EDGE_CHILD_SELECTOR.bits()
    );
    assert_eq!(
        flags_of(&doc, empty),
        (ElementSelectorFlags::HAS_EMPTY_SELECTOR
            | ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_SIBLING)
            .bits()
    );
    assert_eq!(
        flags_of(&doc, section),
        (ElementSelectorFlags::ANCHORS_RELATIVE_SELECTOR
            | ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_SIBLING)
            .bits()
    );
    assert_eq!(
        flags_of(&doc, body),
        ElementSelectorFlags::HAS_SLOW_SELECTOR_LATER_SIBLINGS.bits()
    );
}

#[test]
fn id_selectors_isolate_style_sharing_and_honor_quirks() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body", &[]);
    let hit = create(&mut doc, "div", &[("id", "hit")]);
    let miss = create(&mut doc, "div", &[("id", "miss")]);
    let plain = create(&mut doc, "div", &[]);
    doc.append_child(doc.root(), body);
    doc.append_child(body, hit);
    doc.append_child(body, miss);
    doc.append_child(body, plain);
    doc.add_author_stylesheet("div { color: blue; } #hit { color: red; }");
    resolve_styles(&mut doc);
    let color = |node| *computed_style(&doc, node).expect("style").get_color();
    assert_eq!(color(hit), AbsoluteColor::srgb_legacy(255, 0, 0, 1.0));
    assert_eq!(color(miss), AbsoluteColor::srgb_legacy(0, 0, 255, 1.0));
    assert_eq!(color(plain), AbsoluteColor::srgb_legacy(0, 0, 255, 1.0));
    let root = doc.root();
    assert_eq!(query_selector(&doc, root, "#hit"), Ok(Some(hit)));
    assert_eq!(query_selector(&doc, root, "#miss"), Ok(Some(miss)));
    assert_eq!(matches_selector(&doc, hit, "#hit"), Ok(true));
    assert_eq!(matches_selector(&doc, miss, "#hit"), Ok(false));

    let mut quirks = Document::new();
    quirks.set_quirks_mode(style::context::QuirksMode::Quirks);
    let el = create(&mut quirks, "div", &[("id", "FOO")]);
    quirks.append_child(quirks.root(), el);
    quirks.add_author_stylesheet("#foo { color: green; }");
    resolve_styles(&mut quirks);
    let quirks_color = *computed_style(&quirks, el).expect("style").get_color();
    assert_eq!(quirks_color, AbsoluteColor::srgb_legacy(0, 128, 0, 1.0));
    let root = quirks.root();
    assert_eq!(query_selector(&quirks, root, "#foo"), Ok(Some(el)));
}

fn walk_first(doc: &Document, css: &str) -> Option<NodeId> {
    let list = super::try_parse_selector_list(doc, css).unwrap();
    let mut found: Option<super::WaveNode<'_>> = None;
    super::run_query_with_list::<super::QueryFirst>(doc, doc.root(), &list, &mut found);
    found.map(|node| node.node_id())
}

fn id_query(doc: &Document, id: &str, indexed: bool) -> Option<NodeId> {
    let css = format!("#{id}");
    let walked = walk_first(doc, &css);
    let list = super::try_parse_selector_list(doc, &css).unwrap();
    let root = doc.root();
    assert_eq!(query_selector(doc, root, &css), Ok(walked));
    assert_eq!(super::query_selector_in_raw(doc, root, &list), walked);
    assert_eq!(doc.query_first_by_id(id).is_some(), indexed);
    walked
}

#[test]
fn document_id_query_uses_the_index_only_where_the_walk_agrees() {
    let mut doc = Document::from_html(
        "<!doctype html><body><div id=host></div><section id=outer><p id=dup>a</p>\
             </section><div id=dup>b</div><svg><circle id=ring /></svg></body>",
    );
    let host = doc.get_element_by_id("host").expect("host");
    let outer = doc.get_element_by_id("outer").expect("outer");
    let first = doc.get_element_by_id("dup").expect("first");
    let ring = doc.get_element_by_id("ring").expect("ring");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let hidden = create(&mut doc, "span", &[("id", "hidden")]);
    doc.append_child(shadow, hidden);
    assert_eq!(id_query(&doc, "hidden", true), None);
    let detached = create(&mut doc, "b", &[("id", "detached")]);
    assert_eq!(id_query(&doc, "detached", true), None);
    assert_eq!(id_query(&doc, "dup", false), Some(first));
    assert_eq!(id_query(&doc, "ring", true), Some(ring));
    assert!(doc.element(ring).is_some_and(|el| el.ns().is_svg()));
    assert_eq!(id_query(&doc, "missing", true), None);

    doc.set_attr(
        first,
        LocalName::from("id"),
        NamespaceId::None,
        None,
        "outer",
    );
    assert_eq!(id_query(&doc, "outer", false), Some(outer));
    let second = id_query(&doc, "dup", true).expect("second");
    assert!(doc.is_html_tag(second, &local_name!("div")));
    doc.append_child(outer, detached);
    assert_eq!(id_query(&doc, "detached", true), Some(detached));
    doc.detach_node(outer);
    assert_eq!(id_query(&doc, "detached", true), None);
    assert_eq!(id_query(&doc, "dup", true), Some(second));
    assert_eq!(id_query(&doc, "outer", false), None);
    doc.remove_node(second);
    assert_eq!(id_query(&doc, "dup", true), None);
}

#[test]
fn document_id_query_walks_templates_and_quirks() {
    let mut doc = Document::from_html(
        "<!doctype html><body><template><i id=t></i></template><b id=t></b></body>",
    );
    let light = doc.get_element_by_id("t").expect("light");
    id_query(&doc, "t", false);
    doc.set_scripting(false);
    assert_eq!(id_query(&doc, "t", false), Some(light));

    let mut quirks = Document::from_html("<!doctype html><body><p id=Q></p></body>");
    quirks.set_quirks_mode(style::context::QuirksMode::Quirks);
    let q = quirks.get_element_by_id("Q").expect("Q");
    assert_eq!(id_query(&quirks, "q", false), Some(q));
    assert_eq!(id_query(&quirks, "Q", false), Some(q));
}

#[test]
fn document_id_query_keeps_parser_errors_and_escapes() {
    let mut doc = Document::from_html("<!doctype html><body><p id=a></p></body>");
    let a = doc.get_element_by_id("a").expect("a");
    let digit = create(&mut doc, "span", &[("id", "1a")]);
    doc.append_child(a, digit);
    let root = doc.root();
    for invalid in ["#", "#1a", "##a", "#a,"] {
        assert!(query_selector(&doc, root, invalid).is_err(), "{invalid}");
    }
    assert_eq!(query_selector(&doc, root, "#\\31 a"), Ok(Some(digit)));
    assert_eq!(query_selector(&doc, root, " #a "), Ok(Some(a)));
    assert!(doc.query_first_by_id("1a").is_some());
    assert_eq!(super::plain_id_selector("#s40"), Some("s40"));
    assert_eq!(super::plain_id_selector("#_a-9"), Some("_a-9"));
    for parsed in ["#-a", "#\\31 a", " #a", "#a b", "#a.b", "#\u{e9}"] {
        assert_eq!(super::plain_id_selector(parsed), None, "{parsed}");
    }
}

fn walk_all_without_id_index(doc: &Document, scope: NodeId, css: &str) -> Vec<NodeId> {
    let list = super::try_parse_selector_list(doc, css).unwrap();
    super::with_doc(doc, |_| {
        let _query_guard = super::CellGuard::enter(&super::QUERY_TEMPLATE_CONTENTS, true);
        let _light_guard = super::CellGuard::enter(&super::QUERY_LIGHT_TREE, true);
        let mut results: super::QuerySelectorAllResult<super::WaveNode<'_>> = Default::default();
        super::stylo_query_selector::<super::WaveNode<'_>, super::QueryAll>(
            super::handle(scope),
            &list,
            &mut results,
            super::MayUseInvalidation::No,
        );
        results.into_iter().map(|node| node.node_id()).collect()
    })
}

fn walk_first_without_id_index(doc: &Document, scope: NodeId, css: &str) -> Option<NodeId> {
    let list = super::try_parse_selector_list(doc, css).unwrap();
    super::with_doc(doc, |_| {
        let _query_guard = super::CellGuard::enter(&super::QUERY_TEMPLATE_CONTENTS, true);
        let _light_guard = super::CellGuard::enter(&super::QUERY_LIGHT_TREE, true);
        let mut result: Option<super::WaveNode<'_>> = None;
        super::stylo_query_selector::<super::WaveNode<'_>, super::QueryFirst>(
            super::handle(scope),
            &list,
            &mut result,
            super::MayUseInvalidation::No,
        );
        result.map(|node| node.node_id())
    })
}

fn assert_id_query_matches_walk(doc: &Document, scope: NodeId, css: &str) -> Vec<NodeId> {
    let walked_all = walk_all_without_id_index(doc, scope, css);
    let walked_first = walk_first_without_id_index(doc, scope, css);
    assert_eq!(
        query_selector_all(doc, scope, css),
        Ok(walked_all.clone()),
        "{css}"
    );
    assert_eq!(query_selector(doc, scope, css), Ok(walked_first), "{css}");
    walked_all
}

#[test]
fn elements_with_id_accelerates_document_combinator_and_scoped_queries() {
    let mut doc = Document::from_html(
        "<!doctype html><body><div id=a><p class=x><span id=leaf></span></p></div>\
             <div id=tail><h1 class=hit></h1></div></body>",
    );
    let a = doc.get_element_by_id("a").expect("a");
    let p = query_selector(&doc, a, "p").unwrap().expect("p");
    let tail = doc.get_element_by_id("tail").expect("tail");
    let detached = create(&mut doc, "div", &[("id", "tail")]);
    let detached_h1 = create(&mut doc, "h1", &[("class", "hit")]);
    doc.append_child(detached, detached_h1);
    let root = doc.root();
    super::with_doc(&doc, |_| {
        let _id_guard = super::QueryIdScratchGuard::enter();
        let root_handle: super::WaveNode<'_> = super::handle(root);
        let tail_handle: super::WaveNode<'_> = super::handle(tail);
        let found: Result<&[super::WaveNode<'_>], ()> =
            TDocument::elements_with_id(&root_handle, &AtomIdent::from("tail"));
        assert_eq!(found, Ok(&[tail_handle][..]));
        let missing: Result<&[super::WaveNode<'_>], ()> =
            TDocument::elements_with_id(&root_handle, &AtomIdent::from("missing"));
        let empty: &[super::WaveNode<'_>] = &[];
        assert_eq!(missing, Ok(empty));
    });
    super::with_doc(&doc, |_| {
        let root_handle: super::WaveNode<'_> = super::handle(root);
        let inactive: Result<&[super::WaveNode<'_>], ()> =
            TDocument::elements_with_id(&root_handle, &AtomIdent::from("tail"));
        assert_eq!(inactive, Err(()));
    });
    for css in [
        "#tail > h1",
        "#tail .hit",
        "div#tail",
        "#a span#leaf",
        "#missing > h1",
        "#a + #tail",
        ":scope #tail > h1",
    ] {
        assert_id_query_matches_walk(&doc, root, css);
    }
    for css in ["#leaf", "#a > p", "#tail > h1"] {
        assert_id_query_matches_walk(&doc, a, css);
    }
    assert_id_query_matches_walk(&doc, p, "#a span");
}

#[test]
fn elements_with_id_sorts_duplicates_and_falls_back_above_cap() {
    let mut doc = Document::new();
    let d1 = create(&mut doc, "div", &[("id", "dup")]);
    let b1 = create(&mut doc, "b", &[("id", "b1")]);
    doc.append_child(d1, b1);
    let d2 = create(&mut doc, "div", &[("id", "dup")]);
    let b2 = create(&mut doc, "b", &[("id", "b2")]);
    doc.append_child(d2, b2);
    doc.append_child(doc.root(), d1);
    doc.append_child(doc.root(), d2);
    let nest = create(&mut doc, "section", &[("id", "nest")]);
    let inner_nest = create(&mut doc, "div", &[("id", "nest")]);
    let i1 = create(&mut doc, "i", &[("id", "i1")]);
    doc.append_child(inner_nest, i1);
    doc.append_child(nest, inner_nest);
    doc.append_child(doc.root(), nest);
    assert!(doc.insert_before(d1, d2));
    super::with_doc(&doc, |_| {
        let _id_guard = super::QueryIdScratchGuard::enter();
        let root_handle: super::WaveNode<'_> = super::handle(doc.root());
        let d2_handle: super::WaveNode<'_> = super::handle(d2);
        let d1_handle: super::WaveNode<'_> = super::handle(d1);
        let dup: Result<&[super::WaveNode<'_>], ()> =
            TDocument::elements_with_id(&root_handle, &AtomIdent::from("dup"));
        assert_eq!(dup, Ok(&[d2_handle, d1_handle][..]));
    });
    assert_id_query_matches_walk(&doc, doc.root(), "#dup");
    assert_id_query_matches_walk(&doc, doc.root(), "#dup > b");
    assert_id_query_matches_walk(&doc, doc.root(), "#nest > i");
    let nested = assert_id_query_matches_walk(&doc, doc.root(), "#nest i");
    assert_eq!(nested, vec![i1]);
    assert_eq!(query_selector(&doc, doc.root(), "#dup > b"), Ok(Some(b2)));
    let mut many_divs = Vec::new();
    let mut many_spans = Vec::new();
    for _ in 0..33 {
        let div = create(&mut doc, "div", &[("id", "many")]);
        let span = create(&mut doc, "span", &[]);
        doc.append_child(div, span);
        doc.append_child(doc.root(), div);
        many_divs.push(div);
        many_spans.push(span);
    }
    super::with_doc(&doc, |_| {
        let _id_guard = super::QueryIdScratchGuard::enter();
        let root_handle: super::WaveNode<'_> = super::handle(doc.root());
        let many: Result<&[super::WaveNode<'_>], ()> =
            TDocument::elements_with_id(&root_handle, &AtomIdent::from("many"));
        assert_eq!(many, Err(()));
    });
    assert_eq!(
        assert_id_query_matches_walk(&doc, doc.root(), "#many"),
        many_divs
    );
    assert_eq!(
        assert_id_query_matches_walk(&doc, doc.root(), "#many > span"),
        many_spans
    );
}

#[test]
fn elements_with_id_handles_shadow_roots_detached_subtrees_and_quirks() {
    let mut doc = Document::new();
    let host = create(&mut doc, "div", &[("id", "host")]);
    let slotted = create(&mut doc, "b", &[("id", "slotted")]);
    doc.append_child(host, slotted);
    doc.append_child(doc.root(), host);
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow");
    let s = create(&mut doc, "div", &[("id", "s")]);
    let span = create(&mut doc, "span", &[("class", "in")]);
    doc.append_child(s, span);
    doc.append_child(shadow, s);
    let inner_host = create(&mut doc, "div", &[("id", "inner_host")]);
    doc.append_child(shadow, inner_host);
    let inner_shadow = doc
        .attach_shadow(inner_host, ShadowRootMode::Open)
        .expect("inner shadow");
    let deep = create(&mut doc, "em", &[("id", "deep")]);
    doc.append_child(inner_shadow, deep);
    let det_host = create(&mut doc, "div", &[("id", "det_host")]);
    let det_shadow = doc
        .attach_shadow(det_host, ShadowRootMode::Open)
        .expect("detached shadow");
    let ds = create(&mut doc, "p", &[("id", "ds")]);
    let u = create(&mut doc, "u", &[]);
    doc.append_child(ds, u);
    doc.append_child(det_shadow, ds);
    let det = create(&mut doc, "div", &[("id", "det")]);
    let di = create(&mut doc, "i", &[("id", "di")]);
    doc.append_child(det, di);
    super::with_doc(&doc, |_| {
        let in_doc = |node: NodeId| {
            let handle: super::WaveNode<'_> = super::handle(node);
            TNode::is_in_document(&handle)
        };
        assert!(in_doc(doc.root()));
        assert!(in_doc(host));
        assert!(!in_doc(shadow));
        assert!(!in_doc(s));
        assert!(!in_doc(det));
        assert!(!in_doc(det_shadow));
    });
    super::with_doc(&doc, |_| {
        let _id_guard = super::QueryIdScratchGuard::enter();
        let shadow_handle: super::WaveNode<'_> = super::handle(shadow);
        let det_shadow_handle: super::WaveNode<'_> = super::handle(det_shadow);
        let s_handle: super::WaveNode<'_> = super::handle(s);
        let ds_handle: super::WaveNode<'_> = super::handle(ds);
        let found_s: Result<&[super::WaveNode<'_>], ()> =
            TShadowRoot::elements_with_id(&shadow_handle, &AtomIdent::from("s"));
        assert_eq!(found_s, Ok(&[s_handle][..]));
        let slotted_in_shadow: Result<&[super::WaveNode<'_>], ()> =
            TShadowRoot::elements_with_id(&shadow_handle, &AtomIdent::from("slotted"));
        let empty: &[super::WaveNode<'_>] = &[];
        assert_eq!(slotted_in_shadow, Ok(empty));
        let deep_in_outer: Result<&[super::WaveNode<'_>], ()> =
            TShadowRoot::elements_with_id(&shadow_handle, &AtomIdent::from("deep"));
        assert_eq!(deep_in_outer, Ok(empty));
        let found_ds: Result<&[super::WaveNode<'_>], ()> =
            TShadowRoot::elements_with_id(&det_shadow_handle, &AtomIdent::from("ds"));
        assert_eq!(found_ds, Ok(&[ds_handle][..]));
    });
    for scope in [doc.root(), shadow, s, inner_shadow, det_shadow, det] {
        for css in ["#s > .in", "#slotted", "#deep", "#ds > u", "#di"] {
            assert_id_query_matches_walk(&doc, scope, css);
        }
    }
    let mut quirks = Document::new();
    quirks.set_quirks_mode(style::context::QuirksMode::Quirks);
    let div = create(&mut quirks, "div", &[("id", "FOO")]);
    let span = create(&mut quirks, "span", &[]);
    quirks.append_child(div, span);
    quirks.append_child(quirks.root(), div);
    super::with_doc(&quirks, |_| {
        let _id_guard = super::QueryIdScratchGuard::enter();
        let root_handle: super::WaveNode<'_> = super::handle(quirks.root());
        let result: Result<&[super::WaveNode<'_>], ()> =
            TDocument::elements_with_id(&root_handle, &AtomIdent::from("foo"));
        assert_eq!(result, Err(()));
    });
    assert_eq!(
        assert_id_query_matches_walk(&quirks, quirks.root(), "#foo > span"),
        vec![span]
    );
}

#[test]
fn elements_with_id_falls_back_for_templates_and_id_attribute_selectors() {
    let mut doc = Document::from_html(
        "<!doctype html><body><template><div id=t><span id=ts></span></div></template>\
             <div id=t><b id=tb></b></div></body>",
    );
    let template = query_selector(&doc, doc.root(), "template")
        .unwrap()
        .expect("template");
    let contents = doc
        .element(template)
        .expect("template element")
        .template_contents()
        .expect("contents");
    let template_t = query_selector(&doc, contents, "div")
        .unwrap()
        .expect("template t");
    let ts = query_selector(&doc, template_t, "span")
        .unwrap()
        .expect("ts");
    let light_t = doc.get_element_by_id("t").expect("light t");
    let tb = doc.get_element_by_id("tb").expect("tb");
    super::with_doc(&doc, |_| {
        let _id_guard = super::QueryIdScratchGuard::enter();
        let root_handle: super::WaveNode<'_> = super::handle(doc.root());
        let result: Result<&[super::WaveNode<'_>], ()> =
            TDocument::elements_with_id(&root_handle, &AtomIdent::from("t"));
        assert_eq!(result, Err(()));
    });
    assert_eq!(
        assert_id_query_matches_walk(&doc, doc.root(), "#t"),
        vec![template_t, light_t]
    );
    assert_eq!(
        assert_id_query_matches_walk(&doc, doc.root(), "#t > span"),
        vec![ts]
    );
    assert_eq!(
        assert_id_query_matches_walk(&doc, doc.root(), "#t > b"),
        vec![tb]
    );
    doc.set_scripting(false);
    assert_eq!(
        assert_id_query_matches_walk(&doc, doc.root(), "#t"),
        vec![light_t]
    );
    assert_eq!(
        assert_id_query_matches_walk(&doc, doc.root(), "#t > span"),
        Vec::<NodeId>::new()
    );
    assert_eq!(
        assert_id_query_matches_walk(&doc, doc.root(), "#t > b"),
        vec![tb]
    );
    let mut doc = Document::from_html(
        "<!doctype html><body><div id=\"FOO\"><span id=s1></span></div>\
             <div id=\"\"><span id=s2></span></div></body>",
    );
    let body = query_selector(&doc, doc.root(), "body")
        .unwrap()
        .expect("body");
    let svg = doc.create_element(LocalName::from("svg"), NamespaceId::Svg, None);
    doc.set_attr(svg, LocalName::from("ID"), NamespaceId::None, None, "cap");
    let c1 = doc.create_element(LocalName::from("circle"), NamespaceId::Svg, None);
    doc.set_attr(c1, LocalName::from("id"), NamespaceId::None, None, "c1");
    doc.append_child(svg, c1);
    doc.append_child(body, svg);
    let s1 = doc.get_element_by_id("s1").expect("s1");
    let s2 = doc.get_element_by_id("s2").expect("s2");
    assert_eq!(
        assert_id_query_matches_walk(&doc, doc.root(), "[id=\"foo\" i] > span"),
        vec![s1]
    );
    assert_eq!(
        assert_id_query_matches_walk(&doc, doc.root(), "div[id=\"\"] > span"),
        vec![s2]
    );
    assert_eq!(
        assert_id_query_matches_walk(&doc, doc.root(), "[id=\"cap\"] > circle"),
        vec![c1]
    );
}

#[test]
fn cascade_specificity_prefers_id_over_tag() {
    let mut doc = Document::new();
    let div = create(&mut doc, "div", &[("id", "hero")]);
    doc.append_child(doc.root(), div);
    doc.add_author_stylesheet("div { color: blue; } #hero { color: red; }");
    resolve_styles(&mut doc);
    let style = computed_style(&doc, div).expect("computed style");
    assert_eq!(
        *style.get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
}

#[test]
fn font_size_inherits_from_parent() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body", &[]);
    let span = create(&mut doc, "span", &[]);
    doc.append_child(doc.root(), body);
    doc.append_child(body, span);
    doc.add_author_stylesheet("body { font-size: 20px; }");
    resolve_styles(&mut doc);
    let size = computed_style(&doc, span)
        .expect("style")
        .get_font()
        .font_size
        .computed_size()
        .px();
    assert!((size - 20.0).abs() < 0.01, "unexpected size {size}");
}

#[test]
fn inline_style_overrides_author_sheet() {
    let mut doc = Document::new();
    let div = create(&mut doc, "div", &[("style", "color: green")]);
    doc.append_child(doc.root(), div);
    doc.add_author_stylesheet("div { color: blue; }");
    resolve_styles(&mut doc);
    let style = computed_style(&doc, div).expect("computed style");
    assert_eq!(
        *style.get_color(),
        AbsoluteColor::srgb_legacy(0, 128, 0, 1.0)
    );
}

#[test]
fn selector_queries_match_classes_ids_attrs_and_combinators() {
    let mut doc = Document::new();
    let app = create(&mut doc, "div", &[("id", "app"), ("class", "container")]);
    let first = create(
        &mut doc,
        "div",
        &[("class", "item active"), ("data-role", "hero")],
    );
    let second = create(&mut doc, "div", &[("class", "item")]);
    let span = create(&mut doc, "span", &[("class", "item")]);
    doc.append_child(doc.root(), app);
    doc.append_child(app, first);
    doc.append_child(app, second);
    doc.append_child(first, span);
    let root = doc.root();
    let q = |sel: &str| query_selector(&doc, root, sel);
    let qa = |sel: &str| query_selector_all(&doc, root, sel);
    let m = |node, sel: &str| matches_selector(&doc, node, sel);
    assert_eq!(q(".item"), Ok(Some(first)));
    assert_eq!(qa(".item"), Ok(vec![first, span, second]));
    assert_eq!(query_selector(&doc, app, "span"), Ok(Some(span)));
    assert_eq!(query_selector(&doc, first, "div"), Ok(None));
    assert_eq!(q("#app"), Ok(Some(app)));
    assert_eq!(q("div[data-role=\"hero\"]"), Ok(Some(first)));
    assert_eq!(q("#app > .item"), Ok(Some(first)));
    assert_eq!(q(".container .item"), Ok(Some(first)));
    assert_eq!(q("#app > .item:nth-child(2)"), Ok(Some(second)));
    assert_eq!(qa("#app > .item"), Ok(vec![first, second]));
    assert_eq!(m(first, ".item.active"), Ok(true));
    assert_eq!(m(second, ".item.active"), Ok(false));
    assert_eq!(m(span, "div > span"), Ok(true));
    assert_eq!(m(first, "div > span"), Ok(false));
    assert_eq!(m(first, ":first-child"), Ok(true));
    assert_eq!(m(second, ":first-child"), Ok(false));
    assert_eq!(m(first, "div[data-role=hero]"), Ok(true));
    assert_eq!(m(first, "#app > .item"), Ok(true));
    assert_eq!(m(app, "#app > .item"), Ok(false));
}

#[test]
fn shadow_stylesheet_applies_host_inner_part_and_slotted_rules() {
    let mut doc = Document::new();
    let host = create(&mut doc, "div", &[]);
    doc.append_child(doc.root(), host);
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let span = create(&mut doc, "span", &[("id", "s")]);
    doc.append_child(shadow, span);
    let part = create(&mut doc, "em", &[("part", "label")]);
    doc.append_child(shadow, part);
    let slot = create(&mut doc, "slot", &[]);
    doc.append_child(shadow, slot);
    let slotted = create(&mut doc, "strong", &[]);
    doc.append_child(host, slotted);
    doc.add_shadow_stylesheet(
        shadow,
        ":host { color: rgb(0, 0, 255); }\
             span { display: block; }\
             ::part(label) { color: rgb(255, 0, 0); }\
             ::slotted(strong) { display: block; }",
    );
    doc.add_author_stylesheet("::part(label) { color: rgb(0, 128, 0); }");
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, host).expect("host style").get_color(),
        AbsoluteColor::srgb_legacy(0, 0, 255, 1.0)
    );
    assert_eq!(
        computed_style(&doc, span)
            .expect("span style")
            .get_box()
            .display,
        Display::Block
    );
    assert_eq!(
        *computed_style(&doc, part).expect("part style").get_color(),
        AbsoluteColor::srgb_legacy(0, 128, 0, 1.0)
    );
    assert_eq!(
        computed_style(&doc, slotted)
            .expect("slotted style")
            .get_box()
            .display,
        Display::Block
    );

    doc.add_author_stylesheet("span { color: red; }");
    doc.resolve_styles();
    assert_ne!(
        *computed_style(&doc, span).expect("span style").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
}

#[test]
fn queries_stay_in_the_light_tree_while_style_matches_the_flat_tree() {
    let mut doc = Document::from_html(
        "<!doctype html><body><div id=host></div><a name=x id=doc>doc</a></body>",
    );
    let host = doc.get_element_by_id("host").expect("host");
    let doc_anchor = doc.get_element_by_id("doc").expect("doc anchor");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let shadow_anchor = create(&mut doc, "a", &[("name", "x"), ("id", "shadow")]);
    doc.append_child(shadow, shadow_anchor);
    doc.add_shadow_stylesheet(shadow, "a[name=x] { color: rgb(255, 0, 0); }");
    doc.resolve_styles();
    assert_eq!(
        query_selector_all(&doc, doc.root(), "[name=x]"),
        Ok(vec![doc_anchor])
    );
    assert_eq!(query_selector_all(&doc, doc.root(), "#shadow"), Ok(vec![]));
    assert_eq!(query_selector_all(&doc, host, "[name=x]"), Ok(vec![]));
    assert_eq!(
        query_selector_all(&doc, shadow, "[name=x]"),
        Ok(vec![shadow_anchor])
    );
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, shadow_anchor)
            .expect("shadow anchor style")
            .get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
}

#[test]
fn shadow_style_element_registers_on_shadow_root() {
    let mut doc = Document::new();
    let host = create(&mut doc, "div", &[]);
    doc.append_child(doc.root(), host);
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let style = create(&mut doc, "style", &[]);
    let css = doc.create_text("span { display: block; }");
    doc.append_child(style, css);
    doc.append_child(shadow, style);
    doc.update_style_element(style);
    let span = create(&mut doc, "span", &[]);
    doc.append_child(shadow, span);
    doc.resolve_styles();
    assert_eq!(doc.author_stylesheets().count(), 0);
    assert_eq!(
        computed_style(&doc, span)
            .expect("span style")
            .get_box()
            .display,
        Display::Block
    );
}

#[test]
fn ua_stylesheet_sets_element_defaults() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body", &[]);
    doc.append_child(doc.root(), body);
    let dialog = create(&mut doc, "dialog", &[]);
    let open_dialog = create(&mut doc, "dialog", &[("open", "")]);
    let hidden_input = create(&mut doc, "input", &[("type", "hidden")]);
    let text_input = create(&mut doc, "input", &[]);
    let slot = create(&mut doc, "slot", &[]);
    let anchor = create(&mut doc, "a", &[("href", "/x")]);
    let img = create(&mut doc, "img", &[]);
    let summary = create(&mut doc, "summary", &[]);
    let until_found = create(&mut doc, "div", &[("hidden", "until-found")]);
    let hidden = create(&mut doc, "div", &[("hidden", "")]);
    let button = create(&mut doc, "button", &[]);
    let textarea = create(&mut doc, "textarea", &[]);
    let mark = create(&mut doc, "mark", &[]);
    let details = create(&mut doc, "details", &[]);
    let details_child = create(&mut doc, "span", &[]);
    doc.append_child(details, details_child);
    let open_details = create(&mut doc, "details", &[("open", "")]);
    let open_child = create(&mut doc, "span", &[]);
    doc.append_child(open_details, open_child);
    let children = [
        dialog,
        open_dialog,
        hidden_input,
        text_input,
        slot,
        anchor,
        img,
        summary,
        until_found,
        hidden,
        button,
        textarea,
        mark,
        details,
        open_details,
    ];
    for child in children {
        doc.append_child(body, child);
    }
    doc.resolve_styles();
    let display = |node| computed_style(&doc, node).expect("style").get_box().display;
    assert_eq!(display(dialog), Display::None);
    assert_eq!(display(open_dialog), Display::Block);
    assert_eq!(display(hidden_input), Display::None);
    assert_eq!(display(text_input), Display::InlineBlock);
    assert_eq!(display(slot), Display::Contents);
    assert_eq!(display(img), Display::Inline);
    assert_eq!(display(summary), Display::Block);
    assert_eq!(display(until_found), Display::Block);
    assert_eq!(display(hidden), Display::None);
    assert_eq!(display(details_child), Display::Inline);
    assert_ne!(display(open_child), Display::None);
    assert_eq!(
        *computed_style(&doc, anchor)
            .expect("anchor style")
            .get_color(),
        AbsoluteColor::srgb_legacy(0, 0, 238, 1.0)
    );
    assert_eq!(
        *computed_style(&doc, mark).expect("mark style").get_color(),
        AbsoluteColor::srgb_legacy(0, 0, 0, 1.0)
    );
    assert_eq!(
        *computed_style(&doc, button)
            .expect("button style")
            .get_box_sizing(),
        BoxSizing::BorderBox
    );
    assert_eq!(
        *computed_style(&doc, text_input)
            .expect("input style")
            .get_box_sizing(),
        BoxSizing::ContentBox
    );
    assert_eq!(
        *computed_style(&doc, textarea)
            .expect("textarea style")
            .get_box_sizing(),
        BoxSizing::ContentBox
    );
}

#[test]
fn pseudo_classes_match_static_and_dynamic_states() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body", &[]);
    doc.append_child(doc.root(), body);
    let link = create(&mut doc, "a", &[("href", "/x")]);
    let required = create(
        &mut doc,
        "input",
        &[("required", ""), ("placeholder", "type here")],
    );
    let optional = create(&mut doc, "input", &[]);
    let disabled = create(&mut doc, "button", &[("disabled", "")]);
    let enabled = create(&mut doc, "button", &[]);
    let editable = create(&mut doc, "div", &[("contenteditable", "true")]);
    let readonly_div = create(&mut doc, "div", &[]);
    let custom = create(&mut doc, "x-widget", &[]);
    let checked = create(&mut doc, "input", &[("type", "checkbox"), ("checked", "")]);
    let open_details = create(&mut doc, "details", &[("open", "")]);
    for node in [
        link,
        required,
        optional,
        disabled,
        enabled,
        editable,
        readonly_div,
        custom,
        checked,
        open_details,
    ] {
        doc.append_child(body, node);
    }
    let m = |doc: &Document, node, sel| matches_selector(doc, node, sel);
    assert_eq!(m(&doc, link, ":link"), Ok(true));
    assert_eq!(m(&doc, link, ":any-link"), Ok(true));
    assert_eq!(m(&doc, required, ":required"), Ok(true));
    assert_eq!(m(&doc, required, ":optional"), Ok(false));
    assert_eq!(m(&doc, required, ":invalid"), Ok(true));
    assert_eq!(m(&doc, required, ":placeholder-shown"), Ok(true));
    assert_eq!(m(&doc, required, ":read-write"), Ok(true));
    assert_eq!(m(&doc, readonly_div, ":read-only"), Ok(true));
    assert_eq!(m(&doc, readonly_div, ":read-write"), Ok(false));
    assert_eq!(m(&doc, editable, ":read-write"), Ok(true));
    assert_eq!(m(&doc, disabled, ":disabled"), Ok(true));
    assert_eq!(m(&doc, disabled, ":enabled"), Ok(false));
    assert_eq!(m(&doc, enabled, ":enabled"), Ok(true));
    assert_eq!(m(&doc, enabled, ":disabled"), Ok(false));
    assert_eq!(m(&doc, custom, ":defined"), Ok(false));
    assert_eq!(m(&doc, body, ":defined"), Ok(true));
    assert_eq!(m(&doc, optional, ":required"), Ok(false));
    assert_eq!(m(&doc, optional, ":valid"), Ok(true));
    assert_eq!(m(&doc, optional, ":placeholder-shown"), Ok(false));
    assert_eq!(m(&doc, checked, ":checked"), Ok(true));
    assert_eq!(m(&doc, open_details, ":open"), Ok(true));

    let dynamic = [
        (":hover", ElementState::HOVER),
        (":active", ElementState::ACTIVE),
        (":focus", ElementState::FOCUS),
        (":focus-within", ElementState::FOCUS_WITHIN),
        (":focus-visible", ElementState::FOCUSRING),
        (":target", ElementState::URLTARGET),
        (":indeterminate", ElementState::INDETERMINATE),
        (":in-range", ElementState::INRANGE),
        (":out-of-range", ElementState::OUTOFRANGE),
        (":fullscreen", ElementState::FULLSCREEN),
        (":modal", ElementState::MODAL),
        (":popover-open", ElementState::POPOVER_OPEN),
        (":user-valid", ElementState::USER_VALID),
        (":user-invalid", ElementState::USER_INVALID),
        (":default", ElementState::DEFAULT),
    ];
    for (selector, state) in dynamic {
        assert_eq!(
            m(&doc, readonly_div, selector),
            Ok(false),
            "{selector} initially off"
        );
        assert!(doc.set_element_state(readonly_div, state, true));
        assert_eq!(
            m(&doc, readonly_div, selector),
            Ok(true),
            "{selector} enabled"
        );
        assert!(doc.set_element_state(readonly_div, state, false));
        assert_eq!(
            m(&doc, readonly_div, selector),
            Ok(false),
            "{selector} disabled"
        );
    }
    assert_eq!(m(&doc, link, ":visited"), Ok(false));
    assert!(doc.set_element_state(link, ElementState::VISITED, true));
    assert_eq!(m(&doc, link, ":visited"), Ok(true));
    assert_eq!(m(&doc, link, ":any-link"), Ok(true));
    assert!(doc.set_element_state(link, ElementState::VISITED, false));
    assert_eq!(m(&doc, link, ":visited"), Ok(false));
}

#[test]
fn dir_and_lang_pseudo_classes_cross_shadow_boundaries() {
    let mut doc = Document::new();
    let host = create(&mut doc, "div", &[("dir", "rtl"), ("lang", "en-US")]);
    doc.append_child(doc.root(), host);
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let inner = create(&mut doc, "span", &[]);
    doc.append_child(shadow, inner);
    let ltr = create(&mut doc, "span", &[("dir", "ltr")]);
    doc.append_child(shadow, ltr);
    let plain = create(&mut doc, "span", &[]);
    doc.append_child(doc.root(), plain);
    assert_eq!(matches_selector(&doc, inner, ":dir(rtl)"), Ok(true));
    assert_eq!(matches_selector(&doc, inner, ":dir(ltr)"), Ok(false));
    assert_eq!(matches_selector(&doc, inner, ":lang(en)"), Ok(true));
    assert_eq!(matches_selector(&doc, inner, ":lang(english)"), Ok(false));
    assert_eq!(matches_selector(&doc, ltr, ":dir(ltr)"), Ok(true));
    assert_eq!(matches_selector(&doc, ltr, ":dir(rtl)"), Ok(false));
    assert_eq!(matches_selector(&doc, plain, ":dir(ltr)"), Ok(true));
}

#[test]
fn presentational_hints_are_safe_and_element_scoped() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body", &[]);
    doc.append_child(doc.root(), body);
    let wide_div = create(&mut doc, "div", &[("width", "100")]);
    let injected = create(&mut doc, "table", &[("bgcolor", "red;display:none")]);
    let rtl_div = create(&mut doc, "div", &[("dir", "rtl")]);
    let justify_div = create(&mut doc, "div", &[("align", "justify")]);
    let img = create(&mut doc, "img", &[("width", "120"), ("height", "50%")]);
    for node in [wide_div, injected, rtl_div, justify_div, img] {
        doc.append_child(body, node);
    }
    doc.resolve_styles();
    assert!(matches!(
        computed_style(&doc, wide_div)
            .expect("div style")
            .get_position()
            .width,
        Size::Auto
    ));
    assert_eq!(
        computed_style(&doc, injected)
            .expect("table style")
            .get_box()
            .display,
        Display::Table
    );
    assert_eq!(
        *computed_style(&doc, rtl_div)
            .expect("rtl style")
            .get_inherited_box()
            .get_direction(),
        DirectionProperty::Rtl
    );
    assert_eq!(
        *computed_style(&doc, justify_div)
            .expect("align style")
            .get_text_align(),
        TextAlign::Justify
    );
    let img_style = computed_style(&doc, img).expect("img style");
    let pos = img_style.get_position();
    match pos.width {
        Size::LengthPercentage(ref lp) => match lp.0.unpack() {
            Unpacked::Length(length) => assert!((length.px() - 120.0).abs() < 0.01),
            other => panic!("unexpected width {other:?}"),
        },
        ref other => panic!("unexpected width {other:?}"),
    }
    match pos.height {
        Size::LengthPercentage(ref lp) => match lp.0.unpack() {
            Unpacked::Percentage(percentage) => {
                assert!((percentage.0 - 0.5).abs() < 0.01)
            }
            other => panic!("unexpected height {other:?}"),
        },
        ref other => panic!("unexpected height {other:?}"),
    }
}

#[test]
fn linked_stylesheet_lifecycle_and_font_face_collection() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body", &[]);
    doc.append_child(doc.root(), body);
    let p = create(&mut doc, "p", &[]);
    doc.append_child(body, p);
    let link = create(&mut doc, "link", &[]);
    doc.append_child(doc.root(), link);
    doc.add_linked_stylesheet(
        link,
        "@font-face { font-family: X; src: url(x.woff2); } p { color: red; }",
        Some("screen"),
    );
    assert_eq!(doc.collect_font_face_rules().len(), 1);
    assert_eq!(doc.author_stylesheet_media(0), Some("screen"));
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, p).expect("p style").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
    assert!(doc.remove_stylesheet_for_node(link));
    doc.resolve_styles();
    assert_ne!(
        *computed_style(&doc, p).expect("p style").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
    assert!(doc.collect_font_face_rules().is_empty());
}

#[test]
fn a_linked_media_change_keeps_the_parsed_rules_and_the_cascade_order() {
    let red = AbsoluteColor::srgb_legacy(255, 0, 0, 1.0);
    let blue = AbsoluteColor::srgb_legacy(0, 0, 255, 1.0);
    let mut doc = Document::new();
    let body = create(&mut doc, "body", &[]);
    doc.append_child(doc.root(), body);
    let p = create(&mut doc, "p", &[]);
    let first = create(&mut doc, "link", &[]);
    let second = create(&mut doc, "link", &[]);
    for child in [p, first, second] {
        doc.append_child(body, child);
    }
    doc.add_linked_stylesheet(first, "p { color: red; }", Some("print"));
    doc.add_linked_stylesheet(second, "p { color: blue; }", Some("print"));
    doc.resolve_styles();
    let color = |doc: &mut Document| {
        doc.resolve_styles();
        *computed_style(doc, p).expect("p style").get_color()
    };
    let rules = |doc: &Document| {
        let sheet = doc.author_stylesheets().next().expect("first sheet");
        let guard = doc.shared_lock().read();
        let rules = sheet.contents.read_with(&guard).rules.clone();
        rules
    };
    let parsed = rules(&doc);

    assert!(doc.set_linked_stylesheet_media(first, Some("all")));
    assert_eq!(color(&mut doc), red);
    assert_eq!(doc.author_stylesheet_media(0), Some("all"));
    assert!(
        ServoArc::ptr_eq(&parsed, &rules(&doc)),
        "nothing was parsed again"
    );

    assert!(doc.set_linked_stylesheet_media(second, None));
    assert_eq!(color(&mut doc), blue);
    assert!(doc.set_linked_stylesheet_media(first, None));
    assert_eq!(
        color(&mut doc),
        blue,
        "the first link stays before the second"
    );
    assert!(doc.set_linked_stylesheet_media(second, Some("print")));
    assert_eq!(color(&mut doc), red);

    assert!(doc.remove_stylesheet_for_node(first));
    assert!(!doc.set_linked_stylesheet_media(first, None));
    doc.resolve_styles();
    assert!(parsed.is_unique(), "a removed link frees its rules");
}

fn list_doc(css: &str) -> (Document, NodeId, Vec<NodeId>) {
    let mut doc = Document::new();
    let html = create(&mut doc, "html", &[]);
    let body = create(&mut doc, "body", &[]);
    let list = create(&mut doc, "ul", &[]);
    doc.append_child(doc.root(), html);
    doc.append_child(html, body);
    doc.append_child(body, list);
    let mut items = Vec::new();
    for _ in 0..60 {
        let item = create(&mut doc, "li", &[]);
        doc.append_child(list, item);
        items.push(item);
    }
    doc.add_author_stylesheet(css);
    (doc, body, items)
}

fn set_class(doc: &mut Document, node: NodeId, class: &str) {
    let name = LocalName::from("class");
    doc.set_attr(node, name, NamespaceId::None, None, class);
}

fn marker_probes(doc: &mut Document) -> u32 {
    super::MARKER_PROBES.with(|count| count.set(0));
    doc.resolve_styles();
    super::MARKER_PROBES.with(|count| count.get())
}

#[test]
fn a_full_restyle_leaves_no_style_flag_behind() {
    use crate::{NODE_STYLE_DESCENDANT_DIRTY, NODE_STYLE_DIRTY, NODE_STYLE_SUBTREE_DIRTY};
    let (mut doc, body, items) = list_doc("li{color:red}");
    let host = create(&mut doc, "div", &[]);
    doc.append_child(body, host);
    let shadow = doc.attach_shadow(host, ShadowRootMode::Open);
    let shadow = shadow.expect("shadow root");
    let outer = create(&mut doc, "div", &[]);
    doc.append_child(shadow, outer);
    let inner = create(&mut doc, "p", &[]);
    doc.append_child(outer, inner);
    doc.resolve_styles();
    doc.add_author_stylesheet("li{color:lime} div{color:blue}");
    doc.resolve_styles();
    let list = doc.links(items[0]).and_then(|links| links.parent);
    let list = list.expect("list");
    let bits = NODE_STYLE_DIRTY | NODE_STYLE_DESCENDANT_DIRTY | NODE_STYLE_SUBTREE_DIRTY;
    for node in [doc.root(), body, list, host, shadow, outer, inner] {
        let flags = doc.links(node).expect("live node").flags();
        assert_eq!(flags & bits, 0, "{node:?}");
    }
}

#[test]
fn a_first_pass_lists_no_replaced_styles() {
    let (mut doc, body, items) = list_doc("li{color:red} li.on{color:lime}");
    doc.keep_replaced_styles();
    doc.resolve_styles();
    let (first, all_new) = doc.take_replaced_styles();
    assert!(first.is_empty(), "the first pass lists no element");
    assert!(all_new, "every element is new");
    set_class(&mut doc, items[0], "on");
    doc.resolve_styles();
    let (changed, all_new) = doc.take_replaced_styles();
    assert!(!all_new);
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].0, items[0]);
    assert!(changed[0].1.get_primary().is_some(), "with its old style");
    let fresh = create(&mut doc, "li", &[]);
    doc.append_child(body, fresh);
    doc.resolve_styles();
    let (inserted, all_new) = doc.take_replaced_styles();
    assert!(!all_new);
    let entry = inserted.iter().find(|(node, _)| *node == fresh);
    let (_, old) = entry.expect("the insert is listed");
    assert!(old.get_primary().is_none(), "an insert has none");
}

#[test]
fn replaced_styles_keep_only_visible_changes() {
    let (mut doc, body, items) = list_doc("li{color:red} li.on{color:red}");
    doc.keep_replaced_styles();
    doc.resolve_styles();
    let (first, all_new) = doc.take_replaced_styles();
    assert!(first.is_empty(), "the first pass lists no element");
    assert!(all_new, "every element is new");
    set_class(&mut doc, items[0], "on");
    doc.resolve_styles();
    let (same, all_new) = doc.take_replaced_styles();
    assert!(!all_new);
    assert!(same.is_empty(), "equal styles store no entry");
    doc.add_author_stylesheet("li.on{color:lime}");
    doc.resolve_styles();
    let (color, _) = doc.take_replaced_styles();
    assert_eq!(color.len(), 1);
    assert_eq!(color[0].0, items[0]);
    doc.add_author_stylesheet("li.on::before{content:'x';color:red}");
    doc.resolve_styles();
    let (pseudo, _) = doc.take_replaced_styles();
    assert_eq!(pseudo.len(), 1);
    assert_eq!(pseudo[0].0, items[0]);
    doc.add_author_stylesheet("li.on{--x:1}");
    doc.resolve_styles();
    let (custom, _) = doc.take_replaced_styles();
    assert_eq!(custom.len(), 1);
    assert_eq!(custom[0].0, items[0]);
    let fresh = create(&mut doc, "li", &[]);
    doc.append_child(body, fresh);
    doc.resolve_styles();
    let (inserted, all_new) = doc.take_replaced_styles();
    assert!(!all_new);
    let (_, old) = inserted
        .iter()
        .find(|(node, _)| *node == fresh)
        .expect("the insert is listed");
    assert!(old.get_primary().is_none(), "an insert has none");
}

#[test]
fn a_page_without_marker_rules_probes_no_marker() {
    let (mut doc, body, items) = list_doc("li.on{color:red} li::before{content:'x'}");
    let host = create(&mut doc, "div", &[]);
    doc.append_child(body, host);
    let shadow = doc.attach_shadow(host, ShadowRootMode::Open);
    let shadow = shadow.expect("shadow root");
    let slot = create(&mut doc, "slot", &[]);
    doc.append_child(shadow, slot);
    for _ in 0..3 {
        let item = create(&mut doc, "li", &[]);
        doc.append_child(host, item);
    }
    doc.add_shadow_stylesheet(shadow, "p::before{content:'x'}");
    assert_eq!(marker_probes(&mut doc), 0, "first style");
    set_class(&mut doc, items[30], "on");
    assert_eq!(marker_probes(&mut doc), 0, "restyled item");
    doc.add_shadow_stylesheet(shadow, "::slotted(li)::marker{color:red}");
    assert_eq!(
        marker_probes(&mut doc),
        3,
        "a rule in a shadow tree counts for the items in its slot"
    );
}

#[test]
fn a_restyle_probes_only_the_markers_of_restyled_items() {
    let css = "li::marker{color:red} li.on::marker{color:lime} li.wide{width:9px}";
    let (mut doc, body, items) = list_doc(css);
    let other = create(&mut doc, "p", &[]);
    doc.append_child(body, other);
    assert_eq!(marker_probes(&mut doc), 60);
    set_class(&mut doc, items[30], "on");
    assert_eq!(marker_probes(&mut doc), 1);
    assert_eq!(doc.restyled_markers(), [(items[30], Damage::PAINT)]);
    set_class(&mut doc, items[30], "on wide");
    assert_eq!(marker_probes(&mut doc), 1);
    assert!(doc.restyled_markers().is_empty(), "the marker is the same");
    set_class(&mut doc, other, "on");
    assert_eq!(marker_probes(&mut doc), 0, "no item is restyled");

    super::MARKER_PROBES.with(|count| count.set(0));
    for &item in &items {
        let style = doc.probe_pseudo_style(item, PseudoElement::Marker);
        assert!(style.is_some());
    }
    assert_eq!(super::MARKER_PROBES.with(|count| count.get()), 0);
}

#[test]
fn a_marker_change_asks_only_for_the_work_it_needs() {
    let css = "li.color::marker{color:red} li.size::marker{font-size:40px} \
                   li.both,li.both::marker{color:red} \
                   li.text::marker{content:'x'} li.none::marker{content:none}";
    let (mut doc, _, items) = list_doc(css);
    doc.resolve_styles();
    let repaint = Damage::PAINT;
    let relayout = Damage::LAYOUT | Damage::PAINT;
    let rebuild = Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT;
    for (class, expected) in [
        ("color", repaint),
        ("", repaint),
        ("both", repaint),
        ("", repaint),
        ("size", relayout),
        ("color", relayout),
        ("text", rebuild),
        ("none", rebuild),
        ("", rebuild),
    ] {
        let _ = doc.take_damage();
        doc.clear_all_layout_dirty();
        set_class(&mut doc, items[30], class);
        doc.resolve_styles();
        let changed = doc.restyled_markers();
        assert_eq!(changed, [(items[30], expected)], "class {class:?}");
        assert_eq!(doc.damage(), expected, "class {class:?}");
        let is_dirty = doc.is_layout_dirty(items[30]);
        assert_eq!(is_dirty, expected != repaint, "class {class:?}");
        assert!(!doc.is_layout_dirty(items[31]), "class {class:?}");
    }
}

#[test]
fn a_marker_follows_a_root_font_size_that_its_item_ignores() {
    let (mut doc, body, items) = list_doc("body{font-size:16px} li::marker{font-size:2rem}");
    let link = create(&mut doc, "link", &[]);
    doc.append_child(body, link);
    doc.add_linked_stylesheet(link, "html{font-size:30px}", None);
    doc.resolve_styles();
    let size = |doc: &Document| {
        let style = doc.probe_pseudo_style(items[0], PseudoElement::Marker);
        let style = style.expect("marker style");
        style.get_font().font_size.computed_size().px()
    };
    assert_eq!(size(&doc), 60.0);
    assert!(doc.remove_stylesheet_for_node(link));
    doc.resolve_styles();
    assert_eq!(size(&doc), 32.0);
    assert_eq!(doc.restyled_markers().len(), items.len());
}

#[test]
fn svg_and_mathml_names_match_case_insensitively_in_html_documents() {
    let mut doc = Document::new();
    let svg = doc.create_element(LocalName::from("svg"), NamespaceId::Svg, None);
    let grad = doc.create_element(LocalName::from("linearGradient"), NamespaceId::Svg, None);
    doc.set_attr(
        grad,
        LocalName::from("viewBox"),
        NamespaceId::None,
        None,
        "0 0 10 10",
    );
    doc.append_child(doc.root(), svg);
    doc.append_child(svg, grad);
    assert_eq!(matches_selector(&doc, grad, "lineargradient"), Ok(true));
    assert_eq!(matches_selector(&doc, grad, "linearGradient"), Ok(true));
    assert_eq!(
        matches_selector(&doc, grad, "[viewBox=\"0 0 10 10\"]"),
        Ok(true)
    );
    assert_eq!(
        matches_selector(&doc, grad, "[viewbox=\"0 0 10 10\"]"),
        Ok(true)
    );
    assert_eq!(matches_selector(&doc, grad, "[VIEWBOX]"), Ok(true));

    let mut xml = Document::new();
    xml.set_xml(true);
    let xsvg = xml.create_element(LocalName::from("svg"), NamespaceId::Svg, None);
    let xgrad = xml.create_element(LocalName::from("linearGradient"), NamespaceId::Svg, None);
    xml.append_child(xml.root(), xsvg);
    xml.append_child(xsvg, xgrad);
    assert_eq!(matches_selector(&xml, xgrad, "lineargradient"), Ok(false));
    assert_eq!(matches_selector(&xml, xgrad, "linearGradient"), Ok(true));
}

#[test]
fn incremental_leaf_class_and_style_match_full_restyle() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body", &[]);
    let leaf = create(&mut doc, "div", &[("id", "leaf")]);
    let clean = create(&mut doc, "span", &[]);
    doc.append_child(doc.root(), body);
    doc.append_child(body, leaf);
    doc.append_child(body, clean);
    doc.add_author_stylesheet(".hot { color: red; } div { display: block; }");
    doc.resolve_styles();
    assert!(!doc.full_restyle_needed);
    assert_ne!(
        *computed_style(&doc, leaf).expect("leaf").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );

    doc.set_attr(
        leaf,
        LocalName::from("class"),
        NamespaceId::None,
        None,
        "hot",
    );
    doc.resolve_styles();
    let color = *computed_style(&doc, leaf).expect("leaf").get_color();
    assert_eq!(color, AbsoluteColor::srgb_legacy(255, 0, 0, 1.0));
    assert_eq!(
        computed_style(&doc, leaf).expect("leaf").get_box().display,
        Display::Block
    );
    let mut fresh = Document::new();
    let fresh_body = create(&mut fresh, "body", &[]);
    let fresh_leaf = create(&mut fresh, "div", &[("id", "leaf"), ("class", "hot")]);
    let fresh_clean = create(&mut fresh, "span", &[]);
    fresh.append_child(fresh.root(), fresh_body);
    fresh.append_child(fresh_body, fresh_leaf);
    fresh.append_child(fresh_body, fresh_clean);
    fresh.add_author_stylesheet(".hot { color: red; } div { display: block; }");
    fresh.resolve_styles();
    assert_eq!(
        color,
        *computed_style(&fresh, fresh_leaf)
            .expect("fresh leaf")
            .get_color()
    );

    doc.set_attr(
        leaf,
        LocalName::from("style"),
        NamespaceId::None,
        None,
        "color: green",
    );
    doc.resolve_styles();
    let style_color = *computed_style(&doc, leaf).expect("leaf").get_color();
    assert_eq!(style_color, AbsoluteColor::srgb_legacy(0, 128, 0, 1.0));
    fresh.set_attr(
        fresh_leaf,
        LocalName::from("style"),
        NamespaceId::None,
        None,
        "color: green",
    );
    fresh.resolve_styles();
    assert_eq!(
        style_color,
        *computed_style(&fresh, fresh_leaf)
            .expect("fresh leaf")
            .get_color()
    );
}

#[test]
fn incremental_sibling_updates_match_adjacent_and_general_combinators() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body", &[]);
    let first = create(&mut doc, "p", &[("class", "x")]);
    let second = create(&mut doc, "p", &[("class", "b")]);
    let third = create(&mut doc, "p", &[("class", "c")]);
    doc.append_child(doc.root(), body);
    doc.append_child(body, first);
    doc.append_child(body, second);
    doc.append_child(body, third);
    let css = ".a + .b { color: red; } .a ~ .c { color: green; }";
    doc.add_author_stylesheet(css);
    doc.resolve_styles();
    assert_ne!(
        *computed_style(&doc, second).expect("second").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );

    doc.set_attr(
        first,
        LocalName::from("class"),
        NamespaceId::None,
        None,
        "a",
    );
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, second).expect("second").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
    assert_eq!(
        *computed_style(&doc, third).expect("third").get_color(),
        AbsoluteColor::srgb_legacy(0, 128, 0, 1.0)
    );
    let mut fresh = Document::new();
    let fresh_body = create(&mut fresh, "body", &[]);
    let fresh_first = create(&mut fresh, "p", &[("class", "a")]);
    let fresh_second = create(&mut fresh, "p", &[("class", "b")]);
    let fresh_third = create(&mut fresh, "p", &[("class", "c")]);
    fresh.append_child(fresh.root(), fresh_body);
    fresh.append_child(fresh_body, fresh_first);
    fresh.append_child(fresh_body, fresh_second);
    fresh.append_child(fresh_body, fresh_third);
    fresh.add_author_stylesheet(css);
    fresh.resolve_styles();
    assert_eq!(
        *computed_style(&doc, second).expect("second").get_color(),
        *computed_style(&fresh, fresh_second)
            .expect("fresh second")
            .get_color()
    );
    assert_eq!(
        *computed_style(&doc, third).expect("third").get_color(),
        *computed_style(&fresh, fresh_third)
            .expect("fresh third")
            .get_color()
    );

    doc.set_attr(
        first,
        LocalName::from("class"),
        NamespaceId::None,
        None,
        "z",
    );
    doc.resolve_styles();
    assert_ne!(
        *computed_style(&doc, second).expect("second").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
    assert_ne!(
        *computed_style(&doc, third).expect("third").get_color(),
        AbsoluteColor::srgb_legacy(0, 128, 0, 1.0)
    );
}

#[test]
fn incremental_child_list_changes_update_empty_and_nth_child() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body", &[]);
    let box_el = create(&mut doc, "div", &[("class", "box")]);
    let child = create(&mut doc, "span", &[]);
    doc.append_child(doc.root(), body);
    doc.append_child(body, box_el);
    doc.append_child(box_el, child);
    let css = ".box:empty { display: none; } .box > span:nth-child(2) { color: red; }";
    doc.add_author_stylesheet(css);
    doc.resolve_styles();
    assert_ne!(
        computed_style(&doc, box_el).expect("box").get_box().display,
        Display::None
    );

    let second = create(&mut doc, "span", &[]);
    doc.append_child(box_el, second);
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, second).expect("second").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );

    doc.remove_node(child);
    doc.remove_node(second);
    doc.resolve_styles();
    assert_eq!(
        computed_style(&doc, box_el).expect("box").get_box().display,
        Display::None
    );
}

#[test]
fn template_contents_do_not_match_root_selector() {
    let mut doc = Document::new();
    let template = create(&mut doc, "template", &[]);
    let contents = doc.create_node(NodeKind::Document);
    doc.element_mut(template)
        .expect("template element")
        .ensure_rare()
        .template_contents = Some(contents);
    let inside = create(&mut doc, "div", &[]);
    doc.append_child(contents, inside);
    doc.append_child(doc.root(), template);
    let top = create(&mut doc, "div", &[]);
    doc.append_child(doc.root(), top);
    assert_eq!(matches_selector(&doc, inside, ":root"), Ok(false));
    assert_eq!(matches_selector(&doc, top, ":root"), Ok(true));
}

#[test]
fn incremental_slotted_light_dom_restyle() {
    let mut doc = Document::new();
    let host = create(&mut doc, "div", &[]);
    doc.append_child(doc.root(), host);
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let slot = create(&mut doc, "slot", &[]);
    doc.append_child(shadow, slot);
    let slotted = create(&mut doc, "span", &[]);
    doc.append_child(host, slotted);
    doc.add_shadow_stylesheet(shadow, "::slotted(.hot) { color: rgb(255, 0, 0); }");
    doc.resolve_styles();
    assert_ne!(
        *computed_style(&doc, slotted).expect("slotted").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
    doc.set_attr(
        slotted,
        LocalName::from("class"),
        NamespaceId::None,
        None,
        "hot",
    );
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, slotted).expect("slotted").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
}

#[test]
fn incremental_has_selector_invalidates_preceding_and_ancestor_following_siblings() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body", &[]);
    let first = create(&mut doc, "p", &[("class", "a")]);
    let second = create(&mut doc, "p", &[("class", "x")]);
    let wrap = create(&mut doc, "div", &[("class", "wrap")]);
    let inner = create(&mut doc, "span", &[("class", "x")]);
    let target = create(&mut doc, "p", &[("class", "target")]);
    doc.append_child(doc.root(), body);
    for node in [first, second, wrap, target] {
        doc.append_child(body, node);
    }
    doc.append_child(wrap, inner);
    doc.add_author_stylesheet(
        ".a:has(+ .b) { color: rgb(255, 0, 0); } \
             .wrap:has(.flag) ~ .target { color: rgb(0, 128, 0); }",
    );
    doc.resolve_styles();
    assert_ne!(
        *computed_style(&doc, first).expect("first").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
    doc.set_attr(
        second,
        LocalName::from("class"),
        NamespaceId::None,
        None,
        "b",
    );
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, first).expect("first").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
    assert_ne!(
        *computed_style(&doc, target).expect("target").get_color(),
        AbsoluteColor::srgb_legacy(0, 128, 0, 1.0)
    );
    doc.set_attr(
        inner,
        LocalName::from("class"),
        NamespaceId::None,
        None,
        "flag",
    );
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, target).expect("target").get_color(),
        AbsoluteColor::srgb_legacy(0, 128, 0, 1.0)
    );
}

#[test]
fn shadow_media_query_reevaluates_on_viewport_change() {
    let mut doc = Document::new();
    let host = create(&mut doc, "div", &[]);
    doc.append_child(doc.root(), host);
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let span = create(&mut doc, "span", &[]);
    doc.append_child(shadow, span);
    doc.add_shadow_stylesheet(
        shadow,
        "@media (min-width: 1000px) { span { display: block; } }",
    );
    doc.resolve_styles();
    assert_ne!(
        computed_style(&doc, span).expect("span").get_box().display,
        Display::Block
    );
    doc.set_viewport(Viewport {
        width: 1200.0,
        height: 800.0,
        hidpi_scale: 1.0,
    });
    doc.resolve_styles();
    assert_eq!(
        computed_style(&doc, span).expect("span").get_box().display,
        Display::Block
    );
}

#[test]
fn dynamic_element_state_survives_attribute_mutations() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body", &[]);
    doc.append_child(doc.root(), body);
    let div = create(&mut doc, "div", &[]);
    doc.append_child(body, div);
    assert!(doc.set_element_state(div, ElementState::CHECKED, true));
    doc.set_attr(div, LocalName::from("class"), NamespaceId::None, None, "x");
    assert!(doc
        .element(div)
        .expect("div")
        .state()
        .contains(ElementState::CHECKED));
    assert_eq!(matches_selector(&doc, div, ":checked"), Ok(true));

    let link = create(&mut doc, "a", &[("href", "/x")]);
    doc.append_child(body, link);
    assert!(doc.set_element_state(link, ElementState::VISITED, true));
    doc.set_attr(link, LocalName::from("class"), NamespaceId::None, None, "y");
    assert_eq!(matches_selector(&doc, link, ":visited"), Ok(true));
}

#[test]
fn reactive_style_text_moves_and_tree_order() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body", &[]);
    let p = create(&mut doc, "p", &[]);
    doc.append_child(doc.root(), body);
    doc.append_child(body, p);
    let style = create(&mut doc, "style", &[]);
    let text = doc.create_text("p { color: rgb(255, 0, 0); }");
    doc.append_child(style, text);
    doc.append_child(doc.root(), style);
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, p).expect("p").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
    let epoch = doc.style_text_epoch();
    assert!(doc.set_text(text, "p { color: rgb(0, 0, 255); }"));
    assert!(doc.style_text_epoch() > epoch);
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, p).expect("p").get_color(),
        AbsoluteColor::srgb_legacy(0, 0, 255, 1.0)
    );
    assert!(doc.append_text_in_place(text, " p { display: block; }"));
    doc.resolve_styles();
    assert_eq!(
        computed_style(&doc, p).expect("p").get_box().display,
        Display::Block
    );
    doc.detach_node(style);
    doc.resolve_styles();
    assert_ne!(
        *computed_style(&doc, p).expect("p").get_color(),
        AbsoluteColor::srgb_legacy(0, 0, 255, 1.0)
    );
    doc.append_child(doc.root(), style);
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, p).expect("p").get_color(),
        AbsoluteColor::srgb_legacy(0, 0, 255, 1.0)
    );

    let wrapper = create(&mut doc, "div", &[]);
    let nested_style = create(&mut doc, "style", &[]);
    let nested_text = doc.create_text("p { color: rgb(0, 128, 0); }");
    doc.append_child(nested_style, nested_text);
    doc.append_child(wrapper, nested_style);
    doc.append_child(doc.root(), wrapper);
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, p).expect("p").get_color(),
        AbsoluteColor::srgb_legacy(0, 128, 0, 1.0)
    );
    doc.detach_node(wrapper);
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, p).expect("p").get_color(),
        AbsoluteColor::srgb_legacy(0, 0, 255, 1.0)
    );

    let mut shadow_doc = Document::new();
    let host = create(&mut shadow_doc, "div", &[]);
    shadow_doc.append_child(shadow_doc.root(), host);
    let shadow = shadow_doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let span = create(&mut shadow_doc, "span", &[]);
    let first = create(&mut shadow_doc, "style", &[]);
    let first_text = shadow_doc.create_text("span { color: rgb(255, 0, 0); }");
    shadow_doc.append_child(first, first_text);
    let second = create(&mut shadow_doc, "style", &[]);
    let second_text = shadow_doc.create_text("span { color: rgb(0, 0, 255); }");
    shadow_doc.append_child(second, second_text);
    shadow_doc.append_child(shadow, span);
    shadow_doc.append_child(shadow, first);
    shadow_doc.append_child(shadow, second);
    shadow_doc.resolve_styles();
    assert_eq!(
        *computed_style(&shadow_doc, span).expect("span").get_color(),
        AbsoluteColor::srgb_legacy(0, 0, 255, 1.0)
    );
    shadow_doc.set_text(first_text, "span { color: rgb(0, 128, 0); }");
    shadow_doc.resolve_styles();
    assert_eq!(
        *computed_style(&shadow_doc, span).expect("span").get_color(),
        AbsoluteColor::srgb_legacy(0, 0, 255, 1.0)
    );

    let mut linked_doc = Document::new();
    let body = create(&mut linked_doc, "body", &[]);
    let p = create(&mut linked_doc, "p", &[]);
    linked_doc.append_child(linked_doc.root(), body);
    linked_doc.append_child(body, p);
    let link = create(&mut linked_doc, "link", &[]);
    let style = create(&mut linked_doc, "style", &[]);
    let text = linked_doc.create_text("p { color: rgb(255, 0, 0); }");
    linked_doc.append_child(style, text);
    linked_doc.append_child(linked_doc.root(), link);
    linked_doc.append_child(linked_doc.root(), style);
    linked_doc.resolve_styles();
    linked_doc.add_linked_stylesheet(link, "p { color: rgb(0, 0, 255); }", None);
    linked_doc.resolve_styles();
    assert_eq!(
        *computed_style(&linked_doc, p).expect("p").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
}

#[test]
fn exportparts_comma_list_translates_outer_parts() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body", &[]);
    doc.append_child(doc.root(), body);
    let outer = create(&mut doc, "div", &[]);
    doc.append_child(body, outer);
    let shadow1 = doc
        .attach_shadow(outer, ShadowRootMode::Open)
        .expect("outer shadow");
    let inner_host = create(&mut doc, "div", &[("exportparts", "bad:, :x, inner:outer")]);
    doc.append_child(shadow1, inner_host);
    let shadow2 = doc
        .attach_shadow(inner_host, ShadowRootMode::Open)
        .expect("inner shadow");
    let part = create(&mut doc, "span", &[("part", "inner")]);
    doc.append_child(shadow2, part);
    doc.add_author_stylesheet("::part(outer) { color: rgb(255, 0, 0); }");
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, part).expect("part").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
}

#[test]
fn dir_auto_and_presentational_hints_are_safe() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body", &[]);
    doc.append_child(doc.root(), body);
    let rtl = create(&mut doc, "div", &[("dir", "auto")]);
    let rtl_text = doc.create_text("שלום");
    doc.append_child(rtl, rtl_text);
    let ltr = create(&mut doc, "div", &[("dir", "auto")]);
    let ltr_text = doc.create_text("hello");
    doc.append_child(ltr, ltr_text);
    let numeric = create(&mut doc, "div", &[("dir", "auto")]);
    let numeric_text = doc.create_text("12345");
    doc.append_child(numeric, numeric_text);
    for node in [rtl, ltr, numeric] {
        doc.append_child(body, node);
    }
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, rtl)
            .expect("rtl")
            .get_inherited_box()
            .get_direction(),
        DirectionProperty::Rtl
    );
    assert_eq!(
        *computed_style(&doc, ltr)
            .expect("ltr")
            .get_inherited_box()
            .get_direction(),
        DirectionProperty::Ltr
    );
    assert_eq!(
        *computed_style(&doc, numeric)
            .expect("numeric")
            .get_inherited_box()
            .get_direction(),
        DirectionProperty::Ltr
    );
    assert_eq!(matches_selector(&doc, rtl, ":dir(rtl)"), Ok(true));

    let font = create(
        &mut doc,
        "font",
        &[
            ("face", "Arial, sans-serif"),
            ("size", "4"),
            ("color", "rebeccapurple"),
        ],
    );
    let bad_font = create(
        &mut doc,
        "font",
        &[
            ("face", "Arial; color: red"),
            ("size", "big"),
            ("color", "rgb(1, 2, 3)"),
        ],
    );
    let table = create(
        &mut doc,
        "table",
        &[
            ("border", "2"),
            ("cellspacing", "5"),
            ("cellpadding", "7"),
            ("align", "center"),
            ("bgcolor", "#abc"),
        ],
    );
    let cell = create(&mut doc, "td", &[]);
    doc.append_child(table, cell);
    let bad_color = create(&mut doc, "table", &[("bgcolor", "rgb(1, 2, 3)")]);
    let font_css = hint_css_for(&doc, font).expect("font hints");
    assert!(
        font_css.contains("font-family:Arial, sans-serif;"),
        "{font_css}"
    );
    assert!(font_css.contains("font-size:18px;"), "{font_css}");
    assert!(font_css.contains("color:rebeccapurple;"), "{font_css}");
    let bad_css = hint_css_for(&doc, bad_font).unwrap_or_default();
    assert!(!bad_css.contains("font-family:"), "{bad_css}");
    assert!(!bad_css.contains("font-size:"), "{bad_css}");
    assert!(!bad_css.contains("color:"), "{bad_css}");
    let table_css = hint_css_for(&doc, table).expect("table hints");
    assert!(table_css.contains("border:2px outset;"), "{table_css}");
    assert!(table_css.contains("border-spacing:5px;"), "{table_css}");
    assert!(table_css.contains("margin-left:auto;"), "{table_css}");
    assert!(table_css.contains("margin-right:auto;"), "{table_css}");
    assert!(table_css.contains("background-color:#abc;"), "{table_css}");
    let cell_css = hint_css_for(&doc, cell).expect("cell hints");
    assert!(cell_css.contains("padding:7px;"), "{cell_css}");
    assert!(!hint_css_for(&doc, bad_color)
        .unwrap_or_default()
        .contains("background-color:"));
}

#[test]
fn form_and_link_states_for_readwrite_validity_and_options() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body", &[]);
    doc.append_child(doc.root(), body);
    let text_input = create(&mut doc, "input", &[]);
    let textarea = create(&mut doc, "textarea", &[]);
    let checkbox = create(&mut doc, "input", &[("type", "checkbox")]);
    let radio = create(&mut doc, "input", &[("type", "radio")]);
    let range = create(&mut doc, "input", &[("type", "range")]);
    let hidden = create(&mut doc, "input", &[("type", "hidden")]);
    let file = create(&mut doc, "input", &[("type", "file")]);
    let button = create(&mut doc, "input", &[("type", "button")]);
    let submit = create(&mut doc, "input", &[("type", "submit")]);
    let reset = create(&mut doc, "input", &[("type", "reset")]);
    let image = create(&mut doc, "input", &[("type", "image")]);
    let color = create(&mut doc, "input", &[("type", "color")]);
    let req_checkbox = create(&mut doc, "input", &[("type", "checkbox"), ("required", "")]);
    let req_checked = create(
        &mut doc,
        "input",
        &[("type", "checkbox"), ("required", ""), ("checked", "")],
    );
    let req_radio = create(
        &mut doc,
        "input",
        &[("type", "radio"), ("required", ""), ("checked", "")],
    );
    let select = create(&mut doc, "select", &[("required", "")]);
    let opt1 = create(&mut doc, "option", &[("disabled", "")]);
    let opt2 = create(&mut doc, "option", &[]);
    doc.append_child(select, opt1);
    doc.append_child(select, opt2);
    let empty_select = create(&mut doc, "select", &[("required", "")]);
    let svg = doc.create_element(LocalName::from("svg"), NamespaceId::Svg, None);
    let svg_link = doc.create_element(LocalName::from("a"), NamespaceId::Svg, None);
    doc.set_attr(
        svg_link,
        LocalName::from("href"),
        NamespaceId::None,
        None,
        "/x",
    );
    doc.append_child(svg, svg_link);
    for node in [
        text_input,
        textarea,
        checkbox,
        radio,
        range,
        hidden,
        file,
        button,
        submit,
        reset,
        image,
        color,
        req_checkbox,
        req_checked,
        req_radio,
        select,
        empty_select,
        svg,
    ] {
        doc.append_child(body, node);
    }
    let m = |node, selector| matches_selector(&doc, node, selector);
    assert_eq!(m(text_input, ":read-write"), Ok(true));
    assert_eq!(m(textarea, ":read-write"), Ok(true));
    for node in [
        checkbox, radio, range, hidden, file, button, submit, reset, image, color,
    ] {
        assert_eq!(m(node, ":read-write"), Ok(false));
        assert_eq!(m(node, ":read-only"), Ok(true));
    }
    assert_eq!(m(req_checkbox, ":invalid"), Ok(true));
    assert_eq!(m(req_checkbox, ":valid"), Ok(false));
    assert_eq!(m(req_checked, ":valid"), Ok(true));
    assert_eq!(m(req_checked, ":invalid"), Ok(false));
    assert_eq!(m(req_radio, ":valid"), Ok(true));
    assert_eq!(m(select, ":valid"), Ok(true));
    assert_eq!(m(empty_select, ":invalid"), Ok(true));
    assert_eq!(m(opt1, ":checked"), Ok(false));
    assert_eq!(m(opt2, ":checked"), Ok(true));
    assert_eq!(m(svg_link, ":link"), Ok(true));
    assert_eq!(m(svg_link, ":any-link"), Ok(true));
}

#[test]
fn parsed_form_states_handle_required_textarea_selected_and_optgroup() {
    let mut doc = Document::from_html(
        "<!doctype html><html><body>\
             <select id=\"sel\" required><option id=\"o1\">a</option></select>\
             <textarea id=\"ta\" required placeholder=\"p\">hello</textarea>\
             <textarea id=\"ta2\" required placeholder=\"p\"></textarea>\
             <select id=\"s2\"><option id=\"s2a\">a</option>\
             <option id=\"s2b\" selected>b</option></select>\
             <select id=\"s3\"><optgroup id=\"g\" disabled>\
             <option id=\"s3a\">a</option></optgroup>\
             <option id=\"s3b\">b</option></select>\
             <select id=\"s4\"><option>a</option></select>\
             </body></html>",
    );
    let find = |doc: &Document, id: &str| {
        query_selector(doc, doc.root(), &format!("#{id}"))
            .expect("selector parses")
            .expect("element exists")
    };
    let sel = find(&doc, "sel");
    let o1 = find(&doc, "o1");
    let ta = find(&doc, "ta");
    let ta2 = find(&doc, "ta2");
    let s2a = find(&doc, "s2a");
    let s2b = find(&doc, "s2b");
    let g = find(&doc, "g");
    let s3a = find(&doc, "s3a");
    let s3b = find(&doc, "s3b");
    let s4 = find(&doc, "s4");
    assert_eq!(matches_selector(&doc, sel, ":valid"), Ok(true));
    assert_eq!(matches_selector(&doc, sel, ":invalid"), Ok(false));
    assert_eq!(matches_selector(&doc, o1, ":checked"), Ok(true));
    assert_eq!(matches_selector(&doc, ta, ":valid"), Ok(true));
    assert_eq!(matches_selector(&doc, ta, ":placeholder-shown"), Ok(false));
    assert_eq!(matches_selector(&doc, ta2, ":invalid"), Ok(true));
    assert_eq!(matches_selector(&doc, ta2, ":placeholder-shown"), Ok(true));
    assert_eq!(matches_selector(&doc, s2a, ":checked"), Ok(false));
    assert_eq!(matches_selector(&doc, s2b, ":checked"), Ok(true));
    assert_eq!(matches_selector(&doc, s3a, ":checked"), Ok(false));
    assert_eq!(matches_selector(&doc, s3b, ":checked"), Ok(true));
    assert!(doc.remove_attr(g, &LocalName::from("disabled"), NamespaceId::None));
    assert_eq!(matches_selector(&doc, s3a, ":checked"), Ok(false));
    assert_eq!(matches_selector(&doc, s3b, ":checked"), Ok(true));
    assert_eq!(matches_selector(&doc, s3a, ":enabled"), Ok(true));
    doc.set_attr(s4, LocalName::from("required"), NamespaceId::None, None, "");
    assert_eq!(matches_selector(&doc, s4, ":valid"), Ok(true));
}

#[test]
fn target_has_following_wrap_flag_restyles_target() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body", &[]);
    let target = create(&mut doc, "p", &[("class", "target")]);
    let wrap = create(&mut doc, "div", &[("class", "wrap")]);
    let flag = create(&mut doc, "span", &[]);
    doc.append_child(doc.root(), body);
    doc.append_child(body, target);
    doc.append_child(body, wrap);
    doc.append_child(wrap, flag);
    doc.add_author_stylesheet(".target:has(+ .wrap .flag) { color: rgb(255, 0, 0); }");
    doc.resolve_styles();
    assert_ne!(
        *computed_style(&doc, target).expect("target").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
    doc.set_attr(
        flag,
        LocalName::from("class"),
        NamespaceId::None,
        None,
        "flag",
    );
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, target).expect("target").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
}

#[test]
fn slot_class_change_restyles_slotted_elements() {
    let mut doc = Document::new();
    let host = create(&mut doc, "div", &[]);
    doc.append_child(doc.root(), host);
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let slot = create(&mut doc, "slot", &[]);
    doc.append_child(shadow, slot);
    let slotted = create(&mut doc, "span", &[]);
    doc.append_child(host, slotted);
    doc.add_shadow_stylesheet(shadow, "slot.hot::slotted(span) { color: rgb(255, 0, 0); }");
    doc.resolve_styles();
    assert_ne!(
        *computed_style(&doc, slotted).expect("slotted").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
    doc.set_attr(
        slot,
        LocalName::from("class"),
        NamespaceId::None,
        None,
        "hot",
    );
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, slotted).expect("slotted").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
}

#[test]
fn restyled_elements_mark_layout_dirty_without_touching_clean_siblings() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body", &[]);
    let first = create(&mut doc, "p", &[]);
    let second = create(&mut doc, "p", &[]);
    let third = create(&mut doc, "p", &[]);
    doc.append_child(doc.root(), body);
    for node in [first, second, third] {
        doc.append_child(body, node);
    }
    doc.add_author_stylesheet(".a + .b { color: rgb(255, 0, 0); width: 10px; }");
    doc.resolve_styles();
    doc.clear_all_layout_dirty();
    doc.set_attr(
        first,
        LocalName::from("class"),
        NamespaceId::None,
        None,
        "a",
    );
    doc.set_attr(
        second,
        LocalName::from("class"),
        NamespaceId::None,
        None,
        "b",
    );
    doc.clear_all_layout_dirty();
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, second).expect("second").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
    assert!(doc.is_layout_dirty(second));
    assert!(doc.has_dirty_layout_descendants(body));
    assert!(!doc.is_layout_dirty(third));
    assert!(!doc.has_dirty_layout_descendants(third));
}

#[test]
fn overflow_class_restyles_dirty_layout_only_when_fragments_store_the_value() {
    let cases = [
        ("transform:scale(2)", "transform:scale(3)", true),
        ("translate:1px", "translate:2px", true),
        (
            "transform:scale(2);transform-origin:0 0",
            "transform:scale(2);transform-origin:9px 0",
            true,
        ),
        ("perspective:10px", "perspective:20px", true),
        ("z-index:auto", "z-index:5", true),
        ("isolation:isolate", "isolation:auto", true),
        ("opacity:1", "opacity:0.5", true),
        ("opacity:0.4", "opacity:0.5", false),
        (
            "text-decoration:none",
            "text-decoration:underline red",
            false,
        ),
    ];
    for (before, after, expected) in cases {
        let mut doc = Document::new();
        let body = create(&mut doc, "body", &[]);
        let target = create(&mut doc, "div", &[]);
        doc.append_child(doc.root(), body);
        doc.append_child(body, target);
        let style = LocalName::from("style");
        doc.set_attr(target, style.clone(), NamespaceId::None, None, before);
        doc.resolve_styles();
        doc.set_attr(target, style, NamespaceId::None, None, after);
        doc.clear_all_layout_dirty();
        doc.resolve_styles();
        assert_eq!(doc.is_layout_dirty(target), expected, "{before} -> {after}");
    }
}

#[test]
fn inherited_color_change_does_not_mark_layout_dirty() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body", &[]);
    let parent = create(&mut doc, "div", &[]);
    let child = create(&mut doc, "span", &[]);
    doc.append_child(doc.root(), body);
    doc.append_child(body, parent);
    doc.append_child(parent, child);
    doc.add_author_stylesheet(".hot { color: rgb(255, 0, 0); }");
    doc.resolve_styles();
    doc.clear_all_layout_dirty();
    doc.set_attr(
        parent,
        LocalName::from("class"),
        NamespaceId::None,
        None,
        "hot",
    );
    doc.clear_all_layout_dirty();
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, child).expect("child").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
    assert!(!doc.is_layout_dirty(parent));
    assert!(!doc.is_layout_dirty(child));
}

#[test]
fn box_affecting_changes_mark_layout_dirty() {
    let mut doc = Document::new();
    let body = create(&mut doc, "body", &[]);
    let wide = create(&mut doc, "div", &[]);
    let block = create(&mut doc, "div", &[]);
    let big = create(&mut doc, "div", &[]);
    doc.append_child(doc.root(), body);
    for node in [wide, block, big] {
        doc.append_child(body, node);
    }
    doc.add_author_stylesheet(".w { width: 10px; } .b { display: flex; } .f { font-size: 24px; }");
    doc.resolve_styles();
    doc.clear_all_layout_dirty();
    doc.set_attr(wide, LocalName::from("class"), NamespaceId::None, None, "w");
    doc.set_attr(
        block,
        LocalName::from("class"),
        NamespaceId::None,
        None,
        "b",
    );
    doc.set_attr(big, LocalName::from("class"), NamespaceId::None, None, "f");
    doc.clear_all_layout_dirty();
    doc.resolve_styles();
    assert!(doc.is_layout_dirty(wide));
    assert!(doc.is_layout_dirty(block));
    assert!(doc.is_layout_dirty(big));
}

#[test]
fn dir_auto_skips_bdi_script_style_textarea_and_dir_descendants() {
    let doc = Document::from_html(
        "<!doctype html><html><body>\
             <div id=\"a\" dir=\"auto\"><bdi>שלום</bdi>hello</div>\
             <div id=\"b\" dir=\"auto\"><span dir=\"rtl\">שלום</span>hello</div>\
             <div id=\"c\" dir=\"auto\"><script>שלום</script>hello</div>\
             <div id=\"d\" dir=\"auto\"><style>שלום</style>hello</div>\
             <div id=\"e\" dir=\"auto\"><textarea>שלום</textarea>hello</div>\
             <div id=\"f\" dir=\"auto\"><span>שלום</span></div>\
             </body></html>",
    );
    let find = |doc: &Document, id: &str| {
        query_selector(doc, doc.root(), &format!("#{id}"))
            .expect("selector parses")
            .expect("element exists")
    };
    for id in ["a", "b", "c", "d", "e"] {
        let node = find(&doc, id);
        assert_eq!(matches_selector(&doc, node, ":dir(ltr)"), Ok(true), "{id}");
        assert_eq!(matches_selector(&doc, node, ":dir(rtl)"), Ok(false), "{id}");
    }
    let f = find(&doc, "f");
    assert_eq!(matches_selector(&doc, f, ":dir(rtl)"), Ok(true));
}

#[test]
fn bdi_and_input_dir_auto_and_ua_unicode_bidi() {
    use style::values::computed::UnicodeBidi;
    let mut doc = Document::from_html(
        "<!doctype html><html><body>\
             <bdi id=\"bdi\">שלום</bdi>\
             <bdi id=\"bdi_ltr\">hello</bdi>\
             <input id=\"rtl_input\" dir=\"auto\" value=\"שלום\">\
             <input id=\"ltr_input\" dir=\"auto\" value=\"hello\">\
             <textarea id=\"ta\" dir=\"auto\"></textarea>\
             <pre id=\"pre\" dir=\"auto\"></pre>\
             <div id=\"dir\" dir=\"ltr\"></div>\
             </body></html>",
    );
    doc.resolve_styles();
    let find = |id: &str| {
        query_selector(&doc, doc.root(), &format!("#{id}"))
            .expect("selector parses")
            .expect("element exists")
    };
    let bdi = find("bdi");
    let bdi_ltr = find("bdi_ltr");
    let rtl_input = find("rtl_input");
    let ltr_input = find("ltr_input");
    let ta = find("ta");
    let pre = find("pre");
    let dir = find("dir");
    assert_eq!(matches_selector(&doc, bdi, ":dir(rtl)"), Ok(true));
    assert_eq!(matches_selector(&doc, bdi_ltr, ":dir(ltr)"), Ok(true));
    assert_eq!(matches_selector(&doc, rtl_input, ":dir(rtl)"), Ok(true));
    assert_eq!(matches_selector(&doc, ltr_input, ":dir(ltr)"), Ok(true));
    let direction = |node| {
        *computed_style(&doc, node)
            .expect("style")
            .get_inherited_box()
            .get_direction()
    };
    assert_eq!(direction(bdi), DirectionProperty::Rtl);
    assert_eq!(direction(bdi_ltr), DirectionProperty::Ltr);
    assert_eq!(direction(rtl_input), DirectionProperty::Rtl);
    assert_eq!(direction(ltr_input), DirectionProperty::Ltr);
    assert!(hint_css_for(&doc, bdi)
        .expect("bdi hint")
        .contains("direction:rtl;"));
    assert!(hint_css_for(&doc, rtl_input)
        .expect("input hint")
        .contains("direction:rtl;"));
    assert_eq!(
        *computed_style(&doc, bdi).expect("bdi").get_unicode_bidi(),
        UnicodeBidi::Isolate
    );
    assert_eq!(
        *computed_style(&doc, dir).expect("dir").get_unicode_bidi(),
        UnicodeBidi::Isolate
    );
    assert_eq!(
        *computed_style(&doc, ta).expect("ta").get_unicode_bidi(),
        UnicodeBidi::Plaintext
    );
    assert_eq!(
        *computed_style(&doc, pre).expect("pre").get_unicode_bidi(),
        UnicodeBidi::Plaintext
    );
}

#[test]
fn display_math_computes_to_flow_outside_mathml() {
    use style_traits::ToCss as _;
    let mut doc = Document::from_html(
        "<!doctype html><body>\
             <div id=a style='display:math'></div>\
             <div id=b style='display:inline math'></div>\
             <div id=c style='display:math inline'></div>\
             <div id=d style='display:block math'></div>\
             <div id=e style='display:math block'></div>\
             <svg id=f style='display:math'></svg>\
             <svg id=g style='display:block math'></svg>\
             <div id=h style='display:math list-item'></div></body>",
    );
    doc.resolve_styles();
    for (id, want) in [
        ("a", "inline"),
        ("b", "inline"),
        ("c", "inline"),
        ("d", "block"),
        ("e", "block"),
        ("f", "inline"),
        ("g", "block"),
        ("h", "block"),
    ] {
        let node = query_selector(&doc, doc.root(), &format!("#{id}"))
            .expect("selector")
            .expect("element");
        let display = *computed_style(&doc, node)
            .expect("style")
            .get_box()
            .get_display();
        assert_eq!(display.to_css_string(), want, "{id}");
    }
}

#[test]
fn calc_size_computed_width_round_trips_through_serialization() {
    use style_traits::ToCss as _;
    let mut doc = Document::from_html(
        "<!doctype html><body>\
             <div id=a style='width: calc-size(fit-content, size + 70px)'></div></body>",
    );
    doc.resolve_styles();
    let a = query_selector(&doc, doc.root(), "#a")
        .expect("selector")
        .expect("element");
    let width = computed_style(&doc, a)
        .expect("style")
        .get_position()
        .width
        .clone();
    let serialized = width.to_css_string();
    assert_eq!(serialized, "calc-size(fit-content, size + 70px)");
    let mut round = Document::from_html(&format!(
        "<!doctype html><body>\
             <div id=a style='width: {serialized}'></div></body>"
    ));
    round.resolve_styles();
    let b = query_selector(&round, round.root(), "#a")
        .expect("selector")
        .expect("element");
    assert_eq!(
        computed_style(&round, b)
            .expect("style")
            .get_position()
            .width,
        width
    );
}

fn by_selector(doc: &Document, selector: &str) -> NodeId {
    query_selector(doc, doc.root(), selector)
        .expect("selector parses")
        .expect("element exists")
}

fn assert_direction(doc: &Document, node: NodeId, rtl: bool, label: &str) {
    let expected = if rtl {
        DirectionProperty::Rtl
    } else {
        DirectionProperty::Ltr
    };
    let matched = matches_selector(doc, node, ":dir(rtl)");
    assert_eq!(matched, Ok(rtl), "{label}");
    let style = computed_style(doc, node).expect("style");
    let direction = *style.get_inherited_box().get_direction();
    assert_eq!(direction, expected, "{label}");
}

#[test]
fn undefined_dir_keeps_bdi_auto_and_telephone_inputs_ltr() {
    let mut doc = Document::from_html(
        "<!doctype html><html><body dir=\"rtl\">\
             <bdi id=\"ltr_bdi\" dir=\"foo\">hello</bdi>\
             <bdi id=\"rtl_bdi\" dir=\"foo\">שלום</bdi>\
             <input id=\"tel\" type=\"TEL\">\
             <input id=\"bad_tel\" type=\"tel\" dir=\"foo\">\
             <input id=\"rtl_tel\" type=\"tel\" dir=\"rtl\">\
             <input id=\"text\" type=\"text\">\
             <p id=\"padded\" dir=\" ltr \">x</p>\
             </body></html>",
    );
    doc.resolve_styles();
    for (id, rtl) in [
        ("ltr_bdi", false),
        ("rtl_bdi", true),
        ("tel", false),
        ("bad_tel", false),
        ("rtl_tel", true),
        ("text", true),
        ("padded", true),
    ] {
        assert_direction(&doc, by_selector(&doc, &format!("#{id}")), rtl, id);
    }
}

#[test]
fn bdi_with_an_invalid_dir_follows_later_text() {
    let mut doc = Document::from_html(
        "<!doctype html><html><body><bdi dir=\"foo\">hello</bdi></body></html>",
    );
    doc.resolve_styles();
    let bdi = by_selector(&doc, "bdi");
    assert_direction(&doc, bdi, false, "before");
    let text = doc.links(bdi).expect("bdi").first_child().expect("text");
    assert!(doc.set_text(text, "שלום"));
    doc.resolve_styles();
    assert_direction(&doc, bdi, true, "after");
}

#[test]
fn auto_scan_reaching_a_slot_uses_its_auto_host() {
    let mut doc = Document::from_html(
        "<!doctype html><html><body><div id=\"host\" dir=\"auto\"><b>שלום</b></div></body>",
    );
    let host = by_selector(&doc, "#host");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let inner = create(&mut doc, "div", &[("dir", "auto")]);
    let slot = create(&mut doc, "slot", &[]);
    doc.append_child(inner, slot);
    doc.append_child(shadow, inner);
    doc.resolve_styles();
    assert_direction(&doc, host, true, "host");
    assert_direction(&doc, inner, true, "inner");
}

#[test]
fn lang_inherits_from_the_light_parent_and_the_host_not_the_slot() {
    let mut doc = Document::from_html(
        "<!doctype html><html><body lang=\"en-US\"><div id=\"host\"><b></b></div></body>",
    );
    let host = by_selector(&doc, "#host");
    let slotted = by_selector(&doc, "b");
    let shadow = doc
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let slot = create(&mut doc, "slot", &[("lang", "en-AU")]);
    let plain = create(&mut doc, "i", &[]);
    doc.append_child(shadow, slot);
    doc.append_child(shadow, plain);
    doc.flush_slot_assignments();
    assert_eq!(doc.assigned_slot.get(&slotted), Some(&slot));
    for (node, lang, other) in [
        (slotted, "en-US", "en-AU"),
        (plain, "en-US", "en-AU"),
        (slot, "en-AU", "en-US"),
    ] {
        let matches = |lang| matches_selector(&doc, node, &format!(":lang({lang})"));
        assert_eq!(matches(lang), Ok(true), "{lang}");
        assert_eq!(matches(other), Ok(false), "{other}");
    }
}

#[test]
fn replacing_the_document_element_rematches_the_moved_body() {
    let mut doc = Document::from_html(
        "<!doctype html><html dir=\"ltr\" lang=\"en\"><body><p><b>x</b></p></body></html>",
    );
    doc.add_author_stylesheet("b:dir(rtl):lang(he) { color: rgb(255, 0, 0); }");
    doc.resolve_styles();
    let red = AbsoluteColor::srgb_legacy(255, 0, 0, 1.0);
    let old = by_selector(&doc, "html");
    let body = by_selector(&doc, "body");
    let leaf = by_selector(&doc, "b");
    let color = |doc: &Document| *computed_style(doc, leaf).expect("leaf").get_color();
    assert_ne!(color(&doc), red);

    let new = create(&mut doc, "html", &[("dir", "rtl"), ("lang", "he")]);
    doc.detach_node(old);
    doc.append_child(doc.root(), new);
    doc.append_child(new, body);
    doc.resolve_styles();
    assert_eq!(color(&doc), red);

    doc.set_attr(new, LocalName::from("dir"), NamespaceId::None, None, "ltr");
    doc.resolve_styles();
    assert_ne!(color(&doc), red);
}

#[test]
fn edits_and_moves_restyle_only_what_they_touch() {
    let mut html = String::from("<!doctype html><html><body>");
    for _ in 0..500 {
        html.push_str("<p>x</p>");
    }
    html.push_str("<div id=\"from\"><section><i><b>x</b></i></section></div>");
    html.push_str("<div id=\"to\"></div></body></html>");
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();

    let paragraph = by_selector(&doc, "p");
    let text = doc
        .links(paragraph)
        .expect("p")
        .first_child()
        .expect("text");
    assert!(doc.set_text(text, "שלום"));
    let edited = doc.collect_style_dirty_elements();
    assert!(edited.contains(&paragraph));
    assert!(edited.len() <= 3, "a text edit marked {}", edited.len());
    doc.resolve_styles();

    let moved = by_selector(&doc, "section");
    let leaf = by_selector(&doc, "b");
    let to = by_selector(&doc, "#to");
    assert!(doc.append_child(to, moved));
    let restyled = doc.collect_style_dirty_elements();
    assert!(restyled.contains(&leaf));
    assert!(restyled.len() <= 7, "a move marked {}", restyled.len());
}

#[test]
fn nested_dir_auto_is_time_bounded_and_memoized() {
    use std::time::Instant;
    let mut html = String::from("<!doctype html><html><body>");
    for _ in 0..8_000 {
        html.push_str("<div dir=\"auto\">");
    }
    html.push_str("שלום");
    for _ in 0..8_000 {
        html.push_str("</div>");
    }
    html.push_str("</body></html>");
    let doc = Document::from_html(&html);
    let mut ids = Vec::new();
    let mut stack = vec![doc.root()];
    while let Some(id) = stack.pop() {
        if doc
            .element(id)
            .is_some_and(|el| el.ns().is_html() && &**doc.tag_name(el) == "div")
        {
            ids.push(id);
        }
        let mut child = doc.last_child(id);
        while let Some(child_id) = child {
            stack.push(child_id);
            child = doc.prev_sibling(child_id);
        }
    }
    assert_eq!(ids.len(), 8_000);
    let started = Instant::now();
    {
        let _guard = super::AutoDirCacheGuard::enter();
        for &id in &ids {
            let _ = super::auto_direction(&doc, id);
        }
    }
    assert!(
        started.elapsed().as_secs() < 10,
        "dir auto took {:?}",
        started.elapsed()
    );

    let mut plain_html = String::from("<!doctype html><html><body><div dir=\"auto\">");
    for _ in 0..4_000 {
        plain_html.push_str("<div>");
    }
    plain_html.push_str("שלום");
    for _ in 0..4_000 {
        plain_html.push_str("</div>");
    }
    plain_html.push_str("</div></body></html>");
    let plain = Document::from_html(&plain_html);
    let root_div = query_selector(&plain, plain.root(), "body > div")
        .expect("selector parses")
        .expect("root div");
    let started = Instant::now();
    {
        let _guard = super::AutoDirCacheGuard::enter();
        for _ in 0..4_000 {
            let _ = super::auto_direction(&plain, root_div);
        }
        super::AUTO_DIR_CACHE.with(|cache| {
            assert!(cache.borrow().contains_key(&root_div));
        });
    }
    assert!(
        started.elapsed().as_secs() < 10,
        "memoized dir auto took {:?}",
        started.elapsed()
    );
}

/// Rule nodes that may outlive their last use: the 300 that Stylo lets collect before it frees
/// them, and room for the ones a single resolve adds.
const DEAD_RULE_NODE_BOUND: usize = 400;
const RESTYLES: u32 = 2_000;

fn numbered_color(i: u32) -> (String, AbsoluteColor) {
    let (red, green) = ((i % 256) as u8, (i / 256) as u8);
    (
        format!("color: rgb({red}, {green}, 7)"),
        AbsoluteColor::srgb_legacy(red, green, 7, 1.0),
    )
}

fn color_of(doc: &Document, node: NodeId) -> AbsoluteColor {
    *computed_style(doc, node).expect("style").get_color()
}

fn write_style(doc: &mut Document, node: NodeId, css: &str) {
    doc.set_attr(node, LocalName::from("style"), NamespaceId::None, None, css);
}

/// The declaration blocks that were last in the cascade of an element, one per restyle. Only
/// rule nodes share them once the element has moved on, so a shared block counts a node.
#[derive(Default)]
struct LastBlocks(Vec<ServoArc<Locked<PropertyDeclarationBlock>>>);

impl LastBlocks {
    fn note(&mut self, doc: &Document, node: NodeId) {
        let style = computed_style(doc, node).expect("style");
        let rules = style.rules.as_ref().expect("rule node");
        let block = rules.style_source().expect("declarations").get().clone();
        let last = self.0.last();
        if last.is_none_or(|last| !ServoArc::ptr_eq(last, &block)) {
            self.0.push(block);
        }
    }

    fn assert_mostly_freed(&self) {
        assert!(self.0.len() as u32 >= RESTYLES / 2, "{}", self.0.len());
        let held = self.0.iter().filter(|block| !block.is_unique()).count();
        assert!(held <= DEAD_RULE_NODE_BOUND, "{held} rule nodes are held");
    }
}

#[test]
fn style_writes_keep_a_bounded_number_of_rule_nodes() {
    let mut doc = Document::from_html(
        "<!doctype html><style>p { color: red } .same { color: blue }</style>\
             <body><p id=t>a</p><p id=still class=same>b</p></body>",
    );
    let target = doc.get_element_by_id("t").expect("t");
    let still = doc.get_element_by_id("still").expect("still");
    let mut blocks = LastBlocks::default();
    for i in 0..RESTYLES {
        let (css, expected) = numbered_color(i);
        write_style(&mut doc, target, &css);
        doc.resolve_styles();
        assert_eq!(color_of(&doc, target), expected, "write {i}");
        blocks.note(&doc, target);
    }
    blocks.assert_mostly_freed();
    assert_eq!(
        color_of(&doc, still),
        AbsoluteColor::srgb_legacy(0, 0, 255, 1.0)
    );
    doc.remove_attr(target, &LocalName::from("style"), NamespaceId::None);
    doc.resolve_styles();
    assert_eq!(
        color_of(&doc, target),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
}

#[test]
fn stylesheet_reparses_keep_a_bounded_number_of_rule_nodes() {
    let mut doc = Document::from_html(
        "<!doctype html><style id=s>#t { color: red }</style><body><p id=t>a</p></body>",
    );
    let target = doc.get_element_by_id("t").expect("t");
    let sheet = doc.get_element_by_id("s").expect("s");
    let text = doc.last_child(sheet).expect("stylesheet text");
    let mut blocks = LastBlocks::default();
    for i in 0..RESTYLES {
        let (css, expected) = numbered_color(i);
        assert!(doc.set_text(text, &format!("#t {{ {css} }}")));
        doc.resolve_styles();
        assert_eq!(color_of(&doc, target), expected, "reparse {i}");
        blocks.note(&doc, target);
    }
    blocks.assert_mostly_freed();
}

#[test]
fn animation_ticks_keep_a_bounded_number_of_rule_nodes() {
    let mut doc = Document::from_html(
        "<!doctype html><style>@keyframes fade { from { opacity: 0 } to { opacity: 1 } }\
             #t { animation: fade 100s linear }</style><body><p id=t>a</p></body>",
    );
    let target = doc.get_element_by_id("t").expect("t");
    let mut blocks = LastBlocks::default();
    doc.resolve_styles_at(0.0);
    for i in 1..=RESTYLES {
        let now = f64::from(i) / 100.0;
        doc.resolve_styles_at(now);
        let opacity = computed_style(&doc, target)
            .expect("style")
            .get_effects()
            .opacity;
        assert!((f64::from(opacity) - now / 100.0).abs() < 1e-3, "tick {i}");
        blocks.note(&doc, target);
    }
    blocks.assert_mostly_freed();
}

#[test]
fn freeing_rule_nodes_leaves_other_documents_and_kept_styles_intact() {
    let html = "<!doctype html><style>p { color: red }</style><body><p id=t>a</p></body>";
    let mut first = Document::from_html(html);
    let mut second = Document::from_html(html);
    let in_first = first.get_element_by_id("t").expect("t");
    let in_second = second.get_element_by_id("t").expect("t");
    let mut kept = Vec::new();
    for i in 0..RESTYLES {
        let (css, expected) = numbered_color(i);
        write_style(&mut first, in_first, &css);
        write_style(&mut second, in_second, &css);
        first.resolve_styles();
        second.resolve_styles();
        if i % 100 == 0 {
            kept.push((computed_style(&first, in_first).expect("style"), expected));
        }
    }
    drop(first);
    for (style, expected) in &kept {
        assert_eq!(style.get_color(), expected);
        assert!(style.rules().style_source().is_some());
    }
    drop(kept);
    let (css, expected) = numbered_color(RESTYLES);
    write_style(&mut second, in_second, &css);
    second.resolve_styles();
    assert_eq!(color_of(&second, in_second), expected);
}

#[test]
fn contain_and_will_change_contain_compute_natively() {
    use style::values::specified::{Contain, WillChangeBits};
    let mut doc = Document::new();
    let body = create(&mut doc, "body", &[]);
    let contained = create(&mut doc, "div", &[("class", "c")]);
    let changing = create(&mut doc, "div", &[("class", "w")]);
    doc.append_child(doc.root(), body);
    doc.append_child(body, contained);
    doc.append_child(body, changing);
    doc.add_author_stylesheet(".c { contain: layout paint; } .w { will-change: contain; }");
    doc.resolve_styles();
    let style = computed_style(&doc, contained).expect("contained style");
    let contain = style.get_contain();
    assert!(contain.contains(Contain::LAYOUT), "{contain:?}");
    assert!(contain.contains(Contain::PAINT), "{contain:?}");
    let changing_style = computed_style(&doc, changing).expect("changing style");
    assert!(
        changing_style
            .get_box()
            .will_change
            .bits
            .intersects(WillChangeBits::CONTAIN),
        "will-change contain missing"
    );
}

#[test]
fn style_scratch_is_per_document_and_resets_between_passes() {
    let mut a = Document::from_html("<!doctype html><body><font id=h color=red>x</font></body>");
    let mut b = Document::from_html("<!doctype html><body><font id=h color=blue>y</font></body>");
    let ha = a.get_element_by_id("h").expect("a hint");
    let hb = b.get_element_by_id("h").expect("b hint");
    a.resolve_styles();
    assert_eq!(
        *computed_style(&a, ha).expect("a style").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
    let a_blocks = a.stylo_scratch.hint_blocks.borrow().len();
    assert!(
        a_blocks > 0,
        "hint block was not cached in document scratch"
    );
    assert!(b.stylo_scratch.hint_blocks.borrow().is_empty());
    assert!(!a.stylo_scratch.active.get());
    assert!(a.stylo_scratch.hint_cache.borrow().is_empty());
    b.resolve_styles();
    assert_eq!(
        *computed_style(&b, hb).expect("b style").get_color(),
        AbsoluteColor::srgb_legacy(0, 0, 255, 1.0)
    );
    assert!(b.stylo_scratch.hint_blocks.borrow().len() > 0);
    assert_eq!(a.stylo_scratch.hint_blocks.borrow().len(), a_blocks);
    a.resolve_styles();
    assert_eq!(
        *computed_style(&a, ha).expect("a restyle").get_color(),
        AbsoluteColor::srgb_legacy(255, 0, 0, 1.0)
    );
    drop(a);
    b.resolve_styles();
    assert_eq!(
        *computed_style(&b, hb)
            .expect("b style after a drop")
            .get_color(),
        AbsoluteColor::srgb_legacy(0, 0, 255, 1.0)
    );
}

#[test]
fn with_doc_restores_and_rejects_nesting_another_document() {
    assert!(super::current_doc_ptr().is_none());
    let a = Document::new();
    let b = Document::new();
    let pa = &a as *const Document;
    super::with_doc(&a, |_| {
        assert!(std::ptr::eq(
            pa,
            super::current_doc_ptr().expect("a pinned").as_ptr() as *const Document
        ));
        super::with_doc(&a, |_| {
            assert!(std::ptr::eq(
                pa,
                super::current_doc_ptr().expect("a still pinned").as_ptr() as *const Document
            ));
        });
        let nested = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            super::with_doc(&b, |_| {});
        }));
        assert!(nested.is_err(), "nesting another document must fail closed");
        assert!(std::ptr::eq(
            pa,
            super::current_doc_ptr().expect("a restored").as_ptr() as *const Document
        ));
    });
    assert!(super::current_doc_ptr().is_none());
}

#[test]
fn wave_node_without_scope_panics_instead_of_dereferencing_stale_pointer() {
    let doc = Document::new();
    let node = super::handle(doc.root());
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = node.doc();
    }));
    assert!(result.is_err(), "missing with_doc must fail closed");
    assert!(super::current_doc_ptr().is_none());
}

#[test]
fn repeated_style_with_parent_on_display_none_elements_keeps_hint_blocks_bounded() {
    let mut doc =
        Document::from_html("<!doctype html><body><font id=base color=red>x</font></body>");
    doc.resolve_styles();
    let base = doc.get_element_by_id("base").expect("base");
    let body = doc
        .links(base)
        .and_then(|links| links.parent)
        .expect("body");
    let parent = computed_style(&doc, body).expect("body style");
    for index in 0..64 {
        let node = create(
            &mut doc,
            "font",
            &[("color", "red"), ("style", "display:none")],
        );
        doc.append_child(body, node);
        let style = super::style_with_parent(&doc, node, &parent, None).expect("style");
        assert_eq!(
            *style.get_color(),
            AbsoluteColor::srgb_legacy(255, 0, 0, 1.0),
            "hint {index}"
        );
    }
    let blocks = doc.stylo_scratch.hint_blocks.borrow().len();
    assert!(blocks <= 4, "hint blocks grew to {blocks}");
}

#[test]
fn deep_tree_takes_full_restyle_after_stylesheet_change() {
    let mut doc = Document::from_html(
        "<!doctype html><html><head><style id=s>#deep { color: rgb(1, 1, 1); }</style></head>\
             <body id=body></body></html>",
    );
    let body = doc.get_element_by_id("body").expect("body");
    let mut deepest = body;
    for _ in 0..5_000 {
        let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        assert!(doc.append_child(deepest, div));
        deepest = div;
    }
    assert!(doc.set_attr(
        deepest,
        LocalName::from("id"),
        NamespaceId::None,
        None,
        "deep"
    ));
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, deepest).expect("deep").get_color(),
        AbsoluteColor::srgb_legacy(1, 1, 1, 1.0)
    );
    let style = doc.get_element_by_id("s").expect("style");
    let text = doc.last_child(style).expect("style text");
    assert!(doc.set_text(text, "#deep { color: rgb(2, 2, 2); }"));
    assert!(!doc.full_restyle_needed);
    reset_restyle_count();
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, deepest).expect("deep").get_color(),
        AbsoluteColor::srgb_legacy(2, 2, 2, 1.0)
    );
    assert!(
        restyle_count() > 512,
        "a deep tree should take the full restyle path"
    );
}

#[test]
fn a_has_anchor_above_a_deep_tree_restyles_its_deepest_element() {
    let mut doc = Document::from_html(
        "<!doctype html><html><head><style>#leaf { color: rgb(1, 1, 1); }\
             #top:has(> .on) #leaf { color: rgb(2, 2, 2); }</style></head>\
             <body><div id=top><i id=switch></i></div></body></html>",
    );
    let mut deepest = doc.get_element_by_id("top").expect("top");
    let switch = doc.get_element_by_id("switch").expect("switch");
    for _ in 0..5_000 {
        let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        assert!(doc.append_child(deepest, div));
        deepest = div;
    }
    assert!(doc.set_attr(
        deepest,
        LocalName::from("id"),
        NamespaceId::None,
        None,
        "leaf"
    ));
    for (class, shade) in [("", 1), ("on", 2), ("", 1)] {
        assert!(doc.set_attr(
            switch,
            LocalName::from("class"),
            NamespaceId::None,
            None,
            class
        ));
        doc.resolve_styles();
        assert_eq!(
            *computed_style(&doc, deepest).expect("leaf").get_color(),
            AbsoluteColor::srgb_legacy(shade, shade, shade, 1.0),
            "class {class:?}"
        );
    }
}

#[test]
fn shallow_tree_keeps_targeted_stylesheet_invalidation() {
    let mut doc = Document::from_html(
        "<!doctype html><html><head><style id=s>#deep { color: rgb(1, 1, 1); }</style></head>\
             <body><div><div><div><p id=deep>text</p></div></div></div></body></html>",
    );
    let deepest = doc.get_element_by_id("deep").expect("deep");
    doc.resolve_styles();
    let style = doc.get_element_by_id("s").expect("style");
    let text = doc.last_child(style).expect("style text");
    assert!(doc.set_text(text, "#deep { color: rgb(2, 2, 2); }"));
    assert!(!doc.full_restyle_needed);
    reset_restyle_count();
    doc.resolve_styles();
    assert_eq!(
        *computed_style(&doc, deepest).expect("deep").get_color(),
        AbsoluteColor::srgb_legacy(2, 2, 2, 1.0)
    );
    assert!(!doc.full_restyle_needed);
    let restyled = restyle_count();
    assert!(
        restyled < 5,
        "{restyled} elements restyled for one changed rule"
    );
}

#[test]
fn listed_tags_match_only_listed_html_elements() {
    let mut doc = Document::new();
    for (ns, tag, want) in [
        (NamespaceId::Html, "select", true),
        (NamespaceId::Html, "input", true),
        (NamespaceId::Html, "div", false),
        (NamespaceId::Svg, "select", false),
    ] {
        let node = doc.create_element(LocalName::from(tag), ns, None);
        assert_eq!(super::has_control_parts(&doc, node), want, "{tag} {ns:?}");
    }
    for (ns, tag, kind, want) in [
        (NamespaceId::Html, "input", Some("tel"), true),
        (NamespaceId::Html, "input", Some("text"), false),
        (NamespaceId::Html, "div", Some("tel"), false),
        (NamespaceId::Svg, "input", Some("tel"), false),
    ] {
        let node = doc.create_element(LocalName::from(tag), ns, None);
        if let Some(kind) = kind {
            doc.set_attr(node, LocalName::from("type"), NamespaceId::None, None, kind);
        }
        let el = doc.element(node).expect("element");
        let got = super::is_telephone_input(&doc, el);
        assert_eq!(got, want, "{tag} {kind:?} {ns:?}");
    }
}
