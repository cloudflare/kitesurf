// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS box tree construction from the DOM flat tree.

use std::sync::Arc;

use style::properties::ComputedValues;
use style::selector_parser::PseudoElement;
use style::values::computed::{Display as StyloDisplay, Quotes};
use crate::counters::{format_marker, AuthorCounterStyles, CounterOp, CounterResolver};
use wave_dom::element::{ElementData, ReplacedData};
use wave_dom::flat_tree::{flat_parent, for_each_flat_child, light_children};
use wave_dom::{Document, NodeId, NodeKind};
use wave_text::bidi_segment::WhiteSpaceMode;
use wave_text::fonts::FontRegistry;
use markup5ever::{local_name, LocalName};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::box_tree::splice::Counters;
use crate::box_tree::{
    is_inline_level_box, BoxKind, BoxMetadata, BoxNode, BoxTree, StyleId,
    BOX_FLAG_INLINE_DOM_DIRECT, BOX_FLAG_PLACEHOLDER_LINE,
};
use crate::style_extract::{
    layout_length, BoxSizing, BoxStyle, DisplayMode, FloatSide, LengthPct, LengthPctAuto,
    OverflowMode, PositionKind, FLAG_HAS_CONTAIN_CB, FLAG_HAS_INLINE_SIZE_CONTAINMENT,
    FLAG_HAS_SIZE_CONTAINMENT, FLAG_SKIPS_CONTENTS,
};
use crate::{BoxId, DenseBits};

mod base_select;
mod children;
#[cfg(test)]
mod deep_nesting;
mod fieldset;
mod first_letter;
mod inline_split;
pub(crate) mod ordinals;
mod ruby;
mod style_sync;
pub(crate) mod markers;
mod generated_content;
mod replaced_metadata;
mod table_fixup;
mod anonymous;

const MAX_TABLE_SPAN: i64 = 1000;
const MAX_ROWSPAN: i64 = 65534;
const CHECKBOX_SIZE: (f32, f32) = (13.0, 13.0);
const RANGE_WIDTH: f32 = 129.0;
const RANGE_HEIGHT: f32 = 16.0;
const SELECT_SIZE: (f32, f32) = (120.0, 21.0);
const BUTTON_SIZE: (f32, f32) = (60.0, 21.0);
const COLOR_SIZE: (f32, f32) = (50.0, 27.0);
pub(crate) const IMAGE_MARKER_GAP: f32 = 7.0; // Between the image and the text, inside and outside.

pub(crate) use children::{build_children, number_before_first, NewChildren};
pub(crate) use ordinals::list_around;
pub use style_sync::{form_control_metadata_changed, sync_dirty_styles};
pub(crate) use style_sync::{
    apply_native_control_style, button_align_content, element_box_style, inline_text_style_id,
};
use style_sync::{add_element_style, inline_content_style_of};
pub(crate) use replaced_metadata::{is_checkable, populate_replaced_metadata};
use replaced_metadata::{listbox_row_height, natural_meta, parse_html_integer};

/// Build a CSS box tree for `doc`, applying CSS anonymous box fixups.
pub fn build_box_tree(doc: &Document) -> BoxTree {
    build_box_tree_with_fonts(doc, None)
}

/// Build a CSS box tree using `fonts` for form control intrinsic sizes.
#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub fn build_box_tree_with_fonts(doc: &Document, fonts: Option<&FontRegistry>) -> BoxTree {
    build_box_tree_with_skips(
        doc,
        fonts,
        &FxHashSet::default(),
        &FxHashMap::default(),
        &FxHashSet::default(),
        &FxHashSet::default(),
    )
}

/// Build a CSS box tree, skipping the contents of the `auto` elements in `auto_skipped`. The
/// elements in `auto_materialized` keep their children, which a geometry read measured. Closed
/// `<details>` content is built only for the elements in `details_opened`.
#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub fn build_box_tree_with_skips(
    doc: &Document,
    fonts: Option<&FontRegistry>,
    auto_skipped: &FxHashSet<NodeId>,
    auto_sizes: &FxHashMap<NodeId, (f32, f32)>,
    auto_materialized: &FxHashSet<NodeId>,
    details_opened: &FxHashSet<NodeId>,
) -> BoxTree {
    #[cfg(test)]
    TREE_BUILDS.with(|count| count.set(count.get() + 1));
    let mut tree = BoxTree::new();
    tree.set_auto_skipped(auto_skipped.clone());
    tree.set_auto_materialized(auto_materialized.clone());
    tree.set_auto_sizes(auto_sizes.clone());
    tree.details_opened = details_opened.clone();
    let root_style = tree.push_style(BoxStyle {
        display: DisplayMode::Block,
        ..BoxStyle::default()
    });
    let mut builder = Builder::new(doc, fonts, tree);
    let root_kind = BoxKind::AnonymousBlock;
    let mark = builder.child_stack.len();
    builder.build_children(doc.root(), root_style, root_kind);
    builder.normalize_children(root_kind, mark, root_style);
    let end = builder.child_stack.len();
    if end == mark + 1 {
        let only = builder.child_stack[mark];
        let is_html = builder
            .tree
            .get(only)
            .and_then(|node| node.node_id)
            .and_then(|node_id| doc.element(node_id))
            .is_some_and(|el| &**doc.tag_name(el) == "html");
        if is_html {
            if let Some(node) = builder.tree.get_mut(only) {
                node.parent = None;
            }
            builder.child_stack.truncate(mark);
            builder.tree.set_root(only);
            builder.tree.clear_computed_style_cache();
            return builder.tree;
        }
    }
    let root = builder
        .tree
        .alloc_box(BoxNode::new(root_kind, None, root_style));
    builder
        .tree
        .append_children(root, builder.child_stack[mark..end].iter().copied());
    builder.child_stack.truncate(mark);
    builder.tree.set_root(root);
    builder.tree.clear_computed_style_cache();
    builder.tree
}

#[cfg(test)]
thread_local! {
    pub(crate) static TREE_BUILDS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

struct Builder<'a> {
    doc: &'a Document,
    fonts: Option<&'a FontRegistry>,
    tree: BoxTree,
    counter_styles: AuthorCounterStyles<'a>,
    display_override_cache: FxHashMap<(StyleId, DisplayMode), StyleId>,
    alt_text_style_cache: FxHashMap<(StyleId, AltBox), StyleId>,
    alt_icon_style_cache: FxHashMap<StyleId, StyleId>,
    saw_ruby_text: bool,
    anonymous_style_cache: FxHashMap<(StyleId, DisplayMode), StyleId>,
    default_display_cache: FxHashMap<DisplayMode, StyleId>,
    child_stack: Vec<BoxId>,
    /// Inline run bounds of `wrap_runs`, kept to reuse its capacity across calls.
    run_scratch: Vec<(usize, usize)>,
    counters: CounterResolver,
    ordinals: ordinals::ListOrdinals,
    current_ordinal: i32,
    quote_depth: u32,
    first_letter: first_letter::FirstLetterState,
    inline_split: inline_split::InlineSplitState,
    has_first_line: bool,
    /// Whether the document has any `::before` or `::after` rule to look for.
    may_have_pseudos: bool,
    /// Whether any `content-visibility: auto` element skips its children.
    has_auto_skipped: bool,
    /// Nodes with something below them that is not inline, so that no walk visits them again.
    impure_inline: DenseBits,
    /// Whether the current walk stopped at its depth limit, which says nothing about the nodes.
    inline_walk_depth_capped: bool,
    /// The legend of the fieldset whose children are being built.
    legend: Option<NodeId>,
    has_loose_items: bool,
    has_loose_numbers: bool,
    /// Counters that the elements so far change for those outside of the parent, which has not
    /// ended yet.
    changed: Counters,
    reads_outside: bool, // Text shows a counter that starts in front of the elements built here.
}

/// What the box builder reads from an element's computed style, once per element.
#[derive(Clone, Copy)]
struct ElementStyle {
    id: StyleId,
    display: Option<StyloDisplay>,
    has_counters: bool,
}

#[derive(Default)]
struct ElementCounterState {
    ops: Vec<CounterOp>,
    is_list_item: bool,
    is_contents: bool,
    ordinal: Option<i32>,
}

