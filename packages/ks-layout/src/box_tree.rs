// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Arena-allocated CSS box tree and shared node metadata.

use ks_dom::arena::ChunkedArena;
use ks_dom::NodeId;

use crate::style_extract::{BoxStyle, DisplayMode};
use crate::BoxId;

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
    TableCaption,
    Replaced,
    Text,
    AnonymousBlock,
    AnonymousTableWrapper,
}

impl BoxKind {
    /// Map a computed CSS `display` value to its primary box kind.
    pub const fn from_display(display: DisplayMode) -> Option<Self> {
        match display {
            DisplayMode::None | DisplayMode::Contents => None,
            DisplayMode::Block | DisplayMode::ListItem | DisplayMode::FlowRoot => Some(Self::Block),
            DisplayMode::Inline => Some(Self::Inline),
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
            DisplayMode::TableColumn | DisplayMode::TableColumnGroup => None,
        }
    }

    /// Whether this box participates in inline-level flow.
    pub const fn is_inline_level(self) -> bool {
        matches!(self, Self::Inline | Self::InlineBlock | Self::Text)
    }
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
}

/// A single CSS layout box stored inside [`BoxTree`].
#[derive(Clone, Debug)]
pub struct BoxNode {
    pub kind: BoxKind,
    pub node_id: Option<NodeId>,
    pub style: BoxStyle,
    pub text: Option<String>,
    pub meta: BoxMetadata,
    pub parent: Option<BoxId>,
    pub first_child: Option<BoxId>,
    pub last_child: Option<BoxId>,
    pub next_sibling: Option<BoxId>,
}

impl BoxNode {
    /// Construct an unlinked box node with default metadata.
    pub fn new(kind: BoxKind, node_id: Option<NodeId>, style: BoxStyle) -> Self {
        Self {
            kind,
            node_id,
            style,
            text: None,
            meta: BoxMetadata {
                col_span: 1,
                row_span: 1,
                ..BoxMetadata::default()
            },
            parent: None,
            first_child: None,
            last_child: None,
            next_sibling: None,
        }
    }

    /// Construct an inline text box carrying literal text.
    pub fn text_box(node_id: Option<NodeId>, text: String, style: BoxStyle) -> Self {
        let mut node = Self::new(BoxKind::Text, node_id, style);
        node.text = Some(text);
        node
    }
}

/// Chunked arena owning the CSS box tree for one layout pass.
#[derive(Debug, Default)]
pub struct BoxTree {
    boxes: ChunkedArena<BoxNode>,
    root: Option<BoxId>,
}

impl BoxTree {
    /// Create an empty box tree.
    pub fn new() -> Self {
        Self::default()
    }

    /// Reset all boxes.
    pub fn clear(&mut self) {
        self.boxes.clear();
        self.root = None;
    }

    /// Allocate a detached box and return its id.
    pub fn alloc_box(&mut self, node: BoxNode) -> BoxId {
        let idx = self.boxes.alloc(node);
        BoxId::from_index(idx).expect("box arena index must fit in BoxId")
    }

    /// Append `child` as the last child of `parent`.
    pub fn append_child(&mut self, parent: BoxId, child: BoxId) {
        if parent == child {
            return;
        }
        let prev_last = self.boxes.get(parent.index()).and_then(|b| b.last_child);
        if let Some(prev) = prev_last {
            if let Some(prev_box) = self.boxes.get_mut(prev.index()) {
                prev_box.next_sibling = Some(child);
            }
        }
        if let Some(parent_box) = self.boxes.get_mut(parent.index()) {
            if parent_box.first_child.is_none() {
                parent_box.first_child = Some(child);
            }
            parent_box.last_child = Some(child);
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
        self.boxes.live_count()
    }

    /// Whether the tree contains no boxes.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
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
        self.next = self.tree.get(current).and_then(|b| b.next_sibling);
        Some(current)
    }
}
