use super::{
    add_quotes, computed_inline_check, counter_ops_from_computed, element_box_style,
    is_filtered_inline, is_relative_inline, list_style_type, marker_image_size, ListStyle,
};
use rustc_hash::FxHashSet;
use sand::cascade::DocumentStyles;
use style::counter_style::CounterStyle;
use wave_dom::{Document, NaturalSize, NodeId};

fn both(css: &str, body: &str) -> (Document, DocumentStyles, NodeId) {
    let html = format!("<style>{css}</style>{body}");
    let (doc, styles) = wave_dom::sand_dom::styled_by_both(&html);
    let node = doc
        .query_selector(doc.root(), "#x")
        .expect("selector")
        .expect("node");
    (doc, styles, node)
}

#[test]
fn inline_and_box_style_match_stylo() {
    for (css, body) in [
        ("", "<div id=x>t</div>"),
        ("#x{display:block}", "<span id=x>t</span>"),
        ("", "<input id=x type=checkbox>"),
        ("#x{appearance:none}", "<input id=x type=checkbox>"),
        ("#x{display:ruby-base}", "<div id=x>t</div>"),
        ("#x{display:ruby-base}", "<ruby><div id=x>t</div></ruby>"),
    ] {
        let (doc, styles, node) = both(css, body);
        let el = doc.element(node).expect("element");
        let computed = doc.computed_style(node).expect("stylo");
        let style = styles.style_for(node.index() as usize);
        let expected = crate::box_builder::computed_inline_check(&doc, el, &computed);
        let actual = computed_inline_check(&doc, el, &styles.pool, style);
        assert!(actual == expected, "{css} {body}");
        let expected = crate::box_builder::element_box_style(&doc, node, el, &computed);
        let actual = element_box_style(&doc, node, el, &styles.pool, style);
        let key = |s: &crate::style_extract::BoxStyle| {
            (
                s.display,
                s.padding(),
                s.border,
                s.flex_direction(),
                s.align_content(),
            )
        };
        assert_eq!(key(&actual), key(&expected), "{css} {body}");
    }
}

#[test]
fn marker_reads_match_stylo() {
    for css in [
        "",
        "li{list-style-type:none}",
        "li{list-style-type:'>> '}",
        "li{list-style-type:symbols(cyclic 'p' 'q')}",
        "li{quotes:'«' '»'}",
    ] {
        let (doc, styles, node) = both(css, "<ul><li id=x>item</li></ul>");
        let computed = doc.computed_style(node).expect("stylo");
        let style = styles.style_for(node.index() as usize);
        let mut expected = FxHashSet::default();
        crate::marker_chars::add_quotes(computed.get_quotes(), &mut expected);
        let mut actual = FxHashSet::default();
        add_quotes(&styles.pool, style, &mut actual);
        assert_eq!(actual, expected, "{css}");
        let sand = list_style_type(&styles.pool, style);
        match &computed.get_list().list_style_type.0 {
            CounterStyle::None => assert_eq!(sand, ListStyle::None, "{css}"),
            CounterStyle::String(text) => {
                let expected = ListStyle::Text(text.as_ref().to_owned());
                assert_eq!(sand, expected, "{css}");
            }
            CounterStyle::Name(name) => {
                assert_eq!(sand, ListStyle::Counter(name.0.to_string()), "{css}");
            }
            CounterStyle::Symbols { .. } => {
                let ok = matches!(&sand, ListStyle::Counter(text)
                        if text.starts_with("symbols("));
                assert!(ok, "{css}: {sand:?}");
            }
        }
    }
}

#[test]
fn marker_image_size_matches_stylo() {
    let mut size = NaturalSize::default();
    size.width = Some(10.0);
    for css in [
        "",
        "li{list-style-image:url(https://a/a.png)}",
        "li{list-style-image:url(https://a/b.png)}",
        "li{list-style-image:linear-gradient(red,red)}",
    ] {
        let (mut doc, styles, node) = both(css, "<ul><li id=x>item</li></ul>");
        assert!(doc.set_marker_image_size("https://a/a.png", size));
        let computed = doc.computed_style(node).expect("stylo");
        let expected = crate::box_builder::markers::marker_image_size(&doc, &computed);
        let style = styles.style_for(node.index() as usize);
        let actual = marker_image_size(&doc, &styles.pool, style);
        assert_eq!(actual, expected, "{css}");
    }
}

#[test]
fn counter_ops_match_stylo() {
    for css in [
        "",
        "div{counter-reset:a}",
        "div{counter-reset:reversed(a)}",
        "div{counter-increment:none}",
    ] {
        let (doc, styles, node) = both(css, "<div id=x>t</div>");
        let computed = doc.computed_style(node).expect("stylo");
        let expected = crate::box_builder::counter_ops_from_computed(&computed);
        let style = styles.style_for(node.index() as usize);
        let actual = counter_ops_from_computed(&styles.pool, style);
        assert_eq!(actual, expected, "{css}");
    }
}

#[test]
fn inline_flags_match_stylo() {
    let cases = [
        "",
        "#x{display:block}",
        "#x{filter:blur(1px)}",
        "#x{backdrop-filter:blur(1px)}",
        "#x{position:relative}",
    ];
    for css in cases {
        let (doc, styles, node) = both(css, "<span id=x>t</span>");
        let cv = doc.computed_style(node).expect("stylo");
        let style = styles.style_for(node.index() as usize);
        let filtered = crate::style_extract::is_filtered_inline(&cv);
        assert!(is_filtered_inline(&styles.pool, style) == filtered, "{css}");
        let relative = crate::style_extract::is_relative_inline(&cv);
        assert!(is_relative_inline(&styles.pool, style) == relative, "{css}");
    }
}
