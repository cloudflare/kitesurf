use markup5ever::LocalName;
use style::properties::{PropertyDeclarationBlock, PropertyId};
use style::stylesheets::UrlExtraData;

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

/// Takes one property out. A new value would need a parser context, and how values are parsed
/// is for the tests of the core.
fn remove(doc: &mut Document, node: NodeId, name: &str) -> bool {
    let id = PropertyId::parse_enabled_for_all_content(name).expect("a property");
    doc.change_inline_style(node, |block, _| {
        let first = block.first_declaration_to_remove(&id)?;
        let mut changed = block.clone();
        changed.remove_property(&id, first);
        Some(changed)
    })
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
    let empty =
        |_: &PropertyDeclarationBlock, _: &UrlExtraData| Some(PropertyDeclarationBlock::new());
    assert!(doc.change_inline_style(p, empty));
    let strings = doc.strings.len();
    for _ in 0..100 {
        assert!(doc.change_inline_style(p, empty));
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
    assert!(doc.change_inline_style(p, empty));
    doc.remove_attr(p, &LocalName::from("style"), NamespaceId::None);
    assert_eq!(doc.strings.deferred_count(), 0);
    assert!(doc.change_inline_style(p, empty));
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
