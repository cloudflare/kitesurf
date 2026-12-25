// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Full-collection mark drain that prefetches gray objects in LIFO batches of up to 8.
//! Loading headers in a small burst overlaps misses while keeping DFS subtree locality.

use crate::heap::promise::{
    PROMISE_INLINE_ADOPT, PROMISE_INLINE_FULFILLED, PROMISE_INLINE_THEN_FULFILL, PROMISE_SPILLED,
};
use crate::heap::{
    Arena, ClosureData, Edges, ElementsKind, FLAG_CLEAN, FLAG_SHARED_ELEMENTS, Heap, ObjectKind,
    PromiseData, Trace, UpvalueCell,
};
use crate::value::{ChunkId, ObjectId, ShapeId, Value};

use super::{
    PLAIN_ARRAY, PLAIN_ARRAY_MASK, PLAIN_CLOSURE, PLAIN_MASK, PLAIN_ORDINARY, PLAIN_PROMISE,
    Pending, PopOutcome, Work, mark_other, mark_proto_words, mark_shared_owner_slow,
    mark_string_fast, pop_value_to_mark, push_obj_raw, push_slot_words, scan, scan_array_fast,
    scan_overflow_cold, scan_plain_fast,
};

const BATCH_LEN: usize = 8;
const MIN_BATCH_LEN: usize = 4;

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn mark_upval_fast(
    upval_clean: &mut [u64],
    upval_slots: &[Option<UpvalueCell>],
    marks: &mut [u64],
    str_clean: &mut [u64],
    str_compound: &[u64],
    work: &mut Work,
    next: &mut u32,
    raw: u32,
) {
    let Some(word) = upval_clean.get_mut((raw >> 6) as usize) else {
        return;
    };
    let prev = *word;
    let bit = 1u64 << (raw & 63);
    if prev & bit != 0 {
        return;
    }
    let Some(Some(cell)) = upval_slots.get(raw as usize) else {
        return;
    };
    *word = prev | bit;
    push_slot_words(marks, str_clean, str_compound, work, next, cell.value);
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn scan_closure_fast(
    cells: &[[u64; 2]],
    marks: &mut [u64],
    str_clean: &mut [u64],
    str_compound: &[u64],
    closures: &mut Arena<ClosureData>,
    upval_clean: &mut [u64],
    upval_slots: &[Option<UpvalueCell>],
    work: &mut Work,
    next: &mut u32,
    index: usize,
    word0: u64,
    word3: u64,
    payload: u64,
) {
    let mut cached = work.last[3];
    scan_plain_fast(
        cells,
        marks,
        str_clean,
        str_compound,
        work,
        next,
        &mut cached,
        index,
        word0,
        word3,
    );
    work.last[3] = cached;
    if work.code.is_some()
        && let Some(raw) = core::num::NonZeroU32::new((payload >> 32) as u32)
    {
        work.code(ChunkId::new(raw));
    }
    let slot = payload as u32;
    if slot == 0 {
        return;
    }
    let Some(closure) = closures.settle(slot) else {
        return;
    };
    if let Some(env) = closure.env {
        push_obj_raw(marks, &mut work.gray, next, env.raw());
    }
    if let Some(home) = closure.home {
        push_obj_raw(marks, &mut work.gray, next, home.raw());
    }
    for &upval in &closure.upvalues {
        mark_upval_fast(
            upval_clean,
            upval_slots,
            marks,
            str_clean,
            str_compound,
            work,
            next,
            upval.raw(),
        );
    }
}

#[cold]
#[inline(never)]
fn scan_spilled_promise_cold(promises: &mut Arena<PromiseData>, work: &mut Work, slot: u32) {
    if let Some(promise) = promises.settle(slot) {
        promise.trace(work);
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub(super) fn scan_promise_inline(
    marks: &mut [u64],
    str_clean: &mut [u64],
    str_compound: &[u64],
    promises: &mut Arena<PromiseData>,
    work: &mut Work,
    next: &mut u32,
    last_promise_proto: &mut u32,
    word0: u64,
    word3: u64,
    payload: u64,
) {
    mark_proto_words(
        marks,
        &mut work.gray,
        next,
        last_promise_proto,
        (word0 >> 32) as u32,
    );
    let tag = (word3 >> 32) as u32;
    if tag >= PROMISE_INLINE_THEN_FULFILL {
        push_obj_raw(marks, &mut work.gray, next, payload as u32);
        push_obj_raw(marks, &mut work.gray, next, (payload >> 32) as u32);
    } else if tag >= PROMISE_INLINE_ADOPT {
        push_obj_raw(marks, &mut work.gray, next, payload as u32);
    } else if tag == PROMISE_INLINE_FULFILLED {
        push_slot_words(
            marks,
            str_clean,
            str_compound,
            work,
            next,
            Value::from_bits(payload),
        );
    } else if tag == PROMISE_SPILLED {
        scan_spilled_promise_cold(promises, work, payload as u32);
    }
}

#[inline(never)]
fn prefetch_closure_data(clos_slots: &[Option<ClosureData>], batch: &[u32]) -> u32 {
    let mut any = 0u32;
    for &slot in batch {
        if let Some(Some(data)) = clos_slots.get(slot as usize) {
            any |= data.upvalues.len() as u32;
        }
    }
    any
}

#[inline(never)]
fn prefetch_closure_upvals(clos_slots: &[Option<ClosureData>], batch: &[u32]) -> u32 {
    let mut any = 0u32;
    for &slot in batch {
        if let Some(Some(data)) = clos_slots.get(slot as usize)
            && let Some(&first) = data.upvalues.first()
        {
            any |= first.raw();
        }
    }
    any
}

#[inline(never)]
fn prefetch_upvalues_batch(upval_slots: &[Option<UpvalueCell>], batch: &[u32]) -> u32 {
    let mut any = 0u32;
    for &raw in batch {
        if let Some(Some(cell)) = upval_slots.get(raw as usize) {
            any |= u32::from(cell.value.is_gc_managed());
        }
    }
    any
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn flush_upvalues_batch(
    upval_slots: &[Option<UpvalueCell>],
    marks: &mut [u64],
    str_clean: &mut [u64],
    str_compound: &[u64],
    work: &mut Work,
    next: &mut u32,
    batch: &[u32],
) {
    if batch.len() >= MIN_BATCH_LEN && prefetch_upvalues_batch(upval_slots, batch) == 0 {
        return;
    }
    for &raw in batch {
        if let Some(Some(cell)) = upval_slots.get(raw as usize) {
            push_slot_words(marks, str_clean, str_compound, work, next, cell.value);
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn queue_upval_batch(
    upval_clean: &mut [u64],
    upval_slots: &[Option<UpvalueCell>],
    marks: &mut [u64],
    str_clean: &mut [u64],
    str_compound: &[u64],
    work: &mut Work,
    next: &mut u32,
    raw: u32,
    upval_batch: &mut [u32; BATCH_LEN],
    upval_len: &mut usize,
) {
    let Some(word) = upval_clean.get_mut((raw >> 6) as usize) else {
        return;
    };
    let prev = *word;
    let bit = 1u64 << (raw & 63);
    if prev & bit != 0 {
        return;
    }
    *word = prev | bit;
    upval_batch[*upval_len] = raw;
    *upval_len += 1;
    if *upval_len == BATCH_LEN {
        flush_upvalues_batch(
            upval_slots,
            marks,
            str_clean,
            str_compound,
            work,
            next,
            upval_batch,
        );
        *upval_len = 0;
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn flush_closures_batch(
    clos_slots: &[Option<ClosureData>],
    upval_clean: &mut [u64],
    upval_slots: &[Option<UpvalueCell>],
    marks: &mut [u64],
    str_clean: &mut [u64],
    str_compound: &[u64],
    work: &mut Work,
    next: &mut u32,
    batch: &[u32],
    upval_batch: &mut [u32; BATCH_LEN],
    upval_len: &mut usize,
) {
    let has_upvals = if batch.len() >= MIN_BATCH_LEN {
        let len_or = prefetch_closure_data(clos_slots, batch);
        len_or != 0 && prefetch_closure_upvals(clos_slots, batch) != 0
    } else {
        true
    };
    for &slot in batch {
        let Some(Some(closure)) = clos_slots.get(slot as usize) else {
            continue;
        };
        if let Some(env) = closure.env {
            push_obj_raw(marks, &mut work.gray, next, env.raw());
        }
        if let Some(home) = closure.home {
            push_obj_raw(marks, &mut work.gray, next, home.raw());
        }
        if !has_upvals {
            continue;
        }
        for &upval in &closure.upvalues {
            queue_upval_batch(
                upval_clean,
                upval_slots,
                marks,
                str_clean,
                str_compound,
                work,
                next,
                upval.raw(),
                upval_batch,
                upval_len,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn queue_closure_batch(
    clos_clean: &mut [u64],
    clos_slots: &[Option<ClosureData>],
    upval_clean: &mut [u64],
    upval_slots: &[Option<UpvalueCell>],
    marks: &mut [u64],
    str_clean: &mut [u64],
    str_compound: &[u64],
    work: &mut Work,
    next: &mut u32,
    slot: u32,
    clos_batch: &mut [u32; BATCH_LEN],
    clos_len: &mut usize,
    upval_batch: &mut [u32; BATCH_LEN],
    upval_len: &mut usize,
) {
    let Some(word) = clos_clean.get_mut((slot >> 6) as usize) else {
        return;
    };
    let prev = *word;
    let bit = 1u64 << (slot & 63);
    if prev & bit != 0 {
        return;
    }
    *word = prev | bit;
    clos_batch[*clos_len] = slot;
    *clos_len += 1;
    if *clos_len == BATCH_LEN {
        flush_closures_batch(
            clos_slots,
            upval_clean,
            upval_slots,
            marks,
            str_clean,
            str_compound,
            work,
            next,
            clos_batch,
            upval_batch,
            upval_len,
        );
        *clos_len = 0;
    }
}

// Two MiB of cells overflows per-core L2 cache; smaller heaps stay on the unbatched drain.
// Keeping small collections off prefetch_batch avoids call and copy overhead on L2 hits.
pub(super) const MIN_PREFETCH_GRANULES: usize = 2 * 1024 * 1024 / crate::heap::GRANULE_BYTES;

// Tiny out-of-line burst with no register spills or data-dependent branches so all 8 objects'
// header loads issue concurrently inside the CPU's reorder buffer.
#[inline(never)]
pub(super) fn prefetch_batch(cells: &[[u64; 2]], batch: &[u32], last_proto: u32) -> (u64, u64) {
    let expected = u64::from(last_proto) << 32;
    let mut proto_diff = 0u64;
    let mut and3 = u64::MAX;
    for &raw in batch {
        let index = raw as usize;
        if let Some([first, second]) = cells.get(index..index + 2) {
            proto_diff |= first[0] ^ expected;
            and3 &= second[1];
        }
    }
    (proto_diff >> 32, and3)
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn scan_marked_object_batched(
    cells: &mut [[u64; 2]],
    page_class: &[u8],
    marks: &mut [u64],
    str_clean: &mut [u64],
    str_compound: &[u64],
    elem_clean: &mut [u64],
    elem_has_values: &[u64],
    elem_slots: &[Option<ElementsKind>],
    promises: &mut Arena<PromiseData>,
    clos_clean: &mut [u64],
    clos_slots: &[Option<ClosureData>],
    upval_clean: &mut [u64],
    upval_slots: &[Option<UpvalueCell>],
    work: &mut Work,
    raw: u32,
    all_clean: bool,
    same_proto: bool,
    last_proto: &mut u32,
    last_array_proto: &mut u32,
    last_promise_proto: &mut u32,
    last_closure_proto: &mut u32,
    last_shared_owner: &mut u32,
    has_waiting: &mut bool,
    newly_old: &mut i64,
    visited: &mut usize,
    next: &mut u32,
    clos_batch: &mut [u32; BATCH_LEN],
    clos_len: &mut usize,
    upval_batch: &mut [u32; BATCH_LEN],
    upval_len: &mut usize,
) -> Option<Pending> {
    let index = raw as usize;
    let Some([first, second]) = cells.get_mut(index..index + 2) else {
        return None;
    };
    let word3 = second[1];
    if ((word3 >> 16) & 0xFF) as u8 == ObjectKind::Free.as_u8() {
        if let Some(word) = marks.get_mut((raw >> 6) as usize) {
            *word &= !(1u64 << (raw & 63));
        }
        return None;
    }
    if !all_clean && word3 & u64::from(FLAG_CLEAN) == 0 {
        second[1] = word3 | u64::from(FLAG_CLEAN);
        *newly_old += 1;
    }
    let word0 = first[0];
    let word1 = first[1];
    if *has_waiting && let Some(id) = ObjectId::from_raw(raw) {
        work.wake_slow(Value::from_object(id));
        *has_waiting = work.has_waiting();
    }
    if (word1 as u32) == 0 && (word3 & PLAIN_MASK) == PLAIN_ORDINARY {
        let aux = (word1 >> 32) as u32;
        if aux == 0 || (word0 as u32) != ShapeId::DICT.0 {
            *visited += 1;
            if !same_proto {
                mark_proto_words(
                    marks,
                    &mut work.gray,
                    next,
                    last_proto,
                    (word0 >> 32) as u32,
                );
            }
            let first_slot = index + 2;
            let end_slot = first_slot + (((word3 >> 24) & 0xFF) as usize) / 2;
            let slots = cells.get(first_slot..end_slot).unwrap_or(&[]);
            for &bits in slots.as_flattened() {
                push_slot_words(marks, str_clean, str_compound, work, next, Value(bits));
            }
            if aux != 0 {
                scan_overflow_cold(
                    cells,
                    page_class,
                    marks,
                    str_clean,
                    str_compound,
                    work,
                    next,
                    aux,
                );
            }
            return None;
        }
    }
    if (word1 >> 32) == 0 && (word3 & PLAIN_ARRAY_MASK) == PLAIN_ARRAY {
        *visited += 1;
        let proto = (word0 >> 32) as u32;
        mark_proto_words(marks, &mut work.gray, next, last_array_proto, proto);
        if word3 & u64::from(FLAG_SHARED_ELEMENTS) != 0 {
            let owner = second[0] as u32;
            if owner != 0 && owner != *last_shared_owner {
                *last_shared_owner = owner;
                mark_shared_owner_slow(marks, &mut work.gray, owner);
            }
            return None;
        }
        scan_array_fast(
            marks,
            str_clean,
            str_compound,
            elem_clean,
            elem_has_values,
            elem_slots,
            work,
            next,
            word1 as u32,
        );
        return None;
    }
    if word1 == 0 && (word3 & PLAIN_MASK) == PLAIN_CLOSURE {
        let payload = second[0];
        *visited += 1;
        scan_plain_fast(
            cells,
            marks,
            str_clean,
            str_compound,
            work,
            next,
            last_closure_proto,
            index,
            word0,
            word3,
        );
        if work.code.is_some()
            && let Some(raw) = core::num::NonZeroU32::new((payload >> 32) as u32)
        {
            work.code(ChunkId::new(raw));
        }
        let slot = payload as u32;
        if slot != 0 {
            queue_closure_batch(
                clos_clean,
                clos_slots,
                upval_clean,
                upval_slots,
                marks,
                str_clean,
                str_compound,
                work,
                next,
                slot,
                clos_batch,
                clos_len,
                upval_batch,
                upval_len,
            );
        }
        return None;
    }
    if word1 == 0 && (word3 & PLAIN_ARRAY_MASK) == PLAIN_PROMISE {
        let payload = second[0];
        *visited += 1;
        scan_promise_inline(
            marks,
            str_clean,
            str_compound,
            promises,
            work,
            next,
            last_promise_proto,
            word0,
            word3,
            payload,
        );
        return None;
    }
    ObjectId::from_raw(raw).map(Pending::Scan)
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn drain_fast_full(
    cells: &mut [[u64; 2]],
    page_class: &[u8],
    marks: &mut [u64],
    str_clean: &mut [u64],
    str_compound: &[u64],
    elem_clean: &mut [u64],
    elem_has_values: &[u64],
    elem_slots: &[Option<ElementsKind>],
    promises: &mut Arena<PromiseData>,
    clos_clean: &mut [u64],
    clos_slots: &[Option<ClosureData>],
    upval_clean: &mut [u64],
    upval_slots: &[Option<UpvalueCell>],
    work: &mut Work,
) -> (i64, usize, Option<Pending>) {
    let mut newly_old = 0i64;
    let mut visited = 0usize;
    let mut last_proto = work.last[0];
    let mut last_array_proto = work.last[1];
    let mut last_promise_proto = work.last[2];
    let mut last_closure_proto = work.last[3];
    let mut last_shared_owner = 0u32;
    let mut has_waiting = work.has_waiting();
    let mut batch = [0u32; BATCH_LEN];
    let mut clos_batch = [0u32; BATCH_LEN];
    let mut clos_len = 0usize;
    let mut upval_batch = [0u32; BATCH_LEN];
    let mut upval_len = 0usize;
    let mut next = 0u32;
    let mut pending = None;
    loop {
        let (k, all_clean, same_proto) = if work.gray.len() >= MIN_BATCH_LEN {
            if next != 0 {
                work.gray.push(next);
                next = 0;
            }
            let len = work.gray.len();
            let k = len.min(BATCH_LEN);
            let base = len - k;
            batch[..k].copy_from_slice(&work.gray[base..len]);
            work.gray.truncate(base);
            let (proto_diff, and3) = prefetch_batch(cells, &batch[..k], last_proto);
            (
                k,
                and3 & u64::from(FLAG_CLEAN) != 0,
                proto_diff == 0 && last_proto != 0,
            )
        } else if next != 0 {
            let cur = next;
            next = 0;
            batch[0] = cur;
            (1, false, false)
        } else if let Some(raw) = work.gray.pop() {
            batch[0] = raw;
            (1, false, false)
        } else if let Some(value) = work.values.pop() {
            match pop_value_to_mark(cells, marks, str_clean, str_compound, value) {
                PopOutcome::Object(raw) => {
                    batch[0] = raw;
                    (1, false, false)
                }
                PopOutcome::Continue => continue,
                PopOutcome::Pending(item) => {
                    pending = Some(item);
                    break;
                }
            }
        } else if clos_len > 0 {
            flush_closures_batch(
                clos_slots,
                upval_clean,
                upval_slots,
                marks,
                str_clean,
                str_compound,
                work,
                &mut next,
                &clos_batch[..clos_len],
                &mut upval_batch,
                &mut upval_len,
            );
            clos_len = 0;
            continue;
        } else if upval_len > 0 {
            flush_upvalues_batch(
                upval_slots,
                marks,
                str_clean,
                str_compound,
                work,
                &mut next,
                &upval_batch[..upval_len],
            );
            upval_len = 0;
            continue;
        } else {
            break;
        };
        for i in 0..k {
            let outcome = scan_marked_object_batched(
                cells,
                page_class,
                marks,
                str_clean,
                str_compound,
                elem_clean,
                elem_has_values,
                elem_slots,
                promises,
                clos_clean,
                clos_slots,
                upval_clean,
                upval_slots,
                work,
                batch[i],
                all_clean,
                same_proto,
                &mut last_proto,
                &mut last_array_proto,
                &mut last_promise_proto,
                &mut last_closure_proto,
                &mut last_shared_owner,
                &mut has_waiting,
                &mut newly_old,
                &mut visited,
                &mut next,
                &mut clos_batch,
                &mut clos_len,
                &mut upval_batch,
                &mut upval_len,
            );
            if k > 1 && next != 0 {
                work.gray.push(next);
                next = 0;
            }
            if let Some(item) = outcome {
                if next != 0 {
                    work.gray.push(next);
                    next = 0;
                }
                work.gray.extend_from_slice(&batch[i + 1..k]);
                pending = Some(item);
                break;
            }
        }
        if pending.is_some() {
            break;
        }
    }
    if clos_len > 0 {
        flush_closures_batch(
            clos_slots,
            upval_clean,
            upval_slots,
            marks,
            str_clean,
            str_compound,
            work,
            &mut next,
            &clos_batch[..clos_len],
            &mut upval_batch,
            &mut upval_len,
        );
    }
    if upval_len > 0 {
        flush_upvalues_batch(
            upval_slots,
            marks,
            str_clean,
            str_compound,
            work,
            &mut next,
            &upval_batch[..upval_len],
        );
    }
    work.last[0] = last_proto;
    work.last[1] = last_array_proto;
    work.last[2] = last_promise_proto;
    work.last[3] = last_closure_proto;
    if next != 0 {
        work.gray.push(next);
    }
    (newly_old, visited, pending)
}

#[inline(never)]
pub(super) fn drain_full_in(heap: &mut Heap, work: &mut Work) {
    if work.values.capacity() == 0 {
        work.values.reserve(256);
    }
    if work.gray.capacity() == 0 {
        work.gray.reserve(256);
    }
    loop {
        let (newly_old, visited, pending) = {
            let Heap {
                cells,
                page_class,
                marks,
                strings,
                elements,
                promises,
                closures,
                upvalues,
                ..
            } = heap;
            let (str_clean, str_compound) = strings.mark_parts();
            let (elem_clean, elem_has_values, elem_slots) = elements.mark_parts();
            let (clos_clean, clos_slots) = closures.mark_parts();
            let (upval_clean, upval_slots) = upvalues.mark_parts();
            drain_fast_full(
                cells.as_mut_slice(),
                page_class.as_slice(),
                marks.words_mut(),
                str_clean,
                str_compound,
                elem_clean,
                elem_has_values,
                elem_slots,
                promises,
                clos_clean,
                clos_slots,
                upval_clean,
                upval_slots,
                work,
            )
        };
        heap.became_old += newly_old;
        work.visited += visited;
        if let Some(pending) = pending {
            match pending {
                Pending::Scan(id) => {
                    let mut header = heap.read_header_raw(id.raw());
                    scan(heap, work, id, &mut header);
                }
                Pending::String(id) => mark_string_fast(&mut heap.strings, work, id),
                Pending::Other(value) => mark_other(heap, work, value),
            }
            continue;
        }
        while let Some(id) = work.upvalues.pop() {
            if let Some(cell) = heap.upvalues.settle(id.raw()) {
                cell.trace(work);
            }
        }
        if work.values.is_empty() && work.gray.is_empty() {
            return;
        }
    }
}
