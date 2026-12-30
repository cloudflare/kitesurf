// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use core::ops::Range;
use alloc::vec::Vec;

use super::plain::{PlainRx, store_last_index_direct};
use super::*;
use crate::heap::RegExpProtocol;
use crate::string::{MAX_STRING_UNITS, SHORT_ASCII, StringArena, Text};

const META_LO: u64 =
    (1 << b'$') | (1 << b'(') | (1 << b')') | (1 << b'*') | (1 << b'+') | (1 << b'.') | (1 << b'?');
const META_HI: u64 = (1 << (b'[' - 64))
    | (1 << (b'\\' - 64))
    | (1 << (b']' - 64))
    | (1 << (b'^' - 64))
    | (1 << (b'{' - 64))
    | (1 << (b'|' - 64))
    | (1 << (b'}' - 64));

#[inline(always)]
fn is_plain_ascii_byte(b: u8) -> bool {
    if b >= 0x80 {
        return false;
    }
    let mask = if b < 64 { META_LO } else { META_HI };
    mask & (1u64 << (b & 63)) == 0
}

fn decode_ascii_escape(byte: u8) -> Option<u8> {
    match byte {
        b't' => Some(b'\t'),
        b'n' => Some(b'\n'),
        b'r' => Some(b'\r'),
        b'f' => Some(0x0C),
        b'v' => Some(0x0B),
        b'^' | b'$' | b'\\' | b'.' | b'*' | b'+' | b'?' | b'(' | b')' | b'[' | b']' | b'{'
        | b'}' | b'|' | b'/' | b'-' | b'#' | b'&' | b'\'' | b'"' => Some(byte),
        _ => None,
    }
}

#[inline(always)]
fn may_be_ascii_literal(strings: &StringArena, pat_id: Sid) -> bool {
    if !pat_id.is_gc_managed() {
        return pat_id != Sid::EMPTY && is_plain_ascii_byte((pat_id.0 - 1) as u8);
    }
    match strings.text(pat_id) {
        Some(Text::Latin1([first, rest @ ..])) => {
            is_plain_ascii_byte(*first)
                || (*first == b'\\'
                    && rest
                        .first()
                        .is_some_and(|&b| decode_ascii_escape(b).is_some()))
        }
        _ => false,
    }
}

fn decode_ascii_literal<'a>(pat: &'a [u8], buf: &'a mut [u8; 32]) -> Option<&'a [u8]> {
    if pat.is_empty() {
        return None;
    }
    if pat.iter().all(|&b| is_plain_ascii_byte(b)) {
        return Some(pat);
    }
    let mut i = 0usize;
    let mut out = 0usize;
    while i < pat.len() {
        if out >= buf.len() {
            return None;
        }
        let b = pat[i];
        if b == b'\\' {
            buf[out] = decode_ascii_escape(*pat.get(i + 1)?)?;
            out += 1;
            i += 2;
        } else if is_plain_ascii_byte(b) {
            buf[out] = b;
            out += 1;
            i += 1;
        } else {
            return None;
        }
    }
    (out > 0).then_some(&buf[..out])
}

enum LiteralOutcome {
    Miss,
    Hit { result: Sid, last: Range<u32> },
}

struct LiteralBuf {
    stack: [u8; 64],
    len: usize,
    heap: Vec<u8>,
    spilled: bool,
}

impl LiteralBuf {
    fn new(hint: usize) -> R<Self> {
        let mut heap = Vec::new();
        let spilled = hint > 64;
        if spilled && (hint > MAX_STRING_UNITS as usize || heap.try_reserve(hint).is_err()) {
            return Err(err(ErrorKind::RangeError, "Invalid string length"));
        }
        Ok(Self {
            stack: [0u8; 64],
            len: 0,
            heap,
            spilled,
        })
    }

    fn push(&mut self, bytes: &[u8]) -> R<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let total = self.len.saturating_add(bytes.len());
        if total > MAX_STRING_UNITS as usize {
            return Err(err(ErrorKind::RangeError, "Invalid string length"));
        }
        if !self.spilled && total <= 64 {
            self.stack[self.len..total].copy_from_slice(bytes);
            self.len = total;
            return Ok(());
        }
        if !self.spilled {
            let initial = total.max(256).min(MAX_STRING_UNITS as usize);
            if self.heap.try_reserve(initial).is_err() {
                return Err(err(ErrorKind::RangeError, "Invalid string length"));
            }
            self.heap.extend_from_slice(&self.stack[..self.len]);
            self.spilled = true;
        }
        let capacity = self.heap.capacity();
        if total > capacity {
            let target = total
                .max(capacity.saturating_mul(2))
                .min(MAX_STRING_UNITS as usize);
            let additional = target.saturating_sub(self.heap.len());
            if self.heap.try_reserve(additional).is_err() {
                return Err(err(ErrorKind::RangeError, "Invalid string length"));
            }
        }
        self.heap.extend_from_slice(bytes);
        self.len = total;
        Ok(())
    }

    fn finish(self, strings: &mut StringArena, both_ascii: bool) -> Sid {
        let out: &[u8] = if self.spilled {
            &self.heap
        } else {
            &self.stack[..self.len]
        };
        if both_ascii && out.len() <= SHORT_ASCII {
            let mut short = [0u8; SHORT_ASCII];
            short[..out.len()].copy_from_slice(out);
            return strings.alloc_short_ascii(short, out.len() as u8);
        }
        if self.spilled {
            if both_ascii {
                strings.adopt_ascii(self.heap)
            } else {
                strings.adopt_latin1(self.heap)
            }
        } else if both_ascii {
            strings.adopt_ascii(self.stack[..self.len].to_vec())
        } else {
            strings.intern_latin1(&self.stack[..self.len])
        }
    }
}

