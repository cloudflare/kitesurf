// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Numeric tags identifying built-in functions that take a shortcut in `vm::call::native`.
//! Stored in the function header payload so replacing a method drops its shortcut automatically.

use crate::heap::ObjectKind;
use crate::value::{ObjectId, Value};
use crate::vm::Vm;
use super::super::rounds::Method;

pub(in crate::vm) const SHORTCUT_DIRECT: u32 = 0x80;
pub(in crate::vm) const SHORTCUT_MAP: u32 = 0x40;
pub(in crate::vm) const SHORTCUT_FN_CALL: u32 = Shortcut::FN_CALL.0;
pub(in crate::vm) const SHORTCUT_FN_CALL_NATIVE: u32 = Shortcut::FN_CALL_NATIVE.0;

/// Names a built-in that calls treat in a special way. Its function object holds the number, so
/// a page that replaces the method also gets rid of the shortcut.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::vm::call) struct Shortcut(pub(in crate::vm::call) u32);

impl Shortcut {
    pub(in crate::vm::call) const NONE: Self = Self(0);
    /// `call` and `apply`, which only rearrange the arguments of another call. That call can
    /// then have a shortcut of its own.
    pub(in crate::vm::call) const FORWARD: Self = Self(1);
    pub(in crate::vm::call) const MATH_ACOS: Self = Self(2);
    pub(in crate::vm::call) const MATH_ACOSH: Self = Self(3);
    pub(in crate::vm::call) const MATH_ASIN: Self = Self(4);
    pub(in crate::vm::call) const MATH_ASINH: Self = Self(5);
    pub(in crate::vm::call) const MATH_ATAN: Self = Self(6);
    pub(in crate::vm::call) const MATH_ATANH: Self = Self(7);
    pub(in crate::vm::call) const MATH_CBRT: Self = Self(8);
    pub(in crate::vm::call) const MATH_COS: Self = Self(9);
    pub(in crate::vm::call) const MATH_COSH: Self = Self(10);
    pub(in crate::vm::call) const MATH_EXP: Self = Self(11);
    pub(in crate::vm::call) const MATH_EXPM1: Self = Self(12);
    pub(in crate::vm::call) const MATH_FROUND: Self = Self(13);
    pub(in crate::vm::call) const MATH_LOG: Self = Self(14);
    pub(in crate::vm::call) const MATH_LOG1P: Self = Self(15);
    pub(in crate::vm::call) const MATH_LOG10: Self = Self(16);
    pub(in crate::vm::call) const MATH_LOG2: Self = Self(17);
    pub(in crate::vm::call) const MATH_SIN: Self = Self(18);
    pub(in crate::vm::call) const MATH_SINH: Self = Self(19);
    pub(in crate::vm::call) const MATH_TAN: Self = Self(20);
    pub(in crate::vm::call) const MATH_TANH: Self = Self(21);
    pub(in crate::vm::call) const MATH_SIGN: Self = Self(22);
    pub(in crate::vm::call) const INDEX_OF: Self = Self(23);
    pub(in crate::vm::call) const INCLUDES: Self = Self(24);
    pub(in crate::vm::call) const JOIN: Self = Self(25);
    pub(in crate::vm::call) const FN_CALL: Self = Self(26);
    pub(in crate::vm::call) const FN_CALL_NATIVE: Self = Self(27);
    pub(in crate::vm::call) const WEAK_MAP_SET: Self = Self(29);
    pub(in crate::vm::call) const DATE_NOW: Self = Self(30);
    /// The `next` of generators, which run in the current loop, so it can push a frame. It has no
    /// name in `MARKS`, because scripts reach it only through a generator.
    pub(in crate::vm::call) const NEXT: Self = Self(31);
    pub(in crate::vm::call) const REFLECT_GET: Self = Self(32);
    pub(in crate::vm::call) const REFLECT_HAS: Self = Self(33);
    pub(in crate::vm::call) const REFLECT_SET: Self = Self(34);
    pub(in crate::vm::call) const TO_FIXED: Self = Self(35);
    pub(in crate::vm::call) const DV_GET_F64: Self = Self(36);
    pub(in crate::vm::call) const DV_SET_F64: Self = Self(37);
    pub(in crate::vm::call) const STRING_CALL: Self = Self(48);
    pub(in crate::vm::call) const TO_LOWER_CASE: Self = Self(49);
    pub(in crate::vm::call) const TO_UPPER_CASE: Self = Self(50);
    pub(in crate::vm::call) const REPLACE: Self = Self(51);
    pub(in crate::vm::call) const LAST_INDEX_OF: Self = Self(52);
    pub(in crate::vm::call) const DV_BYTE_LENGTH: Self = Self(54);
    pub(in crate::vm::call) const AB_BYTE_LENGTH: Self = Self(55);
    pub(in crate::vm::call) const MAP_SIZE: Self = Self(56);
    pub(in crate::vm::call) const SET_SIZE: Self = Self(57);
    pub(in crate::vm::call) const RANDOM: Self = Self(59);
    pub(in crate::vm::call) const NUMBER_TO_STRING: Self = Self(60);
    pub(in crate::vm::call) const PARSE_INT: Self = Self(61);
    pub(in crate::vm::call) const STRING_SLICE: Self = Self(62);
    pub(in crate::vm::call) const NUMBER_CALL: Self = Self(63);
    pub(in crate::vm::call) const OBJ_TO_STRING: Self = Self(64);
    pub(in crate::vm::call) const REGEXP_EXEC: Self = Self(65);
    pub(in crate::vm::call) const REGEXP_TEST: Self = Self(66);
    pub(in crate::vm::call) const OBJECT_ASSIGN: Self = Self(80);
    pub(in crate::vm::call) const PROMISE_THEN: Self = Self(84);
    pub(in crate::vm::call) const PROMISE_CATCH: Self = Self(85);
    pub(in crate::vm::call) const PROMISE_RESOLVE: Self = Self(86);
    pub(in crate::vm::call) const JSON_STRINGIFY: Self = Self(88);
    pub(in crate::vm::call) const OBJECT_DEFINE_PROPERTY: Self = Self(89);
    pub(in crate::vm::call) const CLZ32: Self = Self(90);
    pub(in crate::vm::call) const BIGINT_CALL: Self = Self(91);
    pub(in crate::vm::call) const STRING_INDEX_OF: Self = Self(92);
    pub(in crate::vm::call) const GLOBAL_IS_NAN: Self = Self(93);
    pub(in crate::vm::call) const GLOBAL_IS_FINITE: Self = Self(94);
    pub(in crate::vm::call) const STRING_INCLUDES: Self = Self(98);
    pub(in crate::vm::call) const STRING_STARTS_WITH: Self = Self(99);
    pub(in crate::vm::call) const STRING_ENDS_WITH: Self = Self(100);
    pub(in crate::vm::call) const STRING_LAST_INDEX_OF: Self = Self(101);
    pub(in crate::vm::call) const STRING_TRIM: Self = Self(102);
    pub(in crate::vm::call) const OBJECT_GET_PROTOTYPE_OF: Self = Self(103);
    pub(in crate::vm::call) const MAP_DELETE: Self = Self(105);
    pub(in crate::vm::call) const SET_DELETE: Self = Self(106);
    pub(in crate::vm::call) const MAP_CLEAR: Self = Self(107);
    pub(in crate::vm::call) const SET_CLEAR: Self = Self(108);
    pub(in crate::vm::call) const DECODE_URI_COMPONENT: Self = Self(111);
    pub(in crate::vm::call) const DECODE_URI: Self = Self(112);
    pub(in crate::vm::call) const STRING_SUBSTRING: Self = Self(113);
    pub(in crate::vm::call) const STRING_SUBSTR: Self = Self(114);
    pub(in crate::vm::call) const STRING_REPEAT: Self = Self(115);
    pub(in crate::vm::call) const STRING_PAD_START: Self = Self(116);
    pub(in crate::vm::call) const STRING_REPLACE_ALL: Self = Self(117);
    pub(in crate::vm::call) const STRING_CONCAT: Self = Self(118);
    pub(in crate::vm::call) const FROM_CODE_POINT: Self = Self(119);
    pub(in crate::vm::call) const ARRAY_AT: Self = Self(120);
    pub(in crate::vm::call) const REFLECT_CONSTRUCT: Self = Self(121);
    pub(in crate::vm::call) const ENCODE_URI_COMPONENT: Self = Self(122);
    pub(in crate::vm::call) const ENCODE_URI: Self = Self(123);
    /// New numbers go on from here. From 0x80 to 0xFF the number itself sends a call straight into
    /// the loop, where a built-in it does not know would answer with a wrong value.
    pub(in crate::vm::call) const SYMBOL_FOR: Self = Self(0x100);
    pub(in crate::vm::call) const IS_PROTOTYPE_OF: Self = Self(0x101);
    pub(in crate::vm::call) const GET_OWN_PROPERTY_SYMBOLS: Self = Self(0x102);
    pub(in crate::vm::call) const OBJECT_CREATE: Self = Self(0x103);
    pub(in crate::vm::call) const OBJECT_DEFINE_PROPERTIES: Self = Self(0x104);
    pub(in crate::vm::call) const TA_SUBARRAY: Self = Self(0x118);
    pub(in crate::vm::call) const TA_SET: Self = Self(0x119);
    pub(in crate::vm::call) const TA_FILL: Self = Self(0x11A);
    pub(in crate::vm::call) const DV_GET_INT8: Self = Self(0x11B);
    pub(in crate::vm::call) const DV_GET_UINT8: Self = Self(0x11C);
    pub(in crate::vm::call) const DV_SET_8: Self = Self(0x11D);
    pub(in crate::vm::call) const DV_GET_INT16: Self = Self(0x11E);
    pub(in crate::vm::call) const DV_GET_UINT16: Self = Self(0x11F);
    pub(in crate::vm::call) const DV_SET_16: Self = Self(0x120);
    pub(in crate::vm::call) const DV_GET_INT32: Self = Self(0x121);
    pub(in crate::vm::call) const DV_GET_UINT32: Self = Self(0x122);
    pub(in crate::vm::call) const DV_SET_32: Self = Self(0x123);
    pub(in crate::vm::call) const DV_GET_F32: Self = Self(0x124);
    pub(in crate::vm::call) const DV_SET_F32: Self = Self(0x125);

