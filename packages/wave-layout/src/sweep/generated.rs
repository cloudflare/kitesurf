// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Generated text and markers from the DOM and styles, without boxes. The walker is told
//! `enter` and `leave` in document order and evaluates counters and quotes into a buffer that
//! the caller owns.

use std::rc::Rc;

use rustc_hash::FxHashMap;
use style::properties::LonghandId;
use style::selector_parser::PseudoElement;
use style::values::computed::{Display as StyloDisplay, ListStylePosition, Quotes};
use style::values::specified::box_::{DisplayInside, DisplayOutside};
use wave_dom::element::{ElementData, NamespaceId};
use wave_dom::flat_tree::{flat_parent, for_each_flat_child};
use wave_dom::{Document, NaturalSize, NodeId};

use crate::box_builder::ordinals::ListOrdinals;
use crate::box_builder::{
    counter_ops_from_computed, element_box_style, implicit_list_op, inline_counter_ops,
    list_item_fixed, list_item_set, list_item_step, list_start, marker_image_size,
    marker_style_from_box, marker_style_from_computed, partition_counter_ops, symbol_list_style,
    IMAGE_MARKER_GAP, PRESCAN_BUDGET,
};
use crate::box_tree::BoxKind;
use crate::counters::{format_marker, AuthorCounterStyles, CounterOp, CounterResolver};
use crate::geometry::LogicalEdges;
use crate::style_extract::{
    extract_box_style, BoxStyle, ContentPiece, DisplayMode, GridLine, GridTrackList, LengthPct,
    LengthPctAuto, ListStyleType, PositionKind, TextAlign, TrackSize, VerticalAlign,
};
use wave_text::bidi_segment::WhiteSpaceMode;

/// The element has a `::before` style.
pub(crate) const HAS_BEFORE: u8 = 1;
/// The element has an `::after` style.
pub(crate) const HAS_AFTER: u8 = 2;
/// The element is a list item and has a marker.
pub(crate) const HAS_MARKER: u8 = 4;
/// The element is `display: none`, so it has no generated boxes or counters.
pub(crate) const HAS_NONE: u8 = 8;
pub(crate) const HAS_MARKER_INSIDE: u8 = 16;
/// In `Walker::primary_bits`: the style puts its list marker inside of the text.
const MARKER_INSIDE_BIT: u8 = 16;

/// Why the walker refused a generated item.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Refusal {
    ContentImage,
    NoStyle,
}

impl Refusal {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::ContentImage => "contentImage",
            Self::NoStyle => "noStyle",
        }
    }
}

pub(crate) const REFUSALS: [Refusal; 2] = [Refusal::ContentImage, Refusal::NoStyle];

/// A byte range in the caller's buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Text {
    pub(crate) start: u32,
    pub(crate) end: u32,
}

impl Text {
    pub(crate) fn slice(self, buffer: &str) -> &str {
        &buffer[self.start as usize..self.end as usize]
    }
}

/// What a pseudo element generates.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Pseudo {
    Text { text: Text, style: u32 },
    Nothing,
    Refuse(Refusal),
}

/// Whether a marker is a built-in symbol or formatted number.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MarkerKind {
    Symbol,
    Number,
}

/// A list marker, which can be text or an image.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Marker {
    Text {
        text: Text,
        style: u32,
        inside: bool,
        kind: MarkerKind,
    },
    Image {
        style: u32,
        inside: bool,
        natural: NaturalSize,
    },
    Nothing,
    Refuse(Refusal),
}

/// The result of asking a pseudo element. `marker` is set when the pseudo is a list item.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PseudoOut {
    pub(crate) content: Pseudo,
    pub(crate) marker: Marker,
    pub(crate) reads_counter: bool,
    /// Where the computed style of the pseudo is.
    pub(crate) address: usize,
}

impl PseudoOut {
    fn nothing() -> Self {
        Self {
            content: Pseudo::Nothing,
            marker: Marker::Nothing,
            reads_counter: false,
            address: 0,
        }
    }
}

/// What a skipped subtree changes in the state after it. The first version gives counter and
/// enclosing list deltas, quote depth and prescan budget; loose list items are not included.
#[derive(Clone, Debug, Default)]
pub(crate) struct Summary {
    pub(crate) counters: Vec<(String, i32)>,
    pub(crate) lists: Vec<(NodeId, i32)>,
    pub(crate) quotes: i32,
    pub(crate) budget: i32,
}

impl Summary {
    pub(crate) fn is_empty(&self) -> bool {
        self.counters.is_empty() && self.lists.is_empty() && self.quotes == 0 && self.budget == 0
    }
}

struct SummaryFrame {
    counters: Vec<(String, i32)>,
    lists: Vec<(NodeId, i32)>,
    quotes: u32,
    budget: usize,
}

