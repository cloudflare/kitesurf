//! Generated content and pseudo-element boxes.

use smallvec::SmallVec;
use style::properties::LonghandId;
use style::selector_parser::PseudoElement;
use style::values::computed::{Display as StyloDisplay, Quotes};
use style::values::specified::box_::DisplayInside;
use wave_dom::element::NamespaceId;
use wave_dom::NodeId;

use super::markers::symbol_list_style;
use super::replaced_metadata::natural_meta;
use super::style_sync::inline_content_style_of;
use super::{
    counter_ops_from_computed, data_has_generated_pseudo, element_quotes, list_item_set,
    list_item_step, Builder,
};
use crate::box_tree::splice::Counters;
use crate::box_tree::{BoxKind, BoxNode, StyleId, BOX_FLAG_INLINE_CONTENT};
use crate::counters::{format_marker, CounterOp};
use crate::style_extract::{extract_box_style, BoxStyle, ContentPiece, DisplayMode};
use crate::BoxId;

/// One evaluated piece of generated content: text to shape or an image URL.
enum GeneratedContent {
    Text(String),
    Image(String),
}

impl Builder<'_> {
    pub(super) fn has_generated_pseudo(&self, node: NodeId) -> bool {
        if !self.may_have_pseudos {
            return false;
        }
        let Some(data) = self.doc.stylo_data(node) else {
            return false;
        };
        data_has_generated_pseudo(&data.borrow())
    }

    fn pseudo_style(&self, node: NodeId, pseudo: PseudoElement) -> Option<BoxStyle> {
        if !pseudo.is_eager() {
            return None;
        }
        let data = self.doc.stylo_data(node)?.borrow();
        if data.styles.pseudos.is_empty() {
            return None;
        }
        let style = data.styles.pseudos.get(&pseudo)?;
        Some(extract_box_style(style))
    }

    /// A MathML element in its default display lays out only MathML children, so generated text
    /// makes no box there. Token elements such as `<mtext>` hold text and keep theirs.
    fn is_math_container(&self, node: NodeId) -> bool {
        let Some(el) = self.doc.element(node) else {
            return false;
        };
        if el.ns() != NamespaceId::MathMl
            || matches!(
                &**self.doc.tag_name(el),
                "mi" | "mn" | "mo" | "ms" | "mtext"
            )
        {
            return false;
        }
        let Some(data) = self.doc.stylo_data(node) else {
            return false;
        };
        data.borrow().styles.get_primary().is_some_and(|style| {
            let display = *style.get_box().get_display();
            display == StyloDisplay::Inline || display.inside() == DisplayInside::Math
        })
    }

    #[inline(never)]
    pub(super) fn push_pseudo(&mut self, node: NodeId, pseudo: PseudoElement) {
        if !self.may_have_pseudos {
            return;
        }
        // Most elements have no such pseudo; that test costs less than the MathML and skip reads.
        let Some(style) = self.pseudo_style(node, pseudo) else {
            return;
        };
        if self.is_math_container(node)
            || (self.has_auto_skipped && self.tree.skips_auto_children(node))
        {
            return;
        }
        if style.display == DisplayMode::None || style.content_none() {
            return;
        }
        let kind = BoxKind::from_display(style.display);
        if kind.is_none() && style.display != DisplayMode::Contents {
            return;
        }
        self.saw_ruby_text |= style.display == DisplayMode::RubyText;
        let is_list_item = style.display == DisplayMode::ListItem || style.is_inline_list_item();
        let mut ops = self.pseudo_counter_ops(node, pseudo);
        if style.display == DisplayMode::Contents {
            ops.clear();
        }
        let ordinal = if is_list_item {
            self.note_number();
            self.has_loose_items |= self.ordinals.are_loose();
            let step = list_item_step(&ops);
            let fixed = list_item_set(&ops);
            self.ordinals.next_item(Some(node), step, fixed)
        } else {
            0
        };
        let (own, reset) = self.counters_of(&ops);
        self.changed = self.changed.with(own.without(reset));
        self.counters.enter_pseudo(&ops);
        let quotes = self.pseudo_quotes(node, pseudo);
        let content_tree = self
            .counter_styles
            .scope(node, Some(pseudo), LonghandId::Content);
        let Some(runs) = self.eval_content_runs(&style, &quotes, content_tree) else {
            self.counters.exit_pseudo();
            return;
        };
        let content_empty = runs.iter().all(|run| match run {
            GeneratedContent::Text(text) => text.trim().is_empty(),
            GeneratedContent::Image(_) => false,
        });
        let has_content = runs.iter().any(|run| match run {
            GeneratedContent::Text(text) => !text.is_empty(),
            GeneratedContent::Image(_) => true,
        });
        let Some(kind) = kind else {
            if has_content {
                let inherited = BoxStyle::inherited_for_anonymous(&style, DisplayMode::Inline);
                let text_style = self.tree.push_style(inherited);
                self.push_generated_runs_to_stack(&runs, text_style, node, pseudo);
                self.abandon_letter_search();
            }
            self.counters.exit_pseudo();
            return;
        };
        let style_id = self.tree.push_style(style);
        let scope = self.enter_generated_letter_scope(kind, style_id, content_empty);
        let pseudo_box = self.tree.alloc_box(BoxNode::new(kind, None, style_id));
        self.tree.set_pseudo_source(pseudo_box, node, pseudo);
        if is_list_item {
            let marker_style = self.marker_style_for(node, Some(pseudo), style_id);
            let style_data = self.tree.style_by_id(style_id);
            let inside = style_data.list_style_inside()
                || (style_data.is_inline_list_item()
                    && style_data.display != DisplayMode::InlineBlock);
            let symbol = symbol_list_style(&marker_style);
            let text = format_marker(&marker_style, ordinal, &mut self.counter_styles);
            if let Some(marker) = self.alloc_marker_box(
                node,
                style_id,
                None,
                inside,
                text.unwrap_or_default(),
                None,
                symbol,
            ) {
                self.tree.set_pseudo_source(marker, node, pseudo);
                self.tree.append_child(pseudo_box, marker);
            }
        }
        if has_content {
            let text_style = self.text_style_for(style_id);
            self.append_generated_runs(pseudo_box, runs, text_style, style_id, (node, pseudo));
        }
        if kind == BoxKind::Inline
            && (self.tree.style_by_id(style_id).has_inline_edges()
                || self.tree.children(pseudo_box).next().is_some())
        {
            if let Some(box_node) = self.tree.get_mut(pseudo_box) {
                box_node.flags |= BOX_FLAG_INLINE_CONTENT;
            }
        }
        self.counters.exit_pseudo();
        self.child_stack.push(pseudo_box);
        self.leave_letter_scope(scope);
    }

    fn pseudo_counter_ops(&self, node: NodeId, pseudo: PseudoElement) -> Vec<CounterOp> {
        let Some(data) = self.doc.stylo_data(node) else {
            return Vec::new();
        };
        let data = data.borrow();
        let Some(cv) = data.styles.pseudos.get(&pseudo) else {
            return Vec::new();
        };
        counter_ops_from_computed(cv)
    }

    fn pseudo_quotes(&self, node: NodeId, pseudo: PseudoElement) -> Quotes {
        let Some(wrapper) = self.doc.stylo_data(node) else {
            return Quotes::Auto;
        };
        let data = wrapper.borrow();
        let eager = data.styles.pseudos.get(&pseudo);
        let quotes = eager.map(|cv| cv.get_quotes().clone());
        drop(data);
        quotes.unwrap_or_else(|| element_quotes(self.doc, node))
    }

    /// The text of a `content` value, or `None` for `normal`. The names of counter styles in it are
    /// looked up from `scope`, the tree that declares the value.
    pub(super) fn eval_content(
        &mut self,
        style: &BoxStyle,
        quotes: &Quotes,
        scope: NodeId,
    ) -> Option<String> {
        let pieces = style.content_pieces();
        if pieces.is_empty() {
            return style.content_text().map(str::to_string);
        }
        if let [ContentPiece::String(text)] = pieces {
            return Some(text.clone());
        }
        let runs = self.eval_content_runs(style, quotes, scope)?;
        let mut out = String::new();
        for run in runs {
            if let GeneratedContent::Text(text) = run {
                out.push_str(&text);
            }
        }
        Some(out)
    }

    fn eval_content_runs(
        &mut self,
        style: &BoxStyle,
        quotes: &Quotes,
        scope: NodeId,
    ) -> Option<SmallVec<[GeneratedContent; 1]>> {
        let pieces = style.content_pieces();
        if let [ContentPiece::String(value)] = pieces {
            let mut runs = SmallVec::new();
            runs.push(GeneratedContent::Text(value.clone()));
            return Some(runs);
        }
        if pieces.is_empty() {
            let text = style.content_text()?.to_string();
            let mut runs = SmallVec::new();
            runs.push(GeneratedContent::Text(text));
            return Some(runs);
        }
        let mut runs = SmallVec::new();
        let mut text = String::new();
        for piece in pieces {
            self.note_read(piece);
            match piece {
                ContentPiece::String(value) => text.push_str(value),
                ContentPiece::Image(url) => {
                    if !text.is_empty() {
                        runs.push(GeneratedContent::Text(std::mem::take(&mut text)));
                    }
                    runs.push(GeneratedContent::Image(url.clone()));
                }
                ContentPiece::Counter { name, style } => {
                    let value = self.counters.value(name);
                    text.push_str(&self.counter_styles.format(style, scope, value));
                }
                ContentPiece::Counters {
                    name,
                    separator,
                    style,
                } => {
                    let styles = &mut self.counter_styles;
                    let format = |value| styles.format(style, scope, value);
                    text.push_str(&self.counters.format_counters(name, separator, format));
                }
                ContentPiece::OpenQuote => self.push_quote(&mut text, true, quotes),
                ContentPiece::CloseQuote => self.push_quote(&mut text, false, quotes),
                ContentPiece::NoOpenQuote => self.quote_depth = self.quote_depth.saturating_add(1),
                ContentPiece::NoCloseQuote => self.quote_depth = self.quote_depth.saturating_sub(1),
            }
        }
        if !text.is_empty() || runs.is_empty() {
            runs.push(GeneratedContent::Text(text));
        }
        Some(runs)
    }

    /// Put the generated runs on `pseudo_box` in order, with one replaced box per loaded image.
    fn append_generated_runs(
        &mut self,
        pseudo_box: BoxId,
        runs: SmallVec<[GeneratedContent; 1]>,
        text_style: StyleId,
        base_style: StyleId,
        source: (NodeId, PseudoElement),
    ) {
        for run in runs {
            match run {
                GeneratedContent::Text(text) => {
                    if !text.is_empty() {
                        self.append_generated_text(pseudo_box, text, text_style, source);
                    }
                }
                GeneratedContent::Image(url) => {
                    let style = inline_content_style_of(self.tree.style_by_id(base_style));
                    let style = self.tree.push_style(style);
                    if let Some(image) = self.alloc_generated_image(&url, style) {
                        self.tree.append_child(pseudo_box, image);
                    }
                    self.abandon_letter_search();
                }
            }
        }
    }

    fn push_generated_runs_to_stack(
        &mut self,
        runs: &[GeneratedContent],
        text_style: StyleId,
        node: NodeId,
        pseudo: PseudoElement,
    ) {
        let mut text = String::new();
        for run in runs {
            match run {
                GeneratedContent::Text(value) => text.push_str(value),
                GeneratedContent::Image(url) => {
                    if !text.is_empty() {
                        let id = self
                            .tree
                            .alloc_synthetic_text(std::mem::take(&mut text), text_style);
                        self.tree.set_pseudo_source(id, node, pseudo);
                        self.child_stack.push(id);
                    }
                    if let Some(image) = self.alloc_generated_image(url, text_style) {
                        self.child_stack.push(image);
                    }
                }
            }
        }
        if !text.is_empty() {
            let id = self.tree.alloc_synthetic_text(text, text_style);
            self.tree.set_pseudo_source(id, node, pseudo);
            self.child_stack.push(id);
        }
    }

    /// A replaced box for one loaded `content: url()` image, with its natural size.
    fn alloc_generated_image(&mut self, url: &str, style: StyleId) -> Option<BoxId> {
        let natural = self.doc.content_image_size(url)?;
        let has_natural_size = natural.width.is_some() && natural.height.is_some();
        let meta = natural_meta(
            natural.width,
            natural.height,
            natural.aspect_ratio,
            has_natural_size,
        );
        let id = self.alloc_replaced_box(None, style, meta, 0);
        self.tree.set_content_image_url(id, url.to_string());
        Some(id)
    }

    /// Note what a piece of text depends on. Every quote changes how deep the next one is, and
    /// only `counters()` shows the counters around the innermost one.
    fn note_read(&mut self, piece: &ContentPiece) {
        let counters = self.tree.counters_mut();
        match piece {
            ContentPiece::String(_) | ContentPiece::Image(_) => {}
            ContentPiece::Counter { name, .. } => {
                counters.note_read(name);
                self.reads_outside |= !self.counters.is_own(name);
            }
            ContentPiece::Counters { name, .. } => {
                counters.note_read(name);
                self.reads_outside = true;
            }
            ContentPiece::OpenQuote
            | ContentPiece::CloseQuote
            | ContentPiece::NoOpenQuote
            | ContentPiece::NoCloseQuote => {
                counters.note_quotes_read();
                self.changed = self.changed.with(Counters::QUOTES);
                self.reads_outside = true;
            }
        }
    }

    fn push_quote(&mut self, out: &mut String, open: bool, quotes: &Quotes) {
        if !open {
            if self.quote_depth == 0 {
                return;
            }
            self.quote_depth -= 1;
        }
        let depth = self.quote_depth;
        if open {
            self.quote_depth = self.quote_depth.saturating_add(1);
        }
        if let Quotes::QuoteList(list) = quotes {
            let pairs = &list.0;
            if let Some(pair) = pairs.get(depth as usize).or_else(|| pairs.last()) {
                let quote = if open { &pair.opening } else { &pair.closing };
                out.push_str(quote);
            }
            return;
        }
        let quote = match (open, depth.is_multiple_of(2)) {
            (true, true) => "\u{201C}",
            (true, false) => "\u{2018}",
            (false, true) => "\u{201D}",
            (false, false) => "\u{2019}",
        };
        out.push_str(quote);
    }
}
