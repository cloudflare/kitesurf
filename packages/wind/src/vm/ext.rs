// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Extended opcodes executed behind `Opcode::Ext` (two-word encoding), tier two of the
//! dispatch: the interpreter loop takes `CheckTdz`, `IterStep` and `Yield` itself, `fast_step`
//! runs the rest of what finishes inside the running frame, and the cold family helpers below
//! run everything that allocates a root scope, calls the host or throws.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::builtins::bigint_ops;
use crate::builtins::describe::value_text;
use crate::compiler::bytecode::{DEFINE_FUNCTION_NAME, ExtOp, KnownError};
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_IS_PROTO, ObjectKind, PromiseState};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, Value};

use super::dispatch::bool_value;
use super::dispatch_cold::Pin;
use super::{
    decode_extop, exception, iter, known_error, ops, property, property_cold, sign_extend_24,
    upvalue, ExtOutcome, OpResult, Vm,
};

mod call_spread;
pub(super) use call_spread::dispatch_window;
pub(super) mod data_script;
mod define;
mod globals;
mod iteration;
pub(super) use globals::{read_global, write_global};
use iteration::{iterator_op, unpack_array_op, yield_op};
mod fast;
mod helpers;
pub(super) use helpers::{await_value, holder_array_values, set_proto, template_object};

#[path = "direct_eval.rs"]
mod direct_eval;

#[path = "global_declarations.rs"]
mod global_declarations;

#[path = "with_env.rs"]
mod with_env;

pub(super) use with_env::skip_empty_scope_step;

use define::{define_accessor_prop, define_class, define_computed_prop, define_data_prop};

pub(super) use direct_eval::{
    GlobalLookup, clear_global_identifier, is_global_object, sync_global_write,
};
pub(crate) use direct_eval::{indirect_eval, sync_global_definition};
pub(crate) use global_declarations::define_on_window;
pub use global_declarations::is_language_global;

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
    set_dest(vm, base + usize::from(index), value);
}
fn put(vm: &mut Vm, base: usize, reg: u8, value: Value) -> ExtOutcome {
    set_dest(vm, base + usize::from(reg), value);
    ExtOutcome::Continue
}
fn put_bool(vm: &mut Vm, base: usize, reg: u8, value: bool) -> ExtOutcome {
    put(vm, base, reg, bool_value(value))
}
fn top_chunk(vm: &Vm) -> Option<ChunkId> {
    vm.frames.last().map(|frame| frame.chunk())
}
fn chunk_atom(vm: &mut Vm, chunk: ChunkId, index: u16) -> Result<Atom, JsError> {
    let body = vm.chunk_body(chunk)?;
    body.atoms()
        .get(usize::from(index))
        .copied()
        .ok_or_else(|| crate::error::error(ErrorKind::InternalError, "atom index out of range"))
}
fn read_pair(vm: &Vm, base: usize, args: ExtArgs) -> (Value, Value) {
    (read_reg(vm, base, args.b0()), read_reg(vm, base, args.b1()))
}

pub(super) enum Flow {
    Outcome(ExtOutcome),
    Error(JsError),
}

impl From<JsError> for Flow {
    fn from(error: JsError) -> Self {
        Flow::Error(error)
    }
}

pub(super) type Step<T = ExtOutcome> = Result<T, Flow>;

fn unhandled<T>() -> Step<T> {
    Err(Flow::Outcome(ExtOutcome::Unhandled))
}
fn chunk_or_unhandled(vm: &Vm) -> Step<ChunkId> {
    top_chunk(vm).ok_or(Flow::Outcome(ExtOutcome::Unhandled))
}
fn atom_or_unhandled(vm: &mut Vm, index: u16) -> Step<Atom> {
    let chunk = chunk_or_unhandled(vm)?;
    Ok(chunk_atom(vm, chunk, index)?)
}
fn top_frame_or_unhandled(vm: &Vm) -> Step<crate::vm::frame::CallFrame> {
    vm.frames
        .last()
        .copied()
        .ok_or(Flow::Outcome(ExtOutcome::Unhandled))
}

/// What `exec` returns when the frames have changed, and when the loop has to end. No jump is
/// as long as either.
pub(super) const MOVED: i32 = i32::MIN;
pub(super) const UNHANDLED: i32 = i32::MAX;

