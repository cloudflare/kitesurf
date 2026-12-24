// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cold extended opcodes executed behind `Opcode::Ext` (two-word encoding).

use crate::atom::Atom;
use crate::builtins::bigint_ops;
use crate::builtins::describe::value_text;
use crate::compiler::bytecode::{DEFINE_FUNCTION_NAME, ExtOp, KnownError, SPREAD_REST_MODE};
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_IS_PROTO, ObjectKind, PromiseState};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, Value};

use super::dispatch::bool_value;
use super::{
    decode_extop, exception, iter, known_error, ops, property, property_cold, sign_extend_24,
    upvalue, ExtOutcome, OpResult, Vm,
};

mod call_spread;
pub(super) mod data_script;
mod define;
mod globals;
mod iteration;
pub(super) use globals::{read_global, write_global};
use iteration::{iterator_op, yield_op};
mod helpers;
pub(crate) use helpers::exec_ext;
pub(super) use helpers::{
    await_value, holder_array_values, not_defined_error, object_or_type_error, set_proto,
    template_object,
};

#[path = "direct_eval.rs"]
mod direct_eval;

#[path = "global_declarations.rs"]
mod global_declarations;

#[path = "with_env.rs"]
mod with_env;

pub(super) use with_env::skip_empty_scope_step;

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

#[derive(Clone, Copy)]
struct Ctx {
    op: ExtOp,
    args: ExtArgs,
    instr_pc: u32,
    base: usize,
    reg: u8,
}
#[optimize(size)]
pub(super) fn error_outcome(vm: &mut Vm, instr_pc: u32, error: JsError) -> ExtOutcome {
    match exception::raise_error(vm, instr_pc, error) {
        OpResult::Caught => ExtOutcome::Caught,
        _ => ExtOutcome::Unhandled,
    }
}
#[optimize(size)]
fn from_op_result(result: OpResult) -> ExtOutcome {
    match result {
        OpResult::Value(_) => ExtOutcome::Continue,
        OpResult::Caught => ExtOutcome::Caught,
        OpResult::Unhandled => ExtOutcome::Unhandled,
    }
}
#[optimize(size)]
pub(super) fn write_reg(vm: &mut Vm, base: usize, index: u8, value: Value) {
    set_dest(vm, base + usize::from(index), value);
}
#[inline]
pub(super) fn set_dest(vm: &mut Vm, dest: usize, value: Value) {
    if let Some(slot) = vm.regs.get_mut(dest) {
        *slot = value;
    }
}
#[inline]
pub(super) fn read_reg(vm: &Vm, base: usize, index: u8) -> Value {
    vm.regs
        .get(base + usize::from(index))
        .copied()
        .unwrap_or(Value::UNDEFINED)
}
#[inline]
fn put(vm: &mut Vm, base: usize, reg: u8, value: Value) -> ExtOutcome {
    set_dest(vm, base + usize::from(reg), value);
    ExtOutcome::Continue
}
#[optimize(size)]
fn put_bool(vm: &mut Vm, base: usize, reg: u8, value: bool) -> ExtOutcome {
    put(vm, base, reg, bool_value(value))
}
#[optimize(size)]
fn top_chunk(vm: &Vm) -> Option<ChunkId> {
    vm.frames.last().map(|frame| frame.chunk)
}
#[optimize(size)]
fn chunk_atom(vm: &mut Vm, chunk: ChunkId, index: u16) -> Result<Atom, JsError> {
    let body = vm.chunk_body(chunk)?;
    body.atoms
        .get(usize::from(index))
        .copied()
        .ok_or_else(|| crate::error::error(ErrorKind::InternalError, "atom index out of range"))
}
#[optimize(size)]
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

#[optimize(size)]
fn unhandled<T>() -> Step<T> {
    Err(Flow::Outcome(ExtOutcome::Unhandled))
}
#[optimize(size)]
fn chunk_or_unhandled(vm: &Vm) -> Step<ChunkId> {
    top_chunk(vm).ok_or(Flow::Outcome(ExtOutcome::Unhandled))
}
#[optimize(size)]
fn atom_or_unhandled(vm: &mut Vm, index: u16) -> Step<Atom> {
    let chunk = chunk_or_unhandled(vm)?;
    Ok(chunk_atom(vm, chunk, index)?)
}

