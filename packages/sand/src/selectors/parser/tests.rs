use super::{*, SelectorFeatureFlags as F};

const TOP: ListFlags = ListFlags {
    forgiving: false,
    strict_nested: false,
    relative: false,
    in_has: false,
    allow_pseudo_element: true,
    nesting_leading: false,
    after_pseudo: None,
};

fn fast_selector_list(input: &str) -> Option<SelectorList> {
    let mut selectors = Vec::new();
    let parsed = try_parse_simple_selector_into(input, None, &mut selectors);
    parsed.then_some(SelectorList { selectors })
}

#[test]
fn simple_selector_fast_path_matches_general_parser() {
    for input in [
        ".foo",
        "#bar",
        "div",
        "div.a.b",
        "ul > li.active",
        "header nav a.link",
    ] {
        let general = parse_list(
            input,
            &StyleLimits::default(),
            0,
            TOP,
            &NamespaceMap::default(),
            None,
        )
        .unwrap()
        .remove(0);
        let fast = fast_selector_list(input).unwrap().selectors;
        assert_eq!(fast, vec![general], "{input}");
    }
}

#[test]
fn simple_selector_fast_path_rejects_complex_input() {
    for input in [
        ":hover",
        "[attr]",
        ".a\\:b",
        "div + p",
        "/*c*/.a",
        ".a,",
        ",.a",
        "h1,h2,h3,h4,h5,h6,div,span,p",
    ] {
        assert!(fast_selector_list(input).is_none(), "{input}");
    }
}

#[test]
fn simple_selector_fast_path_matches_general_parser_for_lists() {
    for input in ["h1, h2, h3", ".a > .b, #c .d"] {
        let general = parse_list(
            input,
            &StyleLimits::default(),
            0,
            TOP,
            &NamespaceMap::default(),
            None,
        )
        .unwrap();
        let fast = fast_selector_list(input).unwrap().selectors;
        assert_eq!(fast, general, "{input}");
    }
}

#[test]
fn ancestor_hash_mask_ignores_attribute_names() {
    let selector = parse_list(
        "html[data-theme=dark] .highlight .p",
        &StyleLimits::default(),
        0,
        TOP,
        &NamespaceMap::default(),
        None,
    )
    .unwrap()
    .remove(0);
    let mut expected = [0u64; 2];
    set_mask_bit(&mut expected, hash_str("html"));
    set_mask_bit(&mut expected, hash_str("highlight"));
    assert_eq!(ancestor_mask(&selector.ops), expected);
}

fn parse_one(input: &str) -> CompiledSelector {
    parse_list(
        input,
        &StyleLimits::default(),
        0,
        TOP,
        &NamespaceMap::default(),
        None,
    )
    .unwrap()
    .remove(0)
}

#[test]
fn has_propagates_requirements() {
    let missing = doc_bloom_hash("missing");
    let low = 1u64 << (missing & 63);
    let high = 1u64 << ((missing >> 6) & 63);

    let has_class = parse_one("body:has(.missing)");
    assert_ne!(has_class.doc_bloom_mask[0] & low, 0);
    assert_ne!(has_class.doc_bloom_mask[1] & high, 0);

    let has_state = parse_one(".btn:has(:focus-visible)");
    assert_eq!(has_state.required_states, ElementState::FOCUS_VISIBLE);

    let negated = parse_one(".card:not(:has(.missing))");
    assert_eq!(negated.doc_bloom_mask[0] & low, 0);
    assert_eq!(negated.doc_bloom_mask[1] & high, 0);
}

#[test]
fn ancestor_hash_mask_tracks_ancestors_across_sibling_combinators() {
    let cases: &[(&str, &[&str])] = &[
        (
            ".ant-radio-wrapper span.ant-radio + *",
            &["ant-radio-wrapper"],
        ),
        (".foo + .bar .baz", &["bar"]),
        (".parent > .a + .b > .c", &["parent", "b"]),
    ];
    for &(input, names) in cases {
        let mut expected = [0u64; 2];
        for &name in names {
            set_mask_bit(&mut expected, hash_str(name));
        }
        let selector = parse_one(input);
        assert_eq!(ancestor_mask(&selector.ops), expected, "{input}");
    }
}

