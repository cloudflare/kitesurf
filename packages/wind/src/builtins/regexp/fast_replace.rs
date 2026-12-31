// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Streams cached simple `RegExp` replacements into a stack buffer without allocating a RegExp.
//! Unsupported patterns and fuel exhaustion return `Value::EMPTY` for the slow path to handle.

use alloc::vec::Vec;

use smallvec::SmallVec;

use super::ascii_scan::{FastAsciiClass, is_digit, is_space, is_word};
use super::*;
use crate::heap::RegExpProtocol;
use crate::string::{SHORT_ASCII, StringArena, Text};

const FLAT_MAX: usize = 256 * 1024;

struct ReplaceBuf {
    stack: [u8; 64],
    len: usize,
    heap: Vec<u8>,
    spilled: bool,
}

impl ReplaceBuf {
    fn new() -> Self {
        Self {
            stack: [0u8; 64],
            len: 0,
            heap: Vec::new(),
            spilled: false,
        }
    }

    fn push(&mut self, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return true;
        }
        let total = self.len.saturating_add(bytes.len());
        if total > FLAT_MAX {
            return false;
        }
        if !self.spilled && total <= 64 {
            self.stack[self.len..total].copy_from_slice(bytes);
            self.len = total;
            return true;
        }
        if !self.spilled {
            let initial = total.clamp(256, FLAT_MAX);
            if self.heap.try_reserve(initial).is_err() {
                return false;
            }
            self.heap.extend_from_slice(&self.stack[..self.len]);
            self.spilled = true;
        }
        if self.heap.capacity() < total {
            let target = total
                .max(self.heap.capacity().saturating_mul(2))
                .min(FLAT_MAX);
            let additional = target.saturating_sub(self.heap.len());
            if self.heap.try_reserve(additional).is_err() {
                return false;
            }
        }
        self.heap.extend_from_slice(bytes);
        self.len = total;
        true
    }

    fn finish(self, strings: &mut StringArena, known_ascii: bool) -> Sid {
        let out: &[u8] = if self.spilled {
            &self.heap
        } else {
            &self.stack[..self.len]
        };
        if out.len() <= SHORT_ASCII {
            if known_ascii || out.is_ascii() {
                let mut short = [0u8; SHORT_ASCII];
                short[..out.len()].copy_from_slice(out);
                return strings.alloc_short_ascii(short, out.len() as u8);
            }
            return strings.intern_latin1(out);
        }
        if self.spilled {
            if known_ascii {
                strings.adopt_latin1_chunk(self.heap, true)
            } else {
                strings.adopt_latin1(self.heap)
            }
        } else if known_ascii {
            strings.adopt_latin1_chunk(self.stack[..self.len].to_vec(), true)
        } else {
            strings.intern_latin1(&self.stack[..self.len])
        }
    }
}

#[derive(Clone, Copy, Default)]
struct LastCaps {
    whole: (u32, u32),
    last_paren: Option<(u32, u32)>,
    count: usize,
    caps: [Option<(u32, u32)>; 9],
}

enum FuelCharge {
    Native(u32),
    Regex(u64),
}

enum RunOutcome {
    Fallback,
    Miss(FuelCharge),
    HitSimple {
        charge: FuelCharge,
        whole: (u32, u32),
        known_ascii: bool,
    },
    HitSameInput {
        charge: FuelCharge,
        whole: (u32, u32),
    },
    HitSameTpl {
        charge: FuelCharge,
    },
    HitCaps {
        charge: FuelCharge,
        known_ascii: bool,
    },
}

#[derive(Clone, Copy)]
enum TplPart {
    Lit(u32, u32),
    Group(u8),
    Before,
    After,
}

fn parse_tpl_parts(tpl: &[u8], groups: usize) -> SmallVec<[TplPart; 4]> {
    let mut parts = SmallVec::new();
    let (mut copied, mut at) = (0usize, 0usize);
    while let Some(offset) = tpl[at..].iter().position(|&b| b == b'$') {
        let dollar = at + offset;
        at = dollar + 1;
        let Some((part, next)) = tpl_reference(tpl, dollar, groups) else {
            continue;
        };
        parts.push(TplPart::Lit(copied as u32, dollar as u32));
        parts.push(part);
        (copied, at) = (next, next);
    }
    parts.push(TplPart::Lit(copied as u32, tpl.len() as u32));
    parts
}

fn tpl_reference(tpl: &[u8], dollar: usize, groups: usize) -> Option<(TplPart, usize)> {
    let after = dollar + 2;
    let digit = |at: usize| {
        let unit = *tpl.get(at)?;
        unit.is_ascii_digit().then(|| usize::from(unit - b'0'))
    };
    match *tpl.get(dollar + 1)? {
        b'$' => Some((TplPart::Lit(dollar as u32, dollar as u32 + 1), after)),
        b'&' => Some((TplPart::Group(0), after)),
        b'`' => Some((TplPart::Before, after)),
        b'\'' => Some((TplPart::After, after)),
        _ => {
            let first = digit(dollar + 1)?;
            let both = digit(after).map_or(0, |second| first * 10 + second);
            [(both, after + 1), (first, after)]
                .into_iter()
                .find(|(group, _)| (1..=groups).contains(group))
                .map(|(group, next)| (TplPart::Group(group as u8), next))
        }
    }
}

fn run_thousands(
    in_bytes: &[u8],
    tpl: &[u8],
    global: bool,
    known_ascii: bool,
    buf: &mut ReplaceBuf,
    out_caps: &mut Option<LastCaps>,
) -> RunOutcome {
    let len = in_bytes.len();
    let (mut copied, mut last_pos, mut last_run_end, mut scan) = (0usize, 0usize, 0usize, 0usize);
    'runs: while scan < len {
        if !is_digit(in_bytes[scan]) {
            scan += 1;
            continue;
        }
        let run_start = scan;
        while scan < len && is_digit(in_bytes[scan]) {
            scan += 1;
        }
        let run_end = scan;
        let mut pos = run_start + (run_end - run_start) % 3;
        if pos == run_start && (run_start == 0 || !is_word(in_bytes[run_start - 1])) {
            pos += 3;
        }
        while pos < run_end {
            if !buf.push(&in_bytes[copied..pos]) || !buf.push(tpl) {
                return RunOutcome::Fallback;
            }
            copied = pos;
            last_pos = pos;
            last_run_end = run_end;
            if !global {
                break 'runs;
            }
            pos += 3;
        }
    }
    if last_run_end == 0 {
        return RunOutcome::Miss(FuelCharge::Native(len.max(1) as u32));
    }
    if !buf.push(&in_bytes[copied..]) {
        return RunOutcome::Fallback;
    }
    let cap1 = ((last_run_end - 3) as u32, last_run_end as u32);
    *out_caps = Some(LastCaps {
        whole: (last_pos as u32, last_pos as u32),
        last_paren: Some(cap1),
        count: 1,
        caps: [Some(cap1), None, None, None, None, None, None, None, None],
    });
    let work = (len + buf.len).max(1) as u32;
    RunOutcome::HitCaps {
        charge: FuelCharge::Native(work),
        known_ascii,
    }
}

