use super::*;
use crate::dom::TestDom;
use crate::limits::StyleLimits;
use crate::test_support::CountingDom as ShadowView;

fn parse(input: &str) -> Sel {
    let mut list = crate::selectors::parse_selector_list(input, &StyleLimits::default())
        .expect("selector parses");
    assert_eq!(list.selectors.len(), 1);
    list.selectors.remove(0)
}

fn element(dom: &mut TestDom, parent: NodeId, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
    let node = dom.create_element(tag);
    for &(name, value) in attrs {
        dom.set_attr(node, name, value);
    }
    dom.append_child(parent, node);
    node
}

fn matches_with<D: DomView>(dom: &D, node: NodeId, input: &str) -> bool {
    matches_selector(dom, node, &parse(input), &Ctx::default())
}

#[test]
fn one_branch_lists_match_like_the_expanded_list() {
    let mut dom = TestDom::new();
    let outer = dom.create_element("div");
    dom.set_attr(outer, "class", "outer");
    dom.append_child(dom.root(), outer);
    let node = dom.create_element("span");
    dom.set_attr(node, "class", "hit");
    dom.append_child(outer, node);
    let cases = [
        (":where(.hit)", ":where(.hit, .miss)", true),
        (":is(.hit)", ":is(.hit, .miss)", true),
        ("span:not(.hit)", "span:not(.hit, .miss)", false),
        (
            ":where(.outer > .hit)",
            ":where(.outer > .hit, .miss)",
            true,
        ),
        (":is(.miss)", ":is(.miss, .none)", false),
    ];
    let ctx = Ctx::default();
    let mut cache = MatchCache::default();
    for (single, multi, want) in cases {
        let one = parse(single);
        let many = parse(multi);
        let plain = matches_selector(&dom, node, &one, &ctx);
        assert_eq!(plain, want, "{single}");
        let cached = matches_selector_with_has_cache(&dom, node, &one, &ctx, &mut cache);
        assert_eq!(cached, want, "{single} with cache");
        let expanded = matches_selector(&dom, node, &many, &ctx);
        assert_eq!(expanded, want, "{multi}");
    }
}

#[test]
fn eval_attr_matcher_covers_every_op_and_case_mode() {
    let cases = [
        (AttrOp::Exists, "a", "a", false, true),
        (AttrOp::Exists, "a", "b", true, true),
        (AttrOp::Exact, "abc", "abc", false, true),
        (AttrOp::Exact, "abc", "ABC", true, true),
        (AttrOp::Includes, "b", "a b c", false, true),
        (AttrOp::Includes, "B", "a b c", true, true),
        (AttrOp::DashMatch, "en", "en-US", false, true),
        (AttrOp::DashMatch, "EN", "en-US", true, true),
        (AttrOp::DashMatch, "en", "english", false, false),
        (AttrOp::DashMatch, "", "", false, true),
        (AttrOp::DashMatch, "", "-x", false, true),
        (AttrOp::DashMatch, "", "x", false, false),
        (AttrOp::Prefix, "ab", "abc", false, true),
        (AttrOp::Prefix, "AB", "abc", true, true),
        (AttrOp::Suffix, "bc", "abc", false, true),
        (AttrOp::Suffix, "BC", "abc", true, true),
        (AttrOp::Substring, "b", "abc", false, true),
        (AttrOp::Substring, "B", "abc", true, true),
        (AttrOp::Substring, "z", "abc", false, false),
        (AttrOp::Substring, "", "abc", false, false),
        (AttrOp::Prefix, "", "abc", false, false),
        (AttrOp::Suffix, "", "abc", false, false),
        (AttrOp::DashMatch, "", "abc", false, false),
        (AttrOp::Includes, "", "a b", false, false),
        (AttrOp::Includes, "b", "a\tb\nc", false, true),
        (AttrOp::DashMatch, "en", "en-", false, true),
        (AttrOp::Prefix, "abcdef", "abc", false, false),
        (AttrOp::Suffix, "abcdef", "abc", false, false),
        (AttrOp::Exact, "abc", "abd", false, false),
        (AttrOp::Substring, "language-", "class-abc", false, false),
    ];
    for (op, expected, actual, ci, want) in cases {
        assert_eq!(eval_attr_matcher(op, expected, ci, actual), want);
    }
}

#[test]
fn short_needle_search_covers_chunk_edges_and_long_needles() {
    assert!(contains_short(b"abcdefgh", b"abc") && contains_short(b"abcdefgh", b"h"));
    assert!(contains_short(b"abcdefgh", b"efgh") && contains_short(b"aaaa", b"aaa"));
    assert!(contains_short(b"", b"") && contains_short(b"abc", b""));
    assert!(!contains_short(b"abcdefgh", b"abcdefghi") && !contains_short(b"abc", b"abcd"));
    assert!(!contains_short(b"abcdefgh", b"bcdz") && !contains_short(b"", b"a"));
    assert!(!contains_short(b"abcabcabc", b"cabd"));
    let long = "needle-longer-than-the-short-limit-xyz";
    let with_long = "a needle-longer-than-the-short-limit-xyz b";
    assert!(attr_contains(with_long, long, false));
    assert!(!attr_contains("short", long, false));
    let haystack = b"abcdefghij";
    for &byte in haystack {
        let want = haystack.iter().position(|&b| b == byte);
        assert_eq!(find_byte(haystack, byte), want);
    }
    assert_eq!(find_byte(b"ab\0cd", 0), Some(2));
    assert_eq!(find_byte(&[0x80, 0x80, 0x01], 0x01), Some(2));
    assert_eq!(find_byte(b"abc", b'z'), None);
}