#[test]
fn ancestor_hash_mask_intersects_is_branches() {
    let cases: &[(&str, &[&str])] = &[
        (":where(.space-y-4 > :not(:last-child))", &["space-y-4"]),
        (":where(.a > .b)", &["a"]),
        (":is(.a .x, .a .y)", &["a"]),
        (":is(.a .x, .c .x)", &[]),
        (":is(:is(.a .x), .a .y)", &["a"]),
        (":is(:is(.a .x), .b .y)", &[]),
        (".x:not(.a .b)", &[]),
        (":not(:is(.a .b))", &[]),
        (":is(.a .x, :not(.a .y))", &[]),
        (":has(.a .b)", &[]),
        (".p + :is(.a .b)", &["a"]),
        (".p ~ :is(.a .b)", &["a"]),
        (":is(.a .b) + .c", &["a"]),
        (":is(.p + .q)", &[]),
        (":is(.a ~ .b) .y", &["b"]),
        (":is(.a, .b) .y", &[]),
        (":is(.a, .a.b) .y", &["a"]),
        (":is(.a .b) .y", &["a", "b"]),
        (":is(.a + .b) .y", &["b"]),
        (":is(:is(.a .q), .b .q) .y", &["q"]),
        (":is(div, div.x) span", &["div"]),
        (".z :is(.a .b) .y", &["z", "a", "b"]),
        (":where(.A > .B)", &["a"]),
        (":where(DIV > .B)", &["div"]),
    ];
    for &(input, names) in cases {
        let mut expected = [0u64; 2];
        for &name in names {
            set_mask_bit(&mut expected, hash_str(name));
        }
        let selector = parse_one(input);
        assert_eq!(ancestor_mask(&selector.ops), expected, "{input}");
    }
    let empty = Arc::new(IsList::new(Vec::new().into_boxed_slice()));
    let mut walk = Walk::new(None);
    assert_eq!(
        analyze(&[SelectorOp::Is(Arc::clone(&empty))], &mut walk).ancestor,
        [0, 0]
    );
    let branch = CompiledSelector {
        ops: vec![
            SelectorOp::Class("a".into()),
            SelectorOp::Is(Arc::clone(&empty)),
        ]
        .into_boxed_slice(),
        ..parse_one(".a")
    };
    let ops = [
        SelectorOp::Combinator(Combinator::Child),
        SelectorOp::Is(Arc::new(IsList::new(Box::new([branch])))),
    ];
    let mut expected = [0u64; 2];
    set_mask_bit(&mut expected, hash_str("a"));
    assert_eq!(analyze(&ops, &mut walk).ancestor, expected);
}

#[test]
fn simple_selector_fast_path_handles_trailing_pseudos() {
    for input in [
        "div:hover",
        ".btn:focus-visible",
        ".a::before",
        ".a:after",
        "li:first-child",
        "input:disabled",
        ".x:visited",
        ".x:active",
        ".x:focus",
        ".x:checked",
        ".x:last-child",
    ] {
        let general = parse_one(input);
        let fast = fast_selector_list(input).unwrap().selectors;
        assert_eq!(fast, vec![general], "{input}");
    }
    for input in [
        ":hover",
        ".a:not(.b)",
        ".a:focus-within",
        ".a:disabled:checked",
    ] {
        assert!(fast_selector_list(input).is_none(), "{input}");
    }
}

#[test]
fn simple_selector_fast_path_rejects_pseudo_element_before_combinator() {
    for input in [
        ".a::after b",
        ".a::after > b",
        ".a::before > b",
        ".a::after>b",
    ] {
        assert!(fast_selector_list(input).is_none(), "{input}");
    }
    for input in [".a > .b::after", ".a::after", "div::before"] {
        assert!(fast_selector_list(input).is_some(), "{input}");
    }
}

#[test]
fn pseudo_names_match_case_insensitively_and_unescaped() {
    let pairs = [
        (":HOVER", ":hover"),
        (":First-Child", ":first-child"),
        ("::BEFORE", "::before"),
        (":ho\\76 er", ":hover"),
        ("::FILE-SELECTOR-BUTTON", "::file-selector-button"),
        (
            "::VIEW-TRANSITION-IMAGE-PAIR(div)",
            "::view-transition-image-pair(div)",
        ),
    ];
    for (upper, lower) in pairs {
        assert_eq!(parse_one(upper), parse_one(lower), "{upper}");
    }
}

#[test]
fn pseudo_names_over_the_buffer_stay_unknown() {
    let limits = StyleLimits::default();
    let cases = [
        ("::view-transition-image-pairx(div)", UnknownPseudoElement),
        (":view-transition-image-pairx", UnknownPseudoClass),
    ];
    for (input, expected) in cases {
        let parsed = parse_list(input, &limits, 0, TOP, &NamespaceMap::default(), None);
        assert_eq!(parsed.unwrap_err(), expected, "{input}");
    }
}

#[test]
fn forgiving_lists_keep_empty_is_and_reject_nested_has() {
    let list = parse_selector_list(".a, :is(:unknown)", &StyleLimits::default()).unwrap();
    assert_eq!(list.selectors.len(), 2);
    let empty = parse_one(":is(:unknown)");
    let SelectorOp::Is(branches) = &empty.ops[0] else {
        panic!("expected :is()");
    };
    assert!(branches.is_empty());
    assert_eq!(
        parse_selector_list(":has(:has(.x))", &StyleLimits::default()).unwrap_err(),
        UnexpectedToken
    );
}