fn finish_vec(strings: &mut StringArena, out: Vec<u8>, both_ascii: bool) -> Sid {
    if both_ascii && out.len() <= SHORT_ASCII {
        let mut short = [0u8; SHORT_ASCII];
        short[..out.len()].copy_from_slice(&out);
        return strings.alloc_short_ascii(short, out.len() as u8);
    }
    if both_ascii {
        strings.adopt_ascii(out)
    } else {
        strings.adopt_latin1(out)
    }
}

enum ReplaceGlobal {
    Miss,
    Vec {
        out: Vec<u8>,
        last_start: usize,
        out_len: usize,
    },
    Buf {
        buf: LiteralBuf,
        last_start: usize,
        out_len: usize,
    },
}

fn replace_global_iter(
    haystack: &[u8],
    with: &[u8],
    pat_len: usize,
    mut iter: impl Iterator<Item = usize>,
) -> R<ReplaceGlobal> {
    let input_len = haystack.len();
    let Some(first) = iter.next() else {
        return Ok(ReplaceGlobal::Miss);
    };
    if input_len > 64 && with.len() <= pat_len {
        if input_len > MAX_STRING_UNITS as usize {
            return Err(err(ErrorKind::RangeError, "Invalid string length"));
        }
        let mut out = Vec::new();
        if out.try_reserve_exact(input_len).is_err() {
            return Err(err(ErrorKind::RangeError, "Invalid string length"));
        }
        out.extend_from_slice(&haystack[..first]);
        let mut from = first + pat_len;
        let mut last_start = first;
        if with.is_empty() {
            for pos in iter {
                out.extend_from_slice(&haystack[from..pos]);
                last_start = pos;
                from = pos + pat_len;
            }
        } else {
            out.extend_from_slice(with);
            for pos in iter {
                out.extend_from_slice(&haystack[from..pos]);
                out.extend_from_slice(with);
                last_start = pos;
                from = pos + pat_len;
            }
        }
        out.extend_from_slice(&haystack[from..]);
        let out_len = out.len();
        return Ok(ReplaceGlobal::Vec {
            out,
            last_start,
            out_len,
        });
    }
    let mut buf = LiteralBuf::new(input_len)?;
    buf.push(&haystack[..first])?;
    buf.push(with)?;
    let mut from = first + pat_len;
    let mut last_start = first;
    for pos in iter {
        buf.push(&haystack[from..pos])?;
        buf.push(with)?;
        last_start = pos;
        from = pos + pat_len;
    }
    buf.push(&haystack[from..])?;
    let out_len = buf.len;
    Ok(ReplaceGlobal::Buf {
        buf,
        last_start,
        out_len,
    })
}

fn finish_replace_global(
    vm: &mut Vm,
    input: Sid,
    template: Sid,
    pat_len: usize,
    input_len: usize,
    built: ReplaceGlobal,
) -> R<LiteralOutcome> {
    match built {
        ReplaceGlobal::Miss => {
            vm.charge_work(input_len as u64)?;
            Ok(LiteralOutcome::Miss)
        }
        ReplaceGlobal::Vec {
            out,
            last_start,
            out_len,
        } => {
            vm.charge_work((input_len + out_len) as u64)?;
            let both_ascii = vm.heap.strings.is_ascii(input) && vm.heap.strings.is_ascii(template);
            let result = finish_vec(&mut vm.heap.strings, out, both_ascii);
            Ok(LiteralOutcome::Hit {
                result,
                last: last_start as u32..(last_start + pat_len) as u32,
            })
        }
        ReplaceGlobal::Buf {
            buf,
            last_start,
            out_len,
        } => {
            vm.charge_work((input_len + out_len) as u64)?;
            let both_ascii = vm.heap.strings.is_ascii(input) && vm.heap.strings.is_ascii(template);
            let result = buf.finish(&mut vm.heap.strings, both_ascii);
            Ok(LiteralOutcome::Hit {
                result,
                last: last_start as u32..(last_start + pat_len) as u32,
            })
        }
    }
}

fn find_lit(hay: &[u8], pat: &[u8]) -> Option<usize> {
    if pat.len() == 1 && hay.len() < 32 {
        return hay.iter().position(|&b| b == pat[0]);
    }
    crate::builtins::string_ops::find_bytes(hay, pat)
}

