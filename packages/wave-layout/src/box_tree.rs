// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Arena-allocated CSS box tree with deduplicated styles and zero-copy DOM text.

use std::mem::size_of;

use style::properties::ComputedValues;
use style::selector_parser::PseudoElement;
use style::servo_arc::Arc as ServoArc;
use thin_vec::ThinVec;
use wave_dom::{Document, NodeId};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::style_extract::{BoxStyle, DisplayMode, GridTrackList, ListStyleType};
use crate::{BoxId, DenseBits};
use kept_boxes::KeptBoxes;
use style_table::StyleTable;

pub(crate) mod kept_boxes;
pub(crate) mod splice;
mod style_table;

/// Index into [`BoxTree`]'s deduplicated [`BoxStyle`] table.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct StyleId(pub u32);

/// Sentinel for boxes without side-table metadata or synthetic text.
pub const NO_EXTRA: u32 = u32::MAX;

/// Shared default metadata returned for boxes without custom spans or replaced sizing.
pub static DEFAULT_META: BoxMetadata = BoxMetadata {
    natural_width: None,
    natural_height: None,
    aspect_ratio: None,
    col_span: 1,
    row_span: 1,
    is_form_control: false,
    is_compressible: false,
    is_color_input: false,
    has_natural_size: false,
};

const _: () = assert!(size_of::<StyleId>() == 4);
const _: () = assert!(size_of::<BoxNode>() == 24);

#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<BoxMetadata>() == 32);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<PseudoSource>() <= 16);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<TextSlice>() == 16);

/// Structural role of a box in the CSS box tree.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum BoxKind {
    #[default]
    Block,
    Inline,
    InlineBlock,
    Flex,
    Grid,
    Table,
    TableRowGroup,
    TableHeaderGroup,
    TableFooterGroup,
    TableRow,
    TableCell,
    TableColumn,
    TableColumnGroup,
    TableCaption,
    Replaced,
    Text,
    AnonymousBlock,
    AnonymousTableWrapper,
    Ruby,
}

/// Capability bits of one [`BoxKind`]. [`KINDS`] holds them for every kind, so a predicate over
/// kinds is one row there instead of a list in each caller that has to remember the new kind.
const BLOCK_CONTAINER: u16 = 1 << 0;
const WRAPS_MIXED: u16 = 1 << 1;
const INLINE_LEVEL: u16 = 1 << 2;
const DIRECT_INLINE_HOST: u16 = 1 << 3;
const PLACEHOLDER_LINE: u16 = 1 << 4;
const BFC: u16 = 1 << 5;
const TABLE_SECTION: u16 = 1 << 6;
const TABLE_INTERNAL: u16 = 1 << 7;
const TABLE_PART: u16 = 1 << 8;
const ANONYMOUS_TABLE_BOX: u16 = 1 << 9;
const TABLE_HOST: u16 = 1 << 10;

/// The capabilities that `Block`, `InlineBlock` and `TableCell` share.
const MIXED_BLOCK: u16 = BLOCK_CONTAINER | WRAPS_MIXED | DIRECT_INLINE_HOST | PLACEHOLDER_LINE;

/// The capabilities of each [`BoxKind`], indexed by `BoxKind as usize`.
const KINDS: [u16; 19] = [
    // Block
    MIXED_BLOCK,
    // Inline
    INLINE_LEVEL,
    // InlineBlock
    MIXED_BLOCK | INLINE_LEVEL | BFC,
    // Flex
    BFC | PLACEHOLDER_LINE,
    // Grid
    BFC | PLACEHOLDER_LINE,
    // Table
    BFC | TABLE_PART | ANONYMOUS_TABLE_BOX | TABLE_HOST,
    // TableRowGroup
    TABLE_SECTION | TABLE_INTERNAL | TABLE_PART,
    // TableHeaderGroup
    TABLE_SECTION | TABLE_INTERNAL | TABLE_PART,
    // TableFooterGroup
    TABLE_SECTION | TABLE_INTERNAL | TABLE_PART,
    // TableRow
    TABLE_INTERNAL | TABLE_PART,
    // TableCell
    MIXED_BLOCK | BFC | TABLE_PART | ANONYMOUS_TABLE_BOX,
    // TableColumn
    TABLE_INTERNAL,
    // TableColumnGroup
    TABLE_INTERNAL,
    // TableCaption
    BLOCK_CONTAINER | DIRECT_INLINE_HOST | TABLE_INTERNAL,
    // Replaced
    0,
    // Text
    INLINE_LEVEL,
    // AnonymousBlock
    BLOCK_CONTAINER | WRAPS_MIXED | PLACEHOLDER_LINE,
    // AnonymousTableWrapper
    ANONYMOUS_TABLE_BOX | TABLE_HOST,
    // Ruby
    INLINE_LEVEL,
];

/// A new variant must be added to [`KINDS`], in its own position.
const _: () = assert!(KINDS.len() == BoxKind::Ruby as usize + 1);

impl BoxKind {
    /// Whether this kind's entry in [`KINDS`] has every bit of `bits` set.
    #[inline]
    const fn has(self, bits: u16) -> bool {
        KINDS[self as usize] & bits != 0
    }

    /// Whether this kind lays out block children and inline runs of its own.
    #[inline]
    pub const fn is_block_container(self) -> bool {
        self.has(BLOCK_CONTAINER)
    }

    /// Whether the box builder wraps mixed inline and block children of this kind in anonymous
    /// blocks. Table captions keep their children as they are.
    #[inline]
    pub(crate) const fn wraps_mixed_children(self) -> bool {
        self.has(WRAPS_MIXED)
    }

    /// Whether this kind hosts inline children directly, without an anonymous block.
    #[inline]
    pub(crate) const fn is_direct_inline_host(self) -> bool {
        self.has(DIRECT_INLINE_HOST)
    }

    /// Whether this kind holds the placeholder line of an empty editing host.
    #[inline]
    pub(crate) const fn holds_placeholder_line(self) -> bool {
        self.has(PLACEHOLDER_LINE)
    }

    /// Whether this kind establishes a block formatting context whatever its `display` is.
    #[inline]
    pub(crate) const fn establishes_bfc(self) -> bool {
        self.has(BFC)
    }

