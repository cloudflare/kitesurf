// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Instructions with their own number behind `Ext` that short loops run all the time. They stay
//! in the running function, so the interpreter loop can go on without looking anything up.

use core::num::NonZeroI32;

use super::{Vm, iter, ops, upvalue};
use crate::compiler::bytecode::{ExtOp, REST_LENGTH_ONLY, REST_MATERIALIZE, decode_a, decode_bx};
use crate::value::Value;

const STEP_TWO: NonZeroI32 = NonZeroI32::new(2).unwrap();

const IN_LOOP: u64 = set_of(&[
    ExtOp::BitNot,
    ExtOp::TypeOf,
    ExtOp::NewClosure,
    ExtOp::CloseUpvals,
    ExtOp::NewRegExp,
    ExtOp::NewArray,
    ExtOp::RestParams,
    ExtOp::TemplateConcat,
    ExtOp::AddJoin,
    ExtOp::ToAddPrim,
    ExtOp::ForInStart,
    ExtOp::ForInNext,
    ExtOp::FindScope,
    ExtOp::CopyDataProps,
]);

const fn set_of(ops: &[ExtOp]) -> u64 {
    let (mut set, mut index) = (0, 0);
    while index < ops.len() {
        set |= 1 << ops[index] as u32;
        index += 1;
    }
    set
}

/// Whether `run` knows this instruction. The loop asks for every one behind `Ext`, and a set
/// takes the same code there however many it has.
#[inline(always)]
pub(super) fn runs_in_loop(op: u8) -> bool {
    (op < 64 && (IN_LOOP >> op) & 1 != 0)
        || op == ExtOp::IterOpen as u8
        || op == ExtOp::IterSkipClose as u8
}

/// Runs an instruction without the way through `exec_ext`, which does more than most of these.
/// Returns `None` when it has to go there, and has changed nothing then.
#[inline(never)]
pub(super) fn run(vm: &mut Vm, word: u32, payload: u32) -> Option<NonZeroI32> {
    let op = decode_a(word);
    let base = vm.top_reg_base();
    if op == ExtOp::NewArray as u8 {
        let (first, count) = (payload as u8, (payload >> 8) as u8);
        let result = iter::array_from_window(vm, base, first, count);
        if let Some(slot) = vm.regs.get_mut(base + usize::from(decode_bx(word) as u8)) {
            *slot = result;
        }
        return Some(STEP_TWO);
    }
    if op == ExtOp::IterOpen as u8 {
        return iter::builtin::open_array_fast(vm, base, word, payload);
    }
    if op == ExtOp::IterSkipClose as u8 {
        return iter::builtin::skip_close_array_fast(vm, base, word, payload);
    }
    if op == ExtOp::ForInStart as u8 {
        let dst = decode_bx(word) as u8;
        return iter::for_in_start_fast(vm, base, dst, payload as u8).then_some(STEP_TWO);
    }
    if op == ExtOp::ForInNext as u8 {
        let arg0 = decode_bx(word);
        let val = arg0 as u8;
        let iter_reg = (arg0 >> 8) as u8;
        return iter::for_in_next_fast(vm, base, val, iter_reg, payload);
    }
    if op == ExtOp::CopyDataProps as u8 {
        return copy_data_props_in_loop(vm, base, word, payload).then_some(STEP_TWO);
    }
    if op == ExtOp::NewClosure as u8 || op == ExtOp::CloseUpvals as u8 {
        return upvalue::run_in_loop(vm, word, payload).then_some(STEP_TWO);
    }
    if op == ExtOp::NewRegExp as u8 {
        return new_regexp_in_loop(vm, base, word, payload).then_some(STEP_TWO);
    }
    if op == ExtOp::RestParams as u8 {
        return rest_in_loop(vm, word, payload).then_some(STEP_TWO);
    }
    if op == ExtOp::BitNot as u8 {
        let value = vm
            .regs
            .get(base + usize::from(payload as u8))
            .copied()
            .unwrap_or(Value::UNDEFINED);
        let int = if value.is_i32() {
            value.as_i32_unchecked()
        } else if value.is_f64() {
            crate::builtins::number_ops::to_int32(value.as_f64_unchecked())
        } else {
            return None;
        };
        if let Some(slot) = vm.regs.get_mut(base + usize::from(decode_bx(word) as u8)) {
            *slot = Value::from_i32(!int);
        }
        return Some(STEP_TWO);
    }
    if op == ExtOp::FindScope as u8 {
        return super::cold_ops::skip_empty_scope_step(vm, base, word, payload);
    }
    if op == ExtOp::ToAddPrim as u8 {
        let val = vm
            .regs
            .get(base + usize::from(payload as u8))
            .copied()
            .unwrap_or(Value::UNDEFINED);
        if !val.is_object() && !val.is_symbol() {
            return Some(STEP_TWO);
        }
        return None;
    }
    let (first, count) = (payload as u8, (payload >> 8) as u8);
    let result = if op == ExtOp::TemplateConcat as u8 {
        iter::short_template(vm, base, first, count)?
    } else if op == ExtOp::AddJoin as u8 {
        iter::short_add_join(vm, base, first, count)?
    } else {
        let source = vm.regs.get(base + usize::from(first)).copied();
        ops::typeof_value(vm, source.unwrap_or(Value::UNDEFINED))
    };
    if let Some(slot) = vm.regs.get_mut(base + usize::from(decode_bx(word) as u8)) {
        *slot = result;
    }
    Some(STEP_TWO)
}

