// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Explicit Resource Management: `SuppressedError`, `DisposableStack`, and
//! `AsyncDisposableStack`.

use crate::atom::Atom;
#[cfg(feature = "local-disposable")]
use crate::builtins::meta::{MethodImpl, MethodSpec, define_method_native, install_methods};
#[cfg(feature = "local-disposable")]
use crate::builtins::prelude::{CaptureMode, PreludeOutput, PreludeSpec};
#[cfg(feature = "local-disposable")]
use crate::builtins::symbol::{SYMBOL_ASYNC_DISPOSE, SYMBOL_DISPOSE, SYMBOL_TO_STRING_TAG};
use crate::error::ErrorKind;
#[cfg(feature = "local-disposable")]
use crate::error::error_parts;
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
#[cfg(feature = "local-disposable")]
use crate::value::SymbolId;
use crate::value::{ObjectId, ShapeId, Value};
#[cfg(feature = "local-disposable")]
use crate::vm::{NativeFnPtr, set_element};
use crate::vm::{Vm, get_property};

use super::object::{define_data, get_global};
#[cfg(feature = "local-disposable")]
use super::object::{add_accessor, own_entry};
#[cfg(feature = "local-disposable")]
use super::proxy::is_callable_value;
#[cfg(feature = "local-disposable")]
use super::{FALSE, TRUE, array_get, array_len, make_array};
use super::{R, alloc_proto, arg, ctor, err, fresh_object, sval, to_text, with_roots};

#[rustfmt::skip]
mod imp {
use super::*;

const HIDDEN: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
const NONE: PropertyFlags = PropertyFlags::NONE;

#[cfg(feature = "local-disposable")]
const KEY_SYNC: &str = "__ks_disposable_sync_key";
#[cfg(feature = "local-disposable")]
const KEY_ASYNC: &str = "__ks_disposable_async_key";

#[cfg(feature = "local-disposable")]
#[derive(Clone, Copy)]
enum StackKind {
    Sync,
    Async,
}

#[cfg(feature = "local-disposable")]
impl StackKind {
    fn key(self) -> &'static str {
        match self { Self::Sync => KEY_SYNC, Self::Async => KEY_ASYNC }
    }
    fn name(self) -> &'static str {
        match self { Self::Sync => "DisposableStack", Self::Async => "AsyncDisposableStack" }
    }
    fn disposed_message(self) -> String {
        let mut message = String::with_capacity(self.name().len() + 12);
        message.push_str(self.name());
        message.push_str(" is disposed");
        message
    }
    fn index(self) -> usize { match self { Self::Sync => 0, Self::Async => 1 } }
}
#[cfg(feature = "local-disposable")]
const HELPER_DISPOSE: &str = "__ks_disposable_dispose_helper";
#[cfg(feature = "local-disposable")]
const HELPER_ASYNC: &str = "__ks_disposable_async_helper";
#[cfg(feature = "local-disposable")]
const HELPER_RESOLVE: &str = "__ks_disposable_resolve_helper";
#[cfg(feature = "local-disposable")]
const HELPER_REJECT: &str = "__ks_disposable_reject_helper";

#[cfg(feature = "local-disposable")]
/// Where the install-time intrinsics wait for the first dispose call.
const CAPTURED: &str = "\0ks_disposable_captured";

#[cfg(feature = "local-disposable")]
/// The intrinsics the prelude reads, as paths from the global object. They are read while the
/// realm is built, because a page can replace all of them before it disposes anything.
const DISPOSABLE_PATHS: [&[&str]; 5] = [
    &[KEY_SYNC],
    &["Symbol", "dispose"],
    &["Promise"],
    &["SuppressedError"],
    &["TypeError"],
];

#[cfg(feature = "local-disposable")]
const DISPOSABLE_PRELUDE: &str = concat!(
    r#"(function(syncKey,disposeSymbol,PromiseCtor,SuppressedErrorCtor,TypeErrorCtor){"use stri"#,
    r#"ct";function dispose(){if(this==null)throw new TypeErrorCtor("DisposableStack.prototype."#,
    r#"dispose called on incompatible receiver");var state=this[syncKey];if(!state){throw new T"#,
    r#"ypeErrorCtor("DisposableStack.prototype.dispose called on incompatible receiver");}if(st"#,
    r#"ate[0])return undefined;state[0]=true;var resources=state[1];var completion;var hasError"#,
    r#"=false;for(var i=resources.length-1;i>=0;i--){var resource=resources[i];var method=resou"#,
    r#"rce[1];if(method===undefined)continue;try{if(resource[2])method(resource[3]);else method"#,
    r#".call(resource[0]);}catch(error){if(hasError)completion=new SuppressedErrorCtor(error,co"#,
    r#"mpletion);else{hasError=true;completion=error;}}}if(hasError)throw completion;return und"#,
    r#"efined;}function disposeAsync(resources){return new PromiseCtor(function(resolve,reject)"#,
    r#"{var completion;var hasError=false;function record(error){if(hasError)completion=new Sup"#,
    r#"pressedErrorCtor(error,completion);else{hasError=true;completion=error;}}function finish"#,
    r#"(){if(hasError)reject(completion);else resolve(undefined);}function step(index){while(in"#,
    r#"dex>=0){var resource=resources[index];var method=resource[1];index=index-1;var syncMetho"#,
    r#"d=!resource[2]&&resource[4]===disposeSymbol;var result;if(method===undefined){result=und"#,
    r#"efined;}else{try{if(resource[2])result=method(resource[3]);else result=method.call(resou"#,
    r#"rce[0]);}catch(error){record(error);if(!syncMethod)continue;PromiseCtor.resolve(undefine"#,
    r#"d).then(function(){step(index);});return;}if(syncMethod)result=undefined;}PromiseCtor.re"#,
    r#"solve(result).then(function(){step(index);},function(error){record(error);step(index);})"#,
    r#";return;}finish();}step(resources.length-1);});}function resolveUndefined(){return Promi"#,
    r#"seCtor.resolve(undefined);}function rejectType(message){return PromiseCtor.reject(new Ty"#,
    r#"peErrorCtor(message));}return[dispose,disposeAsync,resolveUndefined,rejectType];})"#
);

