// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! RegExp compilation with duplicate named capture group backreferences.

use core::cell::RefCell;
use core::ops::Range;
use alloc::rc::Rc;
use core::sync::atomic::{AtomicU32, Ordering};
use alloc::boxed::Box;
use alloc::vec::Vec;

use smallvec::SmallVec;

use super::super::R;
use super::super::regexp_cache::{
    CompiledRegExp, PatternScan, RegExpMatch, ScratchGuard, Steps, is_named_group_open,
    scan_pattern,
};
pub(super) use super::super::regexp_cache::read_group_name;
use super::ascii_scan::FastAsciiClass;
use super::backtrack::OwnRegex;
use crate::heap::{CompiledHandle, Heap, RegExpData};
use crate::parser::RegExpFlags;
use crate::small_map::SmallMap;
use crate::string::{AsciiSlice, ChunkCursor, TextView};
use crate::value::{ObjectId, StringId, Value};
use crate::vm::Vm;

const PATTERN_CACHE_CAPACITY: usize = 1024;
const _: () = assert!(PATTERN_CACHE_CAPACITY <= u16::MAX as usize);
/// Total UTF-16 code units held across all entries in the thread-local pattern cache,
/// bounding retained regex memory while keeping real-world long patterns cached.
const PATTERN_CACHE_MAX_UNITS: usize = 1 << 20;

/// The matches of one operation. Most texts are short and have only a few, which then need no
/// memory of their own.
pub(super) type Matches = SmallVec<[RegExpMatch; 8]>;

