// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Maps the built-in classes that V8 and Wind both define onto each other, so an object from
//! one engine passes `instanceof`, prototype and `constructor` checks in the other.

use wasm_bindgen::JsValue;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, host_class_names};

use super::glue::ObjectIds;
use super::handles::{SharedRef, global_value, prop_of};

/// V8's constructors and prototypes in the order of Wind's `HostClassIds`, two per class,
/// with a map from each object to its position because every crossing asks. The positions after
/// the last class belong to the intrinsics that convert.rs translates itself.
pub(crate) struct V8Classes {
    values: Vec<JsValue>,
    positions: ObjectIds,
    intrinsics_start: usize,
}

impl V8Classes {
    pub(super) fn capture(intrinsics: &[&JsValue]) -> Self {
        let positions = ObjectIds::new_typed();
        let mut values = Vec::new();
        for name in host_class_names() {
            let ctor = global_value(name);
            let proto = prop_of(&ctor, "prototype");
            for value in [ctor, proto] {
                if value.is_object() || value.is_function() {
                    positions.set(&value, &JsValue::from_f64(values.len() as f64));
                }
                values.push(value);
            }
        }
        let intrinsics_start = values.len();
        for &value in intrinsics {
            if value.is_object() || value.is_function() {
                positions.set(value, &JsValue::from_f64(values.len() as f64));
            }
            values.push(value.clone());
        }
        Self {
            values,
            positions,
            intrinsics_start,
        }
    }

    pub(super) fn positions(&self) -> &ObjectIds {
        &self.positions
    }

    /// Returns the index in the list of intrinsics that `capture` got.
    pub(super) fn intrinsic_index(&self, position: u32) -> Option<usize> {
        (position as usize).checked_sub(self.intrinsics_start)
    }

    /// Returns the V8 value at `index` in the list of intrinsics that `capture` got.
    pub(super) fn intrinsic_value(&self, index: usize) -> Option<&JsValue> {
        self.values.get(self.intrinsics_start + index)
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