impl<'a> Builder<'a> {
    fn new(doc: &'a Document, fonts: Option<&'a FontRegistry>, tree: BoxTree) -> Self {
        let may_have_pseudos = doc.may_have_pseudo_rules(&PseudoElement::Before)
            || doc.may_have_pseudo_rules(&PseudoElement::After);
        let has_auto_skipped = !tree.auto_skipped().is_empty();
        Self {
            doc,
            fonts,
            tree,
            counter_styles: AuthorCounterStyles::new(doc),
            display_override_cache: FxHashMap::default(),
            alt_text_style_cache: FxHashMap::default(),
            alt_icon_style_cache: FxHashMap::default(),
            saw_ruby_text: false,
            anonymous_style_cache: FxHashMap::default(),
            default_display_cache: FxHashMap::default(),
            child_stack: Vec::new(),
            run_scratch: Vec::new(),
            counters: CounterResolver::new(),
            ordinals: ordinals::ListOrdinals::default(),
            current_ordinal: 0,
            quote_depth: 0,
            first_letter: first_letter::FirstLetterState::new(doc),
            inline_split: inline_split::InlineSplitState::default(),
            has_first_line: doc.may_have_pseudo_rules(&PseudoElement::FirstLine),
            may_have_pseudos,
            has_auto_skipped,
            impure_inline: DenseBits::default(),
            inline_walk_depth_capped: false,
            legend: None,
            has_loose_items: false,
            has_loose_numbers: false,
            changed: Counters::default(),
            reads_outside: false,
        }
    }
}