#[test]
fn str_eq_matches_equality_including_empty_and_non_ascii() {
    assert!(str_eq("", "") && str_eq("abc", "abc") && str_eq("é", "é"));
    assert!(!str_eq("", "a") && !str_eq("abc", "abd") && !str_eq("abc", "ab"));
    assert!(!str_eq("é", "è") && !str_eq("e\u{301}", "é"));
}

#[test]
fn has_sibling_chain_matches_and_skips_non_adjacent() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let a = dom.create_element("i");
    dom.set_attr(a, "class", "a");
    let b = dom.create_element("i");
    dom.set_attr(b, "class", "b");
    let c = dom.create_element("i");
    dom.set_attr(c, "class", "c");
    dom.append_child(root, a);
    dom.append_child(root, b);
    dom.append_child(root, c);
    let ctx = Ctx::default();
    assert!(matches_selector(&dom, a, &parse(".a:has(+ .b + .c)"), &ctx));
    assert!(!matches_selector(
        &dom,
        a,
        &parse(".a:has(+ .b + .x)"),
        &ctx
    ));
    assert!(!matches_selector(
        &dom,
        b,
        &parse(".b:has(+ .b + .c)"),
        &ctx
    ));
}

#[test]
fn escaped_attr_strings_and_nth_without_space_match() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let p = dom.create_element("p");
    dom.append_child(root, p);
    let mut items = Vec::new();
    for _ in 0..2 {
        let item = dom.create_element("i");
        dom.set_attr(item, "class", "x");
        dom.append_child(p, item);
        items.push(item);
    }
    let node = dom.create_element("div");
    dom.set_attr(node, "x", "abc");
    dom.append_child(root, node);
    let ctx = Ctx::default();
    assert!(matches_selector(
        &dom,
        node,
        &parse("[x=\"\\61 bc\"]"),
        &ctx
    ));
    assert!(!matches_selector(&dom, node, &parse("[x=\"\\62\"]"), &ctx));
    assert!(matches_selector(
        &dom,
        items[1],
        &parse(":nth-child(2 of.x)"),
        &ctx
    ));
    assert!(!matches_selector(
        &dom,
        items[0],
        &parse(":nth-child(2 of.x)"),
        &ctx
    ));
}

#[test]
fn quirks_mode_matches_ids_and_classes_case_insensitively() {
    let mut dom = TestDom::new();
    let node = dom.create_element("div");
    dom.set_attr(node, "id", "Foo");
    dom.set_attr(node, "class", "Bar");
    dom.append_child(dom.root(), node);
    let ctx = Ctx::default();
    assert!(!matches_selector(&dom, node, &parse("#foo"), &ctx));
    dom.quirks_mode = true;
    assert!(matches_selector(&dom, node, &parse("#foo"), &ctx));
    assert!(matches_selector(&dom, node, &parse(".bar"), &ctx));
    assert!(!matches_selector(&dom, node, &parse(".baz"), &ctx));
}

#[test]
fn short_searches_do_not_allocate_the_attempt_table() {
    let mut dom = TestDom::new();
    let mut node = dom.root();
    for _ in 0..100 {
        let div = dom.create_element("div");
        dom.append_child(node, div);
        node = div;
    }
    let ctx = Ctx::default();
    let mut cache = MatchCache::default();
    let short = parse("p div div");
    assert!(short.flags.contains(SelectorFeatureFlags::NEEDS_MEMO));
    assert!(!matches_selector_with_has_cache(
        &dom,
        dom.root(),
        &short,
        &ctx,
        &mut cache
    ));
    assert!(cache.attempts.is_empty());
    let long = parse(&format!("p > div{}", " div".repeat(11)));
    cache.begin_match(true);
    let scoped = Ctx {
        scope_root: Some(dom.root()),
        ..Ctx::default()
    };
    assert!(!match_ops(&dom, node, &long.ops, &scoped, &mut cache));
    assert!(!cache.attempts.is_empty());
    assert!(cache.attempt_count < 2_000, "{}", cache.attempt_count);
}

