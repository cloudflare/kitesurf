use super::*;
use style::properties::ComputedValues;
use style::selector_parser::PseudoElement as StyloPseudo;
use style::values::computed::font::SingleFontFamily;
use style::values::computed::{
    Content as StyloContent, ContentItem as StyloContentItem, FontStyle as StyloFontStyle,
};
use wave_dom::sand_dom::styled_by_both;
use crate::style_extract::{extract_box_style, is_display_none as stylo_display_none};

fn stylo_font_style(value: StyloFontStyle) -> FontStyle {
    if value == StyloFontStyle::ITALIC {
        return FontStyle::Italic;
    }
    let degrees = value.oblique_degrees();
    if degrees == 0.0 {
        FontStyle::Normal
    } else {
        FontStyle::Oblique(degrees)
    }
}

fn stylo_demand(cv: &ComputedValues) -> Option<FontDemand> {
    let font = cv.get_font();
    let mut families = Vec::new();
    let mut load_all = false;
    for single in font.font_family.families.iter() {
        match single {
            SingleFontFamily::FamilyName(name) => {
                families.push(String::from(&*name.name));
            }
            SingleFontFamily::Generic(_) => load_all = true,
        }
    }
    if families.is_empty() {
        return None;
    }
    let weight = font.font_weight.value().round().clamp(1.0, 1000.0) as u16;
    let style = stylo_font_style(font.font_style);
    Some((families, style, weight, load_all))
}

fn stylo_pseudo_text(pseudo: &StyloPseudo, style: &ComputedValues) -> (bool, String) {
    let mut text = String::new();
    if stylo_display_none(style) {
        return (false, text);
    }
    let content = style.get_content();
    if matches!(content, StyloContent::None) {
        return (false, text);
    }
    let mut has_text = false;
    if let StyloContent::Items(items) = content {
        let end = items.alt_start.min(items.items.len());
        for item in &items.items[..end] {
            if let StyloContentItem::String(value) = item {
                has_text |= !value.is_empty();
                text.push_str(value);
            }
        }
    }
    (has_text || pseudo.is_first_letter(), text)
}

#[test]
fn sand_font_demand_matches_stylo() {
    let html = r#"<!doctype html><style>
          #a { font-family: Arial; }
          #b { font-family: "Times New Roman", serif; font-weight: 700; font-style: italic; }
          #c { font-family: serif; }
          #d { font-family:Arial,Helvetica,monospace; font-style:oblique 10deg; font-weight:950; }
          #e { font-family: "serif"; } #g { font-family: Arial; font-weight: 0; }
        </style>
        <div id=a></div><div id=b></div><div id=c></div>
        <div id=d></div><div id=e></div><div id=f></div><div id=g></div>"#;
    let (doc, styles) = styled_by_both(html);
    for id in ["a", "b", "c", "d", "e", "f", "g"] {
        let selector = format!("#{id}");
        let node = doc.query_selector(doc.root(), &selector).unwrap().unwrap();
        let cv = doc.computed_style(node).unwrap();
        let expected = stylo_demand(&cv);
        let actual = font_demand_of(&styles.pool, styles.style_for(node.index() as usize));
        assert_eq!(actual, expected, "{selector}");
    }
}

#[test]
fn sand_pseudo_text_matches_stylo() {
    let html = r#"<!doctype html><style>
          #a::before { content: "hi"; }
          #b::before { content: none; }
          #c::before { content: ""; } #d::before { content: counter(x); }
          #e::after { content: "a" "b"; }
          #f::before { content: normal; }
          #g::before { content: "hi"; display: none; }
        </style>
        <div id=a></div><div id=b></div><div id=c></div>
        <div id=d></div><div id=e></div><div id=f></div><div id=g></div>"#;
    let (doc, styles) = styled_by_both(html);
    let cases = [
        ("a", PseudoElement::Before, StyloPseudo::Before),
        ("b", PseudoElement::Before, StyloPseudo::Before),
        ("c", PseudoElement::Before, StyloPseudo::Before),
        ("d", PseudoElement::Before, StyloPseudo::Before),
        ("e", PseudoElement::After, StyloPseudo::After),
        ("f", PseudoElement::Before, StyloPseudo::Before),
        ("g", PseudoElement::Before, StyloPseudo::Before),
    ];
    for (id, sand_pseudo, stylo_pseudo) in cases {
        let selector = format!("#{id}");
        let node = doc.query_selector(doc.root(), &selector).unwrap().unwrap();
        let expected = doc
            .probe_pseudo_style(node, stylo_pseudo)
            .map(|cv| stylo_pseudo_text(&stylo_pseudo, &cv));
        // Sand keeps the style of a pseudo-element that is not displayed, and Stylo does not.
        let actual = styles
            .pseudo_style_for(node.index() as usize, sand_pseudo)
            .filter(|&style| styles.pool.get(style).display != DisplayMode::None)
            .map(|style| {
                let mut text = String::new();
                let has_text =
                    for_pseudo_text(&sand_pseudo, &styles.pool, style, |v| text.push_str(v));
                (has_text, text)
            });
        assert_eq!(actual, expected, "{selector}");
    }
}

#[test]
fn sand_marker_demand_matches_stylo() {
    let html = r#"<!doctype html><style>
          li { font-family: Arial; }
          #plain::marker { content: counter(list-item) ". "; }
          #m::marker { font-family: "Times New Roman", serif; font-weight: 700; }
        </style>
        <ul><li id=plain>x</li><li id=m>y</li>
        <li id=n style="display: block">z</li></ul>"#;
    let (doc, styles) = styled_by_both(html);
    for id in ["plain", "m", "n"] {
        let selector = format!("#{id}");
        let node = doc.query_selector(doc.root(), &selector).unwrap().unwrap();
        let expected = doc
            .probe_pseudo_style(node, StyloPseudo::Marker)
            .and_then(|marker| {
                let style = extract_box_style(&marker);
                let demand = stylo_demand(&marker)?;
                Some((style, demand))
            });
        let actual = marker_demand(&styles, node).map(|(_, _, style, demand)| (style, demand));
        assert_eq!(actual, expected, "{selector}");
    }
}
