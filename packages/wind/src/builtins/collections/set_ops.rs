// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ES2025 Set algebra methods driven by a lazily compiled prelude over Set table primitives.

use alloc::vec;

use super::keyed::{next_entry, remove, set_add_obj, size};
use super::weak::{Host, bool_value};
use super::{alloc_set_instance, has_entry};
use crate::builtins::prelude::{CaptureMode, PreludeExtra, PreludeSpec};
use crate::builtins::{R, arg, err, make_array_owned, with_roots};
use crate::error::ErrorKind;
use crate::heap::{ObjectKind, SetData};
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

const SET_OPS_CAPTURED: &str = "\0ks_set_ops_captured";
const SET_OPS_IMPL: &str = "\0ks_set_ops_impl";

/// Intrinsics read while the realm is built, before a page can replace them.
const INTRINSICS: [&[&str]; 4] = [
    &["Function", "prototype", "call"],
    &["TypeError"],
    &["RangeError"],
    &["Math", "trunc"],
];

const NATIVES: [PreludeExtra; 1] = [PreludeExtra::Native("setPrim", set_ops_prim)];

const PRELUDE: &str = concat!(
    r#"(function(functionCall,TypeErrorCtor,RangeErrorCtor,mathTrunc,setPrim){"use strict";var DONE={};func"#,
    r#"tion newSet(){return setPrim(0);}function cloneSet(set){return setPrim(1,set);}function setSize(set)"#,
    r#"{return setPrim(2,set);}function setHas(set,value){return setPrim(3,set,value);}function setAdd(set,"#,
    r#"value){return setPrim(4,set,value);}function setDelete(set,value){return setPrim(5,set,value);}funct"#,
    r#"ion setNextLive(set,cursor){return setPrim(6,set,cursor);}function isObject(v){return v!==null&&(typ"#,
    r#"eof v==="object"||typeof v==="function");}function call0(fn,thisArg){return functionCall.call(fn,thi"#,
    r#"sArg);}function call1(fn,thisArg,arg){return functionCall.call(fn,thisArg,arg);}function getRecord(o"#,
    r#"ther){if(!isObject(other))throw new TypeErrorCtor("Set operation argument is not an object");var raw"#,
    r#"Size=other.size;var numberSize=+rawSize;if(numberSize!==numberSize)throw new TypeErrorCtor("Set-like"#,
    r#" object size is NaN");var integerSize=mathTrunc(numberSize);if(integerSize<0)throw new RangeErrorCto"#,
    r#"r("Set-like object size is negative");var has=other.has;if(typeof has!=="function")throw new TypeErr"#,
    r#"orCtor("Set-like has is not callable");var keys=other.keys;if(typeof keys!=="function")throw new Typ"#,
    r#"eErrorCtor("Set-like keys is not callable");return{object:other,size:integerSize,has:has,keys:keys};"#,
    r#"}function recordHas(record,value){return !!call1(record.has,record.object,value);}function startKeys"#,
    r#"(record){var iterator=call0(record.keys,record.object);if(!isObject(iterator))throw new TypeErrorCto"#,
    r#"r("Set-like keys did not return an object");var next=iterator.next;if(typeof next!=="function")throw"#,
    r#" new TypeErrorCtor("iterator next is not callable");return{iterator:iterator,next:next};}function ne"#,
    r#"xtValue(it){var result=call0(it.next,it.iterator);if(!isObject(result))throw new TypeErrorCtor("iter"#,
    r#"ator result is not object");if(result.done)return DONE;return result.value;}function closeIterator(i"#,
    r#"terator){var ret=iterator.return;if(ret===undefined||ret===null)return;if(typeof ret!=="function")th"#,
    r#"row new TypeErrorCtor("iterator return is not callable");var result=call0(ret,iterator);if(!isObject"#,
    r#"(result))throw new TypeErrorCtor("iterator return result is not object");}function eachLive(set,visi"#,
    r#"t){var cursor=0,entry;for(;;){entry=setNextLive(set,cursor);if(entry===undefined)return true;cursor="#,
    r#"entry[1];if(visit(entry[0])===false)return false;}}function union(set,other){var record=getRecord(ot"#,
    r#"her),it=startKeys(record),out=cloneSet(set),value;for(;;){value=nextValue(it);if(value===DONE)return"#,
    r#" out;setAdd(out,value);}}function intersection(set,other){var record=getRecord(other),out=newSet();i"#,
    r#"f(setSize(set)<=record.size){eachLive(set,function(value){if(recordHas(record,value))setAdd(out,valu"#,
    r#"e);return true;});}else{var it=startKeys(record);for(;;){var value=nextValue(it);if(value===DONE)ret"#,
    r#"urn out;if(setHas(set,value))setAdd(out,value);}}return out;}function difference(set,other){var reco"#,
    r#"rd=getRecord(other),out=cloneSet(set);if(setSize(set)<=record.size){eachLive(out,function(value){if("#,
    r#"recordHas(record,value))setDelete(out,value);return true;});}else{var it=startKeys(record);for(;;){v"#,
    r#"ar value=nextValue(it);if(value===DONE)return out;setDelete(out,value);}}return out;}function symmet"#,
    r#"ricDifference(set,other){var record=getRecord(other),it=startKeys(record),out=cloneSet(set);for(;;){"#,
    r#"var value=nextValue(it);if(value===DONE)return out;if(setHas(set,value))setDelete(out,value);else se"#,
    r#"tAdd(out,value);}}function isSubsetOf(set,other){var record=getRecord(other);if(setSize(set)>record."#,
    r#"size)return false;return eachLive(set,function(value){return recordHas(record,value);});}function is"#,
    r#"SupersetOf(set,other){var record=getRecord(other);if(setSize(set)<record.size)return false;var it=st"#,
    r#"artKeys(record);for(;;){var value=nextValue(it);if(value===DONE)return true;if(!setHas(set,value)){c"#,
    r#"loseIterator(it.iterator);return false;}}}function isDisjointFrom(set,other){var record=getRecord(ot"#,
    r#"her);if(setSize(set)<=record.size)return eachLive(set,function(value){return !recordHas(record,value"#,
    r#");});var it=startKeys(record);for(;;){var value=nextValue(it);if(value===DONE)return true;if(setHas("#,
    r#"set,value)){closeIterator(it.iterator);return false;}}}return function(op,other){switch(op){case 0:r"#,
    r#"eturn union(this,other);case 1:return intersection(this,other);case 2:return difference(this,other);"#,
    r#"case 3:return symmetricDifference(this,other);case 4:return isSubsetOf(this,other);case 5:return isS"#,
    r#"upersetOf(this,other);default:return isDisjointFrom(this,other);}};})"#
);

