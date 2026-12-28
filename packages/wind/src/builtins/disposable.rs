// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Explicit Resource Management: `SuppressedError`, `DisposableStack`, and
//! `AsyncDisposableStack`.

use crate::atom::Atom;
#[cfg(feature = "local-disposable")]
use crate::builtins::meta::{
    MethodImpl, MethodSpec, define_method_native, install_magic_accessor, install_methods,
};
#[cfg(feature = "local-disposable")]
use crate::builtins::prelude::{CaptureMode, PreludeExtra, PreludeSpec};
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
use crate::vm::NativeFnPtr;
use crate::vm::{Vm, get_property};

use super::object::{define_data, get_global, own_entry};
use super::{R, alloc_proto, arg, ctor, err, fresh_object, sval, to_text, with_roots};

#[cfg(feature = "local-disposable")]
pub(crate) use imp::DISPOSABLE_PRELUDE;
#[cfg(not(feature = "local-disposable"))]
pub(crate) const DISPOSABLE_PRELUDE: &str = "";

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
    fn name(self) -> &'static str {
        match self {
            Self::Sync => "DisposableStack",
            Self::Async => "AsyncDisposableStack",
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Sync => 0,
            Self::Async => 1,
        }
    }

    fn ctor(self) -> NativeFnPtr {
        match self {
            Self::Sync => sync_ctor,
            Self::Async => async_ctor,
        }
    }

    fn methods(self) -> &'static [MethodSpec] {
        match self {
            Self::Sync => &SYNC_STACK_METHODS,
            Self::Async => &ASYNC_STACK_METHODS,
        }
    }

    fn dispose_spec(self) -> (&'static str, u16, SymbolId) {
        match self {
            Self::Sync => ("dispose", OP_DISPOSE, SYMBOL_DISPOSE),
            Self::Async => ("disposeAsync", OP_DISPOSE_ASYNC, SYMBOL_ASYNC_DISPOSE),
        }
    }
}

#[cfg(feature = "local-disposable")]
const OP_CTOR_NEW: u16 = 0;
#[cfg(feature = "local-disposable")]
const OP_DISPOSE: u16 = 1;
#[cfg(feature = "local-disposable")]
const OP_DISPOSE_ASYNC: u16 = 2;
#[cfg(feature = "local-disposable")]
const OP_USE: u16 = 3;
#[cfg(feature = "local-disposable")]
const OP_ADOPT: u16 = 4;
#[cfg(feature = "local-disposable")]
const OP_DEFER: u16 = 5;
#[cfg(feature = "local-disposable")]
const OP_MOVE: u16 = 6;
#[cfg(feature = "local-disposable")]
const OP_DISPOSED: u16 = 7;
#[cfg(feature = "local-disposable")]
const OP_CTOR_REUSE: u16 = 8;

#[cfg(feature = "local-disposable")]
const fn magic(kind: usize, op: u16) -> u16 {
    ((kind as u16) << 4) | op
}

#[cfg(feature = "local-disposable")]
/// Where the install-time intrinsics wait for the first disposable call.
const CAPTURED: &str = "\0ks_disposable_captured";
#[cfg(feature = "local-disposable")]
const IMPLEMENTATION: &str = "\0ks_disposable_impl";

#[cfg(feature = "local-disposable")]
/// The intrinsics the prelude reads, as paths from the global object. They are read while the
/// realm is built, because a page can replace all of them before it disposes anything.
const DISPOSABLE_PATHS: [&[&str]; 16] = [
    &[KEY_SYNC],
    &[KEY_ASYNC],
    &["Symbol", "dispose"],
    &["Symbol", "asyncDispose"],
    &["Promise"],
    &["SuppressedError"],
    &["TypeError"],
    &["ReferenceError"],
    &["Function", "prototype", "call"],
    &["Object", "create"],
    &["Object", "getOwnPropertyDescriptor"],
    &["Object", "defineProperty"],
    &["Object", "getPrototypeOf"],
    &["globalThis"],
    &["DisposableStack", "prototype"],
    &["AsyncDisposableStack", "prototype"],
];

#[cfg(feature = "local-disposable")]
const DISPOSABLE_NATIVES: [PreludeExtra; 1] =
    [PreludeExtra::Native("ctorProto", disposable_ctor_proto)];