/// Runs one extended instruction the interpreter loop did not take itself. Returns the distance
/// to the next instruction, or `MOVED`/`UNHANDLED`. `pin` is passed by value so nothing here
/// leaves a register address in memory.
#[inline(never)]
pub(crate) fn exec(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    pin: Pin,
    instr_pc: u32,
    header: u32,
    payload: u32,
) -> i32 {
    let op_byte = (header >> 8) as u8;
    if let Some(step) = fast::fast_step(vm, pin, op_byte, header, payload, instr_pc) {
        return step;
    }
    let args = ExtArgs {
        arg0: (header >> 16) as u16,
        payload,
    };
    let mut pc = instr_pc + 2;
    let base = vm.top_reg_base();
    let outcome = cold_step(vm, host, op_byte, args, instr_pc, &mut pc, base);
    distance(pc, instr_pc, outcome)
}

fn distance(pc: u32, instr_pc: u32, outcome: ExtOutcome) -> i32 {
    match outcome {
        ExtOutcome::Continue => pc.wrapping_sub(instr_pc) as i32,
        ExtOutcome::Pushed | ExtOutcome::Caught => MOVED,
        ExtOutcome::Unhandled => UNHANDLED,
    }
}

/// Everything `fast_step` leaves to the family helpers, with the roots and the stored `pc` that
/// they need. Loops and generators run `Yield` and `IterStep` once per value, so they stay out
/// of the family frames.
#[cold]
#[inline(never)]
fn cold_step(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op_byte: u8,
    args: ExtArgs,
    instr_pc: u32,
    pc: &mut u32,
    base: usize,
) -> ExtOutcome {
    let Some(op) = decode_extop(op_byte) else {
        return error_outcome(
            vm,
            instr_pc,
            crate::error::error(ErrorKind::InternalError, "unknown ext opcode"),
        );
    };
    if op == ExtOp::Yield {
        let source = base + usize::from(args.b0());
        if let Some(outcome) = iter::yield_plain(vm, source, args.arg0, instr_pc) {
            return outcome;
        }
        super::call::store_pc(vm, *pc);
        return yield_op(vm, host, ExtOp::Yield, args, instr_pc, base);
    }
    if op == ExtOp::Await && iter::is_async_fn_frame(vm) {
        super::call::store_pc(vm, *pc);
        return iter::await_in_async_fn(
            vm,
            host,
            base,
            args.b0(),
            args.reg0(),
            (args.payload >> 8) as u8,
            instr_pc,
        );
    }
    super::call::store_pc(vm, *pc);
    if op == ExtOp::IterStep {
        return iterator_op(vm, host, ExtOp::IterStep, args, instr_pc, pc, base);
    }
    if op == ExtOp::AsyncIterStep {
        return iter::async_iter_step_op(vm, host, args.arg0, args.payload, instr_pc);
    }
    if op == ExtOp::NewArrayWithSpread {
        return match iter::array_from_spread(vm, host, base, args.b0(), args.b1()) {
            Ok(value) => put(vm, base, args.reg0(), value),
            Err(error) => error_outcome(vm, instr_pc, error),
        };
    }
    // With a payload it makes the error itself, and the register only holds what that is about.
    if op == ExtOp::Throw
        && args.payload == 0
        && exception::throw_to_own_catch(vm, instr_pc, read_reg(vm, base, args.reg0()))
    {
        return ExtOutcome::Caught;
    }
    let base_roots = vm.enter_roots();
    let outcome = run_ext_step(vm, host, op, args, instr_pc, pc, base);
    vm.exit_roots(base_roots);
    outcome
}