    pub(in crate::vm::call) const FLOOR: Self = Self(0x80);
    pub(in crate::vm::call) const CEIL: Self = Self(0x81);
    pub(in crate::vm::call) const TRUNC: Self = Self(0x82);
    pub(in crate::vm::call) const ROUND: Self = Self(0x83);
    pub(in crate::vm::call) const ABS: Self = Self(0x84);
    pub(in crate::vm::call) const SQRT: Self = Self(0x85);
    pub(in crate::vm::call) const MIN: Self = Self(0x86);
    pub(in crate::vm::call) const MAX: Self = Self(0x87);
    pub(in crate::vm::call) const IMUL: Self = Self(0x88);
    pub(in crate::vm::call) const CHAR_CODE_AT: Self = Self(0x89);
    pub(in crate::vm::call) const CHAR_AT: Self = Self(0x8A);
    pub(in crate::vm::call) const CODE_POINT_AT: Self = Self(0x8B);
    pub(in crate::vm::call) const STRING_AT: Self = Self(0x8C);
    pub(in crate::vm::call) const DATE_GET_TIME: Self = Self(0x8D);
    pub(in crate::vm::call) const NUMBER_IS_FINITE: Self = Self(0x8E);
    pub(in crate::vm::call) const NUMBER_IS_INTEGER: Self = Self(0x8F);
    pub(in crate::vm::call) const NUMBER_IS_NAN: Self = Self(0x90);
    pub(in crate::vm::call) const IS_ARRAY: Self = Self(0x91);
    pub(in crate::vm::call) const OBJECT_VALUE_OF: Self = Self(0x92);
    pub(in crate::vm::call) const FROM_CHAR_CODE: Self = Self(0x93);
    pub(in crate::vm::call) const DATE_GET_FULL_YEAR: Self = Self(0x94);
    pub(in crate::vm::call) const DATE_GET_MONTH: Self = Self(0x95);
    pub(in crate::vm::call) const DATE_GET_DATE: Self = Self(0x96);
    pub(in crate::vm::call) const DATE_GET_DAY: Self = Self(0x97);
    pub(in crate::vm::call) const DATE_GET_HOURS: Self = Self(0x98);
    pub(in crate::vm::call) const DATE_GET_MINUTES: Self = Self(0x99);
    pub(in crate::vm::call) const DATE_GET_SECONDS: Self = Self(0x9A);
    pub(in crate::vm::call) const DATE_GET_MILLISECONDS: Self = Self(0x9B);

