// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::ops::Range;

use crate::builtins::number_ops::{INT_DIGITS, int_digits};
use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::string::{MAX_STRING_UNITS, StringArena, Text, TextBuilder};
use crate::value::{StringId, Value};
use crate::vm::frame::FRAME_IS_ROUND;
use crate::vm::{NATIVE_WORK_PER_STEP, RunStep, TIER_UP_BACK_EDGES, Vm, VmRunGuard};

use super::super::start::rewind_known;
use super::{Direct, LoopGuard, pop_frame_for_unwind};

/// State of an in-loop global replace: remaining ranges, copied prefix, and output builder.
/// Frames at `frame_depth` with base `reg_base` rewind through `step_replace_fast`.
pub(crate) struct ActiveReplace {
    pub(super) input: StringId,
    pub(super) ranges: Vec<Range<u32>>,
    pub(super) index: usize,
    pub(super) copied: u32,
    pub(super) out: TextBuilder,
    pub(super) frame_depth: usize,
    pub(super) reg_base: usize,
    pub(super) extra_params: u16,
}

/// Handles one string or primitive callback result in-loop and seeds the next match.
/// Returns false when the driver must consume the value on its slow path.
#[cold]
#[inline(never)]
pub(super) fn step_replace_fast(vm: &mut Vm, reg_base: u32, value: Value) -> bool {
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
    if ((rep.frame_depth ^ frames.len()) | (rep.reg_base ^ base)) != 0
        || base + 4 + extra > regs.len()
        || rep.index >= rep.ranges.len()
    {
        return false;
    }
    if !append_fast(
        &mut rep.out,
        &heap.strings,
        rep.input,
        rep.copied,
        &rep.ranges[rep.index],
        value,
    ) {
        return false;
    }
    rep.copied = rep.ranges[rep.index].end;
    rep.index += 1;
    if rep.index >= rep.ranges.len() {
        return false;
    }
    tier_up.rounds = rounds;
    if let Some(left) = next_fuel {
        *fuel = left;
    }
    let next = &rep.ranges[rep.index];
    let (ns, ne) = (next.start, next.end);
    let next_slice = heap.strings.slice_match_cached(rep.input, ns, ne);
    if let Some([m, at, inp]) = regs.get_mut(base + 1..base + 4) {
        *m = Value::from_string(next_slice);
        *at = Value::from_i32(ns as i32);
        *inp = Value::from_string(rep.input);
    }
    if extra != 0 {
        regs[base + 4..base + 4 + extra].fill(Value::UNDEFINED);
    }
    #[cfg(test)]
    {
        let reg_end = frames.last().map_or(0, |frame| frame.reg_end() as usize);
        if let Some(unwritten) = regs.get_mut(base + 4 + extra..reg_end) {
            unwritten.fill(Value::from_i32(-559_038_737));
        }
    }
    true
}

#[inline(always)]
fn append_fast(
    out: &mut TextBuilder,
    strings: &StringArena,
    input: StringId,
    copied: u32,
    cur: &Range<u32>,
    value: Value,
) -> bool {
    let Some(in_text) = strings.text(input) else {
        return false;
    };
    if let Some(val_id) = value.as_string() {
        if let (Text::Latin1(in_bytes), Some(Text::Latin1(val_bytes))) =
            (in_text, strings.text(val_id))
        {
            let gap = &in_bytes[copied as usize..cur.start as usize];
            let more = gap.len().saturating_add(val_bytes.len());
            if out.len().saturating_add(more) > MAX_STRING_UNITS as usize || !out.try_reserve(more)
            {
                return false;
            }
            if !gap.is_empty() {
                out.push_latin1(gap);
            }
            if !val_bytes.is_empty() {
                out.push_latin1(val_bytes);
            }
            return true;
        }
        return append_string_slow(out, strings, in_text, copied, cur, val_id);
    }
    if value.is_bool() || value.is_undefined() || value.is_null() {
        return append_prim_slow(out, strings, in_text, copied, cur, value);
    }
    false
}

#[cold]
#[inline(never)]
fn append_string_slow(
    out: &mut TextBuilder,
    strings: &StringArena,
    in_text: Text<'_>,
    copied: u32,
    cur: &Range<u32>,
    val_id: StringId,
) -> bool {
    let gap = in_text.range(&(copied..cur.start));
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
    cur: &Range<u32>,
    value: Value,
) -> bool {
    let gap = in_text.range(&(copied..cur.start));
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
        self.vm.active_replace = self.saved.take();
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
    let saved = vm.active_replace.take();
    vm.active_replace = Some(Box::new(ActiveReplace {
        input,
        ranges,
        index: 0,
        copied: 0,
        out,
        frame_depth: 0,
        reg_base: 0,
        extra_params: direct.params.saturating_sub(3),
    }));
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
            .take()
            .expect("active replace installed");
        (rep.out, rep.copied)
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