/// Stays out of `exec`, which would otherwise set up this large frame even for the few
/// instructions that it handles itself.
#[inline(never)]
fn run_ext_step(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: ExtOp,
    args: ExtArgs,
    instr_pc: u32,
    pc: &mut u32,
    base: usize,
) -> ExtOutcome {
    match op {
        ExtOp::Nop
        | ExtOp::Debugger
        | ExtOp::Pow
        | ExtOp::MulMod
        | ExtOp::BitNot
        | ExtOp::Pos
        | ExtOp::TypeOf
        | ExtOp::TypeOfGlobal
        | ExtOp::Eq
        | ExtOp::NotEq
        | ExtOp::StrictNotEq
        | ExtOp::Gt
        | ExtOp::Ge
        | ExtOp::In
        | ExtOp::InstanceOf
        | ExtOp::CheckTdz
        | ExtOp::CheckObject
        | ExtOp::JmpIfNullish
        | ExtOp::JmpIfNotNullish
        | ExtOp::ToPropertyKey
        | ExtOp::ToAddPrim
        | ExtOp::ToObject
        | ExtOp::AppendLocal
        | ExtOp::SealTail => run_family(vm, instr_pc, run_ops, host, op, args, pc, base),
        ExtOp::DeleteProp
        | ExtOp::DeleteElem
        | ExtOp::DefineDataProp
        | ExtOp::DefineGetter
        | ExtOp::DefineSetter
        | ExtOp::DefineComputedProp
        | ExtOp::SetProto
        | ExtOp::CopyDataProps
        | ExtOp::GetSuperProp
        | ExtOp::GetSuperElem
        | ExtOp::SetSuperElem
        | ExtOp::GetSuperBase => run_family(vm, instr_pc, run_property, host, op, args, pc, base),
        ExtOp::SetGlobalIc
        | ExtOp::DeclareGlobalVar
        | ExtOp::DeclareGlobalLex
        | ExtOp::Throw
        | ExtOp::CallDirectEval
        | ExtOp::PushScope
        | ExtOp::FindScope
        | ExtOp::ScopeGet
        | ExtOp::ScopeSet
        | ExtOp::ScopeThis
        | ExtOp::ScopeDelete
        | ExtOp::GlobalDelete
        | ExtOp::VariableScope
        | ExtOp::GetImportMeta => run_family(vm, instr_pc, run_scope, host, op, args, pc, base),
        ExtOp::NewClosure
        | ExtOp::CloseUpvals
        | ExtOp::CreateClass
        | ExtOp::DefineClass
        | ExtOp::SetHomeObject
        | ExtOp::CreatePrivateKey
        | ExtOp::GetPrivateKey
        | ExtOp::SetPrivateKey
        | ExtOp::HasPrivateKey
        | ExtOp::DefinePrivateKey
        | ExtOp::SuperConstruct
        | ExtOp::InitFields
        | ExtOp::GetNewTarget => run_family(vm, instr_pc, run_class, host, op, args, pc, base),
        ExtOp::ForInStart
        | ExtOp::ForInNext
        | ExtOp::IterOpen
        | ExtOp::IterStep
        | ExtOp::IterSkipClose
        | ExtOp::IterStepPair
        | ExtOp::AsyncIterOpen
        | ExtOp::AsyncIterStep
        | ExtOp::UnpackArray
        | ExtOp::Yield
        | ExtOp::YieldStar
        | ExtOp::Await => run_family(vm, instr_pc, run_iter, host, op, args, pc, base),
        ExtOp::CallSpread
        | ExtOp::ConstructSpread
        | ExtOp::NewArray
        | ExtOp::NewArrayWithSpread
        | ExtOp::NewConstArray
        | ExtOp::NewRegExp
        | ExtOp::LoadConstWide
        | ExtOp::NewRegExpRegs
        | ExtOp::GetArgumentsLength
        | ExtOp::GetArgument
        | ExtOp::DynamicImport
        | ExtOp::CreateArguments
        | ExtOp::RestParams
        | ExtOp::TemplateConcat
        | ExtOp::AddJoin
        | ExtOp::GetTemplate
        | ExtOp::GetWideLocal
        | ExtOp::SetWideLocal => run_family(vm, instr_pc, run_args, host, op, args, pc, base),
    }
}

type Family = fn(&mut Vm, &mut dyn HostHooks<Vm>, ExtOp, ExtArgs, u32, &mut u32, usize) -> Step;

/// Converts a family's `Step` so `run_ext_step` keeps no droppable locals.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_family(
    vm: &mut Vm,
    instr_pc: u32,
    family: Family,
    host: &mut dyn HostHooks<Vm>,
    op: ExtOp,
    args: ExtArgs,
    pc: &mut u32,
    base: usize,
) -> ExtOutcome {
    match family(vm, host, op, args, instr_pc, pc, base) {
        Ok(outcome) => outcome,
        Err(Flow::Outcome(outcome)) => outcome,
        Err(Flow::Error(error)) => error_outcome(vm, instr_pc, error),
    }
}

/// Handles BigInt `~` outside `run_ops` so its cold locals stay out of the hot frame.
#[cold]
#[inline(never)]
fn bit_not_bigint(vm: &mut Vm, value: Value, base: usize, reg: u8) -> Step {
    let Some(id) = value.as_bigint() else {
        return Err(crate::error::error(ErrorKind::TypeError, "invalid BigInt operand").into());
    };
    let result = vm
        .heap
        .bigint(id)
        .ok_or_else(|| crate::error::error(ErrorKind::TypeError, "invalid BigInt operand"))
        .and_then(bigint_ops::checked_not)?;
    let id = vm.heap.alloc_bigint(result);
    Ok(put(vm, base, reg, Value::from_bigint(id)))
}

