// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Declarative bidirectional mapping between V8 built-in classes/intrinsics and Wind intrinsics.

use wasm_bindgen::JsValue;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, host_class_names};

use super::glue::ObjectIds;
use super::handles::{SharedRef, global_value, prop_of};

/// Declarative slot indices for V8 intrinsics appended after `host_class_names()` in `V8Classes`.
#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IntrinsicSlot {
    ObjectProto = 0,
    ArrayProto = 1,
    FunctionProto = 2,
    ErrorProto = 3,
    TypeErrorProto = 4,
    RangeErrorProto = 5,
    ReferenceErrorProto = 6,
    SyntaxErrorProto = 7,
    EvalErrorProto = 8,
    UriErrorProto = 9,
    TypeErrorCtor = 10,
    RangeErrorCtor = 11,
    ReferenceErrorCtor = 12,
    SyntaxErrorCtor = 13,
    EvalErrorCtor = 14,
    UriErrorCtor = 15,
    FunctionCtor = 16,
    ObjectCtor = 17,
    ArrayCtor = 18,
    ErrorCtor = 19,
    ArrayEntries = 20,
    ArrayKeys = 21,
    ArrayValues = 22,
    ArrayForEach = 23,
    JsonObj = 24,
    MathObj = 25,
    ReflectObj = 26,
    ProxyCtor = 27,
    ProxyRevocable = 28,
    FunctionShim = 29,
    AsyncFunctionCtor = 30,
    AsyncFunctionProto = 31,
    GeneratorFunctionCtor = 32,
    GeneratorFunctionProto = 33,
    AsyncGeneratorFunctionCtor = 34,
    AsyncGeneratorFunctionProto = 35,
    EvalFn = 36,
    EvalShim = 37,
}

impl IntrinsicSlot {
    pub(super) fn from_index(index: usize) -> Option<Self> {
        Some(match index {
            0 => Self::ObjectProto,
            1 => Self::ArrayProto,
            2 => Self::FunctionProto,
            3 => Self::ErrorProto,
            4 => Self::TypeErrorProto,
            5 => Self::RangeErrorProto,
            6 => Self::ReferenceErrorProto,
            7 => Self::SyntaxErrorProto,
            8 => Self::EvalErrorProto,
            9 => Self::UriErrorProto,
            10 => Self::TypeErrorCtor,
            11 => Self::RangeErrorCtor,
            12 => Self::ReferenceErrorCtor,
            13 => Self::SyntaxErrorCtor,
            14 => Self::EvalErrorCtor,
            15 => Self::UriErrorCtor,
            16 => Self::FunctionCtor,
            17 => Self::ObjectCtor,
            18 => Self::ArrayCtor,
            19 => Self::ErrorCtor,
            20 => Self::ArrayEntries,
            21 => Self::ArrayKeys,
            22 => Self::ArrayValues,
            23 => Self::ArrayForEach,
            24 => Self::JsonObj,
            25 => Self::MathObj,
            26 => Self::ReflectObj,
            27 => Self::ProxyCtor,
            28 => Self::ProxyRevocable,
            29 => Self::FunctionShim,
            30 => Self::AsyncFunctionCtor,
            31 => Self::AsyncFunctionProto,
            32 => Self::GeneratorFunctionCtor,
            33 => Self::GeneratorFunctionProto,
            34 => Self::AsyncGeneratorFunctionCtor,
            35 => Self::AsyncGeneratorFunctionProto,
            36 => Self::EvalFn,
            37 => Self::EvalShim,
            _ => return None,
        })
    }
}

/// Language globals that are callable built-ins and not already in `host_class_names` or
/// `IntrinsicSlot`. Their V8 originals map to Wind's originals, both captured at realm boot.
pub(super) const LANGUAGE_CTORS: [&str; 31] = [
    "Symbol",
    "BigInt",
    "Iterator",
    "ArrayBuffer",
    "SharedArrayBuffer",
    "DataView",
    "Int8Array",
    "Uint8Array",
    "Uint8ClampedArray",
    "Int16Array",
    "Uint16Array",
    "Int32Array",
    "Uint32Array",
    "Float16Array",
    "Float32Array",
    "Float64Array",
    "BigInt64Array",
    "BigUint64Array",
    "SuppressedError",
    "DisposableStack",
    "AsyncDisposableStack",
    "parseInt",
    "parseFloat",
    "isNaN",
    "isFinite",
    "encodeURI",
    "encodeURIComponent",
    "decodeURI",
    "decodeURIComponent",
    "escape",
    "unescape",
];