#[test]
fn nested_has_and_nth_of_memoization_stays_bounded() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let outer = dom.create_element("div");
    dom.set_attr(outer, "class", "r");
    dom.append_child(root, outer);
    let p = dom.create_element("p");
    dom.append_child(outer, p);
    let mut cur = outer;
    for _ in 0..24 {
        let div = dom.create_element("div");
        dom.append_child(cur, div);
        cur = div;
    }
    let ctx = Ctx::default();
    let has = format!(".r:has(p >{})", " div".repeat(16));
    assert!(!matches_selector(&dom, outer, &parse(&has), &ctx));
    let ul = dom.create_element("ul");
    dom.append_child(root, ul);
    let mut items = Vec::new();
    for _ in 0..12 {
        let li = dom.create_element("li");
        dom.set_attr(li, "class", "x");
        dom.append_child(ul, li);
        items.push(li);
    }
    let plain = dom.create_element("li");
    dom.append_child(ul, plain);
    let mut nested = String::from(".x");
    for _ in 0..8 {
        nested = format!(":nth-child(n of {nested})");
    }
    let selector = parse(&format!("li{nested}"));
    assert!(matches_selector(&dom, items[5], &selector, &ctx));
    assert!(!matches_selector(&dom, plain, &selector, &ctx));
}

#[test]
fn combined_combinators_parts_and_ids_still_match() {
    let mut dom = TestDom::new();
    let outer = dom.create_element("div");
    dom.set_attr(outer, "class", "wrap");
    dom.set_attr(outer, "id", "main");
    dom.append_child(dom.root(), outer);
    let note = dom.create_element("p");
    dom.set_attr(note, "class", "note");
    dom.set_attr(note, "part", "label value");
    dom.append_child(outer, note);
    let inner = dom.create_element("em");
    dom.append_child(note, inner);
    let ctx = Ctx::default();
    let check = |node, input| matches_selector(&dom, node, &parse(input), &ctx);
    assert!(check(note, ".wrap > .note") && check(note, ".wrap .note"));
    assert!(check(note, "p.note") && check(note, "#main > .note"));
    assert!(!check(note, "p::part(label)") && check(outer, "div#main"));
    assert!(check(outer, ".wrap:has(> .note)") && check(note, "p::after"));
    assert!(check(note, "div > p::after") && !check(inner, "p::after"));
    assert!(!check(note, ".wrap > .miss") && !check(note, "#mains > .note"));
    assert!(!check(note, "p::part(miss)") && !check(note, "div::part(label)"));
    assert!(!check(outer, ".wrap:has(> .miss)") && !check(outer, "div#mains"));
    assert!(!check(note, "span::after") && !check(note, "p + .note"));
}

fn chain_under(dom: &mut TestDom, parent: NodeId, depth: usize, class: &str) -> NodeId {
    let mut cur = parent;
    for _ in 0..depth {
        let div = dom.create_element("div");
        dom.set_attr(div, "class", class);
        dom.append_child(cur, div);
        cur = div;
    }
    cur
}

fn nested_is_chain(levels: usize, step: &str, leaf: &str) -> Sel {
    let limits = StyleLimits::default();
    let names = crate::selectors::NamespaceMap::default();
    let mut parent = crate::selectors::NestingParent::from_selectors(
        crate::selectors::parse_selector_list(".a, #b", &limits)
            .expect("base")
            .selectors,
        None,
    );
    for _ in 0..levels {
        let mut child = Vec::new();
        crate::selectors::parse_selector_list_nesting_into(
            step, &limits, &names, &parent, &mut child,
        )
        .expect("nested");
        let next = crate::selectors::NestingParent::from_selectors(child, Some(&parent));
        parent = next;
    }
    let mut selectors = Vec::new();
    crate::selectors::parse_selector_list_nesting_into(
        leaf,
        &limits,
        &names,
        &parent,
        &mut selectors,
    )
    .expect("leaf");
    selectors.remove(0)
}

#[test]
fn nested_shared_is_lists_match_in_linear_time() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let hit = element(&mut dom, root, "div", &[("class", "a c")]);
    let miss = element(&mut dom, root, "div", &[("class", "c")]);
    let ctx = Ctx::default();
    for step in ["&, &", "&&"] {
        let deep = nested_is_chain(60, step, "&.c");
        assert!(matches_selector(&dom, hit, &deep, &ctx), "{step}");
        assert!(!matches_selector(&dom, miss, &deep, &ctx), "{step}");
        let five = nested_is_chain(5, step, "&.c");
        let flat = |node| {
            matches_selector(&dom, node, &parse(".a.c"), &ctx)
                || matches_selector(&dom, node, &parse("#b.c"), &ctx)
        };
        for node in [hit, miss] {
            assert_eq!(
                matches_selector(&dom, node, &five, &ctx),
                flat(node),
                "{step}"
            );
        }
    }
}

#[test]
fn nested_is_combinator_chains_match_deep_dom() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let top = dom.create_element("div");
    dom.set_attr(top, "class", "a");
    dom.append_child(root, top);
    let hit_parent = chain_under(&mut dom, top, 40, "b c");
    let hit = dom.create_element("div");
    dom.set_attr(hit, "class", "d");
    dom.append_child(hit_parent, hit);

    let miss_top = dom.create_element("div");
    dom.set_attr(miss_top, "class", "b c");
    dom.append_child(root, miss_top);
    let miss_parent = chain_under(&mut dom, miss_top, 40, "b c");
    let miss = dom.create_element("div");
    dom.set_attr(miss, "class", "d");
    dom.append_child(miss_parent, miss);

    let selector = parse(":is(:is(.a .b) .c) .d");
    assert!(selector.flags.contains(SelectorFeatureFlags::NEEDS_MEMO));
    let ctx = Ctx::default();
    let mut cache = MatchCache::default();
    let hit_match = matches_selector_with_has_cache(&dom, hit, &selector, &ctx, &mut cache);
    assert!(hit_match);
    let miss_match = matches_selector_with_has_cache(&dom, miss, &selector, &ctx, &mut cache);
    assert!(!miss_match);
}

