// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 RegExp compilation, bounded LRU cache, and UTF-16-safe matching.

use std::collections::VecDeque;
use std::ops::Range;
use std::rc::Rc;

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError};
use crate::heap::{Heap, RegExpData};
use crate::parser::RegExpFlags;
use crate::shape::{DictObject, PropertyFlags};
use crate::string::TextView;
use crate::value::{StringId, Value};
use crate::vm::Vm;

mod decode;
mod legacy_case;
mod one_position;
#[cfg(test)]
pub(crate) use one_position::WORTH_COMPILING;
use one_position::{OnePosition, Outline, without_added_group};

/// Maximum number of compiled patterns retained by the LRU cache.
pub const REGEXP_CACHE_CAPACITY: usize = 64;

const ALL_FLAGS: u16 = RegExpFlags::HAS_INDICES
    | RegExpFlags::GLOBAL
    | RegExpFlags::IGNORE_CASE
    | RegExpFlags::MULTILINE
    | RegExpFlags::DOT_ALL
    | RegExpFlags::UNICODE
    | RegExpFlags::UNICODE_SETS
    | RegExpFlags::STICKY;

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
        self.left = self.left.saturating_sub(used);
        self.used = self.used.saturating_add(used);
        self.exhausted |= exhausted;
        found
    }

    /// A search that ran out of steps has decided nothing. It ends the script like an endless
    /// loop, because reporting it as a failed match would be a wrong answer.
    pub(crate) fn charge(&self, vm: &mut Vm) -> Result<(), JsError> {
        if vm.fuel == u64::MAX {
            return Ok(());
        }
        if self.exhausted {
            return Err(vm.exhaust_fuel());
        }
        vm.charge_regex_work(self.used)
    }
}

/// A validated, compiled pattern with metadata for JS match results.
#[derive(Debug)]
pub struct CompiledRegExp {
    pub(super) regex: regress::Regex,
    flags: RegExpFlags,
    named_groups: Rc<[(Box<str>, u32)]>,
    needs_units: bool,
    anchored: bool,
    pub(super) one_position: Option<OnePosition>,
}

impl CompiledRegExp {
    pub(crate) fn compile(pattern: &[u16], flags: RegExpFlags) -> Result<Self, JsError> {
        compile_regexp(pattern, validate_regexp_flags(flags)?)
    }

    /// Whether subjects have to be read as UTF-16 even when they are ASCII. regress fails a loop
    /// over a lone surrogate on UTF-8 text, also where zero repetitions would match.
    pub(crate) fn needs_units(&self) -> bool {
        self.needs_units
    }

    /// Returns the flags this pattern was compiled with.
    #[inline]
    pub fn flags(&self) -> RegExpFlags {
        self.flags
    }

