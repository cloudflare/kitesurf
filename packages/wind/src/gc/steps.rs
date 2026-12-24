// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::mark::{Begin, Work, hold_shared, step_roots};
use super::{GcStats, sweep, weak};
use crate::heap::Heap;
use crate::host::HostHooks;
use crate::value::Value;

pub(crate) const MARK_STEP: usize = 150_000;
pub(crate) const MIN_OBJECTS: usize = 100_000;
pub(crate) const MIN_LIVE_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MIN_ROOM: usize = 2 * 1024 * 1024;
const MAX_MARK_WINDOW: usize = 3 * 1024 * 1024;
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

impl Marking {
    fn new(heap: &Heap, limit: usize) -> Self {
        let live_bytes = heap.live_bytes();
        let room = limit.saturating_sub(live_bytes);
        let nodes = heap.object_count() + heap.strings.dynamic.live_len();
        let last = heap.phases.last_marked_nodes;
        let followed = heap.phases.last_followed;
        let expected = if last > 0 && followed > 0 {
            (nodes as u64 * followed as u64 / last as u64) as usize
        } else {
            nodes.saturating_mul(3) / 2
        };
        let mut work = Work::default();
        work.full = true;
        Self {
            work,
            limit,
            pace_goal: limit.saturating_sub(room / 16),
            nodes_at_start: nodes.max(1),
            expected: expected.max(MARK_STEP),
            live_bytes,
            interval: MIN_INTERVAL,
        }
    }

    fn plan(&mut self, live_bytes: usize) {
        let done = self.work.followed;
        let queued = self.work.values.len() + self.work.upvalues.len() + self.work.again.len();
        let left = self
            .expected
            .saturating_sub(done)
            .max(queued)
            .max(done / 8)
            .max(MARK_STEP);
        let room = self.pace_goal.saturating_sub(live_bytes);
        self.interval = ((room as u64 * MARK_STEP as u64 / left as u64) as usize).max(MIN_INTERVAL);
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
    fn steps_eligible(&self, live: usize) -> bool {
        !cfg!(feature = "gc_zeal") && self.object_count() >= MIN_OBJECTS && live >= MIN_LIVE_BYTES
    }

    pub(crate) fn first_step_at(&self, due: usize, live: usize) -> usize {
        let room = due.saturating_sub(live);
        let active = self.steps_eligible(live) && self.wants_full_collection();
        if !active || room < 3 * MIN_ROOM {
            return due;
        }
        due.saturating_sub((room * 3 / 8).min(MAX_MARK_WINDOW))
    }

    pub(crate) fn limit_of_steps(&self) -> Option<usize> {
        let live = self.live_bytes();
        if !self.steps_eligible(live) || self.phases.unswept.is_some() {
            return None;
        }
        let limit = self.pace.next_at();
        (limit.saturating_sub(live) >= MIN_ROOM).then_some(limit)
    }

    pub(crate) fn next_step(&self) -> Option<usize> {
        self.phases
            .marking
            .as_ref()
            .map(|marking| marking.budget(self.live_bytes()))
    }
}

pub(crate) fn start(heap: &mut Heap, roots: &[Value], limit: usize) {
    heap.ensure_arena_room();
    let mut marking = Marking::new(heap, limit);
    step_roots(heap, &mut marking.work, Begin::Afresh, roots);
    put_back(heap, Box::new(marking));
}

pub(crate) fn advance(heap: &mut Heap, count: usize) -> bool {
    let Some(mut marking) = heap.phases.marking.take() else {
        return true;
    };
    if count == usize::MAX || heap.live_bytes() >= marking.limit {
        heap.phases.marking = Some(marking);
        return true;
    }
    heap.cover_new_slots_for_marking();
    let end = marking.work.followed.saturating_add(count);
    let mut is_done = weak::mark_some_to(heap, &mut marking.work, end);
    while is_done && marking.work.followed < end && heap.has_written_for_marking() {
        let written = heap.begin_step_collection(&mut marking.work, Begin::WithWritten);
        marking.work.again.extend(written);
        is_done = weak::mark_some_to(heap, &mut marking.work, end);
    }
    let work = &marking.work;
    let remaining = work.values.len() + work.upvalues.len() + work.again.len();
    let done = is_done && remaining <= FINISH_QUEUED && !heap.has_written_for_marking();
    put_back(heap, marking);
    done
}

fn put_back(heap: &mut Heap, mut marking: Box<Marking>) {
    let live_bytes = heap.live_bytes();
    marking.plan(live_bytes);
    heap.collect_again_at(live_bytes.saturating_add(marking.interval));
    heap.phases.marking = Some(marking);
}

pub(crate) fn finish<V>(heap: &mut Heap, roots: &[Value], host: &mut dyn HostHooks<V>) -> GcStats {
    let Some(mut marking) = heap.phases.marking.take() else {
        return GcStats::default();
    };
    let bytes_before = heap.live_bytes();
    heap.phases.last_marked_nodes = marking.nodes_at_start;
    let work = &mut marking.work;
    step_roots(heap, work, Begin::WithWritten, roots);
    hold_shared(heap, work);
    weak::mark_some_to(heap, work, usize::MAX);
    weak::forget_dead(heap, work);
    let young_died = heap.enough_young_died();
    heap.phases.last_followed = work.followed;
    if let Some(stats) = sweep::begin_lazy_sweep(heap, work, host, bytes_before, young_died, 0) {
        return stats;
    }
    let stats = sweep::sweep(heap, work, host);
    if !heap.phases.watched.ids.is_empty() {
        heap.prune_watched(true);
    }
    heap.trim(false);
    heap.finish_collection(true, bytes_before, young_died);
    stats
}