#[test]
fn host_context_reuses_cache_on_deep_dom() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let x = dom.create_element("div");
    dom.set_attr(x, "class", "x");
    dom.append_child(root, x);
    let a = dom.create_element("span");
    dom.set_attr(a, "class", "a");
    dom.append_child(x, a);
    let hit = chain_under(&mut dom, x, 40, "z");

    let y = dom.create_element("div");
    dom.set_attr(y, "class", "y");
    dom.append_child(root, y);
    let b = dom.create_element("span");
    dom.set_attr(b, "class", "a");
    dom.append_child(y, b);
    let miss = chain_under(&mut dom, y, 40, "z");

    let view = ShadowView {
        shadow_host_all: true,
        ..ShadowView::new(&dom)
    };
    let selector = parse(":host-context(.x:has(.a))");
    let ctx = Ctx::default();
    let mut cache = MatchCache::default();
    let hit_match = matches_selector_with_has_cache(&view, hit, &selector, &ctx, &mut cache);
    assert!(hit_match);
    let miss_match = matches_selector_with_has_cache(&view, miss, &selector, &ctx, &mut cache);
    assert!(!miss_match);
}

#[test]
fn has_cache_keys_include_scope_root_and_clear_resets_entries() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let outer = dom.create_element("div");
    dom.append_child(root, outer);
    let hit = dom.create_element("span");
    dom.set_attr(hit, "class", "hit");
    dom.append_child(outer, hit);
    let selector = parse("div:has(.hit)");
    let list = selector
        .ops
        .iter()
        .find_map(|op| match op {
            SelectorOp::Has(list) => Some(&list[..]),
            _ => None,
        })
        .expect("has list");
    let scope_a = Ctx {
        scope_root: Some(outer),
        ..Ctx::default()
    };
    let scope_b = Ctx {
        scope_root: Some(hit),
        ..Ctx::default()
    };
    let mut cache = MatchCache::default();
    let key_a = (outer.0, list.as_ptr() as usize, Some(outer));
    let key_b = (outer.0, list.as_ptr() as usize, Some(hit));
    cache.has.insert(key_a, false);
    let matched = matches_selector_with_has_cache(&dom, outer, &selector, &scope_b, &mut cache);
    assert!(matched, "scope_b must not reuse scope_a's :has() result");
    assert_eq!(cache.has.get(&key_a), Some(&false));
    assert_eq!(cache.has.get(&key_b), Some(&true));
    let matched_a = matches_selector_with_has_cache(&dom, outer, &selector, &scope_a, &mut cache);
    assert!(!matched_a, "scope_a still sees its poisoned entry");
    cache.clear();
    assert!(cache.has.is_empty() && cache.facts.is_empty() && cache.attempts.is_empty());
    let matched_after_clear =
        matches_selector_with_has_cache(&dom, outer, &selector, &scope_a, &mut cache);
    assert!(matched_after_clear, "clear() drops the poisoned entry");
}

#[test]
fn nth_last_of_counts_only_matching_siblings_from_the_end() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let ul = dom.create_element("ul");
    dom.append_child(root, ul);
    let mut items = Vec::new();
    for _ in 0..4 {
        let li = dom.create_element("li");
        dom.set_attr(li, "class", "x");
        dom.append_child(ul, li);
        items.push(li);
    }
    let plain = dom.create_element("li");
    dom.append_child(ul, plain);
    let ctx = Ctx::default();
    let first_from_end = parse(":nth-last-child(1 of .x)");
    assert!(matches_selector(&dom, items[3], &first_from_end, &ctx));
    assert!(!matches_selector(&dom, items[2], &first_from_end, &ctx));
    assert!(!matches_selector(&dom, plain, &first_from_end, &ctx));
    let second_from_end = parse(":nth-last-child(2 of .x)");
    assert!(matches_selector(&dom, items[2], &second_from_end, &ctx));
    assert!(!matches_selector(&dom, items[3], &second_from_end, &ctx));
}

#[test]
fn lang_matching_folds_only_ascii_case() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let non_ascii = dom.create_element("div");
    dom.set_attr(non_ascii, "lang", "én");
    dom.append_child(root, non_ascii);
    let ascii = dom.create_element("div");
    dom.set_attr(ascii, "lang", "EN-us");
    dom.append_child(root, ascii);
    let ctx = Ctx::default();
    assert!(matches_selector(&dom, non_ascii, &parse(":lang(én)"), &ctx));
    assert!(!matches_selector(
        &dom,
        non_ascii,
        &parse(":lang(ÉN)"),
        &ctx
    ));
    assert!(matches_selector(&dom, ascii, &parse(":lang(en)"), &ctx));
    assert!(!matches_selector(&dom, ascii, &parse(":lang(e)"), &ctx));
}

