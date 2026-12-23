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

use super::dispatch::bool_value;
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
    #[optimize(size)]
    fn reg0(self) -> u8 {
        self.arg0 as u8
    }
    #[optimize(size)]
    fn b0(self) -> u8 {
        self.payload as u8
    }
    #[optimize(size)]
    fn b1(self) -> u8 {
        (self.payload >> 8) as u8
    }
    #[optimize(size)]
    fn b2(self) -> u8 {
        (self.payload >> 16) as u8
    }
    #[optimize(size)]
    fn b3(self) -> u8 {
        (self.payload >> 24) as u8
    }
    #[optimize(size)]
    fn atom16(self) -> u16 {
        (self.payload & 0xFFFF) as u16
    }
    #[optimize(size)]
    fn atom_hi16(self) -> u16 {
        (self.payload >> 16) as u16
    }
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
pub(super) fn set_dest(vm: &mut Vm, dest: usize, value: Value) {
    if let Some(slot) = vm.regs.get_mut(dest) {
        *slot = value;
    }
}
#[optimize(size)]
pub(super) fn read_reg(vm: &Vm, base: usize, index: u8) -> Value {
    vm.regs
        .get(base + usize::from(index))
        .copied()
        .unwrap_or(Value::UNDEFINED)
}
#[optimize(size)]
fn write_reg(vm: &mut Vm, base: usize, index: u8, value: Value) {
    set_dest(vm, base + usize::from(index), value);
}
#[optimize(size)]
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
fn chunk_atom(vm: &Vm, chunk: ChunkId, index: u16) -> Result<Atom, JsError> {
    vm.chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .and_then(|body| body.atoms.get(usize::from(index)).copied())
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
    #[optimize(size)]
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
fn pushed<T>() -> Step<T> {
    Err(Flow::Outcome(ExtOutcome::Pushed))
}
#[optimize(size)]
fn chunk_or_unhandled(vm: &Vm) -> Step<ChunkId> {
    top_chunk(vm).ok_or(Flow::Outcome(ExtOutcome::Unhandled))
}
#[optimize(size)]
fn atom_or_unhandled(vm: &Vm, index: u16) -> Step<Atom> {
    let chunk = chunk_or_unhandled(vm)?;
    Ok(chunk_atom(vm, chunk, index)?)
}

#[optimize(size)]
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
                crate::error::error(ErrorKind::InternalError, "template chunk is not resident")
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
        return Err(crate::error::error(
            ErrorKind::InternalError,
            "cannot define raw",
        ));
    }
    // Freeze both arrays: close the template's dictionary entries and set the frozen flags.
    freeze_template_array(vm, template_id);
    let raw_id = raw_value.as_object().expect("array");
    freeze_template_array(vm, raw_id);
    Ok(template_id)
}

#[optimize(size)]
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
#[optimize(size)]
fn holder_array_values(vm: &Vm, holder: Value) -> Vec<Value> {
    let Some(id) = holder.as_object() else { return Vec::new(); };
    let len = crate::builtins::array_len(vm, id);
    (0..len)
        .map(|index| crate::builtins::array_get(vm, id, index))
        .collect()
}

