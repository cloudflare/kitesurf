// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Prototype operations: getPrototypeOf, setPrototypeOf, and the __proto__ accessor.

use alloc::format;
use alloc::borrow::ToOwned;

use crate::builtins::{R, arg, err, proxy};
use crate::error::ErrorKind;
use crate::heap::{FLAG_EXTENSIBLE, ObjectKind};
use crate::value::{ObjectId, ShapeId, Value};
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

/// Walks `first`'s prototype chain for `Object.prototype.isPrototypeOf` without call setup.
/// Proxies, host objects, and non-object receivers fall back to `proto_is_prototype_of`.
#[inline(never)]
pub(crate) fn is_prototype_of_shortcut(vm: &Vm, argc: u8, this: Value, first: Value) -> Value {
    if argc == 0 {
        return Value::FALSE;
    }
    let Some(mut cur) = first.as_object() else {
        return Value::FALSE;
    };
    let Some(wanted) = this.as_object() else {
        return Value::EMPTY;
    };
    loop {
        let Some((word0, _, word3)) = vm.heap.array_header_words(cur) else {
            return Value::EMPTY;
        };
        let kind = (word3 >> 16) & 0xFF;
        if kind == ObjectKind::Proxy as u64
            || kind == ObjectKind::Host as u64
            || word0 as u32 == ShapeId::PROXY.0
        {
            return Value::EMPTY;
        }
        let Some(proto) = ObjectId::from_raw((word0 >> 32) as u32) else {
            return Value::FALSE;
        };
        if proto == wanted {
            return Value::TRUE;
        }
        cur = proto;
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::String;

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn is_prototype_of_shortcut_matches_semantics_and_bailouts() {
        let source = r#"(() => {
          const out = [];
          class A {}
          class B extends A {}
          const a = new A(), b = new B();
          const bare = Object.create(null);
          out.push([
            A.prototype.isPrototypeOf(b),
            B.prototype.isPrototypeOf(b),
            Object.prototype.isPrototypeOf(b),
            b.isPrototypeOf(b),
            B.prototype.isPrototypeOf(a),
            Object.prototype.isPrototypeOf(bare),
          ].join(","));

          const p1 = {}, p2 = {}, c = Object.create(p1);
          const before = p1.isPrototypeOf(c);
          Object.setPrototypeOf(c, p2);
          out.push([before, p1.isPrototypeOf(c), p2.isPrototypeOf(c)].join(","));

          out.push([
            Object.prototype.isPrototypeOf(),
            Object.prototype.isPrototypeOf(null),
            Object.prototype.isPrototypeOf(42),
            Object.prototype.isPrototypeOf("x"),
            Object.prototype.isPrototypeOf.call(null, 42),
            Object.prototype.isPrototypeOf.call(undefined),
          ].join(","));

          const errs = [];
          for (const fn of [
            () => Object.prototype.isPrototypeOf.call(null, {}),
            () => Object.prototype.isPrototypeOf.call(undefined, {}),
            () => new Object.prototype.isPrototypeOf({}),
          ]) {
            try { fn(); errs.push("ok"); } catch (e) { errs.push(e.name); }
          }
          out.push(errs.join(","));

          let primTraps = 0;
          const prNull = new Proxy({}, { getPrototypeOf() { primTraps++; return null; } });
          const r1 = Object.prototype.isPrototypeOf.call(1, {});
          const r2 = Object.prototype.isPrototypeOf.call(1, prNull);
          out.push([r1, r2, primTraps].join(","));

          const log = [];
          const prA = new Proxy({}, { getPrototypeOf() { log.push("gp"); return A.prototype; } });
          const child = Object.create(prA);
          out.push([
            A.prototype.isPrototypeOf(prA),
            A.prototype.isPrototypeOf(child),
            log.join(","),
          ].join(","));

          let targetTraps = 0;
          const tp = new Proxy({}, { getPrototypeOf() { targetTraps++; return null; } });
          out.push([tp.isPrototypeOf(Object.create(tp)), targetTraps].join(","));

          return out.join("|");
        })()"#;
        assert_eq!(
            eval(source),
            "true,true,true,false,false,false|true,false,true|\
             false,false,false,false,false,false|TypeError,TypeError,TypeError|\
             false,false,1|true,true,gp,gp|true,0",
        );
        if !cfg!(feature = "gc_zeal") {
            let mut engine = crate::Engine::new().expect("engine");
            engine
                .eval_script(
                    "class A {} class B extends A {} \
                     var b = new B(), bare = Object.create(null); 0;",
                )
                .expect("setup");
            let before = crate::counters::total(crate::counters::Event::BuiltinCall);
            let hits = engine
                .eval_script(
                    "(() => { let n = 0; \
                     for (let i = 0; i < 32; i++) { \
                       if (A.prototype.isPrototypeOf(b)) n++; \
                       if (!Object.prototype.isPrototypeOf(bare)) n++; \
                       if (!A.prototype.isPrototypeOf(42)) n++; \
                     } return n; })()",
                )
                .expect("shortcut loop");
            assert_eq!(hits, "96");
            assert_eq!(
                crate::counters::total(crate::counters::Event::BuiltinCall) - before,
                0,
            );
        }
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
}
