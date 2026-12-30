use super::*;
use crate::limits::StyleLimits;
use crate::selectors::{parse_selector_list_with_namespaces, NamespaceMap};

#[test]
fn serializes_canonical_selector_text_and_round_trips() {
    let limits = StyleLimits::default();
    let namespaces =
        NamespaceMap::from_declarations(None, &[("ns".to_string(), "urn:ns".to_string())]);
    let cases = [
        ("*", "*"),
        ("div.foo#bar", "div.foo#bar"),
        ("div > p + a ~ span", "div > p + a ~ span"),
        ("div p", "div p"),
        ("[att]", "[att]"),
        ("[att=val]", "[att=\"val\"]"),
        ("[att~=val]", "[att~=\"val\"]"),
        ("[att|=val]", "[att|=\"val\"]"),
        ("[att^=val]", "[att^=\"val\"]"),
        ("[att$=val]", "[att$=\"val\"]"),
        ("[att*=val]", "[att*=\"val\"]"),
        ("[att=\"val\" i]", "[att=\"val\" i]"),
        ("a:hover:focus", "a:hover:focus"),
        (":not(.a, .b)", ":not(.a, .b)"),
        (":where(.a)", ":where(.a)"),
        (":nth-child(odd)", ":nth-child(2n+1)"),
        (":nth-child(even of .a, .b)", ":nth-child(2n of .a, .b)"),
        (":nth-child(+3n-0)", ":nth-child(3n)"),
        (":nth-child(2n+1 of .foo)", ":nth-child(2n+1 of .foo)"),
        (":nth-of-type(-n+3)", ":nth-of-type(-n+3)"),
        ("p::before", "p::before"),
        ("p:before", "p::before"),
        ("p::first-letter", "p::first-letter"),
        ("::part(foo)", "::part(foo)"),
        ("::part(a b)", "::part(a b)"),
        ("::part(foo)::before", "::part(foo)::before"),
        ("::cue(b)", "::cue(b)"),
        ("::slotted(x)", "::slotted(x)"),
        (":has(> .a)", ":has(> .a)"),
        (":has(> a)", ":has(> a)"),
        (":has(.a)", ":has(.a)"),
        (":is(.a, .b)", ":is(.a, .b)"),
        (":lang(en)", ":lang(en)"),
        (":dir(rtl)", ":dir(rtl)"),
        ("ns|a", "ns|a"),
        ("*|a", "a"),
        ("|a", "|a"),
        ("*|*", "*"),
        ("[|attr]", "[attr]"),
        ("[*|attr]", "[*|attr]"),
        ("*.a", ".a"),
        (".a\\:b", ".a\\:b"),
        (".\\31 a", ".\\31 a"),
        ("#\\31 23", "#\\31 23"),
    ];
    for (input, expected) in cases {
        parse_selector_list_with_namespaces(input, &limits, &namespaces).expect(input);
        let text = serialize_selector_list_with_namespaces(input, &namespaces);
        assert_eq!(text, expected, "{input}");
        parse_selector_list_with_namespaces(&text, &limits, &namespaces).expect(&text);
        assert_eq!(
            serialize_selector_list_with_namespaces(&text, &namespaces),
            text,
            "{input}"
        );
    }
}

#[test]
fn namespace_prefixes_follow_the_default_namespace() {
    let namespaces = NamespaceMap::from_declarations(
        Some("urn:ns"),
        &[("ns".to_string(), "urn:ns".to_string())],
    );
    let cases = [
        ("*|a", "*|a"),
        ("*|*", "*|*"),
        ("ns|a", "a"),
        ("|a", "|a"),
        ("[ns|attr]", "[ns|attr]"),
        ("[|attr]", "[attr]"),
        ("[ *|attr ]", "[*|attr]"),
    ];
    for (input, expected) in cases {
        let text = serialize_selector_list_with_namespaces(input, &namespaces);
        assert_eq!(text, expected, "{input}");
    }
}
