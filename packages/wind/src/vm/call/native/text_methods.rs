// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Native shortcuts for text slicing, padding, repeating, replacing, joining, and `Array.at`.
//! Keeps flat Latin-1 and dense-array calls off `call_known_fallback` and temporary buffers.

use alloc::vec::Vec;

use crate::builtins::string::replace::replace_all_plain;
use crate::heap::{ElementsKind, ObjectKind};
use crate::string::SHORT_ASCII;
use crate::value::{ShapeId, StringId, Value};
use crate::vm::Vm;

use super::parse::flat_latin1;
use super::Shortcut;

const REPEAT_ROPE_MAX: u64 = 32;

/// Reads `this` and `count` from the call window so `run_hot` skips `run_rest` for `repeat`.
/// Missing register slots return `Value::EMPTY` for the regular call path to handle.
#[inline(never)]
pub(super) fn repeat_window(vm: &mut Vm, window: usize, argc: u8) -> Value {
    let Some(&this) = vm.regs.get(window + 1) else {
        return Value::EMPTY;
    };
    let first = if argc >= 1 {
        let Some(&val) = vm.regs.get(window + 2) else {
            return Value::EMPTY;
        };
        val
    } else {
        Value::UNDEFINED
    };
    repeat(vm, argc, this, first)
}

/// Reads `this`, `target`, and `fill` so `run_hot` skips `run_rest` for `padStart`.
/// Missing register slots return `Value::EMPTY` for the regular call path to handle.
#[inline(never)]
pub(super) fn pad_start_window(vm: &mut Vm, window: usize, argc: u8) -> Value {
    let Some(&this) = vm.regs.get(window + 1) else {
        return Value::EMPTY;
    };
    let first = if argc >= 1 {
        let Some(&val) = vm.regs.get(window + 2) else {
            return Value::EMPTY;
        };
        val
    } else {
        Value::UNDEFINED
    };
    let second = if argc >= 2 {
        let Some(&val) = vm.regs.get(window + 3) else {
            return Value::EMPTY;
        };
        val
    } else {
        Value::UNDEFINED
    };
    pad_start(vm, argc, this, first, second)
}

#[inline(never)]
pub(super) fn run(
    vm: &mut Vm,
    shortcut: Shortcut,
    argc: u8,
    this: Value,
    first: Value,
    second: Value,
) -> Value {
    match shortcut {
        Shortcut::STRING_SUBSTRING => substring(vm, argc, this, first, second),
        Shortcut::STRING_SUBSTR => substr(vm, argc, this, first, second),
        Shortcut::STRING_REPEAT => repeat(vm, argc, this, first),
        Shortcut::STRING_PAD_START => pad_start(vm, argc, this, first, second),
        Shortcut::STRING_REPLACE_ALL => replace_all(vm, this, first, second),
        Shortcut::STRING_CONCAT => concat(vm, argc, this, first, second),
        Shortcut::FROM_CODE_POINT => from_code_point(vm, argc, first),
        Shortcut::ARRAY_AT => array_at(vm, argc, this, first),
        _ => Value::EMPTY,
    }
}

fn substring(vm: &mut Vm, argc: u8, this: Value, first: Value, second: Value) -> Value {
    let Some(id) = this.as_string() else {
        return Value::EMPTY;
    };
    let len = vm.heap.strings.len(id);
    let raw_start = if argc == 0 || first.is_undefined() {
        0
    } else {
        let Some(n) = first.as_i32() else {
            return Value::EMPTY;
        };
        n
    };
    let raw_end = if argc < 2 || second.is_undefined() {
        len as i32
    } else {
        let Some(n) = second.as_i32() else {
            return Value::EMPTY;
        };
        n
    };
    let start = (raw_start.max(0) as u32).min(len);
    let end = (raw_end.max(0) as u32).min(len);
    let (from, to) = if start <= end {
        (start, end)
    } else {
        (end, start)
    };
    if from == to {
        return Value::from_string(StringId::EMPTY);
    }
    if from == 0 && to == len {
        return this;
    }
    Value::from_string(vm.heap.strings.slice(id, from, to - from))
}

