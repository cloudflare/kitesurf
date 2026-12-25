// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::ops::Range;

use crate::builtins::number_ops::{INT_DIGITS, int_digits};
use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::string::{MAX_STRING_UNITS, StringArena, Text, TextBuilder, copy_slice_no_bulk};
use crate::value::{StringId, Value};
use crate::vm::frame::FRAME_IS_ROUND;
use crate::vm::{NATIVE_WORK_PER_STEP, RunStep, TIER_UP_BACK_EDGES, Vm, VmRunGuard};

use super::super::start::rewind_known;
use super::{Direct, LoopGuard, pop_frame_for_unwind};

const REPLACE_ASCII_MAX: usize = 512 * 1024;
const REPLACE_RETAIN_MAX: usize = 64 * 1024;

/// State of an in-loop global replace: remaining ranges, copied prefix, and output builder.
/// Frames at `frame_depth` with base `reg_base` rewind through `step_replace_fast`.
pub(crate) struct ActiveReplace {
    pub(super) input: StringId,
    pub(super) ranges: Vec<Range<u32>>,
    pub(super) index: usize,
    pub(super) copied: u32,
    pub(super) in_ascii: Vec<u8>,
    pub(super) ascii_buf: Vec<u8>,
    pub(super) ascii_len: usize,
    pub(super) ascii_limit: usize,
    pub(super) extra_params: u16,
    pub(super) frame_depth: usize,
    pub(super) reg_base: usize,
    pub(super) out: TextBuilder,
}

impl ActiveReplace {
    pub(crate) fn memory_bytes(&self) -> usize {
        use crate::vm::memory::list;
        size_of::<Self>() + list(&self.ranges) + list(&self.in_ascii) + list(&self.ascii_buf)
    }

    #[inline(always)]
    fn refresh_ascii_limit(&mut self) {
        self.ascii_limit = (MAX_STRING_UNITS as usize)
            .saturating_sub(self.out.len())
            .min(self.ascii_buf.len());
    }

    /// Flushes staged ASCII bytes into `out`, enforcing the string length limit.
    /// Keeps `ascii_buf` intact and returns `false` if `out` cannot reserve the chunk.
    #[cold]
    #[inline(never)]
    fn flush_ascii(&mut self) -> bool {
        if self.ascii_len != 0 {
            if self.out.len().saturating_add(self.ascii_len) > MAX_STRING_UNITS as usize
                || !self.out.try_reserve(self.ascii_len)
            {
                return false;
            }
            self.out.push_ascii(&self.ascii_buf[..self.ascii_len]);
            self.ascii_len = 0;
        }
        self.refresh_ascii_limit();
        true
    }
}

#[inline(always)]
fn copy_up_to_8_ascii(mut dst: &mut [u8], mut src: &[u8]) {
    if let Some((s, _)) = src.split_first_chunk::<8>() {
        if let Some((d, _)) = dst.split_first_chunk_mut::<8>() {
            *d = *s;
        }
        return;
    }
    if let Some((s, st)) = src.split_first_chunk::<4>() {
        if let Some((d, dt)) = core::mem::take(&mut dst).split_first_chunk_mut::<4>() {
            *d = *s;
            dst = dt;
        }
        src = st;
    }
    if let Some((s, st)) = src.split_first_chunk::<2>() {
        if let Some((d, dt)) = core::mem::take(&mut dst).split_first_chunk_mut::<2>() {
            *d = *s;
            dst = dt;
        }
        src = st;
    }
    if let (Some(&b), Some(d)) = (src.first(), dst.first_mut()) {
        *d = b;
    }
}

#[inline(always)]
fn copy_staged_ascii(dst: &mut [u8], src: &[u8]) {
    if src.len() <= 8 {
        copy_up_to_8_ascii(dst, src);
    } else {
        copy_slice_no_bulk(dst, src);
    }
}

#[inline(always)]
fn copy_gap_and_val(dst: &mut [u8], pos: usize, gap: &[u8], val: &[u8]) -> usize {
    let after_gap = pos + gap.len();
    let end = after_gap + val.len();
    if gap.len() == 1 {
        dst[pos] = gap[0];
    } else if !gap.is_empty() {
        copy_staged_ascii(&mut dst[pos..after_gap], gap);
    }
    if val.len() == 1 {
        dst[after_gap] = val[0];
    } else if !val.is_empty() {
        copy_staged_ascii(&mut dst[after_gap..end], val);
    }
    end
}

