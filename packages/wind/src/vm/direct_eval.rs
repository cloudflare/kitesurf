// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct eval runtime execution and arguments object construction.

use core::ops::ControlFlow;
use std::sync::Arc;

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError, error_parts, error_wrap};
use crate::heap::{ClosureData, FLAG_CALLABLE, ObjectKind, ObjHeader, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::string::EvalSource;
use crate::value::{ChunkId, StringId, SymbolId, Value};

use crate::compiler::lazy_store::{EvalLazy, MIN_LAZY_EVAL_SOURCE};
use crate::parser::ast::Program;
use crate::vm::eval_scope::{EvalScope, parse_eval_scope};
use crate::vm::frame::{CallFrame, FRAME_IS_STRICT};
use crate::vm::{call, iter, property, property_cold, upvalue, ExtOutcome, Vm};

use super::{data_script, global_declarations};
use super::{ExtArgs, Step, put, read_reg, set_dest, unhandled, with_env};

#[rustfmt::skip]
#[optimize(size)]
fn chunk_named(vm: &Vm, chunk: ChunkId, name: &str) -> bool {
    vm.chunks.get(chunk).is_some_and(|chunk| vm.atoms.resolve(chunk.name()) == Some(name))
}
const LEXICAL_MARKER_BIT: u32 = 0x4000_0000;
const GLOBAL_VAR_FLAGS: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::ENUMERABLE);

#[optimize(size)]
fn lexical_marker(atom: Atom) -> Atom {
    Atom::from_symbol(SymbolId(atom.0 | LEXICAL_MARKER_BIT))
}

