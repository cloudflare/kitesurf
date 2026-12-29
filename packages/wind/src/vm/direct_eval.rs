// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct eval runtime execution and arguments object construction.

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError, error_parts, error_wrap};
use crate::heap::{ClosureData, FLAG_CALLABLE, ObjectKind, ObjHeader, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;

use crate::compiler::lazy_store::{EvalLazy, MIN_LAZY_EVAL_SOURCE};
use crate::parser::ast::Program;
use crate::vm::eval_scope::{EvalScope, parse_eval_scope};
use crate::vm::frame::{CallFrame, FRAME_IS_STRICT};

use super::{ExtArgs, Step, put, read_reg, set_dest, unhandled, with_env};

#[rustfmt::skip]
#[optimize(size)]
fn chunk_named(vm: &Vm, chunk: ChunkId, name: &str) -> bool {
}
const LEXICAL_MARKER_BIT: u32 = 0x4000_0000;
const GLOBAL_VAR_FLAGS: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::ENUMERABLE);

#[optimize(size)]
fn lexical_marker(atom: Atom) -> Atom {
    Atom::from_symbol(SymbolId(atom.0 | LEXICAL_MARKER_BIT))
}

#[optimize(size)]
    vm.global_index.contains(lexical_marker(atom))
}

#[optimize(size)]
fn global_name(vm: &Vm, atom: Atom) -> String {
    vm.atoms.resolve(atom).unwrap_or("<global>").to_owned()
}

#[optimize(size)]
pub(crate) fn tdz_error(vm: &Vm, atom: Atom) -> JsError {
    let name = global_name(vm, atom);
    error_wrap(
        ErrorKind::ReferenceError,
        "Cannot access '",
        &name,
        "' before initialization",
    )
}

#[optimize(size)]
fn not_defined_error(vm: &Vm, atom: Atom) -> JsError {
    let name = global_name(vm, atom);
    error_parts(
        ErrorKind::ReferenceError,
        &[name.as_str(), " is not defined"],
    )
}

pub(crate) enum GlobalLookup {
    Value(Value),
    Tdz,
    Missing,
}

#[optimize(size)]
pub(crate) fn lookup_global(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    atom: Atom,
) -> Result<GlobalLookup, JsError> {
    if let Some(&(ns_atom, prop_atom)) = vm.live_globals.get(&atom) {
        let Some(namespace) = vm.global_binding(ns_atom).map(|b| b.value) else {
            return Ok(GlobalLookup::Missing);
        };
        let value = property::get_property(vm, host, namespace, prop_atom)?;
        return Ok(GlobalLookup::Value(value));
    }
    if let Some(binding) = vm.global_binding(atom) {
        return Ok(if binding.defined {
            GlobalLookup::Value(binding.value)
        } else {
            GlobalLookup::Tdz
        });
    }
    if let Some(global) = vm.global_object {
        let target = Value::from_object(global);
        if property_cold::has_property_full(vm, host, target, atom)? {
            let value = property::get_property(vm, host, target, atom)?;
            return Ok(GlobalLookup::Value(value));
        }
    }
    Ok(GlobalLookup::Missing)
}

#[optimize(size)]
pub(crate) fn is_global_object(vm: &Vm, value: Value) -> bool {
    matches!((value.as_object(), vm.global_object), (Some(id), Some(global)) if id == global)
}

#[optimize(size)]
pub(super) fn already_declared(vm: &Vm, atom: Atom) -> JsError {
    let name = global_name(vm, atom);
    error_wrap(
        ErrorKind::SyntaxError,
        "Identifier '",
        &name,
        "' has already been declared",
    )
}
#[optimize(size)]
    let marker = vm.global_binding(lexical_marker(atom));
            .global_binding(atom)