impl Builder<'_> {
    #[inline(never)]
    fn text_style_for(&mut self, base: StyleId) -> StyleId {
        let s = self.tree.style_by_id(base);
        if s.display == DisplayMode::Inline
            && s.position == PositionKind::Static
            && s.float == FloatSide::None
        {
            return base;
        }
        if let Some(&cached) = self
            .display_override_cache
            .get(&(base, DisplayMode::Inline))
        {
            return cached;
        }
        let style = inline_content_style_of(self.tree.style_by_id(base));
        let id = self.tree.push_style(style);
        self.display_override_cache
            .insert((base, DisplayMode::Inline), id);
        id
    }

    fn build_node(&mut self, node: NodeId, style: StyleId, kind: BoxKind) {
        // A page that scripts build can be deeper than one from the parser.
        if crate::fc::stack_is_low() {
            return;
        }
        let Some(node_kind) = self.doc.links(node).map(|links| links.kind) else {
            return;
        };
        match node_kind {
            NodeKind::Element => {
                let el = self.doc.element(node);
                let info = el.map(|el| self.element_style(node, el));
                let mut state = match (el, info) {
                    (Some(el), Some(info)) => self.element_counter_ops(node, el, info),
                    _ => ElementCounterState::default(),
                };
                if state.is_list_item {
                    self.has_loose_items |= self.ordinals.are_loose();
                    let step = list_item_step(&state.ops);
                    let fixed = list_item_fixed(self.doc, node, &state.ops);
                    state.ordinal = Some(self.ordinals.next_item(
                        flat_parent(self.doc, node),
                        step,
                        fixed,
                    ));
                }
                let is_list = el.is_some_and(|el| ordinals::is_list(self.doc, el))
                    && element_display(self.doc, node).is_some_and(|(is_none, _)| !is_none);
                if is_list {
                    let (before_first, reversed) = list_start(self.doc, node);
                    self.ordinals.enter_list(node, before_first, reversed);
                }
                let increments_list_item = state.is_list_item
                    && el.is_some_and(|el| el.ns().is_html() && &**self.doc.tag_name(el) == "li")
                    && !state.ops.iter().any(
                        |op| matches!(op, CounterOp::Reset { name, .. } if name == "list-item"),
                    );
                self.counters.enter_element(
                    node,
                    &state.ops,
                    increments_list_item,
                    state.is_contents,
                );
                self.current_ordinal = state.ordinal.unwrap_or(0);
                let first = self.child_stack.len();
                let before = std::mem::take(&mut self.changed);
                self.build_element(node, kind, info.map(|info| info.id));
                self.counters.exit_element(node);
                self.ordinals.exit(node);
                self.note_counters(node, &state, first, before);
            }
            NodeKind::Text => self.build_text(node, style, kind),
            NodeKind::Document | NodeKind::ShadowRoot => self.build_children(node, style, kind),
            NodeKind::Comment | NodeKind::DocumentType | NodeKind::ProcessingInstruction => {}
        }
    }

    /// Note what an element changed for the boxes after it, by its box. A counter that it resets is
    /// gone when its parent ends, with all changes to it.
    #[inline(never)]
    fn note_counters(
        &mut self,
        node: NodeId,
        state: &ElementCounterState,
        first: usize,
        before: Counters,
    ) {
        let list = self.ordinals.list().filter(|_| state.is_list_item);
        if let Some((list, number)) = list {
            self.tree.counters_mut().note_item(node, list, number);
        }
        let (own, reset) = self.counters_of(&state.ops);
        let changed = self.changed.with(own);
        let own_box = match self.child_stack.get(first..) {
            Some(&[id]) => Some(id),
            _ => None,
        };
        self.tree.counters_mut().note_change(own_box, changed);
        // An element without a box is on one level with its children in the scopes of counters.
        // So what they change can get out of it, whatever it resets.
        let mut left = changed;
        if state.is_list_item {
            left = left.with(self.tree.counters_mut().of_items());
        }
        if !state.is_contents {
            left = left.without(reset);
        }
        self.changed = before.with(left);
    }

    /// The counters in `ops`, and those of them that get a reset. Changes to the latter end with
    /// the parent, as a reset makes a new counter.
    fn counters_of(&mut self, ops: &[CounterOp]) -> (Counters, Counters) {
        let (mut all, mut reset) = (Counters::default(), Counters::default());
        for op in ops {
            let counter = self.tree.counters_mut().of_name(op.name());
            all = all.with(counter);
            if matches!(op, CounterOp::Reset { .. }) {
                reset = reset.with(counter);
            }
        }
        (all, reset)
    }

    /// Put the children from `mark` on in a block. Out of line to keep the recursive frames small.
    #[inline(never)]
    fn wrap_children(&mut self, mark: usize, style: StyleId) {
        let parent = self.tree.style_by_id(style);
        let block = BoxStyle::inherited_for_anonymous(parent, DisplayMode::Block);
        let block = self.tree.push_style(block);
        let node = BoxNode::new(BoxKind::Block, None, block);
        let wrapper = self.tree.alloc_box(node);
        self.tree
            .append_children(wrapper, self.child_stack.drain(mark..));
        self.child_stack.push(wrapper);
    }

    /// The style of a `<wbr>`, which is only a chance to break, whatever its own style says.
    #[inline(never)]
    fn break_chance_style(&mut self, style: StyleId) -> StyleId {
        let own = self.tree.style_by_id(style);
        let is_plain = own.display == DisplayMode::Inline
            && own.position == PositionKind::Static
            && own.float == FloatSide::None;
        if is_plain {
            return style;
        }
        let mut plain = own.clone();
        plain.display = DisplayMode::Inline;
        plain.position = PositionKind::Static;
        plain.float = FloatSide::None;
        let text_box = plain.text_box().without_trim();
        plain.set_text_box(text_box);
        self.tree.push_style(plain)
    }

    #[inline(never)]
    fn build_children(&mut self, node: NodeId, style: StyleId, kind: BoxKind) {
        // An offscreen `content-visibility: auto` container builds no child boxes; layout reads
        // its remembered size until it scrolls into the band or a geometry read measures it.
        if self.has_auto_skipped && self.tree.skips_auto_children(node) {
            return;
        }
        let doc = self.doc;
        let el = doc.element(node);
        if el.is_some_and(|el| shows_no_children(doc, el)) {
            return;
        }
        if el.is_some_and(|el| el.ns().is_html() && *doc.tag_name(el) == local_name!("details")) {
            self.build_details_children(node, style, kind);
            return;
        }
        if el.is_some_and(|el| el.ns().is_html() && &**doc.tag_name(el) == "optgroup") {
            self.push_optgroup_label(node, style);
        }
        if self.push_alt_text(node, style) || self.push_base_select(node, style, kind) {
            return;
        }
        for_each_flat_child(doc, node, |child| {
            self.build_node(child, style, kind);
        });
    }

    /// The children of a `<details>`: its summary and the content that follows it.
    #[cold]
    #[inline(never)]
    fn build_details_children(&mut self, node: NodeId, style: StyleId, kind: BoxKind) {
        let doc = self.doc;
        let summary = light_children(doc, node).find(|&child| {
            doc.element(child)
                .is_some_and(|c| c.ns().is_html() && *doc.tag_name(c) == local_name!("summary"))
        });
        if let Some(summary) = summary {
            self.build_node(summary, style, kind);
        } else {
            self.push_default_summary(node, style);
        }
        if is_closed_details(doc, node) {
            if !light_children(doc, node).any(|child| Some(child) != summary) {
                return;
            }
            if !self.tree.details_opened.contains(&node) {
                self.tree.skipped_details = true;
                self.skip_children(self.child_stack.len(), style);
                return;
            }
            let mark = self.child_stack.len();
            for child in light_children(doc, node).filter(|&child| Some(child) != summary) {
                self.build_node(child, style, kind);
            }
            if self.child_stack.len() > mark {
                self.skip_children(mark, style);
            }
            return;
        }
        let mark = self.child_stack.len();
        for_each_flat_child(doc, node, |child| {
            if Some(child) == summary {
                return;
            }
            self.build_node(child, style, kind);
        });
        // The content of the element is one item of a flex or grid container.
        if matches!(kind, BoxKind::Flex | BoxKind::Grid) && self.child_stack.len() > mark {
            self.wrap_children(mark, style);
        }
    }

    /// The line of a `<details>` without a `<summary>`: a marker and the label the UA supplies.
    #[inline(never)]
    fn push_default_summary(&mut self, node: NodeId, style: StyleId) {
        let marker_style = self.marker_style_for(node, None, style);
        let text = format_marker(&marker_style, 1, &mut self.counter_styles)
            .unwrap_or_else(|| " ".to_owned());
        let text_style = self.text_style_for(style);
        for text in [text, "Details".to_owned()] {
            let part = self.tree.alloc_synthetic_text(text, text_style);
            self.tree
                .set_pseudo_source(part, node, PseudoElement::Marker);
            self.child_stack.push(part);
        }
    }

    /// Put the children from `mark` on in a block that skips its contents.
    #[inline(never)]
    fn skip_children(&mut self, mark: usize, style: StyleId) {
        let parent = self.tree.style_by_id(style);
        let mut hidden = BoxStyle::inherited_for_anonymous(parent, DisplayMode::Block);
        hidden.flags |= FLAG_HAS_SIZE_CONTAINMENT
            | FLAG_HAS_INLINE_SIZE_CONTAINMENT
            | FLAG_HAS_CONTAIN_CB
            | FLAG_SKIPS_CONTENTS;
        let hidden = self.tree.push_style(hidden);
        let node = BoxNode::new(BoxKind::Block, None, hidden);
        let wrapper = self.tree.alloc_box(node);
        self.tree
            .append_children(wrapper, self.child_stack.drain(mark..));
        self.child_stack.push(wrapper);
    }

    /// Push the text that stands for an image without a picture. False when there is none.
    #[inline(never)]
    fn push_alt_text(&mut self, node: NodeId, style: StyleId) -> bool {
        let doc = self.doc;
        let Some(el) = doc.element(node) else {
            return false;
        };
        let has_sizes = has_both_sizes(self.tree.style_by_id(style));
        let is_sized_icon = has_sizes && shows_no_text(doc, node, el);
        if !is_sized_icon && !shows_alt_text(doc, node, el) {
            return false;
        }
        let text = image_alt_text(doc, node).map(str::to_owned);
        if &**doc.tag_name(el) == "input" {
            self.push_image_input_label(node, text.unwrap_or_default(), style);
            return true;
        }
        let keeps_size = has_sizes && (is_sized_icon || lacks_alt_or_quirks(doc, node));
        let mark = self.child_stack.len();
        let icon_style = self.alt_icon_style(style);
        let meta = natural_meta(Some(16.0), Some(16.0), None, true);
        let icon = self.alloc_replaced_box(None, icon_style, meta, 0);
        self.child_stack.push(icon);
        if let Some(text) = text {
            let text_style = self.text_style_for(style);
            let text = self.tree.alloc_synthetic_text(text, text_style);
            self.child_stack.push(text);
        }
        if keeps_size {
            self.wrap_alt_text(mark, style);
        }
        true
    }

    /// Put the icon and the text in a clipped box as large as the image, with 2px sides. A height
    /// from the ratio is none that a percentage can use, so the box is as high as its content.
    #[inline(never)]
    fn wrap_alt_text(&mut self, mark: usize, style: StyleId) {
        let parent = self.tree.style_by_id(style);
        let mut frame = filled_label_style(parent);
        frame.display = DisplayMode::Block;
        if parent.height.is_auto() {
            frame.height = LengthPctAuto::Auto;
        }
        frame.set_padding([LengthPct::Px(2.0); 4]);
        let frame = self.tree.push_style(frame);
        let frame = self
            .tree
            .alloc_box(BoxNode::new(BoxKind::Block, None, frame));
        self.tree
            .append_children(frame, self.child_stack.drain(mark..));
        self.child_stack.push(frame);
    }

    /// The label of an image button without a picture has a fixed room of 8px on both sides. With
    /// a width and a height, a button without `alt` shows it in a clipped box as large as itself.
    #[inline(never)]
    fn push_image_input_label(&mut self, node: NodeId, text: String, style: StyleId) {
        let parent = self.tree.style_by_id(style);
        let is_sized = matches!(
            (parent.width, parent.height),
            (LengthPctAuto::Px(_), LengthPctAuto::Px(_))
        );
        let no_alt = self.doc.attr(node, &local_name!("alt")).is_none();
        let fills = is_sized && (no_alt || self.doc.is_quirks_mode());
        let (kind, mut label) = if fills {
            (BoxKind::InlineBlock, filled_label_style(parent))
        } else {
            let label = BoxStyle::inherited_for_anonymous(parent, DisplayMode::Inline);
            (BoxKind::Inline, label)
        };
        label.set_padding([
            LengthPct::Px(0.0),
            LengthPct::Px(8.0),
            LengthPct::Px(0.0),
            LengthPct::Px(8.0),
        ]);
        let label_style = self.tree.push_style(label);
        let text_style = self.text_style_for(style);
        let text = self.tree.alloc_synthetic_text(text, text_style);
        let label = self.tree.alloc_box(BoxNode::new(kind, None, label_style));
        self.tree.append_child(label, text);
        self.child_stack.push(label);
    }

    /// An `<optgroup>` always shows a bold label row above its options, even with no label.
    #[inline(never)]
    fn push_optgroup_label(&mut self, node: NodeId, style: StyleId) {
        let label = self.doc.attr(node, &local_name!("label")).unwrap_or("");
        let parent = self.tree.style_by_id(style);
        let mut label_style = BoxStyle::inherited_for_anonymous(parent, DisplayMode::Block);
        label_style.font_weight = 700.0;
        label_style.line_height = None;
        label_style.set_min_height(LengthPctAuto::Px(layout_length(parent.font_size * 1.2)));
        label_style.set_padding([
            LengthPct::Px(0.0),
            LengthPct::Px(2.0),
            LengthPct::Px(1.0),
            LengthPct::Px(2.0),
        ]);
        let style_id = self.tree.push_style(label_style);
        let block = self
            .tree
            .alloc_box(BoxNode::new(BoxKind::Block, None, style_id));
        if !label.is_empty() {
            let text_style = self.text_style_for(style_id);
            let text = self
                .tree
                .alloc_synthetic_text(label.to_string(), text_style);
            self.tree.append_child(block, text);
        }
        self.child_stack.push(block);
    }

    fn is_ruby_container(&self, style: StyleId) -> bool {
        matches!(
            self.tree.style_by_id(style).display,
            DisplayMode::Ruby | DisplayMode::BlockRuby
        )
    }

    #[inline(never)]
    fn element_counter_ops(
        &mut self,
        node: NodeId,
        el: &ElementData,
        info: ElementStyle,
    ) -> ElementCounterState {
        let implicit_list = matches!(&**self.doc.tag_name(el), "ol" | "ul" | "menu" | "dir");
        let Some(display) = info.display else {
            return self.element_counter_ops_slow(node, el);
        };
        if matches!(display, StyloDisplay::None) {
            return ElementCounterState::default();
        }
        let is_special = display.is_list_item()
            || matches!(
                display,
                StyloDisplay::Contents
                    | StyloDisplay::RubyBase
                    | StyloDisplay::RubyBaseContainer
                    | StyloDisplay::RubyTextContainer
            )
            || implicit_list;
        if is_special || info.has_counters {
            return self.element_counter_ops_slow(node, el);
        }
        ElementCounterState::default()
    }

    /// The counter state of an element with counters, a list item, contents or an implicit list.
    #[cold]
    #[inline(never)]
    fn element_counter_ops_slow(&mut self, node: NodeId, el: &ElementData) -> ElementCounterState {
        let doc = self.doc;
        let sid = self.element_style(node, el).id;
        let (display, is_list_item, is_contents) = {
            let style = self.tree.style_by_id(sid);
            let display = style.display;
            (
                display,
                display == DisplayMode::ListItem || style.is_inline_list_item(),
                display == DisplayMode::Contents,
            )
        };
        // An element without a box has no effect on counters.
        if display == DisplayMode::None || is_contents {
            return ElementCounterState {
                is_contents,
                ..ElementCounterState::default()
            };
        }
        let (mut resets, increments, sets) = partition_counter_ops(style_counter_ops(doc, node));
        let is_list_item_reset =
            |op: &CounterOp| matches!(op, CounterOp::Reset { name, .. } if name == "list-item");
        let resets_list_item = resets.iter().any(is_list_item_reset);
        // A computed reset to 0 can come from the UA sheet, so ask the attribute who wrote it.
        let inline_resets_list_item =
            resets_list_item && inline_counter_ops(doc, node).iter().any(is_list_item_reset);
        let author_list_item_reset = resets.iter().any(|op| {
            matches!(op, CounterOp::Reset { name, value, reversed }
                if name == "list-item" && (*reversed || *value != 0))
        }) || inline_resets_list_item;
        let author_replaced = !resets.is_empty() && !resets_list_item;
        let name: &str = doc.tag_name(el);
        let reversed_list = name == "ol" && doc.attr(node, &LocalName::from("reversed")).is_some();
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
        let implicit_list = matches!(name, "ol" | "ul" | "menu" | "dir");
        if implicit_list && !author_list_item_reset && !author_replaced {
            ops.push(implicit_list_op(doc, node, name));
        }
        ops.extend(increments);
        ops.extend(sets);
        ElementCounterState {
            ops,
            is_list_item,
            is_contents,
            ordinal: None,
        }
    }

    fn build_text(&mut self, node: NodeId, style: StyleId, kind: BoxKind) {
        let Some(text) = self.doc.text(node) else {
            return;
        };
        if text.is_empty() {
            return;
        }
        // Table containers handle whitespace suppression during CSS 2.1 §17.2.1 fixup
        // so interior and preserved whitespace survives.
        let skip_whitespace = matches!(kind, BoxKind::Flex | BoxKind::Grid);
        if skip_whitespace
            && text
                .bytes()
                .all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C))
        {
            return;
        }
        let white_space = self.tree.style_by_id(style).white_space;
        if self.skips_whitespace_box(node, text, white_space) {
            return;
        }
        let text_style = self.text_style_for(style);
        if self.split_first_letter(node, text, text_style) {
            return;
        }
        let id = self
            .tree
            .alloc_box(BoxNode::new(BoxKind::Text, Some(node), text_style));
        self.child_stack.push(id);
    }

    /// Whether white space text between blocks makes no box, as in Blitz and Chrome.
    fn skips_whitespace_box(&self, node: NodeId, text: &str, ws: WhiteSpaceMode) -> bool {
        if !collapsible_whitespace_text(text, ws) {
            return false;
        }
        let prev = self.doc.prev_sibling(node);
        let next = self.doc.links(node).and_then(|links| links.next_sibling);
        match (prev, next) {
            (None, None) => false,
            (Some(id), None) | (None, Some(id)) => self.sibling_is_block(id),
            (Some(prev), Some(next)) => self.sibling_is_block(prev) && self.sibling_is_block(next),
        }
    }

    /// Whether an element ends the line beside it. A float does not: text goes on around it, so
    /// the space beside one can still part two words.
    fn sibling_is_block(&self, id: NodeId) -> bool {
        if self.doc.element(id).is_none() {
            return false;
        }
        self.doc
            .with_computed_style(id, |cv| {
                let style = crate::style_extract::extract_box_style(cv);
                if matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
                    || matches!(style.display, DisplayMode::None | DisplayMode::Contents)
                {
                    return false;
                }
                let kind = BoxKind::from_display(style.display).unwrap_or(BoxKind::Block);
                style.float == FloatSide::None && !is_inline_level_box(kind, style.display)
            })
            .unwrap_or(false)
    }

    fn build_element(&mut self, node: NodeId, parent_kind: BoxKind, style: Option<StyleId>) {
        let Some(el) = self.doc.element(node) else {
            return;
        };
        let mut style = match style {
            Some(id) => id,
            None => self.element_style(node, el).id,
        };
        let alt = self.alt_box(node, el, style);
        if let Some(alt) = alt {
            style = self.alt_text_style(style, alt);
        }
        if self.legend == Some(node) {
            style = self.legend_style(style);
        }
        style = self.fieldset_style(el, style);
        let rows = listbox_rows(self.doc, node, el);
        if let Some(rows) = rows {
            style = self.listbox_style(style, rows);
        }
        let is_base_select = base_select::is_base_select(self.doc, node, el);
        if is_base_select {
            style = self.base_select_style(style);
        }
        let holds_boxes = rows.is_some() || is_base_select || alt == Some(AltBox::SizedIcon);
        let mut display = self.tree.style_by_id(style).display;
        if display == DisplayMode::None || is_unused_embed(self.doc, node, el) {
            return;
        }
        if &**self.doc.tag_name(el) == "wbr" && el.ns().is_html() {
            style = self.break_chance_style(style);
            display = DisplayMode::Inline;
        }
        self.saw_ruby_text |= display == DisplayMode::RubyText;
        if self.tree.style_by_id(style).content_image()
            && box_kind_for_element(self.doc, node, el, display, holds_boxes)
                != Some(BoxKind::Replaced)
        {
            self.push_content_image(node, style);
            return;
        }
        if display == DisplayMode::Contents {
            self.push_pseudo(node, PseudoElement::Before);
            self.build_children(node, style, parent_kind);
            self.push_pseudo(node, PseudoElement::After);
            return;
        }
        let style_data = self.tree.style_by_id(style);
        let is_list_item = display == DisplayMode::ListItem || style_data.is_inline_list_item();
        let kind = if style_data.is_inline_list_item() && display != DisplayMode::InlineBlock {
            BoxKind::Inline
        } else {
            let Some(kind) = box_kind_for_element(self.doc, node, el, display, holds_boxes) else {
                return;
            };
            kind
        };
        if self.has_first_line
            && self.doc.first_line_style(node).is_some()
            && matches!(
                display,
                DisplayMode::Block
                    | DisplayMode::ListItem
                    | DisplayMode::FlowRoot
                    | DisplayMode::InlineBlock
                    | DisplayMode::TableCell
                    | DisplayMode::TableCaption
            )
        {
            self.tree.alloc_first_line_box(node, style);
        }
        let scope = self.enter_letter_scope(Some(node), kind, style);
        self.build_element_box(node, el, style, kind, is_list_item);
        self.leave_letter_scope(scope);
    }

    /// The style of a listbox, which is as high as its `rows` when it has no height of its own.
    #[inline(never)]
    fn listbox_style(&mut self, style: StyleId, rows: u32) -> StyleId {
        let base = self.tree.style_by_id(style);
        if !base.height.is_auto() {
            return style;
        }
        let mut listbox = base.clone();
        let mut height = listbox_row_height(base, self.fonts) * rows as f32;
        if base.box_sizing == crate::style_extract::BoxSizing::BorderBox {
            height += base.border[0] + base.border[2];
        }
        listbox.height = LengthPctAuto::Px(layout_length(height));
        self.tree.push_style(listbox)
    }

    /// The box of an element that its `content` replaces with an image.
    #[inline(never)]
    fn push_content_image(&mut self, node: NodeId, style: StyleId) {
        let meta = natural_meta(Some(0.0), Some(0.0), None, true);
        let id = self.alloc_replaced_box(Some(node), style, meta, 0);
        self.child_stack.push(id);
    }

    fn alloc_replaced_box(
        &mut self,
        node: Option<NodeId>,
        style: StyleId,
        meta: BoxMetadata,
        flags: u16,
    ) -> BoxId {
        let mut box_node = BoxNode::new(BoxKind::Replaced, node, style);
        box_node.flags = flags;
        let extra = self.tree.push_meta(meta);
        self.tree.alloc_box_with_extra(box_node, extra)
    }

    fn build_element_box(
        &mut self,
        node: NodeId,
        el: &ElementData,
        style: StyleId,
        kind: BoxKind,
        is_list_item: bool,
    ) {
        let extra_idx = self.element_meta_idx(node, el, kind, style);
        let legend = self.rendered_legend(node, el);
        let is_base_select = base_select::is_base_select(self.doc, node, el);
        let needs_full = is_list_item
            || is_base_select
            || legend.is_some()
            || self.has_generated_pseudo(node)
            || self.first_letter.is_searching();
        if kind.is_direct_inline_host()
            && !needs_full
            && !is_editing_host(self.doc, node)
            && !self.tree.style_by_id(style).is_multicol()
            && self.is_pure_inline_dom_subtree(node, el, 0)
        {
            let mut box_node = BoxNode::new(kind, Some(node), style);
            box_node.flags = BOX_FLAG_INLINE_DOM_DIRECT;
            let box_id = self.tree.alloc_box_with_extra(box_node, extra_idx);
            self.child_stack.push(box_id);
            return;
        }
        let mark = self.child_stack.len();
        self.push_pseudo(node, PseudoElement::Before);
        if is_list_item {
            self.push_list_marker(node, style);
        }
        let outer_legend = std::mem::replace(&mut self.legend, legend);
        // A text field shows its value, which is laid out apart from the boxes.
        if *self.doc.tag_name(el) != local_name!("textarea") {
            self.build_children(node, style, kind);
        }
        self.legend = outer_legend;
        self.push_pseudo(node, PseudoElement::After);
        if kind.holds_placeholder_line()
            && *self.doc.tag_name(el) != local_name!("fieldset")
            && is_editing_host(self.doc, node)
            && !self.child_stack[mark..]
                .iter()
                .any(|&child| self.makes_line_or_block(child))
        {
            self.append_placeholder_line(style);
        }
        self.normalize_children(kind, mark, style);
        if kind == BoxKind::Inline {
            self.push_inline_element(node, style, mark);
            return;
        }
        let (mut style, mut kind) = (style, kind);
        if self.wraps_fieldset_content(el, legend, kind, style) {
            self.wrap_fieldset_content(legend, style, kind, mark);
            (style, kind) = self.fieldset_frame(style);
        }
        let box_node = BoxNode::new(kind, Some(node), style);
        let box_id = self.tree.alloc_box_with_extra(box_node, extra_idx);
        if is_base_select {
            self.tree.note_form_control(box_id);
        }
        let end = self.child_stack.len();
        self.tree
            .append_children(box_id, self.child_stack[mark..end].iter().copied());
        self.child_stack.truncate(mark);
        self.child_stack.push(box_id);
    }

    /// Return `true` when every flat-tree descendant under `node` is pure in-flow text
    /// or a non-replaced, non-OOF `display: inline` element, so layout can read the DOM
    /// directly without materializing throwaway inline/text `BoxNode`s.
    fn is_pure_inline_dom_subtree(&mut self, node: NodeId, el: &ElementData, depth: usize) -> bool {
        if self.impure_inline.contains(node.index()) {
            return false;
        }
        if depth == 0 {
            self.inline_walk_depth_capped = false;
        }
        if depth > 24
            || (self.has_auto_skipped && self.tree.skips_auto_children(node))
            || closed_details_name(self.doc, node, el, self.doc.tag_name(el))
        {
            if depth > 24 {
                self.inline_walk_depth_capped = true;
            }
            return false;
        }
        let mut ok = true;
        let mut saw_content = false;
        let doc = self.doc;
        for_each_flat_child(doc, node, |child| {
            if !ok {
                return;
            }
            let Some(links) = doc.links(child) else {
                return;
            };
            match links.kind {
                NodeKind::Text => {
                    if doc.text_len(child) > 0 {
                        saw_content = true;
                    }
                }
                NodeKind::Comment | NodeKind::DocumentType | NodeKind::ProcessingInstruction => {}
                NodeKind::Element => {
                    let Some(child_el) = doc.element(child) else {
                        ok = false;
                        return;
                    };
                    let tag: &str = doc.tag_name(child_el);
                    if is_replaced_name(tag) || tag == "br" {
                        ok = false;
                        return;
                    }
                    let Some(data) = doc.stylo_data(child) else {
                        ok = false;
                        return;
                    };
                    let data = data.borrow();
                    if self.may_have_pseudos && data_has_generated_pseudo(&data) {
                        ok = false;
                        return;
                    }
                    let check = data
                        .styles
                        .get_primary()
                        .map(|computed| computed_inline_check(doc, child_el, computed));
                    match check {
                        Some(InlineCheck::Skip) => return,
                        Some(InlineCheck::Inline) => saw_content = true,
                        _ => {
                            ok = false;
                            return;
                        }
                    }
                    if !self.is_pure_inline_dom_subtree(child, child_el, depth + 1) {
                        ok = false;
                    }
                }
                NodeKind::Document | NodeKind::ShadowRoot => {
                    ok = false;
                }
            }
        });
        if !ok && !self.inline_walk_depth_capped {
            self.impure_inline.insert(node.index());
        }
        ok && (depth > 0 || saw_content)
    }

    #[inline(never)]
    fn element_meta_idx(
        &mut self,
        node: NodeId,
        el: &ElementData,
        kind: BoxKind,
        style: StyleId,
    ) -> u32 {
        if kind != BoxKind::TableCell && kind != BoxKind::Replaced {
            return crate::box_tree::NO_EXTRA;
        }
        let mut meta = BoxMetadata {
            col_span: 1,
            row_span: 1,
            ..BoxMetadata::default()
        };
        if kind == BoxKind::TableCell {
            meta.col_span = parse_table_span(self.doc, node, "colspan", MAX_TABLE_SPAN);
            // Zero reaches to the end of the section; `place_cell` cuts it there.
            let rows = self.doc.attr(node, &LocalName::from("rowspan"));
            let is_rest = rows.is_some_and(|rows| rows.trim().parse::<i64>() == Ok(0));
            meta.row_span = if is_rest {
                u16::MAX
            } else {
                parse_table_span(self.doc, node, "rowspan", MAX_ROWSPAN)
            };
        } else {
            let style_data = self.tree.style_by_id(style).clone();
            populate_replaced_metadata(self.doc, node, el, &mut meta, &style_data, self.fonts);
        }
        self.tree.push_meta(meta)
    }

    fn element_style(&mut self, node: NodeId, el: &ElementData) -> ElementStyle {
        if let Some(info) = self.doc.with_computed_style(node, |computed| {
            let display = *computed.get_box().get_display();
            let counters = computed.get_counters();
            let has_counters = !counters.counter_reset.is_empty()
                || !counters.counter_increment.is_empty()
                || !counters.counter_set.is_empty();
            if *computed.get_content_visibility()
                == style::values::computed::ContentVisibility::Auto
            {
                self.tree.record_auto_node(node);
                let mut style = element_box_style(self.doc, node, el, computed);
                if self.tree.skips_auto(node) {
                    style.skip_auto_contents();
                    if let Some(size) = self.tree.auto_size(node) {
                        style.apply_remembered_size(size);
                    }
                }
                return ElementStyle {
                    id: self.tree.push_style(style),
                    display: Some(display),
                    has_counters,
                };
            }
            let key = computed as *const _ as usize;
            let id = match self.tree.style_id_for_computed(key) {
                Some(id) => id,
                None => add_element_style(&mut self.tree, self.doc, node, el, computed),
            };
            ElementStyle {
                id,
                display: Some(display),
                has_counters,
            }
        }) {
            return info;
        }
        let display = default_display_for_element(self.doc, el);
        ElementStyle {
            id: self.default_display_style(display),
            display: None,
            has_counters: false,
        }
    }

    #[inline(never)]
    fn default_display_style(&mut self, display: DisplayMode) -> StyleId {
        if let Some(&id) = self.default_display_cache.get(&display) {
            return id;
        }
        let id = self.tree.push_style(BoxStyle {
            display,
            ..BoxStyle::default()
        });
        self.default_display_cache.insert(display, id);
        id
    }

    /// How an image without a picture takes its size. `None` when its style stays as it is.
    fn alt_box(&self, node: NodeId, el: &ElementData, style: StyleId) -> Option<AltBox> {
        let doc = self.doc;
        let shows_text = shows_alt_text(doc, node, el);
        if shows_text && is_image_input(doc, node) {
            return Some(AltBox::Button);
        }
        if !shows_text && !shows_no_text(doc, node, el) {
            return None;
        }
        let style = self.tree.style_by_id(style);
        if !shows_text && doc.attr(node, &local_name!("alt")).is_some() {
            return has_both_sizes(style).then_some(AltBox::SizedIcon);
        }
        let one_size = !style.width.is_auto() || !style.height.is_auto();
        let keeps_size = lacks_alt_or_quirks(doc, node)
            && (has_both_sizes(style) || one_size && doc.is_quirks_mode());
        Some(match (keeps_size, shows_text) {
            (true, true) => AltBox::SizedText,
            (true, false) => AltBox::SizedIcon,
            (false, true) => AltBox::Text,
            (false, false) => AltBox::Icon,
        })
    }

    /// An inline image with text or a size is an inline-block that holds its icon and the text.
    /// Its width and height count only when it keeps its size. The text is never in columns.
    #[inline(never)]
    fn alt_text_style(&mut self, base: StyleId, alt: AltBox) -> StyleId {
        if let Some(&cached) = self.alt_text_style_cache.get(&(base, alt)) {
            return cached;
        }
        let mut cloned = self.tree.style_by_id(base).clone();
        if cloned.display == DisplayMode::Inline {
            if alt != AltBox::Icon {
                cloned.display = DisplayMode::InlineBlock;
            }
            if !matches!(alt, AltBox::SizedText | AltBox::SizedIcon) {
                cloned.width = LengthPctAuto::Auto;
                cloned.height = LengthPctAuto::Auto;
                cloned.set_aspect_ratio(None);
            }
        }
        if self.doc.is_quirks_mode() && !matches!(alt, AltBox::Text | AltBox::Icon) {
            // In quirks mode an image with one size is a square.
            if cloned.height.is_auto() {
                cloned.height = cloned.width;
            } else if cloned.width.is_auto() {
                cloned.width = cloned.height;
            }
        }
        if alt == AltBox::Button && cloned.min_height().is_auto() && cloned.height.is_auto() {
            cloned.set_min_height(LengthPctAuto::Px(16.0));
        }
        if cloned.is_multicol() {
            if let Some(rare) = cloned.rare.as_mut().map(Arc::make_mut) {
                rare.column_count = 0;
                rare.column_width = None;
                rare.column_height = None;
            }
        }
        let id = self.tree.push_style(cloned);
        self.alt_text_style_cache.insert((base, alt), id);
        id
    }

    /// The broken image icon is a 16px square that floats left of the alt text.
    #[inline(never)]
    fn alt_icon_style(&mut self, base: StyleId) -> StyleId {
        if let Some(&cached) = self.alt_icon_style_cache.get(&base) {
            return cached;
        }
        let mut style =
            BoxStyle::inherited_for_anonymous(self.tree.style_by_id(base), DisplayMode::Block);
        style.float = FloatSide::Left;
        let id = self.tree.push_style(style);
        self.alt_icon_style_cache.insert(base, id);
        id
    }

    fn with_display(&mut self, base: StyleId, display: DisplayMode) -> StyleId {
        if let Some(&cached) = self.display_override_cache.get(&(base, display)) {
            return cached;
        }
        let mut style = self.tree.style_by_id(base).clone();
        style.display = display;
        let id = self.tree.push_style(style);
        self.display_override_cache.insert((base, display), id);
        id
    }

    fn makes_line_or_block(&self, id: BoxId) -> bool {
        let Some(node) = self.tree.get(id) else {
            return false;
        };
        let style = self.tree.style_by_id(node.style_id);
        let out_of_flow = matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
            || style.float != FloatSide::None;
        if out_of_flow {
            return false;
        }
        if !is_inline_level_box(node.kind, style.display) {
            return true;
        }
        match node.kind {
            BoxKind::Text => self.text_makes_line(id, node, style.white_space),
            BoxKind::Inline => self.inline_makes_line(id, node),
            _ => true,
        }
    }

    fn inline_makes_line(&self, id: BoxId, node: &BoxNode) -> bool {
        let is_break = node.node_id.is_some_and(|nid| {
            self.doc
                .element(nid)
                .is_some_and(|el| matches!(&**self.doc.tag_name(el), "br" | "wbr"))
        });
        is_break
            || self
                .tree
                .children(id)
                .any(|child| self.makes_line_or_block(child))
    }

    fn text_makes_line(&self, id: BoxId, node: &BoxNode, white_space: WhiteSpaceMode) -> bool {
        let Some(text) = self.tree.text_of(id, node, self.doc) else {
            return false;
        };
        if text.is_empty() {
            return false;
        }
        if !white_space.collapses_spaces() {
            return true;
        }
        text.bytes()
            .any(|b| !matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C))
    }

    #[inline(never)]
    fn append_placeholder_line(&mut self, style: StyleId) {
        let text_style = self.text_style_for(style);
        let id = self
            .tree
            .alloc_box(BoxNode::new(BoxKind::Text, None, text_style));
        if let Some(node) = self.tree.get_mut(id) {
            node.flags = BOX_FLAG_PLACEHOLDER_LINE;
        }
        self.child_stack.push(id);
    }

    #[cold]
    #[inline(never)]
    fn normalize_ruby_children(
        &mut self,
        children: Vec<BoxId>,
        style: StyleId,
        kind: BoxKind,
    ) -> Vec<BoxId> {
        let children = self.wrap_orphan_table_children(children, style, kind);
        self.fixup_ruby_children(children, style)
    }

    fn wrap_mixed_children(&mut self, children: Vec<BoxId>, style: StyleId) -> Vec<BoxId> {
        let multicol = self.tree.style_by_id(style).is_multicol();
        self.wrap_runs(children, style, multicol)
    }

    /// Wrap the text between blocks. `has_block` tells of one that is not among the `children`, so
    /// that a lone text gets a box of its own too.
    fn wrap_runs(
        &mut self,
        children: Vec<BoxId>,
        style: StyleId,
        mut has_block: bool,
    ) -> Vec<BoxId> {
        let mut runs = std::mem::take(&mut self.run_scratch);
        runs.clear();
        let mut read = 0usize;
        while read < children.len() {
            let child = children[read];
            let Some(node) = self.tree.get(child) else {
                has_block = true;
                read += 1;
                continue;
            };
            let style = self.tree.style_by_id(node.style_id);
            if matches!(style.position, PositionKind::Absolute | PositionKind::Fixed) {
                read += 1;
                continue;
            }
            if style.float != FloatSide::None || !is_inline_level_box(node.kind, style.display) {
                has_block = true;
                read += 1;
                continue;
            }
            let end = self.inline_run_end(&children, read);
            runs.push((read, end));
            read = end;
        }
        if !has_block || runs.is_empty() {
            self.run_scratch = runs;
            return children;
        }
        let mut out = Vec::with_capacity(children.len());
        let mut read = 0usize;
        for &(start, end) in &runs {
            out.extend_from_slice(&children[read..start]);
            read = end;
            let run = &children[start..end];
            if self.is_empty_run(run) {
                continue;
            }
            let wrapper = self.alloc_anonymous(BoxKind::AnonymousBlock, style);
            self.tree.append_children(wrapper, run.iter().copied());
            out.push(wrapper);
        }
        out.extend_from_slice(&children[read..]);
        self.run_scratch = runs;
        out
    }

    fn is_inline_level_box(&self, id: BoxId) -> bool {
        let Some(node) = self.tree.get(id) else {
            return false;
        };
        let display = self.tree.style_by_id(node.style_id).display;
        is_inline_level_box(node.kind, display)
    }

    #[inline]
    fn box_is_oof(&self, id: BoxId) -> bool {
        let Some(node) = self.tree.get(id) else {
            return false;
        };
        matches!(
            self.tree.style_by_id(node.style_id).position,
            PositionKind::Absolute | PositionKind::Fixed
        )
    }

    fn box_kind(&self, id: BoxId) -> Option<BoxKind> {
        self.tree.get(id).map(|node| node.kind)
    }
}