/// The walker and the state that a stopped sweep needs to go on.
pub(crate) struct Walker<'a> {
    doc: &'a Document,
    counters: CounterResolver,
    ordinals: ListOrdinals,
    author: AuthorCounterStyles<'a>,
    budget: usize,
    current_ordinal: i32,
    quote_depth: u32,
    styles: Vec<BoxStyle>,
    /// The extracted style of each distinct pseudo computed style, by its address.
    pseudo_styles: FxHashMap<usize, Rc<BoxStyle>>,
    /// The text style of a pseudo computed style, by its address and whether it is anonymous.
    text_style_ids: FxHashMap<(usize, bool), u32>,
    /// The last primary style bits seen by the walker, by computed style address.
    primary_bits: [(usize, u8); 64],
    frames: Vec<SummaryFrame>,
    reads_counter: bool,
    /// Whether `leave` builds the counter and quote summary of the subtree.
    summaries: bool,
}

impl<'a> Walker<'a> {
    pub(crate) fn new(doc: &'a Document) -> Self {
        Self {
            doc,
            counters: CounterResolver::new(),
            ordinals: ListOrdinals::default(),
            author: AuthorCounterStyles::new(doc),
            budget: PRESCAN_BUDGET,
            current_ordinal: 0,
            quote_depth: 0,
            styles: Vec::new(),
            pseudo_styles: FxHashMap::default(),
            text_style_ids: FxHashMap::default(),
            primary_bits: [(0, 0); 64],
            frames: Vec::new(),
            reads_counter: false,
            summaries: true,
        }
    }

    /// The style of a pseudo element, extracted once per computed style.
    #[inline(never)]
    fn style_of(&mut self, computed: &style::properties::ComputedValues) -> Rc<BoxStyle> {
        let address = computed as *const style::properties::ComputedValues as usize;
        match self.pseudo_styles.get(&address) {
            Some(style) => Rc::clone(style),
            None => {
                let style = Rc::new(extract_box_style(computed));
                self.pseudo_styles.insert(address, Rc::clone(&style));
                style
            }
        }
    }

    /// The style that a generated item returned.
    pub(crate) fn style(&self, id: u32) -> &BoxStyle {
        &self.styles[id as usize]
    }

    fn push_style(&mut self, style: BoxStyle) -> u32 {
        let id = self.styles.len() as u32;
        self.styles.push(style);
        id
    }

    #[inline(never)]
    fn push_summary(&mut self) {
        self.frames.push(SummaryFrame {
            counters: Vec::new(),
            lists: Vec::new(),
            quotes: self.quote_depth,
            budget: self.budget,
        });
    }

    /// What the primary style of an element can generate, kept in the address-keyed cache.
    #[inline(never)]
    fn primary_bits_of(
        &mut self,
        cv: &style::properties::ComputedValues,
        address: usize,
        slot: usize,
    ) -> u8 {
        let display = *cv.get_box().get_display();
        let counters = cv.get_counters();
        let has_ops = !counters.counter_reset.is_empty()
            || !counters.counter_increment.is_empty()
            || !counters.counter_set.is_empty();
        let mut bits = u8::from(has_ops);
        if matches!(display, StyloDisplay::None) {
            bits |= 2;
        } else if display.is_list_item() {
            bits |= 4;
            if matches!(cv.get_list().list_style_position, ListStylePosition::Inside)
                || (display.outside() == DisplayOutside::Inline
                    && display.inside() != DisplayInside::FlowRoot)
            {
                bits |= MARKER_INSIDE_BIT;
            }
        } else if matches!(display, StyloDisplay::Contents) {
            bits |= 8;
        }
        self.primary_bits[slot] = (address, bits);
        bits
    }

    #[inline(never)]
    fn touch_counter(&mut self, name: &str) {
        let value = self.counters.value(name);
        for frame in &mut self.frames {
            if !frame.counters.iter().any(|(known, _)| known == name) {
                frame.counters.push((name.to_owned(), value));
            }
        }
    }

    #[inline(never)]
    fn touch_list(&mut self, owner: NodeId, value: i32) {
        for frame in &mut self.frames {
            if !frame.lists.iter().any(|(known, _)| *known == owner) {
                frame.lists.push((owner, value));
            }
        }
    }

    #[inline(never)]
    fn touch_ops(&mut self, ops: &[CounterOp]) {
        for op in ops {
            let name = op.name();
            self.touch_counter(name);
        }
    }

    /// Enter an element in document order. The returned flags say what it can generate.
    pub(crate) fn enter(&mut self, node: NodeId) -> u8 {
        if self.summaries {
            self.push_summary();
        }
        let doc = self.doc;
        let Some(el) = doc.element(node) else {
            self.counters.enter_element(node, &[], false, false);
            return 0;
        };
        let (flags, bits) = {
            let data = el.stylo_data.borrow();
            let pseudos = &data.styles.pseudos;
            let mut flags = 0;
            if !pseudos.is_empty() {
                if pseudos.get(&PseudoElement::Before).is_some() {
                    flags |= HAS_BEFORE;
                }
                if pseudos.get(&PseudoElement::After).is_some() {
                    flags |= HAS_AFTER;
                }
            }
            match data.styles.get_primary() {
                None => (flags, None),
                Some(cv) => {
                    let address = &**cv as *const style::properties::ComputedValues as usize;
                    let slot = (address.wrapping_mul(0x9E37_79B9) >> 2) & 63;
                    let cached = self.primary_bits[slot];
                    let bits = if cached.0 == address {
                        cached.1
                    } else {
                        self.primary_bits_of(cv, address, slot)
                    };
                    (flags, Some(bits))
                }
            }
        };
        let Some(bits) = bits else {
            self.counters.enter_element(node, &[], false, false);
            return flags;
        };
        if bits & 2 != 0 {
            return HAS_NONE;
        }
        let name: &str = &el.local_name;
        if bits & (1 | 4 | 8) == 0 && flags == 0 && !is_implicit_list(name) {
            self.counters.enter_element(node, &[], false, false);
            return 0;
        }
        self.enter_ops(node, el, bits, flags)
    }

