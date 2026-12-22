// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cold extended opcodes executed behind `Opcode::Ext` (two-word encoding).

use crate::atom::Atom;
use crate::builtins::bigint_ops;
use crate::compiler::bytecode::{DEFINE_FUNCTION_NAME, ExtOp};
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_IS_PROTO, ObjectKind, PromiseState};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, Value};

use super::{
    decode_extop, exception, iter, ops, property, property_cold, sign_extend_24, upvalue,
    ExtOutcome, OpResult, Vm,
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
#[cold]
#[inline(never)]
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

/// Executes one extended opcode from its pre-decoded header and payload words.
#[cold]
#[inline(never)]
pub(crate) fn exec_ext(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    instr_pc: u32,
    pc: &mut u32,
    header: u32,
    payload: u32,
) -> ExtOutcome {
    *pc = instr_pc + 2;
    let op_byte = (header >> 8) as u8;
    let args = ExtArgs {
        arg0: (header >> 16) as u16,
        payload,
    };
    let base = vm.top_reg_base();
    // Loops and generators run these once per value, and often do less than what follows. All
    // they call keeps its own values alive.
    if op_byte == ExtOp::IterStep as u8 {
        return iterator_op(vm, host, ExtOp::IterStep, args, instr_pc, pc, base);
    }
    if op_byte == ExtOp::Yield as u8 {
        return yield_op(vm, host, ExtOp::Yield, args, instr_pc, base);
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

/// Stays out of `exec_ext`, which would otherwise set up this frame even for the few instructions
/// that it handles itself. Many of these run code of the page, so errors and lists stay out too.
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
    let dest = base + usize::from(args.reg0());
    match op {
        ExtOp::Nop | ExtOp::Debugger => ExtOutcome::Continue,
        ExtOp::Pow => {
            let left = read_reg(vm, base, args.b0());
            let right = read_reg(vm, base, args.b1());
            let result = ops::pow_slow(vm, host, left, right, instr_pc);
            apply_result(vm, result, dest)
        }
        ExtOp::BitNot => {
            let value = read_reg(vm, base, args.b0());
            let result = bit_not(vm, host, value);
            store(vm, instr_pc, dest, result)
        }
        ExtOp::Pos => {
            let value = read_reg(vm, base, args.b0());
            let result = ops::to_number(vm, host, value).map(Value::from_number);
            store(vm, instr_pc, dest, result)
        }
        ExtOp::TypeOf => {
            let value = read_reg(vm, base, args.b0());
            let text = ops::typeof_value(vm, value);
            set_dest(vm, dest, text);
            ExtOutcome::Continue
        }
        ExtOp::TypeOfGlobal => {
            let Some(chunk) = top_chunk(vm) else {
                return ExtOutcome::Unhandled;
            };
            let result = typeof_global(vm, host, chunk, args.atom16());
            store(vm, instr_pc, dest, result)
        }
        ExtOp::Eq | ExtOp::NotEq => {
            let left = read_reg(vm, base, args.b0());
            let right = read_reg(vm, base, args.b1());
            let equal = ops::loose_eq(vm, host, left, right);
            let result = equal.map(|equal| bool_value(equal == (op == ExtOp::Eq)));
            store(vm, instr_pc, dest, result)
        }
        ExtOp::StrictNotEq => {
            let left = read_reg(vm, base, args.b0());
            let right = read_reg(vm, base, args.b1());
            let equal = ops::strict_eq_value(vm, left, right);
            set_dest(vm, dest, bool_value(!equal));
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
            apply_result(vm, result, dest)
        }
        ExtOp::In => {
            let key = read_reg(vm, base, args.b0());
            let target = read_reg(vm, base, args.b1());
            let result = has_key(vm, host, key, target);
            store(vm, instr_pc, dest, result)
        }
        ExtOp::InstanceOf => {
            let left = read_reg(vm, base, args.b0());
            let right = read_reg(vm, base, args.b1());
            let result = ops::instance_of(vm, host, left, right).map(bool_value);
            store(vm, instr_pc, dest, result)
        }
        ExtOp::DeleteProp => {
            let Some(chunk) = top_chunk(vm) else {
                return ExtOutcome::Unhandled;
            };
            let target = read_reg(vm, base, args.b0());
            let result = delete_named(vm, host, chunk, target, (payload >> 8) as u16);
            store(vm, instr_pc, dest, result)
        }
        ExtOp::DeleteElem => {
            let target = read_reg(vm, base, args.b0());
            let key = read_reg(vm, base, args.b1());
            let result = delete_element(vm, host, target, key);
            store(vm, instr_pc, dest, result)
        }
        ExtOp::SetGlobalIc => {
            let result = write_global(vm, host, args.reg0(), args.atom16(), instr_pc);
            from_op_result(result)
        }
        ExtOp::DeclareGlobalVar | ExtOp::DeclareGlobalLex => {
            let Some(chunk) = top_chunk(vm) else {
                return ExtOutcome::Unhandled;
            };
            let result = declare_global(vm, host, chunk, op, args, instr_pc);
            finish(vm, instr_pc, result)
        }
        ExtOp::NewClosure => {
            let result = new_closure(vm, base, args.atom16(), payload);
            store(vm, instr_pc, dest, result)
        }
        ExtOp::NewArrayWithSpread => {
            let count = (payload >> 8) as u8;
            let result = iter::array_from_spread(vm, host, base, args.b0(), count);
            store(vm, instr_pc, dest, result)
        }
        ExtOp::NewArray => {
            let value = iter::array_from_window(vm, base, args.b0(), (payload >> 8) as u8);
            set_dest(vm, dest, value);
            ExtOutcome::Continue
        }
        ExtOp::NewRegExp => {
            let Some(chunk) = top_chunk(vm) else {
                return ExtOutcome::Unhandled;
            };
            let created = ops::new_regexp_object(vm, chunk, args.atom16(), args.atom_hi16());
            store(vm, instr_pc, dest, created.map(Value::from_object))
        }
        ExtOp::LoadConstWide => {
            let result = super::wide_ops::load_const(vm, base, args.arg0, payload);
            finish(vm, instr_pc, result)
        }
        ExtOp::NewRegExpRegs => {
            let result = super::wide_ops::new_regexp_regs(vm, base, args.arg0, payload);
            finish(vm, instr_pc, result)
        }
        ExtOp::Throw => {
            let value = read_reg(vm, base, args.reg0());
            let result = exception::throw_from_finally(vm, instr_pc, value);
            from_op_result(result)
        }
        ExtOp::CheckTdz => {
            if !read_reg(vm, base, args.reg0()).is_empty() {
                return ExtOutcome::Continue;
            }
            let message = "Cannot access before initialization";
            refuse(vm, instr_pc, ErrorKind::ReferenceError, message)
        }
        ExtOp::CheckObject => {
            if read_reg(vm, base, args.reg0()).is_object() {
                return ExtOutcome::Continue;
            }
            let message = "iterator result is not an object";
            refuse(vm, instr_pc, ErrorKind::TypeError, message)
        }
        ExtOp::CloseUpvals => {
            let Some(reg_base) = vm.frames.last().map(|frame| frame.reg_base) else {
                return ExtOutcome::Unhandled;
            };
            upvalue::close_scope_upvalues(vm, reg_base, args.reg0(), payload);
            ExtOutcome::Continue
        }
        ExtOp::GetIter | ExtOp::ForInStart => {
            let source = read_reg(vm, base, args.b0());
            let result = if op == ExtOp::GetIter {
                iter::get_iter(vm, host, source, instr_pc)
            } else {
                iter::for_in_start(vm, host, source, instr_pc)
            };
            store(vm, instr_pc, dest, result)
        }
        ExtOp::IterNext | ExtOp::ForInNext => {
            let site = iter::IterSite {
                base,
                val_reg: args.reg0(),
                iter_reg: (args.arg0 >> 8) as u8,
                payload,
                instr_pc,
            };
            let result = iter::iter_next_register(vm, host, site, pc);
            finish(vm, instr_pc, result)
        }
        ExtOp::IterOpen | ExtOp::IterStep | ExtOp::IterSkipClose => {
            iterator_op(vm, host, op, args, instr_pc, pc, base)
        }
        ExtOp::IterClose => {
            let token = read_reg(vm, base, args.reg0());
            iter::iter_close(vm, token);
            set_dest(vm, dest, Value::UNDEFINED);
            ExtOutcome::Continue
        }
        ExtOp::DefineDataProp => define_data_prop(vm, host, base, args, instr_pc),
        ExtOp::DefineGetter => define_accessor_prop(vm, base, args, true, instr_pc),
        ExtOp::DefineSetter => define_accessor_prop(vm, base, args, false, instr_pc),
        ExtOp::DefineComputedProp => define_computed_prop(vm, host, base, args, instr_pc),
        ExtOp::SetProto => {
            let target = read_reg(vm, base, args.b0());
            let proto = read_reg(vm, base, args.b1());
            let result = set_proto(vm, target, proto).map(bool_value);
            store(vm, instr_pc, dest, result)
        }
        ExtOp::CopyDataProps => {
            let target = read_reg(vm, base, args.reg0());
            let source = read_reg(vm, base, args.b0());
            let excluded = (args.b1() != 0).then(|| read_reg(vm, base, args.b1()));
            let result = property::copy_data_properties(vm, host, target, source, excluded);
            finish(vm, instr_pc, result)
        }
        ExtOp::CreateClass => {
            let (index, heritage) = (args.atom16(), (payload >> 16) as u16);
            let result = super::call::create_class(vm, host, base, args.reg0(), index, heritage);
            finish(vm, instr_pc, result)
        }
        ExtOp::GetSuperProp => {
            let Some(chunk) = top_chunk(vm) else {
                return ExtOutcome::Unhandled;
            };
            let recv = read_reg(vm, base, args.b0());
            let result = super_named(vm, host, chunk, recv, (payload >> 8) as u16);
            store(vm, instr_pc, dest, result)
        }
        ExtOp::GetSuperElem | ExtOp::SetSuperElem => {
            let target = read_reg(vm, base, args.b0());
            let key = base + usize::from(args.b1());
            let recv = read_reg(vm, base, args.b2());
            let value = (op == ExtOp::SetSuperElem).then(|| read_reg(vm, base, args.reg0()));
            let result = super::reflect_api::super_element(vm, host, target, key, recv, value);
            if value.is_some() && result.is_ok() {
                return ExtOutcome::Continue;
            }
            store(vm, instr_pc, dest, result)
        }
        ExtOp::GetSuperBase => {
            set_dest(vm, dest, upvalue::super_base(vm));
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
            let first = base + usize::from(args.b0());
            let argc = usize::from(args.b1());
            if args.b2() != 1
                && super::call::push_super(vm, u16::from(args.reg0()), first, argc, instr_pc + 2)
            {
                return ExtOutcome::Pushed;
            }
            let Some(closure) = vm.frames.last().map(|frame| frame.closure) else {
                return ExtOutcome::Unhandled;
            };
            let values = if args.b2() == 1 {
                let holder = read_reg(vm, base, args.b0());
                holder_array_values(vm, holder)
            } else {
                iter::collect_window_values(vm, base, args.b0(), args.b1())
            };
            let result = super::super_construct::super_construct(vm, host, closure, &values);
            store(vm, instr_pc, dest, result)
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
            set_dest(vm, dest, value);
            ExtOutcome::Continue
        }
        ExtOp::GetImportMeta => {
            let message = "import.meta is not supported yet";
            refuse(vm, instr_pc, ErrorKind::InternalError, message)
        }
        ExtOp::DynamicImport => {
            let spec = read_reg(vm, base, args.b0());
            let opts = if args.b1() > 1 {
                read_reg(vm, base, args.b0().saturating_add(1))
            } else {
                Value::UNDEFINED
            };
            let result = import_dynamic(vm, host, spec, opts);
            store(vm, instr_pc, dest, result)
        }
        ExtOp::CreateArguments => {
            let Some(frame) = vm.frames.last().copied() else {
                return ExtOutcome::Unhandled;
            };
            let result = super::arguments::create(vm, host, base, frame, args.payload);
            store(vm, instr_pc, dest, result)
        }
        ExtOp::RestParams => {
            let Some(argc) = vm.frames.last().map(|frame| usize::from(frame.argc)) else {
                return ExtOutcome::Unhandled;
            };
            let value = rest_parameters(vm, base, argc, payload);
            set_dest(vm, dest, value);
            ExtOutcome::Continue
        }
        ExtOp::JmpIfNullish | ExtOp::JmpIfNotNullish => {
            let nullish = read_reg(vm, base, args.reg0()).is_nullish();
            if nullish == (op == ExtOp::JmpIfNullish) {
                let delta = sign_extend_24(payload);
                *pc = (i64::from(instr_pc) + 2 + delta) as u32;
            }
            ExtOutcome::Continue
        }
        ExtOp::ToPropertyKey => {
            let value = read_reg(vm, base, args.b0());
            let result = ops::to_property_key(vm, host, value);
            store(vm, instr_pc, dest, result)
        }
        ExtOp::ToObject => {
            let value = read_reg(vm, base, args.b0());
            let result = with_env::to_object(vm, host, value);
            store(vm, instr_pc, dest, result)
        }
        ExtOp::TemplateConcat => {
            let result = iter::template_concat_window(vm, host, base, args.b0(), args.b1());
            store(vm, instr_pc, dest, result)
        }
        ExtOp::GetTemplate => {
            let Some(chunk) = top_chunk(vm) else {
                return ExtOutcome::Unhandled;
            };
            let first = ((payload & 0xFFFF) | (u32::from(args.arg0 >> 8) << 16)) as usize;
            let count = (payload >> 16) as usize;
            let result = cached_template(vm, chunk, first, count);
            store(vm, instr_pc, dest, result)
        }
        ExtOp::GetWideLocal => {
            let value = vm.regs.get(base + payload as usize).copied();
            set_dest(vm, dest, value.unwrap_or_default());
            ExtOutcome::Continue
        }
        ExtOp::SetWideLocal => {
            let value = read_reg(vm, base, args.reg0());
            set_dest(vm, base + payload as usize, value);
            ExtOutcome::Continue
        }
    }
}

/// Stores the result of an instruction, or raises its error. The error stays where it is until
/// then, because a second place for it would be on the stack for every nested callback.
#[inline(always)]
fn store(vm: &mut Vm, pc: u32, dest: usize, result: Result<Value, JsError>) -> ExtOutcome {
    if let Ok(value) = result {
        set_dest(vm, dest, value);
        return ExtOutcome::Continue;
    }
    raise(vm, pc, result)
}

#[inline(always)]
fn finish(vm: &mut Vm, pc: u32, result: Result<(), JsError>) -> ExtOutcome {
    if result.is_ok() {
        return ExtOutcome::Continue;
    }
    raise(vm, pc, result)
}

#[cold]
#[inline(never)]
fn raise<T>(vm: &mut Vm, pc: u32, result: Result<T, JsError>) -> ExtOutcome {
    match result {
        Ok(_) => ExtOutcome::Continue,
        Err(error) => error_outcome(vm, pc, error),
    }
}

#[cold]
#[inline(never)]
fn refuse(vm: &mut Vm, pc: u32, kind: ErrorKind, message: &str) -> ExtOutcome {
    error_outcome(vm, pc, JsError::new(kind, message))
}

#[inline(never)]
fn bit_not(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Result<Value, JsError> {
    let value = if value.is_object() {
        crate::builtins::convert::to_primitive(vm, host, value, false)?
    } else {
        value
    };
    let Some(id) = value.as_bigint() else {
        return ops::to_int32_with_host(vm, host, value).map(|int| Value::from_i32(!int));
    };
    let Some(result) = vm.heap.bigint(id).map(bigint_ops::not) else {
        return Err(property::type_error("invalid BigInt operand"));
    };
    Ok(Value::from_bigint(vm.heap.alloc_bigint(result)))
}

#[inline(never)]
fn typeof_global(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: ChunkId,
    index: u16,
) -> Result<Value, JsError> {
    let atom = chunk_atom(vm, chunk, index)?;
    match direct_eval::lookup_global(vm, host, atom)? {
        GlobalLookup::Value(value) => Ok(ops::typeof_value(vm, value)),
        GlobalLookup::Tdz => Err(direct_eval::tdz_error(vm, atom)),
        GlobalLookup::Missing => {
            let id = vm.heap.strings.intern_latin1(b"undefined");
            Ok(Value::from_string(id))
        }
    }
}

#[inline(never)]
fn has_key(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    key: Value,
    target: Value,
) -> Result<Value, JsError> {
    if !target.is_object() {
        let message = "right-hand side of 'in' is not an object";
        return Err(property::type_error(message));
    }
    let found = vm.with_root(target, |vm| {
        let atom = ops::value_to_atom(vm, host, key)?;
        property_cold::has_property_full(vm, host, target, atom)
    });
    found.map(bool_value)
}

#[inline(never)]
fn delete_named(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: ChunkId,
    target: Value,
    index: u16,
) -> Result<Value, JsError> {
    let atom = chunk_atom(vm, chunk, index)?;
    let deleted = property::delete_property(vm, host, target, atom)?;
    if deleted && is_global_object(vm, target) {
        clear_global_identifier(vm, atom);
    }
    Ok(bool_value(deleted))
}

#[inline(never)]
fn delete_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
) -> Result<Value, JsError> {
    if !is_global_object(vm, target) {
        return property::delete_index(vm, host, target, key).map(bool_value);
    }
    let atom = ops::value_to_atom(vm, host, key)?;
    let deleted = property::delete_property(vm, host, target, atom)?;
    if deleted {
        clear_global_identifier(vm, atom);
    }
    Ok(bool_value(deleted))
}

#[inline(never)]
fn declare_global(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: ChunkId,
    op: ExtOp,
    args: ExtArgs,
    instr_pc: u32,
) -> Result<(), JsError> {
    let atom = chunk_atom(vm, chunk, args.atom16())?;
    let checked = global_declarations::check_script(vm, host, chunk, instr_pc as usize);
    let declared = checked.and_then(|()| {
        if op == ExtOp::DeclareGlobalLex {
            direct_eval::declare_global_lexical(vm, atom);
            return Ok(());
        }
        direct_eval::declare_global_var(vm, host, atom, args.arg0 == 1)
    });
    // A lexical declaration can take over a name that was a property until then.
    vm.forget_place(atom);
    declared
}

fn new_closure(vm: &mut Vm, base: usize, index: u16, payload: u32) -> Result<Value, JsError> {
    let frame_index = vm.frames.len().saturating_sub(1);
    let object = upvalue::create_closure(vm, frame_index, usize::from(index))?;
    with_env::capture_closure_env(vm, base, payload, object);
    Ok(Value::from_object(object))
}

#[inline(never)]
fn super_named(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: ChunkId,
    recv: Value,
    index: u16,
) -> Result<Value, JsError> {
    let atom = chunk_atom(vm, chunk, index)?;
    super::reflect_api::super_named(vm, host, recv, atom)
}

#[inline(never)]
fn import_dynamic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    spec: Value,
    opts: Value,
) -> Result<Value, JsError> {
    let referrer = vm.active_source_url().map(String::from);
    let promise = host.host_import_dynamic(vm, spec, referrer.as_deref(), opts)?;
    Ok(Value::from_object(promise))
}

#[inline(never)]
fn rest_parameters(vm: &mut Vm, base: usize, argc: usize, payload: u32) -> Value {
    if payload & (1 << 31) == 0 {
        let end = base + 1 + argc;
        let start = base + 1 + payload as usize;
        return iter::array_from_registers(vm, start.min(end)..end);
    }
    let leading = (payload & 0xFF) as usize;
    let arguments = read_reg(vm, base, (payload >> 8) as u8);
    let values = arguments.as_object().map_or_else(Vec::new, |arguments_id| {
        (leading..argc)
            .map(|index| crate::builtins::array_get(vm, arguments_id, index as u32))
            .collect()
    });
    iter::array_from_values(vm, &values)
}

/// The object for a tagged template. Each place in the code has one, which takes the place of
/// the first constant.
#[inline(never)]
fn cached_template(
    vm: &mut Vm,
    chunk: ChunkId,
    first: usize,
    count: usize,
) -> Result<Value, JsError> {
    let body = vm.chunks.get(chunk).and_then(|entry| entry.as_resident());
    let cached = body.and_then(|body| body.consts.get(first)).copied();
    if let Some(cached) = cached.filter(|value| value.is_object()) {
        return Ok(cached);
    }
    let roots = vm.enter_roots();
    let built = template_object(vm, chunk, first, count);
    vm.exit_roots(roots);
    let value = Value::from_object(built?);
    if let Some(body) = vm.chunks.get_mut(chunk).and_then(|e| e.as_resident_mut()) {
        body.consts[first] = value;
    }
    Ok(value)
}

fn apply_result(vm: &mut Vm, result: OpResult, dest: usize) -> ExtOutcome {
    match result {
        OpResult::Value(value) => {
            set_dest(vm, dest, value);
            ExtOutcome::Continue
        }
        OpResult::Caught => ExtOutcome::Caught,
        OpResult::Unhandled => ExtOutcome::Unhandled,
    }
}

fn set_proto(vm: &mut Vm, target: Value, proto: Value) -> Result<bool, JsError> {
    let Some(id) = target.as_object() else {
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
