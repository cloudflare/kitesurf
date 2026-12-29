// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::heap::{FLAG_CTOR, FLAG_IS_PROTO, ObjectKind, SlabClass};
use super::meta::{define_method_native, MethodImpl};
use super::object::{define_accessor, define_data, get_global};
use super::{
    FLAG_NON_CONSTRUCTIBLE, Host, R, alloc_proto, arg, fresh_object, global_fn, sval, with_roots,
};
#[optimize(size)]
    define_method_native(vm, atom, name, MethodImpl::Direct(func), length)
}

#[inline(never)]
#[optimize(size)]
    len: u32,
    let native = define_method_native(vm, atom, name, MethodImpl::Direct(func), len)?;
    let _ = define_data(vm, owner, atom, Value::from_object(native), METHOD);
    Some(native)
}

#[optimize(size)]
    for atom in [Atom::LENGTH, Atom::NAME] {
            .transition_engine(shape, atom, PropertyFlags::CONFIGURABLE);
        magic: 0,
        magic_fn: None,
}

/// A fresh ordinary object with the slab class that its property count needs.
pub(super) fn ordinary(vm: &mut Vm, class: SlabClass, proto: Option<ObjectId>) -> ObjectId {
    fresh_object(vm, ObjectKind::Ordinary, class, ShapeId::EMPTY, proto)
}

#[optimize(size)]
#[inline(never)]
}

#[optimize(size)]
#[inline(never)]
        ("withResolvers", combinators::promise_with_resolvers, 0),
        ("try", combinators::promise_try, 1),
        method(
            vm,
            ctor,
            "allSettledKeyed",
            combinators::promise_all_settled_keyed,
            1,
        );
}

#[optimize(size)]
#[inline(never)]
}

fn prelude_resolve(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let value = arg(args, 0);
        vm.root_temp(value);
        resolve_intrinsic(vm, host, value)
}

fn prelude_capability(vm: &mut Vm, host: Host<'_>, _this: Value, _args: &[Value]) -> R<Value> {
    combinators::promise_with_resolvers(vm, host, ctor, &[])
#[optimize(size)]
#[inline(never)]
        vm.declare_hidden(atom, helper);
    }
}

/// Installs `Promise`, its statics and prototype, and `queueMicrotask`.
#[optimize(size)]
#[inline(never)]
    let base = vm.enter_roots();
    let mut host = crate::DefaultHost;
    combinators::capture_combinators(vm, &mut host);
    let prototype = vm.atom_prototype;
    let ctor = get_global(vm, "AggregateError").and_then(|ctor| {
        get_property(vm, &mut crate::DefaultHost, ctor, prototype)
            .ok()?
            .as_object()
    });
        aggregate_error_proto: ctor,
    vm.exit_roots(base);
}

#[cfg(test)]





#[cfg(test)]