fn replace_literal_core(
    vm: &mut Vm,
    pat_id: Sid,
    input: Sid,
    template: Sid,
    global: bool,
) -> Option<R<LiteralOutcome>> {
    if !pat_id.is_gc_managed()
        && !template.is_gc_managed()
        && pat_id != Sid::EMPTY
        && template != Sid::EMPTY
        && is_plain_ascii_byte((pat_id.0 - 1) as u8)
        && (template.0 - 1) as u8 != b'$'
        && vm.heap.strings.is_ascii(input)
        && let Some(Text::Latin1(haystack)) = vm.heap.strings.text(input)
        && haystack.len() <= SHORT_ASCII
    {
        let needle = (pat_id.0 - 1) as u8;
        let rep = (template.0 - 1) as u8;
        let input_len = haystack.len();
        let mut buf = [0u8; SHORT_ASCII];
        let mut last_start = usize::MAX;
        let mut at = 0usize;
        for (index, &byte) in haystack.iter().enumerate() {
            if byte == needle {
                last_start = index;
                buf[at] = rep;
                at += 1;
                if !global {
                    let tail = &haystack[index + 1..];
                    buf[at..at + tail.len()].copy_from_slice(tail);
                    at += tail.len();
                    break;
                }
            } else {
                buf[at] = byte;
                at += 1;
            }
        }
        if last_start == usize::MAX {
            if let Err(error) = vm.charge_work(input_len as u64) {
                return Some(Err(error));
            }
            return Some(Ok(LiteralOutcome::Miss));
        }
        if let Err(error) = vm.charge_work((input_len * 2) as u64) {
            return Some(Err(error));
        }
        let result = vm.heap.strings.alloc_short_ascii(buf, at as u8);
        return Some(Ok(LiteralOutcome::Hit {
            result,
            last: last_start as u32..(last_start + 1) as u32,
        }));
    }
    replace_literal_general(vm, pat_id, input, template, global)
}

/// Outlines the `LiteralBuf` and `find_lit` path so short single-byte ASCII replaces avoid
/// the 64-byte stack array, 32-byte pattern buffer, and `Vec` drop `try_table`.
#[inline(never)]
fn replace_literal_general(
    vm: &mut Vm,
    pat_id: Sid,
    input: Sid,
    template: Sid,
    global: bool,
) -> Option<R<LiteralOutcome>> {
    let (Some(Text::Latin1(pat)), Some(Text::Latin1(with)), Some(Text::Latin1(haystack))) = (
        vm.heap.strings.text(pat_id),
        vm.heap.strings.text(template),
        vm.heap.strings.text(input),
    ) else {
        return None;
    };
    if with.contains(&b'$') {
        return None;
    }
    let mut pat_buf = [0u8; 32];
    let pat = decode_ascii_literal(pat, &mut pat_buf)?;
    let input_len = haystack.len();
    let pat_len = pat.len();
    if global && pat_len == 1 && input_len >= 32 {
        let built = match replace_global_iter(
            haystack,
            with,
            pat_len,
            memchr::memchr_iter(pat[0], haystack),
        ) {
            Ok(built) => built,
            Err(error) => return Some(Err(error)),
        };
        return Some(finish_replace_global(
            vm, input, template, pat_len, input_len, built,
        ));
    }
    if global && pat_len > 1 && input_len >= 64 {
        let built = {
            let finder = memchr::memmem::Finder::new(pat);
            match replace_global_iter(haystack, with, pat_len, finder.find_iter(haystack)) {
                Ok(built) => built,
                Err(error) => return Some(Err(error)),
            }
        };
        return Some(finish_replace_global(
            vm, input, template, pat_len, input_len, built,
        ));
    }
    let Some(first) = find_lit(haystack, pat) else {
        if let Err(error) = vm.charge_work(input_len as u64) {
            return Some(Err(error));
        }
        return Some(Ok(LiteralOutcome::Miss));
    };
    let mut buf = match LiteralBuf::new(input_len) {
        Ok(buf) => buf,
        Err(error) => return Some(Err(error)),
    };
    let mut from = 0usize;
    let mut pos = first;
    let mut last_start;
    loop {
        if let Err(error) = buf.push(&haystack[from..pos]) {
            return Some(Err(error));
        }
        if let Err(error) = buf.push(with) {
            return Some(Err(error));
        }
        last_start = pos;
        from = pos + pat_len;
        if !global {
            break;
        }
        let Some(rel) = find_lit(&haystack[from..], pat) else {
            break;
        };
        pos = from + rel;
    }
    if let Err(error) = buf.push(&haystack[from..]) {
        return Some(Err(error));
    }
    let out_len = buf.len;
    let last = last_start as u32..(last_start + pat_len) as u32;
    if let Err(error) = vm.charge_work((input_len + out_len) as u64) {
        return Some(Err(error));
    }
    let both_ascii = vm.heap.strings.is_ascii(input) && vm.heap.strings.is_ascii(template);
    let result = buf.finish(&mut vm.heap.strings, both_ascii);
    Some(Ok(LiteralOutcome::Hit { result, last }))
}

/// Replaces a plain ASCII literal whose template has no `$`, skipping compilation and match
/// lists while preserving `lastIndex`, fuel accounting, and legacy `RegExp` statics.
pub(super) fn replace_literal(
    vm: &mut Vm,
    plain: PlainRx,
    input: Sid,
    template: Sid,
) -> Option<R<V>> {
    if plain.flags.0 & (Flags::IGNORE_CASE | Flags::STICKY) != 0 {
        return None;
    }
    let global = plain.flags.0 & Flags::GLOBAL != 0;
    let outcome = replace_literal_core(vm, plain.data.source, input, template, global)?;
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(error) => return Some(Err(error)),
    };
    if global
        && let Err(error) =
            store_last_index_direct(vm, plain.id, plain.place, plain.last_index_raw, 0)
    {
        return Some(Err(error));
    }
    match outcome {
        LiteralOutcome::Miss => Some(Ok(sv(input))),
        LiteralOutcome::Hit { result, last } => {
            legacy::record_match_only(vm, input, last.start, last.end);
            Some(Ok(sv(result)))
        }
    }
}

