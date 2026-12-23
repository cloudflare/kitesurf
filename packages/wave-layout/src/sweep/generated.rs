// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Generated text and markers from the DOM and styles, without boxes. The walker is told
//! `enter` and `leave` in document order and evaluates counters and quotes into a buffer that
//! the caller owns.

use style::properties::LonghandId;
use style::selector_parser::PseudoElement;
use style::values::computed::{Display as StyloDisplay, Quotes};
use style::values::specified::box_::DisplayInside;
use wave_dom::element::NamespaceId;
use wave_dom::{Document, NodeId};

use crate::box_builder::ordinals::ListOrdinals;
use crate::box_builder::{
    counter_ops_from_computed, implicit_list_op, inline_counter_ops, list_start,
    partition_counter_ops, PRESCAN_BUDGET,
};
use crate::box_tree::BoxKind;
use crate::counters::{AuthorCounterStyles, CounterOp, CounterResolver};
use crate::style_extract::{
    extract_box_style, BoxStyle, ContentPiece, DisplayMode, GridLine, GridTrackList, LengthPct,
    LengthPctAuto, TrackSize, VerticalAlign,
};

/// The element has a `::before` style.
pub(crate) const HAS_BEFORE: u8 = 1;
/// The element has an `::after` style.
pub(crate) const HAS_AFTER: u8 = 2;
/// The element is a list item and has a marker.
pub(crate) const HAS_MARKER: u8 = 4;

/// Why the walker refused a generated item.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Refusal {
    ContentImage,
}

impl Refusal {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::ContentImage => "contentImage",
        }
    }
}

pub(crate) const REFUSALS: [Refusal; 1] = [Refusal::ContentImage];

/// A byte range in the caller's buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Text {
    pub(crate) start: u32,
    pub(crate) end: u32,
}

impl Text {
    pub(crate) fn slice<'a>(self, buffer: &'a str) -> &'a str {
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

/// The walker and the state that a stopped sweep needs to go on.
pub(crate) struct Walker<'a> {
    doc: &'a Document,
    counters: CounterResolver,
    ordinals: ListOrdinals,
    author: AuthorCounterStyles<'a>,
    budget: usize,
    quote_depth: u32,
    styles: Vec<BoxStyle>,
}

impl<'a> Walker<'a> {
    pub(crate) fn new(doc: &'a Document) -> Self {
        Self {
            doc,
            counters: CounterResolver::new(),
            ordinals: ListOrdinals::default(),
            author: AuthorCounterStyles::new(doc),
            budget: PRESCAN_BUDGET,
            quote_depth: 0,
            styles: Vec::new(),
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

    /// Enter an element in document order. The returned flags say what it can generate.
    pub(crate) fn enter(&mut self, node: NodeId) -> u8 {
        let Some(el) = self.doc.element(node) else {
            self.counters.enter_element(node, &[], false, false);
            return 0;
        };
        let (mut flags, display, has_ops) = {
            let data = el.stylo_data.borrow();
            let pseudos = &data.styles.pseudos;
            let mut flags = 0;
            if pseudos.get(&PseudoElement::Before).is_some() {
                flags |= HAS_BEFORE;
            }
            if pseudos.get(&PseudoElement::After).is_some() {
                flags |= HAS_AFTER;
            }
            match data.styles.get_primary() {
                None => (flags, None, false),
                Some(cv) => {
                    let display = *cv.get_box().get_display();
                    let c = cv.get_counters();
                    let has_ops = !c.counter_reset.is_empty()
                        || !c.counter_increment.is_empty()
                        || !c.counter_set.is_empty();
                    (flags, Some(display), has_ops)
                }
            }
        };
        let Some(display) = display else {
            self.counters.enter_element(node, &[], false, false);
            return flags;
        };
        if matches!(display, StyloDisplay::None) {
            self.counters.enter_element(node, &[], false, false);
            return 0;
        }
        let is_list_item = display.is_list_item();
        let is_contents = matches!(display, StyloDisplay::Contents);
        let name: &str = &el.local_name;
        let is_implicit_list = matches!(name, "ol" | "ul" | "menu" | "dir");
        if !has_ops && !is_implicit_list && !is_list_item && !is_contents && flags == 0 {
            self.counters.enter_element(node, &[], false, false);
            return 0;
        }
        let ops = self.element_ops(node, name, has_ops);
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
        if is_list_item {
            flags |= HAS_MARKER;
        }
        flags
    }

    fn element_ops(&self, node: NodeId, name: &str, has_ops: bool) -> Vec<CounterOp> {
        let implicit_list = matches!(name, "ol" | "ul" | "menu" | "dir");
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

    /// Leave an element after all of its children and its `::after`.
    pub(crate) fn leave(&mut self, node: NodeId) {
        self.counters.exit_element(node);
        self.ordinals.exit(node);
    }

    /// The text and style of `::before` or `::after` of `node`.
    pub(crate) fn pseudo(
        &mut self,
        node: NodeId,
        pseudo: PseudoElement,
        out: &mut String,
    ) -> Pseudo {
        if !pseudo.is_eager() || is_math_container(self.doc, node) {
            return Pseudo::Nothing;
        }
        let Some(computed) = self.doc.probe_pseudo_style(node, pseudo) else {
            return Pseudo::Nothing;
        };
        let style = extract_box_style(&computed);
        if style.display == DisplayMode::None || style.content_none() {
            return Pseudo::Nothing;
        }
        let kind = BoxKind::from_display(style.display);
        if kind.is_none() && style.display != DisplayMode::Contents {
            return Pseudo::Nothing;
        }
        let ops = counter_ops_from_computed(&computed);
        self.counters.enter_pseudo(&ops);
        let quotes = computed.get_quotes().clone();
        let scope = self.author.scope(node, Some(pseudo), LonghandId::Content);
        if style.content_image() {
            self.counters.exit_pseudo();
            return Pseudo::Refuse(Refusal::ContentImage);
        }
        let start = out.len();
        let has_content = self.eval_content(&style, &quotes, scope, out);
        let text = Text {
            start: start as u32,
            end: out.len() as u32,
        };
        let result = if !has_content || text.start == text.end {
            Pseudo::Nothing
        } else if kind.is_none() {
            let anonymous = BoxStyle::inherited_for_anonymous(&style, DisplayMode::Inline);
            Pseudo::Text {
                text,
                style: self.push_style(anonymous),
            }
        } else {
            let text_style = inline_text_style(&style);
            Pseudo::Text {
                text,
                style: self.push_style(text_style),
            }
        };
        self.counters.exit_pseudo();
        result
    }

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
            ..
        } = self;
        match piece {
            ContentPiece::String(value) => out.push_str(value),
            ContentPiece::Counter { name, style } => {
                let value = counters.value(name);
                out.push_str(&author.format(style, scope, value));
            }
            ContentPiece::Counters {
                name,
                separator,
                style,
            } => {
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

/// The text style of generated content, as `Builder::text_style_for` gives it.
fn inline_text_style(base: &BoxStyle) -> BoxStyle {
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
