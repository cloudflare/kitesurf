use super::*;

#[test]
fn element_fingerprint_hashes_classes() {
    let mut dom = TestDom::new();
    let a = dom.create_element("span");
    dom.set_attr(a, "class", "n");
    let b = dom.create_element("span");
    dom.set_attr(b, "class", "p");
    let c = dom.create_element("span");
    dom.set_attr(c, "class", "n");
    let d = dom.create_element("span");
    dom.set_attr(d, "class", "a bc");
    let e = dom.create_element("span");
    dom.set_attr(e, "class", "ab c");
    let fa = dom.element_fingerprint(a);
    assert_ne!(fa, dom.element_fingerprint(b));
    assert_eq!(fa, dom.element_fingerprint(c));
    assert_ne!(dom.element_fingerprint(d), dom.element_fingerprint(e));
}

#[test]
fn set_attr_case_folding_overwrite_and_empty_values() {
    let mut dom = TestDom::new();
    let node = dom.create_element("div");
    dom.set_attr(node, "class", "a b");
    dom.set_attr(node, "ID", "root");
    dom.set_attr(node, "Data-Foo", "Bar");
    assert_eq!(dom.attr_value(node, "data-foo"), Some("Bar"));
    assert_eq!(dom.attr_value(node, "DATA-FOO"), Some("Bar"));
    assert_eq!(dom.attr_value(node, "class"), Some("a b"));
    assert_eq!(dom.id_str(node), Some("root"));
    dom.set_attr(node, "DATA-FOO", "");
    assert_eq!(dom.attr_value(node, "data-foo"), Some(""));
    let mut names = Vec::new();
    assert!(dom.for_each_attr_name(node, |name| names.push(name.to_owned())));
    assert_eq!(names, ["class", "id", "data-foo"]);
    dom.set_attr(node, "title", "");
    assert_eq!(dom.attr_value(node, "title"), Some(""));
    let text = dom.create_text("hi");
    dom.set_attr(text, "id", "ignored");
    assert_eq!(dom.attr_value(text, "id"), None);
}

#[test]
fn flat_arenas_preserve_attrs_classes_text_and_style() {
    let mut dom = TestDom::new();
    let node = dom.create_element("div");
    dom.set_attr(node, "class", "a b c");
    dom.set_attr(node, "id", "root");
    dom.set_attr(node, "data-x", "1");
    dom.set_attr(node, "style", "color: red");
    dom.set_attr(node, "part", "p q");
    let text = dom.create_text("hello");
    dom.append_child(node, text);
    let mut classes = Vec::new();
    dom.for_each_class(node, &mut |class: &str| classes.push(class.to_owned()));
    assert_eq!(classes, ["a", "b", "c"]);
    assert!(dom.has_class(node, "b", false));
    let mut names = Vec::new();
    assert!(dom.for_each_attr_name(node, &mut |name: &str| names.push(name.to_owned())));
    assert_eq!(names, ["class", "id", "data-x", "style", "part"]);
    assert_eq!(dom.attr_value(node, "data-x"), Some("1"));
    assert_eq!(dom.inline_style(node), Some("color: red"));
    assert_eq!(dom.id_str(node), Some("root"));
    assert!(dom.has_part(node, "q"));
    assert!(!dom.is_empty_for_pseudo(node));
    dom.set_attr(node, "class", "only");
    let mut classes = Vec::new();
    dom.for_each_class(node, &mut |class: &str| classes.push(class.to_owned()));
    assert_eq!(classes, ["only"]);
    assert_eq!(dom.attr_value(node, "class"), Some("only"));
    assert_eq!(dom.attr_value(node, "data-x"), Some("1"));
    let empty_id = dom.create_element("span");
    dom.set_attr(empty_id, "id", "");
    assert_eq!(dom.id_str(empty_id), Some(""));
    let plain = dom.create_element("span");
    assert_eq!(dom.id_str(plain), None);
    assert!(std::mem::size_of::<NodeCold>() <= 40);
}