/// Lends a regex view of `id` on the fast flat path with no extra check; cold ropes
/// flatten fallibly.
#[inline(always)]
fn with_view_fallible<T>(
    heap: &mut Heap,
    id: StringId,
    wide: bool,
    read: impl FnOnce(TextView<'_>) -> T,
) -> R<T> {
    if let Some(view) = heap.strings.fast_view(id, wide) {
        return Ok(read(view));
    }
    let mut slot = None;
    heap.ensure_string_view_room(id, wide);
    let mut read = Some(read);
    heap.strings.try_with_view_slow_dyn(id, wide, &mut |view| {
        slot = Some(read.take().expect("try_with_view_slow_dyn calls once")(
            view,
        ));
    })?;
    Ok(slot.expect("try_with_view_slow_dyn calls once"))
}

/// Result of collecting all global matches: empty, capture-free ranges, or full matches.
/// Capture-free ranges avoid allocating `RegExpMatch` values for simple patterns.
pub(super) enum GlobalMatches {
    Empty,
    Ranges(Vec<Range<u32>>),
    Full(Vec<RegExpMatch>),
}

static NEXT_STAMP: AtomicU32 = AtomicU32::new(1);

crate::platform::wind_local! {
    static PATTERN_CACHE: RefCell<PatternCache> = RefCell::new(PatternCache::default());
}

/// A compiled pattern, with a backtracking override for duplicate named backrefs.
#[derive(Debug)]
pub struct CompiledPattern {
    regress: CompiledRegExp,
    own: Option<OwnRegex>,
    has_named_groups: bool,
    simple: bool,
    fast_ascii: Option<FastAsciiClass>,
}

pub(super) enum SimpleExec {
    Miss,
    Hit(Range<usize>),
    Complex(Option<RegExpMatch>),
}

impl CompiledPattern {
    /// The own engine reads nothing but units, so a pattern that has one always asks for them.
    /// A global loop then shares one widened copy instead of making one for every match.
    fn needs_units(&self) -> bool {
        self.own.is_some()
    }

    #[inline(always)]
    pub(super) fn regex(&self) -> &regress::Regex {
        &self.regress.regex
    }

    #[inline(always)]
    pub(super) fn fast_ascii(&self) -> Option<FastAsciiClass> {
        self.fast_ascii
    }

    #[inline(always)]
    pub(super) fn fast_ascii_ref(&self) -> Option<&FastAsciiClass> {
        self.fast_ascii.as_ref()
    }

    fn exec_view_with_scratch(
        &self,
        text: TextView<'_>,
        start: u32,
        steps: &mut Steps,
        scratch: &mut regress::MatchScratch,
    ) -> Option<RegExpMatch> {
        match (&self.own, text) {
            (Some(own), TextView::Wide(units)) => {
                steps.run(|budget| own.exec_units(units, start, budget))
            }
            _ => self
                .regress
                .exec_view_with_scratch(text, start, steps, scratch),
        }
    }

    /// Matches a heap string from `start` while charging the VM's native fuel budget. Offsets
    /// are UTF-16 code units.
    pub fn exec_heap_fuel(
        &self,
        vm: &mut Vm,
        input: StringId,
        start: u32,
    ) -> R<Option<RegExpMatch>> {
        let mut guard = ScratchGuard::take();
        self.exec_heap_fuel_with_scratch(vm, input, start, guard.get_mut())
    }

    pub(super) fn exec_heap_fuel_with_scratch(
        &self,
        vm: &mut Vm,
        input: StringId,
        start: u32,
        scratch: &mut regress::MatchScratch,
    ) -> R<Option<RegExpMatch>> {
        let mut steps = Steps::of(vm);
        let matched = with_view_fallible(&mut vm.heap, input, self.needs_units(), |text| {
            self.exec_view_with_scratch(text, start, &mut steps, scratch)
        })?;
        steps.charge(vm)?;
        Ok(matched)
    }

    /// Runs a match for `test` and `search`, updating legacy statics from scratch.
    /// The `own` engine falls back to building a match when it is active.
    pub(super) fn exec_range_fuel(
        &self,
        vm: &mut Vm,
        input: StringId,
        start: u32,
    ) -> R<Option<Range<u32>>> {
        if let Some(fast) = self.fast_ascii
            && fast.supports_capture_free()
            && let Some((scanned, range)) = vm.heap.strings.fast_ascii_bytes(input).map(|bytes| {
                let slice = bytes.as_bytes();
                let from = start as usize;
                (
                    slice.len().saturating_sub(from),
                    fast.find_first(slice, from),
                )
            })
        {
            vm.charge_work(scanned.max(1) as u64)?;
            if let Some(ref r) = range {
                super::legacy::record_match_only(vm, input, r.start, r.end);
            }
            return Ok(range);
        }
        if self.own.is_some() {
            let matched = self.exec_heap_fuel(vm, input, start)?;
            let Some(matched) = matched else {
                return Ok(None);
            };
            super::legacy::record_plain(vm, input, matched.range.clone(), &matched.captures);
            return Ok(Some(matched.range));
        }
        let mut guard = ScratchGuard::take();
        let mut steps = Steps::of(vm);
        let range = with_view_fallible(&mut vm.heap, input, false, |text| {
            self.regress
                .exec_view_into(text, start, &mut steps, guard.get_mut())
        })?;
        steps.charge(vm)?;
        let Some(range) = range else {
            return Ok(None);
        };
        super::legacy::record_scratch(vm, input, &range, guard.get_mut().captures());
        Ok(Some(range.start as u32..range.end as u32))
    }

    /// Runs a match into `scratch` without allocating `RegExpMatch` when the pattern has no
    /// duplicate named backrefs, no named groups, and no `d` flag.
    pub(super) fn exec_simple_fuel(
        &self,
        vm: &mut Vm,
        input: StringId,
        start: u32,
        scratch: &mut regress::MatchScratch,
    ) -> R<SimpleExec> {
        if self.own.is_some() || self.has_named_groups || self.regress.has_indices() {
            return Ok(SimpleExec::Complex(
                self.exec_heap_fuel_with_scratch(vm, input, start, scratch)?,
            ));
        }
        let mut steps = Steps::of(vm);
        let range = with_view_fallible(&mut vm.heap, input, false, |text| {
            self.regress
                .exec_view_into(text, start, &mut steps, scratch)
        })?;
        steps.charge(vm)?;
        Ok(match range {
            Some(range) => SimpleExec::Hit(range),
            None => SimpleExec::Miss,
        })
    }

    /// Every match of a global loop from index zero. Collecting them first is what the
    /// specification does, and it lets the whole loop share one view and one budget.
    pub(super) fn exec_all_fuel(&self, vm: &mut Vm, input: StringId) -> R<Matches> {
        const UNICODE: u16 = RegExpFlags::UNICODE | RegExpFlags::UNICODE_SETS;
        let unicode = self.regress.flags().0 & UNICODE != 0;
        let mut steps = Steps::of(vm);
        let mut guard = ScratchGuard::take();
        let found = with_view_fallible(&mut vm.heap, input, self.needs_units(), |text| {
            let mut found = Matches::new();
            let mut from = 0u32;
            while let Some(matched) =
                self.exec_view_with_scratch(text, from, &mut steps, guard.get_mut())
            {
                from = matched.range.end;
                if matched.range.is_empty() {
                    from = text.after_empty(from, unicode);
                }
                found.push(matched);
            }
            found
        })?;
        steps.charge(vm)?;
        Ok(found)
    }

    /// Collects every global match from index zero, sharing one view and fuel budget.
    /// Simple capture-free patterns use a tight ASCII loop that returns only ranges.
    pub(super) fn exec_all_global_fuel(
        &self,
        vm: &mut Vm,
        input: StringId,
        ranges_only: bool,
    ) -> R<GlobalMatches> {
        if let Some(fast) = self.fast_ascii
            && fast.supports_capture_free()
            && let Some((len, ranges)) = vm.heap.strings.fast_ascii_bytes(input).map(|bytes| {
                let slice = bytes.as_bytes();
                (slice.len(), fast.find_all(slice))
            })
        {
            vm.charge_work(len.max(1) as u64)?;
            if let Some(last) = ranges.last() {
                super::legacy::record_match_only(vm, input, last.start, last.end);
                return Ok(GlobalMatches::Ranges(ranges));
            }
            return Ok(GlobalMatches::Empty);
        }
        if self.own.is_some() || (!ranges_only && !self.simple) {
            let found = self.exec_all_fuel(vm, input)?;
            if let Some(last) = found.last() {
                super::legacy::record_plain(vm, input, last.range.clone(), &last.captures);
            }
            return Ok(if found.is_empty() {
                GlobalMatches::Empty
            } else {
                GlobalMatches::Full(found.into_vec())
            });
        }
        const UNICODE: u16 = RegExpFlags::UNICODE | RegExpFlags::UNICODE_SETS;
        let unicode = self.regress.flags().0 & UNICODE != 0;
        let mut steps = Steps::of(vm);
        let mut guard = ScratchGuard::take();
        let scratch = guard.get_mut();
        let result = with_view_fallible(&mut vm.heap, input, false, |text| {
            let Some(first) = self.regress.exec_view_into(text, 0, &mut steps, scratch) else {
                return GlobalMatches::Empty;
            };
            let mut from = first.end as u32;
            if first.is_empty() {
                from = text.after_empty(from, unicode);
            }
            if ranges_only || scratch.captures().is_empty() {
                let mut ranges = Vec::new();
                ranges.push(first.start as u32..first.end as u32);
                collect_ranges(
                    &self.regress,
                    text,
                    from,
                    unicode,
                    &mut steps,
                    scratch,
                    &mut ranges,
                );
                return GlobalMatches::Ranges(ranges);
            }
            let first_match = self.regress.build_from_scratch(first, scratch.captures());
            let mut found = Vec::new();
            found.push(first_match);
            while let Some(matched) = self.exec_view_with_scratch(text, from, &mut steps, scratch) {
                from = matched.range.end;
                if matched.range.is_empty() {
                    from = text.after_empty(from, unicode);
                }
                found.push(matched);
            }
            GlobalMatches::Full(found)
        })?;
        steps.charge(vm)?;
        match &result {
            GlobalMatches::Empty => {}
            GlobalMatches::Ranges(ranges) => {
                if let Some(last) = ranges.last() {
                    super::legacy::record_scratch(
                        vm,
                        input,
                        &(last.start as usize..last.end as usize),
                        scratch.captures(),
                    );
                }
            }
            GlobalMatches::Full(found) => {
                if let Some(last) = found.last() {
                    super::legacy::record_plain(vm, input, last.range.clone(), &last.captures);
                }
            }
        }
        Ok(result)
    }

    /// Collects split matches from index zero, excluding matches at the end of the text.
    pub(super) fn exec_split_fuel(&self, vm: &mut Vm, input: StringId) -> R<GlobalMatches> {
        if let Some(fast) = self.fast_ascii
            && fast.supports_capture_free()
            && let Some((len, ranges)) = vm.heap.strings.fast_ascii_bytes(input).map(|bytes| {
                let slice = bytes.as_bytes();
                (slice.len(), fast.find_all(slice))
            })
        {
            vm.charge_work(len.max(1) as u64)?;
            if let Some(last) = ranges.last() {
                super::legacy::record_match_only(vm, input, last.start, last.end);
                return Ok(GlobalMatches::Ranges(ranges));
            }
            return Ok(GlobalMatches::Empty);
        }
        if self.own.is_some() || !self.simple {
            let found = self.exec_all_fuel(vm, input)?;
            let size = vm.heap.strings.len(input);
            let tried = found.partition_point(|matched| matched.range.start < size);
            let kept = &found[..tried];
            if let Some(last) = kept.last() {
                super::legacy::record_plain(vm, input, last.range.clone(), &last.captures);
            }
            return Ok(if kept.is_empty() {
                GlobalMatches::Empty
            } else {
                GlobalMatches::Full(kept.to_vec())
            });
        }
        let mut guard = ScratchGuard::take();
        self.exec_split_regress_with_scratch(vm, input, guard.get_mut())
    }

    fn exec_split_regress_with_scratch(
        &self,
        vm: &mut Vm,
        input: StringId,
        scratch: &mut regress::MatchScratch,
    ) -> R<GlobalMatches> {
        let size = vm.heap.strings.len(input);
        const UNICODE: u16 = RegExpFlags::UNICODE | RegExpFlags::UNICODE_SETS;
        let unicode = self.regress.flags().0 & UNICODE != 0;
        let mut steps = Steps::of(vm);
        let result = with_view_fallible(&mut vm.heap, input, false, |text| {
            let Some(first) = self.regress.exec_view_into(text, 0, &mut steps, scratch) else {
                return GlobalMatches::Empty;
            };
            if first.start as u32 >= size {
                return GlobalMatches::Empty;
            }
            let mut from = first.end as u32;
            if first.is_empty() {
                from = text.after_empty(from, unicode);
            }
            if scratch.captures().is_empty() {
                let mut ranges = Vec::new();
                ranges.push(first.start as u32..first.end as u32);
                if let TextView::Ascii(ascii) = text {
                    let re = &self.regress.regex;
                    let bytes = ascii.as_bytes();
                    while from < size {
                        let Some(r) = steps.run(|budget| {
                            re.find_from_ascii_bytes_with_scratch(
                                bytes,
                                from as usize,
                                budget,
                                scratch,
                            )
                        }) else {
                            break;
                        };
                        if r.start as u32 >= size {
                            break;
                        }
                        from = r.end as u32;
                        if r.is_empty() {
                            from += 1;
                        }
                        ranges.push(r.start as u32..r.end as u32);
                    }
                } else {
                    while from < size {
                        let Some(r) = self.regress.exec_view_into(text, from, &mut steps, scratch)
                        else {
                            break;
                        };
                        if r.start as u32 >= size {
                            break;
                        }
                        from = r.end as u32;
                        if r.is_empty() {
                            from = text.after_empty(from, unicode);
                        }
                        ranges.push(r.start as u32..r.end as u32);
                    }
                }
                return GlobalMatches::Ranges(ranges);
            }
            let mut found = Vec::new();
            found.push(self.regress.build_from_scratch(first, scratch.captures()));
            while from < size {
                let Some(matched) = self.exec_view_with_scratch(text, from, &mut steps, scratch)
                else {
                    break;
                };
                if matched.range.start >= size {
                    break;
                }
                from = matched.range.end;
                if matched.range.is_empty() {
                    from = text.after_empty(from, unicode);
                }
                found.push(matched);
            }
            GlobalMatches::Full(found)
        })?;
        steps.charge(vm)?;
        match &result {
            GlobalMatches::Empty => {}
            GlobalMatches::Ranges(ranges) => {
                if let Some(last) = ranges.last() {
                    super::legacy::record_match_only(vm, input, last.start, last.end);
                }
            }
            GlobalMatches::Full(found) => {
                if let Some(last) = found.last() {
                    super::legacy::record_plain(vm, input, last.range.clone(), &last.captures);
                }
            }
        }
        Ok(result)
    }
}

fn collect_ranges(
    regress: &CompiledRegExp,
    text: TextView<'_>,
    mut from: u32,
    unicode: bool,
    steps: &mut Steps,
    scratch: &mut regress::MatchScratch,
    ranges: &mut Vec<Range<u32>>,
) {
    if let TextView::Ascii(ascii) = text {
        let re = &regress.regex;
        let bytes = ascii.as_bytes();
        let len = bytes.len();
        while (from as usize) <= len {
            let Some(r) = steps.run(|budget| {
                re.find_from_ascii_bytes_with_scratch(bytes, from as usize, budget, scratch)
            }) else {
                break;
            };
            from = r.end as u32;
            if r.is_empty() {
                from += 1;
            }
            ranges.push(r.start as u32..r.end as u32);
        }
        return;
    }
    while let Some(r) = regress.exec_view_into(text, from, steps, scratch) {
        from = r.end as u32;
        if r.is_empty() {
            from = text.after_empty(from, unicode);
        }
        ranges.push(r.start as u32..r.end as u32);
    }
}

type PatternKey = (u32, u16);

const ID_CACHE_LEN: usize = 256;

#[derive(Clone, Copy, Default)]
struct IdHit {
    heap_id: u64,
    gc_count: u64,
    source: u32,
    flags: u16,
    slot: u32,
    stamp: u32,
}

enum PatternText {
    Latin1(Box<[u8]>),
    Utf16(Box<[u16]>),
}

impl PatternText {
    fn len(&self) -> usize {
        match self {
            Self::Latin1(bytes) => bytes.len(),
            Self::Utf16(units) => units.len(),
        }
    }

    fn from_units(units: &[u16]) -> Self {
        if units.iter().all(|&unit| unit <= 0xFF) {
            Self::Latin1(units.iter().map(|&unit| unit as u8).collect())
        } else {
            Self::Utf16(units.into())
        }
    }
}

#[derive(Default)]
struct PatternCache {
    entries: Vec<Option<PatternEntry>>,
    slots: SmallMap<PatternKey, u32>,
    tick: u64,
    total_units: usize,
    last_slot: u32,
    scratch: regress::MatchScratch,
    id_hits: Option<Box<[IdHit; ID_CACHE_LEN]>>,
}

struct PatternEntry {
    pattern: PatternText,
    key: PatternKey,
    stamp: u32,
    used: u64,
    compiled: Rc<CompiledPattern>,
}

impl PatternCache {
    fn hit(&mut self, handle: CompiledHandle) -> Option<usize> {
        let slot = handle.slot as usize;
        let entry = self.entries.get_mut(slot)?.as_mut()?;
        if entry.stamp != handle.stamp {
            return None;
        }
        self.tick += 1;
        entry.used = self.tick;
        Some(slot)
    }

    fn resolve_cached(
        &mut self,
        vm: &mut Vm,
        data: &RegExpData,
        flags: RegExpFlags,
    ) -> Option<(usize, CompiledHandle, bool)> {
        let handle = data.compiled;
        if handle.stamp != 0
            && let Some(entry) = self
                .entries
                .get(handle.slot as usize)
                .and_then(Option::as_ref)
            && entry.stamp == handle.stamp
        {
            return Some((handle.slot as usize, handle, true));
        }
        let found = self.lookup_uncached(&mut vm.heap, data.source, flags)?;
        Some((found.slot as usize, found, false))
    }

    #[inline(never)]
    fn lookup_uncached(
        &mut self,
        heap: &mut Heap,
        source: StringId,
        flags: RegExpFlags,
    ) -> Option<CompiledHandle> {
        if let Some(found) = self.by_id(heap, source, flags) {
            return Some(found);
        }
        let key = (heap.strings.hash_of(source), flags.0);
        let found = self.by_source(heap, key, source)?;
        self.record_id(heap, source, flags, found);
        Some(found)
    }

    #[cfg(test)]
    fn by_handle(&mut self, handle: CompiledHandle) -> Option<Rc<CompiledPattern>> {
        self.hit(handle)
            .and_then(|slot| self.entries[slot].as_ref())
            .map(|entry| Rc::clone(&entry.compiled))
    }

    fn by_source(
        &self,
        heap: &mut Heap,
        key: PatternKey,
        source: StringId,
    ) -> Option<CompiledHandle> {
        let slot = *self.slots.get(&key)?;
        let entry = self.entries.get(slot as usize)?.as_ref()?;
        same_units(heap, source, &entry.pattern).then_some(CompiledHandle {
            slot,
            stamp: entry.stamp,
        })
    }

    fn by_id(&self, heap: &Heap, source: StringId, flags: RegExpFlags) -> Option<CompiledHandle> {
        let hits = self.id_hits.as_ref()?;
        let index = ((source.0.wrapping_mul(0x9E37_79B1)) ^ u32::from(flags.0)) as usize
            & (ID_CACHE_LEN - 1);
        let hit = &hits[index];
        if hit.source == source.0
            && hit.flags == flags.0
            && hit.heap_id == heap.id()
            && hit.gc_count == heap.gc_count()
            && hit.stamp != 0
            && self
                .entries
                .get(hit.slot as usize)
                .and_then(Option::as_ref)
                .is_some_and(|entry| entry.stamp == hit.stamp)
        {
            Some(CompiledHandle {
                slot: hit.slot,
                stamp: hit.stamp,
            })
        } else {
            None
        }
    }

    #[inline(never)]
    fn record_id(
        &mut self,
        heap: &Heap,
        source: StringId,
        flags: RegExpFlags,
        handle: CompiledHandle,
    ) {
        if handle.stamp == 0 {
            return;
        }
        let hits = self
            .id_hits
            .get_or_insert_with(|| Box::new([IdHit::default(); ID_CACHE_LEN]));
        let index = ((source.0.wrapping_mul(0x9E37_79B1)) ^ u32::from(flags.0)) as usize
            & (ID_CACHE_LEN - 1);
        hits[index] = IdHit {
            heap_id: heap.id(),
            gc_count: heap.gc_count(),
            source: source.0,
            flags: flags.0,
            slot: handle.slot,
            stamp: handle.stamp,
        };
    }

    fn evict_slot(&mut self, slot: usize) {
        if let Some(evicted) = self.entries[slot].take() {
            self.total_units = self.total_units.saturating_sub(evicted.pattern.len());
            if self.slots.get(&evicted.key) == Some(&(slot as u32)) {
                self.slots.remove(&evicted.key);
            }
        }
    }

    fn oldest_slot(&self) -> Option<usize> {
        self.entries
            .iter()
            .enumerate()
            .filter_map(|(slot, entry)| entry.as_ref().map(|e| (slot, e.used)))
            .min_by_key(|&(_, used)| used)
            .map(|(slot, _)| slot)
    }

    fn insert(
        &mut self,
        key: PatternKey,
        pattern: &[u16],
        compiled: Rc<CompiledPattern>,
    ) -> CompiledHandle {
        if pattern.len() > PATTERN_CACHE_MAX_UNITS {
            return CompiledHandle::default();
        }
        while self.total_units + pattern.len() > PATTERN_CACHE_MAX_UNITS {
            let Some(slot) = self.oldest_slot() else {
                break;
            };
            self.evict_slot(slot);
        }
        self.tick += 1;
        let stamp = NEXT_STAMP.fetch_add(1, Ordering::Relaxed);
        let entry = PatternEntry {
            pattern: PatternText::from_units(pattern),
            key,
            stamp,
            used: self.tick,
            compiled,
        };
        let slot = self.place(entry);
        self.slots.insert(key, slot);
        CompiledHandle { slot, stamp }
    }

    fn place(&mut self, entry: PatternEntry) -> u32 {
        let units = entry.pattern.len();
        if let Some(slot) = self.entries.iter().position(Option::is_none) {
            self.entries[slot] = Some(entry);
            self.total_units += units;
            return slot as u32;
        }
        if self.entries.len() < PATTERN_CACHE_CAPACITY {
            self.entries.push(Some(entry));
            self.total_units += units;
            return self.entries.len() as u32 - 1;
        }
        let slot = self.oldest_slot().unwrap_or(0);
        self.evict_slot(slot);
        self.entries[slot] = Some(entry);
        self.total_units += units;
        slot as u32
    }
}

fn same_units(heap: &mut Heap, id: StringId, pattern: &PatternText) -> bool {
    if let Ok(Some(bytes)) = heap.strings.try_as_latin1(id) {
        return match pattern {
            PatternText::Latin1(stored) => bytes == &**stored,
            PatternText::Utf16(units) => {
                units.len() == bytes.len()
                    && bytes
                        .iter()
                        .zip(units.iter())
                        .all(|(&byte, &unit)| u16::from(byte) == unit)
            }
        };
    }
    let mut cursor = ChunkCursor::new(&heap.strings, id, 0, heap.strings.len(id));
    match pattern {
        PatternText::Latin1(stored) => {
            stored
                .iter()
                .all(|&byte| cursor.next_unit() == Some(u16::from(byte)))
                && cursor.next_unit().is_none()
        }
        PatternText::Utf16(units) => {
            units.iter().all(|&unit| cursor.next_unit() == Some(unit))
                && cursor.next_unit().is_none()
        }
    }
}

#[cfg(test)]
fn find_or_compile(
    vm: &mut Vm,
    source: StringId,
    flags: RegExpFlags,
) -> R<(CompiledHandle, Rc<CompiledPattern>)> {
    PATTERN_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some(handle) = cache.lookup_uncached(&mut vm.heap, source, flags)
            && let Some(compiled) = cache.by_handle(handle)
        {
            return Ok((handle, compiled));
        }
        let key = (vm.heap.strings.try_hash_of(source)?, flags.0);
        let units = vm.heap.strings.try_code_units(source)?;
        vm.charge_work(units.len() as u64)?;
        let compiled = Rc::new(compile_variants(&units, flags)?);
        let handle = cache.insert(key, &units, Rc::clone(&compiled));
        cache.record_id(&vm.heap, source, flags, handle);
        Ok((handle, compiled))
    })
}