    /// Enter an element that has counters, a list or generated content of its own.
    #[inline(never)]
    fn enter_ops(&mut self, node: NodeId, el: &ElementData, bits: u8, mut flags: u8) -> u8 {
        let has_ops = bits & 1 != 0;
        let is_list_item = bits & 4 != 0;
        let is_contents = bits & 8 != 0;
        let name: &str = &el.local_name;
        let ops = self.element_ops(node, name, has_ops);
        self.touch_ops(&ops);
        let ordinal = if is_list_item {
            if let Some((owner, value)) = self.ordinals.list() {
                self.touch_list(owner, value);
            }
            let step = list_item_step(&ops);
            let fixed = list_item_fixed(self.doc, node, &ops);
            Some(
                self.ordinals
                    .next_item(flat_parent(self.doc, node), step, fixed),
            )
        } else {
            None
        };
        let is_list = crate::box_builder::ordinals::is_list(el);
        if is_list {
            let (before_first, reversed) = list_start(self.doc, node, &mut self.budget);
            self.ordinals.enter_list(node, before_first, reversed);
        }
        let increments_list_item = is_list_item
            && el.ns.is_html()
            && name == "li"
            && !ops
                .iter()
                .any(|op| matches!(op, CounterOp::Reset { name, .. } if name == "list-item"));
        self.counters
            .enter_element(node, &ops, increments_list_item, is_contents);
        self.current_ordinal = ordinal.unwrap_or(0);
        if is_list_item {
            flags |= HAS_MARKER;
            if bits & MARKER_INSIDE_BIT != 0 {
                flags |= HAS_MARKER_INSIDE;
            }
        }
        flags
    }

    #[inline(never)]
    fn element_ops(&self, node: NodeId, name: &str, has_ops: bool) -> Vec<CounterOp> {
        let implicit_list = is_implicit_list(name);
        if !has_ops {
            if implicit_list {
                return vec![implicit_list_op(self.doc, node, name)];
            }
            return Vec::new();
        }
        let Some(computed) = self.doc.computed_style(node) else {
            return Vec::new();
        };
        let (mut resets, increments, sets) =
            partition_counter_ops(counter_ops_from_computed(&computed));
        let is_list_item_reset =
            |op: &CounterOp| matches!(op, CounterOp::Reset { name, .. } if name == "list-item");
        let resets_list_item = resets.iter().any(is_list_item_reset);
        let inline_resets_list_item = resets_list_item
            && inline_counter_ops(self.doc, node)
                .iter()
                .any(is_list_item_reset);
        let author_list_item_reset = resets.iter().any(|op| {
            matches!(
                op,
                CounterOp::Reset {
                    name,
                    value,
                    reversed,
                } if name == "list-item" && (*reversed || *value != 0)
            )
        }) || inline_resets_list_item;
        let author_replaced = !resets.is_empty() && !resets_list_item;
        let reversed_list = name == "ol"
            && self
                .doc
                .attr(node, &markup5ever::LocalName::from("reversed"))
                .is_some();
        if reversed_list {
            for op in &mut resets {
                if let CounterOp::Reset { name, reversed, .. } = op {
                    if name == "list-item" {
                        *reversed = true;
                    }
                }
            }
        }
        let mut ops = resets;
        if implicit_list && !author_list_item_reset && !author_replaced {
            ops.push(implicit_list_op(self.doc, node, name));
        }
        ops.extend(increments);
        ops.extend(sets);
        ops
    }

    /// Leave an element after all of its children and its `::after`, and return what its
    /// subtree changed in the state after it.
    #[inline(never)]
    pub(crate) fn leave(&mut self, node: NodeId) -> Summary {
        self.counters.exit_element(node);
        self.ordinals.exit(node);
        if !self.summaries {
            return Summary::default();
        }
        self.leave_summary()
    }

