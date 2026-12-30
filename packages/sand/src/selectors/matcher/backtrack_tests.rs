use super::*;
use crate::dom::TestDom;
use crate::limits::StyleLimits;
fn parse(input: &str) -> Sel {
    let mut list = crate::selectors::parse_selector_list(input, &StyleLimits::default())
        .expect("selector parses");
    list.selectors.remove(0)
}
fn child(dom: &mut TestDom, parent: NodeId, tag: &str) -> NodeId {
    let node = dom.create_element(tag);
    dom.append_child(parent, node);
    node
}
#[test]
fn deep_descendant_chain_aborts_without_hanging() {
    let mut dom = TestDom::new();
    let mut cur = dom.root();
    for _ in 0..100 {
        cur = child(&mut dom, cur, "div");
    }
    let selector = parse(&format!("{} span", "div ".repeat(100)));
    let ctx = Ctx {
        scope_root: Some(dom.root()),
        ..Ctx::default()
    };
    assert!(!matches_selector(&dom, cur, &selector, &ctx));
}
#[test]
fn normal_descendant_and_sibling_selectors_still_match() {
    let mut dom = TestDom::new();
    let root = dom.root();
    let h1 = child(&mut dom, root, "h1");
    let div = child(&mut dom, root, "div");
    let p = child(&mut dom, div, "p");
    let span = child(&mut dom, p, "span");
    let sibling_p = child(&mut dom, root, "p");
    let ctx = Ctx::default();
    assert!(matches_selector(&dom, span, &parse("div p span"), &ctx));
    assert!(matches_selector(&dom, sibling_p, &parse("h1 ~ p"), &ctx));
    assert!(!matches_selector(&dom, h1, &parse("h1 ~ p"), &ctx));
}

#[test]
fn selector_deeper_than_the_match_depth_limit_returns_false() {
    let mut dom = TestDom::new();
    let mut cur = dom.root();
    for _ in 0..MAX_MATCH_DEPTH + 4 {
        cur = child(&mut dom, cur, "div");
    }
    let ctx = Ctx::default();
    let shallow = parse(&format!("{}div", "div ".repeat(99)));
    assert!(matches_selector(&dom, cur, &shallow, &ctx));
    let deep = parse(&format!(
        "{}div",
        "div ".repeat(MAX_MATCH_DEPTH as usize + 3)
    ));
    assert!(!matches_selector(&dom, cur, &deep, &ctx));
}