/// Compiles a pattern that belongs to no object yet, caching by pattern and flags. Constructors
/// use it to report syntax errors before they allocate anything.
#[cfg(test)]
pub fn compile(vm: &mut Vm, source: StringId, flags: RegExpFlags) -> R<Rc<CompiledPattern>> {
    Ok(find_or_compile(vm, source, flags)?.1)
}

pub(super) fn compile_handle(
    vm: &mut Vm,
    source: StringId,
    flags: RegExpFlags,
) -> R<CompiledHandle> {
    PATTERN_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some(handle) = cache.lookup_uncached(&mut vm.heap, source, flags) {
            let _ = cache.hit(handle);
            return Ok(handle);
        }
        let key = (vm.heap.strings.try_hash_of(source)?, flags.0);
        let units = vm.heap.strings.try_code_units(source)?;
        vm.charge_work(units.len() as u64)?;
        let compiled = Rc::new(compile_variants(&units, flags)?);
        let handle = cache.insert(key, &units, compiled);
        cache.record_id(&vm.heap, source, flags, handle);
        Ok(handle)
    })
}

#[inline(never)]
pub(super) fn lookup_handle_u64(vm: &mut Vm, source: StringId, flags: RegExpFlags) -> u64 {
    PATTERN_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let Some(handle) = cache.lookup_uncached(&mut vm.heap, source, flags) else {
            return 0;
        };
        u64::from(handle.slot) | (u64::from(handle.stamp) << 32)
    })
}