#[inline(never)]
#[optimize(size)]
fn run_ops(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: ExtOp,
    args: ExtArgs,
    instr_pc: u32,
    pc: &mut u32,
    base: usize,
) -> Step {
    let reg = args.reg0();
    match op {
        ExtOp::Nop | ExtOp::Debugger => Ok(ExtOutcome::Continue),
        ExtOp::Pow => {
            let (left, right) = read_pair(vm, base, args);
            let result = ops::pow_slow(vm, host, left, right, instr_pc);
            Ok(apply_result(vm, result, base, reg))
        }
        ExtOp::MulMod => {
            let a = read_reg(vm, base, args.b0());
            let b = read_reg(vm, base, args.b1());
            let m = read_reg(vm, base, args.b2());
            let result = super::bigint_fast::mul_mod(vm, host, a, b, m, args.b3() != 0, instr_pc);
            Ok(apply_result(vm, result, base, reg))
        }
        ExtOp::SealTail => {
            vm.heap.strings.seal_tail();
            Ok(ExtOutcome::Continue)
        }
        ExtOp::AppendLocal => {
            let left = read_reg(vm, base, reg);
            let right = read_reg(vm, base, args.b0());
            vm.heap.strings.seal_tail();
            let result = ops::add_slow(vm, host, left, right, instr_pc);
            Ok(apply_result(vm, result, base, reg))
        }
        ExtOp::BitNot => {
            let value = read_reg(vm, base, args.b0());
            let value = if value.is_object() {
                crate::builtins::convert::to_primitive(vm, host, value, false)?
            } else {
                value
            };
            if value.is_bigint() {
                return bit_not_bigint(vm, value, base, reg);
            }
            let int = ops::to_int32_with_host(vm, host, value)?;
            Ok(put(vm, base, reg, Value::from_i32(!int)))
        }
        ExtOp::Pos => {
            let number = ops::to_number(vm, host, read_reg(vm, base, args.b0()))?;
            Ok(put(vm, base, reg, Value::from_number(number)))
        }
        ExtOp::TypeOf => {
            let text = ops::typeof_value(vm, read_reg(vm, base, args.b0()));
            Ok(put(vm, base, reg, text))
        }
        ExtOp::TypeOfGlobal => {
            let atom = atom_or_unhandled(vm, args.atom16())?;
            let text = match direct_eval::lookup_global(vm, host, atom)? {
                GlobalLookup::Value(value) => ops::typeof_value(vm, value),
                GlobalLookup::Tdz => return Err(direct_eval::tdz_error(vm, atom).into()),
                GlobalLookup::Missing => {
                    let id = vm.heap.strings.intern_latin1(b"undefined");
                    Value::from_string(id)
                }
            };
            Ok(put(vm, base, reg, text))
        }
        ExtOp::Eq | ExtOp::NotEq => {
            let (left, right) = read_pair(vm, base, args);
            let equal = ops::loose_eq(vm, host, left, right)?;
            let result = if op == ExtOp::Eq { equal } else { !equal };
            Ok(put_bool(vm, base, reg, result))
        }
        ExtOp::StrictNotEq => {
            let (left, right) = read_pair(vm, base, args);
            let equal = ops::strict_eq_checked(vm, left, right)?;
            Ok(put_bool(vm, base, reg, !equal))
        }
        ExtOp::Gt | ExtOp::Ge => {
            let (left, right) = read_pair(vm, base, args);
            let result = if op == ExtOp::Gt {
                ops::gt_slow(vm, host, left, right, instr_pc)
            } else {
                ops::ge_slow(vm, host, left, right, instr_pc)
            };
            Ok(apply_result(vm, result, base, reg))
        }
        ExtOp::In => {
            let (key, target) = read_pair(vm, base, args);
            let Some(id) = target.as_object() else {
                let message = format!(
                    "Cannot use 'in' operator to search for '{}' in {}",
                    value_text(vm, key),
                    value_text(vm, target)
                );
                return Err(property::type_error(&message).into());
            };
            if let Some(found) = super::keyed::has(vm, id, key) {
                return Ok(put_bool(vm, base, reg, found));
            }
            if vm.heap.kind_of(id) == ObjectKind::Proxy {
                vm.safe_point(host);
                if let Some(result) = super::call::enter_has(vm, target, key, instr_pc) {
                    return Ok(apply_result(vm, result, base, reg));
                }
            }
            let result = vm.with_root(target, |vm| {
                let atom = ops::value_to_atom(vm, host, key)?;
                property_cold::has_property_full(vm, host, target, atom)
            })?;
            Ok(put_bool(vm, base, reg, result))
        }
        ExtOp::InstanceOf => {
            let (left, right) = read_pair(vm, base, args);
            let result = ops::instance_of(vm, host, left, right)?;
            Ok(put_bool(vm, base, reg, result))
        }
        ExtOp::CheckTdz => {
            if read_reg(vm, base, reg).is_empty() {
                return Err(known_error::uninitialized(vm, instr_pc).into());
            }
            Ok(ExtOutcome::Continue)
        }
        ExtOp::CheckObject => {
            let value = read_reg(vm, base, reg);
            if value.is_object() {
                return Ok(ExtOutcome::Continue);
            }
            Err(known_error::not_an_object(vm, value, args.payload).into())
        }
        ExtOp::JmpIfNullish | ExtOp::JmpIfNotNullish => {
            let value = read_reg(vm, base, reg);
            let take = if op == ExtOp::JmpIfNullish {
                value.is_nullish()
            } else {
                !value.is_nullish()
            };
            if take {
                let delta = sign_extend_24(args.payload);
                *pc = (i64::from(instr_pc) + 2 + delta) as u32;
            }
            Ok(ExtOutcome::Continue)
        }
        ExtOp::ToPropertyKey => {
            let value = read_reg(vm, base, args.b0());
            let key = if args.b1() != 0 {
                ops::to_string_value_with_host(vm, host, value)?
            } else {
                ops::to_property_key(vm, host, value)?
            };
            Ok(put(vm, base, reg, key))
        }
        ExtOp::ToAddPrim => {
            let value = read_reg(vm, base, args.b0());
            let text = ops::to_add_string(vm, host, value)?;
            Ok(put(vm, base, reg, text))
        }
        ExtOp::ToObject => {
            let value = read_reg(vm, base, args.b0());
            let object = with_env::to_object(vm, host, value)?;
            Ok(put(vm, base, reg, object))
        }
        _ => unhandled(),
    }
}

