use super::*;

fn parse(css: &str) -> RuleList {
    RuleList::parse(css, &StyleLimits::default())
}

#[test]
fn parses_style_and_media_rules() {
    let list = parse(".a{color:red} @media print{.b{color:blue}}");
    assert_eq!(list.len(), 2);
    assert_eq!(list.get(0).unwrap().css_text(), ".a { color: red; }");
    assert_eq!(list.get(1).unwrap().nested().unwrap().len(), 1);
}

#[test]
fn inserts_and_removes_rules() {
    let limits = StyleLimits::default();
    let mut list = parse(".a{color:red} @media print{.b{color:blue}}");
    list.insert(1, ".c{}", &limits).unwrap();
    assert_eq!(list.len(), 3);
    let CssRule::Style { selector, .. } = list.get(1).unwrap() else {
        panic!("expected style rule");
    };
    assert_eq!(selector, ".c");
    assert_eq!(list.insert(9, ".d{}", &limits), Err(InsertError::IndexSize));
    assert_eq!(list.insert(0, "", &limits), Err(InsertError::Syntax));
    assert_eq!(
        list.insert(0, ".a{} .b{}", &limits),
        Err(InsertError::Syntax)
    );
    assert_eq!(
        list.insert(1, "@import url(x);", &limits),
        Err(InsertError::Hierarchy)
    );
    assert_eq!(list.insert(0, "@import url(x);", &limits), Ok(()));
    assert_eq!(list.remove(5), Err(RemoveError::IndexSize));
    assert_eq!(list.remove(0), Ok(()));
}

#[test]
fn drops_invalid_selectors_and_keeps_nesting() {
    assert_eq!(parse("..x{} .y{}").len(), 1);
    let nested = parse(".a { .b { color: red } }");
    assert_eq!(nested.len(), 1);
    let inner = nested.get(0).unwrap().nested().unwrap();
    assert_eq!(inner.len(), 1);
    assert_eq!(inner.get(0).unwrap().css_text(), ".b { color: red; }");
}