#[cfg(feature = "local-disposable")]
const DISPOSABLE_OUTPUTS: [PreludeOutput; 4] = [
    PreludeOutput::Index { index: 0, name: HELPER_DISPOSE, hidden: false },
    PreludeOutput::Index { index: 1, name: HELPER_ASYNC, hidden: false },
    PreludeOutput::Index { index: 2, name: HELPER_RESOLVE, hidden: false },
    PreludeOutput::Index { index: 3, name: HELPER_REJECT, hidden: false },
];

#[cfg(feature = "local-disposable")]
const DISPOSABLE_SPEC: PreludeSpec = PreludeSpec {
    source: DISPOSABLE_PRELUDE,
    capture: CaptureMode::Paths {
        intrinsics: &DISPOSABLE_PATHS,
        extras: &[],
    },
    captured: CAPTURED,
    prefix: &[],
    outputs: &DISPOSABLE_OUTPUTS,
    result_name: "",
    result_hidden: false,
};

fn atom(vm: &mut Vm, name: &str) -> Atom { vm.atoms.intern(name) }

#[cfg(feature = "local-disposable")]
#[optimize(size)]
fn hidden_key(vm: &mut Vm, global: &str) -> R<Atom> {
    let name = atom(vm, global);
    let symbol = vm.global_binding(name).and_then(|binding| binding.value.as_symbol())
        .ok_or_else(|| err(ErrorKind::InternalError, "disposable state key is missing"))?;
    Ok(Atom::from_symbol(symbol))
}

#[cfg(feature = "local-disposable")]
#[optimize(size)]
fn hidden_fn(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, global: &str) -> R<Value> {
    let name = atom(vm, global);
    if let Some(binding) = vm.global_binding(name) {
        return Ok(binding.value);
    }
    ensure_prelude(vm, host)?;
    vm.global_binding(name).map(|binding| binding.value).ok_or_else(|| err(ErrorKind::InternalError, "disposable helper is missing"))
}

#[cfg(feature = "local-disposable")]
/// Creates a symbol that page code cannot name.
fn hidden_symbol(vm: &mut Vm, description: &str) -> Value {
    let description = vm.heap.strings.intern_str(description);
    Value::from_symbol(vm.heap.alloc_symbol(Some(description), false))
}

#[cfg(feature = "local-disposable")]
/// The prelude is long and few pages dispose anything, so the first dispose compiles it.
#[optimize(size)]
fn ensure_prelude(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> R<()> {
    let dispose_atom = atom(vm, HELPER_DISPOSE);
    if vm.global_binding(dispose_atom).is_some() {
        return Ok(());
    }
    DISPOSABLE_SPEC.ensure(vm, host)?;
    Ok(())
}

#[cfg(feature = "local-disposable")]
fn root_call_args(vm: &mut Vm, this: Value, args: &[Value]) {
    vm.root_temp(this);
    for &arg in args { vm.root_temp(arg); }
}

#[cfg(feature = "local-disposable")]
#[optimize(size)]
fn sync_dispose_entry(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        root_call_args(vm, this, args);
        let dispose = hidden_fn(vm, host, HELPER_DISPOSE)?;
        vm.root_temp(dispose);
        vm.call_value(dispose, this, args, host)
    })
}

#[cfg(feature = "local-disposable")]
#[optimize(size)]
fn async_dispose_entry(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        root_call_args(vm, this, args);
        ensure_prelude(vm, host)?;
        async_dispose_async(vm, host, this, args)
    })
}

fn intrinsic_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str) -> R<Option<ObjectId>> {
    let Some(ctor) = get_global(vm, name) else { return Ok(None); };
    let proto_atom = atom(vm, "prototype");
    Ok(get_property(vm, host, ctor, proto_atom)?.as_object())
}

#[optimize(size)]
fn ctor_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, callee: Value, name: &str) -> R<ObjectId> {
    let proto_atom = atom(vm, "prototype");
    if let Some(id) = callee.as_object()
        && vm.heap.kind_of(id) == ObjectKind::NativeFn
        && let Some(proto) = get_property(vm, host, callee, proto_atom)?.as_object()
    {
        return Ok(proto);
    }
    intrinsic_proto(vm, host, name)?.or(vm.intrinsics.object_proto).ok_or_else(|| err(ErrorKind::InternalError, "missing intrinsic prototype"))
}

