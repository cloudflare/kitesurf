// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 RegExp compilation, bounded literal caches, and UTF-16-safe matching.

use core::cell::{Cell, RefCell};
use alloc::collections::VecDeque;
use core::ops::Range;
use alloc::rc::Rc;
use alloc::format;
use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
#[cfg(test)]
use std::thread_local;

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError};
use crate::hash::{SeededBuildHasher, SeededHashMap};
use crate::heap::{Heap, ObjHeader, ObjectKind, SlabClass};
use crate::parser::RegExpFlags;
use crate::shape::PropertyFlags;
use crate::string::{MAX_STRING_UNITS, Text, TextView, invalid_string_length, reserve_string_exact};
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::Vm;

mod decode;
mod legacy_case;
mod parsed;

pub(crate) use decode::{is_high_surrogate, is_low_surrogate};
#[cfg(test)]
pub(crate) use parsed::clear as clear_parsed_literals;
pub(crate) use parsed::sweep_stale as sweep_parsed_literals;
use parsed::{flag_bit, parse_flag_units};

/// Maximum number of compiled patterns retained by the LRU cache.
pub const REGEXP_CACHE_CAPACITY: usize = 64;
const MAX_RETAINED_CAPTURES: usize = 128;
const VALID_LITERALS_INITIAL_SLOTS: usize = 16;
const MAX_VALID_LITERALS: usize = 1024;
const MAX_REMEMBERED_BYTES: usize = 4096;

const ALL_FLAGS: u16 = RegExpFlags::HAS_INDICES
    | RegExpFlags::GLOBAL
    | RegExpFlags::IGNORE_CASE
    | RegExpFlags::MULTILINE
    | RegExpFlags::DOT_ALL
    | RegExpFlags::UNICODE
    | RegExpFlags::UNICODE_SETS
    | RegExpFlags::STICKY;

/// Canonical flag order `dgimsuvy` with the bit each letter sets.
const FLAG_CHARS: [(u16, u8); 8] = [
    (RegExpFlags::HAS_INDICES, b'd'),
    (RegExpFlags::GLOBAL, b'g'),
    (RegExpFlags::IGNORE_CASE, b'i'),
    (RegExpFlags::MULTILINE, b'm'),
    (RegExpFlags::DOT_ALL, b's'),
    (RegExpFlags::UNICODE, b'u'),
    (RegExpFlags::UNICODE_SETS, b'v'),
    (RegExpFlags::STICKY, b'y'),
];

const HIGH_SURROGATE_START: u16 = 0xD800;
const HIGH_SURROGATE_END: u16 = 0xDBFF;
const LOW_SURROGATE_START: u16 = 0xDC00;
const LOW_SURROGATE_END: u16 = 0xDFFF;

/// Result of one successful match, indexed in UTF-16 code units.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegExpMatch {
    /// Range of the overall match.
    pub range: Range<u32>,
    /// Capture ranges for groups `1..=n`; `None` for an unmatched group.
    pub captures: Vec<Option<Range<u32>>>,
    /// Named groups as `(name, 1-based capture index)` in declaration order.
    pub named_groups: Rc<[(Box<str>, u32)]>,
    /// `hasIndices` spans (full match first) when the `d` flag is set.
    pub indices: Option<Box<[Option<Range<u32>>]>>,
}

pub(super) fn make_match(
    range: Range<u32>,
    captures: Vec<Option<Range<u32>>>,
    named_groups: Rc<[(Box<str>, u32)]>,
    has_indices: bool,
) -> RegExpMatch {
    let indices = if has_indices {
        let mut spans = Vec::with_capacity(captures.len() + 1);
        spans.push(Some(range.clone()));
        spans.extend(captures.iter().cloned());
        Some(spans.into_boxed_slice())
    } else {
        None
    };
    RegExpMatch {
        range,
        captures,
        named_groups,
        indices,
    }
}

impl RegExpMatch {
    /// Returns the range of group `index`, where `0` is the full match.
    pub fn group_range(&self, index: usize) -> Option<Range<u32>> {
        if index == 0 {
            return Some(self.range.clone());
        }
        self.captures.get(index - 1).cloned().flatten()
    }

    /// Returns the first matched range for named group `name`.
    pub fn named_group_range(&self, name: &str) -> Option<Range<u32>> {
        for (group_name, index) in self.named_groups.iter() {
            if group_name.as_ref() != name || *index == 0 {
                continue;
            }
            let range = self.group_range(*index as usize);
            if range.is_some() {
                return range;
            }
        }
        None
    }
}

/// What a search may still spend and what it has spent. A global loop shares one of these, so it
/// reads and charges the fuel of the VM once, however many matches it finds.
#[derive(Debug)]
pub(crate) struct Steps {
    left: u64,
    used: u64,
    exhausted: bool,
}

impl Steps {
    pub(crate) fn new(left: u64) -> Self {
        Self {
            left,
            used: 0,
            exhausted: false,
        }
    }

