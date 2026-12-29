//! Intrinsic size measurement of boxes and table cells.

use super::{block, flex, grid, inline, replaced_oof, ruby, table, LayoutCtx};
use crate::box_tree::BoxKind;
use crate::context::ConstraintSpace;
use crate::geometry::IntrinsicSizes;
use crate::BoxId;

impl<'a> LayoutCtx<'a> {
    /// Intrinsic sizes that resolve the preferred inline size `value` of the box itself. A
    /// `calc-size()` needs them without its own effect. Out of line to keep recursive frames small.
    #[inline(never)]
    pub(crate) fn measure_for_width(
        &mut self,
        box_id: BoxId,
        space: &ConstraintSpace,
        value: crate::style_extract::LengthPctAuto,
    ) -> IntrinsicSizes {
        if !matches!(value, crate::style_extract::LengthPctAuto::CalcSize { .. }) {
            return self.measure_intrinsic(box_id, space);
        }
        let mut space = space.clone();
        space.ignore_preferred_inline = true;
        self.measure_intrinsic(box_id, &space)
    }

    /// Compute intrinsic min/max-content inline sizes for `box_id`.
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub fn measure_intrinsic(&mut self, box_id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
        let Some(node) = self.boxes.get(box_id) else {
            return IntrinsicSizes::default();
        };
        if matches!(node.kind, BoxKind::Text | BoxKind::Replaced) {
            return self.measure_intrinsic_uncached(box_id, space);
        }
        self.measure_cached(box_id, space, false, Self::measure_intrinsic_limited)
    }

    /// Measure the content of a table cell. Every layout of the table does that again, but an edit
    /// in the cell compares its new content with what the last one found.
    pub(crate) fn measure_cell(&mut self, id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
        self.measure_cached(id, space, true, table::measure_cell_content)
    }

    fn measure_intrinsic_limited(&mut self, id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
        let sizes = self.measure_intrinsic_uncached(id, space);
        self.limit_sizes(id, space, sizes)
    }

    /// Measure `box_id` without consulting the cross-pass measurement cache.
    #[inline(never)]
    fn measure_intrinsic_uncached(
        &mut self,
        box_id: BoxId,
        space: &ConstraintSpace,
    ) -> IntrinsicSizes {
        let Some(node) = self.boxes.get(box_id) else {
            return IntrinsicSizes::default();
        };
        let kind = node.kind;
        self.reads_room |= matches!(
            kind,
            BoxKind::Ruby
                | BoxKind::Flex
                | BoxKind::Grid
                | BoxKind::Table
                | BoxKind::AnonymousTableWrapper
                | BoxKind::Replaced
        );
        match kind {
            BoxKind::Block
            | BoxKind::AnonymousBlock
            | BoxKind::InlineBlock
            | BoxKind::TableCell
            | BoxKind::TableCaption
            | BoxKind::TableRow
            | BoxKind::TableRowGroup
            | BoxKind::TableHeaderGroup
            | BoxKind::TableFooterGroup => {
                if self.has_only_inline_children(box_id) {
                    inline::measure_inline(self, box_id, space)
                } else {
                    block::measure_block(self, box_id, space)
                }
            }
            BoxKind::Inline | BoxKind::Text => inline::measure_inline(self, box_id, space),
            BoxKind::Ruby => ruby::measure_ruby(self, box_id, space),
            BoxKind::Flex => flex::measure_flex(self, box_id, space),
            BoxKind::Grid => grid::measure_grid(self, box_id, space),
            BoxKind::Table | BoxKind::AnonymousTableWrapper => {
                table::measure_table(self, box_id, space)
            }
            BoxKind::TableColumn | BoxKind::TableColumnGroup => IntrinsicSizes::default(),
            BoxKind::Replaced => replaced_oof::measure_replaced(self, box_id, space),
        }
    }
}