#[test]
fn pseudo_elements_are_rejected_inside_functional_pseudos() {
    let inside = parse_one("div:is(::before)");
    let SelectorOp::Is(branches) = &inside.ops[1] else {
        panic!("expected :is()");
    };
    assert!(branches.is_empty());
    for bad in [
        "div:not(::before)",
        "div:has(::before)",
        ":nth-child(1 of ::before)",
    ] {
        assert!(
            parse_selector_list(bad, &StyleLimits::default()).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn backslash_newline_is_not_an_ident_escape() {
    let limits = StyleLimits::default();
    assert!(parse_selector_list(".a\\\nb", &limits).is_err());
    assert!(parse_selector_list(".a\\.b", &limits).is_ok());
}

#[test]
fn compounds_keep_type_first_and_pseudo_element_last() {
    let limits = StyleLimits::default();
    for bad in [
        ".a*, .b",
        "[a]div",
        "div::before.b",
        "div::before::after",
        "div::before:hover",
    ] {
        assert!(parse_selector_list(bad, &limits).is_err(), "{bad}");
    }
    for good in ["div.a", ".a.b", "div::before", "div::part(x):hover"] {
        assert!(parse_selector_list(good, &limits).is_ok(), "{good}");
    }
}

#[test]
fn forgiving_lists_keep_bracketed_parens() {
    let limits = StyleLimits::default();
    let list = parse_selector_list(":is([a=)], .ok)", &limits).unwrap();
    assert_eq!(list.selectors.len(), 1);
    // The inner `(` opens a block, so `]` does not close the attribute and the
    // unclosed block runs to the end of the text, dropping the argument.
    for empty in [":is([a=(], .ok)", ":is([a)"] {
        let list = parse_selector_list(empty, &limits).unwrap();
        let SelectorOp::Is(branches) = &list.selectors[0].ops[0] else {
            panic!("expected :is() for {empty}");
        };
        assert!(branches.is_empty(), "{empty}");
    }
}

#[test]
fn escapes_in_parens_commas_and_attr_strings_decode() {
    let paren = parse_one(":is(.a\\(b)");
    let SelectorOp::Is(list) = &paren.ops[0] else {
        panic!("expected :is()");
    };
    assert_eq!(list[0].ops.to_vec(), vec![SelectorOp::Class("a(b".into())]);
    let close = parse_one(":is(.a\\)b)");
    let SelectorOp::Is(list) = &close.ops[0] else {
        panic!("expected :is()");
    };
    assert_eq!(list[0].ops.to_vec(), vec![SelectorOp::Class("a)b".into())]);
    let stray = parse_one(":is(a], .b)");
    let SelectorOp::Is(list) = &stray.ops[0] else {
        panic!("expected :is()");
    };
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].ops.to_vec(), vec![SelectorOp::Class("b".into())]);
    let attr = parse_one("[x=\"\\61 bc\"]");
    let SelectorOp::Attr(attr) = &attr.ops[0] else {
        panic!("expected attr");
    };
    assert_eq!(attr.value.as_deref(), Some("abc"));
    let other = parse_one("[x=\"\\62\"]");
    let SelectorOp::Attr(other) = &other.ops[0] else {
        panic!("expected attr");
    };
    assert_ne!(other.value.as_deref(), Some("abc"));
}

#[test]
fn nth_of_accepts_compact_and_rejects_bad_spacing() {
    assert_eq!(
        parse_one(":nth-child(2 of.x)"),
        parse_one(":nth-child(2 of .x)")
    );
    assert_eq!(
        parse_one(":nth-child(2 /* of */)"),
        parse_one(":nth-child(2)")
    );
    for bad in [
        ":nth-child(2 n + 1)",
        ":nth-child(1 2)",
        ":nth-child(2n 1)",
        ":nth-child(o d d)",
    ] {
        assert_eq!(
            parse_selector_list(bad, &StyleLimits::default()).unwrap_err(),
            InvalidNth,
            "{bad}"
        );
    }
}

#[test]
fn namespace_universal_has_zero_specificity() {
    let mut namespaces = NamespaceMap::default();
    namespaces.declare("ns url(http://www.w3.org/2000/svg)");
    let specificity = |input: &str| {
        let list = parse_selector_list_with_namespaces(input, &StyleLimits::default(), &namespaces);
        list.map(|list| list.selectors[0].specificity)
    };
    assert_eq!(specificity("ns|*"), Ok(Specificity::ZERO));
    assert_eq!(specificity("|*"), Ok(Specificity::ZERO));
    assert_eq!(specificity("ns|div"), Ok(Specificity::new(0, 0, 1)));
    assert_eq!(specificity("other|div"), Err(UnexpectedToken));
}

#[test]
fn long_selector_lists_are_kept() {
    let limits = StyleLimits::default();
    let compounds = format!(".a{}", ".b".repeat(4_097));
    assert!(parse_selector_list(&compounds, &limits).is_ok());
    let commas = ",".repeat(1000);
    assert_eq!(parse_selector_list(&commas, &limits).unwrap_err(), Empty);
}

#[test]
fn forgiving_lists_keep_every_valid_branch() {
    let limits = StyleLimits::default();
    let huge = format!(".{}", "a".repeat(20_000));
    assert!(parse_selector_list(&huge, &limits).is_ok());
    let bad = format!("{}!", ".a".repeat(14));
    let mut forgiving = String::from(":is(");
    for _ in 0..50 {
        forgiving.push_str(&bad);
        forgiving.push(',');
    }
    forgiving.push_str(".ok)");
    assert!(parse_selector_list(&forgiving, &limits).is_ok());
}

#[test]
fn escaped_idents_and_attr_names_keep_their_values() {
    assert_eq!(
        parse_one(".a\\:b").ops.to_vec(),
        vec![SelectorOp::Class("a:b".into())]
    );
    assert_eq!(
        parse_one("#\\31 23").ops.to_vec(),
        vec![SelectorOp::Id("123".into())]
    );
    assert_eq!(
        parse_one("[DATA-X]").ops.to_vec(),
        vec![SelectorOp::Attr(Box::new(AttrSelector {
            name: "data-x".into(),
            op: AttrOp::Exists,
            value: None,
            case_insensitive: false,
        }))]
    );
}

#[test]
fn nested_is_combinator_chains_enable_memoization() {
    let sel = parse_one(":is(:is(.a .b) .c) .d");
    assert!(sel.flags.contains(F::NEEDS_MEMO));
    assert!(!parse_one(":is(.a .b)").flags.contains(F::NEEDS_MEMO));
}

// Legacy walks, kept until the comparison test below has passed.
fn legacy_rightmost_op_index(ops: &[SelectorOp]) -> u32 {
    let mut best = (0u8, u32::MAX);
    for (index, op) in ops.iter().enumerate() {
        let rank = match op {
            SelectorOp::Combinator(_) => break,
            SelectorOp::Id(_) => 4,
            SelectorOp::Class(_) => 3,
            SelectorOp::Attr(_) => 2,
            SelectorOp::Tag { name, .. } if !name.is_empty() => 1,
            _ => continue,
        };
        if rank > best.0 {
            best = (rank, u32::try_from(index).unwrap_or(u32::MAX));
        }
    }
    best.1
}

fn legacy_ancestor_hash_mask(ops: &[SelectorOp]) -> [u64; 2] {
    let mut mask = [0u64; 2];
    let mut in_ancestors = false;
    for op in ops {
        match op {
            SelectorOp::Combinator(Combinator::Child | Combinator::Descendant) => {
                in_ancestors = true;
            }
            SelectorOp::Combinator(_) => in_ancestors = false,
            SelectorOp::Is(list) => {
                let bits = legacy_is_ancestor_bits(list, in_ancestors);
                mask[0] |= bits[0];
                mask[1] |= bits[1];
            }
            _ if !in_ancestors => {}
            SelectorOp::Id(id) => set_mask_bit(&mut mask, hash_str(id)),
            SelectorOp::Class(class) => set_mask_bit(&mut mask, hash_str(class)),
            SelectorOp::Tag { name, .. } if !name.is_empty() => {
                set_mask_bit(&mut mask, hash_str(name));
            }
            _ => {}
        }
    }
    mask
}

fn legacy_is_ancestor_bits(list: &[CompiledSelector], in_ancestors: bool) -> [u64; 2] {
    let Some(first) = list.first() else {
        return [0; 2];
    };
    let mut bits = legacy_branch_ancestor_bits(first, in_ancestors);
    for branch in list.iter().skip(1) {
        let need = legacy_branch_ancestor_bits(branch, in_ancestors);
        bits[0] &= need[0];
        bits[1] &= need[1];
    }
    bits
}

fn legacy_branch_ancestor_bits(branch: &CompiledSelector, in_ancestors: bool) -> [u64; 2] {
    let mut bits = legacy_ancestor_hash_mask(&branch.ops);
    if in_ancestors {
        let self_bits = legacy_compound_self_mask(&branch.ops);
        bits[0] |= self_bits[0];
        bits[1] |= self_bits[1];
    }
    bits
}

fn legacy_compound_self_mask(ops: &[SelectorOp]) -> [u64; 2] {
    let mut mask = [0u64; 2];
    for op in ops {
        match op {
            SelectorOp::Combinator(_) => break,
            SelectorOp::Is(list) => {
                let bits = legacy_is_ancestor_bits(list, true);
                mask[0] |= bits[0];
                mask[1] |= bits[1];
            }
            SelectorOp::Id(id) => set_mask_bit(&mut mask, hash_str(id)),
            SelectorOp::Class(class) => set_mask_bit(&mut mask, hash_str(class)),
            SelectorOp::Tag { name, .. } if !name.is_empty() => {
                set_mask_bit(&mut mask, hash_str(name));
            }
            _ => {}
        }
    }
    mask
}

fn legacy_list_requirements_intersection(list: &[CompiledSelector]) -> (ElementState, [u64; 2]) {
    let Some(first) = list.first() else {
        return (ElementState::EMPTY, [0; 2]);
    };
    let (mut states, mut bloom) = legacy_selector_requirements(&first.ops);
    for selector in list.iter().skip(1) {
        let (inner_states, inner_bloom) = legacy_selector_requirements(&selector.ops);
        states = ElementState(states.0 & inner_states.0);
        bloom[0] &= inner_bloom[0];
        bloom[1] &= inner_bloom[1];
    }
    (states, bloom)
}

fn legacy_selector_requirements(ops: &[SelectorOp]) -> (ElementState, [u64; 2]) {
    let mut states = ElementState::EMPTY;
    let mut bloom = [0u64; 2];
    for op in ops {
        match op {
            SelectorOp::Pseudo(PseudoClass::State(bits)) => states = states.union(*bits),
            SelectorOp::Id(id) => set_mask_bit(&mut bloom, doc_bloom_hash(id)),
            SelectorOp::Class(class) => set_mask_bit(&mut bloom, doc_bloom_hash(class)),
            SelectorOp::Attr(attr) => set_mask_bit(&mut bloom, doc_bloom_hash(&attr.name)),
            SelectorOp::Tag { name, .. } if !name.is_empty() => {
                set_mask_bit(&mut bloom, doc_bloom_hash(name));
            }
            SelectorOp::Is(list) => {
                let (inner_states, inner_bloom) = legacy_list_requirements_intersection(list);
                states = states.union(inner_states);
                bloom[0] |= inner_bloom[0];
                bloom[1] |= inner_bloom[1];
            }
            SelectorOp::Has(list) => {
                let (inner_states, inner_bloom) = legacy_list_requirements_intersection(list);
                states = states.union(inner_states);
                bloom[0] |= inner_bloom[0];
                bloom[1] |= inner_bloom[1];
            }
            _ => {}
        }
    }
    (states, bloom)
}

fn legacy_collect_feature_flags(ops: &[SelectorOp], flags: &mut SelectorFeatureFlags) {
    let mut chains = 0u32;
    legacy_collect_feature_flags_in(ops, flags, false, &mut chains);
    if chains >= 2 {
        flags.set(SelectorFeatureFlags::NEEDS_MEMO);
    }
}

fn legacy_collect_feature_flags_in(
    ops: &[SelectorOp],
    flags: &mut SelectorFeatureFlags,
    in_nth_of: bool,
    chains: &mut u32,
) {
    for op in ops {
        match op {
            SelectorOp::Combinator(
                Combinator::Descendant | Combinator::NextSibling | Combinator::SubsequentSibling,
            ) => *chains = chains.saturating_add(1),
            SelectorOp::Attr(_) => flags.set(SelectorFeatureFlags::HAS_ATTRS),
            SelectorOp::Pseudo(PseudoClass::Nth(nth)) => {
                flags.set(SelectorFeatureFlags::USES_STRUCTURAL);
                if let Some(list) = &nth.of {
                    if in_nth_of {
                        flags.set(SelectorFeatureFlags::NEEDS_MEMO);
                    }
                    for selector in list.iter() {
                        legacy_collect_feature_flags_in(&selector.ops, flags, true, chains);
                    }
                }
            }
            SelectorOp::Pseudo(pseudo) if is_structural_pseudo(pseudo) => {
                flags.set(SelectorFeatureFlags::USES_STRUCTURAL);
            }
            SelectorOp::Pseudo(PseudoClass::Host(Some(list)))
            | SelectorOp::Pseudo(PseudoClass::HostContext(list)) => {
                for selector in list.iter() {
                    legacy_collect_feature_flags_in(&selector.ops, flags, in_nth_of, chains);
                }
            }
            SelectorOp::Is(list) => {
                for selector in list.iter() {
                    let mask = legacy_ancestor_hash_mask(&selector.ops);
                    flags.set_if(SelectorFeatureFlags::HAS_BRANCH_MASKS, mask != [0, 0]);
                    legacy_collect_feature_flags_in(&selector.ops, flags, in_nth_of, chains);
                }
            }
            SelectorOp::Not(list) => {
                for selector in list.iter() {
                    legacy_collect_feature_flags_in(&selector.ops, flags, in_nth_of, chains);
                }
            }
            SelectorOp::Has(list) => {
                flags.set(SelectorFeatureFlags::USES_HAS);
                for selector in list.iter() {
                    legacy_collect_feature_flags_in(&selector.ops, flags, in_nth_of, chains);
                }
            }
            _ => {}
        }
    }
}

fn check_against_legacy(selector: &CompiledSelector, input: &str) {
    assert_eq!(
        selector.rightmost_op,
        legacy_rightmost_op_index(&selector.ops),
        "rightmost {input}"
    );
    assert_eq!(
        ancestor_mask(&selector.ops),
        legacy_ancestor_hash_mask(&selector.ops),
        "ancestor {input}"
    );
    let (states, bloom) = legacy_selector_requirements(&selector.ops);
    assert_eq!(selector.required_states, states, "states {input}");
    assert_eq!(selector.doc_bloom_mask, bloom, "bloom {input}");
    let mut flags = SelectorFeatureFlags::default();
    legacy_collect_feature_flags(&selector.ops, &mut flags);
    flags.set_if(F::REFERS_TO_SCOPE, ops_refer_to_scope(&selector.ops));
    assert_eq!(selector.flags, flags, "flags {input}");
    for op in selector.ops.iter() {
        if let Some(list) = nested_selector_list(op) {
            for branch in list.iter() {
                check_against_legacy(branch, input);
            }
        }
    }
}

const TEST_SELECTORS: &[&str] = &[
    "#main .box div",
    ":where(#main) .box",
    ":is(#main, .box) p",
    ":not(#main)",
    "div::before",
    "#main",
    ".box",
    "[data-x]",
    "li:first-child",
    "li:last-child",
    "li:nth-child(odd)",
    "li:nth-child(even)",
    "li:nth-child(2n+1)",
    "li:nth-child(-n+3)",
    "li:nth-child(2 of .x)",
    "li:nth-child(1 of .x)",
    "li:nth-of-type(1)",
    "li:nth-last-child(1)",
    "p:only-child",
    "div p",
    "body > div",
    "p + p",
    "p ~ span",
    "p + span",
    "p.first + span",
    "[data-x=abc i]",
    "[data-x=abc s]",
    "[data-x=abc]",
    "[data-x^=Ab]",
    "[data-x$=bC]",
    "[data-x*=b]",
    "[data-list~=b]",
    "[data-list~=z]",
    "[data-lang|=en]",
    "[data-lang|=en-US]",
    "[data-lang|=en-U]",
    ":is(.first, .nope)",
    ":where(#main)",
    ":not(.first)",
    ":has(> .first)",
    ":has(+ p)",
    ":has(~ span)",
    ":is(.first, :bogus)",
    ":root",
    ":scope > p",
    ":where(.parent > .first)",
    ":is(.parent .first, .box .second)",
    ":is(.parent .first, #missing .first)",
    ":is(.missing .first, .missing .second)",
    ":is(:is(.box)) .first",
    ":is(.parent > .first) + .second",
    "div:is(.box .first, .box .second)",
    ":not(:is(.missing .first))",
    ".box:is(.parent .first, #missing .second)",
    "#main.box[data-x] p:hover:first-child",
    "div:has(.x)",
    "#a.c[data-x]:is(.d, #e[data-y]):not(:has(.f)):nth-child(1 of .g)",
    ".a::after *",
    ".a::before > b",
    ".a::after + b",
    ".a::after b",
    ".a > .b::after",
    ".a::after",
    "::slotted(x)::before",
    "::before:hover",
    ":is(.a::after *, .b)",
    "*, ::after, ::before, ::backdrop, ::file-selector-button",
    "::details-content",
    "::grammar-error",
    "::view-transition",
    "::view-transition-group(root)",
    "::checkmark",
    "::slotted(span)",
    "::highlight(match)",
    "::PART(foo)",
    ":has(> .first)",
    ":has(+ .y)",
    ":has(.deep)",
    ".\\31 a",
    "#a\\:b",
    "[data\\:x]",
    "[data\\:x=yes]",
    "div /* c */ > .first",
    "div /* , */ > .first",
    "/* lead */ div",
    "div /* trailing",
    "[data-x /* c */ = abc i]",
    "div /* c */ .first",
    ".self",
    ".anc .child",
    "#prev + .next",
    ".a + .b .c",
    "[data-x] .y:hover",
    ":lang(en)",
    ":lang(fr)",
    ".a:not(:lang(en-US)) .b",
    ".a ~ .b",
    ".a ~ .b ~ .c",
    ":nth-last-child(3n)",
    ":nth-of-type(2n)",
    ":nth-last-of-type(2n+1)",
    ":nth-child(-n+2) .b",
    ":nth-last-child(2) ~ .a",
    ".a:has(:nth-child(2) ~ .b)",
    ":is(.a .b, .d *) .c",
    ":not(.a *)",
    ".b:not(.a .d *)",
    ".a ~ .b *",
    ".d :has(.c) .b",
    ":scope .b",
    ":scope .a .c",
    ".a *, .a .b, .a .b .c, .a > .b .c",
    ".a.b.c",
    "a b c",
    "a:b",
    "[data-v*=ab]",
    "[data-v*=aab]",
    "[data-v*=abab-xy]",
    "::after ~ .a",
    "::bogus",
    "::bogus(x)",
    ":where(.a > .b)",
    ":is(.a .x, .c .x)",
    "a.b.c",
    "div:bogus",
    ".a::after *, .b",
    "html",
    "body",
    "p",
    "span",
    "li",
    "ul",
];

fn generated_nested_selectors() -> Vec<String> {
    let mut out = Vec::new();
    let bases = [
        ".a",
        "#b",
        "div",
        "[x=y]",
        ":hover",
        ":first-child",
        ".p .c",
        ".p > .c",
        ".p + .c",
        ".p ~ .c",
        ".a .b .c",
    ];
    for base in bases {
        let wrapped = [
            format!(":is({base})"),
            format!(":not({base})"),
            format!(":where({base})"),
            format!(":has({base})"),
            format!(":has(> {base})"),
            format!(":nth-child(2 of {base})"),
            format!(":nth-last-child(odd of {base})"),
            ":nth-of-type(2n+1)".to_string(),
        ];
        for inner in wrapped {
            out.push(inner.clone());
            out.push(format!("div {inner} > .x"));
            for outer in [
                format!(":is({inner}, .z)"),
                format!(":not({inner})"),
                format!(":where({inner})"),
                format!(":has(> {inner})"),
                format!(":nth-child(1 of {inner})"),
            ] {
                out.push(outer);
            }
        }
    }
    for (left, right) in [(".a", ".b"), ("#b", ".p .c"), (".p > .c", ".p + .c")] {
        out.push(format!(":is({left}, {right})"));
        out.push(format!(":not({left}, {right})"));
        out.push(format!(":where({left}, {right})"));
        out.push(format!(":has({left}, {right})"));
        out.push(format!(":nth-child(2 of {left}, {right})"));
    }
    out
}

#[test]
fn analyze_matches_legacy_walks() {
    let mut parsed = 0usize;
    let inputs = TEST_SELECTORS
        .iter()
        .map(|s| s.to_string())
        .chain(generated_nested_selectors());
    for input in inputs {
        let Ok(list) = parse_selector_list(&input, &StyleLimits::default()) else {
            continue;
        };
        parsed += 1;
        for selector in &list.selectors {
            check_against_legacy(selector, &input);
        }
    }
    assert!(parsed > 400, "parsed only {parsed}");
}

#[test]
fn namespace_map_keeps_many_prefixes() {
    let mut namespaces = NamespaceMap::default();
    for i in 0..20_000 {
        namespaces.declare(&format!("p{i} x"));
    }
    assert_eq!(namespaces.prefixes.len(), 20_000);
    assert!(namespaces.resolve_prefix("p0").is_some());
    assert!(namespaces.resolve_prefix("p19999").is_some());
}

#[test]
fn namespace_map_updates_existing_prefix() {
    let mut namespaces = NamespaceMap::default();
    for i in 0..300 {
        namespaces.declare(&format!("p{i} x"));
    }
    namespaces.declare("p0 http://www.w3.org/2000/svg");
    assert_eq!(namespaces.prefixes.len(), 300);
    assert_eq!(namespaces.resolve_prefix("p0"), Some(NamespaceId::Svg));
}

#[test]
fn nbsp_is_an_ident_byte_not_whitespace() {
    let limits = StyleLimits::default();
    let list = parse_selector_list(".a\u{a0}", &limits).unwrap();
    assert_eq!(
        list.selectors[0].ops.to_vec(),
        vec![SelectorOp::Class("a\u{a0}".into())]
    );
    let spaced = parse_selector_list(" \t.a\n", &limits).unwrap();
    assert_eq!(
        spaced.selectors[0].ops.to_vec(),
        vec![SelectorOp::Class("a".into())]
    );
    let lang = parse_selector_list(":lang(\u{a0}en)", &limits).unwrap();
    assert_eq!(
        lang.selectors[0].ops.to_vec(),
        vec![SelectorOp::Pseudo(PseudoClass::Lang(Box::new(
            LangTag::new("\u{a0}en".to_string())
        )))]
    );
}

#[test]
fn comments_are_allowed_between_pseudo_tokens() {
    let limits = StyleLimits::default();
    for ok in [":/**/last-child", "::/**/before", ":/**/:before"] {
        assert!(parse_selector_list(ok, &limits).is_ok(), "{ok}");
    }
    for bad in ["./**/a", ": /**/last-child"] {
        assert!(parse_selector_list(bad, &limits).is_err(), "{bad}");
    }
}

#[test]
fn selector_idents_require_a_valid_start() {
    let limits = StyleLimits::default();
    for bad in [".0", ".-1", "#-1", "-1", "-"] {
        assert!(parse_selector_list(bad, &limits).is_err(), "{bad}");
        assert!(fast_selector_list(bad).is_none(), "{bad}");
    }
    for good in [".a", "#a", ".-a", "-a", "--a", ".--a"] {
        assert!(parse_selector_list(good, &limits).is_ok(), "{good}");
    }
    assert!(fast_selector_list(".-a").is_some() && fast_selector_list("-a").is_some());
}

#[test]
fn attr_string_accepts_hex_escape_newline_terminator() {
    let limits = StyleLimits::default();
    for ok in [
        "[data-x=\"\\41\n\"]",
        "[data-x=\"\\41\r\n\"]",
        "[data-x=\"\\41\"]",
    ] {
        assert!(parse_selector_list(ok, &limits).is_ok(), "{ok:?}");
    }
    assert!(parse_selector_list("[data-x=\"\n\"]", &limits).is_err());
}

/// Chrome 159 answers for each selector: querySelector accepts it, and a style
/// rule with it in a stylesheet is kept.
const CHROME_SELECTOR_TABLE: &[(&str, bool, usize)] = &[
    (":is(.x", true, 0),
    (":is([a)", true, 0),
    (":not(.x", true, 0),
    (":nth-child(2n+1", true, 0),
    (":has(> .x", true, 0),
    (":lang(en", true, 0),
    (":host(.x", true, 0),
    (":dir(rtl", true, 0),
    (":is(.a, .b", true, 0),
    (":not(:is(.x", true, 0),
    (":nth-child(2n+1 of .x", true, 0),
    (":is(.a .b, .c", true, 0),
    ("div:has(> :is(.x", true, 0),
    ("[a", true, 0),
    ("[class", true, 0),
    (":is([a=(], .ok)", true, 0),
    (":is([a=)], .ok)", true, 1),
    ("div::before:hover", false, 0),
    ("div::after:hover", false, 0),
    ("div::marker:hover", false, 0),
    ("div::placeholder:hover", false, 0),
    ("div::selection:hover", false, 0),
    ("div::first-line:hover", false, 0),
    ("div::backdrop:hover", false, 0),
    ("div::before:focus", false, 0),
    ("div::before:active", false, 0),
    ("div::before:not(.a)", false, 0),
    ("div::before:first-child", false, 0),
    ("div::before:has(.a)", false, 0),
    ("div::before:lang(en)", false, 0),
    ("div::before:nth-child(2n)", false, 0),
    ("div::before::after", false, 0),
    ("div::before:-webkit-any(.a)", false, 0),
    ("::before:hover", false, 0),
    ("div::before:hover, .a", false, 0),
    ("div::slotted(x):hover", false, 0),
    ("div::part(x):not(.a)", false, 0),
    ("div::-webkit-scrollbar:focus", false, 0),
    ("div::part(x):hover", true, 1),
    ("div::part(x):focus", true, 1),
    ("div::part(x):is(.a)", true, 1),
    ("div::-webkit-scrollbar:hover", true, 1),
    ("div::-webkit-scrollbar-thumb:hover", true, 1),
    ("div::file-selector-button:hover", true, 1),
    ("div::file-selector-button:focus", true, 1),
    ("div::before:is(.a)", true, 1),
    ("div::before:where(.a)", true, 1),
    ("div::before:is()", true, 1),
    ("div::part(x)", true, 1),
    ("div::before", true, 1),
    (":is(.a, :bogus)", true, 1),
    (":not(.a, :bogus)", false, 0),
    (":is(.a, )", true, 1),
    (":is()", true, 1),
    (":not()", false, 0),
    (":is(> .x)", true, 1),
    (":host(.x):hover", true, 1),
];

#[test]
fn selector_table_matches_chrome() {
    let limits = StyleLimits::default();
    for &(selector, accepted, kept) in CHROME_SELECTOR_TABLE {
        assert_eq!(
            parse_selector_list(selector, &limits).is_ok(),
            accepted,
            "parse {selector}"
        );
        let css = format!("{selector} {{ color: rgb(1, 2, 3); }}");
        let rules = crate::cssom::rule_list::RuleList::parse(&css, &limits);
        assert_eq!(rules.len(), kept, "rule kept {selector}");
    }
}

#[test]
fn is_after_pseudo_element_keeps_only_allowed_pseudo_classes() {
    for (input, branches_kept) in [
        ("div::before:is(.a)", 0),
        ("div::file-selector-button:is(:hover)", 1),
        ("div::part(x):is(:hover, .a)", 1),
    ] {
        let one = parse_one(input);
        let SelectorOp::Is(branches) = one.ops.last().expect("op") else {
            panic!("expected :is() for {input}");
        };
        assert_eq!(branches.len(), branches_kept, "{input}");
    }
}
