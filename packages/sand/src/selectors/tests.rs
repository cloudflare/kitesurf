// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use super::SelectorFeatureFlags as Flags;
use crate::dom::{DomView, ElementState, TestDom};
use crate::limits::StyleLimits;

fn parse(input: &str) -> SelectorList {
    parse_selector_list(input, &StyleLimits::default()).unwrap()
}

fn compile(input: &str) -> CompiledSelector {
    let mut list = parse(input);
    assert_eq!(list.selectors.len(), 1);
    list.selectors.remove(0)
}

fn matches(dom: &TestDom, node: NodeId, input: &str) -> bool {
    let selector = compile(input);
    matches_selector(dom, node, &selector, &MatchContext::default())
}

struct Fixture {
    dom: TestDom,
    html: NodeId,
    div: NodeId,
    p1: NodeId,
    p2: NodeId,
    span: NodeId,
}

fn fixture() -> Fixture {
    let mut dom = TestDom::new();
    let html = dom.create_element("html");
    dom.append_child(dom.root(), html);
    let body = dom.create_element("body");
    dom.append_child(html, body);
    let div = dom.create_element("div");
    dom.set_attr(div, "id", "main");
    dom.set_attr(div, "class", "parent box");
    dom.set_attr(div, "data-x", "AbC");
    dom.set_attr(div, "data-list", "a b c");
    dom.set_attr(div, "data-lang", "en-US");
    dom.append_child(body, div);
    let p1 = dom.create_element("p");
    dom.set_attr(p1, "class", "first");
    dom.append_child(div, p1);
    let p2 = dom.create_element("p");
    dom.set_attr(p2, "class", "second");
    dom.append_child(div, p2);
    let span = dom.create_element("span");
    dom.append_child(div, span);
    Fixture {
        dom,
        html,
        div,
        p1,
        p2,
        span,
    }
}

#[test]
fn combinators_and_specificity() {
    let f = fixture();
    assert!(matches(&f.dom, f.p1, "div p"));
    assert!(!matches(&f.dom, f.span, "div p"));
    assert!(matches(&f.dom, f.div, "body > div"));
    assert!(!matches(&f.dom, f.p1, "body > div"));
    assert!(matches(&f.dom, f.p2, "p + p"));
    assert!(!matches(&f.dom, f.p1, "p + p"));
    assert!(matches(&f.dom, f.span, "p ~ span"));
    assert!(matches(&f.dom, f.span, "p + span"));
    assert!(!matches(&f.dom, f.span, "p.first + span"));
    assert_eq!(
        compile("#main .box div").specificity,
        Specificity::new(1, 1, 1)
    );
    assert_eq!(
        compile(":where(#main) .box").specificity,
        Specificity::new(0, 1, 0)
    );
    assert_eq!(
        compile(":is(#main, .box) p").specificity,
        Specificity::new(1, 0, 1)
    );
    assert_eq!(
        compile(":not(#main)").specificity,
        Specificity::new(1, 0, 0)
    );
    assert_eq!(
        compile("div::before").pseudo_element,
        Some(PseudoElement::Before)
    );
    assert_eq!(
        compile("div").rightmost_key().to_owned_key(),
        RightmostKey::Tag("div".to_owned())
    );
    assert_eq!(
        compile("#main").rightmost_key().to_owned_key(),
        RightmostKey::Id("main".to_owned())
    );
    assert_eq!(
        compile(".box").rightmost_key().to_owned_key(),
        RightmostKey::Class("box".to_owned())
    );
    assert_eq!(
        compile("[data-x]").rightmost_key().to_owned_key(),
        RightmostKey::Attr("data-x".to_owned())
    );
}

#[test]
fn structural_and_nth_pseudos() {
    let mut dom = TestDom::new();
    let ul = dom.create_element("ul");
    dom.append_child(dom.root(), ul);
    let mut items = Vec::new();
    for index in 0..5 {
        let li = dom.create_element("li");
        if index == 1 || index == 3 {
            dom.set_attr(li, "class", "x");
        }
        dom.append_child(ul, li);
        items.push(li);
    }
    assert!(matches(&dom, items[0], "li:first-child"));
    assert!(matches(&dom, items[4], "li:last-child"));
    assert!(!matches(&dom, items[2], "li:first-child"));
    for (index, item) in items.iter().enumerate() {
        let odd = index % 2 == 0;
        assert_eq!(matches(&dom, *item, "li:nth-child(odd)"), odd);
        assert_eq!(matches(&dom, *item, "li:nth-child(even)"), !odd);
        assert_eq!(matches(&dom, *item, "li:nth-child(2n+1)"), odd);
        assert_eq!(matches(&dom, *item, "li:nth-child(-n+3)"), index < 3);
        assert_eq!(matches(&dom, *item, "li:nth-child(2 of .x)"), index == 3);
    }
    assert!(matches(&dom, items[1], "li:nth-child(1 of .x)"));
    assert!(matches(&dom, items[0], "li:nth-of-type(1)"));
    assert!(matches(&dom, items[4], "li:nth-last-child(1)"));
    let wrap = dom.create_element("section");
    dom.append_child(dom.root(), wrap);
    let single = dom.create_element("p");
    dom.append_child(wrap, single);
    assert!(matches(&dom, single, "p:only-child"));
}