#[cold]
#[inline(never)]
fn append_ascii_grow(rep: &mut ActiveReplace, gap: &[u8], val_bytes: &[u8]) -> bool {
    let more = gap.len().saturating_add(val_bytes.len());
    let used = rep.out.len().saturating_add(rep.ascii_len);
    if used.saturating_add(more) > MAX_STRING_UNITS as usize {
        return false;
    }
    if rep.out.len() == 0 && rep.ascii_len.saturating_add(more) <= REPLACE_ASCII_MAX {
        let wanted = rep.ascii_len.saturating_add(more);
        let new_cap = wanted
            .max(rep.ascii_buf.len().saturating_mul(2))
            .clamp(512, REPLACE_ASCII_MAX);
        let additional = new_cap.saturating_sub(rep.ascii_buf.len());
        if rep.ascii_buf.try_reserve_exact(additional).is_err() {
            return false;
        }
        rep.ascii_buf.resize(new_cap, 0);
        rep.refresh_ascii_limit();
        let start = rep.ascii_len;
        rep.ascii_len = copy_gap_and_val(&mut rep.ascii_buf, start, gap, val_bytes);
        return true;
    }
    if !rep.flush_ascii() {
        return false;
    }
    if more <= rep.ascii_limit {
        rep.ascii_len = copy_gap_and_val(&mut rep.ascii_buf, 0, gap, val_bytes);
        return true;
    }
    if !rep.out.try_reserve(more) {
        return false;
    }
    if !gap.is_empty() {
        rep.out.push_ascii(gap);
    }
    if !val_bytes.is_empty() {
        rep.out.push_ascii(val_bytes);
    }
    rep.refresh_ascii_limit();
    true
}

#[cold]
#[inline(never)]
fn append_ascii_grow_at(rep: &mut ActiveReplace, cur_start: u32, val_bytes: &[u8]) -> bool {
    let start = rep.copied as usize;
    let end = cur_start as usize;
    let in_ascii = core::mem::take(&mut rep.in_ascii);
    let ok = match in_ascii.get(start..end) {
        Some(gap) => append_ascii_grow(rep, gap, val_bytes),
        None => false,
    };
    rep.in_ascii = in_ascii;
    ok
}

#[cold]
#[inline(never)]
fn append_value_to_out(
    out: &mut TextBuilder,
    strings: &StringArena,
    in_text: Text<'_>,
    copied: u32,
    cur_start: u32,
    value: Value,
) -> bool {
    if let Some(val_id) = value.as_string() {
        append_string_slow(out, strings, in_text, copied, cur_start, val_id)
    } else if value.is_bool() || value.is_undefined() || value.is_null() {
        append_prim_slow(out, strings, in_text, copied, cur_start, value)
    } else {
        false
    }
}

#[cold]
#[inline(never)]
fn append_value_slow(
    rep: &mut ActiveReplace,
    strings: &StringArena,
    in_bytes: &[u8],
    cur_start: u32,
    value: Value,
) -> bool {
    if !rep.flush_ascii() {
        return false;
    }
    let in_text = Text::Latin1(in_bytes);
    let ok = append_value_to_out(&mut rep.out, strings, in_text, rep.copied, cur_start, value);
    if ok {
        rep.refresh_ascii_limit();
    }
    ok
}

#[cold]
#[inline(never)]
fn append_non_ascii(
    rep: &mut ActiveReplace,
    strings: &StringArena,
    cur_start: u32,
    value: Value,
) -> bool {
    if !rep.flush_ascii() {
        return false;
    }
    let Some(in_text) = strings.text(rep.input) else {
        return false;
    };
    let ok = append_value_to_out(&mut rep.out, strings, in_text, rep.copied, cur_start, value);
    if ok {
        rep.refresh_ascii_limit();
    }
    ok
}