/// Creates a global lexical binding. `global_declarations::check` has found no conflict.
#[optimize(size)]
    let marker = lexical_marker(atom);
    let new = vm.global_binding(marker).is_none();
    if new {
        vm.declare_global(marker, super::bool_value(constant), true);
    }
    // The name can already be a property of the global object, which the declaration hides. The
    // slot of an import has its value before the module declares it.
    let hides = new && !vm.is_module_slot_atom(atom);
    if hides || !vm.global_binding(atom).is_some_and(|b| b.defined) {
        vm.declare_global(atom, Value::EMPTY, false);
    }
}

/// Creates a global `var` or function that `global_declarations::check` has allowed.
#[optimize(size)]
pub(crate) fn declare_global_var(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    atom: Atom,
    function: bool,
) -> Result<(), JsError> {
    if vm.is_hidden_global_atom(atom) && vm.hidden_globals_allowed() {
            vm.declare_hidden(atom, Value::UNDEFINED);
        }
        return Ok(());
    }
    if global_declarations::declare_on_window(vm, host, atom)? {
        return Ok(());
    }
    let eval_chunk = vm
        .frames
        .last()
        .copied()
    let flags = if eval_chunk {
        PropertyFlags::DEFAULT
    } else {
        GLOBAL_VAR_FLAGS
    };
    if function && let Some(global) = vm.global_object {
        global_declarations::define_function(vm, host, global, atom, flags)?;
    }
    if vm.global_binding(atom).is_some_and(|b| b.defined) {
        return Ok(());
    }
    let mut value = Value::UNDEFINED;
    if let Some(global) = vm.global_object {
        let key = property::atom_key_value(vm, atom);
        let target = Value::from_object(global);
        if let Some(desc) = property::get_own_property_desc(vm, host, target, key)? {
            // Every read of a getter has to call it, so its value must not be kept.
            if desc.get.is_some() || desc.set.is_some() {
                return Ok(());
            }
            value = desc.value.unwrap_or(Value::UNDEFINED);
        } else if !property_cold::define_data_property(vm, host, global, atom, value, flags)? {
            return Err(property::type_error("cannot define global property"));
        }
    }
    vm.declare_global(atom, value, true);
    Ok(())
}
#[optimize(size)]
        .global_binding(atom)
    vm.declare_global(atom, value, true);
#[optimize(size)]
    if vm.is_hidden_global_atom(atom) && vm.hidden_globals_allowed() {
        vm.declare_hidden(atom, value);
        return Ok(true);
    }
    if vm.is_module_slot_atom(atom) {
        vm.declare_global(atom, value, true);
        return Ok(true);
    }
    let has_binding = vm.global_binding(atom).is_some();
    let Some(global) = vm.global_object else {
        vm.declare_global(atom, value, true);
        return Ok(true);
    };
    let target = Value::from_object(global);
    let has_property = property_cold::has_property_full(vm, host, target, atom)?;
    let written = property::set_property(vm, host, target, atom, value, strict)?;
    Ok(written)
}
#[rustfmt::skip]
#[optimize(size)]
pub(crate) fn sync_global_write(vm: &mut Vm, atom: Atom, value: Value) {
    if vm.is_module_slot_atom(atom) { return; }
    if !is_lexical_global(vm, atom) { cache_global_write(vm, atom, value); }
}
#[optimize(size)]
    // A proxy decides for itself what a definition does, and it has no properties to read back.
    let global = vm.global_object == Some(id) && vm.heap.kind_of(id) != ObjectKind::Proxy;
    if !global || vm.is_module_slot_atom(atom) || is_lexical_global(vm, atom) {
        Some((flags, value, _)) if !flags.is_accessor() => vm.declare_global(atom, value, true),
#[optimize(size)]
fn cache_global_write(vm: &mut Vm, atom: Atom, value: Value) {
    // A write can end on the page's window, or in a setter that the global inherits.
    let clear = vm.global_object.is_some_and(|global| {
        property::is_window_backed(vm, global, atom)
            || (vm.heap.kind_of(global) == ObjectKind::Ordinary
                && property::own_private(vm, global, atom)
                    .is_none_or(|(flags, ..)| flags.is_accessor()))
    });
    if clear {
        clear_global_identifier(vm, atom);
    } else {
        vm.declare_global(atom, value, true);
    }
}
#[rustfmt::skip]
#[optimize(size)]
pub(crate) fn clear_global_identifier(vm: &mut Vm, atom: Atom) {
    if is_lexical_global(vm, atom) { return; }
}
#[optimize(size)]
fn is_intrinsic_eval(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::NativeFn {
        return false;
    }
    vm.natives
        .get(header.aux_u32 as usize)
        .is_some_and(|native| vm.atoms.resolve(native.name) == Some("eval"))
}

/// Checks the names that sloppy eval code adds to the globals and creates its functions.
#[optimize(size)]
fn declare_eval_functions(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    program: &Program,
) -> Result<(), JsError> {
        return Ok(());
    }
    let functions = top_function_names(program);
    let mut vars = program.eval_declared_names();
    vars.retain(|name| !functions.contains(name));
    let names = global_declarations::Declarations {
        lexicals: Vec::new(),
        functions,
        vars: vars.to_vec(),
    };
    global_declarations::check(vm, host, &names)?;
    if let Some(global) = vm.global_object {
        for &atom in &names.functions {
            let flags = PropertyFlags::DEFAULT;
            global_declarations::define_function(vm, host, global, atom, flags)?;
        }
    }
    Ok(())
}

