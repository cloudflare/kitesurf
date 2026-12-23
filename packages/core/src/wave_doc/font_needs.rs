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
use wave_dom::{Document, NodeId, BOX_PSEUDOS};
use wave_layout::marker_chars::MarkerChars;
use wave_layout::style_extract::{extract_box_style, is_display_none, DisplayMode};

use super::{
    count_visits, face_covers_text, font_demand, pseudo_content_text, FontDemand, PendingFontFace,
    WaveDoc,
};

/// The fonts and characters that the page had since all of it was read. Some may be gone, so they
/// do not tell which faces it needs, only when it can need none.
#[derive(Default)]
pub(super) struct FontNeeds {
    /// All of these ask for all of `chars`, as a page does not tell which text has which font.
    /// The flag is set once no face is left to start for them.
    fonts: Vec<(FontDemand, bool)>,
    chars: FxHashSet<char>,
    /// A marker only asks for its own characters.
    /// They follow from its style and the counter styles, not from its place in the list.
    markers: Vec<(FontDemand, FxHashSet<char>, bool)>,
    sheets: (u32, u32),
}

impl FontNeeds {
    fn of_page(dom: &Document) -> Self {
        let mut needs = Self {
            sheets: sheets_of(dom),
            ..Self::default()
        };
        Reader::new(dom, &[], &mut needs).read_page();
        needs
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
        marked: &[NodeId],
    ) {
        let mut reader = Reader::new(dom, pending, self);
        for (id, old) in restyled {
            reader.read_element(*id, Some(old));
        }
        for &(id, _) in dom.restyled_markers() {
            reader.read_marker(id);
        }
        for &id in marked {
            if dom.is_text_node(id) {
                reader.read_text(id);
            } else {
                reader.read_texts_in(id);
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

    fn add_marker(&mut self, font: FontDemand, chars: FxHashSet<char>) {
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

/// The look over the page skips the text in these, even where a page displays them. To count it as
/// asked for would hide it when it shows up elsewhere.
fn shows_text(dom: &Document, node: NodeId) -> bool {
    dom.element(node).is_none_or(|element| {
        !element.ns.is_html()
            || !matches!(
                &*element.local_name,
                "script" | "style" | "noscript" | "template" | "title" | "head"
            )
    })
}

fn is_text_shown(dom: &Document, text: NodeId) -> bool {
    let parent = |&id: &NodeId| dom.links(id)?.parent;
    std::iter::successors(parent(&text), parent)
        .all(|id| shows_text(dom, id) && dom.with_computed_style(id, is_display_none) != Some(true))
}

/// Reads nodes between two restyles, so that a font style struct stays at its address. Elements
/// that inherit their font share one.
struct Reader<'a> {
    dom: &'a Document,
    pending: &'a [PendingFontFace],
    needs: &'a mut FontNeeds,
    read_fonts: FxHashSet<*const Font>,
    marker_chars: Option<MarkerChars<'a>>,
}

impl<'a> Reader<'a> {
    fn new(dom: &'a Document, pending: &'a [PendingFontFace], needs: &'a mut FontNeeds) -> Self {
        Self {
            dom,
            pending,
            needs,
            read_fonts: FxHashSet::default(),
            marker_chars: None,
        }
    }

    fn read_page(mut self) {
        let dom = self.dom;
        let mut stack = vec![dom.root()];
        while let Some(id) = stack.pop() {
            count_visits(1);
            if dom.with_computed_style(id, is_display_none) == Some(true) {
                continue;
            }
            self.read_element(id, None);
            stack.extend(dom.element(id).and_then(|element| element.shadow_root()));
            stack.extend(children(dom, id));
        }
    }

    /// Read what the element shows now and did not show with its `old` styles. An element that had
    /// no box can hold text that was never read, because nothing in it had a style.
    fn read_element(&mut self, id: NodeId, old: Option<&ElementStyles>) {
        let dom = self.dom;
        let Some(element) = dom.element(id).filter(|_| shows_text(dom, id)) else {
            return;
        };
        let data = element.stylo_data.borrow();
        let is_shown = |style: &ComputedValues| !is_display_none(style);
        let Some(new) = data.styles.get_primary().filter(|style| is_shown(style)) else {
            return;
        };
        let old = old.and_then(|old| Some((old, old.get_primary()?)));
        let old = old.filter(|(_, style)| is_shown(style));
        if old.is_none_or(|(_, style)| style.get_font() != new.get_font()) {
            self.read_font(new);
        }
        for pseudo in &BOX_PSEUDOS {
            let Some(style) = data.styles.pseudos.get(pseudo) else {
                continue;
            };
            let known = old.and_then(|(old, _)| old.pseudos.get(pseudo));
            if known.is_none_or(|known| !std::ptr::eq(&**known, &**style)) {
                self.read_pseudo(pseudo, style);
            }
        }
        if old.is_none_or(|(_, style)| style.get_list() != new.get_list()) {
            self.read_marker(id);
        }
        if old.is_none() {
            self.read_texts_in(id);
        }
    }

    fn read_font(&mut self, style: &ComputedValues) {
        let font: *const Font = style.get_font();
        if !self.read_fonts.insert(font) {
            return;
        }
        if let Some(font) = font_demand(&extract_box_style(style)) {
            self.needs.add_font(font);
        }
    }

    fn read_pseudo(&mut self, pseudo: &PseudoElement, style: &ComputedValues) {
        let style = extract_box_style(style);
        if style.display == DisplayMode::None || style.content_none() {
            return;
        }
        let text = pseudo_content_text(&style);
        if text.is_empty() && !pseudo.is_first_letter() {
            return;
        }
        self.add_chars(text.chars());
        if let Some(font) = font_demand(&style) {
            self.needs.add_font(font);
        }
    }

    fn read_marker(&mut self, id: NodeId) {
        let dom = self.dom;
        let Some(marker) = dom.probe_pseudo_style(id, PseudoElement::Marker) else {
            return;
        };
        let style = extract_box_style(&marker);
        let (Some(font), Some(item)) = (font_demand(&style), dom.primary_styles(id)) else {
            return;
        };
        let mut chars = FxHashSet::default();
        let marker_chars = self
            .marker_chars
            .get_or_insert_with(|| MarkerChars::new(dom));
        marker_chars.add(id, &item, &marker, &style, &mut chars);
        self.needs.add_marker(font, chars);
    }

    fn read_texts_in(&mut self, node: NodeId) {
        let dom = self.dom;
        let shadow = dom.element(node).and_then(|element| element.shadow_root());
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
        let text = dom.text(id).unwrap_or_default();
        let is_known = |ch: char| self.needs.chars.contains(&ch);
        if !text.chars().all(is_known) && is_text_shown(dom, id) {
            self.add_chars(text.chars());
        }
    }

    /// Only a character that a face on hold has can start one. Most new ones are in none, such as
    /// a letter of an alphabet whose face is there already.
    fn add_chars(&mut self, chars: impl Iterator<Item = char>) {
        let mut is_on_hold = false;
        for ch in chars {
            if !self.needs.chars.insert(ch) {
                continue;
            }
            let mut buffer = [0; 4];
            let text = &*ch.encode_utf8(&mut buffer);
            let mut faces = self.pending.iter();
            is_on_hold |= faces.any(|face| face_covers_text(face.unicode_ranges.as_deref(), text));
        }
        if is_on_hold {
            self.needs.set_fonts_checked(false);
        }
    }
}

impl WaveDoc {
    /// Start the faces that the page needs by now. Reading all of it to find them is only worth it
    /// if one of the fonts and characters that it had can still start a face.
    pub(super) fn start_needed_font_faces(&mut self) {
        let known = self.font_needs.take();
        if self.pending_font_faces.is_empty() {
            return;
        }
        let mut needs = known.unwrap_or_else(|| FontNeeds::of_page(&self.dom));
        let on_hold = self.pending_font_faces.len();
        if self.can_start_face(&needs) {
            count_visits(self.dom.node_count());
            self.flush_needed_font_faces();
            if self.pending_font_faces.len() == on_hold {
                // What asked for the face is gone, and would ask again on every flush.
                // The page as it is now does not.
                needs = FontNeeds::of_page(&self.dom);
            }
        }
        // While a face is on its way its text falls to the next family, which can start another.
        needs.set_checked(self.pending_font_faces.len() == on_hold);
        self.font_needs = Some(needs);
    }

    /// Another family can be next after a face came, went or was started. The fonts and characters
    /// of the page are still the same.
    pub(super) fn recheck_font_needs(&mut self) {
        if let Some(needs) = &mut self.font_needs {
            needs.set_checked(false);
        }
    }

    fn can_start_face(&self, needs: &FontNeeds) -> bool {
        let starts = |(families, style, weight, load_all): &FontDemand, text: &str| {
            let faces = self.wanted_faces(families, *style, *weight, text, *load_all);
            !faces.is_empty()
        };
        let fonts = needs.fonts.iter().filter(|(_, is_checked)| !is_checked);
        let mut fonts = fonts.peekable();
        if fonts.peek().is_some() {
            let text: String = needs.chars.iter().collect();
            if fonts.any(|(font, _)| starts(font, &text)) {
                return true;
            }
        }
        let mut markers = needs.markers.iter();
        markers.any(|(font, chars, is_checked)| {
            let is_asking = !is_checked && !chars.is_empty();
            is_asking && starts(font, &chars.iter().collect::<String>())
        })
    }
}