#[cold]
#[inline(never)]
fn slice_next_other(strings: &mut StringArena, input: StringId, start: u32, end: u32) -> StringId {
    strings.slice_match_cached(input, start, end)
}

#[cold]
#[inline(never)]
fn clear_replace_extra(regs: &mut [Value], from: usize, to: usize) {
    if let Some(missing) = regs.get_mut(from..to) {
        missing.fill(Value::UNDEFINED);
    }
}

enum NextSlice {
    Ready(StringId),
    Key(u64),
    Other,
}

#[inline(always)]
fn extract_next_key(in_bytes: &[u8], ns: u32, ne: u32) -> NextSlice {
    let next_len = ne.saturating_sub(ns) as usize;
    if next_len == 0 {
        return NextSlice::Ready(StringId::EMPTY);
    }
    if next_len == 1 {
        return match in_bytes.get(ns as usize) {
            Some(&byte) => NextSlice::Ready(StringId(u32::from(byte) + 1)),
            None => NextSlice::Other,
        };
    }
    if next_len == 2 {
        let Some(&[b0, b1]) = in_bytes
            .get(ns as usize..)
            .and_then(|s| s.first_chunk::<2>())
        else {
            return NextSlice::Other;
        };
        let key = 2u64 | (u64::from(b0) << 8) | (u64::from(b1) << 16);
        return NextSlice::Key(key);
    }
    if (3..=7).contains(&next_len) {
        let Some(slice) = in_bytes.get(ns as usize..).and_then(|s| s.get(..next_len)) else {
            return NextSlice::Other;
        };
        let mut key = next_len as u64;
        for (i, &b) in slice.iter().enumerate() {
            key |= u64::from(b) << ((i + 1) * 8);
        }
        return NextSlice::Key(key);
    }
    NextSlice::Other
}

#[inline(always)]
fn next_ascii_slice(
    strings: &mut StringArena,
    input: StringId,
    next: NextSlice,
    ns: u32,
    ne: u32,
) -> StringId {
    match next {
        NextSlice::Ready(id) => id,
        NextSlice::Key(key) => match strings.probe_short_key(key) {
            Some(id) => id,
            None => strings.intern_short_key_miss(key),
        },
        NextSlice::Other => slice_next_other(strings, input, ns, ne),
    }
}

#[inline(always)]
fn append_ascii_step(
    rep: &mut ActiveReplace,
    strings: &StringArena,
    in_bytes: &[u8],
    cur_start: u32,
    value: Value,
) -> bool {
    let Some(val_bytes) = value
        .as_string()
        .and_then(|val_id| strings.ascii_bytes(val_id))
    else {
        return append_value_slow(rep, strings, in_bytes, cur_start, value);
    };
    let Some(gap) = in_bytes.get(rep.copied as usize..cur_start as usize) else {
        return false;
    };
    let pos = rep.ascii_len;
    let room = rep.ascii_limit.saturating_sub(pos);
    if gap.len().saturating_add(val_bytes.len()) > room {
        return append_ascii_grow(rep, gap, val_bytes);
    }
    rep.ascii_len = copy_gap_and_val(&mut rep.ascii_buf, pos, gap, val_bytes);
    true
}

#[inline(always)]
fn append_ascii_step_cached(
    rep: &mut ActiveReplace,
    strings: &StringArena,
    cur_start: u32,
    value: Value,
) -> bool {
    let Some(val_bytes) = value
        .as_string()
        .and_then(|val_id| strings.ascii_bytes(val_id))
    else {
        let in_ascii = core::mem::take(&mut rep.in_ascii);
        let ok = append_value_slow(rep, strings, &in_ascii, cur_start, value);
        rep.in_ascii = in_ascii;
        return ok;
    };
    let start = rep.copied as usize;
    let end_in = cur_start as usize;
    if start > end_in || end_in > rep.in_ascii.len() {
        return false;
    }
    let pos = rep.ascii_len;
    let room = rep.ascii_limit.saturating_sub(pos);
    if end_in.saturating_sub(start).saturating_add(val_bytes.len()) > room {
        return append_ascii_grow_at(rep, cur_start, val_bytes);
    }
    let in_ascii = &rep.in_ascii;
    let ascii_buf = &mut rep.ascii_buf;
    let gap = &in_ascii[start..end_in];
    rep.ascii_len = copy_gap_and_val(ascii_buf, pos, gap, val_bytes);
    true
}