    /// What the subtree that just closed changed in counters, quotes and prescan budget.
    #[inline(never)]
    fn leave_summary(&mut self) -> Summary {
        let Some(frame) = self.frames.pop() else {
            return Summary::default();
        };
        let mut summary = Summary {
            quotes: self.quote_depth as i32 - frame.quotes as i32,
            budget: frame.budget as i32 - self.budget as i32,
            ..Summary::default()
        };
        for (name, before) in frame.counters {
            let delta = self.counters.value(&name) - before;
            if delta != 0 {
                summary.counters.push((name, delta));
            }
        }
        for (owner, before) in frame.lists {
            let after = self
                .ordinals
                .list()
                .filter(|(known, _)| *known == owner)
                .map_or(before, |(_, value)| value);
            let delta = after - before;
            if delta != 0 {
                summary.lists.push((owner, delta));
            }
        }
        summary
    }

    /// The text and style of `::before` or `::after` of `node`.
    #[inline(never)]
    pub(crate) fn pseudo(
        &mut self,
        node: NodeId,
        pseudo: PseudoElement,
        out: &mut String,
    ) -> PseudoOut {
        if !pseudo.is_eager() || is_math_container(self.doc, node) {
            return PseudoOut::nothing();
        }
        let Some(computed) = self.doc.probe_pseudo_style(node, pseudo) else {
            return PseudoOut::nothing();
        };
        let address = &*computed as *const style::properties::ComputedValues as usize;
        let style = self.style_of(&computed);
        if style.display == DisplayMode::None || style.content_none() {
            return PseudoOut::nothing();
        }
        let kind = BoxKind::from_display(style.display);
        if kind.is_none() && style.display != DisplayMode::Contents {
            return PseudoOut::nothing();
        }
        let is_list_item = style.display == DisplayMode::ListItem || style.is_inline_list_item();
        let ops = counter_ops_from_computed(&computed);
        self.touch_ops(&ops);
        let ordinal = if is_list_item {
            if let Some((owner, value)) = self.ordinals.list() {
                self.touch_list(owner, value);
            }
            self.ordinals
                .next_item(Some(node), list_item_step(&ops), list_item_set(&ops))
        } else {
            0
        };
        self.counters.enter_pseudo(&ops);
        let quotes = computed.get_quotes().clone();
        let scope = self.author.scope(node, Some(pseudo), LonghandId::Content);
        if style.content_image() {
            self.counters.exit_pseudo();
            return PseudoOut {
                content: Pseudo::Refuse(Refusal::ContentImage),
                marker: Marker::Nothing,
                reads_counter: false,
                address,
            };
        }
        let start = out.len();
        self.reads_counter = false;
        let has_content = self.eval_content(&style, &quotes, scope, out);
        let reads_counter = self.reads_counter;
        let text = Text {
            start: start as u32,
            end: out.len() as u32,
        };
        let content = if !has_content || text.start == text.end {
            Pseudo::Nothing
        } else {
            let anonymous = kind.is_none();
            let key = (address, anonymous);
            let style_id = match self.text_style_ids.get(&key).copied() {
                Some(id) => id,
                None => {
                    let text_style = if anonymous {
                        BoxStyle::inherited_for_anonymous(&style, DisplayMode::Inline)
                    } else {
                        inline_text_style(&style)
                    };
                    let id = self.push_style(text_style);
                    self.text_style_ids.insert(key, id);
                    id
                }
            };
            Pseudo::Text {
                text,
                style: style_id,
            }
        };
        let marker = if is_list_item && kind.is_some() {
            self.pseudo_marker(node, pseudo, &style, ordinal, out)
        } else {
            Marker::Nothing
        };
        self.counters.exit_pseudo();
        PseudoOut {
            content,
            marker,
            reads_counter,
            address,
        }
    }

    #[inline(never)]
    fn pseudo_marker(
        &mut self,
        node: NodeId,
        pseudo: PseudoElement,
        style: &BoxStyle,
        ordinal: i32,
        out: &mut String,
    ) -> Marker {
        let computed = self.doc.probe_pseudo_style(node, pseudo);
        let marker_style = match computed {
            Some(cv) => {
                let scope = self
                    .author
                    .scope(node, Some(pseudo), LonghandId::ListStyleType);
                marker_style_from_computed(
                    &cv.get_list().list_style_type.0,
                    scope,
                    &mut self.author,
                )
            }
            None => marker_style_from_box(style.list_style_type),
        };
        let inside = style.list_style_inside
            || (style.is_inline_list_item() && style.display != DisplayMode::InlineBlock);
        let symbol = symbol_list_style(&marker_style);
        let text = format_marker(&marker_style, ordinal, &mut self.author).unwrap_or_default();
        self.marker_box(style, inside, text, None, symbol, out)
    }

    #[inline(never)]
    fn marker_box(
        &mut self,
        base: &BoxStyle,
        inside: bool,
        mut text: String,
        image: Option<NaturalSize>,
        symbol: Option<ListStyleType>,
        out: &mut String,
    ) -> Marker {
        if image.is_none() && text.is_empty() {
            return Marker::Nothing;
        }
        let text_style = inline_text_style(base);
        if let Some(natural) = image {
            let style = marker_image_style(&text_style, inside);
            return Marker::Image {
                style: self.push_style(style),
                inside,
                natural,
            };
        }
        let style = marker_text_style(&text_style, inside, symbol);
        if !inside && symbol.is_some() {
            text.truncate(text.trim_end().len());
        }
        let start = out.len();
        out.push_str(&text);
        let text = Text {
            start: start as u32,
            end: out.len() as u32,
        };
        Marker::Text {
            text,
            style: self.push_style(style),
            inside,
            kind: if symbol.is_some() {
                MarkerKind::Symbol
            } else {
                MarkerKind::Number
            },
        }
    }