fn substr(vm: &mut Vm, argc: u8, this: Value, first: Value, second: Value) -> Value {
    let Some(id) = this.as_string() else {
        return Value::EMPTY;
    };
    let len = i64::from(vm.heap.strings.len(id));
    let raw_start = if argc == 0 || first.is_undefined() {
        0
    } else {
        let Some(n) = first.as_i32() else {
            return Value::EMPTY;
        };
        i64::from(n)
    };
    let start = if raw_start < 0 {
        (len + raw_start).max(0)
    } else {
        raw_start.min(len)
    };
    let remaining = len - start;
    let take = if argc < 2 || second.is_undefined() {
        remaining
    } else {
        let Some(n) = second.as_i32() else {
            return Value::EMPTY;
        };
        i64::from(n).clamp(0, remaining)
    };
    if take == 0 {
        return Value::from_string(StringId::EMPTY);
    }
    if start == 0 && take == len {
        return this;
    }
    Value::from_string(vm.heap.strings.slice(id, start as u32, take as u32))
}

fn repeat(vm: &mut Vm, argc: u8, this: Value, first: Value) -> Value {
    let Some(id) = this.as_string() else {
        return Value::EMPTY;
    };
    let count = if argc == 0 || first.is_undefined() {
        0u32
    } else {
        let Some(n) = first.as_i32() else {
            return Value::EMPTY;
        };
        if n < 0 {
            return Value::EMPTY;
        }
        n as u32
    };
    let len = vm.heap.strings.len(id);
    if count == 0 || len == 0 {
        return Value::from_string(StringId::EMPTY);
    }
    let total = u64::from(len) * u64::from(count);
    if total > u64::from(vm.heap.strings.max_string_units()) {
        return Value::EMPTY;
    }
    if count == 1 {
        if total <= u64::from(u32::MAX) {
            if !vm.try_charge_work(total as u32) {
                return Value::EMPTY;
            }
        } else if vm.charge_work(total).is_err() {
            return Value::EMPTY;
        }
        return this;
    }
    if total <= SHORT_ASCII as u64 {
        let total = total as usize;
        let Some(bytes) = flat_latin1(&vm.heap.strings, id) else {
            return Value::EMPTY;
        };
        let mut buf = [0u8; SHORT_ASCII];
        fill_repeated(&mut buf[..total], bytes);
        let is_ascii = vm.heap.strings.is_ascii(id);
        if !vm.try_charge_work(total as u32) {
            return Value::EMPTY;
        }
        let result = if is_ascii {
            vm.heap.strings.alloc_short_inline(buf, total as u8)
        } else {
            vm.heap.strings.intern_latin1(&buf[..total])
        };
        return Value::from_string(result);
    }
    if total <= REPEAT_ROPE_MAX {
        if !vm.try_charge_work(total as u32) {
            return Value::EMPTY;
        }
        let is_ascii = vm.heap.strings.is_ascii(id);
        let is_wide = !is_ascii && vm.heap.strings.is_utf16(id);
        let mut acc: Option<StringId> = None;
        let mut acc_len = 0u32;
        let mut base = id;
        let mut base_len = len;
        let mut rem = count;
        loop {
            if rem & 1 != 0 {
                acc = Some(match acc {
                    None => {
                        acc_len = base_len;
                        base
                    }
                    Some(left) => {
                        acc_len += base_len;
                        vm.heap
                            .strings
                            .alloc_rope_inline(left, base, acc_len, is_ascii, is_wide)
                    }
                });
            }
            rem >>= 1;
            if rem == 0 {
                break;
            }
            base_len *= 2;
            base = vm
                .heap
                .strings
                .alloc_rope_inline(base, base, base_len, is_ascii, is_wide);
        }
        return Value::from_string(acc.unwrap_or(StringId::EMPTY));
    }
    if vm.fuel != u64::MAX
        && (flat_latin1(&vm.heap.strings, id).is_none() || vm.charge_work(total).is_err())
    {
        return Value::EMPTY;
    }
    let total = total as usize;
    let is_ascii = vm.heap.strings.is_ascii(id);
    let Some(bytes) = flat_latin1(&vm.heap.strings, id) else {
        return Value::EMPTY;
    };
    let mut out = Vec::new();
    if out.try_reserve_exact(total).is_err() {
        return Value::EMPTY;
    }
    extend_repeated(&mut out, bytes, total);
    Value::from_string(vm.heap.strings.adopt_latin1_chunk(out, is_ascii))
}

