// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `all`, `allSettled`, `any`, `race` and the keyed proposals. Cold paths run from a
//! prelude; the plain-array fast paths of `all`, `allSettled` and `race` stay in Rust.

use crate::atom::Atom;
use crate::builtins::object::define_data;
use crate::builtins::prelude::{CaptureMode, PreludeExtra, PreludeOutput, PreludeSpec};
use crate::builtins::reflect::object_own_keys;
use crate::builtins::{
    Host, MAX_ARRAY_MATERIALIZE_LEN, R, arg, err, error, fresh_object, make_array_owned, sval,
    with_roots,
};
use crate::error::ErrorKind;
use crate::heap::{
    ElementsKind, NativeSlots, ObjHeader, ObjectKind, PromiseState, Reaction, ReactionTarget,
    SlabClass,
};
use crate::shape::PropertyFlags;
use crate::value::{ElementsId, ObjectId, ShapeId, Value};
use crate::vm::{NATIVE_WORK_PER_STEP, Vm, object_with};

use super::{functions, ordinary, protocol, state, statics};

const HIDDEN: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
const SETTLED_BATCH_INDEX: u32 = u32::MAX;

/// `all` and `allSettled` wait for every element;
/// `race` settles on the first outcome.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    All,
    AllSettled,
    Race,
}

const CAPTURED: &str = "\0ks_promise_combinators_captured";
const ALL_IMPL: &str = "\0ks_promise_all";
const RACE_IMPL: &str = "\0ks_promise_race";
const ALL_SETTLED_IMPL: &str = "\0ks_promise_all_settled";
const ANY_IMPL: &str = "\0ks_promise_any";
const ALL_KEYED_IMPL: &str = "\0ks_promise_all_keyed";
const ALL_SETTLED_KEYED_IMPL: &str = "\0ks_promise_all_settled_keyed";
const WITH_RESOLVERS_IMPL: &str = "\0ks_promise_with_resolvers";
const TRY_IMPL: &str = "\0ks_promise_try";

const INTRINSICS: [&[&str]; 8] = [
    &["Function", "prototype", "call"],
    &["Function", "prototype", "apply"],
    &["Object", "create"],
    &["Object", "defineProperty"],
    &["Object", "getOwnPropertyDescriptor"],
    &["Symbol", "iterator"],
    &["TypeError"],
    &["RangeError"],
];

const NATIVES: [PreludeExtra; 5] = [
    PreludeExtra::Native("capability", prelude_capability),
    PreludeExtra::Native("aggregateError", prelude_aggregate_error),
    PreludeExtra::Native("resolvePromise", prelude_resolve_promise),
    PreludeExtra::Native("rejectPromise", prelude_reject_promise),
    PreludeExtra::Native("ownKeys", prelude_own_keys),
];

#[rustfmt::skip]
const OUTPUTS: [PreludeOutput; 8] = [
    PreludeOutput::Index { index: 0, name: ALL_IMPL, hidden: true },
    PreludeOutput::Index { index: 1, name: RACE_IMPL, hidden: true },
    PreludeOutput::Index { index: 2, name: ALL_SETTLED_IMPL, hidden: true },
    PreludeOutput::Index { index: 3, name: ANY_IMPL, hidden: true },
    PreludeOutput::Index { index: 4, name: ALL_KEYED_IMPL, hidden: true },
    PreludeOutput::Index { index: 5, name: ALL_SETTLED_KEYED_IMPL, hidden: true },
    PreludeOutput::Index { index: 6, name: WITH_RESOLVERS_IMPL, hidden: true },
    PreludeOutput::Index { index: 7, name: TRY_IMPL, hidden: true },
];