    /// The marker of a list item element.
    #[inline(never)]
    pub(crate) fn marker(&mut self, node: NodeId, out: &mut String) -> Marker {
        let Some(el) = self.doc.element(node) else {
            return Marker::Nothing;
        };
        let Some(computed) = self.doc.computed_style(node) else {
            return Marker::Refuse(Refusal::NoStyle);
        };
        let style = element_box_style(self.doc, node, el, &computed);
        if style.display == DisplayMode::None || style.display == DisplayMode::Contents {
            return Marker::Nothing;
        }
        let is_list_item = style.display == DisplayMode::ListItem || style.is_inline_list_item();
        if !is_list_item {
            return Marker::Nothing;
        }
        let scope = self.author.scope(node, None, LonghandId::ListStyleType);
        let marker_style = marker_style_from_computed(
            &computed.get_list().list_style_type.0,
            scope,
            &mut self.author,
        );
        let inside = style.list_style_inside
            || (style.is_inline_list_item() && style.display != DisplayMode::InlineBlock);
        let marker_computed = self.doc.probe_pseudo_style(node, PseudoElement::Marker);
        let marker_pseudo = marker_computed.as_deref().map(extract_box_style);
        if marker_pseudo.as_ref().is_some_and(BoxStyle::content_none) {
            return Marker::Nothing;
        }
        let content_present = marker_computed.is_some() && marker_pseudo.is_some();
        let mut content_written = false;
        let content_start = out.len();
        if let (Some(cv), Some(marker)) = (marker_computed.as_deref(), marker_pseudo.as_ref()) {
            let scope = self
                .author
                .scope(node, Some(PseudoElement::Marker), LonghandId::Content);
            let quotes = cv.get_quotes().clone();
            content_written = self.eval_content(marker, &quotes, scope, out);
        }
        if content_present && content_written {
            let text = Text {
                start: content_start as u32,
                end: out.len() as u32,
            };
            if text.start == text.end {
                return Marker::Nothing;
            }
            let base = marker_pseudo.as_ref().unwrap_or(&style);
            let text_style = inline_text_style(base);
            let style_id = self.push_style(marker_text_style(&text_style, inside, None));
            return Marker::Text {
                text,
                style: style_id,
                inside,
                kind: MarkerKind::Number,
            };
        }
        let (image, symbol) = (
            marker_image_size(self.doc, &computed),
            symbol_list_style(&marker_style),
        );
        let ordinal = self.current_ordinal;
        let text = format_marker(&marker_style, ordinal, &mut self.author).unwrap_or_default();
        let base = marker_pseudo.as_ref().unwrap_or(&style);
        self.marker_box(base, inside, text, image, symbol, out)
    }

    #[inline(never)]
    fn eval_content(
        &mut self,
        style: &BoxStyle,
        quotes: &Quotes,
        scope: NodeId,
        out: &mut String,
    ) -> bool {
        let pieces = style.content_pieces();
        if !pieces.is_empty() {
            for piece in pieces {
                self.eval_piece(piece, quotes, scope, out);
            }
            return true;
        }
        match style.content_text() {
            Some(text) => {
                out.push_str(text);
                true
            }
            None => false,
        }
    }

    #[cold]
    #[inline(never)]
    fn eval_piece(
        &mut self,
        piece: &ContentPiece,
        quotes: &Quotes,
        scope: NodeId,
        out: &mut String,
    ) {
        let Self {
            counters,
            author,
            quote_depth,
            reads_counter,
            ..
        } = self;
        match piece {
            ContentPiece::String(value) => out.push_str(value),
            ContentPiece::Image(_) => {}
            ContentPiece::Counter { name, style } => {
                *reads_counter = true;
                let value = counters.value(name);
                out.push_str(&author.format(style, scope, value));
            }
            ContentPiece::Counters {
                name,
                separator,
                style,
            } => {
                *reads_counter = true;
                let text = counters
                    .format_counters(name, separator, |value| author.format(style, scope, value));
                out.push_str(&text);
            }
            ContentPiece::OpenQuote => push_quote(out, true, quotes, quote_depth),
            ContentPiece::CloseQuote => push_quote(out, false, quotes, quote_depth),
            ContentPiece::NoOpenQuote => *quote_depth = quote_depth.saturating_add(1),
            ContentPiece::NoCloseQuote => *quote_depth = quote_depth.saturating_sub(1),
        }
    }
}

/// Generated text of one pseudo: its bytes in the buffer and the style of the walker.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PieceText {
    pub(crate) start: u32,
    pub(crate) end: u32,
    pub(crate) style: u32,
    /// Where the computed style of the pseudo is.
    pub(crate) address: usize,
    pub(crate) reads_counter: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct Entry {
    before: Option<PieceText>,
    after: Option<PieceText>,
    marker: Option<Result<Option<PieceText>, ()>>,
}

