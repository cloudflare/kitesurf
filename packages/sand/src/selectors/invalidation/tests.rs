mod random_tests;
use super::*;
use crate::cascade::{build_rule_index, resolve_document};
use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, TestDom};
use crate::limits::{SandConfig, StyleLimits};
use crate::selectors::parse_selector_list;

fn parse_one(input: &str) -> CompiledSelector {
    let mut list = parse_selector_list(input, &StyleLimits::default()).unwrap();
    assert_eq!(list.selectors.len(), 1);
    list.selectors.remove(0)
}

#[test]
fn entry_cap_bounds_memory_and_invalidates_conservatively() {
    let mut features = RuleFeatureSet::default();
    for index in 0..MAX_INVALIDATION_ENTRIES + 1 {
        features.record(
            KeyKind::Class,
            &format!("c{index}"),
            Relation::SelfNode,
            &Feature::Any,
        );
    }
    assert!(features.overflowed);
    assert_eq!(features.entry_count, 0);
    assert!(features.classes.is_empty() && features.ids.is_empty() && features.attrs.is_empty());
    let full = InvalidationScope {
        self_dirty: true,
        descendants: true,
        next_siblings: u16::MAX,
        siblings: true,
        parent_children: true,
        document: true,
    };
    assert_eq!(features.scope_for_class("never-seen"), full);
    assert_eq!(features.scope_for_id("never-seen"), full);
    assert_eq!(features.scope_for_attr("never-seen"), full);
}

#[test]
fn under_cap_keeps_exact_scopes() {
    let mut features = RuleFeatureSet::default();
    features.collect_selectors([&parse_one(".anc .child")]);
    assert!(!features.overflowed);
    assert_eq!(features.entry_count, 2);
    assert_eq!(
        features.scope_for_class("missing"),
        InvalidationScope::default()
    );
    assert!(features.scope_for_class("anc").descendants);
    assert!(features.scope_for_class("child").self_dirty);
    assert_eq!(
        features.scope_for_class("missing"),
        InvalidationScope::default()
    );
}

#[test]
fn broad_feature_insertions_respect_entry_cap() {
    let mut features = RuleFeatureSet::default();
    let scope = InvalidationScope {
        descendants: true,
        ..InvalidationScope::default()
    };
    for i in 0..MAX_INVALIDATION_ENTRIES + 1_000 {
        features.add_class_scope(&format!("c{i}"), scope);
    }
    assert!(
        features.overflowed
            && features.classes.is_empty()
            && features.ids.is_empty()
            && features.attrs.is_empty()
    );
    assert!(features.classes.len() <= MAX_INVALIDATION_ENTRIES);
    assert_eq!(features.scope_for_class("c0"), full_scope());
}

#[test]
fn attribute_lookup_folds_case() {
    let mut features = RuleFeatureSet::default();
    features.collect_selectors([&parse_one("[data-x] .y")]);
    let lower = features.scope_for_attr("data-x");
    assert!(lower.descendants);
    assert_eq!(features.scope_for_attr("DATA-X"), lower);
    let mut part = RuleFeatureSet::default();
    part.collect_selectors([&parse_one("::part(foo)")]);
    assert!(part.scope_for_attr("part").self_dirty);
    assert_eq!(part.scope_for_attr("foo"), InvalidationScope::default());
}

fn marks<D: DomView>(
    css: &str,
    dom: &D,
    node: NodeId,
    change: Change<'_>,
) -> Vec<(NodeId, DirtyMark)> {
    let cfg = SandConfig::default();
    let media = DefaultMediaEnv::default();
    let sheets = [css];
    let index = build_rule_index(&cfg.ua_stylesheet, &sheets, &media, &cfg.limits);
    let mut out = Vec::new();
    index
        .feature_set()
        .for_each_dirty(dom, node, change, &mut |id, kind| out.push((id, kind)));
    out
}

