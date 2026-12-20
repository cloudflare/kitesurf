// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 RegExp compilation, bounded LRU cache, and UTF-16-safe matching.

use std::collections::VecDeque;
use std::ops::Range;
use std::rc::Rc;

use crate::error::{ErrorKind, JsError};
use crate::heap::Heap;
use crate::parser::RegExpFlags;
use crate::value::StringId;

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

/// A validated, compiled pattern with metadata for JS match results.
#[derive(Debug)]
pub struct CompiledRegExp {
    regex: regress::Regex,
    flags: RegExpFlags,
    named_groups: Rc<[(Box<str>, u32)]>,
}

impl CompiledRegExp {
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

    /// Matches against a Rust UTF-8 string; offsets are UTF-16 code units.
    pub fn exec_str(&self, text: &str, start: u32) -> Option<RegExpMatch> {
        let ascii = text.is_ascii();
        let start_byte = utf16_index_to_byte(text, start, ascii)?;
        let raw = self.regex.find_from(text, start_byte).next()?;
        if self.is_sticky() && raw.range.start != start_byte {
            return None;
        }
        Some(self.build_from_raw(&raw, |range| byte_range_to_utf16(text, range, ascii)))
    }

    /// Matches against lossless UTF-16 code units; offsets are code units.
    pub fn exec_utf16(&self, units: &[u16], start: u32) -> Option<RegExpMatch> {
        let start_index = usize::try_from(start).ok()?;
        if start_index > units.len() {
            return None;
        }
        let raw = if self.unicode_input() {
            self.regex.find_from_utf16(units, start_index).next()?
        } else {
            self.regex.find_from_ucs2(units, start_index).next()?
        };
        if self.is_sticky() && raw.range.start != start_index {
            return None;
        }
        Some(self.build_from_raw(&raw, |range| range.start as u32..range.end as u32))
    }

    /// Matches a heap string, using Latin-1 UTF-8 input when lossless.
    pub fn exec_heap(&self, heap: &mut Heap, input: StringId, start: u32) -> Option<RegExpMatch> {
        if let Some(bytes) = heap.strings.as_latin1(input) {
            if bytes.is_ascii() {
                let text = core::str::from_utf8(bytes).ok()?;
                return self.exec_str(text, start);
            }
            let text: String = bytes.iter().map(|&byte| char::from(byte)).collect();
            return self.exec_str(&text, start);
        }
        let units = heap.strings.code_units(input);
        self.exec_utf16(&units, start)
    }

    fn unicode_input(&self) -> bool {
        self.flags.0 & (RegExpFlags::UNICODE | RegExpFlags::UNICODE_SETS) != 0
    }