/// What one step of the walk did to the node that was asked for.
enum Step {
    /// Entered the node; true when it still has children to visit.
    Entered(bool),
    Left,
    Other,
}

/// One open node of the walk, with the next flat child to visit.
struct Open {
    node: NodeId,
    next: Option<NodeId>,
}

/// The generated text walker at its place in the document, with the texts it has made so far.
/// It goes on in document order as the sweep asks for pieces, so a stopped sweep needs only
/// this position to go on, and a page without generated text never walks.
pub(crate) struct GeneratedText<'a> {
    walker: Walker<'a>,
    buffer: String,
    entries: FxHashMap<u32, Entry>,
    open: Vec<Open>,
    started: bool,
    done: bool,
}

impl<'a> GeneratedText<'a> {
    pub(crate) fn new(doc: &'a Document) -> Self {
        let asks = |pseudo: PseudoElement| doc.may_have_pseudo_rules(&pseudo);
        let walks = asks(PseudoElement::Before) || asks(PseudoElement::After);
        let mut walker = Walker::new(doc);
        walker.summaries = false;
        Self {
            walker,
            buffer: String::new(),
            entries: FxHashMap::default(),
            open: Vec::new(),
            started: false,
            done: !walks,
        }
    }

    /// The style of a pseudo element, extracted once per computed style.
    pub(super) fn style_of(
        &mut self,
        computed: &style::properties::ComputedValues,
    ) -> Rc<BoxStyle> {
        self.walker.style_of(computed)
    }

    /// The piece already made for `node`, without advancing the walker.
    pub(crate) fn cached(&self, node: NodeId, before: bool) -> Option<Option<PieceText>> {
        let entry = self.entries.get(&node.raw())?;
        let piece = if before { entry.before } else { entry.after };
        (before || piece.is_some()).then_some(piece)
    }

    /// The text of a pseudo whose content is only a literal string, without walking the document.
    /// `None` means the walker is needed; `Some(None)` means there is no piece.
    pub(crate) fn simple_piece(
        &mut self,
        node: NodeId,
        before: bool,
        computed: &style::properties::ComputedValues,
    ) -> Option<Option<PieceText>> {
        if let Some(entry) = self.entries.get(&node.raw()) {
            let piece = if before { entry.before } else { entry.after };
            if before || piece.is_some() {
                return Some(piece);
            }
        }
        let style = self.walker.style_of(computed);
        if style.display == DisplayMode::None || style.content_none() {
            return Some(None);
        }
        if style.display == DisplayMode::ListItem || style.is_inline_list_item() {
            return None;
        }
        let kind = BoxKind::from_display(style.display);
        if kind.is_none() && style.display != DisplayMode::Contents {
            return Some(None);
        }
        if style.content_image() || !style.content_pieces().is_empty() {
            return None;
        }
        let text = style.content_text()?;
        let counters = computed.get_counters();
        if !counters.counter_reset.is_empty()
            || !counters.counter_increment.is_empty()
            || !counters.counter_set.is_empty()
        {
            return None;
        }
        let address = computed as *const style::properties::ComputedValues as usize;
        let anonymous = kind.is_none();
        let key = (address, anonymous);
        let style_id = match self.walker.text_style_ids.get(&key).copied() {
            Some(id) => id,
            None => {
                let text_style = if anonymous {
                    BoxStyle::inherited_for_anonymous(&style, DisplayMode::Inline)
                } else {
                    inline_text_style(&style)
                };
                let id = self.walker.push_style(text_style);
                self.walker.text_style_ids.insert(key, id);
                id
            }
        };
        if text.is_empty() {
            return Some(None);
        }
        let start = self.buffer.len() as u32;
        self.buffer.push_str(&text);
        let piece = PieceText {
            start,
            end: self.buffer.len() as u32,
            style: style_id,
            address,
            reads_counter: false,
        };
        let entry = self.entries.entry(node.raw()).or_default();
        if before {
            entry.before = Some(piece);
        } else {
            entry.after = Some(piece);
        }
        Some(Some(piece))
    }

    /// The text piece of `node`'s `::before` or `::after`, walking up to it if needed.
    pub(crate) fn piece(&mut self, node: NodeId, before: bool) -> Option<PieceText> {
        if let Some(entry) = self.entries.get(&node.raw()) {
            let piece = if before { entry.before } else { entry.after };
            if before || piece.is_some() {
                return piece;
            }
        }
        self.advance_to(node, before);
        let entry = self.entries.get(&node.raw())?;
        if before {
            entry.before
        } else {
            entry.after
        }
    }

    pub(crate) fn marker_piece(&mut self, node: NodeId) -> Result<Option<PieceText>, ()> {
        self.advance_to(node, true);
        self.entries
            .get(&node.raw())
            .and_then(|entry| entry.marker)
            .unwrap_or(Ok(None))
    }