#[rustfmt::skip]
const PRELUDE: &str = concat!(
    r#"(function(functionCall,functionApply,objectCreate,defineProperty,getOwnPropertyDescriptor,"#,
    r#"iteratorSymbol,TypeErrorCtor,RangeErrorCtor,capability,aggregateError,resolvePromise,reject"#,
    r#"Promise,ownKeys){"use strict";var EMPTY={};function isObject(v){return v!==null&&(typeof v"#,
    r#"==="object"||typeof v==="function");}function call0(fn,thisArg){return functionCall.call(fn,"#,
    r#"thisArg);}function call1(fn,thisArg,arg){return functionCall.call(fn,thisArg,arg);}function "#,
    r#"call2(fn,thisArg,a,b){return functionCall.call(fn,thisArg,a,b);}function callApply(fn,thisArg,"#,
    r#"args){return functionCall.call(functionApply,fn,thisArg,args);}function define(target,key,value"#,
    r#"){defineProperty(target,key,{value:value,writable:true,enumerable:true,configurable:true});}"#,
    r#"function settledEntry(value,fulfilled){if(fulfilled){return{status:"fulfilled",value:value};}"#,
    r#"return{status:"rejected",reason:value};}function keyedResult(keys,values){var result=objectCr"#,
    r#"eate(null);var len=keys.length;if(values.length<len){len=values.length;}for(var i=0;i<len;i+"#,
    r#"+){define(result,keys[i],values[i]);}return result;}function getIteratorMethod(iterable){if(i"#,
    r#"terable===null||iterable===undefined){throw new TypeErrorCtor("value is not iterable");}var m"#,
    r#"ethod=iterable[iteratorSymbol];if(method===undefined||method===null||typeof method!=="functi"#,
    r#"on"){throw new TypeErrorCtor("value is not iterable");}return method;}function startIterator("#,
    r#"iterable){var iterator=call0(getIteratorMethod(iterable),iterable);if(!isObject(iterator)){"#,
    r#"throw new TypeErrorCtor("iterator is not an object");}var next=iterator.next;if(typeof next!"#,
    r#"=="function"){throw new TypeErrorCtor("iterator next is not callable");}return{iterator:iter"#,
    r#"ator,next:next};}function closeIterator(iterator){var method;try{method=iterator["return"];}"#,
    r#"catch(ignored){return;}if(typeof method!=="function"){return;}try{call0(method,iterator);}c"#,
    r#"atch(ignored){}}function combine(op,C,items){var cap=capability(C);var promise=cap[0],resolv"#,
    r#"e=cap[1],reject=cap[2];var values=[],keys=null,remaining=1,resolveMethod;var keyed=op===4||o"#,
    r#"p===5;if(keyed){keys=[];}function settleResult(){if(op===3){call1(reject,undefined,aggregate"#,
    r#"Error(values));return;}if(keyed){call1(resolve,undefined,keyedResult(keys,values));return;}ca"#,
    r#"ll1(resolve,undefined,values);}function element(index,kind){return(value)=>{if(values[index]"#,
    r#"!==EMPTY){return;}if(kind===0){values[index]=value;}else{values[index]=settledEntry(value,k"#,
    r#"ind===1);}remaining=remaining-1;if(remaining===0){settleResult();}};}function addItem(item){i"#,
    r#"f(op!==1&&values.length>=1048576){throw new RangeErrorCtor("Invalid array length");}var next"#,
    r#"=call1(resolveMethod,C,item);var index;if(op!==1){index=values.length;define(values,index,E"#,
    r#"MPTY);remaining=remaining+1;}var then=next.then;if(typeof then!=="function"){throw new TypeE"#,
    r#"rrorCtor("then is not callable");}if(op===1){call2(then,next,resolve,reject);}else if(op===2"#,
    r#"||op===5){call2(then,next,element(index,1),element(index,2));}else if(op===3){call2(then,ne"#,
    r#"xt,resolve,element(index,0));}else{call2(then,next,element(index,0),reject);}}try{resolveMet"#,
    r#"hod=C.resolve;if(typeof resolveMethod!=="function"){throw new TypeErrorCtor("Promise resolv"#,
    r#"e is not callable");}if(keyed){if(!isObject(items)){throw new TypeErrorCtor("promises is not"#,
    r#" an object");}var own=ownKeys(items);for(var i=0;i<own.length;i++){var key=own[i];var desc"#,
    r#"=getOwnPropertyDescriptor(items,key);if(desc===undefined||desc.enumerable!==true){continue;"#,
    r#"}var item=items[key];define(keys,keys.length,key);addItem(item);}}else{var it=startIterat"#,
    r#"or(items);for(;;){var step=call0(it.next,it.iterator);if(!isObject(step)){throw new TypeEr"#,
    r#"rorCtor("iterator result is not an object");}if(step.done){break;}var value=step.value;try{"#,
    r#"addItem(value);}catch(error){closeIterator(it.iterator);throw error;}}}if(op!==1){remaini"#,
    r#"ng=remaining-1;if(remaining===0){settleResult();}}}catch(error){call1(reject,undefined,erro"#,
    r#"r);}return promise;}function all(items){return combine(0,this,items);}function race(items){r"#,
    r#"eturn combine(1,this,items);}function allSettled(items){return combine(2,this,items);}funct"#,
    r#"ion any(items){return combine(3,this,items);}function allKeyed(items){return combine(4,this"#,
    r#",items);}function allSettledKeyed(items){return combine(5,this,items);}function withResolvers"#,
    r#"(){var cap=capability(this);return{promise:cap[0],resolve:cap[1],reject:cap[2]};}function tr"#,
    r#"yImpl(callback){var rest=[];for(var i=1;i<arguments.length;i++){define(rest,i-1,arguments["#,
    r#"i]);}var result;try{result=callApply(callback,undefined,rest);}catch(error){return rejectP"#,
    r#"romise(this,error);}return resolvePromise(this,result);}return[all,race,allSettled,any,all"#,
    r#"Keyed,allSettledKeyed,withResolvers,tryImpl];})"#
);

