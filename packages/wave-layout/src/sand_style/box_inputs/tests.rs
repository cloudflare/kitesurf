use super::*;
use crate::counters::CounterOp;
use sand::cascade::{build_rule_index, resolve_env};
use sand::dom::{DefaultFontMetrics, DefaultMediaEnv};
use wave_dom::sand_dom::{styled_by_both, SandDom};
use wave_dom::{Document, NodeId as WaveNodeId};

fn find(doc: &Document, selector: &str) -> WaveNodeId {
    doc.query_selector(doc.root(), selector)
        .expect("selector")
        .expect("node")
}

fn test_env() -> ResolveEnv<'static> {
    resolve_env(&DefaultMediaEnv::default(), &DefaultFontMetrics)
}
#[test]
fn display_flow_counters_match_stylo() {
    let declarations = [
        "",
        "display:inline-block;float:left",
        "display:list-item",
        "content-visibility:auto",
        "counter-reset:a 3;counter-increment:b;counter-set:c 2",
        "counter-reset:a 1 b 2",
        "counter-reset:none",
        "counter-increment:none",
    ];
    for decl in declarations {
        let html = format!("<div id='x' style='{decl}'></div>");
        let (doc, styles) = styled_by_both(&html);
        let node = find(&doc, "#x");
        let cv = doc.computed_style(node).expect("stylo");
        let id = styles.style_for(node.index() as usize);
        let pool = &styles.pool;
        let el = doc.element(node).expect("element");
        let expected = crate::style_extract::extract_box_style(&cv);
        assert_eq!(display(pool, id), expected.display, "{decl}");
        let (is_none, is_item) = element_display(pool, id);
        let box_ = cv.get_box();
        assert_eq!(
            is_none,
            matches!(box_.display, style::values::computed::Display::None),
            "{decl}"
        );
        assert_eq!(is_item, box_.display.is_list_item(), "{decl}");
        let in_flow_stylo = box_.position == style::values::computed::PositionProperty::Static
            && box_.float == style::values::computed::Float::None
            && *cv.get_content_visibility() != style::values::computed::ContentVisibility::Auto;
        assert_eq!(in_flow(pool, id), in_flow_stylo, "{decl}");
        assert_eq!(
            content_visibility_auto(pool, id),
            *cv.get_content_visibility() == style::values::computed::ContentVisibility::Auto,
            "{decl}"
        );
        let counters = cv.get_counters();
        let has = !counters.counter_reset.is_empty()
            || !counters.counter_increment.is_empty()
            || !counters.counter_set.is_empty();
        assert_eq!(has_counters(pool, id), has, "{decl}");
        assert_eq!(counter_ops(pool, id), stylo_counter_ops(&cv), "{decl}");
    }
}

fn stylo_counter_ops(cv: &style::properties::ComputedValues) -> Vec<CounterOp> {
    let counters = cv.get_counters();
    let mut ops = Vec::new();
    for pair in counters.counter_reset.iter() {
        ops.push(CounterOp::Reset {
            name: pair.name.0.to_string(),
            value: pair.value,
            reversed: pair.is_reversed,
        });
    }
    for pair in counters.counter_increment.iter() {
        ops.push(CounterOp::Increment {
            name: pair.name.0.to_string(),
            delta: pair.value,
        });
    }
    for pair in counters.counter_set.iter() {
        ops.push(CounterOp::Set {
            name: pair.name.0.to_string(),
            value: pair.value,
        });
    }
    ops
}