    pub(crate) fn style(&self, id: u32) -> &BoxStyle {
        &self.walker.styles[id as usize]
    }

    pub(crate) fn buffer(&self) -> &str {
        &self.buffer
    }

    /// Walk on in document order until `node` is entered (before) or left (after).
    fn advance_to(&mut self, node: NodeId, before: bool) {
        if self.done {
            return;
        }
        if !self.started {
            self.started = true;
            let doc = self.walker.doc;
            let root = doc.root();
            self.open.push(Open {
                node: root,
                next: first_flat_child(doc, root),
            });
        }
        let mut is_open = self.open.iter().any(|frame| frame.node == node);
        let mut visited = is_open || self.entries.contains_key(&node.raw());
        while !self.done {
            if before {
                if is_open || visited {
                    return;
                }
            } else if visited && !is_open {
                return;
            }
            match self.step(node) {
                Step::Entered(open) => {
                    visited = true;
                    is_open = open;
                }
                Step::Left => is_open = false,
                Step::Other => {}
            }
        }
    }

    /// Enter the next node or leave the finished one, saying whether it was `node`.
    fn step(&mut self, node: NodeId) -> Step {
        let Some(top) = self.open.last() else {
            self.done = true;
            return Step::Other;
        };
        let (parent, child) = (top.node, top.next);
        if let Some(child) = child {
            let next = sibling_after(self.walker.doc, parent, child);
            if let Some(frame) = self.open.last_mut() {
                frame.next = next;
            }
            self.enter(child);
            let open = self.open.last().is_some_and(|frame| frame.node == child);
            return if child == node {
                Step::Entered(open)
            } else {
                Step::Other
            };
        }
        if self.walker.doc.element(parent).is_some() {
            if !self
                .entries
                .get(&parent.raw())
                .is_some_and(|entry| entry.after.is_some())
            {
                self.take_pseudo(parent, PseudoElement::After);
            }
            self.walker.leave(parent);
        }
        self.open.pop();
        if self.open.is_empty() {
            self.done = true;
        }
        if parent == node {
            Step::Left
        } else {
            Step::Other
        }
    }

    /// Enter `node`: its `::before`, then its children unless it has none to visit.
    fn enter(&mut self, node: NodeId) {
        let doc = self.walker.doc;
        if doc.element(node).is_none() {
            if let Some(next) = first_flat_child(doc, node) {
                self.open.push(Open {
                    node,
                    next: Some(next),
                });
            }
            return;
        }
        let flags = self.walker.enter(node);
        // Only nodes that can have a piece need a place in the table.
        if flags & (HAS_BEFORE | HAS_AFTER | HAS_MARKER_INSIDE) != 0 {
            self.entries.entry(node.raw()).or_default();
        }
        if flags & HAS_NONE != 0 {
            return;
        }
        if flags & HAS_BEFORE != 0
            && !self
                .entries
                .get(&node.raw())
                .is_some_and(|entry| entry.before.is_some())
        {
            self.take_pseudo(node, PseudoElement::Before);
        }
        if flags & HAS_MARKER_INSIDE != 0 {
            self.take_marker(node);
        }
        let is_textarea = doc
            .element(node)
            .is_some_and(|el| &*el.local_name == "textarea");
        let next = if is_textarea {
            None
        } else {
            first_flat_child(doc, node)
        };
        self.open.push(Open { node, next });
    }

    fn take_pseudo(&mut self, node: NodeId, pseudo: PseudoElement) {
        let out = self.walker.pseudo(node, pseudo, &mut self.buffer);
        let Pseudo::Text { text, style } = out.content else {
            return;
        };
        let piece = PieceText {
            start: text.start,
            end: text.end,
            style,
            address: out.address,
            reads_counter: out.reads_counter,
        };
        let entry = self.entries.entry(node.raw()).or_default();
        if pseudo == PseudoElement::Before {
            entry.before = Some(piece);
        } else {
            entry.after = Some(piece);
        }
    }

    fn take_marker(&mut self, node: NodeId) {
        let result = match self.walker.marker(node, &mut self.buffer) {
            Marker::Text {
                text,
                style,
                inside: true,
                ..
            } => Ok(Some(PieceText {
                start: text.start,
                end: text.end,
                style,
                address: usize::MAX - style as usize,
                reads_counter: false,
            })),
            Marker::Image { .. } | Marker::Refuse(_) => Err(()),
            _ => Ok(None),
        };
        self.entries.entry(node.raw()).or_default().marker = Some(result);
    }
}

fn first_flat_child(doc: &Document, node: NodeId) -> Option<NodeId> {
    if !doc.has_shadow_roots() {
        return doc.links(node).and_then(|links| links.first_child());
    }
    let mut first = None;
    for_each_flat_child(doc, node, |child| {
        if first.is_none() {
            first = Some(child);
        }
    });
    first
}

fn sibling_after(doc: &Document, parent: NodeId, node: NodeId) -> Option<NodeId> {
    if !doc.has_shadow_roots() {
        return doc.links(node).and_then(|links| links.next_sibling);
    }
    let mut next = None;
    let mut seen = false;
    for_each_flat_child(doc, parent, |child| {
        if seen && next.is_none() {
            next = Some(child);
        }
        if child == node {
            seen = true;
        }
    });
    next
}