    /// Returns named groups as `(name, 1-based capture index)`.
    #[inline]
    pub fn named_groups(&self) -> &[(Box<str>, u32)] {
        &self.named_groups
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

    pub(crate) fn exec_view(
        &self,
        text: TextView<'_>,
        start: u32,
        steps: &mut Steps,
    ) -> Option<RegExpMatch> {
        let left = text.len().checked_sub(start as usize)?;
        let once = self.one_position.as_ref();
        let once = once.filter(|_| left >= one_position::WORTH_COMPILING);
        let once = once.and_then(OnePosition::program);
        self.exec_with(once, text, start as usize, steps)
    }

    /// Matches with `once`, the program for one position, if the caller has decided to use it.
    /// `start` must be in the text.
    pub(crate) fn exec_with(
        &self,
        once: Option<&regress::Regex>,
        text: TextView<'_>,
        mut start: usize,
        steps: &mut Steps,
    ) -> Option<RegExpMatch> {
        if self.unicode_input() {
            start = text.character_start(start);
        }
        if self.anchored && start > 0 {
            return None;
        }
        let raw = match once {
            Some(program) => without_added_group(self.find(program, text, start, steps)?)?,
            None => self.find(&self.regex, text, start, steps)?,
        };
        if self.is_sticky() && raw.range.start != start {
            return None;
        }
        Some(self.build_from_raw(raw))
    }

    fn find(
        &self,
        program: &regress::Regex,
        text: TextView<'_>,
        start: usize,
        steps: &mut Steps,
    ) -> Option<regress::Match> {
        let found = steps.run(|budget| match text {
            TextView::Ascii(text) => program.find_from_with_budget(text, start, budget),
            TextView::Wide(units) if self.unicode_input() => {
                program.find_from_utf16_with_budget(units, start, budget)
            }
            TextView::Wide(units) => program.find_from_ucs2_with_budget(units, start, budget),
        });
        // regress goes from position to position, so where it stopped says how many it tried. The
        // exception is a pattern that starts with an open loop such as `a+`, which skips some.
        #[cfg(test)]
        POSITIONS_TRIED.with(|count| {
            let last = found.as_ref().map_or(text.len(), |found| found.range.start);
            count.set(count.get() + last - start + 1);
        });
        found
    }

    fn exec_stored(
        &self,
        heap: &mut Heap,
        input: StringId,
        start: u32,
        steps: &mut Steps,
    ) -> Option<RegExpMatch> {
        heap.strings.with_view(input, self.needs_units, |text| {
            self.exec_view(text, start, steps)
        })
    }

    /// Matches a heap string from `start` without a limit, for callers that have no VM. Offsets
    /// are UTF-16 code units, whichever way the heap stores the text.
    pub fn exec_heap(&self, heap: &mut Heap, input: StringId, start: u32) -> Option<RegExpMatch> {
        self.exec_stored(heap, input, start, &mut Steps::new(u64::MAX))
    }

    /// Matches a heap string while charging the VM's native fuel budget. Scripts must always
    /// come this way, because a page can write a pattern that never finishes.
    pub fn exec_heap_vm(
        &self,
        vm: &mut Vm,
        input: StringId,
        start: u32,
    ) -> Result<Option<RegExpMatch>, JsError> {
        let mut steps = Steps::of(vm);
        let matched = self.exec_stored(&mut vm.heap, input, start, &mut steps);
        steps.charge(vm)?;
        Ok(matched)
    }

    fn unicode_input(&self) -> bool {
        self.flags.0 & (RegExpFlags::UNICODE | RegExpFlags::UNICODE_SETS) != 0
    }

    fn build_from_raw(&self, raw: regress::Match) -> RegExpMatch {
        let index = |range: Range<usize>| range.start as u32..range.end as u32;
        let captures = raw.captures.into_iter();
        self.build_match(
            index(raw.range),
            captures.map(|capture| capture.map(index)).collect(),
        )
    }

    fn build_match(&self, range: Range<u32>, captures: Vec<Option<Range<u32>>>) -> RegExpMatch {
        let indices = if self.has_indices() {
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
            named_groups: Rc::clone(&self.named_groups),
            indices,
        }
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
    /// Creates an empty cache.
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
        if let Some(position) = self.find_entry(pattern, flags)
            && let Some(entry) = self.entries.remove(position)
        {
            let compiled = Rc::clone(&entry.compiled);
            self.entries.push_back(entry);
            return Ok(compiled);
        }
        let compiled = Rc::new(compile_regexp(pattern, flags)?);
        self.insert_entry(pattern, flags, Rc::clone(&compiled));
        Ok(compiled)
    }

    /// Compiles a pattern held in the heap with validated flags.
    pub fn compile_heap(
        &mut self,
        heap: &Heap,
        pattern: StringId,
        flags: RegExpFlags,
    ) -> Result<Rc<CompiledRegExp>, JsError> {
        let units = heap.strings.code_units(pattern);
        self.compile(&units, flags)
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
        let compiled = self.compile_heap(heap, pattern, flags)?;
        Ok(compiled.exec_heap(heap, input, start))
    }

    fn find_entry(&self, pattern: &[u16], flags: RegExpFlags) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| entry.flags == flags && entry.pattern.as_ref() == pattern)
    }

    fn insert_entry(&mut self, pattern: &[u16], flags: RegExpFlags, compiled: Rc<CompiledRegExp>) {
        if self.entries.len() >= REGEXP_CACHE_CAPACITY {
            self.entries.pop_front();
        }
        self.entries.push_back(CacheEntry {
            pattern: pattern.into(),
            flags,
            compiled,
        });
    }
}