fn pad_start(vm: &mut Vm, argc: u8, this: Value, first: Value, second: Value) -> Value {
    let Some(id) = this.as_string() else {
        return Value::EMPTY;
    };
    let target = if argc == 0 || first.is_undefined() {
        0usize
    } else {
        let Some(n) = first.as_i32() else {
            return Value::EMPTY;
        };
        n.max(0) as usize
    };
    let len = vm.heap.strings.len(id) as usize;
    if target <= len {
        return this;
    }
    let fill_id = if argc < 2 || second.is_undefined() {
        StringId(u32::from(b' ') + 1)
    } else {
        let Some(f) = second.as_string() else {
            return Value::EMPTY;
        };
        f
    };
    if vm.heap.strings.len(fill_id) == 0 {
        return this;
    }
    if target > vm.heap.strings.max_string_units() as usize {
        return Value::EMPTY;
    }
    let need = target - len;
    let both_ascii = vm.heap.strings.is_ascii(id) && vm.heap.strings.is_ascii(fill_id);
    if target <= SHORT_ASCII {
        let (Some(text), Some(fill)) = (
            flat_latin1(&vm.heap.strings, id),
            flat_latin1(&vm.heap.strings, fill_id),
        ) else {
            return Value::EMPTY;
        };
        let mut buf = [0u8; SHORT_ASCII];
        fill_repeated(&mut buf[..need], fill);
        buf[need..target].copy_from_slice(text);
        if !vm.try_charge_work(target as u32) {
            return Value::EMPTY;
        }
        let result = if both_ascii {
            if target == 1 {
                StringId(u32::from(buf[0]) + 1)
            } else {
                vm.heap.strings.alloc_short_inline(buf, target as u8)
            }
        } else {
            vm.heap.strings.intern_latin1(&buf[..target])
        };
        return Value::from_string(result);
    }
    if vm.fuel != u64::MAX && target as u64 > vm.fuel {
        return Value::EMPTY;
    }
    let (Some(text), Some(fill)) = (
        flat_latin1(&vm.heap.strings, id),
        flat_latin1(&vm.heap.strings, fill_id),
    ) else {
        return Value::EMPTY;
    };
    let mut out = Vec::new();
    if out.try_reserve_exact(target).is_err() {
        return Value::EMPTY;
    }
    extend_repeated(&mut out, fill, need);
    out.extend_from_slice(text);
    if target <= u32::MAX as usize {
        if !vm.try_charge_work(target as u32) {
            return Value::EMPTY;
        }
    } else if vm.charge_work(target as u64).is_err() {
        return Value::EMPTY;
    }
    let result = if both_ascii {
        vm.heap.strings.adopt_latin1_chunk(out, true)
    } else {
        vm.heap.strings.adopt_latin1(out)
    };
    Value::from_string(result)
}

fn replace_all(vm: &mut Vm, this: Value, first: Value, second: Value) -> Value {
    let (Some(input), Some(search), Some(with)) =
        (this.as_string(), first.as_string(), second.as_string())
    else {
        return Value::EMPTY;
    };
    if vm.fuel != u64::MAX && u64::from(vm.heap.strings.len(input)) > vm.fuel {
        return Value::EMPTY;
    }
    let Some((result, work)) = replace_all_plain(&mut vm.heap.strings, [input, search, with])
    else {
        return Value::EMPTY;
    };
    if vm.charge_work(work).is_err() {
        return Value::EMPTY;
    }
    Value::from_string(result)
}

fn concat(vm: &mut Vm, argc: u8, this: Value, first: Value, second: Value) -> Value {
    let Some(this_id) = this.as_string() else {
        return Value::EMPTY;
    };
    if argc == 0 {
        return this;
    }
    if argc == 1 {
        let Some(a) = first.as_string() else {
            return Value::EMPTY;
        };
        return vm
            .heap
            .strings
            .concat(this_id, a)
            .map_or(Value::EMPTY, Value::from_string);
    }
    if argc > 2 {
        return Value::EMPTY;
    }
    let (Some(a), Some(b)) = (first.as_string(), second.as_string()) else {
        return Value::EMPTY;
    };
    let tail_len = vm
        .heap
        .strings
        .len(a)
        .saturating_add(vm.heap.strings.len(b));
    let joined = if tail_len <= SHORT_ASCII as u32 {
        let Ok(tail) = vm.heap.strings.concat(a, b) else {
            return Value::EMPTY;
        };
        vm.heap.strings.concat(this_id, tail)
    } else {
        let Ok(head) = vm.heap.strings.concat(this_id, a) else {
            return Value::EMPTY;
        };
        vm.heap.strings.concat(head, b)
    };
    joined.map_or(Value::EMPTY, Value::from_string)
}

