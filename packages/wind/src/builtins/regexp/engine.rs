// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! RegExp compilation with duplicate named capture group backreferences.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::super::R;
use super::super::regexp_cache::{CompiledRegExp, RegExpMatch, ScratchGuard, Steps};
use super::backtrack::OwnRegex;
use crate::heap::{CompiledHandle, Heap, RegExpData};
use crate::parser::RegExpFlags;
use crate::string::TextView;
use crate::value::{ObjectId, StringId};
use crate::vm::Vm;

const PATTERN_CACHE_CAPACITY: usize = 1024;
/// Total UTF-16 code units held across all entries in the thread-local pattern cache,
/// bounding retained regex memory while keeping real-world long patterns cached.
const PATTERN_CACHE_MAX_UNITS: usize = 1 << 20;

/// The matches of one operation. Most texts are short and have only a few, which then need no
/// memory of their own.
pub(super) type Matches = SmallVec<[RegExpMatch; 4]>;

static NEXT_STAMP: AtomicU32 = AtomicU32::new(1);

thread_local! {
    static PATTERN_CACHE: RefCell<PatternCache> = RefCell::new(PatternCache::default());
}

/// A compiled pattern, with a backtracking override for duplicate named backrefs.
#[derive(Debug)]
pub struct CompiledPattern {
    regress: CompiledRegExp,
    own: Option<OwnRegex>,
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
        let strings = &mut vm.heap.strings;
        let matched = strings.with_view(input, self.needs_units(), |text| {
            self.exec_view_with_scratch(text, start, &mut steps, scratch)
        });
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
        let range = vm.heap.strings.with_view(input, false, |text| {
            self.regress
                .exec_view_into(text, start, &mut steps, guard.get_mut())
        });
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
        if self.own.is_some()
            || !self.regress.named_groups().is_empty()
            || self.regress.has_indices()
        {
            return Ok(SimpleExec::Complex(
                self.exec_heap_fuel_with_scratch(vm, input, start, scratch)?,
            ));
        }
        let mut steps = Steps::of(vm);
        let range = vm.heap.strings.with_view(input, false, |text| {
            self.regress
                .exec_view_into(text, start, &mut steps, scratch)
        });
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
        let strings = &mut vm.heap.strings;
        let found = strings.with_view(input, self.needs_units(), |text| {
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
        });
        steps.charge(vm)?;
        Ok(found)
    }
}

type PatternKey = (u32, u16);

#[derive(Default)]
struct PatternCache {
    entries: Vec<Option<PatternEntry>>,
    slots: FxHashMap<PatternKey, u32>,
    tick: u64,
    total_units: usize,
    last_slot: u32,
    scratch: regress::MatchScratch,
}

struct PatternEntry {
    pattern: Box<[u16]>,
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
        let key = (vm.heap.strings.hash_of(data.source), flags.0);
        let found = self.by_source(&mut vm.heap, key, data.source)?;
        Some((found.slot as usize, found, false))
    }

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
            pattern: pattern.into(),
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

fn same_units(heap: &mut Heap, id: StringId, units: &[u16]) -> bool {
    match heap.strings.as_latin1(id) {
        Some(bytes) => bytes
            .iter()
            .map(|&byte| u16::from(byte))
            .eq(units.iter().copied()),
        None => heap.strings.code_units(id) == units,
    }
}

fn find_or_compile(
    vm: &mut Vm,
    source: StringId,
    flags: RegExpFlags,
) -> R<(CompiledHandle, Rc<CompiledPattern>)> {
    let key = (vm.heap.strings.hash_of(source), flags.0);
    PATTERN_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some(handle) = cache.by_source(&mut vm.heap, key, source)
            && let Some(compiled) = cache.by_handle(handle)
        {
            return Ok((handle, compiled));
        }
        let units = vm.heap.strings.code_units(source);
        vm.charge_work(units.len() as u64)?;
        let compiled = Rc::new(compile_variants(&units, flags)?);
        let handle = cache.insert(key, &units, Rc::clone(&compiled));
        Ok((handle, compiled))
    })
}

