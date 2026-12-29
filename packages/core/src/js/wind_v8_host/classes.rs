// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0


use wasm_bindgen::JsValue;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, host_class_names};

use super::handles::{SharedRef, global_value, prop_of};

pub(crate) struct V8Classes {
    values: Vec<JsValue>,
}

impl V8Classes {
        let mut values = Vec::new();
        for name in host_class_names() {
            let ctor = global_value(name);
            let proto = prop_of(&ctor, "prototype");
            for value in [ctor, proto] {
                if value.is_object() || value.is_function() {
                }
                values.push(value);
            }
        }
    }

    pub(super) fn proto(&self, class: &str) -> Option<&JsValue> {
        let index = host_class_names().position(|name| name == class)?;
        self.values.get(2 * index + 1)
    }
}

    let ids = vm.intrinsics.host_classes.as_flattened();
}

pub(super) fn wind_class_to_v8(vm: &Vm, shared: &SharedRef, id: ObjectId) -> Option<JsValue> {
    let ids = vm.intrinsics.host_classes.as_flattened();
    let position = ids.iter().position(|&known| known == Some(id))?;
    let value = shared.borrow().v8_classes.values.get(position).cloned()?;
    (!value.is_undefined()).then_some(value)
}