    pub(crate) fn of(vm: &Vm) -> Self {
        Self::new(vm.regex_work_budget())
    }

    /// Runs one search, which gets its budget and returns what it found, the steps it took and
    /// whether they ran out.
    pub(crate) fn run<T>(
        &mut self,
        search: impl FnOnce(u64) -> (Option<T>, u64, bool),
    ) -> Option<T> {
        let (found, used, exhausted) = search(self.left);
        #[cfg(test)]
        STEPS_SPENT.with(|spent| spent.set(spent.get() + used));
        self.left = self.left.saturating_sub(used);
        self.used = self.used.saturating_add(used);
        self.exhausted |= exhausted;
        found
    }

    /// A search that ran out of steps has decided nothing. It ends the script like an endless
    /// loop, because reporting it as a failed match would be a wrong answer.
    pub(crate) fn charge(&self, vm: &mut Vm) -> Result<(), JsError> {
        if self.exhausted {
            return Err(vm.exhaust_fuel());
        }
        if vm.fuel == u64::MAX {
            return Ok(());
        }
        vm.charge_regex_work(self.used)
    }
}

crate::platform::wind_local! {
    static MATCH_SCRATCH: Cell<Option<Box<regress::MatchScratch>>> = const { Cell::new(None) };
    /// Literals without errors. The same code is often parsed again, when a function is called
    /// for the first time or a script runs twice, and checking a pattern is slow.
    static VALID_LITERALS: RefCell<ValidLiterals> = const { RefCell::new(ValidLiterals::new()) };
}

/// Borrows the reusable `MatchScratch` and returns it bounded on drop.
/// Nested matches take a fresh buffer so callbacks and getters never alias state.
pub(crate) struct ScratchGuard {
    scratch: Option<Box<regress::MatchScratch>>,
}

impl ScratchGuard {
    #[inline]
    pub(crate) fn take() -> Self {
        let scratch = MATCH_SCRATCH.with(Cell::take);
        let scratch = scratch.unwrap_or_else(|| Box::new(regress::MatchScratch::default()));
        Self {
            scratch: Some(scratch),
        }
    }

    #[inline]
    pub(crate) fn get_mut(&mut self) -> &mut regress::MatchScratch {
        self.scratch.as_deref_mut().expect("scratch guard active")
    }
}

impl Drop for ScratchGuard {
    fn drop(&mut self) {
        if let Some(scratch) = self.scratch.take()
            && scratch.captures().len() <= MAX_RETAINED_CAPTURES
        {
            MATCH_SCRATCH.with(|cell| cell.set(Some(scratch)));
        }
    }
}
#[derive(Debug)]
pub struct CompiledRegExp {
    pub(crate) regex: regress::Regex,
    flags: RegExpFlags,
    named_groups: Rc<[(Box<str>, u32)]>,
}

impl CompiledRegExp {
    /// Compiles with named groups already scanned from the pattern.
    pub(crate) fn compile_with(
        pattern: &[u16],
        flags: RegExpFlags,
        named_groups: Vec<(Box<str>, u32)>,
    ) -> Result<Self, JsError> {
        compile_named(pattern, validate_regexp_flags(flags)?, named_groups)
    }

    /// Returns the flags this pattern was compiled with.
    #[inline]
    pub fn flags(&self) -> RegExpFlags {
        self.flags
    }

    /// Returns `true` when the sticky (`y`) flag was set.
    #[inline]
    pub fn is_sticky(&self) -> bool {
        self.flags.0 & RegExpFlags::STICKY != 0
    }

    /// Returns `true` when the `hasIndices` (`d`) flag was set.
    #[inline]
    pub fn has_indices(&self) -> bool {
        self.flags.0 & RegExpFlags::HAS_INDICES != 0
    }

    pub(crate) fn exec_view_into(
        &self,
        text: TextView<'_>,
        start: u32,
        steps: &mut Steps,
        scratch: &mut regress::MatchScratch,
    ) -> Option<Range<usize>> {
        let mut start = start as usize;
        if self.unicode_input() {
            start = text.character_start(start);
        }
        let len = match text {
            TextView::Ascii(ascii) => ascii.len(),
            TextView::Wide(units) => units.len(),
        };
        if start > len {
            return None;
        }
        let re = &self.regex;
        steps.run(|budget| match text {
            TextView::Ascii(ascii) => {
                re.find_from_ascii_bytes_with_scratch(ascii.as_bytes(), start, budget, scratch)
            }
            TextView::Wide(units) if self.unicode_input() => {
                re.find_from_utf16_with_scratch(units, start, budget, scratch)
            }
            TextView::Wide(units) => re.find_from_ucs2_with_scratch(units, start, budget, scratch),
        })
    }
    pub(crate) fn exec_view_with_scratch(
        &self,
        text: TextView<'_>,
        start: u32,
        steps: &mut Steps,
        scratch: &mut regress::MatchScratch,
    ) -> Option<RegExpMatch> {
        let range = self.exec_view_into(text, start, steps, scratch)?;
        Some(self.build_from_scratch(range, scratch.captures()))
    }

