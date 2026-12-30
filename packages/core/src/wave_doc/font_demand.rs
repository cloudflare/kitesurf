// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Which declared font faces the rendered text of the document needs.

use std::hash::{Hash, Hasher};

use html5ever::local_name;
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use servo_arc::Arc as ServoArc;
use style::data::ElementDataRef;
use style::properties::style_structs::Font;
use style::properties::ComputedValues;
use sand::selectors::PseudoElement as SandPseudo;
use style::selector_parser::PseudoElement;
use style::values::computed::font::SingleFontFamily;
use style::values::computed::{Content, ContentItem, FontStyle as StyloFontStyle};
use wave_dom::element::ElementData;
use wave_dom::{Document, NodeId, NodeKind, BOX_PSEUDOS};
use wave_layout::marker_chars::MarkerChars;
use wave_layout::style_extract::{extract_box_style, is_display_none, BoxStyle};
use wave_text::fonts::FontStyle;

use super::{font_demand, FontDemand, WaveDoc};

/// The node or one of its ancestors has `display: none`.
const NO_BOX: u8 = 1;
/// The node or one of its ancestors is an element whose text is never shown, such as `<script>`.
const NO_TEXT: u8 = 1 << 1;
const KNOWN: u8 = 1 << 7;

/// ASCII graphic plus space, the characters of most text.
const ASCII_TEXT: [u64; 2] = [0xFFFF_FFFF_0000_0000, 0x7FFF_FFFF_FFFF_FFFF];

/// A set of characters with a byte fast path for ASCII, which is nearly all of a page.
#[derive(Default)]
pub(super) struct CharSet {
    ascii: [u64; 2],
    other: FxHashSet<char>,
}

impl CharSet {
    pub(super) fn insert(&mut self, ch: char) -> bool {
        let code = ch as u32;
        if code < 128 {
            let word = (code >> 6) as usize;
            let bit = 1u64 << (code & 63);
            let is_new = self.ascii[word] & bit == 0;
            self.ascii[word] |= bit;
            is_new
        } else {
            self.other.insert(ch)
        }
    }

    /// Whether the set has all of ASCII graphic plus space, so text of those adds nothing.
    pub(super) fn covers_ascii_text(&self) -> bool {
        (self.ascii[0] & ASCII_TEXT[0]) == ASCII_TEXT[0]
            && (self.ascii[1] & ASCII_TEXT[1]) == ASCII_TEXT[1]
    }

    /// Adds the ASCII characters set in these bitmaps, and returns those that were not in it.
    pub(super) fn add_ascii_bits(&mut self, bits: [u64; 2]) -> [u64; 2] {
        let fresh = [bits[0] & !self.ascii[0], bits[1] & !self.ascii[1]];
        self.ascii[0] |= bits[0];
        self.ascii[1] |= bits[1];
        fresh
    }

    fn contains(&self, ch: char) -> bool {
        let code = ch as u32;
        if code < 128 {
            self.ascii[(code >> 6) as usize] & (1u64 << (code & 63)) != 0
        } else {
            self.other.contains(&ch)
        }
    }