crate::vm::slot::slot_dispatch!(
    pub(super) fn step_replace_fast -> (
        step_replace_fast_slot,
        step_replace_fast_slow,
        step_replace_fast_body
    )(
        vm: &mut Vm,
        reg_base: u32,
        value: Value,
    ) -> bool
);

/// Handles one string or primitive callback result in-loop and seeds the next match.
/// Returns false when the driver must consume the value on its slow path.
#[inline(always)]
fn step_replace_fast_body(vm: &mut Vm, reg_base: u32, value: Value) -> bool {
    let rounds = vm.tier_up.rounds.wrapping_add(1);
    if (rounds & (TIER_UP_BACK_EDGES - 1)) == 0 || vm.heap.call_limit() == 0 {
        return false;
    }
    let next_fuel = if vm.fuel == u64::MAX {
        None
    } else if vm.fuel <= 1 {
        return false;
    } else {
        Some(vm.fuel - 1)
    };
    let base = reg_base as usize;
    let Vm {
        active_replace,
        heap,
        regs,
        frames,
        tier_up,
        fuel,
        ..
    } = vm;
    let Some(rep) = active_replace.as_deref_mut() else {
        return false;
    };
    let extra = usize::from(rep.extra_params);
    let Some(end_reg) = base.checked_add(4 + extra) else {
        return false;
    };
    if ((rep.frame_depth ^ frames.len()) | (rep.reg_base ^ base)) != 0 || end_reg > regs.len() {
        return false;
    }
    let idx = rep.index;
    let Some(cur) = rep.ranges.get(idx) else {
        return false;
    };
    let (cur_start, cur_end) = (cur.start, cur.end);
    let input = rep.input;
    let next_idx = idx + 1;
    let next_range = rep.ranges.get(next_idx).map(|r| (r.start, r.end));
    let next_slice = if !rep.in_ascii.is_empty() {
        if !append_ascii_step_cached(rep, &heap.strings, cur_start, value) {
            return false;
        }
        rep.copied = cur_end;
        rep.index = next_idx;
        let Some((ns, ne)) = next_range else {
            return false;
        };
        let next = extract_next_key(&rep.in_ascii, ns, ne);
        next_ascii_slice(&mut heap.strings, input, next, ns, ne)
    } else if let Some(in_bytes) = heap.strings.ascii_bytes(input) {
        if !append_ascii_step(rep, &heap.strings, in_bytes, cur_start, value) {
            return false;
        }
        rep.copied = cur_end;
        rep.index = next_idx;
        let Some((ns, ne)) = next_range else {
            return false;
        };
        let next = extract_next_key(in_bytes, ns, ne);
        next_ascii_slice(&mut heap.strings, input, next, ns, ne)
    } else {
        if !append_non_ascii(rep, &heap.strings, cur_start, value) {
            return false;
        }
        rep.copied = cur_end;
        rep.index = next_idx;
        let Some((ns, ne)) = next_range else {
            return false;
        };
        slice_next_other(&mut heap.strings, input, ns, ne)
    };
    let Some((ns, _)) = next_range else {
        return false;
    };
    tier_up.rounds = rounds;
    if let Some(left) = next_fuel {
        *fuel = left;
    }
    if let Some([m, at, inp]) = regs.get_mut(base + 1..base + 4) {
        *m = Value::from_string(next_slice);
        *at = Value::from_i32(ns as i32);
        *inp = Value::from_string(input);
    }
    if extra != 0 {
        clear_replace_extra(regs, base + 4, end_reg);
    }
    #[cfg(test)]
    {
        let reg_end = frames.last().map_or(0, |frame| frame.reg_end() as usize);
        if let Some(unwritten) = regs.get_mut(end_reg..reg_end) {
            unwritten.fill(Value::from_i32(-559_038_737));
        }
    }
    true
}

