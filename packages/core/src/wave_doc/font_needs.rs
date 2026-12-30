// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What can make the page need another font face. Finding the faces that it needs reads all of it,
//! and a page with faces that it never uses would pay for that on every restyle.

use rustc_hash::FxHashSet;
use style::data::ElementStyles;
use style::properties::style_structs::Font;
use style::properties::ComputedValues;
use style::selector_parser::PseudoElement;
use wave_dom::element::ElementData;
use wave_dom::{Document, NodeId, NodeKind, BOX_PSEUDOS};
use wave_layout::marker_chars::MarkerChars;
use wave_layout::style_extract::is_display_none;

use super::font_demand::{
    for_pseudo_text, font_demand_of, marker_demand, shows_text_element, CharSet, Demands, Hidden,
};
use super::{count_visits, face_covers_text, FontDemand, PendingFontFace, WaveDoc};

/// The fonts and characters that the page had since all of it was read. Some may be gone, so they
/// do not tell which faces it needs, only when it can need none.
#[derive(Default)]
pub(super) struct FontNeeds {
    /// All of these ask for all of `chars`, as a page does not tell which text has which font.
    /// The flag is set once no face is left to start for them.
    fonts: Vec<(FontDemand, bool)>,
    chars: CharSet,
    /// A marker only asks for its own characters.
    /// They follow from its style and the counter styles, not from its place in the list.
    markers: Vec<(FontDemand, CharSet, bool)>,
    sheets: (u32, u32),
}

impl FontNeeds {
    /// Reads the page once, returning the needs and how often the page makes each demand.
    fn of_page(dom: &Document, count_demands: bool) -> (Self, Vec<(FontDemand, u32)>) {
        let mut needs = Self {
            sheets: sheets_of(dom),
            ..Self::default()
        };
        let counts = {
            let mut reader = Reader::new(dom, &[], &mut needs);
            reader.collect_demands = count_demands;
            reader.read_page();
            std::mem::take(&mut reader.demands).into_found()
        };
        (needs, counts)
    }

    /// Whether another `@counter-style` can give the markers other characters. Their styles stay
    /// the same then, so no restyle tells.
    pub(super) fn has_outdated_markers(&self, dom: &Document) -> bool {
        !self.markers.is_empty() && self.sheets != sheets_of(dom)
    }

    /// Add what a restyle changed. The nodes in `marked` need a layout, and among them is every
    /// text that is new or has other content, or the element that it is in.
    pub(super) fn read_changes(
        &mut self,
        dom: &Document,
        pending: &[PendingFontFace],
        restyled: &[(NodeId, ElementStyles)],
        all_new: bool,
        marked: &[NodeId],
    ) {
        let mut reader = Reader::new(dom, pending, self);
        if all_new {
            // Every element got its first style in this pass, and the list holds none of them.
            let empty = ElementStyles::default();
            for (id, links) in dom.iter_nodes() {
                if links.kind == NodeKind::Element {
                    reader.read_element(id, Some(&empty));
                }
            }
        } else {
            for (id, old) in restyled {
                reader.read_element(*id, Some(old));
            }
        }
        for &(id, _) in dom.restyled_markers() {
            reader.read_marker(id);
        }
        for &id in marked {
            if dom.is_text_node(id) {
                reader.read_text(id);
            } else {
                let shadow = dom.element(id).and_then(|element| element.shadow_root());
                reader.read_texts_in(id, shadow);
            }
        }
    }

    fn set_checked(&mut self, is_checked: bool) {
        self.set_fonts_checked(is_checked);
        for (_, _, checked) in &mut self.markers {
            *checked = is_checked;
        }
    }

    fn set_fonts_checked(&mut self, is_checked: bool) {
        for (_, checked) in &mut self.fonts {
            *checked = is_checked;
        }
    }

    fn add_font(&mut self, font: FontDemand) {
        if !self.fonts.iter().any(|(known, _)| *known == font) {
            self.fonts.push((font, false));
        }
    }

    fn add_marker(&mut self, font: FontDemand, chars: CharSet) {
        let known = self.markers.iter_mut().find(|(known, ..)| *known == font);
        let Some((_, known, is_checked)) = known else {
            self.markers.push((font, chars, false));
            return;
        };
        *is_checked &= chars.is_subset(known);
        known.extend(chars);
    }
}

