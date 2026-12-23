// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Coarse incremental marking for due full collections on large heaps.
//! Written objects are absorbed when the mark stack empties, then Phase 1 sweeps lazily.

use super::mark::{Begin, Work, add_step_roots, hold_shared};
use super::{GcStats, sweep, weak};
use crate::heap::Heap;
use crate::host::HostHooks;
use crate::value::Value;

pub(crate) const MARK_STEP: usize = 75_000;
pub(crate) const MIN_OBJECTS: usize = 100_000;
pub(crate) const MIN_LIVE_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MIN_ROOM: usize = 2 * 1024 * 1024;
const MAX_MARK_WINDOW: usize = 12 * 1024 * 1024;
const MIN_INTERVAL: usize = 64 * 1024;
const MAX_STEP_MULT: usize = 4;
const FINISH_QUEUED: usize = 256;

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
            pace_goal: limit.saturating_sub(room / 8),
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
        (grown / self.interval)
            .clamp(1, MAX_STEP_MULT)
            .saturating_mul(MARK_STEP)
    }
}

impl Heap {
    pub(crate) fn first_step_at(&self, due: usize, live: usize) -> usize {
        if cfg!(feature = "gc_zeal")
            || !self.wants_full_collection()
            || self.object_count() < MIN_OBJECTS
            || live < MIN_LIVE_BYTES
        {
            return due;
        }
        let room = due.saturating_sub(live);
        if room >= 3 * MIN_ROOM {
            let window = (room * 3 / 8).min(MAX_MARK_WINDOW);
            return due.saturating_sub(window);
        }
        due
    }

    pub(crate) fn limit_of_steps(&self) -> Option<usize> {
        let live = self.live_bytes();
        if cfg!(feature = "gc_zeal")
            || self.is_sweeping()
            || self.object_count() < MIN_OBJECTS
            || live < MIN_LIVE_BYTES
        {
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

pub(crate) fn advance(heap: &mut Heap, count: usize) -> Progress {
    let Some(mut marking) = heap.marking.take() else {
        return Progress::CanFinish;
    };
    if count == usize::MAX || heap.live_bytes() >= marking.limit {
        heap.marking = Some(marking);
        return Progress::CanFinish;
    }
    heap.cover_new_slots_for_marking();
    let end = marking.work.followed.saturating_add(count);
    let mut is_done = weak::mark_some_to(heap, &mut marking.work, end);
    if is_done && marking.work.followed < end {
        while is_done && marking.work.followed < end && heap.has_written_for_marking() {
            let written = heap.begin_step_collection(&mut marking.work, Begin::WithWritten);
            marking.work.again.extend(written);
            is_done = weak::mark_some_to(heap, &mut marking.work, end);
        }
    }
    let nearly_empty =
        is_done && marking.work.remaining() <= FINISH_QUEUED && !heap.has_written_for_marking();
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
    let nodes_at_start = marking.nodes_at_start;
    let work = &mut marking.work;
    add_step_roots(heap, work, Begin::WithWritten, roots);
    hold_shared(heap, work);
    weak::mark_some_to(heap, work, usize::MAX);
    weak::forget_dead(heap, work);
    let young_died = heap.enough_young_died();
    heap.last_marked_nodes = nodes_at_start;
    heap.last_followed = work.followed;
    if heap.wants_lazy_sweep(bytes_before)
        && let Some(stats) = sweep::begin_lazy_sweep(heap, work, host, bytes_before, young_died, 0)
    {
        return stats;
    }
    let stats = sweep::sweep(heap, work, host);
    if !heap.watched.is_empty() {
        heap.prune_watched(true);
    }
    heap.trim(false);
    heap.finish_collection(true, bytes_before, young_died);
    stats
}