#[test]
fn has_cache_grows_with_the_document() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = dom.create_element("div");
    let span = dom.create_element("span");
    dom.append_child(root, parent);
    dom.append_child(parent, span);
    let ctx = Ctx::default();
    let mut cache = MatchCache::default();
    for i in 0..4_096 {
        cache.has.insert((i as u32, i, None), false);
    }
    assert!(matches_selector_with_has_cache(
        &dom,
        parent,
        &parse("div:has(span)"),
        &ctx,
        &mut cache
    ));
    assert_eq!(cache.has.len(), 4_097);
}

#[test]
fn nth_of_has_sibling_scan_keeps_its_results() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let ul = element(&mut dom, root, "ul", &[]);
    let mut items = Vec::new();
    for _ in 0..100 {
        items.push(element(&mut dom, ul, "li", &[]));
    }
    let view = ShadowView::new(&dom);
    let sel = parse("li:nth-child(n of :has(~ .miss))");
    let mut cache = MatchCache::default();
    for i in 0..4_096 {
        cache.has.insert((i as u32, i, None), false);
    }
    let ctx = Ctx::default();
    for &li in &items {
        assert!(!matches_selector_with_has_cache(
            &view, li, &sel, &ctx, &mut cache
        ));
    }
    assert!(matches_with(&dom, items[1], "li:nth-child(2)"));
}

#[test]
fn has_next_chain_and_failed_scans_stay_linear() {
    let work = |n: usize| -> (usize, bool) {
        let mut dom = TestDom::new();
        let root = dom.root();
        let ul = element(&mut dom, root, "ul", &[]);
        let mut items = Vec::new();
        for _ in 0..n {
            items.push(element(&mut dom, ul, "li", &[]));
        }
        element(&mut dom, ul, "span", &[("class", "rare")]);
        let view = ShadowView::new(&dom);
        let next = parse("li:has(+ li + .rare)");
        let miss = parse("li:has(~ .miss)");
        let mut cache = MatchCache::default();
        let mut ok = true;
        for (index, &li) in items.iter().enumerate() {
            ok &= matches_selector_with_has_cache(&view, li, &next, &Ctx::default(), &mut cache)
                == (index + 2 == n);
            ok &= !matches_selector_with_has_cache(&view, li, &miss, &Ctx::default(), &mut cache);
        }
        (view.calls.get(), ok)
    };
    let (c1, ok1) = work(100);
    let (c2, ok2) = work(200);
    assert!(ok1 && ok2);
    assert!(
        c2 <= c1 * 2 + 64,
        "quadratic :has: 100 -> {c1}, 200 -> {c2}"
    );
}

#[test]
fn failed_has_searches_are_reused_inwards_and_outwards() {
    let work = |n: usize| {
        let mut dom = TestDom::new();
        let root = dom.root();
        let leaf = chain_under(&mut dom, root, n, "a");
        element(&mut dom, leaf, "p", &[]);
        let view = ShadowView::new(&dom);
        let mut cache = MatchCache::default();
        let ctx = Ctx::default();
        let outwards = parse(".a:has(.miss) .a");
        assert!(!matches_selector_with_has_cache(
            &view, leaf, &outwards, &ctx, &mut cache
        ));
        let found = parse(".a:has(p)");
        assert!(matches_selector_with_has_cache(
            &view, leaf, &found, &ctx, &mut cache
        ));
        view.calls.get()
    };
    let (short, long) = (work(100), work(200));
    assert!(long <= short * 2 + 64, "100 -> {short}, 200 -> {long}");
}

#[test]
fn depth_exhaustion_inside_not_fails_closed() {
    let mut dom = TestDom::new();
    let mut cur = dom.root();
    for _ in 0..MAX_MATCH_DEPTH + 4 {
        cur = element(&mut dom, cur, "div", &[]);
    }
    let inner = format!("{}div", "div > ".repeat(MAX_MATCH_DEPTH as usize));
    let deep = parse(&format!("div:not({inner})"));
    assert!(!matches_selector(&dom, cur, &deep, &Ctx::default()));
}

#[test]
fn long_sibling_lists_keep_their_not_results() {
    let mut sdom = TestDom::new();
    let root = sdom.root();
    let wrap = element(&mut sdom, root, "div", &[]);
    let first = element(&mut sdom, wrap, "span", &[("class", "target")]);
    let mut last = first;
    for _ in 0..5_000 {
        last = element(&mut sdom, wrap, "span", &[]);
    }
    let step = parse("span:not(.target ~ span)");
    assert!(!matches_selector(&sdom, last, &step, &Ctx::default()));
    assert!(matches_with(&sdom, first, "span:not(.miss)"));
}