    /// Whether this kind is a row group of a table.
    #[inline]
    pub(crate) const fn is_table_section(self) -> bool {
        self.has(TABLE_SECTION)
    }

    /// Whether this kind belongs inside a table box rather than around one.
    #[inline]
    pub(crate) const fn is_table_internal(self) -> bool {
        self.has(TABLE_INTERNAL)
    }

    /// Whether this kind is a part of the box tree that a table lays out.
    #[inline]
    pub const fn is_table_part(self) -> bool {
        self.has(TABLE_PART)
    }

    /// Whether this kind is a box the table builder made around table parts.
    #[inline]
    pub(crate) const fn is_anonymous_table_box(self) -> bool {
        self.has(ANONYMOUS_TABLE_BOX)
    }

    /// Whether this kind is a table or its anonymous wrapper, which flex and grid treat alike.
    #[inline]
    pub(crate) const fn is_table_host(self) -> bool {
        self.has(TABLE_HOST)
    }

    /// Map a computed CSS `display` value to its primary box kind.
    pub const fn from_display(display: DisplayMode) -> Option<Self> {
        match display {
            DisplayMode::None | DisplayMode::Contents => None,
            DisplayMode::Block
            | DisplayMode::ListItem
            | DisplayMode::FlowRoot
            | DisplayMode::BlockRuby => Some(Self::Block),
            DisplayMode::Inline | DisplayMode::Ruby => Some(Self::Inline),
            DisplayMode::InlineBlock => Some(Self::InlineBlock),
            DisplayMode::Flex | DisplayMode::InlineFlex => Some(Self::Flex),
            DisplayMode::Grid | DisplayMode::InlineGrid => Some(Self::Grid),
            DisplayMode::Table | DisplayMode::InlineTable => Some(Self::Table),
            DisplayMode::TableRowGroup => Some(Self::TableRowGroup),
            DisplayMode::TableHeaderGroup => Some(Self::TableHeaderGroup),
            DisplayMode::TableFooterGroup => Some(Self::TableFooterGroup),
            DisplayMode::TableRow => Some(Self::TableRow),
            DisplayMode::TableCell => Some(Self::TableCell),
            DisplayMode::TableCaption => Some(Self::TableCaption),
            DisplayMode::TableColumn => Some(Self::TableColumn),
            DisplayMode::TableColumnGroup => Some(Self::TableColumnGroup),
            DisplayMode::RubyBase
            | DisplayMode::RubyBaseContainer
            | DisplayMode::RubyText
            | DisplayMode::RubyTextContainer => Some(Self::Inline),
        }
    }

    /// Whether this box kind always participates in inline-level flow.
    #[inline]
    pub const fn is_inline_level(self) -> bool {
        self.has(INLINE_LEVEL)
    }
}

/// Whether `kind` with computed `display` is inline-level in layout flow.
pub const fn is_inline_level_box(kind: BoxKind, display: DisplayMode) -> bool {
    match kind {
        BoxKind::Inline | BoxKind::InlineBlock | BoxKind::Text => true,
        BoxKind::Ruby => matches!(display, DisplayMode::Ruby),
        BoxKind::Replaced => matches!(
            display,
            DisplayMode::Inline
                | DisplayMode::InlineBlock
                | DisplayMode::InlineFlex
                | DisplayMode::InlineGrid
                | DisplayMode::InlineTable
        ),
        BoxKind::Flex => matches!(display, DisplayMode::InlineFlex),
        BoxKind::Grid => matches!(display, DisplayMode::InlineGrid),
        BoxKind::Table => matches!(display, DisplayMode::InlineTable),
        BoxKind::Block
        | BoxKind::AnonymousBlock
        | BoxKind::TableRowGroup
        | BoxKind::TableHeaderGroup
        | BoxKind::TableFooterGroup
        | BoxKind::TableRow
        | BoxKind::TableCell
        | BoxKind::TableColumn
        | BoxKind::TableColumnGroup
        | BoxKind::TableCaption
        | BoxKind::AnonymousTableWrapper => false,
    }
}

/// The pseudo-element that generated a box and the element it belongs to. Paint reads the style
/// through it, so a restyle that only changes colors needs no new boxes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PseudoSource {
    pub origin: NodeId,
    pub pseudo: PseudoElement,
    /// What the style inherits from when it is not `origin`: a `::first-letter` continues the
    /// inline element, or the `::before` of an element, that its text belongs to.
    pub parent: Option<(NodeId, Option<PseudoElement>)>,
}

impl PseudoSource {
    /// The Sand name of `pseudo`, or `None` for a pseudo-element whose style Sand does not store.
    pub fn sand_pseudo(&self) -> Option<sand::selectors::PseudoElement> {
        use sand::selectors::PseudoElement as Sand;
        match self.pseudo {
            PseudoElement::Before => Some(Sand::Before),
            PseudoElement::After => Some(Sand::After),
            PseudoElement::Marker => Some(Sand::Marker),
            PseudoElement::FirstLine => Some(Sand::FirstLine),
            PseudoElement::FirstLetter => Some(Sand::FirstLetter),
            _ => None,
        }
    }

    pub fn style(&self, doc: &Document) -> Option<ServoArc<ComputedValues>> {
        let parent = self.parent.and_then(|(node, pseudo)| match pseudo {
            Some(pseudo) => doc.probe_pseudo_style(node, pseudo),
            None => doc.computed_style(node),
        });
        match parent {
            Some(parent) => doc.nested_pseudo_style(self.origin, self.pseudo, &parent),
            None => doc.probe_pseudo_style(self.origin, self.pseudo),
        }
    }
}

/// The part of a DOM text node that one text box shows, after `::first-letter` split the node.
/// `collapsed_start` is its offset in the collapsed text, which is what text runs count in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TextSlice {
    pub start: u32,
    pub end: u32,
    pub collapsed_start: u32,
    pub continues_word: bool,
}

/// Natural sizing and table-span metadata for replaced elements and table cells.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BoxMetadata {
    pub natural_width: Option<f32>,
    pub natural_height: Option<f32>,
    pub aspect_ratio: Option<f32>,
    pub col_span: u16,
    pub row_span: u16,
    pub is_form_control: bool,
    /// A control that a percentage width can make narrower than its content.
    pub is_compressible: bool,
    /// A color input, whose own content has the least width of its inner wrapper.
    pub is_color_input: bool,
    pub has_natural_size: bool,
}