fn remember_handle(vm: &mut Vm, regexp: ObjectId, handle: CompiledHandle) {
    if let Some(second) = vm.heap.cells.get_mut(regexp.raw() as usize + 1) {
        second[0] = (second[0] & 0xFFFF_FFFF) | (u64::from(handle.stamp) << 32);
        second[1] = (second[1] & 0x0000_FFFF_FFFF_FFFF) | (u64::from(handle.slot as u16) << 48);
    }
}

/// Borrows the cached pattern of `regexp` for `run` without cloning `Rc`, skipping the
/// handle check on fresh literals; `run` must not call JS or re-enter `PATTERN_CACHE`.
pub(super) fn with_compiled<T>(
    vm: &mut Vm,
    regexp: ObjectId,
    data: &RegExpData,
    flags: RegExpFlags,
    run: impl FnOnce(&mut Vm, &CompiledPattern) -> R<T>,
) -> R<T> {
    let mut handle = data.compiled;
    let mut cached = handle.stamp != 0;
    let mut source_hash = 0u32;
    let mut hash_error = None;
    let hit = PATTERN_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cached
            && let Some(slot) = cache.hit(handle)
            && let Some(entry) = &cache.entries[slot]
        {
            return Ok(run(vm, &entry.compiled));
        }
        cached = false;
        if let Some(found) = cache.lookup_uncached(&mut vm.heap, data.source, flags)
            && let Some(slot) = cache.hit(found)
            && let Some(entry) = &cache.entries[slot]
        {
            handle = found;
            return Ok(run(vm, &entry.compiled));
        }
        match vm.heap.strings.try_hash_of(data.source) {
            Ok(hash) => source_hash = hash,
            Err(error) => hash_error = Some(error),
        }
        Err(run)
    });
    let run = match hit {
        Ok(outcome) => {
            if !cached {
                remember_handle(vm, regexp, handle);
            }
            return outcome;
        }
        Err(run) => run,
    };
    if let Some(error) = hash_error {
        return Err(error);
    }
    let units = vm.heap.strings.try_code_units(data.source)?;
    vm.charge_work(units.len() as u64)?;
    let compiled = Rc::new(compile_variants(&units, flags)?);
    let handle = PATTERN_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let handle = cache.insert((source_hash, flags.0), &units, Rc::clone(&compiled));
        cache.record_id(&vm.heap, data.source, flags, handle);
        handle
    });
    remember_handle(vm, regexp, handle);
    run(vm, &compiled)
}