#[test]
fn appearance_and_ui_match_stylo() {
    let declarations = [
        "",
        "quotes:'\u{ab}' '\u{bb}' '\u{2039}' '\u{203a}'",
        "quotes:none",
        "appearance:auto",
        "appearance:base-select",
        "field-sizing:content",
        "unicode-bidi:isolate",
        "unicode-bidi:bidi-override",
    ];
    for decl in declarations {
        let html = format!("<div id='x' style='{decl}'></div>");
        let (doc, styles) = styled_by_both(&html);
        let node = find(&doc, "#x");
        let cv = doc.computed_style(node).expect("stylo");
        let id = styles.style_for(node.index() as usize);
        let pool = &styles.pool;
        let expected_quotes: Vec<(String, String)> = match cv.get_quotes() {
            style::values::computed::Quotes::QuoteList(list) => list
                .0
                .iter()
                .map(|pair| {
                    let open: &str = &pair.opening;
                    let close: &str = &pair.closing;
                    (open.to_owned(), close.to_owned())
                })
                .collect(),
            _ => Vec::new(),
        };
        assert_eq!(quotes(pool, id), expected_quotes, "{decl}");
        let appearance = cv.get_box().appearance;
        let native = appearance != style::values::computed::Appearance::None;
        assert_eq!(has_native_appearance(pool, id), native, "{decl}");
        let base = matches!(
            appearance,
            style::values::computed::Appearance::Base
                | style::values::computed::Appearance::BaseSelect
        );
        assert_eq!(is_base_select_appearance(pool, id), base, "{decl}");
        assert_eq!(
            field_sizing_content(pool, id),
            cv.get_ui().field_sizing == style::values::computed::FieldSizing::Content,
            "{decl}"
        );
        let bidi = match *cv.get_unicode_bidi() {
            style::values::computed::UnicodeBidi::Embed => "embed",
            style::values::computed::UnicodeBidi::Isolate => "isolate",
            style::values::computed::UnicodeBidi::BidiOverride => "bidi-override",
            style::values::computed::UnicodeBidi::IsolateOverride => "isolate-override",
            style::values::computed::UnicodeBidi::Plaintext => "plaintext",
            _ => "normal",
        };
        assert_eq!(unicode_bidi(pool, id), bidi, "{decl}");
    }
}

fn stylo_edge(
    width: &style::values::computed::BorderSideWidth,
    style: style::values::computed::BorderStyle,
) -> (f32, u8, bool) {
    use style::values::computed::BorderStyle as S;
    if style == S::Hidden {
        return (0.0, 9, true);
    }
    let rank = match style {
        S::Double => 8,
        S::Solid => 7,
        S::Dashed => 6,
        S::Dotted => 5,
        S::Ridge => 4,
        S::Outset => 3,
        S::Groove => 2,
        S::Inset => 1,
        _ => 0,
    };
    let width = if rank == 0 {
        0.0
    } else {
        width.0.to_f32_px().max(0.0)
    };
    (width, rank, false)
}

#[test]
fn table_edges_and_visibility_match_stylo() {
    let declarations = [
        "",
        "border:2px solid red",
        "border-style:hidden;border-width:5px",
        "border:1px double;border-top-style:dotted;visibility:collapse",
    ];
    for decl in declarations {
        let html = format!("<div id='x' style='{decl}'></div>");
        let (doc, styles) = styled_by_both(&html);
        let node = find(&doc, "#x");
        let cv = doc.computed_style(node).expect("stylo");
        let id = styles.style_for(node.index() as usize);
        let pool = &styles.pool;
        let b = cv.get_border();
        let sides = [
            (&b.border_top_width, b.border_top_style),
            (&b.border_right_width, b.border_right_style),
            (&b.border_bottom_width, b.border_bottom_style),
            (&b.border_left_width, b.border_left_style),
        ];
        for (edge, (width, style)) in table_edges(pool, id).iter().zip(sides) {
            let expected = stylo_edge(width, style);
            let got = (edge.width, edge.style_rank, edge.hidden);
            assert_eq!(got, expected, "{decl}");
        }
        assert_eq!(
            visibility_collapse(pool, id),
            cv.get_inherited_box().visibility == style::values::computed::Visibility::Collapse,
            "{decl}"
        );
    }
}

#[test]
fn marker_inputs_match_stylo() {
    let declarations = [
        "",
        "list-style-type:custom-name",
        "list-style-image:linear-gradient(red,blue)",
    ];
    for decl in declarations {
        let html = format!("<ul><li id='x' style='{decl}'></li></ul>");
        let (doc, styles) = styled_by_both(&html);
        let node = find(&doc, "#x");
        let cv = doc.computed_style(node).expect("stylo");
        let id = styles.style_for(node.index() as usize);
        let pool = &styles.pool;
        let expected = if decl.contains("linear-gradient") {
            Some(NaturalSize::default())
        } else {
            None
        };
        assert_eq!(marker_image_size(&doc, pool, id), expected, "{decl}");
        let (kind, name) = list_style_type(pool, id);
        let expected = crate::style_extract::extract_box_style(&cv);
        assert_eq!(kind, expected.list_style_type(), "{decl}");
        let expected_name = match &cv.get_list().list_style_type.0 {
            style::counter_style::CounterStyle::Name(name) => Some(name.0.to_string()),
            _ => None,
        };
        assert_eq!(name, expected_name, "{decl}");
    }
}

