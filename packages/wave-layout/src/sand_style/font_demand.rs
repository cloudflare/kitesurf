// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Font demands read from a style that Sand computed.

use std::hash::{Hash, Hasher};

use rustc_hash::{FxHashMap, FxHasher};
use sand::cascade::apply::parse::{family_name, generic_family};
use sand::cascade::DocumentStyles;
use sand::computed::{Content, ContentItem, DisplayMode, StyleId, StylePool};
use sand::selectors::PseudoElement;
use wave_dom::NodeId;
use super::box_style;
use super::text_font::map_font_style;
use crate::style_extract::BoxStyle;
use wave_text::fonts::FontStyle;

/// Named families in order, style, weight, and whether to load all of the families.
pub(crate) type FontDemand = (Vec<String>, FontStyle, u16, bool);

/// The marker style, its list item's style, the marker box style and its demand.
pub(crate) type MarkerStyle = (StyleId, StyleId, BoxStyle, FontDemand);

/// Whether `style` generates no box.
pub(crate) fn is_display_none(pool: &StylePool, style: StyleId) -> bool {
    pool.get(style).display == DisplayMode::None
}

/// Whether `style` generates a list item, matching Stylo's `Display::is_list_item`.
pub(crate) fn is_list_item(pool: &StylePool, style: StyleId) -> bool {
    matches!(
        pool.get(style).display,
        DisplayMode::ListItem
            | DisplayMode::FlowRootListItem
            | DisplayMode::InlineListItem
            | DisplayMode::InlineFlowRootListItem
    )
}

/// The font demand of a Sand computed style, without extracting its whole layout style.
pub(crate) fn font_demand_of(pool: &StylePool, style: StyleId) -> Option<FontDemand> {
    let box_ = pool.get(style);
    let mut families = Vec::new();
    let mut load_all = false;
    for entry in pool.font_families(box_.font_family) {
        if generic_family(entry).is_some() {
            load_all = true;
        } else {
            families.push(family_name(entry).into_owned());
        }
    }
    if families.is_empty() {
        return None;
    }
    let weight = box_.font_weight.round().clamp(1.0, 1000.0) as u16;
    let font_style = map_font_style(box_.font_style);
    Some((families, font_style, weight, load_all))
}

/// Add the characters a pseudo-element shows. Returns whether it shows anything.
pub(crate) fn for_pseudo_text(
    pseudo: &PseudoElement,
    pool: &StylePool,
    style: StyleId,
    mut on_text: impl FnMut(&str),
) -> bool {
    if is_display_none(pool, style) {
        return false;
    }
    let box_ = pool.get(style);
    let content = pool.content(pool.rare_layout(box_.rare_layout).content);
    if matches!(content, Content::None) {
        return false;
    }
    let mut has_text = false;
    if let Content::Items { items, .. } = content {
        for item in items {
            if let ContentItem::Text(value) = item {
                has_text |= !value.is_empty();
                on_text(value);
            }
        }
    }
    has_text || *pseudo == PseudoElement::FirstLetter
}

/// The marker style, its list item's style, and its font demand.
pub(crate) fn marker_demand(styles: &DocumentStyles, id: NodeId) -> Option<MarkerStyle> {
    let item = styles.style_for(id.index() as usize);
    let (marker, style, demand) = marker_demand_for_item(styles, id, item)?;
    Some((marker, item, style, demand))
}

/// The marker style, box style and font demand of a list item with `item` style.
pub(crate) fn marker_demand_for_item(
    styles: &DocumentStyles,
    id: NodeId,
    item: StyleId,
) -> Option<(StyleId, BoxStyle, FontDemand)> {
    let pool = &styles.pool;
    if !is_list_item(pool, item) {
        return None;
    }
    let marker = styles.pseudo_style_for(id.index() as usize, PseudoElement::Marker)?;
    let style = box_style(pool, marker);
    let demand = font_demand_of(pool, marker)?;
    Some((marker, style, demand))
}

/// The demands of the page in the order it first makes them, and how often it makes each.
#[derive(Default)]
pub(crate) struct Demands {
    by_style: FxHashMap<StyleId, Option<usize>>,
    by_key: FxHashMap<u64, Vec<usize>>,
    found: Vec<(FontDemand, u32)>,
}

fn style_key(style: FontStyle) -> (u8, u32) {
    match style {
        FontStyle::Normal => (0, 0),
        FontStyle::Italic => (1, 0),
        FontStyle::Oblique(angle) => (2, angle.to_bits()),
    }
}

fn demand_hash(demand: &FontDemand) -> u64 {
    let (families, style, weight, load_all) = demand;
    let mut hasher = FxHasher::default();
    families.hash(&mut hasher);
    style_key(*style).hash(&mut hasher);
    weight.hash(&mut hasher);
    load_all.hash(&mut hasher);
    hasher.finish()
}

impl Demands {
    fn add(&mut self, demand: Option<FontDemand>) -> Option<usize> {
        let demand = demand?;
        let hash = demand_hash(&demand);
        if let Some(indices) = self.by_key.get(&hash) {
            for &index in indices {
                if self.found[index].0 == demand {
                    self.found[index].1 += 1;
                    return Some(index);
                }
            }
        }
        let index = self.found.len();
        self.found.push((demand, 1));
        self.by_key.entry(hash).or_default().push(index);
        Some(index)
    }

    pub(crate) fn add_cv(&mut self, pool: &StylePool, style: StyleId) {
        match self.by_style.get(&style) {
            Some(Some(index)) => self.found[*index].1 += 1,
            Some(None) => {}
            None => {
                let index = self.add(font_demand_of(pool, style));
                self.by_style.insert(style, index);
            }
        }
    }

    pub(crate) fn into_found(self) -> Vec<(FontDemand, u32)> {
        self.found
    }
}

#[cfg(test)]
mod tests {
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
}
