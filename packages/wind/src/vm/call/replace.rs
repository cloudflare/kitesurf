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

const REPLACE_STAGE: usize = 512;

/// State of an in-loop global replace: remaining ranges, copied prefix, and output builder.
/// Frames at `frame_depth` with base `reg_base` rewind through `step_replace_fast`.
pub(crate) struct ActiveReplace {
    pub(super) input: StringId,
    pub(super) ranges: Vec<Range<u32>>,
    pub(super) index: usize,
    pub(super) copied: u32,
    pub(super) stage_len: u16,
    pub(super) stage_cap: u16,
    pub(super) extra_params: u16,
    pub(super) frame_depth: usize,
    pub(super) reg_base: usize,
    pub(super) out: TextBuilder,
    pub(super) stage: [u8; REPLACE_STAGE],
}

impl ActiveReplace {
    #[inline(always)]
    fn refresh_stage_cap(&mut self) {
        self.stage_cap = (MAX_STRING_UNITS as usize)
            .saturating_sub(self.out.len())
            .min(REPLACE_STAGE) as u16;
    }

    /// Flushes staged ASCII bytes into `out`, enforcing the string length limit.
    /// Keeps `stage` intact and returns `false` if `out` cannot reserve the chunk.
    #[cold]
    #[inline(never)]
    fn flush_stage(&mut self) -> bool {
        let len = usize::from(self.stage_len);
        if len != 0 {
            if self.out.len().saturating_add(len) > MAX_STRING_UNITS as usize
                || !self.out.try_reserve(len)
            {
                return false;
            }
            self.out.push_ascii(&self.stage[..len]);
            self.stage_len = 0;
        }
        self.refresh_stage_cap();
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

#[cold]
#[inline(never)]
fn append_ascii_flush(rep: &mut ActiveReplace, gap: &[u8], val_bytes: &[u8]) -> bool {
    if !rep.flush_stage() {
        return false;
    }
    let limit = usize::from(rep.stage_cap).min(REPLACE_STAGE);
    let gap_len = gap.len();
    let val_len = val_bytes.len();
    if gap_len <= limit && val_len <= limit - gap_len {
        let end = gap_len + val_len;
        if gap_len == 1 {
            rep.stage[0] = gap[0];
        } else if gap_len != 0 {
            copy_staged_ascii(&mut rep.stage[..gap_len], gap);
        }
        if val_len == 1 {
            rep.stage[gap_len] = val_bytes[0];
        } else if val_len != 0 {
            copy_staged_ascii(&mut rep.stage[gap_len..end], val_bytes);
        }
        rep.stage_len = end as u16;
        return true;
    }
    let more = gap_len.saturating_add(val_len);
    if rep.out.len().saturating_add(more) > MAX_STRING_UNITS as usize || !rep.out.try_reserve(more)
    {
        return false;
    }
    if gap_len != 0 {
        rep.out.push_ascii(gap);
    }
    if val_len != 0 {
        rep.out.push_ascii(val_bytes);
    }
    rep.refresh_stage_cap();
    true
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
    if !rep.flush_stage() {
        return false;
    }
    let in_text = Text::Latin1(in_bytes);
    let ok = if let Some(val_id) = value.as_string() {
        append_string_slow(
            &mut rep.out,
            strings,
            in_text,
            rep.copied,
            cur_start,
            val_id,
        )
    } else if value.is_bool() || value.is_undefined() || value.is_null() {
        append_prim_slow(&mut rep.out, strings, in_text, rep.copied, cur_start, value)
    } else {
        return false;
    };
    if ok {
        rep.refresh_stage_cap();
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
    if !rep.flush_stage() {
        return false;
    }
    let Some(in_text) = strings.text(rep.input) else {
        return false;
    };
    let ok = if let Some(val_id) = value.as_string() {
        append_string_slow(
            &mut rep.out,
            strings,
            in_text,
            rep.copied,
            cur_start,
            val_id,
        )
    } else if value.is_bool() || value.is_undefined() || value.is_null() {
        append_prim_slow(&mut rep.out, strings, in_text, rep.copied, cur_start, value)
    } else {
        return false;
    };
    if ok {
        rep.refresh_stage_cap();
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
    let Some(val_id) = value.as_string() else {
        return append_value_slow(rep, strings, in_bytes, cur_start, value);
    };
    let Some(val_bytes) = strings.ascii_bytes(val_id) else {
        return append_value_slow(rep, strings, in_bytes, cur_start, value);
    };
    let Some(gap) = in_bytes.get(rep.copied as usize..cur_start as usize) else {
        return false;
    };
    let pos = usize::from(rep.stage_len);
    let limit = usize::from(rep.stage_cap).min(REPLACE_STAGE);
    let room = limit.saturating_sub(pos);
    let gap_len = gap.len();
    let val_len = val_bytes.len();
    if gap_len > room || val_len > room - gap_len {
        return append_ascii_flush(rep, gap, val_bytes);
    }
    let after_gap = pos + gap_len;
    let end = after_gap + val_len;
    if gap_len == 1 {
        rep.stage[pos] = gap[0];
    } else if gap_len != 0 {
        copy_staged_ascii(&mut rep.stage[pos..after_gap], gap);
    }
    if val_len == 1 {
        rep.stage[after_gap] = val_bytes[0];
    } else if val_len != 0 {
        copy_staged_ascii(&mut rep.stage[after_gap..end], val_bytes);
    }
    rep.stage_len = end as u16;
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
    let next_slice = if let Some(in_bytes) = heap.strings.ascii_bytes(input) {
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
            slot.stage_len = 0;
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
    if !rep.flush_stage() {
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
    rep.refresh_stage_cap();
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
    let out = match vm.heap.strings.read(input) {
        Text::Latin1(bytes) => TextBuilder::with_capacity(bytes.len()),
        Text::Utf16(_) | Text::Wide(_) => TextBuilder::default(),
    };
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
    if let Some(rep) = vm.active_replace.as_deref_mut() {
        rep.input = input;
        rep.ranges = ranges;
        rep.index = 0;
        rep.copied = 0;
        rep.stage_len = 0;
        rep.stage_cap = REPLACE_STAGE as u16;
        rep.extra_params = extra_params;
        rep.frame_depth = 0;
        rep.reg_base = 0;
        rep.out = out;
    } else {
        vm.active_replace = Some(Box::new(ActiveReplace {
            input,
            ranges,
            index: 0,
            copied: 0,
            stage_len: 0,
            stage_cap: REPLACE_STAGE as u16,
            extra_params,
            frame_depth: 0,
            reg_base: 0,
            out,
            stage: [0u8; REPLACE_STAGE],
        }));
    }
    let guard = ActiveReplaceGuard {
        vm,
        saved,
        callers,
        active,
    };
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
    let (mut out, copied) = {
        let rep = guard
            .vm
            .active_replace
            .as_deref_mut()
            .expect("active replace installed");
        if !rep.flush_stage() {
            return Err(JsError::new(ErrorKind::RangeError, "Invalid string length"));
        }
        (core::mem::take(&mut rep.out), rep.copied)
    };
    drop(guard);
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
