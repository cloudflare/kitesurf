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
    let heights = [style.height, style.min_height(), style.max_height()];
    heights.into_iter().any(is_outer)
}

fn is_fixed(length: &LengthPct) -> bool {
    matches!(length, LengthPct::Px(_))
}

/// Whether the rows of a grid are as high as their items. All others can depend on the height that
/// percentages count from, and so can percentages in its padding while it is measured.
fn has_plain_rows(style: &BoxStyle) -> bool {
    let has_no_template =
        matches!(style.grid_template_rows(), GridTrackList::Tracks(tracks) if tracks.is_empty());
    has_no_template
        && *style.grid_auto_rows() == TrackSize::Auto
        && is_fixed(&style.row_gap())
        && style.padding().iter().all(is_fixed)
}

const KNOWN_OWN: u8 = 1;
const KNOWN_OUTER: u8 = 2;

fn memo_get(memo: &Option<&mut Vec<u8>>, id: BoxId, known: u8) -> Option<bool> {
    let bits = *memo.as_deref()?.get(id.index() as usize)?;
    (bits & known != 0).then(|| bits & (known << 2) != 0)
}

fn memo_put(memo: &mut Option<&mut Vec<u8>>, id: BoxId, known: u8, answer: bool) {
    let Some(memo) = memo.as_deref_mut() else {
        return;
    };
    let index = id.index() as usize;
    if memo.len() <= index {
        memo.resize(index + 1, 0);
    }
    let bits = &mut memo[index];
    *bits = (*bits & !(known | (known << 2))) | known | if answer { known << 2 } else { 0 };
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
        self.reads_free_height(space) || self.reads_own_height_impl(id, None)
    }

    /// The space-free part of `reads_own_height`, kept per box in `memo`.
    pub(crate) fn reads_own_height_memo(&self, id: BoxId, memo: &mut Vec<u8>) -> bool {
        self.reads_own_height_impl(id, Some(memo))
    }

    fn reads_own_height_impl(&self, id: BoxId, mut memo: Option<&mut Vec<u8>>) -> bool {
        #[cfg(test)]
        {
            if ALWAYS_NOTICED.get() {
                return true;
            }
        }
        if let Some(answer) = memo_get(&memo, id, KNOWN_OWN) {
            return answer;
        }
        let answer = self.reads_own_height_box(id, &mut memo);
        memo_put(&mut memo, id, KNOWN_OWN, answer);
        answer
    }

    fn reads_own_height_box(&self, id: BoxId, memo: &mut Option<&mut Vec<u8>>) -> bool {
        let Some(node) = self.boxes.get(id) else {
            return true;
        };
        let style = self.boxes.style_by_id(node.style_id);
        if follows_container(style) || style.aspect_ratio().is_some() {
            return true;
        }
        let mut children = self.boxes.children(id);
        match node.kind {
            BoxKind::Block | BoxKind::AnonymousBlock => {
                style.is_multicol()
                    || self.is_fieldset(node.node_id)
                    || children.any(|child| {
                        !self.is_placed(child)
                            && self.reads_outer_height_impl(child, memo.as_deref_mut())
                    })
            }
            BoxKind::Flex => {
                let is_column = matches!(
                    style.flex_direction(),
                    FlexDirection::Column | FlexDirection::ColumnReverse
                );
                style.flex_wrap() != FlexWrap::NoWrap
                    || !is_fixed(&style.row_gap())
                    || children.any(|child| {
                        self.reads_height_as_item(child, is_column, memo.as_deref_mut())
                    })
            }
            BoxKind::Grid => {
                !has_plain_rows(style)
                    || children.any(|child| {
                        !self.is_placed(child)
                            && self.reads_outer_height_impl(child, memo.as_deref_mut())
                    })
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
    fn reads_height_as_item(
        &self,
        id: BoxId,
        is_column: bool,
        mut memo: Option<&mut Vec<u8>>,
    ) -> bool {
        let Some(node) = self.boxes.get(id) else {
            return true;
        };
        let basis = self.boxes.style_by_id(node.style_id).flex_basis();
        let reads_own = match node.kind {
            BoxKind::Block | BoxKind::AnonymousBlock | BoxKind::Flex => {
                self.reads_own_height_impl(id, memo.as_deref_mut())
            }
            _ => is_column,
        };
        reads_own || (is_column && basis.has_percentage()) || self.reads_outer_height_impl(id, memo)
    }

    /// Whether the height that percentages in the box count from can change its layout. All boxes
    /// but blocks and the like hand it on to what is in them.
    pub(crate) fn reads_outer_height(&self, id: BoxId) -> bool {
        self.reads_outer_height_impl(id, None)
    }

    /// `reads_outer_height`, kept per box in `memo`.
    pub(crate) fn reads_outer_height_memo(&self, id: BoxId, memo: &mut Vec<u8>) -> bool {
        self.reads_outer_height_impl(id, Some(memo))
    }

    fn reads_outer_height_impl(&self, id: BoxId, mut memo: Option<&mut Vec<u8>>) -> bool {
        if let Some(answer) = memo_get(&memo, id, KNOWN_OUTER) {
            return answer;
        }
        let answer = self.reads_outer_height_box(id, &mut memo);
        memo_put(&mut memo, id, KNOWN_OUTER, answer);
        answer
    }

    fn reads_outer_height_box(&self, id: BoxId, memo: &mut Option<&mut Vec<u8>>) -> bool {
        let Some(node) = self.boxes.get(id) else {
            return true;
        };
        let style = self.boxes.style_by_id(node.style_id);
        let is_offset = style.position == PositionKind::Relative
            && (style.inset()[0].has_percentage() || style.inset()[2].has_percentage());
        match node.kind {
            BoxKind::Text => false,
            _ if follows_container(style) || is_offset => true,
            BoxKind::Block | BoxKind::InlineBlock | BoxKind::Replaced => false,
            BoxKind::Ruby => true,
            BoxKind::Grid if !has_plain_rows(style) => true,
            _ => self
                .boxes
                .children(id)
                .any(|child| self.reads_outer_height_impl(child, memo.as_deref_mut())),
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