/// Flag on [`BoxNode::flags`] indicating its inline/text subtree is read directly from `Document`.
pub const BOX_FLAG_INLINE_DOM_DIRECT: u16 = 1;

/// Flag on [`BoxNode::flags`] marking the outside `::marker` box of its parent list item, which
/// that item lays out against itself instead of handing it to an ancestor containing block.
pub const BOX_FLAG_OUTSIDE_MARKER: u16 = 2;

/// Flag on [`BoxNode::flags`] marking the replaced box of a `list-style-image`, which has no
/// DOM node to find its image by and gets a default size from the font.
pub const BOX_FLAG_MARKER_IMAGE: u16 = 4;

/// Flag on [`BoxNode::flags`] for a text box that shows a [`TextSlice`] of its DOM node, whose
/// index the box's side-table entry then holds. Without it a text box shows the whole node.
const BOX_FLAG_TEXT_SLICE: u16 = 8;

/// Flag on [`BoxNode::flags`] of an inline box that puts something on its line.
pub const BOX_FLAG_INLINE_CONTENT: u16 = 16;

/// Flag on [`BoxNode::flags`] for the anonymous text box that stands for the line of an empty
/// editing host. It creates one line with the parent's strut and nothing visible.
pub const BOX_FLAG_PLACEHOLDER_LINE: u16 = 128;

/// Flag on [`BoxNode::flags`] of a split inline piece that continues before its inline-start.
pub const BOX_FLAG_PIECE_CUT_START: u16 = 32;

/// Flag on [`BoxNode::flags`] of a split inline piece that continues past its inline-end.
pub const BOX_FLAG_PIECE_CUT_END: u16 = 64;

/// Flag on [`BoxNode::flags`] for a box with a side-table index in the tree's `extra` map.
const BOX_FLAG_HAS_EXTRA: u16 = 256;

/// Compact 24-byte CSS layout box stored inside [`BoxTree`].
#[derive(Clone, Copy, Debug)]
pub struct BoxNode {
    pub style_id: StyleId,
    pub node_id: Option<NodeId>,
    pub parent: Option<BoxId>,
    pub first_child: Option<BoxId>,
    pub next_sibling: Option<BoxId>,
    pub kind: BoxKind,
    pub flags: u16,
}

impl BoxNode {
    /// Construct an unlinked box node referencing `style_id`.
    #[inline]
    pub const fn new(kind: BoxKind, node_id: Option<NodeId>, style_id: StyleId) -> Self {
        Self {
            style_id,
            node_id,
            parent: None,
            first_child: None,
            next_sibling: None,
            kind,
            flags: 0,
        }
    }

    /// Whether this block's inline-only subtree is read directly from the DOM during layout.
    #[inline]
    pub const fn is_inline_dom_direct(&self) -> bool {
        self.flags & BOX_FLAG_INLINE_DOM_DIRECT != 0
    }

    /// Whether this box is an outside list marker, so it moves, clips and caches with the list
    /// item that owns it rather than with the item's containing block.
    #[inline]
    pub const fn is_outside_marker(&self) -> bool {
        self.flags & BOX_FLAG_OUTSIDE_MARKER != 0
    }

    /// Whether this box is the image of a list marker. Inside markers count too, because the
    /// image has the same natural size on either side of the item's edge.
    #[inline]
    pub const fn is_marker_image(&self) -> bool {
        self.flags & BOX_FLAG_MARKER_IMAGE != 0
    }

    /// Whether this box is the placeholder line of an empty editing host.
    #[inline]
    pub const fn is_placeholder_line(&self) -> bool {
        self.flags & BOX_FLAG_PLACEHOLDER_LINE != 0
    }

    /// Whether this split inline piece continues before its inline-start edge.
    #[inline]
    pub const fn is_piece_cut_start(&self) -> bool {
        self.flags & BOX_FLAG_PIECE_CUT_START != 0
    }

    /// Whether this split inline piece continues past its inline-end edge.
    #[inline]
    pub const fn is_piece_cut_end(&self) -> bool {
        self.flags & BOX_FLAG_PIECE_CUT_END != 0
    }
}

/// Boxes in one arena chunk. A chunk is one 8 KiB allocation, so growing the arena never copies
/// the boxes that came before it and never holds the old and the new room at the same time.
const BOX_CHUNK_LEN: usize = 256;

/// Boxes in allocation order, in fixed chunks. Nothing is freed before the tree is rebuilt, so
/// every box is one division and one slice lookup away and no chunk ever moves.
#[derive(Debug, Default)]
struct BoxArena {
    chunks: Vec<Vec<BoxNode>>,
    len: usize,
}

impl BoxArena {
    #[inline]
    fn alloc(&mut self, node: BoxNode) -> BoxId {
        let index = u32::try_from(self.len).expect("box arena index space is exhausted");
        let id = BoxId::from_index(index).expect("box arena index must fit in BoxId");
        let offset = index as usize % BOX_CHUNK_LEN;
        if offset == 0 {
            self.chunks.push(Vec::with_capacity(BOX_CHUNK_LEN));
        }
        let chunk = self
            .chunks
            .last_mut()
            .expect("a chunk exists for every offset");
        if chunk.len() == chunk.capacity() {
            chunk.reserve_exact(BOX_CHUNK_LEN - offset);
        }
        chunk.push(node);
        self.len += 1;
        id
    }
    #[inline]
    fn get(&self, index: u32) -> Option<&BoxNode> {
        let index = index as usize;
        self.chunks
            .get(index / BOX_CHUNK_LEN)?
            .get(index % BOX_CHUNK_LEN)
    }
    #[inline]
    fn get_mut(&mut self, index: u32) -> Option<&mut BoxNode> {
        let index = index as usize;
        self.chunks
            .get_mut(index / BOX_CHUNK_LEN)?
            .get_mut(index % BOX_CHUNK_LEN)
    }
    #[inline]
    fn len(&self) -> usize {
        self.len
    }
    /// Give back the spare room of the last chunk and of the chunk list. Every other chunk is full.
    fn shrink_to_fit(&mut self) {
        let last = self
            .chunks
            .last_mut()
            .filter(|last| last.len() < last.capacity());
        if let Some(last) = last {
            last.shrink_to_fit();
        }
        self.chunks.shrink_to_fit();
    }
}