/// What `exec_ext` returns when the frames have changed, and when the loop has to end. No jump is
/// as long as either.
pub(super) const MOVED: i32 = i32::MIN;
pub(super) const UNHANDLED: i32 = i32::MAX;

#[inline(always)]
#[rustfmt::skip]
fn step_ext(
    vm: &mut Vm, host: &mut dyn HostHooks<Vm>, instr_pc: u32,
    pc: &mut u32, header: u32, payload: u32,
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
            crate::error::error(ErrorKind::InternalError, "unknown ext opcode"),
        );
    };
    let base_roots = vm.enter_roots();
    let outcome = run_ext_step(vm, host, op, args, instr_pc, pc, base);
    vm.exit_roots(base_roots);
    outcome
}

/// Stays out of `exec_ext`, which would otherwise set up this large frame even for the few
/// instructions that it handles itself.
#[inline(never)]
#[optimize(size)]
#[rustfmt::skip]
fn run_ext_step(
    vm: &mut Vm, host: &mut dyn HostHooks<Vm>, op: ExtOp, args: ExtArgs,
    instr_pc: u32, pc: &mut u32, base: usize,
) -> ExtOutcome {
    let family = match op {
        ExtOp::Nop | ExtOp::Debugger | ExtOp::Pow | ExtOp::BitNot | ExtOp::Pos | ExtOp::TypeOf
        | ExtOp::TypeOfGlobal | ExtOp::Eq | ExtOp::NotEq | ExtOp::StrictNotEq | ExtOp::Gt
        | ExtOp::Ge | ExtOp::In | ExtOp::InstanceOf | ExtOp::CheckTdz | ExtOp::CheckObject
        | ExtOp::JmpIfNullish | ExtOp::JmpIfNotNullish | ExtOp::ToPropertyKey
        | ExtOp::ToAddPrim | ExtOp::ToObject => run_ops,
        ExtOp::DeleteProp | ExtOp::DeleteElem | ExtOp::DefineDataProp | ExtOp::DefineGetter
        | ExtOp::DefineSetter | ExtOp::DefineComputedProp | ExtOp::SetProto
        | ExtOp::CopyDataProps | ExtOp::GetSuperProp | ExtOp::GetSuperElem
        | ExtOp::SetSuperElem | ExtOp::GetSuperBase => run_property,
        ExtOp::SetGlobalIc | ExtOp::DeclareGlobalVar | ExtOp::DeclareGlobalLex
        | ExtOp::Throw | ExtOp::CallDirectEval | ExtOp::PushScope | ExtOp::FindScope
        | ExtOp::ScopeGet | ExtOp::ScopeSet | ExtOp::ScopeThis | ExtOp::ScopeDelete
        | ExtOp::GlobalDelete | ExtOp::VariableScope | ExtOp::GetImportMeta => run_scope,
        ExtOp::NewClosure | ExtOp::CloseUpvals | ExtOp::CreateClass | ExtOp::SetHomeObject
        | ExtOp::CreatePrivateKey | ExtOp::GetPrivateKey | ExtOp::SetPrivateKey
        | ExtOp::HasPrivateKey | ExtOp::DefinePrivateKey | ExtOp::SuperConstruct
        | ExtOp::InitFields | ExtOp::GetNewTarget => run_class,
        ExtOp::GetIter | ExtOp::ForInStart | ExtOp::IterNext | ExtOp::ForInNext
        | ExtOp::IterOpen | ExtOp::IterStep | ExtOp::IterSkipClose | ExtOp::IterStepPair
        | ExtOp::IterClose | ExtOp::Yield | ExtOp::YieldStar | ExtOp::Await => run_iter,
        ExtOp::CallSpread | ExtOp::ConstructSpread | ExtOp::NewArray
        | ExtOp::NewArrayWithSpread | ExtOp::NewRegExp | ExtOp::LoadConstWide
        | ExtOp::NewRegExpRegs | ExtOp::GetArgumentsLength | ExtOp::GetArgument
        | ExtOp::DynamicImport | ExtOp::CreateArguments | ExtOp::RestParams
        | ExtOp::TemplateConcat | ExtOp::AddJoin | ExtOp::GetTemplate | ExtOp::GetWideLocal
        | ExtOp::SetWideLocal => run_args,
    };
    let ctx = Ctx { op, args, instr_pc, base, reg: args.reg0() };
    run_family(vm, family, host, ctx, pc)
}

type Family = fn(&mut Vm, &mut dyn HostHooks<Vm>, Ctx, &mut u32) -> Step;

