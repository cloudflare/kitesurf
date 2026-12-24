// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Numeric tags identifying built-in functions that take a shortcut in `vm::call::native`.
//! Stored in the function header payload so replacing a method drops its shortcut automatically.

use crate::heap::ObjectKind;
use crate::value::Value;
use crate::vm::Vm;

use super::super::rounds::Method;

macro_rules! miss {
    ($value:expr) => {
        match $value {
            Some(value) => value,
            None => return Value::EMPTY,
        }
    };
}

/// Names a built-in that calls treat in a special way. Its function object holds the number, so
/// a page that replaces the method also gets rid of the shortcut.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Shortcut(pub(super) u32);

impl Shortcut {
    pub(super) const NONE: Self = Self(0);
    /// `call` and `apply`, which only rearrange the arguments of another call. That call can
    /// then have a shortcut of its own.
    pub(super) const FORWARD: Self = Self(1);
    pub(super) const FLOOR: Self = Self(2);
    pub(super) const CEIL: Self = Self(3);
    pub(super) const TRUNC: Self = Self(4);
    pub(super) const ROUND: Self = Self(5);
    pub(super) const ABS: Self = Self(6);
    pub(super) const SQRT: Self = Self(7);
    pub(super) const MIN: Self = Self(8);
    pub(super) const MAX: Self = Self(9);
    pub(super) const IMUL: Self = Self(10);
    pub(super) const CHAR_CODE_AT: Self = Self(11);
    pub(super) const CHAR_AT: Self = Self(12);
    pub(super) const FROM_CHAR_CODE: Self = Self(13);
    pub(super) const HAS_OWN_PROPERTY: Self = Self(14);
    pub(super) const HAS_OWN: Self = Self(15);
    pub(super) const IS_ARRAY: Self = Self(16);
    pub(super) const PUSH: Self = Self(17);
    pub(super) const POP: Self = Self(18);
    pub(super) const INDEX_OF: Self = Self(19);
    pub(super) const INCLUDES: Self = Self(20);
    pub(super) const JOIN: Self = Self(21);
    pub(super) const MAP_GET: Self = Self(22);
    pub(super) const MAP_HAS: Self = Self(23);
    pub(super) const MAP_SET: Self = Self(24);
    pub(super) const SET_HAS: Self = Self(25);
    pub(super) const SET_ADD: Self = Self(26);
    pub(super) const WEAK_MAP_GET: Self = Self(27);
    pub(super) const WEAK_MAP_HAS: Self = Self(28);
    pub(super) const WEAK_MAP_SET: Self = Self(29);
    pub(super) const DATE_NOW: Self = Self(30);
    /// The `next` of generators, which run in the current loop, so it can push a frame. It has no
    /// name in `MARKS`, because scripts reach it only through a generator.
    pub(super) const NEXT: Self = Self(31);
    pub(super) const REFLECT_GET: Self = Self(32);
    pub(super) const REFLECT_HAS: Self = Self(33);
    pub(super) const REFLECT_SET: Self = Self(34);
    pub(super) const TO_FIXED: Self = Self(35);
    pub(super) const DV_GET_F64: Self = Self(36);
    pub(super) const DV_SET_F64: Self = Self(37);
    pub(super) const DATE_GET_TIME: Self = Self(38);
    pub(super) const DATE_SET_TIME: Self = Self(39);
    pub(super) const DATE_GET_FULL_YEAR: Self = Self(40);
    pub(super) const DATE_GET_MONTH: Self = Self(41);
    pub(super) const DATE_GET_DATE: Self = Self(42);
    pub(super) const DATE_GET_DAY: Self = Self(43);
    pub(super) const DATE_GET_HOURS: Self = Self(44);
    pub(super) const DATE_GET_MINUTES: Self = Self(45);
    pub(super) const DATE_GET_SECONDS: Self = Self(46);
    pub(super) const DATE_GET_MILLISECONDS: Self = Self(47);
    pub(super) const STRING_CALL: Self = Self(48);
    pub(super) const TO_LOWER_CASE: Self = Self(49);
    pub(super) const TO_UPPER_CASE: Self = Self(50);
    pub(super) const REPLACE: Self = Self(51);
    pub(super) const LAST_INDEX_OF: Self = Self(52);
    pub(super) const BIND: Self = Self(53);
    pub(super) const DV_BYTE_LENGTH: Self = Self(54);
    pub(super) const AB_BYTE_LENGTH: Self = Self(55);
    pub(super) const MAP_SIZE: Self = Self(56);
    pub(super) const SET_SIZE: Self = Self(57);
    pub(super) const CODE_POINT_AT: Self = Self(58);
    pub(super) const RANDOM: Self = Self(59);
    pub(super) const NUMBER_TO_STRING: Self = Self(60);
    pub(super) const PARSE_INT: Self = Self(61);
    pub(super) const STRING_SLICE: Self = Self(62);
    pub(super) const NUMBER_CALL: Self = Self(63);
    pub(super) const OBJ_TO_STRING: Self = Self(64);
    pub(super) const REGEXP_EXEC: Self = Self(65);
    pub(super) const REGEXP_TEST: Self = Self(66);
    pub(super) const OBJECT_KEYS: Self = Self(77);
    pub(super) const STRING_SPLIT: Self = Self(78);
    pub(super) const OBJECT_ENTRIES: Self = Self(79);
    pub(super) const OBJECT_ASSIGN: Self = Self(80);
    pub(super) const ARRAY_SLICE: Self = Self(81);
    pub(super) const ARRAY_CONCAT: Self = Self(82);
    pub(super) const WEAK_SET_HAS: Self = Self(83);

    /// Built-ins that call a function for each element. They push frames too, one after another,
    /// and `call::rounds` numbers them after all others.
    pub(super) const fn round(method: Method) -> Self {
        Self(method.number())
    }
}

/// Reports whether cell words belong to `Function.prototype.call` or `apply`.
/// Lets `push_closure_fast` skip frame and intrinsic loads for all other natives.
#[inline(always)]
pub(in crate::vm::call) fn is_forward_words(payload: u64, word: u64) -> bool {
    (word >> 16) & 0xFF == ObjectKind::NativeFn as u64
        && (payload >> 32) as u32 == Shortcut::FORWARD.0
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
