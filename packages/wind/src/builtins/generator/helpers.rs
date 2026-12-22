// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Non-constructible native wrappers for Iterator helper and generator methods.

use crate::atom::Atom;
use crate::builtins::symbol::{
    SYMBOL_ASYNC_DISPOSE, SYMBOL_ASYNC_ITERATOR, SYMBOL_DISPOSE, SYMBOL_ITERATOR,
};
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_CALLABLE, FLAG_CTOR};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{SymbolId, Value};
use crate::vm::{
    GenOp, NativeFnPtr, Vm, async_generator_next, async_generator_return, async_generator_throw,
    generator_method,
};

const METHOD_FLAGS: PropertyFlags =
    PropertyFlags(PropertyFlags::WRITABLE.0 | PropertyFlags::CONFIGURABLE.0);

fn call_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    hidden_name: &str,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let atom = vm.atoms.intern(hidden_name);
    let Some(binding) = vm.global_binding(atom) else {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "iterator implementation missing",
        ));
    };
    let func = binding.value;
    let base = vm.enter_roots();
    vm.root_temp(func);
    vm.root_temp(this);
    for &arg in args {
        vm.root_temp(arg);
    }
    let result = vm.call_value(func, this, args, host);
    vm.exit_roots(base);
    result
}

macro_rules! impl_wrapper {
    ($fn_name:ident, $impl_name:literal) => {
        fn $fn_name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            call_impl(vm, host, $impl_name, this, args)
        }
    };
}

macro_rules! generator_wrapper {
    ($fn_name:ident, $op:expr) => {
        fn $fn_name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            generator_method(vm, host, this, args, $op)
        }
    };
}

impl_wrapper!(map, "__ks_iter_impl_map");
impl_wrapper!(filter, "__ks_iter_impl_filter");
impl_wrapper!(take, "__ks_iter_impl_take");
impl_wrapper!(drop, "__ks_iter_impl_drop");
impl_wrapper!(flat_map, "__ks_iter_impl_flatMap");
impl_wrapper!(reduce, "__ks_iter_impl_reduce");
impl_wrapper!(to_array, "__ks_iter_impl_toArray");
impl_wrapper!(for_each, "__ks_iter_impl_forEach");
impl_wrapper!(some, "__ks_iter_impl_some");
impl_wrapper!(every, "__ks_iter_impl_every");
impl_wrapper!(find, "__ks_iter_impl_find");
impl_wrapper!(includes, "__ks_iter_impl_includes");
impl_wrapper!(join, "__ks_iter_impl_join");
impl_wrapper!(chunks, "__ks_iter_impl_chunks");
impl_wrapper!(windows, "__ks_iter_impl_windows");
impl_wrapper!(from, "__ks_iter_impl_from");
impl_wrapper!(concat, "__ks_iter_impl_concat");
impl_wrapper!(zip, "__ks_iter_impl_zip");
impl_wrapper!(zip_keyed, "__ks_iter_impl_zipKeyed");
impl_wrapper!(symbol_iterator, "__ks_iter_impl_symbol_iterator");
impl_wrapper!(symbol_dispose, "__ks_iter_impl_symbol_dispose");
generator_wrapper!(gen_next, GenOp::Next);
generator_wrapper!(gen_return, GenOp::Return);
generator_wrapper!(gen_throw, GenOp::Throw);
impl_wrapper!(async_from_sync_next, "__ks_iter_impl_async_from_sync_next");
impl_wrapper!(
    async_from_sync_return,
    "__ks_iter_impl_async_from_sync_return"
);
impl_wrapper!(
    async_from_sync_throw,
    "__ks_iter_impl_async_from_sync_throw"
);
impl_wrapper!(async_iter_iterator, "__ks_iter_impl_async_iter_iterator");
impl_wrapper!(async_iter_dispose, "__ks_iter_impl_async_iter_dispose");
impl_wrapper!(generator_function_ctor, "__ks_generator_function_impl");
impl_wrapper!(
    async_generator_function_ctor,
    "__ks_async_generator_function_impl"
);

fn capture_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Atom,
    hidden: &str,
) -> Result<(), JsError> {
    let value = crate::vm::get_property(vm, host, target, key)?;
    let atom = vm.atoms.intern(hidden);
    vm.declare_global(atom, value, true);
    Ok(())
}

