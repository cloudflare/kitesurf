// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A full collection whose marking stops again and again to let the program run. An object that is
//! written to after it was read is reported in the same way as an old one, and then read again.

use super::mark::{Begin, Work, add_roots, hold_shared};
use super::sweep::{self, Sweep};
use super::{GcStats, weak};
use crate::heap::{ENTRIES_PER_PART, Heap};
use crate::host::HostHooks;
use crate::value::Value;

/// How many references one step follows, which should take about 1 ms. Shorter steps would cost
/// more in total, because each of them drives the program out of the caches of the processor.
pub(crate) const MARK_STEP: usize = 40_000;
/// With fewer objects than this, marking all of them does not take longer than a step. Most
/// objects have two or three references.
const MIN_OBJECTS: usize = MARK_STEP / 2;

/// The part of the heap that the program may allocate while marking is under way. Marking begins
/// earlier by as much, so the heap does not become larger than with a collection in one go.
const HEADROOM: usize = 8;
/// The part that it may allocate when the heap is full already. This is the only case in which the
/// heap grows beyond what it was allowed before.
const EXTRA_ROOM: usize = 16;
/// No heap gets that extra room beyond this. A Worker has 128 MiB for everything, and there is
/// more in it than objects.
const MAX_EXTRA_BYTES: usize = 80 * 1024 * 1024;
/// Allocation is only looked at every few rounds of a loop, so smaller distances between two steps
/// would not come true. A larger step makes up for it.
pub(crate) const MIN_INTERVAL: usize = 8 * 1024;

/// A full collection that has begun. Everything it knows about single objects is in the marks and
/// in the flags that writes test anyway.
#[derive(Clone)]
pub(crate) struct Marking {
    pub(super) work: Work,
    /// Size of the heap at which marking has to end at once, however much is left.
    limit: usize,
    /// Size at which it should have read everything once. The rest is for the rounds after that.
    goal: usize,
    /// About how many references there are to follow.
    /// Dead objects are counted too, which makes up for those that are followed twice.
    expected: usize,
    live_bytes: usize,
    interval: usize,
    /// Length of the round before, and where this one began. The first round reads everything, and
    /// each other one what was written during the one before it.
    last_round: Option<usize>,
    round_began: usize,
    pub(super) steps: usize,
    longest: usize,
}

/// What a step has found out about the rest of the work.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Progress {
    More,
    /// Nothing is left of what was known. The roots and the written objects have to be read again,
    /// and the caller knows the roots.
    NeedsRoots,
    /// The same, but so little happened in the meantime that it can all be done now.
    CanFinish,
}

impl Marking {
    fn new(heap: &Heap, limit: usize) -> Self {
        let live_bytes = heap.live_bytes();
        let room = limit.saturating_sub(live_bytes);
        Self {
            work: Work::new(true),
            limit,
            goal: limit - room / 4,
            expected: heap.object_count() + heap.strings.dynamic.live_len(),
            live_bytes,
            interval: MIN_INTERVAL,
            last_round: None,
            round_began: 0,
            steps: 0,
            longest: 0,
        }
    }

    /// Spreads what is left over the room that is left. The expectation can be wrong, so a queue
    /// that is still long or a round that turned out longer count as well.
    fn plan(&mut self, live_bytes: usize) {
        let done = self.work.followed;
        let left = self.expected.saturating_sub(done);
        let lists = self.work.rests.len() * ENTRIES_PER_PART;
        let queued = self.work.values.len() + self.work.again.len() + lists;
        let overdue = (done - self.round_began) / 8;
        let left = left.max(queued).max(overdue).max(MARK_STEP);
        let room = self.goal.saturating_sub(live_bytes);
        let interval = room as u64 * MARK_STEP as u64 / left as u64;
        self.interval = (interval as usize).max(MIN_INTERVAL);
        self.live_bytes = live_bytes;
    }

    /// How many references the next step has to follow. A program that has allocated a lot at once
    /// gets a longer step, and none at all when it has reached the limit.
    fn budget(&self, live_bytes: usize) -> usize {
        if live_bytes >= self.limit {
            return usize::MAX;
        }
        let grown = live_bytes.saturating_sub(self.live_bytes);
        (grown / self.interval).max(1).saturating_mul(MARK_STEP)
    }

    /// Whether the end would not be shorter after another round. A program that keeps writing to a
    /// large array makes every round as long as that, and without this marking would never end.
    fn is_last_round(&self) -> bool {
        let length = self.work.followed - self.round_began;
        self.last_round
            .is_some_and(|last| length <= MARK_STEP || length > last / 2)
    }

    fn note_length(&mut self, objects: usize) {
        self.longest = self.longest.max(objects);
        #[cfg(test)]
        crate::counters::raise(crate::counters::Event::LongestMarkStep, objects);
    }

    #[cfg(test)]
    pub(super) fn followed(&self) -> usize {
        self.work.followed
    }
}

impl Heap {
    /// Returns when marking has to begin so that it is done at `due`. A small heap is marked in
    /// one step anyway, so it need not begin early.
    pub(crate) fn first_step_at(&self, due: usize) -> usize {
        match self.object_count() > MIN_OBJECTS {
            true => due - due / HEADROOM,
            false => due,
        }
    }

