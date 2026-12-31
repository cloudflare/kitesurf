// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::builtins::object::{get_global, own_entry};
use crate::heap::ObjectKind;
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

use super::super::rounds::Method;
use super::Shortcut;

/// Where the realm keeps a built-in: on a global object, or on the prototype of a global
/// constructor.
#[derive(Clone, Copy)]
pub(super) enum Owner {
    Global,
    Object(&'static str),
    Prototype(&'static str),
    TypedArrayProto,
}

#[rustfmt::skip]
pub(super) const MARKS: [(Owner, &[(&str, Shortcut)]); 26] = [
    (
        Owner::Global,
        &[
            ("String", Shortcut::STRING_CALL),
            ("parseInt", Shortcut::PARSE_INT),
            ("Number", Shortcut::NUMBER_CALL),
            ("BigInt", Shortcut::BIGINT_CALL),
            ("isNaN", Shortcut::GLOBAL_IS_NAN),
            ("isFinite", Shortcut::GLOBAL_IS_FINITE),
            ("decodeURIComponent", Shortcut::DECODE_URI_COMPONENT),
            ("decodeURI", Shortcut::DECODE_URI),
            ("encodeURIComponent", Shortcut::ENCODE_URI_COMPONENT),
            ("encodeURI", Shortcut::ENCODE_URI),
        ],
    ),
    (
        Owner::Prototype("Function"),
        &[
            ("call", Shortcut::FN_CALL),
            ("apply", Shortcut::FORWARD),
            ("bind", Shortcut::BIND),
        ],
    ),
    (
        Owner::Object("Math"),
        &[
            ("floor", Shortcut::FLOOR),
            ("ceil", Shortcut::CEIL),
            ("trunc", Shortcut::TRUNC),
            ("round", Shortcut::ROUND),
            ("abs", Shortcut::ABS),
            ("sqrt", Shortcut::SQRT),
            ("min", Shortcut::MIN),
            ("max", Shortcut::MAX),
            ("imul", Shortcut::IMUL),
            ("random", Shortcut::RANDOM),
            ("clz32", Shortcut::CLZ32),
            ("acos", Shortcut::MATH_ACOS),
            ("acosh", Shortcut::MATH_ACOSH),
            ("asin", Shortcut::MATH_ASIN),
            ("asinh", Shortcut::MATH_ASINH),
            ("atan", Shortcut::MATH_ATAN),
            ("atanh", Shortcut::MATH_ATANH),
            ("cbrt", Shortcut::MATH_CBRT),
            ("cos", Shortcut::MATH_COS),
            ("cosh", Shortcut::MATH_COSH),
            ("exp", Shortcut::MATH_EXP),
            ("expm1", Shortcut::MATH_EXPM1),
            ("fround", Shortcut::MATH_FROUND),
            ("log", Shortcut::MATH_LOG),
            ("log1p", Shortcut::MATH_LOG1P),
            ("log10", Shortcut::MATH_LOG10),
            ("log2", Shortcut::MATH_LOG2),
            ("sin", Shortcut::MATH_SIN),
            ("sinh", Shortcut::MATH_SINH),
            ("tan", Shortcut::MATH_TAN),
            ("tanh", Shortcut::MATH_TANH),
            ("sign", Shortcut::MATH_SIGN),
        ],
    ),
    (
        Owner::Prototype("String"),
        &[
            ("charCodeAt", Shortcut::CHAR_CODE_AT),
            ("charAt", Shortcut::CHAR_AT),
            ("at", Shortcut::STRING_AT),
            ("toLowerCase", Shortcut::TO_LOWER_CASE),
            ("toUpperCase", Shortcut::TO_UPPER_CASE),
            ("replace", Shortcut::REPLACE),
            ("codePointAt", Shortcut::CODE_POINT_AT),
            ("slice", Shortcut::STRING_SLICE),
            ("split", Shortcut::STRING_SPLIT),
            ("indexOf", Shortcut::STRING_INDEX_OF),
            ("includes", Shortcut::STRING_INCLUDES),
            ("startsWith", Shortcut::STRING_STARTS_WITH),
            ("endsWith", Shortcut::STRING_ENDS_WITH),
            ("lastIndexOf", Shortcut::STRING_LAST_INDEX_OF),
            ("trim", Shortcut::STRING_TRIM),
            ("substring", Shortcut::STRING_SUBSTRING),
            #[cfg(feature = "annex-b")]
            ("substr", Shortcut::STRING_SUBSTR),
            ("repeat", Shortcut::STRING_REPEAT),
            ("padStart", Shortcut::STRING_PAD_START),
            ("replaceAll", Shortcut::STRING_REPLACE_ALL),
            ("concat", Shortcut::STRING_CONCAT),
        ],
    ),
    (
        Owner::Object("String"),
        &[
            ("fromCharCode", Shortcut::FROM_CHAR_CODE),
            ("fromCodePoint", Shortcut::FROM_CODE_POINT),
        ],
    ),
    (
        Owner::Prototype("Object"),
        &[
            ("hasOwnProperty", Shortcut::HAS_OWN_PROPERTY),
            ("toString", Shortcut::OBJ_TO_STRING),
            ("valueOf", Shortcut::OBJECT_VALUE_OF),
            ("isPrototypeOf", Shortcut::IS_PROTOTYPE_OF),
        ],
    ),
    (
        Owner::Object("Object"),
        &[
            ("hasOwn", Shortcut::HAS_OWN),
            ("keys", Shortcut::OBJECT_KEYS),
            ("getPrototypeOf", Shortcut::OBJECT_GET_PROTOTYPE_OF),
            ("entries", Shortcut::OBJECT_ENTRIES),
            ("assign", Shortcut::OBJECT_ASSIGN),
            ("defineProperty", Shortcut::OBJECT_DEFINE_PROPERTY),
            ("getOwnPropertySymbols", Shortcut::GET_OWN_PROPERTY_SYMBOLS),
            ("create", Shortcut::OBJECT_CREATE),
            ("defineProperties", Shortcut::OBJECT_DEFINE_PROPERTIES),
        ],
    ),
    (
        Owner::Object("Array"),
        &[
            ("isArray", Shortcut::IS_ARRAY),
            ("from", Shortcut::round(Method::ARRAY_FROM)),
        ],
    ),
    (
        Owner::Object("JSON"),
        &[
            ("parse", Shortcut::JSON_PARSE),
            ("stringify", Shortcut::JSON_STRINGIFY),
        ],
    ),
    (
        Owner::Prototype("Array"),
        &[
            ("push", Shortcut::PUSH),
            ("pop", Shortcut::POP),
            ("indexOf", Shortcut::INDEX_OF),
            ("includes", Shortcut::INCLUDES),
            ("lastIndexOf", Shortcut::LAST_INDEX_OF),
            ("join", Shortcut::JOIN),
            ("slice", Shortcut::ARRAY_SLICE),
            ("concat", Shortcut::ARRAY_CONCAT),
            ("at", Shortcut::ARRAY_AT),
            ("forEach", Shortcut::round(Method::FOR_EACH)),
            ("map", Shortcut::round(Method::MAP)),
            ("filter", Shortcut::round(Method::FILTER)),
            ("find", Shortcut::round(Method::FIND)),
            ("findIndex", Shortcut::round(Method::FIND_INDEX)),
            ("some", Shortcut::round(Method::SOME)),
            ("every", Shortcut::round(Method::EVERY)),
            ("reduce", Shortcut::round(Method::REDUCE)),
            ("values", Shortcut::ARRAY_VALUES_ITER),
        ],
    ),
    (
        Owner::Prototype("Map"),
        &[
            ("get", Shortcut::MAP_GET),
            ("has", Shortcut::MAP_HAS),
            ("set", Shortcut::MAP_SET),
            ("delete", Shortcut::MAP_DELETE),
            ("clear", Shortcut::MAP_CLEAR),
            ("size", Shortcut::MAP_SIZE),
            ("forEach", Shortcut::round(Method::FOR_EACH_ENTRY)),
            ("keys", Shortcut::MAP_KEYS_ITER),
            ("values", Shortcut::MAP_VALUES_ITER),
            ("entries", Shortcut::MAP_ENTRIES_ITER),
        ],
    ),
    (
        Owner::Prototype("Set"),
        &[
            ("has", Shortcut::SET_HAS),
            ("add", Shortcut::SET_ADD),
            ("delete", Shortcut::SET_DELETE),
            ("clear", Shortcut::SET_CLEAR),
            ("size", Shortcut::SET_SIZE),
            ("forEach", Shortcut::round(Method::FOR_EACH_MEMBER)),
            ("values", Shortcut::SET_VALUES_ITER),
            ("entries", Shortcut::SET_ENTRIES_ITER),
        ],
    ),
    (
        Owner::Prototype("WeakMap"),
        &[
            ("get", Shortcut::WEAK_MAP_GET),
            ("has", Shortcut::WEAK_MAP_HAS),
            ("set", Shortcut::WEAK_MAP_SET),
        ],
    ),
    (
        Owner::Prototype("WeakSet"),
        &[
            ("has", Shortcut::WEAK_SET_HAS),
            ("add", Shortcut::WEAK_SET_ADD),
        ],
    ),
    (
        Owner::Prototype("DataView"),
        &[
            ("getFloat64", Shortcut::DV_GET_F64),
            ("setFloat64", Shortcut::DV_SET_F64),
            ("byteLength", Shortcut::DV_BYTE_LENGTH),
            ("getInt8", Shortcut::DV_GET_INT8),
            ("setInt8", Shortcut::DV_SET_8),
            ("getUint8", Shortcut::DV_GET_UINT8),
            ("setUint8", Shortcut::DV_SET_8),
            ("getInt16", Shortcut::DV_GET_INT16),
            ("setInt16", Shortcut::DV_SET_16),
            ("getUint16", Shortcut::DV_GET_UINT16),
            ("setUint16", Shortcut::DV_SET_16),
            ("getInt32", Shortcut::DV_GET_INT32),
            ("setInt32", Shortcut::DV_SET_32),
            ("getUint32", Shortcut::DV_GET_UINT32),
            ("setUint32", Shortcut::DV_SET_32),
            ("getFloat32", Shortcut::DV_GET_F32),
            ("setFloat32", Shortcut::DV_SET_F32),
        ],
    ),
    (
        Owner::TypedArrayProto,
        &[
            ("subarray", Shortcut::TA_SUBARRAY),
            ("set", Shortcut::TA_SET),
            ("fill", Shortcut::TA_FILL),
        ],
    ),
    (Owner::Object("Date"), &[("now", Shortcut::DATE_NOW)]),
    (
        Owner::Prototype("Date"),
        &[
            ("getTime", Shortcut::DATE_GET_TIME),
            ("valueOf", Shortcut::DATE_GET_TIME),
            ("setTime", Shortcut::DATE_SET_TIME),
            ("getFullYear", Shortcut::DATE_GET_FULL_YEAR),
            ("getMonth", Shortcut::DATE_GET_MONTH),
            ("getDate", Shortcut::DATE_GET_DATE),
            ("getDay", Shortcut::DATE_GET_DAY),
            ("getHours", Shortcut::DATE_GET_HOURS),
            ("getMinutes", Shortcut::DATE_GET_MINUTES),
            ("getSeconds", Shortcut::DATE_GET_SECONDS),
            ("getMilliseconds", Shortcut::DATE_GET_MILLISECONDS),
        ],
    ),
    (
        Owner::Object("Reflect"),
        &[
            ("get", Shortcut::REFLECT_GET),
            ("has", Shortcut::REFLECT_HAS),
            ("set", Shortcut::REFLECT_SET),
            ("getPrototypeOf", Shortcut::OBJECT_GET_PROTOTYPE_OF),
            ("construct", Shortcut::REFLECT_CONSTRUCT),
        ],
    ),
    (
        Owner::Prototype("Number"),
        &[
            ("toFixed", Shortcut::TO_FIXED),
            ("toString", Shortcut::NUMBER_TO_STRING),
        ],
    ),
    (
        Owner::Object("Number"),
        &[
            ("isInteger", Shortcut::NUMBER_IS_INTEGER),
            ("isFinite", Shortcut::NUMBER_IS_FINITE),
            ("isNaN", Shortcut::NUMBER_IS_NAN),
        ],
    ),
    (
        Owner::Prototype("RegExp"),
        &[
            ("exec", Shortcut::REGEXP_EXEC),
            ("test", Shortcut::REGEXP_TEST),
        ],
    ),
    (
        Owner::Prototype("ArrayBuffer"),
        &[("byteLength", Shortcut::AB_BYTE_LENGTH)],
    ),
    (Owner::Prototype("Promise"),
        &[("then", Shortcut::PROMISE_THEN), ("catch", Shortcut::PROMISE_CATCH)]),
    (Owner::Object("Promise"), &[("resolve", Shortcut::PROMISE_RESOLVE)]),
    (Owner::Object("Symbol"), &[("for", Shortcut::SYMBOL_FOR)]),
];

/// Marks the built-ins of a new realm. This has to happen before a script can run, because the
/// names in `MARKS` can lead to other functions afterwards.
pub(crate) fn mark_shortcuts(vm: &mut Vm) {
    for (owner, methods) in MARKS {
        match owner {
            Owner::Global => {
                for &(name, shortcut) in methods {
                    let method = get_global(vm, name).and_then(Value::as_object);
                    mark(vm, method, shortcut);
                }
            }
            _ => {
                let Some(owner) = find_owner(vm, owner) else {
                    continue;
                };
                for &(name, shortcut) in methods {
                    let atom = vm.atoms.intern(name);
                    let method =
                        own_entry(vm, owner, atom).and_then(|entry| entry.value.as_object());
                    mark(vm, method, shortcut);
                }
            }
        }
    }
    mark(vm, vm.intrinsics.generator.next, Shortcut::NEXT);
    mark(vm, vm.intrinsics.map_iterator.next, Shortcut::MAP_ITER_NEXT);
    mark(vm, vm.intrinsics.set_iterator.next, Shortcut::SET_ITER_NEXT);
    mark(
        vm,
        vm.intrinsics.array_iterator.next,
        Shortcut::ARRAY_ITER_NEXT,
    );
}

fn mark(vm: &mut Vm, method: Option<ObjectId>, shortcut: Shortcut) {
    let Some(id) = method.filter(|&id| vm.heap.kind_of(id) == ObjectKind::NativeFn) else {
        return;
    };
    let mut header = vm.heap.header(id);
    header.payload = u64::from(shortcut.0) << 32;
    vm.heap.set_header(id, &header);
}
fn find_owner(vm: &mut Vm, owner: Owner) -> Option<ObjectId> {
    match owner {
        Owner::Global => None,
        Owner::Object(name) => get_global(vm, name)?.as_object(),
        Owner::Prototype(name) => {
            let constructor = get_global(vm, name)?.as_object()?;
            let prototype = own_entry(vm, constructor, vm.atom_prototype)?;
            prototype.value.as_object()
        }
        Owner::TypedArrayProto => vm.intrinsics.typed_array_proto,
    }
}