/// Runs code passed to `eval` under another name. Its `let`, `const` and strict `var` bindings
/// belong to the code itself, and only sloppy `var` and functions become globals.
#[optimize(size)]
pub(crate) fn indirect_eval(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<Value, JsError> {
    let rules = crate::parser::EvalRules {
        decode_surrogates,
        proposals: vm.proposals,
        ..Default::default()
    };
    declare_eval_functions(vm, host, &program)?;
    let scope = EvalScope {
        script: true,
        ..EvalScope::default()
    };
    };
    let compiled = compile_eval_program(&mut program, vm, &scope, false, script);
    let chunk = compiled?;
    }
    let base = vm.enter_roots();
    let closure = crate::builtins::install::alloc_script_closure(vm, chunk);
    vm.root_temp(closure);
    let this = vm
        .global_object
        .map_or(Value::UNDEFINED, Value::from_object);
    let result = vm.call_value_weighted(
        closure,
        this,
        &[],
        host,
        super::property_cold::ACCESSOR_STACK_WEIGHT,
    );
    vm.exit_roots(base);
    result
}

#[rustfmt::skip]
fn top_function_names(program: &Program) -> Vec<Atom> {
    use crate::parser::ast::StmtKind;
    let arena = &program.arena;
    let mut out = Vec::new();
    for &stmt in program.statements() {
        if let StmtKind::FunctionDecl { func } = &arena.stmt(stmt).kind
            && let Some(atom) = arena.functions[func.0 as usize].name { out.push(atom); }
    }
    out
}
fn make_eval_closure(
    vm: &mut Vm,
    chunk: ChunkId,
    frame_index: usize,
    source: u8,
) -> Result<Value, JsError> {
    let descriptors = vm.chunk_body(chunk)?.upvalues.clone();
    let base = vm.enter_roots();
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.proto = vm.intrinsics.function_proto;
    header.flags |= FLAG_CALLABLE;
    let value = Value::from_object(object);
    vm.heap.roots.push(value);
    vm.exit_roots(base);
    Ok(value)
}