    fn build_from_raw<F>(&self, raw: &regress::Match, map: F) -> RegExpMatch
    where
        F: Fn(&Range<usize>) -> Range<u32>,
    {
        let range = map(&raw.range);
        let captures = raw
            .captures
            .iter()
            .map(|capture| capture.as_ref().map(&map))
            .collect();
        self.build_match(range, captures)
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
    parse_regexp_flags_units(&heap.strings.code_units(flags))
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
    let mut escaped = false;
    let mut in_class = false;
    for &unit in pattern {
        if escaped {
            escaped = false;
            push_source_unit(unit, &mut out);
            continue;
        }
        if unit == u16::from(b'\\') {
            escaped = true;
            out.push(unit);
            continue;
        }
        if unit == u16::from(b'[') && !in_class {
            in_class = true;
            out.push(unit);
            continue;
        }
        if unit == u16::from(b']') && in_class {
            in_class = false;
            out.push(unit);
            continue;
        }
        if unit == u16::from(b'/') && !in_class {
            out.push(u16::from(b'\\'));
            out.push(unit);
            continue;
        }
        push_source_unit(unit, &mut out);
    }
    out
}

fn push_source_unit(unit: u16, out: &mut Vec<u16>) {
    match unit {
        0x000A => out.extend("\\n".encode_utf16()),
        0x000D => out.extend("\\r".encode_utf16()),
        0x2028 => out.extend("\\u2028".encode_utf16()),
        0x2029 => out.extend("\\u2029".encode_utf16()),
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

fn compile_regexp(pattern: &[u16], flags: RegExpFlags) -> Result<CompiledRegExp, JsError> {
    let unicode = flags.0 & (RegExpFlags::UNICODE | RegExpFlags::UNICODE_SETS) != 0;
    let regress_flags = regress::Flags {
        icase: flags.0 & RegExpFlags::IGNORE_CASE != 0,
        multiline: flags.0 & RegExpFlags::MULTILINE != 0,
        dot_all: flags.0 & RegExpFlags::DOT_ALL != 0,
        no_opt: false,
        unicode,
        unicode_sets: flags.0 & RegExpFlags::UNICODE_SETS != 0,
    };
    let codepoints = pattern_codepoints(pattern, unicode);
    let regex =
        regress::Regex::from_unicode(codepoints.iter().copied(), regress_flags).map_err(|err| {
            JsError::new(
                ErrorKind::SyntaxError,
                format!("Invalid regular expression: {err}"),
            )
        })?;
    let named = scan_named_groups(pattern, flags.0 & RegExpFlags::UNICODE_SETS != 0);
    Ok(CompiledRegExp {
        regex,
        flags,
        named_groups: named.into(),
    })
}

fn pattern_codepoints(units: &[u16], unicode: bool) -> Vec<u32> {
    if !unicode {
        return units.iter().map(|&unit| u32::from(unit)).collect();
    }
    let mut out = Vec::with_capacity(units.len());
    let mut index = 0usize;
    while index < units.len() {
        let unit = units[index];
        if is_high_surrogate(unit)
            && let Some(&low) = units.get(index + 1)
            && is_low_surrogate(low)
        {
            let scalar = 0x1_0000
                + (u32::from(unit - HIGH_SURROGATE_START) << 10)
                + u32::from(low - LOW_SURROGATE_START);
            out.push(scalar);
            index += 2;
            continue;
        }
        out.push(u32::from(unit));
        index += 1;
    }
    out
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
    let mut name = String::new();
    let mut index = start;
    while index < pattern.len() {
        let unit = pattern[index];
        index += 1;
        if unit == u16::from(b'>') {
            let boxed = if name.is_empty() {
                None
            } else {
                Some(name.into_boxed_str())
            };
            return (boxed, index);
        }
        if unit == u16::from(b'\\') {
            let (ch, next) = decode_name_escape(pattern, index);
            if let Some(ch) = ch {
                name.push(ch);
            }
            index = next;
            continue;
        }
        if is_high_surrogate(unit)
            && let Some(&low) = pattern.get(index)
            && is_low_surrogate(low)
        {
            let scalar = 0x1_0000
                + (u32::from(unit - HIGH_SURROGATE_START) << 10)
                + u32::from(low - LOW_SURROGATE_START);
            if let Some(ch) = char::from_u32(scalar) {
                name.push(ch);
            }
            index += 1;
            continue;
        }
        if let Some(ch) = char::from_u32(u32::from(unit)) {
            name.push(ch);
        }
    }
    (None, index)
}

fn decode_name_escape(pattern: &[u16], index: usize) -> (Option<char>, usize) {
    if pattern.get(index).copied() != Some(u16::from(b'u')) {
        let next = (index + 1).min(pattern.len());
        let ch = pattern
            .get(index)
            .and_then(|&unit| char::from_u32(u32::from(unit)));
        return (ch, next);
    }
    let mut cursor = index + 1;
    let braced = pattern.get(cursor).copied() == Some(u16::from(b'{'));
    if braced {
        cursor += 1;
    }
    let limit = if braced { 6 } else { 4 };
    let mut value = 0u32;
    let mut digits = 0u8;
    while let Some(unit) = pattern.get(cursor).copied() {
        if braced && unit == u16::from(b'}') {
            cursor += 1;
            return (
                (digits > 0).then(|| char::from_u32(value)).flatten(),
                cursor,
            );
        }
        let Some(digit) = hex_value(unit) else {
            break;
        };
        value = (value << 4) | digit;
        digits += 1;
        cursor += 1;
        if digits > limit || value > 0x10_FFFF {
            return (None, cursor);
        }
    }
    if braced || digits == 0 {
        return (None, cursor);
    }
    (char::from_u32(value), cursor)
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

fn is_high_surrogate(unit: u16) -> bool {
    (HIGH_SURROGATE_START..=HIGH_SURROGATE_END).contains(&unit)
}

fn is_low_surrogate(unit: u16) -> bool {
    (LOW_SURROGATE_START..=LOW_SURROGATE_END).contains(&unit)
}

fn utf16_index_to_byte(text: &str, index: u32, ascii: bool) -> Option<usize> {
    if ascii {
        let byte = index as usize;
        return (byte <= text.len()).then_some(byte);
    }
    let mut units = 0u32;
    for (byte, ch) in text.char_indices() {
        if units == index {
            return Some(byte);
        }
        if units > index {
            return None;
        }
        units = units.saturating_add(ch.len_utf16() as u32);
    }
    (units == index).then_some(text.len())
}

fn byte_to_utf16(text: &str, byte: usize, ascii: bool) -> u32 {
    if ascii {
        return byte as u32;
    }
    let mut units = 0u32;
    for (index, ch) in text.char_indices() {
        if index >= byte {
            break;
        }
        units += ch.len_utf16() as u32;
    }
    units
}

fn byte_range_to_utf16(text: &str, range: &Range<usize>, ascii: bool) -> Range<u32> {
    let start = byte_to_utf16(text, range.start, ascii);
    let end = byte_to_utf16(text, range.end, ascii);
    start..end
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    fn flags(bits: u16) -> RegExpFlags {
        RegExpFlags(bits)
    }

    fn heap_text(heap: &Heap, id: StringId) -> String {
        String::from_utf16_lossy(&heap.strings.code_units(id))
    }

    fn match_range(result: Option<RegExpMatch>) -> Range<u32> {
        result.expect("match").range
    }

    fn exec_at(
        cache: &mut RegExpCache,
        heap: &mut Heap,
        pattern: &str,
        bits: u16,
        input: StringId,
        start: u32,
    ) -> Option<RegExpMatch> {
        let pattern = heap.strings.intern_str(pattern);
        cache
            .exec(heap, pattern, flags(bits), input, start)
            .expect("exec")
    }

    fn assert_escape(heap: &mut Heap, input: StringId, expected: &str) {
        let escaped = escape_regexp_pattern(heap, input);
        assert_eq!(heap_text(heap, escaped), expected);
    }

    #[test]
    fn flags_parse_validate_and_sort() {
        let parsed = parse_regexp_flags("yusimg").expect("valid flags");
        assert_eq!(regexp_flags_to_string(parsed), "gimsuy");
        assert_eq!(
            parse_regexp_flags("dgy").expect("valid flags").0,
            RegExpFlags::HAS_INDICES | RegExpFlags::GLOBAL | RegExpFlags::STICKY
        );
        for bad in ["gg", "uv", "vu", "z", "é", "ggim"] {
            let err = parse_regexp_flags(bad).expect_err("must reject");
            assert_eq!(err.kind, ErrorKind::SyntaxError);
        }
        let dup = parse_regexp_flags_units(&[u16::from(b'g'), u16::from(b'g')]);
        assert_eq!(dup.expect_err("dup").kind, ErrorKind::SyntaxError);
        assert!(validate_regexp_flags(flags(0x8000)).is_err());
        let both = RegExpFlags::UNICODE | RegExpFlags::UNICODE_SETS;
        assert!(validate_regexp_flags(flags(both)).is_err());
        let mut cache = RegExpCache::new();
        let compiled = cache.compile(&units("a"), flags(RegExpFlags::UNICODE_SETS));
        assert!(compiled.is_ok());
    }

    #[test]
    fn cache_reuses_hits_and_evicts_lru_at_capacity() {
        let mut cache = RegExpCache::new();
        let plain = flags(0);
        let cold = cache.compile(&units("a"), plain).expect("compile");
        let p0 = cache.compile(&units("p0"), plain).expect("compile");
        for index in 1..(REGEXP_CACHE_CAPACITY - 1) {
            let pattern = format!("p{index}");
            cache.compile(&units(&pattern), plain).expect("compile");
        }
        assert_eq!(cache.len(), REGEXP_CACHE_CAPACITY);
        let hit = cache.compile(&units("a"), plain).expect("hit");
        assert!(Rc::ptr_eq(&cold, &hit));
        cache.compile(&units("p63"), plain).expect("compile");
        assert_eq!(cache.len(), REGEXP_CACHE_CAPACITY);
        let p0_again = cache.compile(&units("p0"), plain).expect("compile");
        assert!(!Rc::ptr_eq(&p0, &p0_again));
        let hit_again = cache.compile(&units("a"), plain).expect("hit");
        assert!(Rc::ptr_eq(&cold, &hit_again));
        let insensitive = cache
            .compile(&units("a"), flags(RegExpFlags::IGNORE_CASE))
            .expect("compile");
        assert!(!Rc::ptr_eq(&cold, &insensitive));
    }

    #[test]
    fn match_returns_captures_named_indices_and_sticky() {
        let mut bad_cache = RegExpCache::new();
        let err = bad_cache
            .compile(&units("("), flags(0))
            .expect_err("bad group");
        assert_eq!(err.kind, ErrorKind::SyntaxError);
        assert!(bad_cache.is_empty());
        let mut heap = Heap::new();
        let mut cache = RegExpCache::new();
        let input = heap.strings.intern_str("2026-12");
        let pattern = r"(?<year>\d{4})-(?<month>\d{2})";
        let matched = exec_at(&mut cache, &mut heap, pattern, 0, input, 0).expect("match");
        assert_eq!(matched.range, 0..7);
        assert_eq!(matched.captures, vec![Some(0..4), Some(5..7)]);
        assert_eq!(matched.named_groups.len(), 2);
        assert_eq!(matched.named_groups[0].0.as_ref(), "year");
        assert_eq!(matched.named_groups[0].1, 1);
        assert_eq!(matched.named_groups[1].0.as_ref(), "month");
        assert_eq!(matched.named_groups[1].1, 2);
        assert_eq!(matched.named_group_range("month"), Some(5..7));
        assert_eq!(matched.group_range(0), Some(0..7));
        assert!(matched.indices.is_none());

        let input = heap.strings.intern_str("ac");
        let indexed = exec_at(
            &mut cache,
            &mut heap,
            "(a)(b)?",
            RegExpFlags::HAS_INDICES,
            input,
            0,
        )
        .expect("match");
        assert_eq!(indexed.range, 0..1);
        assert_eq!(indexed.captures, vec![Some(0..1), None]);
        let expected = [Some(0..1), Some(0..1), None];
        assert_eq!(indexed.indices.as_deref(), Some(&expected[..]));

        let sticky = RegExpFlags::STICKY;
        let input = heap.strings.intern_str("ab");
        assert!(exec_at(&mut cache, &mut heap, "b", sticky, input, 0).is_none());
        let at_one = exec_at(&mut cache, &mut heap, "b", sticky, input, 1).expect("match");
        assert_eq!(at_one.range, 1..2);
    }

    #[test]
    fn latin1_fast_path_keeps_utf16_offsets() {
        let mut heap = Heap::new();
        let mut cache = RegExpCache::new();
        let latin = heap.strings.intern_str("café");
        let matched = exec_at(&mut cache, &mut heap, "é", 0, latin, 0).expect("match");
        assert_eq!(matched.range, 3..4);
        let ascii = heap.strings.intern_str("abc");
        let matched = exec_at(&mut cache, &mut heap, "b", 0, ascii, 0).expect("match");
        assert_eq!(matched.range, 1..2);
    }

    #[test]
    fn utf16_and_str_paths_handle_non_bmp_and_lone_surrogates() {
        let mut heap = Heap::new();
        let mut cache = RegExpCache::new();
        let emoji_input = heap.strings.intern_str("a😀b");
        let unicode = RegExpFlags::UNICODE;
        let matched = exec_at(&mut cache, &mut heap, "😀", unicode, emoji_input, 0);
        assert_eq!(match_range(matched), 1..3);
        let matched = exec_at(&mut cache, &mut heap, "b", 0, emoji_input, 0);
        assert_eq!(match_range(matched), 3..4);

        let lone = heap.strings.intern_utf16(&[0x0061, 0xD800, 0x0062]);
        let matched = exec_at(&mut cache, &mut heap, "a.b", 0, lone, 0);
        assert_eq!(match_range(matched), 0..3);

        let greek = heap.strings.intern_str("αβγ");
        assert!(heap.strings.is_utf16(greek));
        let matched = exec_at(&mut cache, &mut heap, "β", 0, greek, 0);
        assert_eq!(match_range(matched), 1..2);

        let compiled = cache.compile(&units("b"), flags(0)).expect("compile");
        assert_eq!(compiled.exec_str("a😀b", 0).expect("match").range, 3..4);
        assert!(compiled.exec_str("a😀b", 2).is_none());
    }

    #[test]
    fn advance_string_index_handles_surrogate_pairs() {
        let units = [0xD83D, 0xDE00, 0x0041, 0xD800];
        assert_eq!(advance_string_index(&units, 0, false), 1);
        assert_eq!(advance_string_index(&units, 0, true), 2);
        assert_eq!(advance_string_index(&units, 2, true), 3);
        assert_eq!(advance_string_index(&units, 3, true), 4);
        assert_eq!(advance_string_index(&units, 3, false), 4);
        assert_eq!(advance_string_index(&[0x0041], 0, true), 1);
    }

    #[test]
    fn escape_regexp_pattern_matches_es2025_escape() {
        let mut heap = Heap::new();
        let pair = heap.strings.intern_utf16(&[0x0041, 0xD800, 0xDC00]);
        assert_escape(&mut heap, pair, "\\x41𐀀");
        let lone = heap.strings.intern_utf16(&[0x0041, 0xD800, 0x0042]);
        assert_escape(&mut heap, lone, "\\x41\\ud800B");
        let cases = [
            ("The Quick Brown Fox", r"\x54he\x20Quick\x20Brown\x20Fox"),
            ("1a-b=c", r"\x31a\x2db\x3dc"),
            ("^*$\\.+?()[]{}|/", r"\^\*\$\\\.\+\?\(\)\[\]\{\}\|\/"),
            (" \t\n\r\u{000b}\u{000c}", r"\x20\t\n\r\v\f"),
            ("\u{00a0}\u{2028}é😀_", r"\xa0\u2028é😀_"),
        ];
        for (input, expected) in cases {
            let input = heap.strings.intern_str(input);
            assert_escape(&mut heap, input, expected);
        }
    }

    #[test]
    fn regexp_source_escaping_matches_es2025() {
        let mut heap = Heap::new();
        let cases = [
            ("", "(?:)"),
            ("/[/]", r"\/[/]"),
            ("a\nb\rc\u{2028}d\u{2029}e\\/", r"a\nb\rc\u2028d\u2029e\/"),
        ];
        for (input, expected) in cases {
            let input = heap.strings.intern_str(input);
            let source = escape_regexp_source(&mut heap, input);
            assert_eq!(heap_text(&heap, source), expected);
        }
    }
}
