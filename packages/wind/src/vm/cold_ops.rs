// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cold extended opcodes executed behind `Opcode::Ext` (two-word encoding).

use crate::atom::Atom;
use crate::builtins::bigint_ops;
use crate::builtins::describe::value_text;
use crate::compiler::bytecode::{DEFINE_FUNCTION_NAME, ExtOp, KnownError};
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_IS_PROTO, ObjectKind, PromiseState};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, Value};

use super::{
    decode_extop, exception, iter, known_error, ops, property, property_cold, sign_extend_24,
    upvalue, ExtOutcome, OpResult, Vm,
};

mod call_spread;
mod define;
mod globals;
mod iteration;
pub(super) use globals::{read_global, write_global};
use iteration::{iterator_op, yield_op};

#[path = "direct_eval.rs"]
mod direct_eval;

#[path = "global_declarations.rs"]
mod global_declarations;

#[path = "with_env.rs"]
mod with_env;

use define::{define_accessor_prop, define_computed_prop, define_data_prop};

pub(super) use direct_eval::{
    GlobalLookup, clear_global_identifier, is_global_object, sync_global_write,
};
pub(crate) use direct_eval::{indirect_eval, sync_global_definition};
pub(crate) use global_declarations::define_on_window;

#[derive(Clone, Copy)]
struct ExtArgs {
    arg0: u16,
    payload: u32,
}

impl ExtArgs {
    fn reg0(self) -> u8 {
        self.arg0 as u8
    }
    fn b0(self) -> u8 {
        self.payload as u8
    }
    fn b1(self) -> u8 {
        (self.payload >> 8) as u8
    }
    fn b2(self) -> u8 {
        (self.payload >> 16) as u8
    }
    fn b3(self) -> u8 {
        (self.payload >> 24) as u8
    }
    fn atom16(self) -> u16 {
        (self.payload & 0xFFFF) as u16
    }
    fn atom_hi16(self) -> u16 {
        (self.payload >> 16) as u16
    }
}
fn bool_value(value: bool) -> Value {
    if value { Value::TRUE } else { Value::FALSE }
}
pub(super) fn error_outcome(vm: &mut Vm, instr_pc: u32, error: JsError) -> ExtOutcome {
    match exception::raise_error(vm, instr_pc, error) {
        OpResult::Caught => ExtOutcome::Caught,
        _ => ExtOutcome::Unhandled,
    }
}
fn from_op_result(result: OpResult) -> ExtOutcome {
    match result {
        OpResult::Value(_) => ExtOutcome::Continue,
        OpResult::Caught => ExtOutcome::Caught,
        OpResult::Unhandled => ExtOutcome::Unhandled,
    }
}
pub(super) fn set_dest(vm: &mut Vm, dest: usize, value: Value) {
    if let Some(slot) = vm.regs.get_mut(dest) {
        *slot = value;
    }
}
pub(super) fn read_reg(vm: &Vm, base: usize, index: u8) -> Value {
    vm.regs
        .get(base + usize::from(index))
        .copied()
        .unwrap_or(Value::UNDEFINED)
}
fn write_reg(vm: &mut Vm, base: usize, index: u8, value: Value) {
    if let Some(slot) = vm.regs.get_mut(base + usize::from(index)) {
        *slot = value;
    }
}
fn top_chunk(vm: &Vm) -> Option<ChunkId> {
    vm.frames.last().map(|frame| frame.chunk)
}
fn chunk_atom(vm: &Vm, chunk: ChunkId, index: u16) -> Result<Atom, JsError> {
    vm.chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .and_then(|body| body.atoms.get(usize::from(index)).copied())
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "atom index out of range"))
}

fn template_object(
    vm: &mut Vm,
    chunk: ChunkId,
    first: usize,
    count: usize,
) -> Result<crate::value::ObjectId, JsError> {
    use crate::builtins::object::define_data;
    let (cooked, raw_values): (Vec<Value>, Vec<Value>) = {
        let body = vm
            .chunks
            .get(chunk)
            .and_then(|e| e.as_resident())
            .ok_or_else(|| {
                JsError::new(ErrorKind::InternalError, "template chunk is not resident")
            })?;
        let mut cooked = Vec::with_capacity(count);
        let mut raw = Vec::with_capacity(count);
        for i in 0..count {
            cooked.push(body.consts[first + 1 + 2 * i]);
            raw.push(body.consts[first + 2 + 2 * i]);
        }
        (cooked, raw)
    };
    let raw_value = crate::builtins::make_array_owned(vm, raw_values)?;
    vm.root_temp(raw_value);
    let template = crate::builtins::make_array_owned(vm, cooked)?;
    let template_id = template.as_object().expect("array");
    vm.root_temp(template);
    let raw_atom = vm.atoms.intern("raw");
    if !define_data(vm, template_id, raw_atom, raw_value, PropertyFlags::NONE)? {
        return Err(JsError::new(ErrorKind::InternalError, "cannot define raw"));
    }
    // Freeze both arrays: close the template's dictionary entries and set the frozen flags.
    freeze_template_array(vm, template_id);
    let raw_id = raw_value.as_object().expect("array");
    freeze_template_array(vm, raw_id);
    Ok(template_id)
}