/// A synthetic text box's text and, when generated, the pseudo-element that made it.
#[derive(Debug)]
struct SyntheticText {
    text: Box<str>,
    source: Option<PseudoSource>,
}

/// Arena-allocated CSS box tree with deduplicated styles and zero-copy DOM text.
#[derive(Debug, Default)]
pub struct BoxTree {
    boxes: BoxArena,
    styles: StyleTable,
    /// Whether each style slot's display is ruby, one bit per slot by index. A box reads one bit
    /// here instead of chasing the boxed style entry it shares with many other boxes.
    style_is_ruby: Vec<u64>,
    computed_style_ids: FxHashMap<usize, StyleId>,
    meta_table: ThinVec<BoxMetadata>,
    synthetic_texts: ThinVec<SyntheticText>,
    text_slices: ThinVec<TextSlice>,
    /// Side-table index of the boxes that have one, by box id. A box's flag says whether to look.
    extra: FxHashMap<BoxId, u32>,
    pseudo_sources: FxHashMap<BoxId, PseudoSource>,
    content_images: FxHashMap<BoxId, String>,
    first_line_boxes: FxHashMap<NodeId, BoxId>,
    synthetic_non_ascii: FxHashSet<char>,
    /// Anonymous blocks around the block children of an inline element, and that element.
    split_blocks: FxHashMap<BoxId, NodeId>,
    /// The first such block of each element.
    split_nodes: FxHashMap<NodeId, BoxId>,
    /// One bit per node index in `split_nodes`, checked before the map lookup.
    split_node_bits: DenseBits,
    /// Whether the tree holds a ruby box, which alone can reach outside its line.
    has_ruby: bool,
    /// Boxes with a natural size that follows the state of their control. Every layout compares
    /// it, and most pages have few of them.
    form_controls: ThinVec<BoxId>,
    /// Elements whose computed `content-visibility` is `auto`.
    auto_nodes: FxHashSet<NodeId>,
    /// The `auto` elements whose contents the current box styles skip.
    auto_skipped: FxHashSet<NodeId>,
    /// The skipped `auto` elements whose children a geometry read materialized.
    auto_materialized: FxHashSet<NodeId>,
    /// Last rendered content size of the `auto` elements that were rendered.
    auto_sizes: FxHashMap<NodeId, (f32, f32)>,
    counters: splice::CounterUse,
    dropped: usize,
    root: Option<BoxId>,
    /// Line names lent to subgrids of this tree during layout, keyed by box and axis.
    subgrid_names: std::cell::RefCell<FxHashMap<(BoxId, bool), Vec<Vec<String>>>>,
}

impl BoxTree {
    /// Create an empty box tree.
    pub fn new() -> Self {
        Self::default()
    }

    /// Reset all boxes, styles, and side tables.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The subgrid line-name table owned by this box tree.
    #[inline]
    pub(crate) fn subgrid_names(
        &self,
    ) -> &std::cell::RefCell<FxHashMap<(BoxId, bool), Vec<Vec<String>>>> {
        &self.subgrid_names
    }

    /// Forget line names left by a layout pass that did not finish.
    #[inline]
    pub(crate) fn clear_subgrid_names(&self) {
        self.subgrid_names.borrow_mut().clear();
    }

    /// Give back spare room that the tree's vectors and maps grew for a larger page.
    pub fn shrink_to_fit(&mut self) {
        self.boxes.shrink_to_fit();
        self.styles.shrink();
        self.style_is_ruby.shrink_to_fit();
        self.computed_style_ids.shrink_to_fit();
    }

    /// Record an element whose computed `content-visibility` is `auto`.
    #[inline]
    pub(crate) fn record_auto_node(&mut self, node: NodeId) {
        self.auto_nodes.insert(node);
    }

    /// The elements whose computed `content-visibility` is `auto`.
    #[inline]
    pub fn auto_nodes(&self) -> &FxHashSet<NodeId> {
        &self.auto_nodes
    }

    /// Set the `auto` elements whose contents the box styles skip.
    #[inline]
    pub(crate) fn set_auto_skipped(&mut self, skipped: FxHashSet<NodeId>) {
        self.auto_skipped = skipped;
    }

    /// The `auto` elements whose contents the current box styles skip.
    #[inline]
    pub fn auto_skipped(&self) -> &FxHashSet<NodeId> {
        &self.auto_skipped
    }

    /// Whether the box of `node` skips its contents while it is off screen.
    #[inline]
    pub(crate) fn skips_auto(&self, node: NodeId) -> bool {
        self.auto_skipped.contains(&node)
    }

    /// Set the skipped `auto` elements whose children a geometry read materialized.
    #[inline]
    pub(crate) fn set_auto_materialized(&mut self, materialized: FxHashSet<NodeId>) {
        self.auto_materialized = materialized;
    }

    /// Whether the box of `node` builds no children because it skips its contents off screen.
    /// A box whose descendants a geometry read measured keeps its children, and still skips its
    /// contents for paint, hit testing and `innerText`.
    #[inline]
    pub(crate) fn skips_auto_children(&self, node: NodeId) -> bool {
        self.auto_skipped.contains(&node) && !self.auto_materialized.contains(&node)
    }

    /// The last rendered content size of an `auto` element.
    #[inline]
    pub(crate) fn auto_size(&self, node: NodeId) -> Option<(f32, f32)> {
        self.auto_sizes.get(&node).copied()
    }

    /// Set the remembered sizes that the next box styles may use.
    #[inline]
    pub(crate) fn set_auto_sizes(&mut self, sizes: FxHashMap<NodeId, (f32, f32)>) {
        self.auto_sizes = sizes;
    }

    /// Remember the content size of one rendered `auto` element.
    #[inline]
    pub(crate) fn set_auto_size(&mut self, node: NodeId, size: (f32, f32)) {
        self.auto_sizes.insert(node, size);
    }

    /// Look up or insert a [`StyleId`] keyed by a Stylo `ComputedValues` pointer.
    #[inline]
    pub fn style_id_for_computed(&self, ptr: usize) -> Option<StyleId> {
        self.computed_style_ids.get(&ptr).copied()
    }