#[rustfmt::skip]
const SPEC: PreludeSpec = PreludeSpec {
    source: PRELUDE,
    capture: CaptureMode::Paths {
        intrinsics: &INTRINSICS,
        extras: &NATIVES,
    },
    captured: CAPTURED,
    prefix: &[],
    outputs: &OUTPUTS,
    result_name: "",
    result_hidden: false,
};

pub(super) fn capture_combinators(vm: &mut Vm, host: Host<'_>) {
    SPEC.capture(vm, host)
        .expect("Promise combinator intrinsics");
}

fn prelude_capability(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let ctor = arg(args, 0);
    with_roots(vm, |vm| {
        vm.root_temp(ctor);
        let capability = protocol::new_capability(vm, host, ctor)?;
        let (resolve, reject) = protocol::capability_functions(vm, &capability);
        vm.root_temp(capability.promise);
        vm.root_temp(resolve);
        vm.root_temp(reject);
        make_array_owned(vm, vec![capability.promise, resolve, reject])
    })
}

fn prelude_aggregate_error(vm: &mut Vm, _host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let errors = arg(args, 0);
    with_roots(vm, |vm| {
        vm.root_temp(errors);
        aggregate_error(vm, errors)
    })
}

fn prelude_resolve_promise(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let ctor = arg(args, 0);
    let value = arg(args, 1);
    with_roots(vm, |vm| {
        vm.root_temp(ctor);
        vm.root_temp(value);
        protocol::promise_resolve(vm, host, ctor, value)
    })
}

fn prelude_reject_promise(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let ctor = arg(args, 0);
    let reason = arg(args, 1);
    with_roots(vm, |vm| {
        vm.root_temp(ctor);
        vm.root_temp(reason);
        let capability = protocol::new_capability(vm, host, ctor)?;
        protocol::settle_target(vm, host, capability.target, Err(reason))?;
        Ok(capability.promise)
    })
}

fn prelude_own_keys(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let target = arg(args, 0);
    with_roots(vm, |vm| {
        vm.root_temp(target);
        let keys = object_own_keys(vm, host, target)?;
        for &key in &keys {
            vm.root_temp(key);
        }
        make_array_owned(vm, keys)
    })
}