#[test]
fn attribute_operators_and_flags() {
    let f = fixture();
    assert!(matches(&f.dom, f.div, "[data-x]"));
    assert!(matches(&f.dom, f.div, "[data-x=abc i]"));
    assert!(!matches(&f.dom, f.div, "[data-x=abc s]"));
    assert!(!matches(&f.dom, f.div, "[data-x=abc]"));
    assert!(matches(&f.dom, f.div, "[data-x^=Ab]"));
    assert!(matches(&f.dom, f.div, "[data-x$=bC]"));
    assert!(matches(&f.dom, f.div, "[data-x*=b]"));
    assert!(matches(&f.dom, f.div, "[data-list~=b]"));
    assert!(!matches(&f.dom, f.div, "[data-list~=z]"));
    assert!(matches(&f.dom, f.div, "[data-lang|=en]"));
    assert!(matches(&f.dom, f.div, "[data-lang|=en-US]"));
    assert!(!matches(&f.dom, f.div, "[data-lang|=en-U]"));
    assert!(!matches(&f.dom, f.p1, "[data-x]"));
}

#[test]
fn functional_pseudos_and_scope() {
    let f = fixture();
    assert!(matches(&f.dom, f.p1, ":is(.first, .nope)"));
    assert!(matches(&f.dom, f.div, ":where(#main)"));
    assert!(matches(&f.dom, f.p2, ":not(.first)"));
    assert!(!matches(&f.dom, f.p1, ":not(.first)"));
    assert!(matches(&f.dom, f.div, ":has(> .first)"));
    assert!(!matches(&f.dom, f.p1, ":has(> .first)"));
    assert!(matches(&f.dom, f.p1, ":has(+ p)"));
    assert!(matches(&f.dom, f.p2, ":has(~ span)"));
    assert!(matches(&f.dom, f.p1, ":is(.first, :bogus)"));
    assert!(matches(&f.dom, f.html, ":root"));
    assert!(!matches(&f.dom, f.p1, ":root"));
    let scoped = MatchContext {
        scope_root: Some(f.div),
        ..MatchContext::default()
    };
    let selector = compile(":scope > p");
    assert!(matches_selector(&f.dom, f.p1, &selector, &scoped));
    assert!(!matches_selector(
        &f.dom,
        f.p1,
        &selector,
        &MatchContext::default()
    ));
}

#[test]
fn bloom_filter_skips_is_branches_missing_ancestor_keys() {
    let f = fixture();
    let selector = compile(":is(div p)");
    let mask = ancestor_mask(&selector.ops);
    assert_ne!(mask, [0, 0]);
    let mut filter = AncestorFilter::new();
    filter.push_str("span");
    assert!(!filter.matches_mask(mask));
    let miss_ctx = MatchContext {
        ancestor_filter: Some(filter),
        ..MatchContext::default()
    };
    assert!(!matches_selector(&f.dom, f.p1, &selector, &miss_ctx));
    let mut hit = AncestorFilter::new();
    hit.push_str("div");
    hit.push_str("body");
    assert!(hit.matches_mask(mask));
    assert!(hit.may_contain(hash_str("div")));
    assert!(!hit.may_contain(hash_str("span")));
    let hit_ctx = MatchContext {
        ancestor_filter: Some(hit),
        ..MatchContext::default()
    };
    assert!(matches_selector(&f.dom, f.p1, &selector, &hit_ctx));
    let two = compile(":is(div p, span p)");
    assert!(!matches_selector(&f.dom, f.p1, &two, &miss_ctx));
    assert!(matches_selector(&f.dom, f.p1, &two, &hit_ctx));
}

#[test]
fn is_ancestor_masks_match_like_unfiltered() {
    let f = fixture();
    let sources = [
        ":where(.parent > .first)",
        ":is(.parent .first, .box .second)",
        ":is(.parent .first, #missing .first)",
        ":is(.missing .first, .missing .second)",
        ":is(:is(.box)) .first",
        ":is(.parent > .first) + .second",
        "div:is(.box .first, .box .second)",
        ":not(:is(.missing .first))",
        ":has(> .first)",
        ".box:is(.parent .first, #missing .second)",
    ];
    for node in [f.p1, f.p2, f.span, f.div] {
        let mut filter = AncestorFilter::new();
        let mut current = f.dom.parent(node);
        while let Some(ancestor) = current {
            if let Some(tag) = f.dom.tag_name(ancestor) {
                filter.push_str(tag);
            }
            if let Some(id) = f.dom.id_str(ancestor) {
                filter.push_str(id);
            }
            f.dom
                .for_each_class(ancestor, &mut |class| filter.push_str(class));
            current = f.dom.parent(ancestor);
        }
        let ctx = MatchContext {
            ancestor_filter: Some(filter),
            ..MatchContext::default()
        };
        for source in sources {
            let selector = compile(source);
            let plain = matches_selector(&f.dom, node, &selector, &MatchContext::default());
            let got = matches_selector(&f.dom, node, &selector, &ctx);
            assert_eq!(got, plain, "{source} node {node:?}");
        }
    }
}

#[test]
fn is_ancestor_masks_keep_styles_on_the_right_elements() {
    use crate::cascade::resolve_document;
    use crate::computed::Rgba8;
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv};
    use crate::limits::SandConfig;

    fn add(dom: &mut TestDom, parent: NodeId, tag: &str, class: &str) -> NodeId {
        let node = dom.create_element(tag);
        if !class.is_empty() {
            dom.set_attr(node, "class", class);
        }
        dom.append_child(parent, node);
        node
    }

    let mut dom = TestDom::new();
    let html = dom.create_element("html");
    dom.append_child(dom.root(), html);
    let body = dom.create_element("body");
    dom.append_child(html, body);
    let a = add(&mut dom, body, "div", "a");
    let child_b = add(&mut dom, a, "span", "b");
    let child_x = add(&mut dom, a, "div", "x");
    let plain = add(&mut dom, a, "span", "");
    let c = add(&mut dom, body, "div", "c");
    let c_x = add(&mut dom, c, "div", "x");
    let c_b = add(&mut dom, c, "span", "b");
    let other = add(&mut dom, body, "div", "other");
    let other_b = add(&mut dom, other, "span", "b");
    let css = ":where(.a > .b) { color: rgb(1, 2, 3) } \
               :is(.a .x, .c .x) { color: rgb(4, 5, 6) }";
    let config = SandConfig::default();
    let media = DefaultMediaEnv::default();
    let styles = resolve_document(&dom, &media, &DefaultFontMetrics, &config, &[css]);
    let color = |node: NodeId| {
        let boxed = styles.pool.get(styles.style_for(node.as_usize()));
        styles
            .pool
            .color_rgba8(styles.pool.paint(boxed.paint).color)
    };
    assert_eq!(color(child_b), Rgba8::rgba(1, 2, 3, 255));
    assert_eq!(color(c_b), Rgba8::BLACK);
    assert_eq!(color(other_b), Rgba8::BLACK);
    assert_eq!(color(plain), Rgba8::BLACK);
    assert_eq!(color(child_x), Rgba8::rgba(4, 5, 6, 255));
    assert_eq!(color(c_x), Rgba8::rgba(4, 5, 6, 255));
    assert_eq!(color(a), Rgba8::BLACK);
    assert_eq!(color(other), Rgba8::BLACK);
}