    pub(in crate::vm::call) const MAP_GET: Self = Self(0xC0);
    pub(in crate::vm::call) const MAP_HAS: Self = Self(0xC1);
    pub(in crate::vm::call) const MAP_SET: Self = Self(0xC2);
    pub(in crate::vm::call) const SET_HAS: Self = Self(0xC3);
    pub(in crate::vm::call) const SET_ADD: Self = Self(0xC4);
    pub(in crate::vm::call) const WEAK_MAP_GET: Self = Self(0xC5);
    pub(in crate::vm::call) const WEAK_MAP_HAS: Self = Self(0xC6);
    pub(in crate::vm::call) const WEAK_SET_HAS: Self = Self(0xC7);
    pub(in crate::vm::call) const WEAK_SET_ADD: Self = Self(0xC8);
    pub(in crate::vm::call) const PUSH: Self = Self(0xC9);
    pub(in crate::vm::call) const POP: Self = Self(0xCA);
    pub(in crate::vm::call) const HAS_OWN_PROPERTY: Self = Self(0xCB);
    pub(in crate::vm::call) const HAS_OWN: Self = Self(0xCC);
    pub(in crate::vm::call) const STRING_SPLIT: Self = Self(0xCD);
    pub(in crate::vm::call) const OBJECT_KEYS: Self = Self(0xCE);
    pub(in crate::vm::call) const OBJECT_ENTRIES: Self = Self(0xCF);
    pub(in crate::vm::call) const ARRAY_SLICE: Self = Self(0xD0);
    pub(in crate::vm::call) const ARRAY_CONCAT: Self = Self(0xD1);
    pub(in crate::vm::call) const JSON_PARSE: Self = Self(0xD2);
    pub(in crate::vm::call) const DATE_SET_TIME: Self = Self(0xD3);
    pub(in crate::vm::call) const BIND: Self = Self(0xD4);
    pub(in crate::vm::call) const MAP_KEYS_ITER: Self = Self(0xD5);
    pub(in crate::vm::call) const MAP_VALUES_ITER: Self = Self(0xD6);
    pub(in crate::vm::call) const MAP_ENTRIES_ITER: Self = Self(0xD7);
    pub(in crate::vm::call) const SET_VALUES_ITER: Self = Self(0xD8);
    pub(in crate::vm::call) const SET_ENTRIES_ITER: Self = Self(0xD9);
    pub(in crate::vm::call) const MAP_ITER_NEXT: Self = Self(0xDA);
    pub(in crate::vm::call) const SET_ITER_NEXT: Self = Self(0xDB);
    pub(in crate::vm::call) const ARRAY_ITER_NEXT: Self = Self(0xDC);
    pub(in crate::vm::call) const ARRAY_VALUES_ITER: Self = Self(0xDD);

