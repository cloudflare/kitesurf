const NO_WAIT_ENTRY: u32 = u32::MAX;

/// Flat ephemeron waiting table: maps each unmarked WeakMap key to its newest entry index in
/// `entries`, avoiding a per-key heap `Vec`.
#[derive(Default)]
pub(super) struct WaitingTable {
    heads: FxHashMap<Value, u32>,
    entries: Vec<(Value, u32)>,
}

    values: Vec<Value>,
    upvalues: Vec<UpvalId>,
    pub(super) visited: usize,
    /// Set while a full collection also finds out which code is alive.
    /// Otherwise all of it is, and its constants are among the roots.
    pub(super) code: Option<ReachedCode>,
    pub(crate) weak_maps: Vec<u32>,
    pub(crate) weak_sets: Vec<u32>,
    pub(crate) weak_refs: Vec<u32>,
    pub(super) registries: Vec<ObjectId>,
/// Drops the room of a list that a very large collection grew, so a young one keeps its own.
fn cap_list<T>(list: &mut Vec<T>) {
    if list.capacity() > 4096 {
        *list = Vec::new();
    }
}

    /// Empties the lists for the next collection, keeping their room.
    pub(super) fn clear(&mut self) {
        self.values.clear();
        self.upvalues.clear();
        self.visited = 0;
        self.full = false;
        self.code = None;
            waiting.heads.clear();
            waiting.entries.clear();
        self.maps_read = 0;
        self.weak_maps.clear();
        self.weak_sets.clear();
        self.weak_refs.clear();
        self.registries.clear();
    }

    /// Empties the lists and drops any buffer that a very large collection grew.
    pub(crate) fn cap_retained(&mut self) {
        self.clear();
        cap_list(&mut self.values);
        cap_list(&mut self.upvalues);
        cap_list(&mut self.weak_maps);
        cap_list(&mut self.weak_sets);
        cap_list(&mut self.weak_refs);
        cap_list(&mut self.registries);
        if self
            .waiting
            .as_ref()
            .is_some_and(|w| w.heads.capacity() > 4096 || w.entries.capacity() > 4096)
        {
    /// Gives back the room that a very large collection needed.
    pub(crate) fn trim(&mut self) {
        crate::heap::trim_list(&mut self.values);
        crate::heap::trim_list(&mut self.upvalues);
        crate::heap::trim_list(&mut self.weak_maps);
        crate::heap::trim_list(&mut self.weak_sets);
        crate::heap::trim_list(&mut self.weak_refs);
        crate::heap::trim_list(&mut self.registries);
            crate::heap::trim_map(&mut waiting.heads);
            crate::heap::trim_list(&mut waiting.entries);
    }

    /// Records `(key, value)` in the flat waiting table.
    pub(super) fn wait_for_key(&mut self, key: Value, value: Value) {
        if !value.is_gc_managed() {
            return;
        }
        let idx = u32::try_from(table.entries.len()).unwrap_or(NO_WAIT_ENTRY);
        // Skipping an entry would free a value that is still in use.
        assert!(idx != NO_WAIT_ENTRY, "too many waiting weak map entries");
        let older = table.heads.insert(waiting_key(key), idx);
        table.entries.push((value, older.unwrap_or(NO_WAIT_ENTRY)));
    }

        self.waiting.as_ref().is_some_and(|w| !w.heads.is_empty())
        let Some(waiting) = &mut self.waiting else {
            return;
        };
        let Some(mut idx) = waiting.heads.remove(&waiting_key(key)) else {
            return;
        };
        while idx != NO_WAIT_ENTRY {
            let (value, prev) = waiting.entries[idx as usize];
            if value.is_gc_managed() {
                self.values.push(value);
            idx = prev;
        let mut header = heap.header(id);
        scan(heap, work, id, &mut header);
        if restore.slot.full && heap.cells.len() >= MIN_PREFETCH_GRANULES {
            drain_full_in(heap, restore.slot);
fn drain_prepare(work: &mut Work) {
    if work.values.capacity() == 0 {
        work.values.reserve(256);
    }
}

/// Returns false when both worklists are empty and the caller should stop draining.
fn drain_after_batch(
    heap: &mut Heap,
    work: &mut Work,
    newly_old: i64,
    visited: usize,
    pending: Option<Pending>,
) -> bool {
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
        return true;
    }
    while let Some(id) = work.upvalues.pop() {
        if let Some(cell) = heap.upvalues.settle(id.raw()) {
            cell.trace(work);
        }
    }
    !(work.values.is_empty() && work.gray.is_empty())
}

#[inline(always)]
fn drain_in(heap: &mut Heap, work: &mut Work) {
    drain_loop::<false>(heap, work);
}

#[inline(never)]
fn drain_full_in(heap: &mut Heap, work: &mut Work) {
    drain_loop::<true>(heap, work);
}

#[inline(always)]
fn drain_loop<const FULL: bool>(heap: &mut Heap, work: &mut Work) {
    drain_prepare(work);
            drain_fast::<FULL>(
                marks.words_mut(),
        if !drain_after_batch(heap, work, newly_old, visited, pending) {
    marks: &mut [u64],
        let Some(word) = marks.get_mut((raw >> 6) as usize) else {
            return PopOutcome::Continue;
        };
        let prev = *word;
        let bit = 1u64 << (raw & 63);
        if prev & bit != 0 {
        if kind == ObjectKind::Free.as_u8() {
        *word = prev | bit;
    marks: &mut [u64],
        if let Some(word) = marks.get_mut((raw >> 6) as usize) {
            let prev = *word;
            let bit = 1u64 << (raw & 63);
            if prev & bit == 0 {
                *word = prev | bit;
                push_gray(&mut work.gray, next, raw);
            }
    marks: &mut [u64],
    let Some(word) = marks.get_mut((proto >> 6) as usize) else {
        *cached = proto;
        return;
    };
    let prev = *word;
    let bit = 1u64 << (proto & 63);
    if prev & bit == 0 {
        *word = prev | bit;
    marks: &mut [u64],
    marks: &mut [u64],
fn mark_shared_owner_slow(marks: &mut [u64], gray: &mut Vec<u32>, owner: u32) {
    if let Some(word) = marks.get_mut((owner >> 6) as usize)
        && *word & (1u64 << (owner & 63)) == 0
    {
        *word |= 1u64 << (owner & 63);
    marks: &mut [u64],
pub(super) fn push_obj_raw(marks: &mut [u64], gray: &mut Vec<u32>, next: &mut u32, raw: u32) {
    if raw == 0 {
        return;
    }
    if let Some(word) = marks.get_mut((raw >> 6) as usize) {
        let prev = *word;
        let bit = 1u64 << (raw & 63);
        if prev & bit == 0 {
            *word = prev | bit;
            push_gray(gray, next, raw);
        }
    marks: &mut [u64],
const BATCH_LEN: usize = 8;
const MIN_BATCH_LEN: usize = 4;
// Two MiB of cells overflows per-core L2 cache; smaller heaps stay on the unbatched drain.
// Keeping small collections off prefetch_batch avoids call and copy overhead on L2 hits.
const MIN_PREFETCH_GRANULES: usize = 2 * 1024 * 1024 / crate::heap::GRANULE_BYTES;

// Tiny out-of-line burst with no register spills or data-dependent branches so all 8 objects'
// header loads issue concurrently inside the CPU's reorder buffer.
#[inline(never)]
fn prefetch_batch(cells: &[[u64; 2]], batch: &[u32], last_proto: u32) -> (u64, u64) {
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

fn scan_marked_object<const FULL: bool>(
    marks: &mut [u64],
    all_clean: bool,
    if !all_clean && word3 & u64::from(FLAG_CLEAN) == 0 {
        let elements_id = word1 as u32;
        if elements_id != 0
            && let Some(word) = elem_clean.get_mut((elements_id >> 6) as usize)
        {
            let prev = *word;
            let bit = 1u64 << (elements_id & 63);
            if prev & bit == 0 {
                *word = prev | bit;
                if !elem_has_values.is_empty() && bit_contains(elem_has_values, elements_id) {
                    scan_elements_slots(
                        elem_slots,
                        elements_id,
                        marks,
                        str_clean,
                        str_compound,
                        work,
                        next,
                    );
                }
            }
        }
fn drain_fast<const FULL: bool>(
    marks: &mut [u64],
    let mut batch = [0u32; BATCH_LEN];
    'drain: loop {
        let mut k = 1;
        let mut all_clean = false;
        if FULL && work.gray.len() >= MIN_BATCH_LEN {
            if next != 0 {
                work.gray.push(next);
                next = 0;
            }
            let len = work.gray.len();
            k = len.min(BATCH_LEN);
            let base = len - k;
            batch[..k].copy_from_slice(&work.gray[base..len]);
            work.gray.truncate(base);
            let (_, and3) = prefetch_batch(cells, &batch[..k], last_proto);
            all_clean = and3 & u64::from(FLAG_CLEAN) != 0;
        } else if next != 0 {
            batch[0] = next;
            batch[0] = raw;
                PopOutcome::Object(raw) => batch[0] = raw,
                    break 'drain;
        }
        for i in 0..k {
            let outcome = scan_marked_object::<FULL>(
                cells,
                page_class,
                marks,
                str_clean,
                str_compound,
                elem_clean,
                elem_has_values,
                elem_slots,
                promises,
                closures,
                generators,
                upvalues,
                upval_lists,
                work,
                batch[i],
                all_clean,
                &mut last_proto,
                &mut last_array_proto,
                &mut last_shared_owner,
                &mut has_waiting,
                &mut newly_old,
                &mut visited,
                &mut next,
            );
            if FULL && k > 1 && next != 0 {
                work.gray.push(next);
                next = 0;
            }
            if let Some(item) = outcome {
                if next != 0 {
                    work.gray.push(next);
                    next = 0;
                }
                if k > 1 {
                    work.gray.extend_from_slice(&batch[i + 1..k]);
                }
                pending = Some(item);
                break 'drain;
            }
fn scan(heap: &mut Heap, work: &mut Work, id: ObjectId, header: &mut ObjHeader) {
    if let Some(proto) = header.proto
        && heap.marks.contains(proto.raw())
    {
        header.proto = None;
    }
