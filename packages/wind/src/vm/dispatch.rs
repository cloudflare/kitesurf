// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Slim 40-arm `u32` register bytecode interpreter.

use crate::compiler::bytecode::{
    BINARY_CONST_LEFT, BinaryConstOp, BinaryConstOperands, CallOperands, CompareTest,
    ConstructOperands, ExtOp, JUMP_WHEN_TRUE, NO_RECEIVER, Opcode, PrimKind, RETURN_UNDEFINED,
    Reg1Bx, Reg1BxReg, Reg1Sbx, Reg2, Reg2Ic, Reg2Imm8, Reg2ImmU8, Reg3, ReturnOperands,
    TYPEOF_SWITCH_TABLE, decode_a, decode_b, decode_bx, decode_imm8, decode_op, decode_sbx,
    decode_sjx, number,
};
use crate::compiler::case_table::case_hash;
use crate::heap::ObjectKind;
use crate::host::HostHooks;
use crate::value::Value;
use super::dispatch_cold::{
    BackEdges, BackwardOutcome, CompareVerdict, Pin, Resume, backward_slow, compare_fast, fast_add,
    fast_add_imm, fast_binary_const, fast_bit_imm, fast_bit_op, fast_div, ext_ordered_opcode,
    ext_strict_not_eq, fast_get_elem, fast_mod_value, fast_mul, fast_mul_imm, fast_read_upval,
    fast_set_elem, fast_sub, fast_write_upval, strict_eq_fast,
};
pub(super) use super::dispatch_cold::bool_value;
use super::call::{
    FastCall, FastReturn, ProtoMethodCall, call_known_hint, call_leaf_hint, call_map_hint,
    fast_return, pack_call_one,
};
use super::frame::METHOD_GET_DST;
use super::compare_jumps::{
    PureEq, compare_slow, compare_values, equals_constant, find_clause, follow_get_prop, is_prim,
    load_prims, raise_fuel_error, second_word, strict_eq_slow, word_after,
};
use super::fast_ops::loose_eq_fast;
use super::ic::{MethodHit, fast_get_other, fast_method_get, fast_set_prop, is_own, view_own};
use super::indexed_ops::{
    Ran, add_wrap_rest, fast_add_wrap, fast_get_at, fast_set_at, get_at_rest, set_at_rest,
};
use super::packed::{self, Packed};
use super::{ReturnOutcome, RunStep, Vm};
/// Ends the loop. If something was thrown, the VM holds it, and otherwise the code is damaged.
const ENDED: Option<RunStep> = Some(RunStep::Return(Value::UNDEFINED));

#[inline(always)]
fn leaf_direct(vm: &mut Vm, pin: &Pin, a: u8, argc: u8, shortcut: u32) -> Option<Value> {
    if shortcut & super::call::SHORTCUT_DIRECT == 0 {
        return None;
    }
    let window =
        ((pin.regs as usize).wrapping_sub(vm.regs.as_ptr() as usize) >> 3) as u32 + u32::from(a);
    let packed = u32::from(argc) | (shortcut << 8);
    let value = if shortcut & super::call::SHORTCUT_MAP == 0 {
        call_leaf_hint(vm, window, packed)
    } else {
        call_map_hint(vm, window, packed)
    };
    (!value.is_empty()).then_some(value)
}

struct MethodPush {
    callee: Value,
    call_argc: u8,
    saved_this: Value,
    inline_fn_call: bool,
}

enum MethodOutcome {
    Push(MethodPush),
    Direct(Value, u32),
    Miss,
}

enum MethodPushOutcome {
    Pushed(Resume),
    Returned(Value),
    Fallback(Value, u32),
}

#[inline(always)]
fn try_push_fn_call(vm: &mut Vm, pin: &Pin, a: u8, argc: u8, next: u32) -> Option<Resume> {
    let caller_base = ((pin.regs as usize).wrapping_sub(vm.regs.as_ptr() as usize) >> 3) as u32;
    let site = u64::from(a) | (u64::from(argc) << 8) | (u64::from(next) << 32);
    super::call::push_fn_call_fast(vm, caller_base, site).into_option()
}

/// Guards `push_fn_call_fast` on `Opcode::Call` so built-in targets skip closure entry
/// and go straight to `call_known_slot`, matching `CallMethodIc`.
#[inline(always)]
fn target_is_closure(vm: &Vm, pin: &Pin, a: u8) -> bool {
    let Some(id) = pin.reg(usize::from(a) + 1).as_object() else {
        return false;
    };
    let Some(&[_, word]) = vm.heap.cells.get(id.raw() as usize + 1) else {
        return false;
    };
    (word >> 16) & 0xFF == ObjectKind::Closure as u64
}

#[inline(always)]
fn shift_fn_call_inline(pin: &mut Pin, idx: usize, argc: u8) -> Value {
    if argc == 0 {
        pin.set_reg(idx + 1, Value::UNDEFINED);
        return Value::UNDEFINED;
    }
    let this_arg = pin.reg(idx + 2);
    pin.set_reg(idx + 1, this_arg);
    if argc == 2 {
        pin.set_reg(idx + 2, pin.reg(idx + 3));
    }
    this_arg
}

#[inline(always)]
fn restore_fn_call_inline(pin: &mut Pin, idx: usize, argc: u8, recv: Value, saved_this: Value) {
    pin.set_reg(idx + 1, recv);
    if argc == 2 {
        pin.set_reg(idx + 2, saved_this);
    }
}