#[cfg(feature = "local-disposable")]
pub(crate) const DISPOSABLE_PRELUDE: &str = r##"(function(syncKey,asyncKey,disposeSymbol,asyncDisposeSymbol,PromiseCtor,SuppressedErrorCtor,TypeErrorCtor,ReferenceErrorCtor,functionCall,objectCreate,getOwnPropertyDescriptor,defineProperty,getPrototypeOf,globalObject,syncProto,asyncProto,ctorProto){"use strict";
function isObject(v){return v!==null&&(typeof v==="object"||typeof v==="function");}
function stackName(kind){return kind===0?"DisposableStack":"AsyncDisposableStack";}
function callMethod(method,receiver){return functionCall.call(method,receiver);}
function defineState(stack,kind,state){defineProperty(stack,kind===0?syncKey:asyncKey,{value:state,writable:false,enumerable:false,configurable:false});}
function attachState(stack,kind){var state=[false,[]];defineState(stack,kind,state);return state;}
function ownState(stack,kind){var desc=getOwnPropertyDescriptor(stack,kind===0?syncKey:asyncKey);if(desc===undefined)return undefined;var value=desc.value;return isObject(value)?value:undefined;}
function requireState(stack,kind){if(isObject(stack)){var state=ownState(stack,kind);if(state!==undefined)return state;var proto=kind===0?syncProto:asyncProto;if(stack!==globalObject&&stack!==proto){var current=stack;for(;;){current=getPrototypeOf(current);if(current===null||current===undefined)break;if(current===proto)return attachState(stack,kind);}}}throw new TypeErrorCtor(stackName(kind)+" method called on incompatible receiver");}
function liveState(stack,kind){var state=requireState(stack,kind);if(state[0]===true)throw new ReferenceErrorCtor(stackName(kind)+" is disposed");return state;}
function pushResource(resources,record){defineProperty(resources,""+resources.length,{value:record,writable:true,enumerable:true,configurable:true});}
function disposeSync(){if(this==null)throw new TypeErrorCtor("DisposableStack.prototype.dispose called on incompatible receiver");var state=this[syncKey];if(!state){throw new TypeErrorCtor("DisposableStack.prototype.dispose called on incompatible receiver");}if(state[0]===true)return undefined;state[0]=true;var resources=state[1];var completion;var hasError=false;for(var i=resources.length-1;i>=0;i--){var resource=resources[i];var method=resource[1];if(method===undefined)continue;try{if(resource[2])method(resource[3]);else callMethod(method,resource[0]);}catch(error){if(hasError)completion=new SuppressedErrorCtor(error,completion);else{hasError=true;completion=error;}}}if(hasError)throw completion;return undefined;}
function disposeAsyncResources(resources){return new PromiseCtor(function(resolve,reject){var completion;var hasError=false;function record(error){if(hasError)completion=new SuppressedErrorCtor(error,completion);else{hasError=true;completion=error;}}function finish(){if(hasError)reject(completion);else resolve(undefined);}function step(index){while(index>=0){var resource=resources[index];var method=resource[1];index=index-1;var syncMethod=!resource[2]&&resource[4]===disposeSymbol;var result;if(method===undefined){result=undefined;}else{try{if(resource[2])result=method(resource[3]);else result=callMethod(method,resource[0]);}catch(error){record(error);if(!syncMethod)continue;PromiseCtor.resolve(undefined).then(function(){step(index);});return;}if(syncMethod)result=undefined;}PromiseCtor.resolve(result).then(function(){step(index);},function(error){record(error);step(index);});return;}finish();}step(resources.length-1);});}
function resolveUndefined(){return PromiseCtor.resolve(undefined);}
function rejectType(message){return PromiseCtor.reject(new TypeErrorCtor(message));}
function stackCtorNew(stack,kind){var proto=ctorProto(stack,kind,kind===0?syncProto:asyncProto);var instance=objectCreate(proto);attachState(instance,kind);return instance;}
function stackCtorReuse(stack,kind){if(ownState(stack,kind)===undefined)attachState(stack,kind);return stack;}
function useOp(stack,kind,value){var state=liveState(stack,kind);var resources=state[1];if(value===null||value===undefined){if(kind===1)pushResource(resources,[undefined,undefined,false,undefined,undefined]);return value;}if(!isObject(value))throw new TypeErrorCtor(stackName(kind)+" value is not an object");var symbols=kind===0?[disposeSymbol]:[asyncDisposeSymbol,disposeSymbol];var method,chosen;for(var i=0;i<symbols.length;i++){var sym=symbols[i];var candidate=value[sym];if(candidate===null||candidate===undefined)continue;if(typeof candidate!=="function")throw new TypeErrorCtor("dispose method is not callable");method=candidate;chosen=sym;break;}if(method===undefined)throw new TypeErrorCtor(kind===0?"value has no [Symbol.dispose] method":"value has no dispose method");pushResource(resources,[value,method,false,undefined,chosen]);return value;}
function deferOrAdopt(stack,kind,adopted,value,onDispose){var state=liveState(stack,kind);if(typeof onDispose!=="function")throw new TypeErrorCtor("onDispose is not callable");var resources=state[1];pushResource(resources,[undefined,onDispose,adopted,value,undefined]);return adopted?value:undefined;}
function moveOp(stack,kind){var state=liveState(stack,kind);var resources=state[1];var fresh=[];var proto=kind===0?syncProto:asyncProto;var next=objectCreate(proto);defineState(next,kind,[false,resources]);state[0]=true;state[1]=fresh;return next;}
function disposedOf(stack,kind){var state=requireState(stack,kind);return state[0]===true;}
function disposeAsyncOp(stack){var state;try{state=requireState(stack,1);}catch(e){return rejectType("AsyncDisposableStack.prototype.disposeAsync called on incompatible receiver");}if(state[0]===true)return resolveUndefined();state[0]=true;var resources=state[1];return disposeAsyncResources(resources);}
return function(magic){var kind=magic>>4;var op=magic&15;switch(op){case 0:return stackCtorNew(this,kind);case 1:return functionCall.call(disposeSync,this);case 2:return disposeAsyncOp(this);case 3:return useOp(this,kind,arguments[1]);case 4:return deferOrAdopt(this,kind,true,arguments[1],arguments[2]);case 5:return deferOrAdopt(this,kind,false,undefined,arguments[1]);case 6:return moveOp(this,kind);case 7:return disposedOf(this,kind);default:return stackCtorReuse(this,kind);}};})"##;

