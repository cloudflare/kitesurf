use super::*;
use crate::dom::TestDom;

fn assert_key(input: &str, expected: RightmostKeyRef<'_>) {
    assert_eq!(parse_one(input).rightmost_key(), expected, "{input}");
}

#[test]
fn borrowed_rightmost_keys_match_owned() {
    for input in [".a", "#id", "div", "[href]", ":is(.a, .b)", "*"] {
        let selector = parse_one(input);
        let mut borrowed = Vec::new();
        for_each_rightmost_key(&selector, |key| borrowed.push(key.to_owned_key()));
        assert_eq!(
            borrowed.as_slice(),
            extract_rightmost_keys(&selector).as_slice(),
            "{input}"
        );
    }
}

#[test]
fn wide_where_list_keeps_all_tag_keys() {
    let selector = parse_one(":where(h1, h2, h3, h4, h5, h6, p, ul, ol, li, pre, code)");
    let expected: Vec<RightmostKey> = [
        "h1", "h2", "h3", "h4", "h5", "h6", "p", "ul", "ol", "li", "pre", "code",
    ]
    .into_iter()
    .map(|tag| RightmostKey::Tag(tag.to_owned()))
    .collect();
    assert_eq!(
        extract_rightmost_keys(&selector).as_slice(),
        expected.as_slice()
    );
}

#[test]
fn duplicate_rightmost_keys_deduplicate() {
    let selector = parse_one(":where(div a, p a, li a)");
    let keys = extract_rightmost_keys(&selector);
    assert_eq!(
        keys.as_slice(),
        [RightmostKey::Tag("a".to_owned())].as_slice()
    );
}

#[test]
fn nested_is_lists_collect_keys_in_place() {
    let selector = parse_one(":is(:is(.a, .b), :is(.c, .d))");
    let keys = extract_rightmost_keys(&selector);
    let expected: Vec<RightmostKey> = ["a", "b", "c", "d"]
        .into_iter()
        .map(|name| RightmostKey::Class(name.to_owned()))
        .collect();
    assert_eq!(keys, expected);
    let deep = format!("{}:is(.a, .b){}", ":is(".repeat(20), ")".repeat(20));
    let keys = extract_rightmost_keys(&parse_one(&deep));
    let expected: Vec<RightmostKey> = ["a", "b"]
        .into_iter()
        .map(|name| RightmostKey::Class(name.to_owned()))
        .collect();
    assert_eq!(keys, expected);
    let wide = format!(
        ":is({}, .a0)",
        (0..MAX_RIGHTMOST_KEYS)
            .map(|i| format!(".a{i}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let keys = extract_rightmost_keys(&parse_one(&wide));
    assert_eq!(keys.as_slice(), [RightmostKey::Universal].as_slice());
}

#[test]
fn rarest_rightmost_class_wins_with_presence() {
    let mut presence = scan_doc_presence(&TestDom::new());
    presence.class_freq[(hash_str("dir") as usize) & 2047] = 500;
    presence.class_freq[(hash_str("atm_rare") as usize) & 2047] = 2;
    let selector = parse_one(".dir.atm_rare");
    let mut keys = Vec::new();
    for_each_rightmost_key_with_presence(&selector, Some(&presence), |key| {
        keys.push(key);
    });
    assert_eq!(keys.as_slice(), [RightmostKeyRef::Class("atm_rare")]);
}

#[test]
fn first_rightmost_class_kept_without_presence() {
    let selector = parse_one(".a.b");
    let mut keys = Vec::new();
    for_each_rightmost_key(&selector, |key| keys.push(key));
    assert_eq!(keys.as_slice(), [RightmostKeyRef::Class("a")]);
}

#[test]
fn rightmost_ranking_prefers_id_class_attr_tag() {
    assert_key("div.cls[data-x]#id", RightmostKeyRef::Id("id"));
    assert_key("div[data-x].cls", RightmostKeyRef::Class("cls"));
    assert_key("div[data-x]", RightmostKeyRef::Attr("data-x"));
    assert_key("div", RightmostKeyRef::Tag("div"));
}

#[test]
fn rightmost_first_wins_ties_and_stops_at_combinator() {
    assert_key(".a.b", RightmostKeyRef::Class("a"));
    assert_key("#a#b", RightmostKeyRef::Id("a"));
    assert_key("div.foo span", RightmostKeyRef::Tag("span"));
    for input in ["*", ".anc *", ":hover", ":is(.a, .b)"] {
        assert_key(input, RightmostKeyRef::Universal);
    }
}

#[test]
fn rightmost_key_borrows_from_ops_without_cloning() {
    for input in [".a", "#id", "div", "[href]"] {
        let selector = parse_one(input);
        let op_str = selector.ops.iter().find_map(|op| match op {
            SelectorOp::Id(value) => Some(&value[..]),
            SelectorOp::Class(value) => Some(&value[..]),
            SelectorOp::Attr(attr) => Some(&attr.name[..]),
            SelectorOp::Tag { name, .. } => Some(&name[..]),
            _ => None,
        });
        let op_str = op_str.unwrap_or_else(|| panic!("{input}: expected a keyed op"));
        let borrowed = match selector.rightmost_key() {
            RightmostKeyRef::Id(value)
            | RightmostKeyRef::Class(value)
            | RightmostKeyRef::Attr(value)
            | RightmostKeyRef::Tag(value) => value,
            RightmostKeyRef::Universal => panic!("{input}: unexpected universal key"),
        };
        assert_eq!(borrowed, op_str, "{input}");
        assert!(std::ptr::eq(borrowed.as_ptr(), op_str.as_ptr()), "{input}");
    }
}

#[test]
fn selector_equality_still_tracks_ops() {
    assert_eq!(parse_one(".a.b"), parse_one(".a.b"));
    assert_ne!(parse_one(".a.b"), parse_one(".b.a"));
    assert_ne!(parse_one("#a"), parse_one(".a"));
    assert_eq!(parse_one("*"), parse_one("*"));
}