#[optimize(size)]
fn helper(vm: &mut Vm, host: Host<'_>, name: &'static str) -> R<Value> {
    let atom = vm.atoms.intern(name);
    if let Some(binding) = vm.global_binding(atom) {
        return Ok(binding.value);
    }
    SPEC.ensure(vm, host)?;
    vm.global_binding(atom)
        .map(|binding| binding.value)
        .ok_or_else(|| {
            err(
                ErrorKind::InternalError,
                "Promise combinator helper is missing",
            )
        })
}

#[optimize(size)]
fn call_helper(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
    name: &'static str,
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        for &value in args {
            vm.root_temp(value);
        }
        let function = helper(vm, host, name)?;
        vm.root_temp(function);
        vm.call_value(function, this, args, host)
    })
}

#[optimize(size)]
fn cold_combinator(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
    name: &'static str,
) -> R<Value> {
    if !this.is_object() {
        return Err(err(
            ErrorKind::TypeError,
            "Promise combinator called on non-object",
        ));
    }
    call_helper(vm, host, this, args, name)
}

#[optimize(size)]
pub(super) fn promise_all_settled(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    hot_combine(
        vm,
        host,
        this,
        arg(args, 0),
        Mode::AllSettled,
        ALL_SETTLED_IMPL,
    )
}

#[optimize(size)]
pub(super) fn promise_any(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    cold_combinator(vm, host, this, args, ANY_IMPL)
}

#[optimize(size)]
pub(super) fn promise_all_keyed(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    cold_combinator(vm, host, this, args, ALL_KEYED_IMPL)
}

#[optimize(size)]
pub(super) fn promise_all_settled_keyed(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    cold_combinator(vm, host, this, args, ALL_SETTLED_KEYED_IMPL)
}

#[optimize(size)]
pub(super) fn promise_with_resolvers(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    statics::check_receiver(this, "Promise.withResolvers")?;
    call_helper(vm, host, this, args, WITH_RESOLVERS_IMPL)
}

#[optimize(size)]
pub(super) fn promise_try(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    statics::check_receiver(this, "Promise.try")?;
    call_helper(vm, host, this, args, TRY_IMPL)
}

/// The list starts as boxed values and keeps that form, because an unfilled place has to be
/// told apart from every value that an element can have.
#[optimize(size)]
fn new_list_with_len(vm: &mut Vm, len: usize) -> ObjectId {
    let id = fresh_object(
        vm,
        ObjectKind::Array,
        SlabClass::Class0,
        ShapeId::DENSE_ARRAY,
        vm.intrinsics.array_proto,
    );
    let mut vec = Vec::with_capacity(len);
    vec.resize(len, Value::EMPTY);
    let elements = ElementsKind::PackedValues(vec);
    let mut header = vm.heap.header(id);
    header.elements = Some(vm.heap.alloc_elements(elements));
    vm.heap.set_header(id, &header);
    vm.root_temp(Value::from_object(id));
    id
}

#[optimize(size)]
fn aggregate_error(vm: &mut Vm, errors: Value) -> R<Value> {
    let proto = vm.intrinsics.promise.aggregate_error_proto;
    let id = ordinary(vm, SlabClass::Class2, proto.or(vm.intrinsics.error_proto));
    let error = Value::from_object(id);
    vm.root_temp(error);
    error::stack::capture(vm, id);
    let message = sval(vm, "All promises were rejected");
    vm.root_temp(message);
    if let Some(text) = message.as_string() {
        error::stack::set_message(vm, id, text);
    }
    for (name, value) in [("message", message), ("errors", errors)] {
        let atom = vm.atoms.intern(name);
        define_data(vm, id, atom, value, HIDDEN)?;
    }
    Ok(error)
}

/// Settles a combinator target, discarding an error the page cannot observe.
#[cold]
#[inline(never)]
fn settle_target_quiet(
    vm: &mut Vm,
    host: Host<'_>,
    target: ReactionTarget,
    outcome: Result<Value, Value>,
) {
    if protocol::settle_target(vm, host, target, outcome).is_err() {
        vm.clear_pending_thrown();
    }
}