#[cold]
#[inline(never)]
fn append_string_slow(
    out: &mut TextBuilder,
    strings: &StringArena,
    in_text: Text<'_>,
    copied: u32,
    cur_start: u32,
    val_id: StringId,
) -> bool {
    let gap = in_text.range(&(copied..cur_start));
    let gap_len = gap.len();
    let val_len = strings.len(val_id) as usize;
    let total = gap_len.saturating_add(val_len);
    if out.len().saturating_add(total) > MAX_STRING_UNITS as usize || !out.try_reserve(total) {
        return false;
    }
    if gap_len != 0 {
        out.push_text(gap);
    }
    if val_len != 0 {
        out.push_string(strings, val_id);
    }
    true
}

#[cold]
#[inline(never)]
fn append_prim_slow(
    out: &mut TextBuilder,
    strings: &StringArena,
    in_text: Text<'_>,
    copied: u32,
    cur_start: u32,
    value: Value,
) -> bool {
    let gap = in_text.range(&(copied..cur_start));
    let gap_len = gap.len();
    let total = gap_len.saturating_add(16);
    if out.len().saturating_add(total) > MAX_STRING_UNITS as usize || !out.try_reserve(total) {
        return false;
    }
    if gap_len != 0 {
        out.push_text(gap);
    }
    out.push_primitive(strings, value);
    true
}

struct ActiveReplaceGuard<'a> {
    vm: &'a mut Vm,
    saved: Option<Box<ActiveReplace>>,
    callers: usize,
    active: (usize, usize, usize, u32),
}

impl Drop for ActiveReplaceGuard<'_> {
    fn drop(&mut self) {
        while self.vm.frames.len() > self.callers {
            pop_frame_for_unwind(self.vm);
        }
        let (body, code, upvals, upvals_len) = self.active;
        crate::vm::slot::set_active_frame(body, code, upvals, upvals_len);
        if let Some(saved) = self.saved.take() {
            self.vm.active_replace = Some(saved);
        } else if let Some(slot) = self.vm.active_replace.as_deref_mut() {
            slot.frame_depth = 0;
            slot.input = StringId::EMPTY;
            slot.ranges = Vec::new();
            slot.out = TextBuilder::default();
            slot.in_ascii.clear();
            if slot.in_ascii.capacity() > REPLACE_RETAIN_MAX {
                slot.in_ascii = Vec::new();
            }
            slot.ascii_buf.clear();
            if slot.ascii_buf.capacity() > REPLACE_RETAIN_MAX {
                slot.ascii_buf = Vec::new();
            }
            slot.ascii_len = 0;
            slot.ascii_limit = 0;
        }
    }
}

fn sync_replace_frame(vm: &mut Vm) {
    let reg_base = vm.top_reg_base();
    let frame_depth = vm.frames.len();
    if let Some(rep) = vm.active_replace.as_deref_mut() {
        rep.reg_base = reg_base;
        rep.frame_depth = frame_depth;
    }
}

/// Refreshes the static active-frame cells from the current top frame.
/// Keeps nested loops and accessor calls reading the frame they are running.
#[inline(always)]
fn sync_active_frame(vm: &mut Vm) {
    let Some(frame) = vm.frames.last().copied() else {
        return;
    };
    if frame.body() == 0 {
        return;
    }
    let _ = crate::vm::dispatch_cold::Resume::at_regs(vm.regs.as_mut_ptr(), &frame);
}