fn freeze_template_array(vm: &mut Vm, id: crate::value::ObjectId) {
    let header = vm.heap.header(id);
    if header.shape == crate::value::ShapeId::DICT
        && let Some(mut dict) = vm.heap.dicts.get_raw_mut(header.aux)
    {
        for entry in dict
            .iter_mut()
            .filter(|e| !crate::vm::is_private_atom(e.atom))
        {
            let flags =
                entry.flags.0 & !(PropertyFlags::CONFIGURABLE.0 | PropertyFlags::WRITABLE.0);
            entry.flags = PropertyFlags(flags);
        }
    }
    let mut next = vm.heap.header(id);
    next.flags &= !crate::heap::FLAG_EXTENSIBLE;
    next.flags |= crate::heap::FLAG_SEALED | crate::heap::FLAG_FROZEN;
    vm.heap.set_header(id, &next);
}

#[rustfmt::skip]
fn holder_array_values(vm: &Vm, holder: Value) -> Vec<Value> {
    let Some(id) = holder.as_object() else { return Vec::new(); };
    let len = crate::builtins::array_len(vm, id);
    (0..len)
        .map(|index| crate::builtins::array_get(vm, id, index))
        .collect()
}

/// An `await` outside async functions has no frame to suspend, so it runs the queue until
/// the promise settles. Without anything left to run, the value stays unknown.
fn await_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Result<Value, JsError> {
    if !value.is_object() {
        return Ok(value);
    }
    crate::builtins::with_roots(vm, |vm| {
        vm.root_temp(value);
        let promise = crate::builtins::promise::resolve_intrinsic(vm, host, value)?;
        for _ in 0..=1024 {
            match vm.promise_state(promise) {
                Some((PromiseState::Fulfilled, value)) => return Ok(value),
                Some((PromiseState::Rejected, reason)) => {
                    return Err(exception::thrown_to_error(vm, host, reason));
                }
                _ => {}
            }
            if crate::builtins::promise::drain_microtasks(vm, host, 1024)? == 0 {
                break;
            }
        }
        Ok(Value::UNDEFINED)
    })
}

/// What `exec_ext` returns when the frames have changed, and when the loop has to end. No jump is
/// as long as either.
pub(super) const MOVED: i32 = i32::MIN;
pub(super) const UNHANDLED: i32 = i32::MAX;

/// Executes one extended opcode from its pre-decoded header and payload words. Returns the
/// distance to the next instruction, or one of the two numbers above.
#[cold]
#[inline(never)]
pub(crate) fn exec_ext(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    instr_pc: u32,
    header: u32,
    payload: u32,
) -> i32 {
    let mut pc = instr_pc + 2;
    match step_ext(vm, host, instr_pc, &mut pc, header, payload) {
        ExtOutcome::Continue => pc.wrapping_sub(instr_pc) as i32,
        ExtOutcome::Pushed | ExtOutcome::Caught => MOVED,
        ExtOutcome::Unhandled => UNHANDLED,
    }
}

