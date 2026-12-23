// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Coarse incremental marking for due full collections on large heaps, with eager sweeping.
//! Written objects are absorbed on every step, and marking finishes at once once work drains.

use super::mark::{Begin, Work, add_step_roots, hold_shared};
use super::{GcStats, sweep, weak};
use crate::heap::Heap;
use crate::host::HostHooks;
use crate::value::Value;

// References followed per step (~2-2.5 ms) and minimum heap size before stepping activates.
// Smaller heaps stay synchronous so bursty workloads do not accumulate floating garbage.
pub(crate) const MARK_STEP: usize = 75_000;
pub(crate) const MIN_OBJECTS: usize = 100_000;
pub(crate) const MIN_LIVE_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MIN_ROOM: usize = 2 * 1024 * 1024;
const MIN_INTERVAL: usize = 64 * 1024;
const MAX_STEP_MULT: usize = 4;
const FINISH_QUEUED: usize = 256;

// State of an in-progress incremental full collection owned by `Heap::marking`.
// Paces steps toward `pace_goal` and forces `finish()` at `limit` so writes cannot loop forever.
#[derive(Clone)]
pub(crate) struct Marking {
    work: Work,
    limit: usize,
    pace_goal: usize,
    nodes_at_start: usize,
    expected: usize,
    live_bytes: usize,
    interval: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Progress {
    More,
    CanFinish,
}

impl Marking {
    fn new(heap: &Heap, limit: usize) -> Self {
        let live_bytes = heap.live_bytes();
        let room = limit.saturating_sub(live_bytes);
        let nodes = heap.object_count() + heap.strings.dynamic.live_len();
        let expected = if heap.last_marked_nodes > 0 && heap.last_followed > 0 {
            (nodes as u64 * heap.last_followed as u64 / heap.last_marked_nodes as u64) as usize
        } else {
            nodes.saturating_mul(3) / 2
        };
        Self {
            work: Work::new(true),
            limit,
            pace_goal: limit.saturating_sub(room / 4),
            nodes_at_start: nodes.max(1),
            expected: expected.max(MARK_STEP),
            live_bytes,
            interval: MIN_INTERVAL,
        }
    }

    fn plan(&mut self, live_bytes: usize) {
        let done = self.work.followed;
        let left = self.expected.saturating_sub(done);
        let queued = self.work.remaining();
        let overdue = done / 8;
        let left = left.max(queued).max(overdue).max(MARK_STEP);
        let room = self.pace_goal.saturating_sub(live_bytes);
        let interval = (room as u64 * MARK_STEP as u64 / left as u64) as usize;
        self.interval = interval.max(MIN_INTERVAL);
        self.live_bytes = live_bytes;
    }

    fn budget(&self, live_bytes: usize) -> usize {
        if live_bytes >= self.limit {
            return usize::MAX;
        }
        let grown = live_bytes.saturating_sub(self.live_bytes);
        let mult = (grown / self.interval).clamp(1, MAX_STEP_MULT);
        mult.saturating_mul(MARK_STEP)
    }
}

impl Heap {
    // Starts incremental marking at half of the 3/7 headroom once the heap is large enough.
    // Starting later keeps floating garbage small so peak memory stays within existing slab steps.
    pub(crate) fn first_step_at(&self, due: usize, live: usize) -> usize {
        if cfg!(feature = "gc_zeal")
            || !self.wants_full_collection()
            || self.object_count() < MIN_OBJECTS
            || live < MIN_LIVE_BYTES
        {
            return due;
        }
        let room = due.saturating_sub(live);
        if room >= 2 * MIN_ROOM {
            return live + room / 2;
        }
        due
    }

    // Returns `full_at` (`pace.next_at()`) as the hard fixed point for incremental marking.
    // Never allocates extra room past `full_at`, keeping peak memory bounded by the pace budget.
    pub(crate) fn limit_of_steps(&self) -> Option<usize> {
        let live = self.live_bytes();
        if cfg!(feature = "gc_zeal") || self.object_count() < MIN_OBJECTS || live < MIN_LIVE_BYTES {
            return None;
        }
        let limit = self.next_collection_at();
        (limit.saturating_sub(live) >= MIN_ROOM).then_some(limit)
    }

    pub(crate) fn is_marking(&self) -> bool {
        self.marking.is_some()
    }

    pub(crate) fn cancel_marking(&mut self) {
        self.marking = None;
    }

    pub(crate) fn next_step(&self) -> Option<usize> {
        let marking = self.marking.as_ref()?;
        Some(marking.budget(self.live_bytes()))
    }
}

pub(crate) fn start(heap: &mut Heap, roots: &[Value], limit: usize) {
    let mut marking = Marking::new(heap, limit);
    add_step_roots(heap, &mut marking.work, Begin::Afresh, roots);
    put_back(heap, Box::new(marking));
}

// Absorbs all written objects on every step so mutating structures like splay trees cannot hide
// unmarked subtrees; finishes at once when work is nearly empty or `live_bytes` reaches `limit`.
pub(crate) fn advance(heap: &mut Heap, count: usize) -> Progress {
    let Some(mut marking) = heap.marking.take() else {
        return Progress::CanFinish;
    };
    if count == usize::MAX || heap.live_bytes() >= marking.limit {
        heap.marking = Some(marking);
        return Progress::CanFinish;
    }
    let written = heap.begin_step_collection(&mut marking.work, Begin::WithWritten);
    marking.work.again.extend(written);
    let is_done = weak::mark_some(heap, &mut marking.work, count);
    let nearly_empty = is_done
        || (marking.work.remaining() <= FINISH_QUEUED && heap.written.len() <= FINISH_QUEUED);
    put_back(heap, marking);
    if nearly_empty {
        Progress::CanFinish
    } else {
        Progress::More
    }
}

fn put_back(heap: &mut Heap, mut marking: Box<Marking>) {
    let live_bytes = heap.live_bytes();
    marking.plan(live_bytes);
    heap.collect_again_at(live_bytes.saturating_add(marking.interval));
    heap.marking = Some(marking);
}

pub(crate) fn finish<V>(heap: &mut Heap, roots: &[Value], host: &mut dyn HostHooks<V>) -> GcStats {
    let Some(mut marking) = heap.marking.take() else {
        return GcStats::default();
    };
    let bytes_before = heap.live_bytes();
    let work = &mut marking.work;
    add_step_roots(heap, work, Begin::WithWritten, roots);
    hold_shared(heap, work);
    weak::mark_some(heap, work, usize::MAX);
    weak::forget_dead(heap, work);
    let young_died = heap.enough_young_died();
    let stats = sweep::sweep(heap, work, host);
    heap.trim(false);
    heap.last_marked_nodes = marking.nodes_at_start;
    heap.last_followed = work.followed;
    heap.finish_collection(true, bytes_before, young_died);
    stats
}