#[cfg(feature = "local-disposable")]
fn state_slot(vm: &mut Vm, this: Value, key_global: &str) -> R<Option<ObjectId>> {
    let Some(id) = this.as_object() else { return Ok(None); };
    let key = hidden_key(vm, key_global)?;
    Ok(own_entry(vm, id, key).and_then(|entry| entry.value.as_object()))
}

#[cfg(feature = "local-disposable")]
#[optimize(size)]
fn attach_state(vm: &mut Vm, object: ObjectId, key_global: &str) -> R<ObjectId> {
    with_roots(vm, |vm| {
        let resources = make_array(vm, &[])?;
        vm.root_temp(resources);
        let state = make_array(vm, &[FALSE, resources])?;
        vm.root_temp(state);
        let key = hidden_key(vm, key_global)?;
        let _ = define_data(vm, object, key, state, NONE)?;
        state.as_object().ok_or_else(|| err(ErrorKind::InternalError, "invalid disposable state"))
    })
}

#[cfg(feature = "local-disposable")]
#[optimize(size)]
fn require_state(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, key_global: &str, ctor_name: &str) -> R<ObjectId> {
    if let Some(state) = state_slot(vm, this, key_global)? { return Ok(state); }
    let Some(id) = this.as_object() else {
        return Err(error_parts(ErrorKind::TypeError, &[ctor_name, " method called on incompatible receiver"]));
    };
    if id != vm.global_object.unwrap_or(id)
        && let Some(proto) = intrinsic_proto(vm, host, ctor_name)?
        && id != proto
    {
        let mut current = id;
        while let Some(next) = vm.heap.header(current).proto {
            if next == proto { return attach_state(vm, id, key_global); }
            current = next;
        }
    }
    Err(error_parts(ErrorKind::TypeError, &[ctor_name, " method called on incompatible receiver"]))
}

#[cfg(feature = "local-disposable")]
fn disposed_flag(vm: &mut Vm, state: ObjectId) -> bool {
    array_get(vm, state, 0).as_bool().unwrap_or(false)
}

#[cfg(feature = "local-disposable")]
fn resources_of(vm: &mut Vm, state: ObjectId) -> R<ObjectId> {
    array_get(vm, state, 1).as_object().ok_or_else(|| err(ErrorKind::InternalError, "invalid disposable resource list"))
}

#[cfg(feature = "local-disposable")]
#[optimize(size)]
fn mark_disposed(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, state: ObjectId) -> R<()> {
    with_roots(vm, |vm| {
        let value = Value::from_object(state);
        vm.root_temp(value);
        let _ = set_element(vm, host, value, Value::from_i32(0), TRUE, false)?;
        Ok(())
    })
}

#[cfg(feature = "local-disposable")]
struct Resource {
    receiver: Value,
    method: Value,
    adopted: bool,
    value: Value,
    key: Value,
}

#[cfg(feature = "local-disposable")]
#[optimize(size)]
fn push_resource(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, resources: ObjectId, resource: Resource) -> R<()> {
    with_roots(vm, |vm| {
        let Resource { receiver, method, adopted, value, key } = resource;
        for item in [receiver, method, value, key] { vm.root_temp(item); }
        let flag = if adopted { TRUE } else { FALSE };
        let record = make_array(vm, &[receiver, method, flag, value, key])?;
        vm.root_temp(record);
        let target = Value::from_object(resources);
        vm.root_temp(target);
        let _ = set_element(vm, host, target, Value::from_i32(array_len(vm, resources) as i32), record, false)?;
        Ok(())
    })
}

#[cfg(feature = "local-disposable")]
#[optimize(size)]
fn get_method(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value, symbol: SymbolId) -> R<Option<Value>> {
    let method = get_property(vm, host, value, Atom::from_symbol(symbol))?;
    if method.is_nullish() { return Ok(None); }
    if !is_callable_value(vm, method) {
        return Err(err(ErrorKind::TypeError, "dispose method is not callable"));
    }
    Ok(Some(method))
}

#[cfg(feature = "local-disposable")]
#[optimize(size)]
fn live_state(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, kind: StackKind) -> R<ObjectId> {
    let state = require_state(vm, host, this, kind.key(), kind.name())?;
    if disposed_flag(vm, state) {
        return Err(err(ErrorKind::ReferenceError, &kind.disposed_message()));
    }
    Ok(state)
}

#[cfg(feature = "local-disposable")]
#[optimize(size)]
fn alloc_stack(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, kind: StackKind) -> R<Value> {
    with_roots(vm, |vm| {
        if let Some(id) = this.as_object() {
            if vm.heap.kind_of(id) == ObjectKind::NativeFn {
                let proto = ctor_proto(vm, host, this, kind.name())?;
                let object = fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, Some(proto));
                let value = Value::from_object(object);
                vm.root_temp(value);
                attach_state(vm, object, kind.key())?;
                return Ok(value);
            }
            if vm.global_object != Some(id) {
                vm.root_temp(this);
                if state_slot(vm, this, kind.key())?.is_none() { attach_state(vm, id, kind.key())?; }
                return Ok(this);
            }
        }
        Err(error_parts(ErrorKind::TypeError, &[kind.name(), " requires 'new'"]))
    })
}

