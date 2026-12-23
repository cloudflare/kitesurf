// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Central installer invoking all extended ECMA-262 builtin modules.

use crate::atom::Atom;
use crate::error::JsError;
use crate::heap::{ClosureData, FLAG_CALLABLE, ObjHeader, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, ShapeId, Value};
use crate::vm::Vm;

use super::{R, arg, fresh_object, set_prop, sval, to_str, with_roots};

const GLOBAL_FLAGS: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);

pub(super) fn global_eval(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let value = arg(args, 0);
    let Some(string) = value.as_string() else {
        return Ok(value);
    };
    let (source, decode_surrogates) = crate::parser::string_source(&vm.heap.strings, string);
    crate::vm::cold_ops::indirect_eval(vm, host, &source, decode_surrogates)
}

/// Compiles and runs an already-parsed script while caller frames may still be active.
/// Keeps the 4 KB deferral threshold so large `new Function` bodies stay lazy until called.
pub(super) fn evaluate_parsed_script(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    program: &crate::parser::ast::Program,
    source: &str,
) -> R<Value> {
    let first = vm.chunks.mark();
    let lazy = vm.lazy_enabled
        && !vm.installing_builtins
        && source.len() >= crate::compiler::lazy_store::MIN_LAZY_EVAL_SOURCE;
    let chunk = if lazy {
        crate::compiler::lazy_store::compile_script_program(vm, program, source)?
    } else {
        let chunk = crate::compiler::compile_script(
            program,
            &mut vm.heap,
            &mut vm.atoms,
            &mut vm.chunks,
            false,
        )?;
        vm.attach_source(first, source);
        chunk
    };
    run_script_chunk(vm, host, chunk)
}

fn run_script_chunk(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, chunk: ChunkId) -> R<Value> {
    with_roots(vm, |vm| {
        let closure = alloc_script_closure(vm, chunk);
        vm.root_temp(closure);
        let this = vm
            .global_object
            .map_or(Value::UNDEFINED, Value::from_object);
        vm.call_value(closure, this, &[], host)
    })
}

fn evaluate(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, source: &str, is_late: bool) -> R<Value> {
    vm.collect_if_due(host);
    let first = vm.chunks.mark();
    let lazy = !is_late
        && vm.lazy_enabled
        && !vm.installing_builtins
        && source.len() >= crate::compiler::lazy_store::MIN_LAZY_EVAL_SOURCE;
    let chunk = if lazy {
        crate::compiler::lazy_store::compile_script_source(vm, source)?
    } else {
        let chunk = if let Some(result) =
            crate::compiler::single_pass::try_compile_script_single_pass(
                source,
                &mut vm.heap,
                &mut vm.atoms,
                &mut vm.chunks,
            ) {
            result?
        } else {
            let program = crate::parser::parse_script_with_proposals(
                source,
                &mut vm.atoms,
                false,
                vm.proposals,
            )?;
            crate::compiler::compile_script(
                &program,
                &mut vm.heap,
                &mut vm.atoms,
                &mut vm.chunks,
                false,
            )?
        };
        vm.attach_source(first, source);
        chunk
    };
    if is_late {
        // The mark means nothing any more once the script runs.
        vm.chunks.mark_late_builtins(first);
    }
    with_roots(vm, |vm| {
        let closure = alloc_script_closure(vm, chunk);
        vm.root_temp(closure);
        let this = vm
            .global_object
            .map_or(Value::UNDEFINED, Value::from_object);
        vm.call_value(closure, this, &[], host)
    })
}

/// Compiles a builtin written in JS when a page first needs it. Page code may have run by then,
/// so the source must take every intrinsic it uses from its caller.
pub(super) fn evaluate_late_builtin(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: &str,
) -> R<Value> {
    evaluate(vm, host, source, true)
}

pub(crate) fn alloc_script_closure(vm: &mut Vm, chunk: ChunkId) -> Value {
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.proto = vm.intrinsics.function_proto;
    header.flags |= FLAG_CALLABLE;
    let object = vm.rooted_alloc_object(SlabClass::Class2, header);
    let value = Value::from_object(object);
    vm.root_temp(value);
    let index = vm.heap.alloc_closure(ClosureData {
        chunk: Some(chunk),
        env: None,
        upvalues: Vec::new(),
        home: None,
    });
    let mut patched = vm.heap.header(object);
    patched.payload = u64::from(index);
    vm.heap.set_header(object, &patched);
    value
}

pub(super) fn install_global_object(vm: &mut Vm, object_proto: ObjectId) {
    let id = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        Some(object_proto),
    );
    let value = Value::from_object(id);
    vm.root_temp(value);
    vm.global_object = Some(id);
    let atom = vm.atoms.intern("globalThis");
    let _ = super::object::define_data(vm, id, atom, value, GLOBAL_FLAGS);
    vm.declare_global(atom, value, true);
}