fn covered(dom: &TestDom, marks: &[(NodeId, DirtyMark)]) -> Vec<NodeId> {
    let mut out = Vec::new();
    for &(node, kind) in marks {
        out.push(node);
        if kind == DirtyMark::Subtree {
            let mut stack: Vec<NodeId> = dom.first_child(node).into_iter().collect();
            while let Some(current) = stack.pop() {
                out.push(current);
                stack.extend(dom.first_child(current));
                if let Some(next) = dom.next_sibling(current) {
                    stack.push(next);
                }
            }
        }
    }
    out
}

fn display_differs(
    css: &str,
    dom: &TestDom,
    before: &crate::cascade::DocumentStyles,
) -> Vec<NodeId> {
    let cfg = SandConfig::default();
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let fresh = resolve_document(dom, &media, &fonts, &cfg, &[css]);
    let mut out = Vec::new();
    let mut stack = vec![dom.root()];
    while let Some(node) = stack.pop() {
        if dom.is_element(node) {
            let old = before.style_for(node.as_usize());
            let new = fresh.style_for(node.as_usize());
            if before.pool.serialize_property(old, "display")
                != fresh.pool.serialize_property(new, "display")
            {
                out.push(node);
            }
        }
        if let Some(child) = dom.first_child(node) {
            stack.push(child);
        }
        if let Some(next) = dom.next_sibling(node) {
            stack.push(next);
        }
    }
    out
}

#[test]
fn class_change_marks_only_subject_matches() {
    let css = ".dark p { display: flex }";
    let mut dom = TestDom::new();
    let root = dom.root();
    let body = dom.create_element("body");
    dom.append_child(root, body);
    let p = dom.create_element("p");
    dom.append_child(body, p);
    let other = dom.create_element("div");
    dom.append_child(body, other);
    let cfg = SandConfig::default();
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let before = resolve_document(&dom, &media, &fonts, &cfg, &[css]);
    dom.set_attr(body, "class", "dark");
    let found = marks(css, &dom, body, Change::Class("dark"));
    let marked = covered(&dom, &found);
    let differs = display_differs(css, &dom, &before);
    assert!(differs.contains(&p));
    for node in differs {
        assert!(marked.contains(&node), "missing {node:?}");
    }
    assert!(marked.contains(&p));
    assert!(!marked.contains(&other) && !marked.contains(&body));
}

#[test]
fn has_marks_anchor_and_not_unrelated_siblings() {
    let css = ".p:has(.a) { display: flex } .p:has(+ .b) { display: block }";
    let mut dom = TestDom::new();
    let root = dom.root();
    let anchor = dom.create_element("div");
    dom.set_attr(anchor, "class", "p");
    dom.append_child(root, anchor);
    let child = dom.create_element("span");
    dom.append_child(anchor, child);
    let unrelated = dom.create_element("div");
    dom.set_attr(unrelated, "class", "p");
    dom.append_child(root, unrelated);
    let cfg = SandConfig::default();
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let before = resolve_document(&dom, &media, &fonts, &cfg, &[css]);
    dom.set_attr(child, "class", "a");
    let found = marks(css, &dom, child, Change::Class("a"));
    let marked = covered(&dom, &found);
    let differs = display_differs(css, &dom, &before);
    assert!(differs.contains(&anchor));
    assert!(marked.contains(&anchor));
    assert!(!marked.contains(&unrelated));
}

#[test]
fn inserted_subtree_without_inner_feature_marks_nothing() {
    let css = ".p:has(.a) { display: flex }";
    let mut dom = TestDom::new();
    let root = dom.root();
    let anchor = dom.create_element("div");
    dom.set_attr(anchor, "class", "p");
    dom.append_child(root, anchor);
    let inserted = dom.create_element("div");
    dom.append_child(anchor, inserted);
    let found = marks(css, &dom, inserted, Change::Subtree);
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn empty_children_change_marks_only_a_non_host() {
    let css = "div:empty { display: flex }";
    let mut dom = TestDom::new();
    let root = dom.root();
    let div = dom.create_element("div");
    dom.append_child(root, div);
    let found = marks(css, &dom, div, Change::Children);
    assert_eq!(found, vec![(div, DirtyMark::SelfOnly)]);
}
