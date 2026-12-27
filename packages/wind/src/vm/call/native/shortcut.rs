// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Numeric tags identifying built-in functions that take a shortcut in `vm::call::native`.
//! Stored in the function header payload so replacing a method drops its shortcut automatically.

use super::super::rounds::Method;

pub(in crate::vm) const SHORTCUT_DIRECT: u32 = 0x80;
pub(in crate::vm) const SHORTCUT_MAP: u32 = 0x40;

/// Names a built-in that calls treat in a special way. Its function object holds the number, so
/// a page that replaces the method also gets rid of the shortcut.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::vm::call) struct Shortcut(pub(in crate::vm::call) u32);

impl Shortcut {
    pub(in crate::vm::call) const NONE: Self = Self(0);
    /// `call` and `apply`, which only rearrange the arguments of another call. That call can
    /// then have a shortcut of its own.
    pub(in crate::vm::call) const FORWARD: Self = Self(1);
    /// Unary `Math` functions handled in one compact numeric range. `math_unary_hot` maps these
    /// ids to the host/local unary table index.
    pub(in crate::vm::call) const MATH_SIN: Self = Self(2);
    pub(in crate::vm::call) const MATH_COS: Self = Self(3);
    pub(in crate::vm::call) const MATH_TAN: Self = Self(4);
    pub(in crate::vm::call) const MATH_ASIN: Self = Self(5);
    pub(in crate::vm::call) const MATH_ACOS: Self = Self(6);
    pub(in crate::vm::call) const MATH_ATAN: Self = Self(7);
    pub(in crate::vm::call) const MATH_EXP: Self = Self(8);
    pub(in crate::vm::call) const MATH_LOG: Self = Self(9);
    pub(in crate::vm::call) const DATE_NOW: Self = Self(30);
    /// Generator `next`, answered without a call frame.
    pub(in crate::vm::call) const NEXT: Self = Self(31);
    /// Getter-only tags used by the property IC; the call path always falls through to the
    /// NativeFn implementation.
    pub(in crate::vm::call) const DV_GET_F64: Self = Self(36);
    pub(in crate::vm::call) const DV_SET_F64: Self = Self(37);
    pub(in crate::vm::call) const DATE_SET_TIME: Self = Self(39);
    pub(in crate::vm::call) const DATE_GET_FULL_YEAR: Self = Self(40);
    pub(in crate::vm::call) const DATE_GET_MONTH: Self = Self(41);
    pub(in crate::vm::call) const DATE_GET_DATE: Self = Self(42);
    pub(in crate::vm::call) const DATE_GET_DAY: Self = Self(43);
    pub(in crate::vm::call) const DATE_GET_HOURS: Self = Self(44);
    pub(in crate::vm::call) const DATE_GET_MINUTES: Self = Self(45);
    pub(in crate::vm::call) const DATE_GET_SECONDS: Self = Self(46);
    pub(in crate::vm::call) const DATE_GET_MILLISECONDS: Self = Self(47);
    pub(in crate::vm::call) const DV_BYTE_LENGTH: Self = Self(54);
    pub(in crate::vm::call) const AB_BYTE_LENGTH: Self = Self(55);
    pub(in crate::vm::call) const MAP_SIZE: Self = Self(56);
    pub(in crate::vm::call) const SET_SIZE: Self = Self(57);
    pub(in crate::vm::call) const PROMISE_THEN: Self = Self(84);
    pub(in crate::vm::call) const PROMISE_CATCH: Self = Self(85);
    pub(in crate::vm::call) const PROMISE_RESOLVE: Self = Self(86);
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

    /// Pure leaf shortcuts answered by `run_leaf`.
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
    pub(in crate::vm::call) const CLZ32: Self = Self(0x94);
    pub(in crate::vm::call) const MATH_FROUND: Self = Self(0x95);
    pub(in crate::vm::call) const MATH_SIGN: Self = Self(0x96);

    /// Mutating map/direct shortcuts answered by `run_map`.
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
    pub(in crate::vm::call) const WEAK_MAP_SET: Self = Self(0xD3);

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