/// Shortcuts `String.prototype.replace` for plain ASCII literals without allocating objects.
/// Errors and unsupported cases return `Value::EMPTY` before mutating `lastIndex` or statics.
#[inline(never)]
pub(crate) fn replace_literal_shortcut(vm: &mut Vm, rx: V, input: Sid, template: Sid) -> V {
    let Some(head) = super::fast_exec::fast_rx_head(vm, rx) else {
        return V::EMPTY;
    };
    if !head.intrinsic_proto || !head.raw_li.is_number() {
        return V::EMPTY;
    }
    let verdict = plain::protocol(vm);
    if !verdict.has(RegExpProtocol::EXEC) || !verdict.has(RegExpProtocol::REPLACE) {
        return V::EMPTY;
    }
    let flags_bits = head.flags.0;
    if flags_bits & Flags::STICKY != 0 {
        return V::EMPTY;
    }
    let global = flags_bits & Flags::GLOBAL != 0;
    if flags_bits & Flags::IGNORE_CASE == 0 && may_be_ascii_literal(&vm.heap.strings, head.source) {
        match replace_literal_core(vm, head.source, input, template, global) {
            Some(Ok(outcome)) => {
                if global {
                    plain::store_inline_li(vm, head.id, head.raw_li, 0);
                }
                return match outcome {
                    LiteralOutcome::Miss => sv(input),
                    LiteralOutcome::Hit { result, last } => {
                        legacy::record_match_only(vm, input, last.start, last.end);
                        sv(result)
                    }
                };
            }
            Some(Err(_)) => return V::EMPTY,
            None => {}
        }
    }
    super::fast_replace::replace_cached_shortcut(vm, &head, input, template)
}

#[inline(never)]
pub(crate) fn replace_literal_direct(
    vm: &mut Vm,
    source: Sid,
    flags_bits: u16,
    input: Sid,
    template: Sid,
) -> V {
    let verdict = plain::protocol(vm);
    if !verdict.has(RegExpProtocol::EXEC) || !verdict.has(RegExpProtocol::REPLACE) {
        return V::EMPTY;
    }
    if flags_bits & Flags::STICKY != 0 {
        return V::EMPTY;
    }
    let global = flags_bits & Flags::GLOBAL != 0;
    if flags_bits & Flags::IGNORE_CASE == 0 && may_be_ascii_literal(&vm.heap.strings, source) {
        match replace_literal_core(vm, source, input, template, global) {
            Some(Ok(outcome)) => {
                return match outcome {
                    LiteralOutcome::Miss => sv(input),
                    LiteralOutcome::Hit { result, last } => {
                        legacy::record_match_only(vm, input, last.start, last.end);
                        sv(result)
                    }
                };
            }
            Some(Err(_)) => return V::EMPTY,
            None => {}
        }
    }
    super::fast_replace::replace_cached_direct(vm, source, flags_bits, input, template)
}