fn sync_global_object_properties(vm: &mut Vm) {
    let Some(global) = vm.global_object else {
        return;
    };
    let entries: Vec<(Atom, Value, PropertyFlags)> = vm
        .globals
        .iter()
        .filter_map(|binding| {
            let name = vm.atoms.resolve(binding.atom)?;
            if name.starts_with("__ks") || !binding.defined {
                return None;
            }
            let flags = if matches!(name, "undefined" | "NaN" | "Infinity") {
                PropertyFlags::NONE
            } else {
                GLOBAL_FLAGS
            };
            Some((binding.atom, binding.value, flags))
        })
        .collect();
    for (atom, value, flags) in entries {
        let _ = super::object::define_data(vm, global, atom, value, flags);
    }
}

/// Installs the bootstrap and extended builtins and returns realm intrinsics.
pub fn install_bootstrap_realm(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<Intrinsics, JsError> {
    vm.installing_builtins = true;
    let intrinsics = super::bootstrap::install(vm, host)?;
    let mut intrinsics = install_all(vm, host, intrinsics);
    crate::vm::install_host_classes(vm, host, &mut intrinsics);
    crate::vm::mark_shortcuts(vm);
    vm.chunks.mark_builtins();
    vm.installing_builtins = false;
    Ok(intrinsics)
}

/// Installs all extended builtin namespaces on top of the bootstrap realm.
pub fn install_all(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    mut intrinsics: Intrinsics,
) -> Intrinsics {
    super::symbol::install_symbol_builtins(vm, &mut intrinsics);
    super::object::install_object_builtins(vm, &mut intrinsics);
    super::function::install_function_builtins(vm, &mut intrinsics);
    super::error::install_error_builtins(vm, &mut intrinsics);
    super::array::install_array_builtins(vm, &mut intrinsics);
    super::number::install_number_builtins(vm, &mut intrinsics);
    super::math::install_math_builtins(vm, &mut intrinsics);
    super::bigint::install_bigint_builtins(vm, &mut intrinsics);
    super::date::install_date_builtins(vm, &mut intrinsics);
    super::json::install_json_builtins(vm, &mut intrinsics);
    super::promise::install_promise_builtins(vm, &mut intrinsics);
    super::generator::install_iterator_builtins(vm);
    intrinsics.generator = vm.intrinsics.generator;
    intrinsics.iterator_self = vm.intrinsics.iterator_self;
    intrinsics.iter_result_shape = Some(crate::vm::iter_result_shape(vm));
    super::collections::install_collections_builtins(vm);
    intrinsics.map_iterator = vm.intrinsics.map_iterator;
    intrinsics.set_iterator = vm.intrinsics.set_iterator;
    super::typed_array::install_typed_array_builtins(vm, &mut intrinsics);
    super::atomics::install_atomics_builtins(vm);
    super::disposable::install_disposable_builtins(vm);
    #[cfg(feature = "temporal")]
    super::temporal::install_temporal_builtins(vm);
    super::intl::install_intl_builtins(vm);
    super::string::install_string_builtins(vm, &mut intrinsics);
    super::regexp::install_regexp_builtins_core(vm);
    super::proxy::install_proxy_builtins(vm, host);
    super::reflect::install_reflect_builtins(vm, host);
    super::generator::capture_iterator_helpers(vm, host).expect("iterator helper intrinsics");
    super::console::install_console_builtins(vm);
    sync_global_object_properties(vm);
    intrinsics
}

fn make_error(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: Option<ObjectId>,
    name: &str,
    args: &[Value],
) -> R<Value> {
    with_roots(vm, |vm| {
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class2,
            ShapeId::EMPTY,
            proto,
        );
        let value = Value::from_object(id);
        vm.root_temp(value);
        if !arg(args, 0).is_undefined() {
            let message = Value::from_string(to_str(vm, host, arg(args, 0))?);
            vm.root_temp(message);
            set_prop(vm, host, value, "message", message);
        }
        let name_value = sval(vm, name);
        vm.root_temp(name_value);
        set_prop(vm, host, value, "name", name_value);
        Ok(value)
    })
}

macro_rules! error_ctor_fn {
    ($name:ident, $proto:ident, $label:literal) => {
        pub(super) fn $name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            _this: Value,
            args: &[Value],
        ) -> R<Value> {
            let proto = vm.intrinsics.$proto;
            make_error(vm, host, proto, $label, args)
        }
    };
}

error_ctor_fn!(error_ctor, error_proto, "Error");
error_ctor_fn!(type_error_ctor, type_error_proto, "TypeError");
error_ctor_fn!(range_error_ctor, range_error_proto, "RangeError");
error_ctor_fn!(
    reference_error_ctor,
    reference_error_proto,
    "ReferenceError"
);
error_ctor_fn!(syntax_error_ctor, syntax_error_proto, "SyntaxError");
error_ctor_fn!(eval_error_ctor, eval_error_proto, "EvalError");
error_ctor_fn!(uri_error_ctor, uri_error_proto, "URIError");

#[cfg(test)]
mod tests {
    use crate::error::ErrorKind;
    use crate::{Engine, eval_fresh};

