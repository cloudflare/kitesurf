//! Pass marks and rollback of layouts that a caller takes back.

use super::LayoutCtx;
use crate::fragment::FragmentMark;

/// How far a pass had got before a layout that its caller may have to take back, because the box
/// turns out to need other constraints.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LayoutMark {
    fragments: FragmentMark,
    copied: usize,
    cached: usize,
    pub(super) waiting: usize,
}

impl<'a> LayoutCtx<'a> {
    pub(crate) fn mark(&mut self) -> LayoutMark {
        LayoutMark {
            fragments: self.fragments.mark(),
            copied: self.copied.len(),
            cached: self.cache.mark(),
            waiting: self.oof_candidates.len(),
        }
    }

    /// Free the fragments of all layouts since `mark`, and forget everything that names one. Other
    /// boxes get their ids next.
    pub(crate) fn take_back(&mut self, mark: LayoutMark) {
        for (from, _) in &self.copied[mark.copied..] {
            if let Some(copied) = self.prev_fragments.and_then(|prev| prev.get(*from)) {
                self.cache.measures.lose_requests(copied.box_id);
            }
        }
        self.free_since(mark);
    }

    pub(super) fn has_sticky_since(&self, mark: LayoutMark) -> bool {
        self.fragments.has_sticky_since(mark.fragments)
    }

    pub(super) fn free_since(&mut self, mark: LayoutMark) {
        for fragment in self.cache.fragments_since(mark.cached) {
            self.note_layout(fragment);
        }
        self.cache.take_back(mark.cached);
        self.copied.truncate(mark.copied);
        self.oof_candidates.truncate(mark.waiting);
        self.fragments.rollback(mark.fragments);
    }
}