#[inline(never)]
#[optimize(size)]
fn run_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: ExtOp,
    args: ExtArgs,
    _instr_pc: u32,
    _pc: &mut u32,
    base: usize,
) -> Step {
    let reg = args.reg0();
    match op {
        ExtOp::DeleteProp => {
            let atom = atom_or_unhandled(vm, (args.payload >> 8) as u16)?;
            let target = read_reg(vm, base, args.b0());
            let global = is_global_object(vm, target);
            let deleted = if super::keyed::delete_named(vm, target, atom) {
                true
            } else {
                property::delete_property(vm, host, target, atom)?
            };
            Ok(delete_result(vm, deleted, global, atom, base, reg))
        }
        ExtOp::DeleteElem => {
            let target = read_reg(vm, base, args.b0());
            let key = read_reg(vm, base, args.b1());
            if is_global_object(vm, target) {
                let atom = ops::value_to_atom(vm, host, key)?;
                let deleted = property::delete_property(vm, host, target, atom)?;
                return Ok(delete_result(vm, deleted, true, atom, base, reg));
            }
            let deleted = property::delete_index(vm, host, target, key)?;
            Ok(put_bool(vm, base, reg, deleted))
        }
        ExtOp::DefineDataProp => define_data_prop(vm, host, base, args),
        ExtOp::DefineGetter => define_accessor_prop(vm, base, args, true),
        ExtOp::DefineSetter => define_accessor_prop(vm, base, args, false),
        ExtOp::DefineComputedProp => define_computed_prop(vm, host, base, args),
        ExtOp::SetProto => {
            let target = read_reg(vm, base, args.b0());
            let proto = read_reg(vm, base, args.b1());
            let result = set_proto(vm, target, proto)?;
            Ok(put_bool(vm, base, reg, result))
        }
        ExtOp::CopyDataProps => {
            let mode = (args.arg0 >> 8) as u8;
            let source = read_reg(vm, base, args.b0());
            let excluded = (args.b1() != 0).then(|| read_reg(vm, base, args.b1()));
            if mode != 0 {
                let class = crate::heap::SlabClass::from_u8(mode - 1)
                    .unwrap_or(crate::heap::SlabClass::Class2);
                let roots = vm.enter_roots();
                vm.root_temp(source);
                let new_obj =
                    Value::from_object(vm.alloc_ordinary_empty(class, vm.intrinsics.object_proto));
                vm.root_temp(new_obj);
                let res = property::copy_data_properties(vm, host, new_obj, source, excluded);
                vm.exit_roots(roots);
                res?;
                write_reg(vm, base, reg, new_obj);
                return Ok(ExtOutcome::Continue);
            }
            let dest = read_reg(vm, base, reg);
            property::copy_data_properties(vm, host, dest, source, excluded)?;
            Ok(ExtOutcome::Continue)
        }
        ExtOp::GetSuperProp | ExtOp::GetSuperElem | ExtOp::SetSuperElem => {
            let result = if op == ExtOp::GetSuperProp {
                let chunk = chunk_or_unhandled(vm)?;
                let recv = read_reg(vm, base, args.b0());
                let key = chunk_atom(vm, chunk, (args.payload >> 8) as u16)?;
                super::reflect_api::super_named(vm, host, recv, key)?
            } else {
                let target = read_reg(vm, base, args.b0());
                let key = base + usize::from(args.b1());
                let recv = read_reg(vm, base, args.b2());
                let value = (op == ExtOp::SetSuperElem).then(|| read_reg(vm, base, reg));
                super::reflect_api::super_element(vm, host, target, key, recv, value)?
            };
            if op == ExtOp::SetSuperElem {
                return Ok(ExtOutcome::Continue);
            }
            Ok(put(vm, base, reg, result))
        }
        ExtOp::GetSuperBase => Ok(put(vm, base, reg, upvalue::super_base(vm))),
        _ => unhandled(),
    }
}