#[test]
fn pseudos_match_stylo() {
    let css = "#a::before{content:'x'} #b::after{content:'y'} \
            #c::first-line{color:red} #d::first-letter{color:blue}";
    let html = format!(
        "<style>{css}</style><div id='a'>a</div><div id='b'>b</div>\
             <div id='c'>c</div><div id='d'>d</div>"
    );
    let (doc, mut styles) = styled_by_both(&html);
    let dom = SandDom::new(&doc);
    let limits = StyleLimits::default();
    let index = build_rule_index(wave_dom::ua_css::HTML_UA_CSS, &[css], &dom, &limits);
    let env = test_env();
    for (selector, pseudo) in [
        ("#a", PseudoElement::Before),
        ("#b", PseudoElement::After),
        ("#c", PseudoElement::FirstLine),
        ("#d", PseudoElement::FirstLetter),
    ] {
        let node = find(&doc, selector);
        let stylo = match pseudo {
            PseudoElement::Before => style::selector_parser::PseudoElement::Before,
            PseudoElement::After => style::selector_parser::PseudoElement::After,
            PseudoElement::FirstLine => style::selector_parser::PseudoElement::FirstLine,
            PseudoElement::FirstLetter => style::selector_parser::PseudoElement::FirstLetter,
            _ => unreachable!(),
        };
        let stylo_has = match pseudo {
            PseudoElement::FirstLine => doc.first_line_style(node).is_some(),
            _ => doc.probe_pseudo_style(node, stylo).is_some(),
        };
        let mut resolver = PseudoResolver {
            styles: &mut styles,
            dom: &dom,
            index: &index,
            env,
            limits: &limits,
        };
        let sand_has = match pseudo {
            PseudoElement::Before | PseudoElement::After => {
                pseudo_style(resolver.styles, node, pseudo).is_some()
            }
            PseudoElement::FirstLine => resolver.first_line(node).is_some(),
            PseudoElement::FirstLetter => resolver.first_letter(node).is_some(),
            _ => false,
        };
        assert_eq!(sand_has, stylo_has, "{selector}");
        let generated = matches!(pseudo, PseudoElement::Before | PseudoElement::After);
        assert_eq!(
            has_generated_pseudo(&styles, node),
            generated && sand_has,
            "{selector}"
        );
    }
}

#[test]
fn pseudo_source_style_matches_stylo() {
    let css = "#a::before{content:'x'} #c::first-letter{color:blue}";
    let html = format!("<style>{css}</style><div id='a'>a</div><div id='c'>c</div>");
    let (doc, mut styles) = styled_by_both(&html);
    let (dom, limits) = (SandDom::new(&doc), StyleLimits::default());
    let index = build_rule_index(wave_dom::ua_css::HTML_UA_CSS, &[css], &dom, &limits);
    let (a, c) = (find(&doc, "#a"), find(&doc, "#c"));
    let before = style::selector_parser::PseudoElement::Before;
    let letter = style::selector_parser::PseudoElement::FirstLetter;
    let cases = [
        (a, PseudoElement::Before, None, before, None),
        (c, PseudoElement::FirstLetter, Some(a), letter, Some(a)),
    ];
    let mut resolver = PseudoResolver {
        styles: &mut styles,
        dom: &dom,
        index: &index,
        env: test_env(),
        limits: &limits,
    };
    for (origin, pseudo, parent, sp, sparent) in cases {
        let stylo = crate::box_tree::PseudoSource {
            origin,
            pseudo: sp,
            parent: sparent.map(|node| (node, None)),
        };
        let sand = SandPseudoSource {
            origin,
            pseudo,
            parent: parent.map(|node| (node, None)),
        };
        let actual = resolver.source_style(&sand).is_some();
        assert_eq!(actual, stylo.style(&doc).is_some(), "{pseudo:?}");
    }
}
