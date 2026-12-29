// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Central installer invoking all extended ECMA-262 builtin modules.

use alloc::vec::Vec;

use crate::atom::Atom;
use crate::error::JsError;
use crate::heap::{FLAG_CALLABLE, ObjHeader, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, ShapeId, Value};
use crate::vm::Vm;

use super::{R, arg, fresh_object, with_roots};

const GLOBAL_FLAGS: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);

#[optimize(size)]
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
    crate::vm::ext::indirect_eval(vm, host, string)
}

#[optimize(size)]
fn evaluate(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, source: &str, is_late: bool) -> R<Value> {
    vm.collect_if_due(host, source.len());
    let first = vm.chunks.mark();
    let lazy = !is_late
        && vm.lazy_enabled
        && !vm.installing_builtins
        && source.len() >= crate::compiler::lazy_store::MIN_LAZY_EVAL_SOURCE;
    let chunk = if lazy {
        crate::compiler::lazy_store::compile_script_source(vm, source)?
    } else {
        vm.heap.ensure_parse_room(source.len());
        let (arena, mut lazy_refs) = (vm.chunks.take_ast_arena(source.len()), None);
        let rules = crate::parser::EvalRules {
            proposals: vm.proposals,
            skip_lazy_blocks: true,
            skip_lazy_refs: true,
            ..Default::default()
        };
        let parsed = crate::parser::parse_script_rules_with_scratch(
            source,
            &mut vm.atoms,
            false,
            rules,
            arena,
            &mut lazy_refs,
        );
        vm.chunks.return_lazy_refs(lazy_refs);
        let program = parsed?;
        let compiled = crate::compiler::compile_script(
            &program,
            &mut vm.heap,
            &mut vm.atoms,
            &mut vm.chunks,
            false,
        );
        vm.chunks.return_ast_arena(program.arena);
        let chunk = compiled?;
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
#[optimize(size)]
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
    header.payload = crate::vm::closure_payload(0, Some(chunk));
    let object = vm.rooted_alloc_object(SlabClass::Class0, header);
    let value = Value::from_object(object);
    vm.root_temp(value);
    value
}

#[inline(never)]
#[optimize(size)]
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

#[inline(never)]
#[optimize(size)]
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
#[inline(never)]
#[optimize(size)]
pub fn install_bootstrap_realm(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<Intrinsics, JsError> {
    vm.installing_builtins = true;
    let intrinsics = super::bootstrap::install(vm, host)?;
    let mut intrinsics = install_all(vm, host, intrinsics);
    crate::vm::install_host_classes(vm, host, &mut intrinsics);
    crate::vm::mark_shortcuts(vm);
    capture_to_primitive_intrinsics(vm, &mut intrinsics);
    vm.chunks.mark_builtins();
    vm.installing_builtins = false;
    vm.intrinsics = intrinsics;
    let _ = super::array::array_species_is_default(vm);
    Ok(intrinsics)
}

fn capture_to_primitive_intrinsics(vm: &mut Vm, intrinsics: &mut Intrinsics) {
    if let Some(obj_proto) = intrinsics.object_proto {
        intrinsics.object_value_of = super::object::own_entry(vm, obj_proto, Atom::VALUE_OF)
            .and_then(|entry| entry.value.as_object());
        intrinsics.object_to_string = super::object::own_entry(vm, obj_proto, Atom::TO_STRING)
            .and_then(|entry| entry.value.as_object());
    }
    if let Some(arr_proto) = intrinsics.array_proto {
        let join_atom = vm.atoms.intern("join");
        intrinsics.array_to_string = super::object::own_entry(vm, arr_proto, Atom::TO_STRING)
            .and_then(|entry| entry.value.as_object());
        intrinsics.array_join = super::object::own_entry(vm, arr_proto, join_atom)
            .and_then(|entry| entry.value.as_object());
    }
}

/// Installs all extended builtin namespaces on top of the bootstrap realm.
#[inline(never)]
#[optimize(size)]
pub fn install_all(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    mut intrinsics: Intrinsics,
) -> Intrinsics {
    super::symbol::install_symbol_builtins(vm, &mut intrinsics);
    super::object::install_object_builtins(vm, &mut intrinsics);
    super::function::install_function_builtins(vm, &mut intrinsics);
    super::error::install_error_builtins(vm, &mut intrinsics);
    // Array.fromAsync captures Math.floor while the realm is built, so Math must come first.
    super::math::install_math_builtins(vm, &mut intrinsics);
    super::array::install_array_builtins(vm, &mut intrinsics);
    super::number::install_number_builtins(vm, &mut intrinsics);
    super::bigint::install_bigint_builtins(vm, &mut intrinsics);
    super::date::install_date_builtins(vm, &mut intrinsics);
    super::json::install_json_builtins(vm, &mut intrinsics);
    super::promise::install_promise_builtins(vm, &mut intrinsics);
    super::generator::install_iterator_builtins(vm);
    intrinsics.generator = vm.intrinsics.generator;
    intrinsics.generator_return = vm.intrinsics.generator_return;
    intrinsics.async_generator = vm.intrinsics.async_generator;
    intrinsics.iterator_self = vm.intrinsics.iterator_self;
    intrinsics.async_iterator_self = vm.intrinsics.async_iterator_self;
    intrinsics.iter_result_shape = Some(crate::vm::iter_result_shape(vm));
    super::collections::install_collections_builtins(vm);
    intrinsics.map_proto = vm.intrinsics.map_proto;
    intrinsics.set_proto = vm.intrinsics.set_proto;
    intrinsics.weak_map_proto = vm.intrinsics.weak_map_proto;
    intrinsics.weak_set_proto = vm.intrinsics.weak_set_proto;
    intrinsics.map_ctor = vm.intrinsics.map_ctor;
    intrinsics.set_ctor = vm.intrinsics.set_ctor;
    intrinsics.map_entries = vm.intrinsics.map_entries;
    intrinsics.set_values = vm.intrinsics.set_values;
    intrinsics.map_iterator = vm.intrinsics.map_iterator;
    intrinsics.set_iterator = vm.intrinsics.set_iterator;
    super::typed_array::install_typed_array_builtins(vm, &mut intrinsics);
    super::disposable::install_disposable_builtins(vm);
    #[cfg(feature = "temporal")]
    super::temporal::install_temporal_builtins(vm);
    #[cfg(feature = "intl")]
    super::intl::install_intl_builtins(vm);
    super::string::install_string_builtins(vm, &mut intrinsics);
    super::regexp::install_regexp_builtins_core(vm);
    intrinsics.regexp_ctor = vm.intrinsics.regexp_ctor;
    intrinsics.regexp_iterator = vm.intrinsics.regexp_iterator;
    super::proxy::install_proxy_builtins(vm, host);
    super::reflect::install_reflect_builtins(vm, host);
    super::atomics::install_atomics_builtins(vm);
    super::generator::capture_iterator_helpers(vm, host).expect("iterator helper intrinsics");
    super::console::install_console_builtins(vm);
    sync_global_object_properties(vm);
    const STATIC_HOLDERS: [&str; 6] = ["Math", "Date", "Number", "String", "JSON", "Reflect"];
    for (slot, name) in intrinsics.static_holders.iter_mut().zip(STATIC_HOLDERS) {
        *slot = super::object::get_global(vm, name).and_then(Value::as_object);
    }
    intrinsics
}

#[cfg(test)]
mod tests {
    use alloc::string::String;
    use alloc::vec::Vec;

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
        ];
        for (source, expected) in rows {
            assert_eq!(eval(source), *expected, "{source}");
        }
        #[cfg(feature = "intl")]
        let locale_expected = "1,234,567|true|undefined";
        #[cfg(not(feature = "intl"))]
        let locale_expected = "1234567|true|undefined";
        assert_eq!(
            eval(
                "(function(){return [(1234567).toLocaleString('en-US'),'a'.localeCompare('b')<0,typeof new Proxy({},{}).x].join('|')})()"
            ),
            locale_expected
        );
    }

    #[test]
    fn no_bootstrap_placeholder_remains_in_finished_realm() {
        use crate::heap::{ElementsKind, ObjectKind};
        use crate::value::{ObjectId, ShapeId, Value};
        use crate::vm::NativeFnPtr;
        use crate::vm::property::read_own_slot;
        use crate::collections::FxHashSet;

        let engine = Engine::new().expect("engine");
        let vm = &engine.realm().vm;
        let placeholder: NativeFnPtr = super::super::bootstrap::bootstrap_placeholder;
        assert!(core::ptr::fn_addr_eq(placeholder, placeholder));

        let mut seen: FxHashSet<ObjectId> = FxHashSet::default();
        let mut queue: Vec<ObjectId> = Vec::new();
        let enqueue = |value: Value, seen: &mut FxHashSet<ObjectId>, queue: &mut Vec<ObjectId>| {
            if let Some(id) = value.as_object()
                && seen.insert(id)
            {
                queue.push(id);
            }
        };
        if let Some(global) = vm.global_object {
            enqueue(Value::from_object(global), &mut seen, &mut queue);
        }
        for binding in &vm.globals {
            enqueue(binding.value, &mut seen, &mut queue);
        }
        for &value in vm.hidden_globals.values() {
            enqueue(value, &mut seen, &mut queue);
        }

        let mut checked_natives = 0usize;
        while let Some(id) = queue.pop() {
            let header = vm.heap.header(id);
            if header.kind == ObjectKind::NativeFn {
                let native = &vm.natives[header.aux_u32 as usize];
                checked_natives += 1;
                assert!(
                    !core::ptr::fn_addr_eq(native.func, placeholder),
                    "bootstrap_placeholder remained reachable at native {}",
                    vm.atoms.resolve(native.name).unwrap_or("<unnamed>")
                );
            }
            if let Some(proto) = header.proto {
                enqueue(Value::from_object(proto), &mut seen, &mut queue);
            }
            if header.shape == ShapeId::DICT {
                if let Some(dict) = vm.heap.dicts.get_raw(header.aux) {
                    for entry in dict.iter() {
                        enqueue(entry.value, &mut seen, &mut queue);
                        enqueue(entry.setter, &mut seen, &mut queue);
                    }
                }
            } else {
                let mut cursor = header.shape;
                while cursor.is_dynamic() {
                    let Some(data) = vm.heap.shapes.shape(cursor) else {
                        break;
                    };
                    let val = read_own_slot(vm, id, header, data.last_slot().offset);
                    enqueue(val, &mut seen, &mut queue);
                    cursor = data.parent().unwrap_or(ShapeId::EMPTY);
                }
            }
            if let Some(elements) = header.elements
                && let Some(kind) = vm.heap.elements.get(elements)
            {
                match kind {
                    ElementsKind::PackedValues(vals) => {
                        for &val in vals {
                            enqueue(val, &mut seen, &mut queue);
                        }
                    }
                    ElementsKind::InlineValue(val) => {
                        enqueue(*val, &mut seen, &mut queue);
                    }
                    ElementsKind::Sparse(map) => {
                        for &val in map.values() {
                            enqueue(val, &mut seen, &mut queue);
                        }
                    }
                    ElementsKind::Empty
                    | ElementsKind::PackedI32(_)
                    | ElementsKind::PackedF64(_)
                    | ElementsKind::InlineI32 { .. } => {}
                }
            }
            if header.kind == ObjectKind::Array
                && header.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0
            {
                for i in 0..header.aux_u32 {
                    enqueue(vm.heap.inline_value(id, i as u8), &mut seen, &mut queue);
                }
            }
        }
        assert!(
            checked_natives > 100,
            "walked too few natives: {checked_natives}"
        );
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