/// Searches plain ASCII literals directly without allocating a `RegExp` or entering regress.
/// Misses and overrides return `Value::EMPTY` so the full path records captures and statics.
#[inline(never)]
pub(crate) fn search_literal_direct(vm: &mut Vm, source: Sid, flags_bits: u16, input: Sid) -> V {
    let verdict = plain::protocol(vm);
    if !verdict.has(RegExpProtocol::EXEC) || !verdict.has(RegExpProtocol::SEARCH) {
        return V::EMPTY;
    }
    if flags_bits & (Flags::IGNORE_CASE | Flags::STICKY) == 0
        && may_be_ascii_literal(&vm.heap.strings, source)
    {
        let mut pat_buf = [0u8; 32];
        let (found, hay_len, pat_len) = {
            let Some(Text::Latin1(pat_raw)) = vm.heap.strings.text(source) else {
                return V::EMPTY;
            };
            let Some(pat) = decode_ascii_literal(pat_raw, &mut pat_buf) else {
                return V::EMPTY;
            };
            let Some(hay) = vm.heap.strings.fast_ascii_bytes(input) else {
                return V::EMPTY;
            };
            let hay = hay.as_bytes();
            let hay_len = hay.len();
            let pat_len = pat.len();
            let found = crate::builtins::string_ops::find_bytes_short(hay, pat);
            (found, hay_len, pat_len)
        };
        if !vm.try_charge_work(hay_len.max(1) as u32) {
            return V::EMPTY;
        }
        if let Some(at) = found {
            legacy::record_match_only(vm, input, at as u32, (at + pat_len) as u32);
            return V::from_i32(at as i32);
        }
        return V::from_i32(-1);
    }
    let handle = engine::lookup_handle_u64(vm, source, Flags(flags_bits));
    if handle == 0 {
        return V::EMPTY;
    }
    let Some(text) = vm.heap.strings.fast_ascii_bytes(input) else {
        return V::EMPTY;
    };
    let res =
        engine::exec_ascii_cached(handle, text, 0, &mut vm.fuel, &mut vm.regex_work_remainder);
    if res == engine::ASCII_FALLBACK
        || res == engine::ASCII_HANDLE_MISS
        || res == engine::ASCII_EXHAUSTED
    {
        return V::EMPTY;
    }
    if res == engine::ASCII_NO_MATCH {
        return V::from_i32(-1);
    }
    if res & engine::ASCII_HAS_CAPTURES != 0 {
        return V::EMPTY;
    }
    let start = res as u32;
    let end = (res >> 32) as u32;
    legacy::record_match_only(vm, input, start, end);
    num(start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::counters::{Event, total};
    use crate::error::ErrorKind;

    #[test]
    fn meta_mask_matches_syntax_characters() {
        for b in 0u8..=255 {
            assert_eq!(
                is_plain_ascii_byte(b),
                b < 0x80 && !b"^$\\.*+?()[]{}|".contains(&b),
                "byte {b}"
            );
        }
    }

    #[test]
    fn literal_buf_enforces_max_string_units() {
        let error = LiteralBuf::new(MAX_STRING_UNITS as usize + 1)
            .err()
            .expect("range error");
        assert_eq!(error.kind, ErrorKind::RangeError);
        let mut buf = LiteralBuf::new(10).expect("buf");
        buf.len = MAX_STRING_UNITS as usize;
        buf.spilled = true;
        let error = buf.push(b"x").expect_err("overflow");
        assert_eq!(error.kind, ErrorKind::RangeError);
    }

    #[test]
    fn regexp_replace_literal_shortcut_and_guards() {
        let source = r#"(() => {
            const out = [];
            out.push("a-b-c".replace(/-/g, "+"));
            out.push("a-b-c".replace(/-/, "+"));
            out.push("abc".replace(/-/g, "+"));
            out.push("".replace(/-/g, "+"));
            out.push("-".replace(/-/g, "+"));
            out.push("0-2-4-6-8-a-c-".replace(/-/g, "+"));
            out.push("a-b-c".replace(/-/g, ""));
            out.push("-".replace(/-/g, ""));
            out.push("a-".replace(/-/g, ""));
            out.push(("a".repeat(80)).replace(/a/g, ""));
            out.push(("a".repeat(80) + "z").replace(/a/g, ""));
            out.push(("a".repeat(80) + "z!".repeat(4)).replace(/a/g, ""));
            out.push("a-b-c-d-e-f-g".replace(/-/g, "0123456789ab").length);
            out.push(("x".repeat(70) + "-y").replace(/-/g, "+").slice(68));
            out.push("ab--cd--ef".replace(/--/g, "=="));
            out.push("a.b".replace(/./g, "x"));
            out.push("a-b".replace(/-/g, "$$$&"));
            out.push("ab".replace(/(?:)/g, "-"));
            out.push("A-a".replace(/a/gi, "x"));
            const sy = /-/y; sy.lastIndex = 1;
            out.push("a-b".replace(sy, "+") + ":" + sy.lastIndex);
            out.push("caf\u00e9-a".replace(/-/g, "+"));
            out.push("a-b".replace(/-/g, "\u00e9"));
            out.push("a-\u03b1-b".replace(/-/g, "+"));
            out.push("a-b".replace(/-/g, "\u03b1"));
            /(x)(y)/.exec("xy");
            const rg = /-/g; rg.lastIndex = 99;
            const r1 = "a-b-c".replace(rg, "+");
            out.push([r1, rg.lastIndex, RegExp.lastMatch, RegExp.$1, RegExp.lastParen,
                RegExp.leftContext, RegExp.rightContext, RegExp.input].join(","));
            const rn = /-/; rn.lastIndex = 99;
            const r2 = "a-b-c".replace(rn, "+");
            out.push([r2, rn.lastIndex, RegExp.lastMatch, RegExp.leftContext,
                RegExp.rightContext].join(","));
            const rm = /z/g; rm.lastIndex = 5;
            const r3 = "a-b-c".replace(rm, "+");
            out.push([r3, rm.lastIndex, RegExp.lastMatch].join(","));
            const log = [];
            const rObj = /-/;
            rObj.lastIndex = { valueOf() { log.push("li"); return 0; } };
            out.push("a-b".replace(rObj, "+") + ":" + log.join("|"));
            let frozenErr = "";
            try { "a-b".replace(Object.freeze(/-/g), "+"); } catch (e) { frozenErr = e.name; }
            out.push(frozenErr);
            const rOwn = /-/g;
            rOwn[Symbol.replace] = () => "own";
            out.push("a-b".replace(rOwn, "+"));
            class SubRx extends RegExp {
                [Symbol.replace](s, r) { log.push("sub"); return super[Symbol.replace](s, r); }
            }
            out.push("a-b".replace(new SubRx("-", "g"), "+") + ":" + log.join("|"));
            let proxySeen = 0;
            const prx = new Proxy(/-/g, {
                get(t, k) {
                    if (k === Symbol.replace) {
                        proxySeen++;
                        return (s, r) => t[Symbol.replace](s, r);
                    }
                    return Reflect.get(t, k, t);
                }
            });
            out.push("a-b".replace(prx, "+") + ":" + proxySeen);
            const origExec = RegExp.prototype.exec;
            let execCalls = 0;
            RegExp.prototype.exec = function(s) { execCalls++; return origExec.call(this, s); };
            const rPatched = "a-b".replace(/-/g, "+");
            RegExp.prototype.exec = origExec;
            out.push(rPatched + ":" + execCalls);
            const rComp = /a/g;
            rComp.compile("-", "g");
            out.push("a-b".replace(rComp, "+"));
            out.push("a-b".replace(/-/g));
            return out.join(" | ");
        })()"#;
        let expected = concat!(
            "a+b+c | a+b-c | abc |  | + | 0+2+4+6+8+a+c+ | abc |  | a |  | z | z!z!z!z! | 79 | ",
            "xx+y | ab==cd==ef | xxx | a$-b | -a-b- | x-x | a+b:2 | café+a | aéb | a+α+b | aαb | ",
            "a+b+c,0,-,,,a-b,c,a-b-c | a+b-c,99,-,a,b-c | a-b-c,0,- | a+b:li | TypeError | own | ",
            "a+b:li|sub | a+b:1 | a+b:2 | a+b | aundefinedb"
        );
        assert_eq!(
            crate::eval_fresh(source).expect("replace_literal_shortcut"),
            expected
        );
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                r#"function spin(n) {
                    let s = 0;
                    for (let i = 0; i < n; i++) s += "a-b-c".replace(/-/g, "+").length;
                    return s;
                } spin(3);"#,
            )
            .expect("warm");
        if !cfg!(feature = "gc_zeal") {
            let before = total(Event::BuiltinCall);
            assert_eq!(engine.eval_script("spin(10)").expect("spin"), "50");
            assert_eq!(total(Event::BuiltinCall) - before, 0);
        }
        engine
            .eval_script(
                r#"var big = "a-".repeat(2000); var rx = /-/g; rx.lastIndex = 7; /(q)/.exec("q");"#,
            )
            .expect("fuel setup");
        engine.realm_mut().vm.reset_fuel(100);
        let error = engine
            .eval_script(r#"big.replace(rx, "+")"#)
            .expect_err("fuel");
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
        engine.realm_mut().vm.reset_fuel(u64::MAX);
        assert_eq!(
            engine
                .eval_script("rx.lastIndex + ':' + RegExp.$1")
                .expect("statics"),
            "7:q"
        );
    }
    #[test]
    fn replace_literal_direct_guards_and_evaluation_order() {
        let source = r#"(() => {
            const out = [];
            out.push("a-b-c".replace(/-/g, "+"));
            out.push("a-b-c".replace(/-/, "+"));
            out.push("abc".replace(/-/g, "+"));
            out.push("a-b-c".replace((/-/g), "+"));
            /(q)(r)/.exec("qr");
            const hit = "a-b-c".replace(/-/g, "+");
            out.push(hit + ":" + [RegExp.lastMatch, RegExp.$1, RegExp.lastParen,
                RegExp.leftContext, RegExp.rightContext, RegExp.input].join(","));
            const miss = "abc".replace(/-/g, "+");
            out.push(miss + ":" + RegExp.lastMatch);
            const symSeen = [];
            const origSym = RegExp.prototype[Symbol.replace];
            RegExp.prototype[Symbol.replace] = function(s, r) {
                symSeen.push(this);
                return origSym.call(this, s, r);
            };
            "a-b-c".replace(/-/, "+");
            "a-b-c".replace(/-/, "+");
            RegExp.prototype[Symbol.replace] = origSym;
            out.push(["sym", symSeen.length, symSeen[0] !== symSeen[1],
                symSeen[0].lastIndex].join(":"));
            const execSeen = [];
            const origExec = RegExp.prototype.exec;
            RegExp.prototype.exec = function(s) {
                execSeen.push(this);
                return origExec.call(this, s);
            };
            "a-b-c".replace(/-/, "+");
            "a-b-c".replace(/-/, "+");
            RegExp.prototype.exec = origExec;
            out.push(["exec", execSeen.length, execSeen[0] !== execSeen[1]].join(":"));
            const origReplace = String.prototype.replace;
            const capPatch = function() {
                String.prototype.replace = function() { return "patched"; };
                return "+";
            };
            const cap = "a-b".replace(/-/g, capPatch());
            String.prototype.replace = origReplace;
            out.push("cap:" + cap);
            const origSym2 = RegExp.prototype[Symbol.replace];
            const latePatch = function() {
                RegExp.prototype[Symbol.replace] = function() { return "symLate"; };
                return "+";
            };
            const late = "a-b".replace(/-/g, latePatch());
            RegExp.prototype[Symbol.replace] = origSym2;
            out.push("late:" + late);
            const log = [];
            let nullErr = "";
            try { null.replace(/-/g, (log.push("arg"), "+")); } catch (e) { nullErr = e.name; }
            out.push("null:" + nullErr + ":" + log.length);
            const objLog = [];
            const obj = { get replace() { objLog.push("get"); return () => "+"; } };
            const objRes = obj.replace(/-/g, (objLog.push("arg2"), "-"));
            out.push(objRes + ":-:" + objLog.join(","));
            const toStrLog = [];
            const objRepl = { toString() { toStrLog.push("toStr"); return "+"; } };
            const objReplRes = "a-b".replace(/-/g, objRepl);
            out.push(objReplRes + ":" + toStrLog.join(","));
            out.push("a-b".replace(/-/g, () => "!"));
            out.push("a1b2".replace(/\d/g, "x"));
            out.push("A-a".replace(/a/gi, "x"));
            out.push(new String("a-b").replace(/-/g, "+"));
            return out.join(" | ");
        })()"#;
        let expected = concat!(
            "a+b+c | a+b-c | abc | a+b+c | a+b+c:-,,,a-b,c,a-b-c | abc:- | ",
            "sym:2:true:0 | exec:2:true | cap:a+b | late:symLate | ",
            "null:TypeError:0 | +:-:get,arg2 | a+b:toStr | a!b | axbx | x-x | a+b"
        );
        assert_eq!(
            crate::eval_fresh(source).expect("replace_literal_direct"),
            expected
        );
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                r#"function spin(n) {
                    let s = 0;
                    for (let i = 0; i < n; i++) s += "a-b-c".replace(/-/g, "+").length;
                    return s;
                } spin(3);"#,
            )
            .expect("warm");
        if !cfg!(feature = "gc_zeal") {
            let before = total(Event::BuiltinCall);
            assert_eq!(engine.eval_script("spin(10)").expect("spin"), "50");
            assert_eq!(total(Event::BuiltinCall) - before, 0);
        }
        engine
            .eval_script(r#"var big = "a-".repeat(2000); /(q)/.exec("q");"#)
            .expect("fuel setup");
        engine.realm_mut().vm.reset_fuel(100);
        let error = engine
            .eval_script(r#"big.replace(/-/g, "+")"#)
            .expect_err("fuel");
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
        engine.realm_mut().vm.reset_fuel(u64::MAX);
        assert_eq!(engine.eval_script("RegExp.$1").expect("statics"), "q");
    }

    #[test]
    fn escaped_ascii_literals_replace_and_preserve_statics() {
        let mut buf = [0u8; 32];
        assert_eq!(decode_ascii_literal(br"\\", &mut buf), Some(&b"\\"[..]));
        assert_eq!(decode_ascii_literal(br"\t", &mut buf), Some(&b"\t"[..]));
        assert_eq!(decode_ascii_literal(br"\{0\}", &mut buf), Some(&b"{0}"[..]));
        assert_eq!(decode_ascii_literal(br"\?", &mut buf), Some(&b"?"[..]));
        assert_eq!(decode_ascii_literal(br"a?", &mut buf), None);
        assert_eq!(decode_ascii_literal(br"\w", &mut buf), None);
        assert_eq!(decode_ascii_literal(br"\1", &mut buf), None);
        assert_eq!(decode_ascii_literal(br"a\", &mut buf), None);

        let source = r#"
            "a\\b#c+d&e?f\tg{0}h\"i"
                .replace(/\\/g, "_")
                .replace(/\#/g, "_")
                .replace(/\+/g, "_")
                .replace(/\&/g, "_")
                .replace(/\?/g, "_")
                .replace(/\t/g, "_")
                .replace(/\{0\}/g, "_")
                .replace(/\"/g, "_")
        "#;
        assert_eq!(
            crate::eval_fresh(source).expect("escaped literals"),
            "a_b_c_d_e_f_g_h_i"
        );
        let statics = r#"(() => {
            "a\\b".replace(/\\/g, "");
            return String(RegExp.lastMatch === "\\"
                && RegExp.leftContext === "a"
                && RegExp.rightContext === "b");
        })()"#;
        assert_eq!(
            crate::eval_fresh(statics).expect("escaped literal statics"),
            "true"
        );
    }

    #[test]
    fn global_literal_replace_iter_and_shrinking_buf() {
        let source = r#"(() => {
            const out = [];
            const a = "x_a_b_".repeat(20);
            const ra = a.replace(/_/g, "");
            out.push(ra === "xab".repeat(20) && RegExp.lastMatch === "_");
            const b = "abNQ_VQcd".repeat(12);
            const rb = b.replace(/NQ_VQ/g, "");
            out.push(rb === "abcd".repeat(12) && RegExp.lastMatch === "NQ_VQ");
            out.push(b.replace(/NQ_VQ/g, "Z") === "abZcd".repeat(12));
            out.push(b.replace(/NQ_VQ/g, "LONG_REPL") === "abLONG_REPLcd".repeat(12));
            out.push("a".repeat(90).replace(/aa/g, "X") === "X".repeat(45));
            out.push("a".repeat(91).replace(/aa/g, "X") === "X".repeat(45) + "a");
            out.push("a".repeat(80).replace(/a/g, "") === "");
            out.push(("hi" + "x".repeat(80)).replace(/x/g, "") === "hi");
            out.push("caf\u00e9_".repeat(16).replace(/_/g, "") === "caf\u00e9".repeat(16));
            out.push("ab_cd".repeat(20).replace(/_/g, "\u00a0") === "ab\u00a0cd".repeat(20));
            out.push("z".repeat(100).replace(/NQ_VQ/g, "X") === "z".repeat(100));
            out.push("z".repeat(50).replace(/_/g, "X") === "z".repeat(50));
            return out.join("|");
        })()"#;
        let expected = "true|true|true|true|true|true|true|true|true|true|true|true";
        assert_eq!(
            crate::eval_fresh(source).expect("global literal replace"),
            expected
        );
    }

    #[test]
    fn search_literal_direct_guards_statics_and_evaluation_order() {
        let source = r#"(() => {
            const out = [];
            out.push("the fox".search(/fox/));
            out.push("the cat".search(/fox/));
            out.push("the fox".search((/fox/)));
            out.push("fox fox".search(/fox/g));
            out.push("x\nfox".search(/fox/m));
            out.push("a\nfox".search(/fox/s));
            out.push("a fox".search(/fox/u));
            out.push("a fox".search(/fox/d));
            out.push("The FOX".search(/fox/i));
            out.push("the fox".search(/fox/y) + ":" + "fox".search(/fox/y));
            out.push("xa.b".search(/a\.b/));
            out.push("xaXb".search(/a\.b/));
            out.push("fox".search(/(o)(x)/) + ":" + RegExp.$1 + RegExp.$2);
            "a fox b".search(/fox/);
            const hitStatics = [RegExp.lastMatch, RegExp.leftContext,
                RegExp.rightContext, RegExp.input].join(",");
            const missIndex = "nothing".search(/fox/);
            const missStatics = [RegExp.lastMatch, RegExp.leftContext,
                RegExp.rightContext, RegExp.input].join(",");
            out.push(missIndex + ":" + (hitStatics === missStatics) + ":" + hitStatics);
            const origSearch = String.prototype.search;
            const seen = [];
            String.prototype.search = function(rx) {
                seen.push(rx);
                return 100 + this.length;
            };
            const patched1 = "a fox".search(/fox/);
            const patched2 = "a fox".search(/fox/);
            String.prototype.search = origSearch;
            out.push(patched1 + ":" + patched2 + ":" + seen.length + ":"
                + (seen[0] instanceof RegExp) + ":" + (seen[0] !== seen[1]));
            const origSym = RegExp.prototype[Symbol.search];
            const symSeen = [];
            RegExp.prototype[Symbol.search] = function(s) {
                symSeen.push(this);
                return origSym.call(this, s);
            };
            const sym1 = "a fox".search(/fox/);
            const sym2 = "a fox".search(/fox/);
            RegExp.prototype[Symbol.search] = origSym;
            out.push(sym1 + ":" + sym2 + ":" + symSeen.length + ":"
                + (symSeen[0] !== symSeen[1]));
            const origExec = RegExp.prototype.exec;
            const execSeen = [];
            RegExp.prototype.exec = function(s) {
                execSeen.push(this);
                return origExec.call(this, s);
            };
            const ex1 = "a fox".search(/fox/);
            const ex2 = "a fox".search(/fox/);
            RegExp.prototype.exec = origExec;
            out.push(ex1 + ":" + ex2 + ":" + execSeen.length + ":"
                + (execSeen[0] !== execSeen[1]));
            const log = [];
            const obj = { get search() {
                log.push("get");
                return function(rx) {
                    log.push("call:" + (rx instanceof RegExp));
                    return 42;
                };
            } };
            const objRes = obj.search(/a/);
            out.push(objRes + ":" + log.join(","));
            const searchDesc = Object.getOwnPropertyDescriptor(String.prototype, "search");
            let getterCount = 0;
            Object.defineProperty(String.prototype, "search", {
                configurable: true,
                get() {
                    getterCount++;
                    return searchDesc.value;
                },
            });
            const getterRes = "a fox".search(/fox/);
            Object.defineProperty(String.prototype, "search", searchDesc);
            out.push(getterRes + ":" + getterCount);
            let nullErr = "";
            try { null.search(/a/); } catch (e) { nullErr = e.name; }
            out.push(nullErr);
            return out.join(" | ");
        })()"#;
        let expected = concat!(
            "4 | -1 | 4 | 0 | 2 | 2 | 2 | 2 | 4 | -1:0 | 1 | -1 | 1:ox | ",
            "-1:true:fox,a , b,a fox b | 105:105:2:true:true | 2:2:2:true | ",
            "2:2:2:true | 42:get,call:true | 2:1 | TypeError"
        );
        assert_eq!(
            crate::eval_fresh(source).expect("search_literal_direct"),
            expected
        );

        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                r#"function spin(n) {
                    let t = 0;
                    const s = "0123456789fox";
                    for (let i = 0; i < n; i++) t += s.search(/fox/);
                    return t;
                } spin(3);"#,
            )
            .expect("warm");
        if !cfg!(feature = "gc_zeal") {
            let before = total(Event::BuiltinCall);
            assert_eq!(engine.eval_script("spin(10)").expect("spin"), "100");
            assert_eq!(total(Event::BuiltinCall) - before, 0);
        }
        let big = "a".repeat(10_000);
        engine
            .eval_script(&alloc::format!(
                r#"var big = "{}fox"; /(q)(r)/.exec("qr");"#,
                big
            ))
            .expect("fuel setup");
        engine.realm_mut().vm.reset_fuel(50);
        let error = engine
            .eval_script(r#"big.search(/fox/)"#)
            .expect_err("fuel");
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
        engine.realm_mut().vm.reset_fuel(u64::MAX);
        assert_eq!(
            engine
                .eval_script("RegExp.lastMatch + ':' + RegExp.$1")
                .expect("statics"),
            "qr:q"
        );
    }
}