/// Borrows an already-cached compiled pattern without compiling or charging work on a miss.
/// Keeps direct fast paths side-effect-free when a pattern has not been compiled yet.
pub(super) fn with_cached_compiled<T>(
    vm: &mut Vm,
    regexp: ObjectId,
    data: &RegExpData,
    flags: RegExpFlags,
    run: impl FnOnce(&mut Vm, &CompiledPattern) -> Option<T>,
) -> Option<T> {
    let mut handle = data.compiled;
    let mut cached = handle.stamp != 0;
    let outcome = PATTERN_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cached
            && let Some(slot) = cache.hit(handle)
            && let Some(entry) = &cache.entries[slot]
        {
            return run(vm, &entry.compiled);
        }
        cached = false;
        if let Some(found) = cache.lookup_uncached(&mut vm.heap, data.source, flags)
            && let Some(slot) = cache.hit(found)
            && let Some(entry) = &cache.entries[slot]
        {
            handle = found;
            return run(vm, &entry.compiled);
        }
        None
    });
    if !cached && outcome.is_some() {
        remember_handle(vm, regexp, handle);
    }
    outcome
}

/// Runs a simple match using the pattern cache's reusable scratch in one TLS borrow.
/// Returns `Ok(None)` when the pattern needs compilation, has named groups, `d`, or own engine.
pub(super) fn exec_simple_cached<T>(
    vm: &mut Vm,
    regexp: ObjectId,
    data: &RegExpData,
    flags: RegExpFlags,
    input: StringId,
    start: u32,
    on_result: impl FnOnce(&mut Vm, Option<Range<usize>>, &[Option<Range<usize>>]) -> R<T>,
) -> R<Option<T>> {
    let mut resolved: Option<CompiledHandle> = None;
    let outcome = PATTERN_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let Some((slot, handle, was_cached)) = cache.resolve_cached(vm, data, flags) else {
            return Ok(None);
        };
        if !was_cached {
            resolved = Some(handle);
        }
        if cache.last_slot != slot as u32 {
            cache.tick += 1;
            cache.last_slot = slot as u32;
            let tick = cache.tick;
            if let Some(entry) = cache.entries[slot].as_mut() {
                entry.used = tick;
            }
        }
        let PatternCache {
            entries, scratch, ..
        } = &mut *cache;
        let Some(entry) = entries[slot].as_ref() else {
            return Ok(None);
        };
        let compiled = &entry.compiled;
        if compiled.own.is_some() || compiled.has_named_groups || compiled.regress.has_indices() {
            return Ok(None);
        }
        let mut steps = Steps::of(vm);
        let range = with_view_fallible(&mut vm.heap, input, false, |text| {
            compiled
                .regress
                .exec_view_into(text, start, &mut steps, scratch)
        })?;
        steps.charge(vm)?;
        let value = on_result(vm, range, scratch.captures())?;
        if scratch.captures().len() > 128 {
            *scratch = regress::MatchScratch::default();
        }
        Ok(Some(value))
    })?;
    if let Some(handle) = resolved {
        remember_handle(vm, regexp, handle);
    }
    Ok(outcome)
}