#[cfg(feature = "local-disposable")]
const DISPOSABLE_SPEC: PreludeSpec = PreludeSpec {
    source: DISPOSABLE_PRELUDE,
    capture: CaptureMode::Paths {
        intrinsics: &DISPOSABLE_PATHS,
        extras: &DISPOSABLE_NATIVES,
    },
    captured: CAPTURED,
    prefix: &[],
    outputs: &[],
    result_name: IMPLEMENTATION,
    result_hidden: true,
};

fn atom(vm: &mut Vm, name: &str) -> Atom { vm.atoms.intern(name) }

#[cfg(feature = "local-disposable")]
/// Creates a symbol that page code cannot name.
fn hidden_symbol(vm: &mut Vm, description: &str) -> Value {
    let description = vm.heap.strings.intern_str(description);
    Value::from_symbol(vm.heap.alloc_symbol(Some(description), false))
}

fn intrinsic_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str) -> R<Option<ObjectId>> {
    let Some(ctor) = get_global(vm, name) else { return Ok(None); };
    let proto_atom = atom(vm, "prototype");
    Ok(get_property(vm, host, ctor, proto_atom)?.as_object())
}

#[optimize(size)]
fn resolve_ctor_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    fallback: Option<ObjectId>,
) -> R<ObjectId> {
    let proto_atom = atom(vm, "prototype");
    if let Some(id) = callee.as_object() {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::NativeFn
            && header.shape != ShapeId::PROXY
            && let Some(entry) = own_entry(vm, id, proto_atom)
            && !entry.flags.is_accessor()
            && let Some(proto) = entry.value.as_object()
        {
            return Ok(proto);
        }
        if let Some(proto) = get_property(vm, host, callee, proto_atom)?.as_object() {
            return Ok(proto);
        }
    }
    fallback
        .or(vm.intrinsics.object_proto)
        .ok_or_else(|| err(ErrorKind::InternalError, "missing intrinsic prototype"))
}

#[optimize(size)]
fn ctor_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, callee: Value, name: &str) -> R<ObjectId> {
    let fallback = intrinsic_proto(vm, host, name)?.or(vm.intrinsics.object_proto);
    resolve_ctor_proto(vm, host, callee, fallback)
}

