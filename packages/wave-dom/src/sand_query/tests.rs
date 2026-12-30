use super::{
    closest_raw, matches_selector, query_selector, query_selector_all, try_parse_selector_list,
};
use crate::element::{NamespaceId, ShadowRootMode};
use crate::stylo_bridge;
use crate::{Document, NodeId};
use markup5ever::LocalName;
use stylo_dom::ElementState;

const SELECTORS: &[&str] = &[
    "div",
    "div span",
    "div > span",
    "div + p",
    "div ~ p",
    "body div p",
    ".a",
    "#x",
    "div.a",
    "*",
    "DIV",
    ".bar",
    "li:nth-child(2n+1)",
    "li:nth-child(odd)",
    "li:nth-last-child(2)",
    "div:nth-of-type(2)",
    "li:nth-child(2n of .a)",
    ":is(div, p)",
    "div:not(.a)",
    "div:has(> span)",
    "p:has(+ div)",
    ":where(.a, #x)",
    "[data-x]",
    "[data-x=v]",
    "[data-x~=v]",
    "[data-x|=v]",
    "[data-x^=v]",
    "[data-x=v i]",
    "[data-x=v s]",
    ":empty",
    ":root",
    ":scope",
    ":scope > div",
    ":scope div",
    ":host",
    ":host(div)",
    ":not(:host)",
    ":checked",
    ":disabled",
    ":hover",
    ":focus",
    "a:link",
    "div::before",
    "p::first-line",
    "",
    "div[",
    "div >",
    ":not(",
    "#1a",
    "a:bogus",
];

fn create(doc: &mut Document, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
    let id = doc.create_element(LocalName::from(tag), NamespaceId::Html, None);
    for (name, value) in attrs {
        doc.set_attr(id, LocalName::from(*name), NamespaceId::None, None, value);
    }
    id
}

struct Fixture {
    doc: Document,
    scopes: Vec<NodeId>,
}

fn fixtures() -> Vec<Fixture> {
    let mut html = Document::from_html(
        "<!doctype html><html><body>\
             <div id=host class=a data-x=v><span class=a><i class=b></i></span>\
             <template><i class=a></i></template></div>\
             <ul><li class=a>1</li><li class=b>2</li><li class=a>3</li></ul>\
             <p class=a data-x=\"v w\"></p><p></p>\
             <input id=in type=checkbox checked disabled>\
             <a href=/x>link</a><svg><circle class=a /></svg>\
             </body></html>",
    );
    let host = html.get_element_by_id("host").expect("host");
    let shadow = html
        .attach_shadow(host, ShadowRootMode::Open)
        .expect("shadow root");
    let inner = create(&mut html, "span", &[("class", "a"), ("data-x", "v")]);
    html.append_child(shadow, inner);
    let input = html.get_element_by_id("in").expect("input");
    html.set_element_state(input, ElementState::CHECKED | ElementState::DISABLED, true);
    html.set_element_state(input, ElementState::HOVER | ElementState::FOCUS, true);

    let mut quirks = Document::from_html(
        "<!doctype html><body><div id=FOO class=Bar data-x=V><p class=bar></p></div>\
             <div id=x class=a><span class=b></span></div></body>",
    );
    quirks.set_quirks_mode(style::context::QuirksMode::Quirks);

    let mut detached = Document::from_html(
        "<!doctype html><body><div id=x class=a><span class=a></span><p></p></div></body>",
    );
    let detached_root = detached.get_element_by_id("x").expect("x");
    detached.detach_node(detached_root);

    vec![
        Fixture {
            doc: html,
            scopes: vec![shadow],
        },
        Fixture {
            doc: quirks,
            scopes: Vec::new(),
        },
        Fixture {
            doc: detached,
            scopes: vec![detached_root],
        },
    ]
}

fn connected_nodes(doc: &Document) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![doc.root()];
    while let Some(node) = stack.pop() {
        out.push(node);
        let mut child = doc.links(node).and_then(|links| links.first_child());
        while let Some(id) = child {
            stack.push(id);
            child = doc.links(id).and_then(|links| links.next_sibling);
        }
        let el = doc.element(node);
        if let Some(shadow) = el.and_then(|el| el.shadow_root()) {
            stack.push(shadow);
        }
        if let Some(contents) = el.and_then(|el| el.template_contents()) {
            stack.push(contents);
        }
    }
    out
}

#[test]
fn namespace_selector_lists_parse_and_match() {
    let doc = Document::from_html(
        "<!doctype html><body><svg><circle id=c></circle></svg><p id=p></p></body>",
    );
    let prefixes = [("svg".to_owned(), "http://www.w3.org/2000/svg".to_owned())];
    let list = super::try_parse_selector_list_with_namespaces(&doc, "svg|circle", None, &prefixes)
        .expect("prefixed selector");
    let circle = doc.get_element_by_id("c").expect("circle");
    assert_eq!(
        super::query_selector_all_in_raw(&doc, doc.root(), &list),
        vec![circle]
    );
    assert!(super::try_parse_selector_list_with_namespaces(
        &doc,
        "missing|circle",
        None,
        &prefixes
    )
    .is_err());
    assert_eq!(
        super::try_parse_selector_list(&doc, "div[").unwrap_err(),
        "the selector could not be parsed"
    );
}

