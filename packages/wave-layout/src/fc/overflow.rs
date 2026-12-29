//! Viewport overflow propagation and scroll extents.

use super::LayoutCtx;
use crate::box_tree::BoxNode;
use crate::fragment::FragmentTree;
use crate::geometry::PhysicalSize;
use crate::style_extract::{BoxStyle, OverflowMode};
use crate::BoxId;

/// Whether an overflow value makes a box the root of a block formatting context.
pub(crate) fn overflow_establishes_bfc(mode: OverflowMode) -> bool {
    matches!(
        mode,
        OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto
    )
}

/// Whether a `body` box hands its overflow to the viewport, which then takes the root's.
pub(crate) fn body_overflow_propagates(ctx: &LayoutCtx<'_>, node: &BoxNode) -> bool {
    let (Some(node_id), Some(doc), Some(parent)) = (node.node_id, ctx.doc, node.parent) else {
        return false;
    };
    if !doc
        .element(node_id)
        .is_some_and(|el| &**doc.tag_name(el) == "body")
    {
        return false;
    }
    let Some(parent_node) = ctx.boxes.get(parent) else {
        return false;
    };
    let parent_is_root = Some(parent) == ctx.boxes.root()
        || parent_node
            .node_id
            .and_then(|id| doc.element(id))
            .is_some_and(|el| &**doc.tag_name(el) == "html");
    if !parent_is_root {
        return false;
    }
    let style = ctx.boxes.style_by_id(parent_node.style_id);
    style.overflow_x == OverflowMode::Visible && style.overflow_y == OverflowMode::Visible
}

/// Whether the box cuts its own overflow. That of the root element, and of a `body` below a root
/// without any, belongs to the viewport, however small their boxes are.
pub(crate) fn clips_own_overflow(ctx: &LayoutCtx<'_>, box_id: BoxId, style: &BoxStyle) -> bool {
    if style.overflow_x == OverflowMode::Visible && style.overflow_y == OverflowMode::Visible {
        return false;
    }
    let Some(node) = ctx.boxes.get(box_id) else {
        return true;
    };
    let is_root_element = node.node_id.zip(ctx.doc).is_some_and(|(id, doc)| {
        let links = doc.links(id);
        links.is_some_and(|links| links.parent == Some(doc.root()))
    });
    !is_root_element && !body_overflow_propagates(ctx, node)
}

#[derive(Clone, Copy, Default)]
pub(crate) struct ScrollEnd {
    pub(super) padding_x: f32,
    pub(super) padding_y: f32,
    pub(crate) include_margins: bool,
}

impl ScrollEnd {
    pub(crate) fn new(style: &BoxStyle, padding_x: f32, padding_y: f32) -> Self {
        Self {
            padding_x,
            padding_y,
            include_margins: overflow_establishes_bfc(style.overflow_x)
                || overflow_establishes_bfc(style.overflow_y)
                || style.has_contain_cb(),
        }
    }

    pub(crate) fn extent(
        self,
        clips: bool,
        scroll: PhysicalSize,
        border: PhysicalSize,
        margin: (f32, f32),
        shift: (f32, f32),
    ) -> PhysicalSize {
        let (margin_x, margin_y) = margin;
        let mut size = border;
        if !clips {
            size.width = size.width.max(scroll.width);
            size.height = size.height.max(scroll.height);
        }
        // End padding follows the direct child's flow margin edge and only a
        // scroller extends it; a relative offset does not move that edge.
        let margin = |m: f32| if self.include_margins { m } else { m.min(0.0) };
        let pad = |p: f32| if self.include_margins { p } else { 0.0 };
        size.width = size
            .width
            .max(border.width + margin(margin_x) + pad(self.padding_x) - shift.0);
        size.height = size
            .height
            .max(border.height + margin(margin_y) + pad(self.padding_y) - shift.1);
        size
    }

    pub(super) fn child_size(
        self,
        child: &crate::fragment::Fragment,
        tree: &FragmentTree,
        margin_x: f32,
        margin_y: f32,
        shift: (f32, f32),
    ) -> PhysicalSize {
        self.extent(
            child.clips_overflow(),
            child.scroll_overflow(tree),
            child.border_size(),
            (margin_x, margin_y),
            shift,
        )
    }
}
