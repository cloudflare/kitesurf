// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Thread-local scratch tables and their retention limits for the stacking walk.
use std::cell::RefCell;

use rustc_hash::FxHashMap;
use wave_dom::NodeId;

use super::builder::{DomScope, PendingFragment};
use super::buckets::{ContextBuckets, ContextItem};
use super::fragments::{FragmentState, FrameSpec};
use super::plan::PaintEntry;

pub(super) const NO_PSEUDO_GROUP: u32 = u32::MAX;
pub(super) const MAX_STACKING_SCRATCH_DEPTH: usize = 16;
/// Retained scratch bytes above which a plan buffer is released after a frame.
pub(super) const PLAN_SCRATCH_KEEP_BYTES: usize = 512 * 1024;
/// Retained fragment page bytes kept across frames.
pub(super) const PLAN_SCRATCH_PAGE_BYTES: usize = 1024 * 1024;
/// Style fact cache entries kept for one plan.
pub(super) const PLAN_SCRATCH_CACHE_ENTRIES: usize = 1024;
/// Style facts one print cache keeps, so sparse fragment ids cannot grow it without bound.
pub(super) const PLAN_STYLE_CACHE_ENTRIES: usize = 16_384;
pub(super) const CORNER_EPSILON: f32 = 1e-4;
/// Far enough past any viewport that an unclipped axis never clips.
pub(super) const UNCLIPPED_REACH: f32 = 1.0e6;
/// Painting snaps origins and clip edges to pixels, and sums them in another order.
pub(super) const CHILD_BAND_SLACK: f32 = 2.0;

pub(super) fn trim_vec<T>(vec: &mut Vec<T>) {
    let bytes = vec.capacity().saturating_mul(std::mem::size_of::<T>());
    if bytes > PLAN_SCRATCH_KEEP_BYTES {
        *vec = Vec::new();
    }
}

pub(super) fn trim_map<K, V>(map: &mut FxHashMap<K, V>) {
    let bytes = map.capacity().saturating_mul(std::mem::size_of::<(K, V)>());
    if bytes > PLAN_SCRATCH_KEEP_BYTES {
        *map = FxHashMap::default();
    }
}

#[derive(Default)]
pub(super) struct PlanScratch {
    pub(super) pending: Vec<PendingFragment>,
    pub(super) bucket_pool: Vec<ContextBuckets>,
    pub(super) groups: Vec<ContextBuckets>,
    pub(super) free_groups: Vec<usize>,
    pub(super) state: FragmentState,
    pub(super) frames_scratch: Vec<FrameSpec>,
    pub(super) outline_entries: Vec<ScheduledOutline>,
    pub(super) z_sort: Vec<ContextItem>,
    pub(super) dom_scope_cache: FxHashMap<NodeId, Option<DomScope>>,
    pub(super) dom_own_cache: FxHashMap<NodeId, Option<DomScope>>,
    pub(super) dom_path_scratch: Vec<NodeId>,
    pub(super) dom_chain_scratch: Vec<DomScope>,
}

#[derive(Clone, Copy)]
pub(super) struct ScheduledOutline {
    pub(super) entry: PaintEntry,
    pub(super) base_head: Option<u32>,
}

impl PlanScratch {
    /// Start a frame: tables are epoch-stamped, so only the small frame lists are reset.
    pub(super) fn begin(&mut self) {
        self.pending.clear();
        self.frames_scratch.clear();
        self.outline_entries.clear();
        self.z_sort.clear();
        for buckets in &mut self.groups {
            buckets.clear();
        }
        self.free_groups.clear();
        self.free_groups.extend(0..self.groups.len());
        for buckets in &mut self.bucket_pool {
            buckets.clear();
        }
        self.dom_scope_cache.clear();
        self.dom_own_cache.clear();
        self.dom_path_scratch.clear();
        self.dom_chain_scratch.clear();
        self.state.begin();
    }

    pub(super) fn take_buckets(&mut self) -> ContextBuckets {
        let mut buckets = self.bucket_pool.pop().unwrap_or_default();
        buckets.clear();
        buckets
    }

    pub(super) fn return_buckets(&mut self, mut buckets: ContextBuckets) {
        if self.bucket_pool.len() < MAX_STACKING_SCRATCH_DEPTH {
            buckets.clear();
            self.bucket_pool.push(buckets);
        }
    }

    pub(super) fn alloc_group(&mut self) -> usize {
        if let Some(index) = self.free_groups.pop() {
            if let Some(group) = self.groups.get_mut(index) {
                group.clear();
            }
            return index;
        }
        let index = self.groups.len();
        self.groups.push(ContextBuckets::default());
        index
    }

    pub(super) fn take_group(&mut self, index: usize) -> ContextBuckets {
        self.groups
            .get_mut(index)
            .map(std::mem::take)
            .unwrap_or_default()
    }

    pub(super) fn return_group(&mut self, index: usize, mut buckets: ContextBuckets) {
        buckets.clear();
        let Some(group) = self.groups.get_mut(index) else {
            return;
        };
        *group = buckets;
        self.free_groups.push(index);
    }

    /// A group's buckets, or the context's own buckets when the group is gone.
    pub(super) fn group_bucket<'m>(
        &'m mut self,
        group: Option<usize>,
        main: &'m mut ContextBuckets,
    ) -> &'m mut ContextBuckets {
        match group {
            Some(index) => self.groups.get_mut(index).unwrap_or(main),
            None => main,
        }
    }

    /// Drop large retained buffers so one huge page does not pin memory for the thread.
    fn trim(&mut self) {
        trim_vec(&mut self.pending);
        trim_vec(&mut self.frames_scratch);
        trim_vec(&mut self.outline_entries);
        trim_vec(&mut self.z_sort);
        trim_vec(&mut self.free_groups);
        for buckets in &mut self.groups {
            buckets.trim();
        }
        trim_vec(&mut self.groups);
        for buckets in &mut self.bucket_pool {
            buckets.trim();
        }
        trim_vec(&mut self.bucket_pool);
        trim_vec(&mut self.dom_path_scratch);
        trim_vec(&mut self.dom_chain_scratch);
        trim_map(&mut self.dom_scope_cache);
        trim_map(&mut self.dom_own_cache);
        self.state.trim();
    }
}

std::thread_local! {
    /// One frame's plan scratch, kept so the dense tables are not allocated and cleared again.
    pub(super) static PLAN_SCRATCH: RefCell<PlanScratch> = RefCell::new(PlanScratch::default());
}

/// Trims the thread's plan scratch on scope exit, including early returns and panics.
pub(super) struct ScratchTrim<'a>(pub(super) &'a RefCell<PlanScratch>);

impl Drop for ScratchTrim<'_> {
    fn drop(&mut self) {
        if let Ok(mut scratch) = self.0.try_borrow_mut() {
            scratch.trim();
        }
    }
}