    #[inline(always)]
    pub(in crate::vm::call) const fn is_leaf(id: u32) -> bool {
        (id & (SHORTCUT_DIRECT | SHORTCUT_MAP)) == SHORTCUT_DIRECT
    }

    #[inline(always)]
    pub(in crate::vm::call) const fn is_map(id: u32) -> bool {
        (id & (SHORTCUT_DIRECT | SHORTCUT_MAP)) == (SHORTCUT_DIRECT | SHORTCUT_MAP)
    }
    pub(in crate::vm::call) const PROMISE_RESOLVING_RESOLVE: Self =
        Self(crate::heap::promise::SHORTCUT_PROMISE_RESOLVE);
    pub(in crate::vm::call) const PROMISE_RESOLVING_REJECT: Self =
        Self(crate::heap::promise::SHORTCUT_PROMISE_REJECT);

    /// Built-ins that call a function for each element. They push frames too, one after another,
    /// and `call::rounds` numbers them after all others.
    pub(in crate::vm::call) const fn round(method: Method) -> Self {
        Self(method.number())
    }
}

/// Returns `Some(true)` for `Math.min`, `Some(false)` for `Math.max`, and `None` otherwise,
/// keeping the shortcut tag check out of the call sites that only need the extreme kind.
#[inline(always)]
pub(in crate::vm) fn math_min_max_tag(vm: &Vm, callee: ObjectId) -> Option<bool> {
    let id = super::shortcut_id_of(vm, callee);
    if id == Shortcut::MIN.0 {
        Some(true)
    } else if id == Shortcut::MAX.0 {
        Some(false)
    } else {
        None
    }
}