    /// Record a `ComputedValues` pointer -> [`StyleId`] mapping.
    #[inline]
    pub fn cache_computed_style(&mut self, ptr: usize, id: StyleId) {
        self.computed_style_ids.insert(ptr, id);
    }

    /// Drop raw-pointer cached style ids before re-extracting dirty styles.
    #[inline]
    pub fn clear_computed_style_cache(&mut self) {
        // Not `clear`, which keeps the capacity of the first build: every later restyle would
        // then sweep a map as large as the page instead of the styles it touched.
        self.computed_style_ids = FxHashMap::default();
        crate::style_extract::clear_extract_cache();
    }

    /// Look up a cached inline text override for `base`.
    #[inline]
    pub fn inline_text_style(&self, base: StyleId) -> Option<StyleId> {
        self.styles.inline_text(base)
    }

    /// Cache the inline text override style for `base`.
    #[inline]
    pub fn cache_inline_text_style(&mut self, base: StyleId, inline: StyleId) {
        self.styles.set_inline_text(base, inline);
    }

    /// Append a [`BoxStyle`] to the style table and return its [`StyleId`].
    #[inline]
    pub fn push_style(&mut self, style: BoxStyle) -> StyleId {
        let hash = style.hash64();
        self.push_style_hashed(style, hash)
    }

    /// Append a [`BoxStyle`] with a precomputed layout hash.
    #[inline]
    pub fn push_style_hashed(&mut self, style: BoxStyle, hash: u64) -> StyleId {
        let ruby =
            u8::from(style.display.is_ruby_part() || style.display == DisplayMode::BlockRuby);
        let id = self.styles.push(style, hash);
        let index = id.0 as usize;
        let word = index >> 6;
        if word >= self.style_is_ruby.len() {
            self.style_is_ruby.resize(word + 1, 0);
        }
        if let Some(bits) = self.style_is_ruby.get_mut(word) {
            let bit = 1u64 << (index & 63);
            if ruby != 0 {
                *bits |= bit;
            } else {
                *bits &= !bit;
            }
        }
        id
    }

    /// Find a style with this hash and value. A new hash costs no search, and an old one looks at
    /// a single style unless hashes collide.
    pub fn find_style_with_hash(&self, style: &BoxStyle, hash: u64) -> Option<StyleId> {
        self.styles.find(style, hash)
    }

    /// Give boxes their new styles, free the styles that nothing uses any more, and return the
    /// boxes that changed. A style set in another way after the build is not counted as used.
    pub(crate) fn restyle_boxes(&mut self, restyled: Vec<(BoxId, StyleId)>) -> Vec<BoxId> {
        if restyled.is_empty() {
            return Vec::new();
        }
        let boxes = &self.boxes;
        let nodes = (0..boxes.len() as u32).filter_map(|index| boxes.get(index));
        self.styles.count_boxes(nodes.map(|node| node.style_id));
        let mut changed = Vec::new();
        for (id, style) in restyled {
            let Some(node) = self.boxes.get_mut(id.index()) else {
                continue;
            };
            let old = std::mem::replace(&mut node.style_id, style);
            if old != style {
                self.styles.hold(style);
                self.styles.release(old);
                changed.push(id);
            }
        }
        self.styles.free_unheld();
        let styles = &self.styles;
        self.computed_style_ids
            .retain(|_, id| styles.get(*id).is_some());
        changed
    }

    /// Borrow a [`BoxStyle`] by its [`StyleId`].
    #[inline]
    pub fn style_by_id(&self, id: StyleId) -> &BoxStyle {
        self.styles.get(id).expect("a style in use has a slot")
    }

    /// Return the cached 64-bit layout hash of style `id`.
    #[inline]
    pub fn style_hash(&self, id: StyleId) -> u64 {
        self.styles.hash(id).unwrap_or(0)
    }

    /// Borrow the [`BoxStyle`] of box `id`.
    #[inline]
    pub fn style(&self, id: BoxId) -> Option<&BoxStyle> {
        let node = self.get(id)?;
        self.styles.get(node.style_id)
    }

    /// Number of style slots, with the vacant ones: inline layout numbers the styles it derives
    /// for one pass from here on, so no slot may have an id this high.
    #[inline]
    pub fn style_count(&self) -> usize {
        self.styles.slot_count()
    }

    #[cfg(test)]
    pub(crate) fn live_style_count(&self) -> usize {
        self.styles.live_count()
    }

    /// Whether an anchor places or sizes any box in the tree. Such a box moves with the anchor, and
    /// nothing in between has to change for that.
    #[inline]
    pub fn uses_anchors(&self) -> bool {
        self.styles.has_anchors()
    }

    /// Whether any box has a vertical writing mode. Its lines are as long as the room below them,
    /// which is a height that no other box reads.
    #[inline]
    pub(crate) fn has_vertical_text(&self) -> bool {
        self.styles.has_vertical_text()
    }

    /// Store non-default metadata and return its side-table index.
    #[inline]
    pub fn push_meta(&mut self, meta: BoxMetadata) -> u32 {
        let is_default = meta.natural_width.is_none()
            && meta.natural_height.is_none()
            && meta.aspect_ratio.is_none()
            && meta.col_span == 1
            && meta.row_span == 1
            && !meta.is_form_control
            && !meta.has_natural_size;
        if is_default {
            return NO_EXTRA;
        }
        let idx = u32::try_from(self.meta_table.len()).expect("box meta table exceeded u32");
        self.meta_table.push(meta);
        idx
    }

    /// Borrow metadata for `id`, falling back to [`DEFAULT_META`].
    #[inline]
    pub fn meta_of(&self, id: BoxId, node: &BoxNode) -> &BoxMetadata {
        self.meta_at(node.kind, self.extra_of(id, node))
    }

    /// Borrow metadata at side-table index `extra`, which is [`NO_EXTRA`] for none.
    #[inline]
    fn meta_at(&self, kind: BoxKind, extra: u32) -> &BoxMetadata {
        if kind == BoxKind::Text || extra == NO_EXTRA {
            return &DEFAULT_META;
        }
        self.meta_table.get(extra as usize).unwrap_or(&DEFAULT_META)
    }