#[inline(always)]
fn push_method_or_fn_call(
    vm: &mut Vm,
    pin: &mut Pin,
    a: u8,
    argc: u8,
    next: u32,
    call: MethodPush,
) -> MethodPushOutcome {
    match super::call::push_closure_fast::<true>(
        vm,
        call.callee,
        pin.reg(usize::from(a) + 1),
        a,
        call.call_argc,
        next,
    ) {
        FastCall::Pushed(resume) => MethodPushOutcome::Pushed(resume),
        FastCall::Returned(value) => MethodPushOutcome::Returned(value),
        FastCall::Other(_) if call.inline_fn_call => {
            restore_fn_call_inline(pin, usize::from(a), argc, call.callee, call.saved_this);
            MethodPushOutcome::Fallback(Value::EMPTY, super::call::SHORTCUT_FN_CALL)
        }
        FastCall::Other(other_sc) => {
            if other_sc == super::call::SHORTCUT_FN_CALL
                && let Some(resume) = try_push_fn_call(vm, pin, a, argc, next)
            {
                return MethodPushOutcome::Pushed(resume);
            }
            MethodPushOutcome::Fallback(call.callee, other_sc)
        }
    }
}

#[macro_use]
mod macros;
#[macro_use]
mod ext;

impl Vm {
    /// Runs bytecode from the top frame until return, exception, or tier-up.
    #[inline(always)]
    fn run_u32_body(&mut self, host: &mut dyn HostHooks<Vm>) -> RunStep {
        let mut back_edges = BackEdges::new(self.tier_up.threshold);
        let mut rounds = back_edges.left;
        loop {
            if let Some(step) = self.run_frames(host, &mut rounds, &mut back_edges) {
                return step;
            }
            if let Some(promise) = self.pending_rejection.take() {
                crate::builtins::promise::report_deferred_rejection(self, host, promise);
            }
        }
    }

    /// Constant-address loop instance; only `slot::run_bytecode` and `slot::run_outer` call it.
    /// Keeping every caller on `SLOT` lets LLVM fold `self` to `i32.const` and drop checks.
    #[inline(never)]
    pub(super) fn run_u32(&mut self, host: &mut dyn HostHooks<Vm>) -> RunStep {
        self.run_u32_body(host)
    }

    /// Fallback loop used only when another realm holds the static slot during a host hook.
    /// Marked cold and size-optimized so single-realm pages never compile it in V8.
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(super) fn run_u32_slow(&mut self, host: &mut dyn HostHooks<Vm>) -> RunStep {
        self.run_u32_body(host)
    }

