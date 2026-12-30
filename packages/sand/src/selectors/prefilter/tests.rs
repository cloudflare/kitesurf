use super::super::ElementState;
use super::*;
use crate::dom::{DomView, TestDom};
use crate::selectors::scan_doc_presence;

fn filter_selector_list_text(
    raw: &str,
    presence: &DocPresence,
    out: &mut String,
) -> FilteredSelector {
    filter_selector_list_text_limits(raw, presence, &StyleLimits::default(), out)
}

fn selector_text_may_match(raw: &str, presence: &DocPresence) -> bool {
    let max_depth = func_depth_limit(&StyleLimits::default());
    any_branch_may_match(raw, presence, 0, max_depth)
}

fn presence(state: ElementState) -> DocPresence {
    let mut dom = TestDom::new();
    let root = dom.root();
    let span = dom.create_element("span");
    dom.set_attr(span, "id", "main");
    dom.set_attr(span, "class", "present sm:flex");
    dom.set_attr(span, "data-role", "hero");
    dom.set_state(span, state);
    dom.append_child(root, span);
    scan_doc_presence(&dom)
}

#[test]
fn selector_depth_limit_keeps_branches_alive() {
    let p = presence(ElementState::EMPTY);
    let zero = StyleLimits {
        max_selector_depth: 0,
        ..StyleLimits::default()
    };
    let deep_span = format!("{}span{}", ":is(".repeat(20), ")".repeat(20));
    let deep_missing = format!("{}.missing{}", ":is(".repeat(20), ")".repeat(20));
    let mut out = String::new();
    assert_eq!(
        filter_selector_list_text_limits(&deep_span, &p, &zero, &mut out),
        FilteredSelector::AllAlive
    );
    assert_eq!(
        filter_selector_list_text_limits(&deep_missing, &p, &zero, &mut out),
        FilteredSelector::AllAlive
    );
    assert_eq!(
        filter_selector_list_text_limits(&deep_missing, &p, &StyleLimits::default(), &mut out),
        FilteredSelector::Dead
    );
}

#[test]
fn rejects_missing_tokens() {
    let p = presence(ElementState::HOVER);
    assert!(selector_text_may_match(".present", &p));
    assert!(selector_text_may_match("#main", &p));
    assert!(selector_text_may_match("span", &p));
    assert!(selector_text_may_match("[data-role]", &p));
    assert!(!selector_text_may_match(".missing", &p));
    assert!(!selector_text_may_match("div", &p));
}

#[test]
fn keeps_negated_and_functional_pseudos() {
    let p = presence(ElementState::HOVER);
    assert!(selector_text_may_match(":not(.missing)", &p));
    assert!(selector_text_may_match(":is(.present, .missing)", &p));
    assert!(selector_text_may_match("/* .missing */ .present", &p));
    assert!(selector_text_may_match(":/**/first-child", &p));
    assert!(selector_text_may_match("span:/**/:/**/before", &p));
    assert!(!selector_text_may_match(":/**/is(.missing)", &p));
    assert!(!selector_text_may_match(":has(.missing)", &p));
    assert!(selector_text_may_match(":is([a=)], .present)", &p));
    assert!(!selector_text_may_match(":is([a=)], .missing)", &p));
    assert!(!selector_text_may_match(":is(.missing, .other)", &p));
    assert!(!selector_text_may_match(":where(.missing, .other)", &p));
    assert!(selector_text_may_match(
        ":is(.present, :where(.missing, .other))",
        &p
    ));
    assert!(!selector_text_may_match(
        ":is(:where(.missing, .other), .also-missing)",
        &p
    ));
}

fn presence_with_class(tag: &str, class: &str, state: ElementState) -> DocPresence {
    let mut dom = TestDom::new();
    let root = dom.root();
    let element = dom.create_element(tag);
    dom.set_attr(element, "id", "main");
    dom.set_attr(element, "class", class);
    dom.set_state(element, state);
    dom.append_child(root, element);
    scan_doc_presence(&dom)
}

