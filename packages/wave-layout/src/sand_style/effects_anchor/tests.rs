use super::*;
use sand::cascade::resolve_document;
use sand::dom::{DefaultFontMetrics, DefaultMediaEnv, TestDom};
use sand::SandConfig;
use sand::DomView;

fn sand_style(declarations: &str) -> BoxStyle {
    let mut dom = TestDom::new();
    let div = dom.create_element("div");
    dom.set_attr(div, "style", declarations);
    dom.append_child(dom.root(), div);
    let config = SandConfig::default();
    let styles = resolve_document(
        &dom,
        &DefaultMediaEnv::default(),
        &DefaultFontMetrics,
        &config,
        &[],
    );
    crate::sand_style::box_style(&styles.pool, styles.style_for(1), None)
}

fn stylo_style(declarations: &str) -> BoxStyle {
    use markup5ever::LocalName;
    use wave_dom::element::NamespaceId;
    use wave_dom::Document;
    let mut doc = Document::new();
    let div = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
    let attr = LocalName::from("style");
    doc.set_attr(div, attr, NamespaceId::None, None, declarations);
    doc.append_child(doc.root(), div);
    doc.resolve_styles();
    let computed = doc.computed_style(div).expect("computed style");
    crate::style_extract::extract_box_style(&computed)
}

#[test]
fn sand_deferred_transform_matches_stylo() {
    let css = "translate: 50% 10px; rotate: 90deg;";
    let sand = sand_style(css);
    let stylo = stylo_style(css);
    sand.resolve_deferred_transform(100.0, 40.0);
    stylo.resolve_deferred_transform(100.0, 40.0);
    let expected = stylo.transform().expect("stylo matrix");
    let actual = sand.transform().expect("sand matrix");
    for (a, b) in actual.iter().zip(expected.iter()) {
        assert!(
            (a - b).abs() < 1e-4,
            "expected {expected:?}, got {actual:?}"
        );
    }
}

#[test]
fn sand_anchor_fields_match_stylo() {
    let cases = [
        "left: anchor(left, 5px);",
        "top: anchor(--a bottom);",
        "left: calc(anchor(--x left, calc(anchor(--x left, 20%) + 20px)) + 20px);",
        "height: anchor-size(--x height, anchor-size(--a1 width));",
        "width: anchor-size(--a width, 50%);",
        "position-area: top left;",
        "margin-left: anchor-size(width);",
    ];
    for css in cases {
        let sand = sand_style(css);
        let stylo = stylo_style(css);
        assert_eq!(sand.anchor_rare(), stylo.anchor_rare(), "{css}");
        assert_eq!(sand.inset(), stylo.inset(), "{css}");
        assert_eq!(sand.margin, stylo.margin, "{css}");
        assert_eq!(sand.width, stylo.width, "{css}");
        assert_eq!(sand.height, stylo.height, "{css}");
    }
}
