// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `instanceof` and `Function.prototype[Symbol.hasInstance]`.

use alloc::format;

use crate::builtins::to_bool;
use super::*;

pub(crate) fn instance_of_operator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    constructor: Value,
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(value);
        vm.root_temp(constructor);
        if inherits_default_has_instance(vm, constructor) {
            return ordinary_has_instance(vm, host, constructor, value);
        }
        let handler_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_HAS_INSTANCE);
        let handler = get_property(vm, host, constructor, handler_atom)?;
        vm.root_temp(handler);
        if !handler.is_nullish() {
            if !is_callable(vm, handler) {
                return Err(err(
                    ErrorKind::TypeError,
                    "Symbol.hasInstance is not callable",
                ));
            }
            let result = vm.call_value(handler, constructor, &[value], host)?;
            return Ok(if to_bool(vm, result) {
                Value::TRUE
            } else {
                Value::FALSE
            });
        }
        if !is_callable(vm, constructor) {
            return Err(err(
                ErrorKind::TypeError,
                "Right-hand side of 'instanceof' is not callable",
            ));
        }
        ordinary_has_instance(vm, host, constructor, value)
    })
}

/// Whether `instanceof` ends up in `Function.prototype[Symbol.hasInstance]`, which nothing can
/// replace or delete. Calling it as a function would cost more than the check itself.
fn inherits_default_has_instance(vm: &Vm, constructor: Value) -> bool {
    let handler = Atom::from_symbol(crate::builtins::symbol::SYMBOL_HAS_INSTANCE);
    let mut current = constructor.as_object();
    while let Some(id) = current {
        if current == vm.intrinsics.function_proto {
            return true;
        }
        let header = vm.heap.header(id);
        let function = matches!(header.kind, ObjectKind::Closure | ObjectKind::NativeFn);
        if !function || crate::builtins::object::own_entry(vm, id, handler).is_some() {
            return false;
        }
        current = header.proto;
    }
    false
}

fn ordinary_has_instance(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    mut constructor: Value,
    value: Value,
) -> R<Value> {
    loop {
        if !is_callable(vm, constructor) {
            return Ok(Value::FALSE);
        }
        let Some(target) = bound_target(vm, constructor) else {
            break;
        };
        constructor = target;
        if !inherits_default_has_instance(vm, constructor) {
            return instance_of_operator(vm, host, value, constructor);
        }
    }
    let Some(mut current) = value.as_object() else {
        return Ok(Value::FALSE);
    };
    let own = constructor
        .as_object()
        .and_then(|id| crate::vm::fast_prototype(vm, id, Atom::PROTOTYPE))
        .flatten();
    let proto_value = match own {
        Some(id) => Value::from_object(id),
        None => get_property(vm, host, constructor, Atom::PROTOTYPE)?,
    };
    let Some(proto_id) = proto_value.as_object() else {
        return Err(err(
            ErrorKind::TypeError,
            &format!(
                "Function has non-object prototype '{}' in instanceof check",
                crate::builtins::describe::value_text(vm, proto_value)
            ),
        ));
    };
    with_roots(vm, |vm| {
        vm.root_temp(proto_value);
        loop {
            let header = vm.heap.header(current);
            let next = if header.kind == ObjectKind::Proxy {
                crate::builtins::proxy::proxy_get_prototype_of(vm, host, current)?
            } else if header.kind == ObjectKind::Host {
                host.host_get_proto(vm, header.host_handle())?
            } else {
                header.proto
            };
            let Some(next) = next else {
                return Ok(Value::FALSE);
            };
            if next == proto_id {
                return Ok(Value::TRUE);
            }
            current = next;
        }
    })
}

pub(super) fn function_has_instance(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    ordinary_has_instance(vm, host, this, arg(args, 0))
}

#[cfg(test)]
mod tests {
    use crate::eval_fresh;

    fn check(cases: &[(&str, &str)]) {
        for (source, expected) in cases {
            let actual = eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"));
            assert_eq!(actual, *expected, "{source}");
        }
    }

    #[test]
    fn instanceof_calls_a_handler_that_a_constructor_or_its_parent_defines() {
        check(&[
            (
                "class A { static [Symbol.hasInstance](value) { return value === 1 } }
                 class B extends A {}
                 [1 instanceof A, 1 instanceof B, new A() instanceof A].join()",
                "true,true,false",
            ),
            (
                "function F() {}
                 const before = new F() instanceof F;
                 Object.defineProperty(F, Symbol.hasInstance, { value: () => false });
                 [before, new F() instanceof F].join()",
                "true,false",
            ),
            (
                "const parent = Object.setPrototypeOf(() => 0, new Proxy(function () {}, {
                     get: (target, key) => key === Symbol.hasInstance ? () => 'yes' : target[key],
                 }));
                 String(1 instanceof parent)",
                "true",
            ),
            (
                "Function.prototype[Symbol.hasInstance] = () => true;
                 [delete Function.prototype[Symbol.hasInstance], {} instanceof Array].join()",
                "false,false",
            ),
        ]);
    }

    #[test]
    fn instanceof_follows_the_current_prototype_property() {
        check(&[
            (
                "function F() {}
                 const old = new F();
                 F.prototype = {};
                 [old instanceof F, new F() instanceof F, 1 instanceof F].join()",
                "false,true,false",
            ),
            (
                "const bound = function F() {}.bind();
                 class A {}
                 class B extends A {}
                 const boundA = A.bind();
                 [new B() instanceof boundA, new B() instanceof A, {} instanceof bound].join()",
                "true,true,false",
            ),
            (
                "const errors = [];
                 const arrow = () => 0;
                 const getter = Object.defineProperty(() => 0, 'prototype', {
                     get() { errors.push('read'); return Array.prototype },
                 });
                 for (const right of [arrow, {}, 1]) {
                     try { errors.push({} instanceof right) } catch (e) { errors.push(e.name) }
                 }
                 errors.push([] instanceof getter, 1 instanceof arrow);
                 errors.join()",
                "TypeError,TypeError,TypeError,read,true,false",
            ),
            (
                "[[] instanceof Array, [] instanceof Object, (() => 0) instanceof Function,
                  Object.create(null) instanceof Object].join()",
                "true,true,true,false",
            ),
        ]);
    }
}