#[cfg(feature = "local-disposable")]
fn stack_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value], kind: StackKind) -> R<Value> {
    alloc_stack(vm, host, this, kind)
}

#[cfg(feature = "local-disposable")]
fn disposed_getter(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value], kind: StackKind) -> R<Value> {
    let state = require_state(vm, host, this, kind.key(), kind.name())?;
    Ok(if disposed_flag(vm, state) { TRUE } else { FALSE })
}

#[cfg(feature = "local-disposable")]
#[optimize(size)]
fn use_common(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], kind: StackKind) -> R<Value> {
    with_roots(vm, |vm| {
        let state = live_state(vm, host, this, kind)?;
        let value = arg(args, 0);
        vm.root_temp(value);
        let resources = resources_of(vm, state)?;
        if value.is_nullish() {
            if matches!(kind, StackKind::Async) {
                push_resource(vm, host, resources, Resource { receiver: Value::UNDEFINED, method: Value::UNDEFINED, adopted: false, value: Value::UNDEFINED, key: Value::UNDEFINED })?;
            }
            return Ok(value);
        }
        if value.as_object().is_none() { return Err(error_parts(ErrorKind::TypeError, &[kind.name(), " value is not an object"])); }
        let symbols: &[SymbolId] = match kind {
            StackKind::Sync => &[SYMBOL_DISPOSE],
            StackKind::Async => &[SYMBOL_ASYNC_DISPOSE, SYMBOL_DISPOSE],
        };
        let mut found = None;
        for &symbol in symbols {
            if let Some(method) = get_method(vm, host, value, symbol)? { found = Some((method, symbol)); break; }
        }
        let Some((method, chosen)) = found else {
            let message = if matches!(kind, StackKind::Sync) { "value has no [Symbol.dispose] method" } else { "value has no dispose method" };
            return Err(err(ErrorKind::TypeError, message));
        };
        vm.root_temp(method);
        push_resource(vm, host, resources, Resource {
            receiver: value, method, adopted: false, value: Value::UNDEFINED, key: Value::from_symbol(chosen),
        })?;
        Ok(value)
    })
}

#[cfg(feature = "local-disposable")]
#[optimize(size)]
fn defer_or_adopt(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], kind: StackKind, adopted: bool) -> R<Value> {
    with_roots(vm, |vm| {
        let state = live_state(vm, host, this, kind)?;
        let value = if adopted { arg(args, 0) } else { Value::UNDEFINED };
        let on_dispose = if adopted { arg(args, 1) } else { arg(args, 0) };
        vm.root_temp(value);
        vm.root_temp(on_dispose);
        if !is_callable_value(vm, on_dispose) {
            return Err(err(ErrorKind::TypeError, "onDispose is not callable"));
        }
        let resources = resources_of(vm, state)?;
        push_resource(vm, host, resources, Resource {
            receiver: Value::UNDEFINED, method: on_dispose, adopted,
            value, key: Value::UNDEFINED,
        })?;
        Ok(if adopted { value } else { Value::UNDEFINED })
    })
}

#[cfg(feature = "local-disposable")]
fn adopt_common(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], kind: StackKind) -> R<Value> {
    defer_or_adopt(vm, host, this, args, kind, true)
}

#[cfg(feature = "local-disposable")]
fn defer_common(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value], kind: StackKind) -> R<Value> {
    defer_or_adopt(vm, host, this, args, kind, false)
}

#[cfg(feature = "local-disposable")]
#[optimize(size)]
fn move_common(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
    kind: StackKind,
) -> R<Value> {
    with_roots(vm, |vm| {
        let state = live_state(vm, host, this, kind)?;
        let old_state_val = Value::from_object(state);
        vm.root_temp(old_state_val);
        let old_resources_val = Value::from_object(resources_of(vm, state)?);
        vm.root_temp(old_resources_val);
        let fresh_resources = make_array(vm, &[])?;
        vm.root_temp(fresh_resources);
        let proto = intrinsic_proto(vm, host, kind.name())?.or(vm.intrinsics.object_proto).ok_or_else(|| err(ErrorKind::InternalError, "missing intrinsic prototype"))?;
        let object = fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, Some(proto));
        let new_stack = Value::from_object(object);
        vm.root_temp(new_stack);
        let new_state = make_array(vm, &[FALSE, old_resources_val])?;
        vm.root_temp(new_state);
        let hidden = hidden_key(vm, kind.key())?;
        let _ = define_data(vm, object, hidden, new_state, NONE)?;
        let _ = set_element(vm, host, old_state_val, Value::from_i32(0), TRUE, false)?;
        let _ = set_element(vm, host, old_state_val, Value::from_i32(1), fresh_resources, false)?;
        Ok(new_stack)
    })
}

#[cfg(feature = "local-disposable")]
macro_rules! stack_entry {
    ($name:ident, $kind:ident, $body:ident) => {
        fn $name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
            $body(vm, host, this, args, StackKind::$kind)
        }
    };
}