fn define_method(
    vm: &mut Vm,
    target: Value,
    key: Atom,
    hidden: &str,
    meta_name: &str,
    wrapper: NativeFnPtr,
    length: i32,
) -> Result<(), JsError> {
    let native = vm.register_native(key, wrapper);
    let Some(native_id) = native.as_object() else {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "native method missing",
        ));
    };
    let mut header = vm.heap.header(native_id);
    header.flags =
        (header.flags & !FLAG_CTOR) | crate::builtins::FLAG_NON_CONSTRUCTIBLE | FLAG_CALLABLE;
    vm.heap.set_header(native_id, &header);
    crate::builtins::object::set_function_meta(vm, native, meta_name, length as u32);
    let Some(target_id) = target.as_object() else {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "method target missing",
        ));
    };
    crate::builtins::object::define_data(vm, target_id, key, native, METHOD_FLAGS)?;
    let _ = hidden;
    Ok(())
}

fn install_group(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    prefix: &str,
    specs: &[(&'static str, NativeFnPtr, i32)],
) -> Result<(), JsError> {
    for &(name, wrapper, length) in specs {
        let key = vm.atoms.intern(name);
        let hidden = format!("__ks_iter_impl_{prefix}{name}");
        capture_impl(vm, host, target, key, &hidden)?;
        define_method(vm, target, key, &hidden, name, wrapper, length)?;
    }
    Ok(())
}

fn install_symbol_group(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    specs: &[(SymbolId, &'static str, &'static str, NativeFnPtr)],
) -> Result<(), JsError> {
    for &(sym, hidden, meta_name, wrapper) in specs {
        let key = Atom::from_symbol(sym);
        capture_impl(vm, host, target, key, hidden)?;
        define_method(vm, target, key, hidden, meta_name, wrapper, 0)?;
    }
    Ok(())
}

fn create_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    wrapper: NativeFnPtr,
    proto: Value,
    length: i32,
    declare_global: bool,
) -> Result<Value, JsError> {
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, wrapper);
    let Some(native_id) = native.as_object() else {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "native constructor missing",
        ));
    };
    let mut header = vm.heap.header(native_id);
    header.flags =
        (header.flags & !crate::builtins::FLAG_NON_CONSTRUCTIBLE) | FLAG_CTOR | FLAG_CALLABLE;
    if !declare_global && let Some(function) = crate::builtins::object::get_global(vm, "Function") {
        header.proto = function.as_object();
    }
    vm.heap.set_header(native_id, &header);
    crate::builtins::object::set_function_meta(vm, native, name, length as u32);
    let proto_atom = vm.atoms.intern("prototype");
    crate::builtins::object::define_data(vm, native_id, proto_atom, proto, PropertyFlags::NONE)?;
    if declare_global {
        vm.declare_global(atom, native, true);
        if let Some(global) = vm.global_object {
            crate::builtins::object::define_data(
                vm,
                global,
                atom,
                native,
                PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE),
            )?;
        }
    }
    let _ = host;
    Ok(native)
}

const ITERATOR_CTOR_SOURCE: &str = r#"(function(oldIterator) {
  "use strict";
  var proto = oldIterator.prototype;
  function Iterator() {
    if (new.target === undefined || new.target === Iterator) {
      throw new TypeError("Iterator is not callable or constructible");
    }
  }
  var define = Object.defineProperty;
  define(Iterator, "prototype", { value: proto, writable: false, enumerable: false, configurable: false });
  define(Iterator, "name", { value: "Iterator", writable: false, enumerable: false, configurable: true });
  define(Iterator, "length", { value: 0, writable: false, enumerable: false, configurable: true });
  return Iterator;
})"#;

fn create_iterator_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    old_iterator: Value,
) -> Result<Value, JsError> {
    let factory = vm.eval_source(ITERATOR_CTOR_SOURCE, host)?;
    let base = vm.enter_roots();
    vm.root_temp(factory);
    vm.root_temp(old_iterator);
    let outcome = (|| -> Result<Value, JsError> {
        let ctor = vm.call_value(factory, Value::UNDEFINED, &[old_iterator], host)?;
        vm.root_temp(ctor);
        let atom = vm.atoms.intern("Iterator");
        vm.declare_global(atom, ctor, true);
        if let Some(global) = vm.global_object {
            crate::builtins::object::define_data(
                vm,
                global,
                atom,
                ctor,
                PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE),
            )?;
        }
        Ok(ctor)
    })();
    vm.exit_roots(base);
    outcome
}

