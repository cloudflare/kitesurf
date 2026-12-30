//! Out-of-flow candidate resolution for containing blocks.

use super::{replaced_oof, LayoutCtx};
use crate::box_tree::{BoxKind, StyleId};
use crate::context::{ConstraintSpace, OofCandidate};
use crate::geometry::{PhysicalRect, PhysicalSize};
use crate::{BoxId, FragmentId};

impl<'a> LayoutCtx<'a> {
    /// Place the out-of-flow boxes that this layout started, once its fragment is known.
    #[cold]
    #[inline(never)]
    pub(super) fn finish_oof(
        &mut self,
        box_id: BoxId,
        kind: BoxKind,
        style_id: StyleId,
        parent: Option<BoxId>,
        frag_id: FragmentId,
        mark: usize,
        space: &ConstraintSpace,
    ) {
        for candidate in &mut self.oof_candidates[mark..] {
            candidate.origin.get_or_insert(frag_id);
        }
        if self.boxes.has_split_inlines() && self.oof_candidates.len() > mark {
            self.resolve_split_inline_oofs(box_id, frag_id, mark, space);
        }
        let is_cb = {
            let style = self.boxes.style_by_id(style_id);
            let is_split_block = self.boxes.split_block_node(box_id).is_some();
            (style.is_abs_cb() && !is_split_block) || parent.is_none()
        };
        // A positioned cell places its out-of-flow boxes once the row has given it its size.
        if is_cb && kind != BoxKind::TableCell && self.oof_candidates.len() > mark {
            self.resolve_oof_for_cb(box_id, frag_id, mark, space);
        }
    }

    /// Take the candidates past `mark` that a containing block resolves, in one pass because a
    /// removal per box would shift the rest of the queue each time.
    pub(crate) fn take_oof_candidates(
        &mut self,
        mark: usize,
        is_fixed_cb: bool,
    ) -> Vec<OofCandidate> {
        let (owned, kept): (Vec<_>, Vec<_>) = self
            .oof_candidates
            .drain(mark..)
            .partition(|candidate| is_fixed_cb || !candidate.is_fixed);
        self.oof_candidates.extend(kept);
        owned
    }

    #[cold]
    #[inline(never)]
    fn resolve_oof_for_cb(
        &mut self,
        box_id: BoxId,
        cb_frag: FragmentId,
        oof_mark: usize,
        space: &ConstraintSpace,
    ) {
        let is_root = self.boxes.get(box_id).is_some_and(|b| b.parent.is_none());
        let is_fixed_cb = is_root || self.boxes.style(box_id).is_some_and(|s| s.is_fixed_cb());
        let owned = self.take_oof_candidates(oof_mark, is_fixed_cb);
        if owned.is_empty() {
            return;
        }
        let Some(fragment) = self.fragments.get(cb_frag) else {
            return;
        };
        let border = fragment.border(self.fragments);
        let padding = fragment.padding_rect(self.fragments);
        let cb_padding_rect = PhysicalRect {
            x: border.left,
            y: border.top,
            width: padding.width,
            height: padding.height,
        };
        let viewport = match self.doc {
            Some(doc) => PhysicalSize {
                width: doc.viewport().width,
                height: doc.viewport().height,
            },
            None => PhysicalSize {
                width: space.available.inline,
                height: space.available.block,
            },
        };
        replaced_oof::layout_oof_candidates(self, cb_frag, cb_padding_rect, viewport, owned);
    }
}