fn from_code_point(vm: &mut Vm, argc: u8, first: Value) -> Value {
    if argc == 0 {
        return Value::from_string(StringId::EMPTY);
    }
    if argc != 1 {
        return Value::EMPTY;
    }
    let Some(code) = first.as_i32() else {
        return Value::EMPTY;
    };
    if !(0..=0x10_FFFF).contains(&code) {
        return Value::EMPTY;
    }
    let code = code as u32;
    if code < 128 {
        return Value::from_string(StringId(code + 1));
    }
    if code <= 0xFFFF {
        return Value::from_string(vm.heap.strings.unit_text(code as u16));
    }
    let low = code - 0x1_0000;
    let pair = [
        (0xD800 + (low >> 10)) as u16,
        (0xDC00 + (low & 0x3FF)) as u16,
    ];
    Value::from_string(vm.heap.strings.intern_surrogate_pair(pair))
}

fn array_at(vm: &Vm, argc: u8, this: Value, first: Value) -> Value {
    let Some(id) = this.as_object() else {
        return Value::EMPTY;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array || header.shape == ShapeId::DICT {
        return Value::EMPTY;
    }
    let rel = if argc == 0 || first.is_undefined() {
        0i32
    } else {
        let Some(n) = first.as_i32() else {
            return Value::EMPTY;
        };
        n
    };
    let Some(elements) = header.elements else {
        return Value::UNDEFINED;
    };
    let Some(kind) = vm.heap.elements.get(elements) else {
        return Value::EMPTY;
    };
    let len = kind.len();
    let idx = if rel < 0 {
        i64::from(len) + i64::from(rel)
    } else {
        i64::from(rel)
    };
    if idx < 0 || idx >= i64::from(len) {
        return Value::UNDEFINED;
    }
    let index = idx as u32;
    match kind {
        ElementsKind::Empty => Value::UNDEFINED,
        ElementsKind::PackedI32(data) => data
            .get(index as usize)
            .map_or(Value::UNDEFINED, |&v| Value::from_i32(v)),
        ElementsKind::PackedF64(data) => data
            .get(index as usize)
            .map_or(Value::UNDEFINED, |&v| Value::from_f64(v)),
        ElementsKind::InlineI32 { len, data } => ElementsKind::inline_i32_slice(*len, data)
            .get(index as usize)
            .map_or(Value::UNDEFINED, |&v| Value::from_i32(v)),
        ElementsKind::PackedValues(data) => match data.get(index as usize) {
            Some(&value) if value.is_empty() => Value::EMPTY,
            Some(&value) => value,
            None => Value::UNDEFINED,
        },
        ElementsKind::InlineValue(value) => {
            if value.is_empty() {
                Value::EMPTY
            } else {
                *value
            }
        }
        ElementsKind::Sparse(_) => Value::EMPTY,
    }
}

fn fill_repeated(dst: &mut [u8], pattern: &[u8]) {
    if pattern.is_empty() {
        return;
    }
    if pattern.len() == 1 {
        dst.fill(pattern[0]);
        return;
    }
    let first = dst.len().min(pattern.len());
    dst[..first].copy_from_slice(&pattern[..first]);
    let mut filled = first;
    while filled < dst.len() {
        let take = filled.min(dst.len() - filled);
        dst.copy_within(..take, filled);
        filled += take;
    }
}

fn extend_repeated(out: &mut Vec<u8>, pattern: &[u8], total: usize) {
    if total == 0 || pattern.is_empty() {
        return;
    }
    if pattern.len() == 1 {
        out.resize(out.len() + total, pattern[0]);
        return;
    }
    let base = out.len();
    let first = total.min(pattern.len());
    out.extend_from_slice(&pattern[..first]);
    let mut filled = first;
    while filled < total {
        let take = filled.min(total - filled);
        out.extend_from_within(base..base + take);
        filled += take;
    }
}
