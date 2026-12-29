// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS box tree construction from the DOM flat tree.

use style::counter_style::CounterStyle;
use std::sync::Arc;

use style::properties::{ComputedValues, LonghandId};
use style::selector_parser::PseudoElement;
use style::values::computed::{Appearance, Display as StyloDisplay, Image, Quotes};
use crate::counters::{
    format_marker, AuthorCounterStyles, CounterOp, CounterResolver, CounterStyleKind, MarkerStyle,
};
use wave_dom::element::{ElementData, FormControlState, NamespaceId, ReplacedData};
use wave_dom::flat_tree::{flat_parent, for_each_flat_child, light_children};
use wave_dom::{Document, NaturalSize, NodeId, NodeKind};
use wave_text::bidi_segment::WhiteSpaceMode;
use wave_text::fonts::FontRegistry;
use markup5ever::{local_name, LocalName};
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::box_tree::splice::Counters;
use crate::box_tree::{
    is_inline_level_box, BoxKind, BoxMetadata, BoxNode, BoxTree, StyleId, BOX_FLAG_INLINE_CONTENT,
    BOX_FLAG_INLINE_DOM_DIRECT, BOX_FLAG_MARKER_IMAGE, BOX_FLAG_OUTSIDE_MARKER,
    BOX_FLAG_PLACEHOLDER_LINE,
};
use crate::geometry::LogicalEdges;
use crate::sand_style::counter_styles::CounterStyleRef;
use crate::style_extract::{
    counter_style_ref, extract_box_style, layout_length, AlignValue, BorderCollapse, BoxSizing,
    BoxStyle, ContentPiece, DisplayMode, FlexDirection, FloatSide, LengthPct, LengthPctAuto,
    ListStyleType, OverflowMode, PositionKind, TextAlign, VerticalAlign, FLAG_HAS_CONTAIN_CB,
    FLAG_HAS_INLINE_SIZE_CONTAINMENT, FLAG_HAS_SIZE_CONTAINMENT, FLAG_SKIPS_CONTENTS,
};
use crate::BoxId;
use style::properties::generated::longhands::_moz_box_orient::computed_value::T as BoxOrient;
use style::values::specified::box_::{DisplayInside, DisplayOutside};

mod base_select;
mod children;
#[cfg(test)]
mod deep_nesting;
mod fieldset;
mod first_letter;
mod inline_split;
pub(crate) mod ordinals;
mod ruby;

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
    )
}

