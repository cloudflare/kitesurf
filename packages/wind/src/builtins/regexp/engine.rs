// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! RegExp compilation with duplicate named capture group backreferences.


use super::super::R;
use super::super::regexp_cache::{
    CompiledRegExp, PatternScan, RegExpMatch, ScratchGuard, Steps, is_named_group_open,
    scan_pattern,
};
pub(super) use super::super::regexp_cache::read_group_name;
use super::backtrack::OwnRegex;
use crate::parser::RegExpFlags;
use crate::small_map::SmallMap;
use crate::string::{AsciiSlice, ChunkCursor, TextView};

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


    static PATTERN_CACHE: RefCell<PatternCache> = RefCell::new(PatternCache::default());
}

/// A compiled pattern, with a backtracking override for duplicate named backrefs.
#[derive(Debug)]
pub struct CompiledPattern {
    own: Option<OwnRegex>,
    has_named_groups: bool,
}

impl CompiledPattern {
        }
    }

    pub fn exec_heap_fuel(
        &self,
        input: StringId,
        start: u32,
    ) -> R<Option<RegExpMatch>> {
        let matched = with_view_fallible(&mut vm.heap, input, self.needs_units(), |text| {
        })?;
        Ok(matched)
    }
                super::legacy::record_match_only(vm, input, r.start, r.end);
        let range = with_view_fallible(&mut vm.heap, input, false, |text| {
        })?;
        if self.own.is_some() || self.has_named_groups || self.regress.has_indices() {
        let range = with_view_fallible(&mut vm.heap, input, false, |text| {
        })?;
        let found = with_view_fallible(&mut vm.heap, input, self.needs_units(), |text| {
        })?;
                super::legacy::record_match_only(vm, input, last.start, last.end);
        let result = with_view_fallible(&mut vm.heap, input, false, |text| {
        })?;
}

#[derive(Default)]
struct PatternCache {
    slots: SmallMap<PatternKey, u32>,
}

struct PatternEntry {
    compiled: Rc<CompiledPattern>,
}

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
        PatternText::Latin1(stored) => {
            stored
                .all(|&byte| cursor.next_unit() == Some(u16::from(byte)))
                && cursor.next_unit().is_none()
        }
        PatternText::Utf16(units) => {
            units.iter().all(|&unit| cursor.next_unit() == Some(unit))
                && cursor.next_unit().is_none()
        }
    vm: &mut Vm,
    PATTERN_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        {
        }
        let key = (vm.heap.strings.try_hash_of(source)?, flags.0);
        let units = vm.heap.strings.try_code_units(source)?;
        vm.charge_work(units.len() as u64)?;
        let compiled = Rc::new(compile_variants(&units, flags)?);
    })
}

    Ok(find_or_compile(vm, source, flags)?.1)
        let key = (vm.heap.strings.try_hash_of(source)?, flags.0);
        let units = vm.heap.strings.try_code_units(source)?;
    let mut hash_error = None;
        match vm.heap.strings.try_hash_of(data.source) {
            Ok(hash) => source_hash = hash,
            Err(error) => hash_error = Some(error),
        }
    if let Some(error) = hash_error {
        return Err(error);
    }
    let units = vm.heap.strings.try_code_units(data.source)?;
    vm.charge_work(units.len() as u64)?;
        let range = with_view_fallible(&mut vm.heap, input, false, |text| {
        })?;
            && fast.supports_capture_free()
        {
        }
#[optimize(size)]
fn compile_variants(units: &[u16], flags: RegExpFlags) -> R<CompiledPattern> {
            has_named_groups: false,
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
    Ok(CompiledPattern {
        regress,
        own,
        has_named_groups,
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