    /// Runs the loop, following plain calls and returns. `None` means restart in the top frame.
    #[inline(always)]
    #[allow(
        unsafe_code,
        reason = "fetches verified bytecode words through raw pc/ipc pointers"
    )]
    fn run_frames(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
        rounds: &mut u32,
        back_edges: &mut BackEdges,
    ) -> Option<RunStep> {
        // These are all that the loop keeps from one instruction to the next. They have to stay in
        // Wasm locals, so nothing that is not certainly inlined may get the address of one.
        let Some(Resume { mut pin, mut pc }) = Resume::top(self) else {
            return ENDED;
        };

        loop {
            let ipc = pc;
            #[cfg(any(test, debug_assertions))]
            super::raw_check::check_code_ptr(self, ipc);
            // SAFETY: live frames pin `code` against eviction and sweep, `verify_chunk` bounds jumps
            // and requires terminal `Return`/`Ext(Throw)`, and code writes re-enter via `Resume::top`.
            let word = unsafe { *ipc };
            pc = ipc.wrapping_add(1);
            match word as u8 {
                number::Mov => {
                    // Moves often come in rows, so the next one runs without a new dispatch.
                    let mut word = word;
                    loop {
                        let op = Reg1BxReg::decode(word);
                        let value = pin.reg(usize::from(op.src()));
                        pin.set_reg(usize::from(op.a()), value);
                        #[cfg(any(test, debug_assertions))]
                        super::raw_check::check_code_ptr(self, pc);
                        // SAFETY: live frames pin `code` against eviction and sweep, `Entry::of` requires a
                        // terminal `Return`/`Ext(Throw)` after `Mov`, and code writes re-enter via `Resume::top`.
                        word = unsafe { *pc };
                        if word as u8 != number::Mov {
                            break;
                        }
                        pc = pc.wrapping_add(1);
                    }
                }
                number::LoadConst => {
                    let op = Reg1Bx::decode(word);
                    let a = op.a();
                    let value = pin.const_at(self, usize::from(op.bx()));
                    pin.set_reg(usize::from(a), value);
                }
                number::LoadSmi => {
                    let op = Reg1Sbx::decode(word);
                    let a = op.a();
                    let value = Value::from_i32(i32::from(op.sbx()));
                    pin.set_reg(usize::from(a), value);
                }
                number::LoadPrim => {
                    let op = Reg1Bx::decode(word);
                    let a = op.a();
                    let value = match op.bx() {
                        1 => Value::NULL,
                        5 => pin.reg(0),
                        2 => Value::FALSE,
                        3 => Value::TRUE,
                        4 => Value::EMPTY,
                        _ => Value::UNDEFINED,
                    };
                    pin.set_reg(usize::from(a), value);
                }
                number::BitAnd => bit_arm!(BitAnd, self, host, pin, word, ipc, pc),
                number::BitOr => bit_arm!(BitOr, self, host, pin, word, ipc, pc),
                number::BitXor => bit_arm!(BitXor, self, host, pin, word, ipc, pc),
                number::Shl => bit_arm!(Shl, self, host, pin, word, ipc, pc),
                number::Shr => bit_arm!(Shr, self, host, pin, word, ipc, pc),
                number::Ushr => bit_arm!(Ushr, self, host, pin, word, ipc, pc),
                number::Add => {
                    let op = Reg3::decode(word);
                    let a = op.a();
                    let left = pin.reg(usize::from(op.b()));
                    let right = pin.reg(usize::from(op.c()));
                    if let Some(value) = fast_add(left, right) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::add_slow(self, host, left, right, pin.index(ipc)),
                            a
                        );
                    }
                }
                number::Sub => {
                    let op = Reg3::decode(word);
                    let a = op.a();
                    let left = pin.reg(usize::from(op.b()));
                    let right = pin.reg(usize::from(op.c()));
                    if let Some(value) = fast_sub(left, right) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::sub_slow(self, host, left, right, pin.index(ipc)),
                            a
                        );
                    }
                }
                number::Mul => {
                    let op = Reg3::decode(word);
                    let a = op.a();
                    let left = pin.reg(usize::from(op.b()));
                    let right = pin.reg(usize::from(op.c()));
                    if let Some(value) = fast_mul(left, right) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::mul_slow(self, host, left, right, pin.index(ipc)),
                            a
                        );
                    }
                }
                number::Div => {
                    let op = Reg3::decode(word);
                    let a = op.a();
                    let left = pin.reg(usize::from(op.b()));
                    let right = pin.reg(usize::from(op.c()));
                    if let Some(value) = fast_div(left, right) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::div_slow(self, host, left, right, pin.index(ipc)),
                            a
                        );
                    }
                }
                number::Mod => {
                    let op = Reg3::decode(word);
                    let a = op.a();
                    let left = pin.reg(usize::from(op.b()));
                    let right = pin.reg(usize::from(op.c()));
                    if let Some(value) = fast_mod_value(left, right) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::mod_slow(self, host, left, right, pin.index(ipc)),
                            a
                        );
                    }
                }
                number::AddIntImm | number::UpdateNumeric => {
                    let op = Reg2Imm8::decode(word);
                    let a = op.a();
                    let source = pin.reg(usize::from(op.b()));
                    let imm = i32::from(op.imm());
                    let keep_neg_zero = word as u8 == number::UpdateNumeric;
                    if let Some(value) = fast_add_imm(source, imm, keep_neg_zero) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::add_imm_slow(
                                self,
                                host,
                                decode_op(word),
                                source,
                                imm,
                                pin.index(ipc)
                            ),
                            a
                        );
                    }
                }

                number::Neg => {
                    let op = Reg1BxReg::decode(word);
                    let a = op.a();
                    let source = pin.reg(usize::from(op.src()));
                    if source.is_i32() {
                        let value = source.as_i32_unchecked();
                        let result = if value == i32::MIN {
                            Value::from_f64(2_147_483_648.0)
                        } else if value == 0 {
                            Value::from_f64(-0.0)
                        } else {
                            Value::from_i32(-value)
                        };
                        pin.set_reg(usize::from(a), result);
                    } else if source.is_f64() {
                        let result = Value::from_f64(-source.as_f64_unchecked());
                        pin.set_reg(usize::from(a), result);
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::neg_slow(self, host, source, pin.index(ipc)),
                            a
                        );
                    }
                }
                number::Not => {
                    let op = Reg1BxReg::decode(word);
                    let a = op.a();
                    let source = pin.reg(usize::from(op.src()));
                    let value = bool_value(!super::ops::to_boolean(self, source));
                    pin.set_reg(usize::from(a), value);
                }
                number::StrictEq => {
                    let op = Reg3::decode(word);
                    let a = op.a();
                    let left = pin.reg(usize::from(op.b()));
                    let right = pin.reg(usize::from(op.c()));
                    let equal = strict_eq_or_bail!(self, pin, ipc, left, right);
                    pin.set_reg(usize::from(a), bool_value(equal));
                }
                number::Lt => ordered_arm!(Lt, self, host, pin, word, ipc, pc),
                number::Le => ordered_arm!(Le, self, host, pin, word, ipc, pc),
                number::Jmp => {
                    let delta = decode_sjx(word);
                    jump_delta!(self, host, pin, ipc, delta, pc, rounds, back_edges);
                }
                number::JmpIfFalse => {
                    let value = pin.reg(usize::from(decode_a(word)));
                    if !super::ops::to_boolean(self, value) {
                        let delta = i32::from(decode_sbx(word));
                        jump_delta!(self, host, pin, ipc, delta, pc, rounds, back_edges);
                    }
                }
                number::JmpIfTrue => {
                    let value = pin.reg(usize::from(decode_a(word)));
                    if super::ops::to_boolean(self, value) {
                        let delta = i32::from(decode_sbx(word));
                        jump_delta!(self, host, pin, ipc, delta, pc, rounds, back_edges);
                    }
                }
                number::LtJmpFalse => {
                    let test = CompareTest::Lt;
                    fused_cmp_arm!(self, host, pin, test, word, ipc, pc, rounds, back_edges);
                }
                number::LeJmpFalse => {
                    let test = CompareTest::Le;
                    fused_cmp_arm!(self, host, pin, test, word, ipc, pc, rounds, back_edges);
                }
                number::EqJmpFalse => {
                    let a = decode_a(word);
                    let left = pin.reg(usize::from(a));
                    let right = pin.reg(usize::from(decode_b(word)));
                    let equal = strict_eq_or_bail!(self, pin, ipc, left, right);
                    if !equal {
                        let delta = i32::from(decode_imm8(word));
                        jump_delta!(self, host, pin, ipc, delta, pc, rounds, back_edges);
                    }
                }
                number::GetPropIc => {
                    let op = Reg2Ic::decode(word);
                    let a = op.a();
                    let c = op.ic();
                    let obj = pin.reg(usize::from(op.b()));
                    let slot_aux = pin.ic_at(self, c).slot_aux;
                    if is_own(slot_aux as u32) {
                        let shape = pin.ic_at(self, c).shape;
                        let view = pin.raw(self);
                        let value = view_own(self, view.cells, shape, slot_aux, obj);
                        if !value.is_empty() {
                            pin.set_reg(usize::from(a), value);
                            pc = follow_get_prop(self, pin, view, pc);
                            continue;
                        }
                    } else {
                        let view = pin.raw(self);
                        let value = fast_get_other(self, view, c, slot_aux, obj);
                        if !value.is_empty() {
                            pin.set_reg(usize::from(a), value);
                            continue;
                        }
                    }
                    if let Some(callee) = super::call::enter_prop_get_fast(
                        self,
                        c,
                        slot_aux,
                        obj,
                        u16::from(a),
                        pin.index(pc),
                    )
                    .into_option()
                    {
                        pin = callee.pin;
                        pc = callee.pc;
                        continue;
                    }
                    apply_op_result!(
                        self,
                        pin,
                        packed::read_prop_ic(self, host, word, obj, pin.index(ipc)),
                        a
                    );
                }
                number::SetPropIc | number::DefinePropIc => {
                    let op = Reg2Ic::decode(word);
                    let a = op.a();
                    let c = op.ic();
                    let target = pin.reg(usize::from(a));
                    let value = pin.reg(usize::from(op.b()));
                    let slot_aux = pin.ic_at(self, c).slot_aux;
                    let view = pin.raw(self);
                    let defines = word as u8 == number::DefinePropIc;
                    if fast_set_prop(self, view, c, slot_aux, target, value, defines) {
                        continue;
                    }
                    if !defines
                        && let Some(callee) = super::call::enter_prop_set_fast(
                            self,
                            c,
                            slot_aux,
                            target,
                            value,
                            pin.index(pc),
                        )
                        .into_option()
                    {
                        pin = callee.pin;
                        pc = callee.pc;
                        continue;
                    }
                    apply_void_result!(
                        self,
                        pin,
                        packed::set_prop_ic(self, host, word, target, value, pin.index(ipc))
                    );
                }
                number::GetElem | number::GetElemRef => {
                    let op = Reg3::decode(word);
                    let a = op.a();
                    let obj = pin.reg(usize::from(op.b()));
                    let c = usize::from(op.c());
                    let key = pin.reg(c);
                    if let Some(value) = fast_get_elem(self, obj, key) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        let value = super::ic::view_for_in_hint(self, obj, key);
                        if !value.is_empty() {
                            pin.set_reg(usize::from(a), value);
                            continue;
                        }
                        // Most other keys are the names of plain properties. Those reads need
                        // nothing from memory but the property, and cannot move the registers.
                        let value = super::ic::get_elem_by_name(self, obj, key);
                        if !value.is_empty() {
                            pin.set_reg(usize::from(a), value);
                            continue;
                        }
                        let slot = self.top_reg_base() + c;
                        let dest = (word as u8 == number::GetElemRef).then_some(slot);
                        apply_op_result!(
                            self,
                            pin,
                            packed::get_elem_slow(self, host, obj, key, dest, pin.index(ipc)),
                            a
                        );
                    }
                }
                number::SetElem => {
                    let op = Reg3::decode(word);
                    let a = op.a();
                    let target = pin.reg(usize::from(a));
                    let key = pin.reg(usize::from(op.b()));
                    let value = pin.reg(usize::from(op.c()));
                    let stored = fast_set_elem(self, target, key, value)
                        || super::ic::set_elem_by_name(self, target, key, value);
                    if !stored {
                        apply_void_result!(
                            self,
                            pin,
                            packed::set_elem_slow(self, host, target, key, value, pin.index(ipc))
                        );
                    }
                }
                number::GetGlobalSlot | number::GetElemAt => {
                    // Global array reads dominate asm.js code; sharing this arm lets
                    // GetGlobalSlot continue into GetElemAt without duplicating fast_get_at.
                    let (mut ipc, mut word) = (ipc, word);
                    if word as u8 == number::GetGlobalSlot {
                        let a = decode_a(word);
                        let value = self.global_at(decode_bx(word));
                        if value.is_empty() {
                            apply_op_result!(
                                self,
                                pin,
                                packed::read_global(self, host, word, pin.index(ipc)),
                                a
                            );
                            continue;
                        }
                        pin.set_reg(usize::from(a), value);
                        let next = word_after(pc, 0);
                        if next as u8 != number::GetElemAt {
                            continue;
                        }
                        ipc = pc;
                        word = next;
                    }
                    let index = second_word(ipc);
                    pc = ipc.wrapping_add(2);
                    if !fast_get_at(self, pin, word, index) {
                        apply_ran!(
                            self,
                            pin,
                            get_at_rest(self, word, index, pin.index(ipc), host)
                        );
                    }
                }
                number::SetElemAt => {
                    let index = second_word(ipc);
                    pc = ipc.wrapping_add(2);
                    if !fast_set_at(self, pin, word, index) {
                        apply_ran!(
                            self,
                            pin,
                            set_at_rest(self, word, index, pin.index(ipc), host)
                        );
                    }
                }
                number::AddWrap => {
                    let operand = second_word(ipc);
                    pc = ipc.wrapping_add(2);
                    if !fast_add_wrap(pin, word, operand) {
                        apply_ran!(
                            self,
                            pin,
                            add_wrap_rest(self, word, operand, pin.index(ipc), host)
                        );
                    }
                }
                number::GetGlobalIc => {
                    let a = decode_a(word);
                    apply_op_result!(
                        self,
                        pin,
                        packed::read_global(self, host, word, pin.index(ipc)),
                        a
                    );
                }
                number::SetGlobalSlot => {
                    let a = decode_a(word);
                    let value = pin.reg(usize::from(a));
                    pc = ipc.wrapping_add(2);
                    if !self.set_global_at(decode_bx(word), value) {
                        let name = second_word(ipc) as u16;
                        apply_void_result!(
                            self,
                            pin,
                            packed::write_global(self, host, a, name, pin.index(ipc))
                        );
                    }
                }
                number::GetUpval => {
                    let op = Reg1Bx::decode(word);
                    let a = op.a();
                    let index = usize::from(op.bx());
                    if let Some(value) = fast_read_upval(pin, self, index) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::read_upval_slow(self, index, pin.index(ipc)),
                            a
                        );
                    }
                }
                number::SetUpval => {
                    let op = Reg1Bx::decode(word);
                    let index = usize::from(op.bx());
                    let value = pin.reg(usize::from(op.a()));
                    if !fast_write_upval(pin, self, index, value) {
                        apply_void_result!(
                            self,
                            pin,
                            packed::write_upval_slow(self, index, value, pin.index(ipc))
                        );
                    }
                }
                number::Call => {
                    let op = CallOperands::decode(word);
                    let a = op.a();
                    let argc = op.argc();
                    if op.c() == NO_RECEIVER {
                        pin.set_reg(usize::from(a) + 1, Value::UNDEFINED);
                    }
                    let callee = pin.reg(usize::from(a));
                    let next = pin.index(pc);
                    let shortcut = match super::call::push_closure_fast::<false>(
                        self,
                        callee,
                        Value::UNDEFINED,
                        a,
                        argc,
                        next,
                    ) {
                        FastCall::Pushed(resume) => {
                            pin = resume.pin;
                            pc = resume.pc;
                            continue;
                        }
                        FastCall::Returned(value) => {
                            pin.set_reg(usize::from(a), value);
                            continue;
                        }
                        FastCall::Other(shortcut) => shortcut,
                    };
                    if shortcut == super::call::SHORTCUT_FN_CALL
                        && target_is_closure(self, &pin, a)
                        && let Some(resume) = try_push_fn_call(self, &pin, a, argc, next)
                    {
                        pin = resume.pin;
                        pc = resume.pc;
                        continue;
                    }
                    finish_call_hint!(self, host, pin, callee, a, argc, next, shortcut);
                }
                number::CallMethodIc => {
                    let op = CallOperands::decode(word);
                    let a = op.a();
                    let argc = op.argc();
                    let c = op.c();
                    let receiver = pin.reg(usize::from(a) + 1);
                    let slot_aux = pin.ic_at(self, c).slot_aux;
                    let next = pin.index(pc);
                    let outcome = match fast_method_get(self, c, slot_aux, receiver) {
                        MethodHit::Direct(direct_callee, direct_sc) => {
                            if let Some(value) = leaf_direct(self, &pin, a, argc, direct_sc) {
                                pin.set_reg(usize::from(a), value);
                                continue;
                            }
                            if direct_sc != super::call::SHORTCUT_FN_CALL {
                                MethodOutcome::Direct(direct_callee, direct_sc)
                            } else if argc <= 2 {
                                let idx = usize::from(a);
                                let saved_this = shift_fn_call_inline(&mut pin, idx, argc);
                                MethodOutcome::Push(MethodPush {
                                    callee: receiver,
                                    call_argc: argc.saturating_sub(1),
                                    saved_this,
                                    inline_fn_call: true,
                                })
                            } else if let Some(resume) = try_push_fn_call(self, &pin, a, argc, next)
                            {
                                pin = resume.pin;
                                pc = resume.pc;
                                continue;
                            } else {
                                MethodOutcome::Direct(direct_callee, direct_sc)
                            }
                        }
                        MethodHit::ProtoMethod(id) => {
                            let site = u64::from(a)
                                | (u64::from(argc) << 8)
                                | (u64::from(c) << 16)
                                | (u64::from(next) << 32);
                            match super::call::push_proto_method_fast(
                                self,
                                id,
                                (slot_aux >> 32) as usize,
                                site,
                            ) {
                                ProtoMethodCall::Pushed(resume) => {
                                    pin = resume.pin;
                                    pc = resume.pc;
                                    continue;
                                }
                                ProtoMethodCall::Returned(value) => {
                                    pin.set_reg(usize::from(a), value);
                                    continue;
                                }
                                ProtoMethodCall::Callee(callee) => {
                                    MethodOutcome::Direct(callee, 0u32)
                                }
                                ProtoMethodCall::Miss => MethodOutcome::Miss,
                            }
                        }
                        MethodHit::Callee(method_callee) => MethodOutcome::Push(MethodPush {
                            callee: method_callee,
                            call_argc: argc,
                            saved_this: Value::UNDEFINED,
                            inline_fn_call: false,
                        }),
                        MethodHit::Miss => MethodOutcome::Miss,
                    };
                    let (callee, shortcut) = match outcome {
                        MethodOutcome::Push(call) => {
                            match push_method_or_fn_call(self, &mut pin, a, argc, next, call) {
                                MethodPushOutcome::Pushed(resume) => {
                                    pin = resume.pin;
                                    pc = resume.pc;
                                    continue;
                                }
                                MethodPushOutcome::Returned(value) => {
                                    pin.set_reg(usize::from(a), value);
                                    continue;
                                }
                                MethodPushOutcome::Fallback(callee, shortcut) => (callee, shortcut),
                            }
                        }
                        MethodOutcome::Direct(callee, sc) => (callee, sc),
                        MethodOutcome::Miss => {
                            if let Some(callee) = super::call::enter_prop_get_fast(
                                self,
                                c,
                                slot_aux,
                                receiver,
                                METHOD_GET_DST | u16::from(a),
                                next,
                            )
                            .into_option()
                            {
                                pin = callee.pin;
                                pc = callee.pc;
                                continue;
                            }
                            apply_ran!(
                                self,
                                pin,
                                super::call::call_method_ic(
                                    self,
                                    host,
                                    a,
                                    argc,
                                    usize::from(c),
                                    pin.index(ipc),
                                    next,
                                )
                            );
                            continue;
                        }
                    };
                    finish_call_hint!(self, host, pin, callee, a, argc, next, shortcut);
                }
                number::KeepArguments => {
                    let op = Reg2::decode(word);
                    let a = op.a();
                    if let Some(frame) = self.frames.last()
                        && frame.argc() <= u16::from(op.b())
                    {
                        pin.set_reg(usize::from(a), Value::UNDEFINED);
                        continue;
                    }
                    apply_op_result!(
                        self,
                        pin,
                        packed::keep(self, host, op.b(), pin.index(ipc)),
                        a
                    );
                }
                number::ApplyArguments => {
                    let op = Reg2::decode(word);
                    let (a, list) = (op.a(), op.b());
                    let next = pin.index(pc);
                    if pin.reg(usize::from(list)).is_undefined()
                        && let Some(callee) =
                            super::call::push_apply_arguments_fast(self, a, next).into_option()
                    {
                        pin = callee.pin;
                        pc = callee.pc;
                        continue;
                    }
                    apply_ran!(
                        self,
                        pin,
                        super::call::apply_arguments(self, host, a, list, pin.index(ipc), next)
                    );
                }
                number::Construct => {
                    let op = ConstructOperands::decode(word);
                    let a = op.a();
                    let argc = op.argc();
                    let callee = pin.reg(usize::from(a));
                    let next = pin.index(pc);
                    if let Some(callee_id) = callee.as_object()
                        && let Some(callee) =
                            super::call::push_construct_fast(self, callee_id, a, argc, next)
                                .into_option()
                    {
                        pin = callee.pin;
                        pc = callee.pc;
                        continue;
                    }
                    apply_ran!(
                        self,
                        pin,
                        super::call::construct_ic(self, host, a, argc, pin.index(ipc), next)
                    );
                }
                number::Return => {
                    let op = ReturnOperands::decode(word);
                    let a = op.a();
                    let bx = op.bx();
                    let value = if bx == 0 {
                        pin.reg(usize::from(a))
                    } else if bx == RETURN_UNDEFINED {
                        Value::UNDEFINED
                    } else {
                        match super::call::return_iter_result(self, a, bx as u8) {
                            super::call::IterReturn::Resumed(caller) => {
                                pin = caller.pin;
                                pc = caller.pc;
                                continue;
                            }
                            super::call::IterReturn::Object(obj) => obj,
                        }
                    };
                    match fast_return(self, value) {
                        FastReturn::Resumed(caller) => {
                            pin = caller.pin;
                            pc = caller.pc;
                            continue;
                        }
                        FastReturn::Rewound => {
                            pc = pin.address(0);
                            continue;
                        }
                        FastReturn::Slow => {}
                    }
                    match super::call::finish_invoked(self, value) {
                        super::call::InvokeReturn::Return => return Some(RunStep::Return(value)),
                        super::call::InvokeReturn::Rewound => {
                            pc = pin.address(0);
                            continue;
                        }
                        super::call::InvokeReturn::Slow => {}
                    }
                    match super::call::return_value(self, host, value) {
                        ReturnOutcome::Finished(value) => return Some(RunStep::Return(value)),
                        ReturnOutcome::Invoked(value) => return Some(RunStep::Return(value)),
                        ReturnOutcome::Rewound => {
                            pc = pin.address(0);
                            continue;
                        }
                        ReturnOutcome::Resumed => return None,
                        ReturnOutcome::Yield => return Some(RunStep::TierUpYield),
                    }
                }
                number::NewObject => {
                    // Both helpers allocate on `vm.heap` and never touch `vm.regs` (no `grow`, no
                    // `drop_unused_registers`), so `pin.regs` stays valid.
                    let op = Reg1Bx::decode(word);
                    let bx = op.bx();
                    let learn = bx & crate::compiler::bytecode::NEW_OBJECT_LEARN != 0
                        && bx & crate::compiler::bytecode::NEW_OBJECT_LOW_MASK == 0;
                    let object = if learn {
                        super::call::instance::new_object_learn(self, bx, ipc.addr())
                    } else {
                        super::new_object(self, bx)
                    };
                    pin.set_reg(usize::from(op.a()), object);
                }
                number::BitAndImm => bit_imm!(BitAnd, self, host, pin, word, ipc, pc),
                number::BitOrImm => bit_imm!(BitOr, self, host, pin, word, ipc, pc),
                number::BitXorImm => bit_imm!(BitXor, self, host, pin, word, ipc, pc),
                number::ShlImm => bit_imm!(Shl, self, host, pin, word, ipc, pc),
                number::ShrImm => bit_imm!(Shr, self, host, pin, word, ipc, pc),
                number::UshrImm => bit_imm!(Ushr, self, host, pin, word, ipc, pc),
                number::MulImm => {
                    let op = Reg2ImmU8::decode(word);
                    let a = op.a();
                    let left = pin.reg(usize::from(op.b()));
                    let imm = i32::from(op.imm());
                    if let Some(value) = fast_mul_imm(left, imm) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::mul_slow(
                                self,
                                host,
                                left,
                                Value::from_i32(imm),
                                pin.index(ipc),
                            ),
                            a
                        );
                    }
                }
                number::BinaryConst => {
                    let op = BinaryConstOperands::decode(word);
                    let a = op.a();
                    let b = op.b();
                    let sub = op.sub();
                    let payload = second_word(ipc);
                    let constant = pin.const_at(self, BinaryConstOperands::const_idx(payload));
                    let operand = pin.reg(usize::from(b));
                    let (left, right) = if sub & BINARY_CONST_LEFT != 0 {
                        (constant, operand)
                    } else {
                        (operand, constant)
                    };
                    let spec = BinaryConstOp::from_u8(sub & !BINARY_CONST_LEFT)
                        .unwrap_or(BinaryConstOp::Add);
                    pc = ipc.wrapping_add(2);
                    if let Some(value) = fast_binary_const(spec, left, right) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::binary_const_slow(
                                self,
                                host,
                                spec,
                                left,
                                right,
                                pin.index(ipc)
                            ),
                            a
                        );
                    }
                }
                number::AddIntImmJmp | number::UpdateNumericJmp => {
                    let a = decode_a(word);
                    let source = pin.reg(usize::from(decode_b(word)));
                    let imm = i32::from(decode_imm8(word));
                    let payload = second_word(ipc);
                    let delta = super::sign_extend_24(payload) as i32;
                    pc = ipc.wrapping_add(2);
                    let keep_neg_zero = word as u8 == number::UpdateNumericJmp;
                    if let Some(value) = fast_add_imm(source, imm, keep_neg_zero) {
                        pin.set_reg(usize::from(a), value);
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::add_imm_slow(
                                self,
                                host,
                                decode_op(word),
                                source,
                                imm,
                                pin.index(ipc)
                            ),
                            a
                        );
                    }
                    jump_delta!(self, host, pin, ipc, delta, pc, rounds, back_edges);
                }
                number::StepLtJmp => {
                    let a = decode_a(word);
                    let source = pin.reg(usize::from(a));
                    let limit = pin.reg(usize::from(decode_b(word)));
                    let delta = i32::from(decode_imm8(word));
                    pc = ipc.wrapping_add(2);
                    let jump = if Value::both_i32(source, limit)
                        && source.as_i32_unchecked() != i32::MAX
                    {
                        let next = source.as_i32_unchecked().wrapping_add(1);
                        pin.set_reg(usize::from(a), Value::from_i32(next));
                        // Still run backward_jump! on exit so short loops keep the same
                        // fuel and GC cadence as UpdateNumericJmp followed by LtJmpFalse.
                        if next >= limit.as_i32_unchecked() {
                            2
                        } else {
                            delta
                        }
                    } else {
                        apply_op_result!(
                            self,
                            pin,
                            packed::add_imm_slow(
                                self,
                                host,
                                Opcode::UpdateNumeric,
                                source,
                                1,
                                pin.index(pc.wrapping_sub(2))
                            ),
                            a
                        );
                        delta - 1
                    };
                    let step_ipc = pc.wrapping_sub(2);
                    let target = step_ipc.wrapping_offset(jump as isize);
                    backward_jump!(self, host, pin, step_ipc, target, pc, rounds, back_edges);
                }
                number::LtJmpFalseImm => {
                    let test = CompareTest::Lt;
                    imm_cmp_arm!(self, host, pin, test, word, ipc, pc, rounds, back_edges);
                }
                number::LeJmpFalseImm => {
                    let test = CompareTest::Le;
                    imm_cmp_arm!(self, host, pin, test, word, ipc, pc, rounds, back_edges);
                }
                number::EqJmpFalseImm => {
                    let left = pin.reg(usize::from(decode_a(word)));
                    let imm = Value::from_i32(i32::from(decode_bx(word)));
                    let payload = second_word(ipc);
                    let delta = super::sign_extend_24(payload) as i32;
                    pc = ipc.wrapping_add(2);
                    let equal = strict_eq_fast(left, imm).unwrap_or(false);
                    if !equal {
                        jump_delta!(self, host, pin, ipc, delta, pc, rounds, back_edges);
                    }
                }
                number::CmpJmp => {
                    let right = pin.reg(usize::from(decode_b(word)));
                    test_jump_arm!(self, host, pin, right, word, ipc, pc, rounds, back_edges);
                }
                number::CmpImmJmp => {
                    let right = Value::from_i32(i32::from(decode_bx(word)));
                    test_jump_arm!(self, host, pin, right, word, ipc, pc, rounds, back_edges);
                }
                number::CmpPrimJmp => {
                    let left = pin.reg(usize::from(decode_a(word)));
                    let payload = second_word(ipc);
                    pc = ipc.wrapping_add(2);
                    if is_prim(self, left, decode_bx(word)) == (payload & JUMP_WHEN_TRUE != 0) {
                        let delta = super::sign_extend_24(payload) as i32;
                        jump_delta!(self, host, pin, ipc, delta, pc, rounds, back_edges);
                    }
                }
                number::CmpConstJmp => {
                    let left = pin.reg(usize::from(decode_a(word)));
                    let right = pin.const_at(self, usize::from(decode_bx(word)));
                    let payload = second_word(ipc);
                    pc = ipc.wrapping_add(2);
                    let equal = left.to_bits() == right.to_bits()
                        || ((left.is_string() || left.is_f64())
                            && match equals_constant(self, left, right) {
                                PureEq::False => false,
                                PureEq::True => true,
                                PureEq::OutOfFuel => bail_fuel!(self, pin, ipc),
                            });
                    if equal == (payload & JUMP_WHEN_TRUE != 0) {
                        pc = pc.wrapping_add((payload & !JUMP_WHEN_TRUE) as usize);
                    }
                }
                // Compiled native-only so Wasm `run_u32` keeps its 72-entry dispatch table
                // and avoids register spills in sibling `CallMethodIc` primitive-method paths.
                #[cfg(not(target_arch = "wasm32"))]
                number::InstanceOfJmp => {
                    let left = pin.reg(usize::from(decode_a(word)));
                    let right = pin.reg(usize::from(decode_b(word)));
                    let payload = second_word(ipc);
                    pc = ipc.wrapping_add(2);
                    let result = match super::instance_of::instance_of_inline(self, left, right) {
                        Some(result) => result,
                        None => {
                            let ipc_idx = pin.index(ipc);
                            match with_registers!(
                                self,
                                pin,
                                super::instance_of::instance_of_slow(
                                    self, host, left, right, ipc_idx
                                )
                            ) {
                                CompareVerdict::Bool(result) => result,
                                CompareVerdict::Caught => return None,
                                CompareVerdict::Unhandled => return ENDED,
                            }
                        }
                    };
                    if result == (payload & JUMP_WHEN_TRUE != 0) {
                        let delta = super::sign_extend_24(payload) as i32;
                        jump_delta!(self, host, pin, ipc, delta, pc, rounds, back_edges);
                    }
                }
                number::Switch => {
                    let value = pin.reg(usize::from(decode_a(word)));
                    let mask = u32::from(decode_bx(word));
                    let first = second_word(ipc);
                    let mut slot = if first == TYPEOF_SWITCH_TABLE {
                        super::ops::type_of_value(self, value) as u32
                    } else {
                        case_hash(&self.heap.strings, value) & mask
                    };
                    if first != TYPEOF_SWITCH_TABLE
                        && pin.const_at(self, (first + slot) as usize).to_bits() != value.to_bits()
                    {
                        slot = find_clause(self, first, mask, value);
                        if slot == u32::MAX {
                            bail_fuel!(self, pin, ipc);
                        }
                    }
                    let distance = decode_sjx(word_after(ipc, 2 + slot));
                    pc = ipc.wrapping_add(3 + slot as usize);
                    pc = pc.wrapping_offset(distance as isize);
                }
                number::LoadPrims => load_prims(self, word),
                number::CompileLazy => {
                    let started = super::lazy::lazy_op(self, second_word(ipc), pin.index(ipc));
                    return if started { None } else { ENDED };
                }
                number::Ext => ext_arm!(self, host, pin, word, ipc, pc),
                // This is the default of the jump table, which also covers all higher numbers.
                // `verify_chunk` lets none of them through.
                #[cfg(target_arch = "wasm32")]
                _ => return ENDED,
                #[cfg(not(target_arch = "wasm32"))]
                _ => {
                    // SAFETY: `VerifiedChunkBody` rejects bytes 56 and 72+; jumps land on
                    // starts; `rewrite_global_word` keeps words valid (Kani: verify_dispatch).
                    unsafe { core::hint::unreachable_unchecked() }
                }
            }
        }
    }
}

const _: () = assert!(PrimKind::This as u16 == 5);