/// Build a CSS box tree, skipping the contents of the `auto` elements in `auto_skipped`. The
/// elements in `auto_materialized` keep their children, which a geometry read measured.
#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub fn build_box_tree_with_skips(
    doc: &Document,
    fonts: Option<&FontRegistry>,
    auto_skipped: &FxHashSet<NodeId>,
    auto_sizes: &FxHashMap<NodeId, (f32, f32)>,
    auto_materialized: &FxHashSet<NodeId>,
) -> BoxTree {
    #[cfg(test)]
    TREE_BUILDS.with(|count| count.set(count.get() + 1));
    let mut tree = BoxTree::new();
    tree.set_auto_skipped(auto_skipped.clone());
    tree.set_auto_materialized(auto_materialized.clone());
    tree.set_auto_sizes(auto_sizes.clone());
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

/// One evaluated piece of generated content: text to shape or an image URL.
enum GeneratedContent {
    Text(String),
    Image(String),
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
        let text_style = self.text_style_for(style);
        if self.split_first_letter(node, text, text_style) {
            return;
        }
        let id = self
            .tree
            .alloc_box(BoxNode::new(BoxKind::Text, Some(node), text_style));
        self.child_stack.push(id);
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
        if depth > 24
            || (self.has_auto_skipped && self.tree.skips_auto_children(node))
            || closed_details_name(self.doc, node, el, self.doc.tag_name(el))
        {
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

    #[inline(never)]
    fn normalize_children(&mut self, kind: BoxKind, mark: usize, style: StyleId) {
        if self.child_stack.len() == mark || self.children_need_no_fixup(kind, mark, style) {
            return;
        }
        let children: Vec<BoxId> = self.child_stack[mark..].to_vec();
        let out = self.normalize_vec(kind, children, style);
        self.child_stack.truncate(mark);
        self.child_stack.extend(out);
    }

    /// Whether `normalize_vec` would leave the children from `mark` as they are. It reads the
    /// child kinds and styles without copying the list, which is the common case.
    fn children_need_no_fixup(&self, kind: BoxKind, mark: usize, style: StyleId) -> bool {
        if matches!(
            kind,
            BoxKind::Table | BoxKind::TableRow | BoxKind::TableColumn | BoxKind::TableColumnGroup
        ) || kind.is_table_section()
        {
            return false;
        }
        let ruby = self.is_ruby_container(style);
        if (matches!(kind, BoxKind::Inline | BoxKind::Block) && ruby)
            || (self.saw_ruby_text && !ruby)
        {
            return false;
        }
        let children = &self.child_stack[mark..];
        if children.iter().any(|&id| self.is_orphan_table_internal(id)) {
            return false;
        }
        if kind.wraps_mixed_children() {
            let mut has_block = self.tree.style_by_id(style).is_multicol();
            let mut has_inline = false;
            for &id in children {
                let Some(node) = self.tree.get(id) else {
                    has_block = true;
                    continue;
                };
                let child = self.tree.style_by_id(node.style_id);
                if matches!(child.position, PositionKind::Absolute | PositionKind::Fixed) {
                    continue;
                }
                if child.float != FloatSide::None || !is_inline_level_box(node.kind, child.display)
                {
                    has_block = true;
                } else {
                    has_inline = true;
                }
            }
            if has_block && has_inline {
                return false;
            }
        }
        if matches!(kind, BoxKind::Flex | BoxKind::Grid) {
            let mut prev_text = false;
            for &id in children {
                let is_text = self.box_kind(id) == Some(BoxKind::Text);
                if is_text && prev_text {
                    return false;
                }
                prev_text = is_text;
            }
        }
        true
    }

    fn normalize_vec(&mut self, kind: BoxKind, children: Vec<BoxId>, style: StyleId) -> Vec<BoxId> {
        if children.is_empty() {
            return children;
        }
        let mut out = match kind {
            kind if kind == BoxKind::Table || kind.is_table_section() => {
                self.fixup_table_children(children, style, kind)
            }
            BoxKind::TableRow => self.fixup_row_children(children, style),
            BoxKind::TableColumn => Vec::new(),
            BoxKind::TableColumnGroup => children
                .into_iter()
                .filter(|&id| self.box_kind(id) == Some(BoxKind::TableColumn))
                .collect(),
            BoxKind::Inline | BoxKind::Block if self.is_ruby_container(style) => {
                self.normalize_ruby_children(children, style, kind)
            }
            _ => self.wrap_orphan_table_children(children, style, kind),
        };
        if self.saw_ruby_text && !self.is_ruby_container(style) {
            out = self.wrap_orphan_annotations(out, style);
        }
        if kind.wraps_mixed_children() {
            out = self.wrap_mixed_children(out, style);
        }
        if matches!(kind, BoxKind::Flex | BoxKind::Grid) {
            out = self.merge_adjacent_text_items(out, style);
        }
        out
    }

    fn merge_adjacent_text_items(&mut self, children: Vec<BoxId>, style: StyleId) -> Vec<BoxId> {
        if !children
            .iter()
            .any(|&id| self.box_kind(id) == Some(BoxKind::Text))
        {
            return children;
        }
        let mut out = Vec::with_capacity(children.len());
        let mut read = 0usize;
        while read < children.len() {
            if self.box_kind(children[read]) != Some(BoxKind::Text) {
                out.push(children[read]);
                read += 1;
                continue;
            }
            let start = read;
            while read < children.len() && self.box_kind(children[read]) == Some(BoxKind::Text) {
                read += 1;
            }
            if read - start == 1 {
                out.push(children[start]);
                continue;
            }
            let wrapper = self.alloc_anonymous(BoxKind::Block, style);
            self.tree
                .append_children(wrapper, children[start..read].iter().copied());
            out.push(wrapper);
        }
        out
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

    fn is_valid_table_container_child(&self, id: BoxId, container: BoxKind) -> bool {
        if container == BoxKind::Table {
            self.is_valid_table_child(id)
        } else {
            matches!(self.box_kind(id), Some(BoxKind::TableRow))
        }
    }

    #[cold]
    #[inline(never)]
    fn fixup_table_children(
        &mut self,
        children: Vec<BoxId>,
        style: StyleId,
        container: BoxKind,
    ) -> Vec<BoxId> {
        let mut out = Vec::with_capacity(children.len());
        let mut i = 0usize;
        while i < children.len() {
            let child = children[i];
            if self.is_valid_table_container_child(child, container) {
                out.push(child);
                i += 1;
                continue;
            }
            let start = i;
            while i < children.len() && !self.is_valid_table_container_child(children[i], container)
            {
                i += 1;
            }
            let mut cells = Vec::new();
            self.group_row_cells(&children[start..i], style, &mut cells);
            if cells.is_empty() {
                continue;
            }
            let row = self.alloc_anonymous(BoxKind::TableRow, style);
            self.tree.append_children(row, cells);
            out.push(row);
        }
        out
    }

    fn is_valid_table_child(&self, id: BoxId) -> bool {
        self.box_kind(id).is_some_and(BoxKind::is_table_internal)
    }

    fn trim_collapsible_table_whitespace<'b>(&self, mut run: &'b [BoxId]) -> &'b [BoxId] {
        while let Some(&first) = run.first() {
            if !self.is_collapsible_table_whitespace(first) {
                break;
            }
            run = &run[1..];
        }
        while let Some(&last) = run.last() {
            if !self.is_collapsible_table_whitespace(last) {
                break;
            }
            run = &run[..run.len() - 1];
        }
        run
    }

    fn group_row_cells(&mut self, children: &[BoxId], style: StyleId, out: &mut Vec<BoxId>) {
        let mut i = 0usize;
        while i < children.len() {
            let child = children[i];
            if matches!(self.box_kind(child), Some(BoxKind::TableCell)) {
                out.push(child);
                i += 1;
                continue;
            }
            let start = i;
            while i < children.len()
                && !matches!(self.box_kind(children[i]), Some(BoxKind::TableCell))
            {
                i += 1;
            }
            let run: Vec<BoxId> = children[start..i]
                .iter()
                .copied()
                .filter(|&child| !self.is_collapsible_table_whitespace(child))
                .collect();
            if run.is_empty() {
                continue;
            }
            let cell = self.alloc_anonymous(BoxKind::TableCell, style);
            for &child in &run {
                self.inline_invalid_replaced(child);
            }
            let children = self.wrap_orphan_table_children(run.to_vec(), style, BoxKind::TableCell);
            let children = self.wrap_mixed_children(children, style);
            self.tree.append_children(cell, children);
            out.push(cell);
        }
    }

    fn inline_invalid_replaced(&mut self, child: BoxId) {
        if self.box_kind(child) != Some(BoxKind::Replaced) {
            return;
        }
        let Some(node) = self.tree.get(child) else {
            return;
        };
        let style_id = node.style_id;
        let display = self.tree.style_by_id(style_id).display;
        let table_internal = matches!(
            display,
            DisplayMode::Table
                | DisplayMode::InlineTable
                | DisplayMode::TableRowGroup
                | DisplayMode::TableHeaderGroup
                | DisplayMode::TableFooterGroup
                | DisplayMode::TableRow
                | DisplayMode::TableCell
                | DisplayMode::TableColumn
                | DisplayMode::TableColumnGroup
                | DisplayMode::TableCaption
        );
        if !table_internal {
            return;
        }
        let mut cloned = self.tree.style_by_id(style_id).clone();
        cloned.display = DisplayMode::Inline;
        let text_box = cloned.text_box().without_trim();
        cloned.set_text_box(text_box);
        let sid = self.tree.push_style(cloned);
        if let Some(node) = self.tree.get_mut(child) {
            node.style_id = sid;
        }
    }

    fn fixup_row_children(&mut self, children: Vec<BoxId>, style: StyleId) -> Vec<BoxId> {
        let mut out = Vec::with_capacity(children.len());
        self.group_row_cells(&children, style, &mut out);
        out
    }

    fn wrap_orphan_table_children(
        &mut self,
        children: Vec<BoxId>,
        style: StyleId,
        parent_kind: BoxKind,
    ) -> Vec<BoxId> {
        let has_orphans = children
            .iter()
            .any(|&child| self.is_orphan_table_internal(child));
        if !has_orphans {
            return children;
        }
        let inline_parent = parent_kind == BoxKind::Inline
            || matches!(self.tree.style_by_id(style).display, DisplayMode::Inline);
        let mut out = Vec::with_capacity(children.len());
        let mut i = 0usize;
        while i < children.len() {
            let child = children[i];
            if !self.is_orphan_table_internal(child) {
                out.push(child);
                i += 1;
                continue;
            }
            // Merge orphan table internals across collapsible whitespace between them; the
            // loop also skips the run after the last orphan, which is dropped with the group.
            let start = i;
            let mut last_orphan = i;
            i += 1;
            while i < children.len() {
                let next = children[i];
                if self.is_orphan_table_internal(next) {
                    last_orphan = i;
                    i += 1;
                } else if self.is_collapsible_table_whitespace(next) {
                    i += 1;
                } else {
                    break;
                }
            }
            let display = if inline_parent {
                DisplayMode::InlineTable
            } else {
                DisplayMode::Table
            };
            let table = self.alloc_anonymous_display(BoxKind::Table, style, display);
            self.append_orphan_table_items(&children[start..=last_orphan], table, style);
            if inline_parent {
                out.push(table);
            } else {
                let wrapper = self.wrap_box(table, BoxKind::AnonymousTableWrapper, style);
                out.push(wrapper);
            }
        }
        out
    }

    fn append_orphan_table_items(&mut self, items: &[BoxId], table: BoxId, style: StyleId) {
        let mut j = 0usize;
        let mut added = Vec::new();
        while j < items.len() {
            let item = items[j];
            if self.is_collapsible_table_whitespace(item) {
                j += 1;
                continue;
            }
            if matches!(self.box_kind(item), Some(BoxKind::TableCell)) {
                let row = self.alloc_anonymous(BoxKind::TableRow, style);
                let mut cells = Vec::new();
                while j < items.len() {
                    let cell = items[j];
                    if self.is_collapsible_table_whitespace(cell) {
                        j += 1;
                        continue;
                    }
                    if !matches!(self.box_kind(cell), Some(BoxKind::TableCell)) {
                        break;
                    }
                    cells.push(cell);
                    j += 1;
                }
                self.tree.append_children(row, cells);
                added.push(row);
                continue;
            }
            if self.is_orphan_table_internal(item) {
                added.push(item);
                j += 1;
                continue;
            }
            let start = j;
            while j < items.len() {
                let next = items[j];
                if self.is_collapsible_table_whitespace(next) {
                    j += 1;
                    continue;
                }
                if self.is_orphan_table_internal(next) {
                    break;
                }
                j += 1;
            }
            let run = self.trim_collapsible_table_whitespace(&items[start..j]);
            if run.is_empty() {
                continue;
            }
            let row = self.alloc_anonymous(BoxKind::TableRow, style);
            let cell = self.alloc_anonymous(BoxKind::TableCell, style);
            for &child in run {
                self.inline_invalid_replaced(child);
            }
            let children = self.wrap_orphan_table_children(run.to_vec(), style, BoxKind::TableCell);
            let children = self.wrap_mixed_children(children, style);
            self.tree.append_children(cell, children);
            self.tree.append_child(row, cell);
            added.push(row);
        }
        self.tree.append_children(table, added);
    }

    fn is_collapsible_table_whitespace(&self, id: BoxId) -> bool {
        let Some(node) = self.tree.get(id) else {
            return false;
        };
        if node.kind != BoxKind::Text {
            return false;
        }
        let ws = self.tree.style_by_id(node.style_id).white_space;
        if !ws.collapses_spaces() {
            return false;
        }
        let Some(node_id) = node.node_id else {
            return false;
        };
        let Some(text) = self.doc.text(node_id) else {
            return false;
        };
        if text.is_empty() {
            return false;
        }
        if ws.preserves_newlines() {
            text.bytes().all(|byte| matches!(byte, b' ' | b'\t' | 0x0C))
        } else {
            text.bytes()
                .all(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0C))
        }
    }

    fn is_orphan_table_internal(&self, id: BoxId) -> bool {
        self.box_kind(id)
            .is_some_and(|kind| kind == BoxKind::TableCell || kind.is_table_internal())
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

    fn has_generated_pseudo(&self, node: NodeId) -> bool {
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
    fn push_pseudo(&mut self, node: NodeId, pseudo: PseudoElement) {
        if !self.may_have_pseudos
            || self.is_math_container(node)
            || (self.has_auto_skipped && self.tree.skips_auto_children(node))
        {
            return;
        }
        let Some(style) = self.pseudo_style(node, pseudo) else {
            return;
        };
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
    fn eval_content(&mut self, style: &BoxStyle, quotes: &Quotes, scope: NodeId) -> Option<String> {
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

    #[inline(never)]
    fn push_list_marker(&mut self, node: NodeId, style: StyleId) {
        let marker_style = self.marker_style_for(node, None, style);
        let style_data = self.tree.style_by_id(style);
        let inside = style_data.list_style_inside()
            || (style_data.is_inline_list_item() && style_data.display != DisplayMode::InlineBlock);
        let computed = self.doc.probe_pseudo_style(node, PseudoElement::Marker);
        let marker_pseudo = computed.as_deref().map(extract_box_style);
        if marker_pseudo.as_ref().is_some_and(BoxStyle::content_none) {
            return;
        }
        let content = computed
            .as_deref()
            .zip(marker_pseudo.as_ref())
            .and_then(|(cv, marker)| {
                let pseudo = Some(PseudoElement::Marker);
                let scope = self.counter_styles.scope(node, pseudo, LonghandId::Content);
                self.eval_content(marker, cv.get_quotes(), scope)
            });
        let (image, symbol) = match content {
            Some(_) => (None, None),
            None => (
                self.doc
                    .with_computed_style(node, |cv| marker_image_size(self.doc, cv))
                    .flatten(),
                symbol_list_style(&marker_style),
            ),
        };
        let is_number = content.is_none() && image.is_none() && symbol.is_none();
        let ordinal = self.current_ordinal;
        let styles = &mut self.counter_styles;
        let text = content.or_else(|| format_marker(&marker_style, ordinal, styles));
        if is_number && text.as_ref().is_some_and(|text| !text.is_empty()) {
            self.note_number();
        }
        if let Some(marker) = self.alloc_marker_box(
            node,
            style,
            marker_pseudo,
            inside,
            text.unwrap_or_default(),
            image,
            symbol,
        ) {
            self.child_stack.push(marker);
        }
    }

    fn note_number(&mut self) {
        let list = self.ordinals.list().map(|(list, _)| list);
        self.tree.counters_mut().note_number(list);
        self.has_loose_numbers |= self.ordinals.are_loose();
    }

    /// Allocate the marker box of a list item from its resolved content. `marker_pseudo` is the
    /// item's `::marker` style when one matched; a pseudo-element list item passes `None`.
    #[allow(clippy::too_many_arguments)]
    fn alloc_marker_box(
        &mut self,
        node: NodeId,
        style: StyleId,
        marker_pseudo: Option<BoxStyle>,
        inside: bool,
        text: String,
        image: Option<NaturalSize>,
        symbol: Option<ListStyleType>,
    ) -> Option<BoxId> {
        if image.is_none() && text.is_empty() {
            return None;
        }
        let mut text = text;
        let base_style = match marker_pseudo {
            Some(marker) => self.tree.push_style(marker),
            None => style,
        };
        let text_style = self.text_style_for(base_style);
        let marker = if let Some(image) = image {
            self.alloc_marker_image(image, text_style, inside)
        } else {
            if !inside && symbol.is_some() {
                text.truncate(text.trim_end().len());
            }
            let marker_text_style = self.marker_text_style(text_style, inside, symbol);
            self.tree.alloc_synthetic_text(text, marker_text_style)
        };
        if !inside {
            if let Some(node) = self.tree.get_mut(marker) {
                node.flags |= BOX_FLAG_OUTSIDE_MARKER;
            }
        }
        self.tree
            .set_pseudo_source(marker, node, PseudoElement::Marker);
        Some(marker)
    }

    #[cold]
    #[inline(never)]
    fn marker_text_style(
        &mut self,
        base: StyleId,
        inside: bool,
        symbol: Option<ListStyleType>,
    ) -> StyleId {
        let mut style = if inside {
            self.tree.style_by_id(base).clone()
        } else {
            let mut style = BoxStyle::inherited_for_anonymous(
                self.tree.style_by_id(base),
                DisplayMode::InlineBlock,
            );
            style.position = PositionKind::Absolute;
            style.text_align = TextAlign::Start;
            style.set_text_indent(LengthPct::Px(0.0));
            style
        };
        if !inside || symbol.is_some() {
            style.white_space = WhiteSpaceMode::Pre;
        }
        style.set_list_style_type(symbol.unwrap_or(ListStyleType::None));
        self.tree.push_style(style)
    }

    /// The marker of a list item, which is `node` or its `pseudo`. `style` is only read when there
    /// is no computed style, because a box style does not keep names and strings.
    fn marker_style_for(
        &mut self,
        node: NodeId,
        pseudo: Option<PseudoElement>,
        style: StyleId,
    ) -> MarkerStyle {
        let computed = match pseudo {
            Some(pseudo) => self.doc.probe_pseudo_style(node, pseudo),
            None => self.doc.computed_style(node),
        };
        let Some(computed) = computed else {
            return marker_style_from_box(self.tree.style_by_id(style).list_style_type());
        };
        let author = &mut self.counter_styles;
        let scope = author.scope(node, pseudo, LonghandId::ListStyleType);
        marker_style_from_computed(&computed.get_list().list_style_type.0, scope, author)
    }

    /// The image is a replaced box so that line layout stands it on the baseline. Its end margin
    /// is the gap before the item's text, which stays when the marker is inside.
    fn alloc_marker_image(&mut self, natural: NaturalSize, base: StyleId, inside: bool) -> BoxId {
        let (display, position) = if inside {
            (DisplayMode::InlineBlock, PositionKind::Static)
        } else {
            (DisplayMode::Block, PositionKind::Absolute)
        };
        let mut style = BoxStyle::inherited_for_anonymous(self.tree.style_by_id(base), display);
        style.position = position;
        let gap = LogicalEdges {
            inline_end: IMAGE_MARKER_GAP,
            ..LogicalEdges::default()
        }
        .to_physical(style.writing_mode, style.direction);
        style.margin = [gap.top, gap.right, gap.bottom, gap.left].map(LengthPctAuto::Px);
        style.set_list_style_type(ListStyleType::None);
        let style_id = self.tree.push_style(style);
        let meta = natural_meta(natural.width, natural.height, natural.aspect_ratio, false);
        self.alloc_replaced_box(None, style_id, meta, BOX_FLAG_MARKER_IMAGE)
    }

    fn box_kind(&self, id: BoxId) -> Option<BoxKind> {
        self.tree.get(id).map(|node| node.kind)
    }

    fn alloc_anonymous(&mut self, kind: BoxKind, base_style: StyleId) -> BoxId {
        let display = match kind {
            BoxKind::Table => DisplayMode::Table,
            BoxKind::TableRow => DisplayMode::TableRow,
            BoxKind::TableCell => DisplayMode::TableCell,
            _ => DisplayMode::Block,
        };
        self.alloc_anonymous_display(kind, base_style, display)
    }

    fn alloc_anonymous_display(
        &mut self,
        kind: BoxKind,
        base_style: StyleId,
        display: DisplayMode,
    ) -> BoxId {
        let style_id = if let Some(&cached) = self.anonymous_style_cache.get(&(base_style, display))
        {
            cached
        } else {
            let parent = self.tree.style_by_id(base_style);
            let mut style = BoxStyle::inherited_for_anonymous(parent, display);
            if kind == BoxKind::Table {
                style.set_border_collapse(parent.border_collapse());
                style.set_border_spacing(parent.border_spacing());
            }
            let id = self.tree.push_style(style);
            self.anonymous_style_cache.insert((base_style, display), id);
            id
        };
        self.tree.alloc_box(BoxNode::new(kind, None, style_id))
    }

    fn wrap_box(&mut self, child: BoxId, kind: BoxKind, base_style: StyleId) -> BoxId {
        let wrapper = self.alloc_anonymous(kind, base_style);
        self.tree.append_child(wrapper, child);
        wrapper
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

/// An image with no picture and text to show renders an icon and that text, not a replaced box.
pub(crate) fn shows_alt_text(doc: &Document, node: NodeId, el: &ElementData) -> bool {
    image_without_picture(doc, node, el) && image_alt_text(doc, node).is_some()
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

fn populate_image_without_picture(doc: &Document, node: NodeId, meta: &mut BoxMetadata) {
    let alt_empty = doc
        .attr(node, &LocalName::from("alt"))
        .is_some_and(str::is_empty);
    let src = doc.attr(node, &LocalName::from("src")).unwrap_or("");
    let (width, height) = if alt_empty || src.is_empty() {
        (0.0, 0.0)
    } else {
        (16.0, 16.0)
    };
    meta.natural_width = Some(width);
    meta.natural_height = Some(height);
    meta.aspect_ratio = None;
}

const CANVAS_SIZE: (u32, u32) = (300, 150);

fn parse_html_integer(value: Option<&str>, default: u32) -> u32 {
    let Some(value) = value else {
        return default;
    };
    let trimmed = value.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let trimmed = trimmed.strip_prefix('+').unwrap_or(trimmed);
    let digits = trimmed
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(trimmed.len());
    let parsed = trimmed[..digits].parse::<u32>().ok();
    match parsed {
        Some(value) if (1..=i32::MAX as u32).contains(&value) => value,
        _ => default,
    }
}

fn text_field_width(average: f32, ascent: f32, chars: u32) -> f32 {
    let chars = chars.max(1) as f32;
    let width = (average * (chars - 1.0)).ceil() + ascent;
    width.is_finite().then_some(width).unwrap_or(0.0)
}

/// One option row: at least 1.2em, the option's normal line height, plus 1px padding.
fn listbox_row_height(base: &BoxStyle, fonts: Option<&FontRegistry>) -> f32 {
    // The option's computed line-height is `normal`, not the select's inherited value.
    let (_, _, line) = crate::fc::inline::text_field_metrics(fonts, base);
    line.max(base.font_size * 1.2) + 1.0
}

/// About how wide date and time inputs are. Layout measures their text for the exact width.
/// Their inner field wrapper adds 2px of height. The picker icon is a little taller than 1em.
fn date_time_intrinsic(kind: &str, style: &BoxStyle, fonts: Option<&FontRegistry>) -> (f32, f32) {
    let (slope, offset) = match kind {
        "date" => (8.2, 10.0),
        "time" => (4.05, 18.0),
        "week" => (10.0, 8.0),
        "month" => (10.6, 8.0),
        _ => (12.4, 14.0),
    };
    let (_, _, height) = crate::fc::inline::text_field_metrics(fonts, style);
    let line = style.line_height.unwrap_or(height);
    let height = line.max(style.font_size + 2.0) + 2.0;
    (slope * style.font_size + offset, height)
}

fn text_input_intrinsic(
    doc: &Document,
    node: NodeId,
    style: &BoxStyle,
    fonts: Option<&FontRegistry>,
) -> (f32, f32) {
    let size = parse_html_integer(doc.attr(node, &LocalName::from("size")), 20);
    let (average, ascent, height) = crate::fc::inline::text_field_metrics(fonts, style);
    // A line height below the font size counts as `normal`.
    let own = style.line_height.filter(|&line| line > style.font_size);
    (
        text_field_width(average, ascent, size),
        own.unwrap_or(height),
    )
}

fn textarea_intrinsic(
    doc: &Document,
    node: NodeId,
    style: &BoxStyle,
    fonts: Option<&FontRegistry>,
) -> (f32, f32) {
    let cols = parse_html_integer(doc.attr(node, &LocalName::from("cols")), 20);
    let rows = parse_html_integer(doc.attr(node, &LocalName::from("rows")), 2);
    let (average, _ascent, height) = crate::fc::inline::text_field_metrics(fonts, style);
    let height = style.line_height.unwrap_or(height);
    let gutter = match style.overflow_y {
        crate::style_extract::OverflowMode::Auto | crate::style_extract::OverflowMode::Scroll => {
            16.0
        }
        _ => 0.0,
    };
    let width = (average * cols as f32).ceil() + gutter;
    let width = width.is_finite().then_some(width).unwrap_or(0.0);
    (width, height * rows as f32)
}

pub(crate) fn populate_replaced_metadata(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    meta: &mut BoxMetadata,
    style: &BoxStyle,
    fonts: Option<&FontRegistry>,
) {
    let image_no_picture = image_without_picture(doc, node, el);
    let has_natural_size = match el.replaced() {
        Some(ReplacedData::Image(image)) if image_no_picture || image.failed => {
            populate_image_without_picture(doc, node, meta);
            true
        }
        Some(ReplacedData::Image(image)) if !image.loaded && is_html_img(doc, el) => {
            let known = image.natural_width > 0.0 && image.natural_height > 0.0;
            meta.natural_width = Some(if known { image.natural_width } else { 0.0 });
            meta.natural_height = Some(if known { image.natural_height } else { 0.0 });
            meta.aspect_ratio = None;
            true
        }
        Some(ReplacedData::Image(image)) => {
            let zoom = doc
                .with_computed_style(node, |cv| cv.effective_zoom.value())
                .unwrap_or(1.0);
            set_natural_dimensions(
                meta,
                image.natural_width * zoom,
                image.natural_height * zoom,
            );
            image.natural_width > 0.0 && image.natural_height > 0.0
        }
        Some(ReplacedData::Svg(snapshot)) => {
            meta.natural_width = snapshot.natural_width.or(meta.natural_width);
            meta.natural_height = snapshot.natural_height.or(meta.natural_height);
            meta.aspect_ratio = snapshot.aspect_ratio.or(meta.aspect_ratio);
            false
        }
        Some(ReplacedData::Canvas { width, height, .. }) => {
            set_canvas_size(meta, *width as f32, *height as f32);
            true
        }
        Some(ReplacedData::Iframe { width, height }) => {
            set_u32_dimensions(meta, *width, *height);
            false
        }
        Some(ReplacedData::FormControl(state)) => {
            meta.is_form_control = true;
            let (width, height) = form_control_intrinsic(doc, node, state, style, fonts);
            set_natural_dimensions(meta, width, height);
            width > 0.0 && height > 0.0
        }
        // A canvas without a context still has a natural size, which its attributes override.
        None if &**doc.tag_name(el) == "canvas" => {
            let mut size = (Some(CANVAS_SIZE.0 as f32), Some(CANVAS_SIZE.1 as f32));
            apply_dimension_attr(doc, node, "width", &mut size.0);
            apply_dimension_attr(doc, node, "height", &mut size.1);
            set_canvas_size(meta, size.0.unwrap_or(0.0), size.1.unwrap_or(0.0));
            true
        }
        None if &**doc.tag_name(el) == "object" => {
            if let Some((width, height)) = object_natural_size(doc, node) {
                meta.natural_width = Some(width);
                meta.natural_height = Some(height);
                true
            } else {
                false
            }
        }
        None if image_no_picture => {
            populate_image_without_picture(doc, node, meta);
            true
        }
        None if is_html_img(doc, el) => {
            meta.natural_width = Some(0.0);
            meta.natural_height = Some(0.0);
            meta.aspect_ratio = None;
            true
        }
        None => {
            apply_default_form_control(doc, node, el, meta, style, fonts);
            meta.is_form_control && meta.natural_width.is_some() && meta.natural_height.is_some()
        }
    };
    meta.has_natural_size = has_natural_size;
    // On other elements these attributes are presentational hints, which auto and revert undo.
    if matches!(&**doc.tag_name(el), "canvas" | "svg") {
        apply_dimension_attr(doc, node, "width", &mut meta.natural_width);
        apply_dimension_attr(doc, node, "height", &mut meta.natural_height);
    }
    if el.ns().is_svg() {
        if let Some(zoom) = doc.with_computed_style(node, |cv| cv.effective_zoom.value()) {
            if zoom != 1.0 {
                meta.natural_width = meta.natural_width.map(|value| value * zoom);
                meta.natural_height = meta.natural_height.map(|value| value * zoom);
            }
        }
    }
    apply_svg_view_box(doc, node, el, meta);
    meta.is_compressible = meta.is_form_control && is_compressible(doc, node, el);
    meta.is_color_input = meta.is_form_control && is_color_input(doc, node, el);
    let ratio = if meta.is_form_control {
        None
    } else if (&**doc.tag_name(el) == "object" && meta.aspect_ratio.is_none()) || image_no_picture {
        meta.aspect_ratio
    } else {
        meta.aspect_ratio.or_else(|| {
            let (width, height) = (meta.natural_width?, meta.natural_height?);
            (width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0)
                .then_some(width / height)
        })
    };
    meta.aspect_ratio = ratio;
}

fn apply_default_form_control(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    meta: &mut BoxMetadata,
    style: &BoxStyle,
    fonts: Option<&FontRegistry>,
) {
    let input_type = doc.attr(node, &LocalName::from("type")).unwrap_or("");
    let input_type = input_type.to_ascii_lowercase();
    if input_type == "hidden" {
        return;
    }
    let size = match (&**doc.tag_name(el), input_type.as_str()) {
        ("input", "checkbox" | "radio") => checkable_size(doc, node),
        ("input", "range") => range_size(),
        ("input", "button" | "submit" | "reset" | "image") => BUTTON_SIZE,
        ("input", "date" | "time" | "week" | "month" | "datetime-local") => {
            date_time_intrinsic(input_type.as_str(), style, fonts)
        }
        ("input", "file") => {
            let line = crate::fc::file_input::file_line(doc, node, fonts, style);
            (line.width, line.above + line.below)
        }
        ("input", "color") => COLOR_SIZE,
        ("input", _) => text_input_intrinsic(doc, node, style, fonts),
        ("textarea", _) => textarea_intrinsic(doc, node, style, fonts),
        ("select", _) => SELECT_SIZE,
        ("button", _) => BUTTON_SIZE,
        _ => return,
    };
    meta.is_form_control = true;
    set_natural_dimensions(meta, size.0, size.1);
}

fn form_control_intrinsic(
    doc: &Document,
    node: NodeId,
    state: &FormControlState,
    style: &BoxStyle,
    fonts: Option<&FontRegistry>,
) -> (f32, f32) {
    match state {
        FormControlState::TextInput { .. } => text_input_intrinsic(doc, node, style, fonts),
        FormControlState::TextArea { .. } => textarea_intrinsic(doc, node, style, fonts),
        FormControlState::Checkbox { .. } | FormControlState::Radio { .. } => {
            checkable_size(doc, node)
        }
        FormControlState::Range { .. } => range_size(),
        FormControlState::Select { .. } => SELECT_SIZE,
        FormControlState::Button { .. } => BUTTON_SIZE,
    }
}

/// Whether a percentage width can make a control narrower than its content. Buttons, check boxes
/// and date fields keep the width of theirs.
fn is_compressible(doc: &Document, node: NodeId, el: &ElementData) -> bool {
    if &**doc.tag_name(el) != "input" {
        return matches!(&**doc.tag_name(el), "select" | "textarea");
    }
    let kind = doc.attr(node, &local_name!("type")).unwrap_or("");
    !matches!(
        kind.to_ascii_lowercase().as_str(),
        "checkbox"
            | "radio"
            | "button"
            | "submit"
            | "reset"
            | "image"
            | "date"
            | "time"
            | "week"
            | "month"
            | "datetime-local"
    )
}

fn is_color_input(doc: &Document, node: NodeId, el: &ElementData) -> bool {
    el.ns().is_html()
        && *doc.tag_name(el) == local_name!("input")
        && doc
            .attr(node, &local_name!("type"))
            .is_some_and(|kind| kind.eq_ignore_ascii_case("color"))
}

pub(crate) fn is_checkable(doc: &Document, node: NodeId, el: &ElementData) -> bool {
    el.ns().is_html()
        && *doc.tag_name(el) == local_name!("input")
        && doc.attr(node, &local_name!("type")).is_some_and(|kind| {
            kind.eq_ignore_ascii_case("checkbox") || kind.eq_ignore_ascii_case("radio")
        })
}

/// Without its native look a checkbox or radio button is an empty box.
fn checkable_size(doc: &Document, node: NodeId) -> (f32, f32) {
    if crate::fc::inline::has_native_look(doc, node) {
        CHECKBOX_SIZE
    } else {
        (0.0, 0.0)
    }
}

fn range_size() -> (f32, f32) {
    (RANGE_WIDTH, RANGE_HEIGHT)
}

fn natural_meta(
    width: Option<f32>,
    height: Option<f32>,
    aspect_ratio: Option<f32>,
    has_natural_size: bool,
) -> BoxMetadata {
    BoxMetadata {
        natural_width: width,
        natural_height: height,
        aspect_ratio,
        has_natural_size,
        col_span: 1,
        row_span: 1,
        ..BoxMetadata::default()
    }
}

fn set_natural_dimensions(meta: &mut BoxMetadata, width: f32, height: f32) {
    // A control can be empty. For other elements zero means that the size is not known.
    let is_control = meta.is_form_control;
    let valid = |value: f32| value.is_finite() && (value > 0.0 || (is_control && value == 0.0));
    meta.natural_width = valid(width).then_some(width);
    meta.natural_height = valid(height).then_some(height);
    if valid(width) && valid(height) && !is_control {
        meta.aspect_ratio = Some(width / height);
    }
}

fn set_u32_dimensions(meta: &mut BoxMetadata, width: u32, height: u32) {
    set_natural_dimensions(meta, width as f32, height as f32);
}

/// A canvas can be empty, and then has no ratio.
fn set_canvas_size(meta: &mut BoxMetadata, width: f32, height: f32) {
    meta.natural_width = Some(width);
    meta.natural_height = Some(height);
    meta.aspect_ratio = (width > 0.0 && height > 0.0).then(|| width / height);
}

fn apply_dimension_attr(doc: &Document, node: NodeId, name: &str, target: &mut Option<f32>) {
    let attr = LocalName::from(name);
    let raw = doc.attr(node, &attr).unwrap_or("");
    let raw = raw.trim().trim_end_matches("px").trim_end_matches("PX");
    let parsed = raw.parse::<f32>().ok();
    let size = parsed.filter(|size| size.is_finite() && *size >= 0.0);
    *target = size.or(*target);
}

#[cold]
#[inline(never)]
fn apply_svg_view_box(doc: &Document, node: NodeId, el: &ElementData, meta: &mut BoxMetadata) {
    if meta.aspect_ratio.is_some() || &**doc.tag_name(el) != "svg" {
        return;
    }
    let raw = doc.attr(node, &LocalName::from("viewBox"));
    let raw = raw.or_else(|| doc.attr(node, &LocalName::from("viewbox")));
    let Some(raw) = raw else {
        return;
    };
    let parts = raw.split(|c: char| c.is_ascii_whitespace() || c == ',');
    let mut parts = parts.filter_map(|part| part.parse::<f32>().ok());
    let (Some(width), Some(height)) = (parts.nth(2), parts.next()) else {
        return;
    };
    if width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0 {
        meta.aspect_ratio = Some(width / height);
    }
}

fn inline_content_style_of(base: &BoxStyle) -> BoxStyle {
    let mut cloned = base.clone();
    cloned.display = DisplayMode::Inline;
    cloned.position = PositionKind::Static;
    cloned.float = FloatSide::None;
    cloned.vertical_align = VerticalAlign::Baseline;
    let text_box = cloned.text_box().without_trim();
    cloned.keep_inherited_rare();
    cloned.set_text_box(text_box);
    cloned.margin = [LengthPctAuto::Px(0.0); 4];
    cloned.border = [0.0; 4];
    cloned.width = LengthPctAuto::Auto;
    cloned.height = LengthPctAuto::Auto;
    cloned
}

pub(crate) fn inline_text_style_id(tree: &mut BoxTree, base_id: StyleId) -> StyleId {
    let base = tree.style_by_id(base_id);
    if base.display == DisplayMode::Inline
        && base.position == PositionKind::Static
        && base.float == FloatSide::None
    {
        return base_id;
    }
    if let Some(cached) = tree.inline_text_style(base_id) {
        return cached;
    }
    let id = tree.push_style(inline_content_style_of(base));
    tree.cache_inline_text_style(base_id, id);
    id
}

fn intern_box_style(tree: &mut BoxTree, key: usize, style: BoxStyle) -> StyleId {
    let hash = style.hash64();
    let id = tree
        .find_style_with_hash(&style, hash)
        .unwrap_or_else(|| tree.push_style_hashed(style, hash));
    tree.cache_computed_style(key, id);
    id
}

/// Kept out of the recursion over the elements, so deep trees use less stack.
#[inline(never)]
fn add_element_style(
    tree: &mut BoxTree,
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    computed: &ComputedValues,
) -> StyleId {
    let style = element_box_style(doc, node, el, computed);
    // Elements that were styled one at a time have equal styles at other addresses.
    intern_box_style(tree, computed as *const _ as usize, style)
}

/// The box style of `el`, with what its element or display type changes in the computed style.
#[cold]
#[inline(never)]
pub(crate) fn apply_native_control_style(style: &mut BoxStyle) {
    style.set_padding([LengthPct::Px(0.0); 4]);
    style.border = [0.0; 4];
}

#[cold]
#[inline(never)]
fn apply_ruby_display(
    doc: &Document,
    el: &ElementData,
    computed: &ComputedValues,
    style: &mut BoxStyle,
) {
    let default = default_display_for_element(doc, el);
    let inside_ruby = computed
        .flags
        .contains(style::computed_value_flags::ComputedValueFlags::SHOULD_SUPPRESS_LINEBREAK);
    style.display = if default == DisplayMode::Block && inside_ruby {
        DisplayMode::InlineBlock
    } else {
        default
    };
}

#[cold]
#[inline(never)]
pub(crate) fn button_align_content(style: &mut BoxStyle) {
    style.set_align_content(AlignValue::Center);
    if let Some(rare) = style.rare.as_mut().filter(|rare| rare.align_content_unsafe) {
        Arc::make_mut(rare).align_content_unsafe = false;
    }
}

fn is_internal_table_or_ruby(display: StyloDisplay) -> bool {
    matches!(
        display.outside(),
        DisplayOutside::InternalTable | DisplayOutside::InternalRuby
    ) || matches!(display, StyloDisplay::TableCaption)
}

pub(crate) fn element_box_style(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    computed: &ComputedValues,
) -> BoxStyle {
    let mut style = extract_box_style(computed);
    // The native look of a checkbox or radio button leaves no room for padding or a border.
    if computed.get_box().appearance != Appearance::None && is_checkable(doc, node, el) {
        apply_native_control_style(&mut style);
    }
    let display = *computed.get_box().get_display();
    if is_replaced_tag(doc, el) && is_internal_table_or_ruby(display) {
        style.display = DisplayMode::InlineBlock;
    } else if matches!(
        display,
        StyloDisplay::RubyBase | StyloDisplay::RubyBaseContainer | StyloDisplay::RubyTextContainer
    ) {
        apply_ruby_display(doc, el, computed, &mut style);
    }
    // CSS 2.1 §17.6.2: the collapsing border model ignores table padding.
    if matches!(style.display, DisplayMode::Table | DisplayMode::InlineTable)
        && style.border_collapse() == BorderCollapse::Collapse
    {
        style.set_padding([LengthPct::Px(0.0); 4]);
    }
    if display.inside() == DisplayInside::WebkitBox {
        style.display = DisplayMode::Flex;
        let flex_direction = match computed.get_xul().slow_clone__moz_box_orient() {
            BoxOrient::Vertical => FlexDirection::Column,
            _ => FlexDirection::Row,
        };
        style.set_flex_direction(flex_direction);
    }
    if style.display == DisplayMode::Inline && el.ns().is_html() {
        style.display = inline_display_of(doc, el);
    }
    // A button that is not a flex or grid container centres its content in the block axis.
    let flows = !matches!(
        style.display,
        DisplayMode::Flex | DisplayMode::InlineFlex | DisplayMode::Grid | DisplayMode::InlineGrid
    );
    if flows && el.ns().is_html() && *doc.tag_name(el) == local_name!("button") {
        button_align_content(&mut style);
    }
    style
}

fn computed_style_id(tree: &mut BoxTree, doc: &Document, node: NodeId) -> Option<StyleId> {
    doc.with_computed_style(node, |computed| {
        let key = computed as *const _ as usize;
        let style = match doc.element(node) {
            Some(el) => element_box_style(doc, node, el, computed),
            None => extract_box_style(computed),
        };
        if let Some(existing) = tree.style_id_for_computed(key) {
            if tree.style_by_id(existing) == &style {
                return existing;
            }
        }
        intern_box_style(tree, key, style)
    })
}

pub(crate) fn marker_style_from_computed(
    value: &CounterStyle,
    scope: NodeId,
    author: &mut AuthorCounterStyles<'_>,
) -> MarkerStyle {
    match value {
        CounterStyle::String(text) => return MarkerStyle::Text(text.to_string()),
        CounterStyle::None => return MarkerStyle::None,
        CounterStyle::Name(_) | CounterStyle::Symbols { .. } => {}
    }
    let value = counter_style_ref(value);
    match (author.find(&value, scope), &value) {
        (Some(style), _) => MarkerStyle::Author(style),
        (None, CounterStyleRef::Name(name)) => MarkerStyle::from_name(name),
        (None, CounterStyleRef::Symbols { .. }) => MarkerStyle::None,
    }
}

/// The built-in symbol `marker` draws, which layout sizes by its kind when it is outside. An
/// author style is text even when it extends a symbol, because its rule can change that text.
pub(crate) fn symbol_list_style(marker: &MarkerStyle) -> Option<ListStyleType> {
    let MarkerStyle::BuiltIn(kind) = marker else {
        return None;
    };
    match kind {
        CounterStyleKind::Disc => Some(ListStyleType::Disc),
        CounterStyleKind::Circle => Some(ListStyleType::Circle),
        CounterStyleKind::Square => Some(ListStyleType::Square),
        CounterStyleKind::DisclosureOpen => Some(ListStyleType::DisclosureOpen),
        CounterStyleKind::DisclosureClosed => Some(ListStyleType::DisclosureClosed),
        _ => None,
    }
}

/// Natural size of the image that replaces the marker text of a list item with this style.
/// `None` falls back to `list-style-type`: no image, or one still loading, failed or unsupported.
pub(crate) fn marker_image_size(doc: &Document, item: &ComputedValues) -> Option<NaturalSize> {
    match &item.get_list().list_style_image {
        Image::Url(url) => doc.marker_image_size(url.url()?.as_str()),
        Image::Gradient(_) | Image::Image(_) => Some(NaturalSize::default()),
        _ => None,
    }
}

pub(crate) fn marker_style_from_box(value: ListStyleType) -> MarkerStyle {
    let kind = match value {
        ListStyleType::None => return MarkerStyle::None,
        ListStyleType::Disc => CounterStyleKind::Disc,
        ListStyleType::Circle => CounterStyleKind::Circle,
        ListStyleType::Square => CounterStyleKind::Square,
        ListStyleType::Decimal | ListStyleType::Other => CounterStyleKind::Decimal,
        ListStyleType::DecimalLeadingZero => CounterStyleKind::DecimalLeadingZero,
        ListStyleType::LowerRoman => CounterStyleKind::LowerRoman,
        ListStyleType::UpperRoman => CounterStyleKind::UpperRoman,
        ListStyleType::LowerAlpha => CounterStyleKind::LowerAlpha,
        ListStyleType::UpperAlpha => CounterStyleKind::UpperAlpha,
        ListStyleType::LowerGreek => CounterStyleKind::LowerGreek,
        ListStyleType::Armenian => CounterStyleKind::Armenian,
        ListStyleType::Georgian => CounterStyleKind::Georgian,
        ListStyleType::DisclosureOpen => CounterStyleKind::DisclosureOpen,
        ListStyleType::DisclosureClosed => CounterStyleKind::DisclosureClosed,
    };
    MarkerStyle::BuiltIn(kind)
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

/// Refresh styles of layout-dirty boxes in place for incremental layout.
/// Whether any laid-out form control's intrinsic metadata disagrees with the DOM.
pub fn form_control_metadata_changed(
    tree: &BoxTree,
    doc: &Document,
    fonts: Option<&FontRegistry>,
) -> bool {
    for &id in tree.form_controls() {
        let Some(node) = tree.get(id) else {
            continue;
        };
        let Some(nid) = node.node_id else {
            continue;
        };
        let Some(el) = doc.element(nid) else {
            continue;
        };
        if node.kind != BoxKind::Replaced {
            if base_select::has_old_label(tree, doc, id, nid) {
                return true;
            }
            continue;
        }
        let style = tree.style_by_id(node.style_id);
        let mut fresh = BoxMetadata {
            col_span: 1,
            row_span: 1,
            ..BoxMetadata::default()
        };
        populate_replaced_metadata(doc, nid, el, &mut fresh, style, fonts);
        let old = tree.meta_of(id, node);
        if old.natural_width != fresh.natural_width
            || old.natural_height != fresh.natural_height
            || old.aspect_ratio != fresh.aspect_ratio
            || old.has_natural_size != fresh.has_natural_size
            || old.is_form_control != fresh.is_form_control
            || old.is_compressible != fresh.is_compressible
            || old.is_color_input != fresh.is_color_input
        {
            return true;
        }
    }
    false
}

fn shadow_boxes_stale(tree: &BoxTree, doc: &Document) -> bool {
    let Some(root) = tree.root() else {
        return false;
    };
    let mut flat = FxHashSet::default();
    let mut stack = vec![doc.root()];
    while let Some(node) = stack.pop() {
        if !flat.insert(node) {
            continue;
        }
        for_each_flat_child(doc, node, |child| stack.push(child));
    }
    let mut boxes = vec![root];
    while let Some(id) = boxes.pop() {
        let Some(node) = tree.get(id) else {
            continue;
        };
        if let Some(nid) = node.node_id {
            if !flat.contains(&nid) {
                return true;
            }
        }
        boxes.extend(tree.children(id));
    }
    false
}

fn style_is_list_item(tree: &BoxTree, style_id: StyleId) -> bool {
    let style = tree.style_by_id(style_id);
    style.display == DisplayMode::ListItem || style.is_inline_list_item()
}

fn element_is_list_item(doc: &Document, node: NodeId) -> bool {
    doc.with_computed_style(node, |cv| cv.get_box().display.is_list_item())
        .unwrap_or(false)
}

/// Give layout-dirty boxes their new styles and return the boxes whose style changed, or `None`
/// if the change needs other boxes. The styles are unchanged then, and the caller builds a tree.
#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub fn sync_dirty_styles(tree: &mut BoxTree, doc: &Document) -> Option<Vec<BoxId>> {
    let result = sync_dirty_styles_inner(tree, doc);
    tree.clear_computed_style_cache();
    result
}

fn sync_dirty_styles_inner(tree: &mut BoxTree, doc: &Document) -> Option<Vec<BoxId>> {
    tree.clear_computed_style_cache();
    if doc.has_shadow_roots() && shadow_boxes_stale(tree, doc) {
        return None;
    }
    let Some(root) = tree.root() else {
        return Some(Vec::new());
    };
    let mut updates: Vec<(BoxId, StyleId)> = Vec::new();
    let mut stack = vec![(root, false, false)];
    while let Some((id, ancestor_dirty, dirty_subtree)) = stack.pop() {
        let Some(node) = tree.get(id) else {
            continue;
        };
        let node_id = node.node_id;
        let kind = node.kind;
        let style_id = node.style_id;
        let parent_style = node.parent.and_then(|p| tree.get(p)).map(|p| p.style_id);
        let mut descend = node_id.is_none();
        let mut child_dirty = ancestor_dirty;
        let mut child_subtree = dirty_subtree;
        if let Some(nid) = node_id {
            let dirty = doc.is_layout_dirty(nid);
            let dirty_desc = doc.has_dirty_layout_descendants(nid);
            descend |= dirty || dirty_desc;
            child_dirty |= dirty;
            child_subtree |= dirty || dirty_desc;
            let restyled = dirty || ancestor_dirty;
            if restyled && tree.text_slice(id, node).is_some() {
                return None;
            }
            if restyled
                && (style_is_list_item(tree, style_id)
                    || (kind != BoxKind::Text && element_is_list_item(doc, nid)))
            {
                return None;
            }
            if restyled && kind == BoxKind::Text {
                let base_id = flat_parent(doc, nid)
                    .and_then(|parent| computed_style_id(tree, doc, parent))
                    .or(parent_style);
                if let Some(base_id) = base_id {
                    let sid = inline_text_style_id(tree, base_id);
                    updates.push((id, sid));
                }
            } else if dirty && (holds_fieldset_content(tree, id) || changes_select(doc, nid, kind))
            {
                return None;
            } else if dirty {
                // Each piece of a split element has its own edges, and edges decide which pieces
                // and lines exist at all.
                if tree.is_split_inline(nid) {
                    return None;
                }
                if tree.skips_auto_children(nid)
                    && doc
                        .with_computed_style(nid, |cv| {
                            *cv.get_content_visibility()
                                != style::values::computed::ContentVisibility::Auto
                        })
                        .unwrap_or(true)
                {
                    return None;
                }
                let sid = computed_style_id(tree, doc, nid);
                // Columns need boxes for inline content, which other blocks lay out directly.
                let was_multicol = tree.style_by_id(style_id).is_multicol();
                if sid.is_some_and(|sid| was_multicol != tree.style_by_id(sid).is_multicol()) {
                    return None;
                }
                updates.extend(sid.map(|sid| (id, sid)));
            }
        } else if ancestor_dirty || (dirty_subtree && kind.is_anonymous_table_box()) {
            return None;
        } else if tree
            .split_block_node(id)
            .is_some_and(|node| doc.is_layout_dirty(node))
        {
            // Pieces of a split element that show nothing have no box, so the element can be
            // known by the box of its blocks alone.
            return None;
        }
        if descend {
            stack.extend(
                tree.children(id)
                    .map(|child| (child, child_dirty, child_subtree)),
            );
        }
    }
    Some(tree.restyle_boxes(updates))
}

/// Whether `node` is a select that has boxes inside or gets them. They follow from its style.
fn changes_select(doc: &Document, node: NodeId, kind: BoxKind) -> bool {
    let Some(el) = doc.element(node) else {
        return false;
    };
    let is_select = el.ns().is_html() && *doc.tag_name(el) == local_name!("select");
    is_select && (kind != BoxKind::Replaced || base_select::is_base_select(doc, node, el))
}

/// Whether the box and its anonymous content share one style, of a flex or grid fieldset.
fn holds_fieldset_content(tree: &BoxTree, id: BoxId) -> bool {
    crate::fc::fieldset::content_container(tree, id).is_some()
}

pub(crate) fn parse_table_span(doc: &Document, node: NodeId, name: &str, max: i64) -> u16 {
    let attr = LocalName::from(name);
    let raw = doc.attr(node, &attr);
    let parsed = raw.and_then(|raw| raw.trim().parse::<i64>().ok());
    let clamped = parsed.map_or(1, |value| value.clamp(1, max));
    u16::try_from(clamped).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wave_dom::Viewport;

    fn parse_doc(html: &str) -> Document {
        let base_url = Document::new().base_url().clone();
        Document::parse_html(html, base_url, Viewport::default())
    }

    fn parse_resolved(html: &str) -> Document {
        let mut doc = parse_doc(html);
        doc.resolve_styles();
        doc
    }

    fn find_by_id(doc: &Document, id: &str) -> NodeId {
        doc.query_selector(doc.root(), &format!("#{id}"))
            .expect("valid selector")
            .expect("element found")
    }

    fn find_box(tree: &BoxTree, node: NodeId) -> Option<BoxId> {
        let root = tree.root()?;
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if tree.get(id).is_some_and(|b| b.node_id == Some(node)) {
                return Some(id);
            }
            stack.extend(tree.children(id));
        }
        None
    }

    fn box_for(tree: &BoxTree, doc: &Document, id: &str) -> BoxId {
        find_box(tree, find_by_id(doc, id)).expect("box for element")
    }

    fn meta_for(tree: &BoxTree, doc: &Document, id: &str) -> BoxMetadata {
        *tree.meta(box_for(tree, doc, id))
    }

    fn child_kinds(tree: &BoxTree, parent: BoxId) -> Vec<BoxKind> {
        tree.children(parent)
            .filter_map(|id| tree.get(id).map(|b| b.kind))
            .collect()
    }

    fn child_texts<'a>(tree: &'a BoxTree, doc: &'a Document, parent: BoxId) -> Vec<&'a str> {
        tree.children(parent)
            .filter_map(|id| tree.text(id, doc))
            .collect()
    }

    fn expect_child(tree: &BoxTree, parent: BoxId, kind: BoxKind) -> BoxId {
        tree.children(parent)
            .find(|&id| tree.get(id).is_some_and(|b| b.kind == kind))
            .expect("child")
    }

    fn marker_text(tree: &BoxTree, doc: &Document, id: &str) -> String {
        let item = box_for(tree, doc, id);
        tree.children(item)
            .find_map(|child| tree.synthetic_text_of(child, tree.get(child)?))
            .unwrap_or_default()
            .to_string()
    }

    fn marker_texts(tree: &BoxTree, doc: &Document, ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| marker_text(tree, doc, id)).collect()
    }

    fn subtree_text(tree: &BoxTree, doc: &Document, id: &str) -> String {
        let mut text = String::new();
        let mut stack = vec![box_for(tree, doc, id)];
        while let Some(current) = stack.pop() {
            if let Some(value) = tree.text(current, doc) {
                text.push_str(value);
            }
            stack.extend(tree.children(current));
        }
        text
    }

    fn pseudo_box(tree: &BoxTree, doc: &Document, id: &str) -> Option<BoxId> {
        let origin = find_by_id(doc, id);
        let mut stack = vec![tree.root()?];
        while let Some(current) = stack.pop() {
            let source = tree.pseudo_box(current);
            if source.is_some_and(|source| source.origin == origin) {
                return Some(current);
            }
            stack.extend(tree.children(current));
        }
        None
    }

    fn pseudo_text(tree: &BoxTree, doc: &Document, id: &str) -> Option<String> {
        let texts = child_texts(tree, doc, pseudo_box(tree, doc, id)?);
        Some(texts.concat())
    }

    #[test]
    fn built_tree_drops_computed_style_addresses() {
        let mut doc = parse_resolved("<div id=\"a\" style=\"width:10px\">x</div>");
        let mut tree = build_box_tree(&doc);
        let node = find_by_id(&doc, "a");
        let key = doc
            .with_computed_style(node, |cv| cv as *const _ as usize)
            .expect("computed style");
        assert_eq!(tree.style_id_for_computed(key), None);
        doc.mark_node_dirty(node, true, true);
        assert!(sync_dirty_styles(&mut tree, &doc).is_some());
        let key = doc
            .with_computed_style(node, |cv| cv as *const _ as usize)
            .expect("computed style");
        assert_eq!(tree.style_id_for_computed(key), None);
    }

    #[test]
    fn mixed_block_and_inline_children_get_anonymous_block_wrappers() {
        let doc = parse_resolved(
            "<div id=\"host\" style=\"display:block\">\
             <p style=\"display:block\">block</p><span>inline</span>tail</div>",
        );
        let tree = build_box_tree(&doc);
        let host = box_for(&tree, &doc, "host");
        assert_eq!(tree.get(host).map(|b| b.kind), Some(BoxKind::Block));
        let kinds = child_kinds(&tree, host);
        assert_eq!(kinds, [BoxKind::Block, BoxKind::AnonymousBlock]);
        let wrapper = tree.children(host).nth(1).expect("wrapper");
        let kinds = child_kinds(&tree, wrapper);
        assert_eq!(kinds, [BoxKind::Inline, BoxKind::Text]);
        assert_eq!(child_texts(&tree, &doc, wrapper), ["tail"]);
    }

    #[test]
    fn adjacent_text_nodes_are_one_grid_item() {
        let doc =
            parse_resolved("<div id=\"host\" style=\"display:grid\">two <!--gap-->words</div>");
        let tree = build_box_tree(&doc);
        let host = box_for(&tree, &doc, "host");
        assert_eq!(child_kinds(&tree, host), [BoxKind::Block]);
        let wrapper = tree.children(host).next().expect("wrapper");
        assert_eq!(child_kinds(&tree, wrapper), [BoxKind::Text, BoxKind::Text]);
    }

    #[test]
    fn display_none_omits_subtree_and_contents_hoists_children() {
        let doc = parse_resolved(
            "<div id=\"host\" style=\"display:block\">\
             <span id=\"hidden\" style=\"display:none\"><b>gone</b></span>\
             <section id=\"contents\" style=\"display:contents\">\
             <em id=\"hoisted\" style=\"display:block\">hoisted</em></section>\
             <span id=\"kept\">kept</span></div>",
        );
        let tree = build_box_tree(&doc);
        assert!(find_box(&tree, find_by_id(&doc, "hidden")).is_none());
        assert!(find_box(&tree, find_by_id(&doc, "contents")).is_none());
        let host = box_for(&tree, &doc, "host");
        let hoisted = box_for(&tree, &doc, "hoisted");
        assert_eq!(tree.get(hoisted).and_then(|b| b.parent), Some(host));
        let kinds = child_kinds(&tree, host);
        assert_eq!(kinds, [BoxKind::Block, BoxKind::AnonymousBlock]);
        let wrapper = tree.children(host).nth(1).expect("wrapper");
        assert_eq!(child_kinds(&tree, wrapper), [BoxKind::Inline]);
    }

    #[test]
    fn closed_details_keeps_content_boxes_in_a_hidden_wrapper() {
        let doc = parse_resolved(
            "<details id=\"closed\">bare<div style=\"display:contents\">\
             <summary id=\"nested\">nested</summary>wrapped</div>\
             <summary id=\"first\">first</summary><summary id=\"second\">second</summary>\
             <span id=\"forced\" style=\"display:block\">forced</span></details>\
             <details id=\"text\">only text</details>\
             <details id=\"open\" open><div style=\"display:contents\">\
             <span id=\"shown\">shown</span></div></details>",
        );
        let tree = build_box_tree(&doc);
        let subtree_text = |id: &str| {
            let mut text = String::new();
            let mut stack = vec![box_for(&tree, &doc, id)];
            while let Some(current) = stack.pop() {
                text.extend(tree.text(current, &doc));
                stack.extend(tree.children(current));
                // The box of an element with only text has no boxes for it.
                let own = tree.get(current).filter(|b| b.is_inline_dom_direct());
                let texts = own.and_then(|b| b.node_id).into_iter();
                text.extend(
                    texts
                        .flat_map(|node| doc.children(node))
                        .filter_map(|id| doc.text(id)),
                );
            }
            text
        };
        let closed = subtree_text("closed");
        for content in ["first", "bare", "nested", "wrapped", "second"] {
            assert!(closed.contains(content), "{content} in closed={closed:?}");
        }
        let closed_box = box_for(&tree, &doc, "closed");
        let first_box = box_for(&tree, &doc, "first");
        assert_eq!(tree.get(first_box).and_then(|b| b.parent), Some(closed_box));
        let wrapper = tree
            .children(closed_box)
            .find(|&id| tree.get(id).is_some_and(|b| b.node_id.is_none()))
            .expect("hidden content wrapper");
        assert!(tree
            .style(wrapper)
            .is_some_and(|style| style.has_size_containment() && style.skips_contents()));
        for content in ["nested", "second", "forced"] {
            assert!(
                find_box(&tree, find_by_id(&doc, content)).is_some(),
                "{content}"
            );
        }
        assert!(subtree_text("text").contains("only text"));
        assert!(find_box(&tree, find_by_id(&doc, "shown")).is_some());
        assert!(subtree_text("open").contains("shown"));
    }

    #[test]
    fn table_fixup_wraps_orphans_raw_text_and_skips_whitespace() {
        let mut doc = parse_doc(
            "<div id=\"host\" style=\"display:block\"></div>\
             <table><tr><td id=\"cell\" style=\"display:table-cell\" \
             colspan=\"2000\" rowspan=\"0\">x</td></tr>\
             <tr><td id=\"rs2\" rowspan=\"2000\">y</td><td id=\"rs7\" rowspan=\"70000\">z</td></tr></table>\
             <div style=\"display:block\">\
             <table id=\"table\" style=\"display:table\">\
             <tbody style=\"display:table-row-group\">\
             <tr id=\"row\" style=\"display:table-row\">\
             <td style=\"display:table-cell\">x</td></tr>\
             </tbody></table></div>",
        );
        let host = find_by_id(&doc, "host");
        let cell = find_by_id(&doc, "cell");
        doc.append_child(host, cell);
        let table_node = find_by_id(&doc, "table");
        let row_node = find_by_id(&doc, "row");
        let raw = doc.create_text("raw");
        let spaces = doc.create_text("   ");
        doc.append_child(table_node, raw);
        doc.append_child(row_node, spaces);
        doc.resolve_styles();

        let tree = build_box_tree(&doc);
        let host = box_for(&tree, &doc, "host");
        let wrapper = expect_child(&tree, host, BoxKind::AnonymousTableWrapper);
        let table = expect_child(&tree, wrapper, BoxKind::Table);
        let row = expect_child(&tree, table, BoxKind::TableRow);
        let cell_box = expect_child(&tree, row, BoxKind::TableCell);
        let meta = *tree.meta(cell_box);
        // A row span of zero goes on to the end of the section.
        assert_eq!((meta.col_span, meta.row_span), (1000, u16::MAX));
        let rs2 = *tree.meta(box_for(&tree, &doc, "rs2"));
        assert_eq!((rs2.col_span, rs2.row_span), (1, 2000));
        let rs7 = *tree.meta(box_for(&tree, &doc, "rs7"));
        assert_eq!((rs7.col_span, rs7.row_span), (1, 65534));
        let table_box = box_for(&tree, &doc, "table");
        let kinds = child_kinds(&tree, table_box);
        assert_eq!(kinds, [BoxKind::TableRowGroup, BoxKind::TableRow]);
        let raw_row = expect_child(&tree, table_box, BoxKind::TableRow);
        let raw_cell = expect_child(&tree, raw_row, BoxKind::TableCell);
        assert_eq!(child_kinds(&tree, raw_cell), [BoxKind::Text]);
        assert_eq!(child_texts(&tree, &doc, raw_cell), ["raw"]);
        let group = expect_child(&tree, table_box, BoxKind::TableRowGroup);
        let row = expect_child(&tree, group, BoxKind::TableRow);
        assert_eq!(child_kinds(&tree, row), [BoxKind::TableCell]);
    }

    #[test]
    fn replaced_elements_populate_metadata() {
        let doc = parse_resolved(
            "<div id=\"host\" style=\"display:block\">\
             <img id=\"pic\" width=\"40\" height=\"20\">\
             <input id=\"txt\"><input id=\"box\" type=\"checkbox\">\
             <input id=\"range\" type=\"range\">\
             <svg id=\"icon\" viewBox=\"0 0 100 50\"></svg></div>",
        );
        let tree = build_box_tree(&doc);
        let pic = meta_for(&tree, &doc, "pic");
        assert_eq!(
            (pic.natural_width, pic.natural_height, pic.aspect_ratio),
            (Some(0.0), Some(0.0), None)
        );
        assert!(!pic.is_form_control);
        assert!(pic.has_natural_size);
        let dims = |id| {
            let meta = meta_for(&tree, &doc, id);
            (meta.natural_width, meta.natural_height)
        };
        let txt = meta_for(&tree, &doc, "txt");
        assert!(txt.is_form_control);
        assert_eq!(dims("txt"), (Some(163.0), Some(14.0)));
        assert_eq!(dims("box"), (Some(13.0), Some(13.0)));
        assert_eq!(dims("range"), (Some(129.0), Some(16.0)));
        assert_eq!(meta_for(&tree, &doc, "icon").aspect_ratio, Some(2.0));
    }

    #[test]
    fn decoded_image_natural_size_sets_flag() {
        let mut doc =
            parse_doc("<div id=\"host\"><img id=\"pic\" width=\"20\" height=\"50\"></div>");
        let pic = find_by_id(&doc, "pic");
        doc.element_mut(pic)
            .expect("img element")
            .ensure_rare()
            .replaced = Some(Box::new(ReplacedData::Image(
            wave_dom::element::ImageResourceState {
                src: "".into(),
                natural_width: 20.0,
                natural_height: 50.0,
                loaded: true,
                dims_only: false,
                request_id: 0,
                failed: false,
            },
        )));
        doc.resolve_styles();
        let tree = build_box_tree(&doc);
        let meta = meta_for(&tree, &doc, "pic");
        assert!(meta.has_natural_size);
        assert_eq!(meta.aspect_ratio, Some(0.4));
    }

    #[test]
    fn anonymous_wrapper_resets_non_inherited_properties() {
        let doc = parse_resolved(
            "<div id=\"host\" style=\"display:block;padding:7px;margin:9px;width:150px;opacity:0.5;font-size:21px;line-height:1.5\">\
             <p style=\"display:block\">block</p><span>inline</span></div>",
        );
        let tree = build_box_tree(&doc);
        let host = box_for(&tree, &doc, "host");
        let wrapper = expect_child(&tree, host, BoxKind::AnonymousBlock);
        let style = tree.style(wrapper).expect("wrapper style");
        assert_eq!(style.display, DisplayMode::Block);
        assert_eq!(style.width, crate::style_extract::LengthPctAuto::Auto);
        assert_eq!(
            style.margin,
            [crate::style_extract::LengthPctAuto::Px(0.0); 4]
        );
        assert_eq!(
            style.padding(),
            [crate::style_extract::LengthPct::Px(0.0); 4]
        );
        assert_eq!(style.opacity(), 1.0);
        assert_eq!(style.font_size, 21.0);
        assert_eq!(style.line_height, Some(31.5));
    }

    #[test]
    fn button_is_a_container_not_a_replaced_leaf() {
        let doc = parse_resolved(
            "<div id=\"host\" style=\"display:block\"><button id=\"btn\"><span style=\"display:block\">Click</span></button></div>",
        );
        let tree = build_box_tree(&doc);
        let button = box_for(&tree, &doc, "btn");
        let node = tree.get(button).expect("button box");
        assert_ne!(node.kind, BoxKind::Replaced);
        assert!(tree.children(button).next().is_some());
    }

    #[test]
    fn a_block_child_splits_its_inline_parent() {
        let doc = parse_resolved(
            "<div id=\"host\" style=\"display:block\"><a id=\"link\">\
             <div id=\"inner\" style=\"display:block\">block</div></a>tail</div>",
        );
        let tree = build_box_tree(&doc);
        let host = box_for(&tree, &doc, "host");
        let inner = box_for(&tree, &doc, "inner");
        let split = tree.get(inner).and_then(|b| b.parent).expect("split block");
        assert_eq!(tree.split_block_node(split), Some(find_by_id(&doc, "link")));
        assert_eq!(tree.get(split).and_then(|b| b.parent), Some(host));
        // The empty piece before the block has no box; the one after it shares a line.
        assert_eq!(
            child_kinds(&tree, host),
            [BoxKind::AnonymousBlock, BoxKind::AnonymousBlock]
        );
        let line = tree.get(split).and_then(|b| b.next_sibling).expect("line");
        assert_eq!(child_kinds(&tree, line), [BoxKind::Inline, BoxKind::Text]);
    }

    #[test]
    fn hidden_input_is_skipped() {
        let doc = parse_resolved(
            "<div id=\"host\" style=\"display:block\"><input id=\"hidden\" type=\"hidden\"></div>",
        );
        let tree = build_box_tree(&doc);
        assert!(find_box(&tree, find_by_id(&doc, "hidden")).is_none());
    }

    #[test]
    fn list_items_get_markers() {
        let doc = parse_resolved("<ul><li id=\"first\">one</li><li id=\"second\">two</li></ul>");
        let tree = build_box_tree(&doc);
        let first = box_for(&tree, &doc, "first");
        assert!(child_texts(&tree, &doc, first)
            .iter()
            .any(|text| text.contains('\u{2022}')));
        let ordered = parse_resolved("<ol><li id=\"one\">one</li><li id=\"two\">two</li></ol>");
        let ordered_tree = build_box_tree(&ordered);
        let second = box_for(&ordered_tree, &ordered, "two");
        assert!(child_texts(&ordered_tree, &ordered, second)
            .iter()
            .any(|text| text.contains("2.")));
    }

    #[test]
    fn contents_pseudo_elements_are_emitted() {
        let doc = parse_resolved(
            "<style>#host::before{content:\"B\"} #host::after{content:\"A\"}</style>\
             <div id=\"wrap\" style=\"display:block\"><div id=\"host\" style=\"display:contents\">\
             <span>mid</span></div></div>",
        );
        let tree = build_box_tree(&doc);
        let wrap = box_for(&tree, &doc, "wrap");
        fn collect<'a>(tree: &'a BoxTree, doc: &'a Document, id: BoxId, out: &mut Vec<&'a str>) {
            if let Some(text) = tree.text(id, doc) {
                out.push(text);
            }
            for child in tree.children(id) {
                collect(tree, doc, child, out);
            }
        }
        let mut texts = Vec::new();
        collect(&tree, &doc, wrap, &mut texts);
        assert_eq!(texts.first().copied(), Some("B"), "texts={texts:?}");
        assert_eq!(texts.last().copied(), Some("A"), "texts={texts:?}");
    }

    #[test]
    fn display_contents_pseudo_content_joins_the_parent_flow() {
        let doc = parse_resolved(
            "<style>#host::before{display:contents;content:\"P\";border:100px solid red}\
             #host::after{display:contents;content:\"S\"}</style>\
             <div id=\"host\" style=\"display:block\">A<span>S</span></div>",
        );
        let tree = build_box_tree(&doc);
        let host = box_for(&tree, &doc, "host");
        assert_eq!(
            child_kinds(&tree, host),
            [BoxKind::Text, BoxKind::Text, BoxKind::Inline, BoxKind::Text]
        );
        assert_eq!(child_texts(&tree, &doc, host), ["P", "A", "S"]);
        let generated = tree.children(host).next().expect("generated text");
        let style = tree.style(generated).expect("generated text style");
        assert_eq!(
            style.border, [0.0; 4],
            "the pseudo's own box properties do not apply"
        );
        assert_eq!(tree.pseudo_origin(generated), None);
        let source = tree.generating_pseudo(generated).expect("text source");
        assert_eq!(
            (source.origin, source.pseudo),
            (find_by_id(&doc, "host"), PseudoElement::Before)
        );
    }

    #[test]
    fn pseudo_boxes_record_their_originating_element() {
        let doc = parse_resolved(
            "<style>#link::after{content:\"\";position:absolute;inset:0}</style>\
             <div id=\"wrap\" style=\"position:relative\">\
             <a id=\"link\" href=\"#\" style=\"display:contents\"></a></div>",
        );
        let tree = build_box_tree(&doc);
        let wrap = box_for(&tree, &doc, "wrap");
        let pseudo = tree.children(wrap).next().expect("pseudo box");
        assert_eq!(tree.get(pseudo).and_then(|b| b.node_id), None);
        assert_eq!(tree.pseudo_origin(pseudo), Some(find_by_id(&doc, "link")));
        assert_eq!(tree.pseudo_origin(wrap), None);
    }

    #[test]
    fn generated_text_boxes_name_the_pseudo_that_styles_them() {
        let doc = parse_resolved(
            "<style>#x::before{content:\"B\"} #x::after{content:\"A\"}</style>\
             <ul><li id=\"x\">item</li></ul>",
        );
        let tree = build_box_tree(&doc);
        let x = box_for(&tree, &doc, "x");
        let mut sources = Vec::new();
        for child in tree.children(x) {
            let text = tree.children(child).next().unwrap_or(child);
            sources.push(tree.generating_pseudo(text).map(|source| source.pseudo));
            if tree.get(child).is_some_and(|b| b.kind == BoxKind::Text) {
                assert_eq!(tree.pseudo_origin(child), None, "hits skip bare text");
            }
        }
        for pseudo in [
            PseudoElement::Before,
            PseudoElement::Marker,
            PseudoElement::After,
        ] {
            assert!(sources.contains(&Some(pseudo)), "{pseudo:?}: {sources:?}");
        }
        assert!(sources.contains(&None), "DOM text: {sources:?}");
    }

    #[test]
    fn text_style_resets_vertical_align() {
        let doc = parse_resolved(
            "<div id=\"host\" style=\"display:block;vertical-align:middle\">a<br>hi</div>",
        );
        let tree = build_box_tree(&doc);
        let host = box_for(&tree, &doc, "host");
        let text_box = tree
            .children(host)
            .find(|&id| {
                tree.get(id)
                    .is_some_and(|b| b.kind == BoxKind::Text && tree.text(id, &doc) == Some("hi"))
            })
            .expect("text box");
        let style = tree.style(text_box).expect("text style");
        assert_eq!(style.vertical_align, VerticalAlign::Baseline);
    }

    #[test]
    fn sync_dirty_text_style_uses_dom_parent_and_reuses_override() {
        let mut doc = parse_resolved(
            "<div id=\"host\" style=\"display:block;font-size:20px\">\
             <p style=\"display:block\">block</p><span id=\"inline\">tail</span></div>",
        );
        let mut tree = build_box_tree(&doc);
        doc.clear_all_layout_dirty();
        let host = find_by_id(&doc, "host");
        let span = find_by_id(&doc, "inline");
        let text_node = doc
            .links(span)
            .and_then(|links| links.first_child())
            .expect("text node");
        assert!(doc.set_attr(
            host,
            LocalName::from("style"),
            wave_dom::element::NamespaceId::None,
            None,
            "display:block;font-size:30px"
        ));
        doc.resolve_styles();
        doc.mark_node_dirty(text_node, true, true);
        let before = tree.style_count();
        let refresh = |tree: &mut BoxTree| {
            if sync_dirty_styles(tree, &doc).is_none() {
                *tree = build_box_tree(&doc);
            }
        };
        refresh(&mut tree);
        let mut stack = vec![tree.root().expect("root")];
        let mut text_box = None;
        while let Some(id) = stack.pop() {
            if tree.get(id).is_some_and(|node| {
                node.kind == BoxKind::Text && tree.text(id, &doc) == Some("tail")
            }) {
                text_box = Some(id);
                break;
            }
            stack.extend(tree.children(id));
        }
        let text_box = text_box.expect("tail text box");
        assert_eq!(
            tree.style(text_box).expect("style").font_size,
            30.0,
            "text style should come from DOM parent"
        );
        let after_first = tree.style_count();
        refresh(&mut tree);
        assert_eq!(tree.style_count(), after_first, "no duplicate styles");
        assert!(after_first <= before + 3);
    }

    #[test]
    fn ordered_list_honors_start_reversed_value_and_styles() {
        let doc = parse_resolved(
            "<ol start=\"4\" style=\"list-style-type:upper-roman\">\
             <li id=\"a\">a</li><li id=\"b\" value=\"9\">b</li><li id=\"c\">c</li></ol>\
             <ol reversed><li id=\"r1\">r1</li><li id=\"r2\">r2</li></ol>\
             <ol style=\"list-style-type:lower-alpha\"><li id=\"l1\">l1</li><li id=\"l2\">l2</li></ol>",
        );
        let tree = build_box_tree(&doc);
        let marker = |id: &str| {
            let li = box_for(&tree, &doc, id);
            child_texts(&tree, &doc, li)
                .into_iter()
                .find(|text| text.ends_with(". "))
                .map(str::to_string)
                .expect("marker text")
        };
        assert_eq!(marker("a"), "IV. ");
        assert_eq!(marker("b"), "IX. ");
        assert_eq!(marker("c"), "X. ");
        assert_eq!(marker("r1"), "2. ");
        assert_eq!(marker("r2"), "1. ");
        assert_eq!(marker("l1"), "a. ");
        assert_eq!(marker("l2"), "b. ");
    }

    #[test]
    fn markers_and_counters_follow_author_counter_styles() {
        let mut doc = parse_resolved(
            "<style>@counter-style paren { system: extends decimal; suffix: ') '; }\
             #b::before { content: counter(list-item, paren) counters(list-item, '.', paren); }\
             </style>\
             <style id=\"last\">@counter-style paren { system: cyclic; symbols: x y; }</style>\
             <style media=\"print\">@counter-style paren { system: extends square; }\
             @counter-style printed { system: extends square; }</style>\
             <ol style=\"list-style-type:paren\"><li id=\"a\">a</li><li id=\"b\">b</li>\
             <li id=\"image\" style=\"list-style-image:linear-gradient(red,red)\">d</li></ol>\
             <ul style=\"list-style-type:printed\"><li id=\"c\">c</li></ul>",
        );
        let tree = build_box_tree(&doc);
        assert_eq!(marker_texts(&tree, &doc, &["a", "b"]), ["x. ", "y. "]);
        assert_eq!(pseudo_text(&tree, &doc, "b").as_deref(), Some("yy"));
        assert_eq!(marker_text(&tree, &doc, "c"), "1. ");
        assert_eq!(
            marker_text(&tree, &doc, "image"),
            "",
            "the image replaces the text"
        );
        let mut children = tree.children(box_for(&tree, &doc, "image"));
        assert!(children.any(|id| tree.get(id).is_some_and(BoxNode::is_marker_image)));

        let last = find_by_id(&doc, "last");
        let epoch = doc.style_epoch();
        assert!(doc.set_stylesheet_disabled(last, true));
        doc.resolve_styles();
        assert_ne!(
            doc.style_epoch(),
            epoch,
            "layout rebuilds boxes on a new epoch"
        );
        let tree = build_box_tree(&doc);
        assert_eq!(marker_texts(&tree, &doc, &["a", "b"]), ["1) ", "2) "]);
        assert_eq!(pseudo_text(&tree, &doc, "b").as_deref(), Some("22"));
    }

    #[test]
    fn marker_pseudo_content_and_outside_position_are_honored() {
        let doc = parse_resolved(
            "<style>#x::marker{content:\"M \";font-size:20px;font-weight:700}</style>\
             <ul style=\"list-style-position:outside\"><li id=\"x\">item</li></ul>\
             <ul style=\"list-style-position:inside\"><li id=\"y\">item</li></ul>",
        );
        let tree = build_box_tree(&doc);
        let x = box_for(&tree, &doc, "x");
        let marker_x = tree
            .children(x)
            .find(|&id| tree.get(id).is_some_and(|b| b.kind == BoxKind::Text))
            .expect("marker text box");
        assert_eq!(tree.text(marker_x, &doc), Some("M "));
        let marker_x_style = tree.style(marker_x).expect("marker style");
        assert_eq!(marker_x_style.position, PositionKind::Absolute);
        assert_eq!(marker_x_style.font_size, 20.0);
        assert_eq!(marker_x_style.font_weight, 700.0);
        let y = box_for(&tree, &doc, "y");
        let marker_y = tree
            .children(y)
            .find(|&id| tree.get(id).is_some_and(|b| b.kind == BoxKind::Text))
            .expect("inside marker");
        assert_eq!(
            tree.style(marker_y).expect("inside style").position,
            PositionKind::Static
        );
    }

    #[test]
    fn pseudo_content_evaluates_counters_and_attr() {
        let doc = parse_resolved(
            "<style>#c::before{content:\"[\" counter(item, upper-roman) \"] \"} \
             #a::before{content:attr(data-tag)}</style>\
             <div id=\"c\" style=\"counter-reset:item 4\">body</div>\
             <div id=\"a\" data-tag=\"hello\">body</div>",
        );
        let tree = build_box_tree(&doc);
        let collect_text = |id: &str| {
            let host = box_for(&tree, &doc, id);
            let mut text = String::new();
            let mut stack = vec![host];
            while let Some(current) = stack.pop() {
                if let Some(value) = tree.text(current, &doc) {
                    text.push_str(value);
                }
                stack.extend(tree.children(current));
            }
            text
        };
        assert!(collect_text("c").contains("[IV] "), "{}", collect_text("c"));
        assert!(collect_text("a").contains("hello"), "{}", collect_text("a"));
    }

    #[test]
    fn attr_content_keeps_the_cascaded_pseudo_style() {
        let mut doc = parse_doc(
            "<style>.badge::after{content:attr(data-count);position:absolute;font-size:20px}\
             </style><link id=\"link\"><p><a id=\"three\" class=\"badge\" data-count=\"3\">x</a>\
             <a id=\"four\" class=\"badge\" data-count=\"4\">x</a>\
             <a id=\"tip\" data-tip=\"Hi\">x</a></p>",
        );
        let link = find_by_id(&doc, "link");
        let linked = "[data-tip]::after{content:attr(data-tip);position:absolute;font-size:20px}";
        doc.add_linked_stylesheet(link, linked, None);
        doc.resolve_styles();
        let tree = build_box_tree(&doc);
        for (id, text) in [("three", "3"), ("four", "4"), ("tip", "Hi")] {
            assert_eq!(pseudo_text(&tree, &doc, id).as_deref(), Some(text), "{id}");
            let after = pseudo_box(&tree, &doc, id).expect("pseudo box");
            let style = tree.style(after).expect("pseudo style");
            assert_eq!(style.position, PositionKind::Absolute, "{id}");
            assert_eq!(style.font_size, 20.0, "{id}");
        }
    }

    #[test]
    fn attr_content_loses_to_the_cascade_winner() {
        let doc = parse_resolved(
            "<style>#none::before{content:attr(data-t)} p#none::before{content:none}\
             @media print{p{color:red} #print::before{content:attr(data-t)}}\
             @supports (display:nope){p{color:red} #supports::before{content:attr(data-t)}}\
             @media print{li{color:red} #item::marker{content:attr(data-t)}}\
             #later::before{content:attr(data-t)} #later::before{content:\"won\"}\
             #important::before{content:attr(data-t)!important}\
             p#important::before{content:\"lost\"}</style>\
             <p id=\"none\" data-t=\"T\">x</p><p id=\"print\" data-t=\"T\">x</p>\
             <p id=\"supports\" data-t=\"T\">x</p><p id=\"later\" data-t=\"T\">x</p>\
             <p id=\"important\" data-t=\"T\">x</p><ul><li id=\"item\" data-t=\"T\">x</li></ul>",
        );
        let tree = build_box_tree(&doc);
        let text = |id: &str| pseudo_text(&tree, &doc, id);
        assert_eq!(text("none"), None);
        assert_eq!(text("print"), None);
        assert_eq!(text("supports"), None);
        assert_eq!(text("later").as_deref(), Some("won"));
        assert_eq!(text("important").as_deref(), Some("T"));
        let marker = marker_text(&tree, &doc, "item");
        assert!(marker.contains('\u{2022}'), "{marker}");
    }

    #[test]
    fn attr_content_accepts_every_argument_form() {
        let cases = [
            ("attr(data-t)", "T"),
            ("attr(DATA-T)", "T"),
            ("attr(data-t raw-string)", "T"),
            ("attr(data-quoted type(<string>))", "q"),
            ("attr(data-special)", "a\"b\\c"),
            ("attr(data-empty, \"fallback\")", ""),
            ("attr(data-none)", ""),
            ("attr(data-none, \"fallback\")", "fallback"),
            ("\"(\" attr(data-t) \")\" counter(n)", "(T)7"),
            ("\"attr(data-t)\"", "attr(data-t)"),
            ("attr(data-t) / \"spoken\"", "T"),
            ("\"x\" / attr(data-t)", "x"),
            ("attr(DATA-CAPITALS)", ""),
        ];
        let mut html = String::from("<style>body{counter-reset:n 7}");
        for (index, (content, _)) in cases.iter().enumerate() {
            html.push_str(&format!("#c{index}::before{{content:{content}}}\n"));
        }
        html.push_str("</style>");
        for index in 0..cases.len() {
            html.push_str(&format!(
                "<p id=\"c{index}\" data-t=\"T\" data-empty=\"\" data-quoted='\"q\"' \
                 data-special='a\"b\\c'>x</p>"
            ));
        }
        let mut doc = parse_doc(&html);
        let last = find_by_id(&doc, &format!("c{}", cases.len() - 1));
        let name = LocalName::from("DATA-CAPITALS");
        assert!(doc.set_attr(
            last,
            name,
            wave_dom::element::NamespaceId::None,
            None,
            "wrong"
        ));
        doc.resolve_styles();
        let tree = build_box_tree(&doc);
        for (index, (content, expected)) in cases.iter().enumerate() {
            let text = pseudo_text(&tree, &doc, &format!("c{index}"));
            assert_eq!(text.as_deref(), Some(*expected), "{content}");
        }
    }

    #[test]
    fn attr_content_follows_attribute_writes() {
        let mut doc = parse_resolved(
            "<style>#p::before,#item::marker{content:attr(data-t)}</style>\
             <p id=\"p\" data-t=\"one\">x</p><ul><li id=\"item\" data-t=\"one\">x</li></ul>",
        );
        let texts = |doc: &Document| {
            let tree = build_box_tree(doc);
            let before = pseudo_text(&tree, doc, "p").expect("generated box");
            (before, marker_text(&tree, doc, "item"))
        };
        assert_eq!(texts(&doc), ("one".to_string(), "one".to_string()));
        let name = LocalName::from("data-t");
        let none = wave_dom::element::NamespaceId::None;
        for id in ["p", "item"] {
            let node = find_by_id(&doc, id);
            assert!(doc.set_attr(node, name.clone(), none, None, "two"));
        }
        doc.resolve_styles();
        assert_eq!(texts(&doc), ("two".to_string(), "two".to_string()));
        assert!(doc.remove_attr(find_by_id(&doc, "p"), &name, none));
        doc.resolve_styles();
        assert_eq!(texts(&doc).0, "");
    }

    #[test]
    fn deep_dom_build_box_tree_does_not_overflow() {
        let mut html = String::from("<style>div{color:red}</style>");
        for _ in 0..20_000 {
            html.push_str("<div>");
        }
        html.push('x');
        let doc = parse_doc(&html);
        assert!(doc.author_stylesheets().next().is_some());
        let tree = build_box_tree(&doc);
        assert!(!tree.is_empty());
    }

    #[test]
    fn only_counter_properties_that_win_the_cascade_count() {
        let cases = [
            ("p{counter-increment:n}", "1"),
            ("p{counter-increment:n} p{counter-increment:none}", "0"),
            ("p{counter-increment:n!important}", "1"),
            ("@media print{i{} p{counter-increment:n}}", "0"),
            ("@media screen{i{} p{counter-increment:n}}", "1"),
            ("@media screen{i{color:red}} p{counter-increment:n}", "1"),
            ("@media print{i{color:red}} p{counter-increment:n}", "1"),
            ("p{& i{counter-increment:n} color:red}", "0"),
            ("/* p{counter-increment:n} */", "0"),
        ];
        for (rules, expected) in cases {
            let doc = parse_resolved(&format!(
                "<style>body{{counter-reset:n}} p::before{{content:counter(n)}} {rules}</style>\
                 <p id=p>text"
            ));
            let tree = build_box_tree(&doc);
            let shown = pseudo_text(&tree, &doc, "p");
            assert_eq!(shown.as_deref(), Some(expected), "{rules}");
        }
    }

    #[test]
    fn marker_rule_without_content_applies_font_size() {
        let doc = parse_resolved(
            "<style>li::marker{font-size:40px}</style>\
             <ul><li id=\"x\">item</li></ul>",
        );
        let tree = build_box_tree(&doc);
        let x = box_for(&tree, &doc, "x");
        let marker = tree
            .children(x)
            .find(|&id| {
                tree.text(id, &doc)
                    .is_some_and(|text| text.contains('\u{2022}'))
            })
            .expect("marker text box");
        assert_eq!(tree.style(marker).expect("marker style").font_size, 40.0);
    }

    #[test]
    fn marker_content_none_suppresses_default_marker() {
        let doc = parse_resolved(
            "<style>#x::marker{content:none}</style>\
             <ul><li id=\"x\">item</li></ul>",
        );
        let tree = build_box_tree(&doc);
        let x = box_for(&tree, &doc, "x");
        assert_eq!(child_texts(&tree, &doc, x), ["item"]);
    }

    fn image_list(rules: &str, is_loaded: bool) -> (Document, BoxTree) {
        let url = "https://test.example/a.png";
        let mut doc = parse_doc(&format!(
            "<style>ol{{list-style:none url({url})}} {rules}</style>\
             <ol><li id=\"a\">x</li><li id=\"b\">x</li><li id=\"c\">x</li></ol>"
        ));
        if is_loaded {
            let size = NaturalSize {
                width: Some(8.0),
                height: Some(8.0),
                aspect_ratio: None,
            };
            assert!(doc.set_marker_image_size(url, size));
        }
        doc.resolve_styles();
        let tree = build_box_tree(&doc);
        (doc, tree)
    }

    #[test]
    fn a_loaded_marker_image_replaces_only_a_normal_marker() {
        let kinds = |rules: &str, is_loaded: bool| {
            let (doc, tree) = image_list(rules, is_loaded);
            child_kinds(&tree, box_for(&tree, &doc, "a"))
        };
        assert_eq!(kinds("", true), [BoxKind::Replaced, BoxKind::Text]);
        assert_eq!(kinds("", false), [BoxKind::Text], "only the item's text");
        let square = "ol{list-style-type:square}";
        assert_eq!(kinds(square, true), [BoxKind::Replaced, BoxKind::Text]);
        assert_eq!(kinds(square, false), [BoxKind::Text, BoxKind::Text]);
        let content = "#a::marker{content:\"M \"}";
        assert_eq!(kinds(content, true), [BoxKind::Text, BoxKind::Text]);
        assert_eq!(kinds("#a::marker{content:none}", true), [BoxKind::Text]);

        let (doc, tree) = image_list("ol{list-style-position:inside}", true);
        let marker = expect_child(&tree, box_for(&tree, &doc, "a"), BoxKind::Replaced);
        let node = tree.get(marker).expect("marker box");
        assert!(node.is_marker_image() && !node.is_outside_marker());
        let source = tree.pseudo_box(marker).expect("paint finds the item by it");
        assert_eq!(source.origin, find_by_id(&doc, "a"));
    }

    #[test]
    fn counter_properties_do_not_apply_to_markers() {
        let doc = parse_resolved(
            "<style>ol{counter-reset:n 3}\
             ::marker{counter-increment:n;content:\"[\" counters(n, \":\") \"] \"}\
             .set::marker{counter-set:n 10} .reset::marker{counter-reset:n}\
             .reset::after{counter-increment:n;content:\" (\" counters(n, \":\") \")\"}</style>\
             <ol><li id=\"a\">a</li><li id=\"b\" class=\"set\">b</li>\
             <li id=\"c\" class=\"reset\">c</li><li id=\"d\">d</li></ol>",
        );
        let tree = build_box_tree(&doc);
        assert_eq!(
            marker_texts(&tree, &doc, &["a", "b", "c", "d"]),
            ["[3] ", "[3] ", "[3] ", "[4] "]
        );
        let reset = subtree_text(&tree, &doc, "c");
        assert!(reset.contains(" (4)"), "{reset}");
    }

    #[test]
    fn marker_quotes_follow_the_marker_style() {
        let doc = parse_resolved(
            "<style>ol{quotes:\"\\2018\" \"\\2019\"}\
             ::marker{content:open-quote counter(list-item) close-quote \" \"}\
             #b::marker{quotes:\"«\" \"»\"} #c::marker{quotes:none}\
             #d::marker{quotes:\"<\"}</style><ol><li id=\"a\">a</li><li id=\"b\">b</li>\
             <li id=\"c\">c</li><li id=\"d\">d</li></ol>",
        );
        let tree = build_box_tree(&doc);
        assert_eq!(
            marker_texts(&tree, &doc, &["a", "b", "c", "d"]),
            ["‘1’ ", "«2» ", "3 ", "‘4’ "]
        );
    }

    #[test]
    fn generated_quotes_follow_the_quotes_property() {
        let doc = parse_resolved(
            "<style>#q{quotes:\"<\" \">\" \"(\" \")\"}\
             #q::before{content:close-quote open-quote no-open-quote open-quote}\
             #q::after{content:close-quote no-close-quote close-quote}</style><div id=\"q\">x</div>",
        );
        let tree = build_box_tree(&doc);
        let text = subtree_text(&tree, &doc, "q");
        assert!(text.contains("<(") && text.contains(")>"), "{text}");
    }

    #[test]
    fn marker_cascade_drops_malformed_declarations() {
        let doc = parse_resolved(
            "<style>li{font-size:10px}\
             #m::marker{font-size:2em;content:\"x\" bogus}\
             #t::marker{content:attr(data-m)}</style>\
             <ol><li id=\"m\">m</li><li id=\"t\" data-m=\"* \">t</li></ol>",
        );
        let tree = build_box_tree(&doc);
        assert_eq!(marker_texts(&tree, &doc, &["m", "t"]), ["1. ", "* "]);
        let m = box_for(&tree, &doc, "m");
        let marker = tree
            .children(m)
            .find(|&id| tree.get(id).is_some_and(|b| b.kind == BoxKind::Text))
            .expect("marker text box");
        assert_eq!(tree.style(marker).expect("marker style").font_size, 20.0);
    }

    #[test]
    fn inline_parent_drops_space_after_orphan_cells() {
        let doc = parse_resolved(
            "<span id=\"host\"><span>a</span> \
             <span style=\"display:table-cell\">b</span> \
             <span style=\"display:table-cell\">c</span> \
             <span>d</span></span>",
        );
        let tree = build_box_tree(&doc);
        let host = box_for(&tree, &doc, "host");
        assert_eq!(
            child_kinds(&tree, host),
            [
                BoxKind::Inline,
                BoxKind::Text,
                BoxKind::Table,
                BoxKind::Inline,
            ]
        );
        let table = expect_child(&tree, host, BoxKind::Table);
        assert_eq!(
            tree.style(table).expect("table style").display,
            DisplayMode::InlineTable
        );
        let row = expect_child(&tree, table, BoxKind::TableRow);
        assert_eq!(
            child_kinds(&tree, row),
            [BoxKind::TableCell, BoxKind::TableCell]
        );
    }

    #[test]
    fn table_row_drops_collapsible_space_but_keeps_pre() {
        let doc = parse_resolved(
            "<div id=\"r1\" style=\"display:table-row\"> \
             <span>a</span> <span>b</span> </div>\
             <div id=\"r2\" style=\"display:table-row; white-space:pre\">\
             <span style=\"display:table-cell\">a</span> \
             <span>bc</span> \
             <span style=\"display:table-cell\">d</span></div>",
        );
        let tree = build_box_tree(&doc);
        let r1 = box_for(&tree, &doc, "r1");
        let c1 = expect_child(&tree, r1, BoxKind::TableCell);
        assert_eq!(child_kinds(&tree, c1), [BoxKind::Inline, BoxKind::Inline]);
        let r2 = box_for(&tree, &doc, "r2");
        let r2_cells: Vec<_> = tree.children(r2).collect();
        assert_eq!(r2_cells.len(), 3);
        assert_eq!(
            child_kinds(&tree, r2_cells[1]),
            [BoxKind::Text, BoxKind::Inline, BoxKind::Text]
        );
    }

    #[test]
    fn a_counter_still_runs_when_the_common_path_skips_it() {
        let doc = parse_resolved(
            "<style>body{counter-reset:n} #b{counter-increment:n}\
             #b::before{content:counter(n)}</style><p id=\"b\">x</p>",
        );
        let tree = build_box_tree(&doc);
        assert_eq!(pseudo_text(&tree, &doc, "b").as_deref(), Some("1"));
    }

    #[test]
    fn a_before_pseudo_still_builds_its_box() {
        let doc = parse_resolved("<style>#a::before{content:\"hi\"}</style><div id=\"a\">x</div>");
        let tree = build_box_tree(&doc);
        assert_eq!(pseudo_text(&tree, &doc, "a").as_deref(), Some("hi"));
    }

    #[test]
    fn a_closed_details_still_hides_its_content() {
        let doc =
            parse_resolved("<details id=\"d\"><summary>s</summary><p id=\"body\">x</p></details>");
        let tree = build_box_tree(&doc);
        let closed = box_for(&tree, &doc, "d");
        assert!(tree
            .children(closed)
            .any(|id| tree.style(id).is_some_and(|style| style.skips_contents())));
    }

    #[test]
    fn a_float_still_keeps_its_side() {
        let doc = parse_resolved("<style>#a{float:left}</style><div id=\"a\">x</div>");
        let tree = build_box_tree(&doc);
        let host = box_for(&tree, &doc, "a");
        assert_eq!(
            tree.style(host).expect("float style").float,
            FloatSide::Left
        );
    }

    #[test]
    fn a_closed_details_without_a_box_keeps_the_text_around_it_direct() {
        let is_direct = |style: &str| {
            let doc = parse_resolved(&format!(
                "<div id=a><details style='display:{style}'><p>x</p></details>text</div>"
            ));
            let tree = build_box_tree(&doc);
            let host = box_for(&tree, &doc, "a");
            tree.get(host).expect("box").flags & BOX_FLAG_INLINE_DOM_DIRECT != 0
        };
        assert!(is_direct("none"));
        assert!(!is_direct("inline"));
    }

    #[test]
    fn nested_rtl_spans_keep_their_visual_order() {
        let doc = parse_resolved(
            "<!doctype html><style>body,p{margin:0;font:20px/30px monospace}\
             #x{width:400px}</style><p id=\"x\" style=\"direction:rtl\">\
             <span id=\"a\">אבג</span> <span id=\"b\"><span id=\"c\">דהו</span></span> \
             <span id=\"d\">זחט</span></p>",
        );
        let mut text = wave_text::TextContext::new();
        let mut engine = crate::LayoutEngine::new();
        engine.layout_document(&doc, &mut text);
        let x_of = |id: &str| {
            let host = find_by_id(&doc, id);
            let node = doc.children(host).into_iter().next().expect("text node");
            let rects = engine.text_rects(&doc, &text, node, 0..usize::MAX);
            rects.first().expect("text rect").x
        };
        assert!(
            x_of("a") > x_of("c"),
            "the first word is right of the second"
        );
        assert!(
            x_of("c") > x_of("d"),
            "the second word is right of the third"
        );
    }
}