    pub(crate) fn exec_view(
        &self,
        text: TextView<'_>,
        start: u32,
        steps: &mut Steps,
    ) -> Option<RegExpMatch> {
        let mut guard = ScratchGuard::take();
        self.exec_view_with_scratch(text, start, steps, guard.get_mut())
    }

    /// Matches a heap string from `start` without a limit, for callers that have no VM. Offsets
    /// are UTF-16 code units, whichever way the heap stores the text.
    pub fn exec_heap(&self, heap: &mut Heap, input: StringId, start: u32) -> Option<RegExpMatch> {
        let mut steps = Steps::new(u64::MAX);
        heap.with_string_view(input, false, |text| self.exec_view(text, start, &mut steps))
    }

    fn unicode_input(&self) -> bool {
        self.flags.0 & (RegExpFlags::UNICODE | RegExpFlags::UNICODE_SETS) != 0
    }

    pub(crate) fn build_from_scratch(
        &self,
        range: Range<usize>,
        raw: &[Option<Range<usize>>],
    ) -> RegExpMatch {
        let index = |range: &Range<usize>| range.start as u32..range.end as u32;
        let captures = raw.iter().map(|c| c.as_ref().map(index)).collect();
        self.build_match(index(&range), captures)
    }
    fn build_match(&self, range: Range<u32>, captures: Vec<Option<Range<u32>>>) -> RegExpMatch {
        make_match(
            range,
            captures,
            Rc::clone(&self.named_groups),
            self.flags.0 & RegExpFlags::HAS_INDICES != 0,
        )
    }
}

#[derive(Debug)]
struct CacheEntry {
    pattern: Box<[u16]>,
    flags: RegExpFlags,
    compiled: Rc<CompiledRegExp>,
}

/// Bounded LRU cache of compiled patterns keyed by `(pattern, flags)`.
#[derive(Debug, Default)]
pub struct RegExpCache {
    entries: VecDeque<CacheEntry>,
}

impl RegExpCache {
    /// Creates an empty cache with zero heap allocation.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of cached patterns.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when the cache holds no patterns.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Compiles pattern units with flags, reusing the LRU entry on a hit.
    pub fn compile(
        &mut self,
        pattern: &[u16],
        flags: RegExpFlags,
    ) -> Result<Rc<CompiledRegExp>, JsError> {
        let flags = validate_regexp_flags(flags)?;
        let hit = self
            .entries
            .iter()
            .position(|entry| entry.flags == flags && entry.pattern.as_ref() == pattern);
        if let Some(position) = hit
            && let Some(entry) = self.entries.remove(position)
        {
            let compiled = Rc::clone(&entry.compiled);
            self.entries.push_back(entry);
            return Ok(compiled);
        }
        let named = scan_pattern(pattern, flags.0 & RegExpFlags::UNICODE_SETS != 0).named;
        let compiled = Rc::new(CompiledRegExp::compile_with(pattern, flags, named)?);
        if self.entries.len() >= REGEXP_CACHE_CAPACITY {
            self.entries.pop_front();
        }
        self.entries.push_back(CacheEntry {
            pattern: pattern.into(),
            flags,
            compiled: Rc::clone(&compiled),
        });
        Ok(compiled)
    }

    /// Compiles and matches a heap pattern against a heap input string.
    pub fn exec(
        &mut self,
        heap: &mut Heap,
        pattern: StringId,
        flags: RegExpFlags,
        input: StringId,
        start: u32,
    ) -> Result<Option<RegExpMatch>, JsError> {
        let units = heap.strings.code_units(pattern);
        let compiled = self.compile(&units, flags)?;
        let mut steps = Steps::new(u64::MAX);
        let found = heap.with_string_view(input, false, |text| {
            compiled.exec_view(text, start, &mut steps)
        });
        if steps.exhausted {
            return Err(JsError::new(
                ErrorKind::InternalError,
                crate::vm::FUEL_EXHAUSTED_MESSAGE,
            ));
        }
        Ok(found)
    }
}

/// Lazy cache of validated regex literals keyed by the instance seed.
struct ValidLiterals {
    entries: Option<SeededHashMap<Box<str>, SmallVec<[u16; 4]>>>,
}

impl ValidLiterals {
    const fn new() -> Self {
        Self { entries: None }
    }

    fn contains(&self, pattern: &str, flags: u16) -> bool {
        self.entries
            .as_ref()
            .and_then(|map| map.get(pattern))
            .is_some_and(|seen| seen.contains(&flags))
    }