fn sheets_of(dom: &Document) -> (u32, u32) {
    (dom.style_text_epoch(), dom.style_epoch())
}

fn children(dom: &Document, node: NodeId) -> impl Iterator<Item = NodeId> + '_ {
    let first = dom.links(node).and_then(|links| links.first_child());
    std::iter::successors(first, move |&id| dom.links(id)?.next_sibling)
}

/// Reads nodes between two restyles, so that a font style struct stays at its address. Elements
/// that inherit their font share one.
struct Reader<'a> {
    dom: &'a Document,
    pending: &'a [PendingFontFace],
    needs: &'a mut FontNeeds,
    read_fonts: FxHashSet<*const Font>,
    marker_chars: Option<MarkerChars<'a>>,
    marker_scratch: FxHashSet<char>,
    hidden: Hidden,
    collect_demands: bool,
    demands: Demands,
}

impl<'a> Reader<'a> {
    fn new(dom: &'a Document, pending: &'a [PendingFontFace], needs: &'a mut FontNeeds) -> Self {
        Self {
            dom,
            pending,
            needs,
            read_fonts: FxHashSet::default(),
            marker_chars: None,
            marker_scratch: FxHashSet::default(),
            hidden: Hidden::default(),
            collect_demands: false,
            demands: Demands::default(),
        }
    }

    fn read_page(&mut self) {
        let dom = self.dom;
        let mut stack = vec![(dom.root(), false, false)];
        while let Some((id, reads_text, no_text)) = stack.pop() {
            count_visits(1);
            let Some(links) = dom.links(id) else {
                continue;
            };
            if links.kind == NodeKind::Text {
                if let Some(next) = links.next_sibling {
                    stack.push((next, reads_text, no_text));
                }
                if reads_text && !no_text {
                    if let Some(text) = dom.text(id) {
                        self.add_chars(text);
                    }
                }
                continue;
            }
            let element = dom.element(id);
            let mut shadow = None;
            let mut child_reads = reads_text;
            let mut child_no_text = no_text;
            if let Some(element) = element {
                let is_hidden = dom.stylo_data(id).is_some_and(|data| {
                    data.borrow()
                        .styles
                        .get_primary()
                        .is_some_and(|style| is_display_none(style))
                });
                if is_hidden {
                    if let Some(next) = links.next_sibling {
                        stack.push((next, reads_text, no_text));
                    }
                    continue;
                }
                let shows = shows_text_element(dom, element);
                child_reads = shows && self.read_element_of(id, element, None, false);
                child_no_text = no_text || !shows;
                shadow = element.shadow_root();
            }
            if let Some(shadow) = shadow {
                stack.push((shadow, child_reads, false));
            }
            if let Some(next) = links.next_sibling {
                stack.push((next, reads_text, no_text));
            }
            if let Some(first) = links.first_child() {
                stack.push((first, child_reads, child_no_text));
            }
        }
    }

    fn read_element(&mut self, id: NodeId, old: Option<&ElementStyles>) {
        let dom = self.dom;
        let Some(element) = dom.element(id) else {
            return;
        };
        self.read_element_of(id, element, old, true);
    }

    /// Read what the element shows now and did not show with its `old` styles. An element that had
    /// no box can hold text that was never read, because nothing in it had a style.
    fn read_element_of(
        &mut self,
        id: NodeId,
        element: &ElementData,
        old: Option<&ElementStyles>,
        read_new_texts: bool,
    ) -> bool {
        if !shows_text_element(self.dom, element) {
            return false;
        }
        let dom = self.dom;
        let Some(wrapper) = dom.stylo_data(id) else {
            return false;
        };
        let data = wrapper.borrow();
        let is_shown = |style: &ComputedValues| !is_display_none(style);
        let Some(new) = data.styles.get_primary().filter(|style| is_shown(style)) else {
            return false;
        };
        let old = old.and_then(|old| Some((old, old.get_primary()?)));
        let old = old.filter(|(_, style)| is_shown(style));
        if old.is_none_or(|(_, style)| !std::ptr::eq(style.get_font(), new.get_font())) {
            self.read_font(new);
        }
        if !data.styles.pseudos.is_empty() {
            for pseudo in &BOX_PSEUDOS {
                let Some(style) = data.styles.pseudos.get(pseudo) else {
                    continue;
                };
                let known = old.and_then(|(old, _)| old.pseudos.get(pseudo));
                if known.is_none_or(|known| !std::ptr::eq(&**known, &**style)) {
                    self.read_pseudo(pseudo, style);
                }
            }
        }
        let list_changed = old.is_none_or(|(_, style)| {
            !std::ptr::eq(style.get_list(), new.get_list()) && style.get_list() != new.get_list()
        });
        if list_changed && new.get_box().display.is_list_item() {
            self.read_marker(id);
        }
        if read_new_texts && old.is_none() {
            self.read_texts_in(id, element.shadow_root());
        }
        true
    }