#[test]
fn shadow_boundaries_block_combinators_host_context_and_parts() {
    let mut inner = TestDom::new();
    let root = inner.root();
    let outer = element(&mut inner, root, "div", &[("class", "outer")]);
    let host = element(&mut inner, outer, "x-host", &[]);
    let shadow_child = inner.create_element("span");
    inner.set_attr(shadow_child, "class", "secret");
    inner.set_attr(shadow_child, "part", "p");
    let light_span = element(
        &mut inner,
        outer,
        "span",
        &[("class", "secret"), ("part", "p")],
    );
    let view = ShadowView {
        shadow_child: Some((shadow_child, host)),
        has_shadow_roots: true,
        ..ShadowView::new(&inner)
    };
    assert!(!matches_with(&view, shadow_child, ".outer > .secret"));
    assert!(!matches_with(&view, shadow_child, ".outer .secret"));
    assert!(!matches_with(&view, host, ":host-context(.outer)"));
    assert!(!matches_with(&view, light_span, ":host-context(.outer)"));
    assert!(!matches_with(&view, light_span, "x-host::part(p)"));
    assert!(!matches_with(&view, shadow_child, "span::part(p)"));
    assert!(matches_with(&view, shadow_child, "x-host::part(p)"));
    assert!(matches_with(&view, shadow_child, "::part(p)"));
    assert!(matches_with(&view, light_span, ".outer > .secret"));
}

#[test]
fn long_lists_and_large_pages_still_match() {
    let mut dom = TestDom::new();
    let doc = dom.root();
    let root = element(&mut dom, doc, "html", &[]);
    let list = element(&mut dom, root, "ul", &[]);
    let count = 4_200usize;
    let items: Vec<NodeId> = (0..count)
        .map(|_| element(&mut dom, list, "li", &[("class", "item")]))
        .collect();
    let wrap = element(&mut dom, root, "p", &[("class", "wrap")]);
    element(&mut dom, wrap, "b", &[("class", "modal")]);
    let (first, last) = (items[0], items[count - 1]);
    for (selector, node) in [
        (format!("li:nth-last-child({count})"), first),
        (format!("li:nth-child({count})"), last),
        (format!("li:nth-child({count} of .item)"), last),
        (format!("li:nth-last-of-type({count})"), first),
        (":root:has(.modal)".to_owned(), root),
        (":root:has(.wrap .modal)".to_owned(), root),
        (":root:has(ul > b, .wrap > .modal)".to_owned(), root),
    ] {
        assert!(matches_with(&dom, node, &selector), "{selector}");
    }
    assert!(!matches_with(&dom, root, ":root:has(ul .modal)"));
}

#[test]
fn visited_never_matches_and_link_covers_visited() {
    use crate::cascade::resolve_document;
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv};
    use crate::limits::SandConfig;
    let mut dom = TestDom::new();
    let root = dom.root();
    let box_el = element(&mut dom, root, "div", &[]);
    let link = element(&mut dom, box_el, "a", &[]);
    let sib = element(&mut dom, box_el, "span", &[]);
    dom.set_state(link, ElementState::VISITED);
    assert!(
        !matches_with(&dom, link, "a:visited")
            && matches_with(&dom, link, "a:link")
            && matches_with(&dom, link, "a:any-link")
    );
    let other = element(&mut dom, root, "a", &[]);
    dom.set_state(other, ElementState::LINK);
    assert!(matches_with(&dom, other, "a:link"));
    dom.set_state(box_el, ElementState::HOVER);
    assert!(matches_with(&dom, box_el, "div:hover"));
    let css = "a:visited { width: 200px; color: rgb(1, 2, 3); --v: yes; } a:visited + span { width: 99px; } div:has(a:visited) { width: 88px; }";
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &SandConfig::default(),
        &[css],
    );
    let prop = |node: NodeId, name: &str| {
        styles
            .pool
            .serialize_property(styles.style_for(node.as_usize()), name)
    };
    for (node, name, want) in [
        (link, "width", Some("auto")),
        (link, "color", Some("rgb(0, 0, 0)")),
        (link, "--v", None),
        (sib, "width", Some("auto")),
        (box_el, "width", Some("auto")),
    ] {
        assert_eq!(prop(node, name).as_deref(), want);
    }
}

#[test]
fn of_type_sibling_walk_reaches_the_end_of_a_long_list() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let mut last = root;
    for i in 0..5_000 {
        let node = dom.create_element(&format!("x-{i}"));
        dom.append_child(root, node);
        last = node;
    }
    let view = ShadowView::new(&dom);
    let sel = parse(":first-of-type");
    let mut cache = MatchCache::default();
    assert!(matches_selector_with_has_cache(
        &view,
        last,
        &sel,
        &Ctx::default(),
        &mut cache
    ));
    assert!(view.calls.get() >= 4_999, "calls={}", view.calls.get());
}