    fn insert(&mut self, pattern: &str, flags: u16) {
        // Build-time preinit has no runtime seed yet, so it leaves the cache empty for the image.
        if crate::hash::seed_if_ready().is_none() {
            return;
        }
        let map = self.entries.get_or_insert_with(|| {
            SeededHashMap::with_capacity_and_hasher(
                VALID_LITERALS_INITIAL_SLOTS,
                SeededBuildHasher::default(),
            )
        });
        if let Some(seen) = map.get_mut(pattern) {
            if !seen.contains(&flags) {
                seen.push(flags);
            }
            return;
        }
        if map.len() >= MAX_VALID_LITERALS {
            map.clear();
        }
        let mut seen = SmallVec::new();
        seen.push(flags);
        map.insert(Box::from(pattern), seen);
    }
}
/// Parses and validates ES2025 RegExp flags from a Rust string.
pub fn parse_regexp_flags(flags: &str) -> Result<RegExpFlags, JsError> {
    let units = flags
        .chars()
        .map(|ch| if ch.is_ascii() { ch as u16 } else { 0 });
    parse_flag_units(units).ok_or_else(|| invalid_flags(flags))
}

/// Parses and validates ES2025 RegExp flags from UTF-16 code units.
pub fn parse_regexp_flags_units(flags: &[u16]) -> Result<RegExpFlags, JsError> {
    parse_flag_units(flags.iter().copied())
        .ok_or_else(|| invalid_flags(&String::from_utf16_lossy(flags)))
}

/// Parses and validates flags from a heap string.
pub fn parse_regexp_flags_from_heap(heap: &Heap, flags: StringId) -> Result<RegExpFlags, JsError> {
    if flags == StringId::EMPTY {
        return Ok(RegExpFlags(0));
    }
    if !flags.is_gc_managed() {
        return flag_bit((flags.0 - 1) as u16)
            .map(RegExpFlags)
            .ok_or_else(|| invalid_flags(&heap.strings.to_rust_string_lossy(flags)));
    }
    let parsed = match heap.strings.text(flags) {
        Some(Text::Latin1(bytes)) => parse_flag_units(bytes.iter().map(|&b| u16::from(b))),
        Some(Text::Utf16(units)) => parse_flag_units(units.iter().copied()),
        Some(Text::Wide(wide)) => parse_flag_units(wide.iter()),
        None => parse_flag_units(
            (0..heap.strings.len(flags)).map(|i| heap.strings.code_unit_at(flags, i).unwrap_or(0)),
        ),
    };
    parsed.ok_or_else(|| invalid_flags(&heap.strings.to_rust_string_lossy(flags)))
}

/// The atom of `lastIndex`, which every new RegExp and every match needs. The heap remembers it,
/// so it is only looked up by its text once.
pub(crate) fn last_index_atom(vm: &mut Vm) -> Atom {
    let lookups = &mut vm.heap.regexp_lookups;
    *lookups
        .last_index
        .get_or_insert_with(|| vm.atoms.intern("lastIndex"))
}

/// The shape of a RegExp without other properties than `lastIndex`. A literal in a loop makes a
/// new object every time, and a dictionary for each would take longer than a short match.
pub(crate) fn regexp_shape(vm: &mut Vm) -> ShapeId {
    if let Some(shape) = vm.heap.regexp_lookups.object_shape {
        return shape;
    }
    let atom = last_index_atom(vm);
    let shapes = &mut vm.heap.shapes;
    let shape = shapes.transition_engine(ShapeId::EMPTY, atom, PropertyFlags::WRITABLE);
    vm.heap.regexp_lookups.object_shape = Some(shape);
    shape
}

/// Creates a RegExp. The caller keeps the source and the flags alive until this returns, because
/// nothing refers to them before the object exists.
pub(crate) fn alloc_regexp(
    vm: &mut Vm,
    source: StringId,
    flags_bits: u16,
    compiled: crate::heap::CompiledHandle,
    proto: Option<ObjectId>,
) -> ObjectId {
    let mut header = ObjHeader::new(ObjectKind::RegExp);
    header.shape = regexp_shape(vm);
    header.proto = proto;
    header.set_regexp(source, flags_bits, compiled);
    let id = vm.rooted_alloc_object(SlabClass::Class1, header);
    vm.heap.set_inline_primitive(id, 0, Value::from_i32(0));
    id
}

/// Returns the canonical flag string in `dgimsuvy` order.
pub fn regexp_flags_to_string(flags: RegExpFlags) -> String {
    let mut out = String::new();
    for &(bit, ch) in &FLAG_CHARS {
        if flags.0 & bit != 0 {
            out.push(char::from(ch));
        }
    }
    out
}

/// Implements `AdvanceStringIndex` for empty-match `lastIndex` advancement.
pub fn advance_string_index(input: &[u16], index: u32, unicode: bool) -> u32 {
    let next = index.saturating_add(1);
    if !unicode || next >= input.len() as u32 {
        return next;
    }
    let Some(&first) = input.get(index as usize) else {
        return next;
    };
    let Some(&second) = input.get(next as usize) else {
        return next;
    };
    if is_high_surrogate(first) && is_low_surrogate(second) {
        next + 1
    } else {
        next
    }
}