fn proto_of(vm: &Vm, value: Value) -> Option<Value> {
    let id = value.as_object()?;
    let proto = vm.heap.header(id).proto?;
    Some(Value::from_object(proto))
}

pub(super) fn install_iterator_natives(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    proto: Value,
    _meta_fn: Value,
) -> Result<(), JsError> {
    let base = vm.enter_roots();
    vm.root_temp(iterator);
    vm.root_temp(proto);
    let outcome = (|| -> Result<(), JsError> {
        let mut proto_methods: Vec<(&str, NativeFnPtr, i32)> = vec![
            ("map", map, 1),
            ("filter", filter, 1),
            ("take", take, 1),
            ("drop", drop, 1),
            ("flatMap", flat_map, 1),
            ("reduce", reduce, 1),
            ("toArray", to_array, 0),
            ("forEach", for_each, 1),
            ("some", some, 1),
            ("every", every, 1),
            ("find", find, 1),
            ("includes", includes, 1),
            ("join", join, 1),
        ];
        if vm.proposals {
            proto_methods.push(("chunks", chunks, 1));
            proto_methods.push(("windows", windows, 1));
        }
        let static_methods: [(&str, NativeFnPtr, i32); 4] = [
            ("from", from, 1),
            ("concat", concat, 0),
            ("zip", zip, 1),
            ("zipKeyed", zip_keyed, 1),
        ];
        for &(name, wrapper, length) in &proto_methods {
            let key = vm.atoms.intern(name);
            let hidden = format!("__ks_iter_impl_{name}");
            capture_impl(vm, host, proto, key, &hidden)?;
            define_method(vm, proto, key, &hidden, name, wrapper, length)?;
        }
        for &(name, _, _) in &static_methods {
            let key = vm.atoms.intern(name);
            let hidden = format!("__ks_iter_impl_{name}");
            capture_impl(vm, host, iterator, key, &hidden)?;
        }
        install_symbol_group(
            vm,
            host,
            proto,
            &[
                (
                    SYMBOL_ITERATOR,
                    "__ks_iter_impl_symbol_iterator",
                    "[Symbol.iterator]",
                    symbol_iterator,
                ),
                (
                    SYMBOL_DISPOSE,
                    "__ks_iter_impl_symbol_dispose",
                    "[Symbol.dispose]",
                    symbol_dispose,
                ),
            ],
        )?;
        let generator_proto = crate::builtins::object::get_global(vm, "__ksGeneratorProto")
            .ok_or_else(|| JsError::new(ErrorKind::InternalError, "generator proto missing"))?;
        vm.root_temp(generator_proto);
        let methods: [(&str, NativeFnPtr); 3] = [
            ("next", gen_next),
            ("return", gen_return),
            ("throw", gen_throw),
        ];
        for (name, method) in methods {
            let key = vm.atoms.intern(name);
            define_method(vm, generator_proto, key, "", name, method, 1)?;
        }
        crate::vm::remember_generators(vm, generator_proto, proto);
        let async_gen_proto = crate::builtins::object::get_global(vm, "__ks_async_gen_proto")
            .ok_or_else(|| {
                JsError::new(ErrorKind::InternalError, "async generator proto missing")
            })?;
        vm.root_temp(async_gen_proto);
        let async_methods: [(&str, NativeFnPtr); 3] = [
            ("next", async_generator_next),
            ("return", async_generator_return),
            ("throw", async_generator_throw),
        ];
        for (name, method) in async_methods {
            let key = vm.atoms.intern(name);
            define_method(vm, async_gen_proto, key, "", name, method, 1)?;
        }
        let async_from_sync_proto =
            crate::builtins::object::get_global(vm, "__ks_async_from_sync_proto").ok_or_else(
                || JsError::new(ErrorKind::InternalError, "async from sync proto missing"),
            )?;
        vm.root_temp(async_from_sync_proto);
        install_group(
            vm,
            host,
            async_from_sync_proto,
            "async_from_sync_",
            &[
                ("next", async_from_sync_next, 1),
                ("return", async_from_sync_return, 1),
                ("throw", async_from_sync_throw, 1),
            ],
        )?;
        let async_iter_proto = proto_of(vm, async_gen_proto).ok_or_else(|| {
            JsError::new(ErrorKind::InternalError, "async iterator proto missing")
        })?;
        vm.root_temp(async_iter_proto);
        install_symbol_group(
            vm,
            host,
            async_iter_proto,
            &[
                (
                    SYMBOL_ASYNC_ITERATOR,
                    "__ks_iter_impl_async_iter_iterator",
                    "[Symbol.asyncIterator]",
                    async_iter_iterator,
                ),
                (
                    SYMBOL_ASYNC_DISPOSE,
                    "__ks_iter_impl_async_iter_dispose",
                    "[Symbol.asyncDispose]",
                    async_iter_dispose,
                ),
            ],
        )?;
        let constructor_atom = vm.atoms.intern("constructor");
        let generator_func_proto =
            crate::vm::get_property(vm, host, generator_proto, constructor_atom)?;
        vm.root_temp(generator_func_proto);
        let generator_func_ctor = create_ctor(
            vm,
            host,
            "GeneratorFunction",
            generator_function_ctor,
            generator_func_proto,
            1,
            false,
        )?;
        vm.root_temp(generator_func_ctor);
        let generator_func_proto_id = generator_func_proto.as_object().ok_or_else(|| {
            JsError::new(ErrorKind::InternalError, "generator function proto missing")
        })?;
        crate::builtins::object::define_data(
            vm,
            generator_func_proto_id,
            constructor_atom,
            generator_func_ctor,
            PropertyFlags::CONFIGURABLE,
        )?;
        let async_gen_func_proto =
            crate::vm::get_property(vm, host, async_gen_proto, constructor_atom)?;
        vm.root_temp(async_gen_func_proto);
        let async_gen_func_ctor = create_ctor(
            vm,
            host,
            "AsyncGeneratorFunction",
            async_generator_function_ctor,
            async_gen_func_proto,
            1,
            false,
        )?;
        vm.root_temp(async_gen_func_ctor);
        let async_gen_func_proto_id = async_gen_func_proto.as_object().ok_or_else(|| {
            JsError::new(
                ErrorKind::InternalError,
                "async generator function proto missing",
            )
        })?;
        crate::builtins::object::define_data(
            vm,
            async_gen_func_proto_id,
            constructor_atom,
            async_gen_func_ctor,
            PropertyFlags::CONFIGURABLE,
        )?;
        let iter_native = create_iterator_ctor(vm, host, iterator)?;
        vm.root_temp(iter_native);
        crate::builtins::generator::record_intrinsic_iterator(vm, iter_native, proto);
        for &(name, wrapper, length) in &static_methods {
            let key = vm.atoms.intern(name);
            let hidden = format!("__ks_iter_impl_{name}");
            define_method(vm, iter_native, key, &hidden, name, wrapper, length)?;
        }
        if let Some(setter) = crate::builtins::object::get_global(vm, "__ks_set_iterator_ctor") {
            vm.root_temp(setter);
            vm.call_value(setter, Value::UNDEFINED, &[iter_native], host)?;
        }
        Ok(())
    })();
    vm.exit_roots(base);
    outcome
}

#[cfg(test)]
mod tests {
    #[test]
    fn iterator_constructor_rejects_direct_calls_and_construction() {
        let source = r#"(() => {
          var thrown = [];
          try { new Iterator(); } catch (e) { thrown.push(e instanceof TypeError); }
          try { new Iterator(1); } catch (e) { thrown.push(e instanceof TypeError); }
          try { Iterator(); } catch (e) { thrown.push(e instanceof TypeError); }
          class Sub extends Iterator {}
          var sub = new Sub();
          return [thrown.join(","), sub instanceof Sub, sub instanceof Iterator].join("|");
        })()"#;
        assert_eq!(
            crate::eval_fresh(source).expect("iterator ctor"),
            "true,true,true|true|true"
        );
    }
}