fn copy_data_props_in_loop(vm: &mut Vm, base: usize, word: u32, payload: u32) -> bool {
    if (payload >> 8) as u8 != 0 {
        return false;
    }
    let dest = vm
        .regs
        .get(base + usize::from(decode_bx(word) as u8))
        .copied()
        .unwrap_or(Value::UNDEFINED);
    let source = vm
        .regs
        .get(base + usize::from(payload as u8))
        .copied()
        .unwrap_or(Value::UNDEFINED);
    let Some(dest_id) = dest.as_object() else {
        return false;
    };
    if source.is_nullish() {
        return true;
    }
    let Some(src_id) = source.as_object() else {
        return !source.is_string();
    };
    super::property::spread::copy_plain(vm, dest_id, src_id)
}

fn new_regexp_in_loop(vm: &mut Vm, base: usize, word: u32, payload: u32) -> bool {
    let Some(chunk) = vm.frames.last().map(|frame| frame.chunk) else {
        return false;
    };
    let Some(body) = vm.chunks.get(chunk).and_then(|entry| entry.as_resident()) else {
        return false;
    };
    let Some(source) = body
        .consts
        .get((payload & 0xFFFF) as usize)
        .and_then(|value| value.as_string())
    else {
        return false;
    };
    let Some(flag_id) = body
        .consts
        .get((payload >> 16) as usize)
        .and_then(|value| value.as_string())
    else {
        return false;
    };
    let Ok(bits) = crate::builtins::regexp_cache::parse_regexp_flags_from_heap(&vm.heap, flag_id)
    else {
        return false;
    };
    let data = crate::heap::RegExpData::new(source, flag_id, bits.0);
    let proto = vm.intrinsics.regexp_proto;
    let id = crate::builtins::regexp_cache::alloc_regexp(vm, data, proto);
    if let Some(slot) = vm.regs.get_mut(base + usize::from(decode_bx(word) as u8)) {
        *slot = Value::from_object(id);
    }
    true
}

fn rest_in_loop(vm: &mut Vm, word: u32, payload: u32) -> bool {
    let bx = decode_bx(word);
    let mode = (bx >> 8) as u8;
    if mode == 0 {
        return false;
    }
    let Some(frame) = vm.frames.last().copied() else {
        return false;
    };
    let slot = frame.reg_base as usize + usize::from(bx as u8);
    if mode == REST_LENGTH_ONLY {
        let len = frame.argc.saturating_sub(payload as u16) as i32;
        if let Some(reg) = vm.regs.get_mut(slot) {
            *reg = Value::from_i32(len);
        }
        return true;
    }
    if mode == REST_MATERIALIZE {
        return vm.regs.get(slot).is_some_and(|v| !v.is_undefined());
    }
    if frame.argc <= u16::from(mode) {
        if let Some(reg) = vm.regs.get_mut(slot) {
            *reg = Value::UNDEFINED;
        }
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    #[test]
    fn bit_not_fast_and_fallback_values() {
        let source = r#"
            function bnot(v) { return ~v; }
            var vals = [
                0, -1, 42, -2147483648, -0, 1.5, -1.9, NaN, Infinity, -Infinity,
                2147483648, 4294967296, "42", "", "abc", true, false, null, undefined,
                { valueOf() { return 7; } }
            ];
            var r1 = vals.map(bnot).join(",");
            var r2 = [
                ~0n, ~1n, ~(-1n), ~123456789012345678901234567890n,
                bnot({ valueOf() { return 5n; } })
            ].map(String).join(",");
            var symErr = "";
            try { bnot(Symbol("s")); } catch (e) { symErr = e.name; }
            var throwErr = "";
            try { bnot({ valueOf() { throw new RangeError("boom"); } }); }
            catch (e) { throwErr = e.name + ":" + e.message; }
            [r1, r2, symErr, throwErr].join("|")
        "#;
        assert_eq!(
            crate::eval_fresh(source).expect("bit_not"),
            "-1,0,-43,2147483647,-1,-2,0,-1,-1,-1,2147483647,-1,-43,-1,-1,-2,-1,-1,-1,-8\
             |-1,-2,0,-123456789012345678901234567891,-6|TypeError|RangeError:boom"
        );
    }

    #[test]
    fn new_regexp_in_loop_and_non_global_last_index() {
        let source = r#"(() => {
            let prev = null;
            const seen = [];
            for (let i = 0; i < 3; i++) {
                const r = /a/g;
                seen.push(r.lastIndex);
                r.lastIndex = i + 5;
                if (i > 0) seen.push(r === prev);
                prev = r;
            }
            const flags = [/a/, /a/d, /a/g, /a/i, /a/m, /a/s, /a/u, /a/v, /a/y, /a/dgimsuy]
                .map((r) => r.flags)
                .join(",");
            let badFlag = "";
            try { new RegExp("a", "x"); } catch (e) { badFlag = e.name; }
            const emptyFlags = new RegExp("a", "").flags;
            const ng = /^[a-z]+\d$/;
            const liOut = [];
            for (const v of [NaN, Infinity, -5, 1e30, 0]) {
                ng.lastIndex = v;
                liOut.push(ng.test("hello5") + ":" + Object.is(ng.lastIndex, v));
            }
            return [seen.join(","), flags, badFlag, emptyFlags, liOut.join(",")].join(" | ");
        })()"#;
        assert_eq!(
            crate::eval_fresh(source).expect("new_regexp_in_loop"),
            "0,0,false,0,false | ,d,g,i,m,s,u,v,y,dgimsuy | SyntaxError |  | \
             true:true,true:true,true:true,true:true,true:true"
        );
    }
}