fn escape_heap(
    heap: &mut Heap,
    input: StringId,
    escape: fn(&[u16], usize) -> Result<Vec<u16>, JsError>,
) -> Result<StringId, JsError> {
    let limit = heap.strings.max_string_units() as usize;
    let units = heap.strings.try_code_units(input)?;
    heap.strings.try_adopt_utf16(escape(&units, limit)?)
}

/// Escapes a heap string for literal use in a RegExp (`RegExp.escape`).
pub fn escape_regexp_pattern(heap: &mut Heap, input: StringId) -> Result<StringId, JsError> {
    escape_heap(heap, input, escape_regexp_pattern_units)
}
fn escaped_code_point_len(cp: u32, force_alnum: bool) -> usize {
    let literal = if cp <= 0xFFFF { 1 } else { 2 };
    match cp {
        _ if is_syntax_character(cp) => 1 + literal,
        0x0009..=0x000D => 2,
        _ if is_regexp_whitespace(cp) => 4 + 2 * usize::from(cp > 0xFF),
        _ if (0x21..=0x7E).contains(&cp) && cp != u32::from(b'_') => {
            4 - 3 * usize::from(is_ascii_alnum(cp) && !force_alnum)
        }
        _ => literal,
    }
}
fn pattern_escape_size(units: &[u16]) -> Option<usize> {
    let mut first = true;
    char::decode_utf16(units.iter().copied()).try_fold(0usize, |total, decoded| {
        let len = match decoded {
            Ok(character) => escaped_code_point_len(character as u32, first),
            Err(_) => 6,
        };
        first = false;
        total.checked_add(len)
    })
}

/// Escapes UTF-16 code units for literal use in a RegExp (`RegExp.escape`).
pub fn escape_regexp_pattern_units(units: &[u16], limit: usize) -> Result<Vec<u16>, JsError> {
    let capacity = pattern_escape_size(units).ok_or_else(invalid_string_length)?;
    let mut out = Vec::new();
    reserve_string_exact(&mut out, capacity, limit)?;
    let mut index = 0usize;
    let mut first = true;
    while index < units.len() {
        let unit = units[index];
        let low = units.get(index + 1).copied();
        let scalar = match low {
            Some(low) if is_high_surrogate(unit) && is_low_surrogate(low) => {
                index += 2;
                Some(
                    0x1_0000
                        + (u32::from(unit - HIGH_SURROGATE_START) << 10)
                        + u32::from(low - LOW_SURROGATE_START),
                )
            }
            _ => {
                index += 1;
                None
            }
        };
        match scalar {
            Some(scalar) => push_code_point_escape(scalar, first, &mut out),
            None if is_high_surrogate(unit) || is_low_surrogate(unit) => {
                push_hex_escape(&mut out, u16::from(b'u'), u32::from(unit), 4);
            }
            None => push_code_point_escape(u32::from(unit), first, &mut out),
        }
        first = false;
    }
    Ok(out)
}
/// Returns the escaped pattern source for `RegExp.prototype.source`.
pub fn escape_regexp_source(heap: &mut Heap, pattern: StringId) -> Result<StringId, JsError> {
    escape_heap(heap, pattern, escape_regexp_source_units)
}
fn source_unit_len(unit: u16) -> usize {
    1 + usize::from(matches!(unit, 0x000A | 0x000D))
        + 5 * usize::from(matches!(unit, 0x2028 | 0x2029))
}
fn source_escape_size(pattern: &[u16]) -> Option<usize> {
    if pattern.is_empty() {
        return Some(4);
    }
    let (mut total, mut index, mut in_class) = (0usize, 0usize, false);
    while index < pattern.len() {
        let unit = pattern[index];
        index += 1;
        let len = if unit == u16::from(b'\\') {
            let next = pattern.get(index).copied();
            index += usize::from(next.is_some());
            match next {
                Some(next) if is_line_terminator_unit(next) => source_unit_len(next),
                Some(_) => 2,
                None => 1,
            }
        } else if unit == u16::from(b'/') && !in_class {
            2
        } else {
            if unit == u16::from(b'[') && !in_class {
                in_class = true;
            } else if unit == u16::from(b']') && in_class {
                in_class = false;
            }
            source_unit_len(unit)
        };
        total = total.checked_add(len)?;
    }
    Some(total)
}
/// Escapes pattern UTF-16 code units as required for `.source`.
pub fn escape_regexp_source_units(pattern: &[u16], limit: usize) -> Result<Vec<u16>, JsError> {
    let capacity = source_escape_size(pattern).ok_or_else(invalid_string_length)?;
    let mut out = Vec::new();
    reserve_string_exact(&mut out, capacity, limit)?;
    if pattern.is_empty() {
        out.extend("(?:)".encode_utf16());
        return Ok(out);
    }
    let mut in_class = false;
    let mut index = 0usize;
    while index < pattern.len() {
        let unit = pattern[index];
        index += 1;
        match unit {
            u if u == u16::from(b'\\') => match pattern.get(index) {
                Some(&next) if is_line_terminator_unit(next) => {
                    push_source_unit(next, &mut out);
                    index += 1;
                }
                Some(&next) => {
                    out.extend([u, next]);
                    index += 1;
                }
                None => out.push(u),
            },
            u if u == u16::from(b'[') && !in_class => {
                in_class = true;
                out.push(u);
            }
            u if u == u16::from(b']') && in_class => {
                in_class = false;
                out.push(u);
            }
            u if u == u16::from(b'/') && !in_class => out.extend([u16::from(b'\\'), u]),
            _ => push_source_unit(unit, &mut out),
        }
    }
    Ok(out)
}