    /// The side-table index of `id`, or [`NO_EXTRA`] when its box has none.
    #[inline]
    pub(crate) fn extra_of(&self, id: BoxId, node: &BoxNode) -> u32 {
        if node.flags & BOX_FLAG_HAS_EXTRA == 0 {
            return NO_EXTRA;
        }
        self.extra.get(&id).copied().unwrap_or(NO_EXTRA)
    }

    /// Borrow metadata for box `id`.
    #[inline]
    pub fn meta(&self, id: BoxId) -> &BoxMetadata {
        self.get(id)
            .map_or(&DEFAULT_META, |node| self.meta_of(id, node))
    }

    /// Allocate a detached box and return its id.
    #[inline(always)]
    pub fn alloc_box(&mut self, node: BoxNode) -> BoxId {
        self.alloc_box_with_extra(node, NO_EXTRA)
    }

    /// Allocate a detached box whose side-table index is `extra`, [`NO_EXTRA`] for none.
    #[inline(always)]
    pub fn alloc_box_with_extra(&mut self, mut node: BoxNode, extra: u32) -> BoxId {
        let style_index = node.style_id.0 as usize;
        let is_ruby = self
            .style_is_ruby
            .get(style_index >> 6)
            .is_some_and(|bits| bits & (1u64 << (style_index & 63)) != 0);
        self.has_ruby |= is_ruby;
        let is_control =
            node.kind == BoxKind::Replaced && self.meta_at(node.kind, extra).is_form_control;
        if extra == NO_EXTRA {
            node.flags &= !BOX_FLAG_HAS_EXTRA;
        } else {
            node.flags |= BOX_FLAG_HAS_EXTRA;
        }
        let id = self.boxes.alloc(node);
        if extra != NO_EXTRA {
            self.extra.insert(id, extra);
        }
        if is_control {
            self.form_controls.push(id);
        }
        id
    }

    /// Add a control that is no replaced box, so that a change of its state is noticed.
    pub(crate) fn note_form_control(&mut self, id: BoxId) {
        self.form_controls.push(id);
    }

    pub(crate) fn form_controls(&self) -> &[BoxId] {
        &self.form_controls
    }

    /// Give the boxes of texts, as pairs of the old and the new node, to the texts that took their
    /// place. Nothing else in a box depends on which node its text comes from.
    pub(crate) fn rename_texts(&mut self, texts: impl Iterator<Item = (NodeId, NodeId)>) {
        let texts: FxHashMap<NodeId, NodeId> = texts.collect();
        if texts.is_empty() {
            return;
        }
        for index in 0..self.boxes.len() as u32 {
            let node = self.boxes.get_mut(index);
            let Some(node) = node.filter(|node| node.kind == BoxKind::Text) else {
                continue;
            };
            let new = node.node_id.and_then(|old| texts.get(&old).copied());
            node.node_id = new.or(node.node_id);
        }
    }

    /// Whether any box in the tree is a ruby container or a part of one.
    #[inline]
    pub fn has_ruby(&self) -> bool {
        self.has_ruby
    }

