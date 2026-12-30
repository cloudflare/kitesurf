//! Box predicates and containing-block walks.

use super::LayoutCtx;
use crate::box_tree::{is_inline_level_box, BoxKind};
use crate::fragment::FragmentInit;
use crate::geometry::PhysicalRect;
use crate::style_extract::{BoxStyle, OverflowMode, PositionKind};
use crate::{BoxId, FragmentId};

impl<'a> LayoutCtx<'a> {
    /// Allocate an empty leaf fragment when a stale or missing `BoxId` is passed.
    pub(crate) fn alloc_empty_fragment(&mut self, box_id: BoxId) -> FragmentId {
        self.fragments
            .alloc_fragment(FragmentInit::new(box_id, None, PhysicalRect::default()))
    }

    /// Resolve text string for a `BoxKind::Text` box from its override or `Document`.
    pub fn box_text(&self, box_id: BoxId) -> &str {
        let Some(node) = self.boxes.get(box_id) else {
            return "";
        };
        if let Some(s) = self.boxes.synthetic_text_of(box_id, node) {
            return s;
        }
        self.doc
            .and_then(|doc| self.boxes.text_of(box_id, node, doc))
            .unwrap_or("")
    }

    /// Helper predicate checking whether `box_id` establishes an inline-only container.
    pub fn has_only_inline_children(&self, box_id: BoxId) -> bool {
        let boxes = self.boxes;
        if boxes
            .get(box_id)
            .is_some_and(crate::box_tree::BoxNode::is_inline_dom_direct)
        {
            return true;
        }
        let mut saw_any = false;
        let all_inline = boxes.children(box_id).all(|id| {
            let Some(child) = boxes.get(id) else {
                return true;
            };
            let style = boxes.style_by_id(child.style_id);
            if matches!(style.position, PositionKind::Absolute | PositionKind::Fixed) {
                return true;
            }
            // A float after inline content belongs to its line. One before it does not need one.
            if style.float != crate::style_extract::FloatSide::None {
                return saw_any;
            }
            saw_any = true;
            is_inline_level_box(child.kind, style.display)
        });
        all_inline && saw_any
    }

    /// Whether `box_id` is a direct flex or grid item.
    pub fn is_flex_or_grid_item(&self, box_id: BoxId) -> bool {
        let Some(parent) = self.boxes.get(box_id).and_then(|node| node.parent) else {
            return false;
        };
        self.boxes
            .get(parent)
            .is_some_and(|node| matches!(node.kind, BoxKind::Flex | BoxKind::Grid))
    }

    /// Whether `box_id` establishes a stacking context.
    pub fn creates_stacking_context(&self, box_id: BoxId) -> bool {
        self.boxes
            .style(box_id)
            .is_some_and(|style| style.creates_stacking_context(self.is_flex_or_grid_item(box_id)))
    }

    /// Nearest scroll container along the containing-block chain, or the root fragment.
    pub fn scroll_container_fragment(&self, box_id: BoxId) -> Option<FragmentId> {
        let mut current = self.boxes.get(box_id).and_then(|node| node.parent);
        while let Some(ancestor) = current {
            let Some(node) = self.boxes.get(ancestor) else {
                break;
            };
            let style = self.boxes.style_by_id(node.style_id);
            let clips = style.overflow_x != OverflowMode::Visible
                || style.overflow_y != OverflowMode::Visible
                || style.clips_paint_contain();
            if clips {
                if let Some(frag) = self.box_fragment(ancestor) {
                    return Some(frag);
                }
            }
            current = self.containing_block_parent(node.parent, style);
        }
        self.fragments.root()
    }

    fn box_fragment(&self, box_id: BoxId) -> Option<FragmentId> {
        let node = self.boxes.get(box_id)?;
        let node_id = node.node_id?;
        self.fragments.fragments_for_node(node_id).first().copied()
    }

    pub(super) fn containing_block_parent(
        &self,
        parent: Option<BoxId>,
        style: &BoxStyle,
    ) -> Option<BoxId> {
        match style.position {
            PositionKind::Fixed => self.nearest_cb_ancestor(parent, BoxStyle::is_fixed_cb),
            PositionKind::Absolute => self.nearest_cb_ancestor(parent, BoxStyle::is_abs_cb),
            _ => parent,
        }
    }

    fn nearest_cb_ancestor(
        &self,
        mut current: Option<BoxId>,
        establishes: impl Fn(&BoxStyle) -> bool,
    ) -> Option<BoxId> {
        while let Some(id) = current {
            let node = self.boxes.get(id)?;
            if establishes(self.boxes.style_by_id(node.style_id)) {
                return Some(id);
            }
            current = node.parent;
        }
        None
    }

    /// Nearest ancestor box fragment that acts as the containing block.
    pub fn ancestor_fragment(&self, box_id: BoxId) -> Option<FragmentId> {
        let mut current = self.boxes.get(box_id).and_then(|node| node.parent);
        while let Some(ancestor) = current {
            let Some(node) = self.boxes.get(ancestor) else {
                break;
            };
            if let Some(node_id) = node.node_id {
                if let Some(&frag) = self.fragments.fragments_for_node(node_id).first() {
                    return Some(frag);
                }
            }
            current = node.parent;
        }
        self.fragments.root()
    }
}

/// Whether `position` takes the box out of the flow of its parent.
#[inline]
pub(crate) fn is_out_of_flow(style: &BoxStyle) -> bool {
    matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
}