#[cfg(feature = "local-disposable")]
stack_entry!(sync_ctor, Sync, stack_ctor);
#[cfg(feature = "local-disposable")]
stack_entry!(async_ctor, Async, stack_ctor);
#[cfg(feature = "local-disposable")]
stack_entry!(sync_disposed, Sync, disposed_getter);
#[cfg(feature = "local-disposable")]
stack_entry!(async_disposed, Async, disposed_getter);
#[cfg(feature = "local-disposable")]
stack_entry!(sync_use, Sync, use_common);
#[cfg(feature = "local-disposable")]
stack_entry!(async_use, Async, use_common);
#[cfg(feature = "local-disposable")]
stack_entry!(sync_adopt, Sync, adopt_common);
#[cfg(feature = "local-disposable")]
stack_entry!(async_adopt, Async, adopt_common);
#[cfg(feature = "local-disposable")]
stack_entry!(sync_defer, Sync, defer_common);
#[cfg(feature = "local-disposable")]
stack_entry!(async_defer, Async, defer_common);
#[cfg(feature = "local-disposable")]
stack_entry!(sync_move, Sync, move_common);
#[cfg(feature = "local-disposable")]
stack_entry!(async_move, Async, move_common);

#[cfg(feature = "local-disposable")]
#[optimize(size)]
fn async_dispose_async(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        let state = match require_state(vm, host, this, KEY_ASYNC, "AsyncDisposableStack") {
            Ok(state) => state,
            Err(_) => {
                let helper = hidden_fn(vm, host, HELPER_REJECT)?;
                let message = sval(vm, "AsyncDisposableStack.prototype.disposeAsync called on incompatible receiver");
                vm.root_temp(message);
                return vm.call_value(helper, Value::UNDEFINED, &[message], host);
            }
        };
        vm.root_temp(Value::from_object(state));
        if disposed_flag(vm, state) {
            let helper = hidden_fn(vm, host, HELPER_RESOLVE)?;
            return vm.call_value(helper, Value::UNDEFINED, &[], host);
        }
        mark_disposed(vm, host, state)?;
        let resources = resources_of(vm, state)?;
        let resources_val = Value::from_object(resources);
        vm.root_temp(resources_val);
        let helper = hidden_fn(vm, host, HELPER_ASYNC)?;
        vm.call_value(helper, Value::UNDEFINED, &[resources_val], host)
    })
}

#[optimize(size)]
fn suppressed_error_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        let error = arg(args, 0); let suppressed = arg(args, 1); let message = arg(args, 2);
        vm.root_temp(error); vm.root_temp(suppressed); vm.root_temp(message);
        let constructing = crate::builtins::number::is_construct_call(vm, this, suppressed_error_ctor);
        let class = if constructing { this } else { Value::UNDEFINED };
        let proto = ctor_proto(vm, host, class, "SuppressedError")?;
        let object = fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class2, ShapeId::EMPTY, Some(proto));
        let value = Value::from_object(object);
        vm.root_temp(value);
        crate::builtins::error::stack::capture(vm, object);
        let message_text = if message.is_undefined() { None } else { Some(to_text(vm, host, message)?) };
        if let Some(text) = &message_text {
            let message_value = sval(vm, text);
            vm.root_temp(message_value);
            let key = atom(vm, "message");
            let _ = define_data(vm, object, key, message_value, HIDDEN)?;
            if let Some(text) = message_value.as_string() { crate::builtins::error::stack::set_message(vm, object, text); }
        }
        let key = atom(vm, "error");
        let _ = define_data(vm, object, key, error, HIDDEN)?;
        let key = atom(vm, "suppressed");
        let _ = define_data(vm, object, key, suppressed, HIDDEN)?;
        Ok(value)
    })
}

#[optimize(size)]
#[inline(never)]
fn install_suppressed_error(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let Some(object_proto) = vm.intrinsics.object_proto else { return; };
    let error_proto = vm.intrinsics.error_proto.unwrap_or(object_proto);
    let proto = alloc_proto(vm, Some(error_proto));
    let proto_value = Value::from_object(proto);
    vm.root_temp(proto_value);
    let ctor_value = ctor(vm, host, "SuppressedError", suppressed_error_ctor, None);
    vm.root_temp(ctor_value);
    if let Some(ctor_id) = ctor_value.as_object() {
        let proto_atom = atom(vm, "prototype");
        let _ = define_data(vm, ctor_id, proto_atom, proto_value, NONE);
        if let Some(error_ctor) = get_global(vm, "Error").and_then(|value| value.as_object()) {
            let mut header = vm.heap.header(ctor_id);
            header.proto = Some(error_ctor);
            vm.heap.set_header(ctor_id, &header);
        }
    }
    let ctor_atom = atom(vm, "constructor");
    let _ = define_data(vm, proto, ctor_atom, ctor_value, HIDDEN);
    let name = sval(vm, "SuppressedError"); vm.root_temp(name);
    let name_atom = atom(vm, "name");
    let _ = define_data(vm, proto, name_atom, name, HIDDEN);
    let message = sval(vm, ""); vm.root_temp(message);
    let message_atom = atom(vm, "message");
    let _ = define_data(vm, proto, message_atom, message, HIDDEN);
}