    fn read_font(&mut self, style: &ComputedValues) {
        if self.collect_demands {
            self.demands.add_cv(style);
        }
        let font: *const Font = style.get_font();
        if !self.read_fonts.insert(font) {
            return;
        }
        if let Some(font) = font_demand_of(style) {
            self.needs.add_font(font);
        }
    }

    fn read_pseudo(&mut self, pseudo: &PseudoElement, style: &ComputedValues) {
        if for_pseudo_text(pseudo, style, |value| self.add_chars(value)) {
            self.read_font(style);
        }
    }

    fn read_marker(&mut self, id: NodeId) {
        let dom = self.dom;
        let Some((marker, item, style, font)) = marker_demand(dom, id) else {
            return;
        };
        let mut scratch = std::mem::take(&mut self.marker_scratch);
        scratch.clear();
        let marker_chars = self
            .marker_chars
            .get_or_insert_with(|| MarkerChars::new(dom));
        marker_chars.add(id, &item, &marker, &style, &mut scratch);
        let mut chars = CharSet::default();
        for &ch in &scratch {
            chars.insert(ch);
        }
        self.marker_scratch = scratch;
        self.needs.add_marker(font, chars);
    }

    fn read_texts_in(&mut self, node: NodeId, shadow: Option<NodeId>) {
        let dom = self.dom;
        for parent in std::iter::once(node).chain(shadow) {
            for child in children(dom, parent) {
                count_visits(1);
                if dom.is_text_node(child) {
                    self.read_text(child);
                }
            }
        }
    }

    fn read_text(&mut self, id: NodeId) {
        let dom = self.dom;
        let Some(text) = dom.text(id) else {
            return;
        };
        let parent = dom.links(id).and_then(|links| links.parent);
        if self.hidden.of(dom, parent) == 0 {
            self.add_chars(text);
        }
    }

    /// Only a character that a face on hold has can start one. Most new ones are in none, such as
    /// a letter of an alphabet whose face is there already.
    fn add_chars(&mut self, text: &str) {
        #[cfg(test)]
        super::FONT_TEXT_READS.set(super::FONT_TEXT_READS.get() + 1);
        let has_pending = !self.pending.is_empty();
        let mut is_on_hold = false;
        let bytes = text.as_bytes();
        if self.needs.chars.covers_ascii_text() && is_ascii_text(bytes) {
            return;
        }
        // A page is nearly all ASCII: one pass builds the bits, then only new ones are checked.
        let mut bits = [0u64; 2];
        let mut all_ascii = true;
        for &byte in bytes {
            if byte >= 0x80 {
                all_ascii = false;
                break;
            }
            bits[(byte >> 6) as usize] |= 1u64 << (byte & 63);
        }
        if all_ascii {
            let fresh = self.needs.chars.add_ascii_bits(bits);
            if has_pending {
                is_on_hold = self.holds_any(fresh);
            }
        } else {
            let bytes = text.as_bytes();
            let mut at = 0;
            while at < bytes.len() {
                let byte = bytes[at];
                let ch;
                if byte < 128 {
                    ch = char::from(byte);
                    at += 1;
                } else {
                    let Some(next) = text[at..].chars().next() else {
                        break;
                    };
                    ch = next;
                    at += ch.len_utf8();
                }
                if self.needs.chars.insert(ch) && has_pending && self.holds(ch) {
                    is_on_hold = true;
                }
            }
        }
        if is_on_hold {
            self.needs.set_fonts_checked(false);
        }
    }