#[test]
fn nth_of_over_a_long_list_stays_linear() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let count = 2_000usize;
    let mut items = Vec::new();
    for index in 0..count {
        let class = if index % 3 == 0 { "skip" } else { "row" };
        items.push(element(&mut dom, root, "li", &[("class", class)]));
    }
    let rows = count - count.div_ceil(3);
    for (text, last) in [
        ("li:nth-child(3n + 1 of .row)", false),
        ("li:nth-last-child(3n + 1 of .row)", true),
    ] {
        let sel = parse(text);
        let mut cache = MatchCache::default();
        let mut seen = 0usize;
        for (index, item) in items.iter().enumerate() {
            let row = index % 3 != 0;
            seen += usize::from(row);
            let position = if last { rows + 1 - seen } else { seen };
            let want = row && position % 3 == 1;
            let ctx = Ctx::default();
            let got = matches_selector_with_has_cache(&dom, *item, &sel, &ctx, &mut cache);
            assert_eq!(got, want, "{text} at {index}");
        }
    }
}

#[test]
fn nested_is_descendant_backtracking_stays_linear() {
    let work = |n: usize, k: usize| -> (usize, bool) {
        let mut dom = TestDom::new();
        let mut cur = dom.root();
        element(&mut dom, cur, "span", &[("class", "z")]);
        for _ in 0..n {
            cur = element(&mut dom, cur, "div", &[("class", "a")]);
        }
        let mut s = String::from(".z .a");
        for _ in 0..k {
            s = format!(":is({s}) .a");
        }
        let sel = parse(&s);
        let view = ShadowView::new(&dom);
        let matched = matches_selector(&view, cur, &sel, &Ctx::default());
        (view.calls.get(), matched)
    };
    let (c1, m1) = work(200, 25);
    let (c2, m2) = work(400, 25);
    assert!(!m1 && !m2);
    assert!(
        c2 <= c1 * 2 + 64,
        "backtracking: n=200 -> {c1}, n=400 -> {c2}"
    );
    let mut dom = TestDom::new();
    let root = dom.root();
    let z = element(&mut dom, root, "span", &[("class", "z")]);
    let a = element(&mut dom, z, "div", &[("class", "a")]);
    let b = element(&mut dom, a, "div", &[("class", "a")]);
    assert!(matches_selector(
        &dom,
        b,
        &parse(":is(.z .a) .a"),
        &Ctx::default()
    ));
}

#[test]
fn scoped_nth_of_survives_child_subtrees() {
    let work = |n: usize| -> (usize, bool) {
        let mut dom = TestDom::new();
        let root = dom.root();
        let ul = element(&mut dom, root, "ul", &[("class", "r")]);
        let mut items = Vec::new();
        for _ in 0..n {
            let li = element(&mut dom, ul, "li", &[]);
            element(&mut dom, li, "div", &[("class", "kid")]);
            items.push(li);
        }
        let sel = parse("li:nth-child(n of :scope > li)");
        let kid_sel = parse("li .kid");
        let ctx = Ctx {
            scope_root: Some(ul),
            ..Ctx::default()
        };
        let view = ShadowView::new(&dom);
        let mut cache = MatchCache::default();
        let mut ok = true;
        for &li in &items {
            ok &= matches_selector_with_has_cache(&view, li, &sel, &ctx, &mut cache);
            let kid = dom.first_child(li).expect("kid");
            ok &= matches_selector_with_has_cache(&view, kid, &kid_sel, &ctx, &mut cache);
        }
        (view.calls.get(), ok)
    };
    let (c1, ok1) = work(100);
    let (c2, ok2) = work(200);
    assert!(ok1 && ok2);
    assert!(
        c2 <= c1 * 2 + 64,
        "quadratic scoped nth-of: 100 -> {c1}, 200 -> {c2}"
    );
}

#[test]
fn slotted_selector_matches_nothing() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let a = element(&mut dom, root, "span", &[("class", "a")]);
    let b = element(&mut dom, root, "span", &[("class", "b")]);
    assert!(!matches_with(&dom, a, "::slotted(.a)"));
    assert!(!matches_with(&dom, b, "::slotted(.a)"));
    assert!(!matches_with(&dom, b, "::slotted(.a)::before"));
    assert!(matches_with(&dom, a, "span.a") && !matches_with(&dom, b, "span.a"));
}