/// Converts a family's `Step` so `run_ext_step` keeps no droppable locals.
#[inline(never)]
#[optimize(size)]
#[rustfmt::skip]
fn run_family(
    vm: &mut Vm, family: Family, host: &mut dyn HostHooks<Vm>,
    ctx: Ctx, pc: &mut u32,
) -> ExtOutcome {
    match family(vm, host, ctx, pc) {
        Ok(outcome) => outcome,
        Err(Flow::Outcome(outcome)) => outcome,
        Err(Flow::Error(error)) => error_outcome(vm, ctx.instr_pc, error),
    }
}

#[inline(never)]
#[optimize(size)]
fn run_ops(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctx: Ctx, pc: &mut u32) -> Step {
    let (op, args, instr_pc, base, reg) = (ctx.op, ctx.args, ctx.instr_pc, ctx.base, ctx.reg);
    match op {
        ExtOp::Nop | ExtOp::Debugger => Ok(ExtOutcome::Continue),
        ExtOp::Pow => {
            let (left, right) = read_pair(vm, base, args);
            let result = ops::pow_slow(vm, host, left, right, instr_pc);
            Ok(apply_result(vm, result, base, reg))
        }
        ExtOp::BitNot => bit_not_op(vm, host, ctx),
        ExtOp::Pos => {
            let number = ops::to_number(vm, host, read_reg(vm, base, args.b0()))?;
            Ok(put(vm, base, reg, Value::from_number(number)))
        }
        ExtOp::TypeOf => {
            let text = ops::typeof_value(vm, read_reg(vm, base, args.b0()));
            Ok(put(vm, base, reg, text))
        }
        ExtOp::TypeOfGlobal => typeof_global_op(vm, host, ctx),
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
        ExtOp::In => in_op(vm, host, ctx),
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
fn bit_not_op(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctx: Ctx) -> Step {
    let (args, base, reg) = (ctx.args, ctx.base, ctx.reg);
    let value = read_reg(vm, base, args.b0());
    let value = if value.is_object() {
        crate::builtins::convert::to_primitive(vm, host, value, false)?
    } else {
        value
    };
    if let Some(id) = value.as_bigint() {
        let Some(result) = vm.heap.bigint(id).map(bigint_ops::not) else {
            return Err(crate::error::error(ErrorKind::TypeError, "invalid BigInt operand").into());
        };
        let id = vm.heap.alloc_bigint(result);
        return Ok(put(vm, base, reg, Value::from_bigint(id)));
    }
    let int = ops::to_int32_with_host(vm, host, value)?;
    Ok(put(vm, base, reg, Value::from_i32(!int)))
}

#[inline(never)]
#[optimize(size)]
fn typeof_global_op(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctx: Ctx) -> Step {
    let (args, base, reg) = (ctx.args, ctx.base, ctx.reg);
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

#[inline(never)]
#[optimize(size)]
fn in_op(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctx: Ctx) -> Step {
    let (args, instr_pc, base, reg) = (ctx.args, ctx.instr_pc, ctx.base, ctx.reg);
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

#[inline(never)]
#[optimize(size)]
fn run_property(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctx: Ctx, _pc: &mut u32) -> Step {
    let (op, args, instr_pc, base, reg) = (ctx.op, ctx.args, ctx.instr_pc, ctx.base, ctx.reg);
    match op {
        ExtOp::DeleteProp => delete_prop_op(vm, host, ctx),
        ExtOp::DeleteElem => delete_elem_op(vm, host, ctx),
        ExtOp::DefineDataProp => define_data_prop(vm, host, base, args),
        ExtOp::DefineGetter => define_accessor_prop(vm, base, args, true),
        ExtOp::DefineSetter => define_accessor_prop(vm, base, args, false),
        ExtOp::DefineComputedProp => define_computed_prop(vm, host, base, args),
        ExtOp::SetProto => {
            let target = read_reg(vm, base, args.b0());
            let proto = read_reg(vm, base, args.b1());
            let result = set_proto(vm, target, proto, instr_pc)?;
            Ok(put_bool(vm, base, reg, result))
        }
        ExtOp::CopyDataProps => {
            let dest = read_reg(vm, base, reg);
            let source = read_reg(vm, base, args.b0());
            let excluded = (args.b1() != 0).then(|| read_reg(vm, base, args.b1()));
            property::copy_data_properties(vm, host, dest, source, excluded)?;
            Ok(ExtOutcome::Continue)
        }
        ExtOp::GetSuperProp | ExtOp::GetSuperElem | ExtOp::SetSuperElem => {
            super_prop_op(vm, host, ctx)
        }
        ExtOp::GetSuperBase => Ok(put(vm, base, reg, upvalue::super_base(vm))),
        _ => unhandled(),
    }
}

#[inline(never)]
#[optimize(size)]
fn delete_prop_op(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctx: Ctx) -> Step {
    let (args, base, reg) = (ctx.args, ctx.base, ctx.reg);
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

#[inline(never)]
#[optimize(size)]
fn delete_elem_op(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctx: Ctx) -> Step {
    let (args, base, reg) = (ctx.args, ctx.base, ctx.reg);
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

#[inline(never)]
#[optimize(size)]
fn super_prop_op(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctx: Ctx) -> Step {
    let (op, args, base, reg) = (ctx.op, ctx.args, ctx.base, ctx.reg);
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

#[inline(never)]
#[optimize(size)]
fn run_scope(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctx: Ctx, pc: &mut u32) -> Step {
    let (op, args, instr_pc, base, reg) = (ctx.op, ctx.args, ctx.instr_pc, ctx.base, ctx.reg);
    match op {
        ExtOp::SetGlobalIc => Ok(from_op_result(write_global(
            vm,
            host,
            reg,
            args.atom16(),
            instr_pc,
        ))),
        ExtOp::DeclareGlobalVar | ExtOp::DeclareGlobalLex => declare_global_op(vm, host, ctx),
        ExtOp::Throw => throw_op(vm, base, reg, args, instr_pc),
        ExtOp::CallDirectEval => direct_eval_step(vm, host, ctx),
        ExtOp::PushScope
        | ExtOp::FindScope
        | ExtOp::ScopeGet
        | ExtOp::ScopeSet
        | ExtOp::ScopeThis
        | ExtOp::ScopeDelete
        | ExtOp::GlobalDelete
        | ExtOp::VariableScope => scope_op_step(vm, host, ctx, pc),
        ExtOp::GetImportMeta => Err(crate::error::error(
            ErrorKind::InternalError,
            "import.meta is not supported yet",
        )
        .into()),
        _ => unhandled(),
    }
}

#[inline(never)]
#[optimize(size)]
fn declare_global_op(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctx: Ctx) -> Step {
    let (op, args, instr_pc) = (ctx.op, ctx.args, ctx.instr_pc);
    let chunk = chunk_or_unhandled(vm)?;
    let atom = chunk_atom(vm, chunk, args.atom16())?;
    let declared =
        global_declarations::check_script(vm, host, chunk, instr_pc as usize).and_then(|()| {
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

#[inline(never)]
#[optimize(size)]
fn throw_op(vm: &mut Vm, base: usize, reg: u8, args: ExtArgs, instr_pc: u32) -> Step {
    let value = read_reg(vm, base, reg);
    if let Some(known) = KnownError::from_payload(args.payload) {
        let error = known_error::known_error(vm, instr_pc, known, value, args.payload);
        return Err(error.into());
    }
    Ok(from_op_result(exception::throw_from_finally(
        vm, instr_pc, value,
    )))
}

#[inline(never)]
#[optimize(size)]
fn direct_eval_step(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctx: Ctx) -> Step {
    direct_eval::direct_eval(vm, host, ctx.base, ctx.args, ctx.instr_pc)
}

#[inline(never)]
#[optimize(size)]
fn scope_op_step(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctx: Ctx, pc: &mut u32) -> Step {
    with_env::scope_op(vm, host, ctx.base, ctx.op, ctx.args, ctx.instr_pc, pc)
}

#[inline(never)]
#[optimize(size)]
fn run_class(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctx: Ctx, _pc: &mut u32) -> Step {
    let (op, args, instr_pc, base, reg) = (ctx.op, ctx.args, ctx.instr_pc, ctx.base, ctx.reg);
    match op {
        ExtOp::NewClosure => {
            let frame_index = vm.frames.len().saturating_sub(1);
            let object = upvalue::create_closure(vm, frame_index, usize::from(args.atom16()))?;
            with_env::capture_closure_env(vm, base, args.payload, object);
            Ok(put(vm, base, reg, Value::from_object(object)))
        }
        ExtOp::CloseUpvals => {
            let Some(frame) = vm.frames.last().copied() else {
                return unhandled();
            };
            upvalue::close_scope_upvalues(vm, frame.reg_base, reg, args.payload);
            Ok(ExtOutcome::Continue)
        }
        ExtOp::CreateClass => {
            let heritage = (args.payload >> 16) as u16;
            super::call::create_class(vm, host, base, reg, args.atom16(), heritage, instr_pc)?;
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
        ExtOp::SuperConstruct => super_construct_op(vm, host, ctx),
        ExtOp::InitFields => Ok(super::super_construct::init_fields(vm, host, instr_pc)),
        ExtOp::GetNewTarget => {
            let value = vm
                .frames
                .last()
                .copied()
                .map_or(Value::UNDEFINED, |frame| vm.new_target_of(frame));
            Ok(put(vm, base, reg, value))
        }
        _ => unhandled(),
    }
}

#[inline(never)]
#[optimize(size)]
fn super_construct_op(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctx: Ctx) -> Step {
    let (args, base, reg) = (ctx.args, ctx.base, ctx.reg);
    let Some(frame) = vm.frames.last().copied() else {
        return unhandled();
    };
    let values = if args.b2() == 1 {
        let holder = read_reg(vm, base, args.b0());
        holder_array_values(vm, holder)
    } else {
        iter::collect_window_values(vm, base, args.b0(), args.b1())
    };
    let new_target = read_reg(vm, base, args.b3());
    let captured = super::super_construct::Captured::new(args.arg0 >> 8, new_target);
    let value =
        super::super_construct::super_construct(vm, host, frame.closure, &values, captured)?;
    Ok(put(vm, base, reg, value))
}

#[inline(never)]
#[optimize(size)]
fn run_iter(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctx: Ctx, pc: &mut u32) -> Step {
    let (op, args, instr_pc, base, reg) = (ctx.op, ctx.args, ctx.instr_pc, ctx.base, ctx.reg);
    match op {
        ExtOp::GetIter | ExtOp::ForInStart => {
            let source = read_reg(vm, base, args.b0());
            let token = if op == ExtOp::GetIter {
                iter::get_iter(vm, host, source, instr_pc)?
            } else {
                iter::for_in_start(vm, host, source, instr_pc)?
            };
            Ok(put(vm, base, reg, token))
        }
        ExtOp::IterNext | ExtOp::ForInNext => {
            let site = iter::IterSite {
                base,
                val_reg: reg,
                iter_reg: (args.arg0 >> 8) as u8,
                payload: args.payload,
                instr_pc,
            };
            iter::iter_next_register(vm, host, site, pc)?;
            Ok(ExtOutcome::Continue)
        }
        ExtOp::IterOpen | ExtOp::IterStep | ExtOp::IterSkipClose | ExtOp::IterStepPair => {
            Ok(iterator_op(vm, host, op, args, instr_pc, pc, base))
        }
        ExtOp::IterClose => {
            let token = read_reg(vm, base, reg);
            iter::iter_close(vm, token);
            Ok(put(vm, base, reg, Value::UNDEFINED))
        }
        ExtOp::Yield | ExtOp::YieldStar | ExtOp::Await => {
            Ok(yield_op(vm, host, op, args, instr_pc, base))
        }
        _ => unhandled(),
    }
}

#[inline(never)]
fn run_args(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctx: Ctx, _pc: &mut u32) -> Step {
    let (op, args, instr_pc, base, reg) = (ctx.op, ctx.args, ctx.instr_pc, ctx.base, ctx.reg);
    match op {
        ExtOp::CallSpread | ExtOp::ConstructSpread => {
            let construct = op == ExtOp::ConstructSpread;
            if let Some(outcome) = spread_call_fast(vm, host, base, args, construct, instr_pc) {
                return Ok(outcome);
            }
            call_spread::call_spread(vm, host, base, args, construct, instr_pc)
        }
        ExtOp::NewArray | ExtOp::NewArrayWithSpread => {
            let count = (args.payload >> 8) as u8;
            let value = if op == ExtOp::NewArrayWithSpread {
                iter::array_from_spread(vm, host, base, args.b0(), count)?
            } else {
                iter::array_from_window(vm, base, args.b0(), count)
            };
            Ok(put(vm, base, reg, value))
        }
        ExtOp::NewRegExp => {
            let chunk = chunk_or_unhandled(vm)?;
            let id = ops::new_regexp_object(vm, chunk, args.atom16(), args.atom_hi16())?;
            Ok(put(vm, base, reg, Value::from_object(id)))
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
            let result = arguments_length(vm, host, base, args, instr_pc);
            Ok(apply_result(vm, result, base, reg))
        }
        ExtOp::GetArgument => {
            let result = argument_element(vm, host, base, args, instr_pc);
            Ok(apply_result(vm, result, base, reg))
        }
        ExtOp::DynamicImport => dynamic_import_op(vm, host, ctx),
        ExtOp::CreateArguments => {
            let Some(frame) = vm.frames.last().copied() else {
                return unhandled();
            };
            let value = super::arguments::create(vm, host, base, frame, args.payload)?;
            Ok(put(vm, base, reg, value))
        }
        ExtOp::RestParams => rest_params_op(vm, base, args, reg),
        ExtOp::TemplateConcat => {
            let value = iter::template_concat_window(vm, host, base, args.b0(), args.b1())?;
            Ok(put(vm, base, reg, value))
        }
        ExtOp::AddJoin => {
            let value = iter::add_join_window(vm, host, base, args.b0(), args.b1())?;
            Ok(put(vm, base, reg, value))
        }
        ExtOp::GetTemplate => get_template_op(vm, base, args, reg),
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

/// Reads `arguments.length` or a kept rest parameter's length from the frame registers.
#[inline]
fn arguments_length(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    instr_pc: u32,
) -> OpResult {
    let Some(frame) = vm.frames.last().copied() else {
        return OpResult::Unhandled;
    };
    let list_reg = (args.arg0 >> 8) as u8;
    if list_reg != 0 {
        let list = vm
            .regs
            .get(base + usize::from(list_reg))
            .copied()
            .unwrap_or_default();
        if !list.is_undefined() {
            return arguments_length_slow(vm, host, base, args, instr_pc);
        }
    }
    let len = usize::from(frame.argc).saturating_sub(args.payload as usize) as i32;
    OpResult::Value(Value::from_i32(len))
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn arguments_length_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    instr_pc: u32,
) -> OpResult {
    super::arguments::get_length(vm, host, base, args.arg0, args.payload, instr_pc)
}

/// Reads an in-bounds arguments or rest index from the frame registers.
#[inline]
fn argument_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    instr_pc: u32,
) -> OpResult {
    let Some(frame) = vm.frames.last().copied() else {
        return OpResult::Unhandled;
    };
    let list_reg = (args.arg0 >> 8) as u8;
    let list = vm
        .regs
        .get(base + usize::from(list_reg))
        .copied()
        .unwrap_or_default();
    if list.is_undefined() {
        let key = if args.payload & super::arguments::ARG_INDEX_IMM != 0 {
            Value::from_i32((args.payload & 0xFFFF) as i32)
        } else {
            vm.regs
                .get(base + usize::from(args.payload as u8))
                .copied()
                .unwrap_or_default()
        };
        let leading = if args.payload & super::arguments::ARG_REST != 0 {
            ((args.payload >> 23) & 0xFF) as usize
        } else {
            0
        };
        if let Some(index) = key.as_i32()
            && index >= 0
            && (index as usize) < usize::from(frame.argc).saturating_sub(leading)
        {
            let value = vm
                .regs
                .get(base + 1 + leading + index as usize)
                .copied()
                .unwrap_or(Value::UNDEFINED);
            return OpResult::Value(value);
        }
    }
    argument_element_slow(vm, host, base, list_reg, args.payload, instr_pc)
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn argument_element_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    list_reg: u8,
    payload: u32,
    instr_pc: u32,
) -> OpResult {
    super::arguments::get_element(vm, host, base, list_reg, payload, instr_pc)
}

/// Spread calls that can place their arguments straight into the caller's register window.
#[inline]
fn spread_call_fast(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    construct: bool,
    instr_pc: u32,
) -> Option<ExtOutcome> {
    match args.b2() {
        1 => holder_call(vm, host, base, args, construct, instr_pc),
        SPREAD_REST_MODE => rest_call(vm, host, base, args, construct, instr_pc),
        _ => None,
    }
}

#[inline]
fn holder_call(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    construct: bool,
    instr_pc: u32,
) -> Option<ExtOutcome> {
    let holder = read_reg(vm, base, args.b0());
    let object = holder.as_object();
    let len = object.map_or(0, |id| crate::builtins::array_len(vm, id) as usize);
    let first = usize::from(args.reg0()) + if construct { 1 } else { 2 };
    let end = first + len;
    if end > usize::from(u8::MAX) {
        return None;
    }
    vm.claim_registers(base + end);
    if let Some(id) = object {
        for index in 0..len {
            vm.regs[base + first + index] = crate::builtins::array_get(vm, id, index as u32);
        }
    }
    Some(spread_call_ic(
        vm, host, args, len as u8, construct, instr_pc,
    ))
}

#[inline]
fn rest_call(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    construct: bool,
    instr_pc: u32,
) -> Option<ExtOutcome> {
    let frame = *vm.frames.last()?;
    let rest_obj = read_reg(vm, base, (args.arg0 >> 8) as u8);
    if !rest_obj.is_undefined() || !iter::arrays_are_intact(vm) {
        return None;
    }
    let leading = usize::from(args.b3());
    let rest_count = usize::from(frame.argc).saturating_sub(leading);
    let prefix = usize::from(args.b1());
    let first = usize::from(args.b0());
    let total = prefix + rest_count;
    let end = first + total;
    if end > usize::from(u8::MAX) {
        return None;
    }
    vm.claim_registers(base + end);
    let src = base + 1 + leading;
    let dst = base + first + prefix;
    match rest_count {
        0 => {}
        1 => vm.regs[dst] = vm.regs[src],
        2 => {
            let a0 = vm.regs[src];
            let a1 = vm.regs[src + 1];
            vm.regs[dst] = a0;
            vm.regs[dst + 1] = a1;
        }
        _ => vm.regs.copy_within(src..src + rest_count, dst),
    }
    Some(spread_call_ic(
        vm,
        host,
        args,
        total as u8,
        construct,
        instr_pc,
    ))
}

#[inline]
fn spread_call_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: ExtArgs,
    argc: u8,
    construct: bool,
    instr_pc: u32,
) -> ExtOutcome {
    let callee = args.reg0();
    let resume_pc = instr_pc + 2;
    let ran = if construct {
        super::call::construct_ic(vm, host, callee, argc, instr_pc, resume_pc)
    } else {
        super::call::call_ic(vm, host, callee, argc, instr_pc, resume_pc)
    };
    ran.into()
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn dynamic_import_op(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctx: Ctx) -> Step {
    let (args, base, reg) = (ctx.args, ctx.base, ctx.reg);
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

#[inline]
fn rest_params_op(vm: &mut Vm, base: usize, args: ExtArgs, reg: u8) -> Step {
    let Some(frame) = vm.frames.last().copied() else {
        return unhandled();
    };
    let value = if args.payload & (1 << 31) != 0 {
        rest_from_arguments(vm, base, frame.argc, args)
    } else {
        let end = base + 1 + usize::from(frame.argc);
        let start = base + 1 + args.payload as usize;
        iter::array_from_registers(vm, start.min(end)..end)
    };
    Ok(put(vm, base, reg, value))
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn rest_from_arguments(vm: &mut Vm, base: usize, argc: u16, args: ExtArgs) -> Value {
    let argc = usize::from(argc);
    let leading = (args.payload & 0xFF) as usize;
    let arguments = read_reg(vm, base, (args.payload >> 8) as u8);
    let mut values = Vec::new();
    if let Some(arguments_id) = arguments.as_object() {
        values.extend(
            (leading..argc).map(|index| crate::builtins::array_get(vm, arguments_id, index as u32)),
        );
    }
    iter::array_from_values(vm, &values)
}

#[inline(never)]
#[optimize(size)]
fn get_template_op(vm: &mut Vm, base: usize, args: ExtArgs, reg: u8) -> Step {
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
    if let Some(body) = vm.chunks.get_mut(chunk).and_then(|e| e.as_resident_mut()) {
        body.consts[first] = value;
    }
    vm.chunks.renew_constants(chunk);
    Ok(put(vm, base, reg, value))
}

#[optimize(size)]
#[rustfmt::skip]
fn delete_result(
    vm: &mut Vm, deleted: bool, global: bool, atom: Atom,
    base: usize, reg: u8,
) -> ExtOutcome {
    if deleted && global {
        clear_global_identifier(vm, atom);
    }
    put_bool(vm, base, reg, deleted)
}

#[inline]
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