/// Pushes the replace callback frame, syncs active cells, and seeds its match slice.
/// Nothing allocates or reaches a safe point between slicing and the register write.
#[inline(never)]
fn push_replace_frame(
    vm: &mut Vm,
    direct: &Direct,
    input: StringId,
    start: u32,
    end: u32,
) -> Result<(), JsError> {
    direct.push(
        vm,
        [
            Value::UNDEFINED,
            Value::from_i32(start as i32),
            Value::from_string(input),
        ],
        FRAME_IS_ROUND,
    )?;
    sync_replace_frame(vm);
    sync_active_frame(vm);
    let base = vm.top_reg_base();
    let slice = vm.heap.strings.slice_match_cached(input, start, end);
    if let Some(slot) = vm.regs.get_mut(base + 1) {
        *slot = Value::from_string(slice);
    }
    Ok(())
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn primitive_len(value: Value) -> Option<usize> {
    if let Some(int) = value.as_i32() {
        let mut buf = [0u8; INT_DIGITS];
        return Some(int_digits(int, 10, &mut buf).len());
    }
    if value.is_f64() {
        let mut buf = ryu_js::Buffer::new();
        return Some(buf.format(value.as_f64_unchecked()).len());
    }
    match value.as_bool() {
        Some(true) => Some(4),
        Some(false) => Some(5),
        None if value.is_undefined() => Some(9),
        None if value.is_null() => Some(4),
        None => None,
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn append_replace_slow(
    vm: &mut Vm,
    input: StringId,
    value: Value,
    replacement: Option<StringId>,
) -> Result<(), JsError> {
    let repl_len = match replacement {
        Some(id) => vm.heap.strings.len(id) as usize,
        None => primitive_len(value).unwrap_or(0),
    };
    let Vm {
        active_replace,
        heap,
        ..
    } = vm;
    let Some(rep) = active_replace.as_deref_mut() else {
        return Ok(());
    };
    if !rep.flush_ascii() {
        return Err(JsError::new(ErrorKind::RangeError, "Invalid string length"));
    }
    let cur_start = rep.ranges[rep.index].start;
    let cur_end = rep.ranges[rep.index].end;
    let copied = rep.copied;
    let strings = &mut heap.strings;
    let gap = strings.read(input).range(&(copied..cur_start));
    let gap_len = gap.len();
    let total = gap_len.saturating_add(repl_len);
    if rep.out.len().saturating_add(total) > MAX_STRING_UNITS as usize
        || !rep.out.try_reserve(total)
    {
        return Err(JsError::new(ErrorKind::RangeError, "Invalid string length"));
    }
    if gap_len != 0 {
        rep.out.push_text(gap);
    }
    match replacement {
        Some(id) => rep.out.push_string(strings, id),
        None => {
            rep.out.push_primitive(strings, value);
        }
    }
    rep.copied = cur_end;
    rep.index += 1;
    rep.refresh_ascii_limit();
    Ok(())
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn consume_replace_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    input: StringId,
    value: Value,
    callers: usize,
) -> Result<(), JsError> {
    let replacement = if let Some(id) = value.as_string() {
        Some(id)
    } else if value.is_i32()
        || value.is_f64()
        || value.is_bool()
        || value.is_undefined()
        || value.is_null()
    {
        None
    } else {
        while vm.frames.len() > callers {
            pop_frame_for_unwind(vm);
        }
        sync_active_frame(vm);
        let base = vm.enter_roots();
        vm.root_temp(value);
        let result = crate::builtins::to_str(vm, host, value);
        vm.exit_roots(base);
        Some(result?)
    };
    let roots = vm.heap.roots.len();
    if let Some(id) = replacement {
        vm.root_temp(Value::from_string(id));
    }
    let result = append_replace_slow(vm, input, value, replacement);
    vm.heap.roots.truncate(roots);
    result
}

#[inline(never)]
fn run_replace_driver(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    direct: &Direct,
    input: StringId,
    ranges: &mut Vec<Range<u32>>,
    callers: usize,
) -> Result<Value, JsError> {
    let ranges = core::mem::take(ranges);
    let active = (
        crate::vm::slot::active_body(),
        crate::vm::slot::active_code(),
        crate::vm::slot::active_upvals(),
        crate::vm::slot::active_upvals_len(),
    );
    let reuse = vm
        .active_replace
        .as_deref()
        .is_some_and(|rep| rep.frame_depth == 0);
    let saved = if reuse {
        None
    } else {
        vm.active_replace.take()
    };
    let extra_params = direct.params.saturating_sub(3);
    let in_len = vm.heap.strings.len(input) as usize;
    if let Some(rep) = vm.active_replace.as_deref_mut() {
        rep.input = input;
        rep.ranges = ranges;
        rep.index = 0;
        rep.copied = 0;
        rep.in_ascii.clear();
        rep.ascii_buf.clear();
        rep.ascii_len = 0;
        rep.ascii_limit = 0;
        rep.extra_params = extra_params;
        rep.frame_depth = 0;
        rep.reg_base = 0;
        rep.out = TextBuilder::default();
    } else {
        vm.active_replace = Some(Box::new(ActiveReplace {
            input,
            ranges,
            index: 0,
            copied: 0,
            in_ascii: Vec::new(),
            ascii_buf: Vec::new(),
            ascii_len: 0,
            ascii_limit: 0,
            extra_params,
            frame_depth: 0,
            reg_base: 0,
            out: TextBuilder::default(),
        }));
    }
    let guard = ActiveReplaceGuard {
        vm,
        saved,
        callers,
        active,
    };
    {
        let rep = guard
            .vm
            .active_replace
            .as_deref_mut()
            .expect("active replace");
        let strings = &mut guard.vm.heap.strings;
        if rep.ranges.len() >= 4
            && let Some(bytes) = strings.fast_ascii_bytes(input)
            && bytes.len() <= REPLACE_ASCII_MAX
        {
            rep.in_ascii.extend_from_slice(bytes.as_bytes());
        }
        let is_ascii = !rep.in_ascii.is_empty() || strings.ascii_bytes(input).is_some();
        if is_ascii {
            let init_cap = if rep.ranges.len() >= 16 {
                in_len.saturating_mul(2).clamp(512, 256 * 1024)
            } else {
                in_len.clamp(64, 512 * 1024)
            };
            let additional = init_cap.saturating_sub(rep.ascii_buf.len());
            if rep.ascii_buf.try_reserve_exact(additional).is_err() {
                return Err(JsError::new(ErrorKind::RangeError, "Invalid string length"));
            }
            rep.ascii_buf.resize(init_cap, 0u8);
            rep.out = TextBuilder::default();
            rep.refresh_ascii_limit();
        } else {
            rep.ascii_buf.clear();
            rep.ascii_len = 0;
            rep.ascii_limit = 0;
            rep.out = match strings.read(input) {
                Text::Latin1(bytes) => TextBuilder::with_capacity(bytes.len()),
                Text::Utf16(_) | Text::Wide(_) => TextBuilder::default(),
            };
        }
    }
    if guard.vm.fuel != u64::MAX {
        guard.vm.charge_work(NATIVE_WORK_PER_STEP)?;
    }
    let (first_start, first_end) = {
        let rep = guard.vm.active_replace.as_deref().expect("active replace");
        let range = &rep.ranges[0];
        (range.start, range.end)
    };
    push_replace_frame(guard.vm, direct, input, first_start, first_end)?;
    let roots = guard.vm.heap.roots.len();
    loop {
        let step = guard.vm.run_bytecode(host);
        guard.vm.heap.roots.truncate(roots);
        let RunStep::Return(value) = step else {
            continue;
        };
        if guard.vm.pending_error.is_some() || guard.vm.pending_throw.is_some() {
            return Err(guard.vm.take_failure(host));
        }
        if guard.vm.pending_thrown_error.is_some() {
            guard.vm.clear_pending_thrown();
        }
        if guard
            .vm
            .active_replace
            .as_deref()
            .is_none_or(|rep| rep.index >= rep.ranges.len())
        {
            break;
        }
        consume_replace_slow(guard.vm, host, input, value, callers)?;
        if guard
            .vm
            .active_replace
            .as_deref()
            .is_none_or(|rep| rep.index >= rep.ranges.len())
        {
            break;
        }
        guard.vm.safe_point(host);
        guard.vm.tier_up.rounds = guard.vm.tier_up.rounds.wrapping_add(1);
        if guard.vm.fuel != u64::MAX {
            guard.vm.charge_work(NATIVE_WORK_PER_STEP)?;
        }
        let (next_start, next_end) = {
            let rep = guard.vm.active_replace.as_deref().expect("active replace");
            let range = &rep.ranges[rep.index];
            (range.start, range.end)
        };
        if guard.vm.frames.len() > callers {
            rewind_known(guard.vm, 3, usize::from(direct.params));
            sync_active_frame(guard.vm);
            let base = guard.vm.top_reg_base();
            let next_slice = guard
                .vm
                .heap
                .strings
                .slice_match_cached(input, next_start, next_end);
            if let Some([m, at, inp]) = guard.vm.regs.get_mut(base + 1..base + 4) {
                *m = Value::from_string(next_slice);
                *at = Value::from_i32(next_start as i32);
                *inp = Value::from_string(input);
            }
        } else {
            push_replace_frame(guard.vm, direct, input, next_start, next_end)?;
        }
    }
    let (mut out, mut ascii_buf, ascii_len, in_ascii, copied) = {
        let rep = guard
            .vm
            .active_replace
            .as_deref_mut()
            .expect("active replace installed");
        (
            core::mem::take(&mut rep.out),
            core::mem::take(&mut rep.ascii_buf),
            rep.ascii_len,
            core::mem::take(&mut rep.in_ascii),
            rep.copied,
        )
    };
    drop(guard);
    if out.len() == 0 && !in_ascii.is_empty() {
        let tail = in_ascii.get(copied as usize..).unwrap_or(&[]);
        let tail_len = tail.len();
        let total = ascii_len.saturating_add(tail_len);
        if total > MAX_STRING_UNITS as usize {
            return Err(JsError::new(ErrorKind::RangeError, "Invalid string length"));
        }
        if total <= crate::string::SHORT_ASCII {
            let mut bytes = [0u8; crate::string::SHORT_ASCII];
            bytes[..ascii_len].copy_from_slice(&ascii_buf[..ascii_len]);
            bytes[ascii_len..total].copy_from_slice(tail);
            return Ok(Value::from_string(
                vm.heap.strings.intern_ascii(&bytes[..total]),
            ));
        }
        if ascii_buf.len() < total {
            if ascii_buf.try_reserve(total - ascii_buf.len()).is_err() {
                return Err(JsError::new(ErrorKind::RangeError, "Invalid string length"));
            }
            ascii_buf.resize(total, 0);
        }
        ascii_buf.truncate(total);
        ascii_buf[ascii_len..total].copy_from_slice(tail);
        return Ok(Value::from_string(vm.heap.strings.adopt_ascii(ascii_buf)));
    }
    if ascii_len != 0 {
        if out.len().saturating_add(ascii_len) > MAX_STRING_UNITS as usize
            || !out.try_reserve(ascii_len)
        {
            return Err(JsError::new(ErrorKind::RangeError, "Invalid string length"));
        }
        out.push_ascii(&ascii_buf[..ascii_len]);
    }
    let input_len = vm.heap.strings.len(input);
    let tail = vm.heap.strings.read(input).range(&(copied..input_len));
    let tail_len = tail.len();
    if out.len().saturating_add(tail_len) > MAX_STRING_UNITS as usize || !out.try_reserve(tail_len)
    {
        return Err(JsError::new(ErrorKind::RangeError, "Invalid string length"));
    }
    if tail_len != 0 {
        out.push_text(tail);
    }
    Ok(Value::from_string(out.finish(&mut vm.heap.strings)))
}

/// Runs a plain unbound replacer for every range inside `run_u32` when possible.
/// Returns `Ok(None)` for bound, native, proxy, or stack-limited callbacks.
pub(crate) fn replace_in_loop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    function: Value,
    input: StringId,
    ranges: &mut Vec<Range<u32>>,
) -> Result<Option<Value>, JsError> {
    super::super::super::slot::with_slot(vm, |vm| {
        vm.clear_pending_thrown();
        let Some(direct) =
            Direct::new(vm, function, Value::UNDEFINED).filter(|direct| direct.bound.is_empty())
        else {
            return Ok(None);
        };
        if !vm.enter_stack_guard(1) {
            return Ok(None);
        }
        let base_roots = vm.enter_roots();
        vm.root_temp(function);
        vm.root_temp(direct.this);
        vm.root_temp(Value::from_string(input));
        let callers = vm.frames.len();
        let mut loop_guard = LoopGuard {
            run: VmRunGuard::new(vm, callers),
            entered: true,
        };
        let result = run_replace_driver(loop_guard.run.vm, host, &direct, input, ranges, callers);
        loop_guard.run.armed = false;
        drop(loop_guard);
        vm.exit_roots(base_roots);
        result.map(Some)
    })
}

#[cfg(test)]
#[path = "replace_tests.rs"]
mod tests;