/// Compiles a pattern that belongs to no object yet, caching by pattern and flags. Constructors
/// use it to report syntax errors before they allocate anything.
pub fn compile(vm: &mut Vm, source: StringId, flags: RegExpFlags) -> R<Rc<CompiledPattern>> {
    Ok(find_or_compile(vm, source, flags)?.1)
}

fn remember_handle(vm: &mut Vm, regexp: ObjectId, handle: CompiledHandle) {
    let raw = vm.heap.header(regexp).payload as u32;
    if let Some(mut data) = vm.heap.regexps.get_raw_mut(raw) {
        data.compiled = handle;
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
    let hit = PATTERN_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if cached
            && let Some(slot) = cache.hit(handle)
            && let Some(entry) = &cache.entries[slot]
        {
            return Ok(run(vm, &entry.compiled));
        }
        cached = false;
        source_hash = vm.heap.strings.hash_of(data.source);
        let key = (source_hash, flags.0);
        if let Some(found) = cache.by_source(&mut vm.heap, key, data.source)
            && let Some(slot) = cache.hit(found)
            && let Some(entry) = &cache.entries[slot]
        {
            handle = found;
            return Ok(run(vm, &entry.compiled));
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
    let units = vm.heap.strings.code_units(data.source);
    vm.charge_work(units.len() as u64)?;
    let compiled = Rc::new(compile_variants(&units, flags)?);
    let handle = PATTERN_CACHE.with(|cell| {
        cell.borrow_mut()
            .insert((source_hash, flags.0), &units, Rc::clone(&compiled))
    });
    remember_handle(vm, regexp, handle);
    run(vm, &compiled)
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
        if compiled.own.is_some()
            || !compiled.regress.named_groups().is_empty()
            || compiled.regress.has_indices()
        {
            return Ok(None);
        }
        let mut steps = Steps::of(vm);
        let range = vm.heap.strings.with_view(input, false, |text| {
            compiled
                .regress
                .exec_view_into(text, start, &mut steps, scratch)
        });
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

fn has_possible_named_group(units: &[u16]) -> bool {
    units
        .windows(3)
        .any(|w| w == [u16::from(b'('), u16::from(b'?'), u16::from(b'<')])
}

fn compile_variants(units: &[u16], flags: RegExpFlags) -> R<CompiledPattern> {
    if !has_possible_named_group(units) {
        return Ok(CompiledPattern {
            regress: CompiledRegExp::compile(units, flags)?,
            own: None,
        });
    }
    let scan = scan_pattern(units, flags);
    let rewritten = rewrite_named_group_astral(units, flags, !scan.named.is_empty());
    let source = rewritten.as_deref().unwrap_or(units);
    let regress = CompiledRegExp::compile(source, flags)?;
    let own = if has_duplicate_backref(&scan) {
        OwnRegex::compile(units, flags)
    } else {
        None
    };
    Ok(CompiledPattern { regress, own })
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

fn is_named_group(units: &[u16], index: usize) -> bool {
    units.get(index) == Some(&u16::from(b'('))
        && units.get(index + 1) == Some(&u16::from(b'?'))
        && units.get(index + 2) == Some(&u16::from(b'<'))
        && !matches!(units.get(index + 3), Some(&u) if u == u16::from(b'=') || u == u16::from(b'!'))
}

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
        if is_named_group(units, index) {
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

struct ScanResult {
    named: Vec<(String, u32)>,
    backrefs: Vec<Backref>,
}

struct Backref {
    name: String,
}

fn has_duplicate_backref(scan: &ScanResult) -> bool {
    if scan.backrefs.is_empty() || scan.named.len() < 2 {
        return false;
    }
    let mut names: HashMap<&str, Vec<u32>> = HashMap::new();
    for (name, group) in &scan.named {
        names.entry(name.as_str()).or_default().push(*group);
    }
    scan.backrefs.iter().any(|backref| {
        names
            .get(backref.name.as_str())
            .is_some_and(|groups| groups.len() > 1)
    })
}

fn scan_pattern(units: &[u16], flags: RegExpFlags) -> ScanResult {
    let unicode_sets = flags.0 & RegExpFlags::UNICODE_SETS != 0;
    let mut named = Vec::new();
    let mut backrefs = Vec::new();
    let mut group_count = 0u32;
    let mut class_depth = 0u32;
    let mut index = 0usize;
    while index < units.len() {
        let unit = units[index];
        if unit == u16::from(b'\\') {
            index += 1;
            if class_depth == 0
                && units.get(index) == Some(&u16::from(b'k'))
                && units.get(index + 1) == Some(&u16::from(b'<'))
            {
                let (name, next) = read_group_name(units, index + 2);
                if let Some(name) = name {
                    backrefs.push(Backref { name });
                }
                index = next;
                continue;
            }
            index = (index + 1).min(units.len());
            continue;
        }
        if class_depth > 0 {
            if unit == u16::from(b']') {
                class_depth -= 1;
            } else if unicode_sets && unit == u16::from(b'[') {
                class_depth += 1;
            }
            index += 1;
            continue;
        }
        if unit == u16::from(b'[') {
            class_depth = 1;
            index += 1;
            continue;
        }
        if unit != u16::from(b'(') {
            index += 1;
            continue;
        }
        index += 1;
        let Some(&next) = units.get(index) else {
            group_count += 1;
            continue;
        };
        if next != u16::from(b'?') {
            group_count += 1;
            continue;
        }
        index += 1;
        if units.get(index) != Some(&u16::from(b'<')) {
            continue;
        }
        if matches!(units.get(index + 1), Some(&u) if u == u16::from(b'=') || u == u16::from(b'!'))
        {
            continue;
        }
        group_count += 1;
        let (name, next_index) = read_group_name(units, index + 1);
        if let Some(name) = name {
            named.push((name, group_count));
        }
        index = next_index;
    }
    ScanResult { named, backrefs }
}

pub(super) fn read_group_name(units: &[u16], start: usize) -> (Option<String>, usize) {
    let mut out: Vec<u16> = Vec::new();
    let mut index = start;
    while index < units.len() {
        let unit = units[index];
        index += 1;
        if unit == u16::from(b'>') {
            if out.is_empty() {
                return (None, index);
            }
            return (Some(String::from_utf16_lossy(&out)), index);
        }
        if unit == u16::from(b'\\') {
            let (code, next) = decode_name_escape(units, index);
            if let Some(code) = code {
                push_code_point(&mut out, code);
            }
            index = next;
            continue;
        }
        out.push(unit);
    }
    (None, index)
}

fn push_code_point(out: &mut Vec<u16>, code: u32) {
    if code <= 0xFFFF {
        out.push(code as u16);
        return;
    }
    let adjusted = code - 0x1_0000;
    out.push(0xD800 + ((adjusted >> 10) as u16));
    out.push(0xDC00 + ((adjusted & 0x3FF) as u16));
}

fn decode_name_escape(units: &[u16], index: usize) -> (Option<u32>, usize) {
    if units.get(index) != Some(&u16::from(b'u')) {
        let next = (index + 1).min(units.len());
        let code = units.get(index).map(|&unit| u32::from(unit));
        return (code, next);
    }
    let mut cursor = index + 1;
    let braced = units.get(cursor) == Some(&u16::from(b'{'));
    if braced {
        cursor += 1;
    }
    let mut value = 0u32;
    let mut digits = 0u8;
    let mut overflow = false;
    while let Some(&unit) = units.get(cursor) {
        if braced && unit == u16::from(b'}') {
            cursor += 1;
            return ((digits > 0 && !overflow).then_some(value), cursor);
        }
        let Some(digit) = hex_value(unit) else {
            break;
        };
        value = value.saturating_mul(16).saturating_add(digit);
        if value > 0x10_FFFF {
            overflow = true;
        }
        digits = digits.saturating_add(1);
        cursor += 1;
        if !braced && digits > 4 {
            return (None, cursor);
        }
    }
    if braced || digits != 4 || overflow {
        return (None, cursor);
    }
    (Some(value), cursor)
}

fn hex_value(unit: u16) -> Option<u32> {
    match unit {
        0x30..=0x39 => Some(u32::from(unit - 0x30)),
        0x41..=0x46 => Some(u32::from(unit - 0x41 + 10)),
        0x61..=0x66 => Some(u32::from(unit - 0x61 + 10)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