#[test]
fn features_and_limits() {
    let selector = compile("#main.box[data-x] p:hover:first-child");
    let features = selector.extract_features();
    assert_eq!(features.ids, vec!["main".to_owned()]);
    assert!(features.classes.is_empty());
    assert_eq!(features.attrs, vec!["data-x".to_owned()]);
    assert!(features.states.contains(ElementState::HOVER));
    assert!(features.uses_structural);
    assert!(!features.uses_has);
    assert!(selector.flags.contains(Flags::HAS_ATTRS));
    assert!(selector.required_states.contains(ElementState::HOVER));
    assert!(selector.flags.contains(Flags::USES_STRUCTURAL));
    assert!(!selector.flags.contains(Flags::USES_HAS));
    assert!(compile("div:has(.x)").flags.contains(Flags::USES_HAS));
    let deep = format!("{}div{}", ":is(".repeat(140), ")".repeat(140));
    assert_eq!(
        parse_selector_list(&deep, &StyleLimits::default()).unwrap_err(),
        SelectorParseError::TooDeep
    );
    assert_eq!(
        parse_selector_list("", &StyleLimits::default()).unwrap_err(),
        SelectorParseError::Empty
    );
    assert_eq!(
        parse_selector_list("div:bogus", &StyleLimits::default()).unwrap_err(),
        SelectorParseError::UnknownPseudoClass
    );
}

#[test]
fn hash_is_case_insensitive_across_bloom_filters() {
    assert_eq!(hash_str("DIV"), hash_str("div"));
    let mut filter = AncestorFilter::new();
    filter.push_str("AbC");
    assert!(filter.contains_str("abc"));
    let mut bloom = DocBloom::new();
    bloom.insert_str("DiV");
    assert!(bloom.contains_str("div"));
}

#[test]
fn selector_name_walkers_reach_nested_lists() {
    let selector = compile("#a.c[data-x]:is(.d, #e[data-y]):not(:has(.f)):nth-child(1 of .g)");
    let mut attrs = Vec::new();
    selector.for_each_attr_name(&mut |name| attrs.push(name.to_owned()));
    let mut ids = Vec::new();
    selector.for_each_id_name(&mut |name| ids.push(name.to_owned()));
    let mut classes = Vec::new();
    selector.for_each_class_name(&mut |name| classes.push(name.to_owned()));
    assert_eq!(attrs, ["data-x", "data-y"]);
    assert_eq!(ids, ["a", "e"]);
    assert_eq!(classes, ["c", "d", "f", "g"]);
    let features = selector.extract_features();
    assert_eq!(features.attrs, attrs);
    assert_eq!(features.ids, ids);
    assert!(features.uses_has);
    assert!(features.uses_structural);
    assert!(selector.flags.contains(Flags::HAS_ATTRS));
    assert!(selector.flags.contains(Flags::USES_HAS));
    assert!(selector.flags.contains(Flags::USES_STRUCTURAL));
}

