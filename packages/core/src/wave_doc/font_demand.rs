// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Which declared font faces the rendered text of the document needs.

use rustc_hash::{FxHashMap, FxHashSet};
use servo_arc::Arc as ServoArc;
use style::properties::style_structs::Font;
use style::properties::ComputedValues;
use style::selector_parser::PseudoElement;
use wave_dom::{Document, NodeId, NodeKind, BOX_PSEUDOS};
use wave_layout::marker_chars::MarkerChars;
use wave_layout::style_extract::{extract_box_style, is_display_none, BoxStyle, DisplayMode};
use wave_text::fonts::FontStyle;

use super::{font_demand, pseudo_content_text, FontDemand, WaveDoc};

/// The node or one of its ancestors has `display: none`.
const NO_BOX: u8 = 1;
/// The node or one of its ancestors is an element whose text is never shown, such as `<script>`.
const NO_TEXT: u8 = 1 << 1;
const KNOWN: u8 = 1 << 7;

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
    let no_box = dom.with_computed_style(id, is_display_none) == Some(true);
    let no_text = !shows_text(dom, id);
    (if no_box { NO_BOX } else { 0 }) | (if no_text { NO_TEXT } else { 0 })
}

/// The look over the page skips the text in these, even where a page displays them. To count it as
/// asked for would hide it when it shows up elsewhere.
pub(super) fn shows_text(dom: &Document, id: NodeId) -> bool {
    let Some(el) = dom.element(id) else {
        return true;
    };
    !(el.ns.is_html()
        && matches!(
            &*el.local_name,
            "script" | "style" | "noscript" | "template" | "title" | "head"
        ))
}

/// The box style and text of a pseudo-element that shows anything.
pub(super) fn pseudo_style_text(
    pseudo: &PseudoElement,
    style: &ComputedValues,
) -> Option<(BoxStyle, String)> {
    let style = extract_box_style(style);
    if style.display == DisplayMode::None || style.content_none() {
        return None;
    }
    let text = pseudo_content_text(&style);
    if text.is_empty() && !pseudo.is_first_letter() {
        return None;
    }
    Some((style, text))
}

type MarkerStyle = (
    ServoArc<ComputedValues>,
    ServoArc<ComputedValues>,
    BoxStyle,
    FontDemand,
);

/// The marker style, its list item's style, and its font demand.
pub(super) fn marker_demand(dom: &Document, id: NodeId) -> Option<MarkerStyle> {
    let marker = dom.probe_pseudo_style(id, PseudoElement::Marker)?;
    let item = dom.primary_styles(id)?;
    let style = extract_box_style(&marker);
    let demand = font_demand(&style)?;
    Some((marker, item, style, demand))
}

/// The demands of the page in the order it first makes them, and how often it makes each.
#[derive(Default)]
struct Demands {
    /// By font style struct, which elements that inherit their font share. The pointers stay
    /// valid because styles do not change while demands are collected.
    by_font: FxHashMap<*const Font, Option<usize>>,
    index: FxHashMap<FontKey, usize>,
    found: Vec<(FontDemand, u32)>,
}

type FontKey = (Vec<String>, (u8, u32), u16, bool);

fn style_key(style: FontStyle) -> (u8, u32) {
    match style {
        FontStyle::Normal => (0, 0),
        FontStyle::Italic => (1, 0),
        FontStyle::Oblique(angle) => (2, angle.to_bits()),
    }
}

impl Demands {
    fn add(&mut self, demand: Option<FontDemand>) -> Option<usize> {
        let demand = demand?;
        let (families, style, weight, load_all) = &demand;
        let key = (families.clone(), style_key(*style), *weight, *load_all);
        let found = &mut self.found;
        let index = *self.index.entry(key).or_insert_with(|| {
            found.push((demand, 0));
            found.len() - 1
        });
        self.found[index].1 += 1;
        Some(index)
    }

    fn add_element(&mut self, dom: &Document, id: NodeId) {
        dom.with_computed_style(id, |cv| {
            let font: *const Font = cv.get_font();
            match self.by_font.get(&font) {
                Some(Some(index)) => self.found[*index].1 += 1,
                Some(None) => {}
                None => {
                    let index = self.add(font_demand(&extract_box_style(cv)));
                    self.by_font.insert(font, index);
                }
            }
        });
    }
}

impl WaveDoc {
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub fn flush_needed_font_faces(&mut self) {
        if self.pending_font_faces.is_empty() {
            return;
        }
        // Only which characters occur matters, not how often or where.
        let mut active_text = FxHashSet::default();
        let mut demands = Demands::default();
        let mut marker_chars = MarkerChars::new(&self.dom);
        let mut marker_demands = Vec::new();
        let mut hidden = Hidden::default();
        for (id, links) in self.dom.iter_nodes() {
            if !self.dom.is_in_document(id) {
                continue;
            }
            match links.kind {
                NodeKind::Text if hidden.of(&self.dom, links.parent) == 0 => {
                    active_text.extend(self.dom.text(id).unwrap_or_default().chars());
                }
                NodeKind::Element
                    if shows_text(&self.dom, id)
                        && hidden.of(&self.dom, Some(id)) & NO_BOX == 0 =>
                {
                    demands.add_element(&self.dom, id);
                    self.collect_pseudo_font_demands(id, &mut active_text, &mut demands);
                    self.collect_marker_font_demand(id, &mut marker_chars, &mut marker_demands);
                }
                _ => {}
            }
        }
        let active_text: String = active_text.into_iter().collect();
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
            let text: String = chars.into_iter().collect();
            self.demand_families_in_order(&families, style, weight, &text, load_all);
        }
    }

    fn collect_pseudo_font_demands(
        &self,
        id: NodeId,
        active_text: &mut FxHashSet<char>,
        out: &mut Demands,
    ) {
        let Some(el) = self.dom.element(id) else {
            return;
        };
        let data = el.stylo_data.borrow();
        for pseudo in BOX_PSEUDOS {
            let Some(cv) = data.styles.pseudos.get(&pseudo) else {
                continue;
            };
            let Some((style, text)) = pseudo_style_text(&pseudo, cv) else {
                continue;
            };
            active_text.extend(text.chars());
            out.add(font_demand(&style));
        }
    }

    /// A marker asks with its own characters, because the page's text would pick other subsets.
    /// Markers in one font share an entry, so a long list asks once instead of once per item.
    fn collect_marker_font_demand(
        &self,
        id: NodeId,
        marker_chars: &mut MarkerChars<'_>,
        out: &mut Vec<(FontDemand, FxHashSet<char>)>,
    ) {
        let Some((marker, item, style, demand)) = marker_demand(&self.dom, id) else {
            return;
        };
        let known = out.iter().position(|(other, _)| *other == demand);
        let index = known.unwrap_or_else(|| {
            out.push((demand, FxHashSet::default()));
            out.len() - 1
        });
        marker_chars.add(id, &item, &marker, &style, &mut out[index].1);
    }
}