/// Runs a simple split using the pattern cache's reusable scratch in one TLS borrow.
/// Returns `Ok(None)` when the pattern is uncached or not simple.
pub(super) fn exec_split_cached(
    vm: &mut Vm,
    regexp: ObjectId,
    data: &RegExpData,
    flags: RegExpFlags,
    input: StringId,
) -> R<Option<GlobalMatches>> {
    let mut resolved: Option<CompiledHandle> = None;
    let outcome = PATTERN_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let Some((slot, handle, was_cached)) = cache.resolve_cached(vm, data, flags) else {
            return Ok(None);
        };
        if !was_cached {
            resolved = Some(handle);
        }
        if cache.last_slot != slot as u32 {
            cache.tick += 1;
            cache.last_slot = slot as u32;
            let tick = cache.tick;
            if let Some(entry) = cache.entries[slot].as_mut() {
                entry.used = tick;
            }
        }
        let PatternCache {
            entries, scratch, ..
        } = &mut *cache;
        let Some(entry) = entries[slot].as_ref() else {
            return Ok(None);
        };
        let compiled = &entry.compiled;
        if !compiled.simple {
            return Ok(None);
        }
        let result = if let Some(fast) = compiled.fast_ascii
            && fast.supports_capture_free()
            && let Some((len, ranges)) = vm.heap.strings.fast_ascii_bytes(input).map(|bytes| {
                let slice = bytes.as_bytes();
                (slice.len(), fast.find_all(slice))
            }) {
            vm.charge_work(len.max(1) as u64)?;
            if let Some(last) = ranges.last() {
                super::legacy::record_match_only(vm, input, last.start, last.end);
                GlobalMatches::Ranges(ranges)
            } else {
                GlobalMatches::Empty
            }
        } else {
            compiled.exec_split_regress_with_scratch(vm, input, scratch)?
        };
        if scratch.captures().len() > 128 {
            *scratch = regress::MatchScratch::default();
        }
        Ok(Some(result))
    })?;
    if let Some(handle) = resolved {
        remember_handle(vm, regexp, handle);
    }
    Ok(outcome)
}

/// Lends a cached simple `CompiledPattern` and `MatchScratch` in one TLS borrow.
/// Returns `None` when the pattern is uncached, evicted, or uses non-simple features.
pub(super) fn with_cached_simple<T>(
    heap: &mut Heap,
    compiled: CompiledHandle,
    source: StringId,
    flags: RegExpFlags,
    run: impl FnOnce(&Heap, &CompiledPattern, &mut regress::MatchScratch) -> T,
) -> Option<T> {
    PATTERN_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let slot = if compiled.stamp != 0
            && cache
                .entries
                .get(compiled.slot as usize)
                .and_then(Option::as_ref)
                .is_some_and(|entry| entry.stamp == compiled.stamp)
        {
            compiled.slot as usize
        } else {
            cache.lookup_uncached(heap, source, flags)?.slot as usize
        };
        let entry_count = cache.entries.len();
        let PatternCache {
            entries,
            tick,
            total_units,
            last_slot,
            scratch,
            ..
        } = &mut *cache;
        let entry = entries[slot].as_mut()?;
        if !entry.compiled.simple {
            return None;
        }
        if (entry_count >= PATTERN_CACHE_CAPACITY / 2
            || *total_units >= PATTERN_CACHE_MAX_UNITS / 2)
            && *last_slot != slot as u32
        {
            *tick += 1;
            *last_slot = slot as u32;
            entry.used = *tick;
        }
        let out = run(heap, &entry.compiled, scratch);
        if scratch.captures().len() > 128 {
            *scratch = regress::MatchScratch::default();
        }
        Some(out)
    })
}

pub(super) const ASCII_NO_MATCH: u64 = u64::MAX;
pub(super) const ASCII_FALLBACK: u64 = u64::MAX - 1;
pub(super) const ASCII_HANDLE_MISS: u64 = u64::MAX - 2;
pub(super) const ASCII_EXHAUSTED: u64 = u64::MAX - 3;
pub(super) const ASCII_NOT_ASCII: u64 = u64::MAX - 4;
pub(super) const ASCII_HAS_CAPTURES: u64 = 1u64 << 63;

/// Runs capture-free fast ASCII classes out of line so non-fast patterns in
/// `exec_ascii_cached` keep zero stack stores and no scratch-reset frame.
#[inline(never)]
fn exec_fast_ascii_cached(
    fast: &FastAsciiClass,
    bytes: &[u8],
    start: u32,
    fuel: &mut u64,
    rem: &mut u64,
) -> u64 {
    let from = start as usize;
    let scanned = bytes.len().saturating_sub(from);
    let (fuel_val, rem_val) = (*fuel, *rem);
    if fuel_val != u64::MAX
        && !crate::vm::apply_regex_fuel(fuel, rem, fuel_val, rem_val, scanned.max(1) as u64)
    {
        return ASCII_EXHAUSTED;
    }
    let Some(range) = fast.find_first(bytes, from) else {
        return ASCII_NO_MATCH;
    };
    (range.start as u64) | ((range.end as u64) << 32)
}

/// Runs a cached simple ASCII match and charges regex fuel inline when bounded.
/// Returns a packed range or an `ASCII_*` sentinel, leaving fuel untouched on exhaustion.
#[inline(never)]
pub(super) fn exec_ascii_cached(
    handle_u64: u64,
    text: AsciiSlice<'_>,
    start: u32,
    fuel: &mut u64,
    rem: &mut u64,
) -> u64 {
    let slot = handle_u64 as u32 as usize;
    let stamp = (handle_u64 >> 32) as u32;
    PATTERN_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let PatternCache {
            entries,
            tick,
            total_units,
            last_slot,
            scratch,
            ..
        } = &mut *cache;
        let entry_count = entries.len();
        let Some(Some(entry)) = entries.get_mut(slot) else {
            return ASCII_HANDLE_MISS;
        };
        if entry.stamp != stamp {
            return ASCII_HANDLE_MISS;
        }
        if !entry.compiled.simple {
            return ASCII_FALLBACK;
        }
        if (entry_count >= PATTERN_CACHE_CAPACITY / 2
            || *total_units >= PATTERN_CACHE_MAX_UNITS / 2)
            && *last_slot != slot as u32
        {
            *tick += 1;
            *last_slot = slot as u32;
            entry.used = *tick;
        }
        if let Some(fast) = entry.compiled.fast_ascii_ref()
            && fast.supports_capture_free()
        {
            return exec_fast_ascii_cached(fast, text.as_bytes(), start, fuel, rem);
        }
        let (fuel_val, rem_val) = (*fuel, *rem);
        let limit = crate::vm::regex_budget_of(fuel_val, rem_val);
        let (found, used, exhausted) = entry
            .compiled
            .regress
            .regex
            .find_from_ascii_bytes_with_scratch(text.as_bytes(), start as usize, limit, scratch);
        #[cfg(test)]
        crate::builtins::regexp_cache::add_steps_spent(used);
        if fuel_val != u64::MAX
            && (exhausted || !crate::vm::apply_regex_fuel(fuel, rem, fuel_val, rem_val, used))
        {
            return ASCII_EXHAUSTED;
        }
        let Some(range) = found else {
            return ASCII_NO_MATCH;
        };
        let packed = (range.start as u64) | ((range.end as u64) << 32);
        if scratch.captures().is_empty() {
            packed
        } else {
            packed | ASCII_HAS_CAPTURES
        }
    })
}