#[test]
fn unknown_chrome_pseudos_parse_and_never_match() {
    let f = fixture();
    assert!(matches(&f.dom, f.p1, ":not(:playing)"));
    assert!(!matches(&f.dom, f.p1, ":playing"));
    assert!(!matches(&f.dom, f.p1, ":active-view-transition"));
    assert!(!matches(&f.dom, f.p1, ":state(custom)"));
    assert!(!matches(&f.dom, f.p1, ":active-view-transition-type(a)"));
    assert_eq!(compile(":playing").specificity, Specificity::new(0, 1, 0));
    assert!(!matches(&f.dom, f.p1, "::-webkit-foo"));
    assert!(!matches(&f.dom, f.p1, "::-webkit-foo:hover"));
    assert_eq!(
        compile("::-webkit-foo").pseudo_element,
        Some(PseudoElement::Never)
    );
    assert!(matches(&f.dom, f.p1, ":-webkit-any(.first, .second)"));
    assert!(matches(&f.dom, f.div, ":-webkit-any(#main, .nope)"));
    assert_eq!(
        compile(":-webkit-any(#main, .first)").specificity,
        Specificity::new(0, 1, 0)
    );
    let list = parse(
        ".a, video::cue(b), input::-webkit-search-cancel-button, \
         li::before::marker, ::view-transition-group-children(x)",
    );
    assert_eq!(list.selectors.len(), 5);
    for bad in [
        "::-moz-foo",
        ":-moz-foo",
        "::-webkit-foo(bar)",
        ":-webkit-any(.first, :bogus)",
        "::part(l)::part(x)",
        "::marker::before",
        "::cue()",
    ] {
        assert!(
            parse_selector_list(bad, &StyleLimits::default()).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn top_level_ampersand_matches_scope() {
    let mut f = fixture();
    f.dom.set_attr(f.p1, "class", "first card");
    assert!(matches(&f.dom, f.html, "&"));
    assert!(!matches(&f.dom, f.p1, "&"));
    assert!(matches(&f.dom, f.p1, "& .card"));
    assert!(!matches(&f.dom, f.p1, "&.card"));
    assert_eq!(compile("&").specificity, Specificity::ZERO);
    assert_eq!(compile("& .card").specificity, Specificity::new(0, 1, 0));
}

#[test]
fn nth_integers_clamp() {
    let list = parse("div, li:nth-child(9999999999)");
    assert_eq!(list.selectors.len(), 2);
    let positive = compile("li:nth-child(9999999999)");
    let SelectorOp::Pseudo(PseudoClass::Nth(nth)) = positive.ops.last().expect("op") else {
        panic!("expected nth");
    };
    assert_eq!(nth.anb.b, i32::MAX);
    let negative = compile("li:nth-child(-9999999999)");
    let SelectorOp::Pseudo(PseudoClass::Nth(nth)) = negative.ops.last().expect("op") else {
        panic!("expected nth");
    };
    assert_eq!(nth.anb.b, i32::MIN);
}

#[test]
fn namespaced_attribute_names() {
    let mut namespaces = NamespaceMap::default();
    namespaces.declare("xlink url(http://www.w3.org/1999/xlink)");
    let parse_ns = |input: &str| {
        parse_selector_list_with_namespaces(input, &StyleLimits::default(), &namespaces)
    };
    for good in ["[*|lang]", "[xlink|href]", "[|attr]"] {
        assert!(parse_ns(good).is_ok(), "{good}");
    }
    assert!(parse_ns("[other|href]").is_err());
    let mut f = fixture();
    f.dom.set_attr(f.p1, "lang", "en");
    assert!(matches(&f.dom, f.p1, "[*|lang]"));
    assert!(matches(&f.dom, f.p1, "[|lang]"));
}

#[test]
fn pseudo_element_must_be_in_last_compound() {
    for input in [
        ".a::after *",
        ".a::before > b",
        ".a::after + b",
        ".a::after b",
        "::after ~ .a",
    ] {
        assert!(
            parse_selector_list(input, &StyleLimits::default()).is_err(),
            "{input}"
        );
    }
    for input in [
        ".a > .b::after",
        ".a::after",
        "::slotted(x)::before",
        "::before:hover",
    ] {
        assert!(compile(input).pseudo_element.is_some(), "{input}");
    }
    let forgiving = parse(":is(.a::after *, .b)");
    let selector = forgiving.selectors.first().expect("selector");
    let SelectorOp::Is(list) = selector.ops.first().expect("op") else {
        panic!("expected :is()");
    };
    assert_eq!(list.len(), 1);
    assert!(parse_selector_list(".a::after *, .b", &StyleLimits::default()).is_err());
}

#[test]
fn standard_pseudo_elements() {
    let list = parse("*, ::after, ::before, ::backdrop, ::file-selector-button");
    assert_eq!(list.selectors.len(), 5);
    assert_eq!(list.selectors[0].pseudo_element, None);
    assert_eq!(list.selectors[1].pseudo_element, Some(PseudoElement::After));
    assert_eq!(
        list.selectors[2].pseudo_element,
        Some(PseudoElement::Before)
    );
    assert_eq!(
        list.selectors[3].pseudo_element,
        Some(PseudoElement::Backdrop)
    );
    assert_eq!(
        list.selectors[4].pseudo_element,
        Some(PseudoElement::FileSelectorButton)
    );
    let cases = [
        ("::details-content", PseudoElement::DetailsContent),
        ("::grammar-error", PseudoElement::GrammarError),
        ("::view-transition", PseudoElement::ViewTransition),
        (
            "::view-transition-group(root)",
            PseudoElement::ViewTransition,
        ),
        ("::checkmark", PseudoElement::Checkmark),
        ("::slotted(span)", PseudoElement::Slotted),
        ("::highlight(match)", PseudoElement::Highlight),
        ("::PART(foo)", PseudoElement::Part),
    ];
    for (source, element) in cases {
        assert_eq!(compile(source).pseudo_element, Some(element), "{source}");
    }
    for bogus in ["::bogus", "::bogus(x)"] {
        assert_eq!(
            parse_selector_list(bogus, &StyleLimits::default()).unwrap_err(),
            SelectorParseError::UnknownPseudoElement
        );
    }
}

struct ScopedDom<'a> {
    dom: &'a TestDom,
    root_calls: std::cell::Cell<usize>,
}

impl DomView for ScopedDom<'_> {
    fn node_count(&self) -> usize {
        self.dom.node_count()
    }
    fn root(&self) -> NodeId {
        self.root_calls.set(self.root_calls.get() + 1);
        self.dom.root()
    }
    fn parent(&self, node: NodeId) -> Option<NodeId> {
        self.dom.parent(node)
    }
    fn first_child(&self, node: NodeId) -> Option<NodeId> {
        self.dom.first_child(node)
    }
    fn last_child(&self, node: NodeId) -> Option<NodeId> {
        self.dom.last_child(node)
    }
    fn prev_sibling(&self, node: NodeId) -> Option<NodeId> {
        self.dom.prev_sibling(node)
    }
    fn next_sibling(&self, node: NodeId) -> Option<NodeId> {
        self.dom.next_sibling(node)
    }
    fn is_element(&self, node: NodeId) -> bool {
        self.dom.is_element(node)
    }
    fn is_text(&self, node: NodeId) -> bool {
        self.dom.is_text(node)
    }
    fn is_empty_for_pseudo(&self, node: NodeId) -> bool {
        self.dom.is_empty_for_pseudo(node)
    }
    fn tag_name(&self, node: NodeId) -> Option<&str> {
        self.dom.tag_name(node)
    }
    fn tag_atom(&self, node: NodeId) -> Option<crate::AtomId> {
        self.dom.tag_atom(node)
    }
    fn namespace(&self, node: NodeId) -> NamespaceId {
        self.dom.namespace(node)
    }
    fn id_str(&self, node: NodeId) -> Option<&str> {
        self.dom.id_str(node)
    }
    fn id_atom(&self, node: NodeId) -> Option<crate::AtomId> {
        self.dom.id_atom(node)
    }
    fn has_class(&self, node: NodeId, class: &str, ci: bool) -> bool {
        self.dom.has_class(node, class, ci)
    }
    fn for_each_class(&self, node: NodeId, f: &mut dyn FnMut(&str)) {
        self.dom.for_each_class(node, f)
    }
    fn attr_value(&self, node: NodeId, name: &str) -> Option<&str> {
        self.dom.attr_value(node, name)
    }
    fn element_state(&self, node: NodeId) -> ElementState {
        self.dom.element_state(node)
    }
    fn inline_style(&self, node: NodeId) -> Option<&str> {
        self.dom.inline_style(node)
    }
}

#[test]
fn scoped_has_does_not_walk_unrelated_subtrees() {
    let mut f = fixture();
    f.dom.set_attr(f.span, "class", "y");
    let unrelated = f.dom.create_element("section");
    let deep = f.dom.create_element("em");
    f.dom.set_attr(deep, "class", "deep");
    f.dom.append_child(unrelated, deep);
    f.dom.append_child(f.html, unrelated);
    let scoped = ScopedDom {
        dom: &f.dom,
        root_calls: std::cell::Cell::new(0),
    };
    let has = |node: NodeId, source: &str| {
        let selector = compile(source);
        matches_selector(&scoped, node, &selector, &MatchContext::default())
    };
    assert!(has(f.div, ":has(> .first)"));
    assert!(!has(unrelated, ":has(> .first)"));
    assert!(has(f.p2, ":has(+ .y)"));
    assert!(!has(f.p1, ":has(+ .y)"));
    assert!(!has(f.div, ":has(.deep)"));
    assert!(has(unrelated, ":has(.deep)"));
    assert_eq!(scoped.root_calls.get(), 0);
}

#[test]
fn hex_escapes_in_identifiers() {
    assert_eq!(
        compile(".\\31 a").rightmost_key().to_owned_key(),
        RightmostKey::Class("1a".to_owned())
    );
    assert_eq!(
        compile("#a\\:b").rightmost_key().to_owned_key(),
        RightmostKey::Id("a:b".to_owned())
    );
    assert_eq!(
        compile("[data\\:x]").extract_features().attrs,
        vec!["data:x".to_owned()]
    );
    let mut dom = TestDom::new();
    let node = dom.create_element("div");
    dom.set_attr(node, "id", "a:b");
    dom.set_attr(node, "class", "1a");
    dom.set_attr(node, "data:x", "yes");
    dom.append_child(dom.root(), node);
    assert!(matches(&dom, node, ".\\31 a"));
    assert!(matches(&dom, node, "#a\\:b"));
    assert!(matches(&dom, node, "[data\\:x=yes]"));
}

#[test]
fn comments_inside_selectors() {
    let f = fixture();
    assert!(matches(&f.dom, f.p1, "div /* c */ > .first"));
    assert!(matches(&f.dom, f.p1, "div /* , */ > .first"));
    assert!(matches(&f.dom, f.div, "/* lead */ div"));
    assert!(matches(&f.dom, f.div, "div /* trailing"));
    assert!(matches(&f.dom, f.div, "[data-x /* c */ = abc i]"));
    assert_eq!(compile("div /* c */ .first").ops.len(), 3);
}

#[test]
fn rule_feature_set_invalidation_scopes() {
    let scope = |self_dirty, descendants, siblings| InvalidationScope {
        self_dirty,
        descendants,
        next_siblings: 0,
        siblings,
        parent_children: false,
        document: false,
    };
    let mut features = RuleFeatureSet::default();
    features.collect_selectors([&compile(".self")]);
    let set = features.invalidation_for_class("self").unwrap();
    assert_eq!(set, scope(true, false, false));
    features.collect_selectors([&compile(".anc .child")]);
    let anc = features.invalidation_for_class("anc").unwrap();
    assert_eq!(anc, scope(false, true, false));
    let child = features.invalidation_for_class("child").unwrap();
    assert_eq!(child, scope(true, false, false));
    features.collect_selectors([&compile("#prev + .next")]);
    let prev = features.invalidation_for_id("prev").unwrap();
    assert_eq!(
        prev,
        InvalidationScope {
            next_siblings: 1,
            ..scope(false, false, false)
        }
    );
    let next = features.invalidation_for_class("next").unwrap();
    assert_eq!(next, scope(true, false, false));
    features.collect_selectors([&compile(".a + .b .c")]);
    let scope_of =
        |features: &RuleFeatureSet, class: &str| features.invalidation_for_class(class).unwrap();
    assert_eq!(
        scope_of(&features, "a"),
        InvalidationScope {
            next_siblings: 1,
            ..scope(false, false, false)
        }
    );
    assert_eq!(scope_of(&features, "b"), scope(false, true, false));
    assert_eq!(scope_of(&features, "c"), scope(true, false, false));
    features.collect_selectors([&compile("[data-x] .y:hover")]);
    let attr = features.invalidation_for_attr("data-x").unwrap();
    assert_eq!(attr, scope(false, true, false));
    assert!(features.invalidation_for_class("missing").is_none());
}

/// Cached matching must give the same answer as a plain search for every element, in any order.
#[test]
fn cached_ancestor_search_matches_plain_search() {
    let mut dom = TestDom::new();
    let mut nodes = vec![dom.root()];
    let mut seed = 7u32;
    for _ in 0..400 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let back = (seed >> 8) as usize % nodes.len().min(4);
        let parent = nodes[nodes.len() - 1 - back];
        let node = dom.create_element(["div", "p", "div"][(seed >> 12) as usize % 3]);
        let class = ["a", "b", "c", "a b", "d", "", "", ""][(seed >> 20) as usize % 8];
        dom.set_attr(node, "class", class);
        if seed.is_multiple_of(11) {
            dom.set_attr(
                node,
                "lang",
                ["en", "en-US", "fr", ""][(seed >> 5) as usize % 4],
            );
        }
        dom.append_child(parent, node);
        nodes.push(node);
    }
    let css = ".a *, .a .b, .a .b .c, .a > .b .c, :is(.a .b, .d *) .c, :not(.a *), \
               .b:not(.a .d *), .a ~ .b *, .d :has(.c) .b, :scope .b, :scope .a .c, \
               :lang(en), :lang(fr), .a:not(:lang(en-US)) .b, .a ~ .b, .a ~ .b ~ .c, \
               :nth-child(2n+1), :nth-last-child(3n), :nth-of-type(2n), :nth-last-of-type(2n+1), \
               :nth-child(-n+2) .b, :nth-last-child(2) ~ .a, .a:has(:nth-child(2) ~ .b)";
    let list = parse_selector_list(css, &StyleLimits::default()).expect("selectors");
    let scopes = [None, Some(nodes[1]), Some(nodes[40]), None];
    let mut cache = MatchCache::default();
    let mut hits = 0;
    for scope_root in scopes {
        let ctx = MatchContext {
            scope_root,
            ..MatchContext::default()
        };
        for &node in nodes.iter().chain(nodes.iter().rev()) {
            for (at, selector) in list.selectors.iter().enumerate() {
                let plain = matches_selector(&dom, node, selector, &ctx);
                let cached =
                    matches_selector_with_has_cache(&dom, node, selector, &ctx, &mut cache);
                assert_eq!(
                    plain, cached,
                    "selector {at} node {node:?} scope {scope_root:?}"
                );
                hits += usize::from(plain);
            }
        }
    }
    assert!(
        hits > 1000,
        "the tree should produce many matches, got {hits}"
    );
}