    pub(super) fn extend_str(&mut self, text: &str) {
        let bytes = text.as_bytes();
        let mut at = 0;
        while at < bytes.len() {
            let byte = bytes[at];
            if byte < 128 {
                let word = (byte >> 6) as usize;
                self.ascii[word] |= 1u64 << (byte & 63);
                at += 1;
            } else {
                let Some(ch) = text[at..].chars().next() else {
                    break;
                };
                self.other.insert(ch);
                at += ch.len_utf8();
            }
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.ascii == [0, 0] && self.other.is_empty()
    }

    pub(super) fn is_subset(&self, other: &Self) -> bool {
        (self.ascii[0] & !other.ascii[0]) == 0
            && (self.ascii[1] & !other.ascii[1]) == 0
            && self.other.iter().all(|ch| other.contains(*ch))
    }

    pub(super) fn extend(&mut self, other: Self) {
        self.ascii[0] |= other.ascii[0];
        self.ascii[1] |= other.ascii[1];
        self.other.extend(other.other);
    }

    pub(super) fn to_text(&self) -> String {
        let mut text = String::new();
        for (word, &bits) in self.ascii.iter().enumerate() {
            let mut bits = bits;
            while bits != 0 {
                let bit = bits.trailing_zeros();
                bits &= bits - 1;
                let code = (word * 64 + bit as usize) as u8;
                text.push(char::from(code));
            }
        }
        for &ch in &self.other {
            text.push(ch);
        }
        text
    }
}

/// What hides each node, found once per node however deep the tree is.
#[derive(Default)]
pub(super) struct Hidden {
    by_node: Vec<u8>,
    path: Vec<NodeId>,
}

impl Hidden {
    pub(super) fn of(&mut self, dom: &Document, node: Option<NodeId>) -> u8 {
        let mut current = node;
        let mut inherited = KNOWN;
        while let Some(id) = current {
            let known = self.by_node.get(id.index() as usize).copied().unwrap_or(0);
            if known != 0 {
                inherited = known;
                break;
            }
            self.path.push(id);
            current = dom.links(id).and_then(|links| links.parent);
        }
        while let Some(id) = self.path.pop() {
            inherited |= hidden_by_itself(dom, id);
            let index = id.index() as usize;
            if self.by_node.len() <= index {
                self.by_node.resize(index + 1, 0);
            }
            self.by_node[index] = inherited;
        }
        inherited & !KNOWN
    }
}

fn hidden_by_itself(dom: &Document, id: NodeId) -> u8 {
    let Some(el) = dom.element(id) else {
        return 0;
    };
    let no_box = dom.stylo_data(id).is_some_and(|data| {
        data.borrow()
            .styles
            .get_primary()
            .is_some_and(|style| is_display_none(style))
    });
    let no_text = !shows_text_element(dom, el);
    (if no_box { NO_BOX } else { 0 }) | (if no_text { NO_TEXT } else { 0 })
}

/// The look over the page skips the text in these, even where a page displays them. To count it as
/// asked for would hide it when it shows up elsewhere.
#[inline]
pub(super) fn shows_text_element(dom: &Document, el: &ElementData) -> bool {
    if !el.ns().is_html() {
        return true;
    }
    let name = dom.tag_name(el);
    !(*name == local_name!("script")
        || *name == local_name!("style")
        || *name == local_name!("noscript")
        || *name == local_name!("template")
        || *name == local_name!("title")
        || *name == local_name!("head"))
}

fn font_style_of(value: StyloFontStyle) -> FontStyle {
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

/// The font demand of a computed style, without extracting its whole layout style.
pub(super) fn font_demand_of(cv: &ComputedValues) -> Option<FontDemand> {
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
    let style = font_style_of(font.font_style);
    Some((families, style, weight, load_all))
}

/// Add the characters a pseudo-element shows. Returns whether it shows anything.
pub(super) fn for_pseudo_text(
    pseudo: &PseudoElement,
    style: &ComputedValues,
    mut on_text: impl FnMut(&str),
) -> bool {
    if is_display_none(style) {
        return false;
    }
    let content = style.get_content();
    if matches!(content, Content::None) {
        return false;
    }
    let mut has_text = false;
    if let Content::Items(items) = content {
        let end = items.alt_start.min(items.items.len());
        for item in &items.items[..end] {
            if let ContentItem::String(value) = item {
                has_text |= !value.is_empty();
                on_text(value);
            }
        }
    }
    has_text || pseudo.is_first_letter()
}

type MarkerStyle = (
    ServoArc<ComputedValues>,
    ServoArc<ComputedValues>,
    BoxStyle,
    FontDemand,
);

/// The marker style, its list item's style, and its font demand.
pub(super) fn marker_demand(dom: &Document, id: NodeId) -> Option<MarkerStyle> {
    let item = dom.primary_styles(id)?;
    let (marker, style, demand) = marker_demand_for_item(dom, id, &item)?;
    Some((marker, item, style, demand))
}

/// The marker style, box style and font demand of a list item that already has `item` style.
pub(super) fn marker_demand_for_item(
    dom: &Document,
    id: NodeId,
    item: &ComputedValues,
) -> Option<(ServoArc<ComputedValues>, BoxStyle, FontDemand)> {
    if !item.get_box().display.is_list_item() {
        return None;
    }
    let marker = dom.probe_pseudo_style(id, PseudoElement::Marker)?;
    let style = extract_box_style(&marker);
    let demand = font_demand(&style)?;
    Some((marker, style, demand))
}

/// Adds the font demands of an element's own style, its box pseudos and its list marker.
#[allow(clippy::too_many_arguments)]
fn add_element_demands(
    dom: &Document,
    id: NodeId,
    data: Option<&ElementDataRef<'_>>,
    primary: Option<&ComputedValues>,
    demands: &mut Demands,
    active_text: &mut CharSet,
    marker_demands: &mut Vec<(FontDemand, CharSet)>,
    marker_chars: &mut MarkerChars<'_>,
    marker_scratch: &mut FxHashSet<char>,
) {
    if let Some(cv) = primary {
        demands.add_cv(cv);
    }
    if let Some(data) = data {
        for pseudo in BOX_PSEUDOS {
            let Some(pseudo_style) = data.styles.pseudos.get(&pseudo) else {
                continue;
            };
            if for_pseudo_text(&pseudo, pseudo_style, |value| {
                active_text.extend_str(value);
            }) {
                demands.add_cv(pseudo_style);
            }
        }
    }
    if let Some(cv) = primary {
        add_marker_demand(dom, id, cv, marker_demands, marker_chars, marker_scratch);
    }
}

/// Adds the marker demand of a list item and the characters its marker can show.
fn add_marker_demand(
    dom: &Document,
    id: NodeId,
    cv: &ComputedValues,
    marker_demands: &mut Vec<(FontDemand, CharSet)>,
    marker_chars: &mut MarkerChars<'_>,
    marker_scratch: &mut FxHashSet<char>,
) {
    if !cv.get_box().display.is_list_item() {
        return;
    }
    let Some((_marker, style, demand)) = marker_demand_for_item(dom, id, cv) else {
        return;
    };
    let index = match marker_demands
        .iter()
        .position(|(other, _)| *other == demand)
    {
        Some(index) => index,
        None => {
            marker_demands.push((demand, CharSet::default()));
            marker_demands.len() - 1
        }
    };
    let Some(item) = dom.style_id(id) else {
        return;
    };
    let marker_style = {
        let styles = dom.styles();
        styles.pseudo_style_for(id.index() as usize, SandPseudo::Marker)
    };
    marker_scratch.clear();
    marker_chars.add_sand(id, item, marker_style, &style, marker_scratch);
    let chars = &mut marker_demands[index].1;
    for &ch in marker_scratch.iter() {
        chars.insert(ch);
    }
}

/// The demands of the page in the order it first makes them, and how often it makes each.
#[derive(Default)]
pub(super) struct Demands {
    /// By font style struct, which elements that inherit their font share. The pointers stay
    /// valid because styles do not change while demands are collected.
    by_font: FxHashMap<*const Font, Option<usize>>,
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

    pub(super) fn add_cv(&mut self, cv: &ComputedValues) {
        let font: *const Font = cv.get_font();
        match self.by_font.get(&font) {
            Some(Some(index)) => self.found[*index].1 += 1,
            Some(None) => {}
            None => {
                let index = self.add(font_demand_of(cv));
                self.by_font.insert(font, index);
            }
        }
    }

    pub(super) fn into_found(self) -> Vec<(FontDemand, u32)> {
        self.found
    }
}

impl WaveDoc {
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub fn flush_needed_font_faces(&mut self) {
        if self.pending_font_faces.is_empty() {
            return;
        }
        // Only which characters occur matters, not how often or where.
        let mut active_text = CharSet::default();
        let mut demands = Demands::default();
        let mut marker_demands: Vec<(FontDemand, CharSet)> = Vec::new();
        {
            let dom = &self.dom;
            let mut marker_chars = MarkerChars::new(dom);
            let mut marker_scratch = FxHashSet::default();
            let mut stack = vec![(dom.root(), 0u8)];
            while let Some((id, inherited)) = stack.pop() {
                let Some(links) = dom.links(id) else {
                    continue;
                };
                let mut child_inherited = inherited;
                let mut shadow = None;
                if links.kind == NodeKind::Text {
                    if inherited == 0 {
                        if let Some(text) = dom.text(id) {
                            active_text.extend_str(text);
                        }
                    }
                } else if links.kind == NodeKind::Element {
                    if let Some(element) = dom.element(id) {
                        shadow = element.shadow_root();
                        let data = dom.stylo_data(id).map(|data| data.borrow());
                        let primary = data.as_ref().and_then(|data| data.styles.get_primary());
                        let no_box = primary.is_some_and(|style| is_display_none(style));
                        let no_text = !shows_text_element(dom, element);
                        let flags = inherited
                            | (if no_box { NO_BOX } else { 0 })
                            | (if no_text { NO_TEXT } else { 0 });
                        child_inherited = flags;
                        if !no_text && flags & NO_BOX == 0 {
                            add_element_demands(
                                dom,
                                id,
                                data.as_ref(),
                                primary.map(|style| &**style),
                                &mut demands,
                                &mut active_text,
                                &mut marker_demands,
                                &mut marker_chars,
                                &mut marker_scratch,
                            );
                        }
                    }
                }
                if let Some(shadow) = shadow {
                    stack.push((shadow, 0));
                }
                if let Some(next) = links.next_sibling {
                    stack.push((next, inherited));
                }
                if let Some(first) = links.first_child() {
                    stack.push((first, child_inherited));
                }
            }
        }
        let active_text = active_text.to_text();
        for ((families, style, weight, load_all), count) in demands.found {
            // Asking again can reach the next family once a face of the first one is on its way,
            // so ask until nothing changes, but at most as often as the page does.
            for _ in 0..count {
                let pending = self.pending_font_faces.len();
                self.demand_families_in_order(&families, style, weight, &active_text, load_all);
                if self.pending_font_faces.len() == pending {
                    break;
                }
            }
        }
        for ((families, style, weight, load_all), chars) in marker_demands {
            if chars.is_empty() {
                continue;
            }
            let text = chars.to_text();
            self.demand_families_in_order(&families, style, weight, &text, load_all);
        }
    }
}