/// Runs `exec`/`test` for a cached simple ASCII pattern in one `PATTERN_CACHE` borrow.
#[allow(clippy::too_many_arguments)]
pub(super) fn exec_ascii_shortcut(
    vm: &mut Vm,
    handle_u64: u64,
    id: ObjectId,
    raw_li: Value,
    input: StringId,
    start: u32,
    tracked: bool,
    is_test: bool,
    intrinsic_proto: bool,
) -> u64 {
    let slot = handle_u64 as u32 as usize;
    let stamp = (handle_u64 >> 32) as u32;
    PATTERN_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let PatternCache {
            entries,
            tick,
            total_units,
            last_slot,
            scratch,
            ..
        } = &mut *cache;
        let entry_count = entries.len();
        let Some(Some(entry)) = entries.get_mut(slot) else {
            return ASCII_HANDLE_MISS;
        };
        if entry.stamp != stamp {
            return ASCII_HANDLE_MISS;
        }
        if !entry.compiled.simple {
            return ASCII_FALLBACK;
        }
        if (entry_count >= PATTERN_CACHE_CAPACITY / 2
            || *total_units >= PATTERN_CACHE_MAX_UNITS / 2)
            && *last_slot != slot as u32
        {
            *tick += 1;
            *last_slot = slot as u32;
            entry.used = *tick;
        }
        let Some(text) = vm.heap.strings.fast_ascii_bytes(input) else {
            return ASCII_NOT_ASCII;
        };
        let bytes = text.as_bytes();
        let input_len = bytes.len() as u32;
        if start > input_len {
            if tracked {
                super::plain::store_inline_li(vm, id, raw_li, 0);
            }
            return if is_test {
                Value::FALSE.to_bits()
            } else {
                Value::NULL.to_bits()
            };
        }
        if let Some(fast) = entry.compiled.fast_ascii_ref()
            && fast.supports_capture_free()
        {
            let scanned = bytes.len().saturating_sub(start as usize);
            let (fuel_val, rem_val) = (vm.fuel, vm.regex_work_remainder);
            if fuel_val != u64::MAX
                && !crate::vm::apply_regex_fuel(
                    &mut vm.fuel,
                    &mut vm.regex_work_remainder,
                    fuel_val,
                    rem_val,
                    scanned.max(1) as u64,
                )
            {
                return ASCII_EXHAUSTED;
            }
            let Some(range) = fast.find_first(bytes, start as usize) else {
                if tracked {
                    super::plain::store_inline_li(vm, id, raw_li, 0);
                }
                return if is_test {
                    Value::FALSE.to_bits()
                } else {
                    Value::NULL.to_bits()
                };
            };
            let single_raw = if range.start == range.end {
                StringId::EMPTY.0
            } else if range.end == range.start + 1 {
                u32::from(bytes[range.start as usize]) + 1
            } else if range.start == 0 && range.end == input_len {
                input.0
            } else {
                super::fast_exec::NO_SINGLE
            };
            if tracked {
                super::plain::store_inline_li(vm, id, raw_li, range.end);
            }
            if is_test {
                super::legacy::record_match_only(vm, input, range.start, range.end);
                return Value::TRUE.to_bits();
            }
            if intrinsic_proto {
                super::legacy::record_match_only(vm, input, range.start, range.end);
            }
            let packed = u64::from(range.start) | (u64::from(range.end) << 32);
            return super::fast_exec::build_match_array_0(vm, input, packed, single_raw).to_bits();
        }
        let (fuel_val, rem_val) = (vm.fuel, vm.regex_work_remainder);
        let limit = crate::vm::regex_budget_of(fuel_val, rem_val);
        let (found, used, exhausted) = entry
            .compiled
            .regress
            .regex
            .find_from_ascii_bytes_with_scratch(bytes, start as usize, limit, scratch);
        #[cfg(test)]
        crate::builtins::regexp_cache::add_steps_spent(used);
        if fuel_val != u64::MAX
            && (exhausted
                || !crate::vm::apply_regex_fuel(
                    &mut vm.fuel,
                    &mut vm.regex_work_remainder,
                    fuel_val,
                    rem_val,
                    used,
                ))
        {
            return ASCII_EXHAUSTED;
        }
        let Some(range) = found else {
            if tracked {
                super::plain::store_inline_li(vm, id, raw_li, 0);
            }
            return if is_test {
                Value::FALSE.to_bits()
            } else {
                Value::NULL.to_bits()
            };
        };
        let mut single_raw = super::fast_exec::NO_SINGLE;
        if !is_test && scratch.captures().is_empty() {
            single_raw = if range.start == range.end {
                StringId::EMPTY.0
            } else if range.end == range.start + 1 {
                u32::from(bytes[range.start]) + 1
            } else if range.start == 0 && range.end == bytes.len() {
                input.0
            } else {
                super::fast_exec::NO_SINGLE
            };
        }
        let packed = (range.start as u64) | ((range.end as u64) << 32);
        if tracked {
            super::plain::store_inline_li(vm, id, raw_li, range.end as u32);
        }
        if scratch.captures().is_empty() {
            if is_test {
                super::legacy::record_match_only(vm, input, range.start as u32, range.end as u32);
                return Value::TRUE.to_bits();
            }
            if intrinsic_proto {
                super::legacy::record_match_only(vm, input, range.start as u32, range.end as u32);
            }
            return super::fast_exec::build_match_array_0(vm, input, packed, single_raw).to_bits();
        }
        let out = if is_test {
            super::legacy::record_scratch(vm, input, &range, scratch.captures());
            Value::TRUE
        } else {
            if intrinsic_proto {
                super::legacy::record_scratch(vm, input, &range, scratch.captures());
            }
            super::fast_exec::build_ascii_match_array(
                vm,
                input,
                input_len,
                packed,
                scratch.captures(),
            )
        };
        if scratch.captures().len() > 128 {
            *scratch = regress::MatchScratch::default();
        }
        out.to_bits()
    })
}

/// Resolves an uncached or evicted pattern handle in `PATTERN_CACHE` and remembers it on
/// `regexp`. Returns `0` when the pattern is not yet compiled in the cache.
#[inline(never)]
pub(super) fn resolve_handle(vm: &mut Vm, regexp: ObjectId, flags: RegExpFlags) -> u64 {
    let data = vm.heap.header(regexp).regexp_data();
    let resolved = PATTERN_CACHE.with(|cell| {
        cell.borrow_mut()
            .resolve_cached(vm, &data, flags)
            .map(|(_, handle, was_cached)| (handle, was_cached))
    });
    let Some((handle, was_cached)) = resolved else {
        return 0;
    };
    if !was_cached {
        remember_handle(vm, regexp, handle);
    }
    u64::from(handle.slot) | (u64::from(handle.stamp) << 32)
}

/// Lends the capture slice populated by the immediately preceding ASCII match hit.
/// Resets oversized scratch buffers before dropping the thread-local borrow.
pub(super) fn with_last_captures<T>(run: impl FnOnce(&[Option<Range<usize>>]) -> T) -> T {
    PATTERN_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let value = run(cache.scratch.captures());
        if cache.scratch.captures().len() > 128 {
            cache.scratch = regress::MatchScratch::default();
        }
        value
    })
}