/// V8 constructors and prototypes in the order of Wind's `HostClassIds`, followed by
/// `IntrinsicSlot` entries so every crossing resolves intrinsics in one WeakMap lookup, then
/// `LANGUAGE_CTORS` originals captured from the realm's global at boot.
pub(crate) struct V8Classes {
    values: Vec<JsValue>,
    positions: ObjectIds,
    intrinsics_start: usize,
    language_start: usize,
}

impl V8Classes {
    pub(super) fn capture(intrinsics: &[&JsValue]) -> Self {
        let positions = ObjectIds::new();
        let mut values = Vec::new();
        for name in host_class_names() {
            let ctor = global_value(name);
            let proto = prop_of(&ctor, "prototype");
            for value in [ctor, proto] {
                if value.is_object() || value.is_function() {
                    positions.set_id(&value, values.len() as u32);
                }
                values.push(value);
            }
        }
        let intrinsics_start = values.len();
        for &value in intrinsics {
            if value.is_object() || value.is_function() {
                positions.set_id(value, values.len() as u32);
            }
            values.push(value.clone());
        }
        let language_start = values.len();
        for name in LANGUAGE_CTORS {
            let value = global_value(name);
            if value.is_object() || value.is_function() {
                positions.set_id(&value, values.len() as u32);
            }
            values.push(value);
        }
        Self {
            values,
            positions,
            intrinsics_start,
            language_start,
        }
    }

    pub(super) fn positions(&self) -> &ObjectIds {
        &self.positions
    }

    /// Returns the `LANGUAGE_CTORS` index for `position` if it belongs to that table.
    pub(super) fn language_index(&self, position: u32) -> Option<usize> {
        let index = (position as usize).checked_sub(self.language_start)?;
        (index < LANGUAGE_CTORS.len()).then_some(index)
    }

    /// Returns the V8 original captured for `LANGUAGE_CTORS[index]`.
    pub(super) fn language_value(&self, index: usize) -> Option<&JsValue> {
        self.values.get(self.language_start + index)
    }

    /// Returns the `IntrinsicSlot` for `position` if it belongs to the intrinsics table.
    pub(super) fn intrinsic_slot(&self, position: u32) -> Option<IntrinsicSlot> {
        let index = (position as usize).checked_sub(self.intrinsics_start)?;
        IntrinsicSlot::from_index(index)
    }

    /// Returns the V8 value registered for `slot`.
    pub(super) fn intrinsic_value(&self, slot: IntrinsicSlot) -> Option<&JsValue> {
        self.values.get(self.intrinsics_start + slot as usize)
    }

    pub(super) fn proto(&self, class: &str) -> Option<&JsValue> {
        let index = host_class_names().position(|name| name == class)?;
        self.values.get(2 * index + 1)
    }

    pub(super) fn ctor(&self, class: &str) -> Option<&JsValue> {
        let index = host_class_names().position(|name| name == class)?;
        self.values.get(2 * index)
    }
}

pub(super) fn class_at(vm: &Vm, position: u32) -> Option<Value> {
    let ids = vm.intrinsics.host_classes.as_flattened();
    ids.get(position as usize)
        .copied()
        .flatten()
        .map(Value::from_object)
}

pub(super) fn wind_class_to_v8(vm: &Vm, shared: &SharedRef, id: ObjectId) -> Option<JsValue> {
    let ids = vm.intrinsics.host_classes.as_flattened();
    let position = ids.iter().position(|&known| known == Some(id))?;
    let value = shared.borrow().v8_classes.values.get(position).cloned()?;
    (!value.is_undefined()).then_some(value)
}