fn collapsible_whitespace_text(text: &str, ws: WhiteSpaceMode) -> bool {
    if text.is_empty() || !ws.collapses_spaces() {
        return false;
    }
    if ws.preserves_newlines() {
        text.bytes().all(|byte| matches!(byte, b' ' | b'\t' | 0x0C))
    } else {
        text.bytes()
            .all(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0C))
    }
}

fn is_editing_host(doc: &Document, node: NodeId) -> bool {
    if doc.html_tag(node).is_some() && !doc.has_contenteditable_attr() {
        return false;
    }
    let Some(value) = doc.attr(node, &local_name!("contenteditable")) else {
        return false;
    };
    value.is_empty()
        || value.eq_ignore_ascii_case("true")
        || value.eq_ignore_ascii_case("plaintext-only")
}

pub(crate) fn is_closed_details(doc: &Document, node: NodeId) -> bool {
    doc.element(node)
        .is_some_and(|el| closed_details_name(doc, node, el, doc.tag_name(el)))
}

/// The closed `<details>` elements whose content holds `node`, outside their summary.
pub(crate) fn closed_details_ancestors(doc: &Document, node: NodeId) -> Vec<NodeId> {
    let is_summary = |id: NodeId| doc.html_tag(id).is_some_and(|tag| &**tag == "summary");
    let mut found = Vec::new();
    let mut child = node;
    let mut cur = doc.links(node).and_then(|l| l.parent);
    while let Some(id) = cur {
        let first_summary = light_children(doc, id).find(|&c| is_summary(c));
        if is_closed_details(doc, id) && (!is_summary(child) || first_summary != Some(child)) {
            found.push(id);
        }
        child = id;
        cur = doc.links(id).and_then(|l| l.parent);
    }
    found
}