#[test]
fn prefilters_inside_has() {
    let mut out = String::new();
    let warning = presence_with_class("body", "doc-floating-warning", ElementState::EMPTY);
    let plain = presence_with_class("body", "other", ElementState::EMPTY);
    let sel = "body:has(.doc-floating-warning) [id]";
    let status = filter_selector_list_text(sel, &warning, &mut out);
    assert_eq!(status, FilteredSelector::AllAlive);
    let status = filter_selector_list_text(sel, &plain, &mut out);
    assert_eq!(status, FilteredSelector::Dead);
    let btn = presence_with_class("span", "btn", ElementState::HOVER);
    let status = filter_selector_list_text(".btn:has(:focus-visible)", &btn, &mut out);
    assert_eq!(status, FilteredSelector::Dead);
    let focused = presence_with_class("span", "btn", ElementState::FOCUS_VISIBLE);
    let status = filter_selector_list_text(".btn:has(:focus-visible)", &focused, &mut out);
    assert_eq!(status, FilteredSelector::AllAlive);
    let card = presence_with_class("div", "card present", ElementState::EMPTY);
    let dead = ".card:has(> .missing, + .also-missing)";
    let status = filter_selector_list_text(dead, &card, &mut out);
    assert_eq!(status, FilteredSelector::Dead);
    let mixed = ".card:has(> .missing, > .present)";
    let status = filter_selector_list_text(mixed, &card, &mut out);
    assert_eq!(status, FilteredSelector::AllAlive);
    let negated = ".card:not(:has(> .missing))";
    let status = filter_selector_list_text(negated, &card, &mut out);
    assert_eq!(status, FilteredSelector::AllAlive);
}

#[test]
fn doc_bloom_rejects_absent_classes() {
    use crate::selectors::DocBloom;

    let mut bloom = DocBloom::new();
    for index in 0..1500 {
        bloom.insert_str(&format!("class-{index}"));
    }
    let mut rejected = 0usize;
    for index in 0..4000 {
        if !bloom.contains_str(&format!("absent-{index}")) {
            rejected += 1;
        }
    }
    assert!(rejected * 100 > 4000 * 95, "rejected {rejected}/4000");
}

#[test]
fn keeps_escaped_idents() {
    let p = presence(ElementState::HOVER);
    assert!(selector_text_may_match(".sm\\:flex", &p));
    assert!(selector_text_may_match(".missing\\:x", &p));
    assert!(selector_text_may_match("\\64 iv", &p));
}

#[test]
fn rejects_absent_states() {
    let p = presence(ElementState::HOVER);
    assert!(selector_text_may_match(".present:hover", &p));
    assert!(!selector_text_may_match(".present:focus", &p));
    let plain = presence(ElementState::EMPTY);
    assert!(!selector_text_may_match(".present:hover", &plain));
}

#[test]
fn filters_selector_lists() {
    let p = presence(ElementState::HOVER);
    let mut out = String::new();
    let status = filter_selector_list_text("div.missing, span.present", &p, &mut out);
    assert_eq!(status, FilteredSelector::Filtered);
    assert_eq!(out, "span.present");
    let status = filter_selector_list_text("span.present, .present", &p, &mut out);
    assert_eq!(status, FilteredSelector::AllAlive);
    let status = filter_selector_list_text(".missing, #other", &p, &mut out);
    assert_eq!(status, FilteredSelector::Dead);
}