#[cfg(feature = "local-disposable")]
const STACK_CTORS: [NativeFnPtr; 2] = [sync_ctor, async_ctor];
#[cfg(feature = "local-disposable")]
const SYNC_STACK_METHODS: [MethodSpec; 4] = [
    MethodSpec::named("use", sync_use, 1),
    MethodSpec::named("adopt", sync_adopt, 2),
    MethodSpec::named("defer", sync_defer, 1),
    MethodSpec::named("move", sync_move, 0),
];
#[cfg(feature = "local-disposable")]
const ASYNC_STACK_METHODS: [MethodSpec; 4] = [
    MethodSpec::named("use", async_use, 1),
    MethodSpec::named("adopt", async_adopt, 2),
    MethodSpec::named("defer", async_defer, 1),
    MethodSpec::named("move", async_move, 0),
];
#[cfg(feature = "local-disposable")]
const STACK_DISPOSE: [(&str, NativeFnPtr, SymbolId, NativeFnPtr); 2] = [
    ("dispose", sync_dispose_entry, SYMBOL_DISPOSE, sync_disposed),
    ("disposeAsync", async_dispose_entry, SYMBOL_ASYNC_DISPOSE, async_disposed),
];

#[cfg(feature = "local-disposable")]
#[optimize(size)]
#[inline(never)]
fn install_stack(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, kind: StackKind) {
    let Some(object_proto) = vm.intrinsics.object_proto else { return; };
    let proto = alloc_proto(vm, Some(object_proto));
    let proto_value = Value::from_object(proto);
    vm.root_temp(proto_value);
    let name = kind.name();
    let ctor_value = ctor(vm, host, name, STACK_CTORS[kind.index()], None);
    vm.root_temp(ctor_value);
    if let Some(ctor_id) = ctor_value.as_object() {
        let proto_atom = atom(vm, "prototype");
        let _ = define_data(vm, ctor_id, proto_atom, proto_value, NONE);
    }
    let ctor_atom = atom(vm, "constructor");
    let _ = define_data(vm, proto, ctor_atom, ctor_value, HIDDEN);
    let methods: &[MethodSpec] = match kind {
        StackKind::Sync => &SYNC_STACK_METHODS,
        StackKind::Async => &ASYNC_STACK_METHODS,
    };
    install_methods(vm, host, proto_value, methods);
    let (dispose_name, dispose_func, dispose_symbol, disposed_fn) = STACK_DISPOSE[kind.index()];
    let dispose_atom = atom(vm, dispose_name);
    let Some(dispose_id) =
        define_method_native(vm, dispose_atom, dispose_name, MethodImpl::Direct(dispose_func), 0)
    else {
        return;
    };
    let dispose = Value::from_object(dispose_id);
    let _ = define_data(vm, proto, dispose_atom, dispose, HIDDEN);
    let _ = define_data(vm, proto, Atom::from_symbol(dispose_symbol), dispose, HIDDEN);
    add_accessor(vm, proto_value, "disposed", Some(disposed_fn), None);
    let tag = sval(vm, name); vm.root_temp(tag);
    let _ = define_data(vm, proto, Atom::from_symbol(SYMBOL_TO_STRING_TAG), tag, PropertyFlags::CONFIGURABLE);
}

/// Installs `SuppressedError` and, with `local-disposable`, the disposable stacks.
#[optimize(size)]
#[inline(never)]
pub(crate) fn install_disposable_builtins(vm: &mut Vm) {
    let mut host = crate::DefaultHost;
    let base = vm.enter_roots();
    install_suppressed_error(vm, &mut host);
    #[cfg(feature = "local-disposable")]
    {
        let sync_key = hidden_symbol(vm, "ks.DisposableStack.state"); vm.root_temp(sync_key);
        let async_key = hidden_symbol(vm, "ks.AsyncDisposableStack.state"); vm.root_temp(async_key);
        let sync_atom = atom(vm, KEY_SYNC); let async_atom = atom(vm, KEY_ASYNC);
        vm.declare_global(sync_atom, sync_key, true);
        vm.declare_global(async_atom, async_key, true);
        DISPOSABLE_SPEC.capture(vm, &mut host).expect("disposable intrinsics");
        install_stack(vm, &mut host, StackKind::Sync);
        install_stack(vm, &mut host, StackKind::Async);
        vm.heap.shapes.bump_all_proto_epochs();
    }
    vm.exit_roots(base);
}
}

pub(crate) use imp::install_disposable_builtins;

#[cfg(test)]
mod tests {
    use crate::Engine;

