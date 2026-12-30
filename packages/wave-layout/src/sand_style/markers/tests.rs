use super::{
    add_quotes, computed_inline_check, counter_ops_from_computed, element_box_style,
    element_quotes, is_filtered_inline, is_math_container, is_relative_inline, list_style_type,
    marker_image_size, marker_style_for, marker_style_from_computed, pseudo_counter_ops,
    pseudo_quotes, pseudo_style, style_quotes, ListStyle, Quotes,
};
use rustc_hash::FxHashSet;
use sand::cascade::{build_rule_index, resolve_env, DocumentStyles};
use sand::computed::DisplayMode as SandDisplay;
use sand::at_rules::counter_style::CounterStyle as SandCounterStyle;
use sand::dom::{DefaultFontMetrics, DefaultMediaEnv};
use sand::limits::StyleLimits;
use sand::selectors::PseudoElement;
use style::counter_style::CounterStyle;
use style::values::specified::box_::{DisplayInside, DisplayOutside};
use wave_dom::sand_dom::{styled_by_both, SandDom};
use wave_dom::{Document, NaturalSize, NodeId};

use super::super::box_inputs::PseudoResolver;

fn find(doc: &Document, selector: &str) -> NodeId {
    doc.query_selector(doc.root(), selector)
        .expect("selector")
        .expect("node")
}

fn sand_display(styles: &DocumentStyles, node: NodeId) -> SandDisplay {
    styles
        .pool
        .get(styles.style_for(node.index() as usize))
        .display
}

fn both(css: &str, body: &str) -> (Document, DocumentStyles, NodeId) {
    let html = format!("<style>{css}</style>{body}");
    let (doc, styles) = styled_by_both(&html);
    let node = find(&doc, "#x");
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
        let actual = element_box_style(&doc, node, el, &styles.pool, style, None);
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
        "li{quotes:auto}",
        "li{quotes:none}",
    ] {
        let (doc, styles, node) = both(css, "<ul><li id=x>item</li></ul>");
        let computed = doc.computed_style(node).expect("stylo");
        let style = styles.style_for(node.index() as usize);
        let mut expected = FxHashSet::default();
        crate::marker_chars::add_quotes(computed.get_quotes(), &mut expected);
        let mut actual = FxHashSet::default();
        add_quotes(&styles.pool, style, &mut actual);
        assert_eq!(actual, expected, "{css}");
        let quotes = stylo_quotes(&computed);
        assert_eq!(style_quotes(&styles.pool, style), quotes, "{css}");
        assert_eq!(element_quotes(&styles, &styles.pool, node), quotes, "{css}");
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
        "li{list-style-image:image(red)}",
        "li{list-style-image:image-set(url(https://a/a.png) 1x)}",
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
        "div{counter-increment:none}",
        "div{counter-reset:a 1 b 2}",
    ] {
        let (doc, styles, node) = both(css, "<div id=x>t</div>");
        let computed = doc.computed_style(node).expect("stylo");
        let expected = crate::box_builder::counter_ops_from_computed(&computed);
        let style = styles.style_for(node.index() as usize);
        let actual = counter_ops_from_computed(&styles.pool, style);
        assert_eq!(actual, expected, "{css}");
    }
    // Chrome drops reversed(), so both Sand twins yield no ops.
    let (_, styles, node) = both("div{counter-reset:reversed(a)}", "<div id=x>t</div>");
    let style = styles.style_for(node.index() as usize);
    assert!(counter_ops_from_computed(&styles.pool, style).is_empty());
    assert!(crate::sand_style::box_inputs::counter_ops(&styles.pool, style).is_empty());
}
fn stylo_quotes(cv: &style::properties::ComputedValues) -> Quotes {
    let style::values::computed::Quotes::QuoteList(list) = cv.get_quotes() else {
        return Quotes::Auto;
    };
    let pairs = list.0.iter().map(|p| {
        let open: &str = &p.opening;
        let close: &str = &p.closing;
        (open.to_owned(), close.to_owned())
    });
    Quotes::QuoteList(pairs.collect())
}