/// Whether `el` is a `<details>` without the `open` attribute, given its tag name.
#[inline]
fn closed_details_name(doc: &Document, node: NodeId, el: &ElementData, tag: &str) -> bool {
    el.ns().is_html() && tag == "details" && doc.attr(node, &local_name!("open")).is_none()
}

/// How the pure inline subtree test classifies a child element. `Other` covers anything this
/// does not decide, so the caller takes its normal path.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum InlineCheck {
    Skip,
    Inline,
    Other,
}

/// Whether resolved style data carries a generated `::before` or `::after` pseudo-element.
fn data_has_generated_pseudo(data: &style::data::ElementData) -> bool {
    let pseudos = &data.styles.pseudos;
    pseudos.get(&PseudoElement::Before).is_some() || pseudos.get(&PseudoElement::After).is_some()
}

/// Classify a computed style for the pure inline test without extracting its box style.
pub(crate) fn computed_inline_check(
    doc: &Document,
    el: &ElementData,
    computed: &ComputedValues,
) -> InlineCheck {
    let box_style = computed.get_box();
    let display = *box_style.get_display();
    if matches!(display, StyloDisplay::None) {
        return InlineCheck::Skip;
    }
    let in_flow = box_style.position == style::values::computed::PositionProperty::Static
        && box_style.float == style::values::computed::Float::None
        && *computed.get_content_visibility() != style::values::computed::ContentVisibility::Auto;
    let ruby = matches!(
        display,
        StyloDisplay::RubyBase | StyloDisplay::RubyBaseContainer | StyloDisplay::RubyTextContainer
    );
    let inline = display == StyloDisplay::Inline
        || (ruby
            && !is_replaced_tag(doc, el)
            && default_display_for_element(doc, el) == DisplayMode::Inline);
    let html_control = el.ns().is_html()
        && matches!(
            &**doc.tag_name(el),
            "button" | "fieldset" | "meter" | "progress" | "legend"
        );
    if in_flow && inline && !html_control {
        return InlineCheck::Inline;
    }
    InlineCheck::Other
}