fn is_implicit_list(name: &str) -> bool {
    matches!(name, "ol" | "ul" | "menu" | "dir")
}

#[cold]
#[inline(never)]
fn push_quote(out: &mut String, open: bool, quotes: &Quotes, depth: &mut u32) {
    if !open {
        if *depth == 0 {
            return;
        }
        *depth -= 1;
    }
    let at = *depth;
    if open {
        *depth = depth.saturating_add(1);
    }
    if let Quotes::QuoteList(list) = quotes {
        let pairs = &list.0;
        if let Some(pair) = pairs.get(at as usize).or_else(|| pairs.last()) {
            let quote = if open { &pair.opening } else { &pair.closing };
            out.push_str(quote);
        }
        return;
    }
    let quote = match (open, at.is_multiple_of(2)) {
        (true, true) => "\u{201C}",
        (true, false) => "\u{2018}",
        (false, true) => "\u{201D}",
        (false, false) => "\u{2019}",
    };
    out.push_str(quote);
}

#[inline(never)]
fn marker_text_style(base: &BoxStyle, inside: bool, symbol: Option<ListStyleType>) -> BoxStyle {
    if inside {
        let mut style = base.clone();
        if symbol.is_some() {
            style.white_space = WhiteSpaceMode::Pre;
        }
        style.list_style_type = symbol.unwrap_or(ListStyleType::None);
        return style;
    }
    let mut style = BoxStyle::inherited_for_anonymous(base, DisplayMode::InlineBlock);
    style.position = PositionKind::Absolute;
    style.white_space = WhiteSpaceMode::Pre;
    style.text_align = TextAlign::Start;
    style.text_indent = LengthPct::Px(0.0);
    style.list_style_type = symbol.unwrap_or(ListStyleType::None);
    style
}

#[cold]
#[inline(never)]
fn marker_image_style(base: &BoxStyle, inside: bool) -> BoxStyle {
    let (display, position) = if inside {
        (DisplayMode::InlineBlock, PositionKind::Static)
    } else {
        (DisplayMode::Block, PositionKind::Absolute)
    };
    let mut style = BoxStyle::inherited_for_anonymous(base, display);
    style.position = position;
    let gap = LogicalEdges {
        inline_end: IMAGE_MARKER_GAP,
        ..LogicalEdges::default()
    }
    .to_physical(style.writing_mode, style.direction);
    style.margin = [gap.top, gap.right, gap.bottom, gap.left].map(LengthPctAuto::Px);
    style.list_style_type = ListStyleType::None;
    style
}

/// The text style of generated content, as `Builder::text_style_for` gives it.
pub(super) fn inline_text_style(base: &BoxStyle) -> BoxStyle {
    if base.display == DisplayMode::Inline
        && base.position == crate::style_extract::PositionKind::Static
        && base.float == crate::style_extract::FloatSide::None
    {
        return base.clone();
    }
    let mut cloned = base.clone();
    cloned.display = DisplayMode::Inline;
    cloned.position = crate::style_extract::PositionKind::Static;
    cloned.float = crate::style_extract::FloatSide::None;
    cloned.vertical_align = VerticalAlign::Baseline;
    cloned.rare = None;
    cloned.margin = [LengthPctAuto::Px(0.0); 4];
    cloned.padding = [LengthPct::Px(0.0); 4];
    cloned.border = [0.0; 4];
    cloned.width = LengthPctAuto::Auto;
    cloned.height = LengthPctAuto::Auto;
    cloned.min_width = LengthPctAuto::Auto;
    cloned.min_height = LengthPctAuto::Auto;
    cloned.max_width = LengthPctAuto::Auto;
    cloned.max_height = LengthPctAuto::Auto;
    cloned.aspect_ratio = None;
    cloned.grid_template_columns = GridTrackList::Tracks(Vec::new());
    cloned.grid_template_rows = GridTrackList::Tracks(Vec::new());
    cloned.grid_auto_columns = TrackSize::Auto;
    cloned.grid_auto_rows = TrackSize::Auto;
    cloned.grid_auto_flow_column = false;
    cloned.grid_auto_flow_dense = false;
    cloned.grid_column = (GridLine::Auto, GridLine::Auto);
    cloned.grid_row = (GridLine::Auto, GridLine::Auto);
    cloned
}

#[cold]
#[inline(never)]
fn is_math_container(doc: &Document, node: NodeId) -> bool {
    let Some(el) = doc.element(node) else {
        return false;
    };
    if el.ns != NamespaceId::MathMl
        || matches!(&*el.local_name, "mi" | "mn" | "mo" | "ms" | "mtext")
    {
        return false;
    }
    doc.with_computed_style(node, |cv| {
        let display = *cv.get_box().get_display();
        display == StyloDisplay::Inline || display.inside() == DisplayInside::Math
    })
    .unwrap_or(false)
}