    /// Whether any character set in these ASCII bitmaps is one that a face on hold covers.
    fn holds_any(&self, mut fresh: [u64; 2]) -> bool {
        for (word, bits) in fresh.iter_mut().enumerate() {
            while *bits != 0 {
                let bit = bits.trailing_zeros();
                *bits &= *bits - 1;
                let ch = char::from((word * 64 + bit as usize) as u8);
                if self.holds(ch) {
                    return true;
                }
            }
        }
        false
    }

    fn holds(&self, ch: char) -> bool {
        let mut buffer = [0; 4];
        let piece = &*ch.encode_utf8(&mut buffer);
        self.pending
            .iter()
            .any(|face| face_covers_text(face.unicode_ranges.as_deref(), piece))
    }
}

/// Whether every byte is ASCII graphic or space, eight bytes at a time.
fn is_ascii_text(bytes: &[u8]) -> bool {
    let high = 0x8080_8080_8080_8080u64;
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_le_bytes(chunk.try_into().unwrap());
        let below_space = word.wrapping_sub(0x2020_2020_2020_2020) & high != 0;
        let is_delete = word.wrapping_add(0x0101_0101_0101_0101) & high != 0;
        if word & high != 0 || below_space || is_delete {
            return false;
        }
    }
    chunks
        .remainder()
        .iter()
        .all(|&byte| (b' '..0x7f).contains(&byte))
}

impl WaveDoc {
    /// Start the faces that the page needs by now. Reading all of it to find them is only worth it
    /// if one of the fonts and characters that it had can still start a face.
    pub(super) fn start_needed_font_faces(&mut self) {
        let known = self.font_needs.take();
        if self.pending_font_faces.is_empty() {
            return;
        }
        let had_known = known.is_some();
        let on_hold = self.pending_font_faces.len();
        let (mut needs, counts) = match known {
            Some(needs) => (needs, None),
            None => {
                let (needs, counts) = FontNeeds::of_page(&self.dom, true);
                (needs, Some(counts))
            }
        };
        if self.can_start_face(&needs) {
            count_visits(self.dom.node_count());
            match counts {
                Some(counts) => self.flush_collected_font_faces(&needs, counts),
                None => self.flush_needed_font_faces(),
            }
            if had_known && self.pending_font_faces.len() == on_hold {
                // What asked for the face is gone, and would ask again on every flush.
                // The page as it is now does not.
                needs = FontNeeds::of_page(&self.dom, false).0;
            }
        }
        // While a face is on its way its text falls to the next family, which can start another.
        needs.set_checked(self.pending_font_faces.len() == on_hold);
        self.font_needs = Some(needs);
    }

    /// Starts the faces that a full read of the page found, without reading it again.
    fn flush_collected_font_faces(&mut self, needs: &FontNeeds, counts: Vec<(FontDemand, u32)>) {
        let active_text = needs.chars.to_text();
        for ((families, style, weight, load_all), count) in &counts {
            for _ in 0..*count {
                let pending = self.pending_font_faces.len();
                self.demand_families_in_order(families, *style, *weight, &active_text, *load_all);
                if self.pending_font_faces.len() == pending {
                    break;
                }
            }
        }
        for (font, chars, _) in &needs.markers {
            if chars.is_empty() {
                continue;
            }
            let (families, style, weight, load_all) = font;
            let text = chars.to_text();
            self.demand_families_in_order(families, *style, *weight, &text, *load_all);
        }
    }

    /// Another family can be next after a face came, went or was started. The fonts and characters
    /// of the page are still the same.
    pub(super) fn recheck_font_needs(&mut self) {
        if let Some(needs) = &mut self.font_needs {
            needs.set_checked(false);
        }
    }

    fn can_start_face(&self, needs: &FontNeeds) -> bool {
        if needs.fonts.iter().any(|(_, is_checked)| !is_checked) {
            let text = needs.chars.to_text();
            let starts = needs
                .fonts
                .iter()
                .any(|(font, is_checked)| !is_checked && self.starts_face(font, &text));
            if starts {
                return true;
            }
        }
        needs.markers.iter().any(|(font, chars, is_checked)| {
            !is_checked && !chars.is_empty() && self.starts_face(font, &chars.to_text())
        })
    }

    fn starts_face(&self, demand: &FontDemand, text: &str) -> bool {
        let (families, style, weight, load_all) = demand;
        !self
            .wanted_faces(families, *style, *weight, text, *load_all)
            .is_empty()
    }
}