#[inline(never)]
#[optimize(size)]
fn run_scope(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: ExtOp,
    args: ExtArgs,
    instr_pc: u32,
    pc: &mut u32,
    base: usize,
) -> Step {
    let reg = args.reg0();
    match op {
        ExtOp::SetGlobalIc => {
            let result = write_global(vm, host, reg, args.atom16(), instr_pc);
            Ok(from_op_result(result))
        }
        ExtOp::DeclareGlobalVar | ExtOp::DeclareGlobalLex => {
            let chunk = chunk_or_unhandled(vm)?;
            let atom = chunk_atom(vm, chunk, args.atom16())?;
            let declared = global_declarations::check_script(vm, host, chunk, instr_pc as usize)
                .and_then(|()| {
                    if op == ExtOp::DeclareGlobalLex {
                        direct_eval::declare_global_lexical(vm, atom, args.arg0 == 1);
                        Ok(())
                    } else {
                        direct_eval::declare_global_var(vm, host, atom, args.arg0 == 1)
                    }
                });
            // A lexical declaration can take over a name that was a property until then.
            vm.forget_place(atom);
            declared?;
            Ok(ExtOutcome::Continue)
        }
        ExtOp::Throw => {
            let value = read_reg(vm, base, reg);
            if let Some(known) = KnownError::from_payload(args.payload) {
                let error = known_error::known_error(vm, instr_pc, known, value, args.payload);
                return Err(error.into());
            }
            Ok(from_op_result(exception::throw_from_finally(
                vm, instr_pc, value,
            )))
        }
        ExtOp::CallDirectEval => direct_eval::direct_eval(vm, host, base, args, instr_pc),
        ExtOp::PushScope
        | ExtOp::FindScope
        | ExtOp::ScopeGet
        | ExtOp::ScopeSet
        | ExtOp::ScopeThis
        | ExtOp::ScopeDelete
        | ExtOp::GlobalDelete
        | ExtOp::VariableScope => with_env::scope_op(vm, host, base, op, args, instr_pc, pc),
        ExtOp::GetImportMeta => {
            let error =
                crate::error::error(ErrorKind::InternalError, "import.meta is not supported yet");
            Err(error.into())
        }
        _ => unhandled(),
    }
}

