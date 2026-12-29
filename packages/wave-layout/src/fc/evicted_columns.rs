//! Keep the space of columns whose text was evicted.

use super::LayoutCtx;
use crate::context::ConstraintSpace;
use crate::fragment::{Fragment, FragmentPayload};
use crate::FragmentId;

impl<'a> LayoutCtx<'a> {
    /// Keep the space of columns whose text was evicted.
    #[cold]
    #[inline(never)]
    pub(super) fn keep_evicted_columns(&mut self, frag_id: FragmentId, space: &ConstraintSpace) {
        let payload = self.fragments.get(frag_id).map(Fragment::payload);
        if matches!(payload, Some(FragmentPayload::Columns(_))) {
            self.fragments.keep_evicted_layout(frag_id, space, 0.0);
        }
    }
}