#[optimize(size)]
pub(super) fn is_lexical_global(vm: &Vm, atom: Atom) -> bool {
    vm.global_index.contains_key(&lexical_marker(atom))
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
        let Some(namespace) = vm.global_binding(ns_atom).map(|binding| binding.value) else {
            return Ok(GlobalLookup::Missing);
        };
        let value = property::get_property(vm, host, namespace, prop_atom)?;
        return Ok(GlobalLookup::Value(value));
    }
    if (!vm.is_hidden_global_atom(atom) || vm.hidden_globals_allowed())
        && let Some(binding) = vm.global_binding(atom)
    {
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
/// Whether `atom` is a global `const` that has its value. The write that gives it one looks like
/// any other, so only the ones after it can be told to be wrong.
#[optimize(size)]
pub(super) fn is_constant_global(vm: &Vm, atom: Atom) -> bool {
    let marker = vm.global_binding(lexical_marker(atom));
    marker.is_some_and(|marker| marker.value == Value::TRUE)
        && vm
            .global_binding(atom)
            .is_some_and(|binding| binding.defined)
}

/// Creates a global lexical binding. `global_declarations::check` has found no conflict.
/// The marker of a `const` is true, for scripts that were compiled without seeing it.
#[optimize(size)]
pub(crate) fn declare_global_lexical(vm: &mut Vm, atom: Atom, constant: bool) {
    let marker = lexical_marker(atom);
    let new = vm.global_binding(marker).is_none();
    if new {
        vm.declare_global(marker, super::bool_value(constant), true);
    }
    // The name can already be a property of the global object, which the declaration hides. The
    // slot of an import has its value before the module declares it.
    let hides = new
        && !vm
            .atoms
            .resolve(atom)
            .is_some_and(crate::module::namespace::is_module_slot);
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
        if vm.global_binding(atom).is_none_or(|b| !b.defined) {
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
        .is_some_and(|f| chunk_named(vm, f.chunk, "eval"));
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
/// Stores in a global `let`, `const` or class. Other scripts can name it as well, and only here
/// do they find out that it is constant or that its own script has not initialized it yet.
#[optimize(size)]
fn assign_lexical(vm: &mut Vm, atom: Atom, value: Value) -> Result<bool, JsError> {
    if vm
        .global_binding(atom)
        .is_some_and(|binding| binding.defined)
    {
        if is_constant_global(vm, atom) {
            return Err(property::type_error("Assignment to constant variable."));
        }
    } else if !vm.frames.last().is_some_and(|frame| {
        chunk_named(vm, frame.chunk, "script") || chunk_named(vm, frame.chunk, "module")
    }) {
        return Err(tdz_error(vm, atom));
    }
    vm.declare_global(atom, value, true);
    Ok(true)
}
#[rustfmt::skip]
#[optimize(size)]
pub(crate) fn assign_global_identifier(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, atom: Atom, value: Value, strict: bool) -> Result<bool, JsError> {
    if is_lexical_global(vm, atom) { return assign_lexical(vm, atom, value); }
    if vm.is_hidden_global_atom(atom) && vm.hidden_globals_allowed() {
        vm.declare_hidden(atom, value);
        return Ok(true);
    }
    if vm.atoms.resolve(atom).is_some_and(crate::module::namespace::is_module_slot) {
        vm.declare_global(atom, value, true);
        return Ok(true);
    }
    let page_hidden = vm.is_hidden_global_atom(atom);
    let has_binding = vm.global_binding(atom).is_some() && !page_hidden;
    let Some(global) = vm.global_object else {
        if strict && !has_binding { return Err(not_defined_error(vm, atom)); }
        if !page_hidden { vm.declare_global(atom, value, true); }
        return Ok(true);
    };
    let target = Value::from_object(global);
    let has_property = property_cold::has_property_full(vm, host, target, atom)?;
    if strict && !has_binding && !has_property { return Err(not_defined_error(vm, atom)); }
    let written = property::set_property(vm, host, target, atom, value, strict)?;
    if written && !page_hidden { cache_global_write(vm, atom, value); }
    Ok(written)
}
#[rustfmt::skip]
#[optimize(size)]
pub(crate) fn sync_global_write(vm: &mut Vm, atom: Atom, value: Value) {
    if vm.is_hidden_global_atom(atom) && !vm.hidden_globals_allowed() { return; }
    if !is_lexical_global(vm, atom) { cache_global_write(vm, atom, value); }
}
/// Follows a `defineProperty` on the global object. A plain write reports its value, but this can
/// also turn the property into a getter, which every read of the name has to call.
#[optimize(size)]
pub(crate) fn sync_global_definition(vm: &mut Vm, id: crate::value::ObjectId, atom: Atom) {
    // A proxy decides for itself what a definition does, and it has no properties to read back.
    let global = vm.global_object == Some(id) && vm.heap.kind_of(id) != ObjectKind::Proxy;
    if !global || vm.is_hidden_global_atom(atom) || is_lexical_global(vm, atom) {
        return;
    }
    match property::own_private(vm, id, atom) {
        Some((flags, value, _)) if !flags.is_accessor() => vm.declare_global(atom, value, true),
        _ => clear_global_identifier(vm, atom),
    }
}
/// Keeps a binding for a written global, except when the value went to the page's window or to a
/// setter. A read then has to ask again, because either can answer with something else.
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
    vm.remove_binding(atom);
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
    if program.strict {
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

/// Runs an indirect eval that only stores data, or returns the source to compile. Data leaves
/// no code behind that could share the text, so its string stays as it is.
#[inline(never)]
fn indirect_source(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source_id: StringId,
) -> ControlFlow<Result<Value, JsError>, (EvalSource, bool)> {
    let copy = data_script::candidate_text(vm, source_id);
    if let Some((text, false)) = &copy
        && let Some(result) = data_script::try_eval_indirect_data_script(vm, host, text)
    {
        return ControlFlow::Break(result);
    }
    ControlFlow::Continue(match copy {
        Some((text, decode_surrogates)) if !vm.heap.strings.can_share_eval_source(source_id) => {
            (EvalSource::Owned(text), decode_surrogates)
        }
        _ => vm.heap.strings.share_eval_source(source_id),
    })
}

/// Runs code passed to `eval` under another name. Its `let`, `const` and strict `var` bindings
/// belong to the code itself, and only sloppy `var` and functions become globals.
#[optimize(size)]
pub(crate) fn indirect_eval(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source_id: StringId,
) -> Result<Value, JsError> {
    let base = vm.enter_roots();
    vm.root_temp(Value::from_string(source_id));
    vm.collect_if_due(host, vm.heap.strings.len(source_id) as usize);
    let found = indirect_source(vm, host, source_id);
    vm.exit_roots(base);
    let (source, decode_surrogates) = match found {
        ControlFlow::Break(result) => return result,
        ControlFlow::Continue(source) => source,
    };
    let lazy = vm.lazy_enabled
        && !vm.installing_builtins
        && !decode_surrogates
        && source.as_str().len() >= MIN_LAZY_EVAL_SOURCE;
    let preparse_min_bytes = if !lazy {
        0
    } else if vm.lazy_policy.force {
        1
    } else {
        vm.lazy_policy.min_bytes
    };
    let rules = crate::parser::EvalRules {
        decode_surrogates,
        proposals: vm.proposals,
        preparse_min_bytes,
        ..Default::default()
    };
    let mut program =
        crate::parser::parse_direct_eval(source.as_str(), &mut vm.atoms, false, rules)?;
    declare_eval_functions(vm, host, &program)?;
    let first = vm.chunks.mark();
    let scope = EvalScope {
        script: true,
        ..EvalScope::default()
    };
    let (script, arc) = match &source {
        EvalSource::Shared(arc) => {
            let script = lazy.then(|| vm.lazy_store.add_script(Arc::clone(arc)));
            (script, Some(Arc::clone(arc)))
        }
        EvalSource::Owned(text) => {
            let arc = lazy.then(|| Arc::<str>::from(text.as_str()));
            let script = arc
                .as_ref()
                .map(|arc| vm.lazy_store.add_script(Arc::clone(arc)));
            (script, arc)
        }
    };
    let chunk = compile_eval_program(&mut program, vm, &scope, false, script)?;
    drop(program);
    if !decode_surrogates {
        match (&source, arc) {
            (EvalSource::Shared(arc), _) => vm.chunks.set_source_text(first, arc),
            (EvalSource::Owned(_), Some(arc)) => {
                vm.chunks.add_source(first, &arc);
                let bytes = vm.chunks.page_bytes();
                vm.heap.external.set_code_bytes(bytes);
            }
            (EvalSource::Owned(text), None) => vm.attach_source(first, text),
        }
    }
    drop(source);
    let base = vm.enter_roots();
    let closure = crate::builtins::install::alloc_script_closure(vm, chunk);
    vm.root_temp(closure);
    let this = vm
        .global_object
        .map_or(Value::UNDEFINED, Value::from_object);
    let result = vm.call_value(closure, this, &[], host);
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
    let frame = vm.frames[frame_index];
    let descriptors = vm.chunk_body(chunk)?.upvalues.clone();
    let env = with_env::source_node(vm, frame.reg_base as usize, source).and_then(Value::as_object);
    let base = vm.enter_roots();
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.proto = vm.intrinsics.function_proto;
    header.flags |= FLAG_CALLABLE;
    let object = vm.heap.alloc_object(SlabClass::Class2, header);
    let value = Value::from_object(object);
    vm.heap.roots.push(value);
    let upvalues = upvalue::resolve_upvalues(vm, frame_index, frame.reg_base, &descriptors);
    let home = upvalue::closure_home(vm, frame.closure);
    let index = vm.heap.alloc_closure(ClosureData {
        chunk: Some(chunk),
        env,
        upvalues,
        home,
    });
    let mut patched = vm.heap.header(object);
    patched.payload = u64::from(index);
    vm.heap.set_header(object, &patched);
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
        let mut store = std::mem::take(&mut vm.lazy_store);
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
            store.undo_pending();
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
    source: &EvalSource,
    decode_surrogates: bool,
    args: ExtArgs,
    source_reg: u8,
) -> Result<(Value, Value), JsError> {
    let mut eval_scope = parse_eval_scope(vm, frame.chunk, args.atom_hi16());
    let new_target = vm.atoms.intern("new.target");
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
    let lazy = vm.lazy_enabled
        && !vm.installing_builtins
        && !decode_surrogates
        && source.as_str().len() >= MIN_LAZY_EVAL_SOURCE;
    let preparse_min_bytes = if !lazy {
        0
    } else if vm.lazy_policy.force {
        1
    } else {
        vm.lazy_policy.min_bytes
    };
    let rules = crate::parser::EvalRules {
        allow_super: upvalue::closure_home(vm, frame.closure).is_some(),
        allow_super_call: eval_scope.super_call,
        allow_new_target: eval_scope.bindings.iter().any(|b| b.atom == new_target),
        class_init,
        privates,
        decode_surrogates,
        is_module: false,
        await_reserved: false,
        yield_reserved: false,
        proposals: vm.proposals,
        skip_lazy_blocks: !lazy,
        preparse_min_bytes,
    };
    let mut program =
        crate::parser::parse_direct_eval(source.as_str(), &mut vm.atoms, strict, rules)?;
    if eval_scope.script {
        declare_eval_functions(vm, host, &program)?;
    }
    let first = vm.chunks.mark();
    let (script, arc) = match source {
        EvalSource::Shared(arc) => {
            let script = lazy.then(|| vm.lazy_store.add_script(Arc::clone(arc)));
            (script, Some(Arc::clone(arc)))
        }
        EvalSource::Owned(text) => {
            let arc = lazy.then(|| Arc::<str>::from(text.as_str()));
            let script = arc
                .as_ref()
                .map(|arc| vm.lazy_store.add_script(Arc::clone(arc)));
            (script, arc)
        }
    };
    let chunk = compile_eval_program(&mut program, vm, &eval_scope, class_init, script)?;
    drop(program);
    if !decode_surrogates {
        match (source, arc) {
            (EvalSource::Shared(arc), _) => vm.chunks.set_source_text(first, arc),
            (EvalSource::Owned(_), Some(arc)) => {
                vm.chunks.add_source(first, &arc);
                let bytes = vm.chunks.page_bytes();
                vm.heap.external.set_code_bytes(bytes);
            }
            (EvalSource::Owned(text), None) => vm.attach_source(first, text),
        }
    }
    let closure = make_eval_closure(vm, chunk, frame_index, source_reg)?;
    Ok((closure, read_reg(vm, frame.reg_base as usize, 0)))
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
    let spread_values = if spread {
        Some(iter::spread_arguments(
            vm,
            host,
            base,
            args.reg0() + 2,
            args.b0(),
        )?)
    } else {
        None
    };
    let callee = read_reg(vm, base, args.reg0());
    if !is_intrinsic_eval(vm, callee) {
        if let Some(values) = spread_values {
            let receiver = read_reg(vm, base, args.reg0().saturating_add(1));
            let value = vm.call_value(callee, receiver, &values, host)?;
            set_dest(vm, base + usize::from(args.reg0()), value);
            return Ok(ExtOutcome::Continue);
        }
        return Ok(call::call_ic(vm, host, args.reg0(), args.b0(), instr_pc, instr_pc + 2).into());
    }
    let window = usize::from(args.reg0());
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
    let (source, decode_surrogates) = vm.heap.strings.share_eval_source(source_id);
    let Some(frame) = vm.frames.last().copied() else {
        return unhandled();
    };
    let strict = frame.has_flag(FRAME_IS_STRICT);
    if !strict {
        let slot = frame.reg_base as usize;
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
    vm.collect_if_due(host, source.as_str().len());
    let frame_index = vm.frames.len() - 1;
    let (closure, this) = prepare_direct_eval(
        vm,
        host,
        frame,
        frame_index,
        strict,
        &source,
        decode_surrogates,
        args,
        source_reg,
    )?;
    drop(source);
    let value = vm.call_value(closure, this, &[], host)?;
    set_dest(vm, base + window, value);
    Ok(ExtOutcome::Continue)
}

#[cfg(test)]
mod tests {
    use crate::error::ErrorKind;
    use crate::eval_fresh;

    #[test]
    fn global_object_properties_resolve_as_identifiers() {
        assert_eq!(
            eval_fresh("this.foo = 42; foo").expect("this property"),
            "42"
        );
        assert_eq!(
            eval_fresh("globalThis.bar = 7; bar").expect("globalThis property"),
            "7"
        );
        assert_eq!(
            eval_fresh("this.p = 1; this.p = 2; p").expect("updated property"),
            "2"
        );
        assert_eq!(
            eval_fresh("Object.defineProperty(globalThis, 'g', { get() { return 7; } }); g")
                .expect("global getter"),
            "7"
        );
        assert_eq!(
            eval_fresh(
                "Object.defineProperty(globalThis, 'g', { get() { return 7 }, set() {} }); \
                 g = 1; globalThis.g = 2; [g, globalThis.g].join()"
            )
            .expect("write to a global setter"),
            "7,7"
        );
    }

    #[test]
    fn missing_globals_and_tdz_still_throw() {
        let missing = eval_fresh("bar").expect_err("undeclared global");
        assert_eq!(missing.kind, ErrorKind::ReferenceError);
        assert!(missing.message.contains("bar is not defined"));
        assert_eq!(
            eval_fresh("typeof bar").expect("typeof undeclared"),
            "undefined"
        );
        let tdz = eval_fresh("x; let x = 1;").expect_err("global tdz");
        assert_eq!(tdz.kind, ErrorKind::ReferenceError);
        assert!(tdz.message.contains("before initialization"));
    }

    #[test]
    fn global_declarations_and_deletion_stay_in_sync() {
        assert_eq!(eval_fresh("var v = 3; this.v").expect("var property"), "3");
        assert_eq!(
            eval_fresh("var v = 3; [delete this.v, v].join()").expect("var delete"),
            "false,3"
        );
        assert_eq!(eval_fresh("q = 5; this.q").expect("sloppy property"), "5");
        assert_eq!(
            eval_fresh("this.q = 5; delete globalThis.q; typeof q").expect("delete property"),
            "undefined"
        );
        let deleted = eval_fresh("this.q = 5; delete globalThis.q; q").expect_err("deleted global");
        assert_eq!(deleted.kind, ErrorKind::ReferenceError);
        assert_eq!(
            eval_fresh("let shadow = 4; [shadow, this.hasOwnProperty('shadow')].join()")
                .expect("lexical shadow"),
            "4,false"
        );
        assert_eq!(
            eval_fresh("with ({}) { w = 8; } w").expect("with sloppy global"),
            "8"
        );
    }

    #[test]
    fn eval_preserves_placeholders_and_lone_surrogates() {
        let high = "\u{10F800}";
        let placeholder = "\u{10F000}";
        assert_eq!(
            eval_fresh(&format!(
                "'{high}'.length + ':' + ('{high}' === String.fromCodePoint(0x10F800))"
            ))
            .expect("string literal"),
            "2:true"
        );
        assert_eq!(
            eval_fresh(&format!("/{high}/.source === '{high}'")).expect("regexp literal"),
            "true"
        );
        assert_eq!(
            eval_fresh(&format!(
                "'{placeholder}' === String.fromCodePoint(0x10F000)"
            ))
            .expect("placeholder string"),
            "true"
        );
        assert_eq!(
            eval_fresh(&format!("/{placeholder}/.source === '{placeholder}'"))
                .expect("placeholder regexp"),
            "true"
        );
        assert_eq!(
            eval_fresh(
                r#"var c=String.fromCodePoint(0x10F800); [eval("'"+c+"'")===c, eval("/"+c+"/").source===c].join("|")"#
            )
            .expect("eval placeholder text"),
            "true|true"
        );
        assert_eq!(
            eval_fresh(
                r#"var s=String.fromCharCode(0xD800); [eval("'"+s+"'").charCodeAt(0), eval("'"+s+"'")===s, eval("`"+s+"`")===s, eval("((x)=>x.raw[0])`"+s+"`")===s].join("|")"#
            )
            .expect("eval lone surrogate"),
            "55296|true|true|true"
        );
    }

    #[test]
    fn global_declaration_restrictions() {
        let restricted = eval_fresh("let undefined;").expect_err("restricted lexical");
        assert_eq!(restricted.kind, ErrorKind::SyntaxError);
        let sealed = eval_fresh("Object.preventExtensions(this); eval('var nope;');")
            .expect_err("non-extensible global var");
        assert_eq!(sealed.kind, ErrorKind::TypeError);
        assert_eq!(
            eval_fresh(
                "eval('var ev = 1;'); \
                 [ev, Object.getOwnPropertyDescriptor(this, 'ev').configurable].join()"
            )
            .expect("eval var configurable"),
            "1,true"
        );
    }

    fn lazy_engine() -> crate::Engine {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.enable_lazy_compilation_forced();
        engine
    }

    #[test]
    fn lazy_indirect_eval_keeps_early_errors_and_compiles_on_first_call() {
        let pad = "/* pad */ ".repeat(600);
        let mut engine = lazy_engine();
        let bad = format!("(0, eval)('function bad() {{ let a; let a; {pad} }}')");
        let error = engine.eval_script(&bad).expect_err("early error");
        assert_eq!(error.kind, ErrorKind::SyntaxError);
        assert!(
            error.message.contains("already been declared"),
            "{}",
            error.message
        );
        assert_eq!(engine.realm().vm.lazy_mem_stats().live_entries, 0);

        let good = format!("(0, eval)('function good() {{ {pad} return 41 }}')");
        engine.eval_script(&good).expect("indirect eval");
        let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
        assert!(created > 0, "created {created}");
        assert_eq!(compiled, 0, "compiled before the first call");
        assert_eq!(engine.eval_script("good() + 1").expect("call"), "42");
        let (_, compiled_after, _) = engine.realm().vm.lazy_run_stats();
        assert!(compiled_after > 0);
        assert_eq!(
            engine
                .eval_script("good.toString().startsWith('function good()')")
                .expect("source"),
            "true"
        );
    }

    #[test]
    fn small_eval_stays_eager_and_large_scripts_without_functions_are_dropped() {
        let mut engine = lazy_engine();
        for _ in 0..50 {
            engine
                .eval_script("(0, eval)('var small = 1; small')")
                .expect("small eval");
        }
        let (created, _, _) = engine.realm().vm.lazy_run_stats();
        assert_eq!(created, 0);
        assert_eq!(engine.realm().vm.lazy_mem_stats().script_bytes, 0);

        let pad = "/* pad */ ".repeat(600);
        let source = format!("(0, eval)('var large = 1; {pad}')");
        engine.eval_script(&source).expect("large eval");
        let stats = engine.realm().vm.lazy_mem_stats();
        assert_eq!(stats.live_entries, 0);
        assert_eq!(stats.script_bytes, 0);
    }

    #[test]
    fn lazy_new_function_compiles_on_first_call_and_keeps_metadata() {
        let pad = "/* pad */ ".repeat(600);
        let body = format!("{pad} return 41");
        let mut engine = lazy_engine();
        let source = format!("var f = new Function('a', '{body}'); [f.name, f.length].join('|')");
        assert_eq!(
            engine.eval_script(&source).expect("new Function"),
            "anonymous|1"
        );
        let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
        assert!(created > 0, "created {created}");
        assert_eq!(compiled, 0, "compiled before the first call");
        assert_eq!(engine.eval_script("f() + 1").expect("call"), "42");
        let expected = format!("function anonymous(a\n) {{\n{body}\n}}");
        assert_eq!(
            engine.eval_script("f.toString()").expect("toString"),
            expected
        );
        let bad =
            format!("try {{ new Function('a', '{pad} let a; let a;') }} catch (e) {{ e.name }}");
        assert_eq!(
            engine.eval_script(&bad).expect("early error"),
            "SyntaxError"
        );
    }

    #[test]
    fn lazy_new_function_with_many_inner_functions_defers_them_until_the_call() {
        let mut engine = crate::Engine::new().expect("engine");
        engine.realm_mut().vm.enable_lazy_compilation(512);
        let mut body = String::new();
        for i in 0..200 {
            body.push_str(&format!("function f{i}(x) {{ return x + {i}; }}\n"));
        }
        engine
            .eval_script(&format!("var body = {body:?}; var made;"))
            .expect("setup");
        let before = engine.realm().vm.chunks.used_len();
        engine
            .eval_script("made = new Function(body + 'return f7;')")
            .expect("compile");
        let compiled = engine.realm().vm.chunks.used_len();
        let added = compiled - before;
        assert!(added >= 1, "added {added}");
        assert!(added < 50, "added {added}");
        assert_eq!(engine.eval_script("made()(1)").expect("call"), "8");
        let ran = engine.realm().vm.chunks.used_len() - before;
        assert!(ran >= 201, "ran {ran}");
        assert!(ran < 300, "ran {ran}");
    }

    #[test]
    fn large_direct_eval_defers_inner_functions_and_preserves_caller_bindings() {
        let pad = "/* pad */ ".repeat(600);
        let mut engine = lazy_engine();
        let source = format!(
            "(() => {{                 let x = 5;                 const make = () => {{ let y = 7; return eval('function unused() {{ {pad} return x + y; }} function used() {{ {pad} return x + y; }} used'); }};                 return make()();             }})()"
        );
        assert_eq!(engine.eval_script(&source).expect("direct eval"), "12");
        let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
        assert!(
            created >= 2,
            "expected deferred functions, created={created}"
        );
        assert!(
            compiled < created,
            "unused should stay deferred: compiled={compiled}, created={created}"
        );
    }

    #[test]
    fn small_direct_eval_stays_eager() {
        let mut engine = lazy_engine();
        assert_eq!(
            engine
                .eval_script("(() => { let x = 5; return eval('function inner() { return x; } inner()'); })()")
                .expect("small direct eval"),
            "5"
        );
        let (created, _, _) = engine.realm().vm.lazy_run_stats();
        // Outer arrow + inner direct eval: only outer arrow is from script, direct eval source < MIN_LAZY_EVAL_SOURCE.
        assert!(
            created <= 1,
            "small direct eval should stay eager, created={created}"
        );
    }
}
