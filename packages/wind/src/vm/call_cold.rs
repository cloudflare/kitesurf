// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Cold class creation, super-call, Rust-invoked construct, and unwind helpers.
use crate::atom::Atom;
use crate::builtins::function::{FLAG_BOUND, FLAG_BOUND_ARGS};
use crate::builtins::{FLAG_NON_CONSTRUCTIBLE, generator::iterator_proto, with_roots};
use crate::compiler::bytecode::ChunkFlags;
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_CALLABLE, FLAG_CTOR, ObjectKind, ObjHeader, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, Value};
use super::call::{
    CallSite, ERR_MAX_STACK, body_of, bound_function, chunk_is_derived_ctor, closure_flags,
    fail_call, fail_callee, fast_prototype, instance, is_bound_value, is_default_derived_ctor,
    is_host_callable, pop_frame_cleanup, push_from_rust, read_call_args, resolve_bound_new_target,
    settle_code, store_pc, unwind_bound_chain,
};
use super::frame::{
    CLEAR_ON_RETURN, CallFrame, FRAME_IS_CONSTRUCT, FRAME_IS_GUARDED, FRAME_IS_INVOKE,
    FRAME_IS_SAMPLED, FRAME_IS_SUPER, FRAME_IS_TRAP, MAX_CALL_DEPTH, METHOD_GET_DST, NO_RESULT,
    PROMISE_EXEC_DST, PendingCompletion,
};
use super::indexed_ops::Ran;
use super::Vm;
use super::property_errors;
use super::{CallOutcome, OpResult, ReturnOutcome, exception, property, upvalue};
const NEW_TARGET_ATOM: &str = "\0ks_new_target";
const FALLBACK_PROTO_ATOM: &str = "\0ks_new_target_fallback";
const PROTOTYPE_READ_ATOM: &str = "\0ks_new_target_read";
const PROTOTYPE_GETTER_ATOM: &str = "\0ks_new_target_getter";
pub(crate) const PRIVATE_SYMBOL_BIT: u32 = 0x4000_0000;
pub(crate) const PRIVATE_KEY_BIT: u32 = 0x2000_0000;
pub(crate) const BOUND_CHUNK_FLAG: u16 = ChunkFlags::BOUND;
const CTOR_FLAGS: u16 = ChunkFlags::CONSTRUCTOR | ChunkFlags::DERIVED_CTOR;
type Hooks<'a> = &'a mut dyn HostHooks<Vm>;
pub(super) fn fail<T>(message: &str) -> Result<T, JsError> {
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
pub(super) fn hidden_private(vm: &Vm, atom: Atom) -> bool {
    private_raw_atom(atom)
        .is_some_and(|raw| vm.atoms.resolve(raw).is_some_and(|t| t.starts_with('\0')))
}
pub(crate) fn is_user_private(vm: &Vm, atom: Atom) -> bool {
    is_private_key(atom) || (private_raw_atom(atom).is_some() && !hidden_private(vm, atom))
}
fn bound_target(vm: &Vm, header: ObjHeader) -> Option<Value> {
    vm.heap
        .closures
        .get_raw(header.payload as u32)
        .and_then(|data| data.env)
        .map(Value::from_object)
}
pub(crate) fn closure_is_constructor(vm: &mut Vm, id: ObjectId) -> Result<bool, JsError> {
    value_is_constructor(vm, Value::from_object(id))
}
const MAX_PROXY_HOPS: u32 = 1024;
pub(crate) fn value_is_constructor(vm: &mut Vm, value: Value) -> Result<bool, JsError> {
    let mut current = value;
    let mut hops = 0u32;
    loop {
        let Some(id) = current.as_object() else {
            return Ok(false);
        };
        let header = vm.heap.header(id);
        match header.kind {
            ObjectKind::Proxy => {
                hops += 1;
                if hops > MAX_PROXY_HOPS {
                    return Err(JsError::new(ErrorKind::RangeError, ERR_MAX_STACK));
                }
                let Some(proxy) = vm.heap.proxies.get_raw(header.payload as u32) else {
                    return Ok(false);
                };
                current = proxy.target;
            }
            ObjectKind::Closure => {
                if header.flags & FLAG_NON_CONSTRUCTIBLE != 0 {
                    return Ok(false);
                }
                if header.flags & FLAG_BOUND != 0 {
                    let Some(target) = bound_target(vm, header) else {
                        return Ok(false);
                    };
                    current = target;
                    continue;
                }
                let Some(flags) = closure_flags(vm, header) else {
                    return Ok(false);
                };
                const NON_CTOR: u16 = ChunkFlags::ARROW
                    | ChunkFlags::GENERATOR
                    | ChunkFlags::ASYNC
                    | ChunkFlags::METHOD;
                return Ok(flags.0 & NON_CTOR == 0
                    && (header.flags & FLAG_CTOR != 0 || flags.0 & CTOR_FLAGS == 0));
            }
            ObjectKind::NativeFn => {
                return Ok(vm
                    .natives
                    .get(header.aux_u32 as usize)
                    .is_some_and(|n| vm.atoms.resolve(n.name) == Some("Symbol"))
                    || (header.flags & FLAG_CTOR != 0
                        && header.flags & FLAG_NON_CONSTRUCTIBLE == 0));
            }
            ObjectKind::Host => {
                return Ok(
                    header.flags & crate::heap::FLAG_CALLABLE != 0 && header.flags & FLAG_CTOR != 0
                );
            }
            _ => return Ok(false),
        }
    }
}
fn construct_return_error(vm: &mut Vm, frame: CallFrame, error: JsError) -> ReturnOutcome {
    upvalue::close_upvalues(vm, frame.reg_base());
    pop_frame_cleanup(vm, frame);
    let boundary = frame.is_entry() || frame.is_invoke();
    if let Some(caller) = vm.frames.last().copied() {
        if boundary {
            vm.pending_error = Some(error);
            return ReturnOutcome::Finished(Value::UNDEFINED);
        }
        if let OpResult::Caught = exception::raise_error(vm, caller.pc().saturating_sub(1), error) {
            return ReturnOutcome::Resumed;
        }
    } else {
        let _ = exception::raise_error(vm, 0, error);
    }
    ReturnOutcome::Finished(Value::UNDEFINED)
}
fn finish_return(vm: &mut Vm, host: Hooks<'_>, i: usize, f: CallFrame, v: Value) -> ReturnOutcome {
    let caller = (!f.is_entry() && !f.is_invoke()).then(|| vm.frames[i.saturating_sub(1)]);
    pop_frame_cleanup(vm, f);
    if let Some(caller) = caller {
        let ret_dst = f.ret_dst() & !CLEAR_ON_RETURN;
        if ret_dst & METHOD_GET_DST != 0 {
            let slot = caller.reg_base() as usize + usize::from(ret_dst as u8);
            vm.regs[slot] = v;
            return match super::call::finish_method_call(vm, host, ret_dst as u8) {
                Ran::Unhandled => ReturnOutcome::Finished(Value::UNDEFINED),
                _ => ReturnOutcome::Resumed,
            };
        }
        if ret_dst != NO_RESULT && ret_dst & PROMISE_EXEC_DST == 0 {
            vm.regs[caller.reg_base() as usize + usize::from(ret_dst)] = v;
        }
        if f.has_flag(FRAME_IS_SUPER) {
            vm.regs[caller.reg_base() as usize] = v;
        }
    }
    if f.is_entry() {
        ReturnOutcome::Finished(v)
    } else if f.is_invoke() {
        ReturnOutcome::Invoked(v)
    } else {
        ReturnOutcome::Resumed
    }
}
/// Returns from frames that `fast_return` leaves alone. The interpreter loop is the only caller,
/// so without the attribute the compiler could copy all of this into it.
#[inline(never)]
pub(crate) fn return_value(vm: &mut Vm, host: Hooks<'_>, value: Value) -> ReturnOutcome {
    if let Some(outcome) = super::call::finish_round(vm, host, value) {
        return outcome;
    }
    if let Some(outcome) = super::iter::finish_inline_async(vm, host, value) {
        return outcome;
    }
    return_unusual(vm, host, value)
}
/// Ends generators, traps and whatever else has something to do before it returns. Callbacks return
/// all the time and must not pay for the registers that this needs.
#[inline(never)]
fn return_unusual(vm: &mut Vm, host: Hooks<'_>, mut value: Value) -> ReturnOutcome {
    if let Some(outcome) = super::iter::finish_generator(vm, value) {
        return outcome;
    }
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
            .get(frame.reg_base() as usize)
            .copied()
            .unwrap_or_default();
        if !value.is_object() {
            if chunk_is_derived_ctor(vm, frame.chunk()) {
                if !value.is_undefined() {
                    let e = JsError::new(
                        ErrorKind::TypeError,
                        "Derived constructors may only return object or undefined",
                    );
                    return construct_return_error(vm, frame, e);
                }
                if instance.is_empty() {
                    return construct_return_error(vm, frame, super::known_error::missing_super());
                }
            }
            value = instance;
        }
        if frame.has_flag(FRAME_IS_SAMPLED) {
            instance::learn(vm, instance);
        }
    }
    if frame.has_flag(FRAME_IS_TRAP) {
        value = match super::call::finish_trap(vm, frame, value) {
            Ok(answer) => answer,
            Err(error) => return construct_return_error(vm, frame, error),
        };
    }
    upvalue::close_upvalues(vm, frame.reg_base());
    finish_return(vm, host, frame_index, frame, value)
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
    instr_pc: u32,
) -> Result<(), JsError> {
    let ctor = upvalue::create_closure(
        vm,
        vm.frames.len().saturating_sub(1),
        usize::from(child_index),
    )?;
    let ctor_value = Value::from_object(ctor);
    vm.root_temp(ctor_value);
    // A constructor that the class does not have itself was compiled with the span of the class,
    // and that is also the span of this instruction.
    let ctor_chunk = upvalue::closure_chunk(vm.heap.header(ctor));
    let ctor_span = ctor_chunk.and_then(|chunk| {
        if matches!(
            vm.chunks.get(chunk)?.storage,
            crate::compiler::bytecode::ChunkStorage::Lazy(_)
        ) {
            return None;
        }
        vm.chunk_body(chunk).ok().map(|body| body.source_span)
    });
    let implicit = ctor_span.is_some_and(|span| {
        vm.frames
            .last()
            .copied()
            .and_then(|frame| vm.chunk_body(frame.chunk()).ok())
            .is_some_and(|body| body.span_at(instr_pc as usize) == Some(span))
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
            if !value_is_constructor(vm, heritage)? {
                return Err(property_errors::not_a_base_class(vm, heritage));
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
            return Err(property_errors::base_without_prototype(vm, value));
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
    property::define_data_property(vm, host, ctor, proto_atom, proto_value, PropertyFlags::NONE)?;
    upvalue::materialize_closure_meta(vm, ctor)?;
    let ctor_atom = Atom::CONSTRUCTOR;
    let ctor_flags = PropertyFlags::WRITABLE | PropertyFlags::CONFIGURABLE;
    property::define_data_property(vm, host, proto_id, ctor_atom, ctor_value, ctor_flags)?;
    if let Some(slot) = vm.regs.get_mut(base + usize::from(dest_reg)) {
        *slot = ctor_value;
    }
    Ok(())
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
    pub fn construct_value_with_target(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
        callee: Value,
        args: &[Value],
        new_target: Value,
    ) -> Result<Value, JsError> {
        construct_value_with_target(self, host, callee, args, new_target)
    }
}
pub(super) fn rooted_construct(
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
    let host_depth = vm.heap.host_root_depth;
    vm.heap.host_root_depth = 0;
    let outcome = construct_with_target(vm, host, callee, args, new_target, existing);
    vm.heap.host_root_depth = host_depth;
    vm.exit_roots(base);
    let outcome = outcome.map(|value| vm.keep_value(value));
    vm.stress_collect(host);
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
        return Err(super::call_text::not_constructible(vm, callee));
    };
    let header = vm.heap.header(id);
    match header.kind {
        ObjectKind::Closure => {
            if !closure_is_constructor(vm, id)? {
                return Err(super::call_text::not_constructible(vm, callee));
            }
            if header.flags & FLAG_BOUND != 0 {
                return construct_bound(vm, host, id, args, new_target, existing);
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
        _ => Err(super::call_text::not_constructible(vm, callee)),
    }
}
/// Unwinds one or more bound functions before constructing the underlying target.
/// Avoids allocating a throwaway instance or reading `new_target.prototype` twice.
fn construct_bound(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    args: &[Value],
    new_target: Value,
    existing: Option<Value>,
) -> Result<Value, JsError> {
    let header = vm.heap.header(id);
    if header.flags & FLAG_BOUND_ARGS == 0
        && let Some(target) = bound_target(vm, header)
        && !is_bound_value(vm, target)
    {
        vm.charge_work(1)?;
        let effective = if new_target.as_object() == Some(id) {
            target
        } else if is_bound_value(vm, new_target) {
            let Some(first) = bound_function(vm, id) else {
                return Err(JsError::new(
                    ErrorKind::InternalError,
                    "bound function is missing",
                ));
            };
            resolve_bound_new_target(vm, id, &first, new_target)?
        } else {
            new_target
        };
        return with_roots(vm, |vm| {
            vm.root_temp(target);
            vm.root_temp(effective);
            construct_with_target(vm, host, target, args, effective, existing)
        });
    }
    let Some(first) = bound_function(vm, id) else {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "bound function is missing",
        ));
    };
    let unwound = unwind_bound_chain(vm, first, id, new_target, args.len(), |_vm, out| {
        out.extend_from_slice(args);
        Ok(())
    })?;
    with_roots(vm, |vm| {
        vm.root_temp(unwound.target);
        vm.root_temp(unwound.new_target);
        for &arg in &unwound.args {
            vm.root_temp(arg);
        }
        construct_with_target(
            vm,
            host,
            unwound.target,
            &unwound.args,
            unwound.new_target,
            existing,
        )
    })
}
/// Reading `prototype` can revoke a Proxy. The default prototype then has no realm to come from.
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
    if let Some(value) = vm.hidden_global(atom) {
        return value;
    }
    let getter = vm.register_native(atom, new_target_prototype_getter);
    vm.declare_hidden(atom, getter);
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
    context_header.flags = header.flags & !crate::heap::FLAG_IS_PROTO;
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
        return Err(super::call_text::not_constructible(vm, callee));
    }
    let Some(native) = vm.natives.get(header.aux_u32 as usize).copied() else {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "native function is missing",
        ));
    };
    debug_assert!(
        native.magic_fn.is_none(),
        "magic native functions are not constructible"
    );
    let needs_context = new_target.to_bits() != callee.to_bits();
    if needs_context {
        let Some(callee_id) = callee.as_object() else {
            return Err(super::call_text::not_constructible(vm, callee));
        };
        return with_roots(vm, |vm| {
            let context = new_target_context(vm, host, callee_id, header, new_target)?;
            vm.root_temp(context);
            let result = native.invoke(vm, host, context, args)?;
            vm.root_temp(result);
            let read_atom = vm.atoms.intern(PROTOTYPE_READ_ATOM);
            let read = property::get_property(vm, host, context, read_atom)?;
            if read.as_bool() != Some(true) {
                apply_new_target_prototype(vm, host, result, new_target)?;
            }
            Ok(result)
        });
    }
    let result = native.invoke(vm, host, callee, args)?;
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
        if proxy.revoked {
            break;
        }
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
fn closure_chunk_of(vm: &Vm, callee: ObjectId) -> Result<ChunkId, JsError> {
    upvalue::closure_chunk(vm.heap.header(callee))
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "closure has no chunk"))
}
fn construct_closure(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    mut callee: ObjectId,
    args: &[Value],
    new_target: Value,
    existing: Option<Value>,
) -> Result<Value, JsError> {
    if args.len() > usize::from(u16::MAX) {
        return Err(JsError::new(ErrorKind::RangeError, ERR_MAX_STACK));
    }
    let mut chunk = closure_chunk_of(vm, callee)?;
    while is_default_derived_ctor(vm, callee, chunk) {
        vm.charge_work(1)?;
        let Some(parent_id) = vm.heap.header(callee).proto else {
            return Err(JsError::new(ErrorKind::TypeError, "no super constructor"));
        };
        let parent = Value::from_object(parent_id);
        let parent_header = vm.heap.header(parent_id);
        if parent_header.kind != ObjectKind::Closure || parent_header.flags & FLAG_BOUND != 0 {
            return construct_with_target(vm, host, parent, args, new_target, existing);
        }
        if !closure_is_constructor(vm, parent_id)? {
            return Err(super::call_text::not_constructible(vm, parent));
        }
        callee = parent_id;
        chunk = closure_chunk_of(vm, callee)?;
    }
    let header = vm.heap.header(callee);
    let dynamic = crate::heap::FLAG_DYNAMIC_CTOR;
    let dynamic_ctor = header.flags & (dynamic | crate::builtins::function::FLAG_BOUND) == dynamic;
    if vm.frames.len() >= MAX_CALL_DEPTH {
        return Err(JsError::new(
            ErrorKind::RangeError,
            "Maximum call stack size exceeded",
        ));
    }
    let derived = body_of(vm, chunk)?.flags.has(ChunkFlags::DERIVED_CTOR);
    let (this, sampled) = if derived {
        (existing.unwrap_or(Value::EMPTY), FRAME_IS_SAMPLED)
    } else if let Some(existing) = existing {
        (existing, FRAME_IS_SAMPLED)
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
        instance::create(vm, proto)
    };
    let flags = FRAME_IS_INVOKE | FRAME_IS_CONSTRUCT | FRAME_IS_GUARDED | sampled;
    push_from_rust(vm, chunk, callee, flags, this, args)?;
    if new_target.as_object() != Some(callee) {
        let Some(index) = exception::ensure_cold_frame(vm, vm.frames.len() - 1) else {
            return Err(crate::error::range_error(
                "Maximum call stack size exceeded",
            ));
        };
        vm.cold_frames[usize::from(index)].new_target = new_target;
    }
    vm.run_to_completion_guarded(host)
}
#[optimize(size)]
fn pop_frame_tail(vm: &mut Vm, frame: CallFrame) {
    if vm.open_upvals_top >= frame.reg_base() {
        upvalue::close_upvalues(vm, frame.reg_base());
    }
    pop_frame_cleanup(vm, frame);
}
/// Pops the top frame after unwinding without delivering a value.
pub(crate) fn pop_frame_for_unwind(vm: &mut Vm) {
    let Some(frame) = vm.frames.last().copied() else {
        return;
    };
    super::iter::abandon_generator(vm, frame);
    if frame.has_flag(FRAME_IS_TRAP) {
        super::call::drop_note(vm);
    }
    pop_frame_tail(vm, frame);
}
/// Pops the top frame after a Rust panic caught by the unwind guard.
pub(crate) fn pop_frame_after_panic(vm: &mut Vm) {
    let Some(frame) = vm.frames.last().copied() else {
        return;
    };
    pop_frame_tail(vm, frame);
}
#[cold]
#[inline(never)]
pub(super) fn call_unusual(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    called: Value,
    site: CallSite,
) -> u32 {
    let header = vm.heap.header(callee);
    store_pc(vm, site.resume_pc);
    let this = vm.regs.get(site.window() + 1).copied().unwrap_or_default();
    let args = read_call_args(vm, site.window() + 2, site.argc);
    let result = match header.kind {
        ObjectKind::Host if is_host_callable(&header) => {
            host.host_call(vm, header.host_handle(), this, &args)
        }
        ObjectKind::Proxy if header.flags & FLAG_CALLABLE != 0 => {
            crate::builtins::proxy::proxy_apply(vm, host, callee, this, &args)
        }
        _ => {
            let outcome = fail_callee(vm, site.instr_pc, called);
            return settle_code(vm, site.window(), outcome);
        }
    };
    match result {
        Ok(value) => settle_code(vm, site.window(), CallOutcome::Value(value)),
        Err(error) => {
            let outcome = fail_call(vm, site.instr_pc, error);
            settle_code(vm, site.window(), outcome)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::String;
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