pub(crate) fn default_display_for_element(doc: &Document, el: &ElementData) -> DisplayMode {
    let name: &str = doc.tag_name(el);
    match name {
        "div" | "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "body" | "html" | "section"
        | "article" | "header" | "footer" | "main" | "nav" | "ul" | "ol" | "form"
        | "blockquote" | "pre" => DisplayMode::Block,
        "li" => DisplayMode::ListItem,
        "table" => DisplayMode::Table,
        "thead" => DisplayMode::TableHeaderGroup,
        "tbody" => DisplayMode::TableRowGroup,
        "tfoot" => DisplayMode::TableFooterGroup,
        "tr" => DisplayMode::TableRow,
        "td" | "th" => DisplayMode::TableCell,
        "col" => DisplayMode::TableColumn,
        "colgroup" => DisplayMode::TableColumnGroup,
        "caption" => DisplayMode::TableCaption,
        "style" | "script" | "head" | "meta" | "link" | "title" | "template" => DisplayMode::None,
        _ => DisplayMode::Inline,
    }
}

pub(crate) fn listbox_rows(doc: &Document, node: NodeId, el: &ElementData) -> Option<u32> {
    if &**doc.tag_name(el) != "select" {
        return None;
    }
    let multiple = doc.attr(node, &LocalName::from("multiple")).is_some();
    let size = parse_html_integer(
        doc.attr(node, &LocalName::from("size")),
        if multiple { 4 } else { 1 },
    );
    (multiple || size > 1).then_some(size)
}

