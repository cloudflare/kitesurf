//! Formatting context dispatch from a box kind.

use super::{block, fieldset, flex, grid, inline, replaced_oof, ruby, table, LayoutCtx};
use crate::box_tree::BoxKind;
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::style_extract::BoxStyle;
use crate::{BoxId, FragmentId};

impl<'a> LayoutCtx<'a> {
    /// Lay out a block-like box, through inline layout when its children are all inline.
    pub(super) fn layout_block_like(
        &mut self,
        box_id: BoxId,
        kind: BoxKind,
        space: &ConstraintSpace,
        exclusions: &mut ExclusionSpace,
    ) -> FragmentId {
        if self.has_only_inline_children(box_id) {
            self.layout_inline_dispatch(box_id, kind, space, exclusions)
        } else {
            block::layout_block(self, box_id, space, exclusions)
        }
    }

    /// Rare formatting contexts and table parts, kept out of the hot dispatch.
    #[cold]
    #[inline(never)]
    pub(super) fn layout_cold_fc(
        &mut self,
        box_id: BoxId,
        kind: BoxKind,
        space: &ConstraintSpace,
        exclusions: &mut ExclusionSpace,
    ) -> FragmentId {
        match kind {
            BoxKind::Ruby => ruby::layout_ruby(self, box_id, space),
            BoxKind::Grid => grid::layout_grid(self, box_id, space),
            BoxKind::Table | BoxKind::AnonymousTableWrapper => {
                table::layout_table(self, box_id, space)
            }
            BoxKind::TableColumn | BoxKind::TableColumnGroup => self.alloc_empty_fragment(box_id),
            BoxKind::Replaced => replaced_oof::layout_replaced(self, box_id, space),
            BoxKind::TableRowGroup
            | BoxKind::TableHeaderGroup
            | BoxKind::TableFooterGroup
            | BoxKind::TableRow
            | BoxKind::TableCell
            | BoxKind::TableCaption
            | BoxKind::Block
            | BoxKind::AnonymousBlock
            | BoxKind::InlineBlock => self.layout_block_like(box_id, kind, space, exclusions),
            BoxKind::Inline | BoxKind::Text => {
                self.layout_inline_dispatch(box_id, kind, space, exclusions)
            }
            BoxKind::Flex => flex::layout_flex(self, box_id, space),
        }
    }

    pub(super) fn layout_inline_dispatch(
        &mut self,
        box_id: BoxId,
        kind: BoxKind,
        space: &ConstraintSpace,
        exclusions: &mut ExclusionSpace,
    ) -> FragmentId {
        let establishes = self
            .boxes
            .get(box_id)
            .is_some_and(|node| inline_establishes_bfc(self.boxes.style_by_id(node.style_id)))
            || (!matches!(kind, BoxKind::Inline | BoxKind::Text)
                && fieldset::is_fieldset(self, box_id));
        if !establishes {
            return inline::layout_inline(self, box_id, space, exclusions);
        }
        self.layout_inline_bfc(box_id, space)
    }

    /// Lay out an inline container that establishes its own formatting context.
    #[cold]
    #[inline(never)]
    fn layout_inline_bfc(&mut self, box_id: BoxId, space: &ConstraintSpace) -> FragmentId {
        let mut local_exclusions = ExclusionSpace::new();
        let mut local_space = space.clone();
        local_space.bfc_inline_offset = 0.0;
        local_space.set_fragmentainer_offset(0.0);
        local_space.is_new_bfc = true;
        inline::layout_inline(self, box_id, &local_space, &mut local_exclusions)
    }
}

fn inline_establishes_bfc(style: &BoxStyle) -> bool {
    block::establishes_bfc(style, style.is_multicol())
}
