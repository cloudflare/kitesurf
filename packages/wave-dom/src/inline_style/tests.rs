use markup5ever::LocalName;
use sand::limits::StyleLimits;

use crate::{Document, NamespaceId, NodeId, SetAttrOutcome, ShadowRootMode};

fn page(html: &str) -> (Document, NodeId) {
    let doc = Document::from_html(html);
    let p = doc
        .query_selector(doc.root(), "p")
        .ok()
        .flatten()
        .expect("p");
    (doc, p)
}

/// Takes one property out, through Sand's declarations.
fn remove(doc: &mut Document, node: NodeId, name: &str) -> bool {
    let limits = StyleLimits::default();
    doc.change_inline_style(node, |style| style.remove(name, &limits).is_some())
}

fn style_text(doc: &Document, node: NodeId) -> Option<&str> {
    doc.attr(node, &LocalName::from("style"))
}

fn color(doc: &mut Document, node: NodeId) -> String {
    doc.resolve_styles();
    let style = doc.computed_style(node).expect("style");
    format!("{:?}", style.get_color())
}

#[test]
fn the_text_follows_the_declarations() {
    let (mut doc, p) = page("<p style='color:red;TOP:0;left:0'>x</p>");
    let red = color(&mut doc, p);
    assert!(!remove(&mut doc, p, "width"));
    assert_eq!(style_text(&doc, p), Some("color:red;TOP:0;left:0"));
    assert!(remove(&mut doc, p, "top"));
    assert_eq!(style_text(&doc, p), Some("color: red; left: 0px;"));
    assert_eq!(color(&mut doc, p), red);
    assert!(remove(&mut doc, p, "color"));
    assert_ne!(color(&mut doc, p), red);
    assert!(remove(&mut doc, p, "left"));
    assert_eq!(style_text(&doc, p), Some(""));
}

#[test]
fn repeated_changes_store_one_string_and_a_new_text_forgets_it() {
    let (mut doc, p) = page("<p style='color:red'>x</p>");
    let limits = StyleLimits::default();
    let empty = |doc: &mut Document, node: NodeId| {
        doc.change_inline_style(node, |style| {
            style.set_css_text("", &limits);
            true
        })
    };
    assert!(empty(&mut doc, p));
    let strings = doc.strings.len();
    for _ in 0..100 {
        assert!(empty(&mut doc, p));
    }
    assert_eq!(doc.strings.len(), strings);
    assert_eq!(doc.strings.deferred_count(), 1);

    doc.compact_attr_and_string_pools();
    assert_eq!(doc.strings.deferred_count(), 1);
    assert_eq!(style_text(&doc, p), Some(""));

    doc.set_attr(
        p,
        LocalName::from("style"),
        NamespaceId::None,
        None,
        "top:0",
    );
    assert_eq!(doc.strings.deferred_count(), 0);
    assert_eq!(style_text(&doc, p), Some("top:0"));
    assert!(empty(&mut doc, p));
    doc.remove_attr(p, &LocalName::from("style"), NamespaceId::None);
    assert_eq!(doc.strings.deferred_count(), 0);
    assert!(empty(&mut doc, p));
    doc.remove_node(p);
    assert_eq!(doc.strings.deferred_count(), 0);
}

#[test]
fn a_selector_that_reads_the_attribute_sees_the_change() {
    let css = "<style>p{color:green}p[style*=left]{color:red!important}</style>";
    let (mut doc, p) = page(&format!("{css}<p style='top:0;left:0'>x</p>"));
    let red = color(&mut doc, p);
    assert!(remove(&mut doc, p, "left"));
    assert_ne!(color(&mut doc, p), red);
    assert_eq!(style_text(&doc, p), Some("top: 0px;"));
}

#[test]
fn a_selector_in_a_shadow_tree_sees_the_change() {
    for rule in [
        ":host([style*=left]) b{color:red}",
        "::slotted([style*=left]){color:red}",
        "b[style*=left]{color:red}",
    ] {
        let mut doc = Document::from_html("<div style='top:0;left:0'><p>x</p></div>");
        let found = ["div", "p"].map(|name| doc.query_selector(doc.root(), name));
        let [host, p] = found.map(|node| node.expect("a selector").expect("an element"));
        let shadow = doc.attach_shadow(host, ShadowRootMode::Open);
        let shadow = shadow.expect("a shadow root");
        doc.add_shadow_stylesheet(shadow, rule);
        let [b, slot] = ["b", "slot"]
            .map(|name| doc.create_element(LocalName::from(name), NamespaceId::Html, None));
        for node in [b, slot] {
            assert!(doc.append_child(shadow, node));
        }
        for node in [p, b] {
            let style = LocalName::from("style");
            assert!(doc.set_attr(node, style, NamespaceId::None, None, "top:0;left:0"));
        }
        let colors = |doc: &mut Document| [b, p].map(|node| color(doc, node));
        let before = colors(&mut doc);
        assert_ne!(before[0], before[1], "{rule}");
        for node in [host, p, b] {
            assert!(remove(&mut doc, node, "left"));
        }
        let after = colors(&mut doc);
        assert_eq!(after[0], after[1], "{rule}");
    }
}

