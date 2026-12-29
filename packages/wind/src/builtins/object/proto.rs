// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Prototype operations: getPrototypeOf, setPrototypeOf, and the __proto__ accessor.

use crate::builtins::{R, arg, err, proxy};
use crate::error::ErrorKind;
use crate::heap::{FLAG_EXTENSIBLE, ObjectKind};
use crate::vm::Vm;

use super::imp::{Host, bump_proto, is_proxy_header, nn, parse_proto};

/// Control flow returned by prototype-chain visitor callbacks.
pub(crate) enum ProtoStep<T> {
    Continue,
    Done(T),
}

/// Walks `start` and its `[[GetPrototypeOf]]` chain with O(1) root usage.
/// When `include_start` is true, visits `start` first; otherwise starts at its prototype.
pub(crate) fn for_each_proto<T>(
    vm: &mut Vm,
    host: Host<'_>,
    start: ObjectId,
    include_start: bool,
    mut visit: impl FnMut(&mut Vm, Host<'_>, ObjectId) -> R<ProtoStep<T>>,
) -> R<Option<T>> {
    let mark = vm.heap.roots.len();
    let mut current = if include_start {
        Some(start)
    } else {
        vm.root_temp(Value::from_object(start));
        get_proto(vm, host, start)?
    };
    while let Some(obj) = current {
        vm.heap.roots.truncate(mark);
        vm.root_temp(Value::from_object(obj));
        if let ProtoStep::Done(value) = visit(vm, host, obj)? {
            vm.heap.roots.truncate(mark);
            return Ok(Some(value));
        }
        vm.heap.roots.truncate(mark);
        vm.root_temp(Value::from_object(obj));
        current = get_proto(vm, host, obj)?;
    }
    vm.heap.roots.truncate(mark);
    Ok(None)
}

pub(crate) fn get_proto(vm: &mut Vm, host: Host<'_>, id: ObjectId) -> R<Option<ObjectId>> {
    let header = vm.heap.header(id);
    if is_proxy_header(header) {
        return proxy::proxy_get_prototype_of(vm, host, id);
    }
    if header.kind == ObjectKind::Host {
        return host.host_get_proto(vm, header.host_handle());
    }
    // A host-backed global keeps its host wrapper as the internal prototype for name lookup,
    // but the page sees the host's own prototype, as Chrome does for Window.prototype.
    if vm.global_object == Some(id)
        && let Some(proto) = header.proto
        && vm.heap.header(proto).kind == ObjectKind::Host
    {
        let proto_header = vm.heap.header(proto);
        return host.host_get_proto(vm, proto_header.host_handle());
    }
    Ok(header.proto)
}

pub(super) fn object_proto_value(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Value> {
    if let Some(id) = value.as_object() {
        return Ok(get_proto(vm, host, id)?.map_or(Value::NULL, Value::from_object));
    }
    nn(value)?;
    let proto = match value {
        value if value.is_string() => vm.intrinsics.string_proto,
        value if value.is_number() => vm.intrinsics.number_proto,
        value if value.is_bool() => vm.intrinsics.boolean_proto,
        value if value.is_bigint() => vm.intrinsics.bigint_proto,
        _ => vm.intrinsics.symbol_proto,
    };
    Ok(proto.map_or(Value::NULL, Value::from_object))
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
pub(crate) fn set_proto(
    vm: &mut Vm,
    host: Host<'_>,
    id: ObjectId,
    proto: Option<ObjectId>,
) -> R<bool> {
    let header = vm.heap.header(id);
    if is_proxy_header(header) {
        return proxy::proxy_set_prototype_of(vm, host, id, proto);
    }
    if Some(id) == vm.intrinsics.object_proto {
        return Ok(proto.is_none());
    }
    if header.kind == ObjectKind::Host {
        if header.flags & FLAG_EXTENSIBLE == 0 {
            return Ok(host.host_get_proto(vm, header.host_handle())? == proto);
        }
        if !host.host_set_proto(vm, header.host_handle(), proto)? {
            return Ok(false);
        }
        let mut next = vm.heap.header(id);
        next.proto = proto;
        vm.heap.set_header(id, &next);
        bump_proto(vm, id);
        return Ok(true);
    }
    if header.proto == proto {
        return Ok(true);
    }
    if header.flags & FLAG_EXTENSIBLE == 0 {
        return Ok(false);
    }
    let mut cursor = proto;
    while let Some(next) = cursor {
        if next == id {
            return Ok(false);
        }
        let next_header = vm.heap.header(next);
        if is_proxy_header(next_header) {
            break;
        }
        cursor = next_header.proto;
    }
    let mut next = header;
    next.proto = proto;
    vm.heap.set_header(id, &next);
    bump_proto(vm, id);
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

    #[test]
    fn sparse_high_index_freeze_seal_and_prevent_extensions_do_not_hang() {
        let source = r#"
            const make = () => {
                const o = { a: 1 };
                o[4294967294] = "hi";
                o[1000000] = "mid";
                return o;
            };
            const o1 = make();
            Object.freeze(o1);
            const o2 = make();
            Object.seal(o2);
            const o3 = make();
            const p3 = new Proxy(o3, {});
            Object.preventExtensions(p3);
            const o4 = make();
            const p4 = new Proxy(o4, {});
            Object.freeze(p4);
            [
                Object.isFrozen(o1),
                o1[4294967294],
                Object.keys(o1).join(","),
                Object.isSealed(o2),
                Object.isExtensible(o3),
                Object.isFrozen(p4),
                o4[1000000],
            ].join("|")
        "#;
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.reset_fuel(50_000);
        assert_eq!(
            engine.eval_script(source).expect("sparse integrity"),
            "true|hi|1000000,4294967294,a|true|false|true|mid"
        );
    }