/// Scans and copies global `/\s+/g` replacements in one pass without per-run `ReplaceBuf::push`.
/// Callers guarantee verified ASCII input, `tpl.len() <= 1`, and `in_bytes.len() <= FLAT_MAX`.
fn run_space_run_global(
    in_bytes: &[u8],
    repl: Option<u8>,
    known_ascii: bool,
    buf: &mut ReplaceBuf,
) -> RunOutcome {
    let len = in_bytes.len();
    if len <= buf.stack.len() {
        let dst = &mut buf.stack[..len];
        let (mut i, mut w) = (0usize, 0usize);
        let mut matched = false;
        let mut last_range = (0u32, 0u32);
        while i < len && w < len {
            let b = in_bytes[i];
            if b > b' ' || !is_space(b) {
                dst[w] = b;
                w += 1;
                i += 1;
                continue;
            }
            let start = i;
            i += 1;
            while i < len && is_space(in_bytes[i]) {
                i += 1;
            }
            matched = true;
            last_range = (start as u32, i as u32);
            if let Some(byte) = repl {
                dst[w] = byte;
                w += 1;
            }
        }
        if !matched {
            return RunOutcome::Miss(FuelCharge::Native(len.max(1) as u32));
        }
        buf.len = w;
        let work = (len + w).max(1) as u32;
        return RunOutcome::HitSimple {
            charge: FuelCharge::Native(work),
            whole: last_range,
            known_ascii,
        };
    }
    let mut i = 0usize;
    while i < len {
        let b = in_bytes[i];
        if b <= b' ' && is_space(b) {
            break;
        }
        i += 1;
    }
    if i == len {
        return RunOutcome::Miss(FuelCharge::Native(len.max(1) as u32));
    }
    if buf.heap.try_reserve_exact(len).is_err() {
        return RunOutcome::Fallback;
    }
    buf.spilled = true;
    buf.heap.extend_from_slice(&in_bytes[..i]);
    let mut last_range = (0u32, 0u32);
    while i < len {
        let b = in_bytes[i];
        if b > b' ' || !is_space(b) {
            let seg = i;
            i += 1;
            while i < len {
                let c = in_bytes[i];
                if c <= b' ' && is_space(c) {
                    break;
                }
                i += 1;
            }
            buf.heap.extend_from_slice(&in_bytes[seg..i]);
            continue;
        }
        let start = i;
        i += 1;
        while i < len && is_space(in_bytes[i]) {
            i += 1;
        }
        last_range = (start as u32, i as u32);
        if let Some(byte) = repl {
            buf.heap.push(byte);
        }
    }
    buf.len = buf.heap.len();
    let work = (len + buf.len).max(1) as u32;
    RunOutcome::HitSimple {
        charge: FuelCharge::Native(work),
        whole: last_range,
        known_ascii,
    }
}

fn run_trim_space_star(in_bytes: &[u8], buf: &mut ReplaceBuf) -> RunOutcome {
    let len = in_bytes.len();
    let mut start = 0usize;
    while start < len && is_space(in_bytes[start]) {
        start += 1;
    }
    let mut end = len;
    while end > start && is_space(in_bytes[end - 1]) {
        end -= 1;
    }
    if start == 0 && end == len {
        return RunOutcome::HitSameInput {
            charge: FuelCharge::Native(len.max(1) as u32),
            whole: (len as u32, len as u32),
        };
    }
    if !buf.push(&in_bytes[start..end]) {
        return RunOutcome::Fallback;
    }
    RunOutcome::HitSimple {
        charge: FuelCharge::Native(len.max(1) as u32),
        whole: (len as u32, len as u32),
        known_ascii: true,
    }
}

