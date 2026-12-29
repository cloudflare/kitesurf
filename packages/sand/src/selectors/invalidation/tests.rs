use super::*;
use crate::limits::StyleLimits;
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
        features.record(KeyKind::Class, &format!("c{index}"), Relation::SelfNode);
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
    assert!(features.invalidation_for_class("missing").is_none());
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