/// An `await` outside async functions has no frame to suspend, so it runs the queue until
/// the promise settles. Without anything left to run, the value stays unknown.
#[optimize(size)]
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
#[optimize(size)]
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
    super::call::store_pc(vm, *pc);
    let op_byte = (header >> 8) as u8;
    let args = ExtArgs {
        arg0: (header >> 16) as u16,
        payload,
    };
    let base = vm.top_reg_base();
    // Loops and generators run these once per value, and often do less than what follows. All
    // they call keeps its own values alive.
    if op_byte == ExtOp::IterStep as u8 {
        let iter = base + usize::from(args.arg0 >> 8);
        if let Some(generator) = iter::generator_of_loop(vm, iter)
            && iter::start_step(vm, generator, instr_pc + 2)
        {
            return ExtOutcome::Pushed;
        }
        return iterator_op(vm, host, ExtOp::IterStep, args, instr_pc, pc, base);
    }
    if op_byte == ExtOp::Yield as u8 {
        let source = base + usize::from(args.b0());
        if let Some(outcome) = iter::yield_plain(vm, source, args.arg0, instr_pc) {
            return outcome;
        }
        return yield_op(vm, host, ExtOp::Yield, args, instr_pc, base);
    }
    // With a payload it makes the error itself, and the register only holds what that is about.
    if op_byte == ExtOp::Throw as u8
        && payload == 0
        && exception::throw_to_own_catch(vm, instr_pc, read_reg(vm, base, args.reg0()))
    {
        return ExtOutcome::Caught;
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
fn run_ext_step(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: ExtOp,
    args: ExtArgs,
    instr_pc: u32,
    pc: &mut u32,
    base: usize,
) -> ExtOutcome {
    match run_ext_inner(vm, host, op, args, instr_pc, pc, base) {
        Ok(outcome) => outcome,
        Err(Flow::Outcome(outcome)) => outcome,
        Err(Flow::Error(error)) => error_outcome(vm, instr_pc, error),
    }
}

#[inline(always)]
fn run_ext_inner(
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
        ExtOp::BitNot => {
            let value = read_reg(vm, base, args.b0());
            let value = if value.is_object() {
                crate::builtins::convert::to_primitive(vm, host, value, false)?
            } else {
                value
            };
            if let Some(id) = value.as_bigint() {
                let Some(result) = vm.heap.bigint(id).map(bigint_ops::not) else {
                    let error = crate::error::error(ErrorKind::TypeError, "invalid BigInt operand");
                    return Err(error.into());
                };
                let id = vm.heap.alloc_bigint(result);
                return Ok(put(vm, base, reg, Value::from_bigint(id)));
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
            Ok(put_bool(
                vm,
                base,
                reg,
                !ops::strict_eq_value(vm, left, right),
            ))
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
        ExtOp::NewClosure => {
            let frame_index = vm.frames.len().saturating_sub(1);
            let object = upvalue::create_closure(vm, frame_index, usize::from(args.atom16()))?;
            with_env::capture_closure_env(vm, base, args.payload, object);
            Ok(put(vm, base, reg, Value::from_object(object)))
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
        ExtOp::CloseUpvals => {
            let Some(frame) = vm.frames.last().copied() else {
                return unhandled();
            };
            upvalue::close_scope_upvalues(vm, frame.reg_base, reg, args.payload);
            Ok(ExtOutcome::Continue)
        }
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
        ExtOp::IterOpen | ExtOp::IterStep | ExtOp::IterSkipClose => {
            Ok(iterator_op(vm, host, op, args, instr_pc, pc, base))
        }
        ExtOp::IterClose => {
            let token = read_reg(vm, base, reg);
            iter::iter_close(vm, token);
            Ok(put(vm, base, reg, Value::UNDEFINED))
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
            let dest = read_reg(vm, base, reg);
            let source = read_reg(vm, base, args.b0());
            let excluded = (args.b1() != 0).then(|| read_reg(vm, base, args.b1()));
            property::copy_data_properties(vm, host, dest, source, excluded)?;
            Ok(ExtOutcome::Continue)
        }
        ExtOp::CreateClass => {
            let heritage = (args.payload >> 16) as u16;
            super::call::create_class(vm, host, base, reg, args.atom16(), heritage, instr_pc)?;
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
            let first = base + usize::from(args.b0());
            let argc = usize::from(args.b1());
            if args.b2() != 1
                && super::call::push_super(vm, u16::from(reg), first, argc, instr_pc + 2)
            {
                return pushed();
            }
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
            let value = super::super_construct::super_construct(
                vm,
                host,
                frame.closure,
                &values,
                captured,
            )?;
            Ok(put(vm, base, reg, value))
        }
        ExtOp::InitFields => Ok(super::super_construct::init_fields(vm, host, instr_pc)),
        ExtOp::Yield | ExtOp::YieldStar | ExtOp::Await => {
            Ok(yield_op(vm, host, op, args, instr_pc, base))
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
        | ExtOp::VariableScope => with_env::scope_op(vm, host, base, op, args),
        ExtOp::GetNewTarget => {
            let value = vm
                .frames
                .last()
                .copied()
                .map_or(Value::UNDEFINED, |frame| vm.new_target_of(frame));
            Ok(put(vm, base, reg, value))
        }
        ExtOp::GetImportMeta => {
            let error =
                crate::error::error(ErrorKind::InternalError, "import.meta is not supported yet");
            Err(error.into())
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
            let Some(frame) = vm.frames.last().copied() else {
                return unhandled();
            };
            let value = super::arguments::create(vm, host, base, frame, args.payload)?;
            Ok(put(vm, base, reg, value))
        }
        ExtOp::RestParams => {
            let Some(frame) = vm.frames.last().copied() else {
                return unhandled();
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
            Ok(put(vm, base, reg, value))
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
            let key = ops::to_property_key(vm, host, value)?;
            Ok(put(vm, base, reg, key))
        }
        ExtOp::ToObject => {
            let value = read_reg(vm, base, args.b0());
            let object = with_env::to_object(vm, host, value)?;
            Ok(put(vm, base, reg, object))
        }
        ExtOp::TemplateConcat => {
            let value = iter::template_concat_window(vm, host, base, args.b0(), args.b1())?;
            Ok(put(vm, base, reg, value))
        }
        ExtOp::GetTemplate => {
            let chunk = chunk_or_unhandled(vm)?;
            let first = ((args.payload & 0xFFFF) | (u32::from(args.arg0 >> 8) << 16)) as usize;
            let count = (args.payload >> 16) as usize;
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
    }
}

#[optimize(size)]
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

#[optimize(size)]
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

#[optimize(size)]
fn set_proto(vm: &mut Vm, target: Value, proto: Value) -> Result<bool, JsError> {
    let Some(id) = target.as_object() else {
        return Err(property::type_error("not an object"));
    };
    if !proto.is_object() && !proto.is_null() {
        return Ok(false);
    }
    let mut header = vm.heap.header(id);
    header.proto = proto.as_object();
    vm.heap.set_header(id, &header);
    property::bump_proto_if_needed(vm, id);
    Ok(true)
}