#[test]
fn sand_selector_queries_match_stylo() {
    for fixture in fixtures() {
        let doc = &fixture.doc;
        let nodes = connected_nodes(doc);
        let mut scopes = vec![doc.root()];
        scopes.extend(
            nodes
                .iter()
                .copied()
                .filter(|&id| doc.element(id).is_some()),
        );
        scopes.extend_from_slice(&fixture.scopes);
        for &selector in SELECTORS {
            let stylo_list = stylo_bridge::try_parse_selector_list(doc, selector);
            let sand_list = try_parse_selector_list(doc, selector);
            assert_eq!(stylo_list.is_ok(), sand_list.is_ok(), "parse {selector:?}");
            let (Ok(stylo_list), Ok(sand_list)) = (stylo_list, sand_list) else {
                continue;
            };
            for &scope in &scopes {
                assert_eq!(
                    query_selector(doc, scope, selector),
                    stylo_bridge::query_selector(doc, scope, selector),
                    "querySelector {selector:?} scope {scope:?}"
                );
                assert_eq!(
                    query_selector_all(doc, scope, selector),
                    stylo_bridge::query_selector_all(doc, scope, selector),
                    "querySelectorAll {selector:?} scope {scope:?}"
                );
                assert_eq!(
                    doc.query_selector(scope, selector),
                    stylo_bridge::query_selector(doc, scope, selector),
                    "Document::querySelector {selector:?} scope {scope:?}"
                );
                assert_eq!(
                    doc.query_selector_all(scope, selector),
                    stylo_bridge::query_selector_all(doc, scope, selector),
                    "Document::querySelectorAll {selector:?} scope {scope:?}"
                );
            }
            for &node in &nodes {
                assert_eq!(
                    matches_selector(doc, node, selector),
                    stylo_bridge::matches_selector(doc, node, selector),
                    "matches {selector:?} node {node:?}"
                );
                assert_eq!(
                    closest_raw(doc, node, &sand_list),
                    stylo_bridge::closest_raw(doc, node, &stylo_list),
                    "closest {selector:?} node {node:?}"
                );
            }
        }
    }
}

#[test]
fn chrome_selector_validity_is_pinned() {
    let doc = Document::from_html(
        "<!doctype html><body><div attr class=x><span id=s></span></div></body>",
    );
    // Chrome accepts these in querySelector and matches.
    let valid = [
        "::before",
        ":is(.a, !!)",
        ":is(.a, :unknown-foo)",
        ":is()",
        ":nth-child(2n of .a)",
        ":host",
        ":host(.a)",
        ":host-context(.a)",
        ":state(x)",
        ":-webkit-any(.a)",
        "::-webkit-scrollbar",
        "[attr",
        "[attr='x",
        "[attr=x",
        "[attr=x ",
        "[attr=x i",
        "a\\",
        ".a\\",
        "#a\\",
        "[attr=\\",
        "[attr=x\\",
        ".\\31 23",
        "#\\31 23",
        "div\\2e a",
        ":scope > a",
    ];
    for selector in valid {
        assert!(
            try_parse_selector_list(&doc, selector).is_ok(),
            "{selector}"
        );
    }
    // Chrome rejects these with a SyntaxError; only the empty selector has its own message.
    let invalid = [
        ":has(:has(.a))",
        "> a",
        "a,",
        "a,,b",
        "[attr=",
        "[",
        ":not(.x, !!)",
        ":has(!!)",
        ":-webkit-any(!!)",
        "div:not(",
        "::slotted(",
    ];
    for selector in invalid {
        assert_eq!(
            try_parse_selector_list(&doc, selector).unwrap_err(),
            "the selector could not be parsed",
            "{selector}"
        );
    }
    assert_eq!(
        try_parse_selector_list(&doc, "").unwrap_err(),
        "The provided selector is empty."
    );
    let div = doc.query_selector(doc.root(), "div").unwrap().unwrap();
    assert!(!super::matches_selector(&doc, div, "::before").unwrap());
    assert!(!super::matches_selector(&doc, div, ":host").unwrap());
}

#[test]
fn selector_cache_reuses_parses_and_stays_bounded() {
    let doc = Document::from_html("<!doctype html><body><p></p></body>");
    let parses = || super::PARSE_COUNT.with(|count| count.get());
    let start = parses();
    try_parse_selector_list(&doc, "div[data-x]").expect("valid");
    try_parse_selector_list(&doc, "div[data-x]").expect("valid");
    assert_eq!(parses(), start + 1, "second query reuses the cached parse");
    for index in 0..super::SELECTOR_CACHE_CAP + 8 {
        let selector = format!("div[data-x=\"{index}\"]");
        try_parse_selector_list(&doc, &selector).expect("valid");
    }
    let cache_len = doc
        .rare_doc
        .as_deref()
        .expect("rare doc")
        .sand_selector_cache
        .borrow()
        .len();
    assert_eq!(cache_len, super::SELECTOR_CACHE_CAP);
    let filled = parses();
    try_parse_selector_list(&doc, "div[data-x]").expect("valid");
    assert_eq!(
        parses(),
        filled,
        "an entry kept in the full cache is reused"
    );
    try_parse_selector_list(&doc, "span[data-y]").expect("valid");
    assert_eq!(
        parses(),
        filled + 1,
        "a full cache still parses new selectors"
    );
}
