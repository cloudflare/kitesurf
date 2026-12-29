use super::*;
use crate::cascade::{resolve_document, DocumentStyles};
use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, DomView, TestDom};
use crate::limits::SandConfig;

fn pair(css: &str) -> (DocumentStyles, StyleId, StyleId) {
    let mut dom = TestDom::new();
    let root = dom.root();
    let old = dom.create_element("div");
    dom.set_attr(old, "class", "old");
    dom.append_child(root, old);
    let new = dom.create_element("div");
    dom.set_attr(new, "class", "new");
    dom.append_child(root, new);
    let config = SandConfig::default();
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &config,
        &[css],
    );
    let old_style = styles.style_for(old.as_usize());
    let new_style = styles.style_for(new.as_usize());
    (styles, old_style, new_style)
}

#[test]
fn classifies_style_changes() {
    let cases: &[(&str, StyleDamage)] = &[
        (".old, .new { color: red }", StyleDamage::None),
        (
            ".old { color: red } .new { color: blue }",
            StyleDamage::Repaint,
        ),
        (
            ".old { background-color: red } .new { background-color: blue }",
            StyleDamage::Repaint,
        ),
        (
            ".old { width: 10px } .new { width: 20px }",
            StyleDamage::Layout,
        ),
        (
            ".old { font-size: 10px } .new { font-size: 20px }",
            StyleDamage::Layout,
        ),
        (
            ".old { display: block } .new { display: none }",
            StyleDamage::Boxes,
        ),
        (
            ".old { position: static } .new { position: absolute }",
            StyleDamage::Boxes,
        ),
        (
            ".old { float: none } .new { float: left }",
            StyleDamage::Boxes,
        ),
        (".old { --x: 1 } .new { --x: 2 }", StyleDamage::Repaint),
        (
            ".old { background-size: 1px } .new { background-size: 2px }",
            StyleDamage::Repaint,
        ),
        (
            ".old { border-spacing: 1px } .new { border-spacing: 2px }",
            StyleDamage::Layout,
        ),
        (
            ".old { transform-origin: 1px 1px } .new { transform-origin: 2px 2px }",
            StyleDamage::Layout,
        ),
        (
            ".old { offset-distance: 1px } .new { offset-distance: 2px }",
            StyleDamage::Layout,
        ),
    ];
    for &(css, expected) in cases {
        let (styles, old, new) = pair(css);
        assert_eq!(style_damage(&styles.pool, old, new), expected, "{css}");
    }
}