#[inline(always)]
fn step_ext(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    instr_pc: u32,
    pc: &mut u32,
    header: u32,
    payload: u32,
) -> ExtOutcome {
    let op_byte = (header >> 8) as u8;
    let args = ExtArgs {
        arg0: (header >> 16) as u16,
        payload,
    };
    let base = vm.top_reg_base();
    // Loops and generators run these once per value, and often do less than what follows. All
    // they call keeps its own values alive.
    if op_byte == ExtOp::Yield as u8 {
        let source = base + usize::from(args.b0());
        if let Some(outcome) = iter::yield_plain(vm, source, args.arg0, instr_pc) {
            return outcome;
        }
        super::call::store_pc(vm, *pc);
        return yield_op(vm, host, ExtOp::Yield, args, instr_pc, base);
    }
    super::call::store_pc(vm, *pc);
    if op_byte == ExtOp::IterStep as u8 {
        return iterator_op(vm, host, ExtOp::IterStep, args, instr_pc, pc, base);
    }
    // With a payload it makes the error itself, and the register only holds what that is about.
    if op_byte == ExtOp::Throw as u8
        && payload == 0
        && exception::throw_to_own_catch(vm, instr_pc, read_reg(vm, base, args.reg0()))
    {
        return ExtOutcome::Caught;
    }
    if op_byte == ExtOp::IterStepPair as u8 {
        let regs = iter::BuiltinIter {
            value: base + usize::from(args.reg0()),
            iter: base + usize::from(args.arg0 >> 8),
        };
        if iter::step_pair(vm, regs) {
            *pc = (i64::from(instr_pc) + 2 + sign_extend_24(payload)) as u32;
        }
        return ExtOutcome::Continue;
    }
    if op_byte == ExtOp::SuperConstruct as u8 && args.b2() != 1 {
        match super::call::push_super(
            vm,
            u16::from(args.reg0()),
            base + usize::from(args.b0()),
            usize::from(args.b1()),
            instr_pc + 2,
        ) {
            super::call::SuperPush::Pushed => return ExtOutcome::Pushed,
            super::call::SuperPush::Fallback => {}
            super::call::SuperPush::OutOfFuel => {
                return error_outcome(vm, instr_pc, exception::fuel_error());
            }
        }
    }
    if op_byte == ExtOp::InitFields as u8 && super::super_construct::push_field_init(vm, instr_pc) {
        return ExtOutcome::Pushed;
    }
    let Some(op) = decode_extop(op_byte) else {
        return error_outcome(
            vm,
            instr_pc,
            JsError::new(ErrorKind::InternalError, "unknown ext opcode"),
        );
    };
    let base_roots = vm.enter_roots();
    let outcome = run_ext(vm, host, op, args, payload, instr_pc, pc, base);
    vm.exit_roots(base_roots);
    outcome
}