#[test]
fn respects_quotes_and_namespaces() {
    let p = presence(ElementState::HOVER);
    let mut out = String::new();
    let raw = r#"[data-role="a,b"], .missing"#;
    let status = filter_selector_list_text(raw, &p, &mut out);
    assert_eq!(status, FilteredSelector::Filtered);
    assert_eq!(out, r#"[data-role="a,b"]"#);
    assert!(!selector_text_may_match("svg|missing", &p));
}

#[test]
fn drops_unsupported_pseudo_elements() {
    let p = presence_with_class("li", "foo", ElementState::HOVER);
    let status = |raw: &str| {
        let mut out = String::new();
        filter_selector_list_text(raw, &p, &mut out)
    };
    let dead = ["input::placeholder", "::-webkit-scrollbar", "::selection"];
    assert!(dead.iter().all(|raw| status(raw) == FilteredSelector::Dead));
    let alive = [".foo::before", ".foo::after", "li::marker"];
    assert!(alive
        .iter()
        .all(|raw| status(raw) == FilteredSelector::AllAlive));
    assert!(selector_text_may_match(":not(::placeholder)", &p));
}

#[test]
fn splits_lists_only_at_top_level_commas() {
    let p = presence(ElementState::HOVER);
    let mut out = String::new();
    let status = filter_selector_list_text(".present /* , */, .missing", &p, &mut out);
    assert_eq!(status, FilteredSelector::Filtered);
    assert_eq!(out, ".present /* , */");
    let status = filter_selector_list_text(":is(.present, .missing), .missing", &p, &mut out);
    assert_eq!(status, FilteredSelector::Filtered);
    assert_eq!(out, ":is(.present, .missing)");
    let status = filter_selector_list_text(":not(.missing, .other), .missing", &p, &mut out);
    assert_eq!(status, FilteredSelector::Filtered);
    assert_eq!(out, ":not(.missing, .other)");
    assert!(selector_text_may_match(".present/* .missing */", &p));
    assert!(selector_text_may_match(
        r#":is([data-role="a,b"], .missing)"#,
        &p
    ));
    assert!(!selector_text_may_match(
        r#":is([data-role="a,b"].missing)"#,
        &p
    ));
}

#[test]
fn unterminated_selectors_stay_alive() {
    let p = presence(ElementState::HOVER);
    let mut out = String::new();
    assert!(selector_text_may_match(".present:is(.missing", &p));
    assert!(selector_text_may_match("[data-role=\"a,b", &p));
    assert!(selector_text_may_match(".present /* open", &p));
    assert!(selector_text_may_match(":not(.present, .missing", &p));
    let status = filter_selector_list_text(".present, .missing:is(.x", &p, &mut out);
    assert_eq!(status, FilteredSelector::Filtered);
    assert_eq!(out, ".present");
}

#[test]
fn dropped_branches_must_be_valid() {
    let p = presence_with_class("div", "present", ElementState::EMPTY);
    let mut out = String::new();
    let status = filter_selector_list_text("div, .absent:unknown", &p, &mut out);
    assert_eq!(status, FilteredSelector::Dead);
    let status = filter_selector_list_text("div, ::nonexistent", &p, &mut out);
    assert_eq!(status, FilteredSelector::Dead);
    for invalid in ["div, .absent >", "div, > .absent", "div, .absent > > .b"] {
        let status = filter_selector_list_text(invalid, &p, &mut out);
        assert_eq!(status, FilteredSelector::Dead, "{invalid}");
    }
    let status = filter_selector_list_text("div, .absent > .b + p", &p, &mut out);
    assert_eq!(status, FilteredSelector::Filtered);
    let status = filter_selector_list_text("div, .absent", &p, &mut out);
    assert_eq!(status, FilteredSelector::Filtered);
    assert_eq!(out, "div");
}

#[test]
fn keeps_escaped_branches_in_lists() {
    let p = presence(ElementState::HOVER);
    let mut out = String::new();
    let status = filter_selector_list_text("", &p, &mut out);
    assert_eq!(status, FilteredSelector::AllAlive);
    let status = filter_selector_list_text(",", &p, &mut out);
    assert_eq!(status, FilteredSelector::AllAlive);
    let status = filter_selector_list_text(" .present , .present ", &p, &mut out);
    assert_eq!(status, FilteredSelector::AllAlive);
    let status = filter_selector_list_text(".missing,.missing", &p, &mut out);
    assert_eq!(status, FilteredSelector::Dead);
    let status = filter_selector_list_text(".sm\\:flex, .missing", &p, &mut out);
    assert_eq!(status, FilteredSelector::Filtered);
    assert_eq!(out, ".sm\\:flex");
    let status = filter_selector_list_text(".missing, .sm\\:flex", &p, &mut out);
    assert_eq!(status, FilteredSelector::Filtered);
    assert_eq!(out, ".sm\\:flex");
}

#[test]
fn rejects_invalid_numeric_and_bare_hyphen_branches() {
    let p = presence_with_class("div", "live", ElementState::EMPTY);
    let mut out = String::new();
    let mut status = |sel: &str| filter_selector_list_text(sel, &p, &mut out);
    for sel in [
        ".live, .0",
        ".live, #0a",
        ".live, .-1",
        ".live, -1",
        ".live, #-1",
    ] {
        assert_eq!(status(sel), FilteredSelector::Dead, "{sel}");
    }
    for sel in [
        ".live, .a",
        ".live, #a",
        ".live, .-a",
        ".live, -a",
        ".live, --a",
    ] {
        assert_ne!(status(sel), FilteredSelector::Dead, "{sel}");
    }
    assert_eq!(status(".live, svg|absent"), FilteredSelector::Filtered);
    assert_eq!(out, ".live");
}