#[inline(never)]
#[optimize(size)]
fn run_class(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: ExtOp,
    args: ExtArgs,
    instr_pc: u32,
    _pc: &mut u32,
    base: usize,
) -> Step {
    let reg = args.reg0();
    match op {
        ExtOp::NewClosure => {
            let frame_index = vm.frames.len().saturating_sub(1);
            let object = upvalue::create_closure(vm, frame_index, usize::from(args.atom16()))?;
            with_env::capture_closure_env(vm, base, args.payload, object);
            Ok(put(vm, base, reg, Value::from_object(object)))
        }
        ExtOp::CloseUpvals => {
            let frame = top_frame_or_unhandled(vm)?;
            upvalue::close_scope_upvalues(vm, frame.reg_base(), reg, args.payload);
            Ok(ExtOutcome::Continue)
        }
        ExtOp::CreateClass => {
            let heritage = (args.payload >> 16) as u16;
            super::call::create_class(vm, host, base, reg, args.atom16(), heritage, instr_pc)?;
            Ok(ExtOutcome::Continue)
        }
        ExtOp::DefineClass => {
            let heritage = (args.payload >> 16) as u16;
            define_class(vm, host, base, reg, args.atom16(), heritage)?;
            Ok(ExtOutcome::Continue)
        }
        ExtOp::SetHomeObject => {
            let home = read_reg(vm, base, args.b0());
            upvalue::set_closure_home(vm, read_reg(vm, base, reg), home);
            Ok(ExtOutcome::Continue)
        }
        ExtOp::CreatePrivateKey
        | ExtOp::GetPrivateKey
        | ExtOp::SetPrivateKey
        | ExtOp::HasPrivateKey
        | ExtOp::DefinePrivateKey => {
            super::private_ops::exec(vm, host, op, args.arg0, args.payload, instr_pc, base)
        }
        ExtOp::SuperConstruct => {
            let frame = top_frame_or_unhandled(vm)?;
            let values = if args.b2() == 1 {
                let holder = read_reg(vm, base, args.b0());
                holder_array_values(vm, holder)
            } else {
                iter::collect_window_values(vm, base, args.b0(), args.b1())
            };
            let new_target = read_reg(vm, base, args.b3());
            let captured = super::super_construct::Captured::new(args.arg0 >> 8, new_target);
            let value = super::super_construct::super_construct(
                vm,
                host,
                frame.closure(),
                &values,
                captured,
            )?;
            Ok(put(vm, base, reg, value))
        }
        ExtOp::InitFields => Ok(super::super_construct::init_fields(vm, host, instr_pc)),
        ExtOp::GetNewTarget => {
            let value = vm
                .frames
                .last()
                .copied()
                .map_or(Value::UNDEFINED, |frame| vm.new_target_of(&frame));
            Ok(put(vm, base, reg, value))
        }
        _ => unhandled(),
    }
}

#[inline(never)]
#[optimize(size)]
fn run_iter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: ExtOp,
    args: ExtArgs,
    instr_pc: u32,
    pc: &mut u32,
    base: usize,
) -> Step {
    let reg = args.reg0();
    match op {
        ExtOp::ForInStart => {
            let source = read_reg(vm, base, args.b0());
            iter::for_in_start_register(vm, host, source, base + usize::from(reg), instr_pc)?;
            Ok(ExtOutcome::Continue)
        }
        ExtOp::ForInNext => {
            let site = iter::IterSite {
                base,
                val_reg: reg,
                iter_reg: (args.arg0 >> 8) as u8,
                payload: args.payload,
                instr_pc,
            };
            iter::for_in_next_register(vm, host, site, pc)?;
            Ok(ExtOutcome::Continue)
        }
        ExtOp::IterOpen | ExtOp::IterStep | ExtOp::IterSkipClose | ExtOp::IterStepPair => {
            Ok(iterator_op(vm, host, op, args, instr_pc, pc, base))
        }
        ExtOp::AsyncIterOpen | ExtOp::AsyncIterStep => Ok(ExtOutcome::Continue),
        ExtOp::UnpackArray => Ok(unpack_array_op(vm, host, args, instr_pc, pc, base)),
        ExtOp::Yield | ExtOp::YieldStar | ExtOp::Await => {
            Ok(yield_op(vm, host, op, args, instr_pc, base))
        }
        _ => unhandled(),
    }
}