#[inline(always)]
pub(crate) fn is_string_replace(vm: &Vm, callee: Value) -> bool {
    let Some(id) = callee.as_object() else {
        return false;
    };
    let Some(cell) = vm.heap.cells.get(id.raw() as usize + 1) else {
        return false;
    };
    (cell[1] >> 16) & 0xFF == ObjectKind::NativeFn as u64
        && (cell[0] >> 32) as u32 == Shortcut::REPLACE.0
}

/// Fast path for `BigInt(x)` calls on i32, BigInt, and boolean values without `bigint_ctor`.
/// Non-constructible checks happen in `Construct`, never in `run_shortcut`.
#[inline(never)]
pub(super) fn bigint_call(vm: &mut Vm, count: usize, first: Value) -> Value {
    if count == 0 {
        return Value::EMPTY;
    }
    if let Some(int) = first.as_i32() {
        return Value::from_bigint(vm.heap.alloc_bigint(crate::bigint::BigInt::from(int)));
    }
    if first.is_bigint() {
        return first;
    }
    if let Some(flag) = first.as_bool() {
        return Value::from_bigint(
            vm.heap
                .alloc_bigint(crate::bigint::BigInt::from(i32::from(flag))),
        );
    }
    Value::EMPTY
}

/// Handles Map/Set `delete`/`clear` out of `answer`.
/// Returns `Value::EMPTY` on incompatible receivers.
#[inline(never)]
pub(super) fn collection_extra_shortcut(
    vm: &mut Vm,
    shortcut: Shortcut,
    this: Value,
    first: Value,
) -> Value {
    match shortcut {
        Shortcut::MAP_DELETE => {
            let Some(map) = super::payload_of(vm, this, ObjectKind::Map) else {
                return Value::EMPTY;
            };
            super::bool_value(crate::builtins::collections::keyed::map_delete(
                vm, map, first,
            ))
        }
        Shortcut::SET_DELETE => {
            let Some(set) = super::payload_of(vm, this, ObjectKind::Set) else {
                return Value::EMPTY;
            };
            super::bool_value(crate::builtins::collections::keyed::set_delete(
                vm, set, first,
            ))
        }
        Shortcut::MAP_CLEAR => {
            let Some(map) = super::payload_of(vm, this, ObjectKind::Map) else {
                return Value::EMPTY;
            };
            crate::builtins::collections::keyed::map_clear(vm, map);
            Value::UNDEFINED
        }
        Shortcut::SET_CLEAR => {
            let Some(set) = super::payload_of(vm, this, ObjectKind::Set) else {
                return Value::EMPTY;
            };
            crate::builtins::collections::keyed::set_clear(vm, set);
            Value::UNDEFINED
        }
        _ => Value::EMPTY,
    }
}