#[test]
fn marker_style_matches_stylo() {
    for css in [
        "",
        "li{list-style-type:none}",
        "li{list-style-type:'>> '}",
        "li{list-style-type:symbols(cyclic 'p' 'q')}",
        "li{list-style-type:custom-name}",
    ] {
        let (doc, styles, node) = both(css, "<ul><li id=x>item</li></ul>");
        let cv = doc.computed_style(node).expect("stylo");
        let scope = doc.root();
        let mut stylo_author = crate::counters::AuthorCounterStyles::new(&doc);
        let expected = crate::box_builder::markers::marker_style_from_computed(
            &cv.get_list().list_style_type.0,
            scope,
            &mut stylo_author,
        );
        let mut lookup = |_: &str, _: NodeId| -> Option<(NodeId, SandCounterStyle)> { None };
        let mut author =
            crate::sand_style::counter_styles::SandAuthorCounterStyles::new(scope, &mut lookup);
        let pool = &styles.pool;
        let style = styles.style_for(node.index() as usize);
        let actual = marker_style_from_computed(pool, style, scope, &mut author);
        assert_eq!(format!("{actual:?}"), format!("{expected:?}"), "{css}");
        let fallback = crate::style_extract::ListStyleType::Disc;
        let actual = marker_style_for(&styles, pool, node, None, scope, fallback, &mut author);
        assert_eq!(format!("{actual:?}"), format!("{expected:?}"), "{css}");
    }
}

#[test]
fn math_display_and_container_match_stylo() {
    let css = "#d{display:math} #e{display:block math} #f{display:inline math}";
    let html = format!(
        "<style>{css}</style><math id=a><mrow id=b><mi id=c>x</mi></mrow></math>\
         <math id=g display=block><mtext id=h>x</mtext></math>\
         <div id=d></div><div id=e></div><div id=f></div>"
    );
    let (doc, styles) = styled_by_both(&html);
    for selector in ["#a", "#b", "#c", "#g", "#h", "#d", "#e", "#f"] {
        let node = find(&doc, selector);
        let cv = doc.computed_style(node).expect("stylo");
        let display = *cv.get_box().get_display();
        let is_math = matches!(display.inside(), DisplayInside::Math);
        let el = doc.element(node).expect("element");
        let expected = el.ns() == wave_dom::element::NamespaceId::MathMl
            && !matches!(&**doc.tag_name(el), "mi" | "mn" | "mo" | "ms" | "mtext")
            && (display == style::values::computed::Display::Inline || is_math);
        assert_eq!(
            is_math_container(&doc, &styles, &styles.pool, node),
            expected,
            "{selector}"
        );
        let sand = sand_display(&styles, node);
        if is_math {
            let block = display.outside() == DisplayOutside::Block;
            let expected = if block {
                SandDisplay::BlockMath
            } else {
                SandDisplay::Math
            };
            assert_eq!(sand, expected, "{selector}");
        } else {
            assert!(
                !matches!(sand, SandDisplay::Math | SandDisplay::BlockMath),
                "{selector}"
            );
        }
    }
    assert_eq!(sand_display(&styles, find(&doc, "#d")), SandDisplay::Inline);
    assert_eq!(sand_display(&styles, find(&doc, "#e")), SandDisplay::Block);
}

#[test]
fn pseudo_reads_match_stylo() {
    let css = "#a::before{content:counter(a);counter-reset:a 2;quotes:'<' '>'}";
    let html = format!("<style>{css}</style><div id=a>a</div>");
    let (doc, mut styles) = styled_by_both(&html);
    let node = find(&doc, "#a");
    let dom = SandDom::new(&doc);
    let limits = StyleLimits::default();
    let index = build_rule_index(wave_dom::ua_css::HTML_UA_CSS, &[css], &dom, &limits);
    let env = resolve_env(&DefaultMediaEnv::default(), &DefaultFontMetrics);
    {
        let mut resolver = PseudoResolver {
            styles: &mut styles,
            dom: &dom,
            index: &index,
            env,
            limits: &limits,
        };
        assert!(resolver.probe(node, PseudoElement::Before).is_some());
    }
    let pool = &styles.pool;
    let stylo = doc
        .probe_pseudo_style(node, style::selector_parser::PseudoElement::Before)
        .expect("stylo pseudo");
    let expected = crate::style_extract::extract_box_style(&stylo);
    let actual = pseudo_style(&styles, pool, node, PseudoElement::Before).expect("sand pseudo");
    assert_eq!(actual.display, expected.display);
    assert_eq!(actual.content_pieces(), expected.content_pieces());
    assert_eq!(
        pseudo_counter_ops(&styles, pool, node, PseudoElement::Before),
        crate::box_builder::counter_ops_from_computed(&stylo)
    );
    assert_eq!(
        pseudo_quotes(&styles, pool, node, PseudoElement::Before),
        stylo_quotes(&stylo)
    );
    assert!(pseudo_style(&styles, pool, node, PseudoElement::Marker).is_none());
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