#[test]
fn scoped_nth_of_stays_linear() {
    let nth_work = |n: usize| -> (usize, bool) {
        let mut dom = TestDom::new();
        let root = dom.root();
        let ul = element(&mut dom, root, "ul", &[]);
        let items: Vec<_> = (0..n)
            .map(|_| element(&mut dom, ul, "li", &[("class", "x")]))
            .collect();
        let selector = parse("li:nth-child(2n of .x)");
        let scoped = Ctx {
            scope_root: Some(ul),
            ..Ctx::default()
        };
        let view = ShadowView::new(&dom);
        let mut cache = MatchCache::default();
        let mut even = true;
        for (pos, &li) in items.iter().enumerate() {
            even &= matches_selector_with_has_cache(&view, li, &selector, &scoped, &mut cache)
                == (pos % 2 == 1);
        }
        (view.calls.get(), even)
    };
    let (s1, ok1) = nth_work(100);
    let (s2, ok2) = nth_work(200);
    assert!(
        ok1 && ok2,
        "scoped nth-of must keep matching even positions"
    );
    assert!(
        s2 <= s1 * 3,
        "quadratic scoped nth-of: n=100 -> {s1}, n=200 -> {s2}"
    );
}
#[test]
fn twelve_compound_descendant_chain_stays_linear() {
    let selector = parse(&format!("{}.b x", ".a ".repeat(10)));
    let work = |n: usize| -> usize {
        let mut dom = TestDom::new();
        let mut cur = dom.root();
        for _ in 0..n {
            cur = element(&mut dom, cur, "div", &[("class", "a")]);
        }
        let target = element(&mut dom, cur, "x", &[]);
        let view = ShadowView::new(&dom);
        assert!(!matches_selector(&view, target, &selector, &Ctx::default()));
        view.calls.get()
    };
    let (c1, c2) = (work(200), work(400));
    assert!(
        c2 <= c1 * 2 + 64,
        "backtracking: n=200 -> {c1}, n=400 -> {c2}"
    );
}
#[test]
fn mixed_combinator_chains_backtrack_correctly() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let a = element(&mut dom, root, "div", &[("class", "a")]);
    let b = element(&mut dom, a, "div", &[("class", "b")]);
    let inner = element(&mut dom, b, "div", &[("class", "b")]);
    let c = element(&mut dom, inner, "div", &[("class", "c")]);
    let w = element(&mut dom, root, "i", &[("class", "w")]);
    element(&mut dom, root, "i", &[("class", "x")]);
    let y = element(&mut dom, root, "i", &[("class", "y")]);
    let ctx = Ctx::default();
    assert!(
        matches_selector(&dom, c, &parse(".a > .b .c"), &ctx),
        "nearest .b has the wrong parent"
    );
    assert!(matches_selector(&dom, c, &parse(".a .b > .c"), &ctx));
    assert!(!matches_selector(&dom, c, &parse(".a > .c"), &ctx));
    assert!(
        matches_selector(&dom, y, &parse(".w ~ .y"), &ctx),
        "nearest .x sibling must not stop the scan"
    );
    assert!(!matches_selector(&dom, y, &parse(".z ~ .y"), &ctx));
    assert!(matches_selector(
        &dom,
        y,
        &parse(":is(.a > .b .c, .w ~ .y)"),
        &ctx
    ));
    assert!(!matches_selector(&dom, w, &parse(".w ~ .y"), &ctx));
    assert!(matches_selector(
        &dom,
        c,
        &parse(":is(.a .b ~ .c, .a > .b .c)"),
        &ctx
    ));
}
#[test]
fn has_sibling_combinators_do_not_descend_into_sibling_subtrees() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let anchor = element(&mut dom, root, "section", &[("class", "anchor")]);
    let a = element(&mut dom, root, "section", &[("class", "a")]);
    let mid = element(&mut dom, a, "div", &[("class", "mid")]);
    let b = element(&mut dom, mid, "div", &[("class", "b")]);
    let ctx = Ctx::default();
    assert!(matches_selector(
        &dom,
        anchor,
        &parse(".anchor:has(~ .a .b)"),
        &ctx
    ));
    assert!(
        matches_selector(&dom, anchor, &parse(".anchor:has(+ .a > .mid)"), &ctx)
            && matches_selector(&dom, b, &parse(".b"), &ctx)
    );
    assert!(
        !matches_selector(&dom, anchor, &parse(".anchor:has(~ .a > .b)"), &ctx)
            && !matches_selector(&dom, anchor, &parse(".anchor:has(+ .a > .b)"), &ctx)
    );
    assert!(!matches_selector(
        &dom,
        anchor,
        &parse(".anchor:has(~ .b)"),
        &ctx
    ));
    let work = |k: usize| -> usize {
        let mut dom = TestDom::new();
        let root = dom.root();
        let first = element(&mut dom, root, "section", &[]);
        let second = element(&mut dom, root, "section", &[]);
        for _ in 0..k {
            element(&mut dom, second, "div", &[]);
        }
        let view = ShadowView::new(&dom);
        assert!(!matches_selector(
            &view,
            first,
            &parse("section:has(~ .x)"),
            &ctx
        ));
        view.calls.get()
    };
    let (c1, c2) = (work(50), work(500));
    assert!(
        c2 <= c1 + 10,
        "has(~ .x) descended into sibling children: k=50 -> {c1}, k=500 -> {c2}"
    );
}

#[test]
fn class_word_attributes_match_whole_names_with_exact_case() {
    let mut dom = TestDom::new();
    let ctx = Ctx::default();
    let root = dom.root();
    let node = element(&mut dom, root, "p", &[("class", "one Two-x")]);
    for (selector, want) in [
        ("[class~=one]", true),
        ("[class~='Two-x']", true),
        ("[class~=two-x]", false),
        ("[class~=two-x i]", true),
        ("[class~=Two]", false),
        ("[class~='one Two-x']", false),
        ("[class~='']", false),
    ] {
        let attr = parse(selector);
        assert_eq!(
            matches_selector(&dom, node, &attr, &ctx),
            want,
            "{selector}"
        );
    }
}