pub(super) fn is_line_terminator_unit(unit: u16) -> bool {
    matches!(unit, 0x000A | 0x000D | 0x2028 | 0x2029)
}

fn push_source_unit(unit: u16, out: &mut Vec<u16>) {
    match unit {
        0x000A => out.extend("\\n".encode_utf16()),
        0x000D => out.extend("\\r".encode_utf16()),
        0x2028 | 0x2029 => {
            push_hex_escape(out, u16::from(b'u'), u32::from(unit), 4);
        }
        _ => out.push(unit),
    }
}

fn invalid_flags(text: &str) -> JsError {
    JsError::new(
        ErrorKind::SyntaxError,
        format!("Invalid flags supplied to RegExp constructor '{text}'"),
    )
}

fn invalid_pattern(pattern: &[u16], flags: RegExpFlags, reason: &str) -> JsError {
    let source = match escape_regexp_source_units(pattern, MAX_STRING_UNITS as usize) {
        Ok(units) => String::from_utf16_lossy(&units),
        Err(_) => String::from_utf16_lossy(pattern),
    };
    let reason = if reason == "Unbalanced bracket" {
        "Unterminated character class"
    } else {
        reason
    };
    JsError::new(
        ErrorKind::SyntaxError,
        format!(
            "Invalid regular expression: /{source}/{}: {reason}",
            regexp_flags_to_string(flags)
        ),
    )
}

fn validate_regexp_flags(flags: RegExpFlags) -> Result<RegExpFlags, JsError> {
    let both = flags.0 & RegExpFlags::UNICODE != 0 && flags.0 & RegExpFlags::UNICODE_SETS != 0;
    if flags.0 & !ALL_FLAGS != 0 || both {
        return Err(invalid_flags(&regexp_flags_to_string(flags)));
    }
    Ok(flags)
}

