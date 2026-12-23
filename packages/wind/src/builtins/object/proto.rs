// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Prototype operations: getPrototypeOf, setPrototypeOf, and the __proto__ accessor.

use crate::atom::Atom;
use crate::builtins::{R, arg, err, proxy};
use crate::error::ErrorKind;
use crate::heap::{FLAG_EXTENSIBLE, ObjectKind};
use crate::value::{ObjectId, Value};
use crate::vm::{Vm, get_property};

use super::imp::{Host, get_global, is_proxy_header, nn, parse_proto};

pub(super) fn object_proto_value(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Value> {
    if let Some(id) = value.as_object() {
        let header = vm.heap.header(id);
        let proto = if is_proxy_header(header) {
            proxy::proxy_get_prototype_of(vm, host, id)?
        } else if header.kind == ObjectKind::Host {
            host.host_get_proto(vm, header.host_handle())?
        } else {
            header.proto
        };
        return Ok(proto.map_or(Value::NULL, Value::from_object));
    }
    nn(value)?;
    let proto = match value {
        value if value.is_string() => vm.intrinsics.string_proto,
        value if value.is_number() => vm.intrinsics.number_proto,
        value if value.is_bool() => vm.intrinsics.boolean_proto,
        value if value.is_bigint() => vm.intrinsics.bigint_proto,
        _ => {
            let Some(ctor) = get_global(vm, "Symbol") else {
                return Ok(Value::NULL);
            };
            return get_property(vm, host, ctor, Atom::PROTOTYPE);
        }
    };
    Ok(proto.map_or(Value::NULL, Value::from_object))
}

fn ordinary_set_proto(vm: &mut Vm, id: ObjectId, proto: Option<ObjectId>) -> bool {
    if Some(id) == vm.intrinsics.object_proto {
        return proto.is_none();
    }
    let h = vm.heap.header(id);
    if h.proto == proto {
        return true;
    }
    if h.flags & FLAG_EXTENSIBLE == 0 {
        return false;
    }
    let mut cursor = proto;
    while let Some(next) = cursor {
        if next == id {
            return false;
        }
        let header = vm.heap.header(next);
        if is_proxy_header(header) {
            break;
        }
        cursor = header.proto;
    }
    let mut next = h;
    next.proto = proto;
    vm.heap.set_header(id, &next);
    vm.heap.shapes.bump_all_proto_epochs();
    true
}

pub(super) fn refused_proto(vm: &Vm, id: ObjectId) -> crate::error::JsError {
    let header = vm.heap.header(id);
    let text = if is_proxy_header(header) {
        "'setPrototypeOf' on proxy: trap returned falsish".to_owned()
    } else if Some(id) == vm.intrinsics.object_proto {
        "Immutable prototype object 'Object.prototype' cannot have their prototype set".to_owned()
    } else if header.flags & FLAG_EXTENSIBLE == 0 {
        let text = crate::builtins::describe::value_text(vm, Value::from_object(id));
        format!("{text} is not extensible")
    } else {
        "Cyclic __proto__ value".to_owned()
    };
    err(ErrorKind::TypeError, &text)
}

/// A page object keeps its prototype in the host. The wrapper notes it too, and answers for the
/// page once it is closed, because nothing tells the page about `preventExtensions`.
pub(super) fn set_proto(
    vm: &mut Vm,
    host: Host<'_>,
    id: ObjectId,
    proto: Option<ObjectId>,
) -> R<bool> {
    let header = vm.heap.header(id);
    if is_proxy_header(header) {
        return proxy::proxy_set_prototype_of(vm, host, id, proto);
    }
    if header.kind != ObjectKind::Host || header.flags & FLAG_EXTENSIBLE == 0 {
        return Ok(ordinary_set_proto(vm, id, proto));
    }
    if !host.host_set_proto(vm, header.host_handle(), proto)? {
        return Ok(false);
    }
    let mut next = vm.heap.header(id);
    next.proto = proto;
    vm.heap.set_header(id, &next);
    vm.heap.shapes.bump_all_proto_epochs();
    Ok(true)
}

pub(super) fn object_set_prototype_of(
    vm: &mut Vm,
    host: Host<'_>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = nn(arg(args, 0))?;
    let proto = parse_proto(vm, arg(args, 1))?;
    let Some(id) = target.as_object() else {
        return Ok(target);
    };
    if !set_proto(vm, host, id, proto)? {
        return Err(refused_proto(vm, id));
    }
    Ok(target)
}