/// Parses and validates ES2025 RegExp flags from a Rust string.
pub fn parse_regexp_flags(flags: &str) -> Result<RegExpFlags, JsError> {
    let mut bits = 0u16;
    for ch in flags.chars() {
        if !ch.is_ascii() {
            return Err(invalid_flags());
        }
        add_flag(&mut bits, ch as u16)?;
    }
    validate_regexp_flags(RegExpFlags(bits))
}

/// Parses and validates ES2025 RegExp flags from UTF-16 code units.
pub fn parse_regexp_flags_units(flags: &[u16]) -> Result<RegExpFlags, JsError> {
    let mut bits = 0u16;
    for &unit in flags {
        add_flag(&mut bits, unit)?;
    }
    validate_regexp_flags(RegExpFlags(bits))
}

/// Parses and validates flags from a heap string.
pub fn parse_regexp_flags_from_heap(heap: &Heap, flags: StringId) -> Result<RegExpFlags, JsError> {
    let mut bits = 0u16;
    for index in 0..heap.strings.len(flags) {
        let unit = heap.strings.code_unit_at(flags, index);
        add_flag(&mut bits, unit.ok_or_else(invalid_flags)?)?;
    }
    validate_regexp_flags(RegExpFlags(bits))
}

/// The atom of `lastIndex`, which every new RegExp and every match needs. The heap remembers it,
/// so it is only looked up by its text once.
pub(crate) fn last_index_atom(vm: &mut Vm) -> Atom {
    let lookups = &mut vm.heap.regexp_lookups;
    *lookups
        .last_index
        .get_or_insert_with(|| vm.atoms.intern("lastIndex"))
}

/// Builds the own-property dictionary for a new `RegExp` instance.
pub(crate) fn new_regexp_dict(atom: Atom) -> DictObject {
    let mut dict = DictObject::new();
    dict.insert(
        atom,
        PropertyFlags::WRITABLE,
        Value::from_i32(0),
        Value::UNDEFINED,
    );
    dict
}

/// Allocates the data payload and `lastIndex` dictionary of a literal `RegExp`.
pub(crate) fn alloc_regexp_literal(
    vm: &mut Vm,
    source: StringId,
    flags: StringId,
) -> Result<(u32, u64), JsError> {
    let bits = parse_regexp_flags_from_heap(&vm.heap, flags)?;
    let atom = last_index_atom(vm);
    let aux = vm.heap.alloc_dict(new_regexp_dict(atom)).raw();
    let data = RegExpData::new(source, flags, bits.0);
    let index = vm.heap.regexps.alloc_raw(data);
    Ok((aux, u64::from(index)))
}

