// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! RegExp compilation with duplicate named capture group backreferences.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::super::R;
use super::super::regexp_cache::{CompiledRegExp, PatternScan, RegExpMatch, Steps, scan_pattern};
pub(super) use super::super::regexp_cache::read_group_name;
use super::backtrack::OwnRegex;
use crate::heap::{CompiledHandle, Heap, RegExpData};
use crate::parser::RegExpFlags;
use crate::string::TextView;
use crate::value::{ObjectId, StringId};
use crate::vm::Vm;

const PATTERN_CACHE_CAPACITY: usize = 256;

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

impl CompiledPattern {
    /// The own engine reads nothing but units, so a pattern that has one always asks for them.
    /// A global loop then shares one widened copy instead of making one for every match.
    fn needs_units(&self) -> bool {
        self.own.is_some()
    }

    fn exec_view(&self, text: TextView<'_>, start: u32, steps: &mut Steps) -> Option<RegExpMatch> {
        match (&self.own, text) {
            (Some(own), TextView::Wide(units)) => {
                steps.run(|budget| own.exec_units(units, start, budget))
            }
            _ => self.regress.exec_view(text, start, steps),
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
        let mut steps = Steps::of(vm);
        let strings = &mut vm.heap.strings;
        let matched = strings.with_view(input, self.needs_units(), |text| {
            self.exec_view(text, start, &mut steps)
        });
        steps.charge(vm)?;
        Ok(matched)
    }

    /// Every match of a global loop from index zero. Collecting them first is what the
    /// specification does, and it lets the whole loop share one view and one budget.
    pub(super) fn exec_all_fuel(&self, vm: &mut Vm, input: StringId) -> R<Matches> {
        const UNICODE: u16 = RegExpFlags::UNICODE | RegExpFlags::UNICODE_SETS;
        let unicode = self.regress.flags().0 & UNICODE != 0;
        let mut steps = Steps::of(vm);
        let strings = &mut vm.heap.strings;
        let found = strings.with_view(input, self.needs_units(), |text| {
            let mut found = Matches::new();
            let mut from = 0u32;
            while let Some(matched) = self.exec_view(text, from, &mut steps) {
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
    entries: Vec<PatternEntry>,
    slots: FxHashMap<PatternKey, u32>,
    tick: u64,
}

struct PatternEntry {
    pattern: Box<[u16]>,
    key: PatternKey,
    stamp: u32,
    used: u64,
    compiled: Rc<CompiledPattern>,
}

impl PatternCache {
    fn by_handle(&mut self, handle: CompiledHandle) -> Option<Rc<CompiledPattern>> {
        let entry = self.entries.get_mut(handle.slot as usize)?;
        if entry.stamp != handle.stamp {
            return None;
        }
        self.tick += 1;
        entry.used = self.tick;
        Some(Rc::clone(&entry.compiled))
    }

    fn by_source(
        &self,
        heap: &mut Heap,
        key: PatternKey,
        source: StringId,
    ) -> Option<CompiledHandle> {
        let slot = *self.slots.get(&key)?;
        let entry = self.entries.get(slot as usize)?;
        same_units(heap, source, &entry.pattern).then_some(CompiledHandle {
            slot,
            stamp: entry.stamp,
        })
    }

    fn insert(
        &mut self,
        key: PatternKey,
        pattern: &[u16],
        compiled: Rc<CompiledPattern>,
    ) -> CompiledHandle {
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
        if self.entries.len() < PATTERN_CACHE_CAPACITY {
            self.entries.push(entry);
            return self.entries.len() as u32 - 1;
        }
        let slots = 0..self.entries.len();
        let oldest = slots.min_by_key(|&slot| self.entries[slot].used);
        let slot = oldest.unwrap_or(0);
        let evicted = std::mem::replace(&mut self.entries[slot], entry);
        if self.slots.get(&evicted.key) == Some(&(slot as u32)) {
            self.slots.remove(&evicted.key);
        }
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
    heap: &mut Heap,
    source: StringId,
    flags: RegExpFlags,
) -> R<(CompiledHandle, Rc<CompiledPattern>)> {
    let key = (heap.strings.hash_of(source), flags.0);
    PATTERN_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some(handle) = cache.by_source(heap, key, source)
            && let Some(compiled) = cache.by_handle(handle)
        {
            return Ok((handle, compiled));
        }
        let units = heap.strings.code_units(source);
        let compiled = Rc::new(compile_variants(&units, flags)?);
        let handle = cache.insert(key, &units, Rc::clone(&compiled));
        Ok((handle, compiled))
    })
}

/// Compiles a pattern that belongs to no object yet, caching by pattern and flags. Constructors
/// use it to report syntax errors before they allocate anything.
pub fn compile(vm: &mut Vm, source: StringId, flags: RegExpFlags) -> R<Rc<CompiledPattern>> {
    Ok(find_or_compile(&mut vm.heap, source, flags)?.1)
}

/// Compiles the pattern of the object that `data` was just read from. The object remembers where
/// the result is cached, so that the next match does not have to hash the source again.
pub fn compile_object(
    vm: &mut Vm,
    regexp: ObjectId,
    data: &RegExpData,
    flags: RegExpFlags,
) -> R<Rc<CompiledPattern>> {
    let cached = PATTERN_CACHE.with(|cell| cell.borrow_mut().by_handle(data.compiled));
    if let Some(compiled) = cached {
        return Ok(compiled);
    }
    let (handle, compiled) = find_or_compile(&mut vm.heap, data.source, flags)?;
    let raw = vm.heap.header(regexp).payload as u32;
    if let Some(mut data) = vm.heap.regexps.get_raw_mut(raw) {
        data.compiled = handle;
    }
    Ok(compiled)
}

fn compile_variants(units: &[u16], flags: RegExpFlags) -> R<CompiledPattern> {
    let scan = scan_pattern(units, flags.0 & RegExpFlags::UNICODE_SETS != 0);
    let duplicate = has_duplicate_backref(&scan);
    let regress = CompiledRegExp::compile_with(units, flags, scan.named)?;
    let own = if duplicate {
        OwnRegex::compile(units, flags)
    } else {
        None
    };
    Ok(CompiledPattern { regress, own })
}

fn has_duplicate_backref(scan: &PatternScan) -> bool {
    let mut names: HashMap<&str, usize> = HashMap::new();
    for (name, _) in &scan.named {
        *names.entry(name.as_ref()).or_default() += 1;
    }
    scan.backrefs
        .iter()
        .any(|name| names.get(name.as_str()).is_some_and(|&count| count > 1))
}