fn settled_entry(vm: &mut Vm, value: Value, fulfilled: bool) -> Value {
    let (status, key) = if fulfilled {
        ("fulfilled", Atom::VALUE)
    } else {
        ("rejected", vm.atoms.intern("reason"))
    };
    let base = vm.heap.roots.len();
    vm.root_temp(value);
    let status = sval(vm, status);
    vm.root_temp(status);
    let status_atom = vm.atoms.intern("status");
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = vm.intrinsics.object_proto;
    let id = object_with(
        vm,
        SlabClass::Class1,
        header,
        PropertyFlags::DEFAULT,
        [(status_atom, status), (key, value)],
    );
    vm.heap.roots.truncate(base);
    Value::from_object(id)
}

fn settle_entry(vm: &mut Vm, host: Host<'_>, item: Value, all_settled: bool) -> Option<Value> {
    let Some(id) = item.as_object() else {
        return Some(if all_settled {
            settled_entry(vm, item, true)
        } else {
            item
        });
    };
    match state::settled_outcome(vm, host, id)? {
        Ok(value) if all_settled => Some(settled_entry(vm, value, true)),
        Err(reason) if all_settled => Some(settled_entry(vm, reason, false)),
        Ok(value) => Some(value),
        Err(_) => None,
    }
}

/// Does for a promise of the engine what the element functions do for any other. Page code
/// cannot tell the difference, because it never gets to see the functions.
#[inline(never)]
pub(super) fn finish_element(
    vm: &mut Vm,
    host: Host<'_>,
    combinator: ObjectId,
    index: u32,
    outcome: Result<Value, Value>,
) {
    let Some(slot_index) = functions::slots_index(vm, combinator) else {
        return;
    };
    let Some(NativeSlots::Combinator {
        all_settled,
        values,
        remaining,
        target,
    }) = vm.heap.native_slots.get_raw(slot_index).copied()
    else {
        return;
    };
    if index == SETTLED_BATCH_INDEX {
        let settled = match outcome {
            Ok(_) => Ok(Value::from_object(values)),
            Err(reason) => Err(reason),
        };
        settle_target_quiet(vm, host, target, settled);
        return;
    }
    if remaining == 0 {
        return;
    }
    let entry = if all_settled {
        let Some(elements) = vm.heap.elements_of(values) else {
            return;
        };
        if !vm
            .heap
            .elements
            .get_elem(elements, index)
            .is_some_and(Value::is_empty)
        {
            return;
        }
        match outcome {
            Ok(value) => settled_entry(vm, value, true),
            Err(reason) => settled_entry(vm, reason, false),
        }
    } else {
        match outcome {
            Ok(value) => value,
            Err(reason) => {
                settle_target_quiet(vm, host, target, Err(reason));
                return;
            }
        }
    };
    let Some(elements) = vm.heap.elements_of(values) else {
        return;
    };
    if !vm.heap.elements.set_if_empty(elements, index, entry) {
        return;
    }
    let next = remaining - 1;
    if let Some(slots) = vm.heap.native_slots.slot_mut(slot_index)
        && let NativeSlots::Combinator {
            remaining: slot, ..
        } = slots
    {
        *slot = next;
    }
    if next == 0 {
        settle_target_quiet(vm, host, target, Ok(Value::from_object(values)));
    }
}