#[cfg(feature = "local-disposable")]
#[optimize(size)]
fn disposable_ctor_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let callee = arg(args, 0);
    let kind = arg(args, 1).as_f64().unwrap_or(0.0);
    let name = if kind == 1.0 { "AsyncDisposableStack" } else { "DisposableStack" };
    let fallback = match arg(args, 2).as_object() {
        Some(id) => Some(id),
        None => intrinsic_proto(vm, host, name)?.or(vm.intrinsics.object_proto),
    };
    Ok(Value::from_object(resolve_ctor_proto(vm, host, callee, fallback)?))
}

#[cfg(feature = "local-disposable")]
#[optimize(size)]
fn stack_dispatch(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    magic_value: u16,
) -> R<Value> {
    DISPOSABLE_SPEC.invoke_magic(vm, host, this, args, magic_value)
}

#[cfg(feature = "local-disposable")]
fn stack_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    kind: StackKind,
) -> R<Value> {
    if let Some(id) = this.as_object() {
        if vm.heap.kind_of(id) == ObjectKind::NativeFn {
            let op = magic(kind.index(), OP_CTOR_NEW);
            return DISPOSABLE_SPEC.invoke_magic(vm, host, this, args, op);
        }
        if vm.global_object != Some(id) {
            let op = magic(kind.index(), OP_CTOR_REUSE);
            return DISPOSABLE_SPEC.invoke_magic(vm, host, this, args, op);
        }
    }
    Err(error_parts(
        ErrorKind::TypeError,
        &[kind.name(), " requires 'new'"],
    ))
}

#[cfg(feature = "local-disposable")]
fn sync_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    stack_ctor(vm, host, this, args, StackKind::Sync)
}

#[cfg(feature = "local-disposable")]
fn async_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    stack_ctor(vm, host, this, args, StackKind::Async)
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
#[rustfmt::skip]
const SYNC_STACK_METHODS: [MethodSpec; 4] = [
    MethodSpec::magic_named("use", stack_dispatch, magic(0, OP_USE), 1),
    MethodSpec::magic_named("adopt", stack_dispatch, magic(0, OP_ADOPT), 2),
    MethodSpec::magic_named("defer", stack_dispatch, magic(0, OP_DEFER), 1),
    MethodSpec::magic_named("move", stack_dispatch, magic(0, OP_MOVE), 0),
];
#[cfg(feature = "local-disposable")]
#[rustfmt::skip]
const ASYNC_STACK_METHODS: [MethodSpec; 4] = [
    MethodSpec::magic_named("use", stack_dispatch, magic(1, OP_USE), 1),
    MethodSpec::magic_named("adopt", stack_dispatch, magic(1, OP_ADOPT), 2),
    MethodSpec::magic_named("defer", stack_dispatch, magic(1, OP_DEFER), 1),
    MethodSpec::magic_named("move", stack_dispatch, magic(1, OP_MOVE), 0),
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
    let ctor_value = ctor(vm, host, name, kind.ctor(), None);
    vm.root_temp(ctor_value);
    if let Some(ctor_id) = ctor_value.as_object() {
        let proto_atom = atom(vm, "prototype");
        let _ = define_data(vm, ctor_id, proto_atom, proto_value, NONE);
    }
    let ctor_atom = atom(vm, "constructor");
    let _ = define_data(vm, proto, ctor_atom, ctor_value, HIDDEN);
    install_methods(vm, host, proto_value, kind.methods());
    let (dispose_name, dispose_op, dispose_symbol) = kind.dispose_spec();
    let dispose_atom = atom(vm, dispose_name);
    let dispose_magic = magic(kind.index(), dispose_op);
    let Some(dispose_id) =
        define_method_native(vm, dispose_atom, dispose_name, MethodImpl::Magic(stack_dispatch, dispose_magic), 0)
    else {
        return;
    };
    let dispose = Value::from_object(dispose_id);
    let _ = define_data(vm, proto, dispose_atom, dispose, HIDDEN);
    let _ = define_data(vm, proto, Atom::from_symbol(dispose_symbol), dispose, HIDDEN);
    let disposed_magic = magic(kind.index(), OP_DISPOSED);
    install_magic_accessor(vm, proto, "disposed", Some((stack_dispatch, disposed_magic)), None);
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
        install_stack(vm, &mut host, StackKind::Sync);
        install_stack(vm, &mut host, StackKind::Async);
        DISPOSABLE_SPEC.capture(vm, &mut host).expect("disposable intrinsics");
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