#[test]
fn dir_pseudo_parses_and_prefilters() {
    let limits = StyleLimits::default();
    for ok in [
        ":dir(ltr)",
        ":dir(rtl)",
        ":dir(LTR)",
        ":dir( /*c*/ rtl /*c*/ )",
        ":dir(\\72 tl)",
        ":dir(foo)",
    ] {
        let list = parse_selector_list(ok, &limits).unwrap();
        assert_eq!(
            list.selectors[0].specificity,
            Specificity::new(0, 1, 0),
            "{ok}"
        );
    }
    for bad in [":dir()", ":dir(\"ltr\")", ":dir(ltr rtl)", ":dir(, )"] {
        assert!(parse_selector_list(bad, &limits).is_err(), "{bad}");
    }
    assert!(crate::conditional::eval_supports_condition(
        "selector(:dir(ltr))",
        &limits
    ));
    let presence = scan_doc_presence(&TestDom::new());
    let mut out = String::new();
    assert_eq!(
        filter_selector_list_text(":dir(rtl)", &presence, &limits, &mut out),
        FilteredSelector::AllAlive
    );
}

#[test]
fn dir_pseudo_matches_html_directionality() {
    type Spec = (
        &'static str,
        usize,
        &'static [(&'static str, &'static str)],
        &'static str,
    );
    let cases: &[(&str, &[Spec], usize, &str, bool)] = &[
        (
            "attr-rtl",
            &[("div", 0, &[("dir", "RTL")], "")],
            1,
            ":dir(rtl)",
            true,
        ),
        (
            "attr-ltr",
            &[("div", 0, &[("dir", "ltr")], "")],
            1,
            ":dir(ltr)",
            true,
        ),
        (
            "css-direction-ignored",
            &[("div", 0, &[("style", "direction: rtl")], "")],
            1,
            ":dir(rtl)",
            false,
        ),
        (
            "inherit",
            &[("div", 0, &[("dir", "rtl")], ""), ("span", 1, &[], "")],
            2,
            ":dir(rtl)",
            true,
        ),
        (
            "invalid-inherits",
            &[
                ("div", 0, &[("dir", "rtl")], ""),
                ("span", 1, &[("dir", "foo")], ""),
            ],
            2,
            ":dir(rtl)",
            true,
        ),
        ("root-ltr", &[("html", 0, &[], "")], 1, ":dir(ltr)", true),
        (
            "unknown-ident",
            &[("div", 0, &[("dir", "rtl")], "")],
            1,
            ":dir(foo)",
            false,
        ),
        (
            "not-unknown-ident",
            &[("div", 0, &[], "")],
            1,
            ":not(:dir(foo))",
            true,
        ),
        ("bdi-auto", &[("bdi", 0, &[], "שלום")], 1, ":dir(rtl)", true),
        (
            "bdi-invalid-auto",
            &[("bdi", 0, &[("dir", "foo")], "hello")],
            1,
            ":dir(ltr)",
            true,
        ),
        (
            "bdi-valid-dir",
            &[("bdi", 0, &[("dir", "rtl")], "hello")],
            1,
            ":dir(rtl)",
            true,
        ),
        (
            "tel-input-ltr",
            &[
                ("div", 0, &[("dir", "rtl")], ""),
                ("input", 1, &[("type", "tel")], ""),
            ],
            2,
            ":dir(ltr)",
            true,
        ),
        (
            "text-input-inherits",
            &[("div", 0, &[("dir", "rtl")], ""), ("input", 1, &[], "")],
            2,
            ":dir(rtl)",
            true,
        ),
        (
            "tel-input-dir",
            &[("input", 0, &[("type", "tel"), ("dir", "rtl")], "")],
            1,
            ":dir(rtl)",
            true,
        ),
        (
            "auto-tree-order",
            &[
                ("div", 0, &[("dir", "auto")], ""),
                ("span", 1, &[], "123"),
                ("span", 1, &[], "אבג"),
            ],
            1,
            ":dir(rtl)",
            true,
        ),
        (
            "auto-ltr-first",
            &[("div", 0, &[("dir", "auto")], "abc אבג")],
            1,
            ":dir(ltr)",
            true,
        ),
        (
            "auto-skips-bdi",
            &[
                ("div", 0, &[("dir", "auto")], ""),
                ("bdi", 1, &[], "שלום"),
                ("span", 1, &[], "abc"),
            ],
            1,
            ":dir(ltr)",
            true,
        ),
        (
            "auto-skips-script",
            &[
                ("div", 0, &[("dir", "auto")], ""),
                ("script", 1, &[], "שלום"),
                ("span", 1, &[], "abc"),
            ],
            1,
            ":dir(ltr)",
            true,
        ),
        (
            "auto-skips-style",
            &[
                ("div", 0, &[("dir", "auto")], ""),
                ("style", 1, &[], "שלום"),
                ("span", 1, &[], "abc"),
            ],
            1,
            ":dir(ltr)",
            true,
        ),
        (
            "auto-skips-textarea",
            &[
                ("div", 0, &[("dir", "auto")], ""),
                ("textarea", 1, &[], "שלום"),
                ("span", 1, &[], "abc"),
            ],
            1,
            ":dir(ltr)",
            true,
        ),
        (
            "auto-skips-dir",
            &[
                ("div", 0, &[("dir", "auto")], ""),
                ("span", 1, &[("dir", "rtl")], "שלום"),
                ("span", 1, &[], "abc"),
            ],
            1,
            ":dir(ltr)",
            true,
        ),
        (
            "auto-skips-auto",
            &[
                ("div", 0, &[("dir", "auto")], ""),
                ("span", 1, &[("dir", "auto")], "שלום"),
                ("span", 1, &[], "abc"),
            ],
            1,
            ":dir(ltr)",
            true,
        ),
        (
            "auto-invalid-not-skipped",
            &[
                ("div", 0, &[("dir", "auto")], ""),
                ("span", 1, &[("dir", "foo")], "שלום"),
            ],
            1,
            ":dir(rtl)",
            true,
        ),
        (
            "auto-none-ltr-under-rtl",
            &[
                ("div", 0, &[("dir", "rtl")], ""),
                ("div", 1, &[("dir", "auto")], "123"),
            ],
            2,
            ":dir(ltr)",
            true,
        ),
        (
            "input-auto-rtl",
            &[("input", 0, &[("dir", "auto"), ("value", "שלום")], "")],
            1,
            ":dir(rtl)",
            true,
        ),
        (
            "input-auto-ltr",
            &[("input", 0, &[("dir", "auto"), ("value", "abc")], "")],
            1,
            ":dir(ltr)",
            true,
        ),
        (
            "input-auto-none",
            &[("input", 0, &[("dir", "auto"), ("value", "123")], "")],
            1,
            ":dir(ltr)",
            true,
        ),
        (
            "checkbox-auto-ignores-value",
            &[(
                "input",
                0,
                &[("dir", "auto"), ("type", "checkbox"), ("value", "שלום")],
                "",
            )],
            1,
            ":dir(ltr)",
            true,
        ),
        (
            "number-auto-ignores-value",
            &[(
                "input",
                0,
                &[("dir", "auto"), ("type", "number"), ("value", "שלום")],
                "",
            )],
            1,
            ":dir(ltr)",
            true,
        ),
        (
            "datetime-local-auto-ignores-value",
            &[(
                "input",
                0,
                &[
                    ("dir", "auto"),
                    ("type", "datetime-local"),
                    ("value", "שלום"),
                ],
                "",
            )],
            1,
            ":dir(ltr)",
            true,
        ),
        (
            "email-auto-reads-value",
            &[(
                "input",
                0,
                &[("dir", "auto"), ("type", "email"), ("value", "שלום")],
                "",
            )],
            1,
            ":dir(rtl)",
            true,
        ),
        (
            "textarea-auto-rtl",
            &[("textarea", 0, &[("dir", "auto")], "שלום")],
            1,
            ":dir(rtl)",
            true,
        ),
        (
            "textarea-auto-none",
            &[("textarea", 0, &[("dir", "auto")], "123")],
            1,
            ":dir(ltr)",
            true,
        ),
    ];
    for &(name, nodes, target, selector, expected) in cases {
        let mut dom = TestDom::new();
        let mut ids = vec![dom.root()];
        for &(tag, parent, attrs, text) in nodes {
            let id = dom.create_element(tag);
            for &(attr, value) in attrs {
                dom.set_attr(id, attr, value);
            }
            dom.append_child(ids[parent], id);
            if !text.is_empty() {
                let text_node = dom.create_text(text);
                dom.append_child(id, text_node);
            }
            ids.push(id);
        }
        assert_eq!(matches(&dom, ids[target], selector), expected, "{name}");
    }
}