fn settle_plain_array(
    vm: &mut Vm,
    host: Host<'_>,
    elements_id: ElementsId,
    len: u32,
    all_settled: bool,
    first_rejection: Option<Value>,
    result_promise: ObjectId,
) -> bool {
    let rejected = !all_settled && first_rejection.is_some();
    let values = new_list_with_len(vm, if rejected { 0 } else { len as usize });
    let elements = if rejected {
        None
    } else {
        let Some(elements) = vm.heap.elements_of(values) else {
            return false;
        };
        Some(elements)
    };
    for index in 0..len {
        let Some(item) = vm.heap.elements.get_elem(elements_id, index) else {
            return false;
        };
        let Some(elements) = elements else {
            if let Some(id) = item.as_object()
                && state::settled_outcome(vm, host, id).is_none()
            {
                return false;
            }
            continue;
        };
        let Some(entry) = settle_entry(vm, host, item, all_settled) else {
            return false;
        };
        vm.heap.elements.set_elem(elements, index, entry);
    }
    let record = functions::alloc(
        vm,
        NativeSlots::Combinator {
            all_settled,
            values,
            remaining: 1,
            target: ReactionTarget::Promise(result_promise),
        },
        0,
    );
    vm.root_temp(record);
    let Some(combinator) = record.as_object() else {
        return false;
    };
    let reaction = Reaction::Element {
        combinator,
        index: SETTLED_BATCH_INDEX,
    };
    let outcome = match first_rejection {
        Some(reason) => {
            vm.root_temp(reason);
            Err(reason)
        }
        None => Ok(Value::UNDEFINED),
    };
    super::jobs::enqueue(vm, host, super::jobs::Job::react(reaction, outcome));
    true
}

/// Subscribes every item of a plain array, with a primitive taking its turn in the queue.
fn react_each(
    vm: &mut Vm,
    host: Host<'_>,
    elements_id: ElementsId,
    len: u32,
    mut reaction_at: impl FnMut(u32) -> Reaction,
) {
    for index in 0..len {
        let Some(item) = vm.heap.elements.get_elem(elements_id, index) else {
            break;
        };
        let reaction = reaction_at(index);
        if let Some(id) = item.as_object() {
            state::react_to(vm, host, id, reaction);
        } else {
            super::jobs::enqueue(vm, host, super::jobs::Job::react(reaction, Ok(item)));
        }
    }
}