    fn eval(source: &str) -> String {
        eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn global_this_points_at_the_global_object() {
        assert_eq!(eval("globalThis === globalThis.globalThis"), "true");
        assert_eq!(eval("this === globalThis"), "true");
        assert_eq!(
            eval(
                r#"var d = Object.getOwnPropertyDescriptor(globalThis, "globalThis");
                [d.writable, d.enumerable, d.configurable, d.value === globalThis].join("|")"#
            ),
            "true|false|true|true"
        );
        assert_eq!(eval("Array === globalThis.Array"), "true");
        assert_eq!(eval("Function === globalThis.Function"), "true");
    }

    #[test]
    fn eval_returns_non_strings_and_runs_global_code() {
        assert_eq!(eval("eval(42) === 42"), "true");
        assert_eq!(eval("eval() === undefined"), "true");
        assert_eq!(eval("var obj = {a: 1}; eval(obj) === obj"), "true");
        assert_eq!(eval("eval('1 + 2')"), "3");
        assert_eq!(eval("eval('var evaluatedValue = 7; evaluatedValue')"), "7");
        assert_eq!(eval("eval('var evaluatedValue = 7'); evaluatedValue"), "7");
        assert_eq!(eval("eval('(function () { return 5; })')()"), "5");
    }

    #[test]
    fn eval_syntax_errors_throw_syntax_error() {
        assert_eq!(
            eval(
                "var caught = false; try { eval('1 +'); } catch (e) { caught = e instanceof SyntaxError; } caught"
            ),
            "true"
        );
        let mut engine = Engine::new().expect("engine");
        let error = engine.eval_value("eval('1 +')").expect_err("syntax error");
        assert_eq!(error.kind, ErrorKind::SyntaxError);
    }

    #[test]
    fn hidden_engine_globals_are_not_page_visible() {
        let rows: &[(&str, &str)] = &[
            (
                "Object.getOwnPropertyNames(globalThis).filter(function(k){return k.indexOf('__ks')===0}).length",
                "0",
            ),
            (
                "['__ks_generator_function_impl','__ks_async_generator_function_impl','__ks_set_iterator_ctor','__ksGeneratorProto','__ksGeneratorNext','__ksGeneratorReturn','__ksGeneratorThrow','__ks_try_get','__ks_async_gen_proto','__ks_async_from_sync_proto','__ks_arguments_thrower','__ks_intl_collator','__ks_intl_number_format','__ks_iter_impl_map','__ks_slot_get','__ks_slot_set','__ks_promise_then','__ks_array_from_async_impl'].map(function(n){return typeof globalThis[n]}).join('|')",
                "undefined|undefined|undefined|undefined|undefined|undefined|undefined|undefined|undefined|undefined|undefined|undefined|undefined|undefined|undefined|undefined|undefined|undefined",
            ),
            (
                "(function(){var n=['__ks_try_get','__ksGeneratorProto','__ks_generator_function_impl','__ks_async_gen_proto','__ks_arguments_thrower','__ks_promise_then','__ks_iter_impl_map'];var out=[];for(var i=0;i<n.length;i++){out.push(eval('typeof '+n[i]))}return out.join('|')})()",
                "undefined|undefined|undefined|undefined|undefined|undefined|undefined",
            ),
            (
                "(function(){try{__ks_try_get;return 'none'}catch(e){return e.name}})()",
                "ReferenceError",
            ),
            (
                "(function(){try{(function(){'use strict';__ks_try_get=1})();return 'none'}catch(e){return e.name}})()",
                "ReferenceError",
            ),
            (
                "(function(){function* g(){yield 1;yield 2}var it=g(),out=[],s;while(!(s=it.next()).done)out.push(s.value);return out.join(',')+'|'+[...g()].join(',')+'|'+it.next().done})()",
                "1,2|1,2|true",
            ),
            (
                "(function(){var GF=Object.getPrototypeOf(function*(){}).constructor;return [new GF('a','yield a') instanceof GF, [...new GF('','yield 5')()].join(',')].join('|')})()",
                "true|5",
            ),
            (
                "(function(){return [Iterator.from([1,2,3]).map(function(x){return x*2}).toArray().join(','),typeof Promise.resolve(1).then].join('|')})()",
                "2,4,6|function",
            ),
            (
                "(function(){return [(1234567).toLocaleString('en-US'),'a'.localeCompare('b')<0,typeof new Proxy({},{}).x].join('|')})()",
                "1,234,567|true|undefined",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(eval(source), *expected, "{source}");
        }
    }

    #[test]
    fn eval_length_and_metadata() {
        let rows: &[(&str, &str)] = &[
            ("eval.length", "1"),
            (
                "(function(){var d=Object.getOwnPropertyDescriptor(eval,'length');return [d.value,d.writable,d.enumerable,d.configurable,eval.name,typeof eval].join('|')})()",
                "1|false|false|true|eval|function",
            ),
            (
                "[isFinite.length, isNaN.length, parseInt.length, parseFloat.length, decodeURI.length, encodeURIComponent.length].join(',')",
                "1,1,2,1,1,1",
            ),
            (
                "(function(){try{new eval('1');return 'none'}catch(e){return e.name}})()",
                "TypeError",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(eval(source), *expected, "{source}");
        }
    }
}