    /// The size at which marking that begins now has to end, or `None` if there is too little work
    /// or too little room for steps.
    pub(crate) fn limit_of_steps(&self) -> Option<usize> {
        let live = self.live_bytes();
        let extra = (live + live / EXTRA_ROOM).min(MAX_EXTRA_BYTES);
        let limit = self.next_collection_at().max(extra);
        let is_worth_it = self.object_count() > MIN_OBJECTS
            && limit.saturating_sub(live) >= live / (2 * EXTRA_ROOM);
        is_worth_it.then_some(limit)
    }

    /// Returns the most objects that one step of any collection so far has read. This is there to
    /// be measured, and nothing depends on it.
    pub fn longest_mark_step(&self) -> usize {
        self.longest_step
    }

    /// Returns how many references the next step has to follow. There is one only while marking is
    /// under way.
    pub(crate) fn next_step(&self) -> Option<usize> {
        let marking = self.marking.as_ref()?;
        Some(marking.budget(self.live_bytes()))
    }
}

/// Begins to mark. The caller passes all roots that are not in the heap, but this only puts them in
/// the queue.
pub(crate) fn start(heap: &mut Heap, roots: &[Value], limit: usize) {
    heap.complete_sweep();
    let mut marking = Marking::new(heap, limit);
    add_roots(heap, &mut marking.work, Begin::Afresh, roots);
    put_back(heap, Box::new(marking));
}

/// Follows `count` references. It does not look at anything that was written in the meantime, which
/// can wait until nothing else is left.
pub(crate) fn advance(heap: &mut Heap, count: usize) -> Progress {
    #[cfg(test)]
    super::step_check::no_write_was_missed(heap);
    let Some(mut marking) = heap.marking.take() else {
        return Progress::CanFinish;
    };
    let work = &mut marking.work;
    let read_before = work.visited;
    heap.begin_collection(work, Begin::Again);
    let is_done = weak::mark_some(heap, work, count);
    let objects = work.visited - read_before;
    let is_last = count == usize::MAX || marking.is_last_round();
    marking.steps += 1;
    marking.note_length(objects);
    put_back(heap, marking);
    match (is_done, is_last) {
        (false, _) => Progress::More,
        (true, false) => Progress::NeedsRoots,
        (true, true) => Progress::CanFinish,
    }
}

/// Puts everything into the queue that has changed since it was read. Usually each round is much
/// shorter than the one before, because the program had less time.
pub(crate) fn next_round(heap: &mut Heap, roots: &[Value]) {
    let Some(mut marking) = heap.marking.take() else {
        return;
    };
    marking.last_round = Some(marking.work.followed - marking.round_began);
    marking.round_began = marking.work.followed;
    add_roots(heap, &mut marking.work, Begin::WithWritten, roots);
    put_back(heap, marking);
}

fn put_back(heap: &mut Heap, mut marking: Box<Marking>) {
    let live_bytes = heap.live_bytes();
    marking.plan(live_bytes);
    heap.collect_again_at(live_bytes + marking.interval);
    heap.marking = Some(marking);
}

/// Marks whatever is left without a stop. Nothing runs between the last look at the roots and the
/// begin of the sweep, so what has no mark then is dead. Most of it is freed later.
pub(crate) fn finish<V>(heap: &mut Heap, roots: &[Value], host: &mut dyn HostHooks<V>) -> GcStats {
    // The caller has left out the roots with a mark, so without marking there is nothing that this
    // could do with the others.
    let Some(mut marking) = heap.marking.take() else {
        return GcStats::default();
    };
    let live_bytes = heap.live_bytes();
    let work = &mut marking.work;
    let read_before = work.visited;
    add_roots(heap, work, Begin::WithWritten, roots);
    hold_shared(heap, work);
    weak::mark_some(heap, work, usize::MAX);
    let objects = work.visited - read_before;
    #[cfg(test)]
    super::step_check::everything_reachable_is_marked(heap, roots);
    weak::forget_dead(heap, work);
    let mut stats = sweep::sweep(heap, work, host, live_bytes, Sweep::InPieces);
    marking.note_length(objects);
    stats.steps = marking.steps;
    stats.longest_step = marking.longest;
    heap.longest_step = heap.longest_step.max(marking.longest);
    stats
}

/// Marks and sweeps in steps during half of all allocations. Most steps do a handful of things, and
/// every eighth a part of the heap, or no test would run long enough to see the end.
#[cfg(feature = "gc_zeal")]
pub(super) fn take_tiny_step<V>(heap: &mut Heap, host: &mut dyn HostHooks<V>) -> bool {
    let count = heap.alloc_count() as usize;
    let budget = match count % 8 {
        0 => heap.object_count() / 4,
        rest => rest,
    };
    if heap.is_sweeping() {
        heap.sweep_pieces(budget);
        return true;
    }
    if heap.marking.is_none() {
        // The tests with a handful of objects count what a collection does with each of them.
        let begins = count.is_multiple_of(128) && heap.object_count() > 1000;
        if begins {
            start(heap, &[], heap.live_bytes() * 2);
        }
        return begins;
    }
    match advance(heap, budget) {
        Progress::More => {}
        Progress::NeedsRoots => next_round(heap, &[]),
        Progress::CanFinish => {
            finish(heap, &[], host);
        }
    }
    true
}