#[test]
fn dir_pseudo_ignores_non_html_namespace_and_follows_shadow_host() {
    let mut dom = TestDom::new();
    let host = dom.create_element("div");
    dom.set_attr(host, "dir", "rtl");
    dom.append_child(dom.root(), host);
    let svg = dom.create_element("svg");
    dom.set_namespace(svg, crate::dom::NamespaceId::Svg);
    dom.set_attr(svg, "dir", "ltr");
    dom.append_child(host, svg);
    assert!(matches(&dom, svg, ":dir(rtl)"));
    let ltr_host = dom.create_element("div");
    dom.append_child(dom.root(), ltr_host);
    let svg2 = dom.create_element("svg");
    dom.set_namespace(svg2, crate::dom::NamespaceId::Svg);
    dom.set_attr(svg2, "dir", "rtl");
    dom.append_child(ltr_host, svg2);
    assert!(matches(&dom, svg2, ":dir(ltr)"));
    let shadow_root = dom.create_element("shadow-root");
    dom.append_child(host, shadow_root);
    let inner = dom.create_element("span");
    dom.append_child(shadow_root, inner);
    let view = ShadowView {
        dom: &dom,
        host,
        shadow_root,
    };
    assert!(matches_selector(
        &view,
        inner,
        &compile(":dir(rtl)"),
        &MatchContext::default()
    ));
}