/// Returns the canonical flag string in `dgimsuvy` order.
pub fn regexp_flags_to_string(flags: RegExpFlags) -> String {
    const TABLE: [(u16, char); 8] = [
        (RegExpFlags::HAS_INDICES, 'd'),
        (RegExpFlags::GLOBAL, 'g'),
        (RegExpFlags::IGNORE_CASE, 'i'),
        (RegExpFlags::MULTILINE, 'm'),
        (RegExpFlags::DOT_ALL, 's'),
        (RegExpFlags::UNICODE, 'u'),
        (RegExpFlags::UNICODE_SETS, 'v'),
        (RegExpFlags::STICKY, 'y'),
    ];
    let mut out = String::new();
    for (bit, ch) in TABLE {
        if flags.0 & bit != 0 {
            out.push(ch);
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

/// Escapes a heap string for literal use in a RegExp (`RegExp.escape`).
pub fn escape_regexp_pattern(heap: &mut Heap, input: StringId) -> StringId {
    let units = heap.strings.code_units(input);
    let escaped = escape_regexp_pattern_units(&units);
    heap.strings.intern_utf16(&escaped)
}

/// Escapes UTF-16 code units for literal use in a RegExp (`RegExp.escape`).
pub fn escape_regexp_pattern_units(units: &[u16]) -> Vec<u16> {
    let mut out = Vec::with_capacity(units.len());
    let mut index = 0usize;
    let mut first = true;
    while index < units.len() {
        let unit = units[index];
        if is_high_surrogate(unit)
            && let Some(&low) = units.get(index + 1)
            && is_low_surrogate(low)
        {
            let scalar = 0x1_0000
                + (u32::from(unit - HIGH_SURROGATE_START) << 10)
                + u32::from(low - LOW_SURROGATE_START);
            push_code_point_escape(scalar, first, &mut out);
            first = false;
            index += 2;
            continue;
        }
        if is_high_surrogate(unit) || is_low_surrogate(unit) {
            push_hex_escape(&mut out, u16::from(b'u'), u32::from(unit), 4);
            first = false;
            index += 1;
            continue;
        }
        push_code_point_escape(u32::from(unit), first, &mut out);
        first = false;
        index += 1;
    }
    out
}

/// Returns the escaped pattern source for `RegExp.prototype.source`.
pub fn escape_regexp_source(heap: &mut Heap, pattern: StringId) -> StringId {
    let units = heap.strings.code_units(pattern);
    let escaped = escape_regexp_source_units(&units);
    heap.strings.intern_utf16(&escaped)
}

/// Escapes pattern UTF-16 code units as required for `.source`.
pub fn escape_regexp_source_units(pattern: &[u16]) -> Vec<u16> {
    if pattern.is_empty() {
        return "(?:)".encode_utf16().collect();
    }
    let mut out = Vec::with_capacity(pattern.len());
    let mut in_class = false;
    let mut index = 0usize;
    while index < pattern.len() {
        let unit = pattern[index];
        if unit == u16::from(b'\\') {
            if let Some(&next) = pattern.get(index + 1) {
                if is_line_terminator_unit(next) {
                    push_source_unit(next, &mut out);
                    index += 2;
                    continue;
                }
                out.push(unit);
                out.push(next);
                index += 2;
                continue;
            }
            out.push(unit);
            index += 1;
            continue;
        }
        if unit == u16::from(b'[') && !in_class {
            in_class = true;
            out.push(unit);
            index += 1;
            continue;
        }
        if unit == u16::from(b']') && in_class {
            in_class = false;
            out.push(unit);
            index += 1;
            continue;
        }
        if unit == u16::from(b'/') && !in_class {
            out.push(u16::from(b'\\'));
            out.push(unit);
            index += 1;
            continue;
        }
        if is_high_surrogate(unit)
            && let Some(&low) = pattern.get(index + 1)
            && is_low_surrogate(low)
        {
            out.push(unit);
            out.push(low);
            index += 2;
            continue;
        }
        push_source_unit(unit, &mut out);
        index += 1;
    }
    out
}

fn is_line_terminator_unit(unit: u16) -> bool {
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

fn invalid_flags() -> JsError {
    JsError::new(ErrorKind::SyntaxError, "Invalid regular expression flags")
}

fn add_flag(bits: &mut u16, unit: u16) -> Result<(), JsError> {
    let bit = match unit {
        0x64 => RegExpFlags::HAS_INDICES,
        0x67 => RegExpFlags::GLOBAL,
        0x69 => RegExpFlags::IGNORE_CASE,
        0x6D => RegExpFlags::MULTILINE,
        0x73 => RegExpFlags::DOT_ALL,
        0x75 => RegExpFlags::UNICODE,
        0x76 => RegExpFlags::UNICODE_SETS,
        0x79 => RegExpFlags::STICKY,
        _ => return Err(invalid_flags()),
    };
    if *bits & bit != 0 {
        return Err(invalid_flags());
    }
    *bits |= bit;
    Ok(())
}

fn validate_regexp_flags(flags: RegExpFlags) -> Result<RegExpFlags, JsError> {
    if flags.0 & !ALL_FLAGS != 0 {
        return Err(invalid_flags());
    }
    let both_unicode =
        flags.0 & RegExpFlags::UNICODE != 0 && flags.0 & RegExpFlags::UNICODE_SETS != 0;
    if both_unicode {
        return Err(invalid_flags());
    }
    Ok(flags)
}

#[cfg(test)]
thread_local! {
    static FULL_REGEX_COMPILES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static VALIDATE_REGEXP_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static POSITIONS_TRIED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The text positions at which regress tried a pattern on this thread, and the patterns it
/// compiled, since the last call.
#[cfg(test)]
pub(crate) fn take_regress_work() -> (usize, usize) {
    let positions = POSITIONS_TRIED.with(|count| count.replace(0));
    (
        positions,
        FULL_REGEX_COMPILES.with(|count| count.replace(0)),
    )
}

/// Validates a pattern and flags without optimizing or emitting the regex.
pub fn validate_regexp(pattern: &[u16], flags: RegExpFlags) -> Result<(), JsError> {
    #[cfg(test)]
    VALIDATE_REGEXP_CALLS.with(|count| count.set(count.get() + 1));
    let flags = validate_regexp_flags(flags)?;
    let unicode = flags.0 & (RegExpFlags::UNICODE | RegExpFlags::UNICODE_SETS) != 0;
    let regress_flags = regress_flags(flags, unicode);
    let codepoints = decode::decode_pattern(pattern, flags)?;
    regress::backends::try_parse(codepoints.iter().copied(), regress_flags)
        .map(|_| ())
        .map_err(|err| {
            JsError::new(
                ErrorKind::SyntaxError,
                format!("Invalid regular expression: {err}"),
            )
        })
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

fn compile_regexp(pattern: &[u16], flags: RegExpFlags) -> Result<CompiledRegExp, JsError> {
    let unicode = flags.0 & (RegExpFlags::UNICODE | RegExpFlags::UNICODE_SETS) != 0;
    let regress_flags = regress_flags(flags, unicode);
    let codepoints = decode::decode_pattern(pattern, flags)?;
    let regex =
        regress::Regex::from_unicode(codepoints.iter().copied(), regress_flags).map_err(|err| {
            JsError::new(
                ErrorKind::SyntaxError,
                format!("Invalid regular expression: {err}"),
            )
        })?;
    #[cfg(test)]
    FULL_REGEX_COMPILES.with(|count| count.set(count.get() + 1));
    let named = scan_named_groups(pattern, flags.0 & RegExpFlags::UNICODE_SETS != 0);
    let needs_units = codepoints
        .iter()
        .any(|point| (0xD800..=0xDFFF).contains(point));
    let outline = Outline::of(&codepoints, flags);
    let once = outline.anchored || flags.0 & RegExpFlags::STICKY != 0;
    let one_position = once.then(|| OnePosition::new(codepoints, &outline, regress_flags));
    Ok(CompiledRegExp {
        regex,
        flags,
        named_groups: named.into(),
        needs_units,
        anchored: outline.anchored,
        one_position: one_position.flatten(),
    })
}

fn scan_named_groups(pattern: &[u16], unicode_sets: bool) -> Vec<(Box<str>, u32)> {
    let mut groups = Vec::new();
    let mut index = 0usize;
    let mut group_index = 0u32;
    let mut class_depth = 0u32;
    while index < pattern.len() {
        let unit = pattern[index];
        index += 1;
        if unit == u16::from(b'\\') {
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
        if matches!(pattern.get(index + 1).copied(), Some(u) if u == u16::from(b'=') || u == u16::from(b'!'))
        {
            continue;
        }
        group_index += 1;
        let (name, next_index) = read_group_name(pattern, index + 1);
        if let Some(name) = name {
            groups.push((name, group_index));
        }
        index = next_index;
    }
    groups
}

fn read_group_name(pattern: &[u16], start: usize) -> (Option<Box<str>>, usize) {
    let mut units: Vec<u16> = Vec::new();
    let mut index = start;
    while index < pattern.len() {
        let unit = pattern[index];
        index += 1;
        if unit == u16::from(b'>') {
            let name = String::from_utf16_lossy(&units);
            let boxed = if units.is_empty() {
                None
            } else {
                Some(name.into_boxed_str())
            };
            return (boxed, index);
        }
        if unit == u16::from(b'\\') {
            let (code, next) = decode_name_escape(pattern, index);
            if let Some(code) = code {
                push_group_name_unit(&mut units, code);
            }
            index = next;
            continue;
        }
        units.push(unit);
    }
    (None, index)
}

fn push_group_name_unit(units: &mut Vec<u16>, code: u32) {
    if code <= 0xFFFF {
        units.push(code as u16);
        return;
    }
    let adjusted = code - 0x1_0000;
    units.push(HIGH_SURROGATE_START + ((adjusted >> 10) as u16));
    units.push(LOW_SURROGATE_START + ((adjusted & 0x3FF) as u16));
}

fn decode_name_escape(pattern: &[u16], index: usize) -> (Option<u32>, usize) {
    if pattern.get(index).copied() != Some(u16::from(b'u')) {
        let next = (index + 1).min(pattern.len());
        let code = pattern.get(index).map(|&unit| u32::from(unit));
        return (code, next);
    }
    let mut cursor = index + 1;
    let braced = pattern.get(cursor).copied() == Some(u16::from(b'{'));
    if braced {
        cursor += 1;
    }
    let mut value = 0u32;
    let mut digits = 0u8;
    let mut overflow = false;
    while let Some(unit) = pattern.get(cursor).copied() {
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

fn push_code_point_escape(cp: u32, force_alnum: bool, out: &mut Vec<u16>) {
    if cp == u32::from(b'\\') || is_syntax_character(cp) {
        out.push(u16::from(b'\\'));
        push_literal_code_point(cp, out);
        return;
    }
    let named = match cp {
        0x0009 => Some("\\t"),
        0x000A => Some("\\n"),
        0x000B => Some("\\v"),
        0x000C => Some("\\f"),
        0x000D => Some("\\r"),
        _ => None,
    };
    if let Some(text) = named {
        out.extend(text.encode_utf16());
        return;
    }
    if is_regexp_whitespace(cp) {
        push_hex_escape(
            out,
            if cp <= 0xFF {
                u16::from(b'x')
            } else {
                u16::from(b'u')
            },
            cp,
            if cp <= 0xFF { 2 } else { 4 },
        );
        return;
    }
    if (0x21..=0x7E).contains(&cp) && cp != u32::from(b'_') {
        if is_ascii_alnum(cp) && !force_alnum {
            out.push(cp as u16);
        } else {
            push_hex_escape(out, u16::from(b'x'), cp, 2);
        }
        return;
    }
    push_literal_code_point(cp, out);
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

fn push_hex_escape(out: &mut Vec<u16>, prefix: u16, value: u32, digits: u8) {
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

pub(crate) fn is_high_surrogate(unit: u16) -> bool {
    (HIGH_SURROGATE_START..=HIGH_SURROGATE_END).contains(&unit)
}

pub(crate) fn is_low_surrogate(unit: u16) -> bool {
    (LOW_SURROGATE_START..=LOW_SURROGATE_END).contains(&unit)
}

#[cfg(test)]
#[path = "regexp_cache_tests.rs"]
mod tests;