#[test]
fn set_attr_outcome_parses_a_new_style_at_once() {
    let (mut doc, p) = page("<p>x</p>");
    let outcome = doc.set_attr_outcome(
        p,
        LocalName::from("style"),
        NamespaceId::None,
        None,
        None,
        "background-image:url(a.png)",
    );
    assert_eq!(outcome, SetAttrOutcome::Changed);
    assert!(doc.element(p).expect("p").inline_style().is_some());
}

#[test]
fn a_copy_has_its_own_text() {
    let (mut doc, p) = page("<p style='top:0;left:0'>x</p>");
    assert!(remove(&mut doc, p, "left"));
    let copy = doc.deep_clone_node(p);
    assert!(remove(&mut doc, p, "top"));
    assert_eq!(style_text(&doc, copy), Some("top: 0px;"));
    assert_eq!(style_text(&doc, p), Some(""));
}
#[test]
fn a_write_to_many_declarations_copies_none_of_them() {
    let css = (0..50)
        .map(|i| format!("--p{i}:{i}px"))
        .collect::<Vec<_>>()
        .join(";");
    let (mut doc, p) = page(&format!("<p style='{css}'>x</p>"));
    let limits = StyleLimits::default();
    assert!(doc.change_inline_style(p, |style| style.set("left", "1px", false, &limits)));
    crate::sand_inline::BLOCK_CLONES.store(0, std::sync::atomic::Ordering::Relaxed);
    for i in 2..12 {
        let value = format!("{i}px");
        assert!(doc.change_inline_style(p, |style| style.set("left", &value, false, &limits)));
    }
    assert_eq!(
        crate::sand_inline::BLOCK_CLONES.load(std::sync::atomic::Ordering::Relaxed),
        0
    );
}

#[test]
fn a_copy_keeps_its_own_declarations_after_a_write() {
    let (mut doc, p) = page("<p style='top:0;left:0'>x</p>");
    assert!(remove(&mut doc, p, "left"));
    let copy = doc.deep_clone_node(p);
    assert!(remove(&mut doc, p, "top"));
    assert_eq!(style_text(&doc, p), Some(""));
    assert_eq!(style_text(&doc, copy), Some("top: 0px;"));
    let limits = StyleLimits::default();
    assert!(doc.change_inline_style(copy, |s| s.set("left", "5px", false, &limits)));
    assert_eq!(style_text(&doc, copy), Some("top: 0px; left: 5px;"));
    assert_eq!(style_text(&doc, p), Some(""));
}

#[test]
fn remove_attribute_forgets_the_edited_text() {
    let (mut doc, p) = page("<p style='top:0'>x</p>");
    assert!(remove(&mut doc, p, "top"));
    assert!(doc.remove_attr(p, &LocalName::from("style"), NamespaceId::None));
    assert_eq!(style_text(&doc, p), None);
    assert_eq!(doc.strings.deferred_count(), 0);
}

#[test]
fn invalid_and_unchanged_writes_leave_the_text_alone() {
    let (mut doc, p) = page("<p style='color:red'>x</p>");
    let limits = StyleLimits::default();
    assert!(!doc.change_inline_style(p, |s| s.set("color", "nonsense", false, &limits)));
    assert!(!doc.change_inline_style(p, |s| s.set("color", "red", false, &limits)));
    assert_eq!(style_text(&doc, p), Some("color:red"));
    assert!(doc.change_inline_style(p, |s| s.set("color", "red", true, &limits)));
    assert_eq!(style_text(&doc, p), Some("color: red !important;"));
    let style = doc.element(p).expect("p").inline_style().expect("style");
    assert!(style.is_important("color", &limits));
}

#[test]
fn custom_properties_keep_their_case_and_text() {
    let (mut doc, p) = page("<p style='--Foo: A b;'>x</p>");
    let limits = StyleLimits::default();
    assert!(doc.change_inline_style(p, |s| s.set("--Bar", "X y", false, &limits)));
    let style = doc.element(p).expect("p").inline_style().expect("style");
    assert_eq!(style.value("--Foo", &limits).as_deref(), Some("A b"));
    assert_eq!(style.value("--Bar", &limits).as_deref(), Some("X y"));
    assert_eq!(style_text(&doc, p), Some("--Foo: A b; --Bar: X y;"));
}

#[test]
fn a_longhand_change_rewrites_its_shorthand() {
    let (mut doc, p) = page("<p style='margin:1px 2px'>x</p>");
    let limits = StyleLimits::default();
    assert!(doc.change_inline_style(p, |s| s.set("margin-left", "3px", false, &limits)));
    assert_eq!(style_text(&doc, p), Some("margin: 1px 2px 1px 3px;"));
    assert_eq!(
        doc.element(p)
            .expect("p")
            .inline_style()
            .expect("style")
            .css_text(&limits),
        "margin: 1px 2px 1px 3px;"
    );
}