/// An `<embed>` that names no content has no box, though its `display` computes as usual.
pub(crate) fn is_unused_embed(doc: &Document, node: NodeId, el: &ElementData) -> bool {
    *doc.tag_name(el) == local_name!("embed")
        && el.ns().is_html()
        && doc.attr(node, &local_name!("src")).is_none()
        && doc.attr(node, &local_name!("type")).is_none()
}

pub(crate) fn box_kind_for_element(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    display: DisplayMode,
    holds_boxes: bool,
) -> Option<BoxKind> {
    if !holds_boxes && is_replaced_tag(doc, el) {
        if shows_alt_text(doc, node, el) {
            return BoxKind::from_display(display);
        }
        if &**doc.tag_name(el) == "object" && object_natural_size(doc, node).is_none() {
            return BoxKind::from_display(display);
        }
        return Some(BoxKind::Replaced);
    }
    BoxKind::from_display(display)
}

/// The box of an element with `display: inline`. Controls and fieldsets are never cut into lines.
pub(crate) fn inline_display_of(doc: &Document, el: &ElementData) -> DisplayMode {
    match &**doc.tag_name(el) {
        "button" | "fieldset" | "meter" | "progress" => DisplayMode::InlineBlock,
        "legend" => DisplayMode::Block,
        _ => DisplayMode::Inline,
    }
}

/// Whether the children of an element are only for browsers that do not know it.
fn shows_no_children(doc: &Document, el: &ElementData) -> bool {
    el.ns().is_html()
        && (*doc.tag_name(el) == local_name!("meter")
            || *doc.tag_name(el) == local_name!("progress"))
}

pub(crate) fn is_replaced_tag(doc: &Document, el: &ElementData) -> bool {
    is_replaced_name(doc.tag_name(el))
}

fn is_replaced_name(name: &str) -> bool {
    matches!(
        name,
        "img" | "svg" | "canvas" | "video" | "iframe" | "input" | "textarea" | "select" | "object"
    )
}

/// The natural size of an `<object>` that is a replaced box, or `None` when its fallback content
/// shows. One that names an image type but no image has nothing to show.
fn object_natural_size(doc: &Document, node: NodeId) -> Option<(f32, f32)> {
    const DEFAULT_SIZE: (f32, f32) = (300.0, 150.0);
    if let Some(data) = doc.attr(node, &LocalName::from("data")) {
        return (data.starts_with("data:") || data.starts_with('#')).then_some(DEFAULT_SIZE);
    }
    if !light_children(doc, node).all(|child| object_child_shows_nothing(doc, child)) {
        return None;
    }
    let is_image = doc
        .attr(node, &LocalName::from("type"))
        .and_then(|kind| kind.get(..6))
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("image/"));
    Some(if is_image { (0.0, 0.0) } else { DEFAULT_SIZE })
}

/// Whether `child` of an `<object>` shows nothing: whitespace, `<param>` or a comment.
fn object_child_shows_nothing(doc: &Document, child: NodeId) -> bool {
    let Some(links) = doc.links(child) else {
        return false;
    };
    match links.kind {
        NodeKind::Text => doc
            .text(child)
            .is_some_and(|text| text.chars().all(|c| c.is_ascii_whitespace())),
        NodeKind::Element => doc
            .element(child)
            .is_some_and(|el| el.ns().is_html() && &**doc.tag_name(el) == "param"),
        NodeKind::Comment | NodeKind::DocumentType | NodeKind::ProcessingInstruction => true,
        NodeKind::Document | NodeKind::ShadowRoot => false,
    }
}

/// Whether the tag can be an image without a picture, so other tags skip the check.
fn may_be_image_without_picture(doc: &Document, el: &ElementData) -> bool {
    el.ns().is_html() && matches!(&**doc.tag_name(el), "img" | "input")
}

/// An image with no picture and text to show renders an icon and that text, not a replaced box.
pub(crate) fn shows_alt_text(doc: &Document, node: NodeId, el: &ElementData) -> bool {
    may_be_image_without_picture(doc, el)
        && image_without_picture(doc, node, el)
        && image_alt_text(doc, node).is_some()
}

/// The kinds of box of an image without a picture.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum AltBox {
    /// An image button with its label.
    Button,
    /// The icon and the text, as large as they are.
    Text,
    /// The icon and the text in a box of the size the page gives.
    SizedText,
    /// The icon alone.
    Icon,
    /// The icon in a box of the size the page gives.
    SizedIcon,
}

/// Whether an image without a picture has no text to show beside its icon.
fn shows_no_text(doc: &Document, node: NodeId, el: &ElementData) -> bool {
    &**doc.tag_name(el) == "img"
        && image_without_picture(doc, node, el)
        && image_alt_text(doc, node).is_none()
        && doc
            .attr(node, &local_name!("src"))
            .is_some_and(|src| !src.is_empty())
}

fn lacks_alt_or_quirks(doc: &Document, node: NodeId) -> bool {
    doc.is_quirks_mode() || doc.attr(node, &local_name!("alt")).is_none()
}

/// Whether a style gives both sizes, one of them perhaps through a ratio.
fn has_both_sizes(style: &BoxStyle) -> bool {
    match (style.width.is_auto(), style.height.is_auto()) {
        (false, false) => true,
        (true, true) => false,
        _ => style.aspect_ratio().is_some(),
    }
}

/// A clipped box as large as the image around it.
fn filled_label_style(parent: &BoxStyle) -> BoxStyle {
    let mut label = BoxStyle::inherited_for_anonymous(parent, DisplayMode::InlineBlock);
    label.box_sizing = BoxSizing::BorderBox;
    label.width = LengthPctAuto::Percent(1.0);
    label.height = LengthPctAuto::Percent(1.0);
    label.overflow_x = OverflowMode::Hidden;
    label.overflow_y = OverflowMode::Hidden;
    label
}

fn is_image_input(doc: &Document, node: NodeId) -> bool {
    doc.attr(node, &LocalName::from("type"))
        .is_some_and(|kind| kind.eq_ignore_ascii_case("image"))
}