#[cfg(test)]
thread_local! {
    static FULL_REGEX_COMPILES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static VALIDATE_REGEXP_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static STEPS_SPENT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The steps all searches on this thread took since the last call. They are an exact measure of
/// the work, so a test can tell whether it grows with the text.
#[cfg(test)]
pub(crate) fn take_steps_spent() -> u64 {
    STEPS_SPENT.with(|spent| spent.replace(0))
}

#[cfg(test)]
pub(crate) fn add_steps_spent(used: u64) {
    STEPS_SPENT.with(|spent| spent.set(spent.get() + used));
}

#[inline(never)]
pub(crate) fn validate_literal(pattern: &str, flags: RegExpFlags) -> Result<(), JsError> {
    if pattern.len() > MAX_REMEMBERED_BYTES {
        let units: Vec<u16> = pattern.encode_utf16().collect();
        return validate_regexp(&units, flags);
    }
    if VALID_LITERALS.with_borrow(|known| known.contains(pattern, flags.0)) {
        return Ok(());
    }
    let units: Vec<u16> = pattern.encode_utf16().collect();
    #[cfg(test)]
    VALIDATE_REGEXP_CALLS.with(|count| count.set(count.get() + 1));
    let flags = validate_regexp_flags(flags)?;
    let (codepoints, regress_flags) = decode_and_flags(&units, flags)?;
    let mut ire = regress::backends::try_parse(codepoints.iter().copied(), regress_flags)
        .map_err(|err| invalid_pattern(&units, flags, &err.to_string()))?;
    VALID_LITERALS.with_borrow_mut(|known| known.insert(pattern, flags.0));
    if parsed::cannot_have_leading_loop(pattern, flags) {
        parsed::remember(
            units,
            flags,
            Box::new(move || {
                regress::backends::optimize(&mut ire);
                regress::backends::try_emit(&ire).map(regress::Regex::from)
            }),
        );
    }
    Ok(())
}
/// Validates a pattern and flags without optimizing or emitting the regex.
pub fn validate_regexp(pattern: &[u16], flags: RegExpFlags) -> Result<(), JsError> {
    #[cfg(test)]
    VALIDATE_REGEXP_CALLS.with(|count| count.set(count.get() + 1));
    let flags = validate_regexp_flags(flags)?;
    let (codepoints, regress_flags) = decode_and_flags(pattern, flags)?;
    regress::backends::try_parse(codepoints.iter().copied(), regress_flags)
        .map(|_| ())
        .map_err(|err| invalid_pattern(pattern, flags, &err.to_string()))
}

fn regress_flags(flags: RegExpFlags, unicode: bool) -> regress::Flags {
    regress::Flags {
        icase: flags.0 & RegExpFlags::IGNORE_CASE != 0,
        multiline: flags.0 & RegExpFlags::MULTILINE != 0,
        dot_all: flags.0 & RegExpFlags::DOT_ALL != 0,
        no_opt: false,
        unicode,
        unicode_sets: flags.0 & RegExpFlags::UNICODE_SETS != 0,
        sticky: flags.0 & RegExpFlags::STICKY != 0,
    }
}

#[optimize(size)]
fn decode_and_flags(
    pattern: &[u16],
    flags: RegExpFlags,
) -> Result<(Vec<u32>, regress::Flags), JsError> {
    let unicode = flags.0 & (RegExpFlags::UNICODE | RegExpFlags::UNICODE_SETS) != 0;
    let regress_flags = regress_flags(flags, unicode);
    let codepoints = decode::decode_pattern(pattern, flags)
        .map_err(|error| invalid_pattern(pattern, flags, &error.message))?;
    Ok((codepoints, regress_flags))
}

#[optimize(size)]
fn compile_named(
    pattern: &[u16],
    flags: RegExpFlags,
    named: Vec<(Box<str>, u32)>,
) -> Result<CompiledRegExp, JsError> {
    let regex = match parsed::take(pattern, flags) {
        Some(finish) => {
            finish().map_err(|err| invalid_pattern(pattern, flags, &err.to_string()))?
        }
        None => {
            let (codepoints, regress_flags) = decode_and_flags(pattern, flags)?;
            regress::Regex::from_unicode(codepoints.iter().copied(), regress_flags)
                .map_err(|err| invalid_pattern(pattern, flags, &err.to_string()))?
        }
    };
    #[cfg(test)]
    FULL_REGEX_COMPILES.with(|count| count.set(count.get() + 1));
    Ok(CompiledRegExp {
        regex,
        flags,
        named_groups: named.into(),
    })
}

/// Named groups and backreferences found by one walk over a pattern.
pub(super) struct PatternScan {
    pub named: Vec<(Box<str>, u32)>,
    pub backrefs: Vec<String>,
}

#[optimize(size)]
pub(super) fn scan_pattern(pattern: &[u16], unicode_sets: bool) -> PatternScan {
    let has_named = pattern
        .windows(3)
        .any(|w| w == [u16::from(b'('), u16::from(b'?'), u16::from(b'<')]);
    if !has_named {
        return PatternScan {
            named: Vec::new(),
            backrefs: Vec::new(),
        };
    }
    let mut named = Vec::new();
    let mut backrefs = Vec::new();
    let mut group_index = 0u32;
    let mut class_depth = 0u32;
    let mut index = 0usize;
    while index < pattern.len() {
        let unit = pattern[index];
        index += 1;
        if unit == u16::from(b'\\') {
            if class_depth == 0
                && pattern.get(index) == Some(&u16::from(b'k'))
                && pattern.get(index + 1) == Some(&u16::from(b'<'))
            {
                let (name, next) = read_group_name(pattern, index + 2);
                if let Some(name) = name {
                    backrefs.push(name);
                }
                index = next;
                continue;
            }
            index = (index + 1).min(pattern.len());
            continue;
        }
        if class_depth > 0 {
            if unit == u16::from(b']') {
                class_depth -= 1;
            } else if unicode_sets && unit == u16::from(b'[') {
                class_depth += 1;
            }
            continue;
        }
        if unit == u16::from(b'[') {
            class_depth = 1;
            continue;
        }
        if unit != u16::from(b'(') {
            continue;
        }
        let Some(next) = pattern.get(index).copied() else {
            group_index += 1;
            continue;
        };
        if next != u16::from(b'?') {
            group_index += 1;
            continue;
        }
        index += 1;
        if pattern.get(index).copied() != Some(u16::from(b'<')) {
            continue;
        }
        if matches!(
            pattern.get(index + 1).copied(),
            Some(u) if u == u16::from(b'=') || u == u16::from(b'!')
        ) {
            continue;
        }
        group_index += 1;
        let (name, next_index) = read_group_name(pattern, index + 1);
        if let Some(name) = name {
            named.push((name.into(), group_index));
        }
        index = next_index;
    }
    PatternScan { named, backrefs }
}

pub(super) fn is_named_group_open(pattern: &[u16], index: usize) -> bool {
    pattern.get(index) == Some(&u16::from(b'('))
        && pattern.get(index + 1) == Some(&u16::from(b'?'))
        && pattern.get(index + 2) == Some(&u16::from(b'<'))
        && !matches!(
            pattern.get(index + 3).copied(),
            Some(u) if u == u16::from(b'=') || u == u16::from(b'!')
        )
}

pub(super) fn read_group_name(pattern: &[u16], start: usize) -> (Option<String>, usize) {
    let mut units: Vec<u16> = Vec::new();
    let mut index = start;
    while index < pattern.len() {
        let unit = pattern[index];
        index += 1;
        if unit == u16::from(b'>') {
            let name = (!units.is_empty()).then(|| String::from_utf16_lossy(&units));
            return (name, index);
        }
        if unit == u16::from(b'\\') {
            let (code, next) = decode_name_escape(pattern, index);
            if let Some(code) = code {
                push_literal_code_point(code, &mut units);
            }
            index = next;
            continue;
        }
        units.push(unit);
    }
    (None, index)
}

pub(super) fn decode_name_escape(pattern: &[u16], index: usize) -> (Option<u32>, usize) {
    if pattern.get(index).copied() != Some(u16::from(b'u')) {
        let next = (index + 1).min(pattern.len());
        return (pattern.get(index).map(|&unit| u32::from(unit)), next);
    }
    let braced = pattern.get(index + 1).copied() == Some(u16::from(b'{'));
    let mut cursor = index + 1 + usize::from(braced);
    let (mut value, mut digits, mut closed) = (0u32, 0u8, false);
    while let Some(unit) = pattern.get(cursor).copied() {
        if braced && unit == u16::from(b'}') {
            cursor += 1;
            closed = true;
            break;
        }
        let Some(digit) = hex_value(unit) else {
            break;
        };
        value = value.saturating_mul(16).saturating_add(digit);
        digits = digits.saturating_add(1);
        cursor += 1;
        if !braced && digits > 4 {
            break;
        }
    }
    let valid = if braced {
        closed && digits > 0
    } else {
        digits == 4
    } && value <= 0x10_FFFF;
    (valid.then_some(value), cursor)
}

pub(super) fn hex_value(unit: u16) -> Option<u32> {
    match unit {
        0x30..=0x39 => Some(u32::from(unit - 0x30)),
        0x41..=0x46 => Some(u32::from(unit - 0x41 + 10)),
        0x61..=0x66 => Some(u32::from(unit - 0x61 + 10)),
        _ => None,
    }
}

fn push_code_point_escape(cp: u32, force_alnum: bool, out: &mut Vec<u16>) {
    if is_syntax_character(cp) {
        out.push(u16::from(b'\\'));
        push_literal_code_point(cp, out);
        return;
    }
    match cp {
        0x0009 => out.extend("\\t".encode_utf16()),
        0x000A => out.extend("\\n".encode_utf16()),
        0x000B => out.extend("\\v".encode_utf16()),
        0x000C => out.extend("\\f".encode_utf16()),
        0x000D => out.extend("\\r".encode_utf16()),
        _ if is_regexp_whitespace(cp) => {
            let (prefix, digits) = if cp <= 0xFF {
                (u16::from(b'x'), 2)
            } else {
                (u16::from(b'u'), 4)
            };
            push_hex_escape(out, prefix, cp, digits);
        }
        _ if (0x21..=0x7E).contains(&cp) && cp != u32::from(b'_') => {
            if is_ascii_alnum(cp) && !force_alnum {
                out.push(cp as u16);
            } else {
                push_hex_escape(out, u16::from(b'x'), cp, 2);
            }
        }
        _ => push_literal_code_point(cp, out),
    }
}

fn is_syntax_character(cp: u32) -> bool {
    cp <= 0x7F && b"^$\\.*+?()[]{}|/".contains(&(cp as u8))
}

fn is_ascii_alnum(cp: u32) -> bool {
    matches!(cp, 0x30..=0x39 | 0x41..=0x5A | 0x61..=0x7A)
}

fn is_regexp_whitespace(cp: u32) -> bool {
    matches!(
        cp,
        0x0020 | 0x00A0 | 0x1680 | 0x202F | 0x205F | 0x3000 | 0xFEFF
    ) || (0x2000..=0x200A).contains(&cp)
        || matches!(cp, 0x2028 | 0x2029)
}

pub(super) fn push_hex_escape(out: &mut Vec<u16>, prefix: u16, value: u32, digits: u8) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(u16::from(b'\\'));
    out.push(prefix);
    for shift in (0..digits).rev() {
        let nibble = ((value >> (u32::from(shift) * 4)) & 0xF) as usize;
        out.push(u16::from(HEX[nibble]));
    }
}

fn push_literal_code_point(cp: u32, out: &mut Vec<u16>) {
    if cp <= 0xFFFF {
        out.push(cp as u16);
        return;
    }
    let adjusted = cp - 0x1_0000;
    out.push(HIGH_SURROGATE_START + ((adjusted >> 10) as u16));
    out.push(LOW_SURROGATE_START + ((adjusted & 0x3FF) as u16));
}

#[cfg(test)]
#[path = "regexp_cache_tests.rs"]
mod tests;