/// Runs a combinator over a plain array of plain promises, without the iterator protocol.
/// A race only has to settle the result promise; `all` collects the values.
#[inline(never)]
fn try_combine_plain_array(
    vm: &mut Vm,
    host: Host<'_>,
    items: Value,
    mode: Mode,
    result_promise: ObjectId,
) -> bool {
    if !crate::vm::arrays_are_intact(vm) || !protocol::protocol_is_intact(vm) {
        return false;
    }
    let Some(items_id) = items.as_object() else {
        return false;
    };
    let header = vm.heap.header(items_id);
    if header.kind != ObjectKind::Array
        || header.shape != ShapeId::DENSE_ARRAY
        || header.proto != vm.intrinsics.array_proto
    {
        return false;
    }
    let Some(promise_proto) = vm.intrinsics.promise.proto else {
        return false;
    };
    let (elements_id, len) = match header.elements {
        None => (None, 0usize),
        Some(id) => match vm.heap.elements.get(id) {
            Some(ElementsKind::Empty) => (Some(id), 0),
            Some(ElementsKind::PackedValues(slice)) => (Some(id), slice.len()),
            _ => return false,
        },
    };
    if len == 0 {
        if vm.fuel != u64::MAX {
            if vm.fuel <= NATIVE_WORK_PER_STEP {
                return false;
            }
            let _ = vm.charge_work(NATIVE_WORK_PER_STEP);
        }
        if mode == Mode::Race {
            return true;
        }
        let list = new_list_with_len(vm, 0);
        let _ = protocol::settle_target(
            vm,
            host,
            ReactionTarget::Promise(result_promise),
            Ok(Value::from_object(list)),
        );
        return true;
    }
    let Some(elements_id) = elements_id else {
        return false;
    };
    let Ok(len_u32) = u32::try_from(len) else {
        return false;
    };
    if mode != Mode::Race && u64::from(len_u32) >= MAX_ARRAY_MATERIALIZE_LEN {
        return false;
    }
    let work = NATIVE_WORK_PER_STEP.saturating_mul(len as u64);
    if vm.fuel != u64::MAX && vm.fuel <= work {
        return false;
    }
    if !matches!(
        vm.heap.elements.get(elements_id),
        Some(ElementsKind::PackedValues(_))
    ) {
        return false;
    }
    let mut all_settled = true;
    let mut first_rejection = None;
    let mut primitive_race = true;
    for idx in 0..len_u32 {
        let Some(item) = vm
            .heap
            .elements
            .get_elem(elements_id, idx)
            .filter(|v| !v.is_empty())
        else {
            return false;
        };
        if mode == Mode::Race {
            if state::settles_with_primitive(vm, item, promise_proto) {
                continue;
            }
            let Some(id) = item.as_object() else {
                return false;
            };
            if !state::is_inline_plain_promise(vm, item, promise_proto)
                && !protocol::is_plain(vm, id)
            {
                return false;
            }
            primitive_race = false;
            continue;
        }
        let Some(id) = item.as_object() else {
            continue;
        };
        if !state::is_inline_plain_promise(vm, item, promise_proto) && !protocol::is_plain(vm, id) {
            return false;
        }
        match vm.promise_state(item) {
            Some((PromiseState::Pending, _)) => all_settled = false,
            Some((PromiseState::Rejected, reason)) => {
                if mode == Mode::All && first_rejection.is_none() {
                    first_rejection = Some(reason);
                }
            }
            Some(_) => {}
            None => return false,
        }
    }
    if vm.fuel != u64::MAX {
        let _ = vm.charge_work(work);
    }
    if mode == Mode::Race {
        // One reaction per item settles the result, as the resolving functions would.
        let reaction = if primitive_race {
            Reaction::Handlers {
                on_fulfilled: None,
                on_rejected: None,
                target: ReactionTarget::Promise(result_promise),
            }
        } else {
            let (resolve, reject) = state::resolving_functions(vm, result_promise);
            vm.root_temp(resolve);
            vm.root_temp(reject);
            Reaction::Handlers {
                on_fulfilled: resolve.as_object(),
                on_rejected: reject.as_object(),
                target: ReactionTarget::Nothing,
            }
        };
        react_each(vm, host, elements_id, len_u32, |_| reaction);
        return true;
    }
    if all_settled {
        return settle_plain_array(
            vm,
            host,
            elements_id,
            len_u32,
            mode == Mode::AllSettled,
            first_rejection,
            result_promise,
        );
    }
    let values = new_list_with_len(vm, len);
    let record = functions::alloc(
        vm,
        NativeSlots::Combinator {
            all_settled: mode == Mode::AllSettled,
            values,
            remaining: len_u32,
            target: ReactionTarget::Promise(result_promise),
        },
        0,
    );
    vm.root_temp(record);
    let Some(combinator) = record.as_object() else {
        return false;
    };
    react_each(vm, host, elements_id, len_u32, |index| Reaction::Element {
        combinator,
        index,
    });
    true
}

#[optimize(size)]
fn hot_combine(
    vm: &mut Vm,
    host: Host<'_>,
    ctor: Value,
    items: Value,
    mode: Mode,
    name: &'static str,
) -> R<Value> {
    if !ctor.is_object() {
        return Err(err(
            ErrorKind::TypeError,
            "Promise combinator called on non-object",
        ));
    }
    with_roots(vm, |vm| {
        vm.root_temp(ctor);
        vm.root_temp(items);
        if protocol::is_intrinsic_ctor(vm, ctor) && protocol::protocol_is_intact(vm) {
            let id = state::new_promise(vm);
            let promise = Value::from_object(id);
            vm.root_temp(promise);
            if try_combine_plain_array(vm, host, items, mode, id) {
                return Ok(promise);
            }
        }
        call_helper(vm, host, ctor, &[items], name)
    })
}

#[optimize(size)]
pub(super) fn promise_all(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    hot_combine(vm, host, this, arg(args, 0), Mode::All, ALL_IMPL)
}

#[optimize(size)]
pub(super) fn promise_race(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    hot_combine(vm, host, this, arg(args, 0), Mode::Race, RACE_IMPL)
}