    /// Whether `root` or a box in it is ruby or part of one, or a split inline piece, which a
    /// layout in place cannot lay out again.
    pub fn subtree_has_ruby_or_split(&self, root: BoxId) -> bool {
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let Some(node) = self.get(id) else {
                continue;
            };
            let is_ruby = node.kind == BoxKind::Ruby
                || self.style(id).is_some_and(|style| {
                    style.display.is_ruby_part() || style.display == DisplayMode::BlockRuby
                });
            let is_split = self.split_block_node(id).is_some()
                || node.node_id.is_some_and(|node| self.is_split_inline(node));
            if is_ruby || is_split {
                return true;
            }
            stack.extend(self.children(id));
        }
        false
    }

    /// Allocate a detached box using an explicit owned [`BoxStyle`] (convenience for tests).
    pub fn alloc_box_with_style(
        &mut self,
        kind: BoxKind,
        node_id: Option<NodeId>,
        style: BoxStyle,
    ) -> BoxId {
        let style_id = self.push_style(style);
        self.alloc_box(BoxNode::new(kind, node_id, style_id))
    }

    /// Allocate a text box backed by synthetic text (when no DOM text node owns it).
    pub fn alloc_synthetic_text(&mut self, text: String, style_id: StyleId) -> BoxId {
        let idx = u32::try_from(self.synthetic_texts.len()).expect("synthetic text table exceeded");
        if !text.is_ascii() {
            self.synthetic_non_ascii
                .extend(text.chars().filter(|ch| !ch.is_ascii()));
        }
        self.synthetic_texts.push(SyntheticText {
            text: text.into_boxed_str(),
            source: None,
        });
        let node = BoxNode::new(BoxKind::Text, None, style_id);
        self.alloc_box_with_extra(node, idx)
    }

    /// Allocate a text box that shows only `slice` of DOM text `node`. The box keeps the node,
    /// so hits, selections and ranges still land in the text that the page wrote.
    pub fn alloc_text_slice(&mut self, node: NodeId, style: StyleId, slice: TextSlice) -> BoxId {
        let mut text = BoxNode::new(BoxKind::Text, Some(node), style);
        text.flags = BOX_FLAG_TEXT_SLICE;
        let extra = self.push_text_slice(slice);
        self.alloc_box_with_extra(text, extra)
    }

    pub(crate) fn push_text_slice(&mut self, slice: TextSlice) -> u32 {
        let idx = u32::try_from(self.text_slices.len()).expect("text slice table exceeded");
        self.text_slices.push(slice);
        idx
    }

    #[inline]
    pub fn text_slice(&self, id: BoxId, node: &BoxNode) -> Option<TextSlice> {
        if node.flags & BOX_FLAG_TEXT_SLICE == 0 {
            return None;
        }
        self.text_slices
            .get(self.extra_of(id, node) as usize)
            .copied()
    }

    /// Record that `pseudo` of `origin` generated box `id`, since generated boxes carry no DOM
    /// node and both hit testing and paint must still reach their element.
    pub fn set_pseudo_source(&mut self, id: BoxId, origin: NodeId, pseudo: PseudoElement) {
        let source = PseudoSource {
            origin,
            pseudo,
            parent: None,
        };
        self.store_pseudo_source(id, source);
    }

    /// Record `source` in the side record of a synthetic text box, or in the map for other boxes.
    fn store_pseudo_source(&mut self, id: BoxId, source: PseudoSource) {
        let index = self
            .get(id)
            .and_then(|node| self.synthetic_text_index(id, node));
        if let Some(entry) = index.and_then(|index| self.synthetic_texts.get_mut(index)) {
            entry.source = Some(source);
        } else {
            self.pseudo_sources.insert(id, source);
        }
    }

    /// The pseudo source of `id`, wherever the box keeps it.
    fn pseudo_source_of(&self, id: BoxId) -> Option<&PseudoSource> {
        let node = self.get(id)?;
        if let Some(index) = self.synthetic_text_index(id, node) {
            return self
                .synthetic_texts
                .get(index)
                .and_then(|text| text.source.as_ref());
        }
        self.pseudo_sources.get(&id)
    }

    /// The index of `id` in `synthetic_texts`, if the box is a synthetic text box.
    fn synthetic_text_index(&self, id: BoxId, node: &BoxNode) -> Option<usize> {
        let is_synthetic = node.kind == BoxKind::Text && node.flags & BOX_FLAG_TEXT_SLICE == 0;
        if !is_synthetic || node.flags & BOX_FLAG_HAS_EXTRA == 0 {
            return None;
        }
        Some(self.extra_of(id, node) as usize)
    }

    /// Record the image URL of a generated replaced box, which has no DOM node to find it by.
    pub fn set_content_image_url(&mut self, id: BoxId, url: String) {
        self.content_images.insert(id, url);
    }

    /// The image URL of the generated replaced box id, for paint.
    pub fn content_image_url(&self, id: BoxId) -> Option<&str> {
        self.content_images.get(&id).map(String::as_str)
    }

    /// Allocate the box of a `::first-letter`, to which the caller appends the text box. Unlike
    /// `set_pseudo_source`, this takes a source that can inherit from another box than `origin`.
    pub fn alloc_first_letter(
        &mut self,
        kind: BoxKind,
        style_id: StyleId,
        source: PseudoSource,
    ) -> BoxId {
        let id = self.alloc_box(BoxNode::new(kind, None, style_id));
        self.store_pseudo_source(id, source);
        id
    }

    /// Allocate the detached pseudo box paint uses to resolve a `::first-line` style.
    pub fn alloc_first_line_box(&mut self, origin: NodeId, style_id: StyleId) -> BoxId {
        if let Some(&id) = self.first_line_boxes.get(&origin) {
            return id;
        }
        let id = self.alloc_box(BoxNode::new(BoxKind::Inline, None, style_id));
        self.store_pseudo_source(
            id,
            PseudoSource {
                origin,
                pseudo: PseudoElement::FirstLine,
                parent: None,
            },
        );
        self.first_line_boxes.insert(origin, id);
        id
    }

    /// The detached `::first-line` pseudo box of `origin`, if it has one.
    pub fn first_line_box(&self, origin: NodeId) -> Option<BoxId> {
        self.first_line_boxes.get(&origin).copied()
    }

    /// The `::first-letter` box that text box `node` fills, if any. Runs of that text have a DOM
    /// node, so they need this to paint in the style of the letter.
    pub fn first_letter_box(&self, node: &BoxNode) -> Option<BoxId> {
        let parent = node.parent?;
        let source = self.pseudo_source_of(parent)?;
        source.pseudo.is_first_letter().then_some(parent)
    }

    /// The pseudo-element whose principal box is `id`. Bare text boxes (text markers, and text of
    /// a `display: contents` pseudo) are not one: they have no background, border or effects.
    pub fn pseudo_box(&self, id: BoxId) -> Option<PseudoSource> {
        let source = self.pseudo_source_of(id)?;
        let is_text = self.get(id)?.kind == BoxKind::Text;
        (!is_text).then_some(*source)
    }

    /// Whether `id` is the text box of an inside `disc`, `circle` or `square` marker. Such a
    /// marker takes its advance from the font size, not from the glyph it holds.
    pub fn is_symbol_marker_text(&self, id: BoxId) -> bool {
        let Some(node) = self.get(id) else {
            return false;
        };
        if node.kind != BoxKind::Text || node.is_outside_marker() {
            return false;
        }
        let is_marker = matches!(
            self.pseudo_source_of(id).map(|source| source.pseudo),
            Some(PseudoElement::Marker | PseudoElement::PickerIcon)
        );
        is_marker
            && matches!(
                self.style_by_id(node.style_id).list_style_type(),
                ListStyleType::Disc
                    | ListStyleType::Circle
                    | ListStyleType::Square
                    | ListStyleType::DisclosureOpen
                    | ListStyleType::DisclosureClosed
            )
    }

    /// The element that a hit on generated box `id` targets. A hit on bare generated text has
    /// none and resolves through the box's parent instead.
    #[inline]
    pub fn pseudo_origin(&self, id: BoxId) -> Option<NodeId> {
        Some(self.pseudo_box(id)?.origin)
    }

    /// The pseudo-element that generated box `id` or the pseudo box around it. The nearest DOM
    /// ancestor cannot stand in for its origin, which may be `display: contents`.
    pub fn generating_pseudo(&self, id: BoxId) -> Option<PseudoSource> {
        let mut current = Some(id);
        while let Some(id) = current {
            if let Some(source) = self.pseudo_source_of(id) {
                return Some(*source);
            }
            let node = self.get(id)?;
            if node.node_id.is_some() {
                return None;
            }
            current = node.parent;
        }
        None
    }

    /// Distinct non-ASCII characters of the synthetic texts, collected at allocation so that font
    /// selection never has to walk the boxes after a layout.
    pub fn synthetic_non_ascii(&self) -> impl Iterator<Item = char> + '_ {
        self.synthetic_non_ascii.iter().copied()
    }

    /// Borrow text for a `BoxKind::Text` node without allocating.
    #[inline]
    pub fn text<'a>(&'a self, id: BoxId, doc: &'a Document) -> Option<&'a str> {
        let node = self.get(id)?;
        self.text_of(id, node, doc)
    }

    /// Borrow synthetic text (if any) without needing a [`Document`].
    #[inline]
    pub fn synthetic_text_of(&self, id: BoxId, node: &BoxNode) -> Option<&str> {
        let is_synthetic = node.kind == BoxKind::Text && node.flags & BOX_FLAG_TEXT_SLICE == 0;
        if !is_synthetic || node.flags & BOX_FLAG_HAS_EXTRA == 0 {
            return None;
        }
        self.synthetic_text_index(id, node)
            .and_then(|index| self.synthetic_texts.get(index))
            .map(|text| text.text.as_ref())
    }

    /// Borrow text for `node`, reading directly from `doc` for DOM text nodes.
    #[inline]
    pub fn text_of<'a>(&'a self, id: BoxId, node: &BoxNode, doc: &'a Document) -> Option<&'a str> {
        if node.kind != BoxKind::Text {
            return None;
        }
        if let Some(slice) = self.text_slice(id, node) {
            let text = node.node_id.and_then(|nid| doc.text(nid))?;
            return text.get(slice.start as usize..slice.end as usize);
        }
        if node.flags & BOX_FLAG_HAS_EXTRA != 0 {
            return self
                .synthetic_text_index(id, node)
                .and_then(|index| self.synthetic_texts.get(index))
                .map(|text| text.text.as_ref());
        }
        node.node_id.and_then(|nid| doc.text(nid))
    }

    /// Append `child` as the last child of `parent`.
    pub fn append_child(&mut self, parent: BoxId, child: BoxId) {
        self.append_children(parent, [child]);
    }

    /// Append `children` in order after the last child of `parent`. The walk to that child is
    /// done once, so a box that gets many children at once links them in one pass.
    pub fn append_children(&mut self, parent: BoxId, children: impl IntoIterator<Item = BoxId>) {
        let mut tail = self.last_child_of(parent);
        for child in children {
            self.link_child(parent, tail, child);
            tail = Some(child);
        }
    }

    /// The last child of `parent`, found by walking its children.
    fn last_child_of(&self, parent: BoxId) -> Option<BoxId> {
        let mut child = self.get(parent)?.first_child?;
        while let Some(next) = self.get(child).and_then(|node| node.next_sibling) {
            child = next;
        }
        Some(child)
    }

    /// Link `child` after `tail`, or as the first child of `parent` when `tail` is `None`.
    fn link_child(&mut self, parent: BoxId, tail: Option<BoxId>, child: BoxId) {
        if parent == child {
            return;
        }
        if let Some(tail) = tail {
            if let Some(tail_box) = self.boxes.get_mut(tail.index()) {
                tail_box.next_sibling = Some(child);
            }
        } else if let Some(parent_box) = self.boxes.get_mut(parent.index()) {
            parent_box.first_child = Some(child);
        }
        if let Some(child_box) = self.boxes.get_mut(child.index()) {
            child_box.parent = Some(parent);
            child_box.next_sibling = None;
        }
    }

    /// Borrow a box by id.
    #[inline]
    pub fn get(&self, id: BoxId) -> Option<&BoxNode> {
        self.boxes.get(id.index())
    }

    /// Mutably borrow a box by id.
    #[inline]
    pub fn get_mut(&mut self, id: BoxId) -> Option<&mut BoxNode> {
        self.boxes.get_mut(id.index())
    }

    /// Set the root box id.
    pub fn set_root(&mut self, id: BoxId) {
        self.root = Some(id);
    }

    /// Return the root box id.
    #[inline]
    pub fn root(&self) -> Option<BoxId> {
        self.root
    }

    /// Number of live boxes.
    #[inline]
    pub fn len(&self) -> usize {
        self.boxes.len()
    }

    /// Whether the tree contains no boxes.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The new ids of kept boxes whose generated text changed, which is not compared for `kept`. No
    /// dirty bit marks it, because a counter or a quote can change text far from its element.
    pub(crate) fn changed_generated_text<'a>(
        &'a self,
        new: &'a BoxTree,
        kept: &'a KeptBoxes,
    ) -> impl Iterator<Item = BoxId> + 'a {
        let text = |tree: &'a BoxTree, id| tree.synthetic_text_of(id, tree.get(id)?);
        let changed = move |&(old, id): &(BoxId, BoxId)| text(self, old) != text(new, id);
        kept.iter().filter(changed).map(|(_, id)| id)
    }

    /// Whether the box takes line names from the grid around it. They depend on its position there
    /// and no cache key holds them.
    pub(crate) fn is_subgrid(&self, id: BoxId) -> bool {
        self.style(id).is_some_and(|style| {
            *style.grid_template_columns() == GridTrackList::Subgrid
                || *style.grid_template_rows() == GridTrackList::Subgrid
        })
    }

    /// Record that `id` holds block children of the inline element `node`.
    pub fn set_split_block(&mut self, id: BoxId, node: NodeId) {
        self.split_blocks.insert(id, node);
        self.split_nodes.entry(node).or_insert(id);
        self.split_node_bits.insert(node.index());
    }

    /// The inline element whose block children `id` holds.
    #[inline]
    pub fn split_block_node(&self, id: BoxId) -> Option<NodeId> {
        if self.split_blocks.is_empty() {
            return None;
        }
        self.split_blocks.get(&id).copied()
    }

    /// Whether blocks inside the inline element `node` split it.
    #[inline]
    pub fn is_split_inline(&self, node: NodeId) -> bool {
        self.split_node_bits.contains(node.index()) && self.split_nodes.contains_key(&node)
    }

    /// Whether blocks split any inline element.
    #[inline]
    pub fn has_split_inlines(&self) -> bool {
        !self.split_nodes.is_empty()
    }

    /// The box that holds every piece of the split inline element `node`.
    pub fn split_container(&self, node: NodeId) -> Option<BoxId> {
        self.get(*self.split_nodes.get(&node)?)?.parent
    }

    /// Iterate direct children of `parent` without allocating.
    pub fn children(&self, parent: BoxId) -> BoxChildren<'_> {
        let next = self.get(parent).and_then(|b| b.first_child);
        BoxChildren { tree: self, next }
    }
}

/// Zero-allocation iterator over direct children of a [`BoxNode`].
pub struct BoxChildren<'a> {
    tree: &'a BoxTree,
    next: Option<BoxId>,
}

impl Iterator for BoxChildren<'_> {
    type Item = BoxId;

    fn next(&mut self) -> Option<Self::Item> {
        let current = self.next?;
        #[cfg(test)]
        crate::sibling_visits::record();
        self.next = self.tree.get(current).and_then(|b| b.next_sibling);
        Some(current)
    }
}