#[inline(never)]
#[optimize(size)]
fn run_args(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: ExtOp,
    args: ExtArgs,
    instr_pc: u32,
    _pc: &mut u32,
    base: usize,
) -> Step {
    let reg = args.reg0();
    match op {
        ExtOp::CallSpread => call_spread::call_spread(vm, host, base, args, false, instr_pc),
        ExtOp::ConstructSpread => call_spread::call_spread(vm, host, base, args, true, instr_pc),
        ExtOp::NewArray | ExtOp::NewArrayWithSpread => {
            let count = (args.payload >> 8) as u8;
            let value = if op == ExtOp::NewArrayWithSpread {
                iter::array_from_spread(vm, host, base, args.b0(), count)?
            } else {
                iter::array_from_window(vm, base, args.b0(), count)
            };
            Ok(put(vm, base, reg, value))
        }
        ExtOp::NewConstArray => {
            let chunk = chunk_or_unhandled(vm)?;
            let value = iter::array_from_const(vm, chunk, args.payload as usize)?;
            Ok(put(vm, base, reg, value))
        }
        ExtOp::NewRegExp => {
            let chunk = chunk_or_unhandled(vm)?;
            Ok(super::wide_ops::new_regexp_cold(
                vm,
                host,
                chunk,
                base,
                args.arg0,
                args.payload,
                instr_pc,
            )?)
        }
        ExtOp::LoadConstWide | ExtOp::NewRegExpRegs => {
            if op == ExtOp::LoadConstWide {
                super::wide_ops::load_const(vm, base, args.arg0, args.payload)?;
            } else {
                super::wide_ops::new_regexp_regs(vm, base, args.arg0, args.payload)?;
            }
            Ok(ExtOutcome::Continue)
        }
        ExtOp::GetArgumentsLength => {
            let result =
                super::arguments::get_length(vm, host, base, args.arg0, args.payload, instr_pc);
            Ok(apply_result(vm, result, base, reg))
        }
        ExtOp::GetArgument => {
            let list_reg = (args.arg0 >> 8) as u8;
            let result =
                super::arguments::get_element(vm, host, base, list_reg, args.payload, instr_pc);
            Ok(apply_result(vm, result, base, reg))
        }
        ExtOp::DynamicImport => {
            let spec = read_reg(vm, base, args.b0());
            let opts = if args.b1() > 1 {
                read_reg(vm, base, args.b0().saturating_add(1))
            } else {
                Value::UNDEFINED
            };
            let referrer = vm.active_source_url().map(String::from);
            let object = host.host_import_dynamic(vm, spec, referrer.as_deref(), opts)?;
            Ok(put(vm, base, reg, Value::from_object(object)))
        }
        ExtOp::CreateArguments => {
            let frame = top_frame_or_unhandled(vm)?;
            let value = super::arguments::create(vm, host, base, frame, args.payload)?;
            Ok(put(vm, base, reg, value))
        }
        ExtOp::RestParams => {
            let frame = top_frame_or_unhandled(vm)?;
            let argc = usize::from(frame.argc());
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
            Ok(put(vm, base, reg, value))
        }
        ExtOp::TemplateConcat => {
            let value = iter::template_concat_window(vm, host, base, args.b0(), args.b1())?;
            Ok(put(vm, base, reg, value))
        }
        ExtOp::AddJoin => {
            let value = iter::add_join_window(vm, host, base, args.b0(), args.b1())?;
            Ok(put(vm, base, reg, value))
        }
        ExtOp::GetTemplate => {
            let chunk = chunk_or_unhandled(vm)?;
            let first = ((args.payload & 0xFFFF) | (u32::from(args.arg0 >> 8) << 16)) as usize;
            let count = (args.payload >> 16) as usize;
            vm.load_chunk(chunk)?;
            let cached = vm
                .chunks
                .get(chunk)
                .and_then(|e| e.as_resident())
                .and_then(|b| b.consts.get(first))
                .copied()
                .unwrap_or(Value::UNDEFINED);
            if cached.as_object().is_some() {
                return Ok(put(vm, base, reg, cached));
            }
            let roots = vm.enter_roots();
            let built = template_object(vm, chunk, first, count);
            vm.exit_roots(roots);
            let id = built?;
            let value = Value::from_object(id);
            if let Some(body) = vm.chunks.get_mut(chunk).and_then(|e| e.as_verified_mut()) {
                body.cache_template_const(first, value);
            }
            vm.chunks.renew_constants(chunk);
            Ok(put(vm, base, reg, value))
        }
        ExtOp::GetWideLocal => {
            let slot = base + args.payload as usize;
            let value = vm.regs.get(slot).copied().unwrap_or(Value::UNDEFINED);
            Ok(put(vm, base, reg, value))
        }
        ExtOp::SetWideLocal => {
            let value = read_reg(vm, base, reg);
            if let Some(slot) = vm.regs.get_mut(base + args.payload as usize) {
                *slot = value;
            }
            Ok(ExtOutcome::Continue)
        }
        _ => unhandled(),
    }
}

fn delete_result(
    vm: &mut Vm,
    deleted: bool,
    global: bool,
    atom: Atom,
    base: usize,
    reg: u8,
) -> ExtOutcome {
    if deleted && global {
        clear_global_identifier(vm, atom);
    }
    put_bool(vm, base, reg, deleted)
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