#[rustfmt::skip]
const SPEC: PreludeSpec = PreludeSpec {
    source: PRELUDE,
    capture: CaptureMode::Paths {
        intrinsics: &INTRINSICS,
        extras: &NATIVES,
    },
    captured: SET_OPS_CAPTURED,
    prefix: &[],
    outputs: &[],
    result_name: SET_OPS_IMPL,
    result_hidden: true,
};

const METHOD_NAMES: [&str; 7] = [
    "Set.prototype.union",
    "Set.prototype.intersection",
    "Set.prototype.difference",
    "Set.prototype.symmetricDifference",
    "Set.prototype.isSubsetOf",
    "Set.prototype.isSupersetOf",
    "Set.prototype.isDisjointFrom",
];

#[rustfmt::skip]
pub(super) fn capture_set_ops(vm: &mut Vm, host: Host<'_>) { SPEC.capture(vm, host).expect("Set algebra intrinsics"); }

#[rustfmt::skip]
fn set_proto(vm: &Vm) -> R<ObjectId> { vm.intrinsics.set_proto.ok_or_else(|| err(ErrorKind::InternalError, "Set prototype missing")) }

#[rustfmt::skip]
fn set_object(vm: &Vm, value: Value, method: &'static str) -> R<(ObjectId, u32)> { super::weak::this_object_payload(vm, value, ObjectKind::Set, method) }

#[optimize(size)]
pub(super) fn set_op_dispatch(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
    magic: u16,
) -> R<Value> {
    let name = METHOD_NAMES
        .get(usize::from(magic))
        .copied()
        .unwrap_or("Set.prototype");
    set_object(vm, this, name)?;
    let other = arg(args, 0);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(other);
        let implementation = SPEC.ensure(vm, host)?;
        vm.root_temp(implementation);
        let op = Value::from_i32(i32::from(magic));
        vm.call_value(implementation, this, &[op, other], host)
    })
}

/// Applies one Set table primitive; op 0 creates, 1 clones, 2 sizes, 3 tests, 4 adds, 5 deletes,
/// 6 steps a live entry as a pair of value and next cursor.
#[rustfmt::skip]
#[optimize(size)]
fn set_ops_prim(vm: &mut Vm, _host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let op = arg(args, 0).as_f64().unwrap_or(-1.0) as i32;
    if op == 0 {
        let proto = set_proto(vm)?;
        return Ok(alloc_set_instance(vm, proto, SetData::default()));
    }
    let (id, payload) = set_object(vm, arg(args, 1), "Set.prototype")?;
    match op {
        1 => { let data = vm.heap.sets.get_raw(payload).cloned().unwrap_or_default(); let proto = set_proto(vm)?; Ok(alloc_set_instance(vm, proto, data)) }
        2 => Ok(Value::from_number(size::<Value>(vm, payload) as f64)),
        3 => Ok(bool_value(has_entry::<Value>(vm, payload, arg(args, 2)))),
        4 => { set_add_obj(vm, id, payload, arg(args, 2)); Ok(Value::UNDEFINED) }
        5 => { remove::<Value>(vm, payload, arg(args, 2)); Ok(Value::UNDEFINED) }
        _ => {
            let mut cursor = arg(args, 2).as_f64().unwrap_or(0.0) as u64;
            let Some(entry) = next_entry::<Value>(vm, payload, &mut cursor) else {
                return Ok(Value::UNDEFINED);
            };
            make_array_owned(vm, vec![entry, Value::from_number(cursor as f64)])
        }
    }
}