fn has_possible_named_group(units: &[u16]) -> bool {
    units
        .windows(3)
        .any(|w| w == [u16::from(b'('), u16::from(b'?'), u16::from(b'<')])
}

#[optimize(size)]
fn compile_variants(units: &[u16], flags: RegExpFlags) -> R<CompiledPattern> {
    if !has_possible_named_group(units) {
        let regress = CompiledRegExp::compile_with(units, flags, Vec::new())?;
        let simple = !regress.has_indices();
        return Ok(CompiledPattern {
            regress,
            own: None,
            has_named_groups: false,
            simple,
            fast_ascii: FastAsciiClass::from_pattern(units, flags),
        });
    }
    let scan = scan_pattern(units, flags.0 & RegExpFlags::UNICODE_SETS != 0);
    let duplicate = has_duplicate_backref(&scan);
    let has_named_groups = !scan.named.is_empty();
    let rewritten = rewrite_named_group_astral(units, flags, has_named_groups);
    let source = rewritten.as_deref().unwrap_or(units);
    let regress = CompiledRegExp::compile_with(source, flags, scan.named)?;
    let own = if duplicate {
        OwnRegex::compile(units, flags)?
    } else {
        None
    };
    let simple = own.is_none() && !has_named_groups && !regress.has_indices();
    Ok(CompiledPattern {
        regress,
        own,
        has_named_groups,
        simple,
        fast_ascii: None,
    })
}

fn is_high_surrogate(unit: u16) -> bool {
    (0xD800..=0xDBFF).contains(&unit)
}

fn is_low_surrogate(unit: u16) -> bool {
    (0xDC00..=0xDFFF).contains(&unit)
}

fn push_name_escape(out: &mut Vec<u16>, unit: u16) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.extend_from_slice(&[u16::from(b'\\'), u16::from(b'u')]);
    for shift in (0..4u32).rev() {
        let nibble = ((u32::from(unit) >> (shift * 4)) & 0xF) as usize;
        out.push(u16::from(HEX[nibble]));
    }
}

#[optimize(size)]
fn rewrite_name(units: &[u16], start: usize, out: &mut Vec<u16>) -> (usize, bool) {
    let mut index = start;
    let mut changed = false;
    while index < units.len() {
        let unit = units[index];
        index += 1;
        if unit == u16::from(b'>') {
            out.push(unit);
            return (index, changed);
        }
        if unit == u16::from(b'\\') {
            out.push(unit);
            if let Some(&next) = units.get(index) {
                out.push(next);
                index += 1;
            }
            continue;
        }
        if is_high_surrogate(unit)
            && let Some(&low) = units.get(index)
            && is_low_surrogate(low)
        {
            push_name_escape(out, unit);
            push_name_escape(out, low);
            index += 1;
            changed = true;
            continue;
        }
        out.push(unit);
    }
    (index, changed)
}

#[optimize(size)]
fn rewrite_named_group_astral(
    units: &[u16],
    flags: RegExpFlags,
    has_named: bool,
) -> Option<Vec<u16>> {
    if !has_named {
        return None;
    }
    if flags.0 & (RegExpFlags::UNICODE | RegExpFlags::UNICODE_SETS) != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(units.len());
    let mut index = 0usize;
    let mut changed = false;
    let mut class_depth = 0u32;
    while index < units.len() {
        let unit = units[index];
        if unit == u16::from(b'\\') {
            if class_depth == 0
                && has_named
                && units.get(index + 1) == Some(&u16::from(b'k'))
                && units.get(index + 2) == Some(&u16::from(b'<'))
            {
                out.extend_from_slice(&units[index..index + 3]);
                let (next, name_changed) = rewrite_name(units, index + 3, &mut out);
                changed |= name_changed;
                index = next;
                continue;
            }
            out.push(unit);
            index += 1;
            if let Some(&next) = units.get(index) {
                out.push(next);
                index += 1;
            }
            continue;
        }
        if class_depth > 0 {
            if unit == u16::from(b']') {
                class_depth -= 1;
            }
            out.push(unit);
            index += 1;
            continue;
        }
        if unit == u16::from(b'[') {
            class_depth = 1;
            out.push(unit);
            index += 1;
            continue;
        }
        if is_named_group_open(units, index) {
            out.extend_from_slice(&units[index..index + 3]);
            let (next, name_changed) = rewrite_name(units, index + 3, &mut out);
            changed |= name_changed;
            index = next;
            continue;
        }
        out.push(unit);
        index += 1;
    }
    changed.then_some(out)
}

#[optimize(size)]
fn has_duplicate_backref(scan: &PatternScan) -> bool {
    let mut names: SmallMap<&str, usize> = SmallMap::default();
    for (name, _) in &scan.named {
        *names.entry(name.as_ref()).or_default() += 1;
    }
    scan.backrefs
        .iter()
        .any(|name| names.get(name.as_str()).is_some_and(|&count| count > 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn compiled() -> Rc<CompiledPattern> {
        Rc::new(compile_variants(&[u16::from(b'a')], RegExpFlags(0)).expect("compile"))
    }

    #[test]
    fn cache_keeps_long_patterns_and_bounds_total_units() {
        let compiled = compiled();
        let mut cache = PatternCache::default();

        let pattern = vec![u16::from(b'a'); 4096];
        let handle = cache.insert((1, 0), &pattern, Rc::clone(&compiled));
        assert_ne!(handle.stamp, 0);
        assert!(cache.hit(handle).is_some());
        assert_eq!(cache.total_units, 4096);

        let huge = vec![u16::from(b'a'); PATTERN_CACHE_MAX_UNITS + 1];
        let too_long = cache.insert((2, 0), &huge, Rc::clone(&compiled));
        assert_eq!(too_long.stamp, 0);
        assert!(cache.hit(handle).is_some());
        assert_eq!(cache.total_units, 4096);

        let large = vec![u16::from(b'a'); 400_000];
        let h10 = cache.insert((10, 0), &large, Rc::clone(&compiled));
        let h11 = cache.insert((11, 0), &large, Rc::clone(&compiled));
        assert_eq!(cache.total_units, 804_096);

        let h12 = cache.insert((12, 0), &large, Rc::clone(&compiled));
        assert_eq!(cache.total_units, 800_000);
        assert!(cache.hit(handle).is_none());
        assert!(cache.hit(h10).is_none());
        assert!(cache.hit(h11).is_some());
        assert!(cache.hit(h12).is_some());

        let tiny = [u16::from(b'a')];
        for i in 0..1030u32 {
            cache.insert((100 + i, 0), &tiny, Rc::clone(&compiled));
        }
        assert_eq!(cache.entries.len(), PATTERN_CACHE_CAPACITY);
        assert_eq!(cache.total_units, PATTERN_CACHE_CAPACITY);
    }
}
