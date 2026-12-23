// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Whether a box notices that its height is given. If not, its layout at the height of its content
//! is also the one that it gets from a container that makes it just as high.

use super::LayoutCtx;
use crate::box_tree::{BoxKind, BoxNode};
use crate::context::ConstraintSpace;
use crate::style_extract::{
    BoxStyle, FlexDirection, FlexWrap, GridTrackList, LengthPct, LengthPctAuto, PositionKind,
    TrackSize,
};
use crate::BoxId;

#[cfg(test)]
thread_local! {
    /// Lay every item out again at its final size, as if all of them noticed. A page has to look
    /// the same with that.
    pub(crate) static ALWAYS_NOTICED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the box takes its height from the one around it. Keywords for the size of the content do
/// not count, as they need no other height.
pub(super) fn follows_container(style: &BoxStyle) -> bool {
    let is_outer =
        |height: LengthPctAuto| height.has_percentage() || height == LengthPctAuto::Stretch;
    let heights = [style.height, style.min_height, style.max_height];
    heights.into_iter().any(is_outer)
}

fn is_fixed(length: &LengthPct) -> bool {
    matches!(length, LengthPct::Px(_))
}

/// Whether the rows of a grid are as high as their items. All others can depend on the height that
/// percentages count from, and so can percentages in its padding while it is measured.
fn has_plain_rows(style: &BoxStyle) -> bool {
    let has_no_template =
        matches!(&style.grid_template_rows, GridTrackList::Tracks(tracks) if tracks.is_empty());
    has_no_template
        && style.grid_auto_rows == TrackSize::Auto
        && is_fixed(&style.row_gap)
        && style.padding.iter().all(is_fixed)
}

impl LayoutCtx<'_> {
    /// Whether the room below a box can change its layout. Lines of vertical text are as long as
    /// that, and in quirks mode heights go through any box.
    pub(crate) fn reads_free_height(&self, space: &ConstraintSpace) -> bool {
        space.quirks_mode || self.boxes.has_vertical_text()
    }

    /// Whether the box looks different if a container gives it the height that it has anyway. Only
    /// blocks and simple flex containers are known not to.
    pub(crate) fn reads_own_height(&self, id: BoxId, space: &ConstraintSpace) -> bool {
        #[cfg(test)]
        {
            if ALWAYS_NOTICED.get() {
                return true;
            }
        }
        let Some(node) = self.boxes.get(id) else {
            return true;
        };
        let style = self.boxes.style_by_id(node.style_id);
        if self.reads_free_height(space) || follows_container(style) || style.aspect_ratio.is_some()
        {
            return true;
        }
        let mut children = self.boxes.children(id);
        match node.kind {
            BoxKind::Block | BoxKind::AnonymousBlock => {
                style.is_multicol()
                    || self.is_fieldset(node.node_id)
                    || children
                        .any(|child| !self.is_placed(child) && self.reads_outer_height(child))
            }
            BoxKind::Flex => {
                let is_column = matches!(
                    style.flex_direction,
                    FlexDirection::Column | FlexDirection::ColumnReverse
                );
                style.flex_wrap != FlexWrap::NoWrap
                    || !is_fixed(&style.row_gap)
                    || children.any(|child| self.reads_height_as_item(child, is_column, space))
            }
            BoxKind::Grid => {
                !has_plain_rows(style)
                    || children
                        .any(|child| !self.is_placed(child) && self.reads_outer_height(child))
            }
            _ => true,
        }
    }

    /// Whether the box can be given a taller height without moving what is in it.
    pub(super) fn stretches_blank(&self, id: BoxId, space: &ConstraintSpace) -> bool {
        let Some(node) = self.boxes.get(id) else {
            return false;
        };
        matches!(
            node.kind,
            BoxKind::Block | BoxKind::AnonymousBlock | BoxKind::InlineBlock
        ) && !self.reads_own_height(id, space)
    }

    /// Whether an item notices that its flex container got a height. A row then measures its items
    /// with that height, and a column gives each of them one.
    fn reads_height_as_item(&self, id: BoxId, is_column: bool, space: &ConstraintSpace) -> bool {
        let Some(node) = self.boxes.get(id) else {
            return true;
        };
        let basis = self.boxes.style_by_id(node.style_id).flex_basis;
        let reads_own = match node.kind {
            BoxKind::Block | BoxKind::AnonymousBlock | BoxKind::Flex => {
                self.reads_own_height(id, space)
            }
            _ => is_column,
        };
        reads_own || (is_column && basis.has_percentage()) || self.reads_outer_height(id)
    }

    /// Whether the height that percentages in the box count from can change its layout. All boxes
    /// but blocks and the like hand it on to what is in them.
    pub(crate) fn reads_outer_height(&self, id: BoxId) -> bool {
        let Some(node) = self.boxes.get(id) else {
            return true;
        };
        let style = self.boxes.style_by_id(node.style_id);
        let is_offset = style.position == PositionKind::Relative
            && (style.inset[0].has_percentage() || style.inset[2].has_percentage());
        match node.kind {
            BoxKind::Text => false,
            _ if follows_container(style) || is_offset => true,
            BoxKind::Block | BoxKind::InlineBlock | BoxKind::Replaced => false,
            BoxKind::Ruby => true,
            BoxKind::Grid if !has_plain_rows(style) => true,
            _ => self
                .boxes
                .children(id)
                .any(|child| self.reads_outer_height(child)),
        }
    }

    /// About how many boxes there are in a box. They get their numbers from the inside out, so this
    /// takes no walk through all of them.
    pub(super) fn boxes_inside(&self, id: BoxId) -> u32 {
        let first_child = |&id: &BoxId| self.boxes.get(id)?.first_child;
        let innermost = std::iter::successors(Some(id), first_child).last();
        innermost.map_or(0, |innermost| id.index().saturating_sub(innermost.index()))
    }

    fn is_placed(&self, id: BoxId) -> bool {
        let position = |node: &BoxNode| self.boxes.style_by_id(node.style_id).position;
        let position = self.boxes.get(id).map(position);
        matches!(position, Some(PositionKind::Absolute | PositionKind::Fixed))
    }
}