#[test]
fn attribute_contains_agrees_with_str_contains() {
    let long = "ab".repeat(20);
    let values = [
        "",
        "a",
        "ab",
        "aab",
        "abab-x",
        "xx é ab",
        "aaaaab",
        long.as_str(),
    ];
    let needles = [
        "a",
        "ab",
        "b",
        "aab",
        "é",
        "x é",
        "abab-xy",
        "zz",
        long.as_str(),
    ];
    for value in values {
        let mut dom = TestDom::new();
        let node = dom.create_element("i");
        dom.set_attr(node, "data-v", value);
        dom.append_child(dom.root(), node);
        for needle in needles {
            let selector = format!("[data-v*=\"{needle}\"]");
            assert_eq!(
                matches(&dom, node, &selector),
                value.contains(needle),
                "{selector} on {value:?}"
            );
        }
    }
}

struct ShadowView<'a> {
    dom: &'a TestDom,
    host: NodeId,
    shadow_root: NodeId,
}

impl DomView for ShadowView<'_> {
    fn node_count(&self) -> usize {
        self.dom.node_count()
    }
    fn root(&self) -> NodeId {
        self.dom.root()
    }
    fn parent(&self, node: NodeId) -> Option<NodeId> {
        self.dom.parent(node)
    }
    fn first_child(&self, node: NodeId) -> Option<NodeId> {
        self.dom.first_child(node)
    }
    fn last_child(&self, node: NodeId) -> Option<NodeId> {
        self.dom.last_child(node)
    }
    fn prev_sibling(&self, node: NodeId) -> Option<NodeId> {
        self.dom.prev_sibling(node)
    }
    fn next_sibling(&self, node: NodeId) -> Option<NodeId> {
        self.dom.next_sibling(node)
    }
    fn has_shadow_roots(&self) -> bool {
        true
    }
    fn shadow_host(&self, node: NodeId) -> Option<NodeId> {
        (node == self.host).then_some(self.host)
    }
    fn is_element(&self, node: NodeId) -> bool {
        node != self.shadow_root && self.dom.is_element(node)
    }
    fn is_text(&self, node: NodeId) -> bool {
        node != self.shadow_root && self.dom.is_text(node)
    }
    fn is_empty_for_pseudo(&self, node: NodeId) -> bool {
        self.dom.is_empty_for_pseudo(node)
    }
    fn tag_name(&self, node: NodeId) -> Option<&str> {
        if node == self.shadow_root {
            None
        } else {
            self.dom.tag_name(node)
        }
    }
    fn namespace(&self, node: NodeId) -> NamespaceId {
        self.dom.namespace(node)
    }
    fn id_str(&self, node: NodeId) -> Option<&str> {
        self.dom.id_str(node)
    }
    fn has_class(&self, node: NodeId, c: &str, ci: bool) -> bool {
        self.dom.has_class(node, c, ci)
    }
    fn for_each_class(&self, node: NodeId, f: &mut dyn FnMut(&str)) {
        self.dom.for_each_class(node, f)
    }
    fn attr_value(&self, node: NodeId, a: &str) -> Option<&str> {
        self.dom.attr_value(node, a)
    }
    fn element_state(&self, node: NodeId) -> ElementState {
        self.dom.element_state(node)
    }
    fn inline_style(&self, node: NodeId) -> Option<&str> {
        self.dom.inline_style(node)
    }
}