#[inline(never)]
#[optimize(size)]
fn compile_eval_program(
    program: &mut Program,
    vm: &mut Vm,
    eval_scope: &EvalScope,
    class_init: bool,
    lazy_script: Option<u32>,
) -> Result<ChunkId, JsError> {
    if let Some(script) = lazy_script {
        let first = vm.chunks.mark();
        let policy = store.policy;
        let proposals = vm.proposals;
        let result = {
            let mut lazy = EvalLazy {
                store: &mut store,
                script,
                policy,
                proposals,
            };
            program.compile_direct_eval(
                &mut vm.heap,
                &mut vm.atoms,
                &mut vm.chunks,
                eval_scope,
                class_init,
                Some(&mut lazy),
            )
        };
        if result.is_err() {
            // A collection would free the entries of stubs that stay behind, and by then their
            // numbers can belong to other functions.
            vm.chunks.truncate(first);
        }
        store.drop_empty_script(script);
        vm.lazy_store = store;
        return result.map_err(crate::parser::PError::into_inner);
    }
    program
        .compile_direct_eval(
            &mut vm.heap,
            &mut vm.atoms,
            &mut vm.chunks,
            eval_scope,
            class_init,
            None,
        )
        .map_err(crate::parser::PError::into_inner)
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
#[optimize(size)]
fn prepare_direct_eval(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    frame: CallFrame,
    frame_index: usize,
    strict: bool,
    decode_surrogates: bool,
    args: ExtArgs,
    source_reg: u8,
) -> Result<(Value, Value), JsError> {
    let private_names: Vec<String> = eval_scope
        .bindings
        .iter()
        .filter_map(|binding| vm.atoms.resolve(binding.atom))
        .filter_map(|name| name.strip_prefix("\0#").map(str::to_owned))
        .collect();
    let privates = private_names
        .into_iter()
        .map(|name| vm.atoms.intern(&name))
        .collect();
    let class_init = args.b1() & 1 != 0;
    eval_scope.super_call = args.b1() & 4 != 0;
    let rules = crate::parser::EvalRules {
        allow_super_call: eval_scope.super_call,
        allow_new_target: eval_scope.bindings.iter().any(|b| b.atom == new_target),
        class_init,
        privates,
        decode_surrogates,
        is_module: false,
        await_reserved: false,
        yield_reserved: false,
        proposals: vm.proposals,
    };
    if eval_scope.script {
        declare_eval_functions(vm, host, &program)?;
    }
    let compiled = compile_eval_program(&mut program, vm, &eval_scope, class_init, script);
    let chunk = compiled?;
    if !decode_surrogates {
    }
    let closure = make_eval_closure(vm, chunk, frame_index, source_reg)?;
}

#[optimize(size)]
pub(super) fn direct_eval(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    instr_pc: u32,
) -> Step {
    let spread = args.b1() & 2 != 0;
        None
    };
    let callee = read_reg(vm, base, args.reg0());
    if !is_intrinsic_eval(vm, callee) {
        if let Some(values) = spread_values {
            let value = vm.call_value(callee, receiver, &values, host)?;
            return Ok(ExtOutcome::Continue);
        }
        return Ok(call::call_ic(vm, host, args.reg0(), args.b0(), instr_pc, instr_pc + 2).into());
    }
    let source_reg = (args.arg0 >> 8) as u8;
    let arg = if spread {
        spread_values
            .and_then(|values| values.first().copied())
            .unwrap_or(Value::UNDEFINED)
    } else if args.b0() == 0 {
        Value::UNDEFINED
    } else {
        vm.regs
            .get(base + window + 2)
            .copied()
            .unwrap_or(Value::UNDEFINED)
    };
    let Some(source_id) = arg.as_string() else {
        return Ok(put(vm, base, args.reg0(), arg));
    };
    let Some(frame) = vm.frames.last().copied() else {
        return unhandled();
    };
    let strict = frame.has_flag(FRAME_IS_STRICT);
    if !strict {
        if vm
            .regs
            .get(slot)
            .is_some_and(|value| value.is_undefined() || value.is_null())
            && let Some(global) = vm.global_object
            && let Some(entry) = vm.regs.get_mut(slot)
        {
            *entry = Value::from_object(global);
        }
    }
    let frame_index = vm.frames.len() - 1;
    let (closure, this) = prepare_direct_eval(
        vm,
        host,
        frame,
        frame_index,
        strict,
        decode_surrogates,
        args,
        source_reg,
    )?;
    let value = vm.call_value_weighted(
        closure,
        this,
        &[],
        host,
        super::property_cold::ACCESSOR_STACK_WEIGHT,
    )?;
    set_dest(vm, base + window, value);
    Ok(ExtOutcome::Continue)
}

#[cfg(test)]
