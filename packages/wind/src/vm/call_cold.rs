// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Cold class creation, super-call, Rust-invoked construct, and unwind helpers.
use crate::atom::Atom;
use crate::builtins::{FLAG_NON_CONSTRUCTIBLE, generator::iterator_proto, with_roots};
use crate::compiler::bytecode::ChunkFlags;
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_CTOR, ObjectKind, ObjHeader, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, ShapeId, Value};
use super::call::{
    ERR_MAX_STACK, body_of, caller_top, chunk_is_derived_ctor, closure_flags, fast_prototype,
    is_default_derived_ctor, is_host_callable, pin_chunk, pop_frame_cleanup, restore_regs,
};
use super::frame::{
    CallFrame, CallFrameCold, FRAME_HAS_COLD, FRAME_IS_CONSTRUCT, FRAME_IS_GUARDED,
    FRAME_IS_INVOKE, FRAME_IS_STRICT, MAX_CALL_DEPTH, PendingCompletion,
};
use super::Vm;
use super::property::{Entry, MISSING, find_private, own_private};
use super::{OpResult, ReturnOutcome, exception, property, property_cold, upvalue};
const NEW_TARGET_ATOM: &str = "\0ks_new_target";
const FALLBACK_PROTO_ATOM: &str = "\0ks_new_target_fallback";
const PROTOTYPE_READ_ATOM: &str = "\0ks_new_target_read";
const PROTOTYPE_GETTER_ATOM: &str = "\0ks_new_target_getter";
pub(crate) const PRIVATE_SYMBOL_BIT: u32 = 0x4000_0000;
pub(crate) const PRIVATE_KEY_BIT: u32 = 0x2000_0000;
pub(crate) const BOUND_CHUNK_FLAG: u16 = 1 << 15;
const CTOR_FLAGS: u16 = ChunkFlags::CONSTRUCTOR | ChunkFlags::DERIVED_CTOR;
type Host<'a> = &'a mut dyn HostHooks<Vm>;
type R<T> = Result<T, JsError>;
type PF = PropertyFlags;
fn fail<T>(message: &str) -> Result<T, JsError> {
    Err(property::type_error(message))
}
pub(crate) fn private_raw_atom(atom: Atom) -> Option<Atom> {
    let symbol = atom.symbol_id()?;
    (symbol.0 & PRIVATE_SYMBOL_BIT != 0 && symbol.0 & PRIVATE_KEY_BIT == 0)
        .then_some(Atom(symbol.0 & !PRIVATE_SYMBOL_BIT))
}
pub(crate) fn is_private_key(atom: Atom) -> bool {
    atom.symbol_id().is_some_and(|symbol| {
        symbol.0 & (PRIVATE_SYMBOL_BIT | PRIVATE_KEY_BIT) == PRIVATE_SYMBOL_BIT | PRIVATE_KEY_BIT
    })
}
pub(crate) fn is_private_atom(atom: Atom) -> bool {
    atom.symbol_id()
        .is_some_and(|symbol| symbol.0 & PRIVATE_SYMBOL_BIT != 0)
}
fn hidden_private(vm: &Vm, atom: Atom) -> bool {
    private_raw_atom(atom)
        .is_some_and(|raw| vm.atoms.resolve(raw).is_some_and(|t| t.starts_with('\0')))
}
pub(crate) fn is_user_private(vm: &Vm, atom: Atom) -> bool {
    is_private_key(atom) || (private_raw_atom(atom).is_some() && !hidden_private(vm, atom))
}
fn private_owner(vm: &Vm, target: Value, atom: Atom, no_brand: &str) -> R<(ObjectId, Entry)> {
    let id = target.as_object().ok_or_else(|| {
        if target.is_empty() {
            JsError::new(ErrorKind::ReferenceError, "uninitialized this")
        } else {
            property::type_error(no_brand)
        }
    })?;
    let owner = find_private(vm, id, atom).ok_or_else(|| property::type_error(no_brand))?;
    Ok((owner, own_private(vm, owner, atom).unwrap_or(MISSING)))
}
pub(crate) fn get_private(vm: &mut Vm, host: Host<'_>, recv: Value, atom: Atom) -> R<Value> {
    if hidden_private(vm, atom) {
        return property_cold::get_hidden_private(vm, host, recv, atom);
    }
    let no_brand = "Cannot read private member from an object whose class did not declare it";
    let (_, (flags, value, _)) = private_owner(vm, recv, atom, no_brand)?;
    if flags.is_accessor() {
        if !property::is_callable(vm, value) {
            return fail("Cannot read private member which has no getter");
        }
        return vm.call_value(value, recv, &[], host);
    }
    Ok(value)
}
pub(crate) fn set_private(vm: &mut Vm, host: Host<'_>, t: Value, a: Atom, v: Value) -> R<bool> {
    let no_brand = "Cannot write private member to an object whose class did not declare it";
    let (owner, (flags, _, setter)) = private_owner(vm, t, a, no_brand)?;
    if flags.is_accessor() {
        if !property::is_callable(vm, setter) {
            return fail("Cannot write private member which has no setter");
        }
        vm.call_value(setter, t, &[v], host)?;
        return Ok(true);
    }
    if !flags.is_writable() {
        return fail("Cannot write to readonly private member");
    }
    let header = vm.heap.header(owner);
    if header.shape == ShapeId::DICT {
        if let Some(mut dict) = vm.heap.dicts.get_raw_mut_same_bytes(header.aux)
            && let Some(slot) = dict.get_mut(a)
        {
            slot.value = v;
        }
    } else if let Some(slot) = vm.heap.shapes.lookup(header.shape, a) {
        property::write_own_slot(vm, owner, slot.offset, v)?;
    }
    property::bump_proto_if_needed(vm, owner);
    Ok(true)
}
pub(crate) fn has_private(vm: &Vm, value: Value, atom: Atom) -> R<bool> {
    let id = value
        .as_object()
        .ok_or_else(|| property::type_error("private in"))?;
    Ok(find_private(vm, id, atom).is_some())
}
pub(crate) fn def_private(vm: &mut Vm, id: ObjectId, a: Atom, v: Value, f: PF) -> R<bool> {
    if !vm.heap.header(id).is_extensible() {
        return fail("Cannot add private member to a non-extensible object");
    }
    property_cold::private_dict_mut(vm, id)?.insert(a, f, v, Value::UNDEFINED);
    property::bump_proto_if_needed(vm, id);
    Ok(true)
}
pub(crate) fn def_accessor(vm: &mut Vm, id: ObjectId, a: Atom, g: Value, s: Value) -> R<bool> {
    let pick = |new: Value, old: Value| if new.is_undefined() { old } else { new };
    if let Some((flags, old_get, old_set)) = own_private(vm, id, a) {
        if !flags.is_accessor() {
            return fail("Cannot redefine private member as an accessor");
        }
        let twice = |new: Value, old: Value| !new.is_undefined() && !old.is_undefined();
        if twice(g, old_get) || twice(s, old_set) {
            return fail("Cannot initialize private member twice on the same object");
        }
        let (g, s) = (pick(g, old_get), pick(s, old_set));
        property_cold::private_dict_mut(vm, id)?.insert(a, PropertyFlags::ACCESSOR, g, s);
        return Ok(true);
    }
    if !vm.heap.header(id).is_extensible() {
        return fail("Cannot add private member to a non-extensible object");
    }
    property_cold::private_dict_mut(vm, id)?.insert(a, PropertyFlags::ACCESSOR, g, s);
    property::bump_proto_if_needed(vm, id);
    Ok(true)
}
pub(crate) fn closure_is_constructor(vm: &Vm, id: ObjectId) -> bool {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Closure || header.flags & FLAG_NON_CONSTRUCTIBLE != 0 {
        return false;
    }
    let Some(flags) = closure_flags(vm, header) else {
        return false;
    };
    if flags.0 & BOUND_CHUNK_FLAG != 0 {
        let target = vm
            .heap
            .closures
            .get_raw(header.payload as u32)
            .and_then(|data| data.upvalues.first().copied())
            .and_then(|upvalue| vm.heap.upvalues.get_raw(upvalue.raw()))
            .map(|cell| cell.value);
        return target.is_some_and(|value| value_is_constructor(vm, value));
    }
    const NON_CTOR: u16 =
        ChunkFlags::ARROW | ChunkFlags::GENERATOR | ChunkFlags::ASYNC | ChunkFlags::METHOD;
    flags.0 & NON_CTOR == 0 && (header.flags & FLAG_CTOR != 0 || flags.0 & CTOR_FLAGS == 0)
}
pub(crate) fn value_is_constructor(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    match header.kind {
        ObjectKind::Closure => closure_is_constructor(vm, id),
        ObjectKind::NativeFn => {
            vm.natives
                .get(header.aux_u32 as usize)
                .is_some_and(|n| vm.atoms.resolve(n.name) == Some("Symbol"))
                || (header.flags & FLAG_CTOR != 0 && header.flags & FLAG_NON_CONSTRUCTIBLE == 0)
        }
        ObjectKind::Host => {
            header.flags & crate::heap::FLAG_CALLABLE != 0 && header.flags & FLAG_CTOR != 0
        }
        ObjectKind::Proxy => vm
            .heap
            .proxies
            .get_raw(header.payload as u32)
            .is_some_and(|proxy| !proxy.revoked && value_is_constructor(vm, proxy.target)),
        _ => false,
    }
}
fn construct_return_error(vm: &mut Vm, frame: CallFrame, error: JsError) -> ReturnOutcome {
    upvalue::close_upvalues(vm, frame.reg_base);
    pop_frame_cleanup(vm, frame);
    let boundary = frame.is_entry() || frame.is_invoke();
    if let Some(caller) = vm.frames.last().copied() {
        restore_regs(vm, caller_top(vm, caller));
        if boundary {
            vm.pending_error = Some(error);
            return ReturnOutcome::Finished(Value::UNDEFINED);
        }
        if let OpResult::Caught = exception::raise_error(vm, caller.pc.saturating_sub(1), error) {
            return ReturnOutcome::Resumed;
        }
    } else {
        let _ = exception::raise_error(vm, 0, error);
        vm.regs.clear();
    }
    ReturnOutcome::Finished(Value::UNDEFINED)
}
fn finish_return(vm: &mut Vm, frame_index: usize, frame: CallFrame, value: Value) -> ReturnOutcome {
    if !frame.is_entry() && !frame.is_invoke() {
        let caller = vm.frames[frame_index.saturating_sub(1)];
        let dest = caller.reg_base as usize + usize::from(frame.ret_dst);
        if dest < vm.regs.len() {
            vm.regs[dest] = value;
        }
    }
    pop_frame_cleanup(vm, frame);
    if let Some(caller) = vm.frames.last().copied() {
        restore_regs(vm, caller_top(vm, caller));
    } else {
        vm.regs.clear();
    }
    if frame.is_entry() {
        ReturnOutcome::Finished(value)
    } else if frame.is_invoke() {
        ReturnOutcome::Invoked(value)
    } else {
        ReturnOutcome::Resumed
    }
}
pub(crate) fn return_value(vm: &mut Vm, mut value: Value, instr_pc: u32) -> ReturnOutcome {
    let _ = instr_pc;
    let pending = vm
        .frames
        .len()
        .checked_sub(1)
        .and_then(|i| exception::take_pending_completion(vm, i));
    if let Some(PendingCompletion::Return(returned)) = pending {
        value = returned;
    }
    let Some(frame_index) = vm.frames.len().checked_sub(1) else {
        return ReturnOutcome::Finished(value);
    };
    let frame = vm.frames[frame_index];
    if frame.has_flag(FRAME_IS_CONSTRUCT) {
        let instance = vm
            .regs
            .get(frame.reg_base as usize)
            .copied()
            .unwrap_or_default();
        if !value.is_object() {
            if chunk_is_derived_ctor(vm, frame.chunk) {
                if !value.is_undefined() {
                    let e = JsError::new(ErrorKind::TypeError, "bad derived return");
                    return construct_return_error(vm, frame, e);
                }
                if instance.is_empty() {
                    let e = JsError::new(ErrorKind::ReferenceError, "must call super");
                    return construct_return_error(vm, frame, e);
                }
            }
            value = instance;
        }
    }
    upvalue::close_upvalues(vm, frame.reg_base);
    finish_return(vm, frame_index, frame, value)
}
pub(crate) fn construct_default_derived(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    chunk: ChunkId,
    args: &[Value],
    new_target: Value,
) -> Result<Option<Value>, JsError> {
    if !is_default_derived_ctor(vm, callee, chunk) {
        return Ok(None);
    }
    let callee = Value::from_object(callee);
    Ok(Some(rooted_construct(
        vm, host, callee, args, new_target, None,
    )?))
}
pub(crate) fn create_class(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    dest_reg: u8,
    child_index: u16,
    heritage_reg: u16,
) -> Result<(), JsError> {
    let ctor = upvalue::create_closure(
        vm,
        vm.frames.len().saturating_sub(1),
        usize::from(child_index),
    )?;
    let ctor_value = Value::from_object(ctor);
    vm.root_temp(ctor_value);
    let implicit = vm
        .heap
        .closures
        .get_raw(vm.heap.header(ctor).payload as u32)
        .and_then(|d| d.chunk)
        .and_then(|c| body_of(vm, c).ok().map(|b| b.source_span))
        .is_some_and(|span| {
            vm.frames
                .last()
                .and_then(|f| body_of(vm, f.chunk).ok())
                .is_some_and(|b| b.spans.contains(&span))
        });
    let mut null_heritage = false;
    let parent = if heritage_reg == 0xFFFF {
        None
    } else {
        let heritage = vm
            .regs
            .get(base + usize::from(heritage_reg as u8))
            .copied()
            .unwrap_or(Value::UNDEFINED);
        if heritage.is_null() {
            null_heritage = true;
            None
        } else {
            if !value_is_constructor(vm, heritage) {
                return fail("Class extends value is not a constructor");
            }
            heritage.as_object()
        }
    };
    let proto_atom = vm.atom_prototype;
    let parent_proto = if null_heritage {
        None
    } else if let Some(parent_id) = parent {
        let value = property::get_property(vm, host, Value::from_object(parent_id), proto_atom)?;
        if value.is_null() {
            None
        } else if let Some(id) = value.as_object() {
            Some(id)
        } else {
            return fail("Class extends value prototype is not an object or null");
        }
    } else {
        vm.intrinsics.object_proto
    };
    let mut proto_header = ObjHeader::new(ObjectKind::Ordinary);
    proto_header.proto = parent_proto;
    proto_header.flags |= crate::heap::FLAG_IS_PROTO;
    let proto_id = vm.rooted_alloc_object(SlabClass::Class3, proto_header);
    let mut ctor_header = vm.heap.header(ctor);
    ctor_header.flags |= FLAG_CTOR;
    ctor_header.aux_u32 = u32::from(implicit);
    if null_heritage {
        ctor_header.proto = vm.intrinsics.function_proto;
    } else if parent.is_some() {
        ctor_header.proto = parent;
    }
    vm.heap.set_header(ctor, &ctor_header);
    let proto_value = Value::from_object(proto_id);
    upvalue::set_closure_home(vm, ctor_value, proto_value);
    property::define_data_property(
        vm,
        host,
        ctor,
        proto_atom,
        proto_value,
        PropertyFlags::WRITABLE,
    )?;
    let ctor_atom = vm.atoms.intern("constructor");
    let ctor_flags = PropertyFlags::WRITABLE | PropertyFlags::CONFIGURABLE;
    property::define_data_property(vm, host, proto_id, ctor_atom, ctor_value, ctor_flags)?;
    if let Some(slot) = vm.regs.get_mut(base + usize::from(dest_reg)) {
        *slot = ctor_value;
    }
    Ok(())
}
pub(crate) fn super_construct(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    frame_closure: ObjectId,
    args: &[Value],
) -> Result<Value, JsError> {
    let mut frame_index = vm.frames.len().saturating_sub(1);
    let mut ctor_closure = frame_closure;
    if let Some(frame) = vm.frames.get(frame_index).copied()
        && !frame.has_flag(FRAME_IS_CONSTRUCT)
    {
        for index in (0..vm.frames.len()).rev() {
            let candidate = vm.frames[index];
            if candidate.has_flag(FRAME_IS_CONSTRUCT) {
                frame_index = index;
                ctor_closure = candidate.closure;
                break;
            }
        }
    }
    let Some(parent_id) = vm.heap.header(ctor_closure).proto else {
        return fail("no super constructor");
    };
    let ctor_frame = vm
        .frames
        .get(frame_index)
        .copied()
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "no constructor frame"))?;
    let current_this = vm
        .regs
        .get(ctor_frame.reg_base as usize)
        .copied()
        .unwrap_or(Value::UNDEFINED);
    let new_target = vm
        .cold_frames
        .get(ctor_frame.cold_idx as usize)
        .filter(|_| ctor_frame.has_flag(FRAME_HAS_COLD))
        .map(|cold| cold.new_target)
        .filter(|value| !value.is_undefined())
        .unwrap_or(Value::from_object(ctor_closure));
    let already_initialized = current_this.is_object();
    let parent = Value::from_object(parent_id);
    let implicit = vm.heap.header(ctor_closure).aux_u32 == 1;
    let forwarded: Vec<Value> = if implicit && args.is_empty() && ctor_frame.argc > 0 {
        let start = ctor_frame.reg_base as usize + 1;
        vm.regs
            .get(start..start + usize::from(ctor_frame.argc))
            .unwrap_or(&[])
            .to_vec()
    } else {
        Vec::new()
    };
    let args = if forwarded.is_empty() {
        args
    } else {
        &forwarded
    };
    let value = rooted_construct(vm, host, parent, args, new_target, None)?;
    if already_initialized {
        return Err(JsError::new(
            ErrorKind::ReferenceError,
            "Super constructor may only be called once",
        ));
    }
    if let Some(slot) = vm.regs.get_mut(ctor_frame.reg_base as usize) {
        *slot = value;
    }
    Ok(value)
}
/// Constructs a value from Rust with flattened arguments.
pub(crate) fn construct_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    vm.construct_value_with_target(host, callee, args, callee)
}
/// Constructs `callee` with an explicit `new_target`.
pub(crate) fn construct_value_with_target(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    args: &[Value],
    new_target: Value,
) -> Result<Value, JsError> {
    let new_target = if new_target.is_undefined() {
        callee
    } else {
        new_target
    };
    rooted_construct(vm, host, callee, args, new_target, None)
}
impl Vm {
    /// Constructs `callee` with `args` and an explicit `new_target`.
    pub(crate) fn construct_value_with_target(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
        callee: Value,
        args: &[Value],
        new_target: Value,
    ) -> Result<Value, JsError> {
        construct_value_with_target(self, host, callee, args, new_target)
    }
}
fn rooted_construct(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    args: &[Value],
    new_target: Value,
    existing: Option<Value>,
) -> Result<Value, JsError> {
    let Some(guard) = super::NativeCallGuard::enter(vm) else {
        return Err(JsError::new(ErrorKind::RangeError, ERR_MAX_STACK));
    };
    let vm = &mut *guard.vm;
    let base = vm.enter_roots();
    vm.root_temp(callee);
    vm.root_temp(new_target);
    if let Some(value) = existing {
        vm.root_temp(value);
    }
    for &arg in args {
        vm.root_temp(arg);
    }
    let outcome = construct_with_target(vm, host, callee, args, new_target, existing);
    vm.exit_roots(base);
    outcome
}
fn construct_with_target(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    args: &[Value],
    new_target: Value,
    existing: Option<Value>,
) -> Result<Value, JsError> {
    let Some(id) = callee.as_object() else {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "value is not a constructor",
        ));
    };
    let header = vm.heap.header(id);
    match header.kind {
        ObjectKind::Closure => {
            if !closure_is_constructor(vm, id) {
                return Err(JsError::new(
                    ErrorKind::TypeError,
                    "value is not a constructor",
                ));
            }
            construct_closure(vm, host, id, args, new_target, existing)
        }
        ObjectKind::NativeFn => construct_native(vm, host, callee, header, args, new_target),
        ObjectKind::Host if is_host_callable(&header) => {
            host.host_construct(vm, header.host_handle(), new_target, args)
        }
        ObjectKind::Proxy => {
            crate::builtins::proxy::proxy_construct(vm, host, id, args, new_target)
        }
        _ => Err(JsError::new(
            ErrorKind::TypeError,
            "value is not a constructor",
        )),
    }
}
/// Reading `prototype` can revoke a Proxy, and the default prototype then has no realm to come from.
fn check_function_realm(vm: &Vm, mut function: Value) -> Result<(), JsError> {
    while let Some(id) = function.as_object()
        && vm.heap.kind_of(id) == ObjectKind::Proxy
        && let Some(proxy) = vm.heap.proxies.get_raw(vm.heap.header(id).payload as u32)
    {
        if proxy.revoked {
            return Err(property::type_error(
                "Cannot perform operation on a revoked proxy",
            ));
        }
        function = proxy.target;
    }
    Ok(())
}
/// Resolves `new_target.prototype`, falling back to its constructor's prototype.
fn new_target_prototype_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        let new_target_atom = vm.atoms.intern(NEW_TARGET_ATOM);
        let fallback_atom = vm.atoms.intern(FALLBACK_PROTO_ATOM);
        let new_target = property::get_property(vm, host, this, new_target_atom)?;
        let fallback = property::get_property(vm, host, this, fallback_atom)?;
        vm.root_temp(new_target);
        vm.root_temp(fallback);
        let proto = property::get_property(vm, host, new_target, vm.atom_prototype)?;
        let resolved = if proto.is_object() {
            proto
        } else {
            check_function_realm(vm, new_target)?;
            fallback
        };
        if let Some(id) = this.as_object() {
            let read_atom = vm.atoms.intern(PROTOTYPE_READ_ATOM);
            let _ = property::define_data_property(
                vm,
                host,
                id,
                read_atom,
                Value::TRUE,
                PropertyFlags::NONE,
            );
        }
        Ok(resolved)
    })
}
fn new_target_prototype_getter_value(vm: &mut Vm) -> Value {
    let atom = vm.atoms.intern(PROTOTYPE_GETTER_ATOM);
    if let Some(binding) = vm.global_binding(atom) {
        return binding.value;
    }
    let getter = vm.register_native(atom, new_target_prototype_getter);
    vm.declare_global(atom, getter, true);
    getter
}
/// Builds the constructor receiver a native constructor reads `prototype` from.
fn new_target_context(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    header: ObjHeader,
    new_target: Value,
) -> Result<Value, JsError> {
    let fallback = fast_prototype(vm, callee, vm.atom_prototype)
        .flatten()
        .or(vm.intrinsics.object_proto)
        .map_or(Value::UNDEFINED, Value::from_object);
    let getter = new_target_prototype_getter_value(vm);
    vm.root_temp(fallback);
    vm.root_temp(getter);
    vm.root_temp(new_target);
    let mut context_header = ObjHeader::new(ObjectKind::NativeFn);
    context_header.proto = header.proto;
    context_header.payload = header.payload;
    context_header.flags = header.flags;
    context_header.aux_u32 = header.aux_u32;
    let id = vm.rooted_alloc_object(SlabClass::Class2, context_header);
    let context = Value::from_object(id);
    vm.root_temp(context);
    let prototype_atom = vm.atom_prototype;
    property::define_accessor_property(vm, id, prototype_atom, getter, Value::UNDEFINED)?;
    let new_target_atom = vm.atoms.intern(NEW_TARGET_ATOM);
    let fallback_atom = vm.atoms.intern(FALLBACK_PROTO_ATOM);
    property::define_data_property(
        vm,
        host,
        id,
        new_target_atom,
        new_target,
        PropertyFlags::NONE,
    )?;
    property::define_data_property(vm, host, id, fallback_atom, fallback, PropertyFlags::NONE)?;
    Ok(context)
}
/// Returns the newTarget stored on a native constructor context, if `this` is a context.
pub(crate) fn context_new_target(vm: &mut Vm, this: Value) -> Option<Value> {
    let id = this.as_object()?;
    let atom = vm.atoms.intern(NEW_TARGET_ATOM);
    property::own_private(vm, id, atom).map(|(_, value, _)| value)
}
/// Records that the constructor already chose the prototype for `new_target`.
pub(crate) fn mark_new_target_prototype_read(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) {
    let Some(id) = this.as_object() else {
        return;
    };
    let atom = vm.atoms.intern(PROTOTYPE_READ_ATOM);
    let _ = property::define_data_property(vm, host, id, atom, Value::TRUE, PropertyFlags::NONE);
}
fn construct_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    header: ObjHeader,
    args: &[Value],
    new_target: Value,
) -> Result<Value, JsError> {
    let constructible = header.flags & FLAG_CTOR != 0 && header.flags & FLAG_NON_CONSTRUCTIBLE == 0;
    if !constructible {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "value is not a constructor",
        ));
    }
    let Some(native) = vm.natives.get(header.aux_u32 as usize).copied() else {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "native function is missing",
        ));
    };
    let needs_context = new_target.to_bits() != callee.to_bits();
    if needs_context {
        let Some(callee_id) = callee.as_object() else {
            return Err(JsError::new(
                ErrorKind::TypeError,
                "value is not a constructor",
            ));
        };
        return with_roots(vm, |vm| {
            let context = new_target_context(vm, host, callee_id, header, new_target)?;
            vm.root_temp(context);
            let result = (native.func)(vm, host, context, args)?;
            vm.root_temp(result);
            let read_atom = vm.atoms.intern(PROTOTYPE_READ_ATOM);
            let read = property::get_property(vm, host, context, read_atom)?;
            if read.as_bool() != Some(true) {
                apply_new_target_prototype(vm, host, result, new_target)?;
            }
            Ok(result)
        });
    }
    let result = (native.func)(vm, host, callee, args)?;
    Ok(result)
}
fn apply_new_target_prototype(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    result: Value,
    new_target: Value,
) -> Result<(), JsError> {
    let Some(mut result_id) = result.as_object() else {
        return Ok(());
    };
    if new_target.as_object().is_none() {
        return Ok(());
    }
    let mut hops = 0;
    while vm.heap.kind_of(result_id) == ObjectKind::Proxy && hops < 8 {
        let header = vm.heap.header(result_id);
        let Some(proxy) = vm.heap.proxies.get_raw(header.payload as u32) else {
            break;
        };
        let Some(target) = proxy.target.as_object() else {
            break;
        };
        result_id = target;
        hops += 1;
    }
    let base = vm.enter_roots();
    vm.root_temp(result);
    vm.root_temp(new_target);
    let proto_atom = vm.atom_prototype;
    let outcome = (|| -> Result<(), JsError> {
        let proto = property::get_property(vm, host, new_target, proto_atom)?;
        if let Some(proto_id) = proto.as_object() {
            let mut header = vm.heap.header(result_id);
            if header.proto != Some(proto_id) {
                header.proto = Some(proto_id);
                vm.heap.set_header(result_id, &header);
                property::bump_proto_if_needed(vm, result_id);
            }
            return Ok(());
        }
        check_function_realm(vm, new_target)
    })();
    vm.exit_roots(base);
    outcome
}
fn construct_closure(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    args: &[Value],
    new_target: Value,
    existing: Option<Value>,
) -> Result<Value, JsError> {
    let header = vm.heap.header(callee);
    let dynamic_ctor = header.flags & crate::heap::FLAG_DYNAMIC_CTOR != 0;
    let Some(chunk) = vm
        .heap
        .closures
        .get_raw(header.payload as u32)
        .and_then(|data| data.chunk)
    else {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "closure has no chunk",
        ));
    };
    if is_default_derived_ctor(vm, callee, chunk) {
        let Some(parent_id) = vm.heap.header(callee).proto else {
            return Err(JsError::new(ErrorKind::TypeError, "no super constructor"));
        };
        let parent = Value::from_object(parent_id);
        return construct_with_target(vm, host, parent, args, new_target, existing);
    }
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return Err(JsError::new(
            ErrorKind::RangeError,
            "Maximum call stack size exceeded",
        ));
    }
    let (max_regs, strict, derived) = {
        let body = body_of(vm, chunk)?;
        (
            usize::from(body.max_regs).max(1),
            body.flags.has(ChunkFlags::STRICT),
            body.flags.has(ChunkFlags::DERIVED_CTOR),
        )
    };
    let instance = if derived {
        existing.unwrap_or(Value::EMPTY)
    } else if let Some(existing) = existing {
        existing
    } else {
        let proto_atom = vm.atom_prototype;
        let resolved = if !dynamic_ctor && new_target.is_object() {
            let proto = property::get_property(vm, host, new_target, proto_atom)?.as_object();
            if proto.is_none() {
                check_function_realm(vm, new_target)?;
            }
            proto
        } else {
            None
        };
        let proto = resolved.or_else(|| iterator_proto(vm, callee).or(vm.intrinsics.object_proto));
        let mut instance_header = ObjHeader::new(ObjectKind::Ordinary);
        instance_header.shape = ShapeId::EMPTY;
        instance_header.proto = proto;
        let instance_id = vm.rooted_alloc_object(SlabClass::Class3, instance_header);
        Value::from_object(instance_id)
    };
    let base = vm.regs.len();
    vm.regs
        .resize(base + max_regs.max(args.len() + 1), Value::UNDEFINED);
    vm.regs[base] = instance;
    for (index, &arg) in args.iter().enumerate() {
        if base + 1 + index < vm.regs.len() {
            vm.regs[base + 1 + index] = arg;
        }
    }
    let mut flags = FRAME_IS_INVOKE | FRAME_IS_CONSTRUCT | FRAME_HAS_COLD | FRAME_IS_GUARDED;
    if strict {
        flags |= FRAME_IS_STRICT;
    }
    let cold_idx = vm.cold_frames.len() as u16;
    let mut cold = CallFrameCold::new();
    cold.new_target = new_target;
    vm.cold_frames.push(cold);
    pin_chunk(vm, chunk);
    vm.frames.push(CallFrame {
        chunk,
        closure: callee,
        pc: 0,
        reg_base: base as u32,
        ret_dst: 0,
        argc: args.len().min(u16::MAX as usize) as u16,
        flags,
        cold_idx,
    });
    vm.active_frames = vm.active_frames.saturating_add(1);
    vm.run_to_completion(host)
}
/// Pops the top frame after unwinding without delivering a value.
pub(crate) fn pop_frame_for_unwind(vm: &mut Vm) {
    let Some(frame) = vm.frames.last().copied() else {
        return;
    };
    if vm.open_upvals_top >= frame.reg_base {
        upvalue::close_upvalues(vm, frame.reg_base);
    }
    pop_frame_cleanup(vm, frame);
    if let Some(caller) = vm.frames.last().copied() {
        let top = caller_top(vm, caller);
        restore_regs(vm, top);
    } else {
        vm.regs.clear();
    }
}
/// Pops the top frame after a Rust panic caught by the unwind guard.
pub(crate) fn pop_frame_after_panic(vm: &mut Vm) {
    let Some(frame) = vm.frames.last().copied() else {
        return;
    };
    if vm.open_upvals_top >= frame.reg_base {
        upvalue::close_upvalues(vm, frame.reg_base);
    }
    pop_frame_cleanup(vm, frame);
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::heap::ObjectKind;
    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }
    #[test]
    fn native_subclasses_get_new_target_prototype() {
        assert_eq!(
            eval(
                "class MyDate extends Date {}; var d = new MyDate(5); \
                 [d instanceof Date, d instanceof MyDate, \
                  Object.getPrototypeOf(d) === MyDate.prototype, d.getTime()].join('|')"
            ),
            "true|true|true|5"
        );
        assert_eq!(
            eval(
                "class MySet extends Set {}; var s = new MySet([1, 2]); \
                 [s instanceof Set, s instanceof MySet, \
                  Object.getPrototypeOf(s) === MySet.prototype, \
                  s.size, s.has(2), s.add(3) === s, s.size].join('|')"
            ),
            "true|true|true|2|true|true|3"
        );
        assert_eq!(
            eval(
                "class MyArray extends Array {}; var a = new MyArray(1, 2, 3); \
                 [Array.isArray(a), a instanceof MyArray, \
                  Object.getPrototypeOf(a) === MyArray.prototype, \
                  a.length, a[1]].join('|')"
            ),
            "true|true|true|3|2"
        );
        assert_eq!(
            eval(
                "class MyError extends Error {}; var e = new MyError('boom'); \
                 [e instanceof Error, e instanceof MyError, \
                  Object.getPrototypeOf(e) === MyError.prototype, \
                  e.message, e.name].join('|')"
            ),
            "true|true|true|boom|Error"
        );
    }
    #[test]
    fn explicit_derived_super_forwarding_and_new_target() {
        assert_eq!(
            eval(
                "class A { constructor(x) { this.nt = new.target; this.x = x; } } \
                 class B extends A {} \
                 class C extends B { constructor(x) { super(x + 1); this.y = 2; } } \
                 var b = new B(4); var c = new C(4); \
                 [b.x, b.nt === B, c.x, c.y, c.nt === C, \
                  Object.getPrototypeOf(c) === C.prototype].join('|')"
            ),
            "4|true|5|2|true|true"
        );
        assert_eq!(
            eval(
                "class MySet extends Set { constructor(items) { super(items); this.tag = 'k'; } } \
                 var s = new MySet([1, 2]); \
                 [s.size, s.has(2), s.tag, s.constructor === MySet].join('|')"
            ),
            "2|true|k|true"
        );
        assert_eq!(
            eval(
                "class Base { constructor(x) { this.x = x; } get val() { return this.x; } } \
                 class Derived extends Base { #priv = 2; constructor() { super(5); } \
                   total() { return super.val + this.#priv; } } \
                 var d = new Derived(); [d.x, d.total()].join('|')"
            ),
            "5|7"
        );
    }
    #[test]
    fn derived_constructor_errors_through_reflect_construct_are_catchable() {
        assert_eq!(
            eval(
                "var log = []; \
                 class C extends Object { constructor() { return 1; } } \
                 try { Reflect.construct(C, []); log.push('returned'); } \
                 catch (e) { log.push(e.name); } \
                 log.push('after'); log.join('|')"
            ),
            "TypeError|after"
        );
        assert_eq!(
            eval(
                "var log = []; \
                 class C extends Object { constructor() {} } \
                 try { Reflect.construct(C, []); log.push('returned'); } \
                 catch (e) { log.push(e.name); } \
                 log.push('after'); log.join('|')"
            ),
            "ReferenceError|after"
        );
    }
    #[test]
    fn direct_construction_keeps_builtin_prototypes() {
        assert_eq!(
            eval(
                "var d = new Date(0); var s = new Set([1]); var a = new Array(1, 2); \
                 var e = new Error('x'); \
                 [Object.getPrototypeOf(d) === Date.prototype, d.getTime(), \
                  Object.getPrototypeOf(s) === Set.prototype, s.size, \
                  Object.getPrototypeOf(a) === Array.prototype, a.length, \
                  Object.getPrototypeOf(e) === Error.prototype, e.message, \
                  typeof Date(), new Date(7) instanceof Date].join('|')"
            ),
            "true|0|true|1|true|2|true|x|string|true"
        );
    }
    #[test]
    fn construct_with_new_target_applies_prototype() {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "var Sub = class extends Array {}; \
                 var DateSub = function() {}; \
                 var NullSub = function() {}; NullSub.prototype = null;",
            )
            .expect("setup");
        let host = &mut crate::DefaultHost;
        let vm = &mut engine.realm_mut().vm;
        let proto_atom = vm.atoms.intern("prototype");
        let array_atom = vm.atoms.intern("Array");
        let array = vm.global_binding(array_atom).expect("Array").value;
        let sub_atom = vm.atoms.intern("Sub");
        let sub = vm.global_binding(sub_atom).expect("Sub").value;
        let sub_proto = property::get_property(vm, host, sub, proto_atom)
            .expect("Sub.prototype")
            .as_object()
            .expect("Sub.prototype object");
        let value = vm
            .construct_value_with_target(
                host,
                array,
                &[Value::from_i32(1), Value::from_i32(2)],
                sub,
            )
            .expect("construct Array");
        let id = value.as_object().expect("array object");
        assert_eq!(vm.heap.kind_of(id), ObjectKind::Array);
        assert_eq!(vm.heap.header(id).proto, Some(sub_proto));
        let date_atom = vm.atoms.intern("Date");
        let date = vm.global_binding(date_atom).expect("Date").value;
        let date_sub_atom = vm.atoms.intern("DateSub");
        let date_sub = vm.global_binding(date_sub_atom).expect("DateSub").value;
        let date_sub_proto = property::get_property(vm, host, date_sub, proto_atom)
            .expect("DateSub.prototype")
            .as_object()
            .expect("DateSub.prototype object");
        let value = vm
            .construct_value_with_target(host, date, &[Value::from_i32(64)], date_sub)
            .expect("construct Date");
        let id = value.as_object().expect("date object");
        assert_eq!(vm.heap.kind_of(id), ObjectKind::Date);
        assert_eq!(vm.heap.header(id).proto, Some(date_sub_proto));
        let null_sub_atom = vm.atoms.intern("NullSub");
        let null_sub = vm.global_binding(null_sub_atom).expect("NullSub").value;
        let date_proto = property::get_property(vm, host, date, proto_atom)
            .expect("Date.prototype")
            .as_object();
        let value = vm
            .construct_value_with_target(host, date, &[Value::from_i32(64)], null_sub)
            .expect("construct Date with NullSub");
        assert_eq!(vm.heap.header(value.as_object().unwrap()).proto, date_proto);
        assert_eq!(
            eval(
                "var plain = Reflect.construct(Array, [1, 2]); \
                 [Array.isArray(plain), Object.getPrototypeOf(plain) === Array.prototype, \
                  plain.length].join('|')"
            ),
            "true|true|2"
        );
    }
}

#[cfg(test)]
#[path = "call_cold_new_target_tests.rs"]
mod new_target_tests;