    fn eval(source: &str) -> String {
        let mut engine = Engine::new().expect("engine");
        super::install_disposable_builtins(&mut engine.realm_mut().vm);
        engine
            .eval_script(source)
            .unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[cfg(feature = "local-disposable")]
    fn eval_settled(setup: &str, query: &str) -> String {
        let mut engine = Engine::new().expect("engine");
        super::install_disposable_builtins(&mut engine.realm_mut().vm);
        engine.eval_script(setup).expect("setup");
        engine.eval_script(query).expect("query")
    }

    #[cfg(feature = "local-disposable")]
    #[test]
    fn async_dispose_awaits_once_per_resource_and_discards_sync_results() {
        let null_setup = r#"var seq = [];
            var s = new AsyncDisposableStack();
            s.use(null);
            Promise.all([
              Promise.resolve().then(function(){return 0;}).then(function(){seq.push('job 1');}),
              s.disposeAsync().then(function(){seq.push('dispose');}),
              Promise.resolve().then(function(){return 0;}).then(function(){seq.push('job 2');})
            ]);
            "ok";"#;
        let undefined_setup = null_setup.replace("s.use(null);", "s.use(undefined);");
        let empty_setup = r#"var seq = [];
            var s = new AsyncDisposableStack();
            Promise.all([
              Promise.resolve().then(function(){seq.push('job 1');}),
              s.disposeAsync().then(function(){seq.push('dispose');}),
              Promise.resolve().then(function(){seq.push('job 2');})
            ]);
            "ok";"#;
        let never_setup = r#"var values = [];
            var never = Promise.withResolvers().promise;
            var s = new AsyncDisposableStack();
            s.use({[Symbol.dispose]() { return never; }});
            s.disposeAsync().then(function(){ values.push(42); });
            async function g() {
              await using x = {[Symbol.dispose]: function(){ return never; }};
              values.push(43);
            }
            g();
            "ok";"#;
        let sync_setup = r#"var log = [];
            var chain = Promise.resolve(0);
            chain = chain.then(function(){log.push('t1');}).then(function(){log.push('t2');}).then(function(){log.push('t3');}).then(function(){log.push('t4');}).then(function(){log.push('t5');});
            var s = new AsyncDisposableStack();
            s.use({[Symbol.dispose](){ log.push('d1'); }});
            s.use({[Symbol.dispose](){ log.push('d2'); }});
            s.use({[Symbol.dispose](){ log.push('d3'); }});
            s.disposeAsync().then(function(){log.push('dispose');}, function(){log.push('reject');});
            "ok";"#;
        let reject_setup = r#"var log = [];
            var chain = Promise.resolve(0);
            chain = chain.then(function(){log.push('t1');}).then(function(){log.push('t2');}).then(function(){log.push('t3');}).then(function(){log.push('t4');}).then(function(){log.push('t5');});
            var s = new AsyncDisposableStack();
            s.use({[Symbol.asyncDispose](){ log.push('d1'); }});
            s.use({[Symbol.asyncDispose](){ log.push('d2'); return Promise.reject(new Error('x')); }});
            s.disposeAsync().then(function(){log.push('dispose');}, function(){log.push('reject');});
            "ok";"#;
        let resolve_setup = reject_setup.replace(
            "return Promise.reject(new Error('x'));",
            "return Promise.resolve();",
        );
        let defer_setup = r#"var log = [];
            var chain = Promise.resolve(0);
            chain = chain.then(function(){log.push('t1');}).then(function(){log.push('t2');}).then(function(){log.push('t3');}).then(function(){log.push('t4');}).then(function(){log.push('t5');});
            var s = new AsyncDisposableStack();
            s.defer(function(){ log.push('d'); throw new Error('x'); });
            s.disposeAsync().then(function(){log.push('dispose');}, function(){log.push('reject');});
            "ok";"#;
        let check = |setup: &str, query: &str, expected: &str| {
            assert_eq!(eval_settled(setup, query), expected, "{setup}");
        };
        check(null_setup, "seq.join(',')", "job 1,dispose,job 2");
        check(&undefined_setup, "seq.join(',')", "job 1,dispose,job 2");
        check(empty_setup, "seq.join(',')", "job 1,dispose,job 2");
        check(never_setup, "values.join(',')", "43,42");
        check(
            sync_setup,
            "log.join(',')",
            "d3,t1,d2,t2,d1,t3,t4,dispose,t5",
        );
        check(reject_setup, "log.join(',')", "d2,t1,d1,t2,t3,reject,t4,t5");
        check(
            &resolve_setup,
            "log.join(',')",
            "d2,t1,d1,t2,t3,dispose,t4,t5",
        );
        check(defer_setup, "log.join(',')", "d,t1,reject,t2,t3,t4,t5");
    }

    #[cfg(feature = "local-disposable")]
    #[test]
    fn disposable_stack_lifo_and_idempotent_dispose() {
        let source = "var log = []; var s = new DisposableStack(); \
            var r = {}; r[Symbol.dispose] = function () { log.push('u'); }; \
            s.defer(function () { log.push(1); }); \
            s.adopt('v', function (v) { log.push(v); }); \
            s.use(r); var a = s.dispose(); var b = s.dispose(); \
            [typeof a, typeof b, log.join(','), s.disposed].join('|')";
        assert_eq!(eval(source), "undefined|undefined|u,v,1|true");
    }

    #[cfg(feature = "local-disposable")]
    #[test]
    fn disposable_stack_move_and_disposed_reference_error() {
        let source = "var s = new DisposableStack(); var m = s.move(); \
            var was = m.disposed; m.dispose(); var name = ''; \
            try { m.use(null); } catch (e) { name = e.name; } \
            [s.disposed, was, m.disposed, name].join('|')";
        assert_eq!(eval(source), "true|false|true|ReferenceError");
    }

    #[cfg(feature = "local-disposable")]
    #[test]
    fn suppressed_error_chains_disposal_failures() {
        let source = "var e1 = new Error('a'); var e2 = new Error('b'); \
            var e3 = new Error('c'); var s = new DisposableStack(); \
            s.defer(function () { throw e1; }); \
            s.defer(function () { throw e2; }); \
            s.defer(function () { throw e3; }); var caught = null; \
            try { s.dispose(); } catch (e) { caught = e; } \
            [caught instanceof SuppressedError, caught.error === e1, \
             caught.suppressed.error === e2, caught.suppressed.suppressed === e3, \
             caught.message === ''].join('|')";
        assert_eq!(eval(source), "true|true|true|true|true");
    }

    #[test]
    fn suppressed_error_shape_and_descriptors() {
        let source = "var e = new SuppressedError(1, 2, 'm'); \
            var d = Object.getOwnPropertyDescriptor(e, 'error'); \
            [e instanceof Error, e instanceof SuppressedError, e.name, \
             e.message, e.error, e.suppressed, d.enumerable, d.writable, \
             d.configurable, Object.getPrototypeOf(SuppressedError) === Error].join('|')";
        assert_eq!(
            eval(source),
            "true|true|SuppressedError|m|1|2|false|true|true|true"
        );
    }

    #[test]
    fn suppressed_error_has_own_stack_accessor() {
        let source = "var e = new SuppressedError(1, 2, 'm'); \
            var own = Object.prototype.hasOwnProperty.call(e, 'stack'); \
            [own, e.stack, Object.getOwnPropertyNames(e).join(',')].join('|')";
        assert_eq!(
            eval(source),
            "true|SuppressedError: m|stack,message,error,suppressed"
        );
    }

    #[cfg(feature = "local-disposable")]
    #[test]
    fn dispose_reads_method_once_and_is_not_a_constructor() {
        let source = "var count = 0; var r = { get [Symbol.dispose]() { count++; return function () {}; } }; \
            var s = new DisposableStack(); s.use(r); s.dispose(); \
            var constructible = true; \
            try { Reflect.construct(function () {}, [], DisposableStack.prototype.dispose); } \
            catch (e) { constructible = false; } \
            [count, constructible].join('|')";
        assert_eq!(eval(source), "1|false");
    }

    #[cfg(feature = "local-disposable")]
    #[test]
    fn the_first_dispose_uses_the_intrinsics_of_the_fresh_realm() {
        let setup = r#"
            var RealPromise = Promise;
            var RealSuppressed = SuppressedError;
            var RealTypeError = TypeError;
            var log = [];
            var s = new DisposableStack();
            s.defer(function () { throw new RealTypeError('a'); });
            s.defer(function () { throw new RealTypeError('b'); });
            globalThis.Promise = { resolve: function () { throw new Error('page Promise'); },
                                  reject: function () { throw new Error('page Promise'); } };
            globalThis.SuppressedError = function () { throw new Error('page SuppressedError'); };
            globalThis.TypeError = function () { throw new Error('page TypeError'); };
            globalThis.Symbol = { dispose: 'page' };
            var caught = null;
            try { s.dispose(); } catch (e) { caught = e; }
            var chain = caught instanceof RealSuppressed && caught.error instanceof RealTypeError
                && caught.suppressed instanceof RealTypeError;
            var a = new AsyncDisposableStack();
            a.defer(function () { log.push('d'); });
            var result = 'pending';
            a.disposeAsync().then(function () { result = 'ok'; },
                function (e) { result = 'rejected ' + e; });
            [chain, s.disposed, a.disposed].join('|');
        "#;
        let mut engine = Engine::new().expect("engine");
        super::install_disposable_builtins(&mut engine.realm_mut().vm);
        let sync = engine.eval_script(setup).expect("setup");
        assert_eq!(sync, "true|true|true");
        let async_result = engine
            .eval_script("[log.join(','), result].join('|')")
            .expect("async result");
        assert_eq!(async_result, "d|ok");
    }

    #[cfg(feature = "local-disposable")]
    #[test]
    fn async_disposable_stack_basics() {
        let mut engine = Engine::new().expect("engine");
        super::install_disposable_builtins(&mut engine.realm_mut().vm);
        let setup = "var log = []; var a = new AsyncDisposableStack(); \
            var r1 = {}; r1[Symbol.asyncDispose] = function () { log.push('a'); }; \
            var r2 = {}; r2[Symbol.dispose] = function () { log.push('s'); }; \
            a.use(r1); a.use(r2); a.adopt('v', function (v) { log.push(v); }); \
            a.defer(function () { log.push('d'); }); var p = a.disposeAsync(); \
            var isPromise = Object.getPrototypeOf(p) === Promise.prototype; \
            var disposedNow = a.disposed;";
        engine.eval_script(setup).expect("setup");
        let result = engine
            .eval_script("[isPromise, disposedNow, log.join(','), Object.prototype.toString.call(a)].join('|')")
            .expect("result");
        assert_eq!(result, "true|true|d,v,s,a|[object AsyncDisposableStack]");
    }
}