/// Stays out of `exec_ext`, which would otherwise set up this large frame even for the few
/// instructions that it handles itself.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_ext(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: ExtOp,
    args: ExtArgs,
    payload: u32,
    instr_pc: u32,
    pc: &mut u32,
    base: usize,
) -> ExtOutcome {
    match op {
        ExtOp::Nop | ExtOp::Debugger => ExtOutcome::Continue,
        ExtOp::Pow => {
            let left = read_reg(vm, base, args.b0());
            let right = read_reg(vm, base, args.b1());
            let result = ops::pow_slow(vm, host, left, right, instr_pc);
            apply_result(vm, result, base, args.reg0())
        }
        ExtOp::BitNot => {
            let value = read_reg(vm, base, args.b0());
            let value = if value.is_object() {
                match crate::builtins::convert::to_primitive(vm, host, value, false) {
                    Ok(primitive) => primitive,
                    Err(error) => return error_outcome(vm, instr_pc, error),
                }
            } else {
                value
            };
            if let Some(id) = value.as_bigint() {
                let result = vm.heap.bigint(id).map(bigint_ops::not);
                let Some(result) = result else {
                    return error_outcome(
                        vm,
                        instr_pc,
                        JsError::new(ErrorKind::TypeError, "invalid BigInt operand"),
                    );
                };
                let id = vm.heap.alloc_bigint(result);
                set_dest(vm, base + usize::from(args.reg0()), Value::from_bigint(id));
                return ExtOutcome::Continue;
            }
            match ops::to_int32_with_host(vm, host, value) {
                Ok(int) => {
                    set_dest(vm, base + usize::from(args.reg0()), Value::from_i32(!int));
                    ExtOutcome::Continue
                }
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::Pos => {
            let value = read_reg(vm, base, args.b0());
            match ops::to_number(vm, host, value) {
                Ok(number) => {
                    set_dest(
                        vm,
                        base + usize::from(args.reg0()),
                        Value::from_number(number),
                    );
                    ExtOutcome::Continue
                }
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::TypeOf => {
            let value = read_reg(vm, base, args.b0());
            let text = ops::typeof_value(vm, value);
            set_dest(vm, base + usize::from(args.reg0()), text);
            ExtOutcome::Continue
        }
        ExtOp::TypeOfGlobal => {
            let chunk = match top_chunk(vm) {
                Some(chunk) => chunk,
                None => return ExtOutcome::Unhandled,
            };
            let atom = match chunk_atom(vm, chunk, args.atom16()) {
                Ok(atom) => atom,
                Err(error) => return error_outcome(vm, instr_pc, error),
            };
            let text = match direct_eval::lookup_global(vm, host, atom) {
                Ok(GlobalLookup::Value(value)) => ops::typeof_value(vm, value),
                Ok(GlobalLookup::Tdz) => {
                    let error = direct_eval::tdz_error(vm, atom);
                    return error_outcome(vm, instr_pc, error);
                }
                Ok(GlobalLookup::Missing) => {
                    let id = vm.heap.strings.intern_latin1(b"undefined");
                    Value::from_string(id)
                }
                Err(error) => return error_outcome(vm, instr_pc, error),
            };
            set_dest(vm, base + usize::from(args.reg0()), text);
            ExtOutcome::Continue
        }
        ExtOp::Eq | ExtOp::NotEq => {
            let left = read_reg(vm, base, args.b0());
            let right = read_reg(vm, base, args.b1());
            let equal = match ops::loose_eq(vm, host, left, right) {
                Ok(equal) => equal,
                Err(error) => return error_outcome(vm, instr_pc, error),
            };
            let result = if op == ExtOp::Eq { equal } else { !equal };
            set_dest(vm, base + usize::from(args.reg0()), bool_value(result));
            ExtOutcome::Continue
        }
        ExtOp::StrictNotEq => {
            let left = read_reg(vm, base, args.b0());
            let right = read_reg(vm, base, args.b1());
            let equal = match ops::strict_eq_checked(vm, left, right) {
                Ok(equal) => equal,
                Err(error) => return error_outcome(vm, instr_pc, error),
            };
            set_dest(vm, base + usize::from(args.reg0()), bool_value(!equal));
            ExtOutcome::Continue
        }
        ExtOp::Gt | ExtOp::Ge => {
            let left = read_reg(vm, base, args.b0());
            let right = read_reg(vm, base, args.b1());
            let result = if op == ExtOp::Gt {
                ops::gt_slow(vm, host, left, right, instr_pc)
            } else {
                ops::ge_slow(vm, host, left, right, instr_pc)
            };
            apply_result(vm, result, base, args.reg0())
        }
        ExtOp::In => {
            let key = read_reg(vm, base, args.b0());
            let target = read_reg(vm, base, args.b1());
            if !target.is_object() {
                let error = property::type_error(&format!(
                    "Cannot use 'in' operator to search for '{}' in {}",
                    value_text(vm, key),
                    value_text(vm, target)
                ));
                return error_outcome(vm, instr_pc, error);
            }
            let known = target
                .as_object()
                .and_then(|id| super::keyed::has(vm, id, key));
            if let Some(found) = known {
                set_dest(vm, base + usize::from(args.reg0()), bool_value(found));
                return ExtOutcome::Continue;
            }
            let kind = target.as_object().map(|id| vm.heap.kind_of(id));
            if kind == Some(ObjectKind::Proxy) {
                vm.safe_point(host);
                if let Some(result) = super::call::enter_has(vm, target, key, instr_pc) {
                    return apply_result(vm, result, base, args.reg0());
                }
            }
            let result = vm.with_root(target, |vm| {
                let atom = ops::value_to_atom(vm, host, key)?;
                property_cold::has_property_full(vm, host, target, atom)
            });
            match result {
                Ok(result) => {
                    set_dest(vm, base + usize::from(args.reg0()), bool_value(result));
                    ExtOutcome::Continue
                }
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::InstanceOf => {
            let left = read_reg(vm, base, args.b0());
            let right = read_reg(vm, base, args.b1());
            match ops::instance_of(vm, host, left, right) {
                Ok(result) => {
                    set_dest(vm, base + usize::from(args.reg0()), bool_value(result));
                    ExtOutcome::Continue
                }
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::DeleteProp => {
            let chunk = match top_chunk(vm) {
                Some(chunk) => chunk,
                None => return ExtOutcome::Unhandled,
            };
            let target = read_reg(vm, base, args.b0());
            let atom = match chunk_atom(vm, chunk, (payload >> 8) as u16) {
                Ok(atom) => atom,
                Err(error) => return error_outcome(vm, instr_pc, error),
            };
            let deleted = if super::keyed::delete_named(vm, target, atom) {
                Ok(true)
            } else {
                property::delete_property(vm, host, target, atom)
            };
            match deleted {
                Ok(result) => {
                    if result && is_global_object(vm, target) {
                        clear_global_identifier(vm, atom);
                    }
                    set_dest(vm, base + usize::from(args.reg0()), bool_value(result));
                    ExtOutcome::Continue
                }
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::DeleteElem => {
            let target = read_reg(vm, base, args.b0());
            let key = read_reg(vm, base, args.b1());
            if is_global_object(vm, target) {
                let atom = match ops::value_to_atom(vm, host, key) {
                    Ok(atom) => atom,
                    Err(error) => return error_outcome(vm, instr_pc, error),
                };
                match property::delete_property(vm, host, target, atom) {
                    Ok(result) => {
                        if result {
                            clear_global_identifier(vm, atom);
                        }
                        set_dest(vm, base + usize::from(args.reg0()), bool_value(result));
                        ExtOutcome::Continue
                    }
                    Err(error) => error_outcome(vm, instr_pc, error),
                }
            } else {
                match property::delete_index(vm, host, target, key) {
                    Ok(result) => {
                        set_dest(vm, base + usize::from(args.reg0()), bool_value(result));
                        ExtOutcome::Continue
                    }
                    Err(error) => error_outcome(vm, instr_pc, error),
                }
            }
        }
        ExtOp::SetGlobalIc => {
            let result = write_global(vm, host, args.reg0(), args.atom16(), instr_pc);
            from_op_result(result)
        }
        ExtOp::DeclareGlobalVar | ExtOp::DeclareGlobalLex => {
            let chunk = match top_chunk(vm) {
                Some(chunk) => chunk,
                None => return ExtOutcome::Unhandled,
            };
            let atom = match chunk_atom(vm, chunk, args.atom16()) {
                Ok(atom) => atom,
                Err(error) => return error_outcome(vm, instr_pc, error),
            };
            let checked = global_declarations::check_script(vm, host, chunk, instr_pc as usize);
            let declared = checked.and_then(|()| {
                if op == ExtOp::DeclareGlobalLex {
                    direct_eval::declare_global_lexical(vm, atom, args.arg0 == 1);
                    return Ok(());
                }
                direct_eval::declare_global_var(vm, host, atom, args.arg0 == 1)
            });
            // A lexical declaration can take over a name that was a property until then.
            vm.forget_place(atom);
            match declared {
                Ok(()) => ExtOutcome::Continue,
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::NewClosure => {
            let frame_index = vm.frames.len().saturating_sub(1);
            match upvalue::create_closure(vm, frame_index, usize::from(args.atom16())) {
                Ok(object) => {
                    with_env::capture_closure_env(vm, base, payload, object);
                    set_dest(
                        vm,
                        base + usize::from(args.reg0()),
                        Value::from_object(object),
                    );
                    ExtOutcome::Continue
                }
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::NewArray | ExtOp::NewArrayWithSpread => {
            let count = (payload >> 8) as u8;
            let value = if op == ExtOp::NewArrayWithSpread {
                match iter::array_from_spread(vm, host, base, args.b0(), count) {
                    Ok(array) => array,
                    Err(error) => return error_outcome(vm, instr_pc, error),
                }
            } else {
                iter::array_from_window(vm, base, args.b0(), count)
            };
            set_dest(vm, base + usize::from(args.reg0()), value);
            ExtOutcome::Continue
        }
        ExtOp::NewRegExp => {
            let chunk = match top_chunk(vm) {
                Some(chunk) => chunk,
                None => return ExtOutcome::Unhandled,
            };
            match ops::new_regexp_object(vm, chunk, args.atom16(), args.atom_hi16()) {
                Ok(id) => {
                    set_dest(vm, base + usize::from(args.reg0()), Value::from_object(id));
                    ExtOutcome::Continue
                }
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::LoadConstWide => match super::wide_ops::load_const(vm, base, args.arg0, payload) {
            Ok(()) => ExtOutcome::Continue,
            Err(error) => error_outcome(vm, instr_pc, error),
        },
        ExtOp::NewRegExpRegs => {
            match super::wide_ops::new_regexp_regs(vm, base, args.arg0, payload) {
                Ok(()) => ExtOutcome::Continue,
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::Throw => {
            let value = read_reg(vm, base, args.reg0());
            if let Some(known) = KnownError::from_payload(payload) {
                let error = known_error::known_error(vm, instr_pc, known, value, payload);
                return error_outcome(vm, instr_pc, error);
            }
            let result = exception::throw_from_finally(vm, instr_pc, value);
            from_op_result(result)
        }
        ExtOp::CheckTdz => {
            let value = read_reg(vm, base, args.reg0());
            if value.is_empty() {
                let error = known_error::uninitialized(vm, instr_pc);
                return error_outcome(vm, instr_pc, error);
            }
            ExtOutcome::Continue
        }
        ExtOp::CheckObject => {
            let value = read_reg(vm, base, args.reg0());
            if value.is_object() {
                return ExtOutcome::Continue;
            }
            let error = known_error::not_an_object(vm, value, payload);
            error_outcome(vm, instr_pc, error)
        }
        ExtOp::CloseUpvals => {
            let frame = vm.frames.last().copied();
            let Some(frame) = frame else {
                return ExtOutcome::Unhandled;
            };
            upvalue::close_scope_upvalues(vm, frame.reg_base, args.reg0(), payload);
            ExtOutcome::Continue
        }
        ExtOp::GetIter | ExtOp::ForInStart => {
            let source = read_reg(vm, base, args.b0());
            let created = if op == ExtOp::GetIter {
                iter::get_iter(vm, host, source, instr_pc)
            } else {
                iter::for_in_start(vm, host, source, instr_pc)
            };
            match created {
                Ok(token) => {
                    write_reg(vm, base, args.reg0(), token);
                    ExtOutcome::Continue
                }
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::IterNext | ExtOp::ForInNext => {
            let site = iter::IterSite {
                base,
                val_reg: args.reg0(),
                iter_reg: (args.arg0 >> 8) as u8,
                payload,
                instr_pc,
            };
            match iter::iter_next_register(vm, host, site, pc) {
                Ok(()) => ExtOutcome::Continue,
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::IterOpen | ExtOp::IterStep | ExtOp::IterSkipClose | ExtOp::IterStepPair => {
            iterator_op(vm, host, op, args, instr_pc, pc, base)
        }
        ExtOp::IterClose => {
            let token = read_reg(vm, base, args.reg0());
            iter::iter_close(vm, token);
            write_reg(vm, base, args.reg0(), Value::UNDEFINED);
            ExtOutcome::Continue
        }
        ExtOp::DefineDataProp => define_data_prop(vm, host, base, args, instr_pc),
        ExtOp::DefineGetter => define_accessor_prop(vm, base, args, true, instr_pc),
        ExtOp::DefineSetter => define_accessor_prop(vm, base, args, false, instr_pc),
        ExtOp::DefineComputedProp => define_computed_prop(vm, host, base, args, instr_pc),
        ExtOp::SetProto => {
            let target = read_reg(vm, base, args.b0());
            let proto = read_reg(vm, base, args.b1());
            let result = set_proto(vm, target, proto, instr_pc);
            match result {
                Ok(result) => {
                    set_dest(vm, base + usize::from(args.reg0()), bool_value(result));
                    ExtOutcome::Continue
                }
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::CopyDataProps => {
            let dest = read_reg(vm, base, args.reg0());
            let source = read_reg(vm, base, args.b0());
            let excluded = (args.b1() != 0).then(|| read_reg(vm, base, args.b1()));
            match property::copy_data_properties(vm, host, dest, source, excluded) {
                Ok(()) => ExtOutcome::Continue,
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::CreateClass => {
            let heritage = (payload >> 16) as u16;
            let (dest, child) = (args.reg0(), args.atom16());
            match super::call::create_class(vm, host, base, dest, child, heritage, instr_pc) {
                Ok(()) => ExtOutcome::Continue,
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::GetSuperProp | ExtOp::GetSuperElem | ExtOp::SetSuperElem => {
            let result = if op == ExtOp::GetSuperProp {
                let Some(chunk) = top_chunk(vm) else {
                    return ExtOutcome::Unhandled;
                };
                let recv = read_reg(vm, base, args.b0());
                let atom = chunk_atom(vm, chunk, (payload >> 8) as u16);
                atom.and_then(|key| super::reflect_api::super_named(vm, host, recv, key))
            } else {
                let target = read_reg(vm, base, args.b0());
                let key = base + usize::from(args.b1());
                let recv = read_reg(vm, base, args.b2());
                let value = (op == ExtOp::SetSuperElem).then(|| read_reg(vm, base, args.reg0()));
                super::reflect_api::super_element(vm, host, target, key, recv, value)
            };
            match result {
                Ok(_) if op == ExtOp::SetSuperElem => ExtOutcome::Continue,
                Ok(value) => {
                    write_reg(vm, base, args.reg0(), value);
                    ExtOutcome::Continue
                }
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::GetSuperBase => {
            set_dest(vm, base + usize::from(args.reg0()), upvalue::super_base(vm));
            ExtOutcome::Continue
        }
        ExtOp::SetHomeObject => {
            let home = read_reg(vm, base, args.b0());
            upvalue::set_closure_home(vm, read_reg(vm, base, args.reg0()), home);
            ExtOutcome::Continue
        }
        ExtOp::CreatePrivateKey
        | ExtOp::GetPrivateKey
        | ExtOp::SetPrivateKey
        | ExtOp::HasPrivateKey
        | ExtOp::DefinePrivateKey => {
            super::private_ops::exec(vm, host, op, args.arg0, payload, instr_pc, base)
        }
        ExtOp::SuperConstruct => {
            let Some(frame) = vm.frames.last().copied() else {
                return ExtOutcome::Unhandled;
            };
            let values = if args.b2() == 1 {
                let holder = read_reg(vm, base, args.b0());
                holder_array_values(vm, holder)
            } else {
                iter::collect_window_values(vm, base, args.b0(), args.b1())
            };
            let new_target = read_reg(vm, base, args.b3());
            let captured = super::super_construct::Captured::new(args.arg0 >> 8, new_target);
            match super::super_construct::super_construct(
                vm,
                host,
                frame.closure,
                &values,
                captured,
            ) {
                Ok(value) => {
                    set_dest(vm, base + usize::from(args.reg0()), value);
                    ExtOutcome::Continue
                }
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::InitFields => super::super_construct::init_fields(vm, host, instr_pc),
        ExtOp::Yield | ExtOp::YieldStar | ExtOp::Await => {
            yield_op(vm, host, op, args, instr_pc, base)
        }
        ExtOp::CallSpread => call_spread::call_spread(vm, host, base, args, false, instr_pc),
        ExtOp::ConstructSpread => call_spread::call_spread(vm, host, base, args, true, instr_pc),
        ExtOp::CallDirectEval => direct_eval::direct_eval(vm, host, base, args, instr_pc),
        ExtOp::PushScope
        | ExtOp::FindScope
        | ExtOp::ScopeGet
        | ExtOp::ScopeSet
        | ExtOp::ScopeThis
        | ExtOp::ScopeDelete
        | ExtOp::GlobalDelete
        | ExtOp::VariableScope => with_env::scope_op(vm, host, base, op, args, instr_pc),
        ExtOp::GetNewTarget => {
            let frame = vm.frames.last().copied();
            let value = frame.map_or(Value::UNDEFINED, |frame| vm.new_target_of(frame));
            set_dest(vm, base + usize::from(args.reg0()), value);
            ExtOutcome::Continue
        }
        ExtOp::GetArgumentsLength => {
            let argc = vm.frames.last().map_or(0, |frame| i32::from(frame.argc));
            set_dest(vm, base + usize::from(args.reg0()), Value::from_i32(argc));
            ExtOutcome::Continue
        }
        ExtOp::GetArgument => {
            let list_reg = (args.arg0 >> 8) as u8;
            let result = super::arguments::get_element(vm, host, base, list_reg, payload, instr_pc);
            apply_result(vm, result, base, args.reg0())
        }
        ExtOp::GetImportMeta => error_outcome(
            vm,
            instr_pc,
            JsError::new(ErrorKind::InternalError, "import.meta is not supported yet"),
        ),
        ExtOp::DynamicImport => {
            let spec = read_reg(vm, base, args.b0());
            let opts = if args.b1() > 1 {
                read_reg(vm, base, args.b0().saturating_add(1))
            } else {
                Value::UNDEFINED
            };
            let referrer = vm.active_source_url().map(String::from);
            match host.host_import_dynamic(vm, spec, referrer.as_deref(), opts) {
                Ok(object) => {
                    set_dest(
                        vm,
                        base + usize::from(args.reg0()),
                        Value::from_object(object),
                    );
                    ExtOutcome::Continue
                }
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::CreateArguments => {
            let Some(frame) = vm.frames.last().copied() else {
                return ExtOutcome::Unhandled;
            };
            match super::arguments::create(vm, host, base, frame, args.payload) {
                Ok(value) => {
                    set_dest(vm, base + usize::from(args.reg0()), value);
                    ExtOutcome::Continue
                }
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::RestParams => {
            let Some(frame) = vm.frames.last().copied() else {
                return ExtOutcome::Unhandled;
            };
            let argc = usize::from(frame.argc);
            let value = if args.payload & (1 << 31) != 0 {
                let leading = (args.payload & 0xFF) as usize;
                let arguments = read_reg(vm, base, (args.payload >> 8) as u8);
                let values = arguments.as_object().map_or_else(Vec::new, |arguments_id| {
                    (leading..argc)
                        .map(|index| crate::builtins::array_get(vm, arguments_id, index as u32))
                        .collect()
                });
                iter::array_from_values(vm, &values)
            } else {
                let end = base + 1 + argc;
                let start = base + 1 + args.payload as usize;
                iter::array_from_registers(vm, start.min(end)..end)
            };
            set_dest(vm, base + usize::from(args.reg0()), value);
            ExtOutcome::Continue
        }
        ExtOp::JmpIfNullish | ExtOp::JmpIfNotNullish => {
            let value = read_reg(vm, base, args.reg0());
            let take = if op == ExtOp::JmpIfNullish {
                value.is_nullish()
            } else {
                !value.is_nullish()
            };
            if take {
                let delta = sign_extend_24(payload);
                *pc = (i64::from(instr_pc) + 2 + delta) as u32;
            }
            ExtOutcome::Continue
        }
        ExtOp::ToPropertyKey => {
            let value = read_reg(vm, base, args.b0());
            match ops::to_property_key(vm, host, value) {
                Ok(key) => {
                    set_dest(vm, base + usize::from(args.reg0()), key);
                    ExtOutcome::Continue
                }
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::ToObject => {
            let value = read_reg(vm, base, args.b0());
            match with_env::to_object(vm, host, value) {
                Ok(object) => {
                    set_dest(vm, base + usize::from(args.reg0()), object);
                    ExtOutcome::Continue
                }
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::TemplateConcat => {
            match iter::template_concat_window(vm, host, base, args.b0(), args.b1()) {
                Ok(value) => {
                    set_dest(vm, base + usize::from(args.reg0()), value);
                    ExtOutcome::Continue
                }
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::GetTemplate => {
            let Some(chunk) = top_chunk(vm) else {
                return ExtOutcome::Unhandled;
            };
            let first = ((payload & 0xFFFF) | (u32::from(args.arg0 >> 8) << 16)) as usize;
            let count = (payload >> 16) as usize;
            let cached = vm
                .chunks
                .get(chunk)
                .and_then(|e| e.as_resident())
                .and_then(|b| b.consts.get(first))
                .copied()
                .unwrap_or(Value::UNDEFINED);
            if cached.as_object().is_some() {
                set_dest(vm, base + usize::from(args.reg0()), cached);
                return ExtOutcome::Continue;
            }
            let roots = vm.enter_roots();
            let built = template_object(vm, chunk, first, count);
            vm.exit_roots(roots);
            match built {
                Ok(id) => {
                    let value = Value::from_object(id);
                    if let Some(body) = vm.chunks.get_mut(chunk).and_then(|e| e.as_resident_mut()) {
                        body.consts[first] = value;
                    }
                    vm.chunks.renew_constants(chunk);
                    set_dest(vm, base + usize::from(args.reg0()), value);
                    ExtOutcome::Continue
                }
                Err(error) => error_outcome(vm, instr_pc, error),
            }
        }
        ExtOp::GetWideLocal => {
            let value = vm
                .regs
                .get(base + payload as usize)
                .copied()
                .unwrap_or(Value::UNDEFINED);
            set_dest(vm, base + usize::from(args.reg0()), value);
            ExtOutcome::Continue
        }
        ExtOp::SetWideLocal => {
            let value = read_reg(vm, base, args.reg0());
            if let Some(slot) = vm.regs.get_mut(base + payload as usize) {
                *slot = value;
            }
            ExtOutcome::Continue
        }
    }
}

fn apply_result(vm: &mut Vm, result: OpResult, base: usize, dest: u8) -> ExtOutcome {
    match result {
        OpResult::Value(value) => {
            set_dest(vm, base + usize::from(dest), value);
            ExtOutcome::Continue
        }
        OpResult::Caught => ExtOutcome::Caught,
        OpResult::Unhandled => ExtOutcome::Unhandled,
    }
}

fn set_proto(vm: &mut Vm, target: Value, proto: Value, instr_pc: u32) -> Result<bool, JsError> {
    let Some(id) = target.as_object() else {
        let _ = instr_pc;
        return Err(JsError::new(ErrorKind::TypeError, "not an object"));
    };
    if !proto.is_object() && !proto.is_null() {
        return Ok(false);
    }
    let mut header = vm.heap.header(id);
    header.proto = proto.as_object();
    vm.heap.set_header(id, &header);
    if header.flags & FLAG_IS_PROTO != 0 {
        vm.heap.shapes.bump_proto_for_object(id);
    }
    Ok(true)
}