fn run_trim_capture(in_bytes: &[u8], out_caps: &mut Option<LastCaps>) -> RunOutcome {
    let len = in_bytes.len();
    let mut start = 0usize;
    while start < len && is_space(in_bytes[start]) {
        start += 1;
    }
    let mut end = len;
    while end > start && is_space(in_bytes[end - 1]) {
        end -= 1;
    }
    let mut cap2 = None;
    if start < end {
        let mut p = end;
        while p > start && !is_space(in_bytes[p - 1]) {
            p -= 1;
        }
        if p < end && p > start {
            let token_start = p;
            while p > start && is_space(in_bytes[p - 1]) {
                p -= 1;
            }
            if p < token_start {
                cap2 = Some((p as u32, end as u32));
            }
        }
    }
    *out_caps = Some(LastCaps {
        whole: (0, len as u32),
        last_paren: cap2,
        count: 2,
        caps: [
            Some((start as u32, end as u32)),
            cap2,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        ],
    });
    RunOutcome::HitSameTpl {
        charge: FuelCharge::Native(len.max(1) as u32),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_fast_class(
    fast: &FastAsciiClass,
    in_bytes: &[u8],
    tpl: &[u8],
    global: bool,
    input_ascii: bool,
    tpl_ascii: bool,
    buf: &mut ReplaceBuf,
    out_caps: &mut Option<LastCaps>,
) -> RunOutcome {
    match *fast {
        FastAsciiClass::SpaceRun
            if input_ascii && global && tpl.len() <= 1 && in_bytes.len() <= FLAT_MAX =>
        {
            return run_space_run_global(in_bytes, tpl.first().copied(), tpl_ascii, buf);
        }
        FastAsciiClass::NonAsciiOnly => {
            if !input_ascii {
                return RunOutcome::Fallback;
            }
            return RunOutcome::Miss(FuelCharge::Native(in_bytes.len().max(1) as u32));
        }
        FastAsciiClass::Thousands => {
            if !input_ascii {
                return RunOutcome::Fallback;
            }
            return run_thousands(
                in_bytes,
                tpl,
                global,
                input_ascii && tpl_ascii,
                buf,
                out_caps,
            );
        }
        FastAsciiClass::TrimSpaceStar => {
            if !input_ascii || !global || !tpl.is_empty() {
                return RunOutcome::Fallback;
            }
            return run_trim_space_star(in_bytes, buf);
        }
        FastAsciiClass::TrimCapture => {
            if !input_ascii || global {
                return RunOutcome::Fallback;
            }
            return run_trim_capture(in_bytes, out_caps);
        }
        _ => {}
    }
    if !input_ascii && !fast.supports_latin1() {
        return RunOutcome::Fallback;
    }
    let (mut from, mut copied, mut matched) = (0usize, 0usize, false);
    let mut last_range = (0u32, 0u32);
    loop {
        let Some(range) = fast.find_first(in_bytes, from) else {
            if !matched {
                return RunOutcome::Miss(FuelCharge::Native(in_bytes.len().max(1) as u32));
            }
            break;
        };
        if !buf.push(&in_bytes[copied..range.start as usize]) || !buf.push(tpl) {
            return RunOutcome::Fallback;
        }
        matched = true;
        copied = range.end as usize;
        last_range = (range.start, range.end);
        if !global {
            break;
        }
        from = copied;
    }
    if !buf.push(&in_bytes[copied..]) {
        return RunOutcome::Fallback;
    }
    let work = (in_bytes.len() + buf.len).max(1) as u32;
    RunOutcome::HitSimple {
        charge: FuelCharge::Native(work),
        whole: last_range,
        known_ascii: input_ascii && tpl_ascii,
    }
}

fn push_tpl_parts(
    parts: &[TplPart],
    tpl: &[u8],
    in_bytes: &[u8],
    range: &Range<usize>,
    captures: &[Option<Range<usize>>],
    buf: &mut ReplaceBuf,
) -> bool {
    for part in parts {
        let ok = match *part {
            TplPart::Lit(start, end) => buf.push(&tpl[start as usize..end as usize]),
            TplPart::Group(0) => buf.push(&in_bytes[range.start..range.end]),
            TplPart::Group(group) => match captures.get(usize::from(group) - 1) {
                Some(Some(cap)) => buf.push(&in_bytes[cap.start..cap.end]),
                _ => true,
            },
            TplPart::Before => buf.push(&in_bytes[..range.start]),
            TplPart::After => buf.push(&in_bytes[range.end..]),
        };
        if !ok {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn run_regress_ascii(
    re: &regress::Regex,
    in_bytes: &[u8],
    tpl: &[u8],
    global: bool,
    tpl_has_dollar: bool,
    fuel_val: u64,
    rem_val: u64,
    scratch: &mut regress::MatchScratch,
    buf: &mut ReplaceBuf,
    out_caps: &mut Option<LastCaps>,
    known_ascii: bool,
) -> RunOutcome {
    let mut remaining = crate::vm::regex_budget_of(fuel_val, rem_val);
    let (mut total_used, mut from, mut copied) = (0u64, 0usize, 0usize);
    let (mut matched, mut last) = (false, LastCaps::default());
    let mut parts: SmallVec<[TplPart; 4]> = SmallVec::new();
    while from <= in_bytes.len() {
        let (found, used, exhausted) =
            re.find_from_ascii_bytes_with_scratch(in_bytes, from, remaining, scratch);
        #[cfg(test)]
        crate::builtins::regexp_cache::add_steps_spent(used);
        total_used = total_used.saturating_add(used);
        if fuel_val != u64::MAX {
            if exhausted || used > remaining {
                return RunOutcome::Fallback;
            }
            remaining -= used;
        }
        let Some(range) = found else {
            break;
        };
        if !matched {
            if tpl_has_dollar {
                if scratch.captures().len() > 99 {
                    return RunOutcome::Fallback;
                }
                parts = parse_tpl_parts(tpl, scratch.captures().len());
            }
            matched = true;
        }
        if !buf.push(&in_bytes[copied..range.start]) {
            return RunOutcome::Fallback;
        }
        let pushed = if tpl_has_dollar {
            push_tpl_parts(&parts, tpl, in_bytes, &range, scratch.captures(), buf)
        } else {
            buf.push(tpl)
        };
        if !pushed {
            return RunOutcome::Fallback;
        }
        let caps = scratch.captures();
        last.whole = (range.start as u32, range.end as u32);
        last.count = caps.len();
        last.last_paren = caps
            .last()
            .and_then(|c| c.as_ref().map(|r| (r.start as u32, r.end as u32)));
        last.caps = [None; 9];
        for (slot, cap) in last
            .caps
            .iter_mut()
            .take(caps.len().min(9))
            .zip(caps.iter())
        {
            *slot = cap.as_ref().map(|r| (r.start as u32, r.end as u32));
        }
        copied = range.end;
        if !global {
            break;
        }
        from = if range.is_empty() {
            range.end + 1
        } else {
            range.end
        };
    }
    if !matched {
        return RunOutcome::Miss(FuelCharge::Regex(total_used));
    }
    if !buf.push(&in_bytes[copied..]) {
        return RunOutcome::Fallback;
    }
    if last.count == 0 {
        return RunOutcome::HitSimple {
            charge: FuelCharge::Regex(total_used),
            whole: last.whole,
            known_ascii,
        };
    }
    *out_caps = Some(last);
    RunOutcome::HitCaps {
        charge: FuelCharge::Regex(total_used),
        known_ascii,
    }
}

fn charge_outcome(vm: &mut Vm, charge: FuelCharge, fuel_val: u64, rem_val: u64) -> bool {
    match charge {
        FuelCharge::Native(work) => vm.try_charge_work(work),
        FuelCharge::Regex(units) => {
            fuel_val == u64::MAX
                || crate::vm::apply_regex_fuel(
                    &mut vm.fuel,
                    &mut vm.regex_work_remainder,
                    fuel_val,
                    rem_val,
                    units,
                )
        }
    }
}

#[inline(always)]
fn flat_latin1_with_ascii(strings: &StringArena, id: Sid) -> Option<(&[u8], bool)> {
    if let Some(bytes) = strings.ascii_bytes(id) {
        return Some((bytes, true));
    }
    match strings.text(id)? {
        Text::Latin1(bytes) => Some((bytes, strings.is_ascii(id))),
        Text::Utf16(_) | Text::Wide(_) => None,
    }
}

fn replace_cached(
    vm: &mut Vm,
    compiled: CompiledHandle,
    source: Sid,
    flags_bits: u16,
    input: Sid,
    template: Sid,
    live_rx: Option<(Oid, V)>,
) -> V {
    if flags_bits & Flags::STICKY != 0 {
        return V::EMPTY;
    }
    let global = flags_bits & Flags::GLOBAL != 0;
    let (fuel_val, rem_val) = (vm.fuel, vm.regex_work_remainder);
    let mut buf = ReplaceBuf::new();
    let mut caps: Option<LastCaps> = None;
    let outcome = engine::with_cached_simple(
        &mut vm.heap,
        compiled,
        source,
        Flags(flags_bits),
        |heap, pat, scratch| {
            let (Some((in_bytes, input_ascii)), Some((tpl_bytes, tpl_ascii))) = (
                flat_latin1_with_ascii(&heap.strings, input),
                flat_latin1_with_ascii(&heap.strings, template),
            ) else {
                return RunOutcome::Fallback;
            };
            let tpl_has_dollar = tpl_bytes.contains(&b'$');
            if !tpl_has_dollar && let Some(fast) = pat.fast_ascii_ref() {
                run_fast_class(
                    fast,
                    in_bytes,
                    tpl_bytes,
                    global,
                    input_ascii,
                    tpl_ascii,
                    &mut buf,
                    &mut caps,
                )
            } else if input_ascii {
                run_regress_ascii(
                    pat.regex(),
                    in_bytes,
                    tpl_bytes,
                    global,
                    tpl_has_dollar,
                    fuel_val,
                    rem_val,
                    scratch,
                    &mut buf,
                    &mut caps,
                    tpl_ascii,
                )
            } else {
                RunOutcome::Fallback
            }
        },
    );
    match outcome {
        None | Some(RunOutcome::Fallback) => V::EMPTY,
        Some(RunOutcome::Miss(charge)) => {
            if !charge_outcome(vm, charge, fuel_val, rem_val) {
                return V::EMPTY;
            }
            if global && let Some((id, raw_li)) = live_rx {
                plain::store_inline_li(vm, id, raw_li, 0);
            }
            sv(input)
        }
        Some(RunOutcome::HitSimple {
            charge,
            whole,
            known_ascii,
        }) => {
            if !charge_outcome(vm, charge, fuel_val, rem_val) {
                return V::EMPTY;
            }
            if global && let Some((id, raw_li)) = live_rx {
                plain::store_inline_li(vm, id, raw_li, 0);
            }
            let result = buf.finish(&mut vm.heap.strings, known_ascii);
            legacy::record_match_only(vm, input, whole.0, whole.1);
            sv(result)
        }
        Some(RunOutcome::HitCaps {
            charge,
            known_ascii,
        }) => {
            let Some(last) = caps else {
                return V::EMPTY;
            };
            if !charge_outcome(vm, charge, fuel_val, rem_val) {
                return V::EMPTY;
            }
            if global && let Some((id, raw_li)) = live_rx {
                plain::store_inline_li(vm, id, raw_li, 0);
            }
            let result = buf.finish(&mut vm.heap.strings, known_ascii);
            legacy::record_direct_captures(
                vm,
                input,
                last.whole,
                last.last_paren,
                last.count,
                &last.caps[..last.count.min(9)],
            );
            sv(result)
        }
        Some(RunOutcome::HitSameInput { charge, whole }) => {
            if !charge_outcome(vm, charge, fuel_val, rem_val) {
                return V::EMPTY;
            }
            if global && let Some((id, raw_li)) = live_rx {
                plain::store_inline_li(vm, id, raw_li, 0);
            }
            legacy::record_match_only(vm, input, whole.0, whole.1);
            sv(input)
        }
        Some(RunOutcome::HitSameTpl { charge }) => {
            let Some(last) = caps else {
                return V::EMPTY;
            };
            if !charge_outcome(vm, charge, fuel_val, rem_val) {
                return V::EMPTY;
            }
            if global && let Some((id, raw_li)) = live_rx {
                plain::store_inline_li(vm, id, raw_li, 0);
            }
            legacy::record_direct_captures(
                vm,
                input,
                last.whole,
                last.last_paren,
                last.count,
                &last.caps[..last.count.min(9)],
            );
            sv(template)
        }
    }
}

pub(super) fn replace_cached_direct(
    vm: &mut Vm,
    source: Sid,
    flags_bits: u16,
    input: Sid,
    template: Sid,
) -> V {
    replace_cached(
        vm,
        CompiledHandle::default(),
        source,
        flags_bits,
        input,
        template,
        None,
    )
}

pub(super) fn replace_cached_shortcut(
    vm: &mut Vm,
    head: &super::fast_exec::FastRxHead,
    input: Sid,
    template: Sid,
) -> V {
    replace_cached(
        vm,
        head.compiled,
        head.source,
        head.flags.0,
        input,
        template,
        Some((head.id, head.raw_li)),
    )
}

enum MissOutcome {
    Fallback,
    Miss(FuelCharge),
}

fn replace_fn_miss_cached(
    vm: &mut Vm,
    compiled: CompiledHandle,
    source: Sid,
    flags_bits: u16,
    input: Sid,
    live_rx: Option<(Oid, V)>,
) -> V {
    if flags_bits & Flags::STICKY != 0 {
        return V::EMPTY;
    }
    let global = flags_bits & Flags::GLOBAL != 0;
    let (fuel_val, rem_val) = (vm.fuel, vm.regex_work_remainder);
    let remaining = crate::vm::regex_budget_of(fuel_val, rem_val);
    let outcome = engine::with_cached_simple(
        &mut vm.heap,
        compiled,
        source,
        Flags(flags_bits),
        |heap, pat, scratch| {
            let Some((in_bytes, input_ascii)) = flat_latin1_with_ascii(&heap.strings, input) else {
                return MissOutcome::Fallback;
            };
            if let Some(fast) = pat.fast_ascii_ref() {
                return match *fast {
                    FastAsciiClass::NonAsciiOnly if input_ascii => {
                        MissOutcome::Miss(FuelCharge::Native(in_bytes.len().max(1) as u32))
                    }
                    FastAsciiClass::NonAsciiOnly
                    | FastAsciiClass::Thousands
                    | FastAsciiClass::TrimSpaceStar
                    | FastAsciiClass::TrimCapture => MissOutcome::Fallback,
                    _ if !input_ascii && !fast.supports_latin1() => MissOutcome::Fallback,
                    _ => match fast.find_first(in_bytes, 0) {
                        None => MissOutcome::Miss(FuelCharge::Native(in_bytes.len().max(1) as u32)),
                        Some(_) => MissOutcome::Fallback,
                    },
                };
            }
            if !input_ascii {
                return MissOutcome::Fallback;
            }
            let (found, used, exhausted) = pat
                .regex()
                .find_from_ascii_bytes_with_scratch(in_bytes, 0, remaining, scratch);
            #[cfg(test)]
            crate::builtins::regexp_cache::add_steps_spent(used);
            if fuel_val != u64::MAX && (exhausted || used > remaining) {
                return MissOutcome::Fallback;
            }
            if found.is_none() {
                MissOutcome::Miss(FuelCharge::Regex(used))
            } else {
                MissOutcome::Fallback
            }
        },
    );
    let Some(MissOutcome::Miss(charge)) = outcome else {
        return V::EMPTY;
    };
    if !charge_outcome(vm, charge, fuel_val, rem_val) {
        return V::EMPTY;
    }
    if global && let Some((id, raw_li)) = live_rx {
        plain::store_inline_li(vm, id, raw_li, 0);
    }
    sv(input)
}

/// Skips `RegExp` allocation on literal `replace(/.../, fn)` when the pattern does not match.
/// Matches, non-callable replacers, and overridden protocols return `Value::EMPTY` to fall back.
#[inline(never)]
pub(crate) fn replace_fn_miss_direct(
    vm: &mut Vm,
    source: Sid,
    flags_bits: u16,
    input: Sid,
    repl: V,
) -> V {
    if !is_callable(vm, repl) {
        return V::EMPTY;
    }
    let verdict = plain::protocol(vm);
    if !verdict.has(RegExpProtocol::EXEC) || !verdict.has(RegExpProtocol::REPLACE) {
        return V::EMPTY;
    }
    replace_fn_miss_cached(
        vm,
        CompiledHandle::default(),
        source,
        flags_bits,
        input,
        None,
    )
}

/// Shortcuts `String.prototype.replace(rx, fn)` when a plain RegExp finds no match in `input`.
/// Matches, non-callable replacers, and customized RegExps return `Value::EMPTY` to fall back.
#[inline(never)]
pub(crate) fn replace_fn_miss_shortcut(vm: &mut Vm, rx: V, input: Sid, repl: V) -> V {
    if !is_callable(vm, repl) {
        return V::EMPTY;
    }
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
    replace_fn_miss_cached(
        vm,
        head.compiled,
        head.source,
        head.flags.0,
        input,
        Some((head.id, head.raw_li)),
    )
}

#[cfg(test)]
mod tests {
    use alloc::string::String;

    use crate::counters::{Event, total};

    fn eval_finite(source: &str) -> String {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(1 << 60);
        engine.eval_script(source).expect("eval_finite")
    }

    #[test]
    fn cached_replace_patterns_and_chained_calls() {
        let script = r##"(() => {
            function run1() {
                const out = [];
                out.push("  value  ".replace(/^\s+|\s+$/g, ""));
                out.push("   ".replace(/^\s+|\s+$/g, "X"));
                out.push("abc".replace(/^\s+|\s+$/g, "X"));
                out.push("?utm_source=mail&id=42".replace(/^\?/, ""));
                out.push("no-q".replace(/^\?/, ""));
                out.push("?a?b".replace(/^\?/g, "!"));
                out.push("a\n?b".replace(/^\?/m, "!"));
                out.push("\u00e9?x".replace(/^\?/, "!"));
                out.push("?\u00e9".replace(/^\?/, ""));
                out.push("-hello-".replace(/^-|-$/g, ""));
                out.push("-".replace(/^-|-$/g, "X"));
                out.push("--".replace(/^-|-$/g, "X"));
                out.push("a--b".replace(/^-|-$/g, ""));
                out.push("-a-".replace(/^-|-$/, "X"));
                out.push("-caf\u00e9-".replace(/^-|-$/g, ""));
                out.push("-\n-".replace(/^-|-$/gm, "X"));
                out.push("Hello World".toLowerCase()
                    .replace(/[^a-z0-9]+/g, "-")
                    .replace(/^-|-$/g, ""));
                out.push("Top 10 Shoes!".toLowerCase()
                    .replace(/[^a-z0-9]+/g, "-")
                    .replace(/^-|-$/g, ""));
                out.push("Cr\u00e8me br\u00fbl\u00e9e".toLowerCase()
                    .replace(/[^a-z0-9]+/g, "-")
                    .replace(/^-|-$/g, ""));
                out.push("a1b2c".replace(/[0-9]/g, "#"));
                out.push("a-b-c".replace(/[a-b-c]+/g, "X"));
                out.push("a]b".replace(/[a\]]/g, "X"));
                out.push("AB12".replace(/[a-z]+/i, "X"));
                out.push("1234567".replace(/\B(?=(\d{3})+(?!\d))/g, ","));
                out.push([RegExp.$1, RegExp.lastMatch, RegExp.lastParen,
                    RegExp.leftContext, RegExp.rightContext].join(":"));
                out.push("123".replace(/\B(?=(\d{3})+(?!\d))/g, ","));
                out.push(RegExp.$1);
                out.push("-1234567".replace(/\B(?=(\d{3})+(?!\d))/g, ","));
                out.push("abc123456".replace(/\B(?=(\d{3})+(?!\d))/g, ","));
                out.push("1234.5678".replace(/\B(?=(\d{3})+(?!\d))/g, ","));
                out.push("1234567".replace(/\B(?=(\d{3})+(?!\d))/, ","));
                out.push("1234567".replace(/\B(?=(\d{3})+(?!\d))/g, "[$1]"));
                out.push("hello world".replace(/\u00a0/g, " "));
                out.push("hello\u00a0world".replace(/\u00a0/g, " "));
                out.push("hello world".replace(/\xa0/g, " "));
                out.push("a\u00a0b".replace(/\xa0/g, "_"));
                out.push("abc".replace(/\u00e9/g, "e"));
                out.push("caf\u00e9".replace(/\u00e9/g, "e"));
                return out.join(" | ");
            }
            const a = run1(), b = run1();
            return (a === b) + " || " + b;
        })()"##;
        let expected = concat!(
            "true || value | X | abc | utm_source=mail&id=42 | no-q | !a?b | ",
            "a\n!b | \u{00e9}?x | \u{00e9} | hello | X | XX | a--b | Xa- | ",
            "caf\u{00e9} | X\nX | hello-world | top-10-shoes | cr-me-br-l-e | ",
            "a#b#c | X | XXb | X12 | 1,234,567 | 567::567:1234:567 | 123 | 567 | ",
            "-1,234,567 | abc,123,456 | 1,234.5,678 | 1,234567 | ",
            "1[567]234[567]567 | hello world | hello world | hello world | a_b | ",
            "abc | cafe"
        );
        assert_eq!(crate::eval_fresh(script).expect("fresh"), expected);
        assert_eq!(eval_finite(script), expected);
    }

    #[test]
    fn cached_replace_dollar_templates_captures_and_empty_matches() {
        let script = r##"(() => {
            function run2() {
                const out = [];
                const text = "Contact ann@example.com or +1 (555) 010-9999 before 2024-03-15.";
                out.push(text.replace(/(\d+)-(\d+)/g, "$2-$1"));
                out.push([RegExp.$1, RegExp.$2, RegExp.lastMatch, RegExp.lastParen,
                    RegExp.leftContext, RegExp.rightContext].join(":"));
                out.push("a1b".replace(/(\d)/g, "$ $- $! $$ $& $` $' $0 $01 $9 $"));
                out.push("ac".replace(/(a)(b)?(c)/g, "$1-$2-$3"));
                out.push("ab".replace(/(?:)/g, "-"));
                out.push("abc".replace(/^/g, "!"));
                out.push("abc".replace(/$/g, "!"));
                out.push("ab".replace(/a*/g, "X"));
                out.push("".replace(/(?:)/g, "!"));
                const rg = /(\d+)-(\d+)/g;
                rg.lastIndex = 99;
                out.push("12-34".replace(rg, "$2+$1") + ":" + rg.lastIndex);
                const rn = /(\d+)-(\d+)/;
                rn.lastIndex = 99;
                out.push("12-34 56-78".replace(rn, "$2+$1") + ":" + rn.lastIndex);
                const rm = /(\d+)-(\d+)/g;
                rm.lastIndex = 7;
                out.push("none".replace(rm, "$2") + ":" + rm.lastIndex);
                const ry = /\d+/y;
                ry.lastIndex = 2;
                out.push("ab12cd".replace(ry, "X") + ":" + ry.lastIndex);
                out.push("a1b".replace(/\d/g, "\u00e9"));
                out.push("a1b".replace(/\d/g, "\u03b1"));
                out.push(("a1".repeat(50)).replace(/\d/g, "X").length);
                return out.join(" | ");
            }
            const a = run2(), b = run2();
            return (a === b) + " || " + b;
        })()"##;
        let expected = concat!(
            "true || Contact ann@example.com or +1 (555) 9999-010 before ",
            "03-2024-15. | 2024:03:2024-03:03:Contact ann@example.com or ",
            "+1 (555) 010-9999 before :-15. | a$ $- $! $ 1 a b $0 1 $9 $b | ",
            "a--c | -a-b- | !abc | abc! | XXbX | ! | 34+12:0 | ",
            "34+12 56-78:99 | none:0 | abXcd:4 | a\u{00e9}b | a\u{03b1}b | 100"
        );
        assert_eq!(crate::eval_fresh(script).expect("fresh"), expected);
        assert_eq!(eval_finite(script), expected);
    }

    #[test]
    fn cached_replace_guards_zero_builtin_calls_and_fuel() {
        let guards = r##"(() => {
            const out = [];
            const origSym = RegExp.prototype[Symbol.replace];
            const seen = [];
            RegExp.prototype[Symbol.replace] = function(s, r) {
                seen.push("S");
                return s;
            };
            const patched = "Hello World".toLowerCase()
                .replace(/[^a-z0-9]+/g, "-")
                .replace(/^-|-$/g, "");
            RegExp.prototype[Symbol.replace] = origSym;
            out.push(seen.join(":") + ":" + patched);
            out.push("Hello World".toLowerCase()
                .replace(/[^a-z0-9]+/g, "-")
                .replace(/^-|-$/g, ""));

            const origExec = RegExp.prototype.exec;
            let execCalls = 0;
            RegExp.prototype.exec = function(s) {
                execCalls++;
                return origExec.call(this, s);
            };
            const trimmed = "  hi  ".replace(/^\s+|\s+$/g, "");
            RegExp.prototype.exec = origExec;
            out.push(trimmed + ":" + execCalls);

            const origReplace = String.prototype.replace;
            const capped = "a-b".toLowerCase().replace(/[^a-z]+/g, (
                String.prototype.replace = () => "P", "_"));
            String.prototype.replace = origReplace;
            out.push("cap:" + capped);

            const log = [];
            let err = "";
            try { null.replace(/^\?/, (log.push("arg"), "")); } catch (e) { err = e.name; }
            out.push("null:" + err + ":" + log.length);
            return out.join(" | ");
        })()"##;
        let expected = "S:S:hello world | hello-world | hi:3 | cap:a_b | null:TypeError:0";
        assert_eq!(crate::eval_fresh(guards).expect("guards"), expected);

        let setup = r##"function spin(n) {
            let s = 0;
            for (let i = 0; i < n; i++) {
                s += "hello world".replace(/[^a-z0-9]+/g, "-")
                    .replace(/^-|-$/g, "").length;
                s += "cr\u00e8me br\u00fbl\u00e9e".replace(/[^a-z0-9]+/g, "-")
                    .replace(/^-|-$/g, "").length;
                s += "  value  ".replace(/^\s+|\s+$/g, "").length;
                s += "1234567".replace(/\B(?=(\d{3})+(?!\d))/g, ",").length;
                s += "?a=1".replace(/^\?/, "").length;
                s += "010-9999 2024-03".replace(/(\d+)-(\d+)/g, "$2-$1").length;
                s += "hello world".replace(/\u00a0/g, " ").length;
                const re = /\s+/g;
                s += "a  b".replace(re, " ").length;
            }
            return s;
        }"##;
        let mut engine = crate::Engine::new().expect("engine");
        engine.eval_script(setup).expect("setup");
        assert_eq!(engine.eval_script("spin(2)").expect("warm"), "140");
        engine.realm_mut().vm.reset_fuel(1 << 60);
        if !cfg!(feature = "gc_zeal") {
            let before = total(Event::BuiltinCall);
            assert_eq!(engine.eval_script("spin(10)").expect("spin"), "700");
            assert_eq!(total(Event::BuiltinCall) - before, 0);
        }
        let fuel_setup = r##"
            var big = "a".repeat(80000);
            var r0 = /\u00a0/g;
            var r1 = /^\s+|\s+$/g;
            var r2 = /[^a-z0-9]+/g;
            var r3 = /\B(?=(\d{3})+(?!\d))/g;
            var r4 = /(?:a|a)*$/g;
            "a".replace(r0, " ");
            "a".replace(r1, "");
            "a".replace(r2, "-");
            "1234".replace(r3, ",");
            "a".replace(r4, "");
            /b/.test("a");
            /b/.test("b");
            /(q)/.exec("q");
        "##;
        engine.eval_script(fuel_setup).expect("fuel setup");
        let cases = [
            r#"big.replace(r0, " ")"#,
            r#"big.replace(r1, "")"#,
            r#"big.replace(r2, "-")"#,
            r#"big.replace(r3, ",")"#,
            r#"("a".repeat(40) + "!").replace(r4, "")"#,
            r#"/b/.test(big)"#,
        ];
        for source in cases {
            engine.realm_mut().vm.reset_fuel(1_000);
            let error = engine.eval_script(source).expect_err("fuel");
            assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
            assert_eq!(engine.realm_mut().vm.fuel, 0);
            engine.realm_mut().vm.reset_fuel(u64::MAX);
            assert_eq!(engine.eval_script("RegExp.$1").expect("statics"), "q");
        }
    }

    #[test]
    fn space_run_single_pass_edge_cases() {
        let script = r##"(() => {
            const text = "Contact ann@example.com or +1 (555) 010-9999 before 2024-03-15.";
            const bench = text.replace(/\s+/g, " ");
            const bench_last = RegExp.lastMatch;
            const bench_right = RegExp.rightContext;
            const checks = [
                [bench, text],
                [bench_last, " "],
                [bench_right, "2024-03-15."],
                ["".replace(/\s+/g, " "), ""],
                ["nospaces".replace(/\s+/g, " "), "nospaces"],
                ["   ".replace(/\s+/g, " "), " "],
                ["   ".replace(/\s+/g, ""), ""],
                ["a\t\n\x0b\x0c\r b  c".replace(/\s+/g, " "), "a b c"],
                ["a\x00\x08\x0e\x1fb c".replace(/\s+/g, "_"), "a\x00\x08\x0e\x1fb_c"],
                ["a\u00a0b  c".replace(/\s+/g, "_"), "a_b_c"],
                ["a  b".replace(/\s+/g, "\u00e9"), "a\u00e9b"],
                ["a  b  c".replace(/\s+/, " "), "a b  c"],
                ["a  b".replace(/\s+/g, "--"), "a--b"],
                [("word   ".repeat(20)).replace(/\s+/g, " "), "word ".repeat(20)],
                [("a" + " ".repeat(80) + "b").replace(/\s+/g, " "), "a b"],
            ];
            const tabs = "a\t\n\x0b\x0c\r b  c".replace(/\s+/g, " ");
            checks.push([RegExp.lastMatch, "  "]);
            const r = /\s+/g;
            r.lastIndex = 99;
            checks.push(["a b".replace(r, " ") + ":" + r.lastIndex, "a b:0"]);
            r.lastIndex = 99;
            checks.push(["ab".replace(r, " ") + ":" + r.lastIndex, "ab:0"]);
            return checks.every(([a, b]) => a === b) + ":" + tabs;
        })()"##;
        assert_eq!(crate::eval_fresh(script).expect("fresh"), "true:a b c");
        assert_eq!(eval_finite(script), "true:a b c");
    }

    #[test]
    fn trim_star_trim_capture_and_nbsp_trim_edge_cases() {
        let script = r##"(() => {
            let bad = "";
            const starInputs = ["", "abc", "  abc  ", "   ", "\t\na\r ", "a\u00a0", "\u00a0a\u00a0"];
            const starOut = ["", "abc", "abc", "", "a", "a", "a"];
            for (let i = 0; i < starInputs.length; i++) {
                const s = starInputs[i];
                const r = /^\s*|\s*$/g;
                r.lastIndex = 99;
                const out = s.replace(r, "");
                if (out !== starOut[i]) bad += "starOut" + i + "=" + JSON.stringify(out) + ";";
                if (RegExp.lastMatch !== "") bad += "starLM" + i + ";";
                if (RegExp.leftContext !== s) bad += "starLC" + i + ";";
                if (RegExp.rightContext !== "") bad += "starRC" + i + ";";
                if (r.lastIndex !== 0) bad += "starLI" + i + "=" + r.lastIndex + ";";
            }
            if ("abc".replace(/^\s*|\s*$/g, "X") !== "XabcX") bad += "starTpl;";
            if (" a \n b ".replace(/^\s*|\s*$/gm, "") !== "a\nb") bad += "starML;";
            if ("528.9".replace(/^[\s\xa0]+|[\s\xa0]+$/g, "") !== "528.9") bad += "nbsp0;";
            if ("  528.9  ".replace(/^[\s\xa0]+|[\s\xa0]+$/g, "") !== "528.9") bad += "nbsp1;";
            if ("\u00a0528.9\u00a0".replace(/^[\s\xa0]+|[\s\xa0]+$/g, "") !== "528.9") bad += "nbsp2;";
            if ("  hi  ".replace(/^[\s\xa0]+|[\s\xa0]+$/g, "X") !== "XhiX") bad += "nbsp3;";
            const capInputs = ["", "   ", "abc", "  abc  ", "a b", "  a  b\t c  ", "a\nb", " \u00a0a b "];
            const capExpected = [
                { o: ["", "Z", ""], g1: "", g2: "", lp: "", lm: "" },
                { o: ["", "Z", ""], g1: "", g2: "", lp: "", lm: "   " },
                { o: ["", "Z", "abc"], g1: "abc", g2: "", lp: "", lm: "abc" },
                { o: ["", "Z", "abc"], g1: "abc", g2: "", lp: "", lm: "  abc  " },
                { o: ["", "Z", "a b"], g1: "a b", g2: " b", lp: " b", lm: "a b" },
                { o: ["", "Z", "a  b\t c"], g1: "a  b\t c", g2: "\t c", lp: "\t c",
                    lm: "  a  b\t c  " },
                { o: ["", "Z", "a\nb"], g1: "a\nb", g2: "\nb", lp: "\nb", lm: "a\nb" },
                { o: ["", "Z", "a b"], g1: "a b", g2: " b", lp: " b", lm: " \u00a0a b " },
            ];
            const tpls = ["", "Z", "$1"];
            for (let i = 0; i < capInputs.length; i++) {
                const s = capInputs[i];
                const e = capExpected[i];
                for (let j = 0; j < tpls.length; j++) {
                    const out = s.replace(/^\s*(\S*(\s+\S+)*)\s*$/, tpls[j]);
                    const got = [out, RegExp.$1, RegExp.$2, RegExp.lastParen, RegExp.lastMatch];
                    const want = [e.o[j], e.g1, e.g2, e.lp, e.lm];
                    for (let k = 0; k < 5; k++) {
                        if (got[k] !== want[k]) {
                            bad += "cap" + i + ":" + j + ":" + k + "=" +
                                JSON.stringify(got[k]) + "!=" + JSON.stringify(want[k]) + ";";
                        }
                    }
                }
            }
            return bad === "" ? "true" : bad;
        })()"##;
        assert_eq!(crate::eval_fresh(script).expect("fresh"), "true");
        assert_eq!(eval_finite(script), "true");

        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                r#"var big = "a".repeat(80000); var rStar = /^\s*|\s*$/g;
                   var rCap = /^\s*(\S*(\s+\S+)*)\s*$/;"#,
            )
            .expect("setup");
        for source in [r#"big.replace(rStar, "")"#, r#"big.replace(rCap, "")"#] {
            engine.realm_mut().vm.reset_fuel(1_000);
            let error = engine.eval_script(source).expect_err("fuel");
            assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
            engine.realm_mut().vm.reset_fuel(u64::MAX);
        }
    }

    #[test]
    fn replace_fn_miss_direct_and_shortcut_guards_and_zero_builtin_calls() {
        let script = r##"(() => {
            const MAP = { "&": "&amp;", "<": "&lt;", ">": "&gt;", "\"": "&quot;", "'": "&#39;" };
            let calls = 0;
            const esc = (c) => { calls++; return MAP[c]; };
            const misses = ["Product 0", "list", "cr\u00e8me", ""];
            for (const s of misses) {
                if (s.replace(/[&<>"']/g, esc) !== s) return "lit-miss:" + s;
            }
            if (calls !== 0) return "lit-calls:" + calls;
            const hit = '<a href="x">Tom & Ann</a>'.replace(/[&<>"']/g, esc);
            if (hit !== "&lt;a href=&quot;x&quot;&gt;Tom &amp; Ann&lt;/a&gt;" || calls !== 7) {
                return "lit-hit:" + hit + ":" + calls;
            }

            /(q)/.exec("q");
            const re = /[&<>"']/g;
            re.lastIndex = 7;
            if ("Product 0".replace(re, esc) !== "Product 0" || re.lastIndex !== 0) {
                return "live-g:" + re.lastIndex;
            }
            const ng = /[&<>"']/;
            ng.lastIndex = 7;
            if ("Product 0".replace(ng, esc) !== "Product 0" || ng.lastIndex !== 7) {
                return "live-ng:" + ng.lastIndex;
            }
            if (RegExp.$1 !== "q" || RegExp.lastMatch !== "q") {
                return "statics:" + RegExp.$1 + ":" + RegExp.lastMatch;
            }

            let stickyCalls = 0;
            const sy = /a/y;
            sy.lastIndex = 1;
            const syOut = "xa".replace(sy, () => { stickyCalls++; return "Z"; });
            if (syOut !== "xZ" || stickyCalls !== 1) return "sticky:" + syOut + ":" + stickyCalls;

            let emptyCalls = 0;
            const emOut = "abc".replace(/^\s*|\s*$/g, () => { emptyCalls++; return "!"; });
            if (emOut !== "!abc!" || emptyCalls !== 2) return "empty:" + emOut + ":" + emptyCalls;

            const log = [];
            const objRepl = { toString() { log.push("ts"); return "X"; } };
            if ("abc".replace(/[&<>"']/g, objRepl) !== "abc" || log.join(",") !== "ts") {
                return "obj-lit:" + log.join(",");
            }
            if ("abc".replace(re, objRepl) !== "abc" || log.join(",") !== "ts,ts") {
                return "obj-live:" + log.join(",");
            }

            const origReplace = String.prototype.replace;
            String.prototype.replace = () => "R";
            const r1 = "abc".replace(/[&<>"']/g, esc);
            String.prototype.replace = origReplace;
            if (r1 !== "R") return "override-replace:" + r1;

            const origSym = RegExp.prototype[Symbol.replace];
            RegExp.prototype[Symbol.replace] = () => "S";
            const r2 = "abc".replace(/[&<>"']/g, esc);
            const r3 = "abc".replace(re, esc);
            RegExp.prototype[Symbol.replace] = origSym;
            if (r2 !== "S" || r3 !== "S") return "override-sym:" + r2 + ":" + r3;

            const origExec = RegExp.prototype.exec;
            let execCalls = 0;
            RegExp.prototype.exec = function(s) { execCalls++; return origExec.call(this, s); };
            const r4 = "abc".replace(/[&<>"']/g, esc);
            const r5 = "abc".replace(re, esc);
            RegExp.prototype.exec = origExec;
            if (r4 !== "abc" || r5 !== "abc" || execCalls !== 2) {
                return "override-exec:" + r4 + ":" + r5 + ":" + execCalls;
            }
            return "ok";
        })()"##;
        assert_eq!(crate::eval_fresh(script).expect("fresh"), "ok");
        assert_eq!(eval_finite(script), "ok");

        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                r##"
                const MAP = { "&": "&amp;", "<": "&lt;", ">": "&gt;", "\"": "&quot;", "'": "&#39;" };
                const esc = (c) => MAP[c];
                const re = /[&<>"']/g;
                function spinMiss(n) {
                    let t = 0;
                    for (let i = 0; i < n; i++) {
                        t += "Product 0".replace(/[&<>"']/g, esc).length;
                        t += "cr\u00e8me".replace(re, esc).length;
                    }
                    return t;
                }
                spinMiss(2);
                "##,
            )
            .expect("warm");
        if !cfg!(feature = "gc_zeal") {
            let before = total(Event::BuiltinCall);
            assert_eq!(engine.eval_script("spinMiss(10)").expect("spin"), "140");
            assert_eq!(total(Event::BuiltinCall) - before, 0);
        }

        engine
            .eval_script(
                r##"
                var big = "a".repeat(80000);
                var reFuel = /[&<>"']/g;
                /(q)/.exec("q");
                "##,
            )
            .expect("fuel setup");
        for (source, expected_li) in [
            (r#"big.replace(/[&<>"']/g, esc)"#, "7"),
            (r#"big.replace(reFuel, esc)"#, "0"),
        ] {
            engine.eval_script("reFuel.lastIndex = 7;").expect("li");
            engine.realm_mut().vm.reset_fuel(1_000);
            let error = engine.eval_script(source).expect_err("fuel");
            assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
            engine.realm_mut().vm.reset_fuel(u64::MAX);
            assert_eq!(
                engine.eval_script("reFuel.lastIndex").expect("li"),
                expected_li
            );
            assert_eq!(engine.eval_script("RegExp.$1").expect("statics"), "q");
        }
    }
}