#[test]
fn nested_host_parent_matches_in_a_shadow_tree() {
    let mut dom = TestDom::new();
    let host = dom.create_element("x-host");
    dom.append_child(dom.root(), host);
    let shadow_root = dom.create_element("shadow-root");
    dom.append_child(host, shadow_root);
    let inner = dom.create_element("span");
    dom.set_attr(inner, "class", "inner");
    dom.append_child(shadow_root, inner);
    let view = ShadowView {
        dom: &dom,
        host,
        shadow_root,
    };
    let limits = StyleLimits::default();
    let parent = NestingParent::from_selectors(
        parse_selector_list(":host", &limits).unwrap().selectors,
        None,
    );
    let mixed = parse_selector_list("p, #a::before", &limits).unwrap();
    let mixed = NestingParent::from_selectors(mixed.selectors, None);
    let mut child = Vec::new();
    let names = NamespaceMap::default();
    parse_selector_list_nesting_into("& b", &limits, &names, &mixed, &mut child).unwrap();
    let plain = parse_selector_list("p b", &limits).unwrap();
    assert_eq!(child[0].specificity, plain.selectors[0].specificity);
    let mut nested = Vec::new();
    parse_selector_list_nesting_into(
        "& .inner",
        &limits,
        &NamespaceMap::default(),
        &parent,
        &mut nested,
    )
    .unwrap();
    assert!(matches_selector(
        &view,
        inner,
        &nested[0],
        &MatchContext::default()
    ));
    assert!(!matches_selector(
        &view,
        host,
        &nested[0],
        &MatchContext::default()
    ));
}