fn image_without_picture(doc: &Document, node: NodeId, el: &ElementData) -> bool {
    if !el.ns().is_html() {
        return false;
    }
    if &**doc.tag_name(el) == "input" {
        if !is_image_input(doc, node) {
            return false;
        }
        return match el.replaced() {
            Some(ReplacedData::Image(state)) => !state.loaded,
            _ => true,
        };
    }
    if &**doc.tag_name(el) != "img" {
        return false;
    }
    let src = doc.attr(node, &LocalName::from("src"));
    let srcset = doc.attr(node, &LocalName::from("srcset"));
    let src_empty = src.is_some_and(str::is_empty);
    let no_source = src.is_none() && srcset.is_none();
    match el.replaced() {
        Some(ReplacedData::Image(state)) => {
            if state.failed {
                return true;
            }
            if state.loaded {
                return false;
            }
            src_empty
        }
        Some(_) => false,
        None => no_source || src_empty,
    }
}

fn is_html_img(doc: &Document, el: &ElementData) -> bool {
    el.ns().is_html() && &**doc.tag_name(el) == "img"
}

fn image_alt_text(doc: &Document, node: NodeId) -> Option<&str> {
    let el = doc.element(node)?;
    if !el.ns().is_html() {
        return None;
    }
    if &**doc.tag_name(el) == "input" {
        if !is_image_input(doc, node) {
            return None;
        }
        if let Some(alt) = doc.attr(node, &LocalName::from("alt")) {
            return (!alt.is_empty()).then_some(alt);
        }
        if let Some(value) = doc
            .attr(node, &LocalName::from("value"))
            .filter(|value| !value.is_empty())
        {
            return Some(value);
        }
        return Some("Submit");
    }
    if &**doc.tag_name(el) != "img" {
        return None;
    }
    if let Some(alt) = doc.attr(node, &LocalName::from("alt")) {
        return (!alt.is_empty()).then_some(alt);
    }
    doc.attr(node, &LocalName::from("title"))
        .filter(|title| !title.is_empty())
}

pub(crate) fn partition_counter_ops(
    ops: Vec<CounterOp>,
) -> (Vec<CounterOp>, Vec<CounterOp>, Vec<CounterOp>) {
    let mut resets = Vec::new();
    let mut increments = Vec::new();
    let mut sets = Vec::new();
    for op in ops {
        match &op {
            CounterOp::Reset { .. } => resets.push(op),
            CounterOp::Increment { .. } => increments.push(op),
            CounterOp::Set { .. } => sets.push(op),
        }
    }
    (resets, increments, sets)
}

/// The author's step for an item. Its own reset adds to an increment and does nothing alone.
pub(crate) fn list_item_step(ops: &[CounterOp]) -> Option<i32> {
    let mut increment = None;
    let mut reset = 0i32;
    for op in ops {
        match op {
            CounterOp::Increment { name, delta } if name == "list-item" => {
                increment = Some(increment.unwrap_or(0i32).saturating_add(*delta));
            }
            CounterOp::Reset { name, value, .. } if name == "list-item" => reset = *value,
            _ => {}
        }
    }
    increment.map(|delta| delta.saturating_add(reset))
}

pub(crate) fn list_item_set(ops: &[CounterOp]) -> Option<i32> {
    ops.iter().rev().find_map(|op| match op {
        CounterOp::Set { name, value } if name == "list-item" => Some(*value),
        _ => None,
    })
}

pub(crate) fn list_item_fixed(doc: &Document, node: NodeId, ops: &[CounterOp]) -> Option<i32> {
    if let Some(value) = list_item_set(ops) {
        return Some(value);
    }
    let is_li = |el: &ElementData| el.ns().is_html() && &**doc.tag_name(el) == "li";
    doc.element(node)
        .filter(|el| is_li(el))
        .and_then(|_| doc.attr(node, &LocalName::from("value")))
        .and_then(ordinals::parse_integer)
}

fn list_attrs(doc: &Document, node: NodeId) -> (Option<i32>, bool) {
    let start = doc
        .attr(node, &LocalName::from("start"))
        .and_then(ordinals::parse_integer);
    let reversed = doc.attr(node, &LocalName::from("reversed")).is_some();
    (start, reversed)
}

#[inline(never)]
pub(crate) fn list_start(doc: &Document, node: NodeId) -> (i32, bool) {
    let is_ol = doc
        .element(node)
        .is_some_and(|el| el.ns().is_html() && &**doc.tag_name(el) == "ol");
    let (start, reversed) = if is_ol {
        list_attrs(doc, node)
    } else {
        (None, false)
    };
    let before_first = match (reversed, start) {
        (false, start) => start.unwrap_or(1).saturating_sub(1),
        (true, Some(start)) => start.saturating_add(1),
        (true, None) => ordinals::count_items(doc, node).saturating_add(1),
    };
    (before_first, reversed)
}

pub(crate) fn implicit_list_op(doc: &Document, node: NodeId, tag: &str) -> CounterOp {
    let (start, reversed) = if tag == "ol" {
        list_attrs(doc, node)
    } else {
        (None, false)
    };
    let value = match (reversed, start) {
        (false, start) => start.unwrap_or(1).saturating_sub(1),
        (true, Some(start)) => start.saturating_add(1),
        (true, None) => 1,
    };
    CounterOp::Reset {
        name: "list-item".to_string(),
        value,
        reversed,
    }
}

pub(crate) fn element_display(doc: &Document, node: NodeId) -> Option<(bool, bool)> {
    doc.with_computed_style(node, |cv| {
        let display = cv.get_box().display;
        (
            matches!(display, style::values::computed::Display::None),
            display.is_list_item(),
        )
    })
}

pub(crate) fn counter_ops_from_computed(
    computed: &style::properties::ComputedValues,
) -> Vec<CounterOp> {
    let counters = computed.get_counters();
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

fn element_quotes(doc: &Document, node: NodeId) -> Quotes {
    doc.with_computed_style(node, |cv| cv.get_quotes().clone())
        .unwrap_or(Quotes::Auto)
}

#[cold]
#[inline(never)]
fn style_counter_ops(doc: &Document, node: NodeId) -> Vec<CounterOp> {
    doc.with_computed_style(node, counter_ops_from_computed)
        .unwrap_or_default()
}

#[cold]
#[inline(never)]
pub(crate) fn inline_counter_ops(doc: &Document, node: NodeId) -> Vec<CounterOp> {
    let Some(style) = doc.attr(node, &LocalName::from("style")) else {
        return Vec::new();
    };
    counter_declaration_ops(style)
}

#[cold]
#[inline(never)]
fn counter_declaration_ops(body: &str) -> Vec<CounterOp> {
    let mut ops = Vec::new();
    for declaration in body.split(';') {
        let Some((name, value)) = declaration.split_once(':') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        match name.as_str() {
            "counter-reset" => parse_counter_pairs(value, CounterPairKind::Reset, &mut ops),
            "counter-increment" => parse_counter_pairs(value, CounterPairKind::Increment, &mut ops),
            "counter-set" => parse_counter_pairs(value, CounterPairKind::Set, &mut ops),
            _ => {}
        }
    }
    ops
}

#[derive(Clone, Copy)]
enum CounterPairKind {
    Reset,
    Increment,
    Set,
}

#[cold]
#[inline(never)]
fn parse_counter_pairs(value: &str, kind: CounterPairKind, ops: &mut Vec<CounterOp>) {
    // No counter property takes a function, so one makes the whole declaration invalid.
    if value.contains('(') {
        return;
    }
    let tokens: Vec<&str> = value.split_whitespace().collect();
    let mut index = 0usize;
    while index < tokens.len() {
        let name = tokens[index];
        index += 1;
        if name.eq_ignore_ascii_case("none") {
            continue;
        }
        let name = name.to_string();
        let next = tokens
            .get(index)
            .and_then(|value| value.parse::<i32>().ok());
        if next.is_some() {
            index += 1;
        }
        let amount = next.unwrap_or(match kind {
            CounterPairKind::Reset => 0,
            CounterPairKind::Increment => 1,
            CounterPairKind::Set => 0,
        });
        let op = match kind {
            CounterPairKind::Reset => CounterOp::Reset {
                name,
                value: amount,
                reversed: false,
            },
            CounterPairKind::Increment => CounterOp::Increment {
                name,
                delta: amount,
            },
            CounterPairKind::Set => CounterOp::Set {
                name,
                value: amount,
            },
        };
        ops.push(op);
    }
}

pub(crate) fn parse_table_span(doc: &Document, node: NodeId, name: &str, max: i64) -> u16 {
    let attr = LocalName::from(name);
    let raw = doc.attr(node, &attr);
    let parsed = raw.and_then(|raw| raw.trim().parse::<i64>().ok());
    let clamped = parsed.map_or(1, |value| value.clamp(1, max));
    u16::try_from(clamped).unwrap_or(1)
}

#[cfg(test)]
mod tests;
